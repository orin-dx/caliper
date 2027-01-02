#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::print_stderr)]
//! A warm checker kept across edits (ADR 0026 S6), against the built-in checker.
//!
//! An edit the session announces is read from the kept snapshot brought up to date; one nobody announces is found
//! before the checker answers from the old text, and the answer comes from the disk with a warning naming the file.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use caliper_docgen_core::pipeline::{ComponentAnswer, PipelineOptions, WatchSession};
use caliper_docgen_core::types::semantic::{SemanticOutcome, SemanticProvider, SemanticTarget, SourceChange};
use caliper_docgen_core::types::{DiagnosticSeverity, ExtractionOutput};
use caliper_docgen_semantic::{OnDemand, OnDemandConfig, Snapshots, targets_of};
use camino::Utf8PathBuf;

const BUTTON: &str = "import type { Shared } from \"./shared\";\nexport function Button(props: Shared & { label: string }) { return null; }\n";
const CARD: &str = "export function Card(props: { title: string }) { return null; }\n";

fn shared(version: usize) -> String {
    format!("export interface Shared {{ shared{version}: string }}\n")
}

struct Project {
    _dir: tempfile::TempDir,
    root: Utf8PathBuf,
}

impl Project {
    /// `Button.tsx`, which takes its props from `shared.ts`, `Card.tsx` and the `tsconfig.json`, all written an hour ago:
    /// a stamp taken within two seconds of an edit cannot tell it from the next, and a checker reads such a file again
    /// unasked. A copied `tsconfig.json` would keep its fresh mtime on Linux and make the first `ensure_fresh` rebuild.
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("Watch").tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
        let fixture = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/project/tsconfig.json");
        let project = Self { _dir: dir, root };
        for (name, text) in [
            ("tsconfig.json", std::fs::read_to_string(fixture).unwrap()),
            ("Button.tsx", BUTTON.to_string()),
            ("Card.tsx", CARD.to_string()),
            ("shared.ts", shared(0)),
        ] {
            project.write_settled(name, &text);
        }
        project
    }

    fn file(&self, name: &str) -> Utf8PathBuf {
        self.root.join(name)
    }

    fn write_settled(&self, name: &str, text: &str) {
        std::fs::write(self.file(name), text).unwrap();
        let file = std::fs::File::options().write(true).open(self.file(name)).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
    }

    fn checker(&self) -> Arc<OnDemand> {
        let mut config = OnDemandConfig::new(self.root.clone());
        config.tsconfig = Some(self.file("tsconfig.json"));
        config.request_timeout = Duration::from_secs(60);
        Arc::new(OnDemand::new(config))
    }

    fn structural(&self) -> ExtractionOutput {
        caliper_docgen_core::pipeline::extract(&PipelineOptions {
            src_dirs: vec![self.root.clone()],
            ..PipelineOptions::default()
        })
    }
}

fn target(output: &ExtractionOutput, name: &str) -> SemanticTarget {
    targets_of(output).into_iter().find(|target| target.display_name == name).unwrap()
}

fn ask(checker: &OnDemand, target: SemanticTarget) -> SemanticOutcome {
    let outcome = checker.request(vec![target]).recv_timeout(Duration::from_secs(60)).expect("the checker answers");
    // The kept snapshot's files are stamped after the reply; an empty request queued behind it returns once they are.
    drop(checker.request(Vec::new()).recv_timeout(Duration::from_secs(60)));
    outcome
}

fn prop_names(outcome: &SemanticOutcome) -> Vec<&str> {
    outcome.components[0].props.iter().map(|prop| prop.name.as_str()).collect()
}

fn warnings(outcome: &SemanticOutcome) -> Vec<&str> {
    outcome
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Warning)
        .map(|diagnostic| diagnostic.message.as_str())
        .collect()
}

