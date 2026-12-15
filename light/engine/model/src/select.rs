//! 선택자: `selectors`·`cssparser` 크레이트에 arena 문서를 붙이는 어댑터.
//!
//! 근거: Selectors Level 4(파싱·매칭 규칙), WHATWG DOM 4.2.6 "scope-match a selectors string"(querySelector·matches·closest),
//! HTML Standard 4.16 "selectors"(`:checked`·`:disabled`·`:required` 등 요소 상태 의사 클래스의 정의), `selectors` 0.26 공개 문서.
//!
//! 지원하지 않는 의사 클래스·의사 요소, 문법 오류는 성공한 빈 결과가 아니라 `SelectorError`(DOM의 SyntaxError 대응)로 돌려준다.
//! `:hover`·`:focus` 같은 사용자 동작 상태와 `:visited`는 문법상 올바르고 읽기 문서에서는 상태가 없으므로 아무것도 고르지 않는다.
use crate::dom::{Document, NodeKey, NodeKind};
use cssparser::{CowRcStr, ParseError, Parser as CssParser, ParserInput, SourceLocation, ToCss};
use html5ever::{local_name, ns};
use markup5ever::interface::QuirksMode as DomQuirks;
use precomputed_hash::PrecomputedHash;
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BloomFilter;
use selectors::context::{MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, QuirksMode, SelectorCaches};
use selectors::matching::{matches_selector_list, ElementSelectorFlags};
use selectors::parser::{NonTSPseudoClass, ParseRelative, Parser, PseudoElement, SelectorImpl, SelectorList, SelectorParseErrorKind};
use selectors::{Element, OpaqueElement};
use std::borrow::Borrow;
use std::cell::Cell;
use std::fmt;

/// 선택자 안의 이름·속성값·식별자를 담는 문자열 값.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ident(String);

impl From<&str> for Ident {
    fn from(s: &str) -> Ident {
        Ident(s.to_owned())
    }
}

impl AsRef<str> for Ident {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for Ident {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl ToCss for Ident {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        cssparser::serialize_identifier(&self.0, dest)
    }
}

impl PrecomputedHash for Ident {
    /// FNV-1a. 선택자 최적화용 해시이며 암호학적 의미는 없다.
    fn precomputed_hash(&self) -> u32 {
        let mut h: u32 = 0x811c_9dc5;
        for b in self.0.bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        h
    }
}

/// 요소 상태를 읽는 의사 클래스.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pseudo {
    AnyLink,
    Visited,
    /// `:hover`·`:active`·`:focus`·`:focus-within`·`:focus-visible`·`:target`: 읽기 문서에는 상태가 없다.
    UserAction(&'static str),
    Checked,
    Disabled,
    Enabled,
    Required,
    Optional,
    ReadOnly,
    ReadWrite,
}

impl Pseudo {
    fn name(&self) -> &'static str {
        match self {
            Pseudo::AnyLink => "any-link",
            Pseudo::Visited => "visited",
            Pseudo::UserAction(n) => n,
            Pseudo::Checked => "checked",
            Pseudo::Disabled => "disabled",
            Pseudo::Enabled => "enabled",
            Pseudo::Required => "required",
            Pseudo::Optional => "optional",
            Pseudo::ReadOnly => "read-only",
            Pseudo::ReadWrite => "read-write",
        }
    }
}

impl ToCss for Pseudo {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        dest.write_str(":")?;
        dest.write_str(self.name())
    }
}

impl NonTSPseudoClass for Pseudo {
    type Impl = Sel;
    fn is_active_or_hover(&self) -> bool {
        matches!(self, Pseudo::UserAction("active" | "hover"))
    }
    fn is_user_action_state(&self) -> bool {
        matches!(self, Pseudo::UserAction(_))
    }
}

/// 의사 요소는 지원하지 않는다(값을 만들 수 없다).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoPseudoElement {}

impl ToCss for NoPseudoElement {
    fn to_css<W: fmt::Write>(&self, _dest: &mut W) -> fmt::Result {
        match *self {}
    }
}

impl PseudoElement for NoPseudoElement {
    type Impl = Sel;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sel;

impl SelectorImpl for Sel {
    type ExtraMatchingData<'a> = ();
    type AttrValue = Ident;
    type Identifier = Ident;
    type LocalName = Ident;
    type NamespaceUrl = Ident;
    type NamespacePrefix = Ident;
    type BorrowedNamespaceUrl = str;
    type BorrowedLocalName = str;
    type NonTSPseudoClass = Pseudo;
    type PseudoElement = NoPseudoElement;
}

struct SelParser;

impl<'i> Parser<'i> for SelParser {
    type Impl = Sel;
    type Error = SelectorParseErrorKind<'i>;

