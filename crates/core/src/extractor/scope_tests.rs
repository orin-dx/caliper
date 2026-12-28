//! The scope each collected declaration is recorded with.

use camino::Utf8Path;
use rustc_hash::FxHashMap;

use super::parse_file;
use crate::types::{DeclarationScope, ScopeKind, ScopeStep, SourceData};

const FILE: &str = "/test/scopes.tsx";

fn collect(source: &str) -> SourceData {
    parse_file(Utf8Path::new(FILE), source)
}

fn scope(steps: &[(ScopeKind, u32)]) -> DeclarationScope {
    DeclarationScope::new(steps.iter().map(|&(kind, ordinal)| ScopeStep { kind, ordinal }).collect())
}

fn key(name: &str) -> String {
    format!("{FILE}:{name}")
}

/// The scope of the one entry declared as `name` in `map`, whatever scope it sits in.
fn single_scope<'d>(map: &'d FxHashMap<String, DeclarationScope>, name: &str) -> Option<&'d DeclarationScope> {
    let (own, local) = (key(name), format!("{}@", key(name)));
    let mut found = map.iter().filter(|(k, _)| **k == own || k.starts_with(&local)).map(|(_, scope)| scope);
    let found_scope = found.next();
    assert!(found.next().is_none(), "more than one declaration is recorded as {name}");
    found_scope
}

/// The scope of the one interface declared as `name`, whatever scope it sits in.
fn interface_scope<'d>(data: &'d SourceData, name: &str) -> Option<&'d DeclarationScope> {
    let (own, local) = (key(name), format!("{}@", key(name)));
    let mut found = data
        .interfaces
        .iter()
        .filter(|(key, _)| **key == own || key.starts_with(&local))
        .map(|(_, interface)| &interface.scope);
    let scope = found.next();
    assert!(found.next().is_none(), "more than one interface is declared as {name}");
    scope
}

#[test]
fn module_level_declarations_of_every_kind_are_in_the_module_scope() {
    let data = collect("interface I {}\ntype A = string;\nenum E { X }\nclass C {}");
    assert_eq!(interface_scope(&data, "I"), Some(&DeclarationScope::default()));
    assert_eq!(data.type_alias_scopes.get(&key("A")), Some(&DeclarationScope::default()));
    assert_eq!(data.enum_declarations.get(&key("E")), Some(&DeclarationScope::default()));
    assert_eq!(data.class_scopes.get(&key("C")), Some(&DeclarationScope::default()));
    assert!(interface_scope(&data, "I").unwrap().is_module());
}

#[test]
fn a_namespace_member_is_in_a_namespace_scope() {
    let data = collect("namespace N { interface I {} type A = string; enum E { X } class C {} }");
    let in_n = scope(&[(ScopeKind::Namespace, 0)]);
    assert_eq!(interface_scope(&data, "N.I"), Some(&in_n));
    assert_eq!(data.type_alias_scopes.get(&key("N.A")), Some(&in_n));
    assert_eq!(data.enum_declarations.get(&key("N.E")), Some(&in_n));
    assert_eq!(data.class_scopes.get(&key("N.C")), Some(&in_n));
}

#[test]
fn a_function_local_declaration_is_in_a_function_body_scope() {
    let data = collect("function f() { interface I {} type A = string; enum E { X } class C {} }");
    let in_f = scope(&[(ScopeKind::FunctionBody, 0)]);
    assert_eq!(interface_scope(&data, "I"), Some(&in_f));
    assert_eq!(data.type_alias_scopes.get(&key("A@f0")), Some(&in_f));
    assert_eq!(data.enum_declarations.get(&key("E@f0")), Some(&in_f));
    assert_eq!(data.class_scopes.get(&key("C@f0")), Some(&in_f));
}

#[test]
fn an_arrow_function_body_and_a_method_body_are_function_body_scopes() {
    let data = collect("const f = () => { type A = string; };\nclass K { m() { interface I {} } }");
    assert_eq!(single_scope(&data.type_alias_scopes, "A"), Some(&scope(&[(ScopeKind::FunctionBody, 0)])));
    assert_eq!(interface_scope(&data, "I"), Some(&scope(&[(ScopeKind::FunctionBody, 1)])));
}

#[test]
fn a_block_declaration_is_in_a_block_scope_nested_in_its_function() {
    let data = collect("function f() { if (a) { interface I {} } }\n{ type A = string; enum E { X } class C {} }");
    assert_eq!(interface_scope(&data, "I"), Some(&scope(&[(ScopeKind::FunctionBody, 0), (ScopeKind::Block, 0)])));
    let in_b = scope(&[(ScopeKind::Block, 1)]);
    assert_eq!(data.type_alias_scopes.get(&key("A@b1")), Some(&in_b));
    assert_eq!(data.enum_declarations.get(&key("E@b1")), Some(&in_b));
    assert_eq!(data.class_scopes.get(&key("C@b1")), Some(&in_b));
}

