use std::collections::BTreeMap;
use std::sync::Arc;

use super::*;
use crate::types::output::{ComponentEntry, ExtractionStats};
use crate::types::{DefaultValue, DetectionRule, PropParent};

fn structural(name: &str, description: &str, default: Option<&str>) -> Arc<ParsedProp> {
    Arc::new(ParsedProp::new(
        name.to_string(),
        PropType::Any,
        true,
        default.map(|value| DefaultValue { value: value.to_string(), computed: false }),
        description.to_string(),
        BTreeMap::new(),
        Some(PropParent { name: "Props".to_string(), file_name: "/src/Button.tsx".to_string() }),
        vec![],
    ))
}

fn output() -> ExtractionOutput {
    let props = BTreeMap::from([
        ("label".to_string(), structural("label", "Structural label.", None)),
        ("size".to_string(), structural("size", "", Some("\"sm\""))),
        ("gone".to_string(), structural("gone", "Not in the checker's answer.", None)),
    ]);
    let entry = |name: &str, props| ComponentEntry {
        relevance: None,
        display_name: name.to_string(),
        file_path: format!("/src/{name}.tsx").into(),
        description: String::new(),
        props,
        inheritance: vec![],
        notable_inherited: BTreeMap::new(),
        discriminant_prop: None,
        composes: vec![],
        tags: BTreeMap::new(),
        methods: vec![],
        detected_by: DetectionRule::FunctionDeclaration,
        exported: true,
        exports: vec![ComponentExport::named(name)],
    };
    ExtractionOutput {
        components: BTreeMap::from([
            ("Button".to_string(), entry("Button", props)),
            ("Card".to_string(), entry("Card", BTreeMap::new())),
        ]),
        enums: BTreeMap::new(),
        diagnostics: vec![],
        stats: ExtractionStats::default(),
    }
}

fn semantic_prop(name: &str, description: &str, required: bool) -> Arc<SemanticProp> {
    Arc::new(SemanticProp {
        name: name.to_string(),
        prop_type: PropType::String,
        required,
        description: description.to_string(),
        react_declared: false,
        tags: Default::default(),
        parent: None,
        declarations: Vec::new(),
    })
}

/// The checker's answer for `Button`, which proved every source its props name reached whole.
fn button(props: Vec<Arc<SemanticProp>>) -> SemanticComponent {
    let mut whole: Vec<PropParent> = Vec::new();
    for parent in props.iter().filter_map(|prop| prop.parent.clone()) {
        if !whole.contains(&parent) {
            whole.push(parent);
        }
    }
    SemanticComponent {
        key: "Button".to_string(),
        props,
        composes: Some(Vec::new()),
        whole,
        generated: Vec::new(),
        omits: Vec::new(),
        react: Default::default(),
    }
}

#[test]
fn the_checker_decides_which_props_exist_their_type_and_whether_they_are_required() {
    let mut out = output();
    let outcome = SemanticOutcome {
        components: vec![button(vec![semantic_prop("label", "", false), semantic_prop("extra", "From tsc.", true)])],
        ..Default::default()
    };

    merge_semantic(&mut out, outcome);

    let props = &out.components["Button"].props;
    assert_eq!(props.keys().map(String::as_str).collect::<Vec<_>>(), ["extra", "label"]);
    assert_eq!(props["label"].prop_type, PropType::String);
    assert!(!props["label"].required);
    assert!(props["extra"].required);
}

#[test]
fn a_description_is_the_checkers_else_the_structural_one_and_so_is_a_default_the_source_does_not_give() {
    let mut out = output();
    let outcome = SemanticOutcome {
        components: vec![button(vec![semantic_prop("label", "", true), semantic_prop("size", "Checker size.", true)])],
        ..Default::default()
    };

    merge_semantic(&mut out, outcome);

    let props = &out.components["Button"].props;
    assert_eq!(props["label"].description, "Structural label.");
    assert_eq!(props["size"].description, "Checker size.");
    assert_eq!(props["size"].default_value, Some(DefaultValue { value: "\"sm\"".to_string(), computed: false }));
    assert!(!props["size"].required, "a default value makes the prop optional");
}

fn declared(name: &str, parent: Option<&str>, tags: &[(&str, &str)]) -> Arc<SemanticProp> {
    let parent = parent.map(|parent| PropParent { name: parent.to_string(), file_name: "/src/Base.ts".to_string() });
    Arc::new(SemanticProp {
        tags: tags.iter().map(|(name, text)| (name.to_string(), text.to_string())).collect(),
        declarations: parent.iter().cloned().collect(),
        parent,
        ..(*semantic_prop(name, "", true)).clone()
    })
}

#[test]
fn parent_and_declarations_are_the_checkers_even_where_it_names_none() {
    let mut out = output();
    let outcome = SemanticOutcome {
        components: vec![button(vec![declared("label", Some("BaseProps"), &[]), declared("size", None, &[])])],
        ..Default::default()
    };

    merge_semantic(&mut out, outcome);

    let props = &out.components["Button"].props;
    let base = PropParent { name: "BaseProps".to_string(), file_name: "/src/Base.ts".to_string() };
    assert_eq!(props["label"].parent, Some(base.clone()));
    assert_eq!(props["label"].declarations, [base]);
    // The structural pass named `Props` for `size`; the checker found it in a type literal, which has no name.
    assert_eq!(props["size"].parent, None);
    assert_eq!(props["size"].declarations, []);
}

#[test]
fn tags_are_the_checkers_else_the_structural_ones() {
    let mut out = output();
    let tagged = |name: &str, tags: &[(&str, &str)]| {
        Arc::new(ParsedProp::new(
            name.to_string(),
            PropType::Any,
            true,
            None,
            String::new(),
            tags.iter().map(|(name, text)| (name.to_string(), text.to_string())).collect(),
            None,
            vec![],
        ))
    };
    let props = &mut out.components.get_mut("Button").unwrap().props;
    props.insert("label".to_string(), tagged("label", &[("since", "1.0")]));
    props.insert("size".to_string(), tagged("size", &[("since", "1.0")]));
    let outcome = SemanticOutcome {
        components: vec![button(vec![
            declared("label", None, &[("deprecated", "use tone")]),
            declared("size", None, &[]),
        ])],
        ..Default::default()
    };

    merge_semantic(&mut out, outcome);

    let props = &out.components["Button"].props;
    let tags = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs.iter().map(|(name, text)| (name.to_string(), text.to_string())).collect()
    };
    assert_eq!(props["label"].tags, tags(&[("deprecated", "use tone")]));
    assert_eq!(props["size"].tags, tags(&[("since", "1.0")]));
}

#[test]
fn composes_is_the_checkers_in_the_whole_project_merge_and_in_a_session_merge() {
    let mut out = output();
    out.components.get_mut("Button").unwrap().composes = vec!["AriaLabelingProps".to_string()];
    let mut answered = button(vec![semantic_prop("label", "", true)]);
    answered.composes = Some(vec!["RefAttributes".to_string()]);

    merge_semantic(&mut out, SemanticOutcome { components: vec![answered.clone()], ..Default::default() });
    assert_eq!(out.components["Button"].composes, ["RefAttributes"]);

    let mut session = output();
    let entry = session.components.get_mut("Button").unwrap();
    entry.composes = vec!["AriaLabelingProps".to_string()];
    merge_semantic_props(entry, answered.props.iter(), answered.composes.as_deref(), &mut FxHashMap::default());
    assert_eq!(entry.composes, ["RefAttributes"]);
}

#[test]
fn composes_the_checker_could_not_decide_keeps_the_structural_one_and_a_decided_empty_one_replaces_it() {
    let structural = vec!["AriaLabelingProps".to_string()];
    for (checker, expected) in [(None, structural.clone()), (Some(Vec::new()), Vec::new())] {
        let mut answered = button(vec![semantic_prop("label", "", true)]);
        answered.composes = checker;

        let mut out = output();
        out.components.get_mut("Button").unwrap().composes = structural.clone();
        merge_semantic(&mut out, SemanticOutcome { components: vec![answered.clone()], ..Default::default() });
        assert_eq!(out.components["Button"].composes, expected, "whole-project merge of {:?}", answered.composes);

        let mut session = output();
        let entry = session.components.get_mut("Button").unwrap();
        entry.composes = structural.clone();
        merge_semantic_props(entry, answered.props.iter(), answered.composes.as_deref(), &mut FxHashMap::default());
        assert_eq!(entry.composes, expected, "session merge of {:?}", answered.composes);
    }
}

fn typed(name: &str, prop_type: PropType) -> Arc<SemanticProp> {
    Arc::new(SemanticProp {
        name: name.to_string(),
        prop_type,
        required: false,
        description: String::new(),
        react_declared: false,
        tags: Default::default(),
        parent: None,
        declarations: Vec::new(),
    })
}

