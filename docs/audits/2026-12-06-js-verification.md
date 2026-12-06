# Verification of INT-01..INT-06 (integrations.md)

Method: real plugin and storybook session TS stripped with `module.stripTypeScriptTypes` into /tmp/claude-501/audit/js/v/ (plugin/, storybook/), napi replaced by napi-mock.mjs modelling lib.rs (initialize/incremental auto-create; sessionDocgenInfo errors on a missing id). Real Vite 8.3.4 for INT-01. The only built native addon (/Users/gabe/Projects/caliper/packages/napi/oxc_react_docgen_napi.*.node) has the pre-rename name, so I judged it stale and did not use it. No native or Rust execution.

## INT-01: REPRODUCED (severity "high" is overstated)

- `configureServer` returns `() => napi.closeSession(sessionId)` (index.ts:189-192). Real `createServer` (middlewareMode): calls after createServer = `create:1, initialize:1:live, close:1`; the session is dead at startup. Same after 100 ms.
- After that, `sessionDocgenInfo(1,..)` throws `Unknown session 1` (mock of `live_session`, lib.rs:101-106; real code errors the same way, doc comment lib.rs:414). A virtual-module `load` then does `initialize:1:AUTO-CREATE` (lib.rs:344-358), same as `extractFileIncremental` (:303-322) and `initialize_session_index` (:383-393).
- `server.close()` already closes the session: log adds `close:1` through `buildEnd` (not watch build). So the returned function is redundant AND harmful; no teardown is lost by deleting it.
- Race, not a certainty: real `initializeSession` runs in `spawn_blocking`. If its lookup runs before the JS thread's synchronous close, the extraction finishes on an orphan Arc and `transform` (injectDocgenInfo) throws `Unknown session`; if after, it re-creates a live session. I could not run it natively, so "closed in every native run" and "high" are unproven. Wrong either way: a wasted or duplicated cold extraction at best.
- Unit test claim is RIGHT: plugin.test.ts:168-178 ("returns a teardown function that closes the NAPI session") calls the returned function by hand and encodes the wrong contract.
- Auditor's text is accurate on lines/comments (index.ts:166-169, 189).

Smallest fix: delete the returned function and its two comments (index.ts:166-169 clause about "teardown", 189-192); delete the unit test at :168-178. `buildEnd` stays.
Test: real Vite `createServer({configFile:false, server:{middlewareMode:true,watch:null}, plugins:[caliperDocgen(...)]})` with a recording napi double (vi.mock): after `await server.listen`-free create plus one tick, assert `closeSession` not called; `await server.close()`; assert called once with the id.

## INT-02: REPRODUCED

Real plugin, `configResolved({root:'/root',command:'serve'})`, then `hotUpdate` and `transform.handler` for `/root/src/Button.tsx` (incremental applied / keysIn reached):
- `src` true; `src/` true; `/root/src` true
- `./src` false; `.` false; `src/../src` false; `/root/./src` false; `/root/src/..` false
Both hooks gate on `isSrcFile` (index.ts:47-52, :253), so hot update and injection silently stop. `isTrackedFile` still passes for resolution configs only, so tsconfig rebuilds work while source edits do not.
Wrong/overstated: nothing material. Their Windows-separator case is not testable on POSIX (I did not reproduce it).
Sibling: Storybook already does it right: provider.ts:37 `resolve(cwd, dir)` and session.ts/lookups.ts `resolve(path)` everywhere. The Rust binding is canonical: `is_resolution_config` canonicalizes both sides (watch.rs:549-556). Remaining gap in the plugin: symlinked srcDirs (Vite ids are realpaths) still mismatch after any lexical fix.
Smallest fix: `resolvedSrcDirs = options.srcDirs.map((dir) => toPosix(resolve(root, dir)))` with `node:path`; delete `isAbsolute` (paths.ts, its only caller) and the manual trailing-slash code. Test: unit test through hotUpdate with `srcDirs: ['./src']` asserting `extractFileIncremental` is called for `/root/src/Button.tsx` (the parameterised list above).

## INT-03: REPRODUCED, but the fix is not JS-only

