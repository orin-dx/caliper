---
cargo/caliper-docgen: patch
---

**`extract`, `check` and `inspect` with the checker now read only module-level, non-generic project declarations themselves and leave every other form to the checker.** Output is the same for components the checker answers, and a run uses less memory (Chakra: 613 to 570 MiB peak, 51.0 to 47.9 G instructions).

- A component built by a generic factory (`export const Span = chakra("span")`) is listed with the checker's props, also where another component shares its name.
- A React attribute the component's body reads (`children`, `className`) is a listed prop when only the checker reads its element type.
- A component the checker does not answer (one its module does not export) keeps only the props the thin fallback reads.
- `--no-checker` and `watch`, Vite and Storybook sessions are unchanged.