#[test]
fn a_prop_the_checker_could_not_read_keeps_its_structural_type_and_says_why() {
    let mut out = output();
    let unresolved = unresolved_type("Missing");
    let outcome = SemanticOutcome {
        components: vec![button(vec![typed("label", unresolved), typed("size", PropType::String)])],
        ..Default::default()
    };

    merge_semantic(&mut out, outcome);

    let props = &out.components["Button"].props;
    // `label` is `any` structurally, read in full: the checker's placeholder does not replace it, and it is marked.
    assert_eq!(props["label"].prop_type, PropType::Any);
    assert_eq!(props["label"].degraded_by, ["unresolvableImport"]);
    assert!(!props["label"].required, "optionality is still the checker's");
    assert_eq!(props["size"].prop_type, PropType::String);
    assert!(props["size"].degraded_by.is_empty());
    let unread: Vec<_> = out.diagnostics.iter().filter(|d| d.message.contains("could not read")).collect();
    assert_eq!(unread.len(), 1, "{:?}", out.diagnostics);
    assert!(unread[0].message.starts_with("1 prop(s) of 1 component(s)"), "{}", unread[0].message);
    assert_eq!(unread[0].affects, ["Button"]);
}

#[test]
fn with_no_fallback_an_unread_type_stays_the_checkers_opaque_one_and_an_unanswered_component_is_opaque() {
    let mut out = output();
    out.components.get_mut("Card").unwrap().props.insert("tone".to_string(), structural("tone", "Card tone.", None));
    let unresolved = unresolved_type("Missing");
    let outcome = SemanticOutcome {
        components: vec![button(vec![typed("label", unresolved.clone()), typed("size", PropType::String)])],
        ..Default::default()
    };

    merge_semantic_with(&mut out, outcome, ResolverFacts::NoFallback);

    let props = &out.components["Button"].props;
    assert_eq!(props["label"].prop_type, unresolved, "the checker's placeholder, not the structural `any`");
    assert_eq!(props["label"].degraded_by, ["unresolvableImport"]);
    assert_eq!(props["label"].description, "", "no structural description");
    assert_eq!(props["size"].default_value, None, "no structural default");
    let tone = &out.components["Card"].props["tone"];
    assert_eq!(tone.prop_type, degraded_type("unknown", OpaqueReason::UnsupportedExpression));
    assert_eq!((tone.description.as_str(), tone.required), ("", true));
    let messages: Vec<_> = out.diagnostics.iter().map(|d| (d.message.as_str(), d.affects.clone())).collect();
    assert!(
        messages.iter().any(|(m, a)| m.starts_with("1 prop(s) of 1 component(s) are opaque") && a == &["Button"]),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|(m, a)| m.contains("structural fallback is off: their props are opaque") && a == &["Card"]),
        "{messages:?}"
    );
}

#[test]
fn a_checker_type_that_is_only_cut_at_a_limit_or_where_both_are_opaque_is_the_checkers() {
    let mut out = output();
    let opaque = |raw: &str| degraded_type(raw, OpaqueReason::ConditionalType);
    out.components.get_mut("Button").unwrap().props.insert(
        "both".to_string(),
        Arc::new(ParsedProp::new(
            "both".to_string(),
            opaque("Structural<T>"),
            false,
            None,
            String::new(),
            BTreeMap::new(),
            None,
            vec![],
        )),
    );
    let cut = PropType::Union(vec![
        PropType::String,
        PropType::Truncated { text: "Wide".to_string(), limit: crate::types::TruncationLimit::Members { total: 900 } },
    ]);
    let outcome = SemanticOutcome {
        components: vec![button(vec![typed("label", cut.clone()), typed("both", opaque("Checker<T>"))])],
        ..Default::default()
    };

    merge_semantic(&mut out, outcome);

    let props = &out.components["Button"].props;
    assert_eq!(props["label"].prop_type, cut);
    assert_eq!(props["label"].degraded_by, ["truncated"]);
    assert_eq!(props["both"].prop_type, opaque("Checker<T>"));
    assert!(!out.diagnostics.iter().any(|d| d.message.contains("could not read")), "{:?}", out.diagnostics);
}

#[test]
fn a_session_merge_counts_the_props_that_kept_their_structural_type() {
    let mut out = output();
    let entry = out.components.get_mut("Button").unwrap();
    let answer = [typed("label", unresolved_type("Missing")), typed("size", PropType::String)];

    let merged = merge_semantic_props(entry, answer.iter(), Some(&[]), &mut FxHashMap::default());

    assert_eq!(merged, MergedProps { kept: 1, unread: 1, diagnostics: Vec::new() });
    assert_eq!(entry.props["label"].prop_type, PropType::Any);
    assert_eq!(entry.props["label"].degraded_by, ["unresolvableImport"]);
}

#[test]
fn a_component_the_checker_did_not_answer_for_keeps_its_structural_result() {
    let mut out = output();
    let before = out.components["Card"].clone();

    merge_semantic(&mut out, SemanticOutcome { components: vec![button(vec![])], ..Default::default() });

    assert_eq!(out.components["Card"], before);
}

#[test]
fn provenance_names_the_resolved_components_and_each_fallback_reason() {
    let mut out = output();
    let outcome = SemanticOutcome {
        components: vec![button(vec![])],
        fallbacks: vec![SemanticFallback {
            key: "Card".to_string(),
            reason: "not exported".to_string(),
            transient: false,
        }],
        diagnostics: vec![],
        unavailable: None,
    };

    merge_semantic(&mut out, outcome);

    let summary: Vec<_> =
        out.diagnostics.iter().map(|d| (d.severity.clone(), d.message.as_str(), d.affects.clone())).collect();
    assert_eq!(
        summary,
        [
            (DiagnosticSeverity::Info, "1 component(s) resolved by the TypeScript checker", vec!["Button".to_string()]),
            (
                DiagnosticSeverity::Info,
                "1 component(s) kept their structural result: not exported",
                vec!["Card".to_string()]
            ),
        ]
    );
}

/// A fallback the checker gave because it failed (transient) is a warning, which hosts count as degrading the answer;
/// the same reason as a verdict stays info. Storybook's `degradedBy` reads only warnings and errors.
#[test]
fn a_transient_fallback_is_a_warning_and_a_verdict_is_info() {
    let mut out = output();
    let fallback =
        |key: &str, transient| SemanticFallback { key: key.to_string(), reason: "why".to_string(), transient };
    let outcome = SemanticOutcome {
        components: vec![],
        fallbacks: vec![fallback("Button", true), fallback("Card", false)],
        diagnostics: vec![],
        unavailable: None,
    };

    merge_semantic(&mut out, outcome);

    let summary: Vec<_> = out.diagnostics.iter().map(|d| (d.severity.clone(), d.affects.clone())).collect();
    assert_eq!(
        summary,
        [
            (DiagnosticSeverity::Info, vec!["Card".to_string()]),
            (DiagnosticSeverity::Warning, vec!["Button".to_string()])
        ]
    );
}

#[test]
fn an_unavailable_backend_changes_nothing_but_adds_one_warning() {
    let mut out = output();
    let before = out.components.clone();

    merge_semantic(&mut out, SemanticOutcome::unavailable("no tsc"));

    assert_eq!(out.components, before);
    assert_eq!(out.diagnostics.len(), 1);
    assert_eq!(out.diagnostics[0].code, DiagnosticCode::SemanticBackend);
    assert_eq!(out.diagnostics[0].severity, DiagnosticSeverity::Warning);
}

#[test]
fn degrade_diagnostics_of_a_resolved_component_are_dropped() {
    let mut out = output();
    let mut stale = Diagnostic::new(DiagnosticSeverity::Warning, DiagnosticCode::OpaqueType, "opaque");
    stale.affects = vec!["Button".to_string()];
    let mut kept = Diagnostic::new(DiagnosticSeverity::Warning, DiagnosticCode::OpaqueType, "other");
    kept.affects = vec!["Card".to_string()];
    out.diagnostics = vec![stale, kept.clone()];

    merge_semantic(&mut out, SemanticOutcome { components: vec![button(vec![])], ..Default::default() });

    assert!(out.diagnostics.contains(&kept));
    assert!(!out.diagnostics.iter().any(|d| d.message == "opaque"));
}

fn affecting(severity: DiagnosticSeverity, code: DiagnosticCode, message: &str, affects: &[&str]) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(severity, code, message);
    diagnostic.affects = affects.iter().map(ToString::to_string).collect();
    diagnostic
}

#[test]
fn the_structural_cannot_find_the_component_warning_goes_once_the_checker_answers_the_component() {
    let mut out = output();
    out.diagnostics = vec![affecting(
        DiagnosticSeverity::Warning,
        DiagnosticCode::UnresolvableImport,
        "Cannot find the component 'Button' whose props are referenced from '/src/Button.tsx'",
        &["Button"],
    )];

    merge_semantic(&mut out, SemanticOutcome { components: vec![button(vec![])], ..Default::default() });

    let left: Vec<(&str, Vec<String>)> =
        out.diagnostics.iter().map(|d| (d.message.as_str(), d.affects.clone())).collect();
    assert_eq!(left, [("1 component(s) resolved by the TypeScript checker", vec!["Button".to_string()])]);
}