    fn parse_is_and_where(&self) -> bool {
        true
    }
    fn parse_has(&self) -> bool {
        true
    }
    fn parse_nth_child_of(&self) -> bool {
        true
    }
    /// `:host`·`:host(...)`는 문법상 올바르다. 질의는 shadow host를 맥락으로 세우지 않으므로 어떤 요소에도 일치하지 않는다
    /// (host는 자기 shadow root의 후손이 아니고, `matches`·`closest`가 보는 요소는 host의 스타일 맥락 밖이다).
    fn parse_host(&self) -> bool {
        true
    }

    fn parse_non_ts_pseudo_class(&self, location: SourceLocation, name: CowRcStr<'i>) -> Result<Pseudo, ParseError<'i, Self::Error>> {
        let p = match &*name.to_ascii_lowercase() {
            "link" | "any-link" => Pseudo::AnyLink,
            "visited" => Pseudo::Visited,
            "hover" => Pseudo::UserAction("hover"),
            "active" => Pseudo::UserAction("active"),
            "focus" => Pseudo::UserAction("focus"),
            "focus-within" => Pseudo::UserAction("focus-within"),
            "focus-visible" => Pseudo::UserAction("focus-visible"),
            "target" => Pseudo::UserAction("target"),
            "checked" => Pseudo::Checked,
            "disabled" => Pseudo::Disabled,
            "enabled" => Pseudo::Enabled,
            "required" => Pseudo::Required,
            "optional" => Pseudo::Optional,
            "read-only" => Pseudo::ReadOnly,
            "read-write" => Pseudo::ReadWrite,
            _ => return Err(location.new_custom_error(SelectorParseErrorKind::UnsupportedPseudoClassOrElement(name))),
        };
        Ok(p)
    }
}

/// 선택자 문법 오류·지원하지 않는 선택자(DOM의 SyntaxError).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectorError {
    pub message: String,
}

impl fmt::Display for SelectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "'{}' is not a valid selector", self.message)
    }
}

impl std::error::Error for SelectorError {}

/// 한 번 파싱해 두고 여러 번 쓰는 선택자 목록.
#[derive(Clone, Debug)]
pub struct Selector {
    list: SelectorList<Sel>,
    text: String,
}

impl Selector {
    pub fn parse(text: &str) -> Result<Selector, SelectorError> {
        let mut input = ParserInput::new(text);
        let mut parser = CssParser::new(&mut input);
        match SelectorList::parse(&SelParser, &mut parser, ParseRelative::No) {
            Ok(list) => Ok(Selector { list, text: text.to_owned() }),
            Err(_) => Err(SelectorError { message: text.to_owned() }),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// 선택자 일치 한 번에 쓸 수 있는 작업량. 요소를 한 칸 옮기거나 속성·클래스를 한 번 읽을 때마다 한 단위를 쓰고,
/// 다 쓰면 어댑터의 모든 탐색이 "없음"을 돌려주어 일치 알고리즘이 곧 끝난다. 호출한 쪽은 `exhausted`로 결과가 믿을 수 없음을 안다.
/// (`:has(~ .x)`처럼 형제를 끝까지 훑는 선택자가 수만 형제에서 제곱 시간이 드는 것을 막는다.)
struct Work {
    left: Cell<u64>,
    out: Cell<bool>,
}

impl Work {
    fn new(units: u64) -> Work {
        Work { left: Cell::new(units), out: Cell::new(false) }
    }

    /// `n`단위를 쓴다. 남은 작업량이 모자라면 false(이후 모든 호출도 false).
    fn charge(&self, n: u64) -> bool {
        if self.out.get() {
            return false;
        }
        let l = self.left.get();
        if l < n {
            self.left.set(0);
            self.out.set(true);
            false
        } else {
            self.left.set(l - n);
            true
        }
    }

    fn exhausted(&self) -> bool {
        self.out.get()
    }
}

/// 문서 크기에 비례하는 기본 작업량: 노드마다 64단위에 고정 1천만. 복잡한 선택자(`:nth-child(of …)` 중첩 등)로 모든 요소를 훑는
/// 정상 질의는 요소당 수십 단위이므로 이 안에 들고, 형제 수만 개를 요소마다 다시 훑는 질의는 넘는다.
pub fn default_work_limit(doc: &Document) -> u64 {
    10_000_000 + 64 * doc.live_nodes() as u64
}

/// 선택자 질의가 작업량 한도를 다 써서 끝내지 못했다(결과를 믿을 수 없다). DOM 호출자는 예외로 올려야 한다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkLimitExceeded;

impl fmt::Display for WorkLimitExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("selector query exceeded its work limit")
    }
}

impl std::error::Error for WorkLimitExceeded {}

/// 선택자 어댑터가 보는 요소 하나.
#[derive(Clone)]
struct El<'a> {
    doc: &'a Document,
    key: NodeKey,
    work: &'a Work,
}

