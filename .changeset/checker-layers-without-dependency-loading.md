---
cargo/caliper-docgen-core: minor
cargo/caliper-docgen: patch
cargo/caliper-docgen-napi: patch
npm/caliper-docgen: patch
npm/caliper-docgen-napi: patch
---

**Without dependency loading (now every run), a dependency's large DOM, ARIA and style-system sources collapse into inherited layers again.** Before, the checker's props from such a source were all listed one by one, so one component could list hundreds of props. On gate-large, output without dependency loading (`--thin-fallback` then) went from 517,560 listed props and no layer members to 88,397 props and 429,163 layer members; the default output is 80,928 and 469,897.

- Why it matters: output without dependency loading is close to the default's size again, and a dependency's style props no longer bury the component's own.
- A source reached through a mapped type over all of its keys collapses too, so Chakra's `Conditions` becomes a layer instead of hundreds of listed props.
- Without dependency loading, a mapped type over a generated key table (`{ [K in keyof Conditions]?: V }` over 130 required selectors of one type) collapses into a layer, under the 200 members a style system needs to collapse. The checker's answer says which sources a props type copies that way (`SemanticComponent::generated`), by the rule the structural pass uses (`generated_keys`).
- Without dependency loading, a member of a collapsed source that the component's body reads stays a typed prop, as it does for the sources the structural pass reads, so `Conditions`' `_hover` is listed when the body uses it.
- Without dependency loading, a component's React element layer (`div`, `button`) is laid out from the checker's answer: the keys the props type omits, and the `@types/react` attributes it keeps. A component whose props type the structural pass cannot follow (`ComponentProps<typeof X>`) gets the layer it lacked, and one that a library's alias named (`HTMLChakraProps`) gets its omitted keys and the attributes it really holds.
- Without dependency loading, a component that is an alias of an imported component (`const HiddenInput = ArkCheckbox.HiddenInput`) or the result of a factory call is listed once the checker gives it props, as a loading run listed it, and left out when the checker gives none. The checker also lists the ones the structural pass reads nothing of (`Span = chakra('span')`, a context alias), which a loading run omitted. The extract command, `watch`, the Vite plugin and the Storybook addon do this; `check` and `inspect` still omit them.
- A layer under React's `PropsWithoutRef` (`ComponentPropsWithoutRef<'div'>`, or a library's `HTMLChakraProps<'div'>` over it) is named `ComponentPropsWithoutRef`, as a loading run named it.
- Without dependency loading, a collapsed layer of a source in the project (Chakra's own `SystemProperties`) records the keys the `Omit`s on the way to it remove (`asChild`, `variant`), the innermost `Omit`'s first, as a loading run did. A dependency's layer, and a generated key set's, has none.
- The keys of an `Omit<Source, keyof Props>` on the way to such a layer leave out the attributes of the component's element (`className`, `onClick`), as the default reads `keyof Props` as the props it lists.
- Limits: a layer the checker adds is named as the checker names the type (`DetailedHTMLProps`), not as the source writes it (`React.HTMLAttributes`), its omitted keys are in the checker's order and expand a `keyof`, and a props type that names several elements keeps the structural members.

**Rust API:** `CollapseContext` no longer has `load_dependencies`: whether a source is a dependency's is read from its file's path, and it gains `generated_keys`. `SemanticComponent` gains `generated`, `omits` (`SourceOmits`) and `react` (`ReactFacts`, `ReactLayerFact`), `LayerFacts` (so `Layering`) carries the props the body reads, `Layering::kept` takes each prop's declarations and the answer's `generated` sources (`KeptProp`), and `COLLAPSE_THRESHOLD`, `LARGE_API_SOURCE` and `generated_keys` are public. `ReactLayerFact` gains `without_ref`, `CollapseContext` gains `undecided`, and `pipeline::keeps_undecided` says whether `extract_with_early_roots` keeps the aliases for the checker: a caller that uses it must merge the checker's answer with a `CollapseContext` of the run.
