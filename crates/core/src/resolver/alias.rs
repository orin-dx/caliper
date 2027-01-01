//! Type alias chain and type-level resolution.

use std::collections::BTreeMap;
use std::sync::Arc;

use camino::Utf8Path;
use compact_str::CompactString;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::types::*;

use super::chain::resolve_props_chain;
use super::collected::resolve_collected_type;
use super::primitives::union_of;
use super::{ResolutionContext, ResolvedChain};

/// The utility `alias` is, its base, its keys and the file declaring it; `None` for an alias of another form.
fn utility_parts(
    alias: &CollectedTypeAlias,
) -> Option<(&'static str, &CollectedType, Option<&CollectedType>, &Utf8Path)> {
    match alias {
        CollectedTypeAlias::Omit { base, keys, file_path } => Some(("Omit", base, Some(keys), file_path)),
        CollectedTypeAlias::Pick { base, keys, file_path } => Some(("Pick", base, Some(keys), file_path)),
        CollectedTypeAlias::Partial { base, file_path } => Some(("Partial", base, None, file_path)),
        CollectedTypeAlias::Required { base, file_path } => Some(("Required", base, None, file_path)),
        CollectedTypeAlias::Union { .. }
        | CollectedTypeAlias::Intersection { .. }
        | CollectedTypeAlias::LiteralUnion { .. }
        | CollectedTypeAlias::Passthrough { .. } => None,
    }
}

/// Resolve a `CollectedTypeAlias` as a props chain.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_type_alias_chain(
    alias: &CollectedTypeAlias,
    _consuming_file: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    if let Some((utility, base, keys, file)) = utility_parts(alias)
        && ctx.thin_at(file)
    {
        let args = std::iter::once(base).chain(keys).cloned().collect();
        let written = CollectedType::Named { name: utility.into(), args };
        return super::thin::decline_chain(CheckerForm::UtilityType, written.to_raw_string(), file, state);
    }
    match alias {
        // Delegate to the generic CollectedType→chain resolver, which already
        // handles Named (interfaces/type aliases), Object (inline literals),
        // Intersection, and Union targets. Previously this arm only matched
        // `Named` and silently dropped everything else (e.g. an inline
        // `{ x: string }` object literal used directly as props), which lost
        // the whole component's props with no diagnostic.
        CollectedTypeAlias::Passthrough { target, file_path } => {
            resolve_base_as_chain(target, file_path, mapping, ctx, state, depth)
        }

        CollectedTypeAlias::Omit { base, keys, file_path } => {
            // The base is read once, knowing the keys this `Omit` (and any around it) takes away, so each source in it
            // collapses by the members that reach the component (`ResolutionContext::collapses`). The keys are read
            // first in a detached state; their diagnostics come from the read after the base, as before.
            let mut detached = state.detached();
            let known = resolve_key_set(keys, file_path, mapping, ctx, &mut detached, depth);
            let outer = state.omitted.clone();
            let expand_all = state.expand_all;
            match known {
                Some(known) => {
                    let mut all: FxHashSet<String> = outer.as_deref().cloned().unwrap_or_default();
                    all.extend(known);
                    state.omitted = Some(Arc::new(all));
                }
                // Keys that are not a finite union of string literals (`string`, `string & {}`, a template literal):
                // what reaches is unknown, so no source of the base collapses (`ResolutionContext::collapses`). It is
                // listed, and the checker, which knows the keys, answers what reaches.
                None => state.expand_all = expand_all || ctx.can_collapse(),
            }
            let mut chain = resolve_base_as_chain(base, file_path, mapping, ctx, state, depth);
            state.omitted = outer;
            state.expand_all = expand_all;
            let Some(omitted) = resolve_key_set_or_warn("Omit", keys, file_path, mapping, ctx, state, depth) else {
                return chain;
            };
            let omitted_set: FxHashSet<&str> = omitted.iter().map(String::as_str).collect();
            chain.props.retain(|p| !omitted_set.contains(p.name.as_str()));
            chain.notable.retain(|p| !omitted_set.contains(p.name.as_str()));
            // Record omitted keys in the relevant inheritance layer.
            for layer in &mut chain.inheritance {
                // A collapsed layer names the props it holds, so an omitted one is no longer held.
                if !layer.members.is_empty() {
                    let held = layer.members.len();
                    layer.members.retain(|name| !omitted_set.contains(name.as_str()));
                    layer.total_props =
                        layer.total_props.saturating_sub(u32::try_from(held - layer.members.len()).unwrap_or(0));
                }
                for key in &omitted {
                    if !layer.omitted.contains(key) {
                        layer.omitted.push(key.clone());
                    }
                }
            }
            chain
        }

        CollectedTypeAlias::Pick { base, keys, file_path } => {
            let expand_all = state.expand_all;
            state.expand_all = expand_all || ctx.can_collapse();
            let mut chain = resolve_base_as_chain(base, file_path, mapping, ctx, state, depth);
            state.expand_all = expand_all;
            let Some(picked) = resolve_key_set_or_warn("Pick", keys, file_path, mapping, ctx, state, depth) else {
                chain.props.clear();
                return chain;
            };
            let picked_set: FxHashSet<&str> = picked.iter().map(String::as_str).collect();
            chain.props.retain(|p| picked_set.contains(p.name.as_str()));
            chain.notable.retain(|p| picked_set.contains(p.name.as_str()));
            // The base was a `composes` entry with no picked props (React's declarations stay out of the run unless the
            // attributes are `full`, and then a base interface can still list none of them): read them from React.
            let missing: Vec<String> =
                picked.iter().filter(|name| !chain.props.iter().any(|prop| &prop.name == *name)).cloned().collect();
            if !missing.is_empty() {
                chain.props.extend(react_picked_props(base, &missing, file_path, mapping, ctx, state, depth));
            }
            // Only the picked attributes remain: each is read from the element's layer, which then has nothing left to list.
            for name in &picked {
                if chain.props.iter().any(|prop| &prop.name == name) {
                    continue;
                }
                let attribute = chain.inheritance.iter().find_map(|layer| {
                    layer_attribute(layer, name, ctx, state, depth).filter(|_| layer.html_element.is_some())
                });
                if let Some(attribute) = attribute {
                    chain.props.push(attribute);
                }
            }
            chain.inheritance.retain(|layer| layer.html_element.is_none());
            chain
        }

        CollectedTypeAlias::Partial { base, file_path } => {
            let mut chain = resolve_base_as_chain(base, file_path, mapping, ctx, state, depth);
            // Make all props optional, a collapsed source's notable ones too.
            for prop in chain.props.iter_mut().chain(chain.notable.iter_mut()).filter(|prop| prop.required) {
                Arc::make_mut(prop).required = false;
            }
            chain
        }

        CollectedTypeAlias::Required { base, file_path } => {
            let mut chain = resolve_base_as_chain(base, file_path, mapping, ctx, state, depth);
            // Make all props required, a collapsed source's notable ones too.
            for prop in chain.props.iter_mut().chain(chain.notable.iter_mut()).filter(|prop| !prop.required) {
                Arc::make_mut(prop).required = true;
            }
            chain
        }

        CollectedTypeAlias::Union { members, file_path } => {
            // Discriminated union — try to find the discriminant and merge all members.
            resolve_union_alias(members, file_path, mapping, ctx, state, depth)
        }

        CollectedTypeAlias::Intersection { members, file_path } => {
            resolve_intersection_chain(members, file_path, mapping, ctx, state, depth)
        }

        CollectedTypeAlias::LiteralUnion { members, file_path } => {
            // Pure string union used directly as a component's props base — malformed
            // usage, mirroring the diagnostic `resolve_base_as_chain`'s non-object-like
            // fallback pushes for the same "this isn't shaped like props" situation.
            let display = members.iter().map(|m| format!("\"{m}\"")).collect::<Vec<_>>().join(" | ");
            let diag = Diagnostic {
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "'{}' is a literal union and can't be used as a component's props base in '{}' — \
                     expected an interface, intersection, union, or inline object type",
                    display, file_path
                ),
                file: Some(file_path.to_string()),
                line: None,
                column: None,
                help: Some("Check that this type resolves to an object-like shape.".into()),
                code: DiagnosticCode::OpaqueType,
                affects: Vec::new(),
            };
            ResolvedChain::give_up(display, Some(diag), state)
        }
    }
}

