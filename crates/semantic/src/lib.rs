//! TypeScript 7.1 checker backend, on by default (ADR 0026; `--no-checker` turns it off).
//!
//! Asks TypeScript's checker for the props of each component the structural pass found, and hands
//! `caliper-docgen-core` a [`SemanticOutcome`] to merge (ADR 0006, ADR 0007). The checker is the `tsrs` crates, linked
//! in and run on threads of their own; it is always compiled in and enabled at run time. Any failure to start or
//! finish (a checker thread that cannot be spawned, a timeout) yields an outcome with no components and one
//! diagnostic, never an error: the structural result is complete on its own.
//!
//! This slice answers function components by the exports the extractor recorded for them (a name, `default`, or the
//! property of an exported component a sub-component is attached to); a generic one whose first type parameter
//! declares a default is read at that default (`instantiate`). Class components, overloaded components and union props
//! types keep their structural result and say why.

#![deny(missing_docs)]

mod asked;
mod checker;
mod component;
mod convert;
mod declared;
mod heap;
mod instantiate;
mod kept;
mod on_demand;
mod printed;
mod rpc;
mod stamps;

pub use heap::{HeapBudget, MAX_HEAP_BUDGET};
pub use on_demand::{OnDemand, OnDemandConfig, Snapshots};

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use caliper_docgen_core::types::ExtractionOutput;
use caliper_docgen_core::types::options::CollapseContext;
use caliper_docgen_core::types::semantic::{
    Layering, PropInterner, SemanticComponent, SemanticFallback, SemanticOutcome,
};
use camino::{Utf8Path, Utf8PathBuf};
use rustc_hash::FxHashMap;
use tokio::task::JoinSet;

use crate::checker::Backend;
use crate::component::Answer;
use crate::convert::Converter;
use crate::heap::{HEAP, Watch};
use crate::instantiate::Instantiation;
use crate::rpc::{CallError, REQUESTS, Rpc};

/// How many files are asked about at once, shared among the programs. A program's checker answers requests one at a
/// time; this keeps it from idling between them. Four per program is enough: more only queue behind the checker, and
/// sixteen measured slower and 100 to 150 MiB larger on Chakra's components (docs/gate-measurements.md).
const FILES_IN_FLIGHT: usize = 8;

/// The most threads the whole-project run converts the checker's answers on: past four, the checker's own thread is
/// the bound (measured on Chakra's components, docs/gate-measurements.md).
const CONVERTER_THREADS: usize = 4;

/// How many programs a whole-project run asks at once, each on a thread of the linked checker: a program's requests are
/// answered one at a time, and the checker's answering is what bounds the run (docs/gate-measurements.md).
const CHECKER_PROGRAMS: usize = 2;

/// The fewest files a program answers for: a project smaller than this asks one program, which builds no second checker
/// for a handful of components.
const MIN_FILES_PER_PROGRAM: usize = 32;

/// The file name an answer kept by [`resolve_cached`] has in the cache directory.
pub const KEPT_ANSWER_FILE: &str = kept::FILE;

/// A component the structural pass found.
pub use caliper_docgen_core::types::semantic::SemanticTarget as Target;

/// The components of `output`, in output order, each of whose props is converted.
pub fn targets_of(output: &ExtractionOutput) -> Vec<Target> {
    targets_with(output, None)
}

/// [`targets_of`] for an answer merged with `cx` ([`merge_semantic_in`](caliper_docgen_core::types::semantic::merge_semantic_in)
/// over this `output`): a prop the merge leaves to a collapsed layer is reported by name and `parent`, not converted
/// ([`Target::layering`]).
pub fn targets_collapsing(output: &ExtractionOutput, cx: CollapseContext) -> Vec<Target> {
    targets_with(output, Some(cx))
}

fn targets_with(output: &ExtractionOutput, cx: Option<CollapseContext>) -> Vec<Target> {
    output
        .components
        .iter()
        .map(|(key, entry)| Target {
            layering: cx.map(|cx| Layering::of(entry, cx)),
            key: key.clone(),
            file_path: entry.file_path.clone(),
            display_name: entry.display_name.clone(),
            exports: entry.exports.clone(),
            described: entry
                .props
                .values()
                .filter(|prop| !prop.description.is_empty())
                .map(|prop| prop.name.clone())
                .collect(),
            // Of `@types/react`'s props the whole-project merge keeps those the structural answer lists, as the
            // session does: relevance decided them there (ADR 0028, A2), so the checker reports those names and
            // converts no other DOM attribute. The expanded view (`collapseInheritedProps: none`) asks for all of them.
            react_wanted: if caliper_docgen_core::react_types::expanded(
                entry,
                cx.map_or_else(Default::default, |cx| cx.mode),
            ) {
                None
            } else {
                Some(caliper_docgen_core::react_types::visible_rows(entry).into_iter().collect())
            },
        })
        .collect()
}

/// What a run does with the memory and the checker's snapshot when it is done: free them, or leave them to the end of
/// the process.
///
/// Freeing a large project's converters, interner and snapshot one allocation at a time costs tens of milliseconds
/// that a process about to exit spends waiting for nothing. [`Teardown::OneShot`] is for that process alone (the CLI's
/// `extract`): it forgets what the run built instead of dropping it, and does not ask the checker to release its
/// snapshot, which the checker's shutdown takes down anyway. Anything that outlives the run (a watch, a Storybook
/// session, the binding, a command that keeps running) must use [`Teardown::Session`], which is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Teardown {
    /// The process ends when the run does: forget the run's memory and do not release its snapshot.
    OneShot,
    /// The process goes on: free the run's memory and release its snapshot.
    #[default]
    Session,
}

/// One whole-project request to the checker: the components to answer for, and how to ask. Built with
/// [`SemanticRequest::new`] and answered by [`resolve`].
#[derive(Debug, Clone)]
pub struct SemanticRequest {
    /// Where the checker finds `node_modules`: its working directory.
    pub project_root: Utf8PathBuf,
    /// A tsconfig whose compiler options the checker uses (read with `parseConfigFile`); with none, a default set.
    pub tsconfig: Option<Utf8PathBuf>,
    /// The components to ask about.
    pub targets: Vec<Target>,
    /// Bound on each request.
    pub request_timeout: Duration,
    /// Write every request and its answer here as JSON; the tests read it to count and inspect the calls a run makes.
    pub record_to: Option<Utf8PathBuf>,
    /// Ask the checker about a component's props, and about the members of each type, last to first. The answer must
    /// not change: no id the checker hands out, and so no order of queries, may show in it. The tests set this.
    pub reverse_queries: bool,
    /// How large the run's heap may grow before the checker is asked nothing more ([`HeapBudget`]); with none, the
    /// run is not bounded. [`SemanticRequest::new`] leaves it unset, and [`resolve`] and the calls beside it run
    /// under [`HeapBudget::machine`] when it is: an [`OnDemand`] session keeps its own bound instead.
    pub heap_budget: Option<HeapBudget>,
    teardown: Teardown,
}

impl SemanticRequest {
    /// A request for `targets` under `project_root`, with a 60 second timeout and no tsconfig.
    pub fn new(project_root: Utf8PathBuf, targets: Vec<Target>) -> Self {
        Self {
            project_root,
            tsconfig: None,
            targets,
            request_timeout: Duration::from_secs(60),
            record_to: None,
            reverse_queries: false,
            heap_budget: None,
            teardown: Teardown::Session,
        }
    }

    /// The request with `teardown` as what the run does with its memory and snapshot when done ([`Teardown`]).
    #[must_use]
    pub fn with_teardown(mut self, teardown: Teardown) -> Self {
        self.teardown = teardown;
        self
    }
}

/// Resolves the request's components with the checker. Blocks; builds its own runtime, so it must not be called from
/// inside one. The runtime has up to four threads: the built-in checker answers two programs at once, each on a thread
/// of its own, and while it does, the answers it gave the other files in flight are read and converted on these.
///
/// The run's heap is bounded by the request's [`HeapBudget`], or [`HeapBudget::machine`] when it sets none: past it,
/// the components not yet answered keep their structural result, with one warning that says how many.
pub fn resolve(request: SemanticRequest) -> SemanticOutcome {
    resolve_noting(request, None)
}

/// [`resolve`], with the answer kept in `cache_dir` for the next run over the same request: a run whose checker would
/// read the disk exactly as the last one did gets the last one's answer without starting the checker. Every question
/// that checker asked of the file system (each file it read or looked for, each directory it listed, the tsconfig and
/// what it extends) is asked again first, and any different answer, a new file where it found none included, discards
/// the kept answer whole; so does another build of Caliper or of the pinned checker, and another request. A request
/// that records its calls is answered as [`resolve`] answers it, and nothing is kept for it. The answer is the one
/// [`resolve`] gives, and it is written before the call returns, whatever the request's [`Teardown`].
pub fn resolve_cached(request: SemanticRequest, cache_dir: &Utf8Path) -> SemanticOutcome {
    resolve_cached_early(request, cache_dir, None)
}

