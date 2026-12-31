# Architecture

This is the entry point: the pipeline shape, the crate graph, the key types, and why the big calls were made. For subsystem-level detail — invariants, locked design decisions, known gaps, each checked against the real source — see `docs/architecture/`, starting at `docs/architecture/README.md`'s task-to-file routing table.

## Pipeline

Every extraction — cold or incremental — flows through four phases:

```mermaid
flowchart LR
    src["Source files\n.ts / .tsx / .d.ts"]
    oxc["OXC parser\none allocator per file"]
    sd["SourceData\ninterfaces, type aliases,\nimport bindings, defaults"]
    gsd["GlobalSourceData\nmerged across all files\nArc&lt;ArcSwap&lt;…&gt;&gt;"]
    ce["ComponentEntry\nresolved props,\ninheritance chain"]
    out["ExtractionOutput\nJSON-serializable"]

    src -->|"discover_files()\nignore crate"| oxc
    oxc -->|"parse_file()\nper-file parallel"| sd
    sd -->|"rayon par_iter\nmerge()"| gsd
    gsd -->|"resolve_component()\nper-component parallel"| ce
    ce -->|"pipeline::extract()"| out
```

Each `parse_file()` call gets its own OXC allocator. No AST node escapes the function — all extracted data is owned, heap-allocated types. This is what makes the rayon parallelism safe.

The watch path reuses analysis across file changes. A single-file update calls `parse_file()` on the changed file and re-resolves only the affected components.

`WatchSession` publishes one immutable `Revision` at a time: global source data, the named-type index, resolved components with their recorded dependencies, diagnostics and the assembled output. An update builds the next revision off to the side and publishes it with one atomic store, so a reader sees one complete revision. Cold extraction and watch revisions share `Revision::assemble()`, and a watch snapshot equals a cold extract of the same files (see `docs/architecture/pipeline-orchestration.md`).

Between parse and resolve, the declarations of installed packages that project types name are loaded by name into a shared `DependencyLayer` (`dependency_types.rs`, on by default; ADR 0010). A lazy session (`WatchSession::lazy`, ADR 0016) parses and indexes every file but resolves a component only when a request names it, which is how the Storybook addon runs; every answer equals the batch extraction's for the same key. A session asks a warm TypeScript checker (the built-in `tsrs`) for the requested component (ADR 0022) unless `checker: false`, and the CLI's `extract`, `check` and `inspect` merge the checker's whole-project answer over the structural one unless `--no-checker` (ADR 0026). `watch` and the Vite plugin publish the structural output first and the checker's answers over it once it has answered (`CheckerAnswers`), unless `--no-checker` or `checker: false`. The napi `extractAll` is structural only.

## Crate and package graph

```mermaid
graph TD
    core["crates/core\ncaliper-docgen-core\nExtraction and resolution — file I/O, no async"]
    binding["crates/binding\ncaliper-docgen-napi\nNAPI + tokio runtime"]
    cli["crates/cli\ncaliper-docgen\nCLI binary"]
    semantic["crates/semantic\ncaliper-docgen-semantic\nTS 7.1 checker backend (default)"]
    napi["packages/napi\ncaliper-docgen-napi\nTS types + dev binary loader"]
    vite["packages/vite-plugin\ncaliper-docgen-vite-plugin\nVite HMR plugin"]
    storybook["packages/storybook\ncaliper-docgen-storybook\nStorybook 11 docgen provider"]
    oracle["apps/oracle\nTS 7.1 oracle, RDT and react-docgen runners"]

    core --> binding
    core --> cli
    core --> semantic
    semantic --> cli
    semantic --> binding
    binding --> napi
    napi --> vite
    napi --> storybook
    cli -.->|"runtime dep"| oracle
    napi -.->|"runtime dep"| oracle
```

`crates/core` has no dependency on async runtimes, NAPI, or terminal libraries. It can be linked from any host. It does read and write files itself: source discovery, module resolution, the parse and dependency caches (`cache.rs`, `dependency_types.rs`) and tsconfig lookups. It never runs the TypeScript checker; `crates/semantic`, which links it (the `tsrs` crates), does. `crates/semantic` is a published crate, always compiled into the CLI and the binding and enabled at run time (ADR 0007); Callisto publishes it before the CLI.

## Module layout

### `crates/core/src/`

