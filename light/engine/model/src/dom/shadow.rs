//! Shadow DOM: shadow root, 슬롯 배정, flat tree 순회, 이벤트 경로.
//!
//! 근거: WHATWG DOM 4.2.2(shadow tree: "shadow root", "attach a shadow root", "get the parent", "host-including inclusive ancestor"),
//! 4.2.2.? "slots"(find slottables·find a slot·assign slottables·"find flattened slottables"), 2.9 "dispatch"의 event path 만들기와
//! "composedPath", WHATWG HTML 4.12.? `slot` 요소, 4.13.?(valid custom element name), 13.2.6.4.4 선언적 shadow root(`<template shadowrootmode>`).
//! CSS Scoping 1의 flat tree(렌더되는 트리): host는 자신의 빛 트리 자식 대신 shadow tree를 그리고, 슬롯은 배정된 노드를(없으면 자기 자식을) 그린다.
//!
//! shadow root는 `NodeData::Fragment` 슬롯 하나다. host와의 연결은 `hosts`(조각 -> host, template 내용 조각과 같은 표)와
//! `shadows`(host -> 조각)에 두고, `shadow_info`가 있는 조각만 shadow root다. 그래서 소유 관계의 꼭대기(`group_top`·`sweep`)와
//! 삽입 검사의 "host-including inclusive ancestor"는 template 처리를 그대로 쓴다.
//!
//! 슬롯 배정은 상태로 쌓아 두지 않고 요청받을 때 shadow root 단위로 계산해 문서 변경 번호가 같은 동안만 캐시한다
//! (표준의 "assigned nodes"·"assigned slot"은 이 계산의 결과와 같다). 변경 알림(`slotchange`)은 세션 쪽이 이 계산을 전후로 비교해 낸다.
use super::*;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShadowMode {
    Open,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotAssignment {
    /// 이름으로 배정한다(`slot` 속성과 `<slot name>`).
    Named,
    /// 스크립트가 `slot.assign()`으로 정한다.
    Manual,
}

/// shadow root의 모드와 플래그. `declarative`는 파서가 `<template shadowrootmode>`로 만든 것이다.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShadowInfo {
    pub mode: ShadowMode,
    pub slot_assignment: SlotAssignment,
    pub delegates_focus: bool,
    pub clonable: bool,
    pub serializable: bool,
    pub declarative: bool,
}

/// flat tree에서 한 요소가 그리는 자식들. 대부분 형제 사슬 하나이고, 슬롯에 노드가 배정되어 있으면 배정된 노드 목록이다.
pub enum FlatKids {
    Chain(Option<NodeKey>),
    List(Vec<NodeKey>),
}

/// 이벤트 경로의 한 칸(DOM "event path"의 struct). `adjusted`는 그 칸에서의 shadow-adjusted target이고 같은 트리 안에서는 None이다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathEntry {
    pub node: NodeKey,
    pub adjusted: Option<NodeKey>,
    pub root_of_closed_tree: bool,
    pub slot_in_closed_tree: bool,
}

/// 한 shadow root의 슬롯 배정 결과.
struct Assignment {
    /// 트리 순서의 슬롯과 배정된 노드(슬롯 번호).
    slots: Vec<(u32, Vec<u32>)>,
    index: HashMap<u32, usize>,
    by_node: HashMap<u32, u32>,
}

#[derive(Default)]
pub(super) struct AssignCache {
    epoch: u64,
    roots: HashMap<u32, Rc<Assignment>>,
}

/// 가장 깊은 슬롯 중첩을 따라가는 상한(`flattened_assigned_nodes`). 정상 문서는 몇 겹 안에 끝난다.
const MAX_FLATTEN_DEPTH: u32 = 64;

/// HTML 4.13.? "valid custom element name": 소문자로 시작하고 하이픈을 가지며 ASCII 대문자·공백·제어 문자·몇몇 구분 문자가 없다.
fn is_valid_custom_element_name(s: &str) -> bool {
    if !s.starts_with(|c: char| c.is_ascii_lowercase()) || !s.contains('-') {
        return false;
    }
    if matches!(s, "annotation-xml" | "color-profile" | "font-face" | "font-face-src" | "font-face-uri" | "font-face-format" | "font-face-name" | "missing-glyph") {
        return false;
    }
    s.chars().all(|c| !c.is_ascii_uppercase() && !c.is_whitespace() && !c.is_control() && !matches!(c, '"' | '\'' | '<' | '>' | '=' | '/' | '\\' | '&'))
}

