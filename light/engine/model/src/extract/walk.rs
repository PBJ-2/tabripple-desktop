//! 보이는 부분만 문서 순서로 훑는 반복 순회기.
//!
//! 근거: WHATWG HTML 15.3.1(UA 스타일시트의 `display: none` 요소 목록: head·script·style·template·noscript(스크립트 켜짐)·
//! `[hidden]`·`input[type=hidden]`·닫힌 dialog·datalist·rp 등), CSS Display 4(`display: none`은 하위 전체를 숨기고
//! `visibility: hidden`은 자손이 `visible`로 되돌릴 수 있다).
//!
//! 렌더러가 없으므로 보이는지의 판정은 요소 속성과 인라인 `style`만 본다. 외부·내장 스타일시트·클래스에 의한 숨김은 알 수 없다.
//! 깊이가 수십만이어도 호출 스택을 쓰지 않는다.
use crate::dom::{Document, FlatKids, NodeKey, NodeKind};
use html5ever::{local_name, ns};

/// 인라인 `style`에서 읽는 값.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct InlineStyle {
    /// `display` 값이 있고 none이면 Some(true), none이 아닌 값이면 Some(false).
    pub display_none: Option<bool>,
    /// `visibility` 값이 hidden·collapse이면 Some(true), visible이면 Some(false).
    pub visibility_hidden: Option<bool>,
    /// `white-space`가 공백을 보존하면 Some(true), normal·nowrap이면 Some(false).
    pub preserve_ws: Option<bool>,
}

/// `display`의 올바른 값인가(소문자로 바꾼 값). CSS Display 3의 문법: 전역 키워드, 단일 키워드(`none`·`contents`·표·루비 내부 값·
/// `inline-block` 같은 옛 값), 또는 바깥 값·안쪽 값·`list-item`을 최대 셋 이어 쓴 형태(`block flex`, `inline flow-root`, `list-item block`).
/// `var()`처럼 값을 알 수 없는 것은 올바르다고 보지 않는다(보이는지 판정할 수 없으므로 선언을 버린 것과 같게 다룬다).
fn is_valid_display(v: &str) -> bool {
    const SINGLE: &[&str] = &[
        "none", "contents", "block", "inline", "run-in", "flow", "flow-root", "table", "flex", "grid", "ruby", "math", "list-item", "table-row-group", "table-header-group",
        "table-footer-group", "table-row", "table-cell", "table-column-group", "table-column", "table-caption", "ruby-base", "ruby-text", "ruby-base-container",
        "ruby-text-container", "inline-block", "inline-table", "inline-flex", "inline-grid", "-webkit-box", "-webkit-inline-box", "-webkit-flex", "-webkit-inline-flex",
        "-moz-box", "-moz-inline-box", "inherit", "initial", "unset", "revert", "revert-layer",
    ];
    const MULTI: &[&str] = &["block", "inline", "run-in", "flow", "flow-root", "table", "flex", "grid", "ruby", "math", "list-item"];
    let mut words = v.split_ascii_whitespace();
    let Some(first) = words.next() else { return false };
    let rest: Vec<&str> = words.collect();
    if rest.is_empty() {
        return SINGLE.contains(&first);
    }
    rest.len() <= 2 && std::iter::once(first).chain(rest.iter().copied()).all(|w| MULTI.contains(&w))
}

