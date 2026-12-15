// Node 계층: Node·CharacterData·Text·Comment·DocumentType·DocumentFragment·Element·Attr·Document.
// 근거: WHATWG DOM 4(노드 트리, ParentNode·ChildNode·NonDocumentTypeChildNode 믹스인, Element, Document),
// 7(DOMTokenList·dataset은 HTML 3.2.6), WebIDL(속성 변환·brand check).
// 구조 변경은 03_registry.js의 함수가 하고(정체성·MutationObserver 기록 포함) 여기서는 인자 검사와 표준 단계만 맡는다.
import {
  op_tl_kind, op_tl_ns, op_tl_ns_uri, op_tl_local, op_tl_top, op_tl_top_composed, op_tl_rel, op_tl_children, op_tl_is_connected,
  op_tl_contains, op_tl_cmp, op_tl_doc_part, op_tl_template_content, op_tl_text_content, op_tl_data_get, op_tl_clone,
  op_tl_create_element, op_tl_create_data, op_tl_attr_get, op_tl_attr_names, op_tl_query, op_tl_by_id, op_tl_collect,
  op_tl_html_get, op_tl_parse_fragment, op_tl_epoch, op_tl_doc_url, op_tl_url_parse, op_tl_cookie_get, op_tl_cookie_set, op_tl_doc_write,
  op_tl_event_path, op_tl_attach_shadow, op_tl_shadow_root, op_tl_shadow_info, op_tl_assigned_slot,
} from "ext:core/ops";
import {
  domError, illegal, toDOMString, toUnsignedLong, requireArgs, iface, constants, isObject, INTERNAL, defProp,
} from "ext:tl/00_idl.js";
import { EventTarget, Event, CustomEvent, UIEvent, kPath, pathEntry, defineEventHandlers, fireTrusted } from "ext:tl/01_events.js";
import {
  liveNodeList, staticNodeList, liveHTMLCollection, liveNamedNodeMap, makeTokenList,
} from "ext:tl/02_collections.js";
import {
  ROOT, setAccessors, peek, wrap, wrapAll, register, insertNode, removeNode, replaceAll, replaceNode, setAttribute, removeAttribute,
  setData, throwStatus, runWriteHook, rangeEvent, withReactions,
} from "ext:tl/03_registry.js";

const XHTML_NS = "http://www.w3.org/1999/xhtml";
const NONE_NS = "\u0000none"; // 이름 공간 없는 요소(createElementNS(null, ...))를 나타내는 내부 표지

let windowRef = null;
function setWindow(w) { windowRef = w; }
let readyState = "loading";
let currentScript = null;

