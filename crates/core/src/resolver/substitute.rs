//! Structural substitution for user-defined generic type aliases.
//!
//! `type Assign<T, U> = Omit<T, keyof U> & U` declares type parameters `T`/`U`
//! that are opaque names until a call site supplies concrete arguments, e.g.
//! `Assign<HTMLProps<'div'>, SelectRootBaseProps<T>>`. Previously the resolver
//! looked up `Assign` by name and resolved its body directly — `T`/`U` were
//! never replaced with the caller's arguments, so `Omit<T, keyof U>` resolved
//! against literal type names `"T"`/`"U"` (unresolvable) instead of the real
//! types, and the whole component's props came back empty.
//!
//! This module walks the alias body's `CollectedType`/`CollectedTypeAlias` tree
//! and replaces every bare `Named` reference to a declared parameter with the
//! caller's argument, before normal resolution proceeds. Purely structural —
//! no type inference, no conditional-type evaluation.

use camino::{Utf8Path, Utf8PathBuf};
use compact_str::CompactString;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::named_type_index::LocalDeclaration;
use crate::types::{
    CollectedObjectField, CollectedSignature, CollectedTupleElement, CollectedType, CollectedTypeAlias,
    DeclarationScope, Diagnostic, DiagnosticCode, DiagnosticSeverity, ResolveState, mark_placeholder, unmarked,
};

use super::ResolutionContext;
use super::import::resolve_to_canonical;

/// Map from a generic alias's declared parameter name to the caller-supplied
/// argument, each pre-wrapped in `CollectedType::AtFile` pinned to the file the
/// argument was actually written in (see that variant's doc comment) — the
/// callee alias being substituted into may live in a different file entirely.
pub(super) type Substitution<'a> = FxHashMap<&'a str, CollectedType>;

/// Build a `Substitution` from declared parameter names and the caller's
/// arguments, tagging each argument with `origin_file` — the file the *caller*
/// wrote them in, which is where any further name lookups on them must happen.
///
/// If `params` declares more type parameters than `args` supplies (a call site
/// under-applying a generic alias, e.g. `Foo<string>` for `type Foo<T, U> = ...`),
/// the trailing unfilled parameters are silently dropped from the substitution —
/// pushes a `Warning` diagnostic naming them so this doesn't degrade silently.
pub(super) fn build_substitution<'a>(
    params: &'a [compact_str::CompactString],
    args: &[CollectedType],
    origin_file: &Utf8Path,
    diagnostics: &mut Vec<Diagnostic>,
) -> Substitution<'a> {
    let module = DeclarationScope::default();
    bind_args_in(params, None, args, origin_file, &module, origin_file, &module, diagnostics)
}

/// [`build_substitution`] preserving the caller's lexical `origin_scope` on each wrapped argument.
pub(super) fn build_substitution_in<'a>(
    params: &'a [compact_str::CompactString],
    args: &[CollectedType],
    origin_file: &Utf8Path,
    origin_scope: &DeclarationScope,
    diagnostics: &mut Vec<Diagnostic>,
) -> Substitution<'a> {
    bind_args_in(params, None, args, origin_file, origin_scope, origin_file, origin_scope, diagnostics)
}

/// `args`, written where `state` is, with each reference to a type parameter in scope here marked
/// (`mark_placeholder`): a declaration's body that uses them has parameters and declarations of its own, and a marked
/// name can be none of those, so the argument means the same there as where it was written. Local declarations keep
/// their provenance via [`CollectedType::AtFile`]'s `scope` instead of key mangling.
pub(super) fn mark_args<'a>(
    _ctx: &ResolutionContext,
    state: &mut ResolveState,
    _file: &Utf8Path,
    args: &'a [CollectedType],
) -> std::borrow::Cow<'a, [CollectedType]> {
    let bound = bound_type_params(state, args.iter().flat_map(CollectedType::referenced_names));
    if bound.is_empty() {
        return std::borrow::Cow::Borrowed(args);
    }
    let mark = |name: &str| bound.contains(name).then(|| mark_placeholder(name));
    std::borrow::Cow::Owned(args.iter().map(|arg| arg.rename_named_in_file(&mark)).collect())
}

