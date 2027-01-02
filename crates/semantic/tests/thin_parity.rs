#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The thin fallback as the structural pass of a run with the checker (ADR 0026, S7e): what `extract` publishes for a
//! Chakra-shaped project whose props types are generic aliases the thin fallback declines, so that the checker's answer
//! alone says what they hold. Each test is a gap the thin fallback had against the full resolver on Chakra.

use std::sync::OnceLock;
use std::time::Duration;

use caliper_docgen_core::pipeline::{PipelineOptions, extract_with_early_roots};
use caliper_docgen_core::types::ExtractionOutput;
use caliper_docgen_core::types::options::CollapseContext;
use caliper_docgen_core::types::semantic::merge_semantic_in;
use caliper_docgen_semantic::{SemanticRequest, resolve, targets_collapsing};
use camino::Utf8PathBuf;

/// A project-local interface of more than `LARGE_API_SOURCE` members, which a run collapses into a layer as Chakra's
/// `SystemProperties` is.
fn system_properties() -> String {
    let members: String = (0..210).map(|index| format!("  s{index:03}?: string;\n")).collect();
    format!("export interface SystemProperties {{\n{members}}}\n")
}

const FACTORY: &str = r#"
import type { ComponentPropsWithoutRef, ElementType, FunctionComponent } from 'react';
import type { SystemProperties } from './system';
export type HTMLBoxProps<T extends ElementType> = Omit<ComponentPropsWithoutRef<T>, keyof SystemProperties> &
  SystemProperties;
export declare function box<T extends ElementType>(element: T): FunctionComponent<HTMLBoxProps<T>>;
"#;

const BOX: &str = r#"
import { forwardRef } from 'react';
import type { HTMLBoxProps } from './factory';
export interface BoxProps extends HTMLBoxProps<'div'> {
  tone?: 'solid' | 'ghost';
}
export const Box = forwardRef<HTMLDivElement, BoxProps>(function Box(props, ref) {
  const { tone, children, className, ...rest } = props;
  return <div ref={ref} className={className} data-tone={tone} {...rest}>{children}</div>;
});
"#;

const SPAN: &str = "import { box } from './factory';\nexport const Span = box('span');\n";

const FOR: &str = r#"
import type { ReactNode } from 'react';
export interface ForProps<T> {
  each: T[];
  children: (item: Exclude<T, undefined>) => ReactNode;
}
export function For<T extends string | undefined>(props: ForProps<T>) {
  return null;
}
"#;

const PANEL: &str = r#"
const AXES = ['s', 'n', 'e'] as const;
export interface PanelProps {
  axes?: (typeof AXES)[number][];
}
export function Panel(props: PanelProps) {
  return null;
}
"#;

/// `IconBox` never reads `children`, but most of its call sites pass it.
const ICON_BOX: &str = r#"
import { forwardRef } from 'react';
import type { BoxProps } from './Box';
export const IconBox = forwardRef<HTMLDivElement, BoxProps>(function IconBox(props, ref) {
  return <div ref={ref} {...props} />;
});
export function Uses() {
  return <><IconBox>a</IconBox><IconBox>b</IconBox><IconBox>c</IconBox></>;
}
"#;

/// The same factory in an installed package, which no structural pass reads (Chakra as a dependency, gate-large).
const DEP_SPAN: &str = "import { box } from 'dsys';\nexport const DepSpan = box('span');\n";

/// The project extracted as `extract` does with the checker: the structural output kept for the checker, its answer
/// merged over it.
fn output() -> &'static ExtractionOutput {
    static OUTPUT: OnceLock<ExtractionOutput> = OnceLock::new();
    OUTPUT.get_or_init(|| {
        let dir = tempfile::Builder::new().prefix("ThinParity").tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let react =
            std::fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../../node_modules/@types/react")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/@types")).unwrap();
        std::os::unix::fs::symlink(react, root.join("node_modules/@types/react")).unwrap();
        let system = system_properties();
        let tsconfig = r#"{ "compilerOptions": { "target": "ES2022", "module": "ESNext", "moduleResolution": "bundler", "jsx": "react-jsx", "strict": true, "skipLibCheck": true, "noEmit": true, "types": [] }, "include": ["src"] }"#;
        let package_index = format!("{system}{}", FACTORY.replace("import type { SystemProperties } from './system';", ""));
        for (name, text) in [
            ("node_modules/dsys/package.json", r#"{"name":"dsys","version":"1.0.0","types":"index.d.ts"}"#),
            ("node_modules/dsys/index.d.ts", package_index.as_str()),
            ("src/DepSpan.tsx", DEP_SPAN),
            ("src/For.tsx", FOR),
            ("src/Panel.tsx", PANEL),
            ("src/IconBox.tsx", ICON_BOX),
            ("src/system.ts", system.as_str()),
            ("src/factory.ts", FACTORY),
            ("src/Box.tsx", BOX),
            ("src/Span.tsx", SPAN),
            ("tsconfig.json", tsconfig),
        ] {
            std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            std::fs::write(root.join(name), text).unwrap();
        }
        let options = PipelineOptions { src_dirs: vec![root.join("src")], use_cache: false, ..PipelineOptions::default() };
        assert!(options.thin(), "a run with the checker is the thin fallback");
        let cx = CollapseContext::of(&options);
        let mut extracted = extract_with_early_roots(&options, |_| {});
        let mut request = SemanticRequest::new(root.clone(), targets_collapsing(&extracted, cx));
        request.tsconfig = Some(root.join("tsconfig.json"));
        request.request_timeout = Duration::from_secs(60);
        merge_semantic_in(&mut extracted, resolve(request), Default::default(), cx);
        drop(dir);
        extracted
    })
}