#[test]
fn a_superseded_diagnostic_shared_with_an_unanswered_component_stays_for_that_component_only() {
    let mut out = output();
    out.diagnostics = vec![affecting(
        DiagnosticSeverity::Warning,
        DiagnosticCode::UnresolvableImport,
        "Cannot resolve './theme' from '/src/theme.ts'",
        &["Button", "Card"],
    )];

    merge_semantic(&mut out, SemanticOutcome { components: vec![button(vec![])], ..Default::default() });

    let shared: Vec<&Diagnostic> =
        out.diagnostics.iter().filter(|d| d.code == DiagnosticCode::UnresolvableImport).collect();
    assert_eq!(shared.len(), 1, "{:?}", out.diagnostics);
    assert_eq!(shared[0].affects, ["Card"]);
}

#[test]
fn an_unresolvable_import_the_checker_cannot_resolve_either_keeps_its_warning_and_the_props_marker() {
    let mut out = output();
    let unresolved = affecting(
        DiagnosticSeverity::Warning,
        DiagnosticCode::UnresolvableImport,
        "Cannot resolve type 'Label' in '/src/Button.tsx'",
        &["Button"],
    );
    out.diagnostics = vec![unresolved.clone()];

    merge_semantic(
        &mut out,
        SemanticOutcome {
            components: vec![button(vec![typed("label", unresolved_type("Label"))])],
            ..Default::default()
        },
    );

    assert_eq!(out.components["Button"].props["label"].degraded_by, ["unresolvableImport"]);
    assert_eq!(out.diagnostics[0], unresolved, "{:?}", out.diagnostics);
}

#[test]
fn a_diagnostic_about_what_the_checker_does_not_replace_stays_on_an_answered_component() {
    let mut out = output();
    let kept = vec![
        affecting(DiagnosticSeverity::Warning, DiagnosticCode::JsDocDefaultMismatch, "default", &["Button"]),
        affecting(DiagnosticSeverity::Info, DiagnosticCode::MissingTypeLibrary, "no @types/react", &["Button"]),
        affecting(DiagnosticSeverity::Info, DiagnosticCode::DiscriminatedUnion, "discriminant", &["Button"]),
        affecting(DiagnosticSeverity::Warning, DiagnosticCode::OpaqueType, "a file's, no component's", &[]),
    ];
    out.diagnostics = kept.clone();

    merge_semantic(&mut out, SemanticOutcome { components: vec![button(vec![])], ..Default::default() });

    assert_eq!(out.diagnostics[..kept.len()], kept[..]);
}

#[test]
fn identical_props_are_shared_between_components_and_a_different_one_is_not() {
    let interner = PropInterner::default();
    let a = interner.share(SemanticProp {
        name: "x".into(),
        prop_type: PropType::String,
        required: true,
        description: String::new(),
        react_declared: false,
        tags: Default::default(),
        parent: None,
        declarations: Vec::new(),
    });
    let b = interner.share(SemanticProp {
        name: "x".into(),
        prop_type: PropType::String,
        required: true,
        description: String::new(),
        react_declared: false,
        tags: Default::default(),
        parent: None,
        declarations: Vec::new(),
    });
    let c = interner.share(SemanticProp {
        name: "x".into(),
        prop_type: PropType::Number,
        required: true,
        description: String::new(),
        react_declared: false,
        tags: Default::default(),
        parent: None,
        declarations: Vec::new(),
    });

    assert!(Arc::ptr_eq(&a, &b));
    assert!(!Arc::ptr_eq(&a, &c));
}

#[test]
fn merged_props_that_come_out_equal_are_one_allocation() {
    let mut out = output();
    let card = SemanticComponent {
        key: "Card".to_string(),
        props: vec![semantic_prop("tone", "", true)],
        composes: Some(Vec::new()),
        whole: Vec::new(),
        generated: Vec::new(),
        omits: Vec::new(),
        react: Default::default(),
    };
    let tone_on_button = button(vec![semantic_prop("tone", "", true)]);

    merge_semantic(&mut out, SemanticOutcome { components: vec![tone_on_button, card], ..Default::default() });

    assert!(Arc::ptr_eq(&out.components["Button"].props["tone"], &out.components["Card"].props["tone"]));
}

/// Two components can share a file and a display name (a `displayName` assignment, or the same name in two scopes); the
/// answer for one must not land on the other.
#[test]
fn an_answer_merges_into_the_entry_its_key_names_not_the_first_with_the_same_file_and_name() {
    let mut out = output();
    let mut twin = out.components["Card"].clone();
    twin.exports = vec![ComponentExport::named("default").member("Card")];
    out.components.insert("Card~2".to_string(), twin);
    let before = out.components["Card"].clone();

    let answer = SemanticComponent {
        key: "Card~2".to_string(),
        props: vec![semantic_prop("tone", "", true)],
        composes: Some(Vec::new()),
        whole: Vec::new(),
        generated: Vec::new(),
        omits: Vec::new(),
        react: Default::default(),
    };
    let fallback = SemanticFallback { key: "Card".to_string(), reason: "why".to_string(), transient: false };
    merge_semantic(
        &mut out,
        SemanticOutcome { components: vec![answer], fallbacks: vec![fallback], ..Default::default() },
    );

    assert_eq!(out.components["Card"], before);
    assert_eq!(out.components["Card~2"].props.keys().collect::<Vec<_>>(), ["tone"]);
    let affected: Vec<(&str, Vec<String>)> =
        out.diagnostics.iter().map(|d| (d.message.as_str(), d.affects.clone())).collect();
    assert_eq!(
        affected,
        [
            ("1 component(s) resolved by the TypeScript checker", vec!["Card~2".to_string()]),
            ("1 component(s) kept their structural result: why", vec!["Card".to_string()]),
        ]
    );
}

#[test]
fn a_partial_written_order_does_not_override_a_structural_order_that_placed_members() {
    use crate::extractor::written::WrittenMember;
    let lit = |value: &str| PropType::StringLiteral(value.to_string());
    let union = |members: &[&str]| PropType::Union(members.iter().map(|member| lit(member)).collect());
    // `p: Imported | 'z'`, `Imported` = 'a' | 'b' in another file: the structural union's order is the checker's.
    let written = [WrittenMember::Name("Imported".into()), WrittenMember::Type(lit("z"))];
    let structural =
        ParsedProp::new("p".into(), union(&["a", "b", "z"]), true, None, String::new(), BTreeMap::new(), None, vec![]);

    let ordered = declared_order(union(&["a", "b", "z"]), Some(&written), Some(&structural), ResolverFacts::Used);

    assert_eq!(ordered, union(&["a", "b", "z"]));
    // Without a structural order, the members the declaration writes go first.
    assert_eq!(
        declared_order(union(&["a", "b", "z"]), Some(&written), None, ResolverFacts::Used),
        union(&["z", "a", "b"])
    );
}

#[test]
fn without_the_resolver_a_default_and_a_union_order_come_from_the_syntax_and_the_checker_alone() {
    let lit = |value: &str| PropType::StringLiteral(value.to_string());
    let declared = PropType::Union(vec![lit("sm"), lit("lg")]);
    let sorted = PropType::Union(vec![lit("lg"), lit("sm")]);
    let run = |resolver: ResolverFacts, tags: &[(&str, &str)]| {
        let mut out = output();
        let entry = out.components.get_mut("Button").unwrap();
        Arc::make_mut(entry.props.get_mut("size").unwrap()).prop_type = declared.clone();
        let mut size = (*typed("size", sorted.clone())).clone();
        size.tags = tags.iter().map(|(name, text)| (name.to_string(), text.to_string())).collect();
        let outcome = SemanticOutcome { components: vec![button(vec![Arc::new(size)])], ..Default::default() };
        // `/src/Button.tsx` does not exist: the syntax has nothing to say.
        merge_semantic_with(&mut out, outcome, resolver);
        let size = out.components["Button"].props["size"].clone();
        (size.prop_type.clone(), size.default_value.as_ref().map(|default| default.value.clone()))
    };

    assert_eq!(run(ResolverFacts::Used, &[]), (declared.clone(), Some("\"sm\"".to_string())));
    assert_eq!(run(ResolverFacts::Off, &[]), (sorted.clone(), None));
    assert_eq!(run(ResolverFacts::Off, &[("default", " 'lg' ")]), (sorted.clone(), Some("'lg'".to_string())));
    assert_eq!(run(ResolverFacts::Used, &[("defaultValue", "'lg'")]), (declared.clone(), Some("'lg'".to_string())));
}

