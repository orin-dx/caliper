//! A checker type converted to [`PropType`] from the checker's structured answers: type flags, a union's members, a
//! reference's type arguments, a tuple's element flags, an object's properties, index and call signatures, an alias's
//! symbol and arguments. The printed type (`typeToString`) names things for display and for the two facts the
//! structure does not state (see [`crate::printed`]); no shape is read from it.
//!
//! The conversion of a type is a function of the type, how deep it sits and which instantiations enclose it, never of
//! the order the checker was asked in, so the memo can be keyed by the checker's type handle (valid inside one
//! snapshot) without making the output depend on query order. A handle is also what tells one instantiation from
//! another while a type is being expanded (`Box<Box<string>>` is two instantiations of one declaration): only its
//! equality is read, inside one conversion, so the answer does not depend on the numbers. The recursion marker that
//! results is named by the declaration (the alias or interface) and holds no handle. The memo is keyed by the enclosing
//! instantiations a conversion actually asked about, not by all of them (see [`State::memo`]).
//!
//! Every descent into the parts of a type (members, properties, elements, holes) passes [`Converter::enter`], which
//! decides before anything is fetched or converted whether the type is an enclosing instantiation (a back-reference),
//! sits too deep, or is too wide.
//!
//! What stays a name instead of an expansion, the named boundary: an object type declared in a dependency
//! (`node_modules`) or an interface or class of the TypeScript lib (`Date`, `HTMLElement`, `Promise<T>`), with its type
//! arguments; a function type is always expanded, since its parameters are what a reader wants. The lib's type-level
//! utilities (`Partial`, `Pick`, `Omit`, `Record`) are evaluated, not named: their result is the type, unless it is
//! wider than the budget and what it applies to has a name (see [`Converter::over_budget`]). A dependency's union of
//! literals is expanded too, since its members are the values a control offers. What the caps cut is a typed
//! [`PropType::Truncated`], never the checker's text standing in as a name. The width of an object counts only the
//! members the project did not declare: its own are listed whole.

use std::borrow::Borrow;
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use caliper_docgen_core::react_types::{html_element_for, html_element_from_type_arg, is_intrinsic_tag};
use caliper_docgen_core::types::semantic::{SemanticProp, degraded_type, unresolved_type};
use caliper_docgen_core::types::{
    BigIntValue, CallSignature, EnumMemberValue, FunctionParam, ObjectField, OpaqueReason, PropType,
    SignatureKind as Kind, TemplatePart, TruncationLimit, TupleElement, TupleElementKind, TupleLabel,
};
use rustc_hash::FxHashMap;

use crate::asked::Answers;
use crate::declared::Declared;
use crate::printed::{Marker, SignatureMarkers, signature_markers, tuple_labels};
use crate::rpc::{
    CallError, CompactSymbol, IndexInfo, ObjectMembers, Rpc, SignatureInfo, SignatureKind, SymbolInfo, SymbolRef,
    TypeInfo, decode, flag,
};
use serde_json::value::RawValue;

/// Nesting past which an object, union or intersection is cut with [`TruncationLimit::Depth`].
const MAX_DEPTH: u8 = 5;
/// The most properties an object type lists at the top (a prop's own type) and below it that the project did not declare
/// itself (see [`is_own`]): what it declared is never cut.
const MAX_FIELDS: [usize; 2] = [100, 40];
/// The most members a union or intersection lists at the top and below it.
const MAX_MEMBERS: [usize; 2] = [500, 120];
/// The most types one converted type holds, itself and every type inside it counted ([`past_size_budget`]): a type with
/// more is cut with [`TruncationLimit::Depth`] where it is converted, and the memo keeps the cut form. The caps above
/// bound each object, union and intersection, but not what the project declared itself (see [`is_own`]), so a style
/// system in the project's own source (Chakra's `SystemStyleObject`: about 700 properties, each a value or an object
/// of 130 conditions) expanded to 25 MB of JSON per prop and 42 GB of memory for one extract.
///
/// What is enforced is this count (18,724 types), not a byte size. It is chosen so that no type under 256 KiB of JSON
/// is ever cut: a type in the output is a JSON object with at least a `kind` (`{"kind":"any"}`, 14 bytes, is the
/// smallest), so a type of more than this many types is more than 256 KiB. On real projects a type averages about 40
/// bytes, so the cut falls near 0.75 MB of JSON: Chakra's largest prop type left whole is 732 KB. The largest prop
/// type of Mantine's core is 196 KB; Chakra's style props were 25 MB. The cut is reported as a depth truncation, since
/// a limit kind of its own would change the output schema.
const MAX_SIZE: usize = 256 * 1024 / MIN_TYPE_BYTES;
/// How many properties of an object [`Converter::fields`] converts at once before it checks the size budget.
const FIELD_CHUNK: usize = 64;
/// The fewest bytes one type takes in the JSON output: `{"kind":"any"}`.
const MIN_TYPE_BYTES: usize = 14;
// One type past the budget is more than 256 KiB.
const _: () = assert!((MAX_SIZE + 1) * MIN_TYPE_BYTES > 256 * 1024);
/// How many of React's tag names (see [`is_tag`]) a union has to list to be React's `ElementType` (`JSX.IntrinsicElements`
/// has over 170): the tag names are the one part of it that no declaration identifies.
const MIN_INTRINSIC_TAGS: usize = 100;
/// The lib's utility aliases that keep the properties of the type they are applied to, and so can stand for it.
const UTILITIES: [&str; 5] = ["Omit", "Pick", "Partial", "Required", "Readonly"];

/// What a descent found at [`Converter::enter`].
enum Gate<T> {
    /// The type is not expanded: it is a back-reference, or a cap cut it.
    Stop(PropType),
    /// The parts of the type, and the context to convert them in.
    Open { parts: T, inner: Cx },
}

type Converted<'a> = Pin<Box<dyn Future<Output = Result<PropType, CallError>> + Send + 'a>>;

/// What an object's members are known as when its type is entered.
enum Listed {
    /// The checker was asked for them.
    Members(ObjectMembers),
    /// How many properties an earlier map over the same keys had, none of them the project's (see [`State::maps`]). It
    /// is only handed out where that is more than the budget allows, so the type is cut and no list is needed.
    Counted(usize),
}

/// What [`Converter::over_budget`] reads of the members of an object it cuts.
struct Excess {
    /// The type has call or construct signatures.
    signatures: bool,
    /// How many of its properties the project did not declare.
    outside: usize,
    /// The properties the project declared.
    own: Vec<SymbolInfo>,
    indexes: Vec<IndexInfo>,
}

impl Excess {
    fn of(members: ObjectMembers) -> Self {
        let ObjectMembers { calls, constructs, properties, indexes } = members;
        let (own, outside): (Vec<SymbolInfo>, Vec<SymbolInfo>) = properties.into_iter().partition(is_own);
        Excess { signatures: !calls.is_empty() || !constructs.is_empty(), outside: outside.len(), own, indexes }
    }

    fn counted(outside: usize) -> Self {
        Excess { signatures: false, outside, own: Vec::new(), indexes: Vec::new() }
    }
}

/// What a map is remembered by: its constraint, as the checker's type handle, and the symbol that declares it.
type MapKey = (u64, CompactSymbol);

/// The key of a mapped type whose property count another map over the same keys can answer for: one no name stands for
/// (an alias's arguments, `Partial<A>`, are what its properties come from, and the key holds none), with no `as` clause
/// (which would rename the keys).
fn map_key(info: &TypeInfo, origin: Option<&Origin>) -> Option<MapKey> {
    if origin.is_some() || info.object_flags & flag::OBJECT_MAPPED == 0 || info.name_type.is_some() {
        return None;
    }
    Some((info.constraint_type?, info.symbol.clone()?))
}

/// The number of properties of a map's listed members to remember, when the cut of another map over the same keys needs
/// no more of them: the project declared none, so none is listed, and the map has no signature and no index signature,
/// whose types are another map's own.
fn settled_count(members: &ObjectMembers) -> Option<usize> {
    let bare = members.calls.is_empty() && members.constructs.is_empty() && members.indexes.is_empty();
    (bare && members.properties.iter().all(|property| !is_own(property))).then_some(members.properties.len())
}

/// Where a type sits: how deep, and which named instantiations (an alias or interface with its type arguments, as the
/// checker's type handle) enclose it, outermost first.
#[derive(Debug, Clone, Default)]
pub(crate) struct Cx {
    depth: u8,
    enclosing: Arc<Vec<u64>>,
    /// The conversion this context belongs to, which records which enclosing instantiations it asks about. `None` at
    /// the roots.
    frame: Option<Arc<Frame>>,
    /// The walk the type is converted in: one per [`Converter::convert_roots`], which converts one type after another,
    /// so a walk waits for at most one other conversion at a time ([`Flights`]).
    walk: u64,
}

/// What one conversion has asked of the instantiations enclosing it, kept to build its memo entry (see
/// [`State::memo`]).
#[derive(Debug)]
struct Frame {
    /// How many instantiations enclosed the type when its conversion began: those below this are the outer context, the
    /// rest were opened by the conversion itself.
    base: usize,
    asked: Mutex<Asked>,
}

#[derive(Debug, Default)]
struct Asked {
    /// The handles this conversion's own gate compared against its enclosing instantiations.
    ids: Vec<u64>,
    /// The sets asked by the conversions of its parts, each with the instantiations this conversion had opened by then:
    /// those were answered inside it and do not depend on its outer context.
    parts: Vec<(Arc<[u64]>, Vec<u64>)>,
}

impl Frame {
    fn new(base: usize) -> Self {
        Frame { base, asked: Mutex::default() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Asked> {
        self.asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ask(&self, id: u64) {
        self.lock().ids.push(id);
    }

    /// A part of this conversion was converted (or recalled) under `enclosing`, having asked about `asked`.
    fn absorb(&self, asked: &Arc<[u64]>, enclosing: &[u64]) {
        if !asked.is_empty() {
            self.lock().parts.push((asked.clone(), enclosing.get(self.base..).unwrap_or_default().to_vec()));
        }
    }

    /// Every handle the conversion asked about whose answer came from outside it: sorted, once each.
    fn finish(&self) -> Arc<[u64]> {
        let asked = self.lock();
        let mut ids = asked.ids.clone();
        for (part, opened) in &asked.parts {
            ids.extend(part.iter().copied().filter(|id| !opened.contains(id)));
        }
        ids.sort_unstable();
        ids.dedup();
        ids.into()
    }
}

impl Cx {
    /// The context of what a name carries, its type arguments: one level down. Each argument is converted on its own
    /// and passes [`Converter::enter`] if it has parts.
    fn argument(&self) -> Cx {
        Cx {
            depth: self.depth.saturating_add(1),
            enclosing: self.enclosing.clone(),
            frame: self.frame.clone(),
            walk: self.walk,
        }
    }

    /// The context of the parts of a type that [`Converter::enter`] has admitted. Only a named instance is kept, since
    /// only a name can be pointed back to.
    fn below(&self, instance: Option<u64>) -> Cx {
        let mut enclosing = self.enclosing.clone();
        if let Some(id) = instance
            && !enclosing.contains(&id)
        {
            let mut grown = (*enclosing).clone();
            grown.push(id);
            enclosing = Arc::new(grown);
        }
        Cx { depth: self.depth.saturating_add(1), enclosing, frame: self.frame.clone(), walk: self.walk }
    }

    /// Whether `id` is an instantiation being expanded around the type. The conversion in progress is recorded to have
    /// asked, whichever the answer.
    fn encloses(&self, id: u64) -> bool {
        if let Some(frame) = &self.frame {
            frame.ask(id);
        }
        self.enclosing.contains(&id)
    }

    fn limit<const N: usize>(&self, limits: [usize; N]) -> usize {
        limits[usize::from(self.depth > 0).min(N - 1)]
    }
}

/// The classes and interfaces a mapped type copies members from ([`Converter::mapped_sources`]).
#[derive(Debug, Default)]
struct MappedSources {
    /// Those whose every member it keeps.
    whole: Vec<TypeInfo>,
    /// Those whose members it copies as a generated key set.
    generated: Vec<TypeInfo>,
}

/// What [`Converter::composes`] found in a props type.
pub(crate) struct Composed {
    /// The `@types/react` types it is made of, by name; `None` when the checker could not tell.
    pub(crate) names: Option<Vec<String>>,
    /// The classes and interfaces it reaches whole, by name and file as the checker keys them.
    pub(crate) whole: Vec<(String, String)>,
    /// The interfaces a mapped type in it copies as a generated key set.
    pub(crate) generated: Vec<(String, String)>,
    /// For each of `whole` with any, the keys the `Omit`s on the way to it remove ([`Converter::with_keys`]).
    pub(crate) omits: Vec<(String, String, Arc<[String]>)>,
    /// Each element attribute type it keeps every member of.
    pub(crate) react: Vec<ReactLayer>,
}

/// An element attribute type a props type keeps every member of, as (name, file, element, omitted keys).
pub(crate) type ReactLayer = (String, String, String, Arc<[String]>);

/// A future a recursive walk boxes.
type Boxed<'a, T> = Pin<Box<dyn Future<Output = Result<T, CallError>> + Send + 'a>>;

/// What declares a type: the alias it was written through, else its interface or class.
#[derive(Debug, Clone)]
struct Origin {
    name: String,
    /// The declaring file as the checker keys it (lower-cased path).
    file: String,
    alias: bool,
}

impl Origin {
    fn of(symbol: &SymbolInfo, alias: bool) -> Self {
        let declaration = symbol.declarations.first().map(String::as_str);
        Origin {
            name: symbol.name.clone(),
            file: declaration.map(|declaration| declared_in(declaration).to_string()).unwrap_or_default(),
            alias,
        }
    }

    fn in_dependency(&self) -> bool {
        file_in_dependency(&self.file)
    }

    fn in_lib(&self) -> bool {
        file_in_lib(&self.file)
    }

    fn in_react(&self) -> bool {
        self.file.contains("/@types/react/")
    }

    /// Whether the name stands for the type: declared in a dependency, or an interface or class of the lib. An alias
    /// of the lib is a type-level function (`Partial<T>`), and its result is the type.
    fn is_boundary(&self) -> bool {
        // The lib may itself sit under `node_modules` (`typescript/lib`, `@tsrs/<platform>`).
        if self.in_lib() { !self.alias } else { self.in_dependency() }
    }

    /// The React type that PropType holds as a terminal, found by the declaration and not by how it prints.
    /// `ReactElement` and `JSX.Element` are not `ReactNode`, which also admits strings, numbers and `null`: they keep
    /// their names ([`Self::name`]).
    fn react_terminal(&self) -> Option<PropType> {
        if !self.in_react() {
            return None;
        }
        match (self.name.as_str(), self.alias) {
            ("ReactNode", true) => Some(PropType::ReactNode),
            ("ElementType", true) => Some(PropType::ElementType),
            ("CSSProperties", false) => Some(PropType::CssProperties),
            _ => None,
        }
    }

    /// The name a reference to the type is given. React's `JSX.Element` is named through its namespace: the checker's
    /// `Element` is also the DOM's (which `@types/react` declares empty in `global.d.ts` for a program without it).
    fn name(&self) -> String {
        if self.in_react() && !self.alias && self.name == "Element" && !self.file.ends_with("/global.d.ts") {
            return "JSX.Element".to_string();
        }
        self.name.clone()
    }
}

/// Whether a union member is a tag of React's `JSX.IntrinsicElements`: a string literal (not an enum member) whose value
/// that table lists. A literal the checker gave no value for is not one, so it is kept beside the terminal.
fn is_tag(member: &TypeInfo) -> bool {
    member.flags & flag::STRING_LITERAL != 0
        && member.flags & flag::ENUM_LITERAL == 0
        && member.value.as_ref().and_then(|value| value.as_str()).is_some_and(is_intrinsic_tag)
}

/// Whether the checker states the base types of this type in its own terms: the declaration of a class or interface
/// does. An instantiation of a generic one (`Box<string>`, only a reference) does not state them in terms of its
/// arguments, so a traversal that keeps the arguments cannot list what it inherits; one that wants only names reads the
/// generic type instead ([`Converter::named_bases`]).
fn states_bases(info: &TypeInfo) -> bool {
    info.object_flags & (flag::OBJECT_CLASS | flag::OBJECT_INTERFACE) != 0
}

/// Where the base types of a type are to be asked, from what the checker says of the type itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BasesOf {
    /// A class or interface declaration: the checker states them ([`states_bases`]).
    Itself,
    /// An instantiation of a generic type: its generic target states them.
    Generic,
    /// An object type no class or interface declares (a type literal, a mapped type): it has none.
    None,
    /// A union, a type parameter or any other type the checker was not asked about: whether it has bases is not known.
    Unknown,
}

impl BasesOf {
    fn of(info: &TypeInfo) -> Self {
        if states_bases(info) {
            Self::Itself
        } else if info.object_flags & flag::OBJECT_REFERENCE != 0 {
            Self::Generic
        } else if info.flags & flag::OBJECT != 0 {
            Self::None
        } else {
            Self::Unknown
        }
    }
}

fn file_in_dependency(file: &str) -> bool {
    file.contains("/node_modules/")
}

fn file_in_lib(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or("");
    name.starts_with("lib.") && name.ends_with(".d.ts")
}

/// Whether a property is the project's own: its first declaration is in a file of the project, not a dependency or the
/// lib. A property with no declaration (a mapped type's synthetic one) is not, so a wide mapped type is still cut.
fn is_own(property: &SymbolInfo) -> bool {
    property.declarations.first().is_some_and(|declaration| {
        let file = declared_in(declaration);
        !file_in_dependency(file) && !file_in_lib(file)
    })
}

/// `declarations` entries read `"<node index>.<kind>.#<source file id>.<path>"`: the path is lower-cased, as the checker
/// keys files.
pub(crate) fn declared_in(declaration: &str) -> &str {
    let mut parts = declaration.splitn(4, '.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(_index), Some(_kind), Some(file), Some(path)) if file.starts_with('#') => path,
        _ => "",
    }
}

/// Whether `converted` holds more than `budget` types, itself and every type inside it counted. Counted on the tree,
/// not by serializing it, and only as far as the budget: the walk stops at the first type past it.
fn past_size_budget(converted: &PropType, budget: usize) -> bool {
    past_budget(vec![converted], 0, budget)
}

/// Whether an object of `fields` holds more than `budget` types, as [`past_size_budget`] counts them.
fn fields_past_size_budget(fields: &[ObjectField], budget: usize) -> bool {
    let mut pending = Vec::new();
    push_fields(fields, &mut pending);
    past_budget(pending, 1, budget)
}

/// Whether `counted` types, and those in `pending` with every type inside them, are more than `budget`.
fn past_budget(mut pending: Vec<&PropType>, counted: usize, budget: usize) -> bool {
    let mut count = counted;
    while let Some(ty) = pending.pop() {
        count += 1;
        if count > budget {
            return true;
        }
        push_inner(ty, &mut pending);
    }
    false
}

/// Pushes every type directly inside `ty` onto `pending`: fields and index keys, signatures, arguments, tuple elements
/// and template holes.
fn push_inner<'a>(ty: &'a PropType, pending: &mut Vec<&'a PropType>) {
    match ty {
        PropType::String
        | PropType::Number
        | PropType::Boolean
        | PropType::Null
        | PropType::Undefined
        | PropType::Any
        | PropType::Never
        | PropType::Unknown
        | PropType::Void
        | PropType::BigInt
        | PropType::StringLiteral(_)
        | PropType::NumberLiteral(_)
        | PropType::BoolLiteral(_)
        | PropType::BigIntLiteral(_)
        | PropType::UniqueSymbol { .. }
        | PropType::EnumMember { .. }
        | PropType::Truncated { .. }
        | PropType::ReactNode
        | PropType::CssProperties
        | PropType::Ref { .. }
        | PropType::ElementType
        | PropType::HtmlAttributes { .. }
        | PropType::LiteralUnion { .. }
        | PropType::SxProps
        | PropType::Opaque(_) => {}
        PropType::TemplateLiteral(parts) => pending.extend(parts.iter().filter_map(|part| match part {
            TemplatePart::Text(_) => None,
            TemplatePart::Type(ty) => Some(ty),
        })),
        PropType::Union(members)
        | PropType::Intersection(members)
        | PropType::Named { args: members, .. }
        | PropType::Recursive { args: members, .. } => pending.extend(members),
        PropType::Array(inner) | PropType::Readonly(inner) => pending.push(inner),
        PropType::Tuple(elements) => pending.extend(elements.iter().map(|element| &element.element_type)),
        PropType::Object(fields) => push_fields(fields, pending),
        PropType::Callable { signatures, fields } => {
            for signature in signatures {
                pending.extend(signature.params.iter().map(|param| &param.param_type));
                pending.push(&signature.return_type);
            }
            push_fields(fields, pending);
        }
        PropType::Function { params, return_type, .. } => {
            pending.extend(params.iter().map(|param| &param.param_type));
            pending.push(return_type);
        }
    }
}

/// The types of `fields` for [`past_size_budget`] and [`fingerprint`]: each field's, and an index signature's key type.
fn push_fields<'a>(fields: &'a [ObjectField], pending: &mut Vec<&'a PropType>) {
    for field in fields {
        pending.push(&field.prop_type);
        if let Some(key) = &field.index_key {
            pending.push(key);
        }
    }
}

