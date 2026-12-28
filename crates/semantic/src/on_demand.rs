//! A warm checker that answers for the components a session asks about, one request at a time.
//!
//! The one-shot [`crate::resolve`] roots a single program at every component's file. A Storybook session asks about
//! one component per story, so this keeps one checker warm, starts it on the first request, and roots a small program at
//! just the requested files: the checker loads what those files import, not the project.
//!
//! The snapshot of that program is kept between requests (ADR 0026 S6). The warm-up ([`OnDemand::warm_up`]) builds the
//! first: a program over the project's dependencies, so the first request re-roots it at its files and reads only what
//! they add, instead of reading the lib and every dependency's declarations from the disk while someone waits. The next request brings it up to date with
//! `updateSnapshot`, which re-reads only the files the session announced as changed ([`SemanticProvider::changed`]) and
//! keeps the rest as parsed, re-rooting the program when the request names other files. The checker does not see an
//! edit it is not told about, so before an answer every file the program read is compared with the stamp it had when
//! read ([`crate::stamps`]): one that changed unannounced makes the answer come from a fresh snapshot, with a warning
//! that names it.
//!
//! The worker runs on its own thread with its own runtime, so a caller on any thread (a NAPI worker, a rayon task)
//! never nests runtimes and can bound how long it waits. It converts an answer on the checker's thread
//! ([`crate::checker::Client::run_on_thread`]), where each of its requests is answered in place instead of crossing a
//! channel there and back; each request is still bounded by [`OnDemandConfig::request_timeout`]. A failure to start or a crash yields an outcome with no
//! components and one diagnostic, never an error; after [`MAX_RESTARTS`] crashes the checker stays down. A panic in
//! the checker counts as a crash: its session is not asked again, and a fresh one starts.
//!
//! What the checker holds is bounded by [`OnDemandConfig::max_rss_mib`] ([`Backend::memory_mib`]). Its memory is read
//! from its arenas, which leave out the host's (Node, Storybook), and it is never replaced: a closed session gives back
//! only part of its arenas, and a fresh one parses every file again, so a replacement raises what this process holds
//! (measured in `docs/gate-measurements.md`). Past the bound it stays down instead, and its components keep their
//! structural answer with a warning that says why.
//!
//! Requests wait in three classes ([`Priority`]): an interactive one (a story someone opened) is answered before a
//! neighbour (a prefetch of the stories next to it), and a neighbour before a background one (a warm-up, a fill), first
//! come first served within each, and a request a caller raised while it waited goes with its new class, at the place it
//! was first filed. So that lesser work is never starved, after [`INTERACTIVE_STREAK`] picks that bypassed a waiting
//! lesser class, whichever class they served, the oldest request of a lesser class goes next. A request cancelled while it waits (its component no longer shown, its
//! revision superseded by an edit) is dropped before it is converted; one being converted is not interrupted, since a
//! checker call cannot be.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use caliper_docgen_core::types::semantic::{
    Delivery, Priority, SemanticOutcome, SemanticProvider, SemanticTarget, SharedPriority, SourceChange,
};
use caliper_docgen_core::types::{Diagnostic, DiagnosticCode, DiagnosticSeverity};
use camino::{Utf8Path, Utf8PathBuf};
use rustc_hash::FxHashSet;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::checker::{Backend, Client};
use crate::rpc::{CallError, ParsedConfig, Rpc, is_declaration_file, program_roots};
use crate::stamps::{self, SnapshotStamps};
use crate::{SemanticRequest, answer_on, group_by_file, root_files};

/// The file a warm-up snapshot's program is rooted at, in the project's root: held in the checker's memory, never
/// written to disk ([`warm_source`]).
const WARM_FILE: &str = "__caliper_warm_up__.ts";

/// How many files an unannounced-edit warning names before it counts the rest.
const UNTOLD_NAMED: usize = 5;

/// Picks the checker makes in a row while a lesser class ([`Priority`]) waits, before the oldest request of a lesser
/// class goes next: a waiting request goes behind at most this many picks of the classes before it.
const INTERACTIVE_STREAK: u32 = 4;

/// Crashes or timeouts the checker may have before it stays down for the session.
const MAX_RESTARTS: u32 = 3;

/// Maximum number of recent component files kept in [`Live::roots`] so navigating between stories reuses the
/// existing snapshot and its checker caches instead of re-rooting on every switch.
const MAX_RECENT_ROOTS: usize = 32;

/// What the checker may hold, in MiB, between requests, measured by its arenas: past it, it stops for the session. Its
/// arenas reached 46 MiB over 2,000 Chakra edits and 165 MiB over 937 Chakra and MUI components (single-component
/// programs peaked at 157 to 612 MiB in a `tsc` process); past this, it has loaded more than a story session needs.
const DEFAULT_MAX_RSS_MIB: u64 = 768;

/// How many requests pass between memory checks: each reads the arenas' pages, which costs a few milliseconds. The
/// checker is also checked after its first program.
const RSS_CHECK_EVERY: u32 = 4;

/// How long dropping a checker waits, by default, for its worker to finish a request and stop the checker, before leaving
/// the worker to finish on its own. Closing a session must not wait for a 60 s request.
const DEFAULT_SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

/// How a warm [`OnDemand`] checker starts and is kept: where it runs, how long to wait on it, and what it may hold.
#[derive(Debug, Clone)]
pub struct OnDemandConfig {
    /// Where the checker finds `node_modules`: its working directory.
    pub project_root: Utf8PathBuf,
    /// A tsconfig whose compiler options the checker uses (read with `parseConfigFile`); with none, a default set.
    pub tsconfig: Option<Utf8PathBuf>,
    /// Bound on each request to the checker.
    pub request_timeout: Duration,
    /// What the checker may hold, in MiB, read after a request from its arenas (the part of this process's memory the
    /// `tsrs` crates allocated): past it, the checker stops for the session, its components keeping their structural
    /// answer with a warning. A request that needs more finishes first: the bound is between requests, not inside one.
    pub max_rss_mib: u64,
    /// How long dropping the checker waits for a request in progress before it lets the worker finish alone, and how
    /// long a checker that panicked or went past its memory bound is given to close its session.
    pub shutdown_wait: Duration,
}

impl OnDemandConfig {
    /// A configuration for `project_root` with a 60 second request timeout, a 768 MiB memory bound, a 5 second shutdown
    /// wait, and no explicit tsconfig.
    pub fn new(project_root: Utf8PathBuf) -> Self {
        Self {
            project_root,
            tsconfig: None,
            request_timeout: Duration::from_secs(60),
            max_rss_mib: DEFAULT_MAX_RSS_MIB,
            shutdown_wait: DEFAULT_SHUTDOWN_WAIT,
        }
    }
}

/// How the snapshots a warm checker answered from were made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Snapshots {
    /// Built from the disk with `createSnapshot`: the warm-up's, the first request of a checker that was not warmed up,
    /// one after a file changed that the checker was not told about, or one after a snapshot could not be listed or
    /// updated.
    pub created: u32,
    /// Brought up to date from the one before with `updateSnapshot`: announced edits re-read, the rest kept.
    pub updated: u32,
}

/// What the worker thread reports about the checker, for the type that owns the thread to read.
#[derive(Default)]
struct Gauges {
    created: AtomicU32,
    updated: AtomicU32,
}

enum Job {
    /// Start the checker now instead of at the first request.
    Warm,
    /// Files changed on disk; queued before any request that may read them.
    Changed(SourceChange),
    Answer(Asked),
    /// Tests only: the worker waits until this is released (or its sender dropped) before it takes another job, so a
    /// test can queue requests while the worker is busy and know they are all filed before one is picked.
    #[cfg(test)]
    Hold(mpsc::Receiver<()>),
}

/// One request waiting for the checker.
struct Asked {
    targets: Vec<SemanticTarget>,
    priority: SharedPriority,
    delivery: Delivery,
}

/// The requests waiting for the checker. The next is the first of the first class waiting ([`Priority`]: interactive,
/// then neighbour, then background), by arrival: a request a caller raised while it waited goes with its new class, at
/// the place it was first filed. A request cancelled while it waited ([`SharedPriority::cancel`]) is dropped when the
/// next is picked, before it is converted, which hands its delivery `None`; one the checker already took is not
/// interrupted. A lesser class never waits past [`INTERACTIVE_STREAK`] picks that bypassed it, whichever class they
/// served: then the oldest request of a lesser class is the next.
struct Queue<T> {
    /// Every waiting request with the number it arrived as.
    waiting: Vec<(u64, T, SharedPriority)>,
    /// Requests that arrived so far.
    arrived: u64,
    /// Picks in a row that went to a class while a lesser one waited.
    bypassed: u32,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self { waiting: Vec::new(), arrived: 0, bypassed: 0 }
    }
}