/// CSS 주석(`/* … */`)을 공백 한 칸으로 바꾼다(CSS Syntax 4: 주석은 토큰을 가르므로 `inline/**/flex`는 `inline flex`와 같다).
/// 따옴표 문자열 안의 `/*`는 주석이 아니다. 닫히지 않은 주석은 끝까지 이어진다. 주석이 없으면 복사하지 않는다.
fn strip_css_comments(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains("/*") {
        return std::borrow::Cow::Borrowed(s);
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let (mut i, mut start) = (0, 0);
    let mut quote: Option<u8> = None;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(_), b'\\') => i += 1, // 따옴표 안의 이스케이프: 다음 바이트는 건너뛴다
            (Some(q), c) if c == q => quote = None,
            (None, b'"' | b'\'') => quote = Some(b[i]),
            (None, b'/') if b.get(i + 1) == Some(&b'*') => {
                out.push_str(&s[start..i]);
                out.push(' ');
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i += 2;
                start = i.min(b.len());
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out.push_str(&s[start.min(s.len())..]);
    std::borrow::Cow::Owned(out)
}

/// 인라인 `style`을 선언 단위로 읽는다. CSS Cascade 4의 중요도 순서를 따른다: `!important`가 붙은 선언은 붙지 않은 선언보다
/// 선언 순서와 관계없이 이기고, 중요도가 같으면 마지막 선언이 이긴다. 값이 올바르지 않은 선언은 버려지므로 중요도도 차지하지 않는다.
pub(crate) fn inline_style(style: &str) -> InlineStyle {
    let stripped = strip_css_comments(style);
    let style: &str = &stripped;
    let mut s = InlineStyle::default();
    // 속성마다 지금 자리 잡은 값이 important인가
    let (mut display_imp, mut visibility_imp, mut ws_imp) = (false, false, false);
    for decl in style.split(';') {
        let Some((name, value)) = decl.split_once(':') else { continue };
        let name = name.trim();
        let mut value = value.trim();
        let mut important = false;
        if let Some(i) = value.rfind('!') {
            if value[i + 1..].trim().eq_ignore_ascii_case("important") {
                value = value[..i].trim();
                important = true;
            }
        }
        let v = value.to_ascii_lowercase();
        if name.eq_ignore_ascii_case("display") {
            // 올바르지 않은 값(`display: bogus !important`)은 선언 자체가 버려지므로 중요도도 차지하지 않는다
            if is_valid_display(&v) && (important || !display_imp) {
                s.display_none = Some(v == "none");
                display_imp |= important;
            }
        } else if name.eq_ignore_ascii_case("visibility") {
            let parsed = match v.as_str() {
                "hidden" | "collapse" => Some(true),
                "visible" => Some(false),
                _ => None,
            };
            if parsed.is_some() && (important || !visibility_imp) {
                s.visibility_hidden = parsed;
                visibility_imp |= important;
            }
        } else if name.eq_ignore_ascii_case("white-space") {
            let parsed = match v.as_str() {
                "pre" | "pre-wrap" | "pre-line" | "break-spaces" => Some(true),
                "normal" | "nowrap" => Some(false),
                _ => None,
            };
            if parsed.is_some() && (important || !ws_imp) {
                s.preserve_ws = parsed;
                ws_imp |= important;
            }
        }
    }
    s
}

/// 요소 하나가 표시되지 않는가(하위 전체가 빠진다).
pub(crate) fn is_not_rendered(doc: &Document, el: NodeKey, style: &InlineStyle) -> bool {
    let Some(e) = doc.element(el) else { return false };
    // 작성자 스타일의 display가 UA 규칙보다 앞선다
    if let Some(none) = style.display_none {
        if none {
            return true;
        }
        // display가 none이 아니라고 적혀 있으면 [hidden]·닫힌 dialog 같은 UA 숨김을 되돌린다
        return e.ns == ns!(html) && is_always_hidden_tag(&e.local);
    }
    if e.ns == ns!(html) {
        if is_always_hidden_tag(&e.local) {
            return true;
        }
        if e.attr("hidden").is_some() {
            return true;
        }
        if e.local == local_name!("input") && e.attr("type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden")) {
            return true;
        }
        if e.local == local_name!("dialog") && e.attr("open").is_none() {
            return true;
        }
    } else if e.ns == ns!(svg) {
        // SVG에서 그려지지 않는 메타 요소
        return matches!(&*e.local, "title" | "desc" | "metadata" | "defs" | "style" | "script" | "clipPath" | "mask" | "pattern" | "marker" | "symbol" | "linearGradient" | "radialGradient" | "filter");
    }
    false
}

