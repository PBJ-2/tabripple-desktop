//! 의미 구조 스냅샷: 역할·이름·제목 수준·폼 상태·링크 목적지를 들여쓴 목록으로 직접 쓴다(중간 트리나 JSON을 만들지 않는다).
//!
//! 형식(한 줄이 한 항목, 들여쓰기 두 칸이 한 단계):
//! ```text
//! - heading "제목" [level=1]
//! - link "다음" -> https://example.test/next
//! - textbox "이메일" [required]: "a@b.test"
//! - text "그냥 글자"
//! ```
//! 근거: WAI-ARIA 1.2(역할·상태·속성), ARIA in HTML(요소별 역할), Accessible Name 1.2(이름), 설계 문서 2.3.
//! 실제 OS 접근성 트리와 같다고 주장하지 않는다. 렌더러가 없으므로 보이는지의 판정은 속성과 인라인 스타일만 쓴다.
//!
//! 규칙: 역할이 없는 래퍼와 문장 안의 강조 표지는 줄을 만들지 않고 자식만 내보낸다. 이름을 내용에서 얻는 역할(링크·버튼·
//! 제목 등)은 이름을 한 줄에 싣고 자식 글자는 되풀이하지 않는다(그 안의 다른 역할 요소는 아래에 나온다).
//! `aria-hidden="true"`·`hidden`·`display:none` 하위는 나오지 않는다. 비밀번호 칸은 값을 싣지 않는다.
//! 예산(`max_bytes`)은 출력 바이트 길이이며 줄 단위로만 끊는다.
use super::links::{base_url, resolve_link};
use super::name::{collapse, Namer};
use super::role::{is_leaf_text_role, is_transparent, name_from_content, role_of, sectioning_tag, RoleCtx};
use super::text::{boundary, is_collapsible_ws, Sep};
use super::walk::{Ev, Walker};
use super::LiveForms;
use crate::dom::{Document, ElementData, NodeKey};
use html5ever::ns;
use url::Url;

#[derive(Clone, Debug)]
pub struct SnapshotOptions {
    /// 출력 바이트 상한(helper의 `snapshot_max_chars`와 바이트 길이를 비교하는 현재 계약).
    pub max_bytes: usize,
    /// 이름 글자 수 상한.
    pub max_name_chars: usize,
    /// 글자 줄 하나의 글자 수 상한.
    pub max_text_chars: usize,
    /// 폼 값 글자 수 상한.
    pub max_value_chars: usize,
    /// 링크 목적지 글자 수 상한(넘으면 목적지를 뺀다).
    pub max_url_chars: usize,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        SnapshotOptions { max_bytes: 400_000, max_name_chars: 500, max_text_chars: 500, max_value_chars: 200, max_url_chars: 2_000 }
    }
}

pub struct Snapshot {
    pub text: String,
    /// 예산 때문에 뒤쪽 줄을 버렸다.
    pub truncated: bool,
}

/// 들여쓰기 단계의 상한(수만 겹 중첩 목록이 줄마다 수만 칸을 쓰지 않게).
const MAX_INDENT_LEVELS: usize = 40;

struct Out {
    s: String,
    max: usize,
    truncated: bool,
}

impl Out {
    /// 한 줄을 쓴다. 예산을 넘으면 쓰지 않고 false.
    fn line(&mut self, depth: usize, body: &str) -> bool {
        let indent = depth.min(MAX_INDENT_LEVELS) * 2;
        let need = indent + body.len() + 1;
        if self.s.len() + need > self.max {
            self.truncated = true;
            return false;
        }
        for _ in 0..indent {
            self.s.push(' ');
        }
        self.s.push_str(body);
        self.s.push('\n');
        true
    }
}

/// 큰따옴표 문자열 리터럴. 따옴표·역슬래시·제어 문자를 이스케이프한다.
fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn cut_chars(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        return s.to_owned();
    }
    let mut t: String = s.chars().take(cap.saturating_sub(1)).collect();
    t.push('…');
    t
}

fn aria_is(e: &ElementData, name: &str, want: &str) -> bool {
    e.attr(name).is_some_and(|v| v.trim().eq_ignore_ascii_case(want))
}

/// 상위 요소에서 이어받는 상태.
#[derive(Clone, Copy)]
struct Frame {
    depth_inc: bool,
    flush_on_exit: bool,
    in_sectioning: bool,
    suppress: bool,
    in_disabled_fieldset: bool,
}

struct Builder<'a> {
    doc: &'a Document,
    namer: Namer<'a>,
    base: Url,
    document_url: &'a Url,
    opts: &'a SnapshotOptions,
    out: Out,
    depth: usize,
    pending: String,
    pending_space: bool,
}

impl<'a> Builder<'a> {
    fn add_text(&mut self, t: &str) {
        for c in t.chars() {
            if is_collapsible_ws(c) {
                self.pending_space = !self.pending.is_empty();
            } else {
                if self.pending.chars().count() >= self.opts.max_text_chars + 1 {
                    return;
                }
                if self.pending_space {
                    self.pending.push(' ');
                    self.pending_space = false;
                }
                self.pending.push(c);
            }
        }
    }

