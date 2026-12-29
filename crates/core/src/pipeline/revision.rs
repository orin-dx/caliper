//! One complete extraction state, and the single function that turns it into output.
//!
//! `extract()` builds a revision from scratch. Watch mode builds each next revision from the previous one: it re-parses
//! the changed file and re-resolves the components whose resolution read it, then publishes the whole revision at once.
//! Both paths produce output through `assemble`, so key disambiguation, plugin hooks, diagnostics and enums cannot
//! drift between them.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use camino::{Utf8Path, Utf8PathBuf};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::cache::DtsCache;
use crate::dependency_types::{self, Demand, DependencyLayer};
use crate::named_type_index::NamedTypeIndex;
use crate::resolver::relevance_inputs::{self, ProjectSites};
use crate::resolver::{Dependencies, ResolutionContext};
use crate::types::output::severity_rank;
use crate::types::*;

use super::discover::{discover_files, is_source_file, should_skip};

mod lazy;
use super::{IncrementalUpdate, collect_public_enums, merge_parsed_dts_file, parse_cached_dts_file, resolve_guarded};
use crate::types::options::canonicalize_first_src_dir;
pub use lazy::{ComponentAnswer, ComponentLocation};

/// `@types/react` indexed on its own, for curated mode's HTML-attribute lookups: a prop that an HTML layer's element
/// also declares has both types, as in Full mode, while every other name still resolves without React's declarations.
/// No `@types/react` means no lookups, as before, and no diagnostic: curated mode never needed it.
fn curated_react_types(
    react_dts: &Utf8Path,
    parsed: Result<SourceData, Diagnostic>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Arc<NamedTypeIndex> {
    let mut react = GlobalSourceData::default();
    merge_parsed_dts_file(react_dts, parsed, &mut react, diagnostics);
    Arc::new(NamedTypeIndex::build(&react))
}

/// The declaration files every cold run merges besides the project's own, found and parsed. They depend on nothing the
/// project's parse produces, so a run does this while it parses the project (see [`Indexed::build`]).
struct AmbientDts {
    react: ReactDts,
    /// TypeScript's lib files, in merge order, parsed.
    libs: Vec<(Utf8PathBuf, Result<SourceData, Diagnostic>)>,
    /// Set when the installed `typescript` lacks a lib file.
    libs_diagnostic: Option<Diagnostic>,
}

/// `@types/react`, as far as the HTML attribute mode needs it.
enum ReactDts {
    /// The mode does not use it, so it was not looked for.
    NotWanted,
    /// Looked for and not found; Full mode reports it.
    Missing,
    Found(Box<(Utf8PathBuf, Result<SourceData, Diagnostic>)>),
}

impl AmbientDts {
    fn load(options: &PipelineOptions, cache: &DtsCache) -> AmbientDts {
        let from_dir = canonicalize_first_src_dir(&options.src_dirs);
        // Full mode falls back to the current directory; curated mode needs a source directory.
        let react_from = match options.html_attributes {
            HtmlAttributeMode::Full => Some(from_dir.clone().unwrap_or_else(|| Utf8PathBuf::from("."))),
            HtmlAttributeMode::Curated => from_dir.clone(),
            _ => None,
        };
        let react_wanted = react_from.is_some();
        let react_path = react_from
            .and_then(|from| crate::resolver::resolve_package_dts_path(&from, "react", options).map(Utf8PathBuf::from));
        let libs = crate::resolver::resolve_ts_libs_for_src_dirs(&options.src_dirs);
        let (lib_paths, libs_diagnostic) =
            (libs.paths.into_iter().map(Utf8PathBuf::from).collect::<Vec<_>>(), libs.diagnostic);
        // One pass over react's file and the libs, so they parse side by side.
        let files: Vec<&Utf8Path> = react_path.iter().chain(&lib_paths).map(Utf8PathBuf::as_path).collect();
        let mut parsed =
            files.par_iter().map(|path| parse_cached_dts_file(path, cache)).collect::<Vec<_>>().into_iter();
        let react = match react_path {
            Some(path) => parsed.next().map_or(ReactDts::Missing, |parsed| ReactDts::Found(Box::new((path, parsed)))),
            None if react_wanted => ReactDts::Missing,
            None => ReactDts::NotWanted,
        };
        AmbientDts { react, libs: lib_paths.into_iter().zip(parsed).collect(), libs_diagnostic }
    }
}

/// A component's identity across revisions: its file, its name, and which same-named declaration in that file it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ComponentId {
    file: Utf8PathBuf,
    name: String,
    ordinal: u32,
}

/// A resolved component, the diagnostics its resolution produced, what that resolution depended on, and the relevance
/// evidence read with it.
pub(crate) struct Resolved {
    entry: ComponentEntry,
    diagnostics: ResolvedDiagnostics,
    depends_on: Dependencies,
    /// The fingerprint of the demands whose module searches gave React's augmentations when it was resolved: an answer
    /// that read them holds only while those demands are the same, so a search an edit adds or drops resolves it again.
    shared: u64,
    evidence: Option<Arc<crate::relevance::Inputs>>,
    /// React's attributes the answer holds apart until relevance decides which it lists.
    attributes: crate::relevance::Attributes,
}

impl Resolved {
    /// Whether the answer still holds where `shared` is the fingerprint of the demands whose searches give React's
    /// augmentations.
    fn holds_under(&self, shared: u64) -> bool {
        !self.depends_on.reads_augmentations || self.shared == shared
    }

    /// The entry as output, with the `used` lists relevance decides from its evidence and `sites`, the call sites of
    /// the revision it is published in. The one place an answer becomes output: a kept resolution is decided again
    /// against each revision's call sites, so an edit to a consumer reaches it without resolving it again.
    fn answer(&self, sites: &ProjectSites) -> ComponentEntry {
        let mut entry = self.entry.clone();
        decide(self.evidence.as_deref(), &self.attributes, &mut entry, sites);
        entry
    }

    /// [`Resolved::answer`] and the diagnostics, moved out when nothing else shares this resolution.
    fn into_parts(shared: Arc<Resolved>, sites: &ProjectSites) -> (ComponentEntry, ResolvedDiagnostics) {
        match Arc::try_unwrap(shared) {
            Ok(Resolved { mut entry, diagnostics, evidence, attributes, .. }) => {
                decide(evidence.as_deref(), &attributes, &mut entry, sites);
                (entry, diagnostics)
            }
            Err(shared) => (shared.answer(sites), shared.diagnostics.clone()),
        }
    }

