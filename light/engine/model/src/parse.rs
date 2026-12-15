//! html5ever 연결부: `TreeSink`를 arena 문서에 붙이고, 스크립트에서 멈췄다 이어 가는 파서 구동기를 둔다.
//!
//! 근거: html5ever 0.39 `TreeSink`·`TokenizerResult::Script` 문서, WHATWG HTML 13.2.6(트리 구성)과
//! 13.2.5.x의 "script end tag" 처리, 4.12.1.x document.write의 "insertion point" 규칙.
//!
//! 핸들은 12바이트 `NodeKey`다(`Rc<RefCell<Node>>`를 노드마다 만들지 않는다). 파서가 `&self`로 트리를 바꾸므로
//! 문서 전체를 한 겹의 `RefCell`로 감싼다. 파서 호출이 끝나면 빌림이 모두 풀리므로 스크립트 실행 중에는 문서를
//! `HtmlParser::document`·`document_mut`로 자유롭게 읽고 바꿀 수 있다.
//!
//! 한도는 입력이 들어오는 모든 길(`run`·`write`·`finish`)에서 같은 방식으로 지킨다: 입력을 `FEED_CHUNK` 단위로 잘라 먹이고
//! 덩어리마다 깊이·노드 수·속성 한도를 확인한다. 속성 폭주(옛 html5ever는 속성마다 앞선 이름을 모두 비교해 제곱 비용이 들었다)는
//! 입력을 미리 훑어 막지 않는다: 복사해 둔 html5ever 토크나이저가 중복 검사를 O(1)로 하고 태그당 속성 수·바이트 한도를 직접 지킨다.
use crate::dom::{mark, Attr, Document, ElementData, NodeKey, ShadowInfo, ShadowMode, SlotAssignment};
use html5ever::driver::{ParseOpts, Parser};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tokenizer::{AttrLimit, BufferQueue, TokenizerOpts};
use html5ever::tree_builder::{ElemName, ElementFlags, NodeOrText, QuirksMode, Tracer, TreeBuilderOpts, TreeSink};
use html5ever::{local_name, ns, parse_document, parse_fragment, Attribute, LocalName, Namespace, QualName};
use markup5ever::TokenizerResult;
use std::borrow::Cow;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;

/// 보관하는 파싱 오류 메시지 수의 상한(개수는 따로 센다).
const MAX_KEPT_ERRORS: usize = 16;

/// 요소 이름 빌림. `Ref`가 문서 빌림을 쥐고 있는 동안만 산다.
/// 해제된 핸들을 물으면 패닉하지 않고 자리 표시 요소를 돌려주며 파서에 표시를 남겨 다음 확인에서 `StopReason::StaleNode`로 끊는다.
#[derive(Debug)]
pub enum ElemNameRef<'a> {
    Live(Ref<'a, ElementData>),
    Gone(&'static ElementData),
}

impl ElemNameRef<'_> {
    fn data(&self) -> &ElementData {
        match self {
            ElemNameRef::Live(r) => r,
            ElemNameRef::Gone(d) => d,
        }
    }
}

impl ElemName for ElemNameRef<'_> {
    fn ns(&self) -> &Namespace {
        &self.data().ns
    }
    fn local_name(&self) -> &LocalName {
        &self.data().local
    }
}

fn placeholder_element() -> &'static ElementData {
    static P: OnceLock<ElementData> = OnceLock::new();
    P.get_or_init(|| ElementData { ns: ns!(html), local: local_name!("span"), attrs: Box::new([]) })
}

/// `TreeSink` 구현체. 문서를 소유하고 `finish`에서 돌려준다.
pub struct DomSink {
    doc: RefCell<Document>,
    error_count: Cell<usize>,
    errors: RefCell<Vec<String>>,
    /// 슬롯 번호로 찾는 파싱 중 깊이(요소 중첩 상한 검사용). 파싱이 끝나면 버린다.
    depths: RefCell<Vec<u32>>,
    max_depth_seen: Cell<u32>,
    /// 요소 하나의 속성 수 상한과, 넘었을 때 남기는 표시(태그가 끝난 뒤의 사후 확인: 입력 훑기가 놓친 경로용).
    max_attrs: Cell<usize>,
    attr_flood: Cell<bool>,
    /// 해제된 핸들을 파서가 물었다.
    stale: Cell<bool>,
    /// 문서 전체의 글자·주석·속성 바이트 상한(`ParseOptions::max_native_bytes`). 싱크가 노드를 만들 때마다 직접 지킨다:
    /// 입력 끝(EOF)에서 토크나이저가 한꺼번에 내놓는 주석·글자도 사후 검사에 기대지 않고 여기서 거절된다.
    byte_budget: Cell<usize>,
    /// 예산 때문에 내용을 담지 못한 적이 있다(파서가 끝난 뒤에도 사유를 알 수 있도록 구동기와 공유한다).
    over_budget: Rc<Cell<bool>>,
    /// `<template shadowrootmode>`를 shadow root로 만들어도 되는가(문서 파싱은 켜고 `innerHTML`의 조각 파싱은 끈다: HTML 13.2.6.4.4).
    declarative: Cell<bool>,
    /// 선언적 shadow root가 된 template 요소 -> 그 shadow root. 파서는 template의 "내용"을 여기서 찾아 자식을 넣는다.
    shadow_templates: RefCell<HashMap<NodeKey, NodeKey>>,
    /// 파서가 만든 HTML `link` 요소(만든 순서). 문서 로더가 스타일시트를 가져오려고 `HtmlParser::take_links`로 거둔다.
    links: RefCell<Vec<NodeKey>>,
}

