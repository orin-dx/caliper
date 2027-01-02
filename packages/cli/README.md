# caliper-docgen

Extract React component props from the command line. A built-in TypeScript 7.1 checker decides each prop's type by default and [OXC](https://oxc.rs) reads syntax (defaults, JSDoc, and union member order); `--no-checker` runs the faster structural resolver alone.

```bash
npm install --save-dev caliper-docgen
npx caliper-docgen extract --src src --format rdt
```

## Commands

| Command               | Does                                                             |
| --------------------- | ---------------------------------------------------------------- |
| `extract`             | Writes every component's props to stdout or `--out`              |
| `watch`               | Re-extracts on change, structural only (no checker)              |
| `inspect <Component>` | Shows one component's props as a table                           |
| `check`               | Exits `2` on errors, or `1` with `--strict` on warnings (for CI) |
| `schema`              | Prints the JSON Schema of the canonical output                   |
| `completions <shell>` | Generates shell completions                                      |

## Common flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--src <dirs>` | `./src` | Comma-separated or repeated source directories to scan |
| `--out <file>` | stdout | Output file path (`extract`, `watch`) |
| `--format <fmt>` | `canonical` | `canonical` (schema v8), `rdt` (`react-docgen-typescript` shape), or `toon` (compact, for LLM agents) |
| `--json` | off | Compact canonical JSON to stdout (`extract`) or JSON diagnostics array (`check`) |
| `--no-checker` | off | Skip the built-in TypeScript checker and use the structural resolver alone |
| `--collapse-inherited-props <mode>` | `dependencies` | `dependencies` collapses unused DOM/style-system bulk into named layers; `all` also collapses project sources >30 props; `none` expands all inherited props flat (matches RDT) |
| `--html-attributes <mode>` | `full` | `full`, `curated`, or `none` for inherited HTML attributes |
| `--no-cache` | off | Skip reading and writing `node_modules/.cache/caliper-docgen` |
| `--config <path>` | auto-discovered `docgen.config.ts` | Explicit path to a config file |
| `--strict` | off | Fail `check` with exit code `1` on warnings |

`--load-dependencies` and `--no-load-dependencies` were removed (the checker reads the types props take from packages) and exit with an error.

`extract`, `check`, and `inspect` ask the built-in checker by default: 0.6 to 2.9 s cold (2–9× faster than `react-docgen-typescript`) and 0.1 to 0.9 s warm (6–30× faster) across five real-world libraries, or ~1.4 s cold / 0.25 s warm on a 938-component Chakra UI and MUI wrapper app (~0.1 s with `--no-checker`). Settings can also live in `docgen.config.ts` — see [Configuration and troubleshooting](https://github.com/orin-dx/caliper/blob/main/docs/configuration-and-troubleshooting.md).

This package is a thin wrapper around the prebuilt platform binary installed as an optional dependency (`caliper-docgen-darwin-arm64`, `caliper-docgen-linux-x64-gnu`, and so on). All behavior lives in the Rust CLI.

Docs, benchmarks, and migration notes: [orin-dx.com/tools/caliper](https://orin-dx.com/tools/caliper/). Source: [github.com/orin-dx/caliper](https://github.com/orin-dx/caliper).

## License

FSL-1.1-MIT. Each version becomes MIT two years after its release.