    /// Whether this kept resolution answers differently against the call sites `after` than against `before`: an edit
    /// to a consumer re-decides its `used` lists without resolving it again. Decided by [`layers_differ`], the rule an
    /// eager revision reports a kept component by.
    fn redecided(&self, before: &ProjectSites, after: &ProjectSites) -> bool {
        let Some(inputs) = self.evidence.as_deref() else { return false };
        // The decision reads only the component's own call sites; the same sites decide the same lists.
        before.get(&inputs.site) != after.get(&inputs.site)
            && layers_differ(Some(&self.answer(before)), Some(&self.answer(after)))
    }

    /// Whether this resolution can differ after `change`.
    fn affected_by(&self, change: &Change<'_>) -> bool {
        self.depends_on.files.contains(change.file.as_str())
            || (change.created && self.depends_on.resolves_modules)
            || (change.react_namespace && self.depends_on.reads_augmentations)
            || change.bare_names.iter().any(|name| self.depends_on.bare_names.contains(name.as_str()))
    }
}

/// Whether `before` and `after` publish different layers or list different props. Relevance writes the layers'
/// `used` lists and moves props between the listing and the layers, so this is how a kept resolution's answer can move
/// between revisions: the one rule both kinds of revision report it by. The listing is compared too, since a prop can
/// leave it for a layer that already holds its name, which leaves the layers unchanged.
fn layers_differ(before: Option<&ComponentEntry>, after: Option<&ComponentEntry>) -> bool {
    let published = |entry: &ComponentEntry| {
        (
            entry.inheritance.clone(),
            entry.props.keys().cloned().collect::<Vec<_>>(),
            entry.notable_inherited.keys().cloned().collect::<Vec<_>>(),
        )
    };
    before.map(published) != after.map(published)
}

/// Writes the `used` lists relevance decides for `entry` from its `evidence` and the revision's `sites`; without
/// evidence (a panic gathering it), none, and every one of the `attributes` held apart is listed.
fn decide(
    evidence: Option<&crate::relevance::Inputs>,
    attributes: &crate::relevance::Attributes,
    entry: &mut ComponentEntry,
    sites: &ProjectSites,
) {
    match evidence {
        Some(inputs) => {
            let call_sites = sites.get(&inputs.site).unwrap_or(&crate::relevance::NO_CALL_SITES);
            crate::relevance::apply(entry, inputs, call_sites, attributes);
        }
        None => attributes.list_all(entry),
    }
}

/// One file's change, as far as dependency tracking cares.
struct Change<'c> {
    file: &'c Utf8Path,
    /// The file did not exist in the previous revision.
    created: bool,
    /// Enum and const-array names the file declared before or after the change.
    bare_names: FxHashSet<String>,
    /// The file declared into the `React` namespace before or after the change (a module augmentation of React).
    react_namespace: bool,
}

/// Each project file's dependency demands in an eager revision, the live set every retry is drawn from; files that
/// demand nothing are absent, and a lazy revision keeps its own ([`Lazy`]).
type LiveDemands = FxHashMap<Utf8PathBuf, Arc<[Demand]>>;

/// The walks to follow again: every unread walk a live demand of the current revision leads to, a project file's own
/// and every package walk below it (React's included). A walk no live demand reaches is not followed and not reported;
/// its mark stays, so a demand that returns finds it again. Derived from the current files' demands, nothing retired.
fn live_due_walks(layer: &DependencyLayer, live: &LiveDemands) -> Vec<Demand> {
    layer.unread_from(live.values().flat_map(|demands| demands.iter()))
}

/// The bare names `file` declares in an enum or const-array map keyed `file:name`.
fn bare_names_declared<V>(file: &Utf8Path, map: &FxHashMap<String, V>) -> Vec<String> {
    let prefix = format!("{file}:");
    map.keys().filter_map(|key| key.strip_prefix(prefix.as_str()).map(str::to_owned)).collect()
}

pub(crate) struct Revision {
    pub(crate) id: u64,
    global: Arc<GlobalSourceData>,
    named_types: Arc<NamedTypeIndex>,
    /// The loaded dependency declarations, with `load_dependencies`.
    dependencies: Option<Arc<DependencyLayer>>,
    /// React's own declarations in curated mode, indexed apart for HTML-attribute lookups (ADR 0010).
    react_types: Option<Arc<NamedTypeIndex>>,
    ambient_global_files: Vec<Utf8PathBuf>,
    /// Source-directory and discovery diagnostics.
    head_diagnostics: Vec<Diagnostic>,
    /// Read, parse and file-plugin diagnostics, per source file.
    file_diagnostics: BTreeMap<Utf8PathBuf, Vec<Diagnostic>>,
    /// `@types/react` and TypeScript lib diagnostics.
    lib_diagnostics: Vec<Diagnostic>,
    /// The parse-cache save result.
    tail_diagnostics: Vec<Diagnostic>,
    resolved: FxHashMap<ComponentId, Arc<Resolved>>,
    /// Every component's call sites in this revision, which its answers are decided against when they become output.
    sites: Arc<ProjectSites>,
    /// Each project file's dependency demands, in an eager revision with `load_dependencies`.
    demands: Arc<LiveDemands>,
    /// The project's source files.
    files: Arc<FxHashSet<Utf8PathBuf>>,
    /// Tsconfig files resolved for this revision (explicit config, extended bases, and project references), cached for
    /// O(1) `is_resolution_config` checks during watch mode.
    pub(crate) tsconfig_files: Arc<FxHashSet<Utf8PathBuf>>,
    /// `.d.ts` files the cold run parsed or loaded from the parse cache, and how many the cache answered.
    dts_files_parsed: u32,
    dts_cache_hits: u32,
    duration_ms: u64,
    pub(crate) output: Arc<ExtractionOutput>,
    /// The output key each component was published under.
    keys: FxHashMap<ComponentId, String>,
    /// Set on a lazy revision (ADR 0016): components resolve on request and `resolved` stays empty.
    lazy: Option<lazy::Lazy>,
}

/// Frees `value` on another thread. Freeing a large project's parsed data or memos one allocation at a time takes tens
/// of milliseconds, and the caller only wants what it already took out.
pub(super) fn free_in_background<T: Send + 'static>(value: T) {
    let spawned = std::thread::Builder::new().name("caliper-drop".into()).spawn(move || drop(value));
    // A failed spawn drops the closure, and the value with it, right here.
    drop(spawned);
}

/// The mapping identities of `global`, in output order: by file, then by position in the file.
fn component_ids<'g>(
    global: &'g GlobalSourceData,
    options: &PipelineOptions,
) -> Vec<(ComponentId, &'g ComponentMapping)> {
    ordered_ids(global, options)
        .into_iter()
        .filter_map(|(id, index)| Some((id, global.component_mappings.get(index)?)))
        .collect()
}

