//! One component's props from the checker: the export's call signature, its first parameter's type, that type's
//! properties.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use caliper_docgen_core::types::options::{CollapseContext, CollapseInheritedProps};
use caliper_docgen_core::types::semantic::{
    KeptProp, LayerFacts, Layering, PropInterner, ReactFacts, ReactLayerFact, SemanticProp, SourceOmits,
    unconverted_type,
};
use caliper_docgen_core::types::{
    ComponentExport, Diagnostic, DiagnosticCode, DiagnosticSeverity, PropParent, PropType,
};
use rustc_hash::FxHashMap;

use crate::Target;
use crate::convert::{Composed, Converter, PropKey, declared_in, union_of, without_undefined};
use crate::declared::Asked;
use crate::instantiate::{self, Instantiation};
use crate::rpc::{CallError, Rpc, SignatureKind, SymbolInfo, TypeInfo, flag};

pub(crate) enum Answer {
    Props(Box<Props>),
    /// The component keeps its structural result, for this reason.
    Fallback(String),
    /// A generic component, whose props are read from an instantiation of it ([`crate::instantiate`]).
    Instantiate(Instantiation),
}

/// What the checker says about one component's props type.
pub(crate) struct Props {
    pub(crate) props: Vec<Arc<SemanticProp>>,
    /// See [`caliper_docgen_core::types::semantic::SemanticComponent::composes`].
    pub(crate) composes: Option<Vec<String>>,
    /// See [`caliper_docgen_core::types::semantic::SemanticComponent::whole`].
    pub(crate) whole: Vec<PropParent>,
    /// See [`caliper_docgen_core::types::semantic::SemanticComponent::generated`].
    pub(crate) generated: Vec<PropParent>,
    /// See [`caliper_docgen_core::types::semantic::SemanticComponent::omits`].
    pub(crate) omits: Vec<SourceOmits>,
    /// See [`caliper_docgen_core::types::semantic::SemanticComponent::react`].
    pub(crate) react: ReactFacts,
    /// What the answer says about itself: that its props type holds no props to read (`any`, `unknown`).
    pub(crate) diagnostic: Option<Diagnostic>,
}

/// What `@types/react` declares (`key`, `ref`, `children` on `PropsWithChildren`, HTML attributes) and the project does
/// not. Reported with the flag set when the request asks for the name; what to do with them is the session's policy, not
/// ours. A property a project file also declares (`ComponentProps<'div'> & { className: 'mine' }`) is the component's
/// own and never React's. One a dependency declares again over React's (a library's `className`, its DOM handlers)
/// stays React's: the element layer stands for it.
fn is_react_declared(property: &SymbolInfo) -> bool {
    use caliper_docgen_core::origin::{Origin, declaration_origin};
    let files = || property.declarations.iter().map(|declaration| declared_in(declaration));
    files().any(|file| declaration_origin(file) == Origin::React) && files().all(|file| file.contains("/node_modules/"))
}

/// [`is_react_declared`], unless the run lays out the React layers from the answer (`checker_layers`,
/// `CollapseContext::checker_layers`): there the structural answer read none of a package's declarations and lists none
/// of them (`SemanticTarget::react_wanted`), so the property is React's only as a run that reads them would decide it.
/// It is the component's API when a dependency declares it too (a library's own `onClick` or `ref`: ambient only when
/// every declaration is, ADR 0028, A2) or when it is required (`ProviderProps.value` of a context provider), as
/// relevance lists a required member whatever declares it.
fn is_react_owned(property: &SymbolInfo, checker_layers: bool) -> bool {
    use caliper_docgen_core::origin::{Origin, declaration_origin};
    is_react_declared(property)
        && !(checker_layers
            && (property.flags & flag::SYMBOL_OPTIONAL == 0
                || property
                    .declarations
                    .iter()
                    .any(|declaration| declaration_origin(declared_in(declaration)) != Origin::React)))
}

/// Whether a run that lays out the React layers from the answer lists the props type's React properties, as the
/// component's API, for want of a layer to hold them: the props type is made of React types that are no element's
/// attributes, and the checker proves no element layer ([`Composed::react`]), as of a provider's `ProviderProps` (its
/// `children`). `key` and `ref` stay React's: `Attributes`, `RefAttributes` and `ClassAttributes` declare them.
fn lists_react_names(composed: &Composed) -> bool {
    let attributes = |type_name: &String| {
        let bare = type_name.strip_prefix("React.").unwrap_or(type_name);
        bare.ends_with("Attributes")
            || bare.ends_with("HTMLProps")
            || bare.starts_with("ComponentProps")
            || bare == "SVGProps"
    };
    composed.react.is_empty()
        && composed.names.as_ref().is_some_and(|names| !names.is_empty() && !names.iter().any(attributes))
}

