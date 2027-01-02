//! The checker a run asks: the `tsrs` crates linked into this process, asked through `tsrs_api::Session` with the
//! methods and JSON of `tsc --api` ([`crate::rpc`]).
//!
//! The linked checker answers on threads of its own with a 512 MiB stack, the stack the `tsrs` binary serves on. A
//! query runs on the thread that calls it, and a type nested 2,000 deep overflows a default 2 MiB thread: a stack
//! overflow aborts the whole process and cannot be caught. Callers on any thread send it requests over a channel, one
//! per checker thread (a lane), and each thread answers its own one at a time, in the order they arrive; a run that asks
//! several programs at once sends each program's requests down a lane of its own ([`Client::lane`]). Every lane asks
//! the same session.
//!
//! It is guarded so that it does not take its host (Node, Storybook) down with it:
//!
//! - **Panics.** A panic inside the checker comes back as an error to the request that caused it, and every lane then
//!   stops: a request any lane takes afterwards fails, and the last lane to leave closes the session, as a crashed
//!   process would end. A session a panic unwound through is not asked again, so no later answer comes from state it
//!   left half-built. The caller starts a fresh one ([`crate::on_demand`] does, up to its restart limit; a
//!   whole-project run fails on the first lane's error and answers structurally). A panic `tsrs` itself reports as the
//!   client's fault (an unknown `moduleResolution`) is an error like any other, and the session keeps answering.
//! - **Nesting.** `tsrs` parses on threads of its own with a 256 MiB stack, which a file nested a few hundred thousand
//!   brackets deep overflows (measured on macOS arm64: an object type 200,000 deep parses, 300,000 aborts). Every file
//!   the checker reads from the disk is measured first ([`nesting`]), and a request that read one nested deeper than
//!   [`MAX_NESTING`] fails with an error that names it, so its components keep their structural answer. Requests that
//!   build snapshots, which are the ones that read files, run one at a time across the lanes, so a refusal is the
//!   request's that met it; any other request that sees a refusal fails too.
//! - **Work on the thread.** A caller that would wait for every answer anyway (the on-demand checker) can run its whole
//!   conversion on a lane's own thread ([`Client::run_on_thread`]): the requests it makes there are answered in place,
//!   with the same guards, and no answer crosses a channel. Each request is still bounded by the caller's deadline.
//! - **Memory.** [`Backend::memory_mib`] reads what the linked checker holds: the resident part of the address range
//!   `tsrs` allocates its arenas from, which leaves out the host's own memory. [`crate::on_demand`] bounds it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use camino::{Utf8Path, Utf8PathBuf};
use rustc_hash::FxHashSet;
use serde_json::Value;
use serde_json::value::RawValue;
use tokio::sync::oneshot;
use tsrs_api::{ErrorKind, Handler, Response, Session, SessionOptions};
use tsrs_vfs::{FS, bundled, osvfs, wrapvfs};

use crate::kept::{Reads, Recording};

/// The stack of the thread the linked checker answers on: what the `tsrs` binary gives each of its threads.
const CHECKER_STACK_BYTES: usize = 512 << 20;

/// The deepest bracket nesting a file may have for the linked checker to read it: twice the 10,000 levels the deep-type
/// tests print in full, and a tenth of the 200,000 an object type was measured to parse at on `tsrs`'s 256 MiB parse
/// threads (300,000 overflows them, which aborts the process).
pub(crate) const MAX_NESTING: usize = 20_000;

/// Why the checker did not answer a request.
#[derive(Debug)]
pub(crate) enum RequestError {
    /// The checker answered with an error (a panic inside it among them): this request failed.
    Rejected(String),
    /// No answer came within the deadline.
    Timeout { method: String, after: Duration },
    /// The checker was stopped, or its session could not be created.
    Closed,
    /// The request could not be written as JSON, or the answer is not JSON.
    Malformed(String),
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestError::Rejected(message) | RequestError::Malformed(message) => f.write_str(message),
            RequestError::Timeout { method, after } => write!(f, "request {method:?} timed out after {after:?}"),
            RequestError::Closed => f.write_str("session shut down"),
        }
    }
}

/// The linked checker: the first of the threads that share its session, and the way to them.
pub(crate) struct Backend {
    client: Client,
    thread: JoinHandle<()>,
    threads: usize,
    /// Set by a thread, before it answers, when no thread will answer anything more: a panic unwound through the
    /// session.
    ended: Arc<AtomicBool>,
    /// Disconnected once every thread has left and the last has closed the session.
    closed: mpsc::Receiver<()>,
}

impl Backend {
    /// Spawns the checker thread, which creates its session there: the session's work, from the first request on,
    /// runs on that thread's stack. With `threads` above one it starts as many more, each answering a queue of its own
    /// (a lane, [`Client::lane`]) on the same session: requests about one program wait for each other (each program
    /// has one checker, which `tsrs_api` locks for the length of a request), so a run that sends the requests about
    /// each of its programs down a lane of its own has them answered at once. A thread that cannot be spawned is an
    /// error that says so.
    pub(crate) fn start(project_root: &Utf8Path, threads: usize) -> Result<Backend, String> {
        Backend::start_noting(project_root, threads, None)
    }

    /// [`Backend::start`], every question the session asks of the disk noted in `reads` ([`crate::kept`]).
    pub(crate) fn start_noting(
        project_root: &Utf8Path,
        threads: usize,
        reads: Option<Arc<Reads>>,
    ) -> Result<Backend, String> {
        let cwd = project_root.to_string();
        let root = Arc::new(project_root.to_owned());
        Backend::spawn_with_root(threads, Some(root), move || TsrsSession::open(cwd, reads))
    }

    /// Spawns the checker threads over the session `open` makes on the first.
    #[cfg(test)]
    pub(crate) fn spawn<S: Served + Send + Sync + 'static>(
        threads: usize,
        open: impl FnOnce() -> S + Send + 'static,
    ) -> Result<Backend, String> {
        Backend::spawn_with_root(threads, None, open)
    }

    pub(crate) fn spawn_with_root<S: Served + Send + Sync + 'static>(
        threads: usize,
        project_root: Option<Arc<Utf8PathBuf>>,
        open: impl FnOnce() -> S + Send + 'static,
    ) -> Result<Backend, String> {
        let (lanes, queues): (Vec<_>, Vec<_>) = (0..threads.max(1)).map(|_| mpsc::channel()).unzip();
        let threads = lanes.len();
        let ended = Arc::new(AtomicBool::new(false));
        let thread_ended = Arc::clone(&ended);
        let (closing, closed) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("caliper-checker".to_string())
            .stack_size(CHECKER_STACK_BYTES)
            .spawn(move || serve(open, queues, thread_ended, closing))
            .map_err(|error| format!("could not start the checker thread: {error}"))?;
        Ok(Backend {
            client: Client { lanes: lanes.into(), lane: 0, in_place: None, project_root },
            thread,
            threads,
            ended,
            closed,
        })
    }

    /// How many programs a run asks at once: one per thread.
    pub(crate) fn parallel_programs(&self) -> usize {
        self.threads
    }

    pub(crate) fn client(&self) -> Client {
        self.client.clone()
    }

    /// Whether the checker still answers. It stops once a panic has unwound through its session, before its thread
    /// has finished closing it.
    pub(crate) fn is_alive(&self) -> bool {
        !self.ended.load(Ordering::Acquire) && !self.thread.is_finished()
    }

    /// What the checker holds, in MiB: the resident part of the address range the `tsrs` crates allocate their arenas
    /// from. That range is theirs alone, so the host's memory is not counted, and a closed session gives its programs'
    /// part of it back. `None` when it cannot be read.
    pub(crate) fn memory_mib(&self) -> Option<u64> {
        arena_mib()
    }

    /// Stops the checker. Its threads finish the request they are in, close the session and exit on their own: they
    /// are not waited for, so a hung request cannot hold the caller.
    pub(crate) async fn shutdown(self) {
        self.client.stop();
    }

    /// Stops the checker and waits up to `wait` for its threads to close the session, so what the session held is
    /// given back before a fresh one is read. For a replacement between requests, when nothing is in progress.
    pub(crate) async fn shutdown_within(self, wait: Duration) {
        self.client.stop();
        // The threads drop their ends once the session is closed.
        self.closed.recv_timeout(wait).ok();
    }
}

/// The resident MiB of the address range every `tsrs` arena is carved from (`tsrs_core::reserve`, one range per
/// process): the nodes, symbols and types of the programs the linked checker holds. Reading it asks the kernel which
/// of the range's pages are resident (`mincore`), about 6 ms on macOS arm64. 0 before the checker has allocated.
#[cfg(unix)]
pub(crate) fn arena_mib() -> Option<u64> {
    let resident = tsrs_core::memsplit::resident(tsrs_core::reserve::base().addr(), tsrs_core::reserve::RESERVE);
    u64::try_from(resident >> 20).ok()
}

