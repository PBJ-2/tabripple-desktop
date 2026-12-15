// 노드 wrapper의 정체성·수명과 변경 연산(기록 포함).
//
// 소유 관계(설계 3.2의 정정판):
//  (a) arena는 JS 객체를 소유하지 않는다. wrapper는 숫자 핸들(`NodeKey::pack`)만 가진다.
//  (b) `cache`는 슬롯 -> WeakRef(wrapper)다. 같은 노드가 살아 있는 동안 같은 객체를 돌려주는 일만 한다.
//  (c) wrapper는 비공개 필드 `#g`로 "그룹"을 강하게 쥐고, 그룹은 구성원 wrapper를 강하게 쥔다(순환).
//      - 연결된 문서 트리에 속한 wrapper는 모두 `rootGroup`이 쥔다(= 문서 루트 집합). 연결이 끊기면 안전 지점의 `regroup`이 푼다.
//      - 분리된 트리마다 그룹이 하나 있다. 그 트리의 wrapper 중 하나라도 JS가 쥐고 있으면 그룹이 살아 있으므로
//        같은 트리의 다른 wrapper(expando·리스너를 가진 것)도 함께 산다. 어느 것도 쥐고 있지 않으면 순환 전체가 V8에서 회수된다.
//      JS는 "expando가 생겼는지"를 알아챌 수 없으므로(속성 추가를 가로챌 수 없다) 상태가 있는 wrapper만 골라 붙잡는 대신
//      연결된 트리의 wrapper는 모두 붙잡는다. 설계 문서의 (c)보다 보수적이다.
//  (d) 리스너·expando는 wrapper 안에만 있다. (e) 분리 트리는 위 그룹으로만 산다.
//  (f) arena 회수는 `Session::collect`가 `regroup` -> GC -> `liveDetached` -> `sweep` 순서로 한다. GC 콜백에서는 DOM을 건드리지 않는다.
//
// 그룹 레지스트리는 "꼭대기 핸들 -> 그룹"이다. 변경 연산이 꼭대기를 바꿀 때 보수적으로(겹쳐서) 갱신하고, 정확한 분할은 `regroup`이 한다.
import {
  op_tl_kind, op_tl_group_top, op_tl_rel, op_tl_children, op_tl_insert, op_tl_remove, op_tl_replace_all, op_tl_replace_child,
  op_tl_tops, op_tl_set_live, op_tl_assigned_slot, op_tl_attr_get, op_tl_attr_set, op_tl_attr_remove, op_tl_data_get, op_tl_data_set, op_tl_ns,
} from "ext:core/ops";
import { domError, INTERNAL } from "ext:tl/00_idl.js";

const PS = 16777216; // NodeKey::pack의 슬롯 칸 수
const ROOT = 0; // 문서 루트의 핸들(슬롯 0, 세대 0)

class Group {
  constructor(root) {
    // 문서 루트 그룹의 구성원은 캐시의 강한 항목이므로 집합을 따로 두지 않는다
    this.members = root ? null : new Set();
    this.tops = new Set();
    this.root = root;
  }
}
const rootGroup = new Group(true);
const cache = new Map(); // 슬롯 -> WeakRef(wrapper)
const registry = new Map(); // 꼭대기 핸들 -> rootGroup | WeakRef(Group)
let acc = null; // Node 클래스 안의 비공개 필드 접근자 { h, g, setG }
let resolver = null; // (핸들, 종류) -> wrapper 생성자
let sink = null; // MutationObserver 쪽 { active(), record(r), transient(parent, child) }
let pruneAt = 4096;

