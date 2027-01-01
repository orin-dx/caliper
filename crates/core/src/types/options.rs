//! Options for one extraction run.
//!
//! These live in `types/` so the resolver and the dependency loader can read them without importing `pipeline`;
//! `pipeline` re-exports them, so `caliper_docgen_core::pipeline::PipelineOptions` and the others keep their paths.

use camino::{Utf8Path, Utf8PathBuf};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};

/// How much of an inherited HTML element's attribute surface to expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HtmlAttributeMode {
    /// A compact subset per element: `ref`, `aria-*`, every event handler but the `*Capture` twins, the global
    /// attributes and the element's own notable ones, kept in `notableInherited`. Opt-in; `Full` is the default.
    Curated,
    /// Actually resolve `@types/react`'s real `HTMLAttributes`/`AriaAttributes`/
    /// `DOMAttributes`/`<Element>HTMLAttributes` interface chain, matching RDT's
    /// full ~250-300 attributes per element — the default.
    Full,
    /// Don't synthesize any inherited HTML attributes at all — own props only.
    None,
}

impl HtmlAttributeMode {
    /// The mode named by a config or binding string. `Err` carries the unrecognized value, so callers can name it
    /// instead of silently falling back to a default.
    pub fn parse(s: &str) -> Result<Self, &str> {
        match s {
            "curated" => Ok(Self::Curated),
            "full" => Ok(Self::Full),
            "none" => Ok(Self::None),
            other => Err(other),
        }
    }
}

/// Which inherited sources are recorded as an `InheritedLayer` of names instead of expanded prop by prop (collapse).
/// A component's own props type is always expanded. A dependency source collapses when it is ambient (DOM and ARIA
/// attributes, style systems) and declares more than 30 props; a dependency's own API is listed unless it declares more
/// than 200 props. By default a project source declaring more than 200 props collapses too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CollapseInheritedProps {
    /// Large ambient sources declared in a loaded dependency (`load_dependencies`), a dependency's sources of more than
    /// 200 props, and the project's own sources of more than 200 props. The default.
    #[default]
    Dependencies,
    /// Those, and the project's own sources of more than 30 props.
    All,
    /// Expand every source.
    None,
}

impl CollapseInheritedProps {
    /// The mode named by a config or binding string. `Err` carries the unrecognized value.
    pub fn parse(s: &str) -> Result<Self, &str> {
        match s {
            "dependencies" => Ok(Self::Dependencies),
            "all" => Ok(Self::All),
            "none" => Ok(Self::None),
            other => Err(other),
        }
    }

    /// Whether an inherited source of type `type_name` in `file`, of which `reaching` props reach the component, is
    /// recorded as a layer of names instead of listed prop by prop. `dependency` says the file is a dependency's.
    /// A component's own props type is never asked.
    ///
    /// The one owner of the decision, and both lanes give it the same input, `reaching`; no declared member count is
    /// read anywhere. `reaching` is the number of distinct
    /// members of the source that reach the component after `Omit` and `Pick` (a member reached through two paths counts
    /// once). For a plain `extends` it is what the source declares. A `Pick` names its keys on purpose, so the props it
    /// picks are listed however large the source: neither lane asks about them. The structural resolver expands what a
    /// `Pick` applies to, and counts the members a source declares less the keys the `Omit`s around it take
    /// (`ResolveState::omitted`, so only that source is affected); the checker's merge counts the props of its answer
    /// whose `parent` is the source, which are exactly the members that reach, and asks only for a source the checker
    /// proved the props type reaches whole: one under a `Pick` or a map over some of its keys is listed
    /// without asking (`SemanticComponent::whole`, `crate::types::semantic::layer_checker_props`).
    ///
    /// - A dependency source collapses when it is ambient (`crate::types::ambient`: DOM and ARIA attributes, style
    ///   systems) and past [`COLLAPSE_THRESHOLD`] props, or when it is not ambient but past [`LARGE_API_SOURCE`] props.
    ///   Otherwise it is listed: what a dependency's component exposes is the API a reader needs typed, and a small
    ///   ambient source costs more as a layer than as props.
    /// - A project source collapses past [`LARGE_API_SOURCE`] props in the default mode, as a dependency source that is
    ///   not ambient does: a style system is as large in the project's own source (Chakra's `SystemProperties`
    ///   declares 705) as installed. Its name is not read. Under [`Self::All`] it collapses past
    ///   [`COLLAPSE_THRESHOLD`].
    /// - A file in `node_modules` that is not a dependency's (`@types/react`, TypeScript's libraries) never collapses:
    ///   React's attributes follow `htmlAttributes`.
    /// - Under [`Self::None`] nothing collapses.
    pub(crate) fn collapses(self, dependency: bool, file: &str, type_name: &str, reaching: usize) -> bool {
        let project_threshold = match self {
            Self::None => return false,
            Self::Dependencies => LARGE_API_SOURCE,
            Self::All => COLLAPSE_THRESHOLD,
        };
        if dependency {
            let ambient = crate::types::ambient::is_ambient_source(file, type_name);
            reaching > if ambient { COLLAPSE_THRESHOLD } else { LARGE_API_SOURCE }
        } else {
            reaching > project_threshold && !in_node_modules(file)
        }
    }
}

