# caliper-docgen-vite-plugin

A Vite plugin that exposes your React components' props on a virtual module and updates it through HMR as you edit. Each change is published from caliper-docgen's OXC structural resolver first (single-file updates around 2 ms), then again with the props the built-in TypeScript checker gives, as `extract` and the Storybook 11 addon do. `checker: false` keeps the structural resolver alone.

```bash
npm install --save-dev caliper-docgen-vite-plugin
```

```ts
// vite.config.ts
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import { caliperDocgen } from 'caliper-docgen-vite-plugin'

export default defineConfig({
  plugins: [react(), caliperDocgen({ srcDirs: ['src'] })],
})
```

```ts
import docgen from 'virtual:caliper-docgen'

// Schema v8 stores prop-set ids on each component and interns prop definitions in `docgen.props`.
const [firstSetId] = docgen.components['Button'].props
const label = docgen.props[docgen.propSets[firstSetId].label]
```

## Options

| Option | Default | Meaning |
| --- | --- | --- |
| `srcDirs` | (required) | Source directories to scan for React components. |
| `exclude` | `[]` | Extra gitignore-style glob patterns to skip, relative to each source directory. |
| `excludePrefixes` | `[]` | Leave out components whose name starts with any of these prefixes: `['Internal']` skips `InternalPanel` and `InternalCard`. `exclude` skips files; this skips components by name. |
| `htmlAttributes` | `'full'` | Which inherited HTML attributes are known to resolution: `'full'`, `'curated'`, or `'none'`. Wins over `skipHtmlProps`. |
| `skipHtmlProps` | `false` | Leave out inherited HTML attributes (same as `htmlAttributes: 'none'`). |
| `collapseInheritedProps` | `'dependencies'` | `'dependencies'` lists own, API, and body/call-site-used props while collapsing unused DOM/ARIA/style-system bulk into named layers; `'all'` also collapses project sources >30 props; `'none'` expands every inherited prop flat. |
| `cache` | `true` | Read and write on-disk caches under `node_modules/.cache`. `false` skips disk caching; output is identical. |
| `checker` | `true` | Ask the built-in TypeScript checker for each component's props. The dev server never waits for it: its props arrive as a second `caliper-docgen:update` at the revision they refine, and `vite build` waits for it. `false` keeps the structural resolver's props alone. |
| `injectDocgenInfo` | `false` | Assign each component's `react-docgen-typescript`-shaped `__docgenInfo` during transform (for Storybook 10 or Storybook 11 without the docgen server). |
| `logLevel` | `'warn'` | Least severe diagnostic to log once each: `'error'`, `'warn'`, `'info'`, or `'silent'`. |
| `onDiagnostic` |  | Callback invoked once for every diagnostic regardless of `logLevel`. |

`loadDependencies` was removed: the checker reads the types props take from packages, and setting it throws.

## HMR updates

On every change, the virtual module reloads with the same output a fresh extraction would give, including removed components, enums, and diagnostics. To apply deltas yourself, listen for `caliper-docgen:update`:

```ts
import.meta.hot?.on(
  'caliper-docgen:update',
  ({ updatedKeys, updatedComponents, props, propSets, nameLists, removedKeys, diagnostics, removedDiagnostics }) => {
    // Events arrive in revision order, each a delta from the previous one:
    // delete removedKeys, set updatedKeys[i] to updatedComponents[i],
    // merge props, propSets, and nameLists, drop removedDiagnostics, and add diagnostics.
  },
)
```

With the checker on, each change is followed by a second event at the same revision, carrying the checker's entries for the components the change re-resolved; apply it like any other. A change to a `tsconfig.json`, `package.json`, or lockfile in or above `srcDirs` re-extracts everything and arrives as an ordinary update event. In `vite build --watch`, editing any file under `srcDirs` or those config files triggers a rebuild; a build fails if extraction fails.

## Storybook 10 (or Storybook 11 without the docgen server)

On Storybook 10, or Storybook 11 with `features.docgenServer: false`, Storybook reads each component's `__docgenInfo`. With `injectDocgenInfo: true`, the plugin assigns it from the session in `react-docgen-typescript` shape and re-transforms affected modules on edit. Disable Storybook's own docgen plugin so it does not overwrite `__docgenInfo`:

```ts
// .storybook/main.ts
import type { StorybookConfig } from '@storybook/react-vite'
import { caliperDocgen } from 'caliper-docgen-vite-plugin'

const config: StorybookConfig = {
  framework: '@storybook/react-vite',
  stories: ['../src/**/*.stories.tsx'],
  typescript: { reactDocgen: false },
  viteFinal: (config) => ({
    ...config,
    plugins: [...(config.plugins ?? []), caliperDocgen({ srcDirs: ['src'], injectDocgenInfo: true })],
  }),
}
export default config
```

Each assignment sits in a `try` block, so a component the module cannot reach by name (such as an anonymous default export) keeps no docs instead of failing. On Storybook 11 with the docgen server enabled, use [`caliper-docgen-storybook`](https://www.npmjs.com/package/caliper-docgen-storybook) instead.

Extraction runs on OXC through [`caliper-docgen-napi`](https://www.npmjs.com/package/caliper-docgen-napi). Requires Vite 7 or 8. The virtual module uses the canonical output format (schema v8), not `react-docgen-typescript` shape.

Docs and benchmarks: [orin-dx.com/tools/caliper](https://orin-dx.com/tools/caliper/). Source: [github.com/orin-dx/caliper](https://github.com/orin-dx/caliper).

## License

FSL-1.1-MIT. Each version becomes MIT two years after its release.
