#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Props types the checker once left to the structural result (a union, a bare type parameter with no default, `any`,
//! `unknown`) against the built-in checker: each gets the answer TypeScript itself gives.

use std::sync::OnceLock;
use std::time::Duration;

use caliper_docgen_core::pipeline::{PipelineOptions, extract};
use caliper_docgen_core::types::options::{CollapseContext, CollapseInheritedProps};
use caliper_docgen_core::types::semantic::SemanticOutcome;
use caliper_docgen_core::types::{DiagnosticCode, DiagnosticSeverity, PropType};
use caliper_docgen_semantic::{SemanticRequest, resolve, targets_collapsing, targets_of};
use camino::Utf8PathBuf;

fn outcome() -> &'static SemanticOutcome {
    static OUTCOME: OnceLock<SemanticOutcome> = OnceLock::new();
    OUTCOME.get_or_init(|| {
        let root = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/declined");
        let output = extract(&PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() });
        let mut request = SemanticRequest::new(root.clone(), targets_of(&output));
        request.tsconfig = Some(root.join("tsconfig.json"));
        request.request_timeout = Duration::from_secs(60);
        resolve(request)
    })
}

/// Each prop of `name`'s answer: its name, type and whether it is required.
fn props(name: &str) -> Vec<(String, PropType, bool)> {
    let outcome = outcome();
    let component = outcome
        .components
        .iter()
        .find(|component| component.key == name)
        .unwrap_or_else(|| panic!("{name} was not answered: {:?}", outcome.fallbacks));
    component.props.iter().map(|prop| (prop.name.clone(), prop.prop_type.clone(), prop.required)).collect()
}

fn literal(text: &str) -> PropType {
    PropType::StringLiteral(text.to_string())
}

#[test]
fn a_union_props_type_has_every_members_props_required_only_where_each_member_requires_them() {
    let mut action = props("Action");
    let (name, on_press, required) = action.remove(2);
    assert_eq!((name.as_str(), required), ("onPress", false));
    assert!(matches!(on_press, PropType::Function { .. }), "{on_press:?}");
    assert_eq!(
        action,
        [
            ("kind".to_string(), PropType::Union(vec![literal("button"), literal("link")]), true),
            ("label".to_string(), PropType::String, true),
            ("href".to_string(), PropType::String, false),
        ]
    );
}

#[test]
fn a_union_member_without_props_says_nothing_about_which_are_required() {
    assert_eq!(
        props("Maybe"),
        [
            ("kind".to_string(), literal("link"), true),
            ("label".to_string(), PropType::String, true),
            ("href".to_string(), PropType::String, true),
        ]
    );
}

#[test]
fn a_bare_type_parameter_without_a_default_is_read_at_its_constraint() {
    assert_eq!(
        props("Toned"),
        [
            // In the order the checker forms the instantiation's union, which the probe file creates anew.
            ("tone".to_string(), PropType::Union(vec![literal("loud"), literal("quiet")]), true),
            ("dense".to_string(), PropType::Boolean, false),
        ]
    );
}

#[test]
fn props_typed_any_or_unknown_are_none_and_say_so() {
    for (name, written) in [("Anything", "any"), ("Unknowing", "unknown"), ("Open", "unknown")] {
        assert_eq!(props(name), [], "{name}");
        let said: Vec<_> = outcome()
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.affects == [name.to_string()])
            .map(|diagnostic| (diagnostic.severity.clone(), diagnostic.code.clone(), diagnostic.message.as_str()))
            .collect();
        let message = format!("`{name}` takes props of type `{written}`, so it has no props to document");
        assert_eq!(said, [(DiagnosticSeverity::Warning, DiagnosticCode::OpaqueType, message.as_str())], "{name}");
    }
    assert_eq!(outcome().diagnostics.len(), 3, "{:?}", outcome().diagnostics);
}

#[test]
fn a_props_type_that_does_not_resolve_keeps_the_structural_result_which_names_what() {
    let reasons: Vec<_> =
        outcome().fallbacks.iter().map(|fallback| (fallback.key.as_str(), fallback.reason.as_str())).collect();
    assert_eq!(reasons, [("Unresolved", "props type does not resolve")]);
}

