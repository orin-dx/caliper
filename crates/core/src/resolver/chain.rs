//! Props chain resolution — the recursive core of prop resolution.

use std::sync::Arc;

use camino::Utf8Path;
use compact_str::CompactString;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::known::{KnownPatternResult, push_known_opaque_diagnostic};
use crate::react_types;
use crate::types::*;

use super::alias::resolve_type_alias_chain;
use super::collected::resolve_collected_type;
use super::extends::resolve_extends_ref;
use super::react::resolve_react_types_file;
use super::{ResolutionContext, ResolvedChain};

/// A declaration's props chain, unless it evaluated to nothing (no props, no inherited layer, and something left
/// unevaluated: cva's `VariantProps` is `Omit<OmitUndefined<Parameters<…>[0]>, …>`) and a known shortcut covers the
/// name, which then stands in (precedence). Arguments are resolved only when the expansion came to nothing. An
/// `attempt` that is kept is merged into `state`; a replaced one is dropped with its diagnostics.
#[allow(clippy::too_many_arguments)]
fn known_fallback(
    chain: ResolvedChain,
    attempt: ResolveState,
    type_name: &str,
    type_args: &[CollectedType],
    consuming_file: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    if evaluated_to_nothing(&chain, &attempt) {
        let bare = type_name.strip_prefix("React.").unwrap_or(type_name);
        let resolved_args: Vec<PropType> =
            type_args.iter().map(|a| resolve_collected_type(a, consuming_file, ctx, state, depth + 1)).collect();
        let (arg_file, arg_scope) = super::first_arg_site(type_args, consuming_file, state.current_scope());
        let enum_key = |name: &str| ctx.enum_key_for_in(name, arg_file, arg_scope);
        if let Some(result) = crate::known::resolve_known(bare, &resolved_args, &ctx.global, &enum_key) {
            return known_chain(result, type_name, consuming_file, mapping, ctx, state, depth);
        }
    }
    state.absorb(attempt);
    chain
}

fn evaluated_to_nothing(chain: &ResolvedChain, attempt: &ResolveState) -> bool {
    chain.props.is_empty()
        && chain.inheritance.is_empty()
        && (!chain.composes.is_empty() || !attempt.diagnostics.is_empty() || !attempt.shared_diagnostics.is_empty())
}

/// The props chain a known shortcut gives `type_name`.
#[allow(clippy::too_many_arguments)]
fn known_chain(
    result: KnownPatternResult,
    type_name: &str,
    consuming_file: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    match result {
        KnownPatternResult::Props(props) => {
            ResolvedChain { props: props.into_iter().map(Arc::new).collect(), ..ResolvedChain::empty() }
        }
        KnownPatternResult::Type(PropType::HtmlAttributes { element, omitted }) => {
            let layer = InheritedLayer {
                type_name: type_name.to_owned(),
                file_name: resolve_react_types_file(consuming_file, ctx),
                omitted,
                html_element: Some(element),
                total_props: 0,
                members: vec![],
                used: Vec::new(),
            };
            ResolvedChain { inheritance: vec![layer], ..ResolvedChain::empty() }
        }
        // A union of tags: a layer for each distinct element.
        KnownPatternResult::Type(PropType::Union(members))
            if !members.is_empty() && members.iter().all(|m| matches!(m, PropType::HtmlAttributes { .. })) =>
        {
            let mut inheritance: Vec<InheritedLayer> = Vec::new();
            for member in members {
                let PropType::HtmlAttributes { element, omitted } = member else { continue };
                if inheritance.iter().any(|layer| layer.html_element.as_deref() == Some(element.as_str())) {
                    continue;
                }
                inheritance.push(InheritedLayer {
                    type_name: type_name.to_owned(),
                    file_name: resolve_react_types_file(consuming_file, ctx),
                    omitted,
                    html_element: Some(element),
                    total_props: 0,
                    members: vec![],
                    used: Vec::new(),
                });
            }
            ResolvedChain { inheritance, ..ResolvedChain::empty() }
        }
        KnownPatternResult::Type(pt) => {
            if let PropType::Opaque(detail) = &pt {
                let bare = type_name.strip_prefix("React.").unwrap_or(type_name);
                push_known_opaque_diagnostic(&mut state.diagnostics, detail.reason(), bare, consuming_file);
            }
            ResolvedChain::empty_with_compose(pt.raw_string())
        }
        KnownPatternResult::Alias { name } => {
            resolve_props_chain(&name, &[], consuming_file, mapping, ctx, state, depth + 1)
        }
    }
}

