# Performance

How fast Caliper is and what it costs is recorded in `docs/measurement.md`: a weekly run on five pinned corpora, and `just bench` for a change that touches the resolver. Both run the default, the checker (ADR 0026 S8); the figures below are the structural resolver's (`--no-checker`), measured before that and by hand, and the checker's cost is in `docs/gate-measurements.md` ("The checker is the default") and, once recorded, in the weekly. The criterion benches (`cargo bench -p caliper-docgen-core`) and `docs/benchmarks.md` cover single fixtures. This page keeps the measurements that explain where the time goes.

The per-pull-request scorecard that used to enforce these numbers is gone. It caught one real regression (Mantine 38% and Chakra 47% slower after a batch of 20 resolver pull requests merged on 2026-10-26, found by the weekly run), and its gates failed on runner noise and on bases that had moved. The figures below came from it and are history, not limits.

## No dependency loading (ADR 0029), 2027-01-01

What a user gets by default since ADR 0029: the checker, and no dependency declarations loaded by caliper's own pass.

`extract --json --quiet --no-cache --src src`, release builds of origin/main 415fd298 and this change, two runs each, `/usr/bin/time -l`, load average 36 to 52 (shared machine; counts, not wall time): gate-large (938 components) peak RSS 664 and 661 MiB to 598 and 605 MiB, instructions 61.1 and 60.7 G to 55.6 and 56.0 G; Chakra `packages/react` (629 components on main, 676 here) 966 and 963 MiB to 603 and 603 MiB, 86.3 and 86.4 G to 50.4 and 50.4 G. Each side's two outputs were identical, apart from gate-large's `GateEdited`, the file a concurrent gate run was editing. Chakra's peak RSS falls by 37%: the checker stops reading an object's properties once it is past the size budget, which had cost one provider's `Partial<ColorSwatchProps>` about 490 MiB. Listed props on gate-large fall from 81,027 to 9,773 and layer members rise from 470,180 to 719,236: 71,576 props moved from the listing into the checker's layers.

## Results with the checker and dependencies, 2026-11-23

What a user got by default until ADR 0029: the checker and `--load-dependencies` on. The 15 to 39 times of the 2026-10-22 table below is the structural resolver alone; with the checker the edge over react-docgen-typescript (RDT) is 2 to 9 times cold and 6 to 30 times on a second run.

Method: `scripts/weekly.py` (no `--oracle`) on main at `f00cbdc4`, five runs per corpus, Apple Silicon laptop, macOS, load average 8 to 12. Cold is one whole process; second run is the same command with the cache warm. RDT is the same run through `withCustomConfig`.

| Corpus   | Caliper cold | Caliper second run |    RDT | Cold vs RDT | Second run vs RDT | Peak RSS, Caliper / RDT |
| -------- | -----------: | -----------------: | -----: | ----------: | ----------------: | ----------------------: |
| mantine  |       0.82 s |             0.32 s | 1.88 s |        2.3× |              5.8× |           645 / 583 MiB |
| chakra   |       2.92 s |             0.94 s | 26.5 s |        9.1× |               28× |       1,077 / 2,865 MiB |
| shadcn   |       1.39 s |             0.67 s |  5.0 s |        3.6× |              7.4× |         715 / 1,612 MiB |
| antd     |       0.77 s |             0.10 s | 3.05 s |        4.0× |               30× |         367 / 1,070 MiB |
| spectrum |       0.59 s |             0.27 s | 2.69 s |        4.5× |              9.9× |           456 / 876 MiB |

Caliper's peak memory is below RDT's on four corpora and above it on Mantine.

Since 2026-11-19 the cold runs fell by the whole-program diagnostics fix (`getSemanticDiagnostics` was sent `file`, which tsrs ignores, so every cold run type-checked the whole program: 12 to 76% wall time), by fewer and deduplicated checker requests, and by one conversion of an identical type instead of several in parallel.

### Where the CPU goes, 2026-11-23

A cold run makes about 40 threads: two rayon pools of 18 (Caliper's and tsrs's own `worker_pool()`, which tsrs sizes only from `RAYON_NUM_THREADS`), four tokio converter threads, two checker threads and main. `sample` at 1 ms on shadcn (load 3.7): about 37% of on-CPU samples are file-system syscalls, which is why system time is about 35% of CPU (user 3.5 s, sys 2.2 s). The largest items are tsrs's `realpath` (an `lstat` per path component), `read_file` and `file_exists`; Caliper's own dependency loader and `resolve_package_types_file` account for about 260 samples. Rayon idle spinning is about 4% on a quiet machine and about 30% at load 32.

