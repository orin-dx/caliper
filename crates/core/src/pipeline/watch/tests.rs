use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, SystemTime};

use camino::Utf8PathBuf;

use super::WatchSession;
use crate::pipeline::PipelineOptions;

// Points at a real, empty directory rather than an empty `src_dirs` list —
// the latter is now its own error case (see
// pipeline::tests::test_extract_empty_src_dirs_produces_diagnostic), distinct
// from "a configured directory that happens to contain no files".
fn empty_options() -> PipelineOptions {
    let dir = tempfile::TempDir::new().unwrap().keep();
    crate::pipeline::tests::install_stub_typescript(&dir);
    PipelineOptions { src_dirs: vec![Utf8PathBuf::from_path_buf(dir).unwrap()], ..Default::default() }
}

#[test]
fn initialize_in_full_mode_does_not_emit_components_declared_in_merged_react_types() {
    let tmp = tempfile::TempDir::new_in(camino::Utf8Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    std::fs::write(
        tmp.path().join("Button.tsx"),
        r#"
import * as React from "react";
export function Button(props: { variant?: "primary" | "secondary" } & React.ButtonHTMLAttributes<HTMLButtonElement>) {
  return null;
}
"#,
    )
    .unwrap();
    let options = PipelineOptions {
        src_dirs: vec![Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap()],
        cache_dir: Some(Utf8PathBuf::from_path_buf(tmp.path().join("cache")).unwrap()),
        html_attributes: crate::pipeline::HtmlAttributeMode::Full,
        ..Default::default()
    };

    let session = WatchSession::new(options);
    let initial = session.initialize();

    let names: Vec<&str> = initial.components.keys().map(String::as_str).collect();
    assert_eq!(names, vec!["Button"]);
    let snapshot_names: Vec<String> = session.snapshot().components.keys().cloned().collect();
    assert_eq!(snapshot_names, vec!["Button".to_owned()]);
}

#[test]
fn initialize_is_idempotent() {
    let session = WatchSession::new(empty_options());
    let first = session.initialize();
    let second = session.initialize();
    assert_eq!(first.components.len(), second.components.len());
    assert_eq!(first.enums.len(), second.enums.len());
}

#[test]
fn concurrent_initialize_no_double_init() {
    // Barrier ensures all 8 threads reach initialize() simultaneously,
    // maximising the race window for the Mutex<bool> guard.
    let session = Arc::new(WatchSession::new(empty_options()));
    let barrier = Arc::new(Barrier::new(8));

    let handles: Vec<_> = (0..8)
        .map(|_| {
            let s = Arc::clone(&session);
            let b = Arc::clone(&barrier);
            thread::spawn(move || {
                b.wait();
                s.initialize()
            })
        })
        .collect();

    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let expected = results[0].components.len();
    assert!(results.iter().all(|r| r.components.len() == expected));
}

#[test]
fn initialize_recovers_from_a_poisoned_lock_instead_of_panicking() {
    let session = WatchSession::new(empty_options());

    // Poison the writer lock the way an uncontained panic during a revision build would.
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = session.writer.lock().unwrap();
        panic!("simulated panic while holding the writer lock");
    }));
    assert!(poisoned.is_err(), "the panic should have unwound past the lock guard");
    assert!(session.writer.is_poisoned(), "the lock should now be poisoned");

    // Must recover instead of propagating a second panic via .expect(...).
    let output = session.initialize();
    assert!(output.components.is_empty());
}

#[test]
fn snapshot_after_initialize_with_no_files_has_no_diagnostics() {
    let session = WatchSession::new(empty_options());
    let first = session.initialize();
    assert!(first.diagnostics.is_empty(), "no files to read means nothing to report");
    let snap = session.snapshot();
    assert!(snap.diagnostics.is_empty());
}

#[test]
fn snapshot_stats_components_extracted_reflects_the_real_component_count() {
    // Found while validating SPEC-CLI-001b's AC-5: snapshot() always
    // returned ExtractionStats::default(), so componentsExtracted read 0
    // no matter how many components a watch session actually had.
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    std::fs::write(dir.join("A.tsx").as_std_path(), "export function A(props: { x: string }) { return null; }\n")
        .expect("write A.tsx");
    std::fs::write(dir.join("B.tsx").as_std_path(), "export function B(props: { y: string }) { return null; }\n")
        .expect("write B.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    let snap = session.snapshot();
    assert_eq!(snap.components.len(), 2);
    assert_eq!(
        snap.stats.components_extracted, 2,
        "stats.components_extracted should match the real component count, got {:?}",
        snap.stats
    );
}

/// The session's snapshot must equal what a cold `extract()` of the same files returns. Stats carry timings, so they
/// are left out.
fn assert_matches_cold(session: &WatchSession) {
    let watched = session.snapshot();
    let cold = crate::pipeline::extract(&session.options);
    assert_eq!(watched.components, cold.components);
    assert_eq!(watched.enums, cold.enums);
    assert_eq!(watched.diagnostics, cold.diagnostics);
}

#[test]
fn a_path_outside_every_source_directory_changes_nothing() {
    let session = WatchSession::new(empty_options());
    let _ignored = session.initialize();

    let update = session.update_file(camino::Utf8Path::new("/nonexistent/does-not-exist.tsx"));
    assert!(update.updated_keys.is_empty() && update.removed_keys.is_empty() && update.diagnostics.is_empty());
    assert!(session.snapshot().diagnostics.is_empty());
}

#[test]
fn a_change_to_a_gitignored_file_changes_nothing() {
    let (tmp, widget, options) = widget_project("export function Widget() { return null; }\n");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git");
    std::fs::write(tmp.path().join(".gitignore"), "src/Generated.tsx\n").expect("write .gitignore");
    let session = WatchSession::new(options);
    let _ignored = session.initialize();
    // An unrelated path is ignored, so its answer carries the current revision.
    let revision = session.update_file(camino::Utf8Path::new("/nonexistent/x.tsx")).revision;

    let generated = widget.with_file_name("Generated.tsx");
    std::fs::write(&generated, "export function Generated() { return null; }\n").expect("write Generated.tsx");
    let update = session.update_file(&generated);

    assert_eq!(update.revision, revision, "a gitignored file is not a source file: {update:?}");

    // The same change to a file that is not ignored makes a new revision, so the check above could have failed.
    let kept = widget.with_file_name("Kept.tsx");
    std::fs::write(&kept, "export function Kept() { return null; }\n").expect("write Kept.tsx");
    assert!(session.update_file(&kept).revision > revision);
}

// Discovery reports the target of an unignored symlink even where the target is gitignored, and the watcher
// canonicalizes a changed path to that target: an edit through the alias must still reach the component.
#[cfg(unix)]
#[test]
fn an_edit_to_a_discovered_alias_of_a_gitignored_file_is_applied() {
    let (tmp, widget, options) = widget_project("export function Widget() { return null; }\n");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git");
    std::fs::write(tmp.path().join(".gitignore"), "src/Target.tsx\n").expect("write .gitignore");
    let target = widget.with_file_name("Target.tsx");
    std::fs::write(&target, "export function Target() { return null; }\n").expect("write Target.tsx");
    let alias = widget.with_file_name("Alias.tsx");
    std::os::unix::fs::symlink(&target, &alias).expect("symlink");
    let session = WatchSession::new(options);
    let _ignored = session.initialize();
    let revision = session.update_file(camino::Utf8Path::new("/nonexistent/x.tsx")).revision;

    std::fs::write(&target, "export function Target(props: { a: string }) { return null; }\n").expect("edit");
    let update = session.update_file(&alias);

    assert!(update.revision > revision, "{update:?}");
}

/// A src dir holding `Widget.tsx` and the options over it; the DTS cache lives beside it, outside the watched tree.
fn widget_project(source: &str) -> (tempfile::TempDir, Utf8PathBuf, PipelineOptions) {
    let tmp = tempfile::tempdir().expect("tempdir");
    crate::pipeline::tests::install_stub_typescript(tmp.path());
    let src = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8").join("src");
    std::fs::create_dir(&src).expect("create src");
    let widget = src.join("Widget.tsx");
    std::fs::write(&widget, source).expect("write Widget.tsx");
    let options = PipelineOptions {
        src_dirs: vec![src],
        cache_dir: Some(Utf8PathBuf::from_path_buf(tmp.path().join("cache")).expect("utf8")),
        ..Default::default()
    };
    (tmp, widget, options)
}

/// A project root with `tsconfig.json` (configured, without `paths`), and `src` holding a Button that imports its props
/// through the `@ui/*` alias.
fn aliased_project() -> (tempfile::TempDir, Utf8PathBuf, PipelineOptions) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
    std::fs::create_dir_all(root.join("src/ui")).expect("create src/ui");
    std::fs::write(root.join("tsconfig.json"), "{}").expect("write tsconfig");
    std::fs::write(root.join("src/ui/types.ts"), "export interface ButtonProps { label: string }\n")
        .expect("write types");
    std::fs::write(
        root.join("src/Button.tsx"),
        "import type { ButtonProps } from '@ui/types';\nexport function Button(props: ButtonProps) { return null; }\n",
    )
    .expect("write Button");
    let options = PipelineOptions {
        src_dirs: vec![root.join("src")],
        tsconfig_path: Some(root.join("tsconfig.json")),
        cache_dir: Some(root.join("cache")),
        ..Default::default()
    };
    (tmp, root, options)
}