fn fallback(reason: &str) -> Result<Answer, CallError> {
    Ok(Answer::Fallback(reason.to_string()))
}

/// A module as the checker reads it: its own symbol, whose declaration names its file in the checker's spelling, and
/// its exports.
pub(crate) struct Module {
    pub(crate) symbol: SymbolInfo,
    pub(crate) exports: Vec<SymbolInfo>,
}

impl Module {
    /// Whether one of `symbol`'s declarations is in this module's file.
    fn declares(&self, symbol: &SymbolInfo) -> bool {
        let files: Vec<&str> = self.symbol.declarations.iter().map(|declaration| declared_in(declaration)).collect();
        symbol.declarations.iter().any(|declaration| files.contains(&declared_in(declaration)))
    }
}

/// The symbol `export` names in `module`: the export of exactly that name, through an alias to what it aliases, then
/// each property an attached sub-component is reached through. `Err` says why there is none, or why it is not the
/// component the extractor found: one declared in another file.
async fn exported_symbol(
    rpc: &Rpc,
    module: &Module,
    export: &ComponentExport,
) -> Result<Result<SymbolInfo, String>, CallError> {
    let Some(symbol) = module.exports.iter().find(|symbol| symbol.name == export.name) else {
        return Ok(Err(format!("the checker finds no export `{}` in its module", export.name)));
    };
    let mut symbol = if symbol.flags & flag::SYMBOL_ALIAS != 0 {
        rpc.aliased_symbol(&symbol.reference).await?
    } else {
        symbol.clone()
    };
    for member in &export.members {
        let parent = rpc.type_of_symbol(&symbol.reference).await?;
        let Some(property) = rpc.properties(parent.id).await?.into_iter().find(|property| property.name == *member)
        else {
            return Ok(Err(format!("the checker finds no property `{member}` on the export `{}`", export.name)));
        };
        symbol = property;
    }
    if !module.declares(&symbol) {
        return Ok(Err(format!("the export `{export}` is declared in another file")));
    }
    Ok(Ok(symbol))
}

/// The component's symbol: the first export the extractor recorded for it that the checker finds. Never another
/// export, such as the module's `default` when `default` is not one of them.
async fn component_symbol(
    rpc: &Rpc,
    module: &Module,
    target: &Target,
) -> Result<Result<(SymbolInfo, ComponentExport), String>, CallError> {
    let mut reasons = Vec::new();
    for export in &target.exports {
        match exported_symbol(rpc, module, export).await? {
            Ok(symbol) => return Ok(Ok((symbol, export.clone()))),
            Err(reason) => reasons.push(reason),
        }
    }
    Ok(Err(if reasons.is_empty() { "not exported by its module".to_string() } else { reasons.join("; ") }))
}

pub(crate) async fn props_of(
    rpc: &Rpc,
    converter: &Converter,
    interner: &PropInterner,
    module: &Module,
    target: &Target,
) -> Result<Answer, CallError> {
    let (symbol, export) = match component_symbol(rpc, module, target).await? {
        Ok(found) => found,
        Err(reason) => return Ok(Answer::Fallback(reason)),
    };

    let component = rpc.type_of_symbol(&symbol.reference).await?;
    let signatures = rpc.signatures(component.id, SignatureKind::Call).await?;
    let [signature] = signatures.as_slice() else {
        return fallback(if signatures.is_empty() {
            "no call signature (class or non-function component)"
        } else {
            "overloaded call signatures"
        });
    };
    let parameters = rpc.parameters(signature.id).await?;
    let Some(first) = parameters.first() else { return fallback("takes no props parameter") };
    if let Some(arguments) = instantiate::default_arguments(rpc, signature).await? {
        if !export.members.is_empty() {
            return fallback("a generic sub-component reached through its parent's property is not instantiated");
        }
        return Ok(Answer::Instantiate(Instantiation { export: export.name, arguments }));
    }

    let props_type = rpc.type_of_symbol(&first.reference).await?;
    // `function Row<P extends Base>(props: P)`: no default names the instantiation a story renders, and `<Row />` infers
    // nothing for `P`, so TypeScript instantiates it at its constraint, or `unknown` when it has none. The instantiation
    // written without type arguments is that one (`Parameters` reads a generic signature at its constraints).
    if props_type.flags & flag::TYPE_PARAMETER != 0 && !signature.type_parameters.is_empty() {
        if !export.members.is_empty() {
            return fallback("a generic sub-component reached through its parent's property is not instantiated");
        }
        return Ok(Answer::Instantiate(Instantiation { export: export.name, arguments: Vec::new() }));
    }
    Ok(props_of_type(rpc, converter, interner, &props_type, target)
        .await?
        .map_or_else(Answer::Fallback, |props| Answer::Props(Box::new(props))))
}

