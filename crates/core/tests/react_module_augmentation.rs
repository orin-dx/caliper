#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `declare module "react" { interface HTMLAttributes<T> { tw?: string } }` merges into React's own interface, so the
//! attribute reaches every HTML-based component when a project file augments it. `curated` and `none` treat it as any other attribute.

use std::collections::BTreeSet;

use caliper_docgen_core::pipeline::{
    CollapseInheritedProps, HtmlAttributeMode, PipelineOptions, WatchSession, extract,
};
use caliper_docgen_core::types::ExtractionOutput;
use camino::Utf8PathBuf;
use tempfile::TempDir;

const COMPONENT: &str = r#"
import * as React from 'react';
export const Box = (props: React.ComponentProps<'div'> & { own?: boolean }) => <div />;
export const Plain = (props: React.HTMLAttributes<HTMLDivElement>) => <div />;
"#;

const AUGMENTATION: &str = r#"
import type {} from 'react';
declare module 'react' {
    interface HTMLAttributes<T> {
        /** Tailwind classes. */
        tw?: string;
        'data-weight'?: number;
    }
}
"#;

/// A package whose declaring file also augments React, the way a bundled types file does.
struct Project {
    _tmp: TempDir,
    root: Utf8PathBuf,
}

fn project(files: &[(&str, &str)]) -> Project {
    let tmp = TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
    for (name, source) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    Project { _tmp: tmp, root }
}

fn options(project: &Project, mode: HtmlAttributeMode) -> PipelineOptions {
    PipelineOptions {
        src_dirs: vec![project.root.join("src")],
        cache_dir: Some(project.root.join(".cache")),
        html_attributes: mode,
        // The expanded view (ADR 0028 relevance 'all'): every resolved prop is a row.
        collapse_inherited_props: CollapseInheritedProps::None,
        ..Default::default()
    }
}

fn listed(output: &ExtractionOutput, component: &str) -> BTreeSet<String> {
    let entry = output.components.get(component).unwrap_or_else(|| panic!("no component {component}"));
    entry.props.keys().chain(entry.notable_inherited.keys()).cloned().collect()
}

fn added(project: &Project, bare: &Project, mode: HtmlAttributeMode, component: &str) -> BTreeSet<String> {
    let with = listed(&extract(&options(project, mode)), component);
    let without = listed(&extract(&options(bare, mode)), component);
    with.difference(&without).cloned().collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn local() -> (Project, Project) {
    let with = project(&[("src/Components.tsx", COMPONENT), ("src/augment.d.ts", AUGMENTATION)]);
    let bare = project(&[("src/Components.tsx", COMPONENT)]);
    (with, bare)
}

#[test]
fn a_project_augmentation_adds_its_members_in_full_mode_to_every_html_component() {
    let (with, bare) = local();
    for component in ["Box", "Plain"] {
        assert_eq!(added(&with, &bare, HtmlAttributeMode::Full, component), set(&["tw", "data-weight"]), "{component}");
    }
}

#[test]
fn the_augmented_member_is_typed_and_attributed_as_the_augmenting_declaration() {
    let (with, _bare) = local();
    let output = extract(&options(&with, HtmlAttributeMode::Full));
    let tw = &output.components["Box"].props["tw"];
    assert_eq!(serde_json::to_value(&tw.prop_type).unwrap(), serde_json::json!({ "kind": "string" }));
    assert_eq!(tw.description, "Tailwind classes.");
    let parent = tw.parent.as_ref().expect("a parent");
    assert_eq!(parent.name, "HTMLAttributes");
    assert!(parent.file_name.ends_with("src/augment.d.ts"), "{}", parent.file_name);
    assert!(!tw.required);
}

#[test]
fn curated_and_none_treat_an_augmented_member_as_any_other_attribute() {
    let (with, bare) = local();
    // Not in the curated table, so left out as every other uncurated attribute is.
    assert_eq!(added(&with, &bare, HtmlAttributeMode::Curated, "Box"), set(&[]));
    assert_eq!(added(&with, &bare, HtmlAttributeMode::None, "Box"), set(&[]));
    assert_eq!(listed(&extract(&options(&with, HtmlAttributeMode::None)), "Box"), set(&["own"]));
}

#[test]
fn without_the_augmenting_file_nothing_is_added() {
    let (_with, bare) = local();
    let names = listed(&extract(&options(&bare, HtmlAttributeMode::Full)), "Box");
    assert!(!names.contains("tw") && !names.contains("data-weight"));
    assert!(names.contains("className") && names.contains("own"));
}

#[test]
fn an_augmentation_of_another_module_is_not_react() {
    let other = project(&[
        ("src/Components.tsx", COMPONENT),
        (
            "src/augment.d.ts",
            "import type {} from 'react';\ndeclare module 'other' { interface HTMLAttributes<T> { tw?: string } }\n",
        ),
    ]);
    let names = listed(&extract(&options(&other, HtmlAttributeMode::Full)), "Box");
    assert!(!names.contains("tw"));
}

#[test]
fn a_lazy_session_answers_an_augmented_component_as_a_batch_run_does() {
    let (local_project, _bare) = local();
    let options = options(&local_project, HtmlAttributeMode::Full);
    let batch = extract(&options);
    assert!(batch.components["Box"].props.contains_key("tw"));
    let session = WatchSession::lazy(options);
    drop(session.initialize());
    let answer = session.component("Box").expect("an answer");
    assert_eq!(answer.entry, batch.components["Box"]);
}
