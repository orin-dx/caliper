#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::let_underscore_must_use
)]
//! Process-level tests for `main()`'s dispatch: each subcommand and the `-v` flag through the real binary.

use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

mod common;
use common::{install_stub_typescript, strip_ansi};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_caliper-docgen")).args(args).output().expect("failed to spawn the real binary")
}

/// A source directory holding one clean `Widget` component.
fn widget_dir() -> TempDir {
    let dir = TempDir::new().unwrap();
    install_stub_typescript(dir.path());
    std::fs::write(
        dir.path().join("Widget.tsx"),
        "export function Widget(props: { label: string }) { return null; }\n",
    )
    .unwrap();
    dir
}

fn stdout_of(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn check_on_a_clean_tree_prints_no_diagnostics_and_exits_0() {
    let dir = widget_dir();
    let output = run(&["check", "--json", "--src", dir.path().to_str().unwrap()]);
    // The one diagnostic is the checker's note of which components it answered.
    let diagnostics: serde_json::Value = serde_json::from_str(&stdout_of(&output)).unwrap();
    assert_eq!(
        diagnostics,
        serde_json::json!([{
            "severity": "info",
            "message": "1 component(s) resolved by the TypeScript checker",
            "file": null, "line": null, "column": null, "help": null,
            "code": "SEMANTIC_BACKEND",
            "affects": ["Widget"],
        }])
    );

    let structural = run(&["check", "--json", "--no-checker", "--src", dir.path().to_str().unwrap()]);
    assert_eq!(stdout_of(&structural), "[]\n");
}

fn parse_inspect_table(stdout: &str) -> Vec<Vec<&str>> {
    stdout
        .lines()
        .filter(|line| line.contains(['|', '│']) && line.chars().any(char::is_alphanumeric))
        .map(|line| {
            let cells: Vec<&str> = line.split(['|', '│']).map(str::trim).collect();
            cells[1..cells.len() - 1].to_vec()
        })
        .collect()
}

#[test]
fn inspect_prints_the_component_and_its_props_table() {
    let dir = widget_dir();
    let output = run(&["inspect", "Widget", "--src", dir.path().to_str().unwrap()]);

    let stdout = strip_ansi(&stdout_of(&output));
    assert!(stdout.contains("Props (1)"), "{stdout}");
    assert_eq!(
        parse_inspect_table(&stdout),
        vec![vec!["Prop", "Type", "Req", "Default", "From"], vec!["label", "string", "✓", "–", ""]]
    );
}

#[test]
fn completions_prints_a_shell_script() {
    let stdout = stdout_of(&run(&["completions", "bash"]));
    assert!(stdout.starts_with("_caliper__docgen() {"), "{}", stdout.lines().next().unwrap_or_default());
}

#[test]
fn verbose_flags_at_every_level_leave_stdout_as_the_json_payload() {
    let dir = widget_dir();
    for verbosity in ["-v", "-vv", "-vvv"] {
        let output = run(&[verbosity, "extract", "--json", "--src", dir.path().to_str().unwrap()]);

        let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&output)).unwrap();
        let components: Vec<&String> = parsed["components"].as_object().unwrap().keys().collect();
        assert_eq!(components, ["Widget"], "{verbosity}");
    }
}

#[test]
fn extract_leaves_out_components_named_by_exclude_prefixes_from_the_flag_or_the_config() {
    let dir = widget_dir();
    for name in ["InternalPanel", "PrivateCard"] {
        std::fs::write(
            dir.path().join(format!("{name}.tsx")),
            format!("export function {name}(props: {{ open: boolean }}) {{ return null; }}\n"),
        )
        .unwrap();
    }
    let src = dir.path().to_str().unwrap();
    let components = |extra: &[&str]| -> Vec<String> {
        let args = [&["extract", "--json", "--no-checker", "--no-config", "--src", src][..], extra].concat();
        let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&run(&args))).unwrap();
        parsed["components"].as_object().unwrap().keys().cloned().collect()
    };
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();

    assert_eq!(components(&[]), owned(&["InternalPanel", "PrivateCard", "Widget"]));
    assert_eq!(components(&["--exclude-prefixes", "Internal"]), owned(&["PrivateCard", "Widget"]));
    assert_eq!(components(&["--exclude-prefixes", "Internal,Private"]), owned(&["Widget"]));

    let config = dir.path().join("docgen.config.json");
    std::fs::write(&config, r#"{ "excludePrefixes": ["Private"] }"#).unwrap();
    let with_config = |extra: &[&str]| -> Vec<String> {
        let args =
            [&["extract", "--json", "--no-checker", "--config", config.to_str().unwrap(), "--src", src][..], extra]
                .concat();
        let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&run(&args))).unwrap();
        parsed["components"].as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(with_config(&[]), owned(&["InternalPanel", "Widget"]), "the config's excludePrefixes");
    assert_eq!(with_config(&["--exclude-prefixes", "Internal"]), owned(&["PrivateCard", "Widget"]), "the flag wins");
}

