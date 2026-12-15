//! HTML 조각 직렬화(innerHTML·outerHTML 읽기)와 이름 검사.
//!
//! 근거: WHATWG HTML 13.3 "Serializing HTML fragments"(void 요소, 원문 글자 요소의 비이스케이프, template 내용, 속성 이스케이프),
//! WHATWG DOM 2.1(이름 검사: XML `Name` 생성 규칙의 부분집합).
//! 순회는 반복문이라 깊은 트리에서도 호출 스택을 쓰지 않는다.
use html5ever::{local_name, ns};
use tabripple_read_model::dom::{Document, NodeKey, NodeKind};

fn is_void(local: &str) -> bool {
    matches!(local, "area" | "base" | "basefont" | "bgsound" | "br" | "col" | "embed" | "frame" | "hr" | "img" | "input" | "keygen" | "link" | "meta" | "param" | "source" | "track" | "wbr")
}

fn is_raw_text(local: &str, scripting: bool) -> bool {
    matches!(local, "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext") || (scripting && local == "noscript")
}

pub(crate) fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

struct Frame {
    next: Option<NodeKey>,
    /// 이 프레임이 끝나면 닫을 요소.
    close: Option<NodeKey>,
    raw: bool,
}

fn children_start(doc: &Document, n: NodeKey) -> Option<NodeKey> {
    // template은 자식이 아니라 내용 조각을 직렬화한다
    match doc.template_contents(n) {
        Some(c) => doc.first_child(c),
        None => doc.first_child(n),
    }
}

fn open_tag(doc: &Document, el: NodeKey, out: &mut String) -> (bool, bool) {
    let e = doc.element(el).expect("element");
    out.push('<');
    out.push_str(&e.local);
    for a in e.attrs.iter() {
        out.push(' ');
        if a.ns == ns!(xml) {
            out.push_str("xml:");
        } else if a.ns == ns!(xmlns) {
            if &*a.name != "xmlns" {
                out.push_str("xmlns:");
            }
        } else if a.ns == ns!(xlink) {
            out.push_str("xlink:");
        }
        out.push_str(&a.name);
        out.push_str("=\"");
        escape_attr(&a.value, out);
        out.push('"');
    }
    out.push('>');
    let html = e.ns == ns!(html);
    (html && is_void(&e.local), html)
}

/// `root`를 직렬화해 `out`에 붙인다. `include_root`가 거짓이면 자식들만(innerHTML), 참이면 `root` 자신도(outerHTML).
pub fn serialize(doc: &Document, root: NodeKey, include_root: bool, scripting: bool, out: &mut String) {
    let raw_of = |n: NodeKey| doc.element(n).is_some_and(|e| e.ns == ns!(html) && is_raw_text(&e.local, scripting));
    let mut stack: Vec<Frame> = Vec::new();
    if include_root && doc.kind(root) == Some(NodeKind::Element) {
        let (void, _) = open_tag(doc, root, out);
        if void {
            return;
        }
        stack.push(Frame { next: children_start(doc, root), close: Some(root), raw: raw_of(root) });
    } else {
        stack.push(Frame { next: children_start(doc, root), close: None, raw: raw_of(root) });
    }
    while let Some(top) = stack.last_mut() {
        let Some(n) = top.next else {
            let f = stack.pop().expect("frame");
            if let Some(el) = f.close {
                let e = doc.element(el).expect("element");
                out.push_str("</");
                out.push_str(&e.local);
                out.push('>');
            }
            continue;
        };
        top.next = doc.next_sibling(n);
        let raw = top.raw;
        match doc.kind(n) {
            Some(NodeKind::Element) => {
                let (void, _) = open_tag(doc, n, out);
                if !void {
                    stack.push(Frame { next: children_start(doc, n), close: Some(n), raw: raw_of(n) });
                }
            }
            Some(NodeKind::Text) => {
                let t = doc.text(n).unwrap_or("");
                if raw {
                    out.push_str(t);
                } else {
                    escape_text(t, out);
                }
            }
            Some(NodeKind::Comment) => {
                out.push_str("<!--");
                out.push_str(doc.character_data(n).unwrap_or(""));
                out.push_str("-->");
            }
            Some(NodeKind::Doctype) => {
                out.push_str("<!DOCTYPE ");
                out.push_str(doc.character_data(n).unwrap_or(""));
                out.push('>');
            }
            _ => {}
        }
    }
}

/// `Name` 생성 규칙의 부분집합: 처음은 글자·`_`·`:`·ASCII 밖 글자, 나머지는 거기에 숫자·`-`·`.`이 더해진다.
/// 공백·`/`·`>`·`=`·따옴표 등은 거절한다(createElement·setAttribute의 InvalidCharacterError).
pub fn is_valid_name(s: &str) -> bool {
    let mut it = s.chars();
    let Some(first) = it.next() else { return false };
    let start = |c: char| c.is_ascii_alphabetic() || c == '_' || c == ':' || (!c.is_ascii() && !c.is_whitespace() && !c.is_control());
    if !start(first) {
        return false;
    }
    it.all(|c| start(c) || c.is_ascii_digit() || c == '-' || c == '.')
}

/// 요소 `local`의 template 여부(HTML 이름 공간).
pub fn is_template(doc: &Document, el: NodeKey) -> bool {
    doc.is_html(el, &local_name!("template"))
}
