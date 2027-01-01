//! OXC AST extractor — Phase 2a.
//!
//! Walks the OXC AST for a single file and collects everything into a [`SourceData`].
//!
//! **The Absolute Rule:** No AST references escape `parse_file`.
//! The `Allocator` is created locally, and all arena memory is freed when `parse_file` returns.
//! [`SourceData`] contains only owned data (String, Vec, etc.).

use camino::{Utf8Path, Utf8PathBuf};
use compact_str::CompactString;
use oxc_allocator::{Allocator, Box as OxcBox};
use oxc_ast::ast::*;
use oxc_ast_visit::Visit;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{SourceType, Span};
use rustc_hash::{FxHashMap, FxHashSet};

#[cfg(test)]
use crate::types::LexedExport;
use crate::types::{
    CollectedObjectField, CollectedSignature, CollectedTupleElement, CollectedType, CollectedTypeAlias,
    DeclarationScope, Diagnostic, DiagnosticCode, DiagnosticSeverity, ExtendsRef, ParamKind, RawProp, ScopeKind,
    ScopeStep, SignatureKind, SourceData,
};

mod alias;
mod asserted;
mod body_facts;
mod component;
mod defaults;
mod enum_fold;
mod evidence;
mod factory_props;
mod interface;
mod js_text;
mod jsdoc;
mod reexports;
mod uses;
mod values;
mod visit;
mod wrapper;
pub(crate) mod written;

pub(crate) use reexports::re_export_specifiers;

/// A React API the extractor recognizes a call to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReactApi {
    ForwardRef,
    Memo,
    CreateContext,
}

impl ReactApi {
    /// The API a module exports under this name.
    fn of_export(name: &str) -> Option<Self> {
        match name {
            "forwardRef" => Some(Self::ForwardRef),
            "memo" => Some(Self::Memo),
            "createContext" => Some(Self::CreateContext),
            _ => None,
        }
    }
}

use crate::react_types::is_react_module;

/// Whether an import brings in at least one binding that exists at runtime: not `import type {..}`, not a list of
/// `type` specifiers, and not a bare `import 'x'`.
fn imports_a_value(import: &ImportDeclaration<'_>) -> bool {
    import.import_kind.is_value()
        && import.specifiers.as_ref().is_some_and(|specifiers| {
            specifiers.iter().any(|specifier| match specifier {
                ImportDeclarationSpecifier::ImportSpecifier(named) => named.import_kind.is_value(),
                _ => true,
            })
        })
}

// ─── Entry Point ─────────────────────────────────────────────────────────────

/// The deepest [`max_nesting_depth`] a source file may have before we refuse to parse it.
///
/// `oxc_parser` recurses once per level of nesting and has no depth guard, so a hostile file overflows the 2 MiB stack
/// of a rayon worker, which aborts the process. Measured on that stack, a debug build overflows from about 500 levels
/// of parentheses and 750 of generics or template interpolations; a release build from about 1,500 to 2,000. Real
/// source stays under a few dozen levels: of 160,000 `.ts` files in the five corpora and their `node_modules`, the
/// deepest generated types count 143.
const MAX_SOURCE_NESTING_DEPTH: usize = 512;

/// Maximum AST recursion depth for `ts_type_to_collected` and its mutually
/// recursive siblings. `max_nesting_depth` bounds the parser's stack before
/// the parse; this counter guards the extractor's own recursion the
/// same way the resolver's `depth: u8` / `MAX_DEPTH` already guards
/// `resolve_collected_type` (see `resolver/mod.rs`), just at a higher ceiling
/// since this walk is a single in-process AST-to-struct conversion, not
/// cross-file resolution. `MAX_SOURCE_NESTING_DEPTH` (text-based) and this
/// constant (AST-based) are independent knobs and do not need to match.
const MAX_TYPE_COLLECT_DEPTH: u8 = 200;

/// The stack the parse and the walk over its tree run on: reserved address space that is committed only as it is used.
///
/// `oxc_parser` and the walk over its tree recurse once per level of nesting, and a chain with no nesting for
/// [`max_nesting_depth`] to count (`a.b.c.…`, `1 + 1 + …`, `x => x => …`) is as deep as it is long. On the 2 MiB of a
/// rayon or tokio worker, a release build aborts the process from about 5,000 links of an arrow, a `new` or a JSX tag,
/// and from about 30,000 of the others. The densest chain a source of `MAX_SOURCE_BYTES` (8 MiB) can hold is two
/// million links of `x = `, which aborts on 1 GiB and parses on 4 GiB; every kind parses at twice that size
/// (`guard_tests::every_chain_at_twice_the_size_cap_parses`), so the stack has at least a factor of two to spare, in a
/// release build. A debug build's frames are several times larger, and it relies on the count's limit.
#[cfg(target_pointer_width = "64")]
const PARSE_STACK_BYTES: usize = 4 << 30;
#[cfg(not(target_pointer_width = "64"))]
const PARSE_STACK_BYTES: usize = 256 << 20;

thread_local! {
    /// Set on the threads of a pool built by [`big_stack_pool`]: their stack is [`PARSE_STACK_BYTES`].
    static ON_BIG_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A rayon pool builder whose threads have [`PARSE_STACK_BYTES`] of stack and are known to [`on_parse_stack`].
pub(crate) fn big_stack_pool() -> rayon::ThreadPoolBuilder {
    rayon::ThreadPoolBuilder::new().stack_size(PARSE_STACK_BYTES).start_handler(|_| ON_BIG_STACK.set(true))
}

/// Makes rayon's global pool one of [`big_stack_pool`] if nothing has used it yet, so that a run's own fan-out is the
/// thread that parses, and [`on_parse_stack`] runs in place on it. A host that set the pool up first keeps its pool,
/// and the parse then goes to a thread of its own.
pub(crate) fn use_big_stack_global_pool() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // An error means the pool exists; it is the host's.
        big_stack_pool().thread_name(|index| format!("caliper-worker-{index}")).build_global().ok();
    });
}

/// Runs `work` on a thread with [`PARSE_STACK_BYTES`] of stack, and in place where it already is on one: a pool thread
/// of [`big_stack_pool`], so the cold run, which fans out inside the parse pool, pays nothing per file. A plain thread
/// hands `work` to the parse pool and waits (microseconds, and not on the hot path). A thread of another rayon pool
/// must not wait on a pool, since that wait steals the pool's jobs and can deadlock the lock its own thread holds, so
/// it gets a thread of its own. Where no such thread can be made (an address-space limit) `work` runs in place, and
/// the count's limit is the only bound; the second value is `true` then, for the caller to report. A panic in `work`
/// is raised again here, for `contain_panic`.
fn run_on_parse_stack<T: Send>(work: impl FnOnce() -> T + Send) -> (T, bool) {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    if ON_BIG_STACK.get() {
        return (work(), false);
    }
    if rayon::current_thread_index().is_none() && !spawn_refused() {
        let pool =
            POOL.get_or_init(|| big_stack_pool().thread_name(|index| format!("caliper-parse-{index}")).build().ok());
        if let Some(pool) = pool {
            return (pool.install(work), false);
        }
    }
    let work = std::sync::Mutex::new(Some(work));
    let take = || work.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let done = std::thread::scope(|scope| {
        if spawn_refused() {
            return None;
        }
        let spawned =
            std::thread::Builder::new().stack_size(PARSE_STACK_BYTES).spawn_scoped(scope, || take().map(|work| work()));
        match spawned.map(std::thread::ScopedJoinHandle::join) {
            Ok(Ok(done)) => done,
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            Err(_) => None,
        }
    });
    match done {
        Some(done) => (done, false),
        None => match take().map(|work| work()) {
            Some(done) => (done, true),
            // The work is run by one of the two; this is not reached.
            None => std::panic::resume_unwind(Box::new("the parse work was taken and not run")),
        },
    }
}

/// [`run_on_parse_stack`] for a caller that has no diagnostic to carry the fallback in.
pub(crate) fn on_parse_stack<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    run_on_parse_stack(work).0
}

/// Warns that a parse ran on the caller's stack, where the only bound on a flat chain (`a.b.c.…`) is the file size cap.
fn small_stack_diagnostic(path: &Utf8Path) -> Diagnostic {
    Diagnostic::new(
        DiagnosticSeverity::Warning,
        DiagnosticCode::SmallParseStack,
        format!("'{path}' was parsed on a small stack: no thread with a large stack could be started"),
    )
    .with_file(path.to_string())
    .with_help(
        "Raise the thread limit (`ulimit -u`) or the address-space limit (`ulimit -v`), or free memory, and run \
         again. A file with a very long chain of member accesses, calls or operators can overflow the small stack and \
         abort the process.",
    )
}

