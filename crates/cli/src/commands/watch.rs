use std::io::IsTerminal;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use caliper_docgen_core::pipeline::{CheckerAnswers, PipelineOptions, Reach, WatchSession};
use caliper_docgen_core::types::{Diagnostic, DiagnosticCode, DiagnosticSeverity, ExtractionOutput};
use camino::Utf8PathBuf;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use miette::{IntoDiagnostic, Result};
use watchexec_signals::Signal;

use crate::config::{BuildOptionsArgs, ConfigSource, build_options};
use crate::output::{print_diagnostics, print_error_diagnostics, print_summary, write_atomic};

/// Watch mode never runs `--strict` — there's no CLI flag for it — so this is always `exit_code(false)`.
fn watch_exit_code(output: &ExtractionOutput) -> i32 {
    output.exit_code(false)
}

/// The checker's answers over the session's structural output (ADR 0022, ADR 0026).
///
/// Every change is applied and published structurally first. The checker is asked afterwards, the components the change
/// re-resolved first and then every other, and what it answers is published over the structural output, so a slow
/// checker delays the checker's props and nothing else. Every answer is dropped by a change: the checker's program may
/// reach the edited file where the structural pass does not (`CheckerAnswers`).
pub(crate) struct Checked {
    enabled: bool,
    answers: CheckerAnswers,
}

impl Checked {
    /// Nothing is asked: the session has no checker, so its structural output is what is published.
    pub(crate) fn off() -> Self {
        Self { enabled: false, answers: CheckerAnswers::default() }
    }

    fn on() -> Self {
        Self { enabled: true, answers: CheckerAnswers::default() }
    }

    /// The session's cumulative output with the checker's answers over it.
    fn output(&self, session: &WatchSession) -> ExtractionOutput {
        self.answers.output(session)
    }
}

/// How long the checker may take over a component before its structural props stand: as `extract`, the run waits.
const CHECKER_WAIT: Duration = Duration::from_millis(crate::DEFAULT_SEMANTIC_TIMEOUT_MS);

/// A warm checker for the project that holds the first source directory, started in the background; `None` with no
/// project directory.
fn warm_checker(options: &PipelineOptions) -> Option<Arc<caliper_docgen_semantic::OnDemand>> {
    let root = options
        .src_dirs
        .first()
        .and_then(|dir| caliper_docgen_core::canonical_path::canonicalize(dir).ok())
        .or_else(|| std::env::current_dir().ok().and_then(|dir| Utf8PathBuf::from_path_buf(dir).ok()))?;
    let mut config = caliper_docgen_semantic::OnDemandConfig::new(root.clone());
    config.tsconfig = options
        .tsconfig_path
        .clone()
        .or_else(|| root.ancestors().map(|dir| dir.join("tsconfig.json")).find(|file| file.is_file()));
    let checker = caliper_docgen_semantic::OnDemand::new(config);
    Some(Arc::new(checker))
}

/// A session over `options`, with the warm checker attached when `options.checker` is on.
fn session_for(options: &PipelineOptions) -> (Arc<WatchSession>, Checked) {
    let session = WatchSession::new(options.clone());
    match options.checker.then(|| warm_checker(options)).flatten() {
        Some(checker) => (Arc::new(session.with_semantic(checker, CHECKER_WAIT)), Checked::on()),
        None => (Arc::new(session), Checked::off()),
    }
}

/// Asks the checker for `first` and then for every other component, publishing the output with its answers after each
/// batch that gave any: the second output of a change, after the structural one.
fn follow_with_checker(
    session: &WatchSession,
    checked: &Checked,
    first: &[String],
    quiet: bool,
    out: Option<&str>,
    exit_code: &AtomicI32,
) {
    if !checked.enabled {
        return;
    }
    let revision = session.revision();
    // A component the checker was too slow for is asked again once it has the others: its work went on meanwhile.
    // Each pass that answers anything shrinks what is left, so this ends.
    let ask = |keys: &[String]| {
        let mut pending = keys.to_vec();
        while !pending.is_empty() {
            let refined = checked.answers.refine(session, &pending);
            if refined.keys.is_empty() {
                return;
            }
            if quiet {
                print_error_diagnostics(&refined.diagnostics);
            } else {
                use owo_colors::OwoColorize;
                println!("  {}  {}", "checker".dimmed(), refined.keys.join(", ").bold());
                print_diagnostics(&refined.diagnostics);
            }
            publish(&checked.output(session), out, exit_code);
            pending = checked.answers.pending(&pending);
        }
    };
    ask(first);
    // A newer change asks for everything again, so the rest of this one's answers would be dropped.
    if session.revision() != revision {
        return;
    }
    // What a change left held is not asked again: its answer is the checker's for the files as they are.
    let rest: Vec<String> =
        checked.answers.pending(&session.component_keys()).into_iter().filter(|key| !first.contains(key)).collect();
    ask(&rest);
}

/// Builds the options, prints the banner, and runs the first extraction. Key shortcuts are advertised only when
/// `interactive`. The structural output is published first; the checker's follows once it has answered every component.
fn start_session(
    args: &crate::WatchArgs,
    quiet: bool,
    interactive: bool,
    config: ConfigSource<'_>,
) -> Result<(PipelineOptions, Arc<WatchSession>, Checked, Arc<AtomicI32>)> {
    use indicatif::{ProgressBar, ProgressStyle};
    use owo_colors::OwoColorize;

    let options = build_options(BuildOptionsArgs {
        src: &args.src,
        cache_dir: None,
        no_cache: false,
        html_attributes: None,
        config,
        extra_builtins: &[],
        load_dependencies: args.load_dependencies,
        no_load_dependencies: args.no_load_dependencies,
        collapse_inherited_props: args.collapse_inherited_props.map(Into::into),
    })?;
    let mut options = options;
    if args.no_checker {
        options.checker = false;
    }

    if !quiet {
        println!();
        let hint = if interactive { "  (press q to quit, r to re-extract)" } else { "" };
        println!(
            "  {}  {} watching {}{}",
            "⚡".yellow(),
            "caliper-docgen".bold(),
            options.src_dirs.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", ").cyan(),
            hint.dimmed()
        );
        println!();
    }

    let pb = if !quiet {
        let pb = ProgressBar::new_spinner();
        pb.set_style(ProgressStyle::default_spinner().template("{spinner:.cyan} {msg}").into_diagnostic()?);
        pb.set_message("Extracting...");
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        Some(pb)
    } else {
        None
    };

    let (session, checked) = session_for(&options);
    let first = session.initialize();

    if let Some(pb) = pb {
        pb.finish_and_clear();
    }
    if quiet {
        print_error_diagnostics(&first.diagnostics);
    } else {
        print_summary(&first, false);
        print_diagnostics(&first.diagnostics);
    }

    let exit_code = Arc::new(AtomicI32::new(0));
    publish(&first, args.out.as_deref(), &exit_code);
    follow_with_checker(&session, &checked, &[], quiet, args.out.as_deref(), &exit_code);
    Ok((options, session, checked, exit_code))
}