#[test]
fn an_edit_the_checker_is_told_about_is_read_into_the_kept_snapshot() {
    let project = Project::new();
    let output = project.structural();
    let checker = project.checker();
    assert_eq!(prop_names(&ask(&checker, target(&output, "Button"))), ["shared0", "label"]);

    project.write_settled("shared.ts", &shared(1));
    checker.changed(SourceChange::Files(vec![project.file("shared.ts")]));
    let edited = ask(&checker, target(&output, "Button"));
    let other_file = ask(&checker, target(&output, "Card"));

    assert_eq!(warnings(&edited), Vec::<&str>::new());
    assert_eq!(prop_names(&edited), ["shared1", "label"]);
    assert_eq!(prop_names(&other_file), ["title"]);
    assert_eq!(
        checker.snapshots(),
        Snapshots { created: 1, updated: 2 },
        "the edit, then the program re-rooted at Card"
    );
}

/// ADR 0026 S6's gate: an edit nobody tells the checker about fails loudly, naming the file, and is not answered from
/// the text the checker read before.
#[test]
fn an_edit_the_checker_is_not_told_about_fails_loudly_and_is_answered_from_the_disk() {
    let project = Project::new();
    let output = project.structural();
    let checker = project.checker();
    assert_eq!(prop_names(&ask(&checker, target(&output, "Button"))), ["shared0", "label"]);

    project.write_settled("shared.ts", &shared(1));
    let edited = ask(&checker, target(&output, "Button"));

    let warned = warnings(&edited);
    assert_eq!(warned.len(), 1, "{:?}", edited.diagnostics);
    assert!(warned[0].contains("was not told") && warned[0].contains(project.file("shared.ts").as_str()), "{warned:?}");
    assert_eq!(prop_names(&edited), ["shared1", "label"], "answered from the disk, not the old snapshot");
    assert_eq!(checker.snapshots(), Snapshots { created: 2, updated: 0 });
}

/// A generic component is read at its default from a second snapshot over the kept one's program (S5); on a snapshot
/// brought up to date the answer is the one the first snapshot gave. The fixture is read where it is, so `react`
/// resolves to the workspace's `@types/react`.
#[test]
fn a_generic_component_on_an_updated_snapshot_is_answered_as_on_a_fresh_one() {
    let root = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/generic");
    let output = caliper_docgen_core::pipeline::extract(&PipelineOptions {
        src_dirs: vec![root.clone()],
        ..PipelineOptions::default()
    });
    let mut config = OnDemandConfig::new(root.clone());
    config.tsconfig = Some(root.join("tsconfig.json"));
    config.request_timeout = Duration::from_secs(60);
    let checker = OnDemand::new(config);

    let poly = SemanticTarget { react_wanted: None, ..target(&output, "Poly") };
    let fresh = ask(&checker, poly.clone());
    checker.changed(SourceChange::Files(vec![root.join("Poly.tsx")]));
    let updated = ask(&checker, poly);

    assert!(prop_names(&fresh).len() >= 260, "{} props", prop_names(&fresh).len());
    assert_eq!(updated, fresh);
    assert_eq!(checker.snapshots(), Snapshots { created: 1, updated: 1 });
}

fn session(project: &Project, checker: Arc<OnDemand>) -> WatchSession {
    let options = PipelineOptions { src_dirs: vec![project.root.clone()], ..PipelineOptions::default() };
    let session = WatchSession::lazy(options).with_semantic(checker, Duration::from_secs(60));
    drop(session.initialize());
    session
}

fn by_checker(answer: &ComponentAnswer) -> bool {
    answer.checked.is_some()
}