impl DomSink {
    pub fn new() -> DomSink {
        DomSink::with_document(Document::new())
    }

    /// 이미 있는 문서 위에서 파싱한다(조각 파싱이 같은 arena에 노드를 만든다).
    pub fn with_document(doc: Document) -> DomSink {
        DomSink {
            doc: RefCell::new(doc),
            error_count: Cell::new(0),
            errors: RefCell::new(Vec::new()),
            depths: RefCell::new(Vec::new()),
            max_depth_seen: Cell::new(0),
            max_attrs: Cell::new(usize::MAX),
            attr_flood: Cell::new(false),
            stale: Cell::new(false),
            byte_budget: Cell::new(usize::MAX),
            over_budget: Rc::new(Cell::new(false)),
            declarative: Cell::new(true),
            shadow_templates: RefCell::new(HashMap::new()),
            links: RefCell::new(Vec::new()),
        }
    }

    /// 바이트 `add`를 더 담아도 예산 안인가. 아니면 표시를 남기고 false(호출한 쪽이 내용을 버린다).
    fn admit(&self, add: usize) -> bool {
        if self.doc.borrow().native_bytes().saturating_add(add) <= self.byte_budget.get() {
            return true;
        }
        self.over_budget.set(true);
        false
    }

    fn set_depth(&self, slot: usize, d: u32) {
        let mut v = self.depths.borrow_mut();
        if v.len() <= slot {
            let n = (slot + 1).max(v.len() * 2);
            v.resize(n, 0);
        }
        v[slot] = d;
        if d > self.max_depth_seen.get() {
            self.max_depth_seen.set(d);
        }
    }

    fn depth_of(&self, slot: usize) -> u32 {
        self.depths.borrow().get(slot).copied().unwrap_or(0)
    }

    /// `child`가 `parent` 아래(또는 `parent`가 `sibling`과 같은 깊이)에 놓였음을 기록한다.
    fn note_depth(&self, anchor: NodeKey, child: NodeKey, same_level: bool) {
        let a = self.depth_of(anchor.slot() as usize);
        self.set_depth(child.slot() as usize, if same_level { a } else { a + 1 });
    }

    fn note_attr_count(&self, n: usize) {
        if n > self.max_attrs.get() {
            self.attr_flood.set(true);
        }
    }
}

impl Default for DomSink {
    fn default() -> Self {
        Self::new()
    }
}

fn convert_attrs(attrs: Vec<Attribute>) -> Vec<Attr> {
    attrs.into_iter().map(|a| Attr { ns: a.name.ns, name: a.name.local, value: a.value.as_ref().into() }).collect()
}

impl TreeSink for DomSink {
    type Handle = NodeKey;
    type Output = Document;
    type ElemName<'a> = ElemNameRef<'a>;

    fn finish(self) -> Document {
        let mut d = self.doc.into_inner();
        d.set_pinned(Vec::new());
        d.shrink();
        d
    }

    fn parse_error(&self, msg: Cow<'static, str>) {
        self.error_count.set(self.error_count.get() + 1);
        let mut e = self.errors.borrow_mut();
        if e.len() < MAX_KEPT_ERRORS {
            e.push(msg.into_owned());
        }
    }

    fn get_document(&self) -> NodeKey {
        self.doc.borrow().root()
    }