#[cfg(test)]
thread_local! {
    /// Makes [`run_on_parse_stack`] on this thread find no thread with a big stack, as under an address-space limit.
    static REFUSE_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn spawn_refused() -> bool {
    REFUSE_SPAWN.get()
}

#[cfg(not(test))]
const fn spawn_refused() -> bool {
    false
}

/// A linear scan bounding how deep the parser recurses on `source`, stopping once the count passes
/// [`MAX_SOURCE_NESTING_DEPTH`]: the unclosed `(`, `[` and `{` (a template's `${` counts twice), the `<` of generics
/// that no `>` has closed, the `?` of conditionals, and a run of unary operators (`!`, `-`, `typeof`, ...), which is
/// also how a postfix `!` chain reads.
///
/// The text of comments, strings and templates is skipped, as is all of a line after an unmatched quote (JSX text,
/// a regular expression), so minified code held in a string does not add up, while the code of a template's `${}` is
/// counted. A regular expression that hides a quote or a bracket can still misread the rest of its line; the parse
/// stack, not this count, is what holds a file that gets past it. Angles end at the `;` of their statement and
/// conditionals at a `,` or `;`, which keeps the comparisons and optional members of an ordinary file from adding up,
/// and a closer ends what was opened inside its bracket; stray closers close nothing.
fn max_nesting_depth(source: &str) -> usize {
    /// What a bracket's closer restores: the depth before it, and the angles and conditionals of the code around it.
    struct Open {
        depth: usize,
        angles: usize,
        conds: usize,
    }

    let bytes = source.as_bytes();
    let mut open: Vec<Open> = Vec::new();
    // `open.len()` of each `${` that has not been closed: the `}` that closes it goes back to the template's text.
    let mut interpolations: Vec<usize> = Vec::new();
    let mut in_template = false;
    let (mut depth, mut angles, mut conds, mut unary_run, mut deepest) = (0, 0, 0, 0, 0);
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if in_template {
            match byte {
                b'\\' => i += 2,
                b'`' => {
                    in_template = false;
                    i += 1;
                }
                b'$' if bytes.get(i + 1) == Some(&b'{') => {
                    open.push(Open { depth, angles, conds });
                    interpolations.push(open.len());
                    depth += 2;
                    (angles, conds) = (0, 0);
                    in_template = false;
                    i += 2;
                    deepest = deepest.max(depth);
                }
                _ => i += 1,
            }
            continue;
        }
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$') {
                i += 1;
            }
            let operator = matches!(
                &bytes[start..i],
                b"typeof" | b"void" | b"delete" | b"await" | b"keyof" | b"readonly" | b"unique"
            );
            unary_run = if operator { unary_run + 1 } else { 0 };
        } else {
            match byte {
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    i += 2;
                    while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                        i += 1;
                    }
                    i += 2;
                    continue;
                }
                // A string ends at its quote, or at the end of the line: it cannot run on, so a stray apostrophe
                // (JSX text, a regular expression) costs the rest of its line and no more.
                b'\'' | b'"' => {
                    unary_run = 0;
                    i += 1;
                    while i < bytes.len() && bytes[i] != byte && bytes[i] != b'\n' {
                        i += if bytes[i] == b'\\' { 2 } else { 1 };
                    }
                    i += 1;
                    continue;
                }
                b'`' => {
                    unary_run = 0;
                    in_template = true;
                    i += 1;
                    continue;
                }
                b'!' | b'~' | b'+' | b'-' => unary_run += 1,
                b'(' | b'[' | b'{' => {
                    unary_run = 0;
                    open.push(Open { depth, angles, conds });
                    depth += 1;
                    (angles, conds) = (0, 0);
                }
                b')' | b']' | b'}' => {
                    unary_run = 0;
                    let closed = open.len();
                    if let Some(enclosing) = open.pop() {
                        (depth, angles, conds) = (enclosing.depth, enclosing.angles, enclosing.conds);
                    }
                    if byte == b'}' && interpolations.last() == Some(&closed) {
                        interpolations.pop();
                        in_template = true;
                    }
                    while interpolations.last().is_some_and(|&at| at > open.len()) {
                        interpolations.pop();
                    }
                }
                b'<' => {
                    unary_run = 0;
                    angles += 1;
                    depth += 1;
                }
                // The `>` of an arrow closes nothing.
                b'>' => {
                    unary_run = 0;
                    if angles > 0 && i > 0 && bytes[i - 1] != b'=' {
                        angles -= 1;
                        depth -= 1;
                    }
                }
                b';' => {
                    unary_run = 0;
                    depth -= angles + conds;
                    (angles, conds) = (0, 0);
                }
                b',' => {
                    unary_run = 0;
                    depth -= conds;
                    conds = 0;
                }
                b'?' => {
                    unary_run = 0;
                    if opens_conditional(bytes, i) {
                        conds += 1;
                        depth += 1;
                    }
                }
                _ => unary_run = 0,
            }
            i += 1;
        }
        deepest = deepest.max(depth + unary_run);
        if deepest > MAX_SOURCE_NESTING_DEPTH {
            break;
        }
    }
    deepest
}

/// Whether the `?` at `at` is a conditional's, not `??`, `?.`, or the mark of an optional member or parameter (`a?:`,
/// `a?,`, `(a?)`).
fn opens_conditional(bytes: &[u8], at: usize) -> bool {
    let next = bytes.get(at + 1).copied();
    let marks_optional = matches!(
        bytes[at + 1..].iter().copied().find(|byte| !byte.is_ascii_whitespace()),
        Some(b':' | b',' | b')' | b']' | b';' | b'=')
    );
    !(at > 0 && bytes[at - 1] == b'?' || matches!(next, Some(b'?' | b'.')) || marks_optional)
}

/// Whether `path` names a TypeScript source: the one list that source discovery and dependency loading both use.
pub(crate) fn is_typescript(path: &std::path::Path) -> bool {
    matches!(path.extension().and_then(|extension| extension.to_str()), Some("ts" | "tsx" | "mts" | "cts"))
}

/// Parse a single file and collect all extractable data.
///
/// Completely pure — no I/O, no side effects, no cross-file dependencies.
/// Safe to call in parallel from rayon workers.
///
/// Never panics on malformed input: excessive nesting and TypeScript syntax errors
/// are reported via `SourceData::diagnostics` rather than failing silently or
/// letting the parser overrun the stack.
pub fn parse_file(path: &Utf8Path, source: &str) -> SourceData {
    let (mut data, on_small_stack) = run_on_parse_stack(|| parse_guarded(path, source));
    if on_small_stack {
        data.diagnostics.push(small_stack_diagnostic(path));
    }
    data
}

fn parse_guarded(path: &Utf8Path, source: &str) -> SourceData {
    if max_nesting_depth(source) > MAX_SOURCE_NESTING_DEPTH {
        let mut data = SourceData::default();
        data.diagnostics.push(Diagnostic {
            severity: DiagnosticSeverity::Error,
            message: format!(
                "File nests deeper than {MAX_SOURCE_NESTING_DEPTH} levels, skipped to avoid parser stack overflow"
            ),
            file: Some(path.to_string()),
            line: None,
            column: None,
            help: Some(
                "Reduce the nesting of brackets, generics, conditionals, template literals and operators in this file."
                    .into(),
            ),
            code: DiagnosticCode::ExcessiveNesting,
            affects: Vec::new(),
        });
        return data;
    }

    let allocator = Allocator::default();
    let source_type = SourceType::from_path(path).unwrap_or_default();
    // Parentheses carry no meaning here, and a `ParenthesizedExpression` node would hide the wrapper call beneath it.
    let options = ParseOptions { preserve_parens: false, ..ParseOptions::default() };
    let ret = Parser::new(&allocator, source, source_type).with_options(options).parse();

    // .d.ts declaration files use the same React.FC / ForwardRefExoticComponent patterns as .tsx
    // A plain `.ts` file cannot hold JSX but can build components with `createElement` and `forwardRef`, so it is read
    // for components when it imports a value from React: that keeps the many `.ts` files with no React in them out.
    let imports_react_value = ret.program.body.iter().any(|statement| {
        matches!(statement, Statement::ImportDeclaration(import)
            if imports_a_value(import) && is_react_module(&js_text::lossy(import.source.value)))
    });
    let is_tsx = source_type.is_jsx() || source_type.is_typescript_definition() || imports_react_value;
    let mut collector = SourceDataCollector::new(path, source, is_tsx);

    // oxc_parser recovers from errors: `ret.program` is usable even with diagnostics, so surface them rather than
    // treat the source as clean.
    for err in &ret.diagnostics {
        collector.data.diagnostics.push(Diagnostic {
            severity: DiagnosticSeverity::Error,
            message: err.to_string(),
            file: Some(path.to_string()),
            line: None,
            column: None,
            help: None,
            code: DiagnosticCode::ParseError,
            affects: Vec::new(),
        });
    }

    // Pass comments by cloning them into owned strings before the allocator drops.
    // The comments Vec lives in the arena; we extract them here.
    let comments: Vec<OwnedComment> = ret
        .program
        .comments
        .iter()
        .map(|c| OwnedComment { span_start: c.span.start, span_end: c.span.end, is_block: c.is_block() })
        .collect();
    collector.comments = comments;
    collector.element_helpers = evidence::element_helpers(&ret.program);
    collector.visit_program(&ret.program);
    let mut data = collector.finish();
    data.jsx_usages = body_facts::attach(&ret.program, &mut data.component_mappings, source_type.is_jsx());
    data
    // allocator drops here — ALL arena memory freed
}

// ─── Owned Comment (so nothing escapes the allocator) ────────────────────────

#[derive(Debug, Clone)]
pub(super) struct OwnedComment {
    pub(super) span_start: u32,
    pub(super) span_end: u32,
    pub(super) is_block: bool,
}

// ─── Collector ───────────────────────────────────────────────────────────────

