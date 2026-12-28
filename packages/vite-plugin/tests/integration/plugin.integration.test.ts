// Layer 2 — integration tests, against the REAL caliper-docgen-napi native
// binding (never mocked here — see tests/unit/plugin.test.ts for the mocked
// unit tier). Requires a locally-built `.node` binary
// (`pnpm --filter caliper-docgen-napi build:napi`); auto-skips the whole
// file when one isn't available, so a fresh checkout without the native
// toolchain doesn't fail. Set NAPI_BINARY_AVAILABLE=false to force-skip
// regardless of whether a binary happens to be present.
//
// Run via `pnpm test:integration` (a separate vitest config, pool: 'forks').

import { describe, it, expect, afterEach } from 'vitest'
import { build, createServer, type ViteDevServer } from 'vite'
import * as fs from 'node:fs'
import * as os from 'node:os'
import * as path from 'node:path'
import { fileURLToPath } from 'node:url'
import { caliperDocgen } from '../../src/index.js'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const FIXTURES_ROOT = path.join(__dirname, 'fixtures')

/** A component's props as prop name to prop id, merged from the prop sets it lists. */
function propIds(
  tables: { propSets: Record<string, Record<string, string>> },
  component: { props: string[] },
): Record<string, string> {
  return Object.assign({}, ...component.props.map((set) => tables.propSets[set]))
}

let napiAvailable = false
try {
  await import('caliper-docgen-napi')
  napiAvailable = true
} catch {
  napiAvailable = false
}

// CI builds the binary and sets this, so a missing or unloadable binary fails instead of skipping.
if (!napiAvailable && process.env.NAPI_BINARY_REQUIRED === 'true') {
  throw new Error('caliper-docgen-napi did not load; build it with `pnpm --filter caliper-docgen-napi build:napi`')
}

const shouldRun = napiAvailable && process.env.NAPI_BINARY_AVAILABLE !== 'false'

// Vite's SSR module graph caches a transformed module by id — a plain
// repeated ssrLoadModule call keeps returning the FIRST (often still-empty,
// pre-cold-extraction) result forever, never re-invoking the plugin's load()
// hook to pick up currentOutput's latest state. invalidateAll() forces a
// fresh transform on every call, which is what makes polling for the real
// async cold-extraction result actually work.
async function loadVirtualModule(server: ViteDevServer): Promise<any> {
  server.moduleGraph.invalidateAll()
  const mod = await server.ssrLoadModule('virtual:caliper-docgen')
  return mod.default
}

/** A throwaway project holding `files`; its real path, since the native side reports canonical paths. */
function tempProject(files: Record<string, string>, tempDirs: string[]): string {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'caliper-vite-')))
  tempDirs.push(root)
  for (const [name, body] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(root, name)), { recursive: true })
    fs.writeFileSync(path.join(root, name), body)
  }
  return root
}

/** Copies the read-only fixture directory into an isolated temp dir so tests never mutate git-tracked files. */
function copyFixtures(tempDirs: string[]): string {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'caliper-vite-fixtures-')))
  tempDirs.push(root)
  fs.cpSync(FIXTURES_ROOT, root, { recursive: true })
  return root
}

async function waitForComponents(server: ViteDevServer, timeoutMs = 5000): Promise<any> {
  const start = Date.now()
  while (Date.now() - start < timeoutMs) {
    const data = await loadVirtualModule(server)
    if (Object.keys(data.components).length > 0) return data
    await new Promise((resolve) => setTimeout(resolve, 20))
  }
  throw new Error(`waitForComponents: no components populated within ${timeoutMs}ms`)
}