/// The files of the components that export something, in the order the finished output lists them (by key, a name's
/// first component bare and the rest suffixed with their file as `assemble` does): the root files of the program the
/// checker is asked in ([`ComponentEntry::exports`] is the mapping's). It is the list `assemble`'s output gives unless
/// resolution drops a component (an alias or factory result with nothing to document); a caller that starts work on
/// it must compare it with the output's before using that work.
fn predicted_root_files(global: &GlobalSourceData, options: &PipelineOptions) -> Vec<Utf8PathBuf> {
    let mut seen_names: FxHashMap<&str, u32> = FxHashMap::default();
    let mut keyed: Vec<(String, &Utf8PathBuf, bool)> = Vec::new();
    for (_, mapping) in component_ids(global, options) {
        let count = seen_names.entry(mapping.component_name.as_str()).or_insert(0);
        *count += 1;
        let key = match *count {
            1 => mapping.component_name.clone(),
            _ => format!("{} ({})", mapping.component_name, mapping.file_path),
        };
        keyed.push((key, &mapping.file_path, !mapping.exports.is_empty()));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let mut seen: rustc_hash::FxHashSet<&Utf8PathBuf> = rustc_hash::FxHashSet::default();
    keyed
        .into_iter()
        .filter(|(_, file, exported)| *exported && seen.insert(file))
        .map(|(_, file, _)| file.clone())
        .collect()
}

/// [`component_ids`] with each mapping's position in `global.component_mappings` instead of the mapping.
fn ordered_ids(global: &GlobalSourceData, options: &PipelineOptions) -> Vec<(ComponentId, usize)> {
    let mut ordinals: FxHashMap<(&Utf8Path, &str), u32> = FxHashMap::default();
    let mut ids: Vec<(ComponentId, usize)> = global
        .component_mappings
        .iter()
        .enumerate()
        .filter(|(_, m)| !should_skip(&m.component_name, &options.exclude_prefixes))
        .map(|(index, m)| {
            let ordinal = ordinals.entry((m.file_path.as_path(), m.component_name.as_str())).or_insert(0);
            let id = ComponentId { file: m.file_path.clone(), name: m.component_name.clone(), ordinal: *ordinal };
            *ordinal += 1;
            (id, index)
        })
        .collect();
    let span = |index: &usize| global.component_mappings.get(*index).map(|m| m.span_start);
    ids.sort_by(|(a, ia), (b, ib)| (&a.file, span(ia), a.ordinal).cmp(&(&b.file, span(ib), b.ordinal)));
    ids
}

fn resolve_all(
    mappings: &[(ComponentId, &ComponentMapping)],
    ctx: &ResolutionContext,
) -> FxHashMap<ComponentId, Arc<Resolved>> {
    let borrowed: Vec<&ComponentMapping> = mappings.iter().map(|(_, m)| *m).collect();
    resolve_guarded(&borrowed, ctx)
        .into_iter()
        .zip(mappings)
        .map(|((entry, diagnostics, depends_on, evidence, attributes), (id, _))| {
            (id.clone(), Arc::new(Resolved { entry, diagnostics, depends_on, shared: 0, evidence, attributes }))
        })
        .collect()
}

/// What a cold run knows once every file is discovered, parsed and merged, before any dependency is loaded or any
/// component resolved. A lazy revision stops here.
struct Indexed {
    start: Instant,
    cache: Arc<DtsCache>,
    src_files: Vec<Utf8PathBuf>,
    global: GlobalSourceData,
    head_diagnostics: Vec<Diagnostic>,
    file_diagnostics: BTreeMap<Utf8PathBuf, Vec<Diagnostic>>,
    lib_diagnostics: Vec<Diagnostic>,
    react_types: Option<Arc<NamedTypeIndex>>,
    /// Each project file's dependency demands, in file order; empty without `load_dependencies`.
    file_demands: Vec<(Utf8PathBuf, Vec<Demand>)>,
}

impl Indexed {
    fn build(options: &PipelineOptions) -> Indexed {
        let start = Instant::now();
        let mut head_diagnostics = source_dir_diagnostics(options);

        let cache = Arc::new(match options.use_cache {
            true => DtsCache::load_from_disk(Some(&options.effective_cache_dir())),
            false => DtsCache::in_memory(),
        });
        head_diagnostics.extend(cache.load_diagnostic().cloned());

        let (src_files, discover_diagnostics) = discover_files(&options.src_dirs, &options.exclude_patterns);
        head_diagnostics.extend(discover_diagnostics);

        // The whole closure body is wrapped in `contain_panic` so one file's parse panicking degrades to a per-file
        // diagnostic instead of poisoning the `.collect()` and crashing the whole extraction run.
        // TypeScript's lib files and `@types/react` are the same files whatever the project, and cost 10-12 ms to parse on
        // a cold cache: parse them alongside the project's files instead of after them.
        let (ambient, parsed): (AmbientDts, Vec<(Utf8PathBuf, SourceData, Option<Diagnostic>)>) = rayon::join(
            || AmbientDts::load(options, &cache),
            || {
                src_files
                    .par_iter()
                    .map(|path| {
                        let label = format!("parse:{path}");
                        crate::panic_guard::contain_panic(&label, || {
                            #[cfg(test)]
                            if path.file_name() == Some(super::PARSE_PANIC_TEST_SENTINEL) {
                                panic!("simulated parse-phase panic (test-only sentinel)");
                            }
                            let (data, io_diag) = parse_source_file(path, &cache);
                            (path.clone(), data, io_diag)
                        })
                        .unwrap_or_else(|diag| (path.clone(), SourceData::default(), Some(diag)))
                    })
                    .collect()
            },
        );

        let mut global = GlobalSourceData::default();
        let mut file_diagnostics: BTreeMap<Utf8PathBuf, Vec<Diagnostic>> = BTreeMap::new();
        let mut file_demands = Vec::new();
        for (path, mut data, io_diag) in parsed {
            if options.load_dependencies {
                file_demands.push((path.clone(), dependency_types::project_demands(&path, &data)));
            }
            let mut diags: Vec<Diagnostic> = io_diag.into_iter().collect();
            diags.append(&mut data.diagnostics);
            if !diags.is_empty() {
                file_diagnostics.insert(path.clone(), diags);
            }
            global.merge(&path, data);
        }

        let mut lib_diagnostics = Vec::new();
        // Full HTML attribute mode needs @types/react's real interfaces merged before resolution, so the resolver can
        // look them up like any other interface instead of only recording an InheritedLayer.
        let mut react_types = None;
        match (ambient.react, options.html_attributes) {
            (ReactDts::Found(found), HtmlAttributeMode::Full) => {
                let (path, parsed) = *found;
                merge_parsed_dts_file(&path, parsed, &mut global, &mut lib_diagnostics);
            }
            (ReactDts::Found(found), _) => {
                let (path, parsed) = *found;
                react_types = Some(curated_react_types(&path, parsed, &mut lib_diagnostics));
            }
            (ReactDts::Missing | ReactDts::NotWanted, _) => {}
        }
        // Ambient globals (Date, Element, ...) live in TS's lib files and are never imported, so merge them in every
        // mode. An install missing a lib file (TS 7 without its platform package) is reported here.
        lib_diagnostics.extend(ambient.libs_diagnostic);
        for (lib_path, parsed) in ambient.libs {
            merge_parsed_dts_file(&lib_path, parsed, &mut global, &mut lib_diagnostics);
        }

        Indexed {
            start,
            cache,
            src_files,
            global,
            head_diagnostics,
            file_diagnostics,
            lib_diagnostics,
            react_types,
            file_demands,
        }
    }
}

/// One file's change applied to a copy of a revision's parsed state.
struct Applied<'c> {
    global: GlobalSourceData,
    named_types: NamedTypeIndex,
    file_diagnostics: BTreeMap<Utf8PathBuf, Vec<Diagnostic>>,
    files: FxHashSet<Utf8PathBuf>,
    dependencies: Option<Arc<DependencyLayer>>,
    change: Change<'c>,
    /// The changed file's dependency demands after the change; empty when it was deleted or demands are not loaded.
    demands: Vec<Demand>,
    /// Every project file's demands after the change, in an eager revision.
    live: Arc<LiveDemands>,
}

