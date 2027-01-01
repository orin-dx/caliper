//! The lazy session (ADR 0016): each answer is a batch extraction's, a request resolves only what it needs, and an edit
//! drops exactly the memoized components it can change. `tests/lazy_parity.rs` holds the parity check over every
//! fixture and the large corpora.

use camino::{Utf8Path, Utf8PathBuf};

use super::WatchSession;
use crate::pipeline::{ComponentAnswer, PipelineOptions, extract};
use crate::types::Diagnostic;

fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, Utf8PathBuf) {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
    write(&root, files);
    (tmp, root)
}

fn write(root: &Utf8Path, files: &[(&str, &str)]) {
    for (path, body) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
}

fn options(root: &Utf8Path) -> PipelineOptions {
    PipelineOptions {
        src_dirs: vec![root.join("src")],
        cache_dir: Some(root.join("cache")),
        // The expanded view (ADR 0028 relevance 'all'): every resolved prop is a row.
        collapse_inherited_props: crate::pipeline::CollapseInheritedProps::None,
        ..Default::default()
    }
}

/// The session is shared across threads by hosts that link the library.
#[test]
fn a_session_and_its_answers_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WatchSession>();
    assert_send_sync::<ComponentAnswer>();
}

#[test]
fn a_component_is_found_by_file_and_name_as_by_key() {
    let item = "export function Item(props: { a: string }) { return null; }\n";
    let (_tmp, root) = project(&[("src/a/Item.tsx", item), ("src/b/Item.tsx", item), ("src/Card.tsx", CARD)]);
    for lazy in [false, true] {
        let options = options(&root);
        let session = if lazy { WatchSession::lazy(options) } else { WatchSession::new(options) };
        drop(session.initialize());

        let second = root.join("src/b/Item.tsx");
        let key = format!("Item ({second})");
        assert_eq!(session.component_in(&second, "Item"), session.component(&key), "lazy: {lazy}");
        assert_eq!(session.component_in(&second, "Item").map(|a| a.key), Some(key));
        assert_eq!(session.component_in(&root.join("src/a/Item.tsx"), "Item").map(|a| a.key), Some("Item".to_owned()));
        assert_eq!(session.component_in(&root.join("src/Card.tsx"), "Item"), None);
        assert_eq!(session.component_in(&root.join("src/Missing.tsx"), "Card"), None);
        assert_eq!(session.docgen_info("Card").map(|d| d["displayName"].clone()), Some("Card".into()));
    }
}

#[test]
fn the_index_says_where_each_key_is_declared_without_resolving_any() {
    let item = "export function Item(props: { a: string }) { return null; }\n";
    let (_tmp, root) = project(&[("src/a/Item.tsx", item), ("src/b/Item.tsx", item), ("src/Card.tsx", CARD)]);
    let eager = WatchSession::new(options(&root));
    let lazy = WatchSession::lazy(options(&root));
    assert_eq!(lazy.component_index(), Vec::new(), "nothing is indexed before initialize");
    drop(eager.initialize());
    drop(lazy.initialize());

    let index = lazy.component_index();
    assert_eq!(index, eager.component_index());
    let located: Vec<(&str, &str, &str)> =
        index.iter().map(|at| (at.key.as_str(), at.file_path.as_str(), at.display_name.as_str())).collect();
    let (a, b, card) = (root.join("src/a/Item.tsx"), root.join("src/b/Item.tsx"), root.join("src/Card.tsx"));
    let second = format!("Item ({b})");
    assert_eq!(
        located,
        [("Card", card.as_str(), "Card"), ("Item", a.as_str(), "Item"), (second.as_str(), b.as_str(), "Item")]
    );
    assert_eq!(lazy.lazy_stats().unwrap().resolved, 0, "indexing resolves nothing");
}

const TYPES: &str = "export interface BaseProps { size?: 'sm' | 'lg' }\n";
const BUTTON: &str = "import type { BaseProps } from './types';\n\
    export function Button(props: BaseProps & { label: string }) { return null; }\n";
const CARD: &str = "export function Card(props: { title: string }) { return null; }\n";

fn prop_names(answer: &Option<ComponentAnswer>) -> Vec<&str> {
    answer.as_ref().map(|a| a.entry.props.keys().map(String::as_str).collect()).unwrap_or_default()
}

