# 0029. Load no dependency declarations; the checker reads them

**Status:** Accepted **Date:** 2027-01-01

## Context

ADR 0010 loaded the declarations project types name from installed packages into a shared layer before resolution, and ADR 0016 grew that layer on request in a session, with a ledger of unread walks, retries, a persisted export index and a background load of every name after three growths. Since ADR 0026 the checker is the type authority and reads every dependency itself, so the layer only fed facts the merge took from the structural answer. S7d (trail 319, #585, #589, #591 to #597) moved those facts to the checker's answer and the source's syntax: collapse by the file's path, `whole` through mapped types, React layers from React-declared checker props, body reads, omitted keys, aliases and factory results. The owner approved the switch.

## Decision

No surface loads dependency declarations: `extract`, `watch`, `inspect` and `check`, and every session (`WatchSession`, so the Vite plugin, the Storybook addon and the napi binding). The structural pass reads the project, TypeScript's lib files and `@types/react`; a type from any other package is the checker's to read.

- Deleted: `dependency_types` (the loader and its ledger), the layer growth and the whole-demand background load of lazy sessions, the persisted dependency index, the `NamedTypeIndex` and `ImportResolutionMap` fallbacks, `PipelineOptions::load_dependencies`, `LazyStats::dependency_files` and `WatchSession::wait_for_dependency_load`.
- Refused, with an error that names the removal: `--load-dependencies` and `--no-load-dependencies` (hidden flags, miette code `caliper::removed_flag`), `loadDependencies` in `docgen.config.ts`/`.json` (the parse error carries its own help), the napi option (`loadDependencies?: never`, an error when set) and the Vite plugin's and Storybook addon's options (`assertValidOptions`).
- Whether a source is a dependency's is read from its path (`is_dependency_file`) in the checker merge; the structural resolver sees no dependency file.

## Consequences

- One answer per component to test and measure; the loader, its ledger, the lazy growth and their tests go (about 12,000 lines).
- Where the checker does not answer (`--no-checker`, `checker: false`, over its memory bound or time budget, a form it declines), a prop typed by a package is a named reference or `opaque` structurally, not expanded.
- Known differences from the layers a loading run gave (#597): MUI's `ExtendButtonBase` overloads name another element, `HTMLElement`-typed layers name no tag, `thead`/`tbody` stay ambiguous, Chakra's `Conditions` and `SystemProperties` differ in member counts and in order only, and 550 gate-large components with no structural props now get the checker's layers where the loading run listed them in full.
- Cost, `extract --json --quiet --no-cache --src src`, release builds of origin/main 415fd298 and this change, two runs each, `/usr/bin/time -l`, load average 36 to 52 (shared machine; counts, not wall time): gate-large (938 components) peak RSS 664 and 661 MiB to 598 and 605 MiB, instructions 61.1 and 60.7 G to 55.6 and 56.0 G; Chakra `packages/react` (629 components on main, 676 here) 966 and 963 MiB to 603 and 603 MiB, 86.3 and 86.4 G to 50.4 and 50.4 G. Each side's two outputs were identical, apart from gate-large's `GateEdited`, the file a concurrent gate run was editing. Chakra's peak RSS falls by 37%: the checker stops reading an object's properties once it is past the size budget, which had cost one provider's `Partial<ColorSwatchProps>` about 490 MiB.
- Supersedes 0010 and the dependency half of 0016; the rest of 0016 (resolve on request, memoize, the same answer as batch extraction) stands.

## Alternatives considered

- **Keep loading as an opt-in.** Two answers to hold equal and test, and the ledger's retry and invalidation model stays for a path few would run.
- **Keep loading only for `--no-checker`.** The same cost, for a mode the checker's default makes a fallback.
