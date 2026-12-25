---
npm/caliper-docgen-vite-plugin: patch
npm/caliper-docgen-storybook: patch
---

**Vite plugin lifecycle, path matching, docgen injection, and Storybook lookup now stay accurate across dev sessions and re-exports.**

- The Vite plugin no longer closes its native session during `configureServer` startup; it closes once on server shutdown or build end.
- Relative source paths such as `./src`, `src/../src`, and `.` now normalize consistently for transforms and HMR updates.
- `__docgenInfo` injection resolves lexical export bindings instead of using `displayName`, and both injection and the virtual module preserve `__proto__` own keys via `JSON.parse`.
- The Storybook addon no longer falls back to an unrelated local component by global `displayName` when inspecting external imports.
