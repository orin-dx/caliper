<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/hero-dark.png">
    <img src="assets/brand/hero-light.png" alt="caliper, an Orin DX tool" width="360">
  </picture>
</p>

<p align="center">
  <b>React component prop extraction. TypeScript's checker decides the types, OXC reads the syntax.</b>
</p>

<p align="center">
  <a href="https://github.com/orin-dx/caliper/actions/workflows/ci.yml"><img src="https://github.com/orin-dx/caliper/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-FSL--1.1--MIT-blue.svg" alt="License" /></a>
</p>

---

`caliper-docgen` extracts React component props (type, requiredness, default value, and JSDoc) as an alternative to `react-docgen-typescript` for Storybook, docs sites, and LLM tooling. By default, a built-in TypeScript 7.1 checker decides each prop's type and [OXC](https://oxc.rs) reads syntax (component declarations, code defaults, JSDoc, and union member order), with nothing extra to install; `--no-checker` (`checker: false`) runs the structural resolver alone. On five real-world component libraries, the default CLI runs 2–9× faster than `react-docgen-typescript` cold (6–30× on warm reruns), while `--no-checker` finishes in tens of milliseconds ([benchmarks](docs/performance.md), [where Caliper differs from RDT and the checker](docs/rdt-differences.md)).

| Mode | Type engine | Best for |
| --- | --- | --- |
| CLI (`extract`, `check`, `inspect`) | Built-in TypeScript checker by default (`--no-checker` for structural-only) | CI validation, docs generation, RDT/canonical/TOON export |
| Storybook 11 addon (`caliper-docgen-storybook`) | Built-in TypeScript checker on demand with instant structural fallback (`checker: false` turns it off) | Live Controls and argTypes in Storybook 11+ |
| Vite plugin (`caliper-docgen-vite-plugin`) & CLI `watch` | Structural first (OXC, ~2 ms HMR), the checker's props follow; `checker: false` / `--no-checker` for structural only | HMR virtual module; Storybook 10 via `injectDocgenInfo: true` |

## A component through Caliper

```tsx
interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  /** Visual style. */
  variant?: 'default' | 'destructive' | 'outline'
  loading?: boolean
}

export function Button({ variant = 'default', loading, ...rest }: ButtonProps) {
  return <button data-variant={variant} aria-busy={loading} {...rest} />
}
```

```bash
caliper-docgen extract --src src --format rdt
```

| Prop      | Type                                      | Required | Default     | Description   |
| --------- | ----------------------------------------- | -------- | ----------- | ------------- |
| `variant` | `"default" \| "destructive" \| "outline"` | no       | `"default"` | Visual style. |
| `loading` | `boolean`                                 | no       |             |               |

By default, Caliper lists a component's own props, non-ambient API props, and any inherited DOM or style-system prop the component body reads or call sites pass; unused inherited DOM attributes and large style systems collapse into named inheritance layers (`collapseInheritedProps: 'dependencies'`). Pass `--collapse-inherited-props none` to expand every inherited HTML attribute and dependency source flat like `react-docgen-typescript`, or `--html-attributes curated` / `none` to narrow or omit HTML attributes. `--format canonical` is Caliper's own schema, `rdt` matches `react-docgen-typescript`, and `toon` is a compact format for LLM agents.

```mermaid
%%{init: {'theme': 'base', 'flowchart': {'curve': 'basis', 'nodeSpacing': 40, 'rankSpacing': 56}, 'themeVariables': {'fontFamily': 'Inter, ui-sans-serif, system-ui, sans-serif', 'fontSize': '14px', 'lineColor': '#94a3b8', 'edgeLabelBackground': '#ffffff'}}}%%
flowchart LR
    classDef source fill:#eef2ff,stroke:#6366f1,stroke-width:1.5px,color:#1e1b4b,rx:10px,ry:10px,font-weight:600;
    classDef engine fill:#f5f3ff,stroke:#8b5cf6,stroke-width:1.5px,color:#4c1d95,rx:10px,ry:10px;
    classDef output fill:#ecfdf5,stroke:#10b981,stroke-width:1.5px,color:#064e3b,rx:10px,ry:10px,font-weight:600;

    files["<b>.tsx / .d.ts</b><br/>your source"] --> parse["<b>Parse</b><br/>OXC, in parallel"]
    parse --> merge["<b>Merge</b><br/>symbols across files"]
    merge --> resolve["<b>Resolve</b><br/>TypeScript checker, structural fallback"]
    resolve --> out["<b>Output</b><br/>canonical · rdt · toon"]

    class files source
    class parse,merge,resolve engine
    class out output
```

Caliper is pre-v1. [`docs/STATUS.md`](docs/STATUS.md) lists what works, and [`docs/edge-cases.md`](docs/edge-cases.md) the known gaps. Conditional types and mapped types over an unbound generic need a type checker: the default asks one, and with `--no-checker` they are among those gaps.

## Install

```bash
npm install --save-dev caliper-docgen                # CLI, with the prebuilt binary for your platform
npm install --save-dev caliper-docgen-vite-plugin    # Vite plugin (also Storybook 10 via injectDocgenInfo)
npm install --save-dev caliper-docgen-storybook      # Storybook 11+ addon
cargo install caliper-docgen                         # CLI from crates.io
```