/// Every key a batch run publishes answers with the batch entry and the diagnostics batch attaches to the key.
fn assert_matches_batch(session: &WatchSession, options: &PipelineOptions) {
    let batch = extract(options);
    let keys: Vec<String> = batch.components.keys().cloned().collect();
    assert_eq!(session.component_keys(), keys);
    for (key, answer) in keys.iter().zip(session.components(&keys)) {
        let diagnostics: Vec<Diagnostic> = batch
            .diagnostics
            .iter()
            .filter(|d| d.affects.contains(key))
            .map(|d| Diagnostic { affects: vec![key.clone()], ..d.clone() })
            .collect();
        let expected =
            ComponentAnswer { key: key.clone(), entry: batch.components[key].clone(), diagnostics, checked: None };
        assert_eq!(answer, Some(expected), "{key}");
    }
}

#[test]
fn initialize_indexes_every_component_and_resolves_none() {
    let (_tmp, root) = project(&[("src/types.ts", TYPES), ("src/Button.tsx", BUTTON), ("src/Card.tsx", CARD)]);
    let session = WatchSession::lazy(options(&root));

    assert_eq!(session.component("Button"), None, "nothing is answered before initialize");
    assert!(session.initialize().components.is_empty());

    let stats = session.lazy_stats().unwrap();
    assert_eq!((stats.files, stats.components, stats.resolved), (3, 2, 0));
    assert_eq!(session.component_keys(), ["Button", "Card"]);
    assert_eq!(session.lazy_stats().unwrap().resolved, 0, "listing keys resolves nothing");
}

#[test]
fn a_request_resolves_one_component_and_memoizes_it() {
    let (_tmp, root) = project(&[("src/types.ts", TYPES), ("src/Button.tsx", BUTTON), ("src/Card.tsx", CARD)]);
    let session = WatchSession::lazy(options(&root));
    drop(session.initialize());

    let button = session.component("Button");

    assert_eq!(prop_names(&button), ["label", "size"]);
    assert_eq!(session.lazy_stats().unwrap().resolved, 1, "Card was not asked for");
    assert_eq!(session.component("Button"), button);
    assert_eq!(session.lazy_stats().unwrap().resolved, 1, "the second request is answered from the memo");
    assert_eq!(session.component("Missing"), None);
    assert_matches_batch(&session, &options(&root));
}

#[test]
fn editing_a_file_a_component_read_drops_only_that_component_and_the_answer_follows() {
    let (_tmp, root) = project(&[("src/types.ts", TYPES), ("src/Button.tsx", BUTTON), ("src/Card.tsx", CARD)]);
    let options = options(&root);
    let session = WatchSession::lazy(options.clone());
    drop(session.initialize());
    session.components(&["Button".to_owned(), "Card".to_owned()]);
    assert_eq!(session.lazy_stats().unwrap().resolved, 2);

    write(&root, &[("src/types.ts", "export interface BaseProps { size?: 'sm' | 'lg'; tone?: 'a' | 'b' }\n")]);
    let update = session.update_file(&root.join("src/types.ts"));

    assert_eq!(update.revision, 2);
    assert_eq!(update.updated_keys, ["Button"]);
    assert!(update.removed_keys.is_empty());
    assert_eq!(update.affected_files, [root.join("src/Button.tsx")]);
    assert_eq!(session.lazy_stats().unwrap().resolved, 1, "Card keeps its memo");
    assert_eq!(prop_names(&session.component("Button")), ["label", "size", "tone"]);
    assert_matches_batch(&session, &options);
}

#[test]
fn an_edit_to_a_components_own_file_drops_it_and_a_removed_component_is_reported() {
    let (_tmp, root) = project(&[("src/types.ts", TYPES), ("src/Button.tsx", BUTTON), ("src/Card.tsx", CARD)]);
    let options = options(&root);
    let session = WatchSession::lazy(options.clone());
    drop(session.initialize());
    session.components(&["Button".to_owned(), "Card".to_owned()]);

    write(
        &root,
        &[("src/Card.tsx", "export function Card(props: { title: string; open?: boolean }) { return null; }\n")],
    );
    let update = session.update_file(&root.join("src/Card.tsx"));
    assert_eq!(update.updated_keys, ["Card"]);
    assert_eq!(prop_names(&session.component("Card")), ["open", "title"]);

    std::fs::remove_file(root.join("src/Card.tsx")).unwrap();
    let update = session.update_file(&root.join("src/Card.tsx"));
    assert_eq!(update.removed_keys, ["Card"]);
    assert!(update.updated_keys.is_empty());
    assert_eq!(session.component("Card"), None);
    assert_matches_batch(&session, &options);
}

