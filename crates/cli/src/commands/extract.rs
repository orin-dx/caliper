use std::io::Write;

use miette::{IntoDiagnostic, Result, WrapErr};

use crate::config::{BuildOptionsArgs, ConfigSource, build_options};
use crate::output::{print_diagnostics, print_error_diagnostics, print_summary, write_atomic};

/// Returns the process exit code (0 = success, 2 = extraction reported an
/// error-severity diagnostic) rather than calling `std::process::exit`
/// directly — keeps the exit decision testable and lets `main()` be the only
/// place that actually terminates the process.
pub fn cmd_extract(args: crate::ExtractArgs, quiet: bool, config: ConfigSource<'_>) -> Result<i32> {
    use indicatif::{ProgressBar, ProgressStyle};

    let html_attributes = args.html_attributes.map(|m| match m {
        crate::HtmlAttributeModeArg::Curated => "curated",
        crate::HtmlAttributeModeArg::Full => "full",
        crate::HtmlAttributeModeArg::None => "none",
    });
    let options = build_options(BuildOptionsArgs {
        src: &args.src,
        cache_dir: args.cache_dir.as_deref(),
        no_cache: args.no_cache,
        html_attributes,
        config,
        extra_builtins: &args.extra_builtins,
        load_dependencies: args.load_dependencies,
        no_load_dependencies: args.no_load_dependencies,
        collapse_inherited_props: args.collapse_inherited_props.map(Into::into),
    })?;
    let mut options = options;
    if args.thin_fallback {
        options.thin_fallback = true;
        options.load_dependencies = false;
    }
    if args.no_checker {
        options.checker = false;
    }

    let pb = if !quiet && !args.json {
        let pb = ProgressBar::new_spinner();
        pb.set_style(ProgressStyle::default_spinner().template("{spinner:.cyan} {msg}").into_diagnostic()?);
        pb.set_message("Extracting...");
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        Some(pb)
    } else {
        None
    };

    let started_at = std::time::Instant::now();
    let timeout = std::time::Duration::from_millis(args.semantic_timeout_ms);
    let mut started = Prestarted::default();
    let mut output = match options.checker {
        // What the checker's run needs that the structural pass does not decide starts now, beside the pass.
        true => {
            let cache_dir = options.effective_cache_dir();
            // With an answer kept the checker is most likely not needed, and a program opened for nothing takes the
            // structural pass's cores; so only a run with none kept (or a run with the cache off) opens it early.
            let open_early =
                !(options.use_cache && cache_dir.join(caliper_docgen_semantic::KEPT_ANSWER_FILE).is_file());
            let setup = semantic_setup(&options);
            let (keep, early) = (options.use_cache, &mut started.early);
            caliper_docgen_core::pipeline::extract_with_early_roots(&options, |roots| {
                if let (true, Some((root, tsconfig))) = (open_early, setup) {
                    *early = caliper_docgen_semantic::start_early(root, tsconfig, timeout, &roots, keep);
                }
            })
        }
        false => caliper_docgen_core::pipeline::extract(&options),
    };
    if options.checker {
        use caliper_docgen_core::types::semantic::ResolverFacts;
        let resolver = match (args.no_structural_fallback, args.no_resolver_facts) {
            (true, _) => ResolverFacts::NoFallback,
            (false, true) => ResolverFacts::Off,
            (false, false) => ResolverFacts::Used,
        };
        apply_semantic_backend(&options, timeout, resolver, None, Pass::Extract(started), &mut output);
    }
    output.stats.duration_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);

    if let Some(pb) = pb {
        pb.finish_and_clear();
    }

    // --json ignores --out/--format — see ExtractArgs::json's doc comment.
    if args.json {
        let mut stdout = std::io::BufWriter::with_capacity(1 << 16, std::io::stdout().lock());
        caliper_docgen_core::pipeline::write_extraction_output_json(&output, &mut stdout).into_diagnostic()?;
        writeln!(stdout).and_then(|()| stdout.flush()).into_diagnostic()?;
    } else {
        if quiet {
            print_error_diagnostics(&output.diagnostics);
        } else {
            print_summary(&output, false);
            print_diagnostics(&output.diagnostics);
        }

        if matches!(args.format, crate::OutputFormat::Rdt) && args.out.is_none() {
            // The document is written as it is rendered, not built whole first.
            let mut stdout = std::io::BufWriter::with_capacity(1 << 16, std::io::stdout().lock());
            caliper_docgen_core::pipeline::rdt::write(&output, args.include_unexported, &mut stdout)
                .into_diagnostic()?;
            writeln!(stdout).and_then(|()| stdout.flush()).into_diagnostic()?;
        } else {
            let json = match args.format {
                crate::OutputFormat::Canonical => serde_json::to_string_pretty(&output).into_diagnostic()?,
                crate::OutputFormat::Rdt => serialize_rdt(&output, args.include_unexported).into_diagnostic()?,
                crate::OutputFormat::Toon => caliper_docgen_core::toon::render_output_toon(&output),
            };

            match args.out {
                Some(ref path) => write_atomic(path, &json).into_diagnostic().wrap_err(format!("Writing to {path}"))?,
                None => println!("{json}"),
            }
        }
    }

    // Must run regardless of --json — this is the one thing CI actually
    // depends on the exit code for.
    let exit_code = output.exit_code(false);
    // The process ends right after this, and freeing a large project's output one allocation at a time is slower
    // than letting the OS reclaim it.
    std::mem::forget(output);
    Ok(exit_code)
}

