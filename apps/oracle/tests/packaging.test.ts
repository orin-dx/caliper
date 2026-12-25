import { spawnSync } from 'node:child_process'
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import vm from 'node:vm'
import { afterEach, describe, expect, it } from 'vitest'

const repoRoot = resolve(import.meta.dirname, '../../..')
const napiLoaderPath = join(repoRoot, 'packages/napi/index.js')
const napiPkgJson = JSON.parse(readFileSync(join(repoRoot, 'packages/napi/package.json'), 'utf8'))
const cliWrapperPath = join(repoRoot, 'packages/cli/bin/cli.js')

const tempDirs: string[] = []
function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix))
  tempDirs.push(dir)
  return dir
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()
    if (dir) rmSync(dir, { recursive: true, force: true })
  }
})

function loadNapiInVm(opts: { platform: string; arch: string; musl?: boolean }): () => unknown {
  const source = readFileSync(napiLoaderPath, 'utf8')
  const fakeProcess = {
    platform: opts.platform,
    arch: opts.arch,
    env: {},
    config: { variables: {} },
    report: {
      excludeNetwork: false,
      getReport: () => ({
        header: opts.musl ? {} : { glibcVersionRuntime: '2.39' },
        sharedObjects: opts.musl ? ['/lib/ld-musl-x86_64.so.1'] : [],
      }),
    },
  }
  const fakeRequire = (id: string) => {
    if (id === 'fs') {
      return {
        readFileSync: () => {
          throw new Error('ENOENT')
        },
      }
    }
    if (id === 'child_process') {
      return {
        execSync: () => (opts.musl ? 'musl libc' : 'ldd (GNU libc) 2.39'),
      }
    }
    if (id === './package.json') {
      return napiPkgJson
    }
    const err = new Error(`Cannot find module '${id}'`) as NodeJS.ErrnoException
    err.code = 'MODULE_NOT_FOUND'
    throw err
  }
  const mod = { exports: {} }
  const script = new vm.Script(`(function(require, module, exports, process) {\n${source}\n})`, {
    filename: napiLoaderPath,
  })
  const fn = script.runInNewContext({ Buffer, Error, Object, Array, process: fakeProcess })
  return () => fn(fakeRequire, mod, mod.exports, fakeProcess)
}

function currentCliPlatformPackage(): string | null {
  if (process.platform === 'darwin') {
    if (process.arch === 'arm64') return 'caliper-docgen-darwin-arm64'
    if (process.arch === 'x64') return 'caliper-docgen-darwin-x64'
  }
  if (process.platform === 'linux') {
    const report = process.report?.getReport() as { header?: { glibcVersionRuntime?: string } } | undefined
    const isMusl = !report?.header?.glibcVersionRuntime
    if (!isMusl && process.arch === 'x64') return 'caliper-docgen-linux-x64-gnu'
    if (!isMusl && process.arch === 'arm64') return 'caliper-docgen-linux-arm64-gnu'
  }
  return null
}

describe('packages/napi/index.js unsupported platform errors', () => {
  it('explains Windows is unsupported with WSL guidance instead of lockfile deletion', () => {
    const run = loadNapiInVm({ platform: 'win32', arch: 'x64' })
    let caught: Error | undefined
    try {
      run()
    } catch (err) {
      caught = err as Error
    }
    expect(caught).toBeInstanceOf(Error)
    expect(caught?.message).toContain('Unsupported platform for caliper-docgen-napi: win32-x64')
    expect(caught?.message).toContain('WSL')
    expect(caught?.message).not.toContain('package-lock.json')
    expect(caught?.message).not.toContain('node_modules')
  })

  it('distinguishes Linux musl from supported Linux glibc', () => {
    const run = loadNapiInVm({ platform: 'linux', arch: 'x64', musl: true })
    let caught: Error | undefined
    try {
      run()
    } catch (err) {
      caught = err as Error
    }
    expect(caught).toBeInstanceOf(Error)
    expect(caught?.message).toContain('Unsupported platform for caliper-docgen-napi: linux-x64-musl')
    expect(caught?.message).toContain('Linux glibc')
    expect(caught?.message).not.toContain('package-lock.json')
  })

  it('preserves underlying load errors on supported platforms', () => {
    const run = loadNapiInVm({ platform: 'darwin', arch: 'arm64' })
    let caught: (Error & { cause?: unknown }) | undefined
    try {
      run()
    } catch (err) {
      caught = err as Error & { cause?: unknown }
    }
    expect(caught).toBeInstanceOf(Error)
    expect(caught?.message).toContain('Cannot find native binding for darwin-arm64')
    expect(caught?.message).not.toContain('package-lock.json')
    expect(caught?.cause).toBeInstanceOf(Error)
  })
})

describe('packages/cli/bin/cli.js wrapper behavior', () => {
  it('advises cargo build -p caliper-docgen instead of pnpm run build:napi when binary is missing', () => {
    const dir = makeTempDir('caliper-cli-missing-')
    const binDir = join(dir, 'node_modules/caliper-docgen/bin')
    mkdirSync(binDir, { recursive: true })
    const installedWrapper = join(binDir, 'cli.js')
    copyFileSync(cliWrapperPath, installedWrapper)

    const result = spawnSync(process.execPath, [installedWrapper], { encoding: 'utf8' })
    expect(result.status).toBe(1)
    expect(result.stderr).toContain('cargo build -p caliper-docgen')
    expect(result.stderr).not.toContain('pnpm run build:napi')
  })

  it('preserves child signal termination', () => {
    const pkg = currentCliPlatformPackage()
    expect(pkg).not.toBeNull()
    const dir = makeTempDir('caliper-cli-signal-')
    const binDir = join(dir, 'node_modules/caliper-docgen/bin')
    const platformDir = join(dir, 'node_modules', pkg as string)
    mkdirSync(binDir, { recursive: true })
    mkdirSync(platformDir, { recursive: true })

    const installedWrapper = join(binDir, 'cli.js')
    copyFileSync(cliWrapperPath, installedWrapper)
    writeFileSync(join(platformDir, 'package.json'), JSON.stringify({ name: pkg, version: '0.11.0' }))
    const fakeBin = join(platformDir, 'caliper-docgen')
    writeFileSync(fakeBin, '#!/bin/sh\nkill -TERM $$\n')
    chmodSync(fakeBin, 0o755)

    const result = spawnSync(process.execPath, [installedWrapper], { encoding: 'utf8' })
    expect(result.signal).toBe('SIGTERM')
    expect(result.status).toBeNull()
  })
})
