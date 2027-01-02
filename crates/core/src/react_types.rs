//! Baked-in knowledge of React and DOM types.
//! No file I/O — these are compile-time constants derived from @types/react.

/// HTML element names recognized as component-level inheritors.
///
/// Maps `@types/react` HTML attribute type names to their corresponding DOM element names.
pub fn html_element_for(type_name: &str) -> Option<&'static str> {
    match type_name {
        "ButtonHTMLAttributes" => Some("button"),
        "InputHTMLAttributes" => Some("input"),
        "TextareaHTMLAttributes" => Some("textarea"),
        "SelectHTMLAttributes" => Some("select"),
        "AnchorHTMLAttributes" => Some("a"),
        "FormHTMLAttributes" => Some("form"),
        "LabelHTMLAttributes" => Some("label"),
        "ImgHTMLAttributes" => Some("img"),
        "VideoHTMLAttributes" => Some("video"),
        "AudioHTMLAttributes" => Some("audio"),
        "AreaHTMLAttributes" => Some("area"),
        "BaseHTMLAttributes" => Some("base"),
        "BlockquoteHTMLAttributes" => Some("blockquote"),
        "CanvasHTMLAttributes" => Some("canvas"),
        "ColHTMLAttributes" => Some("col"),
        "ColgroupHTMLAttributes" => Some("colgroup"),
        "DataHTMLAttributes" => Some("data"),
        "DelHTMLAttributes" => Some("del"),
        "DetailsHTMLAttributes" => Some("details"),
        "DialogHTMLAttributes" => Some("dialog"),
        "EmbedHTMLAttributes" => Some("embed"),
        "FieldsetHTMLAttributes" => Some("fieldset"),
        "HtmlHTMLAttributes" => Some("html"),
        "IframeHTMLAttributes" => Some("iframe"),
        "InsHTMLAttributes" => Some("ins"),
        "KeygenHTMLAttributes" => Some("keygen"),
        "LiHTMLAttributes" => Some("li"),
        "LinkHTMLAttributes" => Some("link"),
        "MapHTMLAttributes" => Some("map"),
        "MenuHTMLAttributes" => Some("menu"),
        "MetaHTMLAttributes" => Some("meta"),
        "MeterHTMLAttributes" => Some("meter"),
        "QuoteHTMLAttributes" => Some("q"),
        "ObjectHTMLAttributes" => Some("object"),
        "OlHTMLAttributes" => Some("ol"),
        "OptgroupHTMLAttributes" => Some("optgroup"),
        "OptionHTMLAttributes" => Some("option"),
        "OutputHTMLAttributes" => Some("output"),
        "ParamHTMLAttributes" => Some("param"),
        "ProgressHTMLAttributes" => Some("progress"),
        "SlotHTMLAttributes" => Some("slot"),
        "ScriptHTMLAttributes" => Some("script"),
        "SourceHTMLAttributes" => Some("source"),
        "StyleHTMLAttributes" => Some("style"),
        "TableHTMLAttributes" => Some("table"),
        "TdHTMLAttributes" => Some("td"),
        "ThHTMLAttributes" => Some("th"),
        "TimeHTMLAttributes" => Some("time"),
        "TrackHTMLAttributes" => Some("track"),
        "WebViewHTMLAttributes" => Some("webview"),
        "HTMLAttributes" => Some("div"),
        "DOMAttributes" => Some("div"),
        "AriaAttributes" => None,             // not an element, but recognized as built-in
        "SVGAttributes" | "SVGProps" => None, // SVG — no single element to pick from the name alone
        "HTMLProps" => Some("div"), // generic HTML props → div (overridden below when a real element arg is given)
        _ => None,
    }
}

/// The tag names of `JSX.IntrinsicElements` in `@types/react` 19.3, sorted: what `React.ElementType` lists as string
/// literals ahead of its component types. A union that lists only these, with `ComponentClass` and `FunctionComponent`,
/// is `ElementType` flattened; a string literal that is not one of them is the author's own alternative, which the
/// terminal does not stand for. A tag a project adds to `JSX.IntrinsicElements` is not here: it is kept beside the
/// terminal, which says the same thing again and never less.
const INTRINSIC_TAGS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "animate",
    "animateMotion",
    "animateTransform",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "center",
    "circle",
    "cite",
    "clipPath",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "defs",
    "del",
    "desc",
    "details",
    "dfn",
    "dialog",
    "div",
    "dl",
    "dt",
    "ellipse",
    "em",
    "embed",
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feComposite",
    "feConvolveMatrix",
    "feDiffuseLighting",
    "feDisplacementMap",
    "feDistantLight",
    "feDropShadow",
    "feFlood",
    "feFuncA",
    "feFuncB",
    "feFuncG",
    "feFuncR",
    "feGaussianBlur",
    "feImage",
    "feMerge",
    "feMergeNode",
    "feMorphology",
    "feOffset",
    "fePointLight",
    "feSpecularLighting",
    "feSpotLight",
    "feTile",
    "feTurbulence",
    "fieldset",
    "figcaption",
    "figure",
    "filter",
    "footer",
    "foreignObject",
    "form",
    "g",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "image",
    "img",
    "input",
    "ins",
    "kbd",
    "keygen",
    "label",
    "legend",
    "li",
    "line",
    "linearGradient",
    "link",
    "main",
    "map",
    "mark",
    "marker",
    "mask",
    "menu",
    "menuitem",
    "meta",
    "metadata",
    "meter",
    "mpath",
    "nav",
    "noindex",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "param",
    "path",
    "pattern",
    "picture",
    "polygon",
    "polyline",
    "pre",
    "progress",
    "q",
    "radialGradient",
    "rect",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "set",
    "slot",
    "small",
    "source",
    "span",
    "stop",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "svg",
    "switch",
    "symbol",
    "table",
    "tbody",
    "td",
    "template",
    "text",
    "textPath",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "tspan",
    "u",
    "ul",
    "use",
    "var",
    "video",
    "view",
    "wbr",
    "webview",
];

