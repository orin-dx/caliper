//! The whole-project answer kept on disk between `extract` runs ([`crate::resolve_cached`]), and what it depends on.
//!
//! The linked checker reads the disk only through the file system it is given, so a run hands it one that notes every
//! question it asks and a digest of each answer: whether a path is a file or a directory, a file's text, a directory's
//! entries, a path's metadata and its real path, failed lookups included (the paths module resolution tried and did not
//! find). That is everything outside this build that the answer can depend on, the compiler options included (the
//! tsconfig and what it extends are read the same way); the build itself, the pinned checker with it, is in the header
//! ([`Header`]), and the request (the components, the project root, the tsconfig's path) is in the key. A later run
//! asks each question again of the disk, and only when every answer is the same is the kept answer used: any change
//! anywhere the checker looked, a new file where it found none included, discards it whole. Nothing is tracked per
//! component (ADR 0026: a component's dependency closure is not known), so this is conservative by construction.
//!
//! A question answered two ways in one run (a file edited while the checker read it) keeps nothing, and so does a run
//! that reports a diagnostic (a checker that did not start, a request that timed out).

use std::hash::Hash;
use std::io::{Cursor, ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use caliper_docgen_core::types::semantic::SemanticOutcome;
use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use tsrs_vfs::internal::decode_bytes;
use tsrs_vfs::{Entries, FS, FileInfo, bundled, osvfs};
use xxhash_rust::xxh3::Xxh3;

use crate::SemanticRequest;

/// The file the answer is kept in, in the cache directory the parse cache uses.
pub(crate) const FILE: &str = "checker-answers.msgpack";

/// Bump when the file's layout changes in a way the fingerprint would not show.
const FORMAT: u32 = 2;

/// The largest kept answer read back: `gate-large`'s is about 10 MB.
const MAX_BYTES: u64 = 512 * 1024 * 1024;

/// A question the checker asked of the file system.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum Question {
    FileExists(String),
    ReadFile(String),
    DirectoryExists(String),
    Entries(String),
    Stat(String),
    Realpath(String),
}

/// The questions a run's checker asked, each with a digest of its answer.
#[derive(Default)]
pub(crate) struct Reads {
    asked: Mutex<FxHashMap<Question, u128>>,
    /// A question was answered two ways, or the checker wrote: what it read is not one state of the disk.
    unsettled: AtomicBool,
}

impl Reads {
    fn note(&self, question: Question, answer: u128) {
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        match asked.get(&question) {
            Some(known) if *known != answer => self.unsettled.store(true, Ordering::Relaxed),
            Some(_) => {}
            None => {
                asked.insert(question, answer);
            }
        }
    }

    /// Keeps the run's answer from being kept: the checker was refused a file it read (see `checker::TsrsSession`), so
    /// its answer is not the one the disk's files make.
    pub(crate) fn spoil(&self) {
        self.unsettled.store(true, Ordering::Relaxed);
    }

    /// Every question and answer digest, sorted, when the run read one state of the disk.
    fn settled(&self) -> Option<Vec<(Question, u128)>> {
        if self.unsettled.load(Ordering::Relaxed) {
            return None;
        }
        let asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        let mut reads: Vec<(Question, u128)> =
            asked.iter().map(|(question, answer)| (question.clone(), *answer)).collect();
        reads.sort_by(|a, b| a.0.cmp_key().cmp(&b.0.cmp_key()));
        Some(reads)
    }
}

impl Question {
    fn path(&self) -> &str {
        match self {
            Question::FileExists(path)
            | Question::ReadFile(path)
            | Question::DirectoryExists(path)
            | Question::Entries(path)
            | Question::Stat(path)
            | Question::Realpath(path) => path,
        }
    }

    fn cmp_key(&self) -> (u8, &str) {
        match self {
            Question::FileExists(path) => (0, path),
            Question::ReadFile(path) => (1, path),
            Question::DirectoryExists(path) => (2, path),
            Question::Entries(path) => (3, path),
            Question::Stat(path) => (4, path),
            Question::Realpath(path) => (5, path),
        }
    }

    /// The digest of what `fs` answers to this question now, rejecting non-regular files before reading.
    fn answer_checked(&self, fs: &dyn FS) -> Option<u128> {
        match self {
            Question::FileExists(path) => Some(flag(fs.file_exists(path))),
            Question::ReadFile(path) => safe_read_file(path).map(|contents| text(contents.as_deref())),
            Question::DirectoryExists(path) => Some(flag(fs.directory_exists(path))),
            Question::Entries(path) => Some(entries(&fs.get_accessible_entries(path))),
            Question::Stat(path) => Some(stat(fs.stat(path).as_ref())),
            Question::Realpath(path) => Some(text(Some(&fs.realpath(path)))),
        }
    }
}

/// Opens `path` without blocking on FIFOs (`O_NONBLOCK` on Unix), verifies the opened descriptor refers to a regular
/// file no larger than [`MAX_BYTES`], and reads at most `MAX_BYTES + 1` bytes. Returns `Some(None)` if `path` does not
/// exist or traverses a non-directory component (matching `osvfs::fs().read_file`), `Some(Some(text))` for a regular
/// file decoded as `osvfs` decodes it (BOM stripped, UTF-16 decoded, invalid UTF-8 replaced), and `None` to reject
/// non-regular files, oversized files, or I/O errors.
fn safe_read_file(path: &str) -> Option<Option<String>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Some(None),
        Err(_) => return None,
    };
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    Some(Some(decode_bytes(bytes)))
}

/// Reads the cache file itself via an open descriptor (`O_NOFOLLOW | O_NONBLOCK` on Unix), verifying `is_file()` and
/// bounding reads to `MAX_BYTES + 1` bytes to eliminate TOCTOU on symlinks, FIFOs, and device files like `/dev/zero`.
fn read_cache_file(file: &Utf8Path) -> Option<Vec<u8>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let handle = options.open(file).ok()?;
    let meta = handle.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    handle.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    Some(bytes)
}

/// Strips the Windows verbatim prefix (`\\?\` or `\\?\UNC\`) so canonicalized roots compare equal to `tsrs_vfs` paths.
fn strip_verbatim(path: &Utf8Path) -> Utf8PathBuf {
    let raw = path.as_str();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        Utf8PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        Utf8PathBuf::from(rest)
    } else {
        path.to_owned()
    }
}