#[test]
fn editing_the_tsconfig_rebuilds_the_session_and_reports_every_changed_component() {
    let (_tmp, root, options) = aliased_project();
    let session = WatchSession::new(options);
    let before = session.initialize();
    assert_eq!(before.components["Button"].props.keys().collect::<Vec<_>>(), Vec::<&String>::new());
    let unresolved: Vec<String> = before
        .diagnostics
        .iter()
        .filter(|d| d.message.starts_with("Cannot resolve '@ui/types'"))
        .map(|d| d.message.clone())
        .collect();
    assert_eq!(unresolved.len(), 1, "{:#?}", before.diagnostics);

    std::fs::write(
        root.join("tsconfig.json"),
        r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@ui/*": ["src/ui/*"] } } }"#,
    )
    .expect("edit tsconfig");
    let update = session.update_file(&root.join("tsconfig.json"));

    assert_eq!(update.revision, 2);
    assert_eq!(update.updated_keys, ["Button"]);
    assert_eq!(update.updated_components[0].props.keys().collect::<Vec<_>>(), ["label"]);
    assert_eq!(update.removed_keys, Vec::<String>::new());
    let removed: Vec<&String> = update.removed_diagnostics.iter().map(|d| &d.message).collect();
    assert!(unresolved.iter().all(|m| removed.contains(&m)), "{removed:#?}");
    assert_matches_cold(&session);
}

#[test]
fn only_the_projects_own_configuration_counts_as_a_resolution_config() {
    let (_tmp, root, options) = aliased_project();
    for (file, body) in [
        ("package.json", "{}"),
        ("pnpm-lock.yaml", ""),
        ("README.md", ""),
        ("src/package.json", "{}"),
        ("src/node_modules/dep/package.json", "{}"),
        ("other/tsconfig.json", "{}"),
    ] {
        std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        std::fs::write(root.join(file), body).unwrap();
    }
    let session = WatchSession::new(options);

    let config = |file: &str| session.is_resolution_config(&root.join(file));
    assert!(
        config("tsconfig.json") && config("package.json") && config("pnpm-lock.yaml") && config("src/package.json")
    );
    assert!(!config("README.md") && !config("src/node_modules/dep/package.json") && !config("other/tsconfig.json"));

    let listed: Vec<Utf8PathBuf> =
        session.resolution_config_files().into_iter().filter(|path| path.starts_with(&root)).collect();
    assert_eq!(listed, [root.join("package.json"), root.join("pnpm-lock.yaml"), root.join("tsconfig.json")]);
}

#[test]
fn editing_another_packages_tsconfig_changes_nothing() {
    let (_tmp, root, options) = aliased_project();
    std::fs::create_dir_all(root.join("other")).unwrap();
    std::fs::write(root.join("other/tsconfig.json"), "{}").unwrap();
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    std::fs::write(root.join("other/tsconfig.json"), r#"{ "compilerOptions": {} }"#).unwrap();
    let update = session.update_file(&root.join("other/tsconfig.json"));

    assert_eq!((update.revision, session.revision()), (1, 1));
}

/// What an update changes, without its revision and timing.
type Delta = (Vec<String>, Vec<crate::types::ComponentEntry>, Vec<String>, Vec<Utf8PathBuf>, Vec<String>, Vec<String>);

fn delta(update: &crate::pipeline::IncrementalUpdate) -> Delta {
    let messages = |diagnostics: &[crate::types::Diagnostic]| diagnostics.iter().map(|d| d.message.clone()).collect();
    (
        update.updated_keys.clone(),
        update.updated_components.clone(),
        update.removed_keys.clone(),
        update.affected_files.clone(),
        messages(&update.diagnostics),
        messages(&update.removed_diagnostics),
    )
}

/// A session that has already caught up: files written just before its cold extraction are applied again once.
fn fresh_session(options: &PipelineOptions) -> WatchSession {
    let session = WatchSession::new(options.clone());
    let _ignored = session.initialize();
    let caught_up = session.ensure_fresh();
    assert_eq!(delta(&caught_up), delta(&super::unchanged(0)));
    session
}

#[test]
fn ensure_fresh_applies_edits_creations_and_deletions_exactly_as_update_file_does() {
    let (_tmp, widget, options) = widget_project("export function Widget(props: { a: string }) { return null; }\n");
    let other = widget.with_file_name("Other.tsx");
    let watched = WatchSession::new(options.clone());
    let _ignored = watched.initialize();
    let polled = fresh_session(&options);

    let steps: [(&Utf8PathBuf, Option<&str>); 3] = [
        (&widget, Some("export function Widget(props: { a: string; bb?: number }) { return null; }\n")),
        (&other, Some("export function Other(props: { c: boolean }) { return null; }\n")),
        (&widget, None),
    ];
    for (path, source) in steps {
        match source {
            Some(source) => std::fs::write(path, source).unwrap(),
            None => std::fs::remove_file(path).unwrap(),
        }
        let expected = watched.update_file(path);
        let before = polled.revision();
        let update = polled.ensure_fresh();
        assert_eq!(delta(&update), delta(&expected), "{path}");
        assert_eq!(update.revision, polled.revision());
        assert!(update.revision > before);
        assert_matches_cold(&polled);
    }
    assert_eq!(polled.snapshot().components.keys().collect::<Vec<_>>(), ["Other"]);
    assert_eq!(polled.snapshot().components["Other"].props.keys().collect::<Vec<_>>(), ["c"]);
}

#[test]
fn ensure_fresh_with_nothing_changed_keeps_the_revision() {
    let (_tmp, _widget, options) = widget_project(FIXED);
    let session = fresh_session(&options);
    let revision = session.revision();

    let update = session.ensure_fresh();

    assert_eq!((update.revision, session.revision()), (revision, revision));
    assert_eq!(delta(&update), delta(&super::unchanged(0)));
}

#[test]
fn ensure_fresh_rebuilds_when_the_tsconfig_changed() {
    let (_tmp, root, options) = aliased_project();
    let watched = WatchSession::new(options.clone());
    let _ignored = watched.initialize();
    let polled = fresh_session(&options);

    std::fs::write(
        root.join("tsconfig.json"),
        r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@ui/*": ["src/ui/*"] } } }"#,
    )
    .unwrap();
    let expected = watched.update_file(&root.join("tsconfig.json"));
    let update = polled.ensure_fresh();

    assert_eq!(delta(&update), delta(&expected));
    assert_eq!(update.updated_components[0].props.keys().collect::<Vec<_>>(), ["label"]);
    assert_matches_cold(&polled);
}

#[test]
fn ensure_fresh_before_initialize_reports_every_component() {
    let (_tmp, _widget, options) = widget_project(FIXED);
    let session = WatchSession::new(options.clone());

    let update = session.ensure_fresh();

    let cold = crate::pipeline::extract(&options);
    assert_eq!(update.revision, 1);
    assert_eq!(update.updated_keys, cold.components.keys().cloned().collect::<Vec<_>>());
    assert_eq!(update.updated_components, cold.components.values().cloned().collect::<Vec<_>>());
    assert_matches_cold(&session);
}

#[test]
fn a_file_created_in_a_folder_an_exclude_list_keeps_is_noticed() {
    let (_tmp, widget, mut options) = widget_project("export function Widget(props: { w: string }) { return null; }\n");
    options.exclude_patterns = ["*", "!*/", "!*.tsx"].map(String::from).to_vec();
    let ui = widget.with_file_name("ui");
    std::fs::create_dir(&ui).unwrap();
    std::fs::write(ui.join("Button.tsx"), "export function Button(props: { b: string }) { return null; }\n").unwrap();
    let watched = WatchSession::new(options.clone());
    let _ignored = watched.initialize();
    let polled = fresh_session(&options);
    assert_eq!(polled.snapshot().components.keys().collect::<Vec<_>>(), ["Button", "Widget"]);

    let created = ui.join("New.tsx");
    std::fs::write(&created, "export function New(props: { n: string }) { return null; }\n").unwrap();
    let expected = watched.update_file(&created);
    let update = polled.ensure_fresh();

    assert_eq!(expected.updated_keys, ["New"]);
    assert_eq!(delta(&update), delta(&expected));
    assert_eq!(polled.snapshot().components.keys().collect::<Vec<_>>(), ["Button", "New", "Widget"]);
    assert_matches_cold(&polled);
}

const BROKEN: &str = "export const = ;\n";
const FIXED: &str = "export function Widget() { return null; }\n";

#[test]
fn update_file_reports_a_syntax_error_exactly_as_a_cold_extract_does() {
    let (_tmp, widget, options) = widget_project(FIXED);
    let session = WatchSession::new(options.clone());
    let _ignored = session.initialize();

    std::fs::write(&widget, BROKEN).expect("break Widget.tsx");
    let update = session.update_file(&widget);

    let cold = crate::pipeline::extract(&options);
    assert_eq!(cold.diagnostics.len(), 1, "a cold extract reports the syntax error: {:?}", cold.diagnostics);
    assert_eq!(cold.diagnostics[0].code, crate::types::DiagnosticCode::ParseError);
    assert_eq!(update.diagnostics, cold.diagnostics);
    assert_eq!(session.snapshot().diagnostics, cold.diagnostics);
}

#[test]
fn fixing_a_syntax_error_clears_it_from_the_update_and_the_snapshot() {
    let (_tmp, widget, options) = widget_project(BROKEN);
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    std::fs::write(&widget, FIXED).expect("fix Widget.tsx");
    let update = session.update_file(&widget);

    assert_eq!(update.diagnostics, vec![]);
    assert_eq!(session.snapshot().diagnostics, vec![]);
}

#[test]
fn a_panic_during_incremental_resolve_degrades_to_a_diagnostic_not_a_crash() {
    // Found while grounding SPEC-PIPELINE-001 in real source: extract()'s
    // one-shot resolve phase (pipeline/mod.rs) was wrapped in
    // `contain_panic`, but this incremental path was not — one component
    // panicking during an editor keystroke would have crashed the whole
    // watch session instead of degrading to a diagnostic for that file.
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let button_path = dir.join("Button.tsx");
    let other_path = dir.join("Other.tsx");

    std::fs::write(button_path.as_std_path(), "export function Button(props: { label: string }) { return null; }\n")
        .expect("write Button.tsx");
    std::fs::write(
        other_path.as_std_path(),
        format!(
            "export function {}(props: {{ label: string }}) {{ return null; }}\n",
            super::super::RESOLVE_PANIC_TEST_SENTINEL
        ),
    )
    .expect("write Other.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    // Must not panic the test process — that's the whole point.
    let _ignored = session.update_file(&other_path);

    // The cold run already reported this panic, so the update adds nothing; the session still holds it.
    let snapshot = session.snapshot();
    assert!(
        snapshot.diagnostics.iter().any(|d| d.code == crate::types::DiagnosticCode::InternalPanic),
        "expected an InternalPanic diagnostic, got {:?}",
        snapshot.diagnostics
    );
}

/// A lazy session resolves a component on request, off the rayon batch the eager path runs it in: a resolution that
/// panics is the same per-component diagnostic there as in a cold run (sibling of
/// `a_panic_during_resolve_phase_degrades_to_a_diagnostic_not_a_crash`), and the session answers the rest afterwards.
#[test]
fn a_lazy_session_contains_a_panic_resolving_a_component_and_keeps_answering() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
    let sentinel = super::super::RESOLVE_PANIC_TEST_SENTINEL;
    let button = root.join("Button.tsx");
    std::fs::write(&button, "export function Button(props: { label: string }) { return null; }\n").unwrap();
    std::fs::write(
        root.join("Other.tsx"),
        format!("export function {sentinel}(props: {{ label: string }}) {{ return null; }}\n"),
    )
    .unwrap();
    let options =
        || PipelineOptions { src_dirs: vec![root.clone()], cache_dir: Some(root.join("cache")), ..Default::default() };
    let panics = |answer: &crate::pipeline::ComponentAnswer| {
        answer.diagnostics.iter().map(|d| (d.code.clone(), d.message.clone())).collect::<Vec<_>>()
    };
    let message = format!("resolve:{sentinel} panicked: simulated resolve-phase panic (test-only sentinel)");
    let expected = vec![(crate::types::DiagnosticCode::InternalPanic, message)];

    let eager = WatchSession::new(options());
    drop(eager.initialize());
    let cold = eager.component(sentinel).unwrap();
    assert_eq!(panics(&cold), expected, "the eager session's answer is the contract");

    let session = WatchSession::lazy(options());
    drop(session.initialize());
    let stub = session.component(sentinel).unwrap();
    assert_eq!(panics(&stub), expected);
    assert_eq!(stub.entry, cold.entry);
    assert_eq!(stub.entry.props.len(), 0);

    // The panic is kept as the answer: asking again does not resolve, and so does not panic, again.
    let resolutions = session.current.load_full().unwrap().lazy_resolutions();
    assert_eq!(panics(&session.component(sentinel).unwrap()), expected);
    assert_eq!(session.current.load_full().unwrap().lazy_resolutions(), resolutions);

    // The neighbours and a batch that holds the panicking key are answered.
    let batch = session.components(&[sentinel.to_owned(), "Button".to_owned()]);
    assert_eq!(panics(batch[0].as_ref().unwrap()), expected);
    let button_answer = batch[1].as_ref().unwrap();
    assert_eq!(button_answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["label"]);
    assert_eq!(panics(button_answer), vec![]);

    // And an edit still applies.
    std::fs::write(&button, "export function Button(props: { label: string; size?: number }) { return null; }\n")
        .unwrap();
    let update = session.update_file(&button);
    assert_eq!(update.updated_keys, ["Button"]);
    let edited = session.component("Button").unwrap();
    assert_eq!(edited.entry.props.keys().cloned().collect::<Vec<_>>(), ["label", "size"]);
    assert_eq!(panics(&session.component(sentinel).unwrap()), expected);
}

#[test]
fn update_file_reflects_the_edited_files_new_content_not_its_pre_edit_content() {
    // Found while validating SPEC-PIPELINE-001: ArcSwap::rcu returns the
    // PRE-swap value (arc-swap's compare_and_swap convention), not the value
    // the closure just produced. `new_global` was bound directly to rcu's
    // return, so every incremental update resolved against the file's
    // content from BEFORE this edit — watch mode was permanently one edit
    // behind. A test asserting only component *identity* (name present) is
    // invariant under this bug; this test asserts prop *content* instead.
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let path = dir.join("Widget.tsx");

    std::fs::write(
        path.as_std_path(),
        "export interface WidgetProps { label: string; }\nexport function Widget(props: WidgetProps) { return null; }\n",
    )
    .expect("write initial fixture");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let initial = session.initialize();
    assert!(
        initial.components.get("Widget").is_some_and(|c| c.props.contains_key("label")),
        "expected initial extraction to see 'label', got {:?}",
        initial.components.get("Widget")
    );

    std::fs::write(
        path.as_std_path(),
        "export interface WidgetProps { title: string; }\nexport function Widget(props: WidgetProps) { return null; }\n",
    )
    .expect("write edited fixture");

    let update = session.update_file(&path);
    let widget = update.updated_components.iter().find(|c| c.display_name == "Widget");
    assert!(
        widget.is_some_and(|c| c.props.contains_key("title") && !c.props.contains_key("label")),
        "expected update_file to resolve against the EDITED content ('title'), not the pre-edit content ('label'); got {:?}",
        widget
    );

    let snapshot = session.snapshot();
    let widget = snapshot.components.get("Widget");
    assert!(
        widget.is_some_and(|c| c.props.contains_key("title") && !c.props.contains_key("label")),
        "expected snapshot() to reflect the edited content too, got {:?}",
        widget
    );
}

#[test]
fn update_file_re_resolves_files_that_import_the_changed_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let base_path = dir.join("Base.tsx");
    let consumer_path = dir.join("Consumer.tsx");

    std::fs::write(base_path.as_std_path(), "export interface BaseProps { label: string; }").expect("write Base.tsx");
    std::fs::write(
        consumer_path.as_std_path(),
        r#"
            import { BaseProps } from './Base';
            interface ConsumerProps extends BaseProps { extra?: boolean; }
            export function Consumer(props: ConsumerProps) { return null; }
        "#,
    )
    .expect("write Consumer.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let initial = session.initialize();
    assert!(
        initial.components.contains_key("Consumer"),
        "Consumer should be found on cold init, got {:?}",
        initial.components.keys().collect::<Vec<_>>()
    );

    // Base.tsx itself declares no component — only Consumer.tsx (which
    // imports it) should be re-resolved.
    let update = session.update_file(&base_path);
    let updated_names: Vec<&str> = update.updated_components.iter().map(|c| c.display_name.as_str()).collect();
    assert!(
        updated_names.contains(&"Consumer"),
        "expected Consumer (which imports Base.tsx) to be re-resolved when Base.tsx changes, got {:?}",
        updated_names
    );
}

#[test]
fn update_file_still_resolves_ambient_globals_after_the_first_incremental_change() {
    // Adversarial review finding: WatchSession::initialize() used to rebuild
    // GlobalSourceData by hand, skipping Phase 3.5/3.6 (@types/react
    // Full-mode + ambient lib.d.ts merges) entirely. The cold `initialize()`
    // output was correct (it came from a real extract() call done
    // separately just for that output), but `self.global` — what every
    // subsequent update_file() resolves against — was missing those merges,
    // so the very next edit to the file itself would regress it to Opaque.
    // Uses a tempdir under CARGO_MANIFEST_DIR so the node_modules
    // ancestor-walk reaches this repo's real installed `typescript`
    // package, the same trick pipeline::tests's ambient-global tests use.
    let manifest_dir = camino::Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
    let tmp = tempfile::tempdir_in(manifest_dir).expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let foo_path = dir.join("Foo.tsx");

    let source = r#"
        interface FooProps {
          dir?: HTMLDivElement["dir"];
        }
        export function Foo(props: FooProps) { return null; }
    "#;
    std::fs::write(foo_path.as_std_path(), source).expect("write Foo.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    // Re-save Foo.tsx itself (content unchanged) — this exercises the
    // exact path a real edit takes: re-parse, remove_file + merge back
    // into self.global, then re-resolve against that same self.global.
    let update = session.update_file(&foo_path);
    let foo = update.updated_components.iter().find(|c| c.display_name == "Foo").expect("Foo not re-resolved");
    let dir_prop = foo.props.get("dir").expect("'dir' prop not found");
    assert_eq!(
        dir_prop.prop_type,
        crate::types::PropType::String,
        "expected 'dir' to still resolve to String after the first incremental update, got {:?}",
        dir_prop.prop_type
    );
}

// ── TypeScript 7 lib files: extract, initialize() and update_file each get their own assertion ───────────────────
// `update_file` uses lib paths cached at `initialize()`, separately from the cold run's Phase 3.6.

/// A project whose `typescript` uses the TS 7 layout (`lib/` hidden behind `exports`).
fn typescript_7_project(platform_package_installed: bool, component: &str) -> (tempfile::TempDir, PipelineOptions) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let write = |rel: &str, content: &str| {
        let path = tmp.path().join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create dirs");
        std::fs::write(path, content).expect("write");
    };
    write(
        "node_modules/typescript/package.json",
        r#"{"name":"typescript","version":"7.0.2","exports":{"./package.json":"./package.json"},
            "optionalDependencies":{"@typescript/typescript-here":"7.0.2"}}"#,
    );
    if platform_package_installed {
        write(
            "node_modules/@typescript/typescript-here/package.json",
            r#"{"name":"@typescript/typescript-here","version":"7.0.2","exports":{"./package.json":"./package.json"}}"#,
        );
        write("node_modules/@typescript/typescript-here/lib/lib.es5.d.ts", "");
        write(
            "node_modules/@typescript/typescript-here/lib/lib.dom.d.ts",
            "interface HTMLElement { dir: string; }\ninterface HTMLDivElement extends HTMLElement {}\n",
        );
    }
    write("src/Foo.tsx", component);

    let src = Utf8PathBuf::from_path_buf(tmp.path().join("src")).expect("utf8 path");
    let cache_dir = Utf8PathBuf::from_path_buf(tmp.path().join("cache")).expect("utf8 path");
    let options = PipelineOptions { src_dirs: vec![src], cache_dir: Some(cache_dir), ..Default::default() };
    (tmp, options)
}