/// Whether `name` is a tag of React's `JSX.IntrinsicElements`, by the table of `@types/react` 19.3 this holds.
pub fn is_intrinsic_tag(name: &str) -> bool {
    INTRINSIC_TAGS.binary_search(&name).is_ok()
}

/// `SVGAttributes<T>`/`SVGProps<T>`/`HTMLProps<T>` carry no element in their own
/// name (unlike `ButtonHTMLAttributes`, where the element is baked into the
/// name) — but a real call site always supplies a concrete DOM element type as
/// `T`, e.g. `React.SVGAttributes<SVGSVGElement>` or `React.HTMLProps<HTMLDivElement>`.
/// Derives the element tag from that argument so these generic forms get the
/// same real, structural HTML-attribute expansion (Full mode) and
/// `notableInherited` treatment (Curated mode) that the concrete forms
/// already get from `html_element_for` alone. Only covers the element types
/// that actually appear as `SVGAttributes`/`HTMLProps` type arguments in
/// practice — falls back to `None` (the prior, safe opaque behavior) for
/// anything not in this list rather than guessing at a tag name that's wrong
/// (e.g. `HTMLAnchorElement`'s real tag is `a`, not a naive strip-and-lowercase
/// of the interface name).
/// The element named by a structured type argument such as `HTMLDivElement` or `globalThis.HTMLAnchorElement`.
pub fn html_element_from_collected(type_arg: &crate::types::CollectedType) -> Option<&'static str> {
    match type_arg {
        crate::types::CollectedType::Named { name, .. } => {
            html_element_from_type_arg(name.rsplit('.').next().unwrap_or(name.as_str()))
        }
        _ => None,
    }
}

/// The element a React attributes type is about, from its arguments: `DetailedHTMLProps<InputHTMLAttributes<T>, T>` names
/// it in its second argument and in the attributes type of its first (`HTMLAttributes<T>` alone says only `div`).
pub fn html_element_from_args(args: &[crate::types::CollectedType]) -> Option<&'static str> {
    use crate::types::CollectedType;
    if let Some(element) = args.iter().find_map(html_element_from_collected) {
        return Some(element);
    }
    args.iter().find_map(|arg| match arg {
        CollectedType::AtFile { inner, .. } => html_element_from_args(std::slice::from_ref(inner)),
        CollectedType::Named { name, args } => {
            html_element_from_args(args).or_else(|| html_element_for(name.rsplit('.').next().unwrap_or(name.as_str())))
        }
        _ => None,
    })
}

/// The HTML tag name a DOM element type argument stands for: `HTMLButtonElement` is `button`, as in
/// `ButtonHTMLAttributes<HTMLButtonElement>`. `None` for a type this table does not know, and for one that serves
/// several tags (`HTMLTableSectionElement` is `thead`, `tbody` and `tfoot`; `HTMLHeadingElement` is `h1` to `h6`;
/// `HTMLElement` is a dozen): naming one would be a guess. The caller strips a qualifier (`globalThis.`).
pub fn html_element_from_type_arg(type_arg: &str) -> Option<&'static str> {
    match type_arg {
        "HTMLAnchorElement" => Some("a"),
        "HTMLButtonElement" => Some("button"),
        "HTMLDivElement" => Some("div"),
        "HTMLSpanElement" => Some("span"),
        "HTMLFormElement" => Some("form"),
        "HTMLImageElement" => Some("img"),
        "HTMLInputElement" => Some("input"),
        "HTMLLabelElement" => Some("label"),
        "HTMLSelectElement" => Some("select"),
        "HTMLTextAreaElement" => Some("textarea"),
        "HTMLVideoElement" => Some("video"),
        "HTMLAudioElement" => Some("audio"),
        "HTMLParagraphElement" => Some("p"),
        "HTMLUListElement" => Some("ul"),
        "HTMLOListElement" => Some("ol"),
        "HTMLLIElement" => Some("li"),
        "HTMLTableElement" => Some("table"),
        "HTMLTableRowElement" => Some("tr"),
        "HTMLTableCaptionElement" => Some("caption"),
        "HTMLTableDataCellElement" => Some("td"),
        "HTMLTableHeaderCellElement" => Some("th"),
        "HTMLHRElement" => Some("hr"),
        "HTMLPreElement" => Some("pre"),
        "HTMLDListElement" => Some("dl"),
        "HTMLDialogElement" => Some("dialog"),
        "HTMLDetailsElement" => Some("details"),
        "HTMLCanvasElement" => Some("canvas"),
        "HTMLIFrameElement" => Some("iframe"),
        "HTMLFieldSetElement" => Some("fieldset"),
        "HTMLLegendElement" => Some("legend"),
        "HTMLProgressElement" => Some("progress"),
        "HTMLMeterElement" => Some("meter"),
        "HTMLOptionElement" => Some("option"),
        "HTMLOptGroupElement" => Some("optgroup"),
        "HTMLOutputElement" => Some("output"),
        "HTMLEmbedElement" => Some("embed"),
        "HTMLObjectElement" => Some("object"),
        "HTMLMapElement" => Some("map"),
        "HTMLAreaElement" => Some("area"),
        "HTMLBaseElement" => Some("base"),
        "HTMLLinkElement" => Some("link"),
        "HTMLMetaElement" => Some("meta"),
        "HTMLScriptElement" => Some("script"),
        "HTMLStyleElement" => Some("style"),
        "HTMLSlotElement" => Some("slot"),
        "HTMLSourceElement" => Some("source"),
        "HTMLTrackElement" => Some("track"),
        "HTMLTimeElement" => Some("time"),
        "HTMLDataElement" => Some("data"),
        "HTMLHtmlElement" => Some("html"),
        "HTMLParamElement" => Some("param"),
        "HTMLMenuElement" => Some("menu"),
        "HTMLBodyElement" => Some("body"),
        "HTMLHeadElement" => Some("head"),
        "HTMLBRElement" => Some("br"),
        "HTMLTemplateElement" => Some("template"),
        "HTMLTitleElement" => Some("title"),
        "SVGSVGElement" => Some("svg"),
        "SVGCircleElement" => Some("circle"),
        "SVGPathElement" => Some("path"),
        "SVGRectElement" => Some("rect"),
        "SVGLineElement" => Some("line"),
        "SVGGElement" => Some("g"),
        _ => None,
    }
}