impl<T> Queue<T> {
    fn push(&mut self, item: T, priority: SharedPriority) {
        self.waiting.push((self.arrived, item, priority));
        self.arrived += 1;
    }

    fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// The request the checker answers next, marked as started so a cancel after this no longer drops it.
    fn next(&mut self) -> Option<T> {
        loop {
            let (_, item, priority) = self.pick()?;
            if priority.start() {
                return Some(item);
            }
        }
    }

    fn pick(&mut self) -> Option<(u64, T, SharedPriority)> {
        self.waiting.retain(|(_, _, priority)| !priority.is_cancelled());
        // Each priority is read once, so a request raised during the pick does not change the class it is picked by.
        let classes: Vec<Priority> = self.waiting.iter().map(|(_, _, priority)| priority.get()).collect();
        let first = *classes.iter().min()?;
        let lesser = |index: &usize| classes[*index] > first;
        let oldest = |indices: &mut dyn Iterator<Item = usize>| indices.min_by_key(|index| self.waiting[*index].0);
        let lesser_waits = (0..classes.len()).any(|index| lesser(&index));
        let starving = lesser_waits && self.bypassed >= INTERACTIVE_STREAK;
        let index = match starving {
            true => oldest(&mut (0..classes.len()).filter(lesser)),
            false => oldest(&mut (0..classes.len()).filter(|index| classes[*index] == first)),
        }?;
        self.bypassed = if lesser_waits && !starving { self.bypassed + 1 } else { 0 };
        Some(self.waiting.remove(index))
    }
}

/// A warm checker that answers for the components it is asked about. Dropping it stops the checker.
pub struct OnDemand {
    jobs: Option<UnboundedSender<Job>>,
    thread: Option<JoinHandle<()>>,
    /// Receives once when the worker has stopped the checker and is about to exit.
    stopped: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
    shutdown_wait: Duration,
    gauges: Arc<Gauges>,
}

impl OnDemand {
    /// Starts the worker thread. The checker itself starts on the first request, or on [`OnDemand::warm_up`].
    pub fn new(config: OnDemandConfig) -> Self {
        let shutdown_wait = config.shutdown_wait;
        let (jobs, queue) = unbounded_channel();
        let (stopped_tx, stopped) = mpsc::channel();
        let gauges = Arc::new(Gauges::default());
        let worker_gauges = Arc::clone(&gauges);
        let thread = std::thread::Builder::new()
            .name("caliper-tsc".to_string())
            .spawn(move || {
                worker(config, queue, worker_gauges);
                stopped_tx.send(()).ok();
            })
            .ok();
        Self {
            jobs: thread.as_ref().map(|_| jobs),
            thread,
            stopped: std::sync::Mutex::new(Some(stopped)),
            shutdown_wait,
            gauges,
        }
    }

    /// How many snapshots the answers so far came from, by how each was made.
    pub fn snapshots(&self) -> Snapshots {
        Snapshots {
            created: self.gauges.created.load(Ordering::Relaxed),
            updated: self.gauges.updated.load(Ordering::Relaxed),
        }
    }

    /// Starts the checker in the background, and builds the snapshot the first request starts from, so the first request
    /// pays for neither: a program over the project's dependencies (the packages its nearest `package.json` lists under
    /// `dependencies` and `peerDependencies`, and the lib), which the first request re-roots at its files.
    pub fn warm_up(&self) {
        if let Some(jobs) = &self.jobs {
            jobs.send(Job::Warm).ok();
        }
    }

    /// Tests only: holds the worker at its next job until the returned sender sends or is dropped (see [`Job::Hold`]).
    #[cfg(test)]
    fn hold(&self) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel();
        if let Some(jobs) = &self.jobs {
            jobs.send(Job::Hold(held)).ok();
        }
        release
    }
}

impl SemanticProvider for OnDemand {
    fn request(&self, targets: Vec<SemanticTarget>) -> mpsc::Receiver<SemanticOutcome> {
        let (reply, receiver) = mpsc::sync_channel(1);
        let delivery = Delivery::new(move |outcome| {
            // `None` drops the sender, which the receiver reads as a checker that stopped without answering.
            if let Some(outcome) = outcome {
                reply.send(outcome).ok();
            }
        });
        self.request_at(targets, SharedPriority::new(Priority::Interactive), delivery);
        receiver
    }

    fn request_at(&self, targets: Vec<SemanticTarget>, priority: SharedPriority, delivery: Delivery) {
        match &self.jobs {
            Some(jobs) => {
                if let Err(refused) = jobs.send(Job::Answer(Asked { targets, priority, delivery }))
                    && let Job::Answer(asked) = refused.0
                {
                    asked.delivery.deliver(Some(SemanticOutcome::unavailable("the checker thread has stopped")));
                }
            }
            None => delivery.deliver(Some(SemanticOutcome::unavailable("could not start the checker thread"))),
        }
    }

    fn changed(&self, change: SourceChange) {
        if let Some(jobs) = &self.jobs {
            jobs.send(Job::Changed(change)).ok();
        }
    }
}

impl Drop for OnDemand {
    fn drop(&mut self) {
        // Closing the queue ends the worker loop, which stops the checker before the thread exits. A worker still inside
        // a long request is left to finish it: the checker stops when it does, or with this process.
        self.jobs.take();
        let receiver = self.stopped.get_mut().ok().and_then(Option::take);
        let stopped = receiver.is_none_or(|receiver| receiver.recv_timeout(self.shutdown_wait).is_ok());
        if let Some(thread) = self.thread.take()
            && stopped
        {
            thread.join().ok();
        }
    }
}

fn worker(config: OnDemandConfig, mut queue: UnboundedReceiver<Job>, gauges: Arc<Gauges>) {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            let reason = format!("could not start an async runtime: {error}");
            while let Some(job) = queue.blocking_recv() {
                match job {
                    Job::Answer(asked) => asked.delivery.deliver(Some(SemanticOutcome::unavailable(reason.clone()))),
                    Job::Warm | Job::Changed(_) => {}
                    #[cfg(test)]
                    Job::Hold(_) => {}
                }
            }
            return;
        }
    };
    runtime.block_on(async move {
        let mut checker = Checker { gauges, ..Checker::default() };
        let mut waiting = Queue::default();
        let mut open = true;
        loop {
            // Every job sent so far is taken before the next request is picked, so the queues hold every request that
            // waits, and a change is applied before any request sent after it.
            if waiting.is_empty() && open {
                match queue.recv().await {
                    Some(job) => checker.take(&config, job, &mut waiting).await,
                    None => open = false,
                }
            }
            while open {
                match queue.try_recv() {
                    Ok(job) => checker.take(&config, job, &mut waiting).await,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => open = false,
                }
            }
            let Some(asked) = waiting.next() else {
                match open {
                    true => continue,
                    false => break,
                }
            };
            asked.delivery.deliver(Some(checker.answer(&config, asked.targets).await));
            // After the reply, so the caller never waits for the memory check or the replacement.
            checker.maintain(&config).await;
        }
        if let Some(backend) = checker.backend.take() {
            backend.shutdown().await;
        }
    });
}

#[derive(Default)]
struct Checker {
    backend: Option<Backend>,
    /// Compiler options and ambient declaration roots read from the tsconfig; cleared on `SourceChange::Everything`
    /// and re-read on the next use without restarting the backend.
    parsed: Option<ParsedConfig>,
    restarts: u32,
    /// Requests the running checker has answered.
    served: u32,
    /// Why the checker cannot be used for the rest of the session.
    down: Option<String>,
    gauges: Arc<Gauges>,
    /// The snapshot the last request was answered from, kept for the next.
    live: Option<Live>,
    /// Files announced as changed since `live` was brought up to date.
    told: FxHashSet<Utf8PathBuf>,
}