#[test]
fn typescript_7_lib_files_resolve_ambient_globals_on_extract_initialize_and_update_file() {
    let (_tmp, options) = typescript_7_project(
        true,
        r#"
        interface FooProps { dir?: HTMLDivElement["dir"]; }
        export function Foo(props: FooProps) { return null; }
        "#,
    );
    let foo_path = options.src_dirs[0].join("Foo.tsx");

    let cold = crate::pipeline::extract(&options);
    let session = WatchSession::new(options);
    let initialized = session.initialize();
    let updated = session.update_file(&foo_path);

    assert_eq!(cold.diagnostics, vec![]);
    assert_eq!(initialized.diagnostics, vec![]);
    assert_eq!(cold.components["Foo"].props["dir"].prop_type, crate::types::PropType::String);
    assert_eq!(initialized.components["Foo"].props["dir"].prop_type, crate::types::PropType::String);
    let foo = updated.updated_components.iter().find(|c| c.display_name == "Foo").expect("Foo not re-resolved");
    assert_eq!(foo.props["dir"].prop_type, crate::types::PropType::String);
}

#[test]
fn typescript_7_without_its_platform_package_is_reported_once_by_extract_and_initialize() {
    let (tmp, options) = typescript_7_project(false, "export function Foo(props: { a?: string }) { return null; }");
    let src = Utf8PathBuf::from_path_buf(tmp.path().join("src").canonicalize().expect("canonicalize")).expect("utf8");
    let expected = crate::resolver::resolve_ts_lib_paths(&src).diagnostic.expect("lib files are missing");

    let cold = crate::pipeline::extract(&options);
    let initialized = WatchSession::new(options).initialize();

    assert_eq!(cold.diagnostics, vec![expected.clone()]);
    assert_eq!(initialized.diagnostics, vec![expected]);
}

// ── SPEC-PIPELINE-001 AC-014: initialize() called twice does not re-run
// extraction, and the second call's diagnostics are empty regardless of the first call's.

#[test]
fn initialize_called_twice_does_not_rerun_extraction_or_replay_diagnostics() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    std::fs::write(dir.join("Button.tsx").as_std_path(), "export const Button = () => null;")
        .expect("write Button.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);

    let first = session.initialize();
    let second = session.initialize();
    assert_eq!(second, first, "a second initialize() returns the current snapshot unchanged");
}

// ── SPEC-PIPELINE-001 AC-016b: after a contained panic in one
// update_file() call, a subsequent call on a different, unrelated file
// still returns a normal IncrementalUpdate — session state isn't
// corrupted or deadlocked.

#[test]
fn session_recovers_after_a_contained_panic_and_serves_unrelated_files_normally() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let panicking_path = dir.join("Boom.tsx");
    let other_path = dir.join("Other.tsx");

    std::fs::write(
        panicking_path.as_std_path(),
        format!(
            "export function {}(props: {{ label: string }}) {{ return null; }}\n",
            super::super::RESOLVE_PANIC_TEST_SENTINEL
        ),
    )
    .expect("write Boom.tsx");
    std::fs::write(other_path.as_std_path(), "export function Other(props: { x: string }) { return null; }\n")
        .expect("write Other.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    // Must not panic the test process.
    let _ignored = session.update_file(&panicking_path);
    assert!(session.snapshot().diagnostics.iter().any(|d| d.code == crate::types::DiagnosticCode::InternalPanic));

    // Session must still be usable afterward.
    std::fs::write(
        other_path.as_std_path(),
        "export function Other(props: { x: string; y: string }) { return null; }\n",
    )
    .expect("rewrite Other.tsx");
    let other_update = session.update_file(&other_path);
    let other = other_update.updated_components.iter().find(|c| c.display_name == "Other");
    assert!(
        other.is_some(),
        "session should still serve unrelated files normally after a contained panic, got {:?}",
        other_update.updated_components
    );
    // Content, not presence: "Other" existed before the rewrite too, so checking
    // only its name survives is invariant under the exact rcu stale-global bug
    // this session guards against (the panic-containment path resolving against
    // pre-edit content would still produce an "Other" component — just the old
    // one, missing "y"). Checking the new prop proves this call resolved against
    // the just-rewritten content, not a stale snapshot from before the panic.
    assert!(
        other.unwrap().props.contains_key("y"),
        "expected the rewritten 'y' prop to be present, proving this update resolved against the new \
         content rather than a stale pre-rewrite snapshot, got props {:?}",
        other.unwrap().props.keys().collect::<Vec<_>>()
    );
}

// ── SPEC-PIPELINE-001 AC-017: update_file() with a non-canonical path (a symlinked directory segment) still matches
// the canonical paths discovery recorded. The changed file's own component would reappear either way; only a dependent
// in another file shows whether the path matched its recorded dependency.

