---
cargo/caliper-docgen-semantic: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
---

**The built-in TypeScript checker now reloads compiler options after tsconfig changes and includes configured ambient declaration files.**

- Warm checker sessions re-read `tsconfig.json` (including extended configs, creation, and deletion) when a config change rebuilds the session, so updated `paths` aliases take effect without restarting.
- Unimported `.d.ts`/`.d.mts`/`.d.cts` files included by `tsconfig.json` are passed into both batch and on-demand checker programs so ambient global prop types resolve instead of degrading to `any`.