/// The whole-project merge makes a prop once per checker prop and structural prop it is made from: components handed
/// the same checker prop over different structural props each keep their own structural description, and two over the
/// same structural prop share one merged copy.
#[test]
fn one_checker_prop_over_different_structural_props_merges_into_each_its_own() {
    let mut out = output();
    let shared = structural("label", "Shared label.", None);
    let template = out.components["Button"].clone();
    let entry = |name: &str, label: Arc<ParsedProp>| {
        let mut entry = template.clone();
        entry.display_name = name.to_string();
        entry.file_path = format!("/src/{name}.tsx").into();
        entry.exports = vec![ComponentExport::named(name)];
        entry.props = BTreeMap::from([("label".to_string(), label)]);
        entry
    };
    out.components.insert("Card".to_string(), entry("Card", structural("label", "Card label.", None)));
    out.components.insert("First".to_string(), entry("First", shared.clone()));
    out.components.insert("Second".to_string(), entry("Second", shared));
    let label = semantic_prop("label", "", false);
    let answer = |key: &str| SemanticComponent {
        key: key.to_string(),
        props: vec![label.clone()],
        composes: None,
        whole: Vec::new(),
        generated: Vec::new(),
        omits: Vec::new(),
        react: Default::default(),
    };
    let outcome = SemanticOutcome {
        components: vec![button(vec![label.clone()]), answer("Card"), answer("First"), answer("Second")],
        ..Default::default()
    };

    merge_semantic(&mut out, outcome);

    let merged = |key: &str| out.components[key].props["label"].clone();
    assert_eq!(merged("Button").description, "Structural label.");
    assert_eq!(merged("Card").description, "Card label.");
    assert_eq!(merged("First").description, "Shared label.");
    assert!(Arc::ptr_eq(&merged("First"), &merged("Second")));
    assert!(!Arc::ptr_eq(&merged("Button"), &merged("Card")));
}

#[test]
fn a_union_prop_with_a_parent_seen_under_several_components_and_files_keeps_its_written_order_in_each() {
    let dir = tempfile::TempDir::new().unwrap();
    let (base, other) = (dir.path().join("Base.ts"), dir.path().join("Other.ts"));
    std::fs::write(&base, "export interface BaseProps { size: 'lg' | 'sm' }\n").unwrap();
    std::fs::write(&other, "export interface OtherProps { tone: 'b' | 'a' }\n").unwrap();
    let lit = |value: &str| PropType::StringLiteral(value.to_string());
    let union = |members: [&str; 2]| PropType::Union(members.iter().map(|member| lit(member)).collect());
    let inherited = |name: &str, parent: &str, file: &std::path::Path, members| {
        Arc::new(SemanticProp {
            parent: Some(PropParent { name: parent.to_string(), file_name: file.to_str().unwrap().to_string() }),
            prop_type: union(members),
            ..(*semantic_prop(name, "", true)).clone()
        })
    };
    // The checker sorts a union's members; the same `Arc` is shared by every component that inherits the prop.
    let size = inherited("size", "BaseProps", &base, ["lg", "sm"]);
    let tone = inherited("tone", "OtherProps", &other, ["a", "b"]);
    let mut out = output();
    let component = |key: &str, props: Vec<Arc<SemanticProp>>| SemanticComponent { key: key.into(), ..button(props) };
    let outcome = SemanticOutcome {
        components: vec![
            component("Button", vec![size.clone(), tone.clone(), size.clone()]),
            component("Card", vec![tone, size]),
        ],
        ..Default::default()
    };

    merge_semantic(&mut out, outcome);

    for key in ["Button", "Card"] {
        let props = &out.components[key].props;
        assert_eq!(props["size"].prop_type, union(["lg", "sm"]), "{key}");
        assert_eq!(props["tone"].prop_type, union(["b", "a"]), "{key}");
        assert_eq!(props.keys().map(String::as_str).collect::<Vec<_>>(), ["size", "tone"], "{key}");
    }
}

#[test]
fn a_component_whose_props_repeat_an_earlier_ones_gets_the_same_props_and_a_repeated_name_keeps_the_later_prop() {
    let (label, size) = (semantic_prop("alpha", "L", false), semantic_prop("beta", "S", true));
    let later = semantic_prop("alpha", "Later", true);
    let mut out = output();
    let component = |key: &str, props: Vec<Arc<SemanticProp>>| SemanticComponent { key: key.into(), ..button(props) };
    let outcome = SemanticOutcome {
        components: vec![
            component("Button", vec![size.clone(), label.clone()]),
            component("Card", vec![size.clone(), label.clone()]),
        ],
        ..Default::default()
    };
    merge_semantic(&mut out, outcome);
    let (first, second) = (&out.components["Button"].props, &out.components["Card"].props);
    assert_eq!(first, second);
    assert_eq!(first.keys().map(String::as_str).collect::<Vec<_>>(), ["alpha", "beta"]);

    let mut out = output();
    merge_semantic(
        &mut out,
        SemanticOutcome { components: vec![button(vec![label, size, later])], ..Default::default() },
    );
    assert_eq!(out.components["Button"].props["alpha"].description, "Later");
}

#[test]
fn with_no_fallback_the_checker_is_asked_for_every_description() {
    let target = SemanticTarget {
        key: "Button".to_string(),
        file_path: "/src/Button.tsx".into(),
        display_name: "Button".to_string(),
        exports: Vec::new(),
        described: ["label".to_string()].into_iter().collect(),
        react_wanted: None,
        layering: None,
    };
    for (resolver, asked_for_label) in
        [(ResolverFacts::Used, false), (ResolverFacts::Off, false), (ResolverFacts::NoFallback, true)]
    {
        let mut targets = vec![target.clone()];
        resolver.ready(&mut targets);
        assert_eq!(targets[0].described.is_empty(), asked_for_label, "{resolver:?}");
    }
}

/// `count` props a source declares, as the checker reports them: each with that source as its `parent`.
fn from_source(prefix: &str, count: usize, source: &str, file: &str) -> Vec<Arc<SemanticProp>> {
    (0..count)
        .map(|i| {
            let parent = PropParent { name: source.to_string(), file_name: file.to_string() };
            Arc::new(SemanticProp {
                name: format!("{prefix}{i}"),
                prop_type: PropType::String,
                required: false,
                description: String::new(),
                react_declared: false,
                tags: Default::default(),
                parent: Some(parent.clone()),
                declarations: vec![parent],
            })
        })
        .collect()
}

const DOM: &str = "/p/node_modules/@react-types/shared/src/dom.d.ts";

/// `Button` of [`output`] with a collapsed `GlobalDOMEvents` layer naming `members`, one of them (`disabled`) notable
/// and so also in `notableInherited`, as the structural resolver records a collapsed source.
fn layered_output(members: &[Arc<SemanticProp>]) -> ExtractionOutput {
    let mut out = output();
    let entry = out.components.get_mut("Button").unwrap();
    entry.inheritance.push(crate::types::output::InheritedLayer {
        type_name: "GlobalDOMEvents".to_string(),
        file_name: DOM.to_string(),
        omitted: vec![],
        html_element: None,
        total_props: u32::try_from(members.len() + 1).unwrap(),
        members: members.iter().map(|prop| prop.name.clone()).chain(["disabled".to_string()]).collect(),
        used: Vec::new(),
    });
    entry.notable_inherited.insert("disabled".to_string(), structural("disabled", "", None));
    out
}

fn merged_names(out: &ExtractionOutput) -> Vec<&str> {
    out.components["Button"].props.keys().map(String::as_str).collect()
}

#[test]
fn the_checker_lane_leaves_a_structurally_collapsed_layers_props_and_notable_ones_to_the_layer() {
    // The structural answer collapsed `GlobalDOMEvents` into a layer of names and kept its notable `disabled` in
    // `notableInherited`; the checker lists the handlers and `disabled`. Merged, none of them is a prop: the layer and
    // `notableInherited` hold them, as in the structural answer.
    let handlers = from_source("on", 60, "GlobalDOMEvents", DOM);
    let mut out = layered_output(&handlers);
    let mut props =
        vec![semantic_prop("label", "", false), from_source("disabled", 1, "GlobalDOMEvents", DOM).remove(0)];
    let disabled = Arc::new(SemanticProp { name: "disabled".to_string(), ..(*props[1]).clone() });
    props[1] = disabled;
    props.extend(handlers);
    merge_semantic(&mut out, SemanticOutcome { components: vec![button(props)], ..Default::default() });

    assert_eq!(merged_names(&out), ["label"]);
    assert_eq!(out.components["Button"].inheritance.len(), 1);
    assert!(out.components["Button"].notable_inherited.contains_key("disabled"));
}

/// A merge told the mode alone, without the checker's layering (`generated_keys` off, as in [`CollapseContext::OFF`]).
const UNLAYERED: CollapseContext = CollapseContext {
    mode: crate::types::options::CollapseInheritedProps::Dependencies,
    generated_keys: false,
    undecided: false,
};

/// [`UNLAYERED`] with the checker's layering, as every run has it: a generated key set collapses.
const RUN: CollapseContext = CollapseContext { generated_keys: true, ..UNLAYERED };

#[test]
fn a_source_only_the_checker_read_collapses_by_the_members_that_reach_and_only_when_asked() {
    // The structural answer did not reach `GlobalDOMEvents`; the checker's answer holds `reaching` of its members,
    // after an `Omit` or a `Pick`. Those decide, as in the structural pass.
    let run = |cx: CollapseContext, reaching: usize| {
        let mut out = output();
        let mut props = vec![semantic_prop("label", "", false)];
        props.extend(from_source("on", reaching, "GlobalDOMEvents", DOM));
        // The same member reached through a second path counts once.
        props.push(props[1].clone());
        let component = button(props);
        let outcome = SemanticOutcome { components: vec![component], ..Default::default() };
        merge_semantic_in(&mut out, outcome, ResolverFacts::Used, cx);
        let entry = &out.components["Button"];
        (
            entry.props.len(),
            entry.inheritance.iter().map(|layer| (layer.total_props, layer.members.len())).collect::<Vec<_>>(),
        )
    };
    assert_eq!(run(UNLAYERED, 31), (1, vec![(31, 31)]));
    // A `Pick` of 2 of 700, or an `Omit` that leaves 30: listed.
    assert_eq!(run(UNLAYERED, 2), (3, vec![]));
    assert_eq!(run(UNLAYERED, 30), (31, vec![]));
    // A dependency's source is one by its path, so a run's own options lay the checker's answer out the same.
    let run_options = crate::types::options::PipelineOptions::default();
    assert_eq!(run(CollapseContext::of(&run_options), 31), (1, vec![(31, 31)]));
    // `merge_semantic` and `merge_semantic_with` take no options and collapse nothing the structural answer did not.
    assert_eq!(run(CollapseContext::OFF, 31), (32, vec![]));
}

