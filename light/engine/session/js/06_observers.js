// MutationObserver. 근거: WHATWG DOM 4.3(MutationObserver, "queue a mutation record", "notify mutation observers",
// transient registered observers). 변경마다 동기로 부르지 않고 microtask에서 한 번에 전달한다.
// 관찰 대상 등록은 대상 wrapper에 묶인 목록(WeakMap)에 있으므로, 대상이 회수되면 등록도 함께 사라진다.
import { op_tl_ancestors, op_tl_observer_round } from "ext:core/ops";
import { domError, toDOMString, toBoolean, requireArgs, isCallable, isObject, iface, illegal } from "ext:tl/00_idl.js";
import { reportError } from "ext:tl/01_events.js";
import { staticNodeList } from "ext:tl/02_collections.js";
import { peek, setSink } from "ext:tl/03_registry.js";
import { hOf, isNode } from "ext:tl/04_nodes.js";

const regs = new WeakMap(); // 노드 wrapper -> 등록 배열 { observer, options, source }
const pending = new Set(); // 전달할 기록이 쌓인 관찰자
const withTransient = new Set(); // 일시 등록을 가진 관찰자(다음 알림 microtask에서 모두 지운다)
const enqueue = globalThis.queueMicrotask;
let totalRegs = 0;
let notifyQueued = false;
let nextId = 1;

