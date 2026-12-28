//! Raw AST-level types produced by the extractor (Phase 0-2).
//! These are the extractor's output and the resolver's input.

use camino::{Utf8Path, Utf8PathBuf};
use compact_str::CompactString;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::diagnostic::Diagnostic;
use super::output::SignatureKind;

// ─── Type Aliases ─────────────────────────────────────────────────────────────

/// Compact string used for names, type strings — avoids heap alloc under 24 bytes.
pub type TypeName = CompactString;

/// The name the extractor gives the alias it synthesizes for an inline props type (`function Card(props: { title: string })`),
/// the `index`th alias of its file. Both ends of the convention are here: `is_synthesized_alias` is how the resolver
/// tells such an alias, the component's own, from a declared one.
pub fn synthesized_alias_name(index: usize) -> String {
    format!("__anon_{index}")
}

/// Whether `name` is the name of an alias the extractor synthesized for an inline props type.
pub fn is_synthesized_alias(name: &str) -> bool {
    name.starts_with("__anon_")
}

/// The key variable the resolver makes up for the mapped type a `Record` stands for. It is not an identifier, so no
/// user type can be named it, and the printer shows it as a variable that its value does not use.
pub const MADE_UP_KEY_VARIABLE: &str = "Record key";

// ─── ParamKind ────────────────────────────────────────────────────────────────

/// How a function parameter or a tuple element is declared: `a`, `a?` or `...a`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ParamKind {
    /// `a`: the caller must pass it.
    #[default]
    Required,
    /// `a?`: the caller may leave it out.
    Optional,
    /// `...a`: it collects the remaining arguments, so its type is an array.
    Rest,
}

impl ParamKind {
    /// The kind of a parameter that is `optional` (`a?`) or the `rest` parameter (`...a`).
    pub fn new(optional: bool, rest: bool) -> Self {
        match (rest, optional) {
            (true, _) => Self::Rest,
            (false, true) => Self::Optional,
            (false, false) => Self::Required,
        }
    }

    /// Source text before the name: `...` for a rest parameter.
    pub(crate) fn prefix(self) -> &'static str {
        if self == Self::Rest { "..." } else { "" }
    }

    /// Source text after the name: `?` for an optional parameter.
    pub(crate) fn marker(self) -> &'static str {
        if self == Self::Optional { "?" } else { "" }
    }

    pub(crate) fn code(self) -> u8 {
        match self {
            Self::Required => 0,
            Self::Optional => 1,
            Self::Rest => 2,
        }
    }

    pub(crate) fn from_code(code: u64) -> Self {
        match code {
            1 => Self::Optional,
            2 => Self::Rest,
            _ => Self::Required,
        }
    }
}

// ─── CollectedType ────────────────────────────────────────────────────────────

/// A structured representation of a TypeScript type as collected from the AST.
/// This is the extractor's output — NOT yet resolved to a semantic PropType.
/// The resolver pattern-matches on this to produce PropType.
#[derive(Debug, Clone)]
pub enum CollectedType {
    // ── Primitives
    /// `string`.
    String,
    /// `number`.
    Number,
    /// `boolean`.
    Boolean,
    /// `null`.
    Null,
    /// `undefined`.
    Undefined,
    /// `any`.
    Any,
    /// `never`.
    Never,
    /// `unknown`.
    Unknown,
    /// `void`.
    Void,
    /// `bigint`.
    BigInt,
    /// `symbol`.
    Symbol,

    // ── Literals
    /// A string literal type such as `"primary"`.
    StringLiteral(CompactString),
    /// A number literal type such as `3`.
    NumberLiteral(f64),
    /// `true` or `false` as a type.
    BoolLiteral(bool),
    /// A bigint literal type: its value in base 10 with an optional leading `-`, without the `n` (`10n` is `10`).
    BigIntLiteral(CompactString),
    /// `unique symbol`, the declared type of a `declare const brand: unique symbol`.
    UniqueSymbol,

    // ── Structural
    /// `A | B`: the members in declaration order.
    Union(Vec<CollectedType>),
    /// `A & B`: the members in declaration order.
    Intersection(Vec<CollectedType>),
    /// `T[]` or `Array<T>`: the element type.
    Array(Box<CollectedType>),
    /// `[A, B?, ...C]`: the elements in order, as written.
    Tuple(Vec<CollectedTupleElement>),
    /// `readonly T[]` or `readonly [A, B]`: the operand under the `readonly` operator.
    Readonly(Box<CollectedType>),
    /// An object type `{ a: string }`: its members and index signatures.
    Object(Vec<CollectedObjectField>),
    /// An object type with call or construct signatures that is not one call signature alone (that is a
    /// [`Function`](CollectedType::Function)): overloads, a construct signature, or a signature beside properties.
    Callable {
        /// The call and construct signatures, in declaration order.
        signatures: Vec<CollectedSignature>,
        /// The properties and index signatures beside them.
        fields: Vec<CollectedObjectField>,
    },

    // ── Named type reference (possibly generic, possibly not yet resolved)
    /// A reference to a type by name, with its type arguments. The resolver looks the name up; until then it is only
    /// a name.
    Named {
        /// The referenced type's name as written, possibly dotted (`React.ReactNode`).
        name: CompactString,
        /// The type arguments in order, empty for a name with none.
        args: Vec<CollectedType>,
    },

    // ── `typeof X` — reference to the type of a value
    /// `typeof X`: the type of the value `X`. `X` is a name, possibly dotted.
    TypeOf(CompactString),

    // ── `keyof X` — the union of X's own key names. Fully resolved when
    // consumed by `Omit`'s key argument (`CollectedTypeAlias::Omit::keys`
    // resolves X as a props chain and reads its field names), and standalone
    // when X is `typeof` a `const` object literal; any other standalone use
    // degrades to `PropType::Opaque` since we don't (yet) have a general
    // type-to-key-names resolver outside the chain machinery.
    /// `keyof X`: the union of `X`'s own key names.
    KeyOf(Box<CollectedType>),

    // ── Resolver-internal only (the extractor never produces this): pins `inner`
    // to the file it was written in. TypeScript resolves a generic alias's type
    // *arguments* in the caller's scope, not the callee's — e.g. in
    // `type SelectRootProps<T> = Assign<HTMLProps<'div'>, SelectRootBaseProps<T>>`,
    // `SelectRootBaseProps` must resolve relative to the file declaring
    // `SelectRootProps`, even though `Assign`'s own body (`Omit<T, keyof U> & U`)
    // lives in a different file. Every `CollectedType` the resolver's generic-alias
    // substitution (resolver/substitute.rs) splices into a callee's body gets
    // wrapped in this so later name lookups switch back to the correct file.
    /// Resolver-internal; the extractor never produces it. A type argument pinned to the file and lexical scope it was
    /// written in, so any name, `typeof`, or `Enum.Member` inside it resolves relative to that site after a generic
    /// alias substitutes it into another file or scope's body.
    AtFile {
        /// The file the wrapped type was written in.
        file: Utf8PathBuf,
        /// The lexical scope the wrapped type was written in (empty = module scope).
        scope: DeclarationScope,
        /// The wrapped type.
        inner: Box<CollectedType>,
    },

    // ── Indexed access: Type["key"] or Type[K]
    /// An indexed access type: `Type["key"]` or `Type[K]`.
    IndexedAccess {
        /// The type being indexed (`Type`).
        obj: Box<CollectedType>,
        /// The index (`"key"` or `K`).
        key: Box<CollectedType>,
    },

    // ── Template literal: `compact-${Size}` → parts = [Str("compact-"), Named("Size", [])]
    /// A template literal type: the parts in order, string pieces as [`CollectedType::StringLiteral`] and the
    /// `${...}` holes as the types they hold.
    TemplateLiteral(Vec<CollectedType>),

    // ── Function type: (props: P) => ReactNode
    /// A function type: `(props: P) => ReactNode`.
    Function {
        /// The function's own type parameters (`<T>(item: T) => ReactNode`), in scope in its parameters and return type.
        type_params: Vec<CompactString>,
        /// The parameter types in order.
        params: Vec<CollectedType>,
        /// Source parameter names, parallel to `params` (same length). `None` for
        /// a given index when that parameter has no simple identifier binding
        /// (e.g. destructured) or the caller didn't capture one.
        param_names: Vec<Option<CompactString>>,
        /// Whether each parameter is required, optional (`a?`) or the rest parameter (`...a`), parallel to `params`.
        /// Shorter than `params` (or empty, as an old cache entry or a hand-built type is) means required.
        param_kinds: Vec<ParamKind>,
        /// What the function returns.
        return_type: Box<CollectedType>,
    },

    // ── Conditional: T extends U ? X : Y — cannot resolve statically
    /// A conditional type `T extends U ? X : Y`.
    Conditional {
        /// The checked type (`T`).
        check: Box<CollectedType>,
        /// The type it is tested against (`U`).
        extends_type: Box<CollectedType>,
        /// The result when the test holds (`X`).
        true_type: Box<CollectedType>,
        /// The result when it does not (`Y`).
        false_type: Box<CollectedType>,
    },

    // ── Mapped: { [K in Keys]: Value } — expanded as a props base when its keys are known (`resolver::evaluate`)
    /// A mapped type `{ [K in Keys]: Value }`.
    Mapped {
        /// The key variable (`K`), which `value_type` refers to.
        param: CompactString,
        /// The keys the variable ranges over (`Keys`).
        key_type: Box<CollectedType>,
        /// The type each key maps to (`Value`).
        value_type: Box<CollectedType>,
        /// `?` or `+?` (`Some(true)`), `-?` (`Some(false)`), or no modifier, which keeps each key's own optionality.
        optional: Option<bool>,
    },

    // ── Fallback for syntax we don't recognise
    /// A type the extractor has no structural form for, kept as its source text.
    Raw(std::string::String),
}

impl CollectedType {
    /// Feed `hasher` everything that tells two types apart, without building their text: a cycle or cache key made of
    /// this is a few bytes where the debug text of a long union is kilobytes.
    pub fn structural_hash<H: std::hash::Hasher>(&self, hasher: &mut H) {
        use std::hash::Hash;
        std::mem::discriminant(self).hash(hasher);
        let all = |hasher: &mut H, members: &[CollectedType]| {
            members.len().hash(hasher);
            members.iter().for_each(|member| member.structural_hash(hasher));
        };
        match self {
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
            | CollectedType::UniqueSymbol => {}
            CollectedType::StringLiteral(s) | CollectedType::TypeOf(s) | CollectedType::BigIntLiteral(s) => {
                s.hash(hasher)
            }
            CollectedType::NumberLiteral(n) => n.to_bits().hash(hasher),
            CollectedType::BoolLiteral(b) => b.hash(hasher),
            CollectedType::Union(members)
            | CollectedType::Intersection(members)
            | CollectedType::TemplateLiteral(members) => all(hasher, members),
            CollectedType::Tuple(elements) => {
                elements.len().hash(hasher);
                for element in elements {
                    element.kind.hash(hasher);
                    element.label.hash(hasher);
                    element.element_type.structural_hash(hasher);
                }
            }
            CollectedType::Array(inner) | CollectedType::Readonly(inner) | CollectedType::KeyOf(inner) => {
                inner.structural_hash(hasher)
            }
            CollectedType::Object(fields) => hash_fields(fields, hasher),
            CollectedType::Callable { signatures, fields } => {
                signatures.len().hash(hasher);
                for signature in signatures {
                    signature.kind.hash(hasher);
                    signature.type_params.hash(hasher);
                    all(hasher, &signature.params);
                    signature.param_names.hash(hasher);
                    signature.param_kinds.hash(hasher);
                    signature.return_type.structural_hash(hasher);
                }
                hash_fields(fields, hasher);
            }
            CollectedType::Named { name, args } => {
                name.hash(hasher);
                all(hasher, args);
            }
            CollectedType::AtFile { file, scope, inner } => {
                file.hash(hasher);
                scope.hash(hasher);
                inner.structural_hash(hasher);
            }
            CollectedType::IndexedAccess { obj, key } => {
                obj.structural_hash(hasher);
                key.structural_hash(hasher);
            }
            CollectedType::Function { type_params, params, param_names, param_kinds, return_type } => {
                type_params.hash(hasher);
                all(hasher, params);
                param_names.hash(hasher);
                param_kinds.hash(hasher);
                return_type.structural_hash(hasher);
            }
            CollectedType::Conditional { check, extends_type, true_type, false_type } => {
                for part in [check, extends_type, true_type, false_type] {
                    part.structural_hash(hasher);
                }
            }
            CollectedType::Mapped { param, key_type, value_type, optional } => {
                param.hash(hasher);
                key_type.structural_hash(hasher);
                value_type.structural_hash(hasher);
                optional.hash(hasher);
            }
            CollectedType::Raw(s) => s.hash(hasher),
        }
    }