/// A hash of everything in `ty` that tells most types apart: each type's kind, how many types it holds directly, and its
/// names, texts and values. What it leaves out (a field's flags, a tuple's labels) only puts more types in one bucket of
/// [`Trees`], which tells them apart by equality. `None` for a type holding a number that equality cannot vouch for:
/// NaN equals nothing, and `-0` equals `0` but is written apart.
fn fingerprint(ty: &PropType) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    let mut pending = vec![ty];
    while let Some(ty) = pending.pop() {
        std::mem::discriminant(ty).hash(&mut hasher);
        match ty {
            PropType::String
            | PropType::Number
            | PropType::Boolean
            | PropType::Null
            | PropType::Undefined
            | PropType::Any
            | PropType::Never
            | PropType::Unknown
            | PropType::Void
            | PropType::BigInt
            | PropType::ReactNode
            | PropType::CssProperties
            | PropType::Ref { .. }
            | PropType::ElementType
            | PropType::HtmlAttributes { .. }
            | PropType::LiteralUnion { .. }
            | PropType::SxProps
            | PropType::Opaque(_)
            | PropType::TemplateLiteral(_)
            | PropType::Union(_)
            | PropType::Intersection(_)
            | PropType::Array(_)
            | PropType::Readonly(_)
            | PropType::Tuple(_)
            | PropType::Function { .. } => {}
            PropType::StringLiteral(text) => text.hash(&mut hasher),
            PropType::UniqueSymbol { name } => name.hash(&mut hasher),
            PropType::NumberLiteral(number) => vouched(*number)?.hash(&mut hasher),
            PropType::BoolLiteral(value) => value.hash(&mut hasher),
            PropType::BigIntLiteral(value) => value.as_str().hash(&mut hasher),
            PropType::EnumMember { enum_name, member, value } => {
                enum_name.hash(&mut hasher);
                member.hash(&mut hasher);
                match value {
                    EnumMemberValue::String(text) => text.hash(&mut hasher),
                    EnumMemberValue::Number(number) => vouched(*number)?.hash(&mut hasher),
                }
            }
            PropType::Truncated { text, .. } => text.hash(&mut hasher),
            PropType::Named { name, .. } | PropType::Recursive { name, .. } => name.hash(&mut hasher),
            PropType::Object(fields) | PropType::Callable { fields, .. } => {
                fields.iter().for_each(|field| field.name.hash(&mut hasher));
            }
        }
        let before = pending.len();
        push_inner(ty, &mut pending);
        (pending.len() - before).hash(&mut hasher);
    }
    Some(hasher.finish())
}

/// The bits of `number` when equality tells it from every number written otherwise: not NaN, and not `-0`.
fn vouched(number: f64) -> Option<u64> {
    (!number.is_nan() && !(number == 0.0 && number.is_sign_negative())).then(|| number.to_bits())
}

/// The converted types of a session's memos, each held once however many entries of however many lanes convert to it:
/// Chakra's 3.6 million memo types are about 7,500 distinct ones. A tree is shared only with one equal to it, so what
/// an entry recalls is what was converted.
#[derive(Default)]
pub(crate) struct Trees {
    by_fingerprint: Mutex<FxHashMap<u64, Vec<Arc<PropType>>>>,
}

impl Trees {
    /// The tree equal to `converted` held before, or a copy of it, held from now on. A copy of its own, not held, for a
    /// tree that cannot be [fingerprinted](fingerprint).
    fn share(&self, converted: &PropType) -> Arc<PropType> {
        let Some(fingerprint) = fingerprint(converted) else { return Arc::new(converted.clone()) };
        let mut trees = self.by_fingerprint.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = trees.entry(fingerprint).or_default();
        if let Some(held) = bucket.iter().find(|held| ***held == *converted) {
            return held.clone();
        }
        let held = Arc::new(converted.clone());
        bucket.push(held.clone());
        held
    }
}

/// A converted type, with the enclosing instantiations its conversion depended on.
#[derive(Debug)]
struct Entry {
    /// Every handle the conversion compared against the instantiations enclosing it, sorted.
    asked: Arc<[u64]>,
    /// Those of `asked` that did enclose it.
    enclosed_by: Vec<u64>,
    /// Shared with every other entry of the session that converted to an equal type ([`Trees`]).
    converted: Arc<PropType>,
}

impl Entry {
    /// Whether the conversion would go the same way inside `enclosing`: among the handles it asked about, the ones
    /// that enclose the type there are exactly `enclosed_by`.
    fn holds_in(&self, enclosing: &[u64]) -> bool {
        self.enclosed_by.iter().all(|id| enclosing.contains(id))
            && enclosing.iter().all(|id| self.enclosed_by.contains(id) || self.asked.binary_search(id).is_err())
    }
}

type Memo = Mutex<FxHashMap<(u64, u8), Vec<Arc<Entry>>>>;

/// What makes two conversions the same: the type's handle, its depth and the instantiations enclosing it. The entry the
/// first makes [holds](Entry::holds_in) where the second is: its `enclosed_by` is what it asked of those instantiations.
type FlightKey = (u64, u8, Arc<Vec<u64>>);

/// The conversions running now, so that one that starts while the same conversion runs in another walk waits for it
/// and recalls what it made, instead of asking the checker everything again (Chakra: 37% of conversions started so).
///
/// A walk that waits holds the flights of the conversions it is inside, which others may wait for in turn. So a wait
/// is refused, and the type converted where it is asked, when the walk it would wait for already waits, through other
/// walks, for this one: the check and the wait are recorded under one lock, so the waits never form a cycle. Converting
/// it there is what happens without flights, and gives the same type (see [`State::memo`]).
#[derive(Default)]
struct Flights {
    table: Mutex<FlightTable>,
}

#[derive(Default)]
struct FlightTable {
    running: FxHashMap<FlightKey, Flight>,
    /// The walk each waiting walk waits for.
    waiting: FxHashMap<u64, u64>,
}

/// One conversion running, and the walk running it.
struct Flight {
    walk: u64,
    /// Closed when the conversion ends, by returning, failing or being dropped.
    done: tokio::sync::watch::Receiver<()>,
}

/// What a conversion found in [`Flights`] when it started.
enum Boarding<'a> {
    /// No such conversion runs: this one does, until the guard drops.
    Lead(Lead<'a>),
    /// The same conversion runs in another walk: wait for its end, then recall it.
    Wait(tokio::sync::watch::Receiver<()>, Waiting<'a>),
    /// Waiting would close a cycle of waits: convert the type here.
    Alone,
}

/// Ends a flight when its conversion returns, fails or is dropped; those waiting for it wake.
struct Lead<'a> {
    flights: &'a Flights,
    /// Its key is held by no other flight while it runs: [`Flights::board`] adds a flight only where none is.
    key: FlightKey,
    _done: tokio::sync::watch::Sender<()>,
}

impl Drop for Lead<'_> {
    fn drop(&mut self) {
        self.flights.lock().running.remove(&self.key);
    }
}

/// A walk's wait, recorded until it ends or is dropped.
struct Waiting<'a> {
    flights: &'a Flights,
    walk: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.flights.lock().waiting.remove(&self.walk);
    }
}

impl Flights {
    fn lock(&self) -> std::sync::MutexGuard<'_, FlightTable> {
        self.table.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Starts the conversion of `key` in `walk`: leads it, waits for the walk running it, or converts it alone.
    fn board(&self, key: FlightKey, walk: u64) -> Boarding<'_> {
        let mut table = self.lock();
        if let Some(flight) = table.running.get(&key) {
            let (leader, done) = (flight.walk, flight.done.clone());
            if table.waits_for(leader, walk) {
                return Boarding::Alone;
            }
            table.waiting.insert(walk, leader);
            return Boarding::Wait(done, Waiting { flights: self, walk });
        }
        let (sender, done) = tokio::sync::watch::channel(());
        table.running.insert(key.clone(), Flight { walk, done });
        Boarding::Lead(Lead { flights: self, key, _done: sender })
    }
}

impl FlightTable {
    /// Whether `walk` is `whom` or waits for it, through the walks it waits for. The waits form no cycle, so the chain
    /// ends; the bound only guards that.
    fn waits_for(&self, mut walk: u64, whom: u64) -> bool {
        for _ in 0..=self.waiting.len() {
            if walk == whom {
                return true;
            }
            let Some(next) = self.waiting.get(&walk) else { return false };
            walk = *next;
        }
        true
    }
}

/// The props answered so far, by the hash of their [`PropKey`] and then the key itself, owned.
type KeptProps = Mutex<FxHashMap<u64, Vec<(KeptKey, Arc<SemanticProp>)>>>;

/// Everything a component's prop is made of ([`crate::component::props_of_type`]): its property's name, optionality and
/// declarations, the symbol it is a member of (its JSDoc's key when it has no declaration: the symbol itself), its type's
/// handle, and which of its JSDoc the component asks for. Two props of one snapshot with equal keys are the same prop: the
/// type is converted from the handle alone at the top ([`Converter::convert_roots`]), and where it is declared and its
/// JSDoc are read from the declarations, the parent and the symbol alone ([`crate::declared`]). Chakra's components
/// share a thousand style props, each a union converted from the same handle, so a component after the first finds
/// them here and neither converts, copies nor interns them again.
///
/// The key borrows what it is made of from the property: most props are found kept, and only one that is not is copied,
/// into the [`KeptKey`] it is kept by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PropKey<'a> {
    hash: u64,
    name: &'a str,
    optional: bool,
    type_id: u64,
    declarations: &'a [String],
    parent: Option<&'a CompactSymbol>,
    /// The symbol's reference, only for a property with no declaration.
    symbol: Option<&'a str>,
    description: bool,
    tags: bool,
}

impl<'a> PropKey<'a> {
    pub(crate) fn of(property: &'a SymbolInfo, prop_type: &TypeInfo, description: bool, tags: bool) -> Self {
        use std::hash::{Hash, Hasher};
        let optional = property.flags & flag::SYMBOL_OPTIONAL != 0;
        let symbol = property.declarations.is_empty().then(|| property.reference.text());
        let parent = property.parent.as_ref();
        let mut hasher = rustc_hash::FxHasher::default();
        (&property.name, optional, prop_type.id, &property.declarations, parent, symbol, description, tags)
            .hash(&mut hasher);
        PropKey {
            hash: hasher.finish(),
            name: &property.name,
            optional,
            type_id: prop_type.id,
            declarations: &property.declarations,
            parent,
            symbol,
            description,
            tags,
        }
    }

    /// Whether `kept` was made from what this key names.
    fn names(&self, kept: &KeptKey) -> bool {
        self.name == kept.name
            && self.optional == kept.optional
            && self.type_id == kept.type_id
            && self.declarations == kept.declarations.as_slice()
            && self.parent == kept.parent.as_ref()
            && self.symbol == kept.symbol.as_deref()
            && self.description == kept.description
            && self.tags == kept.tags
    }

    fn to_kept(self) -> KeptKey {
        KeptKey {
            name: self.name.to_string(),
            optional: self.optional,
            type_id: self.type_id,
            declarations: self.declarations.to_vec(),
            parent: self.parent.cloned(),
            symbol: self.symbol.map(str::to_string),
            description: self.description,
            tags: self.tags,
        }
    }
}

/// A [`PropKey`] that owns what it is made of, for a prop kept for the components after its own.
#[derive(Debug)]
struct KeptKey {
    name: String,
    optional: bool,
    type_id: u64,
    declarations: Vec<String>,
    parent: Option<CompactSymbol>,
    symbol: Option<String>,
    description: bool,
    tags: bool,
}

/// Which parts of a type [`Converter::parts`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Parts {
    /// A union's, intersection's or template literal's members (`getTypesOfType`).
    Members,
    /// A reference's type arguments (`getTypeArguments`), the `this` type the checker appends included.
    Arguments,
}

/// Which of an object type's properties [`Converter::fields`] lists: all of them, or only the project's own (see
/// [`Converter::over_budget`]). With the type's handle it names the same symbols every time, since an object type's
/// properties are the checker's answer about the type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Listing {
    All,
    Own,
}

/// The type arguments a reference names, without the `this` type the checker appends to a class's or interface's.
fn without_this(arguments: &[TypeInfo]) -> &[TypeInfo] {
    let named = arguments.iter().rposition(|argument| !argument.is_this_type).map_or(0, |last| last + 1);
    arguments.get(..named).unwrap_or_default()
}

#[derive(Default)]
struct State {
    /// Conversions by (type handle, depth), each entry with the enclosing instantiations it depended on. The handles
    /// are valid inside this snapshot only.
    ///
    /// Why an entry may be reused where [`Entry::holds_in`] says. A conversion reads its context in two ways only: the
    /// depth, which is in the key, and [`Cx::encloses`], the question whether a handle is an instantiation being
    /// expanded around the type. Everything else it reads is the checker's answer about the type, which does not change
    /// inside a snapshot. So a conversion is a deterministic walk whose every step is fixed by the type, the depth and
    /// the answers to those questions, in the order they are asked. Run it again where each handle it asked about has
    /// the same answer, and it asks the same questions in the same order and returns the same type. A handle that the
    /// conversion opened itself is settled inside it (it was found not to enclose the type at its own gate, which is
    /// recorded), so only the handles asked of the outer context are kept. A type in no cycle with its context asks
    /// nothing that encloses it and holds everywhere; one in a cycle holds where the same part of the cycle encloses
    /// it. Entries that hold in a context all agree, so which of them is found first, and so the order in which
    /// types were first reached, cannot show in the output.
    memo: Memo,
    /// The conversions running now in the walks of this lane.
    flights: Flights,
    /// The last walk begun ([`Cx::walk`]).
    walks: AtomicU64,
    // What follows is the checker's answers about types and symbols, fixed inside the snapshot, while the memo converts
    // a type again at another depth or under other instantiations: kept, that conversion asks for none of them again.
    // Kept for the whole snapshot, since components of one library share most of their types: kept per component, a
    // program of every Chakra component answered 16 at a time held 16 copies of the same style props' members. Each is
    // asked once even by conversions running at once ([`Answers`]).
    origins: Answers<(bool, CompactSymbol), Option<Origin>>,
    /// By (type handle, whether printed expanded: see [`Rpc::type_to_string_expanded`]).
    printed: Answers<(u64, bool), String>,
    /// The parts of a type by its handle (see [`Parts`]), as the text the checker answered: read again on each use,
    /// which costs a fraction of the round trip, and is several times smaller than the read lists.
    parts: Answers<(u64, Parts), Arc<RawValue>>,
    /// Whether an object type has call signatures, by its handle.
    callable: Answers<u64, bool>,
    /// An alias's type arguments by the aliased type's handle.
    alias_arguments: Answers<u64, Arc<[TypeInfo]>>,
    /// A class's or interface's base types by its handle.
    bases: Answers<u64, Arc<[TypeInfo]>>,
    /// The generic type a reference instantiates, by the reference's handle.
    targets: Answers<u64, Arc<TypeInfo>>,
    /// The types of the properties [`Converter::fields`] lists, by the object type's handle and [`Listing`].
    field_types: Answers<(u64, Listing), Arc<[Arc<TypeInfo>]>>,
    /// Whether each of those properties is `readonly`, asked only for fields the size budget does not cut (see
    /// [`Converter::fields`]). Kept for every list, also one the answers settle without a request: a byte per property
    /// is small beside the list's types, and a list read again is not classified again.
    readonly: Answers<(u64, Listing), Arc<[bool]>>,
    /// Where props are declared ([`crate::declared`]), kept for the snapshot like the rest.
    declared: crate::declared::Memo,
    /// The classes and interfaces a mapped type keeps whole ([`Converter::mapped_sources`]), by its handle.
    mapped_sources: Answers<u64, Arc<MappedSources>>,
    /// A map's property count by [`MapKey`]: a map without `as` has one property per key of its constraint and a cut reads
    /// only that count, so a [`settled_count`] list stands for every map of its key (docs/type-checker-integration.md,
    /// "Condition maps", says when that is exact). The handles are valid inside this snapshot only.
    maps: Mutex<FxHashMap<MapKey, usize>>,
    /// The props answered so far ([`crate::component::props_of_type`]), by what makes one ([`PropKey`]).
    props: KeptProps,
    /// The type of each symbol asked about so far, by its reference: what `getTypeOfSymbol` answers for a symbol does
    /// not change inside a snapshot. Chakra's props types are each their own instantiation, so each lists its own
    /// property symbols, but six in ten of those were listed by a component before (the same style props reached
    /// through the same instantiation), and their types need not be asked again.
    symbol_types: Mutex<SymbolTypes>,
    /// What the memo's entries hold, shared with the other lanes of the session ([`Converter::lanes`]).
    trees: Arc<Trees>,
    hits: AtomicU64,
    misses: AtomicU64,
    /// A test's pause between a conversion's memo read and its boarding: the next conversion to get there says it
    /// arrived and waits to be let go.
    #[cfg(test)]
    paused: Mutex<Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>>,
}