impl Document {
    // ---- shadow root

    /// 이 슬롯이 shadow host가 될 수 있는 요소인가(DOM·HTML "valid shadow host name"): HTML 이름 공간의 허용 목록 또는 valid custom element name.
    fn can_host_at(&self, i: u32) -> bool {
        let NodeData::Element(e) = &self.s(i).data else { return false };
        if e.ns != ns!(html) {
            return false;
        }
        matches!(&*e.local, "article" | "aside" | "blockquote" | "body" | "div" | "footer" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "main" | "nav" | "p" | "section" | "span")
            || is_valid_custom_element_name(&e.local)
    }

    pub fn can_host_shadow(&self, host: NodeKey) -> bool {
        self.idx(host).is_some_and(|i| self.can_host_at(i))
    }

    /// 요소 슬롯 `host`에 shadow root 조각을 만든다. 이미 있으면 None. 변경 번호는 호출한 쪽이 올린다.
    pub(super) fn attach_shadow_slot(&mut self, host: u32, info: ShadowInfo) -> Option<u32> {
        if self.shadows.contains_key(&host) {
            return None;
        }
        let r = self.alloc(NodeData::Fragment);
        self.shadows.insert(host, r);
        self.hosts.insert(r, host);
        self.shadow_info.insert(r, info);
        Some(r)
    }

    /// DOM "attach a shadow root". 선언적으로 만들어진 shadow root에 같은 모드로 다시 붙이면(`attachShadow()`) 비우고 선언적 표지를 지워 그대로 돌려준다.
    pub fn attach_shadow(&mut self, host: NodeKey, info: ShadowInfo) -> Result<NodeKey, DomError> {
        let h = self.idx(host).ok_or(DomError::Stale)?;
        if !self.can_host_at(h) {
            return Err(DomError::InvalidHost);
        }
        if let Some(&old) = self.shadows.get(&h) {
            let oi = self.shadow_info[&old];
            if !info.declarative && oi.declarative && oi.mode == info.mode {
                let k = self.key_of(old);
                self.remove_children(k)?;
                if let Some(x) = self.shadow_info.get_mut(&old) {
                    x.declarative = false;
                }
                self.bump();
                return Ok(k);
            }
            return Err(DomError::HasShadow);
        }
        let r = self.attach_shadow_slot(h, info).expect("host has no shadow root yet");
        self.bump();
        Ok(self.key_of(r))
    }

    /// 요소의 shadow root(모드와 상관없이). 없으면 None.
    pub fn shadow_root(&self, host: NodeKey) -> Option<NodeKey> {
        let i = self.idx(host)?;
        self.shadows.get(&i).map(|&r| self.key_of(r))
    }

    /// shadow root의 모드와 플래그. 조각이 shadow root가 아니면 None.
    pub fn shadow_info(&self, root: NodeKey) -> Option<ShadowInfo> {
        let i = self.idx(root)?;
        self.shadow_info.get(&i).copied()
    }

    pub fn is_shadow_root(&self, key: NodeKey) -> bool {
        self.idx(key).is_some_and(|i| self.shadow_info.contains_key(&i))
    }

    /// shadow root의 host. 조각이 shadow root가 아니면(template 내용 조각 포함) None.
    pub fn shadow_host(&self, root: NodeKey) -> Option<NodeKey> {
        let i = self.idx(root)?;
        if !self.shadow_info.contains_key(&i) {
            return None;
        }
        self.hosts.get(&i).map(|&h| self.key_of(h))
    }

    fn root_idx(&self, mut i: u32) -> u32 {
        while self.s(i).parent != NONE {
            i = self.s(i).parent;
        }
        i
    }

    /// DOM "shadow-including root": 부모 사슬의 꼭대기가 shadow root이면 host에서 계속 올라간 끝.
    pub fn shadow_including_root(&self, key: NodeKey) -> Option<NodeKey> {
        let mut i = self.root_idx(self.idx(key)?);
        while self.shadow_info.contains_key(&i) {
            let Some(&h) = self.hosts.get(&i) else { break };
            i = self.root_idx(h);
        }
        Some(self.key_of(i))
    }

    /// 꼭대기 `i`에서 host를 따라 올라가며 만나는 꼭대기들(자신 포함).
    fn root_chain(&self, i: u32) -> Vec<u32> {
        let mut v = vec![i];
        let mut cur = i;
        while self.shadow_info.contains_key(&cur) {
            let Some(&h) = self.hosts.get(&cur) else { break };
            cur = self.root_idx(h);
            v.push(cur);
        }
        v
    }