/// The props a component's props type holds, or why the component keeps its structural result.
pub(crate) async fn props_of_type(
    rpc: &Rpc,
    converter: &Converter,
    interner: &PropInterner,
    props_type: &TypeInfo,
    target: &Target,
) -> Result<Result<Props, String>, CallError> {
    // The structural result names what did not resolve (`Cannot resolve type 'Missing'`); the checker's error type
    // says only that something did not.
    if props_type.is_error() {
        return Ok(Err("props type does not resolve".to_string()));
    }
    if props_type.flags & (flag::ANY | flag::UNKNOWN) != 0 {
        return Ok(Ok(no_props(props_type, target)));
    }
    if props_type.flags & flag::UNION != 0 {
        return union_props(rpc, converter, interner, props_type, target).await;
    }
    if props_type.flags & flag::TYPE_PARAMETER != 0 {
        return Ok(Err("props type is an open type parameter".to_string()));
    }

    let properties = rpc.properties(props_type.id).await?;
    let checker_layers = target.layering.as_ref().is_some_and(|layering| layering.cx.checker_layers());
    // Only a source the props type reaches whole can be left to a layer the answer adds (`Layering::kept` is asked with
    // them), so they are read before what is left to a layer.
    let composed = converter.composes(props_type, checker_layers).await?;
    // Every `@types/react` property, asked for or not: a run that lays out the React layers from the answer holds them
    // there (`ReactFacts::names`), unless no layer can hold it there ([`react_holds`]).
    let lists_react = checker_layers && lists_react_names(&composed);
    let react_owned = |property: &SymbolInfo| is_react_owned(property, checker_layers) && !lists_react;
    let react_names: Vec<String> =
        properties.iter().filter(|property| react_owned(property)).map(|property| property.name.clone()).collect();
    let own: Vec<SymbolInfo> = properties
        .into_iter()
        .filter(|property| {
            !react_owned(property) || target.react_wanted.as_ref().is_none_or(|wanted| wanted.contains(&property.name))
        })
        .collect();
    let (composes, whole, generated) = (composed.names, composed.whole, composed.generated);
    let omits = omits_of(converter, composed.omits).await?;
    let whole = converter.as_parents(whole).await?;
    let generated = converter.as_parents(generated).await?;
    let react = match checker_layers {
        true => react_facts(converter, composed.react, react_names).await?,
        false => ReactFacts::default(),
    };
    let (own, layered) = leave_to_layers(converter, interner, own, (&whole, &generated), target, &react_owned).await?;
    let references: Vec<_> = own.iter().map(|property| &property.reference).collect();
    let types = if references.is_empty() { Vec::new() } else { converter.types_of_symbols(&references).await? };

    // React's own descriptions and tags are the structural pass's to give, and its props are most of a component's.
    let asked: Vec<Asked<'_>> = own
        .iter()
        .map(|property| {
            let react_declared = react_owned(property);
            Asked {
                property,
                description: !react_declared && !target.described.contains(&property.name),
                tags: !react_declared,
            }
        })
        .collect();
    let keys: Vec<PropKey> = asked
        .iter()
        .zip(&types)
        .map(|(asked, prop_type)| PropKey::of(asked.property, prop_type, asked.description, asked.tags))
        .collect();
    let mut props: Vec<Option<Arc<SemanticProp>>> = keys.iter().map(|key| converter.known_prop(key)).collect();
    let missing: Vec<usize> = (0..props.len()).filter(|index| props.get(*index).is_some_and(Option::is_none)).collect();
    let unknown_types: Vec<TypeInfo> =
        missing.iter().filter_map(|index| types.get(*index).map(|info| TypeInfo::clone(info))).collect();
    let converted = converter.convert_roots(&unknown_types).await?;
    let unknown_asked: Vec<Asked<'_>> = missing
        .iter()
        .filter_map(|index| asked.get(*index))
        .map(|asked| Asked { property: asked.property, description: asked.description, tags: asked.tags })
        .collect();
    let declared = converter.declared(&unknown_asked).await?;
    let mut keys: Vec<Option<PropKey>> = keys.into_iter().map(Some).collect();
    for ((index, prop_type), declared) in missing.iter().zip(converted).zip(declared) {
        let (Some(property), Some(key)) = (own.get(*index), keys.get_mut(*index).and_then(Option::take)) else {
            continue;
        };
        let required = property.flags & flag::SYMBOL_OPTIONAL == 0;
        let prop = interner.share(SemanticProp {
            name: property.name.clone(),
            prop_type: without_undefined(prop_type, !required),
            required,
            description: declared.description,
            tags: declared.tags,
            parent: declared.parent,
            declarations: declared.declarations,
            react_declared: react_owned(property),
        });
        converter.keep_prop(key, prop.clone());
        if let Some(slot) = props.get_mut(*index) {
            *slot = Some(prop);
        }
    }
    // In the props type's order: each converted prop in its place among those left to a layer. `props` has one slot per
    // converted prop, so a slot left empty above stays empty and shifts no other prop.
    let mut converted = props.into_iter();
    let props: Vec<Arc<SemanticProp>> =
        layered.into_iter().filter_map(|slot| slot.or_else(|| converted.next().flatten())).collect();
    Ok(Ok(Props { props, composes, whole, generated, omits, react, diagnostic: None }))
}