#[cfg(test)]
impl State {
    async fn before_boarding(&self) {
        let pause = self.paused.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some((arrived, go)) = pause {
            let _sent = arrived.send(());
            let _went = go.await;
        }
    }
}

/// The type of each symbol asked about, by its reference's text, each type held once however many symbols have it.
#[derive(Default)]
struct SymbolTypes {
    by_symbol: FxHashMap<Box<str>, Arc<TypeInfo>>,
    by_id: FxHashMap<u64, Arc<TypeInfo>>,
}

#[derive(Clone)]
pub(crate) struct Converter {
    rpc: Arc<Rpc>,
    state: Arc<State>,
    /// Ask the checker about the members of a type last to first. The answer is the same, and a test holds it to that.
    reverse: bool,
}

impl Converter {
    pub(crate) fn new(rpc: Arc<Rpc>, reverse: bool) -> Self {
        Self { rpc, state: Arc::new(State::default()), reverse }
    }

    /// A converter for each program of one session, their memos holding each converted type once between them. The
    /// trees go when the last of the converters does.
    pub(crate) fn lanes(programs: &[Arc<Rpc>], reverse: bool) -> Vec<Self> {
        let trees = Arc::new(Trees::default());
        programs
            .iter()
            .map(|rpc| Self {
                rpc: rpc.clone(),
                state: Arc::new(State { trees: trees.clone(), ..State::default() }),
                reverse,
            })
            .collect()
    }

    /// The type of each symbol of a component's props, in order: those asked about before in this snapshot from what
    /// the checker answered then, shared, and the others in one request. Only the props' own symbols go through it: a
    /// component lists most of an earlier one's, while the members of the types inside a prop rarely repeat.
    pub(crate) async fn types_of_symbols(&self, symbols: &[&SymbolRef]) -> Result<Vec<Arc<TypeInfo>>, CallError> {
        let mut types: Vec<Option<Arc<TypeInfo>>> = {
            let known = self.state.symbol_types.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            symbols.iter().map(|symbol| known.by_symbol.get(symbol.text()).cloned()).collect()
        };
        let unknown: Vec<&SymbolRef> =
            symbols.iter().zip(&types).filter(|(_, known)| known.is_none()).map(|(symbol, _)| *symbol).collect();
        if !unknown.is_empty() {
            let answered = self.rpc.types_of_symbols(&unknown).await?;
            if answered.len() != unknown.len() {
                return Err(CallError::Rejected(format!(
                    "getTypesOfSymbols answered {} types for {} symbols",
                    answered.len(),
                    unknown.len()
                )));
            }
            let mut known = self.state.symbol_types.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut answered = answered.into_iter();
            for (symbol, slot) in symbols.iter().zip(&mut types) {
                if slot.is_none()
                    && let Some(info) = answered.next()
                {
                    let shared = known.by_id.entry(info.id).or_insert_with(|| Arc::new(info)).clone();
                    known.by_symbol.insert(Box::from(symbol.text()), shared.clone());
                    *slot = Some(shared);
                }
            }
        }
        Ok(types.into_iter().flatten().collect())
    }

    /// Every type converted, in the order of `infos`, though when `reverse` is set the checker is asked last to first.
    async fn convert_all<T: Borrow<TypeInfo> + Sync>(&self, infos: &[T], cx: &Cx) -> Result<Vec<PropType>, CallError> {
        let mut slots: Vec<Option<PropType>> = vec![None; infos.len()];
        let order: Box<dyn Iterator<Item = usize> + Send> =
            if self.reverse { Box::new((0..infos.len()).rev()) } else { Box::new(0..infos.len()) };
        for index in order {
            if let (Some(info), Some(slot)) = (infos.get(index), slots.get_mut(index)) {
                *slot = Some(self.convert(info.borrow(), cx).await?);
            }
        }
        Ok(slots.into_iter().flatten().collect())
    }

    /// Each of `answered` as the type held for its handle, held from now on when none was: an object's properties
    /// often share a type (Chakra's condition objects: 130 properties of one value type).
    fn shared_types(&self, answered: Vec<TypeInfo>) -> Arc<[Arc<TypeInfo>]> {
        let mut known = self.state.symbol_types.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        answered.into_iter().map(|info| known.by_id.entry(info.id).or_insert_with(|| Arc::new(info)).clone()).collect()
    }

    /// The prop made earlier in this snapshot from what `key` names, if one was.
    pub(crate) fn known_prop(&self, key: &PropKey<'_>) -> Option<Arc<SemanticProp>> {
        let props = self.state.props.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        props.get(&key.hash)?.iter().find(|(known, _)| key.names(known)).map(|(_, prop)| prop.clone())
    }

    /// Keeps `prop` as the prop `key` makes, for the components after this one.
    pub(crate) fn keep_prop(&self, key: PropKey<'_>, prop: Arc<SemanticProp>) {
        let mut props = self.state.props.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = props.entry(key.hash).or_default();
        if !bucket.iter().any(|(known, _)| key.names(known)) {
            bucket.push((key.to_kept(), prop));
        }
    }

    /// Memo hits and misses so far, for the debug line.
    pub(crate) fn memo_stats(&self) -> (u64, u64) {
        (self.state.hits.load(Ordering::Relaxed), self.state.misses.load(Ordering::Relaxed))
    }

    /// The own types of a component's props, from the top.
    pub(crate) async fn convert_roots(&self, infos: &[TypeInfo]) -> Result<Vec<PropType>, CallError> {
        let walk = self.state.walks.fetch_add(1, Ordering::Relaxed) + 1;
        self.convert_all(infos, &Cx { walk, ..Cx::default() }).await
    }

