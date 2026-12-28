use caliper_docgen_core::types::{
    ComponentEntry, DefaultValue, Diagnostic, DiagnosticCode, DiagnosticSeverity, ExtractionOutput, ExtractionStats,
    InheritedLayer, ParsedProp, PropParent, PropType,
};
use owo_colors::OwoColorize;

use super::{
    extract_subject, format_component, format_diagnostics, strip_ansi, write_atomic, write_diagnostics, write_summary,
};

#[test]
fn write_atomic_rejects_a_path_with_no_file_name() {
    for (path, expected) in [("/", "'/' has no file name component"), ("", "'' has no file name component")] {
        let err = write_atomic(path, "{}").expect_err("path with no file name must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(err.to_string(), expected);
    }
}

fn output_with(diagnostics: Vec<Diagnostic>) -> ExtractionOutput {
    ExtractionOutput {
        components: Default::default(),
        enums: Default::default(),
        diagnostics,
        stats: ExtractionStats { components_extracted: 3, duration_ms: 12, ..Default::default() },
    }
}

fn summary_of(output: &ExtractionOutput) -> String {
    let mut written = Vec::new();
    write_summary(&mut written, output).unwrap();
    String::from_utf8(written).unwrap()
}

#[test]
fn summary_reports_the_counts_and_colors_only_the_nonzero_warning_and_error_ones() {
    let clean = summary_of(&output_with(vec![]));
    assert_eq!(strip_ansi(&clean), "\n  ⚡  3 components  ·  0 enums  ·  0 warnings  ·  0 errors  ·  12ms\n\n");
    assert!(!clean.contains("\u{1b}[33m0 warnings") && !clean.contains("\u{1b}[31m0 errors"), "{clean:?}");

    let diagnostics = vec![
        diag(DiagnosticSeverity::Warning, DiagnosticCode::OpaqueType, "a", None),
        diag(DiagnosticSeverity::Warning, DiagnosticCode::OpaqueType, "b", None),
        diag(DiagnosticSeverity::Error, DiagnosticCode::IoError, "c", None),
        diag(DiagnosticSeverity::Info, DiagnosticCode::OpaqueType, "d", None),
    ];
    let noisy = summary_of(&output_with(diagnostics));
    assert_eq!(strip_ansi(&noisy), "\n  ⚡  3 components  ·  0 enums  ·  2 warnings  ·  1 errors  ·  12ms\n\n");
    assert!(
        noisy.contains(&"2 warnings".yellow().to_string()) && noisy.contains(&"1 errors".red().to_string()),
        "{noisy:?}"
    );
}

#[test]
fn diagnostics_are_written_one_line_each_with_a_severity_prefix() {
    let diagnostics = vec![
        diag(DiagnosticSeverity::Error, DiagnosticCode::UnresolvableImport, "Cannot resolve 'A'", Some("a.ts")),
        diag(DiagnosticSeverity::Info, DiagnosticCode::OpaqueType, "Opaque 'B'", None),
    ];
    let mut written = Vec::new();
    write_diagnostics(&mut written, &diagnostics).unwrap();
    let written = String::from_utf8(written).unwrap();

    assert_eq!(strip_ansi(&written), "  [error] a.ts:Cannot resolve 'A'\n  [info] Opaque 'B'\n");
    assert!(written.contains(&"error".red().to_string()), "errors are colored red: {written:?}");
}

#[test]
fn extract_subject_of_a_message_with_one_lone_quote_is_the_whole_message() {
    assert_eq!(extract_subject("it's broken"), "it's broken");
}

#[test]
fn format_component_renders_header_description_props_table_and_inherited_note() {
    let prop = |name: &str, prop_type, required, default: Option<&str>, parent: Option<&str>| {
        let default_value = default.map(|value| DefaultValue { value: value.into(), computed: false });
        let parent = parent.map(|name| PropParent { name: name.into(), file_name: "Widget.tsx".into() });
        ParsedProp::new(
            name.into(),
            prop_type,
            required,
            default_value,
            String::new(),
            Default::default(),
            parent,
            vec![],
        )
    };
    let entry = ComponentEntry {
        relevance: None,
        display_name: "Widget".into(),
        file_path: "src/Widget.tsx".into(),
        description: "A widget.".into(),
        props: [
            ("label", prop("label", PropType::String, true, None, Some("WidgetProps"))),
            ("size", prop("size", PropType::Number, false, Some("3"), None)),
        ]
        .into_iter()
        .map(|(name, prop)| (name.to_owned(), std::sync::Arc::new(prop)))
        .collect(),
        inheritance: vec![InheritedLayer {
            type_name: "ButtonHTMLAttributes".into(),
            file_name: "react".into(),
            omitted: vec![],
            html_element: Some("button".into()),
            total_props: 0,
            members: vec![],
            used: Vec::new(),
        }],
        notable_inherited: [(
            "onClick".to_owned(),
            std::sync::Arc::new(prop("onClick", PropType::Any, false, None, None)),
        )]
        .into_iter()
        .collect(),
        discriminant_prop: None,
        composes: vec![],
        tags: Default::default(),
        methods: vec![],
        detected_by: caliper_docgen_core::types::DetectionRule::FunctionDeclaration,
        exported: true,
        exports: Vec::new(),
    };

    let lines: Vec<String> = format_component(&entry).iter().map(|line| strip_ansi(line)).collect();

    let rule = format!("  {}", "─".repeat(70));
    let top = ["", "  Widget  src/Widget.tsx", rule.as_str(), "", "  A widget.", "", "  Props (2)", ""];
    assert_eq!(lines[..top.len()], top);
    let bottom = ["", "  ↳ ButtonHTMLAttributes (<button>)", "    Notable: onClick", ""];
    assert_eq!(lines[lines.len() - bottom.len()..], bottom);

    // Border glyphs depend on the terminal, so accept either pipe; rows without text are separators.
    let rows: Vec<Vec<&str>> = lines
        .iter()
        .filter(|line| line.contains(['|', '│']) && line.chars().any(char::is_alphanumeric))
        .map(|line| {
            let cells: Vec<&str> = line.split(['|', '│']).map(str::trim).collect();
            cells[1..cells.len() - 1].to_vec()
        })
        .collect();
    assert_eq!(rows[0], ["Prop", "Type", "Req", "Default", "From"]);
    assert_eq!(rows[1], ["label", "string", "✓", "–", "WidgetProps"]);
    assert_eq!(rows[2], ["size", "number", "–", "3", ""]);
}

#[test]
fn write_atomic_surfaces_error_when_parent_dir_is_missing() {
    let err = write_atomic("/nonexistent-rdt-out-dir-xyz-123/out.json", "{}")
        .expect_err("write to a missing parent directory should surface an error, not succeed silently");
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "expected a NotFound io::Error for a missing parent directory, got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn write_atomic_writes_a_device_in_place_instead_of_renaming_over_it() {
    use std::os::unix::fs::FileTypeExt;

    write_atomic("/dev/null", "{}").expect("/dev/null accepts writes; its directory does not accept a temp file");
    let kind = std::fs::metadata("/dev/null").expect("/dev/null exists").file_type();
    assert!(kind.is_char_device(), "/dev/null must still be the device, got {kind:?}");
}

fn dir_entries(dir: &std::path::Path) -> Vec<String> {
    let mut entries: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    entries
}

#[test]
fn write_atomic_cleans_up_temp_file_when_rename_fails() {
    let dir = tempfile::TempDir::new().unwrap();
    // A directory can't be the rename target of a regular file — forces the persist/rename step to fail.
    let target_as_dir = dir.path().join("out.json");
    std::fs::create_dir_all(&target_as_dir).expect("create target-as-dir");

    let result = write_atomic(target_as_dir.to_str().expect("utf8 path"), "{\"a\":1}");
    assert!(result.is_err(), "renaming onto an existing directory should fail");
    assert_eq!(dir_entries(dir.path()), ["out.json"], "temp file must be cleaned up after a failed rename");
}

#[test]
fn write_atomic_creates_and_replaces_target_with_no_leftover_temp_files() {
    let dir = tempfile::TempDir::new().unwrap();
    let target = dir.path().join("out.json");
    let target_str = target.to_str().expect("utf8 path");

    write_atomic(target_str, "{\"version\":1}").expect("initial write should succeed");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"version\":1}");
    assert_eq!(dir_entries(dir.path()), ["out.json"]);

    write_atomic(target_str, "{\"version\":2}").expect("replacement write should succeed");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"version\":2}");
    assert_eq!(dir_entries(dir.path()), ["out.json"]);
}

