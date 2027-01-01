# Architecture Decision Records

Short, dated records of _architectural_ decisions — ones that shape system structure, boundaries, or contracts other code depends on. Not a changelog, not a design doc, not a place to explain what the code does — comments and `ARCHITECTURE.md` already do that.

## Index

One line per ADR, with what it guards. Add a line when you add an ADR.

- [1. Parse with OXC instead of the TypeScript compiler](0001-oxc-over-typescript-compiler.md) — OXC parses; since 0026 the checker, not a structural pass, decides types on the default path. The first backend is 0006.
- [2. Hand-write Serialize/Deserialize for PropType instead of deriving it](0002-manual-serialize-for-prop-type.md) — do not derive them on `PropType` or `CollectedType`.
- [3. Cache the DTS parse cache with positional (not named) MessagePack](0003-positional-msgpack-cache-encoding.md) — do not reorder, insert or remove `SourceData` fields without bumping `CACHE_SCHEMA_VERSION`.
- 4. Defer full type-checker integration — removed: superseded by 0006. The gap list and gates are in `docs/type-checker-integration.md`.
- [5. Contain panics at a single, per-item boundary](0005-panic-containment-boundary.md) — route anything reachable from a rayon `.map()` or a NAPI entry point through `contain_panic`.
- [6. Run the TypeScript backend as a second resolver](0006-semantic-backend-as-second-resolver.md) — do not patch `Opaque` leaves, give `crates/core` a compiler process (it does file I/O but spawns nothing), or route the backend through NAPI.
- [7. Let the backend discover components, always compile it in, and keep structural as the default](0007-backend-discovers-components-and-compiles-in.md) — do not feature-gate the backend crate, run it by default, or let it replace a structural entry on a clash. Discovery is not yet implemented.
- 8. Discard the parse cache whenever the build that wrote it differs — removed: the invalidation policy of one cache, not a new structure. It lives in `docs/architecture/pipeline-orchestration.md` ("Locked design decisions").
- [9. Write each distinct prop once in the canonical output](0009-canonical-output-interns-props.md) — do not inline props in canonical JSON or derive prop ids from position. Extended by 0018, which groups a component's props into prop sets.
- [10. Load dependency declarations by name, before resolution, into a shared layer](0010-load-dependency-declarations-by-name.md) — Superseded by 0029. do not load dependency files by import closure, resolve against them lazily during resolution, or emit their components or enums. Its precedence rule and its default moved to `docs/architecture/resolver-type-resolution.md` and `docs/performance.md`.
- 11. Find dependency declarations through a per-package export index, not the parse cache — removed: how one module stores what it loaded. It lives in `docs/architecture/resolver-type-resolution.md` ("Persisted export index").
- 12. Collapse large inherited dependency sources, as Storybook does — removed: a default and a threshold one module reads. It lives in `docs/architecture/resolver-type-resolution.md` ("Collapse"), where the rule is now relevance (ambient and large), not size alone: a dependency's own API is listed (a non-ambient source collapses past 200 props).
- 13. Read React's attribute declarations in curated mode, in an index of their own — removed: a resolver behavior of an opt-in mode. It lives in `docs/rdt-coverage.md` ("Curated reads React apart").
- 14. A loaded declaration wins over a known shortcut — removed: a lookup order. It lives in `docs/architecture/resolver-type-resolution.md` ("Precedence").
- 15. A member read through React's types reads React's declaration and what it imports — removed: a resolver behavior, not a structure. It lives in `docs/architecture/resolver-type-resolution.md` ("Member reads through React's types").
- [16. Resolve components on request, and load dependencies for the names their resolution reaches](0016-resolve-components-on-request.md) — Superseded in part by 0029 (dependency loading). do not make a lazy answer differ from batch extraction's for the same key, memoize a resolution that found a dependency name missing, or expose a parser type from the session API. Extends 0010's loading from "before resolution" to "before the resolution that answers".
- [17. Version the canonical JSON, and make readers reject a version they don't read](0017-version-the-canonical-json.md) — do not change the canonical JSON's shape without bumping `SCHEMA_VERSION`, or let a reader accept a version it was not written for.
- [18. Write prop sets and name lists once in the canonical output](0018-canonical-output-interns-prop-sets-and-name-lists.md) — do not write a component's props, an inheritance layer's `omitted` or a diagnostic's `affects` inline in canonical JSON. Extends 0009's per-prop table to the lists that repeat across components; `SCHEMA_VERSION` 2.
- 19. Load dependency declarations by default — removed: a default, with its measurements. It lives in `docs/performance.md` ("Default changes").
- 20. Chain dependency layers and load the remaining names after three growths — removed: a tuning of 0016's design with measurements, not a new decision. It lives in `docs/architecture/pipeline-orchestration.md` ("Demand-driven dependencies") and `docs/performance.md`. It replaced 0016's 48-growth threshold.
- 21. Publish the semantic backend crates with the CLI — removed: a release procedure. Callisto publishes `caliper-docgen-semantic` before the CLI (`callisto.toml`, `.github/workflows/callisto-release.yml`); 0007's always-compiled backend is why it is a public crate.
- [22. Ask a warm checker for the requested component](0022-ask-a-warm-checker-for-the-requested-component.md) — do not route by predicted risk or check the whole project to answer one story: ask the TypeScript checker for the component a request names, wait a bounded time, and take the structural answer when it is slower. Extends 0007's runtime opt-in from a project run to a session.
- 23. Function parameters carry `optional` and `rest` — removed: a field added under 0017's versioning rule. It lives in `docs/architecture/serialization-formats.md` ("Version 3").
- 24. List every HTML attribute React declares by default — removed: a default, with its measurements. It lives in `docs/rdt-coverage.md` ("Why `full` is the default") and `docs/performance.md` ("Default changes").
- [25. The resolver owns scoping; the extractor records where a declaration sits](0025-resolver-owns-scoping.md) — do not decide in a collector which declaration a name refers to, or re-derive an import's type-only status: the extractor records each declaration with its enclosing scope, the resolver looks names up by scope, and `is_type_only` is read from the import.
- [26. The checker is the type authority; oxc supplies syntax](0026-the-checker-is-the-type-authority.md) — Accepted. Do not make a type decision in a projection, key a cache on a checker type id, or bump the pinned tsrs without the construct suite and a parity run against the Go checker: the checker gives the prop set, types, requiredness and descriptions, oxc the candidates, defaults, positions and declaration order, and the structural resolver is only the fallback. Supersedes in part 0006 and 0007.
- [27. Identify a component by its declaration and its exports, not its display name](0027-identify-a-component-by-its-declaration-and-exports.md) — Accepted. Do not pair, dedupe or cache a component by its display name, fall back to a module's `default` export, or re-derive a component's exports outside the extractor: the extractor records each component's exports, the checker is asked for that export by name, its answers pair by output key, dedupe is by declaration, and the canonical JSON carries `exports` for readers to join on.
- [28. Show the props evidence makes relevant, and schedule the checker by what will be shown](0028-relevance-evidence-and-the-checker-scheduler.md) — Proposed. Do not choose shown props by a name list or by size alone, guess when the body hands its props on, or convert a prop that will not be shown: one function decides from the props type, the body's spreads and reads, and call sites, unknown evidence falls back to the collapse rule, ambient props a consumer passes are named in a layer's `used`, and the checker's queue holds the shown props in three priority classes with cancel and a heap budget.
- [29. Load no dependency declarations; the checker reads them](0029-load-no-dependency-declarations.md) — Accepted. Do not load a package's declarations into the structural pass, or accept `loadDependencies` or `--load-dependencies` silently: the structural pass reads the project, TypeScript's libs and `@types/react`, the checker reads every dependency, and a dependency's source is one by its path in the checker merge. Supersedes 0010 and the dependency half of 0016.

Changing any of these needs a new ADR. A removed entry keeps its number; its rationale moved to the doc named on its line.

## When to write one

Two gates, both required:

1. **Architectural.** It affects one of: system structure (module/crate boundaries, how components interact), a dependency or technology choice that ripples across the codebase, a data format or contract other code depends on, or a cross-cutting constraint (performance model, correctness discipline, security model).
2. **Expensive to reverse and not obvious from the code.** If it gets reverted in a year, what breaks, and would anyone know why?

If either answer is no, it's not an ADR.

Good candidates:

- Choosing OXC over the TypeScript compiler — a technology choice that shapes the whole extraction pipeline
- A serialization format with a hidden constraint (msgpack's positional encoding) — a data contract other code depends on
- Dropping a dependency, or an approach that was tried and abandoned

Not ADR material:

- A default, threshold or resolution order that one module reads (a collapse limit, a growth count, which lookup goes first) — that's a code comment plus the subsystem's `docs/architecture/` page. Measurements belong in `docs/performance.md`.
- A release or CI procedure (what to publish first, which gate blocks) — that's the workflow file.
- A field added to the canonical JSON under 0017's versioning rule — the `SCHEMA_VERSION` bump and `docs/architecture/serialization-formats.md` record it. Write one only when the contract's structure changes, as 0018 did.
- A default flipped after a measurement — the numbers go in `docs/performance.md` and the new default in the option's doc comment.
- A superseded or tuned earlier decision whose design still holds — update the architecture page, don't stack a new ADR on it. Write one only if the contract itself changes.
- A single function's algorithm choice, confined to that function — that's a code comment
- A bug fix — commit message, and if it's the kind of thing that could recur, a line in `rdt-coverage.md`
- A behavior-preserving refactor — commit message is enough
- A naming or style convention — that's `AGENTS.md` or a lint rule
- Anything already obvious from the code or from `AGENTS.md`'s non-negotiables
- Per-user preferences, workflow notes and tool quirks — that's agent memory

## Format

One file per decision: `docs/adr/NNNN-short-title.md`, numbered sequentially, never reused. Copy `0000-template.md` to start.

- **Never edit history.** If a decision changes, write a new ADR and mark the old one's status `Superseded by 000X`. Don't rewrite the old file to look like you knew all along.
- **Status** is one of: `Accepted`, `Superseded by NNNN`, `Deprecated`.
- Keep it short. If the technical depth doesn't fit on a screen, split it into its own doc and link it — see `0006-semantic-backend-as-second-resolver.md` pointing at `type-checker-integration.md` instead of inlining it.

## Writing it

Write like you're explaining it to the next engineer over their shoulder, not presenting it to a committee. Don't hard-wrap paragraphs at a fixed column — one line per paragraph, let the editor soft-wrap. Every other doc in this repo already does this; hard-wrapping just makes future diffs noisy when a sentence gets edited.

**Cut the filler.** If a sentence still means the same thing without a word, delete the word.

| Instead of | Write |
| --- | --- |
| "It's worth noting that this decision was made in order to leverage OXC's robust parsing capabilities" | "OXC parses in parallel with no type-checking pass" |
| "This represents a significant improvement in performance" | "32ms instead of several seconds" |
| "We decided to essentially utilize a positional encoding approach" | "We use positional encoding" |
| "In conclusion, this architecture provides a solid foundation going forward" | (delete — you already said the thing) |

**Banned by default:** _leverage, utilize, robust, seamless, cutting-edge, essentially, basically, in order to, it's worth noting, it is important to note, at the end of the day._ If one is genuinely the precise technical word for something, fine — but check first.

**Concrete beats vague.** Name the file, the number, the benchmark. "Slow" is not a fact; "several seconds on a mid-size design system" is.

**Active voice, plain structure.** "We chose X because Y" beats "X was chosen due to Y considerations." Sentence-case headers, not Title Case.

**Show the trade-off, not just the win.** A decision with no downside isn't a decision, it's a fact. Say what it costs.

**Structure isn't fixed.** A paragraph, a paragraph plus bullets, a short table — whatever makes it scannable in one pass. `0006`'s Decision section is an intro line plus three bullets because it's three real choices; don't force that into one paragraph, and don't add sections or padding a one-line decision doesn't need.

## What good looks like

Read `0002-manual-serialize-for-prop-type.md` — a real bug behind it, a real number (`recursion_limit = 2048`), a real consequence, four sections, no throat-clearing.