/// A snapshot kept between requests, and what its program read.
struct Live {
    rpc: Arc<Rpc>,
    /// The files its program is rooted at (recent target roots plus configured ambient declaration roots).
    roots: Vec<String>,
    /// Recent component target files kept in this snapshot's program, oldest first, bounded to [`MAX_RECENT_ROOTS`]
    /// (or the current request's target count when larger). Empty for the warm-up snapshot.
    recent_targets: Vec<String>,
    /// When the files were compared with the disk, just before the snapshot was built or brought up to date.
    read_from: SystemTime,
    /// Every file the program read, as it was then; `None` until listed after the reply the snapshot built.
    stamps: Option<SnapshotStamps>,
    /// Stamps from the snapshot this one was derived from, plus the files the update re-read, so [`Checker::stamp`]
    /// carries forward settled stamps without re-statting unchanged files.
    carry: Option<(SnapshotStamps, FxHashSet<Utf8PathBuf>)>,
}

/// Computes the bounded LRU working set of target roots after serving `requested` and dropping `deleted`.
fn next_working_set(existing: &[String], requested: &[String], deleted: &[String]) -> Vec<String> {
    let deleted: FxHashSet<&str> = deleted.iter().map(String::as_str).collect();
    let requested_set: FxHashSet<&str> = requested.iter().map(String::as_str).collect();
    let mut recent: Vec<String> = existing
        .iter()
        .filter(|file| !deleted.contains(file.as_str()) && !requested_set.contains(file.as_str()))
        .cloned()
        .collect();
    recent.extend(requested.iter().cloned());
    let limit = MAX_RECENT_ROOTS.max(requested.len());
    if recent.len() > limit {
        recent.drain(..recent.len() - limit);
    }
    recent
}

/// Whether two deduplicated root lists contain the exact same set of files, regardless of order.
fn same_root_set(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let set: FxHashSet<&str> = a.iter().map(String::as_str).collect();
    b.iter().all(|file| set.contains(file.as_str()))
}

/// The warning an answer carries when files the snapshot read changed and the checker was not told.
fn untold_warning(files: &[Utf8PathBuf]) -> Diagnostic {
    let mut named: Vec<String> = files.iter().take(UNTOLD_NAMED).map(ToString::to_string).collect();
    if files.len() > UNTOLD_NAMED {
        named.push(format!("{} more", files.len() - UNTOLD_NAMED));
    }
    Diagnostic::new(
        DiagnosticSeverity::Warning,
        DiagnosticCode::SemanticBackend,
        format!(
            "the TypeScript checker was not told that {} changed; it read every file again for this answer",
            named.join(", ")
        ),
    )
    .with_help(
        "Whatever writes the project's files must tell the session (`update_file` or `ensure_fresh`); an edit the \
         checker is not told about is answered from the text it read before.",
    )
}

impl Checker {
    /// Acts on a job as it arrives: starts the process, applies a change, or files a request by its priority.
    async fn take(&mut self, config: &OnDemandConfig, job: Job, waiting: &mut Queue<Asked>) {
        match job {
            Job::Warm => {
                if self.ensure(config).await.is_ok() {
                    self.warm(config).await;
                }
            }
            Job::Changed(change) => self.told(change).await,
            Job::Answer(asked) => {
                let priority = asked.priority.clone();
                waiting.push(asked, priority);
            }
            #[cfg(test)]
            Job::Hold(released) => {
                released.recv().ok();
            }
        }
    }

    async fn ensure(&mut self, config: &OnDemandConfig) -> Result<(), String> {
        if let Some(reason) = &self.down {
            return Err(reason.clone());
        }
        if self.backend.as_ref().is_some_and(|backend| !backend.is_alive()) {
            if let Some(dead) = self.backend.take() {
                dead.shutdown_within(config.shutdown_wait).await;
            }
            self.parsed = None;
            self.live = None;
            self.told.clear();
            self.restarts += 1;
            if self.restarts > MAX_RESTARTS {
                return Err(self.stay_down("the checker kept crashing".to_string()));
            }
        }
        if self.backend.is_none() {
            let backend = Backend::start(&config.project_root, 1).map_err(|reason| self.stay_down(reason))?;
            // A checker started after a crash counts its own programs.
            self.served = 0;
            self.parsed = None;
            // Initialize the session once; compiler configuration is refreshed via `parseConfigFile` on rebuilds.
            if let Err(error) = Rpc::initialize(&backend.client(), config.request_timeout).await {
                backend.shutdown().await;
                return Err(self.stay_down(format!("the checker did not initialize: {error}")));
            }
            self.backend = Some(backend);
        }
        Ok(())
    }

    /// Reads and caches the tsconfig configuration on the running backend when absent or cleared after a rebuild.
    async fn ensure_config(&mut self, config: &OnDemandConfig) -> Result<&ParsedConfig, CallError> {
        if self.parsed.is_none() {
            let backend = self.backend.as_ref().ok_or_else(|| CallError::Fatal("the checker is not running".into()))?;
            let tsconfig = config.tsconfig.as_deref().map(Utf8Path::as_str);
            let parsed = Rpc::parse_config(&backend.client(), config.request_timeout, tsconfig).await?;
            self.parsed = Some(parsed);
        }
        self.parsed.as_ref().ok_or_else(|| CallError::Fatal("the checker is not initialized".into()))
    }

    /// Builds the snapshot the first request starts from (see [`OnDemand::warm_up`]) and keeps it as the live one, its
    /// files stamped as a request's are after its reply. A checker that already keeps a snapshot keeps it. Past the
    /// memory bound, the checker stops for the session, as after a reply.
    async fn warm(&mut self, config: &OnDemandConfig) {
        if self.live.is_some() {
            return;
        }
        let options = match self.ensure_config(config).await {
            Ok(parsed) => parsed.options.clone(),
            Err(error) => {
                tracing::debug!(%error, "could not read tsconfig for warm-up; the first request retries");
                self.recover_from(&error).await;
                return;
            }
        };
        let Some(backend) = self.backend.as_ref() else { return };
        let file = config.project_root.join(WARM_FILE).to_string();
        let source = warm_source(&config.project_root);
        let started = std::time::Instant::now();
        let read_from = SystemTime::now();
        let client = backend.client();
        match Rpc::open_in_memory(client, config.request_timeout, &options, &[(file.clone(), source)]).await {
            Ok(rpc) => {
                self.gauges.created.fetch_add(1, Ordering::Relaxed);
                self.live = Some(Live {
                    rpc: Arc::new(rpc),
                    roots: vec![file],
                    recent_targets: Vec::new(),
                    read_from,
                    stamps: None,
                    carry: None,
                });
            }
            Err(error) => {
                tracing::debug!(%error, "the warm-up snapshot was not built; the first request builds one");
                self.recover_from(&error).await;
                return;
            }
        }
        let held = self.backend.as_ref().and_then(Backend::memory_mib);
        tracing::debug!(ms = started.elapsed().as_millis() as u64, held_mib = ?held, "the warm-up snapshot is built");
        if Upkeep::decide(held, config.max_rss_mib) == Upkeep::Down {
            self.stop_past_bound(config, held.unwrap_or_default()).await;
            return;
        }
        self.stamp().await;
    }

    fn stay_down(&mut self, reason: String) -> String {
        self.down = Some(reason.clone());
        reason
    }

    /// Detaches a checker whose thread timed out and may still be blocked inside a synchronous `tsrs` call. Sends
    /// `Stop` without waiting so this request returns at once (no double-wait on `release`) and the next request starts
    /// a fresh backend, up to [`MAX_RESTARTS`].
    async fn abandon_wedged(&mut self) {
        self.live = None;
        self.parsed = None;
        self.told.clear();
        if let Some(wedged) = self.backend.take() {
            wedged.shutdown().await;
        }
        self.restarts += 1;
        if self.restarts > MAX_RESTARTS {
            self.stay_down("the checker kept timing out".to_string());
        }
    }

    /// Recovers from a failed checker call without double-waiting on a wedged or dead thread.
    async fn recover_from(&mut self, error: &CallError) {
        match error {
            CallError::Timeout(_) => self.abandon_wedged().await,
            CallError::Fatal(_) if self.backend.as_ref().is_some_and(|backend| !backend.is_alive()) => {
                self.live = None;
                self.told.clear();
            }
            CallError::Fatal(_) | CallError::Rejected(_) | CallError::OverBudget => {
                self.forget().await;
            }
        }
    }