#[test]
fn update_file_with_a_non_canonical_path_still_finds_the_canonical_entry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let real_dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").join("real");
    std::fs::create_dir_all(real_dir.as_std_path()).expect("create real dir");
    let file_path = real_dir.join("Button.tsx");
    std::fs::write(
        file_path.as_std_path(),
        "export interface ButtonProps { label: string; }\n\
         export function Button(props: ButtonProps) { return null; }\n",
    )
    .expect("write Button.tsx");

    // A second file whose component's props come from Button.tsx via a
    // relative import — this is the file that must be re-resolved as a
    // TRANSITIVE dependent of the (non-canonically-referenced) change,
    // which only happens if `canonicalize_best_effort` translates the
    // symlinked path back to the canonical one before the reverse-dep
    // lookup.
    let consumer_path = real_dir.join("Consumer.tsx");
    std::fs::write(
        consumer_path.as_std_path(),
        "import { ButtonProps } from './Button';\n\
         export function Consumer(props: ButtonProps) { return null; }\n",
    )
    .expect("write Consumer.tsx");

    let link_dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(real_dir.as_std_path(), link_dir.as_std_path()).expect("create symlink");
    #[cfg(not(unix))]
    {
        // No portable symlink API on this platform — skip rather than fail.
        return;
    }

    let options = PipelineOptions { src_dirs: vec![real_dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    // Reference the changed file via its non-canonical (symlinked) path.
    let non_canonical_path = link_dir.join("Button.tsx");
    let update = session.update_file(&non_canonical_path);

    assert!(
        update.updated_components.iter().any(|c| c.display_name == "Button"),
        "a non-canonical path should still resolve to the canonical entry, got {:?}",
        update.updated_components
    );
    assert!(
        update.updated_components.iter().any(|c| c.display_name == "Consumer"),
        "Consumer.tsx transitively imports from the non-canonically-referenced file and must also be \
         re-resolved — this fails without canonicalize_best_effort, since recorded dependencies use the \
         canonical path discover_files reported at initialize() time, got {:?}",
        update.updated_components
    );
}

// ── SPEC-PIPELINE-001 AC-020: snapshot()/update_file() on a session whose
// initialize() was never called must not panic.

#[test]
fn snapshot_and_update_file_on_an_uninitialized_session_do_not_panic() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let file_path = dir.join("Widget.tsx");
    // onClick's type requires resolving React's own ambient HTMLAttributes-family
    // types — only wired up by initialize()'s ambient_global_files computation,
    // never called here — proving the cross-file/ambient-resolution degrade half
    // of AC-020, not just "doesn't panic".
    std::fs::write(
        file_path.as_std_path(),
        "export function Widget(props: { onClick: React.MouseEventHandler<HTMLButtonElement> }) { return null; }\n",
    )
    .expect("write Widget.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    // initialize() deliberately never called.

    let snap = session.snapshot();
    assert!(snap.components.is_empty(), "expected zero components, got {:?}", snap.components);
    assert!(snap.enums.is_empty());
    assert!(snap.diagnostics.is_empty());

    let update = session.update_file(&file_path);
    let widget = update.updated_components.iter().find(|c| c.display_name == "Widget");
    assert!(
        widget.is_some(),
        "expected the just-parsed file's own component present, got {:?}",
        update.updated_components
    );
}

// ── SPEC-PIPELINE-001 AC-015: update_file() after an editor's atomic
// replace (write to temp, rename over the original) reflects the new
// content — the session must not misinterpret it as a deletion.

#[test]
fn update_file_after_an_atomic_replace_reflects_the_new_content_not_a_deletion() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let file_path = dir.join("Widget.tsx");
    std::fs::write(file_path.as_std_path(), "export function Widget(props: { a: string }) { return null; }\n")
        .expect("write Widget.tsx");

    let options = PipelineOptions { src_dirs: vec![dir.clone()], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    // Atomic replace: write the new content to a same-directory temp file,
    // then rename it over the original path — the pattern editors (and
    // write_atomic itself) use, distinct from an in-place truncate+write.
    let tmp_file = dir.join(".Widget.tsx.tmp");
    std::fs::write(tmp_file.as_std_path(), "export function Widget(props: { b: string }) { return null; }\n")
        .expect("write temp file");
    std::fs::rename(tmp_file.as_std_path(), file_path.as_std_path()).expect("atomic rename over original");

    let update = session.update_file(&file_path);
    let widget = update.updated_components.iter().find(|c| c.display_name == "Widget");
    assert!(
        widget.is_some(),
        "expected Widget still present after the atomic replace, got {:?}",
        update.updated_components
    );
    assert!(
        widget.unwrap().props.contains_key("b"),
        "expected the replaced content's 'b' prop, not the pre-replace 'a' — a rename-based edit must not \
         be misread as a deletion, got props {:?}",
        widget.unwrap().props.keys().collect::<Vec<_>>()
    );

    let snap = session.snapshot();
    let widget_snap = snap.components.get("Widget").expect("expected Widget in snapshot after replace");
    assert!(widget_snap.props.contains_key("b"), "snapshot should also reflect the replaced content");
}

// ── SPEC-PIPELINE-001 AC-019: deleting a file removes its components and re-resolves its dependents.

#[test]
fn deleting_a_file_removes_its_components_and_re_resolves_dependents() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let f_path = dir.join("Base.tsx");
    std::fs::write(
        f_path.as_std_path(),
        "export interface BaseProps { x: string; }\nexport function Base(props: BaseProps) { return null; }\n",
    )
    .expect("write Base.tsx");
    let g_path = dir.join("Consumer.tsx");
    std::fs::write(
        g_path.as_std_path(),
        "import { BaseProps } from './Base';\nexport function Consumer(props: BaseProps) { return null; }\n",
    )
    .expect("write Consumer.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();
    assert!(session.snapshot().components["Consumer"].props.contains_key("x"), "sanity: Consumer resolves 'x'");

    std::fs::remove_file(f_path.as_std_path()).expect("delete Base.tsx");
    let update = session.update_file(&f_path);
    assert_eq!(update.removed_keys, vec!["Base".to_string()]);
    assert_eq!(update.updated_keys, vec!["Consumer".to_string()]);

    let snap = session.snapshot();
    assert_eq!(snap.components.keys().collect::<Vec<_>>(), vec!["Consumer"]);
    assert!(
        !matches!(
            snap.components["Consumer"].props.get("x").map(|p| &p.prop_type),
            Some(crate::types::PropType::String)
        ),
        "Consumer must not still resolve 'x' against the deleted declaration, got {:?}",
        snap.components["Consumer"].props.get("x")
    );
    assert_matches_cold(&session);
}

// ── SPEC-PIPELINE-001 AC-024: update_file() on a file whose on-disk
// content is not valid UTF-8 (distinct from AC-005's non-UTF8 *path*)
// surfaces an IoError and does not re-resolve that file's own component.

#[test]
fn update_file_with_non_utf8_content_surfaces_io_error_and_removes_that_files_own_component() {
    // Canonical, so the component's recorded file path can actually match (macOS temp dirs live under a symlink).
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8 path");
    let file_path = dir.join("Bad.tsx");
    std::fs::write(file_path.as_std_path(), "export function Bad(props: { x: string }) { return null; }\n")
        .expect("write Bad.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();
    assert_eq!(session.snapshot().components["Bad"].file_path, file_path, "sanity: the paths compare equal");

    std::fs::write(file_path.as_std_path(), [0x42, 0xFF, 0xFE, 0x00, 0xFF]).expect("write invalid utf8 bytes");
    let update = session.update_file(&file_path);

    assert!(
        update
            .diagnostics
            .iter()
            .any(|d| d.code == crate::types::DiagnosticCode::IoError && d.message.contains("Bad.tsx")),
        "expected an IoError diagnostic naming Bad.tsx, got {:?}",
        update.diagnostics
    );
    assert_eq!((update.updated_keys, update.removed_keys), (vec![], vec!["Bad".to_string()]));
    assert_matches_cold(&session);
}

#[test]
fn renaming_a_component_between_edits_removes_its_old_key() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let file_path = dir.join("Widget.tsx");
    std::fs::write(file_path.as_std_path(), "export function Card(props: { label: string }) { return null; }\n")
        .expect("write Widget.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();
    assert!(session.snapshot().components.contains_key("Card"), "sanity check: Card should exist after initialize()");

    // Rename Card -> Panel within the same file.
    std::fs::write(file_path.as_std_path(), "export function Panel(props: { label: string }) { return null; }\n")
        .expect("rewrite Widget.tsx");
    let update = session.update_file(&file_path);

    let keys: Vec<String> = session.snapshot().components.into_keys().collect();
    assert_eq!(keys, vec!["Panel".to_string()]);
    assert_eq!(update.updated_keys, vec!["Panel".to_string()]);
    assert_eq!(update.removed_keys, vec!["Card".to_string()]);
}

#[test]
fn editing_a_disambiguated_component_updates_its_own_key_not_the_bare_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = camino::Utf8Path::from_path(tmp.path()).expect("utf8 path").to_owned();
    let a_path = dir.join("A.tsx");
    let b_path = dir.join("B.tsx");
    // Both files declare a component named "Button" — A sorts first
    // lexically, so Phase 5 gives A the bare key and B the disambiguated one.
    std::fs::write(a_path.as_std_path(), "export function Button(props: { a: string }) { return null; }\n")
        .expect("write A.tsx");
    std::fs::write(b_path.as_std_path(), "export function Button(props: { b: string }) { return null; }\n")
        .expect("write B.tsx");
    // Canonicalize before comparing — on macOS the tempdir's own path
    // (/var/...) differs from its canonical form (/private/var/...),
    // same class of thing canonicalize_best_effort exists to handle, and
    // discover_files canonicalizes every path it reports at cold-extract
    // time, so the CACHED file_path is always the canonical form.
    let a_path = a_path.canonicalize_utf8().expect("canonicalize A.tsx");
    let b_path = b_path.canonicalize_utf8().expect("canonicalize B.tsx");

    let options = PipelineOptions { src_dirs: vec![dir], ..Default::default() };
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    let before = session.snapshot().components;
    assert_eq!(before["Button"].file_path, a_path, "expected A.tsx to hold the bare key (sorts first)");
    let disambiguated_key = format!("Button ({b_path})");
    assert!(
        before.contains_key(&disambiguated_key),
        "expected B.tsx's Button to be disambiguated, got keys {:?}",
        before.keys().collect::<Vec<_>>()
    );

    // Edit B.tsx only — A.tsx is untouched.
    std::fs::write(b_path.as_std_path(), "export function Button(props: { b: string; c: string }) { return null; }\n")
        .expect("rewrite B.tsx");
    let update = session.update_file(&b_path);
    assert_eq!(update.updated_keys, vec![disambiguated_key.clone()]);

    let after = session.snapshot().components;
    assert_eq!(after["Button"].file_path, a_path, "A's bare entry must not be overwritten by B's edit");
    assert_eq!(after["Button"].props.keys().collect::<Vec<_>>(), vec!["a"]);
    assert_eq!(after[&disambiguated_key].props.keys().collect::<Vec<_>>(), vec!["b", "c"]);
}

// ── parity with the one-shot extract() path ─────────────────────────────────

fn write_project(files: &[(&str, &str)]) -> (tempfile::TempDir, PipelineOptions) {
    let tmp = tempfile::TempDir::new().unwrap();
    for (name, body) in files {
        let path = tmp.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let options = PipelineOptions {
        src_dirs: vec![Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path()).unwrap()).unwrap()],
        cache_dir: Some(Utf8PathBuf::from_path_buf(tmp.path().join(".cache")).unwrap()),
        ..Default::default()
    };
    (tmp, options)
}

/// The parts of an output a consumer sees, as JSON: components and public enums.
fn visible(output: &crate::types::ExtractionOutput) -> serde_json::Value {
    serde_json::json!({ "components": output.components, "enums": output.enums })
}

#[test]
fn snapshot_lists_public_enums_under_their_bare_names_like_extract() {
    let (_tmp, options) =
        write_project(&[("Size.ts", "export enum Size { Small = \"sm\" }\nenum Hidden { A = \"a\" }\n")]);
    let cold = crate::pipeline::extract(&options);
    let session = WatchSession::new(options);
    let _initial = session.initialize();

    assert_eq!(cold.enums.keys().collect::<Vec<_>>(), vec!["Size"]);
    assert_eq!(visible(&session.snapshot()), visible(&cold));
}