impl fmt::Debug for El<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "El({:?})", self.key)
    }
}

impl<'a> El<'a> {
    fn new(doc: &'a Document, key: NodeKey, work: &'a Work) -> El<'a> {
        El { doc, key, work }
    }

    fn data(&self) -> &'a crate::dom::ElementData {
        self.doc.element(self.key).expect("El wraps elements only")
    }

    fn html(&self) -> bool {
        self.data().ns == ns!(html)
    }

    fn is(&self, name: &str) -> bool {
        self.html() && &*self.data().local == name
    }

    fn elem_sibling(&self, mut k: Option<NodeKey>, forward: bool) -> Option<El<'a>> {
        while let Some(n) = k {
            if !self.work.charge(1) {
                return None;
            }
            if self.doc.kind(n) == Some(NodeKind::Element) {
                return Some(El::new(self.doc, n, self.work));
            }
            k = if forward { self.doc.next_sibling(n) } else { self.doc.prev_sibling(n) };
        }
        None
    }

    fn input_type(&self) -> String {
        self.data().attr("type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_default()
    }

    /// disabled가 될 수 있는 폼 요소.
    fn is_form_control(&self) -> bool {
        self.html() && matches!(&*self.data().local, "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset")
    }

    /// HTML 4.16.3 `:disabled`: 자신의 disabled 속성, 비활성 fieldset의 후손(첫 legend 안은 제외), 비활성 optgroup 안의 option.
    fn is_disabled(&self) -> bool {
        if !self.is_form_control() {
            return false;
        }
        if self.data().attr("disabled").is_some() {
            return true;
        }
        if self.is("option") {
            if let Some(p) = self.doc.parent(self.key) {
                if self.doc.is_html(p, &local_name!("optgroup")) && self.doc.has_attr(p, "disabled") {
                    return true;
                }
            }
        }
        // 조상 fieldset 검사
        let mut child = self.key;
        let mut cur = self.doc.parent(self.key);
        while let Some(a) = cur {
            if !self.work.charge(1) {
                return false;
            }
            if self.doc.is_html(a, &local_name!("fieldset")) && self.doc.has_attr(a, "disabled") {
                let first_legend = self.doc.children(a).find(|&c| self.work.charge(1) && self.doc.is_html(c, &local_name!("legend")));
                if first_legend != Some(child) {
                    return true;
                }
            }
            child = a;
            cur = self.doc.parent(a);
        }
        false
    }

    fn is_text_entry(&self) -> bool {
        if self.is("textarea") {
            return true;
        }
        if !self.is("input") {
            return false;
        }
        matches!(self.input_type().as_str(), "" | "text" | "search" | "url" | "tel" | "email" | "password" | "date" | "month" | "week" | "time" | "datetime-local" | "number")
    }

    fn is_editable_host(&self) -> bool {
        // contenteditable이 있는 요소와 그 후손
        let mut cur = Some(self.key);
        while let Some(k) = cur {
            if !self.work.charge(1) {
                return false;
            }
            if let Some(v) = self.doc.attr(k, "contenteditable") {
                let v = v.trim().to_ascii_lowercase();
                return v.is_empty() || v == "true" || v == "plaintext-only";
            }
            cur = self.doc.parent(k);
        }
        false
    }
}

impl<'a> Element for El<'a> {
    type Impl = Sel;

    fn opaque(&self) -> OpaqueElement {
        OpaqueElement::new(self.doc.identity(self.key))
    }

    fn parent_element(&self) -> Option<Self> {
        if !self.work.charge(1) {
            return None;
        }
        let p = self.doc.parent(self.key)?;
        (self.doc.kind(p) == Some(NodeKind::Element)).then(|| El::new(self.doc, p, self.work))
    }