    fn elem_name<'a>(&'a self, target: &'a NodeKey) -> ElemNameRef<'a> {
        let d = self.doc.borrow();
        if d.element(*target).is_some() {
            ElemNameRef::Live(Ref::map(d, |d| d.element(*target).expect("checked live element")))
        } else {
            self.stale.set(true);
            ElemNameRef::Gone(placeholder_element())
        }
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> NodeKey {
        self.note_attr_count(attrs.len());
        // 속성이 예산을 넘기면 속성 없이 만든다(넘었다는 표시가 남아 파서가 곧 끊긴다)
        let attrs = if self.admit(attrs.iter().map(|a| a.name.local.len() + a.value.len()).sum()) { attrs } else { Vec::new() };
        let mut d = self.doc.borrow_mut();
        let is_script = name.local == local_name!("script") && (name.ns == ns!(html) || name.ns == ns!(svg));
        let is_link = name.local == local_name!("link") && name.ns == ns!(html);
        let k = d.create_element(name.ns, name.local, convert_attrs(attrs));
        if is_script {
            d.set_mark(k, mark::PARSER_INSERTED);
        }
        if is_link {
            self.links.borrow_mut().push(k);
        }
        if flags.mathml_annotation_xml_integration_point {
            d.set_mark(k, mark::MATHML_INTEGRATION);
        }
        k
    }

    fn create_comment(&self, text: StrTendril) -> NodeKey {
        // 예산을 넘기는 주석은 빈 주석으로 만든다(트리 모양은 유지하고 내용만 버린다)
        let text: &str = if self.admit(text.len()) { &text } else { "" };
        self.doc.borrow_mut().create_comment(text)
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> NodeKey {
        // HTML 문서에서는 처리 명령이 주석으로 취급된다(WHATWG HTML 13.2.5.x bogus comment).
        let text = format!("?{target} {data}");
        let text: &str = if self.admit(text.len()) { &text } else { "" };
        self.doc.borrow_mut().create_comment(text)
    }

    fn append(&self, parent: &NodeKey, child: NodeOrText<NodeKey>) {
        if let NodeOrText::AppendText(t) = &child {
            if !self.admit(t.len()) {
                return;
            }
        }
        let mut d = self.doc.borrow_mut();
        match child {
            NodeOrText::AppendNode(n) => {
                d.raw_append(*parent, n);
                self.note_depth(*parent, n, false);
            }
            NodeOrText::AppendText(t) => d.raw_append_text(*parent, &t),
        }
    }

    fn append_based_on_parent_node(&self, element: &NodeKey, prev_element: &NodeKey, child: NodeOrText<NodeKey>) {
        let has_parent = self.doc.borrow().parent(*element).is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(&self, name: StrTendril, _public_id: StrTendril, _system_id: StrTendril) {
        let name: &str = if self.admit(name.len()) { &name } else { "" };
        let mut d = self.doc.borrow_mut();
        let dt = d.create_doctype(name);
        let root = d.root();
        d.raw_append(root, dt);
    }

    fn mark_script_already_started(&self, node: &NodeKey) {
        self.doc.borrow_mut().set_mark(*node, mark::SCRIPT_STARTED);
    }

    fn get_template_contents(&self, target: &NodeKey) -> NodeKey {
        // 선언적 shadow root가 된 template의 내용은 template 자신의 조각이 아니라 host의 shadow root다(HTML: "set template's template contents to shadow")
        if let Some(&sr) = self.shadow_templates.borrow().get(target) {
            return sr;
        }
        let found = self.doc.borrow().template_contents(*target);
        let c = match found {
            Some(c) => c,
            None => {
                // 해제된 핸들: 패닉하지 않고 버려질 조각을 내주며 표시를 남긴다
                self.stale.set(true);
                self.doc.borrow_mut().create_fragment()
            }
        };
        // 내용 조각은 template 요소와 같은 깊이다: 그 안의 자식은 한 단계 더 깊다(중첩 template도 `max_depth`에 잡힌다)
        self.set_depth(c.slot() as usize, self.depth_of(target.slot() as usize));
        c
    }

    fn same_node(&self, x: &NodeKey, y: &NodeKey) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.doc.borrow_mut().set_quirks_mode(mode);
    }

    fn append_before_sibling(&self, sibling: &NodeKey, new_node: NodeOrText<NodeKey>) {
        if let NodeOrText::AppendText(t) = &new_node {
            if !self.admit(t.len()) {
                return;
            }
        }
        let mut d = self.doc.borrow_mut();
        match new_node {
            NodeOrText::AppendNode(n) => {
                d.raw_insert_before(*sibling, n);
                self.note_depth(*sibling, n, true);
            }
            NodeOrText::AppendText(t) => d.raw_insert_text_before(*sibling, &t),
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeKey, attrs: Vec<Attribute>) {
        let mut d = self.doc.borrow_mut();
        d.raw_add_attrs_if_missing(*target, convert_attrs(attrs));
        let n = d.element(*target).map_or(0, |e| e.attrs.len());
        drop(d);
        self.note_attr_count(n);
    }

    fn remove_from_parent(&self, target: &NodeKey) {
        self.doc.borrow_mut().raw_detach(*target);
    }

    fn reparent_children(&self, node: &NodeKey, new_parent: &NodeKey) {
        self.doc.borrow_mut().raw_reparent_children(*node, *new_parent);
    }

    fn is_mathml_annotation_xml_integration_point(&self, handle: &NodeKey) -> bool {
        self.doc.borrow().mark_bits(*handle) & mark::MATHML_INTEGRATION != 0
    }

    fn allow_declarative_shadow_roots(&self, _intended_parent: &NodeKey) -> bool {
        self.declarative.get()
    }

    /// HTML 13.2.6.4.4 template 시작 태그의 선언적 shadow root: 모드가 있는 template을 host의 shadow root로 만든다.
    /// host가 shadow root를 달 수 없거나 이미 가졌으면 실패하고, 파서는 template을 일반 template으로 되돌린다.
    fn attach_declarative_shadow(&self, host: &NodeKey, template: &NodeKey, attrs: &[Attribute]) -> bool {
        let flag = |name: &str| attrs.iter().any(|a| a.name.ns == ns!() && &*a.name.local == name);
        let mode = match attrs.iter().find(|a| a.name.ns == ns!() && &*a.name.local == "shadowrootmode").map(|a| a.value.as_ref()) {
            Some("open") => ShadowMode::Open,
            Some("closed") => ShadowMode::Closed,
            _ => return false,
        };
        let info = ShadowInfo {
            mode,
            slot_assignment: SlotAssignment::Named,
            delegates_focus: flag("shadowrootdelegatesfocus"),
            clonable: flag("shadowrootclonable"),
            serializable: flag("shadowrootserializable"),
            declarative: true,
        };
        let sr = match self.doc.borrow_mut().attach_shadow(*host, info) {
            Ok(sr) => sr,
            Err(_) => return false,
        };
        // shadow root 안의 자식은 host와 같은 깊이 바로 아래에 놓인다
        self.set_depth(sr.slot() as usize, self.depth_of(host.slot() as usize));
        self.shadow_templates.borrow_mut().insert(*template, sr);
        true
    }
}

/// 구동기가 파서를 멈추고 알리는 사유.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseStep {
    /// 지금까지 넣은 입력을 모두 소비했다. 입력을 더 넣거나 `finish`를 부른다.
    NeedInput,
    /// `</script>`까지 읽고 멈췄다. 호출자가 스크립트를 실행한 뒤 `run`을 다시 부르면 이어 간다.
    /// 그 사이 `write`로 넣은 글자는 이 스크립트 끝 바로 뒤(삽입 지점)에서 파싱된다.
    /// `write`로 넣은 글자 안에서 만난 스크립트도 이렇게 보고된다(바깥 스크립트가 돌아온 뒤 첫 `run`이 알린다).
    Script(NodeKey),
    /// 한도를 넘어 더 읽지 않기로 했다. 지금까지 만든 부분은 `finish`로 얻을 수 있고 사유가 `stopped`에 남는다.
    Stopped(StopReason),
}

/// 파싱을 중단한 사유. 호출자는 이를 성공한 빈 문서로 숨기지 말고 오류나 부분 결과로 다뤄야 한다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// 요소 중첩이 `max_depth`를 넘었다(template 내용 안의 중첩 포함).
    TooDeep,
    /// 만든 노드 수가 `max_nodes`를 넘었다.
    TooManyNodes,
    /// 요소 하나의 속성이 `max_attributes_per_element`개를 넘었다.
    TooManyAttributes,
    /// 태그 하나 안의 속성 바이트(이름·값)의 합이 `max_attribute_bytes`를 넘었다.
    AttributeBytes,
    /// 파서가 이미 해제된 노드를 쥐고 있다(호출자가 파서 핸들이 가리키는 노드를 지웠다). 패닉하지 않고 여기서 끊는다.
    StaleNode,
    /// 문서가 쥔 글자·주석·속성 바이트의 합(`Document::native_bytes`)이 `max_native_bytes`를 넘었다.
    TooMuchData,
}

#[derive(Clone, Debug)]
pub struct ParseOptions {
    /// 스크립팅을 켠 문서로 파싱한다(`<noscript>` 안이 글자 노드 하나가 된다). 기본값 true.
    pub scripting: bool,
    /// 요소 중첩 상한. html5ever는 열린 요소마다 시작 태그 처리에서 열린 요소 스택을 훑으므로 깊이에 대해 비용이 제곱으로 는다
    /// (실측: 40,000겹에 1.8초, 200,000겹은 약 45초). 브라우저도 깊이를 512로 끊는다(Chromium). 기본값 1,024.
    pub max_depth: usize,
    /// 노드 수 상한. 기본값 2,000,000(슬롯 64바이트이므로 arena만 약 128 MB).
    pub max_nodes: usize,
    /// 요소 하나가 가질 수 있는 속성 수. 토크나이저가 한도 너머의 속성을 버리고 파서는 `TooManyAttributes`로 멈춘다
    /// (복사하지 않은 html5ever는 속성마다 앞선 속성 이름을 모두 비교해 160,000개에 25초가 걸렸다). 기본값 1,024.
    pub max_attributes_per_element: usize,
    /// 태그 하나가 가질 수 있는 속성 바이트(이름·값)의 합. 넘으면 `AttributeBytes`로 멈춘다. 기본값 64 MiB.
    pub max_attribute_bytes: usize,
    /// 문서 전체가 쥘 수 있는 글자·주석·속성 바이트의 합(`Document::native_bytes`, 이미 있던 몫 포함). 넘으면 `TooMuchData`로 멈춘다.
    /// 기본값은 제한 없음(`usize::MAX`): 세션은 자기 한도를 넣어 쓴다.
    pub max_native_bytes: usize,
    /// `<template shadowrootmode>`를 선언적 shadow root로 만든다(HTML 13.2.6.4.4). 문서 파싱의 기본값은 켬이고,
    /// `innerHTML`·`insertAdjacentHTML` 같은 조각 파싱은 끈다(`setHTMLUnsafe`만 켠다).
    pub declarative_shadow: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        ParseOptions {
            scripting: true,
            max_depth: 1_024,
            max_nodes: 2_000_000,
            max_attributes_per_element: 1_024,
            max_attribute_bytes: 64 * 1024 * 1024,
            max_native_bytes: usize::MAX,
            declarative_shadow: true,
        }
    }
}