#[test]
fn a_member_another_source_declares_first_still_reaches_the_source_it_is_a_member_of() {
    // 20 members only `GlobalDOMEvents` declares, and 15 that `Other` declares first and it declares again (Chakra's
    // `Conditions` beside `SystemProperties`): 35 of its members reach, past the 30 an ambient source collapses at. The
    // 15 are `Other`'s props, listed, so the layer keeps the other 20 names.
    let mut out = output();
    let other = PropParent { name: "Other".to_string(), file_name: "/p/node_modules/other/index.d.ts".to_string() };
    let events = PropParent { name: "GlobalDOMEvents".to_string(), file_name: DOM.to_string() };
    let mut props = vec![semantic_prop("label", "", false)];
    props.extend(from_source("on", 20, "GlobalDOMEvents", DOM));
    props.extend((0..15).map(|i| {
        Arc::new(SemanticProp {
            name: format!("shared{i}"),
            parent: Some(other.clone()),
            declarations: vec![other.clone(), events.clone()],
            ..(*semantic_prop("", "", false)).clone()
        })
    }));
    let mut component = button(props);
    component.whole.push(events);
    let outcome = SemanticOutcome { components: vec![component], ..Default::default() };
    merge_semantic_in(&mut out, outcome, ResolverFacts::Used, UNLAYERED);
    let entry = &out.components["Button"];
    let shared: Vec<String> = (0..15).map(|i| format!("shared{i}")).collect();
    assert_eq!(entry.props.keys().filter(|name| *name != "label").cloned().collect::<Vec<_>>(), {
        let mut sorted = shared;
        sorted.sort();
        sorted
    });
    let layers: Vec<_> = entry
        .inheritance
        .iter()
        .map(|layer| (layer.type_name.as_str(), layer.total_props, layer.members.len()))
        .collect();
    assert_eq!(layers, [("GlobalDOMEvents", 20, 20)]);
}

#[test]
fn a_layer_holds_a_prop_by_its_source_and_name_not_by_its_name_alone() {
    // The structural layer `GlobalDOMEvents` names `on0`; the checker's `on0` is declared by another source. It is
    // that source's prop, kept beside the layer; the layer's own `on1` is still left to it.
    let handlers = from_source("on", 2, "GlobalDOMEvents", DOM);
    let mut out = layered_output(&handlers);
    let other = from_source("on", 1, "Other", "/p/node_modules/other/index.d.ts").remove(0);
    let props = vec![semantic_prop("label", "", false), other, handlers[1].clone()];
    merge_semantic(&mut out, SemanticOutcome { components: vec![button(props)], ..Default::default() });
    assert_eq!(merged_names(&out), ["label", "on0"]);
    let on0 = &out.components["Button"].props["on0"];
    assert_eq!(on0.parent.as_ref().map(|parent| parent.name.as_str()), Some("Other"));
}

#[test]
fn a_source_only_the_checker_read_is_listed_unless_the_checker_proved_it_reaches_whole() {
    // Never hide on silence: the same 31 members, past the ambient threshold, with no proof that nothing was selected
    // away (a `Pick` on the way, or a checker that said nothing), are listed.
    let mut out = output();
    let mut props = vec![semantic_prop("label", "", false)];
    props.extend(from_source("on", 31, "GlobalDOMEvents", DOM));
    let component = SemanticComponent { whole: Vec::new(), ..button(props) };
    merge_semantic_in(
        &mut out,
        SemanticOutcome { components: vec![component], ..Default::default() },
        ResolverFacts::Used,
        UNLAYERED,
    );
    let entry = &out.components["Button"];
    assert_eq!(entry.props.len(), 32);
    assert!(entry.inheritance.is_empty());
}

#[test]
fn a_notable_prop_of_a_source_only_the_checker_read_is_notable_inherited_not_a_prop() {
    let mut out = output();
    let mut props = vec![semantic_prop("label", "", false), from_source("x", 1, "Big", DOM).remove(0)];
    props.extend(from_source("on", 31, "GlobalDOMEvents", DOM));
    let notable = Arc::new(SemanticProp { name: "onClick".to_string(), ..(*props[2]).clone() });
    props.push(notable);
    let component = button(props);
    merge_semantic_in(
        &mut out,
        SemanticOutcome { components: vec![component], ..Default::default() },
        ResolverFacts::Used,
        UNLAYERED,
    );
    let entry = &out.components["Button"];
    assert_eq!(entry.props.keys().map(String::as_str).collect::<Vec<_>>(), ["label", "x0"]);
    assert!(entry.notable_inherited.contains_key("onClick"));
    assert!(entry.inheritance[0].members.contains(&"onClick".to_string()));
}

#[test]
fn a_prop_with_no_interface_parent_is_never_layered() {
    // Props declared in a type literal have no `parent`: no source to collapse, so they are listed.
    let mut out = output();
    let props: Vec<Arc<SemanticProp>> = (0..60).map(|i| semantic_prop(&format!("on{i}"), "", false)).collect();
    let mut props = props;
    props.insert(0, semantic_prop("label", "", false));
    merge_semantic_in(
        &mut out,
        SemanticOutcome { components: vec![button(props)], ..Default::default() },
        ResolverFacts::Used,
        UNLAYERED,
    );
    assert_eq!(out.components["Button"].props.len(), 61);
    assert!(out.components["Button"].inheritance.is_empty());
}

#[test]
fn following_the_layers_twice_gives_the_same_props_and_layers() {
    // The session merge refines an answer again in watch mode: laying out the checker's props is idempotent.
    let mut out = output();
    let entry = out.components.get_mut("Button").unwrap();
    let mut props = vec![semantic_prop("label", "", false)];
    props.extend(from_source("on", 31, "GlobalDOMEvents", DOM));
    let whole = [PropParent { name: "GlobalDOMEvents".to_string(), file_name: DOM.to_string() }];
    let (once, _) = layer_checker_props(entry, props.iter().collect(), (&whole, &[]), &[], UNLAYERED);
    let layers = entry.inheritance.clone();
    let (twice, _) = layer_checker_props(entry, once.clone(), (&whole, &[]), &[], UNLAYERED);
    assert_eq!(once, twice);
    assert_eq!(entry.inheritance, layers);
    assert_eq!(once.iter().map(|prop| prop.name.as_str()).collect::<Vec<_>>(), ["label"]);
}

const CONDITIONS: &str = "/p/node_modules/@chakra-ui/react/dist/conditions.d.ts";

#[test]
fn a_source_the_props_type_copies_as_a_generated_key_set_collapses_under_the_size_a_style_system_needs() {
    // Chakra's `Conditions`: 130 selectors, past the 30 an ambient source collapses at, under the 200 any other does. The
    // structural pass marks what a mapped type copies from it as generated and relevance leaves those out of the
    // listing; the checker says so in `generated`. Not said, 130 props are listed; under `collapseInheritedProps: none`
    // nothing collapses.
    let conditions = PropParent { name: "Conditions".to_string(), file_name: CONDITIONS.to_string() };
    let run = |generated: &[PropParent], cx: CollapseContext| {
        let mut out = output();
        let mut props = vec![semantic_prop("label", "", false)];
        props.extend(from_source("_cond", 130, "Conditions", CONDITIONS));
        let component = SemanticComponent { generated: generated.to_vec(), ..button(props) };
        let outcome = SemanticOutcome { components: vec![component], ..Default::default() };
        merge_semantic_in(&mut out, outcome, ResolverFacts::Used, cx);
        let entry = out.components.remove("Button").unwrap();
        let layers: Vec<_> =
            entry.inheritance.iter().map(|layer| (layer.type_name.clone(), layer.total_props)).collect();
        (entry.props.len(), layers)
    };
    let said = std::slice::from_ref(&conditions);
    assert_eq!(run(said, RUN), (1, vec![("Conditions".to_string(), 130)]));
    assert_eq!(run(&[], RUN), (131, vec![]));
    assert_eq!(
        run(said, CollapseContext { mode: crate::types::options::CollapseInheritedProps::None, ..RUN }),
        (131, vec![])
    );
    // A merge without the checker's layering keeps the listing the structural answer gives a component it reads
    // nothing of.
    assert_eq!(run(said, UNLAYERED), (131, vec![]));
}

