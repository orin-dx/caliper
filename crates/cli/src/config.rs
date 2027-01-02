use caliper_docgen_core::pipeline::{CollapseInheritedProps, HtmlAttributeMode, PipelineOptions};
use miette::{IntoDiagnostic, Result, WrapErr};
use serde::Deserialize;

/// The JSON-facing shape of `docgen.config.ts`'s default export and `docgen.config.json`.
///
/// `deny_unknown_fields` means a config naming an option this tool does not have (or a typo'd key) gets a clear error
/// naming the field, not a silently-ignored setting.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DocgenConfigSchema {
    src_dirs: Option<Vec<String>>,
    exclude_patterns: Option<Vec<String>>,
    exclude_prefixes: Option<Vec<String>>,
    html_attributes: Option<String>,
    tsconfig_path: Option<String>,
    cache_dir: Option<String>,
    cache: Option<bool>,
    extra_builtins: Option<Vec<String>>,
    collapse_inherited_props: Option<String>,
    checker: Option<bool>,
}

/// The keys `DocgenConfigSchema` accepts, for the error help; a test holds this list to the struct's own field list.
const CONFIG_KEYS: [&str; 10] = [
    "srcDirs",
    "excludePatterns",
    "excludePrefixes",
    "htmlAttributes",
    "tsconfigPath",
    "cacheDir",
    "cache",
    "extraBuiltins",
    "collapseInheritedProps",
    "checker",
];

impl DocgenConfigSchema {
    /// `Err` names the bad `htmlAttributes` value — a typo must not silently fall back to a default
    /// (non-negotiable #6: never fail silently).
    fn into_pipeline_options(self) -> Result<PipelineOptions, String> {
        let mut opts = PipelineOptions::default();
        if let Some(dirs) = self.src_dirs {
            opts.src_dirs = dirs.into_iter().map(Into::into).collect();
        }
        if let Some(patterns) = self.exclude_patterns {
            opts.exclude_patterns = patterns;
        }
        if let Some(prefixes) = self.exclude_prefixes {
            opts.exclude_prefixes = prefixes;
        }
        if let Some(mode) = self.html_attributes.as_deref() {
            opts.html_attributes = HtmlAttributeMode::parse(mode)
                .map_err(|bad| format!("htmlAttributes is '{bad}', expected \"curated\", \"full\" or \"none\""))?;
        }
        if let Some(path) = self.tsconfig_path {
            opts.tsconfig_path = Some(path.into());
        }
        if let Some(dir) = self.cache_dir {
            opts.cache_dir = Some(dir.into());
        }
        if let Some(cache) = self.cache {
            opts.use_cache = cache;
        }
        if let Some(names) = self.extra_builtins {
            opts.extra_builtins = names.into_iter().map(Into::into).collect();
        }
        if let Some(mode) = self.collapse_inherited_props.as_deref() {
            opts.collapse_inherited_props = CollapseInheritedProps::parse(mode).map_err(|bad| {
                format!("collapseInheritedProps is '{bad}', expected \"dependencies\", \"all\" or \"none\"")
            })?;
        }
        if let Some(on) = self.checker {
            opts.checker = on;
        }
        Ok(opts)
    }
}

/// The `--config` path names no file.
#[derive(Debug, miette::Diagnostic)]
#[diagnostic(help(
    "Check the path passed to --config, or drop the flag to look for docgen.config.ts or docgen.config.json upward from here."
))]
pub struct ConfigNotFound {
    pub path: std::path::PathBuf,
}

impl std::fmt::Display for ConfigNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "config file {} does not exist", self.path.display())
    }
}

impl std::error::Error for ConfigNotFound {}

/// How configuration is loaded for a CLI invocation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfigSource<'a> {
    /// Auto-discover `docgen.config.ts` or `docgen.config.json` walking upward from the working directory.
    #[default]
    Auto,
    /// Load the explicit config file passed to `--config`.
    Path(&'a str),
    /// Skip config discovery and loading (`--no-config`).
    Disabled,
}

/// Directory markers that bound upward config discovery so traversal never climbs past a repository or workspace root.
const BOUNDARY_MARKERS: [&str; 4] = [".git", "pnpm-workspace.yaml", "turbo.json", ".moon/workspace.yml"];

/// Find and load a config file walking up from `start_dir` to the nearest repository or workspace root.
///
/// Checks `docgen.config.ts` before `docgen.config.json` in each directory so a TypeScript config takes precedence when
/// both exist side by side. Stops after checking a directory that contains `.git` (file or directory) or a workspace
/// root marker. Returns `Ok(None)` when no config file is found — callers fall back to [`PipelineOptions::default`].
/// Returns `Err` when a config file IS found but can't be honored; see [`try_load_config`].
pub fn load_config_file(start_dir: &std::path::Path) -> Result<Option<PipelineOptions>> {
    let mut dir = start_dir;
    loop {
        for name in ["docgen.config.ts", "docgen.config.json"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return try_load_config(&candidate);
            }
        }
        // Stop at repository (.git file or directory) and workspace root signals.
        if BOUNDARY_MARKERS.iter().any(|signal| dir.join(signal).symlink_metadata().is_ok()) {
            return Ok(None);
        }
        let Some(parent) = dir.parent() else { return Ok(None) };
        dir = parent;
    }
}

