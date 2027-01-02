---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**A package component's HTML attributes are shown without dependency loading.** Storybook's controls list the element attributes that the default listed before dependency loading was removed.

- MUI's transitions (`Collapse`, `Fade`, `Grow`, `Slide`, `Zoom`), `Pagination`, `TableCell` and `Autocomplete`, a component whose props type is a union of a package's types, and Chakra's `Heading`, `Mark` and `DatePicker.TableBody`/`TableHead` no longer lose their whole attribute layer.
- `ref` is listed for MUI's `ButtonBase` family, `AlertTitle`, `Popper` and `TabScrollButton`.
- MUI's `TextField`, whose props type omits a key from a union of a package's types, shows its HTML attributes.
- A context provider lists its `children`.
