#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A session with a checker attached asks it for the component a request names (ADR 0022): the checker's props when it
//! answers in time, the structural ones when it does not, its late answer on the next request, and a warning on every
//! answer it could not give. The checker here is a fake, so the contract is tested without `tsc`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use caliper_docgen_core::pipeline::{CollapseInheritedProps, HtmlAttributeMode, PipelineOptions, WatchSession};
use caliper_docgen_core::types::semantic::{
    Delivery, SemanticOutcome, SemanticProvider, SemanticTarget, SharedPriority, SourceChange,
};
use caliper_docgen_core::types::{ComponentExport, DiagnosticCode, DiagnosticSeverity, PropType};
use camino::Utf8PathBuf;

mod support;
use support::{semantic_component, semantic_prop};

const BUTTON: &str = "export function Button(props: { label: string }) { return null; }";
const CARD: &str = "export function Card(props: { title: string }) { return null; }";

/// Answers every request with `reply(target)`, after `delay`, and counts the requests. A `delay` is for a test of how long
/// a caller waits for an answer; one about what an answer that comes late does uses [`Late`], which has no clock.
struct Fake {
    requests: AtomicUsize,
    delay: Duration,
    reply: fn(&SemanticTarget) -> SemanticOutcome,
}

impl Fake {
    fn new(delay: Duration, reply: fn(&SemanticTarget) -> SemanticOutcome) -> Arc<Self> {
        Arc::new(Self { requests: AtomicUsize::new(0), delay, reply })
    }
    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

impl SemanticProvider for Fake {
    fn request(&self, targets: Vec<SemanticTarget>) -> Receiver<SemanticOutcome> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = channel();
        let (delay, reply) = (self.delay, self.reply);
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            sender.send(reply(&targets[0])).ok();
        });
        receiver
    }
}

/// A checker that holds every request until the test calls [`Late::release`], which answers them with `reply(target)`
/// and settles each before it returns: a late answer, with nothing to wait for but the call.
struct Late {
    requests: AtomicUsize,
    reply: fn(&SemanticTarget) -> SemanticOutcome,
    held: std::sync::Mutex<Vec<(SemanticTarget, Delivery)>>,
}

impl Late {
    fn new(reply: fn(&SemanticTarget) -> SemanticOutcome) -> Arc<Self> {
        Arc::new(Self { requests: AtomicUsize::new(0), reply, held: std::sync::Mutex::default() })
    }
    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
    fn release(&self) {
        let held = std::mem::take(&mut *self.held.lock().unwrap());
        for (target, delivery) in held {
            delivery.deliver(Some((self.reply)(&target)));
        }
    }
}

impl SemanticProvider for Late {
    fn request(&self, _: Vec<SemanticTarget>) -> Receiver<SemanticOutcome> {
        channel().1
    }

    fn request_at(&self, mut targets: Vec<SemanticTarget>, _: SharedPriority, delivery: Delivery) {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.held.lock().unwrap().push((targets.remove(0), delivery));
    }
}

/// The checker finds a prop the structural pass cannot see: `size`, typed as a union of two literals.
fn finds_size(target: &SemanticTarget) -> SemanticOutcome {
    let prop = |name: &str, prop_type: PropType| semantic_prop(name, prop_type, false, false);
    SemanticOutcome {
        components: vec![semantic_component(
            &target.key,
            vec![
                prop("label", PropType::String),
                prop(
                    "size",
                    PropType::Union(vec![PropType::StringLiteral("sm".into()), PropType::StringLiteral("lg".into())]),
                ),
            ],
        )],
        ..SemanticOutcome::default()
    }
}

/// The checker reports the component's `label` and, as `tsc` does without a filter, everything `@types/react` declares:
/// `children` as a string (so the checker's type is visible), `className`, `id`, and the `key` and `ref` React adds.
fn reports_react_props(target: &SemanticTarget) -> SemanticOutcome {
    let prop =
        |name: &str, prop_type: PropType, react_declared: bool| semantic_prop(name, prop_type, false, react_declared);
    SemanticOutcome {
        components: vec![semantic_component(
            &target.key,
            vec![
                prop("label", PropType::String, false),
                prop("children", PropType::String, true),
                prop("className", PropType::String, true),
                prop("id", PropType::String, true),
                prop("key", PropType::String, true),
                prop("ref", PropType::String, true),
            ],
        )],
        ..SemanticOutcome::default()
    }
}

fn down(_: &SemanticTarget) -> SemanticOutcome {
    SemanticOutcome::unavailable("no tsc in this test")
}

struct Project {
    _dir: tempfile::TempDir,
    root: Utf8PathBuf,
}

fn project(files: &[(&str, &str)]) -> Project {
    let dir = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(std::fs::canonicalize(dir.path()).unwrap()).unwrap();
    for (name, source) in files {
        std::fs::write(root.join(name), source).unwrap();
    }
    Project { _dir: dir, root }
}

fn session<T: SemanticProvider + 'static>(project: &Project, checker: Arc<T>, wait: Duration) -> WatchSession {
    let session = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() })
        .with_semantic(checker, wait);
    drop(session.initialize());
    session
}

fn session_in(
    project: &Project,
    mode: HtmlAttributeMode,
    reply: fn(&SemanticTarget) -> SemanticOutcome,
) -> WatchSession {
    let options = PipelineOptions { src_dirs: vec![project.root.clone()], html_attributes: mode, ..Default::default() };
    let session = WatchSession::lazy(options).with_semantic(Fake::new(Duration::ZERO, reply), Duration::from_secs(5));
    drop(session.initialize());
    session
}

fn structural_session(project: &Project, mode: HtmlAttributeMode) -> WatchSession {
    let options = PipelineOptions { src_dirs: vec![project.root.clone()], html_attributes: mode, ..Default::default() };
    let session = WatchSession::lazy(options);
    drop(session.initialize());
    session
}

fn prop_names(session: &WatchSession, key: &str) -> Vec<String> {
    session.component(key).unwrap().entry.props.keys().cloned().collect()
}

#[test]
fn a_checker_that_answers_in_time_replaces_the_structural_props_and_says_so() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Fake::new(Duration::ZERO, finds_size);
    let session = session(&project, checker.clone(), Duration::from_secs(5));

    let answer = session.component("Button").unwrap();

    assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["label", "size"]);
    assert_eq!(answer.entry.props["size"].prop_type.raw_string(), "\"sm\" | \"lg\"");
    let provenance: Vec<_> = answer.diagnostics.iter().filter(|d| d.code == DiagnosticCode::SemanticBackend).collect();
    assert_eq!(provenance.len(), 1);
    assert_eq!(provenance[0].severity, DiagnosticSeverity::Info);
    assert_eq!(provenance[0].affects, ["Button"]);
}