`docgenAssignments` emits `try { PublicButton.__docgenInfo = {...} } catch {}`. Evaluated next to `function InternalButton`: attached to the real component `false`; with an unrelated local `function PublicButton` present: real `false`, unrelated `true`. `export { _Card as Card }` shape: `false`. Extractor renames confirmed (extractor/mod.rs:656-690).
Correction to the auditor: the binding name does not reach TS. Rust keeps `mapping.local_name` only for the export-alias rename and drops the original binding on the displayName rename; `ComponentEntry`/`ComponentExport` (napi index.d.ts) have no local name. `REACHABLE_NAME` cannot be fixed on the JS side.
Smallest fix: put the declaring binding name on the entry/wire (one optional field, e.g. `localName`) and inject through it; where it is absent (anonymous default, member paths) skip injection rather than guess. Test: transform a module with `InternalButton.displayName='PublicButton'` plus an unrelated `PublicButton`, evaluate the output, assert the docs sit on InternalButton only.

## INT-04: REPRODUCED

`keyOf` (session.ts:209-213): a path absent from `byFile` falls to `only(byName.get(exportName))`. Session with one local component displayName `Button`: `resolveExport('/project/node_modules/@ui/button/dist/index.js','Button')` and `('/project/src/Helpers.ts','Button')` both return `Local`. Provider `locate` (provider.ts:118-124) passes the story's resolved import file straight in. The existing test (session.test.ts:56-64) blesses the barrel case only.
Overstated: their "sibling" default-import fallback (session.ts:219-223) is NOT a guess for absent files: it only searches `byFile.get(path)`; I got `undefined` for an absent file.
MISSED sibling with the same cause: `keyOfMember` (:227-237) matches `Name.property` by display name project-wide; with one match it returns it for any `near` file. `keyOfMember({Select,Select},'Option','/project/node_modules/@ui/select/index.js')` returned the local `Select.Option`.
Smallest fix: one guard shared by both: use the name fallback only when `resolve(path)` is under one of `this.options.srcDirs` and not in `node_modules`. (Full fix needs the core's re-export facts; that is a larger change.) Test: the INT-04 session above, asserting `undefined` for the external path and still `Button` for `src/index.ts`.

## INT-05: REPRODUCED by source (not executed)

Rust `IncrementalUpdate` (pipeline/mod.rs:45-64), its serializer, and napi `IncrementalUpdate` (index.d.ts:314-336) carry no enums. `assemble` rebuilds `enums` via `collect_public_enums` (revision.rs:877); `output_delta` (:902-927) diffs components and diagnostics only. Enum diagnostics travel with `diagnostics`, so only the enum map is lost. update.ts:3-8 promises "the client holds the same output the virtual module serves, less unreferenced props": false for enums.
Calibration: the README claim (vite-plugin README:29) is about the virtual module and is TRUE (load serves the session). Nothing in the repo consumes `caliper-docgen:update` for enums; the existing oracle `session_equals_cold.rs:330` checks snapshots, not delta replay.
Smallest fix: narrow the update.ts comment to "components and diagnostics; enums come from the virtual module" (no code). If replay must be complete, add changed/removed `enums` to the delta, and test a delta replay against a fresh output.

## INT-06: REPRODUCED (low)

- docgenAssignments with `props` own-key `__proto__` (from JSON.parse): original keys `['__proto__','a']`, injected keys `['a']`, the injected props object has a changed prototype (Object.prototype itself stays clean, so no pollution).
- Raw native text `{"propSets":{"h":{"__proto__":"id","x":"y"}}}` as an object literal (what `export default ${json}` does): keys `['x']`; `JSON.parse` of the same: `['__proto__','x']`.
Smallest fix, both sites: embed `JSON.parse(${JSON.stringify(text)})` (virtual module: `export default JSON.parse(${JSON.stringify(json)})`; assignments: same around the doc text). V8 prefers this for large JSON anyway. Test: an interface with a `'__proto__'` prop through the virtual module load and through the transform, asserting the key survives.

## Not verified
Native behaviour of INT-01 (race), INT-05 execution, Windows separators, symlinked srcDirs, real Storybook end to end.
