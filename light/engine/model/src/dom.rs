//! 문서 하나가 소유하는 연속 슬롯 arena.
//!
//! 근거: WHATWG DOM 4(노드 트리, "ensure pre-insertion validity", "pre-remove", "clone a node")와
//! WHATWG HTML 13.2(트리 구성 단계가 요구하는 삽입 규칙). 설계 문서 3.2의 소유 관계를 받쳐 주는 바탕이다.
//!
//! - 노드 키(`NodeKey`)는 문서 번호·슬롯 번호·슬롯 세대의 조합이다. 노드가 회수되면 슬롯 세대가 올라가므로
//!   낡은 키는 다른 노드로 둔갑하지 않고 "없는 노드"로 판정된다. 다른 문서의 키도 거부한다.
//! - 부모·첫 자식·마지막 자식·이전 형제·다음 형제 연결을 슬롯에 두어 노드마다 자식 Vec를 만들지 않는다.
//! - arena는 JS 객체를 모른다. 바깥(3단계의 세션)이 `sweep`에 루트 목록을 넘겨 회수 시점을 정한다.
//! - 모든 순회는 반복문이다. 수십만 겹 깊이에서도 호출 스택을 쓰지 않고, Drop도 재귀하지 않는다.
use html5ever::{local_name, ns, LocalName, Namespace};
use markup5ever::interface::QuirksMode;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

mod shadow;
pub use shadow::{FlatKids, PathEntry, ShadowInfo, ShadowMode, SiDescendants, SlotAssignment};

/// 연결 없음을 뜻하는 슬롯 번호.
const NONE: u32 = u32::MAX;

static NEXT_DOC_ID: AtomicU32 = AtomicU32::new(1);

/// 노드를 가리키는 작은 복제 가능 핸들(12바이트). 포인터가 아니므로 페이지가 얻는 객체에 넣어도 안전하다.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NodeKey {
    doc: u32,
    slot: u32,
    gen: u32,
}

impl NodeKey {
    /// 이 키가 속한 문서 번호(프로세스 안에서 문서마다 다르다).
    pub fn document_id(&self) -> u32 {
        self.doc
    }
    /// 슬롯 번호. 시험·계측용이며 노드 정체성은 키 전체로 판단한다.
    pub fn slot(&self) -> u32 {
        self.slot
    }

    /// JS 숫자(f64) 하나에 담는 형태: `세대(29비트) << 24 | 슬롯(24비트)`. 53비트 안에 들어가 정확히 표현된다.
    /// 세대의 상위 비트는 잘린다(같은 슬롯이 2^29번 재사용되어야 겹치며, 낡은 키를 쥔 쪽이 살아 있는 동안 슬롯은 회수되지 않는다).
    /// 문서 번호는 담지 않는다: 해석은 반드시 `Document::key_from_packed`로 그 문서 안에서만 한다.
    pub fn pack(&self) -> f64 {
        debug_assert!((self.slot as u64) < PACK_SLOTS, "slot does not fit the packed form");
        ((self.gen as u64 & PACK_GEN_MASK) * PACK_SLOTS + self.slot as u64) as f64
    }
}

/// `NodeKey::pack`이 슬롯에 쓰는 칸 수(2^24 = 16,777,216). 이보다 큰 슬롯 번호는 JS에 넘길 수 없다.
pub const PACK_SLOTS: u64 = 1 << 24;
const PACK_GEN_MASK: u64 = (1 << 29) - 1;

/// 노드 종류(자료 없이 종류만).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NodeKind {
    Document,
    Fragment,
    Doctype,
    Element,
    Text,
    Comment,
}

/// 속성. 접두사는 보관하지 않는다(이름 공간으로 구분한다).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr {
    pub ns: Namespace,
    pub name: LocalName,
    pub value: Box<str>,
}

#[derive(Clone, Debug)]
pub struct ElementData {
    pub ns: Namespace,
    pub local: LocalName,
    pub attrs: Box<[Attr]>,
}

impl ElementData {
    /// HTML 이름 공간의 요소이고 이름이 같은가.
    pub fn is_html(&self, local: &LocalName) -> bool {
        self.ns == ns!(html) && &self.local == local
    }

    /// 이름 공간 없는 속성의 값.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|a| a.ns == ns!() && &*a.name == name).map(|a| &*a.value)
    }
}

#[derive(Debug)]
enum NodeData {
    Free { next: u32 },
    Document,
    Fragment,
    Doctype(Box<str>),
    Element(ElementData),
    Text(String),
    Comment(Box<str>),
}

/// 노드 하나가 쥔 원본 바이트(글자·주석·doctype 데이터, 속성 이름과 값). 문서의 `native_bytes` 장부가 더하고 뺀다.
fn data_bytes(d: &NodeData) -> usize {
    match d {
        NodeData::Text(t) => t.len(),
        NodeData::Comment(t) | NodeData::Doctype(t) => t.len(),
        NodeData::Element(e) => e.attrs.iter().map(|a| a.name.len() + a.value.len()).sum(),
        _ => 0,
    }
}

#[derive(Debug)]
struct Slot {
    gen: u32,
    parent: u32,
    first: u32,
    last: u32,
    prev: u32,
    next: u32,
    data: NodeData,
}

/// 슬롯 하나의 크기(바이트). 노드마다 이만큼이 arena에서 든다.
pub const SLOT_BYTES: usize = std::mem::size_of::<Slot>();

/// `check_insert`가 부모의 지금 자식을 보는 방식.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckMode {
    /// 그대로 둔 채 넣는다(insert).
    Insert,
    /// 해당 슬롯의 자식이 바뀐다(replace).
    Replace(u32),
    /// 자식이 모두 사라진 뒤에 넣는다(replace all).
    ReplaceAll,
}

/// 변경 연산이 거절되는 이유(DOM의 HierarchyRequestError·NotFoundError에 대응).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DomError {
    /// 이 문서에 없거나 이미 회수된 키.
    Stale,
    /// 트리 규칙 위반(순환, 자식을 가질 수 없는 부모, 놓을 수 없는 종류).
    HierarchyRequest,
    /// 기준 노드가 그 부모의 자식이 아님.
    NotFound,
    /// shadow root를 달 수 없는 요소(HTML 이름 공간의 허용 목록과 custom element 이름 밖).
    InvalidHost,
    /// 이미 shadow root를 가진 요소.
    HasShadow,
}

/// 같은 노드에 붙는 파서 관련 표지.
pub mod mark {
    /// "already started"(스크립트를 이미 실행했거나 실행하지 않기로 함).
    pub const SCRIPT_STARTED: u8 = 1;
    /// 파서가 만든 스크립트.
    pub const PARSER_INSERTED: u8 = 2;
    /// MathML annotation-xml 통합 지점.
    pub const MATHML_INTEGRATION: u8 = 4;
    /// 스크립트의 "force async"(HTML 4.12.1): `createElement`로 만든 스크립트는 켜진 채로 시작하고,
    /// `async` 속성 대입이나 파서가 만든 스크립트에서는 꺼진다.
    pub const FORCE_ASYNC: u8 = 8;
}