/// Elsewhere `tsrs` keeps plain pointers, with no one range to read.
#[cfg(not(unix))]
pub(crate) fn arena_mib() -> Option<u64> {
    None
}

/// Estimates the worst-case parser recursion depth of `text` in a single linear pass: `(`, `[` and `{` counted
/// together, `<` apart, template `${...}` interpolations tracked on top of brackets, chained conditional `?` tracked
/// per bracket depth (skipping `??`, `?.` and optional markers such as `?:`), and consecutive unary/postfix operator
/// runs (`!`, `~`, `+`, `-`, `typeof`, `void`, `delete`, `await`, `keyof`, `readonly`, `unique`). Line/block comments
/// and single-line quoted strings are skipped so prose and banners do not trigger false positives; angles are counted
/// apart because the `>` of every `=>` closes one. Regex literals, template text and JSX text are not tracked, so the
/// skipping above can swallow real nesting; the raw bracket depth, which skips nothing, bounds that miss (a false
/// refusal only degrades to the fallback, a missed one overflows the parser's stack).
pub(crate) fn nesting(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut raw, mut raw_deepest) = (0usize, 0usize);
    for byte in bytes {
        match byte {
            b'(' | b'[' | b'{' => {
                raw += 1;
                raw_deepest = raw_deepest.max(raw);
            }
            b')' | b']' | b'}' => raw = raw.saturating_sub(1),
            _ => {}
        }
    }
    let (mut brackets, mut angles, mut unary_run, mut deepest) = (0usize, 0usize, 0usize, 0usize);
    let mut conds: Vec<usize> = vec![0];
    let mut template_opens: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Skip line and block comments (`// ... \n`, `/* ... */`).
        if byte == b'/' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'/' => {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                b'*' => {
                    i += 2;
                    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                _ => {}
            }
        }
        // Skip single-line `'...'` and `"..."` literals, stopping at unescaped newlines so an apostrophe in JSX text
        // cannot consume the rest of the file.
        if byte == b'"' || byte == b'\'' {
            unary_run = 0;
            let quote = byte;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$') {
                i += 1;
            }
            match &bytes[start..i] {
                b"typeof" | b"void" | b"delete" | b"await" | b"keyof" | b"readonly" | b"unique" => {
                    unary_run += 1;
                    deepest = deepest.max(unary_run);
                }
                _ => unary_run = 0,
            }
            continue;
        }
        match byte {
            b'!' | b'~' | b'+' | b'-' => {
                unary_run += 1;
                deepest = deepest.max(unary_run);
            }
            b'(' | b'[' | b'{' => {
                unary_run = 0;
                brackets += 1;
                conds.push(0);
                if byte == b'{' && i > 0 && bytes[i - 1] == b'$' {
                    template_opens.push(brackets);
                }
                deepest = deepest.max(brackets + template_opens.len());
            }
            b')' | b']' | b'}' => {
                unary_run = 0;
                if byte == b'}' && template_opens.last() == Some(&brackets) {
                    template_opens.pop();
                }
                brackets = brackets.saturating_sub(1);
                if conds.len() > 1 {
                    conds.pop();
                }
                while template_opens.last().is_some_and(|&depth| depth > brackets) {
                    template_opens.pop();
                }
            }
            b'<' => {
                unary_run = 0;
                angles += 1;
                deepest = deepest.max(angles);
            }
            b'>' => {
                unary_run = 0;
                angles = angles.saturating_sub(1);
            }
            b';' | b',' => {
                unary_run = 0;
                if let Some(top) = conds.last_mut() {
                    *top = 0;
                }
            }
            b'?' => {
                unary_run = 0;
                let prev = i.checked_sub(1).map(|p| bytes[p]);
                let next = bytes.get(i + 1).copied();
                let skip = prev == Some(b'?')
                    || next == Some(b'?')
                    || next == Some(b'.')
                    || matches!(
                        bytes[i + 1..].iter().copied().find(|b| !b.is_ascii_whitespace()),
                        Some(b':' | b',' | b')' | b']' | b';' | b'=')
                    );
                if !skip && let Some(top) = conds.last_mut() {
                    *top += 1;
                    deepest = deepest.max(brackets + *top);
                }
            }
            _ => unary_run = 0,
        }
        i += 1;
    }
    deepest.max(raw_deepest)
}

enum Job {
    Request(Asked),
    /// Work to run on the lane's thread, its requests answered in place ([`Client::run_on_thread`]).
    Run(Run),
    /// Close the session and end the thread; requests sent after it fail as from a stopped checker.
    Stop,
}

/// Work closure executed on a lane thread with in-place session access and the lane's persistent runtime.
type RunWork = Box<dyn FnOnce(Arc<dyn Ask>, &tokio::runtime::Runtime) + Send>;

/// Work for a lane's thread, given the session to ask in place and the lane's persistent async runtime.
struct Run {
    work: RunWork,
    progress: Arc<Progress>,
}