let hOf;
let isNode;
let childNodesOf;
class Node extends EventTarget {
  #h;
  #g = null;
  #cn = null;
  constructor(token, h) {
    super();
    if (token !== INTERNAL) throw new TypeError("Illegal constructor");
    this.#h = h;
    register(this, h);
  }
  static #b(o) {
    if (!(#h in o)) throw illegal();
    return o;
  }
  static {
    setAccessors({
      h: (o) => Node.#b(o).#h,
      g: (o) => o.#g,
      setG: (o, g) => { o.#g = g; },
    });
    hOf = (o) => Node.#b(o).#h;
    isNode = (o) => isObject(o) && #h in o;
    childNodesOf = (o) => (o.#cn ??= liveNodeList(() => op_tl_children(o.#h, false), wrap));
  }
  get nodeType() { return KIND_TYPE[op_tl_kind(hOf(this))]; }
  get nodeName() { return nodeNameOf(this); }
  get baseURI() { return documentBaseURL(); }
  get isConnected() { return op_tl_is_connected(hOf(this)); }
  get ownerDocument() { return op_tl_kind(hOf(this)) === 9 ? null : wrap(ROOT); }
  get parentNode() { return wrap(op_tl_rel(hOf(this), 0)); }
  get parentElement() { const p = wrap(op_tl_rel(hOf(this), 0)); return p !== null && op_tl_kind(hOf(p)) === 1 ? p : null; }
  get childNodes() { return childNodesOf(this); }
  get firstChild() { return wrap(op_tl_rel(hOf(this), 1)); }
  get lastChild() { return wrap(op_tl_rel(hOf(this), 2)); }
  get nextSibling() { return wrap(op_tl_rel(hOf(this), 3)); }
  get previousSibling() { return wrap(op_tl_rel(hOf(this), 4)); }
  get nodeValue() {
    const h = hOf(this);
    const k = op_tl_kind(h);
    return k === 3 || k === 8 ? op_tl_data_get(h) : null;
  }
  set nodeValue(v) {
    const h = hOf(this);
    const k = op_tl_kind(h);
    if (k === 3 || k === 8) setData(this, v === null ? "" : toDOMString(v));
  }
  get textContent() {
    const h = hOf(this);
    const k = op_tl_kind(h);
    if (k === 9 || k === 10) return null;
    if (k === 3 || k === 8) return op_tl_data_get(h);
    return op_tl_text_content(h);
  }
  set textContent(v) {
    const h = hOf(this);
    const k = op_tl_kind(h);
    const s = v === null || v === undefined ? "" : toDOMString(v);
    if (k === 3 || k === 8) { setData(this, s); return; }
    if (k !== 1 && k !== 11) return;
    let th = -1;
    if (s !== "") {
      th = op_tl_create_data(3, s);
      if (th < 0) throw domError("QuotaExceededError", "The document has too many nodes.");
    }
    replaceAll(this, th);
  }
  hasChildNodes() { return op_tl_rel(hOf(this), 1) >= 0; }
  // DOM "getRootNode": 기본은 부모 사슬의 꼭대기(shadow tree 안이면 shadow root), `composed`이면 host를 건너 올라간 shadow-including root
  getRootNode(options = undefined) {
    const h = hOf(this);
    return wrap(isObject(options) && options.composed ? op_tl_top_composed(h) : op_tl_top(h));
  }
  contains(other) {
    requireArgs(arguments.length, 1, "Node", "contains");
    if (other === null) return false;
    if (!isNode(other)) throw new TypeError("Failed to execute 'contains' on 'Node': parameter 1 is not of type 'Node'.");
    return op_tl_contains(hOf(this), hOf(other));
  }
  compareDocumentPosition(other) {
    requireArgs(arguments.length, 1, "Node", "compareDocumentPosition");
    if (!isNode(other)) throw new TypeError("Failed to execute 'compareDocumentPosition' on 'Node': parameter 1 is not of type 'Node'.");
    return op_tl_cmp(hOf(this), hOf(other));
  }
  isSameNode(other) { return other === this; }
  // DOM 4.4 "equals": 종류, 종류별 속성, 자식 수와 차례대로 같은 자식. 깊은 트리에서 호출 스택이 넘치지 않게 목록으로 돈다
  isEqualNode(other) {
    if (other === null || other === undefined) return false;
    checkNode(other, "isEqualNode", 1);
    const todo = [[hOf(this), hOf(other)]];
    while (todo.length > 0) {
      const [a, b] = todo.pop();
      const kind = op_tl_kind(a);
      if (kind !== op_tl_kind(b)) return false;
      if (kind === 1) {
        if (op_tl_ns_uri(a) !== op_tl_ns_uri(b) || op_tl_local(a) !== op_tl_local(b)) return false;
        const na = op_tl_attr_names(a);
        const nb = op_tl_attr_names(b);
        if (na.length !== nb.length) return false;
        for (const n of na) if (op_tl_attr_get(a, n) !== op_tl_attr_get(b, n)) return false;
      } else if (kind === 3 || kind === 8 || kind === 10) {
        if (op_tl_data_get(a) !== op_tl_data_get(b)) return false;
      }
      const ca = op_tl_children(a, false);
      const cb = op_tl_children(b, false);
      if (ca.length !== cb.length) return false;
      for (let i = 0; i < ca.length; i++) todo.push([ca[i], cb[i]]);
    }
    return true;
  }
  cloneNode(deep = false) {
    const h = op_tl_clone(hOf(this), !!deep);
    if (h === -2) throw domError("NotSupportedError", "Cloning a Document node is not supported.");
    if (h === -4) throw domError("QuotaExceededError", "The clone would exceed the document limits.");
    if (h < 0) throw domError("InvalidStateError", "The node cannot be cloned.");
    if (cloneHook !== null && cloneHook.active()) copyCloneState(hOf(this), h, !!deep);
    return wrap(h);
  }
  appendChild(node) {
    requireArgs(arguments.length, 1, "Node", "appendChild");
    checkNode(node, "appendChild", 1);
    insertNode(this, node, null);
    return node;
  }
  insertBefore(node, child) {
    requireArgs(arguments.length, 2, "Node", "insertBefore");
    checkNode(node, "insertBefore", 1);
    if (child !== null && child !== undefined) checkNode(child, "insertBefore", 2);
    insertNode(this, node, child ?? null);
    return node;
  }
  removeChild(child) {
    requireArgs(arguments.length, 1, "Node", "removeChild");
    checkNode(child, "removeChild", 1);
    if (op_tl_rel(hOf(child), 0) !== hOf(this)) throw domError("NotFoundError", "Failed to execute 'removeChild' on 'Node': The node to be removed is not a child of this node.");
    removeNode(child);
    return child;
  }
  replaceChild(node, child) {
    requireArgs(arguments.length, 2, "Node", "replaceChild");
    checkNode(node, "replaceChild", 1);
    checkNode(child, "replaceChild", 2);
    if (op_tl_rel(hOf(child), 0) !== hOf(this)) throw domError("NotFoundError", "Failed to execute 'replaceChild' on 'Node': The node to be replaced is not a child of this node.");
    if (node === child) return child;
    replaceNode(this, node, child);
    return child;
  }
  normalize() {
    let n = this.firstChild;
    while (n !== null) {
      if (n.nodeType === 3) {
        // DOM "normalize": 이어진 글자 노드를 n에 합친다. 합쳐지는 노드 안의 live range 경계는 먼저 n 안의 같은 자리로 옮기고, 그다음에 떼어 낸다
        const run = [];
        for (let m = n.nextSibling; m !== null && m.nodeType === 3; m = m.nextSibling) run.push(m);
        if (run.length > 0) {
          const start = n.data.length;
          let tail = "";
          for (const m of run) tail += m.data;
          // 표준의 순서: 먼저 n의 글자를 늘리고(replace data), 그다음 경계를 옮기고, 마지막에 뗀다
          setData(n, n.data + tail, [start, 0, tail.length]);
          let length = start;
          for (const m of run) {
            rangeEvent("merge", n, m, length);
            length += m.data.length;
          }
          for (const m of run) removeNode(m);
        }
        if (n.data === "") { const a = n.nextSibling; removeNode(n); n = a; continue; }
      } else if (n.nodeType === 1) {
        n.normalize();
      }
      n = n.nextSibling;
    }
  }
  // DOM "dispatch"의 event path. 경로는 네이티브 트리에서 만든다(슬롯·shadow 경계·retargeting은 Rust가 정한다):
  // 아직 wrapper가 없는 노드도 wrapper를 만들어 경로에 넣는다(composedPath가 어떤 wrapper를 이미 만들었는지에 좌우되지 않게).
  [kPath](event) {
    const flat = op_tl_event_path(hOf(this), event.composed);
    const path = [];
    let lastAdjusted = -1;
    for (let i = 0; i < flat.length; i += 4) {
      const adj = flat[i + 1];
      path.push(pathEntry(wrap(flat[i]), adj >= 0 ? wrap(adj) : null, flat[i + 2] === 1, flat[i + 3] === 1));
      if (adj >= 0) lastAdjusted = adj;
    }
    // 문서에서 끝나는 경로는 window로 이어진다(load 이벤트는 문서가 window로 넘기지 않는다)
    if (windowRef !== null && flat.length > 0 && flat[flat.length - 4] === ROOT && event.type !== "load") path.push(pathEntry(windowRef, null));
    // 가장 바깥의 shadow-adjusted target이 아직 shadow tree 안이면 이벤트가 shadow 밖으로 나가지 못한 것이다(끝난 뒤 event.target을 비운다)
    path.clearTargets = lastAdjusted >= 0 && op_tl_shadow_info(op_tl_top(lastAdjusted)).length > 0;
    return path;
  }
}
// HTML "cloning steps"(폼 컨트롤의 값·checkedness 복사)는 05_html.js가 등록한다. 상태를 가진 wrapper가 하나도 없으면 훑지 않는다.
let cloneHook = null;
function setCloneHook(h) { cloneHook = h; }
/** 원본(`sh`)과 복제본(`ch`)의 하위 트리를 같은 순서로 짝지어 가며 복제 단계를 적용한다(wrapper가 있는 원본만 상태가 있다). */
function copyCloneState(sh, ch, deep) {
  const stack = [sh, ch];
  while (stack.length > 0) {
    const b = stack.pop();
    const a = stack.pop();
    const src = peek(a);
    if (src !== undefined) cloneHook.copy(src, () => wrap(b));
    if (!deep) continue;
    const as = op_tl_children(a, false);
    const bs = op_tl_children(b, false);
    for (let i = 0; i < as.length && i < bs.length; i++) stack.push(as[i], bs[i]);
    const ta = op_tl_template_content(a);
    const tb = op_tl_template_content(b);
    if (ta >= 0 && tb >= 0) stack.push(ta, tb);
  }
}

/** 노드 wrapper마다 한 번만 만드는 값(SameObject 속성)을 둔다. 페이지에 보이는 속성을 늘리지 않으려고 WeakMap에 둔다. */
const memos = new WeakMap();
function memo(o, key, make) {
  let m = memos.get(o);
  if (m === undefined) memos.set(o, (m = {}));
  return m[key] ?? (m[key] = make());
}
const KIND_TYPE = { 1: 1, 3: 3, 8: 8, 9: 9, 10: 10, 11: 11 };

{
  // DOM 4.4: 노드 종류 상수는 1부터 순서대로, 문서 위치 상수는 비트 하나씩이다.
  const kinds = ["ELEMENT", "ATTRIBUTE", "TEXT", "CDATA_SECTION", "ENTITY_REFERENCE", "ENTITY", "PROCESSING_INSTRUCTION", "COMMENT", "DOCUMENT", "DOCUMENT_TYPE", "DOCUMENT_FRAGMENT", "NOTATION"];
  const positions = ["DISCONNECTED", "PRECEDING", "FOLLOWING", "CONTAINS", "CONTAINED_BY", "IMPLEMENTATION_SPECIFIC"];
  const table = {};
  kinds.forEach((name, i) => { table[`${name}_NODE`] = i + 1; });
  positions.forEach((name, i) => { table[`DOCUMENT_POSITION_${name}`] = 1 << i; });
  constants(Node, table);
}
iface(Node);

function checkNode(o, method, n) {
  if (!isNode(o)) throw new TypeError(`Failed to execute '${method}' on 'Node': parameter ${n} is not of type 'Node'.`);
}

function nodeNameOf(n) {
  const h = hOf(n);
  switch (op_tl_kind(h)) {
    case 1: return tagNameOf(h);
    case 3: return "#text";
    case 8: return "#comment";
    case 9: return "#document";
    case 10: return op_tl_data_get(h);
    default: return "#document-fragment";
  }
}

function tagNameOf(h) {
  const local = op_tl_local(h);
  return op_tl_ns(h) === 0 ? local.toUpperCase() : local;
}

// ---- 문서 기준 주소

let baseCache = { epoch: -1, doc: "", url: "" };
function documentBaseURL() {
  const e = op_tl_epoch();
  const du = op_tl_doc_url();
  if (baseCache.epoch === e && baseCache.doc === du) return baseCache.url;
  let base = du;
  const r = op_tl_query(ROOT, "base[href]", 0);
  if (r.length > 0 && r[0] >= 0) {
    const p = op_tl_url_parse(op_tl_attr_get(r[0], "href") ?? "", du);
    if (p) base = p.href;
  }
  baseCache = { epoch: e, doc: du, url: base };
  return base;
}
/** 문서 기준 주소로 풀어 낸 절대 주소(풀 수 없으면 null). */
function resolveURL(rel) {
  const p = op_tl_url_parse(rel, documentBaseURL());
  return p ? p.href : null;
}

// ---- ChildNode·ParentNode 믹스인 도구

function convertNodes(nodes) {
  const conv = (x) => {
    if (isNode(x)) return x;
    const h = op_tl_create_data(3, toDOMString(x));
    if (h < 0) throw domError("QuotaExceededError", "The document has too many nodes.");
    return wrap(h);
  };
  if (nodes.length === 1) return conv(nodes[0]);
  const frag = wrap(op_tl_create_data(5, ""));
  for (const n of nodes) insertNode(frag, conv(n), null);
  return frag;
}

function viableSibling(self, nodes, dir) {
  let s = dir > 0 ? self.nextSibling : self.previousSibling;
  while (s !== null && nodes.includes(s)) s = dir > 0 ? s.nextSibling : s.previousSibling;
  return s;
}

const ChildNodeMixin = {
  before(...nodes) {
    const parent = this.parentNode;
    if (parent === null) return;
    const prev = viableSibling(this, nodes, -1);
    // 이 메서드 전체가 [CEReactions] 하나다: 조각에 모으며 떼 내는 일과 삽입의 반응이 한 element queue에 쌓인다
    withReactions(() => {
      const node = convertNodes(nodes);
      insertNode(parent, node, prev === null ? parent.firstChild : prev.nextSibling);
    });
  },
  after(...nodes) {
    const parent = this.parentNode;
    if (parent === null) return;
    const next = viableSibling(this, nodes, 1);
    withReactions(() => insertNode(parent, convertNodes(nodes), next));
  },
  replaceWith(...nodes) {
    const parent = this.parentNode;
    if (parent === null) return;
    const next = viableSibling(this, nodes, 1);
    withReactions(() => {
      const node = convertNodes(nodes);
      if (this.parentNode === parent) {
        // 자기 자신으로 바꾸는 `c.replaceWith(c)`도 DOM의 replace 단계가 처리한다(자리를 지킨다)
        replaceNode(parent, node, this);
      } else {
        insertNode(parent, node, next);
      }
    });
  },
  remove() {
    if (op_tl_rel(hOf(this), 0) >= 0) removeNode(this);
  },
};

function firstElementFrom(h, forward) {
  let c = op_tl_rel(h, forward ? 1 : 2);
  while (c >= 0 && op_tl_kind(c) !== 1) c = op_tl_rel(c, forward ? 3 : 4);
  return c;
}
function siblingElement(h, forward) {
  let c = op_tl_rel(h, forward ? 3 : 4);
  while (c >= 0 && op_tl_kind(c) !== 1) c = op_tl_rel(c, forward ? 3 : 4);
  return wrap(c);
}

function queryError(r, method) {
  if (r.length > 0 && r[0] < -1) {
    if (r[0] === -2) throw domError("SyntaxError", `Failed to execute '${method}': the provided selector is invalid or unsupported.`);
    throw domError("QuotaExceededError", `Failed to execute '${method}': the selector would take too much work on this document.`);
  }
}

const ParentNodeMixin = {
  prepend(...nodes) {
    withReactions(() => {
      const n = convertNodes(nodes);
      insertNode(this, n, this.firstChild);
    });
  },
  append(...nodes) {
    withReactions(() => insertNode(this, convertNodes(nodes), null));
  },
  replaceChildren(...nodes) {
    withReactions(() => replaceAll(this, nodes.length === 0 ? -1 : hOf(convertNodes(nodes))));
  },
  querySelector(selectors) {
    requireArgs(arguments.length, 1, "Element", "querySelector");
    const r = op_tl_query(hOf(this), toDOMString(selectors), 0);
    queryError(r, "querySelector");
    return r.length > 0 ? wrap(r[0]) : null;
  },
  querySelectorAll(selectors) {
    requireArgs(arguments.length, 1, "Element", "querySelectorAll");
    const r = op_tl_query(hOf(this), toDOMString(selectors), 1);
    queryError(r, "querySelectorAll");
    return staticNodeList(wrapAll(r));
  },
};
const parentGetters = {
  children: { get() { return memo(this, "children", () => liveHTMLCollection(() => op_tl_children(hOf(this), true), wrap)); } },
  firstElementChild: { get() { return wrap(firstElementFrom(hOf(this), true)); } },
  lastElementChild: { get() { return wrap(firstElementFrom(hOf(this), false)); } },
  childElementCount: { get() { return op_tl_children(hOf(this), true).length; } },
};

function mixin(proto, methods, getters) {
  for (const k of Object.getOwnPropertyNames(methods)) {
    defProp(proto, k, { value: methods[k], writable: true, configurable: true, enumerable: true });
  }
  if (getters) for (const k of Object.getOwnPropertyNames(getters)) defProp(proto, k, { ...getters[k], configurable: true, enumerable: true });
}
const siblingGetters = {
  previousElementSibling: { get() { return siblingElement(hOf(this), false); } },
  nextElementSibling: { get() { return siblingElement(hOf(this), true); } },
};

// ---- CharacterData

class CharacterData extends Node {
  get data() { return op_tl_data_get(hOf(this)); }
  set data(v) { setData(this, v === null ? "" : toDOMString(v)); }
  get length() { return op_tl_data_get(hOf(this)).length; }
  substringData(offset, count) {
    requireArgs(arguments.length, 2, "CharacterData", "substringData");
    const d = op_tl_data_get(hOf(this));
    offset = toUnsignedLong(offset); count = toUnsignedLong(count);
    if (offset > d.length) throw domError("IndexSizeError", "The offset is greater than the node's length.");
    return d.substring(offset, offset + count);
  }
  appendData(data) {
    requireArgs(arguments.length, 1, "CharacterData", "appendData");
    const d = op_tl_data_get(hOf(this));
    const add = toDOMString(data);
    setData(this, d + add, [d.length, 0, add.length]);
  }
  insertData(offset, data) {
    requireArgs(arguments.length, 2, "CharacterData", "insertData");
    this.replaceData(offset, 0, data);
  }
  deleteData(offset, count) {
    requireArgs(arguments.length, 2, "CharacterData", "deleteData");
    this.replaceData(offset, count, "");
  }
  replaceData(offset, count, data) {
    requireArgs(arguments.length, 3, "CharacterData", "replaceData");
    const d = op_tl_data_get(hOf(this));
    offset = toUnsignedLong(offset); count = toUnsignedLong(count);
    if (offset > d.length) throw domError("IndexSizeError", "The offset is greater than the node's length.");
    const add = toDOMString(data);
    // DOM "replace data": count는 남은 글자 수로 줄인다
    setData(this, d.substring(0, offset) + add + d.substring(Math.min(d.length, offset + count)), [offset, Math.min(count, d.length - offset), add.length]);
  }
}
mixin(CharacterData.prototype, ChildNodeMixin, siblingGetters);
iface(CharacterData);

class Text extends CharacterData {
  constructor(data, h) {
    super(INTERNAL, data === INTERNAL ? h : newData(3, data === undefined ? "" : toDOMString(data)));
  }
  get wholeText() {
    let n = this;
    while (n.previousSibling !== null && n.previousSibling.nodeType === 3) n = n.previousSibling;
    let out = "";
    while (n !== null && n.nodeType === 3) { out += n.data; n = n.nextSibling; }
    return out;
  }
  splitText(offset) {
    requireArgs(arguments.length, 1, "Text", "splitText");
    const d = this.data;
    offset = toUnsignedLong(offset);
    if (offset > d.length) throw domError("IndexSizeError", "The offset is greater than the node's length.");
    const tail = wrap(newData(3, d.substring(offset)));
    const parent = this.parentNode;
    if (parent !== null) {
      insertNode(parent, tail, this.nextSibling);
      // DOM "split a Text node": 넣은 뒤 offset 뒤의 경계는 새 노드로 옮기고, 이 노드 바로 뒤를 가리키던 부모의 경계는 하나 늘린다
      rangeEvent("split", this, offset, tail);
    }
    setData(this, d.substring(0, offset), [offset, d.length - offset, 0]);
    return tail;
  }
}
iface(Text);

class Comment extends CharacterData {
  constructor(data, h) {
    super(INTERNAL, data === INTERNAL ? h : newData(4, data === undefined ? "" : toDOMString(data)));
  }
}
iface(Comment);

function newData(kind, s) {
  const h = op_tl_create_data(kind, s);
  if (h < 0) throw domError("QuotaExceededError", "The document has too many nodes.");
  return h;
}

class DocumentType extends Node {
  get name() { return op_tl_data_get(hOf(this)); }
  get publicId() { return ""; }
  get systemId() { return ""; }
}
mixin(DocumentType.prototype, ChildNodeMixin);
iface(DocumentType);

class DocumentFragment extends Node {
  constructor(a, h) {
    super(INTERNAL, a === INTERNAL ? h : newData(5, ""));
  }
  getElementById(id) {
    requireArgs(arguments.length, 1, "DocumentFragment", "getElementById");
    return wrap(op_tl_by_id(hOf(this), toDOMString(id)));
  }
}
mixin(DocumentFragment.prototype, ParentNodeMixin, parentGetters);
iface(DocumentFragment);

// ---- ShadowRoot (DOM 4.2.2, 4.8): host가 달고 있는 shadow tree의 루트. 모드·플래그는 Rust가 쥐고 여기서는 읽기만 한다.

const shadowInfoOf = (o) => op_tl_shadow_info(hOf(o));
class ShadowRoot extends DocumentFragment {
  constructor(a, h) {
    if (a !== INTERNAL) throw new TypeError("Illegal constructor");
    super(INTERNAL, h);
  }
  get host() { return wrap(shadowInfoOf(this)[0]); }
  get mode() { return shadowInfoOf(this)[1] === 1 ? "closed" : "open"; }
  get slotAssignment() { return shadowInfoOf(this)[2] === 1 ? "manual" : "named"; }
  get delegatesFocus() { return shadowInfoOf(this)[3] === 1; }
  get clonable() { return shadowInfoOf(this)[4] === 1; }
  get serializable() { return shadowInfoOf(this)[5] === 1; }
  // 포커스 상태를 따로 두지 않는다: shadow tree 안의 활성 요소는 없다
  get activeElement() { shadowInfoOf(this); return null; }
  get innerHTML() { return op_tl_html_get(hOf(this), false); }
  set innerHTML(v) {
    const info = shadowInfoOf(this);
    replaceAll(this, parseFragmentFor(info[0], v === null ? "" : toDOMString(v)));
  }
  /** HTML `setHTMLUnsafe`: 선언적 shadow root를 허용하는 조각 파싱으로 내용을 바꾼다(정화기는 지원하지 않는다). */
  setHTMLUnsafe(html) {
    requireArgs(arguments.length, 1, "ShadowRoot", "setHTMLUnsafe");
    const info = shadowInfoOf(this);
    replaceAll(this, parseFragmentFor(info[0], toDOMString(html), true));
  }
}
defineEventHandlers(ShadowRoot.prototype, ["slotchange"]);
iface(ShadowRoot);

// ---- Element

class Attr {
  #el; #name;
  constructor(el, name) { this.#el = el; this.#name = name; }
  get name() { return this.#name; }
  get localName() { return this.#name; }
  get namespaceURI() { return null; }
  get prefix() { return null; }
  get specified() { return true; }
  get ownerElement() { return this.#el; }
  get value() { return this.#el.getAttribute(this.#name) ?? ""; }
  set value(v) { this.#el.setAttribute(this.#name, v); }
  get nodeName() { return this.#name; }
  get nodeValue() { return this.value; }
  get textContent() { return this.value; }
}
iface(Attr);

function camelToData(p) {
  return "data-" + p.replace(/[A-Z]/g, (m) => "-" + m.toLowerCase());
}
function dataToCamel(n) {
  return n.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
}

function makeDataset(el) {
  const names = () => op_tl_attr_names(hOf(el)).filter((n) => n.startsWith("data-") && !/[A-Z]/.test(n));
  return new Proxy(Object.create(null), {
    get(_, p) { return typeof p === "string" ? el.getAttribute(camelToData(p)) ?? undefined : undefined; },
    set(_, p, v) {
      if (typeof p !== "string") return false;
      if (/-[a-z]/.test(p)) throw domError("SyntaxError", "The property name contains a hyphen followed by a lowercase letter.");
      el.setAttribute(camelToData(p), toDOMString(v));
      return true;
    },
    deleteProperty(_, p) { if (typeof p === "string") el.removeAttribute(camelToData(p)); return true; },
    has(_, p) { return typeof p === "string" && el.hasAttribute(camelToData(p)); },
    ownKeys() { return names().map(dataToCamel); },
    getOwnPropertyDescriptor(_, p) {
      if (typeof p !== "string") return undefined;
      const v = el.getAttribute(camelToData(p));
      return v === null ? undefined : { value: v, writable: true, enumerable: true, configurable: true };
    },
  });
}

/** `declarative`는 `<template shadowrootmode>`를 shadow root로 만드는가(`setHTMLUnsafe`만 켠다: HTML "fragment parsing algorithm"의 allowDeclarativeShadowRoots). */
function parseFragmentFor(ctxH, html, declarative = false) {
  const fh = op_tl_parse_fragment(ctxH, html, declarative);
  if (fh === -2) throw domError("QuotaExceededError", "The markup is nested too deeply.");
  if (fh < 0) throw domError("QuotaExceededError", "The document has too many nodes.");
  return fh;
}

class Element extends Node {
  #cl = null; #ds = null; #attrs = null;
  get namespaceURI() { const u = op_tl_ns_uri(hOf(this)); return u === NONE_NS ? null : u; }
  get prefix() { return null; }
  get localName() { return op_tl_local(hOf(this)); }
  get tagName() { return tagNameOf(hOf(this)); }
  get id() { return this.getAttribute("id") ?? ""; }
  set id(v) { this.setAttribute("id", v); }
  get className() { return this.getAttribute("class") ?? ""; }
  set className(v) { this.setAttribute("class", v); }
  get classList() {
    return (this.#cl ??= makeTokenList(() => this.getAttribute("class"), (v) => this.setAttribute("class", v), () => this.hasAttribute("class")));
  }
  get attributes() {
    return (this.#attrs ??= liveNamedNodeMap(() => op_tl_attr_names(hOf(this)), (n) => new Attr(this, n)));
  }
  get dataset() { return (this.#ds ??= makeDataset(this)); }
  get slot() { return this.getAttribute("slot") ?? ""; }
  set slot(v) { this.setAttribute("slot", v); }
  /** DOM `attachShadow`: 허용 목록의 요소와 valid custom element 이름에만 달 수 있고, 이미 달린 요소는 거절한다(선언적으로 만든 같은 모드의 root는 비워서 돌려준다). */
  attachShadow(init) {
    requireArgs(arguments.length, 1, "Element", "attachShadow");
    const fail = (m) => new TypeError(`Failed to execute 'attachShadow' on 'Element': ${m}`);
    if (!isObject(init)) throw fail("The provided value is not of type 'ShadowRootInit'.");
    const mode = init.mode === undefined ? "undefined" : toDOMString(init.mode);
    if (mode !== "open" && mode !== "closed") throw fail(`Failed to read the 'mode' property from 'ShadowRootInit': The provided value '${mode}' is not a valid enum value of type ShadowRootMode.`);
    const assignment = init.slotAssignment === undefined ? "named" : toDOMString(init.slotAssignment);
    if (assignment !== "named" && assignment !== "manual") throw fail(`Failed to read the 'slotAssignment' property from 'ShadowRootInit': The provided value '${assignment}' is not a valid enum value of type SlotAssignmentMode.`);
    const flags = (mode === "closed" ? 1 : 0) | (assignment === "manual" ? 2 : 0) | (init.delegatesFocus ? 4 : 0) | (init.clonable ? 8 : 0) | (init.serializable ? 16 : 0);
    const h = op_tl_attach_shadow(hOf(this), flags);
    if (h === -1) throw domError("NotSupportedError", "Failed to execute 'attachShadow' on 'Element': This element does not support attachShadow");
    if (h === -2) throw domError("NotSupportedError", "Failed to execute 'attachShadow' on 'Element': Shadow root cannot be created on a host which already hosts a shadow tree.");
    if (h === -3) throw domError("QuotaExceededError", "The document has too many nodes.");
    if (h < 0) throw domError("InvalidStateError", "Failed to execute 'attachShadow' on 'Element': The element is no longer part of this document.");
    return wrap(h);
  }
  /** 열린 shadow root만 보인다(닫힌 root는 `attachShadow`가 돌려준 객체를 쥔 쪽만 안다). */
  get shadowRoot() {
    const h = op_tl_shadow_root(hOf(this));
    return h >= 0 && op_tl_shadow_info(h)[1] === 0 ? wrap(h) : null;
  }
  /** HTML `setHTMLUnsafe`: 선언적 shadow root를 허용하는 조각 파싱으로 자식을 바꾼다(정화기는 지원하지 않는다). */
  setHTMLUnsafe(html) {
    requireArgs(arguments.length, 1, "Element", "setHTMLUnsafe");
    const h = hOf(this);
    const tc = op_tl_template_content(h);
    replaceAll(tc >= 0 ? wrap(tc) : this, parseFragmentFor(h, toDOMString(html), true));
  }
  getAttribute(name) {
    requireArgs(arguments.length, 1, "Element", "getAttribute");
    return op_tl_attr_get(hOf(this), toDOMString(name));
  }
  getAttributeNames() { return op_tl_attr_names(hOf(this)); }
  setAttribute(name, value) {
    requireArgs(arguments.length, 2, "Element", "setAttribute");
    setAttribute(this, toDOMString(name), toDOMString(value));
  }
  removeAttribute(name) {
    requireArgs(arguments.length, 1, "Element", "removeAttribute");
    removeAttribute(this, toDOMString(name));
  }
  hasAttribute(name) {
    requireArgs(arguments.length, 1, "Element", "hasAttribute");
    return op_tl_attr_get(hOf(this), toDOMString(name)) !== null;
  }
  hasAttributes() { return op_tl_attr_names(hOf(this)).length > 0; }
  toggleAttribute(name, force = undefined) {
    requireArgs(arguments.length, 1, "Element", "toggleAttribute");
    name = toDOMString(name);
    if (this.hasAttribute(name)) {
      if (force === undefined || !force) { removeAttribute(this, name); return false; }
      return true;
    }
    if (force === undefined || force) { setAttribute(this, name, ""); return true; }
    return false;
  }
  matches(selectors) {
    requireArgs(arguments.length, 1, "Element", "matches");
    const r = op_tl_query(hOf(this), toDOMString(selectors), 2);
    queryError(r, "matches");
    return r.length > 0;
  }
  closest(selectors) {
    requireArgs(arguments.length, 1, "Element", "closest");
    const r = op_tl_query(hOf(this), toDOMString(selectors), 3);
    queryError(r, "closest");
    return r.length > 0 ? wrap(r[0]) : null;
  }
  getElementsByTagName(name) {
    requireArgs(arguments.length, 1, "Element", "getElementsByTagName");
    name = toDOMString(name);
    return liveHTMLCollection(() => op_tl_collect(hOf(this), 0, name), wrap);
  }
  getElementsByClassName(names) {
    requireArgs(arguments.length, 1, "Element", "getElementsByClassName");
    names = toDOMString(names);
    return liveHTMLCollection(() => op_tl_collect(hOf(this), 1, names), wrap);
  }
  get innerHTML() { return op_tl_html_get(hOf(this), false); }
  set innerHTML(v) {
    const html = v === null ? "" : toDOMString(v);
    const h = hOf(this);
    const tc = op_tl_template_content(h);
    replaceAll(tc >= 0 ? wrap(tc) : this, parseFragmentFor(h, html));
  }
  get outerHTML() { return op_tl_html_get(hOf(this), true); }
  set outerHTML(v) {
    const html = v === null ? "" : toDOMString(v);
    const parent = this.parentNode;
    if (parent === null) return;
    if (parent.nodeType === 9) throw domError("NoModificationAllowedError", "Failed to set the 'outerHTML' property on 'Element': Modifications are not allowed for this document.");
    const frag = wrap(parseFragmentFor(hOf(parent), html));
    insertNode(parent, frag, this);
    removeNode(this);
  }
  insertAdjacentElement(where, element) {
    requireArgs(arguments.length, 2, "Element", "insertAdjacentElement");
    checkNode(element, "insertAdjacentElement", 2);
    return this.#adjacent(toDOMString(where), element, "insertAdjacentElement") ? element : null;
  }
  insertAdjacentText(where, data) {
    requireArgs(arguments.length, 2, "Element", "insertAdjacentText");
    this.#adjacent(toDOMString(where), wrap(newData(3, toDOMString(data))), "insertAdjacentText");
  }
  insertAdjacentHTML(where, html) {
    requireArgs(arguments.length, 2, "Element", "insertAdjacentHTML");
    where = toDOMString(where);
    const pos = where.toLowerCase();
    let ctx = this;
    if (pos === "beforebegin" || pos === "afterend") {
      ctx = this.parentNode;
      if (ctx === null || ctx.nodeType === 9) throw domError("NoModificationAllowedError", "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.");
    } else if (pos !== "afterbegin" && pos !== "beforeend") {
      throw domError("SyntaxError", `Failed to execute 'insertAdjacentHTML' on 'Element': The value provided ('${where}') is not one of 'beforebegin', 'afterbegin', 'beforeend', or 'afterend'.`);
    }
    this.#adjacent(where, wrap(parseFragmentFor(hOf(ctx), toDOMString(html))), "insertAdjacentHTML");
  }
  #adjacent(where, node, method) {
    switch (where.toLowerCase()) {
      case "beforebegin": { const p = this.parentNode; if (p === null) return false; insertNode(p, node, this); return true; }
      case "afterbegin": insertNode(this, node, this.firstChild); return true;
      case "beforeend": insertNode(this, node, null); return true;
      case "afterend": { const p = this.parentNode; if (p === null) return false; insertNode(p, node, this.nextSibling); return true; }
      default: throw domError("SyntaxError", `Failed to execute '${method}' on 'Element': The value provided ('${where}') is not one of 'beforebegin', 'afterbegin', 'beforeend', or 'afterend'.`);
    }
  }
}
defProp(Element.prototype, "webkitMatchesSelector", { value: Element.prototype.matches, writable: true, configurable: true, enumerable: true });
mixin(Element.prototype, { ...ChildNodeMixin, ...ParentNodeMixin }, { ...siblingGetters, ...parentGetters });
// DOM 4.2.2 Slottable 믹스인(Element·Text): 배정된 슬롯. 닫힌 shadow tree의 슬롯은 페이지에 보이지 않는다("find a slot"의 open 플래그).
const slottable = {
  assignedSlot: {
    get() {
      const s = op_tl_assigned_slot(hOf(this));
      return s >= 0 && op_tl_shadow_info(op_tl_top(s))[1] === 0 ? wrap(s) : null;
    },
  },
};
for (const C of [Element, Text]) for (const k of Object.getOwnPropertyNames(slottable)) defProp(C.prototype, k, { ...slottable[k], configurable: true, enumerable: true });
iface(Element);

// ---- Document

function titleElement() {
  const r = op_tl_query(ROOT, "title", 0);
  return r.length > 0 ? wrap(r[0]) : null;
}

const EVENT_FACTORIES = {
  event: (t) => new Event(t), events: (t) => new Event(t), htmlevents: (t) => new Event(t), svgevents: (t) => new Event(t),
  customevent: (t) => new CustomEvent(t), uievent: (t) => new UIEvent(t), uievents: (t) => new UIEvent(t),
};

class Document extends Node {
  get URL() { return op_tl_doc_url(); }
  get documentURI() { return op_tl_doc_url(); }
  get compatMode() { return "CSS1Compat"; }
  get characterSet() { return "UTF-8"; }
  get charset() { return "UTF-8"; }
  get inputEncoding() { return "UTF-8"; }
  get contentType() { return "text/html"; }
  get readyState() { return readyState; }
  get defaultView() { return windowRef; }
  get currentScript() { return currentScript; }
  get location() { return windowRef.location; }
  get hidden() { return false; }
  get visibilityState() { return "visible"; }
  get documentElement() { return wrap(op_tl_doc_part(0)); }
  get head() { return wrap(op_tl_doc_part(1)); }
  get body() { return wrap(op_tl_doc_part(2)); }
  get doctype() { return wrap(op_tl_doc_part(3)); }
  get activeElement() { return this.body; }
  // CSSOM View: 표준 모드 문서에서 스크롤하는 요소는 루트 요소다
  get scrollingElement() { return this.documentElement; }
  get forms() { return memo(this, "forms", () => liveHTMLCollection(() => op_tl_query(ROOT, "form", 1), wrap)); }
  get images() { return memo(this, "images", () => liveHTMLCollection(() => op_tl_query(ROOT, "img", 1), wrap)); }
  get links() { return memo(this, "links", () => liveHTMLCollection(() => op_tl_query(ROOT, "a[href], area[href]", 1), wrap)); }
  get scripts() { return memo(this, "scripts", () => liveHTMLCollection(() => op_tl_query(ROOT, "script", 1), wrap)); }
  get title() {
    const t = titleElement();
    return t === null ? "" : t.textContent.replace(/[ \t\n\f\r]+/g, " ").replace(/^ | $/g, "");
  }
  set title(v) {
    v = toDOMString(v);
    let t = titleElement();
    if (t === null) {
      const head = this.head;
      if (head === null) return;
      t = this.createElement("title");
      insertNode(head, t, null);
    }
    t.textContent = v;
  }
  getElementById(id) {
    requireArgs(arguments.length, 1, "Document", "getElementById");
    return wrap(op_tl_by_id(ROOT, toDOMString(id)));
  }
  getElementsByTagName(name) {
    requireArgs(arguments.length, 1, "Document", "getElementsByTagName");
    name = toDOMString(name);
    return liveHTMLCollection(() => op_tl_collect(ROOT, 0, name), wrap);
  }
  getElementsByClassName(names) {
    requireArgs(arguments.length, 1, "Document", "getElementsByClassName");
    names = toDOMString(names);
    return liveHTMLCollection(() => op_tl_collect(ROOT, 1, names), wrap);
  }
  getElementsByName(name) {
    requireArgs(arguments.length, 1, "Document", "getElementsByName");
    name = toDOMString(name);
    return liveNodeList(() => op_tl_collect(ROOT, 2, name), wrap);
  }
  createElement(localName) {
    requireArgs(arguments.length, 1, "Document", "createElement");
    const h = op_tl_create_element("", toDOMString(localName).toLowerCase());
    if (h === -2) throw domError("InvalidCharacterError", "Failed to execute 'createElement' on 'Document': The tag name provided ('" + localName + "') is not a valid name.");
    if (h < 0) throw domError("QuotaExceededError", "The document has too many nodes.");
    return wrap(h);
  }
  createElementNS(namespace, qualifiedName) {
    requireArgs(arguments.length, 2, "Document", "createElementNS");
    const ns = namespace === null || namespace === undefined || namespace === "" ? null : toDOMString(namespace);
    const qn = toDOMString(qualifiedName);
    const i = qn.indexOf(":");
    const prefix = i < 0 ? null : qn.slice(0, i);
    const local = i < 0 ? qn : qn.slice(i + 1);
    if (prefix !== null && (ns === null || (prefix === "xml" && ns !== "http://www.w3.org/XML/1998/namespace"))) {
      throw domError("NamespaceError", "Failed to execute 'createElementNS' on 'Document': The namespace and qualified name do not match.");
    }
    const h = op_tl_create_element(ns === null ? NONE_NS : ns === XHTML_NS ? "" : ns, local);
    if (h === -2) throw domError("InvalidCharacterError", "Failed to execute 'createElementNS' on 'Document': The qualified name provided ('" + qn + "') contains invalid characters.");
    if (h < 0) throw domError("QuotaExceededError", "The document has too many nodes.");
    return wrap(h);
  }
  createTextNode(data) {
    requireArgs(arguments.length, 1, "Document", "createTextNode");
    return wrap(newData(3, toDOMString(data)));
  }
  createComment(data) {
    requireArgs(arguments.length, 1, "Document", "createComment");
    return wrap(newData(4, toDOMString(data)));
  }
  createDocumentFragment() { return wrap(newData(5, "")); }
  createEvent(iface) {
    requireArgs(arguments.length, 1, "Document", "createEvent");
    const f = EVENT_FACTORIES[toDOMString(iface).toLowerCase()];
    if (!f) throw domError("NotSupportedError", "Failed to execute 'createEvent' on 'Document': The provided event type ('" + iface + "') is invalid.");
    const e = f("");
    e.initEvent("", false, false);
    return e;
  }
  importNode(node, deep = false) {
    requireArgs(arguments.length, 1, "Document", "importNode");
    checkNode(node, "importNode", 1);
    if (node.nodeType === 9) throw domError("NotSupportedError", "The node provided is a document, which may not be imported.");
    return node.cloneNode(deep);
  }
  adoptNode(node) {
    requireArgs(arguments.length, 1, "Document", "adoptNode");
    checkNode(node, "adoptNode", 1);
    if (node.nodeType === 9) throw domError("NotSupportedError", "The node provided is a document, which may not be adopted.");
    const p = node.parentNode;
    if (p !== null) removeNode(node);
    return node;
  }
  hasFocus() { return false; }
  // 페이지 쿠키 항아리(document.cookie): 이 문서의 스크립트가 만든 쿠키만 있다. 서버·사용자 쿠키는 부모 중개자에만 있어 보이지 않는다.
  get cookie() { return op_tl_cookie_get(); }
  set cookie(v) { op_tl_cookie_set(toDOMString(v)); }
  get referrer() { return ""; }
  get domain() { return op_tl_url_parse(op_tl_doc_url(), null)?.hostname ?? ""; }
  // document.write: 파서가 스크립트에서 멈춰 있는 동안(삽입 지점이 있을 때)만 쓸 수 있다. 삽입 지점이 없으면 표준은 document.open()으로 문서를
  // 비우고 다시 쓰지만 이 엔진은 그것을 지원하지 않으므로 성공한 척 붙이지 않고 오류로 알린다.
  write(...text) { writeMarkup("write", text, false); }
  writeln(...text) { writeMarkup("writeln", text, true); }
  open() {
    throw domError("InvalidStateError", "Failed to execute 'open' on 'Document': document.open() is not supported by this reader.");
  }
  close() {
    // 열린 파서가 없는 문서의 close()는 아무 일도 하지 않는다(HTML 4.12.? "document.close()": active parser가 없으면 반환)
  }
}
function writeMarkup(name, parts, newline) {
  let s = "";
  for (const p of parts) s += toDOMString(p);
  if (newline) s += "\n";
  if (s === "") return;
  const rc = op_tl_doc_write(s);
  if (rc === 1) {
    throw domError("InvalidStateError", `Failed to execute '${name}' on 'Document': there is no parser insertion point (the document is not being parsed by a blocking script); document.open() is not supported by this reader.`);
  }
  // 쓴 글자 안의 스크립트는 write()가 돌아오기 전에 실행한다(HTML document write steps: 파서가 재진입해 글자를 바로 처리한다)
  if (rc === 2) runWriteHook();
}
mixin(Document.prototype, ParentNodeMixin, parentGetters);
iface(Document);

class HTMLDocument extends Document {}
iface(HTMLDocument);

/** 로더가 문서 준비 상태를 바꾼다(HTML 7.1.5: readystatechange 이벤트). */
function setReadyState(state) {
  if (readyState === state) return;
  readyState = state;
  fireTrusted(wrap(ROOT), new Event("readystatechange"));
}
function setCurrentScript(el) { currentScript = el; }

defineEventHandlers(Document.prototype, ["readystatechange", "visibilitychange", "DOMContentLoaded", "click", "keydown", "keyup", "mousedown", "mouseup", "input", "change", "submit", "scroll", "error", "load"]);

export {
  Node, CharacterData, Text, Comment, DocumentType, DocumentFragment, ShadowRoot, Element, Attr, Document, HTMLDocument,
  hOf, isNode, checkNode, setCloneHook, resolveURL, documentBaseURL, setWindow, setReadyState, setCurrentScript, convertNodes, newData,
  ChildNodeMixin, mixin, memo, queryError, tagNameOf, XHTML_NS, NONE_NS,
};