/// The checker could not read `label` (an import it did not resolve): its answer there is a placeholder.
fn cannot_read_label(target: &SemanticTarget) -> SemanticOutcome {
    SemanticOutcome {
        components: vec![semantic_component(
            &target.key,
            vec![semantic_prop("label", caliper_docgen_core::types::semantic::unresolved_type("Label"), true, false)],
        )],
        ..SemanticOutcome::default()
    }
}

#[test]
fn a_prop_the_checker_could_not_read_keeps_its_structural_type_marked_in_a_session() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let session = session(&project, Fake::new(Duration::ZERO, cannot_read_label), Duration::from_secs(5));

    let answer = session.component("Button").unwrap();

    assert_eq!(answer.entry.props["label"].prop_type, PropType::String);
    assert_eq!(answer.entry.props["label"].degraded_by, ["unresolvableImport"]);
    let unread: Vec<_> = answer.diagnostics.iter().filter(|d| d.message.contains("could not read")).collect();
    assert_eq!(unread.len(), 1, "{:?}", answer.diagnostics);
    assert_eq!(unread[0].affects, ["Button"]);
}

#[test]
fn the_checker_is_asked_once_per_version_of_the_file() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Fake::new(Duration::ZERO, finds_size);
    let session = session(&project, checker.clone(), Duration::from_secs(5));

    let first = session.component("Button").unwrap();
    let second = session.component("Button").unwrap();
    assert_eq!(first, second);
    assert_eq!(checker.requests(), 1);

    std::fs::write(
        project.root.join("Button.tsx"),
        "export function Button(props: { label: string; tone?: string }) { return null; }",
    )
    .unwrap();
    session.update_file(&project.root.join("Button.tsx"));
    let edited = session.component("Button").unwrap();

    assert_eq!(checker.requests(), 2, "an edited file is a new question");
    // The checker's fake reply does not know `tone`; the structural pass does, and a prop the checker does not return stays.
    assert_eq!(edited.entry.props.keys().cloned().collect::<Vec<_>>(), ["label", "size", "tone"]);
}

#[test]
fn a_slow_checker_leaves_the_structural_props_and_its_late_answer_serves_the_next_request() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Late::new(finds_size);
    let session = session(&project, checker.clone(), Duration::from_millis(10));

    let early = session.component("Button").unwrap();
    assert_eq!(early.entry.props.keys().cloned().collect::<Vec<_>>(), ["label"]);
    let pending: Vec<_> = early.diagnostics.iter().filter(|d| d.code == DiagnosticCode::SemanticBackend).collect();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].message.contains("has not answered yet"), "{}", pending[0].message);

    checker.release();

    assert_eq!(prop_names(&session, "Button"), ["label", "size"]);
    assert_eq!(checker.requests(), 1, "the late answer was kept, not asked for again");
}

/// An unavailable checker never fails a request: each answer it affects keeps its structural props and carries the
/// warning, naming it, every time, and nothing is kept, so the next request asks again. On the base the warning was
/// shown once per session and the empty answer was kept.
#[test]
fn an_unavailable_checker_warns_on_every_answer_it_affects_and_never_fails_a_request() {
    let project = project(&[("Button.tsx", BUTTON), ("Card.tsx", CARD)]);
    let checker = Fake::new(Duration::ZERO, down);
    let session = session(&project, checker.clone(), Duration::from_secs(5));

    let answers = [session.component("Button").unwrap(), session.component("Card").unwrap()];
    let again = session.component("Button").unwrap();

    for (answer, key, props) in
        [(&answers[0], "Button", ["label"]), (&answers[1], "Card", ["title"]), (&again, "Button", ["label"])]
    {
        assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), props);
        let warnings: Vec<_> = answer
            .diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning && d.code == DiagnosticCode::SemanticBackend)
            .map(|d| d.affects.clone())
            .collect();
        assert_eq!(warnings, [vec![key.to_string()]], "{key}: {:?}", answer.diagnostics);
        assert!(!caliper_docgen_core::pipeline::awaits_checker(answer));
    }
    assert_eq!(checker.requests(), 1, "the outage refuses every component without asking the checker again");
}

/// A checker that times out on its first request, then answers as [`finds_size`]: one that restarted.
struct TimesOutOnce(AtomicUsize);

impl SemanticProvider for TimesOutOnce {
    fn request(&self, targets: Vec<SemanticTarget>) -> Receiver<SemanticOutcome> {
        let (sender, receiver) = channel();
        let outcome = match self.0.fetch_add(1, Ordering::SeqCst) {
            0 => SemanticOutcome::unavailable("the checker stopped answering: the request timed out"),
            _ => finds_size(&targets[0]),
        };
        sender.send(outcome).ok();
        receiver
    }
}

/// A request the checker did not answer (it timed out, crashed or was not running) is not the component's answer: the
/// request right after it is refused with the same warning, without asking the checker again, and the first after an
/// edit, once the checker is back, carries its props, as a session that never saw the outage does. On the base the
/// empty answer was kept and every later request got the structural props, with no diagnostic, until an edit. The
/// retry after `DEGRADED_RETRY` without an edit is tested in `pipeline::semantic_hook::tests`, with its own clock.
#[test]
fn a_request_the_checker_did_not_answer_is_asked_again_and_answered() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Arc::new(TimesOutOnce(AtomicUsize::new(0)));
    let session = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() })
        .with_semantic(checker.clone(), Duration::from_secs(5));
    drop(session.initialize());
    let warned = |answer: &caliper_docgen_core::pipeline::ComponentAnswer| -> Vec<Vec<String>> {
        answer
            .diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning && d.code == DiagnosticCode::SemanticBackend)
            .map(|d| d.affects.clone())
            .collect()
    };

    let first = session.component("Button").unwrap();
    let second = session.component("Button").unwrap();
    let file = project.root.join("Button.tsx");
    std::fs::write(&file, format!("{BUTTON}\n")).unwrap();
    session.update_file(&file);
    let edited = session.component("Button").unwrap();
    // The oracle: a session that never saw the outage.
    let oracle =
        self::session(&project, Fake::new(Duration::ZERO, finds_size), Duration::from_secs(5)).component("Button");
    let oracle = oracle.unwrap();

    for answer in [&first, &second] {
        assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["label"]);
        assert_eq!(warned(answer), [vec!["Button".to_string()]]);
    }
    assert_eq!(edited.entry.props.keys().cloned().collect::<Vec<_>>(), ["label", "size"]);
    assert_eq!(edited.entry.props, oracle.entry.props);
    assert_eq!(edited.diagnostics, oracle.diagnostics);
    assert_eq!(checker.0.load(Ordering::SeqCst), 2, "the second request did not ask; the edited one did");
}