    fn parent_node_is_shadow_root(&self) -> bool {
        self.doc.parent(self.key).is_some_and(|p| self.doc.is_shadow_root(p))
    }

    /// 이 요소가 든 shadow tree의 host(shadow tree 안이 아니면 없음).
    fn containing_shadow_host(&self) -> Option<Self> {
        if !self.work.charge(1) {
            return None;
        }
        let root = self.doc.top_of(self.key)?;
        let host = self.doc.shadow_host(root)?;
        Some(El::new(self.doc, host, self.work))
    }

    fn is_pseudo_element(&self) -> bool {
        false
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.elem_sibling(self.doc.prev_sibling(self.key), false)
    }

    fn next_sibling_element(&self) -> Option<Self> {
        self.elem_sibling(self.doc.next_sibling(self.key), true)
    }

    fn first_element_child(&self) -> Option<Self> {
        self.elem_sibling(self.doc.first_child(self.key), true)
    }
    fn is_html_element_in_html_document(&self) -> bool {
        self.html()
    }

    fn has_local_name(&self, local_name: &str) -> bool {
        &*self.data().local == local_name
    }

    fn has_namespace(&self, ns: &str) -> bool {
        &*self.data().ns == ns
    }

    fn is_same_type(&self, other: &Self) -> bool {
        let (a, b) = (self.data(), other.data());
        a.ns == b.ns && a.local == b.local
    }

    fn attr_matches(&self, ns: &NamespaceConstraint<&Ident>, local_name: &Ident, operation: &AttrSelectorOperation<&Ident>) -> bool {
        if !self.work.charge(1 + self.data().attrs.len() as u64) {
            return false;
        }
        self.data().attrs.iter().any(|a| {
            let ns_ok = match ns {
                NamespaceConstraint::Any => true,
                NamespaceConstraint::Specific(n) => &*a.ns == n.as_ref(),
            };
            ns_ok && &*a.name == local_name.as_ref() && operation.eval_str(&a.value)
        })
    }

    fn match_non_ts_pseudo_class(&self, pc: &Pseudo, _context: &mut MatchingContext<Sel>) -> bool {
        if !self.work.charge(1) {
            return false;
        }
        match pc {
            Pseudo::AnyLink => self.is_link(),
            Pseudo::Visited | Pseudo::UserAction(_) => false,
            Pseudo::Checked => {
                let d = self.data();
                (self.is("input") && matches!(self.input_type().as_str(), "checkbox" | "radio") && d.attr("checked").is_some()) || (self.is("option") && d.attr("selected").is_some())
            }
            Pseudo::Disabled => self.is_disabled(),
            Pseudo::Enabled => self.is_form_control() && !self.is_disabled(),
            Pseudo::Required => (self.is("input") || self.is("select") || self.is("textarea")) && self.data().attr("required").is_some(),
            Pseudo::Optional => (self.is("input") || self.is("select") || self.is("textarea")) && self.data().attr("required").is_none(),
            Pseudo::ReadWrite => {
                (self.is_text_entry() && self.data().attr("readonly").is_none() && !self.is_disabled()) || (!self.is_text_entry() && self.is_editable_host())
            }
            Pseudo::ReadOnly => {
                let rw = (self.is_text_entry() && self.data().attr("readonly").is_none() && !self.is_disabled()) || (!self.is_text_entry() && self.is_editable_host());
                !rw
            }
        }
    }

    fn match_pseudo_element(&self, pe: &NoPseudoElement, _context: &mut MatchingContext<Sel>) -> bool {
        match *pe {}
    }

    fn apply_selector_flags(&self, _flags: ElementSelectorFlags) {}

    fn is_link(&self) -> bool {
        self.html() && matches!(&*self.data().local, "a" | "area" | "link") && self.data().attr("href").is_some()
    }

    fn is_html_slot_element(&self) -> bool {
        self.is("slot")
    }

    fn has_id(&self, id: &Ident, case_sensitivity: CaseSensitivity) -> bool {
        self.work.charge(1) && self.data().attr("id").is_some_and(|v| case_sensitivity.eq(v.as_bytes(), id.0.as_bytes()))
    }

