---
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
---

**The type checker now answers components whose props are a union, a bare type parameter, `any`, `unknown` or a type the checker reports an error in.** These components used to get only the structural reading; now their props come from TypeScript like every other component's.

- A union of props types (`ButtonProps | LinkProps`) lists every prop of every member, typed as the union of its types, and required only when every member requires it.
- Props typed as a type parameter with no default (`function Row<P extends Base>(props: P)`) are read at the parameter's constraint, as `<Row />` is typed.
- Props that are `any` or `unknown` (an unconstrained type parameter included) list no props, and a warning names the component.
- Props whose type the checker reports an error in (a name that does not resolve, a type argument it rejects) list no props, and a warning says so.