    /// Produce a raw string representation for diagnostics and fallback display.
    pub fn to_raw_string(&self) -> std::string::String {
        match self {
            CollectedType::String => "string".into(),
            CollectedType::Number => "number".into(),
            CollectedType::Boolean => "boolean".into(),
            CollectedType::Null => "null".into(),
            CollectedType::Undefined => "undefined".into(),
            CollectedType::Any => "any".into(),
            CollectedType::Never => "never".into(),
            CollectedType::Unknown => "unknown".into(),
            CollectedType::Void => "void".into(),
            CollectedType::BigInt => "bigint".into(),
            CollectedType::Symbol => "symbol".into(),
            CollectedType::StringLiteral(s) => format!("\"{}\"", s),
            CollectedType::NumberLiteral(n) => n.to_string(),
            CollectedType::BoolLiteral(b) => b.to_string(),
            CollectedType::BigIntLiteral(value) => format!("{value}n"),
            CollectedType::UniqueSymbol => "unique symbol".into(),
            CollectedType::Union(members) => members.iter().map(|m| m.to_raw_string()).collect::<Vec<_>>().join(" | "),
            CollectedType::Intersection(members) => {
                members.iter().map(|m| m.to_raw_string()).collect::<Vec<_>>().join(" & ")
            }
            CollectedType::Array(inner) => format!("{}[]", inner.to_raw_string()),
            CollectedType::Readonly(inner) => format!("readonly {}", inner.to_raw_string()),
            CollectedType::Named { name, args } if args.is_empty() => super::scope::unmarked(name).to_string(),
            CollectedType::Named { name, args } => {
                format!(
                    "{}<{}>",
                    super::scope::unmarked(name),
                    args.iter().map(|a| a.to_raw_string()).collect::<Vec<_>>().join(", ")
                )
            }
            CollectedType::TypeOf(name) => format!("typeof {}", name),
            CollectedType::KeyOf(inner) => format!("keyof {}", inner.to_raw_string()),
            CollectedType::AtFile { inner, .. } => inner.to_raw_string(),
            CollectedType::IndexedAccess { obj, key } => {
                format!("{}[{}]", obj.to_raw_string(), key.to_raw_string())
            }
            CollectedType::TemplateLiteral(parts) => format!(
                "`{}`",
                parts
                    .iter()
                    .map(|p| match p {
                        CollectedType::StringLiteral(s) => s.to_string(),
                        other => format!("${{{}}}", other.to_raw_string()),
                    })
                    .collect::<Vec<_>>()
                    .join("")
            ),
            CollectedType::Function { type_params, params, param_names, param_kinds, return_type } => format!(
                "{} => {}",
                signature_raw(type_params, params, param_names, param_kinds),
                return_type.to_raw_string()
            ),
            CollectedType::Callable { signatures, fields } => {
                let signatures = signatures.iter().map(|s| {
                    let new = match s.kind {
                        SignatureKind::Call => "",
                        SignatureKind::Construct => "new ",
                    };
                    let head = signature_raw(&s.type_params, &s.params, &s.param_names, &s.param_kinds);
                    format!("{new}{head}: {}", s.return_type.to_raw_string())
                });
                let fields = fields.iter().map(|f| format!("{}: {}", f.name, f.collected_type.to_raw_string()));
                format!("{{ {} }}", signatures.chain(fields).collect::<Vec<_>>().join("; "))
            }
            CollectedType::Conditional { check, extends_type, true_type, false_type } => format!(
                "{} extends {} ? {} : {}",
                check.to_raw_string(),
                extends_type.to_raw_string(),
                true_type.to_raw_string(),
                false_type.to_raw_string()
            ),
            CollectedType::Mapped { param, key_type, value_type, optional } => {
                let modifier = match optional {
                    Some(true) => "?",
                    Some(false) => "-?",
                    None => "",
                };
                // A key variable the resolver made up for `Record` is not an identifier; TypeScript prints it as `P`,
                // unless the value names a `P` of its own, which the printed variable would then capture.
                let param = if param == MADE_UP_KEY_VARIABLE {
                    ["P", "K", "Key"].into_iter().find(|candidate| !value_type.mentions(candidate)).unwrap_or("P")
                } else {
                    param.as_str()
                };
                format!("{{ [{param} in {}]{modifier}: {} }}", key_type.to_raw_string(), value_type.to_raw_string())
            }
            CollectedType::Tuple(elements) => format!(
                "[{}]",
                elements
                    .iter()
                    .map(|e| {
                        let ty = e.element_type.to_raw_string();
                        match &e.label {
                            Some(label) => format!("{}{label}{}: {ty}", e.kind.prefix(), e.kind.marker()),
                            None => format!("{}{ty}{}", e.kind.prefix(), e.kind.marker()),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            CollectedType::Object(_) => "{ ... }".into(),
            CollectedType::Raw(s) => s.clone(),
        }
    }

    fn to_json_value(&self) -> serde_json::Value {
        match self {
            // Primitives: serialize as short string tags
            CollectedType::String => serde_json::json!("str"),
            CollectedType::Number => serde_json::json!("num"),
            CollectedType::Boolean => serde_json::json!("bool"),
            CollectedType::Null => serde_json::json!("null"),
            CollectedType::Undefined => serde_json::json!("undef"),
            CollectedType::Any => serde_json::json!("any"),
            CollectedType::Never => serde_json::json!("never"),
            CollectedType::Unknown => serde_json::json!("unknown"),
            CollectedType::Void => serde_json::json!("void"),
            CollectedType::BigInt => serde_json::json!("bigint"),
            CollectedType::Symbol => serde_json::json!("symbol"),
            CollectedType::UniqueSymbol => serde_json::json!("usym"),
            CollectedType::BigIntLiteral(value) => serde_json::json!({"bil": value.as_str()}),
            // Literals
            CollectedType::StringLiteral(s) => serde_json::json!({"sl": s.as_str()}),
            CollectedType::NumberLiteral(n) => {
                // `serde_json::Number` cannot represent NaN/Infinity (they'd
                // silently become JSON `null`, then fail every `from_json_value`
                // match arm and fall through to `Raw`). Tag non-finite values as
                // strings instead so the read side can tell them apart from a
                // genuinely-absent value.
                let value = if n.is_finite() {
                    serde_json::json!(n)
                } else if n.is_nan() {
                    serde_json::json!("NaN")
                } else if *n > 0.0 {
                    serde_json::json!("Infinity")
                } else {
                    serde_json::json!("-Infinity")
                };
                serde_json::json!({"nl": value})
            }
            CollectedType::BoolLiteral(b) => serde_json::json!({"bl": b}),
            // Named: {"n": name, "a": [args...]}
            CollectedType::Named { name, args } => serde_json::json!({
                "n": name.as_str(),
                "a": args.iter().map(|a| a.to_json_value()).collect::<Vec<_>>()
            }),
            // Union: {"u": [members...]}
            CollectedType::Union(members) => serde_json::json!({
                "u": members.iter().map(|m| m.to_json_value()).collect::<Vec<_>>()
            }),
            // Intersection: {"i": [members...]}
            CollectedType::Intersection(members) => serde_json::json!({
                "i": members.iter().map(|m| m.to_json_value()).collect::<Vec<_>>()
            }),
            // Array: {"arr": inner}
            CollectedType::Array(inner) => serde_json::json!({"arr": inner.to_json_value()}),
            // Readonly: {"ro": inner}
            CollectedType::Readonly(inner) => serde_json::json!({"ro": inner.to_json_value()}),
            // Tuple: {"tup": [{t, k?, l?}...]}, `k` the element's `ParamKind` code when not required.
            CollectedType::Tuple(elements) => serde_json::json!({
                "tup": elements.iter().map(|e| {
                    let mut element = serde_json::Map::new();
                    element.insert("t".into(), e.element_type.to_json_value());
                    if e.kind != ParamKind::Required {
                        element.insert("k".into(), serde_json::json!(e.kind.code()));
                    }
                    if let Some(label) = &e.label {
                        element.insert("l".into(), serde_json::json!(label.as_str()));
                    }
                    serde_json::Value::Object(element)
                }).collect::<Vec<_>>()
            }),
            // Object: {"obj": [{name, t, req, desc, ro?, ik?}...]}
            CollectedType::Object(fields) => serde_json::json!({"obj": fields_to_json(fields)}),
            // Callable: {"call": {s: [{c?, tp, p, names, kinds, r}...], f: [fields...]}}
            CollectedType::Callable { signatures, fields } => serde_json::json!({
                "call": {
                    "s": signatures.iter().map(|s| {
                        let mut signature = serde_json::json!({
                            "tp": s.type_params.iter().map(CompactString::as_str).collect::<Vec<_>>(),
                            "p": s.params.iter().map(|p| p.to_json_value()).collect::<Vec<_>>(),
                            "names": s.param_names.iter().map(|n| n.as_ref().map(|s| s.as_str())).collect::<Vec<_>>(),
                            "kinds": s.param_kinds.iter().map(|k| k.code()).collect::<Vec<_>>(),
                            "r": s.return_type.to_json_value(),
                        });
                        if s.kind == SignatureKind::Construct
                            && let Some(map) = signature.as_object_mut()
                        {
                            map.insert("c".into(), serde_json::Value::Bool(true));
                        }
                        signature
                    }).collect::<Vec<_>>(),
                    "f": fields_to_json(fields),
                }
            }),
            // TypeOf: {"to": name}
            CollectedType::TypeOf(name) => serde_json::json!({"to": name.as_str()}),
            // KeyOf: {"keyof": inner}
            CollectedType::KeyOf(inner) => serde_json::json!({"keyof": inner.to_json_value()}),
            // AtFile is resolver-internal only (see the variant doc comment) — the
            // extractor's `SourceData` (the only thing ever cached/serialized) never
            // contains one, so there's nothing meaningful to round-trip. Serialize
            // transparently as `inner` so this stays total rather than panicking.
            CollectedType::AtFile { inner, .. } => inner.to_json_value(),
            // IndexedAccess: {"ia": {o, k}}
            CollectedType::IndexedAccess { obj, key } => serde_json::json!({
                "ia": {"o": obj.to_json_value(), "k": key.to_json_value()}
            }),
            // TemplateLiteral: {"tl": [parts...]}
            CollectedType::TemplateLiteral(parts) => serde_json::json!({
                "tl": parts.iter().map(|p| p.to_json_value()).collect::<Vec<_>>()
            }),
            // Function: {"fn": {tp: [type_params], p: [params], names: [param_names], r: return_type}}
            CollectedType::Function { type_params, params, param_names, param_kinds, return_type } => {
                serde_json::json!({
                    "fn": {
                        "tp": type_params.iter().map(CompactString::as_str).collect::<Vec<_>>(),
                        "p": params.iter().map(|p| p.to_json_value()).collect::<Vec<_>>(),
                        "names": param_names.iter().map(|n| n.as_ref().map(|s| s.as_str())).collect::<Vec<_>>(),
                        "kinds": param_kinds.iter().map(|k| k.code()).collect::<Vec<_>>(),
                        "r": return_type.to_json_value()
                    }
                })
            }
            // Conditional: {"cond": {c, e, t, f}}
            CollectedType::Conditional { check, extends_type, true_type, false_type } => {
                serde_json::json!({
                    "cond": {
                        "c": check.to_json_value(),
                        "e": extends_type.to_json_value(),
                        "t": true_type.to_json_value(),
                        "f": false_type.to_json_value(),
                    }
                })
            }
            // Mapped: {"mapped": {p, k, v, o}}
            CollectedType::Mapped { param, key_type, value_type, optional } => serde_json::json!({
                "mapped": {
                    "p": param.as_str(),
                    "k": key_type.to_json_value(),
                    "v": value_type.to_json_value(),
                    "o": optional,
                }
            }),
            // Raw fallback: {"raw": s}
            CollectedType::Raw(s) => serde_json::json!({"raw": s}),
        }
    }

    fn from_json_value(v: &serde_json::Value) -> Result<Self, std::string::String> {
        match v {
            serde_json::Value::String(s) => Ok(match s.as_str() {
                "str" => CollectedType::String,
                "num" => CollectedType::Number,
                "bool" => CollectedType::Boolean,
                "null" => CollectedType::Null,
                "undef" => CollectedType::Undefined,
                "any" => CollectedType::Any,
                "never" => CollectedType::Never,
                "unknown" => CollectedType::Unknown,
                "void" => CollectedType::Void,
                "bigint" => CollectedType::BigInt,
                "symbol" => CollectedType::Symbol,
                "usym" => CollectedType::UniqueSymbol,
                other => CollectedType::Raw(other.to_string()),
            }),
            serde_json::Value::Object(map) => {
                if let Some(s) = map.get("sl").and_then(|v| v.as_str()) {
                    return Ok(CollectedType::StringLiteral(s.into()));
                }
                if let Some(s) = map.get("bil").and_then(|v| v.as_str()) {
                    return Ok(CollectedType::BigIntLiteral(s.into()));
                }
                if let Some(val) = map.get("nl") {
                    if let Some(s) = val.as_str() {
                        let n = match s {
                            "NaN" => f64::NAN,
                            "Infinity" => f64::INFINITY,
                            "-Infinity" => f64::NEG_INFINITY,
                            _ => 0.0,
                        };
                        return Ok(CollectedType::NumberLiteral(n));
                    }
                    if let Some(n) = val.as_f64() {
                        return Ok(CollectedType::NumberLiteral(n));
                    }
                }
                if let Some(b) = map.get("bl").and_then(|v| v.as_bool()) {
                    return Ok(CollectedType::BoolLiteral(b));
                }
                if let Some(name) = map.get("n").and_then(|v| v.as_str()) {
                    let args = map
                        .get("a")
                        .and_then(|v| v.as_array())
                        .map(|arr| arr.iter().map(Self::from_json_value).collect::<Result<Vec<_>, _>>())
                        .unwrap_or(Ok(vec![]))?;
                    return Ok(CollectedType::Named { name: name.into(), args });
                }
                if let Some(arr) = map.get("u").and_then(|v| v.as_array()) {
                    return Ok(CollectedType::Union(arr.iter().map(Self::from_json_value).collect::<Result<_, _>>()?));
                }
                if let Some(arr) = map.get("i").and_then(|v| v.as_array()) {
                    return Ok(CollectedType::Intersection(
                        arr.iter().map(Self::from_json_value).collect::<Result<_, _>>()?,
                    ));
                }
                if let Some(inner) = map.get("arr") {
                    return Ok(CollectedType::Array(Box::new(Self::from_json_value(inner)?)));
                }
                if let Some(inner) = map.get("ro") {
                    return Ok(CollectedType::Readonly(Box::new(Self::from_json_value(inner)?)));
                }
                if let Some(arr) = map.get("tup").and_then(|v| v.as_array()) {
                    let elements = arr
                        .iter()
                        .map(|e| {
                            let o = e.as_object().ok_or_else(|| "expected object for tuple element".to_string())?;
                            Ok(CollectedTupleElement {
                                element_type: Self::from_json_value(o.get("t").unwrap_or(&serde_json::Value::Null))?,
                                kind: ParamKind::from_code(o.get("k").and_then(|k| k.as_u64()).unwrap_or(0)),
                                label: o.get("l").and_then(|l| l.as_str()).map(CompactString::from),
                            })
                        })
                        .collect::<Result<_, std::string::String>>()?;
                    return Ok(CollectedType::Tuple(elements));
                }
                if let Some(arr) = map.get("obj").and_then(|v| v.as_array()) {
                    return Ok(CollectedType::Object(fields_from_json(arr)?));
                }
                if let Some(inner) = map.get("call") {
                    let signatures = inner
                        .get("s")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .map(|s| {
                                    let (type_params, params, param_names, param_kinds, return_type) =
                                        Self::signature_from_json(s)?;
                                    Ok(CollectedSignature {
                                        kind: if s.get("c").and_then(|c| c.as_bool()).unwrap_or(false) {
                                            SignatureKind::Construct
                                        } else {
                                            SignatureKind::Call
                                        },
                                        type_params,
                                        params,
                                        param_names,
                                        param_kinds,
                                        return_type,
                                    })
                                })
                                .collect::<Result<Vec<_>, std::string::String>>()
                        })
                        .unwrap_or(Ok(vec![]))?;
                    let fields = match inner.get("f").and_then(|v| v.as_array()) {
                        Some(arr) => fields_from_json(arr)?,
                        None => vec![],
                    };
                    return Ok(CollectedType::Callable { signatures, fields });
                }
                if let Some(name) = map.get("to").and_then(|v| v.as_str()) {
                    return Ok(CollectedType::TypeOf(name.into()));
                }
                if let Some(inner) = map.get("keyof") {
                    return Ok(CollectedType::KeyOf(Box::new(Self::from_json_value(inner)?)));
                }
                if let Some(inner) = map.get("ia") {
                    let obj = Self::from_json_value(inner.get("o").unwrap_or(&serde_json::Value::Null))?;
                    let key = Self::from_json_value(inner.get("k").unwrap_or(&serde_json::Value::Null))?;
                    return Ok(CollectedType::IndexedAccess { obj: Box::new(obj), key: Box::new(key) });
                }
                if let Some(arr) = map.get("tl").and_then(|v| v.as_array()) {
                    return Ok(CollectedType::TemplateLiteral(
                        arr.iter().map(Self::from_json_value).collect::<Result<_, _>>()?,
                    ));
                }
                if let Some(inner) = map.get("fn") {
                    let (type_params, params, param_names, param_kinds, return_type) =
                        Self::signature_from_json(inner)?;
                    return Ok(CollectedType::Function {
                        type_params,
                        params,
                        param_names,
                        param_kinds,
                        return_type: Box::new(return_type),
                    });
                }
                if let Some(inner) = map.get("cond") {
                    let check = Self::from_json_value(inner.get("c").unwrap_or(&serde_json::Value::Null))?;
                    let ext = Self::from_json_value(inner.get("e").unwrap_or(&serde_json::Value::Null))?;
                    let tt = Self::from_json_value(inner.get("t").unwrap_or(&serde_json::Value::Null))?;
                    let ft = Self::from_json_value(inner.get("f").unwrap_or(&serde_json::Value::Null))?;
                    return Ok(CollectedType::Conditional {
                        check: Box::new(check),
                        extends_type: Box::new(ext),
                        true_type: Box::new(tt),
                        false_type: Box::new(ft),
                    });
                }
                if let Some(inner) = map.get("mapped") {
                    let k = Self::from_json_value(inner.get("k").unwrap_or(&serde_json::Value::Null))?;
                    let vt = Self::from_json_value(inner.get("v").unwrap_or(&serde_json::Value::Null))?;
                    return Ok(CollectedType::Mapped {
                        param: inner.get("p").and_then(|p| p.as_str()).unwrap_or("K").into(),
                        key_type: Box::new(k),
                        value_type: Box::new(vt),
                        optional: inner.get("o").and_then(serde_json::Value::as_bool),
                    });
                }
                if let Some(s) = map.get("raw").and_then(|v| v.as_str()) {
                    return Ok(CollectedType::Raw(s.to_owned()));
                }
                // Unknown shape — fall back to raw
                Ok(CollectedType::Raw(v.to_string()))
            }
            _ => Ok(CollectedType::Raw(v.to_string())),
        }
    }

    /// A function type's or a signature's `{tp, p, names, kinds, r}`.
    #[allow(clippy::type_complexity)]
    fn signature_from_json(
        v: &serde_json::Value,
    ) -> Result<
        (Vec<CompactString>, Vec<CollectedType>, Vec<Option<CompactString>>, Vec<ParamKind>, CollectedType),
        std::string::String,
    > {
        let params = v
            .get("p")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().map(Self::from_json_value).collect::<Result<Vec<_>, _>>())
            .unwrap_or(Ok(vec![]))?;
        let param_names = v
            .get("names")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().map(|v| v.as_str().map(CompactString::from)).collect::<Vec<_>>())
            .unwrap_or_default();
        let param_kinds = v
            .get("kinds")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().map(|v| ParamKind::from_code(v.as_u64().unwrap_or(0))).collect())
            .unwrap_or_default();
        let type_params = v
            .get("tp")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(CompactString::from)).collect())
            .unwrap_or_default();
        let return_type = Self::from_json_value(v.get("r").unwrap_or(&serde_json::Value::Null))?;
        Ok((type_params, params, param_names, param_kinds, return_type))
    }
}

