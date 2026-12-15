//! 접근성 트리(`Accessibility.getFullAXTree`) → LLM용 압축 스냅샷(순수, CDP를 모른다).
//!
//! 형식은 Playwright·ego-browser의 aria 스냅샷을 따른다: 들여쓴 `- 역할 "이름" [ref=e12] [속성]` 줄.
//! ego-browser의 압축 규칙(MIT, THIRD_PARTY_NOTICES.md)을 옮겼다: 빈 글자·이름 없는 빈 컨테이너 제거, 이름 없는 컨테이너는 자식으로 대체,
//! 이름 있거나 의미 있는 컨테이너·이미지·iframe은 유지, 순서와 참조 번호는 보존한다.
//! 요소 번호는 `refs::Registry`가 정하므로 같은 노드는 다시 찍어도 같은 번호다. 크기는 `max_chars`로 묶는다.
use crate::refs::{NodeKey, Registry, format_ref};
use serde_json::Value;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Default)]
pub struct AxNode {
    pub id: String,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub ignored: bool,
    pub backend: Option<i64>,
    pub children: Vec<String>,
    pub props: HashMap<String, Value>,
    /// 이 노드의 이름을 대는 라벨 노드들의 백엔드 id.
    pub labelled_by: Vec<i64>,
    /// 이름이 실제로 나온 곳(`name.sources`에서 값이 있고 밀려나지 않은 첫 항목): (종류, 속성 또는 기본 출처). 예: ("attribute", "aria-label"), ("contents", "").
    pub name_from: Option<(String, String)>,
}

/// `name.sources`에서 이름이 실제로 나온 곳을 고른다(값이 있고 다른 출처에 밀려나지 않은 첫 항목).
fn name_source(name: Option<&Value>) -> Option<(String, String)> {
    let src = name?.get("sources")?.as_array()?.iter().find(|s| s.get("value").is_some() && s.get("superseded").and_then(Value::as_bool) != Some(true))?;
    let field = |k: &str| src.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let detail = if src.get("attribute").is_some() { field("attribute") } else { field("nativeSource") };
    Some((field("type"), detail))
}