impl Revision {
    /// This revision's parsed state with `changed` re-read: re-parsed, created or deleted. With `extend_dependencies`,
    /// names the file newly references are loaded now; a lazy revision loads them when a component needs them.
    fn apply_change<'c>(
        &self,
        options: &PipelineOptions,
        changed: &'c Utf8Path,
        extend_dependencies: bool,
    ) -> Applied<'c> {
        let mut global = (*self.global).clone();
        let mut named_types = (*self.named_types).clone();
        let mut file_diagnostics = self.file_diagnostics.clone();
        let mut files = (*self.files).clone();
        let mut dependencies = self.dependencies.clone();
        let mut demands = Vec::new();
        let mut bare_names: FxHashSet<String> = bare_names_declared(changed, &self.global.enums).into_iter().collect();
        bare_names.extend(bare_names_declared(changed, &self.global.const_arrays));
        let mut react_namespace = named_types.declares_react_namespace(changed);
        global.remove_file(changed);
        named_types.remove_file(changed);
        file_diagnostics.remove(changed);

        let read = match std::fs::read_to_string(changed) {
            Ok(source) => Some((source, None)),
            // Deleted: its declarations and diagnostics leave with it.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            // Unreadable (permissions, invalid UTF-8): declares nothing, exactly as in a cold run.
            Err(e) => Some((String::new(), Some(Diagnostic::io_read_error(changed, &e)))),
        };
        let created = match read {
            None => {
                files.remove(changed);
                false
            }
            Some((source, io_diag)) => {
                // As in a cold run, a parse that panics leaves the file declaring nothing, with a diagnostic.
                let parsed = crate::panic_guard::contain_panic(&format!("parse:{changed}"), || {
                    #[cfg(test)]
                    if changed.file_name() == Some(super::PARSE_PANIC_TEST_SENTINEL) {
                        panic!("simulated parse-phase panic (test-only sentinel)");
                    }
                    crate::extractor::parse_file(changed, &source)
                });
                let (mut data, panic) = match parsed {
                    Ok(data) => (data, None),
                    Err(diagnostic) => (SourceData::default(), Some(diagnostic)),
                };
                let mut diags: Vec<Diagnostic> = io_diag.into_iter().chain(panic).collect();
                diags.append(&mut data.diagnostics);
                if !diags.is_empty() {
                    file_diagnostics.insert(changed.to_owned(), diags);
                }
                bare_names.extend(bare_names_declared(changed, &data.enums));
                bare_names.extend(bare_names_declared(changed, &data.const_arrays));
                if options.load_dependencies {
                    demands = dependency_types::project_demands(changed, &data);
                }
                named_types.merge_file(&data);
                react_namespace |= named_types.declares_react_namespace(changed);
                global.merge(changed, data);
                files.insert(changed.to_owned())
            }
        };
        // Every change, an edit or a deletion, makes every walk past a file that could not be read due, whichever file
        // it was: each is followed again, as a lazy session follows it on its next request. Only names no earlier
        // revision loaded cost a load; the new layer keeps everything the old one had. A deleted file demands nothing.
        let mut live = self.demands.clone();
        // Most edits leave a file's imports as they were: then the revisions share one map, nothing copied.
        let unchanged = self.demands.get(changed).map_or(demands.is_empty(), |old| **old == *demands);
        if extend_dependencies && !unchanged {
            let map = Arc::make_mut(&mut live);
            match demands.is_empty() {
                true => drop(map.remove(changed)),
                false => drop(map.insert(changed.to_owned(), Arc::from(demands.as_slice()))),
            }
        }
        if let (true, Some(layer)) = (extend_dependencies, &self.dependencies) {
            let mut missing = layer.missing(&demands);
            // Only a walk some project file still demands is followed again, under that file's demand (the loader
            // keeps one per directory, recorded under whichever file made it first, which may have dropped it); the
            // walk of a demand no file makes any more ends, as a fresh run would never follow it.
            missing.extend(live_due_walks(layer, &live));
            missing.sort();
            missing.dedup();
            if !missing.is_empty() {
                let extended = dependency_types::load(missing, options, Some(layer));
                // What the load added that declares into React (a retry that read an augmentation) can change every
                // answer that reads React's augmentations, whichever file it was.
                react_namespace |= extended.changes_react_declarations(layer);
                dependencies = Some(Arc::new(extended));
            }
        }
        if let (true, Some(new)) = (extend_dependencies, &dependencies) {
            named_types.fallback = Some(new.named_types.clone());
        }
        Applied {
            global,
            named_types,
            file_diagnostics,
            files,
            dependencies,
            change: Change { file: changed, created, bare_names, react_namespace },
            demands,
            live,
        }
    }
}

impl Revision {
    /// Discover, parse, merge, resolve and assemble every source file.
    pub(crate) fn cold(options: &PipelineOptions, id: u64) -> Revision {
        let mut revision = Revision::resolve_cold(options, id, None);
        revision.tsconfig_files = Arc::new(super::watch::resolved_tsconfig_files(options).into_iter().collect());
        let (output, keys) = revision.assemble(options, |id| {
            revision.resolved.get(id).map(|r| (r.answer(&revision.sites), r.diagnostics.clone()))
        });
        revision.output = Arc::new(output);
        revision.keys = keys;
        revision
    }