/// What a merge of the checker's answer needs to decide a collapse of a source only the checker read: the run's mode.
/// Whether the source is a dependency's is read from its file's path (`is_dependency_file`), not from whether the run
/// loads dependencies: the checker reads a dependency's declarations either way, so its answer lays them out the same
/// with dependency loading on and off (`--thin-fallback`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CollapseContext {
    /// The run's `collapseInheritedProps`.
    pub mode: CollapseInheritedProps,
    /// Whether the checker's answer alone decides the layers of a source the structural answer did not read. Only for a
    /// run that does not load dependencies: there the structural answer reads none of a dependency's sources, so the
    /// checker's answer is all there is. A generated key set it reports (`SemanticComponent::generated`) collapses,
    /// and a member of a collapsed source that the component's body reads stays a typed row, as the structural
    /// resolver keeps it. A run that loads dependencies keeps the listing the structural answer gives a component it
    /// reads nothing of, until the checker's layering replaces it (S7d PR 4).
    pub generated_keys: bool,
    /// Whether the run kept an imported-member alias or factory result with nothing to show structurally for the
    /// checker to answer ([`crate::pipeline::keeps_undecided`]): the merge drops the ones the checker leaves empty.
    /// A run that loads no dependency and is not the thin fallback, which keeps the ones that name a callee.
    pub undecided: bool,
}

impl CollapseContext {
    /// Collapses nothing the structural answer did not: what a merge whose caller gives no options uses.
    pub const OFF: Self = Self { mode: CollapseInheritedProps::None, generated_keys: false, undecided: false };

    /// The run's choices.
    pub fn of(options: &PipelineOptions) -> Self {
        Self {
            mode: options.collapse_inherited_props,
            generated_keys: !options.load_dependencies,
            undecided: !options.load_dependencies && !options.thin_fallback,
        }
    }

    /// Whether a source only the checker read collapses: `reaching` of its members reach the component
    /// ([`CollapseInheritedProps::collapses`]), and its file is a dependency's by its path ([`is_dependency_file`]).
    pub(crate) fn collapses(self, file: &str, type_name: &str, reaching: usize) -> bool {
        let dependency = is_dependency_file(file);
        (dependency || !in_node_modules(file)) && self.mode.collapses(dependency, file, type_name, reaching)
    }

    /// Whether a member of a collapsed source only the checker read that the component's body reads stays a typed row
    /// (`generated_keys`): the structural resolver keeps such a member of the sources it reads.
    pub(crate) fn keeps_body_reads(self) -> bool {
        self.generated_keys
    }

    /// Whether the checker's answer lays out the React layers (`SemanticComponent::react`): a run that loads no
    /// dependency (`generated_keys`), where the structural answer reads React's declarations for some forms only and
    /// names a library's alias of them (`HTMLChakraProps`) rather than what it omits.
    pub fn checker_layers(self) -> bool {
        self.generated_keys
    }