```
types/
  collected.rs    — CollectedType, SourceData, RawProp, ImportBinding, LexedExport
  options.rs      — PipelineOptions, HtmlAttributeMode, CollapseInheritedProps (re-exported by pipeline, so the resolver reads them without importing it)
  output.rs       — PropType, ComponentEntry, ExtractionOutput, InheritedLayer, ParsedProp, SCHEMA_VERSION
  output/interned.rs — the canonical JSON: props, prop sets and name lists written once (ADR 0009, 0018)
  diagnostic.rs   — Diagnostic, DiagnosticSeverity, DiagnosticCode
  global.rs       — GlobalSourceData, and the crate-private ResolveState, StateReads and ResolvedDiagnostics a resolution threads through
  semantic.rs     — what the TS checker backend hands back, and how it merges over the structural result

extractor/
  mod.rs          — parse_file() entry point; SourceDataCollector struct
  visit.rs        — impl Visit for SourceDataCollector (AST walker)
  component.rs    — component pattern detection (FC, forwardRef, HOC, exotic, wrapper calls)
  wrapper.rs      — components declared through a wrapper call whose props travel as a type argument
  evidence.rs     — evidence that a function renders, so a typed PascalCase function is a component
  uses.rs         — how each name is used and exported in its file
  interface.rs    — collect_interface, collect_raw_props, collect_object_fields
  alias.rs        — classify_type_alias (Omit/Pick/Passthrough/Union/Intersection)
  jsdoc.rs        — find_jsdoc, extract_jsdoc_tags, parse_jsdoc_text
  defaults.rs     — extract_param_defaults from destructured function parameters
  js_text.rs      — Rust text for JavaScript strings that may hold a lone surrogate

resolver/
  mod.rs          — resolve_component(); ResolutionContext; ResolveState (per-call)
  chain.rs        — resolve_props_chain, resolve_interface_chain
  extends.rs      — resolve_extends_ref
  alias.rs        — resolve_type_alias_chain, resolve_base_as_chain
  primitives.rs   — resolve_union, resolve_intersection, resolve_indexed_access
  evaluate.rs     — type-level evaluation of a props base whose operands are known (conditionals, mapped types)
  callee.rs       — the props of a component a generic call builds, from what the callee returns
  collected.rs    — CollectedType → PropType dispatch
  named.rs        — resolve_named (main named-type lookup and import following)
  precedence.rs   — try the project's own source before falling back to a known shortcut
  memo.rs         — interface chains and named types resolved once per run and shared
  deps.rs         — what a component's resolution depended on, for watch-mode re-resolution
  substitute.rs   — structural substitution for generic type aliases
  template.rs     — resolve_template_literal
  func.rs         — resolve_function_type, resolve_typeof
  import.rs       — resolve_to_canonical, resolve_import_specifier
  html.rs         — infer_html_attr_prop_type
  react.rs        — react_type_to_prop_type

pipeline/
  mod.rs          — extract(); PipelineOptions; resolution orchestration
  discover.rs     — discover_files (directory walk + gitignore via ignore crate)
  revision.rs     — Revision: cold build, incremental next(), assemble() shared by both
  revision/lazy.rs — demand-driven revisions (ADR 0016)
  watch.rs        — WatchSession: publishes one Revision at a time; the lazy session
  semantic_hook.rs — asking a warm checker for the component a session was just asked about (ADR 0022)
  rdt.rs          — react-docgen-typescript's ComponentDoc shape (--format rdt, __docgenInfo)

dependency_types.rs — dependency declarations loaded by name before resolution into a shared layer (ADR 0010)
named_type_index.rs — interfaces, type aliases and their declared members, by name
known.rs          — library shortcuts: VariantProps, sx, css, cva, tv, defineRecipe…
react_types.rs    — React builtin recognition + notable HTML attribute table
import_map.rs     — import binding resolution
cache.rs          — DTS parse cache (content-hash keys, msgpack, atomic write, discarded when the build changes)
toon.rs           — TOON token-optimized output
panic_guard.rs    — contain_panic, the one panic-containment boundary (ADR 0005)
```

### `crates/cli/src/`

```
main.rs           — Cli struct, Command enum, main(), init_tracing()
config.rs         — docgen.config.ts loading via node+tsx, mapped to PipelineOptions
output.rs         — print_summary, print_diagnostics, comfy-table helpers
commands/
  extract.rs      — cmd_extract (RDT / canonical / TOON output)
  watch.rs        — cmd_watch (watchexec integration)
  inspect.rs      — cmd_inspect (single-file table view)
  check.rs        — cmd_check
  schema.rs       — the canonical JSON Schema
  completions.rs  — shell completion generation
```

### `crates/semantic/src/`

`semantic` is the TypeScript 7.1 checker backend, on by default: `lib.rs` (the whole-project run), `on_demand.rs` (a warm checker that answers one component at a time), `checker.rs` (the built-in `tsrs` checker, on threads of its own), `component.rs`, `convert.rs` and `rpc.rs` (typed calls over one checker session).

## Key types

### `CollectedType` — raw structural type from the extractor

The AST visitor produces `CollectedType` without doing any semantic resolution. It describes the structure of a TypeScript type as written, not what it means.

```
Named { name: "ButtonVariants", args: [] }
Union([Named { name: "string" }, Named { name: "undefined" }])
Intersection([Named { name: "ButtonHTMLAttributes", args: ["button"] }, Object([…])])
Omit { base: Named { name: "InputProps" }, keys: ["value"] }
```

