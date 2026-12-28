#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::let_underscore_must_use
)]
//! Lexical scope isolation for type aliases, enums and classes across function bodies, blocks and `switch` cases.

use std::collections::BTreeMap;

use caliper_docgen_core::pipeline::{PipelineOptions, extract};
use caliper_docgen_core::types::{DiagnosticSeverity, ExtractionOutput};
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

fn prop_types(output: &ExtractionOutput, component: &str) -> BTreeMap<String, String> {
    output.components[component].props.iter().map(|(name, prop)| (name.clone(), prop.prop_type.raw_string())).collect()
}

fn severe(output: &ExtractionOutput) -> Vec<String> {
    output
        .diagnostics
        .iter()
        .filter(|d| matches!(d.severity, DiagnosticSeverity::Error | DiagnosticSeverity::Warning))
        .map(|d| d.message.clone())
        .collect()
}

// ─── Type aliases ────────────────────────────────────────────────────────────

#[test]
fn type_alias_in_function_block_and_switch_case_does_not_overwrite_module_alias() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            function before() { type Props = { fromBefore: number }; return null; }
            type Props = { fromModule: string };
            { type Props = { fromBlock: boolean }; }
            switch (x) {
                case 1:
                    type Props = { fromSwitch: number };
                    break;
                default:
                    type Props = { fromDefault: boolean };
            }
            export function Plain(props: Props) { return <div />; }
            export function make() {
                type Props = { fromFactory: number };
                return (p: Props) => <div />;
            }
            "#,
        ),
        ("Field.tsx", "import { make } from './factory';\nexport const Field = make();\n"),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(prop_types(&output, "Plain"), BTreeMap::from([("fromModule".into(), "string".into())]));
    assert_eq!(prop_types(&output, "Field"), BTreeMap::from([("fromFactory".into(), "number".into())]));
}

#[test]
fn type_alias_only_in_switch_case_or_block_does_not_leak_to_module_level() {
    let output = run(&[(
        "case.tsx",
        r#"
        switch (x) {
            case 1:
                type OnlyInSwitch = { secret: string };
                break;
        }
        { type OnlyInBlock = { secret: number }; }
        export function A(props: OnlyInSwitch) { return <div />; }
        export function B(props: OnlyInBlock) { return <div />; }
        "#,
    )]);
    assert_eq!(prop_types(&output, "A"), BTreeMap::new());
    assert_eq!(prop_types(&output, "B"), BTreeMap::new());
    let warnings = severe(&output);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
}

#[test]
fn sibling_functions_isolate_same_named_type_aliases_and_do_not_leak() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            export function makeA() {
                type Row = { a: string };
                type OnlyA = { secret: number };
                type Props = Row & OnlyA;
                return (p: Props) => <div />;
            }
            export function makeB() {
                type Row = { b: number };
                type Props = Row & { leaked: OnlyA };
                return (p: Props) => <div />;
            }
            "#,
        ),
        (
            "Fields.tsx",
            "import { makeA, makeB } from './factory';\nexport const FieldA = makeA();\nexport const FieldB = makeB();\n",
        ),
    ]);
    assert_eq!(
        prop_types(&output, "FieldA"),
        BTreeMap::from([("a".into(), "string".into()), ("secret".into(), "number".into())])
    );
    assert_eq!(
        prop_types(&output, "FieldB"),
        BTreeMap::from([("b".into(), "number".into()), ("leaked".into(), "OnlyA".into())])
    );
    let warnings = severe(&output);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("OnlyA"), "{warnings:?}");
}