    /// The output of a cold run that is never updated, so each entry moves into it instead of being copied.
    pub(crate) fn cold_output(options: &PipelineOptions) -> ExtractionOutput {
        Revision::cold_output_early(options, None)
    }

    /// [`Revision::cold_output`], handing `on_roots` the checker program's root files as the parse has them, as soon as
    /// the project is parsed and merged and before the rest of the pass ([`predicted_root_files`]).
    pub(crate) fn cold_output_early(
        options: &PipelineOptions,
        on_roots: Option<Box<dyn FnOnce(Vec<Utf8PathBuf>) + '_>>,
    ) -> ExtractionOutput {
        let mut revision = Revision::resolve_cold(options, 0, on_roots);
        let mut resolved = std::mem::take(&mut revision.resolved);
        let sites = revision.sites.clone();
        let (output, _) = revision.assemble(options, |id| resolved.remove(id).map(|r| Resolved::into_parts(r, &sites)));
        free_in_background(revision);
        output
    }

    /// Everything [`Revision::cold`] does except assembling the output.
    fn resolve_cold(
        options: &PipelineOptions,
        id: u64,
        on_roots: Option<Box<dyn FnOnce(Vec<Utf8PathBuf>) + '_>>,
    ) -> Revision {
        let Indexed {
            start,
            cache,
            src_files,
            global,
            head_diagnostics,
            file_diagnostics,
            mut lib_diagnostics,
            react_types,
            file_demands,
        } = Indexed::build(options);
        if let Some(on_roots) = on_roots {
            on_roots(predicted_root_files(&global, options));
        }
        let live: LiveDemands = match options.load_dependencies {
            true => file_demands
                .iter()
                .filter(|(_, demands)| !demands.is_empty())
                .map(|(file, demands)| (file.clone(), Arc::from(demands.as_slice())))
                .collect(),
            false => LiveDemands::default(),
        };
        let demands: Vec<Demand> = file_demands.into_iter().flat_map(|(_, demands)| demands).collect();

        let dependencies = options.load_dependencies.then(|| Arc::new(dependency_types::load(demands, options, None)));
        let global = Arc::new(global);
        let mut named_types = NamedTypeIndex::build(&global);
        named_types.fallback = dependencies.as_ref().map(|layer| layer.named_types.clone());
        let named_types = Arc::new(named_types);
        let ambient_global_files = crate::resolver::compute_ambient_global_files(options);
        let ctx = ResolutionContext::new_with_cached_ambient_global_files(
            global.clone(),
            options,
            ambient_global_files.clone(),
            named_types.clone(),
        )
        .with_dependencies(dependencies.clone())
        .with_react_types(react_types.clone());
        lib_diagnostics.extend(ctx.tsconfig_diagnostics.clone());
        let resolved = resolve_all(&component_ids(&global, options), &ctx);
        let sites = relevance_inputs::project_sites(&ctx);
        // Every component is resolved, so the memos are garbage: free them beside output assembly. A failed spawn
        // drops the context on this thread instead.
        drop(std::thread::Builder::new().name("caliper-drop".into()).spawn(move || drop(ctx)));
        let files = Arc::new(src_files.into_iter().collect());

        let (dts_files_parsed, dts_cache_hits) = cache.counts();
        // Arc::try_unwrap succeeds because all rayon workers have finished.
        let tail_diagnostics: Vec<Diagnostic> = match Arc::try_unwrap(cache) {
            Ok(c) => c.save_to_disk(),
            Err(arc) => arc.save_to_disk(),
        }
        .into_iter()
        .collect();

        Revision {
            id,
            global,
            named_types,
            dependencies,
            react_types,
            ambient_global_files,
            head_diagnostics,
            file_diagnostics,
            lib_diagnostics,
            tail_diagnostics,
            resolved,
            sites,
            demands: Arc::new(live),
            files,
            tsconfig_files: Arc::default(),
            dts_files_parsed,
            dts_cache_hits,
            duration_ms: start.elapsed().as_millis() as u64,
            output: Arc::new(empty_output()),
            keys: FxHashMap::default(),
            lazy: None,
        }
    }