#[cfg(unix)]
#[test]
fn write_atomic_does_not_follow_a_preexisting_dot_tmp_symlink() {
    let dir = tempfile::TempDir::new().unwrap();
    let sentinel = dir.path().join("sentinel.txt");
    std::fs::write(&sentinel, "original sentinel content").unwrap();

    let decoy_tmp = dir.path().join(".out.json.tmp");
    std::os::unix::fs::symlink(&sentinel, &decoy_tmp).unwrap();

    let target = dir.path().join("out.json");
    write_atomic(target.to_str().expect("utf8 path"), "{\"fresh\":true}").expect("write should succeed");

    assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"fresh\":true}");
    assert_eq!(
        std::fs::read_to_string(&sentinel).unwrap(),
        "original sentinel content",
        "pre-existing .tmp symlink target must never be modified"
    );
    assert!(
        std::fs::symlink_metadata(&decoy_tmp).unwrap().file_type().is_symlink(),
        "pre-existing .tmp symlink must not be followed or replaced"
    );
    assert_eq!(dir_entries(dir.path()), [".out.json.tmp", "out.json", "sentinel.txt"]);
}

#[cfg(unix)]
#[test]
fn write_atomic_preserves_existing_file_permissions_on_unix() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::TempDir::new().unwrap();
    let target = dir.path().join("out.json");
    std::fs::write(&target, "{\"v\":1}").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();

    write_atomic(target.to_str().expect("utf8 path"), "{\"v\":2}").expect("replacement write should succeed");

    assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"v\":2}");
    let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644, "replacing an existing file must preserve its permissions, got {mode:#o}");
    assert_eq!(dir_entries(dir.path()), ["out.json"]);
}

