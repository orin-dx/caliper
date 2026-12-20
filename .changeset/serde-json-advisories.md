---
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
---

**Prebuilt binaries now ship serde_json 1.0.157, which fixes three published advisories.** They affect parsing of untrusted JSON, such as a malformed `tsconfig.json` or cache file.

- Adopt: upgrade; nothing to change.
- Fixed: RUSTSEC-2026-0649 (invalid `RawValue` accepted), RUSTSEC-2026-0650 (stack overflow on deeply nested input), RUSTSEC-2026-0659 (non-UTF-8 error message).