function setAccessors(a) { acc = a; }
function setResolver(f) { resolver = f; }
function setSink(s) { sink = s; }
const sinkOn = () => sink !== null && sink.active();
// 자식 목록이 바뀐 자리를 알리는 훅 { active(), run(parentH, nodeHandles, phase) }: 관찰자와 상관없이 삽입·제거 순간에 돈다(select의 비운 상태 해제용).
// `phase`는 "remove"(DOM의 remove 단계: 자리를 옮기는 노드의 옛 자리도 여기다)나 "insert"(insert 단계)이다. 트리는 이미 바뀐 뒤이므로 옮겨진 노드는
// remove 단계에서도 새 자리에 붙어 있다.
let childHook = null;
function setChildHook(h) {
  // 훅을 여러 개 걸 수 있다: 나중에 건 훅은 앞의 훅과 함께 돈다(select의 비운 상태, custom element의 연결 알림)
  const prev = childHook;
  childHook = prev === null ? h : {
    active: () => prev.active() || h.active(),
    run(parentH, handles, phase) {
      if (prev.active()) prev.run(parentH, handles, phase);
      if (h.active()) h.run(parentH, handles, phase);
    },
  };
}
const childHookOn = () => childHook !== null && childHook.active();
// custom element reactions stack(HTML 4.13.6, [CEReactions]): 변경 연산 하나가 element queue 하나를 쌓고(begin), 끝나면 내려서(end) 그 큐의 요소를 차례로
// 비운다. 14_custom.js가 `{ begin(), end() }`를 건다. 걸려 있지 않으면 아무 비용도 없다.
let reactionHook = null;
function setReactionHook(h) { reactionHook = h; }
/** `f()`를 [CEReactions] 경계 안에서 돌린다: 안에서 일어난 반응은 `f`가 끝난 뒤(예외로 끝나도) 요소별 큐 순서대로 처리된다. */
function withReactions(f) {
  if (reactionHook === null) return f();
  reactionHook.begin();
  try {
    return f();
  } finally {
    reactionHook.end();
  }
}
/** 변경 연산 하나를 [CEReactions] 경계로 감싼 함수. */
function reacting(f) {
  // 인자 배열이나 클로저를 만들지 않는다: 변경 연산은 가장 뜨거운 길이고, 호출마다 노드를 쥔 임시 객체를 남기지 않는다
  return function (a, b, c) {
    if (reactionHook === null) return f(a, b, c);
    reactionHook.begin();
    try {
      return f(a, b, c);
    } finally {
      reactionHook.end();
    }
  };
}
// 18_shadow.js의 슬롯 배정 추적: `slotchange` 리스너가 처음 생기면 켜진다. 구조·slot/name 속성 변경 직전에 (영향 받는 노드 핸들 둘)로 불린다
let shadowPre = null;
function setShadowPre(f) {
  shadowPre = f;
}
/**
 * 슬롯 배정을 바꾸기 직전(`slot.assign()`)에 영향 받는 shadow root의 배정을 찍어 둔다. 추적이 꺼져 있으면 아무 일도 없다.
 * `assign`은 넘긴 노드를 다른 슬롯의 수동 배정에서 빼므로(그 슬롯이 다른 shadow root에 있어도 마찬가지) 그 노드가 지금 배정된 슬롯의
 * shadow root도 함께 찍어 두어야 거기서 빠지는 슬롯에도 slotchange가 간다.
 */
function shadowBeforeAssign(slotH, nodeHs = []) {
  if (shadowPre === null) return;
  shadowPre(slotH, -1);
  for (const n of nodeHs) {
    const from = op_tl_assigned_slot(n);
    if (from >= 0) shadowPre(from, -1);
  }
}
// live range(DOM 5.? "live ranges"의 삽입·제거·데이터 교체 규칙)를 위한 훅. 19_dom_ext.js의 Range가 건다. `active()`는 살아 있는 range가 있을 때만 참이라
// range가 없으면 어느 변경도 비용이 들지 않는다. 변경 직전에 자리(색인)와 지워질 노드 안의 끝점을 재 두었다가 성공한 뒤 부른다(핸들을 넘긴다):
//   prep(root, earlier?): root 안(자신 포함)에 든 끝점을 지금 찾아 둔다(`earlier`에 든 끝점은 뺀다) / moveTo(found, h, offset): 찾아 둔 끝점을 (h, offset)으로
//   insert(parent, index, count): parent의 index번째 자식 앞에 count개가 들어왔다 / remove(found, parent, index): 노드가 parent의 index번째 자리에서 떼였다
//   data(node, offset, count, length): 글자 노드의 [offset, offset+count)를 length 글자로 바꿨다
//   split(node, offset, tail), merge(node, from, length): splitText·normalize의 규칙
let rangeHook = null;
function setRangeHook(h) { rangeHook = h; }
const rangesOn = () => rangeHook !== null && rangeHook.active();
function indexOfHandle(h) {
  let i = 0;
  for (let p = op_tl_rel(h, 4); p >= 0; p = op_tl_rel(p, 4)) i++;
  return i;
}
/** 04_nodes.js의 splitText·normalize가 range 규칙을 부른다. */
function rangeEvent(name, ...args) {
  if (rangesOn()) rangeHook[name](...args);
}
// 속성이 바뀐 직후 부르는 훅 (el, 이름, 옛 값, 새 값): custom element의 attributeChangedCallback용. 켜져 있지 않으면 옛 값을 읽지도 않는다.
let attrHook = null;
function setAttrHook(h) { attrHook = h; }
const attrHookOn = () => attrHook !== null && attrHook.active();
// 문서에 연결된 시작 전 스크립트가 생겼을 때 부르는 훅(12_scripts.js). 변경 연산이 끝난 마지막에 돈다(HTML "post-connection steps").
let scriptHook = null;
function setScriptHook(f) { scriptHook = f; }
// op_tl_insert·op_tl_replace_*가 성공하면서 스크립트를 큐에 넣었다는 상태 코드
const SCRIPTS_QUEUED = 16;
// document.write한 글자 안의 스크립트를 write()가 돌아오기 전에 실행하는 훅(12_scripts.js)
let writeHook = null;
function setWriteHook(f) { writeHook = f; }
function runWriteHook() { if (writeHook !== null) writeHook(); }

