---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
---

**Fix scoped type evaluation, multi-root ambient globals, and skipped symlink warnings.** Local interfaces now resolve correctly inside `keyof`, conditional, and mapped types; generic type parameters shadowing a same-named alias stay opaque inside tuple conditionals; multi-root `srcDirs` resolve TypeScript lib globals from whichever directory can find `typescript`; and file discovery emits a warning when skipping a symlinked directory instead of ignoring it silently.