/// A source signature's `<T>(a: A, b?: B)`, with the names it has.
fn signature_raw(
    type_params: &[CompactString],
    params: &[CollectedType],
    param_names: &[Option<CompactString>],
    param_kinds: &[ParamKind],
) -> std::string::String {
    let type_params = if type_params.is_empty() { String::new() } else { format!("<{}>", type_params.join(", ")) };
    let params = params
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let kind = param_kinds.get(i).copied().unwrap_or_default();
            match param_names.get(i).and_then(|n| n.as_ref()) {
                Some(name) => format!("{}{name}{}: {}", kind.prefix(), kind.marker(), p.to_raw_string()),
                None => p.to_raw_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{type_params}({params})")
}

/// Feed `hasher` an object type's fields.
fn hash_fields<H: std::hash::Hasher>(fields: &[CollectedObjectField], hasher: &mut H) {
    use std::hash::Hash;
    fields.len().hash(hasher);
    for field in fields {
        field.name.hash(hasher);
        field.required.hash(hasher);
        field.readonly.hash(hasher);
        if let Some(key) = &field.index_key {
            key.structural_hash(hasher);
        }
        field.collected_type.structural_hash(hasher);
    }
}

/// An object type's fields as `[{name, t, req, desc, ro?, ik?, tags?}...]`.
fn fields_to_json(fields: &[CollectedObjectField]) -> Vec<serde_json::Value> {
    fields
        .iter()
        .map(|f| {
            let mut field = serde_json::json!({
                "name": f.name,
                "t": f.collected_type.to_json_value(),
                "req": f.required,
                "desc": f.description,
            });
            if let Some(map) = field.as_object_mut() {
                if f.readonly {
                    map.insert("ro".into(), serde_json::Value::Bool(true));
                }
                if let Some(key) = &f.index_key {
                    map.insert("ik".into(), key.to_json_value());
                }
                if !f.tags.is_empty() {
                    map.insert("tags".into(), serde_json::json!(f.tags));
                }
            }
            field
        })
        .collect()
}

/// The fields `fields_to_json` writes.
fn fields_from_json(arr: &[serde_json::Value]) -> Result<Vec<CollectedObjectField>, std::string::String> {
    arr.iter()
        .map(|f| {
            let o = f.as_object().ok_or_else(|| "expected object for field".to_string())?;
            // A missing/wrong-type "name" would otherwise silently default to "" — indistinguishable from a real (if
            // unusual) empty-string prop name, unlike every other field in this struct, which either has a visible
            // Raw("null") escape hatch (`t`, via the recursive from_json_value call) or a low-stakes default
            // (`req`/`desc`). Erroring here surfaces malformed cache data as a deserialize failure — cache.rs's
            // `rmp_serde::from_slice(&bytes).ok()?` already treats any such error as a full cache miss, falling back to
            // re-parsing from source, rather than serving a corrupted-but-plausible-looking prop.
            let name = o
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "object field missing a 'name' string".to_string())?
                .to_owned();
            Ok(CollectedObjectField {
                name,
                collected_type: CollectedType::from_json_value(o.get("t").unwrap_or(&serde_json::Value::Null))?,
                required: o.get("req").and_then(|v| v.as_bool()).unwrap_or(false),
                description: o.get("desc").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
                readonly: o.get("ro").and_then(|v| v.as_bool()).unwrap_or(false),
                index_key: o.get("ik").map(CollectedType::from_json_value).transpose()?.map(Box::new),
                tags: o
                    .get("tags")
                    .and_then(|v| v.as_object())
                    .map(|tags| tags.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect())
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// One element of a [`CollectedType::Tuple`], as written.
#[derive(Debug, Clone)]
pub struct CollectedTupleElement {
    /// The type as written: for a rest element `...T`, `T` itself (`number[]` in `...number[]`, `Tail` in
    /// `...Tail`), which the resolver reads to tell a rest element from a spread it flattens.
    pub element_type: CollectedType,
    /// `T`, `T?` or `...T`, the same three forms a parameter takes.
    pub kind: ParamKind,
    /// The element's label, `head` in `[head: string]`.
    pub label: Option<CompactString>,
}

impl CollectedTupleElement {
    /// A required, unlabeled element.
    pub fn required(element_type: CollectedType) -> Self {
        Self { element_type, kind: ParamKind::Required, label: None }
    }
}

/// One call or construct signature of a [`CollectedType::Callable`], with its parameters as a
/// [`CollectedType::Function`] holds them.
#[derive(Debug, Clone)]
pub struct CollectedSignature {
    /// A call `(a: A): R` or a construct `new (a: A): R` signature.
    pub kind: SignatureKind,
    /// The signature's own type parameters.
    pub type_params: Vec<CompactString>,
    /// The parameter types in order.
    pub params: Vec<CollectedType>,
    /// Source parameter names, parallel to `params`.
    pub param_names: Vec<Option<CompactString>>,
    /// Each parameter's kind, parallel to `params`.
    pub param_kinds: Vec<ParamKind>,
    /// What a call returns, or what `new` creates.
    pub return_type: CollectedType,
}

impl serde::Serialize for CollectedType {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let v = self.to_json_value();
        v.serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for CollectedType {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let v = serde_json::Value::deserialize(deserializer)?;
        Self::from_json_value(&v).map_err(D::Error::custom)
    }
}

/// An object field as collected from the AST (not yet resolved).
///
/// `CollectedType`'s own Serialize/Deserialize builds this struct's fields
/// manually (see `to_json_value`/`from_json_value`) and never calls this
/// derive — it only matters if something serializes a `CollectedObjectField`
/// directly, outside a `CollectedType::Object`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectedObjectField {
    /// The field's name; for an index signature, the key parameter's (`key` in `[key: string]: T`).
    pub name: std::string::String,
    /// The field's type; for an index signature, the value type.
    pub collected_type: CollectedType,
    /// The field is not written `name?: T`.
    pub required: bool,
    /// The field's JSDoc description, empty when it has none.
    pub description: std::string::String,
    /// The field is written `readonly name: T`.
    #[serde(default)]
    pub readonly: bool,
    /// Set for an index signature `[name: K]: T`: the key type `K`, with `collected_type` the value type `T`.
    #[serde(default)]
    pub index_key: Option<Box<CollectedType>>,
    /// The field's JSDoc tags (`deprecated`, `example`, …), empty when it has none.
    #[serde(default)]
    pub tags: BTreeMap<std::string::String, std::string::String>,
}

impl CollectedObjectField {
    /// A named member, as opposed to an index signature: only a named member is a prop, a key or a lookup target.
    pub(crate) fn is_member(&self) -> bool {
        self.index_key.is_none()
    }
}

// ─── Enum Types (used in both SourceData and ExtractionOutput) ────────────────

/// An enum-like constant discovered during extraction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnumEntry {
    /// For a TypeScript `enum`, the member's name (`Primary` in `enum Tone { Primary = "primary" }`); for an `as const`
    /// object, its key; for a variant bag whose values are class strings, the variant group's name, with one entry
    /// per value in it.
    pub name: std::string::String,
    /// The member's value; for a variant bag, the name of one value in the group.
    pub value: EnumValue,
    /// The member's JSDoc description, empty when it has none.
    pub description: std::string::String,
}

/// The value of an enum entry.
///
/// Serialized by hand as the bare value (`"a"`, `1`, `true`), and a spread as a one-element array (`["NAME"]`):
/// serde's `untagged` cannot read a struct variant back from the cache's positional MessagePack.
#[derive(Debug, Clone, PartialEq)]
pub enum EnumValue {
    /// A string value.
    String(std::string::String),
    /// A number value.
    Number(f64),
    /// A boolean value.
    Bool(bool),
    /// `...NAME` in a `const X = [...] as const` array: the elements of the array `NAME`, which the resolver looks up
    /// when `(typeof X)[number]` is read. Only `SourceData::const_arrays` holds one; an enum's values never do.
    Spread {
        /// The name of the spread array (`NAME`).
        spread: std::string::String,
    },
    /// A TypeScript enum member whose value the structural lane does not know (an initializer it does not fold, or a
    /// member counting up from one). Serialized as `null`; never a literal, so no type is built from it.
    Unknown,
}

impl Serialize for EnumValue {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        match self {
            EnumValue::String(s) => serializer.serialize_str(s),
            EnumValue::Number(n) => serializer.serialize_f64(*n),
            EnumValue::Bool(b) => serializer.serialize_bool(*b),
            EnumValue::Spread { spread } => {
                let mut seq = serializer.serialize_seq(Some(1))?;
                seq.serialize_element(spread)?;
                seq.end()
            }
            EnumValue::Unknown => serializer.serialize_unit(),
        }
    }
}

impl<'de> Deserialize<'de> for EnumValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = EnumValue;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string, a number, a boolean, or a one-element array naming a spread")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<EnumValue, E> {
                Ok(EnumValue::String(v.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(self, v: std::string::String) -> Result<EnumValue, E> {
                Ok(EnumValue::String(v))
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<EnumValue, E> {
                Ok(EnumValue::Number(v))
            }

            #[allow(clippy::cast_precision_loss)]
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<EnumValue, E> {
                Ok(EnumValue::Number(v as f64))
            }

            #[allow(clippy::cast_precision_loss)]
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<EnumValue, E> {
                Ok(EnumValue::Number(v as f64))
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<EnumValue, E> {
                Ok(EnumValue::Bool(v))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<EnumValue, E> {
                Ok(EnumValue::Unknown)
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<EnumValue, E> {
                Ok(EnumValue::Unknown)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<EnumValue, A::Error> {
                let spread: std::string::String =
                    seq.next_element()?.ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
                Ok(EnumValue::Spread { spread })
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

impl EnumValue {
    /// Render as the string a `LiteralUnion` member expects — every known variant
    /// display-formatted, regardless of its original JS type. `None` for [`EnumValue::Unknown`], which has no text.
    pub fn to_display_string(&self) -> Option<std::string::String> {
        match self {
            EnumValue::String(s) => Some(s.clone()),
            EnumValue::Number(n) => Some(n.to_string()),
            EnumValue::Bool(b) => Some(b.to_string()),
            EnumValue::Spread { spread } => Some(format!("...{spread}")),
            EnumValue::Unknown => None,
        }
    }
}

// ─── Declaration scope ────────────────────────────────────────────────────────

/// The kind of region that encloses a declaration below module level.
///
/// The cache encodes variants by their serialized name, so renaming one changes the cache's bytes and needs a
/// `CACHE_SCHEMA_VERSION` bump.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScopeKind {
    /// `namespace X { ... }`, or `declare module "x" { ... }`.
    Namespace,
    /// A function, method or arrow function body.
    FunctionBody,
    /// A `{ ... }` block statement or a class `static { ... }` block.
    Block,
    /// One `case` or `default` clause of a `switch` statement.
    SwitchCase,
}

/// One enclosing region: its kind, and its position among the regions the parent region opens, counting from 0 in
/// source order. The ordinal tells two sibling blocks apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ScopeStep {
    /// The kind of region.
    pub kind: ScopeKind,
    /// Which of the parent's child regions this is.
    pub ordinal: u32,
}

/// Where a declaration sits: the regions that enclose it, outermost first. The empty path is the module.
///
/// Two declarations are in the same scope exactly when their paths are equal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeclarationScope(Vec<ScopeStep>);

impl DeclarationScope {
    /// Module-level scope (no enclosing function, block, `switch` case or namespace).
    pub const MODULE: Self = Self(Vec::new());

    /// Static reference to the module-level scope, avoiding allocation when no inner scope is active.
    pub fn module() -> &'static Self {
        static MODULE: DeclarationScope = DeclarationScope::MODULE;
        &MODULE
    }

    /// The scope that has the given enclosing regions, outermost first.
    pub fn new(steps: Vec<ScopeStep>) -> Self {
        Self(steps)
    }

    /// The enclosing regions, outermost first; empty at module level.
    pub fn steps(&self) -> &[ScopeStep] {
        &self.0
    }

    /// Whether the declaration sits directly in the module.
    pub fn is_module(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `inner` is this scope or lies within it: the declarations of this scope are visible from `inner`.
    pub fn encloses(&self, inner: &DeclarationScope) -> bool {
        inner.0.starts_with(&self.0)
    }

    /// What a declaration's key carries after its name when a function body, block or `switch` case encloses it, so
    /// that same-named declarations of different scopes have different keys and same-scope ones share one. A
    /// namespace is already part of the key as `N.`, and a module-level declaration has no suffix.
    pub fn local_key_suffix(&self) -> Option<std::string::String> {
        if self.0.iter().all(|step| step.kind == ScopeKind::Namespace) {
            return None;
        }
        let steps: Vec<std::string::String> =
            self.0.iter().map(|step| format!("{}{}", step.kind.tag(), step.ordinal)).collect();
        Some(format!("{LOCAL_KEY_MARK}{}", steps.join(".")))
    }
    /// Inverse of [`Self::local_key_suffix`] on a stored name (`Props@f0.b1` → `("Props", scope)`).
    pub(crate) fn parse_local_key(stored: &str) -> Option<(&str, Self)> {
        let (written, suffix) = stored.split_once(LOCAL_KEY_MARK)?;
        let steps: Option<Vec<ScopeStep>> = suffix
            .split('.')
            .map(|part| {
                let mut chars = part.chars();
                let kind = match chars.next()? {
                    'n' => ScopeKind::Namespace,
                    'f' => ScopeKind::FunctionBody,
                    'b' => ScopeKind::Block,
                    's' => ScopeKind::SwitchCase,
                    _ => return None,
                };
                let ordinal = chars.as_str().parse::<u32>().ok()?;
                Some(ScopeStep { kind, ordinal })
            })
            .collect();
        Some((written, Self(steps?)))
    }
}

/// Starts the scope suffix of a key (`Props@f0.b1`); no identifier or file path contains it.
pub const LOCAL_KEY_MARK: char = '@';

/// Strip any local scope suffix (`Row@f0` → `Row`) before emitting a name in user-facing output.
pub(crate) fn strip_local_key(name: &str) -> &str {
    name.split_once(LOCAL_KEY_MARK).map_or(name, |(written, _)| written)
}

impl ScopeKind {
    fn tag(self) -> char {
        match self {
            ScopeKind::Namespace => 'n',
            ScopeKind::FunctionBody => 'f',
            ScopeKind::Block => 'b',
            ScopeKind::SwitchCase => 's',
        }
    }
}

// ─── Source Data (collected during Phase 0-2) ─────────────────────────────────

/// Raw data collected from parsing a single file.
/// Owned data only — no AST references. Safe for rayon + arc.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SourceData {
    /// Interfaces found in this file.
    /// Key: "${absolute_file_path}:${interface_name}"
    pub interfaces: FxHashMap<std::string::String, CollectedInterface>,

    /// Type aliases found in this file.
    /// Key: "${absolute_file_path}:${type_name}"
    pub type_aliases: FxHashMap<std::string::String, CollectedTypeAlias>,

    /// Declared type parameter names for generic type alias declarations, e.g.
    /// `type Assign<T, U> = ...` records `["T", "U"]` here. Keyed identically to
    /// `type_aliases`. Absent (no entry) for the common non-generic alias — the
    /// resolver only attempts call-site substitution when an entry exists.
    pub type_alias_params: FxHashMap<std::string::String, Vec<TypeName>>,

    /// Declared type parameter names for generic interface declarations, e.g.
    /// `interface ColumnDef<TData, TValue> { ... }` records `["TData", "TValue"]`
    /// here. Keyed identically to `interfaces`. Used by the resolver to recognize
    /// a bare `TData` reference inside the interface's own body as an expected
    /// generic placeholder rather than an unresolvable type — see
    /// `resolver::chain::resolve_interface_chain`.
    pub interface_type_params: FxHashMap<std::string::String, Vec<TypeName>>,

    /// Enum-like values found in this file.
    /// Key: "${absolute_file_path}:${name}"
    pub enums: FxHashMap<std::string::String, Vec<EnumEntry>>,

    /// Flat `const X = [...] as const` array literals found in this file —
    /// e.g. `const _ButtonTypes = ['default', 'primary'] as const`, referenced
    /// via `(typeof _ButtonTypes)[number]` to build a literal union without an
    /// explicit `enum`. Deliberately separate from `enums`: unlike an enum or
    /// a cva/tv variant group, a plain array has no per-entry name to group
    /// by, and `enums` is surfaced directly in the public `ExtractionOutput`
    /// (see `pipeline::collect_public_enums`) — these arrays are resolver-
    /// internal only, never part of that output.
    /// Key: "${absolute_file_path}:${name}"
    pub const_arrays: FxHashMap<std::string::String, Vec<EnumValue>>,

    /// Component → prop type mappings found in this file.
    /// Only populated for .tsx files.
    pub component_mappings: Vec<ComponentMapping>,

    /// Import bindings in this file — local name → source
    pub imports: Vec<ImportBinding>,

    /// Re-exports from this file
    pub exports: Vec<LexedExport>,

    /// Non-fatal issues discovered while parsing this file (e.g. excessive nesting,
    /// TypeScript syntax errors). Drained into the pipeline's top-level diagnostics
    /// during `GlobalSourceData` merge — never dropped silently.
    pub diagnostics: Vec<Diagnostic>,

    /// What each generic function declared in this file returns (see [`FunctionResult`]).
    /// Key: "${absolute_file_path}:${name}"
    pub function_results: FxHashMap<std::string::String, FunctionResult>,

    /// Each declared type parameter's default (`interface DOMAttributes<T = FocusableElement>`), in declaration order,
    /// for the generic aliases and interfaces that declare at least one. Keyed as `type_alias_params` and
    /// `interface_type_params`; a reference that omits trailing arguments takes these, as TypeScript does.
    pub type_param_defaults: FxHashMap<std::string::String, Vec<Option<CollectedType>>>,

    /// The keys in `enums` that a TypeScript `enum` declaration wrote, as against an `as const` object or a variant
    /// bag, each with the scope the declaration sits in. An enum is a type of its own, not the union of its values.
    pub enum_declarations: FxHashMap<std::string::String, DeclarationScope>,

    /// The scope each type alias declaration in this file sits in. Keyed as `type_aliases`, including
    /// `DeclarationScope::local_key_suffix` for aliases in a function body, block or `switch` case. Aliases the
    /// extractor synthesizes have no entry.
    pub type_alias_scopes: FxHashMap<std::string::String, DeclarationScope>,

    /// The scope each named class in this file sits in. Keyed as the interface a class is recorded as (including
    /// `DeclarationScope::local_key_suffix` when local) when the file declares no interface or alias of its name in
    /// that scope; the first class of a key wins.
    pub class_scopes: FxHashMap<std::string::String, DeclarationScope>,

    /// The JSX elements of this file outside every component body the extractor reads facts from (pages, stories,
    /// helpers, module-level JSX), in source order (trail 405). Names only, nothing resolved. Internal evidence for the
    /// resolver: never emitted.
    pub(crate) jsx_usages: Vec<JsxUsage>,
}

/// What a generic function returns: its declared or asserted type, or a generic call stored in a returned local const.
/// The wrapper call's type arguments bind to `type_params` before its result is resolved.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionResult {
    /// The function's type parameters, which the call's type arguments bind in order.
    pub type_params: Vec<TypeName>,
    /// The declared or asserted result type, in terms of `type_params`.
    pub result: CollectedType,
    /// A generic call assigned to a local const and returned by name, when there is no explicit result type.
    pub returned_call: Option<WrapperCallee>,
    /// Where the names in `result` and `returned_call` are written: the function's body, or the scope around the
    /// function for a declared result type. A declaration local to the function is found from there.
    pub scope: DeclarationScope,
}

/// The generic function a wrapper call invokes, as the call names it, and the type arguments it passes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WrapperCallee {
    /// The called function's name as the call writes it.
    pub name: TypeName,
    /// The type arguments the call passes, in order.
    pub type_args: Vec<CollectedType>,
}

/// A collected interface declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectedInterface {
    /// Scoped key: "${file_path}:${name}". An interface in a function body, block or `switch` case has
    /// `DeclarationScope::local_key_suffix` after the name, so it is an entry of its own beside a module-level one.
    pub scoped_key: std::string::String,
    /// The interface's name.
    pub name: TypeName,
    /// Where it is declared.
    pub scope: DeclarationScope,
    /// The file that declares it.
    pub file_path: Utf8PathBuf,
    /// The props it declares itself, in declaration order; the ones it inherits come through `extends`.
    pub props: Vec<RawProp>,
    /// The interfaces and types it extends, in order.
    pub extends: Vec<ExtendsRef>,
    /// Its JSDoc description, empty when it has none.
    pub description: std::string::String,
    /// Its JSDoc tags: tag name (without the `@`) to the text after it; a `@param name` is keyed `param:name`.
    pub tags: BTreeMap<std::string::String, std::string::String>,
}

/// A raw prop — types not yet resolved to PropType.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawProp {
    /// The prop's name.
    pub name: std::string::String,
    /// Structured type collected from the AST — replaces raw string for reliable resolver access.
    pub collected_type: CollectedType,
    /// The prop is not written `name?: T`.
    pub required: bool,
    /// Its JSDoc description, empty when it has none.
    pub description: std::string::String,
    /// Its JSDoc tags: tag name (without the `@`) to the text after it; a `@param name` is keyed `param:name`.
    pub tags: BTreeMap<std::string::String, std::string::String>,
    /// Byte span in source file — used for miette diagnostics
    pub span_start: u32,
    /// The end of the span that starts at `span_start`, in bytes.
    pub span_end: u32,
}

/// An extends reference in an interface declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ExtendsRef {
    /// interface Foo extends Bar — Bar defined in SAME file
    SameFile {
        /// The extended type's name.
        name: TypeName,
        /// The type arguments it is given, in order.
        type_args: Vec<CollectedType>,
    },
    /// interface Foo extends Bar — Bar came from an import
    Imported {
        /// The name the extended type has in this file (after any `as` rename).
        local_name: TypeName,
        /// The type arguments it is given, in order.
        type_args: Vec<CollectedType>,
        /// The import specifier this name came from, if determinable
        source_specifier: Option<std::string::String>,
    },
    /// `interface Foo extends ButtonHTMLAttributes<HTMLButtonElement>`
    /// Recognized as baked-in React/DOM type — no file lookup needed
    Builtin {
        /// The built-in type's name: `ButtonHTMLAttributes`.
        name: TypeName,
        /// Resolved HTML element: "button", "input", etc.
        element: Option<std::string::String>,
        /// The type arguments it is given, in order.
        type_args: Vec<CollectedType>,
    },
}

impl CollectedType {
    /// The names of the type references in this type, in the order met and with repeats.
    pub(crate) fn referenced_names(&self) -> Vec<TypeName> {
        let names = std::cell::RefCell::new(Vec::new());
        drop(self.rename_named(&|name| {
            names.borrow_mut().push(TypeName::from(name));
            None
        }));
        names.into_inner()
    }

    /// Whether a type reference named `name` appears anywhere in this type.
    fn mentions(&self, name: &str) -> bool {
        self.referenced_names().iter().any(|referenced| referenced == name)
    }

    /// This type with each reference `rename` maps (a name with no type arguments of its own, or with them) replaced by
    /// the name it returns. A type parameter or mapped key variable that shadows a name is left alone inside its scope.
    #[must_use]
    pub(crate) fn rename_named(&self, rename: &dyn Fn(&str) -> Option<TypeName>) -> CollectedType {
        self.rename_named_with(rename, false)
    }

    /// Same as [`Self::rename_named`], but stops at [`CollectedType::AtFile`] boundaries whose inner types belong to
    /// another file or module scope.
    #[must_use]
    pub(crate) fn rename_named_in_file(&self, rename: &dyn Fn(&str) -> Option<TypeName>) -> CollectedType {
        self.rename_named_with(rename, true)
    }

    fn rename_named_with(&self, rename: &dyn Fn(&str) -> Option<TypeName>, stop_at_file: bool) -> CollectedType {
        let all = |members: &[CollectedType]| {
            members.iter().map(|m| m.rename_named_with(rename, stop_at_file)).collect::<Vec<_>>()
        };
        match self {
            CollectedType::Named { name, args } => {
                CollectedType::Named { name: rename(name).unwrap_or_else(|| name.clone()), args: all(args) }
            }
            CollectedType::Union(members) => CollectedType::Union(all(members)),
            CollectedType::Intersection(members) => CollectedType::Intersection(all(members)),
            CollectedType::Tuple(elements) => CollectedType::Tuple(
                elements
                    .iter()
                    .map(|e| CollectedTupleElement {
                        element_type: e.element_type.rename_named_with(rename, stop_at_file),
                        ..e.clone()
                    })
                    .collect(),
            ),
            CollectedType::TemplateLiteral(parts) => CollectedType::TemplateLiteral(all(parts)),
            CollectedType::Array(inner) => {
                CollectedType::Array(Box::new(inner.rename_named_with(rename, stop_at_file)))
            }
            CollectedType::Readonly(inner) => {
                CollectedType::Readonly(Box::new(inner.rename_named_with(rename, stop_at_file)))
            }
            CollectedType::KeyOf(inner) => {
                CollectedType::KeyOf(Box::new(inner.rename_named_with(rename, stop_at_file)))
            }
            CollectedType::AtFile { .. } if stop_at_file => self.clone(),
            CollectedType::AtFile { file, scope, inner } => CollectedType::AtFile {
                file: file.clone(),
                scope: scope.clone(),
                inner: Box::new(inner.rename_named_with(rename, stop_at_file)),
            },
            CollectedType::Object(fields) => CollectedType::Object(rename_fields(fields, rename, stop_at_file)),
            CollectedType::Callable { signatures, fields } => CollectedType::Callable {
                signatures: signatures
                    .iter()
                    .map(|s| {
                        let scoped =
                            |name: &str| if s.type_params.iter().any(|p| p == name) { None } else { rename(name) };
                        CollectedSignature {
                            params: s.params.iter().map(|p| p.rename_named_with(&scoped, stop_at_file)).collect(),
                            return_type: s.return_type.rename_named_with(&scoped, stop_at_file),
                            ..s.clone()
                        }
                    })
                    .collect(),
                fields: rename_fields(fields, rename, stop_at_file),
            },
            CollectedType::IndexedAccess { obj, key } => CollectedType::IndexedAccess {
                obj: Box::new(obj.rename_named_with(rename, stop_at_file)),
                key: Box::new(key.rename_named_with(rename, stop_at_file)),
            },
            CollectedType::Function { type_params, params, param_names, param_kinds, return_type } => {
                let scoped = |name: &str| if type_params.iter().any(|p| p == name) { None } else { rename(name) };
                CollectedType::Function {
                    type_params: type_params.clone(),
                    params: params.iter().map(|p| p.rename_named_with(&scoped, stop_at_file)).collect(),
                    param_names: param_names.clone(),
                    param_kinds: param_kinds.clone(),
                    return_type: Box::new(return_type.rename_named_with(&scoped, stop_at_file)),
                }
            }
            CollectedType::Conditional { check, extends_type, true_type, false_type } => CollectedType::Conditional {
                check: Box::new(check.rename_named_with(rename, stop_at_file)),
                extends_type: Box::new(extends_type.rename_named_with(rename, stop_at_file)),
                true_type: Box::new(true_type.rename_named_with(rename, stop_at_file)),
                false_type: Box::new(false_type.rename_named_with(rename, stop_at_file)),
            },
            CollectedType::Mapped { param, key_type, value_type, optional } => {
                let scoped = |name: &str| if param == name { None } else { rename(name) };
                CollectedType::Mapped {
                    param: param.clone(),
                    key_type: Box::new(key_type.rename_named_with(rename, stop_at_file)),
                    value_type: Box::new(value_type.rename_named_with(&scoped, stop_at_file)),
                    optional: *optional,
                }
            }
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
            | CollectedType::Raw(_) => self.clone(),
        }
    }
}

/// An object type's fields with [`CollectedType::rename_named`] applied to each type.
fn rename_fields(
    fields: &[CollectedObjectField],
    rename: &dyn Fn(&str) -> Option<TypeName>,
    stop_at_file: bool,
) -> Vec<CollectedObjectField> {
    fields
        .iter()
        .map(|f| CollectedObjectField {
            name: f.name.clone(),
            collected_type: f.collected_type.rename_named_with(rename, stop_at_file),
            required: f.required,
            description: f.description.clone(),
            readonly: f.readonly,
            index_key: f.index_key.as_ref().map(|key| Box::new(key.rename_named_with(rename, stop_at_file))),
            tags: f.tags.clone(),
        })
        .collect()
}

impl CollectedTypeAlias {
    /// This alias with [`CollectedType::rename_named`] applied to every type in its body.
    #[must_use]
    pub(crate) fn rename_named(&self, rename: &dyn Fn(&str) -> Option<TypeName>) -> CollectedTypeAlias {
        let all = |members: &[CollectedType]| members.iter().map(|m| m.rename_named(rename)).collect::<Vec<_>>();
        match self {
            CollectedTypeAlias::Omit { base, keys, file_path } => CollectedTypeAlias::Omit {
                base: base.rename_named(rename),
                keys: keys.rename_named(rename),
                file_path: file_path.clone(),
            },
            CollectedTypeAlias::Pick { base, keys, file_path } => CollectedTypeAlias::Pick {
                base: base.rename_named(rename),
                keys: keys.rename_named(rename),
                file_path: file_path.clone(),
            },
            CollectedTypeAlias::Partial { base, file_path } => {
                CollectedTypeAlias::Partial { base: base.rename_named(rename), file_path: file_path.clone() }
            }
            CollectedTypeAlias::Required { base, file_path } => {
                CollectedTypeAlias::Required { base: base.rename_named(rename), file_path: file_path.clone() }
            }
            CollectedTypeAlias::Union { members, file_path } => {
                CollectedTypeAlias::Union { members: all(members), file_path: file_path.clone() }
            }
            CollectedTypeAlias::Intersection { members, file_path } => {
                CollectedTypeAlias::Intersection { members: all(members), file_path: file_path.clone() }
            }
            CollectedTypeAlias::LiteralUnion { .. } => self.clone(),
            CollectedTypeAlias::Passthrough { target, file_path } => {
                CollectedTypeAlias::Passthrough { target: target.rename_named(rename), file_path: file_path.clone() }
            }
        }
    }
}

impl ExtendsRef {
    /// This reference with each type argument rewritten by `f`.
    #[must_use]
    pub fn map_type_args(&self, f: impl Fn(&CollectedType) -> CollectedType) -> ExtendsRef {
        let map = |args: &[CollectedType]| args.iter().map(&f).collect();
        match self {
            ExtendsRef::SameFile { name, type_args } => {
                ExtendsRef::SameFile { name: name.clone(), type_args: map(type_args) }
            }
            ExtendsRef::Imported { local_name, type_args, source_specifier } => ExtendsRef::Imported {
                local_name: local_name.clone(),
                type_args: map(type_args),
                source_specifier: source_specifier.clone(),
            },
            ExtendsRef::Builtin { name, element, type_args } => {
                ExtendsRef::Builtin { name: name.clone(), element: element.clone(), type_args: map(type_args) }
            }
        }
    }
}

/// A collected type alias.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CollectedTypeAlias {
    /// `Omit<Base, Keys>`. `keys` is the key expression as written (`"a" | "b"`, `keyof Other`, a `Keys` alias,
    /// `Exclude<…>`); the resolver turns it into a key set, so an alias or a substituted parameter works too.
    Omit {
        /// The type the keys are removed from.
        base: CollectedType,
        /// The keys to remove, as written.
        keys: CollectedType,
        /// The file that declares the alias.
        file_path: Utf8PathBuf,
    },
    /// `Pick<Base, Keys>`, with `keys` resolved the same way as `Omit`'s.
    Pick {
        /// The type the keys are kept from.
        base: CollectedType,
        /// The keys to keep, as written.
        keys: CollectedType,
        /// The file that declares the alias.
        file_path: Utf8PathBuf,
    },
    /// `Partial<Base>`: every prop of `base` made optional.
    Partial {
        /// The type made partial.
        base: CollectedType,
        /// The file that declares the alias.
        file_path: Utf8PathBuf,
    },
    /// `Required<Base>`: every prop of `base` made required.
    Required {
        /// The type made required.
        base: CollectedType,
        /// The file that declares the alias.
        file_path: Utf8PathBuf,
    },
    /// `type X = A | B` over types that are not all string literals.
    Union {
        /// The members in declaration order.
        members: Vec<CollectedType>,
        /// The file that declares the alias.
        file_path: Utf8PathBuf,
    },
    /// `type X = A & B`.
    Intersection {
        /// The members in declaration order.
        members: Vec<CollectedType>,
        /// The file that declares the alias.
        file_path: Utf8PathBuf,
    },
    /// `type X = 'a' | 'b'`: a union of string literals only.
    LiteralUnion {
        /// The string literal values in declaration order.
        members: Vec<std::string::String>,
        /// The file that declares the alias.
        file_path: Utf8PathBuf,
    },
    /// e.g. type Size = SomeOtherType — transparent alias
    Passthrough {
        /// The type the alias stands for.
        target: CollectedType,
        /// The file that declares the alias.
        file_path: Utf8PathBuf,
    },
}

impl CollectedTypeAlias {
    /// The file this alias was declared in — members referenced in its own body
    /// (e.g. union/intersection operands) must resolve relative to this, not
    /// whichever file happens to be consuming the alias.
    pub(crate) fn file_path(&self) -> &Utf8Path {
        match self {
            CollectedTypeAlias::Omit { file_path, .. }
            | CollectedTypeAlias::Pick { file_path, .. }
            | CollectedTypeAlias::Partial { file_path, .. }
            | CollectedTypeAlias::Required { file_path, .. }
            | CollectedTypeAlias::Union { file_path, .. }
            | CollectedTypeAlias::Intersection { file_path, .. }
            | CollectedTypeAlias::LiteralUnion { file_path, .. }
            | CollectedTypeAlias::Passthrough { file_path, .. } => file_path,
        }
    }
}

/// The source of a default value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DefaultSource {
    /// Extracted from parameter destructuring: `({ size = 'md' }: Props) => ...`
    Destructuring,
    /// Extracted from `Component.defaultProps = { size: 'md' }` assignment.
    DefaultProps,
}