function groupForTop(top, create) {
  if (top === ROOT) return rootGroup;
  const e = registry.get(top);
  let g = e === undefined ? undefined : e === rootGroup ? e : e.deref();
  if (g === undefined && create) {
    g = new Group(false);
    g.tops.add(top);
    registry.set(top, new WeakRef(g));
  }
  return g;
}

function registerTop(top, g) {
  if (g.root) {
    registry.set(top, rootGroup);
  } else {
    g.tops.add(top);
    registry.set(top, new WeakRef(g));
  }
}

// 그룹의 키(꼭대기)는 소유 관계의 꼭대기다: 부모 사슬에 더해 template 내용 조각 -> template 요소 연결도 따라 올라간다.
// 그래서 template 안 노드의 wrapper(expando·리스너)는 template 요소와 같은 그룹에 묶여 함께 산다.
const groupTop = op_tl_group_top;

/** 노드가 속한 트리의 기존 그룹(wrapper가 하나도 없으면 undefined). */
function treeGroup(h) {
  return groupForTop(groupTop(h), false);
}

// 캐시 항목: 문서 루트 집합에 속한 wrapper는 wrapper 자신(강한 참조)이고, 분리 트리의 wrapper는 WeakRef다.
// 그래서 "연결된 wrapper 전부를 붙잡는다"는 소유 관계가 별도 집합 없이 캐시 자체로 표현된다.
const deref = (e) => (e instanceof WeakRef ? e.deref() : e);

function mergeInto(a, b) {
  if (a === b) return a;
  let from;
  let to;
  if (a.root) { to = a; from = b; }
  else if (b.root) { to = b; from = a; }
  else if (a.members.size < b.members.size) { to = b; from = a; }
  else { to = a; from = b; }
  for (const m of from.members) {
    if (to.root) cache.set(acc.h(m) % PS, m); // 문서에 붙었으니 이제 강하게 쥔다
    else to.members.add(m);
    acc.setG(m, to);
  }
  from.members.clear();
  for (const t of from.tops) registerTop(t, to);
  from.tops.clear();
  return to;
}

/** wrapper 하나를 등록한다(Node 생성자가 부른다). */
function register(w, h) {
  const g = groupForTop(groupTop(h), true);
  acc.setG(w, g);
  if (g.root) {
    cache.set(h % PS, w);
  } else {
    g.members.add(w);
    cache.set(h % PS, new WeakRef(w));
  }
  if (cache.size > pruneAt) prune();
}

function prune() {
  for (const [slot, e] of cache) if (deref(e) === undefined) cache.delete(slot);
  pruneAt = Math.max(4096, cache.size * 2);
}

/** wrapper가 이미 있으면 돌려준다(만들지 않는다). */
function peek(h) {
  if (h < 0) return undefined;
  const w = deref(cache.get(h % PS));
  return w !== undefined && acc.h(w) === h ? w : undefined;
}

/** 핸들의 wrapper(없으면 만든다). 없는 노드·낡은 핸들이면 null. */
function wrap(h) {
  if (h < 0) return null;
  const w = peek(h);
  if (w !== undefined) return w;
  const kind = op_tl_kind(h);
  if (kind === 0) return null;
  const C = resolver(h, kind);
  return new C(INTERNAL, h);
}

