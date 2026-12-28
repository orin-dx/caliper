---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
---

**Isolate local type aliases, enums, and classes by lexical scope.** Declarations inside function bodies, blocks, and `switch` cases now resolve from the reference's scope outward instead of colliding with module-level or sibling declarations of the same name.