    async fn answer(&mut self, config: &OnDemandConfig, targets: Vec<SemanticTarget>) -> SemanticOutcome {
        if let Err(reason) = self.ensure(config).await {
            return SemanticOutcome::unavailable(reason);
        }
        let Some(client) = self.backend.as_ref().map(Backend::client) else {
            return SemanticOutcome::unavailable("the checker is not running");
        };
        let mut request = SemanticRequest::new(config.project_root.clone(), targets);
        request.tsconfig = config.tsconfig.clone();
        request.request_timeout = config.request_timeout;
        let target_roots = root_files(&request);
        if target_roots.is_empty() {
            return group_by_file(&request).0;
        }
        let ambient_roots = match self.ensure_config(config).await {
            Ok(parsed) => parsed.ambient_roots.clone(),
            Err(error) => {
                self.recover_from(&error).await;
                self.served += 1;
                return SemanticOutcome::request_failed(format!("the checker stopped answering: {error}"));
            }
        };
        let answered = match self.snapshot_for(client, config.request_timeout, target_roots, &ambient_roots).await {
            Ok((rpc, snapshot_roots, warning)) => {
                // Converted on the checker's thread using its persistent runtime, where each request is answered in
                // place instead of crossing a channel there and back.
                let converted = rpc.run_on_thread(move |rpc, runtime| {
                    runtime.block_on(answer_on(std::slice::from_ref(&rpc), &request, &snapshot_roots))
                });
                converted.await.and_then(|answered| answered).map(|mut outcome| {
                    outcome.diagnostics.extend(warning);
                    outcome
                })
            }
            Err(error) => Err(error),
        };
        self.served += 1;
        match answered {
            Ok(outcome) => outcome,
            Err(error) => {
                self.recover_from(&error).await;
                // This request failed; the backend may answer the next one, so it is not refused for every component.
                SemanticOutcome::request_failed(format!("the checker stopped answering: {error}"))
            }
        }
    }

    /// The snapshot to answer from, its program rooted at a bounded working set containing `target_roots` and
    /// `ambient_roots`: the kept one reused as-is when every requested root is already in it and no file changed,
    /// brought up to date with the files the checker was told about or newly requested, or built afresh when none is
    /// kept, the kept one cannot be checked or updated, or a file it read changed with nobody telling the checker.
    async fn snapshot_for(
        &mut self,
        client: Client,
        deadline: Duration,
        target_roots: Vec<String>,
        ambient_roots: &[String],
    ) -> Result<(Arc<Rpc>, Vec<String>, Option<Diagnostic>), CallError> {
        let read_from = SystemTime::now();
        let told = std::mem::take(&mut self.told);
        let mut warning = None;
        if let Some(mut live) = self.live.take() {
            if let Some(stamps) = live.stamps.take() {
                let drift = stamps::drift(&stamps, &told);
                if drift.untold.is_empty() {
                    let reread: BTreeSet<Utf8PathBuf> = told.into_iter().chain(drift.unsure).collect();
                    if reread.is_empty() {
                        let next_recent = next_working_set(&live.recent_targets, &target_roots, &[]);
                        let next_roots = program_roots(&next_recent, ambient_roots);
                        if same_root_set(&live.roots, &next_roots) {
                            let rpc = live.rpc.clone();
                            let kept_roots = live.roots.clone();
                            live.recent_targets = next_recent;
                            live.stamps = Some(stamps);
                            self.live = Some(live);
                            return Ok((rpc, kept_roots, None));
                        }
                    }
                    let reread_set: FxHashSet<Utf8PathBuf> = reread.iter().cloned().collect();
                    let (changed, deleted): (Vec<String>, Vec<String>) = {
                        let (present, gone): (Vec<_>, Vec<_>) = reread.into_iter().partition(|file| file.exists());
                        (present.into_iter().map(String::from).collect(), gone.into_iter().map(String::from).collect())
                    };
                    let next_recent = next_working_set(&live.recent_targets, &target_roots, &deleted);
                    let next_roots = program_roots(&next_recent, ambient_roots);
                    let reroot = !same_root_set(&live.roots, &next_roots);
                    let kept_roots = if reroot { next_roots } else { live.roots.clone() };
                    match live.rpc.updated(&changed, &deleted, reroot.then_some(kept_roots.as_slice())).await {
                        Ok(rpc) => {
                            live.rpc.release().await;
                            let rpc = Arc::new(rpc);
                            self.gauges.updated.fetch_add(1, Ordering::Relaxed);
                            self.live = Some(Live {
                                rpc: rpc.clone(),
                                roots: kept_roots.clone(),
                                recent_targets: next_recent,
                                read_from,
                                stamps: None,
                                carry: Some((stamps, reread_set)),
                            });
                            return Ok((rpc, kept_roots, None));
                        }
                        Err(CallError::Rejected(message)) => {
                            tracing::debug!(%message, "the checker could not update its snapshot; building a fresh one");
                        }
                        Err(error @ CallError::Timeout(_)) => {
                            // Do not call `release()` on a timed-out lane: it would wait another full timeout.
                            return Err(error);
                        }
                        Err(fatal) => {
                            // The kept snapshot is no longer held anywhere else: release it before giving up on it,
                            // unless the backend already died.
                            if self.backend.as_ref().is_some_and(Backend::is_alive) {
                                live.rpc.release().await;
                            }
                            return Err(fatal);
                        }
                    }
                } else {
                    tracing::warn!(files = ?drift.untold, "files changed that the checker was not told about");
                    warning = Some(untold_warning(&drift.untold));
                }
            }
            live.rpc.release().await;
        }
        let parsed = self.parsed.as_ref().ok_or_else(|| CallError::Fatal("the checker is not initialized".into()))?;
        let roots = program_roots(&target_roots, ambient_roots);
        let rpc = Arc::new(Rpc::open_with(client, deadline, parsed, &roots, false).await?);
        self.gauges.created.fetch_add(1, Ordering::Relaxed);
        self.live = Some(Live {
            rpc: rpc.clone(),
            roots: roots.clone(),
            recent_targets: target_roots,
            read_from,
            stamps: None,
            carry: None,
        });
        Ok((rpc, roots, warning))
    }

    /// Files changed on disk: the kept snapshot reads them again at the next request, or, when anything may have
    /// changed, both the parsed tsconfig configuration and the snapshot are dropped.
    async fn told(&mut self, change: SourceChange) {
        match change {
            SourceChange::Files(files) => {
                let declaration_list_changed = files.iter().any(|file| {
                    is_declaration_file(file.as_str())
                        && !file.components().any(|part| part.as_str() == "node_modules")
                        && (!file.is_file()
                            || self
                                .parsed
                                .as_ref()
                                .is_some_and(|parsed| !parsed.ambient_roots.iter().any(|root| root == file.as_str())))
                });
                if declaration_list_changed {
                    self.parsed = None;
                    self.forget().await;
                } else if self.live.is_some() {
                    self.told.extend(files);
                }
            }
            SourceChange::Everything => {
                self.parsed = None;
                self.forget().await;
            }
        }
    }

    /// Drops the kept snapshot, so the next request builds one from the disk.
    async fn forget(&mut self) {
        self.told.clear();
        if let Some(live) = self.live.take() {
            live.rpc.release().await;
        }
    }

    /// Lists and stamps the files the kept snapshot's program read, once, after the reply it answered, so the first
    /// answer does not wait for it. A snapshot that cannot be listed cannot be checked, and is dropped.
    async fn stamp(&mut self) {
        let Some(live) = self.live.as_mut().filter(|live| live.stamps.is_none()) else { return };
        match live.rpc.source_file_names().await {
            Ok(files) => {
                // The warm-up's file is not on the disk: there is nothing to compare it with.
                let files = files.into_iter().map(Utf8PathBuf::from).filter(|file| file.file_name() != Some(WARM_FILE));
                let carry = live.carry.take();
                let (kept, reread) = match &carry {
                    Some((kept, reread)) => (Some(kept), reread.clone()),
                    None => (None, FxHashSet::default()),
                };
                live.stamps = Some(stamps::record_carrying(files.collect(), live.read_from, kept, &reread));
            }
            Err(error) => {
                tracing::debug!(%error, "could not list the snapshot's files; the next request builds a fresh one");
                self.recover_from(&error).await;
            }
        }
    }