/** 핸들 배열을 wrapper 배열로. 페이지가 `Array.prototype.map`을 바꿔도 영향받지 않도록 반복문으로 쓴다. */
function wrapAll(hs) {
  const out = new Array(hs.length);
  for (let i = 0; i < hs.length; i++) out[i] = wrap(hs[i]);
  return out;
}

// ---- 안전 지점

/** 그룹을 정확한 트리 단위로 다시 짠다. 연결이 끊긴 wrapper는 `rootGroup`에서 빠져 자기 트리의 그룹으로 옮겨 간다. */
function regroup() {
  const ws = [];
  const hs = [];
  for (const e of cache.values()) {
    const w = deref(e);
    if (w !== undefined) { ws.push(w); hs.push(acc.h(w)); }
  }
  const tops = op_tl_tops(hs);
  rootGroup.tops.clear();
  registry.clear();
  cache.clear();
  const byTop = new Map();
  for (let i = 0; i < ws.length; i++) {
    const t = tops[i];
    const w = ws[i];
    if (t === ROOT) {
      cache.set(hs[i] % PS, w);
      acc.setG(w, rootGroup);
      continue;
    }
    let g;
    if (t < 0) {
      g = new Group(false);
    } else {
      g = byTop.get(t);
      if (g === undefined) {
        g = new Group(false);
        g.tops.add(t);
        byTop.set(t, g);
        registry.set(t, new WeakRef(g));
      }
    }
    g.members.add(w);
    acc.setG(w, g);
    cache.set(hs[i] % PS, new WeakRef(w));
  }
  pruneAt = Math.max(4096, cache.size * 2);
}

/** 연결되지 않았는데 아직 살아 있는 wrapper의 핸들을 Rust에 넘긴다(arena 회수의 루트). */
function liveDetached() {
  const out = [];
  for (const [slot, e] of cache) {
    if (!(e instanceof WeakRef)) continue; // 문서 루트 집합의 wrapper는 연결된 트리가 이미 루트다
    const w = e.deref();
    if (w === undefined) cache.delete(slot);
    else out.push(acc.h(w));
  }
  op_tl_set_live(out);
}

function stats() {
  let live = 0;
  let pinned = 0;
  for (const e of cache.values()) {
    if (e instanceof WeakRef) {
      if (e.deref() !== undefined) live++;
    } else {
      live++;
      pinned++;
    }
  }
  return { cached: cache.size, live, rootMembers: pinned, groups: registry.size };
}

// ---- 변경 연산

const STATUS_TEXT = {
  1: ["HierarchyRequestError", "The new child element contains the parent, or the node cannot be placed here."],
  2: ["NotFoundError", "The node before which the new node is to be inserted is not a child of this node."],
  3: ["InvalidStateError", "The node is no longer part of this document."],
  5: ["InvalidCharacterError", "The string contains invalid characters."],
  6: ["QuotaExceededError", "The document holds too much data."],
};

function throwStatus(s, what) {
  const [name, msg] = STATUS_TEXT[s] ?? ["InvalidStateError", "Operation failed."];
  throw domError(name, `Failed to execute '${what}': ${msg}`);
}

/** 옮긴 뒤 그룹 정리: 아래 트리(`oldTop`)의 그룹을 새 부모의 그룹과 합친다. */
function afterMove(gc, oldTop, nodeH, parentH) {
  if (gc === undefined) return;
  const newTop = groupTop(parentH);
  const gp = groupForTop(newTop, false);
  if (gp === undefined) {
    // 새 트리에는 wrapper가 아직 없다: 옮겨 온 그룹이 그 트리를 맡는다
    registerTop(newTop, gc);
  } else {
    mergeInto(gc, gp);
  }
  // 옮긴 노드 자신이 옛 트리의 꼭대기였다면 더는 꼭대기가 아니다
  if (oldTop === nodeH && oldTop !== ROOT) registry.delete(oldTop);
}

