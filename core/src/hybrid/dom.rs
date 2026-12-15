//! 정제기가 읽는 DOM. html5ever의 **트리 빌더**(브라우저와 같은 HTML 구문 분석 규칙)가 만든 트리를 칸 배열에 담는다.
//! 토큰만 훑으면 브라우저가 고쳐 읽는 방식(`<noscript>`·`<title>`·`<math>` 안의 가려진 태그, 닫히지 않은 태그)과 어긋나 정제를 우회당하므로,
//! 정제기는 이 트리를 걸으며 허용 목록에 있는 것만 다시 직렬화한다.
use html5ever::interface::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{Attribute, QualName, ns, parse_document};
use html5ever::tree_builder::TreeBuilderOpts;
use std::borrow::Cow;
use std::cell::RefCell;

pub type Id = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ns {
    Html,
    Svg,
    Math,
    Other,
}

#[derive(Debug, Clone)]
pub struct El {
    pub ns: Ns,
    /// 소문자 지역 이름(svg의 `foreignObject`도 `foreignobject`).
    pub name: String,
    /// 구문 분석기가 준 원래 대소문자의 이름(트리 빌더가 `foreignObject` 같은 통합 지점을 알아보려면 원래 이름이 필요하다).
    pub raw: String,
    /// MathML `annotation-xml`이 HTML 통합 지점인가(트리 빌더가 묻는다).
    pub math_ip: bool,
    /// (이름, 값). 이름은 접두사가 있으면 `xlink:href`처럼 합치고 원래 대소문자를 둔다(`viewBox`).
    pub attrs: Vec<(String, String)>,
}

impl El {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone)]
pub enum Kind {
    Document,
    Doctype,
    Text(String),
    /// 주석·처리 명령: 정제 때 모두 버린다.
    Skipped,
    Element(El),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub kind: Kind,
    pub parent: Option<Id>,
    pub children: Vec<Id>,
}

/// 문서의 배치 방식(문서 유형 선언이 정한다): 표준, 제한적 호환(그림 아래 줄 간격만 옛 방식), 호환(옛 방식).
/// 호환 방식의 문서는 같은 글이어도 그림 줄 높이·표 안 글꼴 상속 같은 것이 달라 배치가 달라진다.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Standards,
    LimitedQuirks,
    Quirks,
}

#[derive(Debug, Default)]
pub struct Dom {
    pub nodes: Vec<Node>,
    pub mode: Mode,
}

impl Dom {
    pub const ROOT: Id = 0;

    pub fn node(&self, id: Id) -> &Node {
        &self.nodes[id]
    }

    pub fn el(&self, id: Id) -> Option<&El> {
        match &self.nodes[id].kind {
            Kind::Element(e) => Some(e),
            _ => None,
        }
    }

    /// 노드가 만들어진 수(문서 노드 포함).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// `id` 아래 글자 노드를 이어 붙인 글(자식만, 깊게 내려가지 않는다).
    pub fn text_of(&self, id: Id) -> String {
        self.nodes[id].children.iter().filter_map(|c| if let Kind::Text(t) = &self.nodes[*c].kind { Some(t.as_str()) } else { None }).collect()
    }
}

/// 구문 분석기가 묻는 요소 이름(칸 배열 안에 있어 빌려줄 수 없으니 값으로 돌려준다).
#[derive(Debug)]
pub struct Name {
    ns: html5ever::Namespace,
    local: html5ever::LocalName,
}

impl html5ever::interface::ElemName for Name {
    fn ns(&self) -> &html5ever::Namespace {
        &self.ns
    }

    fn local_name(&self) -> &html5ever::LocalName {
        &self.local
    }
}

struct Sink {
    dom: RefCell<Dom>,
    /// 템플릿 요소 → 내용을 담는 노드. 선언형 그림자 루트로 읽지 않고 템플릿 요소 자체를 내용 상자로 쓴다(자식이 곧 내용).
    quirks: RefCell<QuirksMode>,
}

fn ns_of(n: &html5ever::Namespace) -> Ns {
    if *n == ns!(html) {
        Ns::Html
    } else if *n == ns!(svg) {
        Ns::Svg
    } else if *n == ns!(mathml) {
        Ns::Math
    } else {
        Ns::Other
    }
}

fn attr_name(a: &Attribute) -> String {
    match &a.name.prefix {
        Some(p) if !p.is_empty() => format!("{p}:{}", a.name.local),
        _ => a.name.local.to_string(),
    }
}

impl Sink {
    fn add(&self, kind: Kind) -> Id {
        let mut d = self.dom.borrow_mut();
        d.nodes.push(Node { kind, parent: None, children: Vec::new() });
        d.nodes.len() - 1
    }

