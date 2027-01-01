---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**With `loadDependencies: false`, a package component's HTML attributes are shown again.** Storybook's controls list the same element attributes as a run that loads dependencies.

- MUI's transitions (`Collapse`, `Fade`, `Grow`, `Slide`, `Zoom`), `Pagination` and `TableCell`, and Chakra's `Heading`, `Mark` and `DatePicker.TableBody`/`TableHead` no longer lose their whole attribute layer.
- `ref` is listed again for MUI's `ButtonBase` family, `AlertTitle`, `Popper` and `TabScrollButton`.
