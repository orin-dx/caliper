---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen-vite-plugin: patch
---

**Watch sessions, dependency export caching, and incremental enum deltas now stay consistent with cold extraction.**

- `WatchSession::component_in` resolves from the same captured revision that selected the key, eliminating wrong-file answers under concurrent duplicate-name churn.
- Explicit `tsconfig_path` files outside source ancestry, arbitrary extended/referenced tsconfig files, and `.gitignore`/`.ignore` rule files now trigger watch invalidation on edits.
- The persisted dependency export index now stamps consulted declaration files in addition to `package.json`, so editing a dependency barrel invalidates cached cold runs.
- `IncrementalUpdate` now includes `updatedEnums` and `removedEnums` so enum-only edits propagate cleanly through incremental updates and Vite HMR deltas.