#[test]
fn a_same_named_component_in_another_file_moves_the_keys() {
    let item = "export function Item(props: { a: string }) { return null; }\n";
    let (_tmp, root) = project(&[("src/a/Item.tsx", item)]);
    let options = options(&root);
    let session = WatchSession::lazy(options.clone());
    drop(session.initialize());
    assert_eq!(session.component_keys(), ["Item"]);
    session.component("Item");

    write(&root, &[("src/b/Item.tsx", "export function Item(props: { b: string }) { return null; }\n")]);
    let update = session.update_file(&root.join("src/b/Item.tsx"));

    let second = format!("Item ({})", root.join("src/b/Item.tsx"));
    assert_eq!(update.updated_keys, ["Item".to_owned(), second.clone()]);
    assert_eq!(prop_names(&session.component("Item")), ["a"]);
    assert_eq!(prop_names(&session.component(&second)), ["b"]);
    assert_matches_batch(&session, &options);
}

#[test]
fn ensure_fresh_reports_the_keys_an_edit_changed_and_the_next_answer_is_current() {
    let (_tmp, root) = project(&[("src/types.ts", TYPES), ("src/Button.tsx", BUTTON), ("src/Card.tsx", CARD)]);
    let options = options(&root);
    let session = WatchSession::lazy(options.clone());
    drop(session.initialize());
    // The first call applies again every file modified shortly before the session started, dropping their memos.
    drop(session.ensure_fresh());
    session.components(&["Button".to_owned(), "Card".to_owned()]);

    write(&root, &[("src/types.ts", "export interface BaseProps { size?: 'sm' | 'lg'; tone?: string }\n")]);
    let update = session.ensure_fresh();

    assert_eq!(update.updated_keys, ["Button"]);
    assert_eq!(prop_names(&session.component("Button")), ["label", "size", "tone"]);
    assert_eq!(session.ensure_fresh().updated_keys, Vec::<String>::new());
    assert_matches_batch(&session, &options);
}

#[test]
fn an_eager_session_answers_as_a_lazy_one_does() {
    let (_tmp, root) = project(&[("src/types.ts", TYPES), ("src/Button.tsx", BUTTON), ("src/Card.tsx", CARD)]);
    let options = options(&root);
    let eager = WatchSession::new(options.clone());
    let lazy = WatchSession::lazy(options);
    drop(eager.initialize());
    drop(lazy.initialize());

    assert_eq!(eager.component_keys(), lazy.component_keys());
    for key in ["Button", "Card", "Missing"] {
        assert_eq!(eager.component(key), lazy.component(key), "{key}");
    }
    assert_eq!(eager.lazy_stats(), None);
}