    fn has_class(&self, name: &Ident, case_sensitivity: CaseSensitivity) -> bool {
        // class 값이 아주 길면 읽는 비용도 단위로 센다(256바이트에 한 단위)
        let len = self.data().attr("class").map_or(0, str::len) as u64;
        self.work.charge(1 + len / 256) && self.data().attr("class").is_some_and(|v| v.split_ascii_whitespace().any(|c| case_sensitivity.eq(c.as_bytes(), name.0.as_bytes())))
    }

    fn has_custom_state(&self, _name: &Ident) -> bool {
        false
    }

    fn imported_part(&self, _name: &Ident) -> Option<Ident> {
        None
    }

    fn is_part(&self, _name: &Ident) -> bool {
        false
    }

    fn is_empty(&self) -> bool {
        self.doc.children(self.key).all(|c| {
            if !self.work.charge(1) {
                return false;
            }
            match self.doc.kind(c) {
                Some(NodeKind::Element) => false,
                Some(NodeKind::Text) => self.doc.text(c).is_none_or(str::is_empty),
                _ => true,
            }
        })
    }

    fn is_root(&self) -> bool {
        self.work.charge(1) && self.doc.parent(self.key).is_some_and(|p| self.doc.kind(p) == Some(NodeKind::Document))
    }

    fn add_element_unique_hashes(&self, _filter: &mut BloomFilter) -> bool {
        false
    }
}

fn quirks(doc: &Document) -> QuirksMode {
    match doc.quirks_mode() {
        DomQuirks::Quirks => QuirksMode::Quirks,
        DomQuirks::LimitedQuirks => QuirksMode::LimitedQuirks,
        DomQuirks::NoQuirks => QuirksMode::NoQuirks,
    }
}

fn with_context<R>(doc: &Document, scope: Option<&El<'_>>, f: impl FnOnce(&mut MatchingContext<'_, Sel>) -> R) -> R {
    let mut caches = SelectorCaches::default();
    let mut ctx = MatchingContext::new(MatchingMode::Normal, None, &mut caches, quirks(doc), NeedsSelectorFlags::No, MatchingForInvalidation::No);
    ctx.scope_element = scope.map(|s| s.opaque());
    f(&mut ctx)
}

fn element_children_in_order(doc: &Document, scope: NodeKey) -> impl Iterator<Item = NodeKey> + '_ {
    doc.descendants(scope).filter(move |&k| doc.kind(k) == Some(NodeKind::Element))
}

// 아래 `try_*`가 작업량 한도를 지키는 본체다. 한도를 다 쓰면 `WorkLimitExceeded`를 돌려준다(DOM에서는 예외로 올린다).
// 한도 없는 이름(`query_selector` 등)은 이전 시그니처를 지키려고 남겼으며, 한도가 다 차면 "일치 없음"으로 조용히 끝낸다.
// 새 코드는 `try_*`를 쓴다.

/// `scope`의 자손 중 문서 순서로 처음 일치하는 요소(querySelector). `scope` 자신은 포함하지 않는다.
pub fn try_query_selector(doc: &Document, scope: NodeKey, sel: &Selector) -> Result<Option<NodeKey>, WorkLimitExceeded> {
    try_query_selector_with(doc, scope, sel, default_work_limit(doc))
}

/// `try_query_selector`에 작업량 한도를 직접 정한다.
pub fn try_query_selector_with(doc: &Document, scope: NodeKey, sel: &Selector, units: u64) -> Result<Option<NodeKey>, WorkLimitExceeded> {
    let work = Work::new(units);
    let scope_el = (doc.kind(scope) == Some(NodeKind::Element)).then(|| El::new(doc, scope, &work));
    let found = with_context(doc, scope_el.as_ref(), |ctx| {
        element_children_in_order(doc, scope).find(|&k| work.charge(1) && matches_selector_list(&sel.list, &El::new(doc, k, &work), ctx) && !work.exhausted())
    });
    if work.exhausted() {
        return Err(WorkLimitExceeded);
    }
    Ok(found)
}

/// 일치하는 모든 자손 요소를 문서 순서로(정적 결과, querySelectorAll).
pub fn try_query_selector_all(doc: &Document, scope: NodeKey, sel: &Selector) -> Result<Vec<NodeKey>, WorkLimitExceeded> {
    try_query_selector_all_with(doc, scope, sel, default_work_limit(doc))
}