/// `sweep`의 결과.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SweepStats {
    pub freed: usize,
    pub live: usize,
}

/// 메모리 계측(대략값).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryStats {
    pub live_nodes: usize,
    pub slot_capacity: usize,
    pub slot_bytes: usize,
    pub text_bytes: usize,
    pub attr_bytes: usize,
}

impl MemoryStats {
    pub fn total_bytes(&self) -> usize {
        self.slot_bytes + self.text_bytes + self.attr_bytes
    }
}

const BLOCK_SHIFT: usize = 10;
const BLOCK_LEN: usize = 1 << BLOCK_SHIFT;

/// 고정 크기 블록(1,024슬롯 = 64 KiB)의 목록. 하나의 거대한 Vec와 달리 자랄 때 옛 배열을 복사하지 않고
/// 배증 순간에 두 배의 메모리가 동시에 살아 있지 않다. 슬롯 번호는 `블록 << 10 | 칸`이며 절대 옮겨지지 않는다.
#[derive(Default)]
struct Slots {
    blocks: Vec<Vec<Slot>>,
    len: usize,
}

impl Slots {
    fn len(&self) -> usize {
        self.len
    }

    fn push(&mut self, s: Slot) {
        if self.len & (BLOCK_LEN - 1) == 0 {
            self.blocks.push(Vec::with_capacity(BLOCK_LEN));
        }
        self.blocks.last_mut().expect("block").push(s);
        self.len += 1;
    }

    fn get(&self, i: usize) -> Option<&Slot> {
        if i < self.len {
            Some(&self.blocks[i >> BLOCK_SHIFT][i & (BLOCK_LEN - 1)])
        } else {
            None
        }
    }

    fn iter(&self) -> impl Iterator<Item = &Slot> {
        self.blocks.iter().flat_map(|b| b.iter())
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut Slot> {
        self.blocks.iter_mut().flat_map(|b| b.iter_mut())
    }

    /// 슬롯에 잡힌 바이트(마지막 블록의 빈 칸 포함).
    fn bytes(&self) -> usize {
        self.blocks.len() * BLOCK_LEN * SLOT_BYTES
    }
}

impl std::ops::Index<usize> for Slots {
    type Output = Slot;
    fn index(&self, i: usize) -> &Slot {
        &self.blocks[i >> BLOCK_SHIFT][i & (BLOCK_LEN - 1)]
    }
}

impl std::ops::IndexMut<usize> for Slots {
    fn index_mut(&mut self, i: usize) -> &mut Slot {
        &mut self.blocks[i >> BLOCK_SHIFT][i & (BLOCK_LEN - 1)]
    }
}

pub struct Document {
    id: u32,
    slots: Slots,
    free_head: u32,
    live: usize,
    quirks: QuirksMode,
    /// template 요소 슬롯 -> 내용 조각 슬롯. 조각은 자식이 아니라 여기서만 이어진다.
    templates: HashMap<u32, u32>,
    /// 조각 슬롯 -> 그 조각의 host 요소 슬롯. template 내용 조각(host는 template 요소)과 shadow root(host는 shadow host)가 함께 든다.
    /// DOM의 "host-including inclusive ancestor"가 따라간다. shadow root인지는 `shadow_info`로 가른다.
    hosts: HashMap<u32, u32>,
    /// shadow host 요소 슬롯 -> 그 shadow root 조각 슬롯(`hosts`의 역 중 shadow 쪽).
    shadows: HashMap<u32, u32>,
    /// shadow root 조각 슬롯 -> 모드와 플래그(`mod shadow`).
    shadow_info: HashMap<u32, ShadowInfo>,
    /// 수동 슬롯 지정(`slot.assign`): slot 요소 슬롯 -> 지정된 노드들(host의 자식인 것만 실제로 배정된다).
    manual_slots: HashMap<u32, Vec<NodeKey>>,
    /// 슬롯 배정 계산 결과(문서 변경 번호가 같은 동안만 유효한 캐시).
    assign_cache: RefCell<shadow::AssignCache>,
    flags: HashMap<u32, u8>,
    /// 트리·속성·글자가 바뀔 때마다 오르는 값(live collection 무효화용).
    epoch: u64,
    /// 살아 있는 파서가 쥔 핸들(열린 요소·서식 목록·head/form 포인터·문서). `sweep`이 자동으로 루트에 넣고 `discard`는 거절한다.
    /// 파서가 `run`·`write`를 마칠 때마다 새로 적고, 파서가 끝나면 비운다.
    pinned: Vec<NodeKey>,
    /// 살아 있는 노드가 쥔 글자·주석·속성 바이트의 합(슬롯 배열은 제외). 만들기·바꾸기·`discard`·`sweep`이 같이 맞춘다.
    /// 분리된 노드도 회수되기 전까지는 센다: 메모리는 그때까지 실제로 쓰이기 때문이다.
    native_bytes: usize,
    /// 문서 밖에서 쥔 메모리의 몫(import map이 정규화한 항목 등). 같은 장부(`native_bytes()`)에 더해 세어, 파서와 조각 파싱의 예산도
    /// 이 몫을 뺀 나머지만 본다. 노드와 달리 `sweep`·`discard`가 건드리지 않고 쥔 쪽이 `set_external_bytes`로 맞춘다.
    external_bytes: usize,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub fn new() -> Document {
        let id = NEXT_DOC_ID.fetch_add(1, Ordering::Relaxed);
        let mut d = Document {
            id,
            slots: Slots::default(),
            free_head: NONE,
            live: 0,
            quirks: QuirksMode::NoQuirks,
            templates: HashMap::new(),
            hosts: HashMap::new(),
            shadows: HashMap::new(),
            shadow_info: HashMap::new(),
            manual_slots: HashMap::new(),
            assign_cache: RefCell::new(shadow::AssignCache::default()),
            flags: HashMap::new(),
            epoch: 0,
            pinned: Vec::new(),
            native_bytes: 0,
            external_bytes: 0,
        };
        d.alloc(NodeData::Document);
        d
    }

    // ---- 내부 슬롯 처리 ----

    fn alloc(&mut self, data: NodeData) -> u32 {
        self.live += 1;
        self.native_bytes += data_bytes(&data);
        if self.free_head != NONE {
            let i = self.free_head;
            let s = &mut self.slots[i as usize];
            let NodeData::Free { next } = s.data else { unreachable!("free list points at a live slot") };
            self.free_head = next;
            s.parent = NONE;
            s.first = NONE;
            s.last = NONE;
            s.prev = NONE;
            s.next = NONE;
            s.data = data;
            return i;
        }
        let i = self.slots.len() as u32;
        assert!(i != NONE, "document is full");
        self.slots.push(Slot { gen: 0, parent: NONE, first: NONE, last: NONE, prev: NONE, next: NONE, data });
        i
    }

    fn key_of(&self, slot: u32) -> NodeKey {
        NodeKey { doc: self.id, slot, gen: self.slots[slot as usize].gen }
    }

    fn opt_key(&self, slot: u32) -> Option<NodeKey> {
        (slot != NONE).then(|| self.key_of(slot))
    }