pub(super) struct SourceDataCollector<'src> {
    pub(super) file_path: Utf8PathBuf,
    pub(super) source: &'src str,
    pub(super) is_tsx: bool,
    pub(super) data: SourceData,
    /// All comments in the file (owned — not tied to allocator lifetime).
    pub(super) comments: Vec<OwnedComment>,
    /// Names that came from imports — used to classify ExtendsRef.
    pub(super) imported_names: FxHashSet<CompactString>,
    /// Module-level functions declared to return an element: see `evidence::element_helpers`.
    pub(super) element_helpers: FxHashSet<String>,
    /// Tracks which JSDoc comment spans have already been consumed (by span_end).
    /// Prevents the same comment from leaking to both a component description and its first prop.
    pub(super) consumed_jsdoc: FxHashSet<u32>,
    /// Enclosing `namespace X { ... }` names, outermost first. Type references to a
    /// namespace member are always fully qualified (`X.Y`, per `ts_type_name_str`'s
    /// `TSTypeName::QualifiedName` handling) — so storage keys must match, or a same-file
    /// reference to a namespace member can never resolve.
    pub(super) namespace_stack: Vec<CompactString>,
    /// The regions that enclose the node being visited, outermost first: the scope a declaration is recorded in.
    pub(super) scope_path: Vec<ScopeStep>,
    /// For each region in `scope_path`, how many child regions it has opened so far.
    pub(super) scope_children: Vec<u32>,
    /// How many regions the module has opened directly.
    pub(super) module_children: u32,
    /// `X.displayName = "..."` renames recorded during the main traversal but
    /// not yet applied — see `try_scan_display_name`. Applying these
    /// immediately would change `component_name` out from under any later
    /// static-property scan (`try_scan_default_props`, another displayName
    /// assignment) still looking the mapping up by its original identifier;
    /// deferring to `finish()` means every other scan always sees the
    /// original identifier for the whole file, regardless of source order.
    pub(super) pending_display_name_renames: Vec<(std::string::String, std::string::String)>,
    /// Identifiers that were the *source* of a `try_rename_identifier_wrapped_component`
    /// alias — e.g. `InternalButton` in `const Button = InternalButton;`. Once
    /// aliased, the original is implementation detail, not a second public
    /// component; filtered out of the final `component_mappings` in `finish()`.
    pub(super) aliased_away: FxHashSet<CompactString>,
    /// Wrapper-call candidates, promoted to mappings in `finish()` once the whole file has been seen.
    pub(super) pending_wrappers: Vec<wrapper::PendingWrapper>,
    /// Aliases of a component declared further down the file, resolved in `finish()`.
    pub(super) pending_aliases: Vec<component::PendingAlias>,
    /// The alias shape `try_rename_identifier_wrapped_component` read for the current declarator when its component was
    /// not collected yet.
    pub(super) alias_candidate: Option<(String, Option<component::AliasCall>)>,
    /// Calls to a plain function bound to a PascalCase name, resolved by what the callee returns.
    pub(super) pending_factory_calls: Vec<wrapper::PendingFactoryCall>,
    /// The own props factory calls bound to PascalCase names give, attached to the mappings detection builds from them.
    pub(super) pending_factory_props: Vec<factory_props::PendingFactoryProps>,
    /// Simple local aliases of generic functions, resolved after all declarations have been visited.
    pub(super) pending_function_aliases: Vec<(String, String)>,
    /// Local cast names and the base component and asserted props type they export.
    pub(super) cast_component_aliases: rustc_hash::FxHashMap<CompactString, (String, CompactString)>,
    /// `export { local as exported }` without a source: the index into `data.exports` and the `local` name, so
    /// `finish()` can recognize a re-exported import once every import has been seen.
    pub(super) pending_local_exports: Vec<(usize, String)>,
    /// Whether that reason is that the call's first argument is no evidence of a component, which a factory call's
    /// result may still make up for.
    pub(super) argument_declined: bool,
    /// Why the current declarator's detector chain declined a candidate, used as the skip diagnostic's message.
    pub(super) decline_reason: Option<String>,
    /// How each name is used in the file (`uses.rs`).
    pub(super) name_uses: rustc_hash::FxHashMap<CompactString, uses::NameUses>,
    /// Component candidates declared with a second parameter: a function component takes only props.
    pub(super) takes_a_second_parameter: FxHashSet<CompactString>,
    /// Local names the module exports, each with the names it exports them under, in source order (`uses.rs`).
    pub(super) exported_locals: FxHashMap<CompactString, Vec<CompactString>>,
    /// Where the component the module's anonymous default export is starts (`ComponentMapping::span_start`): it has no
    /// binding to be exported by name, so `exports` finds it by this.
    pub(super) anonymous_default: Option<u32>,
    /// Each component attached to another (`Parent.Sub = Sub`, `Object.assign(Parent, { Sub })`): exported when its
    /// parent is, through the parent's property.
    pub(super) attached_to: Vec<uses::Attachment>,
    /// How many function bodies enclose the node being visited. A component declared inside one exists per call (a
    /// factory's returned component, a story's local helper), so no module imports it under that name.
    pub(super) function_depth: u32,
    /// How many `declare namespace` and `declare module` blocks enclose the node being visited.
    pub(super) ambient_depth: u32,
    /// The values of each enum seen so far, merged over its declarations; `None` once one declaration has a value that
    /// is not known.
    pub(super) enum_unions: rustc_hash::FxHashMap<String, Option<Vec<crate::types::CollectedType>>>,
    /// The span and type parameters of each generic function in the file, for `ComponentMapping::type_params`.
    pub(super) function_type_params: Vec<(u32, u32, Vec<CompactString>)>,
    /// `(scoped key, name, type parameters)` of each named class: a class is also a type, recorded in `finish` as an
    /// interface with no members unless the file declares an interface or alias of that name.
    /// The function results whose scope is that of their function's body, with the start of the body.
    pub(super) body_result_keys: Vec<(String, u32)>,
    /// The scope of each body in `body_result_keys`, by start, once it has been entered.
    pub(super) body_scopes: rustc_hash::FxHashMap<u32, DeclarationScope>,
    pub(super) pending_classes: Vec<(String, CompactString, Vec<CompactString>, DeclarationScope)>,
    /// The first parameter's name of each function being visited, innermost last: `const { size = 'md' } = props` in
    /// the body destructures it.
    pub(super) props_params: Vec<(Option<CompactString>, u32, u32)>,
    /// `(start, end)` of a function whose body destructures its props parameter, with the defaults it declares there.
    pub(super) body_defaults: Vec<(u32, u32, rustc_hash::FxHashMap<String, crate::types::RawDefault>)>,
}

impl<'src> SourceDataCollector<'src> {
    fn new(path: &Utf8Path, source: &'src str, is_tsx: bool) -> Self {
        Self {
            file_path: path.to_owned(),
            source,
            is_tsx,
            data: SourceData::default(),
            comments: Vec::new(),
            imported_names: FxHashSet::default(),
            element_helpers: FxHashSet::default(),
            consumed_jsdoc: FxHashSet::default(),
            namespace_stack: Vec::new(),
            scope_path: Vec::new(),
            scope_children: Vec::new(),
            module_children: 0,
            pending_display_name_renames: Vec::new(),
            aliased_away: FxHashSet::default(),
            pending_wrappers: Vec::new(),
            pending_aliases: Vec::new(),
            pending_factory_calls: Vec::new(),
            pending_factory_props: Vec::new(),
            alias_candidate: None,
            pending_function_aliases: Vec::new(),
            cast_component_aliases: Default::default(),
            pending_local_exports: Vec::new(),
            decline_reason: None,
            argument_declined: false,
            name_uses: Default::default(),
            takes_a_second_parameter: FxHashSet::default(),
            exported_locals: FxHashMap::default(),
            anonymous_default: None,
            attached_to: Vec::new(),
            function_depth: 0,
            ambient_depth: 0,
            enum_unions: rustc_hash::FxHashMap::default(),
            function_type_params: Vec::new(),
            body_result_keys: Vec::new(),
            body_scopes: Default::default(),
            pending_classes: Vec::new(),
            props_params: Vec::new(),
            body_defaults: Vec::new(),
        }
    }

    /// Record that a recognized-but-malformed AST shape was skipped — distinct
    /// from "wrong shape, not a candidate at all" (which stays silent). Used by
    /// `classify_type_alias`'s Omit/Pick/Partial/Required/Readonly arms and the
    /// component-detector chains in `visit.rs` when a shape matches a known
    /// pattern but is missing/malformed pieces the pattern requires.
    pub(super) fn record_skip(&mut self, code: DiagnosticCode, message: impl Into<String>, span: Span) {
        let (line, column) = line_and_column(self.source, span.start);
        self.data.diagnostics.push(
            Diagnostic::new(DiagnosticSeverity::Info, code, message)
                .with_file(self.file_path.to_string())
                .with_position(line, column),
        );
    }

    /// A component declared inside a function body: reported, not mapped (see `function_depth`).
    pub(super) fn skip_local_component(&mut self, name: &str, span: Span) {
        self.record_skip(
            DiagnosticCode::SkippedCandidate,
            format!("'{name}' is declared inside a function body, so no module can import it"),
            span,
        );
    }

    /// Enter a region of `kind` inside the current one; pair with `leave_scope`.
    pub(super) fn enter_scope(&mut self, kind: ScopeKind) {
        let siblings = self.scope_children.last_mut().unwrap_or(&mut self.module_children);
        let ordinal = *siblings;
        *siblings += 1;
        self.scope_path.push(ScopeStep { kind, ordinal });
        self.scope_children.push(0);
    }

    /// Leave the region `enter_scope` entered last.
    pub(super) fn leave_scope(&mut self) {
        self.scope_path.pop();
        self.scope_children.pop();
    }

    /// The scope of a declaration at the node being visited.
    pub(super) fn current_scope(&self) -> DeclarationScope {
        DeclarationScope::new(self.scope_path.clone())
    }

    /// Store `alias`, synthesized for an inline props type, under a name no alias of the file has yet: a key an enum
    /// merge removed leaves fewer aliases than names given out, so the count alone would name an earlier one again.
    pub(super) fn insert_synthesized_alias(&mut self, alias: CollectedTypeAlias) -> String {
        let mut index = self.data.type_aliases.len();
        loop {
            let bare = crate::types::synthesized_alias_name(index);
            let key = self.scoped_key(&bare);
            if let std::collections::hash_map::Entry::Vacant(entry) = self.data.type_aliases.entry(key) {
                entry.insert(alias);
                return bare;
            }
            index += 1;
        }
    }

    pub(super) fn scoped_key(&self, name: &str) -> String {
        if self.namespace_stack.is_empty() {
            format!("{}:{}", self.file_path, name)
        } else {
            format!("{}:{}.{}", self.file_path, self.namespace_stack.join("."), name)
        }
    }

