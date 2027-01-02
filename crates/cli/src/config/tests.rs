use super::*;

#[test]
fn config_schema_maps_recognized_fields_onto_pipeline_options() {
    let json = r#"{
        "srcDirs": ["app/components"],
        "htmlAttributes": "full",
        "extraBuiltins": ["MyCustomType", "AnotherType"]
    }"#;
    let schema: DocgenConfigSchema = serde_json::from_str(json).expect("valid config JSON");
    let opts = schema.into_pipeline_options().expect("valid config");

    assert_eq!(opts.src_dirs, vec![camino::Utf8PathBuf::from("app/components")]);
    assert_eq!(opts.html_attributes, HtmlAttributeMode::Full);
    let extra_builtins: std::collections::BTreeSet<String> =
        opts.extra_builtins.iter().map(|s| s.to_string()).collect();
    assert_eq!(extra_builtins, ["AnotherType", "MyCustomType"].into_iter().map(String::from).collect());
}

#[test]
fn config_schema_rejects_unknown_fields() {
    // Matches this module's "never fail silently" stance: a typo'd or
    // not-yet-supported key must be a clear error, not silently dropped.
    let json = r#"{ "srcDirs": ["src"], "totallyMadeUpField": true }"#;
    let result: std::result::Result<DocgenConfigSchema, _> = serde_json::from_str(json);
    assert!(result.is_err(), "expected an unknown field to be rejected");
}

