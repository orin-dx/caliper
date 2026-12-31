---
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
---

**The built-in type checker is tsrs 7.1.1, and answers after an edit come back sooner.** On a large MUI and Chakra project, an edit and its next answer take about 12% less time and the session's peak memory is about 9% lower; the props and types it reports are the same.

- Why it matters: Storybook and Vite sessions answer the first story and each edit faster.
- Limits: a one-off `extract` of a whole project runs about as fast as before.
