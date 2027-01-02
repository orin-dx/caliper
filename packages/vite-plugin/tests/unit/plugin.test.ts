import * as fs from 'node:fs'
import * as os from 'node:os'
import * as path from 'node:path'
import { createServer, parseAst } from 'vite'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { ComponentFiles, jsonExpression, resolveDocgenTarget } from '../../src/docgen-info.js'
import { createRelativizer, relativizePath } from '../../src/paths.js'
import { SUPPORTED_SCHEMA_VERSION } from '../../src/schema.js'

const SNAPSHOT = JSON.stringify({
  schemaVersion: SUPPORTED_SCHEMA_VERSION,
  components: {
    Button: {
      displayName: 'Button',
      filePath: '/project/src/Button.tsx',
      exports: [{ name: 'Button', members: [] }],
    },
  },
  props: {},
  propSets: {},
  nameLists: {},
  enums: {},
  diagnostics: [],
  stats: {},
})

const RELATIVIZED_SNAPSHOT = JSON.stringify({
  schemaVersion: SUPPORTED_SCHEMA_VERSION,
  components: {
    Button: {
      displayName: 'Button',
      filePath: 'src/Button.tsx',
      exports: [{ name: 'Button', members: [] }],
    },
  },
  props: {},
  propSets: {},
  nameLists: {},
  enums: {},
  diagnostics: [],
  stats: {},
})

const component = (
  displayName: string,
  description = '',
  exports = [{ name: displayName, members: [] as string[] }],
) => ({
  displayName,
  filePath: `/project/src/${displayName}.tsx`,
  props: {},
  inheritance: [],
  notableInherited: {},
  description,
  discriminantProp: null,
  composes: [],
  tags: {},
  methods: [],
  exports,
})

const update = (revision: number, updated: string[], removed: string[] = [], description = '') =>
  JSON.stringify({
    schemaVersion: SUPPORTED_SCHEMA_VERSION,
    revision,
    updatedComponents: updated.map((name) => component(name, description)),
    props: {},
    propSets: {},
    nameLists: {},
    updatedKeys: updated,
    removedKeys: removed,
    affectedFiles: [],
    diagnostics: [],
    removedDiagnostics: [],
    durationMs: 1,
  })

// Mock BEFORE importing plugin — vi.mock is hoisted by Vitest
vi.mock('caliper-docgen-napi', () => ({
  createSession: vi.fn().mockReturnValue(42),
  initializeSession: vi.fn(),
  extractFileIncremental: vi.fn(),
  closeSession: vi.fn(),
  sessionDocgenInfo: vi.fn(),
  sessionRefine: vi.fn().mockResolvedValue(null),
  resolutionConfigFiles: vi.fn(() => ['/project/tsconfig.json']),
  isResolutionConfig: vi.fn((_session: number, file: string) => file === '/project/tsconfig.json'),
}))

import { caliperDocgen } from '../../src/index.js'
import * as napi from 'caliper-docgen-napi'

/** A Rollup/Vite plugin context whose `error` throws like the real one. */
const pluginContext = () => ({
  error: vi.fn((message: string) => {
    throw new Error(message)
  }),
  addWatchFile: vi.fn(),
  parse: (code: string) => parseAst(code),
})

/** A dev server whose client environment sends HMR events through `send`. */
const server = ({ send }: { send: (event: string, data?: unknown) => void }) => ({
  environments: { client: { hot: { send } } },
  watcher: { add: vi.fn() },
})

