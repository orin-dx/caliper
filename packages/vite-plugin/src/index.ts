import type { Plugin, ResolvedConfig, ViteDevServer, HotUpdateOptions } from 'vite'
import * as napi from 'caliper-docgen-napi'
import type { ExtractionOutput, IncrementalUpdate, RdtComponentDoc } from 'caliper-docgen-napi'
import { DiagnosticReporter } from './diagnostics.js'
import {
  ComponentFiles,
  docgenAssignments,
  extractExportBindings,
  invalidateDeclaringModules,
  jsonExpression,
} from './docgen-info.js'
import { toNapiOptions, type CaliperDocgenOptions } from './options.js'
import { canonicalPath, isInsideDir, relativizePath, resolvePath } from './paths.js'
import { createRefiner, type ClientEnvironment } from './refine.js'
import { relativizeDocgenInfo, relativizeOutput, relativizeUpdate } from './relativize.js'
import { assertSchemaVersion, expandDiagnostics } from './schema.js'
import { changeFailure, updatePayload } from './update.js'
import { assertValidOptions } from './validate.js'

const VIRTUAL_ID = 'virtual:caliper-docgen'
const RESOLVED_VIRTUAL_ID = `\0${VIRTUAL_ID}`
const TS_FILE = /\.(?:[cm]?ts|tsx)$/

/** A session's cold extraction is revision 1; every change that alters the output publishes the next one. */
const FIRST_REVISION = 1

export type { CaliperDocgenUpdate } from './update.js'
export type { CaliperDocgenOptions } from './options.js'
export type { DiagnosticLevel } from './diagnostics.js'

