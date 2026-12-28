use miette::Result;

use crate::commands::extract::apply_checker;
use crate::config::{BuildOptionsArgs, ConfigSource, build_options};
use crate::output::{print_component, print_error_diagnostics};

pub fn cmd_inspect(args: crate::InspectArgs, config: ConfigSource<'_>) -> Result<i32> {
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
    let mut output = caliper_docgen_core::pipeline::extract(&options);
    apply_checker(&options, args.no_checker, Some(&args.component), &mut output);

    let component = output.components.get(&args.component).ok_or_else(|| {
        miette::miette!(
            "Component '{}' not found.\nAvailable: {}",
            args.component,
            output.components.keys().cloned().collect::<Vec<_>>().join(", ")
        )
    })?;

    print_component(component);
    let exit_code = output.exit_code(false);
    if exit_code != 0 {
        print_error_diagnostics(&output.diagnostics);
    }
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_surfaces_error_exit_code_from_diagnostics_elsewhere_in_the_tree() {
        let manifest_dir = camino::Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
        let tmp = tempfile::TempDir::new_in(manifest_dir).unwrap();
        std::fs::write(
            tmp.path().join("Comp.tsx"),
            r#"
export interface CompProps { label: string; }
export function Comp(props: CompProps) { return null; }
"#,
        )
        .unwrap();
        // Deliberately malformed, same fixture shape as
        // extractor::tests::test_parse_error_surfaced_as_diagnostic — unclosed
        // interface body triggers a ParseError diagnostic (Error severity).
        std::fs::write(
            tmp.path().join("Bad.tsx"),
            r#"
export interface BrokenProps {
    label: string;
"#,
        )
        .unwrap();

        let dir = camino::Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
        let args = crate::InspectArgs {
            component: "Comp".into(),
            src: vec![dir.to_string()],
            load_dependencies: false,
            no_load_dependencies: false,
            collapse_inherited_props: None,
            no_checker: true,
        };
        let code = cmd_inspect(args, ConfigSource::Auto).expect("cmd_inspect should find Comp and not error");
        assert_eq!(
            code, 2,
            "expected exit code 2: Bad.tsx has a parse error even though the inspected component is fine"
        );
    }

    // ── SPEC-CLI-001a AC-011: inspect COMPONENT where COMPONENT is present
    // and nothing in the scanned tree has an Error-severity diagnostic
    // returns exit code 0.

    #[test]
    fn clean_run_returns_exit_code_zero() {
        let manifest_dir = camino::Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
        let tmp = tempfile::TempDir::new_in(manifest_dir).unwrap();
        std::fs::write(
            tmp.path().join("Comp.tsx"),
            "export interface CompProps { label: string; }\nexport function Comp(props: CompProps) { return null; }\n",
        )
        .unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
        let args = crate::InspectArgs {
            component: "Comp".into(),
            src: vec![dir.to_string()],
            load_dependencies: false,
            no_load_dependencies: false,
            collapse_inherited_props: None,
            no_checker: true,
        };
        let code = cmd_inspect(args, ConfigSource::Auto).expect("cmd_inspect should find Comp and not error");
        assert_eq!(code, 0, "expected exit code 0 for a clean run");
    }

    // ── SPEC-CLI-001a AC-013: inspect COMPONENT where COMPONENT is not among
    // the extracted components' names returns Err (mapped to exit code 1 by
    // main()'s shared Err-propagation path — see AC-017/AC-018), naming the
    // requested component and listing the available ones.

    #[test]
    fn missing_component_errors_naming_the_request_and_available_components() {
        let manifest_dir = camino::Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
        let tmp = tempfile::TempDir::new_in(manifest_dir).unwrap();
        std::fs::write(
            tmp.path().join("Comp.tsx"),
            "export interface CompProps { label: string; }\nexport function Comp(props: CompProps) { return null; }\n",
        )
        .unwrap();
        let dir = camino::Utf8PathBuf::from_path_buf(tmp.path().to_owned()).unwrap();
        let args = crate::InspectArgs {
            component: "NoSuchComponent".into(),
            src: vec![dir.to_string()],
            load_dependencies: false,
            no_load_dependencies: false,
            collapse_inherited_props: None,
            no_checker: true,
        };
        let err =
            cmd_inspect(args, ConfigSource::Auto).expect_err("expected an Err for a component that doesn't exist");
        let message = format!("{err:?}");
        assert!(
            message.contains("NoSuchComponent"),
            "expected the error to name the requested component, got {message}"
        );
        assert!(message.contains("Comp"), "expected the error to list the available components, got {message}");
    }
}