    /// 키가 이 문서의 살아 있는 노드이면 슬롯 번호.
    fn idx(&self, key: NodeKey) -> Option<u32> {
        if key.doc != self.id {
            return None;
        }
        let s = self.slots.get(key.slot as usize)?;
        (s.gen == key.gen && !matches!(s.data, NodeData::Free { .. })).then_some(key.slot)
    }

    fn s(&self, i: u32) -> &Slot {
        &self.slots[i as usize]
    }

    fn sm(&mut self, i: u32) -> &mut Slot {
        &mut self.slots[i as usize]
    }

    fn kind_at(&self, i: u32) -> NodeKind {
        match self.s(i).data {
            NodeData::Document => NodeKind::Document,
            NodeData::Fragment => NodeKind::Fragment,
            NodeData::Doctype(_) => NodeKind::Doctype,
            NodeData::Element(_) => NodeKind::Element,
            NodeData::Text(_) => NodeKind::Text,
            NodeData::Comment(_) => NodeKind::Comment,
            NodeData::Free { .. } => unreachable!("kind of a free slot"),
        }
    }

    /// 부모와의 연결만 끊는다(이미 부모가 없으면 아무 일도 안 한다).
    fn unlink(&mut self, i: u32) {
        let (p, prev, next) = {
            let s = self.s(i);
            (s.parent, s.prev, s.next)
        };
        if p == NONE {
            return;
        }
        if prev != NONE {
            self.sm(prev).next = next;
        } else {
            self.sm(p).first = next;
        }
        if next != NONE {
            self.sm(next).prev = prev;
        } else {
            self.sm(p).last = prev;
        }
        let s = self.sm(i);
        s.parent = NONE;
        s.prev = NONE;
        s.next = NONE;
    }

    /// `child`(부모 없음)를 `parent`의 `before` 앞에 잇는다. `before`가 NONE이면 맨 끝.
    fn link(&mut self, parent: u32, child: u32, before: u32) {
        debug_assert_eq!(self.s(child).parent, NONE);
        let prev = if before == NONE { self.s(parent).last } else { self.s(before).prev };
        {
            let c = self.sm(child);
            c.parent = parent;
            c.prev = prev;
            c.next = before;
        }
        if prev != NONE {
            self.sm(prev).next = child;
        } else {
            self.sm(parent).first = child;
        }
        if before != NONE {
            self.sm(before).prev = child;
        } else {
            self.sm(parent).last = child;
        }
    }

    /// DOM의 "host-including inclusive ancestor": 부모 사슬을 따라 올라가다 template 내용 조각에 닿으면 그 template 요소로 건너뛴다.
    /// `anc`가 `node` 자신이거나 그런 조상이면 true. 내용 조각이 자기 template 안에 들어가는 순환도 여기서 잡힌다.
    fn is_inclusive_ancestor(&self, anc: u32, mut node: u32) -> bool {
        while node != NONE {
            if node == anc {
                return true;
            }
            let p = self.s(node).parent;
            node = if p != NONE { p } else { self.hosts.get(&node).copied().unwrap_or(NONE) };
        }
        false
    }

    /// 부모 사슬과 template 호스트 연결을 끝까지 따라 올라간 꼭대기(`sweep`용: 내용 조각 안의 노드를 쥐면 template과 그 트리도 산다).
    fn host_root(&self, mut i: u32) -> u32 {
        loop {
            let p = self.s(i).parent;
            if p != NONE {
                i = p;
            } else if let Some(&h) = self.hosts.get(&i) {
                i = h;
            } else {
                return i;
            }
        }
    }

    /// 선위 순회의 다음 슬롯(`root` 아래만). 템플릿 내용은 자식이 아니므로 들어가지 않는다.
    fn next_preorder(&self, cur: u32, root: u32) -> u32 {
        let first = self.s(cur).first;
        if first != NONE {
            return first;
        }
        let mut n = cur;
        loop {
            if n == root {
                return NONE;
            }
            let next = self.s(n).next;
            if next != NONE {
                return next;
            }
            n = self.s(n).parent;
            if n == NONE {
                return NONE;
            }
        }
    }

    // ---- 조회 ----

    pub fn id(&self) -> u32 {
        self.id
    }

    /// 선택자 엔진의 요소 동일성 비교용으로 쓰는, 슬롯 안에 고정된 주소. 키가 낡았으면 None이 아니라 패닉하므로
    /// 살아 있는 요소에만 쓴다.
    pub(crate) fn identity(&self, key: NodeKey) -> &u32 {
        &self.s(self.idx(key).expect("identity of a live node")).gen
    }

    pub fn root(&self) -> NodeKey {
        self.key_of(0)
    }

    /// 이 키가 이 문서의 살아 있는 노드인가.
    pub fn contains(&self, key: NodeKey) -> bool {
        self.idx(key).is_some()
    }

    /// `NodeKey::pack`의 역. 이 문서의 살아 있는 노드를 가리킬 때만 키를 돌려준다(범위 밖·정수 아님·세대 불일치·회수된 슬롯은 None).
    pub fn key_from_packed(&self, packed: f64) -> Option<NodeKey> {
        if !(packed >= 0.0 && packed < (1u64 << 53) as f64) || packed.fract() != 0.0 {
            return None;
        }
        let p = packed as u64;
        let slot = (p % PACK_SLOTS) as usize;
        let gen = p / PACK_SLOTS;
        let s = self.slots.get(slot)?;
        if matches!(s.data, NodeData::Free { .. }) || (s.gen as u64 & PACK_GEN_MASK) != gen {
            return None;
        }
        Some(NodeKey { doc: self.id, slot: slot as u32, gen: s.gen })
    }

    /// 분리되어 있고 자식이 없는 노드 하나를 곧바로 회수한다(조각 파싱이 남기는 빈 껍데기 처리용). 조건이 안 맞으면 false.
    pub fn discard(&mut self, key: NodeKey) -> bool {
        let Some(i) = self.idx(key) else { return false };
        if i == 0 || self.s(i).parent != NONE || self.s(i).first != NONE || self.templates.contains_key(&i) || self.hosts.contains_key(&i) || self.shadows.contains_key(&i) || self.pinned.contains(&key) {
            return false;
        }
        let head = self.free_head;
        let bytes = data_bytes(&self.s(i).data);
        let s = self.sm(i);
        s.data = NodeData::Free { next: head };
        s.gen = s.gen.wrapping_add(1);
        self.free_head = i;
        self.flags.remove(&i);
        self.live -= 1;
        self.native_bytes -= bytes;
        true
    }

    pub fn kind(&self, key: NodeKey) -> Option<NodeKind> {
        self.idx(key).map(|i| self.kind_at(i))
    }

    pub fn quirks_mode(&self) -> QuirksMode {
        self.quirks
    }

    pub fn set_quirks_mode(&mut self, q: QuirksMode) {
        self.quirks = q;
    }

    /// 변경 세대. 트리·속성·글자가 바뀔 때마다 오른다.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn live_nodes(&self) -> usize {
        self.live
    }

    pub fn slot_capacity(&self) -> usize {
        self.slots.len()
    }

