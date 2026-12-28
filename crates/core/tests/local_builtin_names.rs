#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! A type declared in a function body binds its name there, even when React or TypeScript declare a type of the same
//! name. Block and `switch` case scopes are covered by the resolver's `name_binding` unit tests: a component declared in
//! one does not read that scope's types yet.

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

#[test]
fn function_local_types_named_like_react_and_typescript_types_resolve_as_the_local_declaration() {
    let output = run(&[
        (
            "factory.tsx",
            r#"
            export function inFunction() {
                type Ref = { fromFunction: string };
                interface CSSProperties { colorFunction: string }
                type Partial<T> = { keptFunction: T };
                interface Props extends CSSProperties { handle: Ref; part: Partial<number> }
                return (p: Props) => <div />;
            }
            export function asProps() {
                type Partial<T> = { keptProps: T };
                return (p: Partial<boolean>) => <div />;
            }
            "#,
        ),
        (
            "use.tsx",
            "import { inFunction, asProps } from './factory';\n\
             export const InFunction = inFunction();\n\
             export const AsProps = asProps();\n",
        ),
    ]);
    assert_eq!(severe(&output), Vec::<String>::new());
    assert_eq!(
        prop_types(&output, "InFunction"),
        BTreeMap::from([
            ("colorFunction".to_owned(), "string".to_owned()),
            ("handle".to_owned(), "{ fromFunction: string }".to_owned()),
            ("part".to_owned(), "{ keptFunction: number }".to_owned()),
        ])
    );
    assert_eq!(prop_types(&output, "AsProps"), BTreeMap::from([("keptProps".to_owned(), "boolean".to_owned())]));
}