    /// Stops the checker for the session past the memory bound (see [`Upkeep`]), and otherwise stamps the snapshot it
    /// keeps.
    async fn maintain(&mut self, config: &OnDemandConfig) {
        let Some(backend) = self.backend.as_ref() else { return };
        let held = Upkeep::checks_memory(self.served).then(|| backend.memory_mib()).flatten();
        let upkeep = Upkeep::decide(held, config.max_rss_mib);
        if upkeep == Upkeep::Down {
            self.stop_past_bound(config, held.unwrap_or_default()).await;
            return;
        }
        self.stamp().await;
    }

    /// Stops the checker for the session: it holds `mib`, past the memory bound, which a replacement would not give back.
    async fn stop_past_bound(&mut self, config: &OnDemandConfig, mib: u64) {
        tracing::warn!(held_mib = mib, bound_mib = config.max_rss_mib, "the built-in checker is past its memory bound");
        self.live = None;
        self.told.clear();
        if let Some(old) = self.backend.take() {
            old.shutdown_within(config.shutdown_wait).await;
        }
        self.parsed = None;
        self.stay_down(format!(
            "the built-in checker held {mib} MiB, more than its {} MiB bound (`max_rss_mib`), and this process keeps \
             that memory, so components keep their structural answer for the rest of the session",
            config.max_rss_mib
        ));
    }
}

/// The text of the file a warm-up roots its program at ([`WARM_FILE`]): an import of each package the nearest
/// `package.json` at or above `project_root` lists under `dependencies` and `peerDependencies`, so the program reads
/// their declarations as a component that imports them would. `@types` packages are left out: the compiler reads every
/// one of them for any program. With no `package.json`, or none it can read, the file is empty and the program holds the
/// lib and the `@types` packages alone.
fn warm_source(project_root: &Utf8Path) -> String {
    let Some(manifest) = project_root.ancestors().map(|dir| dir.join("package.json")).find(|file| file.is_file())
    else {
        return String::new();
    };
    let Ok(manifest) = std::fs::read_to_string(&manifest) else { return String::new() };
    let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&manifest) else { return String::new() };
    let mut packages = BTreeSet::new();
    for field in ["dependencies", "peerDependencies"] {
        if let Some(listed) = manifest.get(field).and_then(serde_json::Value::as_object) {
            packages.extend(listed.keys().filter(|name| !name.starts_with("@types/")).cloned());
        }
    }
    packages.into_iter().map(|name| format!("import {};\n", serde_json::Value::String(name))).collect()
}

/// What becomes of a checker after a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Upkeep {
    /// It keeps answering.
    Keep,
    /// The checker holds more than the memory bound, which a replacement would not give back: it stays down for the
    /// session.
    Down,
}

impl Upkeep {
    /// Whether to read what the checker holds after its `served`th program: the first, so that one program past the
    /// bound is caught at once, and every [`RSS_CHECK_EVERY`]th.
    fn checks_memory(served: u32) -> bool {
        served == 1 || served.is_multiple_of(RSS_CHECK_EVERY)
    }

    fn decide(held_mib: Option<u64>, bound_mib: u64) -> Upkeep {
        if held_mib.is_some_and(|mib| mib > bound_mib) { Upkeep::Down } else { Upkeep::Keep }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::time::Duration;

    use caliper_docgen_core::pipeline::{PipelineOptions, extract};
    use caliper_docgen_core::types::semantic::{
        Delivery, Priority, SemanticOutcome, SemanticProvider, SemanticTarget, SharedPriority, SourceChange,
    };
    use camino::Utf8PathBuf;
    use std::sync::atomic::Ordering;

    use super::{Checker, Job, OnDemand, OnDemandConfig, WARM_FILE, warm_source};

    use super::{INTERACTIVE_STREAK, Queue, RSS_CHECK_EVERY, Upkeep};

    /// A story asked while background requests wait is answered before them. The worker is held until all four are
    /// queued ([`OnDemand::hold`]); it then files every queued job before it picks one, so the order does not depend on
    /// how fast the test thread queues them. The answers arrive in the order the one worker gives them.
    #[test]
    fn a_story_asked_behind_queued_background_requests_is_answered_before_them() {
        let dir = tempfile::Builder::new().prefix("OnDemand").tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let fixtures = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/project");
        for name in ["Button.tsx", "tsconfig.json"] {
            std::fs::copy(fixtures.join(name), root.join(name)).unwrap();
        }
        let output = extract(&PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() });
        let target = |name: &str| crate::targets_of(&output).into_iter().find(|t| t.display_name == name).unwrap();
        let checker = OnDemand::new(OnDemandConfig::new(root.clone()));
        let (sender, answered) = std::sync::mpsc::channel();
        let queue = |name: &'static str, priority: Priority| {
            let sender = sender.clone();
            let delivery = Delivery::new(move |outcome| {
                sender.send((name, outcome)).ok();
            });
            checker.request_at(vec![target(name)], SharedPriority::new(priority), delivery);
        };

        let release = checker.hold();
        for _ in 0..3 {
            queue("Button", Priority::Background);
        }
        queue("Other", Priority::Interactive);
        release.send(()).unwrap();

        let order: Vec<&str> = (0..4)
            .map(|_| {
                let (name, outcome) = answered.recv_timeout(Duration::from_secs(60)).expect("an answer");
                let outcome = outcome.expect("the checker answered");
                assert_eq!(outcome.components.len(), 1, "{name}: {:?}", outcome.diagnostics);
                name
            })
            .collect();

