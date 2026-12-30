---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
---

**A Storybook or Vite session that runs for hours keeps one checker answer per component, however many times you edit it.** Before, each version of a file you edited left its answers behind until the next change to the project.

- Why it matters: memory in a long session grows with the size of the project, not with the number of edits.
- What you see: nothing changes in the answers, and a second pass over every component still asks the checker nothing.
