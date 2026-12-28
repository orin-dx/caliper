//! Shared "try the project's own source before falling back to known
//! library-pattern shortcuts" resolution order.
//!
//! `named.rs` documented this order as intentional (source-defined types
//! like `ThemingProps`/`StylesApiProps` must never be silently replaced by
//! an opaque known-pattern shortcut). `chain.rs`'s `extends`-clause path
//! independently reimplemented the same sequence and got it backwards —
//! checking known patterns first. This is now the *only* place either call
//! site may implement that order, so they can't drift apart again.

use camino::{Utf8Path, Utf8PathBuf};

use crate::known::{KnownPatternResult, resolve_known};
use crate::named_type_index::LocalDeclaration;
use crate::types::*;

use super::ResolutionContext;
use super::import::{lookup_interface_module, lookup_type_alias_module, resolve_to_canonical};

/// Read the alias `key` of `file` in the scope it is declared in, so the names in its body are looked up from there. An
/// alias the extractor synthesizes for an inline type has no scope of its own and keeps the one it is read in. Give the
/// scope this returns to `ResolveState::leave_declared_in`.
#[must_use]
pub(super) fn enter_alias_site(
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    file: &Utf8Path,
    key: &str,
) -> Option<std::sync::Arc<DeclarationScope>> {
    if is_synthesized_alias(key) {
        return state.declared_in.clone();
    }
    let scope = ctx.named_types.lookup_local_alias_scope(file, key).cloned().unwrap_or_default();
    state.enter_declared_in(&scope)
}

/// What `resolve_source_defined_or_known` found, in the order it checked.
pub(super) enum SourceOrKnownMatch<'g> {
    /// A type alias declared in the project's own source (or an already-merged
    /// ambient/library `.d.ts`). `matched_key` is the exact key it was found
    /// under (bare or `React.`-qualified) — callers need it to also look up
    /// `type_alias_params` under the same key.
    TypeAlias { matched_key: String, alias: CollectedTypeAlias },
    /// An interface declared in the project's own source. `named.rs` only
    /// needs to know a match occurred (it returns a bare `Named` either way);
    /// `chain.rs`'s wiring reads the interface itself to expand its props.
    Interface(&'g CollectedInterface),
    /// No source declaration found — a recognized library pattern instead.
    Known(KnownPatternResult),
}

/// A declaration found for a name: an alias or an interface, before any shortcut.
pub(super) enum Declared<'g> {
    TypeAlias { matched_key: String, alias: Box<CollectedTypeAlias> },
    Interface(&'g CollectedInterface),
}

/// Look up `name` as written in `(consuming_file, scope)`: nearest enclosing local declaration in `consuming_file`
/// first (shadowing both module-level declarations and imports, as TypeScript does), else module-level or imported
/// declaration via `resolve_to_canonical`.
pub(super) fn lookup_declaration_in<'g>(
    name: &str,
    consuming_file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &'g ResolutionContext,
    diagnostics: &mut Vec<Diagnostic>,
) -> (Utf8PathBuf, String, Option<Declared<'g>>) {
    super::deps::record(consuming_file);
    let bare = name.strip_suffix(DECLARATION_MARK).unwrap_or(name);
    if !scope.is_module()
        && let Some(local) = ctx.named_types.lookup_local_declaration(consuming_file, bare, scope)
    {
        let declared = match local {
            LocalDeclaration::Interface(iface) => Declared::Interface(iface),
            LocalDeclaration::TypeAlias(matched_key, alias) => {
                Declared::TypeAlias { matched_key: matched_key.to_string(), alias: Box::new(alias.clone()) }
            }
            // An unfolded local `enum` shadows any outer declaration of the same name without resolving to it.
            LocalDeclaration::Enum => return (consuming_file.to_owned(), bare.to_owned(), None),
        };
        return (consuming_file.to_owned(), bare.to_owned(), Some(declared));
    }
    let (canonical_file, canonical_name) = resolve_to_canonical(bare, consuming_file, ctx, diagnostics)
        .unwrap_or_else(|| (consuming_file.to_owned(), bare.to_owned()));

    if let Some((matched_key, alias)) = lookup_type_alias_module(ctx, canonical_file.as_str(), &canonical_name) {
        let declared = Declared::TypeAlias { matched_key: matched_key.to_string(), alias: Box::new(alias.clone()) };
        return (canonical_file, canonical_name, Some(declared));
    }

    let declared = lookup_interface_module(ctx, canonical_file.as_str(), &canonical_name).map(Declared::Interface);
    (canonical_file, canonical_name, declared)
}

