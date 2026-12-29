//! Hostile source reaches `parse_file` as a refusal with a diagnostic, never as a stack overflow, which aborts the
//! process and cannot be caught.
//!
//! Each shape runs in a child process on a 2 MiB thread, the stack a rayon worker gets, so an overflow fails the one
//! test and not the whole run.

use std::process::Command;

use camino::Utf8Path;
use rstest::rstest;

use super::{MAX_SOURCE_NESTING_DEPTH, max_nesting_depth, parse_file};
use crate::types::DiagnosticCode;

const CHILD_STACK: usize = 2 * 1024 * 1024;

/// The source of a shape at depth `n`.
fn shape(name: &str, n: usize) -> String {
    match name {
        "generics" => format!("type T = {}string{};", "A<".repeat(n), ">".repeat(n)),
        "ternary" => format!("const x = {}0{};", "a ? ".repeat(n), " : 0".repeat(n)),
        "ternary_chain" => format!("const x = {}0;", "a ? 1 : ".repeat(n)),
        "conditional_type" => format!("type T = {}never;", "A extends B ? 1 : ".repeat(n)),
        "template" => format!("const x = {}0{};", "`${".repeat(n), "}`".repeat(n)),
        "unary" => format!("const x = {}y;", "!".repeat(n)),
        "spaced_unary" => format!("const x = {}y;", "- ".repeat(n)),
        "keyword_unary" => format!("type T = {}X;", "keyof ".repeat(n)),
        "postfix" => format!("const x = y{};", "!".repeat(n)),
        "parens" => format!("const x = {}0{};", "(".repeat(n), ")".repeat(n)),
        "member" => format!("const x = a{};", ".b".repeat(n)),
        "call" => format!("const x = a{};", "()".repeat(n)),
        "binary" => format!("const x = {}1;", "1 + ".repeat(n)),
        "as_chain" => format!("const x = a{};", " as T".repeat(n)),
        "arrow" => format!("const x = {}1;", "a => ".repeat(n)),
        "fn_type" => format!("type T = {}void;", "() => ".repeat(n)),
        "assign" => format!("let x; x = {}1;", "x = ".repeat(n)),
        "array_type" => format!("type T = string{};", "[]".repeat(n)),
        "optional_chain" => format!("const x = a{};", "?.b".repeat(n)),
        "new" => format!("const x = {}Y;", "new ".repeat(n)),
        "jsx" => format!("const x = {}x{};", "<a>".repeat(n), "</a>".repeat(n)),
        "object" => format!("const x = {}1{};", "{a: ".repeat(n), "}".repeat(n)),
        other => panic!("unknown shape {other}"),
    }
}

/// The child half of [`outcome`]: parses the shape named by the environment on a small stack and prints the codes of
/// the diagnostics. A plain test run, with no shape named, does nothing.
#[test]
fn child() {
    let (Ok(name), Ok(n)) = (std::env::var("CALIPER_SHAPE"), std::env::var("CALIPER_DEPTH")) else { return };
    let source = shape(&name, n.parse().unwrap());
    let codes = std::thread::Builder::new()
        .stack_size(CHILD_STACK)
        .spawn(move || {
            let data = parse_file(Utf8Path::new("/hostile/Deep.tsx"), &source);
            data.diagnostics.iter().map(|d| d.code.clone()).collect::<Vec<_>>()
        })
        .unwrap()
        .join()
        .unwrap();
    println!("CODES {codes:?}");
}

/// The diagnostic codes `parse_file` reports for the shape at depth `n`, or how the child died.
fn outcome(name: &str, n: usize) -> Result<String, String> {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["extractor::guard_tests::child", "--exact", "--nocapture", "--test-threads=1"])
        .env("CALIPER_SHAPE", name)
        .env("CALIPER_DEPTH", n.to_string())
        .output()
        .unwrap();
    if !output.status.success() {
        return Err(format!("the parse of {name} at depth {n} died: {:?}", output.status));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.split_once("CODES "))
        .map(|(_, codes)| codes.to_owned())
        .ok_or_else(|| stdout.into_owned())
}

/// Depths far past what the parser survives on 2 MiB in a debug or a release build, and well under the size of a
/// real file.
#[rstest]
#[case("generics", 3000)]
#[case("ternary", 8000)]
#[case("ternary_chain", 8000)]
#[case("conditional_type", 40_000)]
#[case("template", 3000)]
#[case("unary", 40_000)]
#[case("spaced_unary", 40_000)]
#[case("keyword_unary", 40_000)]
#[case("postfix", 40_000)]
#[case("parens", 3000)]
fn a_hostile_nesting_is_refused_with_a_diagnostic_not_a_crash(#[case] name: &str, #[case] depth: usize) {
    assert_eq!(outcome(name, depth), Ok("[ExcessiveNesting]".to_owned()));
}

