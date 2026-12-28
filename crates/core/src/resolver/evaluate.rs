//! The type-level evaluation a props base needs before its props can be listed, when the operands are known: the branch
//! a conditional takes for a literal (`T extends keyof Recipes ? … : …` with `T = "button"`), a member read through
//! an indexed access (`Recipes["button"]["__type"]`, generic interface members included), and the keys a mapped type
//! ranges over (`{ [K in keyof Variant]?: … }`). Anything that needs a checker (an unknown operand, a generic left
//! unbound, an inferred type) evaluates to `None`, and the caller keeps its existing handling.
//!
//! Every entry point takes a concrete `(file, scope: &DeclarationScope)` and every function returning a type returns
//! [`Scoped`] (`(CollectedType, Utf8PathBuf, DeclarationScope)`), so lexical scope is never dropped or conflated with
//! `None` across recursive steps or [`CollectedType::AtFile`] boundaries.
//!
//! Its `depth` counts only its own steps: it reads declarations and never re-enters the resolver, so callers start it
//! at 0 instead of passing the resolver's depth, which a deep chain (csstype's `Fallback<…>` under Chakra's style
//! props) would exhaust first.

use std::sync::Arc;

use camino::{Utf8Path, Utf8PathBuf};
use compact_str::CompactString;

use crate::named_type_index::LocalDeclaration;
use crate::types::*;

use super::import::{
    lookup_interface_from, lookup_interface_including_ambient, lookup_interface_module, lookup_type_alias_module,
    resolve_to_canonical,
};
use super::substitute::{bind_declared_in, build_substitution_in, substitute_alias, substitute_type};
use super::{MAX_DEPTH, ResolutionContext, unwrap_at_file_site};

/// A type, together with the file and concrete lexical scope its names resolve in.
pub(super) type Scoped = (CollectedType, Utf8PathBuf, DeclarationScope);

/// One key a mapped type ranges over, with what its source member says (a homomorphic `keyof X` keeps X's
/// optionality and documentation).
pub(super) struct Key {
    pub(super) name: String,
    pub(super) required: bool,
    pub(super) description: String,
    /// The JSDoc tags of the source member (`@default "md"`).
    pub(super) tags: std::collections::BTreeMap<String, String>,
    /// The interface that declares the key, for `keyof` an interface: a homomorphic mapped type's member keeps it as its
    /// `parent`, as TypeScript keeps the member's declaration (`{ [K in keyof Conditions]?: V }`). `None` for keys of
    /// any other form.
    pub(super) parent: Option<crate::types::PropParent>,
    /// The source member's declared type, for `keyof` an interface (`Key::parent`); `None` for keys of any other form.
    pub(super) value: Option<CollectedType>,
}