Variants, five interleaved runs on a quiet machine (output byte-identical in every one):

| Variant | Wall | CPU | Peak RSS |
| --- | --- | --- | --- |
| `RAYON_NUM_THREADS=4` (both pools) | -2% to +12%, Chakra +7% (+23% at 2 threads) | -20% to -39% | -5% to -16% |
| tsrs pool at 4, Caliper's unchanged | unchanged | -4% to -30% | 0 to -5% |
| Caliper's pool at 4, tsrs's unchanged | +5% to +9% on four corpora | -6% to -15% | -5% to -10% |
| One checker program (`CHECKER_PROGRAMS = 1`) | -2% to +20% (Mantine +20%) | -13% to -21% | -2% to -5% |
| Two converter threads | -9% to +19% | -7% to 0% | unchanged |

A thread cap costs wall time and the addon's session start (`startMs` 63 to 67 ms became 89 to 91 ms with Caliper's pool at 4), so it is not applied. The cap that costs nothing is on tsrs's pool, which needs a setting from tsrs.

## Size model

Extraction time fits t ≈ 6.4 ms + 0.13 ms/kLOC + 3.8 ms/kprop (props summed over components). It is a sizing guide, reported by the old scorecard as "Model ms", never a gate: a fixed cost that varies by machine dominates small corpora, so per-corpus residuals vary too much to gate on. On the run below the model is within 2× of the measured extract time on every corpus (0.45× for mantine to 1.6× for chakra).

## Results, 2026-10-22

Apple Silicon laptop, macOS, load average 8 to 12, 10 runs per corpus, branch `ci/size-normalized-gates`.

| Corpus | kLOC | Components | Props | Unresolved | Wall ms | Extract ms | Peak RSS MB | Model ms | RDT ms | vs RDT |
| --- | --: | --: | --: | --: | --: | --: | --: | --: | --: | --: |
| mantine | 79.6 | 355 | 19,763 | 146 | 63.6 | 41.5 | 153 | 92 | 1,263 | 20× |
| chakra | 40.8 | 600 | 560 | 403 | 33.6 | 23.0 | 66 | 14 | 1,321 | 39× |
| shadcn | 489.6 | 2,140 | 1,615 | 1,526 | 80.1 | 64.0 | 104 | 76 | 1,906 | 24× |
| antd | 172.4 | 365 | 3,514 | 316 | 61.3 | 48.0 | 87 | 42 | 1,014 | 17× |
| spectrum | 256.6 | 1,482 | 7,031 | 1,901 | 80.9 | 60.0 | 116 | 66 | 1,787 | 22× |

Scaling: one copy of mantine 26 ms, two copies 46 ms (1.77×).

RDT's component and prop counts are not comparable with Caliper's here: without dependencies it reports every exported function and expands what it can of `@types/react`. Precision is in `docs/precision.md`; recall and agreement with RDT on installed repos are recorded weekly (`docs/measurement.md`).

## Dependency loading against RDT, 2026-10-23

Whether `--load-dependencies` can become the default (ADR 0010). The five repos with their dependencies installed, RDT run on the same component files through each repo's sources (`skipLibCheck`, dependencies resolvable), Caliper in RDT's format with `--html-attributes full`. The 20 fixture libraries can't answer this: they are single copied files with no installed packages.

| Corpus | RDT props Caliper reports, off → on | Unresolved warnings, off → on | Shared props whose type text changed: agree → disagree / disagree → agree | Wall ms, off → on | Peak RSS MiB, off → on |
| --- | --- | --- | --- | --- | --- |
| mantine | 21.8% → 21.8% | 16 → 12 | 1 / 0 | 52 → 56 | 105 → 108 |
| chakra | 0.1% → 62.4% | 325 → 27 | 0 / 0 | 43 → 497 | 82 → 1,341 |
| shadcn | 0.2% → 4.5% | 829 → 265 | 6 / 2 | 67 → 104 | 104 → 176 |
| antd | 59.2% → 72.3% | 116 → 53 | 4 / 1 | 61 → 70 | 110 → 126 |
| spectrum | 97.1% → 97.1% | 174 → 166 | 0 / 0 | 116 → 121 | 191 → 215 |

