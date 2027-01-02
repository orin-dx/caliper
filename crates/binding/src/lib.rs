//! The Node binding (NAPI) over `caliper-docgen-core`: one-shot extraction and long-lived sessions for hosts that run
//! in-process, such as the Vite plugin and the Storybook addon. Every entry point contains a panic and reports it
//! instead of crashing the host (ADR 0005).

#![deny(missing_docs)]

mod checked;
mod in_flight;

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use camino::Utf8Path;
use dashmap::DashMap;
use napi_derive::napi;

use caliper_docgen_core::pipeline::{
    CheckerAnswers, PipelineOptions, WatchSession, extraction_output_to_json, incremental_update_to_json,
};

#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

// ─── Session store ────────────────────────────────────────────────────────────

/// Maximum number of recently-closed session IDs retained to reject late calls without resurrecting them.
const MAX_CLOSED_SESSIONS: usize = 65_536;

#[derive(Default)]
struct ClosedSessions {
    ids: HashSet<u32>,
    order: VecDeque<u32>,
}

impl ClosedSessions {
    fn insert(&mut self, id: u32) {
        if self.ids.insert(id) {
            self.order.push_back(id);
            while self.order.len() > MAX_CLOSED_SESSIONS {
                if let Some(oldest) = self.order.pop_front() {
                    self.ids.remove(&oldest);
                }
            }
        }
    }

    fn contains(&self, id: u32) -> bool {
        self.ids.contains(&id)
    }
}

static SESSIONS: LazyLock<DashMap<u32, Arc<WatchSession>>> = LazyLock::new(DashMap::new);
static CLOSED_SESSIONS: LazyLock<Mutex<ClosedSessions>> = LazyLock::new(Default::default);
/// The checker's requests in flight for each session with the checker on, by session id.
static IN_FLIGHT: LazyLock<DashMap<u32, Arc<in_flight::InFlight>>> = LazyLock::new(DashMap::new);
static NEXT_SESSION_ID: AtomicU32 = AtomicU32::new(1);

/// Src-dir value that trips a simulated panic inside `create_session`'s real
/// body — exists only to let tests exercise `panic_guard::contain_panic`'s
/// containment through the actual production entry point, the same pattern
/// `caliper_docgen_core::pipeline`'s `PARSE_PANIC_TEST_SENTINEL` uses.
#[cfg(test)]
const CREATE_SESSION_PANIC_TEST_SENTINEL: &str = "__CREATE_SESSION_PANIC_TEST__";

/// Src-dir value that trips a simulated panic inside `extract_all`'s real
/// body (at the `pipeline::extract` step, before serialization). SPEC-BINDING-001 AC6.
#[cfg(test)]
const EXTRACT_ALL_PANIC_TEST_SENTINEL: &str = "__EXTRACT_ALL_PANIC_TEST__";

/// Reserved `session_id` values used only by `#[cfg(test)]` sentinel checks
/// below, to trip a simulated panic at a SPECIFIC point in each entry
/// point's real body. Each targets a different point deliberately — see
/// SPEC-BINDING-001 AC3/AC7/AC8/AC10, which each require proving panic
/// containment at a *distinct* trigger site, not just "some panic somewhere
/// is caught":
///
/// - `AUTO_VIVIFY_PANIC_TEST_SENTINEL` fires during auto-vivified
///   `WatchSession` construction (the `None` branch of the SESSIONS.get
///   match in `initialize_session`/`extract_file_incremental`) — before the
///   session is registered at all.
/// - `INITIALIZE_SESSION_PANIC_TEST_SENTINEL` fires at `initialize_session`'s
///   actual core call (`session.initialize()`), reachable only for an
///   ALREADY-REGISTERED session — i.e. strictly after auto-vivification (or
///   `create_session`) has already completed. Distinct from
///   `AUTO_VIVIFY_PANIC_TEST_SENTINEL`'s trigger point.
/// - `CLOSE_SESSION_PANIC_TEST_SENTINEL` fires inside `close_session`'s body.
///
/// Chosen at the top of `u32`'s range: `next_session_id()` allocates
/// monotonically from `1`, so normal test runs never collide with these
/// test-only sentinels.
#[cfg(test)]
const AUTO_VIVIFY_PANIC_TEST_SENTINEL: u32 = u32::MAX;
#[cfg(test)]
const INITIALIZE_SESSION_PANIC_TEST_SENTINEL: u32 = u32::MAX - 1;
#[cfg(test)]
const CHECKER_SETTLED_PANIC_TEST_SENTINEL: u32 = u32::MAX - 2;
#[cfg(test)]
const CLOSE_SESSION_PANIC_TEST_SENTINEL: u32 = u32::MAX - 3;

/// `extract_file_incremental`'s core-call sentinel is file_path-based
/// instead — its core call (`session.update_file(path)`) is keyed by path,
/// not session_id, so a distinguishing file_path is the natural trigger for
/// SPEC-BINDING-001 AC8, reached only for an already-registered session,
/// strictly after `AUTO_VIVIFY_PANIC_TEST_SENTINEL`'s trigger point.
#[cfg(test)]
const EXTRACT_FILE_INCREMENTAL_PANIC_TEST_SENTINEL: &str = "__EXTRACT_FILE_INCREMENTAL_PANIC_TEST__";