/// Lexically resolves `.` and `..` components and strips any Windows verbatim prefix.
fn normalize_path(path: &Utf8Path) -> Utf8PathBuf {
    let stripped = strip_verbatim(path);
    let mut out = Utf8PathBuf::new();
    for component in stripped.components() {
        match component {
            Utf8Component::CurDir => {}
            Utf8Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_str()),
        }
    }
    out
}

/// Whether `package_json` is a regular file whose top-level JSON object declares `"workspaces"`.
fn has_package_workspaces(package_json: &Utf8Path) -> bool {
    let Ok(Some(text)) = safe_read_file(package_json.as_str()).ok_or(()) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.as_object().map(|obj| obj.contains_key("workspaces")))
        .unwrap_or(false)
}

/// Finds the nearest enclosing monorepo/workspace root at or above `project_root`, if any.
fn detect_workspace_root(project_root: &Utf8Path) -> Option<Utf8PathBuf> {
    for dir in project_root.ancestors() {
        if dir.join("pnpm-workspace.yaml").is_file()
            || dir.join("turbo.json").is_file()
            || dir.join(".moon/workspace.yml").is_file()
            || dir.join(".git").exists()
            || has_package_workspaces(&dir.join("package.json"))
        {
            return Some(dir.to_owned());
        }
    }
    None
}

/// Path boundaries permitted for deserialized [`Question`] entries in a cached answer.
struct AllowedRoots {
    /// Allowed base directories (project root, enclosing workspace root if present, tsconfig's parent, and their
    /// canonicalized forms with any Windows verbatim prefix stripped).
    roots: Vec<Utf8PathBuf>,
    bundled_lib: String,
}

impl AllowedRoots {
    fn new(project_root: &Utf8Path, tsconfig: Option<&Utf8Path>) -> Self {
        let mut roots = Vec::new();
        let mut push = |dir: &Utf8Path| {
            let normalized = normalize_path(dir);
            if !roots.iter().any(|existing: &Utf8PathBuf| existing == &normalized) {
                roots.push(normalized);
            }
            if let Ok(canon) = dir.canonicalize_utf8() {
                let canon = strip_verbatim(&canon);
                if !roots.iter().any(|existing| existing == &canon) {
                    roots.push(canon);
                }
            }
        };
        push(project_root);
        if let Some(workspace_root) = detect_workspace_root(project_root) {
            push(&workspace_root);
        }
        if let Some(tsconfig) = tsconfig {
            // Resolve relative tsconfig paths against `project_root`, never process CWD.
            let resolved = if tsconfig.is_absolute() { tsconfig.to_owned() } else { project_root.join(tsconfig) };
            let resolved = normalize_path(&resolved);
            if let Some(dir) = resolved.parent()
                && !dir.as_str().is_empty()
            {
                push(dir);
            }
        }
        Self { roots, bundled_lib: bundled::lib_path() }
    }

    /// Whether `question` stays within the allowed project/workspace roots, ancestor `node_modules` directories,
    /// ancestor `package.json` / `tsconfig*.json` manifests, ancestor directory metadata checks, or the bundled lib.
    fn is_allowed(&self, question: &Question) -> bool {
        let raw = question.path();
        if raw.is_empty() || raw.contains('\0') {
            return false;
        }
        if raw.starts_with(self.bundled_lib.as_str()) {
            return !raw.split('/').any(|segment| segment == "..");
        }
        let stripped = strip_verbatim(Utf8Path::new(raw));
        let path = stripped.as_path();
        if !path.is_absolute() || path.components().any(|component| component == Utf8Component::ParentDir) {
            return false;
        }
        if self.roots.iter().any(|root| path.starts_with(root)) {
            return true;
        }
        if self.is_ancestor_node_modules(path) {
            return true;
        }
        // TypeScript walks ancestor directories checking `package.json` (module format) and extended `tsconfig*.json`.
        let is_ancestor_manifest = path
            .file_name()
            .is_some_and(|name| name == "package.json" || (name.starts_with("tsconfig") && name.ends_with(".json")));
        if is_ancestor_manifest
            && let Some(parent) = path.parent()
            && self.is_ancestor_dir(parent)
        {
            return true;
        }
        // Directory/stat/realpath probes on exact ancestor directories while walking up to find `node_modules`.
        match question {
            Question::DirectoryExists(_) | Question::Stat(_) | Question::Realpath(_) => self.is_ancestor_dir(path),
            Question::FileExists(_) | Question::ReadFile(_) | Question::Entries(_) => false,
        }
    }

    /// Whether `dir` is an ancestor directory of any allowed root.
    fn is_ancestor_dir(&self, dir: &Utf8Path) -> bool {
        self.roots.iter().any(|root| root.starts_with(dir))
    }

    /// Whether `path` is `<ancestor>/node_modules` or underneath it for some ancestor directory of an allowed root.
    fn is_ancestor_node_modules(&self, path: &Utf8Path) -> bool {
        let mut prefix = Utf8PathBuf::new();
        for component in path.components() {
            if component.as_str() == "node_modules" && self.roots.iter().any(|root| root.starts_with(&prefix)) {
                return true;
            }
            prefix.push(component.as_str());
        }
        false
    }
}

fn flag(answer: bool) -> u128 {
    u128::from(answer)
}

fn text(answer: Option<&str>) -> u128 {
    let mut hasher = Xxh3::new();
    match answer {
        Some(text) => {
            hasher.update(&[1]);
            hasher.update(text.as_bytes());
        }
        None => hasher.update(&[0]),
    }
    hasher.digest128()
}

/// The entries in the order the file system gave them, each list closed by its length, symlinks included.
fn entries(answer: &Entries) -> u128 {
    let mut hasher = Xxh3::new();
    let mut list = |names: &mut dyn Iterator<Item = &String>| {
        let mut count = 0u64;
        for name in names {
            hasher.update(name.as_bytes());
            hasher.update(&[0]);
            count += 1;
        }
        hasher.update(&count.to_le_bytes());
    };
    list(&mut answer.files.iter());
    list(&mut answer.directories.iter());
    match &answer.symlinks {
        Some(symlinks) => {
            let mut sorted: Vec<&String> = symlinks.iter().collect();
            sorted.sort();
            list(&mut sorted.into_iter());
        }
        None => list(&mut std::iter::once(&String::from("\u{0}none"))),
    }
    hasher.digest128()
}