#[test]
fn check_prints_the_summary_to_stderr_unless_quiet() {
    let dir = widget_dir();
    let src = dir.path().to_str().unwrap();

    let noisy = run(&["check", "--src", src]);
    assert_eq!(noisy.status.code(), Some(0));
    let stderr = strip_ansi(&String::from_utf8(noisy.stderr).unwrap());
    assert!(stderr.contains("1 components  ·  0 enums  ·  0 warnings  ·  0 errors"), "{stderr}");

    let quiet = run(&["--quiet", "check", "--src", src]);
    assert_eq!(quiet.status.code(), Some(0));
    assert!(quiet.stderr.is_empty(), "{}", String::from_utf8_lossy(&quiet.stderr));
}

fn extract_to_stdout(format: &str) -> String {
    let dir = widget_dir();
    let output = run(&["--quiet", "extract", "--format", format, "--src", dir.path().to_str().unwrap()]);
    stdout_of(&output)
}

#[test]
fn extract_rdt_format_emits_react_docgen_typescript_props() {
    let parsed: serde_json::Value = serde_json::from_str(&extract_to_stdout("rdt")).unwrap();

    let label = &parsed["Widget"]["props"]["label"];
    assert_eq!(label["type"], serde_json::json!({ "name": "string" }));
    assert_eq!(label["required"], true);
}

/// A tree whose `made` prop has a type only the checker evaluates: the structural resolver keeps
/// `ReturnType<typeof make>` as written.
fn dir_with_a_computed_type() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("Widget.tsx"),
        "const make = () => ({ size: 1 });\nexport function Widget(props: { made: ReturnType<typeof make> }) { return \
         null; }\n",
    )
    .unwrap();
    dir
}

#[test]
fn extract_and_inspect_take_the_checkers_types_unless_no_checker() {
    let dir = dir_with_a_computed_type();
    let src = dir.path().to_str().unwrap();
    let made = |extra: &[&str]| {
        let args = [&["--quiet", "extract", "--format", "rdt", "--src", src][..], extra].concat();
        let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&run(&args))).unwrap();
        parsed["Widget"]["props"]["made"]["type"]["name"].clone()
    };

    assert_eq!(made(&[]), "{ size: number }", "the checker answers by default");
    assert_eq!(made(&["--no-checker"]), "ReturnType<typeof make>", "--no-checker keeps the structural type");

    let inspect = |extra: &[&str]| {
        let args = [&["inspect", "Widget", "--src", src][..], extra].concat();
        strip_ansi(&stdout_of(&run(&args)))
    };
    assert!(inspect(&[]).contains("{ size: number }"), "{}", inspect(&[]));
    assert!(inspect(&["--no-checker"]).contains("ReturnType<typeof make>"), "{}", inspect(&["--no-checker"]));
}

#[test]
fn extract_toon_format_lists_each_component_with_its_props() {
    let toon = extract_to_stdout("toon");

    assert!(toon.starts_with("docgenComponents[1]:\n  component:Widget:\n"), "{toon}");
    assert!(toon.contains("    props[1]{name,required,type,default,source,description}:\n"), "{toon}");
    // An inline props type has no declaring type, so its `source` is empty as well as its default and description.
    assert!(toon.contains("      label,true,string,\"\",\"\",\"\"\n"), "{toon}");
}