- **Accuracy passes.** Coverage of RDT's props rises and unresolved names fall; of about 59,000 props both modes report, 11 stop matching RDT's text. All 11 are a named object or union type from a package that now prints expanded (`{ type: "file"; … }` for `FileUIPart`), which is how a project-declared object alias already prints (#104); RDT prints the name.
- **Fixed in #136: 497 ms and 1.3 GB became 255 ms and 0.3 GB.** Most of the cost was `keyof` walks resolving every member's type when only the names are read, and memo replays copying each recording's diagnostics into every component.
- **Chakra's peak memory with dependencies, by change** (`/usr/bin/time -l`, default threads): 367 MiB before the literal-type work, 494 MiB after member reads through csstype's `Fallback<T>` (#144), 388 MiB once an alias's arguments are resolved once and equal props are shared. Peak memory scales with threads (248 MiB on one thread, 388 on 18) because each thread holds the types it is building; measure memory before and after any change that evaluates more types, not only time.
- **Chakra's cost blocks the default.** Loaded dependencies let each of Chakra's 600 components reach its own ~705-prop style system: 398,000 props, 497 ms and 1.3 GB (RDT: 637,000 props, 27 s, 2.7 GB). `--collapse-inherited-props all` cuts that to 5,515 props but still 281 ms and 835 MiB, so most of the cost is not the listed props.

RDT (`withCustomConfig`, `shouldExtractLiteralValuesFromEnum`, `shouldRemoveUndefinedFromOptional`) took 1.6 to 27 s and 0.6 to 2.7 GB per repo. The harness that ran this is not in the repository; `scripts/weekly.py` records the same comparison.

## Storybook addon request path, 2026-10-24

Where the addon's time went, and what changed. Method: the `caliper-never` variant of the parity measurement (`docs/storybook-parity.md`), which answers every component, with the previous build and its binding before, interleaved with after, best of 3, Apple silicon. Peak RSS is the child process's.

| Corpus, story set                 | Metric           | Before     | After      |
| --------------------------------- | ---------------- | ---------- | ---------- |
| Spectrum, 129 real stories        | total            | 2.17 s     | 0.63 s     |
|                                   | median per story | 15 ms      | 4 ms       |
|                                   | first request    | 200 ms     | 150 ms     |
|                                   | peak RSS         | 354 MB     | 322 MB     |
| Spectrum, 90 sampled              | total            | 1.67 s     | 0.42 s     |
| shadcn, sampled                   | total / median   | 641 / 5 ms | 335 / 2 ms |
| antd, sampled                     | total / median   | 421 / 4 ms | 273 / 2 ms |
| Mantine, sampled                  | total / median   | 164 / 6 ms | 134 / 2 ms |
| Chakra with dependencies, sampled | total            | 1.16 s     | 0.80 s     |
|                                   | first request    | 527 ms     | 342 ms     |
|                                   | peak RSS         | 828 MB     | 681 MB     |

What the profile found:

- **The per-request file sweep was the cost.** `fresh()` listed every directory and stat'ed every source file from JavaScript on each story request (16–22 ms on Spectrum), and again for each subcomponent. The session now does one native check per story (`ensureFresh`), stat calls in parallel: 3–5 ms on Spectrum. `look at the files` is still the largest per-story cost on a large project.
- **Session start parsed every prop.** `initializeSession` returned all components' props as JSON for JavaScript to read two fields from: 25 MB and about 120 ms of `JSON.parse` for Chakra with dependencies. `initializeSessionIndex` returns the file, name and diagnostics only.
- **Allocation.** `mimalloc` in the binding cuts session start by 15–30% (Chakra with dependencies 441–561 ms → 312–391 ms) and Chakra's peak by 9%. On small projects the peak is 20–30 MB higher.
- **Left to the resolver.** On Chakra with dependencies the time is in resolution: the largest self-time entries are `StateReads::append` (dependency read tracking), `ParsedProp` map building (773 props per component) and memcpy. Sampled with `sample(1)`; not changed here.
- **Not a cost:** `keyOf` and `degradedBy` (microseconds, now indexed), `docgenInfo` (0.05–0.1 ms per component, 2–3 ms on Chakra's 358 KB documents), the JavaScript side of a story (about 4 ms of CPU, the rest is waiting on native work).

## Lazy sessions, 2026-10-24

`WatchSession::lazy` (ADR 0016) against `WatchSession::new(..).initialize()` on the corpora above, with `load_dependencies` and full HTML attributes (the richest answer). `cargo run --release -p caliper-docgen-core --example lazy_bench` runs one scenario per process; 50 components are chosen by a fixed seed. Apple Silicon laptop, parse cache and dependency index warm, best of 5 interleaved runs (spectrum: best of 3 to 5 before merging main, so a range).

| Corpus | Components | Batch start | Lazy start | 1 component | 10 | 50, one at a time | 50 at once | Batch peak | Lazy peak after 50 |
| --- | --: | --: | --: | --: | --: | --: | --: | --: | --: |
| mantine | 344 | 68 ms | 40 ms | 52 ms | 67 ms | 81 ms | 68 ms | 108 MiB | 89 MiB |
| chakra | 609 | 352 ms | 45 ms | 172 ms | 249 ms | 566 ms | 310 ms | 532 MiB | 137 MiB |
| shadcn | 1,892 | 111 ms | 67 ms | 67 ms | 128 ms | 353 ms | 96 ms | 162 MiB | 134 MiB |
| antd | 248 | 71 ms | 60 ms | 66 ms | 114 ms | 213 ms | 141 ms | 119 MiB | 119 MiB |
| spectrum | 1,356 | 102 to 145 ms | 66 to 110 ms | 66 to 110 ms | 179 to 230 ms | 375 to 465 ms | not run | 135 to 178 MiB | 122 to 144 MiB |

Times are time from process start to the last answer (start plus requests); peak is the process's peak RSS (`/usr/bin/time -l`). Without dependencies and with curated attributes, lazy start is 28 to 85 ms against 39 to 107 ms for batch, peak memory is 50 to 114 MiB against 69 to 146 MiB, and 50 components cost 3 to 25 ms.

Every answer the example returned matched the batch run's for the same key (a hash of the full entries and diagnostics), serially and at once. `crates/core/tests/lazy_parity.rs` checks every component of the fixtures and of the five corpora, both settings, at once and one at a time in forward and reverse order.

The earlier lazy-session measurements did not cover Spectrum with both options on after merging main or the NAPI binding (the example calls the Rust API the binding wraps). The whole-project runs below cover more than 50 components.

## Chained lazy dependency layers, 2026-10-25

On the five installed parity corpora, `lazy_bench` with dependency loading and full HTML attributes, best of three runs per scenario. `random50` asks 50 seeded components one at a time; `all` asks every listed component in key order. Peak RSS is per process. The comparison uses the same build with the whole-demand threshold at three or 48 growths; this change sets the threshold to three (design in `docs/architecture/pipeline-orchestration.md`, "Demand-driven dependencies").

| Corpus   | 50 requests: 3 → 48 growths | Peak MB: 3 → 48 | All requests: 3 → 48 | Peak MB: 3 → 48 |
| -------- | --------------------------: | --------------: | -------------------: | --------------: |
| Mantine  |                  30 → 27 ms |         68 → 67 |         163 → 170 ms |         88 → 84 |
| Chakra   |                234 → 271 ms |       107 → 105 |     2,117 → 2,384 ms |       317 → 317 |
| shadcn   |                  52 → 72 ms |        144 → 94 |         213 → 272 ms |       159 → 159 |
| antd     |                  18 → 46 ms |         71 → 73 |          56 → 126 ms |         81 → 84 |
| Spectrum |                  20 → 47 ms |        102 → 90 |         162 → 222 ms |       134 → 134 |

All ten output digests match across thresholds and the pre-chain build. The three-growth chain is also faster than the pre-chain three-growth build on 50 requests for all five corpora: 42 → 30 ms on Mantine, 313 → 234 on Chakra, 61 → 52 on shadcn, 23 → 18 on antd, and 27 → 20 on Spectrum. A file first parsed as a re-export stub must be indexed when later claimed; without that step, 28 shadcn components lost props in the whole-project run. The regression test and forward-order corpus parity check cover it.

## Default changes

Two defaults flipped after measurement. Both tables are history, not limits; ADR 0029 removed dependency loading altogether.

### Dependency loading on, 2026-10-25

`PipelineOptions::load_dependencies` defaults to `true` (the CLI, the config file, the Vite plugin, the NAPI binding and the addon; the addon already did). `--no-load-dependencies` turns it off, `--load-dependencies` still means the default, and a project with no packages installed loads nothing either way. It was off while Chakra took 497 ms and 1.3 GB with it on, against 43 ms and 82 MiB without; memo replay, `keyof` name walks, interned keys and a parallel lib parse (#136, #175, #177, #178, #182) took that to about 220 ms and 330 MiB. Five parity corpora, `extract --json`, best of 7, interleaved, on a laptop shared with other jobs (about ±10 ms), off → on:

| Corpus   |  Wall ms | Peak RSS MiB |           Props | Unresolved warnings |
| -------- | -------: | -----------: | --------------: | ------------------: |
| mantine  |  50 → 60 |    112 → 128 | 19,834 → 19,834 |             14 → 10 |
| chakra   | 50 → 220 |    101 → 330 |   592 → 479,235 |             315 → 0 |
| shadcn   |  50 → 90 |    101 → 225 |   1,543 → 8,131 |           816 → 190 |
| antd     |  40 → 50 |     95 → 114 |   3,349 → 3,856 |              76 → 8 |
| spectrum |  70 → 90 |    136 → 161 | 32,585 → 32,587 |              13 → 5 |

Output is exact: the new default is byte-identical to the previous build's `--load-dependencies` output, and `--no-load-dependencies` to the previous default. Share of react-docgen-typescript's props reported, off → on (the 0.4.0 baseline, since removed): Chakra 0.1% → 98.6%, shadcn 6.4% → 39.5%, antd 71.8% → 80.3%, Mantine and Spectrum 99.7% both. The cost lands on a few projects: Chakra is 4.4× slower and holds 3.3× the memory, shadcn takes 40 ms and 124 MiB more, the others 10 to 20 ms and 16 to 25 MiB. A CI job that needs the old speed passes `--no-load-dependencies`.

### Every HTML attribute listed, 2026-10-26

`PipelineOptions::html_attributes` defaults to `full` (the reasons are in `docs/rdt-coverage.md`, HtmlAttributeMode). Five parity corpora with dependencies loaded, canonical JSON, no cache, median of 11 (wall) and 21 (CPU, peak RSS), old default (`curated` at 338d1ddc) → new default:

| Corpus   |   Wall ms |       CPU s | Peak RSS MiB |     JSON MB |
| -------- | --------: | ----------: | -----------: | ----------: |
| antd     |   56 → 62 | 0.33 → 0.37 |    130 → 151 |   3.6 → 6.3 |
| chakra   | 424 → 470 | 3.13 → 3.72 |    514 → 577 | 11.1 → 16.7 |
| mantine  | 149 → 164 | 1.05 → 1.21 |    175 → 229 |  8.4 → 14.2 |
| spectrum |   90 → 98 | 0.68 → 0.73 |    171 → 191 |  8.3 → 11.7 |
| shadcn   | 144 → 188 | 1.28 → 1.72 |    220 → 301 |  5.9 → 12.2 |

The default is slower and larger than the old one at that commit: wall time +9 to +31%, peak RSS +12 to +37%, canonical JSON +42 to +105%. Most of the wall time was a lookup bug, fixed in #241 (indexing component lookups by name): shadcn `full` went from 153 to 127 ms, against 124 ms for the old default, with identical output. On the Storybook request path the first story was no slower with `full` than with `none`. Storybook parity (props Storybook lists that the addon lacks, antd / shadcn / Spectrum): 37 / 0 / 1 → 34 / 0 / 1. `ref` on `forwardRef` components written as `React.forwardRef(Inner)` is listed since #244; `PurePanel`'s 33 props, Drawer's own, remain because the declared type does not extend them.

## Release binaries carry no symbol table

`[profile.release]` sets `strip = "symbols"`. The CLI went from 34.9 MB to 28.7 MB (-17.7%) and the napi addon from 32.0 MB to 26.0 MB (-18.7%), measured on macOS arm64 with Rust 1.99.1; the output of `extract --json` is byte-identical apart from `stats`. Panics still print their message and `file:line`, and the panic guards recover as before (`panic` stays `unwind`); what is lost is the function names in a backtrace (`RUST_BACKTRACE=1` prints frames without names).

To profile or read a backtrace, build without the strip: `CARGO_PROFILE_RELEASE_STRIP=none cargo build --release`. `[profile.bench]` inherits the release profile, so `just bench` and `cargo bench` also strip the debug info it asks for; add `CARGO_PROFILE_BENCH_STRIP=none` to profile one.