    fn flush_text(&mut self) -> bool {
        self.pending_space = false;
        if self.pending.is_empty() {
            return true;
        }
        let t = cut_chars(&std::mem::take(&mut self.pending), self.opts.max_text_chars);
        self.out.line(self.depth, &format!("- text {}", quote(&t)))
    }

    fn states(&self, key: NodeKey, role: &str, e: &ElementData, in_disabled_fieldset: bool) -> String {
        let mut s = String::new();
        if role == "heading" {
            let lvl = e
                .attr("aria-level")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&n| n >= 1)
                .or_else(|| match &*e.local {
                    "h1" => Some(1),
                    "h2" => Some(2),
                    "h3" => Some(3),
                    "h4" => Some(4),
                    "h5" => Some(5),
                    "h6" => Some(6),
                    _ => None,
                })
                .unwrap_or(2);
            s.push_str(&format!(" [level={lvl}]"));
        } else if let Some(n) = e.attr("aria-level").and_then(|v| v.trim().parse::<u32>().ok()).filter(|&n| n >= 1) {
            if matches!(role, "listitem" | "treeitem" | "row") {
                s.push_str(&format!(" [level={n}]"));
            }
        }
        if matches!(role, "checkbox" | "radio" | "switch" | "menuitemcheckbox" | "menuitemradio") {
            let native = e.ns == ns!(html) && &*e.local == "input";
            if native {
                if self.namer.is_checked(key) {
                    s.push_str(" [checked]");
                }
            } else if aria_is(e, "aria-checked", "true") {
                s.push_str(" [checked]");
            } else if aria_is(e, "aria-checked", "mixed") {
                s.push_str(" [checked=mixed]");
            }
        }
        if role == "button" {
            if aria_is(e, "aria-pressed", "true") {
                s.push_str(" [pressed]");
            } else if aria_is(e, "aria-pressed", "mixed") {
                s.push_str(" [pressed=mixed]");
            }
        }
        if (e.ns == ns!(html) && &*e.local == "option" && self.namer.is_selected(key)) || aria_is(e, "aria-selected", "true") {
            s.push_str(" [selected]");
        }
        if e.ns == ns!(html) && &*e.local == "details" {
            s.push_str(if e.attr("open").is_some() { " [expanded]" } else { " [collapsed]" });
        } else if aria_is(e, "aria-expanded", "true") {
            s.push_str(" [expanded]");
        } else if aria_is(e, "aria-expanded", "false") {
            s.push_str(" [collapsed]");
        }
        let form_control = e.ns == ns!(html) && matches!(&*e.local, "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset");
        if aria_is(e, "aria-disabled", "true") || (form_control && (e.attr("disabled").is_some() || in_disabled_fieldset)) {
            s.push_str(" [disabled]");
        }
        let native_field = e.ns == ns!(html) && matches!(&*e.local, "input" | "select" | "textarea");
        if aria_is(e, "aria-required", "true") || (native_field && e.attr("required").is_some()) {
            s.push_str(" [required]");
        }
        if aria_is(e, "aria-readonly", "true") || (e.ns == ns!(html) && matches!(&*e.local, "input" | "textarea") && e.attr("readonly").is_some()) {
            s.push_str(" [readonly]");
        }
        if e.attr("aria-invalid").is_some_and(|v| !v.trim().eq_ignore_ascii_case("false") && !v.trim().is_empty()) {
            s.push_str(" [invalid]");
        }
        if e.attr("aria-current").is_some_and(|v| !v.trim().eq_ignore_ascii_case("false") && !v.trim().is_empty()) {
            s.push_str(" [current]");
        }
        s
    }

    /// 입력 컨트롤이 보여 줄 값. 비밀번호는 없다.
    fn value_of(&self, key: NodeKey, role: &str, e: &ElementData) -> Option<String> {
        let native_select = e.ns == ns!(html) && &*e.local == "select";
        if !native_select && !matches!(role, "textbox" | "searchbox" | "combobox" | "spinbutton" | "slider") {
            return None;
        }
        let v = if e.ns == ns!(html) {
            match &*e.local {
                "input" => {
                    if e.attr("type").is_some_and(|t| t.trim().eq_ignore_ascii_case("password")) {
                        return None;
                    }
                    self.namer.live_value(key).or(e.attr("value")).map(collapse)
                }
                "textarea" => Some(match self.namer.live_value(key) {
                    Some(v) => collapse(v),
                    None => collapse(&self.doc.text_content(key)),
                }),
                "select" => Some(self.namer.selected_text(key)),
                _ => None,
            }
        } else {
            None
        };
        let v = v.or_else(|| e.attr("aria-valuetext").or(e.attr("aria-valuenow")).map(collapse));
        v.filter(|s| !s.is_empty()).map(|s| cut_chars(&s, self.opts.max_value_chars))
    }

    fn link_target(&self, e: &ElementData) -> Option<String> {
        let href = e.attr("href")?;
        let u = resolve_link(&self.base, self.document_url, href)?;
        (u.as_str().chars().count() <= self.opts.max_url_chars).then(|| u.into())
    }
}

