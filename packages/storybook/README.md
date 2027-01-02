# caliper-docgen-storybook

A **Storybook 11+** addon that answers Storybook's docgen requests from a live caliper-docgen session, using the built-in TypeScript 7.1 checker by default with an instant OXC structural fallback (`checker: false` runs the structural resolver alone).

> **Using Storybook 10?** `caliper-docgen-storybook` requires Storybook 11's docgen server (`experimental_docgenProvider` and `features.docgenServer`). On Storybook 10 (or Storybook 11 with `features.docgenServer: false`), use [`caliper-docgen-vite-plugin`](https://www.npmjs.com/package/caliper-docgen-vite-plugin) with `injectDocgenInfo: true` instead.

```bash
npm install --save-dev caliper-docgen-storybook
```

```ts
// .storybook/main.ts
import type { StorybookConfig } from '@storybook/react-vite'

const config: StorybookConfig = {
  framework: '@storybook/react-vite',
  stories: ['../src/**/*.stories.tsx'],
  addons: [{ name: 'caliper-docgen-storybook', options: { srcDirs: ['src'] } }],
}
export default config
```

The addon registers a docgen provider (`experimental_docgenProvider`) and turns on `features.docgenServer`. For each story file, the provider:

1. Resolves `meta.component` (and `meta.subcomponents`) to a file and export, the way Storybook does.
2. Finds that component in the session. A component imported through a barrel file is matched by its exported name.
3. Converts its `react-docgen-typescript`-shaped docs to argTypes with `@storybook/react`'s own converter, after the same filtering React's docgen applies.

Before answering, the provider compares every source file's mtime and size with the last look and applies the changed ones, so an answer always includes the edits saved before the request.

## Options

| Option | Default | Meaning |
| --- | --- | --- |
| `srcDirs` | `['src']` | Directories to extract from, relative to Storybook's working directory. |
| `exclude` |  | Glob patterns to skip, gitignore-style and relative to each source directory: `**/*.fixture.tsx`, `legacy/`. A bare name such as `Button` matches only a file or folder named exactly that. |
| `excludePrefixes` |  | Leave out components whose name starts with any of these prefixes: `['Internal']` skips `InternalPanel` and `InternalCard`. `exclude` skips files; this skips components by name. |
| `tsconfigPath` |  | Path to `tsconfig.json` for path aliases and `customConditions`. |
| `skipHtmlProps` | `false` | Leave out the HTML attributes a component inherits from its element. |
| `htmlAttributes` | `'full'` | `'full'` makes all inherited HTML attributes known to resolution, `'curated'` keeps a compact subset (handlers, `aria-*`, `ref`, common attributes), and `'none'` omits them. Wins over `skipHtmlProps`. |
| `cache` | `true` | Read and write the on-disk caches under `node_modules/.cache`. `false` reads and writes nothing there and parses everything every run; the output is the same. |
| `collapseInheritedProps` | `'dependencies'` | `'dependencies'` lists own props, API props, and inherited attributes the component uses while collapsing unused DOM/ARIA/style-system bulk (>30 ambient dependency props or >200 props from any source) into named layers. `'all'` also collapses project sources >30 props. `'none'` lists every inherited prop as a Controls row. |
| `lazy` | `true` | Resolve a component when a story asks for it. `false` resolves every component at start; the answers are the same. |
| `prefetchStories` | `1` | How many stories' components to document before the browser asks. At `storybook dev` startup, the opening story's component is extracted first so checker props are already cached when the browser opens; after that, the next `prefetchStories - 1` sidebar stories are resolved in the background. `0` waits for the browser. |
| `checker` | `true` | Keep the built-in TypeScript checker warm and ask it for the component a story shows. A story waits up to `semanticWaitMs` for it and otherwise shows structural props immediately, replacing them live when the checker answers without a page reload. Nothing extra to install: the checker is built into the native binding. `false` never starts it. |
| `semanticWaitMs` | `150` | How many milliseconds a story waits for the checker before showing structural props. |
| `semanticWaitEmptyMs` | `2000` | How many milliseconds a story waits for the checker when the structural pass lists no props (for example `ComponentProps<typeof Button>` of an unmodeled library). Clamped to at least `semanticWaitMs`. |
| `fallback` | `'degraded'` | `'degraded'`: a component whose extraction reported a warning or error goes to React's docgen; an `info`-only opaque prop does not. Once the checker answers, warnings about structural gaps it replaced no longer trigger fallback. `'never'`: always answer from caliper-docgen. |

`loadDependencies` was removed: the checker reads the types props take from packages, and setting it throws.

A story whose component caliper-docgen cannot find goes to React's docgen, which stays registered underneath. Each delegated component is logged once as a warning with the diagnostics that caused it.

The defaults narrow inherited DOM and style-system bulk (`collapseInheritedProps: 'dependencies'`) so Controls stays focused on own props, API props, and inherited attributes the component uses. Pass `collapseInheritedProps: 'none'` to expand every inherited prop. A session that asked the checker for every component of a 938-component Chakra and MUI app peaked at about 1 GB, against 380 MB with `checker: false`.

## Differences from React's docgen

On the same components, argTypes can differ from React's docgen in two minor ways:

- A string default keeps double quotes: `"md"` where React's docgen shows the source text, `'md'` (code defaults come from OXC syntax in both checker and structural modes).
- With `checker: false` or before the checker answers, structural type text is printed as written: `MouseEvent<HTMLButtonElement>` where the checker prints `MouseEvent<HTMLButtonElement, MouseEvent>`, and `{ date?: string }` where it prints `{ date?: string | undefined; }`.

## Known limits (alpha)

- A prop inside a collapsed inheritance layer has no Controls row, and a story arg naming one shows as undocumented. Set `collapseInheritedProps: 'none'` to list every inherited prop.
- The component's body and call sites decide which inherited DOM attributes (`className`, `onClick`, `aria-*`) get a Controls row. A component whose body only hands its props on whole (`useThing(props)`), or that has no body to read (a `.d.ts` declaration), shows none unless passed at call sites. Members the props type declares itself are always listed; set `collapseInheritedProps: 'none'` to list all attributes.
- A cold story shows structural props first and replaces them live when the checker finishes. Without startup prefetch, Chakra's `Button` received checker props 0.7 to 2.9 s after its request.
- The canonical output schema (version 8) can change between pre-1.0 releases.
- Wrapper calls with no type argument (`createIconLoader('x')`, `lazy(() => import(...))`) are not recognized, so a story for one goes to React's docgen.
- Edits to dependency declarations outside `srcDirs`, including a symlinked workspace package, are not noticed until Storybook restarts.
- Symlinked directories under a source directory are not followed; file discovery emits an `IO_ERROR` warning naming each skipped symlink so you can add its target directory to `srcDirs`.
