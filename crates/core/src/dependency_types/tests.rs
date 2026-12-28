use camino::{Utf8Path, Utf8PathBuf};

use super::*;
use crate::pipeline::{PipelineOptions, extract};

/// A project with an installed package `ui-kit` whose types re-export through `export *`, a namespace re-export, a
/// star-export cycle, an enum and a component; a Radix-shaped `dialog-kit` exporting components under local aliases;
/// a JavaScript-only package; and `class-variance-authority`'s real `VariantProps` declaration.
fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, Utf8PathBuf) {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
    let base: &[(&str, &str)] = &[
        ("node_modules/ui-kit/package.json", r#"{ "name": "ui-kit", "version": "1.0.0", "types": "dist/index.d.ts" }"#),
        (
            "node_modules/ui-kit/dist/index.d.ts",
            "export * from './button';\nexport * from './cycle-a';\nexport * as Tokens from './tokens';\n\
             export { Tone } from './enum';\n",
        ),
        (
            "node_modules/ui-kit/dist/button.d.ts",
            "import * as React from 'react';\nimport type { Size } from './tokens';\n\
             export interface ButtonProps { size?: Size; label: string }\n\
             export declare const Button: React.ForwardRefExoticComponent<ButtonProps>;\n",
        ),
        ("node_modules/ui-kit/dist/tokens.d.ts", "export type Size = 'sm' | 'md' | 'lg';\nexport type Gap = number;\n"),
        ("node_modules/ui-kit/dist/cycle-a.d.ts", "export * from './cycle-b';\nexport type A = string;\n"),
        ("node_modules/ui-kit/dist/cycle-b.d.ts", "export * from './cycle-a';\nexport type B = boolean;\n"),
        ("node_modules/ui-kit/dist/enum.d.ts", "export declare enum Tone { Info = \"info\", Warn = \"warn\" }\n"),
        (
            "node_modules/dialog-kit/package.json",
            r#"{ "name": "dialog-kit", "version": "1.0.0", "types": "dist/index.d.ts" }"#,
        ),
        (
            "node_modules/dialog-kit/dist/index.d.ts",
            "import * as React from 'react';\n\
             interface DialogContentProps { forceMount?: true; onEscapeKeyDown?: (event: KeyboardEvent) => void }\n\
             declare const DialogContent: React.ForwardRefExoticComponent<DialogContentProps>;\n\
             export { DialogContent as Content, DialogContent, type DialogContentProps };\n",
        ),
        ("node_modules/plain-js/package.json", r#"{ "name": "plain-js", "version": "1.0.0", "main": "index.js" }"#),
        ("node_modules/plain-js/index.js", "module.exports = {};\n"),
        (
            "node_modules/class-variance-authority/package.json",
            r#"{ "name": "class-variance-authority", "version": "0.7.0", "types": "dist/index.d.ts" }"#,
        ),
        (
            "node_modules/class-variance-authority/dist/index.d.ts",
            "type OmitUndefined<T> = T extends undefined ? never : T;\n\
             export type VariantProps<Component extends (...args: any) => any> = \
             Omit<OmitUndefined<Parameters<Component>[0]>, \"class\" | \"className\">;\n\
             export declare const cva: (base?: string, config?: unknown) => (props?: unknown) => string;\n",
        ),
    ];
    for (path, body) in base.iter().chain(files) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    (tmp, root)
}

fn options(root: &Utf8Path, load: bool) -> PipelineOptions {
    PipelineOptions {
        src_dirs: vec![root.join("src")],
        cache_dir: Some(root.join("cache")),
        load_dependencies: load,
        // The expanded view (ADR 0028 relevance 'all'): every resolved prop is a row.
        collapse_inherited_props: crate::pipeline::CollapseInheritedProps::None,
        ..Default::default()
    }
}

fn prop_types(output: &crate::types::ExtractionOutput, component: &str) -> Vec<(String, String)> {
    output.components[component].props.values().map(|p| (p.name.clone(), p.prop_type.raw_string())).collect()
}

#[test]
fn extract_selects_an_imported_discriminated_member_through_an_optional_array() {
    let (_tmp, root) = project(&[
        ("node_modules/menu-kit/package.json", r#"{ "name": "menu-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        (
            "node_modules/menu-kit/index.d.ts",
            "export interface SubMenuType { type?: 'submenu'; disabled?: boolean; title?: string; children: ItemType[] }\n\
             export interface MenuItemType { type?: 'item'; extra?: number }\n\
             export type ItemType = SubMenuType | MenuItemType | null;\n\
             export interface MenuProps { items?: ItemType[] }\n",
        ),
        (
            "src/SubMenu.tsx",
            "import type { MenuProps } from 'menu-kit';\n\
             type Item = NonNullable<NonNullable<MenuProps['items']>[number]>;\n\
             type RcSubMenu = Extract<Item, { type?: 'submenu' }>;\n\
             interface SubMenuProps extends Omit<RcSubMenu, 'children' | 'title'> { title?: string; icon?: string }\n\
             export function SubMenu(props: SubMenuProps) { return null; }\n",
        ),
    ]);

    let output = extract(&options(&root, true));
    assert_eq!(
        prop_types(&output, "SubMenu"),
        [
            ("disabled".into(), "boolean".into()),
            ("icon".into(), "string".into()),
            ("title".into(), "string".into()),
            ("type".into(), "\"submenu\"".into()),
        ]
    );
    assert!(output.diagnostics.iter().all(|diag| !diag.message.contains("Cannot determine the object members")));
}

#[test]
fn undecidable_extract_filter_emits_a_diagnostic() {
    let (_tmp, root) = project(&[(
        "src/Items.tsx",
        "interface Known { type?: 'submenu'; known?: string }\n\
         interface Unknown { type?: any; unknown?: string }\n\
         type Selected = Extract<Known | Unknown, { type?: 'submenu' }>;\n\
         interface Props extends Selected { own?: boolean }\n\
         export function Items(props: Props) { return null; }\n",
    )]);

    let output = extract(&options(&root, false));
    assert_eq!(prop_types(&output, "Items"), [("own".into(), "boolean".into())]);
    assert!(output.diagnostics.iter().any(|diag| {
        diag.code == crate::types::DiagnosticCode::OpaqueType
            && diag.message.contains("Cannot determine the object members selected by 'Extract'")
    }));
}

fn demand(root: &Utf8Path, specifier: &str, name: &str) -> Demand {
    Demand { from: root.join("src/Badge.tsx"), specifier: specifier.into(), name: name.into() }
}

const BADGE: &str = "import type { ButtonProps, B, Tokens, Tone } from 'ui-kit';\nimport { Button } from 'ui-kit';\n\
    import * as React from 'react';\n\
    export function Badge(props: ButtonProps & { b?: B; gap?: Tokens.Gap; tone?: Tone }) { return null; }\n\
    export function Wrapped(props: React.ComponentProps<typeof Button>) { return null; }\n";

#[test]
fn component_props_reads_an_imported_callable_declaration() {
    let (_tmp, root) = project(&[
        (
            "node_modules/callable-kit/package.json",
            r#"{ "name": "callable-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        (
            "node_modules/callable-kit/index.d.ts",
            "import * as React from 'react';\n\
             export interface TabProps { id: string; disabled?: boolean }\n\
             export declare const Tab: (props: TabProps & React.RefAttributes<HTMLDivElement>) => React.ReactElement | null;\n",
        ),
        (
            "src/Tabs.tsx",
            "import * as React from 'react';\nimport { Tab as TabPrimitive } from 'callable-kit';\n\
             export function TabsTrigger(props: React.ComponentProps<typeof TabPrimitive>) { return null; }\n",
        ),
    ]);

    let output = extract(&options(&root, true));

    assert_eq!(
        prop_types(&output, "TabsTrigger"),
        [("disabled".into(), "boolean".into()), ("id".into(), "string".into()), ("ref".into(), "Ref".into())]
    );
}

#[test]
fn component_props_reads_a_declared_component_member_of_an_imported_value() {
    let (_tmp, root) = project(&[
        (
            "node_modules/combo-kit/package.json",
            r#"{ "name": "combo-kit", "version": "1.0.0", "types": "es/index.d.ts" }"#,
        ),
        ("node_modules/combo-kit/es/index.d.ts", "import Combo from './Combo';\nexport default Combo;\n"),
        (
            "node_modules/combo-kit/es/Combo.d.ts",
            "import * as React from 'react';\nimport Group from './Group';\n\
             interface Compounded<P> extends React.FC<P> { Group: typeof Group }\n\
             declare const Combo: Compounded<{ id?: string }>;\n\
             export default Combo;\n",
        ),
        (
            "node_modules/combo-kit/es/Group.d.ts",
            "import * as React from 'react';\n\
             export interface GroupProps { items?: string[]; disabled?: boolean }\n\
             declare const Group: React.FC<GroupProps>;\n\
             export default Group;\n",
        ),
        (
            "src/Group.tsx",
            "import * as React from 'react';\nimport Combo from 'combo-kit';\n\
             export function Group(props: React.ComponentProps<typeof Combo.Group>) { return null; }\n\
             type GetProps<T extends React.ComponentType<any> | object> =\n\
               T extends React.Context<infer CP> ? CP :\n\
               T extends React.ComponentType<infer P> ? P :\n\
               T extends object ? T : never;\n\
             interface WrappedProps extends Omit<GetProps<typeof Combo.Group>, 'disabled'> { own?: boolean }\n\
             export function Wrapped(props: WrappedProps) { return null; }\n",
        ),
    ]);

    let output = extract(&options(&root, true));
    assert_eq!(
        prop_types(&output, "Group"),
        [("disabled".into(), "boolean".into()), ("items".into(), "string[]".into())]
    );
    assert_eq!(prop_types(&output, "Wrapped"), [("items".into(), "string[]".into()), ("own".into(), "boolean".into())]);
}

#[test]
fn a_package_type_named_only_by_a_factory_callback_annotation_is_loaded() {
    let (_tmp, root) = project(&[
        ("node_modules/ext-kit/package.json", r#"{ "name": "ext-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/ext-kit/index.d.ts", "export interface ExternalProps { size?: 'S' | 'M'; label: string }\n"),
        (
            "src/Widget.tsx",
            "import type { ExternalProps } from 'ext-kit';\n\
             import type { FC } from 'react';\n\
             declare function make<P>(tag: string, render: (props: P) => unknown): FC<{ id?: string }>;\n\
             export const Widget = make('div', (props: ExternalProps) => <div />);\n",
        ),
    ]);

    let output = extract(&options(&root, true));
    assert_eq!(
        prop_types(&output, "Widget"),
        [("id".into(), "string".into()), ("label".into(), "string".into()), ("size".into(), "\"S\" | \"M\"".into()),]
    );
}

#[test]
fn component_props_reads_a_call_signature_in_an_imported_namespace() {
    let (_tmp, root) = project(&[
        ("node_modules/call-kit/package.json", r#"{ "name": "call-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/call-kit/index.d.ts", "import * as Menu from './menu';\nexport { Menu as Menubar };\n"),
        (
            "node_modules/call-kit/menu.d.ts",
            "import * as react_jsx_runtime from 'react/jsx-runtime';\n\
             type ScopedProps<P> = P & { __scopeMenubar?: string };\n\
             interface MenuProps { value?: string; children?: string }\n\
             declare const Menu: { (props: ScopedProps<MenuProps>): react_jsx_runtime.JSX.Element; displayName: string };\n\
             export { Menu };\n",
        ),
        (
            "src/Menubar.tsx",
            "import * as React from 'react';\nimport { Menubar as Primitive } from 'call-kit';\n\
             export function MenubarMenu(props: React.ComponentProps<typeof Primitive.Menu>) { return null; }\n",
        ),
    ]);

    let output = extract(&options(&root, true));
    assert_eq!(
        prop_types(&output, "MenubarMenu"),
        [
            ("__scopeMenubar".into(), "string".into()),
            ("children".into(), "string".into()),
            ("value".into(), "string".into()),
        ]
    );
}

#[test]
fn component_props_reads_a_generic_callable_with_imported_react_element() {
    let (_tmp, root) = project(&[
        (
            "node_modules/callable-kit/package.json",
            r#"{ "name": "callable-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        (
            "node_modules/callable-kit/index.d.ts",
            "import * as React from 'react';\nimport { ReactElement } from 'react';\n\
             export interface MenuProps<T> { id: string; value?: T }\n\
             export declare const Menu: <T>(props: MenuProps<T> & React.RefAttributes<HTMLDivElement>) => ReactElement | null;\n",
        ),
        (
            "src/Menu.tsx",
            "import * as React from 'react';\nimport { Menu as MenuPrimitive } from 'callable-kit';\n\
             export function Menu(props: React.ComponentProps<typeof MenuPrimitive>) { return null; }\n",
        ),
    ]);

    let output = extract(&options(&root, true));

    assert_eq!(
        prop_types(&output, "Menu"),
        [("id".into(), "string".into()), ("ref".into(), "Ref".into()), ("value".into(), "unknown".into())]
    );
    assert!(output.diagnostics.iter().all(|d| !d.message.contains("Cannot resolve type 'T'")));
}

#[test]
fn component_props_reads_a_lowercase_dependency_value_exported_as_a_component() {
    let (_tmp, root) = project(&[
        (
            "node_modules/callable-kit/package.json",
            r#"{ "name": "callable-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        (
            "node_modules/callable-kit/index.d.ts",
            "import * as React from 'react';\n\
             interface CommandProps { asChild?: boolean; label?: string }\n\
             declare const pkg: React.ForwardRefExoticComponent<CommandProps & { loop?: boolean } & React.RefAttributes<HTMLDivElement>> & { Item: React.ForwardRefExoticComponent<{ value: string }> };\n\
             declare const Command: React.ForwardRefExoticComponent<{ rootOnly?: number }>;\n\
             export { pkg as Command, Command as CommandRoot };\n",
        ),
        (
            "src/Command.tsx",
            "import * as React from 'react';\nimport { Command as CommandPrimitive } from 'callable-kit';\n\
             export function Command(props: React.ComponentProps<typeof CommandPrimitive>) { return null; }\n\
             export function CommandItem(props: React.ComponentProps<typeof CommandPrimitive.Item>) { return null; }\n",
        ),
    ]);

    let output = extract(&options(&root, true));

    assert_eq!(
        prop_types(&output, "Command"),
        [("asChild".into(), "boolean".into()), ("label".into(), "string".into()), ("loop".into(), "boolean".into())]
    );
    assert_eq!(prop_types(&output, "CommandItem"), [("value".into(), "string".into())]);
}

#[test]
fn component_props_reads_members_of_a_declared_component_namespace() {
    let (_tmp, root) = project(&[
        (
            "node_modules/drawer-kit/package.json",
            r#"{ "name": "drawer-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        (
            "node_modules/drawer-kit/index.d.ts",
            "import * as React from 'react';\n\
             interface RootProps<T> { open?: boolean; title: string; value?: T }\n\
             declare function Root<T>(props: RootProps<T>): React.JSX.Element;\n\
             export declare const Drawer: { Root: typeof Root; Trigger: React.ForwardRefExoticComponent<{ disabled?: boolean }> };\n",
        ),
        (
            "src/Drawer.tsx",
            "import * as React from 'react';\nimport { Drawer as Primitive } from 'drawer-kit';\n\
             export function DrawerRoot(props: React.ComponentProps<typeof Primitive.Root>) { return null; }\n\
             export function DrawerTrigger(props: React.ComponentProps<typeof Primitive.Trigger>) { return null; }\n",
        ),
    ]);

    let output = extract(&options(&root, true));

    assert_eq!(
        prop_types(&output, "DrawerRoot"),
        [("open".into(), "boolean".into()), ("title".into(), "string".into()), ("value".into(), "unknown".into())]
    );
    assert_eq!(prop_types(&output, "DrawerTrigger"), [("disabled".into(), "boolean".into())]);
    assert!(output.diagnostics.iter().all(|d| !d.message.contains("Cannot resolve type 'T'")));
}

#[test]
fn component_props_reads_forward_ref_with_renamed_react_namespace() {
    let (_tmp, root) = project(&[
        ("node_modules/otp-kit/package.json", r#"{ "name": "otp-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        (
            "node_modules/otp-kit/index.d.ts",
            "import * as React$1 from 'react';\n\
             interface OTPProps { maxLength: number; value?: string }\n\
             export declare const OTPInput: React$1.ForwardRefExoticComponent<OTPProps & React$1.RefAttributes<HTMLInputElement>>;\n",
        ),
        (
            "src/OTP.tsx",
            "import * as React from 'react';\nimport { OTPInput } from 'otp-kit';\n\
             export function InputOTP(props: React.ComponentProps<typeof OTPInput>) { return null; }\n",
        ),
    ]);
    let output = extract(&options(&root, true));
    assert_eq!(
        prop_types(&output, "InputOTP"),
        [("maxLength".into(), "number".into()), ("value".into(), "string".into())]
    );
}

#[test]
fn component_props_reads_memoized_callable_dependency() {
    let (_tmp, root) = project(&[
        (
            "node_modules/markdown-kit/package.json",
            r#"{ "name": "markdown-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        (
            "node_modules/markdown-kit/index.d.ts",
            "import * as react from 'react';\n\
             interface MarkdownProps { children: string; streaming?: boolean }\n\
             export declare const Markdown: react.MemoExoticComponent<(props: MarkdownProps) => react.JSX.Element>;\n",
        ),
        (
            "src/Markdown.tsx",
            "import * as React from 'react';\nimport { Markdown as Primitive } from 'markdown-kit';\n\
             export function Markdown(props: React.ComponentProps<typeof Primitive>) { return null; }\n",
        ),
    ]);
    let output = extract(&options(&root, true));
    assert_eq!(
        prop_types(&output, "Markdown"),
        [("children".into(), "string".into()), ("streaming".into(), "boolean".into())]
    );
}

#[test]
fn package_types_resolve_through_star_exports_cycles_and_namespaces_and_the_value_index() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);

    let output = extract(&options(&root, true));

    assert_eq!(output.components.keys().collect::<Vec<_>>(), ["Badge", "Wrapped"], "no dependency component leaks");
    assert_eq!(output.enums, Default::default(), "no dependency enum leaks");
    assert_eq!(
        prop_types(&output, "Badge"),
        [
            ("b".into(), "boolean".into()),
            ("gap".into(), "number".into()),
            ("label".into(), "string".into()),
            ("size".into(), "\"sm\" | \"md\" | \"lg\"".into()),
            ("tone".into(), "\"info\" | \"warn\"".into()),
        ]
    );
    assert_eq!(
        prop_types(&output, "Wrapped"),
        [("label".into(), "string".into()), ("size".into(), "\"sm\" | \"md\" | \"lg\"".into())]
    );
}

#[test]
fn component_props_of_a_namespace_member_resolve_through_a_local_export_alias() {
    let source = "import * as DialogPrimitive from 'dialog-kit';\nimport * as React from 'react';\n\
        export function DialogContent(props: React.ComponentProps<typeof DialogPrimitive.Content>) { return null; }\n";
    let (_tmp, root) = project(&[("src/Dialog.tsx", source)]);

    let output = extract(&options(&root, true));

    assert_eq!(output.components.keys().collect::<Vec<_>>(), ["DialogContent"]);
    assert_eq!(
        prop_types(&output, "DialogContent"),
        [("forceMount".into(), "true".into()), ("onEscapeKeyDown".into(), "(event: KeyboardEvent) => void".into())]
    );
}

#[test]
fn without_the_flag_package_types_stay_unresolved() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);

    let output = extract(&options(&root, false));

    assert_eq!(
        prop_types(&output, "Badge"),
        [("b".into(), "B".into()), ("gap".into(), "Tokens.Gap".into()), ("tone".into(), "Tone".into())]
    );
}