/// `ty` with each reference to a type parameter in scope here marked (`mark_placeholder`), so the evaluator treats
/// it as an unbound placeholder instead of resolving it through a module declaration of the same name.
pub(super) fn mark_type_params<'a>(
    state: &mut ResolveState,
    ty: &'a CollectedType,
) -> std::borrow::Cow<'a, CollectedType> {
    let bound = bound_type_params(state, ty.referenced_names());
    if bound.is_empty() {
        return std::borrow::Cow::Borrowed(ty);
    }
    let mark = |name: &str| bound.contains(name).then(|| mark_placeholder(name));
    std::borrow::Cow::Owned(ty.rename_named_in_file(&mark))
}

fn bound_type_params(
    state: &mut ResolveState,
    names: impl IntoIterator<Item = CompactString>,
) -> FxHashSet<CompactString> {
    if state.binds_nothing() {
        // Whether a name is bound here is not looked up name by name: a state that binds any name marks differently.
        if let Some(reads) = state.reads.as_mut()
            && reads.entered_scopes == 0
        {
            reads.needs_empty_scope = true;
        }
        return FxHashSet::default();
    }
    let mut names: Vec<CompactString> = names.into_iter().collect();
    names.sort_unstable();
    names.dedup();
    names.into_iter().filter(|name| unmarked(name).len() == name.len() && state.has_type_param(name)).collect()
}

/// `ty` pinned to the `file` and `scope` it was written in. A type that is already pinned names its own file and scope,
/// and wrapping it again would make a recursive alias's arguments (`CssVars<V> = ... | CssVars<V>[]`) a new type at
/// every level, so the cycle through it would never be found.
fn pinned_to(file: &Utf8Path, scope: &DeclarationScope, ty: CollectedType) -> CollectedType {
    match ty {
        CollectedType::AtFile { .. } => ty,
        other => CollectedType::AtFile { file: file.to_owned(), scope: scope.clone(), inner: Box::new(other) },
    }
}

/// `params` bound to `args`, written in `(args_file, args_scope)`, with a parameter the reference omits taking its
/// declared default (`defaults`, written in `(declared_file, declared_scope)`), as TypeScript's
/// `fillMissingTypeArguments` does. A default may name an earlier parameter (`<T, U = T[]>`), so it is bound with the
/// parameters before it. A parameter with neither stays unbound, with a warning when the reference supplied some
/// arguments but not that one.
#[allow(clippy::too_many_arguments)]
pub(super) fn bind_args_in<'a>(
    params: &'a [compact_str::CompactString],
    defaults: Option<&[Option<CollectedType>]>,
    args: &[CollectedType],
    args_file: &Utf8Path,
    args_scope: &DeclarationScope,
    declared_file: &Utf8Path,
    declared_scope: &DeclarationScope,
    diagnostics: &mut Vec<Diagnostic>,
) -> Substitution<'a> {
    let mut subst = Substitution::default();
    let mut unfilled: Vec<&str> = Vec::new();
    for (i, param) in params.iter().enumerate() {
        if let Some(arg) = args.get(i) {
            subst.insert(param.as_str(), pinned_to(args_file, args_scope, arg.clone()));
        } else if let Some(default) = defaults.and_then(|d| d.get(i)).and_then(Option::as_ref) {
            let bound = substitute_type(default, &subst);
            subst.insert(param.as_str(), pinned_to(declared_file, declared_scope, bound));
        } else {
            unfilled.push(param.as_str());
        }
    }
    // A reference with no arguments to a declaration with defaults (`extends DOMAttributes`) leaves the parameters
    // without one as placeholders, the way the declaration's own body reads them.
    if !unfilled.is_empty() && (defaults.is_none() || !args.is_empty()) {
        let origin_file = args_file;
        diagnostics.push(Diagnostic {
            severity: DiagnosticSeverity::Warning,
            message: format!(
                "Generic alias in '{}' declares {} type parameter(s) but only {} were supplied — '{}' left unsubstituted",
                origin_file,
                params.len(),
                args.len(),
                unfilled.join("', '")
            ),
            file: Some(origin_file.to_string()),
            line: None,
            column: None,
            help: Some("Check the call site supplies a type argument for every declared type parameter.".into()),
            code: DiagnosticCode::GenericArgumentMismatch,
            affects: Vec::new(),
        });
    }
    subst
}

