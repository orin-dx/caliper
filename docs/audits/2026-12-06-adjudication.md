# Caliper audits, adjudicated (2026-12-06, checked against origin/main 2a6e90f5)

Two audits are merged here: the codex audit (`docs/audits/2026-12-05-caliper/`, which audited `eb446739`, a local `main` that is **204 commits and about 13,000 changed lines behind** `origin/main`) and the Claude audit (`docs/audits/2026-12-05-*.md` on branch `docs/audit-2026-12-05`). Every codex finding was rechecked on current code. Check method per item: **ran** (executed here on current code), **source** (read on current code), **verifier** (a separate agent ran it, I read the evidence).

## 1. Adjudication

### Codex findings

| ID | Codex | Verdict on current main | How checked | Notes |
| -- | ----- | ----------------------- | ----------- | ----- |
| C1 stale persisted dependency export | High | **Confirmed, P1.** Cache on twice gives `["a"]`; cache off gives `["b"]`. | ran (CLI, release binary) | The default checker masks it (`["b"]`); the structural lane (Vite plugin, `--no-checker`) does not. Cause unchanged by #527: `package_stamp` reads only `package.json` mtime and size (`dependency_types.rs:1850`). Breaks the documented cache on/off equivalence. |
| C2 `.gitignore` edit under watch | Medium | **Confirmed.** Watch keeps `Button`, cold gives none. | ran (`watch`) | Same family as the directory-rename bug in the Claude audit: watch never reconciles membership. |
| C3 `component_in` reads two revisions | Medium, plausible | **Confirmed in source; race not run.** Looks the key up in one loaded revision, then `component(&key)` reloads `current` (`watch.rs:438-452`). | source | Treat as low-medium. A ten-line fix. |
| C4 explicit `tsconfig_path` not watched | Medium | **Confirmed (predicate).** `is_resolution_config` checks name and ancestry only. | ran + source | Full stale-output case not run. |
| SEM-01 warm checker keeps old compiler options | High | **Confirmed, P1.** Session `["before"]`, fresh `["after"]` after a `paths` change. | ran (codex's test, current code) | Matters most for Storybook's long-lived sessions. |
| SEM-02 ambient project roots missing | Medium | **Confirmed.** Checker returns no component; fallback reason `props type is any, unknown, generic or a union`. | ran | Merged output can still be right through the fallback. |
| CLI-01 watch exits 0 after failing to write | Medium | **Confirmed.** | ran | |
| CLI-02 quiet check hides the error | Low | **Confirmed.** `--quiet check --src missing` exits 2, prints nothing. | ran | The Claude audit found the same for `extract --quiet`. |
| CLI-03 inspect hides the parse error | Low | **Confirmed.** Exit 2, 0 stderr bytes. | ran | |
| CLI-04 duration omits the checker | Low | **Confirmed.** Reported 3 ms against 21 ms wall on a tiny project. | ran | |
| INT-01 Vite closes the session at startup | High | **Confirmed; severity overstated.** `create, initialize, close` after `createServer`. | verifier (real Vite 8.3.4) | `server.close()` already closes via `buildEnd`, so the returned function is redundant. Native outcome is a race (`spawn_blocking`): wasted or duplicated cold work, or a `transform` that throws. Unit test at `plugin.test.ts:168-178` encodes the wrong contract. Rate P1-P2, not "high" without a native run. |
| INT-02 `./src`, `.` break HMR and injection | Medium | **Confirmed.** `src` works; `./src`, `.`, `src/../src` fail. | verifier | Storybook already uses `resolve`. |
| INT-03 display label used as a binding | Medium | **Confirmed; fix is not JS-only.** | verifier | The binding name never reaches TypeScript; needs one optional wire field. |
| INT-04 Storybook matches an unrelated Button | Medium | **Confirmed; one sibling was misidentified.** | verifier | The default-import fallback is not a guess; the missed sibling is `keyOfMember` (same cause). |
| INT-05 delta cannot carry enums | Medium | **Confirmed.** `IncrementalUpdate` has no enums. | ran + source | The vite-plugin README claim about the virtual module is true; the comment in `update.ts` is wrong. |
| INT-06 `__proto__` lost | Low | **Confirmed.** | verifier | Real, not a security issue. |
| REL-001 Windows-era recovery | Medium | **Understated: it was live.** Every release run since 2026-11-17 failed on the 0.9.0 release commit; I also found 0.11.0 missing three tags. | ran (`callisto release pending`, 0.22.0 verified) | Fix is PR #533, plus three tags awaiting your approval. |
| REL-002 archive bytes differ | Medium | **Confirmed.** Same bytes, two mtimes, two SHA256s. | ran | Only matters on whole-run reruns. |
| REL-003 Windows leftovers | Low | **Confirmed.** `packages/cli/package.json:29`; "five CLI binaries" in `CONTRIBUTING.md:128`. | source | |
| REL-004/005/006 loader and wrapper | Low | **Confirmed** by reading: unconditional "delete package-lock" advice; the CLI help names `build:napi`; a signalled child becomes exit 1. | source | |
| Performance concerns | n/a | **Unmeasured**, as codex says. | none | Not re-measured. |

### Wrong, outdated or missing in the codex audit

- **Outdated base.** `eb446739` is a stale local `main`; line numbers in `dependency_types.rs` and `revision.rs` moved with #527. All reproductions still hold. Run `git pull` in `/Users/gabe/Projects/caliper` before anyone works from that checkout.
- **Missed entirely** (Claude audit, mostly checked by me):
  - With the checker on, large style-system types are shipped whole: Chakra's Storybook-shaped output is 101 MiB against 2 MiB without it, and `Float` is 17.8 MiB.
  - A recursive generic hangs extraction in both lanes.
  - 14 of 18 components typed with `import('./t').P`, `M['inner']`, `typeof x` and similar are silently dropped.
  - A distributive conditional loses a branch's props; overloads produce a duplicate component; `static defaultProps` is ignored.
  - `watch` stays stale after a directory rename.
  - `extract --src nope --out keep.json` replaces good output with an empty document.
  - The release pipeline was broken for 18 days with no alert.
  - `docgen.config.ts` needs an undeclared `tsx`.
- **Codex found, Claude missed:** C1, C2, C3, C4, SEM-01, SEM-02, INT-01 to INT-06, CLI-01, CLI-04, REL-002 and the target-contract drift.

## 2. Recurring problems (both audits)

1. **Freshness by heuristic.** Persisted dependency answers (package.json stamp), watch classification (a filename allow-list, source-directory ancestry), the warm checker (options never reloaded) and directory or ignore-file events each decide "has this changed" differently: C1, C2, C4, SEM-01, directory rename.
2. **Identity by label.** A display name becomes a JavaScript binding (INT-03), a project-wide lookup key (INT-04, `keyOfMember`), a bare output key re-looked-up across revisions (C3), a path string compared without normalization (INT-02), and a duplicate component key (overloads).
3. **Silent loss.** A component with an unmodelled annotation form is dropped with an info line; errors vanish under `--quiet` and in `inspect`; a failed run overwrites good output; a failed watch write exits 0; a broken release alerts nobody. The shared rule: every skip or failure produces output a user sees, and extraction success is not delivery success.
4. **No output budget.** The checker's size bound was set to stop a 42 GB run, not to keep output usable; types are not interned like props.
5. **Over-built machinery.** The degraded-read subsystem from #527 (ledger 877 lines, 58 + 33 + 20 `cfg(test)` sites, +7,854 crate lines) tracks reads that a taint plus a deadline would cover. The checker lane already does it the simple way (`semantic_hook.rs`).
6. **Contracts without owners.** Session lifetime (live versus auto-create), the delta's scope, the current target list versus the recovery floor, and `docs/releasing.md` versus the workflow.

**Where the audits disagree.** Codex recommends "a record of consumed inputs"; the Claude audit recommends deleting #527's input ledger. Resolution: they address different problems. #527 tracked failed reads at fine grain, which a taint covers. Codex's stale-input bugs need individual conservative rules (below). A general consumed-inputs record would rebuild the ledger. Do not build one.

## 3. Remediation plan: small batches, smallest fix, how to prove it

Each batch is its own PR with failing tests first.

| # | Batch | Smallest correction | Verification |
| - | ----- | ------------------- | ------------ |
| 0 | Release recovery (in flight) | PR #533; push three 0.11.0 tags; in the same PR update `docs/releasing.md` (cutoff, "five" to four), `CONTRIBUTING.md:128`, delete `packages/cli/package.json:29` | `callisto release pending` returns empty; next push to main refreshes #497 |
| 1 | Output budget | One rule at the merge: a large checker type keeps the written name when one exists; keep literal unions up to a limit; no object expansion past depth 1 or 2 | The five corpora: bytes per component, Chakra `Float` under 100 KiB, unchanged literal-union controls, instructions and RSS before and after |
| 2 | Vite lifecycle and paths | Delete the returned function and its unit test; `path.resolve(root, dir)` for `srcDirs`; embed JSON with `JSON.parse(JSON.stringify(text))` | Unit tests through real Vite `createServer` (session alive after create, closed once after `server.close()`), `./src`/`.` through `hotUpdate`, a `__proto__` prop through load and transform |
| 3 | Freshness | SEM-01: clear the compiler options with the snapshot on a config change. C4: add `options.tsconfig_path` to `is_resolution_config`. C2 and directory events: an ignore-file edit, a directory event or a vanished path triggers the existing full rebuild. C1: the persisted index also stamps the files its routing read, or persists no export routing | Extend `session_equals_cold` with edit kinds: rename a directory, edit `.gitignore`, edit a dependency barrel, change tsconfig `paths`; cache on versus off equality |
| 4 | Silent loss in extraction | Separate PRs: a per-component node budget with a diagnostic (hang); a passthrough alias for `import()`, indexed access, `typeof` and mapped annotations (`extractor/mod.rs`); one component per overload implementation; distribute roots in the props chain; read `static defaultProps` | One failing fixture each from the Claude audit's repro projects; extraction of each must finish and show exact props |
| 5 | CLI outcomes | Print error diagnostics always (quiet filters only non-errors); `inspect` prints them; a missing `--src` is a hard error before any write; a watch write failure sets the exit code; time the whole run or rename the field | Process tests on stderr, exit code and file contents |
| 6 | Identity at adapters | INT-04 and `keyOfMember`: fallback only for files under `srcDirs` and not in `node_modules`; INT-03: one optional `localName` wire field, skip injection where absent; C3: look up and answer from one captured revision | Storybook session unit test with external and local `Button`; a transform test with an unrelated same-named local; a same-name insertion during `component_in` |
| 7 | Contracts | INT-05: fix the comment, or add changed enums to the delta; SEM-02: add tsconfig's declaration files to the checker roots, with a size cap | A replay test against a fresh output; the ambient case in batch and on-demand tests |
| 8 | Release and DX | One `if: failure()` job that opens an issue; declare `tsx` or let Node strip types; fix `docs/releasing.md`; normalize archive metadata; platform-aware loader messages | A dry run of the failure job; a clean-install smoke test |
| 9 | Simplification | Replace the #527 ledger with a taint and deadline map; delete test-only modes and uncalled `WatchSession` methods | The existing models, `session_equals_cold` and `lazy_parity` as the acceptance bar |

Order: 0, then 1 and 2 (largest user impact, smallest changes), 3, 5, 4a and 4b, 6, 7, 8, 9. Batch 1 comes before any further performance work because it should change memory and warm-run cost.

## 4. Not verified

- Native behaviour of INT-01 (the startup race), INT-05 execution, and Storybook end to end: nothing ran against a built native addon.
- C3's race and C4's stale-output case (the predicate was run).
- Whether batch 1's rule keeps what Storybook controls need (needs a design check and a corpus run).
- The size of the batch 9 deletion (an auditor's estimate from reading).
- All performance claims except the output sizes, memory and instruction counts in the performance audit; no wall-clock figures (load was 48 to 115 during that audit).
- The hosted release workflow; the full test suites and `just ci`; Windows and Linux.
- The #527 test line count (counts of ledger lines and test seams were checked).