function insertNodeCore(parent, node, before) {
  const ph = acc.h(parent);
  const nh = acc.h(node);
  const bh = before === null ? -1 : acc.h(before);
  const on = sinkOn();
  const isFrag = op_tl_kind(nh) === 11;
  const oldParent = isFrag ? -1 : op_tl_rel(nh, 0);
  let rmPrev = -1;
  let rmNext = -1;
  let addedH = null;
  let prevH = -1;
  if (on) {
    if (oldParent >= 0) { rmPrev = op_tl_rel(nh, 4); rmNext = op_tl_rel(nh, 3); }
    addedH = isFrag ? op_tl_children(nh, false) : [nh];
    prevH = bh >= 0 ? op_tl_rel(bh, 4) : op_tl_rel(ph, 2);
  }
  const hookH = childHookOn() ? (isFrag ? op_tl_children(nh, false) : [nh]) : null;
  const gc = treeGroup(nh);
  const oldTop = groupTop(nh);
  if (shadowPre !== null) shadowPre(ph, oldParent);
  // live range: 바꾸기 전의 트리에서 자리를 재 둔다(성공한 뒤에 적용한다)
  // 끝점이 어느 노드 안에 있는지는 트리를 바꾸기 전에만 알 수 있다: 조각의 자식들이 옮겨 가기 전, 옛 부모에서 떼이기 전에 찾아 둔다
  let rg = null;
  if (rangesOn()) {
    // pre-insert: 기준 자식이 노드 자신이면 노드의 다음 형제가 기준이다
    const refH = bh === nh ? op_tl_rel(nh, 3) : bh;
    rg = {
      bi: refH >= 0 ? indexOfHandle(refH) : -1,
      n: isFrag ? op_tl_children(nh, false).length : 1,
      oi: oldParent >= 0 ? indexOfHandle(nh) : -1,
      fragFound: isFrag ? rangeHook.prep(nh) : null,
      movedFound: oldParent >= 0 ? rangeHook.prep(nh) : null,
    };
  }
  const s = op_tl_insert(ph, nh, bh);
  if (s !== 0 && s !== SCRIPTS_QUEUED) throwStatus(s, "insertBefore");
  if (rg !== null) {
    // DOM "insert": 조각이면 먼저 자식을 모두 조각에서 뗀다(조각 안과 자식 안의 끝점은 모두 (조각, 0)이 되고, 자식을 따라 옮겨 가지 않는다).
    // 그다음 기준 자식 뒤의 경계가 늘어나고, 마지막으로 옛 부모에서의 제거("adopt")가 따른다
    if (rg.fragFound !== null) rangeHook.moveTo(rg.fragFound, nh, 0);
    if (rg.bi >= 0) rangeHook.insert(ph, rg.bi, rg.n);
    if (rg.movedFound !== null) rangeHook.remove(rg.movedFound, oldParent, rg.oi);
  }
  afterMove(gc, oldTop, nh, ph);
  if (hookH !== null) {
    if (oldParent >= 0) childHook.run(oldParent, [nh], "remove");
    childHook.run(ph, hookH, "insert");
  }
  if (on) {
    if (oldParent >= 0) {
      const op = wrap(oldParent);
      sink.transient(op, node);
      sink.record({ type: "childList", target: op, addedNodes: [], removedNodes: [node], previousSibling: wrap(rmPrev), nextSibling: wrap(rmNext) });
    }
    if (addedH.length > 0) {
      const addedW = wrapAll(addedH);
      // DOM insert 4.1: 조각의 자식을 옮길 때 조각 쪽에 제거 기록을 남긴다
      if (isFrag) sink.record({ type: "childList", target: node, addedNodes: [], removedNodes: addedW, previousSibling: null, nextSibling: null });
      sink.record({ type: "childList", target: parent, addedNodes: addedW, removedNodes: [], previousSibling: wrap(prevH), nextSibling: wrap(bh) });
    }
  }
  if (s === SCRIPTS_QUEUED && scriptHook !== null) scriptHook();
}

function removeNodeCore(child) {
  const ch = acc.h(child);
  const ph = op_tl_rel(ch, 0);
  if (ph < 0) return;
  const on = sinkOn();
  const prev = on ? op_tl_rel(ch, 4) : -1;
  const next = on ? op_tl_rel(ch, 3) : -1;
  const g0 = treeGroup(ch);
  if (shadowPre !== null) shadowPre(ph, ch);
  const rg = rangesOn() ? { ri: indexOfHandle(ch), found: rangeHook.prep(ch) } : null;
  const s = op_tl_remove(ch);
  if (s !== 0) throwStatus(s, "removeChild");
  if (rg !== null) rangeHook.remove(rg.found, ph, rg.ri);
  if (g0 !== undefined) registerTop(ch, g0);
  if (childHookOn()) childHook.run(ph, [ch], "remove");
  if (on) {
    const p = wrap(ph);
    sink.transient(p, child);
    sink.record({ type: "childList", target: p, addedNodes: [], removedNodes: [child], previousSibling: wrap(prev), nextSibling: wrap(next) });
  }
}