    fn detach(&self, id: Id) {
        let mut d = self.dom.borrow_mut();
        if let Some(p) = d.nodes[id].parent.take() {
            d.nodes[p].children.retain(|c| *c != id);
        }
    }

    /// `parent`의 `at`번째 자리(None이면 끝)에 글자나 노드를 넣는다. 이웃한 글자는 합친다.
    fn put(&self, parent: Id, at: Option<usize>, child: NodeOrText<Id>) {
        match child {
            NodeOrText::AppendText(t) => {
                let mut d = self.dom.borrow_mut();
                let idx = at.unwrap_or(d.nodes[parent].children.len());
                if idx > 0 {
                    let prev = d.nodes[parent].children[idx - 1];
                    if let Kind::Text(s) = &mut d.nodes[prev].kind {
                        s.push_str(&t);
                        return;
                    }
                }
                d.nodes.push(Node { kind: Kind::Text(t.to_string()), parent: Some(parent), children: Vec::new() });
                let id = d.nodes.len() - 1;
                d.nodes[parent].children.insert(idx, id);
            }
            NodeOrText::AppendNode(id) => {
                self.detach(id);
                let mut d = self.dom.borrow_mut();
                let idx = at.unwrap_or(d.nodes[parent].children.len()).min(d.nodes[parent].children.len());
                d.nodes[id].parent = Some(parent);
                d.nodes[parent].children.insert(idx, id);
            }
        }
    }

    fn index_in_parent(&self, id: Id) -> Option<(Id, usize)> {
        let d = self.dom.borrow();
        let p = d.nodes[id].parent?;
        let i = d.nodes[p].children.iter().position(|c| *c == id)?;
        Some((p, i))
    }
}

impl TreeSink for Sink {
    type Handle = Id;
    type Output = Dom;
    type ElemName<'a> = Name;

    fn finish(self) -> Dom {
        let mut dom = self.dom.into_inner();
        dom.mode = match self.quirks.into_inner() {
            QuirksMode::NoQuirks => Mode::Standards,
            QuirksMode::LimitedQuirks => Mode::LimitedQuirks,
            QuirksMode::Quirks => Mode::Quirks,
        };
        dom
    }