/// Resolve a named type to a chain of props.
/// This is the recursive core — handles interfaces, aliases, known patterns, etc.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_props_chain(
    type_name: &str,
    type_args: &[CollectedType],
    consuming_file: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    if super::past_max_depth(state, depth) {
        let diag = super::max_depth_diagnostic(&format!("type '{}'", type_name), consuming_file);
        return ResolvedChain::give_up(type_name.to_owned(), Some(diag), state);
    }
    // The alias the extractor writes for an inline props type is the component's own, wherever it is declared.
    if ctx.thin_at(consuming_file)
        && !is_synthesized_alias(type_name)
        && let Some(form) = super::thin::reference_form(type_name, type_args, consuming_file, true, ctx, state)
    {
        let written = CollectedType::Named { name: unmarked(type_name).into(), args: type_args.to_vec() };
        return super::thin::decline_chain(form, written.to_raw_string(), consuming_file, state);
    }

    if type_args.is_empty() && state.has_type_param(type_name) {
        return ResolvedChain::empty_with_compose(unmarked(type_name).to_owned());
    }

    // Cycle detection — scoped by file so same type name in different files is OK.
    // Must include type_args: distinct instantiations of the same generic alias
    // (e.g. `Partial<RowHeights>` vs `Partial<ColumnWidths>` in the same interface's
    // extends list) are not the same visit and must not collide on the bare name alone. The arguments are keyed by
    // structure: their display form abbreviates object types to `{ ... }`, so distinct instantiations collided.
    // A name read in a function body, block or `switch` case may mean a declaration of that scope and, from another
    // scope, a module-level one (`interface Props extends Outer` over `type Outer = Props`): they are not one visit.
    let site = state.declared_in.as_deref().and_then(DeclarationScope::local_key_suffix).unwrap_or_default();
    let visit_key: CompactString = format!("{}:{}<{:?}>{site}", consuming_file, type_name, type_args).into();
    if !state.visit(visit_key) {
        return ResolvedChain::give_up(
            type_name.to_owned(),
            Some(Diagnostic {
                severity: DiagnosticSeverity::Info,
                message: format!(
                    "Circular type reference detected resolving '{}' in '{}' — stopping here to avoid infinite recursion",
                    type_name, consuming_file
                ),
                file: Some(consuming_file.to_string()),
                line: None,
                column: None,
                help: Some("This type (directly or indirectly) extends or references itself.".into()),
                code: DiagnosticCode::CircularReference,
                affects: Vec::new(),
            }),
            state,
        );
    }

    // Strip "React." namespace prefix before all builtin/utility checks.
    let type_name_bare = type_name.strip_prefix("React.").unwrap_or(type_name);
    if type_name_bare == "PropsWithoutRef"
        && super::may_be_react_builtin(type_name, consuming_file, state.current_scope(), ctx)
        && let Some(alias) = super::alias::react_props_without_ref_alias(type_args, consuming_file)
    {
        return resolve_type_alias_chain(&alias, consuming_file, mapping, ctx, state, depth);
    }

    // ── Step 0.5: Inline utility type in extends position ─────────────────────
    // `extends Pick<T, K>` (and Omit, Partial, Required, Readonly) resolves through the same alias logic as
    // `type X = Pick<T, K>`, on the structured arguments, instead of the step-1 silent no-op.
    // A project's own `Partial` or `Required`, or one imported from a package, is that declaration (step 2), not
    // TypeScript's global.
    let ts_lib = super::may_be_ts_lib_type(type_name, consuming_file, state.current_scope(), ctx);
    if ts_lib && type_name_bare == "Extract" && type_args.len() == 2 {
        if let Some(selected) = super::evaluate::extracted_object_members(
            &type_args[0],
            &type_args[1],
            consuming_file,
            state.current_scope(),
            ctx,
        ) {
            let members = selected
                .into_iter()
                .map(|(inner, file, scope)| CollectedType::AtFile { file, scope, inner: Box::new(inner) })
                .collect();
            return resolve_type_alias_chain(
                &CollectedTypeAlias::Union { members, file_path: consuming_file.to_owned() },
                consuming_file,
                mapping,
                ctx,
                state,
                depth,
            );
        }
        if matches!(&type_args[1], CollectedType::Object(_)) {
            state.diagnostics.push(Diagnostic {
                severity: DiagnosticSeverity::Info,
                message: format!("Cannot determine the object members selected by '{type_name}' in '{consuming_file}'"),
                file: Some(consuming_file.to_string()),
                line: None,
                column: None,
                help: None,
                code: DiagnosticCode::OpaqueType,
                affects: Vec::new(),
            });
        }
    }
    if super::may_be_utility(type_name, consuming_file, state.current_scope(), ctx)
        && let Some(alias) = super::substitute::synthesize_utility_alias(type_name_bare, type_args, consuming_file)
    {
        return resolve_type_alias_chain(&alias, consuming_file, mapping, ctx, state, depth);
    }

    // ── Step 0.6: React's `ComponentProps<typeof Button>` is `Button`'s props ─
    // `typeof` names a value, the component, so this finds the component instead of a type called `Button`, exactly as
    // the same reference does in an `extends` clause.
    if let Some(first) = type_args.first()
        && let (CollectedType::TypeOf(component), arg_file, _) =
            super::unwrap_at_file_site(first, consuming_file, DeclarationScope::module())
    {
        let component_props =
            matches!(type_name_bare, "ComponentProps" | "ComponentPropsWithoutRef" | "ComponentPropsWithRef");
        if component_props && super::may_be_react_builtin(type_name, consuming_file, state.current_scope(), ctx) {
            return super::extends::component_props_of(component, arg_file, mapping, ctx, state, depth);
        }
    }

    // ── Step 1: TypeScript built-in utility types the steps above did not apply ──
    // `NonNullable<P>` has the props of `P`'s members other than `null` and `undefined`. The others cannot be evaluated
    // here, and are named as what the props come from.
    if ts_lib && super::is_ts_utility_type(type_name_bare) {
        if let Some(base) =
            super::named::without_nullish(type_name, type_args, consuming_file, state.current_scope(), ctx)
            && !matches!(base, CollectedType::Never)
        {
            return super::alias::resolve_base_as_chain(&base, consuming_file, mapping, ctx, state, depth);
        }
        let written = CollectedType::Named { name: type_name.into(), args: type_args.to_vec() }.to_raw_string();
        state.diagnostics.push(Diagnostic {
            severity: DiagnosticSeverity::Warning,
            message: format!("Cannot evaluate the props of '{written}' in '{consuming_file}'"),
            file: Some(consuming_file.to_string()),
            line: None,
            column: None,
            help: Some("Declare the props as an interface or object type.".into()),
            code: DiagnosticCode::OpaqueType,
            affects: Vec::new(),
        });
        return ResolvedChain::empty_with_compose(written);
    }

    // ── Step 2: Try the project's own source before a known-pattern shortcut ─
    // See `resolver::precedence` — the shared, single-source-of-truth order
    // `named.rs` already used correctly; this path used to reimplement the
    // sequence independently and check known patterns first, silently
    // replacing project-defined types (e.g. a project's own `interface
    // SxProps`) with the hardcoded library shortcut. Fixed: P0-1.
    let (canonical_file, canonical_name, matched) = super::precedence::resolve_source_defined_or_known(
        type_name_bare,
        type_args,
        consuming_file,
        ctx,
        state,
        |state| type_args.iter().map(|a| resolve_collected_type(a, consuming_file, ctx, state, depth + 1)).collect(),
    );

    match matched {
        Some(super::precedence::SourceOrKnownMatch::TypeAlias { matched_key, alias }) => {
            // As for interfaces and for aliases in a prop position: parameters left unfilled by the call site are
            // placeholders in the body, not unresolvable types.
            let caller_scope = state.current_scope().clone();
            let marked = super::substitute::mark_args(ctx, state, consuming_file, type_args);
            let alias = super::substitute::apply_generic_args(
                alias,
                (&canonical_file, &matched_key),
                &marked,
                consuming_file,
                &caller_scope,
                ctx,
                &mut state.diagnostics,
            );
            if let CollectedTypeAlias::Passthrough { target: CollectedType::Object(fields), file_path } = &alias
                && ctx.collapses(
                    file_path,
                    &canonical_name,
                    fields.iter().map(|field| field.name.as_str()),
                    depth,
                    state,
                )
            {
                let notable: Vec<_> = fields
                    .iter()
                    .filter(|field| {
                        field.is_member() && (is_notable(&field.name) || state.body_reads(mapping, &field.name))
                    })
                    .map(|f| (f.name.as_str(), f.collected_type.clone(), f.required, f.description.as_str()))
                    .collect();
                return collapsed_source(
                    &canonical_name,
                    file_path,
                    fields.iter().map(|field| field.name.clone()).collect(),
                    notable,
                    ctx,
                    state,
                    depth,
                );
            }
            let mut attempt = state.branch();
            drop(super::precedence::enter_alias_site(ctx, &mut attempt, &canonical_file, &matched_key));
            // A declared alias is read under no type parameters; the alias the extractor synthesizes for an inline props
            // type is the component's own, and keeps the component's.
            if !is_synthesized_alias(type_name) {
                attempt.bind_scope(TypeScope::default());
            }
            let chain = resolve_type_alias_chain(&alias, consuming_file, mapping, ctx, &mut attempt, depth);
            return known_fallback(chain, attempt, type_name, type_args, consuming_file, mapping, ctx, state, depth);
        }
        Some(super::precedence::SourceOrKnownMatch::Interface(iface)) => {
            let mut attempt = state.branch();
            let chain = resolve_interface_chain(iface, type_args, consuming_file, mapping, ctx, &mut attempt, depth);
            return known_fallback(chain, attempt, type_name, type_args, consuming_file, mapping, ctx, state, depth);
        }
        Some(super::precedence::SourceOrKnownMatch::Known(result)) => {
            return known_chain(result, type_name, consuming_file, mapping, ctx, state, depth);
        }
        None => {}
    }

    // ── Step 2.4: React's attribute interfaces that name no element ──────────
    // `AriaAttributes` and `RefAttributes<T>` are props, read from React's own declaration under the mode: `full` lists
    // them, `curated` keeps the notable ones, `none` leaves them out. `HTMLProps<T>` is the element's HTML layer below.
    if react_types::is_attribute_builtin(type_name_bare)
        && super::may_be_react_builtin(type_name, consuming_file, state.current_scope(), ctx)
    {
        let mut chain = ResolvedChain::empty_with_compose(type_name.to_owned());
        let attributes = |full: bool, state: &mut ResolveState| {
            super::html::builtin_attributes(type_name_bare, type_args, full, consuming_file, ctx, state, depth)
        };
        match ctx.builtin_attribute_listing() {
            None => {}
            Some(true) => chain.props = attributes(true, state),
            Some(false) => chain.notable = attributes(false, state),
        }
        return chain;
    }

    // ── Step 2.5: React builtin check (after source and known patterns) ──────
    // Terminal React types (ReactNode, Ref, FC, etc.) that survived both are not
    // prop providers — add to composes and stop.
    // A builtin name bound elsewhere reaches here only when that binding didn't resolve (a re-export of React's type, a
    // package not installed); React's meaning is then a reported guess.
    let element_props = type_name_bare == "HTMLProps"
        && super::may_be_react_builtin(type_name, consuming_file, state.current_scope(), ctx);
    if react_types::is_react_builtin(type_name_bare, &ctx.extra_builtins) && !element_props {
        if !ctx.extra_builtins.contains(type_name_bare)
            && !super::may_be_react_builtin(type_name, consuming_file, state.current_scope(), ctx)
        {
            state.diagnostics.push(super::builtin_fallback_diagnostic(type_name, consuming_file, ctx));
        }
        return ResolvedChain::empty_with_compose(type_name.to_owned());
    }

    // HTML attribute interfaces (`InputHTMLAttributes`, ...) are terminal in curated mode, like the builtins above: the
    // element's notable attributes come from the inheritance layer, not from expanding the interface.
    if react_types::html_element_for(type_name_bare).is_some()
        || super::declared_by_react(type_name, &canonical_name, consuming_file, state.current_scope(), ctx)
    {
        // The element's attributes are still the props' (`Omit<HTMLAttributes<HTMLDivElement>, "title">`), so the
        // layer records them for the mode to list; `Omit` and `Pick` narrow it.
        let element = type_args
            .first()
            .and_then(react_types::html_element_from_collected)
            .or_else(|| react_types::html_element_for(type_name_bare))
            .or_else(|| react_types::html_element_from_args(type_args));
        let mut chain = ResolvedChain::empty_with_compose(type_name.to_owned());
        // `HTMLProps<T>` is `AllHTMLAttributes<T>` and `ClassAttributes<T>`: more than the element's own attributes, so
        // `full` reads it whole, as the interface chain does for `extends HTMLProps<T>`, and the layer has nothing to add.
        let all_props = if element_props && ctx.builtin_attribute_listing() == Some(true) {
            super::html::builtin_attributes(type_name_bare, type_args, true, consuming_file, ctx, state, depth)
        } else {
            Vec::new()
        };
        if let Some(element) = element {
            chain.inheritance.push(InheritedLayer {
                type_name: type_name.to_owned(),
                file_name: resolve_react_types_file(consuming_file, ctx),
                omitted: vec![],
                html_element: Some(element.to_owned()),
                total_props: u32::try_from(all_props.len()).unwrap_or(u32::MAX),
                members: vec![],
                used: Vec::new(),
            });
        }
        chain.props = all_props;
        return chain;
    }

    // ── Step 6: Unresolvable ──────────────────────────────────────────────────
    // Import resolution may have redirected `type_name` to a different name/file
    // (re-exports, barrel files) — surface that resolved location when it differs,
    // since "Cannot resolve X in file A" is confusing if X actually lives in file B.
    let display_name = strip_local_key(type_name);
    let location_note = super::unresolved_location_note(display_name, consuming_file, &canonical_file, &canonical_name);
    state.diagnostics.push(Diagnostic {
        severity: DiagnosticSeverity::Warning,
        message: format!("Cannot resolve type '{}' in '{}'{}", display_name, consuming_file, location_note),
        file: Some(consuming_file.to_string()),
        line: None,
        column: None,
        help: Some(super::unresolved_type_help(
            display_name,
            consuming_file,
            ctx,
            "Type may be in an unresolvable cross-package location. Check that the package is installed.",
        )),
        code: DiagnosticCode::UnresolvableImport,
        affects: Vec::new(),
    });
    ResolvedChain::empty_with_compose(display_name.to_owned())
}

