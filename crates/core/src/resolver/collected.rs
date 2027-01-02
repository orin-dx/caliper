//! Central dispatch: CollectedType → PropType.

use camino::Utf8Path;

use crate::types::*;

use super::ResolutionContext;
use super::func::{resolve_function_type, resolve_signature, resolve_typeof};
use super::named::resolve_named;
use super::primitives::{resolve_indexed_access, resolve_intersection, resolve_union};
use super::template::resolve_template_literal;

/// `ty` without the `AtFile` markers around it.
fn unwrap_at_file(ty: &CollectedType) -> &CollectedType {
    match ty {
        CollectedType::AtFile { inner, .. } => unwrap_at_file(inner),
        other => other,
    }
}

/// Central dispatch: convert a `CollectedType` to a `PropType`.
/// Never re-parses strings — everything is already structured.
#[allow(clippy::too_many_arguments)]
pub fn resolve_collected_type(
    ct: &CollectedType,
    consuming_file: &Utf8Path,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> PropType {
    if super::past_max_depth(state, depth) {
        let diag = super::max_depth_diagnostic(&format!("type '{}'", ct.to_raw_string()), consuming_file);
        return OpaqueDetail::give_up(state, ct.to_raw_string(), OpaqueReason::DepthExceeded, diag);
    }
    if ctx.thin_at(consuming_file)
        && let Some(form) = super::thin::form_of(ct)
        && !super::thin::reads_const_array_element(ct, consuming_file, ctx, state)
    {
        return super::thin::decline(form, ct.to_raw_string(), consuming_file, state);
    }

    match ct {
        // ── Primitives ────────────────────────────────────────────────────────
        CollectedType::String => PropType::String,
        CollectedType::Number => PropType::Number,
        CollectedType::Boolean => PropType::Boolean,
        CollectedType::Null => PropType::Null,
        CollectedType::Undefined => PropType::Undefined,
        CollectedType::Any => PropType::Any,
        CollectedType::Never => PropType::Never,
        CollectedType::Unknown => PropType::Unknown,
        CollectedType::Void => PropType::Void,
        CollectedType::BigInt => PropType::BigInt,
        // Symbol has no dedicated PropType; it surfaces as Named. `unique symbol` alone (TypeScript allows it only
        // as a const's declared type, which `typeof` reads) is a symbol.
        CollectedType::Symbol | CollectedType::UniqueSymbol => PropType::Named { name: "symbol".into(), args: vec![] },

        // ── Literals ─────────────────────────────────────────────────────────
        CollectedType::StringLiteral(s) => PropType::StringLiteral(s.to_string()),
        CollectedType::NumberLiteral(n) => PropType::NumberLiteral(*n),
        CollectedType::BoolLiteral(b) => PropType::BoolLiteral(*b),
        CollectedType::BigIntLiteral(value) => big_int_literal(value),

        // ── Composites ───────────────────────────────────────────────────────
        CollectedType::Union(members) => resolve_union(members, consuming_file, ctx, state, depth),
        CollectedType::Intersection(members) => resolve_intersection(members, consuming_file, ctx, state, depth),
        CollectedType::Array(inner) => {
            PropType::Array(Box::new(resolve_collected_type(inner, consuming_file, ctx, state, depth + 1)))
        }
        CollectedType::Tuple(elements) => {
            tuple_of(elements, |ty| resolve_collected_type(ty, consuming_file, ctx, state, depth + 1))
        }
        CollectedType::Readonly(inner) => {
            PropType::Readonly(Box::new(resolve_collected_type(inner, consuming_file, ctx, state, depth + 1)))
        }
        CollectedType::Object(fields) => PropType::Object(resolve_fields(fields, consuming_file, ctx, state, depth)),
        CollectedType::Callable { signatures, fields } => PropType::Callable {
            signatures: signatures.iter().map(resolve_signature).collect(),
            fields: resolve_fields(fields, consuming_file, ctx, state, depth),
        },

        // ── Named type reference ──────────────────────────────────────────────
        CollectedType::Named { name, args } => resolve_named(name, args, consuming_file, ctx, state, depth),

        // ── typeof X ─────────────────────────────────────────────────────────
        CollectedType::TypeOf(name) => resolve_typeof(name, consuming_file, ctx, state),

        // ── keyof X — only meaningful as Omit's key argument (handled structurally
        // there, see resolver/alias.rs); standalone usage needs a general
        // type-to-key-names resolver we don't have, so degrade gracefully.
        CollectedType::KeyOf(target) => {
            // `keyof typeof Icons` over a `const` object literal: its keys. Another operand would need the keys of an
            // interface with its index signatures and every parent, which a partly loaded dependency can't give.
            if let CollectedType::TypeOf(_) = unwrap_at_file(target)
                && let Some(keys) = super::evaluate::keys_of(target, consuming_file, state.current_scope(), ctx, 0)
            {
                return super::primitives::union_of(keys.into_iter().map(|key| PropType::StringLiteral(key.name)));
            }
            let diag = opaque_diagnostic("a standalone 'keyof'", ct, consuming_file);
            OpaqueDetail::give_up(state, ct.to_raw_string(), OpaqueReason::MappedType, diag)
        }

        // ── Generic-alias substitution marker — switch file context to where
        // `inner` was actually written (see the `CollectedType::AtFile` doc
        // comment) and continue resolving from there.
        CollectedType::AtFile { file, scope, inner } => {
            let site = state.enter_declared_in(scope);
            let resolved = resolve_collected_type(inner, file, ctx, state, depth);
            state.leave_declared_in(site);
            resolved
        }

        // ── Indexed access ───────────────────────────────────────────────────
        CollectedType::IndexedAccess { obj, key } => {
            resolve_indexed_access(obj, key, consuming_file, ctx, state, depth)
        }

        // ── Template literal ─────────────────────────────────────────────────
        CollectedType::TemplateLiteral(parts) => resolve_template_literal(parts, consuming_file, ctx, state, depth),

        // ── Function type ─────────────────────────────────────────────────────
        CollectedType::Function { type_params, params, param_names, param_kinds, return_type } => {
            resolve_function_type(type_params, params, param_names, param_kinds, return_type)
        }

        // ── Opaque (needs type checker) ───────────────────────────────────────
        CollectedType::Conditional { .. } => {
            // The branch a decidable conditional takes (`resolver/evaluate.rs`). Type parameters in scope are marked
            // first so a shadowing parameter (`function Box<T>` alongside `type T = string`) is not resolved through
            // the alias.
            let marked = super::substitute::mark_type_params(state, ct);
            if let Some((branch, branch_file, branch_scope)) =
                super::evaluate::reduce_declared(&marked, consuming_file, state.current_scope(), ctx, 0)
            {
                let site = state.enter_declared_in(&branch_scope);
                let resolved = resolve_collected_type(&branch, &branch_file, ctx, state, depth + 1);
                state.leave_declared_in(site);
                return resolved;
            }
            let diag = opaque_diagnostic("a conditional type", ct, consuming_file);
            OpaqueDetail::give_up(state, ct.to_raw_string(), OpaqueReason::ConditionalType, diag)
        }
        CollectedType::Mapped { .. } => {
            let diag = opaque_diagnostic("a mapped type", ct, consuming_file);
            OpaqueDetail::give_up(state, ct.to_raw_string(), OpaqueReason::MappedType, diag)
        }

        // ── Raw fallback ─────────────────────────────────────────────────────
        CollectedType::Raw(s) => {
            let trimmed = s.trim();
            // `typeof X` — ExtendsRef.type_args serialized form; resolve as Named.
            if let Some(name) = trimmed.strip_prefix("typeof ") {
                return PropType::Named { name: name.trim().into(), args: vec![] };
            }
            // Double-quoted string literal: `"button"` → StringLiteral.
            if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
                return PropType::StringLiteral(trimmed[1..trimmed.len() - 1].to_owned());
            }
            // Single-quoted string literal: `'button'` → StringLiteral.
            if trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2 {
                return PropType::StringLiteral(trimmed[1..trimmed.len() - 1].to_owned());
            }
            // TypeScript primitive keywords — tuple elements come through Raw because
            // TSTupleElement falls through to source-text extraction for non-optional,
            // non-rest elements. Recognise keywords here so they emit the proper PropType.
            match trimmed {
                "string" => return PropType::String,
                "number" => return PropType::Number,
                "boolean" => return PropType::Boolean,
                "null" => return PropType::Null,
                "undefined" => return PropType::Undefined,
                "never" => return PropType::Never,
                "void" => return PropType::Void,
                "bigint" => return PropType::BigInt,
                "any" => return PropType::Any,
                "unknown" => return PropType::Unknown,
                _ => {}
            }
            // A plain identifier (possibly qualified) names a type; any other text is syntax the extractor did not
            // structure, so it degrades with a diagnostic instead of becoming a `Named` type called `[string]`.
            let is_identifier = trimmed.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$')
                && trimmed.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.'));
            if is_identifier {
                PropType::Named { name: trimmed.into(), args: vec![] }
            } else {
                let diag = opaque_diagnostic("an unparsable raw type expression", ct, consuming_file);
                OpaqueDetail::give_up(state, s.clone(), OpaqueReason::UnsupportedExpression, diag)
            }
        }
    }
}

