---
cargo/caliper-docgen-semantic: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**A prop a package redeclares without a comment now shows the description of the prop it overrides.** This matches what TypeScript shows on hover: MUI's `Popover.onClose` shows `Modal`'s text, and `TextField.children` and the inputs' `aria-describedby` show their base's text.

- A package's callable interface whose call signature caliper cannot read, such as MUI's `StorageManager`, is now shown by its name instead of as an unreadable type.
- Only the description is inherited. The prop's own tags, such as `@ignore`, stay as they are.
- A prop whose base has no comment either still has none, as in TypeScript (MUI's `TablePaginationActions.ref`).