#[test]
fn local_generic_type_alias_indexed_access_and_type_argument_keep_their_scope() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            type Row = { val: string };
            type Wrap<T> = { outer: T };
            type Box<T> = { boxed: T };
            type Size = "sm" | "lg";
            export function Plain(props: Wrap<Row> & { size: `${Size}-btn` }) { return <div />; }
            export function make() {
                type Row = { val: number };
                type Wrap<T> = { inner: T };
                type Size = "xs";
                type Props = Wrap<Row['val']> & Box<Row> & { size: `${Size}-btn` };
                return (p: Props) => <div />;
            }
            "#,
        ),
        ("Field.tsx", "import { make } from './factory';\nexport const Field = make();\n"),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(
        prop_types(&output, "Plain"),
        BTreeMap::from([("outer".into(), "{ val: string }".into()), ("size".into(), "\"sm-btn\" | \"lg-btn\"".into())])
    );
    assert_eq!(
        prop_types(&output, "Field"),
        BTreeMap::from([
            ("boxed".into(), "{ val: number }".into()),
            ("inner".into(), "number".into()),
            ("size".into(), "\"xs-btn\"".into()),
        ])
    );
}

// ─── Enums ───────────────────────────────────────────────────────────────────

#[test]
fn enum_in_function_block_and_switch_case_is_isolated_from_module_enum() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            function before() { enum Tone { Early = "early" } return Tone.Early; }
            export enum Tone { Primary = "primary", Secondary = "secondary" }
            { enum Tone { Block = "block" } }
            switch (x) {
                case 1:
                    enum Tone { CaseOne = "case1" }
                    break;
                case 2:
                    enum Tone { CaseTwo = "case2" }
                    break;
            }
            export function Plain(props: { tone: Tone; member: Tone.Primary }) { return <div />; }
            export function make() {
                enum Tone { Warm = "warm" }
                enum Tone { Cool = "cool" }
                interface Props { tone: Tone; member: Tone.Warm }
                return (p: Props) => <div />;
            }
            "#,
        ),
        ("Field.tsx", "import { make } from './factory';\nexport const Field = make();\n"),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(
        prop_types(&output, "Plain"),
        BTreeMap::from([
            ("member".into(), "Tone.Primary".into()),
            ("tone".into(), "\"primary\" | \"secondary\"".into()),
        ])
    );
    assert_eq!(
        prop_types(&output, "Field"),
        BTreeMap::from([("member".into(), "Tone.Warm".into()), ("tone".into(), "\"warm\" | \"cool\"".into())])
    );
    let public_tone: Vec<&str> = output.enums["Tone"].iter().map(|e| e.name.as_str()).collect();
    assert_eq!(public_tone, ["Primary", "Secondary"]);
    assert_eq!(output.enums.keys().collect::<Vec<_>>(), ["Tone"]);
}

#[test]
fn enum_only_in_switch_case_does_not_leak_to_module_level() {
    let output = run(&[(
        "case.tsx",
        r#"
        switch (x) {
            case 1:
                enum LocalTone { A = "a" }
                break;
        }
        export function Plain(props: { tone: LocalTone; member: LocalTone.A }) { return <div />; }
        "#,
    )]);
    assert_eq!(
        prop_types(&output, "Plain"),
        BTreeMap::from([("member".into(), "LocalTone.A".into()), ("tone".into(), "LocalTone".into())])
    );
    let warnings = severe(&output);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(output.enums.is_empty(), "{:?}", output.enums);
}

#[test]
fn sibling_functions_isolate_same_named_enums() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            export function makeA() {
                enum Level { One = 1 }
                interface Props { level: Level; member: Level.One }
                return (p: Props) => <div />;
            }
            export function makeB() {
                enum Level { Two = 2 }
                interface Props { level: Level; member: Level.Two }
                return (p: Props) => <div />;
            }
            "#,
        ),
        (
            "Fields.tsx",
            "import { makeA, makeB } from './factory';\nexport const FieldA = makeA();\nexport const FieldB = makeB();\n",
        ),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(
        prop_types(&output, "FieldA"),
        BTreeMap::from([("level".into(), "1".into()), ("member".into(), "Level.One".into())])
    );
    assert_eq!(
        prop_types(&output, "FieldB"),
        BTreeMap::from([("level".into(), "2".into()), ("member".into(), "Level.Two".into())])
    );
}