/// `bind_args_in`, with each parameter nothing replaces bound to its own marked placeholder (`mark_placeholder`).
#[allow(clippy::too_many_arguments)]
pub(super) fn bind_declared_in<'a>(
    params: &'a [compact_str::CompactString],
    defaults: Option<&[Option<CollectedType>]>,
    args: &[CollectedType],
    args_file: &Utf8Path,
    args_scope: &DeclarationScope,
    declared_file: &Utf8Path,
    declared_scope: &DeclarationScope,
    diagnostics: &mut Vec<Diagnostic>,
) -> Substitution<'a> {
    let mut subst =
        bind_args_in(params, defaults, args, args_file, args_scope, declared_file, declared_scope, diagnostics);
    fill_placeholders(&mut subst, params);
    subst
}

/// The substitution that binds every one of `params` to its marked placeholder: a declaration referenced with no
/// arguments.
pub(super) fn unfilled_substitution(params: &[compact_str::CompactString]) -> Substitution<'_> {
    let mut subst = Substitution::default();
    fill_placeholders(&mut subst, params);
    subst
}

pub(super) fn fill_placeholders<'a>(subst: &mut Substitution<'a>, params: &'a [compact_str::CompactString]) {
    for param in params {
        subst
            .entry(param.as_str())
            .or_insert_with(|| CollectedType::Named { name: mark_placeholder(param), args: Vec::new() });
    }
}

/// If `scoped_key` names a generic alias (type parameters were recorded during
/// extraction — see `extractor/visit.rs`) and the call site supplied concrete
/// `type_args`, substitute the parameters into the alias body. Non-generic
/// aliases (the common case — no `type_alias_params` entry) pass through
/// unchanged, so this is a strict no-op for all existing behavior.
///
/// `type_args` arrive as display strings here (the chain-level resolution path
/// — see `resolve_props_chain`'s `type_args: &[String]`), so they're recovered
/// into `CollectedType` on a best-effort basis via `raw_arg_to_collected_type`.
/// When a call site's own argument is itself structured (e.g. a `Named` type's
/// `args: Vec<CollectedType>`), prefer `generic_alias_with_structured_args`
/// instead — it skips this string round-trip entirely.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_generic_args(
    alias: CollectedTypeAlias,
    declared_at: (&Utf8Path, &str),
    type_args: &[CollectedType],
    consuming_file: &Utf8Path,
    consuming_scope: &DeclarationScope,
    ctx: &ResolutionContext,
    diagnostics: &mut Vec<Diagnostic>,
) -> CollectedTypeAlias {
    let (declared_file, declared_name) = declared_at;
    let Some(params) = ctx.named_types.lookup_type_alias_params(declared_file, declared_name) else {
        return alias;
    };
    let defaults = ctx.named_types.lookup_type_param_defaults(declared_file, declared_name);
    if params.is_empty() {
        return alias;
    }
    if type_args.is_empty() && defaults.is_none() {
        return substitute_alias(&alias, &unfilled_substitution(params));
    }
    let declared_scope =
        ctx.named_types.lookup_local_alias_scope(declared_file, declared_name).cloned().unwrap_or_default();
    let subst = bind_declared_in(
        params,
        defaults,
        type_args,
        consuming_file,
        consuming_scope,
        declared_file,
        &declared_scope,
        diagnostics,
    );
    substitute_alias(&alias, &subst)
}