/// React's attribute interfaces that carry props but name no element (`HTMLProps<T>` names one, in its argument): the
/// resolver reads their members from React's own declaration under the HTML attribute mode.
pub fn is_attribute_builtin(bare_name: &str) -> bool {
    matches!(bare_name, "AriaAttributes" | "RefAttributes")
}

/// The `@types/react` function-component types, whose first type argument is the props. The one list the extractor
/// and the resolver both read, so a name added here is recognised by both.
pub const FC_FAMILY_TYPE_NAMES: &[&str] = &["FC", "FunctionComponent", "VFC", "VoidFunctionComponent", "ComponentType"];

/// Types that are terminal — never need further resolution.
///
/// These are React-specific type names that we recognize as builtins and don't
/// attempt to chase through imports.
///
/// `extra` allows callers (e.g. the resolver) to pass additional builtin names
/// from `PipelineOptions.extra_builtins` without needing to change this file.
pub fn is_react_builtin(name: &str, extra: &rustc_hash::FxHashSet<compact_str::CompactString>) -> bool {
    extra.contains(name)
        || FC_FAMILY_TYPE_NAMES.contains(&name)
        || matches!(
            name,
            "ReactNode"
                | "ReactElement"
                | "JSX.Element"
                | "CSSProperties"
                | "CSSObject"
                | "SyntheticEvent"
                | "MouseEvent"
                | "KeyboardEvent"
                | "ChangeEvent"
                | "FocusEvent"
                | "FormEvent"
                | "DragEvent"
                | "TouchEvent"
                | "WheelEvent"
                | "AnimationEvent"
                | "TransitionEvent"
                | "ClipboardEvent"
                | "CompositionEvent"
                | "MouseEventHandler"
                | "KeyboardEventHandler"
                | "ChangeEventHandler"
                | "FocusEventHandler"
                | "FormEventHandler"
                | "DragEventHandler"
                | "TouchEventHandler"
                | "WheelEventHandler"
                | "AnimationEventHandler"
                | "TransitionEventHandler"
                | "ClipboardEventHandler"
                | "CompositionEventHandler"
                | "PointerEventHandler"
                | "ReactEventHandler"
                | "SubmitEventHandler"
                | "InputEventHandler"
                | "ToggleEventHandler"
                | "PropsWithChildren"
                | "PropsWithRef"
                | "RefObject"
                | "Ref"
                | "ForwardedRef"
                | "MutableRefObject"
                | "RefCallback"
                | "LegacyRef"
                | "Context"
                | "Consumer"
                | "Provider"
                | "ComponentPropsWithoutRef"
                | "ComponentPropsWithRef"
                | "ComponentProps"
                | "ElementRef"
                | "ElementType"
                | "ReactPortal"
                | "ReactFragment"
                | "ReactChild"
                | "ForwardRefExoticComponent"
                | "RefAttributes"
                | "ComponentRef"
                | "JSXElementConstructor"
                | "SVGAttributes"
                | "SVGProps"
                | "HTMLProps"
        )
}

/// Props React consumes itself and never passes to a component. The one place that decides what to do with them when
/// the checker reports them (ADR 0022). `ref` is not here: React 19 passes it to function components as an ordinary
/// prop, and `forwardRef` components take it, so a props table shows it.
const REACT_SPECIAL_PROPS: &[&str] = &["key"];

/// Whether `name` is a React event handler (`onClick`, `onPointerDownCapture`).
fn is_event_handler(name: &str) -> bool {
    name.strip_prefix("on").and_then(|rest| rest.chars().next()).is_some_and(char::is_uppercase)
}