// ─── Classes ─────────────────────────────────────────────────────────────────

#[test]
fn class_in_function_block_or_switch_case_does_not_replace_module_type() {
    let output = run(&[(
        "case.tsx",
        r#"
        function before() { class Props {} return new Props(); }
        { class Props {} }
        switch (x) {
            case 1:
                class Props {}
                break;
        }
        interface Props { label: string }
        export function Plain(props: Props) { return <div />; }
        "#,
    )]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(prop_types(&output, "Plain"), BTreeMap::from([("label".into(), "string".into())]));
}

#[test]
fn class_only_in_switch_case_or_sibling_function_does_not_leak() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            switch (x) {
                case 1:
                    class SwitchOnly {}
                    break;
            }
            export function Plain(props: { item: SwitchOnly }) { return <div />; }
            export function makeA() {
                class LocalModel {}
                interface Props { model: LocalModel }
                return (p: Props) => <div />;
            }
            export function makeB() {
                interface Props { model: LocalModel }
                return (p: Props) => <div />;
            }
            "#,
        ),
        (
            "Fields.tsx",
            "import { makeA, makeB } from './factory';\nexport const FieldA = makeA();\nexport const FieldB = makeB();\n",
        ),
    ]);
    assert_eq!(prop_types(&output, "FieldA"), BTreeMap::from([("model".into(), "LocalModel".into())]));
    let warnings = severe(&output);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("SwitchOnly")), "{warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("LocalModel")), "{warnings:?}");
}

// ─── Local value bindings, generic arguments, shadowing & output hygiene ─────

#[test]
fn local_variant_bags_and_const_arrays_resolve_in_factory_scope() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            declare function cva(base: string, config: unknown): unknown;
            const styles = cva("mod", { variants: { tone: { modTone: "a" } } });
            const SIZES = ["mod-sm", "mod-lg"] as const;
            declare const MODES: readonly ["mod-on", "mod-off"];
            export function makeField() {
                const styles = cva("local", { variants: { tone: { localA: "a", localB: "b" } } });
                const SIZES = ["sm", "lg"] as const;
                const MODES: readonly ["on", "off"] = ["on", "off"];
                interface Props extends VariantProps<typeof styles> {
                    size: (typeof SIZES)[number];
                    mode: (typeof MODES)[number];
                }
                return (p: Props) => <div />;
            }
            "#,
        ),
        ("Field.tsx", "import { makeField } from './factory';\nexport const Field = makeField();\n"),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(
        prop_types(&output, "Field"),
        BTreeMap::from([
            ("mode".into(), "\"on\" | \"off\"".into()),
            ("size".into(), "\"sm\" | \"lg\"".into()),
            ("tone".into(), "\"localA\" | \"localB\" | null".into()),
        ])
    );
}

#[test]
fn local_declaration_passed_to_module_generic_alias_resolves_without_leaking_scope_suffix() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            type Box<T> = { value: T };
            type WithCb<T> = { onRow: (row: T) => void };
            type Row = "module-row";
            export function makeField() {
                type Row = "local-row";
                class LocalItem {}
                type Props = {
                    boxed: Box<Row>;
                    cb: WithCb<LocalItem>;
                };
                return (p: Props) => <div />;
            }
            "#,
        ),
        ("Field.tsx", "import { makeField } from './factory';\nexport const Field = makeField();\n"),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    let props = prop_types(&output, "Field");
    assert_eq!(props["boxed"], "{ value: \"local-row\" }");
    assert_eq!(props["cb"], "{ onRow: (row: LocalItem) => void }");
    for ty in props.values() {
        assert!(!ty.contains('@'), "internal scope suffix leaked into output: {ty}");
    }
}