/** DOM의 "replace all": 자식을 모두 떼고 `nodeH`(노드 또는 조각, -1이면 없음)를 넣는다. 기록은 한 건이다. */
function replaceAllCore(parent, nodeH) {
  const ph = acc.h(parent);
  const on = sinkOn();
  const removedH = op_tl_children(ph, false);
  let addedH = [];
  if (nodeH >= 0) addedH = op_tl_kind(nodeH) === 11 ? op_tl_children(nodeH, false) : [nodeH];
  const g0 = treeGroup(ph);
  const gc = nodeH >= 0 ? treeGroup(nodeH) : undefined;
  const oldTop = nodeH >= 0 ? groupTop(nodeH) : -1;
  const removedW = on ? wrapAll(removedH) : null;
  const movedFrom = nodeH >= 0 && op_tl_kind(nodeH) !== 11 ? op_tl_rel(nodeH, 0) : -1;
  // 검사는 트리를 바꾸기 전에 한다: 실패하면 자식은 그대로이고 예외만 난다
  if (shadowPre !== null) shadowPre(ph, nodeH >= 0 && op_tl_kind(nodeH) !== 11 ? op_tl_rel(nodeH, 0) : -1);
  // DOM "replace all": 자식을 앞에서부터 하나씩 떼므로(그때마다 자리는 0이다) 부모 안의 경계는 모두 (부모, 0)이 된다.
  // 떼기 전에 어느 경계가 부모 자신이거나 그 안에 있는지 찾아 둔다(떼고 나면 안쪽을 알 수 없다).
  // 조각을 넣으면 그 자식들도 조각에서 먼저 떨어진다(조각 안의 끝점은 모두 (조각, 0)). 다른 부모에서 옮겨 오는 노드는 그쪽에서의 제거도 따르는데,
  // 부모 안에서 오는 것이면 위의 "자식 떼기"에 이미 들어 있어 `prep`이 앞서 찾은 끝점을 빼 준다(두 번 옮기지 않는다).
  let rg = null;
  if (rangesOn()) {
    const foundParent = rangeHook.prep(ph);
    const isFragNode = nodeH >= 0 && op_tl_kind(nodeH) === 11;
    rg = {
      parent: foundParent,
      frag: isFragNode ? rangeHook.prep(nodeH) : null,
      moved: movedFrom >= 0 && movedFrom !== ph ? rangeHook.prep(nodeH, foundParent) : null,
      movedIdx: movedFrom >= 0 && movedFrom !== ph ? indexOfHandle(nodeH) : -1,
    };
  }
  const s = op_tl_replace_all(ph, nodeH);
  if (s !== 0 && s !== SCRIPTS_QUEUED) throwStatus(s, "replaceChildren");
  if (rg !== null) {
    rangeHook.moveTo(rg.parent, ph, 0);
    if (rg.frag !== null) rangeHook.moveTo(rg.frag, nodeH, 0);
    if (rg.moved !== null) rangeHook.remove(rg.moved, movedFrom, rg.movedIdx);
  }
  if (g0 !== undefined) for (const c of removedH) registerTop(c, g0);
  if (nodeH >= 0) afterMove(gc, oldTop, nodeH, ph);
  if (childHookOn()) {
    // 옮겨 오는 노드의 옛 자리에서의 제거도 remove 단계다
    if (movedFrom >= 0) childHook.run(movedFrom, [nodeH], "remove");
    childHook.run(ph, removedH, "remove");
    childHook.run(ph, addedH, "insert");
  }
  if (on &&(removedH.length > 0 || addedH.length > 0)) {
    for (const c of removedW) sink.transient(parent, c);
    const addedW = wrapAll(addedH);
    // 조각을 넣을 때는 억제 플래그와 상관없이 조각 쪽 제거 기록이 남는다(DOM insert의 조각 단계)
    if (nodeH >= 0 && addedW.length > 0 && op_tl_kind(nodeH) === 11) {
      sink.record({ type: "childList", target: wrap(nodeH), addedNodes: [], removedNodes: addedW, previousSibling: null, nextSibling: null });
    }
    sink.record({ type: "childList", target: parent, addedNodes: addedW, removedNodes: removedW, previousSibling: null, nextSibling: null });
  }
  if (s === SCRIPTS_QUEUED && scriptHook !== null) scriptHook();
}