        assert_eq!(order, ["Other", "Button", "Button", "Button"]);
    }

    /// A project whose `Button` takes props from the package `dep` it depends on, every file written an hour ago (a
    /// stamp taken within two seconds of an edit cannot tell it from the next).
    struct Warmed {
        _dir: tempfile::TempDir,
        root: Utf8PathBuf,
        config: OnDemandConfig,
    }

    const BUTTON: &str = "import type { DepProps } from \"dep\";\nexport function Button(props: DepProps & { label: string }) { return null; }\n";

    impl Warmed {
        fn new() -> Self {
            let dir = tempfile::Builder::new().prefix("Warmed").tempdir().unwrap();
            let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
            let fixture = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/project/tsconfig.json");
            std::fs::copy(fixture, root.join("tsconfig.json")).unwrap();
            std::fs::create_dir_all(root.join("node_modules/dep")).unwrap();
            let mut config = OnDemandConfig::new(root.clone());
            config.tsconfig = Some(root.join("tsconfig.json"));
            let project = Self { _dir: dir, root, config };
            project.write(
                "package.json",
                r#"{ "name": "app", "dependencies": { "dep": "1.0.0", "@types/dep": "1.0.0" } }"#,
            );
            project.write("node_modules/dep/package.json", r#"{ "name": "dep", "types": "index.d.ts" }"#);
            project.write("node_modules/dep/index.d.ts", "export interface DepProps { fromDep?: string }\n");
            project.write("Button.tsx", BUTTON);
            project
        }

        /// Writes `text` to `name`, modified an hour ago, or half an hour ago when `later`.
        fn write_at(&self, name: &str, text: &str, later: bool) {
            std::fs::write(self.root.join(name), text).unwrap();
            let file = std::fs::File::options().write(true).open(self.root.join(name)).unwrap();
            let ago = Duration::from_secs(if later { 1800 } else { 3600 });
            file.set_modified(std::time::SystemTime::now() - ago).unwrap();
        }

        fn write(&self, name: &str, text: &str) {
            self.write_at(name, text, false);
        }

        fn button(&self) -> SemanticTarget {
            let output = extract(&PipelineOptions { src_dirs: vec![self.root.clone()], ..PipelineOptions::default() });
            crate::targets_of(&output).into_iter().find(|target| target.display_name == "Button").unwrap()
        }
    }

    fn props(outcome: &SemanticOutcome) -> Vec<&str> {
        outcome.components.iter().flat_map(|component| &component.props).map(|prop| prop.name.as_str()).collect()
    }

    fn current_thread() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    /// Whether the checker still holds `snapshot`: releasing one it does not hold fails, as releasing an unknown one does.
    fn holds(runtime: &tokio::runtime::Runtime, checker: &Checker, snapshot: u64) -> bool {
        let client = checker.backend.as_ref().unwrap().client();
        let params = serde_json::json!({ "snapshot": snapshot }).to_string().into_bytes();
        runtime.block_on(client.request_raw("release", params, Duration::from_secs(60))).is_ok()
    }

    fn snapshot_of(checker: &Checker) -> u64 {
        checker.live.as_ref().unwrap().rpc.snapshot_id()
    }

    /// The warm-up keeps a snapshot over the project's dependencies, its files stamped; the first request brings it up to
    /// date, re-rooted at its file and with the edit announced before it read again, instead of building one, and the
    /// warm-up's snapshot is released once replaced. The answer is a cold checker's. On the base the warm-up kept no
    /// snapshot, and the first request built one.
    #[test]
    fn the_first_request_after_a_warm_up_updates_the_warm_snapshot_and_releases_it() {
        let project = Warmed::new();
        let runtime = current_thread();
        let mut checker = Checker::default();

        runtime.block_on(checker.take(&project.config, Job::Warm, &mut Queue::default()));
        let warm = checker.live.as_ref().expect("the warm-up keeps a snapshot");
        let stamped: Vec<String> = warm.stamps.as_ref().unwrap().keys().map(ToString::to_string).collect();
        let warm_snapshot = snapshot_of(&checker);
        assert_eq!(warm.roots, [project.root.join(WARM_FILE).to_string()]);
        assert!(stamped.contains(&project.root.join("node_modules/dep/index.d.ts").to_string()), "{stamped:?}");
        assert!(!stamped.iter().any(|file| file.ends_with(WARM_FILE)), "{stamped:?}");
        project.write("Button.tsx", &BUTTON.replace("label: string", "label: string; edited: number"));
        let changed = SourceChange::Files(vec![project.root.join("Button.tsx")]);
        runtime.block_on(checker.take(&project.config, Job::Changed(changed), &mut Queue::default()));
        let first = runtime.block_on(checker.answer(&project.config, vec![project.button()]));

        assert_eq!(props(&first), ["fromDep", "label", "edited"], "{first:?}");
        assert_eq!(
            (checker.gauges.created.load(Ordering::Relaxed), checker.gauges.updated.load(Ordering::Relaxed)),
            (1, 1),
            "the warm-up built the one snapshot, which the first request brought up to date"
        );
        assert_eq!(checker.live.as_ref().unwrap().roots, [project.root.join("Button.tsx").to_string()]);
        assert_ne!(snapshot_of(&checker), warm_snapshot);
        assert!(!holds(&runtime, &checker, warm_snapshot), "the warm-up's snapshot is released once replaced");
        let mut cold = Checker::default();
        assert_eq!(runtime.block_on(cold.answer(&project.config, vec![project.button()])), first);
        for checker in [checker, cold] {
            runtime.block_on(checker.backend.unwrap().shutdown());
        }
    }

    /// A dependency the warm-up read that changed with nobody telling the checker is read from the disk at the first
    /// request, with a warning that names it, and the warm-up's snapshot is released.
    #[test]
    fn a_dependency_changed_unannounced_after_a_warm_up_is_read_again_with_a_warning() {
        let project = Warmed::new();
        let runtime = current_thread();
        let mut checker = Checker::default();

        runtime.block_on(checker.take(&project.config, Job::Warm, &mut Queue::default()));
        let warm_snapshot = snapshot_of(&checker);
        project.write_at("node_modules/dep/index.d.ts", "export interface DepProps { fromDep2?: string }\n", true);
        let first = runtime.block_on(checker.answer(&project.config, vec![project.button()]));

        assert_eq!(props(&first), ["fromDep2", "label"], "{first:?}");
        let warned = first.diagnostics.iter().any(|d| d.message.contains("node_modules/dep/index.d.ts"));
        assert!(warned, "{:?}", first.diagnostics);
        assert_eq!(checker.gauges.created.load(Ordering::Relaxed), 2, "built again from the disk");
        assert!(!holds(&runtime, &checker, warm_snapshot), "the warm-up's snapshot is released");
        runtime.block_on(checker.backend.take().unwrap().shutdown());
    }

    /// The requests on the snapshot kept, which the answer's finish line logs.
    fn calls_of(checker: &Checker) -> std::collections::BTreeMap<&'static str, u64> {
        checker.live.as_ref().unwrap().rpc.calls()
    }

    /// The requests each answer's finish line counts are its own snapshot's: one the warm-up's snapshot was brought to
    /// for the request's roots, or brought up to date after an edit, counts from the update that made it, as one built
    /// afresh from the disk counts from its `createSnapshot`. The requests on the snapshots before it are not in it. On
    /// the base an updated snapshot counted with every one before it, back to the warm-up's.
    #[test]
    fn each_answer_counts_the_requests_on_its_own_snapshot_alone() {
        let project = Warmed::new();
        let runtime = current_thread();
        let mut cold = Checker::default();
        runtime.block_on(cold.answer(&project.config, vec![project.button()]));
        let built = calls_of(&cold);
        assert_eq!(built.get("createSnapshot"), Some(&1), "{built:?}");
        assert_eq!(built.get("updateSnapshot"), None, "{built:?}");
        let mut brought = built.clone();
        brought.remove("createSnapshot");
        brought.insert("updateSnapshot", 1);
        let mut checker = Checker::default();
        runtime.block_on(checker.take(&project.config, Job::Warm, &mut Queue::default()));

        let rooted = runtime.block_on(checker.answer(&project.config, vec![project.button()]));
        assert_eq!(calls_of(&checker), brought, "rooted anew: {rooted:?}");
        runtime.block_on(checker.stamp());
        project.write("Button.tsx", &format!("{BUTTON}// edited\n"));
        let changed = SourceChange::Files(vec![project.root.join("Button.tsx")]);
        runtime.block_on(checker.take(&project.config, Job::Changed(changed), &mut Queue::default()));
        let edited = runtime.block_on(checker.answer(&project.config, vec![project.button()]));
        assert_eq!(calls_of(&checker), brought, "after an edit: {edited:?}");
        runtime.block_on(checker.stamp());
        let gauges = |checker: &Checker| {
            (checker.gauges.created.load(Ordering::Relaxed), checker.gauges.updated.load(Ordering::Relaxed))
        };
        assert_eq!(gauges(&checker), (1, 2), "the warm-up built one snapshot, which each answer brought up to date");
        project.write_at("node_modules/dep/index.d.ts", "export interface DepProps { fromDep?: string }\n// x\n", true);
        let rebuilt = runtime.block_on(checker.answer(&project.config, vec![project.button()]));
        assert_eq!(calls_of(&checker), built, "built again: {rebuilt:?}");
        assert_eq!(gauges(&checker), (2, 2), "an unannounced change builds afresh");

        assert_eq!(props(&edited), ["fromDep", "label"], "{edited:?}");
        assert_eq!(rooted.components, edited.components);
        assert_eq!(rebuilt.components, edited.components);
        for checker in [checker, cold] {
            runtime.block_on(checker.backend.unwrap().shutdown());
        }
    }

    #[test]
    fn a_warm_up_imports_each_package_the_project_depends_on_but_not_its_types_packages() {
        let project = Warmed::new();
        project.write(
            "package.json",
            r#"{ "dependencies": { "b": "1", "@scope/a": "1", "@types/react": "1" }, "peerDependencies": { "react": "1" }, "devDependencies": { "vitest": "1" } }"#,
        );

        assert_eq!(warm_source(&project.root), "import \"@scope/a\";\nimport \"b\";\nimport \"react\";\n");
        assert_eq!(warm_source(&project.root.join("node_modules/dep")), "", "dep's own package.json lists nothing");
    }

    #[test]
    fn the_checker_stops_past_the_bound_and_keeps_answering_within_it() {
        assert_eq!(Upkeep::decide(Some(100), 768), Upkeep::Keep);
        assert_eq!(Upkeep::decide(None, 768), Upkeep::Keep);
        assert_eq!(Upkeep::decide(Some(768), 768), Upkeep::Keep);
        assert_eq!(Upkeep::decide(Some(800), 768), Upkeep::Down);
    }

    #[test]
    fn the_checker_is_read_after_its_first_program_and_every_fourth() {
        assert_eq!(RSS_CHECK_EVERY, 4);
        let read = (1..=9).filter(|served| Upkeep::checks_memory(*served)).collect::<Vec<_>>();
        assert_eq!(read, [1, 4, 8]);
        assert!(Upkeep::checks_memory(64));
    }

    fn drain<T>(queue: &mut Queue<T>) -> Vec<T> {
        std::iter::from_fn(|| queue.next()).collect()
    }

    fn push(queue: &mut Queue<&'static str>, item: &'static str, priority: Priority) -> SharedPriority {
        let priority = SharedPriority::new(priority);
        queue.push(item, priority.clone());
        priority
    }

    #[test]
    fn an_interactive_request_goes_before_every_background_one_and_each_queue_keeps_its_order() {
        let mut queue = Queue::default();
        push(&mut queue, "fill 1", Priority::Background);
        push(&mut queue, "fill 2", Priority::Background);
        push(&mut queue, "story 1", Priority::Interactive);
        push(&mut queue, "fill 3", Priority::Background);
        push(&mut queue, "story 2", Priority::Interactive);

        assert_eq!(drain(&mut queue), ["story 1", "story 2", "fill 1", "fill 2", "fill 3"]);
    }

    #[test]
    fn a_background_request_raised_while_it_waits_goes_with_the_interactive_ones() {
        let mut queue = Queue::default();
        push(&mut queue, "fill 1", Priority::Background);
        let prefetch = push(&mut queue, "prefetch of the story", Priority::Background);
        push(&mut queue, "story", Priority::Interactive);

        prefetch.raise();

        assert_eq!(drain(&mut queue), ["prefetch of the story", "story", "fill 1"]);
    }

    #[test]
    fn a_waiting_background_request_goes_after_a_bounded_run_of_interactive_ones() {
        assert_eq!(INTERACTIVE_STREAK, 4);
        let mut queue = Queue::default();
        push(&mut queue, "fill 1", Priority::Background);
        push(&mut queue, "fill 2", Priority::Background);
        for story in ["story 1", "story 2", "story 3", "story 4", "story 5", "story 6", "story 7", "story 8", "story 9"]
        {
            push(&mut queue, story, Priority::Interactive);
        }

        assert_eq!(
            drain(&mut queue),
            [
                "story 1", "story 2", "story 3", "story 4", "fill 1", "story 5", "story 6", "story 7", "story 8",
                "fill 2", "story 9"
            ]
        );
    }

    #[test]
    fn interactive_requests_with_no_background_waiting_do_not_count_toward_the_bound() {
        let mut queue = Queue::default();
        for story in ["story 1", "story 2", "story 3", "story 4", "story 5"] {
            push(&mut queue, story, Priority::Interactive);
            assert_eq!(queue.next(), Some(story));
        }
        push(&mut queue, "fill", Priority::Background);
        push(&mut queue, "story 6", Priority::Interactive);

        assert_eq!(drain(&mut queue), ["story 6", "fill"]);
    }

    /// The first test of ADR 0028 S1: a prefetch of a neighbouring story goes after the story shown and before a
    /// fill, in arrival order within each class. On the base there was no neighbour class.
    #[test]
    fn a_neighbour_request_goes_after_an_on_screen_one_and_before_a_fill() {
        let mut queue = Queue::default();
        push(&mut queue, "fill 1", Priority::Background);
        push(&mut queue, "next story 1", Priority::Neighbour);
        push(&mut queue, "story 1", Priority::Interactive);
        push(&mut queue, "fill 2", Priority::Background);
        push(&mut queue, "next story 2", Priority::Neighbour);
        push(&mut queue, "story 2", Priority::Interactive);

        assert_eq!(drain(&mut queue), ["story 1", "story 2", "next story 1", "next story 2", "fill 1", "fill 2"]);
    }

    /// The finding on change 279: with a fill waiting, interactive and neighbour requests arriving by turns used to reset
    /// the run each switch, so the fill never went.
    #[test]
    fn a_waiting_fill_goes_within_the_bound_whichever_classes_are_served_before_it() {
        let mut queue = Queue::default();
        push(&mut queue, "fill", Priority::Background);
        let mut picks = 0;
        loop {
            let class = if picks % 2 == 0 { Priority::Interactive } else { Priority::Neighbour };
            push(&mut queue, "other", class);
            picks += 1;
            match queue.next() {
                Some("fill") => break,
                _ => assert!(picks <= INTERACTIVE_STREAK, "the fill was bypassed {picks} times"),
            }
        }
    }

    /// A request raised keeps the place it was first filed in: it goes before later arrivals of its new class.
    #[test]
    fn a_raised_request_keeps_the_age_it_was_first_filed_at() {
        let mut queue = Queue::default();
        let old = push(&mut queue, "old fill", Priority::Background);
        push(&mut queue, "next story", Priority::Neighbour);
        old.raise_to(Priority::Neighbour);

        assert_eq!(drain(&mut queue), ["old fill", "next story"]);
    }

    /// The queue against a model: by class, then by arrival, except that after [`INTERACTIVE_STREAK`] picks that bypass a
    /// waiting lesser class the oldest lesser request goes.
    #[test]
    fn the_queue_picks_as_a_class_then_arrival_model_with_the_bound_does() {
        let classes = [Priority::Interactive, Priority::Neighbour, Priority::Background];
        for seed in 0..200u64 {
            let (mut queue, mut model, mut bypassed) = (Queue::default(), Vec::<(Priority, u64)>::new(), 0);
            let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            for arrival in 0..40u64 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let class = classes[(state >> 33) as usize % 3];
                queue.push(arrival, SharedPriority::new(class));
                model.push((class, arrival));
                if (state >> 40) % 2 == 0 {
                    let first = model.iter().map(|(class, _)| *class).min().unwrap();
                    let lesser = model.iter().filter(|(class, _)| *class > first).map(|(_, at)| *at).min();
                    let want = match lesser {
                        Some(at) if bypassed >= INTERACTIVE_STREAK => at,
                        _ => model.iter().filter(|(class, _)| *class == first).map(|(_, at)| *at).min().unwrap(),
                    };
                    bypassed = if lesser.is_none() || lesser == Some(want) { 0 } else { bypassed + 1 };
                    model.retain(|(_, at)| *at != want);
                    assert_eq!(queue.next(), Some(want), "seed {seed}, arrival {arrival}");
                }
            }
        }
    }

    /// A neighbour joined by a story moves ahead with it; a fill joined by a neighbour moves ahead of the other fills.
    #[test]
    fn a_request_raised_while_it_waits_goes_with_its_new_class() {
        let mut queue = Queue::default();
        push(&mut queue, "fill 1", Priority::Background);
        let fill = push(&mut queue, "fill 2", Priority::Background);
        push(&mut queue, "next story", Priority::Neighbour);
        let next = push(&mut queue, "next story opened", Priority::Neighbour);

        next.raise();
        fill.raise_to(Priority::Neighbour);
        next.raise_to(Priority::Background);

        assert_eq!(next.get(), Priority::Interactive, "raising never lowers");
        assert_eq!(drain(&mut queue), ["next story opened", "fill 2", "next story", "fill 1"]);
    }

    /// A request cancelled while it waits is dropped when the next is picked: its delivery is handed `None`, never an
    /// outcome, and the checker answers the rest. An interactive request is waited for and cannot be cancelled; a
    /// cancelled one raised again is no longer cancelled. On the base nothing could cancel a queued request.
    #[test]
    fn a_cancelled_request_is_never_answered() {
        let delivered = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut queue = Queue::default();
        let mut queued = |name: &'static str, priority: Priority| {
            let delivered = delivered.clone();
            let delivery = Delivery::new(move |outcome| delivered.lock().unwrap().push((name, outcome.is_some())));
            let priority = SharedPriority::new(priority);
            queue.push((name, delivery), priority.clone());
            priority
        };
        let prefetch = queued("prefetch", Priority::Neighbour);
        let fill = queued("fill", Priority::Background);
        let story = queued("story", Priority::Interactive);
        let raised = queued("prefetch opened", Priority::Neighbour);

        assert!(prefetch.cancel());
        assert!(fill.cancel());
        assert!(raised.cancel());
        assert!(!story.cancel(), "a story someone waits for is not cancelled");
        raised.raise();
        let mut answered = Vec::new();
        while let Some((name, delivery)) = queue.next() {
            answered.push(name);
            delivery.deliver(Some(SemanticOutcome::default()));
        }

        assert_eq!(answered, ["story", "prefetch opened"]);
        assert_eq!(
            *delivered.lock().unwrap(),
            [("prefetch", false), ("fill", false), ("story", true), ("prefetch opened", true)]
        );
        assert!(!story.is_cancelled() && !raised.is_cancelled());
    }

    /// A request the checker took is being converted: a cancel after that leaves it, and it stays answered.
    #[test]
    fn a_request_the_checker_took_is_not_cancelled() {
        let mut queue = Queue::default();
        let taken = push(&mut queue, "prefetch", Priority::Neighbour);
        assert_eq!(queue.next(), Some("prefetch"));

        assert!(!taken.cancel());
        assert!(!taken.is_cancelled());
    }

    /// The streak bound holds across three classes: after a run of the first class while lesser ones wait, the oldest
    /// lesser request goes, whatever its class.
    #[test]
    fn a_waiting_lesser_request_goes_after_a_bounded_run_of_the_first_class() {
        let mut queue = Queue::default();
        push(&mut queue, "fill", Priority::Background);
        push(&mut queue, "next story", Priority::Neighbour);
        for story in ["story 1", "story 2", "story 3", "story 4", "story 5"] {
            push(&mut queue, story, Priority::Interactive);
        }

        assert_eq!(drain(&mut queue), ["story 1", "story 2", "story 3", "story 4", "fill", "story 5", "next story"]);
    }

    /// The bound counts picks of any class: the stories and neighbours answered before the fill all count toward it.
    #[test]
    fn picks_of_every_class_count_toward_the_bound() {
        let mut queue = Queue::default();
        push(&mut queue, "fill", Priority::Background);
        for next in ["next 1", "next 2", "next 3", "next 4", "next 5"] {
            push(&mut queue, next, Priority::Neighbour);
        }
        for story in ["story 1", "story 2", "story 3"] {
            push(&mut queue, story, Priority::Interactive);
        }

        assert_eq!(
            drain(&mut queue),
            ["story 1", "story 2", "story 3", "next 1", "fill", "next 2", "next 3", "next 4", "next 5"]
        );
    }

    /// Navigating A -> B -> A reuses the snapshot containing both roots instead of re-rooting on every switch;
    /// deleting a cached root prunes it from the working set; and `next_working_set` bounds roots to
    /// `MAX_RECENT_ROOTS` in LRU order.
    #[test]
    fn navigating_between_recent_files_reuses_the_snapshot_and_bounds_the_working_set() {
        let project = Warmed::new();
        project.write("Card.tsx", "export function Card(props: { title: string }) { return null; }\n");
        let card = || {
            let output =
                extract(&PipelineOptions { src_dirs: vec![project.root.clone()], ..PipelineOptions::default() });
            crate::targets_of(&output).into_iter().find(|target| target.display_name == "Card").unwrap()
        };
        let runtime = current_thread();
        let mut checker = Checker::default();
        let gauges = |checker: &Checker| {
            (checker.gauges.created.load(Ordering::Relaxed), checker.gauges.updated.load(Ordering::Relaxed))
        };

        let first = runtime.block_on(checker.answer(&project.config, vec![project.button()]));
        runtime.block_on(checker.stamp());
        assert_eq!(props(&first), ["fromDep", "label"]);
        assert_eq!(gauges(&checker), (1, 0));

        let second = runtime.block_on(checker.answer(&project.config, vec![card()]));
        runtime.block_on(checker.stamp());
        assert_eq!(props(&second), ["title"]);
        assert_eq!(gauges(&checker), (1, 1));

        // Navigating back to Button and back to Card hits the existing snapshot with zero extra updates.
        let back_to_button = runtime.block_on(checker.answer(&project.config, vec![project.button()]));
        let back_to_card = runtime.block_on(checker.answer(&project.config, vec![card()]));
        assert_eq!(props(&back_to_button), ["fromDep", "label"]);
        assert_eq!(props(&back_to_card), ["title"]);
        assert_eq!(gauges(&checker), (1, 1), "A -> B -> A -> B must not re-root");

        // Deleting Card.tsx prunes it from the working set on the next update.
        let card_path = project.root.join("Card.tsx");
        std::fs::remove_file(&card_path).unwrap();
        runtime.block_on(checker.take(
            &project.config,
            Job::Changed(SourceChange::Files(vec![card_path.clone()])),
            &mut Queue::default(),
        ));
        let after_delete = runtime.block_on(checker.answer(&project.config, vec![project.button()]));
        assert_eq!(props(&after_delete), ["fromDep", "label"]);
        assert_eq!(checker.live.as_ref().unwrap().roots, [project.root.join("Button.tsx").to_string()]);
        runtime.block_on(checker.backend.take().unwrap().shutdown());

        // LRU eviction bound unit check.
        let mut recent = Vec::new();
        for i in 0..40 {
            recent = super::next_working_set(&recent, &[format!("/f{i}.ts")], &[]);
        }
        assert_eq!(recent.len(), super::MAX_RECENT_ROOTS);
        assert_eq!(recent.first().map(String::as_str), Some("/f8.ts"));
        assert_eq!(recent.last().map(String::as_str), Some("/f39.ts"));
        // Touching the oldest entry moves it to MRU and protects it when a new root arrives (evicting `/f9.ts`).
        recent = super::next_working_set(&recent, &["/f8.ts".to_string()], &[]);
        recent = super::next_working_set(&recent, &["/f40.ts".to_string()], &[]);
        assert_eq!(recent.len(), super::MAX_RECENT_ROOTS);
        assert_eq!(recent.first().map(String::as_str), Some("/f10.ts"));
        assert_eq!(recent[recent.len() - 2].as_str(), "/f8.ts");
        assert_eq!(recent.last().map(String::as_str), Some("/f40.ts"));
    }

    /// A timed-out `tsrs` thread returns within one timeout (never double-waiting on `release`) and is detached so
    /// subsequent requests start a fresh backend and succeed even while the wedged thread remains blocked.
    #[test]
    fn a_timed_out_backend_does_not_double_wait_or_wedge_subsequent_requests() {
        use crate::checker::{Backend, Failure, Served};

        struct Wedged {
            gate: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        }

        impl Served for Wedged {
            fn handle(&self, method: &str, _params: &[u8]) -> Result<String, Failure> {
                match method {
                    "initialize" => Ok("null".to_string()),
                    "parseConfigFile" => Ok(r#"{"options":{"strict":true},"fileNames":[]}"#.to_string()),
                    "createSnapshot" => Ok(r#"{"snapshot":1,"projects":[{"id":"p1"}]}"#.to_string()),
                    // Block until the test drops the gate sender, simulating a permanently hung tsrs call.
                    _ => {
                        self.gate.lock().unwrap().recv().ok();
                        Ok("null".to_string())
                    }
                }
            }

            fn discard(&self, _method: &str, _answer: &str) {}
            fn close(&self) {}
        }

        let project = Warmed::new();
        let runtime = current_thread();
        let (unblock, held) = std::sync::mpsc::channel();
        let wedged = Backend::spawn(1, move || Wedged { gate: std::sync::Mutex::new(held) }).unwrap();

        let mut short_config = project.config.clone();
        short_config.request_timeout = Duration::from_millis(80);
        let mut checker = Checker { backend: Some(wedged), ..Checker::default() };

        let started = std::time::Instant::now();
        let timed_out = runtime.block_on(checker.answer(&short_config, vec![project.button()]));
        let elapsed = started.elapsed();

        assert!(timed_out.unavailable.is_some(), "{timed_out:?}");
        assert!(
            timed_out.diagnostics.iter().any(|d| d.message.contains("timed out")),
            "expected timeout diagnostic: {:?}",
            timed_out.diagnostics
        );
        // Must complete in ~1x timeout (80ms), NOT 2x timeout (160ms) from a blocking `release()` call.
        assert!(
            elapsed < Duration::from_millis(145),
            "timeout waited {elapsed:?} (expected single timeout, not 2x double-wait)"
        );
        assert!(checker.backend.is_none(), "wedged backend must be detached immediately");
        assert_eq!(checker.restarts, 1);

        // Even while the old wedged thread is STILL blocked (`unblock` held open), the next request starts a fresh
        // real backend and succeeds cleanly.
        let recovered = runtime.block_on(checker.answer(&project.config, vec![project.button()]));
        assert_eq!(recovered.diagnostics, []);
        assert_eq!(props(&recovered), ["fromDep", "label"]);
        assert!(checker.backend.is_some());

        drop(unblock);
        runtime.block_on(checker.backend.take().unwrap().shutdown());
    }
}