/// How far work on a lane's thread is, for the caller that waits for it to bound each request it makes by its deadline.
struct Progress {
    /// When the request in progress started, and its method; when the work was sent, until it starts; `None` between
    /// requests.
    since: Mutex<Option<(Instant, &'static str)>>,
    /// Set once the caller stopped waiting: the work is not started, and its later requests fail as to a stopped
    /// checker, except a release, so it gives back what it holds.
    cancelled: AtomicBool,
}

impl Progress {
    fn set(&self, since: Option<(Instant, &'static str)>) {
        *self.since.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = since;
    }

    fn since(&self) -> Option<(Instant, &'static str)> {
        *self.since.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The session as work on a lane's thread asks it: in place, one request at a time, with the guards a lane applies to
/// the requests of its queue.
trait Ask: Send + Sync {
    fn ask(&self, method: &'static str, params: &[u8]) -> Result<String, RequestError>;
    /// The thread the work runs on: a request from any other goes through the lane's queue.
    fn thread(&self) -> ThreadId;
}

/// Stops waiting for work on a lane's thread when the wait is dropped (its caller gave up or was cancelled).
struct Abandon(Arc<Progress>);

impl Drop for Abandon {
    fn drop(&mut self) {
        self.0.cancelled.store(true, Ordering::Release);
    }
}

struct Asked {
    method: &'static str,
    params: Vec<u8>,
    reply: oneshot::Sender<Result<String, String>>,
}

/// A handle that sends requests to a running checker: the sending ends of its queues, one per thread, and the one this
/// client sends to. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Client {
    lanes: Arc<[mpsc::Sender<Job>]>,
    lane: usize,
    /// The session, asked in place, when this client was given to work on its lane's thread.
    in_place: Option<Arc<dyn Ask>>,
    /// The session's working directory (`TsrsSession::open`), for resolving relative paths such as `tsconfig`.
    project_root: Option<Arc<Utf8PathBuf>>,
}

impl Client {
    /// The client whose requests the `lane`th thread of the checker answers ([`Backend::start`]).
    pub(crate) fn lane(&self, lane: usize) -> Client {
        Client { lanes: self.lanes.clone(), lane, in_place: None, project_root: self.project_root.clone() }
    }

    /// Resolves `path` against the session's `project_root` when one is set, matching `TsrsSession::open`.
    pub(crate) fn resolve_path(&self, path: &str) -> Utf8PathBuf {
        self.project_root.as_deref().map_or_else(|| Utf8PathBuf::from(path), |root| root.join(path))
    }

    /// Runs `work` on the thread of this client's lane, after the requests queued before it, and returns what it
    /// returns. The client `work` is given asks the session in place from that thread, with no channel between: a
    /// request costs no thread hop either way. The wait is bounded as each of its requests would be: past `deadline`
    /// inside one request (or before the work starts), this stops waiting with a timeout, and the work's later requests
    /// fail. A panic in the session ends the lane as one in a queued request does; a panic in `work` itself leaves the
    /// session answering, and the wait ends as from a stopped checker.
    pub(crate) async fn run_on_thread<T: Send + 'static>(
        &self,
        deadline: Duration,
        work: impl FnOnce(Client, &tokio::runtime::Runtime) -> T + Send + 'static,
    ) -> Result<T, RequestError> {
        let progress =
            Arc::new(Progress { since: Mutex::new(Some((Instant::now(), "run"))), cancelled: AtomicBool::new(false) });
        let abandon = Abandon(progress.clone());
        let (reply, mut answer) = oneshot::channel();
        let (lanes, lane, project_root) = (self.lanes.clone(), self.lane, self.project_root.clone());
        let work: RunWork = Box::new(move |in_place, runtime| {
            let client = Client { lanes, lane, in_place: Some(in_place), project_root };
            reply.send(work(client, runtime)).ok();
        });
        let Some(jobs) = self.lanes.get(self.lane % self.lanes.len().max(1)) else {
            return Err(RequestError::Closed);
        };
        if jobs.send(Job::Run(Run { work, progress: progress.clone() })).is_err() {
            return Err(RequestError::Closed);
        }
        loop {
            // Until the request in progress (or the wait for the work to start) is past its deadline.
            let wait = progress.since().map_or(deadline, |(since, _)| deadline.saturating_sub(since.elapsed()));
            match tokio::time::timeout(wait, &mut answer).await {
                Ok(Ok(done)) => {
                    drop(abandon);
                    return Ok(done);
                }
                Ok(Err(_dropped)) => return Err(RequestError::Closed),
                Err(_elapsed) => {
                    if let Some((since, method)) = progress.since()
                        && since.elapsed() >= deadline
                    {
                        return Err(RequestError::Timeout { method: method.to_string(), after: deadline });
                    }
                }
            }
        }
    }

    /// One request, its parameters the JSON text `params`, its answer the `result` as the JSON text it arrived as. The
    /// wait is bounded by `deadline`.
    pub(crate) async fn request_raw(
        &self,
        method: &'static str,
        params: Vec<u8>,
        deadline: Duration,
    ) -> Result<Box<RawValue>, RequestError> {
        if let Some(in_place) =
            self.in_place.as_ref().filter(|in_place| in_place.thread() == std::thread::current().id())
        {
            let text = in_place.ask(method, &params)?;
            return RawValue::from_string(text)
                .map_err(|_invalid| RequestError::Malformed(format!("{method} answered with text that is not JSON")));
        }
        let (reply, answer) = oneshot::channel();
        let asked = Asked { method, params, reply };
        let Some(jobs) = self.lanes.get(self.lane % self.lanes.len().max(1)) else {
            return Err(RequestError::Closed);
        };
        if jobs.send(Job::Request(asked)).is_err() {
            return Err(RequestError::Closed);
        }
        let answered = match tokio::time::timeout(deadline, answer).await {
            Ok(Ok(answered)) => answered,
            // The thread ended without answering: stopped, or its session could not be created.
            Ok(Err(_dropped)) => return Err(RequestError::Closed),
            Err(_elapsed) => return Err(RequestError::Timeout { method: method.to_string(), after: deadline }),
        };
        match answered {
            Ok(text) => RawValue::from_string(text)
                .map_err(|_invalid| RequestError::Malformed(format!("{method} answered with text that is not JSON"))),
            Err(message) => Err(RequestError::Rejected(message)),
        }
    }

    fn stop(&self) {
        // A thread that already ended has nothing to stop.
        for jobs in self.lanes.iter() {
            jobs.send(Job::Stop).ok();
        }
    }
}

/// Why the checker did not answer a request.
pub(crate) struct Failure {
    pub(crate) message: String,
    /// A panic unwound through the session, which is not asked again.
    pub(crate) panicked: bool,
}

/// What the checker thread asks: the `tsrs` session, or a stand-in in the tests.
pub(crate) trait Served {
    /// Answers one request with its JSON text.
    fn handle(&self, method: &str, params: &[u8]) -> Result<String, Failure>;
    /// Releases the snapshot an answer of `method` made, when that answer will not reach the caller, who could then
    /// never release it.
    fn discard(&self, method: &str, answer: &str);
    fn close(&self);
}

/// The snapshot an answer of `method` made: `createSnapshot` and `updateSnapshot` each make one, which lives until it
/// is released.
fn snapshot_made(method: &str, answer: &str) -> Option<u64> {
    if !matches!(method, "createSnapshot" | "updateSnapshot") {
        return None;
    }
    serde_json::from_str::<Value>(answer).ok()?.get("snapshot")?.as_u64()
}

/// Refusals and active non-snapshot lanes guarded by one lock so entering, leaving, and draining are atomic.
#[derive(Default)]
struct RefusalState {
    /// Files nested past [`MAX_NESTING`] the session was refused, tagged with the calling thread's id.
    refused: Vec<(ThreadId, String, usize)>,
    /// Lane threads currently inside a non-snapshot request, so one lane does not drain another's helper refusals.
    active_lanes: FxHashSet<ThreadId>,
}

/// A `tsrs` session over the disk, where every file is measured before the session reads it.
struct TsrsSession {
    session: Arc<Session>,
    refusals: Arc<Mutex<RefusalState>>,
    /// Held alone by file-reading requests (`createSnapshot`, `updateSnapshot`, `parseConfigFile`), and shared by
    /// every other request across the lanes.
    building: RwLock<()>,
}

/// Removes a lane thread from `active_lanes` and drains its refusals even if `handle_request` unwinds.
struct ActiveLane<'a> {
    refusals: &'a Mutex<RefusalState>,
    tid: ThreadId,
    left: bool,
}

impl<'a> ActiveLane<'a> {
    fn enter(refusals: &'a Mutex<RefusalState>, tid: ThreadId) -> Self {
        refusals.lock().unwrap_or_else(std::sync::PoisonError::into_inner).active_lanes.insert(tid);
        Self { refusals, tid, left: false }
    }

    fn leave_and_drain(mut self) -> Option<(String, usize)> {
        self.left = true;
        drain_for_lane(self.refusals, self.tid)
    }
}

impl Drop for ActiveLane<'_> {
    fn drop(&mut self) {
        if !self.left {
            let _ = drain_for_lane(self.refusals, self.tid);
        }
    }
}

/// Atomically leaves `active_lanes` for `tid` and drains its own refusals; non-lane helper refusals are drained only
/// once no other lane remains active so concurrent lanes never steal each other's refusals.
fn drain_for_lane(refusals: &Mutex<RefusalState>, tid: ThreadId) -> Option<(String, usize)> {
    let mut state = refusals.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    state.active_lanes.remove(&tid);
    let all_idle = state.active_lanes.is_empty();
    let mut found = None;
    state.refused.retain(|(recorded_tid, file, depth)| {
        let mine = *recorded_tid == tid || all_idle;
        if mine {
            if found.is_none() {
                found = Some((file.clone(), *depth));
            }
            false
        } else {
            true
        }
    });
    found
}

impl TsrsSession {
    /// With `reads`, every question the session asks of the disk is noted there ([`crate::kept`]) with the answer the
    /// session got; a file refused for its nesting also spoils the notes, so a run that met one keeps no answer.
    fn open(cwd: String, reads: Option<Arc<Reads>>) -> TsrsSession {
        let refusals: Arc<Mutex<RefusalState>> = Arc::default();
        let noted = Arc::clone(&refusals);
        let spoiled = reads.clone();
        let measured = wrapvfs::wrap(
            osvfs::fs(),
            wrapvfs::Replacements {
                read_file: Some(Box::new(move |path: &str| {
                    let text = osvfs::fs().read_file(path)?;
                    let depth = nesting(&text);
                    if depth <= MAX_NESTING {
                        return Some(text);
                    }
                    noted.lock().unwrap_or_else(std::sync::PoisonError::into_inner).refused.push((
                        std::thread::current().id(),
                        path.to_string(),
                        depth,
                    ));
                    if let Some(reads) = &spoiled {
                        reads.spoil();
                    }
                    None
                })),
                ..wrapvfs::Replacements::default()
            },
        );
        // Noted outside the measuring, so each question is noted as the session saw it answered: a refused file as
        // absent, which the disk does not answer again.
        let fs: Arc<dyn FS> = match reads {
            Some(reads) => Arc::new(bundled::wrap_fs(Recording { inner: measured, reads })),
            None => Arc::new(bundled::wrap_fs(measured)),
        };
        let session = Session::new(SessionOptions::new(cwd, bundled::lib_path(), fs, false));
        TsrsSession { session, refusals, building: RwLock::new(()) }
    }