/// cva's `VariantProps` is `Omit<OmitUndefined<Parameters<C>[0]>, …>`, which needs inference: loaded, it evaluates to
/// nothing, so the shortcut stands in for it (precedence).
#[test]
fn a_shortcut_stands_in_for_a_loaded_declaration_that_evaluates_to_nothing() {
    let source = "import { cva, type VariantProps } from 'class-variance-authority';\n\
        const variants = cva('', { variants: { intent: { primary: '', danger: '' } } });\n\
        export function Pill(props: VariantProps<typeof variants>) { return null; }\n";
    let (_tmp, root) = project(&[("src/Pill.tsx", source)]);

    let off = extract(&options(&root, false));
    let on = extract(&options(&root, true));

    assert_eq!(prop_types(&on, "Pill"), prop_types(&off, "Pill"));
    assert_eq!(prop_types(&on, "Pill"), [("intent".into(), "\"primary\" | \"danger\" | null".into())]);
}

/// The same fallback where `VariantProps<…>` is a member of an intersection (shadcn's `Button`): the alias is expanded
/// where it is written, a sibling of the props-chain path above, and gives way to the shortcut the same way.
#[test]
fn a_shortcut_stands_in_for_an_evaluated_to_nothing_declaration_inside_an_intersection() {
    let source = "import { cva, type VariantProps } from 'class-variance-authority';\n\
        const variants = cva('', { variants: { intent: { primary: '', danger: '' } } });\n\
        export function Pill(props: VariantProps<typeof variants> & { asChild?: boolean }) { return null; }\n";
    let (_tmp, root) = project(&[("src/Pill.tsx", source)]);

    let off = extract(&options(&root, false));
    let on = extract(&options(&root, true));

    assert_eq!(prop_types(&on, "Pill"), prop_types(&off, "Pill"));
    assert_eq!(
        prop_types(&on, "Pill"),
        [("asChild".into(), "boolean".into()), ("intent".into(), "\"primary\" | \"danger\" | null".into())]
    );
    assert_eq!(on.diagnostics, off.diagnostics);
}

/// Radix's `Primitive`: `declare const Primitive: Primitives`, a mapped type over `(typeof NODES)[number]` whose value
/// is an interface extending `ForwardRefExoticComponent<PrimitivePropsWithRef<E>>`. `typeof Primitive.div` has the
/// props of that component with `E` bound to `"div"`.
#[test]
fn component_props_of_a_member_of_a_value_with_a_mapped_type_bind_the_key() {
    let (_tmp, root) = project(&[
        ("node_modules/prim-kit/package.json", r#"{ "name": "prim-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        (
            "node_modules/prim-kit/index.d.ts",
            "import * as React from 'react';\n\
             declare const NODES: readonly [\"a\", \"div\"];\n\
             type Primitives = { [E in (typeof NODES)[number]]: PrimitiveForwardRefComponent<E> };\n\
             type PrimitivePropsWithRef<E extends React.ElementType> = Own<E> & { asChild?: boolean };\n\
             interface Own<E> { tag?: E }\n\
             interface PrimitiveForwardRefComponent<E extends React.ElementType> \
             extends React.ForwardRefExoticComponent<PrimitivePropsWithRef<E>> {}\n\
             declare const Primitive: Primitives;\n\
             export { Primitive };\n",
        ),
        (
            "src/Box.tsx",
            "import { Primitive } from 'prim-kit';\nimport * as React from 'react';\n\
             export function Box(props: React.ComponentProps<typeof Primitive.div> & { extra?: number }) { return null; }\n",
        ),
    ]);

    let on = extract(&options(&root, true));

    assert_eq!(
        prop_types(&on, "Box"),
        [("asChild".into(), "boolean".into()), ("extra".into(), "number".into()), ("tag".into(), "\"div\"".into())]
    );
}