pub fn extract_snapshot(doc: &Document, document_url: &Url, opts: &SnapshotOptions) -> Snapshot {
    extract_snapshot_live(doc, document_url, opts, &LiveForms::default())
}

/// 스크립트가 정한 폼 상태(`live`)를 함께 보는 스냅샷: 입력 칸의 값, 체크 상자·라디오의 `[checked]`, option의 `[selected]`와 select의 값이
/// 속성(기본값)이 아니라 페이지가 보는 지금 상태를 따른다. `live`에 없는 컨트롤은 속성을 따른다.
pub fn extract_snapshot_live(doc: &Document, document_url: &Url, opts: &SnapshotOptions, live: &LiveForms) -> Snapshot {
    let mut b = Builder {
        doc,
        namer: Namer::with_live(doc, opts.max_name_chars.saturating_sub(1).max(1), live),
        base: base_url(doc, document_url),
        document_url,
        opts,
        out: Out { s: String::new(), max: opts.max_bytes, truncated: false },
        depth: 0,
        pending: String::new(),
        pending_space: false,
    };
    let mut stack: Vec<Frame> = Vec::new();
    let root_frame = Frame { depth_inc: false, flush_on_exit: false, in_sectioning: false, suppress: false, in_disabled_fieldset: false };
    let mut w = Walker::children_of(doc, doc.root(), true);
    'walk: while let Some(ev) = w.next() {
        let cur = stack.last().copied().unwrap_or(root_frame);
        match ev {
            Ev::Text { key, vis_hidden, .. } => {
                if !vis_hidden && !cur.suppress {
                    b.add_text(doc.text(key).unwrap_or(""));
                }
            }
            Ev::Exit { .. } => {
                let f = stack.pop().unwrap_or(root_frame);
                if f.flush_on_exit && !b.flush_text() {
                    break 'walk;
                }
                if f.depth_inc {
                    b.depth -= 1;
                }
            }
            Ev::Enter { key, vis_hidden, .. } => {
                let e = doc.element(key).expect("element");
                let block = boundary(doc, key) >= Sep::Line || (e.ns == ns!(html) && &*e.local == "br");
                let in_sectioning = cur.in_sectioning || sectioning_tag(e);
                let mut in_disabled = cur.in_disabled_fieldset;
                if e.ns == ns!(html) {
                    if &*e.local == "fieldset" && e.attr("disabled").is_some() {
                        in_disabled = true;
                    } else if &*e.local == "legend" {
                        in_disabled = false;
                    }
                }
                let transparent_frame = Frame { depth_inc: false, flush_on_exit: block, in_sectioning, suppress: cur.suppress, in_disabled_fieldset: in_disabled };
                if vis_hidden {
                    // visibility:hidden: 자신은 나오지 않지만 자손이 visible로 되돌릴 수 있다
                    stack.push(transparent_frame);
                    continue;
                }
                let role = role_of(doc, key, RoleCtx { in_sectioning: cur.in_sectioning });
                // 값만 보여 주는 컨트롤의 자식은 읽지 않는다
                let opaque_children = e.ns == ns!(html) && matches!(&*e.local, "textarea" | "select" | "script" | "style");
                if is_transparent(role) {
                    if block && !b.flush_text() {
                        break 'walk;
                    }
                    if opaque_children {
                        w.skip_children();
                    }
                    stack.push(transparent_frame);
                    continue;
                }
                let role = role.expect("non-transparent roles exist");
                if cur.suppress && role == "img" {
                    w.skip_children();
                    stack.push(transparent_frame);
                    continue;
                }
                let leaf = is_leaf_text_role(role);
                let from_content = leaf && name_from_content(role);
                let name = b.namer.name(key, from_content);
                // 이름 없는 장식 이미지는 정보가 없다
                if role == "img" && name.is_empty() {
                    w.skip_children();
                    stack.push(transparent_frame);
                    continue;
                }
                if !b.flush_text() {
                    break 'walk;
                }
                let mut line = format!("- {role}");
                if !name.is_empty() {
                    line.push(' ');
                    line.push_str(&quote(&name));
                }
                line.push_str(&b.states(key, role, e, in_disabled));
                if role == "link" {
                    if let Some(t) = b.link_target(e) {
                        line.push_str(" -> ");
                        line.push_str(&t);
                    }
                }
                if let Some(v) = b.value_of(key, role, e) {
                    line.push_str(": ");
                    line.push_str(&quote(&v));
                }
                if !b.out.line(b.depth, &line) {
                    break 'walk;
                }
                if opaque_children || matches!(role, "img" | "separator") {
                    w.skip_children();
                }
                b.depth += 1;
                stack.push(Frame { depth_inc: true, flush_on_exit: true, in_sectioning, suppress: cur.suppress || leaf, in_disabled_fieldset: in_disabled });
            }
        }
    }
    if !b.out.truncated {
        b.flush_text();
    }
    Snapshot { truncated: b.out.truncated, text: b.out.s }
}