#[test]
fn factory_generic_component_aliases_and_at_file_keep_their_own_scopes() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            import * as React from "react";
            type Comp<P> = React.FC<P>;
            interface CompIface<P> extends React.FC<P> {}
            interface LocalProps { modOnly: string }
            export type ModuleComp = React.FC<{ fromModule: boolean }>;

            export function makeViaAlias<T>() {
                interface LocalProps { fromAlias: number }
                const C = (() => <div />) as any;
                return C as Comp<LocalProps>;
            }
            export function makeViaIface<T>() {
                interface LocalProps { fromIface: string }
                const C = (() => <div />) as any;
                return C as CompIface<LocalProps>;
            }
            export function identityFactory<T>() {
                type ModuleComp = React.FC<{ wrongLocal: number }>;
                const C = (() => <div />) as any;
                return C as T;
            }
            "#,
        ),
        (
            "Fields.tsx",
            r#"
            import { identityFactory, makeViaAlias, makeViaIface, type ModuleComp } from "./factory";
            export const ViaAlias = makeViaAlias<number>();
            export const ViaIface = makeViaIface<string>();
            export const Identity = identityFactory<ModuleComp>();
            "#,
        ),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    let keys: Vec<&String> = output.components.keys().collect();
    assert_eq!(keys, ["Identity", "ViaAlias", "ViaIface"], "components: {keys:?}");
    assert_eq!(prop_types(&output, "ViaAlias"), BTreeMap::from([("fromAlias".into(), "number".into())]));
    assert_eq!(prop_types(&output, "ViaIface"), BTreeMap::from([("fromIface".into(), "string".into())]));
    assert_eq!(prop_types(&output, "Identity"), BTreeMap::from([("fromModule".into(), "boolean".into())]));
}

#[test]
fn local_interface_and_unfolded_enum_shadow_module_declarations() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            declare const compute: () => number;
            type Size = "sm" | "lg";
            type Tone = "outer-a" | "outer-b";
            export function makeShadowed() {
                interface Size {}
                enum Tone { Dyn = compute(), Ok = "ok" }
                return (p: { tpl: `${Size}-btn`; tone: Tone; member: Tone.Ok }) => <div />;
            }
            "#,
        ),
        ("Field.tsx", "import { makeShadowed } from './factory';\nexport const Field = makeShadowed();\n"),
    ]);
    let props = prop_types(&output, "Field");
    // Template literal must NOT expand using shadowed module `type Size = "sm" | "lg"`.
    assert_eq!(props["tpl"], "`${Size}-btn`");
    // Unfolded local `enum Tone` must shadow outer `type Tone` (not resolve to "outer-a" | "outer-b").
    assert_eq!(props["tone"], "Tone");
    // Known member of local enum still resolves even when the file has no interfaces/aliases in a fallback-enabled index.
    assert_eq!(props["member"], "Tone.Ok");
}

#[test]
fn unfolded_local_enum_member_resolves_when_file_has_no_interfaces_or_aliases_and_deps_enabled() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("factory.tsx"),
        r#"
        declare const compute: () => number;
        export function makeInline() {
            enum Tone { Dyn = compute(), Ok = "ok" }
            return (p: { member: Tone.Ok }) => <div />;
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        src.join("Field.tsx"),
        "import { makeInline } from './factory';\nexport const Field = makeInline();\n",
    )
    .unwrap();
    let options = PipelineOptions {
        src_dirs: vec![Utf8PathBuf::from_path_buf(src).unwrap()],
        load_dependencies: true,
        use_cache: false,
        ..Default::default()
    };
    let output = extract(&options);
    let warnings: Vec<String> = output
        .diagnostics
        .iter()
        .filter(|d| {
            d.severity != DiagnosticSeverity::Info
                && d.code != caliper_docgen_core::types::DiagnosticCode::MissingTypeLibrary
        })
        .map(|d| d.message.clone())
        .collect();
    assert_eq!(warnings, Vec::<String>::new());
    assert_eq!(prop_types(&output, "Field"), BTreeMap::from([("member".into(), "Tone.Ok".into())]));
}