    /// Whether the layer the answer adds for a source in `file` records the keys of the `Omit`s on the way to it
    /// (`SemanticComponent::omits`), as the structural resolver records them in a layer it makes (`generated_keys`: a
    /// run that loads dependencies keeps the layers it had). Only a source of the project's own: the structural
    /// resolver reads those in every run, but a dependency's only where it follows the type to it, and the layer the
    /// checker's answer adds for a dependency's source (Chakra under `node_modules`) has none in a run that loads
    /// dependencies either.
    pub(crate) fn records_omitted(self, file: &str) -> bool {
        self.generated_keys && !in_node_modules(file)
    }

    /// Whether the merge drops an imported-member alias or factory result that has nothing to show once the checker
    /// has answered (`undecided`).
    pub(crate) fn settles_aliases(self) -> bool {
        self.undecided
    }

    /// Whether a source only the checker read, of which the props type copies its members as a generated key set
    /// (`SemanticComponent::generated`), collapses when the run asks for it (`generated_keys`) and under any mode but
    /// `none`, whatever its size, as relevance leaves a
    /// generated member out of the listing in the structural answer. Never a file of `node_modules` that is not a
    /// dependency's.
    pub(crate) fn collapses_generated(self, file: &str) -> bool {
        self.generated_keys
            && self.mode != CollapseInheritedProps::None
            && (is_dependency_file(file) || !in_node_modules(file))
    }
}

/// Whether `file` is a dependency's: in `node_modules`, and neither React's types (`crate::origin::Origin::React`,
/// whose attributes follow `htmlAttributes`) nor TypeScript's own libraries, which every program has.
pub(crate) fn is_dependency_file(file: &str) -> bool {
    matches!(
        crate::origin::declaration_origin(file),
        crate::origin::Origin::Dependency | crate::origin::Origin::SharedDom
    ) && !file.contains("/node_modules/typescript/")
        && !file.contains("/node_modules/@typescript/")
}

/// A source declaring more than this many props can collapse: an ambient dependency source (`crate::types::ambient`),
/// or a project source under [`CollapseInheritedProps::All`]. Storybook's react-component-meta hides a dependency
/// source contributing more than this many props, whatever it contains; here an API source is hidden only past
/// [`LARGE_API_SOURCE`].
pub const COLLAPSE_THRESHOLD: usize = 30;

/// Any other source collapses past this many props by default: a dependency source that is not ambient by name, or a
/// project source. It is a style system, not an API. Chakra v3's `SystemProperties` declares 705 and, listed, took a
/// four-component app from 516 KB to 1.96 MB; the largest source that is an API in the pinned corpora and in apps on
/// Chakra, Mantine and MUI declares 75 (`docs/measurement.md`, "Collapse by relevance").
pub const LARGE_API_SOURCE: usize = 200;

/// What the number and the sources of the keys a mapped type copies from interfaces (`keyof Conditions`) say of whether
/// they are a generated set ([`generated_keys`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedKeys {
    /// Too few to be generated: a recipe's few variant keys.
    No,
    /// Generated, by their number or because React's own declare them.
    Yes,
    /// Generated only when they are a table: every member required and of one declared type (Chakra's `Conditions`, 130
    /// selectors each `string`). A props interface of the same size is the component's API, whose members are optional
    /// or typed apart.
    IfTable,
}

/// Whether `copied` keys of interfaces, past [`COLLAPSE_THRESHOLD`], are a generated set, by the nature of the key
/// interfaces and never by their names. `ambient` says every interface is an ambient source's (`Origin::is_ambient`). The
/// one owner of the rule: the structural resolver and the checker's answer (`SemanticComponent::generated`) both ask it.
pub fn generated_keys(copied: usize, ambient: bool) -> GeneratedKeys {
    if copied <= COLLAPSE_THRESHOLD {
        GeneratedKeys::No
    } else if copied > LARGE_API_SOURCE || ambient {
        GeneratedKeys::Yes
    } else {
        GeneratedKeys::IfTable
    }
}