/// Whether a collapsed source keeps `name` as a notable prop: the element-independent curated attributes. A member
/// the component's body reads is kept too (`ResolveState::body_reads`).
fn is_notable(name: &str) -> bool {
    react_types::notable_html_attrs("").contains(&name)
}

/// A source recorded as a layer instead of expanded (collapse): `total` is how many props it declares; only `notable`
/// fields are resolved.
#[allow(clippy::too_many_arguments)]
fn collapsed_source(
    type_name: &str,
    file: &Utf8Path,
    members: Vec<String>,
    notable: Vec<(&str, CollectedType, bool, &str)>,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    let parent = PropParent { name: type_name.to_owned(), file_name: file.to_string() };
    let notable = notable
        .into_iter()
        .map(|(name, ty, required, description)| {
            let prop_type = resolve_collected_type(&ty, file, ctx, state, depth);
            let (parents, parent) = (vec![parent.clone()], Some(parent.clone()));
            let tags = Default::default();
            ctx.share(ParsedProp::new(
                name.to_owned(),
                prop_type,
                required,
                None,
                description.to_owned(),
                tags,
                parent,
                parents,
            ))
        })
        .collect();
    let layer = InheritedLayer {
        type_name: type_name.to_owned(),
        file_name: file.to_string(),
        omitted: vec![],
        html_element: None,
        total_props: u32::try_from(members.len()).unwrap_or(u32::MAX),
        members,
        used: Vec::new(),
    };
    ResolvedChain { inheritance: vec![layer], notable, ..ResolvedChain::empty() }
}

