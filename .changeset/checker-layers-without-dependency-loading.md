---
cargo/caliper-docgen-core: minor
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**With `loadDependencies: false`, a dependency's large DOM, ARIA and style-system sources collapse into inherited layers again.** Before, the checker's props from such a source were all listed one by one, so one component could list hundreds of props. On gate-large, `--thin-fallback` output went from 517,560 listed props and no layer members to 88,397 props and 429,163 layer members; the default output is 80,928 and 469,897.

- Why it matters: output without dependency loading is close to the default's size again, and a dependency's style props no longer bury the component's own.
- A source reached through a mapped type over all of its keys collapses too, so Chakra's `Conditions` becomes a layer instead of hundreds of listed props.
- With `loadDependencies: false`, a mapped type over a generated key table (`{ [K in keyof Conditions]?: V }` over 130 required selectors of one type) collapses into a layer, under the 200 members a style system needs to collapse. The checker's answer says which sources a props type copies that way (`SemanticComponent::generated`), by the rule the structural pass uses (`generated_keys`). Output of a run that loads dependencies is unchanged.
- With `loadDependencies: false`, a member of a collapsed source that the component's body reads stays a typed prop, as it does for the sources the structural pass reads, so `Conditions`' `_hover` is listed when the body uses it.
- Limits: React's attribute layers are not yet built when dependencies are not loaded.

**Rust API:** `CollapseContext` no longer has `load_dependencies`: whether a source is a dependency's is read from its file's path, and it gains `generated_keys`. `SemanticComponent` gains `generated`, `LayerFacts` (so `Layering`) carries the props the body reads, `Layering::kept` takes each prop's declarations and the answer's `generated` sources (`KeptProp`), and `COLLAPSE_THRESHOLD`, `LARGE_API_SOURCE` and `generated_keys` are public.
