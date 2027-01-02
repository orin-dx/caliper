//! The thin structural fallback (ADR 0026, slice S7c; `PipelineOptions::thin_fallback`): structural resolution of
//! module-level, non-generic project declarations only, with no dependency loaded. Every other form is the checker's
//! to answer, and declines here: a type is `opaque` with [`OpaqueReason::NeedsChecker`] (so its prop's `degradedBy`
//! names it), a props base is named in `composes`, and each pushes a diagnostic naming the form. The forms are an
//! allow-list: [`form_of`] matches every [`CollectedType`] variant, and a reference resolves only once
//! [`reference_form`] has found its declaration to be one the subset covers.

use camino::Utf8Path;

use crate::react_types;
use crate::types::*;

use super::precedence::{Declared, lookup_declaration_in};
use super::{NameBinding, ResolutionContext, ResolvedChain};

/// The form `ct` is when the thin fallback declines it by its syntax alone; `None` for a form it reads (a reference is
/// decided by [`reference_form`], where it is resolved).
pub(super) fn form_of(ct: &CollectedType) -> Option<CheckerForm> {
    match ct {
        CollectedType::TypeOf(_) => Some(CheckerForm::TypeOf),
        CollectedType::KeyOf(_) => Some(CheckerForm::KeyOf),
        CollectedType::IndexedAccess { .. } => Some(CheckerForm::IndexedAccess),
        CollectedType::Conditional { .. } => Some(CheckerForm::Conditional),
        CollectedType::Mapped { .. } => Some(CheckerForm::Mapped),
        CollectedType::Function { type_params, .. } if !type_params.is_empty() => Some(CheckerForm::Generic),
        CollectedType::Callable { signatures, .. } if signatures.iter().any(|s| !s.type_params.is_empty()) => {
            Some(CheckerForm::Generic)
        }
        // The text an `extends` clause's arguments keep (`typeof Button`).
        CollectedType::Raw(text) if text.trim_start().starts_with("typeof ") => Some(CheckerForm::TypeOf),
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
        | CollectedType::StringLiteral(_)
        | CollectedType::NumberLiteral(_)
        | CollectedType::BoolLiteral(_)
        | CollectedType::BigIntLiteral(_)
        | CollectedType::UniqueSymbol
        | CollectedType::Union(_)
        | CollectedType::Intersection(_)
        | CollectedType::Array(_)
        | CollectedType::Tuple(_)
        | CollectedType::Readonly(_)
        | CollectedType::Object(_)
        | CollectedType::Callable { .. }
        | CollectedType::Named { .. }
        | CollectedType::AtFile { .. }
        | CollectedType::TemplateLiteral(_)
        | CollectedType::Function { .. }
        | CollectedType::Raw(_) => None,
    }
}

/// Whether `ct` is `(typeof X)[number]` over a project's `const X = [...] as const`, which the thin fallback reads as the
/// union of the array's values in the order the source writes them (the checker's order is its own).
pub(super) fn reads_const_array_element(
    ct: &CollectedType,
    file: &Utf8Path,
    ctx: &ResolutionContext,
    state: &ResolveState,
) -> bool {
    let CollectedType::IndexedAccess { obj, key } = ct else { return false };
    let (CollectedType::TypeOf(name), CollectedType::Number) = (&**obj, &**key) else {
        return false;
    };
    super::primitives::const_array_values(name, file, state.current_scope(), ctx)
        .is_some_and(|(_, declared, _)| !crate::types::options::in_node_modules(declared.as_str()))
}