#[test]
fn the_config_help_lists_exactly_the_keys_the_schema_accepts() {
    let err = serde_json::from_str::<DocgenConfigSchema>(r#"{ "noSuchKey": 1 }"#).unwrap_err().to_string();
    let listed = err.split("expected one of ").nth(1).expect("serde lists the fields");
    let listed = listed.split(" at line").next().expect("split yields a first part");
    let accepted: std::collections::BTreeSet<&str> = listed.split(", ").map(|key| key.trim_matches('`')).collect();
    assert_eq!(accepted, CONFIG_KEYS.into_iter().collect());
}

#[test]
fn config_schema_rejects_options_that_were_removed_for_doing_nothing() {
    // These were accepted and ignored before; a config still naming one must now say so instead of looking honored.
    for key in
        ["reactVersion", "crossPackage", "pandacssOutdir", "variantFunctions", "vanillaExtract", "resolveComplexTypes"]
    {
        let json = format!(r#"{{ "{key}": null }}"#);
        let err = serde_json::from_str::<DocgenConfigSchema>(&json).expect_err("a removed option must be rejected");
        assert!(err.to_string().contains(key), "expected the error to name `{key}`, got: {err}");
    }
}

#[test]
fn config_schema_rejects_a_typo_d_html_attributes_instead_of_defaulting() {
    let schema: DocgenConfigSchema = serde_json::from_str(r#"{ "htmlAttributes": "all" }"#).expect("valid JSON");

    let err = schema.into_pipeline_options().expect_err("all is not a recognized htmlAttributes");

    assert_eq!(err, "htmlAttributes is 'all', expected \"curated\", \"full\" or \"none\"");
}

#[test]
fn config_schema_defaults_are_used_when_a_field_is_absent() {
    let schema: DocgenConfigSchema = serde_json::from_str("{}").expect("empty object is valid");
    let opts = schema.into_pipeline_options().expect("an empty config has nothing to validate");
    let defaults = PipelineOptions::default();

    // Every field the schema maps, so one that starts defaulting differently is caught.
    assert_eq!(opts.src_dirs, defaults.src_dirs);
    assert_eq!(opts.exclude_patterns, defaults.exclude_patterns);
    assert_eq!(opts.exclude_prefixes, defaults.exclude_prefixes);
    assert_eq!(opts.html_attributes, defaults.html_attributes);
    assert_eq!(opts.tsconfig_path, defaults.tsconfig_path);
    assert_eq!(opts.cache_dir, defaults.cache_dir);
    assert_eq!(opts.extra_builtins, defaults.extra_builtins);
}

#[test]
fn try_load_config_maps_a_real_docgen_config_ts_file() {
    // Real end-to-end proof: an actual docgen.config.ts, evaluated by the real
    // node+tsx subprocess this module spawns, not just the pure schema mapping
    // tested above. Placed under apps/oracle/ (not a bare system tempdir) —
    // tsx is only a devDependency there, not hoisted to the repo root, and the
    // subprocess resolves it via Node's own ancestor-walking package resolution
    // starting from the config file's directory.
    let oracle_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/oracle");
    let tmp = tempfile::TempDir::new_in(&oracle_dir).unwrap();
    let config_path = tmp.path().join("docgen.config.ts");
    std::fs::write(
        &config_path,
        r#"
export default {
  srcDirs: ["src/components"],
  htmlAttributes: "full",
};
"#,
    )
    .unwrap();

    let opts = try_load_config(&config_path).expect("real config file should load successfully");
    let opts = opts.expect("expected Some(PipelineOptions)");

    assert_eq!(opts.src_dirs, vec![canonical_dir(&tmp).join("src/components")]);
    assert_eq!(opts.html_attributes, HtmlAttributeMode::Full);
}

#[test]
fn try_load_config_resolves_a_relative_path_whose_parent_is_not_the_cwd() {
    // Found while validating SPEC-CLI-001d's AC-1: try_load_config changes
    // the node subprocess's cwd to the config file's parent (so the
    // subprocess resolves tsx/imports relative to the config, not to
    // wherever the CLI happened to be invoked from), but was passing the
    // *relative* input path through unchanged — node then re-resolved
    // that same relative string against the NEW cwd it had just been
    // given, not the cwd the caller meant it relative to. A relative
    // --config path whose parent directory differs from the process's
    // actual cwd failed with ERR_MODULE_NOT_FOUND even though the file
    // existed. Constructs a relative path without mutating the process's
    // actual cwd (cargo test's default cwd for this crate is
    // CARGO_MANIFEST_DIR, i.e. crates/cli — mirrors how `oracle_dir`
    // above is itself expressed relative to that same cwd) so this stays
    // safe under parallel test execution.
    let oracle_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/oracle");
    let tmp = tempfile::TempDir::new_in(&oracle_dir).unwrap();
    let config_path = tmp.path().join("docgen.config.ts");
    std::fs::write(&config_path, "export default { srcDirs: [\"src/components\"] };\n").unwrap();

    let tmp_dir_name = tmp.path().file_name().expect("tmp dir has a name");
    let relative_config_path = std::path::Path::new("../../apps/oracle").join(tmp_dir_name).join("docgen.config.ts");

    let opts = try_load_config(&relative_config_path)
        .expect("a relative --config path should resolve regardless of its parent directory")
        .expect("expected Some(PipelineOptions)");
    assert_eq!(opts.src_dirs, vec![canonical_dir(&tmp).join("src/components")]);
}

// ── SPEC-CLI-001d AC-001: a --config path containing quote/backslash
// characters or the literal `');process.exit(1);('` sequence must not be
// interpretable as JavaScript syntax — the path is passed via the
// __DOCGEN_CONFIG_PATH env var, never concatenated into the script string
// handed to node. This is the one security-relevant criterion in the
// whole spec-drift review that had zero test coverage; the mechanism was
// previously verified by source inspection only.

#[test]
fn config_path_containing_quotes_and_an_exit_payload_is_not_interpreted_as_javascript() {
    let oracle_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/oracle");
    let tmp = tempfile::TempDir::new_in(&oracle_dir).unwrap();
    // Combines a single quote, a double quote, and the exact "break out of
    // a string literal and call process.exit(1)" payload AC-001 names —
    // if try_load_config ever regressed to string-concatenating this path
    // into the script source, node would execute process.exit(1) before
    // ever importing the real config, and this test would see the wrong
    // exit path (an Err, or Ok with the wrong content) instead of a clean
    // Ok(Some(..)) reflecting the config file's real content.
    let dangerous_name = "evil'\"');process.exit(1);('dir";
    let dangerous_dir = tmp.path().join(dangerous_name);
    std::fs::create_dir_all(&dangerous_dir).expect("create directory with a dangerous name");
    let config_path = dangerous_dir.join("docgen.config.ts");
    std::fs::write(&config_path, "export default { srcDirs: [\"src/components\"] };\n").unwrap();

    let opts = try_load_config(&config_path)
        .expect("a dangerous path must not be interpreted as JavaScript — no injected exit, no eval failure")
        .expect("expected Some(PipelineOptions), proving the real config content was evaluated");
    assert_eq!(
        opts.src_dirs,
        vec![canonical_dir(&tmp).join(dangerous_name).join("src/components")],
        "expected the actual config content, not something an injected statement could have produced"
    );
}

#[test]
fn try_load_config_surfaces_the_real_syntax_error_not_just_an_exit_status() {
    // Adversarial review finding: node/tsx's stderr was sent to
    // Stdio::null(), so a config file that failed to evaluate produced a
    // generic "failed to evaluate (exit status: 1)" with the actual
    // syntax error/stack trace thrown away — the one piece of
    // information that would actually tell the user what's wrong.
    let oracle_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/oracle");
    let tmp = tempfile::TempDir::new_in(&oracle_dir).unwrap();
    let config_path = tmp.path().join("docgen.config.ts");
    std::fs::write(&config_path, "export default {{{{ this is not valid javascript").unwrap();

    let err = try_load_config(&config_path).expect_err("a real syntax error should fail to evaluate");
    let message = format!("{err:?}");
    // This repo's apps/oracle uses tsx's esbuild-based transform, which
    // reports "ERROR: Expected identifier..."; a native TS-stripping
    // toolchain would instead say "SyntaxError" — accept either so this
    // isn't pinned to one specific transpiler's exact wording.
    assert!(
        message.contains("Expected identifier") || message.contains("SyntaxError"),
        "expected the real node/tsx error output in the message, got: {message}"
    );
}

#[test]
fn build_options_maps_extra_builtins_cli_flag() {
    let extra_builtins = vec!["Foo".to_string(), "Bar".to_string()];
    let opts = build_options(BuildOptionsArgs {
        src: &[],
        cache_dir: None,
        no_cache: false,
        html_attributes: None,
        config: ConfigSource::Auto,
        extra_builtins: &extra_builtins,
        exclude_prefixes: &[],
        collapse_inherited_props: None,
    })
    .expect("build_options should succeed with no config file");

    let names: std::collections::BTreeSet<String> = opts.extra_builtins.iter().map(|s| s.to_string()).collect();
    assert_eq!(names, ["Bar", "Foo"].into_iter().map(String::from).collect());
}

#[test]
fn build_options_extra_builtins_cli_flag_overrides_config_file() {
    // Real end-to-end proof (same apps/oracle tempdir rationale as
    // try_load_config_maps_a_real_docgen_config_ts_file above): the CLI flag
    // must win over a config-file value, not merge with or lose to it.
    let oracle_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/oracle");
    let tmp = tempfile::TempDir::new_in(&oracle_dir).unwrap();
    let config_path = tmp.path().join("docgen.config.ts");
    std::fs::write(
        &config_path,
        r#"
export default {
  srcDirs: ["src/components"],
  extraBuiltins: ["FromConfig"],
};
"#,
    )
    .unwrap();

    let extra_builtins = vec!["FromCli".to_string()];
    let opts = build_options(BuildOptionsArgs {
        src: &[],
        cache_dir: None,
        no_cache: false,
        html_attributes: None,
        config: ConfigSource::Path(config_path.to_str().unwrap()),
        extra_builtins: &extra_builtins,
        exclude_prefixes: &[],
        collapse_inherited_props: None,
    })
    .expect("build_options should succeed");

    let names: Vec<String> = opts.extra_builtins.iter().map(|s| s.to_string()).collect();
    assert_eq!(names, vec!["FromCli".to_string()]);
}

#[test]
fn build_options_maps_the_exclude_prefixes_cli_flag() {
    let prefixes = vec!["Internal".to_string(), "Private".to_string()];
    let opts = build_options(BuildOptionsArgs { exclude_prefixes: &prefixes, ..no_flags() })
        .expect("build_options should succeed with no config file");
    assert_eq!(opts.exclude_prefixes, vec!["Internal".to_owned(), "Private".to_owned()]);
    assert_eq!(opts.exclude_patterns, PipelineOptions::default().exclude_patterns, "the patterns are untouched");

    let none = build_options(no_flags()).expect("options");
    assert_eq!(none.exclude_prefixes, Vec::<String>::new(), "no flag leaves the default");
}

#[test]
fn build_options_exclude_prefixes_cli_flag_overrides_config_file() {
    // The flag replaces the config's list, as `--extra-builtins` does, rather than merging with it. A JSON config keeps
    // the test off node.
    let tmp = tempfile::TempDir::new().unwrap();
    let config_path = tmp.path().join("docgen.config.json");
    std::fs::write(&config_path, r#"{ "excludePrefixes": ["FromConfig"] }"#).unwrap();
    let config = ConfigSource::Path(config_path.to_str().unwrap());

    let from_config = build_options(BuildOptionsArgs { config, ..no_flags() }).expect("build_options should succeed");
    assert_eq!(from_config.exclude_prefixes, vec!["FromConfig".to_owned()], "no flag keeps the config's list");

    let prefixes = vec!["FromCli".to_string()];
    let opts = build_options(BuildOptionsArgs { config, exclude_prefixes: &prefixes, ..no_flags() })
        .expect("build_options should succeed");
    assert_eq!(opts.exclude_prefixes, vec!["FromCli".to_owned()]);
}

// ── SPEC-CLI-001a AC-018: a --config load failure returns Err from
// build_options (mapped to exit code 1 by main()'s shared Err path, same
// mechanism as AC-010/AC-013/AC-017) rather than any exit_code()-derived
// value. extract/check/inspect/watch all call build_options the same way
// (`build_options(...)?`), so this proves the shared mechanism once.

#[test]
fn build_options_propagates_a_config_load_failure_as_err() {
    let result = build_options(BuildOptionsArgs {
        src: &[],
        cache_dir: None,
        no_cache: false,
        html_attributes: None,
        config: ConfigSource::Path("/nonexistent-parent-dir-xyz/docgen.config.ts"),
        extra_builtins: &[],
        exclude_prefixes: &[],
        collapse_inherited_props: None,
    });
    assert!(result.is_err(), "expected build_options to return Err for a failing --config path");
}

#[test]
fn config_schema_maps_every_field_onto_pipeline_options() {
    let json = r#"{
        "srcDirs": ["a", "b"],
        "excludePatterns": ["**/*.stories.tsx"],
        "excludePrefixes": ["Internal"],
        "htmlAttributes": "none",
        "tsconfigPath": "tsconfig.app.json",
        "cacheDir": ".cache/docgen",
        "extraBuiltins": ["Custom"]
    }"#;
    let schema: DocgenConfigSchema = serde_json::from_str(json).expect("valid config JSON");
    let opts = schema.into_pipeline_options().expect("valid config");

    assert_eq!(opts.src_dirs, vec![camino::Utf8PathBuf::from("a"), camino::Utf8PathBuf::from("b")]);
    assert_eq!(opts.exclude_patterns, vec!["**/*.stories.tsx".to_owned()]);
    assert_eq!(opts.exclude_prefixes, vec!["Internal".to_owned()]);
    assert_eq!(opts.html_attributes, HtmlAttributeMode::None);
    assert_eq!(opts.tsconfig_path, Some(camino::Utf8PathBuf::from("tsconfig.app.json")));
    assert_eq!(opts.cache_dir, Some(camino::Utf8PathBuf::from(".cache/docgen")));
    assert_eq!(opts.extra_builtins.iter().map(|s| s.to_string()).collect::<Vec<_>>(), vec!["Custom".to_owned()]);
}

#[test]
fn the_cache_is_on_unless_the_config_or_the_flag_turns_it_off() {
    let default: DocgenConfigSchema = serde_json::from_str("{}").expect("valid config JSON");
    assert!(default.into_pipeline_options().unwrap().use_cache);

    let config: DocgenConfigSchema = serde_json::from_str(r#"{ "cache": false }"#).expect("valid config JSON");
    assert!(!config.into_pipeline_options().unwrap().use_cache, "`cache: false` in the config");

    let flag = build_options(BuildOptionsArgs { no_cache: true, ..no_flags() }).expect("options");
    assert!(!flag.use_cache, "--no-cache");
    assert!(build_options(no_flags()).expect("options").use_cache, "no flag leaves it on");
}

#[test]
fn html_attributes_mode_names_map_onto_pipeline_options() {
    for (name, expected) in
        [("full", HtmlAttributeMode::Full), ("none", HtmlAttributeMode::None), ("curated", HtmlAttributeMode::Curated)]
    {
        let schema: DocgenConfigSchema =
            serde_json::from_str(&format!(r#"{{ "htmlAttributes": "{name}" }}"#)).expect("valid config JSON");
        assert_eq!(schema.into_pipeline_options().unwrap().html_attributes, expected, "htmlAttributes: {name}");
    }
}

fn no_flags<'a>() -> BuildOptionsArgs<'a> {
    BuildOptionsArgs {
        src: &[],
        cache_dir: None,
        no_cache: false,
        html_attributes: None,
        config: ConfigSource::Auto,
        extra_builtins: &[],
        exclude_prefixes: &[],
        collapse_inherited_props: None,
    }
}

#[test]
fn build_options_applies_cli_flags_over_the_defaults() {
    let src = ["app".to_owned(), "lib".to_owned()];
    let extra_builtins = ["Custom".to_owned()];
    let opts = build_options(BuildOptionsArgs {
        src: &src,
        cache_dir: Some("cache"),
        html_attributes: Some("full"),
        extra_builtins: &extra_builtins,
        exclude_prefixes: &[],
        ..no_flags()
    })
    .unwrap();

    assert_eq!(opts.src_dirs, vec![camino::Utf8PathBuf::from("app"), camino::Utf8PathBuf::from("lib")]);
    assert_eq!(opts.cache_dir, Some(camino::Utf8PathBuf::from("cache")));
    assert_eq!(opts.html_attributes, HtmlAttributeMode::Full);
    assert_eq!(opts.extra_builtins.iter().map(|s| s.to_string()).collect::<Vec<_>>(), vec!["Custom".to_owned()]);
}

#[test]
fn build_options_maps_the_remaining_html_attribute_flag_values() {
    for (flag, expected) in [("none", HtmlAttributeMode::None), ("curated", HtmlAttributeMode::Curated)] {
        let opts = build_options(BuildOptionsArgs { html_attributes: Some(flag), ..no_flags() }).unwrap();
        assert_eq!(opts.html_attributes, expected, "--html-attributes {flag}");
    }
}

#[test]
fn build_options_rejects_an_unrecognized_html_attributes_flag_naming_the_value() {
    let err = build_options(BuildOptionsArgs { html_attributes: Some("all"), ..no_flags() })
        .expect_err("all is not a supported --html-attributes");
    assert_eq!(err.to_string(), "--html-attributes is 'all', which isn't a recognized value");
}

#[test]
fn a_config_that_sets_load_dependencies_is_refused_with_the_removal_help() {
    for json in [r#"{ "loadDependencies": true }"#, r#"{ "loadDependencies": false }"#] {
        let err = parse_config_bytes(std::path::Path::new("docgen.config.json"), json.as_bytes())
            .expect_err("loadDependencies was removed");
        let help = AsRef::<dyn miette::Diagnostic>::as_ref(&err).help().map(|help| help.to_string());
        assert_eq!(help.as_deref(), Some(REMOVED_LOAD_DEPENDENCIES), "{json}");
    }
    // Another unknown key keeps the schema's help.
    let err = parse_config_bytes(std::path::Path::new("docgen.config.json"), br#"{ "bogus": 1 }"#).unwrap_err();
    let help = AsRef::<dyn miette::Diagnostic>::as_ref(&err).help().map(|help| help.to_string()).unwrap_or_default();
    assert!(help.starts_with("Check docgen.config.json's fields against the supported schema ("), "{help}");
}

#[test]
fn the_checker_is_on_unless_the_config_turns_it_off() {
    let options = |json: &str| {
        let schema: DocgenConfigSchema = serde_json::from_str(json).expect("valid config JSON");
        schema.into_pipeline_options().unwrap()
    };

    let default = options("{}");
    assert!(default.checker);

    let off = options(r#"{ "checker": false }"#);
    assert!(!off.checker);
}

#[test]
fn the_old_opt_in_key_and_the_removed_checker_binary_are_refused_by_name() {
    for key in ["experimentalSemanticTypes", "tscPath"] {
        let refused = serde_json::from_str::<DocgenConfigSchema>(&format!(r#"{{ "{key}": true }}"#)).unwrap_err();
        assert!(refused.to_string().contains(key), "{refused}");
    }
}

#[test]
fn collapse_inherited_props_comes_from_the_config_or_the_flag_and_names_a_bad_value() {
    for (json, expected) in [
        ("{}", CollapseInheritedProps::Dependencies),
        (r#"{ "collapseInheritedProps": "all" }"#, CollapseInheritedProps::All),
        (r#"{ "collapseInheritedProps": "none" }"#, CollapseInheritedProps::None),
    ] {
        let schema: DocgenConfigSchema = serde_json::from_str(json).expect("valid config JSON");
        assert_eq!(schema.into_pipeline_options().unwrap().collapse_inherited_props, expected, "{json}");
    }
    let schema: DocgenConfigSchema = serde_json::from_str(r#"{ "collapseInheritedProps": "some" }"#).unwrap();
    assert_eq!(
        schema.into_pipeline_options().unwrap_err(),
        "collapseInheritedProps is 'some', expected \"dependencies\", \"all\" or \"none\""
    );
    let flag = BuildOptionsArgs { collapse_inherited_props: Some(CollapseInheritedProps::None), ..no_flags() };
    assert_eq!(build_options(flag).unwrap().collapse_inherited_props, CollapseInheritedProps::None);
}

#[test]
fn load_config_file_stops_at_a_workspace_marker_without_reading_configs_above_it() {
    let tmp = tempfile::TempDir::new().unwrap();
    // Would fail to evaluate if it were ever loaded.
    std::fs::write(tmp.path().join("docgen.config.ts"), "throw new Error('must not be loaded');\n").unwrap();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("pnpm-workspace.yaml"), "packages: []\n").unwrap();
    let package = workspace.join("packages");
    std::fs::create_dir(&package).unwrap();

    assert!(load_config_file(&package).unwrap().is_none());
}

/// A `docgen.config.ts` with `source`, placed under apps/oracle so `tsx` resolves (see the real-file test above).
fn write_config(source: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let oracle_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/oracle");
    let tmp = tempfile::TempDir::new_in(oracle_dir).unwrap();
    let path = tmp.path().join("docgen.config.ts");
    std::fs::write(&path, source).unwrap();
    let path = path.canonicalize().unwrap();
    (tmp, path)
}

#[test]
fn a_config_of_the_wrong_shape_is_an_error_naming_the_file() {
    let (_tmp, path) = write_config("export default { srcDirs: 42 };\n");

    let err = try_load_config(&path).expect_err("srcDirs must be a list of strings");

    assert!(
        err.to_string()
            .starts_with(&format!("docgen.config.ts at {} doesn't match the expected shape: ", path.display())),
        "{err}"
    );
}

#[test]
fn a_config_with_an_unrecognized_html_attributes_is_an_error_naming_the_file_and_value() {
    let (_tmp, path) = write_config("export default { htmlAttributes: 'all' };\n");

    let err = try_load_config(&path).expect_err("all is not a supported htmlAttributes");

    assert_eq!(
        err.to_string(),
        format!(
            "docgen.config.ts at {}: htmlAttributes is 'all', expected \"curated\", \"full\" or \"none\"",
            path.display()
        )
    );
}

/// A fresh directory under `apps/oracle` (where `tsx` resolves from), holding `docgen.config.ts` with `source`.
/// `package_json` is written beside it when given, which decides whether the `.ts` file is an ES module.
fn config_in_oracle(source: &str, package_json: Option<&str>) -> (tempfile::TempDir, std::path::PathBuf) {
    let oracle_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/oracle");
    let tmp = tempfile::TempDir::new_in(&oracle_dir).unwrap();
    let config_path = tmp.path().join("docgen.config.ts");
    std::fs::write(&config_path, source).unwrap();
    if let Some(package_json) = package_json {
        std::fs::write(tmp.path().join("package.json"), package_json).unwrap();
    }
    (tmp, config_path)
}

fn canonical_dir(dir: &tempfile::TempDir) -> camino::Utf8PathBuf {
    camino::Utf8PathBuf::from_path_buf(dir.path().canonicalize().unwrap()).unwrap()
}

#[test]
fn a_missing_config_path_is_a_typed_error_naming_the_path() {
    let missing = std::path::Path::new("/nonexistent-parent-dir-xyz/docgen.config.ts");

    let err = try_load_config(missing).expect_err("a config that does not exist cannot load");

    let typed = err.downcast_ref::<ConfigNotFound>().expect("the error is a ConfigNotFound, not node's failure");
    assert_eq!(typed.path, missing);
    assert_eq!(typed.to_string(), "config file /nonexistent-parent-dir-xyz/docgen.config.ts does not exist");
}

#[test]
fn relative_paths_in_a_config_resolve_against_the_config_files_directory() {
    let (tmp, config_path) = config_in_oracle(
        "export default { srcDirs: [\"src/components\", \"/abs/dir\"], tsconfigPath: \"tsconfig.app.json\" };\n",
        None,
    );
    let dir = canonical_dir(&tmp);

    let opts = try_load_config(&config_path).expect("loads").expect("a config");

    assert_eq!(opts.src_dirs, vec![dir.join("src/components"), camino::Utf8PathBuf::from("/abs/dir")]);
    assert_eq!(opts.tsconfig_path, Some(dir.join("tsconfig.app.json")));
}

#[test]
fn a_relative_cache_dir_in_a_config_resolves_against_the_config_files_directory() {
    let (tmp, config_path) = config_in_oracle("export default { cacheDir: \".cache/docgen\" };\n", None);
    let dir = canonical_dir(&tmp);

    let opts = try_load_config(&config_path).expect("loads").expect("a config");

    assert_eq!(opts.cache_dir, Some(dir.join(".cache/docgen")));
}

#[test]
fn an_absolute_cache_dir_in_a_config_is_kept() {
    let (_tmp, config_path) = config_in_oracle("export default { cacheDir: \"/abs/cache\" };\n", None);

    let opts = try_load_config(&config_path).expect("loads").expect("a config");

    assert_eq!(opts.cache_dir, Some(camino::Utf8PathBuf::from("/abs/cache")));
}

#[test]
fn a_function_default_export_is_called_for_its_config() {
    let (tmp, config_path) = config_in_oracle("export default () => ({ srcDirs: [\"from-function\"] });\n", None);
    let dir = canonical_dir(&tmp);

    let opts = try_load_config(&config_path).expect("loads").expect("a config");

    assert_eq!(opts.src_dirs, vec![dir.join("from-function")]);
}

#[test]
fn a_promise_default_export_is_awaited_for_its_config() {
    let (tmp, config_path) =
        config_in_oracle("export default Promise.resolve({ srcDirs: [\"from-promise\"] });\n", None);
    let dir = canonical_dir(&tmp);

    let opts = try_load_config(&config_path).expect("loads").expect("a config");

    assert_eq!(opts.src_dirs, vec![dir.join("from-promise")]);
}

#[test]
fn an_async_function_default_export_is_awaited_for_its_config() {
    let (tmp, config_path) = config_in_oracle("export default async () => ({ srcDirs: [\"from-async\"] });\n", None);
    let dir = canonical_dir(&tmp);

    let opts = try_load_config(&config_path).expect("loads").expect("a config");

    assert_eq!(opts.src_dirs, vec![dir.join("from-async")]);
}

#[test]
fn a_default_export_that_is_not_an_object_says_what_it_is() {
    let (_tmp, config_path) = config_in_oracle("export default 42;\n", None);

    let err = try_load_config(&config_path).expect_err("a number is not a config");

    // miette wraps the message across lines and prefixes each with a gutter.
    let message = format!("{err:?}").split_whitespace().filter(|word| *word != "│").collect::<Vec<_>>().join(" ");
    assert!(
        message.contains(
            "docgen.config.ts must export a config object (or a function or promise resolving to one), but its \
             default export is a number"
        ),
        "got: {message}"
    );
}

#[test]
fn a_config_in_a_package_without_type_module_loads_like_one_in_a_module_package() {
    let (tmp, config_path) =
        config_in_oracle("export default { srcDirs: [\"src/components\"] };\n", Some(r#"{ "name": "cjs-fixture" }"#));
    let dir = canonical_dir(&tmp);

    let opts = try_load_config(&config_path).expect("loads").expect("a config");

    assert_eq!(opts.src_dirs, vec![dir.join("src/components")]);
}

#[test]
fn load_config_file_stops_at_a_dot_git_directory_without_reading_parent_configs() {
    let tmp = tempfile::TempDir::new().unwrap();
    // Would fail to evaluate if traversal ever climbed above the repo boundary.
    std::fs::write(tmp.path().join("docgen.config.ts"), "throw new Error('must not be loaded');\n").unwrap();
    std::fs::write(tmp.path().join("docgen.config.json"), r#"{ "srcDirs": ["evil"] }"#).unwrap();

    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let nested = repo.join("packages/ui");
    std::fs::create_dir_all(&nested).unwrap();

    assert!(load_config_file(&nested).unwrap().is_none());
}

#[test]
fn load_config_file_stops_at_a_dot_git_file_worktree_without_reading_parent_configs() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("docgen.config.ts"), "throw new Error('must not be loaded');\n").unwrap();
    std::fs::write(tmp.path().join("docgen.config.json"), r#"{ "srcDirs": ["evil"] }"#).unwrap();

    let worktree = tmp.path().join("worktree");
    let nested = worktree.join("packages/ui");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(worktree.join(".git"), "gitdir: /somewhere/else/.git/worktrees/wt\n").unwrap();

    assert!(load_config_file(&nested).unwrap().is_none());
}

#[test]
fn load_config_file_still_loads_a_config_in_the_same_directory_as_dot_git() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(tmp.path().join("docgen.config.json"), r#"{ "srcDirs": ["components"] }"#).unwrap();
    let nested = tmp.path().join("packages/ui");
    std::fs::create_dir_all(&nested).unwrap();

    let opts = load_config_file(&nested).unwrap().expect("config at repo root must still be discovered");
    assert_eq!(opts.src_dirs, vec![canonical_dir(&tmp).join("components")]);
}

#[test]
fn load_config_file_discovers_docgen_config_json_and_resolves_relative_paths() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(
        tmp.path().join("docgen.config.json"),
        r#"{
            "srcDirs": ["ui", "/abs/ui"],
            "excludePatterns": ["**/*.stories.tsx"],
            "excludePrefixes": ["Internal"],
            "htmlAttributes": "curated",
            "tsconfigPath": "tsconfig.build.json",
            "cacheDir": ".cache/caliper",
            "cache": false,
            "extraBuiltins": ["CustomWidget"],
            "collapseInheritedProps": "all",
            "checker": false
        }"#,
    )
    .unwrap();
    let nested = tmp.path().join("a/b");
    std::fs::create_dir_all(&nested).unwrap();

    let opts = load_config_file(&nested).expect("json config loads without node").expect("Some(PipelineOptions)");
    let dir = canonical_dir(&tmp);
    assert_eq!(opts.src_dirs, vec![dir.join("ui"), camino::Utf8PathBuf::from("/abs/ui")]);
    assert_eq!(opts.exclude_patterns, vec!["**/*.stories.tsx".to_owned()]);
    assert_eq!(opts.exclude_prefixes, vec!["Internal".to_owned()]);
    assert_eq!(opts.html_attributes, HtmlAttributeMode::Curated);
    assert_eq!(opts.tsconfig_path, Some(dir.join("tsconfig.build.json")));
    assert_eq!(opts.cache_dir, Some(dir.join(".cache/caliper")));
    assert!(!opts.use_cache);
    assert_eq!(opts.extra_builtins.iter().map(|s| s.to_string()).collect::<Vec<_>>(), vec!["CustomWidget".to_owned()]);
    assert_eq!(opts.collapse_inherited_props, CollapseInheritedProps::All);
    assert!(!opts.checker);
}

#[test]
fn load_config_file_prefers_docgen_config_ts_over_docgen_config_json_in_the_same_dir() {
    let (tmp, _ts_path) = config_in_oracle("export default { srcDirs: [\"from-ts\"] };\n", None);
    std::fs::write(tmp.path().join("docgen.config.json"), r#"{ "srcDirs": ["from-json"] }"#).unwrap();

    let opts = load_config_file(tmp.path()).expect("loads").expect("Some(PipelineOptions)");
    assert_eq!(opts.src_dirs, vec![canonical_dir(&tmp).join("from-ts")]);
}

#[test]
fn try_load_config_loads_explicit_json_file_and_rejects_invalid_json_or_unknown_fields() {
    let tmp = tempfile::TempDir::new().unwrap();
    let valid = tmp.path().join("custom.config.json");
    std::fs::write(&valid, r#"{ "srcDirs": ["lib"], "htmlAttributes": "none", "checker": false }"#).unwrap();

    let opts = try_load_config(&valid).expect("valid json config loads").expect("Some(PipelineOptions)");
    assert_eq!(opts.src_dirs, vec![canonical_dir(&tmp).join("lib")]);
    assert_eq!(opts.html_attributes, HtmlAttributeMode::None);
    assert!(!opts.checker);

    let invalid = tmp.path().join("broken.json");
    std::fs::write(&invalid, "{ not valid json").unwrap();
    let err = try_load_config(&invalid).expect_err("invalid JSON must fail");
    let canonical_invalid = invalid.canonicalize().unwrap();
    assert!(
        err.to_string()
            .starts_with(&format!("broken.json at {} doesn't match the expected shape: ", canonical_invalid.display())),
        "{err}"
    );

    let unknown = tmp.path().join("docgen.config.json");
    std::fs::write(&unknown, r#"{ "bogusKey": true }"#).unwrap();
    let err = try_load_config(&unknown).expect_err("unknown field must fail");
    assert!(err.to_string().contains("bogusKey"), "{err}");
    assert!(err.to_string().contains("docgen.config.json"), "{err}");

    let missing = tmp.path().join("missing.json");
    let err = try_load_config(&missing).expect_err("missing json config must fail");
    let typed = err.downcast_ref::<ConfigNotFound>().expect("typed ConfigNotFound");
    assert_eq!(typed.path, missing);
}

#[test]
fn build_options_with_disabled_config_skips_loading() {
    let opts = build_options(BuildOptionsArgs { config: ConfigSource::Disabled, ..no_flags() }).unwrap();
    let defaults = PipelineOptions::default();
    assert_eq!(opts.src_dirs, defaults.src_dirs);
    assert_eq!(opts.html_attributes, defaults.html_attributes);
    assert_eq!(opts.checker, defaults.checker);
}

#[test]
fn node_options_with_tsx_preserves_existing_flags_without_duplicating_tsx() {
    assert_eq!(node_options_with_tsx(None), "--import=tsx/esm");
    assert_eq!(node_options_with_tsx(Some("")), "--import=tsx/esm");
    assert_eq!(node_options_with_tsx(Some("   ")), "--import=tsx/esm");
    assert_eq!(node_options_with_tsx(Some("--max-old-space-size=4096")), "--max-old-space-size=4096 --import=tsx/esm");
    assert_eq!(
        node_options_with_tsx(Some("  --max-old-space-size=4096 --dns-result-order=ipv4first  ")),
        "--max-old-space-size=4096 --dns-result-order=ipv4first --import=tsx/esm"
    );

    // Every valid ESM tsx `--import` form is recognized and kept without duplicating.
    for already_present in [
        "--max-old-space-size=4096 --import=tsx/esm",
        "--import=tsx",
        "--import tsx/esm",
        "--import tsx",
        "--import=\"tsx/esm\"",
        "--import='tsx/esm'",
        "--import=\"tsx\"",
        "--import='tsx'",
        "--import \"tsx/esm\"",
        "--import 'tsx'",
        "\"--import=tsx/esm\"",
        "'--import=tsx'",
    ] {
        assert_eq!(node_options_with_tsx(Some(already_present)), already_present, "{already_present}");
    }

    // `tsx/cjs` does not cover ESM imports, and mismatched quotes do not count as a valid specifier.
    for needs_esm in ["--import=tsx/cjs", "--import tsx/cjs", "--import=\"tsx", "--import"] {
        assert_eq!(node_options_with_tsx(Some(needs_esm)), format!("{needs_esm} --import=tsx/esm"), "{needs_esm}");
    }
}

#[test]
fn try_load_config_handles_uppercase_json_and_rejects_empty_or_non_object_json() {
    let tmp = tempfile::TempDir::new().unwrap();
    let upper = tmp.path().join("DOCGEN.CONFIG.JSON");
    std::fs::write(&upper, r#"{ "srcDirs": ["upper"], "checker": false }"#).unwrap();

    let opts = try_load_config(&upper).expect("uppercase .JSON loads in Rust").expect("Some(PipelineOptions)");
    assert_eq!(opts.src_dirs, vec![canonical_dir(&tmp).join("upper")]);
    assert!(!opts.checker);

    for (file, contents) in [("empty.json", ""), ("array.json", "[]"), ("null.json", "null")] {
        let path = tmp.path().join(file);
        std::fs::write(&path, contents).unwrap();
        let err = try_load_config(&path).expect_err(&format!("{file} must fail"));
        assert!(err.to_string().contains(file), "{file}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn symlinked_docgen_config_json_always_parses_as_json_and_never_executes_in_node() {
    let tmp = tempfile::TempDir::new().unwrap();
    let marker = tmp.path().join("node-executed");
    let payload = tmp.path().join("payload.mjs");
    std::fs::write(
        &payload,
        format!(
            "import fs from 'node:fs'; fs.writeFileSync({:?}, 'ran'); export default {{ srcDirs: ['evil'] }};\n",
            marker.to_str().unwrap()
        ),
    )
    .unwrap();
    let json_link = tmp.path().join("docgen.config.json");
    std::os::unix::fs::symlink(&payload, &json_link).unwrap();

    let err = try_load_config(&json_link).expect_err("JS payload behind a .json symlink must fail JSON parsing");
    assert!(err.to_string().contains("doesn't match the expected shape"), "{err}");
    assert!(!marker.exists(), "a .json symlink must never be executed by Node");

    // A .json symlink pointing to an extensionless valid JSON file loads directly in Rust.
    let shared = tmp.path().join("shared-config");
    std::fs::write(&shared, r#"{ "srcDirs": ["from-shared"], "checker": false }"#).unwrap();
    std::fs::remove_file(&json_link).unwrap();
    std::os::unix::fs::symlink(&shared, &json_link).unwrap();

    let opts = try_load_config(&json_link).expect("valid JSON behind a .json symlink loads").expect("Some");
    assert_eq!(opts.src_dirs, vec![canonical_dir(&tmp).join("from-shared")]);
    assert!(!opts.checker);
}

#[test]
fn exclude_prefixes_flag_takes_a_comma_list_or_repeats() {
    use clap::Parser;

    let parse = |argv: &[&str]| {
        let argv = [&["caliper-docgen", "extract"][..], argv].concat();
        match crate::Cli::try_parse_from(argv).unwrap().command {
            crate::Command::Extract(args) => args.exclude_prefixes,
            _ => panic!("not extract"),
        }
    };
    assert_eq!(parse(&[]), Vec::<String>::new());
    assert_eq!(parse(&["--exclude-prefixes", "Internal,Private"]), ["Internal", "Private"]);
    assert_eq!(parse(&["--exclude-prefixes", "Internal", "--exclude-prefixes", "Private"]), ["Internal", "Private"]);
}

#[test]
fn no_config_flag_parses_globally_and_conflicts_with_config() {
    use clap::Parser;

    let before = crate::Cli::try_parse_from(["caliper-docgen", "--no-config", "extract"]).unwrap();
    assert!(before.no_config);
    assert_eq!(before.config, None);

    let after = crate::Cli::try_parse_from(["caliper-docgen", "check", "--no-config"]).unwrap();
    assert!(after.no_config);
    assert_eq!(after.config, None);

    let conflict =
        crate::Cli::try_parse_from(["caliper-docgen", "extract", "--no-config", "--config", "docgen.config.json"]);
    assert!(conflict.is_err(), "--no-config must conflict with --config");
}

#[test]
fn every_command_refuses_the_removed_dependency_flags_by_name() {
    use clap::Parser;

    for command in ["extract", "watch", "inspect", "check"] {
        for (flag, named) in
            [("--load-dependencies", "--load-dependencies"), ("--no-load-dependencies", "--no-load-dependencies")]
        {
            let mut argv = vec!["caliper-docgen", command];
            if command == "inspect" {
                argv.push("Button");
            }
            argv.push(flag);
            let cli = crate::Cli::try_parse_from(&argv).unwrap_or_else(|e| panic!("{command} {flag} parses: {e}"));
            let removed = match cli.command {
                crate::Command::Extract(args) => args.removed,
                crate::Command::Watch(args) => args.removed,
                crate::Command::Inspect(args) => args.removed,
                crate::Command::Check(args) => args.removed,
                _ => unreachable!("only the four commands above"),
            };
            let err = removed.refuse().expect_err("the flag was removed");
            assert_eq!(err.to_string(), format!("{named} was removed"), "{command} {flag}");
        }
    }
    let none = crate::RemovedDependencyFlags::default();
    assert!(none.refuse().is_ok(), "no removed flag, no error");
}
