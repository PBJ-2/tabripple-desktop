// NodeFilter·TreeWalker·NodeIterator, IntersectionObserver·ResizeObserver·PerformanceObserver, performance 항목(mark·measure).
// 근거: WHATWG DOM 6(트리 순회: "traverse children", "traverse siblings", NodeIterator), W3C Intersection Observer(알림 한 번 묶음),
// Resize Observer, User Timing(mark·measure), Performance Timeline(getEntries 계열), Performance Observer.
//
// 레이아웃이 없으므로 관찰자들은 다음 모형을 따른다(좌표를 꾸미지 않는다).
//  - IntersectionObserver: 문서에 연결된 대상은 뷰포트 안에 있다고 본다. observe하면 한 번 isIntersecting=true, ratio=1로 알린다.
//    크기·좌표는 0(boundingClientRect·intersectionRect)이고 rootBounds는 null이다. 이후 변화는 알리지 않는다(스크롤·크기가 없다).
//    이렇게 하는 까닭: 화면에 들어올 때 내용을 채우는 지연 로딩 사이트가 읽기 엔진에서 빈 채로 남지 않게 하기 위해서다.
//  - ResizeObserver: 크기가 없으므로 어떤 알림도 보내지 않는다.
//  - PerformanceObserver: 지원하는 항목 종류가 mark·measure뿐이며, 그 항목이 생길 때 알린다.
import { op_tl_now, op_tl_is_connected } from "ext:core/ops";
import { domError, toDOMString, toDouble, requireArgs, isCallable, isObject, iface, constants, defProp } from "ext:tl/00_idl.js";
import { reportError, later } from "ext:tl/01_events.js";
import { Node, Document, hOf } from "ext:tl/04_nodes.js";
import { DOMRect, DOMRectReadOnly } from "ext:tl/13_style.js";

// ---- NodeFilter

function NodeFilter() {
  throw new TypeError("Illegal constructor");
}
constants(NodeFilter, {
  FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 0x1, SHOW_ATTRIBUTE: 0x2, SHOW_TEXT: 0x4,
  SHOW_CDATA_SECTION: 0x8, SHOW_ENTITY_REFERENCE: 0x10, SHOW_ENTITY: 0x20, SHOW_PROCESSING_INSTRUCTION: 0x40, SHOW_COMMENT: 0x80,
  SHOW_DOCUMENT: 0x100, SHOW_DOCUMENT_TYPE: 0x200, SHOW_DOCUMENT_FRAGMENT: 0x400, SHOW_NOTATION: 0x800,
});

const ACCEPT = 1;
const REJECT = 2;
const SKIP = 3;
const WALKER_TOKEN = {};

/** DOM 6.1: 노드 하나를 거른다. 필터를 부르는 동안 같은 순회기를 다시 부르면 InvalidStateError. */
function filterNode(state, node) {
  if (state.active) throw domError("InvalidStateError", "The traversal is already running (re-entrant filter).");
  const bit = 1 << (node.nodeType - 1);
  if ((bit & state.whatToShow) === 0) return SKIP;
  if (state.filter === null) return ACCEPT;
  state.active = true;
  try {
    const f = state.filter;
    const result = isCallable(f) ? f.call(undefined, node) : f.acceptNode(node);
    return Number(result) & 0xffff;
  } finally {
    state.active = false;
  }
}

function convertFilter(filter) {
  if (filter === null || filter === undefined) return null;
  if (!isCallable(filter) && !(isObject(filter) && isCallable(filter.acceptNode))) throw new TypeError("The provided callback is not a function or an object with acceptNode.");
  return filter;
}