    /// `declare const Primitive: Primitives`: the type of a value declared without an initializer, as the alias
    /// `typeof Primitive` (a name no source can write), so `typeof Primitive.div` and `(typeof NODES)[number]` can be
    /// read from it. A declared object or intersection with static component members is indexed as well.
    pub(super) fn record_declared_value_type(&mut self, declarator: &VariableDeclarator<'_>) {
        let (BindingPattern::BindingIdentifier(id), Some(annotation)) = (&declarator.id, &declarator.type_annotation)
        else {
            return;
        };
        let target = match self.ts_type_to_collected(&annotation.type_annotation) {
            // `declare const X: readonly ["a", "b"]` is read as the tuple it holds.
            crate::types::CollectedType::Readonly(inner) => *inner,
            other => other,
        };
        // Keep static component members on a callable value without indexing arbitrary object declarations.
        // A member is one when it is typed as a component or as another value (`Option: typeof Option`), whose own
        // declaration says whether that is a component.
        let has_component_member = |fields: &[crate::types::CollectedObjectField]| {
            fields.iter().any(|field| {
                matches!(&field.collected_type, crate::types::CollectedType::Named { name, .. }
                    if name.ends_with("Component"))
                    || matches!(&field.collected_type, crate::types::CollectedType::TypeOf(_))
            })
        };
        let static_components = match &target {
            crate::types::CollectedType::Intersection(members) => members.iter().any(|member| match member {
                crate::types::CollectedType::Object(fields) => has_component_member(fields),
                _ => false,
            }),
            crate::types::CollectedType::Object(fields) => has_component_member(fields),
            _ => false,
        };
        // A literal is the type of `declare const SHOW_PARENT: "SHOW_PARENT"`, which `typeof SHOW_PARENT` names, and
        // `unique symbol` that of `declare const brand: unique symbol`.
        if !matches!(
            target,
            crate::types::CollectedType::Named { .. }
                | crate::types::CollectedType::Tuple(_)
                | crate::types::CollectedType::StringLiteral(_)
                | crate::types::CollectedType::NumberLiteral(_)
                | crate::types::CollectedType::BoolLiteral(_)
                | crate::types::CollectedType::UniqueSymbol
        ) && !static_components
        {
            return;
        }
        let mut key = self.scoped_key(&format!("typeof {}", id.name));
        key.extend(self.current_scope().local_key_suffix());
        self.data
            .type_aliases
            .entry(key)
            .or_insert(crate::types::CollectedTypeAlias::Passthrough { target, file_path: self.file_path.clone() });
    }

    /// `const { size = 'md' } = props` in the body of a function whose first parameter is `props`: the defaults the
    /// component declares there, like a destructured parameter's.
    pub(super) fn record_body_defaults(&mut self, declarator: &VariableDeclarator<'_>) {
        let (BindingPattern::ObjectPattern(pattern), Some(Expression::Identifier(init))) =
            (&declarator.id, &declarator.init)
        else {
            return;
        };
        let Some((Some(props), start, end)) = self.props_params.last() else { return };
        if props.as_str() != init.name.as_str() {
            return;
        }
        let (start, end) = (*start, *end);
        let defaults = self.pattern_defaults(pattern);
        if !defaults.is_empty() {
            self.body_defaults.push((start, end, defaults));
        }
    }

    pub(super) fn record_function_type_params(
        &mut self,
        span: Span,
        type_parameters: Option<&oxc_ast::ast::TSTypeParameterDeclaration<'_>>,
    ) {
        let Some(declaration) = type_parameters else { return };
        let names: Vec<CompactString> = declaration.params.iter().map(|p| p.name.name.as_str().into()).collect();
        if !names.is_empty() {
            self.function_type_params.push((span.start, span.end, names));
        }
    }

    /// Inside `namespace X {}` a sibling is written by its bare name but stored as `X.Name`, so a reference to it
    /// would never find its declaration. Run when the innermost namespace's body has been walked, with every
    /// member declared: rewrites the references in the namespace's aliases and interfaces to the qualified key,
    /// except where a type parameter of the declaration shadows the name.
    pub(super) fn qualify_namespace_references(&mut self) {
        let prefix = self.namespace_stack.join(".");
        // `@types/react`'s `React` namespace is looked up bare, by the index's own fallback (`NamedTypeIndex::lookup_*`).
        if prefix == "React" {
            return;
        }
        let key_prefix = format!("{}:{prefix}.", self.file_path);
        let direct = |key: &str| key.strip_prefix(key_prefix.as_str()).filter(|rest| !rest.contains('.')).is_some();
        let members: FxHashSet<CompactString> = self
            .data
            .type_aliases
            .keys()
            .chain(self.data.interfaces.keys())
            .filter(|key| direct(key))
            .filter_map(|key| key.strip_prefix(key_prefix.as_str()))
            .map(CompactString::from)
            .collect();
        if members.is_empty() {
            return;
        }
        let qualified = |params: Option<&Vec<CompactString>>, name: &str| -> Option<CompactString> {
            if params.is_some_and(|p| p.iter().any(|p| p == name)) || !members.contains(name) {
                return None;
            }
            Some(format!("{prefix}.{name}").into())
        };
        for (key, alias) in self.data.type_aliases.iter_mut().filter(|(key, _)| direct(key)) {
            let params = self.data.type_alias_params.get(key);
            *alias = alias.rename_named(&|name: &str| qualified(params, name));
        }
        for (key, interface) in self.data.interfaces.iter_mut().filter(|(key, _)| direct(key)) {
            let params = self.data.interface_type_params.get(key);
            let rename = |name: &str| qualified(params, name);
            for prop in &mut interface.props {
                prop.collected_type = prop.collected_type.rename_named(&rename);
            }
            for extends in &mut interface.extends {
                *extends = extends.map_type_args(|arg| arg.rename_named(&rename));
                if let ExtendsRef::SameFile { name, .. } = extends
                    && let Some(renamed) = rename(name)
                {
                    *name = renamed;
                }
            }
        }
    }