#[test]
fn generic_alias_arguments_preserve_local_scope_for_typeof_const_arrays_variant_bags_and_enum_members() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            declare const compute: () => number;
            declare function cva(base: string, config: unknown): unknown;
            type Box<T> = { value: T };
            type Variants<T> = VariantProps<T>;
            type WithExtra<T> = T & { extra: boolean };
            const SIZES = ["mod-sm", "mod-lg"] as const;
            const styles = cva("mod", { variants: { tone: { modTone: "a" } } });
            enum Tone { Ok = "mod-ok" }
            export function makeField() {
                const SIZES = ["sm", "lg"] as const;
                const styles = cva("local", { variants: { tone: { localA: "a", localB: "b" } } });
                enum Tone { Dyn = compute(), Ok = "local-ok" }
                type LocalBox<T> = { inner: T };
                type Props = Variants<typeof styles> & {
                    size: Box<(typeof SIZES)[number]>;
                    localSize: LocalBox<(typeof SIZES)[number]>;
                    member: Box<Tone.Ok>;
                    unfolded: Box<Tone>;
                };
                return (p: Props) => <div />;
            }
            export function makeWrappedVariant() {
                const styles = cva("local", { variants: { tone: { wrappedA: "a", wrappedB: "b" } } });
                type Props = WithExtra<VariantProps<typeof styles>>;
                return (p: Props) => <div />;
            }
            "#,
        ),
        (
            "Field.tsx",
            "import { makeField, makeWrappedVariant } from './factory';\nexport const Field = makeField();\nexport const Wrapped = makeWrappedVariant();\n",
        ),
    ]);
    let props = prop_types(&output, "Field");
    assert_eq!(props["tone"], "\"localA\" | \"localB\" | null");
    assert_eq!(props["size"], "{ value: \"sm\" | \"lg\" }");
    assert_eq!(props["localSize"], "{ inner: \"sm\" | \"lg\" }");
    assert_eq!(props["member"], "{ value: Tone.Ok }");
    assert_eq!(props["unfolded"], "{ value: Tone }");
    for ty in props.values() {
        assert!(!ty.contains('@'), "internal scope suffix leaked into prop type: {ty}");
    }
    let wrapped = prop_types(&output, "Wrapped");
    assert_eq!(wrapped["tone"], "\"wrappedA\" | \"wrappedB\" | null");
    assert_eq!(wrapped["extra"], "boolean");
    let warnings = severe(&output);
    assert_eq!(warnings.len(), 1, "expected only one warning for unfolded Tone, got: {warnings:?}");
    assert!(warnings[0].contains("'Tone'") && !warnings[0].contains('@'), "unexpected warning: {warnings:?}");
}

#[test]
fn component_props_typeof_resolves_target_at_module_scope_even_when_caller_declares_local_props() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            type Props = { buttonOnly: string };
            export function Button(_p: Props) { return <button />; }
            type PropsOf<T> = React.ComponentProps<T>;
            export function makeDirect() {
                type Props = React.ComponentProps<typeof Button> & { extra: number };
                return (_p: Props) => <div />;
            }
            export function makeIndirect() {
                type Props = PropsOf<typeof Button> & { flag: boolean };
                return (_p: Props) => <div />;
            }
            "#,
        ),
        (
            "Field.tsx",
            "import { makeDirect, makeIndirect } from './factory';\nexport const Direct = makeDirect();\nexport const Indirect = makeIndirect();\n",
        ),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(
        prop_types(&output, "Direct"),
        BTreeMap::from([("buttonOnly".into(), "string".into()), ("extra".into(), "number".into())])
    );
    assert_eq!(
        prop_types(&output, "Indirect"),
        BTreeMap::from([("buttonOnly".into(), "string".into()), ("flag".into(), "boolean".into())])
    );
}

