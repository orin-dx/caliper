//! The checker's answers over an eager session's structural output (ADR 0022, ADR 0026).
//!
//! A change is applied and published structurally first; [`Checked::refine`] asks the checker afterwards for the
//! components the change re-resolved, and [`Checked::over`] is the output with its answers in place, the one a cold
//! `extract` with the checker gives for the same files. A component keeps its last answer until a change re-resolves
//! it: the structural pass names the components an edit to a file reaches, and the checker reads the same imports.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use caliper_docgen_core::pipeline::{ComponentAnswer, IncrementalUpdate, WatchSession, awaits_checker};
use caliper_docgen_core::types::{Diagnostic, DiagnosticCode, DiagnosticSeverity, ExtractionOutput, Superseded};

#[derive(Default)]
pub(crate) struct Checked {
    held: Mutex<BTreeMap<String, ComponentAnswer>>,
}

impl Checked {
    fn held(&self) -> MutexGuard<'_, BTreeMap<String, ComponentAnswer>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drops what the checker said about `keys`: a change re-resolved them.
    pub(crate) fn forget(&self, keys: &[String]) {
        let mut held = self.held();
        for key in keys {
            held.remove(key);
        }
    }

    pub(crate) fn forget_all(&self) {
        self.held().clear();
    }

    /// The output's components the checker has not answered for yet.
    fn unanswered(&self, output: &ExtractionOutput) -> Vec<String> {
        let held = self.held();
        output.components.keys().filter(|key| !held.contains_key(*key)).cloned().collect()
    }

    /// `output` with each held component in place of the structural one, and the diagnostics those answers replace.
    pub(crate) fn over<'a>(&self, output: &'a ExtractionOutput) -> Cow<'a, ExtractionOutput> {
        let held = self.held();
        let answered: Vec<(&String, &ComponentAnswer)> =
            held.iter().filter(|(key, _)| output.components.contains_key(*key)).collect();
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
            diagnostic.affects.retain(|key| !held.contains_key(key));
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

    /// Asks the checker for every component it has not answered for, and waits for it up to the session's wait. An
    /// answer that is the structural one because the checker was too slow is not held, so the next call asks again;
    /// nothing is held when a change was applied meanwhile. The change from the output held before to the one held now,
    /// as the update a client holding the earlier one applies; `None` when nothing was answered.
    pub(crate) fn refine(&self, session: &WatchSession) -> Option<IncrementalUpdate> {
        let before = session.current_output()?;
        let keys = self.unanswered(&before);
        if keys.is_empty() {
            return None;
        }
        let revision = session.revision();
        let was = self.over(&before).into_owned();
        let answered = session.components(&keys);
        if session.revision() != revision {
            return None;
        }
        let mut refined = Vec::new();
        {
            let mut held = self.held();
            for (key, answer) in keys.into_iter().zip(answered) {
                let Some(answer) = answer.filter(|answer| !awaits_checker(answer)) else { continue };
                refined.push((key.clone(), answer.entry.clone()));
                held.insert(key, answer);
            }
        }
        if refined.is_empty() {
            return None;
        }
        let now = self.over(&before);
        let removed_diagnostics = was.diagnostics.iter().filter(|d| !now.diagnostics.contains(d)).cloned().collect();
        let diagnostics = now.diagnostics.iter().filter(|d| !was.diagnostics.contains(d)).cloned().collect();
        let (updated_keys, updated_components): (Vec<_>, Vec<_>) = refined.into_iter().unzip();
        let affected_files = {
            let mut files: Vec<_> = updated_components.iter().map(|entry| entry.file_path.clone()).collect();
            files.sort();
            files.dedup();
            files
        };
        Some(IncrementalUpdate {
            revision,
            updated_components,
            updated_keys,
            removed_keys: Vec::new(),
            updated_enums: BTreeMap::new(),
            removed_enums: Vec::new(),
            affected_files,
            diagnostics,
            removed_diagnostics,
            duration_ms: 0,
        })
    }

    /// The component under `key` as the output has it now, with the checker's answer when it gave one.
    pub(crate) fn entry(&self, key: &str) -> Option<caliper_docgen_core::types::ComponentEntry> {
        self.held().get(key).map(|answer| answer.entry.clone())
    }
}
