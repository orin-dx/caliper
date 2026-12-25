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
