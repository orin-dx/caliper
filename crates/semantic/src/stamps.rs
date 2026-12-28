//! What the files a warm checker's snapshot read looked like on disk, so that an edit it was not told about is found
//! before it answers from them (ADR 0026 S6).
//!
//! The checker keeps every file a snapshot read and reads one again only when it is told the file changed: an edit it
//! is not told about is answered from the old text, with no sign. A stamp is a file's modification time and length as
//! the snapshot read it, taken when the snapshot was built; before the next answer every stamp is taken again and
//! compared. A file modified within [`MTIME_GRANULARITY`] of the build cannot be told apart from a later edit by its
//! stamp, so it is unsure and is read again at every update until it settles.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, SystemTime};

use camino::{Utf8Path, Utf8PathBuf};
use rustc_hash::{FxHashMap, FxHashSet};

/// Filesystems that keep modification times to the second, or to a kernel clock tick, give an edit made just after a
/// read the same modification time.
const MTIME_GRANULARITY: Duration = Duration::from_secs(2);

/// Background worker threads kept alive in [`Pool`] (plus the caller thread = 4 parallel workers): a Chakra program
/// reads 1,855 files, 4 ms one at a time on macOS, 1.5 ms across four threads, without spawning OS threads per request.
const POOL_WORKERS: usize = 3;

/// Below this many items, running sequentially on the caller thread avoids channel dispatch overhead.
const PARALLEL_THRESHOLD: usize = 64;

type Task = Box<dyn FnOnce() + Send>;

thread_local! {
    /// Set while a thread is executing a [`Pool`] task so nested calls run sequentially instead of deadlocking.
    static IN_POOL: Cell<bool> = const { Cell::new(false) };
}

struct PoolGuard(bool);

impl PoolGuard {
    fn enter() -> Self {
        Self(IN_POOL.with(|flag| flag.replace(true)))
    }
}

impl Drop for PoolGuard {
    fn drop(&mut self) {
        IN_POOL.with(|flag| flag.set(self.0));
    }
}

/// Persistent worker pool shared by file-stamp and cache-validation checks so hot-path requests never spawn OS threads.
struct Pool {
    senders: Vec<mpsc::Sender<Task>>,
}

impl Pool {
    fn global() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        POOL.get_or_init(|| {
            let mut senders = Vec::with_capacity(POOL_WORKERS);
            for index in 0..POOL_WORKERS {
                let (tx, rx) = mpsc::channel::<Task>();
                if std::thread::Builder::new()
                    .name(format!("caliper-stamp-{index}"))
                    .spawn(move || {
                        for task in rx {
                            let _guard = PoolGuard::enter();
                            catch_unwind(AssertUnwindSafe(task)).ok();
                        }
                    })
                    .is_ok()
                {
                    senders.push(tx);
                }
            }
            Pool { senders }
        })
    }

    /// Runs `work(range)` over contiguous chunks of `0..len` across the persistent workers and the caller thread.
    /// Returns `None` if any chunk panics or a worker disconnects (fail-closed: never silently drops a chunk).
    fn try_map_chunks<R: Send + 'static>(
        &self,
        len: usize,
        work: impl Fn(std::ops::Range<usize>) -> R + Send + Sync + 'static,
    ) -> Option<Vec<R>> {
        let reentrant = IN_POOL.with(Cell::get);
        if len < PARALLEL_THRESHOLD || self.senders.is_empty() || reentrant {
            return catch_unwind(AssertUnwindSafe(|| vec![work(0..len)])).ok();
        }
        let work = Arc::new(work);
        let lanes = self.senders.len() + 1;
        let chunk = len.div_ceil(lanes);
        let mut receivers: Vec<mpsc::Receiver<Option<R>>> = Vec::with_capacity(self.senders.len());
        let mut results = Vec::with_capacity(lanes);
        let mut own_range = 0..0;
        for lane in 0..lanes {
            let start = (lane * chunk).min(len);
            let end = (start + chunk).min(len);
            if start >= end {
                continue;
            }
            if lane == 0 {
                own_range = start..end;
                continue;
            }
            let (tx, rx) = mpsc::sync_channel(1);
            let task_work = Arc::clone(&work);
            if let Some(sender) = self.senders.get(lane - 1)
                && sender
                    .send(Box::new(move || {
                        let outcome = catch_unwind(AssertUnwindSafe(|| task_work(start..end))).ok();
                        tx.send(outcome).ok();
                    }))
                    .is_ok()
            {
                receivers.push(rx);
            } else {
                // Worker unavailable: run its chunk directly on the caller thread without allocating a channel.
                results.push(catch_unwind(AssertUnwindSafe(|| work(start..end))).ok()?);
            }
        }
        if !own_range.is_empty() {
            results.push(catch_unwind(AssertUnwindSafe(|| work(own_range))).ok()?);
        }
        for rx in receivers {
            match rx.recv() {
                Ok(Some(part)) => results.push(part),
                Ok(None) | Err(_) => return None,
            }
        }
        Some(results)
    }
}