/// `{"nodes": [...]}` 응답을 읽는다.
pub fn parse_ax(v: &Value) -> Vec<AxNode> {
    let s = |x: &Value| x.get("value").map(|v| match v { Value::String(s) => s.clone(), other => other.to_string() });
    v.get("nodes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|n| {
                    let mut props = HashMap::new();
                    let mut labelled_by = Vec::new();
                    for p in n.get("properties").and_then(Value::as_array).into_iter().flatten() {
                        let Some(name) = p.get("name").and_then(Value::as_str) else { continue };
                        if name == "labelledby" {
                            for r in p.pointer("/value/relatedNodes").and_then(Value::as_array).into_iter().flatten() {
                                if let Some(b) = r.get("backendDOMNodeId").and_then(Value::as_i64) {
                                    labelled_by.push(b);
                                }
                            }
                        }
                        props.insert(name.to_string(), p.pointer("/value/value").cloned().unwrap_or(Value::Null));
                    }
                    AxNode {
                        id: n.get("nodeId").and_then(Value::as_str).unwrap_or("").to_string(),
                        role: n.pointer("/role/value").and_then(Value::as_str).unwrap_or("").to_string(),
                        name: n.get("name").and_then(s).unwrap_or_default(),
                        value: n.get("value").and_then(s).filter(|v| !v.is_empty()),
                        ignored: n.get("ignored").and_then(Value::as_bool).unwrap_or(false),
                        backend: n.get("backendDOMNodeId").and_then(Value::as_i64),
                        children: n.get("childIds").and_then(Value::as_array).map(|c| c.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
                        props,
                        labelled_by,
                        name_from: name_source(n.get("name")),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 한 프레임 문서의 트리와 그 출처.
#[derive(Debug, Clone, Default)]
pub struct FrameDump {
    pub frame: String,
    pub session: String,
    pub url: String,
    pub loader: String,
    pub nodes: Vec<AxNode>,
    /// 이 프레임을 담은 iframe 요소: (그 요소를 가진 세션, 그 세션 안의 백엔드 노드 id). 최상위 프레임은 None.
    /// 백엔드 노드 id는 렌더러 프로세스 안에서 유일하므로 프레임 id 없이도 요소를 가린다.
    pub owner: Option<(String, i64)>,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// 참조 번호가 붙는 요소(와 맥락이 되는 제목)만 남긴다.
    pub interactive_only: bool,
    pub max_chars: usize,
    /// 이 노드의 하위 트리만 찍는다(부분 스냅샷: 다른 번호를 비활성으로 돌리지 않는다).
    pub root: Option<NodeKey>,
    /// 입력칸의 값을 모두 가린다(사용자 탭: 사용자가 쓰던 글을 에이전트에게 보이지 않는다).
    pub hide_values: bool,
    /// 값을 늘 가리는 요소(비밀번호 칸): (세션, 백엔드 노드 id).
    pub secret: std::collections::HashSet<(String, i64)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Built {
    pub text: String,
    pub truncated: bool,
    /// 글자 수 제한으로 못 보인 줄 수.
    pub omitted_lines: usize,
    /// 이번에 번호를 받은(또는 되찾은) 요소 수.
    pub refs: usize,
    /// 내용을 못 가져온 iframe의 수.
    pub missing_frames: usize,
    /// 트리를 만드는 도중 깊이·노드 수·글자 수 상한에 닿아 일부를 만들지 않았다(이유는 글에도 적힌다).
    pub tree_cut: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Node,
    Text,
    /// iframe 요소. 내용은 `children`에 들어간다.
    Frame { loaded: bool },
}

#[derive(Debug, Clone)]
struct Item {
    kind: Kind,
    role: String,
    name: String,
    value: Option<String>,
    flags: Vec<String>,
    href: Option<String>,
    frame: String,
    session: String,
    loader: String,
    backend: Option<i64>,
    interactive: bool,
    /// 이름이 곧 값이다(값과 이름이 같아 `value`를 따로 두지 않았다: 고른 글로 이름이 정해지는 콤보박스 등).
    value_named: bool,
    children: Vec<Item>,
}

const MAX_NAME: usize = 200;
/// 트리를 만들 때의 깊이 상한. 적대적인 페이지가 수만 겹으로 중첩해도 재귀가 스택을 넘기지 않게 한다(이 안에서는 재귀가 안전하다).
const MAX_DEPTH: usize = 256;
/// 한 번에 변환하는 접근성 노드 수의 상한.
const MAX_NODES: usize = 100_000;
/// 변환하는 글자 수 상한은 `max_chars`의 이 배수(최소 `MIN_CHAR_BUDGET`)다: 걷어 내는 노드가 있으므로 출력 한도보다 넉넉히 잡는다.
const CHAR_BUDGET_FACTOR: usize = 50;
const MIN_CHAR_BUDGET: usize = 500_000;

const INTERACTIVE: &[&str] = &[
    "link", "button", "textbox", "searchbox", "combobox", "checkbox", "radio", "switch", "slider", "spinbutton", "menuitem",
    "menuitemcheckbox", "menuitemradio", "tab", "treeitem", "option", "DisclosureTriangle", "Iframe", "listbox",
];
const NEVER_REF: &[&str] = &["RootWebArea", "StaticText", "paragraph", "heading", "generic", "none", "presentation", "WebArea", "Section", "list", "listitem", "image", "img"];
/// 이름이 없어도 구조를 보여 주므로 남기는 역할.
const KEEP: &[&str] = &[
    "heading", "list", "listitem", "table", "row", "cell", "gridcell", "columnheader", "rowheader", "rowgroup", "grid", "navigation", "main", "banner",
    "contentinfo", "complementary", "form", "search", "region", "dialog", "alertdialog", "alert", "status", "img", "image", "figure", "article", "menu",
    "menubar", "toolbar", "tablist", "tabpanel", "tree", "listbox", "combobox", "separator",
];
/// 이름이 안의 글자에서 나오는 역할: 같은 글자의 자식 텍스트는 겹치므로 뺀다.
const NAMED_FROM_CONTENT: &[&str] = &["link", "button", "heading", "tab", "menuitem", "menuitemcheckbox", "menuitemradio", "option", "treeitem", "cell", "columnheader", "rowheader", "gridcell", "listitem", "figure", "img", "image", "status", "alert"];

pub fn normalize(s: &str) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > MAX_NAME {
        let cut: String = t.chars().take(MAX_NAME).collect();
        format!("{cut}…")
    } else {
        t
    }
}

fn truthy(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Bool(true))) || matches!(v, Some(Value::String(s)) if s == "true")
}

struct Ctx<'a> {
    dumps: &'a [FrameDump],
    nodes: Cell<usize>,
    chars: Cell<usize>,
    char_budget: usize,
    /// 노드 수·글자 수 상한에 닿았다: 이후의 모든 노드를 거절한다.
    stop: Cell<Option<&'static str>>,
    /// 너무 깊은 가지를 잘랐다(다른 가지는 계속 읽는다).
    too_deep: Cell<bool>,
    /// 입력값을 가린다(`Options::hide_values`): 편집 가능한 영역(contenteditable)의 글을 만들지 않는다.
    hide_values: bool,
}

impl Ctx<'_> {
    fn new(dumps: &[FrameDump], max_chars: usize, hide_values: bool) -> Ctx<'_> {
        let char_budget = if max_chars == 0 { usize::MAX } else { max_chars.saturating_mul(CHAR_BUDGET_FACTOR).max(MIN_CHAR_BUDGET) };
        Ctx { dumps, nodes: Cell::new(0), chars: Cell::new(0), char_budget, stop: Cell::new(None), too_deep: Cell::new(false), hide_values }
    }

    /// 상한에 닿아 잘랐다면 그 이유.
    fn cut_reason(&self) -> Option<&'static str> {
        self.stop.get().or(self.too_deep.get().then_some("nesting depth limit"))
    }

    /// 이 노드를 변환해도 되는가.
    fn admit(&self, n: &AxNode, depth: usize) -> bool {
        if self.stop.get().is_some() {
            return false;
        }
        if depth > MAX_DEPTH {
            self.too_deep.set(true);
            return false;
        }
        let nodes = self.nodes.get() + 1;
        let chars = self.chars.get().saturating_add(n.name.len() + n.value.as_ref().map_or(0, String::len));
        self.nodes.set(nodes);
        self.chars.set(chars);
        if nodes > MAX_NODES {
            self.stop.set(Some("node count limit"));
        } else if chars > self.char_budget {
            self.stop.set(Some("text size limit"));
        }
        self.stop.get().is_none()
    }

    /// 이 문서의 루트(부모가 없는 노드) 자식들을 Item으로.
    fn convert_doc(&self, d: &FrameDump, depth: usize) -> Vec<Item> {
        let by_id: HashMap<&str, &AxNode> = d.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let child_ids: HashSet<&str> = d.nodes.iter().flat_map(|n| n.children.iter().map(String::as_str)).collect();
        let labels: HashSet<i64> = d.nodes.iter().flat_map(|n| n.labelled_by.iter().copied()).collect();
        let mut out = Vec::new();
        // 첫 노드(없으면 부모 없는 노드들)가 루트
        let roots: Vec<&AxNode> = match d.nodes.first() {
            Some(first) if !child_ids.contains(first.id.as_str()) => vec![first],
            _ => d.nodes.iter().filter(|n| !child_ids.contains(n.id.as_str())).collect(),
        };
        let by_backend: HashMap<i64, &AxNode> = if self.hide_values { d.nodes.iter().filter_map(|n| n.backend.map(|b| (b, n))).collect() } else { HashMap::new() };
        let mut seen = HashSet::new();
        for r in roots {
            out.extend(self.convert(d, r, &by_id, &by_backend, &labels, &mut seen, false, depth));
        }
        out
    }

    /// 편집 가능한 영역 자체의 이름이 그 영역의 글(사용자가 쓴 값)에서 나올 수 없는가. 확실할 때만 true다:
    /// 작성자가 정한 속성(aria-label, title, 자리 표시 글)이거나, aria-labelledby가 가리키는 노드와 그 하위에 편집 가능한 노드가 하나도 없을 때.
    /// 내용에서 나온 이름, 알 수 없는 출처, 찾지 못한 라벨, 너무 큰 라벨은 모두 false(가린다).
    fn name_outside_editable(&self, n: &AxNode, by_id: &HashMap<&str, &AxNode>, by_backend: &HashMap<i64, &AxNode>) -> bool {
        /// 라벨 하위를 살피는 노드 수 상한(라벨 하나가 아주 커도 이름 하나에 드는 일을 묶는다).
        const LABEL_WALK: usize = 2_000;
        let Some((kind, detail)) = &n.name_from else { return false };
        match (kind.as_str(), detail.as_str()) {
            ("attribute", "aria-label" | "title") | ("placeholder", _) => true,
            ("relatedElement", "aria-labelledby") if !n.labelled_by.is_empty() => {
                let mut stack: Vec<&AxNode> = Vec::new();
                for b in &n.labelled_by {
                    match by_backend.get(b) {
                        Some(l) => stack.push(l),
                        None => return false,
                    }
                }
                let mut walked = 0;
                let mut seen = HashSet::new();
                while let Some(x) = stack.pop() {
                    walked += 1;
                    if walked > LABEL_WALK || x.props.get("editable").is_some_and(|v| !v.is_null()) {
                        return false;
                    }
                    if seen.insert(x.id.as_str()) {
                        stack.extend(x.children.iter().filter_map(|c| by_id.get(c.as_str()).copied()));
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// 재귀는 `MAX_DEPTH`로 묶여 있다: 그보다 깊은 가지는 만들지 않고 `cut_reason`에 남긴다.
    #[allow(clippy::too_many_arguments)]
    fn convert(
        &self,
        d: &FrameDump,
        n: &AxNode,
        by_id: &HashMap<&str, &AxNode>,
        by_backend: &HashMap<i64, &AxNode>,
        labels: &HashSet<i64>,
        seen: &mut HashSet<String>,
        in_menu: bool,
        depth: usize,
    ) -> Vec<Item> {
        if !self.admit(n, depth) || !seen.insert(n.id.clone()) {
            return Vec::new();
        }
        let role = n.role.as_str();
        // 기본 `<select>`의 옵션(콤보박스 → MenuListPopup → option)만 `select`로 고른다. ARIA 콤보박스가 aria-owns·aria-controls로 품은
        // 열린 목록(listbox)의 옵션은 눌러서 고르므로 번호를 준다(예전에는 콤보박스 아래 옵션을 모두 빼서 조작 전용 스냅샷에 나오지 않았다)
        let in_menu_here = in_menu || role == "MenuListPopup";
        let kids = |seen: &mut HashSet<String>| -> Vec<Item> {
            n.children.iter().filter_map(|c| by_id.get(c.as_str())).flat_map(|c| self.convert(d, c, by_id, by_backend, labels, seen, in_menu_here, depth + 1)).collect()
        };
        match role {
            "InlineTextBox" | "LineBreak" => return Vec::new(),
            "StaticText" => {
                let t = normalize(&n.name);
                if t.is_empty() {
                    return Vec::new();
                }
                return vec![Item { kind: Kind::Text, role: "text".into(), name: t, ..self.blank(d) }];
            }
            // 입력칸의 이름이 된 라벨: 글은 이름과 겹치므로 빼되, 라벨이 감싼 입력칸·링크 같은 요소는 남긴다(`<label>이름: <input></label>`)
            "LabelText" if n.backend.is_some_and(|b| labels.contains(&b)) => {
                let mut children = kids(seen);
                drop_label_text(&mut children);
                return children;
            }
            "Iframe" => {
                let name = normalize(&n.name);
                let child = n.backend.and_then(|b| self.dumps.iter().find(|x| x.owner.as_ref().is_some_and(|(sess, ob)| *sess == d.session && *ob == b)));
                let children = child.map(|c| self.convert_doc(c, depth + 1)).unwrap_or_default();
                let mut flags = Vec::new();
                if let Some(c) = child {
                    flags.push(format!("url={}", short_url(&c.url)));
                }
                return vec![Item {
                    kind: Kind::Frame { loaded: child.is_some() },
                    role: "iframe".into(),
                    name,
                    flags,
                    backend: n.backend,
                    interactive: n.backend.is_some(),
                    children,
                    ..self.blank(d)
                }];
            }
            _ => {}
        }
        let mut name = normalize(&n.name);
        let editable = self.hide_values && n.props.get("editable").is_some_and(|v| !v.is_null());
        // 편집 가능한 영역 자체의 이름도 그 글에서 나올 수 있다(내용이 이름이 되는 제목, 자기 글을 가리키는 aria-labelledby): 글에서 나올 수 없다고 확실할 때만 남긴다
        if editable && !name.is_empty() && !self.name_outside_editable(n, by_id, by_backend) {
            name.clear();
        }
        let focusable = truthy(n.props.get("focusable"));
        let interactive = (INTERACTIVE.contains(&role) || (focusable && !NEVER_REF.contains(&role) && !n.ignored)) && !n.ignored && n.backend.is_some();
        // 콤보박스 메뉴 안의 옵션은 `select`로 고르므로 번호를 주지 않는다
        let interactive = interactive && !(role == "option" && in_menu);
        let transparent = n.ignored
            || matches!(role, "none" | "presentation" | "RootWebArea" | "WebArea" | "MenuListPopup" | "LabelText" | "paragraph" | "Section" | "Pre")
            || (!KEEP.contains(&role) && name.is_empty() && !interactive);
        let mut children = kids(seen);
        // 편집 가능한 영역(contenteditable)의 글은 사용자가 쓴 값이다. 그 영역은 이름 없는 감싸개라 글이 바깥으로 올라오므로 여기서 걷어 낸다.
        // 안의 요소(링크·제목 등)의 이름도 그 글에서 나오므로 함께 지운다
        if editable {
            drop_text(&mut children);
            fn unname(items: &mut [Item]) {
                for c in items {
                    c.name.clear();
                    c.value = None;
                    c.href = None;
                    unname(&mut c.children);
                }
            }
            unname(&mut children);
        }
        if transparent {
            return children;
        }
        let mut flags = Vec::new();
        let p = |k: &str| n.props.get(k);
        if role == "heading" {
            if let Some(l) = p("level").and_then(Value::as_i64) {
                flags.push(format!("level={l}"));
            }
        }
        if let Some(Value::String(c)) = p("checked") {
            flags.push(if c == "true" { "checked".to_string() } else { format!("checked={c}") });
        }
        if truthy(p("disabled")) {
            flags.push("disabled".into());
        }
        if let Some(Value::Bool(e)) = p("expanded") {
            flags.push(format!("expanded={e}"));
        }
        if let Some(Value::String(pr)) = p("pressed") {
            flags.push(format!("pressed={pr}"));
        }
        for (k, label) in [("selected", "selected"), ("required", "required"), ("readonly", "readonly"), ("focused", "focused"), ("modal", "modal")] {
            if truthy(p(k)) && !(k == "focused" && role == "RootWebArea") {
                flags.push(label.into());
            }
        }
        if p("invalid").is_some_and(|v| matches!(v, Value::String(s) if s == "true")) {
            flags.push("invalid".into());
        }
        let href = (role == "link").then(|| p("url").and_then(Value::as_str).map(short_url)).flatten();
        let value = n.value.as_ref().map(|v| normalize(v)).filter(|v| !v.is_empty());
        let value_named = value.as_ref().is_some_and(|v| *v == name);
        let value = value.filter(|_| !value_named);
        vec![Item { kind: Kind::Node, role: role.to_string(), name, value, flags, href, backend: n.backend, interactive, value_named, children, ..self.blank(d) }]
    }

    fn blank(&self, d: &FrameDump) -> Item {
        Item {
            kind: Kind::Node, role: String::new(), name: String::new(), value: None, flags: Vec::new(), href: None, frame: d.frame.clone(), session: d.session.clone(),
            loader: d.loader.clone(), backend: None, interactive: false, value_named: false, children: Vec::new(),
        }
    }
}

fn short_url(u: &str) -> String {
    if u.chars().count() > 240 { format!("{}…", u.chars().take(240).collect::<String>()) } else { u.to_string() }
}

/// 조작 전용 스냅샷의 이름 없는(또는 이름이 겹치는) 링크 주소: 물음표 뒤(추적 값 등)를 떼고 80자까지.
fn short_href(u: &str) -> String {
    let base = u.split(['?', '#']).next().unwrap_or(u);
    let cut = base.chars().count() > 80 || base.len() < u.len();
    if cut { format!("{}…", base.chars().take(80).collect::<String>()) } else { base.to_string() }
}

/// 입력칸의 이름이 된 라벨 안에서 글 노드만 걷어 낸다(요소와 그 안의 글은 그대로). 이름 없는 감싸개는 `simplify`가 지운다.
fn drop_label_text(items: &mut Vec<Item>) {
    items.retain(|c| c.kind != Kind::Text);
    for c in items.iter_mut().filter(|c| c.kind == Kind::Node && !c.interactive && c.name.is_empty()) {
        drop_label_text(&mut c.children);
    }
}

/// 겹치는 글자·빈 컨테이너를 걷어 낸다.
fn simplify(items: Vec<Item>) -> Vec<Item> {
    let mut out = Vec::new();
    for mut it in items {
        it.children = simplify(std::mem::take(&mut it.children));
        // 이름이 안의 글자에서 나오는 요소: 같은 글자의 자식 텍스트는 뺀다
        if it.kind == Kind::Node && NAMED_FROM_CONTENT.contains(&it.role.as_str()) && !it.name.is_empty() {
            let name = it.name.clone();
            it.children.retain(|c| !(c.kind == Kind::Text && (name.contains(&c.name) || c.name.contains(&name))));
        }
        // 입력칸 안쪽 편집기가 값을 다시 글로 보여 주는 노드: `value=`와 같으면 뺀다
        if let (Kind::Node, Some(v)) = (&it.kind, it.value.clone()) {
            it.children.retain(|c| !(c.kind == Kind::Text && c.name == v));
        }
        let empty_container = it.kind == Kind::Node && it.name.is_empty() && it.children.is_empty() && !it.interactive && it.value.is_none() && it.role != "separator" && it.role != "img" && it.role != "image";
        if empty_container {
            continue;
        }
        out.push(it);
    }
    out
}

fn keep_interactive(it: Item) -> Option<Item> {
    let children: Vec<Item> = it.children.into_iter().filter_map(keep_interactive).collect();
    let is_context = it.kind == Kind::Node && it.role == "heading";
    if it.interactive || is_context || !children.is_empty() {
        Some(Item { children, ..it })
    } else {
        None
    }
}

struct Line<'a> {
    depth: usize,
    item: &'a Item,
}

/// 글 노드를 모두 걷어 낸다(요소는 남긴다). 깊이는 `MAX_DEPTH`로 묶여 있다.
fn drop_text(items: &mut Vec<Item>) {
    items.retain(|c| c.kind != Kind::Text);
    for c in items.iter_mut() {
        if c.role == "StaticText" || c.role == "InlineTextBox" {
            c.name.clear();
        }
        drop_text(&mut c.children);
    }
}

/// 값을 가리는 입력칸 안의 글 노드(입력칸 안쪽 편집기가 값을 글로 다시 보여 준다)를 걷어 낸다. 깊이는 `MAX_DEPTH`로 묶여 있다.
/// 모든 값을 가리면(`hide_values`) 고른 값을 드러내는 상태도 가린다: 옵션·탭 등의 [selected]는 빼고, 체크 상태는 `checked=hidden`으로,
/// 이름이 곧 값인 요소(`value_named`)는 이름 대신 `value=[hidden]`으로 보인다.
fn mask_values(items: &mut [Item], opts: &Options) {
    const EDITABLE: &[&str] = &["textbox", "searchbox", "combobox", "spinbutton", "TextField", "textField"];
    for it in items.iter_mut() {
        let secret = it.backend.is_some_and(|bk| opts.secret.contains(&(it.session.clone(), bk)));
        if opts.hide_values && it.kind == Kind::Node {
            it.flags.retain(|f| f != "selected");
            for f in it.flags.iter_mut().filter(|f| *f == "checked" || f.starts_with("checked=")) {
                *f = "checked=hidden".into();
            }
        }
        if (opts.hide_values || secret) && it.value_named {
            it.name.clear();
            it.value = Some(String::new());
        }
        if (opts.hide_values || secret) && (it.value.is_some() || EDITABLE.contains(&it.role.as_str())) {
            drop_text(&mut it.children);
        }
        mask_values(&mut it.children, opts);
    }
}

/// 열린 대화상자(`dialog`·`alertdialog`)를 트리에서 떼어 `out`에 모은다. 대화상자 안의 대화상자는 함께 떼어진다.
/// iframe 안은 들여다보지 않는다(그 문서의 맥락을 잃지 않게).
fn take_dialogs(items: &mut Vec<Item>, out: &mut Vec<Item>) {
    let mut i = 0;
    while i < items.len() {
        let it = &mut items[i];
        if it.kind == Kind::Node && (it.role == "dialog" || it.role == "alertdialog") {
            out.push(items.remove(i));
            continue;
        }
        if it.kind == Kind::Node {
            take_dialogs(&mut it.children, out);
        }
        i += 1;
    }
}

fn flatten<'a>(items: &'a [Item], depth: usize, out: &mut Vec<Line<'a>>) {
    for it in items {
        out.push(Line { depth, item: it });
        flatten(&it.children, depth + 1, out);
    }
}

fn find<'a>(items: &'a [Item], key: &NodeKey) -> Option<&'a Item> {
    for it in items {
        if it.backend == Some(key.backend) && it.frame == key.frame && it.kind != Kind::Text {
            return Some(it);
        }
        if let Some(f) = find(&it.children, key) {
            return Some(f);
        }
    }
    None
}