#[test]
fn a_member_of_a_source_only_the_checker_read_that_the_body_reads_stays_a_typed_row_when_no_dependency_is_loaded() {
    // The structural resolver keeps a collapsed source's member the body reads typed, in `notableInherited`
    // (`chain.rs`); a source only the checker read has no such answer, so `Placement::reads` says which: `_cond5`. The
    // layer still holds all 130 names. A run that loads dependencies keeps the listing the structural answer gives.
    let conditions = PropParent { name: "Conditions".to_string(), file_name: CONDITIONS.to_string() };
    let run = |reads: &[&str], cx: CollapseContext| {
        let mut out = output();
        out.components.get_mut("Button").unwrap().relevance =
            Some(Arc::new(crate::relevance::Placement::reading(reads)));
        let mut props = vec![semantic_prop("label", "", false)];
        props.extend(from_source("_cond", 130, "Conditions", CONDITIONS));
        let component = SemanticComponent { generated: vec![conditions.clone()], ..button(props) };
        let outcome = SemanticOutcome { components: vec![component], ..Default::default() };
        merge_semantic_in(&mut out, outcome, ResolverFacts::Used, cx);
        let entry = out.components.remove("Button").unwrap();
        let layers: Vec<_> = entry
            .inheritance
            .iter()
            .map(|layer| (layer.type_name.clone(), layer.total_props, layer.members.len()))
            .collect();
        let listed: Vec<_> = entry.props.keys().cloned().collect();
        let notable: Vec<_> = entry.notable_inherited.keys().cloned().collect();
        (listed, notable, layers)
    };
    let layer = vec![("Conditions".to_string(), 130, 130)];
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect::<Vec<_>>();
    assert_eq!(run(&["_cond5"], RUN), (names(&["label"]), names(&["_cond5"]), layer.clone()));
    assert_eq!(run(&[], RUN), (names(&["label"]), Vec::new(), layer));
    assert_eq!(run(&["_cond5", "label"], UNLAYERED).1, Vec::<String>::new());
    assert_eq!(run(&["_cond5"], UNLAYERED).0.len(), 131);
}

#[test]
fn a_merge_without_the_checkers_layering_leaves_the_body_reads_to_the_layer_of_a_source_only_the_checker_read() {
    // `GlobalDOMEvents` collapses in both merges, and only a run's keeps `on3`, which the body reads, a typed row.
    let events = PropParent { name: "GlobalDOMEvents".to_string(), file_name: DOM.to_string() };
    let run = |cx: CollapseContext| {
        let mut out = output();
        out.components.get_mut("Button").unwrap().relevance =
            Some(Arc::new(crate::relevance::Placement::reading(&["on3"])));
        let mut props = vec![semantic_prop("label", "", false)];
        props.extend(from_source("on", 31, "GlobalDOMEvents", DOM));
        let component = SemanticComponent { whole: vec![events.clone()], ..button(props) };
        merge_semantic_in(
            &mut out,
            SemanticOutcome { components: vec![component], ..Default::default() },
            ResolverFacts::Used,
            cx,
        );
        let entry = out.components.remove("Button").unwrap();
        let notable: Vec<_> = entry.notable_inherited.keys().cloned().collect();
        (entry.props.keys().cloned().collect::<Vec<_>>(), notable, entry.inheritance[0].members.len())
    };
    assert_eq!(run(RUN), (vec!["label".to_string()], vec!["on3".to_string()], 31));
    assert_eq!(run(UNLAYERED), (vec!["label".to_string()], Vec::new(), 31));
}

#[test]
fn the_pre_filter_keeps_a_member_of_a_collapsed_source_the_body_reads() {
    // `Layering::kept` must agree with the merge ([`a_member_of_a_source_only_the_checker_read_that_the_body_reads_...`]):
    // the member the body reads is converted, and every other of the 130 is left to the layer.
    let conditions = PropParent { name: "Conditions".to_string(), file_name: CONDITIONS.to_string() };
    let props = from_source("_cond", 130, "Conditions", CONDITIONS);
    let answer: Vec<KeptProp<'_>> = props
        .iter()
        .map(|prop| (prop.name.as_str(), prop.parent.as_ref(), prop.declarations.as_slice(), false))
        .collect();
    let mut out = output();
    let entry = out.components.get_mut("Button").unwrap();
    entry.relevance = Some(Arc::new(crate::relevance::Placement::reading(&["_cond5"])));
    let sources = (std::slice::from_ref(&conditions), std::slice::from_ref(&conditions));
    let kept = Layering::of(entry, RUN).kept(&answer, sources);
    assert_eq!(kept.iter().enumerate().filter(|(_, kept)| **kept).map(|(at, _)| at).collect::<Vec<_>>(), [5]);
    let loaded = Layering::of(entry, UNLAYERED).kept(&answer, sources);
    assert_eq!(loaded, vec![true; 130], "a run that loads dependencies lists the source");
}

#[test]
fn a_generated_key_set_is_not_collapsed_unless_the_checker_proved_its_source_reaches_whole() {
    let conditions = PropParent { name: "Conditions".to_string(), file_name: CONDITIONS.to_string() };
    let mut out = output();
    let mut props = vec![semantic_prop("label", "", false)];
    props.extend(from_source("_cond", 130, "Conditions", CONDITIONS));
    let component = SemanticComponent { whole: Vec::new(), generated: vec![conditions], ..button(props) };
    let outcome = SemanticOutcome { components: vec![component], ..Default::default() };
    merge_semantic_in(&mut out, outcome, ResolverFacts::Used, RUN);
    assert_eq!(out.components["Button"].props.len(), 131);
    assert!(out.components["Button"].inheritance.is_empty());
}

#[test]
fn the_pre_filter_leaves_to_a_layer_what_the_merge_does_and_counts_members_over_every_declaration() {
    // `Layering::kept` must agree with the merge ([`a_member_another_source_declares_first_...`]): 20 members only
    // `GlobalDOMEvents` declares and 15 `Other` declares first and it declares again reach 35, past the 30 it collapses
    // at. The 20 are its layer's, so not converted; the 15 are `Other`'s, kept. Counting by `parent` alone sees 20 and
    // keeps every prop.
    let other = PropParent { name: "Other".to_string(), file_name: "/p/node_modules/other/index.d.ts".to_string() };
    let events = PropParent { name: "GlobalDOMEvents".to_string(), file_name: DOM.to_string() };
    let own = from_source("on", 20, "GlobalDOMEvents", DOM);
    let shared: Vec<Arc<SemanticProp>> = (0..15)
        .map(|i| {
            Arc::new(SemanticProp {
                name: format!("shared{i}"),
                parent: Some(other.clone()),
                declarations: vec![other.clone(), events.clone()],
                ..(*semantic_prop("", "", false)).clone()
            })
        })
        .collect();
    let props: Vec<&Arc<SemanticProp>> = own.iter().chain(&shared).collect();
    let answer: Vec<KeptProp<'_>> = props
        .iter()
        .map(|prop| (prop.name.as_str(), prop.parent.as_ref(), prop.declarations.as_slice(), false))
        .collect();
    let layering = Layering::of(&output().components["Button"], UNLAYERED);
    let kept = layering.kept(&answer, (std::slice::from_ref(&events), &[]));
    assert_eq!(kept, [vec![false; 20], vec![true; 15]].concat());
}

#[test]
fn the_pre_filter_leaves_a_generated_key_sets_members_to_its_layer() {
    let conditions = PropParent { name: "Conditions".to_string(), file_name: CONDITIONS.to_string() };
    let props = from_source("_cond", 130, "Conditions", CONDITIONS);
    let answer: Vec<KeptProp<'_>> = props
        .iter()
        .map(|prop| (prop.name.as_str(), prop.parent.as_ref(), prop.declarations.as_slice(), false))
        .collect();
    let sources = std::slice::from_ref(&conditions);
    let thin = Layering::of(&output().components["Button"], RUN);
    assert_eq!(thin.kept(&answer, (sources, sources)), vec![false; 130]);
    assert_eq!(thin.kept(&answer, (sources, &[])), vec![true; 130]);
    // As the merge does: a run that loads dependencies lists them.
    let loaded = Layering::of(&output().components["Button"], UNLAYERED);
    assert_eq!(loaded.kept(&answer, (sources, sources)), vec![true; 130]);
}

#[test]
fn a_prop_the_component_declares_itself_stays_a_prop_beside_a_collapsed_source_of_that_name() {
    // `onClick` is the component's own (parent `Props`); `GlobalDOMEvents` also declares `onClick`, and 31 of its
    // members reach through the checker's answer under other names. Only the source's members are layered and moved.
    let mut out = output();
    let own = Arc::new(SemanticProp {
        parent: Some(PropParent { name: "Props".to_string(), file_name: "/src/Button.tsx".to_string() }),
        ..(*semantic_prop("onClick", "Own click.", false)).clone()
    });
    let mut props = vec![semantic_prop("label", "", false), own];
    props.extend(from_source("on", 31, "GlobalDOMEvents", DOM));
    merge_semantic_in(
        &mut out,
        SemanticOutcome { components: vec![button(props)], ..Default::default() },
        ResolverFacts::Used,
        UNLAYERED,
    );
    let entry = &out.components["Button"];
    assert!(entry.props.contains_key("onClick"), "{:?}", entry.props.keys().collect::<Vec<_>>());
    assert!(!entry.notable_inherited.contains_key("onClick"));
    assert_eq!(entry.inheritance.len(), 1);
    assert!(!entry.inheritance[0].members.contains(&"onClick".to_string()));
}