/// The form the reference `name<args>` in `file` is when the thin fallback declines it, `None` when it reads it: a
/// React terminal (by its binding, as the full resolver recognizes it, whose arguments hold no declined form), a global
/// (TypeScript's lib types), or a module-level, non-generic declaration of the project. `shadowed` is whether a type
/// parameter in scope may shadow the name: not for a reference marked as a declaration's.
pub(super) fn reference_form(
    name: &str,
    args: &[CollectedType],
    file: &Utf8Path,
    shadowed: bool,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
) -> Option<CheckerForm> {
    let bare = name.strip_prefix("React.").unwrap_or(name);
    // A type parameter in scope is read as its name, as TypeScript spells it while it is open.
    if shadowed && args.is_empty() && state.has_type_param(name) {
        return None;
    }
    if is_react_terminal(name, bare, file, ctx, state) {
        return args.iter().find_map(|arg| form_of(unwrap_at_file(arg)));
    }
    // Its diagnostics are the resolution's to report, when the reference is read.
    let scope = state.current_scope().clone();
    let (declared_file, _, declared) = lookup_declaration_in(name, file, &scope, ctx, &mut Vec::new());
    let dependency = crate::types::options::in_node_modules(declared_file.as_str());
    match declared {
        Some(Declared::TypeAlias { matched_key, alias }) => {
            let generic = ctx.named_types.lookup_type_alias_params(&declared_file, &matched_key).is_some();
            let local = ctx.named_types.lookup_local_alias_scope(&declared_file, &matched_key).is_some();
            let utility = matches!(
                *alias,
                CollectedTypeAlias::Omit { .. }
                    | CollectedTypeAlias::Pick { .. }
                    | CollectedTypeAlias::Partial { .. }
                    | CollectedTypeAlias::Required { .. }
            );
            let params = ctx.named_types.lookup_type_alias_params(&declared_file, &matched_key);
            let instantiated = (generic || !args.is_empty()) && !is_identity(params, args, state);
            declined_declaration(dependency, instantiated, local, utility)
        }
        Some(Declared::Interface(iface)) => {
            let params = ctx.named_types.lookup_interface_type_params_for(iface);
            let generic = params.is_some_and(|p| !p.is_empty());
            let instantiated = (generic || !args.is_empty()) && !is_identity(params, args, state);
            declined_declaration(dependency, instantiated, !iface.scope.is_module(), false)
        }
        // Not an interface or alias: an enum or class declared in a function; else bound to a package the run loads
        // nothing of (its declaration, or a library shortcut, is the checker's), one of TypeScript's utilities, or a
        // global (TypeScript's lib types) or project declaration read as the resolver reads it.
        None if !scope.is_module() && ctx.named_types.lookup_local_declaration(file, name, &scope).is_some() => {
            Some(CheckerForm::FunctionLocal)
        }
        None => match super::name_binding(name, file, &scope, ctx) {
            NameBinding::Imported(specifier) if !specifier.starts_with('.') && !in_project(name, file, ctx) => {
                Some(CheckerForm::DependencyType)
            }
            NameBinding::Unbound if super::is_ts_utility_type(bare) => Some(CheckerForm::UtilityType),
            NameBinding::Imported(_) | NameBinding::Local | NameBinding::Unbound if !args.is_empty() => {
                Some(CheckerForm::Generic)
            }
            NameBinding::Imported(_) | NameBinding::Local | NameBinding::Unbound => None,
        },
    }
}

/// Whether `args` instantiate a declaration with `params` at its own parameters, each a type parameter in scope of the
/// same name (`function For<T>(props: ForProps<T>)`): reading it substitutes nothing, so the thin fallback reads it.
fn is_identity(params: Option<&Vec<TypeName>>, args: &[CollectedType], state: &mut ResolveState) -> bool {
    let Some(params) = params else { return false };
    params.len() == args.len()
        && params.iter().zip(args).all(|(param, arg)| {
            matches!(unwrap_at_file(arg), CollectedType::Named { name, args } if args.is_empty()
                && name.as_str() == param.as_str() && state.has_type_param(name))
        })
}

/// Whether `args` name a type parameter in scope (`Exclude<T, undefined>`, `RecipeProps<T>`): the reference is open
/// until the parameter is known, so the thin fallback spells it as written instead of declining it.
pub(super) fn is_open(args: &[CollectedType], state: &mut ResolveState) -> bool {
    args.iter().any(|arg| {
        matches!(unwrap_at_file(arg), CollectedType::Named { name, args } if args.is_empty() && state.has_type_param(name))
    })
}