Supported platforms: macOS (arm64, x64) and Linux glibc (arm64, x64). Windows is not supported; use WSL.

Coming from `react-docgen-typescript`? [`MIGRATING.md`](MIGRATING.md) covers option mapping, RDT-parity commands, and Storybook 10/11 setup.

## Quick start

```bash
# Extract every component under src/ to a file
caliper-docgen extract --src src --out docgen.json

# Props of one component, as a table
caliper-docgen inspect Button --src src

# Re-extract on every change (structural first, then the checker's props; --no-checker skips them)
caliper-docgen watch --src src

# Fail CI on extraction errors (--strict also fails on warnings)
caliper-docgen check --src src
```

`extract`, `check`, and `inspect` ask the built-in checker; `--no-checker` (config `checker: false`) skips it. Settings can live in `docgen.config.ts` (`srcDirs`, `htmlAttributes`, `collapseInheritedProps`, `cacheDir`, `checker`, and more) — see [Configuration and troubleshooting](docs/configuration-and-troubleshooting.md) for every config key, exit code, and diagnostic fix, or run `caliper-docgen --help`.

Parsed declarations, the dependency export index, and the checker's kept answer are cached under `node_modules/.cache/caliper-docgen`. `--no-cache` (config, NAPI, Vite, and Storybook option `cache: false`) reads and writes nothing there; the output is the same.

Types your props import from installed packages come from the built-in checker. Without it (`--no-checker`, `checker: false`) they stay named references with an `UNRESOLVABLE_IMPORT` warning. `loadDependencies` and `--load-dependencies` were removed and are refused with an error.

## Vite plugin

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
const buttonProps = Object.fromEntries(
  docgen.components['Button'].props.flatMap((setId) =>
    Object.entries(docgen.propSets[setId]).map(([name, propId]) => [name, docgen.props[propId]]),
  ),
)
```

The module updates through HMR as components change. The plugin publishes each change structurally, then sends the checker's props as a second update (`checker: false` keeps the structural resolver alone). The virtual module uses the canonical format; set `injectDocgenInfo: true` to assign `__docgenInfo` in the `react-docgen-typescript` shape (for Storybook 10 or Storybook 11 without the docgen server — see the [plugin README](packages/vite-plugin/README.md)).

## Storybook

```ts
// .storybook/main.ts
export default {
  framework: '@storybook/react-vite',
  addons: [{ name: 'caliper-docgen-storybook', options: { srcDirs: ['src'] } }],
}
```

Storybook 11's docgen server takes each component's argTypes from `caliper-docgen-storybook`, which asks its built-in TypeScript checker on demand with immediate structural fallback (`checker: false` turns the checker off) and delegates degraded components to React's docgen. See [`packages/storybook`](packages/storybook/README.md). On Storybook 10, use `caliper-docgen-vite-plugin` with `injectDocgenInfo: true`.

## Supported patterns

| Pattern                       | Example                                                           |
| ----------------------------- | ----------------------------------------------------------------- |
| Function and arrow components | `function Button(props: ButtonProps)`                             |
| `React.forwardRef`            | `forwardRef<HTMLButtonElement, ButtonProps>(...)`                 |
| Wrapped components            | `styled(Base)<ButtonProps>`                                       |
| Interface inheritance         | `interface ButtonProps extends HTMLAttributes<HTMLButtonElement>` |
| Intersections, `Omit`, `Pick` | `type ButtonProps = Omit<InputProps, 'value'>`                    |
| `ComponentPropsWithoutRef`    | `ComponentPropsWithoutRef<'button'>`                              |
| `VariantProps`                | `VariantProps<typeof buttonVariants>` (CVA, TV, PandaCSS)         |
| Discriminated unions          | `variant: 'filled' \| 'outlined' \| 'standard'`                   |
| JSDoc tags                    | `@description`, `@default`, `@deprecated`, `@internal`            |

Components declared through a generic wrapper call, such as Mantine's `factory<ButtonFactory>()`, are recognized from their type arguments. Not recognized yet: wrapper calls with no type argument, such as `lazy()`. Props that come from packages that aren't installed stay unresolved and are reported as warnings. [`docs/edge-cases.md`](docs/edge-cases.md) has the measured gaps.

## Documentation

- [Project page](https://orin-dx.com/tools/caliper/) on orin-dx.com.
- [Configuration and troubleshooting](docs/configuration-and-troubleshooting.md): `docgen.config.ts` keys, exit codes, and diagnostic codes with fixes.
- [Migrating](MIGRATING.md) from `react-docgen-typescript` (option mapping, RDT-parity command, Storybook 10 vs 11).
- [Status](docs/STATUS.md), [edge cases](docs/edge-cases.md), [performance](docs/performance.md), and [where Caliper's types differ from RDT and the checker](docs/rdt-differences.md).
- [Architecture](ARCHITECTURE.md): pipeline, crate map, invariants.
- [Decisions](docs/adr/README.md): why OXC, the cache format, panic containment, and the built-in TypeScript 7 checker backend.
- [Contributing](CONTRIBUTING.md) and [security](SECURITY.md).

## License

[FSL-1.1-MIT](LICENSE): free for any non-competing use, and each version becomes MIT two years after its release.