#[test]
fn a_structural_prop_the_checker_does_not_return_stays_with_its_structural_type() {
    let project = project(&[(
        "Button.tsx",
        "interface Base { id?: string }\nexport function Button(props: Base & { label: string }) { return null; }",
    )]);
    let checker = Fake::new(Duration::ZERO, finds_size);
    let session = session(&project, checker, Duration::from_secs(5));

    let answer = session.component("Button").unwrap();

    assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["id", "label", "size"]);
    assert_eq!(answer.entry.props["id"].parent.as_ref().map(|parent| parent.name.as_str()), Some("Base"));
}

#[test]
fn a_session_without_a_checker_answers_as_before() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let plain = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() });
    drop(plain.initialize());

    let answer = plain.component("Button").unwrap();

    assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["label"]);
    assert!(answer.diagnostics.iter().all(|d| d.code != DiagnosticCode::SemanticBackend));
}

const REACT_PROP_COMPONENTS: [(&str, &str); 3] = [
    (
        "WithChildren.tsx",
        "import type { PropsWithChildren } from \"react\";\n\
         export function WithChildren(props: PropsWithChildren<{ label: string }>) { return null; }",
    ),
    (
        "OwnChildren.tsx",
        "import type { ReactNode } from \"react\";\n\
         export function OwnChildren(props: { label: string; children?: ReactNode }) { return null; }",
    ),
    (
        "Div.tsx",
        "import type { HTMLAttributes } from \"react\";\n\
         export interface DivProps extends HTMLAttributes<HTMLDivElement> { label: string }\n\
         export function Div(props: DivProps) { return null; }",
    ),
];

fn names(session: &WatchSession, key: &str) -> Vec<String> {
    prop_names(session, key)
}

#[test]
fn every_mode_takes_the_checkers_react_props_only_where_the_structural_pass_lists_them() {
    // Which `@types/react` props are rows is relevance's decision on the structural answer (ADR 0028), in every mode:
    // `full` makes every attribute known, not every attribute a row, so the checker adds no name of its own.
    let project = project(&REACT_PROP_COMPONENTS);
    for mode in [HtmlAttributeMode::Full, HtmlAttributeMode::Curated, HtmlAttributeMode::None] {
        let structural = structural_session(&project, mode);
        let checked = session_in(&project, mode, reports_react_props);
        for key in ["WithChildren", "OwnChildren", "Div"] {
            let before = names(&structural, key);
            let after = names(&checked, key);
            assert_eq!(after, before, "{key} under {mode:?}: the checker adds no name of its own here");
        }
        // Where `children` is a prop of the component, the checker's type wins.
        for key in ["WithChildren", "OwnChildren"] {
            let children = &checked.component(key).unwrap().entry.props["children"];
            assert_eq!(children.prop_type, PropType::String, "{key} under {mode:?}");
        }
    }
}

/// As the checker answers: [`reports_react_props`], less the React props the request does not ask for.
fn reports_wanted_react_props(target: &SemanticTarget) -> SemanticOutcome {
    let mut outcome = reports_react_props(target);
    for component in &mut outcome.components {
        component.props.retain(|prop| {
            !prop.react_declared || target.react_wanted.as_ref().is_none_or(|wanted| wanted.contains(&prop.name))
        });
    }
    outcome
}

#[test]
fn the_expanded_view_keeps_the_react_props_only_the_checker_finds() {
    // Entire finding on change 288: props written `ReturnType<typeof makeProps>` give the structural pass no props, so
    // a request for only the React props it lists asks for none. `collapseInheritedProps: none` (the expanded view)
    // under `full` takes every React prop the checker finds; a collapsing mode leaves them to relevance's decision.
    let project = project(&[(
        "Made.tsx",
        "import type { HTMLAttributes } from 'react';\n\
         function makeProps() { return {} as HTMLAttributes<HTMLDivElement> & { label: string }; }\n\
         export function Made(props: ReturnType<typeof makeProps>) { return null; }",
    )]);
    for (collapse, want) in [
        (CollapseInheritedProps::None, vec!["children", "className", "id", "label", "ref"]),
        (CollapseInheritedProps::Dependencies, vec!["label"]),
    ] {
        let options = PipelineOptions {
            src_dirs: vec![project.root.clone()],
            html_attributes: HtmlAttributeMode::Full,
            collapse_inherited_props: collapse,
            ..Default::default()
        };
        let checked = WatchSession::lazy(options)
            .with_semantic(Fake::new(Duration::ZERO, reports_wanted_react_props), Duration::from_secs(5));
        drop(checked.initialize());
        assert_eq!(names(&checked, "Made"), want, "{collapse:?}");
    }
}

#[test]
fn the_request_asks_only_for_the_react_props_the_structural_answer_lists() {
    let wanted = |mode| {
        let seen = Arc::new(std::sync::Mutex::new(None));
        struct Spy(Arc<std::sync::Mutex<Option<SemanticTarget>>>);
        impl SemanticProvider for Spy {
            fn request(&self, mut targets: Vec<SemanticTarget>) -> Receiver<SemanticOutcome> {
                *self.0.lock().unwrap() = targets.pop();
                channel().1
            }
        }
        let project = project(&REACT_PROP_COMPONENTS);
        let options =
            PipelineOptions { src_dirs: vec![project.root.clone()], html_attributes: mode, ..Default::default() };
        let session = WatchSession::lazy(options).with_semantic(Arc::new(Spy(seen.clone())), Duration::from_millis(1));
        drop(session.initialize());
        let _ = session.component("WithChildren");
        let target = seen.lock().unwrap().take().unwrap();
        target.react_wanted
    };

    // The attributes relevance leaves to a layer are never converted, whatever the mode.
    for mode in [HtmlAttributeMode::Full, HtmlAttributeMode::Curated] {
        let asked = wanted(mode).unwrap();
        assert!(asked.contains("children") && asked.contains("label"), "{mode:?}: {asked:?}");
        assert!(!asked.contains("className"), "{mode:?}: {asked:?}");
    }
}

