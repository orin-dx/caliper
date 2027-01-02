//! Demand-driven revisions (ADR 0016).
//!
//! A lazy revision parses and indexes every file, as a cold one does, and stops: no component is resolved.
//! `Revision::lazy_component` resolves one component when asked and memoizes the result. The memo follows the same
//! dependency tracking watch mode uses (`Resolved::affected_by`), so an edit drops exactly the entries it can change.

use dashmap::DashMap;
use rustc_hash::FxBuildHasher;

use super::*;

/// What a session answers for one key: the component as a batch run publishes it, and the diagnostics that run attaches
/// to that key.
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentAnswer {
    /// The component's output key: its bare name, or `Name (file)` when two components share the name.
    pub key: String,
    /// The component's entry, the same one a batch run publishes under `key`.
    pub entry: ComponentEntry,
    /// This component's diagnostics only, each with `affects` set to `[key]`.
    pub diagnostics: Vec<Diagnostic>,
    /// How the checker's props were merged in, when the checker resolved the component; `None` for a structural answer.
    pub checked: Option<Checked>,
}

/// How a component the TypeScript checker resolved was merged with its structural answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checked {
    /// A structural prop the checker did not return still holds a part the structural pass could not read, so a
    /// structural diagnostic naming the component may be about it and is not superseded.
    pub structural_left: bool,
}

/// Where a component is declared, for a host that finds one by file and name before it asks for the props.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentLocation {
    /// The component's output key.
    pub key: String,
    /// The file that declares the component.
    pub file_path: Utf8PathBuf,
    /// The component's name as the extractor found it.
    pub display_name: String,
    /// How its module exports it ([`ComponentEntry::exports`]): what a host that finds a component by file and export
    /// reads.
    pub exports: Vec<ComponentExport>,
}

pub(super) struct Lazy {
    /// Components by name, in output order, with their position in `GlobalSourceData::component_mappings`.
    by_name: FxHashMap<String, Vec<(ComponentId, usize)>>,
    /// The answers resolved so far. An edit carries over the ones it cannot change.
    memo: DashMap<ComponentId, Arc<Resolved>, FxBuildHasher>,
    ctx: Arc<ResolutionContext>,
    /// Whether the run keeps an alias or factory result with nothing to show for the checker
    /// ([`crate::pipeline::keeps_undecided`]).
    keep_undecided: bool,
    /// How many times a component was resolved, for tests.
    #[cfg(test)]
    resolutions: std::sync::atomic::AtomicUsize,
}