/// `ty` with a decidable conditional replaced by its branch, or an indexed access by the member it reads, together with
/// the file and concrete lexical scope the reduced type is written in. `None` when neither applies.
pub(super) fn reduce_declared(
    ty: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Scoped> {
    if depth > MAX_DEPTH {
        return None;
    }
    match ty {
        CollectedType::AtFile { file, scope, inner } => reduce_declared(inner, file, scope, ctx, depth + 1),
        CollectedType::Conditional { check, extends_type, true_type, false_type } => {
            if let Some(branch) =
                inferred_component_branch(check, extends_type, true_type, false_type, (file, scope), ctx)
            {
                return Some((branch, file.to_owned(), scope.clone()));
            }
            let branch = if extends(check, extends_type, file, scope, ctx, depth)? { true_type } else { false_type };
            Some((branch.as_ref().clone(), file.to_owned(), scope.clone()))
        }
        // Same depth: `member_declared` counts its own steps, and at 0 it answers from the run's cache.
        CollectedType::IndexedAccess { obj, key } => {
            member_declared(obj, &literal(key)?, file, scope, ctx, depth).map(Arc::unwrap_or_clone)
        }
        _ => None,
    }
}

fn inferred_component_branch(
    check: &CollectedType,
    extends_type: &CollectedType,
    true_type: &CollectedType,
    false_type: &CollectedType,
    (file, scope): (&Utf8Path, &DeclarationScope),
    ctx: &ResolutionContext,
) -> Option<CollectedType> {
    let (CollectedType::TypeOf(component), check_file, _) = unwrap_at_file_site(check, file, scope) else {
        return None;
    };
    let (props, props_file, props_scope) = super::callee::component_props_of_typeof(component, check_file, ctx)?;
    let (CollectedType::Named { name, args }, _, _) = unwrap_at_file_site(extends_type, file, scope) else {
        return None;
    };
    if !super::may_be_react_builtin(name, file, scope, ctx) {
        return None;
    }
    let [CollectedType::Raw(infer)] = args.as_slice() else { return None };
    let param = infer.trim().strip_prefix("infer ")?.trim();
    match name.strip_prefix("React.").unwrap_or(name) {
        "Context" => Some(false_type.clone()),
        "ComponentType" if !param.is_empty() => {
            let mut subst = super::substitute::Substitution::default();
            subst.insert(param, CollectedType::AtFile { file: props_file, scope: props_scope, inner: Box::new(props) });
            Some(substitute_type(true_type, &subst))
        }
        _ => None,
    }
}

/// The keys of a mapped type's constraint: `keyof X`, a string literal or a union of them.
pub(super) fn mapped_keys(
    constraint: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Vec<Key>> {
    if depth > MAX_DEPTH {
        return None;
    }
    match constraint {
        CollectedType::AtFile { file, scope, inner } => mapped_keys(inner, file, scope, ctx, depth + 1),
        // `Exclude<keyof P, "a">` and `Extract<…>`, which a key-filtering `as` clause is read as: the keys the filter's
        // literals keep.
        CollectedType::Named { name, args }
            if matches!(name.as_str(), "Exclude" | "Extract")
                && args.len() == 2
                && super::may_be_ts_lib_type(name, file, scope, ctx) =>
        {
            let keys = mapped_keys(&args[0], file, scope, ctx, depth + 1)?;
            let filter: Vec<_> =
                mapped_keys(&args[1], file, scope, ctx, depth + 1)?.into_iter().map(|key| key.name).collect();
            let extract = name == "Extract";
            Some(keys.into_iter().filter(|key| filter.contains(&key.name) == extract).collect())
        }
        // `Record<Breakpoint, V>`: an alias for a union of literals, here or in another file.
        CollectedType::Named { name, args } => {
            let (body, body_file, body_scope) = alias_body_declared(name, args, file, scope, ctx)?;
            mapped_keys(&body, &body_file, &body_scope, ctx, depth + 1)
        }
        CollectedType::KeyOf(target) => keys_of(target, file, scope, ctx, depth + 1),
        // `(typeof NODES)[number]` over `declare const NODES: readonly ["a", "b"]`: the tuple's elements.
        CollectedType::IndexedAccess { obj, key } if matches!(key.as_ref(), CollectedType::Number) => {
            let (CollectedType::TypeOf(array), array_file, array_scope) = unwrap_at_file_site(obj, file, scope) else {
                return None;
            };
            // `export const responsiveArray = ['xxxl', 'xxl'] as const`: its string values, when it holds nothing else.
            if let Some((values, _, _)) = super::primitives::const_array_values(array, array_file, array_scope, ctx) {
                return values
                    .iter()
                    .map(|value| match value {
                        EnumValue::String(name) => Some(Key {
                            name: name.clone(),
                            required: true,
                            description: String::new(),
                            tags: Default::default(),
                            parent: None,
                            value: None,
                        }),
                        _ => None,
                    })
                    .collect();
            }
            let (CollectedType::Tuple(elements), _, _) = value_type(array, array_file, array_scope, ctx)? else {
                return None;
            };
            // A tuple's elements come through as the source text of a literal (`"a"`).
            let names = elements.iter().map(|element| match &element.element_type {
                CollectedType::StringLiteral(name) => Some(name.to_string()),
                CollectedType::Raw(text) => Some(text.trim().strip_prefix('"')?.strip_suffix('"')?.to_owned()),
                _ => None,
            });
            Some(
                names
                    .map(|name| {
                        Some(Key {
                            name: name?,
                            required: true,
                            description: String::new(),
                            tags: Default::default(),
                            parent: None,
                            value: None,
                        })
                    })
                    .collect::<Option<_>>()?,
            )
        }
        other => Some(
            literal_set(other)?
                .into_iter()
                .map(|name| Key {
                    name,
                    required: true,
                    description: String::new(),
                    tags: Default::default(),
                    parent: None,
                    value: None,
                })
                .collect(),
        ),
    }
}

/// One type that assignability here can decide: a literal, a primitive, `null` or `undefined`. `boolean` is its two
/// literals.
#[derive(Clone, PartialEq)]
enum Atom {
    Str(String),
    Num(String),
    Bool(bool),
    String,
    Number,
    Null,
    Undefined,
}

impl Atom {
    fn assignable_to(&self, targets: &[Atom]) -> bool {
        targets.iter().any(|target| {
            self == target || matches!((self, target), (Atom::Str(_), Atom::String) | (Atom::Num(_), Atom::Number))
        })
    }
}

/// The atoms `ty` is a union of, following aliases; `None` when any member is something else (an object, a type
/// parameter, `any`). `never` is none.
fn atoms(
    ty: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Vec<Atom>> {
    if depth > MAX_DEPTH {
        return None;
    }
    Some(match ty {
        CollectedType::AtFile { file, scope, inner } => return atoms(inner, file, scope, ctx, depth + 1),
        CollectedType::StringLiteral(s) => vec![Atom::Str(s.to_string())],
        CollectedType::NumberLiteral(n) => vec![Atom::Num(n.to_string())],
        CollectedType::BoolLiteral(b) => vec![Atom::Bool(*b)],
        CollectedType::Boolean => vec![Atom::Bool(false), Atom::Bool(true)],
        CollectedType::String => vec![Atom::String],
        CollectedType::Number => vec![Atom::Number],
        CollectedType::Null => vec![Atom::Null],
        CollectedType::Undefined => vec![Atom::Undefined],
        CollectedType::Never => vec![],
        CollectedType::Union(members) => {
            let mut all = Vec::new();
            for member in members {
                all.extend(atoms(member, file, scope, ctx, depth + 1)?);
            }
            all
        }
        CollectedType::Named { name, args } => {
            let (body, body_file, body_scope) = alias_body_declared(name, args, file, scope, ctx)?;
            return atoms(&body, &body_file, &body_scope, ctx, depth + 1);
        }
        _ => return None,
    })
}

/// Whether `check` is assignable to `extends_type`; `None` when either side isn't known. `check` is a type made of
/// atoms, or a member read whose type is: a member read is not a naked type parameter, so the conditional doesn't
/// distribute and the whole set must be assignable (`Factory["variant"] extends string`).
fn extends(
    check: &CollectedType,
    extends_type: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<bool> {
    let (extends_inner, extends_file, extends_scope) = unwrap_at_file_site(extends_type, file, scope);
    // Everything extends `unknown` (and `any`), whatever the check is: `T extends unknown ? Omit<T, K> : never`, the
    // idiom for distributing over a union, takes its true branch.
    if matches!(extends_inner, CollectedType::Unknown | CollectedType::Any) {
        return Some(true);
    }
    let values = check_atoms(check, file, scope, ctx, depth + 1)?;
    if values.is_empty() {
        return None;
    }
    match extends_inner {
        CollectedType::KeyOf(target) => {
            let keys = keys_of(target, extends_file, extends_scope, ctx, depth + 1)?;
            Some(values.iter().all(|value| matches!(value, Atom::Str(s) if keys.iter().any(|key| &key.name == s))))
        }
        // An enum is not the union of its values to assign to: `"primary" extends Tone` is false for a string enum, which
        // atoms would read as true.
        _ if names_an_enum(extends_inner, extends_file, extends_scope, ctx, depth + 1) => None,
        _ => {
            let targets = atoms(extends_inner, extends_file, extends_scope, ctx, depth + 1)?;
            Some(values.iter().all(|value| value.assignable_to(&targets)))
        }
    }
}

/// Whether `ty` is, or has among its union members, an enum, here or through an alias.
fn names_an_enum(
    ty: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    match ty {
        CollectedType::AtFile { file, scope, inner } => names_an_enum(inner, file, scope, ctx, depth + 1),
        CollectedType::Union(members) => {
            members.iter().any(|member| names_an_enum(member, file, scope, ctx, depth + 1))
        }
        CollectedType::Named { name, args } => {
            let bare = name.strip_suffix(DECLARATION_MARK).unwrap_or(name);
            if !scope.is_module()
                && let Some(local) = ctx.named_types.lookup_local_declaration(file, bare, scope)
            {
                return match local {
                    LocalDeclaration::Enum => true,
                    LocalDeclaration::Interface(_) => false,
                    LocalDeclaration::TypeAlias(matched, _) => {
                        if ctx.global.enum_declarations.contains_key(&format!("{file}:{matched}")) {
                            return true;
                        }
                        alias_body_declared(name, args, file, scope, ctx).is_some_and(
                            |(body, body_file, body_scope)| {
                                names_an_enum(&body, &body_file, &body_scope, ctx, depth + 1)
                            },
                        )
                    }
                };
            }
            let (alias_file, alias_name) = canonical(name, file, ctx);
            if lookup_type_alias_module(ctx, alias_file.as_str(), &alias_name).is_some_and(|(matched, _)| {
                ctx.global.enum_declarations.contains_key(&format!("{alias_file}:{matched}"))
            }) {
                return true;
            }
            alias_body_declared(name, args, file, scope, ctx).is_some_and(|(body, body_file, body_scope)| {
                names_an_enum(&body, &body_file, &body_scope, ctx, depth + 1)
            })
        }
        _ => false,
    }
}

/// What a conditional's check stands for: its atoms, or those of the member a member read reads.
fn check_atoms(
    check: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Vec<Atom>> {
    match check {
        CollectedType::AtFile { file, scope, inner } => check_atoms(inner, file, scope, ctx, depth + 1),
        CollectedType::IndexedAccess { obj, key } => match reduce_declared(check, file, scope, ctx, depth + 1) {
            Some((member, member_file, member_scope)) => atoms(&member, &member_file, &member_scope, ctx, depth + 1),
            // `Payload["variant"]` on a payload object that declares no `variant` (Mantine's factories).
            None if lacks_member(obj, &literal(key)?, file, scope, ctx, depth + 1) => Some(vec![Atom::Undefined]),
            None => None,
        },
        other => atoms(other, file, scope, ctx, depth + 1),
    }
}

/// The bare type parameter an alias's conditional is over (`type Exclude<T, U> = T extends U ? never : T`): the
/// argument bound to it is distributed over, member by member, as TypeScript does for a naked type parameter.
pub(super) fn distributive_param(alias: &CollectedTypeAlias) -> Option<&str> {
    let CollectedTypeAlias::Passthrough { target: CollectedType::Conditional { check, .. }, .. } = alias else {
        return None;
    };
    match check.as_ref() {
        CollectedType::Named { name, args } if args.is_empty() => Some(name.as_str()),
        _ => None,
    }
}

/// The members `arg` is a union of, each with the file and lexical scope it is written in: through aliases, with
/// `boolean` as `false | true` and `never` as none. A type that is not a union is its own one member.
pub(super) fn union_members(
    arg: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Vec<Scoped> {
    if depth > MAX_DEPTH {
        return vec![(arg.clone(), file.to_owned(), scope.clone())];
    }
    match arg {
        CollectedType::AtFile { file, scope, inner } => union_members(inner, file, scope, ctx, depth + 1),
        CollectedType::Union(members) => {
            members.iter().flat_map(|member| union_members(member, file, scope, ctx, depth + 1)).collect()
        }
        CollectedType::Never => vec![],
        CollectedType::Boolean => vec![
            (CollectedType::BoolLiteral(false), file.to_owned(), scope.clone()),
            (CollectedType::BoolLiteral(true), file.to_owned(), scope.clone()),
        ],
        CollectedType::Named { name, args } => match alias_body_declared(name, args, file, scope, ctx) {
            Some((body, body_file, body_scope)) if matches!(body, CollectedType::Union(_)) => {
                union_members(&body, &body_file, &body_scope, ctx, depth + 1)
            }
            _ => vec![(arg.clone(), file.to_owned(), scope.clone())],
        },
        other => vec![(other.clone(), file.to_owned(), scope.clone())],
    }
}

/// Expand the object union read by `Extract<Items[number], { type?: "submenu" }>` only when every step is known.
/// This is separate from `union_members`: a failed indexed read must not become a plausible union member.
fn object_union_members(
    arg: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Vec<Scoped>> {
    if depth > MAX_DEPTH {
        return None;
    }
    match arg {
        CollectedType::AtFile { file, scope, inner } => object_union_members(inner, file, scope, ctx, depth + 1),
        CollectedType::Named { name, args }
            if name == "NonNullable" && args.len() == 1 && super::may_be_ts_lib_type(name, file, scope, ctx) =>
        {
            object_union_members(&args[0], file, scope, ctx, depth + 1).map(|members| {
                members
                    .into_iter()
                    .filter(|(ty, _, _)| !matches!(ty, CollectedType::Null | CollectedType::Undefined))
                    .collect()
            })
        }
        CollectedType::Named { name, args } => {
            if lookup_interface_scoped(name, file, scope, ctx).is_some() {
                return Some(vec![(arg.clone(), file.to_owned(), scope.clone())]);
            }
            let (body, body_file, body_scope) = alias_body_declared(name, args, file, scope, ctx)?;
            object_union_members(&body, &body_file, &body_scope, ctx, depth + 1)
        }
        CollectedType::Union(members) => {
            let mut expanded = Vec::new();
            for member in members {
                expanded.extend(object_union_members(member, file, scope, ctx, depth + 1)?);
            }
            Some(expanded)
        }
        CollectedType::IndexedAccess { obj, key } if matches!(key.as_ref(), CollectedType::Number) => {
            let (elem, elem_file, elem_scope) = array_element(obj, file, scope, ctx, depth + 1)?;
            object_union_members(&elem, &elem_file, &elem_scope, ctx, depth + 1)
        }
        CollectedType::IndexedAccess { .. } => {
            let (member, member_file, member_scope) = reduce_declared(arg, file, scope, ctx, depth + 1)?;
            object_union_members(&member, &member_file, &member_scope, ctx, depth + 1)
        }
        CollectedType::Null | CollectedType::Undefined | CollectedType::Object(_) => {
            Some(vec![(arg.clone(), file.to_owned(), scope.clone())])
        }
        CollectedType::Intersection(_)
        | CollectedType::Array(_)
        | CollectedType::Readonly(_)
        | CollectedType::Tuple(_)
        | CollectedType::TypeOf(_)
        | CollectedType::Conditional { .. }
        | CollectedType::Mapped { .. }
        | CollectedType::KeyOf(_)
        | CollectedType::Raw(_)
        | CollectedType::String
        | CollectedType::Number
        | CollectedType::Boolean
        | CollectedType::Any
        | CollectedType::Never
        | CollectedType::Unknown
        | CollectedType::Void
        | CollectedType::BigInt
        | CollectedType::Symbol
        | CollectedType::UniqueSymbol
        | CollectedType::BigIntLiteral(_)
        | CollectedType::Callable { .. }
        | CollectedType::StringLiteral(_)
        | CollectedType::NumberLiteral(_)
        | CollectedType::BoolLiteral(_)
        | CollectedType::TemplateLiteral(_)
        | CollectedType::Function { .. } => Some(vec![(arg.clone(), file.to_owned(), scope.clone())]),
    }
}

fn array_element(
    arg: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Scoped> {
    if depth > MAX_DEPTH {
        return None;
    }
    match arg {
        CollectedType::AtFile { file, scope, inner } => array_element(inner, file, scope, ctx, depth + 1),
        CollectedType::Named { name, args }
            if name == "NonNullable" && args.len() == 1 && super::may_be_ts_lib_type(name, file, scope, ctx) =>
        {
            array_element(&args[0], file, scope, ctx, depth + 1)
        }
        CollectedType::Named { name, args } => {
            let (body, body_file, body_scope) = alias_body_declared(name, args, file, scope, ctx)?;
            array_element(&body, &body_file, &body_scope, ctx, depth + 1)
        }
        CollectedType::IndexedAccess { .. } => {
            let (member, member_file, member_scope) = reduce_declared(arg, file, scope, ctx, depth + 1)?;
            array_element(&member, &member_file, &member_scope, ctx, depth + 1)
        }
        CollectedType::Union(members) => {
            let mut arrays =
                members.iter().filter(|member| !matches!(member, CollectedType::Null | CollectedType::Undefined));
            let one = arrays.next()?;
            if arrays.next().is_some() {
                return None;
            }
            array_element(one, file, scope, ctx, depth + 1)
        }
        CollectedType::Array(inner) => Some((inner.as_ref().clone(), file.to_owned(), scope.clone())),
        CollectedType::Readonly(inner) => array_element(inner, file, scope, ctx, depth + 1),
        CollectedType::Object(_)
        | CollectedType::Intersection(_)
        | CollectedType::Tuple(_)
        | CollectedType::TypeOf(_)
        | CollectedType::Conditional { .. }
        | CollectedType::Mapped { .. }
        | CollectedType::KeyOf(_)
        | CollectedType::Raw(_)
        | CollectedType::String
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
        | CollectedType::BigIntLiteral(_)
        | CollectedType::Callable { .. }
        | CollectedType::StringLiteral(_)
        | CollectedType::NumberLiteral(_)
        | CollectedType::BoolLiteral(_)
        | CollectedType::TemplateLiteral(_)
        | CollectedType::Function { .. } => None,
    }
}

/// The selected members of a discriminated object union, each with its file and declaration scope, or `None` if the
/// filter cannot be decided.
pub(super) fn extracted_object_members(
    source: &CollectedType,
    filter: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
) -> Option<Vec<Scoped>> {
    let CollectedType::Object(fields) = filter else { return None };
    let [field] = fields.as_slice() else { return None };
    if field.required || !field.is_member() {
        return None;
    }
    let CollectedType::StringLiteral(wanted) = &field.collected_type else { return None };
    let mut selected = Vec::new();
    for (member_type, member_file, member_scope) in object_union_members(source, file, scope, ctx, 0)? {
        if matches!(member_type, CollectedType::Null | CollectedType::Undefined) {
            continue;
        }
        let actual = member_declared(&member_type, &field.name, &member_file, &member_scope, ctx, 0)?;
        let values = atoms(&actual.0, &actual.1, &actual.2, ctx, 0)?;
        if !values.is_empty() && values.iter().all(|value| value == &Atom::Str(wanted.to_string())) {
            selected.push((member_type, member_file, member_scope));
        }
    }
    Some(selected)
}

/// Whether `obj` is an object type, through aliases, whose fields are all known and none is `key`.
fn lacks_member(
    obj: &CollectedType,
    key: &str,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    match obj {
        CollectedType::AtFile { file, scope, inner } => lacks_member(inner, key, file, scope, ctx, depth + 1),
        // An index signature may still hold the member, as may an object with no fields.
        CollectedType::Object(fields) => !fields.is_empty() && fields.iter().all(|f| f.is_member() && f.name != key),
        CollectedType::Named { name, args } => {
            alias_body_declared(name, args, file, scope, ctx).is_some_and(|(body, body_file, body_scope)| {
                lacks_member(&body, key, &body_file, &body_scope, ctx, depth + 1)
            })
        }
        _ => false,
    }
}

/// The names `keyof target` produces: an interface's members (its ancestors' too), or an object type's fields.
pub(super) fn keys_of(
    target: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Vec<Key>> {
    if depth > MAX_DEPTH {
        return None;
    }
    match target {
        CollectedType::AtFile { file, scope, inner } => keys_of(inner, file, scope, ctx, depth + 1),
        // `keyof typeof Icons`: the keys of a `const` object literal.
        CollectedType::TypeOf(name) => {
            let (ty, val_file, val_scope) = value_type(name, file, scope, ctx)?;
            keys_of(&ty, &val_file, &val_scope, ctx, depth + 1)
        }
        CollectedType::Object(fields) => Some(
            fields
                .iter()
                .filter(|f| f.is_member())
                .map(|f| Key {
                    name: f.name.clone(),
                    required: f.required,
                    description: f.description.clone(),
                    tags: Default::default(),
                    parent: None,
                    value: None,
                })
                .collect(),
        ),
        CollectedType::Named { name, args } => {
            if let Some(iface) = lookup_interface_scoped(name, file, scope, ctx) {
                let mut keys = Vec::new();
                interface_keys(iface, ctx, depth + 1, &mut keys);
                return Some(keys);
            }
            let (body, body_file, body_scope) = alias_body_declared(name, args, file, scope, ctx)?;
            keys_of(&body, &body_file, &body_scope, ctx, depth + 1)
        }
        _ => None,
    }
}

/// What `typeof name` denotes where `name` is a `const` the extractor read the type of (`extractor/values.rs`): its
/// literal type, or an object literal whose keys are known, together with its declaring file and scope.
pub(super) fn value_type(
    name: &str,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
) -> Option<Scoped> {
    let bare = name.strip_suffix(DECLARATION_MARK).unwrap_or(name);
    let typeof_key = format!("typeof {bare}");
    if !scope.is_module()
        && let Some(LocalDeclaration::TypeAlias(matched, CollectedTypeAlias::Passthrough { target, .. })) =
            ctx.named_types.lookup_local_declaration(file, &typeof_key, scope)
    {
        super::deps::record(file);
        let decl_scope = ctx.named_types.lookup_local_alias_scope(file, &matched).cloned().unwrap_or_default();
        return Some((target.clone(), file.to_owned(), decl_scope));
    }
    let (value_file, value_name) = canonical(name, file, ctx);
    match lookup_type_alias_module(ctx, value_file.as_str(), &format!("typeof {value_name}"))?.1 {
        CollectedTypeAlias::Passthrough { target, .. } => Some((target.clone(), value_file, DeclarationScope::MODULE)),
        _ => None,
    }
}

/// An interface's members, then those of every interface it extends that the project declares.
fn interface_keys(iface: &CollectedInterface, ctx: &ResolutionContext, depth: u8, keys: &mut Vec<Key>) {
    for prop in &iface.props {
        if !keys.iter().any(|key| key.name == prop.name) {
            keys.push(Key {
                name: prop.name.clone(),
                required: prop.required,
                description: prop.description.clone(),
                tags: prop.tags.clone(),
                parent: Some(crate::types::PropParent {
                    name: iface.name.to_string(),
                    file_name: iface.file_path.to_string(),
                }),
                value: Some(prop.collected_type.clone()),
            });
        }
    }
    if depth > MAX_DEPTH {
        return;
    }
    for parent in &iface.extends {
        let name = match parent {
            ExtendsRef::SameFile { name, .. } => name,
            ExtendsRef::Imported { local_name, .. } => local_name,
            // React's own interfaces name their parents by the spelling the extractor recognizes as React's.
            ExtendsRef::Builtin { name, .. } => name,
        };
        let found = lookup_interface_scoped(name, &iface.file_path, &iface.scope, ctx).or_else(|| {
            let (file, name) = canonical(name, &iface.file_path, ctx);
            react_interface(ctx, &file, &name)
        });
        if let Some(parent) = found {
            interface_keys(parent, ctx, depth + 1, keys);
        }
    }
}

/// The member names of React's interface `name` (`HTMLAttributes`, with the interfaces it extends), whether or not
/// React's declarations were merged into the run. `None` when `name` is not one of React's interfaces.
pub(super) fn react_interface_keys(name: &str, file: &Utf8Path, ctx: &ResolutionContext) -> Option<Vec<String>> {
    let (canonical_file, canonical_name) = canonical(name, file, ctx);
    let iface = react_interface(ctx, &canonical_file, &canonical_name)?;
    let mut keys = Vec::new();
    interface_keys(iface, ctx, 0, &mut keys);
    Some(keys.into_iter().map(|key| key.name.to_string()).collect())
}

/// The type of member `key` of `obj`, read as `obj[key]` reads it, shared with its declaring file and concrete lexical
/// scope: csstype's keyword unions have dozens of members, and every style prop of every component reads one.
pub(super) fn member_declared(
    obj: &CollectedType,
    key: &str,
    file: &Utf8Path,
    in_scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Arc<Scoped>> {
    // A read from the top of a walk depends only on the declarations, so a run answers it once (`member_reads`).
    if let (CollectedType::Named { name, args }, 0) = (obj, depth) {
        let suffix = in_scope.local_key_suffix().unwrap_or_default();
        // The arguments are keyed by structure: their printed form drops the file and type parameters they are read
        // under, and the same text read under another scope is another answer.
        let name: Box<str> = if args.is_empty() && suffix.is_empty() {
            Box::from(name.as_str())
        } else if args.is_empty() {
            format!("{name}{suffix}").into()
        } else {
            use std::hash::Hasher;
            let mut hasher = rustc_hash::FxHasher::default();
            obj.structural_hash(&mut hasher);
            format!("{}#{:x}{suffix}", obj.to_raw_string(), hasher.finish()).into()
        };
        let cache_key = (Box::from(file.as_str()), name, Box::from(key));
        if let Some(read) = ctx.member_reads.get(&cache_key) {
            super::deps::replay(&read.deps);
            return read.found.clone();
        }
        let (found, deps) =
            super::deps::capturing(|| member_uncached(obj, key, file, in_scope, ctx, depth).map(Arc::new));
        ctx.member_reads.insert(cache_key, MemberRead { found: found.clone(), deps });
        return found;
    }
    member_uncached(obj, key, file, in_scope, ctx, depth).map(Arc::new)
}

/// The most members a member read's union may have to be shown in place of the read (`Variant["size"]` becomes its
/// literals). A longer one, such as csstype's keyword unions, stays as written, the way TypeScript truncates a long
/// type when it prints one.
pub(super) const MAX_DISPLAYED_MEMBERS: usize = 32;

/// The type an indexed access reads, shared with its declaring file and concrete lexical scope, when it has at most
/// `MAX_DISPLAYED_MEMBERS` union members.
pub(super) fn displayed_member(
    access: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
) -> Option<Arc<Scoped>> {
    let CollectedType::IndexedAccess { obj, key } = access else { return None };
    let found = member_declared(obj, &literal(key)?, file, scope, ctx, 0)?;
    let (inner, _, _) = unwrap_at_file_site(&found.0, &found.1, &found.2);
    let members = match inner {
        CollectedType::Union(members) => members.len(),
        _ => 1,
    };
    (members <= MAX_DISPLAYED_MEMBERS).then_some(found)
}

/// `(file, type as written, key)` of a cached member read.
pub(crate) type MemberReadKey = (Box<str>, Box<str>, Box<str>);

/// A cached `member` answer and the files it read.
#[derive(Clone)]
pub(crate) struct MemberRead {
    found: Option<Arc<Scoped>>,
    deps: super::deps::Dependencies,
}

impl MemberRead {
    pub(super) fn deps(&self) -> &super::deps::Dependencies {
        &self.deps
    }
}

/// The member's type, declaring file, and concrete lexical scope.
fn member_uncached(
    obj: &CollectedType,
    key: &str,
    file: &Utf8Path,
    in_scope: &DeclarationScope,
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<Scoped> {
    if depth > MAX_DEPTH {
        return None;
    }
    match obj {
        CollectedType::AtFile { file, scope, inner } => member_uncached(inner, key, file, scope, ctx, depth + 1),
        // A property of `A & B` is read from the constituents that declare it, as TypeScript reads it: a constituent
        // with only an index signature (`{ spacing: SpacingToken } & { [token: string]: never }`) adds nothing to a
        // declared name. Declared by several, it is their intersection.
        CollectedType::Intersection(members) => {
            let mut found: Vec<Scoped> =
                members.iter().filter_map(|m| member_uncached(m, key, file, in_scope, ctx, depth + 1)).collect();
            match found.len() {
                0 => None,
                1 => found.pop(),
                _ => Some((
                    CollectedType::Intersection(
                        found
                            .into_iter()
                            .map(|(ty, at, scope)| CollectedType::AtFile { file: at, scope, inner: Box::new(ty) })
                            .collect(),
                    ),
                    file.to_owned(),
                    in_scope.clone(),
                )),
            }
        }
        CollectedType::Object(fields) => Some((
            fields.iter().find(|f| f.is_member() && f.name == key)?.collected_type.clone(),
            file.to_owned(),
            in_scope.clone(),
        )),
        CollectedType::Named { name, args } => {
            let found = lookup_interface_scoped(name, file, in_scope, ctx).or_else(|| {
                let (canonical_file, canonical_name) = canonical(name, file, ctx);
                react_interface(ctx, &canonical_file, &canonical_name)
            });
            if let Some(iface) = found {
                // Member `key` of the interface, its type parameters bound to `args`.
                return interface_prop(iface, args, key, (file, in_scope), ctx, depth + 1)
                    .map(|prop| (prop.ty, prop.file, prop.scope));
            }
            let (body, body_file, body_scope) = alias_body_declared(name, args, file, in_scope, ctx)?;
            member_uncached(&body, key, &body_file, &body_scope, ctx, depth + 1)
        }
        // `{ [P in keyof T]: T[P] | … }["width"]` (csstype's `Fallback<T>`): the value with the key bound, when the keys
        // include it. Over `keyof T` the key's presence is a member read of `T`, which avoids listing all of T's keys.
        CollectedType::Mapped { param, key_type, value_type, .. } => {
            let (key_inner, key_file, key_scope) = unwrap_at_file_site(key_type, file, in_scope);
            let present = match key_inner {
                CollectedType::KeyOf(target) => {
                    member_declared(target, key, key_file, key_scope, ctx, depth + 1).is_some()
                }
                _ => mapped_keys(key_inner, key_file, key_scope, ctx, depth + 1)?.iter().any(|k| k.name == key),
            };
            if !present {
                return None;
            }
            let bound = [CollectedType::StringLiteral(key.into())];
            let subst = build_substitution_in(std::slice::from_ref(param), &bound, file, in_scope, &mut Vec::new());
            Some((substitute_type(value_type, &subst), file.to_owned(), in_scope.clone()))
        }
        // `A["x"]["y"]`, `(T extends … ? A : B)["x"]`.
        CollectedType::IndexedAccess { .. } | CollectedType::Conditional { .. } => {
            let (reduced, reduced_file, reduced_scope) = reduce_declared(obj, file, in_scope, ctx, depth + 1)?;
            member_uncached(&reduced, key, &reduced_file, &reduced_scope, ctx, depth + 1)
        }
        _ => None,
    }
}

/// A member as its interface declares it: the type with the interface's parameters bound, whether it is required, and
/// its documentation.
pub(super) struct DeclaredProp {
    pub(super) ty: CollectedType,
    pub(super) required: bool,
    pub(super) description: String,
    pub(super) file: Utf8PathBuf,
    /// The interface that declares it, which may be an ancestor of the one read.
    pub(super) declared_by: String,
    /// Where `ty` is written: the scope of the declaration that declares the member.
    pub(super) scope: DeclarationScope,
}

/// Whether `name` (as written in `file`) is one of React's interfaces, which `react_declared_prop` can read.
pub(super) fn is_react_interface(name: &str, file: &Utf8Path, ctx: &ResolutionContext) -> bool {
    let (canonical_file, canonical_name) = canonical(name, file, ctx);
    react_interface(ctx, &canonical_file, &canonical_name).is_some()
}

/// React's own interface `name` (as written in `file`, `React.AriaAttributes` or `AriaAttributes`), read from its
/// declaration whether or not React's declarations were merged into the run (`html_attributes` other than `full`).
pub(super) fn react_declared_prop(
    name: &str,
    args: &[CollectedType],
    key: &str,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
) -> Option<DeclaredProp> {
    let (canonical_file, canonical_name) = canonical(name, file, ctx);
    let iface = react_interface(ctx, &canonical_file, &canonical_name)?;
    interface_prop(iface, args, key, (file, scope), ctx, 0)
}

fn interface_prop(
    iface: &CollectedInterface,
    args: &[CollectedType],
    key: &str,
    (args_file, args_scope): (&Utf8Path, &DeclarationScope),
    ctx: &ResolutionContext,
    depth: u8,
) -> Option<DeclaredProp> {
    let params = ctx
        .named_types
        .lookup_interface_type_params_for(iface)
        .or_else(|| ctx.react_types.as_deref()?.lookup_interface_type_params_for(iface));
    let defaults = ctx
        .named_types
        .lookup_interface_param_defaults_for(iface)
        .or_else(|| ctx.react_types.as_deref()?.lookup_interface_param_defaults_for(iface));
    let subst = match params {
        Some(params) if !params.is_empty() && (!args.is_empty() || defaults.is_some()) => Some(bind_declared_in(
            params,
            defaults,
            args,
            args_file,
            args_scope,
            &iface.file_path,
            &iface.scope,
            &mut Vec::new(),
        )),
        _ => None,
    };
    // A member's type, or a parent's arguments (`extends StandardProperties<TLength>`), bound to `args`.
    let bind = |ty: &CollectedType| match &subst {
        Some(subst) => substitute_type(ty, subst),
        None => ty.clone(),
    };
    if let Some(prop) = iface.props.iter().find(|p| p.name == key) {
        return Some(DeclaredProp {
            ty: bind(&prop.collected_type),
            required: prop.required,
            description: prop.description.clone(),
            file: iface.file_path.clone(),
            declared_by: iface.name.to_string(),
            scope: iface.scope.clone(),
        });
    }
    if depth > MAX_DEPTH {
        return None;
    }
    iface.extends.iter().find_map(|parent| {
        let (name, type_args) = match parent {
            ExtendsRef::SameFile { name, type_args } => (name, type_args),
            ExtendsRef::Imported { local_name, type_args, .. } => (local_name, type_args),
            // React's own interfaces name their parents by the spelling the extractor recognizes as React's
            // (`HTMLAttributes<T> extends AriaAttributes, DOMAttributes<T>`).
            ExtendsRef::Builtin { name, type_args, .. } => (name, type_args),
        };
        let type_args: Vec<CollectedType> = type_args.iter().map(&bind).collect();
        let parent_iface = lookup_interface_scoped(name, &iface.file_path, &iface.scope, ctx).or_else(|| {
            let (parent_file, parent_name) = canonical(name, &iface.file_path, ctx);
            lookup_interface_from(ctx, parent_file.as_str(), &parent_name, &iface.scope)
                .or_else(|| react_interface(ctx, &parent_file, &parent_name))
        });
        match parent_iface {
            Some(parent) => interface_prop(parent, &type_args, key, (&iface.file_path, &iface.scope), ctx, depth + 1),
            // An interface may extend an alias (csstype's `StandardLonghandPropertiesFallback = Fallback<…>`).
            None => {
                let parent = CollectedType::Named { name: name.clone(), args: type_args };
                member_uncached(&parent, key, &iface.file_path, &iface.scope, ctx, depth + 1).map(
                    |(ty, file, scope)| DeclaredProp {
                        ty,
                        required: false,
                        description: String::new(),
                        file,
                        declared_by: name.to_string(),
                        scope,
                    },
                )
            }
        }
    })
}

/// Whether `name` is a type alias or interface the run (or an ambient lib) declares from `(file, scope)`. A type
/// parameter or an unresolvable name is not.
pub(super) fn is_declared_type(name: &str, file: &Utf8Path, scope: &DeclarationScope, ctx: &ResolutionContext) -> bool {
    let bare = name.strip_suffix(DECLARATION_MARK).unwrap_or(name);
    if !scope.is_module() && ctx.named_types.lookup_local_declaration(file, bare, scope).is_some() {
        return true;
    }
    let (decl_file, decl_name) = canonical(name, file, ctx);
    lookup_type_alias_module(ctx, decl_file.as_str(), &decl_name).is_some()
        || lookup_interface_including_ambient(ctx, decl_file.as_str(), &decl_name).is_some()
        || react_interface(ctx, &decl_file, &decl_name).is_some()
}

/// A type alias's definition with `args` bound to its parameters, together with the declaring file and concrete lexical
/// scope its body is written in.
pub(super) fn alias_body_declared(
    name: &CompactString,
    args: &[CollectedType],
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
) -> Option<Scoped> {
    let bare = name.strip_suffix(DECLARATION_MARK).unwrap_or(name);
    let (alias_file, matched, alias, alias_scope) = if !scope.is_module()
        && let Some(local) = ctx.named_types.lookup_local_declaration(file, bare, scope)
    {
        match local {
            LocalDeclaration::TypeAlias(matched, alias) => {
                super::deps::record(file);
                let decl_scope = ctx.named_types.lookup_local_alias_scope(file, &matched).cloned().unwrap_or_default();
                (file.to_owned(), matched, alias, decl_scope)
            }
            // A local interface or unfolded enum shadows any outer alias of the same name.
            LocalDeclaration::Interface(_) | LocalDeclaration::Enum => return None,
        }
    } else {
        let (alias_file, alias_name) = canonical(name, file, ctx);
        let (matched, alias) = lookup_type_alias_module(ctx, alias_file.as_str(), &alias_name)?;
        let decl_scope = ctx.named_types.lookup_local_alias_scope(&alias_file, &matched).cloned().unwrap_or_default();
        (alias_file, matched, alias, decl_scope)
    };
    let defaults = ctx.named_types.lookup_type_param_defaults(&alias_file, &matched);
    let alias = match ctx.named_types.lookup_type_alias_params(&alias_file, &matched) {
        Some(params) if !args.is_empty() || defaults.is_some() => substitute_alias(
            alias,
            &bind_declared_in(params, defaults, args, file, scope, &alias_file, &alias_scope, &mut Vec::new()),
        ),
        _ => alias.clone(),
    };
    let body = match alias {
        CollectedTypeAlias::Passthrough { target, .. } => target,
        CollectedTypeAlias::Intersection { members, .. } => CollectedType::Intersection(members),
        CollectedTypeAlias::Union { members, .. } => CollectedType::Union(members),
        CollectedTypeAlias::LiteralUnion { members, .. } => {
            CollectedType::Union(members.into_iter().map(|m| CollectedType::StringLiteral(m.into())).collect())
        }
        _ => return None,
    };
    Some((body, alias_file, alias_scope))
}

/// Look up an interface named `name` as written in `(file, scope)`: a local declaration in an enclosing function, block
/// or `switch` case shadows module-level declarations and imports, and a local alias/enum stops lookup before reaching
/// a module-level or ambient interface.
fn lookup_interface_scoped<'c>(
    name: &str,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &'c ResolutionContext,
) -> Option<&'c CollectedInterface> {
    let bare = name.strip_suffix(DECLARATION_MARK).unwrap_or(name);
    if !scope.is_module()
        && let Some(local) = ctx.named_types.lookup_local_declaration(file, bare, scope)
    {
        return match local {
            LocalDeclaration::Interface(iface) => {
                super::deps::record(file);
                Some(iface)
            }
            LocalDeclaration::TypeAlias(..) | LocalDeclaration::Enum => None,
        };
    }
    let (canonical_file, canonical_name) = canonical(name, file, ctx);
    lookup_interface_module(ctx, canonical_file.as_str(), &canonical_name)
        .or_else(|| lookup_interface_including_ambient(ctx, canonical_file.as_str(), &canonical_name))
}

/// An interface of React's that curated mode indexes apart from the run's declarations (React index): reading a member
/// of one reads its declaration, as Full mode does.
fn react_interface<'c>(ctx: &'c ResolutionContext, file: &Utf8Path, name: &str) -> Option<&'c CollectedInterface> {
    ctx.react_index().lookup_interface_module(file, name)
}

fn canonical(name: &str, file: &Utf8Path, ctx: &ResolutionContext) -> (Utf8PathBuf, String) {
    let name = name.strip_suffix(DECLARATION_MARK).unwrap_or(name);
    if let Some(found) = resolve_to_canonical(name, file, ctx, &mut Vec::new()) {
        return found;
    }
    canonical_unimported(name, file, ctx)
}

fn canonical_unimported(name: &str, file: &Utf8Path, ctx: &ResolutionContext) -> (Utf8PathBuf, String) {
    // `@types/react`'s UMD global (`export as namespace React`): `React.CSSProperties` without an import.
    match name.strip_prefix("React.") {
        Some(member) => (super::react::resolve_react_types_file(file, ctx).into(), member.to_owned()),
        // The global `JSX` namespace (`JSX.IntrinsicElements`, next/image's `ImageProps`) is React's `React.JSX` when
        // nothing in scope binds the name `JSX`.
        None if name.starts_with("JSX.")
            && super::may_be_react_builtin("JSX", file, DeclarationScope::module(), ctx) =>
        {
            (super::react::resolve_react_types_file(file, ctx).into(), name.to_owned())
        }
        None => (file.to_owned(), name.to_owned()),
    }
}

/// The string a literal type denotes.
fn literal(ty: &CollectedType) -> Option<String> {
    match ty {
        CollectedType::AtFile { inner, .. } => literal(inner),
        CollectedType::StringLiteral(s) => Some(s.to_string()),
        _ => None,
    }
}

/// The strings a literal or a union of literals denotes.
fn literal_set(ty: &CollectedType) -> Option<Vec<String>> {
    match ty {
        CollectedType::AtFile { inner, .. } => literal_set(inner),
        CollectedType::Union(members) => members.iter().map(literal).collect(),
        other => Some(vec![literal(other)?]),
    }
}