const BUTTON_FROM_TYPES: &str =
    "import type { P } from \"./types\";\nexport function Button(props: P) { return null; }";
const TYPES_ONE_PROP: &str = "export interface P { label: string }";
const TYPES_TWO_PROPS: &str = "export interface P { label: string; tone: string }";

/// Stands in for a checker that reads the component's dependency: every prop `types.ts` declares comes back typed
/// `"v<N>"`, where N is how many props `types.ts` declares, so the answer says which version of the file it saw.
fn reads_types_file(target: &SemanticTarget) -> SemanticOutcome {
    let text = std::fs::read_to_string(target.file_path.parent().unwrap().join("types.ts")).unwrap();
    types_file_outcome(target, &text)
}

fn types_file_outcome(target: &SemanticTarget, text: &str) -> SemanticOutcome {
    let names: Vec<String> = text
        .split(['{', '}', ';'])
        .filter_map(|part| part.split_once(':').map(|(name, _)| name.trim().to_string()))
        .collect();
    let version = format!("v{}", names.len());
    SemanticOutcome {
        components: vec![semantic_component(
            &target.key,
            names
                .into_iter()
                .map(|name| semantic_prop(&name, PropType::StringLiteral(version.clone()), false, false))
                .collect(),
        )],
        ..SemanticOutcome::default()
    }
}

fn label_type(session: &WatchSession) -> PropType {
    session.component("Button").unwrap().entry.props["label"].prop_type.clone()
}

fn edit_types_file(project: &Project) -> Utf8PathBuf {
    let types = project.root.join("types.ts");
    std::fs::write(&types, TYPES_TWO_PROPS).unwrap();
    types
}

#[test]
fn an_edit_to_a_file_the_component_imports_is_a_new_question_for_the_checker() {
    let project = project(&[("Button.tsx", BUTTON_FROM_TYPES), ("types.ts", TYPES_ONE_PROP)]);
    let checker = Fake::new(Duration::ZERO, reads_types_file);
    let session = session(&project, checker.clone(), Duration::from_secs(5));
    assert_eq!(label_type(&session), PropType::StringLiteral("v1".into()));
    assert_eq!(checker.requests(), 1);

    let types = edit_types_file(&project);
    session.update_file(&types);

    assert_eq!(label_type(&session), PropType::StringLiteral("v2".into()), "the checker's type is the old file's");
    assert_eq!(checker.requests(), 2, "Button.tsx is unchanged but its props are not");
    assert_eq!(prop_names(&session, "Button"), ["label", "tone"]);
}

#[test]
fn ensure_fresh_asks_the_checker_again_after_an_imported_file_changed() {
    let project = project(&[("Button.tsx", BUTTON_FROM_TYPES), ("types.ts", TYPES_ONE_PROP)]);
    let checker = Fake::new(Duration::ZERO, reads_types_file);
    let session = session(&project, checker.clone(), Duration::from_secs(5));
    assert_eq!(label_type(&session), PropType::StringLiteral("v1".into()));

    edit_types_file(&project);
    session.ensure_fresh();

    assert_eq!(label_type(&session), PropType::StringLiteral("v2".into()), "the checker's type is the old file's");
    assert_eq!(checker.requests(), 2);
}

/// Holds every request until the test answers it, which settles it before the answer returns.
struct Gated {
    requests: AtomicUsize,
    held: std::sync::Mutex<Vec<Delivery>>,
}

impl SemanticProvider for Gated {
    fn request(&self, _: Vec<SemanticTarget>) -> Receiver<SemanticOutcome> {
        channel().1
    }

    fn request_at(&self, _: Vec<SemanticTarget>, _: SharedPriority, delivery: Delivery) {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.held.lock().unwrap().push(delivery);
    }
}

#[test]
fn an_answer_that_arrives_after_an_edit_is_not_kept_for_the_edited_project() {
    let project = project(&[("Button.tsx", BUTTON_FROM_TYPES), ("types.ts", TYPES_ONE_PROP)]);
    let gated = Arc::new(Gated { requests: AtomicUsize::new(0), held: std::sync::Mutex::default() });
    let session = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() })
        .with_semantic(gated.clone(), Duration::from_millis(10));
    drop(session.initialize());
    let early = session.component("Button").unwrap();
    assert_eq!(early.entry.props.keys().cloned().collect::<Vec<_>>(), ["label"], "the structural answer");

    let types = edit_types_file(&project);
    session.update_file(&types);
    // The answer to the question asked before the edit: it describes `types.ts` as it was.
    let target = SemanticTarget {
        key: "Button".to_string(),
        file_path: project.root.join("Button.tsx"),
        display_name: "Button".to_string(),
        exports: vec![ComponentExport::named("Button")],
        described: Default::default(),
        react_wanted: None,
        layering: None,
    };
    let stale = types_file_outcome(&target, TYPES_ONE_PROP);
    gated.held.lock().unwrap().pop().unwrap().deliver(Some(stale));

    let _ = session.component("Button");
    assert_eq!(gated.requests.load(Ordering::SeqCst), 2, "the stale answer must not satisfy the next request");
}

const STILL_OPAQUE: &str =
    "export function Button<T>(props: { label: string; item: T extends string ? 1 : 2 }) { return null; }";

fn opaque_type_diagnostics(answer: &caliper_docgen_core::pipeline::ComponentAnswer) -> Vec<Vec<String>> {
    answer.diagnostics.iter().filter(|d| d.code == DiagnosticCode::OpaqueType).map(|d| d.affects.clone()).collect()
}

/// The checker answers for `label` and `item`: nothing the structural pass left opaque is left over.
fn answers_every_prop(target: &SemanticTarget) -> SemanticOutcome {
    let prop = |name: &str, prop_type: PropType| semantic_prop(name, prop_type, true, false);
    SemanticOutcome {
        components: vec![semantic_component(
            &target.key,
            vec![prop("label", PropType::String), prop("item", PropType::StringLiteral("a".into()))],
        )],
        ..SemanticOutcome::default()
    }
}