fn opts(o: &ParseOptions) -> ParseOpts {
    ParseOpts {
        // 속성 한도는 토크나이저가 직접 지킨다(vendor/html5ever/TABRIPPLE-PATCH.md): 입력을 미리 훑어 태그를 흉내 내지 않는다.
        tokenizer: TokenizerOpts { max_attrs_per_tag: o.max_attributes_per_element, max_attr_bytes_per_tag: o.max_attribute_bytes, ..Default::default() },
        tree_builder: TreeBuilderOpts { scripting_enabled: o.scripting, ..Default::default() },
    }
}

/// 한도 검사 사이에 파서에 먹이는 입력의 크기(바이트). 작을수록 한도를 빨리 알아채지만 호출이 늘어난다.
const FEED_CHUNK: usize = 4 * 1024;

/// 스크립트에서 멈췄다 이어 가는 파서. 입력은 `push`로 넣는다(여러 번 나눠 넣을 수 있다).
pub struct HtmlParser {
    parser: Parser<DomSink>,
    /// 아직 파서에 먹이지 않은 입력(`reserve[reserve_pos..]`).
    reserve: String,
    reserve_pos: usize,
    max_depth: usize,
    max_nodes: usize,
    max_native_bytes: usize,
    /// 싱크가 예산 때문에 내용을 버렸는지(`DomSink::over_budget`와 공유).
    over_budget: Rc<Cell<bool>>,
    stopped: Option<StopReason>,
    /// `write` 안에서 만난 중첩 스크립트 때문에 바깥으로 밀려난 입력 영역들(안쪽이 뒤). 현재 큐가 다 비면 뒤에서부터 꺼낸다.
    held: Vec<BufferQueue>,
    /// `write`가 먹이다 만난 스크립트. 바깥 스크립트가 끝난 뒤 첫 `run`이 알린다.
    nested: Option<NodeKey>,
    /// HTML의 "pending parsing-blocking script"가 있는가(`set_blocked`). 켜져 있는 동안 `write`는 입력에 글자를 쌓기만 하고 파싱하지 않는다.
    blocked: bool,
    /// 마지막으로 알린 스크립트(호출자가 아직 쥐고 있을 수 있으므로 파서 루트에 함께 둔다).
    last_script: Option<NodeKey>,
}