/// Kills the child on drop so a failing assertion never leaks a watcher.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_bare_out_file_name_is_written_into_the_current_directory() {
    let src = widget_dir();
    let cwd = TempDir::new().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
        .current_dir(cwd.path())
        .args(["--quiet", "extract", "--out", "out.json", "--src", src.path().to_str().unwrap()])
        .output()
        .expect("failed to spawn the real binary");

    assert_eq!(output.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cwd.path().join("out.json")).unwrap()).unwrap();
    let components: Vec<&String> = written["components"].as_object().unwrap().keys().collect();
    assert_eq!(components, ["Widget"]);
    assert_eq!(prop_names(&written, "Widget"), ["label"]);
    let entries: Vec<String> =
        std::fs::read_dir(cwd.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(entries, ["out.json"], "the temp file must be renamed away with no leftover files");
}

/// A running `watch` over `src` with its stdout and stderr captured to files, plus the `--out` path it writes.
struct Watch {
    _child: KillOnDrop,
    out: std::path::PathBuf,
    stdout: std::path::PathBuf,
    stderr: std::path::PathBuf,
    _scratch: TempDir,
}

fn spawn_watch(src: &TempDir, quiet: bool, extra: &[&str]) -> Watch {
    let scratch = TempDir::new().unwrap();
    let (out, stdout, stderr) =
        (scratch.path().join("out.json"), scratch.path().join("stdout.log"), scratch.path().join("stderr.log"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"));
    if quiet {
        command.arg("--quiet");
    }
    let child = command
        .args(["watch", "--src", src.path().to_str().unwrap(), "--out", out.to_str().unwrap()])
        .args(extra)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).unwrap())
        .stderr(std::fs::File::create(&stderr).unwrap())
        .spawn()
        .expect("failed to spawn the real binary");
    Watch { _child: KillOnDrop(child), out, stdout, stderr, _scratch: scratch }
}

impl Watch {
    /// Edits `Widget.tsx` until `--out` shows the edit, then returns what was written. An edit made before the watcher
    /// is listening is lost, so the edit is repeated.
    fn edit_until_out_is_written(&self, src: &TempDir) -> serde_json::Value {
        let widget = src.path().join("Widget.tsx");
        let deadline = Instant::now() + Duration::from_secs(30);
        // `--out` is written at startup, from the files as they were before the edit.
        while !self.out.exists() {
            assert!(Instant::now() < deadline, "watch never wrote --out at startup");
            std::thread::sleep(Duration::from_millis(50));
        }
        loop {
            std::fs::write(
                &widget,
                "export function Widget(props: { label: string; size: number }) { return null; }\n",
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(300));
            if let Ok(json) = std::fs::read_to_string(&self.out) {
                let written: serde_json::Value = serde_json::from_str(&json).unwrap();
                if prop_names(&written, "Widget").contains(&"size".to_string()) {
                    return written;
                }
            }
            assert!(Instant::now() < deadline, "watch never wrote the edit to --out");
        }
    }

    fn logged(&self, stream: &std::path::Path) -> String {
        strip_ansi(&std::fs::read_to_string(stream).unwrap())
    }
}