/// 문서의 제목: 문서 노드(`RootWebArea`)의 이름. 없거나 비었으면 None.
pub fn doc_title(d: &FrameDump) -> Option<String> {
    d.nodes.iter().find(|n| n.role == "RootWebArea").map(|n| n.name.trim().to_string()).filter(|t| !t.is_empty())
}

/// 프레임 덤프들(첫 번째가 최상위)로 스냅샷을 만든다. 전체 스냅샷이면 장부의 옛 번호를 모두 비활성으로 돌리고 시작한다.
pub fn build(dumps: &[FrameDump], title: &str, url: &str, reg: &mut Registry, opts: &Options) -> Built {
    let Some(top) = dumps.first() else { return Built::default() };
    let ctx = Ctx::new(dumps, opts.max_chars, opts.hide_values);
    let mut items = simplify(ctx.convert_doc(top, 0));
    if opts.hide_values || !opts.secret.is_empty() {
        mask_values(&mut items, opts);
    }
    if opts.interactive_only {
        items = items.into_iter().filter_map(keep_interactive).collect();
    }
    // 전체 스냅샷에서는 열린 대화상자를 맨 앞에 둔다. 팝업은 흔히 문서 맨 끝에 붙어, 글자 수 한도에 걸리면
    // 화면 맨 위에 떠 있는 것이 가장 먼저 잘려 나갔다(Zoho 메일의 첨부 파일 창).
    let mut dialogs = Vec::new();
    if opts.root.is_none() {
        take_dialogs(&mut items, &mut dialogs);
    }
    let scoped: Vec<Item>;
    let roots: &[Item] = match &opts.root {
        Some(k) => match find(&items, k) {
            Some(it) => {
                scoped = vec![it.clone()];
                &scoped
            }
            None => &[],
        },
        None => &items,
    };
    if opts.root.is_none() {
        reg.begin_full();
    }
    let mut lines = Vec::new();
    flatten(&dialogs, 0, &mut lines);
    flatten(roots, 0, &mut lines);
    let mut b = Built { tree_cut: ctx.cut_reason(), ..Built::default() };
    let mut text = String::new();
    if opts.root.is_none() {
        text.push_str(&format!("page {:?} {url}\n", normalize(title)));
        if !dialogs.is_empty() {
            text.push_str(&format!("[{} open dialog(s) shown first; the rest of the page follows]\n", dialogs.len()));
        }
    }
    let budget = if opts.max_chars == 0 { usize::MAX } else { opts.max_chars };
    // 조작 전용 스냅샷에서 이름이 같은 링크가 둘 이상이면 그 링크들은 짧은 주소로 가른다(`render`)
    let mut seen_names = HashSet::new();
    let mut shared_names = HashSet::new();
    for l in lines.iter().filter(|l| l.item.href.is_some() && !l.item.name.is_empty()) {
        if !seen_names.insert(l.item.name.as_str()) {
            shared_names.insert(l.item.name.as_str());
        }
    }
    for (i, l) in lines.iter().enumerate() {
        let line = render(l, reg, &mut b, opts, &shared_names);
        if text.len() + line.len() > budget && i > 0 {
            b.truncated = true;
            b.omitted_lines = lines.len() - i;
            break;
        }
        text.push_str(&line);
    }
    if opts.root.is_none() {
        reg.end_full(dumps.iter().map(|d| d.loader.as_str()));
    }
    if b.truncated {
        // 이미 켠 것(조작 전용)은 다시 권하지 않는다
        let narrow = if opts.interactive_only { "" } else { "interactive=true for controls only, or " };
        text.push_str(&format!("[truncated: {} more lines not shown. Use {narrow}root=<ref> to expand one region, or raise max_chars]\n", b.omitted_lines));
    }
    if let Some(why) = b.tree_cut {
        b.truncated = true;
        text.push_str(&format!("[page tree cut: {why} reached; the rest of the page is not shown. Use read for the page text, or screenshot]\n"));
    }
    if b.missing_frames > 0 {
        text.push_str(&format!("[{} iframe(s) without readable content]\n", b.missing_frames));
    }
    if roots.is_empty() && opts.root.is_some() {
        text.push_str("[the root element is no longer in the page tree]\n");
    }
    b.text = text;
    b
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn render(l: &Line, reg: &mut Registry, b: &mut Built, opts: &Options, shared_names: &HashSet<&str>) -> String {
    let it = l.item;
    let indent = "  ".repeat(l.depth);
    if it.kind == Kind::Text {
        return format!("{indent}- text: {}\n", it.name);
    }
    let mut s = format!("{indent}- {}", it.role);
    if !it.name.is_empty() {
        s.push(' ');
        s.push_str(&quote(&it.name));
    }
    if it.interactive {
        if let Some(backend) = it.backend {
            let n = reg.assign(NodeKey { frame: it.frame.clone(), backend }, &it.session, &it.role, &it.name, &it.loader);
            s.push_str(&format!(" [ref={}]", format_ref(n)));
            b.refs += 1;
        }
    }
    for f in &it.flags {
        s.push_str(&format!(" [{f}]"));
    }
    // 조작 전용 스냅샷은 링크 주소를 싣지 않는다(긴 추적 주소가 한도를 먼저 쓴다). 이름 없는 링크와 다른 링크와 이름이 같은 링크만 짧게 싣는다:
    // 주소 말고는 가릴 것이 없다(목록의 "Edit" 링크 여럿)
    let href = match &it.href {
        Some(h) if opts.interactive_only && (it.name.is_empty() || shared_names.contains(it.name.as_str())) => Some(short_href(h)),
        Some(_) if opts.interactive_only => None,
        h => h.clone(),
    };
    if let Some(h) = href {
        s.push_str(&format!(" [href={h}]"));
    }
    if let Some(v) = &it.value {
        let secret = it.backend.is_some_and(|bk| opts.secret.contains(&(it.session.clone(), bk)));
        if opts.hide_values || secret {
            s.push_str(" value=[hidden]");
        } else {
            s.push_str(&format!(" value={}", quote(v)));
        }
    }
    if let Kind::Frame { loaded } = it.kind {
        if !loaded {
            b.missing_frames += 1;
            s.push_str(" (content not available)");
        } else if !it.children.is_empty() {
            s.push(':');
        }
    }
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// (id, role, name, backend, children, props)
    fn ax(spec: Vec<(&str, &str, &str, i64, Vec<&str>, Value)>) -> Vec<AxNode> {
        let nodes: Vec<Value> = spec
            .into_iter()
            .map(|(id, role, name, backend, kids, props)| {
                let mut v = json!({ "nodeId": id, "role": {"value": role}, "name": {"value": name}, "ignored": role == "none", "backendDOMNodeId": backend, "childIds": kids });
                if !props.is_null() {
                    let arr: Vec<Value> = props.as_object().unwrap().iter().map(|(k, val)| json!({"name": k, "value": {"value": val}})).collect();
                    v["properties"] = json!(arr);
                }
                v
            })
            .collect();
        parse_ax(&json!({ "nodes": nodes }))
    }

    fn dump(frame: &str, nodes: Vec<AxNode>) -> FrameDump {
        FrameDump { frame: frame.into(), session: format!("S-{frame}"), url: format!("http://x/{frame}"), loader: format!("L-{frame}"), nodes, owner: None }
    }

    fn opts() -> Options {
        Options { max_chars: 20_000, ..Options::default() }
    }

    fn form_page() -> Vec<AxNode> {
        ax(vec![
            ("1", "RootWebArea", "Form", 1, vec!["2", "3", "4"], json!({"focusable": true})),
            ("2", "none", "", 2, vec!["5", "6"], Value::Null),
            ("5", "heading", "Sign up", 5, vec!["7"], json!({"level": 1})),
            ("7", "StaticText", "Sign up", 7, vec!["8"], Value::Null),
            ("8", "InlineTextBox", "Sign up", 0, vec![], Value::Null),
            ("6", "link", "Next page", 6, vec!["9"], json!({"focusable": true, "url": "http://x/next"})),
            ("9", "StaticText", "Next page", 9, vec![], Value::Null),
            ("3", "textbox", "Your name", 3, vec![], json!({"focusable": true, "required": true})),
            ("4", "button", "Go", 4, vec!["10"], json!({"focusable": true, "disabled": true})),
            ("10", "StaticText", "Go", 10, vec![], Value::Null),
        ])
    }

    #[test]
    fn builds_compact_tree_with_refs_and_flags() {
        let mut reg = Registry::default();
        let b = build(&[dump("F", form_page())], "Form", "http://x/F", &mut reg, &opts());
        let want = "page \"Form\" http://x/F\n\
- heading \"Sign up\" [level=1]\n\
- link \"Next page\" [ref=e1] [href=http://x/next]\n\
- textbox \"Your name\" [ref=e2] [required]\n\
- button \"Go\" [ref=e3] [disabled]\n";
        assert_eq!(b.text, want);
        assert_eq!((b.refs, b.truncated), (3, false));
    }

    #[test]
    fn a_second_snapshot_is_identical_and_refs_stay_stable() {
        let mut reg = Registry::default();
        let d = dump("F", form_page());
        let a = build(std::slice::from_ref(&d), "Form", "u", &mut reg, &opts());
        let b = build(std::slice::from_ref(&d), "Form", "u", &mut reg, &opts());
        assert_eq!(a.text, b.text);
        // 새 요소가 앞에 끼어도 기존 요소의 번호는 그대로
        let mut nodes = form_page();
        nodes.extend(ax(vec![("20", "button", "Extra", 20, vec![], json!({"focusable": true}))]));
        nodes[0].children.insert(0, "20".into());
        let c = build(&[dump("F", nodes)], "Form", "u", &mut reg, &opts());
        assert!(c.text.contains("button \"Extra\" [ref=e4]"), "{}", c.text);
        assert!(c.text.contains("link \"Next page\" [ref=e1]") && c.text.contains("button \"Go\" [ref=e3]"), "{}", c.text);
    }

    #[test]
    fn removed_elements_become_stale_after_a_full_snapshot() {
        let mut reg = Registry::default();
        build(&[dump("F", form_page())], "Form", "u", &mut reg, &opts());
        let mut nodes = form_page();
        nodes.retain(|n| n.id != "3");
        nodes[0].children.retain(|c| c != "3");
        build(&[dump("F", nodes)], "Form", "u", &mut reg, &opts());
        assert!(reg.get("e2").is_err());
        assert!(reg.get("e3").is_ok());
    }

    #[test]
    fn whitespace_text_and_empty_wrappers_vanish_and_single_child_wrappers_collapse() {
        let nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2"], Value::Null),
            ("2", "generic", "", 2, vec!["3", "4"], Value::Null),
            ("3", "generic", "", 3, vec!["5"], Value::Null),
            ("5", "StaticText", "  \u{a0} ", 5, vec![], Value::Null),
            ("4", "generic", "", 4, vec!["6"], Value::Null),
            ("6", "generic", "", 6, vec!["7"], Value::Null),
            ("7", "StaticText", "only  text", 7, vec![], Value::Null),
        ]);
        let b = build(&[dump("F", nodes)], "T", "u", &mut Registry::default(), &opts());
        assert_eq!(b.text, "page \"T\" u\n- text: only text\n");
    }

    #[test]
    fn labels_that_name_a_control_are_not_repeated_but_orphan_labels_stay() {
        let mut nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2", "4", "5"], Value::Null),
            ("2", "LabelText", "", 20, vec!["3"], Value::Null),
            ("3", "StaticText", "Email", 3, vec![], Value::Null),
            ("4", "textbox", "Email", 4, vec![], json!({"focusable": true})),
            ("5", "LabelText", "", 50, vec!["6"], Value::Null),
            ("6", "StaticText", "Orphan label", 6, vec![], Value::Null),
        ]);
        nodes[3].labelled_by = vec![20];
        let b = build(&[dump("F", nodes)], "T", "u", &mut Registry::default(), &opts());
        assert_eq!(b.text, "page \"T\" u\n- textbox \"Email\" [ref=e1]\n- text: Orphan label\n");
    }

    /// `<label>Customer name: <input></label>`: 크롬은 입력칸을 그 라벨(LabelText)의 자식으로 두고 라벨이 입력칸의 이름이 된다.
    /// 라벨의 글은 이름과 겹치므로 빼되, 라벨 안의 입력칸과 링크(`<label><input type=checkbox> I agree to the <a>terms</a></label>`)는 남는다.
    #[test]
    fn controls_wrapped_in_their_own_label_are_kept() {
        let mut nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2", "6"], Value::Null),
            ("2", "LabelText", "", 20, vec!["3", "4"], Value::Null),
            ("3", "StaticText", "Customer name: ", 3, vec![], Value::Null),
            ("4", "textbox", "Customer name:", 4, vec!["5"], json!({"focusable": true})),
            ("5", "generic", "", 5, vec![], Value::Null),
            ("6", "LabelText", "", 60, vec!["7", "8", "9"], Value::Null),
            ("7", "checkbox", "I agree to the terms", 7, vec![], json!({"focusable": true, "checked": "false"})),
            ("8", "StaticText", "I agree to the ", 8, vec![], Value::Null),
            ("9", "link", "terms", 9, vec!["10"], json!({"focusable": true, "url": "http://x/terms"})),
            ("10", "StaticText", "terms", 10, vec![], Value::Null),
        ]);
        nodes[3].labelled_by = vec![20];
        nodes[6].labelled_by = vec![60];
        let b = build(&[dump("F", nodes)], "T", "u", &mut Registry::default(), &opts());
        assert_eq!(
            b.text,
            "page \"T\" u\n- textbox \"Customer name:\" [ref=e1]\n- checkbox \"I agree to the terms\" [ref=e2] [checked=false]\n- link \"terms\" [ref=e3] [href=http://x/terms]\n"
        );
    }

    #[test]
    fn select_shows_value_and_options_without_refs() {
        let nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2"], Value::Null),
            ("2", "combobox", "Country", 2, vec!["3"], json!({"focusable": true, "expanded": false})),
            ("3", "MenuListPopup", "", 3, vec!["4", "5"], Value::Null),
            ("4", "option", "Korea", 4, vec![], json!({"focusable": true, "selected": true})),
            ("5", "option", "Japan", 5, vec![], json!({"focusable": true, "selected": false})),
        ]);
        let mut nodes = nodes;
        nodes[1].value = Some("Korea".into());
        let b = build(&[dump("F", nodes)], "T", "u", &mut Registry::default(), &opts());
        assert_eq!(
            b.text,
            "page \"T\" u\n- combobox \"Country\" [ref=e1] [expanded=false] value=\"Korea\"\n  - option \"Korea\" [selected]\n  - option \"Japan\"\n"
        );
    }

    #[test]
    fn values_are_hidden_for_secret_fields_and_on_request() {
        let mut nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2", "3"], Value::Null),
            ("2", "textbox", "Name", 2, vec!["4"], json!({"focusable": true})),
            ("3", "textbox", "Password", 3, vec!["5"], json!({"focusable": true})),
            ("4", "StaticText", "Kim-typed", 4, vec![], Value::Null),
            ("5", "StaticText", "hunter2-typed", 5, vec![], Value::Null),
        ]);
        nodes[1].value = Some("Kim".into());
        nodes[2].value = Some("hunter2".into());
        let d = dump("F", nodes);
        let mut o = opts();
        o.secret.insert((d.session.clone(), 3));
        let b = build(std::slice::from_ref(&d), "T", "u", &mut Registry::default(), &o);
        assert!(b.text.contains("value=\"Kim\"") && b.text.contains("Kim-typed") && !b.text.contains("hunter2") && b.text.contains("value=[hidden]"), "{}", b.text);
        o.hide_values = true;
        let b = build(std::slice::from_ref(&d), "T", "u", &mut Registry::default(), &o);
        assert!(!b.text.contains("Kim") && !b.text.contains("hunter2"), "{}", b.text);
        assert!(b.text.contains("textbox \"Name\"") && b.text.contains("textbox \"Password\""), "{}", b.text);
    }

    /// 값을 가리면(사용자 탭의 `hide_user_tab_values`) 고른 값을 드러내는 것도 모두 가린다: 고른 옵션의 [selected], 체크박스·라디오의 체크 상태,
    /// 이름이 곧 값인 콤보박스의 이름, 편집 가능한 영역(contenteditable)의 글. 라벨이 감싼 컨트롤(`<label>Country <select>`)도 같다.
    #[test]
    fn hidden_values_also_hide_the_chosen_option_and_checked_state() {
        let mut nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2", "8", "9", "10", "13", "16"], Value::Null),
            ("2", "LabelText", "", 20, vec!["3", "4"], Value::Null),
            ("3", "StaticText", "Country ", 3, vec![], Value::Null),
            ("4", "combobox", "Country", 4, vec!["5"], json!({"focusable": true, "expanded": false})),
            ("5", "MenuListPopup", "", 5, vec!["6", "7"], Value::Null),
            ("6", "option", "Korea", 6, vec![], json!({"focusable": true, "selected": false})),
            ("7", "option", "Peru", 7, vec![], json!({"focusable": true, "selected": true})),
            ("8", "checkbox", "Newsletter", 8, vec![], json!({"focusable": true, "checked": "true"})),
            ("9", "radio", "Gold plan", 9, vec![], json!({"focusable": true, "checked": "true"})),
            ("10", "listbox", "Size", 100, vec!["11", "12"], json!({"focusable": true})),
            ("11", "option", "Small", 11, vec![], json!({"focusable": true, "selected": false})),
            ("12", "option", "Large", 12, vec![], json!({"focusable": true, "selected": true})),
            ("13", "LabelText", "", 130, vec!["14", "15"], Value::Null),
            ("14", "StaticText", "Bio ", 14, vec![], Value::Null),
            ("15", "generic", "", 15, vec!["17", "18"], json!({"focusable": true, "editable": "richtext"})),
            ("16", "combobox", "Peru", 16, vec![], json!({"focusable": true})),
            ("17", "StaticText", "MyBio-99", 17, vec![], Value::Null),
            ("18", "link", "MyLink-77", 18, vec!["19"], json!({"focusable": true, "editable": "richtext", "url": "http://x/MyLink-77"})),
            ("19", "StaticText", "MyLink-77", 19, vec![], json!({"editable": "richtext"})),
        ]);
        nodes[3].value = Some("Peru".into());
        nodes[3].labelled_by = vec![20];
        nodes[15].value = Some("Peru".into());
        let d = dump("F", nodes);
        let shown = build(std::slice::from_ref(&d), "T", "u", &mut Registry::default(), &opts());
        assert!(shown.text.contains("option \"Peru\" [selected]") && shown.text.contains("checkbox \"Newsletter\" [ref=e2] [checked]"), "{}", shown.text);
        let mut o = opts();
        o.hide_values = true;
        let b = build(std::slice::from_ref(&d), "T", "u", &mut Registry::default(), &o);
        assert!(!b.text.contains("selected") && !b.text.contains("[checked]") && !b.text.contains("MyBio") && !b.text.contains("MyLink") && !b.text.contains("combobox \"Peru\""), "{}", b.text);
        assert!(b.text.contains("combobox \"Country\" [ref=e1] [expanded=false] value=[hidden]") && b.text.contains("checkbox \"Newsletter\" [ref=e2] [checked=hidden]"), "{}", b.text);
        assert!(b.text.contains("radio \"Gold plan\" [ref=e3] [checked=hidden]") && b.text.contains("option \"Large\" [ref=e6]\n"), "{}", b.text);
    }

    /// 값을 가리면 편집 가능한 영역 자체의 이름도 가린다: 내용이 이름이 되는 제목, 자기 글을 가리키는 aria-labelledby, 출처를 모르는 이름.
    /// 글에서 나올 수 없는 이름(aria-label, title, 영역 밖의 편집할 수 없는 라벨을 가리키는 aria-labelledby)은 남는다. 값을 가리지 않으면 그대로 보인다.
    #[test]
    fn hidden_values_also_hide_the_editable_roots_own_name() {
        let ed = || json!({"focusable": true, "editable": "richtext"});
        let mut nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2", "4", "6", "8", "10", "12", "14"], Value::Null),
            ("2", "heading", "Private draft", 2, vec!["3"], json!({"focusable": true, "editable": "richtext", "level": 1})),
            ("3", "StaticText", "Private draft", 3, vec![], json!({"editable": "richtext"})),
            ("4", "textbox", "Self-named secret", 4, vec!["5"], ed()),
            ("5", "StaticText", "Self-named secret", 5, vec![], json!({"editable": "richtext"})),
            ("6", "textbox", "Memo", 6, vec![], ed()),
            ("8", "textbox", "Summary", 8, vec![], ed()),
            ("10", "StaticText", "Summary", 10, vec![], Value::Null),
            ("12", "button", "Unknown source", 12, vec![], ed()),
            ("14", "generic", "", 14, vec!["15"], Value::Null),
            ("15", "textbox", "Outer has typed-text", 15, vec!["16"], ed()),
            ("16", "StaticText", "typed-text", 16, vec![], json!({"editable": "richtext"})),
        ]);
        let src = |t: &str, a: &str| Some((t.to_string(), a.to_string()));
        nodes[1].name_from = src("contents", "");
        nodes[3].name_from = src("relatedElement", "aria-labelledby");
        nodes[3].labelled_by = vec![4];
        nodes[3].value = Some("Self-named secret".into());
        nodes[5].name_from = src("attribute", "aria-label");
        nodes[5].value = Some("memo-typed".into());
        nodes[6].name_from = src("relatedElement", "aria-labelledby");
        nodes[6].labelled_by = vec![10];
        // 라벨 노드 아래에 편집 가능한 영역이 있으면 그 라벨에서 나온 이름도 사용자가 쓴 글을 담는다
        nodes[10].name_from = src("relatedElement", "aria-labelledby");
        nodes[10].labelled_by = vec![14];
        let d = dump("F", nodes);
        let shown = build(std::slice::from_ref(&d), "T", "u", &mut Registry::default(), &opts());
        assert!(shown.text.contains("heading \"Private draft\"") && shown.text.contains("Self-named secret") && shown.text.contains("Unknown source"), "{}", shown.text);
        let mut o = opts();
        o.hide_values = true;
        let b = build(std::slice::from_ref(&d), "T", "u", &mut Registry::default(), &o);
        for leaked in ["Private draft", "Self-named", "Unknown source", "memo-typed", "typed-text"] {
            assert!(!b.text.contains(leaked), "{leaked} leaked:\n{}", b.text);
        }
        assert!(b.text.contains("textbox \"Memo\" [ref=e2] value=[hidden]") && b.text.contains("textbox \"Summary\" [ref=e3]"), "{}", b.text);
        // 이름을 잃은 요소도 번호는 그대로 받는다
        assert!(b.text.contains("- textbox [ref=e1] value=[hidden]") && b.text.contains("- button [ref=e4]") && b.text.contains("- textbox [ref=e5]"), "{}", b.text);
    }

    #[test]
    fn the_name_source_is_the_first_unsuperseded_source_with_a_value() {
        let v = json!({ "nodes": [
            { "nodeId": "1", "role": {"value": "textbox"}, "name": { "value": "Memo", "sources": [
                { "type": "relatedElement", "attribute": "aria-labelledby" },
                { "type": "attribute", "attribute": "aria-label", "value": { "value": "Memo" } },
                { "type": "attribute", "attribute": "title", "superseded": true, "value": { "value": "x" } },
            ] } },
            { "nodeId": "2", "role": {"value": "heading"}, "name": { "value": "Draft", "sources": [
                { "type": "attribute", "attribute": "aria-label", "superseded": true, "value": { "value": "" } },
                { "type": "contents", "value": { "value": "Draft" } },
            ] } },
            { "nodeId": "3", "role": {"value": "textbox"}, "name": { "value": "" } },
        ] });
        let n = parse_ax(&v);
        assert_eq!(n[0].name_from, Some(("attribute".into(), "aria-label".into())));
        assert_eq!(n[1].name_from, Some(("contents".into(), "".into())));
        assert_eq!(n[2].name_from, None);
    }

    /// 입력칸 안쪽 편집기가 값을 글로 다시 보여 주는 노드는 `value=`와 겹치므로 한 번만 보인다.
    #[test]
    fn a_field_value_is_not_repeated_as_text() {
        let mut nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2"], Value::Null),
            ("2", "textbox", "inner", 2, vec!["3"], json!({"focusable": true})),
            ("3", "generic", "", 3, vec!["4"], Value::Null),
            ("4", "StaticText", "in frame", 4, vec![], Value::Null),
        ]);
        nodes[1].value = Some("in frame".into());
        let b = build(&[dump("F", nodes)], "T", "u", &mut Registry::default(), &opts());
        assert_eq!(b.text, "page \"T\" u\n- textbox \"inner\" [ref=e1] value=\"in frame\"\n");
    }

    #[test]
    fn iframes_include_their_documents_and_refs_resolve_to_their_own_frame() {
        let top = dump("TOP", ax(vec![
            ("1", "RootWebArea", "Top", 1, vec!["2", "3"], Value::Null),
            ("2", "button", "Outer", 2, vec![], json!({"focusable": true})),
            ("3", "Iframe", "Inner frame", 13, vec![], Value::Null),
        ]));
        // 안쪽 프레임의 노드도 백엔드 id 2를 쓴다(프레임마다 따로 센다)
        let mut inner = dump("CHILD", ax(vec![
            ("1", "RootWebArea", "inner", 1, vec!["2"], Value::Null),
            ("2", "button", "Inside", 2, vec![], json!({"focusable": true})),
        ]));
        inner.owner = Some(("S-TOP".into(), 13));
        let mut reg = Registry::default();
        let b = build(&[top, inner], "Top", "u", &mut reg, &opts());
        assert_eq!(
            b.text,
            "page \"Top\" u\n- button \"Outer\" [ref=e1]\n- iframe \"Inner frame\" [ref=e2] [url=http://x/CHILD]:\n  - button \"Inside\" [ref=e3]\n"
        );
        let (_, e) = reg.get("e3").unwrap();
        assert_eq!((e.key.frame.as_str(), e.key.backend, e.session.as_str()), ("CHILD", 2, "S-CHILD"));
        let (_, e) = reg.get("e1").unwrap();
        assert_eq!((e.key.frame.as_str(), e.key.backend), ("TOP", 2));
    }

    /// 글자 수 한도로 iframe의 줄이 한 줄도 나오지 않은 짧은 스냅샷 뒤에도 그 프레임의 번호는 그대로다(프레임 문서는 그대로 있다).
    /// 결함이던 경우: 그 프레임의 번호를 떠난 문서의 것으로 보고 지워, 다음 스냅샷에서 같은 버튼이 새 번호를 받고 옛 번호는 `stale`이 됐다.
    #[test]
    fn refs_of_an_iframe_cut_by_a_short_snapshot_keep_their_numbers() {
        let top = dump("TOP", ax(vec![
            ("1", "RootWebArea", "Top", 1, vec!["2", "3"], Value::Null),
            ("2", "button", "Outer button with a long name", 2, vec![], json!({"focusable": true})),
            ("3", "Iframe", "Inner frame", 13, vec![], Value::Null),
        ]));
        let mut inner = dump("CHILD", ax(vec![("1", "RootWebArea", "inner", 1, vec!["2"], Value::Null), ("2", "button", "Inside", 2, vec![], json!({"focusable": true}))]));
        inner.owner = Some(("S-TOP".into(), 13));
        let dumps = [top, inner];
        let mut reg = Registry::default();
        let full = build(&dumps, "Top", "u", &mut reg, &opts());
        assert!(full.text.contains("button \"Inside\" [ref=e3]"), "{}", full.text);
        let short = build(&dumps, "Top", "u", &mut reg, &Options { max_chars: 60, ..Options::default() });
        assert!(short.truncated && !short.text.contains("Inside"), "{}", short.text);
        let again = build(&dumps, "Top", "u", &mut reg, &opts());
        assert!(again.text.contains("button \"Inside\" [ref=e3]"), "{}", again.text);
    }

    #[test]
    fn iframes_without_content_are_flagged() {
        let top = dump("TOP", ax(vec![("1", "RootWebArea", "Top", 1, vec!["3"], Value::Null), ("3", "Iframe", "Ad", 13, vec![], Value::Null)]));
        let b = build(&[top], "Top", "u", &mut Registry::default(), &opts());
        assert!(b.text.contains("iframe \"Ad\" [ref=e1] (content not available)") && b.missing_frames == 1, "{}", b.text);
    }

    #[test]
    fn output_is_bounded_and_says_what_was_cut() {
        let mut spec = vec![("1", "RootWebArea", "Many", 1, vec![], Value::Null)];
        let ids: Vec<String> = (0..300).map(|i| format!("n{i}")).collect();
        for (i, id) in ids.iter().enumerate() {
            spec.push((id.as_str(), "button", "Button number", 100 + i as i64, vec![], json!({"focusable": true})));
        }
        let mut nodes = ax(spec);
        nodes[0].children = ids.clone();
        let mut reg = Registry::default();
        let b = build(&[dump("F", nodes.clone())], "Many", "u", &mut reg, &Options { max_chars: 1000, ..Options::default() });
        assert!(b.truncated && b.omitted_lines > 200 && b.text.len() < 1400, "{} {}", b.text.len(), b.omitted_lines);
        assert!(b.text.contains("[truncated:") && b.text.contains("Use interactive=true"), "{}", b.text);
        // 보이지 않은 요소는 번호를 받지 않는다
        assert_eq!(reg.active_count(), b.refs);
        assert!(b.refs < 100);
        // 이미 조작 전용이면 그것을 다시 권하지 않는다
        let i = build(&[dump("F", nodes)], "Many", "u", &mut reg, &Options { max_chars: 1000, interactive_only: true, ..Options::default() });
        assert!(i.truncated && i.text.contains("[truncated:") && !i.text.contains("interactive=true") && i.text.contains("root=<ref>"), "{}", i.text);
    }

    #[test]
    fn an_open_dialog_at_the_end_of_a_long_page_is_shown_first() {
        // 팝업이 문서 맨 끝에 붙는 페이지(Zoho 메일의 첨부 파일 창): 글자 수 한도에 걸려도 대화상자는 보여야 한다
        let mut spec = vec![("1", "RootWebArea", "Mail", 1, vec![], Value::Null)];
        let ids: Vec<String> = (0..300).map(|i| format!("n{i}")).collect();
        for (i, id) in ids.iter().enumerate() {
            spec.push((id.as_str(), "button", "Button number", 100 + i as i64, vec![], json!({"focusable": true})));
        }
        spec.push(("d", "dialog", "", 900, vec!["dc", "dr"], json!({"modal": true})));
        spec.push(("dc", "button", "Close", 901, vec![], json!({"focusable": true, "focused": true})));
        spec.push(("dr", "row", "MNDA.pdf 33.6 KB", 902, vec![], Value::Null));
        let mut nodes = ax(spec);
        nodes[0].children = ids.iter().cloned().chain(["d".to_string()]).collect();
        for interactive_only in [false, true] {
            let o = Options { max_chars: 1000, interactive_only, ..Options::default() };
            let b = build(&[dump("F", nodes.clone())], "Mail", "u", &mut Registry::default(), &o);
            assert!(b.truncated, "{}", b.text);
            let head: Vec<&str> = b.text.lines().take(3).collect();
            assert_eq!(head[1], "[1 open dialog(s) shown first; the rest of the page follows]", "{}", b.text);
            assert!(head[2].starts_with("- dialog") && b.text.contains("- button \"Close\" [ref=e1] [focused]"), "{}", b.text);
            // 대화상자는 한 번만 나온다
            assert_eq!(b.text.matches("\"Close\"").count(), 1, "{}", b.text);
        }
        // 대화상자가 없으면 안내 줄도 없다
        let plain = build(&[dump("F", form_page())], "Form", "u", &mut Registry::default(), &opts());
        assert!(!plain.text.contains("open dialog"), "{}", plain.text);
    }

    #[test]
    fn interactive_mode_keeps_controls_and_headings_only() {
        let nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2", "3", "4", "5", "6", "7"], Value::Null),
            ("2", "StaticText", "lots of prose", 2, vec![], Value::Null),
            ("3", "heading", "Section", 3, vec![], json!({"level": 2})),
            ("4", "link", "Go", 4, vec![], json!({"focusable": true, "url": "http://x/go?utm_source=a&ref=very-long-tracking-value"})),
            ("5", "link", "", 5, vec![], json!({"focusable": true, "url": "http://x/settings?utm_source=a"})),
            ("6", "link", "Edit", 6, vec![], json!({"focusable": true, "url": "http://x/item/1/edit?utm_source=a"})),
            ("7", "link", "Edit", 7, vec![], json!({"focusable": true, "url": "http://x/item/2/edit"})),
        ]);
        let b = build(&[dump("F", nodes)], "T", "u", &mut Registry::default(), &Options { interactive_only: true, max_chars: 1000, ..Options::default() });
        // 이름 있는 링크는 주소를 싣지 않고, 이름 없는 링크와 이름이 겹치는 링크는 짧은 주소만 싣는다
        assert_eq!(
            b.text,
            "page \"T\" u\n- heading \"Section\" [level=2]\n- link \"Go\" [ref=e1]\n- link [ref=e2] [href=http://x/settings…]\n\
- link \"Edit\" [ref=e3] [href=http://x/item/1/edit…]\n- link \"Edit\" [ref=e4] [href=http://x/item/2/edit]\n"
        );
    }

    #[test]
    fn options_of_an_open_aria_combobox_list_get_refs() {
        // ARIA 콤보박스가 aria-owns로 품은 열린 목록(Google Cloud 콘솔의 고르기 칸): 옵션은 눌러서 고른다
        let nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2", "6"], Value::Null),
            ("2", "combobox", "Application type", 2, vec!["3"], json!({"focusable": true, "expanded": true})),
            ("3", "listbox", "", 3, vec!["4", "5"], Value::Null),
            ("4", "option", "Web application", 4, vec![], json!({"focusable": true})),
            ("5", "option", "Desktop app", 5, vec![], json!({"focusable": true})),
            // 기본 <select>의 옵션은 `select`로 고르므로 번호가 없다
            ("6", "combobox", "Country", 6, vec!["7"], json!({"focusable": true, "expanded": false})),
            ("7", "MenuListPopup", "", 7, vec!["8"], Value::Null),
            ("8", "option", "Korea", 8, vec![], Value::Null),
        ]);
        let b = build(&[dump("F", nodes)], "T", "u", &mut Registry::default(), &Options { interactive_only: true, max_chars: 1000, ..Options::default() });
        assert!(b.text.contains("- option \"Web application\" [ref=") && b.text.contains("- option \"Desktop app\" [ref="), "{}", b.text);
        assert!(!b.text.contains("Korea"), "{}", b.text);
    }

    #[test]
    fn a_subtree_snapshot_keeps_the_other_refs_alive() {
        let nodes = ax(vec![
            ("1", "RootWebArea", "T", 1, vec!["2", "3"], Value::Null),
            ("2", "navigation", "Menu", 2, vec!["4"], Value::Null),
            ("4", "link", "Home", 4, vec![], json!({"focusable": true, "url": "http://x"})),
            ("3", "button", "Other", 3, vec![], json!({"focusable": true})),
        ]);
        let d = dump("F", nodes);
        let mut reg = Registry::default();
        build(std::slice::from_ref(&d), "T", "u", &mut reg, &opts());
        let b = build(std::slice::from_ref(&d), "T", "u", &mut reg, &Options { root: Some(NodeKey { frame: "F".into(), backend: 2 }), max_chars: 1000, ..Options::default() });
        assert_eq!(b.text, "- navigation \"Menu\"\n  - link \"Home\" [ref=e1] [href=http://x]\n");
        assert!(reg.get("e2").is_ok(), "a partial snapshot must not invalidate refs outside it");
    }

    fn node(id: String, role: &str, name: &str, backend: i64, children: Vec<String>) -> AxNode {
        AxNode { id, role: role.into(), name: name.into(), backend: Some(backend), children, ..AxNode::default() }
    }

    /// 적대적인 페이지: 5만 겹 중첩 — 변환·정리·펼침이 재귀로 스택을 넘기면 시험 스레드(스택 2MB)가 중단된다.
    #[test]
    fn a_50000_deep_page_is_cut_instead_of_overflowing_the_stack() {
        const DEPTH: usize = 50_000;
        let mut nodes = vec![node("root".into(), "RootWebArea", "Deep", 1, vec!["top".into(), "g0".into()])];
        nodes.push(node("top".into(), "button", "Shallow button", 2, vec![]));
        for i in 0..DEPTH {
            let child = if i + 1 < DEPTH { format!("g{}", i + 1) } else { "deep".to_string() };
            nodes.push(node(format!("g{i}"), "generic", if i % 1000 == 999 { "named wrapper" } else { "" }, 10 + i as i64, vec![child]));
        }
        nodes.push(node("deep".into(), "button", "Buried button", 99_999, vec![]));
        for interactive_only in [false, true] {
            let mut reg = Registry::default();
            let b = build(&[dump("F", nodes.clone())], "Deep", "u", &mut reg, &Options { interactive_only, max_chars: 20_000, ..Options::default() });
            assert_eq!(b.tree_cut, Some("nesting depth limit"));
            assert!(b.truncated && b.text.contains("[page tree cut: nesting depth limit"), "{}", b.text);
            assert!(b.text.contains("button \"Shallow button\" [ref=e1]"), "{}", b.text);
            assert!(!b.text.contains("Buried button") && b.text.len() < 20_000, "{} chars", b.text.len());
        }
    }

    #[test]
    fn a_page_with_too_many_nodes_stops_building_and_says_so() {
        let ids: Vec<String> = (0..MAX_NODES + 5_000).map(|i| format!("n{i}")).collect();
        let mut nodes = vec![node("root".into(), "RootWebArea", "Wide", 1, ids.clone())];
        nodes.extend(ids.iter().enumerate().map(|(i, id)| node(id.clone(), "button", "b", 100 + i as i64, vec![])));
        let b = build(&[dump("F", nodes)], "Wide", "u", &mut Registry::default(), &Options { max_chars: 1_000, ..Options::default() });
        assert_eq!(b.tree_cut, Some("node count limit"));
        assert!(b.text.contains("[page tree cut: node count limit") && b.text.len() < 1_400, "{}", b.text.len());
    }

    #[test]
    fn a_huge_amount_of_text_stops_building_at_the_text_budget() {
        let long = "word ".repeat(40);
        let ids: Vec<String> = (0..20_000).map(|i| format!("n{i}")).collect();
        let mut nodes = vec![node("root".into(), "RootWebArea", "Text", 1, ids.clone())];
        nodes.extend(ids.iter().enumerate().map(|(i, id)| node(id.clone(), "StaticText", &long, 100 + i as i64, vec![])));
        let b = build(&[dump("F", nodes)], "Text", "u", &mut Registry::default(), &Options { max_chars: 2_000, ..Options::default() });
        assert_eq!(b.tree_cut, Some("text size limit"));
        assert!(b.text.len() < 2_500, "{}", b.text.len());
    }

    #[test]
    fn quotes_in_names_are_escaped() {
        let nodes = ax(vec![("1", "RootWebArea", "T", 1, vec!["2"], Value::Null), ("2", "button", "Say \"hi\"", 2, vec![], json!({"focusable": true}))]);
        let b = build(&[dump("F", nodes)], "T", "u", &mut Registry::default(), &opts());
        assert!(b.text.contains(r#"button "Say \"hi\"" [ref=e1]"#), "{}", b.text);
    }
}