    /// Answers one request and the refusals it met. File-reading requests (`createSnapshot`, `updateSnapshot`,
    /// `parseConfigFile`) hold `building.write()` exclusively across lanes so every refusal recorded during them
    /// belongs to them. Other requests atomically track `active_lanes` and drain only their own refusals (and helper
    /// refusals only once all lanes are idle), so one refused file never poisons subsequent requests.
    fn answer(&self, method: &str, params: &[u8]) -> (tsrs_api::ApiResult<Response>, Option<(String, usize)>) {
        if matches!(method, "createSnapshot" | "updateSnapshot" | "parseConfigFile") {
            let _alone = self.building.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.refusals.lock().unwrap_or_else(std::sync::PoisonError::into_inner).refused.clear();
            let answered = self.session.handle_request(method, params);
            let refused =
                std::mem::take(&mut self.refusals.lock().unwrap_or_else(std::sync::PoisonError::into_inner).refused)
                    .into_iter()
                    .next()
                    .map(|(_, file, depth)| (file, depth));
            (answered, refused)
        } else if method == "release" {
            let _beside = self.building.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            (self.session.handle_request(method, params), None)
        } else {
            let _beside = self.building.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            let tid = std::thread::current().id();
            let active = ActiveLane::enter(&self.refusals, tid);
            let answered = self.session.handle_request(method, params);
            let found = active.leave_and_drain();
            (answered, found)
        }
    }
}

impl Served for TsrsSession {
    fn handle(&self, method: &str, params: &[u8]) -> Result<String, Failure> {
        let (answered, refused) = self.answer(method, params);
        if let Some((file, depth)) = refused {
            // The session answered without the file, which it took for missing: not an answer to give, and a snapshot
            // it made for it would be held with no one to release it.
            if let Ok(Response::Json(text)) = &answered {
                self.discard(method, text);
            }
            let message = format!(
                "{file} nests syntax {depth} deep, more than the {MAX_NESTING} the built-in checker reads without \
                 risking a stack overflow; its components keep their structural answer"
            );
            return Err(Failure { message, panicked: false });
        }
        match answered {
            Ok(Response::Json(text)) => Ok(text),
            Ok(Response::Binary(_)) => {
                Err(Failure { message: format!("{method} answered in binary, not JSON"), panicked: false })
            }
            Err(error) => {
                let message = error.to_string();
                // `tsrs_api` catches a panic in a handler and reports it as an internal error that says so.
                let panicked = error.kind == ErrorKind::Internal && message.starts_with("panic: ");
                Err(Failure { message, panicked })
            }
        }
    }

    fn discard(&self, method: &str, answer: &str) {
        if let Some(snapshot) = snapshot_made(method, answer) {
            let params = serde_json::json!({ "snapshot": snapshot }).to_string();
            if let Err(error) = self.session.handle_request("release", params.as_bytes()) {
                tracing::debug!(snapshot, %error, "could not release the snapshot of an answer nobody receives");
            }
        }
    }

    fn close(&self) {
        self.session.close();
    }
}

/// The checker threads: one session, each thread answering the requests of its queue (its lane) in turn. The first
/// thread creates the session and starts the others.
fn serve<S: Served + Send + Sync + 'static>(
    open: impl FnOnce() -> S,
    queues: Vec<mpsc::Receiver<Job>>,
    ended: Arc<AtomicBool>,
    closing: mpsc::Sender<()>,
) {
    let session = Arc::new(open());
    let left = Arc::new(AtomicUsize::new(queues.len()));
    let mut queues = queues.into_iter();
    let Some(own) = queues.next() else {
        catch_unwind(AssertUnwindSafe(|| session.close())).ok();
        return;
    };
    for (index, queue) in queues.enumerate() {
        let lane = Lane {
            session: session.clone(),
            ended: ended.clone(),
            left: left.clone(),
            _closing: closing.clone(),
            runtime: None,
        };
        let spawned = std::thread::Builder::new()
            .name(format!("caliper-checker-{}", index + 1))
            .stack_size(CHECKER_STACK_BYTES)
            .spawn(move || lane.answer(&queue));
        // Its queue is dropped with the closure, so its lane's requests fail as from a stopped checker.
        if spawned.is_err() {
            left.fetch_sub(1, Ordering::AcqRel);
        }
    }
    Lane { session, ended, left, _closing: closing, runtime: None }.answer(&own);
}

/// The message of a request a lane refuses because a panic unwound through the session.
const STOPPED: &str = "the built-in checker stopped: a panic unwound through its session";

/// One request to the session, a panic caught as a failure that says so.
fn handled<S: Served>(session: &S, method: &'static str, params: &[u8]) -> Result<String, Failure> {
    catch_unwind(AssertUnwindSafe(|| session.handle(method, params))).unwrap_or_else(|panic| {
        let text = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("a panic with no message");
        Err(Failure { message: format!("panic: {text}"), panicked: true })
    })
}

/// The session as work on a lane's thread asks it ([`Client::run_on_thread`]).
struct InPlace<S> {
    session: Arc<S>,
    ended: Arc<AtomicBool>,
    progress: Arc<Progress>,
    thread: ThreadId,
    /// Set when this lane is to leave: a panic unwound through the session. Requests after it fail as to a stopped
    /// checker, as they would once the lane's thread had ended.
    left: AtomicBool,
}

impl<S: Served + Send + Sync> Ask for InPlace<S> {
    fn ask(&self, method: &'static str, params: &[u8]) -> Result<String, RequestError> {
        let released = method == "release";
        if self.left.load(Ordering::Acquire) || (self.progress.cancelled.load(Ordering::Acquire) && !released) {
            return Err(RequestError::Closed);
        }
        if self.ended.load(Ordering::Acquire) {
            self.left.store(true, Ordering::Release);
            return Err(RequestError::Rejected(STOPPED.to_string()));
        }
        self.progress.set(Some((Instant::now(), method)));
        let answered = handled(&*self.session, method, params);
        self.progress.set(None);
        match answered {
            Ok(text) => Ok(text),
            Err(Failure { message, panicked }) => {
                if panicked {
                    tracing::warn!(method, %message, "the built-in checker panicked; it is replaced");
                    self.ended.store(true, Ordering::Release);
                    self.left.store(true, Ordering::Release);
                }
                Err(RequestError::Rejected(message))
            }
        }
    }

    fn thread(&self) -> ThreadId {
        self.thread
    }
}

/// What one checker thread shares with the others.
struct Lane<S> {
    session: Arc<S>,
    /// Set, before its reply, by the thread whose request a panic unwound through: no thread answers after it.
    ended: Arc<AtomicBool>,
    /// The threads that have not left; the last to leave closes the session.
    left: Arc<AtomicUsize>,
    /// Dropped as the thread leaves: [`Backend::closed`] disconnects once every thread has.
    _closing: mpsc::Sender<()>,
    /// Persistent single-threaded runtime built lazily on the first [`Job::Run`] so `OnDemand` does not create and
    /// drop an async runtime on every request.
    runtime: Option<tokio::runtime::Runtime>,
}