#[test]
fn a_degrade_diagnostic_stays_while_a_structural_prop_the_checker_did_not_return_is_still_opaque() {
    let project = project(&[("Button.tsx", STILL_OPAQUE)]);
    let structural = structural_session(&project, HtmlAttributeMode::Full).component("Button").unwrap();
    assert_eq!(opaque_type_diagnostics(&structural), [["Button"]], "the structural pass reports the opaque prop");

    // The checker returns `label` and `size`, not `item`: `item` keeps its structural, still opaque, type.
    let checked = session_in(&project, HtmlAttributeMode::Full, finds_size).component("Button").unwrap();

    assert!(matches!(checked.entry.props["item"].prop_type, PropType::Opaque(_)), "item keeps its structural type");
    assert_eq!(opaque_type_diagnostics(&checked), [["Button"]], "the diagnostic that explains `item` must stay");
}

#[test]
fn a_degrade_diagnostic_goes_once_the_checker_has_answered_for_every_prop() {
    let project = project(&[("Button.tsx", STILL_OPAQUE)]);

    let checked = session_in(&project, HtmlAttributeMode::Full, answers_every_prop).component("Button").unwrap();

    assert!(!matches!(checked.entry.props["item"].prop_type, PropType::Opaque(_)));
    assert_eq!(opaque_type_diagnostics(&checked), Vec::<Vec<String>>::new());
}

const DEFAULTED: &str =
    "export function Button({ label = \"ok\" }: { label?: string; legacy?: boolean }) { return null; }";

/// The checker returns `label` (a different type from the source's `string`), a prop of its own (`size`), and one of
/// `@types/react`'s (`className`).
fn label_size_and_class_name(target: &SemanticTarget) -> SemanticOutcome {
    let prop =
        |name: &str, prop_type: PropType, react_declared: bool| semantic_prop(name, prop_type, false, react_declared);
    SemanticOutcome {
        components: vec![semantic_component(
            &target.key,
            vec![
                prop("label", PropType::StringLiteral("ok".into()), false),
                prop("size", PropType::Number, false),
                prop("className", PropType::String, true),
            ],
        )],
        ..SemanticOutcome::default()
    }
}

/// The CLI merges the checker over a whole extraction; a session merges it over one component. They are two paths to
/// one answer, so what they agree on is pinned here and what they do not is pinned as the difference it is.
#[test]
fn the_whole_project_merge_and_the_session_merge_agree_on_every_prop_the_checker_answered() {
    let project = project(&[("Button.tsx", DEFAULTED)]);
    let options = PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() };

    let mut batch = caliper_docgen_core::extract(&options);
    let target = SemanticTarget {
        key: "Button".to_string(),
        file_path: batch.components["Button"].file_path.clone(),
        display_name: "Button".to_string(),
        exports: batch.components["Button"].exports.clone(),
        described: Default::default(),
        react_wanted: None,
        layering: None,
    };
    caliper_docgen_core::types::semantic::merge_semantic(&mut batch, label_size_and_class_name(&target));
    let batch = &batch.components["Button"];

    let session = session_in(&project, HtmlAttributeMode::Full, label_size_and_class_name);
    let on_demand = session.component("Button").unwrap().entry;

    // What both agree on: the checker's type and optionality for a prop it answered, and the structural default.
    for name in ["label", "size"] {
        assert_eq!(batch.props[name], on_demand.props[name], "{name}");
    }
    assert_eq!(batch.props["label"].prop_type, PropType::StringLiteral("ok".into()));
    assert!(batch.props["label"].default_value.is_some(), "the structural default stays");

    // Both take a `@types/react` prop only where the structural answer lists it (relevance's decision, ADR 0028),
    // whatever the mode. Where they differ, on purpose: the whole-project merge lets the checker decide which props
    // exist; the session keeps a structural prop the checker did not return.
    assert_eq!(batch.props.keys().cloned().collect::<Vec<_>>(), ["label", "size"]);
    assert_eq!(on_demand.props.keys().cloned().collect::<Vec<_>>(), ["label", "legacy", "size"]);
}

/// A provider that drops its sender without answering, as a checker whose worker died does.
struct Hangup;

impl SemanticProvider for Hangup {
    fn request(&self, _targets: Vec<SemanticTarget>) -> Receiver<SemanticOutcome> {
        channel().1
    }
}

#[test]
fn a_checker_that_disconnects_without_answering_leaves_the_structural_props_and_says_so() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let session = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() })
        .with_semantic(Arc::new(Hangup), Duration::from_secs(5));
    drop(session.initialize());

    let answer = session.component("Button").unwrap();

    assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["label"]);
    let notes: Vec<_> = answer.diagnostics.iter().filter(|d| d.code == DiagnosticCode::SemanticBackend).collect();
    assert_eq!(notes.len(), 1, "{:?}", answer.diagnostics);
    assert_eq!(notes[0].severity, DiagnosticSeverity::Warning);
    assert_eq!(notes[0].message, "the TypeScript checker stopped without answering; the structural props are used");
    assert_eq!(notes[0].affects, ["Button"]);
}

/// Records what the session tells it changed, and answers every request with `finds_size`.
#[derive(Default)]
struct Told(std::sync::Mutex<Vec<SourceChange>>);

impl SemanticProvider for Told {
    fn request(&self, targets: Vec<SemanticTarget>) -> Receiver<SemanticOutcome> {
        let (sender, receiver) = channel();
        sender.send(finds_size(&targets[0])).ok();
        receiver
    }

    fn changed(&self, change: SourceChange) {
        self.0.lock().unwrap().push(change);
    }
}

/// A warm checker answers from what it read before, so every change the session applies reaches it (ADR 0026 S6).
#[test]
fn every_change_the_session_applies_is_told_to_the_checker() {
    let project = project(&[("Button.tsx", BUTTON), ("Card.tsx", CARD)]);
    let checker = Arc::new(Told::default());
    let session = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() })
        .with_semantic(checker.clone(), Duration::from_secs(5));
    drop(session.initialize());
    assert_eq!(*checker.0.lock().unwrap(), [SourceChange::Everything]);
    drop(session.component("Button"));
    // The first look applies again what was written just before the session started; what it tells is not the point.
    session.ensure_fresh();
    checker.0.lock().unwrap().clear();
    let (button, card) = (project.root.join("Button.tsx"), project.root.join("Card.tsx"));

    std::fs::write(&button, "export function Button(props: { label: string; tone: string }) { return null; }").unwrap();
    session.update_file(&button);
    std::fs::write(&card, "export function Card(props: { title: string; tone: string }) { return null; }").unwrap();
    session.ensure_fresh();
    drop(session.rebuild());

    assert_eq!(
        *checker.0.lock().unwrap(),
        [SourceChange::Files(vec![button]), SourceChange::Files(vec![card]), SourceChange::Everything,]
    );
}