    fn finish(mut self) -> SourceData {
        for (key, start) in std::mem::take(&mut self.body_result_keys) {
            if let (Some(result), Some(scope)) =
                (self.data.function_results.get_mut(&key), self.body_scopes.get(&start))
            {
                result.scope = scope.clone();
            }
        }
        for (key, name, params, scope) in std::mem::take(&mut self.pending_classes) {
            if self.data.interfaces.contains_key(&key) || self.data.type_aliases.contains_key(&key) {
                continue;
            }
            self.data.class_scopes.insert(key.clone(), scope.clone());
            self.data.interfaces.insert(
                key.clone(),
                crate::types::CollectedInterface {
                    scoped_key: key.clone(),
                    name,
                    scope,
                    file_path: self.file_path.clone(),
                    props: Vec::new(),
                    extends: Vec::new(),
                    description: String::new(),
                    tags: Default::default(),
                },
            );
            if !params.is_empty() {
                self.data.interface_type_params.insert(key, params);
            }
        }
        self.promote_function_aliases();
        self.promote_wrapper_calls();
        self.promote_identifier_aliases();
        self.promote_factory_calls();
        self.attach_factory_props();
        self.promote_reexported_imports();
        // Filtered by original identifier first, before any displayName rename
        // below can change what identifier a mapping currently answers to.
        if !self.aliased_away.is_empty() {
            // An exported base is public under its own name too (`export function Card`, `export const MemoCard =
            // memo(Card)`); only an implementation-only base is hidden behind its alias.
            let exported: rustc_hash::FxHashSet<&str> = self
                .data
                .exports
                .iter()
                .filter_map(|e| match e {
                    crate::types::LexedExport::LocalDeclaration { name, .. } => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            let hidden: FxHashSet<CompactString> =
                self.aliased_away.iter().filter(|n| !exported.contains(n.as_str())).cloned().collect();
            self.data.component_mappings.retain(|m| match uses::Subject::of(m) {
                uses::Subject::Local(name) => !hidden.contains(&name),
                uses::Subject::Inline(_) => true,
            });
        }
        let exports = self.component_exports();
        self.drop_functions_used_only_as_functions(&exports);
        for mapping in &mut self.data.component_mappings {
            mapping.exports = exports.get(&uses::Subject::of(mapping)).cloned().unwrap_or_default();
            for (start, end, defaults) in &self.body_defaults {
                if *start >= mapping.span_start && *end <= mapping.span_end {
                    for (name, default) in defaults {
                        mapping.param_defaults.entry(name.clone()).or_insert_with(|| default.clone());
                    }
                }
            }
            for (start, end, params) in &self.function_type_params {
                if *start >= mapping.span_start && *end <= mapping.span_end {
                    for param in params {
                        // The render callback's own parameters are in scope for its props only (`factory_type_params`).
                        if !mapping.type_params.contains(param) && !mapping.factory_type_params.contains(param) {
                            mapping.type_params.push(param.clone());
                        }
                    }
                }
            }
        }
        let mut named_by_display_name = FxHashSet::default();
        for (obj_name, display_name) in self.pending_display_name_renames.drain(..) {
            if let Some(index) = self.data.component_mappings.iter().position(|m| m.is_binding_named(&obj_name)) {
                self.data.component_mappings[index].component_name = display_name;
                named_by_display_name.insert(index);
            }
        }
        self.name_by_the_export(&named_by_display_name);
        self.name_the_anonymous_default();
        self.data
    }

    /// A component its module exports under one name other than its own is reported under that name:
    /// `export { _Card as Card }` is `Card`. The one place that names a component after an export; the exports
    /// themselves are what identify it (ADR 0027). Left alone: a component with a `displayName`, one exported under
    /// its own name or under several others, a sub-component (reached through a path) and one whose export name
    /// another component already has.
    fn name_by_the_export(&mut self, named_by_display_name: &FxHashSet<usize>) {
        let mappings = &self.data.component_mappings;
        let renames: Vec<(usize, String)> = mappings
            .iter()
            .enumerate()
            .filter(|(index, mapping)| mapping.bound && !named_by_display_name.contains(index))
            .filter_map(|(index, mapping)| {
                let mut named = mapping.exports.iter().filter(|e| e.members.is_empty() && e.name != "default");
                let (export, None) = (named.next()?, named.next()) else { return None };
                let free = mappings.iter().all(|other| other.component_name != export.name);
                (free && export.name != mapping.component_name).then(|| (index, export.name.clone()))
            })
            .collect();
        let mut taken = FxHashSet::default();
        for (index, name) in renames {
            if taken.insert(name.clone()) {
                let mapping = &mut self.data.component_mappings[index];
                mapping.local_name = Some(std::mem::replace(&mut mapping.component_name, name));
            }
        }
    }

    /// `import { A } from "./a"; export { A }` re-exports `A` exactly like `export { A } from "./a"`, and
    /// `import * as a from "./a"; export { a as A }` like `export * as A from "./a"`; barrels and bundled typings
    /// (radix-ui's) use both spellings, and only the second names a source file to follow.
    fn promote_reexported_imports(&mut self) {
        for (index, local) in std::mem::take(&mut self.pending_local_exports) {
            let Some(binding) = self.data.imports.iter().find(|imp| imp.local_name.as_str() == local) else { continue };
            let crate::types::LexedExport::LocalDeclaration { name, is_type_only, .. } = &self.data.exports[index]
            else {
                continue;
            };
            if binding.exported_name.as_str() == "*" {
                self.data.exports[index] = crate::types::LexedExport::ReExportNamespace {
                    namespace: name.clone(),
                    source_specifier: binding.specifier.clone(),
                };
                continue;
            }
            self.data.exports[index] = crate::types::LexedExport::ReExportNamed {
                local_name: name.clone(),
                source_name: binding.exported_name.to_string(),
                source_specifier: binding.specifier.clone(),
                is_type_only: *is_type_only || binding.is_type_only,
            };
        }
    }

    // ─── Import source specifier lookup ──────────────────────────────────────

    pub(super) fn find_import_specifier(&self, local_name: &str) -> Option<String> {
        self.data.imports.iter().find(|imp| imp.local_name.as_str() == local_name).map(|imp| imp.specifier.clone())
    }

    /// Whether `name` here can be React's (imported from React) or a global (not imported at all): an element-like
    /// type name imported from another module is that module's type.
    /// Which React API a call's callee names, by where it was imported from and not by what it is called:
    /// `forwardRef`, `React.forwardRef`, `R.forwardRef` for `import * as R from "react"`, and `import { forwardRef as fr }`
    /// all name the same one, while a `forwardRef` imported from another module is not React's. A name no import binds
    /// (the global `React`, or `const { forwardRef } = React`) is read as written.
    pub(super) fn react_api(&self, callee: &Expression<'_>) -> Option<ReactApi> {
        let import_of = |local: &str| self.data.imports.iter().find(|import| import.local_name.as_str() == local);
        match component::peel_expr(callee) {
            Expression::Identifier(id) => match import_of(id.name.as_str()) {
                Some(import) if is_react_module(&import.specifier) => {
                    ReactApi::of_export(import.exported_name.as_str())
                }
                Some(_) => None,
                None => ReactApi::of_export(id.name.as_str()),
            },
            Expression::StaticMemberExpression(member) => {
                let Expression::Identifier(object) = component::peel_expr(&member.object) else { return None };
                let api = ReactApi::of_export(member.property.name.as_str())?;
                match import_of(object.name.as_str()) {
                    Some(import)
                        if is_react_module(&import.specifier)
                            && matches!(import.exported_name.as_str(), "*" | "default") =>
                    {
                        Some(api)
                    }
                    Some(_) => None,
                    None => (object.name == "React").then_some(api),
                }
            }
            _ => None,
        }
    }

    /// The name React exports a type under, for a type or class name as written (`FC`, `React.FC`, `R.FC`), by where
    /// it was imported from and not by what it is called: `import { FC as Fn } from "react"` names `FC`, while an `FC`
    /// imported from another module is not React's. A name no import binds (the global `React` namespace) is read as
    /// written, as in `react_api`.
    pub(super) fn react_type_export(&self, written: &str) -> Option<String> {
        let import_of = |local: &str| self.data.imports.iter().find(|import| import.local_name.as_str() == local);
        match written.split_once('.') {
            None => match import_of(written) {
                Some(import) if is_react_module(&import.specifier) => Some(import.exported_name.to_string()),
                Some(_) => None,
                None => Some(written.to_owned()),
            },
            Some((object, member)) if !member.contains('.') => match import_of(object) {
                Some(import)
                    if is_react_module(&import.specifier)
                        && matches!(import.exported_name.as_str(), "*" | "default") =>
                {
                    Some(member.to_owned())
                }
                Some(_) => None,
                None => (object == "React").then(|| member.to_owned()),
            },
            Some(_) => None,
        }
    }

    pub(super) fn may_be_react(&self, name: &str) -> bool {
        self.data
            .imports
            .iter()
            .find(|imp| imp.local_name.as_str() == name)
            .is_none_or(|imp| is_react_module(&imp.specifier))
    }

    // ─── ExtendsRef classification ────────────────────────────────────────────

    pub(super) fn classify_extends(&self, name: &str, type_args: Vec<CollectedType>) -> ExtendsRef {
        // Strip "React." prefix for lookup in builtin tables
        let lookup_name = name.strip_prefix("React.").unwrap_or(name);

        // SVGAttributes/SVGProps/HTMLProps carry no element in their own name —
        // unlike html_element_for's other entries (ButtonHTMLAttributes, etc.),
        // where the element is baked into the interface name itself. Real call
        // sites always supply a concrete DOM element as the type argument
        // (`SVGAttributes<SVGSVGElement>`, `HTMLProps<HTMLDivElement>`) — derive
        // the element from that instead of falling through to html_element_for's
        // static result (None for SVGAttributes/SVGProps, a generic "div"
        // fallback for HTMLProps) whenever it's one this crate recognizes.
        if matches!(lookup_name, "SVGAttributes" | "SVGProps" | "HTMLProps")
            && let Some(element) = type_args.first().and_then(crate::react_types::html_element_from_collected)
        {
            return ExtendsRef::Builtin { name: name.into(), element: Some(element.to_owned()), type_args };
        }

        if let Some(element) = crate::react_types::html_element_for(lookup_name) {
            return ExtendsRef::Builtin { name: name.into(), element: Some(element.to_owned()), type_args };
        }
        if crate::react_types::is_react_builtin(lookup_name, &rustc_hash::FxHashSet::default()) {
            return ExtendsRef::Builtin { name: name.into(), element: None, type_args };
        }
        // Check if imported
        if self.imported_names.contains(name) {
            return ExtendsRef::Imported {
                local_name: name.into(),
                type_args,
                source_specifier: self.find_import_specifier(name),
            };
        }
        ExtendsRef::SameFile { name: name.into(), type_args }
    }

    // ─── TSTypeName → String ──────────────────────────────────────────────────

    pub(super) fn ts_type_name_str<'a>(&self, name: &TSTypeName<'a>) -> String {
        match name {
            TSTypeName::IdentifierReference(id) => id.name.as_str().to_owned(),
            TSTypeName::QualifiedName(q) => {
                format!("{}.{}", self.ts_type_name_str(&q.left), q.right.name.as_str())
            }
            TSTypeName::ThisExpression(_) => "this".to_owned(),
        }
    }

    // ─── TSTypeParameterInstantiation → Vec<CollectedType> ───────────────────

    pub(super) fn extract_type_args<'a>(
        &mut self,
        type_params: &Option<OxcBox<'a, TSTypeParameterInstantiation<'a>>>,
    ) -> Vec<CollectedType> {
        match type_params {
            Some(tp) => tp.params.iter().map(|p| self.ts_type_to_collected_at_depth(p, 0)).collect(),
            None => vec![],
        }
    }

