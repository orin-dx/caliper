//! What a component's resolution depended on, so watch mode re-resolves exactly the components an edit can change. A
//! component resolves on one thread from start to finish, so the recorder is thread-local and scoped to one
//! `resolve_component` call; lookups record into it without every resolver function threading a collector through.

use std::cell::RefCell;

use camino::Utf8Path;
use compact_str::CompactString;
use rustc_hash::FxHashSet;

use crate::path_key::PathKey;

/// Everything outside the component's own mapping that its resolution read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Dependencies {
    /// Source files whose declarations, imports or exports were read, including lookups that found nothing there.
    pub(crate) files: FxHashSet<PathKey>,
    /// Enum and const-array names looked up project-wide by bare name. A file that starts or stops declaring one of
    /// these can change which declaration the name binds to.
    pub(crate) bare_names: FxHashSet<CompactString>,
    /// Whether a module specifier was resolved. A new file can change what a specifier resolves to (or make an
    /// unresolvable one resolve); an edit or deletion cannot, beyond the resolved file already in `files`.
    pub(crate) resolves_modules: bool,
    /// Whether React's augmentations were read (`html::note_augmentations`). A file that starts or stops declaring into
    /// the `React` namespace can change them, and a new such file is in no recorded `files`.
    pub(crate) reads_augmentations: bool,
}

thread_local! {
    static RECORDER: RefCell<Option<Dependencies>> = const { RefCell::new(None) };
}

fn with_recorder(f: impl FnOnce(&mut Dependencies)) {
    RECORDER.with(|recorder| {
        if let Some(deps) = recorder.borrow_mut().as_mut() {
            f(deps);
        }
    });
}

/// Note that the current resolution read `file`. A no-op outside `recording`.
pub(super) fn record(file: &Utf8Path) {
    with_recorder(|deps| {
        if !deps.files.contains(file.as_str()) {
            deps.files.insert(PathKey::from(file));
        }
    });
}

/// Note a project-wide lookup of an enum or const array by bare name.
pub(super) fn record_bare_name(name: &str) {
    with_recorder(|deps| {
        if !deps.bare_names.contains(name) {
            deps.bare_names.insert(CompactString::from(name));
        }
    });
}

/// Note that the current resolution read React's augmentations, declared in `files`.
pub(super) fn record_augmentations<'f>(files: impl IntoIterator<Item = &'f str>) {
    with_recorder(|deps| {
        deps.reads_augmentations = true;
        for file in files {
            if !deps.files.contains(file) {
                deps.files.insert(PathKey::from(Utf8Path::new(file)));
            }
        }
    });
}

/// Note that a module specifier was resolved.
pub(super) fn record_module_resolution() {
    with_recorder(|deps| deps.resolves_modules = true);
}

impl Dependencies {
    fn absorb(&mut self, other: &Dependencies) {
        self.files.extend(other.files.iter().cloned());
        self.bare_names.extend(other.bare_names.iter().cloned());
        self.resolves_modules |= other.resolves_modules;
        self.reads_augmentations |= other.reads_augmentations;
    }
}

/// One scope of recording. Ending it, by [`Self::end`] or by unwinding through a panic that something catches, hands
/// what it recorded to the recording it began inside, so a caught panic cannot leave that one wiped or a stale
/// recorder behind on the thread.
struct Scope {
    outer: Option<Option<Dependencies>>,
}

impl Scope {
    fn begin() -> Self {
        Scope { outer: Some(RECORDER.with(|recorder| recorder.borrow_mut().replace(Dependencies::default()))) }
    }

    fn end(&mut self) -> Dependencies {
        let Some(outer) = self.outer.take() else { return Dependencies::default() };
        let inner = RECORDER.with(|recorder| recorder.borrow_mut().take()).unwrap_or_default();
        RECORDER.with(|recorder| {
            *recorder.borrow_mut() = outer.map(|mut deps| {
                deps.absorb(&inner);
                deps
            });
        });
        inner
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        drop(self.end());
    }
}

/// Run `f` inside the current recording and also return what `f` alone depended on, so a reused result can replay it.
pub(super) fn capturing<T>(f: impl FnOnce() -> T) -> (T, Dependencies) {
    let mut scope = Scope::begin();
    let result = f();
    (result, scope.end())
}

/// Record `deps` into the current recording, as if the lookups behind them had run again.
pub(super) fn replay(deps: &Dependencies) {
    with_recorder(|current| current.absorb(deps));
}

/// Run `f` and return what it depended on: [`capturing`] outside any recording.
pub(super) fn recording<T>(f: impl FnOnce() -> T) -> (T, Dependencies) {
    capturing(f)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn caught<T>(f: impl FnOnce() -> T) {
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err());
    }

    /// A panic that something catches inside a recording leaves that recording as it was, with what the panicking scope
    /// had recorded added, and no recorder behind once the recording ends.
    #[test]
    fn a_caught_panic_neither_wipes_the_recording_nor_leaves_a_recorder() {
        let ((), deps) = recording(|| {
            record(Utf8Path::new("before.ts"));
            caught(|| {
                capturing(|| {
                    record(Utf8Path::new("inside.ts"));
                    panic!("caught below");
                })
            });
            record(Utf8Path::new("after.ts"));
        });
        let mut files: Vec<&str> = deps.files.iter().map(std::borrow::Borrow::<str>::borrow).collect();
        files.sort_unstable();
        assert_eq!(files, ["after.ts", "before.ts", "inside.ts"]);

        caught(|| recording(|| panic!("caught here")));
        assert_eq!(RECORDER.with(|recorder| recorder.borrow().clone()), None);
    }
}
