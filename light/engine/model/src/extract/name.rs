//! 접근 가능한 이름 계산.
//!
//! 근거: Accessible Name and Description Computation 1.2(<https://www.w3.org/TR/accname-1.2/>) 4.3.2의 단계
//! (2B aria-labelledby, 2C aria-label, 2D 고유 기능의 텍스트 대안, 2E 임베디드 컨트롤, 2F 내용에서 이름, 2I 툴팁)와
//! HTML-AAM의 요소별 대안(img alt, input value, label, fieldset legend, table caption, figure figcaption, svg title).
//!
//! 단순화: aria-labelledby는 이름을 구하는 요소에서 한 번만 따라간다(자손의 aria-labelledby·aria-describedby는 따르지 않는다).
//! 길이는 `cap`글자로 자르고 넘치면 `…`를 붙인다. 순회는 반복문이며 입력이 커도 `cap`글자에서 멈춘다.
//! 비밀번호 칸의 값은 어떤 경로로도 이름에 들어가지 않는다.
//!
//! 작업량: 이름은 `cap`글자면 충분하므로 긴 글은 앞쪽 `clip_bytes`만 읽고, 한 이름이 쓸 수 있는 항목 수(`PER_NAME_STEPS`)와
//! 한 추출 전체의 항목 수(`TOTAL_STEPS`)에 예산을 둔다. 예산이 다 차면 그 이름은 거기까지 모은 글자로 끝나고(전체가 다 차면 내용에서 얻는
//! 이름은 비게 된다) 속성만 읽는 대안(aria-label·alt 등)은 계속 쓴다. 같은 요소를 여러 곳이 aria-labelledby로 가리켜도 그 내용은 한 번만 계산한다.
use super::text::{boundary, Emitter, Sep};
use super::walk::{Ev, Walker};
use super::LiveForms;
use crate::dom::{Document, NodeKey};
use html5ever::{local_name, ns};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// 한 이름을 구하는 데 순회할 수 있는 항목 수.
const PER_NAME_STEPS: usize = 10_000;
/// 한 번의 추출(한 `Namer`)이 이름 계산에 쓸 수 있는 항목 수.
const TOTAL_STEPS: usize = 4_000_000;
/// 이름 하나에 모을 `for`가 같은 label의 수(그 이상은 `cap`글자가 이미 찼다).
const MAX_LABELS_PER_NAME: usize = 256;
/// 이름에 싣는 문자열을 읽는 바이트의 하한(`cap`의 8배와 이 값 중 큰 쪽).
const MIN_CLIP_BYTES: usize = 16 * 1024;

pub(crate) struct Namer<'a> {
    doc: &'a Document,
    cap: usize,
    clip_bytes: usize,
    /// 트리(문서 또는 shadow root) 꼭대기 -> 그 트리의 id 표. id 참조(aria-labelledby·label의 for)는 자기 트리 안에서만 풀린다(HTML·DOM "tree scope").
    ids: RefCell<HashMap<NodeKey, Rc<HashMap<&'a str, NodeKey>>>>,
    /// 트리 꼭대기 -> `for` 속성이 가리키는 id -> label 요소들.
    labels_for: RefCell<HashMap<NodeKey, Rc<HashMap<&'a str, Vec<NodeKey>>>>>,
    /// 남은 전체 예산과 지금 계산 중인 이름의 남은 예산.
    steps_total: Cell<usize>,
    steps_name: Cell<usize>,
    /// aria-labelledby가 가리킨 요소의 내용 글자(요소마다 한 번만 계산한다).
    referenced: RefCell<HashMap<NodeKey, String>>,
    /// 스크립트가 정한 폼 컨트롤 상태(없으면 속성만 본다). 이름 안에 들어간 컨트롤의 값(2E)이 이것을 따른다.
    live: Option<&'a LiveForms>,
}

fn truncate_name(mut s: String, cap: usize) -> String {
    if s.chars().count() > cap {
        let cut = s.char_indices().nth(cap).map_or(s.len(), |(i, _)| i);
        s.truncate(cut);
        let trimmed = s.trim_end().len();
        s.truncate(trimmed);
        s.push('…');
    }
    s
}