    /// Record the defaults of a declaration's type parameters (`<TLength = string | 0, TTime = string>`), when any has one.
    pub(super) fn record_type_param_defaults<'a>(&mut self, key: &str, params: &[TSTypeParameter<'a>]) {
        let defaults: Vec<Option<CollectedType>> =
            params.iter().map(|p| p.default.as_ref().map(|d| self.ts_type_to_collected(d))).collect();
        if defaults.iter().any(Option::is_some) {
            self.data.type_param_defaults.insert(key.to_owned(), defaults);
        }
    }

    // ─── TSType → CollectedType ───────────────────────────────────────────────

    pub(super) fn ts_type_to_collected<'a>(&mut self, ty: &TSType<'a>) -> CollectedType {
        self.ts_type_to_collected_at_depth(ty, 0)
    }

    fn ts_type_to_collected_at_depth<'a>(&mut self, ty: &TSType<'a>, depth: u8) -> CollectedType {
        if depth > MAX_TYPE_COLLECT_DEPTH {
            use oxc_span::GetSpan;
            let span = ty.span();
            self.data.diagnostics.push(Diagnostic {
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "Type nesting exceeds maximum extractor recursion depth ({depth} > {MAX_TYPE_COLLECT_DEPTH})"
                ),
                file: Some(self.file_path.to_string()),
                line: None,
                column: None,
                help: Some("This may indicate a deeply chained conditional or mapped type.".into()),
                code: DiagnosticCode::MaxDepthExceeded,
                affects: Vec::new(),
            });
            let raw = self.source[span.start as usize..span.end as usize].to_owned();
            return CollectedType::Raw(raw);
        }
        match ty {
            TSType::TSStringKeyword(_) => CollectedType::String,
            TSType::TSNumberKeyword(_) => CollectedType::Number,
            TSType::TSBooleanKeyword(_) => CollectedType::Boolean,
            TSType::TSNullKeyword(_) => CollectedType::Null,
            TSType::TSUndefinedKeyword(_) => CollectedType::Undefined,
            TSType::TSAnyKeyword(_) => CollectedType::Any,
            TSType::TSNeverKeyword(_) => CollectedType::Never,
            TSType::TSUnknownKeyword(_) => CollectedType::Unknown,
            TSType::TSVoidKeyword(_) => CollectedType::Void,
            TSType::TSBigIntKeyword(_) => CollectedType::BigInt,
            TSType::TSSymbolKeyword(_) => CollectedType::Symbol,
            TSType::TSObjectKeyword(_) => CollectedType::Named { name: "object".into(), args: vec![] },

            TSType::TSLiteralType(lit) => match &lit.literal {
                TSLiteral::StringLiteral(s) => CollectedType::StringLiteral(js_text::lossy(s.value).as_ref().into()),
                TSLiteral::NumericLiteral(n) => CollectedType::NumberLiteral(n.value),
                TSLiteral::BooleanLiteral(b) => CollectedType::BoolLiteral(b.value),
                TSLiteral::BigIntLiteral(b) => CollectedType::BigIntLiteral(b.value.as_str().into()),
                // `-1` and `-1n`, the only prefix expressions a literal type allows.
                TSLiteral::UnaryExpression(u) => match (&u.operator, &u.argument) {
                    (UnaryOperator::UnaryNegation, Expression::NumericLiteral(n)) => {
                        CollectedType::NumberLiteral(-n.value)
                    }
                    (UnaryOperator::UnaryNegation, Expression::BigIntLiteral(b)) => {
                        CollectedType::BigIntLiteral(format!("-{}", b.value.as_str()).into())
                    }
                    _ => CollectedType::Raw(self.source[u.span.start as usize..u.span.end as usize].to_owned()),
                },
                _ => CollectedType::Raw(self.source[lit.span.start as usize..lit.span.end as usize].to_owned()),
            },

            TSType::TSTypeReference(tr) => {
                let name: CompactString = self.ts_type_name_str(&tr.type_name).into();
                let args = tr
                    .type_arguments
                    .as_ref()
                    .map(|ta| ta.params.iter().map(|p| self.ts_type_to_collected_at_depth(p, depth + 1)).collect())
                    .unwrap_or_default();
                CollectedType::Named { name, args }
            }

            TSType::TSTypeQuery(q) => {
                let name = self.ts_type_query_name(q);
                CollectedType::TypeOf(name.into())
            }

            TSType::TSUnionType(u) => {
                let members: Vec<CollectedType> =
                    u.types.iter().map(|t| self.ts_type_to_collected_at_depth(t, depth + 1)).collect();
                CollectedType::Union(members)
            }

            TSType::TSIntersectionType(i) => {
                let members: Vec<CollectedType> =
                    i.types.iter().map(|t| self.ts_type_to_collected_at_depth(t, depth + 1)).collect();
                CollectedType::Intersection(members)
            }

            TSType::TSArrayType(a) => {
                CollectedType::Array(Box::new(self.ts_type_to_collected_at_depth(&a.element_type, depth + 1)))
            }

            TSType::TSTupleType(t) => CollectedType::Tuple(
                t.element_types.iter().map(|el| self.ts_tuple_element_to_collected(el, depth + 1)).collect(),
            ),

            TSType::TSTypeLiteral(lit) => {
                let callables = lit
                    .members
                    .iter()
                    .filter(|member| {
                        matches!(
                            member,
                            TSSignature::TSCallSignatureDeclaration(_)
                                | TSSignature::TSConstructSignatureDeclaration(_)
                        )
                    })
                    .count();
                let accessors = Accessors::of(&lit.members);
                let fields: Vec<CollectedObjectField> = lit
                    .members
                    .iter()
                    .filter(|member| !accessors.is_shadowed_setter(member))
                    .filter_map(|member| {
                        let field = self.ts_signature_to_object_field(member, depth + 1)?;
                        Some(CollectedObjectField {
                            readonly: field.readonly || accessors.is_lone_getter(member),
                            ..field
                        })
                    })
                    .collect();
                if callables == 0 {
                    return CollectedType::Object(fields);
                }
                let mut signatures: Vec<CollectedSignature> = lit
                    .members
                    .iter()
                    .filter_map(|member| {
                        let (kind, type_parameters, params, return_type) = match member {
                            TSSignature::TSCallSignatureDeclaration(call) => {
                                (SignatureKind::Call, &call.type_parameters, &call.params, &call.return_type)
                            }
                            TSSignature::TSConstructSignatureDeclaration(new) => {
                                (SignatureKind::Construct, &new.type_parameters, &new.params, &new.return_type)
                            }
                            TSSignature::TSIndexSignature(_)
                            | TSSignature::TSPropertySignature(_)
                            | TSSignature::TSMethodSignature(_) => return None,
                        };
                        let (params, param_names, param_kinds) =
                            collect_params(params, |t| self.ts_type_to_collected_at_depth(t, depth + 1));
                        let return_type = return_type
                            .as_ref()
                            .map(|rt| self.ts_type_to_collected_at_depth(&rt.type_annotation, depth + 1))
                            .unwrap_or(CollectedType::Any);
                        Some(CollectedSignature {
                            kind,
                            type_params: type_param_names(type_parameters.as_deref()),
                            params,
                            param_names,
                            param_kinds,
                            return_type,
                        })
                    })
                    .collect();
                // `{ (a: string): number }` alone is a function type.
                if fields.is_empty() && signatures.len() == 1 && signatures[0].kind == SignatureKind::Call {
                    let only = signatures.swap_remove(0);
                    return CollectedType::Function {
                        type_params: only.type_params,
                        params: only.params,
                        param_names: only.param_names,
                        param_kinds: only.param_kinds,
                        return_type: Box::new(only.return_type),
                    };
                }
                CollectedType::Callable { signatures, fields }
            }

            TSType::TSFunctionType(f) => {
                // In OXC 0.135, FormalParameter has type_annotation as a separate field
                let (params, param_names, param_kinds) =
                    collect_params(&f.params, |t| self.ts_type_to_collected_at_depth(t, depth + 1));
                // return_type on TSFunctionType is Box<TSTypeAnnotation> (not Option)
                let return_type = self.ts_type_to_collected_at_depth(&f.return_type.type_annotation, depth + 1);
                CollectedType::Function {
                    type_params: type_param_names(f.type_parameters.as_deref()),
                    params,
                    param_names,
                    param_kinds,
                    return_type: Box::new(return_type),
                }
            }

            TSType::TSIndexedAccessType(ia) => CollectedType::IndexedAccess {
                obj: Box::new(self.ts_type_to_collected_at_depth(&ia.object_type, depth + 1)),
                key: Box::new(self.ts_type_to_collected_at_depth(&ia.index_type, depth + 1)),
            },

            TSType::TSTemplateLiteralType(tl) => {
                let mut parts: Vec<CollectedType> = Vec::new();
                for (i, quasi) in tl.quasis.iter().enumerate() {
                    let s = quasi.value.raw.as_str();
                    if !s.is_empty() {
                        parts.push(CollectedType::StringLiteral(s.into()));
                    }
                    if let Some(ty) = tl.types.get(i) {
                        parts.push(self.ts_type_to_collected_at_depth(ty, depth + 1));
                    }
                }
                CollectedType::TemplateLiteral(parts)
            }

            TSType::TSConditionalType(c) => CollectedType::Conditional {
                check: Box::new(self.ts_type_to_collected_at_depth(&c.check_type, depth + 1)),
                extends_type: Box::new(self.ts_type_to_collected_at_depth(&c.extends_type, depth + 1)),
                true_type: Box::new(self.ts_type_to_collected_at_depth(&c.true_type, depth + 1)),
                false_type: Box::new(self.ts_type_to_collected_at_depth(&c.false_type, depth + 1)),
            },

            TSType::TSMappedType(m) => {
                // In OXC 0.135, TSMappedType has `constraint: TSType` directly (not via
                // type_parameter) and `type_annotation: Option<TSType>` (not Box<TSTypeAnnotation>)
                let constraint = self.ts_type_to_collected_at_depth(&m.constraint, depth + 1);
                let key_type = match &m.name_type {
                    None => constraint,
                    // `as K extends X ? never : K` keeps the keys `Exclude<Keys, X>` does, and `? K : never` those
                    // `Extract` does. Any other `as` makes keys no type here can say: the keys are kept as written
                    // (`Keys as Remap<K>`), which no key set evaluates, so the type is shown by name in a prop and
                    // diagnosed where it is read as props.
                    Some(remap) => match key_filter(remap, m.key.name.as_str()) {
                        Some((utility, filter)) => CollectedType::Named {
                            name: utility.into(),
                            args: vec![constraint, self.ts_type_to_collected_at_depth(filter, depth + 1)],
                        },
                        None => {
                            use oxc_span::GetSpan;
                            let written = m.constraint.span().start as usize..remap.span().end as usize;
                            CollectedType::Raw(self.source[written].to_owned())
                        }
                    },
                };
                let value_type = m
                    .type_annotation
                    .as_ref()
                    .map(|ta| self.ts_type_to_collected_at_depth(ta, depth + 1))
                    .unwrap_or(CollectedType::Unknown);
                CollectedType::Mapped {
                    param: m.key.name.as_str().into(),
                    key_type: Box::new(key_type),
                    value_type: Box::new(value_type),
                    optional: m.optional.map(|modifier| modifier != TSMappedTypeModifierOperator::Minus),
                }
            }

            TSType::TSParenthesizedType(p) => {
                // Unwrap parentheses — (Type) → Type
                self.ts_type_to_collected_at_depth(&p.type_annotation, depth + 1)
            }

            // TSTypeOperatorType covers keyof, unique, readonly. `keyof` is kept
            // structured (its operand may itself need substitution or resolution —
            // see `CollectedType::KeyOf`), and so does `readonly`. `unique symbol` is its own type, which
            // `typeof` the value declared with it names; `unique` on anything else (an error) is peeled. Neither is
            // captured as raw source text, which made `readonly string[]` (real @types/react's
            // ButtonHTMLAttributes `defaultValue`/`value` shape) degrade to Opaque even though the element type is
            // fully knowable.
            TSType::TSTypeOperatorType(op) => match op.operator {
                TSTypeOperatorOperator::Keyof => {
                    CollectedType::KeyOf(Box::new(self.ts_type_to_collected_at_depth(&op.type_annotation, depth + 1)))
                }
                TSTypeOperatorOperator::Readonly => CollectedType::Readonly(Box::new(
                    self.ts_type_to_collected_at_depth(&op.type_annotation, depth + 1),
                )),
                TSTypeOperatorOperator::Unique => match &op.type_annotation {
                    TSType::TSSymbolKeyword(_) => CollectedType::UniqueSymbol,
                    other => self.ts_type_to_collected_at_depth(other, depth + 1),
                },
            },

            TSType::TSInferType(i) => {
                let raw = self.source[i.span.start as usize..i.span.end as usize].to_owned();
                CollectedType::Raw(raw)
            }

            // Anything else: capture raw source text as fallback
            _ => {
                use oxc_span::GetSpan;
                let span = ty.span();
                let raw = self.source[span.start as usize..span.end as usize].to_owned();
                CollectedType::Raw(raw)
            }
        }
    }

    /// Convert a `TSTupleElement` (which is a superset of `TSType`) to a [`CollectedTupleElement`]: its type as
    /// written, its label, and whether it is optional (`T?`, `name?: T`) or a rest element (`...T`, `...name: T`).
    pub(super) fn ts_tuple_element_to_collected<'a>(
        &mut self,
        el: &TSTupleElement<'a>,
        depth: u8,
    ) -> CollectedTupleElement {
        match el {
            TSTupleElement::TSOptionalType(o) => CollectedTupleElement {
                kind: ParamKind::Optional,
                ..CollectedTupleElement::required(self.ts_type_to_collected_at_depth(&o.type_annotation, depth + 1))
            },
            // `...name: T` is a rest element around a labelled member.
            TSTupleElement::TSRestType(r) => {
                let (label, ty) = match &r.type_annotation {
                    TSType::TSNamedTupleMember(named) => {
                        let inner = self.ts_tuple_element_to_collected(&named.element_type, depth + 1);
                        (Some(CompactString::from(named.label.name.as_str())), inner.element_type)
                    }
                    other => (None, self.ts_type_to_collected_at_depth(other, depth + 1)),
                };
                CollectedTupleElement { element_type: ty, kind: ParamKind::Rest, label }
            }
            TSTupleElement::TSNamedTupleMember(named) => {
                let inner = self.ts_tuple_element_to_collected(&named.element_type, depth + 1);
                let kind = if named.optional { ParamKind::Optional } else { inner.kind };
                CollectedTupleElement { kind, label: Some(named.label.name.as_str().into()), ..inner }
            }
            // The remaining variants are the plain `TSType`s the element inherits.
            other => CollectedTupleElement::required(match other.as_ts_type() {
                Some(ty) => self.ts_type_to_collected_at_depth(ty, depth + 1),
                None => {
                    use oxc_span::GetSpan;
                    let span = other.span();
                    CollectedType::Raw(self.source[span.start as usize..span.end as usize].to_owned())
                }
            }),
        }
    }

    pub(super) fn ts_type_query_name<'a>(&self, q: &TSTypeQuery<'a>) -> String {
        // TSTypeQueryExprName can be Identifier or a qualified name
        // Capture the source text of the expression name
        use oxc_span::GetSpan;
        let span = q.expr_name.span();
        self.source[span.start as usize..span.end as usize].to_owned()
    }

    pub(super) fn ts_signature_to_object_field<'a>(
        &mut self,
        member: &TSSignature<'a>,
        depth: u8,
    ) -> Option<CollectedObjectField> {
        match member {
            TSSignature::TSPropertySignature(sig) => {
                let name = js_text::property_name(&sig.key.static_name()?);
                let collected_type = sig
                    .type_annotation
                    .as_ref()
                    .map(|ta| self.ts_type_to_collected_at_depth(&ta.type_annotation, depth + 1))
                    .unwrap_or(CollectedType::Any);
                let (description, tags) = self.find_jsdoc_with_tags(sig.span.start);
                Some(CollectedObjectField {
                    name,
                    collected_type,
                    required: !sig.optional,
                    description,
                    readonly: sig.readonly,
                    index_key: None,
                    tags,
                })
            }
            TSSignature::TSIndexSignature(sig) => {
                let key = self.ts_type_to_collected_at_depth(&sig.parameter.type_annotation.type_annotation, depth + 1);
                Some(CollectedObjectField {
                    name: sig.parameter.name.to_string(),
                    collected_type: self.ts_type_to_collected_at_depth(&sig.type_annotation.type_annotation, depth + 1),
                    required: true,
                    description: self.find_jsdoc(sig.span.start),
                    readonly: sig.readonly,
                    index_key: Some(Box::new(key)),
                    tags: Default::default(),
                })
            }
            TSSignature::TSMethodSignature(sig) => {
                let name = js_text::property_name(&sig.key.static_name()?);
                let collected_type =
                    self.method_signature_type(sig, |this, t| this.ts_type_to_collected_at_depth(t, depth + 1));
                let (description, tags) = self.find_jsdoc_with_tags(sig.span.start);
                Some(CollectedObjectField {
                    name,
                    collected_type,
                    required: !sig.optional,
                    description,
                    readonly: false,
                    index_key: None,
                    tags,
                })
            }
            _ => None,
        }
    }

    // ─── TSTypeReference helpers ──────────────────────────────────────────────

    /// Extract the name part of a TSTypeReference (for checking FC, forwardRef, etc.)
    pub(super) fn extract_type_ref_name<'a>(&self, tr: &TSTypeReference<'a>) -> String {
        self.ts_type_name_str(&tr.type_name)
    }

    /// Extract the first type argument name from a type ref's type params.
    ///
    /// Used for `FC<ButtonProps>` → "ButtonProps".
    /// Handles `PropsWithChildren<P>` and `Readonly<P>` wrappers.
    pub(super) fn extract_props_arg<'a>(
        &mut self,
        type_params: &Option<OxcBox<'a, TSTypeParameterInstantiation<'a>>>,
    ) -> Option<(CompactString, Vec<CollectedType>)> {
        let tp = type_params.as_ref()?;
        let first = tp.params.first()?;
        self.extract_type_name_from_type(first)
    }

    /// Get the (name, type_args) of a TSType if it's a simple named reference.
    ///
    /// Unwraps single-layer wrappers like `PropsWithChildren<P>` and `Readonly<P>`.
    pub(super) fn extract_type_name_from_type<'a>(
        &mut self,
        ty: &TSType<'a>,
    ) -> Option<(CompactString, Vec<CollectedType>)> {
        match ty {
            TSType::TSTypeReference(tr) => {
                // `Required<P>`, `Readonly<P>` and `PropsWithChildren<P>` stay as written: the resolver applies them
                // (required flags, an added `children`), which unwrapping them here used to throw away.
                let name = self.extract_type_ref_name(tr);
                let args = self.extract_type_args(&tr.type_arguments);
                Some((name.into(), args))
            }
            TSType::TSParenthesizedType(p) => self.extract_type_name_from_type(&p.type_annotation),
            TSType::TSUnionType(u) => {
                let members: Vec<CollectedType> = u.types.iter().map(|t| self.ts_type_to_collected(t)).collect();
                let bare = self
                    .insert_synthesized_alias(CollectedTypeAlias::Union { members, file_path: self.file_path.clone() });
                Some((bare.into(), vec![]))
            }
            TSType::TSIntersectionType(i) => {
                let members: Vec<CollectedType> = i.types.iter().map(|t| self.ts_type_to_collected(t)).collect();
                let bare = self.insert_synthesized_alias(CollectedTypeAlias::Intersection {
                    members,
                    file_path: self.file_path.clone(),
                });
                Some((bare.into(), vec![]))
            }
            TSType::TSTypeLiteral(_) => {
                // Bare inline object type used directly as props, e.g. `FC<{ x: string }>`
                // or `forwardRef<Elem, { x: string }>`. Synthesize an anonymous passthrough
                // alias so the resolver's existing alias machinery can resolve it, instead
                // of silently dropping the whole component (the `_ => None` fallback below).
                let collected = self.ts_type_to_collected(ty);
                let bare = self.insert_synthesized_alias(CollectedTypeAlias::Passthrough {
                    target: collected,
                    file_path: self.file_path.clone(),
                });
                Some((bare.into(), vec![]))
            }
            _ => None,
        }
    }

    // ─── TSInterfaceHeritage → ExtendsRef ────────────────────────────────────

    pub(super) fn collect_extends<'a>(&mut self, ext: &TSInterfaceHeritage<'a>) -> ExtendsRef {
        let name = self.ts_type_name_str(&ext.type_name);
        let type_args = self.extract_type_args(&ext.type_arguments);
        self.classify_extends(&name, type_args)
    }

    pub(super) fn expression_to_ident_name<'a>(&self, expr: &Expression<'a>) -> String {
        match expr {
            Expression::Identifier(id) => id.name.as_str().to_owned(),
            Expression::StaticMemberExpression(me) => {
                format!("{}.{}", self.expression_to_ident_name(&me.object), me.property.name.as_str())
            }
            _ => "unknown".to_owned(),
        }
    }

    // ─── Property Signature collection ───────────────────────────────────────

    pub(super) fn collect_property_signature<'a>(&mut self, sig: &TSSignature<'a>) -> Option<RawProp> {
        match sig {
            TSSignature::TSPropertySignature(ps) => {
                let name = js_text::property_name(&ps.key.static_name()?);
                let collected_type = ps
                    .type_annotation
                    .as_ref()
                    .map(|ta| self.ts_type_to_collected(&ta.type_annotation))
                    .unwrap_or(CollectedType::Any);

                let (description, tags) = self.find_jsdoc_with_tags(ps.span.start);

                Some(RawProp {
                    name,
                    collected_type,
                    required: !ps.optional,
                    description,
                    tags,
                    span_start: ps.span.start,
                    span_end: ps.span.end,
                })
            }
            TSSignature::TSMethodSignature(ms) => {
                let name = js_text::property_name(&ms.key.static_name()?);
                let (description, tags) = self.find_jsdoc_with_tags(ms.span.start);
                let collected_type = self.method_signature_type(ms, |this, t| this.ts_type_to_collected(t));
                Some(RawProp {
                    name,
                    collected_type,
                    required: !ms.optional,
                    description,
                    tags,
                    span_start: ms.span.start,
                    span_end: ms.span.end,
                })
            }
            _ => None,
        }
    }
}