/// 속성과 무관하게 렌더되지 않는 HTML 요소(UA 스타일시트의 display: none, 스크립트가 켜진 문서의 noscript 포함).
/// `iframe`은 하위 문서를 합치지 않으므로 여기에 넣는다(설계 2.2). `area`는 UA 스타일시트상 display: none이지만
/// 클릭할 수 있는 링크이고 글자를 갖지 않으므로 넣지 않는다.
fn is_always_hidden_tag(local: &html5ever::LocalName) -> bool {
    matches!(
        &**local,
        "head" | "script" | "style" | "template" | "noscript" | "title" | "meta" | "link" | "base" | "datalist" | "param" | "source" | "track" | "rp" | "noembed" | "noframes" | "iframe" | "frame" | "frameset"
    )
}

/// 순회가 내보내는 사건.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Ev {
    /// 요소에 들어간다. `vis_hidden`: `visibility: hidden` 상속 중(자기 자신 포함).
    Enter { key: NodeKey, vis_hidden: bool },
    /// 글자 노드.
    Text { key: NodeKey, vis_hidden: bool, pre: bool },
    /// `Enter`에 대응하는 나옴(자식을 건너뛰었어도 나온다).
    Exit { key: NodeKey },
}

enum Item {
    /// `chain`: 이 항목을 꺼낼 때 다음 형제를 이어서 쌓는다(형제를 한꺼번에 쌓지 않으므로 자식이 수백만 개여도 첫 자식부터 곧 읽고
    /// 도중에 멈출 수 있다).
    Enter { key: NodeKey, vis_hidden: bool, pre: bool, chain: bool },
    Exit(NodeKey),
}

pub(crate) struct Walker<'a> {
    doc: &'a Document,
    stack: Vec<Item>,
    /// 방금 낸 `Enter`의 자식을 아직 쌓지 않았다.
    pending: Option<(NodeKey, bool, bool)>,
    /// `aria-hidden="true"` 하위도 뺀다(의미 구조용).
    skip_aria_hidden: bool,
    /// 숨김 판정을 받지 않고 들어가는 요소(이름 계산이 직접 가리킨 뿌리).
    force: Option<NodeKey>,
    /// 지금까지 꺼낸 항목 수(사건으로 나가지 않고 건너뛴 숨김 요소도 센다)와 그 상한. 상한에 닿으면 순회가 끝난다.
    popped: usize,
    limit: usize,
}