    /// Where each prop of `asked` is declared and what its JSDoc says ([`crate::declared`]).
    pub(crate) async fn declared(&self, asked: &[crate::declared::Asked<'_>]) -> Result<Vec<Declared>, CallError> {
        crate::declared::declared(&self.rpc, &self.state.declared, asked).await
    }

    /// The sources [`Self::composes`] found reached whole, named as a prop's `parent` names them.
    pub(crate) async fn as_parents(
        &self,
        sources: Vec<(String, String)>,
    ) -> Result<Vec<caliper_docgen_core::types::PropParent>, CallError> {
        crate::declared::as_parents(&self.rpc, &self.state.declared, sources).await
    }

    /// The `@types/react` types a props type is made of, by name, in the order it names them: its bases and the members
    /// of an intersection, seen through the project's and dependencies' own types and through a lib utility (`Omit`,
    /// `Pick`) to what it applies to. A React type is found by where it is declared, as [`Origin::react_terminal`]
    /// finds React's terminals, and names no more than itself: its bases are walked for the sources outside React they
    /// reach (below). `None` when a type on the way has bases the checker cannot be asked for ([`Self::named_bases`]): the
    /// list would not be the answer, and an empty one would say there are none.
    ///
    /// The same walk finds the interfaces and classes the props type reaches whole (the second of the pair), each by
    /// name and file as the checker keys it: those every member of which can reach the component. It is an allow-list.
    /// A type is reached whole only through the edges that keep every member: the props type itself, an intersection's
    /// members, a class's or interface's bases (a generic one's through its target), and the lib's own `Partial`,
    /// `Required`, `Readonly` and `Omit` (named by the lib's alias: `Omit` only removes keys, and the members left are
    /// the answer's props). A lib `Pick` selects: what it applies to is reached, but not whole, and stays so however
    /// else it is reached. A React type's bases are walked on the same edges, so a source outside React that only a
    /// React type reaches (csstype's, through `CSSProperties`) is reached whole when every edge to it is; a React type
    /// whose bases the checker cannot be asked for proves none, so what lies beneath it is listed. A mapped type without
    /// an `as` clause, under any alias, reaches the classes and interfaces whose every key it has ([`Self::mapped_sources`]);
    /// one over fewer keys (a project alias of `Omit`, which the lib writes as a `Pick`) proves nothing. Any other type
    /// is not looked into: a conditional, a union. What it holds is not proven to reach whole, and the merge does not
    /// collapse it (`SemanticComponent::whole`). The third is the interfaces a mapped type copies as a generated key set
    /// (`SemanticComponent::generated`), found through every edge, whole or not.
    ///
    /// With `checker_layers` (a run that lays out the React layers from the answer), a union reached whole keeps the
    /// element layers every member keeps whole ([`Self::common_react_layers`]): the lib's `Omit` of a union (MUI's
    /// `Omit<TextFieldProps, 'variant'>`) keeps the keys every member has.
    pub(crate) async fn composes(&self, props_type: &TypeInfo, checker_layers: bool) -> Result<Composed, CallError> {
        let mut names: Vec<String> = Vec::new();
        let mut react: Vec<ReactLayer> = Vec::new();
        let mut reached: Vec<(String, String)> = Vec::new();
        let mut omits: Vec<(String, String, Arc<[String]>)> = Vec::new();
        let mut generated: Vec<(String, String)> = Vec::new();
        let mut selected: Vec<(String, String)> = Vec::new();
        let mut known = true;
        let mut seen: Vec<(u64, bool, bool, Arc<[String]>)> = Vec::new();
        // Each type with whether every edge on the way to it keeps every member, whether it is reached through a React
        // type's bases (which name no React type of the props type's own), and the keys the `Omit`s on the way remove.
        let mut pending = vec![(props_type.clone(), true, false, Arc::<[String]>::from([]))];
        while let Some((info, whole, below_react, omitted)) = pending.pop() {
            if seen.iter().any(|(id, w, b, o)| (*id, *w, *b) == (info.id, whole, below_react) && *o == omitted) {
                continue;
            }
            seen.push((info.id, whole, below_react, omitted.clone()));
            let origin = self.origin(&info).await?;
            if let Some(origin) = &origin {
                if origin.in_react() {
                    if !below_react && !names.contains(&origin.name) {
                        names.push(origin.name.clone());
                    }
                    // An element's attributes the props type keeps every member of (not under a `Pick`): the layer the
                    // merge lays out, with the keys removed on the way to it.
                    if !below_react
                        && whole
                        && let Some(element) = self.layer_element(&info, origin).await?
                        && !react.iter().any(|(_, _, seen, _)| *seen == element)
                    {
                        react.push((origin.name.clone(), origin.file.clone(), element, omitted.clone()));
                    }
                    // A React type's bases can be declared outside React (`CSSProperties` extends csstype's
                    // `Properties`): their members reach the component through it, whole when every edge to it is. Only
                    // sources are found this way; a base the checker cannot be asked for leaves them unproven, which
                    // lists them (never hide on silence) and does not make the names list unknown.
                    let parts = if info.flags & flag::INTERSECTION != 0 {
                        Some(self.parts(info.id, Parts::Members).await?)
                    } else {
                        self.named_bases(&info).await?
                    };
                    if let Some(parts) = parts {
                        pending.extend(parts.into_iter().rev().map(|part| (part, whole, true, omitted.clone())));
                    }
                    continue;
                }
                if origin.alias && origin.in_lib() && UTILITIES.contains(&origin.name.as_str()) {
                    let keeps = whole && origin.name != "Pick";
                    let applied = self.alias_arguments(info.id).await?;
                    let omitted = match (origin.name.as_str(), applied.get(1)) {
                        ("Omit", Some(keys)) => self.with_keys(omitted, keys).await?,
                        _ => omitted,
                    };
                    pending
                        .extend(applied.iter().take(1).map(|base| (base.clone(), keeps, below_react, omitted.clone())));
                    continue;
                }
            }
            // A class or interface, or an instantiation of one: a source a prop's `parent` can name.
            if info.object_flags & (flag::OBJECT_CLASS | flag::OBJECT_INTERFACE | flag::OBJECT_REFERENCE) != 0
                && let Some(source) = self.symbol_origin(&info).await?
            {
                let into = if whole { &mut reached } else { &mut selected };
                let key = (source.name, source.file);
                if !into.contains(&key) {
                    if whole && !omitted.is_empty() {
                        omits.push((key.0.clone(), key.1.clone(), omitted.clone()));
                    }
                    into.push(key);
                }
            }
            // A mapped type that keeps every member of a class or interface (Chakra's `{ [K in keyof Conditions]?: V }`)
            // reaches it as an intersection reaches its members. It names no React type of the props type's own: the
            // names list is what the props type writes, and a map over a React type is not `composes`.
            if info.object_flags & flag::OBJECT_MAPPED != 0 {
                let sources = self.mapped_sources(&info).await?;
                pending.extend(sources.whole.iter().rev().map(|source| (source.clone(), whole, true, omitted.clone())));
                // Whole or not: a prop the map copies is one of a generated set, as the structural resolver marks it.
                for source in &sources.generated {
                    if let Some(source) = self.symbol_origin(source).await? {
                        let key = (source.name, source.file);
                        if !generated.contains(&key) {
                            generated.push(key);
                        }
                    }
                }
                continue;
            }
            if checker_layers && whole && !below_react && info.flags & flag::UNION != 0 {
                for (name, file, element, inner) in self.common_react_layers(&info).await? {
                    if !react.iter().any(|(_, _, seen, _)| *seen == element) {
                        let mut keys = inner.to_vec();
                        keys.extend(omitted.iter().filter(|outer| !inner.contains(outer)).cloned());
                        react.push((name, file, element, keys.into()));
                    }
                }
            }
            let parts = if info.flags & flag::INTERSECTION != 0 {
                self.parts(info.id, Parts::Members).await?
            } else {
                let Some(bases) = self.named_bases(&info).await? else {
                    // What lies below a React type names none of the props type's own, so the names stay known; its
                    // sources are left unproven.
                    if !below_react {
                        known = false;
                    }
                    continue;
                };
                bases
            };
            // Last first onto the stack, so they are taken in the order the type names them.
            pending.extend(parts.into_iter().rev().map(|part| (part, whole, below_react, omitted.clone())));
        }
        reached.retain(|source| !selected.contains(source));
        omits.retain(|(name, file, _)| {
            reached.iter().any(|(reached_name, reached_file)| reached_name == name && reached_file == file)
        });
        Ok(Composed { names: known.then_some(names), whole: reached, generated, omits, react })
    }

    /// The element attribute layers ([`Composed::react`]) every member of the union `info` that is an object type keeps
    /// whole, each as the first member has it and with the keys any member removes: the union's keys are the ones every
    /// member has.
    fn common_react_layers<'a>(&'a self, info: &'a TypeInfo) -> Boxed<'a, Vec<ReactLayer>> {
        Box::pin(async move {
            let mut common: Option<Vec<ReactLayer>> = None;
            for member in self.members(info).await? {
                if member.flags & (flag::OBJECT | flag::INTERSECTION) == 0 {
                    continue;
                }
                let layers = self.composes(&member, true).await?.react;
                common = Some(match common {
                    None => layers,
                    Some(seen) => seen
                        .into_iter()
                        .filter_map(|(name, file, element, omitted)| {
                            let (.., other) = layers.iter().find(|(_, _, other, _)| *other == element)?;
                            let mut keys = omitted.to_vec();
                            keys.extend(other.iter().filter(|key| !omitted.contains(key)).cloned());
                            Some((name, file, element, keys.into()))
                        })
                        .collect(),
                });
            }
            Ok(common.unwrap_or_default())
        })
    }

    /// The string literals of `keys` (the second argument of an `Omit`, a union of them), each once, then `omitted`,
    /// the keys of the `Omit`s this one is inside, without those. The walk meets the outer `Omit` first and the structural
    /// resolver records the keys of an `Omit` in the layers of the type it wraps, so the inner one's come first there.
    async fn with_keys(&self, omitted: Arc<[String]>, keys: &TypeInfo) -> Result<Arc<[String]>, CallError> {
        let mut all: Vec<String> = Vec::new();
        let members = if keys.flags & flag::UNION != 0 { self.members(keys).await? } else { vec![keys.clone()] };
        for key in members {
            if key.flags & flag::STRING_LITERAL != 0
                && let Some(text) = key.value.as_ref().and_then(|value| value.as_str())
                // `key` is no attribute of an element. `ref` is kept: React's `PropsWithoutRef` removes it, and the layer
                // says so (`ReactLayerFact::without_ref`) rather than by its omitted keys.
                && text != "key"
                && !all.iter().any(|seen| seen == text)
            {
                all.push(text.to_string());
            }
        }
        let inner = all.len();
        all.extend(omitted.iter().filter(|outer| !all[..inner].contains(outer)).cloned().collect::<Vec<_>>());
        Ok(all.into())
    }

    /// What a mapped type without an `as` clause says of the classes and interfaces it copies members from. It keeps
    /// every member of each that declares the original of one of its properties (a homomorphic map's properties keep
    /// their originals' declarations) and whose every property is one of the map's: `whole`. A map over some of a
    /// type's keys (`Pick`, a project alias of `Omit`) or over keys of its own (no declaration to follow) proves nothing
    /// of it, and what it holds is listed. Its `generated` are those it copies as a generated key set, whole or not
    /// ([`Self::generated_key_set`]).
    async fn mapped_sources(&self, info: &TypeInfo) -> Result<Arc<MappedSources>, CallError> {
        if info.object_flags & flag::OBJECT_MAPPED == 0 || info.name_type.is_some() {
            return Ok(Arc::default());
        }
        self.state
            .mapped_sources
            .get(info.id, || async {
                let props = self.rpc.properties(info.id).await?;
                let declarations: Vec<&str> =
                    props.iter().filter_map(|prop| prop.declarations.first().map(String::as_str)).collect();
                // Every original an interface or class declares, and the first of each parent.
                let mut copied: Vec<SymbolInfo> = Vec::new();
                let mut originals: Vec<SymbolInfo> = Vec::new();
                for original in self.rpc.symbols_of_declarations(&declarations).await?.into_iter().flatten() {
                    if original.parent.is_none() {
                        continue;
                    }
                    if !originals.iter().any(|seen| seen.parent == original.parent) {
                        originals.push(original.clone());
                    }
                    copied.push(original);
                }
                let keys: BTreeSet<(&str, Option<&str>)> =
                    props.iter().map(|prop| (prop.name.as_str(), prop.member.as_deref())).collect();
                let mut whole = Vec::new();
                let mut interfaces = Vec::new();
                for original in originals {
                    let Some(parent) = self.rpc.parent_of_symbol(&original.reference).await? else { continue };
                    let source = self.rpc.declared_type_of_symbol(&parent.reference).await?;
                    if source.object_flags & (flag::OBJECT_CLASS | flag::OBJECT_INTERFACE) == 0 {
                        continue;
                    }
                    let members = self.rpc.properties(source.id).await?;
                    if members.iter().all(|member| keys.contains(&(member.name.as_str(), member.member.as_deref()))) {
                        whole.push(source.clone());
                    }
                    interfaces.push(source);
                }
                let generated = self.generated_key_set(&copied, interfaces).await?;
                Ok(Arc::new(MappedSources { whole, generated }))
            })
            .await
    }

    /// The `sources` of the `copied` members of a mapped type when they are a generated key set, else none: the rule
    /// [`generated_keys`] owns, read from the checker's facts (each source's file, each original's optionality and type)
    /// where the structural resolver reads its own.
    async fn generated_key_set(
        &self,
        copied: &[SymbolInfo],
        sources: Vec<TypeInfo>,
    ) -> Result<Vec<TypeInfo>, CallError> {
        use caliper_docgen_core::origin::declaration_origin;
        use caliper_docgen_core::types::{GeneratedKeys, generated_keys};
        if generated_keys(copied.len(), false) == GeneratedKeys::No {
            return Ok(Vec::new());
        }
        let mut ambient = !sources.is_empty();
        for source in &sources {
            let file = self.symbol_origin(source).await?.map(|origin| origin.file);
            ambient &= file.is_some_and(|file| declaration_origin(&file).is_ambient());
        }
        let generated = match generated_keys(copied.len(), ambient) {
            GeneratedKeys::No => false,
            GeneratedKeys::Yes => true,
            GeneratedKeys::IfTable => {
                let references: Vec<&SymbolRef> = copied.iter().map(|original| &original.reference).collect();
                let types = self.types_of_symbols(&references).await?;
                let one = types.first().map(|first| first.id);
                copied.iter().all(|original| original.flags & flag::SYMBOL_OPTIONAL == 0)
                    && types.iter().all(|found| Some(found.id) == one)
            }
        };
        Ok(if generated { sources } else { Vec::new() })
    }

    /// The base types of `info` for a traversal that wants their names and not their arguments. The checker states the
    /// bases of the declaration of a class or interface; an instantiation of a generic one (`Props<string>`, only a
    /// reference) has none of its own, so they are read from the generic type it instantiates, which names the same
    /// types over its own type parameters. `None` when the checker cannot be asked ([`BasesOf::Unknown`]). A traversal
    /// that keeps the arguments of what it finds ([`Self::base_layers`]) cannot read them this way, since
    /// `HTMLAttributes<T>` is not `HTMLAttributes<HTMLDivElement>`, and tests [`states_bases`] of the type itself.
    async fn named_bases(&self, info: &TypeInfo) -> Result<Option<Vec<TypeInfo>>, CallError> {
        match BasesOf::of(info) {
            BasesOf::Itself => Ok(Some(self.bases(info.id).await?.to_vec())),
            BasesOf::Generic => {
                let target = self.target(info.id).await?;
                match BasesOf::of(&target) {
                    BasesOf::Itself => Ok(Some(self.bases(target.id).await?.to_vec())),
                    _ => Ok(info.is_tuple_type.then(Vec::new)),
                }
            }
            BasesOf::None => Ok(Some(Vec::new())),
            BasesOf::Unknown => Ok(None),
        }
    }

    fn convert<'a>(&'a self, info: &'a TypeInfo, cx: &'a Cx) -> Converted<'a> {
        Box::pin(async move {
            // Held until the entry is in the memo, for those that wait for it. After a wait the memo is read again, and
            // when the conversion waited for failed, this one starts as if it had not run.
            let _lead = loop {
                // A memo hit copies the tree it recalls, and a conversion can build gigabytes of them between two
                // requests (or during a wait).
                crate::heap::step()?;
                if let Some(converted) = self.recalled(info.id, cx) {
                    return Ok(converted);
                }
                #[cfg(test)]
                self.state.before_boarding().await;
                match self.state.flights.board((info.id, cx.depth, cx.enclosing.clone()), cx.walk) {
                    Boarding::Lead(lead) => {
                        // The last to lead it may have ended since the read above: a leader's entry is in the memo
                        // before its flight goes, so it is there now, and converting again would ask all of it again.
                        if let Some(converted) = self.recalled(info.id, cx) {
                            return Ok(converted);
                        }
                        break Some(lead);
                    }
                    Boarding::Wait(mut done, waiting) => {
                        // Only ever closed, never sent on: the conversion it waits for has ended.
                        let _closed = done.changed().await;
                        drop(waiting);
                    }
                    Boarding::Alone => break None,
                }
            };
            self.state.misses.fetch_add(1, Ordering::Relaxed);
            let frame = Arc::new(Frame::new(cx.enclosing.len()));
            let own =
                Cx { depth: cx.depth, enclosing: cx.enclosing.clone(), frame: Some(frame.clone()), walk: cx.walk };
            let mut converted = self.uncached(info, &own).await?;
            if past_size_budget(&converted, MAX_SIZE) {
                let origin = self.origin(info).await?;
                converted = self.truncated(info, origin.as_ref(), TruncationLimit::Depth).await?;
            }
            let asked = frame.finish();
            if let Some(parent) = &cx.frame {
                parent.absorb(&asked, &cx.enclosing);
            }
            let enclosed_by = cx.enclosing.iter().copied().filter(|id| asked.binary_search(id).is_ok()).collect();
            let entry = Arc::new(Entry { asked, enclosed_by, converted: self.state.trees.share(&converted) });
            if let Ok(mut memo) = self.state.memo.lock() {
                memo.entry((info.id, cx.depth)).or_default().push(entry);
            }
            Ok(converted)
        })
    }

    /// How many properties the maps of `key` have, when one of them was listed and [`settled_count`] took it.
    fn settled(&self, key: &MapKey) -> Option<usize> {
        self.state.maps.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(key).copied()
    }

    /// Remembers the count of a map's listed members for the maps of its key, when [`settled_count`] takes it and the map
    /// is [`invariant`](Self::invariant): the key does not say who declares the properties of a map that is not.
    async fn settle(&self, key: MapKey, info: &TypeInfo, members: &ObjectMembers) {
        if let Some(count) = settled_count(members)
            && self.invariant(info).await
        {
            self.state.maps.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key, count);
        }
    }

    /// Whether every map of this one's key and symbol has the same properties declared in the same places: its
    /// declaration's constraint holds no type parameter, so no instantiation changes it. The checker's answer for the
    /// map (the keys, as a handle) is then the one the declaration writes (`keyof Conditions`, and a handle is one type
    /// inside a snapshot); where it is not, the map is homomorphic over a type its instantiation gives (`{ [K in keyof T]?:
    /// T[K] }`, `{ [P in K]?: T[P] }` with `K extends keyof T`), and two instantiations over the same keys declare
    /// their properties where their `T` does, a dependency's in one and the project's in the other. When the
    /// declaration cannot be read, the map is not.
    async fn invariant(&self, info: &TypeInfo) -> bool {
        match self.target(info.id).await {
            Ok(target) => target.constraint_type.is_some() && target.constraint_type == info.constraint_type,
            Err(_) => false,
        }
    }

    /// The type the memo holds for `id` where `cx` is, counted as a hit and recorded as asked by the conversion it is
    /// part of.
    fn recalled(&self, id: u64, cx: &Cx) -> Option<PropType> {
        let entry = self.recall(id, cx)?;
        self.state.hits.fetch_add(1, Ordering::Relaxed);
        if let Some(frame) = &cx.frame {
            frame.absorb(&entry.asked, &cx.enclosing);
        }
        Some(PropType::clone(&entry.converted))
    }

    /// The entry for the type at this depth that holds inside the instantiations enclosing it, if there is one.
    fn recall(&self, id: u64, cx: &Cx) -> Option<Arc<Entry>> {
        let memo = self.state.memo.lock().ok()?;
        memo.get(&(id, cx.depth))?.iter().find(|entry| entry.holds_in(&cx.enclosing)).cloned()
    }

    async fn uncached(&self, info: &TypeInfo, cx: &Cx) -> Result<PropType, CallError> {
        if info.is_error() {
            return Ok(unresolved_type(self.display(info.id).await?));
        }
        if let Some(simple) = simple(info) {
            return Ok(simple);
        }
        let flags = info.flags;
        if flags & flag::TYPE_PARAMETER != 0 {
            return self.type_parameter(info).await;
        }
        if flags & (flag::STRING_LITERAL | flag::NUMBER_LITERAL | flag::BIG_INT_LITERAL) != 0 {
            return self.literal(info).await;
        }
        if flags & flag::BOOLEAN_LITERAL != 0 {
            return Ok(PropType::BoolLiteral(self.boolean_value(info).await?));
        }
        if flags & flag::UNIQUE_ES_SYMBOL != 0 {
            let name = self.rpc.symbol_of_type(info.id).await?.map(|symbol| symbol.name);
            return Ok(match name {
                Some(name) => PropType::UniqueSymbol { name: name.into() },
                None => named(self.display(info.id).await?, Vec::new()),
            });
        }
        if flags & flag::TEMPLATE_LITERAL != 0 {
            return self.template(info, cx).await;
        }
        // `Uppercase<string>` and its siblings: a name, since there is no shape to expand.
        if flags & flag::STRING_MAPPING != 0 {
            return Ok(named(self.display(info.id).await?, Vec::new()));
        }
        // Types the checker could not resolve because a type parameter is still open.
        if flags & (flag::CONDITIONAL | flag::INDEXED_ACCESS | flag::INDEX | flag::SUBSTITUTION) != 0 {
            let text = self.display(info.id).await?;
            let reason = if flags & flag::CONDITIONAL != 0 {
                OpaqueReason::ConditionalType
            } else if flags & flag::INDEXED_ACCESS != 0 {
                OpaqueReason::IndexedAccess { expression: text.clone() }
            } else {
                OpaqueReason::UnsupportedExpression
            };
            return Ok(degraded_type(text, reason));
        }
        if flags & flag::UNION != 0 {
            return self.union(info, cx).await;
        }
        if flags & flag::INTERSECTION != 0 {
            return self.intersection(info, cx).await;
        }
        if flags & flag::OBJECT != 0 {
            return self.object(info, cx).await;
        }
        Ok(named(self.display(info.id).await?, Vec::new()))
    }

    /// How the checker prints the type; only ever a name for display, a truncated type's text, or the source of the two
    /// facts in [`crate::printed`].
    async fn display(&self, id: u64) -> Result<String, CallError> {
        self.printed(id, false).await
    }

    /// How the checker prints the type with an alias at the top expanded and nothing cut short: the text a signature's
    /// parameter markers are read from, since the alias's name states no parameter list.
    async fn display_expanded(&self, id: u64) -> Result<String, CallError> {
        self.printed(id, true).await
    }

    async fn printed(&self, id: u64, expanded: bool) -> Result<String, CallError> {
        self.state
            .printed
            .get((id, expanded), || async {
                if expanded { self.rpc.type_to_string_expanded(id).await } else { self.rpc.type_to_string(id).await }
            })
            .await
    }

    /// The members or type arguments of a type, asked once per type however many conversions read them.
    async fn parts(&self, id: u64, kind: Parts) -> Result<Vec<TypeInfo>, CallError> {
        let text = self
            .state
            .parts
            .get((id, kind), || async {
                let fetched = match kind {
                    Parts::Members => self.rpc.members_text(id).await?,
                    Parts::Arguments => self.rpc.type_arguments_text(id).await?,
                };
                Ok(Arc::from(fetched))
            })
            .await?;
        decode(&text)
    }

    /// Whether a type has call signatures, asked once per type.
    async fn callable(&self, id: u64) -> Result<bool, CallError> {
        self.state
            .callable
            .get(id, || async { Ok(!self.rpc.signatures(id, SignatureKind::Call).await?.is_empty()) })
            .await
    }

    /// An alias's type arguments, asked once per type.
    async fn alias_arguments(&self, id: u64) -> Result<Arc<[TypeInfo]>, CallError> {
        self.state.alias_arguments.get(id, || async { Ok(Arc::from(self.rpc.alias_type_arguments(id).await?)) }).await
    }

    /// A class's or interface's base types, asked once per type.
    async fn bases(&self, id: u64) -> Result<Arc<[TypeInfo]>, CallError> {
        self.state.bases.get(id, || async { Ok(Arc::from(self.rpc.base_types(id).await?)) }).await
    }

    /// The generic type a reference instantiates, asked once per type.
    async fn target(&self, id: u64) -> Result<Arc<TypeInfo>, CallError> {
        self.state.targets.get(id, || async { Ok(Arc::new(self.rpc.target_of_type(id).await?)) }).await
    }

    /// The alias a type was written through, when it has one.
    async fn alias_origin(&self, info: &TypeInfo) -> Result<Option<Origin>, CallError> {
        match &info.alias_symbol {
            Some(alias) => self.origin_of(alias, true, info.id).await,
            None => Ok(None),
        }
    }

    /// What declares the type, when it has a name of its own: an alias, or an interface, class or instantiation of one.
    async fn origin(&self, info: &TypeInfo) -> Result<Option<Origin>, CallError> {
        if info.alias_symbol.is_some() {
            return self.alias_origin(info).await;
        }
        if info.object_flags & (flag::OBJECT_CLASS | flag::OBJECT_INTERFACE | flag::OBJECT_REFERENCE) != 0 {
            return self.symbol_origin(info).await;
        }
        Ok(None)
    }

    /// The interface or class a type is, whatever alias it was written through.
    async fn symbol_origin(&self, info: &TypeInfo) -> Result<Option<Origin>, CallError> {
        match &info.symbol {
            Some(symbol) => self.origin_of(symbol, false, info.id).await,
            None => Ok(None),
        }
    }

    /// The declaration behind a symbol, asked once per symbol however many types refer to it.
    async fn origin_of(&self, symbol: &CompactSymbol, alias: bool, type_id: u64) -> Result<Option<Origin>, CallError> {
        self.state
            .origins
            .get((alias, symbol.clone()), || async {
                let found = if alias {
                    self.rpc.alias_symbol(type_id).await?
                } else {
                    self.rpc.symbol_of_type(type_id).await?
                };
                // `__type` and `__object` are the checker's names for a type that has none.
                Ok(found.map(|symbol| Origin::of(&symbol, alias)).filter(|origin| !origin.name.starts_with("__")))
            })
            .await
    }

    async fn type_parameter(&self, info: &TypeInfo) -> Result<PropType, CallError> {
        if info.is_this_type {
            return Ok(named("this".to_string(), Vec::new()));
        }
        let name = match self.rpc.symbol_of_type(info.id).await? {
            Some(symbol) => symbol.name,
            None => self.display(info.id).await?,
        };
        Ok(named(name, Vec::new()))
    }

    async fn literal(&self, info: &TypeInfo) -> Result<PropType, CallError> {
        let flags = info.flags;
        let value = info.value.as_ref();
        let known = if flags & flag::BIG_INT_LITERAL != 0 {
            value.and_then(|value| value.as_str()).and_then(BigIntValue::parse).map(PropType::BigIntLiteral)
        } else if flags & flag::STRING_LITERAL != 0 {
            value.and_then(|value| value.as_str()).map(|text| PropType::StringLiteral(text.to_string()))
        } else {
            value.and_then(|value| value.as_f64()).map(PropType::NumberLiteral)
        };
        let Some(literal) = known else { return Ok(named(self.display(info.id).await?, Vec::new())) };
        if flags & flag::ENUM_LITERAL == 0 {
            return Ok(literal);
        }
        // A member of an enum is its value and keeps the enum's name.
        let Some(member) = self.rpc.symbol_of_type(info.id).await? else { return Ok(literal) };
        let Some(parent) = self.rpc.parent_of_symbol(&member.reference).await? else { return Ok(literal) };
        let value = match literal {
            PropType::StringLiteral(text) => EnumMemberValue::String(text),
            PropType::NumberLiteral(number) => EnumMemberValue::Number(number),
            other => return Ok(other),
        };
        Ok(PropType::EnumMember { enum_name: parent.name.into(), member: member.name.into(), value })
    }

    /// The beta's responses carry neither `value` nor, in some builds, `intrinsicName` for `true` and `false`.
    async fn boolean_value(&self, info: &TypeInfo) -> Result<bool, CallError> {
        if let Some(name) = info.intrinsic_name.as_deref() {
            return Ok(name == "true");
        }
        if let Some(value) = info.value.as_ref().and_then(|value| value.as_bool()) {
            return Ok(value);
        }
        Ok(self.display(info.id).await? == "true")
    }

    async fn template(&self, info: &TypeInfo, cx: &Cx) -> Result<PropType, CallError> {
        let origin = self.alias_origin(info).await?;
        let gate = self.enter(info, origin.as_ref(), cx, MAX_MEMBERS, || self.members_of(info)).await?;
        let (holes, inner) = match gate {
            Gate::Stop(stopped) => return Ok(stopped),
            Gate::Open { parts, inner } => (parts, inner),
        };
        let mut types = self.convert_all(&holes, &inner).await?.into_iter();
        let mut parts = Vec::new();
        for text in &info.texts {
            if !text.is_empty() {
                parts.push(TemplatePart::Text(text.clone()));
            }
            if let Some(hole) = types.next() {
                parts.push(TemplatePart::Type(hole));
            }
        }
        Ok(PropType::TemplateLiteral(parts))
    }

    /// The cut type for a cap: its declaration's name, else how the checker prints it.
    async fn truncated(
        &self,
        info: &TypeInfo,
        origin: Option<&Origin>,
        limit: TruncationLimit,
    ) -> Result<PropType, CallError> {
        let text = match origin {
            Some(origin) => origin.name.clone(),
            None => self.display(info.id).await?,
        };
        Ok(PropType::Truncated { text, limit })
    }

    /// The reference back to a declaration that is being expanded around this type.
    async fn recursive(&self, info: &TypeInfo, origin: &Origin, cx: &Cx) -> Result<PropType, CallError> {
        let args = self.type_arguments_of(info, origin, cx).await?;
        Ok(PropType::Recursive { name: origin.name.clone().into(), args })
    }

    /// The type arguments a name carries: an alias's own, or the instantiation's (without the `this` type the checker
    /// appends to a class or interface).
    async fn type_arguments_of(&self, info: &TypeInfo, origin: &Origin, cx: &Cx) -> Result<Vec<PropType>, CallError> {
        if origin.alias {
            if info.alias_type_arguments.is_empty() {
                return Ok(Vec::new());
            }
            let arguments = self.alias_arguments(info.id).await?;
            return self.convert_all(&arguments, &cx.argument()).await;
        }
        if info.object_flags & flag::OBJECT_REFERENCE == 0 {
            return Ok(Vec::new());
        }
        let arguments = self.parts(info.id, Parts::Arguments).await?;
        self.convert_all(without_this(&arguments), &cx.argument()).await
    }

    async fn named_type(&self, info: &TypeInfo, origin: &Origin, cx: &Cx) -> Result<PropType, CallError> {
        let args = self.type_arguments_of(info, origin, cx).await?;
        Ok(PropType::Named { name: origin.name().into(), args })
    }

    /// The one gate every descent into the parts of a type passes, before the parts are converted. It stops, in this
    /// order, a type that is an instantiation already being expanded around it (a back-reference to its declaration,
    /// whose arguments are the instantiation's), a type past [`MAX_DEPTH`], and a type whose `measure`d parts exceed the
    /// `limits`. `measure` fetches the parts and says how many there are; it is not called for a type stopped before.
    /// Otherwise the parts come back with the context to convert them in.
    async fn enter<T, F, Fut>(
        &self,
        info: &TypeInfo,
        origin: Option<&Origin>,
        cx: &Cx,
        limits: [usize; 2],
        measure: F,
    ) -> Result<Gate<T>, CallError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<(T, usize), CallError>> + Send,
    {
        // The handle is the instantiation: `Box<string>` inside `Box<Box<string>>` is another type from the one around it.
        if let Some(origin) = origin
            && cx.encloses(info.id)
        {
            return Ok(Gate::Stop(self.recursive(info, origin, cx).await?));
        }
        if cx.depth >= MAX_DEPTH {
            return Ok(Gate::Stop(self.truncated(info, origin, TruncationLimit::Depth).await?));
        }
        let (parts, total) = measure().await?;
        if total > cx.limit(limits) {
            let limit = TruncationLimit::Members { total: to_u32(total) };
            return Ok(Gate::Stop(self.truncated(info, origin, limit).await?));
        }
        Ok(Gate::Open { parts, inner: cx.below(origin.map(|_| info.id)) })
    }

    async fn union(&self, info: &TypeInfo, cx: &Cx) -> Result<PropType, CallError> {
        let origin = self.origin(info).await?;
        if let Some(terminal) = origin.as_ref().and_then(Origin::react_terminal) {
            return Ok(terminal);
        }
        // The width is checked below, after React's aliases flattened into the union are recognized: they are wide.
        let gate = self.enter(info, origin.as_ref(), cx, [usize::MAX; 2], || self.members_of(info)).await?;
        let (members, inner) = match gate {
            Gate::Stop(stopped) => return Ok(stopped),
            Gate::Open { parts, inner } => (parts, inner),
        };
        // `ReactNode | (() => void)` arrives with the alias flattened into its members: they are the terminal again.
        let over = members.len() > cx.limit(MAX_MEMBERS);
        let Some((terminal, absorbed)) = self.react_alias_members(&members, over).await? else {
            if over {
                let limit = TruncationLimit::Members { total: to_u32(members.len()) };
                return self.truncated(info, origin.as_ref(), limit).await;
            }
            return Ok(union_of(self.convert_all(&members, &inner).await?));
        };
        let kept: Vec<TypeInfo> = members
            .iter()
            .zip(&absorbed)
            .filter(|(_, absorbed)| !**absorbed)
            .map(|(member, _)| member.clone())
            .collect();
        if kept.len() + 1 > cx.limit(MAX_MEMBERS) {
            let limit = TruncationLimit::Members { total: to_u32(kept.len() + 1) };
            return self.truncated(info, origin.as_ref(), limit).await;
        }
        let mut converted = self.convert_all(&kept, &inner).await?;
        let first = absorbed.iter().position(|absorbed| *absorbed).unwrap_or_default();
        let before = absorbed.iter().take(first).filter(|absorbed| !**absorbed).count();
        converted.insert(before, terminal);
        Ok(union_of(converted))
    }

    /// The members of a union that are a React alias the checker flattened into it, with the terminal they stand for,
    /// when the union holds all of that alias's members. `ReactNode | Fn` and `ElementType | undefined` arrive without
    /// the alias, so what is left to recognize it by is React's own declarations, never the printed text. `ElementType`
    /// is recognized only where the union is wider than the budget: below it the members are listed, which keeps the
    /// props of a constrained `ElementType<P>` in its component types' arguments, as it does at the top of a prop.
    async fn react_alias_members(
        &self,
        members: &[TypeInfo],
        over: bool,
    ) -> Result<Option<(PropType, Vec<bool>)>, CallError> {
        if let Some(absorbed) = self.react_node_members(members).await? {
            return Ok(Some((PropType::ReactNode, absorbed)));
        }
        if !over {
            return Ok(None);
        }
        Ok(self.element_type_members(members).await?.map(|absorbed| (PropType::ElementType, absorbed)))
    }

    /// Which members of a union are those of React's `ElementType`: the tag names of `JSX.IntrinsicElements` as string
    /// literals and `ComponentType`'s two arms, `ComponentClass` and `FunctionComponent`. The tag names are many
    /// ([`MIN_INTRINSIC_TAGS`]), which keeps a union of a few tags and a component type the author's own. Only a literal
    /// that [`is_tag`] is taken: any other string literal is an alternative the author wrote beside `ElementType`, and
    /// the terminal does not stand for it.
    async fn element_type_members(&self, members: &[TypeInfo]) -> Result<Option<Vec<bool>>, CallError> {
        let tags = members.iter().filter(|member| is_tag(member)).count();
        if tags < MIN_INTRINSIC_TAGS {
            return Ok(None);
        }
        let (mut class, mut function) = (false, false);
        let mut absorbed = Vec::with_capacity(members.len());
        for member in members {
            let mut takes = is_tag(member);
            if member.flags & flag::OBJECT != 0
                && member.object_flags & (flag::OBJECT_CLASS | flag::OBJECT_INTERFACE | flag::OBJECT_REFERENCE) != 0
                && let Some(origin) = self.symbol_origin(member).await?
                && origin.in_react()
            {
                match origin.name.as_str() {
                    "ComponentClass" => (class, takes) = (true, true),
                    "FunctionComponent" => (function, takes) = (true, true),
                    _ => {}
                }
            }
            absorbed.push(takes);
        }
        Ok((class && function).then_some(absorbed))
    }

    /// Which members of a union are the members of React's `ReactNode`, when the union holds all of them. The union has
    /// `ReactElement`, `ReactPortal` and an `Iterable` of `ReactNode` (found by its argument's alias) and the primitives
    /// `ReactNode` lists. It then also takes the other members `ReactNode` has (`bigint`, `Promise<AwaitedReactNode>`),
    /// and leaves the rest. A union that has only some of them is the author's own and is expanded.
    async fn react_node_members(&self, members: &[TypeInfo]) -> Result<Option<Vec<bool>>, CallError> {
        let primitive = |flags: u64| flags & (flag::STRING | flag::NUMBER | flag::BOOLEAN | flag::BOOLEAN_LITERAL) != 0;
        let has = |flags: u64| members.iter().any(|member| member.flags & flags != 0);
        let listed = has(flag::STRING)
            && has(flag::NUMBER)
            && has(flag::BOOLEAN | flag::BOOLEAN_LITERAL)
            && has(flag::NULL)
            && has(flag::UNDEFINED);
        if !listed {
            return Ok(None);
        }
        let (mut element, mut portal, mut iterable) = (false, false, false);
        let mut absorbed = Vec::with_capacity(members.len());
        for member in members {
            let flags = member.flags;
            let takes = if primitive(flags) || flags & (flag::BIG_INT | flag::NULL | flag::UNDEFINED) != 0 {
                true
            } else if flags & flag::OBJECT != 0
                && member.object_flags & (flag::OBJECT_CLASS | flag::OBJECT_INTERFACE | flag::OBJECT_REFERENCE) != 0
                && let Some(origin) = self.symbol_origin(member).await?
            {
                let react = origin.in_react() && !origin.alias;
                let lib = origin.in_lib() && !origin.alias;
                if react && origin.name == "ReactElement" {
                    element = true;
                    true
                } else if react && origin.name == "ReactPortal" {
                    portal = true;
                    true
                } else if lib && origin.name == "Iterable" && self.argument_is_alias(member, "ReactNode").await? {
                    iterable = true;
                    true
                } else {
                    lib && origin.name == "Promise" && self.argument_is_alias(member, "AwaitedReactNode").await?
                }
            } else {
                false
            };
            absorbed.push(takes);
        }
        Ok((element && portal && iterable).then_some(absorbed))
    }

    /// Whether the first type argument of an instantiation is React's alias `name`.
    async fn argument_is_alias(&self, info: &TypeInfo, name: &str) -> Result<bool, CallError> {
        let arguments = self.parts(info.id, Parts::Arguments).await?;
        let Some(first) = arguments.first() else { return Ok(false) };
        Ok(self
            .alias_origin(first)
            .await?
            .is_some_and(|origin| origin.in_react() && origin.alias && origin.name == name))
    }

    /// The members of a union, intersection or template literal, and how many there are.
    /// A union's or intersection's members, as the checker lists them.
    pub(crate) async fn members(&self, info: &TypeInfo) -> Result<Vec<TypeInfo>, CallError> {
        self.parts(info.id, Parts::Members).await
    }

    async fn members_of(&self, info: &TypeInfo) -> Result<(Vec<TypeInfo>, usize), CallError> {
        let members = self.parts(info.id, Parts::Members).await?;
        let total = members.len();
        Ok((members, total))
    }

    async fn intersection(&self, info: &TypeInfo, cx: &Cx) -> Result<PropType, CallError> {
        let origin = self.origin(info).await?;
        // A dependency's `Nested<Style>`-like alias is a name, as its interface would be.
        if let Some(origin) = &origin
            && origin.is_boundary()
        {
            return self.named_type(info, origin, cx).await;
        }
        let gate = self.enter(info, origin.as_ref(), cx, MAX_MEMBERS, || self.members_of(info)).await?;
        let (members, inner) = match gate {
            Gate::Stop(stopped) => return Ok(stopped),
            Gate::Open { parts, inner } => (parts, inner),
        };
        let mut converted: Vec<PropType> = Vec::with_capacity(members.len());
        for member in self.convert_all(&members, &inner).await? {
            if !converted.contains(&member) {
                converted.push(member);
            }
        }
        Ok(if converted.len() == 1 { converted.swap_remove(0) } else { PropType::Intersection(converted) })
    }

    async fn object(&self, info: &TypeInfo, cx: &Cx) -> Result<PropType, CallError> {
        if info.is_tuple_type {
            return self.tuple(info, cx).await;
        }
        if info.object_flags & flag::OBJECT_REFERENCE != 0
            && let Some(own) = self.symbol_origin(info).await?
            && own.in_lib()
            && !own.alias
            && matches!(own.name.as_str(), "Array" | "ReadonlyArray")
        {
            return self.array(info, own.name == "ReadonlyArray", cx).await;
        }
        let origin = self.origin(info).await?;
        if let Some(terminal) = origin.as_ref().and_then(Origin::react_terminal) {
            return Ok(terminal);
        }
        let boundary = origin.as_ref().filter(|origin| origin.is_boundary());
        // A dependency's interface is a name unless it is callable; its properties are not asked for.
        if let Some(origin) = boundary
            && !self.callable(info.id).await?
        {
            return self.named_type(info, origin, cx).await;
        }
        // The width is not counted at the gate: only the members that are not the project's own are, below.
        let key = map_key(info, origin.as_ref());
        let gate = self
            .enter(info, origin.as_ref(), cx, [usize::MAX; 2], || async {
                let Some(key) = key else { return Ok((Listed::Members(self.rpc.object_members(info.id).await?), 0)) };
                if let Some(outside) = self.settled(&key).filter(|outside| *outside > cx.limit(MAX_FIELDS)) {
                    return Ok((Listed::Counted(outside), 0));
                }
                let members = self.rpc.object_members(info.id).await?;
                self.settle(key, info, &members).await;
                Ok((Listed::Members(members), 0))
            })
            .await?;
        let (listed, inner) = match gate {
            Gate::Stop(stopped) => return Ok(stopped),
            Gate::Open { parts, inner } => (parts, inner),
        };
        let members = match listed {
            Listed::Members(members) => members,
            Listed::Counted(outside) => {
                return self.over_budget(info, origin.as_ref(), Excess::counted(outside), cx, &inner).await;
            }
        };
        if let Some(origin) = boundary
            && !members.properties.is_empty()
        {
            return self.named_type(info, origin, cx).await;
        }
        let outside = members.properties.iter().filter(|property| !is_own(property)).count();
        if outside > cx.limit(MAX_FIELDS) {
            return self.over_budget(info, origin.as_ref(), Excess::of(members), cx, &inner).await;
        }
        let ObjectMembers { calls, constructs, properties, indexes } = members;

        // Which of a signature's parameters are optional is read from the printed type here, and nowhere else.
        let Some(markers) = self.printed_markers(info.id, &calls, &constructs).await? else {
            return self.unreadable(info, boundary, cx).await;
        };
        let mut signatures = Vec::with_capacity(calls.len() + constructs.len());
        for (kind, group, printed) in
            [(Kind::Call, &calls, &markers.calls), (Kind::Construct, &constructs, &markers.constructs)]
        {
            for (index, signature) in group.iter().enumerate() {
                let printed = printed.get(index).map(Vec::as_slice);
                let Some((type_params, params, return_type)) = self.signature_parts(signature, printed, &inner).await?
                else {
                    return self.unreadable(info, boundary, cx).await;
                };
                signatures.push(CallSignature { kind, type_params, params, return_type });
            }
        }
        if signatures.len() == 1 && calls.len() == 1 && properties.is_empty() && indexes.is_empty() {
            let CallSignature { type_params, params, return_type, .. } = signatures.swap_remove(0);
            return Ok(PropType::Function { type_params, params, return_type: Box::new(return_type) });
        }
        let fields = self.fields((info.id, Listing::All), &properties, &indexes, &inner).await?;
        if signatures.is_empty() {
            return Ok(PropType::Object(fields));
        }
        Ok(PropType::Callable { signatures, fields })
    }

    /// An object with more members from outside the project (inherited from a dependency or the lib) than the budget
    /// lists. What the project declared itself is never cut. The rest stands as what it is named through: the utility
    /// wrapper that built the type (`Omit<HTMLAttributes<HTMLDivElement>, "color">`), or the base types of the interface
    /// or class that inherits it. When neither can be named, the rest is a [`PropType::Truncated`] with the real count.
    async fn over_budget(
        &self,
        info: &TypeInfo,
        origin: Option<&Origin>,
        excess: Excess,
        cx: &Cx,
        inner: &Cx,
    ) -> Result<PropType, CallError> {
        let Excess { signatures, outside, own, indexes } = excess;
        let cut = TruncationLimit::Members { total: to_u32(outside) };
        // A type with signatures is a function with properties: its shape is not a set of fields to split.
        if signatures {
            return self.truncated(info, origin, cut).await;
        }
        if let Some(origin) = origin
            && origin.alias
            && let Some(wrapper) = self.wrapper(info, origin, cx).await?
        {
            return Ok(wrapper);
        }
        // The declaration of a class or interface has base types; an instantiation of a generic one (`Box<string>`, only a
        // reference) does not state them in terms of its arguments, so it is cut.
        let layers = if origin.is_some_and(|origin| !origin.alias) && states_bases(info) {
            self.base_layers(info, cx).await?
        } else {
            None
        };
        let mut parts = Vec::new();
        if !own.is_empty() || !indexes.is_empty() {
            parts.push(PropType::Object(self.fields((info.id, Listing::Own), &own, &indexes, inner).await?));
        }
        match layers {
            Some(layers) => parts.extend(layers),
            None => parts.push(self.truncated(info, origin, cut).await?),
        }
        Ok(if parts.len() == 1 { parts.swap_remove(0) } else { PropType::Intersection(parts) })
    }

    /// What a type declared as `interface A extends B, C` stands on: each base type named (see [`Self::layer`]), a base
    /// the project declares seen through to its own bases (its members are the project's own and are listed). `None`
    /// when a base is neither.
    async fn base_layers(&self, info: &TypeInfo, cx: &Cx) -> Result<Option<Vec<PropType>>, CallError> {
        let mut layers: Vec<PropType> = Vec::new();
        let mut pending: Vec<TypeInfo> = self.bases(info.id).await?.to_vec();
        pending.reverse();
        while let Some(base) = pending.pop() {
            if let Some(layer) = self.layer(&base, cx).await? {
                if !layers.contains(&layer) {
                    layers.push(layer);
                }
                continue;
            }
            // A base declared in the project: its members are already among the type's own, and what it inherits is
            // seen through to its own bases. An instantiation of a generic one does not state them, so what it
            // inherits would be missing from the answer: the type is cut instead, with its count.
            let declared_here = match self.origin(&base).await? {
                Some(origin) => !origin.alias && !origin.in_dependency() && !origin.in_lib(),
                None => false,
            };
            if !declared_here || !states_bases(&base) {
                return Ok(None);
            }
            let mut inherited = self.bases(base.id).await?.to_vec();
            inherited.reverse();
            pending.extend(inherited);
        }
        // Members came from somewhere: bases that account for none of them are not an answer.
        Ok((!layers.is_empty()).then_some(layers))
    }

    /// The lib's utility alias (`Omit`, `Pick`, `Partial`, `Required`, `Readonly`) a type was written through, kept as a
    /// name with its arguments when what it applies to has a name of its own (see [`Self::layer`]).
    async fn wrapper(&self, info: &TypeInfo, origin: &Origin, cx: &Cx) -> Result<Option<PropType>, CallError> {
        if !origin.in_lib() || !UTILITIES.contains(&origin.name.as_str()) || info.alias_type_arguments.is_empty() {
            return Ok(None);
        }
        let arguments = self.alias_arguments(info.id).await?;
        let Some((first, keys)) = arguments.split_first() else { return Ok(None) };
        let Some(applied) = Box::pin(self.layer(first, cx)).await? else { return Ok(None) };
        let mut args = vec![applied];
        args.extend(self.convert_all(keys, &cx.argument()).await?);
        Ok(Some(PropType::Named { name: origin.name.clone().into(), args }))
    }

    /// A type that is named instead of expanded because the name says more than its members would: a React DOM
    /// attribute type as [`PropType::HtmlAttributes`] (recognized by the declaring file and the interface's name, and the
    /// element read from its type argument, never from the printed text), a utility wrapper over one (see
    /// [`Self::wrapper`]), or an object a dependency or the lib declares, with its arguments. `None` for any other type.
    async fn layer(&self, info: &TypeInfo, cx: &Cx) -> Result<Option<PropType>, CallError> {
        let Some(origin) = self.origin(info).await? else { return Ok(None) };
        if let Some(family) = self.html_family(info, &origin).await? {
            return Ok(Some(family));
        }
        if origin.alias
            && let Some(wrapper) = self.wrapper(info, &origin, cx).await?
        {
            return Ok(Some(wrapper));
        }
        if origin.is_boundary() {
            return Ok(Some(self.named_type(info, &origin, cx).await?));
        }
        Ok(None)
    }

    /// The element of the attribute layer `info` is: [`Self::html_family`]'s, and for an attribute type whose argument
    /// names no one element (`HTMLAttributes<HTMLElement>`, `HTMLHeadingElement` for `h1` to `h6`), directly or as
    /// `DetailedHTMLProps`' first argument, the one its name stands for (`div`, [`html_element_for`]), as the structural
    /// resolver names it. A layer's element only groups its attributes; a prop's type is never named from a guess.
    async fn layer_element(&self, info: &TypeInfo, origin: &Origin) -> Result<Option<String>, CallError> {
        if let Some(PropType::HtmlAttributes { element, .. }) = self.html_family(info, origin).await? {
            return Ok(Some(element));
        }
        if !origin.in_react() {
            return Ok(None);
        }
        let attributes = match origin.alias {
            false => Some(origin.clone()),
            true if origin.name == "DetailedHTMLProps" && !info.alias_type_arguments.is_empty() => {
                let arguments = self.alias_arguments(info.id).await?;
                match arguments.first() {
                    Some(first) => self.origin(first).await?.filter(|inner| inner.in_react() && !inner.alias),
                    None => None,
                }
            }
            true => None,
        };
        Ok(attributes.and_then(|attributes| html_element_for(&attributes.name)).map(str::to_string))
    }

    /// The attributes of a DOM element, when `info` is one of React's attribute types for it: `HTMLAttributes<T>` and
    /// the element-specific `*HTMLAttributes<T>`, `HTMLProps<T>`, `SVGAttributes<T>`, and `DetailedHTMLProps<A, T>`
    /// through its first argument. The element comes from the interface's name where it names one (`AnchorHTMLAttributes`
    /// is `a`), else from its type argument (`HTMLAttributes<HTMLSpanElement>` is `span`); a type argument that names no
    /// known element leaves the type unrecognized, since `div` would be a guess.
    async fn html_family(&self, info: &TypeInfo, origin: &Origin) -> Result<Option<PropType>, CallError> {
        if !origin.in_react() {
            return Ok(None);
        }
        if origin.alias {
            if origin.name != "DetailedHTMLProps" || info.alias_type_arguments.is_empty() {
                return Ok(None);
            }
            let arguments = self.alias_arguments(info.id).await?;
            let Some(attributes) = arguments.first() else { return Ok(None) };
            return match self.origin(attributes).await? {
                Some(inner) if !inner.alias => Box::pin(self.html_family(attributes, &inner)).await,
                _ => Ok(None),
            };
        }
        let element = match origin.name.as_str() {
            "HTMLAttributes" | "DOMAttributes" | "HTMLProps" | "AllHTMLAttributes" | "SVGAttributes" | "SVGProps" => {
                let arguments = self.parts(info.id, Parts::Arguments).await?;
                let Some(element) = without_this(&arguments).first() else { return Ok(None) };
                let Some(declared) = self.symbol_origin(element).await? else { return Ok(None) };
                html_element_from_type_arg(&declared.name)
            }
            name => html_element_for(name),
        };
        Ok(element.map(|element| PropType::HtmlAttributes { element: element.to_string(), omitted: Vec::new() }))
    }

    async fn array(&self, info: &TypeInfo, readonly: bool, cx: &Cx) -> Result<PropType, CallError> {
        // Only an alias can name an array that contains itself (`type Loop = Loop[]`); `Array` is the lib's.
        let origin = self.alias_origin(info).await?;
        let gate = self
            .enter(info, origin.as_ref(), cx, MAX_MEMBERS, || async {
                let arguments = self.parts(info.id, Parts::Arguments).await?;
                let total = arguments.len();
                Ok((arguments, total))
            })
            .await?;
        let (arguments, inner) = match gate {
            Gate::Stop(stopped) => return Ok(stopped),
            Gate::Open { parts, inner } => (parts, inner),
        };
        let Some(element) = arguments.first() else {
            return Ok(named(self.display(info.id).await?, Vec::new()));
        };
        let element = PropType::Array(Box::new(self.convert(element, &inner).await?));
        // `readonly T[]` is `ReadonlyArray<T>`: the same reference through another declaration.
        Ok(if readonly { PropType::Readonly(Box::new(element)) } else { element })
    }

    async fn tuple(&self, info: &TypeInfo, cx: &Cx) -> Result<PropType, CallError> {
        let origin = self.alias_origin(info).await?;
        let gate = self
            .enter(info, origin.as_ref(), cx, MAX_MEMBERS, || async {
                // The reference carries the arguments; the tuple type it instantiates carries how each element is declared.
                let arguments = self.parts(info.id, Parts::Arguments).await?;
                let target = self.target(info.id).await?;
                let total = arguments.len();
                Ok(((arguments, target), total))
            })
            .await?;
        let ((arguments, target), inner) = match gate {
            Gate::Stop(stopped) => return Ok(stopped),
            Gate::Open { parts, inner } => (parts, inner),
        };
        let labels = if target.labeled_element_declarations.is_empty() {
            None
        } else {
            tuple_labels(&self.display(info.id).await?, arguments.len())
        };
        let element_types = self.convert_all(&arguments, &inner).await?;
        let mut elements = Vec::with_capacity(arguments.len());
        for (index, element_type) in element_types.into_iter().enumerate() {
            let element_flags = target.element_flags.get(index).copied().unwrap_or(1);
            let kind = if element_flags & flag::ELEMENT_VARIADIC != 0 {
                TupleElementKind::Variadic
            } else if element_flags & flag::ELEMENT_REST != 0 {
                TupleElementKind::Rest
            } else if element_flags & flag::ELEMENT_OPTIONAL != 0 {
                TupleElementKind::Optional
            } else {
                TupleElementKind::Required
            };
            let label = labels.as_ref().and_then(|labels| labels.get(index)).and_then(|label| TupleLabel::new(label));
            // An optional element's type argument includes the `undefined` of leaving it out.
            let element_type = without_undefined(element_type, kind == TupleElementKind::Optional);
            elements.push(TupleElement { element_type, kind, label });
        }
        let tuple = PropType::Tuple(elements);
        Ok(if target.readonly { PropType::Readonly(Box::new(tuple)) } else { tuple })
    }

    /// The fields of an object type: `properties` are the ones `listed` names (the type's handle and which of its
    /// properties), then its index signatures.
    async fn fields(
        &self,
        listed: (u64, Listing),
        properties: &[SymbolInfo],
        indexes: &[IndexInfo],
        cx: &Cx,
    ) -> Result<Vec<ObjectField>, CallError> {
        let references: Vec<_> = properties.iter().map(|property| &property.reference).collect();
        let types: Arc<[Arc<TypeInfo>]> = if references.is_empty() {
            Arc::from([])
        } else {
            self.state
                .field_types
                .get(listed, || async { Ok(self.shared_types(self.rpc.types_of_symbols(&references).await?)) })
                .await?
        };
        let mut fields = Vec::with_capacity(properties.len() + indexes.len());
        // Converted a chunk at a time, and no further once the fields are past the size budget: the object is cut then
        // whatever its other members are ([`Self::convert`]), so converting them only costs memory (a Chakra provider's
        // `value: Partial<Props>` of 700 style props took 490 MiB before its cut).
        for (properties, types) in properties.chunks(FIELD_CHUNK).zip(types.chunks(FIELD_CHUNK)) {
            let converted = self.convert_all(types, cx).await?;
            for (property, prop_type) in properties.iter().zip(converted) {
                let required = property.flags & flag::SYMBOL_OPTIONAL == 0;
                let prop_type = without_undefined(prop_type, !required);
                fields.push(ObjectField::new(property.member_name().to_string(), prop_type, required, String::new()));
            }
            if fields_past_size_budget(&fields, MAX_SIZE) {
                return Ok(fields);
            }
        }
        let mut sides: Vec<&TypeInfo> = Vec::with_capacity(indexes.len() * 2);
        for index in indexes {
            sides.extend([&index.key_type, &index.value_type]);
        }
        let mut sides = self.convert_all(&sides, cx).await?.into_iter();
        for index in indexes {
            let (Some(key), Some(value)) = (sides.next(), sides.next()) else { break };
            let mut field = ObjectField::new("key", value, true, String::new());
            field.readonly = index.is_readonly;
            field.index_key = Some(Box::new(key));
            fields.push(field);
        }
        // Fields past the size budget are cut with the object they belong to, which holds them all: the conversion of
        // that object ([`Self::convert`]) replaces it with its name, and whether a property is `readonly` reaches
        // nothing.
        if !references.is_empty() && !fields_past_size_budget(&fields, MAX_SIZE) {
            let readonly = self.readonly(listed, properties, &references).await?;
            for (field, readonly) in fields.iter_mut().zip(readonly.iter()) {
                field.readonly = *readonly;
            }
        }
        Ok(fields)
    }

    /// Whether each property of `listed` is `readonly`: what the property answer settles
    /// ([`SymbolInfo::settled_readonly`]), and the checker's answer for the rest. `references` are the properties' own,
    /// one each, which [`Self::fields`] has already gathered. Kept by (handle, listing) like every answer about a list,
    /// so a list read again is not worked out again; a list the answer settles entirely sends nothing, and one it
    /// settles not at all is the checker's answer as it comes. The only caller is past the size budget, so a cut
    /// object's properties are not classified.
    async fn readonly(
        &self,
        listed: (u64, Listing),
        properties: &[SymbolInfo],
        references: &[&SymbolRef],
    ) -> Result<Arc<[bool]>, CallError> {
        debug_assert_eq!(references.len(), properties.len(), "the references are of another list");
        let readonly = self
            .state
            .readonly
            .get(listed, || async {
                #[cfg(test)]
                self.rpc.note("readonly classified", properties.len() as u64);
                // Nothing to merge until a property is settled: a list the answer settles not at all gets no vector.
                let mut settled: Option<Vec<Option<bool>>> = None;
                // Counted as the properties are classified, so the references to ask are sized without another pass.
                let mut unresolved = 0;
                for (index, property) in properties.iter().enumerate() {
                    match property.settled_readonly() {
                        Some(value) => settled
                            .get_or_insert_with(|| {
                                #[cfg(test)]
                                self.rpc.note("readonly merge data", 1);
                                // Room for every property now, so the push after an unresolved prefix does not grow it.
                                let mut merge = Vec::with_capacity(properties.len());
                                merge.resize(index, None);
                                merge
                            })
                            .push(Some(value)),
                        None => {
                            unresolved += 1;
                            settled.iter_mut().for_each(|settled| settled.push(None));
                        }
                    }
                }
                let wrong_length = || CallError::Rejected("an isReadonlySymbol batch of another length".to_string());
                let Some(settled) = settled else {
                    // `batch` fails a batch that does not get one answer per request.
                    let answers = self.rpc.readonly_symbols(references).await?;
                    return (answers.len() == properties.len()).then(|| Arc::from(answers)).ok_or_else(wrong_length);
                };
                let mut asked: Vec<&SymbolRef> = Vec::with_capacity(unresolved);
                if unresolved > 0 {
                    #[cfg(test)]
                    self.rpc.note("readonly references built", 1);
                    asked.extend(
                        references.iter().zip(&settled).filter(|(_, settled)| settled.is_none()).map(|(r, _)| *r),
                    );
                }
                let answers = if asked.is_empty() { Vec::new() } else { self.rpc.readonly_symbols(&asked).await? };
                Self::merge_flags(&settled, unresolved, answers).ok_or_else(wrong_length)
            })
            .await?;
        // `listed` names the same symbol list every time, so the cached flags are one per property.
        debug_assert_eq!(readonly.len(), properties.len(), "the cached readonly flags are of another list");
        Ok(readonly)
    }

    /// The flags of a list in property order: each settled one, and the next of the checker's `answers` for each that
    /// is not. `unresolved` is how many are not; fewer answers than that is `None`, since a missing answer is never
    /// read as `false` (silence as evidence). The flags are collected straight into the shared slice from an
    /// exact-size iterator, so a fully settled list costs that one allocation and no copy out of a vector.
    fn merge_flags(settled: &[Option<bool>], unresolved: usize, answers: Vec<bool>) -> Option<Arc<[bool]>> {
        if answers.len() < unresolved {
            return None;
        }
        debug_assert_eq!(settled.iter().filter(|settled| settled.is_none()).count(), unresolved);
        let mut answers = answers.into_iter();
        // The `false` is never reached: there is an answer for each unsettled property, as checked above.
        Some(settled.iter().map(|settled| settled.or_else(|| answers.next()).unwrap_or(false)).collect())
    }

    /// The parameter markers of the signatures of an object type, as the checker prints the type (see
    /// [`crate::printed`]): the only source of which parameters are optional, since the API's parameter symbols do not
    /// say. `None` when some signature has a parameter and the printed type does not state one entry per signature.
    async fn printed_markers(
        &self,
        id: u64,
        calls: &[SignatureInfo],
        constructs: &[SignatureInfo],
    ) -> Result<Option<SignatureMarkers>, CallError> {
        if !calls.iter().chain(constructs).any(|signature| !signature.parameters.is_empty()) {
            let none = |count: usize| vec![Vec::new(); count];
            return Ok(Some(SignatureMarkers { calls: none(calls.len()), constructs: none(constructs.len()) }));
        }
        let stated = signature_markers(&self.display_expanded(id).await?);
        Ok(stated.filter(|stated| stated.calls.len() == calls.len() && stated.constructs.len() == constructs.len()))
    }

    /// A callable type whose signatures cannot be read ([`Self::unreadable_signatures`]): a dependency's interface is its
    /// name, as a non-callable one is (MUI's `StorageManager`, which the checker prints by name, so no marker is read).
    async fn unreadable(&self, info: &TypeInfo, boundary: Option<&Origin>, cx: &Cx) -> Result<PropType, CallError> {
        match boundary {
            Some(origin) => self.named_type(info, origin, cx).await,
            None => self.unreadable_signatures(info.id).await,
        }
    }

    /// A type whose signatures state parameters that cannot be told optional from required is not given a shape that
    /// would assert one of them: it is opaque, with how the checker prints it.
    async fn unreadable_signatures(&self, id: u64) -> Result<PropType, CallError> {
        Ok(degraded_type(self.display_expanded(id).await?, OpaqueReason::UnsupportedExpression))
    }

    /// One signature's type parameters, parameters and return type; `None` when a parameter that is not the rest
    /// parameter has no marker, since whether it is optional is then unknown and is not guessed.
    async fn signature_parts(
        &self,
        signature: &SignatureInfo,
        printed: Option<&[Marker]>,
        cx: &Cx,
    ) -> Result<Option<(Vec<String>, Vec<FunctionParam>, PropType)>, CallError> {
        let parameters = self.rpc.parameters(signature.id).await?;
        let has_rest = signature.flags & flag::SIGNATURE_HAS_REST_PARAMETER != 0;
        // A printed signature that does not give one entry per parameter states none of them.
        let markers = printed.filter(|markers| markers.len() == parameters.len());
        let known_without_markers = usize::from(has_rest);
        if markers.is_none() && parameters.len() > known_without_markers {
            return Ok(None);
        }
        let references: Vec<_> = parameters.iter().map(|parameter| &parameter.reference).collect();
        let types = if references.is_empty() { Vec::new() } else { self.rpc.types_of_symbols(&references).await? };
        let converted = self.convert_all(&types, cx).await?;
        let mut params = Vec::with_capacity(parameters.len());
        for (index, (parameter, param_type)) in parameters.iter().zip(converted).enumerate() {
            let marker = markers.and_then(|markers| markers.get(index)).copied().unwrap_or_default();
            let rest = marker.rest || (has_rest && index + 1 == parameters.len());
            let optional = marker.optional && !rest;
            let param_type = without_undefined(param_type, optional);
            // A destructured parameter has no name of its own; the checker calls it `__0`.
            let name = (!is_destructured(&parameter.name)).then(|| parameter.name.clone());
            params.push(FunctionParam { name, param_type, optional, rest });
        }
        let return_info = self.rpc.return_type(signature.id).await?;
        let return_type = self.convert(&return_info, cx).await?;
        let mut type_params = Vec::new();
        if !signature.type_parameters.is_empty() {
            for parameter in self.rpc.type_parameters(signature.id).await? {
                match self.rpc.symbol_of_type(parameter.id).await? {
                    Some(symbol) => type_params.push(symbol.name),
                    None => type_params.push(self.display(parameter.id).await?),
                }
            }
        }
        Ok(Some((type_params, params, return_type)))
    }
}