/// antd's `ComponentProps<typeof RcTooltip>`: the package's default export is an imported component re-exported as
/// the default, declared as `declare const Tooltip: ForwardRefExoticComponent<TooltipProps & RefAttributes<R>>`.
#[test]
fn component_props_of_a_default_exported_package_component_resolve_through_its_barrel() {
    let (_tmp, root) = project(&[
        ("node_modules/tip-kit/package.json", r#"{ "name": "tip-kit", "version": "1.0.0", "types": "es/index.d.ts" }"#),
        ("node_modules/tip-kit/es/index.d.ts", "import Tooltip from './Tooltip';\nexport default Tooltip;\n"),
        (
            "node_modules/tip-kit/es/Tooltip.d.ts",
            "import * as React from 'react';\n\
             export interface TooltipProps { overlay: string; visible?: boolean }\n\
             declare const Tooltip: React.ForwardRefExoticComponent<TooltipProps & React.RefAttributes<HTMLDivElement>>;\n\
             export default Tooltip;\n",
        ),
        (
            "src/Tip.tsx",
            "import RcTooltip from 'tip-kit';\nimport * as React from 'react';\n\
             export function Tip(props: React.ComponentProps<typeof RcTooltip> & { extra?: number }) { return null; }\n",
        ),
    ]);

    let on = extract(&options(&root, true));

    assert_eq!(
        prop_types(&on, "Tip"),
        [("extra".into(), "number".into()), ("overlay".into(), "string".into()), ("visible".into(), "boolean".into())]
    );
    // The test project has no `react` or `typescript`; nothing else is unresolved.
    assert!(
        on.diagnostics.iter().all(|d| d.message.contains("'react'") || d.message.contains("'typescript'")),
        "{:?}",
        on.diagnostics
    );
}

/// `export const HiddenInput = Ark.HiddenInput` documents the imported component's props when its package is loaded,
/// and is left out when it isn't (there is nothing to show).
#[test]
fn a_member_alias_of_an_imported_component_takes_that_components_props() {
    let (_tmp, root) = project(&[
        ("node_modules/ark-kit/package.json", r#"{ "name": "ark-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        (
            "node_modules/ark-kit/index.d.ts",
            "import * as React from 'react';\n\
             export interface HiddenInputProps { asChild?: boolean; name?: string }\n\
             export declare const HiddenInput: React.ForwardRefExoticComponent<HiddenInputProps>;\n",
        ),
        (
            "src/Checkbox.tsx",
            "import * as Ark from 'ark-kit';\nexport const CheckboxHiddenInput = Ark.HiddenInput;\nexport const lower = Ark.hidden;\n",
        ),
    ]);

    let on = extract(&options(&root, true));
    let off = extract(&options(&root, false));

    assert_eq!(
        prop_types(&on, "CheckboxHiddenInput"),
        [("asChild".into(), "boolean".into()), ("name".into(), "string".into())]
    );
    assert_eq!(on.components["CheckboxHiddenInput"].detected_by, crate::types::DetectionRule::ImportedMemberAlias);
    assert_eq!(off.components.keys().collect::<Vec<_>>(), Vec::<&String>::new());
}

/// A loaded declaration that resolves wins over a shortcut of the same name (precedence); without it, the shortcut (an
/// HTML layer for the element) is the fallback.
#[test]
fn a_loaded_declaration_wins_over_a_shortcut_of_the_same_name() {
    let (_tmp, root) = project(&[
        (
            "node_modules/style-kit/package.json",
            r#"{ "name": "style-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        ("node_modules/style-kit/index.d.ts", "export interface HTMLChakraProps<T> { tone?: \"calm\" | \"loud\" }\n"),
        (
            "src/Panel.tsx",
            "import type { HTMLChakraProps } from 'style-kit';\n\
             export interface PanelProps extends HTMLChakraProps<'div'> { label: string }\n\
             export function Panel(props: PanelProps) { return null; }\n",
        ),
    ]);

    let on = extract(&options(&root, true));
    let off = extract(&options(&root, false));

    assert_eq!(
        prop_types(&on, "Panel"),
        [("label".into(), "string".into()), ("tone".into(), "\"calm\" | \"loud\"".into())]
    );
    assert_eq!(prop_types(&off, "Panel"), [("label".into(), "string".into())]);
    let layers: Vec<Option<&str>> =
        off.components["Panel"].inheritance.iter().map(|layer| layer.html_element.as_deref()).collect();
    assert_eq!(layers, [Some("div")]);
}

/// `@types/react`'s shape around `CSSProperties`: a UMD namespace whose interface extends csstype's, which it imports.
const REACT_WITH_CSSTYPE: [(&str, &str); 4] = [
    (
        "node_modules/@types/react/package.json",
        r#"{ "name": "@types/react", "version": "19.0.0", "types": "index.d.ts" }"#,
    ),
    (
        "node_modules/@types/react/index.d.ts",
        "import * as CSS from 'csstype';\nexport = React;\nexport as namespace React;\n\
         declare namespace React {\n  interface CSSProperties extends CSS.Properties<string | number> {}\n}\n",
    ),
    ("node_modules/csstype/package.json", r#"{ "name": "csstype", "version": "3.1.3", "types": "index.d.ts" }"#),
    (
        "node_modules/csstype/index.d.ts",
        "export interface StandardLonghandProperties<TLength = (string & {}) | 0> {\n\
           zIndex?: Property.ZIndex | undefined;\n  width?: Property.Width<TLength> | undefined;\n}\n\
         export interface Properties<TLength = (string & {}) | 0> extends StandardLonghandProperties<TLength> {}\n\
         type Globals = \"inherit\" | \"initial\";\n\
         export namespace Property {\n  export type ZIndex = Globals | \"auto\" | (number & {});\n\
           export type Width<TLength = (string & {}) | 0> = Globals | TLength | \"auto\";\n}\n",
    ),
];
const CSS_Z_INDEX: &str = "\"inherit\" | \"initial\" | \"auto\" | number";
const CSS_WIDTH: &str = "\"inherit\" | \"initial\" | string | number | \"auto\"";

/// `React.CSSProperties["zIndex"]` reads csstype's declaration, which React imports, when dependencies are loaded, with
/// or without an import of React (its UMD global); without them, a shortcut answers.
#[test]
fn a_member_of_a_react_type_reads_what_react_imports_when_dependencies_load() {
    let box_source = "import * as React from 'react';\n\
        export function Box(props: { z?: React.CSSProperties['zIndex']; w?: React.CSSProperties['width'] }) { return null; }\n";
    let umd_source = "export function Umd(props: { z?: React.CSSProperties['zIndex'] }) { return null; }\n";
    let mut files = REACT_WITH_CSSTYPE.to_vec();
    files.extend([("src/Box.tsx", box_source), ("src/Umd.tsx", umd_source)]);
    let (_tmp, root) = project(&files);

    let on = extract(&options(&root, true));
    let off = extract(&options(&root, false));

    let (z_index, width) = (CSS_Z_INDEX, CSS_WIDTH);
    assert_eq!(prop_types(&on, "Box"), [("w".into(), width.into()), ("z".into(), z_index.into())]);
    assert_eq!(prop_types(&on, "Umd"), [("z".into(), z_index.into())]);
    assert_eq!(prop_types(&off, "Box"), [("w".into(), "string | number".into()), ("z".into(), "number".into())]);
    assert_eq!(prop_types(&off, "Umd"), [("z".into(), "number".into())]);
}

/// `z.infer<typeof schema>` indexes the type of a runtime value, which no static reading evaluates: it keeps its name
/// whether or not zod's declaration is loaded, as TypeScript prints it, while one over a declared type still expands.
#[test]
fn an_alias_over_an_unevaluable_indexed_access_keeps_its_name() {
    let source = "import * as z from 'zod';\nimport * as React from 'react';\n\
        const schema = z.object({ id: 1 });\n\
        interface Parsed { _output: { id: number } }\n\
        export function Row(props: { item: z.infer<typeof schema>; items: z.infer<typeof schema>[]; parsed: z.infer<Parsed> }) { return null; }\n";
    let (_tmp, root) = project(&[
        ("node_modules/zod/package.json", r#"{ "name": "zod", "version": "3.23.8", "types": "index.d.ts" }"#),
        (
            "node_modules/zod/index.d.ts",
            "export interface ZodType<Output = any> { readonly _output: Output }\n\
             export declare function object<T>(shape: T): ZodType<T>;\n\
             export type infer<T extends { _output: unknown }> = T[\"_output\"];\n",
        ),
        ("src/Row.tsx", source),
    ]);

    let off = extract(&options(&root, false));
    let on = extract(&options(&root, true));

    assert_eq!(
        prop_types(&on, "Row"),
        [
            ("item".into(), "z.infer<typeof schema>".into()),
            ("items".into(), "z.infer<typeof schema>[]".into()),
            ("parsed".into(), "{ id: number }".into()),
        ]
    );
    assert_eq!(prop_types(&off, "Row")[..2], prop_types(&on, "Row")[..2]);
}

#[test]
fn custom_conditions_from_the_governing_tsconfig_pick_the_export_target() {
    let files: &[(&str, &str)] = &[
        ("tsconfig.json", "{ \"compilerOptions\": { \"customConditions\": [\"source\"] } }\n"),
        (
            "node_modules/cond-pkg/package.json",
            r#"{ "name": "cond-pkg", "version": "1.0.0", "exports": { ".": { "source": "./src/index.ts", "types": "./dist/index.d.ts" } } }"#,
        ),
        ("node_modules/cond-pkg/src/index.ts", "export interface CondProps { fromSource: string }\n"),
        ("node_modules/cond-pkg/dist/index.d.ts", "export interface CondProps { fromDist: string }\n"),
        (
            "src/Cond.tsx",
            "import type { CondProps } from 'cond-pkg';\nexport function Cond(props: CondProps) { return null; }\n",
        ),
    ];
    let (_tmp, root) = project(files);

    let output = extract(&options(&root, true));

    assert_eq!(prop_types(&output, "Cond"), [("fromSource".into(), "string".into())]);
}

/// A re-export hop whose module cannot be resolved is why the name is missing; the package does export it.
#[test]
fn a_demand_blocked_by_an_unresolvable_re_export_hop_records_that_cause() {
    let (_tmp, root) = project(&[
        ("src/Badge.tsx", BADGE),
        ("node_modules/hop-kit/package.json", r#"{ "name": "hop-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        (
            "node_modules/hop-kit/index.d.ts",
            "export { Named } from './gone';\nexport * as Ns from 'not-installed';\nexport * from './stars';\n",
        ),
        ("node_modules/hop-kit/stars.d.ts", "export * from './also-gone';\nexport type Present = string;\n"),
    ]);
    let demands = vec![
        demand(&root, "hop-kit", "Named"),
        demand(&root, "hop-kit", "Ns.X"),
        demand(&root, "hop-kit", "Absent"),
        demand(&root, "hop-kit", "Present"),
    ];

    let layer = load(demands, &options(&root, true), None);

    let src = root.join("src");
    assert_eq!(layer.unresolved_reason(&src, "hop-kit", "Named"), Some(Unresolved::Unresolvable));
    assert_eq!(layer.unresolved_reason(&src, "hop-kit", "Ns.X"), Some(Unresolved::Unresolvable));
    assert_eq!(layer.unresolved_reason(&src, "hop-kit", "Absent"), Some(Unresolved::Unresolvable));
    assert_eq!(layer.unresolved_reason(&src, "hop-kit", "Present"), None);
}

/// `export *` never carries `default`, so a default import that a barrel of only wildcards cannot answer is not
/// exported, whatever the wildcard's own module is.
#[test]
fn a_default_import_is_not_blamed_on_an_unresolvable_wildcard_export() {
    let (_tmp, root) = project(&[
        ("src/Badge.tsx", BADGE),
        ("node_modules/star-kit/package.json", r#"{ "name": "star-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/star-kit/index.d.ts", "export * from './missing';\n"),
    ]);
    let demands = vec![demand(&root, "star-kit", "default"), demand(&root, "star-kit", "Named")];

    let layer = load(demands, &options(&root, true), None);

    let src = root.join("src");
    assert_eq!(layer.unresolved_reason(&src, "star-kit", "default"), Some(Unresolved::NotExported));
    assert_eq!(layer.unresolved_reason(&src, "star-kit", "Named"), Some(Unresolved::Unresolvable));
}

/// An explicit export that resolves but does not hold the name still shadows the wildcards, so the name is not
/// exported rather than blocked by a wildcard's unresolvable module.
#[test]
fn a_wildcard_export_does_not_explain_a_name_an_explicit_re_export_lacks() {
    let (_tmp, root) = project(&[
        ("src/Badge.tsx", BADGE),
        ("node_modules/lack-kit/package.json", r#"{ "name": "lack-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/lack-kit/index.d.ts", "export * from './missing';\nexport { Foo } from './present';\n"),
        ("node_modules/lack-kit/present.d.ts", "export type Other = string;\n"),
    ]);
    let demands = vec![demand(&root, "lack-kit", "Foo")];

    let layer = load(demands, &options(&root, true), None);

    assert_eq!(layer.unresolved_reason(&root.join("src"), "lack-kit", "Foo"), Some(Unresolved::NotExported));
}

/// An explicit export shadows a wildcard one, so a failed explicit hop must not fall through to the wildcard's name.
#[test]
fn a_wildcard_export_does_not_answer_for_a_failed_explicit_re_export_of_the_same_name() {
    let (_tmp, root) = project(&[
        ("src/Badge.tsx", BADGE),
        (
            "node_modules/shadow-kit/package.json",
            r#"{ "name": "shadow-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        (
            "node_modules/shadow-kit/index.d.ts",
            "export { Props } from './gone';\nexport * as Ns from 'not-installed';\nexport * from './legacy';\n",
        ),
        (
            "node_modules/shadow-kit/legacy.d.ts",
            "export interface Props { legacy: string }\nexport interface Ns { x: number }\n",
        ),
    ]);
    let demands = vec![demand(&root, "shadow-kit", "Props"), demand(&root, "shadow-kit", "Ns.x")];

    let layer = load(demands, &options(&root, true), None);

    let index = root.join("node_modules/shadow-kit/index.d.ts");
    assert_eq!(layer.export_of_complete(&index, "Props"), Some(&None));
    assert_eq!(layer.export_of_complete(&index, "Ns.x"), Some(&None));
    let src = root.join("src");
    assert_eq!(layer.unresolved_reason(&src, "shadow-kit", "Props"), Some(Unresolved::Unresolvable));
    assert_eq!(layer.unresolved_reason(&src, "shadow-kit", "Ns.x"), Some(Unresolved::Unresolvable));
}

/// A demand that panics is contained, and its diagnostic reaches the output with the panic text and the demand named.
#[test]
fn a_panic_in_the_dependency_loader_reaches_the_output_as_a_diagnostic() {
    let (_tmp, root) = project(&[(
        "src/Badge.tsx",
        "import type { __DEPENDENCY_PANIC_TEST__ } from 'ui-kit';\n\
         export function Badge(props: { tone?: __DEPENDENCY_PANIC_TEST__ }) { return null; }\n",
    )]);

    let output = extract(&options(&root, true));

    let panics: Vec<_> =
        output.diagnostics.iter().filter(|d| d.code == crate::types::DiagnosticCode::InternalPanic).collect();
    assert_eq!(panics.len(), 1, "{:?}", output.diagnostics);
    assert_eq!(panics[0].message, "dependency demand ui-kit#__DEPENDENCY_PANIC_TEST__ panicked: injected panic");
    assert_eq!(panics[0].severity, crate::types::DiagnosticSeverity::Error);
}

/// A demand that a declaration spawns while it is loaded is contained like a top-level one.
#[test]
fn a_panic_in_a_demand_spawned_by_a_declaration_reaches_the_output_as_a_diagnostic() {
    let (_tmp, root) = project(&[
        ("node_modules/nest-kit/package.json", r#"{ "name": "nest-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        (
            "node_modules/nest-kit/index.d.ts",
            "import type { __DEPENDENCY_PANIC_TEST__ } from 'ui-kit';\n\
             export interface NestProps { tone?: __DEPENDENCY_PANIC_TEST__ }\n",
        ),
        (
            "src/Nest.tsx",
            "import type { NestProps } from 'nest-kit';\nexport function Nest(props: NestProps) { return null; }\n",
        ),
    ]);

    let output = extract(&options(&root, true));

    let panics: Vec<_> =
        output.diagnostics.iter().filter(|d| d.code == crate::types::DiagnosticCode::InternalPanic).collect();
    assert_eq!(panics.len(), 1, "{:?}", output.diagnostics);
    assert_eq!(panics[0].message, "dependency demand ui-kit#__DEPENDENCY_PANIC_TEST__ panicked: injected panic");
}

/// The layer keeps one answer per `(module, name)` for names found through a star-export cycle, loads only declaring
/// files, and records why each demand it could not satisfy failed.
#[test]
fn the_loader_flattens_star_exports_and_cycles_and_records_why_a_demand_failed() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);
    let demands = vec![
        demand(&root, "ui-kit", "B"),
        demand(&root, "ui-kit", "ButtonProps"),
        demand(&root, "ui-kit", "Missing"),
        demand(&root, "not-installed", "X"),
        demand(&root, "plain-js", "Y"),
    ];

    let layer = load(demands, &options(&root, true), None);

    let dist = root.join("node_modules/ui-kit/dist");
    let index = dist.join("index.d.ts");
    assert_eq!(layer.export_of_complete(&index, "B"), Some(&Some((dist.join("cycle-b.d.ts"), "B".into()))));
    assert_eq!(
        layer.export_of_complete(&dist.join("cycle-a.d.ts"), "B"),
        Some(&Some((dist.join("cycle-b.d.ts"), "B".into())))
    );
    assert_eq!(
        layer.export_of_complete(&index, "ButtonProps"),
        Some(&Some((dist.join("button.d.ts"), "ButtonProps".into())))
    );
    // `Missing` was looked for around the cycle, so its answer depended on the walk and was not kept.
    assert_eq!(layer.export_of_complete(&index, "Missing"), None);
    let mut files: Vec<&str> = layer.files.iter().map(std::borrow::Borrow::<str>::borrow).collect();
    files.sort_unstable();
    assert_eq!(
        files,
        [dist.join("button.d.ts").as_str(), dist.join("cycle-b.d.ts").as_str(), dist.join("tokens.d.ts").as_str()]
    );
    let src = root.join("src");
    assert_eq!(layer.unresolved_reason(&src, "ui-kit", "Missing"), Some(Unresolved::NotExported));
    assert_eq!(layer.unresolved_reason(&src, "not-installed", "X"), Some(Unresolved::Unresolvable));
    assert_eq!(layer.unresolved_reason(&src, "plain-js", "Y"), Some(Unresolved::NoTypes));
    assert_eq!(layer.unresolved_reason(&src, "ui-kit", "B"), None);
    // A declaring file enters whole, so its components join the value index even when only a type was demanded.
    assert_eq!(
        layer.component(&dist.join("button.d.ts"), "Button").map(|m| m.props_type_name.as_str()),
        Some("ButtonProps")
    );
}

/// The same demands give the same layer in any order and on any thread count.
#[test]
fn the_loader_is_deterministic_across_demand_order_and_threads() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);
    let names = ["B", "A", "ButtonProps", "Tokens.Gap", "Tone", "Button", "Missing"];
    let snapshot = |reverse: bool, threads: usize| {
        let mut demands: Vec<Demand> = names.iter().map(|name| demand(&root, "ui-kit", name)).collect();
        if reverse {
            demands.reverse();
        }
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
        // No index: each run walks the stubs itself.
        let options = PipelineOptions {
            cache_dir: Some(root.join(format!("cache-{reverse}-{threads}"))),
            ..options(&root, true)
        };
        let layer = pool.install(|| load(demands, &options, None));
        let mut exports: Vec<_> =
            layer.exports.iter().map(|((m, n), found)| (m.clone(), n.clone(), found.clone())).collect();
        exports.sort();
        let mut files: Vec<PathKey> = layer.files.iter().cloned().collect();
        files.sort();
        let mut unresolved: Vec<_> = layer.unresolved.iter().map(|(k, v)| (k.clone(), *v)).collect();
        unresolved.sort();
        (
            exports,
            files,
            unresolved,
            layer.component_mappings.iter().map(|m| m.component_name.clone()).collect::<Vec<_>>(),
        )
    };

    let first = snapshot(false, 1);
    for (reverse, threads) in [(true, 1), (false, 4), (true, 18)] {
        assert_eq!(snapshot(reverse, threads), first, "reverse {reverse}, {threads} threads");
    }
}

/// Flattening a chain keeps the panics its layers contained, since the demands they covered stay unanswered.
#[test]
fn flattening_a_chain_keeps_the_panics_an_earlier_layer_contained() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);
    let options = PipelineOptions { use_cache: false, ..options(&root, true) };
    let mut chained = Arc::new(load(vec![demand(&root, "ui-kit", "__DEPENDENCY_PANIC_TEST__")], &options, None));
    for index in 0..9 {
        chained = Arc::new(load(vec![demand(&root, "ui-kit", &format!("Missing{index}"))], &options, Some(&chained)));
    }

    assert_eq!(chained.depth, 0, "the ninth extension flattened the chain");
    let messages: Vec<_> = chained.panic_diagnostics().into_iter().map(|d| d.message).collect();
    assert_eq!(messages, ["dependency demand ui-kit#__DEPENDENCY_PANIC_TEST__ panicked: injected panic"]);
}

