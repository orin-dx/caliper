---
cargo/caliper-docgen: minor
npm/caliper-docgen: minor
---

**Pure-JSON config files, safer config discovery, `--no-config`, and safer atomic `--out` writes.** CLI runs no longer climb past a repository root looking for executable config files, and projects without Node or `tsx` can configure extraction in JSON.

- Add `docgen.config.json`, parsed directly in Rust with no Node startup or code execution; auto-discovered alongside `docgen.config.ts` (with `docgen.config.ts` taking precedence when both exist in the same directory) and accepted by `--config`.
- Stop upward config discovery at `.git` (both directories and worktree `.git` files) in addition to workspace markers, preventing execution of parent-directory configs outside a repository.
- Add `--no-config` across commands to skip config file discovery and loading completely.
- Preserve existing `NODE_OPTIONS` flags when spawning Node to evaluate `docgen.config.ts` instead of overwriting them.
- Stage `--out` writes through a unique temporary file in the target directory before persisting, preventing pre-existing `.tmp` symlink overwrites and concurrent-write collisions.