fn is_destructured(name: &str) -> bool {
    name.strip_prefix("__").is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
}

fn to_u32(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn named(name: String, args: Vec<PropType>) -> PropType {
    PropType::Named { name: name.into(), args }
}

/// The types whose conversion needs nothing but their flags.
fn simple(info: &TypeInfo) -> Option<PropType> {
    let flags = info.flags;
    // `boolean` is the union `false | true` and carries both flags.
    if flags & flag::BOOLEAN != 0 {
        return Some(PropType::Boolean);
    }
    let known = [
        (flag::ANY, PropType::Any),
        (flag::UNKNOWN, PropType::Unknown),
        (flag::UNDEFINED, PropType::Undefined),
        (flag::NULL, PropType::Null),
        (flag::VOID, PropType::Void),
        (flag::NEVER, PropType::Never),
        (flag::STRING, PropType::String),
        (flag::NUMBER, PropType::Number),
        (flag::BIG_INT, PropType::BigInt),
        (flag::ES_SYMBOL, named("symbol".to_string(), Vec::new())),
        (flag::NON_PRIMITIVE, named("object".to_string(), Vec::new())),
    ];
    known.into_iter().find(|(bit, _)| flags & bit != 0).map(|(_, converted)| converted)
}

/// A union of converted members: `false | true` is `boolean`, a union inside a union is flattened, a repeated member
/// is kept once, and a union of one is that member.
pub(crate) fn union_of(converted: Vec<PropType>) -> PropType {
    let mut flat = Vec::with_capacity(converted.len());
    for member in converted {
        match member {
            PropType::Union(inner) => flat.extend(inner),
            other => flat.push(other),
        }
    }
    let both_booleans = flat.contains(&PropType::BoolLiteral(true)) && flat.contains(&PropType::BoolLiteral(false));
    let mut members: Vec<PropType> = Vec::with_capacity(flat.len());
    for member in flat {
        let member = match member {
            PropType::BoolLiteral(_) if both_booleans => PropType::Boolean,
            other => other,
        };
        if !members.contains(&member) {
            members.push(member);
        }
    }
    if members.len() == 1 { members.swap_remove(0) } else { PropType::Union(members) }
}

/// An optional prop's type includes `undefined`; react-docgen-typescript drops it, as does the structural result.
pub(crate) fn without_undefined(prop_type: PropType, optional: bool) -> PropType {
    match prop_type {
        PropType::Union(members) if optional => {
            let mut kept: Vec<PropType> = members.into_iter().filter(|m| *m != PropType::Undefined).collect();
            if kept.len() == 1 { kept.swap_remove(0) } else { PropType::Union(kept) }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_of(flags: u64, object_flags: u64) -> TypeInfo {
        serde_json::from_value(serde_json::json!({ "id": 1, "flags": flags, "objectFlags": object_flags })).unwrap()
    }

    fn property(fields: serde_json::Value) -> SymbolInfo {
        let mut symbol = serde_json::json!({
            "reference": { "kind": 1, "id": 40, "snapshot": 2 },
            "name": "size",
            "flags": 0,
            "declarations": ["12.170.#1./p/a.ts"],
            "parent": { "id": 9, "file": "3" },
        });
        if let (Some(symbol), serde_json::Value::Object(fields)) = (symbol.as_object_mut(), fields) {
            symbol.extend(fields);
        }
        serde_json::from_value(symbol).unwrap()
    }

    /// The size budget holds no type under 256 KiB of JSON: no type takes fewer bytes than [`MIN_TYPE_BYTES`], so a type
    /// of more than [`MAX_SIZE`] types takes more than 256 KiB.
    #[test]
    fn no_type_under_256_kib_of_json_passes_the_size_budget() {
        let leaves = [
            PropType::String,
            PropType::Number,
            PropType::Boolean,
            PropType::Null,
            PropType::Undefined,
            PropType::Any,
            PropType::Never,
            PropType::Unknown,
            PropType::Void,
            PropType::BigInt,
            PropType::ReactNode,
            PropType::CssProperties,
            PropType::ElementType,
            PropType::SxProps,
        ];
        let smallest = leaves.iter().map(|leaf| serde_json::to_string(leaf).unwrap().len()).min();
        assert_eq!(smallest, Some(MIN_TYPE_BYTES));

        // About the smallest type past the budget, a union of that many `any`, is more than 256 KiB; one type fewer fits.
        let wide = PropType::Union(vec![PropType::Any; MAX_SIZE]);
        assert!(past_size_budget(&wide, MAX_SIZE));
        assert!(serde_json::to_string(&wide).unwrap().len() > 256 * 1024);
        assert!(!past_size_budget(&PropType::Union(vec![PropType::Any; MAX_SIZE - 1]), MAX_SIZE));
    }

    /// Every type inside a type counts toward its size, wherever it sits: fields and index keys, signatures, arguments,
    /// tuple elements and template holes.
    #[test]
    fn every_type_inside_a_type_counts_toward_its_size() {
        let field = |prop_type| ObjectField {
            name: "a".into(),
            prop_type,
            required: true,
            description: String::new(),
            readonly: false,
            index_key: Some(Box::new(PropType::String)),
        };
        let param = |param_type| FunctionParam { name: None, param_type, optional: false, rest: false };
        let ty = PropType::Union(vec![
            PropType::Object(vec![field(PropType::Number)]),
            PropType::Named {
                name: "Box".into(),
                args: vec![PropType::Tuple(vec![TupleElement::required(PropType::Null)])],
            },
            PropType::Function {
                type_params: vec![],
                params: vec![param(PropType::Any)],
                return_type: Box::new(PropType::Void),
            },
            PropType::TemplateLiteral(vec![TemplatePart::Text("x".into()), TemplatePart::Type(PropType::Number)]),
        ]);
        // union, object, number, string, named, tuple, null, function, any, void, template, number
        assert!(!past_size_budget(&ty, 12));
        assert!(past_size_budget(&ty, 11));
    }

    /// A condition object as Chakra's style props hold it many times over: fields each cut or a back-reference.
    fn conditions(required: bool, last: PropType) -> PropType {
        let field = |name: &str, prop_type| ObjectField {
            name: name.into(),
            prop_type,
            required,
            description: String::new(),
            readonly: false,
            index_key: None,
        };
        PropType::Object(vec![
            field("_hover", PropType::Truncated { text: "SystemStyleObject".into(), limit: TruncationLimit::Depth }),
            field("_focus", PropType::Recursive { name: "Conditions".into(), args: vec![PropType::String] }),
            field("base", PropType::Union(vec![PropType::StringLiteral("sm".into()), last])),
        ])
    }

    /// Equal trees, built apart, are held once; a tree that differs anywhere, also where the fingerprint does not look
    /// (a field's flag) or only by the sign of a zero, is held apart, and each held tree is equal to the one shared.
    #[test]
    fn equal_trees_are_held_once_and_any_difference_keeps_them_apart() {
        let trees = Trees::default();
        let first = trees.share(&conditions(true, PropType::NumberLiteral(1.0)));
        let again = trees.share(&conditions(true, PropType::NumberLiteral(1.0)));
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(*first, conditions(true, PropType::NumberLiteral(1.0)));

        let flag = trees.share(&conditions(false, PropType::NumberLiteral(1.0)));
        assert_eq!(fingerprint(&flag), fingerprint(&first));
        assert!(!Arc::ptr_eq(&flag, &first));
        assert_eq!(*flag, conditions(false, PropType::NumberLiteral(1.0)));

        let zero = trees.share(&conditions(true, PropType::NumberLiteral(0.0)));
        let negative = trees.share(&conditions(true, PropType::NumberLiteral(-0.0)));
        assert!(!Arc::ptr_eq(&zero, &negative));
        // Neither `-0` nor NaN is held, so no later tree is matched against them by an equality that cannot tell.
        assert_eq!(fingerprint(&negative), None);
        assert_eq!(fingerprint(&conditions(true, PropType::NumberLiteral(f64::NAN))), None);
        let held: usize = trees.by_fingerprint.lock().unwrap().values().map(Vec::len).sum();
        assert_eq!(held, 3);
        assert_eq!(
            serde_json::to_string(&*negative).unwrap(),
            serde_json::to_string(&conditions(true, PropType::NumberLiteral(-0.0))).unwrap()
        );

        // NaN is equal to nothing, so it is never shared, and still recalled as converted.
        let nan = trees.share(&conditions(true, PropType::NumberLiteral(f64::NAN)));
        let nan_again = trees.share(&conditions(true, PropType::NumberLiteral(f64::NAN)));
        assert!(!Arc::ptr_eq(&nan, &nan_again));
        assert_eq!(
            serde_json::to_string(&*nan).unwrap(),
            serde_json::to_string(&conditions(true, PropType::NumberLiteral(f64::NAN))).unwrap()
        );
    }

    /// The fingerprint tells apart trees that hold the same types in another shape, so a bucket rarely holds more than
    /// one: `A | (B | C)` and `(A | B) | C`, and an object's fields by name.
    #[test]
    fn the_fingerprint_reads_the_shape_and_the_names() {
        let union = PropType::Union;
        let a = || PropType::StringLiteral("a".into());
        let b = || PropType::StringLiteral("b".into());
        assert_ne!(
            fingerprint(&union(vec![a(), union(vec![b(), PropType::Null])])),
            fingerprint(&union(vec![union(vec![a(), b()]), PropType::Null]))
        );
        assert_ne!(fingerprint(&union(vec![a()])), fingerprint(&union(vec![b()])));
        let renamed = match conditions(true, PropType::Null) {
            PropType::Object(mut fields) => {
                if let Some(field) = fields.first_mut() {
                    field.name = "_active".into();
                }
                PropType::Object(fields)
            }
            other => other,
        };
        assert_ne!(fingerprint(&renamed), fingerprint(&conditions(true, PropType::Null)));
    }

    /// A key borrowed from a property finds the owned key kept for an equal property, read from an answer of its own,
    /// and no key that differs from it in any part.
    #[test]
    fn a_borrowed_prop_key_names_the_kept_key_of_an_equal_property_and_no_other() {
        let prop_type = type_of(flag::STRING, 0);
        let kept = property(serde_json::json!({}));
        let kept_key = PropKey::of(&kept, &prop_type, true, false);
        let stored = kept_key.to_kept();
        let asked = property(serde_json::json!({}));

        let found = PropKey::of(&asked, &prop_type, true, false);

        assert!(found.names(&stored));
        assert_eq!(found.hash, kept_key.hash);
        assert_eq!(found, kept_key);
        let other_type = type_of(flag::NUMBER, 0);
        let other_type = TypeInfo { id: 2, ..other_type };
        let differing = [
            property(serde_json::json!({ "name": "tone" })),
            property(serde_json::json!({ "flags": flag::SYMBOL_OPTIONAL })),
            property(serde_json::json!({ "declarations": ["12.170.#1./p/b.ts"] })),
            property(serde_json::json!({ "parent": { "id": 10, "file": "3" } })),
            property(serde_json::json!({ "parent": null })),
        ];
        for other in &differing {
            assert!(!PropKey::of(other, &prop_type, true, false).names(&stored), "{other:?}");
        }
        assert!(!PropKey::of(&asked, &other_type, true, false).names(&stored));
        assert!(!PropKey::of(&asked, &prop_type, false, false).names(&stored));
        assert!(!PropKey::of(&asked, &prop_type, true, true).names(&stored));
        // A property with no declaration is named by its symbol's reference.
        let synthetic =
            |id: u64| property(serde_json::json!({ "declarations": [], "reference": { "kind": 1, "id": id } }));
        let (first, again, other) = (synthetic(50), synthetic(50), synthetic(51));
        let stored = PropKey::of(&first, &prop_type, true, false).to_kept();
        assert!(PropKey::of(&again, &prop_type, true, false).names(&stored));
        assert!(!PropKey::of(&other, &prop_type, true, false).names(&stored));
    }

    #[test]
    fn the_bases_of_a_declaration_are_its_own_and_those_of_an_instantiation_are_its_generic_targets() {
        assert_eq!(BasesOf::of(&type_of(flag::OBJECT, flag::OBJECT_INTERFACE)), BasesOf::Itself);
        assert_eq!(BasesOf::of(&type_of(flag::OBJECT, flag::OBJECT_CLASS)), BasesOf::Itself);
        assert_eq!(BasesOf::of(&type_of(flag::OBJECT, flag::OBJECT_REFERENCE)), BasesOf::Generic);
    }

    #[test]
    fn a_type_literal_has_no_bases_and_a_type_that_is_not_an_object_is_not_known_to() {
        assert_eq!(BasesOf::of(&type_of(flag::OBJECT, 16)), BasesOf::None);
        for flags in [flag::UNION, flag::TYPE_PARAMETER, flag::CONDITIONAL, flag::INDEXED_ACCESS, flag::STRING] {
            assert_eq!(BasesOf::of(&type_of(flags, 0)), BasesOf::Unknown, "flags {flags}");
        }
    }

    fn map_of(extra: serde_json::Value) -> TypeInfo {
        let mut info = serde_json::json!({
            "id": 9,
            "flags": flag::OBJECT,
            "objectFlags": flag::OBJECT_MAPPED,
            "constraintType": 935,
            "symbol": { "id": 1963 },
        });
        info.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(info).unwrap()
    }

    fn origin_named(name: &str) -> Origin {
        Origin { name: name.to_string(), file: "/p/node_modules/dep/index.d.ts".to_string(), alias: true }
    }

    #[test]
    fn a_map_is_remembered_by_its_constraint_and_its_symbol() {
        let key = map_key(&map_of(serde_json::json!({})), None).unwrap();

        assert_eq!(key, (935, CompactSymbol { id: 1963, file: None }));
        assert_eq!(map_key(&map_of(serde_json::json!({ "id": 10, "templateType": 4 })), None), Some(key));
    }

    #[test]
    fn a_map_with_a_name_type_a_name_or_no_constraint_is_not_remembered() {
        assert_eq!(map_key(&map_of(serde_json::json!({ "nameType": 7 })), None), None);
        assert_eq!(map_key(&map_of(serde_json::json!({})), Some(&origin_named("Partial"))), None);
        assert_eq!(map_key(&map_of(serde_json::json!({ "constraintType": null })), None), None);
        assert_eq!(map_key(&map_of(serde_json::json!({ "symbol": null })), None), None);
        assert_eq!(map_key(&type_of(flag::OBJECT, flag::OBJECT_INTERFACE), None), None);
    }

    fn members(properties: &[&str], extra: serde_json::Value) -> ObjectMembers {
        let property = |file: &str| serde_json::json!({ "reference": {}, "name": "k", "flags": 4, "declarations": [format!("8.172.#1.{file}")] });
        let mut listed = serde_json::json!({
            "calls": [],
            "constructs": [],
            "properties": properties.iter().map(|file| property(file)).collect::<Vec<_>>(),
            "indexes": [],
        });
        listed.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        ObjectMembers {
            calls: serde_json::from_value(listed["calls"].clone()).unwrap(),
            constructs: serde_json::from_value(listed["constructs"].clone()).unwrap(),
            properties: serde_json::from_value(listed["properties"].clone()).unwrap(),
            indexes: serde_json::from_value(listed["indexes"].clone()).unwrap(),
        }
    }

    const DEPENDENCY: &str = "/p/node_modules/dep/index.d.ts";
    const PROJECT: &str = "/p/src/theme.ts";

    #[test]
    fn the_count_of_a_list_with_nothing_of_the_projects_is_remembered() {
        assert_eq!(settled_count(&members(&[DEPENDENCY; 45], serde_json::json!({}))), Some(45));
        assert_eq!(settled_count(&members(&[], serde_json::json!({}))), Some(0));
    }

    #[test]
    fn a_list_with_a_property_the_project_declares_a_signature_or_an_index_signature_is_not() {
        let mut declared = vec![DEPENDENCY; 44];
        declared.push(PROJECT);
        assert_eq!(settled_count(&members(&declared, serde_json::json!({}))), None);

        let signature = serde_json::json!([{ "id": 3 }]);
        for kind in ["calls", "constructs"] {
            let listed = members(&[DEPENDENCY; 45], serde_json::json!({ kind: signature }));
            assert_eq!(settled_count(&listed), None, "{kind}");
        }
        let index = serde_json::json!([{ "keyType": { "id": 1, "flags": flag::STRING }, "valueType": { "id": 2, "flags": flag::STRING } }]);
        assert_eq!(settled_count(&members(&[DEPENDENCY; 45], serde_json::json!({ "indexes": index }))), None);
    }

    #[test]
    fn a_cut_reads_the_same_of_a_remembered_count_as_of_the_list_it_was_counted_from() {
        let listed = Excess::of(members(&[DEPENDENCY; 45], serde_json::json!({})));
        let counted = Excess::counted(45);

        assert_eq!(
            (listed.signatures, listed.outside, listed.own.len(), listed.indexes.len()),
            (counted.signatures, counted.outside, counted.own.len(), counted.indexes.len())
        );
    }

    #[test]
    fn react_names_its_element_types_by_their_declaration_and_only_react_node_is_the_terminal() {
        let react = |name: &str, file: &str, alias: bool| Origin {
            name: name.to_string(),
            file: format!("/p/node_modules/@types/react/{file}"),
            alias,
        };
        assert_eq!(react("ReactNode", "index.d.ts", true).react_terminal(), Some(PropType::ReactNode));
        for element in [react("ReactElement", "index.d.ts", false), react("Element", "index.d.ts", false)] {
            assert_eq!(element.react_terminal(), None, "{}", element.name);
        }
        assert_eq!(react("Element", "index.d.ts", false).name(), "JSX.Element");
        // The DOM's `Element`, which `@types/react` declares empty for a program without the DOM lib.
        assert_eq!(react("Element", "global.d.ts", false).name(), "Element");
        assert_eq!(react("ReactElement", "index.d.ts", false).name(), "ReactElement");
    }

    /// Answers one component file on one lane of a real checker: the answer and the requests sent, by method.
    fn answered_with_calls(
        source: &str,
    ) -> (caliper_docgen_core::types::semantic::SemanticOutcome, std::collections::BTreeMap<&'static str, u64>) {
        use caliper_docgen_core::pipeline::{PipelineOptions, extract};

        use crate::checker::Backend;
        use crate::{SemanticRequest, answer_on, root_files, targets_of};

        let dir = tempfile::Builder::new().prefix("Asked").tempdir().unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        std::fs::write(root.join("C.tsx"), source).unwrap();
        let output = extract(&PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() });
        let request = SemanticRequest::new(root.clone(), targets_of(&output));
        let files = root_files(&request);
        let checker = Backend::start(&root, 1).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let deadline = std::time::Duration::from_secs(120);
        let answered = runtime.block_on(async {
            let programs = Rpc::open_programs(checker.client(), deadline, None, &files, false, 1).await.unwrap();
            let programs: Vec<Arc<Rpc>> = programs.into_iter().map(Arc::new).collect();
            let outcome = answer_on(&programs, &request, &files).await.unwrap();
            let calls = programs[0].calls();
            programs[0].release().await;
            (outcome, calls)
        });
        runtime.block_on(checker.shutdown());
        answered
    }

    fn field<'a>(ty: &'a PropType, name: &str) -> &'a ObjectField {
        let PropType::Object(fields) = ty else { panic!("not an object: {ty:?}") };
        fields.iter().find(|field| field.name == name).unwrap()
    }

    /// An object type converted again (here at another depth, which the memo keys) has its properties' types and
    /// whether each is `readonly` from the first conversion's answers: `Obj`'s two properties are asked about once, and
    /// `b`'s one. On the base they were asked about again at depth 1: five `isReadonlySymbol` and three
    /// `getTypesOfSymbols` from the fields.
    #[test]
    fn an_object_converted_again_asks_about_its_properties_once() {
        let (outcome, calls) = answered_with_calls(
            "interface Obj { x: string; readonly y: number }\n\
             export function C(props: { a: Obj; b: { inner: Obj } }) { return null; }\n",
        );
        let [component] = outcome.components.as_slice() else { panic!("{outcome:?}") };
        let prop = |name: &str| &component.props.iter().find(|prop| prop.name == name).unwrap().prop_type;
        let (a, inner) = (prop("a"), &field(prop("b"), "inner").prop_type);
        assert_eq!(a, inner);
        assert_eq!((field(a, "x").readonly, field(a, "y").readonly), (false, true));
        assert_eq!(calls.get("isReadonlySymbol"), Some(&3), "{calls:?}");
        // The props' own symbols (`a`, `b`) are asked about apart from the fields of the types inside them.
        assert_eq!(calls.get("getTypesOfSymbols"), Some(&3), "{calls:?}");
    }

    /// An object whose fields hold more types than the size budget is cut by the conversion it belongs to, so whether
    /// its properties are `readonly` is neither asked nor worked out from their answers: 169 properties of a union of
    /// 110 literals are 18,760 types. On the base each of the 169 was classified as its answer was read.
    #[test]
    fn the_fields_of_an_object_the_size_budget_cuts_are_not_asked_whether_they_are_readonly() {
        let literals: Vec<String> = (0..110).map(|index| format!("'v{index}'")).collect();
        let properties: Vec<String> = (0..169).map(|index| format!("p{index}: L;")).collect();
        let source = format!(
            "type L = {};\nexport function C(props: {{ style: {{ {} }} }}) {{ return null; }}\n",
            literals.join(" | "),
            properties.join(" ")
        );
        let (outcome, calls) = answered_with_calls(&source);
        let [component] = outcome.components.as_slice() else { panic!("{outcome:?}") };
        let style = &component.props.iter().find(|prop| prop.name == "style").unwrap().prop_type;
        assert!(matches!(style, PropType::Truncated { limit: TruncationLimit::Depth, .. }), "{style:?}");
        assert_eq!(calls.get("isReadonlySymbol"), None, "{calls:?}");
        assert_eq!(calls.get("readonly classified"), None, "{calls:?}");
    }

    /// An object cut by the size budget converts no property past the chunk that took it over: 300 properties, each a
    /// union of 110 literals of its own (111 types), pass the budget in the third chunk of [`FIELD_CHUNK`], so the
    /// members of 192 unions are asked, not 300. Converting them all is what a Chakra provider's `value:
    /// Partial<Props>` spent 490 MiB on before its cut.
    #[test]
    fn an_object_past_the_size_budget_converts_no_property_after_the_chunk_that_passes_it() {
        let unions: Vec<String> = (0..300)
            .map(|union| {
                let literals: Vec<String> = (0..110).map(|index| format!("'u{union}v{index}'")).collect();
                format!("type L{union} = {};", literals.join(" | "))
            })
            .collect();
        let properties: Vec<String> = (0..300).map(|index| format!("p{index}: L{index};")).collect();
        let source = format!(
            "{}\nexport function C(props: {{ style: {{ {} }} }}) {{ return null; }}\n",
            unions.join("\n"),
            properties.join(" ")
        );
        let (outcome, calls) = answered_with_calls(&source);
        let [component] = outcome.components.as_slice() else { panic!("{outcome:?}") };
        let style = &component.props.iter().find(|prop| prop.name == "style").unwrap().prop_type;
        assert!(matches!(style, PropType::Truncated { limit: TruncationLimit::Depth, .. }), "{style:?}");
        assert_eq!(calls.get("getTypesOfType"), Some(&(3 * FIELD_CHUNK as u64)), "{calls:?}");
    }

    /// One property fewer, 168 of them (18,649 types), and the object is kept and its fields are asked whether they are
    /// `readonly`: the budget the fields are held to is the one the conversion cuts by.
    #[test]
    fn the_fields_of_an_object_under_the_size_budget_are_asked_whether_they_are_readonly() {
        let literals: Vec<String> = (0..110).map(|index| format!("'v{index}'")).collect();
        let properties: Vec<String> = (0..168).map(|index| format!("readonly p{index}: L;")).collect();
        let source = format!(
            "type L = {};\nexport function C(props: {{ style: {{ {} }} }}) {{ return null; }}\n",
            literals.join(" | "),
            properties.join(" ")
        );
        let (outcome, calls) = answered_with_calls(&source);
        let [component] = outcome.components.as_slice() else { panic!("{outcome:?}") };
        let style = &component.props.iter().find(|prop| prop.name == "style").unwrap().prop_type;
        assert!(field(style, "p167").readonly, "{style:?}");
        assert_eq!(calls.get("isReadonlySymbol"), Some(&168), "{calls:?}");
        // Each of the 168 is classified once, and asked because its `readonly` modifier is not in its answer.
        assert_eq!(calls.get("readonly classified"), Some(&168), "{calls:?}");
        // Nothing is settled, so the 168 are the checker's answer as it comes: no settlement vector, and the references
        // `fields` gathered are the ones asked, not a second list.
        assert_eq!(calls.get("readonly merge data"), None, "{calls:?}");
        assert_eq!(calls.get("readonly references built"), None, "{calls:?}");
    }

    /// A list the answer settles in part merges the settled flags and the checker's answers in property order: `a` and
    /// `b` are declared properties (asked), `g` is a getter (settled `readonly`) and `m` a method (settled not).
    /// Interleaved, so a merge that appended the asked flags after the settled ones, or dropped the earlier `None`s of a
    /// list that starts with an asked property, gets a flag wrong.
    #[test]
    fn a_list_settled_in_part_merges_the_settled_and_the_asked_flags_in_order() {
        let (outcome, calls) = answered_with_calls(
            "interface Mixed { a: string; get g(): number; readonly b: number; m(): void; c: string }\n\
             export function C(props: { mixed: Mixed }) { return null; }\n",
        );
        let [component] = outcome.components.as_slice() else { panic!("{outcome:?}") };
        let mixed = &component.props.iter().find(|prop| prop.name == "mixed").unwrap().prop_type;
        let PropType::Object(fields) = mixed else { panic!("{mixed:?}") };
        let flags: Vec<_> = fields.iter().map(|field| (field.name.as_str(), field.readonly)).collect();
        assert_eq!(flags, [("a", false), ("g", true), ("b", true), ("m", false), ("c", false)]);
        assert_eq!(calls.get("readonly merge data"), Some(&1), "{calls:?}");
        assert_eq!(calls.get("readonly references built"), Some(&1), "{calls:?}");
    }

    /// Counts the allocations of the thread that armed it, so a test can say how many a step makes.
    struct Counting;

    thread_local! {
        static ALLOCATIONS: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }

    fn count_allocation() {
        // Fails only while the thread's storage is torn down, when nothing is being counted.
        ALLOCATIONS.try_with(|count| count.set(count.get().map(|count| count + 1))).unwrap_or_default();
    }

    // SAFETY: every call is the system allocator's; only a thread-local counter is added.
    #[allow(unsafe_code)]
    unsafe impl std::alloc::GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            count_allocation();
            unsafe { std::alloc::System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            unsafe { std::alloc::System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
            count_allocation();
            unsafe { std::alloc::System.realloc(ptr, layout, size) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    /// What `f` returns and how many allocations it made on this thread.
    fn allocations<T>(f: impl FnOnce() -> T) -> (T, u64) {
        ALLOCATIONS.with(|count| count.set(Some(0)));
        let out = f();
        (out, ALLOCATIONS.with(|count| count.take()).unwrap_or_default())
    }

    /// A list the answer settles entirely holds its flags in one allocation, the shared slice, not a vector copied into
    /// one; a list settled in part also takes the checker's answers in order, in one; and a short answer is an error,
    /// never `false`.
    #[test]
    fn the_flags_of_a_list_are_collected_into_the_shared_slice_in_one_allocation() {
        let settled = [Some(true), Some(false), Some(true), Some(false)];
        let (flags, made) = allocations(|| Converter::merge_flags(&settled, 0, Vec::new()));
        assert_eq!((flags.as_deref(), made), (Some([true, false, true, false].as_slice()), 1));

        let mixed = [None, Some(true), None, Some(false), None];
        let answers = vec![true, false, true];
        let (flags, made) = allocations(|| Converter::merge_flags(&mixed, 3, answers));
        assert_eq!((flags.as_deref(), made), (Some([true, true, false, false, true].as_slice()), 1));

        assert_eq!(Converter::merge_flags(&mixed, 3, vec![true, false]), None);
    }

    /// A mapped type's properties have no declaration of their own: their check flags say whether they are `readonly`,
    /// and a method or a getter is settled by its flags. None of them is asked about; on the base each of the eight
    /// was.
    #[test]
    fn mapped_properties_methods_and_getters_are_not_asked_whether_they_are_readonly() {
        let (outcome, calls) = answered_with_calls(
            "interface Base { a: string; readonly b: number; m(): void; get g(): number }\n\
             type Frozen<T> = { readonly [K in keyof T]: T[K] };\n\
             type Loose<T> = { [K in keyof T]?: T[K] };\n\
             export function C(props: { f: Frozen<Base>; l: Loose<Base> }) { return null; }\n",
        );
        let [component] = outcome.components.as_slice() else { panic!("{outcome:?}") };
        let prop = |name: &str| &component.props.iter().find(|prop| prop.name == name).unwrap().prop_type;
        let readonly = |ty: &PropType| ["a", "b", "m", "g"].map(|name| field(ty, name).readonly);
        assert_eq!(readonly(prop("f")), [true, true, true, true]);
        assert_eq!(readonly(prop("l")), [false, true, false, true]);
        assert_eq!(calls.get("isReadonlySymbol"), None, "{calls:?}");
        // Nor is an empty batch sent for a list the answers settle whole: the six are the members' and the props'.
        assert_eq!(calls.get("batchRequests"), Some(&6), "{calls:?}");
    }

    /// The own list of an object (below the top, past the fields allowed from outside the project) settles what the
    /// whole list settles: `got`, a getter, is `readonly` in both and asked about in neither; `own` is asked about once
    /// per list, and of the lib's `String` only its declared properties (`length`), not its methods. On the base each
    /// of the whole list's properties was asked about.
    #[test]
    fn the_own_list_settles_readonly_as_the_whole_list_does() {
        let (outcome, calls) = answered_with_calls(
            "interface Wide extends String { readonly own: boolean; get got(): number }\n\
             export function C(props: { b: { inner: Wide }; a: Wide }) { return null; }\n",
        );
        let [component] = outcome.components.as_slice() else { panic!("{outcome:?}") };
        let prop = |name: &str| &component.props.iter().find(|prop| prop.name == name).unwrap().prop_type;
        let whole = |name: &str| field(prop("a"), name).readonly;
        assert_eq!((whole("own"), whole("got"), whole("length"), whole("charAt")), (true, true, true, false));
        let PropType::Intersection(parts) = &field(prop("b"), "inner").prop_type else { panic!("{:?}", prop("b")) };
        let PropType::Object(own) = &parts[0] else { panic!("{parts:?}") };
        let own: Vec<_> = own.iter().map(|field| (field.name.as_str(), field.readonly)).collect();
        // `key` is `String`'s index signature, `readonly [index: number]: string`.
        assert_eq!(own, [("own", true), ("got", true), ("key", true)]);
        assert_eq!(calls.get("isReadonlySymbol"), Some(&4), "{calls:?}");
    }

    /// One object type is listed whole at the top and only its own properties below it, where fewer properties from
    /// outside the project are allowed (the lib's `String` has more than 40 and fewer than 100): the two lists are
    /// answered apart, each with its own properties' types. The own list is asked first (`b` comes first), so a whole
    /// list that took its answer would be short.
    #[test]
    fn the_whole_list_and_the_own_list_of_one_object_are_answered_apart() {
        let (outcome, _) = answered_with_calls(
            "interface Wide extends String { readonly own: boolean }\n\
             export function C(props: { b: { inner: Wide }; a: Wide }) { return null; }\n",
        );
        let [component] = outcome.components.as_slice() else { panic!("{outcome:?}") };
        let prop = |name: &str| &component.props.iter().find(|prop| prop.name == name).unwrap().prop_type;
        let whole = field(prop("a"), "own");
        assert_eq!((&whole.prop_type, whole.readonly), (&PropType::Boolean, true));
        assert_eq!(field(prop("a"), "length").prop_type, PropType::Number);
        let PropType::Intersection(parts) = &field(prop("b"), "inner").prop_type else { panic!("{:?}", prop("b")) };
        let PropType::Object(own) = &parts[0] else { panic!("{parts:?}") };
        let Some(own) = own.first() else { panic!("{parts:?}") };
        assert_eq!((own.name.as_str(), &own.prop_type, own.readonly), ("own", &PropType::Boolean, true));
    }

    fn flight_key(id: u64) -> FlightKey {
        (id, 1, Arc::new(vec![7]))
    }

    /// Two walks, each running a conversion the other then needs, both end: the second wait would close a cycle, so
    /// that walk converts the type itself, and the end of its conversion wakes the first. Without the check both wait
    /// for ever, which the timeout turns into a failure.
    #[test]
    fn walks_that_need_each_others_running_conversions_both_end() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let ended = runtime.block_on(async {
            let flights = Flights::default();
            let (led_x, led_x_seen) = tokio::sync::oneshot::channel::<()>();
            let (led_y, led_y_seen) = tokio::sync::oneshot::channel::<()>();
            let (waits_y, waits_y_seen) = tokio::sync::oneshot::channel::<()>();
            let flights = &flights;
            let one = async move {
                let x = flights.board(flight_key(1), 1);
                assert!(matches!(x, Boarding::Lead(_)));
                led_x.send(()).unwrap();
                led_y_seen.await.unwrap();
                let Boarding::Wait(mut done, waiting) = flights.board(flight_key(2), 1) else { panic!("Y runs") };
                waits_y.send(()).unwrap();
                let _closed = done.changed().await;
                drop((waiting, x));
            };
            let two = async move {
                let y = flights.board(flight_key(2), 2);
                assert!(matches!(y, Boarding::Lead(_)));
                led_x_seen.await.unwrap();
                led_y.send(()).unwrap();
                waits_y_seen.await.unwrap();
                let alone = match flights.board(flight_key(1), 2) {
                    Boarding::Wait(mut done, waiting) => {
                        let _closed = done.changed().await;
                        drop(waiting);
                        false
                    }
                    Boarding::Alone => true,
                    Boarding::Lead(_) => panic!("X runs"),
                };
                drop(y);
                alone
            };
            tokio::time::timeout(std::time::Duration::from_secs(5), async { tokio::join!(one, two).1 }).await
        });
        assert_eq!(ended, Ok(true), "a walk waited for ever");
    }

    /// A wait is refused only when it would close a cycle, through any number of walks, and a wait that ended no longer
    /// counts: walk 3 may wait for walk 1 once walk 2 stopped waiting for walk 3.
    #[test]
    fn a_wait_is_refused_only_while_it_would_close_a_cycle() {
        let flights = Flights::default();
        let lead = |id: u64, walk: u64| match flights.board(flight_key(id), walk) {
            Boarding::Lead(lead) => lead,
            _ => panic!("{id} runs"),
        };
        let wait = |id: u64, walk: u64| match flights.board(flight_key(id), walk) {
            Boarding::Wait(_, waiting) => waiting,
            _ => panic!("walk {walk} does not wait for {id}"),
        };
        let (_a, _b, _c) = (lead(1, 1), lead(2, 2), lead(3, 3));
        // A conversion its own walk is running: waiting for it would wait for itself.
        assert!(matches!(flights.board(flight_key(1), 1), Boarding::Alone));
        let _one = wait(2, 1);
        let two = wait(3, 2);
        assert!(matches!(flights.board(flight_key(1), 3), Boarding::Alone));
        assert!(matches!(flights.board(flight_key(4), 3), Boarding::Lead(_)));
        drop(two);
        let _three = wait(1, 3);
        // Another key: its own depth.
        assert!(matches!(flights.board((1, 2, Arc::new(vec![7])), 4), Boarding::Lead(_)));
        // A conversion that ended, by failing too, runs no more: the next to ask leads it.
        let d = lead(5, 5);
        let _waits = wait(5, 6);
        drop(d);
        assert!(matches!(flights.board(flight_key(5), 6), Boarding::Lead(_)));
    }

    /// Two walks that convert the same type at once send the checker one conversion's requests, and get its type: the
    /// second waits for the first. On the base each asked for the object's members and its properties' types itself.
    #[test]
    fn two_walks_converting_one_type_at_once_ask_the_checker_once() {
        use crate::checker::Backend;

        let dir = tempfile::Builder::new().prefix("Flights").tempdir().unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let file = root.join("shape.ts").to_string();
        let source = "export interface Shape { a: string; b: { c: number; d: Inner }; e: Inner[] }\n\
                      interface Inner { f: 'x' | 'y'; g?: () => void }\n";
        let checker = Backend::start(&root, 1).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let deadline = std::time::Duration::from_secs(60);
        let sent = |before: &std::collections::BTreeMap<&'static str, u64>, rpc: &Rpc| {
            let mut sent = rpc.calls();
            sent.iter_mut().for_each(|(method, count)| *count -= before.get(method).copied().unwrap_or(0));
            sent.retain(|_, count| *count > 0);
            sent
        };
        runtime.block_on(async {
            let client = checker.client();
            let config = Rpc::prepare(&client, deadline, None).await.unwrap();
            let rpc = Arc::new(
                Rpc::open_in_memory(client, deadline, &config.options, &[(file.clone(), source.into())]).await.unwrap(),
            );
            let module = rpc.source_file_symbol(&file).await.unwrap().unwrap();
            let exports = rpc.exports_of_module(&module.reference).await.unwrap();
            let shape = exports.iter().find(|symbol| symbol.name == "Shape").unwrap();
            let shape = rpc.declared_type_of_symbol(&shape.reference).await.unwrap();

            let before = rpc.calls();
            let alone = Converter::new(rpc.clone(), false).convert_roots(std::slice::from_ref(&shape)).await.unwrap();
            let one = sent(&before, &rpc);

            let before = rpc.calls();
            let converter = Converter::new(rpc.clone(), false);
            let roots = std::slice::from_ref(&shape);
            let (first, second) = tokio::join!(converter.convert_roots(roots), converter.convert_roots(roots));
            let both = sent(&before, &rpc);

            assert_eq!((first.unwrap(), second.unwrap()), (alone.clone(), alone));
            assert!(one.contains_key("getTypesOfSymbols"), "{one:?}");
            assert_eq!(both, one);
            rpc.release().await;
        });
        runtime.block_on(checker.shutdown());
    }

    /// A walk that found no entry, and whose conversion ended in another walk before it boarded, leads a flight nobody
    /// runs: it reads the memo again and recalls that conversion's type, asking the checker nothing and converting
    /// nothing. On the base it converted the type again: the requests the lane's caches do not keep went out a second
    /// time, and each type in it missed again.
    #[test]
    fn a_conversion_that_ended_between_the_memo_read_and_the_boarding_is_recalled() {
        use crate::checker::Backend;

        let dir = tempfile::Builder::new().prefix("Boarded").tempdir().unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let file = root.join("shape.ts").to_string();
        let source = "export interface Shape { a: string; b: { c: number; d: Inner }; e: Inner[] }\n\
                      interface Inner { f: 'x' | 'y'; g?: () => void }\n";
        let checker = Backend::start(&root, 1).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let deadline = std::time::Duration::from_secs(60);
        runtime.block_on(async {
            let client = checker.client();
            let config = Rpc::prepare(&client, deadline, None).await.unwrap();
            let rpc = Arc::new(
                Rpc::open_in_memory(client, deadline, &config.options, &[(file.clone(), source.into())]).await.unwrap(),
            );
            let module = rpc.source_file_symbol(&file).await.unwrap().unwrap();
            let exports = rpc.exports_of_module(&module.reference).await.unwrap();
            let shape = exports.iter().find(|symbol| symbol.name == "Shape").unwrap();
            let shape = rpc.declared_type_of_symbol(&shape.reference).await.unwrap();
            let roots = std::slice::from_ref(&shape);

            let converter = Converter::new(rpc.clone(), false);
            let (arrived, has_arrived) = tokio::sync::oneshot::channel();
            let (go, gone) = tokio::sync::oneshot::channel();
            *converter.state.paused.lock().unwrap() = Some((arrived, gone));
            let paused = converter.convert_roots(roots);
            let other = async {
                has_arrived.await.unwrap();
                let led = converter.convert_roots(roots).await.unwrap();
                let at_end = (rpc.calls(), converter.memo_stats());
                go.send(()).unwrap();
                (led, at_end)
            };
            let (resumed, (led, (calls, (hits, misses)))) = tokio::join!(paused, other);

            assert_eq!(resumed.unwrap(), led);
            assert_eq!(rpc.calls(), calls, "the walk let go asked the checker again");
            // Two walks of one shape convert each of its types once: as many misses as a walk of a fresh converter.
            let alone = Converter::new(rpc.clone(), false);
            alone.convert_roots(roots).await.unwrap();
            assert_eq!(misses, alone.memo_stats().1);
            assert_eq!(converter.memo_stats(), (hits + 1, misses));
            rpc.release().await;
        });
        runtime.block_on(checker.shutdown());
    }
}