    // ---- 슬롯 배정

    fn is_slot_idx(&self, i: u32) -> bool {
        matches!(&self.s(i).data, NodeData::Element(e) if e.ns == ns!(html) && e.local == local_name!("slot"))
    }

    fn slottable(&self, i: u32) -> bool {
        matches!(self.s(i).data, NodeData::Element(_) | NodeData::Text(_))
    }

    /// shadow root(슬롯 번호) 하나의 배정을 계산한다(변경 번호가 같으면 캐시를 쓴다).
    fn assignment(&self, root: u32) -> Option<Rc<Assignment>> {
        {
            let c = self.assign_cache.borrow();
            if c.epoch == self.epoch {
                if let Some(a) = c.roots.get(&root) {
                    return Some(a.clone());
                }
            }
        }
        let host = *self.hosts.get(&root)?;
        let info = *self.shadow_info.get(&root)?;
        let mut slots: Vec<u32> = Vec::new();
        let mut cur = self.next_preorder(root, root);
        while cur != NONE {
            if self.is_slot_idx(cur) {
                slots.push(cur);
            }
            cur = self.next_preorder(cur, root);
        }
        let mut assigned: Vec<(u32, Vec<u32>)> = slots.iter().map(|&s| (s, Vec::new())).collect();
        let index: HashMap<u32, usize> = slots.iter().enumerate().map(|(p, &s)| (s, p)).collect();
        let mut by_node: HashMap<u32, u32> = HashMap::new();
        match info.slot_assignment {
            SlotAssignment::Named => {
                // 이름마다 트리 순서로 첫 슬롯이 받는다(DOM "find a slot")
                let mut first: HashMap<&str, u32> = HashMap::new();
                for &s in &slots {
                    let name = match &self.s(s).data {
                        NodeData::Element(e) => e.attr("name").unwrap_or(""),
                        _ => "",
                    };
                    first.entry(name).or_insert(s);
                }
                let mut c = self.s(host).first;
                while c != NONE {
                    let name = match &self.s(c).data {
                        NodeData::Element(e) => Some(e.attr("slot").unwrap_or("")),
                        NodeData::Text(_) => Some(""),
                        _ => None,
                    };
                    if let Some(s) = name.and_then(|n| first.get(n).copied()) {
                        assigned[index[&s]].1.push(c);
                        by_node.insert(c, s);
                    }
                    c = self.s(c).next;
                }
            }
            SlotAssignment::Manual => {
                for &s in &slots {
                    let Some(list) = self.manual_slots.get(&s) else { continue };
                    for k in list {
                        let Some(n) = self.idx(*k) else { continue };
                        if self.s(n).parent == host && self.slottable(n) && !by_node.contains_key(&n) {
                            assigned[index[&s]].1.push(n);
                            by_node.insert(n, s);
                        }
                    }
                }
            }
        }
        let a = Rc::new(Assignment { slots: assigned, index, by_node });
        let mut c = self.assign_cache.borrow_mut();
        if c.epoch != self.epoch {
            c.roots.clear();
            c.epoch = self.epoch;
        }
        c.roots.insert(root, a.clone());
        Some(a)
    }

    /// 슬롯에 배정된 노드(DOM "assigned nodes"). shadow tree 안의 슬롯이 아니면 빈 목록.
    pub fn assigned_nodes(&self, slot: NodeKey) -> Vec<NodeKey> {
        let Some(si) = self.idx(slot) else { return Vec::new() };
        if !self.is_slot_idx(si) {
            return Vec::new();
        }
        let root = self.root_idx(si);
        if !self.shadow_info.contains_key(&root) {
            return Vec::new();
        }
        let Some(a) = self.assignment(root) else { return Vec::new() };
        match a.index.get(&si) {
            Some(&p) => a.slots[p].1.iter().map(|&n| self.key_of(n)).collect(),
            None => Vec::new(),
        }
    }

    /// DOM "find flattened slottables": 슬롯에 배정된 노드(없으면 슬롯의 자식)를 슬롯이 나오면 그 슬롯의 것으로 펼친 목록.
    pub fn flattened_assigned_nodes(&self, slot: NodeKey) -> Vec<NodeKey> {
        let mut out = Vec::new();
        if let Some(si) = self.idx(slot) {
            if self.is_slot_idx(si) && self.shadow_info.contains_key(&self.root_idx(si)) {
                self.flatten_into(si, &mut out, 0);
            }
        }
        out
    }

