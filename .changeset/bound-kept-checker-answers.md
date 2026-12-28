---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
---

**A Storybook or Vite session that runs for hours keeps the checker's answers for at most 1,024 components.** Before, it kept one for every component it had been asked about until a source file changed.

- Why it matters: memory in a long session without edits no longer grows with every component you open.
- What you see: a component whose answer was dropped is asked of the checker again the next time you open it, and shows the structural props until the checker answers. The answers you used last stay.
