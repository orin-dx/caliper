//! The checker's answers over an eager session's structural output (ADR 0022, ADR 0026), for a host that publishes the
//! whole output (`watch`, the Vite plugin) rather than one component per request.
//!
//! A change is applied and published structurally first. [`CheckerAnswers::refine`] asks the checker afterwards, and
//! [`CheckerAnswers::over`] is the output with its answers in place, the one a cold `extract` with the checker gives
//! for the same files. An answer describes a component's props as the checker read them, which depends on every file
//! the checker's program loaded, and the structural pass does not know which those are (a global declaration, a
//! `typeof` of an imported value, a path mapping only the checker follows). So the answers are held for the revision
//! they were asked at and laid over that revision's output only: an answer asked before a change is never laid over the
//! output published after it, whenever a reader comes. A session drops its own answers
//! ([`WatchSession::checker_answers`]) on every change, and a host asks again for every component, the edited ones
//! first.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rustc_hash::FxHashSet;

use super::{ComponentAnswer, WatchSession, awaits_checker};
use crate::types::semantic::{Superseding, drop_superseded};
use crate::types::{Diagnostic, DiagnosticCode, DiagnosticSeverity, ExtractionOutput};

/// What the checker has said about the components of one session, by output key.
#[derive(Debug, Default)]
pub struct CheckerAnswers {
    held: Mutex<Held>,
}

/// How long the checker has to answer a whole project in one request: a project's first answer is its program built
/// and every component answered, which `extract` waits for as long as it takes.
const BATCH_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// The answers, the revision they were asked at, and how many times they were dropped: an answer asked for before a
/// drop is not stored after it.
#[derive(Debug, Default)]
struct Held {
    forgotten: u64,
    revision: u64,
    answers: BTreeMap<String, ComponentAnswer>,
}

impl Held {
    /// The answers for the output of `revision`: none when they were asked at another.
    fn at(&self, revision: u64) -> Option<&BTreeMap<String, ComponentAnswer>> {
        (self.revision == revision).then_some(&self.answers)
    }

    fn answered(&self, revision: u64, key: &str) -> bool {
        self.at(revision).is_some_and(|answers| answers.contains_key(key))
    }
}

/// What asking the checker for some components came to.
#[derive(Debug, Default)]
pub struct Refined {
    /// The components the checker answered for, which are now held.
    pub keys: Vec<String>,
    /// What those answers say that a person should read: warnings and errors.
    pub diagnostics: Vec<Diagnostic>,
}

impl CheckerAnswers {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drops every answer: a change may have reached any component's checker program.
    pub fn forget(&self) {
        let mut held = self.held();
        held.answers.clear();
        held.forgotten += 1;
    }

    /// The components of `output`, the output of `revision`, the checker has not answered for at it.
    pub fn unanswered(&self, output: &ExtractionOutput, revision: u64) -> Vec<String> {
        let held = self.held();
        output.components.keys().filter(|key| !held.answered(revision, key)).cloned().collect()
    }

    /// The `keys` the checker has not answered for at `revision`.
    pub fn pending(&self, keys: &[String], revision: u64) -> Vec<String> {
        let held = self.held();
        keys.iter().filter(|key| !held.answered(revision, key)).cloned().collect()
    }

    /// The component under `key` as the checker answered it at `revision`.
    pub fn entry(&self, key: &str, revision: u64) -> Option<crate::types::ComponentEntry> {
        self.held().at(revision)?.get(key).map(|answer| answer.entry.clone())
    }

    /// Asks the checker for `keys` and waits for it up to the session's wait. An answer that is the structural one
    /// because the checker was too slow is not held, so the next call asks again; nothing is held when a change was
    /// applied meanwhile.
    pub fn refine(&self, session: &WatchSession, keys: &[String]) -> Refined {
        self.refine_at(session, keys, session.revision())
    }