/// Same substitution as `apply_generic_args`, but for a `Named` type reference
/// whose arguments are already structured `CollectedType`s — e.g.
/// `SelectRootBaseProps<T>` used as an argument to another generic alias
/// (`Assign<HTMLProps<'div'>, SelectRootBaseProps<T>>`). Resolves `name` to its
/// canonical declaration first (it may live in a different file), so this
/// covers the cross-file case too. Returns `None` when `name` isn't a generic
/// alias (no recorded type parameters) or has no arguments — the caller then
/// falls back to its ordinary string-based resolution path unchanged.
pub(super) fn generic_alias_with_structured_args(
    name: &str,
    args: &[CollectedType],
    consuming_file: &Utf8Path,
    declared_in: Option<&DeclarationScope>,
    ctx: &ResolutionContext,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<(CollectedTypeAlias, Utf8PathBuf, String)> {
    if args.is_empty() {
        return None;
    }
    let imported = resolve_to_canonical(name, consuming_file, ctx, diagnostics);
    let (canonical_file, canonical_name) = match (&imported, declared_in) {
        (None, Some(scope)) => match ctx.named_types.lookup_local_declaration(consuming_file, name, scope) {
            Some(LocalDeclaration::TypeAlias(stored, _)) => (consuming_file.to_owned(), stored.to_string()),
            Some(LocalDeclaration::Interface(_) | LocalDeclaration::Enum) => return None,
            None => (consuming_file.to_owned(), name.to_owned()),
        },
        _ => imported.unwrap_or_else(|| (consuming_file.to_owned(), name.to_owned())),
    };

    let params = ctx.named_types.lookup_type_alias_params(&canonical_file, &canonical_name)?;
    if params.is_empty() {
        return None;
    }
    let alias = ctx.named_types.lookup_type_alias_exact(&canonical_file, &canonical_name)?;
    // `args` were written wherever `name` (the reference being resolved) appears,
    // i.e. `(consuming_file, consuming_scope)` — not `canonical_file` (where the generic alias itself
    // is declared).
    let defaults = ctx.named_types.lookup_type_param_defaults(&canonical_file, &canonical_name);
    let module = DeclarationScope::default();
    let consuming_scope = declared_in.unwrap_or(&module);
    let declared_scope =
        ctx.named_types.lookup_local_alias_scope(&canonical_file, &canonical_name).cloned().unwrap_or_default();
    let subst = bind_declared_in(
        params,
        defaults,
        args,
        consuming_file,
        consuming_scope,
        &canonical_file,
        &declared_scope,
        diagnostics,
    );
    Some((substitute_alias(alias, &subst), canonical_file, canonical_name))
}

/// Recursively replace parameter references inside a `CollectedType`.
pub(super) fn substitute_type(ct: &CollectedType, subst: &Substitution) -> CollectedType {
    match ct {
        CollectedType::Named { name, args } if args.is_empty() => match subst.get(name.as_str()) {
            Some(replacement) => replacement.clone(),
            None => ct.clone(),
        },
        CollectedType::Named { name, args } => {
            CollectedType::Named { name: name.clone(), args: args.iter().map(|a| substitute_type(a, subst)).collect() }
        }
        CollectedType::Union(members) => {
            CollectedType::Union(members.iter().map(|m| substitute_type(m, subst)).collect())
        }
        CollectedType::Intersection(members) => {
            CollectedType::Intersection(members.iter().map(|m| substitute_type(m, subst)).collect())
        }
        CollectedType::Array(inner) => CollectedType::Array(Box::new(substitute_type(inner, subst))),
        CollectedType::Readonly(inner) => CollectedType::Readonly(Box::new(substitute_type(inner, subst))),
        CollectedType::Tuple(elements) => CollectedType::Tuple(
            elements
                .iter()
                .map(|e| CollectedTupleElement { element_type: substitute_type(&e.element_type, subst), ..e.clone() })
                .collect(),
        ),
        CollectedType::Object(fields) => CollectedType::Object(substitute_fields(fields, subst)),
        CollectedType::Callable { signatures, fields } => CollectedType::Callable {
            signatures: signatures
                .iter()
                .map(|s| {
                    let shadowed = shadow(subst, &s.type_params);
                    let subst = shadowed.as_ref().unwrap_or(subst);
                    CollectedSignature {
                        params: s.params.iter().map(|p| substitute_type(p, subst)).collect(),
                        return_type: substitute_type(&s.return_type, subst),
                        ..s.clone()
                    }
                })
                .collect(),
            fields: substitute_fields(fields, subst),
        },
        CollectedType::KeyOf(inner) => CollectedType::KeyOf(Box::new(substitute_type(inner, subst))),
        // Already resolved to a caller-supplied argument by an earlier substitution
        // pass — `file` is authoritative for `inner` and must not be disturbed, but
        // `inner` itself may still contain further params if it came from an outer
        // generic scope, so keep recursing.
        CollectedType::AtFile { file, scope, inner } => CollectedType::AtFile {
            file: file.clone(),
            scope: scope.clone(),
            inner: Box::new(substitute_type(inner, subst)),
        },
        CollectedType::IndexedAccess { obj, key } => CollectedType::IndexedAccess {
            obj: Box::new(substitute_type(obj, subst)),
            key: Box::new(substitute_type(key, subst)),
        },
        CollectedType::TemplateLiteral(parts) => {
            CollectedType::TemplateLiteral(parts.iter().map(|p| substitute_type(p, subst)).collect())
        }
        CollectedType::Function { type_params, params, param_names, param_kinds, return_type } => {
            let shadowed = shadow(subst, type_params);
            let subst = shadowed.as_ref().unwrap_or(subst);
            CollectedType::Function {
                type_params: type_params.clone(),
                params: params.iter().map(|p| substitute_type(p, subst)).collect(),
                param_names: param_names.clone(),
                param_kinds: param_kinds.clone(),
                return_type: Box::new(substitute_type(return_type, subst)),
            }
        }
        CollectedType::Conditional { check, extends_type, true_type, false_type } => CollectedType::Conditional {
            check: Box::new(substitute_type(check, subst)),
            extends_type: Box::new(substitute_type(extends_type, subst)),
            true_type: Box::new(substitute_type(true_type, subst)),
            false_type: Box::new(substitute_type(false_type, subst)),
        },
        CollectedType::Mapped { param, key_type, value_type, optional } => {
            // The key variable shadows an outer parameter of the same name inside the value type.
            let shadowed;
            let value_subst = if subst.contains_key(param.as_str()) {
                shadowed =
                    subst.iter().filter(|(name, _)| **name != param.as_str()).map(|(k, v)| (*k, v.clone())).collect();
                &shadowed
            } else {
                subst
            };
            CollectedType::Mapped {
                param: param.clone(),
                key_type: Box::new(substitute_type(key_type, subst)),
                value_type: Box::new(substitute_type(value_type, value_subst)),
                optional: *optional,
            }
        }
        // Leaves that can't structurally reference a type parameter.
        CollectedType::String
        | CollectedType::Number
        | CollectedType::Boolean
        | CollectedType::Null
        | CollectedType::Undefined
        | CollectedType::Any
        | CollectedType::Never
        | CollectedType::Unknown
        | CollectedType::Void
        | CollectedType::BigInt
        | CollectedType::Symbol
        | CollectedType::UniqueSymbol
        | CollectedType::StringLiteral(_)
        | CollectedType::NumberLiteral(_)
        | CollectedType::BoolLiteral(_)
        | CollectedType::BigIntLiteral(_)
        | CollectedType::TypeOf(_)
        | CollectedType::Raw(_) => ct.clone(),
    }
}

/// `subst` without the parameters a signature declares itself, which shadow the outer ones of the same name; `None`
/// when it declares none of them.
fn shadow<'s>(subst: &Substitution<'s>, type_params: &[CompactString]) -> Option<Substitution<'s>> {
    type_params.iter().any(|p| subst.contains_key(p.as_str())).then(|| {
        subst.iter().filter(|(k, _)| !type_params.iter().any(|p| p == **k)).map(|(k, v)| (*k, v.clone())).collect()
    })
}