impl Lazy {
    fn new(
        by_name: FxHashMap<String, Vec<(ComponentId, usize)>>,
        memo: DashMap<ComponentId, Arc<Resolved>, FxBuildHasher>,
        ctx: ResolutionContext,
        options: &PipelineOptions,
    ) -> Lazy {
        Lazy {
            by_name,
            memo,
            ctx: Arc::new(ctx),
            keep_undecided: crate::pipeline::keeps_undecided(options),
            #[cfg(test)]
            resolutions: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

fn context(
    global: &Arc<GlobalSourceData>,
    options: &PipelineOptions,
    ambient_global_files: &[Utf8PathBuf],
    named_types: &Arc<NamedTypeIndex>,
    react_types: &Option<Arc<NamedTypeIndex>>,
) -> ResolutionContext {
    ResolutionContext::new_with_cached_ambient_global_files(
        global.clone(),
        options,
        ambient_global_files.to_vec(),
        named_types.clone(),
    )
    .with_react_types(react_types.clone())
}

/// The components of `global` by name, each name's components in output order.
fn group_by_name(global: &GlobalSourceData, options: &PipelineOptions) -> FxHashMap<String, Vec<(ComponentId, usize)>> {
    let mut by_name: FxHashMap<String, Vec<(ComponentId, usize)>> = FxHashMap::default();
    for (id, index) in ordered_ids(global, options) {
        by_name.entry(id.name.clone()).or_default().push((id, index));
    }
    by_name
}

/// Names each of `ids` in a delta: its name is touched and its file affected. Every path that reports answers which
/// may differ goes through this, for the memoized and the provisional ones alike.
fn touch(ids: impl Iterator<Item = ComponentId>, touched: &mut FxHashSet<String>, affected: &mut Vec<Utf8PathBuf>) {
    for id in ids {
        touched.insert(id.name);
        affected.push(id.file);
    }
}

impl Revision {
    /// Discover, parse and merge every source file, and nothing more.
    pub(crate) fn cold_lazy(options: &PipelineOptions, id: u64) -> Revision {
        let Indexed {
            start,
            cache,
            src_files,
            global,
            head_diagnostics,
            file_diagnostics,
            mut lib_diagnostics,
            react_types,
        } = Indexed::build(options);
        let global = Arc::new(global);
        let named_types = Arc::new(NamedTypeIndex::build(&global));
        let ambient_global_files = crate::resolver::compute_ambient_global_files(options);
        let ctx = context(&global, options, &ambient_global_files, &named_types, &react_types);
        lib_diagnostics.extend(ctx.tsconfig_diagnostics.clone());
        let (dts_files_parsed, dts_cache_hits) = cache.counts();
        let tail_diagnostics: Vec<Diagnostic> = match Arc::try_unwrap(cache) {
            Ok(c) => c.save_to_disk(),
            Err(arc) => arc.save_to_disk(),
        }
        .into_iter()
        .collect();
        let lazy = Lazy::new(group_by_name(&global, options), DashMap::default(), ctx, options);
        Revision {
            id,
            global,
            named_types,
            react_types,
            ambient_global_files,
            head_diagnostics,
            file_diagnostics,
            lib_diagnostics,
            tail_diagnostics,
            resolved: FxHashMap::default(),
            sites: Arc::default(),
            files: Arc::new(src_files.into_iter().collect()),
            tsconfig_files: Arc::new(super::super::watch::resolved_tsconfig_files(options).into_iter().collect()),
            dts_files_parsed,
            dts_cache_hits,
            duration_ms: start.elapsed().as_millis() as u64,
            output: Arc::new(empty_output()),
            keys: FxHashMap::default(),
            lazy: Some(lazy),
        }
        .with_run_wide_output(options)
    }

    pub(crate) fn is_lazy(&self) -> bool {
        self.lazy.is_some()
    }

    /// The component an eager revision published under `key`, as a lazy revision answers for it.
    pub(crate) fn published_component(&self, key: &str) -> Option<ComponentAnswer> {
        let entry = self.output.components.get(key)?.clone();
        let diagnostics = self
            .output
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.affects.iter().any(|affected| affected == key))
            .map(|diagnostic| Diagnostic { affects: vec![key.to_owned()], ..diagnostic.clone() })
            .collect();
        Some(ComponentAnswer { key: key.to_owned(), entry, diagnostics, checked: None })
    }

    /// How many components this lazy revision indexed and how many it has resolved.
    pub(crate) fn lazy_counts(&self) -> Option<(usize, usize)> {
        let lazy = self.lazy.as_ref()?;
        Some((lazy.by_name.values().map(Vec::len).sum(), lazy.memo.len()))
    }

    /// The revision after `changed` was edited, created or deleted, and the keys whose answers may differ. The memo
    /// keeps every entry whose resolution did not read `changed`.
    pub(super) fn next_lazy(
        &self,
        options: &PipelineOptions,
        changed: &Utf8Path,
    ) -> Option<(Revision, IncrementalUpdate)> {
        let previous = self.lazy.as_ref()?;
        if !is_source_file(changed, &options.src_dirs, &options.exclude_patterns, self.source_files()) {
            return None;
        }
        let start = Instant::now();
        let Applied { global, named_types, file_diagnostics, files, change } = self.apply_change(changed);
        let global = Arc::new(global);
        let named_types = Arc::new(named_types);
        let by_name = group_by_name(&global, options);
        let memo: DashMap<ComponentId, Arc<Resolved>, FxBuildHasher> = DashMap::default();
        let mut touched: FxHashSet<String> = FxHashSet::default();
        let mut affected_files: Vec<Utf8PathBuf> = Vec::new();
        for entry in previous.memo.iter() {
            let (id, resolved) = (entry.key(), entry.value());
            let kept = id.file != change.file
                && !resolved.affected_by(&change)
                && by_name.get(&id.name).is_some_and(|group| group.iter().any(|(candidate, _)| candidate == id));
            if kept {
                memo.insert(id.clone(), resolved.clone());
            } else {
                touch(std::iter::once(id.clone()), &mut touched, &mut affected_files);
            }
        }
        // A name the changed file declared before or after keeps no memo, but its keys can still move.
        for groups in [&previous.by_name, &by_name] {
            for (name, group) in groups {
                if group.iter().any(|(id, _)| id.file == change.file) {
                    touched.insert(name.clone());
                }
            }
        }
        affected_files.sort();
        affected_files.dedup();

        let ctx = context(&global, options, &self.ambient_global_files, &named_types, &self.react_types);
        // A kept answer is decided again against the new call sites, so an edit to a consumer can change its `used`
        // lists without touching its resolution. The new sites are the ones the next answer reads.
        if memo.iter().any(|entry| entry.value().evidence.is_some()) {
            let before = relevance_inputs::project_sites(&previous.ctx);
            let after = relevance_inputs::project_sites(&ctx);
            for entry in memo.iter().filter(|entry| entry.value().redecided(&before, &after)) {
                touched.insert(entry.key().name.clone());
            }
        }
        let next = Revision {
            id: self.id + 1,
            global,
            named_types,
            react_types: self.react_types.clone(),
            ambient_global_files: self.ambient_global_files.clone(),
            head_diagnostics: self.head_diagnostics.clone(),
            file_diagnostics,
            lib_diagnostics: self.lib_diagnostics.clone(),
            tail_diagnostics: self.tail_diagnostics.clone(),
            resolved: FxHashMap::default(),
            sites: Arc::default(),
            files: Arc::new(files),
            tsconfig_files: self.tsconfig_files.clone(),
            dts_files_parsed: self.dts_files_parsed,
            dts_cache_hits: self.dts_cache_hits,
            duration_ms: self.duration_ms,
            output: Arc::new(empty_output()),
            keys: FxHashMap::default(),
            lazy: Some(Lazy::new(by_name, memo, ctx, options)),
        }
        .with_run_wide_output(options);
        let update = self.lazy_delta(&next, &touched, affected_files, start);
        Some((next, update))
    }

    /// The revision with the output a lazy revision can give without resolving anything: the diagnostics that belong
    /// to no component (parse errors, unreadable files, library warnings) and the public enums, as a batch run reports
    /// them. A lazy revision publishes no components, so it is the batch output with those left out.
    fn with_run_wide_output(mut self, options: &PipelineOptions) -> Revision {
        self.output = Arc::new(self.assemble(options, false, |_| None).0);
        self
    }

    /// The revision after a change that can alter how every import resolves, rebuilt from scratch. Every name the
    /// previous revision had answered is reported, since any answer may differ.
    pub(super) fn rebuilt_lazy(&self, options: &PipelineOptions) -> Option<(Revision, IncrementalUpdate)> {
        let previous = self.lazy.as_ref()?;
        let start = Instant::now();
        let next = Revision::cold_lazy(options, self.id + 1);
        let (mut touched, mut affected_files) = (FxHashSet::default(), Vec::new());
        // Every answer given out so far.
        touch(previous.memo.iter().map(|entry| entry.key().clone()), &mut touched, &mut affected_files);
        // A rebuild triggered by an ignore-file edit can add or remove components that were never resolved yet.
        if let Some(next_lazy) = &next.lazy {
            for (name, prev_group) in &previous.by_name {
                let changed = next_lazy.by_name.get(name).is_none_or(|next_group| {
                    prev_group.len() != next_group.len()
                        || prev_group.iter().zip(next_group).any(|((a, _), (b, _))| a != b)
                });
                if changed {
                    touched.insert(name.clone());
                }
            }
            for name in next_lazy.by_name.keys() {
                if !previous.by_name.contains_key(name) {
                    touched.insert(name.clone());
                }
            }
        }
        affected_files.sort();
        affected_files.dedup();
        let update = self.lazy_delta(&next, &touched, affected_files, start);
        Some((next, update))
    }

    /// The delta from this lazy revision to `next`: the keys of every `touched` name there, and the keys it had that
    /// `next` does not, with the enums and diagnostics that changed. Answers are not part of it; a consumer asks again.
    fn lazy_delta(
        &self,
        next: &Revision,
        touched: &FxHashSet<String>,
        affected_files: Vec<Utf8PathBuf>,
        start: Instant,
    ) -> IncrementalUpdate {
        let mut updated_keys: Vec<String> = Vec::new();
        let mut removed_keys: Vec<String> = Vec::new();
        for name in touched {
            let now = next.group_keys(name);
            removed_keys.extend(self.group_keys(name).into_iter().filter(|key| !now.contains(key)));
            updated_keys.extend(now);
        }
        updated_keys.sort();
        updated_keys.dedup();
        removed_keys.sort();
        removed_keys.dedup();
        IncrementalUpdate {
            updated_keys,
            removed_keys,
            affected_files,
            ..output_delta(&self.output, &next.output, next.id, start)
        }
    }

    /// `component` resolved, memoized. `None` when the position is not one of this revision's mappings.
    fn lazy_resolved(&self, id: &ComponentId, index: usize) -> Option<Arc<Resolved>> {
        let lazy = self.lazy.as_ref()?;
        if let Some(kept) = lazy.memo.get(id) {
            return Some(kept.clone());
        }
        let mapping = self.global.component_mappings.get(index)?;
        #[cfg(test)]
        lazy.resolutions.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (entry, diagnostics, depends_on, evidence, attributes) =
            resolve_guarded(&[mapping], &lazy.ctx).into_iter().next()?;
        let resolved = Arc::new(Resolved { entry, diagnostics, depends_on, evidence, attributes });
        // Two requests may resolve the same component at once: both get the one kept first.
        Some(lazy.memo.entry(id.clone()).or_insert(resolved).clone())
    }

    /// How many times this revision resolved a component, for tests.
    #[cfg(test)]
    pub(crate) fn lazy_resolutions(&self) -> usize {
        self.lazy.as_ref().map_or(0, |lazy| lazy.resolutions.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The keys a batch run publishes the components named `name` under, with each key's position in the group.
    /// Only an imported-member alias or a factory result can be left out (when the structural pass has nothing to
    /// show for it), so only those are resolved to decide.
    fn group_positions(&self, name: &str) -> Vec<(String, usize)> {
        let Some(lazy) = self.lazy.as_ref() else { return Vec::new() };
        let Some(group) = lazy.by_name.get(name) else { return Vec::new() };
        // Whether each member is an alias or factory result with nothing to show, resolved to decide.
        let empty: Vec<bool> = group
            .iter()
            .map(|(id, index)| {
                self.global.component_mappings.get(*index).is_some_and(|mapping| {
                    matches!(mapping.rule, DetectionRule::ImportedMemberAlias | DetectionRule::FactoryResult)
                        && self.lazy_resolved(id, *index).is_some_and(|resolved| {
                            resolved.entry.props.is_empty() && resolved.entry.inheritance.is_empty()
                        })
                })
            })
            .collect();
        // A run that keeps them for the checker publishes them, as `assemble` does, but not beside a component of their
        // name that has something to show: they are that component.
        let keep_empty = lazy.keep_undecided && !empty.contains(&false);
        let mut keyed: Vec<(String, usize)> = Vec::with_capacity(group.len());
        let mut published = 0;
        for (position, (_, index)) in group.iter().enumerate() {
            let Some(mapping) = self.global.component_mappings.get(*index) else { continue };
            if empty.get(position).copied().unwrap_or(false) && !keep_empty {
                continue;
            }
            published += 1;
            // The first occurrence of a name keeps it bare; later ones take their file path, which is unique per file.
            let key = if published == 1 { name.to_owned() } else { format!("{name} ({})", mapping.file_path) };
            // Two components with one key: the later one is kept, as in the output map.
            match keyed.iter_mut().find(|(existing, _)| *existing == key) {
                Some(slot) => slot.1 = position,
                None => keyed.push((key, position)),
            }
        }
        keyed
    }

    fn group_keys(&self, name: &str) -> Vec<String> {
        self.group_positions(name).into_iter().map(|(key, _)| key).collect()
    }

    /// Every key a batch run would publish, sorted. It resolves the imported-member aliases and factory results to
    /// decide which are published.
    pub(crate) fn lazy_keys(&self) -> Vec<String> {
        let Some(lazy) = &self.lazy else { return Vec::new() };
        let mut keys: Vec<String> = lazy.by_name.keys().flat_map(|name| self.group_keys(name)).collect();
        keys.sort();
        keys
    }

    /// Where each key [`Self::lazy_keys`] lists is declared, sorted by key. Parsing alone answers it; nothing is
    /// resolved.
    pub(crate) fn lazy_index(&self) -> Vec<ComponentLocation> {
        let Some(lazy) = &self.lazy else { return Vec::new() };
        let mut index: Vec<ComponentLocation> = lazy
            .by_name
            .iter()
            .flat_map(|(name, group)| {
                self.group_positions(name).into_iter().filter_map(|(key, position)| {
                    let (id, index) = group.get(position)?;
                    let exports = self.global.component_mappings.get(*index)?.exports.clone();
                    Some(ComponentLocation { key, file_path: id.file.clone(), display_name: id.name.clone(), exports })
                })
            })
            .collect();
        index.sort_by(|a, b| a.key.cmp(&b.key));
        index
    }

    /// [`Self::lazy_component`] for each of `keys`. The first component is resolved alone, which warms the memos the
    /// rest share; resolving them all at once instead makes every thread rebuild the same chains.
    pub(crate) fn lazy_components(&self, keys: &[String]) -> Vec<Option<ComponentAnswer>> {
        use rayon::prelude::*;
        let mut answers: Vec<Option<ComponentAnswer>> = vec![None; keys.len()];
        let Some((first, rest)) = keys.split_first() else { return answers };
        let (head, tail) = answers.split_at_mut(1);
        if let Some(slot) = head.first_mut() {
            *slot = self.lazy_component(first);
        }
        tail.par_iter_mut().zip(rest.par_iter()).for_each(|(slot, key)| *slot = self.lazy_component(key));
        answers
    }

    /// The key a batch run publishes the component `name` declared in `file` under. `None` when `file` declares no
    /// such component, or a batch run would leave it out.
    pub(crate) fn lazy_key_in(&self, file: &Utf8Path, name: &str) -> Option<String> {
        let group = self.lazy.as_ref()?.by_name.get(name)?;
        // The first match, as the eager session's search of its published keys (the bare name sorts first).
        self.group_positions(name)
            .into_iter()
            .find(|(_, position)| group.get(*position).is_some_and(|(id, _)| id.file == file))
            .map(|(key, _)| key)
    }

    /// The component a batch run publishes under `key`, and its place in the revision: the id and the position of
    /// its mapping. `None` for a key with no component.
    fn lazy_target(&self, key: &str) -> Option<(&ComponentId, usize)> {
        let lazy = self.lazy.as_ref()?;
        // `key` is a bare name, or `Name (file)`; a name may itself contain " (" only in a path, never a component.
        let names = std::iter::once(key).chain(key.match_indices(" (").map(|(at, _)| &key[..at]));
        let (name, position) = names.into_iter().find_map(|name| {
            let position = self.group_positions(name).into_iter().find(|(candidate, _)| candidate == key)?.1;
            Some((name, position))
        })?;
        let (id, index) = lazy.by_name.get(name)?.get(position)?;
        Some((id, *index))
    }

    /// The component a batch run publishes under `key`, resolved now (or answered from the memo), with its
    /// diagnostics. `None` for a key the project has no component under.
    pub(crate) fn lazy_component(&self, key: &str) -> Option<ComponentAnswer> {
        let (id, index) = self.lazy_target(key)?;
        let lazy = self.lazy.as_ref()?;
        let resolved = self.lazy_resolved(id, index)?;
        // A lazy revision counts call sites with its context, on the first answer that needs them.
        let entry = resolved.answer(&relevance_inputs::project_sites(&lazy.ctx));
        let mut diagnostics = DiagnosticSet::default();
        diagnostics.extend(resolved.diagnostics.own.iter().cloned(), Some(key));
        for chunk in &resolved.diagnostics.shared {
            diagnostics.extend_shared(chunk, key);
        }
        Some(ComponentAnswer { key: key.to_owned(), entry, diagnostics: diagnostics.finish(), checked: None })
    }
}