/// Whether curated mode keeps `@types/react`'s attribute `name` on `element`: `ref`, `aria-*`, every event handler but
/// the `*Capture` twins that repeat each one, the attributes any element takes, and the element's own notable ones.
/// `key` never is. `full` keeps all the rest.
pub fn is_curated_html_attr(element: &str, name: &str) -> bool {
    const GLOBAL: &[&str] = &[
        "ref",
        "id",
        "className",
        "style",
        "tabIndex",
        "title",
        "role",
        "lang",
        "dir",
        "hidden",
        "draggable",
        "slot",
        "translate",
        "spellCheck",
        "contentEditable",
        "inputMode",
        "autoFocus",
        "accessKey",
        "nonce",
        "popover",
        "children",
    ];
    if REACT_SPECIAL_PROPS.contains(&name) {
        return false;
    }
    name.starts_with("aria-")
        || (is_event_handler(name) && !name.ends_with("Capture"))
        || GLOBAL.contains(&name)
        || notable_html_attrs(element).contains(&name)
}

/// The `htmlAttributes` mode the checker's React props are taken by, from the run's `mode` and whether the structural
/// answer is the `expanded` view (`collapseInheritedProps: none`, which lists every resolved prop). Expanded, the
/// run's own mode: `Full` takes every React prop the checker finds, also where the structural pass found none (props
/// written `ReturnType<typeof makeProps>`). Otherwise `Curated`: which React props are rows is relevance's decision
/// (ADR 0028), made once on the structural answer.
pub fn react_attribute_mode(
    mode: crate::pipeline::HtmlAttributeMode,
    expanded: bool,
) -> crate::pipeline::HtmlAttributeMode {
    if expanded { mode } else { crate::pipeline::HtmlAttributeMode::Curated }
}

/// The names `entry`, a structural answer, shows as typed rows: its `props`, its `notableInherited` (a curated
/// attribute, a member the body reads) and the props its body reads. A body read the answer holds in no layer is of a
/// source only the checker reads (Chakra's `HTMLChakraProps<"div">`, which the thin fallback declines): it is a row, as
/// relevance makes a read member of a source the structural pass reads. A name relevance puts forward that the answer
/// holds only in a layer's `used` list stays a name in both lanes, so the lanes list the same rows. The one answer of
/// which names are visible that both checker merges and the checker's request read.
pub fn visible_rows(entry: &crate::types::ComponentEntry) -> std::collections::BTreeSet<String> {
    let layered = |name: &str| entry.inheritance.iter().any(|layer| layer.members.iter().any(|member| member == name));
    let reads = entry.relevance.iter().flat_map(|placement| placement.reads()).filter(|name| !layered(name));
    entry
        .props
        .keys()
        .chain(entry.notable_inherited.keys())
        .map(String::as_str)
        .chain(reads)
        .map(str::to_owned)
        .collect()
}

/// Whether a checker merge takes the checker's prop `name` under `mode` ([`react_attribute_mode`]): its own props
/// always; a `@types/react` prop under `Full`, else only where it is one of the `visible` rows ([`visible_rows`]).
pub(crate) fn checker_prop_kept(
    mode: crate::pipeline::HtmlAttributeMode,
    name: &str,
    react_declared: bool,
    visible: &std::collections::BTreeSet<String>,
) -> bool {
    let react_row = !REACT_SPECIAL_PROPS.contains(&name);
    match mode {
        crate::pipeline::HtmlAttributeMode::Full => !react_declared || react_row,
        crate::pipeline::HtmlAttributeMode::Curated | crate::pipeline::HtmlAttributeMode::None => {
            !react_declared || (react_row && visible.contains(name))
        }
    }
}

/// The `@types/react` props the checker is asked to report for `entry` under `mode`: all under `Full`, else its
/// [`visible_rows`], the only ones the checker merges take.
pub fn react_props_wanted_for(
    mode: crate::pipeline::HtmlAttributeMode,
    entry: &crate::types::ComponentEntry,
) -> Option<rustc_hash::FxHashSet<String>> {
    match mode {
        crate::pipeline::HtmlAttributeMode::Full => None,
        crate::pipeline::HtmlAttributeMode::Curated | crate::pipeline::HtmlAttributeMode::None => {
            Some(visible_rows(entry).into_iter().collect())
        }
    }
}

/// Whether `entry` lists every resolved prop ([`react_attribute_mode`]): its placement says so, or, with no placement
/// (no evidence gathered), the run's `collapse` is the expanded view. The one answer both checker merges and the
/// checker's request read.
pub fn expanded(entry: &crate::types::ComponentEntry, collapse: crate::types::options::CollapseInheritedProps) -> bool {
    entry
        .relevance
        .as_ref()
        .map_or(collapse == crate::types::options::CollapseInheritedProps::None, |placement| placement.expanded())
}