/**
 * DOM의 "replace": `child`(`parent`의 자식)를 `node`(노드 또는 조각)로 바꾼다. 기록은 부모 쪽 한 건이고(추가·제거를 함께 담는다),
 * `node`가 다른 부모에서 왔으면 그쪽에 제거 기록이 먼저 남는다. 검사는 교체로 한다(문서 요소를 다른 요소로 바꿀 수 있다).
 */
function replaceNodeCore(parent, node, child) {
  const ph = acc.h(parent);
  const nh = acc.h(node);
  const chh = acc.h(child);
  const on = sinkOn();
  const isFrag = op_tl_kind(nh) === 11;
  const oldParent = isFrag || nh === chh ? -1 : op_tl_rel(nh, 0);
  let rmPrev = -1;
  let rmNext = -1;
  let addedH = null;
  let prevH = -1;
  let refH = -1;
  if (on) {
    if (oldParent >= 0) { rmPrev = op_tl_rel(nh, 4); rmNext = op_tl_rel(nh, 3); }
    addedH = isFrag ? op_tl_children(nh, false) : [nh];
    prevH = op_tl_rel(chh, 4);
    refH = op_tl_rel(chh, 3);
    if (refH === nh) refH = op_tl_rel(nh, 3);
  }
  const hookH = childHookOn() ? (isFrag ? op_tl_children(nh, false) : [nh]) : null;
  const gc = treeGroup(nh);
  const oldTop = groupTop(nh);
  const g0 = treeGroup(chh);
  if (shadowPre !== null) shadowPre(ph, oldParent);
  // live range(DOM "replace"): 먼저 child를 떼고(자리 ci), 그다음 기준 자식(child의 다음 형제) 앞에 node를 넣으며(그 자리는 child를 뗀 뒤의 것), 그 안에서
  // node를 옛 부모에서 떼는 일이 따른다. 모두 바꾸기 전의 트리에서 재 둔다.
  let rg = null;
  if (rangesOn() && nh !== chh) {
    const ci = indexOfHandle(chh);
    let ref = op_tl_rel(chh, 3);
    if (ref === nh) ref = op_tl_rel(nh, 3);
    let oi = oldParent >= 0 ? indexOfHandle(nh) : -1;
    if (oi >= 0 && oldParent === ph && oi > ci) oi -= 1;
    // 끝점이 어느 노드 안에 있는지는 트리를 바꾸기 전에 찾아 둔다. node가 child의 후손이면 child를 뗄 때 node 안의 끝점도 (부모, ci)로 가므로,
    // 뒤따르는 "node를 옛 부모에서 떼기"는 그 끝점을 다시 옮기지 않는다(떼어진 child 안에 남지 않는다): `prep`의 두 번째 인자가 앞서 찾은 끝점을 뺀다
    const foundChild = rangeHook.prep(chh);
    rg = {
      ci,
      bi: ref >= 0 ? indexOfHandle(ref) - 1 : -1,
      n: isFrag ? op_tl_children(nh, false).length : 1,
      oi,
      foundChild,
      fragFound: isFrag ? rangeHook.prep(nh) : null,
      movedFound: oldParent >= 0 ? rangeHook.prep(nh, foundChild) : null,
    };
  }
  const s = op_tl_replace_child(ph, nh, chh);
  if (s !== 0 && s !== SCRIPTS_QUEUED) throwStatus(s, "replaceChild");
  if (rg !== null) {
    rangeHook.remove(rg.foundChild, ph, rg.ci);
    if (rg.fragFound !== null) rangeHook.moveTo(rg.fragFound, nh, 0);
    if (rg.bi >= 0) rangeHook.insert(ph, rg.bi, rg.n);
    if (rg.movedFound !== null) rangeHook.remove(rg.movedFound, oldParent, rg.oi);
  }
  if (g0 !== undefined && chh !== nh) registerTop(chh, g0);
  afterMove(gc, oldTop, nh, ph);
  if (hookH !== null) {
    if (oldParent >= 0) childHook.run(oldParent, [nh], "remove");
    childHook.run(ph, [chh], "remove");
    childHook.run(ph, hookH, "insert");
  }
  if (on) {
    if (oldParent >= 0) {
      const op = wrap(oldParent);
      sink.transient(op, node);
      sink.record({ type: "childList", target: op, addedNodes: [], removedNodes: [node], previousSibling: wrap(rmPrev), nextSibling: wrap(rmNext) });
    }
    sink.transient(parent, child);
    const addedW = wrapAll(addedH);
    if (isFrag && addedW.length > 0) {
      sink.record({ type: "childList", target: node, addedNodes: [], removedNodes: addedW, previousSibling: null, nextSibling: null });
    }
    sink.record({ type: "childList", target: parent, addedNodes: addedW, removedNodes: [child], previousSibling: wrap(prevH), nextSibling: wrap(refH) });
  }
  if (s === SCRIPTS_QUEUED && scriptHook !== null) scriptHook();
}