/// Through the session a Storybook addon runs: each edit applied with `update_file` reaches the checker, so no answer
/// warns, and after the edits every answer equals a fresh session's, in either order of asking.
#[test]
fn a_session_tells_its_checker_every_edit_and_answers_as_a_fresh_one_does() {
    let project = Project::new();
    let checker = project.checker();
    let watched = session(&project, checker.clone());
    drop(watched.component("Button"));

    for version in 1..=5 {
        project.write_settled("shared.ts", &shared(version));
        watched.update_file(&project.file("shared.ts"));
        let answer = watched.component("Button").unwrap();
        assert!(by_checker(&answer), "{:?}", answer.diagnostics);
        assert!(
            answer.diagnostics.iter().all(|d| d.severity != DiagnosticSeverity::Warning),
            "{:?}",
            answer.diagnostics
        );
        assert!(
            answer.entry.props.contains_key(&format!("shared{version}")),
            "edit {version}: {:?}",
            answer.entry.props
        );
    }
    assert_eq!(checker.snapshots().created, 1, "{:?}", checker.snapshots());

    let fresh = session(&project, project.checker());
    let keys = ["Button", "Card"];
    let watched_answers: Vec<_> = keys.iter().map(|key| watched.component(key).unwrap()).collect();
    let fresh_answers: Vec<_> = keys.iter().rev().map(|key| fresh.component(key).unwrap()).rev().collect();
    let bytes = |answers: &[ComponentAnswer]| {
        answers
            .iter()
            .map(|answer| format!("{}\n{:?}", serde_json::to_string(&answer.entry).unwrap(), answer.diagnostics))
            .collect::<Vec<_>>()
    };
    assert_eq!(bytes(&watched_answers), bytes(&fresh_answers));
}

#[test]
fn a_warm_session_refreshes_compiler_options_when_tsconfig_changes() {
    let dir = tempfile::Builder::new().prefix("TsconfigReload").tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("Button.tsx"),
        "import type { Props } from '@props';\nexport function Button(props: Props) { return null; }\n",
    )
    .unwrap();
    std::fs::write(root.join("a.ts"), "export interface Props { before: string }\n").unwrap();
    std::fs::write(root.join("b.ts"), "export interface Props { after: number }\n").unwrap();
    let config_path = root.join("tsconfig.json");
    let write_config = |target: &str| {
        let json = serde_json::json!({
            "compilerOptions": {
                "strict": true,
                "jsx": "preserve",
                "paths": { "@props": [format!("./{target}.ts")] }
            }
        });
        std::fs::write(&config_path, json.to_string()).unwrap();
    };
    write_config("a");

    let options = PipelineOptions {
        src_dirs: vec![src],
        tsconfig_path: Some(config_path.clone()),
        load_dependencies: false,
        use_cache: false,
        ..Default::default()
    };
    let mut checker_config = OnDemandConfig::new(root.clone());
    checker_config.tsconfig = Some(config_path.clone());
    checker_config.request_timeout = Duration::from_secs(60);

    let checker = Arc::new(OnDemand::new(checker_config.clone()));
    let watched = WatchSession::lazy(options.clone()).with_semantic(checker.clone(), Duration::from_secs(60));
    drop(watched.initialize());

    let before = watched.component("Button").unwrap();
    assert!(by_checker(&before), "{:?}", before.diagnostics);
    assert_eq!(before.entry.props.keys().map(String::as_str).collect::<Vec<_>>(), ["before"]);

    write_config("b");
    watched.update_file(&config_path);
    let changed = watched.component("Button").unwrap();
    assert!(by_checker(&changed), "{:?}", changed.diagnostics);
    assert!(changed.diagnostics.iter().all(|d| d.severity != DiagnosticSeverity::Warning), "{:?}", changed.diagnostics);

    let fresh =
        WatchSession::lazy(options).with_semantic(Arc::new(OnDemand::new(checker_config)), Duration::from_secs(60));
    drop(fresh.initialize());
    let fresh = fresh.component("Button").unwrap();
    assert!(by_checker(&fresh), "{:?}", fresh.diagnostics);

    assert_eq!(changed.entry.props.keys().map(String::as_str).collect::<Vec<_>>(), ["after"]);
    assert_eq!(changed.entry.props, fresh.entry.props);
    assert_eq!(checker.snapshots(), Snapshots { created: 2, updated: 0 });
}