/// Returns the curated list of notable HTML attribute prop names for a given element.
///
/// Used to populate `ComponentEntry.notable_inherited` — the subset of inherited
/// HTML props that are most relevant for documentation and prop tables.
pub fn notable_html_attrs(element: &str) -> &'static [&'static str] {
    match element {
        "button" => &[
            "onClick",
            "onKeyDown",
            "onKeyUp",
            "onFocus",
            "onBlur",
            "disabled",
            "type",
            "form",
            "name",
            "value",
            "tabIndex",
            "aria-label",
            "aria-describedby",
            "aria-expanded",
            "aria-pressed",
            "aria-haspopup",
        ],
        "input" => &[
            "onChange",
            "onInput",
            "onFocus",
            "onBlur",
            "value",
            "defaultValue",
            "placeholder",
            "type",
            "disabled",
            "readOnly",
            "required",
            "name",
            "min",
            "max",
            "pattern",
            "autoComplete",
            "checked",
            "defaultChecked",
        ],
        "a" => &["href", "target", "rel", "download", "onClick"],
        "textarea" => &[
            "onChange",
            "value",
            "defaultValue",
            "placeholder",
            "disabled",
            "readOnly",
            "required",
            "rows",
            "maxLength",
        ],
        "select" => &["onChange", "value", "defaultValue", "disabled", "multiple", "required"],
        "form" => &["onSubmit", "onReset", "action", "method", "encType", "noValidate"],
        "img" => &["src", "alt", "width", "height", "loading", "onLoad", "onError"],
        _ => &["onClick", "onFocus", "onBlur", "className", "style", "id", "tabIndex", "aria-label"],
    }
}

/// Whether an import specifier is React itself: `react`, a subpath of it, its `@types` package, or Preact's
/// compatibility layer. The extractor and the resolver both ask this, so they agree on which imports are React's.
pub(crate) fn is_react_module(specifier: &str) -> bool {
    specifier == "react"
        || specifier.starts_with("react/")
        || specifier == "@types/react"
        || specifier == "preact/compat"
}

