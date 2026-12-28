#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::let_underscore_must_use
)]
//! The thin structural fallback (ADR 0026, slice S7c; `PipelineOptions::thin_fallback`): module-level, non-generic
//! project declarations resolve as the full resolver resolves them; every other form is `opaque` with the
//! `needsChecker` reason naming it, and a diagnostic, never a guess.

use caliper_docgen_core::pipeline::{CollapseInheritedProps, PipelineOptions, extract};
use caliper_docgen_core::types::{DiagnosticSeverity, ExtractionOutput};
use camino::Utf8PathBuf;
use serde_json::{Value, json};
use tempfile::TempDir;

const TYPES: &str = r#"
export interface Base { id: string }
export interface Generic<T> { value: T }
export type Keys = 'a' | 'b';
export enum Size { Small = 'sm', Large = 'lg' }
"#;

const PLAIN: &str = r#"
import * as React from 'react';
import { Base, Size } from './types';
type Kind = 'solid' | 'ghost';
/** A plain props type. */
interface PlainProps extends Base {
  /** The label. */
  label: string;
  size?: Size;
  kind: Kind;
  tuple?: [string, number];
  onPress?: (value: number) => void;
  children?: React.ReactNode;
}
export function Plain(props: PlainProps) { return null; }
"#;

const FORMS: &str = r#"
import { Base, Generic, Keys } from './types';
import { Size } from '@/types';
import type { Theme } from 'some-package';
const sizes = { sm: 1, lg: 2 };
interface FormsProps {
  a: typeof sizes;
  b: keyof Base;
  c: Base['id'];
  d: string extends number ? 1 : 2;
  e: { [K in Keys]: number };
  f: Generic<string>;
  g: Partial<Base>;
  h: Theme;
  i: <T>(value: T) => T;
  j?: Size;
  k: { <T>(value: T): T };
}
export function Forms(props: FormsProps) { return null; }
export function List<T>(props: { item: T; label: string }) { return null; }
export function createTone() {
  enum Tone { A = 'a' }
  return function ToneBox(props: { tone: Tone }) { return null; };
}
export const ToneBox = createTone();
"#;

const BASES: &str = r#"
import { Base, Generic } from './types';
interface OmitProps extends Omit<Base, 'id'> { own: string }
export function OmitBase(props: OmitProps) { return null; }
interface GenericProps extends Generic<number> { own: string }
export function GenericBase(props: GenericProps) { return null; }
type Aliased = Pick<Base, 'id'>;
export function PickAlias(props: Aliased) { return null; }
"#;