/// A default value as collected by the extractor (before resolver processing).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawDefault {
    /// String representation of the default value (literal or source expression).
    pub value: std::string::String,
    /// True if `value` is a runtime expression we couldn't statically evaluate.
    pub computed: bool,
    /// Where this default came from.
    pub source: DefaultSource,
}

/// The extractor rule that recognized a component. Carried so a mapping can be explained and, later, so rules can be
/// ranked by how likely they are to be wrong. The cache encodes variants by their serialized name, so renaming one
/// changes the cache's bytes and needs a `CACHE_SCHEMA_VERSION` bump.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DetectionRule {
    /// `const Button: FC<Props> = ...`
    FcAnnotation,
    /// `forwardRef<El, Props>(...)` or a render function typed through a `ForwardRefComponent<Props>` annotation.
    ForwardRef,
    /// `declare const Button: ForwardRefExoticComponent<Props & RefAttributes<El>>`
    ForwardRefExoticDecl,
    /// `memo(...)`, `observer(...)` or any call whose first argument is a function with a typed props parameter.
    HocWrapper,
    /// `class Button extends Component<Props>`
    ClassComponent,
    /// `function Button(props: Props) {}`
    FunctionDeclaration,
    /// `export default function (props: Props) {}`, named after the file.
    AnonymousDefaultExport,
    /// `Object.assign(Root, { Item })` or a static property attached to a component.
    AttachedSubComponent,
    /// `const Button = (props: Props) => ...` or `const Button = function (props: Props) {}`: a PascalCase binding
    /// whose initializer is a synchronous function with a props-typed first parameter.
    TypedFunctionExpression,
    /// `const Button = wrapper<ButtonFactory>(...)` or `wrapper<El, ButtonProps>(...)`: a generic call whose type
    /// arguments carry the props type, chosen by shape from declarations in the same file.
    WrapperTypeArgument,
    /// `const HiddenInput = ArkCheckbox.HiddenInput`: a PascalCase member of an imported module, re-exported under a
    /// name of the project's own. Its props are the imported component's.
    ImportedMemberAlias,
    /// Detects a declared component typed as `MemoExoticComponent<(props: Props) => ReactElement>`.
    MemoExoticDecl,
    /// `const Center = chakra("div", { base: { ... } })`: a call given an intrinsic tag name and a config object,
    /// bound to a PascalCase name, with a `CenterProps` type declared in the same file. The call styles an element,
    /// and the neighbouring props type names its props.
    TaggedFactory,
    /// `const Calendar = generateCalendar<Dayjs>(config)` or `const Loader = createLoader("x")`: a PascalCase binding
    /// initialized with a call to a function whose result is a component. Its props are the props of that result.
    FactoryResult,
}