describe.skipIf(!shouldRun)('caliperDocgen (integration, real native binding)', () => {
  let server: ViteDevServer | undefined
  const tempDirs: string[] = []

  afterEach(async () => {
    if (server) {
      await server.close()
      server = undefined
    }
    for (const dir of tempDirs.splice(0)) {
      fs.rmSync(dir, { recursive: true, force: true })
    }
  })

  it('resolves the virtual module with real extracted data for a real fixture file', async () => {
    const root = copyFixtures(tempDirs)
    server = await createServer({
      configFile: false,
      root,
      server: { middlewareMode: true },
      plugins: [caliperDocgen({ srcDirs: ['src'] })],
    })

    const data = await waitForComponents(server)

    expect(data.components).toHaveProperty('Button')
    const button = data.components.Button
    expect(button.filePath).toBe('src/Button.tsx')
    const ids = propIds(data, button)
    expect(Object.keys(ids).toSorted()).toEqual(['label', 'onClick', 'variant'])
    const prop = (name: string) => data.props[ids[name]]
    expect(prop('label').required).toBe(true)
    expect(prop('variant').required).toBe(false)
    // The NAPI boundary's ParsedProp.defaultValue.value carries the prop's
    // source-text literal verbatim, quotes included — not a bare JS string.
    expect(prop('variant').defaultValue?.value).toBe("'primary'")
  })

  it('re-extracts real prop changes via a direct hotUpdate call against the real binding', async () => {
    const root = copyFixtures(tempDirs)
    const buttonFile = path.join(root, 'src/Button.tsx')
    const plugin = caliperDocgen({ srcDirs: ['src'] })
    server = await createServer({
      configFile: false,
      root,
      server: { middlewareMode: true },
      plugins: [plugin],
    })

    await waitForComponents(server)

    // Real edit to the copied fixture file — a genuinely new prop.
    fs.writeFileSync(
      buttonFile,
      `export interface ButtonProps {
  label: string
  disabled?: boolean
}
export function Button({ label, disabled = false }: ButtonProps) {
  return <button disabled={disabled}>{label}</button>
}
`,
    )

    const hotSend: Array<{ event: string; data: unknown }> = []
    const ctx = {
      environment: {
        name: 'client',
        hot: { send: (event: string, data: unknown) => hotSend.push({ event, data }) },
      },
    }
    await (plugin.hotUpdate as any).call(ctx, {
      file: buttonFile,
      type: 'update',
      modules: [],
      timestamp: Date.now(),
      read: async () => fs.readFileSync(buttonFile, 'utf8'),
      server,
    })

    const updateEvent = hotSend.find((e) => e.event === 'caliper-docgen:update')
    expect(updateEvent).toBeDefined()
    const payload = updateEvent!.data as any
    const updated = payload.updatedComponents[0]
    expect(updated.displayName).toBe('Button')
    const updatedIds = propIds(payload, updated)
    expect(Object.keys(updatedIds).toSorted()).toEqual(['disabled', 'label'])
    expect(payload.props[updatedIds.disabled].defaultValue?.value).toBe('false')

    const data = await loadVirtualModule(server)
    expect(Object.keys(propIds(data, data.components.Button)).toSorted()).toEqual(['disabled', 'label'])
  })

  it('serves dependency edits and deletions through the virtual module and the update event', async () => {
    const root = tempProject(
      {
        'src/types.ts': 'export interface ButtonProps { label: string }\n',
        'src/Button.tsx':
          "import type { ButtonProps } from './types'\nexport function Button(props: ButtonProps) { return null }\n",
        'src/Card.tsx': 'export function Card(props: { title: string }) { return null }\n',
      },
      tempDirs,
    )
    const plugin = caliperDocgen({ srcDirs: ['src'] })
    server = await createServer({ configFile: false, root, server: { middlewareMode: true }, plugins: [plugin] })
    await waitForComponents(server)
    const client = server.environments.client
    const sent: any[] = []
    const ctx = {
      environment: {
        name: 'client',
        hot: { send: (event: string, data: unknown) => event === 'caliper-docgen:update' && sent.push(data) },
        moduleGraph: client.moduleGraph,
      },
    }
    const change = (file: string) =>
      (plugin.hotUpdate as any).call(ctx, { file, type: 'update', modules: [], timestamp: Date.now(), server })

    fs.writeFileSync(path.join(root, 'src/types.ts'), 'export interface ButtonProps { label: string; size?: number }\n')
    await change(path.join(root, 'src/types.ts'))
    fs.rmSync(path.join(root, 'src/Card.tsx'))
    await change(path.join(root, 'src/Card.tsx'))

    expect(sent.map(({ updatedKeys, removedKeys }) => ({ updatedKeys, removedKeys }))).toEqual([
      { updatedKeys: ['Button'], removedKeys: [] },
      { updatedKeys: [], removedKeys: ['Card'] },
    ])
    const data = await loadVirtualModule(server)
    expect(Object.keys(data.components)).toEqual(['Button'])
    expect(Object.keys(propIds(data, data.components.Button)).toSorted()).toEqual(['label', 'size'])
  })

  it('bundles the extracted output into a production build', async () => {
    const root = tempProject(
      {
        'src/Button.tsx': 'export function Button(props: { label: string }) { return null }\n',
        'index.js': "import docs from 'virtual:caliper-docgen'\nexport default docs\n",
      },
      tempDirs,
    )

    const result = (await build({
      configFile: false,
      root,
      logLevel: 'silent',
      build: { write: false, lib: { entry: path.join(root, 'index.js'), formats: ['es'], fileName: 'docs' } },
      plugins: [caliperDocgen({ srcDirs: ['src'] })],
    })) as any

    const code: string = result[0].output[0].code
    const { default: docs } = await import(`data:text/javascript,${encodeURIComponent(code)}`)
    expect(docs.components.Button.displayName).toBe('Button')
    expect(docs.components.Button.filePath).toBe('src/Button.tsx')
  })

  it('assigns __docgenInfo to each component in a production build with injectDocgenInfo', async () => {
    const root = tempProject(
      {
        'src/Button.tsx':
          "interface Props {\n  label: string\n  size?: 'sm' | 'lg'\n}\n\n/** Presses. */\nexport function Button(props: Props) {\n  return null\n}\n",
        'index.js': "export { Button as default } from './src/Button.tsx'\n",
      },
      tempDirs,
    )

    const result = (await build({
      configFile: false,
      root,
      logLevel: 'silent',
      build: {
        write: false,
        minify: false,
        lib: { entry: path.join(root, 'index.js'), formats: ['es'], fileName: 'docs' },
      },
      plugins: [caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })],
    })) as any

    const code: string = result[0].output[0].code
    const { default: Button } = await import(`data:text/javascript,${encodeURIComponent(code)}`)
    const parent = { name: 'Props', fileName: 'src/Button.tsx' }
    expect(Button.__docgenInfo).toEqual({
      displayName: 'Button',
      description: 'Presses.',
      props: {
        label: {
          name: 'label',
          type: { name: 'string' },
          required: true,
          defaultValue: null,
          description: '',
          parent,
        },
        size: {
          name: 'size',
          type: { name: 'enum', raw: '"sm" | "lg"', value: [{ value: '"sm"' }, { value: '"lg"' }] },
          required: false,
          defaultValue: null,
          description: '',
          parent,
        },
      },
      methods: [],
      tags: {},
      composes: [],
    })
  })

  it('closes the real NAPI session when the server closes', async () => {
    const root = copyFixtures(tempDirs)
    server = await createServer({
      configFile: false,
      root,
      server: { middlewareMode: true },
      plugins: [caliperDocgen({ srcDirs: ['src'] })],
    })
    await waitForComponents(server)

    await expect(server.close()).resolves.toBeUndefined()
    server = undefined
  })
})
