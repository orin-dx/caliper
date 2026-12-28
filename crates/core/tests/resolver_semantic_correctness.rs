#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Props types whose meaning depends on more than a declaration's spelling: a union member's type arguments, a mapped
//! type's key remapping, the lexical scope a name is read in, and utility types the resolver cannot evaluate.

use std::collections::BTreeMap;

use caliper_docgen_core::pipeline::{PipelineOptions, extract};
use caliper_docgen_core::types::{DiagnosticCode, DiagnosticSeverity, ExtractionOutput};
use camino::Utf8PathBuf;

fn run(files: &[(&str, &str)]) -> ExtractionOutput {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path()).unwrap()).unwrap();
    let lib = root.join("node_modules/typescript/lib");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(root.join("node_modules/typescript/package.json"), r#"{"name":"typescript","version":"5.9.3"}"#)
        .unwrap();
    for file in ["lib.es5.d.ts", "lib.dom.d.ts"] {
        std::fs::write(lib.join(file), "").unwrap();
    }
    for (name, source) in files {
        std::fs::write(root.join(name), source).unwrap();
    }
    let options =
        PipelineOptions { src_dirs: vec![root.clone()], cache_dir: Some(root.join(".cache")), ..Default::default() };
    extract(&options)
}

/// Each prop as `name: type`, with `?` after an optional prop's name.
fn props(output: &ExtractionOutput, component: &str) -> BTreeMap<String, String> {
    output.components[component]
        .props
        .iter()
        .map(|(name, prop)| (format!("{name}{}", if prop.required { "" } else { "?" }), prop.prop_type.raw_string()))
        .collect()
}

fn expected(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(name, ty)| ((*name).to_owned(), (*ty).to_owned())).collect()
}

/// The diagnostics other than `Info`, as `(code, message)` with the temporary root cut from the message.
fn severe(output: &ExtractionOutput) -> Vec<(DiagnosticCode, String)> {
    output
        .diagnostics
        .iter()
        .filter(|d| matches!(d.severity, DiagnosticSeverity::Error | DiagnosticSeverity::Warning))
        .map(|d| (d.code.clone(), d.message.split(" in '/").next().unwrap_or(&d.message).to_owned()))
        .collect()
}

fn codes(output: &ExtractionOutput) -> Vec<DiagnosticCode> {
    output.diagnostics.iter().map(|d| d.code.clone()).collect()
}

// ─── Union members keep their type arguments ─────────────────────────────────

#[test]
fn union_of_utility_applications_resolves_each_member_with_its_arguments() {
    let output = run(&[(
        "a.tsx",
        r#"
        interface Base { a: string; b: number }
        type Props = Pick<Base, "a"> | Pick<Base, "b">;
        export function U(props: Props) { return <div />; }
        "#,
    )]);
    assert_eq!(severe(&output), vec![]);
    assert_eq!(props(&output, "U"), expected(&[("a?", "string"), ("b?", "number")]));
}