fn strip_matching_quotes(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(value)
}

fn is_tsx_esm_specifier(value: &str) -> bool {
    matches!(strip_matching_quotes(value), "tsx" | "tsx/esm")
}

fn has_tsx_esm_import(options: &str) -> bool {
    let mut tokens = options.split_whitespace();
    while let Some(token) = tokens.next() {
        let unquoted = strip_matching_quotes(token);
        if let Some(value) = unquoted.strip_prefix("--import=") {
            if is_tsx_esm_specifier(value) {
                return true;
            }
        } else if unquoted == "--import"
            && let Some(next) = tokens.next()
            && is_tsx_esm_specifier(next)
        {
            return true;
        }
    }
    false
}

/// Builds the `NODE_OPTIONS` value for the config subprocess, preserving any flags the caller already set.
fn node_options_with_tsx(existing: Option<&str>) -> String {
    const TSX_IMPORT: &str = "--import=tsx/esm";
    match existing.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prev) if has_tsx_esm_import(prev) => prev.to_owned(),
        Some(prev) => format!("{prev} {TSX_IMPORT}"),
        None => TSX_IMPORT.to_owned(),
    }
}

fn is_json_config(path: &std::path::Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

/// The help for a config that still sets `loadDependencies`, which was removed with dependency loading (ADR 0029).
pub(crate) const REMOVED_LOAD_DEPENDENCIES: &str = "loadDependencies was removed: caliper no longer loads dependency \
    declarations itself, and the built-in TypeScript checker reads the types your props take from packages. Delete \
    the key.";

fn parse_config_bytes(path: &std::path::Path, bytes: &[u8]) -> Result<PipelineOptions> {
    let label = path.file_name().and_then(|name| name.to_str()).unwrap_or("docgen.config");
    let schema: DocgenConfigSchema = serde_json::from_slice(bytes).map_err(|e| {
        let help = match e.to_string().contains("unknown field `loadDependencies`") {
            true => REMOVED_LOAD_DEPENDENCIES.to_owned(),
            false => format!("Check {label}'s fields against the supported schema ({}).", CONFIG_KEYS.join(", ")),
        };
        miette::miette!(help = help, "{label} at {} doesn't match the expected shape: {}", path.display(), e,)
    })?;

    let names_src_dirs = schema.src_dirs.is_some();
    let mut opts =
        schema.into_pipeline_options().map_err(|e| miette::miette!("{label} at {}: {}", path.display(), e))?;
    // A path the config names is relative to the config, not to wherever the CLI runs from.
    if let Some(dir) = path.parent().and_then(camino::Utf8Path::from_path) {
        for src_dir in opts.src_dirs.iter_mut().filter(|src_dir| names_src_dirs && src_dir.is_relative()) {
            *src_dir = dir.join(&*src_dir);
        }
        if let Some(tsconfig) = opts.tsconfig_path.as_mut().filter(|tsconfig| tsconfig.is_relative()) {
            *tsconfig = dir.join(&*tsconfig);
        }
        if let Some(cache_dir) = opts.cache_dir.as_mut().filter(|cache_dir| cache_dir.is_relative()) {
            *cache_dir = dir.join(&*cache_dir);
        }
    }
    Ok(opts)
}

/// Load a `docgen.config.json` (parsed directly in Rust without Node) or evaluate a `docgen.config.ts` via Node+tsx and
/// map its fields onto [`PipelineOptions`].
///
/// A config file that fails to read/evaluate, or doesn't match [`DocgenConfigSchema`] (a typo'd key, wrong value type,
/// or a field this module doesn't support yet), is a hard error rather than silently falling back to defaults —
/// AGENTS.md non-negotiable #6: never fail silently.
pub fn try_load_config(path: &std::path::Path) -> Result<Option<PipelineOptions>> {
    use std::io::Write;

    // Canonicalize before passing to node — command.current_dir(dir) below changes the working directory to the
    // config's parent, and a *relative* __DOCGEN_CONFIG_PATH would then resolve against that new cwd instead of the
    // cwd this path was originally relative to. A path that does not exist is reported first, naming the path the user
    // actually typed.
    if !path.exists() {
        return Err(ConfigNotFound { path: path.to_path_buf() }.into());
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    // Check both the original path and its canonical target so a `docgen.config.json` symlink pointing to a non-`.json`
    // file (e.g. `.mjs` or extensionless) is still parsed as JSON in Rust and never executed by Node.
    let is_json = is_json_config(path) || is_json_config(&canonical);
    let path = &canonical;

    if is_json {
        let bytes = std::fs::read(path)
            .into_diagnostic()
            .wrap_err_with(|| format!("Failed to read config file {}", path.display()))?;
        return parse_config_bytes(path, &bytes).map(Some);
    }

    // Pass the config path via environment variable to avoid any path content being interpreted as JavaScript (command
    // injection via crafted filenames).
    //
    // The config is the default export, or the module itself without one. A function is called and a promise awaited,
    // so `export default defineConfig(() => ...)` and `export default fetchConfig()` work. In a package without
    // `"type": "module"` tsx compiles the file to CommonJS, and importing that wraps the exports in a `default` of
    // their own, which `__esModule` marks for unwrapping.
    let script = "import { pathToFileURL } from 'node:url';\
        const p = process.env.__DOCGEN_CONFIG_PATH;\
        const m = await import(pathToFileURL(p).href);\
        let config = m.default ?? m;\
        if (config && typeof config === 'object' && config.__esModule && 'default' in config) config = config.default;\
        if (typeof config === 'function') config = config();\
        config = await config;\
        if (config === null || typeof config !== 'object' || Array.isArray(config)) {\
          const kind = config === null ? 'null' : Array.isArray(config) ? 'an array' : config === undefined ? 'undefined' : 'a ' + typeof config;\
          console.error('docgen.config.ts must export a config object (or a function or promise resolving to one), but its default export is ' + kind);\
          process.exit(1);\
        }\
        process.stdout.write(JSON.stringify(config));";

    let node_options = node_options_with_tsx(std::env::var("NODE_OPTIONS").ok().as_deref());
    let mut command = std::process::Command::new("node");
    command
        .args(["--input-type=module"])
        .env("NODE_OPTIONS", node_options)
        .env("__DOCGEN_CONFIG_PATH", path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // Resolve `tsx` (and anything the config file itself imports) relative to the config file's own directory, not
    // wherever the CLI happened to be invoked from — matters for `--config ../other-project/docgen.config.ts` pointing
    // outside the current project, and for a project whose `tsx` devDependency isn't hoisted to whatever the caller's
    // own cwd happens to be.
    if let Some(dir) = path.parent() {
        command.current_dir(dir);
    }
    let mut child = command
        .spawn()
        .into_diagnostic()
        .wrap_err("Failed to spawn node to evaluate docgen.config.ts — is node installed and on PATH?")?;

    // drop(stdin) below signals EOF so node's read finishes.
    let mut stdin =
        child.stdin.take().ok_or_else(|| miette::miette!("failed to open stdin for the node subprocess"))?;
    stdin.write_all(script.as_bytes()).into_diagnostic()?;
    drop(stdin);

    let output = child.wait_with_output().into_diagnostic()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(miette::miette!(
            help = "Check docgen.config.ts for syntax errors, or remove it to use defaults.",
            "docgen.config.ts at {} failed to evaluate ({}):\n{}",
            path.display(),
            output.status,
            stderr.trim(),
        ));
    }

    parse_config_bytes(path, &output.stdout).map(Some)
}

/// CLI-flag overrides for [`build_options`], bundled to stay under this crate's
/// `too-many-arguments-threshold` of 6 (see `.clippy.toml`).
pub struct BuildOptionsArgs<'a> {
    pub src: &'a [String],
    pub cache_dir: Option<&'a str>,
    /// `--no-cache`: turns the on-disk caches off over the config; absent leaves the config's choice.
    pub no_cache: bool,
    pub html_attributes: Option<&'a str>,
    pub config: ConfigSource<'a>,
    pub extra_builtins: &'a [String],
    /// `--exclude-prefixes`; absent leaves the config's choice.
    pub exclude_prefixes: &'a [String],
    /// `--collapse-inherited-props`; absent leaves the config's choice.
    pub collapse_inherited_props: Option<CollapseInheritedProps>,
}

pub fn build_options(args: BuildOptionsArgs) -> Result<PipelineOptions> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let config_override = match args.config {
        ConfigSource::Path(p) => try_load_config(std::path::Path::new(p))?,
        ConfigSource::Auto => load_config_file(&cwd)?,
        ConfigSource::Disabled => None,
    };

    let mut opts = config_override.unwrap_or_default();

    if !args.src.is_empty() {
        opts.src_dirs = args.src.iter().map(|s| s.into()).collect();
    }
    if let Some(dir) = args.cache_dir {
        opts.cache_dir = Some(dir.into());
    }
    if args.no_cache {
        opts.use_cache = false;
    }
    if let Some(mode) = args.html_attributes {
        opts.html_attributes = HtmlAttributeMode::parse(mode).map_err(|bad| {
            miette::miette!(
                help = "Expected \"curated\", \"full\" or \"none\".",
                "--html-attributes is '{}', which isn't a recognized value",
                bad
            )
        })?;
    }
    if !args.extra_builtins.is_empty() {
        opts.extra_builtins = args.extra_builtins.iter().map(Into::into).collect();
    }
    if !args.exclude_prefixes.is_empty() {
        opts.exclude_prefixes = args.exclude_prefixes.to_vec();
    }
    if let Some(mode) = args.collapse_inherited_props {
        opts.collapse_inherited_props = mode;
    }

    Ok(opts)
}

#[cfg(test)]
mod tests;