/// The project extracted with the structural resolver alone, thin and then full, inside this crate so that `react`
/// resolves to the workspace's `@types/react`.
fn project() -> (ExtractionOutput, ExtractionOutput) {
    let tmp = TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    let tsconfig = r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@/*": ["./*"] }, "jsx": "react-jsx" } }"#;
    let files = [("types.ts", TYPES), ("Plain.tsx", PLAIN), ("Forms.tsx", FORMS), ("Bases.tsx", BASES)];
    std::fs::write(root.join("tsconfig.json"), tsconfig).unwrap();
    for (name, body) in files {
        std::fs::write(root.join(name), body).unwrap();
    }
    let run = |thin: bool| {
        extract(&PipelineOptions {
            src_dirs: vec![root.clone()],
            use_cache: false,
            collapse_inherited_props: CollapseInheritedProps::None,
            checker: false,
            thin_fallback: thin,
            load_dependencies: !thin,
            ..Default::default()
        })
    };
    (run(true), run(false))
}

/// Each prop of `component` as JSON, by name: its type, requiredness, description and `degradedBy`.
fn props_of(output: &ExtractionOutput, component: &str) -> Vec<(String, Value)> {
    let entry = output.components.get(component).unwrap_or_else(|| panic!("no component {component}"));
    entry.props.iter().map(|(name, prop)| (name.to_string(), serde_json::to_value(&**prop).unwrap())).collect()
}

fn type_of(output: &ExtractionOutput, component: &str, prop: &str) -> Value {
    let entry = output.components.get(component).unwrap_or_else(|| panic!("no component {component}"));
    let prop = entry.props.get(prop).unwrap_or_else(|| panic!("no prop {component}.{prop}"));
    serde_json::to_value(&prop.prop_type).unwrap()
}

fn needs_checker(raw: &str, form: &str) -> Value {
    json!({ "kind": "opaque", "raw": raw, "reason": { "type": "needsChecker", "form": form } })
}

fn thin_messages(output: &ExtractionOutput, severity: DiagnosticSeverity) -> Vec<String> {
    let mut messages: Vec<String> = output
        .diagnostics
        .iter()
        .filter(|d| d.severity == severity && d.message.contains("thin structural fallback"))
        .map(|d| d.message.clone())
        .collect();
    messages.sort();
    messages
}

#[test]
fn module_level_non_generic_project_declarations_resolve_as_the_full_resolver_resolves_them() {
    let (thin, full) = project();
    let props = props_of(&thin, "Plain");
    assert_eq!(props, props_of(&full, "Plain"));
    let names: Vec<&str> = props.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["children", "id", "kind", "label", "onPress", "size", "tuple"]);
    let kind = json!({ "kind": "literalUnion", "members": ["solid", "ghost"], "hasDefault": false });
    assert_eq!(type_of(&thin, "Plain", "kind"), kind);
}

#[test]
fn each_form_outside_the_subset_is_opaque_and_names_it() {
    let (thin, full) = project();
    let expected = [
        ("a", needs_checker("typeof sizes", "typeOf")),
        ("b", needs_checker("keyof Base", "keyOf")),
        ("c", needs_checker("Base[\"id\"]", "indexedAccess")),
        ("d", needs_checker("string extends number ? 1 : 2", "conditional")),
        ("e", needs_checker("{ [K in Keys]: number }", "mapped")),
        ("f", needs_checker("Generic<string>", "generic")),
        ("g", needs_checker("Partial<Base>", "utilityType")),
        ("h", needs_checker("Theme", "dependencyType")),
        ("i", needs_checker("<T>(value: T) => T", "generic")),
    ];
    for (prop, ty) in &expected {
        assert_eq!(&type_of(&thin, "Forms", prop), ty, "Forms.{prop}");
        let degraded = &thin.components["Forms"].props[*prop].degraded_by;
        assert_eq!(degraded, &["needsChecker"], "Forms.{prop}");
    }
    assert_eq!(type_of(&thin, "List", "item"), needs_checker("T", "typeParameter"));
    // A generic call signature is as generic as a generic function type.
    assert_eq!(type_of(&thin, "Forms", "k")["reason"], json!({ "type": "needsChecker", "form": "generic" }));
    // An enum declared in a function, as an interface or alias there is.
    assert_eq!(type_of(&thin, "ToneBox", "tone")["reason"], json!({ "type": "needsChecker", "form": "functionLocal" }));
    // A project enum through a tsconfig path is the project's, not a dependency's.
    let size = json!({ "kind": "union", "members": [
        { "kind": "stringLiteral", "value": "sm" }, { "kind": "stringLiteral", "value": "lg" }
    ] });
    assert_eq!(type_of(&thin, "Forms", "j"), size);
    assert_eq!(type_of(&full, "Forms", "j"), size);
    assert_eq!(type_of(&thin, "List", "label"), json!({ "kind": "string" }));
    // One diagnostic per declined form.
    // One diagnostic per declined form; `k` prints as `i` does, and a run reports a diagnostic once.
    assert_eq!(thin_messages(&thin, DiagnosticSeverity::Info).len(), expected.len() + 2);

    // The full resolver reads them: the change is the thin fallback's alone.
    for (prop, ty) in &expected {
        assert_ne!(&type_of(&full, "Forms", prop), ty, "Forms.{prop}");
    }
}

#[test]
fn a_props_base_outside_the_subset_is_named_in_composes_with_a_warning() {
    let (thin, full) = project();
    // An alias whose body is a utility is declined by its name.
    for (component, base) in
        [("OmitBase", "Omit<Base, \"id\">"), ("GenericBase", "Generic<number>"), ("PickAlias", "Aliased")]
    {
        let entry = &thin.components.get(component).unwrap_or_else(|| panic!("no component {component}"));
        let own: Vec<&str> = entry.props.keys().map(String::as_str).collect();
        let expected_own: &[&str] = if component == "PickAlias" { &[] } else { &["own"] };
        assert_eq!(own, expected_own, "{component}");
        assert_eq!(entry.composes, [base], "{component}");
        assert!(full.components[component].composes.is_empty(), "{component}");
    }
    let warnings = thin_messages(&thin, DiagnosticSeverity::Warning);
    assert_eq!(warnings.len(), 3, "{warnings:#?}");
    assert!(warnings.iter().all(|message| message.ends_with("its props are not listed")), "{warnings:#?}");
}