/// The temp file is renamed onto the target, so it must live beside it: a read-only cwd can only succeed if nothing
/// is written there.
#[cfg(unix)]
#[test]
fn out_is_staged_next_to_the_target_not_in_the_current_directory() {
    use std::os::unix::fs::PermissionsExt;

    let (src, cwd, target_dir) = (widget_dir(), TempDir::new().unwrap(), TempDir::new().unwrap());
    let out = target_dir.path().join("out.json");
    std::fs::set_permissions(cwd.path(), std::fs::Permissions::from_mode(0o555)).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
        .current_dir(cwd.path())
        .args(["--quiet", "extract", "--src", src.path().to_str().unwrap()])
        .args(["--cache-dir", target_dir.path().join("cache").to_str().unwrap(), "--out", out.to_str().unwrap()])
        .output()
        .expect("failed to spawn the real binary");
    // Restore write access so the temp dir can be cleaned up.
    std::fs::set_permissions(cwd.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(output.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    let components: Vec<&String> = written["components"].as_object().unwrap().keys().collect();
    assert_eq!(components, ["Widget"]);
    assert_eq!(prop_names(&written, "Widget"), ["label"]);
}

/// `extract` keeps the checker's answer in the cache directory and a rerun over the same files writes the same bytes
/// from it; `--no-cache` neither reads nor writes it, and `check` does not keep one.
#[test]
fn extract_keeps_the_checker_answer_and_a_rerun_writes_the_same_bytes() {
    let (src, caches) = (widget_dir(), TempDir::new().unwrap());
    let src_arg = src.path().to_str().unwrap();
    let cache = |name: &str| caches.path().join(name);
    let extract = |extra: &[&str]| {
        let mut args = vec!["extract", "--json", "--src", src_arg];
        args.extend_from_slice(extra);
        stdout_of(&run(&args))
    };
    let kept = cache("kept");
    let kept_arg = kept.to_str().unwrap();

    let first = extract(&["--cache-dir", kept_arg]);
    let rerun = extract(&["--cache-dir", kept_arg]);
    let bypassed = cache("bypassed");
    let without = extract(&["--no-cache", "--cache-dir", bypassed.to_str().unwrap()]);
    // `check` has no `--cache-dir`: its cache is the default one, under the source's `node_modules`.
    stdout_of(&run(&["check", "--json", "--src", src_arg]));
    let checked = src.path().join("node_modules/.cache/caliper-docgen");

    let without_stats = |text: &str| {
        let mut value: serde_json::Value = serde_json::from_str(text).unwrap();
        value.as_object_mut().unwrap().remove("stats");
        value.to_string()
    };
    assert!(kept.join("checker-answers.msgpack").is_file());
    assert_eq!(without_stats(&rerun), without_stats(&first));
    assert_eq!(without_stats(&without), without_stats(&first));
    assert!(!bypassed.exists());
    assert!(!checked.join("checker-answers.msgpack").exists());
}

#[test]
fn watch_reports_a_change_and_writes_out_what_extract_produces() {
    let src = widget_dir();
    let watch = spawn_watch(&src, false, &["--no-checker"]);

    let watched = watch.edit_until_out_is_written(&src);

    // `--no-checker` makes `watch` the structural resolver's, so it equals `extract` without the checker.
    let extracted: serde_json::Value = serde_json::from_str(&stdout_of(&run(&[
        "extract",
        "--json",
        "--no-checker",
        "--src",
        src.path().to_str().unwrap(),
    ])))
    .unwrap();
    assert_eq!(prop_names(&watched, "Widget"), ["label", "size"]);
    assert_eq!(watched["components"], extracted["components"], "watch and extract must agree on the same tree");
    assert_eq!(watched["props"], extracted["props"], "watch and extract must agree on the props the ids name");
    assert_eq!(watched["propSets"], extracted["propSets"], "watch and extract must agree on the sets the ids name");

    let stdout = watch.logged(&watch.stdout);
    assert!(
        stdout.contains(&format!("watching {}", src.path().display())),
        "the banner names the watched dir: {stdout}"
    );
    assert!(stdout.contains("Widget.tsx  Widget"), "the changed file and component are reported: {stdout}");
    let stderr = watch.logged(&watch.stderr);
    assert!(
        stderr.contains("1 components  ·  0 enums  ·  0 warnings  ·  0 errors"),
        "the first extraction is summarized: {stderr}"
    );
}

/// An edit to a component whose props only the checker evaluates: `watch` publishes it structurally, then with the
/// checker's types, and the last output is the one `extract` gives for the edited files.
#[test]
fn watch_takes_the_checkers_types_by_default_and_ends_where_extract_does() {
    let src = dir_with_a_computed_type();
    let watch = spawn_watch(&src, true, &[]);
    let widget = src.path().join("Widget.tsx");
    let edited = "const make = () => ({ size: 1 });\nexport function Widget(props: { made: ReturnType<typeof make>; \
                  again: ReturnType<typeof make> }) { return null; }\n";
    let deadline = Instant::now() + Duration::from_secs(90);
    while !watch.out.exists() {
        assert!(Instant::now() < deadline, "watch never wrote --out at startup");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::write(&widget, edited).unwrap();
    let extract = |extra: &[&str]| -> serde_json::Value {
        let args = [&["extract", "--json", "--src", src.path().to_str().unwrap()][..], extra].concat();
        serde_json::from_str(&stdout_of(&run(&args))).unwrap()
    };
    let (checked, structural) = (extract(&[]), extract(&["--no-checker"]));
    assert_ne!(checked["components"], structural["components"], "the edit must be one only the checker evaluates");

    let held = |written: &serde_json::Value| {
        (written["components"].clone(), written["props"].clone(), written["propSets"].clone())
    };
    let mut watched = serde_json::Value::Null;
    loop {
        // An edit made before the watcher listens is lost, so it is repeated until the output shows it.
        std::fs::write(&widget, edited).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        if let Ok(json) = std::fs::read_to_string(&watch.out) {
            watched = serde_json::from_str(&json).unwrap();
            if held(&watched) == held(&checked) {
                break;
            }
        }
        assert!(Instant::now() < deadline, "watch never published the checker's answer for the edit: {watched}");
    }
    assert_eq!(prop_names(&watched, "Widget"), ["again", "made"]);
}

#[test]
fn watch_writes_out_before_any_change() {
    let src = widget_dir();
    let watch = spawn_watch(&src, true, &["--no-checker"]);

    let deadline = Instant::now() + Duration::from_secs(30);
    let written = loop {
        if let Ok(json) = std::fs::read_to_string(&watch.out) {
            break serde_json::from_str::<serde_json::Value>(&json).unwrap();
        }
        assert!(Instant::now() < deadline, "watch never wrote --out");
        std::thread::sleep(Duration::from_millis(50));
    };

    let extracted: serde_json::Value = serde_json::from_str(&stdout_of(&run(&[
        "extract",
        "--json",
        "--no-checker",
        "--src",
        src.path().to_str().unwrap(),
    ])))
    .unwrap();
    assert_eq!(written["components"], extracted["components"]);
}

#[test]
fn a_quiet_watch_still_writes_out_but_prints_nothing() {
    let src = widget_dir();
    let watch = spawn_watch(&src, true, &["--no-checker"]);

    watch.edit_until_out_is_written(&src);

    assert_eq!(watch.logged(&watch.stdout), "");
    assert_eq!(watch.logged(&watch.stderr), "");
}

/// A tree whose component names a type that doesn't exist, so extraction reports a warning.
fn dir_with_an_unresolved_type() -> TempDir {
    let dir = TempDir::new().unwrap();
    install_stub_typescript(dir.path());
    std::fs::write(dir.path().join("Widget.tsx"), "export function Widget(props: Missing) { return null; }\n").unwrap();
    dir
}

#[test]
fn check_exit_codes_reach_the_shell() {
    let clean = widget_dir();
    let warned = dir_with_an_unresolved_type();
    let code = |args: &[&str]| run(args).status.code();

    assert_eq!(code(&["--quiet", "check", "--src", clean.path().to_str().unwrap()]), Some(0));
    assert_eq!(code(&["--quiet", "check", "--src", warned.path().to_str().unwrap()]), Some(0));
    assert_eq!(code(&["--quiet", "check", "--strict", "--src", warned.path().to_str().unwrap()]), Some(1));
    assert_eq!(code(&["--quiet", "check", "--src", "/nonexistent/docgen-dir"]), Some(2));
}

#[test]
fn extract_reports_diagnostics_on_stderr_only_when_neither_quiet_nor_json() {
    let dir = dir_with_an_unresolved_type();
    let src = dir.path().to_str().unwrap();

    let output = run(&["extract", "--src", src]);
    let payload: serde_json::Value = serde_json::from_str(&stdout_of(&output)).unwrap();
    let components: Vec<&String> = payload["components"].as_object().unwrap().keys().collect();
    assert_eq!(components, ["Widget"]);
    assert_eq!(prop_names(&payload, "Widget"), Vec::<String>::new());
    let stderr = strip_ansi(&String::from_utf8(output.stderr).unwrap());
    assert!(stderr.contains("1 components  ·  0 enums  ·  1 warnings  ·  0 errors"), "{stderr}");
    assert!(stderr.contains("[warn] ") && stderr.contains("Cannot resolve type 'Missing'"), "{stderr}");

    assert!(run(&["extract", "--json", "--src", src]).stderr.is_empty(), "--json prints no human report");
    assert!(run(&["--quiet", "extract", "--src", src]).stderr.is_empty(), "--quiet prints no human report");
}

#[test]
fn quiet_suppresses_non_errors_but_still_prints_error_diagnostics() {
    let check_missing = run(&["--quiet", "check", "--no-checker", "--src", "/nonexistent/docgen-dir"]);
    assert_eq!(check_missing.status.code(), Some(2));
    let stderr = strip_ansi(&String::from_utf8(check_missing.stderr).unwrap());
    assert!(stderr.contains("[error]") && stderr.contains("/nonexistent/docgen-dir"), "{stderr}");
    assert!(!stderr.contains("components  ·"), "summary must stay suppressed under --quiet: {stderr}");

    let extract_missing = run(&["--quiet", "extract", "--no-checker", "--src", "/nonexistent/docgen-dir"]);
    assert_eq!(extract_missing.status.code(), Some(2));
    let stderr = strip_ansi(&String::from_utf8(extract_missing.stderr).unwrap());
    assert!(stderr.contains("[error]") && stderr.contains("/nonexistent/docgen-dir"), "{stderr}");
    assert!(!stderr.contains("components  ·"), "summary must stay suppressed under --quiet: {stderr}");

    // When both warnings and errors are present, --quiet keeps errors and suppresses warnings and summary.
    let mixed = dir_with_an_unresolved_type();
    std::fs::write(mixed.path().join("Bad.tsx"), "export interface Broken {\n  label: string;\n").unwrap();
    let check_mixed = run(&["--quiet", "check", "--no-checker", "--src", mixed.path().to_str().unwrap()]);
    assert_eq!(check_mixed.status.code(), Some(2));
    let stderr = strip_ansi(&String::from_utf8(check_mixed.stderr).unwrap());
    assert!(stderr.contains("[error]") && stderr.contains("Bad.tsx"), "{stderr}");
    assert!(!stderr.contains("[warn]"), "warnings must stay suppressed under --quiet: {stderr}");
    assert!(!stderr.contains("components  ·"), "summary must stay suppressed under --quiet: {stderr}");
}

#[test]
fn inspect_prints_error_diagnostics_to_stderr_when_exiting_non_zero() {
    let dir = widget_dir();
    std::fs::write(dir.path().join("Bad.tsx"), "export interface Broken {\n  label: string;\n").unwrap();

    let output = run(&["inspect", "Widget", "--no-checker", "--src", dir.path().to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(2));

    let stdout = strip_ansi(&String::from_utf8(output.stdout).unwrap());
    assert!(stdout.contains("Props (1)") && stdout.contains("label"), "table output must be preserved: {stdout}");

    let stderr = strip_ansi(&String::from_utf8(output.stderr).unwrap());
    assert!(stderr.contains("[error]") && stderr.contains("Bad.tsx"), "error diagnostic must reach stderr: {stderr}");
}

#[test]
fn extract_finds_docgen_config_ts_in_the_working_directory_and_applies_it() {
    // tsx, which evaluates the config, is only installed under apps/oracle.
    let project = TempDir::new_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/oracle")).unwrap();
    for (dir, component) in [("components", "Widget"), ("elsewhere", "Gadget")] {
        std::fs::create_dir(project.path().join(dir)).unwrap();
        std::fs::write(
            project.path().join(dir).join(format!("{component}.tsx")),
            format!("export function {component}(props: {{ label: string }}) {{ return null; }}\n"),
        )
        .unwrap();
    }
    std::fs::write(project.path().join("docgen.config.ts"), "export default { srcDirs: ['components'] };\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
        .current_dir(project.path())
        .args(["--quiet", "extract", "--json"])
        .output()
        .expect("failed to spawn the real binary");

    let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&output)).unwrap();
    let components: Vec<&String> = parsed["components"].as_object().unwrap().keys().collect();
    assert_eq!(components, ["Widget"], "only the configured srcDirs are scanned");
}

/// A project whose config names `tscPath`, the checker binary option that was removed. tsx, which evaluates the
/// config, is only installed under apps/oracle.
fn project_with_checker_config() -> TempDir {
    let project = TempDir::new_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/oracle")).unwrap();
    std::fs::create_dir(project.path().join("components")).unwrap();
    std::fs::write(
        project.path().join("components/Widget.tsx"),
        "export function Widget(props: { label: string }) { return null; }\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join("docgen.config.ts"),
        "export default { srcDirs: ['components'], tscPath: '/nonexistent/tsc' };\n",
    )
    .unwrap();
    project
}

/// A config that still names `tscPath` is refused, naming the key, rather than run with another checker than the one it
/// names.
#[test]
fn a_config_that_names_a_checker_binary_is_refused() {
    let project = project_with_checker_config();

    for args in [&["check"][..], &["inspect", "Widget"], &["extract", "--json"], &["extract", "--json", "--no-checker"]]
    {
        let output = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
            .current_dir(project.path())
            .args(args)
            .output()
            .expect("failed to spawn the real binary");
        let stderr = strip_ansi(&String::from_utf8(output.stderr).unwrap());
        assert_ne!(output.status.code(), Some(0), "{args:?}: {stderr}");
        assert!(stderr.contains("tscPath"), "{args:?}: {stderr}");
    }
}

#[test]
fn extract_discovers_and_loads_docgen_config_json_without_node() {
    // Placed in a bare TempDir (no tsx) to prove JSON config loads directly in Rust.
    let project = TempDir::new().unwrap();
    install_stub_typescript(project.path());
    std::fs::create_dir(project.path().join(".git")).unwrap();
    for (dir, component) in [("components", "Widget"), ("elsewhere", "Gadget")] {
        std::fs::create_dir(project.path().join(dir)).unwrap();
        std::fs::write(
            project.path().join(dir).join(format!("{component}.tsx")),
            format!("export function {component}(props: {{ label: string }}) {{ return null; }}\n"),
        )
        .unwrap();
    }
    std::fs::write(project.path().join("docgen.config.json"), r#"{ "srcDirs": ["components"], "checker": false }"#)
        .unwrap();

    // Auto-discovery from a nested subdirectory inside the repo.
    let nested = project.path().join("components");
    let auto = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
        .current_dir(&nested)
        .args(["--quiet", "extract", "--json"])
        .output()
        .expect("failed to spawn the real binary");
    let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&auto)).unwrap();
    let components: Vec<&String> = parsed["components"].as_object().unwrap().keys().collect();
    assert_eq!(components, ["Widget"]);
    assert_eq!(prop_names(&parsed, "Widget"), ["label"]);
    assert_eq!(parsed["diagnostics"], serde_json::json!([]), "checker: false from JSON config must be honored");

    // Explicit --config pointing to a JSON config file.
    let explicit_cfg = project.path().join("other.config.json");
    std::fs::write(&explicit_cfg, r#"{ "srcDirs": ["elsewhere"], "checker": false }"#).unwrap();
    let explicit = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
        .current_dir(project.path())
        .args(["--quiet", "extract", "--json", "--config", explicit_cfg.to_str().unwrap()])
        .output()
        .expect("failed to spawn the real binary");
    let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&explicit)).unwrap();
    let components: Vec<&String> = parsed["components"].as_object().unwrap().keys().collect();
    assert_eq!(components, ["Gadget"]);
    assert_eq!(prop_names(&parsed, "Gadget"), ["label"]);
}

#[test]
fn no_config_flag_skips_both_docgen_config_ts_and_docgen_config_json() {
    let project = TempDir::new().unwrap();
    install_stub_typescript(project.path());
    std::fs::create_dir(project.path().join(".git")).unwrap();
    let src = project.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("Widget.tsx"), "export function Widget(props: { label: string }) { return null; }\n")
        .unwrap();

    // A broken TS config and a JSON config pointing to a nonexistent dir would both fail if loaded.
    std::fs::write(project.path().join("docgen.config.ts"), "throw new Error('must not run');\n").unwrap();
    std::fs::write(project.path().join("docgen.config.json"), r#"{ "srcDirs": ["does-not-exist"] }"#).unwrap();

    let extract = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
        .current_dir(project.path())
        .args(["--quiet", "extract", "--no-config", "--no-checker", "--json"])
        .output()
        .expect("failed to spawn the real binary");
    let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&extract)).unwrap();
    let components: Vec<&String> = parsed["components"].as_object().unwrap().keys().collect();
    assert_eq!(components, ["Widget"]);
    assert_eq!(prop_names(&parsed, "Widget"), ["label"]);

    // Removing the TS config leaves only docgen.config.json; --no-config must skip it too.
    std::fs::remove_file(project.path().join("docgen.config.ts")).unwrap();
    let check = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
        .current_dir(project.path())
        .args(["--no-config", "check", "--no-checker", "--json"])
        .output()
        .expect("failed to spawn the real binary");
    assert_eq!(stdout_of(&check), "[]\n");

    let inspect = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
        .current_dir(project.path())
        .args(["inspect", "Widget", "--no-config", "--no-checker"])
        .output()
        .expect("failed to spawn the real binary");
    let inspect_stdout = strip_ansi(&stdout_of(&inspect));
    assert!(inspect_stdout.contains("Props (1)"), "{inspect_stdout}");
    assert_eq!(
        parse_inspect_table(&inspect_stdout),
        vec![vec!["Prop", "Type", "Req", "Default", "From"], vec!["label", "string", "✓", "–", ""]]
    );

    // `watch --no-config` also skips both config files and writes the default `./src` extraction to `--out`.
    std::fs::write(project.path().join("docgen.config.ts"), "throw new Error('must not run');\n").unwrap();
    let scratch = TempDir::new().unwrap();
    let watch_out = scratch.path().join("watch-out.json");
    let _child = KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
            .current_dir(project.path())
            .args(["--quiet", "--no-config", "watch", "--out", watch_out.to_str().unwrap()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("failed to spawn the real binary"),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let watched = loop {
        if let Ok(json) = std::fs::read_to_string(&watch_out)
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&json)
        {
            break parsed;
        }
        assert!(Instant::now() < deadline, "watch --no-config never wrote --out");
        std::thread::sleep(Duration::from_millis(50));
    };
    let watched_components: Vec<&String> = watched["components"].as_object().unwrap().keys().collect();
    assert_eq!(watched_components, ["Widget"]);
    assert_eq!(prop_names(&watched, "Widget"), ["label"]);
}

