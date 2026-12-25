#!/usr/bin/env node
// Thin wrapper — finds the right platform binary and execs it, forwarding argv/stdio/exit
// code untouched. All actual CLI behavior (arg parsing, output formatting, RDT/Storybook
// serialization, exit codes) lives in crates/cli. This file must never grow logic that
// duplicates it — see packages/napi/index.js for the same pattern applied to the native
// addon.
'use strict'

const { existsSync } = require('node:fs')
const { constants: osConstants } = require('node:os')
const { join, sep } = require('node:path')
const { spawnSync } = require('node:child_process')

const BINARY_NAME = 'caliper-docgen'

function platformPackageName() {
  const { platform, arch } = process
  if (platform === 'darwin') {
    if (arch === 'arm64') return 'caliper-docgen-darwin-arm64'
    if (arch === 'x64') return 'caliper-docgen-darwin-x64'
  }
  if (platform === 'linux') {
    const isMusl = !process.report?.getReport()?.header?.glibcVersionRuntime
    if (arch === 'x64' && !isMusl) return 'caliper-docgen-linux-x64-gnu'
    if (arch === 'arm64' && !isMusl) return 'caliper-docgen-linux-arm64-gnu'
  }
  return null
}

// True only when this file runs from a checkout of this repository. An installed copy sits
// under node_modules, where `../../../target` is the user's own project and may hold an
// unrelated or stale build.
function insideRepoCheckout() {
  const repoRoot = join(__dirname, '../../..')
  return (
    !__dirname.split(sep).includes('node_modules') &&
    existsSync(join(repoRoot, 'crates/cli/Cargo.toml')) &&
    existsSync(join(repoRoot, 'packages/cli/bin/cli.js'))
  )
}

function findBinary() {
  // Dev-local: this monorepo's own cargo build output, checked first so contributors
  // building from source don't need the platform package published at all.
  if (insideRepoCheckout()) {
    const devCandidates = [
      join(__dirname, '../../../target/release', BINARY_NAME),
      join(__dirname, '../../../target/debug', BINARY_NAME),
    ]
    const devFound = devCandidates.find((p) => existsSync(p))
    if (devFound) return devFound
  }

  const pkg = platformPackageName()
  if (!pkg) return null
  try {
    // The platform package's own entry point is the binary path itself (see its package.json).
    return require.resolve(`${pkg}/${BINARY_NAME}`)
  } catch {
    return null
  }
}

const binary = findBinary()
if (!binary) {
  const pkg = platformPackageName()
  const wslHint = process.platform === 'win32' ? ' On Windows, run inside WSL.' : ''
  process.stderr.write(
    `caliper-docgen: native binary not found.\n${
      pkg
        ? `Expected it via the optional dependency '${pkg}' — make sure your package manager installs ` +
          `optionalDependencies for your platform (${process.platform}-${process.arch}), or run ` +
          `'cargo build -p caliper-docgen' if developing this repo directly.\n`
        : `Unsupported platform: ${process.platform}-${process.arch}.${wslHint}\n`
    }`,
  )
  process.exit(1)
}

const result = spawnSync(binary, process.argv.slice(2), { stdio: 'inherit' })
if (result.error) {
  process.stderr.write(`caliper-docgen: failed to run native binary: ${result.error.message}\n`)
  process.exit(1)
}
if (result.signal) {
  process.kill(process.pid, result.signal)
  const signalNumber = osConstants.signals[result.signal]
  process.exit(typeof signalNumber === 'number' ? 128 + signalNumber : 1)
}
process.exit(result.status ?? 1)
