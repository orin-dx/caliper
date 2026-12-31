//! `sessionRefine`'s update: what the checker's answers changed in the output a client holds.

use std::collections::BTreeMap;

use caliper_docgen_core::pipeline::{CheckerAnswers, IncrementalUpdate, WatchSession};

/// Asks the checker for every component of `session` it has not answered for, and returns the change from the output
/// held before to the one held now as the update a client holding the earlier one applies; `None` when nothing was
/// answered.
pub(crate) fn refine(answers: &CheckerAnswers, session: &WatchSession) -> Option<IncrementalUpdate> {
    let (revision, before) = session.published()?;
    let keys = answers.unanswered(&before, revision);
    let was = answers.over(&before, revision).into_owned();
    let refined = answers.refine(session, &keys);
    if refined.keys.is_empty() {
        return None;
    }
    let now = answers.over(&before, revision);
    let removed_diagnostics = was.diagnostics.iter().filter(|d| !now.diagnostics.contains(d)).cloned().collect();
    let diagnostics = now.diagnostics.iter().filter(|d| !was.diagnostics.contains(d)).cloned().collect();
    let updated_components: Vec<_> = refined.keys.iter().filter_map(|key| answers.entry(key, revision)).collect();
    let mut affected_files: Vec<_> = updated_components.iter().map(|entry| entry.file_path.clone()).collect();
    affected_files.sort();
    affected_files.dedup();
    Some(IncrementalUpdate {
        revision,
        updated_components,
        updated_keys: refined.keys,
        removed_keys: Vec::new(),
        updated_enums: BTreeMap::new(),
        removed_enums: Vec::new(),
        affected_files,
        diagnostics,
        removed_diagnostics,
        duration_ms: 0,
    })
}
