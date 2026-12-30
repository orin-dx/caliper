---
cargo/caliper-docgen-core: minor
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
---

**Watch and the Vite plugin report the same diagnostics as `extract`.** When the checker answered a component but some structural props were kept, a structural warning it had superseded (an opaque or unresolved type) stayed in the watch and Vite output. It now goes, as it does in `extract`.

- Storybook, Vite and watch sessions now parse on the same large-stack thread pool as `extract`, instead of starting a thread for every file they parse.
- A declaration file in `node_modules` over 8 MiB is now refused with a warning, as a project file is, instead of being read whole.
- `caliper-docgen-core`: `ComponentAnswer` gains a `checked: Option<Checked>` field that says whether the checker resolved the component. Code that builds a `ComponentAnswer` literal needs `checked: None`.
