//! JS에 열어 주는 좁은 동기 op. 노드는 항상 숫자 핸들(`NodeKey::pack`)로 오가고 op가 매번 세대와 종류를 검증한다.
//!
//! 오류 규약: 상태 코드(i32)나 음수 핸들로 알린다. 0은 성공, 1 HierarchyRequestError, 2 NotFoundError,
//! 3 낡거나 위조된 핸들, 5 InvalidCharacterError, 7 shadow root를 달 수 없는 요소, 8 이미 shadow root가 있는 요소.
//! 핸들 반환 op에서는 -1이 "없음", -2가 "잘못된 입력", -3이 "작업량 초과"다.
//! 예외 객체(DOMException)는 JS 쪽(`00_idl.js`)이 만든다. Rust op가 JS 오류 클래스를 알 필요가 없도록 하기 위해서다.
use crate::fetchcore::{status_text, Credentials, Dest, FetchFail, FetchSpec, Mode, RedirectMode, Tainting};
use crate::html::{is_valid_name, serialize};
use crate::net::{Cancelable, CancelCell};
use crate::script::{prepare_script, Prepared};
use crate::state::{same_origin_urls, ConsoleEntry, HistEntry, Limit, NavRequest, PostBody, ScriptError, State};
use deno_core::{op2, JsBuffer, OpState, ToJsBuffer};
use std::cell::RefCell;
use std::rc::Rc;
use html5ever::{ns, LocalName, Namespace};
use serde::Serialize;
use tabripple_read_model::dom::{Document, DomError, NodeKey, NodeKind, ShadowInfo, ShadowMode, SlotAssignment};
use tabripple_read_model::parse::{parse_fragment_ctx_into, ParseOptions, StopReason};
use tabripple_read_model::select;
use url::Url;

macro_rules! st {
    ($s:ident) => {
        $s.borrow_mut::<State>()
    };
}

type Json = deno_core::serde_json::Value;

fn opt(k: Option<NodeKey>) -> f64 {
    k.map_or(-1.0, |k| k.pack())
}

fn status(e: DomError) -> i32 {
    match e {
        DomError::Stale => 3,
        DomError::HierarchyRequest => 1,
        DomError::NotFound => 2,
        DomError::InvalidHost => 7,
        DomError::HasShadow => 8,
    }
}

/// 노드를 `add`개 더 만들어도 한도 안인가. 아니면 세션을 끊도록 기록한다.
fn room_for(s: &mut State, add: usize) -> bool {
    if s.doc.live_nodes() + add > s.limits.max_nodes {
        s.trip(Limit::Nodes);
        return false;
    }
    true
}

/// 글자·주석·속성 바이트를 `add`만큼 더 가져도 한도 안인가. 아니면 세션을 끊도록 기록한다.
fn room_bytes(s: &mut State, add: usize) -> bool {
    if s.native_in_use().saturating_add(add) > s.limits.max_native_bytes {
        s.trip(Limit::Memory);
        return false;
    }
    true
}

// ---------------------------------------------------------------- 노드 조회

#[op2(fast)]
pub fn op_tl_kind(state: &mut OpState, h: f64) -> i32 {
    let s = st!(state);
    match s.key(h).and_then(|k| s.doc.kind(k)) {
        Some(NodeKind::Element) => 1,
        Some(NodeKind::Text) => 3,
        Some(NodeKind::Comment) => 8,
        Some(NodeKind::Document) => 9,
        Some(NodeKind::Doctype) => 10,
        Some(NodeKind::Fragment) => 11,
        None => 0,
    }
}

/// 요소의 이름 공간 코드: 0 HTML, 1 SVG, 2 MathML, 3 그 밖. 요소가 아니면 -1.
#[op2(fast)]
pub fn op_tl_ns(state: &mut OpState, h: f64) -> i32 {
    let s = st!(state);
    let Some(e) = s.key(h).and_then(|k| s.doc.element(k)) else { return -1 };
    if e.ns == ns!(html) {
        0
    } else if e.ns == ns!(svg) {
        1
    } else if e.ns == ns!(mathml) {
        2
    } else {
        3
    }
}

/// 요소의 이름 공간 URI. 이름 공간이 없는 요소(createElementNS(null, ...))는 내부 표지 문자열이다.
#[op2]
#[string]
pub fn op_tl_ns_uri(state: &mut OpState, h: f64) -> String {
    let s = st!(state);
    s.key(h).and_then(|k| s.doc.element(k)).map(|e| e.ns.to_string()).unwrap_or_default()
}

/// 운영체제 난수 `n`바이트(최대 65,536).
#[op2]
#[serde]
pub fn op_tl_random(n: f64) -> Vec<u8> {
    let n = if n.is_finite() { (n as usize).min(65_536) } else { 0 };
    let mut buf = vec![0u8; n];
    if getrandom::getrandom(&mut buf).is_err() {
        // 난수를 얻지 못하면 예측 가능한 값을 돌려주지 않고 실패시킨다
        panic!("operating system random source unavailable");
    }
    buf
}

#[op2]
#[string]
pub fn op_tl_local(state: &mut OpState, h: f64) -> String {
    let s = st!(state);
    s.key(h).and_then(|k| s.doc.element(k)).map(|e| e.local.to_string()).unwrap_or_default()
}

#[op2(fast)]
pub fn op_tl_top(state: &mut OpState, h: f64) -> f64 {
    let s = st!(state);
    opt(s.key(h).and_then(|k| s.doc.top_of(k)))
}

/// 0 parent, 1 first child, 2 last child, 3 next sibling, 4 previous sibling.
#[op2(fast)]
pub fn op_tl_rel(state: &mut OpState, h: f64, which: i32) -> f64 {
    let s = st!(state);
    let Some(k) = s.key(h) else { return -1.0 };
    opt(match which {
        0 => s.doc.parent(k),
        1 => s.doc.first_child(k),
        2 => s.doc.last_child(k),
        3 => s.doc.next_sibling(k),
        _ => s.doc.prev_sibling(k),
    })
}

#[op2]
#[serde]
pub fn op_tl_children(state: &mut OpState, h: f64, elements_only: bool) -> Vec<f64> {
    let s = st!(state);
    let Some(k) = s.key(h) else { return Vec::new() };
    s.doc.children(k).filter(|&c| !elements_only || s.doc.kind(c) == Some(NodeKind::Element)).map(|c| c.pack()).collect()
}

#[op2]
#[serde]
pub fn op_tl_ancestors(state: &mut OpState, h: f64) -> Vec<f64> {
    let s = st!(state);
    let mut out = Vec::new();
    let mut cur = s.key(h).and_then(|k| s.doc.parent(k));
    while let Some(p) = cur {
        out.push(p.pack());
        cur = s.doc.parent(p);
    }
    out
}

#[op2(fast)]
pub fn op_tl_is_connected(state: &mut OpState, h: f64) -> bool {
    let s = st!(state);
    s.key(h).is_some_and(|k| s.doc.is_connected(k))
}

/// `a`가 `b`의 포함 조상(자신 포함)인가.
#[op2(fast)]
pub fn op_tl_contains(state: &mut OpState, a: f64, b: f64) -> bool {
    let s = st!(state);
    let (Some(a), Some(mut cur)) = (s.key(a), s.key(b)) else { return false };
    loop {
        if cur == a {
            return true;
        }
        match s.doc.parent(cur) {
            Some(p) => cur = p,
            None => return false,
        }
    }
}

/// JS가 한 선형 훑기의 작업량을 장부에 올린다(`Limits::max_work`). 넘으면 세션이 끊긴다.
#[op2(fast)]
pub fn op_tl_charge_work(state: &mut OpState, units: f64) {
    let n = if units.is_finite() && units > 0.0 { units as u64 } else { 0 };
    st!(state).charge_work(n);
}