export function caliperDocgen(options: CaliperDocgenOptions): Plugin {
  assertValidOptions(options)
  let sessionId: number | undefined
  let closed = false
  let root: string
  let command: 'build' | 'serve' | undefined
  // `vite build --watch`: Rollup's buildEnd hook fires once per rebuild, not
  // once when the watch process actually shuts down — closeWatcher is the
  // correct once-per-process hook for that. See buildEnd's own comment below.
  let isWatchBuild = false
  let resolvedSrcDirs: string[] = []
  // Holds the in-flight init promise so hotUpdate and load can await it.
  let initPromise: Promise<void> | null = null
  // The newest revision this plugin has seen; an update that reports it again changed nothing.
  let latestRevision = FIRST_REVISION
  // Changes are applied and announced one at a time: each update is a delta from the revision before it, so a
  // client must receive them in revision order. The session serializes writers anyway.
  let previousChange: Promise<unknown> = Promise.resolve()
  // `vite build --watch` changes applied before the next rebuild's load().
  let pendingWatchChanges: Promise<string | undefined>[] = []
  let extracted = false
  const componentFiles = new ComponentFiles()
  let reporter = new DiagnosticReporter(options.logLevel ?? 'warn', console, options.onDiagnostic)

  const napiOptions = () => toNapiOptions(options, resolvedSrcDirs)
  const state = () => ({ sessionId: sessionId!, latestRevision, reporter, root })
  const { refineForBuild, refineInBackground } = createRefiner({ options, state, virtualId: RESOLVED_VIRTUAL_ID })

  function isSrcFile(file: string): boolean {
    const normalized = canonicalPath(resolvePath(root, file))
    return TS_FILE.test(normalized) && resolvedSrcDirs.some((dir) => isInsideDir(normalized, dir))
  }

  /** A source file, or a tsconfig, `package.json` or lockfile whose change rebuilds the session. */
  function isTrackedFile(file: string): boolean {
    return isSrcFile(file) || napi.isResolutionConfig(sessionId!, file)
  }

  function closeSessionOnce(): void {
    if (closed || sessionId === undefined) return
    closed = true
    napi.closeSession(sessionId)
  }

  /** Runs `task` after every earlier one has finished, failed or not. */
  function inOrder<T>(task: () => Promise<T>): Promise<T> {
    const earlier = previousChange
    const run = (async () => {
      try {
        await earlier
      } catch {
        // An earlier change's failure belongs to its own caller.
      }
      return task()
    })()
    previousChange = run
    return run
  }

  /** Applies one file change to the session; `undefined` when it produced no new revision. */
  async function applyChange(file: string): Promise<IncrementalUpdate | undefined> {
    const json = await napi.extractFileIncremental(file, sessionId!, napiOptions())
    const update = assertSchemaVersion(JSON.parse(json) as IncrementalUpdate, 'update')
    if (update.revision <= latestRevision) return undefined
    latestRevision = update.revision
    const added = expandDiagnostics(update.diagnostics, update.nameLists)
    const removed = expandDiagnostics(update.removedDiagnostics, update.nameLists)
    reporter.report(added, removed)
    componentFiles.apply(update)
    return update
  }

  return {
    name: 'caliper-docgen',

    configResolved(config: ResolvedConfig) {
      ;({ root, command } = config)
      root = canonicalPath(root)
      if (config.logger)
        reporter = new DiagnosticReporter(options.logLevel ?? 'warn', config.logger, options.onDiagnostic)
      isWatchBuild = command === 'build' && Boolean(config.build?.watch)
      resolvedSrcDirs = options.srcDirs.map((dir) => canonicalPath(resolvePath(root, dir)))
      // sessionId is foundational to every other hook, so log and rethrow on createSession failure.
      try {
        sessionId = napi.createSession(napiOptions())
        closed = false
      } catch (error) {
        console.error('[caliper-docgen] createSession failed:', error)
        throw error
      }
    },

    // A build has no dev server to run the cold extraction, and a build that
    // cannot extract must fail rather than ship an empty virtual module.
    async buildStart() {
      if (command !== 'build') return
      if (isWatchBuild) {
        // Source files no bundle module imports must still trigger a rebuild, since the docs come from them, and so must
        // the configuration that decides how their imports resolve.
        for (const dir of resolvedSrcDirs) this.addWatchFile(dir)
        for (const file of napi.resolutionConfigFiles(sessionId!)) this.addWatchFile(file)
        const results = await Promise.all(pendingWatchChanges)
        const failures = results.filter(Boolean)
        pendingWatchChanges = []
        // A change that did not apply leaves the docs stale, so the rebuild fails instead of shipping them.
        if (failures.length > 0) this.error(failures.join('\n'))
      }
      // A watch rebuild reuses the session; its changes arrived through watchChange.
      if (extracted) {
        await refineForBuild(this)
        return
      }
      try {
        const json = await napi.initializeSession(sessionId!, napiOptions())
        const output = assertSchemaVersion(JSON.parse(json) as ExtractionOutput, 'output')
        reporter.report(expandDiagnostics(output.diagnostics, output.nameLists))
        componentFiles.index(output)
        extracted = true
      } catch (error) {
        this.error(`[caliper-docgen] extraction failed: ${String(error)}`)
      }
      await refineForBuild(this)
    },

    // `vite build --watch` never calls hotUpdate; Rollup reports each changed file here before rebuilding.
    async watchChange(id: string) {
      if (!isTrackedFile(id)) return
      const change = inOrder(async () => {
        try {
          await applyChange(id)
        } catch (error) {
          // Said now, and again when the rebuild that follows fails for it.
          const failure = changeFailure(id, error)
          this.warn(failure)
          return failure
        }
      })
      pendingWatchChanges.push(change)
      await change
    },

    configureServer(server: ViteDevServer) {
      // Vite guarantees configResolved fires before configureServer; sessionId and resolvedSrcDirs are safe here.
      // Cold extraction runs in the background so server startup is not blocked; hotUpdate and load await initPromise.
      /* oxlint-disable promise/prefer-await-to-then, promise/always-return, promise/prefer-await-to-callbacks */
      initPromise = napi
        .initializeSession(sessionId!, napiOptions())
        .then((json) => {
          const output = assertSchemaVersion(JSON.parse(json) as ExtractionOutput, 'output')
          reporter.report(expandDiagnostics(output.diagnostics, output.nameLists))
          componentFiles.index(output)
          const emitted = relativizeOutput(output, root)
          // environments.client.hot is Vite 6+ API; cast avoids typing fight across patch versions
          ;(server as any).environments?.client?.hot?.send('caliper-docgen:ready', {
            components: emitted.components,
            props: emitted.props,
            propSets: emitted.propSets,
            nameLists: emitted.nameLists,
          })
          refineInBackground((server as any).environments?.client as ClientEnvironment | undefined, '')
        })
        .catch((error: unknown) => {
          console.error('[caliper-docgen] initializeSession failed:', error)
        })
      /* oxlint-enable promise/prefer-await-to-then, promise/always-return, promise/prefer-await-to-callbacks */

      // A tsconfig, `package.json` or lockfile above the source directories changes how every import resolves; its
      // change reaches hotUpdate like a source file's and rebuilds the session there.
      server.watcher.add(napi.resolutionConfigFiles(sessionId!))
      // Do NOT return a function here: Vite executes functions returned from configureServer as post-middleware hooks
      // during createServer() startup, not on shutdown. Server shutdown closes the session in buildEnd().
    },

    async hotUpdate(opts: HotUpdateOptions) {
      // Vite 6+ supplies this.environment in hotUpdate; cast avoids typing differences across patch versions.
      const env = (this as any).environment as ClientEnvironment | undefined

      if (!env || env.name !== 'client' || !isTrackedFile(opts.file)) return
      if (initPromise) await initPromise
      const update = await inOrder(async () => {
        let applied: IncrementalUpdate | undefined
        try {
          applied = await applyChange(opts.file)
        } catch (error) {
          this.warn(changeFailure(opts.file, error))
          return
        }
        if (!applied) return
        env.hot.send(
          'caliper-docgen:update',
          updatePayload(relativizePath(opts.file, root), relativizeUpdate(applied, root)),
        )
        return applied
      })
      if (!update) return
      refineInBackground(env, relativizePath(opts.file, root))
      const docgenModules =
        options.injectDocgenInfo && env.moduleGraph
          ? invalidateDeclaringModules(env.moduleGraph, update, opts.file)
          : []
      const virtual = env.moduleGraph?.getModuleById(RESOLVED_VIRTUAL_ID)
      if (virtual) env.moduleGraph!.invalidateModule(virtual)
      if (!virtual && docgenModules.length === 0) return
      return [...opts.modules, ...docgenModules, ...(virtual ? [virtual] : [])]
    },

    // After other plugins have compiled the module, so the assignments are plain JavaScript appended at the end and
    // the existing source map stays valid.
    transform: {
      order: 'post',
      async handler(code: string, id: string) {
        if (!options.injectDocgenInfo) return
        const [rawFile = id] = id.split('?', 1)
        if (!isSrcFile(rawFile)) return
        const file = canonicalPath(resolvePath(root, rawFile))
        if (initPromise) await initPromise
        // Changes still being applied land first, so a module transformed after a save carries the saved docs.
        await inOrder(async () => {})
        const keys = componentFiles.keysIn(file)
        if (keys.length === 0 || typeof this.parse !== 'function') return
        let ast: ReturnType<typeof this.parse>
        try {
          ast = this.parse(code)
        } catch {
          return
        }
        const bindings = extractExportBindings(ast)
        const exportsByKey = new Map(keys.map((key) => [key, componentFiles.exportsOf(key)]))
        const docs = relativizeDocgenInfo(
          JSON.parse(await napi.sessionDocgenInfo(sessionId!, keys)) as Record<string, RdtComponentDoc>,
          root,
        )
        const assignments = docgenAssignments(docs, exportsByKey, bindings)
        if (!assignments) return
        return { code: `${code}\n${assignments}\n`, map: null }
      },
    },

    resolveId(id: string) {
      if (id === VIRTUAL_ID) return RESOLVED_VIRTUAL_ID
    },

    // Served from the session, so it always carries every change applied so far: removals, enums and diagnostics
    // included.
    async load(id: string) {
      if (id !== RESOLVED_VIRTUAL_ID) return
      if (initPromise) await initPromise
      try {
        const json = await napi.initializeSession(sessionId!, napiOptions())
        const output = assertSchemaVersion(JSON.parse(json) as ExtractionOutput, 'output')
        return `export default ${jsonExpression(JSON.stringify(relativizeOutput(output, root)))}`
      } catch (error) {
        this.error(`[caliper-docgen] extraction failed: ${String(error)}`)
      }
    },

    buildEnd() {
      // In `vite build --watch`, buildEnd fires once per rebuild; closeWatcher handles process shutdown.
      if (isWatchBuild) return
      closeSessionOnce()
    },

    closeWatcher() {
      closeSessionOnce()
    },
  }
}
