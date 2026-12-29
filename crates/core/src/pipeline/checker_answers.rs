//! The checker's answers over an eager session's structural output (ADR 0022, ADR 0026), for a host that publishes the
//! whole output (`watch`, the Vite plugin) rather than one component per request.
//!
//! A change is applied and published structurally first. [`CheckerAnswers::refine`] asks the checker afterwards, and
//! [`CheckerAnswers::over`] is the output with its answers in place, the one a cold `extract` with the checker gives
//! for the same files. An answer describes a component's props as the checker read them, which depends on every file
//! the checker's program loaded, and the structural pass does not know which those are (a global declaration, a
//! `typeof` of an imported value, a path mapping only the checker follows). So a host calls [`CheckerAnswers::forget`]
//! on every change and asks again for every component, edited ones first: the warm checker keeps its snapshot between
//! requests (ADR 0026 S6), so a component the change did not reach costs one cheap request, not a program.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{ComponentAnswer, WatchSession, awaits_checker};
use crate::types::{Diagnostic, DiagnosticCode, DiagnosticSeverity, ExtractionOutput, Superseded};

/// What the checker has said about the components of one session, by output key.
#[derive(Debug, Default)]
pub struct CheckerAnswers {
    held: Mutex<Held>,
}

/// How long the checker has to answer a whole project in one request: a project's first answer is its program built
/// and every component answered, which `extract` waits for as long as it takes.
const BATCH_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// The answers, and how many times they were dropped: an answer asked for before a drop is not stored after it.
#[derive(Debug, Default)]
struct Held {
    forgotten: u64,
    answers: BTreeMap<String, ComponentAnswer>,
}

/// What asking the checker for some components came to.
#[derive(Debug, Default)]
pub struct Refined {
    /// The components the checker answered for, which are now held.
    pub keys: Vec<String>,
    /// What those answers say that a person should read: warnings and errors.
    pub diagnostics: Vec<Diagnostic>,
}

/// Which components' checker answers a change to one file can alter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// Any: the file can affect files that do not import it, or what it affects is not known.
    Every,
    /// These alone: the components in the file and in the files that import it, as the import graph says.
    Components(Vec<String>),
}

impl Reach {
    /// The reach of the change to `path` the session has just applied; `known_before` is whether the session held the
    /// file before it. Every component for a file the import graph cannot bound: a new or removed one, a declaration
    /// file, a script with no imports or exports, a `declare` (global and module augmentations), a `/// <reference>`,
    /// a file that is not TypeScript or JavaScript, and a tsconfig or package.json.
    pub fn of(session: &WatchSession, path: &camino::Utf8Path, known_before: bool) -> Self {
        let script = matches!(path.extension(), Some("ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs"))
            && !path.as_str().ends_with(".d.ts")
            && !path.as_str().ends_with(".d.mts")
            && !path.as_str().ends_with(".d.cts");
        let Ok(text) = std::fs::read_to_string(path) else { return Self::Every };
        let unbounded = !known_before
            || !script
            || session.is_resolution_config(path)
            || text.contains("declare ")
            || text.contains("/// <reference")
            || !(text.contains("import") || text.contains("export"));
        if unbounded {
            return Self::Every;
        }
        Self::Components(session.components_reaching(path))
    }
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

    /// Drops the answers `reach` says a change can alter: every one, or those of the named components.
    pub fn forget_for(&self, reach: &Reach) {
        match reach {
            Reach::Every => self.forget(),
            Reach::Components(keys) => {
                let mut held = self.held();
                for key in keys {
                    held.answers.remove(key);
                }
                held.forgotten += 1;
            }
        }
    }

    /// The components of `output` the checker has not answered for.
    pub fn unanswered(&self, output: &ExtractionOutput) -> Vec<String> {
        let held = self.held();
        output.components.keys().filter(|key| !held.answers.contains_key(*key)).cloned().collect()
    }

    /// The `keys` the checker has not answered for.
    pub fn pending(&self, keys: &[String]) -> Vec<String> {
        let held = self.held();
        keys.iter().filter(|key| !held.answers.contains_key(*key)).cloned().collect()
    }

    /// The component under `key` as the checker answered it.
    pub fn entry(&self, key: &str) -> Option<crate::types::ComponentEntry> {
        self.held().answers.get(key).map(|answer| answer.entry.clone())
    }

    /// Asks the checker for `keys` and waits for it up to the session's wait. An answer that is the structural one
    /// because the checker was too slow is not held, so the next call asks again; nothing is held when a change was
    /// applied meanwhile.
    pub fn refine(&self, session: &WatchSession, keys: &[String]) -> Refined {
        if keys.is_empty() {
            return Refined::default();
        }
        let revision = session.revision();
        let forgotten = self.held().forgotten;
        let answered = session.components_batched(keys, BATCH_WAIT);
        let mut held = self.held();
        // A change applied while the checker answered also dropped the answers, and these were asked before it.
        if session.revision() != revision || held.forgotten != forgotten {
            return Refined::default();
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

    /// `output` with each held component in place of the structural one, and the diagnostics those answers replace:
    /// what a cold `extract` with the checker publishes for the same files.
    pub fn over<'a>(&self, output: &'a ExtractionOutput) -> Cow<'a, ExtractionOutput> {
        let held = self.held();
        let answered: Vec<(&String, &ComponentAnswer)> =
            held.answers.iter().filter(|(key, _)| output.components.contains_key(*key)).collect();
        if answered.is_empty() {
            return Cow::Borrowed(output);
        }
        let mut merged = output.clone();
        // A structural diagnostic about how the props' types were read goes once the checker has read them, and one
        // left naming no component goes with them.
        merged.diagnostics.retain_mut(|diagnostic| {
            if diagnostic.affects.is_empty() || diagnostic.code.superseded_by_checker() != Superseded::Yes {
                return true;
            }
            diagnostic.affects.retain(|key| !held.answers.contains_key(key));
            !diagnostic.affects.is_empty()
        });
        // The checker's per-component notes, grouped as the whole-project merge groups them: one "N component(s) ..."
        // per message, naming every component it is about.
        let mut notes: BTreeMap<(bool, String, String), Vec<String>> = BTreeMap::new();
        for (key, answer) in answered {
            merged.components.insert(key.clone(), answer.entry.clone());
            for diagnostic in &answer.diagnostics {
                match diagnostic.message.strip_prefix("1 component(s) ") {
                    Some(rest) if diagnostic.code == DiagnosticCode::SemanticBackend => {
                        let warns = diagnostic.severity != DiagnosticSeverity::Info;
                        let help = diagnostic.help.clone().unwrap_or_default();
                        notes.entry((warns, rest.to_owned(), help)).or_default().push(key.clone());
                    }
                    _ => merged.diagnostics.push(diagnostic.clone()),
                }
            }
        }
        for ((warns, rest, help), keys) in notes {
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
        match session.current_output() {
            Some(output) => self.over(&output).into_owned(),
            None => session.snapshot(),
        }
    }
}
