---
cargo/caliper-docgen: minor
cargo/caliper-docgen-core: minor
cargo/caliper-docgen-napi: minor
npm/caliper-docgen: minor
npm/caliper-docgen-napi: minor
npm/caliper-docgen-vite-plugin: minor
npm/caliper-docgen-storybook: minor
---

**caliper no longer loads dependency declarations itself: the built-in TypeScript checker reads the types your props take from packages.** One answer on every surface (CLI, watch, Vite plugin, Storybook addon, napi binding), and sessions no longer grow a dependency layer as stories are opened.

**Breaking:** before, `loadDependencies` (on by default) and `--load-dependencies` made caliper's own pass read the declarations props referenced from installed packages, and `loadDependencies: false` or `--no-load-dependencies` turned that off. Now nothing loads them and both the option and the flags are refused: the CLI exits with "`--load-dependencies` was removed" (code `caliper::removed_flag`), a `docgen.config.ts` or `.json` that sets `loadDependencies` fails to load, and the napi binding, the Vite plugin and the Storybook addon throw "loadDependencies was removed". Props typed by a package keep their types from the checker, as they already did with the checker on.

**Action:** delete `loadDependencies` from `docgen.config.ts`/`docgen.config.json`, from the Vite plugin's and the Storybook addon's options and from napi calls, and drop `--load-dependencies` and `--no-load-dependencies` from scripts.

- Why it matters: the output is what the checker says a package's types are, and the on-disk dependency index and the background load after a few stories are gone.
- Limits: where the checker does not answer (`--no-checker`, `checker: false`, over its memory or time bound, a form it declines), a prop typed by a package is a named reference or `opaque`, not expanded.
- Layers now come from the checker's answer: MUI's `ExtendButtonBase` components show the `button` attributes of its last overload, not the anchor's (`download`, `target`), and components with no props of their own in the structural pass get layers where they used to list every prop.
- A union's members in a prop's type are in the checker's order (`null | Element`), not the order the package writes.

**Rust API:** `PipelineOptions::load_dependencies`, `LazyStats::dependency_files` and `WatchSession::wait_for_dependency_load` are removed; `CollapseContext::of` sets `generated_keys` for every run, and `undecided` for every run but the thin fallback.