/// An object type's fields with parameter references replaced.
fn substitute_fields(fields: &[CollectedObjectField], subst: &Substitution) -> Vec<CollectedObjectField> {
    fields
        .iter()
        .map(|f| CollectedObjectField {
            name: f.name.clone(),
            collected_type: substitute_type(&f.collected_type, subst),
            required: f.required,
            description: f.description.clone(),
            readonly: f.readonly,
            index_key: f.index_key.as_deref().map(|key| Box::new(substitute_type(key, subst))),
            tags: f.tags.clone(),
        })
        .collect()
}

/// Recursively replace parameter references inside a `CollectedTypeAlias` body.
pub(super) fn substitute_alias(alias: &CollectedTypeAlias, subst: &Substitution) -> CollectedTypeAlias {
    match alias {
        CollectedTypeAlias::Omit { base, keys, file_path } => CollectedTypeAlias::Omit {
            base: substitute_type(base, subst),
            keys: substitute_type(keys, subst),
            file_path: file_path.clone(),
        },
        CollectedTypeAlias::Pick { base, keys, file_path } => CollectedTypeAlias::Pick {
            base: substitute_type(base, subst),
            keys: substitute_type(keys, subst),
            file_path: file_path.clone(),
        },
        CollectedTypeAlias::Partial { base, file_path } => {
            CollectedTypeAlias::Partial { base: substitute_type(base, subst), file_path: file_path.clone() }
        }
        CollectedTypeAlias::Required { base, file_path } => {
            CollectedTypeAlias::Required { base: substitute_type(base, subst), file_path: file_path.clone() }
        }
        CollectedTypeAlias::Union { members, file_path } => CollectedTypeAlias::Union {
            members: members.iter().map(|m| substitute_type(m, subst)).collect(),
            file_path: file_path.clone(),
        },
        CollectedTypeAlias::Intersection { members, file_path } => CollectedTypeAlias::Intersection {
            members: members.iter().map(|m| substitute_type(m, subst)).collect(),
            file_path: file_path.clone(),
        },
        CollectedTypeAlias::LiteralUnion { members, file_path } => {
            CollectedTypeAlias::LiteralUnion { members: members.clone(), file_path: file_path.clone() }
        }
        CollectedTypeAlias::Passthrough { target, file_path } => {
            CollectedTypeAlias::Passthrough { target: substitute_type(target, subst), file_path: file_path.clone() }
        }
    }
}