    /// 살아 있는 노드가 쥔 글자·주석·doctype·속성(이름과 값)의 바이트 합. 노드가 회수되면 줄어든다.
    /// 문서 밖에서 쥔 몫(`set_external_bytes`)을 더한 값이다: 파서·조각 파싱·세션의 한도 검사가 모두 이 하나의 장부를 본다.
    pub fn native_bytes(&self) -> usize {
        self.native_bytes.saturating_add(self.external_bytes)
    }

    /// 문서 밖에서 쥔 메모리(import map 항목)의 현재 바이트를 장부에 알린다. 쥔 쪽이 총량을 그대로 넘긴다(더하기가 아니라 맞추기).
    pub fn set_external_bytes(&mut self, bytes: usize) {
        self.external_bytes = bytes;
    }

    pub fn external_bytes(&self) -> usize {
        self.external_bytes
    }

    /// `clone_node(node, deep)`가 새로 만들 노드 수와 바이트 합. 복제하기 전에 한도를 미리 확인할 때 쓴다(할당하지 않고 센다).
    /// 얕은 복제는 자신(template이면 내용 조각 포함)만, 깊은 복제는 하위 트리 전체(template 내용 포함)다.
    /// 복제할 수 있는(clonable) shadow root를 가진 요소는 얕은 복제에서도 shadow tree 전체가 따라온다(DOM "clone a node").
    pub fn clone_cost(&self, node: NodeKey, deep: bool) -> (usize, usize) {
        let Some(root) = self.idx(node) else { return (0, 0) };
        let (mut nodes, mut bytes) = (0usize, 0usize);
        // (슬롯, 자식·내용까지 복제하는가)
        let mut stack = vec![(root, deep)];
        while let Some((n, kids)) = stack.pop() {
            nodes += 1;
            bytes += data_bytes(&self.s(n).data);
            if let Some(&c) = self.templates.get(&n) {
                if kids {
                    stack.push((c, true));
                } else {
                    // 얕은 복제도 빈 내용 조각은 만든다
                    nodes += 1;
                }
            }
            if let Some(&sr) = self.shadows.get(&n) {
                if self.shadow_info.get(&sr).is_some_and(|i| i.clonable) {
                    stack.push((sr, true));
                }
            }
            if kids {
                let mut c = self.s(n).first;
                while c != NONE {
                    stack.push((c, true));
                    c = self.s(c).next;
                }
            }
        }
        (nodes, bytes)
    }

    pub fn parent(&self, key: NodeKey) -> Option<NodeKey> {
        let i = self.idx(key)?;
        self.opt_key(self.s(i).parent)
    }

    pub fn first_child(&self, key: NodeKey) -> Option<NodeKey> {
        let i = self.idx(key)?;
        self.opt_key(self.s(i).first)
    }

    pub fn last_child(&self, key: NodeKey) -> Option<NodeKey> {
        let i = self.idx(key)?;
        self.opt_key(self.s(i).last)
    }

    pub fn next_sibling(&self, key: NodeKey) -> Option<NodeKey> {
        let i = self.idx(key)?;
        self.opt_key(self.s(i).next)
    }

    pub fn prev_sibling(&self, key: NodeKey) -> Option<NodeKey> {
        let i = self.idx(key)?;
        self.opt_key(self.s(i).prev)
    }