/// Evaluates `predicate` over every item of `items` in parallel on the persistent pool, returning `true` iff every item
/// satisfies it. Fails closed (`false`) if any chunk panics or fails to report back.
pub(crate) fn parallel_all<T: Send + Sync + 'static>(
    items: Arc<[T]>,
    predicate: impl Fn(&T) -> bool + Send + Sync + 'static,
) -> bool {
    let len = items.len();
    Pool::global()
        .try_map_chunks(len, move |range| items[range].iter().all(&predicate))
        .is_some_and(|parts| parts.into_iter().all(|ok| ok))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stamp {
    Missing,
    Present {
        modified: SystemTime,
        len: u64,
    },
    /// Modified too close to the read, or unreadable: the snapshot may hold either version, so it reads it again.
    Unsure,
}

/// Immutable, `Arc`-backed stamps for a snapshot's files so [`drift`] inspects them across persistent worker threads
/// without cloning every path on every request.
#[derive(Debug, Clone)]
pub(crate) struct SnapshotStamps {
    entries: Arc<[(Utf8PathBuf, Stamp)]>,
    index: FxHashMap<Utf8PathBuf, Stamp>,
}

impl SnapshotStamps {
    fn from_map(index: FxHashMap<Utf8PathBuf, Stamp>) -> Self {
        let entries: Arc<[(Utf8PathBuf, Stamp)]> =
            index.iter().map(|(path, stamp)| (path.clone(), *stamp)).collect::<Vec<_>>().into();
        Self { entries, index }
    }

    fn get(&self, path: &Utf8Path) -> Option<Stamp> {
        self.index.get(path).copied()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    #[cfg(test)]
    pub(crate) fn keys(&self) -> impl Iterator<Item = &Utf8PathBuf> {
        self.index.keys()
    }
}

fn stamp(path: &Utf8Path) -> Stamp {
    match std::fs::metadata(path) {
        Ok(meta) => match meta.modified() {
            Ok(modified) => Stamp::Present { modified, len: meta.len() },
            Err(_) => Stamp::Unsure,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Stamp::Missing,
        Err(_) => Stamp::Unsure,
    }
}

fn stamp_recorded(path: &Utf8Path, read_from: SystemTime) -> Stamp {
    match stamp(path) {
        Stamp::Present { modified, .. } if modified + MTIME_GRANULARITY >= read_from => Stamp::Unsure,
        // Deleted after the snapshot read it, or never there: either way the checker is told it is gone.
        Stamp::Missing => Stamp::Unsure,
        stamp => stamp,
    }
}

/// The stamps of the files a snapshot read, for a snapshot that started reading them at `read_from`. A path that is not
/// on the disk (a checker's built-in file) has no stamp.
#[cfg(test)]
pub(crate) fn record(files: Vec<Utf8PathBuf>, read_from: SystemTime) -> SnapshotStamps {
    record_carrying(files, read_from, None, &FxHashSet::default())
}

/// [`record`], carrying forward settled stamps from `kept` for files the snapshot update did not re-read (`reread`):
/// avoids re-statting unchanged files (such as `node_modules`) after `updateSnapshot` while keeping the exact stamps
/// from when the checker read them.
pub(crate) fn record_carrying(
    files: Vec<Utf8PathBuf>,
    read_from: SystemTime,
    kept: Option<&SnapshotStamps>,
    reread: &FxHashSet<Utf8PathBuf>,
) -> SnapshotStamps {
    let mut out = FxHashMap::with_capacity_and_hasher(files.len(), Default::default());
    let mut to_stat = Vec::new();
    for file in files {
        if !file.is_absolute() {
            continue;
        }
        if !reread.contains(&file)
            && let Some(prev) = kept.and_then(|stamps| stamps.get(&file))
            && prev != Stamp::Unsure
        {
            out.insert(file, prev);
        } else {
            to_stat.push(file);
        }
    }
    let to_stat: Arc<[Utf8PathBuf]> = to_stat.into();
    let len = to_stat.len();
    let work_files = Arc::clone(&to_stat);
    let parts = Pool::global().try_map_chunks(len, move |range| {
        work_files[range].iter().map(|file| (file.clone(), stamp_recorded(file, read_from))).collect::<Vec<_>>()
    });
    match parts {
        Some(parts) => {
            for part in parts {
                out.extend(part);
            }
        }
        None => {
            // Fail closed: mark any un-statted files unsure so the next request re-reads them.
            for file in to_stat.iter() {
                out.insert(file.clone(), Stamp::Unsure);
            }
        }
    }
    SnapshotStamps::from_map(out)
}

/// How the files a snapshot read differ from the disk now.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Drift {
    /// Changed since the snapshot read them, and the checker was told: it reads them again.
    pub(crate) told: Vec<Utf8PathBuf>,
    /// Unsure when the snapshot read them: read again, whatever their stamp says now.
    pub(crate) unsure: Vec<Utf8PathBuf>,
    /// Changed since the snapshot read them, and nobody told the checker: the snapshot cannot be trusted.
    pub(crate) untold: Vec<Utf8PathBuf>,
}

/// The files of `stamps` whose stamp changed, split by whether `told` names them, and the unsure ones; each list sorted.
pub(crate) fn drift(stamps: &SnapshotStamps, told: &FxHashSet<Utf8PathBuf>) -> Drift {
    let entries = Arc::clone(&stamps.entries);
    let len = entries.len();
    let work_entries = Arc::clone(&entries);
    let parts = Pool::global().try_map_chunks(len, move |range| {
        let mut unsure = Vec::new();
        let mut changed = Vec::new();
        for (path, recorded) in &work_entries[range] {
            if *recorded == Stamp::Unsure {
                unsure.push(path.clone());
            } else if stamp(path) != *recorded {
                changed.push(path.clone());
            }
        }
        (unsure, changed)
    });
    let mut drift = Drift::default();
    match parts {
        Some(parts) => {
            for (unsure, changed) in parts {
                drift.unsure.extend(unsure);
                for path in changed {
                    match told.contains(&path) {
                        true => drift.told.push(path),
                        false => drift.untold.push(path),
                    }
                }
            }
        }
        None => {
            // Fail closed: treat every path as unsure if a worker chunk ever fails.
            drift.unsure.extend(entries.iter().map(|(path, _)| path.clone()));
        }
    }
    for list in [&mut drift.told, &mut drift.unsure, &mut drift.untold] {
        list.sort();
    }
    drift
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> (tempfile::TempDir, Utf8PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        (dir, root)
    }

    /// Recorded as if the snapshot had read the files an hour after they were written, so their stamps are settled.
    fn settled(files: &[&Utf8PathBuf]) -> SnapshotStamps {
        record(files.iter().map(|file| (*file).clone()).collect(), SystemTime::now() + Duration::from_secs(3600))
    }

    #[test]
    fn an_edit_nobody_announced_is_untold_and_an_announced_one_is_told() {
        let (_dir, root) = dir();
        let (a, b, c) = (root.join("a.ts"), root.join("b.ts"), root.join("c.ts"));
        for file in [&a, &b, &c] {
            std::fs::write(file, "export {}").unwrap();
        }
        let stamps = settled(&[&a, &b, &c]);

        std::fs::write(&a, "export const a = 1").unwrap();
        std::fs::write(&b, "export const b = 1").unwrap();
        let drift = drift(&stamps, &FxHashSet::from_iter([a.clone()]));

        assert_eq!(drift, Drift { told: vec![a], unsure: vec![], untold: vec![b] });
    }

    #[test]
    fn a_deleted_file_is_a_change() {
        let (_dir, root) = dir();
        let a = root.join("a.ts");
        std::fs::write(&a, "export {}").unwrap();
        let stamps = settled(&[&a]);

        std::fs::remove_file(&a).unwrap();

        assert_eq!(drift(&stamps, &FxHashSet::default()).untold, [a]);
    }

    #[test]
    fn a_file_modified_as_the_snapshot_read_it_is_unsure_and_never_untold() {
        let (_dir, root) = dir();
        let a = root.join("a.ts");
        std::fs::write(&a, "export {}").unwrap();
        let stamps = record(vec![a.clone(), Utf8PathBuf::from("bundled:///libs/lib.d.ts")], SystemTime::now());

        std::fs::write(&a, "export const a = 1").unwrap();

        assert_eq!(stamps.len(), 1, "a path that is not on the disk has no stamp");
        assert_eq!(drift(&stamps, &FxHashSet::default()), Drift { unsure: vec![a], ..Drift::default() });
    }

    #[test]
    fn record_carrying_reuses_settled_stamps_and_re_stats_reread_and_new_files() {
        let (_dir, root) = dir();
        let (a, b, c) = (root.join("a.ts"), root.join("b.ts"), root.join("c.ts"));
        for file in [&a, &b, &c] {
            std::fs::write(file, "export {}").unwrap();
        }
        let initial = settled(&[&a, &b]);

        // Edit both `a` (announced in `reread`) and `b` (unannounced, carried forward).
        std::fs::write(&a, "export const a = 1").unwrap();
        std::fs::write(&b, "export const b = 2").unwrap();
        let carried = record_carrying(
            vec![a.clone(), b.clone(), c.clone()],
            SystemTime::now() + Duration::from_secs(3600),
            Some(&initial),
            &FxHashSet::from_iter([a.clone()]),
        );

        assert_eq!(carried.get(&b), initial.get(&b), "unchanged file carries its prior settled stamp");
        assert_ne!(carried.get(&a), initial.get(&a), "reread file is freshly stamped");
        assert!(carried.get(&c).is_some(), "newly added file is stamped");
        // Because `b` kept the stamp from when the snapshot originally read it, `drift` still catches the edit.
        assert_eq!(drift(&carried, &FxHashSet::default()), Drift { told: vec![], unsure: vec![], untold: vec![b] });
    }

    #[test]
    fn drift_above_parallel_threshold_reports_exact_changed_files() {
        let (_dir, root) = dir();
        let files: Vec<Utf8PathBuf> = (0..70).map(|i| root.join(format!("f{i:02}.ts"))).collect();
        for file in &files {
            std::fs::write(file, "export {}").unwrap();
        }
        let refs: Vec<&Utf8PathBuf> = files.iter().collect();
        let stamps = settled(&refs);

        std::fs::write(&files[5], "export const x = 1").unwrap();
        std::fs::write(&files[42], "export const y = 2").unwrap();
        std::fs::remove_file(&files[69]).unwrap();

        let result = drift(&stamps, &FxHashSet::from_iter([files[5].clone()]));
        assert_eq!(
            result,
            Drift { told: vec![files[5].clone()], unsure: vec![], untold: vec![files[42].clone(), files[69].clone()] }
        );
    }

    #[test]
    fn parallel_all_handles_reentrant_calls_without_deadlock_and_fails_closed_on_panic() {
        // Re-entrant call from inside a pool worker falls back sequentially and produces exact results.
        let outer: Arc<[usize]> = (0..128).collect::<Vec<_>>().into();
        let ok = parallel_all(outer, |&n| {
            let inner: Arc<[usize]> = (0..80).collect::<Vec<_>>().into();
            parallel_all(inner, move |&m| m < 80 && n < 128)
        });
        assert!(ok, "re-entrant parallel_all must complete without deadlocking");

        // A panic inside a worker chunk fails closed (`false`) and leaves the pool healthy for subsequent calls.
        let items: Arc<[usize]> = (0..128).collect::<Vec<_>>().into();
        let panicked = parallel_all(items.clone(), |&n| {
            #[allow(clippy::panic)]
            if n == 90 {
                panic!("simulated worker failure");
            }
            true
        });
        assert!(!panicked, "panicking chunk must fail closed, never return true");

        // Pool workers survived and answer subsequent calls cleanly.
        assert!(parallel_all(items, |&n| n < 128));
    }
}