impl SourceDataCollector<'_> {
    /// The type of the property a method signature declares: a method's function type, a getter's return type, a
    /// setter's parameter type. A getter is a property, not a method: `get size(): number` is `size: number`.
    fn method_signature_type(
        &mut self,
        sig: &TSMethodSignature<'_>,
        mut convert: impl FnMut(&mut Self, &TSType) -> CollectedType,
    ) -> CollectedType {
        match sig.kind {
            TSMethodSignatureKind::Method => {
                let (params, param_names, param_kinds) = collect_params(&sig.params, |t| convert(self, t));
                let return_type = sig
                    .return_type
                    .as_ref()
                    .map(|rt| convert(self, &rt.type_annotation))
                    .unwrap_or(CollectedType::Void);
                CollectedType::Function {
                    type_params: type_param_names(sig.type_parameters.as_deref()),
                    params,
                    param_names,
                    param_kinds,
                    return_type: Box::new(return_type),
                }
            }
            TSMethodSignatureKind::Get => {
                sig.return_type.as_ref().map(|rt| convert(self, &rt.type_annotation)).unwrap_or(CollectedType::Any)
            }
            TSMethodSignatureKind::Set => sig
                .params
                .items
                .first()
                .and_then(|p| p.type_annotation.as_ref())
                .map(|ta| convert(self, &ta.type_annotation))
                .unwrap_or(CollectedType::Any),
        }
    }
}

