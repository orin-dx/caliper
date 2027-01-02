---
cargo/caliper-docgen: minor
cargo/caliper-docgen-napi: minor
npm/caliper-docgen: minor
npm/caliper-docgen-napi: minor
npm/caliper-docgen-storybook: minor
npm/caliper-docgen-vite-plugin: minor
---

**Leave components out by name prefix from the CLI, the Node binding, the Vite plugin and the Storybook addon.** `excludePrefixes` used to work only in `docgen.config.ts`; every surface now takes it, so a project can drop `InternalPanel` and `InternalCard` from the output without renaming files.

- **CLI:** `caliper-docgen extract --exclude-prefixes Internal,Private` (or repeat the flag). A flag replaces the config's `excludePrefixes`, as `--extra-builtins` replaces `extraBuiltins`.
- **Node binding, Vite plugin and Storybook addon:** pass `excludePrefixes: ['Internal']` beside `exclude`.
- Matching is on the component's name, from the start of the name: `Internal` skips `InternalPanel` but not `MyInternalPanel`. `exclude` still skips files by glob.
- `check`, `inspect` and `watch` read `excludePrefixes` from the config only; they have no flag.
- Nothing is reported for a skipped component: the filter is yours, so it is not a warning.
