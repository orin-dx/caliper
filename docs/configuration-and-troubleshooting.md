# Configuration and troubleshooting

## Configuration file (`docgen.config.ts`)

The CLI automatically searches upward from the current working directory for `docgen.config.ts`, stopping at a workspace root (`pnpm-workspace.yaml`, `turbo.json`, `.moon/workspace.yml`) or filesystem root. Pass `--config <path>` to load a specific file.

The file is evaluated with Node and `tsx` (`node --input-type=module` with `--import=tsx/esm`). Its default export may be a plain object, a function returning one, or a promise resolving to one. Relative paths in `srcDirs`, `tsconfigPath`, and `cacheDir` resolve relative to the config file's directory. CLI flags override config values.

Unknown keys and unrecognized enum values fail immediately with a diagnostic naming the valid keys — Caliper never silently ignores a typo.

```ts
// docgen.config.ts
export default {
  srcDirs: ['src/components'],
  excludePatterns: ['**/*.fixture.tsx', 'internal/'],
  htmlAttributes: 'full',
  collapseInheritedProps: 'dependencies',
  checker: true,
}
```

### Supported keys

| Key | Type | Default | CLI override | Meaning |
| --- | --- | --- | --- | --- |
| `srcDirs` | `string[]` | `['./src']` | `--src` | Directories to scan for `.ts`/`.tsx`/`.mts`/`.cts` files. |
| `excludePatterns` | `string[]` | `[]` | — | Extra gitignore-style globs relative to each source directory (on top of built-in `.stories.`, `.test.`, `.spec.`, `__snapshots__`, `node_modules`). |
| `excludePrefixes` | `string[]` | `[]` | `--exclude-prefixes` | Leave out components whose name starts with any of these prefixes (comma-separated on the command line, where a flag replaces the config's list): `['Internal']` skips `InternalPanel`. `excludePatterns` skips files; this skips components by name. `extract` only. |
| `htmlAttributes` | `'full' \| 'curated' \| 'none'` | `'full'` | `--html-attributes` | Which inherited `@types/react` HTML attributes are known to resolution: all (`full`), a compact subset (`curated`), or none (`none`). |
| `collapseInheritedProps` | `'dependencies' \| 'all' \| 'none'` | `'dependencies'` | `--collapse-inherited-props` | How inherited bulk is shown: `dependencies` lists own, API, and body/call-site-used props while collapsing unused DOM/ARIA/style-system sources (>30 ambient dependency props or >200 props from any source) into named layers; `all` also collapses project sources >30 props; `none` expands every inherited prop flat. |
| `tsconfigPath` | `string` | nearest `tsconfig.json` | — | Explicit tsconfig used for path aliases and `customConditions`. |
| `cacheDir` | `string` | `node_modules/.cache/caliper-docgen` | `--cache-dir` | Directory for the parse cache, dependency export index, and kept checker answers. |
| `cache` | `boolean` | `true` | `--no-cache` | Set `false` to skip reading and writing on-disk caches; output is identical. |
| `extraBuiltins` | `string[]` | `[]` | `--extra-builtins` | Extra type names treated as recognized builtins without an unresolved-type warning. |
| `checker` | `boolean` | `true` | `--no-checker` | Ask the built-in TypeScript checker for prop types (`extract`, `check`, `inspect`); `false` runs the structural resolver alone. |

`loadDependencies` (and `--load-dependencies`/`--no-load-dependencies`) was removed: the built-in checker reads the types props take from packages. A config, flag or option that still sets it is refused with an error saying so; delete it.

### How `htmlAttributes` and `collapseInheritedProps` work together

`htmlAttributes: 'full'` (the default) makes every attribute `@types/react` declares known so props your component reads or call sites pass resolve with real types. `collapseInheritedProps: 'dependencies'` (the default) keeps the output focused by listing own props, API props, and used inherited props as typed rows while collapsing unused DOM attributes and large style systems into `inheritance` layers. Pass `--collapse-inherited-props none` when you want flat `react-docgen-typescript`-style expansion of all 250+ HTML attributes.

## Exit codes

| Exit code | Meaning | Commands |
| --- | --- | --- |
| `0` | Clean run, info-only diagnostics, or warnings without `--strict`. | All commands |
| `1` | One or more `warning` diagnostics present under `--strict`. | `check --strict` |
| `2` | One or more `error` diagnostics (for example syntax errors, unreadable files, or missing `--src` directory). | `extract` (including `--json`), `check`, `inspect`, `watch` |

## Diagnostic codes and fixes

Extraction never aborts on a bad file or complex type; it records a structured diagnostic and continues.

| Code | Severity | Meaning | Fix |
| --- | --- | --- | --- |
| `UNRESOLVABLE_IMPORT` | Warning | A type named in a component's props could not be resolved from source files or installed packages. | Install the package, check `tsconfigPath` for path aliases, or run with the checker (drop `--no-checker`), which reads package types. |
| `SEMANTIC_BACKEND` | Info / Warning | The built-in TypeScript checker timed out, hit a guard, or fell back to structural resolution for a component or run. | Read the message; raise `extract --semantic-timeout-ms` for large programs (`check` and `inspect` use the default 10,000 ms timeout), or pass `--no-checker` to run structural-only. |
| `OPAQUE_TYPE` | Info / Warning | A type could not be statically evaluated (such as a conditional or mapped type under `--no-checker`, or an unsupported alias/expression). | Keep the built-in checker enabled (the default), or alias the prop to a concrete type. |
| `MISSING_TYPE_LIBRARY` | Info / Warning | `@types/react` (`Info`) or TypeScript `lib.*.d.ts` (`Warning`) files were not found in `node_modules`. | Install `@types/react` and `typescript` in the project, or pass `--html-attributes none` if unneeded. |
| `SKIPPED_CANDIDATE` | Info | A recognized component or utility shape was malformed or unsupported and could not be extracted. | Export a typed function or `forwardRef` component, or give the wrapper call an explicit props type argument. |
| `PARSE_ERROR` | Error | OXC reported a TypeScript/TSX syntax error in a source file. | Fix the syntax error at the reported file and line. |
| `IO_ERROR` | Error / Warning | A source file could not be read, an exclude glob was invalid, or a symlinked directory was skipped. | Fix permissions or glob syntax; for a symlinked directory, add its target directory to `srcDirs`. |
| `COMPONENT_KEY_COLLISION` | Warning | Multiple component declarations produced the same output key (for example 3+ identically named declarations in one file). | Give each component declaration a distinct name. |
| `JS_DOC_DEFAULT_MISMATCH` | Info | A JSDoc `@default` tag disagrees with the destructured code default (the code default wins). | Update the `@default` tag to match the code initializer. |

## Common issues

- **Why are inherited HTML attributes not all listed as individual props?** Default `collapseInheritedProps: 'dependencies'` collapses unused DOM attributes and style systems into inheritance layers while keeping own props, API props, and body/call-site-used props as typed rows. Pass `--collapse-inherited-props none` for full flat expansion.
- **`docgen.config.ts` fails to load with `tsx` errors.** Evaluating `docgen.config.ts` requires `node` on `PATH` and `tsx` resolvable from the config file's directory (install `tsx` as a devDependency or pass flags on the CLI instead).
- **Extraction is slower than expected in CI.** Persist `node_modules/.cache/caliper-docgen` across CI runs so warm checker answers and the parse cache are reused, or pass `--no-checker` when structural-only extraction is sufficient.
- **Components in a symlinked folder are missing.** File discovery does not follow symlinked directories and emits an `IO_ERROR` warning naming each skipped symlink; add the target directory directly to `srcDirs`.
