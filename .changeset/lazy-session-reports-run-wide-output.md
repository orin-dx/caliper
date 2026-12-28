---
cargo/caliper-docgen-core: patch
---

**A lazy session now reports parse errors and enums, and agrees with an eager one on which component `component_in` names.** `snapshot()` and the updates from `update_file` and `ensure_fresh` carry the diagnostics that belong to no component and the public enums, as a batch run does (dependency-load panics apart).

- Why it matters: a file that failed to parse, or whose parse panicked, was silent in a lazy session, and an enum edit never reached `updated_enums`.
- Edits: a file whose parse panics while it is edited now leaves the file declaring nothing, with an `InternalPanic` diagnostic, instead of unwinding through the session.
- Limit: answers from `component` are unchanged, and `snapshot()` still lists no components.
- `component_in`: a name declared twice in one file answers the first declaration, the bare-name key, in a lazy session as in an eager one. A lazy session answered the second.
- `ensure_fresh`: a file recorded with a content hash, because it was edited moments ago, stops being read on every call once it is two seconds old; a later edit that restores the old modification time and size to the byte is then not seen.