    fn parse_error(&self, _: Cow<'static, str>) {}

    fn get_document(&self) -> Id {
        Dom::ROOT
    }

    fn elem_name<'a>(&'a self, target: &'a Id) -> Name {
        let d = self.dom.borrow();
        match &d.nodes[*target].kind {
            Kind::Element(e) => {
                let ns = match e.ns {
                    Ns::Html => ns!(html),
                    Ns::Svg => ns!(svg),
                    Ns::Math => ns!(mathml),
                    Ns::Other => ns!(),
                };
                Name { ns, local: html5ever::LocalName::from(e.raw.as_str()) }
            }
            _ => panic!("not an element"),
        }
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Id {
        let attrs = attrs.iter().map(|a| (attr_name(a), a.value.to_string())).collect();
        let raw = name.local.to_string();
        self.add(Kind::Element(El { ns: ns_of(&name.ns), name: raw.to_ascii_lowercase(), raw, math_ip: flags.mathml_annotation_xml_integration_point, attrs }))
    }

    fn is_mathml_annotation_xml_integration_point(&self, target: &Id) -> bool {
        matches!(&self.dom.borrow().nodes[*target].kind, Kind::Element(e) if e.math_ip)
    }

    fn create_comment(&self, _: StrTendril) -> Id {
        self.add(Kind::Skipped)
    }

    fn create_pi(&self, _: StrTendril, _: StrTendril) -> Id {
        self.add(Kind::Skipped)
    }

    fn append(&self, parent: &Id, child: NodeOrText<Id>) {
        self.put(*parent, None, child);
    }

    fn append_based_on_parent_node(&self, element: &Id, prev_element: &Id, child: NodeOrText<Id>) {
        if self.index_in_parent(*element).is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {
        let id = self.add(Kind::Doctype);
        self.put(Dom::ROOT, None, NodeOrText::AppendNode(id));
    }

    fn get_template_contents(&self, target: &Id) -> Id {
        // 템플릿 요소의 자식이 곧 템플릿 내용이다(선언형 그림자 루트의 내용도 그대로 템플릿 요소 아래에 둔다).
        *target
    }

    fn same_node(&self, x: &Id, y: &Id) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        *self.quirks.borrow_mut() = mode;
    }

    fn append_before_sibling(&self, sibling: &Id, new_node: NodeOrText<Id>) {
        // 옮겨 오는 노드가 같은 부모에 있으면 먼저 떼야 자리 번호가 맞는다
        if let NodeOrText::AppendNode(n) = &new_node {
            self.detach(*n);
        }
        if let Some((p, i)) = self.index_in_parent(*sibling) {
            self.put(p, Some(i), new_node);
        }
    }

    fn add_attrs_if_missing(&self, target: &Id, attrs: Vec<Attribute>) {
        let mut d = self.dom.borrow_mut();
        if let Kind::Element(e) = &mut d.nodes[*target].kind {
            for a in attrs {
                let n = attr_name(&a);
                if !e.attrs.iter().any(|(k, _)| *k == n) {
                    e.attrs.push((n, a.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Id) {
        self.detach(*target);
    }

    fn reparent_children(&self, node: &Id, new_parent: &Id) {
        let kids: Vec<Id> = std::mem::take(&mut self.dom.borrow_mut().nodes[*node].children);
        for k in kids {
            self.dom.borrow_mut().nodes[k].parent = None;
            self.put(*new_parent, None, NodeOrText::AppendNode(k));
        }
    }
}

/// 글을 브라우저와 같은 규칙으로 읽어 트리를 만든다. 스크립트는 꺼진 문서로 읽는다(`<noscript>` 안도 태그로 읽혀 정제 대상이 된다).
pub fn parse(html: &str) -> Dom {
    let sink = Sink { dom: RefCell::new(Dom { nodes: vec![Node { kind: Kind::Document, parent: None, children: Vec::new() }], mode: Mode::Standards }), quirks: RefCell::new(QuirksMode::NoQuirks) };
    let opts = html5ever::ParseOpts { tree_builder: TreeBuilderOpts { scripting_enabled: false, ..Default::default() }, ..Default::default() };
    parse_document(sink, opts).one(StrTendril::from_slice(html))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(d: &Dom) -> Vec<String> {
        d.nodes.iter().filter_map(|n| if let Kind::Element(e) = &n.kind { Some(e.name.clone()) } else { None }).collect()
    }

    #[test]
    fn reads_the_tree_the_way_a_browser_does() {
        // 닫히지 않은 태그, 표 안의 잘못된 자리, noscript 안의 가려진 태그를 브라우저처럼 읽는다
        let d = parse("<p>a<b>b<p>c<table><div>x</div><tr><td>y</table><noscript><img src=x></noscript>");
        let n = names(&d);
        assert!(n.contains(&"img".to_string()), "scripting is off: noscript content is real elements: {n:?}");
        let div = d.nodes.iter().position(|n| matches!(&n.kind, Kind::Element(e) if e.name == "div")).unwrap();
        let parent = d.nodes[div].parent.unwrap();
        assert!(!matches!(&d.nodes[parent].kind, Kind::Element(e) if e.name == "table"), "foster parenting moves the div out of the table");
    }

    #[test]
    fn namespaces_and_attribute_names_survive() {
        let d = parse("<svg viewBox=\"0 0 1 1\"><use xlink:href=\"#a\"/><foreignObject><p>x</p></foreignObject></svg><math><mi>x</mi></math>");
        let svg = d.nodes.iter().find_map(|n| if let Kind::Element(e) = &n.kind { (e.name == "svg").then_some(e) } else { None }).unwrap();
        assert_eq!((svg.ns, svg.attr("viewBox")), (Ns::Svg, Some("0 0 1 1")));
        let use_ = d.nodes.iter().find_map(|n| if let Kind::Element(e) = &n.kind { (e.name == "use").then_some(e) } else { None }).unwrap();
        assert_eq!(use_.attrs[0].0, "xlink:href");
        assert!(d.nodes.iter().any(|n| matches!(&n.kind, Kind::Element(e) if e.name == "foreignobject" && e.ns == Ns::Svg)));
        assert!(d.nodes.iter().any(|n| matches!(&n.kind, Kind::Element(e) if e.name == "mi" && e.ns == Ns::Math)));
    }

    #[test]
    fn template_content_hangs_under_the_template() {
        let d = parse("<template shadowrootmode=open><style>p{}</style><slot></slot></template>");
        // (구문 분석기가 선언형 그림자 루트를 시도하며 부모 없는 템플릿 요소를 하나 더 만든다: 문서에 붙은 것을 본다)
        let t = d.nodes.iter().position(|n| n.parent.is_some() && matches!(&n.kind, Kind::Element(e) if e.name == "template")).unwrap();
        let kids: Vec<_> = d.nodes[t].children.iter().filter_map(|c| d.el(*c).map(|e| e.name.clone())).collect();
        assert_eq!(kids, vec!["style", "slot"]);
    }
}
