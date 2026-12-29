---
cargo/caliper-docgen-semantic: minor
---

**caliper-docgen-semantic 0.7 goes with caliper-docgen-core 0.13.** Its public API takes and returns core's types (`targets_of`, `targets_collapsing` and the re-exported `Target`), so a project that pins core 0.12 keeps a matching semantic 0.6 instead of being moved onto a second copy of core by `cargo update`.

**Action:** if you depend on both crates, upgrade them together: `caliper-docgen-core = "0.13"` and `caliper-docgen-semantic = "0.7"`.