#[test]
fn dot_git_boundary_stops_upward_config_discovery_in_the_cli() {
    let outer = TempDir::new().unwrap();
    std::fs::write(outer.path().join("docgen.config.ts"), "throw new Error('parent config must not execute');\n")
        .unwrap();
    std::fs::write(outer.path().join("docgen.config.json"), r#"{ "srcDirs": ["outside"] }"#).unwrap();

    let repo = outer.path().join("repo");
    let src = repo.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("Widget.tsx"), "export function Widget(props: { label: string }) { return null; }\n")
        .unwrap();

    // Test with `.git` directory first, then with `.git` file (worktree).
    std::fs::create_dir(repo.join(".git")).unwrap();
    let run_extract = || {
        let output = Command::new(env!("CARGO_BIN_EXE_caliper-docgen"))
            .current_dir(&repo)
            .args(["--quiet", "extract", "--no-checker", "--json"])
            .output()
            .expect("failed to spawn the real binary");
        let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&output)).unwrap();
        let components: Vec<String> = parsed["components"].as_object().unwrap().keys().cloned().collect();
        (components, prop_names(&parsed, "Widget"))
    };
    assert_eq!(run_extract(), (vec!["Widget".to_owned()], vec!["label".to_owned()]));

    std::fs::remove_dir(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git"), "gitdir: /somewhere/.git/worktrees/repo\n").unwrap();
    assert_eq!(run_extract(), (vec!["Widget".to_owned()], vec!["label".to_owned()]));
}

/// The names of a canonical component's props, sorted, through the prop sets of `written`.
fn prop_names(written: &serde_json::Value, component: &str) -> Vec<String> {
    let sets = written["components"][component]["props"].as_array().unwrap();
    let mut names: Vec<String> = sets
        .iter()
        .flat_map(|set| written["propSets"][set.as_str().unwrap()].as_object().unwrap().keys().cloned())
        .collect();
    names.sort();
    names
}