#[test]
fn a_switch_case_declaration_is_in_a_switch_case_scope() {
    let data =
        collect("switch (x) { case 1: interface I {} enum E { X } break; default: type A = string; class C {} }");
    let in_s0 = scope(&[(ScopeKind::SwitchCase, 0)]);
    let in_s1 = scope(&[(ScopeKind::SwitchCase, 1)]);
    assert_eq!(interface_scope(&data, "I"), Some(&in_s0));
    assert_eq!(data.enum_declarations.get(&key("E@s0")), Some(&in_s0));
    assert_eq!(data.type_alias_scopes.get(&key("A@s1")), Some(&in_s1));
    assert_eq!(data.class_scopes.get(&key("C@s1")), Some(&in_s1));
}

#[test]
fn the_same_name_in_different_namespaces_has_different_scopes() {
    let data = collect("namespace A { interface X {} }\nnamespace B { interface X {} }");
    let (in_a, in_b) = (interface_scope(&data, "A.X").unwrap(), interface_scope(&data, "B.X").unwrap());
    assert_eq!(in_a, &scope(&[(ScopeKind::Namespace, 0)]));
    assert_eq!(in_b, &scope(&[(ScopeKind::Namespace, 1)]));
    assert_ne!(in_a, in_b);
}

#[test]
fn the_same_name_at_module_level_and_in_a_namespace_has_different_scopes() {
    let data = collect("type X = string;\nnamespace N { type X = number; }");
    assert_ne!(data.type_alias_scopes[&key("X")], data.type_alias_scopes[&key("N.X")]);
}

#[test]
fn sibling_blocks_isolate_same_named_aliases_enums_and_classes() {
    let data = collect(
        "type X = string; enum E { M = 0 } class C {}\n\
         { type X = number; enum E { A = 1 } class C {} }\n\
         { type X = boolean; enum E { B = 2 } class C {} }",
    );
    let mut alias_scopes: Vec<(&str, &DeclarationScope)> =
        data.type_alias_scopes.iter().map(|(k, s)| (k.as_str(), s)).collect();
    alias_scopes.sort_by_key(|(k, _)| *k);
    assert_eq!(
        alias_scopes,
        [
            ("/test/scopes.tsx:X", &DeclarationScope::default()),
            ("/test/scopes.tsx:X@b0", &scope(&[(ScopeKind::Block, 0)])),
            ("/test/scopes.tsx:X@b1", &scope(&[(ScopeKind::Block, 1)])),
        ]
    );

    let mut enum_scopes: Vec<(&str, &DeclarationScope)> =
        data.enum_declarations.iter().map(|(k, s)| (k.as_str(), s)).collect();
    enum_scopes.sort_by_key(|(k, _)| *k);
    assert_eq!(
        enum_scopes,
        [
            ("/test/scopes.tsx:E", &DeclarationScope::default()),
            ("/test/scopes.tsx:E@b0", &scope(&[(ScopeKind::Block, 0)])),
            ("/test/scopes.tsx:E@b1", &scope(&[(ScopeKind::Block, 1)])),
        ]
    );

    let mut class_scopes: Vec<(&str, &DeclarationScope)> =
        data.class_scopes.iter().map(|(k, s)| (k.as_str(), s)).collect();
    class_scopes.sort_by_key(|(k, _)| *k);
    assert_eq!(
        class_scopes,
        [
            ("/test/scopes.tsx:C", &DeclarationScope::default()),
            ("/test/scopes.tsx:C@b0", &scope(&[(ScopeKind::Block, 0)])),
            ("/test/scopes.tsx:C@b1", &scope(&[(ScopeKind::Block, 1)])),
        ]
    );
}

#[test]
fn a_local_interface_beside_a_module_level_one_is_an_entry_of_its_own() {
    let data = collect("interface X { a: string }\nfunction f() { interface X { b: string } }");
    let mut scopes: Vec<(&str, &DeclarationScope)> =
        data.interfaces.iter().map(|(key, interface)| (key.as_str(), &interface.scope)).collect();
    scopes.sort_by_key(|(key, _)| *key);
    assert_eq!(
        scopes,
        [
            ("/test/scopes.tsx:X", &DeclarationScope::default()),
            ("/test/scopes.tsx:X@f0", &scope(&[(ScopeKind::FunctionBody, 0)])),
        ]
    );
}

#[test]
fn a_local_enum_is_collected_under_its_scoped_key() {
    let data = collect("function f() { enum E { X } }\n{ enum F { Y } }\nswitch (z) { case 1: enum G { Z } break; }");
    let mut scopes: Vec<(&str, &DeclarationScope)> =
        data.enum_declarations.iter().map(|(k, s)| (k.as_str(), s)).collect();
    scopes.sort_by_key(|(k, _)| *k);
    assert_eq!(
        scopes,
        [
            ("/test/scopes.tsx:E@f0", &scope(&[(ScopeKind::FunctionBody, 0)])),
            ("/test/scopes.tsx:F@b1", &scope(&[(ScopeKind::Block, 1)])),
            ("/test/scopes.tsx:G@s2", &scope(&[(ScopeKind::SwitchCase, 2)])),
        ]
    );
}

#[test]
fn an_alias_the_extractor_synthesizes_has_no_scope() {
    let data = collect("export const B = (props: { a: string }) => <div />;");
    assert!(!data.type_aliases.is_empty(), "the inline props type is synthesized as an alias");
    assert!(data.type_alias_scopes.is_empty(), "got {:?}", data.type_alias_scopes);
}
