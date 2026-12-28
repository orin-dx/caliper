import { realpathSync } from 'node:fs'
import { posix, win32 } from 'node:path'

const WINDOWS_DRIVE = /^[a-zA-Z]:/
const UNC = /^\/\//

/** Forward slashes, so one comparison serves `/` and `C:\` paths. */
export const toPosix = (path: string): string => path.replaceAll('\\', '/')

/** Forward slashes, collapsed `.` / `..`, and no trailing slash except for a root (`/` or `C:/`). */
export function normalizePath(path: string): string {
  const slashed = toPosix(path)
  if (WINDOWS_DRIVE.test(slashed)) {
    const normalized = toPosix(win32.normalize(slashed))
    return normalized.length > 3 && normalized.endsWith('/') ? normalized.slice(0, -1) : normalized
  }
  if (UNC.test(slashed)) {
    const normalized = toPosix(win32.normalize(slashed))
    return normalized.endsWith('/') ? normalized.slice(0, -1) : normalized
  }
  const normalized = posix.normalize(slashed)
  return normalized.length > 1 && normalized.endsWith('/') ? normalized.slice(0, -1) : normalized
}

/**
 * Resolves symlinks (such as macOS `/var` -> `/private/var`) when the path or an ancestor exists, falling back cleanly
 * to `normalizePath` when no part of the path exists on disk.
 */
export function canonicalPath(path: string): string {
  const normalized = normalizePath(path)
  try {
    // oxlint-disable-next-line node/no-sync -- path canonicalization runs in synchronous Vite hooks
    return normalizePath(realpathSync.native(normalized))
  } catch {
    if (!normalized.startsWith('/') || UNC.test(normalized)) return normalized
    // Walk up to the nearest existing ancestor so deleted or not-yet-written files under a symlinked root match too.
    let current = normalized
    const tail: string[] = []
    while (true) {
      const parent = posix.dirname(current)
      if (parent === current) return normalized
      tail.unshift(posix.basename(current))
      current = parent
      try {
        // oxlint-disable-next-line node/no-sync -- ancestor canonicalization runs in synchronous Vite hooks
        const resolved = toPosix(realpathSync.native(current))
        return normalizePath(posix.join(resolved, ...tail))
      } catch {
        // Continue walking up until an existing directory is reached.
      }
    }
  }
}

/** Resolves `target` against `root` into one canonical forward-slash path form. */
export function resolvePath(root: string, target: string): string {
  const normRoot = normalizePath(root)
  const slashedTarget = toPosix(target)
  if (WINDOWS_DRIVE.test(slashedTarget) || UNC.test(slashedTarget)) {
    return normalizePath(slashedTarget)
  }
  if (WINDOWS_DRIVE.test(normRoot) || UNC.test(normRoot)) {
    return normalizePath(win32.resolve(normRoot, slashedTarget))
  }
  return normalizePath(posix.resolve(normRoot, slashedTarget))
}

/** Whether normalized `file` is inside normalized `dir`. */
export function isInsideDir(file: string, dir: string): boolean {
  const prefix = dir.endsWith('/') ? dir : `${dir}/`
  return file.startsWith(prefix)
}

function isAbsolutePath(normalized: string): boolean {
  return normalized.startsWith('/') || WINDOWS_DRIVE.test(normalized) || UNC.test(normalized)
}

function relativizeToCanonicalRoot(filePath: string, normRoot: string): string {
  if (!filePath) return filePath
  const normalized = normalizePath(filePath)
  if (!isAbsolutePath(normalized)) return normalized
  const normFile = canonicalPath(normalized)
  if (WINDOWS_DRIVE.test(normFile) || UNC.test(normFile)) {
    if (!WINDOWS_DRIVE.test(normRoot) && !UNC.test(normRoot)) return normFile
    return toPosix(win32.relative(normRoot, normFile))
  }
  if (!normRoot.startsWith('/') || UNC.test(normRoot)) return normFile
  return posix.relative(normRoot, normFile)
}

/** Relativizes an absolute `filePath` against `root` so bundled outputs do not leak build-machine absolute paths. */
export function relativizePath(filePath: string, root: string): string {
  if (!filePath) return filePath
  const normalized = normalizePath(filePath)
  if (!isAbsolutePath(normalized)) return normalized
  return relativizeToCanonicalRoot(normalized, canonicalPath(root))
}

/** Returns a memoized path relativizer that canonicalizes `root` and each distinct `filePath` at most once. */
export function createRelativizer(root: string): (filePath: string) => string {
  const normRoot = canonicalPath(root)
  const cache = new Map<string, string>()
  return (filePath) => {
    const cached = cache.get(filePath)
    if (cached !== undefined) return cached
    const result = relativizeToCanonicalRoot(filePath, normRoot)
    cache.set(filePath, result)
    return result
  }
}