### `PropType` — resolved semantic type for consumers

The resolver transforms `CollectedType` into `PropType`. This is the discriminated union that appears in `ExtractionOutput` and the TypeScript types package.

```
{ kind: "literalUnion", members: ["default", "destructive", "outline"], hasDefault: true }
{ kind: "eventHandler", eventType: "MouseEvent<HTMLButtonElement>" }
{ kind: "htmlAttributes", element: "button", omitted: [] }
{ kind: "opaque", raw: "ConditionalType<…>", reason: { type: "conditionalType" } }
```

### `ResolveState`

Created fresh for each `resolve_component()` call. Holds:

- Visited-type set for cycle detection (`FxHashSet<CompactString>`)
- Current recursion depth
- Accumulated diagnostics

Not shared between threads — rayon creates one per component.

### `GlobalSourceData`

The merged view across all parsed files: component declarations, type aliases, interface definitions, import bindings. `WatchSession` publishes it as one member of the immutable `Revision` (see above) with a single `ArcSwap` store, so readers load one coherent published revision.

## Design decisions

### OXC instead of the TypeScript compiler

`react-docgen-typescript` creates a TypeScript `Program` — this loads all imported types transitively, runs type inference, and is single-threaded. `caliper-docgen` parses each file independently in parallel, and its structural resolver reads types from the syntax with no type-checking pass. Since ADR 0026 the checker decides types by default and the structural resolver is the fallback and `--no-checker`'s answer. Its trade-off: TypeScript-only semantics (conditional types, `infer`, deep utility type evaluation) fall through to `{ kind: "opaque" }`. Everything structurally expressible — interfaces, intersections, unions, `Omit`, `Pick`, `VariantProps` — resolves correctly.

### `FxHashMap` over `HashMap`

OXC uses `FxHashMap` throughout. For short keys (type names, file paths) the FNV-derived hash in `rustc-hash` is faster than SipHash with no DoS-relevant surface for this use case.

### `CompactString` for type and prop names

Most names in the hot path (`string`, `boolean`, `ReactNode`, `MouseEvent`, `className`) are ≤24 bytes. `CompactString` stores them inline without heap allocation. Extraction visits thousands of names per file; this adds up.

### Manual `Serialize`/`Deserialize` for `CollectedType` and `PropType`

Both are deeply recursive enums. `#[derive(Serialize, Deserialize)]` hit Rust's monomorphization recursion limit during macro expansion, producing 19-minute compile times. Both implement the traits by hand. `CollectedType` goes through `serde_json::Value` as an intermediate in both directions, which breaks the recursion chain at the cost of one heap allocation per value. `PropType` streams each variant as a map when serializing (building a `Value` per node made serialization the largest cost of a run at scale) and reads through a `Value` only when deserializing. `crates/core` sets no `recursion_limit`; the CLI crate sets 256.

### DTS cache location: `node_modules/.cache/`

`.d.ts` files from `node_modules` rarely change within a project session. The cache stores parsed `SourceData` keyed by file path and content hash, serialized with msgpack and written atomically, and is discarded whenever the build that wrote it differs (the payload's header carries the schema version, the crate version and a source fingerprint). `node_modules/.cache/` is the correct location: it is cleaned with `node_modules`, excluded from version control, and preserved across CI runs when `node_modules` is cached by layer.

### `hotUpdate` returns `undefined`, not `[]`

Vite's `hotUpdate` hook suppresses React Fast Refresh for a changed file if any plugin returns `[]` (empty module list). The plugin returns `undefined` to let both paths run: our metadata update fires, and React's HMR still re-renders the component. Returning `[]` is the more common pattern and the wrong one here.

### `BTreeMap` for JSON output maps

Component props and enums are serialized as `BTreeMap<String, …>` rather than `FxHashMap`. This gives stable key ordering across runs — important for snapshot tests, diffs, and downstream tools that consume the JSON.

## What is not yet implemented

| Feature | Status |
| --- | --- |
| Preset system (`caliper-docgen-presets`) | Designed; no Rust changes needed — config-side only. |
| Conditional types (`T extends U ? X : Y`) over unbound generics (`--no-checker`) | Resolved by the default built-in TypeScript checker; emitted as `opaque` in structural-only (`--no-checker`) mode (see `docs/type-checker-integration.md`). |
| Mapped types with computed keys (`--no-checker`) | Resolved by the default built-in TypeScript checker; emitted as `opaque` in structural-only (`--no-checker`) mode. |

Config file loading is fully implemented. Imports resolve across packages when the imported file is under a source directory, and the declarations of installed packages that project types name are loaded by default (`--no-load-dependencies` turns that off). See `docs/STATUS.md` if you're checking whether an older doc's claim about either is still true.