/// The get and set accessors among an object type's or an interface's members, by property name. A getter and a
/// setter of one name declare one property, typed by the getter; a getter alone makes it `readonly`.
pub(super) struct Accessors {
    getters: FxHashSet<String>,
    setters: FxHashSet<String>,
}

impl Accessors {
    pub(super) fn of(members: &[TSSignature<'_>]) -> Self {
        let mut accessors = Self { getters: FxHashSet::default(), setters: FxHashSet::default() };
        for member in members {
            if let Some((kind, name)) = accessor(member) {
                match kind {
                    TSMethodSignatureKind::Get => accessors.getters.insert(name),
                    TSMethodSignatureKind::Set => accessors.setters.insert(name),
                    TSMethodSignatureKind::Method => false,
                };
            }
        }
        accessors
    }

    /// A setter whose property a getter of the same name declares.
    pub(super) fn is_shadowed_setter(&self, member: &TSSignature<'_>) -> bool {
        matches!(accessor(member), Some((TSMethodSignatureKind::Set, name)) if self.getters.contains(&name))
    }

    /// A getter with no setter of the same name: its property is `readonly`.
    pub(super) fn is_lone_getter(&self, member: &TSSignature<'_>) -> bool {
        matches!(accessor(member), Some((TSMethodSignatureKind::Get, name)) if !self.setters.contains(&name))
    }
}

/// A getter's or setter's kind and property name; `None` for any other member.
fn accessor(member: &TSSignature<'_>) -> Option<(TSMethodSignatureKind, String)> {
    let TSSignature::TSMethodSignature(sig) = member else { return None };
    match sig.kind {
        TSMethodSignatureKind::Get | TSMethodSignatureKind::Set => {
            Some((sig.kind, js_text::property_name(&sig.key.static_name()?)))
        }
        TSMethodSignatureKind::Method => None,
    }
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

/// Whether `s` is written as a component or class name: an uppercase letter first, after any leading underscores and the
/// digits that follow them. An identifier cannot start with a digit, so `3D.tsx` exports `_3D`, and Mantine writes an
/// implementation component as `_Box`. `_helper` and `_3d` are not, which keeps a private function out of the candidates.
pub(super) fn is_pascal_case(s: &str) -> bool {
    let name = s.trim_start_matches('_');
    let name = if name.len() < s.len() { name.trim_start_matches(|c: char| c.is_ascii_digit()) } else { name };
    name.chars().next().is_some_and(char::is_uppercase)
}

/// Whether `name` is written as a constant, `MENU_OPTIONS` or `ORIGIN`: more than one letter and none lowercase. Such a
/// binding is not reported as a component candidate that failed to qualify; a rule that does match it still maps it.
pub(super) fn is_constant_name(name: &str) -> bool {
    name.chars().count() > 1 && !name.chars().any(char::is_lowercase)
}

/// The names a function type declares as its own type parameters (`<T, U>`).
fn type_param_names(declaration: Option<&TSTypeParameterDeclaration>) -> Vec<CompactString> {
    declaration
        .map(|d| d.params.iter().map(|p| CompactString::from(p.name.name.as_str())).collect())
        .unwrap_or_default()
}

/// A signature's parameters as collected: their types, simple names and kinds, with the rest parameter last.
/// OXC keeps `...rest` apart from the other parameters, and its annotation is the array type as written.
fn collect_params(
    params: &FormalParameters,
    mut convert: impl FnMut(&TSType) -> CollectedType,
) -> (Vec<CollectedType>, Vec<Option<CompactString>>, Vec<ParamKind>) {
    let mut types = Vec::with_capacity(params.items.len() + 1);
    let mut names = Vec::with_capacity(params.items.len() + 1);
    let mut kinds = Vec::with_capacity(params.items.len() + 1);
    for p in &params.items {
        types.push(p.type_annotation.as_ref().map(|ta| convert(&ta.type_annotation)).unwrap_or(CollectedType::Any));
        names.push(binding_pattern_name(&p.pattern));
        kinds.push(ParamKind::new(p.optional, false));
    }
    if let Some(rest) = &params.rest {
        types.push(rest.type_annotation.as_ref().map(|ta| convert(&ta.type_annotation)).unwrap_or(CollectedType::Any));
        names.push(binding_pattern_name(&rest.rest.argument));
        kinds.push(ParamKind::Rest);
    }
    (types, names, kinds)
}

/// A parameter's simple identifier name, if it has one (not a destructured pattern).
fn binding_pattern_name(pattern: &BindingPattern) -> Option<CompactString> {
    match pattern {
        BindingPattern::BindingIdentifier(id) => Some(id.name.as_str().into()),
        _ => None,
    }
}

/// Get the declared name from a Declaration node.
pub(super) fn declaration_name<'a>(decl: &Declaration<'a>) -> Option<&'a str> {
    match decl {
        Declaration::VariableDeclaration(vd) => vd.declarations.first().and_then(|d| match &d.id {
            BindingPattern::BindingIdentifier(id) => Some(id.name.as_str()),
            _ => None,
        }),
        Declaration::FunctionDeclaration(f) => f.id.as_ref().map(|id| id.name.as_str()),
        Declaration::ClassDeclaration(c) => c.id.as_ref().map(|id| id.name.as_str()),
        Declaration::TSTypeAliasDeclaration(ta) => Some(ta.id.name.as_str()),
        Declaration::TSInterfaceDeclaration(iface) => Some(iface.id.name.as_str()),
        Declaration::TSEnumDeclaration(e) => Some(e.id.name.as_str()),
        Declaration::TSNamespaceDeclaration(ns) => Some(ns.id.name.as_str()),
        Declaration::TSExternalModuleDeclaration(m) => m.id.value.as_str(),
        _ => None,
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

/// One-based line and column (in characters) of a byte offset, clamped to the end of the source.
fn line_and_column(source: &str, offset: u32) -> (u32, u32) {
    let mut end = (offset as usize).min(source.len());
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let before = &source[..end];
    let line = before.bytes().filter(|b| *b == b'\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line as u32, column as u32)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod guard_tests;

#[cfg(test)]
mod scope_tests;

impl evidence::Scope for SourceDataCollector<'_> {
    fn may_be_react(&self, name: &str) -> bool {
        SourceDataCollector::may_be_react(self, name)
    }

    fn is_element_helper(&self, name: &str) -> bool {
        self.element_helpers.contains(name)
    }

    fn is_react_wrapper(&self, call: &CallExpression<'_>) -> bool {
        matches!(self.react_api(shape::call(call).function), Some(ReactApi::Memo | ReactApi::ForwardRef))
    }

    fn is_preact_h(&self, receiver: Option<&str>) -> bool {
        self.data.imports.iter().any(|import| {
            let binds = match receiver {
                None => import.local_name.as_str() == "h" && import.exported_name.as_str() == "h",
                Some(object) => {
                    import.local_name.as_str() == object && matches!(import.exported_name.as_str(), "*" | "default")
                }
            };
            binds && crate::react_types::is_preact_module(&import.specifier)
        })
    }
}

#[cfg(test)]
mod oxc_parity_tests;
mod shape;

/// The TypeScript utility an `as` clause filters a mapped type's keys like, and the type it filters by: `Exclude` for
/// `K extends X ? never : K`, `Extract` for `K extends X ? K : never`, where `K` is the mapped type's key.
fn key_filter<'t, 'a>(remap: &'t TSType<'a>, key: &str) -> Option<(&'static str, &'t TSType<'a>)> {
    let TSType::TSConditionalType(c) = remap else { return None };
    let is_key = |ty: &TSType<'_>| {
        matches!(ty, TSType::TSTypeReference(r)
            if matches!(&r.type_name, TSTypeName::IdentifierReference(id) if id.name == key))
    };
    if !is_key(&c.check_type) {
        return None;
    }
    match (&c.true_type, &c.false_type) {
        (TSType::TSNeverKeyword(_), kept) if is_key(kept) => Some(("Exclude", &c.extends_type)),
        (kept, TSType::TSNeverKeyword(_)) if is_key(kept) => Some(("Extract", &c.extends_type)),
        _ => None,
    }
}