#[cfg(unix)]
#[test]
fn write_atomic_succeeds_through_a_symlinked_parent_directory() {
    let dir = tempfile::TempDir::new().unwrap();
    let real_dir = dir.path().join("real");
    std::fs::create_dir(&real_dir).unwrap();
    let link_dir = dir.path().join("link");
    std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

    let target = link_dir.join("out.json");
    write_atomic(target.to_str().expect("utf8 path"), "{\"via\":\"symlink-dir\"}")
        .expect("write through symlinked parent dir should succeed");

    assert_eq!(std::fs::read_to_string(real_dir.join("out.json")).unwrap(), "{\"via\":\"symlink-dir\"}");
    assert_eq!(dir_entries(&real_dir), ["out.json"]);
}

fn diag(severity: DiagnosticSeverity, code: DiagnosticCode, message: &str, file: Option<&str>) -> Diagnostic {
    Diagnostic {
        severity,
        message: message.to_string(),
        file: file.map(str::to_string),
        line: None,
        column: None,
        help: None,
        code,
        affects: Vec::new(),
    }
}

#[test]
fn extract_subject_finds_first_quoted_substring() {
    assert_eq!(extract_subject("Cannot resolve type 'Date' in 'a.ts'"), "Date");
}

#[test]
fn extract_subject_falls_back_to_full_message_without_quotes() {
    let msg = "Discriminated union detected with discriminant prop 'kind'";
    // sanity: this one DOES have quotes, subject should be "kind"
    assert_eq!(extract_subject(msg), "kind");

    let msg_no_quotes = "Discriminated union detected";
    assert_eq!(extract_subject(msg_no_quotes), msg_no_quotes);
}

#[test]
fn single_diagnostic_is_unchanged_from_todays_format() {
    let d = diag(
        DiagnosticSeverity::Warning,
        DiagnosticCode::OpaqueType,
        "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
        Some("a.ts"),
    );
    let lines = format_diagnostics(std::slice::from_ref(&d));
    let expected = format!("  [{}] {}:{}", "warn".yellow(), "a.ts", d.message);
    assert_eq!(lines, vec![expected]);
}

