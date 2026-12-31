---
cargo/caliper-docgen-semantic: minor
---

**Every caliper package now shares one version.** `caliper-docgen-semantic` moves from 0.6 to 0.13 and from now on is released with `caliper-docgen-core`, the CLI and the npm packages under the same number, so the version alone tells you which packages go together.

**Action:** if you depend on `caliper-docgen-semantic`, change its requirement to the version you use for `caliper-docgen-core`, for example `caliper-docgen-semantic = "0.13"` alongside `caliper-docgen-core = "0.13"`. Its public API takes and returns core's types, so mismatched versions do not compile together.
