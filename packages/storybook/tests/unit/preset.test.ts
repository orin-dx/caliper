import { existsSync } from 'node:fs'
import { logger } from 'storybook/internal/node-logger'
import type { IndexEntry, StoryIndex } from 'storybook/internal/types'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { CaliperStorybookOptions } from '../../src/index.js'
import type { Link, ToDevServer, ToProvider } from '../../src/live.js'
import { BroadcastChannel } from 'node:worker_threads'
import { SET_CURRENT_STORY } from 'storybook/internal/core-events'
import {
  DevServer,
  experimental_devServer,
  experimental_docgenProvider,
  experimental_serverChannel,
  isDocgenProviderEnabled,
} from '../../src/preset.js'

/** Storybook's docgen service as the preset finds it: every `getService` call, and the extractions asked of it. */
const core = vi.hoisted(() => ({
  services: [] as string[],
  extracted: [] as string[],
  missing: false,
}))

vi.mock('storybook/internal/core-server', () => ({
  getService: (id: string, options: { internal?: boolean }) => {
    core.services.push(`${id} internal=${String(options.internal)}`)
    if (core.missing) throw new Error(`no service ${id}`)
    return {
      commands: {
        extractDocgen: async (input: { id: string }) => {
          core.extracted.push(input.id)
          return { id: input.id }
        },
      },
    }
  },
}))

function story(id: string): IndexEntry {
  const title = id.split('--')[0]!
  return { type: 'story', subtype: 'story', id, name: id, title, importPath: `./src/${title}.stories.tsx` }
}

const stories: StoryIndex = {
  v: 5,
  entries: Object.fromEntries(
    ['button--primary', 'button--ghost', 'card--basic', 'menu--basic'].map((id) => [id, story(id)]),
  ),
}

function devServerOptions(extra: CaliperStorybookOptions = {}) {
  const asked: string[] = []
  return {
    asked,
    options: {
      ...extra,
      presets: {
        apply: async (extension: 'storyIndexGenerator') => {
          asked.push(extension)
          return { getIndex: async () => stories }
        },
      },
    },
  }
}

afterEach(() => {
  core.services.length = 0
  core.extracted.length = 0
  core.missing = false
  vi.restoreAllMocks()
})

describe('prefetch at dev server start', () => {
  it("documents the opening story's component through Storybook's docgen service by default", async () => {
    const app = { name: 'app' }
    const { options, asked } = devServerOptions()
    expect(await experimental_devServer(app, options)).toBe(app)
    await vi.waitFor(() => expect(core.extracted).toEqual(['button']))
    expect(core.services).toEqual(['core/docgen internal=true'])
    expect(asked).toEqual(['storyIndexGenerator'])
  })

  it('documents only the opening component through the service; the next stories go to the provider', async () => {
    const { options } = devServerOptions({ prefetchStories: 3 })
    const { link, posted } = fakeLink()
    await new DevServer(options, link, docgen).start()
    expect(core.extracted).toEqual(['button'])
    expect(posted).toEqual([
      { type: 'prefetch', provider: undefined, entries: [story('card--basic'), story('menu--basic')] },
    ])
  })

  it('asks nothing with `prefetchStories: 0`', async () => {
    const { options, asked } = devServerOptions({ prefetchStories: 0 })
    await experimental_devServer({}, options)
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(core.services).toEqual([])
    expect(asked).toEqual([])
  })

  it('logs and returns the app when Storybook has no docgen service', async () => {
    core.missing = true
    const debug = vi.spyOn(logger, 'debug').mockImplementation(() => {})
    const app = { name: 'app' }
    expect(await experimental_devServer(app, devServerOptions().options)).toBe(app)
    await vi.waitFor(() =>
      expect(debug).toHaveBeenCalledWith('[caliper-docgen] prefetch stopped: no service core/docgen'),
    )
    expect(core.extracted).toEqual([])
  })
})