impl HtmlParser {
    pub fn new(options: &ParseOptions) -> HtmlParser {
        HtmlParser::from_parser(parse_document(DomSink::new(), opts(options)), options)
    }

    /// 이미 가진 입력 문자열을 복사하지 않고 넘겨받는다(첫 입력일 때). 이미 쌓인 입력이 있으면 뒤에 붙인다.
    pub fn push_string(&mut self, chunk: String) {
        if self.reserve_pos >= self.reserve.len() {
            self.reserve = chunk;
            self.reserve_pos = 0;
        } else {
            self.reserve.push_str(&chunk);
        }
    }

    fn from_parser(parser: Parser<DomSink>, options: &ParseOptions) -> HtmlParser {
        parser.tokenizer.sink.sink.max_attrs.set(options.max_attributes_per_element);
        parser.tokenizer.sink.sink.byte_budget.set(options.max_native_bytes);
        parser.tokenizer.sink.sink.declarative.set(options.declarative_shadow);
        HtmlParser {
            over_budget: parser.tokenizer.sink.sink.over_budget.clone(),
            parser,
            reserve: String::new(),
            reserve_pos: 0,
            max_depth: options.max_depth,
            max_nodes: options.max_nodes,
            max_native_bytes: options.max_native_bytes,
            stopped: None,
            held: Vec::new(),
            nested: None,
            blocked: false,
            last_script: None,
        }
    }

    /// 파서를 막는 외부 스크립트가 가져오는 중(pending parsing-blocking script)인지 알린다. HTML의 "document.write() steps"는 그동안
    /// 쓴 글자를 입력 스트림의 삽입 지점에 넣기만 하고 파싱하지 않게 한다(뒤늦은 `write`가 그 스크립트를 앞질러 실행·삽입되면 안 된다).
    /// 스크립트가 끝나거나 실패해 파서를 다시 밀기 전에 끈다.
    pub fn set_blocked(&mut self, blocked: bool) {
        self.blocked = blocked;
    }

    /// 입력 끝에 글자를 더한다(소비는 `run`이 한다).
    pub fn push(&mut self, chunk: &str) {
        if self.reserve_pos > 0 && self.reserve_pos == self.reserve.len() {
            self.reserve.clear();
            self.reserve_pos = 0;
        }
        self.reserve.push_str(chunk);
    }

    /// 파서 큐가 비었을 때 다음 입력을 큐에 옮긴다: 중첩 스크립트가 밀어 둔 영역이 먼저고, 그다음 아직 먹이지 않은 원 입력이다.
    fn refill(&mut self) -> bool {
        while let Some(q) = self.held.pop() {
            if !q.is_empty() {
                self.parser.input_buffer = q;
                return true;
            }
        }
        self.feed_more()
    }

    /// 쌓아 둔 입력에서 한 덩어리를 파서의 입력 큐에 옮긴다. 옮길 것이 없으면 false.
    fn feed_more(&mut self) -> bool {
        if self.reserve_pos >= self.reserve.len() {
            return false;
        }
        let mut end = FEED_CHUNK.min(self.reserve.len() - self.reserve_pos);
        while !self.reserve.is_char_boundary(self.reserve_pos + end) {
            end += 1;
        }
        let text = &self.reserve[self.reserve_pos..self.reserve_pos + end];
        self.parser.input_buffer.push_back(StrTendril::from_slice(text));
        self.reserve_pos += end;
        true
    }

    fn limit_hit(&self) -> Option<StopReason> {
        match self.parser.tokenizer.attr_limit() {
            Some(AttrLimit::Count) => return Some(StopReason::TooManyAttributes),
            Some(AttrLimit::Bytes) => return Some(StopReason::AttributeBytes),
            None => {}
        }
        let sink = &self.parser.tokenizer.sink.sink;
        if sink.stale.get() {
            return Some(StopReason::StaleNode);
        }
        if sink.max_depth_seen.get() as usize > self.max_depth {
            return Some(StopReason::TooDeep);
        }
        if sink.attr_flood.get() {
            return Some(StopReason::TooManyAttributes);
        }
        let doc = sink.doc.borrow();
        if doc.live_nodes() > self.max_nodes {
            return Some(StopReason::TooManyNodes);
        }
        if self.over_budget.get() || doc.native_bytes() > self.max_native_bytes {
            return Some(StopReason::TooMuchData);
        }
        None
    }