impl DetectionRule {
    /// Every rule, so a consumer such as the `schema` command can list them without a copy of its own.
    pub const ALL: [DetectionRule; 14] = [
        Self::FcAnnotation,
        Self::ForwardRef,
        Self::ForwardRefExoticDecl,
        Self::HocWrapper,
        Self::ClassComponent,
        Self::FunctionDeclaration,
        Self::AnonymousDefaultExport,
        Self::AttachedSubComponent,
        Self::TypedFunctionExpression,
        Self::WrapperTypeArgument,
        Self::ImportedMemberAlias,
        Self::MemoExoticDecl,
        Self::TaggedFactory,
        Self::FactoryResult,
    ];

    /// The name this rule has in serialized output (`detectedBy`).
    pub fn name(self) -> std::string::String {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(name)) => name,
            _ => unreachable!("a unit variant serializes as a string"),
        }
    }
}

/// One way a module exports a component (ADR 0027): under an export name, or, for a sub-component attached to an
/// exported component, through properties of that export.
///
/// `export function Card` is `Card`, `export { _Card as Card }` is `Card`, `export default Menu` is `default`, and
/// `Menu.Item = Item` beside it is `default.Item`: the path starts at the name the module exports the parent under, not
/// at the parent's local name, so a reader can follow it from the module.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ComponentExport {
    /// The export name: `default` for the default export.
    pub name: std::string::String,
    /// The properties, outermost first, through which an attached sub-component is reached from the export; empty for
    /// the export itself.
    pub members: Vec<std::string::String>,
}