fn layers(key: &str) -> Vec<(String, Option<String>)> {
    let entry = output().components.get(key).unwrap_or_else(|| panic!("no component {key}"));
    entry.inheritance.iter().map(|layer| (layer.type_name.clone(), layer.html_element.clone())).collect()
}

/// A generic factory's result the thin fallback declines is kept for the checker and published with its answer,
/// as it was with the full resolver (Chakra's `Span`, `Presence`, `CheckboxGroup`, … were dropped).
#[test]
fn a_factory_result_the_thin_fallback_declines_is_published_with_the_checkers_props() {
    assert_eq!(output().components.keys().collect::<Vec<_>>(), ["Box", "DepSpan", "For", "IconBox", "Panel", "Span"]);
    assert_eq!(
        layers("Span"),
        [("ComponentPropsWithoutRef".to_string(), Some("span".to_string())), ("SystemProperties".to_string(), None)]
    );
}

/// The element layer the merge adds comes before the layers the checker's answer adds for the project's own sources,
/// as the structural resolver read `Omit<ComponentPropsWithoutRef<T>, …> & SystemProperties` (Chakra's 508 reordered
/// components), and after those of a dependency's, which it never read (gate-large's Chakra components).
#[test]
fn the_element_layer_comes_before_the_project_layers_the_answer_adds_and_after_a_dependency_s() {
    let element = |tag: &str| ("ComponentPropsWithoutRef".to_string(), Some(tag.to_string()));
    let system = ("SystemProperties".to_string(), None);
    assert_eq!(layers("Box"), [element("div"), system.clone()]);
    assert_eq!(layers("DepSpan"), [system, element("span")]);
}

/// A React attribute the component's body reads is a listed prop, not a member of the element layer, when only the
/// checker reads the layer (Chakra's `AspectRatio.children` and `className`, 40 props).
#[test]
fn a_react_attribute_the_body_reads_is_listed_when_only_the_checker_reads_its_layer() {
    let entry = &output().components["Box"];
    assert_eq!(entry.props.keys().collect::<Vec<_>>(), ["children", "className", "ref", "tone"]);
    let element = &entry.inheritance[0];
    assert!(!element.members.iter().any(|name| name == "children" || name == "className"), "{:?}", element.members);
}

fn type_of(key: &str, prop: &str) -> serde_json::Value {
    let entry = output().components.get(key).unwrap_or_else(|| panic!("no component {key}"));
    let prop = entry.props.get(prop).unwrap_or_else(|| panic!("no prop {key}.{prop}"));
    serde_json::to_value(&prop.prop_type).unwrap()
}

/// A reference open in a generic component's own type parameter stays the named type TypeScript spells, where the
/// checker defers it (Chakra's `For.children`, `RecipePropsProvider.value`), read through the props interface
/// instantiated at the component's own parameter.
#[test]
fn a_reference_open_in_the_components_type_parameter_stays_named() {
    let t = serde_json::json!({ "kind": "named", "name": "T", "args": [] });
    let expected = serde_json::json!({
        "kind": "function",
        "typeParams": [],
        "params": [{ "name": "item", "type": { "kind": "named", "name": "Exclude", "args": [t, { "kind": "undefined" }] } }],
        "returnType": { "kind": "named", "name": "ReactNode", "args": [] },
    });
    assert_eq!(type_of("For", "children"), expected);
}

/// An element of a project's `as const` array keeps the order the source writes (Chakra's
/// `FloatingPanelResizeTriggers.axes`).
#[test]
fn an_element_of_a_const_array_keeps_the_written_order() {
    let literal = |value: &str| serde_json::json!({ "kind": "stringLiteral", "value": value });
    let union = serde_json::json!({ "kind": "union", "members": [literal("s"), literal("n"), literal("e")] });
    let axes = type_of("Panel", "axes");
    assert_eq!(axes["element"], union, "{axes}");
}

/// A React attribute most call sites pass is listed where only the checker reads its element layer (Chakra's
/// `IconButton.children`, `DatePickerTable.children`).
#[test]
fn a_react_attribute_most_call_sites_pass_is_listed_when_only_the_checker_reads_its_layer() {
    assert!(
        output().components["IconBox"].props.contains_key("children"),
        "{:?}",
        output().components["IconBox"].props.keys()
    );
}