/// Tracks the exit code from the whole `snapshot` (plus any `--out` delivery failure) and rewrites `--out` with it.
fn publish(snapshot: &ExtractionOutput, out: Option<&str>, exit_code: &AtomicI32) {
    let write_failure = out.and_then(|out| write_snapshot(out, snapshot));
    let code = if write_failure.is_some() { 2 } else { watch_exit_code(snapshot) };
    exit_code.store(code, Ordering::Relaxed);
    if let Some(failure) = write_failure {
        print_diagnostics(&[failure]);
    }
}

/// `Some(exit code)` when `key` quits. Raw mode turns off ISIG, so Ctrl-C arrives here as a key, not SIGINT. `r`
/// extracts everything again, for changes the watcher cannot see (a package's files in `node_modules`).
fn handle_key(
    key: KeyEvent,
    session: &WatchSession,
    checked: &Checked,
    quiet: bool,
    out: Option<&str>,
    exit_code: &AtomicI32,
) -> Option<i32> {
    match key.code {
        KeyCode::Char('q') => Some(exit_code.load(Ordering::Relaxed)),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(exit_code.load(Ordering::Relaxed)),
        KeyCode::Char('r') => {
            checked.answers.forget();
            let output = session.rebuild();
            if quiet {
                print_error_diagnostics(&output.diagnostics);
            } else {
                print_summary(&output, false);
                print_diagnostics(&output.diagnostics);
            }
            publish(&output, out, exit_code);
            follow_with_checker(session, checked, &[], quiet, out, exit_code);
            None
        }
        _ => None,
    }
}

/// Feeds key presses to `on_key` until it returns an exit code; `Err` once input can no longer be read.
fn read_keys(
    mut next: impl FnMut() -> std::io::Result<Event>,
    mut on_key: impl FnMut(KeyEvent) -> Option<i32>,
) -> std::io::Result<i32> {
    loop {
        if let Event::Key(key) = next()?
            && let Some(code) = on_key(key)
        {
            return Ok(code);
        }
    }
}

/// Raw mode is for reading single keys, but it also turns off output processing, so every `\n` printed during the
/// session would leave the cursor in its column. Turn output processing back on; input stays raw.
#[cfg(unix)]
fn keep_output_processing() -> std::io::Result<()> {
    use rustix::termios::{OptionalActions, OutputModes, tcgetattr, tcsetattr};

    let stdin = std::io::stdin();
    let mut termios = tcgetattr(&stdin)?;
    termios.output_modes |= OutputModes::OPOST | OutputModes::ONLCR;
    tcsetattr(&stdin, OptionalActions::Now, &termios)?;
    Ok(())
}

#[cfg(not(unix))]
fn keep_output_processing() -> std::io::Result<()> {
    Ok(())
}

fn spawn_keyboard_thread(
    session: Arc<WatchSession>,
    checked: Arc<Checked>,
    quiet: bool,
    out: Option<String>,
    exit_code: Arc<AtomicI32>,
) {
    std::thread::spawn(move || {
        if let Err(error) = crossterm::terminal::enable_raw_mode() {
            tracing::warn!("key shortcuts unavailable: {error}");
            return;
        }
        if let Err(error) = keep_output_processing() {
            tracing::warn!("output lines may not start at column 0: {error}");
        }
        let quit = read_keys(crossterm::event::read, |key| {
            handle_key(key, &session, &checked, quiet, out.as_deref(), &exit_code)
        });
        crossterm::terminal::disable_raw_mode().ok();
        match quit {
            // watchexec has no graceful-quit handle reachable from this thread, so this hard-exits, with the tracked
            // code so a session that quit on an unresolved error still fails the shell.
            Ok(code) => {
                #[allow(
                    clippy::exit,
                    reason = "the keyboard quit runs off the main thread, which watchexec never returns to"
                )]
                std::process::exit(code);
            }
            Err(error) => tracing::warn!("key shortcuts stopped: {error}; stop watching with Ctrl-C"),
        }
    });
}

/// watchexec swallows the signals its handler doesn't act on, so these must end the session explicitly.
fn ends_session(signal: Signal) -> bool {
    matches!(signal, Signal::Interrupt | Signal::Terminate | Signal::Hangup | Signal::Quit)
}

/// inotify reports opening and reading a file, and applying a change reads it: acting on those reads would apply the
/// file again, endlessly.
fn is_read(event: &watchexec_events::Event) -> bool {
    use watchexec_events::Tag;
    use watchexec_events::filekind::FileEventKind;

    event.tags.iter().any(|tag| matches!(tag, Tag::FileEventKind(FileEventKind::Access(_))))
}

/// Puts the terminal back in cooked mode when the session ends, however it ends.
struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        crossterm::terminal::disable_raw_mode().ok();
    }
}

/// Returns the diagnostic to report when the snapshot can't be written to `path`.
fn write_snapshot(path: &str, snapshot: &ExtractionOutput) -> Option<Diagnostic> {
    let json = serde_json::to_string(snapshot).ok()?;
    let error = write_atomic(path, &json).err()?;
    Some(Diagnostic {
        severity: DiagnosticSeverity::Error,
        message: format!("Failed to write '{path}': {error}"),
        file: Some(path.to_owned()),
        line: None,
        column: None,
        help: Some("Check that the output path's parent directory exists and is writable.".into()),
        code: DiagnosticCode::IoError,
        affects: Vec::new(),
    })
}