/// The keys removed on the way to each source a props type reaches whole, each source named as a prop's `parent` names it.
async fn omits_of(
    converter: &Converter,
    omits: Vec<(String, String, Arc<[String]>)>,
) -> Result<Vec<SourceOmits>, CallError> {
    let sources = omits.iter().map(|(name, file, _)| (name.clone(), file.clone())).collect();
    let parents = converter.as_parents(sources).await?;
    Ok(parents.into_iter().zip(omits).map(|(source, (.., keys))| SourceOmits { source, keys: keys.to_vec() }).collect())
}

/// The React layers of a props type as [`ReactFacts`] holds them, each file named as a prop's `parent` names it.
async fn react_facts(
    converter: &Converter,
    layers: Vec<(String, String, String, Arc<[String]>)>,
    names: Vec<String>,
) -> Result<ReactFacts, CallError> {
    let sources = layers.iter().map(|(type_name, file, ..)| (type_name.clone(), file.clone())).collect();
    let parents = converter.as_parents(sources).await?;
    let layers = layers
        .into_iter()
        .zip(parents)
        .map(|((_, _, html_element, omitted), parent)| ReactLayerFact {
            type_name: parent.name,
            file_name: parent.file_name,
            html_element,
            without_ref: omitted.iter().any(|key| key == "ref"),
            omitted: omitted.iter().filter(|key| *key != "ref").cloned().collect(),
        })
        .collect();
    Ok(ReactFacts { layers, names })
}

/// A props type of `any` or `unknown` holds no props: the component answers with none, and a warning says why.
fn no_props(props_type: &TypeInfo, target: &Target) -> Props {
    let written = if props_type.flags & flag::ANY != 0 { "any" } else { "unknown" };
    let mut diagnostic = Diagnostic::new(
        DiagnosticSeverity::Warning,
        DiagnosticCode::OpaqueType,
        format!("`{}` takes props of type `{written}`, so it has no props to document", target.display_name),
    )
    .with_help("Type the component's props parameter with an interface or an object type.");
    diagnostic.affects = vec![target.key.clone()];
    Props {
        props: Vec::new(),
        composes: Some(Vec::new()),
        whole: Vec::new(),
        generated: Vec::new(),
        omits: Vec::new(),
        react: Default::default(),
        diagnostic: Some(diagnostic),
    }
}