/// Which command asks the checker for the whole project.
enum Pass {
    /// `extract`: the process ends with the run, and the answer may be kept on disk for the next. Carries what the run
    /// started while the structural pass ran.
    Extract(Prestarted),
    /// `check` and `inspect`: the answer is not kept.
    Check,
}

/// What `extract` started while the structural pass ran.
#[derive(Default)]
struct Prestarted {
    /// The checker's program, opened over the root files the structural pass predicted.
    early: Option<caliper_docgen_semantic::EarlyStart>,
}

/// The project root the checker runs in and the tsconfig it reads, as the request will have them; `None` with no
/// project directory.
fn semantic_setup(
    options: &caliper_docgen_core::pipeline::PipelineOptions,
) -> Option<(camino::Utf8PathBuf, Option<camino::Utf8PathBuf>)> {
    let root = options
        .src_dirs
        .first()
        .and_then(|dir| caliper_docgen_core::canonical_path::canonicalize(dir).ok())
        .or_else(|| std::env::current_dir().ok().and_then(|dir| camino::Utf8PathBuf::from_path_buf(dir).ok()))?;
    let tsconfig = options
        .tsconfig_path
        .clone()
        .or_else(|| root.ancestors().map(|dir| dir.join("tsconfig.json")).find(|file| file.is_file()));
    Some((root, tsconfig))
}

/// Resolve the components the structural pass found with TypeScript's checker, all in one program, and merge the answer
/// over `output`; with `only`, just the component under that key. The run waits for the checker; one request (or its
/// start) that takes longer than `timeout`, like an unavailable checker, leaves `output` as it was, plus one
/// diagnostic. `pass` says which command asks ([`Pass`]): `extract`'s process ends with the run
/// ([`caliper_docgen_semantic::Teardown::OneShot`]), and with the cache on its answer is kept in the cache directory and
/// reused while the checker would read the disk as it did (`caliper_docgen_semantic::resolve_cached`).
fn apply_semantic_backend(
    options: &caliper_docgen_core::pipeline::PipelineOptions,
    timeout: std::time::Duration,
    resolver: caliper_docgen_core::types::semantic::ResolverFacts,
    only: Option<&str>,
    pass: Pass,
    output: &mut caliper_docgen_core::types::ExtractionOutput,
) {
    let Some((project_root, tsconfig)) = semantic_setup(options) else {
        let outcome = caliper_docgen_core::types::semantic::SemanticOutcome::unavailable("no project directory");
        // With the run's context, so that what the structural pass kept for the checker (`keeps_undecided`) is settled.
        let cx = caliper_docgen_core::types::options::CollapseContext::of(options);
        caliper_docgen_core::types::semantic::merge_semantic_in(
            output,
            outcome,
            caliper_docgen_core::types::semantic::ResolverFacts::Used,
            cx,
        );
        return;
    };
    let cx = caliper_docgen_core::types::options::CollapseContext::of(options);
    // The merge below is asked with the same `cx` over this `output`, so the props it leaves to a layer go unconverted.
    let mut targets = caliper_docgen_semantic::targets_collapsing(output, cx);
    if let Some(key) = only {
        targets.retain(|target| target.key == key);
    }
    resolver.ready(&mut targets);
    let mut request = caliper_docgen_semantic::SemanticRequest::new(project_root, targets);
    request.tsconfig = tsconfig;
    request.request_timeout = timeout;
    let (teardown, started) = match pass {
        Pass::Extract(started) => (caliper_docgen_semantic::Teardown::OneShot, Some(started)),
        Pass::Check => (caliper_docgen_semantic::Teardown::Session, None),
    };
    let request = request.with_teardown(teardown);
    let outcome = match started {
        Some(started) if options.use_cache => {
            caliper_docgen_semantic::resolve_cached_early(request, &options.effective_cache_dir(), started.early)
        }
        Some(started) => caliper_docgen_semantic::resolve_early(request, started.early),
        None => caliper_docgen_semantic::resolve(request),
    };
    caliper_docgen_core::types::semantic::merge_semantic_in(
        output,
        outcome,
        resolver,
        caliper_docgen_core::types::options::CollapseContext::of(options),
    );
}

/// What `check` and `inspect` run: unless `--no-checker` or the config turned it off, [`apply_semantic_backend`] at the
/// default timeout, with the resolver's facts, for `only` the component under that key when given.
pub(crate) fn apply_checker(
    options: &caliper_docgen_core::pipeline::PipelineOptions,
    no_checker: bool,
    only: Option<&str>,
    output: &mut caliper_docgen_core::types::ExtractionOutput,
) {
    if options.checker && !no_checker {
        let timeout = std::time::Duration::from_millis(crate::DEFAULT_SEMANTIC_TIMEOUT_MS);
        let resolver = caliper_docgen_core::types::semantic::ResolverFacts::Used;
        apply_semantic_backend(options, timeout, resolver, only, Pass::Check, output);
    }
}

/// `--format rdt`: react-docgen-typescript's shape, shared with the NAPI binding. Like react-docgen-typescript, only
/// exported components unless asked.
pub fn serialize_rdt(
    output: &caliper_docgen_core::types::ExtractionOutput,
    include_unexported: bool,
) -> serde_json::Result<String> {
    caliper_docgen_core::pipeline::rdt::serialize(output, include_unexported)
}

#[cfg(test)]
mod tests;
