---
cargo/caliper-docgen-semantic: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**A prop whose type is too large to show costs far less memory.** The checker now stops reading an object's properties once the type is past the size that is cut anyway, instead of reading all of them first.

- On Chakra UI (`packages/react`), one provider's `value: Partial<ColorSwatchProps>` took about 490 MiB before it was cut. Peak memory falls from about 1,300 to 610 MiB with `loadDependencies: false`, and from 970 to 770 MiB by default.
- The output is unchanged: such a prop is still shown as truncated.