/// A project importing its props type from an installed package: no dependency declaration is loaded, by a request or
/// in the background, so the lazy answer is the batch entry and only the requested component is resolved.
#[test]
fn a_type_imported_from_a_package_is_answered_as_a_batch_run_does_and_loads_nothing() {
    let (_tmp, root) = project(&[
        ("node_modules/pkg-a/package.json", r#"{ "name": "pkg-a", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/pkg-a/index.d.ts", "export interface AProps { a?: string }\n"),
        (
            "src/A.tsx",
            "import type { AProps } from 'pkg-a';\nexport function A(props: AProps & { own: string }) { return null; }\n",
        ),
        ("src/Card.tsx", CARD),
    ]);
    let options = options(&root);
    let session = WatchSession::lazy(options.clone());
    drop(session.initialize());

    let answer = session.component("A").unwrap();
    assert_eq!(answer.entry, extract(&options).components["A"]);
    assert_eq!(prop_names(&Some(answer)), ["own"], "the package's props are the checker's to give");
    let stats = session.lazy_stats().unwrap();
    assert_eq!((stats.files, stats.components, stats.resolved), (2, 2, 1));
    assert_eq!(session.current.load_full().unwrap().lazy_resolutions(), 1, "asking again resolves nothing");
    drop(session.component("A"));
    assert_eq!(session.current.load_full().unwrap().lazy_resolutions(), 1);
    assert_matches_batch(&session, &options);
}

/// A rebuild (here a `package.json` edit) reports the answered names, every name whose components moved, were added or
/// went away, and no name that is unchanged and was never answered.
#[test]
fn a_rebuild_reports_the_answered_and_the_moved_names_and_no_other() {
    let (_tmp, root) = project(&[
        ("src/types.ts", TYPES),
        ("src/Button.tsx", BUTTON),
        ("src/Card.tsx", CARD),
        ("src/Tag.tsx", "export function Tag(props: { t: string }) { return null; }\n"),
        ("src/Other.tsx", "export function Other(props: { o: string }) { return null; }\n"),
        ("src/Gone.tsx", "export function Gone(props: { g: string }) { return null; }\n"),
    ]);
    let session = WatchSession::lazy(options(&root));
    drop(session.initialize());
    let before = session.lazy_stats().unwrap().revision;
    drop(session.component("Button"));
    // Unseen by the session: a second `Card` (the group grows), `Tag` moves to another file (same size, another
    // component), `Gone` goes and `Fresh` comes.
    write(
        &root,
        &[
            ("src/more/Card.tsx", CARD),
            ("src/tags/Tag.tsx", "export function Tag(props: { t: string }) { return null; }\n"),
            ("src/Fresh.tsx", "export function Fresh(props: { f: string }) { return null; }\n"),
            ("package.json", "{}"),
        ],
    );
    std::fs::remove_file(root.join("src/Tag.tsx")).unwrap();
    std::fs::remove_file(root.join("src/Gone.tsx")).unwrap();
    let update = session.update_file(&root.join("package.json"));

    assert_eq!(update.revision, before + 1);
    let more_card = format!("Card ({})", root.join("src/more/Card.tsx"));
    assert_eq!(update.updated_keys, ["Button", "Card", more_card.as_str(), "Fresh", "Tag"]);
    assert_eq!(update.removed_keys, ["Gone"]);
    assert_eq!(session.lazy_stats().unwrap().revision, before + 1);
}

/// A factory result with props of its own and no layer is published by a lazy session as by a batch run.
#[test]
fn a_factory_result_with_props_and_no_layer_is_listed() {
    let (_tmp, root) = project(&[
        ("src/factory.tsx", "export function makeInline() { return (p: { member: string }) => null; }\n"),
        ("src/Field.tsx", "import { makeInline } from './factory';\nexport const Field = makeInline();\n"),
    ]);
    let options = options(&root);
    let session = WatchSession::lazy(options.clone());
    drop(session.initialize());
    assert_eq!(session.component_keys(), ["Field"]);
    assert_eq!(prop_names(&session.component("Field")), ["member"]);
    assert_matches_batch(&session, &options);
}

/// A diagnostic two components share names only the asked one, and another component's is not its, in an eager
/// session as in a lazy one.
#[test]
fn an_eager_answer_names_only_its_own_key_in_a_shared_diagnostic() {
    let (_tmp, root) = project(&[
        (
            "src/AB.tsx",
            "import type { Nope } from './nope';\nexport function A(props: { n: Nope }) { return null; }\n\
             export function B(props: { n: Nope }) { return null; }\n",
        ),
        ("src/C.tsx", "import type { Nah } from './nah';\nexport function C(props: { n: Nah }) { return null; }\n"),
    ]);
    let options = options(&root);
    let batch = extract(&options);
    let shared: Vec<&Diagnostic> = batch.diagnostics.iter().filter(|d| d.affects.len() == 2).collect();
    assert!(!shared.is_empty(), "a diagnostic both components share: {:#?}", batch.diagnostics);
    let eager = WatchSession::new(options.clone());
    let lazy = WatchSession::lazy(options);
    drop(eager.initialize());
    drop(lazy.initialize());
    let answer = eager.component("A").unwrap();
    assert!(!answer.diagnostics.is_empty());
    assert!(answer.diagnostics.iter().all(|d| d.affects == ["A"]), "{:#?}", answer.diagnostics);
    assert_eq!(Some(answer), lazy.component("A"));
}