    /// 한도로 끊는다: 아직 먹이지 않은 입력과 밀어 둔 영역을 모두 버린다. 만든 부분은 `finish`로 얻는다.
    fn halt(&mut self, reason: StopReason) {
        self.stopped = Some(reason);
        self.reserve_pos = self.reserve.len();
        self.held.clear();
        self.nested = None;
        self.parser.input_buffer = BufferQueue::default();
    }

    /// 파서가 쥔 핸들을 문서에 적어 `sweep`이 지우지 못하게 한다. 호출자에게 제어를 돌려주기 직전에 부른다.
    fn sync_pins(&self) {
        let roots = self.roots();
        self.document_mut().set_pinned(roots);
    }

    /// 파서가 내부 상태에 쥐고 있는 모든 노드 핸들(문서, 열린 요소 스택, 서식 요소 목록, head·form 포인터, 조각 파싱의 맥락 요소,
    /// 마지막으로 알린 스크립트). 파서가 살아 있는 동안 `Document::sweep`은 이것들을 알아서 루트로 삼으므로
    /// 호출자가 따로 넘길 필요는 없다. 다른 곳에서 회수 시점을 정한다면 이 목록을 루트에 더해야 한다.
    pub fn roots(&self) -> Vec<NodeKey> {
        struct Collect(RefCell<Vec<NodeKey>>);
        impl Tracer for Collect {
            type Handle = NodeKey;
            fn trace_handle(&self, node: &NodeKey) {
                self.0.borrow_mut().push(*node);
            }
        }
        let c = Collect(RefCell::new(Vec::new()));
        self.parser.tokenizer.sink.trace_handles(&c);
        let mut v = c.0.into_inner();
        v.extend(self.last_script);
        v.extend(self.nested);
        v
    }

    /// 파서의 루트를 함께 쓰는 `Document::sweep`. 스크립트 실행 중(`run`이 `Script`를 돌려준 뒤)에 안전하게 부를 수 있다.
    pub fn sweep(&mut self, extra_roots: &[NodeKey]) -> crate::dom::SweepStats {
        self.sync_pins();
        self.document_mut().sweep(extra_roots)
    }

    /// 지난번 이후 파서가 만든 HTML `link` 요소들(만든 순서). 아직 문서에 붙지 않았거나 template 내용 안에 있을 수 있으므로 쓰는 쪽이 확인한다.
    pub fn take_links(&mut self) -> Vec<NodeKey> {
        std::mem::take(&mut *self.parser.tokenizer.sink.sink.links.borrow_mut())
    }

    /// 멈출 사유가 생기거나 입력이 바닥날 때까지 파싱한다.
    pub fn run(&mut self) -> ParseStep {
        let step = self.run_inner();
        self.sync_pins();
        step
    }

    fn run_inner(&mut self) -> ParseStep {
        loop {
            if let Some(r) = self.stopped {
                return ParseStep::Stopped(r);
            }
            if let Some(n) = self.nested.take() {
                self.last_script = Some(n);
                return ParseStep::Script(n);
            }
            if self.parser.input_buffer.is_empty() && !self.refill() {
                return ParseStep::NeedInput;
            }
            let result = self.parser.tokenizer.feed(&self.parser.input_buffer);
            if let Some(r) = self.limit_hit() {
                self.halt(r);
                return ParseStep::Stopped(r);
            }
            match result {
                TokenizerResult::Done => continue,
                TokenizerResult::Script(n) => {
                    self.last_script = Some(n);
                    return ParseStep::Script(n);
                }
                // 입력은 이미 글자로 디코딩되어 있다. 문서 안의 인코딩 표지는 여기서 무시한다.
                TokenizerResult::EncodingIndicator(_) => continue,
            }
        }
    }