    /// The revision after `changed` was edited, created or deleted, and the delta from this one. `None` when the path
    /// is not a source file of this project (outside every source directory, excluded, or not TypeScript).
    pub(crate) fn next(&self, options: &PipelineOptions, changed: &Utf8Path) -> Option<(Revision, IncrementalUpdate)> {
        if self.lazy.is_some() {
            return self.next_lazy(options, changed);
        }
        if !is_source_file(changed, &options.src_dirs, &options.exclude_patterns, self.source_files()) {
            return None;
        }
        let start = Instant::now();

        let Applied { global, named_types, file_diagnostics, files, dependencies, change, live, .. } =
            self.apply_change(options, changed, true);

        let global = Arc::new(global);
        let named_types = Arc::new(named_types);
        let ids = component_ids(&global, options);
        // A layer this edit extended followed again the walks that could not read a file: an answer read through one
        // may differ though the edit did not touch it, so it is resolved again (the old layer's ledger names them).
        let unread = match (&self.dependencies, &dependencies) {
            (Some(old), Some(new)) if !Arc::ptr_eq(old, new) => old.chain_unread_walks(),
            _ => Arc::default(),
        };
        let (stale, kept): (Vec<_>, Vec<_>) = ids.into_iter().partition(|(id, _)| match self.resolved.get(id) {
            None => true,
            Some(previous) => {
                id.file == changed
                    || previous.affected_by(&change)
                    || (!unread.is_empty()
                        && previous
                            .depends_on
                            .files
                            .iter()
                            .any(|file| unread.touches(std::borrow::Borrow::borrow(file))))
            }
        });
        let ctx = ResolutionContext::new_with_cached_ambient_global_files(
            global.clone(),
            options,
            self.ambient_global_files.clone(),
            named_types.clone(),
        )
        .with_dependencies(dependencies.clone())
        .with_react_types(self.react_types.clone());
        let fresh = resolve_all(&stale, &ctx);
        // Call sites are counted again for every revision: an edit to any consumer can change them.
        let sites = relevance_inputs::project_sites(&ctx);
        let mut resolved: FxHashMap<ComponentId, Arc<Resolved>> =
            kept.into_iter().filter_map(|(id, _)| self.resolved.get(&id).map(|r| (id, r.clone()))).collect();
        let fresh_ids: Vec<ComponentId> = fresh.keys().cloned().collect();
        resolved.extend(fresh);

        let mut next = Revision {
            id: self.id + 1,
            global,
            named_types,
            dependencies,
            react_types: self.react_types.clone(),
            ambient_global_files: self.ambient_global_files.clone(),
            head_diagnostics: self.head_diagnostics.clone(),
            file_diagnostics,
            lib_diagnostics: self.lib_diagnostics.clone(),
            tail_diagnostics: self.tail_diagnostics.clone(),
            resolved,
            sites,
            demands: live,
            files: Arc::new(files),
            tsconfig_files: self.tsconfig_files.clone(),
            dts_files_parsed: self.dts_files_parsed,
            dts_cache_hits: self.dts_cache_hits,
            duration_ms: self.duration_ms,
            output: Arc::new(empty_output()),
            keys: FxHashMap::default(),
            lazy: None,
        };
        let (output, keys) =
            next.assemble(options, |id| next.resolved.get(id).map(|r| (r.answer(&next.sites), r.diagnostics.clone())));
        next.output = Arc::new(output);
        next.keys = keys;

        // Updated: every key whose component this revision re-resolved, every kept component whose key moved (a
        // same-named component elsewhere appeared or disappeared, so the bare and disambiguated keys swapped), and every
        // kept component whose layers' `used` lists the revision's call sites changed.
        let fresh: FxHashSet<&ComponentId> = fresh_ids.iter().collect();
        let mut updated_keys: Vec<&String> = next
            .keys
            .iter()
            .filter(|(id, key)| {
                fresh.contains(id)
                    || self.keys.get(*id) != Some(*key)
                    || layers_differ(self.output.components.get(*key), next.output.components.get(*key))
            })
            .map(|(_, key)| key)
            .collect();
        updated_keys.sort();
        updated_keys.dedup();
        let updated_components: Vec<(String, ComponentEntry)> = updated_keys
            .into_iter()
            .filter_map(|key| Some((key.clone(), next.output.components.get(key)?.clone())))
            .collect();
        let removed_keys: Vec<String> =
            self.output.components.keys().filter(|key| !next.output.components.contains_key(*key)).cloned().collect();
        let mut affected_files: Vec<Utf8PathBuf> = fresh_ids.iter().map(|id| id.file.clone()).collect();
        affected_files.sort();
        affected_files.dedup();
        let before: FxHashSet<&Diagnostic> = self.output.diagnostics.iter().collect();
        let after: FxHashSet<&Diagnostic> = next.output.diagnostics.iter().collect();
        let diagnostics: Vec<Diagnostic> =
            next.output.diagnostics.iter().filter(|d| !before.contains(d)).cloned().collect();
        let removed_diagnostics: Vec<Diagnostic> =
            self.output.diagnostics.iter().filter(|d| !after.contains(d)).cloned().collect();
        let (updated_enums, removed_enums) = enum_delta(&self.output.enums, &next.output.enums);
        let update = IncrementalUpdate {
            revision: next.id,
            updated_components: updated_components.iter().map(|(_, entry)| entry.clone()).collect(),
            updated_keys: updated_components.into_iter().map(|(key, _)| key).collect(),
            removed_keys,
            updated_enums,
            removed_enums,
            affected_files,
            diagnostics,
            removed_diagnostics,
            duration_ms: start.elapsed().as_millis() as u64,
        };
        Some((next, update))
    }

    /// The revision after a change that can alter how every import resolves (a tsconfig, `package.json` or lockfile),
    /// rebuilt from scratch, and the delta from this one: every component whose entry differs, every key that went
    /// away, every diagnostic added or dropped.
    pub(crate) fn rebuilt(&self, options: &PipelineOptions) -> (Revision, IncrementalUpdate) {
        if let Some(rebuilt) = self.rebuilt_lazy(options) {
            return rebuilt;
        }
        let start = Instant::now();
        let next = Revision::cold(options, self.id + 1);
        let update = output_delta(&self.output, &next.output, next.id, start);
        (next, update)
    }

