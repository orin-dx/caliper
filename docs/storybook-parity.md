# Storybook parity

What the Storybook addon adds to, and costs against, Storybook's own docgen on real repositories: how often the addon hands a component on, what it documents that Storybook doesn't, where the two disagree, and what each costs. The numbers below were measured by hand on the corpora `scripts/corpora.py setup` fetches, installed, and are the record; the measurement is not run in CI or in the weekly. `scripts/weekly.py` times the addon's configuration (`--collapse-inherited-props dependencies`, its default) and compares an expanded record (`none`) against the checker, and `just bench` times the addon's configuration too.

## What is compared

| Side | How it runs |
| --- | --- |
| Storybook's docgen | `@storybook/react`'s own `docgen-worker.js` (react-component-meta), unmodified, called as a middleware. It calls the TypeScript 5/6 compiler API (`createLanguageService`, `createProgram`, `getTypeChecker`), which TypeScript 7.1's root export (only the version) lacks, so its `typescript` is redirected to `apps/oracle`'s `typescript-6` alias, kept for it and RDT alone. |
| The addon | `dist/provider.js`, the real `createDocgenProvider`, with Storybook's `meta.component` resolver and argTypes converter. |

Variants of the addon (recorded before ADR 0029 removed `loadDependencies`; every run now loads no dependency, the `nodeps` rows):

