---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
---

**Props built from generic unions, local builtin names and utility types now come out right, or come with a diagnostic.** Several props types that used to list wrong or no props without saying so are fixed.

- A union of generic members (`Pick<Base, "a"> | Pick<Base, "b">`, `Variant<"a", string> | Variant<"b", number>`) resolves each member with its type arguments. It used to list no props, or the parameter names `K` and `V` as types.
- A mapped type that renames its keys (``{ [K in keyof Base as `on${Capitalize<K>}`]: … }``) is reported as a type that cannot be expanded. It used to list `Base`'s keys. An `as` clause that only filters keys (`K extends X ? never : K`) lists the keys it keeps.
- An `HTMLAttributes` or `Pick` declared inside a function body is that local declaration, not React's or TypeScript's.
- A function declared inside another function no longer replaces the module's factory of the same name.
- A component with inline props declared after an enum's second declaration with a computed member keeps its own props instead of the next component's.
- `NonNullable<Props>` as a props type has the props of `Props`. `ReturnType<…>` and other utility types caliper cannot evaluate now produce an `OpaqueType` warning instead of an empty prop list.