/// [`resolve_cached`] over the checker's session when `early` ([`start_early`]) was opened for this request's project,
/// tsconfig and timeout, its programs rooted at the request's files, or brought to them when they were not
/// (`updateSnapshot`); it is dropped otherwise, and when the kept answer is used.
pub fn resolve_cached_early(
    request: SemanticRequest,
    cache_dir: &Utf8Path,
    early: Option<EarlyStart>,
) -> SemanticOutcome {
    if request.record_to.is_some() {
        discard(early);
        return resolve(request);
    }
    let file = cache_dir.join(kept::FILE);
    let key = kept::request_key(&request);
    let started = std::time::Instant::now();
    if let Some(outcome) = kept::load(&file, key, &request.project_root, request.tsconfig.as_deref()) {
        discard(early);
        tracing::debug!(ms = started.elapsed().as_millis() as u64, "the checker's kept answer still holds");
        return outcome;
    }
    // The answer saved below carries what the run read: a program that did not note its reads cannot be used.
    let noted = early.as_ref().is_some_and(|early| early.reads.is_some());
    let early = fitting(early, &request, noted);
    let reads = early.as_ref().and_then(|early| early.reads.clone()).unwrap_or_default();
    let outcome = resolve_with(request, Some(reads.clone()), early);
    kept::save(&file, key, &reads, &outcome);
    outcome
}

/// [`resolve`] over the session an early start opened ([`start_early`]) when it was opened for this request's project,
/// tsconfig and timeout, and as [`resolve`] does otherwise.
pub fn resolve_early(request: SemanticRequest, early: Option<EarlyStart>) -> SemanticOutcome {
    // Early programs are opened without a recording.
    let early = fitting(early, &request, request.record_to.is_none());
    resolve_with(request, None, early)
}

/// `early` when `usable` and it [`fits`](EarlyStart::fits) `request`'s setup; otherwise it is stopped and there is none.
fn fitting(early: Option<EarlyStart>, request: &SemanticRequest, usable: bool) -> Option<EarlyStart> {
    match early {
        Some(early) if usable && early.fits(request) => Some(early),
        other => {
            discard(other);
            None
        }
    }
}

/// What an early start opened: the checker and the programs rooted at `roots`, or the outcome its failure gives.
struct Opened {
    runtime: tokio::runtime::Runtime,
    checker: Backend,
    programs: Result<Vec<Arc<Rpc>>, SemanticOutcome>,
}

/// The checker started, and its program opened, on a thread of its own before the structural pass is done: the
/// program needs only the root files (the files of the exported components), the project root and the tsconfig. The run
/// that has its request takes it with [`resolve_cached_early`]: as it is when the root files are the same, with its
/// programs rooted at the request's files (`updateSnapshot`) when they differ, and rebuilt when that fails or the project,
/// tsconfig or timeout differ.
pub struct EarlyStart {
    handle: Option<std::thread::JoinHandle<Option<Opened>>>,
    project_root: Utf8PathBuf,
    tsconfig: Option<Utf8PathBuf>,
    timeout: Duration,
    roots: Vec<String>,
    reads: Option<Arc<kept::Reads>>,
}

/// Starts the checker over a program rooted at `roots` (the files of the components that export something, in the
/// order of the output) and opens it, on a thread of its own, for a run with `project_root`, `tsconfig` and
/// `timeout`; `keep` has it note what it reads for the kept answer. `None` when there is nothing to ask about.
pub fn start_early(
    project_root: Utf8PathBuf,
    tsconfig: Option<Utf8PathBuf>,
    timeout: Duration,
    roots: &[Utf8PathBuf],
    keep: bool,
) -> Option<EarlyStart> {
    if roots.is_empty() {
        return None;
    }
    let roots: Vec<String> = roots.iter().map(|file| file.to_string()).collect();
    let reads = keep.then(|| Arc::new(kept::Reads::default()));
    let (root, config, files, noting) = (project_root.clone(), tsconfig.clone(), roots.clone(), reads.clone());
    let handle = std::thread::Builder::new()
        .name("caliper-early".into())
        .spawn(move || {
            let threads = std::thread::available_parallelism().map_or(1, |count| count.get().min(CONVERTER_THREADS));
            let runtime =
                tokio::runtime::Builder::new_multi_thread().worker_threads(threads).enable_all().build().ok()?;
            let programs = CHECKER_PROGRAMS.min(files.len().div_ceil(MIN_FILES_PER_PROGRAM)).max(1);
            let checker = Backend::start_noting(&root, programs, noting).ok()?;
            let tsconfig = config.as_ref().map(|path| path.as_str());
            let count = checker.parallel_programs();
            let opened =
                runtime.block_on(Rpc::open_programs(checker.client(), timeout, tsconfig, &files, false, count));
            let programs = opened
                .map(|programs| programs.into_iter().map(Arc::new).collect())
                .map_err(|error| SemanticOutcome::unavailable(format!("the checker stopped answering: {error}")));
            Some(Opened { runtime, checker, programs })
        })
        .ok();
    Some(EarlyStart { handle, project_root, tsconfig, timeout, roots, reads })
}

impl EarlyStart {
    /// Whether it was opened for this request's project root, tsconfig and timeout: what its programs were built with
    /// and cannot be brought to. The root files are not part of it: [`reroot`] brings the programs to others.
    fn fits(&self, request: &SemanticRequest) -> bool {
        let fits = self.handle.is_some()
            && self.project_root == request.project_root
            && self.tsconfig == request.tsconfig
            && self.timeout == request.request_timeout;
        if !fits {
            tracing::debug!(
                same_root = self.project_root == request.project_root,
                same_tsconfig = self.tsconfig == request.tsconfig,
                same_timeout = self.timeout == request.request_timeout,
                "the session opened early is not the request's; opening it again"
            );
        }
        fits
    }
}

/// Stops an early start nobody will use, without waiting for it.
fn discard(early: Option<EarlyStart>) {
    let Some(handle) = early.and_then(|early| early.handle) else { return };
    std::thread::spawn(move || {
        if let Ok(Some(opened)) = handle.join() {
            opened.runtime.block_on(opened.checker.shutdown());
        }
    });
}

fn resolve_noting(request: SemanticRequest, reads: Option<Arc<kept::Reads>>) -> SemanticOutcome {
    resolve_with(request, reads, None)
}

/// What a run did with the session an early start opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taken {
    /// Its programs were rooted at the request's files already.
    Same,
    /// Its programs were brought to the request's files ([`reroot`]) without starting the checker again.
    Rooted,
    /// There was none, or it could not be used: the checker was started again.
    Rebuilt,
}

/// [`resolve_noting`], over the session an early start opened when there is one (it [`fits`](EarlyStart::fits)).
fn resolve_with(
    request: SemanticRequest,
    reads: Option<Arc<kept::Reads>>,
    early: Option<EarlyStart>,
) -> SemanticOutcome {
    resolve_taking(request, reads, early).0
}

/// [`resolve_with`], and what it did with the early session.
fn resolve_taking(
    mut request: SemanticRequest,
    reads: Option<Arc<kept::Reads>>,
    early: Option<EarlyStart>,
) -> (SemanticOutcome, Taken) {
    request.heap_budget.get_or_insert_with(HeapBudget::machine);
    let teardown = request.teardown;
    let files = root_files(&request);
    let early = early.and_then(|early| {
        let roots = early.roots;
        early.handle.and_then(|handle| handle.join().ok().flatten()).map(|opened| (roots, opened))
    });
    if let Some((early_roots, opened)) = early {
        let Opened { runtime, checker, programs } = opened;
        let same = early_roots == files;
        let adopted = match programs {
            Ok(programs) if same => Some((Ok(programs), Taken::Same)),
            Err(unavailable) if same => Some((Err(unavailable), Taken::Same)),
            // An early start that failed to open for other files did not fail for these: they are opened again.
            Err(_) => None,
            Ok(programs) if files.is_empty() => {
                drop(programs);
                None
            }
            Ok(programs) => match runtime.block_on(reroot(programs, &files)) {
                Ok(programs) => Some((Ok(programs), Taken::Rooted)),
                Err(error) => {
                    tracing::debug!(%error, "the session opened early could not be rooted at the request's files");
                    None
                }
            },
        };
        match adopted {
            Some((programs, taken)) => {
                tracing::debug!(
                    ?taken,
                    early_roots = early_roots.len(),
                    roots = files.len(),
                    "the session opened early is the request's"
                );
                let outcome = match programs {
                    Ok(programs) => runtime.block_on(async {
                        let started = std::time::Instant::now();
                        let answered = answer_opened(programs, &request, &files, started, &Lanes::of(taken)).await;
                        checker.shutdown().await;
                        answered
                    }),
                    Err(unavailable) => {
                        runtime.block_on(checker.shutdown());
                        unavailable
                    }
                };
                if teardown == Teardown::OneShot {
                    std::mem::forget(runtime);
                }
                return (outcome, taken);
            }
            None => runtime.block_on(checker.shutdown()),
        }
    }
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get().min(CONVERTER_THREADS));
    let built = tokio::runtime::Builder::new_multi_thread().worker_threads(threads).enable_all().build();
    let runtime = match built {
        Ok(runtime) => runtime,
        Err(error) => {
            let unavailable = SemanticOutcome::unavailable(format!("could not start an async runtime: {error}"));
            return (unavailable, Taken::Rebuilt);
        }
    };
    let outcome = runtime.block_on(run_noting(request, None, reads));
    if teardown == Teardown::OneShot {
        // Dropping the runtime waits for its threads to wind down.
        std::mem::forget(runtime);
    }
    (outcome, Taken::Rebuilt)
}

