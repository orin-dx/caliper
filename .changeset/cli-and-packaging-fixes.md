---
cargo/caliper-docgen: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**CLI errors, exit codes, durations, and platform error messages now report failures accurately.** Commands no longer exit silently or report misleading status and recovery steps.

- `watch --out` now exits non-zero when writing the output file fails, and clears the error once a later write succeeds.
- `--quiet` suppresses summaries and non-error diagnostics while still printing errors to stderr, and `inspect` prints the error diagnostics responsible for a non-zero exit.
- `extract` and `check` now include semantic checker and merge time in `stats.duration_ms`.
- The npm CLI wrapper drops the unused Windows optional dependency, preserves child signal termination, and recommends `cargo build -p caliper-docgen` when developing locally.
- The native binding loader reports unsupported platforms clearly (with WSL guidance on Windows and a glibc vs. musl distinction on Linux) instead of advising lockfile deletion.
