---
cargo/caliper-docgen: patch
cargo/caliper-docgen-core: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**An HTML attribute layer now names the right element for table parts and most other DOM types.** A component whose props are `React.ComponentProps<'table'>`, `TdHTMLAttributes<…>` or `HTMLAttributes<HTMLTableRowElement>` is listed with its `table`, `td` or `tr` attributes, not with `div`'s or with none.

- Covers every element-specific interface of `@types/react` (`TableHTMLAttributes`, `TdHTMLAttributes`, `ThHTMLAttributes`, `ColHTMLAttributes`, `ColgroupHTMLAttributes`, `DialogHTMLAttributes` and the rest) and the DOM types that name one tag (`HTMLTableRowElement`, `HTMLDialogElement`, `HTMLPreElement`, …), written plain or qualified (`React.`, `globalThis.`).
- A DOM type that several tags share (`HTMLTableSectionElement` for `thead`, `tbody` and `tfoot`; `HTMLHeadingElement`; `HTMLElement`) still names no element: choosing one would be a guess.