/// A warning that comes with an answer is about that answer, and shows every time.
#[test]
fn a_warning_that_comes_with_an_answer_is_shown_on_every_answer() {
    fn warns(target: &SemanticTarget) -> SemanticOutcome {
        let mut outcome = finds_size(target);
        outcome.diagnostics.push(caliper_docgen_core::types::Diagnostic::new(
            DiagnosticSeverity::Warning,
            DiagnosticCode::SemanticBackend,
            "the TypeScript checker was not told that types.ts changed",
        ));
        outcome
    }
    let project = project(&[("Button.tsx", BUTTON), ("Card.tsx", CARD)]);
    let session = session(&project, Fake::new(Duration::ZERO, warns), Duration::from_secs(5));

    for key in ["Button", "Card"] {
        let answer = session.component(key).unwrap();
        let warnings = answer.diagnostics.iter().filter(|d| d.severity == DiagnosticSeverity::Warning).count();
        assert_eq!(warnings, 1, "{key}: {:?}", answer.diagnostics);
    }
}

const NOT_TOLD: &str = "the TypeScript checker was not told that types.ts changed";

fn warns_of_an_unannounced_edit(target: &SemanticTarget) -> SemanticOutcome {
    let mut outcome = finds_size(target);
    outcome.diagnostics.push(caliper_docgen_core::types::Diagnostic::new(
        DiagnosticSeverity::Warning,
        DiagnosticCode::SemanticBackend,
        NOT_TOLD,
    ));
    outcome
}

fn keeps_structural_props_for_a_generic_component(target: &SemanticTarget) -> SemanticOutcome {
    SemanticOutcome {
        fallbacks: vec![caliper_docgen_core::types::semantic::SemanticFallback {
            key: target.key.clone(),
            reason: "the instantiation Button<\"a\"> could not be formed: Cannot find name 'Settings'.".to_string(),
            transient: false,
        }],
        ..SemanticOutcome::default()
    }
}

fn messages(session: &WatchSession, key: &str) -> Vec<String> {
    session.component(key).unwrap().diagnostics.iter().map(|d| d.message.clone()).collect()
}

/// What an answer says about the request that made it belongs to the answer: a late answer, and every request it then
/// serves, carries it.
#[test]
fn a_late_answer_reports_the_warning_that_came_with_it_on_every_request_it_serves() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Late::new(warns_of_an_unannounced_edit);
    let session = session(&project, checker.clone(), Duration::from_millis(10));

    let early = messages(&session, "Button");
    assert!(!early.iter().any(|message| message == NOT_TOLD), "{early:?}");
    checker.release();

    for request in ["first", "second"] {
        let served = messages(&session, "Button");
        assert_eq!(served.iter().filter(|message| *message == NOT_TOLD).count(), 1, "{request}: {served:?}");
    }
}

#[test]
fn an_answer_served_from_the_cache_reports_the_warning_that_came_with_it() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Fake::new(Duration::ZERO, warns_of_an_unannounced_edit);
    let session = session(&project, checker.clone(), Duration::from_secs(5));

    let first = messages(&session, "Button");
    let cached = messages(&session, "Button");

    assert_eq!(checker.requests(), 1);
    assert_eq!(cached, first);
    assert!(cached.iter().any(|message| message == NOT_TOLD), "{cached:?}");
}

#[test]
fn a_fallback_reason_is_reported_again_when_the_cache_serves_the_component() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Fake::new(Duration::ZERO, keeps_structural_props_for_a_generic_component);
    let session = session(&project, checker.clone(), Duration::from_secs(5));

    let first = messages(&session, "Button");
    let cached = messages(&session, "Button");

    assert_eq!(checker.requests(), 1);
    assert!(first.iter().any(|message| message.contains("could not be formed")), "{first:?}");
    assert_eq!(cached, first);
}

#[test]
fn a_late_fallback_reason_is_reported_by_the_request_that_finds_it() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Late::new(keeps_structural_props_for_a_generic_component);
    let session = session(&project, checker.clone(), Duration::from_millis(10));

    drop(messages(&session, "Button"));
    checker.release();

    let served = messages(&session, "Button");
    assert!(served.iter().any(|message| message.contains("could not be formed")), "{served:?}");
}

/// The structural pass cannot find `Thing`, so it lists no props for `Empty` (as for `ComponentProps<typeof Button>`
/// of a package it does not model): the checker is the only answer worth showing.
const EMPTY: &str = "import type { ComponentProps } from \"react\";\nimport { Thing } from \"./missing\";\n\
                     export function Empty(props: ComponentProps<typeof Thing>) { return null; }";

fn structural_answer(project: &Project, key: &str) -> caliper_docgen_core::pipeline::ComponentAnswer {
    structural_session(project, PipelineOptions::default().html_attributes).component(key).unwrap()
}

#[test]
fn a_component_with_no_structural_props_waits_for_the_checker_past_the_short_wait() {
    let project = project(&[("Empty.tsx", EMPTY)]);
    assert_eq!(structural_answer(&project, "Empty").entry.props.len(), 0, "the structural pass lists nothing");
    let checker = Fake::new(Duration::from_millis(300), finds_size);
    let session = session(&project, checker.clone(), Duration::from_millis(10));

    let answer = session.component("Empty").unwrap();

    assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["label", "size"]);
    let notes: Vec<&str> = answer
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::SemanticBackend)
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(notes, ["1 component(s) resolved by the TypeScript checker"]);
    assert_eq!(checker.requests(), 1);
}

#[test]
fn a_component_with_structural_props_answers_at_the_short_wait_exactly_as_before() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let structural = structural_answer(&project, "Button");
    let checker = Late::new(finds_size);
    let session = session(&project, checker.clone(), Duration::from_millis(10));

    let answer = session.component("Button").unwrap();

    assert_eq!(answer.entry, structural.entry);
    let mut expected = structural.diagnostics.clone();
    let mut pending = caliper_docgen_core::types::Diagnostic::new(
        DiagnosticSeverity::Info,
        DiagnosticCode::SemanticBackend,
        "the TypeScript checker has not answered yet; the structural props are used, and the checker's replace them \
         on the next request",
    );
    pending.affects = vec!["Button".to_string()];
    expected.push(pending);
    assert_eq!(answer.diagnostics, expected);
}