/// One file-change event: applies `path` to the session, prints the delta, tracks the exit code and rewrites `--out`.
/// An event that produced no new revision (a non-source file, an excluded story) changes nothing and returns `None`.
/// Otherwise the structural output is published and the components the change re-resolved are returned: the caller
/// asks the checker for them with [`follow_with_checker`], off the thread that applies changes, so the next change is
/// never held up by the checker.
fn handle_change(
    session: &WatchSession,
    checked: &Checked,
    path: &Path,
    quiet: bool,
    out: Option<&str>,
    exit_code: &AtomicI32,
) -> Option<Vec<String>> {
    let path = camino::Utf8PathBuf::from_path_buf(path.to_owned()).ok()?;

    let before = session.revision();
    let known = session.source_file_known(&path);
    let update = session.update_file(&path);
    if update.revision == before {
        return None;
    }
    let reach = Reach::of(session, &path, known);
    checked.answers.forget_for(&reach);

    if quiet {
        print_error_diagnostics(&update.diagnostics);
    } else {
        use owo_colors::OwoColorize;
        let file = path.file_name().unwrap_or("?");
        if !update.updated_keys.is_empty() {
            println!("  {}  {}", file.dimmed(), update.updated_keys.join(", ").bold());
        }
        if !update.removed_keys.is_empty() {
            println!("  {}  removed {}", file.dimmed(), update.removed_keys.join(", "));
        }
        print_diagnostics(&update.diagnostics);
    }
    // The cumulative snapshot, not this event's delta: a clean update to one file must not reset the exit code while
    // an earlier file in the session still has an unresolved error.
    publish(&checked.output(session), out, exit_code);
    let mut first = update.updated_keys;
    if let Reach::Components(reaching) = reach {
        first.extend(reaching.into_iter().filter(|key| !first.contains(key)).collect::<Vec<_>>());
    }
    Some(first)
}

/// The source directories, and the tsconfigs, `package.json` files and lockfiles above them: editing one rebuilds the
/// session (`WatchSession::update_file`).
fn watched_paths(options: &PipelineOptions, session: &WatchSession) -> Vec<std::path::PathBuf> {
    let src_dirs = options.src_dirs.iter().map(|dir| dir.as_std_path().to_owned());
    src_dirs.chain(session.resolution_config_files().into_iter().map(Utf8PathBuf::into_std_path_buf)).collect()
}

