# Migrating from react-docgen-typescript

`caliper-docgen` targets output-shape compatibility with `react-docgen-typescript` (RDT) via the CLI's `--format rdt` flag. The NAPI binding and Vite plugin's virtual module expose Caliper's canonical format (`kind`-tagged `PropType`). For RDT's shape in Node or Vite, a NAPI session returns each component's `__docgenInfo` (`sessionDocgenInfo` / `sessionComponentAnswers`), and the Vite plugin's `injectDocgenInfo` option assigns it automatically.

## Exact RDT-parity command

```bash
caliper-docgen extract --src src --format rdt --collapse-inherited-props none
```

By default, Caliper uses `collapseInheritedProps: 'dependencies'`, which keeps own props, non-ambient API props, and inherited props your component body reads or call sites pass, while collapsing unused inherited DOM attributes and large style systems into named layers. Passing `--collapse-inherited-props none` expands every inherited HTML attribute and dependency source flat to match RDT's output.

## Option mapping: RDT to Caliper

| `react-docgen-typescript` option | Caliper equivalent | Notes |
| --- | --- | --- |
| `withCustomConfig('./tsconfig.json', ...)` | `tsconfigPath: './tsconfig.json'` (`docgen.config.ts`, NAPI, Storybook) | Without it, Caliper finds the nearest `tsconfig.json` above each file automatically. |
| `propFilter` (hide `node_modules` props) | `collapseInheritedProps: 'dependencies'` (default) | Keeps own, API, and used props as typed rows and collapses unused DOM/style-system bulk into layers; set `'none'` for full flat expansion, or `htmlAttributes: 'curated' \| 'none'` to limit HTML attributes. |
| `shouldExtractLiteralValuesFromEnum: true` | Always on in `--format rdt` | Literal unions emit `{ name: "enum", raw, value: [...] }` so Storybook renders `<select>` controls. |
| `shouldExtractValuesFromUnion: true` | Always on in `--format rdt` | String and number literal unions expand into enum options automatically. |
| `shouldRemoveUndefinedFromOptional: true` | Always on | Optional props drop `undefined` from their union type. |
| `skipChildrenPropWithoutDoc: true` | Default in `--format rdt` | Undocumented `children` is omitted in `--format rdt`; `--format canonical` and Storybook `__docgenInfo` keep it. |
| `savePropValueAsString: true` | Always on | Default values are emitted as `{ value: string, computed: boolean }`. |
| `componentNameResolver` | Not configurable | Exported names (`export { _Card as Card }`) and `.displayName` assignments are resolved automatically; `--include-unexported` includes file-local helpers in `--format rdt`. |

## Should you switch today?

Output matches closely when your components use:

- Plain interfaces or type aliases
- `forwardRef` (including wrapped in an `as` cast), `FC`, or HOC wrapping
- `Omit` / `Pick`, intersections, and conditional or mapped types (resolved by the built-in TypeScript checker, on by default)
- `VariantProps` (CVA / TV / PandaCSS)
- Discriminated unions (including ones wrapped in an intersection)

## Field-by-field comparison

### Component level (`ComponentDoc`)

| RDT field     | `--format rdt`    | Notes                                                                            |
| ------------- | ----------------- | -------------------------------------------------------------------------------- |
| `displayName` | Yes               |                                                                                  |
| `description` | Yes               | From the component's own leading JSDoc, if any.                                  |
| `props`       | Yes               | See prop-level table below.                                                      |
| `methods`     | Yes (always `[]`) | RDT only populates this for class components; present for shape compatibility.   |
| `tags`        | Yes               | JSDoc `@tag` values on the component declaration (e.g. `@deprecated`, `@since`). |
| `composes`    | Yes               | React base types and any unresolvable base types that could not be flattened.    |

### Prop level (`PropItem`)

| RDT field | `--format rdt` | Notes |
| --- | --- | --- |
| `name` | Yes |  |
| `required` | Yes |  |
| `type.name` | Yes | Literal unions emit `{ name: "enum", raw, value: [...] }` matching RDT's convention so Storybook `<select>` controls activate. |
| `description` | Yes |  |
| `defaultValue` | Yes | `{ value, computed }` from destructured parameter defaults (`{ variant = 'primary' }`) or JSDoc `@default`; code value wins on conflict. |
| `parent.name` / `parent.fileName` | Yes | `fileName` is canonicalized to an absolute path regardless of how `--src` was invoked. |
| `props.children` | Yes | Omitted when it has no description, matching RDT's default `skipChildrenPropWithoutDoc`; `--format canonical` keeps it. |
| `declarations` | No (`--format canonical` only) | Present in `--format canonical`; omitted from `--format rdt` to match RDT's single-parent shape. |

### Intentionally omitted

| Prop  | Why                                                               |
| ----- | ----------------------------------------------------------------- |
| `key` | A React reconciliation internal, not a prop a component receives. |

## HTML attribute inheritance

`htmlAttributes` controls which inherited `@types/react` HTML attributes are known to resolution, while `collapseInheritedProps` controls whether unused inherited bulk is listed flat or collapsed into named layers:

| `htmlAttributes` | Behavior |
| --- | --- |
| `full` (default) | Resolves `@types/react`'s full `HTMLAttributes` / `AriaAttributes` / `DOMAttributes` / `<Element>HTMLAttributes` chain. With default `collapseInheritedProps: 'dependencies'`, only attributes your component body reads or call sites pass appear as typed rows and the rest sit in an inheritance layer; add `--collapse-inherited-props none` to expand all ~250–300 attributes flat like RDT. |
| `curated` | Keeps a compact subset per element (handlers, `aria-*`, `ref`, common attributes) in `notableInherited` (canonical format; not flattened into `--format rdt`). |
| `none` | Own-declared props only; no inherited HTML attributes. |

Flag by layer: `--html-attributes` / `--collapse-inherited-props` (CLI), `htmlAttributes` / `collapseInheritedProps` (`docgen.config.ts`, NAPI, Vite plugin, Storybook addon).

## Storybook 10 vs Storybook 11

Choose the integration that matches your Storybook major version:

- **Storybook 11+ (recommended):** Install `caliper-docgen-storybook`. It plugs into Storybook 11's docgen server (`features.docgenServer`), resolves components lazily on demand with the built-in TypeScript checker, and falls back to React's docgen for any degraded component.

```ts
// .storybook/main.ts (Storybook 11+)
export default {
  framework: '@storybook/react-vite',
  addons: [{ name: 'caliper-docgen-storybook', options: { srcDirs: ['src'] } }],
}
```

- **Storybook 10 (or Storybook 11 with `features.docgenServer: false`):** Install `caliper-docgen-vite-plugin` with `injectDocgenInfo: true` and disable Storybook's built-in `reactDocgen` transform so it does not overwrite `__docgenInfo`.

```ts
// .storybook/main.ts (Storybook 10)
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

### Expanding every inherited prop in Storybook

Both integrations default to `collapseInheritedProps: 'dependencies'`, which keeps Controls focused on own props, API props, and inherited attributes the component uses. To list every inherited prop as a Controls row, pass `collapseInheritedProps: 'none'`:

```ts
addons: [{ name: 'caliper-docgen-storybook', options: { collapseInheritedProps: 'none' } }]
```

## Getting the exact diff for your codebase

Run `caliper-docgen extract --src <dir> --format rdt --collapse-inherited-props none` and compare its props with your current RDT output. For systematic corpus comparisons against RDT and the TypeScript checker, see [`docs/rdt-differences.md`](docs/rdt-differences.md) and [`docs/measurement.md`](docs/measurement.md).