/// The depth limit is the run's own: with `chain_depth` 0 every extension flattens, and a run with the default limit
/// alongside it keeps its chain.
#[test]
fn the_depth_limit_is_each_run_s_own() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);
    let default = PipelineOptions { use_cache: false, ..options(&root, true) };
    let flat = PipelineOptions { chain_depth: 0, ..default.clone() };
    let extend = |options: &PipelineOptions| {
        let first = Arc::new(load(vec![demand(&root, "ui-kit", "B")], options, None));
        load(vec![demand(&root, "ui-kit", "Tone")], options, Some(&first))
    };
    assert_eq!(extend(&flat).depth, 0, "flattened at once");
    assert_eq!(extend(&default).depth, 1, "a chain of two");
}

#[test]
fn chained_layer_and_flatten_resolve_like_one_cold_load() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);
    let options = PipelineOptions { use_cache: false, ..options(&root, true) };
    let names = [
        "B",
        "ButtonProps",
        "Tone",
        "Tokens.Gap",
        "Button",
        "Missing0",
        "Missing1",
        "Missing2",
        "Missing3",
        "Missing4",
        "Missing5",
        "Missing6",
    ];
    let demands: Vec<_> = names.iter().map(|name| demand(&root, "ui-kit", name)).collect();
    let cold = load(demands.clone(), &options, None);
    let mut chained = Arc::new(load(vec![demands[0].clone()], &options, None));
    for next in demands.iter().skip(1) {
        chained = Arc::new(load(vec![next.clone()], &options, Some(&chained)));
    }

    assert_eq!(chained.depth, 2, "the ninth extension flattened the chain");
    assert_eq!(chained.file_count(), cold.file_count());
    assert!(chained.resolves_like(&cold));
    assert!(chained.covers(&demands));
    assert_eq!(chained.missing(&demands), Vec::<Demand>::new());
    let dist = root.join("node_modules/ui-kit/dist");
    for name in names {
        assert_eq!(
            chained.export_of_complete(&dist.join("index.d.ts"), name),
            cold.export_of_complete(&dist.join("index.d.ts"), name)
        );
    }
    for name in names.iter().filter(|name| name.starts_with("Missing")) {
        assert_eq!(chained.unresolved_reason(&root.join("src"), "ui-kit", name), Some(Unresolved::NotExported));
    }
    let prop_names = |layer: &DependencyLayer| {
        layer
            .named_types
            .lookup_interface_module(&dist.join("button.d.ts"), "ButtonProps")
            .map(|iface| iface.props.iter().map(|prop| prop.name.clone()).collect::<Vec<_>>())
    };
    assert_eq!(prop_names(&chained), prop_names(&cold));
    assert_eq!(
        chained.component(&dist.join("button.d.ts"), "Button").map(|m| m.props_type_name.as_str()),
        cold.component(&dist.join("button.d.ts"), "Button").map(|m| m.props_type_name.as_str())
    );
}

#[test]
fn a_file_parsed_as_a_reexport_stub_is_indexed_when_a_later_demand_claims_it() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);
    let options = PipelineOptions { use_cache: false, ..options(&root, true) };
    let button = root.join("node_modules/ui-kit/dist/button.d.ts");
    let first = Arc::new(load(vec![demand(&root, "ui-kit", "Missing")], &options, None));
    assert!(first.parsed_data(button.as_str()).is_some());
    assert!(!first.is_dependency_file(&button));

    let extended = load(vec![demand(&root, "ui-kit", "ButtonProps")], &options, Some(&first));
    let props = extended
        .named_types
        .lookup_interface_module(&button, "ButtonProps")
        .map(|iface| iface.props.iter().map(|prop| prop.name.as_str()).collect::<Vec<_>>());
    assert_eq!(props, Some(vec!["size", "label"]));
    assert_eq!(extended.file_count(), 2, "ButtonProps also reaches Size in tokens.d.ts");
}

#[test]
fn output_is_the_same_on_any_thread_count_and_with_a_cold_or_warm_index() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);
    let run = |threads: usize| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
        let output = pool.install(|| extract(&options(&root, true)));
        let components: Vec<_> = output.components.values().map(listed).collect();
        (components, output.enums, output.diagnostics)
    };

    let cold = run(1);
    let indexes: Vec<String> = root
        .join("cache")
        .read_dir_utf8()
        .unwrap()
        .map(|e| e.unwrap().file_name().to_owned())
        .filter(|name| name.starts_with("dependency-index-"))
        .collect();
    assert_eq!(indexes.len(), 1, "one index file: {indexes:?}");
    for threads in [4, 1, 18] {
        assert_eq!(run(threads), cold, "{threads} threads, warm index");
    }
}

/// The project's own imports are resolved on every run and never reach the index, so a run that learned nothing from
/// a package leaves the index file alone instead of writing the same answers again.
#[test]
fn a_warm_run_does_not_rewrite_the_index() {
    let (_tmp, root) = project(&[("src/Badge.tsx", BADGE)]);
    let index = || {
        let path = root
            .join("cache")
            .read_dir_utf8()
            .unwrap()
            .map(|entry| entry.unwrap().path().to_owned())
            .find(|path| path.file_name().is_some_and(|name| name.starts_with("dependency-index-")))
            .expect("the cold run writes the index");
        (std::fs::metadata(&path).unwrap().modified().unwrap(), std::fs::read(&path).unwrap())
    };

    let cold = extract(&options(&root, true));
    let written = index();
    std::thread::sleep(std::time::Duration::from_millis(50));
    let warm = extract(&options(&root, true));

    assert_eq!(index(), written, "the warm run neither rewrote the index file nor changed it");
    assert_eq!((warm.components, warm.diagnostics), (cold.components, cold.diagnostics));
}

/// A package's changed `package.json` invalidates its answers, so an updated install is walked again.
#[test]
fn a_changed_package_is_walked_again_instead_of_answered_from_the_index() {
    let source =
        "import type { ButtonProps } from 'ui-kit';\nexport function Badge(props: ButtonProps) { return null; }\n";
    let (_tmp, root) = project(&[("src/Badge.tsx", source)]);
    let first = extract(&options(&root, true));
    assert_eq!(
        prop_types(&first, "Badge"),
        [("label".into(), "string".into()), ("size".into(), "\"sm\" | \"md\" | \"lg\"".into())]
    );

    let dist = root.join("node_modules/ui-kit/dist");
    std::fs::write(dist.join("index.d.ts"), "export * from './v2';\n").unwrap();
    std::fs::write(dist.join("v2.d.ts"), "export interface ButtonProps { v2: number }\n").unwrap();
    std::fs::write(
        root.join("node_modules/ui-kit/package.json"),
        r#"{ "name": "ui-kit", "version": "2.0.0", "types": "dist/index.d.ts" }"#,
    )
    .unwrap();

    let second = extract(&options(&root, true));
    assert_eq!(prop_types(&second, "Badge"), [("v2".into(), "number".into())]);
}