/// `old` rooted at `files` instead of the files they were opened over: each lane's snapshot is brought to them with
/// `updateSnapshot` (`reconfigurePrograms`), which reads every file as the snapshot holds it and parses only the roots
/// added; the checker works the program's files, globals and ambient declarations out again from the new roots, so a
/// file no root reaches any more declares nothing. The snapshots they replace are released, and the lanes' are the new
/// ones' own to release ([`Lanes::Each`]). Any failure is the caller's to answer by starting the checker again: no
/// answer is given from a partly rooted set.
async fn reroot(old: Vec<Arc<Rpc>>, files: &[String]) -> Result<Vec<Arc<Rpc>>, CallError> {
    let files: Arc<[String]> = files.into();
    let mut tasks = JoinSet::new();
    for (lane, rpc) in old.iter().enumerate() {
        let (rpc, files) = (rpc.clone(), files.clone());
        tasks.spawn(async move { (lane, rpc.rerooted(&files).await) });
    }
    let mut rooted: Vec<Option<Rpc>> = old.iter().map(|_| None).collect();
    while let Some(joined) = tasks.join_next().await {
        let (lane, updated) = joined.map_err(|error| CallError::Fatal(format!("a root update failed: {error}")))?;
        if let Some(slot) = rooted.get_mut(lane) {
            *slot = Some(updated?);
        }
    }
    let rooted: Option<Vec<Arc<Rpc>>> = rooted.into_iter().map(|rpc| rpc.map(Arc::new)).collect();
    let rooted = rooted.ok_or_else(|| CallError::Fatal("a lane was not rooted".to_string()))?;
    if let Some(first) = old.first() {
        first.release().await;
    }
    Ok(rooted)
}

/// Who releases the snapshots of the lanes beside the first.
enum Lanes {
    /// The first's session ([`Rpc::open_programs`]).
    OfFirst,
    /// Each lane's own, once ([`reroot`] made them apart); the flag says it was done.
    Each(std::sync::atomic::AtomicBool),
}

impl Lanes {
    fn of(taken: Taken) -> Self {
        match taken {
            Taken::Rooted => Self::Each(std::sync::atomic::AtomicBool::new(false)),
            Taken::Same | Taken::Rebuilt => Self::OfFirst,
        }
    }

    /// Releases the snapshots of the lanes beside the first, which nothing may ask after.
    async fn release_beside(&self, programs: &[Arc<Rpc>]) {
        match self {
            Self::OfFirst => {
                if let Some(first) = programs.first() {
                    first.release_lanes().await;
                }
            }
            Self::Each(released) => {
                if !released.swap(true, Ordering::Relaxed) {
                    for lane in programs.iter().skip(1) {
                        lane.release().await;
                    }
                }
            }
        }
    }
}

/// The exported targets by file, in first-seen order, and an outcome that already holds a fallback for each target
/// the checker cannot be asked about.
fn group_by_file(request: &SemanticRequest) -> (SemanticOutcome, FxHashMap<&Utf8Path, Vec<&Target>>, Vec<&Utf8Path>) {
    let mut outcome = SemanticOutcome::default();
    let mut by_file: FxHashMap<&Utf8Path, Vec<&Target>> = FxHashMap::default();
    let mut order: Vec<&Utf8Path> = Vec::new();
    for target in &request.targets {
        if target.exports.is_empty() {
            outcome.fallbacks.push(fallback_of(target, "not exported by its module"));
            continue;
        }
        let group = by_file.entry(target.file_path.as_path()).or_default();
        if group.is_empty() {
            order.push(target.file_path.as_path());
        }
        group.push(target);
    }
    (outcome, by_file, order)
}

/// Answers `request` with a checker started for it, asking `programs` programs at once, or by default as many as
/// [`CHECKER_PROGRAMS`] and the files allow ([`MIN_FILES_PER_PROGRAM`]).
#[cfg(test)]
async fn run(request: SemanticRequest, programs: Option<usize>) -> SemanticOutcome {
    run_noting(request, programs, None).await
}

/// [`run`], the linked checker noting what it reads in `reads` ([`kept`]).
async fn run_noting(
    request: SemanticRequest,
    programs: Option<usize>,
    reads: Option<Arc<kept::Reads>>,
) -> SemanticOutcome {
    if request.targets.iter().all(|target| target.exports.is_empty()) {
        return group_by_file(&request).0;
    }
    let files = group_by_file(&request).2.len();
    let programs = programs.unwrap_or_else(|| CHECKER_PROGRAMS.min(files.div_ceil(MIN_FILES_PER_PROGRAM))).max(1);
    let checker = match Backend::start_noting(&request.project_root, programs, reads) {
        Ok(checker) => checker,
        Err(reason) => return SemanticOutcome::unavailable(reason),
    };
    let outcome = answer_with(&checker, &request).await;
    checker.shutdown().await;
    outcome
}

/// The files of the request's exported targets, in first-seen order: the roots of the program that answers it.
fn root_files(request: &SemanticRequest) -> Vec<String> {
    group_by_file(request).2.iter().map(|file| file.to_string()).collect()
}

/// Answers the request's targets with a checker that is already running: one snapshot of as many programs rooted at
/// their files as the checker answers at once ([`Backend::parallel_programs`]), released once they are answered.
async fn answer_with(checker: &Backend, request: &SemanticRequest) -> SemanticOutcome {
    let files = root_files(request);
    if files.is_empty() {
        return group_by_file(request).0;
    }
    let started = std::time::Instant::now();
    let tsconfig = request.tsconfig.as_ref().map(|path| path.as_str());
    let count = checker.parallel_programs();
    let record = request.record_to.is_some();
    let opened = Rpc::open_programs(checker.client(), request.request_timeout, tsconfig, &files, record, count).await;
    let programs: Vec<Arc<Rpc>> = match opened {
        Ok(programs) => programs.into_iter().map(Arc::new).collect(),
        Err(error) => return SemanticOutcome::unavailable(format!("the checker stopped answering: {error}")),
    };
    answer_opened(programs, request, &files, started, &Lanes::OfFirst).await
}

/// Answers the request's targets over `programs`, opened for it at `started`, and releases them as its teardown says.
async fn answer_opened(
    programs: Vec<Arc<Rpc>>,
    request: &SemanticRequest,
    files: &[String],
    started: std::time::Instant,
    lanes: &Lanes,
) -> SemanticOutcome {
    tracing::debug!(
        program_ms = started.elapsed().as_millis() as u64,
        programs = programs.len(),
        "semantic program built"
    );
    let answered = answer_lanes(&programs, request, files, lanes).await;
    match request.teardown {
        Teardown::Session if !matches!(answered, Err(CallError::Timeout(_))) => {
            if let Some(first) = programs.first() {
                first.release().await;
            }
            lanes.release_beside(&programs).await;
        }
        // A timed-out lane may still be blocked inside the checker, and the caller shuts down the checker next anyway.
        Teardown::Session => {}
        // The checker's shutdown, next, takes the snapshot down with it.
        Teardown::OneShot => std::mem::forget(programs),
    }
    answered.unwrap_or_else(|error| SemanticOutcome::unavailable(format!("the checker stopped answering: {error}")))
}

/// Answers the request's targets on a snapshot whose programs are each rooted at `files` ([`root_files`]), one session
/// bound to each: a file is answered by one of them, the `n`th file by the `n % programs.len()`th. Each program has its
/// checker and its handles, so each has its own [`Converter`]; since every program holds the same files, each answers
/// a component as any other would, and the output does not depend on how the files are shared out. The snapshot is
/// left as it is, for the caller to keep or release.
async fn answer_on(
    programs: &[Arc<Rpc>],
    request: &SemanticRequest,
    files: &[String],
) -> Result<SemanticOutcome, CallError> {
    answer_lanes(programs, request, files, &Lanes::OfFirst).await
}

/// [`answer_on`] over lanes that `lanes` says how to release.
async fn answer_lanes(
    programs: &[Arc<Rpc>],
    request: &SemanticRequest,
    files: &[String],
    lanes: &Lanes,
) -> Result<SemanticOutcome, CallError> {
    let (mut outcome, by_file, order) = group_by_file(request);
    outcome.merge(session(programs, request, files, &by_file, &order, lanes).await?);
    Ok(outcome)
}