#[test]
fn a_new_import_edge_added_by_an_edit_makes_the_importer_re_resolve_on_later_edits() {
    let (tmp, options) = write_project(&[
        ("types.ts", "export interface BaseProps { a?: string }\n"),
        (
            "Button.tsx",
            "export interface OwnProps { own?: string }\nexport function Button(props: OwnProps) { return null }\n",
        ),
    ]);
    let session = WatchSession::new(options);
    let _initial = session.initialize();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path()).unwrap()).unwrap();

    // Edit 1: Button starts extending a type imported from types.ts, a dependency edge that did not exist at init.
    std::fs::write(
        root.join("Button.tsx"),
        "import type { BaseProps } from \"./types\";\nexport interface OwnProps extends BaseProps { own?: string }\nexport function Button(props: OwnProps) { return null }\n",
    )
    .unwrap();
    let _update = session.update_file(&root.join("Button.tsx"));

    // Edit 2: change only the dependency. Button must be re-resolved with the new props.
    std::fs::write(root.join("types.ts"), "export interface BaseProps { a?: string; b?: number }\n").unwrap();
    let update = session.update_file(&root.join("types.ts"));

    let button = update.updated_components.iter().find(|c| c.display_name == "Button").expect("Button re-resolved");
    assert_eq!(button.props.keys().collect::<Vec<_>>(), vec!["a", "b", "own"]);
}

#[test]
fn an_edit_gives_the_same_visible_output_as_a_cold_extract_of_the_edited_project() {
    let (tmp, options) = write_project(&[
        (
            "Button.tsx",
            "export interface ButtonProps { label?: string }\nexport function Button(props: ButtonProps) { return null }\n",
        ),
        ("Size.ts", "export enum Size { Small = \"sm\" }\n"),
    ]);
    let session = WatchSession::new(options.clone());
    let _initial = session.initialize();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path()).unwrap()).unwrap();

    std::fs::write(
        root.join("Button.tsx"),
        "export interface ButtonProps { label?: string; size?: number }\nexport function Button(props: ButtonProps) { return null }\n",
    )
    .unwrap();
    let _update = session.update_file(&root.join("Button.tsx"));

    assert_eq!(visible(&session.snapshot()), visible(&crate::pipeline::extract(&options)));
}

#[test]
fn a_wrapper_component_with_unresolvable_props_is_kept_by_update_file_like_extract() {
    let (tmp, options) =
        write_project(&[("Widgets.tsx", "export const Real = wrap<HTMLDivElement, { label?: string }>(\"div\");\n")]);
    let session = WatchSession::new(options.clone());
    let _initial = session.initialize();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path()).unwrap()).unwrap();

    std::fs::write(
        root.join("Widgets.tsx"),
        "import type { MissingProps } from \"./missing\";\nexport const Ghost = wrap<HTMLDivElement, MissingProps>(\"div\");\n",
    )
    .unwrap();
    let update = session.update_file(&root.join("Widgets.tsx"));

    assert_eq!(update.updated_components.iter().map(|c| c.display_name.as_str()).collect::<Vec<_>>(), vec!["Ghost"]);
    assert_eq!(visible(&session.snapshot()), visible(&crate::pipeline::extract(&options)));
}

/// A client's copy of the output, kept current by applying `IncrementalUpdate`s as the contract documents.
struct Applied {
    components: std::collections::BTreeMap<String, crate::types::ComponentEntry>,
    enums: std::collections::BTreeMap<String, Vec<crate::types::EnumEntry>>,
    diagnostics: Vec<crate::types::Diagnostic>,
}

impl Applied {
    fn from(output: crate::types::ExtractionOutput) -> Applied {
        Applied { components: output.components, enums: output.enums, diagnostics: output.diagnostics }
    }

    fn apply(&mut self, update: crate::pipeline::IncrementalUpdate) {
        for key in &update.removed_keys {
            self.components.remove(key);
        }
        for (key, entry) in update.updated_keys.into_iter().zip(update.updated_components) {
            self.components.insert(key, entry);
        }
        for name in &update.removed_enums {
            self.enums.remove(name);
        }
        self.enums.extend(update.updated_enums);
        self.diagnostics.retain(|d| !update.removed_diagnostics.contains(d));
        self.diagnostics.extend(update.diagnostics);
    }

    fn diagnostics(&self) -> Vec<String> {
        sorted_json(&self.diagnostics)
    }
}

/// Diagnostics as a sorted list of their JSON, to compare as sets.
fn sorted_json(diagnostics: &[crate::types::Diagnostic]) -> Vec<String> {
    let mut json: Vec<String> = diagnostics.iter().map(|d| serde_json::to_string(d).unwrap_or_default()).collect();
    json.sort();
    json
}

/// One step of a watch session: write or delete each file, then report every touched path to `update_file`.
enum Step<'s> {
    Write(&'s str, &'s str),
    WriteBytes(&'s str, &'s [u8]),
    Delete(&'s str),
}

#[test]
fn every_kind_of_change_leaves_the_snapshot_equal_to_a_cold_extract() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
    let src = root.join("src");
    std::fs::create_dir_all(src.join("button")).expect("create src/button");
    let options =
        PipelineOptions { src_dirs: vec![src.clone()], cache_dir: Some(root.join("cache")), ..Default::default() };
    let files: &[(&str, &str)] = &[
        ("shared.ts", "export interface SharedProps { size: 'sm' | 'lg'; }\n"),
        ("index.ts", "export type { SharedProps } from './shared';\n"),
        (
            "button/Button.tsx",
            "import type { SharedProps } from '../index';\nexport function Button(props: SharedProps) { return null; }\n",
        ),
        ("Card.tsx", "export function Card(props: { title: string }) { return null; }\n"),
        ("sizes.ts", "export const SIZES = ['sm', 'lg'] as const;\n"),
        (
            "Chip.tsx",
            "import { SIZES } from './sizes';\nimport type { Later } from './later';\nexport function Chip(props: { size: (typeof SIZES)[number]; later?: Later }) { return null; }\n",
        ),
    ];
    for (name, body) in files {
        std::fs::write(src.join(name), body).expect("write fixture");
    }
    let session = WatchSession::new(options);
    let _ignored = session.initialize();
    assert_matches_cold(&session);
    // What a client holds after applying every update in order, starting from the first snapshot.
    let mut applied = Applied::from(session.snapshot());

    let steps: Vec<(&str, Vec<Step<'_>>)> = vec![
        (
            "edit a dependency two hops away",
            vec![Step::Write(
                "shared.ts",
                "export interface SharedProps { size: 'sm' | 'md' | 'lg'; tone?: string; }\n",
            )],
        ),
        (
            "edit the barrel",
            vec![Step::Write(
                "index.ts",
                "export type { SharedProps } from './shared';\nexport type Extra = { id: string };\n",
            )],
        ),
        (
            "edit a component's own file",
            vec![Step::Write(
                "Card.tsx",
                "export function Card(props: { title: string; footer?: string }) { return null; }\n",
            )],
        ),
        (
            "rename a component",
            vec![Step::Write("Card.tsx", "export function Panel(props: { title: string }) { return null; }\n")],
        ),
        (
            "create a component that collides with another name",
            vec![Step::Write("button/Panel.tsx", "export function Panel(props: { open: boolean }) { return null; }\n")],
        ),
        (
            "excluded story file",
            vec![Step::Write("Card.stories.tsx", "export function Story(props: { x: number }) { return null; }\n")],
        ),
        ("stop being a component", vec![Step::Write("button/Panel.tsx", "export const panelHeight = 4;\n")]),
        ("break a file", vec![Step::Write("Card.tsx", "export const = ;\n")]),
        ("make a file unreadable", vec![Step::WriteBytes("Card.tsx", &[0x42, 0xFF, 0xFE])]),
        ("fix it", vec![Step::Write("Card.tsx", "export function Card(props: { title: string }) { return null; }\n")]),
        ("delete a dependency", vec![Step::Delete("shared.ts")]),
        ("restore it", vec![Step::Write("shared.ts", "export interface SharedProps { size: 'sm'; }\n")]),
        (
            "edit a const array read by bare name",
            vec![Step::Write("sizes.ts", "export const SIZES = ['sm', 'md', 'lg'] as const;\n")],
        ),
        (
            "create the module an import was missing",
            vec![Step::Write("later.ts", "export interface Later { id: string; }\n")],
        ),
        (
            "move a file",
            vec![
                Step::Delete("Card.tsx"),
                Step::Write("button/Card.tsx", "export function Card(props: { title: string }) { return null; }\n"),
            ],
        ),
        (
            "collide with the moved component from a file that sorts first",
            vec![Step::Write("Abc.tsx", "export function Card(props: { early: boolean }) { return null; }\n")],
        ),
        ("delete the component holding the bare key", vec![Step::Delete("Abc.tsx")]),
        ("collide again, then fix the broken file's diagnostic", vec![Step::Write("Abc.tsx", "export const = ;\n")]),
        ("fix it", vec![Step::Write("Abc.tsx", "export function Card(props: { early: boolean }) { return null; }\n")]),
    ];
    for (what, changes) in steps {
        let mut touched = Vec::new();
        for change in &changes {
            match change {
                Step::Write(name, body) => {
                    std::fs::write(src.join(name), body).expect("write");
                    touched.push(src.join(name));
                }
                Step::WriteBytes(name, bytes) => {
                    std::fs::write(src.join(name), bytes).expect("write");
                    touched.push(src.join(name));
                }
                Step::Delete(name) => {
                    std::fs::remove_file(src.join(name)).expect("delete");
                    touched.push(src.join(name));
                }
            }
        }
        for path in &touched {
            applied.apply(session.update_file(path));
        }
        let watched = session.snapshot();
        assert_eq!(applied.components, watched.components, "components rebuilt from updates after: {what}");
        assert_eq!(applied.enums, watched.enums, "enums rebuilt from updates after: {what}");
        assert_eq!(
            applied.diagnostics(),
            sorted_json(&watched.diagnostics),
            "diagnostics rebuilt from updates after: {what}"
        );
        let cold = crate::pipeline::extract(&session.options);
        assert_eq!(watched.components, cold.components, "components after: {what}");
        assert_eq!(watched.enums, cold.enums, "enums after: {what}");
        assert_eq!(watched.diagnostics, cold.diagnostics, "diagnostics after: {what}");
    }
}

#[test]
fn an_update_reports_the_keys_it_changed_and_removed() {
    let (_tmp, widget, options) = widget_project("export function Widget(props: { a: string }) { return null; }\n");
    let session = WatchSession::new(options);
    let _ignored = session.initialize();

    std::fs::write(&widget, "export function Gadget(props: { a: string }) { return null; }\n").expect("rename");
    let first = session.update_file(&widget);
    assert_eq!((first.updated_keys, first.removed_keys), (vec!["Gadget".to_string()], vec!["Widget".to_string()]));

    std::fs::write(&widget, "export const gadget = 1;\n").expect("stop being a component");
    let second = session.update_file(&widget);
    assert_eq!((second.updated_keys, second.removed_keys), (vec![], vec!["Gadget".to_string()]));
    assert!(second.revision > first.revision, "revisions increase: {} then {}", first.revision, second.revision);
}

/// The strings in a JSON array.
fn strings(array: &serde_json::Value) -> impl Iterator<Item = &str> {
    array.as_array().unwrap().iter().map(|id| id.as_str().unwrap())
}

/// The ids of the prop sets and omitted-name lists a canonical component JSON refers to.
fn referenced_tables(components: &[&serde_json::Value]) -> (Vec<String>, Vec<String>) {
    let sets = components.iter().flat_map(|c| strings(&c["props"])).map(str::to_owned).collect();
    let lists = components
        .iter()
        .flat_map(|c| c["inheritance"].as_array().unwrap())
        .map(|layer| layer["omitted"].as_str().unwrap().to_owned())
        .collect();
    (sets, lists)
}