#[test]
fn a_primitive_union_member_adds_no_props() {
    assert_eq!(
        props("Labelled"),
        [
            ("kind".to_string(), literal("link"), true),
            ("label".to_string(), PropType::String, true),
            ("href".to_string(), PropType::String, true),
        ]
    );
}

#[test]
fn an_empty_object_union_member_adds_no_props() {
    assert_eq!(
        props("Bare"),
        [
            ("kind".to_string(), literal("link"), true),
            ("label".to_string(), PropType::String, true),
            ("href".to_string(), PropType::String, true),
        ]
    );
}

#[test]
fn a_prop_one_union_member_requires_and_another_leaves_optional_is_optional() {
    assert_eq!(
        props("Sized"),
        [("id".to_string(), PropType::String, true), ("size".to_string(), PropType::Number, false)]
    );
}

#[test]
fn a_union_composes_the_react_types_of_its_members_once_each() {
    let component = outcome().components.iter().find(|component| component.key == "Tagged").unwrap();
    assert_eq!(component.composes, Some(vec!["HTMLAttributes".to_string(), "RefAttributes".to_string()]));
    let declared: Vec<_> = props("Tagged").into_iter().map(|(name, _, _)| name).collect();
    // In the order the checker forms the union's members, as for `Toned`.
    assert_eq!(declared, ["div", "span"]);
}

#[test]
fn a_generic_whose_props_are_not_its_type_parameter_is_not_instantiated() {
    let picker = props("Picker");
    let [(name, PropType::Array(items), true)] = picker.as_slice() else { panic!("{picker:?}") };
    assert_eq!(name, "items");
    assert!(matches!(items.as_ref(), PropType::Named { name, .. } if name == "T"), "{items:?}");
}

#[test]
fn a_union_member_is_read_whole_even_when_the_run_collapses_a_source_it_extends() {
    let dir = tempfile::Builder::new().prefix("DeclinedLayers").tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    // A project source of 201 props collapses under `All`: a component that extends it alone has them left to a layer.
    let big: String = (0..201).map(|i| format!("b{i}?: string; ")).collect();
    std::fs::write(root.join("sources.ts"), format!("export interface Big {{ {big}}}\n")).unwrap();
    std::fs::write(
        root.join("Either.tsx"),
        "import type { Big } from './sources';\n\
         interface BigProps extends Big { own?: boolean }\n\
         interface SmallProps { own?: boolean; tag: string }\n\
         export function Either(props: BigProps | SmallProps) { return null; }\n",
    )
    .unwrap();
    std::fs::copy(
        Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/declined/tsconfig.json"),
        root.join("tsconfig.json"),
    )
    .unwrap();
    let options = PipelineOptions {
        src_dirs: vec![root.clone()],
        use_cache: false,
        collapse_inherited_props: CollapseInheritedProps::All,
        ..PipelineOptions::default()
    };
    let output = extract(&options);
    let mut request = SemanticRequest::new(root.clone(), targets_collapsing(&output, CollapseContext::of(&options)));
    request.tsconfig = Some(root.join("tsconfig.json"));
    request.request_timeout = Duration::from_secs(60);
    let outcome = resolve(request);

    assert_eq!(outcome.fallbacks, []);
    let [component] = outcome.components.as_slice() else { panic!("{:?}", outcome.components) };
    let mut expected: Vec<(String, PropType, bool)> = vec![("own".to_string(), PropType::Boolean, false)];
    expected.extend((0..201).map(|i| (format!("b{i}"), PropType::String, false)));
    expected.push(("tag".to_string(), PropType::String, false));
    let mut got: Vec<_> =
        component.props.iter().map(|prop| (prop.name.clone(), prop.prop_type.clone(), prop.required)).collect();
    got.sort_by_key(|(name, ..)| name.clone());
    expected.sort_by_key(|(name, ..)| name.clone());
    assert_eq!(got, expected);
}
