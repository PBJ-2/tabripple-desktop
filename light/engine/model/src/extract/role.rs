//! 요소의 역할(role).
//!
//! 근거: WAI-ARIA 1.2 6장(역할 목록), ARIA in HTML(<https://www.w3.org/TR/html-aria/>)의 요소별 암묵 역할,
//! HTML Accessibility API Mappings 1.0의 보충 규칙. 실제 OS 접근성 트리와 같다고 주장하지 않는다(설계 2.3).
use crate::dom::{Document, ElementData, NodeKey};
use html5ever::{local_name, ns};

/// 작성자가 지정할 수 있는 ARIA 1.2 역할(추상 역할 제외).
const ROLES: &[&str] = &[
    "alert", "alertdialog", "application", "article", "banner", "blockquote", "button", "caption", "cell", "checkbox", "code", "columnheader", "combobox", "complementary", "contentinfo", "definition", "deletion", "dialog",
    "directory", "document", "emphasis", "feed", "figure", "form", "generic", "grid", "gridcell", "group", "heading", "img", "insertion", "link", "list", "listbox", "listitem", "log", "main", "mark", "math", "menu", "menubar",
    "menuitem", "menuitemcheckbox", "menuitemradio", "meter", "navigation", "none", "note", "option", "paragraph", "presentation", "progressbar", "radio", "radiogroup", "region", "row", "rowgroup", "rowheader", "scrollbar",
    "search", "searchbox", "separator", "slider", "spinbutton", "status", "strong", "subscript", "superscript", "switch", "tab", "table", "tablist", "tabpanel", "term", "textbox", "time", "timer", "toolbar", "tooltip", "tree",
    "treegrid", "treeitem",
];

/// `role` 속성의 토큰 중 처음으로 알려진 역할(ARIA 1.2 5.4: 모르는 토큰은 건너뛴다). 없으면 None.
pub(crate) fn explicit_role(e: &ElementData) -> Option<&'static str> {
    let v = e.attr("role")?;
    v.split_ascii_whitespace().find_map(|tok| {
        let t = tok.to_ascii_lowercase();
        ROLES.iter().copied().find(|r| *r == t)
    })
}

/// 역할을 정하는 데 조상에서 알아야 하는 맥락.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct RoleCtx {
    /// article·aside·main·nav·section 안(header·footer가 landmark가 아니게 된다).
    pub in_sectioning: bool,
}

fn input_role(e: &ElementData) -> Option<&'static str> {
    let t = e.attr("type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_default();
    let has_list = e.attr("list").is_some();
    Some(match t.as_str() {
        "button" | "submit" | "reset" | "image" => "button",
        "checkbox" => "checkbox",
        "radio" => "radio",
        "range" => "slider",
        "number" => "spinbutton",
        "search" => {
            if has_list {
                "combobox"
            } else {
                "searchbox"
            }
        }
        "hidden" | "color" | "date" | "datetime-local" | "file" | "month" | "time" | "week" => return None,
        // text·email·tel·url·password와 모르는 값(= text)
        _ => {
            if has_list {
                "combobox"
            } else {
                "textbox"
            }
        }
    })
}

fn has_name_attr(e: &ElementData) -> bool {
    let nonempty = |n: &str| e.attr(n).is_some_and(|v| !v.trim().is_empty());
    nonempty("aria-label") || nonempty("aria-labelledby") || nonempty("title")
}

fn in_grid(doc: &Document, key: NodeKey) -> bool {
    let mut cur = doc.parent(key);
    for _ in 0..4 {
        let Some(k) = cur else { return false };
        if let Some(e) = doc.element(k) {
            if let Some(r) = explicit_role(e) {
                return r == "grid" || r == "treegrid";
            }
            if e.is_html(&local_name!("table")) {
                return false;
            }
        }
        cur = doc.parent(k);
    }
    false
}