impl<S: Served + Send + Sync + 'static> Lane<S> {
    /// The requests of `queue` in turn, until the thread is stopped, every sender is gone, or a panic unwound through
    /// the session on any thread. A panic is caught here too, should one escape `tsrs`'s own catch.
    fn answer(mut self, queue: &mpsc::Receiver<Job>) {
        for job in queue {
            let asked = match job {
                Job::Request(asked) => asked,
                Job::Run(run) => {
                    if self.ended.load(Ordering::Acquire) {
                        // Dropping the work tells its caller the checker stopped.
                        break;
                    }
                    if !self.run(run) {
                        break;
                    }
                    continue;
                }
                Job::Stop => break,
            };
            if self.ended.load(Ordering::Acquire) {
                asked.reply.send(Err(STOPPED.to_string())).ok();
                break;
            }
            // A caller that stopped waiting (its deadline passed, its run ended) is not answered.
            if asked.reply.is_closed() {
                continue;
            }
            let session = &self.session;
            let answered = handled(&**session, asked.method, &asked.params);
            match answered {
                Ok(text) => {
                    // A caller that stopped waiting meanwhile (its deadline passed) never learns of a snapshot this
                    // made.
                    if let Err(Ok(unread)) = asked.reply.send(Ok(text)) {
                        session.discard(asked.method, &unread);
                    }
                }
                Err(Failure { message, panicked }) => {
                    if panicked {
                        tracing::warn!(method = asked.method, %message, "the built-in checker panicked; it is replaced");
                        // Before the reply, so the caller never sends its next request to a session that will not
                        // answer, and before any other lane takes its next.
                        self.ended.store(true, Ordering::Release);
                        asked.reply.send(Err(message)).ok();
                        break;
                    }
                    asked.reply.send(Err(message)).ok();
                }
            }
        }
        if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            // A session a panic left half-built may panic again while it closes; the thread ends either way.
            catch_unwind(AssertUnwindSafe(|| self.session.close())).ok();
        }
    }

    /// Runs work on this thread, its requests answered in place; whether the lane goes on answering (no panic unwound
    /// through the session meanwhile). Work whose caller stopped waiting is not started; a panic in the work itself is
    /// caught, and its caller learns of it as of a stopped checker.
    fn run(&mut self, Run { work, progress }: Run) -> bool {
        if progress.cancelled.load(Ordering::Acquire) {
            return true;
        }
        let runtime = match self.runtime.as_ref() {
            Some(runtime) => runtime,
            None => match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => self.runtime.insert(runtime),
                Err(error) => {
                    tracing::warn!(%error, "could not start an async runtime on the checker thread");
                    return true;
                }
            },
        };
        progress.set(None);
        let in_place = Arc::new(InPlace {
            session: self.session.clone(),
            ended: self.ended.clone(),
            progress,
            thread: std::thread::current().id(),
            left: AtomicBool::new(false),
        });
        let asked: Arc<dyn Ask> = in_place.clone();
        if catch_unwind(AssertUnwindSafe(|| work(asked, runtime))).is_err() {
            tracing::warn!("work on the built-in checker's thread panicked; the checker keeps answering");
        }
        !in_place.left.load(Ordering::Acquire) && !self.ended.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use serde_json::json;

    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    fn linked() -> Backend {
        Backend::start(Utf8Path::new("/"), 1).unwrap()
    }

    async fn ask(client: &Client, method: &'static str, params: Value) -> Result<Value, RequestError> {
        let answer = client.request_raw(method, serde_json::to_vec(&params).unwrap(), Duration::from_secs(120)).await?;
        Ok(serde_json::from_str(answer.get()).unwrap())
    }

    /// A program of `file` holding `text`, held in the checker's memory: its snapshot and project.
    async fn program(client: &Client, file: &str, text: &str, resolution: u32) -> Result<Value, RequestError> {
        let options =
            json!({ "strict": true, "noEmit": true, "target": 9, "module": 99, "moduleResolution": resolution });
        let created = ask(
            client,
            "createSnapshot",
            json!({
                "fileSystem": { "kind": "layer", "files": { file: text } },
                "createPrograms": [{ "rootFiles": [file], "compilerOptions": options }],
            }),
        )
        .await?;
        Ok(json!({ "snapshot": created["snapshot"], "project": created["projects"][0]["handle"] }))
    }

    /// A program of `file` as it is on the disk.
    async fn program_on_disk(client: &Client, file: &Utf8Path) -> Result<Value, RequestError> {
        let created = ask(
            client,
            "createSnapshot",
            json!({ "createPrograms": [{ "rootFiles": [file], "compilerOptions": { "strict": true, "noEmit": true } }] }),
        )
        .await?;
        Ok(json!({ "snapshot": created["snapshot"], "project": created["projects"][0]["handle"] }))
    }

    /// `Deep` nested `depth` levels (`{ a: { a: ... string ... } }`), printed in full by the checker.
    async fn printed_deep(client: &Client, depth: usize) -> String {
        let file = "/virtual/deep.ts";
        let text = format!("export type Deep = {}string{};\n", "{ a: ".repeat(depth), " }".repeat(depth));
        let scope = program(client, file, &text, 100).await.unwrap();
        let with = |extra: Value| {
            let mut params = scope.clone();
            params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            params
        };
        let module = ask(client, "getSymbolOfSourceFile", with(json!({ "file": file }))).await.unwrap();
        let exports = ask(client, "getExportsOfModule", with(json!({ "symbol": module["reference"] }))).await.unwrap();
        let deep = exports.as_array().unwrap().iter().find(|export| export["name"] == "Deep").unwrap();
        let declared =
            ask(client, "getDeclaredTypeOfSymbol", with(json!({ "symbol": deep["reference"] }))).await.unwrap();
        let flags = crate::rpc::flag::PRINT_EXPANDED;
        let printed =
            ask(client, "typeToString", with(json!({ "type": declared["id"], "flags": flags }))).await.unwrap();
        printed.as_str().unwrap().to_string()
    }

    fn expected_deep(depth: usize) -> String {
        format!("{}string{}", "{ a: ".repeat(depth), "; }".repeat(depth))
    }

    /// `tsrs` reports this panic as the client's fault, so the session is kept.
    #[test]
    fn a_panic_tsrs_reports_as_the_clients_fault_is_an_error_and_the_session_keeps_answering() {
        let runtime = runtime();
        let checker = linked();
        let client = checker.client();
        let file = "/virtual/panic.ts";
        let text = "import x from \"./other\";\nexport const z = x;\n";

        // A `moduleResolution` that names no kind reaches the resolver's panic, as it does in the Go checker.
        let panicked = runtime.block_on(program(&client, file, text, 12345));
        let after = runtime.block_on(program(&client, file, text, 100));

        match panicked {
            Err(RequestError::Rejected(message)) => {
                assert_eq!(
                    message,
                    "api: client error: unsupported moduleResolution value 12345 (not a ModuleResolutionKind)"
                );
            }
            other => panic!("expected the panic as an error, got {other:?}"),
        }
        let after = after.unwrap();
        assert!(after["snapshot"].as_u64().is_some() && after["project"].as_u64().is_some(), "{after}");
        assert!(checker.is_alive());
        runtime.block_on(checker.shutdown());
    }

    /// Stands in for a session: answers `ping`, panics on `boom` (as an escaped panic), and reports a panic `tsrs`
    /// caught on `caught`. Counts how often it was closed.
    struct Fake {
        closed: Arc<std::sync::atomic::AtomicU32>,
    }

    impl Served for Fake {
        fn handle(&self, method: &str, _params: &[u8]) -> Result<String, Failure> {
            match method {
                "ping" => Ok("\"pong\"".to_string()),
                "boom" => panic!("checker invariant broken"),
                _ => Err(Failure { message: "panic: caught by tsrs".to_string(), panicked: true }),
            }
        }

        fn discard(&self, _method: &str, _answer: &str) {}

        fn close(&self) {
            self.closed.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn fake() -> (Backend, Arc<std::sync::atomic::AtomicU32>) {
        let closed = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let session = Fake { closed: Arc::clone(&closed) };
        (Backend::spawn(1, move || session).unwrap(), closed)
    }

    /// Stands in for a session whose snapshots take longer than the caller waits: each request is held until the test
    /// lets one through (`release`), and every answer discarded is sent as its method and the snapshot it made.
    struct Slow {
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        discarded: Mutex<std::sync::mpsc::Sender<(String, Option<u64>)>>,
    }

    impl Served for Slow {
        fn handle(&self, method: &str, _params: &[u8]) -> Result<String, Failure> {
            self.release.lock().unwrap().recv().unwrap();
            Ok(match method {
                "createSnapshot" => r#"{"snapshot":7,"projects":[]}"#.to_string(),
                _ => r#"{"snapshot":8}"#.to_string(),
            })
        }

        fn discard(&self, method: &str, answer: &str) {
            self.discarded.lock().unwrap().send((method.to_string(), snapshot_made(method, answer))).unwrap();
        }

        fn close(&self) {}
    }

    /// A snapshot made for a caller that stopped waiting is released: the caller never learns its id. An answer that
    /// made none (any other method) has nothing to release.
    #[test]
    fn a_snapshot_made_after_its_caller_stopped_waiting_is_released() {
        const WAIT: Duration = Duration::from_millis(200);
        let runtime = runtime();
        let (release, held) = std::sync::mpsc::channel();
        let (discard, discarded) = std::sync::mpsc::channel();
        let session = Slow { release: Mutex::new(held), discarded: Mutex::new(discard) };
        let checker = Backend::spawn(1, move || session).unwrap();
        let client = checker.client();
        let arrives_after_the_caller_left = |method: &'static str| {
            let late = runtime.block_on(client.request_raw(method, b"null".to_vec(), WAIT));
            assert!(matches!(late, Err(RequestError::Timeout { .. })), "{late:?}");
            release.send(()).unwrap();
            discarded.recv_timeout(Duration::from_secs(10)).expect("the answer was never discarded")
        };

        // The session holds each request until released, so each answer comes after the caller stopped waiting.
        assert_eq!(arrives_after_the_caller_left("createSnapshot"), ("createSnapshot".to_string(), Some(7)));
        assert_eq!(arrives_after_the_caller_left("getTypeOfSymbol"), ("getTypeOfSymbol".to_string(), None));
        runtime.block_on(checker.shutdown());
    }

    /// A panic, escaped or caught by `tsrs`, is an error to its request; the session is closed and not asked again,
    /// and the checker says at once that it no longer answers, so its owner starts a fresh one.
    #[test]
    fn a_panic_ends_the_session_after_answering_its_request_with_the_error() {
        let runtime = runtime();
        for (method, said) in [("boom", "panic: checker invariant broken"), ("caught", "panic: caught by tsrs")] {
            let (checker, closed) = fake();
            let client = checker.client();

            let before = runtime.block_on(ask(&client, "ping", Value::Null));
            let panicked = runtime.block_on(ask(&client, method, Value::Null));
            let alive = checker.is_alive();
            let after = runtime.block_on(ask(&client, "ping", Value::Null));

            assert_eq!(before.unwrap(), json!("pong"));
            match panicked {
                Err(RequestError::Rejected(message)) => assert_eq!(message, said),
                other => panic!("expected the panic as an error, got {other:?}"),
            }
            assert!(!alive, "{method}: the checker must not be asked again");
            assert!(matches!(after, Err(RequestError::Closed)), "{method}: {after:?}");
            let waited = std::time::Instant::now();
            while closed.load(Ordering::Relaxed) == 0 && waited.elapsed() < Duration::from_secs(5) {
                std::thread::yield_now();
            }
            assert_eq!(closed.load(Ordering::Relaxed), 1, "{method}");
        }
    }

    /// Every lane shares the one session, so a panic on one stops them all: the request the other lane takes next fails,
    /// the session is closed once, and the checker says it no longer answers.
    #[test]
    fn a_panic_on_one_lane_stops_every_lane() {
        let runtime = runtime();
        let closed = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let session = Fake { closed: Arc::clone(&closed) };
        let checker = Backend::spawn(2, move || session).unwrap();
        let (first, second) = (checker.client().lane(0), checker.client().lane(1));

        let before = runtime.block_on(ask(&second, "ping", Value::Null));
        let panicked = runtime.block_on(ask(&first, "boom", Value::Null));
        let after = runtime.block_on(ask(&second, "ping", Value::Null));

        assert_eq!(before.unwrap(), json!("pong"));
        assert!(matches!(panicked, Err(RequestError::Rejected(_))), "{panicked:?}");
        match after {
            Err(RequestError::Rejected(message)) => {
                assert_eq!(message, "the built-in checker stopped: a panic unwound through its session");
            }
            other => panic!("expected the other lane stopped, got {other:?}"),
        }
        assert!(!checker.is_alive());
        assert!(matches!(runtime.block_on(ask(&second, "ping", Value::Null)), Err(RequestError::Closed)));
        runtime.block_on(checker.shutdown_within(Duration::from_secs(5)));
        assert_eq!(closed.load(Ordering::Relaxed), 1, "the last lane to leave closes the session, once");
    }

    /// After a panic, the checker its owner starts in its place answers.
    #[test]
    fn a_fresh_linked_checker_answers_after_one_that_panicked() {
        let runtime = runtime();
        let (panicked, _closed) = fake();
        drop(runtime.block_on(ask(&panicked.client(), "boom", Value::Null)));
        assert!(!panicked.is_alive());

        let fresh = linked();
        let scope = runtime.block_on(program(&fresh.client(), "/virtual/after.ts", "export const n = 1;\n", 100));

        assert!(scope.unwrap()["snapshot"].as_u64().is_some());
        assert!(fresh.is_alive());
        runtime.block_on(fresh.shutdown());
    }

    #[test]
    fn nesting_counts_brackets_together_and_angles_apart() {
        assert_eq!(nesting(""), 0);
        assert_eq!(nesting("type A = { a: [ (string) ] }"), 3);
        assert_eq!(nesting("type B = Array<Array<string>>"), 2);
        // A `=>` closes an angle, never a bracket; a comparison's `<` opens one; a closer with nothing open counts nothing.
        assert_eq!(nesting("const f = (a) => (b) => { return a < b }"), 1);
        assert_eq!(nesting("type F = Array<Array<() => void>> | ((a: [string]) => void)"), 3);
        assert_eq!(nesting(")))]]}}} {"), 1);
        assert_eq!(nesting(&format!("{}x{}", "{ a: ".repeat(30), " }".repeat(30))), 30);
    }

    #[test]
    fn nesting_guards_conditionals_templates_and_unary_runs_without_false_positives() {
        let over = MAX_NESTING + 1;
        // Chained and nested ternaries, and conditional types.
        assert!(nesting(&format!("{}0", "a ? 1 : ".repeat(over))) > MAX_NESTING);
        assert!(nesting(&format!("{}1{}", "a ? ".repeat(over), " : 0".repeat(over))) > MAX_NESTING);
        assert!(nesting(&format!("type T = {}never;", "A extends B ? 1 : ".repeat(over))) > MAX_NESTING);

        // Deeply nested template `${...}` interpolations.
        let tmpl_over = MAX_NESTING / 2 + 1;
        assert!(nesting(&format!("{}0{}", "`${".repeat(tmpl_over), "}`".repeat(tmpl_over))) > MAX_NESTING);

        // Excessive consecutive prefix/postfix unary runs.
        assert!(nesting(&format!("{}x", "!".repeat(over))) > MAX_NESTING);
        assert!(nesting(&format!("x{}", "!".repeat(over))) > MAX_NESTING);
        assert!(nesting(&format!("{}1", "- ".repeat(over))) > MAX_NESTING);
        assert!(nesting(&format!("{}x", "typeof ".repeat(over))) > MAX_NESTING);
        assert!(nesting(&format!("type T = {}X;", "keyof ".repeat(over))) > MAX_NESTING);

        // Realistic large TS/TSX patterns must not false-positive.
        let opt_props = format!("interface Big {{\n{}}}", "  prop?: string;\n".repeat(over));
        assert_eq!(nesting(&opt_props), 1);
        let spaced_opt = format!("interface Big {{\n{}}}", "  prop? : string;\n".repeat(over));
        assert_eq!(nesting(&spaced_opt), 1);
        let opt_chain = format!("const x = a{};", "?.b".repeat(over));
        assert_eq!(nesting(&opt_chain), 0);
        let nullish = format!("const x = a{};", " ?? b".repeat(over));
        assert_eq!(nesting(&nullish), 0);
        let obj_ternaries = format!("const o = {{\n{}}};", "  k: a ? 1 : 2,\n".repeat(over));
        assert_eq!(nesting(&obj_ternaries), 2);
        let stmt_ternaries = "const x = a ? 1 : 2;\n".repeat(over);
        assert_eq!(nesting(&stmt_ternaries), 1);
        let flat_template = format!("`{}`", "${x}".repeat(over));
        assert_eq!(nesting(&flat_template), 2);
        let ident_prefix = "_typeof ".repeat(over);
        assert_eq!(nesting(&ident_prefix), 0);
        // Comments and single-line strings are skipped so banners or prose do not false-positive.
        let banner_comment =
            format!("// {}\n/* {} */\nconst s = \"{}\";\n", "!".repeat(over), "()".repeat(over), "-".repeat(over));
        assert_eq!(nesting(&banner_comment), 1, "the raw bracket depth sees the balanced `()` pairs in the comment");
        // The raw bracket depth skips nothing, so an unbalanced run in a comment is refused: the accepted price of never
        // missing nesting that a regex, template or JSX text hid from the tracked count.
        assert!(nesting(&format!("// {}\n", "(".repeat(over))) > MAX_NESTING);
        // An apostrophe in JSX text stops at the newline and cannot hide real nesting on the following line.
        let jsx_then_deep = format!(
            "const x = <p>Don't panic</p>;\nexport type D = {}string{};\n",
            "{ a: ".repeat(over),
            " }".repeat(over)
        );
        assert!(nesting(&jsx_then_deep) > MAX_NESTING);
    }

    /// Regex and template literals and JSX text are not tracked, so the skipping of quoted strings can swallow real
    /// nesting on the rest of the line; the raw bracket depth still sees it.
    #[test]
    fn nesting_sees_deep_brackets_after_untracked_literals() {
        let deep = format!("{}x{}", "(".repeat(30_000), ")".repeat(30_000));
        let missed: Vec<&str> = ["x.replace(/'/g, \"\"); ", "const u = `https://a.b`; ", "const x = <p>Don't {"]
            .into_iter()
            .filter(|trigger| nesting(&format!("{trigger}{deep}\n")) <= MAX_NESTING)
            .collect();
        assert_eq!(missed, Vec::<&str>::new());
    }

    /// A non-snapshot request (`parseConfigFile`) that hits `MAX_NESTING` fails only that request and drains its
    /// refusal; subsequent non-snapshot requests (`parseConfigFile`, `getSymbolOfSourceFile`, `release`) on the same
    /// session succeed without rebuilding a snapshot.
    #[test]
    fn a_non_snapshot_request_hitting_max_nesting_does_not_poison_the_session() {
        let runtime = runtime();
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap().canonicalize_utf8().unwrap();
        let shallow = root.join("shallow.ts");
        std::fs::write(&shallow, "export const n = 1;\n").unwrap();
        let good_cfg = root.join("tsconfig.good.json");
        std::fs::write(&good_cfg, r#"{ "compilerOptions": { "strict": true } }"#).unwrap();
        let deep_cfg = root.join("tsconfig.deep.json");
        let depth = MAX_NESTING + 1;
        std::fs::write(&deep_cfg, format!("{}{}", "{".repeat(depth), "}".repeat(depth))).unwrap();

        let checker = Backend::start(&root, 1).unwrap();
        let client = checker.client();
        let scope = runtime.block_on(program_on_disk(&client, &shallow)).unwrap();

        // Non-snapshot request that reads a file past MAX_NESTING.
        let refused = runtime.block_on(ask(&client, "parseConfigFile", json!({ "file": deep_cfg })));
        match refused {
            Err(RequestError::Rejected(message)) => {
                assert!(message.contains(deep_cfg.as_str()) && message.contains(&depth.to_string()), "{message}");
            }
            other => panic!("expected deep tsconfig refused, got {other:?}"),
        }

        // Subsequent non-snapshot requests on the same session must NOT be poisoned.
        let parsed = runtime.block_on(ask(&client, "parseConfigFile", json!({ "file": good_cfg }))).unwrap();
        assert_eq!(parsed["options"]["strict"], json!(true));
        let symbol = runtime
            .block_on(ask(
                &client,
                "getSymbolOfSourceFile",
                json!({ "snapshot": scope["snapshot"], "project": scope["project"], "file": shallow }),
            ))
            .unwrap();
        assert!(symbol["reference"].is_object() || symbol["reference"].is_string(), "{symbol}");
        let released = runtime.block_on(ask(&client, "release", json!({ "snapshot": scope["snapshot"] })));
        assert!(released.is_ok(), "{released:?}");
        assert!(checker.is_alive());
        runtime.block_on(checker.shutdown());
    }

    /// Concurrent lanes never steal a non-lane helper thread's refusal while another lane is active, the last lane to
    /// leave drains any helper refusal so it cannot stick, and dropping `ActiveLane` on unwind drains its lane's own
    /// refusal without leaking.
    #[test]
    fn active_lane_refusal_draining_is_atomic_and_unwind_safe() {
        let refusals = Arc::new(Mutex::new(RefusalState::default()));
        let helper_tid = std::thread::spawn(|| std::thread::current().id()).join().unwrap();
        let lane_b_tid = std::thread::spawn(|| std::thread::current().id()).join().unwrap();
        let lane_a_tid = std::thread::current().id();

        let lane_a = ActiveLane::enter(&refusals, lane_a_tid);
        let lane_b = ActiveLane::enter(&refusals, lane_b_tid);
        {
            let mut state = refusals.lock().unwrap();
            state.refused.push((helper_tid, "helper.ts".to_string(), MAX_NESTING + 1));
            state.refused.push((lane_a_tid, "lane_a.ts".to_string(), MAX_NESTING + 2));
        }

        // Lane A leaves while Lane B is still active: takes only Lane A's refusal, leaves `helper.ts` for Lane B.
        assert_eq!(lane_a.leave_and_drain(), Some(("lane_a.ts".to_string(), MAX_NESTING + 2)));
        assert_eq!(refusals.lock().unwrap().refused.len(), 1);

        // Lane B leaves (all lanes now idle): drains `helper.ts` so nothing stays sticky.
        assert_eq!(lane_b.leave_and_drain(), Some(("helper.ts".to_string(), MAX_NESTING + 1)));
        assert!(refusals.lock().unwrap().refused.is_empty());

        // Dropping `ActiveLane` without calling `leave_and_drain` (unwind path) removes the lane and drains its entry.
        {
            let _unwinding = ActiveLane::enter(&refusals, lane_a_tid);
            refusals.lock().unwrap().refused.push((lane_a_tid, "unwind.ts".to_string(), MAX_NESTING + 3));
        }
        let state = refusals.lock().unwrap();
        assert!(state.active_lanes.is_empty());
        assert!(state.refused.is_empty());
    }

    /// A snapshot a refused request made is released before the error goes back, since its id never reaches the caller,
    /// who could not release it: a refused `createSnapshot` or `updateSnapshot` leaves nothing behind. Snapshot ids are
    /// numbered in order, so the refused ones lie between the snapshots that were answered; releasing one of them again
    /// must fail as releasing an unknown snapshot does.
    #[test]
    fn a_snapshot_made_by_a_refused_request_is_released_and_the_ones_answered_are_kept() {
        let runtime = runtime();
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap().canonicalize_utf8().unwrap();
        let depth = MAX_NESTING + 1;
        std::fs::write(
            root.join("deep.ts"),
            format!("export type Deep = {}string{};\n", "{ a: ".repeat(depth), " }".repeat(depth)),
        )
        .unwrap();
        let (importer, shallow) = (root.join("importer.ts"), root.join("shallow.ts"));
        std::fs::write(&importer, "export const n = 1;\n").unwrap();
        std::fs::write(&shallow, "export const m = 2;\n").unwrap();
        // Two lanes, as a whole-project run has: the refused requests go down the second while the first builds a
        // snapshot of its own, which must neither take the refusal nor be released.
        let checker = Backend::start(&root, 2).unwrap();
        let (client, other) = (checker.client(), checker.client().lane(1));
        let snapshot = |scope: &Value| scope["snapshot"].as_u64().unwrap();

        let kept = runtime.block_on(program_on_disk(&client, &importer)).unwrap();
        // The importer now reads the deep file: the update that is told so is refused.
        std::fs::write(&importer, "import type { Deep } from './deep';\nexport type D = Deep;\n").unwrap();
        let changes = json!({ "fileNotifications": { "changed": [importer], "deleted": [] }, "ensurePrograms": true });
        let updated = runtime.block_on(ask(
            &other,
            "updateSnapshot",
            json!({ "snapshot": kept["snapshot"], "changes": changes }),
        ));
        let (created, beside) = runtime
            .block_on(async { tokio::join!(program_on_disk(&other, &importer), program_on_disk(&client, &shallow)) });
        let after = runtime.block_on(program_on_disk(&client, &shallow)).unwrap();

        assert!(matches!(updated, Err(RequestError::Rejected(_))), "{updated:?}");
        assert!(matches!(created, Err(RequestError::Rejected(_))), "{created:?}");
        let beside = beside.unwrap();
        assert_eq!(snapshot(&after), snapshot(&kept) + 4, "three snapshots were made in between");
        let refused = (snapshot(&kept) + 1..snapshot(&after)).filter(|id| *id != snapshot(&beside));
        for refused in refused {
            let again = runtime.block_on(ask(&client, "release", json!({ "snapshot": refused })));
            assert!(again.is_err(), "snapshot {refused} of a refused request is still held");
        }
        // What the caller was answered it still holds, and releases itself.
        for answered in [&kept, &beside, &after] {
            let released = runtime.block_on(ask(&client, "release", json!({ "snapshot": answered["snapshot"] })));
            assert!(released.is_ok(), "{released:?}");
        }
        runtime.block_on(checker.shutdown());
    }

    /// A file nested deeper than the bound is not read: the request that read it fails and names it, and the session
    /// keeps answering. On the base this program was built, and the next request would print the type 20,001 deep.
    #[test]
    fn a_file_nested_past_the_bound_fails_its_request_with_its_name_and_the_session_keeps_answering() {
        let runtime = runtime();
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap().canonicalize_utf8().unwrap();
        let (deep, shallow) = (root.join("deep.ts"), root.join("shallow.ts"));
        let depth = MAX_NESTING + 1;
        std::fs::write(&deep, format!("export type Deep = {}string{};\n", "{ a: ".repeat(depth), " }".repeat(depth)))
            .unwrap();
        std::fs::write(&shallow, "export const n = 1;\n").unwrap();
        let checker = Backend::start(&root, 1).unwrap();
        let client = checker.client();

        let refused = runtime.block_on(program_on_disk(&client, &deep));
        let after = runtime.block_on(program_on_disk(&client, &shallow));

        match refused {
            Err(RequestError::Rejected(message)) => assert_eq!(
                message,
                format!(
                    "{deep} nests syntax {depth} deep, more than the {MAX_NESTING} the built-in checker reads \
                     without risking a stack overflow; its components keep their structural answer"
                )
            ),
            other => panic!("expected the file refused, got {other:?}"),
        }
        assert!(after.unwrap()["snapshot"].as_u64().is_some());
        assert!(checker.is_alive());
        runtime.block_on(checker.shutdown());
    }

    #[test]
    fn the_linked_checker_holds_arena_memory_once_it_has_built_a_program() {
        let runtime = runtime();
        let checker = linked();
        drop(runtime.block_on(program(&checker.client(), "/virtual/held.ts", "export const n = 1;\n", 100)).unwrap());

        let held = checker.memory_mib();

        assert!(held.is_some_and(|mib| (1..4096).contains(&mib)), "{held:?}");
        runtime.block_on(checker.shutdown());
    }

    /// A type nested 2,000 deep overflows a default 2 MiB thread and aborts the process; the checker thread's stack
    /// holds it.
    #[test]
    fn a_type_nested_two_thousand_deep_is_printed_in_full() {
        let runtime = runtime();
        let checker = linked();

        let printed = runtime.block_on(printed_deep(&checker.client(), 2_000));

        assert_eq!(printed, expected_deep(2_000));
        runtime.block_on(checker.shutdown());
    }

    /// Ten thousand deep takes about 1 s in a release build and far longer in a debug one; the checker lane runs it in
    /// release (`just test-checker-lane`).
    #[test]
    #[ignore = "slow in a debug build; run in release"]
    fn a_type_nested_ten_thousand_deep_is_printed_in_full() {
        let runtime = runtime();
        let checker = linked();

        let printed = runtime.block_on(printed_deep(&checker.client(), 10_000));

        assert_eq!(printed, expected_deep(10_000));
        runtime.block_on(checker.shutdown());
    }

    #[test]
    fn a_request_past_its_deadline_times_out_and_the_next_is_answered() {
        let runtime = runtime();
        let checker = linked();
        let client = checker.client();
        let text = format!("export type Deep = {}string{};\n", "{ a: ".repeat(500), " }".repeat(500));
        let params = json!({
            "fileSystem": { "kind": "layer", "files": { "/virtual/slow.ts": text } },
            "createPrograms": [{ "rootFiles": ["/virtual/slow.ts"], "compilerOptions": { "noEmit": true } }],
        });

        let late = runtime.block_on(client.request_raw(
            "createSnapshot",
            serde_json::to_vec(&params).unwrap(),
            Duration::from_micros(1),
        ));
        let next = runtime.block_on(program(&client, "/virtual/next.ts", "export const n = 1;\n", 100));

        match late {
            Err(RequestError::Timeout { method, after }) => {
                assert_eq!((method.as_str(), after), ("createSnapshot", Duration::from_micros(1)));
            }
            other => panic!("expected a timeout, got {other:?}"),
        }
        assert!(next.unwrap()["snapshot"].as_u64().is_some());
        runtime.block_on(checker.shutdown());
    }

    /// Stands in for a session: answers `ping` with the name of the thread it answered on, panics on `boom`, and waits
    /// on `hold` until the gate opens. Counts how often it was closed.
    struct Gated {
        gate: Mutex<mpsc::Receiver<()>>,
        closed: Arc<std::sync::atomic::AtomicU32>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Served for Gated {
        fn handle(&self, method: &str, _params: &[u8]) -> Result<String, Failure> {
            self.asked.lock().unwrap().push(method.to_string());
            match method {
                "ping" | "release" => Ok(json!(std::thread::current().name()).to_string()),
                "hold" => {
                    self.gate.lock().unwrap().recv().ok();
                    Ok("null".to_string())
                }
                _ => panic!("checker invariant broken"),
            }
        }

        fn discard(&self, _method: &str, _answer: &str) {}

        fn close(&self) {
            self.closed.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A checker over [`Gated`]: the gate its `hold` waits on, how often it was closed, and the methods it was asked.
    struct GatedChecker {
        checker: Backend,
        gate: mpsc::Sender<()>,
        closed: Arc<std::sync::atomic::AtomicU32>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    fn gated() -> GatedChecker {
        let (gate, held) = mpsc::channel();
        let closed = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let asked = Arc::default();
        let session = Gated { gate: Mutex::new(held), closed: Arc::clone(&closed), asked: Arc::clone(&asked) };
        GatedChecker { checker: Backend::spawn(1, move || session).unwrap(), gate, closed, asked }
    }

    /// Asks `method` from work on the lane's thread, in its own runtime there, as the on-demand checker does.
    fn on_thread(
        runtime: &tokio::runtime::Runtime,
        client: &Client,
        deadline: Duration,
        methods: &'static [&'static str],
    ) -> Result<Vec<Result<Value, String>>, RequestError> {
        runtime.block_on(client.run_on_thread(deadline, move |client, here| {
            let mut answers = Vec::new();
            for method in methods {
                let answered = here.block_on(client.request_raw(method, b"null".to_vec(), Duration::from_secs(60)));
                answers.push(answered.map(|text| serde_json::from_str(text.get()).unwrap()).map_err(|e| e.to_string()));
            }
            answers
        }))
    }

    /// Work on a lane's thread is answered there, in place: the lane is busy running it, so a request that went through
    /// its queue would wait behind it until the deadline. The lane answers its queue again afterwards.
    #[test]
    fn work_on_the_checker_thread_asks_the_session_in_place() {
        let runtime = runtime();
        let GatedChecker { checker, .. } = gated();
        let client = checker.client();

        let answers = on_thread(&runtime, &client, Duration::from_secs(5), &["ping", "ping"]).unwrap();
        let after = runtime.block_on(ask(&client, "ping", Value::Null));

        assert_eq!(answers, [Ok(json!("caliper-checker")), Ok(json!("caliper-checker"))]);
        assert_eq!(after.unwrap(), json!("caliper-checker"));
        runtime.block_on(checker.shutdown());
    }

    /// A panic in a request asked in place ends the lane as one in a queued request does: the request fails with it,
    /// the work's later requests fail as to a stopped checker, the session is closed once, and the checker says it no
    /// longer answers.
    #[test]
    fn a_panic_in_a_request_asked_in_place_stops_the_checker() {
        let runtime = runtime();
        let GatedChecker { checker, closed, .. } = gated();
        let client = checker.client();

        let answers = on_thread(&runtime, &client, Duration::from_secs(5), &["boom", "ping"]).unwrap();
        let after = runtime.block_on(ask(&client, "ping", Value::Null));

        assert_eq!(answers[0], Err("panic: checker invariant broken".to_string()));
        assert_eq!(answers[1], Err("session shut down".to_string()));
        assert!(!checker.is_alive());
        assert!(matches!(after, Err(RequestError::Closed)), "{after:?}");
        runtime.block_on(checker.shutdown_within(Duration::from_secs(5)));
        assert_eq!(closed.load(Ordering::Relaxed), 1);
    }

    /// Each request asked in place is bounded by the caller's deadline: past it inside one, the caller stops waiting
    /// with a timeout that names it, and once the session returns, the work's later requests fail except a release, so
    /// it can give back what it holds. A panic in the work itself leaves the session answering.
    #[test]
    fn a_request_asked_in_place_past_its_deadline_times_out_and_the_work_stops_asking() {
        let runtime = runtime();
        let GatedChecker { checker, gate, asked, .. } = gated();
        let client = checker.client();

        let late = on_thread(&runtime, &client, Duration::from_millis(50), &["hold", "ping", "release"]);
        let (answered, finished) = mpsc::channel();
        let work = client.run_on_thread(Duration::from_secs(5), move |client, here| {
            let answers: Vec<_> = ["ping", "release"]
                .into_iter()
                .map(|method| {
                    here.block_on(client.request_raw(method, b"null".to_vec(), Duration::from_secs(5))).is_ok()
                })
                .collect();
            answered.send(answers).ok();
        });
        drop(gate);
        let next = runtime.block_on(work);
        let panicked = runtime.block_on(client.run_on_thread(Duration::from_secs(5), |_, _| panic!("a converter bug")));
        let after = runtime.block_on(ask(&client, "ping", Value::Null));

        match late {
            Err(RequestError::Timeout { method, after }) => {
                assert_eq!((method.as_str(), after), ("hold", Duration::from_millis(50)));
            }
            other => panic!("expected a timeout, got {other:?}"),
        }
        assert!(next.is_ok());
        assert_eq!(finished.recv().unwrap(), [true, true], "work sent after the late one is answered");
        // The late work's `ping` was not asked; its release was, and so was everything after it.
        assert_eq!(*asked.lock().unwrap(), ["hold", "release", "ping", "release", "ping"]);
        assert!(matches!(panicked, Err(RequestError::Closed)), "{panicked:?}");
        assert_eq!(after.unwrap(), json!("caliper-checker"));
        assert!(checker.is_alive());
        runtime.block_on(checker.shutdown());
    }

    #[test]
    fn a_stopped_checker_answers_every_later_request_as_closed() {
        let runtime = runtime();
        let checker = linked();
        let client = checker.client();

        runtime.block_on(checker.shutdown());
        let after = runtime.block_on(client.request_raw("initialize", b"null".to_vec(), Duration::from_secs(5)));

        assert!(matches!(after, Err(RequestError::Closed)), "{after:?}");
    }
}