fn dom_layer(type_name: &str, members: &[&str]) -> crate::types::output::InheritedLayer {
    crate::types::output::InheritedLayer {
        type_name: type_name.to_string(),
        file_name: DOM.to_string(),
        omitted: vec![],
        html_element: None,
        total_props: u32::try_from(members.len()).unwrap(),
        members: members.iter().map(|name| (*name).to_string()).collect(),
        used: Vec::new(),
    }
}

#[test]
fn layer_facts_hold_each_source_once_with_the_names_of_all_its_layers() {
    // Two layers of one source hold `c b` and `b a`: the facts name the source once, with `a b c`, the same facts as
    // one layer of all three; a layer of another source is held apart, and a layer with no names not at all.
    let mut out = output();
    let entry = out.components.get_mut("Button").unwrap();
    entry.inheritance = vec![
        dom_layer("Events", &["c", "b"]),
        dom_layer("Aria", &["x"]),
        dom_layer("Events", &["b", "a"]),
        dom_layer("Empty", &[]),
    ];
    let facts = LayerFacts::of(entry);
    let names = |names: &[&str]| names.iter().map(|name| Box::from(*name)).collect::<Box<[Box<str>]>>();
    assert_eq!(
        facts.members,
        vec![
            (("Aria".to_string(), DOM.to_string()), names(&["x"])),
            (("Events".to_string(), DOM.to_string()), names(&["a", "b", "c"])),
        ]
    );
    entry.inheritance = vec![dom_layer("Events", &["a", "b", "c"]), dom_layer("Aria", &["x"])];
    assert_eq!(LayerFacts::of(entry).members, facts.members);
}

const REACT: &str = "/p/node_modules/@types/react/index.d.ts";

fn element_layer(type_name: &str, omitted: &[&str], members: &[&str]) -> InheritedLayer {
    InheritedLayer {
        type_name: type_name.to_string(),
        file_name: REACT.to_string(),
        omitted: omitted.iter().map(|name| name.to_string()).collect(),
        html_element: Some("div".to_string()),
        total_props: u32::try_from(members.len()).unwrap(),
        members: members.iter().map(|name| name.to_string()).collect(),
        used: Vec::new(),
    }
}

fn react_fact(omitted: &[&str]) -> ReactLayerFact {
    ReactLayerFact {
        type_name: "DetailedHTMLProps".to_string(),
        file_name: REACT.to_string(),
        html_element: "div".to_string(),
        omitted: omitted.iter().map(|name| name.to_string()).collect(),
        without_ref: false,
    }
}

#[test]
fn a_run_lays_out_the_react_layer_from_the_checkers_answer() {
    // The structural pass names a library's alias (`HTMLChakraProps`, by a shortcut) with nothing omitted and every
    // attribute of the element; the checker says which keys the props type omits and which attributes it keeps.
    let run = |entry_layers: Vec<InheritedLayer>, react: ReactFacts, cx: CollapseContext| {
        let mut out = output();
        out.components.get_mut("Button").unwrap().inheritance = entry_layers;
        let component = SemanticComponent { react, ..button(vec![semantic_prop("label", "", false)]) };
        merge_semantic_in(
            &mut out,
            SemanticOutcome { components: vec![component], ..Default::default() },
            ResolverFacts::Used,
            cx,
        );
        let entry = out.components.remove("Button").unwrap();
        entry
            .inheritance
            .into_iter()
            .map(|layer| (layer.type_name, layer.omitted, layer.html_element, layer.total_props, layer.members))
            .collect::<Vec<_>>()
    };
    let structural = || vec![element_layer("HTMLChakraProps", &[], &["color", "id", "key", "title"])];
    let facts = ReactFacts {
        layers: vec![react_fact(&["color"])],
        names: vec!["title".into(), "key".into(), "ref".into(), "id".into()],
    };
    let strings = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();

    // A layer the entry has for the element keeps its name and takes the omitted keys and the checker's attributes.
    assert_eq!(
        run(structural(), facts.clone(), RUN),
        vec![(
            "HTMLChakraProps".to_string(),
            strings(&["color"]),
            Some("div".to_string()),
            2,
            strings(&["id", "title"])
        )]
    );
    // One the entry lacks (a form the structural pass declines) is added, named as the checker names the type.
    // `DetailedHTMLProps` is `ClassAttributes & E`, so it holds `ref`.
    assert_eq!(
        run(Vec::new(), facts.clone(), RUN),
        vec![(
            "DetailedHTMLProps".to_string(),
            strings(&["color"]),
            Some("div".to_string()),
            3,
            strings(&["id", "ref", "title"])
        )]
    );
    // `ref` is held only by the types that include `ClassAttributes`.
    assert_eq!(
        run(vec![element_layer("ComponentPropsWithRef", &[], &[])], facts.clone(), RUN),
        vec![(
            "ComponentPropsWithRef".to_string(),
            strings(&["color"]),
            Some("div".to_string()),
            3,
            strings(&["id", "ref", "title"])
        )]
    );
    // A props type under `PropsWithoutRef` (`ComponentPropsWithoutRef`, a library's alias of it) is named as reading the
    // library's declaration names it: a library's alias takes the name, and a layer the entry lacks is named so.
    let unreffed =
        || ReactFacts { layers: vec![ReactLayerFact { without_ref: true, ..react_fact(&["color"]) }], ..facts.clone() };
    let expected = |name: &str| {
        vec![(name.to_string(), strings(&["color"]), Some("div".to_string()), 2, strings(&["id", "title"]))]
    };
    assert_eq!(run(structural(), unreffed(), RUN), expected("ComponentPropsWithoutRef"));
    assert_eq!(run(Vec::new(), unreffed(), RUN), expected("ComponentPropsWithoutRef"));
    // A name the source wrote (React's own, or one of a type that is not such an alias) is kept.
    for written in ["React.ComponentPropsWithoutRef", "React.HTMLAttributes", "Props"] {
        let layers = vec![element_layer(written, &[], &["color", "id", "key", "title"])];
        assert_eq!(run(layers, unreffed(), RUN)[0].0, written);
    }
    assert_eq!(run(structural(), unreffed(), UNLAYERED)[0].0, "HTMLChakraProps");
    // A merge without the checker's layering keeps the structural layers.
    assert_eq!(
        run(structural(), facts.clone(), UNLAYERED),
        vec![(
            "HTMLChakraProps".to_string(),
            Vec::new(),
            Some("div".to_string()),
            4,
            strings(&["color", "id", "key", "title"])
        )]
    );
    // Two element layers: each keeps the members the structural answer gave it, and takes its omitted keys; the first
    // takes the names none holds (here only `ref`, which `HTMLChakraProps` does not hold).
    let two = ReactFacts {
        layers: vec![react_fact(&["color"]), ReactLayerFact { html_element: "a".into(), ..react_fact(&[]) }],
        ..facts
    };
    // With none from the structural answer (MUI's `th` and `td` cell), the first holds them all.
    assert_eq!(
        run(Vec::new(), two.clone(), RUN),
        vec![
            (
                "DetailedHTMLProps".to_string(),
                strings(&["color"]),
                Some("div".to_string()),
                3,
                strings(&["id", "ref", "title"])
            ),
            ("DetailedHTMLProps".to_string(), Vec::new(), Some("a".to_string()), 0, Vec::new()),
        ]
    );
    let mut given = structural();
    given[0].members.retain(|name| name != "title");
    assert_eq!(
        run(given, two.clone(), RUN)[0],
        (
            "HTMLChakraProps".to_string(),
            strings(&["color"]),
            Some("div".to_string()),
            4,
            strings(&["color", "id", "key", "title"])
        )
    );
    assert_eq!(
        run(structural(), two, RUN),
        vec![
            (
                "HTMLChakraProps".to_string(),
                strings(&["color"]),
                Some("div".to_string()),
                4,
                strings(&["color", "id", "key", "title"])
            ),
            ("DetailedHTMLProps".to_string(), Vec::new(), Some("a".to_string()), 0, Vec::new()),
        ]
    );
}

/// [`RUN`] for a run that kept the aliases and factory results the structural pass could not read for the checker.
const UNDECIDED: CollapseContext = CollapseContext { undecided: true, ..RUN };

/// `output()` with three components the structural pass read nothing of: two aliases and a factory result.
fn with_undecided() -> ExtractionOutput {
    let mut out = output();
    let card = out.components["Card"].clone();
    for (name, rule) in [
        ("Hidden", DetectionRule::ImportedMemberAlias),
        ("Quiet", DetectionRule::ImportedMemberAlias),
        ("Made", DetectionRule::FactoryResult),
    ] {
        let entry = ComponentEntry { display_name: name.to_string(), detected_by: rule, ..card.clone() };
        out.components.insert(name.to_string(), entry);
    }
    // An alias of the project's own `Card`, which the checker answers with `Card`'s props: one component, not two.
    let twin = ComponentEntry { detected_by: DetectionRule::ImportedMemberAlias, ..card };
    out.components.insert("Card (/src/index.tsx)".to_string(), twin);
    out.diagnostics = vec![
        affecting(DiagnosticSeverity::Info, DiagnosticCode::ComponentKeyCollision, "both", &["Hidden", "Quiet"]),
        affecting(DiagnosticSeverity::Info, DiagnosticCode::ComponentKeyCollision, "quiet", &["Quiet"]),
        affecting(DiagnosticSeverity::Info, DiagnosticCode::ComponentKeyCollision, "global", &[]),
    ];
    out
}