#[test]
fn indexed_access_distributive_conditionals_extract_and_chained_factories_preserve_local_scope() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            declare function cva(base: string, config: unknown): unknown;
            type Box<T> = { value: T };
            type Row = "mod-row";
            type Tag = "mod-tag";
            const SIZES = ["mod-sm", "mod-lg"] as const;
            const styles = cva("mod", { variants: { tone: { modTone: "a" } } });
            type DropNull<T> = T extends null ? never : T;

            type LocalProps<U> = { forwarded: "from-module"; shadow: U };
            export function inner<P>(): React.FC<P> {
                return (_p: P) => <div />;
            }
            export function outer<T>() {
                type LocalProps<U> = { forwarded: U };
                const Comp = inner<LocalProps<T>>();
                return Comp;
            }
            export function makeIndexedAndConditional() {
                type Row = "local-row";
                type Tag = "local-tag";
                type LocalBox<T = Row> = { value: T };
                type LocalUnion = Row | null;
                interface LocalIface { tone: Tag }
                const SIZES = ["sm", "lg"] as const;
                const styles = cva("local", { variants: { tone: { localA: "a", localB: "b" } } });
                type Props = {
                    variantTone: VariantProps<typeof styles>["tone"];
                    ifaceTone: LocalIface["tone"];
                    boxRow: Box<Row>["value"];
                    localBoxRow: LocalBox<Row>["value"];
                    localBoxDefault: LocalBox["value"];
                    inlineTag: { tag: Tag }["tag"];
                    dropped: DropNull<Row | null>;
                    droppedAlias: DropNull<LocalUnion>;
                    droppedConst: DropNull<(typeof SIZES)[number] | null>;
                };
                return (_p: Props) => <div />;
            }
            export function makeExtracted() {
                type Tag = "extracted-local";
                type Props = Extract<{ kind: "a"; tag: Tag } | { kind: "b"; other: number }, { kind?: "a" }>;
                return (_p: Props) => <div />;
            }
            "#,
        ),
        (
            "Field.tsx",
            "import { outer, makeIndexedAndConditional, makeExtracted } from './factory';\nexport const Chained = outer<\"from-outer\">();\nexport const Indexed = makeIndexedAndConditional();\nexport const Extracted = makeExtracted();\n",
        ),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(prop_types(&output, "Chained"), BTreeMap::from([("forwarded".into(), "\"from-outer\"".into())]));
    assert_eq!(
        prop_types(&output, "Indexed"),
        BTreeMap::from([
            ("boxRow".into(), "\"local-row\"".into()),
            ("dropped".into(), "\"local-row\"".into()),
            ("droppedAlias".into(), "\"local-row\"".into()),
            ("droppedConst".into(), "\"sm\" | \"lg\"".into()),
            ("ifaceTone".into(), "\"local-tag\"".into()),
            ("inlineTag".into(), "\"local-tag\"".into()),
            ("localBoxDefault".into(), "\"local-row\"".into()),
            ("localBoxRow".into(), "\"local-row\"".into()),
            ("variantTone".into(), "\"localA\" | \"localB\" | null".into()),
        ])
    );
    assert_eq!(
        prop_types(&output, "Extracted"),
        BTreeMap::from([("kind".into(), "\"a\"".into()), ("tag".into(), "\"extracted-local\"".into())])
    );
}