/// The props of a union props type (`ButtonProps | LinkProps`), as the structural result merges them: every prop of
/// any member with props, in the order the members first declare them, typed as the union of its distinct types, and
/// required only when every such member requires it. A member that is not an object type (`undefined`, `string`) has
/// no props and says nothing about presence. Members are read with a layering that leaves no prop to a layer, so none
/// is left to a layer one member collapses and another lists, and the union reaches no interface whole. The React
/// layers are every member's ([`add_react_facts`]).
fn union_props<'a>(
    rpc: &'a Rpc,
    converter: &'a Converter,
    interner: &'a PropInterner,
    props_type: &'a TypeInfo,
    target: &'a Target,
) -> Read<'a> {
    Box::pin(async move {
        // A run that lays out the React layers from the answer (`CollapseContext::checker_layers`) reads each member's:
        // a layering that leaves nothing to a layer (no structural layer, no collapse) still says so.
        let layering =
            target.layering.as_ref().filter(|layering| layering.cx.checker_layers()).map(|layering| Layering {
                facts: LayerFacts::default(),
                cx: CollapseContext { mode: CollapseInheritedProps::None, ..layering.cx },
            });
        let member_target = Target { layering, ..target.clone() };
        let mut variants = Vec::new();
        let mut react = ReactFacts::default();
        for member in converter.members(props_type).await? {
            if member.flags & (flag::OBJECT | flag::INTERSECTION) == 0 {
                continue;
            }
            match props_of_type(rpc, converter, interner, &member, &member_target).await? {
                Ok(props) => {
                    add_react_facts(&mut react, props.react.clone());
                    if !props.props.is_empty() {
                        variants.push(props);
                    }
                }
                Err(reason) => return Ok(Err(format!("a member of the props union: {reason}"))),
            }
        }
        Ok(Ok(Props { react, ..merge_variants(interner, variants) }))
    })
}

/// `facts` of another member of a union props type added to `into`: each element's layer once, as the first member
/// with it gives it, and every name any member has, as the structural result lists every member's props.
fn add_react_facts(into: &mut ReactFacts, facts: ReactFacts) {
    for layer in facts.layers {
        if !into.layers.iter().any(|seen| seen.html_element == layer.html_element) {
            into.layers.push(layer);
        }
    }
    for name in facts.names {
        if !into.names.contains(&name) {
            into.names.push(name);
        }
    }
}

/// The props a props type holds, or why the component keeps its structural result, boxed where reading recurses.
type Read<'a> = Pin<Box<dyn Future<Output = Result<Result<Props, String>, CallError>> + Send + 'a>>;

/// One prop across the members of a union props type.
struct Variant {
    first: Arc<SemanticProp>,
    types: Vec<PropType>,
    seen: usize,
    required: bool,
}

fn merge_variants(interner: &PropInterner, variants: Vec<Props>) -> Props {
    let mut merged: Vec<Variant> = Vec::new();
    let mut at: FxHashMap<String, usize> = FxHashMap::default();
    let mut composes: Option<Vec<String>> = Some(Vec::new());
    for variant in &variants {
        match (&mut composes, &variant.composes) {
            (Some(all), Some(names)) => {
                all.extend(names.iter().filter(|name| !all.contains(name)).cloned().collect::<Vec<_>>());
            }
            (composes, _) => *composes = None,
        }
        for prop in &variant.props {
            let index = *at.entry(prop.name.clone()).or_insert_with(|| {
                merged.push(Variant { first: prop.clone(), types: Vec::new(), seen: 0, required: true });
                merged.len() - 1
            });
            let Some(entry) = merged.get_mut(index) else { continue };
            if !entry.types.contains(&prop.prop_type) {
                entry.types.push(prop.prop_type.clone());
            }
            entry.seen += 1;
            entry.required &= prop.required;
        }
    }
    let props = merged
        .into_iter()
        .map(|Variant { first, types, seen, required }| {
            let required = required && seen == variants.len();
            if types.len() == 1 && required == first.required {
                return first;
            }
            interner.share(SemanticProp { prop_type: union_of(types), required, ..SemanticProp::clone(&first) })
        })
        .collect();
    Props {
        props,
        composes,
        whole: Vec::new(),
        generated: Vec::new(),
        omits: Vec::new(),
        react: ReactFacts::default(),
        diagnostic: None,
    }
}