#[test]
fn union_of_generic_variants_keeps_the_discriminant_each_member_is_given() {
    let output = run(&[(
        "a.tsx",
        r#"
        type Variant<K extends string, V> = { kind: K; value: V };
        type Props = Variant<"a", string> | Variant<"b", number>;
        export function V(props: Props) { return <div />; }
        "#,
    )]);
    assert_eq!(severe(&output), vec![]);
    assert_eq!(props(&output, "V"), expected(&[("kind", r#""a" | "b""#), ("value", "string | number")]));
    assert_eq!(codes(&output), vec![DiagnosticCode::DiscriminatedUnion]);
}

// ─── Mapped types with `as` key remapping ────────────────────────────────────

#[test]
fn mapped_type_whose_as_clause_filters_keys_lists_the_kept_keys() {
    let output = run(&[(
        "a.tsx",
        r#"
        interface Base { click: string; hover?: number; focus: boolean }
        type Without = { [K in keyof Base as K extends "click" ? never : K]: Base[K] };
        type Only = { [K in keyof Base as K extends "click" | "hover" ? K : never]: Base[K] };
        export function W(props: Without) { return <div />; }
        export function O(props: Only) { return <div />; }
        "#,
    )]);
    assert_eq!(severe(&output), vec![]);
    assert_eq!(props(&output, "W"), expected(&[("focus", "boolean"), ("hover?", "number")]));
    assert_eq!(props(&output, "O"), expected(&[("click", "string"), ("hover?", "number")]));
}

#[test]
fn mapped_type_with_key_remapping_is_diagnosed_instead_of_listing_the_source_keys() {
    let output = run(&[(
        "a.tsx",
        r#"
        interface Base { click: string; hover: number }
        type Handlers = { [K in keyof Base as `on${Capitalize<K>}`]: Base[K] };
        type Dropped = { [K in keyof Base as never]: Base[K] };
        export function H(props: Handlers) { return <div />; }
        export function N(props: Dropped) { return <div />; }
        "#,
    )]);
    assert_eq!(props(&output, "H"), expected(&[]));
    assert_eq!(props(&output, "N"), expected(&[]));
    let opaque =
        |written: &str| (DiagnosticCode::OpaqueType, format!("'{written}' cannot be used as a component's props base"));
    assert_eq!(
        severe(&output),
        vec![
            opaque("{ [K in keyof Base as `on${Capitalize<K>}`]: Base[K] }"),
            opaque("{ [K in keyof Base as never]: Base[K] }"),
        ]
    );
}

// ─── Builtin names declared in a function body ───────────────────────────────

#[test]
fn builtin_names_declared_in_a_factory_body_are_the_local_declarations() {
    let output = run(&[
        (
            "a.tsx",
            r#"
            export function make() {
                interface HTMLAttributes { custom: string }
                interface P extends HTMLAttributes { own: number }
                return (p: P) => <div />;
            }
            export function makePick() {
                type Pick<T, K> = { picked: string };
                interface Base { a: string; b: number }
                return (p: Pick<Base, "a">) => <div />;
            }
            "#,
        ),
        ("b.tsx", "import { make, makePick } from './a';\nexport const A = make();\nexport const B = makePick();\n"),
    ]);
    assert_eq!(severe(&output), vec![]);
    assert_eq!(props(&output, "A"), expected(&[("custom", "string"), ("own", "number")]));
    assert_eq!(props(&output, "B"), expected(&[("picked", "string")]));
}

// ─── Extractor keys ──────────────────────────────────────────────────────────

#[test]
fn nested_function_of_the_same_name_does_not_replace_the_module_factory() {
    let output = run(&[
        (
            "a.tsx",
            r#"
            export function make() { return (p: { fromModule: string }) => <div />; }
            function wrapper() {
                function make<T>() { return (p: { fromNested: T }) => <div />; }
                return make;
            }
            "#,
        ),
        ("b.tsx", "import { make } from './a';\nexport const Made = make();\n"),
    ]);
    assert_eq!(severe(&output), vec![]);
    assert_eq!(props(&output, "Made"), expected(&[("fromModule", "string")]));
}

#[test]
fn inline_props_after_an_enum_merge_drops_its_alias_get_their_own_alias() {
    let output = run(&[(
        "a.tsx",
        r#"
        enum E { A = "a" }
        export function One(props: { one: string }) { return <div />; }
        enum E { B = Math.random() }
        export function Two(props: { two: number }) { return <div />; }
        "#,
    )]);
    assert_eq!(severe(&output), vec![]);
    assert_eq!(props(&output, "One"), expected(&[("one", "string")]));
    assert_eq!(props(&output, "Two"), expected(&[("two", "number")]));
}

// ─── Utility types as a props base ───────────────────────────────────────────

#[test]
fn non_nullable_props_base_has_its_arguments_props() {
    let output = run(&[(
        "a.tsx",
        r#"
        interface Opt { a?: string }
        export function NN(props: NonNullable<Opt>) { return <div />; }
        export function NU(props: NonNullable<Opt | undefined>) { return <div />; }
        "#,
    )]);
    assert_eq!(severe(&output), vec![]);
    assert_eq!(props(&output, "NN"), expected(&[("a?", "string")]));
    assert_eq!(props(&output, "NU"), expected(&[("a?", "string")]));
}

#[test]
fn non_nullable_of_an_alias_that_may_hold_null_is_diagnosed() {
    let output = run(&[(
        "a.tsx",
        r#"
        interface Opt { a?: string }
        type Maybe = Opt | null;
        export function NM(props: NonNullable<Maybe>) { return <div />; }
        "#,
    )]);
    assert_eq!(props(&output, "NM"), expected(&[]));
    assert_eq!(
        severe(&output),
        vec![(DiagnosticCode::OpaqueType, "Cannot evaluate the props of 'NonNullable<Maybe>'".to_owned())]
    );
}

#[test]
fn utility_props_base_the_resolver_cannot_evaluate_is_diagnosed() {
    let output = run(&[(
        "a.tsx",
        r#"
        declare function useThing(): { a: string };
        export function RT(props: ReturnType<typeof useThing>) { return <div />; }
        "#,
    )]);
    assert_eq!(props(&output, "RT"), expected(&[]));
    assert_eq!(
        severe(&output),
        vec![(DiagnosticCode::OpaqueType, "Cannot evaluate the props of 'ReturnType<typeof useThing>'".to_owned())]
    );
}

// ─── Factory type parameters ─────────────────────────────────────────────────

#[test]
#[ignore = "needs ResolveState to bind a factory's type parameters only under the factory's scope (types/global.rs)"]
fn factory_type_parameter_does_not_bind_a_module_level_name() {
    let output = run(&[
        (
            "a.tsx",
            r#"
            type T = string;
            interface SharedProps { label: T }
            export function make<T>() {
                interface P extends SharedProps { value: T }
                return (p: P) => <div />;
            }
            "#,
        ),
        ("b.tsx", "import { make } from './a';\nexport const Made = make<number>();\n"),
    ]);
    assert_eq!(props(&output, "Made"), expected(&[("label", "string"), ("value", "T")]));
}