    /// [`refine`](Self::refine) for `keys` read from the output of `revision`: nothing is asked or held when the
    /// session has moved past `revision`, so a caller that reads the answers back at `revision` finds every key it is
    /// told was answered.
    pub fn refine_at(&self, session: &WatchSession, keys: &[String], revision: u64) -> Refined {
        if keys.is_empty() || session.revision() != revision {
            return Refined::default();
        }
        let forgotten = self.held().forgotten;
        let answered = session.components_batched(keys, BATCH_WAIT);
        let mut held = self.held();
        // A change applied while the checker answered also dropped the answers, and these were asked before it.
        if session.revision() != revision || held.forgotten != forgotten {
            return Refined::default();
        }
        // Answers asked at an earlier revision are never laid over this one's output.
        if held.revision != revision {
            held.answers.clear();
            held.revision = revision;
        }
        let mut refined = Refined::default();
        for (key, answer) in keys.iter().zip(answered) {
            let Some(answer) = answer.filter(|answer| !awaits_checker(answer)) else { continue };
            refined.diagnostics.extend(
                answer.diagnostics.iter().filter(|diagnostic| diagnostic.severity != DiagnosticSeverity::Info).cloned(),
            );
            refined.keys.push(key.clone());
            held.answers.insert(key.clone(), answer);
        }
        refined
    }

    /// `output`, the output of `revision`, with each component answered at that revision in place of the structural
    /// one, and the diagnostics those answers replace: what a cold `extract` with the checker publishes for the same
    /// files. The answers are the session's merges (`MergePolicy::session`), regrouped here as the whole-project
    /// merge groups its notes (`Grouping::Project`).
    pub fn over<'a>(&self, output: &'a ExtractionOutput, revision: u64) -> Cow<'a, ExtractionOutput> {
        let held = self.held();
        let Some(answers) = held.at(revision) else { return Cow::Borrowed(output) };
        let answered: Vec<(&String, &ComponentAnswer)> =
            answers.iter().filter(|(key, _)| output.components.contains_key(*key)).collect();
        if answered.is_empty() {
            return Cow::Borrowed(output);
        }
        let mut merged = output.clone();
        // A structural diagnostic about how the props' types were read goes once the checker has read them, as the
        // whole-project merge drops it.
        // Only a component the checker resolved supersedes anything, and as its own answer's merge decided.
        let superseding: Vec<Superseding<'_>> = answered
            .iter()
            .filter_map(|(key, answer)| Some(Superseding::new(key, &answer.entry, answer.checked?.structural_left)))
            .collect();
        drop_superseded(&mut merged.diagnostics, &superseding);
        // An answer carries the structural diagnostics that name its component, which `output` holds already, grouped
        // by what they say: only what the checker added is new.
        let mut structural: FxHashSet<(String, String)> = FxHashSet::default();
        for diagnostic in &output.diagnostics {
            let said = said_by(diagnostic);
            structural.extend(diagnostic.affects.iter().map(|key| (key.clone(), said.clone())));
        }
        // What the checker added, grouped as the whole-project merge groups it: a diagnostic said of several
        // components once, naming them all; one "N component(s) ..." note per message; one "N prop(s) of M
        // component(s) ..." note per message.
        let mut added: BTreeMap<String, Diagnostic> = BTreeMap::new();
        let mut notes: BTreeMap<(bool, String, String), Vec<String>> = BTreeMap::new();
        let mut unread: BTreeMap<(bool, String, String), (usize, Vec<String>)> = BTreeMap::new();
        for (key, answer) in answered {
            merged.components.insert(key.clone(), answer.entry.clone());
            for diagnostic in &answer.diagnostics {
                if structural.contains(&(key.clone(), said_by(diagnostic))) {
                    continue;
                }
                let warns = diagnostic.severity != DiagnosticSeverity::Info;
                let help = diagnostic.help.clone().unwrap_or_default();
                let backend = diagnostic.code == DiagnosticCode::SemanticBackend;
                if let Some(rest) = backend.then(|| diagnostic.message.strip_prefix("1 component(s) ")).flatten() {
                    notes.entry((warns, rest.to_owned(), help)).or_default().push(key.clone());
                } else if let Some((props, rest)) = backend.then(|| unread_parts(&diagnostic.message)).flatten() {
                    let note = unread.entry((warns, rest, help)).or_default();
                    note.0 += props;
                    note.1.push(key.clone());
                } else {
                    let grouped = added
                        .entry(said_by(diagnostic))
                        .or_insert_with(|| Diagnostic { affects: Vec::new(), ..diagnostic.clone() });
                    grouped.affects.extend(diagnostic.affects.iter().cloned());
                }
            }
        }
        for mut grouped in added.into_values() {
            grouped.affects.sort();
            grouped.affects.dedup();
            merged.diagnostics.push(grouped);
        }
        for ((warns, rest, help), keys) in notes
            .iter()
            .filter(|(note, _)| note.1.starts_with("resolved by"))
            .map(|(note, keys)| (note.clone(), keys.clone()))
        {
            let severity = if warns { DiagnosticSeverity::Warning } else { DiagnosticSeverity::Info };
            let message = format!("{} component(s) {rest}", keys.len());
            let mut note = Diagnostic::new(severity, DiagnosticCode::SemanticBackend, message);
            note.help = (!help.is_empty()).then_some(help);
            note.affects = keys;
            merged.diagnostics.push(note);
        }
        for ((warns, rest, help), (props, mut keys)) in unread {
            keys.sort();
            let severity = if warns { DiagnosticSeverity::Warning } else { DiagnosticSeverity::Info };
            let message = format!("{props} prop(s) of {} component(s) {rest}", keys.len());
            let mut note = Diagnostic::new(severity, DiagnosticCode::SemanticBackend, message);
            note.help = (!help.is_empty()).then_some(help);
            note.affects = keys;
            merged.diagnostics.push(note);
        }
        for ((warns, rest, help), keys) in notes.into_iter().filter(|(note, _)| !note.1.starts_with("resolved by")) {
            let severity = if warns { DiagnosticSeverity::Warning } else { DiagnosticSeverity::Info };
            let message = format!("{} component(s) {rest}", keys.len());
            let mut note = Diagnostic::new(severity, DiagnosticCode::SemanticBackend, message);
            note.help = (!help.is_empty()).then_some(help);
            note.affects = keys;
            merged.diagnostics.push(note);
        }
        Cow::Owned(merged)
    }

    /// The session's current output with the checker's answers over it; the session's snapshot before its first.
    pub fn output(&self, session: &WatchSession) -> ExtractionOutput {
        match session.published() {
            Some((revision, output)) => self.over(&output, revision).into_owned(),
            None => session.snapshot(),
        }
    }
}