/// `try_query_selector_all`에 작업량 한도를 직접 정한다.
pub fn try_query_selector_all_with(doc: &Document, scope: NodeKey, sel: &Selector, units: u64) -> Result<Vec<NodeKey>, WorkLimitExceeded> {
    let work = Work::new(units);
    let scope_el = (doc.kind(scope) == Some(NodeKind::Element)).then(|| El::new(doc, scope, &work));
    let mut out = Vec::new();
    with_context(doc, scope_el.as_ref(), |ctx| {
        for k in element_children_in_order(doc, scope) {
            if !work.charge(1) {
                break;
            }
            if matches_selector_list(&sel.list, &El::new(doc, k, &work), ctx) && !work.exhausted() {
                out.push(k);
            }
        }
    });
    if work.exhausted() {
        return Err(WorkLimitExceeded);
    }
    Ok(out)
}

/// `try_query_selector_all`이 shadow tree 안까지 들어간다(shadow-including 자손). 표준의 질의는 shadow 경계를 넘지 않으므로 DOM API가 아니라
/// custom element 후보 찾기(HTML "upgrade candidates": shadow-including 자손 중 정의에 맞는 요소)가 쓴다.
pub fn try_query_selector_all_deep(doc: &Document, scope: NodeKey, sel: &Selector) -> Result<Vec<NodeKey>, WorkLimitExceeded> {
    let work = Work::new(default_work_limit(doc));
    let scope_el = (doc.kind(scope) == Some(NodeKind::Element)).then(|| El::new(doc, scope, &work));
    let mut out = Vec::new();
    with_context(doc, scope_el.as_ref(), |ctx| {
        for k in doc.shadow_including_descendants(scope).filter(|&k| doc.kind(k) == Some(NodeKind::Element)) {
            if !work.charge(1) {
                break;
            }
            if matches_selector_list(&sel.list, &El::new(doc, k, &work), ctx) && !work.exhausted() {
                out.push(k);
            }
        }
    });
    if work.exhausted() {
        return Err(WorkLimitExceeded);
    }
    Ok(out)
}

/// `el`이 선택자에 일치하는가(matches). 요소가 아니면 false.
pub fn try_matches(doc: &Document, el: NodeKey, sel: &Selector) -> Result<bool, WorkLimitExceeded> {
    if doc.kind(el) != Some(NodeKind::Element) {
        return Ok(false);
    }
    let work = Work::new(default_work_limit(doc));
    let e = El::new(doc, el, &work);
    let m = with_context(doc, Some(&e), |ctx| matches_selector_list(&sel.list, &e, ctx));
    if work.exhausted() {
        return Err(WorkLimitExceeded);
    }
    Ok(m)
}

/// 자신을 포함한 조상 중 가장 가까운 일치 요소(closest).
pub fn try_closest(doc: &Document, el: NodeKey, sel: &Selector) -> Result<Option<NodeKey>, WorkLimitExceeded> {
    if doc.kind(el) != Some(NodeKind::Element) {
        return Ok(None);
    }
    let work = Work::new(default_work_limit(doc));
    let start = El::new(doc, el, &work);
    let found = with_context(doc, Some(&start), |ctx| {
        let mut cur = Some(el);
        while let Some(k) = cur {
            if !work.charge(1) {
                return None;
            }
            if doc.kind(k) == Some(NodeKind::Element) && matches_selector_list(&sel.list, &El::new(doc, k, &work), ctx) && !work.exhausted() {
                return Some(k);
            }
            cur = doc.parent(k);
        }
        None
    });
    if work.exhausted() {
        return Err(WorkLimitExceeded);
    }
    Ok(found)
}

/// 한도가 다 차면 None. 한도를 알아야 하면 `try_query_selector`.
pub fn query_selector(doc: &Document, scope: NodeKey, sel: &Selector) -> Option<NodeKey> {
    try_query_selector(doc, scope, sel).ok().flatten()
}

/// 한도가 다 차면 빈 목록. 한도를 알아야 하면 `try_query_selector_all`.
pub fn query_selector_all(doc: &Document, scope: NodeKey, sel: &Selector) -> Vec<NodeKey> {
    try_query_selector_all(doc, scope, sel).unwrap_or_default()
}

/// 한도가 다 차면 false. 한도를 알아야 하면 `try_matches`.
pub fn matches(doc: &Document, el: NodeKey, sel: &Selector) -> bool {
    try_matches(doc, el, sel).unwrap_or(false)
}

/// 한도가 다 차면 None. 한도를 알아야 하면 `try_closest`.
pub fn closest(doc: &Document, el: NodeKey, sel: &Selector) -> Option<NodeKey> {
    try_closest(doc, el, sel).ok().flatten()
}
