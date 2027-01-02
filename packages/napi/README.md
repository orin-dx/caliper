# caliper-docgen-napi

Native Node.js bindings for [caliper-docgen](https://github.com/orin-dx/caliper), letting JavaScript and TypeScript tools call the extractor directly.

```bash
npm install caliper-docgen-napi
```

The prebuilt native addon for your OS and CPU installs as an optional dependency (`caliper-docgen-napi-darwin-arm64`, `caliper-docgen-napi-linux-x64-gnu`, and so on). Most projects want [`caliper-docgen-vite-plugin`](https://www.npmjs.com/package/caliper-docgen-vite-plugin), [`caliper-docgen-storybook`](https://www.npmjs.com/package/caliper-docgen-storybook), or the [`caliper-docgen`](https://www.npmjs.com/package/caliper-docgen) CLI, which wrap this package.

## Usage

### One-shot extraction (structural, async)

`extractAll` runs the OXC structural resolver (no TypeScript checker) and returns the canonical JSON string (`ExtractionOutput`, schema v8):

```ts
import { extractAll, type ExtractionOutput } from 'caliper-docgen-napi'

const json = await extractAll({ srcDirs: ['src'] })
const output: ExtractionOutput = JSON.parse(json)

for (const [key, component] of Object.entries(output.components)) {
  const propNames = component.props.flatMap((setId) => Object.keys(output.propSets[setId]))
  console.log(key, propNames)
}
```

### Persistent session (with built-in TypeScript checker)

Sessions keep the built-in TypeScript checker warm by default (`checker: false` runs structural-only) and return `react-docgen-typescript`-shaped `__docgenInfo` (`RdtComponentDoc`) or TOON slices on demand.

```ts
import {
  closeSession,
  createSession,
  ensureFresh,
  initializeSessionIndex,
  sessionComponentAnswers,
  type RdtComponentDoc,
  type SessionIndex,
} from 'caliper-docgen-napi'

const options = { srcDirs: ['src'], lazy: true }

// Sync: allocates a session id
const sessionId = createSession(options)

try {
  // Async: parses and indexes files without resolving every component up front
  const index: SessionIndex = JSON.parse(await initializeSessionIndex(sessionId, options))
  const keys = Object.keys(index.components)

  // Sync: resolves requested keys (asks the built-in checker within semanticWaitMs)
  const answers: Record<string, { docgenInfo: RdtComponentDoc; awaitsChecker: boolean }> = JSON.parse(
    sessionComponentAnswers(sessionId, keys.slice(0, 1)),
  )
  console.log(answers)

  // Async: stats tracked files and applies any edits made on disk
  await ensureFresh(sessionId)
} finally {
  // Sync: releases session resources
  closeSession(sessionId)
}
```

Async functions (`Promise<string | number | boolean>`): `extractAll`, `initializeSession`, `initializeSessionIndex`, `extractFileIncremental`, `ensureFresh`, `sessionPrefetch`, `sessionCheckerSettled`.

Sync functions: `createSession`, `sessionDocgenInfo`, `sessionComponentAnswers`, `sessionComponentToon`, `sessionCancel`, `resolutionConfigFiles`, `isResolutionConfig`, `closeSession`.

## Options (`JsExtractOptions`)

| Option | Default | Meaning |
| --- | --- | --- |
| `srcDirs` | (required) | Source directories to scan. |
| `exclude` | `[]` | Extra gitignore-style glob patterns to exclude, relative to each source directory. |
| `excludePrefixes` | `[]` | Leave out components whose name starts with any of these prefixes: `['Internal']` skips `InternalPanel` and `InternalCard`. `exclude` skips files; this skips components by name. |
| `htmlAttributes` | `'full'` | `'full'`, `'curated'`, or `'none'` for inherited `@types/react` HTML attributes. |
| `tsconfigPath` | nearest `tsconfig.json` | Explicit tsconfig for module resolution. |
| `extraBuiltins` | `[]` | Additional type names treated as recognized builtins. |
| `cacheDir` | `node_modules/.cache/caliper-docgen` | Directory for the parse cache and the checker's kept answers. |
| `cache` | `true` | Enable on-disk caches; `false` reads and writes nothing there. |
| `collapseInheritedProps` | `'dependencies'` | `'dependencies'`, `'all'`, or `'none'` (`'none'` expands every inherited prop flat). |
| `lazy` | `false` | Session only: resolve components on demand when queried. |
| `checker` | `true` | Session only: ask the built-in TypeScript checker per component; `false` stays structural. |
| `semanticWaitMs` | `150` | Session only: milliseconds to wait for the checker before returning structural props. |
| `semanticWaitEmptyMs` | `2000` | Session only: wait budget when the structural pass lists no props. |

`loadDependencies` was removed: the checker reads the types props take from packages, and setting it throws.

Project page: [orin-dx.com/tools/caliper](https://orin-dx.com/tools/caliper/). Source: [github.com/orin-dx/caliper](https://github.com/orin-dx/caliper).

## License

FSL-1.1-MIT. Each version becomes MIT two years after its release.