async fn session(
    programs: &[Arc<Rpc>],
    request: &SemanticRequest,
    files: &[String],
    by_file: &FxHashMap<&Utf8Path, Vec<&Target>>,
    order: &[&Utf8Path],
    lanes: &Lanes,
) -> Result<SemanticOutcome, CallError> {
    let started = std::time::Instant::now();
    let Some(rpc) = programs.first() else { return Ok(SemanticOutcome::default()) };
    let converters = Converter::lanes(programs, request.reverse_queries);
    let interner = Arc::new(PropInterner::default());
    // The files in order; each worker takes the next one when it is done with its last, so a program whose files take
    // longer answers fewer of them.
    let queue: VecDeque<Vec<Target>> = order
        .iter()
        .map(|file| by_file.get(file).into_iter().flatten().map(|target| (*target).clone()).collect())
        .collect();
    let queue = Arc::new(Mutex::new(queue));
    let watch = Arc::new(Watch::new(request.heap_budget));

    let mut tasks = JoinSet::new();
    for worker in 0..FILES_IN_FLIGHT {
        let lane = worker % programs.len();
        let (Some(rpc), Some(converter)) = (programs.get(lane), converters.get(lane)) else { continue };
        let (rpc, converter, queue, interner) = (rpc.clone(), converter.clone(), queue.clone(), interner.clone());
        let watch = watch.clone();
        tasks.spawn(HEAP.scope(watch.clone(), async move {
            let mut answered = Answered::default();
            loop {
                if watch.passed() {
                    return Ok(answered);
                }
                let next = queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pop_front();
                let Some(targets) = next else { return Ok(answered) };
                answered.append(answer_file(&rpc, &converter, &interner, &watch, targets).await?);
            }
        }));
    }

    let mut outcome = SemanticOutcome::default();
    let mut generic = Vec::new();
    let mut left = Vec::new();
    let mut failure = None;
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok(Ok(mut answered)) => {
                outcome.merge(std::mem::take(&mut answered.outcome));
                generic.append(&mut answered.generic);
                left.append(&mut answered.left);
            }
            Ok(Err(error)) => {
                failure = Some(error);
                tasks.abort_all();
            }
            // A panic inside a worker must not silently leave its components structural.
            Err(joined) if joined.is_panic() => {
                failure = Some(CallError::Fatal("a worker panicked".to_string()));
                tasks.abort_all();
            }
            // A cancelled task is one this loop aborted after a failure.
            Err(_cancelled) => {}
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    // The files no lane took before the heap passed its budget.
    let unasked = std::mem::take(&mut *queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    left.extend(unasked.into_iter().flatten().map(|target| target.key));
    let type_memo =
        converters.iter().map(Converter::memo_stats).fold((0, 0), |sum, (hits, misses)| (sum.0 + hits, sum.1 + misses));
    let mut converters = Some(converters);
    if !generic.is_empty() {
        // Every lane is done and nothing reads the converters' memos again: the instantiations are answered by a
        // program and converter of their own, so what the lanes built is freed before it is built, not after. This is
        // freed in a one-shot run too, where the end of the process would free it: it is the run's peak otherwise.
        drop(converters.take());
        lanes.release_beside(programs).await;
        let keys = generic.iter().map(|(target, _)| target.key.clone()).collect::<Vec<_>>();
        let instantiated = match watch.passed() {
            true => Err(CallError::OverBudget),
            false => {
                let (reverse, root) = (request.reverse_queries, &request.project_root);
                HEAP.scope(watch.clone(), instantiate::answer(rpc, files, root, &interner, reverse, generic)).await
            }
        };
        match instantiated {
            // A component answered after the heap passed may have met a refused request it read as an answer.
            // Its fallbacks stand: they name what the checker said, not the heap. Each keeps its mark, so a rejection
            // during instantiation stays transient through the merge.
            Ok(mut instantiated) if watch.passed() => {
                outcome.fallbacks.append(&mut instantiated.fallbacks);
                left.extend(instantiated.components.into_iter().map(|component| component.key));
            }
            Err(CallError::OverBudget) => left.extend(keys),
            Ok(mut instantiated) => {
                outcome.components.append(&mut instantiated.components);
                outcome.fallbacks.append(&mut instantiated.fallbacks);
                outcome.diagnostics.append(&mut instantiated.diagnostics);
            }
            Err(error) => return Err(error),
        }
    }
    // Left because the heap passed its budget, not because of anything about them: marked, so nothing keeps the outcome
    // as their answer.
    outcome.leave_unasked(left.iter().cloned());
    outcome.diagnostics.extend(watch.diagnostic(left));

    if let (Some(path), Some(recording)) = (&request.record_to, rpc.recording())
        && let Ok(json) = serde_json::to_string_pretty(&recording)
        && let Err(error) = std::fs::write(path, json)
    {
        tracing::warn!("could not write the recording to {path}: {error}");
    }
    // The requests on the snapshot answered from: a whole run's, its opening and any rooting anew included; on a
    // checker kept between answers, those since the snapshot was built or brought up to date.
    tracing::debug!(
        requests = ?rpc.calls(),
        files = files.len(),
        type_memo = ?type_memo,
        total_ms = started.elapsed().as_millis() as u64,
        heap_peak_mib = watch.peak() >> 20,
        heap_budget_mib = request.heap_budget.map(|budget| budget.bytes() >> 20),
        "semantic backend finished"
    );
    outcome.components.sort_by(|a, b| a.key.cmp(&b.key));
    outcome.fallbacks.sort_by(|a, b| a.key.cmp(&b.key));
    if request.teardown == Teardown::OneShot {
        std::mem::forget(converters);
        std::mem::forget(interner);
    }
    Ok(outcome)
}

/// What a lane answered: the components, the fallbacks, the generic components that come back apart to be answered
/// from their instantiations, and the keys of the components left structural because the heap passed its budget.
#[derive(Default)]
struct Answered {
    outcome: SemanticOutcome,
    generic: Vec<(Target, Instantiation)>,
    left: Vec<String>,
}

impl Answered {
    fn append(&mut self, mut other: Answered) {
        self.outcome.merge(std::mem::take(&mut other.outcome));
        self.generic.append(&mut other.generic);
        self.left.append(&mut other.left);
    }
}

/// The checker's verdict that `target` keeps its structural result: a fact about the component (not exported, not in
/// the program, a type the checker answered that cannot be read as props, an instantiation that does not form), kept
/// and stored like an answer.
pub(crate) fn fallback_of(target: &Target, reason: &str) -> SemanticFallback {
    SemanticFallback { key: target.key.clone(), reason: reason.to_string(), transient: false }
}

/// `target` keeps its structural result because the checker rejected a request about it: a panic, a stopped checker
/// or an answer it could not decode, none of which says anything about the component, so the fallback is
/// [`SemanticFallback::transient`]. Every `CallError::Rejected` a component meets goes through here, the
/// instantiation's included (`instantiate::answer`).
pub(crate) fn rejected_fallback_of(target: &Target, reason: &str) -> SemanticFallback {
    SemanticFallback { transient: true, ..fallback_of(target, reason) }
}

/// A fatal error aborts the run; a call the checker rejected only sends that component to its structural result. The
/// generic components come back apart, to be answered from their instantiations once every file is done. Before each
/// component the heap is read; once it is past the budget, the component in flight and the rest are left structural.
async fn answer_file(
    rpc: &Rpc,
    converter: &Converter,
    interner: &PropInterner,
    watch: &Watch,
    targets: Vec<Target>,
) -> Result<Answered, CallError> {
    let mut answered = Answered::default();
    let Some(first) = targets.first() else { return Ok(answered) };
    let module = match module_exports(rpc, first.file_path.as_str()).await {
        Ok(Some(module)) => module,
        Ok(None) => {
            answered
                .outcome
                .fallbacks
                .extend(targets.iter().map(|target| fallback_of(target, "not part of the checker's program")));
            return Ok(answered);
        }
        Err(CallError::Rejected(message)) => {
            let reason = format!("the checker rejected a request: {message}");
            answered.outcome.fallbacks.extend(targets.iter().map(|target| rejected_fallback_of(target, &reason)));
            return Ok(answered);
        }
        Err(CallError::OverBudget) => {
            answered.left.extend(targets.into_iter().map(|target| target.key));
            return Ok(answered);
        }
        Err(fatal) => return Err(fatal),
    };

    let Answered { outcome, generic, left } = &mut answered;
    for target in &targets {
        if watch.past() {
            left.push(target.key.clone());
            continue;
        }
        let requests = Arc::new(AtomicU64::new(0));
        let started = std::time::Instant::now();
        let answered =
            REQUESTS.scope(requests.clone(), component::props_of(rpc, converter, interner, &module, target)).await;
        tracing::debug!(
            component = %target.display_name,
            requests = requests.load(Ordering::Relaxed),
            ms = started.elapsed().as_millis() as u64,
            "semantic component answered"
        );
        let answered = match answered {
            // A conversion that met a refused request may have read it as an answer (a declaration it could not
            // read); only what was answered before the heap passed its budget is kept.
            Ok(_) if watch.passed() => Err(CallError::OverBudget),
            other => other,
        };
        match answered {
            Ok(Answer::Props(answered)) => {
                let component::Props { props, composes, whole, generated, omits, react, diagnostic } = *answered;
                outcome.components.push(SemanticComponent {
                    key: target.key.clone(),
                    props,
                    composes,
                    whole,
                    generated,
                    omits,
                    react,
                });
                outcome.diagnostics.extend(diagnostic);
            }
            Ok(Answer::Fallback(reason)) => outcome.fallbacks.push(fallback_of(target, &reason)),
            Ok(Answer::Instantiate(instantiation)) => generic.push((target.clone(), instantiation)),
            Err(CallError::Rejected(message)) => {
                let reason = format!("the checker rejected a request: {message}");
                outcome.fallbacks.push(rejected_fallback_of(target, &reason));
            }
            Err(CallError::OverBudget) => left.push(target.key.clone()),
            Err(fatal) => return Err(fatal),
        }
    }
    Ok(answered)
}

/// The module `file` is, as the checker reads it, with its exports; `None` when the file is not in its program.
async fn module_exports(rpc: &Rpc, file: &str) -> Result<Option<component::Module>, CallError> {
    let Some(symbol) = rpc.source_file_symbol(file).await? else { return Ok(None) };
    let exports = rpc.exports_of_module(&symbol.reference).await?;
    Ok(Some(component::Module { symbol, exports }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use caliper_docgen_core::pipeline::{PipelineOptions, extract};

    use super::*;

    /// A project of `files` components over shared types (a union, an interface base, an `Omit` in an intersection, a
    /// recursive alias) whose props all extend an interface the last file augments (`declare global`).
    fn shared_types_project(files: usize) -> (tempfile::TempDir, Utf8PathBuf) {
        let dir = tempfile::Builder::new().prefix("Programs").tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        std::fs::write(
            root.join("types.ts"),
            "export type Size = 'sm' | 'md' | 'lg';\n\
             export interface Base {\n  /** The id. */\n  id: string;\n  size?: Size;\n}\n\
             export type Tree = { label: string; children?: Tree[] };\n\
             export type Styled = Omit<Base, 'id'> & { tone?: 'a' | 'b'; onPick?: (value: Size) => void };\n\
             declare global { interface Augmented { fromTypes?: number } }\n",
        )
        .unwrap();
        for index in 0..files {
            let augments = if index + 1 == files {
                "declare global { interface Augmented { fromLastFile?: boolean } }\n"
            } else {
                ""
            };
            std::fs::write(
                root.join(format!("C{index}.tsx")),
                format!(
                    "import type {{ Base, Styled, Tree }} from './types';\n{augments}\
                     export interface C{index}Props extends Base, Augmented {{ own{index}: number; tree?: Tree; styled: Styled }}\n\
                     export function C{index}(props: C{index}Props) {{ return null; }}\n"
                ),
            )
            .unwrap();
        }
        (dir, root)
    }

    fn answered(root: &Utf8Path, programs: usize) -> SemanticOutcome {
        let output = extract(&PipelineOptions { src_dirs: vec![root.to_owned()], ..PipelineOptions::default() });
        let request = SemanticRequest::new(root.to_owned(), targets_of(&output));
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        runtime.block_on(run(request, Some(programs)))
    }

    /// A symbol's type is kept by the symbol, not by what it is named or where it is declared: two instantiations of
    /// one generic interface list a property of the same name and declaration, each a symbol of its own with its own
    /// type, and the second component, answered after the first on the same program, is not handed the first's type.
    #[test]
    fn a_kept_symbol_type_is_the_type_of_that_symbol() {
        let (_dir, root) = shared_types_project(0);
        std::fs::write(
            root.join("Boxes.tsx"),
            "interface Box<T> { value: T; label?: string }\n\
             export function Text(props: Box<string>) { return null; }\n\
             export function Count(props: Box<number>) { return null; }\n\
             export function Again(props: Box<string>) { return null; }\n",
        )
        .unwrap();

        let outcome = answered(&root, 1);

        let value = |key: &str| {
            let component = outcome.components.iter().find(|component| component.key == key).unwrap();
            component.props.iter().find(|prop| prop.name == "value").unwrap().prop_type.clone()
        };
        assert_eq!(value("Text"), caliper_docgen_core::types::PropType::String);
        assert_eq!(value("Count"), caliper_docgen_core::types::PropType::Number);
        assert_eq!(value("Again"), caliper_docgen_core::types::PropType::String);
    }

    /// Three programs on the built-in checker, each answering some of the files, give the answer one program gives:
    /// each holds every root file, so what one file declares (here a global augmentation in the last) reaches the
    /// components the other programs answer.
    #[test]
    fn several_programs_answer_as_one_does() {
        let (_dir, root) = shared_types_project(9);

        let one = answered(&root, 1);
        let three = answered(&root, 3);

        assert!(one.diagnostics.is_empty() && one.fallbacks.is_empty(), "{one:?}");
        assert_eq!(one.components.len(), 9);
        for component in &one.components {
            let names: Vec<&str> = component.props.iter().map(|prop| prop.name.as_str()).collect();
            assert!(names.contains(&"fromLastFile") && names.contains(&"fromTypes"), "{names:?}");
        }
        assert_eq!(one, three);
    }

    /// Stands in for the built-in checker's session: it initializes and makes a snapshot of as many programs as asked,
    /// and panics on any question about them, counting how many it was asked.
    struct Panicking {
        asked: Arc<std::sync::atomic::AtomicU32>,
    }

    impl checker::Served for Panicking {
        fn handle(&self, method: &str, params: &[u8]) -> Result<String, checker::Failure> {
            match method {
                "initialize" | "release" => Ok("null".to_string()),
                "createSnapshot" => {
                    let params: serde_json::Value = serde_json::from_slice(params).unwrap();
                    let count = params["createPrograms"].as_array().map_or(1, Vec::len);
                    let projects: Vec<_> =
                        (0..count).map(|n| serde_json::json!({ "id": format!("p{n}"), "handle": n + 1 })).collect();
                    Ok(serde_json::json!({ "snapshot": 1, "projects": projects }).to_string())
                }
                _ => {
                    self.asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    panic!("checker invariant broken")
                }
            }
        }

        fn discard(&self, _method: &str, _answer: &str) {}

        fn close(&self) {}
    }

    /// A whole-project run on two lanes whose checker panics: the lane that met it fails its file, the other lane
    /// stops, and the run gives every component its structural answer with one diagnostic, never a partial answer.
    #[test]
    fn a_panic_on_one_lane_fails_the_whole_run_to_the_structural_answer() {
        let (_dir, root) = shared_types_project(6);
        let output = extract(&PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() });
        let request = SemanticRequest::new(root.clone(), targets_of(&output));
        let asked = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let session = Panicking { asked: Arc::clone(&asked) };
        let checker = Backend::spawn(2, move || session).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();

        let outcome = runtime.block_on(answer_with(&checker, &request));

        assert!(outcome.components.is_empty(), "{:?}", outcome.components);
        assert_eq!(outcome.diagnostics.len(), 1, "{:?}", outcome.diagnostics);
        let message = &outcome.diagnostics[0].message;
        // Whichever lane's error the run meets first: the panic, the other lane's refusal after it, or a request that
        // was still queued on a lane that stopped.
        let reason = message.strip_prefix("TypeScript checker backend unavailable: the checker stopped answering: ");
        assert!(
            reason.is_some_and(|reason| [
                "panic: checker invariant broken",
                "the built-in checker stopped: a panic unwound through its session",
                "session shut down",
            ]
            .iter()
            .any(|said| reason.contains(said))),
            "{message}"
        );
        // Each lane met the panic at most once: none was asked again after it.
        assert!((1..=2).contains(&asked.load(std::sync::atomic::Ordering::Relaxed)));
        assert!(!checker.is_alive());
        runtime.block_on(checker.shutdown());
    }

    /// Stands in for the checker's session: makes snapshots, refuses every question about them, and counts the
    /// snapshots released.
    struct Refusing {
        released: Arc<std::sync::atomic::AtomicU32>,
    }

    impl checker::Served for Refusing {
        fn handle(&self, method: &str, params: &[u8]) -> Result<String, checker::Failure> {
            match method {
                "initialize" => Ok("null".to_string()),
                "release" => {
                    self.released.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Ok("null".to_string())
                }
                "createSnapshot" => {
                    let params: serde_json::Value = serde_json::from_slice(params).unwrap();
                    let count = params["createPrograms"].as_array().map_or(1, Vec::len);
                    let projects: Vec<_> =
                        (0..count).map(|n| serde_json::json!({ "id": format!("p{n}"), "handle": n + 1 })).collect();
                    Ok(serde_json::json!({ "snapshot": 1, "projects": projects }).to_string())
                }
                _ => Err(checker::Failure { message: "refused".to_string(), panicked: false }),
            }
        }

        fn discard(&self, _method: &str, _answer: &str) {}

        fn close(&self) {}
    }

    /// How many times a run under `teardown` asks the checker to release its snapshot.
    fn releases_under(teardown: Teardown) -> u32 {
        let (_dir, root) = shared_types_project(2);
        let output = extract(&PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() });
        let request = SemanticRequest::new(root, targets_of(&output)).with_teardown(teardown);
        let released = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let session = Refusing { released: Arc::clone(&released) };
        let checker = Backend::spawn(1, move || session).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        runtime.block_on(answer_with(&checker, &request));
        runtime.block_on(checker.shutdown());
        released.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A run that goes on after it (a session, the library) releases its snapshot, even when the checker failed it;
    /// one whose process ends with it does not wait for the release.
    #[test]
    fn only_a_session_run_releases_its_snapshot() {
        assert_eq!(releases_under(Teardown::Session), 1);
        assert_eq!(releases_under(Teardown::OneShot), 0);
        assert_eq!(Teardown::default(), Teardown::Session);
        assert_eq!(SemanticRequest::new(Utf8PathBuf::new(), Vec::new()).teardown, Teardown::Session);
    }

    /// A prop the converter keeps for later components is kept by what makes it, including which of its JSDoc was
    /// asked: a component whose structural pass already described `id` is not handed the description another asked for,
    /// and the one after it is not handed an empty one. The three are in one file, so they are answered in turn and the
    /// later ones find the first one's props kept.
    #[test]
    fn a_kept_prop_is_one_made_by_the_same_question() {
        let (_dir, root) = shared_types_project(0);
        let component = |name: &str| {
            format!(
                "export interface {name}Props extends Base {{ own: number }}\nexport function {name}(props: {name}Props) {{ return null; }}\n"
            )
        };
        let text = format!(
            "import type {{ Base }} from './types';\n{}{}{}",
            component("C0"),
            component("C1"),
            component("C2")
        );
        std::fs::write(root.join("All.tsx"), text).unwrap();
        let output = extract(&PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() });
        let mut targets = targets_of(&output);
        for target in &mut targets {
            target.described.clear();
        }
        if let Some(target) = targets.iter_mut().find(|target| target.key == "C1") {
            target.described.insert("id".to_string());
        }
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();

        let outcome = runtime.block_on(run(SemanticRequest::new(root.clone(), targets), Some(1)));

        let description = |key: &str| {
            let component = outcome.components.iter().find(|component| component.key == key).unwrap();
            component.props.iter().find(|prop| prop.name == "id").unwrap().description.clone()
        };
        assert_eq!(
            (description("C0"), description("C1"), description("C2")),
            ("The id.".into(), String::new(), "The id.".into())
        );
    }

    /// `root`'s components answered on two programs under `budget`.
    fn answered_under(root: &Utf8Path, budget: Option<HeapBudget>) -> SemanticOutcome {
        let output = extract(&PipelineOptions { src_dirs: vec![root.to_owned()], ..PipelineOptions::default() });
        let mut request = SemanticRequest::new(root.to_owned(), targets_of(&output));
        request.heap_budget = budget;
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        runtime.block_on(run(request, Some(2)))
    }

    /// The reads of [`a_run_past_its_heap_budget_leaves_the_rest_structural_with_one_warning`]'s meter.
    static READS: AtomicU64 = AtomicU64::new(0);

    /// A heap that grows by a byte at each read.
    fn growing() -> u64 {
        READS.fetch_add(1, Ordering::Relaxed)
    }

    /// A run whose heap passes its budget part way finishes: the components answered before keep the checker's answer,
    /// exactly as an unbounded run gives it, every other one is left to its structural result, and one warning names
    /// them all. Nothing reads the heap or asks the checker once it is past: the reads stop at the one that passed,
    /// plus at most one per lane that was reading at the same moment.
    #[test]
    fn a_run_past_its_heap_budget_leaves_the_rest_structural_with_one_warning() {
        let (_dir, root) = shared_types_project(24);
        // The reads a whole run makes, so the budget can be passed three quarters of the way through: eight lanes
        // answer the 24 files in three rounds, so the first round is done by then whatever order the lanes run in.
        let unbounded = answered_under(&root, Some(HeapBudget::metered(u64::MAX, growing)));
        assert_eq!(unbounded.components.len(), 24, "{unbounded:?}");
        let budget = READS.swap(0, Ordering::Relaxed) * 3 / 4;

        let outcome = answered_under(&root, Some(HeapBudget::metered(budget, growing)));

        let answered = outcome.components.len();
        assert!((1..24).contains(&answered), "{answered} of 24 answered");
        for component in &outcome.components {
            assert!(unbounded.components.contains(component), "{} differs", component.key);
        }
        assert!(outcome.fallbacks.is_empty(), "{:?}", outcome.fallbacks);
        assert!(outcome.is_degraded(), "a run that left components unasked is not kept");
        let [warning] = outcome.diagnostics.as_slice() else { panic!("{:?}", outcome.diagnostics) };
        let unasked = outcome.unavailable.as_ref().unwrap();
        for key in unbounded.components.iter().map(|component| &component.key) {
            let left = warning.affects.contains(key);
            assert_eq!(unasked.covers(key), left, "{key}: marked exactly when the warning names it");
        }
        assert_eq!(warning.severity, caliper_docgen_core::types::DiagnosticSeverity::Warning);
        assert!(warning.message.starts_with(&format!("{} component(s) kept their structural result", 24 - answered)));
        assert!(warning.message.contains("depends on timing"), "{}", warning.message);
        let mut all: Vec<&str> = outcome.components.iter().map(|component| component.key.as_str()).collect();
        all.extend(warning.affects.iter().map(String::as_str));
        all.sort_unstable();
        let mut expected: Vec<&str> = unbounded.components.iter().map(|component| component.key.as_str()).collect();
        expected.sort_unstable();
        assert_eq!(all, expected);
        let reads = READS.load(Ordering::Relaxed);
        assert!(reads <= budget + 1 + FILES_IN_FLIGHT as u64, "{reads} reads");
    }

    /// A budget the heap never reaches changes nothing: the answer is the unbounded one. The machine's budget is read
    /// against mimalloc's commit, which in this test binary (system allocator) is only mimalloc's own; the Chakra run
    /// in the PR shows the meter against a real heap.
    #[test]
    fn a_budget_never_reached_changes_nothing() {
        let (_dir, root) = shared_types_project(12);

        let bounded = answered_under(&root, Some(HeapBudget::machine()));
        let unbounded = answered_under(&root, None);

        assert!(bounded.diagnostics.is_empty() && bounded.fallbacks.is_empty(), "{bounded:?}");
        assert_eq!(bounded.components.len(), 12);
        assert_eq!(bounded, unbounded);
    }

    /// The request over every component `root` holds.
    fn request_over(root: &Utf8Path) -> SemanticRequest {
        let output = extract(&PipelineOptions { src_dirs: vec![root.to_owned()], ..PipelineOptions::default() });
        SemanticRequest::new(root.to_owned(), targets_of(&output))
    }

    /// `files` components over shared types, a generic component, and two files no component imports that each declare
    /// something global: a module that augments `Augmented`, and a script (`.d.ts`) that does.
    fn ambient_project(files: usize) -> (tempfile::TempDir, Utf8PathBuf) {
        let (dir, root) = shared_types_project(files);
        std::fs::write(
            root.join("Generic.tsx"),
            "import type { Augmented } from './Ambient';\n\
             export function Generic<T extends string>(props: { value: T; extra?: Augmented }) { return null; }\n",
        )
        .unwrap();
        std::fs::write(root.join("Ambient.ts"), "export interface Augmented { own?: number }\n").unwrap();
        std::fs::write(
            root.join("augment.ts"),
            "declare global { interface Augmented { fromAugmentModule?: string } }\nexport {};\n",
        )
        .unwrap();
        std::fs::write(root.join("ambient.d.ts"), "interface Augmented { fromAmbientScript?: string }\n").unwrap();
        (dir, root)
    }

    /// The answer a run gives when it takes `predicted` as the root files an early start opened its session over, and
    /// what it did with that session.
    fn answered_from_early(root: &Utf8Path, predicted: &[String]) -> (SemanticOutcome, Taken) {
        let request = request_over(root);
        let roots: Vec<Utf8PathBuf> = predicted.iter().map(Utf8PathBuf::from).collect();
        let early = start_early(root.to_owned(), None, request.request_timeout, &roots, false);
        resolve_taking(request.clone(), None, fitting(early, &request, true))
    }

    /// Every prop the components of `outcome` list, by component.
    fn prop_names(outcome: &SemanticOutcome) -> Vec<(String, Vec<String>)> {
        outcome
            .components
            .iter()
            .map(|component| (component.key.clone(), component.props.iter().map(|prop| prop.name.clone()).collect()))
            .collect()
    }

    /// The session an early start opened over `predicted` is rooted at the request's files, not opened again, and
    /// answers as a session opened over them does: whichever way the two lists differ, and with one lane or two.
    fn assert_rooted_as_fresh(files: usize, predicted: impl FnOnce(Vec<String>) -> Vec<String>) {
        let (_dir, root) = ambient_project(files);
        let fresh = resolve(request_over(&root));
        assert!(fresh.diagnostics.is_empty() && fresh.fallbacks.is_empty(), "{fresh:?}");
        let predicted = predicted(root_files(&request_over(&root)));
        assert_ne!(predicted, root_files(&request_over(&root)));

        let (outcome, taken) = answered_from_early(&root, &predicted);

        assert_eq!(taken, Taken::Rooted);
        assert_eq!(prop_names(&outcome), prop_names(&fresh));
        assert_eq!(outcome, fresh);
    }

    /// A root the request does not have declares nothing in the answer, a module that augments a global and a script
    /// that declares one alike: the early session had them in its program, the rooted one does not.
    #[test]
    fn a_session_opened_early_over_a_root_too_many_is_rooted_without_it() {
        for files in [6, 40] {
            assert_rooted_as_fresh(files, |mut roots| {
                let dir = roots[0].rsplit_once('/').map(|(dir, _)| dir.to_string()).unwrap();
                roots.push(format!("{dir}/augment.ts"));
                roots.insert(2, format!("{dir}/ambient.d.ts"));
                roots
            });
        }
        let (_dir, root) = ambient_project(6);
        let names: Vec<String> =
            prop_names(&resolve(request_over(&root))).into_iter().flat_map(|(_, props)| props).collect();
        assert!(!names.iter().any(|name| name.starts_with("fromA")), "{names:?}");
    }

    /// A root the early start did not have reaches the components, its global augmentation included.
    #[test]
    fn a_session_opened_early_over_a_root_too_few_is_rooted_with_it() {
        for files in [6, 40] {
            assert_rooted_as_fresh(files, |mut roots| {
                roots.pop();
                roots
            });
        }
        let (_dir, root) = ambient_project(6);
        let names: Vec<String> =
            prop_names(&resolve(request_over(&root))).into_iter().flat_map(|(_, props)| props).collect();
        assert!(names.iter().any(|name| name == "fromLastFile"), "{names:?}");
    }

    /// The same files in another order, and one in and one out at once.
    #[test]
    fn a_session_opened_early_over_the_roots_in_another_order_or_with_one_swapped_is_rooted() {
        for files in [6, 40] {
            assert_rooted_as_fresh(files, |mut roots| {
                roots.reverse();
                roots
            });
            assert_rooted_as_fresh(files, |mut roots| {
                let dir = roots[0].rsplit_once('/').map(|(dir, _)| dir.to_string()).unwrap();
                roots.remove(0);
                roots.push(format!("{dir}/augment.ts"));
                roots
            });
        }
    }

    /// The root files the request has are the ones the session was opened over: nothing is rooted or rebuilt.
    #[test]
    fn a_session_opened_early_over_the_roots_of_the_request_is_taken_as_it_is() {
        let (_dir, root) = ambient_project(6);
        let fresh = resolve(request_over(&root));

        let (outcome, taken) = answered_from_early(&root, &root_files(&request_over(&root)));

        assert_eq!(taken, Taken::Same);
        assert_eq!(outcome, fresh);
    }

    /// Rerooting an early session preserves ambient declaration files configured by the tsconfig, matching a fresh run.
    #[test]
    fn a_session_opened_early_preserves_configured_ambient_declarations_when_rerooted() {
        let dir = tempfile::Builder::new().prefix("EarlyAmbient").tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        std::fs::write(root.join("Button.tsx"), "export function Button(props: GlobalProps) { return null; }\n")
            .unwrap();
        std::fs::write(root.join("Card.tsx"), "export function Card(props: { title: string }) { return null; }\n")
            .unwrap();
        std::fs::write(root.join("ambient.d.ts"), "interface GlobalProps { ambient: string }\n").unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"strict":true,"jsx":"preserve"},"include":["*.tsx","*.d.ts"]}"#,
        )
        .unwrap();
        let tsconfig = Some(root.join("tsconfig.json"));
        let mut request = request_over(&root);
        request.tsconfig = tsconfig.clone();
        let fresh = resolve(request.clone());
        assert!(fresh.diagnostics.is_empty() && fresh.fallbacks.is_empty(), "{fresh:?}");

        let early = start_early(root.clone(), tsconfig, request.request_timeout, &[root.join("Button.tsx")], false);
        let (outcome, taken) = resolve_taking(request.clone(), None, fitting(early, &request, true));

        assert_eq!(taken, Taken::Rooted);
        assert_eq!(outcome, fresh);
        assert_eq!(
            prop_names(&outcome),
            vec![("Button".to_string(), vec!["ambient".to_string()]), ("Card".to_string(), vec!["title".to_string()]),]
        );
    }

    /// What the session was built with cannot be rooted anew: another tsconfig is a session opened again.
    #[test]
    fn a_session_opened_early_for_another_tsconfig_is_opened_again() {
        let (_dir, root) = ambient_project(6);
        let request = request_over(&root);
        let roots: Vec<Utf8PathBuf> = root_files(&request).into_iter().map(Utf8PathBuf::from).collect();
        std::fs::write(root.join("tsconfig.json"), "{}").unwrap();
        let early = start_early(root.clone(), Some(root.join("tsconfig.json")), request.request_timeout, &roots, false);

        let (outcome, taken) = resolve_taking(request.clone(), None, fitting(early, &request, true));

        assert_eq!(taken, Taken::Rebuilt);
        assert_eq!(outcome, resolve(request));
    }

    /// A session whose update fails (here, its snapshot was released) is not given a partial answer: the checker is
    /// started again and the answer is the one a run without an early start gives.
    #[test]
    fn a_session_that_cannot_be_rooted_is_opened_again() {
        let (_dir, root) = ambient_project(6);
        let request = request_over(&root);
        let mut predicted = root_files(&request);
        predicted.pop();
        let (project_root, timeout, files) = (root.clone(), request.request_timeout, predicted.clone());
        let handle = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().ok()?;
            let checker = Backend::start_noting(&project_root, 1, None).ok()?;
            let opened = runtime.block_on(Rpc::open_programs(checker.client(), timeout, None, &files, false, 1));
            let programs: Vec<Arc<Rpc>> = opened.ok()?.into_iter().map(Arc::new).collect();
            runtime.block_on(programs[0].release());
            Some(Opened { runtime, checker, programs: Ok(programs) })
        });
        let early = EarlyStart {
            handle: Some(handle),
            project_root: root.clone(),
            tsconfig: None,
            timeout: request.request_timeout,
            roots: predicted,
            reads: None,
        };

        let (outcome, taken) = resolve_taking(request.clone(), None, Some(early));

        assert_eq!(taken, Taken::Rebuilt);
        assert_eq!(outcome, resolve(request));
    }

    /// A flag a test can wait on, for a state another thread reaches: no polling loop, no sleep.
    #[derive(Default)]
    struct Flag {
        raised: std::sync::Mutex<bool>,
        changed: std::sync::Condvar,
    }

    impl Flag {
        fn raise(&self) {
            *self.raised.lock().unwrap() = true;
            self.changed.notify_all();
        }

        fn is_raised(&self) -> bool {
            *self.raised.lock().unwrap()
        }

        /// Blocks until raised or `timeout` passes; whether it is raised.
        fn wait(&self, timeout: Duration) -> bool {
            let guard = self.raised.lock().unwrap();
            *self.changed.wait_timeout_while(guard, timeout, |raised| !*raised).unwrap().0
        }
    }

    /// Stands in for the checker: numbers each snapshot a `createSnapshot` or `updateSnapshot` makes, refuses every
    /// question about them, and records which were released, the most alive at once, every request in the order
    /// handled and whether the session was closed.
    #[derive(Default)]
    struct Numbering {
        made: Arc<Mutex<Vec<u64>>>,
        released: Arc<Mutex<Vec<u64>>>,
        peak: Arc<AtomicU64>,
        handled: Arc<Mutex<Vec<String>>>,
        closed: Arc<Flag>,
        /// The snapshot whose rooting anew (`updateSnapshot` with `reconfigurePrograms`) is refused.
        refuse_rooting: Option<u64>,
    }

    impl checker::Served for Numbering {
        fn handle(&self, method: &str, params: &[u8]) -> Result<String, checker::Failure> {
            let value: serde_json::Value = serde_json::from_slice(params).unwrap_or_default();
            let refused = method == "updateSnapshot"
                && self.refuse_rooting.is_some()
                && value["snapshot"].as_u64() == self.refuse_rooting
                && value["changes"]["reconfigurePrograms"].is_array();
            self.handled.lock().unwrap().push(if refused { "refused".to_string() } else { method.to_string() });
            match method {
                _ if refused => Err(checker::Failure { message: "refused".to_string(), panicked: false }),
                "initialize" => Ok("null".to_string()),
                "release" => {
                    let params: serde_json::Value = serde_json::from_slice(params).unwrap();
                    self.released.lock().unwrap().push(params["snapshot"].as_u64().unwrap());
                    Ok("null".to_string())
                }
                "createSnapshot" | "updateSnapshot" => {
                    let params: serde_json::Value = serde_json::from_slice(params).unwrap();
                    let created =
                        params["changes"]["createPrograms"].as_array().or(params["createPrograms"].as_array());
                    let count = created.map_or(1, Vec::len);
                    let mut made = self.made.lock().unwrap();
                    let snapshot = made.len() as u64 + 1;
                    made.push(snapshot);
                    let alive = made.len() - self.released.lock().unwrap().len();
                    self.peak.fetch_max(alive as u64, Ordering::Relaxed);
                    let projects: Vec<_> = (0..count)
                        .map(|n| serde_json::json!({ "id": format!("p{snapshot}-{n}"), "handle": n + 1 }))
                        .collect();
                    Ok(serde_json::json!({ "snapshot": snapshot, "projects": projects }).to_string())
                }
                _ => Err(checker::Failure { message: "refused".to_string(), panicked: false }),
            }
        }

        fn discard(&self, _method: &str, _answer: &str) {}

        fn close(&self) {
            self.closed.raise();
        }
    }

    /// A run of `request` that takes an early session of 4 lanes a [`Numbering`] checker opened over all but the last of
    /// its files, refusing to root `refuse_rooting` anew; returns how the session was taken, and the checker as seen once
    /// its session closed (the run stops it, and its threads close the session on their own).
    fn through_an_early_fake(request: &SemanticRequest, refuse_rooting: Option<u64>) -> (Taken, Numbering) {
        let fake = Numbering { refuse_rooting, ..Numbering::default() };
        let seen = Numbering {
            made: fake.made.clone(),
            released: fake.released.clone(),
            peak: fake.peak.clone(),
            handled: fake.handled.clone(),
            closed: fake.closed.clone(),
            refuse_rooting,
        };
        let mut early_roots = root_files(request);
        early_roots.pop();
        let (timeout, files) = (request.request_timeout, early_roots.clone());
        let handle = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().ok()?;
            let checker = Backend::spawn(4, move || fake).ok()?;
            let opened = runtime.block_on(Rpc::open_programs(checker.client(), timeout, None, &files, false, 4));
            let programs: Vec<Arc<Rpc>> = opened.ok()?.into_iter().map(Arc::new).collect();
            Some(Opened { runtime, checker, programs: Ok(programs) })
        });
        let early = EarlyStart {
            handle: Some(handle),
            project_root: request.project_root.clone(),
            tsconfig: None,
            timeout,
            roots: early_roots,
            reads: None,
        };

        let (_, taken) = resolve_taking(request.clone(), None, Some(early));

        seen.closed.wait(Duration::from_secs(10));
        (taken, seen)
    }

    /// Four lanes rooted anew in a session run: the old snapshots and the new ones are alive together only while the
    /// lanes are rooted (8 at the peak), and all 8 are released, once each, before the checker is stopped.
    #[test]
    fn four_lanes_rooted_anew_release_both_generations_once() {
        let (_dir, root) = shared_types_project(4);

        let (taken, seen) = through_an_early_fake(&request_over(&root), None);

        assert_eq!(taken, Taken::Rooted);
        let mut released = seen.released.lock().unwrap().clone();
        released.sort_unstable();
        assert_eq!(*seen.made.lock().unwrap(), (1..=8).collect::<Vec<u64>>());
        assert_eq!(released, (1..=8).collect::<Vec<u64>>());
        assert_eq!(seen.peak.load(Ordering::Relaxed), 8);
        assert!(seen.closed.is_raised());
    }

    /// A lane whose rooting is refused, whichever it is: the run stops that checker, whose shutdown takes every snapshot
    /// the rooting leaves, and sends it nothing more than the updates already on their way: no release, no question.
    /// What the run answers with is a checker started again.
    #[test]
    fn a_lane_that_cannot_be_rooted_has_its_checker_stopped_and_asked_nothing_more() {
        let (_dir, root) = shared_types_project(4);
        let request = request_over(&root);
        // The old lanes are snapshots 1 (created) to 4 (made beside it), in lane order.
        for refused in 1..=4 {
            let (taken, seen) = through_an_early_fake(&request, Some(refused));

            assert_eq!(taken, Taken::Rebuilt, "lane {refused}");
            assert!(seen.closed.is_raised(), "lane {refused}: the checker was not stopped");
            assert_eq!(*seen.released.lock().unwrap(), Vec::<u64>::new(), "lane {refused}");
            let handled = seen.handled.lock().unwrap().clone();
            let at = handled.iter().position(|method| method == "refused").unwrap();
            let after = &handled[at + 1..];
            assert!(after.iter().all(|method| method == "updateSnapshot"), "lane {refused}: {handled:?}");
        }
    }

    /// Every snapshot made for a run that roots three lanes anew is released, once each, at the end of a session run
    /// and not at the end of a one-shot one (the checker's shutdown takes them): the snapshots the lanes had before
    /// as well as the ones that replace them.
    #[test]
    fn rooting_the_lanes_anew_releases_every_snapshot_once() {
        for (teardown, released_by_run) in [(Teardown::Session, true), (Teardown::OneShot, false)] {
            let (_dir, root) = shared_types_project(3);
            let request = request_over(&root).with_teardown(teardown);
            let made = Arc::new(Mutex::new(Vec::new()));
            let released = Arc::new(Mutex::new(Vec::new()));
            let session = Numbering { made: made.clone(), released: released.clone(), ..Numbering::default() };
            let checker = Backend::spawn(3, move || session).unwrap();
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            let files = root_files(&request);

            let outcome = runtime.block_on(async {
                let timeout = request.request_timeout;
                let opened = Rpc::open_programs(checker.client(), timeout, None, &files[..2], false, 3).await.unwrap();
                let opened: Vec<Arc<Rpc>> = opened.into_iter().map(Arc::new).collect();
                let rooted = reroot(opened, &files).await.unwrap();
                let lanes = Lanes::of(Taken::Rooted);
                answer_opened(rooted, &request, &files, std::time::Instant::now(), &lanes).await
            });
            runtime.block_on(checker.shutdown());

            assert_eq!(outcome.fallbacks.len(), 3, "{outcome:?}");
            let mut made = made.lock().unwrap().clone();
            let mut released = released.lock().unwrap().clone();
            made.sort_unstable();
            released.sort_unstable();
            assert_eq!(made.len(), 6, "three lanes opened, three rooted");
            // The lanes' old snapshots are released by the rooting itself; the new ones by the session teardown.
            let expected = if released_by_run { made } else { made[..3].to_vec() };
            assert_eq!(released, expected);
        }
    }

    /// The checker rejects the lookup of a component's module (its snapshot was released first): every component of the
    /// file keeps its structural result for this request only, and the reason says what the checker rejected, as every
    /// other rejection does.
    #[test]
    fn a_rejected_module_lookup_says_what_the_checker_rejected_and_is_transient() {
        let root = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/generic");
        let file = root.join("Poly.tsx");
        let target = Target {
            key: "Poly".to_string(),
            file_path: file.clone(),
            display_name: "Poly".to_string(),
            exports: vec![caliper_docgen_core::types::ComponentExport::named("Poly")],
            described: Default::default(),
            react_wanted: None,
            layering: None,
        };
        let timeout = std::time::Duration::from_secs(60);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        let (answered, snapshot) = runtime.block_on(async {
            let checker = checker::Backend::start(&root, 1).unwrap();
            let tsconfig = root.join("tsconfig.json");
            let files = [file.to_string()];
            let rpc = Rpc::open_programs(checker.client(), timeout, Some(tsconfig.as_str()), &files, false, 1)
                .await
                .unwrap()
                .remove(0);
            let snapshot = rpc.snapshot_id();
            rpc.release().await;
            let rpc = Arc::new(rpc);
            let converter = Converter::new(rpc.clone(), false);
            let watch = Watch::new(None);
            let answered = answer_file(&rpc, &converter, &PropInterner::default(), &watch, vec![target]).await;
            checker.shutdown().await;
            (answered.unwrap_or_else(|_| panic!("a rejection is not fatal")), snapshot)
        });

        assert_eq!(answered.outcome.components, []);
        assert_eq!(
            answered.outcome.fallbacks,
            [SemanticFallback {
                key: "Poly".to_string(),
                reason: format!("the checker rejected a request: api: client error: snapshot {snapshot} not found"),
                transient: true,
            }]
        );
        assert!(answered.outcome.is_degraded());
    }

    /// The lanes rooted anew count their requests with those of the lanes they replace, as lanes opened beside the
    /// first do: one count per run, whichever way the early session was taken. On the base each rooted lane began at
    /// nothing, and the run's count left out the opening and the rooting.
    #[test]
    fn lanes_rooted_anew_count_their_requests_with_the_run() {
        let (_dir, root) = shared_types_project(3);
        let request = request_over(&root);
        let session = Numbering::default();
        let checker = Backend::spawn(3, move || session).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let files = root_files(&request);

        let (old, rooted) = runtime.block_on(async {
            let timeout = request.request_timeout;
            let opened = Rpc::open_programs(checker.client(), timeout, None, &files[..2], false, 3).await.unwrap();
            let opened: Vec<Arc<Rpc>> = opened.into_iter().map(Arc::new).collect();
            let old = opened[0].clone();
            let rooted = reroot(opened, &files).await.unwrap();
            rooted[2].release().await;
            (old, rooted)
        });
        runtime.block_on(checker.shutdown());

        let expected: std::collections::BTreeMap<&str, u64> =
            [("createSnapshot", 1), ("release", 4), ("updateSnapshot", 5)].into();
        assert_eq!(old.calls(), expected);
        for lane in &rooted {
            assert_eq!(lane.calls(), expected);
        }
    }
}