/// Whether `path` is inside a `node_modules` directory.
pub(crate) fn in_node_modules(path: &str) -> bool {
    path.contains("/node_modules/") || path.contains(r"\node_modules\")
}

/// Configuration for a single extraction run.
#[derive(Debug, Clone)]
pub struct PipelineOptions {
    /// Source directories to scan.
    pub src_dirs: Vec<Utf8PathBuf>,
    /// Extra gitignore-style glob patterns to exclude, relative to each source directory (on top of built-in: stories,
    /// tests, snapshots).
    pub exclude_patterns: Vec<String>,
    /// Component name prefixes to skip.
    pub exclude_prefixes: Vec<String>,
    /// How much of an inherited HTML element's attributes to expose.
    pub html_attributes: HtmlAttributeMode,
    /// Path to the tsconfig that governs module resolution. When unset, each importing file uses the nearest
    /// `tsconfig.json` above it, and the one above the first source directory supplies `customConditions`.
    pub tsconfig_path: Option<Utf8PathBuf>,
    /// Additional builtin type names beyond the React standard set.
    pub extra_builtins: FxHashSet<compact_str::CompactString>,
    /// Cache directory. Defaults to `node_modules/.cache/caliper-docgen` under the nearest ancestor of the first source
    /// directory that has a `node_modules` or a `package.json` (a directory in the OS temp directory when there is
    /// none), so the CLI, the Vite plugin and the Storybook addon share one cache whatever directory they run from.
    pub cache_dir: Option<Utf8PathBuf>,
    /// Read and write the on-disk caches (the declaration parse cache and the dependency index) under `cache_dir`.
    /// Off, a run reads and writes nothing there and parses everything; its output is the same. On by default.
    pub use_cache: bool,
    /// Load the dependency declarations project types reference, by name, before resolving (ADR 0010). On by default
    /// (`docs/performance.md`); off, a type imported from a package resolves only when it is a builtin or a known
    /// shortcut. A project with no installed packages loads nothing either way.
    pub load_dependencies: bool,
    /// Which large inherited sources to record as a layer instead of expanding.
    pub collapse_inherited_props: CollapseInheritedProps,
    /// Ask the built-in TypeScript checker for each component's props and merge them over the structural result
    /// (ADR 0026, `docs/type-checker-integration.md`). On by default; off, the structural resolver answers alone.
    /// `extract` ignores it: the checker backend lives in `caliper-docgen-semantic`, which depends on this crate, so
    /// the embedding (the CLI) runs it and calls [`crate::types::semantic::merge_semantic`].
    pub checker: bool,
    /// Resolve structurally only module-level, non-generic project declarations, loading no dependency (ADR 0026, slice
    /// S7c): every other form is `opaque` with [`OpaqueReason::NeedsChecker`](crate::types::OpaqueReason::NeedsChecker)
    /// and a diagnostic. Off by default; `extract --thin-fallback` turns it on, and `load_dependencies` off with it.
    pub thin_fallback: bool,
    /// How many layers a dependency chain holds before the next extension flattens it; a test lowers it so a session
    /// flattens at every load. Per run, so tests running at once do not share it.
    #[cfg(test)]
    pub(crate) chain_depth: usize,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            src_dirs: vec![Utf8PathBuf::from("./src")],
            exclude_patterns: vec![],
            exclude_prefixes: vec![],
            html_attributes: HtmlAttributeMode::Full,
            tsconfig_path: None,
            extra_builtins: Default::default(),
            cache_dir: None,
            use_cache: true,
            load_dependencies: true,
            collapse_inherited_props: CollapseInheritedProps::default(),
            checker: true,
            thin_fallback: false,
            #[cfg(test)]
            chain_depth: crate::dependency_types::MAX_CHAIN_DEPTH,
        }
    }
}

