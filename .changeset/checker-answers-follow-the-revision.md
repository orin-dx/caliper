---
cargo/caliper-docgen-core: minor
cargo/caliper-docgen-napi: patch
npm/caliper-docgen-napi: patch
npm/caliper-docgen-vite-plugin: patch
---

**The Vite plugin and the session API never show the checker's props from before a save on the output after it.** Right after a file changed, a read could briefly get the previous revision's checker answers laid over the new output; answers are now tied to the revision they were given for.

**Rust API:** `CheckerAnswers::over`, `unanswered`, `pending` and `entry` take the revision the answers belong to, and `WatchSession::published()` returns the revision with its output.