    /// The keys of the components whose checker answer an edit to `file` can change: those declared in it, in a file
    /// whose structural resolution read it, or in a file that imports it, through any chain of relative imports and
    /// re-exports (a type import and a `typeof` of a value count: the checker follows both, the structural pass may
    /// not). An import by a bare or aliased specifier is not followed.
    pub(crate) fn components_reaching(&self, file: &Utf8Path) -> Vec<String> {
        let mut importers: FxHashMap<Utf8PathBuf, Vec<&Utf8Path>> = FxHashMap::default();
        let specifiers = self.global.import_map.iter().flat_map(|(from, bindings)| {
            bindings.iter().map(move |binding| (from.as_path(), binding.specifier.as_str()))
        });
        let re_exports = self.global.re_export_map.iter().flat_map(|(from, exports)| {
            exports.iter().filter_map(move |export| match export {
                LexedExport::ReExportNamed { source_specifier, .. }
                | LexedExport::ReExportAll { source_specifier, .. }
                | LexedExport::ReExportNamespace { source_specifier, .. } => {
                    Some((from.as_path(), source_specifier.as_str()))
                }
                _ => None,
            })
        });
        for (from, specifier) in specifiers.chain(re_exports) {
            if let Some(target) = relative_target(from, specifier, &self.files) {
                importers.entry(target).or_default().push(from);
            }
        }
        let mut reaching: FxHashSet<Utf8PathBuf> = FxHashSet::default();
        let mut queue: Vec<Utf8PathBuf> = vec![file.to_owned()];
        queue.extend(
            self.resolved
                .iter()
                .filter(|(_, resolved)| resolved.depends_on.files.contains(file.as_str()))
                .map(|(id, _)| id.file.clone()),
        );
        while let Some(next) = queue.pop() {
            if !reaching.insert(next.clone()) {
                continue;
            }
            queue.extend(importers.get(&next).into_iter().flatten().map(|from| (*from).to_owned()));
        }
        self.output
            .components
            .iter()
            .filter(|(_, entry)| reaching.contains(&entry.file_path))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// The project's source files this revision parsed.
    pub(crate) fn source_files(&self) -> &FxHashSet<Utf8PathBuf> {
        &self.files
    }

    /// Build the public output from the revision, and the key each component was published under: components keyed
    /// with the same disambiguation rule everywhere, plugin hooks applied, diagnostics in a stable order, public
    /// enums. `take` yields a component's resolved entry and diagnostics, copied or moved out.
    fn assemble(
        &self,
        options: &PipelineOptions,
        mut take: impl FnMut(&ComponentId) -> Option<(ComponentEntry, ResolvedDiagnostics)>,
    ) -> (ExtractionOutput, FxHashMap<ComponentId, String>) {
        let mut diagnostics = DiagnosticSet::default();
        diagnostics.extend(self.head_diagnostics.iter().cloned(), None);
        for diags in self.file_diagnostics.values() {
            diagnostics.extend(diags.iter().cloned(), None);
        }
        diagnostics.extend(self.lib_diagnostics.iter().cloned(), None);
        if let Some(layer) = &self.dependencies {
            // A failed read is reported while a walk some project file makes now reaches it.
            diagnostics.extend(
                layer.panic_diagnostics_reached(self.demands.values().flat_map(|demands| demands.iter())),
                None,
            );
        }

        let mut components = BTreeMap::new();
        let mut keys = FxHashMap::default();
        let mut seen_names: FxHashMap<String, u32> = FxHashMap::default();
        for (id, _) in component_ids(&self.global, options) {
            let Some((entry, resolved_diagnostics)) = take(&id) else { continue };
            // An alias of an imported component whose package isn't loaded, or a call whose result is no component,
            // has nothing to document.
            if matches!(entry.detected_by, DetectionRule::ImportedMemberAlias | DetectionRule::FactoryResult)
                && entry.props.is_empty()
                && entry.inheritance.is_empty()
            {
                continue;
            }
            let base_name = entry.display_name.clone();
            let count = seen_names.entry(base_name.clone()).or_insert(0);
            *count += 1;
            // The first occurrence of a name keeps it bare; later ones take their file path, which is unique per file.
            let key = if *count == 1 { base_name } else { format!("{} ({})", base_name, entry.file_path) };
            let new_file_path = entry.file_path.clone();
            if let Some(previous) = components.insert(key.clone(), entry) {
                diagnostics.add(
                    Diagnostic::new(
                        DiagnosticSeverity::Warning,
                        DiagnosticCode::ComponentKeyCollision,
                        format!(
                            "Duplicate component key '{key}' — colliding file paths: previously '{}', now '{}'",
                            previous.file_path, new_file_path
                        ),
                    )
                    .with_file(new_file_path.to_string())
                    .with_help(
                        "Two resolved components produced the same display name and disambiguation key — only the \
                         later one is kept in the output. Check for overlapping src_dirs or a genuine duplicate \
                         declaration.",
                    ),
                    None,
                );
            }
            diagnostics.extend(resolved_diagnostics.own, Some(&key));
            for chunk in &resolved_diagnostics.shared {
                diagnostics.extend_shared(chunk, &key);
            }
            keys.insert(id, key);
        }

        let (enums, enum_diagnostics) = collect_public_enums(&self.global);
        diagnostics.extend(enum_diagnostics, None);
        diagnostics.extend(self.tail_diagnostics.iter().cloned(), None);

        let components_extracted = components.len() as u32;
        let output = ExtractionOutput {
            components,
            enums,
            diagnostics: diagnostics.finish(),
            stats: ExtractionStats {
                components_extracted,
                files_parsed: self.files.len() as u32,
                dts_files_parsed: self.dts_files_parsed,
                dts_cache_hits: self.dts_cache_hits,
                duration_ms: self.duration_ms,
                ..Default::default()
            },
        };
        (output, keys)
    }
}

/// The delta that takes a client holding `previous` to `next`, published as `revision`: every component whose entry
/// differs, every key that went away, every diagnostic added or dropped. Revisions built one change at a time report
/// their own delta from `next`; this one is for a rebuild or several changes applied together.
pub(crate) fn output_delta(
    previous: &ExtractionOutput,
    next: &ExtractionOutput,
    revision: u64,
    start: Instant,
) -> IncrementalUpdate {
    let updated: Vec<(&String, &ComponentEntry)> =
        next.components.iter().filter(|(key, entry)| previous.components.get(*key) != Some(*entry)).collect();
    let removed_keys: Vec<String> =
        previous.components.keys().filter(|key| !next.components.contains_key(*key)).cloned().collect();
    let mut affected_files: Vec<Utf8PathBuf> = updated.iter().map(|(_, entry)| entry.file_path.clone()).collect();
    affected_files.sort();
    affected_files.dedup();
    let before: FxHashSet<&Diagnostic> = previous.diagnostics.iter().collect();
    let after: FxHashSet<&Diagnostic> = next.diagnostics.iter().collect();
    let (updated_enums, removed_enums) = enum_delta(&previous.enums, &next.enums);
    IncrementalUpdate {
        revision,
        updated_components: updated.iter().map(|(_, entry)| (*entry).clone()).collect(),
        updated_keys: updated.iter().map(|(key, _)| (*key).clone()).collect(),
        removed_keys,
        updated_enums,
        removed_enums,
        affected_files,
        diagnostics: next.diagnostics.iter().filter(|d| !before.contains(d)).cloned().collect(),
        removed_diagnostics: previous.diagnostics.iter().filter(|d| !after.contains(d)).cloned().collect(),
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

/// Public enums added or changed between `previous` and `next`, and bare names removed.
fn enum_delta(
    previous: &BTreeMap<String, Vec<EnumEntry>>,
    next: &BTreeMap<String, Vec<EnumEntry>>,
) -> (BTreeMap<String, Vec<EnumEntry>>, Vec<String>) {
    let updated = next
        .iter()
        .filter(|(name, entries)| previous.get(*name) != Some(*entries))
        .map(|(name, entries)| (name.clone(), entries.clone()))
        .collect();
    let removed = previous.keys().filter(|name| !next.contains_key(*name)).cloned().collect();
    (updated, removed)
}

/// Diagnostics merged by identity: an identical diagnostic reported while resolving many components is kept once,
/// listing those components in `affects`.
#[derive(Default)]
struct DiagnosticSet {
    index: FxHashMap<Diagnostic, usize>,
    items: Vec<Diagnostic>,
    /// Where each shared chunk's diagnostics are in `items`, so a chunk many components share is hashed once.
    chunks: FxHashMap<*const Diagnostic, Vec<usize>>,
}

impl DiagnosticSet {
    fn add(&mut self, diagnostic: Diagnostic, component: Option<&str>) {
        let at = match self.index.get(&diagnostic) {
            Some(&at) => at,
            None => {
                self.index.insert(diagnostic.clone(), self.items.len());
                self.items.push(diagnostic);
                self.items.len() - 1
            }
        };
        if let Some(key) = component {
            self.items[at].affects.push(key.to_owned());
        }
    }

    fn extend_shared(&mut self, chunk: &Arc<[Diagnostic]>, component: &str) {
        let at = match self.chunks.get(&chunk.as_ptr()) {
            Some(at) => at.clone(),
            None => {
                let at: Vec<usize> = chunk
                    .iter()
                    .map(|diagnostic| match self.index.get(diagnostic) {
                        Some(&at) => at,
                        None => {
                            self.index.insert(diagnostic.clone(), self.items.len());
                            self.items.push(diagnostic.clone());
                            self.items.len() - 1
                        }
                    })
                    .collect();
                self.chunks.insert(chunk.as_ptr(), at.clone());
                at
            }
        };
        for at in at {
            self.items[at].affects.push(component.to_owned());
        }
    }

    fn extend(&mut self, diagnostics: impl IntoIterator<Item = Diagnostic>, component: Option<&str>) {
        for diagnostic in diagnostics {
            self.add(diagnostic, component);
        }
    }

    /// The diagnostics by file, position and message; run-wide ones (no file) first.
    fn finish(self) -> Vec<Diagnostic> {
        let mut items = self.items;
        // Chakra with dependencies lists hundreds of thousands of component keys across its diagnostics.
        items.par_iter_mut().for_each(|diagnostic| {
            diagnostic.affects.sort_unstable();
            diagnostic.affects.dedup();
        });
        // Severity by explicit rank, worst first, and code by name: neither enum's declaration order is an ordering.
        items.sort_by(|a, b| {
            (&a.file, a.line, a.column, &a.message)
                .cmp(&(&b.file, b.line, b.column, &b.message))
                .then_with(|| severity_rank(&b.severity).cmp(&severity_rank(&a.severity)))
                .then_with(|| format!("{:?}", a.code).cmp(&format!("{:?}", b.code)))
                .then_with(|| a.help.cmp(&b.help))
        });
        items
    }
}

/// Read and parse one source file, through the parse cache for `.d.ts`.
fn parse_source_file(path: &Utf8Path, cache: &DtsCache) -> (SourceData, Option<Diagnostic>) {
    let is_dts = path.as_str().ends_with(".d.ts");
    let (source, io_diag) = match std::fs::read_to_string(path) {
        Ok(s) => (s, None),
        Err(e) => (String::new(), Some(Diagnostic::io_read_error(path, &e))),
    };
    if is_dts && let Some(cached) = cache.get(path, &source) {
        return (cached, io_diag);
    }
    let data = crate::extractor::parse_file(path, &source);
    if is_dts {
        cache.insert(path, &source, data.clone());
    }
    (data, io_diag)
}

/// A typo'd `--src` (or a stale config `srcDirs`) must not silently produce an empty-but-valid-looking result.
fn source_dir_diagnostics(options: &PipelineOptions) -> Vec<Diagnostic> {
    let missing: Vec<&Utf8PathBuf> = options.src_dirs.iter().filter(|dir| !dir.as_std_path().is_dir()).collect();
    let help = "Check --src (or docgen.config.ts srcDirs) for a typo'd or stale path.";
    if options.src_dirs.is_empty() {
        return vec![
            Diagnostic::new(
                DiagnosticSeverity::Error,
                DiagnosticCode::IoError,
                "No source directories configured — src_dirs is empty",
            )
            .with_help("Set --src (or docgen.config.ts srcDirs) to at least one directory to scan."),
        ];
    }
    if missing.len() == options.src_dirs.len() {
        let mut diag = Diagnostic::new(
            DiagnosticSeverity::Error,
            DiagnosticCode::IoError,
            format!(
                "None of the configured source directories exist: {}",
                options.src_dirs.iter().map(|dir| dir.as_str()).collect::<Vec<_>>().join(", ")
            ),
        )
        .with_help(help);
        if let Some(first) = options.src_dirs.first() {
            diag = diag.with_file(first.to_string());
        }
        return vec![diag];
    }
    missing
        .into_iter()
        .map(|dir| {
            Diagnostic::new(
                DiagnosticSeverity::Warning,
                DiagnosticCode::IoError,
                format!("Source directory does not exist: {dir}"),
            )
            .with_file(dir.to_string())
            .with_help(help)
        })
        .collect()
}

pub(crate) fn empty_output() -> ExtractionOutput {
    ExtractionOutput {
        components: BTreeMap::new(),
        enums: BTreeMap::new(),
        diagnostics: Vec::new(),
        stats: ExtractionStats::default(),
    }
}

/// The project file a relative import specifier written in `from` names: the path as written, or with a TypeScript
/// extension or `index` file where a JavaScript one is written or none at all.
fn relative_target(from: &Utf8Path, specifier: &str, files: &FxHashSet<Utf8PathBuf>) -> Option<Utf8PathBuf> {
    if !specifier.starts_with('.') {
        return None;
    }
    let mut base = from.parent()?.to_owned();
    for part in specifier.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                base.pop();
            }
            part => base.push(part),
        }
    }
    let written = base.as_str();
    let stem =
        ["js", "jsx", "mjs", "cjs"].iter().find_map(|ext| written.strip_suffix(&format!(".{ext}"))).unwrap_or(written);
    let extensions = ["ts", "tsx", "mts", "cts", "d.ts", "js", "jsx"];
    std::iter::once(base.clone())
        .chain(extensions.iter().map(|ext| Utf8PathBuf::from(format!("{stem}.{ext}"))))
        .chain(extensions.iter().map(|ext| base.join(format!("index.{ext}"))))
        .find(|candidate| files.contains(candidate))
}