/// Of a component's props `own`, in order, those to convert, and a slot per prop of `own`: `Some` for one the merge
/// leaves to a collapsed layer ([`Layering::kept`](caliper_docgen_core::types::semantic::Layering::kept)), reported by
/// name and `parent` with [`unconverted_type`], `None` for one converted. Only where the prop is declared is asked for,
/// and only when the target has a layering under which the merge can leave a prop to a layer.
async fn leave_to_layers(
    converter: &Converter,
    interner: &PropInterner,
    own: Vec<SymbolInfo>,
    sources: (&[PropParent], &[PropParent]),
    target: &Target,
    react_owned: &(dyn Fn(&SymbolInfo) -> bool + Sync),
) -> Result<(Vec<SymbolInfo>, Vec<Option<Arc<SemanticProp>>>), CallError> {
    // The merge leaves to a layer only a prop the structural answer does not list: when it lists every prop, where
    // they are declared is not asked first.
    let Some(layering) = target.layering.as_ref().filter(|layering| {
        layering.may_layer() && own.iter().any(|property| !react_owned(property) && !layering.lists(&property.name))
    }) else {
        let slots = vec![None; own.len()];
        return Ok((own, slots));
    };
    let asked: Vec<Asked<'_>> =
        own.iter().map(|property| Asked { property, description: false, tags: false }).collect();
    let declared = converter.declared(&asked).await?;
    let answer: Vec<KeptProp<'_>> = own
        .iter()
        .zip(&declared)
        .map(|(property, declared)| {
            (property.name.as_str(), declared.parent.as_ref(), declared.declarations.as_slice(), react_owned(property))
        })
        .collect();
    let kept = layering.kept(&answer, sources);
    if kept.iter().all(|kept| *kept) {
        let slots = vec![None; own.len()];
        return Ok((own, slots));
    }
    let mut converting = Vec::with_capacity(own.len());
    let mut slots = Vec::with_capacity(own.len());
    for ((property, declared), kept) in own.into_iter().zip(declared).zip(kept) {
        if kept {
            converting.push(property);
            slots.push(None);
            continue;
        }
        let required = property.flags & flag::SYMBOL_OPTIONAL == 0;
        slots.push(Some(interner.share(SemanticProp {
            prop_type: unconverted_type(),
            required,
            description: String::new(),
            tags: Default::default(),
            parent: declared.parent,
            declarations: declared.declarations,
            react_declared: false,
            name: property.name,
        })));
    }
    Ok((converting, slots))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn property(declaration: &str) -> SymbolInfo {
        SymbolInfo {
            reference: serde_json::Value::Null.into(),
            name: "x".to_string(),
            member: None,
            flags: 4,
            declarations: vec![declaration.to_string()],
            parent: None,
            readonly: None,
        }
    }

    #[test]
    fn the_declaring_path_is_what_follows_the_node_id_and_position() {
        assert_eq!(
            declared_in("48.263.#1./proj/node_modules/@types/react/index.d.ts"),
            "/proj/node_modules/@types/react/index.d.ts"
        );
        assert_eq!(declared_in("garbage"), "");
        // The handle tsrs 0.24 wrote, without the source file id: no path is read off it.
        assert_eq!(declared_in("48.264./proj/node_modules/@types/react/index.d.ts"), "");
    }

    #[test]
    fn only_properties_declared_in_types_react_are_excluded() {
        assert!(is_react_declared(&property("1.2.#1./p/node_modules/@types/react/index.d.ts")));
        assert!(!is_react_declared(&property("1.2.#1./p/src/button.tsx")));
        assert!(!is_react_declared(&property("1.2.#1./p/node_modules/@chakra-ui/react/dist/index.d.ts")));
    }

    fn composed(names: Option<&[&str]>, react: Vec<crate::convert::ReactLayer>) -> Composed {
        Composed {
            names: names.map(|names| names.iter().map(|name| (*name).to_string()).collect()),
            whole: Vec::new(),
            generated: Vec::new(),
            omits: Vec::new(),
            react,
        }
    }

    #[test]
    fn only_react_types_that_are_no_element_s_attributes_list_their_names() {
        let lists = |names: &[&str]| lists_react_names(&composed(Some(names), Vec::new()));
        let shown: Vec<(&str, bool)> = [
            "ProviderProps",
            "HTMLAttributes",
            "React.AriaAttributes",
            "HTMLProps",
            "ComponentPropsWithoutRef",
            "ComponentProps",
            "SVGProps",
            "SVGAttributes",
        ]
        .into_iter()
        .map(|name| (name, lists(&[name])))
        .collect();
        assert_eq!(
            shown,
            [
                ("ProviderProps", true),
                ("HTMLAttributes", false),
                ("React.AriaAttributes", false),
                ("HTMLProps", false),
                ("ComponentPropsWithoutRef", false),
                ("ComponentProps", false),
                ("SVGProps", false),
                ("SVGAttributes", false),
            ]
        );
        assert!(!lists(&["ProviderProps", "HTMLProps"]), "one attribute type is enough");
        assert!(!lists(&[]), "no React type");
        assert!(!lists_react_names(&composed(None, Vec::new())), "names unknown");
        let layer = ("HTMLAttributes".to_string(), "react".to_string(), "div".to_string(), Arc::from([]));
        assert!(!lists_react_names(&composed(Some(&["ProviderProps"]), vec![layer])), "an element layer holds them");
    }
}