#[test]
fn an_answer_slower_than_the_longer_wait_is_kept_with_what_the_checker_said_for_the_next_request() {
    let project = project(&[("Empty.tsx", EMPTY)]);
    let checker = Late::new(warns_of_an_unannounced_edit);
    let session = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() })
        .with_semantic(checker.clone(), Duration::from_millis(5))
        .with_semantic_wait_empty(Duration::from_millis(20));
    drop(session.initialize());

    let early = session.component("Empty").unwrap();
    assert_eq!(early.entry.props.len(), 0);
    assert!(early.diagnostics.iter().any(|d| d.message.contains("has not answered yet")), "{:?}", early.diagnostics);
    checker.release();

    let late = session.component("Empty").unwrap();
    assert_eq!(late.entry.props.keys().cloned().collect::<Vec<_>>(), ["label", "size"]);
    assert_eq!(late.diagnostics.iter().filter(|d| d.message == NOT_TOLD).count(), 1, "{:?}", late.diagnostics);
    assert_eq!(checker.requests(), 1);
}

#[test]
fn the_longer_wait_never_shortens_the_wait_every_component_gets() {
    let project = project(&[("Empty.tsx", EMPTY)]);
    let checker = Fake::new(Duration::from_millis(300), finds_size);
    let session = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() })
        .with_semantic(checker, Duration::from_secs(5))
        .with_semantic_wait_empty(Duration::ZERO);
    drop(session.initialize());

    assert_eq!(prop_names(&session, "Empty"), ["label", "size"]);
}

const MENU: &str = "export interface MenuProps { open: boolean; label: string }
export interface ItemProps { value: number }
function Item(props: ItemProps) { return null; }
function Menu(props: MenuProps) { return null; }
Menu.Item = Item;
export default Menu;";

/// Records every target it is asked about and never answers.
struct Recorder(std::sync::Mutex<Vec<SemanticTarget>>);

impl SemanticProvider for Recorder {
    fn request(&self, targets: Vec<SemanticTarget>) -> Receiver<SemanticOutcome> {
        self.0.lock().unwrap().extend(targets);
        channel().1
    }
}

/// A session asks the checker for a component by its key and by how its module exports it, never by its name alone:
/// `Item` is reached through `Menu`, the module's default export, and nothing exports it as `Item`.
#[test]
fn a_session_asks_for_a_component_by_its_key_and_its_exports_eager_or_lazy() {
    let project = project(&[("Menu.tsx", MENU)]);
    for lazy in [false, true] {
        let options = PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() };
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let session = if lazy { WatchSession::lazy(options) } else { WatchSession::new(options) }
            .with_semantic(recorder.clone(), Duration::from_millis(1));
        drop(session.initialize());
        drop(session.component("Item"));
        drop(session.component("Menu"));

        let asked: Vec<(String, String, Vec<String>)> = recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|t| (t.key.clone(), t.display_name.clone(), t.exports.iter().map(ToString::to_string).collect()))
            .collect();
        assert_eq!(
            asked,
            [
                ("Item".to_string(), "Item".to_string(), vec!["default.Item".to_string()]),
                ("Menu".to_string(), "Menu".to_string(), vec!["default".to_string()]),
            ],
            "lazy: {lazy}"
        );
    }
}

const E_WITH_DEFAULT: &str = "export interface NamedProps { named: string }
export interface DefaultProps { fallback: string }
export const E = (props: NamedProps) => null;
export default function (props: DefaultProps) { return null; }";

/// An anonymous default export is named after its file, which a named export can be too: each is asked for by its own
/// key, the named one as `E` and the default as `default`, so neither is given the other's props.
#[test]
fn a_default_export_beside_a_named_export_of_its_file_name_is_asked_for_by_its_own_key() {
    let project = project(&[("E.tsx", E_WITH_DEFAULT)]);
    for lazy in [false, true] {
        let options = PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() };
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let session = if lazy { WatchSession::lazy(options) } else { WatchSession::new(options) }
            .with_semantic(recorder.clone(), Duration::from_millis(1));
        drop(session.initialize());
        drop(session.component("E"));
        drop(session.component("E (default)"));

        let asked: Vec<(String, Vec<String>)> = recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|t| (t.key.clone(), t.exports.iter().map(ToString::to_string).collect()))
            .collect();
        assert_eq!(
            asked,
            [("E".to_string(), vec!["E".to_string()]), ("E (default)".to_string(), vec!["default".to_string()])],
            "lazy: {lazy}"
        );
    }
}

/// An outcome that answers for `Menu`, and gives `Menu` a fallback reason, whatever was asked.
fn answers_for_menu(_: &SemanticTarget) -> SemanticOutcome {
    SemanticOutcome {
        components: vec![semantic_component("Menu", vec![semantic_prop("label", PropType::String, true, false)])],
        fallbacks: vec![caliper_docgen_core::types::semantic::SemanticFallback {
            key: "Menu".to_string(),
            reason: "about Menu".to_string(),
            transient: false,
        }],
        diagnostics: vec![],
        unavailable: None,
    }
}

/// `Item` and `Menu` share a file; what the checker says about `Menu` is not `Item`'s, whether it comes in time, late,
/// or from the cache.
#[test]
fn an_answer_for_another_component_of_the_same_file_is_not_merged() {
    let project = project(&[("Menu.tsx", MENU)]);
    let structural = structural_session(&project, HtmlAttributeMode::Full).component("Item").unwrap().entry;
    let in_time = session(&project, Fake::new(Duration::ZERO, answers_for_menu), Duration::from_secs(5));
    let checker = Late::new(answers_for_menu);
    let late = session(&project, checker.clone(), Duration::from_millis(10));
    drop(late.component("Item"));
    checker.release();

    for (path, session) in [("in time", &in_time), ("late", &late), ("cached", &in_time)] {
        let item = session.component("Item").unwrap();
        assert_eq!(item.entry, structural, "{path}");
        let checker: Vec<&String> =
            item.diagnostics.iter().filter(|d| d.code == DiagnosticCode::SemanticBackend).map(|d| &d.message).collect();
        assert_eq!(checker, Vec::<&String>::new(), "{path}");
    }
}

