---
cargo/caliper-docgen-core: minor
cargo/caliper-docgen: patch
npm/caliper-docgen: patch
---

**A new opaque reason, `needsChecker`, names the type forms the checker alone resolves.** It appears only with the hidden `extract --thin-fallback`, which measures the structural fallback ADR 0026 keeps for when the checker cannot answer: module-level, non-generic project declarations, no dependency loaded.

- Why it matters: every other form (a generic, a type parameter, `typeof`, `keyof`, an indexed access, a conditional or mapped type, a utility type, a dependency's type, a declaration inside a function) is `opaque` with its `form` and a diagnostic, never a guess.
- Reading it: a prop's `degradedBy` lists `needsChecker`; the type's `reason` is `{ "type": "needsChecker", "form": "typeOf" }`. The napi typings declare it as `CheckerForm`.
- Limit: the default output, with or without the checker, is unchanged.
