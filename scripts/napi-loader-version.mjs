#!/usr/bin/env node
// Post-processes the generated `packages/napi/index.js` loader after `napi build`:
// 1. Replaces literal package versions (NAPI-RS 3.13 compares one with `__napiStripBuildMetadata(...)`) with
//    `require('./package.json').version` so version bumps never leave stale pins (`scripts/check-packaging.mjs`
//    enforces this).
// 2. Replaces NAPI-RS's generic lockfile-deletion load error with an explicit unsupported-platform
//    check (with WSL guidance for Windows and a clear musl/glibc distinction) before optional
//    dependency troubleshooting on supported platforms.
import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const loaderPath = join(dirname(fileURLToPath(import.meta.url)), '..', 'packages/napi/index.js')
const version = "require('./package.json').version"
const source = readFileSync(loaderPath, 'utf8')

const defaultLoadFailure = `if (!nativeBinding) {
  if (loadErrors.length > 0) {
    const error = new Error(
      \`Cannot find native binding. \` +
        \`npm has a bug related to optional dependencies (https://github.com/npm/cli/issues/4828). \` +
        'Please try \`npm i\` again after removing both package-lock.json and node_modules directory.',
    )
    // assign instead of the \`new Error(message, { cause })\` options form,
    // which Node < 16.9 silently ignores
    error.cause = createLoadErrorChain(loadErrors)
    throw error
  }
  throw new Error(\`Failed to load native binding\`)
}`

const patchedLoadFailure = `if (!nativeBinding) {
  const supported =
    (process.platform === 'darwin' && (process.arch === 'arm64' || process.arch === 'x64')) ||
    (process.platform === 'linux' && (process.arch === 'arm64' || process.arch === 'x64') && !isMusl())
  if (!process.env.NAPI_RS_NATIVE_LIBRARY_PATH && !supported) {
    const target =
      process.platform === 'linux' && isMusl()
        ? \`linux-\${process.arch}-musl\`
        : \`\${process.platform}-\${process.arch}\`
    const wslHint = process.platform === 'win32' ? ' On Windows, run inside WSL.' : ''
    throw new Error(
      \`Unsupported platform for caliper-docgen-napi: \${target}. \` +
        \`Prebuilt native bindings are only shipped for macOS (arm64, x64) and Linux glibc (arm64, x64).\${wslHint}\`,
    )
  }
  if (loadErrors.length > 0) {
    const error = new Error(
      \`Cannot find native binding for \${process.platform}-\${process.arch}. \` +
        \`Ensure your package manager installed the optional dependency for this platform (for example without --omit=optional).\`,
    )
    // assign instead of the \`new Error(message, { cause })\` options form,
    // which Node < 16.9 silently ignores
    error.cause = createLoadErrorChain(loadErrors)
    throw error
  }
  throw new Error(\`Failed to load native binding\`)
}`

let rewritten = source
  .replace(/(bindingPackageVersion\)?) !== '[^']+'/g, `$1 !== ${version}`)
  .replace(
    /expected [^\s$]+ but got \$\{bindingPackageVersion\}/g,
    `expected \${${version}} but got \${bindingPackageVersion}`,
  )

if (rewritten.includes(defaultLoadFailure)) {
  rewritten = rewritten.replace(defaultLoadFailure, patchedLoadFailure)
} else if (!rewritten.includes(patchedLoadFailure)) {
  throw new Error('packages/napi/index.js load-failure block did not match expected NAPI-RS template')
}

if (rewritten !== source) writeFileSync(loaderPath, rewritten)