    pub fn children(&self, key: NodeKey) -> Children<'_> {
        Children { doc: self, cur: self.idx(key).map_or(NONE, |i| self.s(i).first) }
    }

    /// `key`의 자손(자신 제외)을 문서 순서로.
    pub fn descendants(&self, key: NodeKey) -> Descendants<'_> {
        match self.idx(key) {
            Some(i) => Descendants { doc: self, root: i, cur: self.next_preorder(i, i) },
            None => Descendants { doc: self, root: NONE, cur: NONE },
        }
    }

    pub fn element(&self, key: NodeKey) -> Option<&ElementData> {
        match &self.s(self.idx(key)?).data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    /// 글자·주석 노드의 내용, doctype이면 이름.
    pub fn character_data(&self, key: NodeKey) -> Option<&str> {
        match &self.s(self.idx(key)?).data {
            NodeData::Text(t) => Some(t),
            NodeData::Comment(t) => Some(t),
            NodeData::Doctype(t) => Some(t),
            _ => None,
        }
    }

    pub fn text(&self, key: NodeKey) -> Option<&str> {
        match &self.s(self.idx(key)?).data {
            NodeData::Text(t) => Some(t),
            _ => None,
        }
    }

    /// 이름 공간 없는 속성의 값(요소가 아니면 None).
    pub fn attr(&self, key: NodeKey, name: &str) -> Option<&str> {
        self.element(key)?.attr(name)
    }

    pub fn has_attr(&self, key: NodeKey, name: &str) -> bool {
        self.attr(key, name).is_some()
    }

    /// HTML 이름 공간의 요소 `local`인가.
    pub fn is_html(&self, key: NodeKey, local: &LocalName) -> bool {
        self.element(key).is_some_and(|e| e.is_html(local))
    }

    /// 템플릿 요소의 내용 조각.
    pub fn template_contents(&self, key: NodeKey) -> Option<NodeKey> {
        let i = self.idx(key)?;
        self.templates.get(&i).map(|&c| self.key_of(c))
    }

    pub fn mark_bits(&self, key: NodeKey) -> u8 {
        self.idx(key).and_then(|i| self.flags.get(&i).copied()).unwrap_or(0)
    }

    pub fn set_mark(&mut self, key: NodeKey, bit: u8) {
        if let Some(i) = self.idx(key) {
            *self.flags.entry(i).or_insert(0) |= bit;
        }
    }

    pub fn clear_mark(&mut self, key: NodeKey, bit: u8) {
        if let Some(i) = self.idx(key) {
            if let Some(f) = self.flags.get_mut(&i) {
                *f &= !bit;
                if *f == 0 {
                    self.flags.remove(&i);
                }
            }
        }
    }

    /// 문서 요소(루트의 첫 요소 자식).
    pub fn document_element(&self) -> Option<NodeKey> {
        self.children(self.root()).find(|&c| self.kind(c) == Some(NodeKind::Element))
    }

    pub fn head(&self) -> Option<NodeKey> {
        let html = self.document_element()?;
        self.children(html).find(|&c| self.is_html(c, &local_name!("head")))
    }

    pub fn body(&self) -> Option<NodeKey> {
        let html = self.document_element()?;
        self.children(html).find(|&c| self.is_html(c, &local_name!("body")) || self.is_html(c, &local_name!("frameset")))
    }

    /// 연결되어 있는가: 조상을 따라 올라가 문서 루트에 닿는다. shadow root에 닿으면 그 host에서 계속 올라간다
    /// (DOM "connected": shadow-including root가 문서). O(깊이).
    pub fn is_connected(&self, key: NodeKey) -> bool {
        self.shadow_including_root(key) == Some(self.root())
    }

    /// 소유 관계의 꼭대기: 부모 사슬에 더해 template 내용 조각에서 그 template 요소로도 건너뛰어 끝까지 올라간 노드.
    /// 내용 조각 안의 노드와 template 요소는 한 묶음이다(내용의 wrapper가 template보다 먼저 사라지지 않게 JS가 한 그룹으로 쥔다).
    /// 연결된 문서의 template이면 문서 루트다.
    pub fn group_top(&self, key: NodeKey) -> Option<NodeKey> {
        let i = self.idx(key)?;
        Some(self.key_of(self.host_root(i)))
    }

    /// 조상을 끝까지 따라 올라간 꼭대기 노드(자신에게 부모가 없으면 자신).
    pub fn top_of(&self, key: NodeKey) -> Option<NodeKey> {
        let mut i = self.idx(key)?;
        while self.s(i).parent != NONE {
            i = self.s(i).parent;
        }
        Some(self.key_of(i))
    }

    /// DOM의 textContent: 글자·주석 노드는 자기 내용, 요소·조각·문서는 자손 글자 노드를 문서 순서로 이은 것, doctype은 빈 문자열.
    pub fn text_content(&self, key: NodeKey) -> String {
        let mut out = String::new();
        let Some(i) = self.idx(key) else { return out };
        match &self.s(i).data {
            NodeData::Text(t) => {
                out.push_str(t);
                return out;
            }
            NodeData::Comment(t) => {
                out.push_str(t);
                return out;
            }
            NodeData::Doctype(_) => return out,
            _ => {}
        }
        let mut cur = self.next_preorder(i, i);
        while cur != NONE {
            if let NodeData::Text(t) = &self.s(cur).data {
                out.push_str(t);
            }
            cur = self.next_preorder(cur, i);
        }
        out
    }

    /// 문서 순서로 처음 만나는 `id`가 같은 요소.
    pub fn element_by_id(&self, id: &str) -> Option<NodeKey> {
        if id.is_empty() {
            return None;
        }
        self.descendants(self.root()).find(|&k| self.attr(k, "id") == Some(id))
    }

    // ---- 변경(검사 포함) ----

    fn bump(&mut self) {
        self.epoch += 1;
    }

    pub fn create_element(&mut self, ns: Namespace, local: LocalName, attrs: Vec<Attr>) -> NodeKey {
        let i = self.alloc(NodeData::Element(ElementData { ns: ns.clone(), local: local.clone(), attrs: attrs.into_boxed_slice() }));
        if ns == ns!(html) && local == local_name!("template") {
            let c = self.alloc(NodeData::Fragment);
            self.templates.insert(i, c);
            self.hosts.insert(c, i);
        }
        self.key_of(i)
    }

    pub fn create_text(&mut self, text: &str) -> NodeKey {
        let i = self.alloc(NodeData::Text(text.to_owned()));
        self.key_of(i)
    }

    pub fn create_comment(&mut self, text: &str) -> NodeKey {
        let i = self.alloc(NodeData::Comment(text.into()));
        self.key_of(i)
    }

    pub fn create_doctype(&mut self, name: &str) -> NodeKey {
        let i = self.alloc(NodeData::Doctype(name.into()));
        self.key_of(i)
    }

    pub fn create_fragment(&mut self) -> NodeKey {
        let i = self.alloc(NodeData::Fragment);
        self.key_of(i)
    }

    /// DOM의 "ensure pre-insertion validity" 중 이 모델이 표현하는 부분. `mode`가 부모의 지금 자식을 어떻게 볼지 정한다:
    /// 삽입은 그대로, 교체(replace)는 바뀌는 자식을 빼고 보고, 전체 교체(replace all)는 자식이 모두 사라진다고 본다.
    fn check_insert(&self, parent: u32, child: u32, before: u32, mode: CheckMode) -> Result<(), DomError> {
        let replaced = if let CheckMode::Replace(r) = mode { r } else { NONE };
        let pk = self.kind_at(parent);
        if !matches!(pk, NodeKind::Document | NodeKind::Fragment | NodeKind::Element) {
            return Err(DomError::HierarchyRequest);
        }
        // 자식도 template 내용도 없는 노드는 부모 자신일 때만 조상이다(깊은 트리에 잎을 붙일 때 조상 사슬을 훑지 않는다).
        // template은 내용 조각 안으로, shadow host는 자기 shadow tree 안으로 들어가는 순환이 있으므로 항상 호스트를 따라 올라가 본다.
        let cycle = if self.s(child).first == NONE && !self.templates.contains_key(&child) && !self.shadows.contains_key(&child) { child == parent } else { self.is_inclusive_ancestor(child, parent) };
        if cycle {
            return Err(DomError::HierarchyRequest);
        }
        if before != NONE && self.s(before).parent != parent {
            return Err(DomError::NotFound);
        }
        let ck = self.kind_at(child);
        match ck {
            NodeKind::Document => return Err(DomError::HierarchyRequest),
            NodeKind::Text if pk == NodeKind::Document => return Err(DomError::HierarchyRequest),
            NodeKind::Doctype if pk != NodeKind::Document => return Err(DomError::HierarchyRequest),
            _ => {}
        }
        if pk == NodeKind::Document {
            let has_el = |skip: u32| {
                if mode == CheckMode::ReplaceAll {
                    return false;
                }
                let mut c = self.s(parent).first;
                while c != NONE {
                    if c != skip && c != replaced && self.kind_at(c) == NodeKind::Element {
                        return true;
                    }
                    c = self.s(c).next;
                }
                false
            };
            let adds_el = match ck {
                NodeKind::Element => 1,
                NodeKind::Fragment => {
                    let mut n = 0;
                    let mut c = self.s(child).first;
                    while c != NONE {
                        match self.kind_at(c) {
                            NodeKind::Element => n += 1,
                            NodeKind::Text => return Err(DomError::HierarchyRequest),
                            _ => {}
                        }
                        c = self.s(c).next;
                    }
                    n
                }
                _ => 0,
            };
            if adds_el > 1 || (adds_el == 1 && has_el(child)) {
                return Err(DomError::HierarchyRequest);
            }
            // 교체일 때만 보는 순서 규칙: 문서 요소는 doctype 앞에 올 수 없고, doctype은 문서 요소 뒤에 올 수 없다
            if replaced != NONE {
                let doctype_after = |from: u32| {
                    let mut c = self.s(from).next;
                    while c != NONE {
                        if self.kind_at(c) == NodeKind::Doctype {
                            return true;
                        }
                        c = self.s(c).next;
                    }
                    false
                };
                // 바뀌는 자식이 doctype이어도 된다: 거절 사유는 그 뒤에 doctype이 따라오는 경우뿐이다
                if adds_el == 1 && doctype_after(replaced) {
                    return Err(DomError::HierarchyRequest);
                }
                if ck == NodeKind::Doctype {
                    let mut c = self.s(parent).first;
                    while c != NONE {
                        if c != replaced && c != child && self.kind_at(c) == NodeKind::Doctype {
                            return Err(DomError::HierarchyRequest);
                        }
                        c = self.s(c).next;
                    }
                    let mut p = self.s(replaced).prev;
                    while p != NONE {
                        if self.kind_at(p) == NodeKind::Element {
                            return Err(DomError::HierarchyRequest);
                        }
                        p = self.s(p).prev;
                    }
                }
            }
        }
        Ok(())
    }

    /// `parent`의 `before` 앞에 `child`를 넣는다(`before`가 None이면 맨 끝). 조각이면 자식들을 옮기고 조각은 비운다.
    /// 이미 어딘가에 있던 노드는 먼저 떼어 낸다(DOM의 insert).
    pub fn insert_before(&mut self, parent: NodeKey, child: NodeKey, before: Option<NodeKey>) -> Result<(), DomError> {
        let p = self.idx(parent).ok_or(DomError::Stale)?;
        let c = self.idx(child).ok_or(DomError::Stale)?;
        let b = match before {
            Some(k) => self.idx(k).ok_or(DomError::Stale)?,
            None => NONE,
        };
        self.check_insert(p, c, b, CheckMode::Insert)?;
        // 자기 자신 앞에 넣는 경우의 기준은 그 다음 형제로 옮긴다
        let b = if b == c { self.s(c).next } else { b };
        if self.kind_at(c) == NodeKind::Fragment {
            while self.s(c).first != NONE {
                let g = self.s(c).first;
                self.unlink(g);
                self.link(p, g, b);
            }
        } else {
            self.unlink(c);
            self.link(p, c, b);
        }
        self.bump();
        Ok(())
    }

    pub fn append_child(&mut self, parent: NodeKey, child: NodeKey) -> Result<(), DomError> {
        self.insert_before(parent, child, None)
    }

    /// DOM의 "replace": `child`(`parent`의 자식)를 `node`로 바꾼다. 유효성은 교체로 본다(바뀌는 자식은 없는 셈이므로
    /// 문서 요소를 다른 요소로 바꿀 수 있다). 검사에 실패하면 트리를 하나도 바꾸지 않는다.
    /// 기준 노드는 `child`의 다음 형제이고, 그것이 `node`이면 `node`의 다음 형제다.
    pub fn replace_child(&mut self, parent: NodeKey, node: NodeKey, child: NodeKey) -> Result<(), DomError> {
        let p = self.idx(parent).ok_or(DomError::Stale)?;
        let n = self.idx(node).ok_or(DomError::Stale)?;
        let c = self.idx(child).ok_or(DomError::Stale)?;
        if self.s(c).parent != p {
            return Err(DomError::NotFound);
        }
        self.check_insert(p, n, c, CheckMode::Replace(c))?;
        let mut reference = self.s(c).next;
        if reference == n {
            reference = self.s(n).next;
        }
        self.unlink(c);
        if self.kind_at(n) == NodeKind::Fragment {
            while self.s(n).first != NONE {
                let g = self.s(n).first;
                self.unlink(g);
                self.link(p, g, reference);
            }
        } else {
            self.unlink(n);
            self.link(p, n, reference);
        }
        self.bump();
        Ok(())
    }

    /// DOM의 "replace all": `parent`의 자식을 모두 떼고 `node`(조각이면 그 자식들)를 넣는다. 검사에 실패하면 자식을 하나도 떼지 않는다.
    pub fn replace_all(&mut self, parent: NodeKey, node: Option<NodeKey>) -> Result<(), DomError> {
        let p = self.idx(parent).ok_or(DomError::Stale)?;
        let n = match node {
            Some(k) => Some(self.idx(k).ok_or(DomError::Stale)?),
            None => None,
        };
        if let Some(n) = n {
            // 자식이 모두 사라진 뒤의 삽입이므로 부모의 지금 자식(문서 요소 등)은 충돌 상대가 아니다
            self.check_insert(p, n, NONE, CheckMode::ReplaceAll)?;
        } else if !matches!(self.kind_at(p), NodeKind::Document | NodeKind::Fragment | NodeKind::Element) {
            return Err(DomError::HierarchyRequest);
        }
        self.remove_children(parent)?;
        match node {
            Some(k) => self.insert_before(parent, k, None),
            None => Ok(()),
        }
    }

    /// 부모에서 떼어 낸다(분리 노드로 남는다). 부모가 없으면 아무 일도 없다.
    pub fn remove(&mut self, node: NodeKey) -> Result<(), DomError> {
        let i = self.idx(node).ok_or(DomError::Stale)?;
        if self.kind_at(i) == NodeKind::Document {
            return Err(DomError::HierarchyRequest);
        }
        if self.s(i).parent != NONE {
            self.unlink(i);
            self.bump();
        }
        Ok(())
    }

    /// 모든 자식을 뗀다(분리 노드로 남는다).
    pub fn remove_children(&mut self, node: NodeKey) -> Result<(), DomError> {
        let i = self.idx(node).ok_or(DomError::Stale)?;
        let mut any = false;
        while self.s(i).first != NONE {
            let c = self.s(i).first;
            self.unlink(c);
            any = true;
        }
        if any {
            self.bump();
        }
        Ok(())
    }

    pub fn set_attribute(&mut self, el: NodeKey, name: &str, value: &str) -> Result<(), DomError> {
        let i = self.idx(el).ok_or(DomError::Stale)?;
        let html = matches!(&self.s(i).data, NodeData::Element(e) if e.ns == ns!(html));
        let NodeData::Element(e) = &mut self.sm(i).data else { return Err(DomError::HierarchyRequest) };
        let lname = if html { name.to_ascii_lowercase() } else { name.to_owned() };
        // 바이트 장부: 덮어쓰면 옛 값을 빼고 새 값을 더하고, 새 속성이면 이름과 값을 더한다
        let (added, removed);
        if let Some(a) = e.attrs.iter_mut().find(|a| a.ns == ns!() && *a.name == *lname) {
            removed = a.value.len();
            added = value.len();
            a.value = value.into();
        } else {
            let mut v = std::mem::take(&mut e.attrs).into_vec();
            v.push(Attr { ns: ns!(), name: LocalName::from(lname.as_str()), value: value.into() });
            e.attrs = v.into_boxed_slice();
            removed = 0;
            added = lname.len() + value.len();
        }
        self.native_bytes = self.native_bytes + added - removed;
        self.bump();
        Ok(())
    }

    pub fn remove_attribute(&mut self, el: NodeKey, name: &str) -> Result<bool, DomError> {
        let i = self.idx(el).ok_or(DomError::Stale)?;
        let NodeData::Element(e) = &mut self.sm(i).data else { return Err(DomError::HierarchyRequest) };
        let lname = name.to_ascii_lowercase();
        let Some(pos) = e.attrs.iter().position(|a| a.ns == ns!() && (*a.name == *name || *a.name == *lname)) else { return Ok(false) };
        let mut v = std::mem::take(&mut e.attrs).into_vec();
        let gone = v.remove(pos);
        e.attrs = v.into_boxed_slice();
        self.native_bytes -= gone.name.len() + gone.value.len();
        self.bump();
        Ok(true)
    }

    /// 글자·주석 노드의 내용을 바꾼다.
    pub fn set_character_data(&mut self, node: NodeKey, data: &str) -> Result<(), DomError> {
        let i = self.idx(node).ok_or(DomError::Stale)?;
        let old = match &mut self.sm(i).data {
            NodeData::Text(t) => {
                // 옛 할당을 재사용하지 않고 새 내용 크기만큼 새로 잡는다: 비운 노드가 장부에 없는 큰 용량을 쥐고 있지 않게 한다
                let old = t.len();
                *t = data.to_owned();
                old
            }
            NodeData::Comment(t) => {
                let old = t.len();
                *t = data.into();
                old
            }
            _ => return Err(DomError::HierarchyRequest),
        };
        self.native_bytes = self.native_bytes + data.len() - old;
        self.bump();
        Ok(())
    }

    /// DOM의 "clone a node". 복제본은 분리 노드다. 템플릿 내용은 깊은 복제에서만 따라온다.
    pub fn clone_node(&mut self, node: NodeKey, deep: bool) -> Result<NodeKey, DomError> {
        let src = self.idx(node).ok_or(DomError::Stale)?;
        if self.kind_at(src) == NodeKind::Document {
            return Err(DomError::HierarchyRequest);
        }
        // 복제본이 늘리는 노드 수는 복제 시작 때 살아 있던 노드 수를 넘을 수 없다. 넘으면 원본 트리에 순환이 있는 것이므로
        // (검사 있는 연산으로는 만들어지지 않지만 방어한다) 무한히 늘리지 않고 거절한다. 만든 조각은 다음 `sweep`이 거둔다.
        let ceiling = self.live.saturating_mul(2).saturating_add(8);
        let start = self.live;
        let top = self.clone_one(src);
        // 원본 슬롯 -> 복제 슬롯 쌍과 "자식을 복제하는가"를 스택에 두고 차례로 복제한다.
        // 얕은 복제는 맨 위 노드의 자식을 복제하지 않지만, 복제할 수 있는 shadow root는 얕은 복제에서도 통째로 따라온다.
        let mut stack = vec![(src, top, deep)];
        while let Some((from, to, kids)) = stack.pop() {
            if kids {
                if let (Some(&tc_from), Some(&tc_to)) = (self.templates.get(&from), self.templates.get(&to)) {
                    stack.push((tc_from, tc_to, true));
                }
            }
            if let Some(&sr_from) = self.shadows.get(&from) {
                let info = self.shadow_info.get(&sr_from).copied();
                if let Some(info) = info.filter(|i| i.clonable) {
                    if self.live - start > ceiling {
                        return Err(DomError::HierarchyRequest);
                    }
                    if let Some(sr_to) = self.attach_shadow_slot(to, info) {
                        stack.push((sr_from, sr_to, true));
                    }
                }
            }
            if !kids {
                continue;
            }
            let mut c = self.s(from).first;
            while c != NONE {
                if self.live - start > ceiling {
                    return Err(DomError::HierarchyRequest);
                }
                let copy = self.clone_one(c);
                self.link(to, copy, NONE);
                stack.push((c, copy, true));
                c = self.s(c).next;
            }
        }
        self.bump();
        Ok(self.key_of(top))
    }

    fn clone_one(&mut self, i: u32) -> u32 {
        let data = match &self.s(i).data {
            NodeData::Element(e) => NodeData::Element(e.clone()),
            NodeData::Text(t) => NodeData::Text(t.clone()),
            NodeData::Comment(t) => NodeData::Comment(t.clone()),
            NodeData::Doctype(t) => NodeData::Doctype(t.clone()),
            NodeData::Fragment => NodeData::Fragment,
            NodeData::Document | NodeData::Free { .. } => unreachable!("clone of a document or free slot"),
        };
        let is_template = matches!(&data, NodeData::Element(e) if e.is_html(&local_name!("template")));
        let n = self.alloc(data);
        if is_template {
            let c = self.alloc(NodeData::Fragment);
            self.templates.insert(n, c);
            self.hosts.insert(c, n);
        }
        // HTML: 스크립트의 복제 단계는 "already started"를 그대로 옮긴다(복제본이 다시 실행되지 않는다). 파서가 만든 표지는 옮기지 않는다.
        if self.flags.get(&i).is_some_and(|f| f & mark::SCRIPT_STARTED != 0) {
            self.flags.insert(n, mark::SCRIPT_STARTED);
        }
        n
    }

    // ---- 파서 연결부가 쓰는 검사 없는 연산(파서가 트리 규칙을 보장한다) ----

    pub(crate) fn raw_append_text(&mut self, parent: NodeKey, text: &str) {
        let Some(p) = self.idx(parent) else { return };
        let last = self.s(p).last;
        if last != NONE {
            if let NodeData::Text(t) = &mut self.sm(last).data {
                t.push_str(text);
                self.native_bytes += text.len();
                self.bump();
                return;
            }
        }
        let n = self.alloc(NodeData::Text(text.to_owned()));
        self.link(p, n, NONE);
        self.bump();
    }

    pub(crate) fn raw_insert_text_before(&mut self, sibling: NodeKey, text: &str) {
        let Some(s) = self.idx(sibling) else { return };
        let p = self.s(s).parent;
        if p == NONE {
            return;
        }
        let prev = self.s(s).prev;
        if prev != NONE {
            if let NodeData::Text(t) = &mut self.sm(prev).data {
                t.push_str(text);
                self.native_bytes += text.len();
                self.bump();
                return;
            }
        }
        let n = self.alloc(NodeData::Text(text.to_owned()));
        self.link(p, n, s);
        self.bump();
    }

    pub(crate) fn raw_append(&mut self, parent: NodeKey, child: NodeKey) {
        let (Some(p), Some(c)) = (self.idx(parent), self.idx(child)) else { return };
        self.unlink(c);
        self.link(p, c, NONE);
        self.bump();
    }

    pub(crate) fn raw_insert_before(&mut self, sibling: NodeKey, node: NodeKey) {
        let (Some(s), Some(c)) = (self.idx(sibling), self.idx(node)) else { return };
        let p = self.s(s).parent;
        if p == NONE || s == c {
            return;
        }
        self.unlink(c);
        self.link(p, c, s);
        self.bump();
    }

    pub(crate) fn raw_reparent_children(&mut self, from: NodeKey, to: NodeKey) {
        let (Some(f), Some(t)) = (self.idx(from), self.idx(to)) else { return };
        while self.s(f).first != NONE {
            let c = self.s(f).first;
            self.unlink(c);
            self.link(t, c, NONE);
        }
        self.bump();
    }

    pub(crate) fn raw_add_attrs_if_missing(&mut self, el: NodeKey, attrs: Vec<Attr>) {
        let Some(i) = self.idx(el) else { return };
        let NodeData::Element(e) = &mut self.sm(i).data else { return };
        let mut v = std::mem::take(&mut e.attrs).into_vec();
        let before: usize = v.iter().map(|a| a.name.len() + a.value.len()).sum();
        if v.len() + attrs.len() <= 16 {
            for a in attrs {
                if !v.iter().any(|x| x.ns == a.ns && x.name == a.name) {
                    v.push(a);
                }
            }
        } else {
            // 속성이 많은 요소에 속성이 많은 태그가 겹쳐도 합치는 비용이 제곱으로 늘지 않게 해시로 거른다:
            // 새 속성의 이름을 집합에 담고 기존 속성을 한 번 훑으며 겹치는 이름을 지운다(복제 없이 빌린 참조만 쓴다)
            let mut keep = vec![true; attrs.len()];
            {
                let mut first: HashMap<(&Namespace, &LocalName), usize> = HashMap::with_capacity(attrs.len());
                for (i, a) in attrs.iter().enumerate() {
                    // 새 속성들끼리 겹치면 앞의 것이 이긴다
                    if first.contains_key(&(&a.ns, &a.name)) {
                        keep[i] = false;
                    } else {
                        first.insert((&a.ns, &a.name), i);
                    }
                }
                for x in v.iter() {
                    if let Some(&i) = first.get(&(&x.ns, &x.name)) {
                        keep[i] = false;
                    }
                }
            }
            v.extend(attrs.into_iter().zip(keep).filter_map(|(a, k)| k.then_some(a)));
        }
        let after: usize = v.iter().map(|a| a.name.len() + a.value.len()).sum();
        e.attrs = v.into_boxed_slice();
        self.native_bytes = self.native_bytes + after - before;
        self.bump();
    }

    pub(crate) fn raw_detach(&mut self, node: NodeKey) {
        if let Some(i) = self.idx(node) {
            if self.s(i).parent != NONE {
                self.unlink(i);
                self.bump();
            }
        }
    }

    /// 파서가 끝난 뒤 글자 노드의 남는 용량을 돌려준다.
    pub(crate) fn shrink(&mut self) {
        for s in self.slots.iter_mut() {
            if let NodeData::Text(t) = &mut s.data {
                t.shrink_to_fit();
            }
        }
    }

    // ---- 회수(추적 표시·정리) ----

    /// 루트에서 닿는 노드만 남기고 나머지(분리 subtree 포함)를 회수한다.
    ///
    /// 루트는 연결된 문서 트리와 `extra_roots`다. 추가 루트마다 꼭대기 조상까지 올라간 뒤 그 아래 전체를 표시한다
    /// (자식이 부모를 붙잡는 DOM 의미 그대로: 분리 subtree 안의 노드 하나만 JS가 쥐고 있어도 그 subtree 전체가 산다).
    /// 템플릿 내용 조각은 템플릿 요소에서 이어진다(내용 조각 안의 노드를 쥐면 template 요소와 그 트리도 산다).
    /// 이 문서에 살아 있는 파서(`HtmlParser`)가 있으면 그것이 쥔 핸들(열린 요소·서식 목록·head/form 포인터)도 자동으로 루트다:
    /// 멈춘 파서가 해제된 노드를 만나지 않는다.
    /// 회수된 슬롯의 세대가 오르므로 낡은 키는 `contains`에서 거짓이 된다.
    /// 안전 지점에서만 불러야 한다(GC 콜백 안에서 부르지 않는다: 설계 3.2 (f)).
    pub fn sweep(&mut self, extra_roots: &[NodeKey]) -> SweepStats {
        let mut marked = vec![false; self.slots.len()];
        let mut stack: Vec<u32> = Vec::new();
        let mut tops: Vec<u32> = vec![0];
        // 살아 있는 파서가 쥔 핸들은 호출자가 넘기지 않아도 루트다(멈춰 있는 파서가 해제된 노드를 만나지 않게)
        let pinned: Vec<NodeKey> = self.pinned.clone();
        for &k in extra_roots.iter().chain(pinned.iter()) {
            if let Some(i) = self.idx(k) {
                tops.push(self.host_root(i));
            }
        }
        for t in tops {
            if marked[t as usize] {
                continue;
            }
            stack.push(t);
            while let Some(n) = stack.pop() {
                if marked[n as usize] {
                    continue;
                }
                marked[n as usize] = true;
                if let Some(&c) = self.templates.get(&n) {
                    stack.push(c);
                }
                if let Some(&sr) = self.shadows.get(&n) {
                    stack.push(sr);
                }
                let mut c = self.s(n).first;
                while c != NONE {
                    stack.push(c);
                    c = self.s(c).next;
                }
            }
        }
        let mut freed = 0;
        let mut freed_bytes = 0usize;
        for i in 0..self.slots.len() {
            if marked[i] || matches!(self.slots[i].data, NodeData::Free { .. }) {
                continue;
            }
            let head = self.free_head;
            let s = &mut self.slots[i];
            freed_bytes += data_bytes(&s.data);
            s.data = NodeData::Free { next: head };
            s.gen = s.gen.wrapping_add(1);
            s.parent = NONE;
            s.first = NONE;
            s.last = NONE;
            s.prev = NONE;
            s.next = NONE;
            self.free_head = i as u32;
            if let Some(c) = self.templates.remove(&(i as u32)) {
                self.hosts.remove(&c);
            }
            if let Some(sr) = self.shadows.remove(&(i as u32)) {
                self.hosts.remove(&sr);
                self.shadow_info.remove(&sr);
            }
            self.shadow_info.remove(&(i as u32));
            self.manual_slots.remove(&(i as u32));
            self.flags.remove(&(i as u32));
            freed += 1;
        }
        self.live -= freed;
        self.native_bytes -= freed_bytes;
        SweepStats { freed, live: self.live }
    }

    /// 파서가 쥔 핸들 목록을 새로 적는다(이전 목록은 버린다). 파서 구동기만 부른다.
    pub(crate) fn set_pinned(&mut self, keys: Vec<NodeKey>) {
        self.pinned = keys;
    }

    /// 대략의 메모리 사용(슬롯 배열, 글자, 속성의 힙).
    pub fn memory(&self) -> MemoryStats {
        let mut m = MemoryStats { live_nodes: self.live, slot_capacity: self.slots.len(), slot_bytes: self.slots.bytes(), ..Default::default() };
        for s in self.slots.iter() {
            match &s.data {
                NodeData::Text(t) => m.text_bytes += t.capacity(),
                NodeData::Comment(t) | NodeData::Doctype(t) => m.text_bytes += t.len(),
                NodeData::Element(e) => {
                    m.attr_bytes += e.attrs.len() * std::mem::size_of::<Attr>();
                    m.attr_bytes += e.attrs.iter().map(|a| a.value.len()).sum::<usize>();
                }
                _ => {}
            }
        }
        m
    }
}

pub struct Children<'a> {
    doc: &'a Document,
    cur: u32,
}

impl Iterator for Children<'_> {
    type Item = NodeKey;
    fn next(&mut self) -> Option<NodeKey> {
        if self.cur == NONE {
            return None;
        }
        let k = self.doc.key_of(self.cur);
        self.cur = self.doc.s(self.cur).next;
        Some(k)
    }
}

pub struct Descendants<'a> {
    doc: &'a Document,
    root: u32,
    cur: u32,
}

impl Iterator for Descendants<'_> {
    type Item = NodeKey;
    fn next(&mut self) -> Option<NodeKey> {
        if self.cur == NONE {
            return None;
        }
        let k = self.doc.key_of(self.cur);
        self.cur = self.doc.next_preorder(self.cur, self.root);
        Some(k)
    }
}