impl ComponentExport {
    /// The export `name` itself.
    pub fn named(name: impl Into<std::string::String>) -> Self {
        Self { name: name.into(), members: Vec::new() }
    }

    /// The property `member` of this export: where a sub-component attached under that name is reached.
    #[must_use]
    pub fn member(&self, member: impl Into<std::string::String>) -> Self {
        let mut members = self.members.clone();
        members.push(member.into());
        Self { name: self.name.clone(), members }
    }
}

impl std::fmt::Display for ComponentExport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)?;
        for member in &self.members {
            write!(f, ".{member}")?;
        }
        Ok(())
    }
}

/// A component → prop type mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentMapping {
    /// The component's name as the extractor found it.
    pub component_name: std::string::String,
    /// The name of the type that holds its props, which the resolver looks up.
    pub props_type_name: TypeName,
    /// The type arguments given to the props type, in order.
    pub props_type_args: Vec<CollectedType>,
    /// The file that declares the component.
    pub file_path: Utf8PathBuf,
    /// The component's JSDoc description, empty when it has none.
    pub description: std::string::String,
    /// The component's JSDoc tags: tag name (without the `@`) to the text after it; a `@param name` is keyed
    /// `param:name`.
    pub tags: BTreeMap<std::string::String, std::string::String>,
    /// Byte span for diagnostics
    pub span_start: u32,
    /// The end of the span that starts at `span_start`, in bytes.
    pub span_end: u32,
    /// Default values extracted from parameter destructuring or defaultProps.
    /// Key = prop name. Populated only for implementation files (.tsx/.ts), not .d.ts.
    pub param_defaults: FxHashMap<std::string::String, RawDefault>,
    /// Which extractor rule matched.
    pub rule: DetectionRule,
    /// How its module exports it, in source order: each export name, or for a sub-component attached to an exported
    /// component the path through that export. Empty when the module does not export it.
    pub exports: Vec<ComponentExport>,
    /// For a component built by a generic call (`WrapperTypeArgument`, or a `HocWrapper` call with type arguments),
    /// that call: its result type can add props the selected props type lacks.
    pub wrapper_callee: Option<WrapperCallee>,
    /// The type parameters of the functions the declaration contains (`function ActionBar<T extends object>(props:
    /// ActionBarProps<T>)`): placeholders in the props type, not unresolvable names.
    pub type_params: Vec<TypeName>,
    /// Whether the module has a binding named `component_name` that this declares. An inline sub-component
    /// (`Parent.Sub = (props: P) => …`) and an anonymous default export (named after its file) have no binding: nothing
    /// finds them by name, and another component of the file can have the name.
    pub bound: bool,
    /// The module's binding for the component when it is not `component_name`: the extractor names a component its
    /// module exports under one other name by that export, and the binding is what the module's own code, and a
    /// `typeof` in another module reached through the export, find it by. Read it with [`Self::binding_name`].
    pub local_name: Option<std::string::String>,
    /// What the component's own function body does with its props (trail 405); `None` when the declaration holds no
    /// function of its own. Internal evidence for the resolver: never emitted.
    pub(crate) body: Option<BodyFacts>,
    /// For a component a factory call builds, the props the call's own arguments give it (`extractor::factory_props`):
    /// the annotated props type of the render function it is given, or the variant keys of the style recipe it is
    /// given. The resolver adds those its props type lacks.
    pub(crate) factory_props: Option<CollectedType>,
    /// The type parameters of that render function (`<T,>(props: { v: T }) => ...`). They are in scope for
    /// `factory_props` only, never for the callee's result type, where the same name may be a module-level declaration.
    pub(crate) factory_type_params: Vec<TypeName>,
}