/// A story asked while the checker is still answering the same question (its prefetch, or another story of the same
/// component) waits for that answer instead of queueing the question again behind it.
#[test]
fn a_request_for_a_component_the_checker_is_already_answering_joins_that_request() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let checker = Fake::new(Duration::from_millis(500), warns_of_an_unannounced_edit);
    let session = Arc::new(session(&project, checker.clone(), Duration::from_secs(5)));
    let first = {
        let session = session.clone();
        std::thread::spawn(move || session.component("Button").unwrap())
    };
    while checker.requests() == 0 {
        std::thread::yield_now();
    }

    let joined = session.component("Button").unwrap();

    assert_eq!(checker.requests(), 1, "the second caller asked again");
    let first = first.join().unwrap();
    for (caller, answer) in [("first", &first), ("joined", &joined)] {
        assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["label", "size"], "{caller}");
        assert_eq!(answer.diagnostics.iter().filter(|d| d.message == NOT_TOLD).count(), 1, "{caller}");
    }
    assert_eq!(joined, first);
}

/// The structural pass resolves `./thing` but finds no component `Thing` in it, as for Chakra's `Button`, which a
/// factory it does not model makes: it warns that it cannot find the component and lists no props.
const FROM_A_FACTORY: &str = "import type { ComponentProps } from \"react\";\nimport { Thing } from \"./thing\";\n\
                              export function Wrapper(props: ComponentProps<typeof Thing>) { return null; }";
const THING: &str = "declare function make(): unknown;\nexport const Thing = make();";

fn unresolvable(answer: &caliper_docgen_core::pipeline::ComponentAnswer) -> Vec<(DiagnosticSeverity, String)> {
    answer
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::UnresolvableImport)
        .map(|d| (d.severity.clone(), d.message.clone()))
        .collect()
}

#[test]
fn the_structural_cannot_find_the_component_warning_goes_once_the_checker_answers_the_component() {
    let project = project(&[("Wrapper.tsx", FROM_A_FACTORY), ("thing.ts", THING)]);
    let structural = structural_answer(&project, "Wrapper");
    let cannot_find = format!(
        "Cannot find the component 'Thing' whose props are referenced from '{}'",
        project.root.join("Wrapper.tsx")
    );
    assert_eq!(unresolvable(&structural), [(DiagnosticSeverity::Warning, cannot_find)]);

    let in_time = session(&project, Fake::new(Duration::ZERO, finds_size), Duration::from_secs(5));
    let checker = Late::new(finds_size);
    let late = WatchSession::lazy(PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() })
        .with_semantic(checker.clone(), Duration::from_millis(5))
        .with_semantic_wait_empty(Duration::from_millis(10));
    drop(late.initialize());
    let early = late.component("Wrapper").unwrap();
    assert_eq!(unresolvable(&early), unresolvable(&structural), "the checker has not answered: the structural answer");
    checker.release();

    for (path, session) in [("in time", &in_time), ("cached", &in_time), ("late", &late)] {
        let answer = session.component("Wrapper").unwrap();
        assert_eq!(answer.entry.props.keys().cloned().collect::<Vec<_>>(), ["label", "size"], "{path}");
        assert_eq!(unresolvable(&answer), [], "{path}");
        let warnings: Vec<&str> = answer
            .diagnostics
            .iter()
            .filter(|d| d.severity != DiagnosticSeverity::Info)
            .map(|d| d.message.as_str())
            .collect();
        assert_eq!(warnings, Vec::<&str>::new(), "{path}");
    }
}

/// `Label` comes from a module that does not exist, so neither pass can resolve it.
const UNRESOLVED_LABEL: &str =
    "import type { Label } from \"./missing\";\nexport function Button(props: { label: Label }) { return null; }";

#[test]
fn an_unresolvable_import_the_checker_cannot_resolve_either_keeps_its_warning_and_the_props_marker() {
    let project = project(&[("Button.tsx", UNRESOLVED_LABEL)]);
    let structural = structural_answer(&project, "Button");
    assert!(!unresolvable(&structural).is_empty(), "{:?}", structural.diagnostics);

    let checked =
        session(&project, Fake::new(Duration::ZERO, cannot_read_label), Duration::from_secs(5)).component("Button");
    let checked = checked.unwrap();

    assert_eq!(checked.entry.props["label"].degraded_by, ["unresolvableImport"]);
    assert_eq!(unresolvable(&checked), unresolvable(&structural));
}

/// An eager host publishes a change structurally and asks the checker again afterwards. A reader that comes between the
/// change's publish and anything the host does next must get the new output, never the answer asked before the change
/// laid over it.
#[test]
fn an_answer_given_before_a_change_is_never_laid_over_the_output_published_after_it() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let options = PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() };
    let session =
        WatchSession::new(options).with_semantic(Fake::new(Duration::ZERO, finds_size), Duration::from_secs(5));
    drop(session.initialize());
    let answers = caliper_docgen_core::pipeline::CheckerAnswers::default();
    let keys = vec!["Button".to_owned()];
    assert_eq!(answers.refine(&session, &keys).keys, keys);
    let names = |output: &caliper_docgen_core::types::ExtractionOutput| {
        output.components["Button"].props.keys().cloned().collect::<Vec<_>>()
    };
    assert_eq!(names(&answers.output(&session)), ["label", "size"]);

    let file = project.root.join("Button.tsx");
    std::fs::write(&file, "export function Button(props: { text: string }) { return null; }").unwrap();
    let before = session.revision();
    assert_ne!(session.update_file(&file).revision, before);

    assert_eq!(names(&answers.output(&session)), ["text"], "the answer asked before the change is not laid over it");
}

/// A refinement asked for the output of a revision the session has moved past answers nothing and holds nothing, so
/// a caller reading the answers back at that revision never gets keys without their components.
#[test]
fn a_refinement_for_a_revision_the_session_has_moved_past_answers_nothing() {
    let project = project(&[("Button.tsx", BUTTON)]);
    let options = PipelineOptions { src_dirs: vec![project.root.clone()], ..Default::default() };
    let session =
        WatchSession::new(options).with_semantic(Fake::new(Duration::ZERO, finds_size), Duration::from_secs(5));
    drop(session.initialize());
    let answers = caliper_docgen_core::pipeline::CheckerAnswers::default();
    let keys = vec!["Button".to_owned()];
    let read_at = session.revision();

    let file = project.root.join("Button.tsx");
    std::fs::write(&file, "export function Button(props: { text: string }) { return null; }").unwrap();
    let now = session.update_file(&file).revision;
    assert_ne!(now, read_at);

    assert_eq!(answers.refine_at(&session, &keys, read_at).keys, Vec::<String>::new());
    assert_eq!(answers.entry("Button", read_at).map(|entry| entry.display_name), None);
    assert_eq!(answers.entry("Button", now).map(|entry| entry.display_name), None);
    assert_eq!(answers.refine_at(&session, &keys, now).keys, keys);
}