describe('caliperDocgen', () => {
  let plugin: ReturnType<typeof caliperDocgen>

  beforeEach(() => {
    vi.clearAllMocks()
    ;(napi.initializeSession as any).mockResolvedValue(SNAPSHOT)
    ;(napi.extractFileIncremental as any).mockResolvedValue(update(2, ['Button']))
    plugin = caliperDocgen({ srcDirs: ['src'] })
    // Simulate Vite calling configResolved
    ;(plugin.configResolved as Function)({ root: '/project' })
  })

  // ── resolveId ──────────────────────────────────────────────────────────────

  describe('resolveId', () => {
    it('resolves the virtual module id', () => {
      const result = (plugin.resolveId as Function)('virtual:caliper-docgen')
      expect(result).toBe('\0virtual:caliper-docgen')
    })

    it('returns undefined for unrelated ids', () => {
      expect((plugin.resolveId as Function)('react')).toBeUndefined()
      expect((plugin.resolveId as Function)('./Button.tsx')).toBeUndefined()
    })
  })

  // ── load ───────────────────────────────────────────────────────────────────

  describe('load', () => {
    it("serves the session's current output with relativized paths", async () => {
      const code = await (plugin.load as Function).call(pluginContext(), '\0virtual:caliper-docgen')
      expect(code).toBe(`export default ${jsonExpression(RELATIVIZED_SNAPSHOT)}`)
      expect(code).not.toContain('/project/')
      expect(napi.initializeSession).toHaveBeenCalledWith(42, expect.objectContaining({ srcDirs: ['/project/src'] }))
    })

    it('preserves own "__proto__" properties in the virtual module output', async () => {
      const protoSnapshot = JSON.stringify({
        schemaVersion: SUPPORTED_SCHEMA_VERSION,
        components: {},
        props: JSON.parse('{"__proto__":{"name":"__proto__"}}'),
        propSets: {},
        nameLists: {},
        enums: {},
        diagnostics: [],
        stats: {},
      })
      ;(napi.initializeSession as any).mockResolvedValueOnce(protoSnapshot)
      const code: string = await (plugin.load as Function).call(pluginContext(), '\0virtual:caliper-docgen')
      const evaluated = new Function(`return ${code.replace(/^export default /, '')}`)()
      expect(Object.keys(evaluated.props)).toEqual(['__proto__'])
      expect(Object.hasOwn(evaluated.props, '__proto__')).toBe(true)
      expect(Object.getPrototypeOf(evaluated.props)).toBe(Object.prototype)
    })

    it('returns undefined for other ids', async () => {
      expect(await (plugin.load as Function).call(pluginContext(), '\0other')).toBeUndefined()
      expect(await (plugin.load as Function).call(pluginContext(), 'virtual:caliper-docgen')).toBeUndefined()
    })

    it('fails the module load when extraction fails', async () => {
      ;(napi.initializeSession as any).mockRejectedValueOnce(new Error('boom'))
      const ctx = pluginContext()
      await expect((plugin.load as Function).call(ctx, '\0virtual:caliper-docgen')).rejects.toThrow(
        '[caliper-docgen] extraction failed: Error: boom',
      )
    })
  })

  // ── configResolved ─────────────────────────────────────────────────────────

  describe('configResolved', () => {
    it('creates a NAPI session with resolved absolute src dirs', () => {
      expect(napi.createSession).toHaveBeenCalledWith(expect.objectContaining({ srcDirs: ['/project/src'] }))
    })

    it('asks the checker by default, and for every component only once the structural output is out', () => {
      expect(napi.createSession).toHaveBeenCalledWith(
        expect.objectContaining({ checker: undefined, semanticWaitMs: 10_000 }),
      )
    })

    it('keeps the session structural with `checker: false`, which never asks to refine it', async () => {
      vi.clearAllMocks()
      const structural = caliperDocgen({ srcDirs: ['src'], checker: false })
      ;(structural.configResolved as Function)({ root: '/project', command: 'build' })
      await (structural.buildStart as Function).call(pluginContext())

      expect(napi.createSession).toHaveBeenCalledWith(expect.objectContaining({ checker: false }))
      expect(napi.sessionRefine).not.toHaveBeenCalled()
    })

    it('refuses a `checker` that is not true or false', () => {
      expect(() => caliperDocgen({ srcDirs: ['src'], checker: 'off' as any })).toThrow(
        '[caliper-docgen] checker is "off", expected true or false',
      )
    })

    // createSession runs synchronously inside configResolved. Per the Rust
    // binding's own contract this can legitimately throw (a bad htmlAttributes
    // value, malformed option JSON reaching the NAPI boundary) — it must
    // surface as a clear, prefixed error rather than a raw native stack
    // trace or a silently-undefined sessionId that breaks every later hook.

    it('logs and rethrows when createSession throws', () => {
      const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {})
      const boom = new Error('invalid htmlAttributes')
      ;(napi.createSession as any).mockImplementationOnce(() => {
        throw boom
      })
      const p = caliperDocgen({ srcDirs: ['src'] })
      expect(() => (p.configResolved as Function)({ root: '/project' })).toThrow(boom)
      expect(consoleError).toHaveBeenCalledWith('[caliper-docgen] createSession failed:', boom)
      consoleError.mockRestore()
    })
  })

  // ── configureServer ────────────────────────────────────────────────────────

  describe('configureServer', () => {
    it('runs the cold extraction and announces components with schema v8 tables', async () => {
      const richSnapshot = JSON.stringify({
        schemaVersion: SUPPORTED_SCHEMA_VERSION,
        components: {
          Button: {
            displayName: 'Button',
            filePath: '/project/src/Button.tsx',
            props: ['ps1'],
            inheritance: [
              {
                typeName: 'BaseProps',
                fileName: '/project/src/types.ts',
                omitted: 'nl1',
                htmlElement: null,
                totalProps: 1,
              },
            ],
            exports: [{ name: 'Button', members: [] }],
          },
        },
        props: {
          p1: {
            name: 'label',
            type: { kind: 'string' },
            required: true,
            defaultValue: null,
            description: '',
            tags: {},
            parent: { name: 'ButtonProps', fileName: '/project/src/Button.tsx' },
            declarations: [{ name: 'ButtonProps', fileName: '/project/src/Button.tsx' }],
          },
        },
        propSets: { ps1: { label: 'p1' } },
        nameLists: { nl1: ['className'] },
        enums: {},
        diagnostics: [],
        stats: {},
      })
      ;(napi.initializeSession as any).mockResolvedValueOnce(richSnapshot)
      const send = vi.fn()
      ;(plugin.configureServer as Function)(server({ send }))
      await vi.waitUntil(() => send.mock.calls.length > 0)
      expect(napi.initializeSession).toHaveBeenCalledWith(42, expect.objectContaining({ srcDirs: ['/project/src'] }))
      expect(send).toHaveBeenCalledWith('caliper-docgen:ready', {
        components: {
          Button: {
            displayName: 'Button',
            filePath: 'src/Button.tsx',
            props: ['ps1'],
            inheritance: [
              {
                typeName: 'BaseProps',
                fileName: 'src/types.ts',
                omitted: 'nl1',
                htmlElement: null,
                totalProps: 1,
              },
            ],
            exports: [{ name: 'Button', members: [] }],
          },
        },
        props: {
          p1: {
            name: 'label',
            type: { kind: 'string' },
            required: true,
            defaultValue: null,
            description: '',
            tags: {},
            parent: { name: 'ButtonProps', fileName: 'src/Button.tsx' },
            declarations: [{ name: 'ButtonProps', fileName: 'src/Button.tsx' }],
          },
        },
        propSets: { ps1: { label: 'p1' } },
        nameLists: { nl1: ['className'] },
      })
    })

    it('watches the tsconfigs, package.json files and lockfiles that decide how imports resolve', () => {
      const devServer = server({ send: vi.fn() })
      ;(plugin.configureServer as Function)(devServer)
      expect(napi.resolutionConfigFiles).toHaveBeenCalledWith(42)
      expect(devServer.watcher.add).toHaveBeenCalledWith(['/project/tsconfig.json'])
    })

    // Vite runs functions returned from configureServer as post-middleware hooks during startup, not on shutdown.
    it('does not return a post-middleware hook that closes the session during startup', async () => {
      const returned = (plugin.configureServer as Function)(server({ send: vi.fn() }))
      await vi.waitUntil(() => (napi.initializeSession as any).mock.calls.length > 0)

      expect(returned).toBeUndefined()
      expect(napi.closeSession).not.toHaveBeenCalled()
    })
  })

  // ── real Vite dev server lifecycle ─────────────────────────────────────────

  describe('Vite dev server lifecycle', () => {
    it('keeps the session alive through createServer() and transform(), and closes it on server.close()', async () => {
      const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'caliper-vite-lifecycle-')))
      const buttonPath = path.join(root, 'src', 'Button.tsx')
      fs.mkdirSync(path.dirname(buttonPath), { recursive: true })
      fs.writeFileSync(buttonPath, 'export function Button() { return null }\n')

      const liveSessions = new Set<number>()
      let nextId = 100
      ;(napi.createSession as any).mockImplementation(() => {
        const id = ++nextId
        liveSessions.add(id)
        return id
      })
      ;(napi.closeSession as any).mockImplementation((id: number) => {
        liveSessions.delete(id)
      })
      ;(napi.resolutionConfigFiles as any).mockReturnValue([])
      ;(napi.initializeSession as any).mockImplementation(async (id: number) => {
        if (!liveSessions.has(id)) throw new Error('unknown or closed session')
        return JSON.stringify({
          schemaVersion: SUPPORTED_SCHEMA_VERSION,
          components: {
            Button: { displayName: 'Button', filePath: buttonPath, exports: [{ name: 'Button', members: [] }] },
          },
          enums: {},
          diagnostics: [],
          stats: {},
        })
      })
      ;(napi.sessionDocgenInfo as any).mockImplementation(async (id: number, keys: string[]) => {
        if (!liveSessions.has(id)) throw new Error('unknown or closed session')
        return JSON.stringify(
          Object.fromEntries(
            keys.map((key) => [
              key,
              { displayName: key, description: '', props: {}, methods: [], tags: {}, composes: [] },
            ]),
          ),
        )
      })

      let devServer: Awaited<ReturnType<typeof createServer>> | undefined
      try {
        devServer = await createServer({
          configFile: false,
          root,
          logLevel: 'silent',
          server: { middlewareMode: true },
          plugins: [caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })],
        })

        expect(napi.closeSession).not.toHaveBeenCalled()
        expect(liveSessions.has(101)).toBe(true)

        const transformed = await devServer.environments.client.transformRequest('/src/Button.tsx')
        expect(transformed?.code).toContain('Button.__docgenInfo = JSON.parse(')
        expect(napi.sessionDocgenInfo).toHaveBeenCalledWith(101, ['Button'])

        await devServer.close()
        devServer = undefined

        expect(liveSessions.has(101)).toBe(false)
        expect(napi.closeSession).toHaveBeenCalledTimes(1)
        expect(napi.closeSession).toHaveBeenCalledWith(101)
      } finally {
        if (devServer) await devServer.close()
        fs.rmSync(root, { recursive: true, force: true })
        ;(napi.createSession as any).mockReturnValue(42)
        ;(napi.closeSession as any).mockImplementation(() => {})
        ;(napi.resolutionConfigFiles as any).mockImplementation(() => ['/project/tsconfig.json'])
        ;(napi.sessionDocgenInfo as any).mockImplementation(async () => '{}')
      }
    })
  })

  // ── hotUpdate ──────────────────────────────────────────────────────────────

  describe('hotUpdate', () => {
    const virtualModule = { id: '\0virtual:caliper-docgen' }

    const clientEnv = (withVirtualModule = false) => ({
      warn: vi.fn(),
      environment: {
        name: 'client',
        hot: { send: vi.fn() },
        moduleGraph: {
          getModuleById: vi.fn((id: string) =>
            withVirtualModule && id === virtualModule.id ? virtualModule : undefined,
          ),
          invalidateModule: vi.fn(),
        },
      },
    })

    const changedModule = { id: '/project/src/Button.tsx' }
    const makeOpts = (file: string) => ({
      file,
      type: 'update' as const,
      modules: [changedModule],
      timestamp: 1000,
      read: vi.fn().mockResolvedValue(''),
      server: {} as any,
    })

    const sentUpdates = (ctx: ReturnType<typeof clientEnv>) =>
      ctx.environment.hot.send.mock.calls.filter(([event]) => event === 'caliper-docgen:update').map(([, data]) => data)

    describe('with the checker', () => {
      const descriptions = (ctx: ReturnType<typeof clientEnv>) =>
        sentUpdates(ctx).map((sent) => [sent.revision, sent.updatedComponents[0].description])

      it("sends the structural update first and the checker's after it, at the same revision", async () => {
        ;(napi.extractFileIncremental as any).mockResolvedValueOnce(update(2, ['Button'], [], 'structural'))
        ;(napi.sessionRefine as any).mockResolvedValueOnce(update(2, ['Button'], [], 'checker'))
        const ctx = clientEnv(true)

        const result = await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))

        // The change is answered before the checker is: the hook returned with only the structural update sent.
        expect(descriptions(ctx)).toEqual([[2, 'structural']])
        expect(result).toEqual([changedModule, virtualModule])
        await vi.waitFor(() => expect(sentUpdates(ctx)).toHaveLength(2))
        expect(descriptions(ctx)).toEqual([
          [2, 'structural'],
          [2, 'checker'],
        ])
        expect(sentUpdates(ctx)[1].file).toBe('src/Button.tsx')
        expect(ctx.environment.moduleGraph.invalidateModule).toHaveBeenCalledWith(virtualModule)
      })

      it('asks again for what the checker was too slow for until it answers nothing more', async () => {
        ;(napi.extractFileIncremental as any).mockResolvedValueOnce(update(2, ['Button'], [], 'structural'))
        ;(napi.sessionRefine as any)
          .mockResolvedValueOnce(update(2, ['Button'], [], 'checker one'))
          .mockResolvedValueOnce(update(2, ['Button'], [], 'checker two'))
        const ctx = clientEnv(true)

        await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))
        await vi.waitFor(() => expect(sentUpdates(ctx)).toHaveLength(3))

        expect(descriptions(ctx)).toEqual([
          [2, 'structural'],
          [2, 'checker one'],
          [2, 'checker two'],
        ])
        await vi.waitFor(() => expect(napi.sessionRefine).toHaveBeenCalledTimes(3))
      })

      it('drops an answer for a revision a newer change has replaced', async () => {
        ;(napi.sessionRefine as any).mockResolvedValueOnce(update(1, ['Button'], [], 'stale'))
        const ctx = clientEnv()

        await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))
        await vi.waitFor(() => expect(napi.sessionRefine).toHaveBeenCalledTimes(1))
        await new Promise((resolve) => setTimeout(resolve, 10))

        expect(descriptions(ctx)).toEqual([[2, '']])
      })

      it("sends the checker's answer for the newer change when a change lands while an earlier answer is on its way", async () => {
        // The native session has already stored the answer when the change is applied; the plugin discards what it
        // returns, and the component's update must still reach the client with the next answer.
        let answer!: (json: string) => void
        const late = new Promise<string>((resolve) => {
          answer = resolve
        })
        ;(napi.extractFileIncremental as any)
          .mockResolvedValueOnce(update(2, ['Button'], [], 'structural two'))
          .mockResolvedValueOnce(update(3, ['Button'], [], 'structural three'))
        ;(napi.sessionRefine as any)
          .mockReturnValueOnce(late)
          .mockResolvedValueOnce(update(3, ['Button'], [], 'checker three'))
        const ctx = clientEnv()

        await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))
        await vi.waitFor(() => expect(napi.sessionRefine).toHaveBeenCalledTimes(1))
        await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))
        answer(update(2, ['Button'], [], 'checker two'))

        await vi.waitFor(() => expect(descriptions(ctx)).toHaveLength(3))
        expect(descriptions(ctx)).toEqual([
          [2, 'structural two'],
          [3, 'structural three'],
          [3, 'checker three'],
        ])
      })

      it('keeps serving the structural output when the checker fails', async () => {
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
        ;(napi.sessionRefine as any).mockRejectedValueOnce(new Error('checker down'))
        const ctx = clientEnv()

        await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))
        await vi.waitFor(() => expect(warn).toHaveBeenCalled())

        expect(warn.mock.calls[0]![0]).toContain('checker down')
        expect(descriptions(ctx)).toEqual([[2, '']])
        warn.mockRestore()
      })

      it('asks for no refinement with `checker: false`', async () => {
        const structural = caliperDocgen({ srcDirs: ['src'], checker: false })
        ;(structural.configResolved as Function)({ root: '/project' })

        await (structural.hotUpdate as Function).call(clientEnv(), makeOpts('/project/src/Button.tsx'))
        await new Promise((resolve) => setTimeout(resolve, 10))

        expect(napi.sessionRefine).not.toHaveBeenCalled()
      })
    })

    it('calls extractFileIncremental for tsx files in srcDirs', async () => {
      await (plugin.hotUpdate as Function).call(clientEnv(), makeOpts('/project/src/Button.tsx'))
      expect(napi.extractFileIncremental).toHaveBeenCalledWith(
        '/project/src/Button.tsx',
        42,
        expect.objectContaining({ srcDirs: ['/project/src'] }),
      )
    })

    it('sends the keyed update over HMR with relativized paths', async () => {
      ;(napi.extractFileIncremental as any).mockResolvedValueOnce(update(2, ['Panel'], ['Card']))
      const ctx = clientEnv()
      await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Card.tsx'))
      expect(sentUpdates(ctx)).toEqual([
        {
          file: 'src/Card.tsx',
          revision: 2,
          updatedKeys: ['Panel'],
          updatedComponents: [{ ...component('Panel'), filePath: 'src/Panel.tsx' }],
          props: {},
          propSets: {},
          nameLists: {},
          removedKeys: ['Card'],
          diagnostics: [],
          removedDiagnostics: [],
        },
      ])
    })

    it('invalidates the virtual module and returns it with the changed modules', async () => {
      const ctx = clientEnv(true)
      const result = await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))
      expect(ctx.environment.moduleGraph.invalidateModule).toHaveBeenCalledWith(virtualModule)
      expect(result).toEqual([changedModule, virtualModule])
    })

    it('returns undefined when nothing imports the virtual module, so Fast Refresh handles the file', async () => {
      const result = await (plugin.hotUpdate as Function).call(clientEnv(), makeOpts('/project/src/Button.tsx'))
      expect(result).toBeUndefined()
    })

    it('sends nothing for a change that produced no new revision', async () => {
      ;(napi.extractFileIncremental as any).mockResolvedValueOnce(update(1, []))
      const ctx = clientEnv(true)
      const result = await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.stories.tsx'))
      expect(sentUpdates(ctx)).toEqual([])
      expect(ctx.environment.moduleGraph.invalidateModule).not.toHaveBeenCalled()
      expect(result).toBeUndefined()
    })

    it('still reloads for a change that only changed diagnostics', async () => {
      ;(napi.extractFileIncremental as any).mockResolvedValueOnce(update(2, []))
      const ctx = clientEnv(true)
      const result = await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/types.ts'))
      expect(sentUpdates(ctx)).toHaveLength(1)
      expect(result).toEqual([changedModule, virtualModule])
    })

    it('skips SSR and other non-client environments', async () => {
      const ctx = { environment: { name: 'ssr', hot: { send: vi.fn() } } }
      await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))
      expect(napi.extractFileIncremental).not.toHaveBeenCalled()
    })

    it('skips files outside srcDirs', async () => {
      await (plugin.hotUpdate as Function).call(clientEnv(), makeOpts('/project/node_modules/react/index.js'))
      expect(napi.extractFileIncremental).not.toHaveBeenCalled()
    })

    it('skips non-ts/tsx files inside srcDirs', async () => {
      await (plugin.hotUpdate as Function).call(clientEnv(), makeOpts('/project/src/styles.css'))
      expect(napi.extractFileIncremental).not.toHaveBeenCalled()
    })

    // A project's own .d.ts declarations and .mts/.cts modules can affect prop resolution for components declared elsewhere.
    it.each(['types.d.ts', 'util.mts', 'util.cts', 'types.d.mts'])(
      'treats %s inside srcDirs as a valid extraction target',
      async (fileName) => {
        const target = `/project/src/${fileName}`
        await (plugin.hotUpdate as Function).call(clientEnv(), makeOpts(target))
        expect(napi.extractFileIncremental).toHaveBeenCalledWith(
          target,
          42,
          expect.objectContaining({ srcDirs: ['/project/src'] }),
        )
      },
    )

    it('skips files in a sibling directory that shares the srcDir prefix', async () => {
      await (plugin.hotUpdate as Function).call(clientEnv(), makeOpts('/project/src-generated/Button.tsx'))
      expect(napi.extractFileIncremental).not.toHaveBeenCalled()
    })

    // Trailing slashes and relative path aliases must normalize to the same canonical source directory.
    it.each([
      ['src/', '/project/src'],
      ['/project/src/', '/project/src'],
      ['./src', '/project/src'],
      ['src/../src', '/project/src'],
      ['.', '/project'],
    ])('still matches files when srcDirs is %s', async (dir, expected) => {
      const p = caliperDocgen({ srcDirs: [dir] })
      ;(p.configResolved as Function)({ root: '/project' })
      await (p.hotUpdate as Function).call(clientEnv(), makeOpts('/project/src/Button.tsx'))
      expect(napi.extractFileIncremental).toHaveBeenCalledWith(
        '/project/src/Button.tsx',
        42,
        expect.objectContaining({ srcDirs: [expected] }),
      )
    })

    it('normalizes incoming file paths containing dot segments', async () => {
      await (plugin.hotUpdate as Function).call(clientEnv(), makeOpts('/project/./src/../src/Button.tsx'))
      expect(napi.extractFileIncremental).toHaveBeenCalledWith(
        '/project/./src/../src/Button.tsx',
        42,
        expect.objectContaining({ srcDirs: ['/project/src'] }),
      )
    })

    it('warns through the plugin context and sends nothing when the change cannot be applied', async () => {
      ;(napi.extractFileIncremental as any).mockRejectedValueOnce(new Error('boom'))
      const ctx = clientEnv(true)
      const result = await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))

      expect(sentUpdates(ctx)).toEqual([])
      expect(result).toBeUndefined()
      expect(ctx.warn.mock.calls).toEqual([
        ['[caliper-docgen] Failed to apply the change to /project/src/Button.tsx, so its docs are stale: Error: boom'],
      ])
    })

    // A file-change event arriving while cold extraction is still in flight must wait for it, not race it.
    it('waits for a still-pending cold extraction before calling extractFileIncremental', async () => {
      let resolveInit: (value: string) => void = () => {}
      ;(napi.initializeSession as any).mockReturnValueOnce(
        new Promise<string>((resolve) => {
          resolveInit = resolve
        }),
      )
      ;(plugin.configureServer as Function)(server({ send: vi.fn() }))

      const hotUpdatePromise = (plugin.hotUpdate as Function).call(clientEnv(), makeOpts('/project/src/Button.tsx'))
      await Promise.resolve()
      await Promise.resolve()
      expect(napi.extractFileIncremental).not.toHaveBeenCalled()

      resolveInit(SNAPSHOT)
      await hotUpdatePromise
      expect(napi.extractFileIncremental).toHaveBeenCalled()
    })

    // Each update is a delta from the revision before it, so a second change, to any file, starts only after the first
    // has been applied and announced.
    it('applies and announces changes one at a time, in revision order, across files', async () => {
      let resolveButton: (v: string) => void = () => {}
      ;(napi.extractFileIncremental as any)
        .mockReturnValueOnce(new Promise<string>((r) => (resolveButton = r)))
        .mockResolvedValueOnce(update(3, ['Input']))

      const ctx = clientEnv()
      const buttonCall = (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx'))
      const inputCall = (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Input.tsx'))
      await Promise.resolve()
      await Promise.resolve()
      expect((napi.extractFileIncremental as any).mock.calls.map(([file]: [string]) => file)).toEqual([
        '/project/src/Button.tsx',
      ])

      resolveButton(update(2, ['Button']))
      await Promise.all([buttonCall, inputCall])

      expect(sentUpdates(ctx).map((u: any) => [u.revision, u.updatedKeys[0]])).toEqual([
        [2, 'Button'],
        [3, 'Input'],
      ])
    })

    // The session rebuilds itself for a resolution config, and the update is an ordinary delta.
    it('applies a tsconfig change like a source change and ignores other non-source files', async () => {
      const ctx = clientEnv()
      await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/tsconfig.json'))
      await (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/README.md'))
      expect((napi.extractFileIncremental as any).mock.calls.map(([file]: [string]) => file)).toEqual([
        '/project/tsconfig.json',
      ])
      expect(sentUpdates(ctx).map((u: any) => u.updatedKeys)).toEqual([['Button']])
    })

    it('keeps applying changes after one fails', async () => {
      ;(napi.extractFileIncremental as any)
        .mockRejectedValueOnce(new Error('boom'))
        .mockResolvedValueOnce(update(2, ['Input']))

      const ctx = clientEnv()
      await Promise.all([
        (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Button.tsx')),
        (plugin.hotUpdate as Function).call(ctx, makeOpts('/project/src/Input.tsx')),
      ])

      expect(sentUpdates(ctx).map((u: any) => u.updatedKeys[0])).toEqual(['Input'])
    })
  })

  // ── injectDocgenInfo ───────────────────────────────────────────────────────

  describe('injectDocgenInfo', () => {
    const doc = (displayName: string) => ({
      displayName,
      description: '',
      props: {},
      methods: [],
      tags: {},
      composes: [],
    })
    const assignment = (target: string, info: ReturnType<typeof doc> = doc(target)) =>
      `try { ${target}.__docgenInfo = ${jsonExpression(JSON.stringify(info))} } catch {}`
    const transform = (code: string, id: string) => (plugin.transform as any).handler.call(pluginContext(), code, id)

    beforeEach(async () => {
      ;(napi.sessionDocgenInfo as any).mockImplementation(async (_id: number, keys: string[]) =>
        JSON.stringify(Object.fromEntries(keys.map((key) => [key, doc(key)]))),
      )
      plugin = caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })
      ;(plugin.configResolved as Function)({ root: '/project', command: 'build' })
      await (plugin.buildStart as Function).call(pluginContext())
    })

    it('appends a guarded __docgenInfo assignment for each component the module declares', async () => {
      expect(await transform('export function Button() {}', '/project/src/Button.tsx?v=1')).toEqual({
        code: `export function Button() {}\n${assignment('Button')}\n`,
        map: null,
      })
      expect(napi.sessionDocgenInfo).toHaveBeenCalledWith(42, ['Button'])
    })

    it('leaves a module without components, outside srcDirs, or with the option off untouched', async () => {
      expect(await transform('export const x = 1', '/project/src/util.ts')).toBeUndefined()
      expect(await transform('export function Button() {}', '/elsewhere/Button.tsx')).toBeUndefined()
      const off = caliperDocgen({ srcDirs: ['src'] })
      ;(off.configResolved as Function)({ root: '/project', command: 'build' })
      await expect(
        (off.transform as any).handler.call(pluginContext(), 'x', '/project/src/Button.tsx'),
      ).resolves.toBeUndefined()
    })

    it('follows the session through changes: a new component gains docs, a removed one loses them', async () => {
      ;(napi.extractFileIncremental as any).mockResolvedValueOnce(update(2, ['Card'], ['Button']))
      await (plugin.watchChange as Function).call(pluginContext(), '/project/src/Card.tsx')
      expect(await transform('export function Button() {}', '/project/src/Button.tsx')).toBeUndefined()
      expect((await transform('export function Card() {}', '/project/src/Card.tsx')).code).toBe(
        `export function Card() {}\n${assignment('Card')}\n`,
      )
    })

    it('re-transforms the module of a component whose props changed through another file', async () => {
      ;(napi.extractFileIncremental as any).mockResolvedValueOnce(update(2, ['Button']))
      const buttonModule = { id: '/project/src/Button.tsx' }
      const typesModule = { id: '/project/src/types.ts' }
      const moduleGraph = {
        getModuleById: vi.fn(),
        getModulesByFile: vi.fn((file: string) => (file === buttonModule.id ? new Set([buttonModule]) : undefined)),
        invalidateModule: vi.fn(),
      }
      const ctx = { environment: { name: 'client', hot: { send: vi.fn() }, moduleGraph } }
      const opts = {
        file: typesModule.id,
        type: 'update',
        modules: [typesModule],
        timestamp: 1,
        read: vi.fn(),
        server: {},
      }
      expect(await (plugin.hotUpdate as Function).call(ctx, opts)).toEqual([typesModule, buttonModule])
      expect(moduleGraph.invalidateModule).toHaveBeenCalledWith(buttonModule)
    })

    it.each(['./src', 'src/../src', '.'])('transforms source files when srcDirs is %s', async (dir) => {
      const p = caliperDocgen({ srcDirs: [dir], injectDocgenInfo: true })
      ;(p.configResolved as Function)({ root: '/project', command: 'build' })
      await (p.buildStart as Function).call(pluginContext())
      const result = await (p.transform as any).handler.call(
        pluginContext(),
        'export function Button() {}',
        '/project/src/Button.tsx',
      )
      expect(result).toEqual({
        code: `export function Button() {}\n${assignment('Button')}\n`,
        map: null,
      })
    })

    it('attaches __docgenInfo to the exported local binding when displayName is renamed, leaving unrelated bindings untouched', async () => {
      const renamedSnapshot = JSON.stringify({
        schemaVersion: SUPPORTED_SCHEMA_VERSION,
        components: {
          PublicButton: {
            displayName: 'PublicButton',
            filePath: '/project/src/Button.tsx',
            exports: [{ name: 'InternalButton', members: [] }],
          },
        },
        enums: {},
        diagnostics: [],
        stats: {},
      })
      ;(napi.initializeSession as any).mockResolvedValueOnce(renamedSnapshot)
      ;(napi.sessionDocgenInfo as any).mockResolvedValueOnce(JSON.stringify({ PublicButton: doc('PublicButton') }))

      const p = caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })
      ;(p.configResolved as Function)({ root: '/project', command: 'build' })
      await (p.buildStart as Function).call(pluginContext())

      const source = [
        'const PublicButton = { unrelated: true }',
        'function InternalButton() {}',
        "InternalButton.displayName = 'PublicButton'",
        'export { InternalButton }',
      ].join('\n')
      const transformed = await (p.transform as any).handler.call(pluginContext(), source, '/project/src/Button.tsx')
      expect(transformed.code).toContain('InternalButton.__docgenInfo = JSON.parse(')
      expect(transformed.code).not.toContain('PublicButton.__docgenInfo')

      const mod = await import(
        `data:text/javascript,${encodeURIComponent(`${transformed.code}\nexport { PublicButton as __unrelated }\n`)}`
      )
      expect(mod.InternalButton.__docgenInfo.displayName).toBe('PublicButton')
      expect(mod.__unrelated.__docgenInfo).toBeUndefined()
    })

    it('attaches __docgenInfo to the local binding of an aliased export and skips unrelated variables', async () => {
      const aliasedSnapshot = JSON.stringify({
        schemaVersion: SUPPORTED_SCHEMA_VERSION,
        components: {
          Card: {
            displayName: 'Card',
            filePath: '/project/src/Card.tsx',
            exports: [{ name: 'Card', members: [] }],
          },
        },
        enums: {},
        diagnostics: [],
        stats: {},
      })
      ;(napi.initializeSession as any).mockResolvedValueOnce(aliasedSnapshot)
      ;(napi.sessionDocgenInfo as any).mockResolvedValueOnce(JSON.stringify({ Card: doc('Card') }))

      const p = caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })
      ;(p.configResolved as Function)({ root: '/project', command: 'build' })
      await (p.buildStart as Function).call(pluginContext())

      const source = ['const Card = { unrelated: true }', 'function _Card() {}', 'export { _Card as Card }'].join('\n')
      const transformed = await (p.transform as any).handler.call(pluginContext(), source, '/project/src/Card.tsx')
      expect(transformed.code).toContain('_Card.__docgenInfo = JSON.parse(')
      expect(transformed.code).not.toMatch(/\bCard\.__docgenInfo/)

      const mod = await import(
        `data:text/javascript,${encodeURIComponent(`${transformed.code}\nexport { Card as __unrelated }\n`)}`
      )
      expect(mod.Card.__docgenInfo.displayName).toBe('Card')
      expect(mod.__unrelated.__docgenInfo).toBeUndefined()
    })

    it('attaches __docgenInfo to a default export and attached sub-component by lexical binding', async () => {
      const menuSnapshot = JSON.stringify({
        schemaVersion: SUPPORTED_SCHEMA_VERSION,
        components: {
          Menu: {
            displayName: 'PublicMenu',
            filePath: '/project/src/Menu.tsx',
            exports: [{ name: 'default', members: [] }],
          },
          Item: {
            displayName: 'PublicMenu.Item',
            filePath: '/project/src/Menu.tsx',
            exports: [{ name: 'default', members: ['Item'] }],
          },
        },
        enums: {},
        diagnostics: [],
        stats: {},
      })
      ;(napi.initializeSession as any).mockResolvedValueOnce(menuSnapshot)
      ;(napi.sessionDocgenInfo as any).mockResolvedValueOnce(
        JSON.stringify({ Menu: doc('PublicMenu'), Item: doc('PublicMenu.Item') }),
      )

      const p = caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })
      ;(p.configResolved as Function)({ root: '/project', command: 'build' })
      await (p.buildStart as Function).call(pluginContext())

      const source = ['function _Menu() {}', 'function _Item() {}', '_Menu.Item = _Item', 'export default _Menu'].join(
        '\n',
      )
      const transformed = await (p.transform as any).handler.call(pluginContext(), source, '/project/src/Menu.tsx')
      const mod = await import(`data:text/javascript,${encodeURIComponent(transformed.code)}`)
      expect(mod.default.__docgenInfo.displayName).toBe('PublicMenu')
      expect(mod.default.Item.__docgenInfo.displayName).toBe('PublicMenu.Item')
    })

    it('does not attach __docgenInfo to an unrelated lexical binding when a component has no resolvable export', async () => {
      const unexportedSnapshot = JSON.stringify({
        schemaVersion: SUPPORTED_SCHEMA_VERSION,
        components: {
          PublicButton: {
            displayName: 'PublicButton',
            filePath: '/project/src/Button.tsx',
            exports: [],
          },
        },
        enums: {},
        diagnostics: [],
        stats: {},
      })
      ;(napi.initializeSession as any).mockResolvedValueOnce(unexportedSnapshot)
      ;(napi.sessionDocgenInfo as any).mockResolvedValueOnce(JSON.stringify({ PublicButton: doc('PublicButton') }))

      const p = caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })
      ;(p.configResolved as Function)({ root: '/project', command: 'build' })
      await (p.buildStart as Function).call(pluginContext())

      const source = 'const PublicButton = { unrelated: true }\nexport const x = 1\n'
      const transformed = await (p.transform as any).handler.call(pluginContext(), source, '/project/src/Button.tsx')
      expect(transformed).toBeUndefined()
    })

    it('preserves own "__proto__" prop keys in injected __docgenInfo', async () => {
      const protoDoc = JSON.parse(
        '{"displayName":"Button","description":"","props":{"__proto__":{"name":"__proto__","type":{"name":"string"},"required":false,"defaultValue":null,"description":"","parent":null}},"methods":[],"tags":{},"composes":[]}',
      )
      ;(napi.sessionDocgenInfo as any).mockResolvedValueOnce(JSON.stringify({ Button: protoDoc }))

      const transformed = await transform('export function Button() {}', '/project/src/Button.tsx')
      const mod = await import(`data:text/javascript,${encodeURIComponent(transformed.code)}`)
      expect(Object.keys(mod.Button.__docgenInfo.props)).toEqual(['__proto__'])
      expect(Object.hasOwn(mod.Button.__docgenInfo.props, '__proto__')).toBe(true)
      expect(Object.getPrototypeOf(mod.Button.__docgenInfo.props)).toBe(Object.prototype)
    })

    it('relativizes parent.fileName in injected __docgenInfo and escapes </script> sequences', async () => {
      const dangerousDoc = {
        displayName: 'Button',
        description: '</script><script>alert(1)</script>\u2028\u2029',
        props: {
          label: {
            name: 'label',
            type: { name: 'string' },
            required: true,
            defaultValue: null,
            description: 'Uses <Button> & </script>',
            parent: { name: 'ButtonProps', fileName: '/project/src/Button.tsx' },
          },
        },
        methods: [],
        tags: {},
        composes: [],
      }
      ;(napi.sessionDocgenInfo as any).mockResolvedValueOnce(JSON.stringify({ Button: dangerousDoc }))

      const transformed = await transform('export function Button() {}', '/project/src/Button.tsx')
      expect(transformed.code).not.toContain('</script>')
      expect(transformed.code).not.toContain('\u2028')
      expect(transformed.code).not.toContain('\u2029')
      expect(transformed.code).not.toContain('/project/')

      const mod = await import(`data:text/javascript,${encodeURIComponent(transformed.code)}`)
      expect(mod.Button.__docgenInfo).toEqual({
        ...dangerousDoc,
        props: {
          label: {
            ...dangerousDoc.props.label,
            parent: { name: 'ButtonProps', fileName: 'src/Button.tsx' },
          },
        },
      })
    })

    it('rejects __proto__, prototype, and constructor members in resolveDocgenTarget', () => {
      const bindings = new Map([['Menu', 'Menu']])
      for (const bad of ['__proto__', 'prototype', 'constructor']) {
        expect(resolveDocgenTarget([{ name: 'Menu', members: [bad] }], bindings)).toBeUndefined()
        expect(resolveDocgenTarget([{ name: 'Menu', members: ['Item', bad] }], bindings)).toBeUndefined()
      }
      expect(
        resolveDocgenTarget(
          [
            { name: 'Menu', members: ['__proto__'] },
            { name: 'Menu', members: ['Item'] },
          ],
          bindings,
        ),
      ).toBe('Menu.Item')
    })

    it('escapes </script>, <, >, U+2028, and U+2029 in bracketed resolveDocgenTarget members', () => {
      const bindings = new Map([['Menu', 'Menu']])
      const member = '</script><img src=x>\u2028\u2029'
      const target = resolveDocgenTarget([{ name: 'Menu', members: [member] }], bindings)
      expect(target).toBe(String.raw`Menu["\u003c/script\u003e\u003cimg src=x\u003e\u2028\u2029"]`)
      expect(target).not.toContain('</script>')
      expect(target).not.toContain('\u2028')
      expect(target).not.toContain('\u2029')
      const obj = { [member]: {} as Record<string, unknown> }
      new Function('Menu', `${target}.__docgenInfo = { ok: true }`)(obj)
      expect(obj[member].__docgenInfo).toEqual({ ok: true })
    })

    it('leaves already-relative paths untouched even when process.cwd() differs from root', () => {
      // `package.json` exists in process.cwd() (`packages/vite-plugin`), which differs from `/other/root`.
      expect(relativizePath('package.json', '/other/root')).toBe('package.json')
      expect(relativizePath('./src/Button.tsx', '/other/root')).toBe('src/Button.tsx')
      const relativize = createRelativizer('/other/root')
      expect(relativize('package.json')).toBe('package.json')
      expect(relativize('/other/root/src/Button.tsx')).toBe('src/Button.tsx')
      expect(relativize('/other/root/src/Button.tsx')).toBe('src/Button.tsx')
    })

    it('indexes and updates ComponentFiles by file in O(1), including moves and removals', () => {
      const files = new ComponentFiles()
      files.index(JSON.parse(SNAPSHOT))
      expect(files.keysIn('/project/src/Button.tsx')).toEqual(['Button'])
      expect(files.keysIn('/project/src/Other.tsx')).toEqual([])

      // Move Button to another file and add Card.
      files.apply({
        ...JSON.parse(update(2, ['Button', 'Card'])),
        updatedComponents: [{ ...component('Button'), filePath: '/project/src/MovedButton.tsx' }, component('Card')],
      })
      expect(files.keysIn('/project/src/Button.tsx')).toEqual([])
      expect(files.keysIn('/project/src/MovedButton.tsx')).toEqual(['Button'])
      expect(files.keysIn('/project/src/Card.tsx')).toEqual(['Card'])

      // Remove Card.
      files.apply(JSON.parse(update(3, [], ['Card'])))
      expect(files.keysIn('/project/src/Card.tsx')).toEqual([])
    })

    it('canonicalizes symlinked roots and files so hotUpdate and transform match', async () => {
      const base = fs.mkdtempSync(path.join(os.tmpdir(), 'caliper-symlink-'))
      const rawRealRoot = path.join(base, 'real-project')
      const symlinkRoot = path.join(base, 'link-project')
      try {
        fs.mkdirSync(path.join(rawRealRoot, 'src'), { recursive: true })
        const realRoot = fs.realpathSync(rawRealRoot)
        const realButton = path.join(realRoot, 'src', 'Button.tsx')
        fs.writeFileSync(realButton, 'export function Button() {}\n')
        fs.symlinkSync(realRoot, symlinkRoot)

        ;(napi.initializeSession as any).mockResolvedValueOnce(
          JSON.stringify({
            schemaVersion: SUPPORTED_SCHEMA_VERSION,
            components: {
              Button: {
                displayName: 'Button',
                filePath: realButton,
                exports: [{ name: 'Button', members: [] }],
              },
            },
            props: {},
            propSets: {},
            nameLists: {},
            enums: {},
            diagnostics: [],
            stats: {},
          }),
        )
        ;(napi.sessionDocgenInfo as any).mockResolvedValueOnce(JSON.stringify({ Button: doc('Button') }))

        const p = caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })
        ;(p.configResolved as Function)({ root: symlinkRoot, command: 'build' })
        await (p.buildStart as Function).call(pluginContext())

        const linkedButton = path.join(symlinkRoot, 'src', 'Button.tsx')
        const transformed = await (p.transform as any).handler.call(
          pluginContext(),
          'export function Button() {}',
          linkedButton,
        )
        expect(transformed).toEqual({
          code: `export function Button() {}\n${assignment('Button')}\n`,
          map: null,
        })
      } finally {
        fs.rmSync(base, { recursive: true, force: true })
      }
    })
  })

  // ── buildEnd ───────────────────────────────────────────────────────────────

  describe('buildEnd', () => {
    it('closes the NAPI session', () => {
      ;(plugin.buildEnd as Function)()
      expect(napi.closeSession).toHaveBeenCalledWith(42)
    })

    it('still closes the session for a normal (non-watch) vite build', () => {
      const p = caliperDocgen({ srcDirs: ['src'] })
      ;(p.configResolved as Function)({ root: '/project', command: 'build' })
      ;(p.buildEnd as Function)()
      expect(napi.closeSession).toHaveBeenCalledWith(42)
    })
  })

  // ── `vite build --watch` ─────────────────────────────────────────────────
  //
  // Per Rollup's plugin hook contract, buildEnd fires once per rebuild in watch mode; closeWatcher fires once when
  // the watch process shuts down. hotUpdate never fires; Rollup reports changes through watchChange.

  describe('vite build --watch', () => {
    const watchBuild = () => {
      const p = caliperDocgen({ srcDirs: ['src', 'lib'] })
      ;(p.configResolved as Function)({ root: '/project', command: 'build', build: { watch: {} } })
      return p
    }

    it('does not close the session on buildEnd while watching', () => {
      const p = watchBuild()
      ;(p.buildEnd as Function)()
      ;(p.buildEnd as Function)() // a second rebuild's buildEnd
      expect(napi.closeSession).not.toHaveBeenCalled()
    })

    it('closes the session via closeWatcher when the watch process shuts down', () => {
      ;(watchBuild().closeWatcher as Function)()
      expect(napi.closeSession).toHaveBeenCalledWith(42)
    })

    it('watches every source directory and resolution config, so a change no bundle module imports still rebuilds', async () => {
      const ctx = pluginContext()
      await (watchBuild().buildStart as Function).call(ctx)
      expect(ctx.addWatchFile.mock.calls).toEqual([['/project/src'], ['/project/lib'], ['/project/tsconfig.json']])
    })

    it('applies a changed source file before the next rebuild loads the virtual module', async () => {
      const p = watchBuild()
      await (p.buildStart as Function).call(pluginContext())

      await (p.watchChange as Function)('/project/src/Button.tsx', { event: 'update' })
      await (p.watchChange as Function)('/project/src/notes.md', { event: 'update' })
      await (p.buildStart as Function).call(pluginContext())

      expect((napi.extractFileIncremental as any).mock.calls.map(([file]: [string]) => file)).toEqual([
        '/project/src/Button.tsx',
      ])
      expect(napi.initializeSession).toHaveBeenCalledTimes(1)
      const code = await (p.load as Function).call(pluginContext(), '\0virtual:caliper-docgen')
      expect(code).toBe(`export default ${jsonExpression(RELATIVIZED_SNAPSHOT)}`)
    })
  })

  describe('a change that cannot be applied during `vite build --watch`', () => {
    const watchBuild = () => {
      const p = caliperDocgen({ srcDirs: ['src'] })
      ;(p.configResolved as Function)({ root: '/project', command: 'build', build: { watch: {} } })
      return p
    }
    const failure =
      '[caliper-docgen] Failed to apply the change to /project/src/Button.tsx, so its docs are stale: Error: boom'

    it('warns when it happens and fails the rebuild that would ship the stale docs', async () => {
      const p = watchBuild()
      await (p.buildStart as Function).call(pluginContext())
      ;(napi.extractFileIncremental as any).mockRejectedValueOnce(new Error('boom'))

      const changeContext = { warn: vi.fn() }
      await (p.watchChange as Function).call(changeContext, '/project/src/Button.tsx', { event: 'update' })
      expect(changeContext.warn.mock.calls).toEqual([[failure]])

      await expect((p.buildStart as Function).call(pluginContext())).rejects.toThrow(failure)
    })

    it('does not fail the rebuilds after that one', async () => {
      const p = watchBuild()
      await (p.buildStart as Function).call(pluginContext())
      ;(napi.extractFileIncremental as any).mockRejectedValueOnce(new Error('boom'))
      await (p.watchChange as Function).call({ warn: vi.fn() }, '/project/src/Button.tsx', { event: 'update' })
      await expect((p.buildStart as Function).call(pluginContext())).rejects.toThrow(failure)

      await expect((p.buildStart as Function).call(pluginContext())).resolves.toBeUndefined()
    })
  })

  // ── options ────────────────────────────────────────────────────────────────

  describe('options', () => {
    it('rejects a logLevel that is not one of the levels, naming the value', () => {
      expect(() => caliperDocgen({ srcDirs: ['src'], logLevel: 'warning' as never })).toThrow(
        "[caliper-docgen] logLevel is 'warning', expected 'silent', 'error', 'warn', 'info'",
      )
    })

    it.each(['silent', 'error', 'warn', 'info'] as const)('accepts logLevel %s', (logLevel) => {
      expect(() => caliperDocgen({ srcDirs: ['src'], logLevel })).not.toThrow()
    })
  })

  // ── buildStart ─────────────────────────────────────────────────────────────

  describe('buildStart', () => {
    it('runs cold extraction when the command is "build"', async () => {
      ;(plugin.configResolved as Function)({ root: '/project', command: 'build' })
      await (plugin.buildStart as Function).call(pluginContext())
      expect(napi.initializeSession).toHaveBeenCalledWith(42, expect.objectContaining({ srcDirs: ['/project/src'] }))
    })

    it('waits for the checker, so the module a build serves is its answer', async () => {
      ;(napi.sessionRefine as any).mockImplementationOnce(async () => {
        await new Promise((resolve) => setTimeout(resolve, 20))
        return update(1, ['Button'], [], 'checker')
      })
      ;(plugin.configResolved as Function)({ root: '/project', command: 'build' })

      await (plugin.buildStart as Function).call(pluginContext())

      expect(napi.sessionRefine).toHaveBeenCalledWith(42)
      expect((napi.sessionRefine as any).mock.invocationCallOrder[0]).toBeGreaterThan(
        (napi.initializeSession as any).mock.invocationCallOrder[0],
      )
    })

    it('asks again for what the checker was too slow for, until it answers nothing more', async () => {
      ;(napi.sessionRefine as any)
        .mockResolvedValueOnce(update(1, ['Button'], [], 'first'))
        .mockResolvedValueOnce(update(1, ['Card'], [], 'second'))
      ;(plugin.configResolved as Function)({ root: '/project', command: 'build' })

      await (plugin.buildStart as Function).call(pluginContext())

      expect(napi.sessionRefine).toHaveBeenCalledTimes(3)
    })

    it('builds with the structural props, and says so, when the checker cannot answer', async () => {
      ;(napi.sessionRefine as any).mockRejectedValueOnce(new Error('checker down'))
      ;(plugin.configResolved as Function)({ root: '/project', command: 'build' })
      const ctx = { ...pluginContext(), warn: vi.fn() }

      await (plugin.buildStart as Function).call(ctx)

      expect(ctx.warn).toHaveBeenCalledWith(expect.stringContaining('structural resolver'))
      expect(ctx.warn).toHaveBeenCalledWith(expect.stringContaining('checker down'))
    })

    it('does not run cold extraction when the command is "serve" (configureServer handles it)', async () => {
      ;(plugin.configResolved as Function)({ root: '/project', command: 'serve' })
      await (plugin.buildStart as Function).call(pluginContext())
      expect(napi.initializeSession).not.toHaveBeenCalled()
    })

    it('fails the build when extraction fails, instead of shipping an empty virtual module', async () => {
      ;(napi.initializeSession as any).mockRejectedValueOnce(new Error('no source directories'))
      ;(plugin.configResolved as Function)({ root: '/project', command: 'build' })
      const ctx = pluginContext()
      await expect((plugin.buildStart as Function).call(ctx)).rejects.toThrow(
        '[caliper-docgen] extraction failed: Error: no source directories',
      )
    })
  })

  // ── skipHtmlProps ──────────────────────────────────────────────────────────

  describe('skipHtmlProps', () => {
    it('maps to htmlAttributes: "none" for the NAPI call', () => {
      const p = caliperDocgen({ srcDirs: ['src'], skipHtmlProps: true })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenCalledWith(expect.objectContaining({ htmlAttributes: 'none' }))
    })

    it('leaves htmlAttributes unset when skipHtmlProps is not passed', () => {
      const p = caliperDocgen({ srcDirs: ['src'] })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenCalledWith(expect.objectContaining({ htmlAttributes: undefined }))
    })
  })

  // ── collapseInheritedProps ─────────────────────────────────────────────────

  describe('collapseInheritedProps', () => {
    it('forwards collapseInheritedProps to the NAPI call', () => {
      const p = caliperDocgen({ srcDirs: ['src'], collapseInheritedProps: 'none' })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenCalledWith(expect.objectContaining({ collapseInheritedProps: 'none' }))
    })

    it('refuses the removed loadDependencies whatever its value', () => {
      for (const loadDependencies of [true, false]) {
        expect(() => caliperDocgen({ srcDirs: ['src'], loadDependencies } as never)).toThrow(
          '[caliper-docgen] loadDependencies was removed: the built-in checker reads the types props take from packages; drop the option',
        )
      }
    })

    it('passes no loadDependencies to the NAPI call', () => {
      const p = caliperDocgen({ srcDirs: ['src'] })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenCalledWith(
        expect.not.objectContaining({ loadDependencies: expect.anything() }),
      )
      expect(Object.keys(vi.mocked(napi.createSession).mock.calls[0]![0])).not.toContain('loadDependencies')
    })
  })

  // ── exclude pass-through ───────────────────────────────────────────────────

  describe('exclude options forwarding', () => {
    it('forwards exclude to the NAPI call', () => {
      const p = caliperDocgen({ srcDirs: ['src'], exclude: ['**/*.stories.tsx'] })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenCalledWith(expect.objectContaining({ exclude: ['**/*.stories.tsx'] }))
    })

    it('leaves exclude unset when not passed', () => {
      const p = caliperDocgen({ srcDirs: ['src'] })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenCalledWith(expect.objectContaining({ exclude: undefined }))
    })
  })

  describe('excludePrefixes options forwarding', () => {
    it('forwards excludePrefixes to the NAPI call as given', () => {
      const p = caliperDocgen({ srcDirs: ['src'], excludePrefixes: ['Internal', 'Private'] })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenLastCalledWith(
        expect.objectContaining({ excludePrefixes: ['Internal', 'Private'] }),
      )
    })

    it('leaves excludePrefixes unset when not passed', () => {
      const p = caliperDocgen({ srcDirs: ['src'] })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenLastCalledWith(expect.objectContaining({ excludePrefixes: undefined }))
    })
  })

  // ── Windows paths ──────────────────────────────────────────────────────────

  describe('Windows paths', () => {
    it('resolves a drive-letter srcDir and tracks backslash file paths under it', async () => {
      const p = caliperDocgen({ srcDirs: ['C:\\project\\src', 'lib'] })
      ;(p.configResolved as Function)({ root: 'C:\\project' })
      expect(napi.createSession).toHaveBeenLastCalledWith(
        expect.objectContaining({ srcDirs: ['C:/project/src', 'C:/project/lib'] }),
      )
      const ctx = { environment: { name: 'client', hot: { send: vi.fn() } } }
      const opts = (file: string) => ({
        file,
        modules: [],
        type: 'update' as const,
        timestamp: 1,
        read: vi.fn(),
        server: {} as any,
      })
      await (p.hotUpdate as Function).call(ctx, opts('C:\\project\\src\\Button.tsx'))
      expect(napi.extractFileIncremental).toHaveBeenCalledTimes(1)
      await (p.hotUpdate as Function).call(ctx, opts('C:\\project\\other\\Card.tsx'))
      expect(napi.extractFileIncremental).toHaveBeenCalledTimes(1)
    })
  })

  // ── htmlAttributes ─────────────────────────────────────────────────────────

  describe('htmlAttributes', () => {
    it('forwards htmlAttributes, ahead of skipHtmlProps', () => {
      const p = caliperDocgen({ srcDirs: ['src'], htmlAttributes: 'full', skipHtmlProps: true })
      ;(p.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenLastCalledWith(expect.objectContaining({ htmlAttributes: 'full' }))
      const q = caliperDocgen({ srcDirs: ['src'], skipHtmlProps: true })
      ;(q.configResolved as Function)({ root: '/project' })
      expect(napi.createSession).toHaveBeenLastCalledWith(expect.objectContaining({ htmlAttributes: 'none' }))
    })
  })

  // ── diagnostics ────────────────────────────────────────────────────────────

  describe('diagnostics', () => {
    const diagnostic = (severity: 'error' | 'warning' | 'info', message: string) => ({
      severity,
      message,
      file: '/project/src/Button.tsx',
      line: 3,
      column: 5,
      help: null,
      code: 'x',
    })
    const output = JSON.stringify({
      schemaVersion: SUPPORTED_SCHEMA_VERSION,
      components: {},
      enums: {},
      stats: {},
      diagnostics: [diagnostic('error', 'bad'), diagnostic('warning', 'iffy'), diagnostic('info', 'fyi')],
    })
    const logger = () => ({ error: vi.fn(), warn: vi.fn(), info: vi.fn() })

    async function build(options: Partial<Parameters<typeof caliperDocgen>[0]>, log = logger()) {
      ;(napi.initializeSession as any).mockResolvedValue(output)
      const p = caliperDocgen({ srcDirs: ['src'], ...options })
      ;(p.configResolved as Function)({ root: '/project', command: 'build', logger: log })
      await (p.buildStart as Function).call(pluginContext())
      return log
    }

    it('logs errors and warnings once, with their location, and not info, by default', async () => {
      const log = await build({})
      expect(log.error).toHaveBeenCalledExactlyOnceWith('[caliper-docgen] /project/src/Button.tsx:3:5 bad')
      expect(log.warn).toHaveBeenCalledExactlyOnceWith('[caliper-docgen] /project/src/Button.tsx:3:5 iffy')
      expect(log.info).not.toHaveBeenCalled()
    })

    it('honors logLevel and calls onDiagnostic for every diagnostic', async () => {
      const seen: string[] = []
      const log = await build({ logLevel: 'error', onDiagnostic: (d) => seen.push(d.message) })
      expect(log.error).toHaveBeenCalledTimes(1)
      expect(log.warn).not.toHaveBeenCalled()
      expect(seen).toEqual(['bad', 'iffy', 'fyi'])
      const silent = await build({ logLevel: 'silent' })
      expect(silent.error).not.toHaveBeenCalled()
    })

    it('reports a diagnostic an update adds once, and again after an update removes it', async () => {
      const log = await build({})
      const added = diagnostic('warning', 'new')
      const change = (revision: number, diagnostics: unknown[], removedDiagnostics: unknown[] = []) =>
        JSON.stringify({ ...JSON.parse(update(revision, [])), diagnostics, removedDiagnostics })
      const p = caliperDocgen({ srcDirs: ['src'] })
      ;(p.configResolved as Function)({ root: '/project', command: 'serve', logger: log })
      const ctx = { environment: { name: 'client', hot: { send: vi.fn() } } }
      const opts = {
        file: '/project/src/Button.tsx',
        modules: [],
        type: 'update' as const,
        timestamp: 1,
        read: vi.fn(),
        server: {} as any,
      }
      const warnsBefore = log.warn.mock.calls.length
      ;(napi.extractFileIncremental as any)
        .mockResolvedValueOnce(change(2, [added]))
        .mockResolvedValueOnce(change(3, [added]))
        .mockResolvedValueOnce(change(4, [], [added]))
        .mockResolvedValueOnce(change(5, [added]))
      for (let i = 0; i < 4; i++) await (p.hotUpdate as Function).call(ctx, opts)
      expect(log.warn.mock.calls.length - warnsBefore).toBe(2)
    })
  })
})
