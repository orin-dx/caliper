---
cargo/caliper-docgen-core: patch
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**Without dependency loading, props a package's component really takes are not lost or retyped as React's.** Storybook's controls and the prop table show what the default showed for them before dependency loading was removed.

- A context provider (`ComponentProps<typeof IconPropsProvider>`) lists its required `value`, typed as the context's value.
- A prop a package declares over a React attribute (MUI `TextareaAutosize`'s `ref`, a library's own `onClick` or `className`) is listed with the package's type, not left in React's element layer with React's type.
- The Vite plugin, `watch` and the Storybook addon list a package component's aliases (`const { Item } = Menu`, `const Fast = Memoed`) with the props the checker gives them, as `extract` does. An alias named like a component the project declares (`export const Alert = InternalAlert`) is that component and is not listed twice.
- Limits: a session lists an alias before the checker answers for it, so one the checker finds no props for stays listed with none, where `extract` leaves it out.
