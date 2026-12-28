import type { Diagnostic, JsExtractOptions } from 'caliper-docgen-napi'
import type { DiagnosticLevel } from './diagnostics.js'

export interface CaliperDocgenOptions {
  srcDirs: string[]
  exclude?: string[]
  /** Leave out the HTML attributes a component inherits from its element. Same as `htmlAttributes: 'none'`. */
  skipHtmlProps?: boolean
  /** Which HTML attributes to list: all of them (`'full'`, the default), a compact subset (`'curated'`: handlers, `aria-*`, `ref`, common attributes) or none. Wins over `skipHtmlProps`. */
  htmlAttributes?: 'curated' | 'full' | 'none'
  /**
   * The least severe extraction diagnostic to log, once each: `'error'`, `'warn'` (the default), `'info'`, or
   * `'silent'` to log none.
   */
  logLevel?: DiagnosticLevel
  /** Called once for every diagnostic, whatever `logLevel` is. */
  onDiagnostic?: (diagnostic: Diagnostic) => void
  /** Assign each component its react-docgen-typescript docs as `__docgenInfo`, for Storybook without a docgen server. */
  injectDocgenInfo?: boolean
  /**
   * Read and write the on-disk caches under `node_modules/.cache`. Default: `true`; `false` reads and writes nothing
   * there and parses everything every run. The output is the same.
   */
  cache?: boolean
  /** Load the type declarations your props reference from installed packages. On by default; `false` skips it. */
  loadDependencies?: boolean
  /**
   * Which inherited sources to list as one inherited layer of names instead of prop by prop: large ambient ones (DOM
   * and ARIA attributes, style systems) from loaded dependencies and any source of more than 200 props, the project's
   * own included (the default), those and project sources of more than 30 props, or none.
   */
  collapseInheritedProps?: 'dependencies' | 'all' | 'none'
  /**
   * Ask the built-in TypeScript checker for each component's props. Default: `true`. Every output is published
   * structurally first, and the checker's props follow as a second `caliper-docgen:update` once it has answered;
   * `vite build` waits for it. `false` keeps the structural resolver's props alone, which is faster and misses what only
   * the checker evaluates.
   */
  checker?: boolean
}

/**
 * How long the checker may take over one component before the structural props stand, in milliseconds. The plugin
 * never waits on it in the dev server, so the wait only bounds how long a checker answer can trail the structural one.
 */
const SEMANTIC_WAIT_MS = 10_000

/**
 * What the native session is created with: the options, with the source directories made absolute. The session asks
 * the checker unless `checker: false`; it is asked for every component after the structural output is out
 * (`sessionRefine`), not per request, since the plugin serves the whole output as one module.
 */
export function toNapiOptions(options: CaliperDocgenOptions, srcDirs: string[]): JsExtractOptions {
  return {
    srcDirs,
    exclude: options.exclude,
    htmlAttributes: options.htmlAttributes ?? (options.skipHtmlProps ? 'none' : undefined),
    cache: options.cache,
    loadDependencies: options.loadDependencies,
    collapseInheritedProps: options.collapseInheritedProps,
    checker: options.checker,
    semanticWaitMs: SEMANTIC_WAIT_MS,
  }
}