pub fn cmd_watch(args: crate::WatchArgs, quiet: bool, config: ConfigSource<'_>) -> Result<i32> {
    // Without a terminal on stdin (CI, a pipe, a service) there are no keys to read, and reading anyway fails at once.
    let interactive = std::io::stdin().is_terminal();
    let (options, session, checked, exit_code) = start_session(&args, quiet, interactive, config)?;
    let checked = Arc::new(checked);

    let _restore_terminal = interactive.then_some(RestoreTerminal);
    if interactive {
        spawn_keyboard_thread(session.clone(), checked.clone(), quiet, args.out.clone(), exit_code.clone());
    }

    // watchexec's constructor is synchronous even though its event loop is async.
    let watched = watched_paths(&options, &session);

    let rt = tokio::runtime::Runtime::new().into_diagnostic()?;
    let handler_exit_code = exit_code.clone();
    rt.block_on(async move {
        use watchexec::Watchexec;

        let wx = Watchexec::new(move |mut action| {
            if action.signals().any(ends_session) {
                action.quit();
                return action;
            }
            for event in action.events.iter().filter(|event| !is_read(event)) {
                for (path, _) in event.paths() {
                    let Some(asked) =
                        handle_change(&session, &checked, path, quiet, args.out.as_deref(), &handler_exit_code)
                    else {
                        continue;
                    };
                    let (session, checked, out, exit_code) =
                        (session.clone(), checked.clone(), args.out.clone(), handler_exit_code.clone());
                    std::thread::spawn(move || {
                        follow_with_checker(&session, &checked, &asked, quiet, out.as_deref(), &exit_code);
                    });
                }
            }
            action
        })
        .into_diagnostic()?;

        wx.config.pathset(watched);
        wx.main().await.into_diagnostic()??;
        Ok::<(), miette::Error>(())
    })?;

    Ok(exit_code.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::TempDir;

    fn empty_output() -> ExtractionOutput {
        ExtractionOutput {
            components: Default::default(),
            enums: Default::default(),
            diagnostics: vec![],
            stats: Default::default(),
        }
    }

    #[test]
    fn watch_exit_code_mirrors_extraction_output_exit_code_non_strict() {
        assert_eq!(watch_exit_code(&empty_output()), 0);

        let with_error = ExtractionOutput {
            diagnostics: vec![Diagnostic {
                severity: DiagnosticSeverity::Error,
                message: "boom".into(),
                file: None,
                line: None,
                column: None,
                help: None,
                code: DiagnosticCode::Unknown,
                affects: Vec::new(),
            }],
            ..empty_output()
        };
        assert_eq!(watch_exit_code(&with_error), 2);
    }

    const WIDGET: &str = "export function Widget(props: { label: string }) { return null; }\n";

    /// A session over `src`; the DTS cache lives in `scratch` so it never lands inside the watched tree.
    fn session_over(src: &TempDir, scratch: &TempDir) -> WatchSession {
        WatchSession::new(PipelineOptions {
            src_dirs: vec![Utf8PathBuf::from_path_buf(src.path().to_owned()).unwrap()],
            cache_dir: Some(Utf8PathBuf::from_path_buf(scratch.path().join("cache")).unwrap()),
            ..Default::default()
        })
    }

    fn prop_names(written: &serde_json::Value, component: &str) -> Vec<String> {
        let sets = written["components"][component]["props"].as_array().unwrap();
        let mut names: Vec<String> = sets
            .iter()
            .flat_map(|set| written["propSets"][set.as_str().unwrap()].as_object().unwrap().keys().cloned())
            .collect();
        names.sort();
        names
    }

    /// A project whose `Widget` and `Other` take their props from `types.ts` and whose `Plain` takes none from it.
    fn checked_project(root: &TempDir) -> PipelineOptions {
        let dir = Utf8PathBuf::from_path_buf(root.path().canonicalize().unwrap()).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("tsconfig.json"), r#"{ "compilerOptions": { "jsx": "preserve", "strict": true } }"#)
            .unwrap();
        std::fs::write(dir.join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.join("src/types.ts"),
            "export const make = () => ({ size: 1 });\nexport type Made = ReturnType<typeof make>;\n",
        )
        .unwrap();
        for name in ["Widget", "Other"] {
            std::fs::write(
                dir.join(format!("src/{name}.tsx")),
                format!("import type {{ Made }} from './types';\nexport function {name}(props: {{ made: Made }}) {{ return null; }}\n"),
            )
            .unwrap();
        }
        std::fs::write(
            dir.join("src/Plain.tsx"),
            "const make = () => ({ plain: true });\nexport function Plain(props: { made: ReturnType<typeof make> }) { return null; }\n",
        )
        .unwrap();
        PipelineOptions {
            src_dirs: vec![dir.join("src")],
            tsconfig_path: Some(dir.join("tsconfig.json")),
            cache_dir: Some(dir.join("cache")),
            use_cache: false,
            ..Default::default()
        }
    }

    /// What `extract` with the checker gives for the files as they are now.
    fn cold(options: &PipelineOptions) -> serde_json::Value {
        let mut output = caliper_docgen_core::pipeline::extract(options);
        crate::commands::extract::apply_checker(options, false, None, &mut output);
        output.stats = Default::default();
        serde_json::to_value(&output).unwrap()
    }

    fn held(output: &ExtractionOutput) -> serde_json::Value {
        let mut output = output.clone();
        output.stats = Default::default();
        serde_json::to_value(&output).unwrap()
    }

    #[test]
    fn every_output_of_a_watch_with_the_checker_is_what_a_cold_extract_gives_for_the_same_files() {
        let root = TempDir::new().unwrap();
        let options = checked_project(&root);
        let (session, checked) = session_for(&options);
        assert!(checked.enabled);
        let first = session.initialize();
        let all: Vec<String> = first.components.keys().cloned().collect();
        assert_eq!(all, ["Other", "Plain", "Widget"]);

        // Structural until the checker is asked: the published output is the structural one.
        assert_eq!(held(&checked.output(&session)), held(&first));
        checked.answers.refine(&session, &all);
        assert_eq!(held(&checked.output(&session)), cold(&options), "the first output");

        // An edit to the file two components read: every component is asked again, not only the two the structural
        // pass names.
        let types = options.src_dirs[0].join("types.ts");
        std::fs::write(
            &types,
            "export const make = () => ({ size: 'one', unit: 'px' });\nexport type Made = ReturnType<typeof make>;\n",
        )
        .unwrap();
        let update = session.update_file(&types);
        assert_eq!(update.updated_keys, ["Other", "Widget"]);
        checked.answers.forget();
        let structural = held(&checked.output(&session));
        assert_ne!(structural, cold(&options), "between the two outputs of a change, the checker's props are missing");
        checked.answers.refine(&session, &session.component_keys());
        assert_eq!(held(&checked.output(&session)), cold(&options), "the output after an edit to a dependency");

        // An edit to a component: only it is asked.
        let widget = options.src_dirs[0].join("Widget.tsx");
        std::fs::write(
            &widget,
            "import type { Made } from './types';\nexport function Widget(props: { made: Made; extra: Made }) { return null; }\n",
        )
        .unwrap();
        let update = session.update_file(&widget);
        assert_eq!(update.updated_keys, ["Widget"]);
        checked.answers.forget();
        checked.answers.refine(&session, &session.component_keys());
        assert_eq!(held(&checked.output(&session)), cold(&options), "the output after an edit to a component");

        // A removal leaves nothing of the component behind.
        std::fs::remove_file(&widget).unwrap();
        session.update_file(&widget);
        checked.answers.forget();
        checked.answers.refine(&session, &session.component_keys());
        assert_eq!(held(&checked.output(&session)), cold(&options), "the output after a removal");
    }

    /// Counts what the session asks of the checker it wraps.
    struct Counting {
        inner: Arc<caliper_docgen_semantic::OnDemand>,
        requests: std::sync::atomic::AtomicUsize,
        targets: std::sync::atomic::AtomicUsize,
    }

    impl caliper_docgen_core::types::semantic::SemanticProvider for Counting {
        fn request(
            &self,
            targets: Vec<caliper_docgen_core::types::semantic::SemanticTarget>,
        ) -> std::sync::mpsc::Receiver<caliper_docgen_core::types::semantic::SemanticOutcome> {
            self.requests.fetch_add(1, Ordering::Relaxed);
            self.targets.fetch_add(targets.len(), Ordering::Relaxed);
            self.inner.request(targets)
        }

        fn request_at(
            &self,
            targets: Vec<caliper_docgen_core::types::semantic::SemanticTarget>,
            priority: caliper_docgen_core::types::semantic::SharedPriority,
            delivery: caliper_docgen_core::types::semantic::Delivery,
        ) {
            self.requests.fetch_add(1, Ordering::Relaxed);
            self.targets.fetch_add(targets.len(), Ordering::Relaxed);
            self.inner.request_at(targets, priority, delivery);
        }

        fn changed(&self, change: caliper_docgen_core::types::semantic::SourceChange) {
            self.inner.changed(change);
        }
    }

    /// `A` takes the type of a value a declaration file it references gives a module, which the structural pass does not
    /// follow: an edit to that file does not name `A`, and the checker's answer for it must still be asked for again.
    #[test]
    fn an_edit_reaches_a_component_the_structural_pass_does_not_connect_to_it() {
        let root = TempDir::new().unwrap();
        let options = checked_project(&root);
        let src = &options.src_dirs[0];
        let ambient = |size: &str| format!("declare module 'virt' {{ export const value: {{ size: {size} }}; }}\n");
        std::fs::write(src.join("ambient.d.ts"), ambient("number")).unwrap();
        std::fs::write(
            src.join("a.tsx"),
            "/// <reference path=\"./ambient.d.ts\" />\nimport { value } from 'virt';\nexport function A(props: { v: typeof value }) { return null; }\n",
        )
        .unwrap();
        let counting = Arc::new(Counting {
            inner: warm_checker(&options).unwrap(),
            requests: Default::default(),
            targets: Default::default(),
        });
        let session = WatchSession::new(options.clone()).with_semantic(counting.clone(), CHECKER_WAIT);
        let checked = Checked::on();
        let first = session.initialize();
        let all: Vec<String> = first.components.keys().cloned().collect();
        checked.answers.refine(&session, &all);
        assert_eq!(counting.requests.load(Ordering::Relaxed), 1, "one request for every component, as extract asks");
        assert_eq!(counting.targets.load(Ordering::Relaxed), all.len());

        std::fs::write(src.join("ambient.d.ts"), ambient("string")).unwrap();
        let update = session.update_file(&src.join("ambient.d.ts"));
        assert!(
            !update.updated_keys.contains(&"A".to_owned()),
            "the structural pass must miss A: {:?}",
            update.updated_keys
        );
        checked.answers.forget();
        let before = counting.targets.load(Ordering::Relaxed);
        checked.answers.refine(&session, &session.component_keys());

        // Every component is asked again, in one request: the cost of not knowing which programs the edit reached.
        assert_eq!(counting.requests.load(Ordering::Relaxed), 2);
        assert_eq!(counting.targets.load(Ordering::Relaxed) - before, all.len());
        let held_now = held(&checked.output(&session));
        assert_eq!(held_now, cold(&options), "A's props are what a cold extract gives");
        let output = checked.output(&session);
        let props = serde_json::to_value(&output.components["A"]).unwrap();
        let set = held_now["components"]["A"]["props"][0].as_str().unwrap().to_owned();
        let prop = held_now["props"][held_now["propSets"][&set]["v"].as_str().unwrap()].clone();
        assert_eq!(prop["type"]["fields"][0]["propType"]["kind"], "string", "A: {props}");
    }

    /// Drops the answers the moment the checker is asked, as a change applied while it answers does.
    struct Forgetting {
        inner: Arc<caliper_docgen_semantic::OnDemand>,
        answers: Arc<CheckerAnswers>,
    }

    impl caliper_docgen_core::types::semantic::SemanticProvider for Forgetting {
        fn request(
            &self,
            targets: Vec<caliper_docgen_core::types::semantic::SemanticTarget>,
        ) -> std::sync::mpsc::Receiver<caliper_docgen_core::types::semantic::SemanticOutcome> {
            self.answers.forget();
            self.inner.request(targets)
        }

        fn request_at(
            &self,
            targets: Vec<caliper_docgen_core::types::semantic::SemanticTarget>,
            priority: caliper_docgen_core::types::semantic::SharedPriority,
            delivery: caliper_docgen_core::types::semantic::Delivery,
        ) {
            self.answers.forget();
            self.inner.request_at(targets, priority, delivery);
        }
    }

    #[test]
    fn an_answer_asked_for_before_a_change_is_not_kept_after_it() {
        let root = TempDir::new().unwrap();
        let options = checked_project(&root);
        let answers = Arc::new(CheckerAnswers::default());
        let provider = Forgetting { inner: warm_checker(&options).unwrap(), answers: answers.clone() };
        let session = WatchSession::new(options).with_semantic(Arc::new(provider), CHECKER_WAIT);
        let first = session.initialize();

        let refined = answers.refine(&session, &session.component_keys());

        assert_eq!(refined.keys, Vec::<String>::new());
        assert_eq!(answers.unanswered(&first), ["Other", "Plain", "Widget"]);
    }

    #[test]
    fn a_change_is_published_before_the_checker_is_asked() {
        let root = TempDir::new().unwrap();
        let options = checked_project(&root);
        let (session, checked) = session_for(&options);
        let first = session.initialize();
        checked.answers.refine(&session, &first.components.keys().cloned().collect::<Vec<_>>());
        let out = root.path().join("out.json");
        let types = options.src_dirs[0].join("types.ts");
        std::fs::write(
            &types,
            "export const make = () => ({ size: 'one' });\nexport type Made = ReturnType<typeof make>;\n",
        )
        .unwrap();

        let update = session.update_file(&types);
        checked.answers.forget();
        publish(&checked.output(&session), out.to_str(), &AtomicI32::new(0));
        let structural = std::fs::read_to_string(&out).unwrap();
        follow_with_checker(&session, &checked, &update.updated_keys, true, out.to_str(), &AtomicI32::new(0));
        let followed = std::fs::read_to_string(&out).unwrap();

        assert_ne!(structural, followed, "the checker's props follow the structural output");
        let (mut written, mut expected): (serde_json::Value, serde_json::Value) =
            (serde_json::from_str(&followed).unwrap(), cold(&options));
        written.as_object_mut().unwrap().remove("stats");
        expected.as_object_mut().unwrap().remove("stats");
        assert_eq!(written, expected, "and --out ends with what a cold extract gives");
    }

    /// Gives the first request for `Plain` to the checker late, as a checker with a queue does.
    struct Late {
        inner: Arc<caliper_docgen_semantic::OnDemand>,
        held_back: std::sync::atomic::AtomicBool,
    }

    impl caliper_docgen_core::types::semantic::SemanticProvider for Late {
        fn request(
            &self,
            targets: Vec<caliper_docgen_core::types::semantic::SemanticTarget>,
        ) -> std::sync::mpsc::Receiver<caliper_docgen_core::types::semantic::SemanticOutcome> {
            self.inner.request(targets)
        }

        fn request_at(
            &self,
            targets: Vec<caliper_docgen_core::types::semantic::SemanticTarget>,
            priority: caliper_docgen_core::types::semantic::SharedPriority,
            delivery: caliper_docgen_core::types::semantic::Delivery,
        ) {
            if targets.iter().any(|target| target.key == "Plain") && !self.held_back.swap(true, Ordering::Relaxed) {
                let inner = self.inner.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(900));
                    inner.request_at(targets, priority, delivery);
                });
                return;
            }
            self.inner.request_at(targets, priority, delivery);
        }

        fn changed(&self, change: caliper_docgen_core::types::semantic::SourceChange) {
            self.inner.changed(change);
        }
    }

    #[test]
    fn a_component_the_checker_was_too_slow_for_is_asked_again_until_it_answers() {
        let root = TempDir::new().unwrap();
        let options = checked_project(&root);
        let provider = Late { inner: warm_checker(&options).unwrap(), held_back: Default::default() };
        let session =
            WatchSession::new(options.clone()).with_semantic(Arc::new(provider), std::time::Duration::from_millis(600));
        let answers = CheckerAnswers::default();
        let checked = Checked { enabled: true, answers };
        let out = root.path().join("out.json");
        let first = session.initialize();

        follow_with_checker(&session, &checked, &[], true, out.to_str(), &AtomicI32::new(0));

        assert_eq!(checked.answers.unanswered(&first), Vec::<String>::new());
        let (mut written, mut expected): (serde_json::Value, serde_json::Value) =
            (serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap(), cold(&options));
        written.as_object_mut().unwrap().remove("stats");
        expected.as_object_mut().unwrap().remove("stats");
        assert_eq!(written, expected, "the slow component's props are the checker's, as in a cold extract");
    }

    /// A session over `checked_project` with a barrel and a component that reach `types.ts` only through imports.
    fn reach_project(root: &TempDir) -> (PipelineOptions, WatchSession) {
        let options = checked_project(root);
        let src = &options.src_dirs[0];
        std::fs::write(src.join("barrel.ts"), "export * from './types';\n").unwrap();
        std::fs::write(
            src.join("Wrapper.tsx"),
            "import type { Made } from './barrel';\nexport function Wrapper(props: { made: Made }) { return null; }\n",
        )
        .unwrap();
        let session = WatchSession::new(options.clone());
        drop(session.initialize());
        (options, session)
    }

    #[test]
    fn a_change_reaches_the_components_that_import_the_file_through_any_chain_of_imports() {
        let root = TempDir::new().unwrap();
        let (options, session) = reach_project(&root);
        let types = options.src_dirs[0].join("types.ts");

        let reach = Reach::of(&session, &types, true);

        assert_eq!(reach, Reach::Components(vec!["Other".to_owned(), "Widget".to_owned(), "Wrapper".to_owned()]));
    }

    #[test]
    fn a_change_to_a_declaration_file_reaches_every_component() {
        let root = TempDir::new().unwrap();
        let (options, session) = reach_project(&root);
        let ambient = options.src_dirs[0].join("ambient.d.ts");
        std::fs::write(&ambient, "export declare const value: number;\n").unwrap();

        assert_eq!(Reach::of(&session, &ambient, true), Reach::Every);
    }

    #[test]
    fn a_change_to_a_script_with_no_imports_or_exports_reaches_every_component() {
        let root = TempDir::new().unwrap();
        let (options, session) = reach_project(&root);
        let script = options.src_dirs[0].join("globals.ts");
        std::fs::write(&script, "var shared = 1;\n").unwrap();

        assert_eq!(Reach::of(&session, &script, true), Reach::Every);
    }

    #[test]
    fn a_change_to_a_file_that_declares_global_reaches_every_component() {
        let root = TempDir::new().unwrap();
        let (options, session) = reach_project(&root);
        let augmenting = options.src_dirs[0].join("augment.ts");
        std::fs::write(&augmenting, "export {};\ndeclare global { interface Window { shared: number } }\n").unwrap();

        assert_eq!(Reach::of(&session, &augmenting, true), Reach::Every);
    }

    #[test]
    fn a_new_file_reaches_every_component() {
        let root = TempDir::new().unwrap();
        let (options, session) = reach_project(&root);
        let fresh = options.src_dirs[0].join("fresh.ts");
        std::fs::write(&fresh, "export const fresh = 1;\n").unwrap();

        assert_eq!(Reach::of(&session, &fresh, false), Reach::Every);
    }

    #[test]
    fn a_change_to_a_tsconfig_reaches_every_component() {
        let root = TempDir::new().unwrap();
        let (options, session) = reach_project(&root);
        let tsconfig = options.tsconfig_path.clone().unwrap();

        assert_eq!(Reach::of(&session, &tsconfig, true), Reach::Every);
    }

    #[test]
    fn a_change_to_a_package_json_reaches_every_component() {
        let root = TempDir::new().unwrap();
        let (options, session) = reach_project(&root);
        let package = options.src_dirs[0].parent().unwrap().join("package.json");
        std::fs::write(&package, "{ \"dependencies\": { \"export\": \"1\" } }\n").unwrap();

        assert_eq!(Reach::of(&session, &package, true), Reach::Every);
    }

    #[test]
    fn a_change_asks_the_checker_again_only_for_the_components_it_reaches_and_ends_where_a_cold_extract_does() {
        let root = TempDir::new().unwrap();
        let options = checked_project(&root);
        let counting = Arc::new(Counting {
            inner: warm_checker(&options).unwrap(),
            requests: Default::default(),
            targets: Default::default(),
        });
        let session = WatchSession::new(options.clone()).with_semantic(counting.clone(), CHECKER_WAIT);
        let checked = Checked::on();
        let out = root.path().join("out.json");
        drop(session.initialize());
        follow_with_checker(&session, &checked, &[], true, out.to_str(), &AtomicI32::new(0));
        assert_eq!(counting.targets.load(Ordering::Relaxed), 3);
        let types = options.src_dirs[0].join("types.ts");
        std::fs::write(
            &types,
            "export const make = () => ({ size: 'one' });\nexport type Made = ReturnType<typeof make>;\n",
        )
        .unwrap();

        let first =
            handle_change(&session, &checked, types.as_std_path(), true, out.to_str(), &AtomicI32::new(0)).unwrap();
        follow_with_checker(&session, &checked, &first, true, out.to_str(), &AtomicI32::new(0));

        assert_eq!(counting.targets.load(Ordering::Relaxed) - 3, 2, "Widget and Other, not Plain");
        let (mut written, mut expected): (serde_json::Value, serde_json::Value) =
            (serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap(), cold(&options));
        written.as_object_mut().unwrap().remove("stats");
        expected.as_object_mut().unwrap().remove("stats");
        assert_eq!(written, expected);
    }

    /// Two components that take a type from one file that names an unresolvable import and a mapped type, so structural
    /// diagnostics name both and the checker adds notes about both.
    fn shared_diagnostics_project(root: &TempDir) -> PipelineOptions {
        let options = checked_project(root);
        let src = &options.src_dirs[0];
        std::fs::write(
            src.join("shared.ts"),
            "import type { Gone } from 'not-installed';\nexport type Shared = { gone: Gone; mapped: { [K in 'a' | 'b']?: number }; made: ReturnType<typeof make> };\nconst make = () => ({ n: 1 });\n",
        )
        .unwrap();
        for name in ["First", "Second"] {
            std::fs::write(
                src.join(format!("{name}.tsx")),
                format!("import type {{ Shared }} from './shared';\nexport function {name}(props: {{ shared: Shared }}) {{ return null; }}\n"),
            )
            .unwrap();
        }
        options
    }

    #[test]
    fn the_diagnostics_of_a_watch_with_the_checker_are_those_of_a_cold_extract() {
        let root = TempDir::new().unwrap();
        let options = shared_diagnostics_project(&root);
        let (session, checked) = session_for(&options);
        let first = session.initialize();
        checked.answers.refine(&session, &first.components.keys().cloned().collect::<Vec<_>>());

        let (held, cold) = (held(&checked.output(&session)), cold(&options));

        assert_eq!(held["diagnostics"], cold["diagnostics"]);
        assert_eq!(held["nameLists"], cold["nameLists"]);
        assert_eq!(held, cold);
    }

    #[test]
    fn only_access_events_are_reads() {
        use watchexec_events::filekind::{AccessKind, AccessMode, DataChange, FileEventKind, ModifyKind};
        use watchexec_events::{Event, Tag};

        let event = |kind| Event { tags: vec![Tag::FileEventKind(kind)], metadata: Default::default() };

        assert!(is_read(&event(FileEventKind::Access(AccessKind::Open(AccessMode::Any)))));
        assert!(is_read(&event(FileEventKind::Access(AccessKind::Close(AccessMode::Read)))));
        assert!(!is_read(&event(FileEventKind::Modify(ModifyKind::Data(DataChange::Content)))));
        assert!(!is_read(&Event::default()));
    }

    #[test]
    fn a_tsconfig_change_rebuilds_and_rewrites_out() {
        let root = TempDir::new().unwrap();
        let root_dir = Utf8PathBuf::from_path_buf(root.path().canonicalize().unwrap()).unwrap();
        std::fs::create_dir_all(root_dir.join("src/ui")).unwrap();
        std::fs::write(root_dir.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(root_dir.join("package.json"), "{}").unwrap();
        std::fs::write(root_dir.join("src/ui/types.ts"), "export interface ButtonProps { label: string }\n").unwrap();
        std::fs::write(
            root_dir.join("src/Button.tsx"),
            "import type { ButtonProps } from '@ui/types';\nexport function Button(props: ButtonProps) { return null; }\n",
        )
        .unwrap();
        let options = PipelineOptions {
            src_dirs: vec![root_dir.join("src")],
            tsconfig_path: Some(root_dir.join("tsconfig.json")),
            cache_dir: Some(root_dir.join("cache")),
            ..Default::default()
        };
        let session = WatchSession::new(options.clone());
        let _ignored = session.initialize();

        let watched: Vec<std::path::PathBuf> =
            watched_paths(&options, &session).into_iter().filter(|p| p.starts_with(&root_dir)).collect();
        let expected: Vec<std::path::PathBuf> =
            ["src", "package.json", "tsconfig.json"].iter().map(|p| root_dir.join(p).into_std_path_buf()).collect();
        assert_eq!(watched, expected);

        std::fs::write(
            root_dir.join("tsconfig.json"),
            r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@ui/*": ["src/ui/*"] } } }"#,
        )
        .unwrap();
        let out = root_dir.join("out.json");
        let exit_code = AtomicI32::new(0);
        handle_change(
            &session,
            &Checked::off(),
            root_dir.join("tsconfig.json").as_std_path(),
            true,
            Some(out.as_str()),
            &exit_code,
        );

        let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(prop_names(&written, "Button"), ["label"]);
    }

    #[test]
    fn a_typescript_change_rewrites_out_with_the_cumulative_snapshot() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let widget = src.path().join("Widget.tsx");
        std::fs::write(&widget, WIDGET).unwrap();
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();

        std::fs::write(&widget, "export function Widget(props: { label: string; size: number }) { return null; }\n")
            .unwrap();
        let out = scratch.path().join("out.json");
        let exit_code = AtomicI32::new(7);
        handle_change(&session, &Checked::off(), &widget, true, out.to_str(), &exit_code);

        let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(prop_names(&written, "Widget"), vec!["label", "size"]);
        assert_eq!(exit_code.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn publishing_the_shared_output_writes_the_bytes_of_a_snapshot_copy() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        std::fs::write(src.path().join("Widget.tsx"), WIDGET).unwrap();
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();
        let (shared, copied) = (scratch.path().join("shared.json"), scratch.path().join("copied.json"));

        publish(&session.current_output().unwrap(), shared.to_str(), &AtomicI32::new(0));
        publish(&session.snapshot(), copied.to_str(), &AtomicI32::new(0));

        assert_eq!(std::fs::read(&shared).unwrap(), std::fs::read(&copied).unwrap());
    }

    #[test]
    fn a_non_typescript_event_changes_nothing() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();
        let out = scratch.path().join("out.json");
        let exit_code = AtomicI32::new(7);

        handle_change(&session, &Checked::off(), &src.path().join("notes.md"), true, out.to_str(), &exit_code);

        assert!(!out.exists(), "a non-TS event must not rewrite --out");
        assert_eq!(exit_code.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn an_excluded_file_event_changes_nothing() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();
        let out = scratch.path().join("out.json");
        let story = src.path().join("Widget.stories.tsx");
        std::fs::write(&story, WIDGET).unwrap();

        handle_change(&session, &Checked::off(), &story, true, out.to_str(), &AtomicI32::new(7));

        assert!(!out.exists(), "an excluded file must not rewrite --out");
        assert_eq!(session.revision(), 1);
    }

    #[test]
    fn a_deleted_file_is_removed_from_out() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let widget = src.path().join("Widget.tsx");
        std::fs::write(&widget, WIDGET).unwrap();
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();
        let out = scratch.path().join("out.json");

        std::fs::remove_file(&widget).unwrap();
        handle_change(&session, &Checked::off(), &widget, true, out.to_str(), &AtomicI32::new(7));

        let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(written["components"], serde_json::json!({}));
    }

    #[test]
    fn a_clean_change_does_not_reset_the_exit_code_of_an_earlier_error() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let widget = src.path().join("Widget.tsx");
        std::fs::write(&widget, WIDGET).unwrap();
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();
        let exit_code = AtomicI32::new(0);

        // An unreadable file is an error-severity diagnostic that stays in the session's snapshot.
        let bad = src.path().join("Bad.tsx");
        std::fs::write(&bad, [0xff, 0xfe, 0xfd]).unwrap();
        handle_change(&session, &Checked::off(), &bad, true, None, &exit_code);
        assert_eq!(exit_code.load(Ordering::Relaxed), 2);

        handle_change(&session, &Checked::off(), &widget, true, None, &exit_code);
        assert_eq!(exit_code.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn an_unwritable_out_path_is_reported_as_an_io_error_naming_the_path() {
        let scratch = TempDir::new().unwrap();
        let path = scratch.path().join("missing-dir").join("out.json");
        let path = path.to_str().unwrap();

        let failure = write_snapshot(path, &empty_output()).expect("writing into a missing directory must fail");

        assert_eq!(
            (failure.severity, failure.code, failure.file.as_deref()),
            (DiagnosticSeverity::Error, DiagnosticCode::IoError, Some(path))
        );
        assert!(failure.message.starts_with(&format!("Failed to write '{path}': ")), "message: {}", failure.message);
        assert_eq!(write_snapshot(scratch.path().join("ok.json").to_str().unwrap(), &empty_output()), None);
    }

    #[test]
    fn out_delivery_failure_sets_exit_code_2_and_subsequent_successful_write_clears_it() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let widget = src.path().join("Widget.tsx");
        std::fs::write(&widget, WIDGET).unwrap();
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();

        let missing_dir = scratch.path().join("missing-dir");
        let out = missing_dir.join("out.json");
        let exit_code = AtomicI32::new(0);

        publish(&session.snapshot(), out.to_str(), &exit_code);
        assert_eq!(exit_code.load(Ordering::Relaxed), 2, "delivery failure must mark the session failed");
        assert!(!out.exists());

        // Creating the directory and publishing again clears the delivery failure on a clean tree.
        std::fs::create_dir_all(&missing_dir).unwrap();
        std::fs::write(&widget, "export function Widget(props: { label: string; size: number }) { return null; }\n")
            .unwrap();
        handle_change(&session, &Checked::off(), &widget, true, out.to_str(), &exit_code);
        assert_eq!(exit_code.load(Ordering::Relaxed), 0, "subsequent successful write must clear delivery failure");
        assert!(out.exists());

        // A successful write must not clear an unresolved extraction error.
        let bad = src.path().join("Bad.tsx");
        std::fs::write(&bad, [0xff, 0xfe, 0xfd]).unwrap();
        handle_change(&session, &Checked::off(), &bad, true, out.to_str(), &exit_code);
        assert_eq!(exit_code.load(Ordering::Relaxed), 2);
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    #[test]
    fn ctrl_c_quits_with_the_tracked_exit_code_but_a_bare_c_does_not() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();
        let exit_code = AtomicI32::new(2);

        assert_eq!(handle_key(key('c'), &session, &Checked::off(), true, None, &exit_code), None);
        assert_eq!(
            handle_key(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                &session,
                &Checked::off(),
                true,
                None,
                &exit_code
            ),
            Some(2)
        );
    }

    #[test]
    fn keys_are_read_until_one_quits_and_other_events_are_skipped() {
        let mut events =
            vec![Ok(Event::Key(key('x'))), Ok(Event::FocusGained), Ok(Event::Key(key('q'))), Ok(Event::Key(key('z')))]
                .into_iter();
        let mut seen = vec![];

        let code = read_keys(
            || events.next().unwrap(),
            |key| {
                seen.push(key.code);
                (key.code == KeyCode::Char('q')).then_some(3)
            },
        );

        assert_eq!(code.unwrap(), 3);
        assert_eq!(seen, vec![KeyCode::Char('x'), KeyCode::Char('q')]);
    }

    #[test]
    fn reading_keys_stops_at_the_first_input_error_instead_of_retrying() {
        let mut reads = 0;

        let result = read_keys(
            || {
                reads += 1;
                Err(std::io::Error::other("no terminal"))
            },
            |_| None,
        );

        assert_eq!(result.unwrap_err().to_string(), "no terminal");
        assert_eq!(reads, 1);
    }

    #[test]
    fn termination_signals_end_the_session_and_user_signals_do_not() {
        for signal in [Signal::Interrupt, Signal::Terminate, Signal::Hangup, Signal::Quit] {
            assert!(ends_session(signal), "{signal:?}");
        }
        for signal in [Signal::User1, Signal::User2] {
            assert!(!ends_session(signal), "{signal:?}");
        }
    }

    #[test]
    fn q_quits_with_the_tracked_exit_code_and_other_keys_keep_running() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();
        let exit_code = AtomicI32::new(2);

        assert_eq!(handle_key(key('q'), &session, &Checked::off(), true, None, &exit_code), Some(2));
        assert_eq!(handle_key(key('x'), &session, &Checked::off(), true, None, &exit_code), None);
        assert_eq!(exit_code.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn r_extracts_again_and_rewrites_out() {
        let (src, scratch) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let session = session_over(&src, &scratch);
        let _ignored = session.initialize();
        let out = scratch.path().join("out.json");
        let exit_code = AtomicI32::new(0);
        // Changes no event reported: a new component and an unreadable file.
        std::fs::write(src.path().join("Widget.tsx"), WIDGET).unwrap();
        std::fs::write(src.path().join("Bad.tsx"), [0xff, 0xfe, 0xfd]).unwrap();

        assert_eq!(handle_key(key('r'), &session, &Checked::off(), true, out.to_str(), &exit_code), None);

        let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(prop_names(&written, "Widget"), vec!["label"]);
        assert_eq!(exit_code.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn start_session_runs_the_first_extraction_quiet_or_not() {
        for quiet in [true, false] {
            let src = TempDir::new().unwrap();
            std::fs::write(src.path().join("Widget.tsx"), WIDGET).unwrap();
            let dir = src.path().to_str().unwrap().to_owned();
            let out = src.path().join("out.json");
            let args = crate::WatchArgs {
                src: vec![dir.clone()],
                out: Some(out.to_str().unwrap().to_owned()),
                load_dependencies: false,
                no_load_dependencies: false,
                collapse_inherited_props: None,
                no_checker: true,
            };

            let (options, session, _checked, exit_code) =
                start_session(&args, quiet, false, ConfigSource::Auto).unwrap();

            assert_eq!(options.src_dirs, vec![Utf8PathBuf::from(dir)]);
            let components: Vec<String> = session.snapshot().components.keys().cloned().collect();
            assert_eq!(components, vec!["Widget".to_owned()]);
            assert_eq!(exit_code.load(Ordering::Relaxed), 0);
            let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
            assert_eq!(prop_names(&written, "Widget"), vec!["label"], "--out is written before the first change");
        }
    }
}