/// An object type's fields, each type resolved.
fn resolve_fields(
    fields: &[CollectedObjectField],
    consuming_file: &Utf8Path,
    ctx: &ResolutionContext,
    state: &mut ResolveState,
    depth: u8,
) -> Vec<ObjectField> {
    fields
        .iter()
        .map(|f| ObjectField {
            name: f.name.clone(),
            prop_type: resolve_collected_type(&f.collected_type, consuming_file, ctx, state, depth + 1),
            required: f.required,
            description: f.description.clone(),
            readonly: f.readonly,
            index_key: f
                .index_key
                .as_ref()
                .map(|key| Box::new(resolve_collected_type(key, consuming_file, ctx, state, depth + 1))),
        })
        .collect()
}

/// A bigint literal's value. The extractor writes only decimal digits after an optional `-`; anything else would be a
/// cache entry from another shape, kept as written.
pub(super) fn big_int_literal(value: &str) -> PropType {
    match BigIntValue::parse(value) {
        Some(value) => PropType::BigIntLiteral(value),
        None => PropType::Named { name: format!("{value}n").into(), args: vec![] },
    }
}

/// A tuple's elements with each type read by `read`, which resolves it (or, for a signature, keeps it as written). A
/// rest element `...T` is what `T` turns out to be: the elements of a known tuple, spread in as TypeScript flattens
/// them (`[string, ...[number, boolean]]` is `[string, number, boolean]`); a rest element of an array's element type
/// (`...number[]`); or, for anything else (`...U` of a type parameter), a variadic element of `T` itself.
pub(super) fn tuple_of(
    elements: &[CollectedTupleElement],
    mut read: impl FnMut(&CollectedType) -> PropType,
) -> PropType {
    let mut out = Vec::with_capacity(elements.len());
    for element in elements {
        let label = element.label.as_deref().and_then(TupleLabel::new);
        let ty = read(&element.element_type);
        let kind = match element.kind {
            ParamKind::Required => TupleElementKind::Required,
            ParamKind::Optional => TupleElementKind::Optional,
            ParamKind::Rest => {
                let spread = if let PropType::Readonly(inner) = ty { *inner } else { ty };
                if let PropType::Tuple(inner) = spread {
                    out.extend(inner);
                } else if let PropType::Array(inner) = spread {
                    out.push(TupleElement { element_type: *inner, kind: TupleElementKind::Rest, label });
                } else {
                    out.push(TupleElement { element_type: spread, kind: TupleElementKind::Variadic, label });
                }
                continue;
            }
        };
        out.push(TupleElement { element_type: ty, kind, label });
    }
    let mut elements = normalize_tuple(out);
    // A tuple of one rest element is the array type, as TypeScript's `getTupleTargetType` has it.
    match elements.as_mut_slice() {
        [only] if only.kind == TupleElementKind::Rest => {
            PropType::Array(Box::new(std::mem::replace(&mut only.element_type, PropType::Never)))
        }
        _ => PropType::Tuple(elements),
    }
}

