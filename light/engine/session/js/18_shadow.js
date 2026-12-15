// slotchange: shadow tree의 슬롯에 배정된 노드가 바뀌면 그 슬롯에 `slotchange`(bubbles, composed 아님)를 보낸다.
// 근거: WHATWG DOM 4.2.2.? "signal a slot change"(신호 슬롯 목록을 mutation observer 마이크로태스크에서 비움), 4.2.2 "assign slottables"
// (배정이 바뀌면 신호), 4.2.2 "insert"/"remove"(대체 내용이 쓰이는 슬롯의 자식이 바뀌어도 신호).
// 구현: 표준처럼 변경 때마다 슬롯을 다시 배정하지 않고, 변경 직전에 영향 받는 shadow root의 슬롯 배정을 찍어 두었다가
// 마이크로태스크에서 변경 뒤와 비교한다. 비용을 아끼려고 `slotchange` 리스너가 처음 생길 때부터만 추적한다(그 전의 변경은 알림이 없다).
import { op_tl_slot_map, op_tl_shadow_root, op_tl_shadow_info, op_tl_top, op_tl_children } from "ext:core/ops";
import { Event, fireTrusted, setSlotchangeHook } from "ext:tl/01_events.js";
import { wrap, setShadowPre } from "ext:tl/03_registry.js";

/** 변경 직전의 슬롯 배정: shadow root 핸들 -> Map(슬롯 -> 배정 목록). */
const dirty = new Map();
let scheduled = false;

/** 슬롯 하나의 비교용 값: 배정된 노드, 비었으면 대체 내용(자식)에 -1 표지를 붙인 것. */
function entryOf(slot, assigned) {
  return assigned.length > 0 ? assigned : [-1, ...op_tl_children(slot, false)];
}

function snapshot(root) {
  const m = new Map();
  for (const [slot, ...assigned] of op_tl_slot_map(root)) m.set(slot, entryOf(slot, assigned));
  return m;
}

const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);

function affectedRoots(p, out) {
  if (p < 0) return;
  const sr = op_tl_shadow_root(p);
  if (sr >= 0) out.add(sr);
  const top = op_tl_top(p);
  if (op_tl_shadow_info(top).length > 0) out.add(top);
}

/** 03_registry.js가 구조·`slot`/`name` 속성 변경 직전에 부른다. `a`·`b`는 영향 받을 수 있는 노드 핸들(-1이면 없음). */
function pre(a, b) {
  const roots = new Set();
  affectedRoots(a, roots);
  affectedRoots(b, roots);
  for (const r of roots) if (!dirty.has(r)) dirty.set(r, snapshot(r));
  if (roots.size > 0 && !scheduled) {
    scheduled = true;
    Promise.resolve().then(flush);
  }
}

function flush() {
  scheduled = false;
  const items = [...dirty];
  dirty.clear();
  for (const [root, before] of items) {
    for (const [slot, ...assigned] of op_tl_slot_map(root)) {
      const now = entryOf(slot, assigned);
      const prev = before.get(slot);
      // 새로 생긴 슬롯은 배정된 노드가 있을 때만 신호(빈 슬롯은 "바뀐 것"이 아니다)
      const changed = prev === undefined ? assigned.length > 0 : !same(prev, now);
      if (changed) fireTrusted(wrap(slot), new Event("slotchange", { bubbles: true }));
    }
  }
}

setSlotchangeHook(() => setShadowPre(pre));