/// `s`의 앞 `n`바이트(글자 경계에 맞춘다).
fn clip(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut e = n;
    while !s.is_char_boundary(e) {
        e -= 1;
    }
    &s[..e]
}

impl<'a> Namer<'a> {
    pub(crate) fn new(doc: &'a Document, cap: usize) -> Namer<'a> {
        Namer {
            doc,
            cap,
            clip_bytes: (cap.saturating_mul(8)).max(MIN_CLIP_BYTES),
            ids: RefCell::new(HashMap::new()),
            labels_for: RefCell::new(HashMap::new()),
            steps_total: Cell::new(TOTAL_STEPS),
            steps_name: Cell::new(PER_NAME_STEPS),
            referenced: RefCell::new(HashMap::new()),
            live: None,
        }
    }

    /// 스크립트가 정한 폼 상태를 함께 보는 이름 계산기.
    pub(crate) fn with_live(doc: &'a Document, cap: usize, live: &'a LiveForms) -> Namer<'a> {
        Namer { live: Some(live), ..Namer::new(doc, cap) }
    }

    /// input·textarea의 지금 값: 스크립트가 정했으면 그 값, 아니면 None(속성·내용이 기본값이다).
    pub(crate) fn live_value(&self, key: NodeKey) -> Option<&'a str> {
        self.live.and_then(|l| l.values.get(&key)).map(String::as_str)
    }

    /// input의 지금 checkedness: 스크립트가 정했으면 그 값, 아니면 `checked` 속성.
    pub(crate) fn is_checked(&self, key: NodeKey) -> bool {
        match self.live.and_then(|l| l.checked.get(&key)) {
            Some(&v) => v,
            None => self.doc.has_attr(key, "checked"),
        }
    }

    /// option의 지금 selectedness: 스크립트가 정한 select 안이면 계산해 둔 값, 아니면 `selected` 속성.
    pub(crate) fn is_selected(&self, option: NodeKey) -> bool {
        match self.live.and_then(|l| l.option_selected(self.doc, option)) {
            Some(v) => v,
            None => self.doc.has_attr(option, "selected"),
        }
    }

    /// `n`항목을 쓴다. 한 이름의 예산이나 전체 예산이 모자라면 false(모자란 만큼 다 쓴 것으로 센다).
    fn charge(&self, n: usize) -> bool {
        let (t, p) = (self.steps_total.get(), self.steps_name.get());
        self.steps_total.set(t.saturating_sub(n));
        self.steps_name.set(p.saturating_sub(n));
        t >= n && p >= n
    }

    /// 이름을 계속 모을 수 있는가(예산이 남았는가).
    fn can_work(&self) -> bool {
        self.steps_total.get() > 0 && self.steps_name.get() > 0
    }

    /// 속성 값 하나를 이름 글자로: 앞쪽만 읽어 공백을 접고 `cap`글자로 자른다.
    fn short(&self, s: &str) -> String {
        let c = clip(s, self.clip_bytes);
        self.charge(1 + c.len() / 64);
        truncate_name(collapse(c), self.cap)
    }

    /// 글자를 출력기에 넣는다(앞쪽만 읽고 읽은 만큼 예산을 쓴다).
    fn emit(&self, em: &mut Emitter, s: &str) {
        let c = clip(s, self.clip_bytes);
        self.charge(1 + c.len() / 64);
        em.text(c);
    }

    /// 요소 아래 글자 노드를 문서 순서로 이어 붙인 것의 앞 `max_bytes`바이트까지(textContent의 앞부분). 읽은 노드만큼 예산을 쓴다.
    fn text_prefix(&self, key: NodeKey, max_bytes: usize) -> String {
        let mut out = String::new();
        for k in self.doc.descendants(key) {
            if !self.charge(1) {
                break;
            }
            if let Some(t) = self.doc.text(k) {
                out.push_str(clip(t, max_bytes - out.len()));
                if out.len() >= max_bytes {
                    break;
                }
            }
        }
        out
    }

    /// `el`이 든 트리의 꼭대기(문서 루트 또는 shadow root).
    fn tree_of(&self, el: NodeKey) -> NodeKey {
        self.doc.top_of(el).unwrap_or(el)
    }

    fn ids(&self, tree: NodeKey) -> Rc<HashMap<&'a str, NodeKey>> {
        if let Some(m) = self.ids.borrow().get(&tree) {
            return m.clone();
        }
        let mut m = HashMap::new();
        for k in self.doc.descendants(tree) {
            if let Some(id) = self.doc.attr(k, "id") {
                if !id.is_empty() {
                    m.entry(id).or_insert(k);
                }
            }
        }
        let m = Rc::new(m);
        self.ids.borrow_mut().insert(tree, m.clone());
        m
    }

    fn label_map(&self, tree: NodeKey) -> Rc<HashMap<&'a str, Vec<NodeKey>>> {
        if let Some(m) = self.labels_for.borrow().get(&tree) {
            return m.clone();
        }
        let mut m: HashMap<&str, Vec<NodeKey>> = HashMap::new();
        for k in self.doc.descendants(tree) {
            if self.doc.is_html(k, &local_name!("label")) {
                if let Some(f) = self.doc.attr(k, "for") {
                    m.entry(f).or_default().push(k);
                }
            }
        }
        let m = Rc::new(m);
        self.labels_for.borrow_mut().insert(tree, m.clone());
        m
    }

    fn new_emitter(&self) -> Emitter {
        Emitter::new(self.cap + 1, true, false)
    }

    fn done(&self, em: Emitter) -> String {
        let (s, _) = em.finish();
        truncate_name(s, self.cap)
    }

    /// 요소의 접근 가능한 이름. `from_content`: 이 역할이 내용에서 이름을 얻을 수 있는가.
    pub(crate) fn name(&self, el: NodeKey, from_content: bool) -> String {
        let Some(e) = self.doc.element(el) else { return String::new() };
        self.steps_name.set(PER_NAME_STEPS);
        // 2B aria-labelledby
        if let Some(refs) = e.attr("aria-labelledby") {
            let mut em = self.new_emitter();
            let mut any = false;
            let ids = self.ids(self.tree_of(el));
            for tok in clip(refs, self.clip_bytes).split_ascii_whitespace() {
                if !self.charge(1) {
                    break;
                }
                if let Some(&k) = ids.get(tok) {
                    if any {
                        em.sep(Sep::Space);
                    }
                    let before = em.total();
                    let text = self.referenced_text(k);
                    em.text(&text);
                    any |= em.total() > before;
                    if em.full() {
                        break;
                    }
                }
            }
            let s = self.done(em);
            if !s.is_empty() {
                return s;
            }
        }
        // 2C aria-label
        if let Some(l) = e.attr("aria-label") {
            let t = self.short(l);
            if !t.is_empty() {
                return t;
            }
        }
        // 2D 고유 기능의 텍스트 대안
        if let Some(s) = self.native_alternative(el) {
            return s;
        }
        // 2F 내용에서 이름
        if from_content {
            let mut em = self.new_emitter();
            self.content_into(&mut em, el, false, None);
            let s = self.done(em);
            if !s.is_empty() {
                return s;
            }
        }
        // 2I 툴팁
        if let Some(t) = e.attr("title") {
            return self.short(t);
        }
        String::new()
    }

    /// aria-labelledby가 직접 가리킨 요소의 내용 글자. 요소마다 한 번만 계산하고 다음부터는 저장한 값을 쓴다
    /// (같은 큰 요소를 가리키는 컨트롤이 수천 개여도 비용이 컨트롤 수에 곱해지지 않는다).
    /// 계산에는 호출한 이름의 예산과 별개의 예산을 쓴다(저장한 값이 호출한 쪽의 남은 예산에 좌우되지 않는다).
    fn referenced_text(&self, k: NodeKey) -> String {
        if let Some(s) = self.referenced.borrow().get(&k) {
            return s.clone();
        }
        let saved = self.steps_name.replace(PER_NAME_STEPS);
        // 한 글자 더 받는다: 끝이 공백인 채 `cap+1`글자에서 끊기면 호출한 쪽이 공백을 떼어 잘렸다는 사실을 잃기 때문이다
        let mut em = Emitter::new(self.cap + 2, true, false);
        self.content_into(&mut em, k, true, None);
        self.steps_name.set(saved);
        let (s, _) = em.finish();
        self.referenced.borrow_mut().insert(k, s.clone());
        s
    }

    /// HTML 요소가 가진 고유한 이름 출처. 결정이 났으면 Some(빈 문자열일 수도 있음).
    fn native_alternative(&self, el: NodeKey) -> Option<String> {
        let doc = self.doc;
        let e = doc.element(el)?;
        if e.ns == ns!(svg) {
            if &*e.local == "svg" {
                let t = doc.children(el).find(|&c| self.charge(1) && doc.element(c).is_some_and(|x| x.ns == ns!(svg) && &*x.local == "title"))?;
                let s = self.short(&self.text_prefix(t, self.clip_bytes));
                return (!s.is_empty()).then_some(s);
            }
            return None;
        }
        if e.ns != ns!(html) {
            return None;
        }
        match &*e.local {
            "img" | "area" => {
                // alt가 있으면 비어 있어도 결정이다(장식 이미지)
                let alt = e.attr("alt")?;
                Some(self.short(alt))
            }
            "input" => {
                let t = e.attr("type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_default();
                match t.as_str() {
                    "button" | "submit" | "reset" => {
                        let v = self.short(e.attr("value").unwrap_or(""));
                        if !v.is_empty() {
                            return Some(v);
                        }
                        match t.as_str() {
                            "submit" => Some("Submit".into()),
                            "reset" => Some("Reset".into()),
                            _ => self.labels_name(el),
                        }
                    }
                    "image" => {
                        let alt = self.short(e.attr("alt").unwrap_or(""));
                        if !alt.is_empty() {
                            return Some(alt);
                        }
                        let v = self.short(e.attr("value").unwrap_or(""));
                        Some(if v.is_empty() { "Submit".into() } else { v })
                    }
                    "hidden" => None,
                    _ => self.labels_name(el).or_else(|| self.title_or_placeholder(el)),
                }
            }
            "textarea" | "select" | "meter" | "progress" | "output" => self.labels_name(el).or_else(|| self.title_or_placeholder(el)),
            "button" => self.labels_name(el),
            "fieldset" => self.first_child_named(el, "legend"),
            "table" => self.first_child_named(el, "caption"),
            "figure" => self.first_child_named(el, "figcaption"),
            _ => None,
        }
    }

    fn title_or_placeholder(&self, el: NodeKey) -> Option<String> {
        let e = self.doc.element(el)?;
        let t = self.short(e.attr("title").unwrap_or(""));
        if !t.is_empty() {
            return Some(t);
        }
        let p = self.short(e.attr("placeholder").unwrap_or(""));
        (!p.is_empty()).then_some(p)
    }

    fn first_child_named(&self, el: NodeKey, tag: &str) -> Option<String> {
        let c = self.doc.children(el).find(|&c| self.charge(1) && self.doc.element(c).is_some_and(|x| x.ns == ns!(html) && &*x.local == tag))?;
        let mut em = self.new_emitter();
        self.content_into(&mut em, c, false, None);
        let s = self.done(em);
        (!s.is_empty()).then_some(s)
    }

    /// 이 컨트롤을 가리키는 label들의 내용(HTML 4.10.4: `for`로 지정된 것, 없으면 감싼 label).
    fn labels_name(&self, el: NodeKey) -> Option<String> {
        let doc = self.doc;
        let mut labels: Vec<NodeKey> = Vec::new();
        if let Some(id) = doc.attr(el, "id").filter(|i| !i.is_empty()) {
            if let Some(v) = self.label_map(self.tree_of(el)).get(id) {
                labels.extend(v.iter().copied().take(MAX_LABELS_PER_NAME));
            }
        }
        // 감싼 label: for가 없는 가장 가까운 조상 label이고, 그 안의 첫 labelable 후손이 이 요소일 때
        let mut cur = doc.parent(el);
        while let Some(a) = cur {
            if !self.charge(1) {
                break;
            }
            if doc.is_html(a, &local_name!("label")) {
                if doc.attr(a, "for").is_none() && self.first_labelable(a) == Some(el) && !labels.contains(&a) {
                    labels.push(a);
                }
                break;
            }
            cur = doc.parent(a);
        }
        if labels.is_empty() {
            return None;
        }
        let mut em = self.new_emitter();
        for (i, l) in labels.iter().enumerate() {
            if i > 0 {
                em.sep(Sep::Space);
            }
            self.content_into(&mut em, *l, false, Some(el));
            if em.full() || !self.can_work() {
                break;
            }
        }
        let s = self.done(em);
        (!s.is_empty()).then_some(s)
    }

    /// `root`의 내용을 이름 글자로 모은다. `include_root`면 `root` 자신도 한 요소로 취급한다(aria-labelledby가 가리킨 경우,
    /// 숨겨져 있어도 포함). `skip`은 건너뛸 요소(이름을 구하는 컨트롤 자신).
    fn content_into(&self, em: &mut Emitter, root: NodeKey, include_root: bool, skip: Option<NodeKey>) {
        let doc = self.doc;
        if !self.can_work() {
            return;
        }
        let mut w = if include_root { Walker::including(doc, root, true) } else { Walker::children_of(doc, root, true) };
        // 순회가 한 번에 건너뛰는 숨김 요소까지 예산에 세고, 예산을 넘는 순간 순회를 끊는다
        w.set_limit(self.steps_name.get().min(self.steps_total.get()));
        let mut charged = 0;
        while let Some(ev) = w.next() {
            let now = w.work();
            if !self.charge(now - charged) || em.full() {
                return;
            }
            charged = now;
            match ev {
                Ev::Enter { key, vis_hidden, .. } => {
                    if Some(key) == skip {
                        w.skip_children();
                        continue;
                    }
                    let Some(e) = doc.element(key) else { continue };
                    // 2C 자손의 aria-label
                    if let Some(l) = e.attr("aria-label") {
                        let t = collapse(clip(l, self.clip_bytes));
                        self.charge(1 + l.len().min(self.clip_bytes) / 64);
                        if !t.is_empty() {
                            if !vis_hidden {
                                em.sep(Sep::Space);
                                self.emit(em, &t);
                                em.sep(Sep::Space);
                            }
                            w.skip_children();
                            continue;
                        }
                    }
                    if e.ns == ns!(html) {
                        match &*e.local {
                            "img" => {
                                if !vis_hidden {
                                    let alt = e.attr("alt").unwrap_or("");
                                    let t = if clip(alt, self.clip_bytes).trim().is_empty() { e.attr("title").unwrap_or("") } else { alt };
                                    if !clip(t, self.clip_bytes).trim().is_empty() {
                                        em.sep(Sep::Space);
                                        self.emit(em, t);
                                        em.sep(Sep::Space);
                                    }
                                }
                                w.skip_children();
                                continue;
                            }
                            "input" => {
                                if !vis_hidden {
                                    if let Some(v) = self.embedded_input_value(key) {
                                        em.sep(Sep::Space);
                                        self.emit(em, &v);
                                        em.sep(Sep::Space);
                                    }
                                }
                                w.skip_children();
                                continue;
                            }
                            "textarea" => {
                                if !vis_hidden {
                                    let v = match self.live_value(key) {
                                        Some(v) => clip(v, self.clip_bytes).to_owned(),
                                        None => self.text_prefix(key, self.clip_bytes),
                                    };
                                    em.sep(Sep::Space);
                                    self.emit(em, &v);
                                    em.sep(Sep::Space);
                                }
                                w.skip_children();
                                continue;
                            }
                            "select" => {
                                if !vis_hidden {
                                    let v = self.selected_text_inner(key);
                                    em.sep(Sep::Space);
                                    self.emit(em, &v);
                                    em.sep(Sep::Space);
                                }
                                w.skip_children();
                                continue;
                            }
                            _ => {}
                        }
                    } else if e.ns == ns!(svg) && &*e.local == "svg" {
                        if let Some(s) = self.native_alternative(key) {
                            em.sep(Sep::Space);
                            self.emit(em, &s);
                            em.sep(Sep::Space);
                        }
                        w.skip_children();
                        continue;
                    }
                    if boundary(doc, key) != Sep::None {
                        em.sep(Sep::Space);
                    }
                }
                Ev::Exit { key } => {
                    if boundary(doc, key) != Sep::None {
                        em.sep(Sep::Space);
                    }
                }
                Ev::Text { key, vis_hidden, .. } => {
                    if !vis_hidden {
                        self.emit(em, doc.text(key).unwrap_or(""));
                    }
                }
            }
        }
        // 순회가 한도로 끊겼다면 그 일을 마지막으로 센다
        self.charge(w.work().saturating_sub(charged));
    }

    /// 다른 이름의 내용 안에 들어간 input이 내는 글자(2E). 비밀번호는 없다.
    fn embedded_input_value(&self, key: NodeKey) -> Option<String> {
        let e = self.doc.element(key)?;
        let t = e.attr("type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_default();
        match t.as_str() {
            "password" | "hidden" | "checkbox" | "radio" | "file" | "color" | "image" => None,
            _ => {
                let v = self.short(self.live_value(key).or(e.attr("value")).unwrap_or(""));
                (!v.is_empty()).then_some(v)
            }
        }
    }

    /// select의 값 글자(HTML의 selectedness setting algorithm): `selected`인 option의 글자이고, 여러 줄 목록이 아닌 단일 선택에서
    /// 선택된 것이 없으면 비활성이 아닌 첫 option, 둘 이상 선택되어 있으면 마지막 것만이다.
    pub(crate) fn selected_text(&self, select: NodeKey) -> String {
        self.steps_name.set(PER_NAME_STEPS);
        self.selected_text_inner(select)
    }

    fn selected_text_inner(&self, select: NodeKey) -> String {
        let doc = self.doc;
        let multiple = doc.has_attr(select, "multiple");
        // 표시 크기: size 속성이 0보다 큰 정수면 그 값, 아니면 multiple일 때 4, 아니면 1
        let size = doc.attr(select, "size").and_then(|v| v.trim().parse::<u32>().ok()).filter(|&n| n > 0).unwrap_or(if multiple { 4 } else { 1 });
        let mut selected: Vec<NodeKey> = Vec::new();
        let mut first_enabled: Option<NodeKey> = None;
        for k in doc.descendants(select) {
            if !self.charge(1) {
                break;
            }
            if !doc.is_html(k, &local_name!("option")) {
                continue;
            }
            if self.is_selected(k) && (multiple || selected.len() < MAX_LABELS_PER_NAME) {
                if multiple {
                    selected.push(k);
                } else {
                    // 단일 선택에서 둘 이상이 선택되면 마지막 것만 남는다
                    selected.clear();
                    selected.push(k);
                }
            }
            if first_enabled.is_none() && !option_disabled(doc, k) {
                first_enabled = Some(k);
            }
        }
        // 스크립트 쪽에서 계산해 둔 select는 그 결과가 이미 기본 선택까지 따진 것이다(`selectedIndex = -1`로 일부러 비운 것은 비운 채로 둔다)
        let computed = self.live.is_some_and(|l| l.selects.contains(&select));
        if selected.is_empty() && !multiple && size == 1 && !computed {
            selected.extend(first_enabled);
        }
        let parts: Vec<String> = selected.iter().take(MAX_LABELS_PER_NAME).map(|&o| collapse(clip(&self.text_prefix(o, self.clip_bytes), self.clip_bytes))).collect();
        truncate_name(parts.join(" "), self.cap)
    }

    /// label 안에서 처음 나오는 labelable 후손.
    fn first_labelable(&self, label: NodeKey) -> Option<NodeKey> {
        let doc = self.doc;
        doc.descendants(label).find(|&k| {
            self.charge(1)
                && doc.element(k).is_some_and(|e| {
                    e.ns == ns!(html)
                        && match &*e.local {
                            "input" => !e.attr("type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden")),
                            "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
                            _ => false,
                        }
                })
        })
    }
}

/// HTML의 option 비활성: 자신의 `disabled` 속성이나 `disabled`인 optgroup 부모.
fn option_disabled(doc: &Document, option: NodeKey) -> bool {
    if doc.has_attr(option, "disabled") {
        return true;
    }
    doc.parent(option).is_some_and(|p| doc.is_html(p, &local_name!("optgroup")) && doc.has_attr(p, "disabled"))
}

/// 공백을 접고 앞뒤를 자른다.
pub(crate) fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(256));
    let mut pending = false;
    for c in s.chars() {
        if super::text::is_collapsible_ws(c) {
            pending = !out.is_empty();
        } else {
            if pending {
                out.push(' ');
                pending = false;
            }
            out.push(c);
        }
    }
    out
}
