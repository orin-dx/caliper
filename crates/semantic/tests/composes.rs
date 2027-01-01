#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::print_stderr)]
//! The `@types/react` types a component's props are made of (`composes`), where the props type is an instantiation of a
//! generic interface (ADR 0026 S7a). The checker states the bases of the declaration of an interface and not of
//! `Props<string>`, a reference to it, so they are read from the generic type it instantiates. The `composes` fixture,
//! asked of the built-in checker:
//!
//! - `Direct`: `DivProps<string>` extends `HTMLAttributes<HTMLDivElement>`;
//! - `Chained`: `Chain<number>` extends `ButtonBase<T>`, which extends `HTMLAttributes<HTMLButtonElement>`, and
//!   `RefAttributes`, named after it;
//! - `Bare`: `Own<string>` extends a generic interface of the project that extends no React type, and has none;
//! - `Mixed`: `DivProps<boolean>` as a member of an intersection;
//! - `Plainly`: a plain interface that extends `HTMLAttributes<HTMLSpanElement>`, as before.

use std::collections::BTreeMap;
use std::time::Duration;

use caliper_docgen_core::pipeline::{PipelineOptions, extract};
use caliper_docgen_core::types::CollapseContext;
use caliper_docgen_core::types::semantic::{SemanticOutcome, merge_semantic};
use caliper_docgen_semantic::{SemanticRequest, resolve, targets_collapsing, targets_of};
use camino::Utf8PathBuf;

mod support;
use support::copy_fixture;

fn composed() -> (SemanticOutcome, caliper_docgen_core::types::ExtractionOutput) {
    let dir = tempfile::Builder::new().prefix("Composes").tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    copy_fixture(&Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/composes"), &root);
    let output = extract(&PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() });
    let mut request = SemanticRequest::new(root.clone(), targets_of(&output));
    request.request_timeout = Duration::from_secs(60);
    let outcome = resolve(request);
    assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
    assert!(outcome.fallbacks.is_empty(), "{:?}", outcome.fallbacks);
    (outcome, output)
}

fn names(list: &[&str]) -> Option<Vec<String>> {
    Some(list.iter().map(ToString::to_string).collect())
}

#[test]
fn an_instantiated_generic_interface_composes_what_its_generic_type_extends() {
    let (outcome, mut output) = composed();

    let answered: BTreeMap<&str, &Option<Vec<String>>> =
        outcome.components.iter().map(|component| (component.key.as_str(), &component.composes)).collect();
    assert_eq!(
        answered,
        BTreeMap::from([
            ("Bare", &names(&[])),
            ("Chained", &names(&["HTMLAttributes", "RefAttributes"])),
            ("Direct", &names(&["HTMLAttributes"])),
            ("Mixed", &names(&["HTMLAttributes"])),
            ("Nested", &names(&[])),
            ("Omitting", &names(&["HTMLAttributes"])),
            ("OmittingOne", &names(&["HTMLAttributes"])),
            ("Picking", &names(&["HTMLAttributes"])),
            ("Plainly", &names(&["HTMLAttributes"])),
            ("Reffed", &names(&["HTMLAttributes"])),
            ("Selected", &names(&[])),
            ("Selecting", &names(&[])),
            ("Twice", &names(&["HTMLAttributes"])),
            ("Unreffed", &names(&["HTMLAttributes"])),
        ])
    );

    merge_semantic(&mut output, outcome);
    let merged: BTreeMap<&str, &[String]> =
        output.components.iter().map(|(key, entry)| (key.as_str(), entry.composes.as_slice())).collect();
    assert_eq!(
        merged,
        BTreeMap::from([
            ("Bare", &[][..]),
            ("Chained", &["HTMLAttributes".to_string(), "RefAttributes".to_string()][..]),
            ("Direct", &["HTMLAttributes".to_string()][..]),
            ("Mixed", &["HTMLAttributes".to_string()][..]),
            ("Nested", &[][..]),
            ("Omitting", &["HTMLAttributes".to_string()][..]),
            ("OmittingOne", &["HTMLAttributes".to_string()][..]),
            ("Picking", &["HTMLAttributes".to_string()][..]),
            ("Plainly", &["HTMLAttributes".to_string()][..]),
            ("Reffed", &["HTMLAttributes".to_string()][..]),
            ("Selected", &[][..]),
            ("Selecting", &[][..]),
            ("Twice", &["HTMLAttributes".to_string()][..]),
            ("Unreffed", &["HTMLAttributes".to_string()][..]),
        ])
    );
}

