#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Sibling-path parity between an eager and a lazy `WatchSession`: what is not a component's answer (run-wide
//! diagnostics, enums) and which component `component_in` names.

use caliper_docgen_core::pipeline::{HtmlAttributeMode, PipelineOptions, WatchSession, extract};
use camino::Utf8PathBuf;
use tempfile::TempDir;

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

fn options(project: &Project, load_dependencies: bool) -> PipelineOptions {
    PipelineOptions {
        src_dirs: vec![project.root.join("src")],
        cache_dir: Some(project.root.join(".cache")),
        html_attributes: HtmlAttributeMode::None,
        load_dependencies,
        ..Default::default()
    }
}

/// A file that declares a name twice publishes the first under the bare name and the rest under `Name (file)`. Asked
/// for by file and name, both modes answer the first, as a batch run publishes it under the bare name.
#[test]
fn component_in_picks_the_first_of_a_name_declared_twice_in_one_file() {
    let project = project(&[(
        "src/Dup.tsx",
        "export function Dup(props: { a: string }) { return <div />; }\nexport function Dup(props: { b: string }) { return <div />; }\n",
    )]);
    let file = project.root.join("src/Dup.tsx");
    for lazy in [false, true] {
        let session = match lazy {
            true => WatchSession::lazy(options(&project, false)),
            false => WatchSession::new(options(&project, false)),
        };
        drop(session.initialize());
        let answer = session.component_in(&file, "Dup").expect("Dup is declared in the file");
        assert_eq!(answer.key, "Dup", "lazy: {lazy}");
        assert_eq!(answer.entry.props.keys().collect::<Vec<_>>(), ["a"], "lazy: {lazy}");
        assert_eq!(Some(answer), session.component("Dup"), "lazy: {lazy}");
    }
}

/// A lazy session reports what a batch run reports besides components: the diagnostics of files that failed to parse,
/// and the public enums, at start and after each edit.
#[test]
fn a_lazy_session_reports_run_wide_diagnostics_and_enums_as_an_eager_one_does() {
    let project = project(&[
        ("src/Button.tsx", "export function Button(props: { label: string }) { return null; }\n"),
        ("src/Color.tsx", "export enum Color { Red = 'red' }\n"),
        ("src/Broken.tsx", "export const = ;\n"),
    ]);
    let options = options(&project, false);
    let cold = extract(&options);
    assert_eq!(cold.diagnostics.len(), 1, "the project has one parse error: {:?}", cold.diagnostics);
    assert_eq!(cold.enums.keys().collect::<Vec<_>>(), ["Color"]);

    let eager = WatchSession::new(options.clone());
    let lazy = WatchSession::lazy(options);
    drop(eager.initialize());
    drop(lazy.initialize());
    assert_eq!(lazy.snapshot().diagnostics, cold.diagnostics);
    assert_eq!(lazy.snapshot().enums, cold.enums);

    let edits = [
        ("src/Broken.tsx", "export const Fixed = 1;\n"),
        ("src/Color.tsx", "export enum Color { Red = 'red', Blue = 'blue' }\n"),
        ("src/Color.tsx", "export const Color = 1;\n"),
        ("src/Broken.tsx", "export const = ;\n"),
    ];
    for (name, source) in edits {
        let file = project.root.join(name);
        std::fs::write(&file, source).unwrap();
        let (eager_update, lazy_update) = (eager.update_file(&file), lazy.update_file(&file));
        assert_eq!(lazy_update.diagnostics, eager_update.diagnostics, "{name}: {source}");
        assert_eq!(lazy_update.removed_diagnostics, eager_update.removed_diagnostics, "{name}: {source}");
        assert_eq!(lazy_update.updated_enums, eager_update.updated_enums, "{name}: {source}");
        assert_eq!(lazy_update.removed_enums, eager_update.removed_enums, "{name}: {source}");
        assert_eq!(lazy.snapshot().diagnostics, eager.snapshot().diagnostics, "{name}: {source}");
        assert_eq!(lazy.snapshot().enums, eager.snapshot().enums, "{name}: {source}");
    }

    // Several edits found at once by `ensure_fresh` report as the one-by-one updates did.
    std::fs::write(project.root.join("src/Broken.tsx"), "export const Fixed = 1;\n").unwrap();
    std::fs::write(project.root.join("src/Color.tsx"), "export enum Color { Green = 'green' }\n").unwrap();
    let (eager_update, lazy_update) = (eager.ensure_fresh(), lazy.ensure_fresh());
    assert_eq!(lazy_update.updated_enums.keys().collect::<Vec<_>>(), ["Color"]);
    assert_eq!(lazy_update.diagnostics, eager_update.diagnostics);
    assert_eq!(lazy_update.removed_diagnostics, eager_update.removed_diagnostics);
    assert_eq!(lazy_update.updated_enums, eager_update.updated_enums);
    assert_eq!(lazy_update.removed_enums, eager_update.removed_enums);
}
