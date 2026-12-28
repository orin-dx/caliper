---
npm/caliper-docgen-napi: minor
npm/caliper-docgen-vite-plugin: patch
npm/caliper-docgen-storybook: patch
---

**Async NAPI session queries and Vite/Storybook hardening.** Component lookups no longer block the Node.js event loop, Vite outputs avoid leaking absolute paths or unsafe script sequences, and Storybook 11 builds wait for the type checker and clean up sessions cleanly.

**Breaking:** In `caliper-docgen-napi`, `sessionDocgenInfo`, `sessionComponentAnswers`, and `sessionComponentToon` now return a `Promise` and run off the main thread. Update direct callers of these NAPI functions to `await` them; `caliper-docgen-vite-plugin` and `caliper-docgen-storybook` are already updated.

- **Non-blocking and crash-safe NAPI sessions:** `initializeSession` borrows the session's cached output instead of cloning it, `sessionCheckerSettled` contains Rust panics, session IDs use a monotonic `u32` counter without 16-bit wraparound, and calling operations on a closed session now errors instead of resurrecting a leaked session.
- **Faster and safer Vite plugin:** Module transforms look up components per file in `O(1)`, `caliper-docgen:ready` HMR payloads include `props`, `propSets`, and `nameLists` alongside `components`, `.mts`/`.cts` modules and symlinked roots match reliably, bundled `filePath` and `parent.fileName` values are relativized against the project root, `__docgenInfo` injection skips `__proto__`/`prototype`/`constructor` member paths, and serialized JSON escapes `<`, `>`, U+2028, and U+2029.
- **Storybook 11 batching, lifecycle bounds, and static build support:** A story's main component and declared subcomponents are fetched in a single batched `sessionComponentAnswers` call, symlinked source and component paths canonicalize via `realpathSync`, long-lived sessions bound tracked clients and completion caches, peer dependencies target Storybook `^11.0.0`, static `storybook build` runs default `semanticWaitMs` to 30 seconds so the checker finishes before bundling, and providers expose `dispose()` and clean up sessions on worker exit.