/// Shapes with no bracket, angle, conditional or unary nesting for the count to see: a file of a few hundred KB, far
/// under the size cap, whose parse or visit recurses once per link.
#[rstest]
#[case("member", 200_000)]
#[case("call", 200_000)]
#[case("binary", 200_000)]
#[case("as_chain", 200_000)]
#[case("arrow", 100_000)]
#[case("fn_type", 100_000)]
#[case("assign", 100_000)]
#[case("array_type", 200_000)]
#[case("optional_chain", 200_000)]
#[case("new", 100_000)]
#[case("jsx", 100_000)]
fn a_deep_chain_the_count_cannot_see_parses_without_a_crash(#[case] name: &str, #[case] depth: usize) {
    let codes = outcome(name, depth).unwrap();
    assert!(!codes.contains("ExcessiveNesting"), "{name} was refused: {codes}");
}

/// Well inside the limit, each shape parses on the same stack in a debug build, which uses the most of it.
#[rstest]
#[case("generics")]
#[case("ternary")]
#[case("ternary_chain")]
#[case("conditional_type")]
#[case("template")]
#[case("unary")]
#[case("postfix")]
#[case("parens")]
fn nesting_inside_the_limit_parses_on_a_small_stack(#[case] name: &str) {
    let codes = outcome(name, MAX_SOURCE_NESTING_DEPTH / 2 * 3 / 4).unwrap();
    assert!(!codes.contains("ExcessiveNesting"), "{name} was refused: {codes}");
}

#[test]
fn the_count_follows_each_shape_by_the_levels_the_parser_recurses() {
    assert_eq!(max_nesting_depth(""), 0);
    assert_eq!(max_nesting_depth(&shape("parens", 40)), 40);
    assert_eq!(max_nesting_depth(&shape("generics", 40)), 40);
    assert_eq!(max_nesting_depth(&shape("ternary", 40)), 40);
    assert_eq!(max_nesting_depth(&shape("ternary_chain", 40)), 40);
    assert_eq!(max_nesting_depth(&shape("conditional_type", 40)), 40);
    // A template's `${` is a brace inside a template literal: two levels.
    assert_eq!(max_nesting_depth(&shape("template", 40)), 80);
    assert_eq!(max_nesting_depth(&shape("unary", 40)), 40);
    assert_eq!(max_nesting_depth(&shape("spaced_unary", 40)), 40);
    assert_eq!(max_nesting_depth(&shape("keyword_unary", 40)), 40);
    assert_eq!(max_nesting_depth(&shape("postfix", 40)), 40);
    // Levels add up where they are inside one another, and a closer ends what its bracket held.
    assert_eq!(max_nesting_depth("f(A<{ a: b ? [c] : d }>); g(x < y);"), 5);
    assert_eq!(max_nesting_depth("f((a) => (b) => 1); const x = a ?? b?.c; type T = { a?: 1; b?(): 2 };"), 3);
    // Comments, strings and a template's text are not counted, its `${}` is, and a stray closer closes nothing.
    assert_eq!(max_nesting_depth("/* ((( */ // (((\nconst s = '(((' + \"[[[\" + `{{{ ${ f((x)) } ((`; ))) }}}"), 4);
    assert_eq!(max_nesting_depth("const s = `${`${`${a}`}`}`;"), 6);
    // An apostrophe in JSX text costs the rest of its line, and no more.
    assert_eq!(max_nesting_depth("<p>don't (((</p>\nf((x));"), 2);
}