fn settled(cx: CollapseContext) -> ExtractionOutput {
    let mut out = with_undecided();
    let answer = |key: &str, props| SemanticComponent { key: key.to_string(), ..button(props) };
    let outcome = SemanticOutcome {
        components: vec![
            answer("Hidden", vec![semantic_prop("label", "", false)]),
            // Answered with no props: nothing to show, as for the alias the checker does not know.
            answer("Made", vec![]),
            answer("Card (/src/index.tsx)", vec![semantic_prop("label", "", false)]),
        ],
        fallbacks: vec![
            SemanticFallback { key: "Quiet".to_string(), reason: "no such export".to_string(), transient: false },
            SemanticFallback { key: "Card".to_string(), reason: "no such export".to_string(), transient: false },
        ],
        ..Default::default()
    };
    merge_semantic_in(&mut out, outcome, ResolverFacts::Used, cx);
    out
}

#[test]
fn an_alias_or_factory_result_the_checker_leaves_with_nothing_to_show_is_not_published() {
    let out = settled(UNDECIDED);
    // `Hidden` has the checker's props; `Quiet` (no answer) and `Made` (an answer with no props) are gone, as the
    // structural pass drops them, as it drops the alias of `Card` the checker gave `Card`'s props; `Card` is no alias,
    // so it stays empty.
    assert_eq!(out.components.keys().map(String::as_str).collect::<Vec<_>>(), ["Button", "Card", "Hidden"]);
    assert_eq!(out.components["Hidden"].props.keys().map(String::as_str).collect::<Vec<_>>(), ["label"]);
    // No diagnostic names a component that is not published, and the fallback's count is of the ones that are.
    let affected: Vec<(&str, Vec<&str>)> =
        out.diagnostics.iter().map(|d| (d.message.as_str(), d.affects.iter().map(String::as_str).collect())).collect();
    assert_eq!(
        affected,
        [
            ("both", vec!["Hidden"]),
            ("global", vec![]),
            ("1 component(s) resolved by the TypeScript checker", vec!["Hidden"]),
            ("1 component(s) kept their structural result: no such export", vec!["Card"]),
        ]
    );
}

#[test]
fn a_run_that_did_not_keep_them_for_the_checker_leaves_every_component_in_place() {
    // A run that loads dependencies, or the thin fallback (which keeps the factory results that name their callee):
    // the merge drops nothing.
    for cx in [UNLAYERED, RUN] {
        let out = settled(cx);
        assert_eq!(
            out.components.keys().map(String::as_str).collect::<Vec<_>>(),
            ["Button", "Card", "Card (/src/index.tsx)", "Hidden", "Made", "Quiet"]
        );
    }
}

#[test]
fn a_layer_the_answer_adds_for_a_source_of_the_project_records_the_keys_omitted_on_the_way_to_it() {
    // The structural resolver records the keys of the `Omit`s around a source in the layer it makes (`SystemProperties`
    // of Chakra's own source: `asChild`, `variant`); the answer's props cannot say them, so the answer does
    // (`SemanticComponent::omits`). Only a source of the project's own, as the structural resolver reads those in every
    // run; a generated key set's layer has none, and a run that loads dependencies keeps the layers it had.
    let project = PropParent { name: "Styles".to_string(), file_name: "/p/src/styles.ts".to_string() };
    let dependency =
        PropParent { name: "Styles".to_string(), file_name: "/p/node_modules/lib/dist/styles.d.ts".to_string() };
    let run = |source: &PropParent, generated: bool, cx: CollapseContext| {
        let mut out = output();
        let mut props = vec![semantic_prop("label", "", false)];
        props.extend(from_source("s", 240, &source.name, &source.file_name));
        let component = SemanticComponent {
            whole: vec![source.clone()],
            generated: if generated { vec![source.clone()] } else { Vec::new() },
            omits: vec![SourceOmits {
                source: source.clone(),
                keys: vec!["asChild".to_string(), "variant".to_string()],
            }],
            ..button(props)
        };
        let outcome = SemanticOutcome { components: vec![component], ..Default::default() };
        merge_semantic_in(&mut out, outcome, ResolverFacts::Used, cx);
        let entry = out.components.remove("Button").unwrap();
        entry
            .inheritance
            .iter()
            .map(|layer| (layer.file_name.clone(), layer.total_props, layer.omitted.clone()))
            .collect::<Vec<_>>()
    };
    let keys = vec!["asChild".to_string(), "variant".to_string()];
    assert_eq!(run(&project, false, RUN), vec![(project.file_name.clone(), 240, keys)]);
    assert_eq!(run(&dependency, false, RUN), vec![(dependency.file_name.clone(), 240, Vec::new())]);
    assert_eq!(run(&project, true, RUN), vec![(project.file_name.clone(), 240, Vec::new())]);
    assert_eq!(run(&project, false, UNLAYERED), vec![(project.file_name.clone(), 240, Vec::new())]);
}

#[test]
fn the_keys_of_an_omit_over_the_props_type_leave_out_the_names_the_elements_layer_holds() {
    // `Omit<Styles, keyof Props>` removes every key `Props` has, the element's attributes among them (`className`); the
    // structural resolver reads `keyof Props` as the props it lists, so the layer records `asChild` and not the
    // attributes. A layer with nothing else to say records no keys.
    let project = PropParent { name: "Styles".to_string(), file_name: "/p/src/styles.ts".to_string() };
    let run = |keys: &[&str], react: &[&str]| {
        let mut out = output();
        let mut props = vec![semantic_prop("label", "", false)];
        props.extend(from_source("s", 240, &project.name, &project.file_name));
        let component = SemanticComponent {
            whole: vec![project.clone()],
            omits: vec![SourceOmits { source: project.clone(), keys: keys.iter().map(ToString::to_string).collect() }],
            react: ReactFacts { layers: Vec::new(), names: react.iter().map(ToString::to_string).collect() },
            ..button(props)
        };
        let outcome = SemanticOutcome { components: vec![component], ..Default::default() };
        merge_semantic_in(&mut out, outcome, ResolverFacts::Used, RUN);
        out.components
            .remove("Button")
            .unwrap()
            .inheritance
            .iter()
            .map(|layer| layer.omitted.clone())
            .collect::<Vec<_>>()
    };
    let list = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        run(&["asChild", "className", "id", "variant"], &["className", "id", "title"]),
        vec![list(&["asChild", "variant"])]
    );
    assert_eq!(run(&["className", "id"], &["className", "id"]), vec![Vec::<String>::new()]);
    assert_eq!(run(&["className", "asChild"], &[]), vec![list(&["className", "asChild"])]);
}

#[test]
fn a_request_that_failed_or_found_no_backend_is_degraded() {
    assert!(SemanticOutcome::request_failed("timed out").is_degraded());
    assert!(SemanticOutcome::unavailable("no tsc").is_degraded());
    assert!(!SemanticOutcome::default().is_degraded());
}

#[test]
fn a_session_merge_says_whether_a_structural_opaque_prop_is_left_over() {
    let policy = MergePolicy::session(crate::types::options::HtmlAttributeMode::Full);
    let run = |answered: &[&str]| {
        let mut out = output();
        let entry = out.components.get_mut("Button").unwrap();
        let mut opaque = (*entry.props["label"]).clone();
        opaque.prop_type = unresolved_type("Missing");
        entry.props.insert("label".to_string(), Arc::new(opaque));
        let answer = button(answered.iter().map(|name| semantic_prop(name, "", false)).collect());
        let facts = (None, ResolverFacts::Used);
        merge_answer(entry, &answer, policy, CollapseContext::OFF, facts, &mut MergeScratch::default()).structural_left
    };
    assert!(run(&["size"]), "the checker left the opaque `label` to the structural answer");
    assert!(!run(&["label", "size"]), "the checker answered `label`");
}

#[test]
fn an_added_element_layer_goes_after_the_structural_layers_and_before_the_answers_project_layers() {
    let project =
        |type_name: &str| InheritedLayer { file_name: "/p/src/system.ts".to_string(), ..dom_layer(type_name, &["a"]) };
    let mut entry = output().components["Button"].clone();
    entry.inheritance = vec![project("Structural"), project("Added")];
    let react = ReactFacts { layers: vec![react_fact(&[])], names: vec!["id".to_string()] };
    react_layers(&mut entry, &react, 1);
    let order: Vec<&str> = entry.inheritance.iter().map(|layer| layer.type_name.as_str()).collect();
    assert_eq!(order, ["Structural", "DetailedHTMLProps", "Added"]);
}