/// 요소의 역할. 일반(generic)이거나 역할이 없으면 None. `presentation`·`none`은 Some으로 돌려준다(호출자가 투명 처리).
pub(crate) fn role_of(doc: &Document, key: NodeKey, ctx: RoleCtx) -> Option<&'static str> {
    let e = doc.element(key)?;
    if let Some(r) = explicit_role(e) {
        // generic을 명시한 것은 역할 없음과 같다
        return if r == "generic" { None } else { Some(r) };
    }
    if e.ns == ns!(svg) {
        // SVG: 그래픽 문서 요소 중 이름이 있는 것만 의미가 있다
        return if &*e.local == "svg" && has_name_attr(e) { Some("img") } else { None };
    }
    if e.ns == ns!(mathml) {
        return if &*e.local == "math" { Some("math") } else { None };
    }
    if e.ns != ns!(html) {
        return None;
    }
    let has_href = e.attr("href").is_some();
    Some(match &*e.local {
        "a" | "area" if has_href => "link",
        "article" => "article",
        "aside" => "complementary",
        "blockquote" => "blockquote",
        "button" => "button",
        "caption" => "caption",
        "code" => "code",
        "datalist" => "listbox",
        "dd" => "definition",
        "del" => "deletion",
        "details" | "fieldset" | "optgroup" => "group",
        "dfn" | "dt" => "term",
        "dialog" => "dialog",
        "em" => "emphasis",
        "figure" => "figure",
        "footer" if !ctx.in_sectioning => "contentinfo",
        "header" if !ctx.in_sectioning => "banner",
        "form" if has_name_attr(e) => "form",
        "section" if has_name_attr(e) => "region",
        "h1" => "heading",
        "h2" => "heading",
        "h3" => "heading",
        "h4" => "heading",
        "h5" => "heading",
        "h6" => "heading",
        "hr" => "separator",
        "img" => {
            // alt=""는 장식 이미지(ARIA in HTML: presentation). alt가 없으면 이미지로 본다.
            if e.attr("alt").is_some_and(|a| a.trim().is_empty()) && !has_name_attr(e) {
                "presentation"
            } else {
                "img"
            }
        }
        "input" => return input_role(e),
        "ins" => "insertion",
        "li" => "listitem",
        "main" => "main",
        "mark" => "mark",
        "math" => "math",
        "menu" | "ol" | "ul" => "list",
        "meter" => "meter",
        "nav" => "navigation",
        "option" => "option",
        "output" => "status",
        "p" => "paragraph",
        "progress" => "progressbar",
        "search" => "search",
        "select" => {
            let multiple = e.attr("multiple").is_some();
            let size = e.attr("size").and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
            if multiple || size > 1 {
                "listbox"
            } else {
                "combobox"
            }
        }
        "strong" => "strong",
        "sub" => "subscript",
        "sup" => "superscript",
        "table" => "table",
        "tbody" | "thead" | "tfoot" => "rowgroup",
        "td" => {
            if in_grid(doc, key) {
                "gridcell"
            } else {
                "cell"
            }
        }
        "textarea" => "textbox",
        "th" => {
            if e.attr("scope").is_some_and(|s| s.trim().eq_ignore_ascii_case("row")) {
                "rowheader"
            } else {
                "columnheader"
            }
        }
        "time" => "time",
        "tr" => "row",
        _ => return None,
    })
}

/// 이름을 내용에서 얻는 역할(ARIA 1.2 "Name From: contents").
pub(crate) fn name_from_content(role: &str) -> bool {
    matches!(
        role,
        "button" | "cell" | "checkbox" | "columnheader" | "gridcell" | "heading" | "link" | "menuitem" | "menuitemcheckbox" | "menuitemradio" | "option" | "radio" | "row" | "rowheader" | "switch" | "tab" | "tooltip" | "treeitem"
    )
}

/// 스냅샷에서 줄을 만들지 않고 자식만 내보내는 역할(일반 래퍼와 문장 안의 강조 표지 등).
pub(crate) fn is_transparent(role: Option<&str>) -> bool {
    matches!(
        role,
        None | Some("presentation" | "none" | "generic" | "emphasis" | "strong" | "code" | "deletion" | "insertion" | "subscript" | "superscript" | "time" | "mark" | "rowgroup")
    )
}

/// 이름을 한 줄에 싣고 자식 글자는 되풀이하지 않는 역할(자식 중 역할이 있는 요소만 아래에 나온다).
pub(crate) fn is_leaf_text_role(role: &str) -> bool {
    matches!(role, "button" | "checkbox" | "heading" | "link" | "menuitem" | "menuitemcheckbox" | "menuitemradio" | "option" | "radio" | "switch" | "tab" | "tooltip" | "treeitem")
}

/// 이 역할(요소)이 landmark·sectioning이라 그 안의 header·footer가 landmark가 아니게 되는가.
pub(crate) fn sectioning_tag(e: &ElementData) -> bool {
    e.ns == ns!(html) && matches!(&*e.local, "article" | "aside" | "main" | "nav" | "section")
}