/// What a component's function body does with its props, read from the syntax alone (`extractor::body_facts`). Facts
/// only: no judgement of relevance or forwarding is made where they are collected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BodyFacts {
    /// The props the function reads, in first-read order: the keys destructured from the props object (in the
    /// parameter or the body), and the keys of member reads on it or a rest binding (`props.x`, `props?.['x']`,
    /// `rest.x`). Complete only when `handed_on` is false: a handed-on object can be read anywhere.
    pub(crate) reads: Vec<std::string::String>,
    /// Every rest binding destructured from the props object or from another rest binding (`...rest`), in the order
    /// they are reached.
    pub(crate) rests: Vec<std::string::String>,
    /// Every JSX element the body writes, in source order, nested components' excepted.
    pub(crate) elements: Vec<JsxElementFact>,
    /// Whether the props object or a rest binding is used in any way other than a member read with a literal key, a
    /// destructuring, or a JSX spread: passed to a call, stored, returned and so on (`extractor::body_facts`). When it
    /// is, `reads` is a lower bound. A JSX spread of either is an element's attribute, not an escape.
    pub(crate) handed_on: bool,
}

/// One JSX element a component body writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JsxElementFact {
    /// The element's tag.
    pub(crate) tag: JsxTag,
    /// Its attributes in source order, so a named attribute's place before or after a spread is kept.
    pub(crate) attributes: Vec<JsxAttributeFact>,
}

/// A JSX tag, by the JSX rule: a lowercase first letter, a dash or a namespace makes it intrinsic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum JsxTag {
    /// A host element: `div`, `my-element`, `svg:path`.
    Intrinsic(std::string::String),
    /// A component named by an identifier: `Button`.
    Identifier(std::string::String),
    /// A component reached through a member path: `chakra.button`.
    Member(std::string::String),
    /// A component tag, or member path, whose first name a binding of an inner scope binds (a parameter, `const Item =
    /// props.as`, an inner function or class): it is not the module's binding of that name.
    Scoped(std::string::String),
}

/// One attribute of a JSX element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum JsxAttributeFact {
    /// `name={value}`, with the prop the value is when it is exactly one of the component's own: a destructured name,
    /// `props.x` or `rest.x`.
    Named {
        /// The attribute's name.
        name: std::string::String,
        /// The component's prop the value is, if it is exactly one.
        prop: Option<std::string::String>,
    },
    /// `{...value}`.
    Spread(SpreadOf),
}

/// A JSX element outside every component body: its tag and its attributes' names in source order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct JsxUsage {
    /// The element's tag.
    pub(crate) tag: JsxTag,
    /// Its attributes in source order.
    pub(crate) attributes: Vec<JsxUsageAttribute>,
}

/// One attribute of a [`JsxUsage`], by name only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum JsxUsageAttribute {
    /// `name=…`.
    Named(std::string::String),
    /// `{...value}`.
    Spread,
}

/// What a JSX spread attribute spreads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SpreadOf {
    /// The first parameter, whole.
    Props,
    /// The rest binding of the destructured first parameter.
    Rest,
    /// Any other expression.
    Other,
}

impl ComponentMapping {
    /// A mapping with no type arguments, documentation or parameter defaults; add them with the `with_*` methods.
    pub fn new(
        component_name: std::string::String,
        props_type_name: TypeName,
        file_path: Utf8PathBuf,
        span_start: u32,
        span_end: u32,
        rule: DetectionRule,
    ) -> Self {
        Self {
            component_name,
            props_type_name,
            props_type_args: Vec::new(),
            file_path,
            description: std::string::String::new(),
            tags: BTreeMap::new(),
            span_start,
            span_end,
            param_defaults: FxHashMap::default(),
            rule,
            exports: Vec::new(),
            wrapper_callee: None,
            type_params: Vec::new(),
            bound: rule != DetectionRule::AttachedSubComponent,
            local_name: None,
            body: None,
            factory_props: None,
            factory_type_params: Vec::new(),
        }
    }

    /// The name the module's code gives the component: what a lookup of the declaration by name asks for.
    pub fn binding_name(&self) -> &str {
        self.local_name.as_deref().unwrap_or(&self.component_name)
    }

    /// Whether this is the component the module's binding `name` declares. An inline sub-component
    /// (`Parent.Name = (props: P) => …`) or an anonymous default export has the name but no binding, and another
    /// component can have the binding.
    pub fn is_binding_named(&self, name: &str) -> bool {
        self.bound && self.component_name == name
    }

    /// Marks the component as no binding of the module: it is told apart by where it starts, not by its name.
    #[must_use]
    pub fn without_binding(mut self) -> Self {
        self.bound = false;
        self
    }

    /// Whether its module exports it, directly or as a sub-component attached to an exported component.
    pub fn exported(&self) -> bool {
        !self.exports.is_empty()
    }

    /// The mapping of no component, for a question about a type asked mid-walk (what a named type's props are, for a
    /// property read): it has no parameter defaults, wrapper call or type parameters of its own to bring.
    pub(crate) fn of_no_component(file_path: &camino::Utf8Path) -> Self {
        Self::new(
            std::string::String::new(),
            TypeName::default(),
            file_path.to_owned(),
            0,
            0,
            DetectionRule::FunctionDeclaration,
        )
    }

    /// Records the generic call that built the component.
    #[must_use]
    pub fn with_wrapper_callee(mut self, callee: WrapperCallee) -> Self {
        self.wrapper_callee = Some(callee);
        self
    }

    /// Sets the type arguments given to the props type.
    #[must_use]
    pub fn with_props_type_args(mut self, props_type_args: Vec<CollectedType>) -> Self {
        self.props_type_args = props_type_args;
        self
    }

    /// Sets the component's JSDoc description and tags.
    #[must_use]
    pub fn with_doc(
        mut self,
        description: std::string::String,
        tags: BTreeMap<std::string::String, std::string::String>,
    ) -> Self {
        self.description = description;
        self.tags = tags;
        self
    }

    /// Sets the default values read from the component's parameter destructuring or `defaultProps`.
    #[must_use]
    pub fn with_param_defaults(mut self, param_defaults: FxHashMap<std::string::String, RawDefault>) -> Self {
        self.param_defaults = param_defaults;
        self
    }
}

// ─── Import/Export Types ───────────────────────────────────────────────────────

/// An import binding found in a source file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportBinding {
    /// Local name as used in this file (after `as` rename)
    pub local_name: TypeName,
    /// Original exported name
    pub exported_name: TypeName,
    /// Import specifier: "@radix-ui/react-button", "./types", etc.
    pub specifier: std::string::String,
    /// true for `import type { ... }`
    pub is_type_only: bool,
}