/** The dev server's end of the channel to the provider: what it posted, and a way to say what the provider says. */
function fakeLink() {
  const posted: ToProvider[] = []
  let receive: (message: ToDevServer) => void = () => {}
  const link: Link<ToProvider, ToDevServer> = {
    post: (message) => posted.push(message),
    listen: (listener) => {
      receive = listener
    },
  }
  return { link, posted, say: (message: ToDevServer) => receive(message) }
}

const docgen = async () => async (id: string) => core.extracted.push(id)

describe('one dev server per Storybook channel', () => {
  it('shares the dev server between the hooks, whose presets differ, so startup does not undo the browser', async () => {
    const heard: ToProvider[] = []
    const listener = new BroadcastChannel('caliper-docgen-storybook')
    listener.addEventListener('message', (event) => heard.push((event as MessageEvent<ToProvider>).data))
    try {
      const listeners = new Map<string, (payload?: { storyId?: unknown }) => void>()
      const serverChannel = {
        on: (event: string, on: (payload?: { storyId?: unknown }) => void) => listeners.set(event, on),
      }
      // Storybook builds a fresh presets wrapper for each hook; the channel is the same object.
      const first = { ...devServerOptions({ prefetchStories: 2 }).options, channel: serverChannel }
      const second = { ...devServerOptions({ prefetchStories: 2 }).options, channel: serverChannel }
      experimental_serverChannel(serverChannel, first)
      listeners.get(SET_CURRENT_STORY)!({ storyId: 'card--basic' })
      experimental_devServer({}, second)
      await vi.waitFor(() => expect(core.extracted).toEqual(['button']))
      await new Promise((done) => setTimeout(done, 50))
      // The browser shows Card: its neighbour Menu is prefetched, never the opening Button's neighbour Card.
      expect(heard).toEqual([{ type: 'prefetch', provider: undefined, entries: [story('menu--basic')] }])
    } finally {
      listener.close()
    }
  })
})

// The lifecycle itself is tested in lifecycle.test.ts; these test the dev server's translation to and from it.
describe('the dev server as an adapter of the answer lifecycle', () => {
  const answer = (component: string, pending: string[], revision = 1): ToDevServer => ({
    type: 'answer',
    provider: 'p1',
    component,
    revision,
    pending,
    revisionNow: revision,
  })
  const settled = (component: string, keys: string[], revision = 1): ToDevServer => ({
    type: 'settled',
    component,
    revision,
    keys,
    ok: true,
    revisionNow: revision,
  })

  it("asks the answering provider to watch an answer's pending keys, and the service again once they settle", async () => {
    const { link, posted, say } = fakeLink()
    const server = new DevServer(devServerOptions().options, link, docgen)
    server.shown('card--basic', 'tab-a')
    say(answer('card', ['Card', 'CardHeader']))
    expect(posted).toEqual([
      { type: 'watch', provider: 'p1', component: 'card', revision: 1, keys: ['Card', 'CardHeader'] },
    ])
    say(settled('card', ['Card', 'CardHeader']))
    await vi.waitFor(() => expect(core.extracted).toEqual(['card']))
  })

  it('follows each browser by its channel sender id, and refreshes for whichever shows the component', async () => {
    const { link, say } = fakeLink()
    const server = new DevServer(devServerOptions().options, link, docgen)
    server.shown('card--basic', 'tab-a')
    server.shown('menu--basic', 'tab-b')
    say(answer('card', ['Card']))
    say(settled('card', ['Card']))
    await vi.waitFor(() => expect(core.extracted).toEqual(['card']))
  })

  it('sends the next stories to the provider that answered last, an empty list too', async () => {
    const wide = fakeLink()
    const widening = new DevServer(devServerOptions({ prefetchStories: 2 }).options, wide.link, docgen)
    wide.say(answer('button', []))
    widening.shown('button--ghost')
    await vi.waitFor(() =>
      expect(wide.posted).toEqual([{ type: 'prefetch', provider: 'p1', entries: [story('card--basic')] }]),
    )

    // The last component has no neighbour: the empty list still replaces what the provider has queued.
    const last = fakeLink()
    new DevServer(devServerOptions({ prefetchStories: 3 }).options, last.link, docgen).shown('menu--basic')
    await vi.waitFor(() => expect(last.posted).toEqual([{ type: 'prefetch', provider: undefined, entries: [] }]))

    const narrow = fakeLink()
    const server = new DevServer(devServerOptions().options, narrow.link, docgen)
    server.shown('button--ghost')
    await server.start()
    await new Promise((resolve) => setTimeout(resolve, 10))
    expect(narrow.posted).toEqual([])
  })
})