/// The prop ids a canonical component JSON refers to, through `tables`' prop sets.
fn referenced_ids(tables: &serde_json::Value, components: &[&serde_json::Value]) -> std::collections::BTreeSet<String> {
    let (sets, _) = referenced_tables(components);
    let in_sets = sets.iter().flat_map(|set| tables["propSets"][set].as_object().unwrap().values());
    let notable = components.iter().flat_map(|c| c["notableInherited"].as_object().unwrap().values());
    in_sets.chain(notable).map(|id| id.as_str().unwrap().to_owned()).collect()
}

/// A component's prop id for `name`, through the prop sets of `output`.
fn prop_id(output: &serde_json::Value, key: &str, name: &str) -> serde_json::Value {
    strings(&output["components"][key]["props"])
        .find_map(|set| output["propSets"][set].get(name))
        .cloned()
        .unwrap_or(serde_json::Value::Null)
}

/// What a client does with an update's JSON: drop removed keys, set updated ones, merge the update's tables, then drop
/// the table entries nothing refers to any more.
fn apply_canonical_update(output: &mut serde_json::Value, update: &serde_json::Value) {
    let components = output["components"].as_object_mut().unwrap();
    for key in update["removedKeys"].as_array().unwrap() {
        components.remove(key.as_str().unwrap());
    }
    let updated = update["updatedKeys"].as_array().unwrap().iter().zip(update["updatedComponents"].as_array().unwrap());
    for (key, component) in updated {
        components.insert(key.as_str().unwrap().to_owned(), component.clone());
    }
    let current: Vec<serde_json::Value> = components.values().cloned().collect();
    let enums = output["enums"].as_object_mut().unwrap();
    for name in update["removedEnums"].as_array().unwrap() {
        enums.remove(name.as_str().unwrap());
    }
    for (name, entries) in update["updatedEnums"].as_object().unwrap() {
        enums.insert(name.clone(), entries.clone());
    }
    let current: Vec<&serde_json::Value> = current.iter().collect();
    let (sets, mut lists) = referenced_tables(&current);
    lists.extend(
        output["diagnostics"].as_array().unwrap().iter().filter_map(|d| d["affects"].as_str().map(str::to_owned)),
    );
    for table in ["props", "propSets", "nameLists"] {
        output[table].as_object_mut().unwrap().extend(update[table].as_object().unwrap().clone());
    }
    output["propSets"].as_object_mut().unwrap().retain(|id, _| sets.contains(id));
    output["nameLists"].as_object_mut().unwrap().retain(|id, _| lists.contains(id));
    let referenced = referenced_ids(output, &current);
    output["props"].as_object_mut().unwrap().retain(|id, _| referenced.contains(id));
}

#[test]
fn an_updates_props_are_exactly_the_ones_its_components_refer_to_and_applying_it_matches_the_session() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
    let base = dir.join("Base.tsx");
    std::fs::write(&base, "export interface BaseProps { label: string; size?: 'sm' | 'lg'; }\n").expect("write Base");
    for name in ["Button", "Chip"] {
        let source = format!(
            "import {{ BaseProps }} from './Base';\n\
             export function {name}(props: BaseProps & {{ only{name}?: boolean }}) {{ return null; }}\n"
        );
        std::fs::write(dir.join(format!("{name}.tsx")), source).expect("write component");
    }
    let session = WatchSession::new(PipelineOptions { src_dirs: vec![dir], ..Default::default() });
    let mut client = serde_json::to_value(session.initialize()).unwrap();
    let label = |output: &serde_json::Value, key: &str| prop_id(output, key, "label");
    assert_eq!(label(&client, "Button"), label(&client, "Chip"), "an inherited prop has one id: {client:#}");

    std::fs::write(&base, "export interface BaseProps { label: string; tone?: 'info' | 'warn'; }\n")
        .expect("edit Base");
    let update = serde_json::to_value(session.update_file(&base)).unwrap();

    assert_eq!(update["updatedKeys"], serde_json::json!(["Button", "Chip"]));
    let carried: std::collections::BTreeSet<String> = update["props"].as_object().unwrap().keys().cloned().collect();
    let updated = update["updatedComponents"].as_array().unwrap().iter().collect::<Vec<_>>();
    assert_eq!(carried, referenced_ids(&update, &updated));
    let carried_sets: std::collections::BTreeSet<&String> = update["propSets"].as_object().unwrap().keys().collect();
    let referenced_sets: std::collections::BTreeSet<String> = referenced_tables(&updated).0.into_iter().collect();
    assert_eq!(carried_sets, referenced_sets.iter().collect());

    apply_canonical_update(&mut client, &update);
    let session_now = serde_json::to_value(session.snapshot()).unwrap();
    assert_eq!(client["components"], session_now["components"]);
    assert_eq!(client["props"], session_now["props"]);
    assert_eq!(client["propSets"], session_now["propSets"]);
    assert_eq!(client["nameLists"], session_now["nameLists"]);
}

#[test]
fn editing_a_file_a_shared_interface_chain_reads_re_resolves_every_component_that_shares_it() {
    // One of Button and Chip reuses the other's resolution of Base; both must still follow tone.ts and match a cold run.
    let (tmp, options) = write_project(&[
        ("tone.ts", "export type Tone = 'info' | 'warn';\n"),
        ("base.ts", "import type { Tone } from './tone';\nexport interface Base { tone?: Tone }\n"),
        (
            "Comp.tsx",
            "import type { Base } from './base';\ninterface ButtonProps extends Base { a?: string }\n\
             interface ChipProps extends Base { b?: string }\n\
             export function Button(props: ButtonProps) { return null; }\n\
             export function Chip(props: ChipProps) { return null; }\n",
        ),
    ]);
    let session = WatchSession::new(options.clone());
    let _initial = session.initialize();

    let tone = Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path().join("tone.ts")).unwrap()).unwrap();
    std::fs::write(&tone, "export type Tone = 'info' | 'warn' | 'error';\n").unwrap();
    let update = session.update_file(&tone);

    assert_eq!(update.updated_keys, vec!["Button".to_owned(), "Chip".to_owned()]);
    assert_eq!(visible(&session.snapshot()), visible(&crate::pipeline::extract(&options)));
}

#[test]
fn editing_a_recipe_updates_the_props_its_mapped_type_lists() {
    let (tmp, options) = write_project(&[
        ("recipes.ts", crate::pipeline::tests::RECIPES),
        (
            "Button.tsx",
            "import type { RecipeProps } from './recipes';\n\
             export interface ButtonProps extends RecipeProps<'button'> {}\n\
             export function Button(props: ButtonProps) { return <button />; }\n",
        ),
    ]);
    let session = WatchSession::new(options.clone());
    let _initial = session.initialize();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path()).unwrap()).unwrap();
    let recipes = root.join("recipes.ts");

    let edited = crate::pipeline::tests::RECIPES.replace(
        "variant?: \"solid\" | \"outline\" | undefined;",
        "variant?: \"solid\" | \"outline\" | undefined;\n  shape?: \"square\" | undefined;",
    );
    std::fs::write(&recipes, edited).unwrap();
    let update = session.update_file(&recipes);

    assert_eq!(update.updated_keys, vec!["Button".to_owned()]);
    let snapshot = session.snapshot();
    let props: Vec<&String> = snapshot.components["Button"].props.keys().collect();
    assert_eq!(props, ["recipe", "shape", "size", "variant"]);
    assert_eq!(visible(&session.snapshot()), visible(&crate::pipeline::extract(&options)));
}

#[test]
fn editing_a_wrapper_callees_result_type_updates_the_components_it_builds() {
    let (tmp, options) = write_project(&[
        ("core/factory.tsx", crate::pipeline::tests::CALLEE_FACTORY),
        ("core/index.ts", "export * from './factory';\n"),
        (
            "Button.tsx",
            "import { factory, Factory } from './core';\nexport interface ButtonProps { label: string }\n\
             export type ButtonFactory = Factory<{ props: ButtonProps }>;\n\
             export const Button = factory<ButtonFactory>((props) => <button>{props.label}</button>);\n",
        ),
    ]);
    // The expanded view (ADR 0028 relevance 'all'): every resolved prop is a row.
    let options =
        PipelineOptions { collapse_inherited_props: crate::pipeline::CollapseInheritedProps::None, ..options };
    let session = WatchSession::new(options.clone());
    let _initial = session.initialize();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path()).unwrap()).unwrap();
    let factory = root.join("core/factory.tsx");

    let edited =
        crate::pipeline::tests::CALLEE_FACTORY.replace("component?: any;", "component?: any;\n    unstyled?: boolean;");
    std::fs::write(&factory, edited).unwrap();
    let update = session.update_file(&factory);

    assert_eq!(update.updated_keys, vec!["Button".to_owned()]);
    let snapshot = session.snapshot();
    let props: Vec<&String> = snapshot.components["Button"].props.keys().collect();
    assert_eq!(props, ["component", "label", "ref", "renderRoot", "unstyled"]);
    assert_eq!(visible(&session.snapshot()), visible(&crate::pipeline::extract(&options)));
}

