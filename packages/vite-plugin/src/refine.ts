import type { EnvironmentModuleNode } from 'vite'
import * as napi from 'caliper-docgen-napi'
import type { IncrementalUpdate } from 'caliper-docgen-napi'
import type { DiagnosticReporter } from './diagnostics.js'
import { invalidateDeclaringModules } from './docgen-info.js'
import type { CaliperDocgenOptions } from './options.js'
import { relativizeUpdate } from './relativize.js'
import { assertSchemaVersion, expandDiagnostics } from './schema.js'
import { updatePayload } from './update.js'

/** What the plugin uses of Vite's client environment. */
export interface ClientEnvironment {
  name: string
  hot: { send(event: string, data?: unknown): void }
  moduleGraph?: {
    getModuleById(id: string): EnvironmentModuleNode | undefined
    getModulesByFile(file: string): Set<EnvironmentModuleNode> | undefined
    invalidateModule(mod: EnvironmentModuleNode): void
  }
  reloadModule?(mod: EnvironmentModuleNode): Promise<void>
}

/** What the checker's answers need of the plugin's state, read when they arrive. */
interface RefineHost {
  options: CaliperDocgenOptions & { injectDocgenInfo?: boolean }
  /** The plugin's state as it is when an answer arrives. */
  state(): { sessionId: number; latestRevision: number; reporter: DiagnosticReporter; root: string }
  virtualId: string
}

/**
 * Runs `step` until it reports nothing more. Each step that reports something has taken at least one answer, so this
 * ends; recursion because the steps are one after another by design.
 */
async function untilNothingMore(step: () => Promise<boolean>): Promise<void> {
  if (await step()) await untilNothingMore(step)
}

/**
 * Asks the checker for what it has not answered (ADR 0022: structural first). Asking never holds up a change or a
 * request: answers are applied one at a time, after the structural output they refine has gone out.
 */
export function createRefiner(host: RefineHost) {
  const { options } = host
  let refinement: Promise<unknown> = Promise.resolve()

  /**
   * Asks the checker for the components it has not answered for and keeps its answers in the session: the update that
   * takes a client holding the structural output to the one with them, at the revision they refine. `undefined` when
   * the checker is off, answered nothing, or a newer change has replaced the output it answered for.
   */
  async function refine(): Promise<IncrementalUpdate | undefined> {
    if (options.checker === false) return undefined
    const json = await napi.sessionRefine(host.state().sessionId)
    if (!json) return undefined
    const update = assertSchemaVersion(JSON.parse(json) as IncrementalUpdate, 'update')
    if (update.revision !== host.state().latestRevision) return undefined
    const { reporter } = host.state()
    reporter.report(
      expandDiagnostics(update.diagnostics, update.nameLists),
      expandDiagnostics(update.removedDiagnostics, update.nameLists),
    )
    return update
  }

  /**
   * A build has no client to update, so it waits for the checker: what `load` serves is its answer. A component the
   * checker was too slow for is asked again once it has the others, until none is left.
   */
  async function refineForBuild(context: { warn(message: string): void }): Promise<void> {
    try {
      await untilNothingMore(async () => (await refine()) !== undefined)
    } catch (error) {
      context.warn(
        `[caliper-docgen] the checker could not answer, so the props are the structural resolver's: ${String(error)}`,
      )
    }
  }

  /**
   * Dev server: refine in the background and send what the checker answered as one more update each time, asking again
   * for the components it was too slow for.
   */
  function refineInBackground(env: ClientEnvironment | undefined, file: string): void {
    if (options.checker === false || !env) return
    const earlier = refinement
    refinement = (async () => {
      await earlier
      try {
        await untilNothingMore(async () => {
          const update = await refine()
          if (!update) return false
          const payload = updatePayload(file, relativizeUpdate(update, host.state().root))
          env.hot.send('caliper-docgen:update', payload)
          const graph = env.moduleGraph
          if (!graph) return true
          const virtual = graph.getModuleById(host.virtualId)
          if (virtual) graph.invalidateModule(virtual)
          const docgenModules = options.injectDocgenInfo ? invalidateDeclaringModules(graph, update, '') : []
          const reloads = [...(virtual ? [virtual] : []), ...docgenModules]
          await Promise.all(reloads.map((mod) => env.reloadModule?.(mod)))
          return true
        })
      } catch (error) {
        console.warn(`[caliper-docgen] the checker's answer could not be applied: ${String(error)}`)
      }
    })()
  }

  return { refineForBuild, refineInBackground }
}