#[test]
fn chained_indexed_access_extract_aliases_and_identity_factories_keep_declaring_scope() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            type Tag = "mod-tag";
            type Inner = { val: "mod-val" };
            type Outer = { inner: Inner };
            type ModuleItems = { kind: "a"; tag: Tag } | { kind: "b"; other: number };
            type Items = { kind: "a"; tag: "mod-items" } | { kind: "b" };
            type OptionProps = { option: "mod-option" };
            declare const Option: React.FC<OptionProps>;

            export function identity<T>(): T {
                type Tag = "callee-tag";
                return (() => <div />) as unknown as T;
            }
            export function wrapOption<T = never>() {
                type OptionProps = { option: "factory-shadow" };
                return Option as typeof Option;
            }
            export function makeChainedIndex() {
                type Inner = { val: "local-val" };
                type Outer = { inner: Inner };
                type Box<T> = { inner: { val: T } };
                type Row = "local-row";
                type Props = {
                    chained: Outer["inner"]["val"];
                    genericChained: Box<Row>["inner"]["val"];
                };
                return (_p: Props) => <div />;
            }
            export function makeExtractFromModuleAlias() {
                type Tag = "local-shadow";
                type Props = Extract<ModuleItems, { kind?: "a" }>;
                return (_p: Props) => <div />;
            }
            export function makeExtractFromLocalAlias() {
                type Tag = "local-items-tag";
                type Items = { kind: "a"; tag: Tag } | { kind: "b" };
                type Props = Extract<Items, { kind?: "a" }>;
                return (_p: Props) => <div />;
            }
            "#,
        ),
        (
            "Field.tsx",
            r#"
            import {
                identity,
                wrapOption,
                makeChainedIndex,
                makeExtractFromModuleAlias,
                makeExtractFromLocalAlias,
            } from "./factory";
            type Tag = "caller-tag";
            export const Ident = identity<React.FC<{ tag: Tag }>>();
            export const WrappedOption = wrapOption();
            export const ChainedIndex = makeChainedIndex();
            export const ExtractModule = makeExtractFromModuleAlias();
            export const ExtractLocal = makeExtractFromLocalAlias();
            "#,
        ),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(prop_types(&output, "Ident"), BTreeMap::from([("tag".into(), "\"caller-tag\"".into())]));
    assert_eq!(prop_types(&output, "WrappedOption"), BTreeMap::from([("option".into(), "\"mod-option\"".into())]));
    assert_eq!(
        prop_types(&output, "ChainedIndex"),
        BTreeMap::from([("chained".into(), "\"local-val\"".into()), ("genericChained".into(), "\"local-row\"".into())])
    );
    assert_eq!(
        prop_types(&output, "ExtractModule"),
        BTreeMap::from([("kind".into(), "\"a\"".into()), ("tag".into(), "\"mod-tag\"".into())])
    );
    assert_eq!(
        prop_types(&output, "ExtractLocal"),
        BTreeMap::from([("kind".into(), "\"a\"".into()), ("tag".into(), "\"local-items-tag\"".into())])
    );
}

#[test]
fn module_intersection_alias_indexed_from_local_scope_keeps_module_scope() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            type Tag = "mod-tag";
            type ModInter = { a: Tag } & { b: number };
            export function makeField() {
                type Tag = "local-shadow";
                type LocalOuter = { inner: ModInter };
                type Props = {
                    direct: ModInter["a"];
                    nested: LocalOuter["inner"]["a"];
                };
                return (_p: Props) => <div />;
            }
            "#,
        ),
        ("Field.tsx", "import { makeField } from './factory';\nexport const Field = makeField();\n"),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(
        prop_types(&output, "Field"),
        BTreeMap::from([("direct".into(), "\"mod-tag\"".into()), ("nested".into(), "\"mod-tag\"".into())])
    );
}