class MutationRecord {
  #r;
  constructor(r, token) {
    if (token !== RECORD_TOKEN) throw new TypeError("Illegal constructor");
    this.#r = r;
  }
  // DOM 4.3.? MutationRecord의 읽기 전용 속성 아홉 개: 속성 이름 -> 기록에 담아 둔 칸 이름
  static {
    const slots = {
      type: "type", target: "target", addedNodes: "added", removedNodes: "removed", previousSibling: "previousSibling",
      nextSibling: "nextSibling", attributeName: "attributeName", attributeNamespace: "attributeNamespace", oldValue: "oldValue",
    };
    for (const attr of Object.keys(slots)) {
      const slot = slots[attr];
      Object.defineProperty(MutationRecord.prototype, attr, {
        get() { return this.#r[slot]; },
        configurable: true,
      });
    }
  }
}
const RECORD_TOKEN = {};
iface(MutationRecord);

function convertOptions(init) {
  if (init !== undefined && init !== null && !isObject(init)) throw new TypeError("Failed to execute 'observe' on 'MutationObserver': The provided value is not of type 'MutationObserverInit'.");
  const i = init ?? {};
  const o = {
    childList: toBoolean(i.childList),
    subtree: toBoolean(i.subtree),
    attributes: i.attributes === undefined ? undefined : toBoolean(i.attributes),
    characterData: i.characterData === undefined ? undefined : toBoolean(i.characterData),
    attributeOldValue: i.attributeOldValue === undefined ? undefined : toBoolean(i.attributeOldValue),
    characterDataOldValue: i.characterDataOldValue === undefined ? undefined : toBoolean(i.characterDataOldValue),
    attributeFilter: i.attributeFilter === undefined ? undefined : Array.from(i.attributeFilter, toDOMString),
  };
  if (o.attributes === undefined && (o.attributeOldValue !== undefined || o.attributeFilter !== undefined)) o.attributes = true;
  if (o.characterData === undefined && o.characterDataOldValue !== undefined) o.characterData = true;
  o.attributes ??= false;
  o.characterData ??= false;
  o.attributeOldValue ??= false;
  o.characterDataOldValue ??= false;
  const err = (m) => new TypeError(`Failed to execute 'observe' on 'MutationObserver': ${m}`);
  if (!o.childList && !o.attributes && !o.characterData) throw err("The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.");
  if (o.attributeOldValue && !o.attributes) throw err("The options object may only set 'attributeOldValue' to true when 'attributes' is true or not present.");
  if (o.attributeFilter !== undefined && !o.attributes) throw err("The options object may only set 'attributeFilter' when 'attributes' is true or not present.");
  if (o.characterDataOldValue && !o.characterData) throw err("The options object may only set 'characterDataOldValue' to true when 'characterData' is true or not present.");
  return o;
}

function addReg(node, reg) {
  let list = regs.get(node);
  if (list === undefined) regs.set(node, (list = []));
  list.push(reg);
  totalRegs++;
}

function dropRegs(node, pred) {
  const list = regs.get(node);
  if (list === undefined) return;
  for (let i = list.length - 1; i >= 0; i--) {
    if (pred(list[i])) { list.splice(i, 1); totalRegs--; }
  }
}

let internals;
class MutationObserver {
  #cb; #records = []; #nodes = new Set(); #transient = new Set(); #id = nextId++;
  constructor(callback) {
    requireArgs(arguments.length, 1, "MutationObserver", "constructor");
    if (!isCallable(callback)) throw new TypeError("Failed to construct 'MutationObserver': The callback provided as parameter 1 is not a function.");
    this.#cb = callback;
  }
  observe(target, options = undefined) {
    MutationObserver.#b(this);
    requireArgs(arguments.length, 1, "MutationObserver", "observe");
    if (!isNode(target)) throw new TypeError("Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'.");
    const o = convertOptions(options);
    const list = regs.get(target);
    const existing = list?.find((r) => r.observer === this && r.source === null);
    if (existing !== undefined) {
      // 같은 대상을 다시 관찰하면 옵션만 바꾸고, 이 등록에서 생긴 일시 등록은 지운다
      for (const n of this.#transient) dropRegs(n, (r) => r.observer === this && r.source === existing);
      existing.options = o;
    } else {
      addReg(target, { observer: this, options: o, source: null });
      this.#nodes.add(new WeakRef(target));
    }
  }
  disconnect() {
    MutationObserver.#b(this);
    for (const ref of this.#nodes) {
      const n = ref.deref();
      if (n !== undefined) dropRegs(n, (r) => r.observer === this);
    }
    for (const n of this.#transient) dropRegs(n, (r) => r.observer === this);
    this.#nodes.clear();
    this.#transient.clear();
    withTransient.delete(this);
    this.#records = [];
    pending.delete(this);
  }
  takeRecords() {
    MutationObserver.#b(this);
    const r = this.#records;
    this.#records = [];
    return r.map((x) => new MutationRecord(x, RECORD_TOKEN));
  }
  static #b(o) {
    if (!(#cb in o)) throw illegal();
    return o;
  }
  static {
    internals = {
      push(o, rec) { o.#records.push(rec); pending.add(o); },
      id: (o) => o.#id,
      flush(o) {
        const records = o.#records;
        o.#records = [];
        return records;
      },
      callback: (o) => o.#cb,
      addTransient(o, node) { o.#transient.add(node); withTransient.add(o); },
      /** DOM "notify mutation observers" 단계: 이 관찰자의 일시 등록을 모두 지운다(기록이 있든 없든). */
      clearTransient(o) {
        for (const n of o.#transient) dropRegs(n, (r) => r.observer === o && r.source !== null);
        o.#transient.clear();
      },
    };
  }
}
iface(MutationObserver);

function chainOf(node) {
  const chain = [node];
  for (const a of op_tl_ancestors(hOf(node))) {
    const w = peek(a);
    if (w !== undefined) chain.push(w);
  }
  return chain;
}

function queueRecord(rec) {
  const interested = new Map(); // 관찰자 -> oldValue를 원하는 등록이 하나라도 있는가
  for (const node of chainOf(rec.target)) {
    const list = regs.get(node);
    if (list === undefined) continue;
    for (const r of list) {
      const o = r.options;
      if (node !== rec.target && !o.subtree) continue;
      if (rec.type === "attributes") {
        if (!o.attributes) continue;
        if (o.attributeFilter !== undefined && (!o.attributeFilter.includes(rec.attributeName) || rec.attributeNamespace !== null)) continue;
      } else if (rec.type === "characterData") {
        if (!o.characterData) continue;
      } else if (!o.childList) {
        continue;
      }
      // "queue a mutation record": 같은 관찰자의 등록이 겹치면 oldValue를 요청한 등록이 하나라도 있을 때 옛 값을 남긴다
      const wantsOld = (rec.type === "attributes" && o.attributeOldValue) || (rec.type === "characterData" && o.characterDataOldValue);
      interested.set(r.observer, interested.get(r.observer) === true || wantsOld);
    }
  }
  for (const [observer, wantsOld] of interested) {
    const old = wantsOld ? rec.oldValue : null;
    internals.push(observer, {
      type: rec.type,
      target: rec.target,
      added: staticNodeList(rec.addedNodes ?? []),
      removed: staticNodeList(rec.removedNodes ?? []),
      previousSibling: rec.previousSibling ?? null,
      nextSibling: rec.nextSibling ?? null,
      attributeName: rec.attributeName ?? null,
      attributeNamespace: rec.attributeNamespace ?? null,
      oldValue: old,
    });
  }
  if (interested.size > 0) scheduleNotify();
}

function scheduleNotify() {
  if (notifyQueued) return;
  notifyQueued = true;
  enqueue(notify);
}

function notify() {
  notifyQueued = false;
  // 알림 집합은 기록이 있거나 일시 등록이 있는 관찰자(생성 순서)다. 일시 등록만 있고 기록이 없는 관찰자도 알림마다 잡고 있던 노드를 놓는다
  const observers = [...new Set([...pending, ...withTransient])].sort((a, b) => internals.id(a) - internals.id(b));
  pending.clear();
  for (const mo of observers) {
    // DOM "notify mutation observers": 관찰자마다 그 관찰자의 기록을 꺼내기 직전에 그 관찰자의 일시 등록만 지운다.
    // 아직 차례가 안 된 관찰자의 일시 등록은 앞 관찰자의 콜백이 도는 동안 살아 있어서 그 사이의 변경을 계속 받는다.
    if (withTransient.delete(mo)) internals.clearTransient(mo);
    const records = internals.flush(mo);
    if (records.length === 0) continue;
    if (!op_tl_observer_round()) {
      for (const m of withTransient) internals.clearTransient(m);
      withTransient.clear();
      return;
    }
    try {
      internals.callback(mo).call(mo, records.map((x) => new MutationRecord(x, RECORD_TOKEN)), mo);
    } catch (e) {
      reportError(e);
    }
  }
}

setSink({
  active: () => totalRegs > 0,
  record: queueRecord,
  /** 노드가 `parent` 아래에서 떨어질 때: 부모 쪽 하위 트리 관찰자가 떨어진 노드 안의 변경도 알림 전까지 계속 보게 한다. */
  transient(parent, node) {
    for (const anc of chainOf(parent)) {
      const list = regs.get(anc);
      if (list === undefined) continue;
      for (const r of list.slice()) {
        if (r.options.subtree) {
          addReg(node, { observer: r.observer, options: r.options, source: r });
          internals.addTransient(r.observer, node);
        }
      }
    }
    // 정리를 예약한다: 이 일시 등록이 기록을 만들지 않더라도 다음 알림 microtask가 지운다
    if (withTransient.size > 0) scheduleNotify();
  },
});

export { MutationObserver, MutationRecord };