/// Synthesize an inline `CollectedTypeAlias` for `Omit`/`Pick`/`Partial`/`Readonly`
/// when one of them appears as a `Named` reference with *structured* type
/// arguments — e.g. as a member of `Omit<T, keyof U> & U` after `T`/`U` have been
/// substituted with real types. This mirrors `chain.rs`'s step-0.5 handling of the
/// same utility types in `extends` position, but operates on already-structured
/// `CollectedType` args (so nested generics and `keyof` survive) instead of
/// re-parsing display strings.
pub(super) fn synthesize_utility_alias(
    name: &str,
    args: &[CollectedType],
    file_path: &Utf8Path,
) -> Option<CollectedTypeAlias> {
    match name {
        "Omit" if args.len() >= 2 => Some(CollectedTypeAlias::Omit {
            base: args[0].clone(),
            keys: args[1].clone(),
            file_path: file_path.to_owned(),
        }),
        "Pick" if args.len() >= 2 => Some(CollectedTypeAlias::Pick {
            base: args[0].clone(),
            keys: args[1].clone(),
            file_path: file_path.to_owned(),
        }),
        "Partial" if !args.is_empty() => {
            Some(CollectedTypeAlias::Partial { base: args[0].clone(), file_path: file_path.to_owned() })
        }
        "Required" if !args.is_empty() => {
            Some(CollectedTypeAlias::Required { base: args[0].clone(), file_path: file_path.to_owned() })
        }
        // `PropsWithChildren<P>` is `P & { children?: ReactNode }`, and with no argument (`P = unknown`) only the
        // children.
        "PropsWithChildren" => {
            let children = CollectedType::Object(vec![CollectedObjectField {
                name: "children".into(),
                collected_type: CollectedType::Named { name: "React.ReactNode".into(), args: vec![] },
                required: false,
                description: String::new(),
                readonly: false,
                index_key: None,
                tags: Default::default(),
            }]);
            Some(match args.first() {
                Some(props) => CollectedTypeAlias::Intersection {
                    members: vec![props.clone(), children],
                    file_path: file_path.to_owned(),
                },
                None => CollectedTypeAlias::Passthrough { target: children, file_path: file_path.to_owned() },
            })
        }
        // `Record<K, V>` is `{ [P in K]: V }`: one prop per member of a key union. A `string`, `number` or `symbol`
        // key is an index signature, which names no prop to list.
        "Record" if args.len() >= 2 => {
            let target = match &args[0] {
                CollectedType::String | CollectedType::Number | CollectedType::Symbol => CollectedType::Object(vec![]),
                keys => CollectedType::Mapped {
                    // Not a valid identifier, so no type the user declares can be shadowed by the key variable.
                    param: crate::types::MADE_UP_KEY_VARIABLE.into(),
                    key_type: Box::new(keys.clone()),
                    value_type: Box::new(args[1].clone()),
                    optional: None,
                },
            };
            Some(CollectedTypeAlias::Passthrough { target, file_path: file_path.to_owned() })
        }
        "Readonly" | "PropsWithRef" if !args.is_empty() => {
            Some(CollectedTypeAlias::Passthrough { target: args[0].clone(), file_path: file_path.to_owned() })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DiagnosticSeverity;
    use compact_str::CompactString;

    #[test]
    fn build_substitution_diagnoses_unfilled_trailing_type_params() {
        // `type Foo<T, U> = { a: T; b: U }` called as `Foo<string>` — `U` never
        // supplied, so it's left as a bare `Named` reference with no diagnostic
        // today. This should now warn.
        let params: Vec<CompactString> = vec![CompactString::from("T"), CompactString::from("U")];
        let args = vec![CollectedType::String];
        let mut diagnostics: Vec<Diagnostic> = Vec::new();

        let subst = build_substitution(&params, &args, Utf8Path::new("src/foo.ts"), &mut diagnostics);

        // "contains no entry for any unfilled parameter" is the criterion's exact
        // claim — asserting only len()==1 would equally pass a map keyed {"U": ..}
        // with T silently dropped instead. Assert both directly.
        assert!(subst.contains_key("T"), "T should have been substituted");
        assert!(!subst.contains_key("U"), "U must not appear in the substitution map — it was never supplied");
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(diagnostics[0].code, DiagnosticCode::GenericArgumentMismatch);
        assert!(
            diagnostics[0].message.contains("'U'"),
            "message should name the unfilled param by its quoted name: {}",
            diagnostics[0].message
        );
    }

    #[test]
    fn build_substitution_is_silent_when_all_params_are_supplied() {
        let params: Vec<CompactString> = vec![CompactString::from("T")];
        let args = vec![CollectedType::String];
        let mut diagnostics: Vec<Diagnostic> = Vec::new();

        let subst = build_substitution(&params, &args, Utf8Path::new("src/foo.ts"), &mut diagnostics);

        assert_eq!(subst.len(), 1);
        assert!(diagnostics.is_empty());
    }
}