describe('preset', () => {
  it('registers the provider after existing ones, with only cloneable options', async () => {
    const react = { moduleSpecifier: '/react/docgen-worker.js' }
    const options = { srcDirs: ['lib'], fallback: 'never' as const, presets: { apply: () => {} } }
    const [first, ours, ...rest] = await experimental_docgenProvider([react], options)
    expect(first).toBe(react)
    expect(rest).toEqual([])
    expect(ours?.options).toEqual({
      srcDirs: ['lib'],
      exclude: undefined,
      excludePrefixes: undefined,
      tsconfigPath: undefined,
      skipHtmlProps: undefined,
      htmlAttributes: undefined,
      cache: undefined,
      collapseInheritedProps: undefined,
      lazy: undefined,
      fallback: 'never',
    })
    expect(ours?.moduleSpecifier).toMatch(/provider\.(js|ts)$/)
    expect(existsSync(ours!.moduleSpecifier.replace(/\.js$/, '.ts')) || existsSync(ours!.moduleSpecifier)).toBe(true)
  })

  it('fails when Storybook starts for an option that is not a choice', () => {
    expect(() => experimental_docgenProvider([], { fallback: 'always' as never })).toThrow(
      "[caliper-docgen] fallback is 'always', expected 'degraded' or 'never'",
    )
  })

  it('forwards every option key to the worker', async () => {
    const options = {
      srcDirs: ['lib'],
      exclude: ['x'],
      excludePrefixes: ['Internal'],
      tsconfigPath: 'tsconfig.json',
      skipHtmlProps: true,
      htmlAttributes: 'curated',
      cache: false,
      collapseInheritedProps: 'all',
      lazy: false,
      prefetchStories: 3,
      checker: false,
      semanticWaitMs: 7,
      semanticWaitEmptyMs: 70,
      fallback: 'never',
    } satisfies Record<keyof CaliperStorybookOptions, unknown>
    const [ours] = await experimental_docgenProvider([], options)
    expect(ours?.options).toEqual(options)
  })

  it("leaves out Storybook's own cache, which shares the options object with the addon's", async () => {
    const storybookCache = { get: async () => undefined, set: async () => undefined }
    const [ours] = await experimental_docgenProvider([], { srcDirs: ['lib'], cache: storybookCache })
    expect(ours?.options).toHaveProperty('cache', undefined)
    expect(structuredClone(ours?.options)).toEqual({ srcDirs: ['lib'] })
  })

  it('turns on the docgen server', async () => {
    expect(await isDocgenProviderEnabled()).toBe(true)
  })

  it('defaults semanticWaitMs to 30s during static production builds unless overridden or checker is off', async () => {
    const [prod] = await experimental_docgenProvider([], { srcDirs: ['src'], configType: 'PRODUCTION' })
    expect(prod?.options).toMatchObject({ semanticWaitMs: 30_000 })

    const [prodOverride] = await experimental_docgenProvider([], {
      srcDirs: ['src'],
      configType: 'PRODUCTION',
      semanticWaitMs: 500,
    })
    expect(prodOverride?.options).toMatchObject({ semanticWaitMs: 500 })

    const [prodNoChecker] = await experimental_docgenProvider([], {
      srcDirs: ['src'],
      configType: 'PRODUCTION',
      checker: false,
    })
    expect(prodNoChecker?.options).toHaveProperty('semanticWaitMs', undefined)

    const [dev] = await experimental_docgenProvider([], { srcDirs: ['src'], configType: 'DEVELOPMENT' })
    expect(dev?.options).toHaveProperty('semanticWaitMs', undefined)
  })
})