/// `Pick<React.AriaAttributes, 'aria-label'>`: each picked key read from React's interface, as `Pick<T, K>` reads
/// `T[K]`, with the optionality and documentation the declaration gives it. Empty when the base is not one of React's
/// interfaces. A key React's declaration does not have is reported.
#[allow(clippy::too_many_arguments)]
fn react_picked_props(
    base: &CollectedType,
    picked: &[String],
    file_path: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> Vec<Arc<ParsedProp>> {
    let current_scope = state.current_scope().clone();
    let (base, file, base_scope) = super::unwrap_at_file_site(base, file_path, &current_scope);
    let CollectedType::Named { name, args } = base else { return Vec::new() };
    // An alias of React's (`ComponentProps<typeof X>`) resolves as a chain of its own, not as an interface to read.
    if !super::may_be_react_builtin(name, file, base_scope, ctx)
        || !super::evaluate::is_react_interface(name, file, ctx)
    {
        return Vec::new();
    }
    let mut props = Vec::new();
    for key in picked {
        let Some(declared) = super::evaluate::react_declared_prop(name, args, key, file, base_scope, ctx) else {
            state.diagnostics.push(Diagnostic {
                severity: DiagnosticSeverity::Info,
                message: format!("'{key}' is picked from '{name}' but React's declaration of it was not found"),
                file: Some(file.to_string()),
                line: None,
                column: None,
                help: None,
                code: DiagnosticCode::OpaqueType,
                affects: Vec::new(),
            });
            continue;
        };
        let prop_type = if state.keys_only {
            PropType::Unknown
        } else {
            resolve_collected_type(&declared.ty, &declared.file, ctx, state, depth + 1)
        };
        let default_value = state
            .param_default(mapping, key)
            .map(|code| DefaultValue { value: code.value.clone(), computed: code.computed });
        let parent = PropParent { name: declared.declared_by, file_name: declared.file.to_string() };
        props.push(ctx.share(ParsedProp::new(
            key.clone(),
            prop_type,
            declared.required,
            default_value,
            declared.description,
            Default::default(),
            Some(parent.clone()),
            vec![parent],
        )));
    }
    props
}

/// Inline fields guaranteed by both branches of an undecidable conditional; names hidden behind a reference are
/// deliberately excluded because their presence depends on resolving that reference.
fn shared_inline_keys(
    left: &CollectedType,
    right: &CollectedType,
    file: &Utf8Path,
    scope: &DeclarationScope,
    ctx: &ResolutionContext,
) -> FxHashSet<String> {
    fn collect(
        ty: &CollectedType,
        file: &Utf8Path,
        scope: &DeclarationScope,
        ctx: &ResolutionContext,
        depth: u8,
        keys: &mut FxHashSet<String>,
    ) {
        if depth > 8 {
            return;
        }
        match ty {
            CollectedType::Object(fields) => {
                keys.extend(fields.iter().filter(|field| field.is_member()).map(|field| field.name.clone()))
            }
            CollectedType::Intersection(members) => {
                for member in members {
                    collect(member, file, scope, ctx, depth + 1, keys);
                }
            }
            CollectedType::AtFile { file, scope, inner } => collect(inner, file, scope, ctx, depth + 1, keys),
            CollectedType::Named { name, args } => {
                if let Some((body, body_file, body_scope)) =
                    super::evaluate::alias_body_declared(name, args, file, scope, ctx)
                {
                    collect(&body, &body_file, &body_scope, ctx, depth + 1, keys);
                }
            }
            _ => {}
        }
    }
    let mut left_keys = FxHashSet::default();
    let mut right_keys = FxHashSet::default();
    collect(left, file, scope, ctx, 0, &mut left_keys);
    collect(right, file, scope, ctx, 0, &mut right_keys);
    left_keys.retain(|key| right_keys.contains(key));
    left_keys
}

/// Resolve a `CollectedType` as a props chain (for base types in aliases).
pub(super) fn resolve_base_as_chain(
    base: &CollectedType,
    file_path: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    if ctx.thin_at(file_path)
        && let Some(form) = super::thin::form_of(base)
    {
        return super::thin::decline_chain(form, base.to_raw_string(), file_path, state);
    }
    match base {
        CollectedType::Named { name, args } => {
            if name.strip_prefix("React.").unwrap_or(name) == "PropsWithoutRef"
                && super::may_be_react_builtin(name, file_path, state.current_scope(), ctx)
                && let Some(alias) = react_props_without_ref_alias(args, file_path)
            {
                return resolve_type_alias_chain(&alias, file_path, mapping, ctx, state, depth);
            }
            // Omit/Pick/Partial/Readonly applied to a *structured* reference — e.g. a
            // member of `Omit<T, keyof U> & U` after `T`/`U` were substituted with real
            // types (see resolver/substitute.rs). Handled directly here, rather than via
            // the string-based `resolve_props_chain` path below, so nested generics and
            // `keyof` operands survive structurally instead of being flattened to a
            // single opaque display string first.
            if super::may_be_utility(name.as_str(), file_path, state.current_scope(), ctx)
                && let Some(alias) = super::substitute::synthesize_utility_alias(name.as_str(), args, file_path)
            {
                return resolve_type_alias_chain(&alias, file_path, mapping, ctx, state, depth);
            }

            resolve_props_chain(name.as_str(), args, file_path, mapping, ctx, state, depth + 1)
        }
        // Generic-alias substitution marker (see resolver/substitute.rs and the
        // `CollectedType::AtFile` doc comment): `inner` was written in `file`, not
        // whatever file this call chain has been resolving relative to — e.g. a
        // type argument substituted from the caller's scope into a callee alias
        // declared in a different file. Switch file context and continue.
        CollectedType::AtFile { file, scope, inner } => {
            let site = state.enter_declared_in(scope);
            let chain = resolve_base_as_chain(inner, file, mapping, ctx, state, depth);
            state.leave_declared_in(site);
            chain
        }
        CollectedType::Intersection(members) => {
            resolve_intersection_chain(members, file_path, mapping, ctx, state, depth)
        }
        CollectedType::Object(fields) => {
            // Inline object type in an intersection: `ComponentPropsWithoutRef<'button'> & { asChild?: boolean }`
            // Expand the object fields directly as own props.
            let mut chain = ResolvedChain::empty();
            for field in fields.iter().filter(|field| field.is_member()) {
                let prop_type = if state.keys_only {
                    PropType::Unknown
                } else {
                    resolve_collected_type(&field.collected_type, file_path, ctx, state, depth)
                };
                // The component's own defaults apply to an inline field as to a declared one (`props: IconProps &
                // { size?: 'S' | 'M' }` with `let { size = 'M' } = props`).
                let default_value = state
                    .param_default(mapping, &field.name)
                    .map(|code| DefaultValue { value: code.value.clone(), computed: code.computed });
                chain.props.push(ctx.share(ParsedProp::new(
                    field.name.clone(),
                    prop_type,
                    field.required,
                    default_value,
                    field.description.clone(),
                    field.tags.clone(),
                    None,
                    vec![],
                )));
            }
            chain
        }
        CollectedType::Union(members) => {
            // Delegate to the same discriminant-detection merge used for a
            // directly-aliased union (`type X = A | B`). A union doesn't stop being
            // discriminated just because it's wrapped in an intersection
            // (`type X = Base & (A | B)`, e.g. react-day-picker's real
            // `DayPickerProps`) or used as `Omit<A | B, K>`'s base — falling back to
            // a naive per-member merge here silently lost the discriminant and
            // collapsed each prop's type to whichever branch happened to be seen
            // last instead of a proper union across all branches.
            resolve_union_alias(members, file_path, mapping, ctx, state, depth)
        }
        // `SlotRecipeProps<"avatar">`'s branch, `Recipes["avatar"]["__type"]`: evaluated when the operands are known.
        CollectedType::Conditional { true_type, false_type, .. } => {
            let marked = super::substitute::mark_type_params(state, base);
            if let Some((reduced, reduced_file, scope)) =
                super::evaluate::reduce_declared(&marked, file_path, state.current_scope(), ctx, 0)
            {
                let site = state.enter_declared_in(&scope);
                let chain = resolve_base_as_chain(&reduced, &reduced_file, mapping, ctx, state, depth + 1);
                state.leave_declared_in(site);
                return chain;
            }
            let shared = shared_inline_keys(true_type, false_type, file_path, state.current_scope(), ctx);
            if !shared.is_empty() {
                let branches = [true_type.as_ref().clone(), false_type.as_ref().clone()];
                let mut chain = resolve_union_alias(&branches, file_path, mapping, ctx, state, depth + 1);
                chain.props.retain(|prop| shared.contains(&prop.name));
                chain.notable.retain(|prop| shared.contains(&prop.name));
                chain.inherited_by_name.retain(|name, _| shared.contains(name));
                chain.inheritance.clear();
                state.diagnostics.push(Diagnostic {
                    severity: DiagnosticSeverity::Info,
                    message: format!(
                        "Cannot decide conditional '{}' — listing only props present in both branches",
                        base.to_raw_string()
                    ),
                    file: Some(file_path.to_string()),
                    line: None,
                    column: None,
                    help: None,
                    code: DiagnosticCode::OpaqueType,
                    affects: Vec::new(),
                });
                return chain;
            }
            unusable_props_base(base, file_path, state)
        }
        CollectedType::IndexedAccess { .. } => {
            let marked = super::substitute::mark_type_params(state, base);
            if let Some((reduced, reduced_file, scope)) =
                super::evaluate::reduce_declared(&marked, file_path, state.current_scope(), ctx, 0)
            {
                let site = state.enter_declared_in(&scope);
                let chain = resolve_base_as_chain(&reduced, &reduced_file, mapping, ctx, state, depth + 1);
                state.leave_declared_in(site);
                return chain;
            }
            unusable_props_base(base, file_path, state)
        }
        CollectedType::Mapped { param, key_type, value_type, optional } => {
            let marked_key = super::substitute::mark_type_params(state, key_type);
            if let Some(keys) = super::evaluate::mapped_keys(&marked_key, file_path, state.current_scope(), ctx, 0) {
                return resolve_mapped_chain(param, &keys, value_type, *optional, file_path, ctx, state, depth);
            }
            // `{ [K in keyof ComponentPropsWithRef<"div">]: Wrap<ComponentPropsWithRef<"div">[K]> }` (Base UI): the
            // element's attributes, each in a wrapper this does not apply, so it is listed as the element's own.
            if let Some(element_props) = element_props_of(key_type) {
                state.diagnostics.push(Diagnostic {
                    severity: DiagnosticSeverity::Info,
                    message: format!(
                        "'{}' is a mapped type over an element's attributes: they are listed as the element's, without \
                         the wrapper its values apply",
                        base.to_raw_string()
                    ),
                    file: Some(file_path.to_string()),
                    line: None,
                    column: None,
                    help: None,
                    code: DiagnosticCode::OpaqueType,
                    affects: Vec::new(),
                });
                return resolve_base_as_chain(&element_props, file_path, mapping, ctx, state, depth + 1);
            }
            unusable_props_base(base, file_path, state)
        }
        // None of these can ever provide a props chain (a props type must be
        // object-like — an interface, intersection, union, or inline object).
        // Named explicitly, not via a wildcard, so a future CollectedType
        // variant forces a compile error here instead of silently falling
        // through to an empty, undiagnosed chain the way IndexedAccess and
        // Function once did.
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
        | CollectedType::BigIntLiteral(_)
        | CollectedType::Callable { .. }
        | CollectedType::StringLiteral(_)
        | CollectedType::NumberLiteral(_)
        | CollectedType::BoolLiteral(_)
        | CollectedType::Array(_)
        | CollectedType::Readonly(_)
        | CollectedType::Tuple(_)
        | CollectedType::TypeOf(_)
        | CollectedType::TemplateLiteral(_)
        | CollectedType::Function { .. }
        | CollectedType::KeyOf(_)
        | CollectedType::Raw(_) => unusable_props_base(base, file_path, state),
    }
}

fn unusable_props_base(base: &CollectedType, file_path: &Utf8Path, state: &mut ResolveState) -> ResolvedChain {
    state.diagnostics.push(Diagnostic {
        severity: DiagnosticSeverity::Warning,
        message: format!(
            "'{}' cannot be used as a component's props base in '{}' — expected an interface, \
             intersection, union, or inline object type",
            base.to_raw_string(),
            file_path
        ),
        file: Some(file_path.to_string()),
        line: None,
        column: None,
        help: Some("Check that this member of the props type resolves to an object-like shape.".into()),
        code: DiagnosticCode::OpaqueType,
        affects: Vec::new(),
    });
    // `composes` (react-docgen's own mechanism for "props come from this type,
    // named instead of flattened") records the raw expression we just diagnosed,
    // instead of vanishing with only a diagnostic to show for it.
    ResolvedChain::empty_with_compose(base.to_raw_string())
}

pub(super) fn react_props_without_ref_alias(args: &[CollectedType], file: &Utf8Path) -> Option<CollectedTypeAlias> {
    Some(CollectedTypeAlias::Omit {
        base: args.first()?.clone(),
        keys: CollectedType::StringLiteral("ref".into()),
        file_path: file.to_owned(),
    })
}

/// One prop per key of a mapped type: `{ [K in keyof Variant]?: ConditionalValue<Variant[K]> }` gives each of
/// `Variant`'s members the value type with `K` bound to its name. Without a `?`/`-?` modifier a key keeps its source
/// member's optionality, as TypeScript's homomorphic mapped types do, and its description.
#[allow(clippy::too_many_arguments)]
fn resolve_mapped_chain(
    param: &CompactString,
    keys: &[super::evaluate::Key],
    value_type: &CollectedType,
    optional: Option<bool>,
    file_path: &Utf8Path,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    let mut chain = ResolvedChain::empty();
    let generated = copies_a_generated_key_set(keys);
    // Only the keys an interface declares are its copies; a literal key beside them (`keyof Conditions | 'x'`) is not.
    for key in keys {
        // A `keyof` operand needs only the names (`ResolveState::keys_only`).
        let prop_type = if state.keys_only {
            PropType::Unknown
        } else {
            let bound =
                FxHashMap::from_iter([(param.as_str(), CollectedType::StringLiteral(key.name.as_str().into()))]);
            resolve_collected_type(
                &super::substitute::substitute_type(value_type, &bound),
                file_path,
                ctx,
                state,
                depth + 1,
            )
        };
        // A tag on the source member (`/** @default "md" */ size: …` in a recipe's variants) carries over.
        let default_value = key
            .tags
            .get("default")
            .or_else(|| key.tags.get("defaultValue"))
            .map(|value| DefaultValue { value: value.trim().to_owned(), computed: false });
        let mut prop = ParsedProp::new(
            key.name.clone(),
            prop_type,
            optional.map_or(key.required, |optional| !optional),
            default_value,
            key.description.clone(),
            key.tags.clone(),
            key.parent.clone(),
            key.parent.iter().cloned().collect(),
        );
        prop.copied_from_large_keys = generated && key.parent.is_some();
        chain.props.push(ctx.share(prop));
    }
    chain
}

/// Whether a mapped type over `keys` copies a generated set, by the nature of the key interface, never by its name
/// ([`generated_keys`](crate::types::options::generated_keys)): the keys of interfaces (`keyof Conditions`), past
/// `COLLAPSE_THRESHOLD`, that are generated themselves (past `LARGE_API_SOURCE`, or React's own) or a table: every
/// member required and of one declared type. A props interface of the same size is the component's API: its members
/// are optional or typed apart (a 40-member API copied with `{ [K in keyof Api]?: V }`), and a recipe's few variant
/// keys (`keyof ButtonVariant`) are below the threshold.
fn copies_a_generated_key_set(keys: &[super::evaluate::Key]) -> bool {
    use crate::types::options::{GeneratedKeys, generated_keys};
    let copied: Vec<&super::evaluate::Key> = keys.iter().filter(|key| key.parent.is_some()).collect();
    let Some(first) = copied.first() else { return false };
    let react = copied
        .iter()
        .filter_map(|key| key.parent.as_ref())
        .all(|parent| crate::origin::declaration_origin(&parent.file_name).is_ambient());
    match generated_keys(copied.len(), react) {
        GeneratedKeys::No => false,
        GeneratedKeys::Yes => true,
        GeneratedKeys::IfTable => {
            // `CollectedType` has no equality; its derived `Debug` text is its exact structure.
            let declared = |key: &super::evaluate::Key| key.value.as_ref().map(|value| format!("{value:?}"));
            let one_type = declared(first);
            one_type.is_some() && copied.iter().all(|key| key.required && declared(key) == one_type)
        }
    }
}

/// Resolve an intersection's members and merge them as TypeScript does (`ResolvedChain::intersect_member`). An HTML layer
/// lists none of its element's attributes but declares them all the same, so a prop another member declares also has the
/// attribute's type when React's own declarations are loaded.
fn resolve_intersection_chain(
    members: &[CollectedType],
    file_path: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    let mut chain = ResolvedChain::empty();
    // HTML layers merged so far whose element's declarations this run has.
    let mut layers: Vec<InheritedLayer> = Vec::new();
    for member in members {
        // Each member is its own branch: a type two members both reach (`Pick<P, K> & Omit<P, K>`, which is Ark's
        // `Optional`) is not circular, and the cycle set must hold only the members' ancestors, as for an extends entry.
        let mut branch = state.branch();
        let mut member = resolve_base_as_chain(member, file_path, mapping, ctx, &mut branch, depth);
        state.absorb(branch);
        if !layers.is_empty() && !state.keys_only {
            let listed: FxHashSet<&str> = chain.props.iter().map(|prop| prop.name.as_str()).collect();
            for prop in member.props.iter_mut().filter(|prop| !listed.contains(prop.name.as_str())) {
                for layer in &layers {
                    if let Some(attribute) = layer_attribute(layer, &prop.name, ctx, state, depth) {
                        *prop = ctx.share(super::intersect_declarations(&attribute, prop));
                    }
                }
            }
        }
        let new_layers: Vec<InheritedLayer> = member
            .inheritance
            .iter()
            .filter(|layer| layer.html_element.as_deref().is_some_and(|element| has_element(layer, element, ctx)))
            .cloned()
            .collect();
        if !new_layers.is_empty() && !state.keys_only {
            let own: FxHashSet<&str> = member.props.iter().map(|prop| prop.name.as_str()).collect();
            for prop in chain.props.iter_mut().filter(|prop| !own.contains(prop.name.as_str())) {
                for layer in &new_layers {
                    if let Some(attribute) = layer_attribute(layer, &prop.name, ctx, state, depth) {
                        *prop = ctx.share(super::intersect_declarations(prop, &attribute));
                    }
                }
            }
        }
        layers.extend(new_layers);
        chain.intersect_member(member);
    }
    chain
}

/// `ComponentProps<"div">`, when `key_type` is `keyof` it: the type the mapped type ranges over.
fn element_props_of(key_type: &CollectedType) -> Option<CollectedType> {
    match key_type {
        CollectedType::AtFile { inner, .. } => element_props_of(inner),
        CollectedType::KeyOf(target) => match target.as_ref() {
            CollectedType::AtFile { inner, .. } => element_props_of(&CollectedType::KeyOf(inner.clone())),
            CollectedType::Named { name, args } => {
                let bare = name.strip_prefix("React.").unwrap_or(name);
                let component_props =
                    matches!(bare, "ComponentProps" | "ComponentPropsWithRef" | "ComponentPropsWithoutRef");
                (component_props && args.len() == 1).then(|| target.as_ref().clone())
            }
            _ => None,
        },
        _ => None,
    }
}

fn has_element(layer: &InheritedLayer, element: &str, ctx: &ResolutionContext) -> bool {
    super::html::intrinsic_element(element, Utf8Path::new(&layer.file_name), ctx).is_some()
}

/// The declaration of attribute `name` an HTML layer's element has, unless the layer omits it: the run's one shared
/// allocation of it ([`ResolutionContext::share`]), so a component reading it again copies no type.
pub(super) fn layer_attribute(
    layer: &InheritedLayer,
    name: &str,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> Option<Arc<ParsedProp>> {
    if layer.omitted.iter().any(|omitted| omitted == name) {
        return None;
    }
    let element = layer.html_element.as_deref()?;
    let key = format!("{}\0{element}\0{name}", layer.file_name);
    ctx.attribute_reads.get_or_resolve(&key, depth, state, None, |state| {
        super::html::react_attribute(element, name, Utf8Path::new(&layer.file_name), ctx, state, depth)
            .map(|prop| ctx.share(prop))
    })
}

/// Resolve a `CollectedTypeAlias::Union` — detect discriminated union if possible.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_union_alias(
    members: &[CollectedType],
    file_path: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    use super::chain::find_discriminant_prop;

    // The layers and notable props the members inherit: the merged props type has them too (a union of props
    // interfaces that each extend React's attributes).
    let mut inherited = InheritedUnion::default();
    // Collect all member chains for named types (only Named can be discriminated), each resolved as written: with its
    // type arguments and in the file and scope an `AtFile` wrapper pins it to.
    let named_members: Vec<(&str, Vec<Arc<ParsedProp>>)> = members
        .iter()
        .filter_map(|m| {
            let CollectedType::Named { name, .. } =
                super::unwrap_at_file_site(m, file_path, DeclarationScope::module()).0
            else {
                return None;
            };
            let mut branch_state = state.branch();
            let chain = resolve_base_as_chain(m, file_path, mapping, ctx, &mut branch_state, depth);
            state.absorb(branch_state);
            inherited.add(&chain);
            Some((name.as_str(), chain.props))
        })
        .collect();

    if named_members.len() < 2 {
        // Not a discriminated union. The chain is every branch's chain merged as before, but a prop the branches type
        // differently is the union of those types, and one that some branch lacks or marks optional is optional.
        let mut chain = ResolvedChain::empty();
        let mut merged_props: BTreeMap<String, ParsedProp> = BTreeMap::new();
        let mut prop_types: BTreeMap<String, Vec<PropType>> = BTreeMap::new();
        let mut seen_count: BTreeMap<String, usize> = BTreeMap::new();
        let mut required_in_all: BTreeMap<String, bool> = BTreeMap::new();
        // A branch with no props (`undefined`, `never`) says nothing about presence.
        let mut variants: usize = 0;
        for member in members {
            let sub = resolve_base_as_chain(member, file_path, mapping, ctx, state, depth);
            if !sub.props.is_empty() {
                variants += 1;
                record_variant_props(
                    &sub.props,
                    &mut merged_props,
                    &mut prop_types,
                    &mut seen_count,
                    &mut required_in_all,
                );
            }
            chain.merge_parent(sub);
        }
        if variants > 1 {
            for prop in &mut chain.props {
                let Some(types) = prop_types.get(&prop.name) else { continue };
                let everywhere = seen_count.get(&prop.name).copied().unwrap_or(0) == variants;
                let required = everywhere && required_in_all.get(&prop.name).copied().unwrap_or(false);
                let prop_type = if types.len() > 1 { union_of(types.clone()) } else { prop.prop_type.clone() };
                if prop_type != prop.prop_type || required != prop.required {
                    let mut widened = ParsedProp::clone(prop);
                    widened.prop_type = prop_type;
                    widened.required = required;
                    *prop = Arc::new(widened);
                }
            }
        }
        return chain;
    }

    // Try to find a discriminant prop (a prop whose type is a distinct string literal across all members).
    let discriminant = find_discriminant_prop(&named_members);

    // Merge all props from all members. A prop's merged type is the union of every
    // distinct type it has across the members that declare it (deduped — two members
    // contributing the identical type must not produce a redundant single-member
    // union); a prop missing from at least one member becomes optional overall, even
    // if it was required in every member where it does appear, since the union type
    // doesn't guarantee its presence.
    let mut merged_props: BTreeMap<String, ParsedProp> = BTreeMap::new();
    let mut prop_types: BTreeMap<String, Vec<PropType>> = BTreeMap::new();
    let mut seen_count: BTreeMap<String, usize> = BTreeMap::new();
    let mut required_in_all: BTreeMap<String, bool> = BTreeMap::new();
    let mut total_variants: usize = 0;

    for (_, member_props) in &named_members {
        total_variants += 1;
        record_variant_props(member_props, &mut merged_props, &mut prop_types, &mut seen_count, &mut required_in_all);
    }

    // Also merge non-Named members (inline objects, intersections, nested unions, etc.)
    // that were excluded from the discriminant analysis above.
    for member in members {
        if !matches!(
            super::unwrap_at_file_site(member, file_path, DeclarationScope::module()).0,
            CollectedType::Named { .. }
        ) {
            let sub_chain = resolve_base_as_chain(member, file_path, mapping, ctx, state, depth);
            inherited.add(&sub_chain);
            total_variants += 1;
            record_variant_props(
                &sub_chain.props,
                &mut merged_props,
                &mut prop_types,
                &mut seen_count,
                &mut required_in_all,
            );
        }
    }

    for (name, mut types) in prop_types {
        let prop_type = match types.len() {
            0 | 1 => match types.pop() {
                Some(t) => t,
                None => continue,
            },
            _ => union_of(types),
        };

        if let Some(entry) = merged_props.get_mut(&name) {
            entry.prop_type = prop_type;
            let present_everywhere = seen_count.get(&name).copied().unwrap_or(0) == total_variants;
            let required_everywhere = required_in_all.get(&name).copied().unwrap_or(false);
            entry.required = present_everywhere && required_everywhere;
        }
    }

    // If we found a discriminant, merge its type as a union of all its literal values.
    if let Some(ref disc_name) = discriminant {
        let disc_literals: Vec<PropType> = named_members
            .iter()
            .filter_map(|(_, props)| props.iter().find(|p| &p.name == disc_name).map(|p| p.prop_type.clone()))
            .collect();

        if let Some(disc_prop) = merged_props.get_mut(disc_name) {
            disc_prop.prop_type = union_of(disc_literals);
        }
    }

    // Emit discriminated union diagnostic if applicable.
    if discriminant.is_some() {
        state.diagnostics.push(Diagnostic {
            severity: DiagnosticSeverity::Info,
            message: format!(
                "Discriminated union detected with discriminant prop '{}'",
                discriminant.as_deref().unwrap_or("")
            ),
            file: Some(file_path.to_string()),
            line: None,
            column: None,
            help: None,
            code: DiagnosticCode::DiscriminatedUnion,
            affects: Vec::new(),
        });
    }

    ResolvedChain {
        props: merged_props.into_values().map(Arc::new).collect(),
        inheritance: inherited.layers,
        notable: inherited.notable,
        discriminant_prop: discriminant,
        ..ResolvedChain::empty()
    }
}

/// What the members of a union inherit, merged: a layer the members share is listed once, and an attribute is omitted
/// only when every member that has the layer omits it, since a union has the attributes of any member.
#[derive(Default)]
struct InheritedUnion {
    layers: Vec<InheritedLayer>,
    notable: Vec<Arc<ParsedProp>>,
}

impl InheritedUnion {
    fn add(&mut self, chain: &ResolvedChain) {
        for layer in &chain.inheritance {
            let same = |kept: &InheritedLayer| {
                kept.type_name == layer.type_name
                    && kept.file_name == layer.file_name
                    && kept.html_element == layer.html_element
            };
            match self.layers.iter_mut().find(|kept| same(kept)) {
                Some(kept) => {
                    kept.omitted.retain(|name| layer.omitted.contains(name));
                    // A branch that omits a prop leaves it out of its own view only: another branch still has it.
                    for name in &layer.members {
                        if !kept.members.contains(name) {
                            kept.members.push(name.clone());
                            kept.total_props += 1;
                        }
                    }
                }
                None => self.layers.push(layer.clone()),
            }
        }
        for prop in &chain.notable {
            if !self.notable.iter().any(|kept| kept.name == prop.name) {
                self.notable.push(prop.clone());
            }
        }
    }
}

/// Record one union member's props into the shared merge accumulators: the
/// first-seen `ParsedProp` (for name/description/parent/etc.), the set of
/// distinct types contributed for each prop name, how many members declared
/// it, and whether every member that declared it marked it required.
fn record_variant_props(
    props: &[Arc<ParsedProp>],
    merged_props: &mut BTreeMap<String, ParsedProp>,
    prop_types: &mut BTreeMap<String, Vec<PropType>>,
    seen_count: &mut BTreeMap<String, usize>,
    required_in_all: &mut BTreeMap<String, bool>,
) {
    for prop in props {
        merged_props.entry(prop.name.clone()).or_insert_with(|| ParsedProp::clone(prop));

        let types = prop_types.entry(prop.name.clone()).or_default();
        if !types.contains(&prop.prop_type) {
            types.push(prop.prop_type.clone());
        }

        *seen_count.entry(prop.name.clone()).or_insert(0) += 1;

        required_in_all
            .entry(prop.name.clone())
            .and_modify(|required| *required = *required && prop.required)
            .or_insert(prop.required);
    }
}

/// Resolve a `CollectedTypeAlias` to a `PropType` (at the type level, not chain level).
///
/// Members reference relative to `alias.file_path()` — the alias's OWN declaring
/// file — never the caller's `consuming_file`. A `type Combined = A | B` alias
/// imported cross-file still has `A`/`B` as same-file siblings of `Combined`
/// wherever it was actually declared, not siblings of whatever file imported it.
pub(super) fn resolve_type_alias_type(
    alias: &CollectedTypeAlias,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> PropType {
    let file_path = alias.file_path();
    match alias {
        CollectedTypeAlias::LiteralUnion { members, .. } => {
            PropType::LiteralUnion { members: members.clone(), has_default: false }
        }
        CollectedTypeAlias::Passthrough { target, .. } => {
            resolve_collected_type(target, file_path, ctx, state, depth + 1)
        }
        CollectedTypeAlias::Union { members, .. } => {
            union_of(members.iter().map(|m| resolve_collected_type(m, file_path, ctx, state, depth + 1)))
        }
        CollectedTypeAlias::Intersection { members, .. } => {
            super::primitives::resolve_intersection(members, file_path, ctx, state, depth)
        }
        // The utility the alias wraps, rebuilt as the reference the author wrote, so `type S = Partial<Record<K, V>>`
        // reaches the output as `Partial<Record<K, V>>` exactly as the same text written in a prop does. Forwarding
        // to the base dropped the wrapper: every key came out required, `Omit` kept the omitted key.
        CollectedTypeAlias::Partial { base, .. } => utility_reference("Partial", [base], file_path, ctx, state, depth),
        CollectedTypeAlias::Required { base, .. } => {
            utility_reference("Required", [base], file_path, ctx, state, depth)
        }
        CollectedTypeAlias::Omit { base, keys, .. } => {
            utility_reference("Omit", [base, keys], file_path, ctx, state, depth)
        }
        CollectedTypeAlias::Pick { base, keys, .. } => {
            utility_reference("Pick", [base, keys], file_path, ctx, state, depth)
        }
    }
}

/// `name<args>` resolved as a type written in `file_path`, the way a prop's own `Partial<…>` is.
fn utility_reference<'a>(
    name: &str,
    args: impl IntoIterator<Item = &'a CollectedType>,
    file_path: &Utf8Path,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> PropType {
    let reference = CollectedType::Named { name: name.into(), args: args.into_iter().cloned().collect() };
    resolve_collected_type(&reference, file_path, ctx, state, depth + 1)
}

/// The key set a `Pick`/`Omit` key expression denotes, or a warning and `None` when it can't be known statically.
#[allow(clippy::too_many_arguments)]
fn resolve_key_set_or_warn(
    utility: &str,
    keys: &CollectedType,
    file: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> Option<Vec<String>> {
    let resolved = resolve_key_set(keys, file, mapping, ctx, state, depth);
    if resolved.is_none() {
        let what = if utility == "Omit" { "nothing is omitted" } else { "no props are picked" };
        state.diagnostics.push(
            Diagnostic::new(
                DiagnosticSeverity::Warning,
                DiagnosticCode::OpaqueType,
                format!("Cannot determine the keys of {utility}<…, {}> in '{file}', so {what}", keys.to_raw_string()),
            )
            .with_file(file.to_string()),
        );
    }
    resolved
}

/// The name and file of the interface `target` references, through `AtFile`.
fn react_interface_target<'a>(target: &'a CollectedType, file: &'a Utf8Path) -> Option<(&'a str, &'a Utf8Path)> {
    match target {
        CollectedType::AtFile { file, inner, .. } => react_interface_target(inner, file),
        CollectedType::Named { name, .. } => Some((name.as_str(), file)),
        _ => None,
    }
}

/// Literals, unions, `keyof X`, a key alias (`type Keys = "a" | "b"`), `Exclude`/`Extract` of key sets, and an
/// argument substituted from another file. `None` for anything else, which only the checker could evaluate.
fn resolve_key_set(
    keys: &CollectedType,
    file: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> Option<Vec<String>> {
    if super::past_max_depth(state, depth) {
        return None;
    }
    match keys {
        CollectedType::StringLiteral(s) => Some(vec![s.to_string()]),
        CollectedType::NumberLiteral(n) => Some(vec![n.to_string()]),
        CollectedType::Never => Some(vec![]),
        CollectedType::Union(members) => {
            let mut all = Vec::new();
            for member in members {
                all.extend(resolve_key_set(member, file, mapping, ctx, state, depth + 1)?);
            }
            Some(all)
        }
        CollectedType::AtFile { file, scope, inner } => {
            let site = state.enter_declared_in(scope);
            let keys = resolve_key_set(inner, file, mapping, ctx, state, depth + 1);
            state.leave_declared_in(site);
            keys
        }
        // `keyof React.HTMLAttributes<T>`: the names React declares on it, which a props walk does not list (the HTML
        // layer holds them).
        CollectedType::KeyOf(target)
            if react_interface_target(target, file).is_some_and(|(name, at)| {
                super::may_be_react_builtin(name, at, state.current_scope(), ctx)
                    && super::evaluate::is_react_interface(name, at, ctx)
            }) =>
        {
            let (name, at) = react_interface_target(target, file)?;
            super::evaluate::react_interface_keys(name, at, ctx)
        }
        CollectedType::KeyOf(target) => {
            // A fresh cycle set: reading a type's keys is a separate question from the props walk that called it, which
            // has usually just visited the same type (`Omit<Base, keyof Base>` resolves `Base` first). Sharing the set
            // made `keyof Base` look circular and come back empty. Depth still bounds the recursion. Only the names are
            // read, so members' types are not resolved (`keys_only`).
            let mut branch_state = ResolveState {
                expand_all: state.expand_all || ctx.can_collapse(),
                keys_only: true,
                ..state.detached()
            };
            let chain = resolve_base_as_chain(target, file, mapping, ctx, &mut branch_state, depth + 1);
            state.absorb_detached(branch_state);
            Some(chain.props.iter().map(|p| p.name.clone()).collect())
        }
        CollectedType::Named { name, args } if (name == "Exclude" || name == "Extract") && args.len() == 2 => {
            let from = resolve_key_set(&args[0], file, mapping, ctx, state, depth + 1)?;
            let by: FxHashSet<String> =
                resolve_key_set(&args[1], file, mapping, ctx, state, depth + 1)?.into_iter().collect();
            let keep_members = name == "Extract";
            Some(from.into_iter().filter(|k| by.contains(k) == keep_members).collect())
        }
        // An unfilled type parameter (`Omit<T, "style" | PropsToOmit>` with no argument for `PropsToOmit`) contributes
        // no keys; its default is unknown to the extractor and is almost always `never`.
        CollectedType::Named { name, args } if args.is_empty() && state.has_type_param(name) => Some(vec![]),
        CollectedType::Named { name, args } => {
            let (canonical_file, _, declared) = super::precedence::find_declaration(name, file, ctx, state);
            let Some(super::precedence::Declared::TypeAlias { matched_key, alias }) = declared else {
                return None;
            };
            let alias = *alias;
            let caller_scope = state.current_scope().clone();
            let marked = super::substitute::mark_args(ctx, state, file, args);
            let alias = super::substitute::apply_generic_args(
                alias,
                (&canonical_file, &matched_key),
                &marked,
                file,
                &caller_scope,
                ctx,
                &mut state.diagnostics,
            );
            // The alias's body is read under no type parameters: the ones the arguments leave unfilled are marked in it.
            let writer = state.enter_scope(TypeScope::default());
            let site = super::precedence::enter_alias_site(ctx, state, &canonical_file, &matched_key);
            let keys = match &alias {
                CollectedTypeAlias::LiteralUnion { members, .. } => Some(members.clone()),
                CollectedTypeAlias::Union { members, file_path } => {
                    let union = CollectedType::Union(members.clone());
                    resolve_key_set(&union, file_path, mapping, ctx, state, depth + 1)
                }
                CollectedTypeAlias::Passthrough { target, file_path } => {
                    resolve_key_set(target, file_path, mapping, ctx, state, depth + 1)
                }
                _ => None,
            };
            state.leave_declared_in(site);
            state.leave_scope(writer);
            keys
        }
        _ => None,
    }
}