/// Every field of the metadata, the modification time included: a file touched since is a change, though its text may
/// not be.
fn stat(answer: Option<&FileInfo>) -> u128 {
    let mut hasher = Xxh3::new();
    match answer {
        Some(info) => {
            hasher.update(&[1]);
            hasher.update(info.name.as_bytes());
            hasher.update(&[0]);
            hasher.update(&info.size.to_le_bytes());
            hasher.update(&info.mode.bits().to_le_bytes());
            let modified = info.mod_time.and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok());
            hasher.update(&modified.map_or(u128::MAX, |since| since.as_nanos()).to_le_bytes());
        }
        None => hasher.update(&[0]),
    }
    hasher.digest128()
}

/// The file system the linked checker reads through, noting each question it asks of `inner` and the answer's digest
/// in `reads`.
pub(crate) struct Recording<T> {
    pub(crate) inner: T,
    pub(crate) reads: Arc<Reads>,
}

impl<T: FS> FS for Recording<T> {
    fn use_case_sensitive_file_names(&self) -> bool {
        self.inner.use_case_sensitive_file_names()
    }

    fn file_exists(&self, path: &str) -> bool {
        let answer = self.inner.file_exists(path);
        self.reads.note(Question::FileExists(path.to_string()), flag(answer));
        answer
    }

    fn read_file(&self, path: &str) -> Option<String> {
        let answer = self.inner.read_file(path);
        self.reads.note(Question::ReadFile(path.to_string()), text(answer.as_deref()));
        answer
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), String> {
        self.reads.unsettled.store(true, Ordering::Relaxed);
        self.inner.write_file(path, data)
    }

    fn append_file(&self, path: &str, data: &str) -> Result<(), String> {
        self.reads.unsettled.store(true, Ordering::Relaxed);
        self.inner.append_file(path, data)
    }

    fn remove(&self, path: &str) -> Result<(), String> {
        self.reads.unsettled.store(true, Ordering::Relaxed);
        self.inner.remove(path)
    }

    fn chtimes(&self, path: &str, a_time: SystemTime, m_time: SystemTime) -> Result<(), String> {
        self.reads.unsettled.store(true, Ordering::Relaxed);
        self.inner.chtimes(path, a_time, m_time)
    }

    fn directory_exists(&self, path: &str) -> bool {
        let answer = self.inner.directory_exists(path);
        self.reads.note(Question::DirectoryExists(path.to_string()), flag(answer));
        answer
    }

    fn get_accessible_entries(&self, path: &str) -> Entries {
        let answer = self.inner.get_accessible_entries(path);
        self.reads.note(Question::Entries(path.to_string()), entries(&answer));
        answer
    }

    fn stat(&self, path: &str) -> Option<FileInfo> {
        let answer = self.inner.stat(path);
        self.reads.note(Question::Stat(path.to_string()), stat(answer.as_ref()));
        answer
    }

    fn realpath(&self, path: &str) -> String {
        let answer = self.inner.realpath(path);
        self.reads.note(Question::Realpath(path.to_string()), text(Some(&answer)));
        answer
    }
}

/// What a kept answer was made by: this build (its sources, the locked dependencies and with them the pinned checker),
/// and the request.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Header {
    format: u32,
    version: String,
    fingerprint: String,
    request: u128,
}

impl Header {
    fn of(request: u128) -> Header {
        Header {
            format: FORMAT,
            version: env!("CARGO_PKG_VERSION").to_string(),
            fingerprint: env!("CALIPER_SEMANTIC_FINGERPRINT").to_string(),
            request,
        }
    }
}

fn hash_str(hasher: &mut Xxh3, s: &str) {
    hasher.update(&(s.len() as u64).to_le_bytes());
    hasher.update(s.as_bytes());
}

fn hash_sorted_set<'a>(hasher: &mut Xxh3, set: &'a FxHashSet<String>, scratch: &mut Vec<&'a str>) {
    scratch.clear();
    scratch.extend(set.iter().map(String::as_str));
    scratch.sort_unstable();
    hasher.update(&(scratch.len() as u64).to_le_bytes());
    for name in scratch.iter() {
        hash_str(hasher, name);
    }
}

/// A digest of everything in the request that the answer depends on: the components with all the structural pass
/// says of them, the project root (the checker's working directory), the tsconfig's path and the query order.
pub(crate) fn request_key(request: &SemanticRequest) -> u128 {
    let mut hasher = Xxh3::new();
    hash_str(&mut hasher, request.project_root.as_str());
    match request.tsconfig.as_deref() {
        Some(tsconfig) => {
            hasher.update(&[1]);
            hash_str(&mut hasher, tsconfig.as_str());
        }
        None => hasher.update(&[0]),
    }
    hasher.update(&[u8::from(request.reverse_queries)]);
    hasher.update(&(request.targets.len() as u64).to_le_bytes());
    let mut scratch: Vec<&str> = Vec::new();
    for target in &request.targets {
        hash_str(&mut hasher, &target.key);
        hash_str(&mut hasher, target.file_path.as_str());
        hash_str(&mut hasher, &target.display_name);
        hasher.update(&(target.exports.len() as u64).to_le_bytes());
        for export in &target.exports {
            hash_str(&mut hasher, &export.name);
            hasher.update(&(export.members.len() as u64).to_le_bytes());
            for member in &export.members {
                hash_str(&mut hasher, member);
            }
        }
        hash_sorted_set(&mut hasher, &target.described, &mut scratch);
        match &target.react_wanted {
            Some(wanted) => {
                hasher.update(&[1]);
                hash_sorted_set(&mut hasher, wanted, &mut scratch);
            }
            None => hasher.update(&[0]),
        }
        match &target.layering {
            Some(layering) => {
                hasher.update(&[1]);
                layering.hash(&mut hasher);
            }
            None => hasher.update(&[0]),
        }
    }
    hasher.digest128()
}

/// The answer kept at `file` for the request `key` names, when every question its checker asked of the disk stays
/// within allowed roots and has the same answer now; `None` otherwise, or when there is none, or it cannot be read.
pub(crate) fn load(
    file: &Utf8Path,
    key: u128,
    project_root: &Utf8Path,
    tsconfig: Option<&Utf8Path>,
) -> Option<SemanticOutcome> {
    let bytes = read_cache_file(file)?;
    let mut decoder = rmp_serde::Deserializer::new(Cursor::new(bytes.as_slice()));
    if Header::deserialize(&mut decoder).ok()? != Header::of(key) {
        return None;
    }
    let reads = Vec::<(Question, u128)>::deserialize(&mut decoder).ok()?;
    let at = usize::try_from(decoder.get_ref().position()).ok()?;
    let allowed = AllowedRoots::new(project_root, tsconfig);
    if !still_holds(reads, &allowed) {
        return None;
    }
    SemanticOutcome::from_bytes(bytes.get(at..)?).ok()
}