/// An export found in a source file — classified for re-export tracking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LexedExport {
    /// `export { Foo }` or `export { Foo as Bar }` from "./types"
    ReExportNamed {
        /// The name this file exports it under (`Bar` in `export { Foo as Bar }`).
        local_name: std::string::String,
        /// The name the source module exports it under (`Foo`).
        source_name: std::string::String,
        /// The module it comes from: `"./types"`.
        source_specifier: std::string::String,
        /// The export is `export type { ... }`.
        is_type_only: bool,
    },
    /// `export * from "./types"`
    ReExportAll {
        /// The module whose exports are re-exported.
        source_specifier: std::string::String,
        /// The export is `export type * from ...`.
        is_type_only: bool,
    },
    /// `export * as Ns from "./types"`
    ReExportNamespace {
        /// The namespace name the module is exported as (`Ns`).
        namespace: std::string::String,
        /// The module re-exported as the namespace.
        source_specifier: std::string::String,
    },
    /// `export interface Foo { }` / `export type Bar = ...` / `export const X` / `export { Base as Foo }`
    LocalDeclaration {
        /// The exported name.
        name: std::string::String,
        /// The export is type-only: it names a type and has no runtime value.
        is_type_only: bool,
        /// The declaration's own name when it is exported under another (`Base` in `export { Base as Foo }`).
        declared_as: Option<std::string::String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    // The exhaustive match stops compiling when a variant is added, which points at `ALL`.
    #[test]
    fn detection_rule_all_lists_every_variant_once() {
        fn index(rule: DetectionRule) -> usize {
            match rule {
                DetectionRule::FcAnnotation => 0,
                DetectionRule::ForwardRef => 1,
                DetectionRule::ForwardRefExoticDecl => 2,
                DetectionRule::HocWrapper => 3,
                DetectionRule::ClassComponent => 4,
                DetectionRule::FunctionDeclaration => 5,
                DetectionRule::AnonymousDefaultExport => 6,
                DetectionRule::AttachedSubComponent => 7,
                DetectionRule::TypedFunctionExpression => 8,
                DetectionRule::WrapperTypeArgument => 9,
                DetectionRule::ImportedMemberAlias => 10,
                DetectionRule::MemoExoticDecl => 11,
                DetectionRule::TaggedFactory => 12,
                DetectionRule::FactoryResult => 13,
            }
        }
        let indexes: Vec<usize> = DetectionRule::ALL.iter().map(|rule| index(*rule)).collect();
        assert_eq!(indexes, (0..14).collect::<Vec<_>>());
        assert_eq!(DetectionRule::FactoryResult.name(), "factoryResult");
    }

    // CollectedType's own Serialize/Deserialize never actually calls into
    // CollectedObjectField's impl (to_json_value/from_json_value build fields
    // manually), so this exercises CollectedObjectField's own impl directly —
    // the only way anything would ever actually invoke it. rmp_serde's default
    // (non-named) encoding writes structs POSITIONALLY (as a MessagePack array,
    // not a map of field names), which requires a Deserialize impl to handle
    // `visit_seq`, not just `visit_map`.
    #[test]
    fn collected_object_field_round_trips_through_rmp_serde_positional_encoding() {
        let field = CollectedObjectField {
            name: "label".to_owned(),
            collected_type: CollectedType::String,
            required: true,
            description: "the label".to_owned(),
            readonly: false,
            index_key: None,
            tags: Default::default(),
        };

        let bytes = rmp_serde::to_vec(&field).expect("serialization should succeed");
        let round_tripped: CollectedObjectField =
            rmp_serde::from_slice(&bytes).expect("deserialization should succeed for rmp_serde's positional encoding");

        assert_eq!(round_tripped.name, "label");
        assert!(round_tripped.required);
        assert_eq!(round_tripped.description, "the label");
    }

    // ── SPEC-TYPES-001 AC-004B: CollectedType's manual serde impls
    // (to_json_value/from_json_value) round-trip a composite shape, not just
    // leaf variants.

    #[test]
    fn union_of_composite_members_round_trips_exactly() {
        // CollectedType has no PartialEq — compare via re-serialization instead.
        let original = CollectedType::Union(vec![
            CollectedType::StringLiteral("a".into()),
            CollectedType::Array(Box::new(CollectedType::Number)),
            CollectedType::Object(vec![CollectedObjectField {
                name: "x".to_owned(),
                collected_type: CollectedType::Boolean,
                required: true,
                description: String::new(),
                readonly: false,
                index_key: None,
                tags: Default::default(),
            }]),
        ]);
        let json = original.to_json_value();
        let restored = CollectedType::from_json_value(&json).expect("deserialize");
        assert_eq!(restored.to_json_value(), json, "round-tripped value must re-serialize identically");
    }

    #[test]
    fn a_function_type_round_trips_its_parameter_kinds_and_prints_them() {
        let original = CollectedType::Function {
            type_params: vec![],
            params: vec![
                CollectedType::String,
                CollectedType::Number,
                CollectedType::Array(Box::new(CollectedType::Boolean)),
            ],
            param_names: vec![Some("a".into()), Some("b".into()), Some("rest".into())],
            param_kinds: vec![ParamKind::Required, ParamKind::Optional, ParamKind::Rest],
            return_type: Box::new(CollectedType::Void),
        };
        let json = original.to_json_value();
        assert_eq!(json["fn"]["kinds"], serde_json::json!([0, 1, 2]));
        let restored = CollectedType::from_json_value(&json).expect("deserialize");
        assert_eq!(restored.to_json_value(), json);
        assert_eq!(restored.to_raw_string(), "(a: string, b?: number, ...rest: boolean[]) => void");
    }

    #[test]
    fn a_function_type_written_before_the_kinds_existed_reads_as_all_required() {
        let json = serde_json::json!({ "fn": { "tp": [], "p": [{ "str": null }], "names": ["a"], "r": "void" } });
        let restored = CollectedType::from_json_value(&json).expect("deserialize");
        let CollectedType::Function { param_kinds, .. } = restored else { panic!("expected a function") };
        assert!(param_kinds.is_empty());
    }

    // ── SPEC-TYPES-001 AC-004D: from_json_value on a number/bool/null, and on
    // an object matching no recognized shape key, returns Ok(Raw(v.to_string())).

    #[test]
    fn from_json_value_on_number_bool_null_and_unrecognized_object_returns_raw() {
        for v in [serde_json::json!(42), serde_json::json!(true), serde_json::Value::Null] {
            let result = CollectedType::from_json_value(&v).expect("should not error");
            match result {
                CollectedType::Raw(s) => assert_eq!(s, v.to_string(), "input was {v}"),
                other => panic!("expected Raw for input {v}, got {other:?}"),
            }
        }

        let unrecognized = serde_json::json!({"notAKnownShapeKey": 1});
        let result = CollectedType::from_json_value(&unrecognized).expect("should not error");
        match result {
            CollectedType::Raw(s) => assert_eq!(s, unrecognized.to_string()),
            other => panic!("expected Raw, got {other:?}"),
        }
    }

    // ── SPEC-TYPES-001 AC-004D2: from_json_value on each of the eleven
    // recognized strings returns the correspondingly-named unit variant; any
    // other string returns Ok(Raw(that string's own contents, unquoted)).

    #[test]
    fn from_json_value_recognized_strings_map_to_unit_variants() {
        // All 11 tags AC-004D2 enumerates — a prior version of this test only
        // covered 5, and the loop structure made it LOOK exhaustive while
        // silently skipping "null"/"undef"/"any"/"never"/"unknown"/"void".
        let cases: &[(&str, &str)] = &[
            ("str", "String"),
            ("num", "Number"),
            ("bool", "Boolean"),
            ("null", "Null"),
            ("undef", "Undefined"),
            ("any", "Any"),
            ("never", "Never"),
            ("unknown", "Unknown"),
            ("void", "Void"),
            ("bigint", "BigInt"),
            ("symbol", "Symbol"),
        ];
        for (tag, expected) in cases {
            let v = serde_json::json!(tag);
            let result = CollectedType::from_json_value(&v).expect("should not error");
            let debug = format!("{result:?}");
            assert_eq!(debug, *expected, "tag was {tag}");
        }
    }

    #[test]
    fn from_json_value_unrecognized_string_returns_raw_unquoted_contents() {
        let v = serde_json::json!("foo");
        let result = CollectedType::from_json_value(&v).expect("should not error");
        match result {
            CollectedType::Raw(s) => assert_eq!(s, "foo", "expected unquoted contents, not v.to_string()"),
            other => panic!("expected Raw, got {other:?}"),
        }
    }

    // ── SPEC-TYPES-001 AC-004E: a non-object element inside the "obj" array
    // is an Err — each element must be an object.

    #[test]
    fn from_json_value_obj_array_with_a_non_object_element_errs() {
        let v = serde_json::json!({"obj": [1]});
        assert!(CollectedType::from_json_value(&v).is_err());
    }

    // ── A malformed cache entry (corrupted "obj" field missing its own
    // "name") must surface as a deserialize error, not silently become a
    // plausible-looking empty-string prop name — see the fix's doc comment
    // at the "obj" match arm.

    #[test]
    fn from_json_value_obj_field_missing_name_errs() {
        let v = serde_json::json!({"obj": [{"t": "str", "req": true, "desc": "d"}]});
        assert!(
            CollectedType::from_json_value(&v).is_err(),
            "an object field with no 'name' key must be rejected, not silently default to an empty name"
        );
    }

    #[test]
    fn from_json_value_obj_field_with_a_non_string_name_errs() {
        let v = serde_json::json!({"obj": [{"name": 42, "t": "str", "req": true, "desc": "d"}]});
        assert!(CollectedType::from_json_value(&v).is_err(), "a non-string 'name' must be rejected");
    }

    #[test]
    fn from_json_value_obj_field_with_a_valid_name_still_round_trips() {
        // Regression guard: the fix above must not break the normal path.
        let v = serde_json::json!({"obj": [{"name": "label", "t": "str", "req": true, "desc": "d"}]});
        let restored = CollectedType::from_json_value(&v).expect("a well-formed object field must still parse");
        match restored {
            CollectedType::Object(fields) => {
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].name, "label");
                assert!(fields[0].required);
            }
            other => panic!("expected Object, got {other:?}"),
        }
    }

    #[test]
    fn nan_number_literal_round_trips_as_nan_not_raw() {
        let original = CollectedType::NumberLiteral(f64::NAN);
        let json = original.to_json_value();
        let restored = CollectedType::from_json_value(&json).expect("deserialize");

        match restored {
            CollectedType::NumberLiteral(n) => assert!(n.is_nan(), "expected NaN to survive the round-trip, got {n}"),
            other => panic!("expected NumberLiteral, got {other:?}"),
        }
    }

    #[test]
    fn infinity_number_literal_round_trips_as_infinity() {
        let original = CollectedType::NumberLiteral(f64::INFINITY);
        let json = original.to_json_value();
        let restored = CollectedType::from_json_value(&json).expect("deserialize");

        match restored {
            CollectedType::NumberLiteral(n) => assert_eq!(n, f64::INFINITY),
            other => panic!("expected NumberLiteral, got {other:?}"),
        }
    }

    #[test]
    fn negative_infinity_number_literal_round_trips_as_negative_infinity() {
        let original = CollectedType::NumberLiteral(f64::NEG_INFINITY);
        let json = original.to_json_value();
        let restored = CollectedType::from_json_value(&json).expect("deserialize");

        match restored {
            CollectedType::NumberLiteral(n) => assert_eq!(n, f64::NEG_INFINITY),
            other => panic!("expected NumberLiteral, got {other:?}"),
        }
    }

    #[test]
    fn finite_number_literal_still_round_trips_normally() {
        let original = CollectedType::NumberLiteral(42.5);
        let json = original.to_json_value();
        let restored = CollectedType::from_json_value(&json).expect("deserialize");

        match restored {
            CollectedType::NumberLiteral(n) => assert_eq!(n, 42.5),
            other => panic!("expected NumberLiteral, got {other:?}"),
        }
    }

    #[test]
    fn a_records_made_up_key_variable_prints_as_a_valid_identifier() {
        let mapped = |param: &str| CollectedType::Mapped {
            param: param.into(),
            key_type: Box::new(CollectedType::Named { name: "Keys".into(), args: vec![] }),
            value_type: Box::new(CollectedType::String),
            optional: None,
        };
        assert_eq!(mapped(MADE_UP_KEY_VARIABLE).to_raw_string(), "{ [P in Keys]: string }");
        assert_eq!(mapped("K").to_raw_string(), "{ [K in Keys]: string }");
    }

    #[test]
    fn a_made_up_key_variable_avoids_the_names_its_value_uses() {
        let mapped = |value: &str| CollectedType::Mapped {
            param: MADE_UP_KEY_VARIABLE.into(),
            key_type: Box::new(CollectedType::Named { name: "Keys".into(), args: vec![] }),
            value_type: Box::new(CollectedType::Named { name: value.into(), args: vec![] }),
            optional: None,
        };
        assert_eq!(mapped("P").to_raw_string(), "{ [K in Keys]: P }");
        assert_eq!(mapped("K").to_raw_string(), "{ [P in Keys]: K }");
    }
}