| Variant                | `loadDependencies` | `collapseInheritedProps` | `fallback`                           |
| ---------------------- | ------------------ | ------------------------ | ------------------------------------ |
| `caliper`              | on                 | none                     | degraded (the addon's defaults then) |
| `caliper-nodeps`       | off                | none                     | degraded (what the addon did before) |
| `caliper-curated`      | on                 | dependencies             | degraded                             |
| `caliper-never`        | on                 | none                     | never                                |
| `caliper-nodeps-never` | off                | none                     | never                                |

The `-never` variants answer for every component whatever its diagnostics say. Comparing them shows the information the addon holds; comparing the others shows what the `degraded` rule lets through.

Two story sets per corpus:

- **Real stories**: the corpus's own `*.stories.*` files that name `component:` (Chakra: 1 of 125, Spectrum: 129 of 132; Mantine, shadcn and antd have none).
- **Sampled components**: one generated `export default { component }` story per sampled component (`--sample`), written beside the component and removed afterwards. Components that aren't a named export, or the file's own default export under that name, are skipped: a file whose default export is another component (`Wrapper` in a file that exports `useNotification`) would otherwise be compared against the wrong component.

Per story, both sides' argTypes are reduced to control kind (`type.name`), options, required, type text, default and whether a description exists, then diffed prop by prop. **Extra props** are props only the addon lists. The report also has the session-level fallback rate: components whose extraction carries a warning or error, over all components, without any story.

The report sorts every disagreement in a table of **deliberate** differences and ones **for review**:

- Deliberate: extra props that are DOM, React or ARIA attributes (the addon's `htmlAttributes: 'full'` default, `packages/storybook/src/options.ts`; `HtmlAttributeMode` in `crates/core/src/types/options.rs`), extra props inherited from a library, type text that differs only in quotes, spacing, `undefined` or union order, and Storybook-listed DOM attributes the addon left out on purpose.
- For review: props Storybook lists that aren't DOM attributes, type text that differs beyond formatting, `required` differing, and defaults only Storybook has. Each is listed by story and prop in the Markdown (the first 12) and in full in the JSON (`details`).

The classes are heuristics: a DOM-attribute pattern, and a formatting-only normaliser that doesn't understand every TypeScript printer difference, so the review lists include differences that read the same to a person.

Not measured: Storybook's control inference from argTypes (kind is `type.name`), and runtime behaviour in a real Storybook process (the worker thread, concurrency, caching). Timings include the first request, which starts the session; the TypeScript baseline's include building its program. Storybook with thousands of stories scales differently from these samples.

## Results

### 2026-11-06, main at `c5fbb33e`: should an opaque prop hand the component on?

The `degraded` rule counts warnings and errors. A prop the extractor cannot expand (`keyof typeof x`, `-1 | 0`, an indexed access, a mapped or conditional type) is an `info` diagnostic (`OPAQUE_TYPE`, `INDEXED_ACCESS_OPAQUE`) and does not hand the component on, so Storybook shows the raw type text as an `object` control where its own docgen may show a radio. The question was whether `info`-level opaque diagnostics should count as incomplete. The session of each corpus was run with the addon's defaults at the time (`loadDependencies`, `collapseInheritedProps: 'none'`; it is `'dependencies'` now), and each component's diagnostics read from `sessionComponentAnswers`.

Components the addon would hand on, today (warning or error) and with the rule extended to `info` `OPAQUE_TYPE` or `INDEXED_ACCESS_OPAQUE`:

| Corpus  | Components | Handed on today | Also handed on if opaque counts | Total |
| ------- | ---------- | --------------- | ------------------------------- | ----- |
| Mantine | 351        | 30 (8.5%)       | 262 (74.6%)                     | 83.2% |
| Chakra  | 678        | 0 (0%)          | 614 (90.6%)                     | 90.6% |
| shadcn  | 1914       | 93 (4.9%)       | 1439 (75.2%)                    | 80.0% |
| antd    | 285        | 11 (3.9%)       | 135 (47.4%)                     | 51.2% |

Spectrum is left out: its install here resolves few dependencies (1323 of 1702 components already degrade today, against 37.9% recorded on 2026-10-24).

Both codes cause it. Of the components that would newly be handed on, `INDEXED_ACCESS_OPAQUE` is on 196 (Mantine), 596 (Chakra), 1369 (shadcn) and 57 (antd), and `OPAQUE_TYPE` on 227, 595, 354 and 120. The messages behind them are mostly not the component's own props: React's `DO_NOT_USE_OR_YOU_WILL_BE_FIRED_EXPERIMENTAL_REACT_NODES[keyof ...]` indexed access that every component with DOM attributes carries, mapped types over style props (342,465 on Chakra), and conditional types in Mantine's theme. Leaving those out and counting only standalone `keyof`, unparsable raw types and other indexed accesses still hands on 213 of 351 (Mantine), 577 of 678 (Chakra), 74 of 1914 (shadcn, 3.9%) and 23 of 285 (antd, 8.1%) in addition to today's.

What a hand-off costs, the same sampled components through Storybook's own docgen and the addon (the `caliper` variant, Apple silicon): the first request, which builds Storybook's TypeScript program, takes 0.8 s (Mantine, 6 stories), 2.5 s (antd, 41) and 3.0 s (shadcn, 56), against 92 to 136 ms for the addon's session; the later requests take 1 to 20 ms on either side. Peak RSS is 439 to 1153 MB against 185 to 339 MB. A handed-on component is answered by Storybook's docgen, so the first Storybook load pays that program build as it did before the addon.

Decision: leave the rule as it is. Counting opaque props as incomplete would hand on 51% to 91% of components on four of five corpora, which is the addon doing nothing for most of them, to fix a control on the few props that are opaque. A per-prop answer (keep the addon's props, take Storybook's for the opaque ones) cannot be built in this package: the RDT `docgenInfo` the session returns gives an opaque prop the same shape as any other (its `type.name` is the raw type text) and a diagnostic names no prop, so the addon cannot tell which prop to replace. That needs the extractor to mark the prop, which is a `crates/core` change. Until then an opaque prop keeps the `object` control with its type text in the table.

### 2026-11-02, main at `a9dfed90` (shadcn and antd)

Apple silicon, the corpora of `scripts/corpora.py setup`. Mantine, Chakra and Spectrum are not installed on this machine and are not re-measured: their rows below are from 2026-10-24.

Fallback rate, components the addon would hand on:

| Corpus | Components | nodeps | deps (default) | deps, curated |
| ------ | ---------- | ------ | -------------- | ------------- |
| shadcn | 1895       | 45.8%  | **4.8%** (91)  | 4.6%          |
| antd   | 251        | 32.7%  | **4.0%** (10)  | 4.0%          |

Against Storybook's docgen (`caliper`, sampled components):

| Measure | shadcn (110 stories) | antd (67 stories) |
| --- | --- | --- |
| Stories both document / only the addon / only Storybook | 73 / 32 / 0 | 67 / 0 / 0 |
| Shared props | 338 | 1101 |
| Extra props the addon lists | 14,800 | 3,928 |
| of those, deliberate (DOM, React, ARIA attributes / other inherited) | 14,559 / 241 | 3,731 / 197 |
| Props only Storybook lists | 0 | 1 (Masonry `children`) |
| Same type text / formatting only / differs beyond formatting | 58.3% / 62 / 79 | 68.7% / 88 / 257 |
| `required` differs | 0 | 1 (`Segmented.options`) |
| Default only Storybook has | 17 | 1 (`Modal.width`) |

What this says: **few defects, many deliberate differences.** The 14,795 extras on shadcn are DOM attributes by design (`htmlAttributes: 'none'` takes them to a handful). Of the props Storybook lists, the addon lacks one (antd `Masonry` `children`, from `PropsWithChildren<T>`). The review lists in the JSON hold the rest: `required` on `Segmented.options` (the addon marks it optional, Storybook required), 17 shadcn defaults Storybook reports that the addon doesn't (recharts' `ChartTooltip` ones among them), and type text that differs beyond the normaliser. Read from `details.type`, most of that last group is how the two print a type, not what it is: a `React.` qualifier or not (37 of 79 on shadcn, 82 of 257 on antd), `x?: T` against `x?: T | undefined`, `Array<T>` against `T[]`, and a long type cut short; the rest is for a person to read. The sampled antd stories dropped from 84 to 67 when the generator stopped importing a file's default export under another component's name; before that, 13 of the 14 "missing" antd props were `Wrapper` compared against `useNotification`.

**Why the degraded rate fell from 42.1% / 27.4% to 4.8% / 4.0%.** The earlier numbers are right for their commit: the same measurement against `e31ccb27` (main through #155) gives 42.1% (797 of 1892) for shadcn and 27.4% (68 of 248) for antd, with 13,244 props on shadcn, as recorded below. The rule did not change (a warning or error that affects the component). The extractor did: from then to now the leading reasons on shadcn went from 382 `Cannot find the component … whose props are referenced` and 344 `cannot be used as a component` to 75 and 1, and the `Cannot resolve type … unexpanded named reference` warnings from 197 to 15. Resolver work in that period (Radix and Base UI members, polymorphic factory results, `Pick` and `Record` of React bases, wrapper-call props) is the likely cause; I did not bisect which change removed which warning. The props listed grew from 13,244 to 392,427 at the same time (`htmlAttributes` full and dependencies loaded by default), so the two rates measure different amounts of work.

### 2026-10-24, main through #152 plus the addon options of #155

Superseded for shadcn and antd by the results above, kept for the other corpora and as the record of that commit. Apple silicon. Peak RSS is the child process's.

### Fallback rate: components the addon would hand on

| Corpus   | Components | nodeps | deps (default) | deps, curated |
| -------- | ---------- | ------ | -------------- | ------------- |
| Mantine  | 344        | 70.1%  | 68.6%          | 68.6%         |
| Chakra   | 609        | 55.9%  | **92.1%**      | 92.1%         |
| shadcn   | 1892       | 45.8%  | 42.1%          | 40.6%         |
| antd     | 248        | 42.3%  | 27.4%          | 27.0%         |
| Spectrum | 1647       | 38.4%  | 37.9%          | 37.9%         |

Session init: 47–91 ms without dependencies, 76–490 ms with; peak RSS 128–261 MB without, 157–786 MB with.

- **Loading dependencies lowers the rate except on Chakra**, where it rises from 56% to 92%: Chakra's style props pull csstype in, 557 components hit `Max resolution depth exceeded` and 561 get unresolved-reference warnings, and the session holds 470,957 props (773 per component) against 582 without dependencies. Without them those components answer with almost no props (the 34 sampled Chakra stories it answers miss 39,008 props Storybook lists), so the `degraded` rule is right to hand them on.
- `collapseInheritedProps: 'dependencies'` changes nothing on Chakra, Mantine and Spectrum and trims shadcn (13,244 → 7,682 props).
- The leading reasons are unresolved references to dependency types (Chakra, Spectrum, antd), `cannot be used as a component` and `Cannot find the component whose props are referenced` (shadcn).

### Against Storybook's docgen (sampled components; `caliper` = the defaults)

| Corpus (stories) | Storybook s / MB | caliper s / MB, answered | caliper-never s / MB | Extra props | Props only Storybook lists | Default only Storybook |
| --- | --- | --- | --- | --- | --- | --- |
| Mantine (18) | 1.0 / 462 | 0.2 / 252, 14 | 0.2 / 249 | 0 | 8 in 4 stories | 0 |
| Chakra (102) | 4.0 / 1186 | 0.8 / 787, **10** | 1.3 / 844 | 9 | 993 in 13 | 39 |
| shadcn (112) | 3.3 / 1218 | 0.8 / 323, 68 | 0.8 / 326 | 446 (87 described) | 76 in 21 | 21 |
| antd (83) | 2.8 / 1051 | 0.4 / 238, 43 | 0.5 / 239 | 41 | 129 in 13 | 39 |
| Spectrum (102) | 2.6 / 1384 | 2.3 / 331, 63 | 1.9 / 328 | 1683 (576 described) | 7 in 6 | 48 |
| Spectrum real stories (129) | 1.3 / 686 | 2.8 / 340, 22 | 2.2 / 352 | 6530 (2390 described) | 0 | 0 |

- **Extra information.** What the addon lists and Storybook's docgen doesn't is inherited library props: DOM event handlers (`onPointerMoveCapture`), `aria-*`, Spectrum's style props (`UNSAFE_className`, `marginY`, `zIndex`), `isDisabled`/`isInvalid` from react-aria hooks. 38% of Spectrum's real-story extras and 20% of shadcn's carry a description. Whether that is more help or more noise in a controls panel is a product choice (`htmlAttributes`, `collapseInheritedProps`).
- **Cost.** The addon is 1.2–5× faster on these samples and uses 1.1–4× less memory (Chakra with dependencies is the exception: 844 MB against 1186 MB). The TypeScript baseline's time grows with the programs' size; the addon's first request pays the whole-corpus session.
- **Where the addon is behind.** Defaults Storybook reports and the addon doesn't (39–48 per corpus), 129 props in 13 antd stories, 993 in 13 Chakra stories, control kind differing on 60 of 917 shared antd props, and type text identical on only 60–70% of shared props (formatting included).
- **Reachability.** 20 antd and 114 of 129 real Spectrum stories name a component outside the configured `srcDirs` or a path the session can't match, which counts as handed on. Spectrum needed `starters` added to `srcDirs`.

## Reading the next run

The numbers to watch: the `caliper` degraded rate per corpus (target: below the `-never` gap), `Props only Storybook lists` (target 0), the **for review** rows of the deliberate-against-defect table (each should shrink as defects are fixed, not as the heuristics loosen), and the `caliper` seconds and MB columns for the first request.