/// What a diagnostic says, apart from which components it is about.
fn said_by(diagnostic: &Diagnostic) -> String {
    format!("{:?}", Diagnostic { affects: Vec::new(), ..diagnostic.clone() })
}

/// The count of props and the rest of the message of a "N prop(s) of M component(s) ..." note.
fn unread_parts(message: &str) -> Option<(usize, String)> {
    let (props, rest) = message.split_once(" prop(s) of ")?;
    let (_, rest) = rest.split_once(" component(s) ")?;
    Some((props.parse().ok()?, rest.to_owned()))
}

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;

    use super::*;
    use crate::pipeline::{Checked, PipelineOptions, extract};

    /// A structural output for one component with a structural diagnostic the checker's answer supersedes, and an
    /// answer for it whose provenance note says the merge kept a structural prop (the session's longer wording).
    fn answered(checked: Option<Checked>) -> (ExtractionOutput, CheckerAnswers) {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("Button.tsx"),
            "export function Button(props: { label: string }) { return null; }\n",
        )
        .unwrap();
        let options = PipelineOptions {
            src_dirs: vec![Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap()],
            cache_dir: Some(Utf8PathBuf::from_path_buf(tmp.path().join("cache")).unwrap()),
            ..Default::default()
        };
        let mut output = extract(&options);
        let mut opaque = Diagnostic::new(DiagnosticSeverity::Warning, DiagnosticCode::OpaqueType, "opaque");
        opaque.affects = vec!["Button".to_owned()];
        output.diagnostics.push(opaque);
        let mut provenance = Diagnostic::new(
            DiagnosticSeverity::Info,
            DiagnosticCode::SemanticBackend,
            "1 component(s) resolved by the TypeScript checker; 1 prop(s) it did not report keep their structural type",
        );
        provenance.affects = vec!["Button".to_owned()];
        let answer = ComponentAnswer {
            key: "Button".to_owned(),
            entry: output.components["Button"].clone(),
            diagnostics: vec![provenance],
            checked,
        };
        let answers = CheckerAnswers::default();
        answers.held().answers.insert("Button".to_owned(), answer);
        (output, answers)
    }

    fn opaque_left(output: &ExtractionOutput) -> bool {
        output.diagnostics.iter().any(|diagnostic| diagnostic.code == DiagnosticCode::OpaqueType)
    }

    /// The session words its provenance note longer when the merge kept a structural prop; the eager output must
    /// still drop what the answer supersedes, as the session's own answer does.
    #[test]
    fn a_resolved_answer_supersedes_whatever_its_provenance_note_says() {
        let (output, answers) = answered(Some(Checked { structural_left: false }));
        assert!(!opaque_left(&answers.over(&output, 0)), "a resolved answer supersedes the structural diagnostic");
    }

    #[test]
    fn a_structural_part_left_over_keeps_the_structural_diagnostic() {
        let (output, answers) = answered(Some(Checked { structural_left: true }));
        assert!(
            opaque_left(&answers.over(&output, 0)),
            "a structural part left over may be what the diagnostic is about"
        );
    }

    /// What the checker added is grouped as the whole-project merge groups it: one diagnostic naming every component it
    /// is said of, one "N prop(s) of M component(s)" note per message with the counts summed, and a note keeps the
    /// severity it was said at.
    #[test]
    fn what_the_checker_added_is_grouped_across_components_with_its_severity() {
        let tmp = tempfile::TempDir::new().unwrap();
        for name in ["Button", "Card"] {
            std::fs::write(
                tmp.path().join(format!("{name}.tsx")),
                format!("export function {name}(props: {{ label: string }}) {{ return null; }}\n"),
            )
            .unwrap();
        }
        let options = PipelineOptions {
            src_dirs: vec![Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap()],
            cache_dir: Some(Utf8PathBuf::from_path_buf(tmp.path().join("cache")).unwrap()),
            ..Default::default()
        };
        let output = extract(&options);
        let said = |key: &str, severity, code, message: &str| {
            let mut diagnostic = Diagnostic::new(severity, code, message);
            diagnostic.affects = vec![key.to_owned()];
            diagnostic.help = Some("look".to_owned());
            diagnostic
        };
        let answers = CheckerAnswers::default();
        for (key, props) in [("Button", 2), ("Card", 3)] {
            let answer = ComponentAnswer {
                key: key.to_owned(),
                entry: output.components[key].clone(),
                diagnostics: vec![
                    said(key, DiagnosticSeverity::Warning, DiagnosticCode::OpaqueType, "checker says"),
                    said(
                        key,
                        DiagnosticSeverity::Warning,
                        DiagnosticCode::SemanticBackend,
                        &format!("{props} prop(s) of 1 component(s) were not read"),
                    ),
                    said(key, DiagnosticSeverity::Warning, DiagnosticCode::SemanticBackend, "1 component(s) timed out"),
                    said(
                        key,
                        DiagnosticSeverity::Info,
                        DiagnosticCode::SemanticBackend,
                        "1 component(s) resolved by the TypeScript checker",
                    ),
                ],
                checked: None,
            };
            answers.held().answers.insert(key.to_owned(), answer);
        }
        let merged = answers.over(&output, 0);
        let added: Vec<(DiagnosticSeverity, &str, Option<&str>, Vec<String>)> = merged.diagnostics
            [output.diagnostics.len()..]
            .iter()
            .map(|diagnostic| {
                let help = diagnostic.help.as_deref();
                (diagnostic.severity.clone(), diagnostic.message.as_str(), help, diagnostic.affects.clone())
            })
            .collect();
        let both = vec!["Button".to_owned(), "Card".to_owned()];
        assert_eq!(
            added,
            [
                (DiagnosticSeverity::Warning, "checker says", Some("look"), both.clone()),
                (
                    DiagnosticSeverity::Info,
                    "2 component(s) resolved by the TypeScript checker",
                    Some("look"),
                    both.clone()
                ),
                (DiagnosticSeverity::Warning, "5 prop(s) of 2 component(s) were not read", Some("look"), both.clone()),
                (DiagnosticSeverity::Warning, "2 component(s) timed out", Some("look"), both),
            ]
        );
    }

    #[test]
    fn an_answer_the_checker_did_not_resolve_supersedes_nothing() {
        let (output, answers) = answered(None);
        assert!(opaque_left(&answers.over(&output, 0)), "only a resolved answer supersedes");
    }
}
