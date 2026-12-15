//! 시험 도우미: 트리를 괄호 문자열로 적어 구조를 한 줄로 비교한다.
#![allow(dead_code)]
use tabripple_read_model::{Document, NodeKey, NodeKind};

/// `div(p("글자"),span)` 모양. 주석은 `<!--…-->`, 조각 안 템플릿 내용은 `template{…}`.
pub fn outline(doc: &Document, key: NodeKey) -> String {
    let mut out = String::new();
    // 재귀 대신 명시적 스택(깊은 트리 시험에서도 쓴다)
    enum Step {
        Node(NodeKey),
        Raw(&'static str),
        Comma,
    }
    let mut stack = vec![Step::Node(key)];
    while let Some(s) = stack.pop() {
        match s {
            Step::Raw(r) => out.push_str(r),
            Step::Comma => out.push(','),
            Step::Node(k) => match doc.kind(k) {
                Some(NodeKind::Text) => {
                    out.push('"');
                    out.push_str(&doc.text(k).unwrap().replace('\n', "\\n"));
                    out.push('"');
                }
                Some(NodeKind::Comment) => {
                    out.push_str("<!--");
                    out.push_str(doc.character_data(k).unwrap());
                    out.push_str("-->");
                }
                Some(NodeKind::Doctype) => out.push_str("<!doctype>"),
                Some(NodeKind::Element) => {
                    out.push_str(&doc.element(k).unwrap().local);
                    let tc = doc.template_contents(k);
                    let kids: Vec<NodeKey> = doc.children(k).collect();
                    if kids.is_empty() && tc.is_none() {
                        continue;
                    }
                    out.push('(');
                    stack.push(Step::Raw(")"));
                    for (i, c) in kids.iter().enumerate().rev() {
                        stack.push(Step::Node(*c));
                        if i > 0 {
                            stack.push(Step::Comma);
                        }
                    }
                    if let Some(t) = tc {
                        let n = doc.children(t).count();
                        out.push_str(&format!("template{{{}}}", outline_children(doc, t)));
                        if n > 0 && !kids.is_empty() {
                            out.push(',');
                        }
                    }
                }
                Some(NodeKind::Document | NodeKind::Fragment) => {
                    let kids: Vec<NodeKey> = doc.children(k).collect();
                    for (i, c) in kids.iter().enumerate().rev() {
                        stack.push(Step::Node(*c));
                        if i > 0 {
                            stack.push(Step::Comma);
                        }
                    }
                }
                None => out.push_str("<stale>"),
            },
        }
    }
    out
}

fn outline_children(doc: &Document, key: NodeKey) -> String {
    outline(doc, key)
}

/// 요소의 `id`로 찾는다(없으면 패닉).
pub fn by_id(doc: &Document, id: &str) -> NodeKey {
    doc.element_by_id(id).unwrap_or_else(|| panic!("no element with id {id}"))
}

/// body의 개요.
pub fn body_outline(doc: &Document) -> String {
    outline(doc, doc.body().expect("body"))
}