/// `hs` 가운데 `root`의 포함 후손(자신 포함)인 것의 위치(색인)를 돌려준다. 부모 사슬을 오른 걸음 수를 작업량으로 올린다.
/// live range가 달린 컨테이너를 한 번에 거르는 데 쓴다(핸들마다 op를 부르지 않는다).
#[op2]
#[serde]
pub fn op_tl_within(state: &mut OpState, root: f64, #[serde] hs: Vec<f64>) -> Vec<f64> {
    let s = st!(state);
    let Some(root) = s.key(root) else { return Vec::new() };
    let mut out = Vec::new();
    let mut steps = hs.len() as u64;
    for (i, h) in hs.into_iter().enumerate() {
        let Some(mut cur) = s.key(h) else { continue };
        loop {
            if cur == root {
                out.push(i as f64);
                break;
            }
            steps += 1;
            match s.doc.parent(cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
    }
    s.charge_work(steps);
    out
}

/// 소유 관계의 꼭대기 핸들: 부모 사슬에 template 내용 조각 -> template 요소 연결을 더해 끝까지 올라간 노드(낡은 핸들은 -1).
/// wrapper 그룹의 키이며, `getRootNode`가 쓰는 `op_tl_top`(DOM 루트)과 다르다.
#[op2(fast)]
pub fn op_tl_group_top(state: &mut OpState, h: f64) -> f64 {
    let s = st!(state);
    opt(s.key(h).and_then(|k| s.doc.group_top(k)))
}

/// 각 핸들의 소유 관계 꼭대기 핸들(낡은 핸들은 -1). 안전 지점의 재그룹이 한 번에 묻는다.
#[op2]
#[serde]
pub fn op_tl_tops(state: &mut OpState, #[serde] hs: Vec<f64>) -> Vec<f64> {
    let s = st!(state);
    hs.into_iter().map(|h| opt(s.key(h).and_then(|k| s.doc.group_top(k)))).collect()
}

/// DOM의 compareDocumentPosition: `b`가 `a`에 대해 갖는 위치 비트.
#[op2(fast)]
pub fn op_tl_cmp(state: &mut OpState, a: f64, b: f64) -> i32 {
    let s = st!(state);
    let (Some(a), Some(b)) = (s.key(a), s.key(b)) else { return 0 };
    if a == b {
        return 0;
    }
    let chain = |k: NodeKey| {
        let mut v = vec![k];
        let mut cur = k;
        while let Some(p) = s.doc.parent(cur) {
            v.push(p);
            cur = p;
        }
        v.reverse();
        v
    };
    let (ca, cb) = (chain(a), chain(b));
    if ca[0] != cb[0] {
        // 연결되지 않은 서로 다른 트리: 구현 의존이지만 한 쌍에 대해 항상 같은 쪽
        let a_first = ca[0].slot() < cb[0].slot();
        return 1 | 32 | if a_first { 4 } else { 2 };
    }
    let mut i = 0;
    while i < ca.len() && i < cb.len() && ca[i] == cb[i] {
        i += 1;
    }
    if i == ca.len() {
        return 16 | 4; // b가 a 안에 있다
    }
    if i == cb.len() {
        return 8 | 2; // b가 a를 품는다
    }
    let mut cur = s.doc.next_sibling(ca[i]);
    while let Some(c) = cur {
        if c == cb[i] {
            return 4;
        }
        cur = s.doc.next_sibling(c);
    }
    2
}

#[op2(fast)]
pub fn op_tl_epoch(state: &mut OpState) -> f64 {
    st!(state).doc.epoch() as f64
}

/// 0 documentElement, 1 head, 2 body, 3 doctype.
#[op2(fast)]
pub fn op_tl_doc_part(state: &mut OpState, which: i32) -> f64 {
    let s = st!(state);
    opt(match which {
        0 => s.doc.document_element(),
        1 => s.doc.head(),
        2 => s.doc.body(),
        _ => s.doc.children(s.doc.root()).find(|&c| s.doc.kind(c) == Some(NodeKind::Doctype)),
    })
}

#[op2(fast)]
pub fn op_tl_template_content(state: &mut OpState, h: f64) -> f64 {
    let s = st!(state);
    opt(s.key(h).and_then(|k| s.doc.template_contents(k)))
}

// ---------------------------------------------------------------- Shadow DOM

/// shadow root 플래그 비트(`op_tl_attach_shadow`의 `flags`와 `op_tl_shadow_info`의 순서).
const SHADOW_CLOSED: i32 = 1;
const SHADOW_MANUAL: i32 = 2;
const SHADOW_DELEGATES: i32 = 4;
const SHADOW_CLONABLE: i32 = 8;
const SHADOW_SERIALIZABLE: i32 = 16;

/// `host`에 shadow root를 단다. 핸들(0 이상)을 돌려주고, 달 수 없는 요소는 -1, 이미 있으면 -2, 노드 한도는 -3, 낡은 핸들은 -4다.
#[op2(fast)]
pub fn op_tl_attach_shadow(state: &mut OpState, host: f64, flags: i32) -> f64 {
    let s = st!(state);
    let Some(k) = s.key(host) else { return -4.0 };
    if !room_for(s, 1) {
        return -3.0;
    }
    let info = ShadowInfo {
        mode: if flags & SHADOW_CLOSED != 0 { ShadowMode::Closed } else { ShadowMode::Open },
        slot_assignment: if flags & SHADOW_MANUAL != 0 { SlotAssignment::Manual } else { SlotAssignment::Named },
        delegates_focus: flags & SHADOW_DELEGATES != 0,
        clonable: flags & SHADOW_CLONABLE != 0,
        serializable: flags & SHADOW_SERIALIZABLE != 0,
        declarative: false,
    };
    match s.doc.attach_shadow(k, info) {
        Ok(sr) => sr.pack(),
        Err(DomError::InvalidHost) => -1.0,
        Err(DomError::HasShadow) => -2.0,
        Err(_) => -4.0,
    }
}

/// 요소의 shadow root(모드와 상관없이) 핸들. 없으면 -1. 페이지에 보이는 `shadowRoot`는 열린 것만이므로 JS가 모드를 거른다.
#[op2(fast)]
pub fn op_tl_shadow_root(state: &mut OpState, host: f64) -> f64 {
    let s = st!(state);
    opt(s.key(host).and_then(|k| s.doc.shadow_root(k)))
}

/// shadow root의 정보 `[host, 닫힘(0·1), 수동 배정(0·1), delegatesFocus, clonable, serializable, 선언적]`. shadow root가 아니면 빈 목록.
#[op2]
#[serde]
pub fn op_tl_shadow_info(state: &mut OpState, h: f64) -> Vec<f64> {
    let s = st!(state);
    let Some(k) = s.key(h) else { return Vec::new() };
    let (Some(info), Some(host)) = (s.doc.shadow_info(k), s.doc.shadow_host(k)) else { return Vec::new() };
    let b = |v: bool| f64::from(u8::from(v));
    vec![host.pack(), b(info.mode == ShadowMode::Closed), b(info.slot_assignment == SlotAssignment::Manual), b(info.delegates_focus), b(info.clonable), b(info.serializable), b(info.declarative)]
}

/// 슬롯에 배정된 노드(`flatten`이면 슬롯이 나오면 펼친 것).
#[op2]
#[serde]
pub fn op_tl_assigned_nodes(state: &mut OpState, h: f64, flatten: bool) -> Vec<f64> {
    let s = st!(state);
    let Some(k) = s.key(h) else { return Vec::new() };
    let list = if flatten { s.doc.flattened_assigned_nodes(k) } else { s.doc.assigned_nodes(k) };
    list.into_iter().map(|n| n.pack()).collect()
}

/// 노드가 배정된 슬롯 핸들. 없으면 -1.
#[op2(fast)]
pub fn op_tl_assigned_slot(state: &mut OpState, h: f64) -> f64 {
    let s = st!(state);
    opt(s.key(h).and_then(|k| s.doc.assigned_slot(k)))
}

/// shadow root 안의 슬롯마다 `[슬롯, 배정된 노드…]`(트리 순서). `slotchange` 판정이 전후를 비교한다.
#[op2]
#[serde]
pub fn op_tl_slot_map(state: &mut OpState, root: f64) -> Vec<Vec<f64>> {
    let s = st!(state);
    let Some(k) = s.key(root) else { return Vec::new() };
    s.doc
        .slot_assignments(k)
        .into_iter()
        .map(|(slot, nodes)| std::iter::once(slot).chain(nodes).map(|n| n.pack()).collect())
        .collect()
}

/// `slot.assign(...nodes)`: 상태 코드(0 성공, 1 슬롯이 아님, 3 낡은 핸들).
#[op2]
pub fn op_tl_slot_assign(state: &mut OpState, slot: f64, #[serde] nodes: Vec<f64>) -> i32 {
    let s = st!(state);
    let Some(sk) = s.key(slot) else { return 3 };
    let mut keys = Vec::with_capacity(nodes.len());
    for n in nodes {
        match s.key(n) {
            Some(k) => keys.push(k),
            None => return 3,
        }
    }
    match s.doc.assign_manually(sk, &keys) {
        Ok(()) => 0,
        Err(e) => status(e),
    }
}

/// DOM의 event path(노드 부분): 칸마다 `[노드, shadow-adjusted target(없으면 -1), 닫힌 트리의 루트(0·1), 닫힌 트리의 슬롯(0·1)]`.
#[op2]
#[serde]
pub fn op_tl_event_path(state: &mut OpState, h: f64, composed: bool) -> Vec<f64> {
    let s = st!(state);
    let Some(k) = s.key(h) else { return Vec::new() };
    let b = |v: bool| f64::from(u8::from(v));
    s.doc.event_path(k, composed).into_iter().flat_map(|e| [e.node.pack(), opt(e.adjusted), b(e.root_of_closed_tree), b(e.slot_in_closed_tree)]).collect()
}

/// DOM `getRootNode({ composed: true })`: shadow-including root.
#[op2(fast)]
pub fn op_tl_top_composed(state: &mut OpState, h: f64) -> f64 {
    let s = st!(state);
    opt(s.key(h).and_then(|k| s.doc.shadow_including_root(k)))
}

// ---------------------------------------------------------------- 글자

/// 요소·조각·문서의 textContent(자손 글자 이음). 글자·주석 노드는 자기 내용.
#[op2]
#[string]
pub fn op_tl_text_content(state: &mut OpState, h: f64) -> String {
    let s = st!(state);
    s.key(h).map(|k| s.doc.text_content(k)).unwrap_or_default()
}

/// 글자·주석·doctype 노드의 데이터.
#[op2]
#[string]
pub fn op_tl_data_get(state: &mut OpState, h: f64) -> String {
    let s = st!(state);
    s.key(h).and_then(|k| s.doc.character_data(k)).unwrap_or_default().to_owned()
}

#[op2(fast)]
pub fn op_tl_data_set(state: &mut OpState, h: f64, #[string] data: &str) -> i32 {
    let s = st!(state);
    let Some(k) = s.key(h) else { return 3 };
    // 바뀌는 만큼만 센다: 옛 데이터는 이 호출로 사라진다
    let old = s.doc.character_data(k).map_or(0, str::len);
    if !room_bytes(s, data.len().saturating_sub(old)) {
        return 6;
    }
    match s.doc.set_character_data(k, data) {
        Ok(()) => 0,
        Err(e) => status(e),
    }
}

/// textContent 대입: 자식을 모두 떼고 비어 있지 않으면 글자 노드 하나를 넣는다. 새 글자 노드의 핸들(없으면 -1)을 돌려준다.
#[op2(fast)]
pub fn op_tl_set_text_content(state: &mut OpState, h: f64, #[string] text: &str) -> f64 {
    let s = st!(state);
    let Some(k) = s.key(h) else { return -3.0 };
    if !matches!(s.doc.kind(k), Some(NodeKind::Element | NodeKind::Fragment)) {
        return -3.0;
    }
    if !text.is_empty() && !(room_for(s, 1) && room_bytes(s, text.len())) {
        return -3.0;
    }
    let target = s.doc.template_contents(k).unwrap_or(k);
    let _ = s.doc.remove_children(target);
    if text.is_empty() {
        return -1.0;
    }
    let t = s.doc.create_text(text);
    let _ = s.doc.append_child(target, t);
    t.pack()
}

// ---------------------------------------------------------------- 변경

/// 이름 공간 문자열을 요소 이름 공간으로. 빈 문자열은 HTML.
fn element_ns(ns_str: &str) -> Namespace {
    if ns_str.is_empty() {
        ns!(html)
    } else {
        Namespace::from(ns_str)
    }
}

/// 요소를 만든다. 이름이 올바르지 않으면 -2, 노드 한도를 넘으면 -3.
#[op2(fast)]
pub fn op_tl_create_element(state: &mut OpState, #[string] ns_str: &str, #[string] local: &str) -> f64 {
    let s = st!(state);
    if !is_valid_name(local) {
        return -2.0;
    }
    let extra = if ns_str.is_empty() && local == "template" { 2 } else { 1 };
    if !room_for(s, extra) {
        return -3.0;
    }
    let k = s.doc.create_element(element_ns(ns_str), LocalName::from(local), Vec::new());
    // HTML 4.12.1: createElement로 만든 스크립트는 "force async"가 켜진 채 시작한다
    if ns_str.is_empty() && local == "script" {
        s.doc.set_mark(k, tabripple_read_model::dom::mark::FORCE_ASYNC);
    }
    k.pack()
}

/// 3 글자, 4 주석, 5 조각(데이터는 앞의 둘만 쓴다).
#[op2(fast)]
pub fn op_tl_create_data(state: &mut OpState, kind: i32, #[string] data: &str) -> f64 {
    let s = st!(state);
    let bytes = if kind == 3 || kind == 4 { data.len() } else { 0 };
    if !(room_for(s, 1) && room_bytes(s, bytes)) {
        return -3.0;
    }
    match kind {
        3 => s.doc.create_text(data).pack(),
        4 => s.doc.create_comment(data).pack(),
        5 => s.doc.create_fragment().pack(),
        _ => -2.0,
    }
}

#[op2(fast)]
pub fn op_tl_clone(state: &mut OpState, h: f64, deep: bool) -> f64 {
    let s = st!(state);
    let Some(k) = s.key(h) else { return -3.0 };
    // 할당하기 전에 복제본이 늘릴 노드 수와 바이트를 세어 한도를 넘으면 만들지 않는다(-4)
    let (nodes, bytes) = s.doc.clone_cost(k, deep);
    if !(room_for(s, nodes) && room_bytes(s, bytes)) {
        return -4.0;
    }
    match s.doc.clone_node(k, deep) {
        Ok(c) => c.pack(),
        Err(_) => -2.0,
    }
}

#[op2(fast)]
pub fn op_tl_insert(state: &mut OpState, parent: f64, child: f64, before: f64) -> i32 {
    let s = st!(state);
    let (Some(p), Some(c)) = (s.key(parent), s.key(child)) else { return 3 };
    let b = if before < 0.0 {
        None
    } else {
        match s.key(before) {
            Some(b) => Some(b),
            None => return 3,
        }
    };
    let roots = script_roots(s, c);
    // template 요소에 넣는 것은 내용 조각에 넣는 것이다(DOM의 template 단계)
    match s.doc.insert_before(p, c, b) {
        Ok(()) => note_scripts(s, &roots, p),
        Err(e) => status(e),
    }
}

/// 상태 코드: 변경은 성공했고 문서에 연결된 시작 전 스크립트 요소가 생겼다(JS가 `op_tl_take_scripts`로 꺼내 준비한다).
const SCRIPTS_QUEUED: i32 = 16;

/// 넣기 전에 훑을 뿌리들: 조각이면 그 자식들(넣고 나면 조각은 비므로), 아니면 노드 자신. 스크립트를 찾지 않는 세션에서는 빈 목록이다.
fn script_roots(s: &State, c: NodeKey) -> Vec<NodeKey> {
    if !s.script_hook {
        return Vec::new();
    }
    if s.doc.kind(c) == Some(NodeKind::Fragment) {
        s.doc.children(c).collect()
    } else {
        vec![c]
    }
}

/// 아직 시작하지 않은 HTML 이름 공간의 script 요소인가.
fn is_unstarted_script(s: &State, k: NodeKey) -> bool {
    s.doc.is_html(k, &html5ever::local_name!("script")) && s.doc.mark_bits(k) & tabripple_read_model::dom::mark::SCRIPT_STARTED == 0
}

/// 연결된 부모 아래로 들어온 하위 트리에서 시작 전 HTML 스크립트를 모아 큐에 넣는다. 성공 상태(0) 또는 `SCRIPTS_QUEUED`.
fn note_scripts(s: &mut State, roots: &[NodeKey], parent: NodeKey) -> i32 {
    if roots.is_empty() || !s.doc.is_connected(parent) {
        return 0;
    }
    let mut found = Vec::new();
    for &r in roots {
        for k in std::iter::once(r).chain(s.doc.descendants(r)) {
            if is_unstarted_script(s, k) {
                found.push(k);
            }
        }
    }
    // HTML "script element": 연결된 시작 전 script 요소에 노드가 들어가면(children changed) 그 요소도 준비한다(`script.text = ...`·appendChild(글자))
    if is_unstarted_script(s, parent) {
        found.push(parent);
    }
    if found.is_empty() {
        return 0;
    }
    s.script_queue.extend(found);
    SCRIPTS_QUEUED
}

#[op2(fast)]
pub fn op_tl_remove(state: &mut OpState, child: f64) -> i32 {
    let s = st!(state);
    let Some(c) = s.key(child) else { return 3 };
    match s.doc.remove(c) {
        Ok(()) => 0,
        Err(e) => status(e),
    }
}

/// DOM의 replace: `child`를 `node`로 바꾼다. 검사에 실패하면 트리를 바꾸지 않고 상태 코드를 돌려준다.
#[op2(fast)]
pub fn op_tl_replace_child(state: &mut OpState, parent: f64, node: f64, child: f64) -> i32 {
    let s = st!(state);
    let (Some(p), Some(n), Some(c)) = (s.key(parent), s.key(node), s.key(child)) else { return 3 };
    let roots = script_roots(s, n);
    match s.doc.replace_child(p, n, c) {
        Ok(()) => note_scripts(s, &roots, p),
        Err(e) => status(e),
    }
}

/// DOM의 replace all: 자식을 모두 떼고 `node`(-1이면 없음)를 넣는다. 검사에 실패하면 자식을 떼지 않고 상태 코드를 돌려준다.
#[op2(fast)]
pub fn op_tl_replace_all(state: &mut OpState, parent: f64, node: f64) -> i32 {
    let s = st!(state);
    let Some(p) = s.key(parent) else { return 3 };
    let n = if node < 0.0 {
        None
    } else {
        match s.key(node) {
            Some(n) => Some(n),
            None => return 3,
        }
    };
    let roots = n.map_or_else(Vec::new, |n| script_roots(s, n));
    match s.doc.replace_all(p, n) {
        Ok(()) => note_scripts(s, &roots, p),
        Err(e) => status(e),
    }
}

/// 모든 자식을 뗀다(분리 노드로 남는다).
#[op2(fast)]
pub fn op_tl_clear(state: &mut OpState, h: f64) -> i32 {
    let s = st!(state);
    let Some(k) = s.key(h) else { return 3 };
    match s.doc.remove_children(k) {
        Ok(()) => 0,
        Err(e) => status(e),
    }
}

// ---------------------------------------------------------------- 속성

#[op2]
#[serde]
pub fn op_tl_attr_get(state: &mut OpState, h: f64, #[string] name: &str) -> Json {
    let s = st!(state);
    let Some(e) = s.key(h).and_then(|k| s.doc.element(k)) else { return Json::Null };
    let lower;
    let name = if e.ns == ns!(html) {
        lower = name.to_ascii_lowercase();
        &lower
    } else {
        name
    };
    e.attr(name).map_or(Json::Null, |v| Json::String(v.to_owned()))
}

#[op2(fast)]
pub fn op_tl_attr_set(state: &mut OpState, h: f64, #[string] name: &str, #[string] value: &str) -> i32 {
    let s = st!(state);
    let Some(k) = s.key(h) else { return 3 };
    if !is_valid_name(name) {
        return 5;
    }
    // 같은 이름이 이미 있으면 옛 값이 사라지고, 없으면 이름과 값이 더해진다
    let (name_len, old) = match s.doc.element(k) {
        Some(e) => {
            let lower = if e.ns == ns!(html) { name.to_ascii_lowercase() } else { name.to_owned() };
            match e.attr(&lower) {
                Some(v) => (0, v.len()),
                None => (lower.len(), 0),
            }
        }
        None => (0, 0),
    };
    if !room_bytes(s, (name_len + value.len()).saturating_sub(old)) {
        return 6;
    }
    // 연결된 script 요소의 `src`가 null이 아닌 값으로 정해지면 post-connection steps로 준비한다(HTML "script element"의 attribute change steps).
    // 이미 시작한 요소는 준비 단계가 걸러 내므로, 여기서는 시작 전인 요소의 `src` 변경(처음 생기든 바뀌든)이 모두 해당한다
    let first_src = s.script_hook && name.eq_ignore_ascii_case("src") && is_unstarted_script(s, k) && s.doc.is_connected(k);
    match s.doc.set_attribute(k, name, value) {
        Ok(()) if first_src => {
            s.script_queue.push(k);
            SCRIPTS_QUEUED
        }
        Ok(()) => 0,
        Err(e) => status(e),
    }
}

#[op2(fast)]
pub fn op_tl_attr_remove(state: &mut OpState, h: f64, #[string] name: &str) -> bool {
    let s = st!(state);
    s.key(h).is_some_and(|k| s.doc.remove_attribute(k, name).unwrap_or(false))
}

#[op2]
#[serde]
pub fn op_tl_attr_names(state: &mut OpState, h: f64) -> Vec<String> {
    let s = st!(state);
    s.key(h).and_then(|k| s.doc.element(k)).map(|e| e.attrs.iter().map(|a| a.name.to_string()).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------- 탐색

/// mode 0 querySelector, 1 querySelectorAll, 2 matches, 3 closest, 4 shadow-including querySelectorAll(custom element 후보 찾기 전용:
/// DOM의 질의는 shadow 경계를 넘지 않는다). 결과 핸들 목록(0 또는 1개, 또는 전부).
/// 첫 값이 -2면 선택자 문법 오류(SyntaxError), -3이면 작업량 초과(QuotaExceededError).
/// 작업량 한도는 모델의 `try_*`가 지킨다: 한도를 다 쓰면 빈 결과가 아니라 -3이다(JS가 QuotaExceededError로 던진다).
#[op2]
#[serde]
pub fn op_tl_query(state: &mut OpState, h: f64, #[string] sel: &str, mode: i32) -> Vec<f64> {
    let s = st!(state);
    let Some(scope) = s.key(h) else { return vec![-3.0] };
    let Ok(selector) = s.selector(sel) else { return vec![-2.0] };
    let doc = &s.doc;
    let found = match mode {
        0 => select::try_query_selector(doc, scope, &selector).map(|k| k.map(|k| vec![k.pack()]).unwrap_or_default()),
        1 => select::try_query_selector_all(doc, scope, &selector).map(|v| v.into_iter().map(|k| k.pack()).collect()),
        2 => select::try_matches(doc, scope, &selector).map(|m| if m { vec![scope.pack()] } else { Vec::new() }),
        4 => select::try_query_selector_all_deep(doc, scope, &selector).map(|v| v.into_iter().map(|k| k.pack()).collect()),
        _ => select::try_closest(doc, scope, &selector).map(|k| k.map(|k| vec![k.pack()]).unwrap_or_default()),
    };
    found.unwrap_or_else(|_| vec![-3.0])
}

#[op2(fast)]
pub fn op_tl_by_id(state: &mut OpState, h: f64, #[string] id: &str) -> f64 {
    let s = st!(state);
    let Some(scope) = s.key(h) else { return -1.0 };
    if id.is_empty() {
        return -1.0;
    }
    opt(s.doc.descendants(scope).find(|&k| s.doc.attr(k, "id") == Some(id)))
}

/// 라이브 컬렉션의 채움 op. mode 0 태그 이름, 1 클래스 이름 목록(공백 구분, 모두 가져야 함), 2 name 속성.
/// 문서 순서의 요소 핸들 목록이다. JS가 문서 epoch로 캐시를 무효화한다.
#[op2]
#[serde]
pub fn op_tl_collect(state: &mut OpState, h: f64, mode: i32, #[string] arg: &str) -> Vec<f64> {
    let s = st!(state);
    let Some(scope) = s.key(h) else { return Vec::new() };
    let doc = &s.doc;
    let els = doc.descendants(scope).filter(|&k| doc.kind(k) == Some(NodeKind::Element));
    match mode {
        0 => {
            let lower = arg.to_ascii_lowercase();
            els.filter(|&k| {
                let e = doc.element(k).expect("element");
                arg == "*" || if e.ns == ns!(html) { *e.local == *lower } else { *e.local == *arg }
            })
            .map(|k| k.pack())
            .collect()
        }
        1 => {
            let want: Vec<&str> = arg.split_ascii_whitespace().collect();
            if want.is_empty() {
                return Vec::new();
            }
            els.filter(|&k| {
                let have = doc.attr(k, "class").unwrap_or("");
                want.iter().all(|w| have.split_ascii_whitespace().any(|c| c == *w))
            })
            .map(|k| k.pack())
            .collect()
        }
        _ => els.filter(|&k| doc.element(k).is_some_and(|e| e.ns == ns!(html)) && doc.attr(k, "name") == Some(arg)).map(|k| k.pack()).collect(),
    }
}

// ---------------------------------------------------------------- 직렬화·조각 파싱

#[op2]
#[string]
pub fn op_tl_html_get(state: &mut OpState, h: f64, outer: bool) -> String {
    let s = st!(state);
    let mut out = String::new();
    if let Some(k) = s.key(h) {
        serialize(&s.doc, k, outer, true, &mut out);
    }
    out
}

/// `ctx`를 맥락 요소로 `html`을 조각 파싱해, 결과 노드들을 자식으로 가진 새 DocumentFragment의 핸들을 돌려준다.
/// 맥락이 요소가 아니면 body로 본다. 노드 한도에 닿으면 -3, 중첩 한도에 닿으면 -2.
/// `declarative`는 `<template shadowrootmode>`를 shadow root로 만드는가: `innerHTML` 계열은 끄고 `setHTMLUnsafe`만 켠다.
#[op2(fast)]
pub fn op_tl_parse_fragment(state: &mut OpState, ctx: f64, #[string] html: &str, declarative: bool) -> f64 {
    let s = st!(state);
    let Some(ck) = s.key(ctx) else { return -3.0 };
    // 맥락 요소의 이름 공간: SVG·MathML 요소가 맥락이면 그 규칙으로 파싱한다. 그 밖(없는 이름 공간 표지 포함)은 HTML이다
    let (context_ns, local) = match s.doc.element(ck) {
        Some(e) if e.ns == ns!(svg) || e.ns == ns!(mathml) => (e.ns.clone(), e.local.to_string()),
        Some(e) => (ns!(html), e.local.to_string()),
        None => (ns!(html), "body".to_owned()),
    };
    // 파서가 맥락 요소에서 읽는 속성은 annotation-xml의 encoding(HTML 통합 지점 판정)뿐이다
    let encoding = if context_ns == ns!(mathml) && local == "annotation-xml" { s.doc.attr(ck, "encoding").map(str::to_owned) } else { None };
    let context_attrs: Vec<(&str, &str)> = encoding.iter().map(|v| ("encoding", v.as_str())).collect();    // 파서가 보는 한도는 문서 전체의 절대 값이다(이미 있는 노드와 바이트 포함): 남은 몫이 아니라 세션 한도를 그대로 넘긴다
    if s.doc.live_nodes() >= s.limits.max_nodes {
        s.trip(Limit::Nodes);
        return -3.0;
    }
    let doc = std::mem::replace(&mut s.doc, Document::new());
    let opts = ParseOptions { max_nodes: s.limits.max_nodes, max_native_bytes: s.limits.max_native_bytes, declarative_shadow: declarative, ..ParseOptions::default() };
    let (doc, root, stopped) = parse_fragment_ctx_into(doc, context_ns, &local, &context_attrs, &opts, html);
    s.doc = doc;
    match stopped {
        Some(StopReason::TooManyNodes) => {
            s.trip(Limit::Nodes);
            return -3.0;
        }
        Some(StopReason::TooMuchData) => {
            s.trip(Limit::Memory);
            return -3.0;
        }
        // 중첩·속성 한도 등 그 밖의 중단은 잘못된 입력으로 알린다(부분 결과를 성공처럼 쓰지 않는다)
        Some(_) => return -2.0,
        None => {}
    }
    let frag = s.doc.create_fragment();
    while let Some(c) = s.doc.first_child(root) {
        let _ = s.doc.append_child(frag, c);
    }
    s.doc.discard(root);
    frag.pack()
}

// ---------------------------------------------------------------- 타이머·task·시계

/// 타이머를 만들고 id를 돌려준다(한도를 넘으면 0이고 세션이 끊긴다).
#[op2(fast)]
pub fn op_tl_timer_add(state: &mut OpState, delay_ms: f64, repeat: bool) -> f64 {
    let s = st!(state);
    let max = s.limits.max_timers;
    let epoch = s.doc.epoch();
    match s.sched.add_timer_at(delay_ms, repeat, max, epoch) {
        Some(id) => id as f64,
        None => {
            s.trip(Limit::Timers);
            0.0
        }
    }
}

#[op2(fast)]
pub fn op_tl_timer_clear(state: &mut OpState, id: f64) {
    if id >= 1.0 && id <= u32::MAX as f64 {
        st!(state).sched.clear_timer(id as u32);
    }
}

#[op2(fast)]
pub fn op_tl_task_post(state: &mut OpState, id: f64) {
    st!(state).sched.post_task(id as u32);
}

/// performance.now(): 세션 시계의 밀리초.
#[op2(fast)]
pub fn op_tl_now(state: &mut OpState) -> f64 {
    st!(state).sched.clock.now_us() as f64 / 1000.0
}

/// MutationObserver 알림 한 바퀴. 한도를 넘으면 세션을 끊고 false.
#[op2(fast)]
pub fn op_tl_observer_round(state: &mut OpState) -> bool {
    let s = st!(state);
    s.observer_rounds += 1;
    if s.observer_rounds > s.limits.max_observer_rounds {
        s.trip(Limit::MutationLoop);
        return false;
    }
    true
}

#[op2(fast)]
pub fn op_tl_trip(state: &mut OpState, kind: i32) {
    st!(state).trip(match kind {
        0 => Limit::Events,
        _ => Limit::Wall,
    });
}

// ---------------------------------------------------------------- console·오류

#[op2(fast)]
pub fn op_tl_console(state: &mut OpState, #[string] level: &str, #[string] text: &str) {
    let s = st!(state);
    if s.console_bytes >= s.limits.max_console_bytes {
        return;
    }
    let room = s.limits.max_console_bytes - s.console_bytes;
    let mut t: String = text.chars().take(room.min(2000)).collect();
    if t.len() < text.len() {
        t.push('…');
    }
    s.console_bytes += t.len();
    s.console.push(ConsoleEntry { level: level.to_owned(), text: t });
}

#[op2(fast)]
pub fn op_tl_script_error(state: &mut OpState, #[string] message: &str, #[string] stack: &str) {
    let s = st!(state);
    if s.errors.len() < s.limits.max_script_errors {
        let cut = |x: &str, n: usize| x.chars().take(n).collect::<String>();
        s.errors.push(ScriptError { message: cut(message, 1000), stack: cut(stack, 2000) });
    }
}

// ---------------------------------------------------------------- 주소·history·이동

#[derive(Serialize)]
pub struct UrlParts {
    href: String,
    protocol: String,
    username: String,
    password: String,
    host: String,
    hostname: String,
    port: String,
    pathname: String,
    search: String,
    hash: String,
    origin: String,
}

fn parts(u: &Url) -> UrlParts {
    UrlParts {
        href: u.as_str().to_owned(),
        protocol: format!("{}:", u.scheme()),
        username: u.username().to_owned(),
        password: u.password().unwrap_or("").to_owned(),
        host: match (u.host_str(), u.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_owned(),
            _ => String::new(),
        },
        hostname: u.host_str().unwrap_or("").to_owned(),
        port: u.port().map(|p| p.to_string()).unwrap_or_default(),
        pathname: u.path().to_owned(),
        search: u.query().filter(|q| !q.is_empty()).map(|q| format!("?{q}")).unwrap_or_default(),
        hash: u.fragment().filter(|f| !f.is_empty()).map(|f| format!("#{f}")).unwrap_or_default(),
        origin: u.origin().ascii_serialization(),
    }
}

/// WHATWG URL 파싱. 실패하면 null. `base`가 있으면 그 기준으로 해석한다(기준이 잘못되면 실패).
#[op2]
#[serde]
pub fn op_tl_url_parse(#[string] input: &str, #[serde] base: Json) -> Json {
    let u = match base.as_str() {
        Some(b) => Url::parse(b).ok().and_then(|b| b.join(input).ok()),
        None => Url::parse(input).ok(),
    };
    u.and_then(|u| deno_core::serde_json::to_value(parts(&u)).ok()).unwrap_or(Json::Null)
}

/// URL 한 구성요소를 대입한 결과 주소. 대입이 거절되면 원래 주소를 그대로 돌려준다.
#[op2]
#[string]
pub fn op_tl_url_set(#[string] href: &str, #[string] part: &str, #[string] value: &str) -> String {
    let Ok(mut u) = Url::parse(href) else { return href.to_owned() };
    match part {
        "protocol" => {
            let _ = u.set_scheme(value.trim_end_matches(':'));
        }
        "username" => {
            let _ = u.set_username(value);
        }
        "password" => {
            let _ = u.set_password(Some(value));
        }
        "host" => {
            let (h, p) = match value.rsplit_once(':') {
                Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !h.contains(']') || value.starts_with('[') && value.contains("]:") => (h, Some(p)),
                _ => (value, None),
            };
            if u.set_host(Some(h)).is_ok() {
                // 포트가 숫자로 읽히지 않거나 범위를 벗어나면(WHATWG: 포트 상태의 실패) 지금 포트를 그대로 둔다. 지우지 않는다
                if let Some(port) = p.and_then(|p| p.parse::<u16>().ok()) {
                    let _ = u.set_port(Some(port));
                }
            }
        }
        "hostname" => {
            let _ = u.set_host(Some(value));
        }
        "port" => {
            if value.is_empty() {
                let _ = u.set_port(None);
            } else if let Ok(p) = value.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u16>() {
                let _ = u.set_port(Some(p));
            }
        }
        "pathname" => u.set_path(value),
        "search" => u.set_query(Some(value.strip_prefix('?').unwrap_or(value)).filter(|q| !q.is_empty())),
        "hash" => u.set_fragment(Some(value.strip_prefix('#').unwrap_or(value)).filter(|f| !f.is_empty())),
        _ => {}
    }
    u.into()
}

/// 현재 문서 주소.
#[op2]
#[string]
pub fn op_tl_doc_url(state: &mut OpState) -> String {
    st!(state).url.as_str().to_owned()
}

/// pushState·replaceState의 주소 검사: `rel`을 문서 주소 기준으로 풀어 같은 origin일 때만 돌려준다(아니면 null).
#[op2]
#[serde]
pub fn op_tl_history_url(state: &mut OpState, #[string] rel: &str) -> Json {
    let s = st!(state);
    let Ok(u) = s.url.join(rel) else { return Json::Null };
    let same = if s.url.origin().is_tuple() { u.origin() == s.url.origin() } else { u.scheme() == "file" && s.url.scheme() == "file" };
    // 같은 origin이라도 사용자 정보가 붙은 주소는 허용하지 않는다
    if same && u.username().is_empty() && u.password().is_none() {
        Json::String(u.into())
    } else {
        Json::Null
    }
}

#[op2(fast)]
pub fn op_tl_set_url(state: &mut OpState, #[string] href: &str) -> bool {
    let s = st!(state);
    match Url::parse(href) {
        Ok(u) => {
            s.url = u;
            true
        }
        Err(_) => false,
    }
}

/// location 이동 요청. 문서 안 이동(조각만 다른 주소)은 JS가 처리하고 여기에는 오지 않는다.
#[op2(fast)]
pub fn op_tl_nav(state: &mut OpState, #[string] url: &str, replace: bool, reload: bool) {
    let s = st!(state);
    if s.navigation.is_none() {
        s.navigation = Some(NavRequest { url: url.to_owned(), replace, reload, traverse: None, post: None });
    }
}

/// 폼 제출(method=post)에 의한 이동: 본문과 내용 형식을 함께 낸다. 이미 이동이 요청돼 있으면 처음 것이 이긴다.
#[op2(fast)]
pub fn op_tl_nav_post(state: &mut OpState, #[string] url: &str, #[string] content_type: &str, #[buffer] body: &[u8]) {
    let s = st!(state);
    if s.navigation.is_none() {
        s.navigation =
            Some(NavRequest { url: url.to_owned(), replace: false, reload: false, traverse: None, post: Some(PostBody { content_type: content_type.to_owned(), body: body.to_vec() }) });
    }
}

/// `history.go`가 다른 문서의 기록 항목에 닿았다: 그 항목의 문서를 다시 불러 기록의 현재 항목으로 삼는다.
#[op2(fast)]
pub fn op_tl_nav_traverse(state: &mut OpState, index: u32) {
    let s = st!(state);
    if s.navigation.is_some() {
        return;
    }
    let url = s.history.borrow().entries.get(index as usize).map(|e| e.url.clone());
    if let Some(url) = url {
        s.navigation = Some(NavRequest { url, replace: false, reload: false, traverse: Some(index as usize), post: None });
    }
}

// ---------------------------------------------------------------- 세션 기록 (문서 이동 사이에서 이어진다)

#[derive(Serialize)]
pub struct HistJs {
    url: String,
    /// 이 문서가 연 항목인가(같은 문서의 항목끼리는 문서를 바꾸지 않고 오간다).
    same: bool,
    /// 이 문서와 같은 origin의 항목인가(Navigation API는 같은 origin이고 현재 항목에 이어진 항목만 보인다).
    same_origin: bool,
    has_state: bool,
    state: ToJsBuffer,
}

#[derive(Serialize)]
pub struct HistInit {
    index: u32,
    entries: Vec<HistJs>,
}

/// 이 문서가 시작될 때의 세션 기록. JS는 이것을 거울로 삼고, 바뀔 때마다 아래 op로 알린다.
#[op2]
#[serde]
pub fn op_tl_hist_init(state: &mut OpState) -> HistInit {
    let s = st!(state);
    let h = s.history.borrow();
    HistInit {
        index: h.index as u32,
        entries: h
            .entries
            .iter()
            .map(|e| HistJs { url: e.url.clone(), same: e.doc == s.doc_id, same_origin: e.doc == s.doc_id || same_origin_urls(&e.url, s.url.as_str()), has_state: e.state.is_some(), state: e.state.clone().unwrap_or_default().into() })
            .collect(),
    }
}

/// `pushState`·조각 이동: 현재 항목 뒤를 버리고 새 항목을 만든다.
#[op2(fast)]
pub fn op_tl_hist_push(state: &mut OpState, #[string] url: &str, has_state: bool, #[buffer] bytes: &[u8]) {
    let s = st!(state);
    let mut h = s.history.borrow_mut();
    let at = h.index + 1;
    h.entries.truncate(at);
    h.entries.push(HistEntry { url: url.to_owned(), state: has_state.then(|| bytes.to_vec()), doc: s.doc_id });
    h.index = h.entries.len() - 1;
}

/// `replaceState`·조각 이동(replace): 현재 항목을 바꾼다.
#[op2(fast)]
pub fn op_tl_hist_replace(state: &mut OpState, #[string] url: &str, has_state: bool, #[buffer] bytes: &[u8]) {
    let s = st!(state);
    let mut h = s.history.borrow_mut();
    let i = h.index;
    if let Some(e) = h.entries.get_mut(i) {
        *e = HistEntry { url: url.to_owned(), state: has_state.then(|| bytes.to_vec()), doc: s.doc_id };
    }
}

/// 같은 문서 안의 항목으로 이동했다.
#[op2(fast)]
pub fn op_tl_hist_go(state: &mut OpState, index: u32) {
    let s = st!(state);
    let mut h = s.history.borrow_mut();
    if (index as usize) < h.entries.len() {
        h.index = index as usize;
    }
}

// ---------------------------------------------------------------- Web Storage

fn storage_key(s: &State, session: bool) -> Option<(String, bool)> {
    let origin = s.url.origin();
    origin.is_tuple().then(|| (origin.ascii_serialization(), session))
}

/// origin이 있는 문서만 저장소를 쓸 수 있다(불투명 origin이면 SecurityError).
#[op2(fast)]
pub fn op_tl_storage_available(state: &mut OpState) -> bool {
    storage_key(st!(state), false).is_some()
}

#[op2(fast)]
pub fn op_tl_storage_len(state: &mut OpState, session: bool) -> f64 {
    let s = st!(state);
    let Some(key) = storage_key(s, session) else { return 0.0 };
    let store = s.storage.borrow();
    store.areas.get(&key).map_or(0, |a| a.items.len()) as f64
}

// 저장소의 키·값은 DOMString 그대로(UTF-16 코드 유닛)다. JS와는 "wire" 형태로 주고받는다:
// 짝이 맞는 문자열은 JS 문자열 그대로, 짝 없는 서로게이트가 든 문자열은 코드 유닛의 숫자 배열이다(UTF-8로 담으면 U+FFFD로 겹친다).

fn from_wire(v: &Json) -> Option<Vec<u16>> {
    match v {
        Json::String(s) => Some(s.encode_utf16().collect()),
        Json::Array(a) => a.iter().map(|x| x.as_u64().and_then(|n| u16::try_from(n).ok())).collect(),
        _ => None,
    }
}

fn to_wire(u: &[u16]) -> Json {
    match String::from_utf16(u) {
        Ok(s) => Json::String(s),
        Err(_) => Json::Array(u.iter().map(|&c| Json::from(c)).collect()),
    }
}

#[op2]
#[serde]
pub fn op_tl_storage_key(state: &mut OpState, session: bool, index: f64) -> Json {
    let s = st!(state);
    let Some(key) = storage_key(s, session) else { return Json::Null };
    let store = s.storage.borrow();
    store.areas.get(&key).and_then(|a| a.items.get(index as usize)).map_or(Json::Null, |(k, _)| to_wire(k))
}

#[op2]
#[serde]
pub fn op_tl_storage_get(state: &mut OpState, session: bool, #[serde] name: Json) -> Json {
    let s = st!(state);
    let Some(key) = storage_key(s, session) else { return Json::Null };
    let Some(name) = from_wire(&name) else { return Json::Null };
    let store = s.storage.borrow();
    store.areas.get(&key).and_then(|a| a.items.iter().find(|(k, _)| *k == name)).map_or(Json::Null, |(_, v)| to_wire(v))
}

/// 0 성공, 1 용량 초과(QuotaExceededError). 같은 값이면 아무 일도 하지 않는다. 용량은 키+값의 코드 유닛 수다.
#[op2]
pub fn op_tl_storage_set(state: &mut OpState, session: bool, #[serde] name: Json, #[serde] value: Json) -> i32 {
    let s = st!(state);
    let Some(key) = storage_key(s, session) else { return 1 };
    let (Some(name), Some(value)) = (from_wire(&name), from_wire(&value)) else { return 1 };
    let max = s.limits.max_storage_units;
    let mut store = s.storage.borrow_mut();
    let area = store.areas.entry(key).or_default();
    match area.items.iter_mut().find(|(k, _)| *k == name) {
        Some((_, old)) => {
            if *old == value {
                return 0;
            }
            let next = area.units - old.len() + value.len();
            if next > max {
                return 1;
            }
            area.units = next;
            *old = value;
        }
        None => {
            let next = area.units + name.len() + value.len();
            if next > max {
                return 1;
            }
            area.units = next;
            area.items.push((name, value));
        }
    }
    0
}

#[op2]
pub fn op_tl_storage_remove(state: &mut OpState, session: bool, #[serde] name: Json) -> bool {
    let s = st!(state);
    let Some(key) = storage_key(s, session) else { return false };
    let Some(name) = from_wire(&name) else { return false };
    let mut store = s.storage.borrow_mut();
    let Some(area) = store.areas.get_mut(&key) else { return false };
    let Some(pos) = area.items.iter().position(|(k, _)| *k == name) else { return false };
    let (k, v) = area.items.remove(pos);
    area.units -= k.len() + v.len();
    true
}

#[op2(fast)]
pub fn op_tl_storage_clear(state: &mut OpState, session: bool) -> bool {
    let s = st!(state);
    let Some(key) = storage_key(s, session) else { return false };
    let mut store = s.storage.borrow_mut();
    match store.areas.get_mut(&key) {
        Some(a) if !a.items.is_empty() => {
            a.items.clear();
            a.units = 0;
            true
        }
        _ => false,
    }
}

// ---------------------------------------------------------------- 안전 지점

/// JS가 아직 쥐고 있는 wrapper의 핸들 목록을 넘긴다(arena 회수의 루트).
#[op2]
pub fn op_tl_set_live(state: &mut OpState, #[serde] live: Vec<f64>) {
    st!(state).live = live;
}

// ---------------------------------------------------------------- 쿠키·document.write·스크립트 준비 (문서 로딩, 4단계)

/// `document.cookie` 읽기: 페이지 항아리에서 이 문서 주소에 해당하는 쿠키(HttpOnly는 항아리에 없다). 항아리가 없는 세션은 빈 문자열이다.
#[op2]
#[string]
pub fn op_tl_cookie_get(state: &mut OpState) -> String {
    let s = st!(state);
    s.jar.as_ref().map(|j| j.script_visible(&s.url)).unwrap_or_default()
}

/// `document.cookie = ...`: 거절된 쿠키는 조용히 버린다(표준대로 예외가 아니다). 쓴 쿠키가 페이지 항아리에 들어갔는가.
#[op2(fast)]
pub fn op_tl_cookie_set(state: &mut OpState, #[string] cookie: &str) -> bool {
    let s = st!(state);
    match &s.jar {
        Some(j) => matches!(j.script_set(&s.url, cookie), tabripple_cookie_state::Outcome::Stored | tabripple_cookie_state::Outcome::Removed),
        None => false,
    }
}

/// 파서 문서와 세션 문서를 맞바꾼다. 파서는 스크립트 실행 중에 자리 표시 문서를 쥐고 있으므로, 파서를 부르는 동안만 진짜 문서를 넣는다.
pub(crate) fn swap_parser_doc(s: &mut State, p: &Rc<RefCell<tabripple_read_model::parse::HtmlParser>>) {
    let pb = p.borrow();
    let mut d = pb.document_mut();
    std::mem::swap(&mut s.doc, &mut *d);
}

/// `document.write`: 파서의 삽입 지점에 글자를 넣고 그 자리에서 파싱한다. 0 성공, 1 삽입 지점 없음(실행 중인 스크립트가 파서가 멈춰 세운 스크립트가 아니다),
/// 2 쓴 글자 안에서 스크립트를 만나 멈췄다(JS가 `op_tl_doc_write_resume`으로 그 스크립트를 받아 `write()`가 돌아오기 전에 실행한다).
#[op2(fast)]
pub fn op_tl_doc_write(state: &mut OpState, #[string] html: &str) -> i32 {
    let s = st!(state);
    if !s.write_ok {
        return 1;
    }
    let Some(p) = s.parser.clone() else { return 1 };
    if p.try_borrow_mut().is_err() {
        return 1;
    }
    swap_parser_doc(s, &p);
    p.borrow_mut().write(html);
    swap_parser_doc(s, &p);
    if p.borrow().has_pending_written_script() {
        2
    } else {
        0
    }
}

/// 쓴 글자의 파싱을 이어 가 다음 스크립트 요소의 핸들을 돌려준다. 쓴 글자를 다 소비했거나 한도에 닿았으면 -1.
#[op2(fast)]
pub fn op_tl_doc_write_resume(state: &mut OpState) -> f64 {
    let s = st!(state);
    let Some(p) = s.parser.clone() else { return -1.0 };
    if p.try_borrow_mut().is_err() {
        return -1.0;
    }
    swap_parser_doc(s, &p);
    let step = p.borrow_mut().write_resume();
    swap_parser_doc(s, &p);
    match step {
        tabripple_read_model::parse::ParseStep::Script(n) => n.pack(),
        _ => -1.0,
    }
}

/// 삽입돼 큐에 들어온 스크립트 요소 핸들을 모두 꺼낸다.
#[op2]
#[serde]
pub fn op_tl_take_scripts(state: &mut OpState) -> Vec<f64> {
    std::mem::take(&mut st!(state).script_queue).into_iter().map(|k| k.pack()).collect()
}

/// 동적으로 삽입된 스크립트를 준비한다. 0 아무것도 안 함, 1 고전 인라인(지금 실행한다), 2 로더가 가져와 실행한다, 3 요소에 `error` 이벤트를 보낸다.
#[op2(fast)]
pub fn op_tl_script_prepare(state: &mut OpState, h: f64) -> i32 {
    let s = st!(state);
    let Some(k) = s.key(h) else { return 0 };
    match prepare_script(s, k, false) {
        Prepared::Nothing => 0,
        Prepared::Inline(_) => 1,
        Prepared::ErrorEvent => 3,
        Prepared::Job(j) => {
            s.script_jobs.push(j);
            2
        }
    }
}

/// 파서가 만든 스크립트(`document.write`한 글자 안의 스크립트)를 준비한다. 0 아무것도 안 함, 1 고전 인라인(지금 실행한다), 2 로더가 가져와 실행한다,
/// 3 요소에 `error` 이벤트를 보낸다, 4 로더가 가져와 실행하는데 그동안 파서가 멈춘다(쓴 글자의 나머지는 그 스크립트가 끝난 뒤 이어서 파싱한다).
#[op2(fast)]
pub fn op_tl_script_prepare_parsed(state: &mut OpState, h: f64) -> i32 {
    let s = st!(state);
    let Some(k) = s.key(h) else { return 0 };
    match prepare_script(s, k, true) {
        Prepared::Nothing => 0,
        Prepared::Inline(_) => 1,
        Prepared::ErrorEvent => 3,
        Prepared::Job(j) => {
            let blocks = j.exec == crate::script::Exec::Blocking && j.parser_inserted;
            s.script_jobs.push(j);
            if blocks {
                // pending parsing-blocking script: 이 스크립트가 실행되기 전까지 뒤이은 `document.write`는 파싱하지 않고 입력에만 쌓는다(로더가 푼다)
                if let Some(mut p) = s.parser.as_ref().and_then(|p| p.try_borrow_mut().ok()) {
                    p.set_blocked(true);
                }
                4
            } else {
                2
            }
        }
    }
}

/// 스크립트 요소의 force async 표지를 읽고, `clear`면 지운다(`async` IDL 속성 대입).
#[op2(fast)]
pub fn op_tl_script_force_async(state: &mut OpState, h: f64, clear: bool) -> bool {
    let s = st!(state);
    let Some(k) = s.key(h) else { return false };
    let on = s.doc.mark_bits(k) & tabripple_read_model::dom::mark::FORCE_ASYNC != 0;
    if clear && on {
        s.doc.clear_mark(k, tabripple_read_model::dom::mark::FORCE_ASYNC);
    }
    on
}

// ---------------------------------------------------------------- fetch·XHR

#[derive(serde::Deserialize)]
pub struct JsFetchReq {
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    mode: String,
    credentials: String,
    redirect: String,
    has_body: bool,
    /// Fetch의 use-CORS-preflight 플래그(XHR의 upload 리스너). 없으면 꺼짐.
    #[serde(default)]
    preflight: bool,
}

#[derive(Serialize)]
pub struct JsFetchReply {
    /// 있으면 요청이 실패했다(네트워크 오류·CORS 실패·취소). JS는 TypeError(취소면 AbortError)로 바꾼다.
    error: Option<String>,
    cancelled: bool,
    status: u16,
    status_text: String,
    url: String,
    redirected: bool,
    /// "basic" | "cors" | "opaque" | "opaqueredirect"
    kind: &'static str,
    headers: Vec<(String, String)>,
    body: ToJsBuffer,
}

fn fetch_error(msg: String, cancelled: bool) -> JsFetchReply {
    JsFetchReply { error: Some(msg), cancelled, status: 0, status_text: String::new(), url: String::new(), redirected: false, kind: "basic", headers: Vec::new(), body: Vec::new().into() }
}

/// XHR 텍스트 응답을 글자로: XHR "get a final encoding"으로 인코딩을 정한다. label은 응답 MIME의 charset이고, `overrideMimeType`의 MIME에 charset이
/// 있으면 그것이 이긴다. label이 없거나 모르는 이름이면 UTF-8이고 BOM이 있으면 BOM이 우선한다(Encoding의 decode). 빈 문자열은 "없음"이다.
#[op2]
#[string]
pub fn op_tl_xhr_text(#[buffer] bytes: &[u8], #[string] content_type: &str, #[string] override_mime: &str) -> String {
    use tabripple_read_model::decode::{charset_of_content_type, decode_with_label};
    let mut label = charset_of_content_type(content_type);
    if let Some(l) = charset_of_content_type(override_mime) {
        label = Some(l);
    }
    decode_with_label(bytes, label.as_deref())
}

/// 취소 표지를 하나 만든다(요청 하나마다). `op_tl_fetch`가 그 id로 취소를 기다린다.
#[op2(fast)]
pub fn op_tl_fetch_new(state: &mut OpState) -> u32 {
    let s = st!(state);
    let id = s.next_cancel;
    s.next_cancel = s.next_cancel.wrapping_add(1).max(1);
    s.cancels.insert(id, Rc::new(CancelCell::default()));
    id
}

#[op2(fast)]
pub fn op_tl_fetch_cancel(state: &mut OpState, id: u32) {
    if let Some(c) = st!(state).cancels.get(&id) {
        c.cancel();
    }
}

/// fetch·XHR의 한 요청(리다이렉트·CORS·credentials 판단 포함, `fetchcore`). 비동기 op이다: 이벤트 루프가 답을 기다린다.
#[op2]
#[serde]
pub async fn op_tl_fetch(state: Rc<RefCell<OpState>>, #[smi] id: u32, #[serde] req: JsFetchReq, #[buffer] body: JsBuffer) -> JsFetchReply {
    let (ctx, cell) = {
        let os = state.borrow();
        let s = os.borrow::<State>();
        (s.fetch.clone(), s.cancels.get(&id).cloned())
    };
    let Some(ctx) = ctx else {
        state.borrow_mut().borrow_mut::<State>().cancels.remove(&id);
        return fetch_error("this page has no network".into(), false);
    };
    let Ok(url) = url::Url::parse(&req.url) else {
        state.borrow_mut().borrow_mut::<State>().cancels.remove(&id);
        return fetch_error(format!("invalid URL {:?}", req.url), false);
    };
    let mode = match req.mode.as_str() {
        "no-cors" => Mode::NoCors,
        "same-origin" => Mode::SameOrigin,
        _ => Mode::Cors,
    };
    let credentials = match req.credentials.as_str() {
        "omit" => Credentials::Omit,
        "include" => Credentials::Include,
        _ => Credentials::SameOrigin,
    };
    let redirect = match req.redirect.as_str() {
        "error" => RedirectMode::Error,
        "manual" => RedirectMode::Manual,
        _ => RedirectMode::Follow,
    };
    let target_origin = url.origin();
    let spec = FetchSpec {
        url,
        method: req.method,
        headers: req.headers,
        body: if req.has_body { Some(body.to_vec()) } else { None },
        mode,
        credentials,
        redirect,
        dest: Dest::Fetch,
        expose_opaque_body: false,
        use_preflight: req.preflight,
        speculative: false,
        max_bytes: None,
    };
    let c2 = ctx.clone();
    let work = Box::pin(async move { c2.fetch(spec).await });
    // 이 요청이 나가 있는 동안 settle이 알 수 있게 시작 시각을 적는다(끝나거나 취소되거나 이 future가 버려지면 지운다).
    // 문서와 같은 origin으로 가는 요청만 적는다(DESIGN 3.3 정정 3): 페이지 자신의 API가 아닌 분석·광고 신호는 응답이 늦거나 오지 않아도 settle을 붙들지 않는다
    {
        let mut os = state.borrow_mut();
        let s = os.borrow_mut::<State>();
        if s.url.origin() == target_origin {
            let start = s.sched.clock.now_us();
            s.page_flights.insert(id, start);
        }
    }
    struct Flight(Rc<RefCell<OpState>>, u32);
    impl Drop for Flight {
        fn drop(&mut self) {
            if let Ok(mut os) = self.0.try_borrow_mut() {
                os.borrow_mut::<State>().page_flights.remove(&self.1);
            }
        }
    }
    let _flight = Flight(state.clone(), id);
    let out = match cell {
        Some(cell) => Cancelable { fut: work, cell }.await,
        None => Some(work.await),
    };
    state.borrow_mut().borrow_mut::<State>().cancels.remove(&id);
    match out {
        None => fetch_error("The operation was aborted.".into(), true),
        Some(Err(FetchFail::Network(m))) | Some(Err(FetchFail::Channel(m))) => fetch_error(m, false),
        Some(Ok(o)) => JsFetchReply {
            error: None,
            cancelled: false,
            status: o.status,
            status_text: status_text(o.status).to_owned(),
            // 불투명 응답은 URL 목록이 비어 있어 주소가 없고 리다이렉트된 적도 없다
            url: if o.tainting == Tainting::Opaque && !o.opaque_redirect { String::new() } else { o.url.as_str().to_owned() },
            redirected: o.redirected && !(o.tainting == Tainting::Opaque && !o.opaque_redirect),
            kind: if o.opaque_redirect {
                "opaqueredirect"
            } else {
                match o.tainting {
                    Tainting::Basic => "basic",
                    Tainting::Cors => "cors",
                    Tainting::Opaque => "opaque",
                }
            },
            headers: o.headers,
            body: o.body.into(),
        },
    }
}