/// A tuple's elements as TypeScript's `createNormalizedTupleType` leaves them (typescript-go
/// `internal/checker/checker.go`), after a rest element was flattened in:
///
/// - an optional element before the last required one is required, its type admitting `undefined`
///   (`[...[string?], number]` is `[string | undefined, number]`);
/// - everything from the first rest element through the last optional or rest element is one rest element of the
///   union of their types, an optional one adding `undefined` (`[...number[], ...string[]]` is
///   `(number | string)[]`, `[...number[], ...[string?]]` is `(number | string | undefined)[]`). Required elements
///   after the last rest stay (`[...number[], string]`), and one between two rests is swallowed by the union.
///
/// A variadic element inside that range is left as it is: the checker folds it in as `T[number]`, which has no
/// [`PropType`], and a tuple with an unresolved spread is already generic. Labels and `readonly` need nothing here:
/// a spread tuple's elements keep their own labels, the merged rest element keeps the first rest's, and `readonly` wraps the finished tuple.
fn normalize_tuple(mut elements: Vec<TupleElement>) -> Vec<TupleElement> {
    let last_required = elements.iter().rposition(|e| e.kind == TupleElementKind::Required);
    for element in elements.iter_mut().take(last_required.unwrap_or(0)) {
        match element.kind {
            TupleElementKind::Optional => {
                element.kind = TupleElementKind::Required;
                let ty = std::mem::replace(&mut element.element_type, PropType::Undefined);
                element.element_type = super::primitives::union_of([ty, PropType::Undefined]);
            }
            TupleElementKind::Required | TupleElementKind::Rest | TupleElementKind::Variadic => {}
        }
    }
    let first_rest = elements.iter().position(|e| e.kind == TupleElementKind::Rest);
    let last_open =
        elements.iter().rposition(|e| matches!(e.kind, TupleElementKind::Optional | TupleElementKind::Rest));
    let (Some(first), Some(last)) = (first_rest, last_open) else { return elements };
    if first >= last || elements[first..=last].iter().any(|e| e.kind == TupleElementKind::Variadic) {
        return elements;
    }
    let label = elements[first].label.clone();
    let merged = elements.drain(first..=last).map(|e| match e.kind {
        TupleElementKind::Optional => super::primitives::union_of([e.element_type, PropType::Undefined]),
        TupleElementKind::Required | TupleElementKind::Rest | TupleElementKind::Variadic => e.element_type,
    });
    let element_type = super::primitives::union_of(merged);
    elements.insert(first, TupleElement { element_type, kind: TupleElementKind::Rest, label });
    elements
}

/// Build the diagnostic explaining why a `CollectedType` degrades to
/// `PropType::Opaque` — expanding it needs the TypeScript type checker (or,
/// for the Raw fallback, needs the extractor to understand a syntax shape it
/// doesn't yet). Pure builder — the caller passes the result to
/// `OpaqueDetail::give_up`, which pushes it.
fn opaque_diagnostic(what: &str, ct: &CollectedType, file: &Utf8Path) -> Diagnostic {
    Diagnostic {
        severity: DiagnosticSeverity::Info,
        message: format!(
            "'{}' is {} and can't be statically resolved — it will appear as opaque",
            ct.to_raw_string(),
            what
        ),
        file: Some(file.to_string()),
        line: None,
        column: None,
        help: None,
        code: DiagnosticCode::OpaqueType,
        affects: Vec::new(),
    }
}