/// Whether the import binding `name` in `file` leads into the project: a relative path, a tsconfig `paths` alias or a
/// workspace package, not an installed one.
fn in_project(name: &str, file: &Utf8Path, ctx: &ResolutionContext) -> bool {
    super::import::resolve_to_canonical(name, file, ctx, &mut Vec::new())
        .is_some_and(|(declared, _)| !crate::types::options::in_node_modules(declared.as_str()))
}

/// Which declined form a declaration is, the most telling first.
fn declined_declaration(dependency: bool, generic: bool, local: bool, utility: bool) -> Option<CheckerForm> {
    match (dependency, generic, local, utility) {
        (true, ..) => Some(CheckerForm::DependencyType),
        (false, true, ..) => Some(CheckerForm::Generic),
        (false, false, true, _) => Some(CheckerForm::FunctionLocal),
        (false, false, false, true) => Some(CheckerForm::UtilityType),
        (false, false, false, false) => None,
    }
}

/// Whether `name` is a React terminal the full resolver gives React's meaning by its binding: a builtin, an attribute
/// interface or an element's attributes, or a type React's own declarations have.
fn is_react_terminal(name: &str, bare: &str, file: &Utf8Path, ctx: &ResolutionContext, state: &ResolveState) -> bool {
    if ctx.extra_builtins.contains(bare) {
        return true;
    }
    let scope = state.current_scope();
    let named = react_types::is_react_builtin(bare, &ctx.extra_builtins)
        || react_types::is_attribute_builtin(bare)
        || react_types::html_element_for(bare).is_some()
        || matches!(bare, "ComponentProps" | "ComponentPropsWithoutRef" | "ComponentPropsWithRef" | "HTMLProps");
    (named && super::may_be_react_builtin(name, file, scope, ctx))
        || super::declared_by_react(name, name, file, scope, ctx)
}

fn unwrap_at_file(ty: &CollectedType) -> &CollectedType {
    match ty {
        CollectedType::AtFile { inner, .. } => unwrap_at_file(inner),
        other => other,
    }
}

/// `written`, declined as `form`: an `opaque` type, with its diagnostic.
pub(super) fn decline(form: CheckerForm, written: String, file: &Utf8Path, state: &mut ResolveState) -> PropType {
    let diagnostic = diagnostic(DiagnosticSeverity::Info, form, &written, file, "it will appear as opaque");
    OpaqueDetail::give_up(state, written, OpaqueReason::NeedsChecker { form }, diagnostic)
}

/// The props base `written`, declined as `form`: named in `composes`, with a warning, since the component loses the
/// props it would give.
pub(super) fn decline_chain(
    form: CheckerForm,
    written: String,
    file: &Utf8Path,
    state: &mut ResolveState,
) -> ResolvedChain {
    let diagnostic = diagnostic(DiagnosticSeverity::Warning, form, &written, file, "its props are not listed");
    ResolvedChain::give_up(written, Some(diagnostic), state)
}

/// The warning for a `factoryResult` component under the thin fallback whose props are a generic callee's result: the
/// props its own arguments give (a render function's) are still listed.
pub(super) fn callee_declined(mapping: &ComponentMapping) -> Diagnostic {
    let (name, file) = (&mapping.component_name, &mapping.file_path);
    Diagnostic::new(
        DiagnosticSeverity::Warning,
        DiagnosticCode::OpaqueType,
        format!(
            "'{name}' in '{file}' is built by a generic call, whose result the thin structural fallback leaves to the \
             checker — its props are not listed"
        ),
    )
    .with_file(file.to_string())
    .with_help("Run with the checker, which reads the call's result.")
}

fn diagnostic(
    severity: DiagnosticSeverity,
    form: CheckerForm,
    written: &str,
    file: &Utf8Path,
    outcome: &str,
) -> Diagnostic {
    Diagnostic::new(
        severity,
        DiagnosticCode::OpaqueType,
        format!(
            "'{written}' in '{file}' is {}, which the thin structural fallback leaves to the checker — {outcome}",
            form.describe()
        ),
    )
    .with_file(file.to_string())
    .with_help("Run with the checker, or declare the type as a module-level, non-generic interface or alias.")
}