#[test]
fn a_run_that_loads_no_dependency_gets_the_react_layers_of_the_props_type_from_the_checker() {
    let dir = tempfile::Builder::new().prefix("ReactLayers").tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    copy_fixture(&Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/composes"), &root);
    let output = extract(&PipelineOptions { src_dirs: vec![root.clone()], ..PipelineOptions::default() });
    let run = |generated_keys: bool| {
        let cx = CollapseContext { generated_keys, ..CollapseContext::of(&PipelineOptions::default()) };
        let mut request = SemanticRequest::new(root.clone(), targets_collapsing(&output, cx));
        request.request_timeout = Duration::from_secs(60);
        resolve(request)
    };
    let react = |outcome: &SemanticOutcome, key: &str| {
        outcome.components.iter().find(|component| component.key == key).unwrap().react.clone()
    };

    let thin = run(true);
    let direct = react(&thin, "Direct");
    let layers: Vec<_> =
        direct.layers.iter().map(|l| (l.type_name.as_str(), l.html_element.as_str(), &l.omitted)).collect();
    assert_eq!(layers, vec![("HTMLAttributes", "div", &Vec::<String>::new())]);
    assert!(!direct.layers[0].without_ref);
    assert!(direct.layers[0].file_name.ends_with("/@types/react/index.d.ts"), "{}", direct.layers[0].file_name);
    assert!(direct.names.iter().all(|name| name != "value"), "a prop the project declares is no React name");

    // An `Omit` on the way to the element's attributes names the keys it removes, and the attributes it keeps are the rest.
    let omitting = react(&thin, "Omitting");
    assert_eq!(omitting.layers.len(), 1);
    let mut omitted = omitting.layers[0].omitted.clone();
    omitted.sort();
    assert_eq!(omitted, vec!["id".to_string(), "title".to_string()]);
    assert_eq!(omitting.names.len() + 2, direct.names.len());
    assert!(omitting.names.iter().all(|name| name != "id" && name != "title"));

    // A single key (not a union) is one omitted key.
    assert_eq!(react(&thin, "OmittingOne").layers[0].omitted, vec!["id".to_string()]);

    // `PropsWithoutRef` (what `ComponentPropsWithoutRef` is) removes `ref`: the layer says so and names no omitted key.
    let layer = |key: &str| {
        let facts = react(&thin, key);
        assert_eq!(facts.layers.len(), 1, "{key}");
        let layer = &facts.layers[0];
        (layer.type_name.clone(), layer.html_element.clone(), layer.omitted.clone(), layer.without_ref)
    };
    assert_eq!(layer("Unreffed"), ("HTMLAttributes".to_string(), "div".to_string(), Vec::new(), true));
    assert_eq!(layer("Reffed"), ("HTMLAttributes".to_string(), "div".to_string(), Vec::new(), false));

    // An element the props type names twice is one layer, the first path's (its keys are the ones removed on that path).
    let twice = react(&thin, "Twice");
    assert_eq!(twice.layers.len(), 1);
    assert_eq!(twice.layers[0].html_element, "div");

    // A `Pick` selects members: the element's layer is not the props type's, and the name is the one picked.
    let picking = react(&thin, "Picking");
    assert_eq!((picking.layers.len(), picking.names), (0, vec!["id".to_string()]));

    // A run that loads dependencies lays out the layers from the structural answer and asks the checker for none.
    let loaded = run(false);
    assert!(loaded.components.iter().all(|component| component.react == Default::default()));
}

#[test]
fn the_keys_omitted_on_the_way_to_a_source_the_props_type_reaches_whole_are_the_answers_for_that_source() {
    let (outcome, _) = composed();
    let omits = |key: &str| {
        let component = outcome.components.iter().find(|component| component.key == key).unwrap();
        component.omits.iter().map(|omits| (omits.source.name.clone(), omits.keys.clone())).collect::<Vec<_>>()
    };

    // The inner `Omit` removes `b`, the outer `a` and `c`: the structural resolver records the inner one's keys first.
    // The order of one union's keys is the checker's (ids in the order its literals were made), so the pair is compared
    // as a set.
    let nested = omits("Nested");
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].0, "Styles");
    assert_eq!(nested[0].1[0], "b");
    let mut outer = nested[0].1[1..].to_vec();
    outer.sort();
    assert_eq!(outer, vec!["a".to_string(), "c".to_string()]);

    // An `Omit` over a `Pick` does not reach the interface whole: no layer is added for it, so no keys are recorded.
    assert_eq!(omits("Selected"), Vec::<(String, Vec<String>)>::new());
    // An interface reached whole on one path and selected from on another is not whole, so it records no keys (its
    // `Omit` on the first path does not outlive it), whatever else the same file declares that is reached whole.
    let selecting = outcome.components.iter().find(|component| component.key == "Selecting").unwrap();
    assert_eq!(selecting.whole.iter().map(|source| source.name.as_str()).collect::<Vec<_>>(), ["Other"]);
    assert_eq!(omits("Selecting"), Vec::<(String, Vec<String>)>::new());
    // No `Omit` on the way, or one over element attributes (a React layer's, in `ReactFacts`), records none.
    assert_eq!(omits("Direct"), Vec::<(String, Vec<String>)>::new());
    assert_eq!(omits("Omitting"), Vec::<(String, Vec<String>)>::new());
}