/// Editing a dependency barrel `.d.ts` without touching `package.json` invalidates the persisted export index so a
/// cached cold run matches an uncached cold run.
#[test]
fn editing_a_dependency_barrel_without_touching_package_json_invalidates_the_index() {
    let source = "import type { Props } from 'kit';\nexport function Button(props: Props) { return null; }\n";
    let (_tmp, root) = project(&[
        ("src/Button.tsx", source),
        ("node_modules/kit/package.json", r#"{ "name": "kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/kit/index.d.ts", "export type { Props } from './a';\n"),
        ("node_modules/kit/a.d.ts", "export interface Props { a: string }\n"),
        ("node_modules/kit/b.d.ts", "export interface Props { b: number }\n"),
    ]);

    let first = extract(&options(&root, true));
    assert_eq!(prop_types(&first, "Button"), [("a".into(), "string".into())]);

    // Pause briefly so coarse-tick filesystems observe a distinct mtime on a same-length edit.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(root.join("node_modules/kit/index.d.ts"), "export type { Props } from './b';\n").unwrap();

    let cached = extract(&options(&root, true));
    let uncached = extract(&PipelineOptions { use_cache: false, ..options(&root, true) });
    assert_eq!(prop_types(&cached, "Button"), [("b".into(), "number".into())]);
    assert_eq!((cached.components, cached.diagnostics), (uncached.components, uncached.diagnostics));
}

/// An upgrade of only the package a type is re-exported from changes the answer: the importing package's own
/// `package.json` is untouched, so its rows must be stamped with the target's as well.
#[test]
fn upgrading_only_a_re_exported_package_changes_the_warm_answer() {
    let source =
        "import type { InnerProps } from 'outer-kit';\nexport function Badge(props: InnerProps) { return null; }\n";
    let (_tmp, root) = project(&[
        ("src/Badge.tsx", source),
        (
            "node_modules/outer-kit/package.json",
            r#"{ "name": "outer-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        ("node_modules/outer-kit/index.d.ts", "export * from 'inner-kit';\n"),
        (
            "node_modules/inner-kit/package.json",
            r#"{ "name": "inner-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        ("node_modules/inner-kit/index.d.ts", "export interface InnerProps { old: string }\n"),
    ]);
    let first = extract(&options(&root, true));
    assert_eq!(prop_types(&first, "Badge"), [("old".into(), "string".into())]);

    std::fs::write(root.join("node_modules/inner-kit/index.d.ts"), "export * from './v2';\n").unwrap();
    std::fs::write(root.join("node_modules/inner-kit/v2.d.ts"), "export interface InnerProps { fresh: number }\n")
        .unwrap();
    std::fs::write(
        root.join("node_modules/inner-kit/package.json"),
        r#"{ "name": "inner-kit", "version": "2.0.0", "types": "index.d.ts" }"#,
    )
    .unwrap();

    let warm = extract(&options(&root, true));
    assert_eq!(prop_types(&warm, "Badge"), [("fresh".into(), "number".into())]);
    let mut cold_options = options(&root, true);
    cold_options.use_cache = false;
    let cold = extract(&cold_options);
    assert_eq!((warm.components, warm.diagnostics), (cold.components, cold.diagnostics));
}

/// A package installed after a run that could not resolve it is found by the next warm run.
#[test]
fn installing_a_missing_package_changes_the_warm_answer() {
    let source =
        "import type { LateProps } from 'outer-kit';\nexport function Badge(props: LateProps) { return null; }\n";
    let (_tmp, root) = project(&[
        ("src/Badge.tsx", source),
        (
            "node_modules/outer-kit/package.json",
            r#"{ "name": "outer-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        ("node_modules/outer-kit/index.d.ts", "export * from 'late-kit';\n"),
    ]);
    let first = extract(&options(&root, true));
    assert!(!first.components["Badge"].props.contains_key("late"), "nothing resolves yet");

    std::fs::create_dir_all(root.join("node_modules/late-kit")).unwrap();
    std::fs::write(
        root.join("node_modules/late-kit/package.json"),
        r#"{ "name": "late-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
    )
    .unwrap();
    std::fs::write(root.join("node_modules/late-kit/index.d.ts"), "export interface LateProps { late: boolean }\n")
        .unwrap();

    let warm = extract(&options(&root, true));
    assert_eq!(prop_types(&warm, "Badge"), [("late".into(), "boolean".into())]);
    let mut cold_options = options(&root, true);
    cold_options.use_cache = false;
    let cold = extract(&cold_options);
    assert_eq!((warm.components, warm.diagnostics), (cold.components, cold.diagnostics));
}

/// The missing package may be several re-export levels away from the package the project imports.
#[test]
fn installing_a_package_two_re_export_levels_away_changes_the_warm_answer() {
    let source = "import type { LateProps } from 'a-kit';\nexport function Badge(props: LateProps) { return null; }\n";
    let (_tmp, root) = project(&[
        ("src/Badge.tsx", source),
        ("node_modules/a-kit/package.json", r#"{ "name": "a-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/a-kit/index.d.ts", "export * from 'outer-kit';\n"),
        (
            "node_modules/outer-kit/package.json",
            r#"{ "name": "outer-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
        ),
        ("node_modules/outer-kit/index.d.ts", "export * from 'late-kit';\n"),
    ]);
    let first = extract(&options(&root, true));
    assert!(!first.components["Badge"].props.contains_key("late"), "nothing resolves yet");

    std::fs::create_dir_all(root.join("node_modules/late-kit")).unwrap();
    std::fs::write(
        root.join("node_modules/late-kit/package.json"),
        r#"{ "name": "late-kit", "version": "1.0.0", "types": "index.d.ts" }"#,
    )
    .unwrap();
    std::fs::write(root.join("node_modules/late-kit/index.d.ts"), "export interface LateProps { late: boolean }\n")
        .unwrap();

    let warm = extract(&options(&root, true));
    assert_eq!(prop_types(&warm, "Badge"), [("late".into(), "boolean".into())]);
}

#[test]
fn an_unresolved_package_type_says_why_in_its_diagnostic() {
    let source = "import type { Missing } from 'ui-kit';\nimport type { Gone } from 'not-installed';\n\
        export function Badge(props: { a: Missing; b: Gone }) { return null; }\n";
    let (_tmp, root) = project(&[("src/Badge.tsx", source)]);

    let output = extract(&options(&root, true));

    let mut help: Vec<&str> = output
        .diagnostics
        .iter()
        .filter(|d| d.code == crate::DiagnosticCode::UnresolvableImport)
        .filter_map(|d| d.help.as_deref())
        .filter(|help| help.starts_with("Dependency types"))
        .collect();
    help.sort_unstable();
    assert_eq!(
        help,
        [
            "Dependency types are loaded, but for 'Gone' its module could not be resolved.",
            "Dependency types are loaded, but for 'Missing' its package's types do not export it.",
        ]
    );
}

/// Each edit's watch snapshot equals a cold extract of the same files: a new package name loads into a new layer, a
/// removed one leaves loaded declarations that change nothing, and a local declaration wins over the package's.
#[test]
fn watch_revisions_with_dependencies_match_a_cold_extract() {
    let first =
        "import type { ButtonProps } from 'ui-kit';\nexport function Badge(props: ButtonProps) { return null; }\n";
    let (_tmp, root) = project(&[("src/Badge.tsx", first)]);
    let badge = root.join("src/Badge.tsx");
    let session = crate::pipeline::WatchSession::new(options(&root, true));
    let _initial = session.initialize();
    let edits = [
        "import type { ButtonProps, A } from 'ui-kit';\nexport function Badge(props: ButtonProps & { a: A }) { return null; }\n",
        "export function Badge(props: { plain: string }) { return null; }\n",
        "interface ButtonProps { local: number }\nexport function Badge(props: ButtonProps) { return null; }\n",
        first,
    ];
    let expected: [&[&str]; 4] = [&["a", "label", "size"], &["plain"], &["local"], &["label", "size"]];
    for (edit, expected) in edits.into_iter().zip(expected) {
        std::fs::write(&badge, edit).unwrap();
        let _update = session.update_file(&badge);
        let watched = session.snapshot();
        let cold = extract(&options(&root, true));
        assert_eq!(watched.components, cold.components, "after:\n{edit}");
        assert_eq!(watched.enums, cold.enums, "after:\n{edit}");
        assert_eq!(watched.diagnostics, cold.diagnostics, "after:\n{edit}");
        assert_eq!(watched.components["Badge"].props.keys().collect::<Vec<_>>(), expected, "after:\n{edit}");
    }
}

#[test]
fn a_save_made_just_after_initialize_is_seen_by_the_first_ensure_fresh() {
    let first = "export function Badge(props: { one: string }) { return null; }\n";
    let (_tmp, root) = project(&[("src/Badge.tsx", first)]);
    let session = crate::pipeline::WatchSession::new(options(&root, true));
    let _initial = session.initialize();
    std::fs::write(root.join("src/Badge.tsx"), "export function Badge(props: { two: string }) { return null; }\n")
        .unwrap();

    let _update = session.ensure_fresh();

    assert_eq!(prop_types(&session.snapshot(), "Badge"), [("two".into(), "string".into())]);
}

/// A revision whose edit first reaches React's `CSSProperties` extends the layer with csstype as a cold run loads it.
#[test]
fn a_watch_revision_that_first_reads_a_react_member_matches_a_cold_extract() {
    let first = "export function Box(props: { plain: string }) { return null; }\n";
    let mut files = REACT_WITH_CSSTYPE.to_vec();
    files.push(("src/Box.tsx", first));
    let (_tmp, root) = project(&files);
    let path = root.join("src/Box.tsx");
    let session = crate::pipeline::WatchSession::new(options(&root, true));
    let _initial = session.initialize();
    let edits = [
        "export function Box(props: { z?: React.CSSProperties['zIndex'] }) { return null; }\n",
        // A new demand (`A`) extends the layer the previous revision loaded.
        "import type { A } from 'ui-kit';\n\
         export function Box(props: { a: A; z?: React.CSSProperties['zIndex']; w?: React.CSSProperties['width'] }) { return null; }\n",
    ];
    let expected: [&[(&str, &str)]; 2] =
        [&[("z", CSS_Z_INDEX)], &[("a", "string"), ("w", CSS_WIDTH), ("z", CSS_Z_INDEX)]];
    for (edit, expected) in edits.into_iter().zip(expected) {
        std::fs::write(&path, edit).unwrap();
        let _update = session.update_file(&path);
        let watched = session.snapshot();
        let cold = extract(&options(&root, true));
        assert_eq!(watched.components, cold.components, "after:\n{edit}");
        assert_eq!(watched.diagnostics, cold.diagnostics, "after:\n{edit}");
        let types = prop_types(&watched, "Box");
        let types: Vec<(&str, &str)> = types.iter().map(|(n, t)| (n.as_str(), t.as_str())).collect();
        assert_eq!(types, expected, "after:\n{edit}");
    }
}

// ─── collapseInheritedProps (collapse) ────────────────────────────────────────

/// `big` declares `SystemProps` and `LayoutProps` (31 props each: style systems, ambient by their names, two notable props
/// each), `BorderProps` (2: a style system too small to collapse), `ApiProps` (31: a dependency's own API, not
/// ambient) and `SmallProps` (1); the project declares `LocalBig` (31),
/// and components inheriting each.
fn collapse_project() -> (tempfile::TempDir, Utf8PathBuf) {
    let many = |prefix: &str| (0..29).map(|i| format!("{prefix}{i}?: string; ")).collect::<String>();
    let big = format!(
        "export interface SystemProps {{ {}onClick?: () => void; className?: string }}\n\
         export interface SmallProps {{ only: string }}\nexport type LayoutProps = {{ {}id?: string; style?: object }};\n\
         export interface ApiProps {{ {}mode?: 'a' | 'b'; open?: boolean }}\n\
         export interface BorderProps {{ radius?: string; width?: string }}\n\
         export interface HugeApiProps {{ {} }}\n",
        many("p"),
        many("q"),
        many("a"),
        (0..201).map(|i| format!("h{i}?: string;")).collect::<String>()
    );
    let local = format!("export interface LocalBig {{ {}l29?: string; l30?: string }}\n", many("l"));
    let files = [
        ("node_modules/big/package.json", r#"{ "name": "big", "version": "1.0.0", "types": "index.d.ts" }"#.to_owned()),
        ("node_modules/big/index.d.ts", big),
        ("src/local.ts", local),
        (
            "src/Big.tsx",
            "import type { SystemProps, SmallProps, LayoutProps, ApiProps, BorderProps, HugeApiProps } from 'big';\nimport type { LocalBig } from './local';\n\
             export interface FieldProps extends SystemProps, SmallProps { own: number }\n\
             export interface ApiField extends ApiProps { own: number }\n\
             export function Api(props: ApiField) { return null; }\n\
             export interface HugeField extends HugeApiProps { own: number }\n\
             export function Huge(props: HugeField) { return null; }\n\
             export interface TinyField extends BorderProps { own: number }\n\
             export function Tiny(props: TinyField) { return null; }\n\
             export function Field(props: FieldProps) { return null; }\n\
             export function Aliased(props: LayoutProps & { own: number }) { return null; }\n\
             export function Direct(props: SystemProps) { return null; }\n\
             export function Picked(props: Pick<SystemProps, 'p0' | 'p1'>) { return null; }\n\
             export function Keyed(props: Omit<LocalBig, keyof SystemProps | 'l30'>) { return null; }\n\
             export interface LocalField extends LocalBig { own: number }\n\
             export function Local(props: LocalField) { return null; }\n\
             export function OwnBig(props: LocalBig) { return null; }\n"
                .to_owned(),
        ),
    ];
    let files: Vec<(&str, &str)> = files.iter().map(|(p, b)| (*p, b.as_str())).collect();
    project(&files)
}

fn with_collapse(root: &Utf8Path, mode: crate::pipeline::CollapseInheritedProps) -> crate::types::ExtractionOutput {
    extract(&PipelineOptions { collapse_inherited_props: mode, ..options(root, true) })
}

/// The entry without the relevance decision it keeps for later merges, which is the one thing the expanded view
/// leaves empty; what the output lists is what is compared.
fn listed(entry: &crate::types::ComponentEntry) -> crate::types::ComponentEntry {
    crate::types::ComponentEntry { relevance: None, ..entry.clone() }
}

fn keys<V>(map: &std::collections::BTreeMap<String, V>) -> Vec<&str> {
    map.keys().map(String::as_str).collect()
}

fn layers(entry: &crate::types::ComponentEntry) -> Vec<(&str, u32, Option<&str>)> {
    entry.inheritance.iter().map(|l| (l.type_name.as_str(), l.total_props, l.html_element.as_deref())).collect()
}

#[test]
fn a_large_dependency_source_collapses_to_a_layer_and_its_notable_props() {
    use crate::pipeline::CollapseInheritedProps;
    let (_tmp, root) = collapse_project();

    let output = with_collapse(&root, CollapseInheritedProps::Dependencies);

    let field = &output.components["Field"];
    assert_eq!(keys(&field.props), ["only", "own"]);
    assert_eq!(layers(field), [("SystemProps", 31, None)]);
    assert_eq!(field.inheritance[0].file_name, root.join("node_modules/big/index.d.ts").as_str());
    // No relevance shows a dependency prop here, so none is listed: the layer names them as members instead.
    assert_eq!(keys(&field.notable_inherited), Vec::<&str>::new());
    assert!(field.inheritance[0].members.iter().any(|m| m == "onClick"));
    assert!(field.inheritance[0].members.iter().any(|m| m == "className"));

    let aliased = &output.components["Aliased"];
    assert_eq!(keys(&aliased.props), ["own"]);
    assert_eq!(layers(aliased), [("LayoutProps", 31, None)]);
    assert_eq!(keys(&aliased.notable_inherited), Vec::<&str>::new());
    assert!(aliased.inheritance[0].members.iter().any(|m| m == "id"));

    // A small dependency source is part of the component's main props: listed with no evidence, whatever its name.
    let tiny = &output.components["Tiny"];
    assert_eq!(keys(&tiny.props), ["own", "radius", "width"]);
    assert_eq!(layers(tiny), []);
    // A dependency's API source of up to `LARGE_API_SOURCE` members is listed in full too.
    let api = &output.components["Api"];
    assert_eq!(api.props.len(), 32);
    assert_eq!(layers(api), []);

    // ...unless it is past `LARGE_API_SOURCE`: a style system under a name the rule does not know.
    let huge = &output.components["Huge"];
    assert_eq!(keys(&huge.props), ["own"]);
    assert_eq!(layers(huge), [("HugeApiProps", 201, None)]);

    // The component's own props type, a `Pick` from a large source and a `keyof` operand are never collapsed.
    assert_eq!(output.components["Direct"].props.len(), 31);
    assert_eq!(output.components["Direct"].inheritance, []);
    assert_eq!(keys(&output.components["Picked"].props), ["p0", "p1"]);
    let mut kept: Vec<String> = (0..30).map(|i| format!("l{i}")).collect();
    kept.sort();
    assert_eq!(keys(&output.components["Keyed"].props), kept);
    // A project source stays expanded by default.
    assert_eq!(output.components["Local"].props.len(), 32);
    assert_eq!(output.components["Local"].inheritance, []);
}

#[test]
fn all_collapses_inherited_project_sources_too_and_none_expands_everything() {
    use crate::pipeline::CollapseInheritedProps;
    let (_tmp, root) = collapse_project();

    let all = with_collapse(&root, CollapseInheritedProps::All);
    let none = with_collapse(&root, CollapseInheritedProps::None);
    let default = with_collapse(&root, CollapseInheritedProps::Dependencies);

    assert_eq!(keys(&all.components["Local"].props), ["own"]);
    assert_eq!(layers(&all.components["Local"]), [("LocalBig", 31, None)]);
    assert_eq!(keys(&all.components["Local"].notable_inherited), Vec::<&str>::new());
    assert_eq!(all.components["OwnBig"].props.len(), 31, "the component's own props type");
    assert_eq!(keys(&all.components["Field"].props), ["only", "own"]);

    for name in ["Field", "Aliased", "Local", "Direct", "Tiny", "Api", "Huge"] {
        assert_eq!(none.components[name].inheritance, [], "{name}");
        assert_eq!(none.components[name].notable_inherited.len(), 0, "{name}");
    }
    assert_eq!(none.components["Field"].props.len(), 33);
    assert_eq!(none.components["Aliased"].props.len(), 32);
    // Collapsing only hides props; whatever stays expanded matches a full expansion exactly.
    for name in ["Direct", "Picked", "Keyed", "Local", "OwnBig"] {
        assert_eq!(listed(&default.components[name]), listed(&none.components[name]), "{name}");
    }
    for (name, prop) in &default.components["Field"].props {
        assert_eq!(prop, &none.components["Field"].props[name], "{name}");
    }
}

/// Without loaded dependencies nothing is a dependency source, so the default collapses nothing.
#[test]
fn the_default_changes_nothing_without_loaded_dependencies() {
    use crate::pipeline::CollapseInheritedProps;
    let (_tmp, root) = collapse_project();
    let off = |mode| {
        let output = extract(&PipelineOptions { collapse_inherited_props: mode, ..options(&root, false) });
        let components: Vec<_> = output.components.values().map(listed).collect();
        (components, output.enums, output.diagnostics)
    };

    assert_eq!(off(CollapseInheritedProps::Dependencies), off(CollapseInheritedProps::None));
}

#[test]
fn node_modules_is_found_with_either_separator() {
    assert!(in_node_modules("/p/node_modules/kit/index.d.ts"));
    assert!(in_node_modules(r"C:\p\node_modules\kit\index.d.ts"));
    assert!(!in_node_modules("/p/node_modules-backup/index.d.ts"));
    assert!(!in_node_modules(r"C:\p\src\Badge.tsx"));
}

/// A dependency file that exists but cannot be read is reported, not dropped, and its declarations stay absent.
#[test]
fn an_unreadable_dependency_file_is_reported() {
    let (_tmp, root) = project(&[]);
    let button = root.join("node_modules/ui-kit/dist/button.d.ts");
    std::fs::write(&button, [0xff_u8, 0xfe, 0xfd]).unwrap();
    let options = PipelineOptions { use_cache: false, ..options(&root, true) };

    let layer = load(vec![demand(&root, "ui-kit", "ButtonProps")], &options, None);

    let diagnostics = layer.panic_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].code, crate::types::DiagnosticCode::IoError);
    assert_eq!(diagnostics[0].severity, crate::types::DiagnosticSeverity::Warning);
    assert_eq!(diagnostics[0].file.as_deref(), Some(button.as_str()));
    assert!(diagnostics[0].message.starts_with(&format!("Failed to read '{button}'")), "{}", diagnostics[0].message);
}

/// A dependency file that is gone stays a quiet skip.
#[test]
fn a_missing_dependency_file_is_skipped_quietly() {
    let (_tmp, root) = project(&[]);
    let options = PipelineOptions { use_cache: false, ..options(&root, true) };
    std::fs::remove_file(root.join("node_modules/ui-kit/dist/tokens.d.ts")).unwrap();

    let layer = load(vec![demand(&root, "ui-kit", "ButtonProps")], &options, None);

    assert_eq!(layer.panic_diagnostics(), []);
}

/// Two writes of one index never share a temporary file, so neither can rename the other's.
#[test]
fn index_temp_files_are_unique_per_write() {
    let path = Utf8Path::new("cache/dependency-types.bin");
    let names: std::collections::HashSet<_> = (0..100).map(|_| temp_path(path)).collect();
    assert_eq!(names.len(), 100);
    assert!(names.iter().all(|name| name.parent() == path.parent() && name != path));
}

/// The scope of one directory is the scope of every directory below it that has no mark of its own, so a load probes
/// each directory once: a sibling asked after the mark is gone still gets the scope the load first saw.
#[test]
fn resolution_scope_probes_each_directory_once_per_load() {
    let (_tmp, root) = project(&[("pkg/package.json", "{}"), ("pkg/a/b/c/x.ts", ""), ("pkg/a/b/d/y.ts", "")]);
    let resolvers = ModuleResolvers::new(&options(&root, true));
    let loader = Loader::new(&resolvers, &[], None);
    assert_eq!(&*loader.resolution_scope(root.join("pkg/a/b/c").as_str()), root.join("pkg").as_str());
    std::fs::remove_file(root.join("pkg/package.json")).unwrap();
    assert_eq!(&*loader.resolution_scope(root.join("pkg/a/b/d").as_str()), root.join("pkg").as_str());
    // A fresh load sees the directory as it is now: the nearest mark is the project root's `node_modules`.
    let loader = Loader::new(&resolvers, &[], None);
    assert_eq!(&*loader.resolution_scope(root.join("pkg/a/b/d").as_str()), root.as_str());
}

/// `package_of` keeps every directory it passes, as `resolution_scope` does.
#[test]
fn package_of_probes_each_directory_once_per_load() {
    let (_tmp, root) = project(&[]);
    let dist = root.join("node_modules/ui-kit/dist");
    std::fs::create_dir_all(dist.join("a/b")).unwrap();
    std::fs::create_dir_all(dist.join("a/c")).unwrap();
    let resolvers = ModuleResolvers::new(&options(&root, true));
    let loader = Loader::new(&resolvers, &[], None);
    let package = Some(Box::from(root.join("node_modules/ui-kit").as_str()));
    assert_eq!(loader.package_of(&dist.join("a/b")), package);
    std::fs::remove_file(root.join("node_modules/ui-kit/package.json")).unwrap();
    assert_eq!(loader.package_of(&dist.join("a/c")), package);
    assert_eq!(Loader::new(&resolvers, &[], None).package_of(&dist.join("a/c")), None);
}

/// Concurrent first asks of one tree agree, and each directory on the way up is kept once.
#[test]
fn concurrent_resolution_scopes_agree() {
    let leaves: Vec<String> = (0..16).map(|i| format!("pkg/a/b/{i}/x.ts")).collect();
    let files: Vec<(&str, &str)> =
        std::iter::once(("pkg/package.json", "{}")).chain(leaves.iter().map(|l| (l.as_str(), ""))).collect();
    let (_tmp, root) = project(&files);
    let resolvers = ModuleResolvers::new(&options(&root, true));
    let loader = Loader::new(&resolvers, &[], None);
    let scopes: Vec<Box<str>> = std::thread::scope(|threads| {
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let (loader, dir) = (&loader, root.join(format!("pkg/a/b/{i}")));
                threads.spawn(move || loader.resolution_scope(dir.as_str()))
            })
            .collect();
        handles.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    assert!(scopes.iter().all(|scope| &**scope == root.join("pkg").as_str()), "{scopes:?}");
    // The 16 leaves, then `b`, `a` and `pkg`, where the walk stops.
    assert_eq!(loader.scope_marks.len(), 19);
}

/// Concurrent first asks of sibling packages' directories agree, and each directory on the way up is probed once.
#[test]
fn concurrent_package_lookups_agree() {
    let (_tmp, root) = project(&[]);
    let dist = root.join("node_modules/ui-kit/dist");
    for i in 0..16 {
        std::fs::create_dir_all(dist.join(i.to_string())).unwrap();
    }
    let resolvers = ModuleResolvers::new(&options(&root, true));
    let loader = Loader::new(&resolvers, &[], None);
    let packages: Vec<Option<Box<str>>> = std::thread::scope(|threads| {
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let (loader, dir) = (&loader, dist.join(i.to_string()));
                threads.spawn(move || loader.package_of(&dir))
            })
            .collect();
        handles.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    let package = Some(Box::from(root.join("node_modules/ui-kit").as_str()));
    assert!(packages.iter().all(|found| *found == package), "{packages:?}");
    // The 16 leaves, then `dist` and `ui-kit`, where the walk stops.
    assert_eq!(loader.package_manifests.len(), 18);
}

/// Asking again about a directory costs one lookup, not a walk over its ancestors: a package's export lookups all ask
/// about the one directory, and `learn` and the index write ask again for every row.
#[test]
fn repeated_lookups_of_one_directory_do_not_walk_its_ancestors_again() {
    let (_tmp, root) = project(&[("pkg/package.json", "{}")]);
    let deep = (0..40).fold(root.join("node_modules/ui-kit/dist"), |dir, _| dir.join("d"));
    std::fs::create_dir_all(&deep).unwrap();
    let scope_dir = (0..40).fold(root.join("pkg"), |dir, _| dir.join("d"));
    std::fs::create_dir_all(&scope_dir).unwrap();
    let resolvers = ModuleResolvers::new(&options(&root, true));
    let loader = Loader::new(&resolvers, &[], None);
    let lookups = || super::CELL_LOOKUPS.with(std::cell::Cell::get);
    let package = Some(Box::from(root.join("node_modules/ui-kit").as_str()));

    assert_eq!(loader.package_of(&deep), package);
    let first = lookups();
    // The walk reaches `ui-kit`: the 40 levels, `dist` and `ui-kit`.
    assert_eq!(first, 42);
    for _ in 0..10 {
        assert_eq!(loader.package_of(&deep), package);
    }
    assert_eq!(lookups(), first);

    assert_eq!(&*loader.resolution_scope(scope_dir.as_str()), root.join("pkg").as_str());
    let first = lookups();
    assert_eq!(first, 42 + 41);
    for _ in 0..10 {
        assert_eq!(&*loader.resolution_scope(scope_dir.as_str()), root.join("pkg").as_str());
    }
    assert_eq!(lookups(), first);
}

/// A tree deeper than any real one, with and without a mark above it, gets the answer of a plain walk up to the root.
#[test]
fn a_deep_tree_and_a_path_with_no_mark_get_the_plain_walk_s_answer() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().canonicalize().unwrap()).unwrap();
    let deep = (0..400).fold(root.clone(), |dir, _| dir.join("d"));
    std::fs::create_dir_all(&deep).unwrap();
    let marks = ["package.json", "tsconfig.json", "jsconfig.json", "node_modules"];
    let plain_scope = |dir: &Utf8Path| {
        let found = dir.ancestors().find(|candidate| marks.iter().any(|mark| candidate.join(mark).exists()));
        Box::<str>::from(found.unwrap_or(dir).as_str())
    };
    let plain_package = |dir: &Utf8Path| {
        let found = dir.ancestors().find(|candidate| candidate.join("package.json").is_file());
        found
            .filter(|candidate| in_node_modules(candidate.as_str()))
            .map(|candidate| Box::<str>::from(candidate.as_str()))
    };
    let resolvers = ModuleResolvers::new(&PipelineOptions::default());
    for marked in [false, true] {
        if marked {
            std::fs::write(root.join("d/package.json"), "{}").unwrap();
        }
        let loader = Loader::new(&resolvers, &[], None);
        assert_eq!(loader.resolution_scope(deep.as_str()), plain_scope(&deep));
        assert_eq!(loader.package_of(&deep), plain_package(&deep));
    }
    // With no mark anywhere above it, a directory is its own scope.
    let loader = Loader::new(&resolvers, &[], None);
    assert_eq!(&*loader.resolution_scope("/"), plain_scope(Utf8Path::new("/")).as_ref());
}

/// Makes `file` fail to read with an error other than "not found", for any user, root included: its bytes are not
/// UTF-8. Returns its text, to write back.
fn make_unreadable(file: &Utf8Path) -> String {
    let text = std::fs::read_to_string(file).unwrap();
    std::fs::write(file, [0xff_u8, 0xfe, 0xfd]).unwrap();
    text
}

/// A dependency file that could not be read is unknown, not empty: the run reports it, and the next run, with the file
/// readable again, finds what it exports, as a run with the cache off does.
#[test]
fn an_export_in_a_file_that_could_not_be_read_is_found_on_the_next_run() {
    let (_tmp, root) = project(&[
        ("node_modules/solo-kit/package.json", r#"{ "name": "solo-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/solo-kit/index.d.ts", "export * from './props';\n"),
        ("node_modules/solo-kit/props.d.ts", "export interface SoloProps { tone: string }\n"),
    ]);
    let props = root.join("node_modules/solo-kit/props.d.ts");
    let demands = || vec![demand(&root, "solo-kit", "SoloProps")];
    let reason = |layer: &DependencyLayer| layer.unresolved_reason(&root.join("src"), "solo-kit", "SoloProps");
    let declares = |layer: &DependencyLayer| layer.files.contains(&PathKey::from(props.as_path()));

    let text = make_unreadable(&props);
    let unreadable = load(demands(), &options(&root, true), None);
    std::fs::write(&props, text).unwrap();
    assert_eq!(
        unreadable
            .read_warnings()
            .iter()
            .map(|d| (d.file.as_deref(), d.severity == crate::types::DiagnosticSeverity::Warning))
            .collect::<Vec<_>>(),
        [(Some(props.as_str()), true)]
    );
    assert!(!declares(&unreadable));

    // A session extends the layer: a demand from another directory looks the export up again, past the parent.
    let unreadable = Arc::new(unreadable);
    let elsewhere =
        Demand { from: root.join("src/other/Tag.tsx"), specifier: "solo-kit".into(), name: "SoloProps".into() };
    let extended = load(vec![elsewhere], &options(&root, true), Some(&unreadable));
    assert!(declares(&extended), "the session's next revision finds the export");

    let next = load(demands(), &options(&root, true), None);
    let oracle = load(demands(), &PipelineOptions { use_cache: false, ..options(&root, true) }, None);
    assert_eq!((declares(&oracle), reason(&oracle)), (true, None), "the oracle finds the export");
    assert_eq!((declares(&next), reason(&next)), (true, None), "the next run finds the export");
}

/// The paths that read a dependency file, each made to fail in its own project.
#[derive(Debug, Clone, Copy)]
enum ReadPath {
    /// An export lookup walks an `export *` into a file it cannot read.
    ExportWalk,
    /// An explicit re-export of the name leads into a file that cannot be read: a later `export *` declaring the name
    /// is shadowed, so it must not answer.
    NamedHop,
    /// The index answered that the module does not export the name, and the search for why reads a file it cannot.
    Cause,
    /// The index answered the export, and its declaring file cannot be read when it is claimed.
    Claim,
    /// React's own types, read for a name they declare inside `namespace React`.
    ReactModule,
    /// The module an augmentation search starts from.
    EntryScan,
    /// A stub the search only scans for its re-exports (it names neither React nor "react").
    ReExportScan,
    /// A file the search parses because it may declare into React.
    AugmentingScan,
    /// The module declares into React and re-exports two files that do too, the first of which cannot be read: neither
    /// the module's own augmentation nor the second file's is loaded until the search reads every file.
    PartialAugmentation,
}

/// A package whose `SoloProps` is declared behind an `export *`; one whose `NamedProps` is re-exported by name ahead of
/// an `export *` that declares another; React's types; one whose React augmentation is two hops away; and one that
/// augments React itself and through a re-export.
const READ_PATHS: &[(&str, &str)] = &[
    ("node_modules/solo-kit/package.json", r#"{ "name": "solo-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
    ("node_modules/solo-kit/index.d.ts", "export * from './props';\n"),
    ("node_modules/solo-kit/props.d.ts", "export interface SoloProps { tone: string }\n"),
    ("node_modules/named-kit/package.json", r#"{ "name": "named-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
    ("node_modules/named-kit/index.d.ts", "export { NamedProps } from './named';\nexport * from './fallback';\n"),
    ("node_modules/named-kit/named.d.ts", "export interface NamedProps { right: string }\n"),
    ("node_modules/named-kit/fallback.d.ts", "export interface NamedProps { wrong: string }\n"),
    (
        "node_modules/@types/react/package.json",
        r#"{ "name": "@types/react", "version": "18.0.0", "types": "index.d.ts" }"#,
    ),
    (
        "node_modules/@types/react/index.d.ts",
        "export = React;\nexport as namespace React;\ndeclare namespace React {\n    interface CSSProperties { color?: string }\n}\n",
    ),
    ("node_modules/reexp/package.json", r#"{ "name": "reexp", "version": "1.0.0", "types": "index.d.ts" }"#),
    ("node_modules/reexp/index.d.ts", "export * from './mid';\n"),
    ("node_modules/reexp/mid.d.ts", "export * from 'inner';\n"),
    ("node_modules/inner/package.json", r#"{ "name": "inner", "version": "1.0.0", "types": "index.d.ts" }"#),
    (
        "node_modules/inner/index.d.ts",
        "export interface Inner {}\ndeclare module 'react' { interface HTMLAttributes<T> { tw?: string } }\n",
    ),
    ("node_modules/aug-kit/package.json", r#"{ "name": "aug-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
    (
        "node_modules/aug-kit/index.d.ts",
        "export * from './more';\nexport * from './extra';\n\
         declare module 'react' { interface HTMLAttributes<T> { tw?: string } }\n",
    ),
    (
        "node_modules/aug-kit/more.d.ts",
        "export interface More {}\ndeclare module 'react' { interface AriaAttributes { more?: string } }\n",
    ),
    (
        "node_modules/aug-kit/extra.d.ts",
        "export interface Extra {}\ndeclare module 'react' { interface DOMAttributes<T> { extra?: string } }\n",
    ),
];

/// What a layer answers for `demands`: whether it followed them, the files it loaded (declaring and React's), why each
/// name was not found, each resolution, and the files `reexp` and `aug-kit` lead to that augment React.
type Answers = (
    bool,
    Vec<PathKey>,
    Vec<Option<Unresolved>>,
    Vec<Option<Result<Utf8PathBuf, Unresolved>>>,
    [Option<Vec<Utf8PathBuf>>; 2],
);

fn answers(layer: &DependencyLayer, root: &Utf8Path, demands: &[Demand]) -> Answers {
    let mut files: Vec<PathKey> =
        layer.chain().flat_map(|layer| layer.files.iter().chain(&layer.react_files).cloned()).collect();
    files.sort();
    files.dedup();
    let dir = |demand: &Demand| demand.from.parent().unwrap().to_owned();
    let augmenters = |module: &str| layer.augmenters_of(&PathKey::from(root.join(module).as_path())).cloned();
    (
        layer.covers(demands),
        files,
        demands.iter().map(|d| layer.unresolved_reason(&dir(d), &d.specifier, &d.name)).collect(),
        demands
            .iter()
            .map(|d| layer.resolution(&(Box::from(dir(d).as_str()), Box::from(&*d.specifier))).cloned())
            .collect(),
        [augmenters("node_modules/reexp/index.d.ts"), augmenters("node_modules/aug-kit/index.d.ts")],
    )
}

/// Every path that reads a dependency file, made to fail one at a time with the cache on. The run reports the file and
/// keeps what it read: its layer loads exactly the oracle's files minus those only the unreadable file led to, holds no
/// reason for a name it could not look up, and does not count the demand as followed. A session's next load over the
/// layer (the demands `missing` gives, as a session asks) and the next cold run answer as a run that never failed (the
/// oracle: cache off, every file readable).
#[test]
fn a_file_that_could_not_be_read_is_read_again_by_the_next_load_on_every_path() {
    let paths = [
        ReadPath::ExportWalk,
        ReadPath::NamedHop,
        ReadPath::Cause,
        ReadPath::Claim,
        ReadPath::ReactModule,
        ReadPath::EntryScan,
        ReadPath::ReExportScan,
        ReadPath::AugmentingScan,
        ReadPath::PartialAugmentation,
    ];
    for path in paths {
        let (_tmp, root) = project(READ_PATHS);
        let named = |specifier: &str, name: &str| vec![demand(&root, specifier, name)];
        let module_only = |specifier: &str| {
            vec![Demand { from: root.join("src/App.tsx"), specifier: specifier.into(), name: CompactString::default() }]
        };
        let (unreadable, demands, warm, lost): (&str, Vec<Demand>, bool, &[&str]) = match path {
            ReadPath::ExportWalk => {
                let props = "node_modules/solo-kit/props.d.ts";
                (props, named("solo-kit", "SoloProps"), false, &[props])
            }
            ReadPath::NamedHop => {
                let named_file = "node_modules/named-kit/named.d.ts";
                (named_file, named("named-kit", "NamedProps"), false, &[named_file])
            }
            ReadPath::Cause => ("node_modules/solo-kit/props.d.ts", named("solo-kit", "Missing"), true, &[]),
            ReadPath::Claim => {
                let props = "node_modules/solo-kit/props.d.ts";
                (props, named("solo-kit", "SoloProps"), true, &[props])
            }
            ReadPath::ReactModule => {
                let react = "node_modules/@types/react/index.d.ts";
                (react, named("react", "CSSProperties"), false, &[react])
            }
            ReadPath::EntryScan => {
                ("node_modules/reexp/index.d.ts", module_only("reexp"), false, &["node_modules/inner/index.d.ts"])
            }
            ReadPath::ReExportScan => {
                ("node_modules/reexp/mid.d.ts", module_only("reexp"), false, &["node_modules/inner/index.d.ts"])
            }
            ReadPath::AugmentingScan => {
                let inner = "node_modules/inner/index.d.ts";
                (inner, module_only("reexp"), false, &[inner])
            }
            // A search that could not read a file loads none of the augmentations it found.
            ReadPath::PartialAugmentation => {
                let more = "node_modules/aug-kit/more.d.ts";
                (
                    more,
                    module_only("aug-kit"),
                    false,
                    &[more, "node_modules/aug-kit/index.d.ts", "node_modules/aug-kit/extra.d.ts"],
                )
            }
        };
        let file = root.join(unreadable);
        let cached = options(&root, true);
        if warm {
            drop(load(demands.clone(), &cached, None));
        }

        let text = make_unreadable(&file);
        let failed = load(demands.clone(), &cached, None);
        std::fs::write(&file, text).unwrap();
        let failed = Arc::new(failed);
        let session = load(failed.missing(&demands), &cached, Some(&failed));
        let next = load(demands.clone(), &cached, None);
        let oracle = load(demands.clone(), &PipelineOptions { use_cache: false, ..options(&root, true) }, None);

        let warnings = failed.read_warnings();
        let reported: Vec<Option<&str>> = warnings.iter().map(|d| d.file.as_deref()).collect();
        assert_eq!(reported, [Some(file.as_str())], "{path:?}: the failed read is reported");
        let expected = answers(&oracle, &root, &demands);
        let lost: Vec<PathKey> = lost.iter().map(|lost| PathKey::from(root.join(lost).as_path())).collect();
        assert!(expected.0, "{path:?}: the oracle follows the demand: {expected:?}");
        assert!(lost.iter().all(|lost| expected.1.contains(lost)), "{path:?}: the oracle loads {lost:?}: {expected:?}");
        let (covered, files, reasons, ..) = answers(&failed, &root, &demands);
        let kept: Vec<PathKey> = expected.1.iter().filter(|file| !lost.contains(file)).cloned().collect();
        assert_eq!(files, kept, "{path:?}: what was read is served, and only that");
        assert!(!covered, "{path:?}: the demand is not counted as followed");
        assert_eq!(reasons, vec![None; demands.len()], "{path:?}: no reason for a name not looked up");
        assert_eq!(answers(&session, &root, &demands), expected, "{path:?}: the session's next load");
        assert_eq!(answers(&next, &root, &demands), expected, "{path:?}: the next run");
    }
}

/// The barrel `walk/index.d.ts`: `export *` from each of `TARGETS`, in order, each declaring its own name.
const WALK: &[(&str, &str)] = &[
    ("node_modules/walk/package.json", r#"{ "name": "walk", "version": "1.0.0", "types": "index.d.ts" }"#),
    ("node_modules/walk/index.d.ts", "export * from './a';\nexport * from './b';\nexport * from './c';\n"),
    ("node_modules/walk/a.d.ts", "export interface AProps { a: string }\n"),
    ("node_modules/walk/b.d.ts", "export interface BProps { b: string }\n"),
    ("node_modules/walk/c.d.ts", "export interface CProps { c: string }\n"),
];

/// A differential test of the export walk over a barrel of `export *` targets, each unreadable in turn. The layer
/// equals the all-readable one minus exactly what the unreadable target declared: every other target's name is loaded,
/// a name found before the walk reached the unreadable target is answered and kept, and a name the walk looked for past
/// it (found later or not at all) is used for this load only: neither kept as an export nor counted as followed, since
/// the unreadable target may have declared it first. With the target readable again, the session's next load and the
/// next cold run equal the cold answer.
#[test]
fn an_export_walk_continues_past_a_target_it_cannot_read_and_keeps_only_what_it_answered_in_full() {
    const TARGETS: [(&str, &str); 3] = [("a", "AProps"), ("b", "BProps"), ("c", "CProps")];
    let target = |root: &Utf8Path, file: &str| root.join(format!("node_modules/walk/{file}.d.ts"));
    for (unreadable, _) in TARGETS.iter().enumerate() {
        let (_tmp, root) = project(WALK);
        let barrel = root.join("node_modules/walk/index.d.ts");
        let demands: Vec<Demand> = TARGETS.iter().map(|(_, name)| demand(&root, "walk", name)).collect();
        let export = |layer: &DependencyLayer, (_, name): (&str, &str)| -> Option<Option<(Utf8PathBuf, String)>> {
            let found = layer.export_of_complete(&barrel, name)?;
            Some(found.as_ref().map(|(declaring, name)| (declaring.clone(), name.to_string())))
        };
        let declared = |(file, name): (&str, &str)| Some(Some((target(&root, file), name.to_owned())));
        let cached = options(&root, true);
        let oracle = load(demands.clone(), &PipelineOptions { use_cache: false, ..options(&root, true) }, None);

        let file = target(&root, TARGETS[unreadable].0);
        let text = make_unreadable(&file);
        let failed = Arc::new(load(demands.clone(), &cached, None));
        std::fs::write(&file, text).unwrap();
        let session = load(failed.missing(&demands), &cached, Some(&failed));
        let next = load(demands.clone(), &cached, None);

        let expected = answers(&oracle, &root, &demands);
        assert_eq!(expected.1.len(), TARGETS.len(), "the oracle loads every target: {expected:?}");
        let (_, files, reasons, ..) = answers(&failed, &root, &demands);
        let before: Vec<PathKey> =
            TARGETS[..unreadable].iter().map(|(t, _)| PathKey::from(target(&root, t).as_path())).collect();
        assert_eq!(files, before, "{unreadable}: only the targets before the unreadable one are loaded");
        assert_eq!(reasons, [None, None, None], "{unreadable}");
        assert_eq!(failed.missing(&demands), demands[unreadable..], "{unreadable}: the names walked past it");
        let exports: Vec<_> = TARGETS.iter().map(|&target| export(&failed, target)).collect();
        let kept_exports: Vec<_> =
            TARGETS.iter().enumerate().map(|(at, &t)| if at < unreadable { declared(t) } else { None }).collect();
        assert_eq!(exports, kept_exports, "{unreadable}: only the answers found before it are kept");
        let reported: Vec<Option<String>> = failed.read_warnings().into_iter().map(|d| d.file).collect();
        assert_eq!(reported, [Some(file.to_string())], "{unreadable}: the failed read is reported");

        let all: Vec<_> = TARGETS.iter().map(|&t| declared(t)).collect();
        assert_eq!(TARGETS.iter().map(|&t| export(&oracle, t)).collect::<Vec<_>>(), all, "the oracle");
        assert_eq!(answers(&session, &root, &demands), expected, "{unreadable}: the session's next load");
        assert_eq!(TARGETS.iter().map(|&t| export(&session, t)).collect::<Vec<_>>(), all, "{unreadable}: session");
        assert_eq!(answers(&next, &root, &demands), expected, "{unreadable}: the next run");
    }
}

/// Which reader of a dependency file a test asks.
#[derive(Debug, Clone, Copy)]
enum Reader {
    Parse,
    Scan,
}

/// Readers that ask for one file at once read it once and all get its one result, a failed read included, through
/// either reader.
#[test]
fn readers_that_meet_read_a_file_once_and_share_its_result() {
    const READERS: usize = 8;
    const TEXT: &str = "export * from './more';\n";
    let (_tmp, root) = project(&[("node_modules/kit/props.d.ts", TEXT)]);
    let file = root.join("node_modules/kit/props.d.ts");
    let options = options(&root, true);
    let resolvers = ModuleResolvers::new(&options);
    for reader in [Reader::Parse, Reader::Scan] {
        for readable in [true, false] {
            if !readable {
                make_unreadable(&file);
            }
            let mut loader = Loader::new(&resolvers, &[], None);
            loader.read_pause = std::time::Duration::from_millis(50);
            let barrier = std::sync::Barrier::new(READERS);
            let read = || -> Result<Option<Vec<String>>, ReadFailed> {
                barrier.wait();
                Ok(match reader {
                    Reader::Parse => loader.parse(&file)?.map(|data| scan_of(&data, &file).1.to_vec()),
                    Reader::Scan => loader.augmentation_scan(&file, false)?.map(|(_, re_exports)| re_exports.to_vec()),
                })
            };
            let results: Vec<_> = std::thread::scope(|scope| {
                let readers: Vec<_> = (0..READERS).map(|_| scope.spawn(read)).collect();
                readers.into_iter().map(|reader| reader.join().unwrap()).collect()
            });
            std::fs::write(&file, TEXT).unwrap();

            let expected = match readable {
                true => Ok(Some(vec!["./more".to_string()])),
                false => Err(ReadFailed(PathKey::from(file.as_path()))),
            };
            assert_eq!(results, vec![expected; READERS], "{reader:?}, readable: {readable}");
            let reads = *loader.reads.get(&PathKey::from(file.as_path())).unwrap();
            assert_eq!(reads, 1, "{reader:?}, readable: {readable}");
        }
    }
}

/// The live-walk rule in an eager session: the retry set, the demand set and the reported warnings all follow the
/// demands project files make now.
mod live_walks {
    use super::*;
    use crate::pipeline::WatchSession;

    const SOLO_KIT: [(&str, &str); 3] = [
        ("node_modules/solo-kit/package.json", r#"{ "name": "solo-kit", "version": "1.0.0", "types": "index.d.ts" }"#),
        ("node_modules/solo-kit/index.d.ts", "export * from './props';\n"),
        ("node_modules/solo-kit/props.d.ts", "export interface SoloProps { tone: string }\n"),
    ];
    const CARD: &str = "import type { SoloProps } from 'solo-kit';\ninterface CardProps extends SoloProps { own: string }\n\
                        export function Card(props: CardProps) { return null; }\n";
    const DROPPED: &str = "export function Card(props: { own: string }) { return null; }\n";
    const PLAIN: &str = "export function Plain(props: { title: string }) { return null; }\n";

    fn session(root: &Utf8Path) -> WatchSession {
        let session = WatchSession::new(options(root, true));
        drop(session.initialize());
        session
    }

    fn write(root: &Utf8Path, path: &str, body: &[u8]) -> Utf8PathBuf {
        let path = root.join(path);
        std::fs::write(&path, body).unwrap();
        path
    }

    fn io_warnings(session: &WatchSession) -> Vec<String> {
        let output = session.current_output().unwrap();
        let io = |d: &&Diagnostic| d.code == DiagnosticCode::IoError;
        output.diagnostics.iter().filter(io).filter_map(|d| d.file.clone()).collect()
    }

    /// React's own declarations follow their `csstype` import, which could not be read. It reads on disk and an
    /// unrelated file is edited: the walk from React's file is followed again, and `Box`'s CSS props equal a fresh run.
    #[test]
    fn a_walk_from_react_declarations_is_followed_again() {
        let box_source = "import * as React from 'react';\n\
            export function Box(props: { z?: React.CSSProperties['zIndex'] }) { return null; }\n";
        let mut files = REACT_WITH_CSSTYPE.to_vec();
        files.extend([("src/box/Box.tsx", box_source), ("src/plain/Plain.tsx", PLAIN)]);
        let (_tmp, root) = project(&files);
        let csstype = root.join("node_modules/csstype/index.d.ts");
        let text = std::fs::read_to_string(&csstype).unwrap();
        std::fs::write(&csstype, [0xff; 8]).unwrap();
        let session = session(&root);
        std::fs::write(&csstype, text).unwrap();
        let plain = write(&root, "src/plain/Plain.tsx", format!("{PLAIN}// edited\n").as_bytes());
        drop(session.update_file(&plain));
        assert_eq!(session.component("Box"), self::session(&root).component("Box"));
    }

    /// The only importer drops an import whose file could not be read, then restores it once the file reads: the
    /// restored import starts a fresh walk, and `Card` equals a fresh run.
    #[test]
    fn a_dropped_then_restored_import_is_walked_again() {
        let (_tmp, root) = project(&[&SOLO_KIT[..], &[("src/card/Card.tsx", CARD)]].concat());
        let props = root.join("node_modules/solo-kit/props.d.ts");
        let text = std::fs::read_to_string(&props).unwrap();
        std::fs::write(&props, [0xff; 8]).unwrap();
        let session = session(&root);
        let card = write(&root, "src/card/Card.tsx", DROPPED.as_bytes());
        drop(session.update_file(&card));
        std::fs::write(&props, text).unwrap();
        write(&root, "src/card/Card.tsx", CARD.as_bytes());
        drop(session.update_file(&card));
        assert_eq!(session.component("Card"), self::session(&root).component("Card"));
    }

    /// The only importer of a file that could not be read drops its import: no live walk reaches the file, so it is
    /// not reported; with a second importer it still is.
    #[test]
    fn a_failed_read_no_live_walk_reaches_is_not_reported() {
        let tag = CARD.replace("Card", "Tag");
        for (second, reported) in [(None, false), (Some(tag.as_str()), true)] {
            let mut files: Vec<(&str, &str)> = [&SOLO_KIT[..], &[("src/card/Card.tsx", CARD)]].concat();
            files.extend(second.map(|tag| ("src/tag/Tag.tsx", tag)));
            let (_tmp, root) = project(&files);
            let props = root.join("node_modules/solo-kit/props.d.ts");
            std::fs::write(&props, [0xff; 8]).unwrap();
            let session = session(&root);
            assert_eq!(io_warnings(&session), [props.to_string()]);
            let card = write(&root, "src/card/Card.tsx", DROPPED.as_bytes());
            drop(session.update_file(&card));
            assert_eq!(!io_warnings(&session).is_empty(), reported, "second importer: {}", second.is_some());
        }
    }
}

/// Whether a read fails, given whether it is an augmentation scan's.
pub(crate) type ReadFault = std::sync::Arc<dyn Fn(bool) -> bool + Send + Sync>;

/// The files whose reads a test makes fail, each with its rule. Keyed by path, so tests in their own directories do not
/// meet each other's.
static READ_FAULTS: std::sync::Mutex<Vec<(Utf8PathBuf, ReadFault)>> = std::sync::Mutex::new(Vec::new());

thread_local! {
    static SCANNING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks this thread's reads as an augmentation scan's while it lives.
pub(super) struct Scanning;

impl Scanning {
    pub(super) fn start() -> Self {
        SCANNING.with(|scanning| scanning.set(true));
        Scanning
    }
}

impl Drop for Scanning {
    fn drop(&mut self) {
        SCANNING.with(|scanning| scanning.set(false));
    }
}

pub(super) fn read_fault(file: &Utf8Path) -> bool {
    let faults = READ_FAULTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fault = faults.iter().find(|(path, _)| path == file).map(|(_, fault)| fault.clone());
    drop(faults);
    fault.is_some_and(|fault| fault(SCANNING.with(std::cell::Cell::get)))
}

/// Makes reads of `file` fail by `fault`, or stops failing them.
pub(crate) fn set_read_fault(file: &Utf8Path, fault: Option<ReadFault>) {
    let mut faults = READ_FAULTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    faults.retain(|(path, _)| path != file);
    if let Some(fault) = fault {
        faults.push((file.to_owned(), fault));
    }
}