    /// document.write: 삽입 지점에 글자를 넣고 그 자리에서 곧바로 파싱한다(HTML의 "process the written input now").
    /// 같은 스크립트가 이어서 부른 `write`는 부른 순서대로 삽입 지점에 쌓인다.
    /// 쓴 글자 안에서 스크립트 끝 태그를 만나면 거기서 멈추고, 그 스크립트는 바깥 스크립트가 끝난 뒤 첫 `run`이 `Script`로 알린다.
    /// 한도(깊이·노드·속성)는 `run`과 같이 지킨다: 넘으면 파싱을 끊고 다음 `run`이 `Stopped`를 돌려준다.
    /// 호출자는 스크립트 실행 중에만(= `run`이 `Script`를 돌려준 뒤 다음 `run` 전에) 불러야 한다.
    pub fn write(&mut self, html: &str) {
        if html.is_empty() || self.stopped.is_some() {
            return;
        }
        if self.nested.is_some() || self.blocked {
            // 안쪽 스크립트가 아직 알려지지 않았거나 파서를 막는 스크립트를 기다리는 중이다:
            // 바깥 스크립트가 쓴 글자는 앞서 쓴 글자(큐에 남은 것) 바로 뒤, 원 입력 앞이다.
            // 먹이지 않고 쌓기만 하므로 한도는 이 입력이 파싱될 때(다음 `run`) 확인한다.
            self.parser.input_buffer.push_back(StrTendril::from_slice(html));
            self.sync_pins();
            return;
        }
        // 삽입 지점 뒤의 입력(큐에 남은 것)은 치워 두고 쓴 글자만 먹인다
        let stash = std::mem::take(&mut self.parser.input_buffer);
        let mut rest = html;
        while !rest.is_empty() {
            let end = chunk_end(rest);
            self.parser.input_buffer.push_back(StrTendril::from_slice(&rest[..end]));
            rest = &rest[end..];
            let result = self.parser.tokenizer.feed(&self.parser.input_buffer);
            if let Some(r) = self.limit_hit() {
                self.halt(r);
                self.sync_pins();
                return;
            }
            if let TokenizerResult::Script(n) = result {
                // 쓴 글자의 나머지(큐에 남은 것 + 아직 먹이지 않은 것)가 새 삽입 영역이 되고, 치워 둔 입력은 그 바깥으로 밀린다
                if !rest.is_empty() {
                    self.parser.input_buffer.push_back(StrTendril::from_slice(rest));
                }
                self.held.push(stash);
                self.nested = Some(n);
                self.sync_pins();
                return;
            }
        }
        self.parser.input_buffer = stash;
        self.sync_pins();
    }

    /// `write`가 쓴 글자 안에서 만난 스크립트가 아직 알려지지 않았는가(`write_resume`이 알려 준다).
    pub fn has_pending_written_script(&self) -> bool {
        self.nested.is_some()
    }

    /// document.write 안에서 만난 스크립트를 호출자가 실행한 뒤, 쓴 글자의 나머지를 이어 파싱한다(HTML "script nesting level"이 1 이상인 파서의 재진입).
    /// 처음 부르면 `write`가 멈춘 스크립트를 `Script`로 알린다. 그 뒤 부를 때마다 쓴 글자 안에서 다음 스크립트 끝 태그까지 파싱한다.
    /// 쓴 글자를 다 소비하면 밀려나 있던 바깥 입력을 되돌려 놓고 `NeedInput`을 돌려준다(원 문서의 나머지는 읽지 않는다: 그것은 `run`의 몫이다).
    /// 호출자가 스크립트를 파서 차단 때문에 기다려야 하면 이 함수를 더 부르지 않고 멈추면 된다: 남은 글자는 다음 `run`이 이어서 파싱한다.
    pub fn write_resume(&mut self) -> ParseStep {
        let step = self.write_resume_inner();
        self.sync_pins();
        step
    }

    fn write_resume_inner(&mut self) -> ParseStep {
        loop {
            if let Some(r) = self.stopped {
                return ParseStep::Stopped(r);
            }
            if let Some(n) = self.nested.take() {
                self.last_script = Some(n);
                return ParseStep::Script(n);
            }
            if self.parser.input_buffer.is_empty() {
                if let Some(q) = self.held.pop() {
                    self.parser.input_buffer = q;
                }
                return ParseStep::NeedInput;
            }
            let result = self.parser.tokenizer.feed(&self.parser.input_buffer);
            if let Some(r) = self.limit_hit() {
                self.halt(r);
                return ParseStep::Stopped(r);
            }
            match result {
                TokenizerResult::Done | TokenizerResult::EncodingIndicator(_) => continue,
                TokenizerResult::Script(n) => {
                    self.last_script = Some(n);
                    return ParseStep::Script(n);
                }
            }
        }
    }

    /// 파싱 중인 문서를 읽는다. 파서 호출 밖에서는 빌림이 풀려 있다.
    pub fn document(&self) -> Ref<'_, Document> {
        self.parser.tokenizer.sink.sink.doc.borrow()
    }

    /// 파싱 중인 문서를 바꾼다(스크립트가 DOM을 바꾸는 경우).
    /// 파서가 쥔 노드는 `sweep`이 지우지 않는다(`roots`). 그 노드를 `Document::discard`로 지우려 해도 거절된다.
    pub fn document_mut(&self) -> RefMut<'_, Document> {
        self.parser.tokenizer.sink.sink.doc.borrow_mut()
    }

    pub fn error_count(&self) -> usize {
        self.parser.tokenizer.sink.sink.error_count.get()
    }

    /// 남은 입력을 모두 파싱하고 끝낸다. 멈춘 스크립트는 실행하지 않은 것으로 넘어간다.
    /// 한도(깊이·노드·속성)는 여기서도 덩어리마다 확인한다: 한도로 중단했다면 `stopped`에 사유가 있고 문서는 그때까지 만든 부분이다.
    pub fn finish(mut self) -> ParsedDocument {
        self.nested = None;
        while self.stopped.is_none() {
            if self.parser.input_buffer.is_empty() && !self.refill() {
                break;
            }
            let _ = self.parser.tokenizer.feed(&self.parser.input_buffer);
            if let Some(r) = self.limit_hit() {
                self.halt(r);
            }
        }
        let sink = &self.parser.tokenizer.sink.sink;
        let error_count = sink.error_count.get();
        let errors = sink.errors.borrow().clone();
        let max_depth = sink.max_depth_seen.get() as usize;
        let mut stopped = self.stopped;
        let over_budget = self.over_budget.clone();
        let (max_nodes, max_native_bytes) = (self.max_nodes, self.max_native_bytes);
        // 입력 끝에서 토크나이저가 내놓는 글자·주석은 `finish` 안에서 만들어진다. 싱크가 예산을 직접 지키므로 담기지 않고,
        // 여기서는 그 사유(와 노드 한도)를 결과에 싣는다.
        let document = self.parser.finish();
        if stopped.is_none() {
            if over_budget.get() || document.native_bytes() > max_native_bytes {
                stopped = Some(StopReason::TooMuchData);
            } else if document.live_nodes() > max_nodes {
                stopped = Some(StopReason::TooManyNodes);
            }
        }
        ParsedDocument { document, error_count, errors, stopped, max_depth }
    }
}