/// Resolve an interface to a chain of props. `type_args` are the call site's arguments for the interface's declared type
/// parameters (`Box<string>` for `interface Box<T>`); they replace the parameters in its members and in its own extends
/// clause.
///
/// A non-generic interface's chain is resolved once per run and shared by every component whose state would resolve it
/// the same way (`resolver::memo`).
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_interface_chain(
    iface: &CollectedInterface,
    type_args: &[CollectedType],
    consuming_file: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    let generic = !type_args.is_empty()
        || ctx.named_types.lookup_interface_type_params_for(iface).is_some_and(|params| !params.is_empty());
    if generic {
        return resolve_interface_chain_uncached(iface, type_args, consuming_file, mapping, ctx, state, depth);
    }
    ctx.interface_chains.get_or_resolve(&iface.scoped_key, depth, state, Some(mapping), |state| {
        resolve_interface_chain_uncached(iface, type_args, consuming_file, mapping, ctx, state, depth)
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_interface_chain_uncached(
    iface: &CollectedInterface,
    type_args: &[CollectedType],
    consuming_file: &Utf8Path,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    // The arguments mean what they meant where they were written (`mark_args`); the members are read under the interface's
    // own parameters that no argument or default replaces (`interface Foo<TData>`): expected, unexpandable
    // placeholders wherever the body names them, not unresolvable types, and they shadow the module's names.
    let marked = super::substitute::mark_args(ctx, state, consuming_file, type_args);
    let caller_scope = state.declared_in.as_deref().cloned().unwrap_or_default();
    let caller = state.enter_scope(TypeScope::default());
    let caller_site = state.enter_declared_in(&iface.scope);
    let chain = resolve_interface_members(iface, &marked, consuming_file, &caller_scope, mapping, ctx, state, depth);
    state.leave_declared_in(caller_site);
    state.leave_scope(caller);
    chain
}

#[allow(clippy::too_many_arguments)]
fn resolve_interface_members(
    iface: &CollectedInterface,
    type_args: &[CollectedType],
    consuming_file: &Utf8Path,
    consuming_scope: &DeclarationScope,
    mapping: &ComponentMapping,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> ResolvedChain {
    let mut chain = ResolvedChain::empty();

    // Supplied arguments replace the parameters, and an omitted one takes its default; a parameter with neither stays
    // a placeholder.
    let declared_params = ctx.named_types.lookup_interface_type_params_for(iface);
    let defaults = ctx.named_types.lookup_interface_param_defaults_for(iface);
    let substitution = match declared_params {
        Some(params) if !params.is_empty() && (!type_args.is_empty() || defaults.is_some()) => {
            Some(super::substitute::bind_declared_in(
                params,
                defaults,
                type_args,
                consuming_file,
                consuming_scope,
                &iface.file_path,
                &iface.scope,
                &mut state.diagnostics,
            ))
        }
        Some(params) if !params.is_empty() => Some(super::substitute::unfilled_substitution(params)),
        _ => None,
    };

    // ── Resolve extends first — parent props come before own props ────────────
    // Each extends entry gets its own cloned `visited` set (same pattern as
    // alias.rs's Omit<T, keyof U> branch and its union-discriminant probe):
    // ordinary diamond inheritance (`interface C extends A, B` where both A and
    // B extend `Base`) would otherwise share one `visited` set across sibling
    // branches, so resolving A's branch marks `Base` visited and B's branch
    // then finds it "already visited" and reports a false "Circular type
    // reference detected" — Base is reached twice because it's genuinely
    // shared by two independent parents, not because of an actual cycle.
    // Cloning per-branch preserves real cycle detection *within* each branch
    // (a parent's own extends chain looping back on itself) while letting
    // sibling branches independently reach the same shared ancestor.
    for extends_ref in &iface.extends {
        let substituted;
        let extends_ref = match &substitution {
            Some(subst) => {
                substituted = extends_ref.map_type_args(|arg| super::substitute::substitute_type(arg, subst));
                &substituted
            }
            None => extends_ref,
        };
        let mut branch_state = state.branch();
        let (parent_chain, maybe_layer) =
            resolve_extends_ref(extends_ref, &iface.file_path, mapping, ctx, &mut branch_state, depth + 1);
        state.absorb(branch_state);
        if let Some(layer) = maybe_layer {
            chain.inheritance.push(layer);
        }
        chain.merge_parent(parent_chain);
    }

    // Its parents are sources of their own, resolved above; only this interface's members collapse.
    if ctx.collapses(&iface.file_path, &iface.name, iface.props.iter().map(|prop| prop.name.as_str()), depth, state) {
        let kept: Vec<bool> =
            iface.props.iter().map(|prop| is_notable(&prop.name) || state.body_reads(mapping, &prop.name)).collect();
        let notable = iface.props.iter().zip(kept).filter(|(_, kept)| *kept).map(|(prop, _)| {
            let ty = match &substitution {
                Some(subst) => super::substitute::substitute_type(&prop.collected_type, subst),
                None => prop.collected_type.clone(),
            };
            (prop.name.as_str(), ty, prop.required, prop.description.as_str())
        });
        let collapsed = collapsed_source(
            &iface.name,
            &iface.file_path,
            iface.props.iter().map(|prop| prop.name.clone()).collect(),
            notable.collect(),
            ctx,
            state,
            depth,
        );
        chain.merge_parent(collapsed);
        return chain;
    }

    // ── Resolve own props ────────────────────────────────────────────────────
    // A redeclared prop replaces the inherited one, as in TS. An undocumented redeclaration keeps the inherited
    // description, as TS's JSDoc lookup does (`resolve_component` keeps the first duplicate, so drop them here).
    let own_names: FxHashSet<&str> = iface.props.iter().map(|prop| prop.name.as_str()).collect();
    let (redeclared, inherited): (Vec<_>, Vec<_>) =
        std::mem::take(&mut chain.props).into_iter().partition(|prop| own_names.contains(prop.name.as_str()));
    chain.props = inherited;
    let inherited_descriptions: FxHashMap<&str, &str> =
        redeclared.iter().map(|prop| (prop.name.as_str(), prop.description.as_str())).collect();

    let parent = PropParent { name: iface.name.to_string(), file_name: iface.file_path.to_string() };

    for raw_prop in &iface.props {
        // A `keyof` operand needs only the names; resolving each member's type cost Chakra's 705 style props per walk.
        if state.keys_only {
            let tags = Default::default();
            let prop = ParsedProp::new(
                raw_prop.name.clone(),
                PropType::Unknown,
                false,
                None,
                String::new(),
                tags,
                None,
                vec![],
            );
            chain.props.push(ctx.share(prop));
            continue;
        }
        let prop_type = match &substitution {
            Some(subst) => {
                let collected = super::substitute::substitute_type(&raw_prop.collected_type, subst);
                resolve_collected_type(&collected, &iface.file_path, ctx, state, depth)
            }
            None => resolve_collected_type(&raw_prop.collected_type, &iface.file_path, ctx, state, depth),
        };

        // Default value: code default takes precedence over JSDoc @default.
        let code_default = state.param_default(mapping, &raw_prop.name);
        let jsdoc_default =
            raw_prop.tags.get("default").or_else(|| raw_prop.tags.get("defaultValue")).map(|s| s.trim());

        let default_value = match (code_default, jsdoc_default) {
            (Some(code), Some(jsdoc))
                if code.value.trim_matches('"').trim_matches('\'') != jsdoc.trim_matches('"').trim_matches('\'') =>
            {
                state.diagnostics.push(Diagnostic {
                    severity: DiagnosticSeverity::Info,
                    message: format!(
                        "JSDoc @default '{}' differs from code default '{}' for prop '{}' — using code value",
                        jsdoc, code.value, raw_prop.name
                    ),
                    file: Some(iface.file_path.to_string()),
                    line: None,
                    column: None,
                    help: Some("Update the JSDoc @default to match the code default.".into()),
                    code: DiagnosticCode::JsDocDefaultMismatch,
                    affects: Vec::new(),
                });
                Some(DefaultValue { value: code.value.clone(), computed: code.computed })
            }
            (Some(code), _) => Some(DefaultValue { value: code.value.clone(), computed: code.computed }),
            (None, Some(jsdoc)) => Some(DefaultValue { value: jsdoc.to_owned(), computed: false }),
            (None, None) => None,
        };

        let description = match inherited_descriptions.get(raw_prop.name.as_str()) {
            Some(inherited) if raw_prop.description.is_empty() => (*inherited).to_owned(),
            Some(_) | None => raw_prop.description.clone(),
        };

        chain.props.push(ctx.share(ParsedProp::new(
            raw_prop.name.clone(),
            prop_type,
            raw_prop.required,
            default_value,
            description,
            raw_prop.tags.clone(),
            Some(parent.clone()),
            vec![parent.clone()],
        )));
    }

    chain
}

/// Find a discriminant prop — a prop that has a distinct string literal type across all members.
pub(super) fn find_discriminant_prop(members: &[(&str, Vec<Arc<ParsedProp>>)]) -> Option<String> {
    if members.is_empty() {
        return None;
    }

    // Collect candidate prop names: appear in all members AND have PropType::StringLiteral in at least one.
    // Use the intersection of all member prop names as candidates.
    let mut candidate_names: Option<std::collections::BTreeSet<&str>> = None;
    for (_, member_props) in members {
        let names: std::collections::BTreeSet<&str> = member_props.iter().map(|p| p.name.as_str()).collect();
        candidate_names = Some(match candidate_names {
            None => names,
            Some(existing) => existing.intersection(&names).copied().collect(),
        });
    }
    let candidate_names = candidate_names.unwrap_or_default();

    'outer: for candidate in &candidate_names {
        // Check that this prop has a string literal type in at least one member.
        let has_literal = members.iter().any(|(_, props)| {
            props.iter().any(|p| p.name.as_str() == *candidate && matches!(p.prop_type, PropType::StringLiteral(_)))
        });
        if !has_literal {
            continue;
        }

        let mut literal_values: Vec<&str> = Vec::new();
        for (_, member_props) in members {
            let found = member_props.iter().find(|p| p.name.as_str() == *candidate);
            match found {
                Some(p) => {
                    if let PropType::StringLiteral(ref s) = p.prop_type {
                        if literal_values.contains(&s.as_str()) {
                            // Not distinct — try next prop.
                            continue 'outer;
                        }
                        literal_values.push(s.as_str());
                    } else {
                        continue 'outer; // Not a literal in this member.
                    }
                }
                None => continue 'outer, // Not present in all members.
            }
        }

        if literal_values.len() == members.len() {
            return Some((*candidate).to_owned());
        }
    }

    None
}