#[test]
fn a_warm_session_handles_extended_config_edits_and_config_deletion_and_creation() {
    let dir = tempfile::Builder::new().prefix("TsconfigLifecycle").tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    let src = root.join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("Button.tsx"),
        "import type { Props } from '@props';\nexport function Button(props: Props) { return null; }\n",
    )
    .unwrap();
    std::fs::write(src.join("Card.tsx"), CARD).unwrap();
    std::fs::write(root.join("a.ts"), "export interface Props { before: string }\n").unwrap();
    std::fs::write(root.join("b.ts"), "export interface Props { after: number }\n").unwrap();
    let base_path = root.join("tsconfig.base.json");
    let config_path = root.join("tsconfig.json");
    let write_base = |target: &str| {
        let json = serde_json::json!({
            "compilerOptions": {
                "strict": true,
                "jsx": "preserve",
                "paths": { "@props": [format!("./{target}.ts")] }
            }
        });
        std::fs::write(&base_path, json.to_string()).unwrap();
    };
    write_base("a");
    std::fs::write(&config_path, r#"{"extends":"./tsconfig.base.json"}"#).unwrap();

    let options = PipelineOptions {
        src_dirs: vec![src],
        tsconfig_path: Some(config_path.clone()),
        load_dependencies: false,
        use_cache: false,
        ..Default::default()
    };
    let mut checker_config = OnDemandConfig::new(root.clone());
    checker_config.tsconfig = Some(config_path.clone());
    checker_config.request_timeout = Duration::from_secs(60);

    let watched =
        WatchSession::lazy(options).with_semantic(Arc::new(OnDemand::new(checker_config)), Duration::from_secs(60));
    drop(watched.initialize());

    let initial = watched.component("Button").unwrap();
    assert!(by_checker(&initial), "{:?}", initial.diagnostics);
    assert_eq!(initial.entry.props.keys().map(String::as_str).collect::<Vec<_>>(), ["before"]);

    // Extended config edit.
    write_base("b");
    watched.update_file(&base_path);
    let extended = watched.component("Button").unwrap();
    assert!(by_checker(&extended), "{:?}", extended.diagnostics);
    assert_eq!(extended.entry.props.keys().map(String::as_str).collect::<Vec<_>>(), ["after"]);

    // Config deletion: checker stays up using defaults instead of retaining stale options or dying.
    std::fs::remove_file(&config_path).unwrap();
    watched.update_file(&config_path);
    let card = watched.component("Card").unwrap();
    assert!(by_checker(&card), "{:?}", card.diagnostics);
    assert_eq!(card.entry.props.keys().map(String::as_str).collect::<Vec<_>>(), ["title"]);
    let button_without_config = watched.component("Button").unwrap();
    assert!(!button_without_config.entry.props.contains_key("after"), "{:?}", button_without_config.entry.props);

    // Config recreation: checker reads the newly created tsconfig on the same warm backend.
    write_base("a");
    std::fs::write(&config_path, r#"{"extends":"./tsconfig.base.json"}"#).unwrap();
    watched.update_file(&config_path);
    let recreated = watched.component("Button").unwrap();
    assert!(by_checker(&recreated), "{:?}", recreated.diagnostics);
    assert_eq!(recreated.entry.props.keys().map(String::as_str).collect::<Vec<_>>(), ["before"]);
}

#[test]
fn configured_ambient_declaration_files_are_included_in_on_demand_programs_without_pulling_unrelated_tsx() {
    let dir = tempfile::Builder::new().prefix("OnDemandAmbient").tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    let write_settled = |name: &str, text: &str| {
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
    };
    write_settled("Button.tsx", "export function Button(props: GlobalProps) { return null; }\n");
    write_settled(
        "Unrelated.tsx",
        "declare global { interface GlobalProps { fromUnrelatedTsx?: boolean } }\n\
         export function Unrelated(props: { unused: number }) { return null; }\n",
    );
    write_settled("ambient.d.ts", "interface GlobalProps { ambient: string }\n");
    write_settled(
        "tsconfig.json",
        r#"{"compilerOptions":{"strict":true,"jsx":"preserve"},"include":["*.tsx","*.d.ts"]}"#,
    );

    let output = caliper_docgen_core::pipeline::extract(&PipelineOptions {
        src_dirs: vec![root.clone()],
        use_cache: false,
        ..Default::default()
    });
    let mut config = OnDemandConfig::new(root.clone());
    config.tsconfig = Some(root.join("tsconfig.json"));
    config.request_timeout = Duration::from_secs(60);
    let checker = OnDemand::new(config);

    let first = ask(&checker, target(&output, "Button"));
    assert!(first.diagnostics.is_empty() && first.fallbacks.is_empty(), "{first:?}");
    assert_eq!(prop_names(&first), ["ambient"]);

    write_settled("ambient.d.ts", "interface GlobalProps { ambient: string; updated: number }\n");
    checker.changed(SourceChange::Files(vec![root.join("ambient.d.ts")]));
    let second = ask(&checker, target(&output, "Button"));
    assert!(second.diagnostics.is_empty() && second.fallbacks.is_empty(), "{second:?}");
    assert_eq!(prop_names(&second), ["ambient", "updated"]);
}

#[test]
fn deleting_a_configured_ambient_declaration_drops_stale_roots_for_layered_generic_queries() {
    let dir = tempfile::Builder::new().prefix("OnDemandAmbientDelete").tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    let write_settled = |name: &str, text: &str| {
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
    };
    write_settled(
        "Box.tsx",
        "export function Box<T extends string = 'a'>(props: { value: T } & ExtraProps) { return null; }\n",
    );
    write_settled("ambient.d.ts", "interface ExtraProps { ambient?: string }\n");
    write_settled(
        "tsconfig.json",
        r#"{"compilerOptions":{"strict":true,"jsx":"preserve"},"include":["*.tsx","*.d.ts"]}"#,
    );

    let output = caliper_docgen_core::pipeline::extract(&PipelineOptions {
        src_dirs: vec![root.clone()],
        use_cache: false,
        ..Default::default()
    });
    let mut config = OnDemandConfig::new(root.clone());
    config.tsconfig = Some(root.join("tsconfig.json"));
    config.request_timeout = Duration::from_secs(60);
    let checker = OnDemand::new(config);

    let first = ask(&checker, target(&output, "Box"));
    assert!(first.diagnostics.is_empty() && first.fallbacks.is_empty(), "{first:?}");
    assert_eq!(prop_names(&first), ["value", "ambient"]);

    std::fs::remove_file(root.join("ambient.d.ts")).unwrap();
    write_settled("Box.tsx", "export function Box<T extends string = 'a'>(props: { value: T }) { return null; }\n");
    checker.changed(SourceChange::Files(vec![root.join("ambient.d.ts"), root.join("Box.tsx")]));

    let after = caliper_docgen_core::pipeline::extract(&PipelineOptions {
        src_dirs: vec![root.clone()],
        use_cache: false,
        ..Default::default()
    });
    let second = ask(&checker, target(&after, "Box"));
    assert!(second.diagnostics.is_empty() && second.fallbacks.is_empty(), "{second:?}");
    assert_eq!(prop_names(&second), ["value"]);
    assert_eq!(checker.snapshots(), Snapshots { created: 2, updated: 0 });
}

/// Real `OnDemand` + `WatchSession::ensure_fresh`: navigating A -> B -> A hits the kept snapshot without re-rooting,
/// and disk edits caught by `ensure_fresh` update the kept snapshot cleanly with exact props and zero warnings.
#[test]
fn ensure_fresh_synchronizes_a_real_on_demand_checker_without_warnings() {
    let project = Project::new();
    let checker = project.checker();
    let watched = session(&project, checker.clone());

    let props_of = |answer: &ComponentAnswer| -> Vec<String> { answer.entry.props.keys().cloned().collect() };

    let button_v0 = watched.component("Button").unwrap();
    assert!(by_checker(&button_v0), "{:?}", button_v0.diagnostics);
    assert_eq!(props_of(&button_v0), ["label", "shared0"]);
    assert_eq!(checker.snapshots(), Snapshots { created: 1, updated: 0 });

    let card_v0 = watched.component("Card").unwrap();
    assert!(by_checker(&card_v0), "{:?}", card_v0.diagnostics);
    assert_eq!(props_of(&card_v0), ["title"]);
    assert_eq!(checker.snapshots(), Snapshots { created: 1, updated: 1 });

    // Prime `ensure_fresh` baseline stamps, then verify no-op poll keeps revision and snapshot intact.
    assert_eq!(watched.ensure_fresh().updated_keys, Vec::<String>::new());

    // Edit `shared.ts` directly on disk without calling `update_file`; `ensure_fresh` detects and forwards it.
    project.write_settled("shared.ts", &shared(1));
    let update = watched.ensure_fresh();
    assert_eq!(update.updated_keys, ["Button"]);

    let button_v1 = watched.component("Button").unwrap();
    assert!(by_checker(&button_v1), "{:?}", button_v1.diagnostics);
    assert!(
        button_v1.diagnostics.iter().all(|d| d.severity != DiagnosticSeverity::Warning),
        "ensure_fresh must inform OnDemand so no untold-edit warning fires: {:?}",
        button_v1.diagnostics
    );
    assert_eq!(props_of(&button_v1), ["label", "shared1"]);
    assert_eq!(checker.snapshots().created, 1, "kept snapshot updated in place: {:?}", checker.snapshots());

    // Edit `Card.tsx` directly on disk; `ensure_fresh` propagates the edit and yields the exact updated props.
    project.write_settled(
        "Card.tsx",
        "export function Card(props: { title: string; subtitle?: string }) { return null; }\n",
    );
    let card_update = watched.ensure_fresh();
    assert_eq!(card_update.updated_keys, ["Card"]);

    let card_v1 = watched.component("Card").unwrap();
    assert!(by_checker(&card_v1), "{:?}", card_v1.diagnostics);
    assert!(card_v1.diagnostics.iter().all(|d| d.severity != DiagnosticSeverity::Warning), "{:?}", card_v1.diagnostics);
    assert_eq!(props_of(&card_v1), ["subtitle", "title"]);
    assert_eq!(checker.snapshots().created, 1, "{:?}", checker.snapshots());
}

/// A run that loads no dependency publishes a package component's aliases (`const { Item } = Menu`, `Row`, and `Fast`,
/// a memoized one re-exported) once the checker answers them, and not an alias of a component the project declares
/// under its name (`export const Alert = InternalAlert`, which is that `Alert`). The eager and the lazy session a Vite
/// plugin and a Storybook addon run publish the keys and props CLI `extract` does: its structural output with the
/// checker's answer merged over it.
#[test]
fn a_session_that_loads_no_dependency_publishes_a_packages_aliases_as_extract_does() {
    use caliper_docgen_core::pipeline::extract_with_early_roots;
    use caliper_docgen_core::types::DetectionRule;
    use caliper_docgen_core::types::options::CollapseContext;
    use caliper_docgen_core::types::semantic::merge_semantic_in;
    use caliper_docgen_semantic::{SemanticRequest, resolve, targets_collapsing};

    let dir = tempfile::Builder::new().prefix("ThinAliases").tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    let react = std::fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../../node_modules/@types/react")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/@types")).unwrap();
    std::os::unix::fs::symlink(react, root.join("node_modules/@types/react")).unwrap();
    let menu = "import * as React from 'react';\nimport Item from './Item';\nexport interface MenuProps { open?: boolean }\n\
        declare const Menu: React.ForwardRefExoticComponent<MenuProps & React.RefAttributes<HTMLDivElement>> & \
        { Item: typeof Item };\nexport default Menu;\n";
    let item = "import * as React from 'react';\nexport interface ItemProps {\n    /** The value the item stands for. */\n    \
        value: string;\n}\ndeclare const Item: React.FC<ItemProps>;\nexport default Item;\n";
    let memoed = "import * as React from 'react';\nexport interface MemoedProps {\n    /** Pixels. */\n    size?: number;\n}\n\
        export declare const Memoed: React.MemoExoticComponent<React.FC<MemoedProps>>;\n";
    for (name, text) in [
        ("node_modules/menupkg/package.json", r#"{"name":"menupkg","version":"1.0.0","types":"index.d.ts"}"#),
        (
            "node_modules/menupkg/index.d.ts",
            "import Menu from './Menu';\nexport { Memoed } from './Memoed';\nexport default Menu;\n",
        ),
        ("node_modules/menupkg/Menu.d.ts", menu),
        ("node_modules/menupkg/Item.d.ts", item),
        ("node_modules/menupkg/Memoed.d.ts", memoed),
        (
            "src/Alert.tsx",
            "export interface AlertProps { message: string }\nconst Alert = (props: AlertProps) => null;\nexport default Alert;\n",
        ),
        ("src/alert-index.tsx", "import InternalAlert from './Alert';\nexport const Alert = InternalAlert;\n"),
        (
            "src/menu-items.tsx",
            "import Menu from 'menupkg';\nexport const { Item } = Menu;\nexport const { Item: Row } = Menu;\n\
             import { Memoed } from 'menupkg';\nexport const Fast = Memoed;\n",
        ),
        (
            "tsconfig.json",
            r#"{ "compilerOptions": { "target": "ES2022", "module": "ESNext", "moduleResolution": "bundler", "jsx": "preserve", "strict": true, "skipLibCheck": true, "noEmit": true, "types": [] }, "include": ["src"] }"#,
        ),
    ] {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let options = PipelineOptions {
        src_dirs: vec![root.join("src")],
        use_cache: false,
        load_dependencies: false,
        ..PipelineOptions::default()
    };
    // CLI `extract`: the structural output kept for the checker, its answer merged over it.
    let cx = CollapseContext::of(&options);
    let mut extracted = extract_with_early_roots(&options, |_| {});
    let mut request = SemanticRequest::new(root.clone(), targets_collapsing(&extracted, cx));
    request.request_timeout = Duration::from_secs(60);
    merge_semantic_in(&mut extracted, resolve(request), Default::default(), cx);
    // Each component by key: how it was detected, and each prop's name, type and description.
    type Published = Vec<(String, DetectionRule, Vec<(String, String, String)>)>;
    let listed = |entry: &caliper_docgen_core::types::ComponentEntry| -> Vec<(String, String, String)> {
        entry
            .props
            .values()
            .map(|prop| (prop.name.clone(), serde_json::to_string(&prop.prop_type).unwrap(), prop.description.clone()))
            .collect()
    };
    let expected: Published =
        extracted.components.iter().map(|(key, entry)| (key.clone(), entry.detected_by, listed(entry))).collect();
    let value = ("value".to_string(), r#"{"kind":"string"}"#.to_string(), "The value the item stands for.".to_string());
    let size = ("size".to_string(), r#"{"kind":"number"}"#.to_string(), "Pixels.".to_string());
    let message = ("message".to_string(), r#"{"kind":"string"}"#.to_string(), String::new());
    assert_eq!(
        expected,
        [
            ("Alert".to_string(), DetectionRule::TypedFunctionExpression, vec![message]),
            ("Fast".to_string(), DetectionRule::ImportedMemberAlias, vec![size]),
            ("Item".to_string(), DetectionRule::ImportedMemberAlias, vec![value.clone()]),
            ("Row".to_string(), DetectionRule::ImportedMemberAlias, vec![value]),
        ]
    );
    for lazy in [false, true] {
        let mut config = OnDemandConfig::new(root.clone());
        config.tsconfig = Some(root.join("tsconfig.json"));
        config.request_timeout = Duration::from_secs(60);
        let session = match lazy {
            true => WatchSession::lazy(options.clone()),
            false => WatchSession::new(options.clone()),
        }
        .with_semantic(Arc::new(OnDemand::new(config)), Duration::from_secs(60));
        drop(session.initialize());
        let keys: Vec<String> = expected.iter().map(|(key, ..)| key.clone()).collect();
        assert_eq!(session.component_keys(), keys, "lazy: {lazy}");
        let published: Published = keys
            .iter()
            .map(|key| {
                let answer = session.component(key).unwrap_or_else(|| panic!("{key}, lazy: {lazy}"));
                assert!(by_checker(&answer), "{key}, lazy: {lazy}: {:?}", answer.diagnostics);
                (key.clone(), answer.entry.detected_by, listed(&answer.entry))
            })
            .collect();
        assert_eq!(published, expected, "lazy: {lazy}");
    }
}