/// Whether an import specifier is Preact: `preact` or a subpath of it, where its `h` lives.
pub(crate) fn is_preact_module(specifier: &str) -> bool {
    specifier == "preact" || specifier.starts_with("preact/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("react", true)]
    #[case("react/jsx-runtime", true)]
    #[case("@types/react", true)]
    #[case("preact/compat", true)]
    #[case("preact", false)]
    #[case("react-dom", false)]
    fn is_react_module_names_the_modules_that_declare_react_types(#[case] specifier: &str, #[case] expected: bool) {
        assert_eq!(is_react_module(specifier), expected);
    }

    #[test]
    fn intrinsic_tags_are_sorted_and_unique_so_the_search_is_sound() {
        assert!(INTRINSIC_TAGS.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[rstest]
    #[case("div", true)]
    #[case("a", true)]
    #[case("clipPath", true)]
    #[case("webview", true)]
    #[case("custom-widget", false)]
    #[case("Div", false)]
    #[case("", false)]
    fn is_intrinsic_tag_names_the_tags_react_declares_and_no_other_literal(#[case] name: &str, #[case] expected: bool) {
        assert_eq!(is_intrinsic_tag(name), expected);
    }

    #[rstest]
    #[case("preact", true)]
    #[case("preact/hooks", true)]
    #[case("preact-render-to-string", false)]
    #[case("react", false)]
    fn is_preact_module_names_preact_and_its_subpaths(#[case] specifier: &str, #[case] expected: bool) {
        assert_eq!(is_preact_module(specifier), expected);
    }

    // Every match arm in html_element_for, not a sample — including both
    // members of the `SVGAttributes | SVGProps` or-pattern as distinct cases
    // (textually distinct leaves even though they share an arm), and
    // AriaAttributes as its own case since it means something different from
    // the catch-all None (recognized-but-no-element, not unrecognized).
    #[rstest]
    #[case("ButtonHTMLAttributes", Some("button"))]
    #[case("InputHTMLAttributes", Some("input"))]
    #[case("TextareaHTMLAttributes", Some("textarea"))]
    #[case("SelectHTMLAttributes", Some("select"))]
    #[case("AnchorHTMLAttributes", Some("a"))]
    #[case("FormHTMLAttributes", Some("form"))]
    #[case("LabelHTMLAttributes", Some("label"))]
    #[case("ImgHTMLAttributes", Some("img"))]
    #[case("VideoHTMLAttributes", Some("video"))]
    #[case("AudioHTMLAttributes", Some("audio"))]
    #[case("TableHTMLAttributes", Some("table"))]
    #[case("AreaHTMLAttributes", Some("area"))]
    #[case("BaseHTMLAttributes", Some("base"))]
    #[case("BlockquoteHTMLAttributes", Some("blockquote"))]
    #[case("CanvasHTMLAttributes", Some("canvas"))]
    #[case("DataHTMLAttributes", Some("data"))]
    #[case("DelHTMLAttributes", Some("del"))]
    #[case("DetailsHTMLAttributes", Some("details"))]
    #[case("DialogHTMLAttributes", Some("dialog"))]
    #[case("EmbedHTMLAttributes", Some("embed"))]
    #[case("FieldsetHTMLAttributes", Some("fieldset"))]
    #[case("HtmlHTMLAttributes", Some("html"))]
    #[case("IframeHTMLAttributes", Some("iframe"))]
    #[case("InsHTMLAttributes", Some("ins"))]
    #[case("KeygenHTMLAttributes", Some("keygen"))]
    #[case("LiHTMLAttributes", Some("li"))]
    #[case("LinkHTMLAttributes", Some("link"))]
    #[case("MapHTMLAttributes", Some("map"))]
    #[case("MenuHTMLAttributes", Some("menu"))]
    #[case("MetaHTMLAttributes", Some("meta"))]
    #[case("MeterHTMLAttributes", Some("meter"))]
    #[case("QuoteHTMLAttributes", Some("q"))]
    #[case("ObjectHTMLAttributes", Some("object"))]
    #[case("OlHTMLAttributes", Some("ol"))]
    #[case("OptgroupHTMLAttributes", Some("optgroup"))]
    #[case("OptionHTMLAttributes", Some("option"))]
    #[case("OutputHTMLAttributes", Some("output"))]
    #[case("ParamHTMLAttributes", Some("param"))]
    #[case("ProgressHTMLAttributes", Some("progress"))]
    #[case("SlotHTMLAttributes", Some("slot"))]
    #[case("ScriptHTMLAttributes", Some("script"))]
    #[case("SourceHTMLAttributes", Some("source"))]
    #[case("StyleHTMLAttributes", Some("style"))]
    #[case("TimeHTMLAttributes", Some("time"))]
    #[case("TrackHTMLAttributes", Some("track"))]
    #[case("WebViewHTMLAttributes", Some("webview"))]
    #[case("TdHTMLAttributes", Some("td"))]
    #[case("ThHTMLAttributes", Some("th"))]
    #[case("ColHTMLAttributes", Some("col"))]
    #[case("ColgroupHTMLAttributes", Some("colgroup"))]
    #[case("HTMLAttributes", Some("div"))]
    #[case("DOMAttributes", Some("div"))]
    #[case("AriaAttributes", None)]
    #[case("SVGAttributes", None)]
    #[case("SVGProps", None)]
    #[case("HTMLProps", Some("div"))]
    #[case("UnknownAttributes", None)]
    #[case("", None)]
    fn test_html_element_for_table(#[case] input: &str, #[case] expected: Option<&str>) {
        assert_eq!(html_element_for(input), expected);
    }

    // Every match arm in html_element_from_type_arg, not a sample.
    #[rstest]
    #[case("HTMLAnchorElement", Some("a"))]
    #[case("HTMLButtonElement", Some("button"))]
    #[case("HTMLDivElement", Some("div"))]
    #[case("HTMLSpanElement", Some("span"))]
    #[case("HTMLFormElement", Some("form"))]
    #[case("HTMLImageElement", Some("img"))]
    #[case("HTMLInputElement", Some("input"))]
    #[case("HTMLLabelElement", Some("label"))]
    #[case("HTMLSelectElement", Some("select"))]
    #[case("HTMLTextAreaElement", Some("textarea"))]
    #[case("HTMLVideoElement", Some("video"))]
    #[case("HTMLAudioElement", Some("audio"))]
    #[case("HTMLParagraphElement", Some("p"))]
    #[case("HTMLUListElement", Some("ul"))]
    #[case("HTMLOListElement", Some("ol"))]
    #[case("HTMLLIElement", Some("li"))]
    #[case("HTMLTableElement", Some("table"))]
    #[case("HTMLTableRowElement", Some("tr"))]
    #[case("HTMLHRElement", Some("hr"))]
    #[case("HTMLPreElement", Some("pre"))]
    #[case("HTMLDListElement", Some("dl"))]
    #[case("HTMLDialogElement", Some("dialog"))]
    #[case("HTMLDetailsElement", Some("details"))]
    #[case("HTMLCanvasElement", Some("canvas"))]
    #[case("HTMLIFrameElement", Some("iframe"))]
    #[case("HTMLFieldSetElement", Some("fieldset"))]
    #[case("HTMLLegendElement", Some("legend"))]
    #[case("HTMLProgressElement", Some("progress"))]
    #[case("HTMLMeterElement", Some("meter"))]
    #[case("HTMLOptionElement", Some("option"))]
    #[case("HTMLOptGroupElement", Some("optgroup"))]
    #[case("HTMLOutputElement", Some("output"))]
    #[case("HTMLEmbedElement", Some("embed"))]
    #[case("HTMLObjectElement", Some("object"))]
    #[case("HTMLMapElement", Some("map"))]
    #[case("HTMLAreaElement", Some("area"))]
    #[case("HTMLBaseElement", Some("base"))]
    #[case("HTMLLinkElement", Some("link"))]
    #[case("HTMLMetaElement", Some("meta"))]
    #[case("HTMLScriptElement", Some("script"))]
    #[case("HTMLStyleElement", Some("style"))]
    #[case("HTMLSlotElement", Some("slot"))]
    #[case("HTMLSourceElement", Some("source"))]
    #[case("HTMLTrackElement", Some("track"))]
    #[case("HTMLTimeElement", Some("time"))]
    #[case("HTMLDataElement", Some("data"))]
    #[case("HTMLHtmlElement", Some("html"))]
    #[case("HTMLParamElement", Some("param"))]
    #[case("HTMLMenuElement", Some("menu"))]
    #[case("HTMLBodyElement", Some("body"))]
    #[case("HTMLHeadElement", Some("head"))]
    #[case("HTMLBRElement", Some("br"))]
    #[case("HTMLTemplateElement", Some("template"))]
    #[case("HTMLTitleElement", Some("title"))]
    #[case("HTMLTableCaptionElement", Some("caption"))]
    #[case("HTMLTableDataCellElement", Some("td"))]
    #[case("HTMLTableHeaderCellElement", Some("th"))]
    // One DOM type serves several tags, so the type names none of them.
    #[case("HTMLTableSectionElement", None)] // thead, tbody, tfoot
    #[case("HTMLTableCellElement", None)] // td, th
    #[case("HTMLTableColElement", None)] // col, colgroup
    #[case("HTMLHeadingElement", None)] // h1 to h6
    #[case("SVGSVGElement", Some("svg"))]
    #[case("SVGCircleElement", Some("circle"))]
    #[case("SVGPathElement", Some("path"))]
    #[case("SVGRectElement", Some("rect"))]
    #[case("SVGLineElement", Some("line"))]
    #[case("SVGGElement", Some("g"))]
    #[case("UnknownElement", None)]
    #[case("HTMLElement", None)] // the bare, unqualified name is deliberately NOT in this table
    #[case("", None)]
    fn test_html_element_from_type_arg_table(#[case] input: &str, #[case] expected: Option<&str>) {
        assert_eq!(html_element_from_type_arg(input), expected);
    }

    // ── is_react_builtin: every name in the hardcoded list, one case per
    // literal — not a sample — plus the `extra` HashSet's three distinct
    // behaviors (a name only in extra, a name in the hardcoded list even with
    // an unrelated extra set, and a name in neither).

    #[rstest]
    #[case("ReactNode")]
    #[case("ReactElement")]
    #[case("JSX.Element")]
    #[case("CSSProperties")]
    #[case("CSSObject")]
    #[case("SyntheticEvent")]
    #[case("MouseEvent")]
    #[case("KeyboardEvent")]
    #[case("ChangeEvent")]
    #[case("FocusEvent")]
    #[case("FormEvent")]
    #[case("DragEvent")]
    #[case("TouchEvent")]
    #[case("WheelEvent")]
    #[case("AnimationEvent")]
    #[case("TransitionEvent")]
    #[case("ClipboardEvent")]
    #[case("CompositionEvent")]
    #[case("MouseEventHandler")]
    #[case("KeyboardEventHandler")]
    #[case("ChangeEventHandler")]
    #[case("FocusEventHandler")]
    #[case("FormEventHandler")]
    #[case("DragEventHandler")]
    #[case("TouchEventHandler")]
    #[case("WheelEventHandler")]
    #[case("AnimationEventHandler")]
    #[case("TransitionEventHandler")]
    #[case("ClipboardEventHandler")]
    #[case("CompositionEventHandler")]
    #[case("PointerEventHandler")]
    #[case("ReactEventHandler")]
    #[case("SubmitEventHandler")]
    #[case("InputEventHandler")]
    #[case("ToggleEventHandler")]
    #[case("FC")]
    #[case("FunctionComponent")]
    #[case("VFC")]
    #[case("VoidFunctionComponent")]
    #[case("ComponentType")]
    #[case("PropsWithChildren")]
    #[case("PropsWithRef")]
    #[case("RefObject")]
    #[case("Ref")]
    #[case("ForwardedRef")]
    #[case("MutableRefObject")]
    #[case("RefCallback")]
    #[case("LegacyRef")]
    #[case("Context")]
    #[case("Consumer")]
    #[case("Provider")]
    #[case("ComponentPropsWithoutRef")]
    #[case("ComponentPropsWithRef")]
    #[case("ComponentProps")]
    #[case("ElementRef")]
    #[case("ElementType")]
    #[case("ReactPortal")]
    #[case("ReactFragment")]
    #[case("ReactChild")]
    #[case("ForwardRefExoticComponent")]
    #[case("RefAttributes")]
    #[case("ComponentRef")]
    #[case("JSXElementConstructor")]
    #[case("SVGAttributes")]
    #[case("SVGProps")]
    #[case("HTMLProps")]
    fn is_react_builtin_recognizes_every_hardcoded_name(#[case] name: &str) {
        let empty = rustc_hash::FxHashSet::default();
        assert!(is_react_builtin(name, &empty), "expected '{name}' to be recognized as a builtin");
    }

    #[test]
    fn is_react_builtin_rejects_a_name_in_neither_the_hardcoded_list_nor_extra() {
        let empty = rustc_hash::FxHashSet::default();
        assert!(!is_react_builtin("SomeProjectSpecificType", &empty));
    }

    #[test]
    fn is_react_builtin_recognizes_a_name_present_only_in_extra() {
        let mut extra = rustc_hash::FxHashSet::default();
        extra.insert(compact_str::CompactString::from("MyLibraryVariant"));
        assert!(is_react_builtin("MyLibraryVariant", &extra));
        // Sanity: a name NOT in extra and not hardcoded still isn't recognized,
        // proving `extra` isn't accidentally matching everything.
        assert!(!is_react_builtin("SomeOtherType", &extra));
    }

    #[test]
    fn is_react_builtin_recognizes_a_hardcoded_name_even_with_an_unrelated_extra_set() {
        let mut extra = rustc_hash::FxHashSet::default();
        extra.insert(compact_str::CompactString::from("MyLibraryVariant"));
        assert!(
            is_react_builtin("ReactNode", &extra),
            "the hardcoded list must not be masked by a non-empty extra set"
        );
    }

    // ── notable_html_attrs: exact content for every named element, not just
    // non-empty — a curated list is exactly the kind of data a "looks
    // roughly right" check would silently let drift.

    #[test]
    fn notable_html_attrs_button_is_exact() {
        assert_eq!(
            notable_html_attrs("button"),
            &[
                "onClick",
                "onKeyDown",
                "onKeyUp",
                "onFocus",
                "onBlur",
                "disabled",
                "type",
                "form",
                "name",
                "value",
                "tabIndex",
                "aria-label",
                "aria-describedby",
                "aria-expanded",
                "aria-pressed",
                "aria-haspopup",
            ]
        );
    }

    #[test]
    fn notable_html_attrs_input_is_exact() {
        assert_eq!(
            notable_html_attrs("input"),
            &[
                "onChange",
                "onInput",
                "onFocus",
                "onBlur",
                "value",
                "defaultValue",
                "placeholder",
                "type",
                "disabled",
                "readOnly",
                "required",
                "name",
                "min",
                "max",
                "pattern",
                "autoComplete",
                "checked",
                "defaultChecked",
            ]
        );
    }

    #[test]
    fn notable_html_attrs_anchor_is_exact() {
        assert_eq!(notable_html_attrs("a"), &["href", "target", "rel", "download", "onClick"]);
    }

    #[test]
    fn notable_html_attrs_textarea_is_exact() {
        assert_eq!(
            notable_html_attrs("textarea"),
            &[
                "onChange",
                "value",
                "defaultValue",
                "placeholder",
                "disabled",
                "readOnly",
                "required",
                "rows",
                "maxLength"
            ]
        );
    }

    #[test]
    fn notable_html_attrs_select_is_exact() {
        assert_eq!(
            notable_html_attrs("select"),
            &["onChange", "value", "defaultValue", "disabled", "multiple", "required"]
        );
    }

    #[test]
    fn notable_html_attrs_form_is_exact() {
        assert_eq!(notable_html_attrs("form"), &["onSubmit", "onReset", "action", "method", "encType", "noValidate"]);
    }

    #[test]
    fn notable_html_attrs_img_is_exact() {
        assert_eq!(notable_html_attrs("img"), &["src", "alt", "width", "height", "loading", "onLoad", "onError"]);
    }

    #[test]
    fn notable_html_attrs_falls_back_to_the_generic_default_for_an_unrecognized_element() {
        let generic = &["onClick", "onFocus", "onBlur", "className", "style", "id", "tabIndex", "aria-label"];
        assert_eq!(notable_html_attrs("div"), generic);
        assert_eq!(notable_html_attrs("span"), generic);
        assert_eq!(notable_html_attrs(""), generic, "an empty element name should also hit the generic default");
    }

    #[test]
    fn a_notable_inherited_row_is_visible_and_wanted_from_the_checker() {
        // A member the body reads from a collapsed source is kept typed in `notableInherited`: both checker merges keep
        // it and the checker's request names it, as for a row in `props`.
        let prop = |name: &str| {
            let prop = crate::types::output::ParsedProp::new(
                name.to_owned(),
                crate::types::output::PropType::Any,
                false,
                None,
                String::new(),
                std::collections::BTreeMap::new(),
                None,
                vec![],
            );
            (name.to_owned(), std::sync::Arc::new(prop))
        };
        let entry = crate::types::ComponentEntry {
            relevance: None,
            display_name: "Button".to_owned(),
            file_path: "/p/button.tsx".into(),
            description: String::new(),
            props: [prop("variant")].into_iter().collect(),
            inheritance: vec![],
            notable_inherited: [prop("title")].into_iter().collect(),
            discriminant_prop: None,
            composes: vec![],
            tags: std::collections::BTreeMap::new(),
            methods: vec![],
            detected_by: crate::types::DetectionRule::FunctionDeclaration,
            exported: true,
            exports: vec![crate::types::ComponentExport::named("Button")],
        };
        let visible = visible_rows(&entry);
        assert_eq!(visible.iter().map(String::as_str).collect::<Vec<_>>(), ["title", "variant"]);
        let curated = crate::pipeline::HtmlAttributeMode::Curated;
        assert!(checker_prop_kept(curated, "title", true, &visible));
        assert!(!checker_prop_kept(curated, "onClick", true, &visible));
        let wanted = react_props_wanted_for(curated, &entry).expect("curated names what it wants");
        assert!(wanted.contains("title") && wanted.contains("variant") && !wanted.contains("onClick"));
        // A name use puts forward is a row unless a structural layer already holds it, which relevance placed.
        let layer = crate::types::output::InheritedLayer {
            type_name: "HTMLAttributes".to_owned(),
            file_name: "/p/node_modules/@types/react/index.d.ts".to_owned(),
            omitted: vec![],
            html_element: Some("div".to_owned()),
            total_props: 1,
            members: vec!["onClick".to_owned()],
            used: vec![],
        };
        let placement = crate::relevance::Placement::reading(&["children", "onClick"]);
        let read = crate::types::ComponentEntry {
            inheritance: vec![layer],
            relevance: Some(std::sync::Arc::new(placement)),
            ..entry
        };
        assert_eq!(visible_rows(&read).into_iter().collect::<Vec<_>>(), ["children", "title", "variant"]);
    }
}