    fn flatten_into(&self, slot: u32, out: &mut Vec<NodeKey>, depth: u32) {
        if depth > MAX_FLATTEN_DEPTH {
            return;
        }
        let mut list = self.assigned_nodes(self.key_of(slot));
        if list.is_empty() {
            let mut c = self.s(slot).first;
            while c != NONE {
                if self.slottable(c) {
                    list.push(self.key_of(c));
                }
                c = self.s(c).next;
            }
        }
        for n in list {
            let Some(ni) = self.idx(n) else { continue };
            if self.is_slot_idx(ni) && self.shadow_info.contains_key(&self.root_idx(ni)) {
                self.flatten_into(ni, out, depth + 1);
            } else {
                out.push(n);
            }
        }
    }

    fn assigned_slot_idx(&self, i: u32) -> Option<u32> {
        if !self.slottable(i) {
            return None;
        }
        let p = self.s(i).parent;
        if p == NONE {
            return None;
        }
        let sr = *self.shadows.get(&p)?;
        self.assignment(sr)?.by_node.get(&i).copied()
    }

    /// 노드가 배정된 슬롯(DOM "assigned slot"). 모드(open·closed)는 따지지 않는다: 호출한 쪽이 `shadow_info`로 거른다.
    pub fn assigned_slot(&self, node: NodeKey) -> Option<NodeKey> {
        let i = self.idx(node)?;
        self.assigned_slot_idx(i).map(|s| self.key_of(s))
    }

    /// shadow root 안의 모든 슬롯과 배정된 노드(트리 순서). shadow root가 아니면 빈 목록.
    pub fn slot_assignments(&self, root: NodeKey) -> Vec<(NodeKey, Vec<NodeKey>)> {
        let Some(r) = self.idx(root) else { return Vec::new() };
        let Some(a) = self.assignment(r) else { return Vec::new() };
        a.slots.iter().map(|(s, v)| (self.key_of(*s), v.iter().map(|&n| self.key_of(n)).collect())).collect()
    }

    /// `slot.assign(...nodes)`(수동 슬롯 배정): 이 슬롯의 지정 목록을 `nodes`로 바꾸고, 그 노드가 다른 슬롯에 지정돼 있었으면 거기서 뺀다.
    pub fn assign_manually(&mut self, slot: NodeKey, nodes: &[NodeKey]) -> Result<(), DomError> {
        let si = self.idx(slot).ok_or(DomError::Stale)?;
        if !self.is_slot_idx(si) {
            return Err(DomError::HierarchyRequest);
        }
        let mut list: Vec<NodeKey> = Vec::new();
        for &n in nodes {
            if self.idx(n).is_none() {
                return Err(DomError::Stale);
            }
            if !list.contains(&n) {
                list.push(n);
            }
        }
        for (s, v) in self.manual_slots.iter_mut() {
            if *s != si {
                v.retain(|k| !list.contains(k));
            }
        }
        self.manual_slots.insert(si, list);
        self.bump();
        Ok(())
    }

    // ---- flat tree

    /// flat tree에서 `parent`가 그리는 자식들: host는 shadow tree, 노드가 배정된 슬롯은 그 노드들, 그 밖은 자신의 자식이다.
    pub fn flat_children(&self, parent: NodeKey) -> FlatKids {
        let Some(i) = self.idx(parent) else { return FlatKids::Chain(None) };
        if let Some(&sr) = self.shadows.get(&i) {
            return FlatKids::Chain(self.opt_key(self.s(sr).first));
        }
        if self.is_slot_idx(i) {
            let root = self.root_idx(i);
            if self.shadow_info.contains_key(&root) {
                let assigned = self.assigned_nodes(parent);
                if !assigned.is_empty() {
                    return FlatKids::List(assigned);
                }
            }
        }
        FlatKids::Chain(self.opt_key(self.s(i).first))
    }