function setAttributeCore(el, name, value) {
  const h = acc.h(el);
  const on = sinkOn();
  const hooked = attrHookOn();
  const nm = (on || hooked) && op_tl_ns(h) === 0 ? name.toLowerCase() : name;
  const old = on || hooked ? op_tl_attr_get(h, nm) : null;
  if (shadowPre !== null && (name.toLowerCase() === "slot" || name.toLowerCase() === "name")) shadowPre(op_tl_rel(h, 0), h);
  const s = op_tl_attr_set(h, name, value);
  if (s !== 0 && s !== SCRIPTS_QUEUED) throwStatus(s, "setAttribute");
  if (on) sink.record({ type: "attributes", target: el, attributeName: nm, attributeNamespace: null, oldValue: old });
  if (hooked) attrHook.run(el, nm, old, value);
  // 연결된 시작 전 script 요소에 src가 처음 생겼다(HTML "script element"의 준비 조건)
  if (s === SCRIPTS_QUEUED && scriptHook !== null) scriptHook();
}

function removeAttributeCore(el, name) {
  const h = acc.h(el);
  const on = sinkOn();
  const hooked = attrHookOn();
  const nm = (on || hooked) && op_tl_ns(h) === 0 ? name.toLowerCase() : name;
  const old = on || hooked ? op_tl_attr_get(h, nm) : null;
  if (shadowPre !== null && (name.toLowerCase() === "slot" || name.toLowerCase() === "name")) shadowPre(op_tl_rel(h, 0), h);
  if (op_tl_attr_remove(h, name)) {
    if (on) sink.record({ type: "attributes", target: el, attributeName: nm, attributeNamespace: null, oldValue: old });
    if (hooked) attrHook.run(el, nm, old, null);
  }
}

/** `adj`는 [offset, count, 새 글자 수]: DOM "replace data"의 live range 보정에 쓴다(없으면 글자 전체를 바꾸는 것이다). */
function setData(node, data, adj = undefined) {
  const h = acc.h(node);
  const on = sinkOn();
  const old = on ? op_tl_data_get(h) : null;
  const ro = rangesOn() ? (adj ?? [0, op_tl_data_get(h).length, data.length]) : null;
  const s = op_tl_data_set(h, data);
  if (s !== 0) throwStatus(s, "data");
  if (ro !== null) rangeHook.data(node, ro[0], ro[1], ro[2]);
  if (on) sink.record({ type: "characterData", target: node, oldValue: old });
}

const insertNode = reacting(insertNodeCore);
const removeNode = reacting(removeNodeCore);
const replaceAll = reacting(replaceAllCore);
const replaceNode = reacting(replaceNodeCore);
const setAttribute = reacting(setAttributeCore);
const removeAttribute = reacting(removeAttributeCore);

export {
  PS, ROOT, setReactionHook, withReactions, rootGroup, setAccessors, setResolver, setSink, peek, wrap, wrapAll, register, regroup, liveDetached, stats,
  insertNode, removeNode, replaceAll, replaceNode, setAttribute, removeAttribute, setData, throwStatus, sinkOn, setChildHook, shadowBeforeAssign, setScriptHook,
  setWriteHook, runWriteHook, setAttrHook, setShadowPre, setRangeHook, rangeEvent,
};