/// Whether the recorded reads are non-empty, stay within `allowed` roots, and the disk answers every question as it
/// did. Uses the persistent stamp worker pool for large read sets so validation avoids spawning OS threads per call.
fn still_holds(reads: Vec<(Question, u128)>, allowed: &AllowedRoots) -> bool {
    if reads.is_empty() {
        return false;
    }
    if !reads.iter().all(|(question, _)| allowed.is_allowed(question)) {
        return false;
    }
    let fs = osvfs::fs();
    crate::stamps::parallel_all(reads.into(), move |(question, answer)| question.answer_checked(fs) == Some(*answer))
}

/// Keeps `outcome` at `file` for the request `key` names, with the questions `reads` noted. Nothing is kept for an
/// outcome with a diagnostic, a degraded one (the checker was unavailable, or failed on a component: `to_bytes` refuses
/// it, [`SemanticOutcome::is_degraded`]) or a run that read more than one state of the disk (or nothing at all); a
/// failure to write is logged and otherwise ignored (the next run asks the checker again).
pub(crate) fn save(file: &Utf8Path, key: u128, reads: &Reads, outcome: &SemanticOutcome) {
    if !outcome.diagnostics.is_empty() {
        return;
    }
    let Some(reads) = reads.settled() else {
        tracing::debug!("the checker read a file that changed during the run; its answer is not kept");
        return;
    };
    if reads.is_empty() {
        return;
    }
    let written = (|| -> Result<(), String> {
        let mut bytes = rmp_serde::to_vec(&Header::of(key)).map_err(|error| error.to_string())?;
        bytes.extend(rmp_serde::to_vec(&reads).map_err(|error| error.to_string())?);
        bytes.extend(outcome.to_bytes()?);
        let dir = file.parent().ok_or_else(|| "no directory".to_string())?;
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let mut temporary = tempfile::NamedTempFile::new_in(dir).map_err(|error| error.to_string())?;
        temporary.write_all(&bytes).map_err(|error| error.to_string())?;
        temporary.as_file().sync_all().map_err(|error| error.to_string())?;
        temporary.persist(file).map_err(|error| error.error.to_string())?;
        Ok(())
    })();
    if let Err(error) = written {
        tracing::debug!("could not keep the checker's answer at {file}: {error}");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use caliper_docgen_core::pipeline::{PipelineOptions, extract};
    use camino::Utf8PathBuf;

    use super::*;
    use crate::{resolve, resolve_cached, targets_of};

    /// A project of two components, one of which imports a module that does not exist yet, and a tsconfig; and a cache
    /// directory beside it (one inside it would be a new entry of a directory the checker lists).
    fn project() -> (tempfile::TempDir, Utf8PathBuf, Utf8PathBuf) {
        let dir = tempfile::Builder::new().prefix("Kept").tempdir().unwrap();
        let base = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let root = base.join("project");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("tsconfig.json"), r#"{ "compilerOptions": { "strict": true, "jsx": "preserve" } }"#)
            .unwrap();
        std::fs::write(root.join("types.ts"), "export type Size = 'sm' | 'lg';\n").unwrap();
        std::fs::write(
            root.join("Button.tsx"),
            "import type { Size } from './types';\n\
             export interface ButtonProps { size?: Size; label: string }\n\
             export function Button(props: ButtonProps) { return null; }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Card.tsx"),
            "import type { Tone } from './tone';\n\
             export function Card(props: { tone?: Tone; title: string }) { return null; }\n",
        )
        .unwrap();
        (dir, root, base.join("cache"))
    }

    fn request(root: &Utf8Path) -> SemanticRequest {
        let output = extract(&PipelineOptions { src_dirs: vec![root.to_owned()], ..PipelineOptions::default() });
        let mut request = SemanticRequest::new(root.to_owned(), targets_of(&output));
        request.tsconfig = Some(root.join("tsconfig.json"));
        request
    }

    /// The kept answer, if it still holds for `root`'s request now.
    fn kept(root: &Utf8Path, cache: &Utf8Path) -> Option<SemanticOutcome> {
        let req = request(root);
        load(&cache.join(FILE), request_key(&req), &req.project_root, req.tsconfig.as_deref())
    }

    #[test]
    fn a_rerun_over_the_same_disk_is_given_the_answer_a_fresh_run_gives() {
        let (_dir, root, cache) = project();

        let first = resolve_cached(request(&root), &cache);
        let again = kept(&root, &cache).expect("the answer was kept and still holds");
        let fresh = resolve(request(&root));

        assert!(first.diagnostics.is_empty() && first.components.len() == 2, "{first:?}");
        assert_eq!(again, fresh);
        assert_eq!(resolve_cached(request(&root), &cache), fresh);
    }

    #[test]
    fn an_edit_to_a_file_the_checker_read_discards_the_answer() {
        let (_dir, root, cache) = project();
        resolve_cached(request(&root), &cache);
        assert!(kept(&root, &cache).is_some());

        std::fs::write(root.join("types.ts"), "export type Size = 'sm' | 'md' | 'lg';\n").unwrap();

        assert!(kept(&root, &cache).is_none());
        let rerun = resolve_cached(request(&root), &cache);
        assert_eq!(rerun, resolve(request(&root)));
        let size = rerun.components.iter().flat_map(|c| &c.props).find(|p| p.name == "size").unwrap();
        assert!(format!("{:?}", size.prop_type).contains("md"), "{size:?}");
    }

    /// A file where the checker looked and found none (`./tone` did not resolve) changes the answer when it appears,
    /// though no file the checker read changed.
    #[test]
    fn a_new_file_where_the_checker_found_none_discards_the_answer() {
        let (_dir, root, cache) = project();
        resolve_cached(request(&root), &cache);
        assert!(kept(&root, &cache).is_some());

        std::fs::write(root.join("tone.ts"), "export type Tone = 'calm' | 'loud';\n").unwrap();

        assert!(kept(&root, &cache).is_none());
    }

    /// The root files handed out while the structural pass runs are the ones the finished output gives, in the same
    /// order: the program the early start opens is the one the run would open, files that share a component name
    /// (suffixed with their file) and a file that exports nothing included.
    #[test]
    fn the_root_files_handed_out_early_are_those_the_finished_output_gives() {
        let (_dir, root, _cache) = project();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/Button.tsx"), "export function Button(props: { x?: number }) { return null; }\n")
            .unwrap();
        std::fs::write(
            root.join("Alpha.tsx"),
            "function Hidden(props: { y: string }) { return null; }\nexport const A = 1;\n",
        )
        .unwrap();
        std::fs::write(root.join("Zed.tsx"), "export const Zed = (props: { z: string }) => null;\n").unwrap();
        let options = PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() };
        let mut early = None;

        let output = caliper_docgen_core::pipeline::extract_with_early_roots(&options, |roots| early = Some(roots));

        let mut request = SemanticRequest::new(root.clone(), targets_of(&output));
        request.tsconfig = Some(root.join("tsconfig.json"));
        let later: Vec<String> = crate::root_files(&request);
        let early: Vec<String> = early.expect("handed out").iter().map(ToString::to_string).collect();
        assert!(later.len() >= 4, "{later:?}");
        assert_eq!(early, later);
    }

    /// A program opened early gives the answer a run that opens it itself gives, is kept the same way, and when its
    /// root files are not the request's it is rooted at them and gives it still; one opened for another tsconfig is
    /// left unused (not failed on).
    #[test]
    fn an_early_start_gives_the_answer_a_run_gives_and_a_wrong_one_is_dropped() {
        let (_dir, root, cache) = project();
        let timeout = std::time::Duration::from_secs(60);
        let roots: Vec<Utf8PathBuf> = crate::root_files(&request(&root)).into_iter().map(Utf8PathBuf::from).collect();
        let fresh = resolve(request(&root));

        let early = crate::start_early(root.clone(), Some(root.join("tsconfig.json")), timeout, &roots, true);
        assert_eq!(crate::resolve_cached_early(request(&root), &cache, early), fresh);
        assert!(kept(&root, &cache).is_some(), "the answer from an early start is kept");

        std::fs::remove_file(cache.join(FILE)).unwrap();
        let wrong = crate::start_early(root.clone(), None, timeout, &roots[..1], true);
        assert_eq!(crate::resolve_cached_early(request(&root), &cache, wrong), fresh);

        std::fs::remove_file(cache.join(FILE)).unwrap();
        let fewer = crate::start_early(root.clone(), Some(root.join("tsconfig.json")), timeout, &roots[..1], true);
        assert_eq!(crate::resolve_cached_early(request(&root), &cache, fewer), fresh);
        assert!(kept(&root, &cache).is_some(), "the answer from a program rooted anew is kept");
        std::fs::write(root.join("types.ts"), "export type Size = 'sm' | 'md' | 'lg';\n").unwrap();
        assert!(kept(&root, &cache).is_none(), "and what its reads noted still discards it");
    }

    /// A program opened early over some of the request's roots and brought to the rest ([`crate::reroot`]) reads the
    /// files only an added root reaches while it is rooted anew (`updateSnapshot`), not when it was opened: those reads
    /// are noted too, so an edit to such a file discards the answer kept after it. An edit to a file nothing reaches
    /// keeps it.
    #[test]
    fn an_edit_to_a_file_only_a_root_added_to_an_early_program_reaches_discards_the_answer() {
        let (_dir, root, cache) = project();
        std::fs::write(root.join("dee.ts"), "export type Dee = 'one' | 'two';\n").unwrap();
        std::fs::write(
            root.join("Cee.tsx"),
            "import type { Dee } from './dee';\nexport function Cee(props: { dee: Dee }) { return null; }\n",
        )
        .unwrap();
        std::fs::write(root.join("unrelated.ts"), "export type Unrelated = 1;\n").unwrap();
        let timeout = std::time::Duration::from_secs(60);
        let files = crate::root_files(&request(&root));
        let cee = root.join("Cee.tsx").to_string();
        assert!(files.contains(&cee), "{files:?}");
        let roots: Vec<Utf8PathBuf> = files.iter().filter(|file| **file != cee).map(Utf8PathBuf::from).collect();
        assert_eq!(roots.len(), 2, "{roots:?}");
        // The program opened early over the other two roots asks nothing about `dee.ts`.
        let mut opening = crate::start_early(root.clone(), Some(root.join("tsconfig.json")), timeout, &roots, true);
        let opening = opening.as_mut().unwrap();
        let opened = opening.handle.take().unwrap().join().unwrap().unwrap();
        assert!(opened.programs.is_ok());
        let asked: Vec<String> = opening
            .reads
            .as_ref()
            .unwrap()
            .asked
            .lock()
            .unwrap()
            .keys()
            .map(|question| format!("{question:?}"))
            .collect();
        assert!(asked.iter().any(|question| question.contains("types.ts")), "{asked:?}");
        assert!(!asked.iter().any(|question| question.contains("dee.ts")), "{asked:?}");
        opened.runtime.block_on(opened.checker.shutdown());

        let early = crate::start_early(root.clone(), Some(root.join("tsconfig.json")), timeout, &roots, true).unwrap();
        let reads = early.reads.clone().unwrap();

        // What `resolve_cached_early` does, told which way the early session was taken.
        let (outcome, taken) = crate::resolve_taking(request(&root), Some(reads.clone()), Some(early));
        save(&cache.join(FILE), request_key(&request(&root)), &reads, &outcome);

        assert_eq!(taken, crate::Taken::Rooted);
        assert_eq!(outcome, resolve(request(&root)));
        assert!(outcome.components.iter().any(|component| component.key == "Cee"), "{outcome:?}");
        assert!(kept(&root, &cache).is_some(), "the answer from a program rooted anew is kept");
        std::fs::write(root.join("unrelated.ts"), "export type Unrelated = 2;\n").unwrap();
        assert!(kept(&root, &cache).is_some(), "an edit to a file nothing reaches keeps it");
        std::fs::write(root.join("dee.ts"), "export type Dee = 'one' | 'two' | 'three';\n").unwrap();
        assert!(kept(&root, &cache).is_none(), "an edit to a file only the added root reaches discards it");
    }

    /// An early start that did not note what it read cannot feed the kept answer: the answer saved after it would carry
    /// no questions, and an edit to a file the checker read would not discard it.
    #[test]
    fn an_early_start_that_noted_no_reads_does_not_make_a_kept_answer_that_ignores_edits() {
        let (_dir, root, cache) = project();
        let timeout = std::time::Duration::from_secs(60);
        let roots: Vec<Utf8PathBuf> = crate::root_files(&request(&root)).into_iter().map(Utf8PathBuf::from).collect();

        let early = crate::start_early(root.clone(), Some(root.join("tsconfig.json")), timeout, &roots, false);
        crate::resolve_cached_early(request(&root), &cache, early);
        std::fs::write(root.join("types.ts"), "export type Size = 'sm' | 'md' | 'lg';\n").unwrap();

        assert!(kept(&root, &cache).is_none());
    }

    /// A request that records its calls gets its recording whatever was started early.
    #[test]
    fn a_request_that_records_is_recorded_though_a_program_was_opened_early() {
        let (_dir, root, _cache) = project();
        let timeout = std::time::Duration::from_secs(60);
        let roots: Vec<Utf8PathBuf> = crate::root_files(&request(&root)).into_iter().map(Utf8PathBuf::from).collect();
        let recording = root.parent().unwrap().join("recording.json");
        let mut recorded = request(&root);
        recorded.record_to = Some(recording.clone());

        let early = crate::start_early(root.clone(), Some(root.join("tsconfig.json")), timeout, &roots, false);
        crate::resolve_early(recorded, early);

        assert!(recording.exists());
    }

    #[test]
    fn a_change_to_the_compiler_options_discards_the_answer() {
        let (_dir, root, cache) = project();
        resolve_cached(request(&root), &cache);
        assert!(kept(&root, &cache).is_some());

        std::fs::write(root.join("tsconfig.json"), r#"{ "compilerOptions": { "strict": false, "jsx": "preserve" } }"#)
            .unwrap();

        assert!(kept(&root, &cache).is_none());
    }

    /// Another build of Caliper or of the pinned checker (its fingerprint covers the locked `tsrs` version) does not
    /// read an answer this one kept.
    #[test]
    fn an_answer_another_build_kept_is_not_read() {
        let (_dir, root, cache) = project();
        resolve_cached(request(&root), &cache);
        assert!(kept(&root, &cache).is_some());
        let file = cache.join(FILE);
        let bytes = std::fs::read(&file).unwrap();
        let mut decoder = rmp_serde::Deserializer::new(Cursor::new(bytes.as_slice()));
        let mut header = Header::deserialize(&mut decoder).unwrap();
        let rest = bytes.get(usize::try_from(decoder.get_ref().position()).unwrap()..).unwrap().to_vec();

        header.fingerprint = "another-checker-pin".to_string();
        let mut rewritten = rmp_serde::to_vec(&header).unwrap();
        rewritten.extend(rest);
        std::fs::write(&file, rewritten).unwrap();

        assert!(kept(&root, &cache).is_none());
    }

    #[test]
    fn another_request_does_not_read_the_answer() {
        let (_dir, root, cache) = project();
        resolve_cached(request(&root), &cache);
        let mut other = request(&root);
        other.targets.retain(|target| target.key == "Button");

        assert!(load(&cache.join(FILE), request_key(&other), &other.project_root, other.tsconfig.as_deref()).is_none());
        assert!(kept(&root, &cache).is_some());
    }

    /// A file the checker is refused for its nesting (`checker::MAX_NESTING`) makes an answer that is not the disk's
    /// files' answer, so none is kept, and a run after it asks the checker again.
    #[test]
    fn a_run_that_was_refused_a_file_keeps_no_answer() {
        let (_dir, root, cache) = project();
        let depth = crate::checker::MAX_NESTING + 1;
        std::fs::write(
            root.join("tone.ts"),
            format!("export type Tone = {}string{};\n", "{ a: ".repeat(depth), " }".repeat(depth)),
        )
        .unwrap();

        let refused = resolve_cached(request(&root), &cache);

        assert!(refused.components.is_empty() || !refused.fallbacks.is_empty() || !refused.diagnostics.is_empty());
        assert!(!cache.join(FILE).exists());
    }

    /// A run of two programs (40 files, past `MIN_FILES_PER_PROGRAM` twice): the second program's snapshot is derived
    /// from the first's and reads its files from that cache, not from the disk, so the questions noted must still
    /// cover a file only one component imports, whichever program answers it. Editing it discards the kept answer.
    #[test]
    fn an_edit_to_a_file_one_component_of_a_two_program_run_imports_discards_the_answer() {
        let (_dir, root, cache) = project();
        for index in 0..38 {
            std::fs::write(
                root.join(format!("C{index}.tsx")),
                format!("export function C{index}(props: {{ label: string }}) {{ return null; }}\n"),
            )
            .unwrap();
        }
        std::fs::write(root.join("last.ts"), "export type Last = 'a' | 'b';\n").unwrap();
        std::fs::write(
            root.join("Z.tsx"),
            "import type { Last } from './last';\nexport function Z(props: { last: Last }) { return null; }\n",
        )
        .unwrap();
        let first = resolve_cached(request(&root), &cache);
        assert_eq!(first.components.len(), 41, "{:?}", first.fallbacks);
        assert!(kept(&root, &cache).is_some());

        std::fs::write(root.join("last.ts"), "export type Last = 'a' | 'b' | 'c';\n").unwrap();

        assert!(kept(&root, &cache).is_none());
        let rerun = resolve_cached(request(&root), &cache);
        let last = rerun.components.iter().find(|c| c.key == "Z").unwrap();
        assert!(format!("{:?}", last.props[0].prop_type).contains("\"c\""), "{last:?}");
    }

    /// A fallback the checker gave because it failed (a rejected request: a panic, a stopped checker) is about that
    /// run, not the component: it is not kept, so the next run asks again. The same fallback as a verdict is kept.
    #[test]
    fn a_transient_fallback_is_not_kept_and_a_verdict_is() {
        use caliper_docgen_core::types::semantic::SemanticFallback;
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let sentinel = root.join("Button.tsx");
        std::fs::write(&sentinel, "export const Button = () => null;\n").unwrap();
        let reads = Reads::default();
        reads.note(Question::FileExists(sentinel.to_string()), flag(true));
        let file = root.join(FILE);
        let outcome = |transient| SemanticOutcome {
            fallbacks: vec![SemanticFallback {
                key: "Button".to_string(),
                reason: "the checker rejected a request: the checker stopped".to_string(),
                transient,
            }],
            ..SemanticOutcome::default()
        };

        save(&file, 7, &reads, &outcome(true));
        assert_eq!(load(&file, 7, &root, None), None, "a transient fallback is asked again");
        save(&file, 7, &reads, &outcome(false));
        assert_eq!(load(&file, 7, &root, None), Some(outcome(false)), "a verdict is kept");
    }

    fn write_raw_cache(file: &Utf8Path, key: u128, reads: &[(Question, u128)], outcome: &SemanticOutcome) {
        let mut bytes = rmp_serde::to_vec(&Header::of(key)).unwrap();
        bytes.extend(rmp_serde::to_vec(reads).unwrap());
        bytes.extend(outcome.to_bytes().unwrap());
        std::fs::write(file, bytes).unwrap();
    }

    #[test]
    fn an_empty_reads_cache_file_is_rejected_and_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let file = root.join(FILE);
        let outcome = SemanticOutcome::default();

        save(&file, 42, &Reads::default(), &outcome);
        assert!(!file.exists(), "empty reads must never be persisted");

        write_raw_cache(&file, 42, &[], &outcome);
        assert_eq!(load(&file, 42, &root, None), None, "crafted empty reads must be rejected on load");
    }

    #[test]
    fn an_out_of_root_or_traversal_question_path_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let base = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let root = base.join("project");
        let outside = base.join("outside");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let in_root = root.join("Button.tsx");
        let secret = outside.join("secret.ts");
        std::fs::write(&in_root, "export const Button = () => null;\n").unwrap();
        std::fs::write(&secret, "export const secret = 1;\n").unwrap();

        let cache_file = base.join(FILE);
        let outcome = SemanticOutcome::default();

        // Legitimate read inside project_root loads cleanly.
        let good = vec![(Question::ReadFile(in_root.to_string()), text(Some("export const Button = () => null;\n")))];
        write_raw_cache(&cache_file, 11, &good, &outcome);
        assert_eq!(load(&cache_file, 11, &root, None), Some(outcome.clone()));

        // Every out-of-root, traversal, ancestor-listing, or device path is rejected.
        let bad_cases = [
            (Question::ReadFile(secret.to_string()), text(Some("export const secret = 1;\n"))),
            (Question::FileExists(secret.to_string()), flag(true)),
            (Question::ReadFile(format!("{root}/../outside/secret.ts")), text(Some("export const secret = 1;\n"))),
            (Question::Entries(base.to_string()), entries(&osvfs::fs().get_accessible_entries(base.as_str()))),
            (Question::ReadFile("/dev/zero".to_string()), text(None)),
            (Question::ReadFile(root.to_string()), text(None)),
        ];
        for (question, digest) in bad_cases {
            write_raw_cache(&cache_file, 11, &[(question.clone(), digest)], &outcome);
            assert_eq!(load(&cache_file, 11, &root, None), None, "must reject {question:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_or_fifo_cache_or_recorded_read_is_rejected_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let file = root.join("Button.tsx");
        std::fs::write(&file, "export const Button = () => null;\n").unwrap();
        let outcome = SemanticOutcome::default();
        let valid_reads =
            vec![(Question::ReadFile(file.to_string()), text(Some("export const Button = () => null;\n")))];
        let real_cache = root.join("real-cache.msgpack");
        write_raw_cache(&real_cache, 21, &valid_reads, &outcome);
        assert_eq!(load(&real_cache, 21, &root, None), Some(outcome.clone()));

        // Symlinked cache file is rejected via O_NOFOLLOW.
        let symlink_cache = root.join("symlink-cache.msgpack");
        std::os::unix::fs::symlink(&real_cache, &symlink_cache).unwrap();
        assert_eq!(load(&symlink_cache, 21, &root, None), None, "symlink cache file must be rejected");

        // FIFO as cache file or as a recorded ReadFile target is rejected immediately without hanging.
        let fifo = root.join("named.fifo");
        let status = std::process::Command::new("mkfifo").arg(fifo.as_str()).status().unwrap();
        assert!(status.success(), "mkfifo failed");
        assert_eq!(load(&fifo, 21, &root, None), None, "FIFO cache file must be rejected");

        let fifo_cache = root.join("fifo-read.msgpack");
        write_raw_cache(&fifo_cache, 21, &[(Question::ReadFile(fifo.to_string()), text(None))], &outcome);
        assert_eq!(load(&fifo_cache, 21, &root, None), None, "FIFO ReadFile question must be rejected");
    }

    #[test]
    fn request_key_is_deterministic_and_sensitive_to_every_field() {
        use caliper_docgen_core::types::ComponentExport;
        use caliper_docgen_core::types::options::{CollapseContext, CollapseInheritedProps};
        use caliper_docgen_core::types::semantic::{LayerFacts, Layering, SemanticTarget};

        let make_target = |described: &[&str], wanted: Option<&[&str]>| SemanticTarget {
            key: "Button".to_string(),
            file_path: Utf8PathBuf::from("/p/Button.tsx"),
            display_name: "Button".to_string(),
            exports: vec![ComponentExport::named("Button")],
            described: described.iter().map(|s| (*s).to_string()).collect(),
            react_wanted: wanted.map(|items| items.iter().map(|s| (*s).to_string()).collect()),
            layering: None,
        };
        let mut a =
            SemanticRequest::new(Utf8PathBuf::from("/p"), vec![make_target(&["a", "b"], Some(&["id", "role"]))]);
        a.tsconfig = Some(Utf8PathBuf::from("/p/tsconfig.json"));
        let mut b =
            SemanticRequest::new(Utf8PathBuf::from("/p"), vec![make_target(&["b", "a"], Some(&["role", "id"]))]);
        b.tsconfig = Some(Utf8PathBuf::from("/p/tsconfig.json"));
        let base = request_key(&a);
        assert_eq!(base, request_key(&b), "set insertion order must not affect request_key");

        let mut mutated = a.clone();
        mutated.project_root = Utf8PathBuf::from("/other");
        assert_ne!(base, request_key(&mutated));

        let mut mutated = a.clone();
        mutated.tsconfig = None;
        assert_ne!(base, request_key(&mutated));

        let mut mutated = a.clone();
        mutated.reverse_queries = true;
        assert_ne!(base, request_key(&mutated));

        let mut mutated = a.clone();
        mutated.targets[0].key = "Other".to_string();
        assert_ne!(base, request_key(&mutated));

        let mut mutated = a.clone();
        mutated.targets[0].exports.push(ComponentExport::named("Button").member("Item"));
        assert_ne!(base, request_key(&mutated));

        let mut mutated = a.clone();
        mutated.targets[0].described.insert("c".to_string());
        assert_ne!(base, request_key(&mutated));

        let mut mutated = a.clone();
        mutated.targets[0].react_wanted = None;
        assert_ne!(base, request_key(&mutated));

        let mut mutated = a.clone();
        mutated.targets[0].layering = Some(Layering {
            facts: LayerFacts::default(),
            cx: CollapseContext { mode: CollapseInheritedProps::All, generated_keys: false, undecided: false },
        });
        assert_ne!(base, request_key(&mutated));
    }

    #[test]
    fn allowed_roots_covers_monorepo_siblings_parent_tsconfig_relative_tsconfig_and_enotdir() {
        let dir = tempfile::tempdir().unwrap();
        let base = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();

        // (a) Monorepo with `pnpm-workspace.yaml`: sibling package inside workspace is allowed; outside is rejected.
        let repo = base.join("repo");
        let ui = repo.join("packages/ui");
        let tokens = repo.join("packages/tokens");
        let outside = base.join("outside");
        for d in [&ui, &tokens, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(repo.join("pnpm-workspace.yaml"), "packages:\n  - 'packages/*'\n").unwrap();
        let token_file = tokens.join("index.d.ts");
        let outside_file = outside.join("secret.ts");
        std::fs::write(&token_file, "export type Color = 'red';\n").unwrap();
        std::fs::write(&outside_file, "export const secret = 1;\n").unwrap();

        let mono_allowed = AllowedRoots::new(&ui, None);
        assert!(mono_allowed.is_allowed(&Question::ReadFile(token_file.to_string())));
        assert!(!mono_allowed.is_allowed(&Question::ReadFile(outside_file.to_string())));

        // (b) Standalone project without workspace marker: ancestor `tsconfig.base.json` is allowed for `extends`,
        // while arbitrary ancestor files are rejected; end-to-end `resolve_cached` hits the cache cleanly.
        let standalone = base.join("standalone/app");
        let standalone_cache = base.join("standalone/cache");
        std::fs::create_dir_all(&standalone).unwrap();
        let parent_tsconfig = base.join("standalone/tsconfig.base.json");
        let parent_secret = base.join("standalone/secret.ts");
        std::fs::write(&parent_tsconfig, r#"{ "compilerOptions": { "strict": true, "jsx": "preserve" } }"#).unwrap();
        std::fs::write(&parent_secret, "export const x = 1;\n").unwrap();
        std::fs::write(standalone.join("tsconfig.json"), r#"{ "extends": "../tsconfig.base.json" }"#).unwrap();
        std::fs::write(standalone.join("Btn.tsx"), "export function Btn(props: { label: string }) { return null; }\n")
            .unwrap();
        let standalone_allowed = AllowedRoots::new(&standalone, None);
        assert!(standalone_allowed.is_allowed(&Question::ReadFile(parent_tsconfig.to_string())));
        assert!(!standalone_allowed.is_allowed(&Question::ReadFile(parent_secret.to_string())));
        let extended_req = request(&standalone);
        let first_extended = resolve_cached(extended_req.clone(), &standalone_cache);
        let cached_extended = load(
            &standalone_cache.join(FILE),
            request_key(&extended_req),
            &extended_req.project_root,
            extended_req.tsconfig.as_deref(),
        );
        assert_eq!(cached_extended, Some(first_extended));

        // (c) Relative tsconfig path is resolved against `project_root`, never process CWD.
        let configs = base.join("standalone/configs");
        std::fs::create_dir_all(&configs).unwrap();
        let rel_tsconfig_dir_file = configs.join("extra.json");
        std::fs::write(&rel_tsconfig_dir_file, "{}").unwrap();
        let rel_allowed = AllowedRoots::new(&standalone, Some(Utf8Path::new("../configs/tsconfig.json")));
        assert!(rel_allowed.is_allowed(&Question::ReadFile(rel_tsconfig_dir_file.to_string())));

        // Windows verbatim prefix stripping normalizes `\\?\` paths consistently.
        assert_eq!(strip_verbatim(Utf8Path::new(r"\\?\C:\repo\src")), Utf8Path::new(r"C:\repo\src"));
        assert_eq!(strip_verbatim(Utf8Path::new(r"\\?\UNC\server\share")), Utf8Path::new(r"\\server\share"));

        // (d) `ENOTDIR` probe (`file.ts/package.json` where `file.ts` is a regular file) maps to `Some(None)`.
        let regular_file = standalone.join("file.ts");
        std::fs::write(&regular_file, "export const a = 1;\n").unwrap();
        let through_file = format!("{regular_file}/package.json");
        assert_eq!(safe_read_file(&through_file), Some(None));
        assert_eq!(
            Question::ReadFile(through_file.clone()).answer_checked(osvfs::fs()),
            Some(text(osvfs::fs().read_file(&through_file).as_deref()))
        );
    }

    /// Recording goes through the `osvfs` read (BOM stripped, UTF-16 decoded, invalid UTF-8 replaced), so validation
    /// has to answer a recorded read the same way or a kept answer for such a file never validates.
    #[test]
    fn a_recorded_read_validates_for_files_osvfs_decodes() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let utf16 = |units: &[u16], bom: [u8; 2], be: bool| {
            let mut bytes = bom.to_vec();
            for unit in units {
                bytes.extend(if be { unit.to_be_bytes() } else { unit.to_le_bytes() });
            }
            bytes
        };
        let units: Vec<u16> = "export const a = 1;\n".encode_utf16().collect();
        let cases: [(&str, Vec<u8>); 4] = [
            ("bom.ts", [&[0xEF, 0xBB, 0xBF][..], b"export const a = 1;\n"].concat()),
            ("utf16le.ts", utf16(&units, [0xFF, 0xFE], false)),
            ("utf16be.ts", utf16(&units, [0xFE, 0xFF], true)),
            ("invalid.ts", b"export const a = '\xFF';\n".to_vec()),
        ];
        for (name, bytes) in cases {
            let file = root.join(name);
            std::fs::write(&file, bytes).unwrap();
            let recorded = text(osvfs::fs().read_file(file.as_str()).as_deref());
            assert_eq!(Question::ReadFile(file.to_string()).answer_checked(osvfs::fs()), Some(recorded), "{name}");
        }
    }
}