    /// `scope`의 shadow-including 자손(자신 제외)을 트리 순서로: 요소마다 shadow tree가 먼저고 빛 트리 자식이 그 뒤다.
    pub fn shadow_including_descendants(&self, scope: NodeKey) -> SiDescendants<'_> {
        let mut stack = Vec::new();
        if let Some(i) = self.idx(scope) {
            if self.s(i).first != NONE {
                stack.push(self.s(i).first);
            }
            if let Some(&sr) = self.shadows.get(&i) {
                if self.s(sr).first != NONE {
                    stack.push(self.s(sr).first);
                }
            }
        }
        SiDescendants { doc: self, stack }
    }

    // ---- 이벤트 경로

    fn is_closed_root(&self, i: u32) -> bool {
        self.shadow_info.get(&i).is_some_and(|x| x.mode == ShadowMode::Closed)
    }

    /// DOM "get the parent"(노드 쪽): 배정된 슬롯, shadow root면 host(이벤트가 composed가 아니고 이 shadow root가 처음 대상의 루트이면 없음),
    /// 그 밖은 부모. 둘째 값은 일반 부모 연결을 따랐는가(꼭대기가 바뀌지 않았다).
    fn event_parent(&self, i: u32, composed: bool, target_root: u32) -> Option<(u32, bool)> {
        if let Some(s) = self.assigned_slot_idx(i) {
            return Some((s, false));
        }
        if self.shadow_info.contains_key(&i) {
            if !composed && i == target_root {
                return None;
            }
            return self.hosts.get(&i).map(|&h| (h, false));
        }
        let p = self.s(i).parent;
        (p != NONE).then_some((p, true))
    }

    /// DOM "dispatch"가 만드는 event path(노드 부분). 문서에서 끝나는 경로 뒤의 window는 호출한 쪽이 붙인다.
    pub fn event_path(&self, target: NodeKey, composed: bool) -> Vec<PathEntry> {
        let Some(t) = self.idx(target) else { return Vec::new() };
        let mut out = vec![PathEntry { node: self.key_of(t), adjusted: Some(self.key_of(t)), root_of_closed_tree: self.is_closed_root(t), slot_in_closed_tree: false }];
        if self.shadows.is_empty() {
            // shadow tree가 하나도 없으면 경로는 부모 사슬 그대로다(깊은 트리에서 칸마다 꼭대기를 다시 찾지 않는다)
            let mut cur = self.s(t).parent;
            while cur != NONE {
                out.push(PathEntry { node: self.key_of(cur), adjusted: None, root_of_closed_tree: false, slot_in_closed_tree: false });
                cur = self.s(cur).parent;
            }
            return out;
        }
        let target_root = self.root_idx(t);
        let mut slottable = self.assigned_slot_idx(t).is_some();
        // 지금 shadow-adjusted target이 속한 트리의 꼭대기
        let mut adjusted_root = target_root;
        let mut parent = self.event_parent(t, composed, target_root);
        let mut p_root = NONE;
        let mut chain: Vec<u32> = Vec::new();
        while let Some((p, plain)) = parent {
            if !plain || p_root == NONE {
                p_root = self.root_idx(p);
                chain = self.root_chain(p_root);
            }
            let mut slot_closed = false;
            if slottable {
                // 이 칸은 앞 칸의 노드가 배정된 슬롯이다
                slottable = false;
                slot_closed = self.is_closed_root(p_root);
            }
            if self.assigned_slot_idx(p).is_some() {
                slottable = true;
            }
            if chain.contains(&adjusted_root) {
                // target의 루트가 parent의 shadow-including 조상이다: 같은 트리 쪽이라 다시 겨냥하지 않는다
                out.push(PathEntry { node: self.key_of(p), adjusted: None, root_of_closed_tree: self.is_closed_root(p), slot_in_closed_tree: slot_closed });
            } else {
                adjusted_root = p_root;
                out.push(PathEntry { node: self.key_of(p), adjusted: Some(self.key_of(p)), root_of_closed_tree: self.is_closed_root(p), slot_in_closed_tree: slot_closed });
            }
            let next = self.event_parent(p, composed, target_root);
            if matches!(next, Some((_, false))) {
                p_root = NONE;
            }
            parent = next;
        }
        out
    }
}

/// `Document::shadow_including_descendants`의 반복자.
pub struct SiDescendants<'a> {
    doc: &'a Document,
    stack: Vec<u32>,
}

impl Iterator for SiDescendants<'_> {
    type Item = NodeKey;
    fn next(&mut self) -> Option<NodeKey> {
        let s = self.stack.pop()?;
        let d = self.doc;
        if d.s(s).next != NONE {
            self.stack.push(d.s(s).next);
        }
        if d.s(s).first != NONE {
            self.stack.push(d.s(s).first);
        }
        if let Some(&sr) = d.shadows.get(&s) {
            if d.s(sr).first != NONE {
                self.stack.push(d.s(sr).first);
            }
        }
        Some(d.key_of(s))
    }
}