impl PipelineOptions {
    /// Where the parse and dependency caches (and `extract`'s kept checker answer) live: `cache_dir` when set, else
    /// `node_modules/.cache/caliper-docgen` under the nearest ancestor of the first source directory that has a
    /// `node_modules` or a `package.json`, so running from another directory neither misses the project's cache nor
    /// creates a `node_modules` there. A source directory in no project gets a directory in the OS temp directory.
    pub fn effective_cache_dir(&self) -> Utf8PathBuf {
        if let Some(dir) = &self.cache_dir {
            return dir.clone();
        }
        const CACHE: &str = "node_modules/.cache/caliper-docgen";
        let root = canonicalize_first_src_dir(&self.src_dirs).and_then(|src| {
            src.ancestors()
                .find(|dir| dir.join("node_modules").is_dir() || dir.join("package.json").is_file())
                .map(Utf8Path::to_owned)
        });
        match root {
            Some(root) => root.join(CACHE),
            None => {
                let temp = std::env::temp_dir();
                Utf8PathBuf::from_path_buf(temp).unwrap_or_else(|_| Utf8PathBuf::from(".")).join("caliper-docgen-cache")
            }
        }
    }
}

/// Canonicalize `src_dirs`' first entry to use as the "from" directory for
/// resolving @types/react and TypeScript's own lib.d.ts files — must match
/// what discovered file paths look like (always absolute — the `ignore`
/// walker absolutizes them regardless of whether --src was given as relative
/// or absolute), since the resolver looks this same specifier up again
/// per-component relative to each file's own absolute directory. A relative
/// src_dirs entry has too few path components for oxc_resolver's ancestor
/// walk to ever reach the real node_modules tree, so it silently finds
/// nothing instead of the intended real package.
pub(crate) fn canonicalize_first_src_dir(src_dirs: &[Utf8PathBuf]) -> Option<Utf8PathBuf> {
    src_dirs.first().and_then(|dir| crate::canonical_path::canonicalize(dir).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_a_generated_set_by_their_number_and_their_sources_at_each_edge_of_the_thresholds() {
        let at = |copied, ambient| generated_keys(copied, ambient);
        assert_eq!(at(COLLAPSE_THRESHOLD, true), GeneratedKeys::No);
        assert_eq!(at(COLLAPSE_THRESHOLD + 1, false), GeneratedKeys::IfTable);
        assert_eq!(at(COLLAPSE_THRESHOLD + 1, true), GeneratedKeys::Yes);
        assert_eq!(at(LARGE_API_SOURCE, false), GeneratedKeys::IfTable);
        assert_eq!(at(LARGE_API_SOURCE + 1, false), GeneratedKeys::Yes);
    }

    #[test]
    fn a_generated_key_set_collapses_under_any_mode_but_none_except_in_a_react_file() {
        let dependency = "/p/node_modules/@chakra-ui/react/dist/conditions.d.ts";
        let react = "/p/node_modules/@types/react/index.d.ts";
        let project = "/p/src/conditions.ts";
        for (mode, expected) in [
            (CollapseInheritedProps::None, [false, false, false]),
            (CollapseInheritedProps::Dependencies, [true, false, true]),
            (CollapseInheritedProps::All, [true, false, true]),
        ] {
            let cx = CollapseContext { mode, generated_keys: true, undecided: false };
            assert_eq!([dependency, react, project].map(|file| cx.collapses_generated(file)), expected, "{mode:?}");
        }
    }

    #[test]
    fn a_dependency_s_source_is_one_by_its_path_whether_or_not_the_run_loads_dependencies() {
        let cx = CollapseContext::of(&PipelineOptions { load_dependencies: false, ..Default::default() });
        let loading = CollapseContext::of(&PipelineOptions::default());
        // Only what a generated key set does differs: `collapses` reads no loading flag.
        assert_eq!((cx.mode, cx.generated_keys, loading.generated_keys), (loading.mode, true, false));
        let decide = |file: &str| cx.collapses(file, "SystemProperties", LARGE_API_SOURCE + 1);
        assert_eq!(
            [
                "/p/node_modules/@chakra-ui/react/dist/types/styled-system/generated/system.gen.d.ts",
                "/p/node_modules/@react-types/shared/src/dom.d.ts",
                "/p/src/theme.ts",
                "/p/node_modules/@types/react/index.d.ts",
                "/p/node_modules/typescript/lib/lib.dom.d.ts",
                "/p/node_modules/@typescript/typescript-darwin-arm64/lib/lib.dom.d.ts",
            ]
            .map(decide),
            [true, true, true, false, false, false]
        );
    }
}