#[test]
fn groups_same_code_and_subject_across_different_files() {
    let diagnostics = vec![
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'b.ts' — it will appear as opaque",
            Some("b.ts"),
        ),
    ];
    let lines = format_diagnostics(&diagnostics);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("(×2, 2 files)"), "{}", lines[0]);
}

#[test]
fn groups_same_code_and_subject_same_file_without_file_count() {
    let diagnostics = vec![
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
    ];
    let lines = format_diagnostics(&diagnostics);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("(×3)"), "{}", lines[0]);
    assert!(!lines[0].contains("files"), "{}", lines[0]);
}

#[test]
fn a_deduplicated_diagnostic_counts_once_per_affected_component() {
    let mut d = diag(
        DiagnosticSeverity::Warning,
        DiagnosticCode::OpaqueType,
        "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
        Some("a.ts"),
    );
    d.affects = vec!["Button".into(), "Card".into(), "Panel".into()];
    let lines = format_diagnostics(&[d]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].ends_with("(×3)"), "{}", lines[0]);
}

#[test]
fn different_code_keeps_diagnostics_in_separate_groups() {
    let diagnostics = vec![
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::IndexedAccessOpaque,
            "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
    ];
    let lines = format_diagnostics(&diagnostics);
    assert_eq!(lines.len(), 2, "{lines:?}");
}

#[test]
fn different_subject_keeps_diagnostics_in_separate_groups() {
    let diagnostics = vec![
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'RegExp' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
    ];
    let lines = format_diagnostics(&diagnostics);
    assert_eq!(lines.len(), 2, "{lines:?}");
}

#[test]
fn message_without_quotes_groups_by_full_message_without_panicking() {
    let diagnostics = vec![
        diag(
            DiagnosticSeverity::Info,
            DiagnosticCode::DiscriminatedUnion,
            "Discriminated union detected",
            Some("a.ts"),
        ),
        diag(
            DiagnosticSeverity::Info,
            DiagnosticCode::DiscriminatedUnion,
            "Discriminated union detected",
            Some("b.ts"),
        ),
        diag(DiagnosticSeverity::Info, DiagnosticCode::DiscriminatedUnion, "Some other message", Some("c.ts")),
    ];
    let lines = format_diagnostics(&diagnostics);
    assert_eq!(lines.len(), 2, "{lines:?}");
}

#[test]
fn groups_are_sorted_by_descending_occurrence_count() {
    let diagnostics = vec![
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'RegExp' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
            Some("a.ts"),
        ),
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'b.ts' — it will appear as opaque",
            Some("b.ts"),
        ),
        diag(
            DiagnosticSeverity::Warning,
            DiagnosticCode::OpaqueType,
            "Cannot resolve type 'Date' in 'c.ts' — it will appear as opaque",
            Some("c.ts"),
        ),
    ];
    let lines = format_diagnostics(&diagnostics);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("Date"), "{}", lines[0]);
    assert!(lines[0].contains("×3"), "{}", lines[0]);
    assert!(lines[1].contains("RegExp"), "{}", lines[1]);
}

#[test]
fn help_line_prints_once_per_group_from_representative() {
    let mut d1 = diag(
        DiagnosticSeverity::Warning,
        DiagnosticCode::OpaqueType,
        "Cannot resolve type 'Date' in 'a.ts' — it will appear as opaque",
        Some("a.ts"),
    );
    d1.help = Some("Check that the package is installed and its types are resolvable.".to_string());
    let mut d2 = diag(
        DiagnosticSeverity::Warning,
        DiagnosticCode::OpaqueType,
        "Cannot resolve type 'Date' in 'b.ts' — it will appear as opaque",
        Some("b.ts"),
    );
    d2.help = Some("Check that the package is installed and its types are resolvable.".to_string());

    let lines = format_diagnostics(&[d1, d2]);
    let help_lines: Vec<_> = lines.iter().filter(|l| l.contains("Check that the package is installed")).collect();
    assert_eq!(help_lines.len(), 1, "{lines:?}");
}