#[test]
fn const_array_spreads_mapped_typeof_const_values_and_local_over_import_shadowing_respect_declaring_scope() {
    let output = run(&[
        (
            "shared.ts",
            r#"
            export type Shared = "from-import";
            const B = ["other-b"] as const;
            export const EXT = [...B, "ext"] as const;
            "#,
        ),
        (
            "factory.tsx",
            r#"
            import { EXT, type Shared } from "./shared";
            const B = ["mod-b"] as const;
            const A = [...B, "a"] as const;
            const SIZES = ["mod-sm"] as const;
            const LABEL = "mod-label";
            const ICONS = { modIcon: 1 };
            {
                const LABEL = "block-label";
                const ICONS = { blockIcon: 1 };
            }
            type ModTag = "mod-tag";
            type Choose<T> = T extends "a" ? ModTag : never;

            export function ModuleField(_p: { label: typeof LABEL; icon: keyof typeof ICONS; shared: Shared }) {
                return <div />;
            }
            export function makeLocal() {
                const B = ["local-b"] as const;
                const C = [...B, "c"] as const;
                const D = [...A, "d"] as const;
                const SIZES = ["sm", "lg"] as const;
                const LABEL = "local-label";
                const ICONS = { localIcon: 1 };
                type Shared = "from-local";
                type ModTag = "local-shadow";
                type Props = {
                    fromModuleA: (typeof A)[number];
                    fromLocalC: (typeof C)[number];
                    fromChainedD: (typeof D)[number];
                    fromOtherFile: (typeof EXT)[number];
                    label: typeof LABEL;
                    icon: keyof typeof ICONS;
                    shared: Shared;
                    chosen: Choose<"a">;
                };
                return (_p: Props) => <div />;
            }
            export function makeMapped() {
                const SIZES = ["sm", "lg"] as const;
                type Props = { [K in (typeof SIZES)[number]]: boolean };
                return (_p: Props) => <div />;
            }
            "#,
        ),
        (
            "Field.tsx",
            "import { makeLocal, makeMapped } from './factory';\nexport const Local = makeLocal();\nexport const Mapped = makeMapped();\n",
        ),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(
        prop_types(&output, "ModuleField"),
        BTreeMap::from([
            ("icon".into(), "\"modIcon\"".into()),
            ("label".into(), "\"mod-label\"".into()),
            ("shared".into(), "\"from-import\"".into()),
        ])
    );
    assert_eq!(
        prop_types(&output, "Local"),
        BTreeMap::from([
            ("chosen".into(), "\"mod-tag\"".into()),
            ("fromChainedD".into(), "\"mod-b\" | \"a\" | \"d\"".into()),
            ("fromLocalC".into(), "\"local-b\" | \"c\"".into()),
            ("fromModuleA".into(), "\"mod-b\" | \"a\"".into()),
            ("fromOtherFile".into(), "\"other-b\" | \"ext\"".into()),
            ("icon".into(), "\"localIcon\"".into()),
            ("label".into(), "\"local-label\"".into()),
            ("shared".into(), "\"from-local\"".into()),
        ])
    );
    assert_eq!(
        prop_types(&output, "Mapped"),
        BTreeMap::from([("lg".into(), "boolean".into()), ("sm".into(), "boolean".into())])
    );
}

#[test]
fn local_declarations_shadow_imports_in_generic_intersections_templates_and_never_leak_to_module_evaluator() {
    let output = run(&[
        (
            "shared.ts",
            r#"
            export type Box<T> = { imported: T };
            export type Tag = "imported-tag";
            "#,
        ),
        (
            "factory.tsx",
            r#"
            import type { Box, Tag } from "./shared";
            export function makeField() {
                type Box<T> = { local: T };
                type Tag = "local-tag";
                interface OnlyLocal { secret: string }
                type Props = Box<string> & {
                    tpl: `${Tag}-x`;
                    localIdx: OnlyLocal["secret"];
                };
                return (_p: Props) => <div />;
            }
            export function ModuleLeakCheck(_p: { leaked: OnlyLocal["secret"] }) {
                return <div />;
            }
            "#,
        ),
        ("Field.tsx", "import { makeField } from './factory';\nexport const Field = makeField();\n"),
    ]);
    assert_eq!(
        prop_types(&output, "Field"),
        BTreeMap::from([
            ("local".into(), "string".into()),
            ("localIdx".into(), "string".into()),
            ("tpl".into(), "\"local-tag-x\"".into()),
        ])
    );
    // ModuleLeakCheck must NOT resolve `OnlyLocal` from inside `makeField()` via `lookup_interface_including_ambient`.
    let leak_prop = &prop_types(&output, "ModuleLeakCheck")["leaked"];
    assert_ne!(leak_prop, "string", "sole local interface leaked into module-scope indexed access");
}
