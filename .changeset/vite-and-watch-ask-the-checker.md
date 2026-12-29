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
- First answer: the checker answers the whole project in one request, as `extract` does, so a project's first complete output costs about what `extract` does (Chakra, 629 components: 3.3 s, `extract` 2.4 s) and not a request per component.
- Cost: after an edit the checker is asked again for the components the change can reach (those in the file and in the files that import it, through type and value imports and re-exports), the edited ones first; a save of one Chakra component is complete in about 1 s. A new or removed file, a declaration file, a script with no imports or exports, a `declare`, a `/// <reference>`, a tsconfig or a package.json ask again for every component. `--no-checker` or `checker: false` avoids it.
- Limits: the checker adds about 1 GiB over the structural session (Chakra: 1.9 GiB against 1.1 GiB for `extract`), and an import through a bare or aliased specifier is not followed when scoping a save.

**Action:** to keep the structural resolver alone (faster, and it misses what only the checker evaluates), pass `--no-checker` to `watch`, or `checker: false` to `caliperDocgen({ ... })` or in `docgen.config.ts`. Nothing else changes: `checker` is the same option `extract` and the Storybook addon use.

**Scripting:** `caliper-docgen-napi` gains `sessionRefine(sessionId)`, which asks the checker for the components of an eager session it has not answered for and returns the update from the structural output to the one with them. `initializeSession` and `sessionDocgenInfo` return the checker's answers once it has given them.