impl<'a> Walker<'a> {
    /// `root`의 자식들부터 훑는다(`root` 자신은 사건을 내지 않는다).
    pub(crate) fn children_of(doc: &'a Document, root: NodeKey, skip_aria_hidden: bool) -> Walker<'a> {
        let mut w = Walker { doc, stack: Vec::new(), pending: None, skip_aria_hidden, force: None, popped: 0, limit: usize::MAX };
        w.push_children(root, false, false);
        w
    }

    /// `root` 요소를 포함해 훑는다(자신이 숨겨져 있어도 들어간다: 이름 계산이 직접 가리킨 경우).
    pub(crate) fn including(doc: &'a Document, root: NodeKey, skip_aria_hidden: bool) -> Walker<'a> {
        let mut w = Walker { doc, stack: Vec::new(), pending: None, skip_aria_hidden, force: Some(root), popped: 0, limit: usize::MAX };
        w.stack.push(Item::Enter { key: root, vis_hidden: false, pre: false, chain: false });
        w
    }

    /// `parent`가 flat tree에서 그리는 자식을 쌓는다(CSS Scoping 1): shadow host는 빛 트리 자식 대신 shadow tree를 그리고,
    /// 노드가 배정된 슬롯은 그 노드들을, 배정이 없는 슬롯은 자신의 자식(fallback)을 그린다. 상속하는 값(visibility·공백 처리)은
    /// flat tree의 부모에서 내려온다.
    fn push_children(&mut self, parent: NodeKey, vis_hidden: bool, pre: bool) {
        match self.doc.flat_children(parent) {
            FlatKids::List(list) => {
                for k in list.into_iter().rev() {
                    self.stack.push(Item::Enter { key: k, vis_hidden, pre, chain: false });
                }
            }
            FlatKids::Chain(first) => {
                // 닫힌 `details`: HTML 15.4.3 렌더링은 첫 `summary` 자식만 보이고 나머지 내용은 숨긴다(content-visibility: hidden)
                if self.doc.is_html(parent, &local_name!("details")) && !self.doc.has_attr(parent, "open") && self.doc.shadow_root(parent).is_none() {
                    let summary = self.doc.children(parent).find(|&c| self.doc.is_html(c, &local_name!("summary")));
                    if let Some(k) = summary {
                        self.stack.push(Item::Enter { key: k, vis_hidden, pre, chain: false });
                    }
                    return;
                }
                if let Some(k) = first {
                    self.stack.push(Item::Enter { key: k, vis_hidden, pre, chain: true });
                }
            }
        }
    }

    /// 지금까지 한 일의 양(꺼낸 항목 수).
    pub(crate) fn work(&self) -> usize {
        self.popped
    }

    /// 꺼낼 수 있는 항목 수의 상한(이름 계산의 작업량 예산용). 넘으면 `next`가 None을 돌려준다.
    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
    }

    /// 방금 받은 `Enter`의 자식을 건너뛴다.
    pub(crate) fn skip_children(&mut self) {
        if let Some((k, _, _)) = self.pending.take() {
            self.stack.push(Item::Exit(k));
        }
    }
}

impl Iterator for Walker<'_> {
    type Item = Ev;

    fn next(&mut self) -> Option<Ev> {
        if let Some((k, vis, pre)) = self.pending.take() {
            self.stack.push(Item::Exit(k));
            self.push_children(k, vis, pre);
        }
        loop {
            let item = self.stack.pop()?;
            self.popped += 1;
            if self.popped > self.limit {
                self.stack.clear();
                return None;
            }
            match item {
                Item::Exit(key) => return Some(Ev::Exit { key }),
                Item::Enter { key, vis_hidden, pre, chain } => {
                    if chain {
                        if let Some(n) = self.doc.next_sibling(key) {
                            self.stack.push(Item::Enter { key: n, vis_hidden, pre, chain: true });
                        }
                    }
                    match self.doc.kind(key) {
                        Some(NodeKind::Text) => return Some(Ev::Text { key, vis_hidden, pre }),
                        Some(NodeKind::Element) => {
                            let e = self.doc.element(key).expect("element");
                            let style = e.attr("style").map(inline_style).unwrap_or_default();
                            let forced = self.force == Some(key);
                            if !forced && is_not_rendered(self.doc, key, &style) {
                                continue;
                            }
                            if !forced && self.skip_aria_hidden && e.attr("aria-hidden").is_some_and(|v| v.trim().eq_ignore_ascii_case("true")) {
                                continue;
                            }
                            // 직접 가리킨 뿌리는 자기 `visibility`를 자손에게 물려주지 않는다(accname 1.2: 가리킨 숨은 뿌리 아래의 숨기지 않은 자손은 이름에 든다)
                            let vis = if forced { false } else { style.visibility_hidden.unwrap_or(vis_hidden) };
                            let pre = style.preserve_ws.unwrap_or(pre || (e.ns == ns!(html) && matches!(&*e.local, "pre" | "textarea" | "listing" | "xmp" | "plaintext")));
                            self.pending = Some((key, vis, pre));
                            return Some(Ev::Enter { key, vis_hidden: vis });
                        }
                        // 주석·doctype·조각은 사건을 내지 않는다
                        _ => continue,
                    }
                }
            }
        }
    }
}
