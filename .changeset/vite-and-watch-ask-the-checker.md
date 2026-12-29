---
cargo/caliper-docgen: minor
cargo/caliper-docgen-napi: minor
npm/caliper-docgen-vite-plugin: minor
npm/caliper-docgen-napi: minor
---

**The Vite plugin and `caliper-docgen watch` now ask the built-in TypeScript checker by default, as `extract` and the Storybook addon already do.** The props they publish are the ones `extract` gives for the same files: the checker's types, not the structural resolver's guess.

- Why it matters: a prop whose type only the checker evaluates (`ReturnType<typeof make>`, `Omit` through an alias, a factory's props) was kept as written in the virtual module and in `watch --out`.
- Structural first: every change is applied and published structurally as before; the checker's props follow as a second output once it has answered, so an edit is never held up by it. In `watch`, `--out` is rewritten twice per change and a `checker` line lists the components it answered. The plugin sends a second `caliper-docgen:update` at the same revision, which a client applies like any other.
- Builds: `vite build` waits for the checker, so the module a build serves is its answer. If the checker cannot answer, the build keeps the structural props and warns.
- Memory: the checker holds the project's program in memory next to the dev server or `watch`.
- First answer: the checker answers a cold project one component at a time and waits at most 10 s for each, so a component it was too slow for is asked again, with the checker's work done meanwhile, until none is left; the structural output is out at once and the complete one follows (Chakra's 629 components: about 4 minutes cold, as the checker works through them one at a time).
- Cost: after every edit the checker is asked again for every component, the edited ones first, because the structural pass cannot say which components' checker programs the edit reached (a global declaration, a `typeof` of an imported value). The warm checker keeps its snapshot and the answers its edit did not reach, so a save on Chakra (629 components) is complete in about 0.7 s; and `--no-checker` or `checker: false` avoids it.

**Action:** to keep the structural resolver alone (faster, and it misses what only the checker evaluates), pass `--no-checker` to `watch`, or `checker: false` to `caliperDocgen({ ... })` or in `docgen.config.ts`. Nothing else changes: `checker` is the same option `extract` and the Storybook addon use.

**Scripting:** `caliper-docgen-napi` gains `sessionRefine(sessionId)`, which asks the checker for the components of an eager session it has not answered for and returns the update from the structural output to the one with them. `initializeSession` and `sessionDocgenInfo` return the checker's answers once it has given them.