#[cfg(test)]
mod live_demand_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// An eager edit that leaves the file's imports as they were shares the live-demand map with the revision
    /// before it, over 1000 importing files: nothing is copied. An edit that changes them gets a map of its own.
    #[test]
    fn an_edit_with_unchanged_imports_copies_no_live_demand() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
        let kit = root.join("node_modules/kit");
        std::fs::create_dir_all(&kit).unwrap();
        std::fs::write(kit.join("package.json"), r#"{ "name": "kit", "version": "1.0.0", "types": "index.d.ts" }"#)
            .unwrap();
        std::fs::write(kit.join("index.d.ts"), "export interface KitProps { kit: string }\n").unwrap();
        let source = |n: usize, extra: &str| {
            format!(
                "import type {{ KitProps }} from 'kit';\ninterface C{n}Props extends KitProps {{ own: string{extra} }}\n\
                 export function C{n}(props: C{n}Props) {{ return null; }}\n"
            )
        };
        for n in 0..1000 {
            let file = root.join(format!("src/c{n}/C{n}.tsx"));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, source(n, "")).unwrap();
        }
        let options =
            PipelineOptions { src_dirs: vec![root.join("src")], load_dependencies: true, ..Default::default() };
        let first = Revision::cold(&options, 0);
        assert_eq!(first.demands.len(), 1000);
        let edited = root.join("src/c0/C0.tsx");
        std::fs::write(&edited, source(0, "; more: string")).unwrap();
        let (second, _) = first.next(&options, &edited).unwrap();
        assert!(Arc::ptr_eq(&first.demands, &second.demands), "unchanged imports: the map is shared");
        std::fs::write(&edited, "export function C0(props: { own: string }) { return null; }\n").unwrap();
        let (third, _) = second.next(&options, &edited).unwrap();
        assert!(!Arc::ptr_eq(&second.demands, &third.demands), "changed imports: a map of its own");
        assert_eq!(third.demands.len(), 999);
    }
}