/// Waits for the revision behind `weak` to be freed: the session frees a replaced revision on another thread.
fn assert_freed_soon(weak: &std::sync::Weak<crate::pipeline::revision::Revision>, what: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while weak.upgrade().is_some() {
        assert!(std::time::Instant::now() < deadline, "{what}: the replaced revision was never freed");
        thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_revision_replaced_by_update_file_is_freed_once_nobody_holds_it() {
    let (_tmp, widget, options) = widget_project("export function Widget(props: { a: string }) { return null; }\n");
    let session = WatchSession::new(options);
    let _ignored = session.initialize();
    let replaced = Arc::downgrade(&session.current.load_full().unwrap());

    std::fs::write(&widget, "export function Widget(props: { a: string; bb?: number }) { return null; }\n").unwrap();
    let update = session.update_file(&widget);

    assert_eq!(update.revision, 2);
    assert_freed_soon(&replaced, "update_file");
    assert_matches_cold(&session);
}

#[test]
fn a_revision_replaced_by_ensure_fresh_is_freed_once_nobody_holds_it() {
    let (_tmp, widget, options) = widget_project("export function Widget(props: { a: string }) { return null; }\n");
    let other = widget.with_file_name("Other.tsx");
    let session = fresh_session(&options);
    let replaced = Arc::downgrade(&session.current.load_full().unwrap());

    // Two changed files make `ensure_fresh` build an intermediate revision as well as the published one.
    std::fs::write(&widget, "export function Widget(props: { a: string; bb?: number }) { return null; }\n").unwrap();
    std::fs::write(&other, "export function Other(props: { c: boolean }) { return null; }\n").unwrap();
    let update = session.ensure_fresh();

    assert!(update.revision > 1);
    assert_freed_soon(&replaced, "ensure_fresh");
    assert_matches_cold(&session);
}

#[test]
fn component_in_never_crosses_revisions_under_duplicate_name_churn() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    for lazy in [false, true] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let a_path = src.join("A.tsx");
        let b_path = src.join("B.tsx");
        std::fs::write(&b_path, "export function Button(props: { b: string }) { return null; }\n").unwrap();

        let options =
            PipelineOptions { src_dirs: vec![src.clone()], cache_dir: Some(root.join("cache")), ..Default::default() };
        let session = Arc::new(if lazy { WatchSession::lazy(options) } else { WatchSession::new(options) });
        let _ignored = session.initialize();

        let done = Arc::new(AtomicBool::new(false));
        let wrong = Arc::new(AtomicUsize::new(0));
        let missing = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(9));

        let readers: Vec<_> = (0..8)
            .map(|_| {
                let session = Arc::clone(&session);
                let b_path = b_path.clone();
                let done = Arc::clone(&done);
                let wrong = Arc::clone(&wrong);
                let missing = Arc::clone(&missing);
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    while !done.load(Ordering::Relaxed) {
                        match session.component_in(&b_path, "Button") {
                            Some(answer) => {
                                if answer.entry.file_path != b_path || !answer.entry.props.contains_key("b") {
                                    wrong.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            None => {
                                missing.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                })
            })
            .collect();

        start.wait();
        for _ in 0..150 {
            std::fs::write(&a_path, "export function Button(props: { a: number }) { return null; }\n").unwrap();
            let _ = session.update_file(&a_path);
            std::fs::remove_file(&a_path).unwrap();
            let _ = session.update_file(&a_path);
        }
        done.store(true, Ordering::Relaxed);
        for reader in readers {
            reader.join().unwrap();
        }
        assert_eq!(wrong.load(Ordering::Relaxed), 0, "lazy={lazy}: component_in returned another file's component");
        assert_eq!(missing.load(Ordering::Relaxed), 0, "lazy={lazy}: component_in missed unchanged B.tsx");
    }
}

#[test]
fn explicit_tsconfig_outside_source_ancestry_invalidates_watch_sessions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("configs")).unwrap();
    let config = root.join("configs/tsconfig.json");
    std::fs::write(&config, r#"{ "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/a.ts"] } } }"#)
        .unwrap();
    std::fs::write(root.join("src/a.ts"), "export interface Props { a: string }\n").unwrap();
    std::fs::write(root.join("src/b.ts"), "export interface Props { b: number }\n").unwrap();
    std::fs::write(
        root.join("src/Button.tsx"),
        "import type { Props } from '@props';\nexport function Button(props: Props) { return null; }\n",
    )
    .unwrap();
    let options = PipelineOptions {
        src_dirs: vec![root.join("src")],
        tsconfig_path: Some(config.clone()),
        cache_dir: Some(root.join("cache")),
        ..Default::default()
    };

    let uninit = WatchSession::new(options.clone());
    assert!(uninit.is_resolution_config(&config));
    assert!(uninit.resolution_config_files().contains(&config));

    let watched = WatchSession::new(options.clone());
    drop(watched.initialize());
    let polled = fresh_session(&options);
    let lazy = WatchSession::lazy(options.clone());
    drop(lazy.initialize());
    assert_eq!(lazy.component("Button").unwrap().entry.props.keys().collect::<Vec<_>>(), ["a"]);

    std::fs::write(&config, r#"{ "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/b.ts"] } } }"#)
        .unwrap();

    let update = watched.update_file(&config);
    assert_eq!(update.updated_keys, ["Button"]);
    assert_eq!(watched.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["b"]);
    assert_matches_cold(&watched);

    let polled_update = polled.ensure_fresh();
    assert_eq!(polled_update.updated_keys, ["Button"]);
    assert_eq!(polled.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["b"]);
    assert_matches_cold(&polled);

    let lazy_update = lazy.update_file(&config);
    assert_eq!(lazy_update.updated_keys, ["Button"]);
    assert_eq!(lazy.component("Button").unwrap().entry.props.keys().collect::<Vec<_>>(), ["b"]);
}

#[test]
fn extended_tsconfig_with_arbitrary_name_invalidates_watch_sessions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("configs")).unwrap();
    let leaf = root.join("configs/paths.json");
    let mid = root.join("configs/base.json");
    std::fs::write(root.join("tsconfig.json"), r#"{ "extends": "./configs/base.json" }"#).unwrap();
    std::fs::write(&mid, r#"{ "extends": "./paths.json" }"#).unwrap();
    std::fs::write(&leaf, r#"{ "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/a.ts"] } } }"#)
        .unwrap();
    std::fs::write(root.join("src/a.ts"), "export interface Props { a: string }\n").unwrap();
    std::fs::write(root.join("src/b.ts"), "export interface Props { b: number }\n").unwrap();
    std::fs::write(
        root.join("src/Button.tsx"),
        "import type { Props } from '@props';\nexport function Button(props: Props) { return null; }\n",
    )
    .unwrap();
    let options =
        PipelineOptions { src_dirs: vec![root.join("src")], cache_dir: Some(root.join("cache")), ..Default::default() };

    let watched = WatchSession::new(options.clone());
    assert!(watched.is_resolution_config(&leaf));
    assert!(watched.resolution_config_files().contains(&mid));
    assert!(watched.resolution_config_files().contains(&leaf));
    drop(watched.initialize());
    assert_eq!(watched.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["a"]);
    let polled = fresh_session(&options);

    std::fs::write(&leaf, r#"{ "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/b.ts"] } } }"#)
        .unwrap();

    let update = watched.update_file(&leaf);
    assert_eq!(update.updated_keys, ["Button"]);
    assert_eq!(watched.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["b"]);
    assert_matches_cold(&watched);

    let polled_update = polled.ensure_fresh();
    assert_eq!(polled_update.updated_keys, ["Button"]);
    assert_eq!(polled.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["b"]);
    assert_matches_cold(&polled);
}

#[test]
fn transitive_project_references_and_their_extended_configs_invalidate_watch_sessions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
    std::fs::create_dir_all(root.join("src/nested")).unwrap();
    std::fs::create_dir_all(root.join("configs")).unwrap();
    let leaf = root.join("configs/paths.json");
    let app_config = root.join("src/nested/tsconfig.app.json");
    std::fs::write(root.join("tsconfig.json"), r#"{ "files": [], "references": [{ "path": "./src/nested" }] }"#)
        .unwrap();
    std::fs::write(
        root.join("src/nested/tsconfig.json"),
        r#"{ "files": [], "references": [{ "path": "./tsconfig.app.json" }] }"#,
    )
    .unwrap();
    std::fs::write(&app_config, r#"{ "extends": "../../configs/paths.json", "include": ["./**/*"] }"#).unwrap();
    std::fs::write(&leaf, r#"{ "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/nested/a.ts"] } } }"#)
        .unwrap();
    std::fs::write(root.join("src/nested/a.ts"), "export interface Props { a: string }\n").unwrap();
    std::fs::write(root.join("src/nested/b.ts"), "export interface Props { b: number }\n").unwrap();
    std::fs::write(
        root.join("src/nested/Button.tsx"),
        "import type { Props } from '@props';\nexport function Button(props: Props) { return null; }\n",
    )
    .unwrap();
    let options =
        PipelineOptions { src_dirs: vec![root.join("src")], cache_dir: Some(root.join("cache")), ..Default::default() };

    let watched = WatchSession::new(options);
    assert!(watched.is_resolution_config(&app_config));
    assert!(watched.is_resolution_config(&leaf));
    assert!(watched.resolution_config_files().contains(&leaf));
    drop(watched.initialize());
    assert_eq!(watched.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["a"]);

    std::fs::write(&leaf, r#"{ "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/nested/b.ts"] } } }"#)
        .unwrap();
    let update = watched.update_file(&leaf);
    assert_eq!(update.updated_keys, ["Button"]);
    assert_eq!(watched.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["b"]);
    assert_matches_cold(&watched);
}

#[test]
fn extended_tsconfig_in_node_modules_gitignored_or_excluded_dir_under_src_is_watched_and_polled() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/@scope/tsconfig")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/unrelated")).unwrap();
    std::fs::create_dir_all(root.join(".svelte-kit")).unwrap();
    std::fs::create_dir_all(root.join("excluded-configs")).unwrap();
    std::fs::write(root.join(".gitignore"), ".svelte-kit/\n").unwrap();

    let nm_base = root.join("node_modules/@scope/tsconfig/tsconfig.base.json");
    let unrelated_nm = root.join("node_modules/unrelated/tsconfig.json");
    let ignored_base = root.join(".svelte-kit/tsconfig.json");
    let excluded_base = root.join("excluded-configs/tsconfig.base.json");

    std::fs::write(&unrelated_nm, "{}").unwrap();
    std::fs::write(
        &nm_base,
        r#"{ "compilerOptions": { "baseUrl": "../../..", "paths": { "@props": ["src/a.ts"] } } }"#,
    )
    .unwrap();
    std::fs::write(
        &ignored_base,
        r#"{ "extends": "../node_modules/@scope/tsconfig/tsconfig.base.json", "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/a.ts"] } } }"#,
    )
    .unwrap();
    std::fs::write(
        &excluded_base,
        r#"{ "extends": "../.svelte-kit/tsconfig.json", "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/a.ts"] } } }"#,
    )
    .unwrap();
    std::fs::write(root.join("tsconfig.json"), r#"{ "extends": "./excluded-configs/tsconfig.base.json" }"#).unwrap();

    std::fs::write(root.join("src/a.ts"), "export interface Props { a: string }\n").unwrap();
    std::fs::write(root.join("src/b.ts"), "export interface Props { b: number }\n").unwrap();
    std::fs::write(
        root.join("src/Button.tsx"),
        "import type { Props } from '@props';\nexport function Button(props: Props) { return null; }\n",
    )
    .unwrap();

    // Project root itself is in `src_dirs`, with `excluded-configs/` in `exclude_patterns`.
    let options = PipelineOptions {
        src_dirs: vec![root.clone()],
        exclude_patterns: vec!["excluded-configs/".to_string()],
        cache_dir: Some(root.join("cache")),
        ..Default::default()
    };

    let watched = WatchSession::new(options.clone());
    // Before `initialize()`, host watchers must receive all three excluded/ignored/node_modules configs,
    // while standard-named `root/tsconfig.json` stays watched with `src_dirs` and unrelated `node_modules` is skipped.
    let pre_init_configs = watched.resolution_config_files();
    for expected in [&nm_base, &ignored_base, &excluded_base] {
        assert!(watched.is_resolution_config(expected), "expected is_resolution_config({expected})");
        assert!(pre_init_configs.contains(expected), "expected resolution_config_files() to contain {expected}");
    }
    assert!(!watched.is_resolution_config(&unrelated_nm));
    assert!(!pre_init_configs.contains(&unrelated_nm));
    assert!(!pre_init_configs.contains(&root.join("tsconfig.json")));

    drop(watched.initialize());
    let post_init_configs = watched.resolution_config_files();
    for expected in [&nm_base, &ignored_base, &excluded_base] {
        assert!(post_init_configs.contains(expected), "post-init resolution_config_files() missing {expected}");
    }
    assert_eq!(watched.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["a"]);
    let polled = fresh_session(&options);

    // 1. Edit the extended tsconfig in `exclude_patterns`.
    std::fs::write(
        &excluded_base,
        r#"{ "extends": "../.svelte-kit/tsconfig.json", "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/b.ts"] } } }"#,
    )
    .unwrap();
    assert_eq!(watched.update_file(&excluded_base).updated_keys, ["Button"]);
    assert_eq!(polled.ensure_fresh().updated_keys, ["Button"]);
    assert_eq!(polled.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["b"]);

    // 2. Delegate `paths` to the gitignored `.svelte-kit/tsconfig.json` and edit it.
    std::fs::write(&excluded_base, r#"{ "extends": "../.svelte-kit/tsconfig.json" }"#).unwrap();
    assert_eq!(watched.update_file(&excluded_base).updated_keys, ["Button"]);
    assert_eq!(polled.ensure_fresh().updated_keys, ["Button"]);
    assert_eq!(polled.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["a"]);

    std::fs::write(
        &ignored_base,
        r#"{ "extends": "../node_modules/@scope/tsconfig/tsconfig.base.json", "compilerOptions": { "baseUrl": "..", "paths": { "@props": ["src/b.ts"] } } }"#,
    )
    .unwrap();
    assert_eq!(watched.update_file(&ignored_base).updated_keys, ["Button"]);
    assert_eq!(polled.ensure_fresh().updated_keys, ["Button"]);
    assert_eq!(polled.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["b"]);

    // 3. Delegate `paths` to the `node_modules/` extended tsconfig and edit it.
    std::fs::write(&ignored_base, r#"{ "extends": "../node_modules/@scope/tsconfig/tsconfig.base.json" }"#).unwrap();
    assert_eq!(watched.update_file(&ignored_base).updated_keys, ["Button"]);
    assert_eq!(polled.ensure_fresh().updated_keys, ["Button"]);
    assert_eq!(polled.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["a"]);

    std::fs::write(
        &nm_base,
        r#"{ "compilerOptions": { "baseUrl": "../../..", "paths": { "@props": ["src/b.ts"] } } }"#,
    )
    .unwrap();
    assert_eq!(watched.update_file(&nm_base).updated_keys, ["Button"]);
    assert_eq!(polled.ensure_fresh().updated_keys, ["Button"]);
    assert_eq!(polled.snapshot().components["Button"].props.keys().collect::<Vec<_>>(), ["b"]);
    assert_matches_cold(&watched);
    assert_matches_cold(&polled);
}

#[test]
fn editing_ignore_files_reconciles_discovery_in_eager_and_lazy_sessions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().expect("canonicalize")).expect("utf8");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let gitignore = root.join(".gitignore");
    std::fs::write(&gitignore, "# none\n").unwrap();
    std::fs::write(root.join("src/Button.tsx"), "export function Button(props: { label: string }) { return null; }\n")
        .unwrap();
    let options =
        PipelineOptions { src_dirs: vec![root.join("src")], cache_dir: Some(root.join("cache")), ..Default::default() };

    let eager_watched = WatchSession::new(options.clone());
    assert!(eager_watched.is_resolution_config(&gitignore));
    assert!(eager_watched.resolution_config_files().contains(&gitignore));
    drop(eager_watched.initialize());
    let eager_polled = fresh_session(&options);
    let lazy_watched = WatchSession::lazy(options.clone());
    drop(lazy_watched.initialize());
    let lazy_polled = WatchSession::lazy(options.clone());
    drop(lazy_polled.initialize());
    let _ = lazy_polled.ensure_fresh();

    assert_eq!(eager_watched.snapshot().components.keys().collect::<Vec<_>>(), ["Button"]);
    assert_eq!(lazy_watched.component_keys(), ["Button"]);

    // Ignore Button.tsx via .gitignore.
    std::fs::write(&gitignore, "src/Button.tsx\n").unwrap();

    let ew = eager_watched.update_file(&gitignore);
    assert_eq!(ew.removed_keys, ["Button"]);
    assert!(eager_watched.snapshot().components.is_empty());
    assert_matches_cold(&eager_watched);

    let ep = eager_polled.ensure_fresh();
    assert_eq!(ep.removed_keys, ["Button"]);
    assert!(eager_polled.snapshot().components.is_empty());
    assert_matches_cold(&eager_polled);

    let lw = lazy_watched.update_file(&gitignore);
    assert_eq!(lw.removed_keys, ["Button"]);
    assert!(lazy_watched.component_keys().is_empty());
    assert!(lazy_watched.component("Button").is_none());

    let lp = lazy_polled.ensure_fresh();
    assert_eq!(lp.removed_keys, ["Button"]);
    assert!(lazy_polled.component_keys().is_empty());
    assert!(lazy_polled.component("Button").is_none());

    // Un-ignore Button.tsx via .gitignore.
    std::fs::write(&gitignore, "# none\n").unwrap();

    let ew = eager_watched.update_file(&gitignore);
    assert_eq!(ew.updated_keys, ["Button"]);
    assert_matches_cold(&eager_watched);

    let ep = eager_polled.ensure_fresh();
    assert_eq!(ep.updated_keys, ["Button"]);
    assert_matches_cold(&eager_polled);

    let lw = lazy_watched.update_file(&gitignore);
    assert_eq!(lw.updated_keys, ["Button"]);
    assert_eq!(lazy_watched.component_keys(), ["Button"]);
    assert_eq!(lazy_watched.component("Button").unwrap().entry.props.keys().collect::<Vec<_>>(), ["label"]);

    let lp = lazy_polled.ensure_fresh();
    assert_eq!(lp.updated_keys, ["Button"]);
    assert_eq!(lazy_polled.component_keys(), ["Button"]);
    assert_eq!(lazy_polled.component("Button").unwrap().entry.props.keys().collect::<Vec<_>>(), ["label"]);

    // An inner `.ignore` with `*` (which ignores itself) still triggers rebuild via ensure_fresh.
    let inner_ignore = root.join("src/.ignore");
    std::fs::write(&inner_ignore, "*\n").unwrap();
    let ep = eager_polled.ensure_fresh();
    assert_eq!(ep.removed_keys, ["Button"]);
    assert_matches_cold(&eager_polled);

    std::fs::write(&inner_ignore, "# unignore\n").unwrap();
    let ep = eager_polled.ensure_fresh();
    assert_eq!(ep.updated_keys, ["Button"]);
    assert_matches_cold(&eager_polled);
}

#[test]
fn enum_only_edit_surfaces_in_serialized_delta_and_matches_snapshot_replay() {
    let (tmp, options) = write_project(&[
        ("Size.ts", "export enum Size { Small = \"sm\" }\n"),
        ("Button.tsx", "export function Button(props: { label: string }) { return null; }\n"),
    ]);
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(tmp.path()).unwrap()).unwrap();
    let size_file = root.join("Size.ts");

    let session = WatchSession::new(options.clone());
    let mut client = serde_json::to_value(session.initialize()).unwrap();
    let polled = fresh_session(&options);

    // Modify existing enum (no component changes).
    std::fs::write(&size_file, "export enum Size { Large = \"lg\" }\n").unwrap();
    let update = session.update_file(&size_file);
    let update_json: serde_json::Value =
        serde_json::from_str(&crate::pipeline::incremental_update_to_json(&update).unwrap()).unwrap();
    assert_eq!(update_json["updatedKeys"], serde_json::json!([]));
    assert_eq!(update_json["removedKeys"], serde_json::json!([]));
    assert_eq!(
        update_json["updatedEnums"],
        serde_json::json!({ "Size": [{ "name": "Large", "value": "lg", "description": "" }] })
    );
    assert_eq!(update_json["removedEnums"], serde_json::json!([]));
    apply_canonical_update(&mut client, &update_json);
    assert_eq!(client["enums"], serde_json::to_value(session.snapshot()).unwrap()["enums"]);
    assert_matches_cold(&session);

    // Same delta through ensure_fresh (output_delta path).
    let polled_update = polled.ensure_fresh();
    assert_eq!(polled_update.updated_enums, update.updated_enums);
    assert_eq!(polled_update.removed_enums, update.removed_enums);

    // Add a second enum: only the new enum is in updatedEnums.
    std::fs::write(&size_file, "export enum Size { Large = \"lg\" }\nexport enum Tone { Info = \"info\" }\n").unwrap();
    let update = session.update_file(&size_file);
    let update_json: serde_json::Value =
        serde_json::from_str(&crate::pipeline::incremental_update_to_json(&update).unwrap()).unwrap();
    assert_eq!(update_json["updatedEnums"].as_object().unwrap().keys().collect::<Vec<_>>(), ["Tone"]);
    assert_eq!(update_json["removedEnums"], serde_json::json!([]));
    apply_canonical_update(&mut client, &update_json);
    assert_eq!(client["enums"], serde_json::to_value(session.snapshot()).unwrap()["enums"]);

    // Remove Size: reported in removedEnums.
    std::fs::write(&size_file, "export enum Tone { Info = \"info\" }\n").unwrap();
    let update = session.update_file(&size_file);
    let update_json: serde_json::Value =
        serde_json::from_str(&crate::pipeline::incremental_update_to_json(&update).unwrap()).unwrap();
    assert_eq!(update_json["updatedEnums"], serde_json::json!({}));
    assert_eq!(update_json["removedEnums"], serde_json::json!(["Size"]));
    apply_canonical_update(&mut client, &update_json);
    assert_eq!(client["enums"], serde_json::to_value(session.snapshot()).unwrap()["enums"]);
    assert_matches_cold(&session);
}

/// A file whose parse panics degrades, in an edit as in a cold run, to a per-file diagnostic: the session keeps its
/// other components and the file declares nothing (sibling of
/// `a_panic_during_parse_phase_degrades_to_a_diagnostic_not_a_crash`).
#[test]
fn an_edit_whose_parse_panics_degrades_to_a_diagnostic_in_both_modes() {
    for lazy in [false, true] {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
        let sentinel = root.join(crate::pipeline::PARSE_PANIC_TEST_SENTINEL);
        std::fs::write(root.join("Button.tsx"), "export function Button(props: { label: string }) { return null; }\n")
            .unwrap();
        let options =
            PipelineOptions { src_dirs: vec![root.clone()], cache_dir: Some(root.join("cache")), ..Default::default() };
        let session = if lazy { WatchSession::lazy(options) } else { WatchSession::new(options) };
        drop(session.initialize());

        std::fs::write(&sentinel, "export function Other(props: { size: number }) { return null; }\n").unwrap();
        let update = session.update_file(&sentinel);

        let panics: Vec<_> = update.diagnostics.iter().map(|d| (&d.code, d.message.as_str())).collect();
        let message = format!("parse:{sentinel} panicked: simulated parse-phase panic (test-only sentinel)");
        assert_eq!(panics, [(&crate::types::DiagnosticCode::InternalPanic, message.as_str())], "lazy: {lazy}");
        assert_eq!(session.component_keys(), ["Button"], "lazy: {lazy}");
    }
}

/// A content hash is recorded for a file whose modification time is too recent to tell edits apart. Once the file is
/// older than that, the hash no longer tells anything and is dropped, so `ensure_fresh` stops reading the file.
#[test]
fn a_recorded_content_hash_ends_once_the_modification_time_is_old_enough_to_tell_edits_apart() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
    let file = root.join("Button.tsx");
    let write_modified = |source: &str, age: Duration| {
        std::fs::write(&file, source).unwrap();
        let modified = SystemTime::now() - age;
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    };
    write_modified("export function Button(props: { a: string }) { return null; }\n", Duration::from_secs(3600));
    let options =
        PipelineOptions { src_dirs: vec![root.clone()], cache_dir: Some(root.join("cache")), ..Default::default() };
    let session = WatchSession::new(options);
    drop(session.initialize());
    let recorded = |session: &WatchSession| {
        let writer = session.writer.lock().unwrap();
        writer.stamps.as_ref().and_then(|stamps| stamps.files.get(&file).copied())
    };
    let hash_of = |stamp: Option<super::Stamp>| match stamp {
        Some(super::Stamp::Present { hash, .. }) => Some(hash.is_some()),
        _ => None,
    };

    drop(session.ensure_fresh());
    assert_eq!(hash_of(recorded(&session)), Some(false), "an hour-old file is told apart by its modification time");

    write_modified("export function Button(props: { b: string }) { return null; }\n", Duration::ZERO);
    drop(session.ensure_fresh());
    assert_eq!(hash_of(recorded(&session)), Some(true), "a file written just now is told apart by its contents");

    write_modified("export function Button(props: { c: string }) { return null; }\n", Duration::from_secs(3600));
    drop(session.ensure_fresh());
    assert_eq!(hash_of(recorded(&session)), Some(false), "an hour-old file is told apart by its modification time");
    assert_eq!(
        session.component("Button").map(|a| a.entry.props.keys().cloned().collect::<Vec<_>>()),
        Some(vec!["c".to_owned()])
    );
}

/// A session's cold pass fans out on rayon's global pool, as `extract`'s does; that pool must be the big-stack one, or
/// every file parsed in a Storybook, Vite or watch session spawns a 4 GiB thread of its own. nextest runs each test in
/// its own process, so no other test has set the global pool up first.
#[test]
fn a_session_parses_on_the_big_stack_pool() {
    let session = WatchSession::new(PipelineOptions::default());
    let name = rayon::join(|| std::thread::current().name().map(str::to_owned), || ()).0;
    drop(session);
    assert!(name.as_deref().is_some_and(|name| name.starts_with("caliper-worker-")), "got {name:?}");
}