class TreeWalker {
  #s;
  constructor(token, root, whatToShow, filter) {
    if (token !== WALKER_TOKEN) throw new TypeError("Illegal constructor");
    this.#s = { root, current: root, whatToShow, filter, active: false };
  }
  get root() { return this.#s.root; }
  get whatToShow() { return this.#s.whatToShow; }
  get filter() { return this.#s.filter; }
  get currentNode() { return this.#s.current; }
  set currentNode(v) {
    if (!(v instanceof Node)) throw new TypeError("Failed to set the 'currentNode' property on 'TreeWalker': The provided value is not of type 'Node'.");
    this.#s.current = v;
  }
  parentNode() {
    const s = this.#s;
    let node = s.current;
    while (node !== null && node !== s.root) {
      node = node.parentNode;
      if (node !== null && filterNode(s, node) === ACCEPT) return (s.current = node);
    }
    return null;
  }
  firstChild() { return this.#children(true); }
  lastChild() { return this.#children(false); }
  previousSibling() { return this.#siblings(false); }
  nextSibling() { return this.#siblings(true); }
  previousNode() {
    const s = this.#s;
    let node = s.current;
    while (node !== s.root) {
      let sibling = node.previousSibling;
      while (sibling !== null) {
        node = sibling;
        let result = filterNode(s, node);
        while (result !== REJECT && node.lastChild !== null) {
          node = node.lastChild;
          result = filterNode(s, node);
        }
        if (result === ACCEPT) return (s.current = node);
        sibling = node.previousSibling;
      }
      if (node === s.root || node.parentNode === null) return null;
      node = node.parentNode;
      if (filterNode(s, node) === ACCEPT) return (s.current = node);
    }
    return null;
  }
  nextNode() {
    const s = this.#s;
    let node = s.current;
    let result = ACCEPT;
    for (;;) {
      while (result !== REJECT && node.firstChild !== null) {
        node = node.firstChild;
        result = filterNode(s, node);
        if (result === ACCEPT) return (s.current = node);
      }
      let sibling = null;
      let temporary = node;
      while (temporary !== null) {
        if (temporary === s.root) return null;
        sibling = temporary.nextSibling;
        if (sibling !== null) { node = sibling; break; }
        temporary = temporary.parentNode;
      }
      if (sibling === null) return null;
      result = filterNode(s, node);
      if (result === ACCEPT) return (s.current = node);
    }
  }
  #children(first) {
    const s = this.#s;
    let node = first ? s.current.firstChild : s.current.lastChild;
    while (node !== null) {
      const result = filterNode(s, node);
      if (result === ACCEPT) return (s.current = node);
      if (result === SKIP) {
        const child = first ? node.firstChild : node.lastChild;
        if (child !== null) { node = child; continue; }
      }
      while (node !== null) {
        const sibling = first ? node.nextSibling : node.previousSibling;
        if (sibling !== null) { node = sibling; break; }
        const parent = node.parentNode;
        if (parent === null || parent === s.root || parent === s.current) return null;
        node = parent;
      }
    }
    return null;
  }
  #siblings(next) {
    const s = this.#s;
    let node = s.current;
    if (node === s.root) return null;
    for (;;) {
      let sibling = next ? node.nextSibling : node.previousSibling;
      while (sibling !== null) {
        node = sibling;
        const result = filterNode(s, node);
        if (result === ACCEPT) return (s.current = node);
        sibling = next ? node.firstChild : node.lastChild;
        if (result === REJECT || sibling === null) sibling = next ? node.nextSibling : node.previousSibling;
      }
      node = node.parentNode;
      if (node === null || node === s.root) return null;
      if (filterNode(s, node) === ACCEPT) return null;
    }
  }
}
iface(TreeWalker);

/** 문서 순서에서 root 안의 다음 노드(없으면 null). */
function following(node, root) {
  if (node.firstChild !== null) return node.firstChild;
  for (let n = node; n !== null && n !== root; n = n.parentNode) {
    if (n.nextSibling !== null) return n.nextSibling;
  }
  return null;
}
/** 문서 순서에서 root 안의 이전 노드(없으면 null). */
function preceding(node, root) {
  if (node === root) return null;
  let sibling = node.previousSibling;
  if (sibling === null) return node.parentNode;
  while (sibling.lastChild !== null) sibling = sibling.lastChild;
  return sibling;
}

// NodeIterator: 표준의 "pre-removing steps"(제거되는 노드에 맞춰 기준 노드를 옮기는 일)는 하지 않는다. 순회 중 기준 노드를 트리에서 떼면
// 다음 호출이 떼어진 노드의 이웃을 따라간다.
class NodeIterator {
  #s;
  constructor(token, root, whatToShow, filter) {
    if (token !== WALKER_TOKEN) throw new TypeError("Illegal constructor");
    this.#s = { root, reference: root, before: true, whatToShow, filter, active: false };
  }
  get root() { return this.#s.root; }
  get referenceNode() { return this.#s.reference; }
  get pointerBeforeReferenceNode() { return this.#s.before; }
  get whatToShow() { return this.#s.whatToShow; }
  get filter() { return this.#s.filter; }
  nextNode() { return this.#traverse(true); }
  previousNode() { return this.#traverse(false); }
  detach() {}
  #traverse(next) {
    const s = this.#s;
    let node = s.reference;
    let before = s.before;
    for (;;) {
      if (next) {
        if (!before) {
          node = following(node, s.root);
          if (node === null) return null;
        } else {
          before = false;
        }
      } else if (before) {
        node = preceding(node, s.root);
        if (node === null) return null;
      } else {
        before = true;
      }
      if (filterNode(s, node) === ACCEPT) break;
    }
    s.reference = node;
    s.before = before;
    return node;
  }
}
iface(NodeIterator);

function checkRoot(method, root) {
  if (!(root instanceof Node)) throw new TypeError(`Failed to execute '${method}' on 'Document': parameter 1 is not of type 'Node'.`);
}
defProp(Document.prototype, "createTreeWalker", {
  value: function createTreeWalker(root, whatToShow = 0xffffffff, filter = null) {
    requireArgs(arguments.length, 1, "Document", "createTreeWalker");
    checkRoot("createTreeWalker", root);
    return new TreeWalker(WALKER_TOKEN, root, whatToShow >>> 0, convertFilter(filter));
  },
  writable: true, enumerable: true, configurable: true,
});
defProp(Document.prototype, "createNodeIterator", {
  value: function createNodeIterator(root, whatToShow = 0xffffffff, filter = null) {
    requireArgs(arguments.length, 1, "Document", "createNodeIterator");
    checkRoot("createNodeIterator", root);
    return new NodeIterator(WALKER_TOKEN, root, whatToShow >>> 0, convertFilter(filter));
  },
  writable: true, enumerable: true, configurable: true,
});

// ---- Selection: 읽기에는 선택 영역이 없다. 범위(Range)를 만들 수 없으므로 항상 비어 있고, 선택을 만드는 호출은 오류로 알린다

const SEL_TOKEN = {};
class Selection {
  constructor(token) {
    if (token !== SEL_TOKEN) throw new TypeError("Illegal constructor");
  }
  get anchorNode() { return null; }
  get anchorOffset() { return 0; }
  get focusNode() { return null; }
  get focusOffset() { return 0; }
  get isCollapsed() { return true; }
  get rangeCount() { return 0; }
  get type() { return "None"; }
  get direction() { return "none"; }
  getRangeAt() { throw domError("IndexSizeError", "Failed to execute 'getRangeAt' on 'Selection': 0 is not a valid index."); }
  removeAllRanges() {}
  empty() {}
  addRange() { throw domError("NotSupportedError", "Failed to execute 'addRange' on 'Selection': ranges are not supported by this reader."); }
  collapse() { throw domError("NotSupportedError", "Failed to execute 'collapse' on 'Selection': selections are not supported by this reader."); }
  selectAllChildren() { throw domError("NotSupportedError", "Failed to execute 'selectAllChildren' on 'Selection': selections are not supported by this reader."); }
  containsNode() { return false; }
  toString() { return ""; }
}
iface(Selection);
const selectionObject = Object.create(Selection.prototype);
const getSelection = function getSelection() { return selectionObject; };
defProp(Document.prototype, "getSelection", { value: getSelection, writable: true, enumerable: true, configurable: true });

// ---- IntersectionObserver

const IO_TOKEN = {};
class IntersectionObserverEntry {
  #e;
  constructor(token, e) {
    if (token !== IO_TOKEN) throw new TypeError("Illegal constructor");
    this.#e = e;
  }
  get time() { return this.#e.time; }
  get rootBounds() { return null; }
  get boundingClientRect() { return this.#e.rect; }
  get intersectionRect() { return this.#e.rect; }
  get isIntersecting() { return true; }
  get intersectionRatio() { return 1; }
  get target() { return this.#e.target; }
  get isVisible() { return true; }
}
iface(IntersectionObserverEntry);

class IntersectionObserver {
  #callback; #root; #margin; #thresholds; #targets = new Set(); #queue = []; #scheduled = false;
  constructor(callback, options = {}) {
    requireArgs(arguments.length, 1, "IntersectionObserver", "constructor");
    if (!isCallable(callback)) throw new TypeError("Failed to construct 'IntersectionObserver': The callback provided as parameter 1 is not a function.");
    this.#callback = callback;
    this.#root = options?.root ?? null;
    this.#margin = options?.rootMargin === undefined ? "0px 0px 0px 0px" : toDOMString(options.rootMargin);
    const t = options?.threshold ?? 0;
    this.#thresholds = Object.freeze(Array.isArray(t) ? t.map(Number) : [Number(t)]);
  }
  get root() { return this.#root; }
  get rootMargin() { return this.#margin; }
  get thresholds() { return this.#thresholds; }
  observe(target) {
    requireArgs(arguments.length, 1, "IntersectionObserver", "observe");
    if (!(target instanceof Node) || target.nodeType !== 1) throw new TypeError("Failed to execute 'observe' on 'IntersectionObserver': parameter 1 is not of type 'Element'.");
    if (this.#targets.has(target)) return;
    this.#targets.add(target);
    this.#queue.push({ target, time: op_tl_now(), rect: new DOMRectReadOnly(0, 0, 0, 0) });
    this.#schedule();
  }
  unobserve(target) {
    this.#targets.delete(target);
    this.#queue = this.#queue.filter((e) => e.target !== target);
  }
  disconnect() {
    this.#targets.clear();
    this.#queue = [];
  }
  takeRecords() {
    const out = this.#queue.map((e) => new IntersectionObserverEntry(IO_TOKEN, e));
    this.#queue = [];
    return out;
  }
  #schedule() {
    if (this.#scheduled) return;
    this.#scheduled = true;
    // "update the rendering"에 해당하는 다음 task에서 한 번에 알린다
    later(() => {
      this.#scheduled = false;
      if (this.#queue.length === 0) return;
      const entries = this.takeRecords().filter((e) => op_tl_is_connected(hOf(e.target)));
      if (entries.length === 0) return;
      try {
        this.#callback.call(this, entries, this);
      } catch (e) {
        reportError(e);
      }
    }, 0);
  }
}
iface(IntersectionObserver);

// ---- ResizeObserver: 크기가 없으므로 알림은 없다

class ResizeObserverEntry {
  constructor() { throw new TypeError("Illegal constructor"); }
}
iface(ResizeObserverEntry);
class ResizeObserver {
  #targets = new Set();
  constructor(callback) {
    requireArgs(arguments.length, 1, "ResizeObserver", "constructor");
    if (!isCallable(callback)) throw new TypeError("Failed to construct 'ResizeObserver': The callback provided as parameter 1 is not a function.");
  }
  observe(target) {
    requireArgs(arguments.length, 1, "ResizeObserver", "observe");
    if (!(target instanceof Node) || target.nodeType !== 1) throw new TypeError("Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.");
    this.#targets.add(target);
  }
  unobserve(target) { this.#targets.delete(target); }
  disconnect() { this.#targets.clear(); }
}
iface(ResizeObserver);

// ---- performance: mark·measure·항목 목록, PerformanceObserver

const entries = [];
const observers = new Set();
const PE_TOKEN = {};
class PerformanceEntry {
  #e;
  constructor(token, e) {
    if (token !== PE_TOKEN) throw new TypeError("Illegal constructor");
    this.#e = e;
  }
  get name() { return this.#e.name; }
  get entryType() { return this.#e.entryType; }
  get startTime() { return this.#e.startTime; }
  get duration() { return this.#e.duration; }
  toJSON() { return { name: this.name, entryType: this.entryType, startTime: this.startTime, duration: this.duration }; }
}
iface(PerformanceEntry);
class PerformanceMark extends PerformanceEntry {
  #detail;
  constructor(token, e) { super(token, e); this.#detail = e.detail; }
  get detail() { return this.#detail; }
}
iface(PerformanceMark);
class PerformanceMeasure extends PerformanceEntry {
  #detail;
  constructor(token, e) { super(token, e); this.#detail = e.detail; }
  get detail() { return this.#detail; }
}
iface(PerformanceMeasure);

function addEntry(e) {
  const obj = e.entryType === "mark" ? new PerformanceMark(PE_TOKEN, e) : new PerformanceMeasure(PE_TOKEN, e);
  entries.push(obj);
  if (entries.length > 5000) entries.shift(); // 무한히 쌓이지 않게 오래된 것부터 버린다
  for (const o of observers) o.deliver(obj);
  return obj;
}
// 요청·응답 단계는 시간 원점(0), 문서 처리 단계는 지금으로 본다(단계별 시각을 따로 재지 않는다)
const TIMING_AT_ORIGIN = new Set([
  "navigationStart", "unloadEventStart", "unloadEventEnd", "redirectStart", "redirectEnd", "fetchStart", "domainLookupStart", "domainLookupEnd",
  "connectStart", "connectEnd", "secureConnectionStart", "requestStart", "responseStart", "responseEnd", "domLoading",
]);
const TIMING_AT_NOW = new Set(["domInteractive", "domContentLoadedEventStart", "domContentLoadedEventEnd", "domComplete", "loadEventStart", "loadEventEnd"]);
function markTime(name) {
  // User Timing: PerformanceTiming의 속성 이름도 표식 이름으로 쓸 수 있다. 이 읽기에서 문서의 시작은 시간 원점이다.
  if (TIMING_AT_ORIGIN.has(name)) return 0;
  if (TIMING_AT_NOW.has(name)) return op_tl_now();
  const m = [...entries].reverse().find((x) => x.entryType === "mark" && x.name === name);
  if (m === undefined) throw domError("SyntaxError", `Failed to execute 'measure' on 'Performance': The mark '${name}' does not exist.`);
  return m.startTime;
}

function installPerformance(Performance) {
  const proto = Performance.prototype;
  const def = (name, fn) => defProp(proto, name, { value: fn, writable: true, enumerable: true, configurable: true });
  def("mark", function mark(name, options = {}) {
    requireArgs(arguments.length, 1, "Performance", "mark");
    const startTime = options?.startTime === undefined ? op_tl_now() : toDouble(options.startTime);
    return addEntry({ name: toDOMString(name), entryType: "mark", startTime, duration: 0, detail: options?.detail ?? null });
  });
  def("measure", function measure(name, startOrOptions = undefined, endMark = undefined) {
    requireArgs(arguments.length, 1, "Performance", "measure");
    let start = 0;
    let end = op_tl_now();
    let detail = null;
    if (isObject(startOrOptions)) {
      if (startOrOptions.start !== undefined) start = typeof startOrOptions.start === "number" ? startOrOptions.start : markTime(toDOMString(startOrOptions.start));
      if (startOrOptions.end !== undefined) end = typeof startOrOptions.end === "number" ? startOrOptions.end : markTime(toDOMString(startOrOptions.end));
      else if (startOrOptions.duration !== undefined) end = start + Number(startOrOptions.duration);
      detail = startOrOptions.detail ?? null;
    } else {
      if (startOrOptions !== undefined) start = markTime(toDOMString(startOrOptions));
      if (endMark !== undefined) end = markTime(toDOMString(endMark));
    }
    return addEntry({ name: toDOMString(name), entryType: "measure", startTime: start, duration: end - start, detail });
  });
  def("getEntries", function getEntries() { return entries.slice(); });
  def("getEntriesByType", function getEntriesByType(type) {
    requireArgs(arguments.length, 1, "Performance", "getEntriesByType");
    type = toDOMString(type);
    return entries.filter((e) => e.entryType === type);
  });
  def("getEntriesByName", function getEntriesByName(name, type = undefined) {
    requireArgs(arguments.length, 1, "Performance", "getEntriesByName");
    name = toDOMString(name);
    return entries.filter((e) => e.name === name && (type === undefined || e.entryType === type));
  });
  const clear = (kind) => function (name = undefined) {
    for (let i = entries.length - 1; i >= 0; i--) {
      if (entries[i].entryType === kind && (name === undefined || entries[i].name === toDOMString(name))) entries.splice(i, 1);
    }
  };
  def("clearMarks", clear("mark"));
  def("clearMeasures", clear("measure"));
  // 리소스 타이밍 버퍼는 받지 않으므로 버퍼 크기 조정은 받아 주되 아무것도 하지 않는다
  def("clearResourceTimings", function clearResourceTimings() {});
  def("setResourceTimingBufferSize", function setResourceTimingBufferSize() {});
}

class PerformanceObserver {
  #callback; #types = new Set(); #buffer = [];
  constructor(callback) {
    requireArgs(arguments.length, 1, "PerformanceObserver", "constructor");
    if (!isCallable(callback)) throw new TypeError("Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.");
    this.#callback = callback;
  }
  static get supportedEntryTypes() { return Object.freeze(["mark", "measure"]); }
  observe(options = {}) {
    const types = options?.entryTypes ?? (options?.type === undefined ? [] : [options.type]);
    for (const t of types) if (t === "mark" || t === "measure") this.#types.add(t);
    if (this.#types.size > 0) observers.add(this);
    if (options?.buffered) {
      for (const e of entries) if (this.#types.has(e.entryType)) this.deliver(e);
    }
  }
  disconnect() {
    observers.delete(this);
    this.#types.clear();
    this.#buffer = [];
  }
  takeRecords() {
    const out = this.#buffer;
    this.#buffer = [];
    return out;
  }
  deliver(entry) {
    if (!this.#types.has(entry.entryType)) return;
    this.#buffer.push(entry);
    if (this.#buffer.length > 1) return;
    later(() => {
      const list = this.takeRecords();
      if (list.length === 0) return;
      try {
        this.#callback.call(this, { getEntries: () => list.slice(), getEntriesByType: (t) => list.filter((e) => e.entryType === t), getEntriesByName: (n) => list.filter((e) => e.name === n) }, this);
      } catch (e) {
        reportError(e);
      }
    }, 0);
  }
}
iface(PerformanceObserver);

export {
  NodeFilter, TreeWalker, NodeIterator, IntersectionObserver, IntersectionObserverEntry, ResizeObserver, ResizeObserverEntry,
  PerformanceEntry, PerformanceMark, PerformanceMeasure, PerformanceObserver, installPerformance, Selection, getSelection,
};
void DOMRect;