/// Large files of ordinary code have no deep nesting by this count and are never refused.
#[test]
fn ordinary_code_is_never_refused() {
    let n = MAX_SOURCE_NESTING_DEPTH * 10;
    let sources = [
        // Optional members: every `?` is closed by its `:`.
        format!("interface Big {{\n{}}}", "  prop?: string;\n".repeat(n)),
        // Comparisons open an angle that no `>` closes; the statement end does.
        "const ok = a < b;\n".repeat(n),
        format!("function f() {{\n{}}}", "  if (a < b) { x = a < b ? 1 : 2; }\n".repeat(n)),
        "for (let i = 0; i < n; i++) {}\n".repeat(n),
        // Arrows close an angle they never opened.
        "const f = (a) => (b) => a >= b;\n".repeat(n),
        "const g = a ?? b ?. c ? d : e;\n".repeat(n),
        format!("const x = [\n{}];", "  a ? 1 : 2,\n".repeat(n)),
        format!("const x = {{\n{}}};", "  key: a ? 1 : 2,\n".repeat(n)),
        // A rule of dashes and a few nested generics, templates and conditionals.
        format!("// {}\ntype T = A<B<C<D<string>>>>;\nconst s = `a${{`b${{c}}`}}`;", "-".repeat(100)),
        format!("type T = {}never;", "A extends B ? 1 : ".repeat(100)),
        format!("export const Card = () => <div>{}</div>;", "<span>{a < b && <i />}</span>".repeat(n)),
    ];
    for source in &sources {
        let data = parse_file(Utf8Path::new("/ordinary/Big.tsx"), source);
        let refused = data.diagnostics.iter().any(|d| d.code == DiagnosticCode::ExcessiveNesting);
        assert!(!refused, "refused: {}", &source[..source.len().min(80)]);
    }
}

#[test]
fn attachments_that_meet_and_loop_list_every_path_in_source_order() {
    let source = "export function A(props: { a?: string }) { return <div />; }\n\
        function B(props: { a?: string }) { return <div />; }\n\
        function C(props: { a?: string }) { return <div />; }\n\
        function D(props: { a?: string }) { return <div />; }\n\
        A.left = B; A.right = C; B.x = D; C.y = D; D.back = A; D.self = D;";
    let data = parse_file(Utf8Path::new("/diamond/Small.tsx"), source);

    let paths: Vec<(&str, Vec<String>)> = data
        .component_mappings
        .iter()
        .map(|mapping| {
            let paths = mapping
                .exports
                .iter()
                .map(|path| {
                    [path.name.as_str()]
                        .into_iter()
                        .chain(path.members.iter().map(String::as_str))
                        .collect::<Vec<_>>()
                        .join(".")
                })
                .collect();
            (mapping.component_name.as_str(), paths)
        })
        .collect();

    assert_eq!(
        paths,
        [
            ("A", vec!["A".to_owned()]),
            ("B", vec!["A.left".to_owned()]),
            ("C", vec!["A.right".to_owned()]),
            ("D", vec!["A.left.x".to_owned(), "A.right.y".to_owned()]),
        ]
    );
    assert_eq!(data.diagnostics, []);
}

/// The densest chain of each kind at twice the size cap, which is what the parse stack is sized for. Release builds
/// only: a debug build's frames are several times larger, and the run commits gigabytes of stack.
#[test]
#[ignore = "release builds only; commits gigabytes of stack"]
fn every_chain_at_twice_the_size_cap_parses() {
    let shapes = [
        ("member", 2),
        ("call", 2),
        ("binary", 4),
        ("as_chain", 5),
        ("arrow", 5),
        ("fn_type", 6),
        ("assign", 4),
        ("array_type", 2),
        ("optional_chain", 3),
        ("new", 4),
        ("jsx", 7),
    ];
    for (name, bytes_per_link) in shapes {
        let links = 2 * crate::bounded_read::MAX_SOURCE_BYTES as usize / bytes_per_link;
        let codes = outcome(name, links).unwrap();
        assert!(!codes.contains("ExcessiveNesting"), "{name}: {codes}");
    }
}

/// Real files hold minified code in a string (a script for a page, an HTML snippet): thousands of `<` and `?` with no
/// `;` to end them. It is data, not nesting, and the file's components are still read.
#[test]
fn minified_code_in_a_string_or_a_template_is_not_nesting() {
    let minified = "function f(a,b){return a<b?a<1?2:3:b<4?5:6}var x=a<b?c<d?1:2:3 ".repeat(2000);
    for literal in
        [format!("\"{minified}\""), format!("'{minified}'"), format!("`{minified}`"), format!("`${{x}}{minified}`")]
    {
        let source = format!(
            "export const script = {literal};\nexport function Card(props: {{ title: string }}) {{ return <div>{{props.title}}</div>; }}"
        );
        assert_eq!(max_nesting_depth(&source), 2, "{}", &literal[..20]);

        let data = parse_file(Utf8Path::new("/scalar/httpApiScalar.tsx"), &source);
        assert_eq!(data.diagnostics, []);
        assert_eq!(data.component_mappings.iter().map(|m| m.component_name.as_str()).collect::<Vec<_>>(), ["Card"]);
    }
}