/// Resolve `name` to canonical `(file, name)` and find its declaration, the project's or a loaded dependency's. It
/// takes no arguments, so a caller that expands an alias doesn't resolve the reference's arguments first.
pub(super) fn find_declaration<'g>(
    name: &str,
    consuming_file: &Utf8Path,
    ctx: &'g ResolutionContext,
    state: &mut ResolveState,
) -> (Utf8PathBuf, String, Option<Declared<'g>>) {
    let scope = state.current_scope().clone();
    lookup_declaration_in(name, consuming_file, &scope, ctx, &mut state.diagnostics)
}

/// Resolve `name` to canonical `(file, name)`, then try — in this fixed
/// order — a type alias, an interface, and only then a known-pattern
/// shortcut. Returns the canonical `(file, name)` pair (callers need it
/// regardless of outcome, e.g. for an "unresolvable" diagnostic when nothing
/// matched) alongside whichever of the three matched, if any.
pub(super) fn resolve_source_defined_or_known<'g>(
    name: &str,
    type_args: &[CollectedType],
    consuming_file: &Utf8Path,
    ctx: &'g ResolutionContext,
    state: &mut ResolveState,
    resolve_args: impl FnOnce(&mut ResolveState) -> Vec<PropType>,
) -> (Utf8PathBuf, String, Option<SourceOrKnownMatch<'g>>) {
    // A declaration, the project's or a loaded dependency's, before a known shortcut (precedence): a shortcut stands in
    // for a declaration that isn't available, or, at the props-chain level, one that evaluates to nothing
    // (`chain::known_fallback`).
    let (canonical_file, canonical_name, declared) = find_declaration(name, consuming_file, ctx, state);
    match declared {
        Some(Declared::TypeAlias { matched_key, alias }) => {
            return (
                canonical_file,
                canonical_name,
                Some(SourceOrKnownMatch::TypeAlias { matched_key, alias: *alias }),
            );
        }
        Some(Declared::Interface(iface)) => {
            return (canonical_file, canonical_name, Some(SourceOrKnownMatch::Interface(iface)));
        }
        None => {}
    }

    let resolved_args = resolve_args(state);
    let (arg_file, arg_scope) = super::first_arg_site(type_args, consuming_file, state.current_scope());
    let enum_key = |name: &str| ctx.enum_key_for_in(name, arg_file, arg_scope);
    if let Some(result) = resolve_known(name, &resolved_args, &ctx.global, &enum_key) {
        return (canonical_file, canonical_name, Some(SourceOrKnownMatch::Known(result)));
    }

    (canonical_file, canonical_name, None)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use camino::Utf8PathBuf;
    use std::collections::BTreeMap;

    use super::*;
    use crate::types::options::PipelineOptions;

    #[test]
    fn source_defined_interface_wins_over_a_known_pattern_shortcut() {
        // A project that declares its own `interface SxProps` must resolve to
        // that interface, never to the hardcoded MUI SxProps opaque shortcut.
        let file_path = Utf8PathBuf::from("/test/theme.ts");
        let scoped_key = format!("{}:SxProps", file_path);

        let mut global = GlobalSourceData::default();
        global.interfaces.insert(
            scoped_key.clone(),
            CollectedInterface {
                scoped_key: scoped_key.clone(),
                scope: Default::default(),
                name: "SxProps".into(),
                file_path: file_path.clone(),
                props: vec![],
                extends: vec![],
                description: String::new(),
                tags: BTreeMap::new(),
            },
        );

        let ctx = ResolutionContext::new(Arc::new(global), &PipelineOptions::default());
        let mut state = ResolveState::default();

        let (_canonical_file, _canonical_name, matched) =
            resolve_source_defined_or_known("SxProps", &[], &file_path, &ctx, &mut state, |_| Vec::new());

        assert!(
            matches!(matched, Some(SourceOrKnownMatch::Interface(_))),
            "expected the project's own SxProps interface to win, got {:?}",
            match &matched {
                Some(SourceOrKnownMatch::Interface(_)) => "Interface",
                Some(SourceOrKnownMatch::TypeAlias { .. }) => "TypeAlias",
                Some(SourceOrKnownMatch::Known(_)) => "Known",
                None => "None",
            }
        );
    }
}