/// `s` 맨 앞에서 `FEED_CHUNK` 바이트 안팎으로 글자 경계에 맞춘 끝 위치.
fn chunk_end(s: &str) -> usize {
    let mut end = FEED_CHUNK.min(s.len());
    while !s.is_char_boundary(end) {
        end += 1;
    }
    end
}

/// 파싱 결과.
pub struct ParsedDocument {
    pub document: Document,
    pub error_count: usize,
    /// 처음 몇 개의 오류 메시지(진단용).
    pub errors: Vec<String>,
    /// 한도로 중단했으면 그 사유. 있으면 `document`는 앞부분만 담고 있다.
    pub stopped: Option<StopReason>,
    /// 파싱 중 본 가장 깊은 요소 중첩(루트 아래 단계 수).
    pub max_depth: usize,
}

/// 문자열 하나를 통째로 파싱한다. 스크립트에서 멈추지 않는다(실행하지 않는 읽기 경로).
pub fn parse_html(input: &str) -> ParsedDocument {
    parse_html_with(input, &ParseOptions::default())
}

pub fn parse_html_with(input: &str, options: &ParseOptions) -> ParsedDocument {
    let mut p = HtmlParser::new(options);
    p.push(input);
    while let ParseStep::Script(_) = p.run() {}
    p.finish()
}

/// 입력 문자열을 넘겨받아 복사 없이 파싱한다(디코딩 결과를 그대로 넘기는 읽기 경로).
pub fn parse_html_owned(input: String, options: &ParseOptions) -> ParsedDocument {
    let mut p = HtmlParser::new(options);
    p.push_string(input);
    while let ParseStep::Script(_) = p.run() {}
    p.finish()
}

/// 요소 `context_local`(HTML 이름 공간)을 맥락으로 조각을 파싱한다(innerHTML·template 의미).
/// 결과는 `doc`에 만들어지고, 반환하는 키는 결과 노드들을 자식으로 가진 분리 요소(WHATWG의 "root html element")다.
/// 호출자가 그 자식들을 원하는 곳으로 옮기고 이 요소는 버리면 된다(회수는 `sweep`).
/// 한도를 넘어 중단했으면 세 번째 값에 사유가 있고 결과는 앞부분만이다.
pub fn parse_fragment_into(doc: Document, context_local: &str, options: &ParseOptions, input: &str) -> (Document, NodeKey, Option<StopReason>) {
    parse_fragment_ns_into(doc, ns!(html), context_local, options, input)
}

/// `parse_fragment_into`에 맥락 요소의 이름 공간을 더한 것이다. SVG·MathML 요소가 맥락이면 그 이름 공간을 넘겨야
/// 파서가 외부 콘텐츠 규칙(대소문자 보정, 자체 닫힘 태그)으로 요소를 만든다.
pub fn parse_fragment_ns_into(doc: Document, context_ns: Namespace, context_local: &str, options: &ParseOptions, input: &str) -> (Document, NodeKey, Option<StopReason>) {
    parse_fragment_ctx_into(doc, context_ns, context_local, &[], options, input)
}

/// `parse_fragment_ns_into`에 맥락 요소의 속성(이름 공간 없는 속성의 이름·값 쌍)을 더한 것이다. 파서가 맥락 요소의 속성을 보는 경우는
/// `<annotation-xml encoding="text/html">`의 HTML 통합 지점 판정뿐이므로 호출자는 파싱에 영향을 주는 속성만 넘기면 된다.
pub fn parse_fragment_ctx_into(
    doc: Document,
    context_ns: Namespace,
    context_local: &str,
    context_attrs: &[(&str, &str)],
    options: &ParseOptions,
    input: &str,
) -> (Document, NodeKey, Option<StopReason>) {
    let sink = DomSink::with_document(doc);
    let ctx = QualName::new(None, context_ns, LocalName::from(context_local));
    let attrs: Vec<Attribute> = context_attrs
        .iter()
        .map(|(n, v)| Attribute { name: QualName::new(None, ns!(), LocalName::from(*n)), value: StrTendril::from_slice(v) })
        .collect();
    let mut p = HtmlParser::from_parser(parse_fragment(sink, opts(options), ctx, attrs, options.scripting), options);
    p.push(input);
    while let ParseStep::Script(_) = p.run() {}
    let parsed = p.finish();
    let (mut doc, stopped) = (parsed.document, parsed.stopped);
    // 조각 파싱 결과는 문서 루트의 마지막 자식인 html 요소 아래에 있다
    let html = doc.last_child(doc.root()).expect("fragment parse leaves a root element");
    doc.remove(html).expect("detach fragment root");
    (doc, html, stopped)
}