/// The `(export, session id)` pairs whose next call panics inside its contained region: one hook for every session
/// export without its own sentinel above. Keyed by session id, which each test allocates for itself, so concurrent
/// tests never trip one another.
#[cfg(test)]
static ARMED_PANICS: Mutex<Vec<(&'static str, u32)>> = Mutex::new(Vec::new());

/// Panics once if `export` was armed for `session_id` (see [`ARMED_PANICS`]); called inside the export's `contain_panic`.
#[cfg(test)]
fn trip(export: &'static str, session_id: u32) {
    let mut armed = ARMED_PANICS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(at) = armed.iter().position(|pair| *pair == (export, session_id)) {
        armed.remove(at);
        drop(armed);
        panic!("simulated {export} panic (test-only hook)");
    }
}

fn is_closed(session_id: u32) -> bool {
    CLOSED_SESSIONS.lock().unwrap_or_else(PoisonError::into_inner).contains(session_id)
}

/// Allocates the next non-zero monotonic `u32` ID from `counter`, skipping any ID reported as taken.
fn allocate_session_id(counter: &AtomicU32, is_taken: impl Fn(u32) -> bool) -> u32 {
    loop {
        let id = counter.fetch_add(1, Ordering::Relaxed);
        if id != 0 && !is_taken(id) {
            return id;
        }
    }
}

fn next_session_id() -> u32 {
    allocate_session_id(&NEXT_SESSION_ID, |id| SESSIONS.contains_key(&id) || is_closed(id))
}

/// The live session for `session_id`; one never created or already closed is an error, not an empty answer.
fn live_session(session_id: u32) -> napi::Result<Arc<WatchSession>> {
    if let Some(session) = SESSIONS.get(&session_id) {
        return Ok(session.clone());
    }
    if is_closed(session_id) {
        return Err(napi::Error::from_reason(format!("Session {session_id} is closed")));
    }
    Err(napi::Error::from_reason(format!("Unknown session {session_id}")))
}

/// The checker's answers over `session`'s structural output, for an eager session with the checker on (a lazy session
/// answers per component instead). The session holds them for the revision they were asked at.
fn checked_over(session_id: u32, session: &WatchSession) -> Option<&CheckerAnswers> {
    (!session.is_lazy() && IN_FLIGHT.contains_key(&session_id)).then(|| session.checker_answers())
}

/// Returns the live session for `session_id`, creating one if it was never registered.
/// A session that was already closed is never resurrected.
fn get_or_vivify_session(session_id: u32, options: JsExtractOptions, _caller: &str) -> napi::Result<Arc<WatchSession>> {
    if let Some(session) = SESSIONS.get(&session_id) {
        return Ok(session.clone());
    }
    if is_closed(session_id) {
        return Err(napi::Error::from_reason(format!("Session {session_id} is closed")));
    }

    #[cfg(test)]
    if session_id == AUTO_VIVIFY_PANIC_TEST_SENTINEL {
        panic!("simulated {_caller} auto-vivification panic (test-only sentinel)");
    }

    let (session, in_flight) = new_session(options)?;
    let closed = CLOSED_SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    if closed.contains(session_id) {
        return Err(napi::Error::from_reason(format!("Session {session_id} is closed")));
    }
    let session = match SESSIONS.entry(session_id) {
        dashmap::mapref::entry::Entry::Occupied(entry) => entry.get().clone(),
        dashmap::mapref::entry::Entry::Vacant(entry) => {
            if let Some(in_flight) = in_flight {
                IN_FLIGHT.insert(session_id, in_flight);
            }
            entry.insert(session).clone()
        }
    };
    Ok(session)
}

// ─── JsExtractOptions ─────────────────────────────────────────────────────────

/// Options passed from TypeScript — flat struct for easy NAPI marshalling.
#[napi(object)]
pub struct JsExtractOptions {
    /// Source directories to scan.
    pub src_dirs: Vec<String>,
    /// Extra gitignore-style glob patterns to exclude, relative to each source directory (on top of built-in: stories,
    /// tests, snapshots).
    pub exclude: Option<Vec<String>>,
    /// Component names to leave out of the output: a component whose name starts with any of these is skipped.
    pub exclude_prefixes: Option<Vec<String>>,
    /// `'full'` (the default) lists all of an element's attributes, `'curated'` a compact subset, `'none'` none.
    #[napi(ts_type = "'curated' | 'full' | 'none'")]
    pub html_attributes: Option<String>,
    /// Path to the tsconfig that governs module resolution. When unset, each importing file uses the nearest
    /// `tsconfig.json` above it.
    pub tsconfig_path: Option<String>,
    /// Additional builtin type names beyond the React standard set.
    pub extra_builtins: Option<Vec<String>>,
    /// Cache directory; by default one under `node_modules/.cache/caliper-docgen` above the first source directory.
    pub cache_dir: Option<String>,
    /// Read and write the on-disk caches (default `true`). `false` reads and writes nothing under `cacheDir`; the
    /// output is the same.
    pub cache: Option<bool>,
    /// Removed with dependency loading (ADR 0029): the built-in checker reads the types props take from packages. Set,
    /// it is an error, so a caller that still passes it learns it no longer does anything.
    #[napi(ts_type = "never")]
    pub load_dependencies: Option<bool>,
    /// Which inherited sources to list as one layer of names: large ambient dependency sources and any source of more
    /// than 200 props, the project's own included (`'dependencies'`, the default), those and project sources of more
    /// than 30 props (`'all'`), or none.
    #[napi(ts_type = "'dependencies' | 'all' | 'none'")]
    pub collapse_inherited_props: Option<String>,
    /// Session only (`createSession`, `initializeSession`, `extractFileIncremental`): parse and index every file, and
    /// resolve a component when `sessionDocgenInfo` asks for it (off by default; ADR 0016). `initializeSession` then
    /// returns an output with no components.
    pub lazy: Option<bool>,
    /// Session only: keep the built-in TypeScript checker warm and ask it for each component a request names, which
    /// answers with the structural props when the checker is slower than `semanticWaitMs` (ADR 0022, ADR 0026). On by
    /// default; `false` never starts it, so the structural resolver answers alone. `extractAll` does not ask it.
    pub checker: Option<bool>,
    /// Session only, with the checker on: how many milliseconds a request waits for the checker before it takes the
    /// structural answer (default 150).
    pub semantic_wait_ms: Option<u32>,
    /// Session only, with the checker on: how many milliseconds a request waits for the checker when the structural
    /// pass lists no props for the component (default 2000). A value below `semanticWaitMs` gives such a component
    /// `semanticWaitMs`.
    pub semantic_wait_empty_ms: Option<u32>,
}

/// How long a request waits for the checker when `semanticWaitMs` is not set: about the first-story budget.
const DEFAULT_SEMANTIC_WAIT_MS: u32 = 150;

/// An empty session for `options` and its checker in-flight tracker (when the checker is on) for
/// [`session_checker_settled`].
fn new_session(options: JsExtractOptions) -> napi::Result<(Arc<WatchSession>, Option<Arc<in_flight::InFlight>>)> {
    let lazy = options.lazy.unwrap_or(false);
    let semantic = options.checker.unwrap_or(true).then(|| {
        (
            options.tsconfig_path.clone(),
            options.src_dirs.first().cloned(),
            options.semantic_wait_ms.unwrap_or(DEFAULT_SEMANTIC_WAIT_MS),
            options.semantic_wait_empty_ms,
        )
    });
    let pipeline_options = PipelineOptions::try_from(options).map_err(napi::Error::from_reason)?;
    let session = match lazy {
        true => WatchSession::lazy(pipeline_options),
        false => WatchSession::new(pipeline_options),
    };
    let (session, in_flight) = match semantic {
        Some((tsconfig, first_src, wait_ms, wait_empty_ms)) => {
            let in_flight = Arc::new(in_flight::InFlight::default());
            let checker = Arc::new(in_flight::Tracked::new(on_demand_checker(tsconfig, first_src), in_flight.clone()));
            let session = session.with_semantic(checker, std::time::Duration::from_millis(u64::from(wait_ms)));
            let session = match wait_empty_ms {
                Some(ms) => session.with_semantic_wait_empty(std::time::Duration::from_millis(u64::from(ms))),
                None => session,
            };
            (session, Some(in_flight))
        }
        None => (session, None),
    };
    Ok((Arc::new(session), in_flight))
}

/// A warm checker for the project that holds `first_src`. It starts in the background, so a request that arrives before
/// it is up takes the structural answer rather than waiting for it.
fn on_demand_checker(tsconfig: Option<String>, first_src: Option<String>) -> Arc<caliper_docgen_semantic::OnDemand> {
    let root = first_src
        .as_deref()
        .and_then(|dir| caliper_docgen_core::canonical_path::canonicalize(camino::Utf8Path::new(dir)).ok())
        .or_else(|| std::env::current_dir().ok().and_then(|dir| camino::Utf8PathBuf::from_path_buf(dir).ok()))
        .unwrap_or_default();
    let mut config = caliper_docgen_semantic::OnDemandConfig::new(root.clone());
    config.tsconfig = tsconfig
        .map(camino::Utf8PathBuf::from)
        .or_else(|| root.ancestors().map(|dir| dir.join("tsconfig.json")).find(|file| file.is_file()));
    let checker = caliper_docgen_semantic::OnDemand::new(config);
    checker.warm_up();
    Arc::new(checker)
}

// ─── TryFrom<JsExtractOptions> for PipelineOptions ────────────────────────────

/// The error for an options object that still sets `loadDependencies`.
const REMOVED_LOAD_DEPENDENCIES: &str = "loadDependencies was removed: caliper no longer loads dependency declarations \
    itself, and the built-in TypeScript checker reads the types props take from packages. Drop the option.";

impl TryFrom<JsExtractOptions> for PipelineOptions {
    /// Names the bad `htmlAttributes` value — a typo (or a caller bypassing the TS union, e.g. via
    /// `as any`) must not silently fall back to a default (AGENTS.md non-negotiable #6).
    type Error = String;

    fn try_from(js: JsExtractOptions) -> Result<Self, Self::Error> {
        use compact_str::CompactString;

        let mut opts =
            PipelineOptions { src_dirs: js.src_dirs.into_iter().map(Into::into).collect(), ..Default::default() };

        if let Some(exclude) = js.exclude {
            opts.exclude_patterns = exclude;
        }
        if let Some(prefixes) = js.exclude_prefixes {
            opts.exclude_prefixes = prefixes;
        }
        if let Some(mode) = js.html_attributes.as_deref() {
            opts.html_attributes = caliper_docgen_core::pipeline::HtmlAttributeMode::parse(mode)
                .map_err(|bad| format!("htmlAttributes is '{bad}', expected \"curated\", \"full\" or \"none\""))?;
        }
        if let Some(path) = js.tsconfig_path {
            opts.tsconfig_path = Some(path.into());
        }
        if let Some(names) = js.extra_builtins {
            opts.extra_builtins = names.into_iter().map(CompactString::from).collect();
        }
        if let Some(dir) = js.cache_dir {
            opts.cache_dir = Some(dir.into());
        }
        if let Some(cache) = js.cache {
            opts.use_cache = cache;
        }
        if js.load_dependencies.is_some() {
            return Err(REMOVED_LOAD_DEPENDENCIES.to_owned());
        }
        if let Some(mode) = js.collapse_inherited_props.as_deref() {
            opts.collapse_inherited_props = caliper_docgen_core::pipeline::CollapseInheritedProps::parse(mode)
                .map_err(|bad| {
                    format!("collapseInheritedProps is '{bad}', expected \"dependencies\", \"all\" or \"none\"")
                })?;
        }

        Ok(opts)
    }
}

// ─── Public NAPI functions ────────────────────────────────────────────────────

/// Cold extraction — returns JSON string of ExtractionOutput.
/// Use for: build-time extraction, CLI backing, one-off runs.
#[napi]
pub async fn extract_all(options: JsExtractOptions) -> napi::Result<String> {
    let pipeline_options = PipelineOptions::try_from(options).map_err(napi::Error::from_reason)?;
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("extract_all", move || {
            #[cfg(test)]
            if pipeline_options.src_dirs.iter().any(|d| d.as_str() == EXTRACT_ALL_PANIC_TEST_SENTINEL) {
                panic!("simulated extract_all panic (test-only sentinel)");
            }

            let output = caliper_docgen_core::pipeline::extract(&pipeline_options);
            extraction_output_to_json(&output).map_err(|e| napi::Error::from_reason(e.to_string()))
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// Create a persistent watch session. Returns session ID.
/// Call this in Vite's configResolved hook.
#[napi]
pub fn create_session(options: JsExtractOptions) -> napi::Result<u32> {
    match caliper_docgen_core::panic_guard::contain_panic("create_session", move || {
        #[cfg(test)]
        if options.src_dirs.iter().any(|d| d == CREATE_SESSION_PANIC_TEST_SENTINEL) {
            panic!("simulated create_session panic (test-only sentinel)");
        }

        let (session, in_flight) = new_session(options)?;
        let id = next_session_id();
        if let Some(in_flight) = in_flight {
            IN_FLIGHT.insert(id, in_flight);
        }
        SESSIONS.insert(id, session);
        Ok(id)
    }) {
        Ok(result) => result,
        Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
    }
}

/// Incremental extraction for a single changed file.
/// Returns JSON string of IncrementalUpdate.
/// Use for: Vite HMR hotUpdate.
#[napi]
pub async fn extract_file_incremental(
    file_path: String,
    session_id: u32,
    options: JsExtractOptions,
) -> napi::Result<String> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("extract_file_incremental", move || {
            let session = get_or_vivify_session(session_id, options, "extract_file_incremental")?;

            #[cfg(test)]
            if file_path == EXTRACT_FILE_INCREMENTAL_PANIC_TEST_SENTINEL {
                panic!("simulated extract_file_incremental core-call panic (test-only sentinel)");
            }

            // A change drops every checker answer the session holds (`WatchSession::checker_answers`): it may reach a
            // component's checker program without the structural pass re-resolving it.
            let update = session.update_file(Utf8Path::new(&file_path));
            incremental_update_to_json(&update).map_err(|e| napi::Error::from_reason(e.to_string()))
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// The session's current output as a JSON string of ExtractionOutput, running the cold extraction first if the
/// session has none. Every change applied through `extract_file_incremental` is reflected.
#[napi]
pub async fn initialize_session(session_id: u32, options: JsExtractOptions) -> napi::Result<String> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("initialize_session", move || {
            let session = get_or_vivify_session(session_id, options, "initialize_session")?;

            #[cfg(test)]
            if session_id == INITIALIZE_SESSION_PANIC_TEST_SENTINEL {
                panic!("simulated initialize_session core-call panic (test-only sentinel)");
            }

            let output = match session.current_output() {
                Some(output) => output,
                None => {
                    drop(session.initialize());
                    session.current_output().ok_or_else(|| {
                        napi::Error::from_reason("the session has no output after initialize".to_owned())
                    })?
                }
            };
            // The checker's answers so far are over the structural output; `sessionRefine` asks for the rest.
            let output = match checked_over(session_id, &session) {
                Some(checked) => checked.output(&session).into(),
                None => output,
            };
            caliper_docgen_core::pipeline::extraction_output_to_json(&output)
                .map_err(|e| napi::Error::from_reason(e.to_string()))
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// Like [`initialize_session`], but returns only what a host needs to find a component and judge whether its props are
/// complete: `{ components: { key: { filePath, displayName, exports } }, diagnostics }`. The props stay in the session for
/// [`session_docgen_info`]. A host that documents one component at a time skips serializing and parsing every prop of
/// every component, which is tens of megabytes when dependencies are loaded.
#[napi]
pub async fn initialize_session_index(session_id: u32, options: JsExtractOptions) -> napi::Result<String> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("initialize_session_index", move || {
            #[cfg(test)]
            trip("initialize_session_index", session_id);

            let session = get_or_vivify_session(session_id, options, "initialize_session_index")?;

            let output = match session.current_output() {
                Some(output) => output,
                None => {
                    drop(session.initialize());
                    session.current_output().ok_or_else(|| {
                        napi::Error::from_reason("the session has no output after initialize".to_owned())
                    })?
                }
            };
            // A lazy session's output has no components and no component diagnostics: it resolves none of them. Where
            // each is declared comes from parsing, and a component's diagnostics come with its `sessionComponentAnswers`.
            caliper_docgen_core::pipeline::session_index_to_json(&session.component_index(), &output)
                .map_err(|e| napi::Error::from_reason(e.to_string()))
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// The session's components with these keys as react-docgen-typescript documents them (`__docgenInfo`, which
/// Storybook converts to argTypes), as a JSON object keyed by component key. A key the session doesn't have is left
/// out; so is every key before the session is initialized. Errors for an unknown or closed session. Runs off the
/// calling thread.
#[napi]
pub async fn session_docgen_info(session_id: u32, keys: Vec<String>) -> napi::Result<String> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("session_docgen_info", move || {
            #[cfg(test)]
            trip("session_docgen_info", session_id);

            let session = live_session(session_id)?;
            let docs: serde_json::Map<String, serde_json::Value> = match session {
                // A lazy session resolves each requested component now, and the ones it already resolved are answered
                // from its memo.
                session if session.is_lazy() => {
                    let answers = session.components(&keys);
                    keys.into_iter()
                        .zip(answers)
                        .filter_map(|(key, answer)| {
                            Some((key, caliper_docgen_core::pipeline::rdt::docgen_info(&answer?.entry)))
                        })
                        .collect()
                }
                session => {
                    let published = session.published();
                    let checked = checked_over(session_id, &session);
                    keys.into_iter()
                        .filter_map(|key| {
                            let (revision, output) = published.as_ref()?;
                            let structural = output.components.get(&key)?;
                            let entry = checked.and_then(|checked| checked.entry(&key, *revision));
                            Some((
                                key,
                                caliper_docgen_core::pipeline::rdt::docgen_info(entry.as_ref().unwrap_or(structural)),
                            ))
                        })
                        .collect()
                }
            };
            serde_json::to_string(&docs).map_err(|e| napi::Error::from_reason(e.to_string()))
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// What a host needs to answer for one component, decided here and nowhere else, for a lazy and an eager session
/// alike: `{ key: { docgenInfo, diagnostics, awaitsChecker, revision } }`. `docgenInfo` is the documentation with the
/// checker's props merged when it answered in time; `diagnostics` are the component's own, each with `affects` set to
/// the key, the checker's merged and the structural ones its props supersede dropped (a project diagnostic that names
/// the component is among them; one that names none is in the session index only). `awaitsChecker` says the props are
/// the structural ones because the checker had not answered in time, so asking again once `sessionCheckerSettled`
/// resolves `true` gets its props; `revision` is the session's revision of the files the answer was made at, which
/// only rises. A key the session has no component under is left out. A lazy session resolves each requested component
/// now (in parallel). Errors for an unknown or closed session. Runs off the calling thread.
#[napi]
pub async fn session_component_answers(session_id: u32, keys: Vec<String>) -> napi::Result<String> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("session_component_answers", move || {
            #[cfg(test)]
            trip("session_component_answers", session_id);

            let session = live_session(session_id)?;
            // Read before answering: an edit applied meanwhile makes the answer newer than this, never older.
            let revision = session.revision();
            let answered = session.components(&keys);
            let answers: serde_json::Map<String, serde_json::Value> = keys
                .into_iter()
                .zip(answered)
                .filter_map(|(key, answer)| {
                    let answer = answer?;
                    let answer = serde_json::json!({
                        "docgenInfo": caliper_docgen_core::pipeline::rdt::docgen_info(&answer.entry),
                        "awaitsChecker": caliper_docgen_core::pipeline::awaits_checker(&answer),
                        "revision": revision,
                        "diagnostics": answer.diagnostics,
                    });
                    Some((key, answer))
                })
                .collect();
            serde_json::to_string(&answers).map_err(|e| napi::Error::from_reason(e.to_string()))
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// Asks the checker for every component of an eager session it has not answered for (all of them at first, and again
/// after every change), waiting up to `semanticWaitMs` for each, and keeps what it answers: `initializeSession`
/// and `sessionDocgenInfo` return it from then on. Returns the change from the output held before to the one held now
/// as the JSON of an `IncrementalUpdate` at the session's revision, for a client holding the structural output; `null`
/// when the checker answered nothing new, for a lazy session (which answers per component), a session with
/// `checker: false`, and an output a newer change has replaced. Errors for an unknown or closed session. Runs off the
/// calling thread.
#[napi]
pub async fn session_refine(session_id: u32) -> napi::Result<Option<String>> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("session_refine", move || {
            #[cfg(test)]
            trip("session_refine", session_id);

            let session = live_session(session_id)?;
            let Some(checked) = checked_over(session_id, &session) else { return Ok(None) };
            match checked::refine(checked, &session) {
                Some(update) => {
                    incremental_update_to_json(&update).map(Some).map_err(|e| napi::Error::from_reason(e.to_string()))
                }
                None => Ok(None),
            }
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// One component as TOON, the compact text an agent reads (`render_component_slice_toon` in the core crate): its prop table
/// with each prop's declaring type, why a prop's type is partly a guess, its inherited layers, and the warnings and
/// errors that say its props may be incomplete. For an in-process host that answers one question about one component
/// and has no use for a project's whole output. `null` when the session has no component under `key`; errors for an
/// unknown or closed session. A lazy session resolves the component now. Runs off the calling thread.
#[napi]
pub async fn session_component_toon(session_id: u32, key: String) -> napi::Result<Option<String>> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("session_component_toon", move || {
            #[cfg(test)]
            trip("session_component_toon", session_id);

            let session = live_session(session_id)?;
            let answer = session.components(&[key]).into_iter().next().flatten();
            Ok(answer.map(|answer| {
                caliper_docgen_core::toon::render_component_slice_toon(&answer.entry, &answer.diagnostics)
            }))
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// Resolves the components under `keys` in the background, without returning them: a request for one later is
/// answered from what this resolved. These are the components of the stories next to the one shown: with the checker
/// on (the default) it asks the checker for each at neighbour priority, after any component someone waits for and
/// before warm-up and fill work, and does not wait for it; the answers are kept for the requests that follow. Runs off
/// the calling thread and returns how many of the keys it resolved. An eager session and an unknown session resolve
/// nothing. `sessionCancel` drops these requests once the client no longer shows the stories.
#[napi]
pub async fn session_prefetch(session_id: u32, keys: Vec<String>) -> napi::Result<u32> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("session_prefetch", move || {
            #[cfg(test)]
            trip("session_prefetch", session_id);

            let Some(session) = SESSIONS.get(&session_id).map(|session| session.clone()) else { return 0 };
            if !session.is_lazy() {
                return 0;
            }
            session.components_as_neighbours(&keys).into_iter().flatten().count() as u32
        }) {
            Ok(resolved) => Ok(resolved),
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// Tells the checker that the client no longer shows the components under `keys` (it navigated away, which replaced
/// what `sessionPrefetch` asked for): a request for one of them that nobody waits for and that the checker has not
/// started is dropped before it is converted. A request someone waits for, and one already being converted, is
/// answered and kept. Does nothing without the checker, and for an unknown or closed session.
#[napi]
pub fn session_cancel(session_id: u32, keys: Vec<String>) {
    caliper_docgen_core::panic_guard::contain_panic("session_cancel", move || {
        #[cfg(test)]
        trip("session_cancel", session_id);

        if let Some(session) = SESSIONS.get(&session_id).map(|session| session.clone()) {
            session.cancel_components(&keys);
        }
    })
    .ok();
}

/// Waits up to `waitMs` until the checker has no request in flight for any of `keys`, for a host that showed a
/// component's structural props because the checker had not answered in time: once this resolves `true`, a request for
/// those components gets the checker's kept answer, unless a source file changed since. `false` when a request was
/// still in flight at the deadline, for a session without the checker, and for an unknown or closed session. Runs off
/// the calling thread.
#[napi]
pub async fn session_checker_settled(session_id: u32, keys: Vec<String>, wait_ms: u32) -> napi::Result<bool> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("session_checker_settled", move || {
            #[cfg(test)]
            if session_id == CHECKER_SETTLED_PANIC_TEST_SENTINEL {
                panic!("simulated session_checker_settled panic (test-only sentinel)");
            }

            let Some(in_flight) = IN_FLIGHT.get(&session_id).map(|in_flight| in_flight.clone()) else {
                return false;
            };
            in_flight.settle(&keys, std::time::Duration::from_millis(u64::from(wait_ms)))
        }) {
            Ok(settled) => Ok(settled),
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// Bring the session up to date with the files on disk, for a host without a file watcher (a docgen provider in a
/// worker): stats every file the session read and applies what changed since, rebuilding when a tsconfig,
/// `package.json` or lockfile changed. Returns JSON string of IncrementalUpdate; the revision is unchanged when nothing
/// changed. Errors for an unknown session.
#[napi]
pub async fn ensure_fresh(session_id: u32) -> napi::Result<String> {
    tokio::task::spawn_blocking(move || {
        match caliper_docgen_core::panic_guard::contain_panic("ensure_fresh", move || {
            #[cfg(test)]
            trip("ensure_fresh", session_id);

            let session = live_session(session_id)?;
            let update = session.ensure_fresh();
            incremental_update_to_json(&update).map_err(|e| napi::Error::from_reason(e.to_string()))
        }) {
            Ok(result) => result,
            Err(diag) => Err(napi::Error::from_reason(diag.to_string())),
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
}

/// The tsconfigs, `package.json` files and lockfiles above the session's source directories: a watcher adds them, and
/// passes a change to one to `extractFileIncremental` like any other file, which rebuilds the session. Empty for an
/// unknown session.
#[napi]
pub fn resolution_config_files(session_id: u32) -> Vec<String> {
    caliper_docgen_core::panic_guard::contain_panic("resolution_config_files", move || {
        #[cfg(test)]
        trip("resolution_config_files", session_id);

        SESSIONS
            .get(&session_id)
            .map(|session| session.resolution_config_files().into_iter().map(String::from).collect())
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

/// Whether a change to `file_path` rebuilds the session: a tsconfig, jsconfig, `package.json` or lockfile in or above
/// a source directory, outside `node_modules`. False for an unknown session.
#[napi]
pub fn is_resolution_config(session_id: u32, file_path: String) -> bool {
    caliper_docgen_core::panic_guard::contain_panic("is_resolution_config", move || {
        #[cfg(test)]
        trip("is_resolution_config", session_id);

        SESSIONS.get(&session_id).is_some_and(|session| session.is_resolution_config(Utf8Path::new(&file_path)))
    })
    .unwrap_or(false)
}

/// Release session state. Call in Vite's buildEnd hook.
#[napi]
pub fn close_session(session_id: u32) {
    caliper_docgen_core::panic_guard::contain_panic("close_session", move || {
        #[cfg(test)]
        if session_id == CLOSE_SESSION_PANIC_TEST_SENTINEL {
            panic!("simulated close_session panic (test-only sentinel)");
        }

        let mut closed = CLOSED_SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
        closed.insert(session_id);
        let removed = (SESSIONS.remove(&session_id), IN_FLIGHT.remove(&session_id));
        drop(closed);
        // Drop the WatchSession outside the mutex so OnDemand::drop cannot stall concurrent session operations.
        drop(removed);
    })
    .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_options() -> JsExtractOptions {
        JsExtractOptions {
            src_dirs: vec!["./src".into()],
            exclude: None,
            exclude_prefixes: None,
            html_attributes: None,
            tsconfig_path: None,
            extra_builtins: None,
            cache_dir: None,
            cache: None,
            load_dependencies: None,
            collapse_inherited_props: None,
            lazy: None,
            checker: None,
            semantic_wait_ms: None,
            semantic_wait_empty_ms: None,
        }
    }

    #[test]
    fn a_session_asks_the_checker_unless_told_not_to() {
        let attached = |checker: Option<bool>| {
            let (session, in_flight) = new_session(JsExtractOptions { checker, ..base_options() }).expect("session");
            let tracked = in_flight.is_some();
            let attached = format!("{session:?}").contains("with_semantic: true");
            assert_eq!(tracked, attached, "a session's checker requests are counted exactly when it has a checker");
            attached
        };
        assert!(attached(None), "the checker is on by default");
        assert!(attached(Some(true)));
        assert!(!attached(Some(false)), "`checker: false` leaves the structural resolver alone");
    }

    #[test]
    fn unset_fields_match_pipeline_options_defaults() {
        let opts = PipelineOptions::try_from(base_options()).expect("should convert");
        let defaults = PipelineOptions::default();

        assert_eq!(opts.exclude_patterns, defaults.exclude_patterns);
        assert_eq!(opts.exclude_prefixes, defaults.exclude_prefixes);
        assert_eq!(opts.html_attributes, defaults.html_attributes);
        assert_eq!(opts.extra_builtins, defaults.extra_builtins);
        assert_eq!(opts.cache_dir, defaults.cache_dir);
        assert!(opts.use_cache, "the cache is on unless asked off");
        let off =
            PipelineOptions::try_from(JsExtractOptions { cache: Some(false), ..base_options() }).expect("convert");
        assert!(!off.use_cache, "`cache: false` turns it off");
    }

    #[test]
    fn exclude_prefixes_reach_pipeline_options_as_given_beside_exclude() {
        let js = JsExtractOptions {
            exclude: Some(vec!["legacy/".into()]),
            exclude_prefixes: Some(vec!["Internal".into(), "Private".into()]),
            ..base_options()
        };
        let opts = PipelineOptions::try_from(js).expect("should convert");
        assert_eq!(opts.exclude_prefixes, vec!["Internal".to_owned(), "Private".to_owned()]);
        assert_eq!(opts.exclude_patterns, vec!["legacy/".to_owned()], "`exclude` stays the file patterns");
        let empty = JsExtractOptions { exclude_prefixes: Some(vec![]), ..base_options() };
        assert_eq!(PipelineOptions::try_from(empty).expect("convert").exclude_prefixes, Vec::<String>::new());
    }

    #[test]
    fn load_dependencies_is_refused_whatever_its_value() {
        for value in [true, false] {
            let js = JsExtractOptions { load_dependencies: Some(value), ..base_options() };
            let err = PipelineOptions::try_from(js).map(|_| ()).expect_err("loadDependencies was removed");
            assert_eq!(err, REMOVED_LOAD_DEPENDENCIES, "loadDependencies: {value}");
        }
    }

    #[test]
    fn collapse_inherited_props_names_map_onto_pipeline_options_and_a_bad_one_is_an_error() {
        use caliper_docgen_core::pipeline::CollapseInheritedProps;

        assert_eq!(
            PipelineOptions::try_from(base_options()).expect("should convert").collapse_inherited_props,
            CollapseInheritedProps::Dependencies
        );
        for (name, expected) in [
            ("dependencies", CollapseInheritedProps::Dependencies),
            ("all", CollapseInheritedProps::All),
            ("none", CollapseInheritedProps::None),
        ] {
            let mut js = base_options();
            js.collapse_inherited_props = Some(name.into());
            let opts = PipelineOptions::try_from(js).expect("should convert");
            assert_eq!(opts.collapse_inherited_props, expected, "{name}");
        }
        let mut js = base_options();
        js.collapse_inherited_props = Some("some".into());
        assert_eq!(
            PipelineOptions::try_from(js).expect_err("a typo must not fall back to the default"),
            "collapseInheritedProps is 'some', expected \"dependencies\", \"all\" or \"none\""
        );
    }

    #[test]
    fn html_attributes_names_map_onto_pipeline_options() {
        use caliper_docgen_core::pipeline::HtmlAttributeMode;

        for (name, expected) in [
            ("curated", HtmlAttributeMode::Curated),
            ("full", HtmlAttributeMode::Full),
            ("none", HtmlAttributeMode::None),
        ] {
            let mut js = base_options();
            js.html_attributes = Some(name.into());
            assert_eq!(PipelineOptions::try_from(js).expect("should convert").html_attributes, expected, "{name}");
        }
    }

    #[test]
    fn an_unrecognized_html_attributes_is_a_hard_error_naming_the_value_not_a_silent_default() {
        let mut js = base_options();
        js.html_attributes = Some("all".into());

        let err = PipelineOptions::try_from(js).expect_err("a typo must not silently fall back to curated");

        assert_eq!(err, "htmlAttributes is 'all', expected \"curated\", \"full\" or \"none\"");
    }

    #[tokio::test]
    async fn closed_session_is_rejected_by_all_operations_and_never_resurrected() {
        let id = create_session(JsExtractOptions { checker: Some(false), ..base_options() }).expect("session");
        close_session(id);

        let closed = format!("Session {id} is closed");
        assert_eq!(session_docgen_info(id, vec!["Button".into()]).await.expect_err("closed").reason, closed);
        assert_eq!(session_component_answers(id, vec!["Button".into()]).await.expect_err("closed").reason, closed);
        assert_eq!(session_component_toon(id, "Button".into()).await.expect_err("closed").reason, closed);
        assert_eq!(ensure_fresh(id).await.expect_err("closed").reason, closed);
        assert_eq!(
            initialize_session(id, JsExtractOptions { checker: Some(false), ..base_options() })
                .await
                .expect_err("closed")
                .reason,
            closed
        );
        assert_eq!(
            initialize_session_index(id, JsExtractOptions { checker: Some(false), ..base_options() })
                .await
                .expect_err("closed")
                .reason,
            closed
        );
        assert_eq!(
            extract_file_incremental(
                "Button.tsx".into(),
                id,
                JsExtractOptions { checker: Some(false), ..base_options() }
            )
            .await
            .expect_err("closed")
            .reason,
            closed
        );
        assert!(SESSIONS.get(&id).is_none(), "a closed session must never be resurrected");
        assert!(IN_FLIGHT.get(&id).is_none(), "a closed session must never re-register in-flight tracking");
    }

    #[tokio::test]
    async fn a_panic_inside_session_checker_settled_surfaces_as_a_napi_error_not_a_crash() {
        let err = session_checker_settled(CHECKER_SETTLED_PANIC_TEST_SENTINEL, vec!["Button".into()], 10)
            .await
            .expect_err("panic should be caught and converted to a napi::Error");
        assert!(err.reason.contains("simulated session_checker_settled panic"), "got {}", err.reason);
    }

    #[test]
    fn a_panic_inside_create_session_surfaces_as_a_napi_error_not_a_crash() {
        let mut js = base_options();
        js.src_dirs = vec![CREATE_SESSION_PANIC_TEST_SENTINEL.into()];

        let err = create_session(js).expect_err("panic should be caught and converted to a napi::Error");
        assert!(err.reason.contains("simulated create_session panic"), "got {}", err.reason);
    }

    // ── SPEC-BINDING-001 AC10: panic during auto-vivified WatchSession
    // construction, for both initialize_session and extract_file_incremental
    // — session_id-based sentinel, fires only in the `None` branch (session
    // not yet registered).

    #[tokio::test]
    async fn a_panic_during_initialize_session_auto_vivification_surfaces_as_a_napi_error_not_a_crash() {
        let js = base_options();
        let err = initialize_session(AUTO_VIVIFY_PANIC_TEST_SENTINEL, js)
            .await
            .expect_err("panic during auto-vivification should be caught and converted to a napi::Error");
        assert!(err.reason.contains("simulated initialize_session auto-vivification panic"), "got {}", err.reason);
    }

    #[tokio::test]
    async fn a_panic_during_extract_file_incremental_auto_vivification_surfaces_as_a_napi_error_not_a_crash() {
        let js = base_options();
        let err = extract_file_incremental("Widget.tsx".to_string(), AUTO_VIVIFY_PANIC_TEST_SENTINEL, js)
            .await
            .expect_err("panic during auto-vivification should be caught and converted to a napi::Error");
        assert!(
            err.reason.contains("simulated extract_file_incremental auto-vivification panic"),
            "got {}",
            err.reason
        );
    }

    #[tokio::test]
    async fn ensure_fresh_errors_for_an_unknown_session_and_updates_a_registered_one() {
        let session_id = next_session_id();
        let err = ensure_fresh(session_id).await.expect_err("an unknown session has no options to extract with");
        assert_eq!(err.reason, format!("Unknown session {session_id}"));

        // An existing directory with no components, under a TypeScript install so no missing-package warning joins.
        let project = Project::empty();
        let options = PipelineOptions::try_from(project.options()).expect("valid options");
        SESSIONS.insert(session_id, Arc::new(WatchSession::new(options)));
        let first = ensure_fresh(session_id).await.expect("a registered session");
        let second = ensure_fresh(session_id).await.expect("a registered session");
        close_session(session_id);
        let without_duration = |update: &str| update.split_once(r#","durationMs""#).expect("durationMs").0.to_owned();
        let empty = format!(
            r#"{{"schemaVersion":{},"revision":1,"updatedComponents":[],"props":{{}},"propSets":{{}},"nameLists":{{}},"updatedKeys":[],"removedKeys":[],"updatedEnums":{{}},"removedEnums":[],"affectedFiles":[],"diagnostics":[],"removedDiagnostics":[]"#,
            caliper_docgen_core::types::SCHEMA_VERSION
        );
        assert_eq!((without_duration(&first), without_duration(&second)), (empty.clone(), empty));
    }

    // ── SPEC-BINDING-001 AC3: close_session's panic is caught, and the call
    // completes normally (unit type) rather than aborting the process.

    #[test]
    fn a_panic_inside_close_session_does_not_abort_the_process() {
        // No return value to assert on — close_session returns () even on a
        // caught panic (the diagnostic is discarded, per non_goals). The
        // assertion IS that this line is reached at all.
        close_session(CLOSE_SESSION_PANIC_TEST_SENTINEL);
    }

    // ── SPEC-BINDING-001 AC6: extract_all's panic, at the pipeline::extract
    // step, is caught and surfaces as a napi::Error.

    #[tokio::test]
    async fn a_panic_inside_extract_all_surfaces_as_a_napi_error_not_a_crash() {
        let mut js = base_options();
        js.src_dirs = vec![EXTRACT_ALL_PANIC_TEST_SENTINEL.into()];

        let err = extract_all(js).await.expect_err("panic should be caught and converted to a napi::Error");
        assert!(err.reason.contains("simulated extract_all panic"), "got {}", err.reason);
    }

    // ── SPEC-BINDING-001 AC7/AC8: panic at the CORE CALL site (after
    // lookup-or-auto-vivify has already completed for a normally-registered
    // session) — distinct from AC10's construction-time trigger. The session
    // must already exist in SESSIONS before the sentinel call, proving these
    // fire on the post-auto-vivify path, not the auto-vivify path itself.

    #[tokio::test]
    async fn a_panic_at_initialize_sessions_core_call_surfaces_as_a_napi_error_not_a_crash() {
        let pipeline_options = PipelineOptions::try_from(base_options()).expect("valid options");
        SESSIONS.insert(INITIALIZE_SESSION_PANIC_TEST_SENTINEL, Arc::new(WatchSession::new(pipeline_options)));

        let js = base_options();
        let err = initialize_session(INITIALIZE_SESSION_PANIC_TEST_SENTINEL, js)
            .await
            .expect_err("panic at the core call should be caught and converted to a napi::Error");
        assert!(err.reason.contains("simulated initialize_session core-call panic"), "got {}", err.reason);
    }

    #[tokio::test]
    async fn a_panic_at_extract_file_incrementals_core_call_surfaces_as_a_napi_error_not_a_crash() {
        let session_id = next_session_id();
        let pipeline_options = PipelineOptions::try_from(base_options()).expect("valid options");
        SESSIONS.insert(session_id, Arc::new(WatchSession::new(pipeline_options)));

        let js = base_options();
        let err = extract_file_incremental(EXTRACT_FILE_INCREMENTAL_PANIC_TEST_SENTINEL.to_string(), session_id, js)
            .await
            .expect_err("panic at the core call should be caught and converted to a napi::Error");
        assert!(err.reason.contains("simulated extract_file_incremental core-call panic"), "got {}", err.reason);
    }

    // ── SPEC-BINDING-001 AC4: next_session_id() never produces a duplicate
    // across many calls in one process.

    #[test]
    fn next_session_id_never_duplicates_across_many_calls() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..1000 {
            let id = next_session_id();
            assert!(seen.insert(id), "next_session_id() produced a duplicate: {id}");
        }
    }

    #[test]
    fn allocate_session_id_is_monotonic_past_65536_and_skips_zero_and_taken_keys() {
        let counter = AtomicU32::new(1);
        let mut seen = std::collections::HashSet::with_capacity(70_000);
        for _ in 0..70_000 {
            let id = allocate_session_id(&counter, |_| false);
            assert_ne!(id, 0);
            assert!(seen.insert(id), "duplicate session id: {id}");
        }

        // Wrapping around u32::MAX skips 0 and any ID that is still taken.
        let wrapping = AtomicU32::new(u32::MAX - 1);
        let taken = HashSet::from([u32::MAX, 2]);
        assert_eq!(allocate_session_id(&wrapping, |id| taken.contains(&id)), u32::MAX - 1);
        assert_eq!(allocate_session_id(&wrapping, |id| taken.contains(&id)), 1);
        assert_eq!(allocate_session_id(&wrapping, |id| taken.contains(&id)), 3);
    }

    // ── SPEC-BINDING-001 AC9: an unrecognized session_id auto-vivifies
    // instead of failing; a second call with the same ID reuses the entry
    // rather than constructing another.

    #[tokio::test]
    async fn initialize_session_auto_vivifies_on_first_call_and_reuses_on_second() {
        let session_id = next_session_id();
        assert!(SESSIONS.get(&session_id).is_none(), "sanity check: session must not already exist");

        let first = initialize_session(session_id, base_options()).await;
        assert!(first.is_ok(), "expected Ok for an unrecognized session_id, got {first:?}");
        let first_session = SESSIONS.get(&session_id).expect("expected the session to now be registered").clone();

        // Reuse, not silent reconstruction: a bare "second call succeeds" proves
        // nothing — a freshly-constructed replacement WatchSession under the same
        // key would look identical from the outside. Arc::ptr_eq proves the SAME
        // underlying WatchSession object survived the second call rather than
        // being silently replaced.
        let second = initialize_session(session_id, base_options()).await;
        assert!(second.is_ok(), "expected Ok on reuse, got {second:?}");
        let second_session = SESSIONS.get(&session_id).expect("expected the session still registered");
        assert!(
            Arc::ptr_eq(&first_session, &second_session),
            "expected the second call to reuse the SAME WatchSession, not construct a new one under the same key"
        );
    }

    #[tokio::test]
    async fn extract_file_incremental_auto_vivifies_on_first_call_and_reuses_on_second() {
        let session_id = next_session_id();
        assert!(SESSIONS.get(&session_id).is_none(), "sanity check: session must not already exist");

        let first = extract_file_incremental("Widget.tsx".to_string(), session_id, base_options()).await;
        assert!(first.is_ok(), "expected Ok for an unrecognized session_id, got {first:?}");
        let first_session = SESSIONS.get(&session_id).expect("expected the session to now be registered").clone();

        let second = extract_file_incremental("Widget.tsx".to_string(), session_id, base_options()).await;
        assert!(second.is_ok(), "expected Ok on reuse, got {second:?}");
        let second_session = SESSIONS.get(&session_id).expect("expected the session still registered");
        assert!(
            Arc::ptr_eq(&first_session, &second_session),
            "expected the second call to reuse the SAME WatchSession, not construct a new one under the same key"
        );
    }

    /// A project directory holding one component, removed when dropped.
    struct Project(std::path::PathBuf);

    impl Project {
        fn with_button() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "caliper-binding-index-{}-{}",
                std::process::id(),
                next_session_id()
            ));
            std::fs::create_dir_all(&dir).expect("create the project directory");
            std::fs::write(
                dir.join("Button.tsx"),
                "export interface ButtonProps { /** The label. */ label: string; size?: 'sm' | 'lg' }\n\
                 export function Button(props: ButtonProps) { return null }\n",
            )
            .expect("write the component");
            Self(dir)
        }

        fn empty() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "caliper-binding-empty-{}-{}",
                std::process::id(),
                next_session_id()
            ));
            let lib = dir.join("node_modules/typescript/lib");
            std::fs::create_dir_all(&lib).expect("create the project directory");
            std::fs::write(
                dir.join("node_modules/typescript/package.json"),
                r#"{"name":"typescript","version":"5.9.3"}"#,
            )
            .expect("write the typescript manifest");
            for file in ["lib.es5.d.ts", "lib.dom.d.ts"] {
                std::fs::write(lib.join(file), "").expect("write a lib file");
            }
            Self(dir)
        }

        fn options(&self) -> JsExtractOptions {
            JsExtractOptions { src_dirs: vec![self.0.to_string_lossy().into_owned()], ..base_options() }
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[tokio::test]
    async fn the_index_names_the_same_components_and_diagnostics_as_the_full_output() {
        let project = Project::with_button();
        let full = initialize_session(next_session_id(), project.options()).await.expect("full output");
        let full: serde_json::Value = serde_json::from_str(&full).expect("full output is JSON");
        let index = initialize_session_index(next_session_id(), project.options()).await.expect("index");
        let index: serde_json::Value = serde_json::from_str(&index).expect("index is JSON");

        let expected: serde_json::Map<String, serde_json::Value> = full["components"]
            .as_object()
            .expect("components")
            .iter()
            .map(|(key, entry)| {
                let wanted = serde_json::json!({
                    "filePath": entry["filePath"],
                    "displayName": entry["displayName"],
                    "exports": entry["exports"],
                });
                (key.clone(), wanted)
            })
            .collect();
        assert_eq!(expected.keys().collect::<Vec<_>>(), ["Button"]);
        assert_eq!(expected["Button"]["exports"], serde_json::json!([{ "name": "Button", "members": [] }]));
        assert_eq!(index["components"], serde_json::Value::Object(expected));
        assert_eq!(index["diagnostics"], full["diagnostics"]);
    }

    #[tokio::test]
    async fn the_index_leaves_the_props_to_session_docgen_info() {
        let project = Project::with_button();
        let session_id = next_session_id();
        let index = initialize_session_index(session_id, project.options()).await.expect("index");
        assert!(!index.contains("\"props\""), "the index carries no props: {index}");

        let docs = session_docgen_info(session_id, vec!["Button".into()]).await.expect("docgen info");
        let docs: serde_json::Value = serde_json::from_str(&docs).expect("docgen info is JSON");
        let props = docs["Button"]["props"].as_object().expect("props");
        assert_eq!(props.keys().cloned().collect::<Vec<_>>(), ["label", "size"]);
        close_session(session_id);
    }

    #[tokio::test]
    async fn a_component_slice_is_the_one_component_as_toon() {
        let project = Project::with_button();
        let session_id = next_session_id();
        initialize_session(session_id, project.options()).await.expect("initialize");

        let toon = session_component_toon(session_id, "Button".into()).await.expect("slice").expect("a component");
        assert!(toon.starts_with("component:Button:\n"), "{toon}");
        assert!(toon.contains("  props[2]{name,required,type,default,source,description}:\n"), "{toon}");
        assert!(toon.contains("\n    size,false,'sm'|'lg',\"\","), "a literal union is quoted: {toon}");
        assert!(!toon.contains("docgenComponents"), "one component, not the project's output: {toon}");
        close_session(session_id);
    }

    #[tokio::test]
    async fn a_component_slice_of_an_unknown_session_is_an_error() {
        let id = next_session_id();
        let err = session_component_toon(id, "Button".into()).await.expect_err("unknown session");
        assert_eq!(err.reason, format!("Unknown session {id}"));
    }

    #[tokio::test]
    async fn a_component_slice_of_an_unknown_key_in_a_known_session_is_none() {
        let project = Project::with_button();
        let session_id = next_session_id();
        initialize_session(session_id, project.options()).await.expect("initialize");
        assert_eq!(session_component_toon(session_id, "Missing".into()).await.expect("slice"), None);
        close_session(session_id);
    }

    // ── SPEC-BINDING-001 AC11: close_session on an unrecognized or
    // already-removed session_id returns normally, no error.

    #[test]
    fn close_session_on_an_unrecognized_or_already_closed_id_returns_normally() {
        let never_issued = next_session_id();
        close_session(never_issued);

        let pipeline_options = PipelineOptions::try_from(base_options()).expect("valid options");
        let valid_id = next_session_id();
        SESSIONS.insert(valid_id, Arc::new(WatchSession::new(pipeline_options)));
        close_session(valid_id);
        close_session(valid_id);
    }

    fn lazy_stats(session_id: u32) -> Option<caliper_docgen_core::pipeline::LazyStats> {
        live_session(session_id).expect("live session").lazy_stats()
    }

    #[tokio::test]
    async fn a_lazy_session_documents_a_component_when_asked_exactly_as_an_eager_one_does() {
        let dir = std::env::temp_dir().join(format!("caliper-lazy-{}-{}", std::process::id(), next_session_id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("Button.tsx"),
            "export function Button(props: { /** Label. */ label: string; size?: 'sm' | 'lg' }) { return null; }\n\
             export function Card(props: { title: string }) { return null; }\n",
        )
        .expect("write fixture");
        let options = |lazy: Option<bool>| JsExtractOptions {
            src_dirs: vec![dir.to_string_lossy().into_owned()],
            cache_dir: Some(dir.join("cache").to_string_lossy().into_owned()),
            lazy,
            // These hold the structural session's own answers, which the checker's would replace within its wait.
            checker: Some(false),
            semantic_wait_ms: None,
            semantic_wait_empty_ms: None,
            ..base_options()
        };

        let eager = create_session(options(None)).expect("eager session");
        let lazy = create_session(options(Some(true))).expect("lazy session");
        let eager_output = initialize_session(eager, options(None)).await.expect("eager initialize");
        let lazy_output = initialize_session(lazy, options(Some(true))).await.expect("lazy initialize");

        assert!(eager_output.contains(r#""Button""#), "an eager session resolves everything up front");
        assert!(!lazy_output.contains(r#""Button""#), "a lazy session resolves nothing up front: {lazy_output}");
        let stats = lazy_stats(lazy).expect("lazy stats");
        assert_eq!((stats.components, stats.resolved), (2, 0));
        assert!(lazy_stats(eager).is_none());
        assert_eq!(live_session(lazy).expect("lazy session").component_keys(), ["Button", "Card"]);

        let keys = vec!["Button".to_owned(), "Missing".to_owned()];
        let from_eager = session_docgen_info(eager, keys.clone()).await.expect("eager docgen info");
        let from_lazy = session_docgen_info(lazy, keys).await.expect("lazy docgen info");
        assert_eq!(from_lazy, from_eager);
        assert!(from_lazy.contains(r#""label""#));
        assert_eq!(lazy_stats(lazy).expect("stats").resolved, 1, "Card was never asked for");

        close_session(eager);
        close_session(lazy);
        std::fs::remove_dir_all(&dir).expect("remove temp dir");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lazy_session_indexes_where_components_are_and_answers_with_their_diagnostics() {
        let dir = std::env::temp_dir().join(format!("caliper-index-{}-{}", std::process::id(), next_session_id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("Button.tsx"),
            "export function Button(props: { label: string }) { return null; }\n\
             export function Card(props: { title: string }) { return null; }\n",
        )
        .expect("write fixture");
        let options = |lazy: Option<bool>| JsExtractOptions {
            src_dirs: vec![dir.to_string_lossy().into_owned()],
            cache_dir: Some(dir.join("cache").to_string_lossy().into_owned()),
            lazy,
            // These hold the structural session's own answers, which the checker's would replace within its wait.
            checker: Some(false),
            semantic_wait_ms: None,
            semantic_wait_empty_ms: None,
            ..base_options()
        };

        let eager = create_session(options(None)).expect("eager session");
        let lazy = create_session(options(Some(true))).expect("lazy session");
        let from_eager = initialize_session_index(eager, options(None)).await.expect("eager index");
        let from_lazy = initialize_session_index(lazy, options(Some(true))).await.expect("lazy index");

        let components =
            |index: &str| serde_json::from_str::<serde_json::Value>(index).expect("json")["components"].clone();
        assert_eq!(components(&from_lazy), components(&from_eager));
        assert_eq!(components(&from_lazy)["Card"]["displayName"], "Card");
        assert_eq!(components(&from_lazy)["Card"]["exports"], serde_json::json!([{ "name": "Card", "members": [] }]));
        assert_eq!(lazy_stats(lazy).expect("stats").resolved, 0, "indexing resolves nothing");

        let keys = vec!["Card".to_owned(), "Missing".to_owned()];
        let lazy_answers: serde_json::Value =
            serde_json::from_str(&session_component_answers(lazy, keys.clone()).await.expect("lazy answers"))
                .expect("json");
        let eager_answers: serde_json::Value =
            serde_json::from_str(&session_component_answers(eager, keys).await.expect("eager answers")).expect("json");
        assert_eq!(lazy_answers, eager_answers);
        assert_eq!(lazy_answers["Card"]["docgenInfo"]["displayName"], "Card");
        assert_eq!(lazy_answers["Card"]["diagnostics"], serde_json::json!([]));
        assert_eq!(lazy_answers["Card"]["awaitsChecker"], false, "the binding decides, for both sessions alike");
        assert!(lazy_answers["Card"]["revision"].is_u64());
        assert!(lazy_answers.get("Missing").is_none());
        assert_eq!(lazy_stats(lazy).expect("stats").resolved, 1, "Button was never asked for");

        close_session(eager);
        close_session(lazy);
        std::fs::remove_dir_all(&dir).expect("remove temp dir");
    }

    fn component_keys_of(session_id: u32) -> Vec<String> {
        live_session(session_id).expect("session").component_keys()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn prefetching_resolves_the_named_components_in_a_lazy_session_only() {
        let dir = std::env::temp_dir().join(format!("caliper-warm-{}-{}", std::process::id(), next_session_id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        for name in ["A", "B", "C", "D"] {
            std::fs::write(
                dir.join(format!("{name}.tsx")),
                format!("export function {name}(props: {{ v: string }}) {{ return null; }}\n"),
            )
            .expect("write fixture");
        }
        let options = |lazy: Option<bool>| JsExtractOptions {
            src_dirs: vec![dir.to_string_lossy().into_owned()],
            cache_dir: Some(dir.join("cache").to_string_lossy().into_owned()),
            lazy,
            // These hold the structural session's own answers, which the checker's would replace within its wait.
            checker: Some(false),
            semantic_wait_ms: None,
            semantic_wait_empty_ms: None,
            ..base_options()
        };
        let eager = create_session(options(None)).expect("eager session");
        let lazy = create_session(options(Some(true))).expect("lazy session");
        initialize_session_index(eager, options(None)).await.expect("eager index");
        initialize_session_index(lazy, options(Some(true))).await.expect("lazy index");

        let keys = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        let all = component_keys_of(lazy);
        assert_eq!(all.len(), 4, "{all:?}");

        assert_eq!(session_prefetch(lazy, Vec::new()).await.expect("nothing to prefetch"), 0);
        assert_eq!(lazy_stats(lazy).expect("stats").resolved, 0);
        assert_eq!(session_prefetch(lazy, all[..2].to_vec()).await.expect("prefetch"), 2);
        assert_eq!(lazy_stats(lazy).expect("stats").resolved, 2);
        assert_eq!(session_prefetch(lazy, keys(&["NoSuchComponent"])).await.expect("unknown key"), 0);
        assert_eq!(session_prefetch(lazy, all.clone()).await.expect("the rest"), 4);
        assert_eq!(lazy_stats(lazy).expect("stats").resolved, 4);
        assert_eq!(session_prefetch(eager, all.clone()).await.expect("eager"), 0);
        assert_eq!(session_prefetch(9_999_999, all).await.expect("unknown"), 0);
        // Neither session has the checker, so there is nothing to wait for and nothing that settles.
        assert!(!session_checker_settled(lazy, keys(&["A"]), 0).await.expect("no checker"));
        assert!(!session_checker_settled(9_999_999, keys(&["A"]), 0).await.expect("unknown"));

        close_session(eager);
        close_session(lazy);
        std::fs::remove_dir_all(&dir).expect("remove temp dir");
    }

    #[tokio::test]
    async fn extract_all_extracts_components_and_validates_options() {
        let project = Project::with_button();
        let json = extract_all(project.options()).await.expect("extract_all succeeds");
        let output: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(output["schemaVersion"], caliper_docgen_core::types::SCHEMA_VERSION);
        let button = &output["components"]["Button"];
        assert_eq!(button["displayName"], "Button");
        assert_eq!(button["exports"], serde_json::json!([{ "name": "Button", "members": [] }]));

        let mut bad = project.options();
        bad.html_attributes = Some("invalid".into());
        let err = extract_all(bad).await.expect_err("invalid htmlAttributes must error");
        assert_eq!(err.reason, "htmlAttributes is 'invalid', expected \"curated\", \"full\" or \"none\"");
    }

    #[tokio::test]
    async fn extract_all_leaves_out_components_named_by_exclude_prefixes() {
        let project = Project::with_button();
        std::fs::write(
            project.0.join("InternalPanel.tsx"),
            "export function InternalPanel(props: { open: boolean }) { return null }\n",
        )
        .expect("write the excluded component");
        let names = |json: String| -> Vec<String> {
            let output: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
            output["components"].as_object().expect("components").keys().cloned().collect()
        };
        let base = JsExtractOptions { checker: Some(false), cache: Some(false), ..project.options() };
        let all = extract_all(JsExtractOptions { checker: Some(false), cache: Some(false), ..project.options() })
            .await
            .expect("extract_all succeeds");
        assert_eq!(names(all), ["Button".to_owned(), "InternalPanel".to_owned()]);
        let kept = extract_all(JsExtractOptions { exclude_prefixes: Some(vec!["Internal".into()]), ..base })
            .await
            .expect("extract_all succeeds");
        assert_eq!(names(kept), ["Button".to_owned()]);
    }

    #[test]
    fn resolution_config_queries_report_project_configs_and_handle_unknown_sessions() {
        let unknown = next_session_id();
        assert_eq!(resolution_config_files(unknown), Vec::<String>::new());
        assert!(!is_resolution_config(unknown, "tsconfig.json".into()));

        let project = Project::with_button();
        let src = project.0.join("src");
        std::fs::create_dir_all(&src).expect("create src dir");
        std::fs::write(src.join("Button.tsx"), "export function Button() { return null }\n").expect("write Button");
        let tsconfig = project.0.join("tsconfig.json");
        let pkg = project.0.join("package.json");
        std::fs::write(&tsconfig, r#"{"compilerOptions":{}}"#).expect("write tsconfig");
        std::fs::write(&pkg, r#"{"name":"fixture"}"#).expect("write package.json");

        let id = create_session(JsExtractOptions {
            src_dirs: vec![src.to_string_lossy().into_owned()],
            checker: Some(false),
            ..base_options()
        })
        .expect("session");
        let files = resolution_config_files(id);
        let canonical_tsconfig =
            caliper_docgen_core::canonical_path::canonicalize(Utf8Path::from_path(&tsconfig).expect("utf8"))
                .expect("canonical tsconfig")
                .to_string();
        let canonical_pkg = caliper_docgen_core::canonical_path::canonicalize(Utf8Path::from_path(&pkg).expect("utf8"))
            .expect("canonical pkg")
            .to_string();
        assert!(files.contains(&canonical_tsconfig), "expected tsconfig in {files:?}");
        assert!(files.contains(&canonical_pkg), "expected package.json in {files:?}");
        assert!(is_resolution_config(id, tsconfig.to_string_lossy().into_owned()));
        assert!(is_resolution_config(id, pkg.to_string_lossy().into_owned()));
        assert!(!is_resolution_config(id, src.join("Button.tsx").to_string_lossy().into_owned()));

        close_session(id);
        assert_eq!(resolution_config_files(id), Vec::<String>::new());
        assert!(!is_resolution_config(id, tsconfig.to_string_lossy().into_owned()));
    }

    #[test]
    fn session_cancel_is_a_safe_noop_for_live_closed_and_unknown_sessions() {
        let unknown = next_session_id();
        session_cancel(unknown, vec!["Button".into()]);

        let project = Project::with_button();
        let id = create_session(JsExtractOptions { checker: Some(false), lazy: Some(true), ..project.options() })
            .expect("session");
        session_cancel(id, vec!["Button".into()]);
        close_session(id);
        session_cancel(id, vec!["Button".into()]);
    }

    /// A project whose `Widget` and `Other` take `Made` from `types.ts`, and `Plain` makes its own.
    struct CheckedProject {
        root: std::path::PathBuf,
    }

    impl CheckedProject {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!("caliper-binding-{}-{nanos}", std::process::id()));
            let root = std::fs::create_dir_all(root.join("src")).map(|()| root.canonicalize().unwrap()).unwrap();
            std::fs::write(
                root.join("tsconfig.json"),
                r#"{ "compilerOptions": { "jsx": "preserve", "strict": true } }"#,
            )
            .unwrap();
            std::fs::write(root.join("package.json"), "{}").unwrap();
            let project = Self { root };
            project.write(
                "types.ts",
                "export const make = () => ({ size: 1 });\nexport type Made = ReturnType<typeof make>;\n",
            );
            for name in ["Widget", "Other"] {
                let source = format!(
                    "import type {{ Made }} from './types';\nexport function {name}(props: {{ made: Made }}) {{ return null; }}\n"
                );
                project.write(&format!("{name}.tsx"), &source);
            }
            project.write(
                "Plain.tsx",
                "const make = () => ({ plain: true });\nexport function Plain(props: { made: ReturnType<typeof make> }) { return null; }\n",
            );
            project
        }

        fn write(&self, file: &str, source: &str) {
            std::fs::write(self.root.join("src").join(file), source).unwrap();
        }

        fn options(&self) -> JsExtractOptions {
            JsExtractOptions {
                src_dirs: vec![self.root.join("src").to_str().unwrap().to_owned()],
                tsconfig_path: Some(self.root.join("tsconfig.json").to_str().unwrap().to_owned()),
                cache: Some(false),
                semantic_wait_ms: Some(30_000),
                ..base_options()
            }
        }

        /// What `extract` with the checker gives for the files as they are now, as JSON with `stats` set aside.
        fn cold(&self) -> serde_json::Value {
            // The whole-project run blocks on a runtime of its own, which a thread under the test's cannot start.
            let (root, options) = (self.root.clone(), self.options());
            std::thread::spawn(move || Self::cold_in(root, options)).join().unwrap()
        }

        fn cold_in(root: std::path::PathBuf, options: JsExtractOptions) -> serde_json::Value {
            let options = PipelineOptions::try_from(options).unwrap();
            let mut output = caliper_docgen_core::pipeline::extract(&options);
            let cx = caliper_docgen_core::types::options::CollapseContext::of(&options);
            let root = camino::Utf8PathBuf::from_path_buf(root).unwrap();
            let mut request = caliper_docgen_semantic::SemanticRequest::new(
                root.clone(),
                caliper_docgen_semantic::targets_collapsing(&output, cx),
            );
            request.tsconfig = Some(root.join("tsconfig.json"));
            caliper_docgen_core::types::semantic::merge_semantic_in(
                &mut output,
                caliper_docgen_semantic::resolve(request),
                caliper_docgen_core::types::semantic::ResolverFacts::Used,
                cx,
            );
            without_stats(serde_json::to_value(&output).unwrap())
        }
    }

    impl Drop for CheckedProject {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).ok();
        }
    }

    fn without_stats(mut output: serde_json::Value) -> serde_json::Value {
        output.as_object_mut().unwrap().remove("stats");
        output
    }

    async fn held(id: u32, options: JsExtractOptions) -> serde_json::Value {
        without_stats(serde_json::from_str(&initialize_session(id, options).await.unwrap()).unwrap())
    }

    #[tokio::test]
    async fn every_output_of_an_eager_session_with_the_checker_is_what_a_cold_extract_gives() {
        let project = CheckedProject::new();
        let id = create_session(project.options()).unwrap();
        let structural = held(id, project.options()).await;

        // Structural until the checker is asked, then exactly what `extract` gives.
        assert_ne!(structural, project.cold());
        let update: serde_json::Value =
            serde_json::from_str(&session_refine(id).await.unwrap().expect("the checker answered")).unwrap();
        assert_eq!(update["updatedKeys"], serde_json::json!(["Other", "Plain", "Widget"]));
        assert_eq!(held(id, project.options()).await, project.cold(), "the first output");
        assert_eq!(session_refine(id).await.unwrap(), None, "nothing is left to ask");

        // An edit to the file two components read: every component is asked again, since the structural pass cannot say
        // which checker programs the edit reached.
        project.write(
            "types.ts",
            "export const make = () => ({ size: 'one', unit: 'px' });\nexport type Made = ReturnType<typeof make>;\n",
        );
        let changed = extract_file_incremental(
            project.root.join("src/types.ts").to_str().unwrap().to_owned(),
            id,
            project.options(),
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&changed).unwrap()["updatedKeys"],
            serde_json::json!(["Other", "Widget"])
        );
        assert_ne!(held(id, project.options()).await, project.cold(), "between the two outputs of a change");
        let update: serde_json::Value =
            serde_json::from_str(&session_refine(id).await.unwrap().expect("the checker answered")).unwrap();
        assert_eq!(update["updatedKeys"], serde_json::json!(["Other", "Plain", "Widget"]));
        assert_eq!(held(id, project.options()).await, project.cold(), "the output after an edit to a dependency");

        // A removal leaves nothing of the component behind.
        std::fs::remove_file(project.root.join("src/Widget.tsx")).unwrap();
        extract_file_incremental(
            project.root.join("src/Widget.tsx").to_str().unwrap().to_owned(),
            id,
            project.options(),
        )
        .await
        .unwrap();
        let update: serde_json::Value =
            serde_json::from_str(&session_refine(id).await.unwrap().expect("the checker answered")).unwrap();
        assert_eq!(update["updatedKeys"], serde_json::json!(["Other", "Plain"]));
        assert_eq!(held(id, project.options()).await, project.cold(), "the output after a removal");

        let docgen: serde_json::Value =
            serde_json::from_str(&session_docgen_info(id, vec!["Other".into()]).await.unwrap()).unwrap();
        assert_eq!(docgen["Other"]["props"]["made"]["type"]["name"], "{ size: string; unit: string }");
        close_session(id);
    }

    #[tokio::test]
    async fn a_session_without_the_checker_has_nothing_to_refine() {
        let project = CheckedProject::new();
        let id = create_session(JsExtractOptions { checker: Some(false), ..project.options() }).unwrap();
        initialize_session(id, project.options()).await.unwrap();

        assert_eq!(session_refine(id).await.unwrap(), None);
        close_session(id);
    }

    // ── ADR 0005: every session export contains a panic and leaves the session working (the sibling of the
    // extract_all / initialize_session / extract_file_incremental tests above, for the exports without a sentinel).

    fn arm(export: &'static str, session_id: u32) {
        ARMED_PANICS.lock().unwrap_or_else(PoisonError::into_inner).push((export, session_id));
    }

    /// Whether the hook armed for `export` on `session_id` was reached: it is taken when it fires.
    fn fired(export: &'static str, session_id: u32) -> bool {
        !ARMED_PANICS.lock().unwrap_or_else(PoisonError::into_inner).contains(&(export, session_id))
    }

    fn contained(export: &str) -> String {
        format!("{export} panicked: simulated {export} panic (test-only hook)")
    }

    #[tokio::test]
    async fn a_panic_inside_a_session_export_is_the_error_it_names_and_the_session_keeps_answering() {
        let project = Project::with_button();
        let options = || JsExtractOptions { checker: Some(false), ..project.options() };
        let keys = || vec!["Button".to_owned()];
        let eager = create_session(options()).expect("eager session");
        let lazy = create_session(JsExtractOptions { lazy: Some(true), ..options() }).expect("lazy session");
        let revision = |update: String| serde_json::from_str::<serde_json::Value>(&update).unwrap()["revision"].clone();
        initialize_session(eager, options()).await.unwrap();
        initialize_session(lazy, options()).await.unwrap();

        for session in [eager, lazy] {
            let before = initialize_session_index(session, options()).await.unwrap();
            arm("initialize_session_index", session);
            let err = initialize_session_index(session, options()).await.expect_err("the panic is an error");
            assert_eq!(err.reason, contained("initialize_session_index"), "session {session}");
            assert_eq!(initialize_session_index(session, options()).await.unwrap(), before, "session {session}");

            let before = session_docgen_info(session, keys()).await.unwrap();
            arm("session_docgen_info", session);
            let err = session_docgen_info(session, keys()).await.expect_err("the panic is an error");
            assert_eq!(err.reason, contained("session_docgen_info"), "session {session}");
            assert_eq!(session_docgen_info(session, keys()).await.unwrap(), before, "session {session}");
            assert!(before.contains(r#""label""#), "the answer after the panic is the component: {before}");

            let before = session_component_answers(session, keys()).await.unwrap();
            arm("session_component_answers", session);
            let err = session_component_answers(session, keys()).await.expect_err("the panic is an error");
            assert_eq!(err.reason, contained("session_component_answers"), "session {session}");
            assert_eq!(session_component_answers(session, keys()).await.unwrap(), before, "session {session}");

            let before = session_component_toon(session, "Button".into()).await.unwrap();
            arm("session_component_toon", session);
            let err = session_component_toon(session, "Button".into()).await.expect_err("the panic is an error");
            assert_eq!(err.reason, contained("session_component_toon"), "session {session}");
            assert_eq!(session_component_toon(session, "Button".into()).await.unwrap(), before, "session {session}");
            assert!(before.is_some(), "session {session}");

            arm("session_refine", session);
            let err = session_refine(session).await.expect_err("the panic is an error");
            assert_eq!(err.reason, contained("session_refine"), "session {session}");
            assert_eq!(
                session_refine(session).await.unwrap(),
                None,
                "no checker: nothing to refine, session {session}"
            );

            let before = revision(ensure_fresh(session).await.unwrap());
            arm("ensure_fresh", session);
            let err = ensure_fresh(session).await.expect_err("the panic is an error");
            assert_eq!(err.reason, contained("ensure_fresh"), "session {session}");
            assert_eq!(revision(ensure_fresh(session).await.unwrap()), before, "session {session}");
        }

        // Only a lazy session resolves anything to prefetch.
        arm("session_prefetch", lazy);
        let err = session_prefetch(lazy, keys()).await.expect_err("the panic is an error");
        assert_eq!(err.reason, contained("session_prefetch"));
        assert_eq!(session_prefetch(lazy, keys()).await.unwrap(), 1);

        close_session(eager);
        close_session(lazy);
    }

    #[test]
    fn a_panic_inside_an_export_that_returns_no_error_is_contained_and_the_session_keeps_answering() {
        let project = Project::with_button();
        let src = project.0.join("src");
        std::fs::create_dir_all(&src).expect("create src dir");
        std::fs::write(src.join("Button.tsx"), "export function Button() { return null }\n").expect("write Button");
        let tsconfig = project.0.join("tsconfig.json");
        std::fs::write(&tsconfig, r#"{"compilerOptions":{}}"#).expect("write tsconfig");
        let tsconfig = caliper_docgen_core::canonical_path::canonicalize(Utf8Path::from_path(&tsconfig).expect("utf8"))
            .expect("canonical tsconfig")
            .to_string();
        let options = JsExtractOptions {
            src_dirs: vec![src.to_string_lossy().into_owned()],
            checker: Some(false),
            ..base_options()
        };
        let id = create_session(options).expect("session");
        let files = resolution_config_files(id);
        assert!(files.contains(&tsconfig), "{files:?}");
        assert!(is_resolution_config(id, tsconfig.clone()));

        arm("resolution_config_files", id);
        assert_eq!(resolution_config_files(id), Vec::<String>::new(), "the panic answers as an unknown session does");
        assert!(fired("resolution_config_files", id));
        assert_eq!(resolution_config_files(id), files);

        arm("is_resolution_config", id);
        assert!(!is_resolution_config(id, tsconfig.clone()), "the panic answers as an unknown session does");
        assert!(fired("is_resolution_config", id));
        assert!(is_resolution_config(id, tsconfig));

        arm("session_cancel", id);
        session_cancel(id, vec!["Button".into()]);
        assert!(fired("session_cancel", id), "the call reached the panic and returned");
        session_cancel(id, vec!["Button".into()]);

        close_session(id);
    }
}
