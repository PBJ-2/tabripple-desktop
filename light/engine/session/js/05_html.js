// HTML 요소 인터페이스와 속성 반영(reflection).
// 근거: WHATWG HTML 2.6.1(IDL 속성 반영: 문자열·불리언·URL·정수), 4(요소별 인터페이스), 4.10(폼 컨트롤의 value·checkedness·selectedness),
// 4.6.? (하이퍼링크의 URL 분해 속성), DOM 4.9(요소 생성 시 인터페이스 선택: 알 수 없는 이름은 HTMLUnknownElement,
// 하이픈이 든 이름은 HTMLElement).
// 렌더링·레이아웃이 필요한 속성(좌표·크기·스타일 계산)은 만들지 않는다.
import {
  op_tl_kind, op_tl_rel, op_tl_ns, op_tl_local, op_tl_template_content, op_tl_attr_get, op_tl_text_content, op_tl_query, op_tl_url_parse, op_tl_url_set, op_tl_doc_url,
  op_tl_script_force_async, op_tl_shadow_info, op_tl_assigned_nodes, op_tl_slot_assign,
} from "ext:core/ops";
import { toDOMString, toLong, iface, defProp, INTERNAL, domError, isObject, apply, MathMin } from "ext:tl/00_idl.js";
import { Event, defineEventHandlers } from "ext:tl/01_events.js";
import { liveHTMLCollection } from "ext:tl/02_collections.js";
import { wrap, wrapAll, peek, setResolver, setChildHook, shadowBeforeAssign, setAttribute, removeAttribute, replaceAll, ROOT } from "ext:tl/03_registry.js";
import {
  Node, Text, Comment, DocumentType, DocumentFragment, ShadowRoot, Element, HTMLDocument, hOf, resolveURL, newData, memo, setCloneHook,
} from "ext:tl/04_nodes.js";

const HTML_CLASSES = new Map();
const INTERFACES = {};

const getAttr = (el, name) => op_tl_attr_get(hOf(el), name);

function acc(C, prop, get, set) {
  defProp(C.prototype, prop, { get, set, enumerable: true, configurable: true });
}
const reflectStr = (C, prop, attr = prop.toLowerCase()) =>
  acc(C, prop, function () { return getAttr(this, attr) ?? ""; }, function (v) { setAttribute(this, attr, toDOMString(v)); });
const reflectBool = (C, prop, attr = prop.toLowerCase()) =>
  acc(C, prop, function () { return getAttr(this, attr) !== null; }, function (v) { if (v) setAttribute(this, attr, ""); else removeAttribute(this, attr); });
const reflectLong = (C, prop, attr = prop.toLowerCase(), def = 0) =>
  acc(C, prop, function () { const n = parseInt(getAttr(this, attr) ?? "", 10); return Number.isFinite(n) ? n : def; }, function (v) { setAttribute(this, attr, String(toLong(v))); });
const reflectURL = (C, prop, attr = prop.toLowerCase()) =>
  acc(C, prop, function () { const v = getAttr(this, attr); return v === null ? "" : resolveURL(v) ?? v; }, function (v) { setAttribute(this, attr, toDOMString(v)); });
/** 열거형 속성: 알려진 값(소문자)이면 그 값, 아니면 기본값. */
const reflectEnum = (C, prop, values, def, attr = prop.toLowerCase()) =>
  acc(C, prop, function () { const v = (getAttr(this, attr) ?? "").toLowerCase(); return values.includes(v) ? v : def; }, function (v) { setAttribute(this, attr, toDOMString(v)); });

function define(name, tags, Base, init) {
  const C = { [name]: class extends Base {} }[name];
  if (init) init(C);
  iface(C);
  for (const t of tags) HTML_CLASSES.set(t, C);
  INTERFACES[name] = C;
  return C;
}

// ---- HTMLElement

// custom element 생성자(14_custom.js가 채운다). `new MyElement()`와 upgrade 중의 `super()`는 여기를 지난다.
let customConstruct = null;
function setCustomConstruct(f) { customConstruct = f; }

class HTMLElement extends Element {
  constructor(...args) {
    // 내부 wrapper 생성: Node 생성자가 토큰을 확인한다
    if (args[0] === INTERNAL) {
      super(...args);
      return;
    }
    if (new.target === HTMLElement || customConstruct === null) throw new TypeError("Illegal constructor");
    return customConstruct(new.target);
  }
  get innerText() { return op_tl_text_content(hOf(this)); }
  set innerText(v) {
    const lines = toDOMString(v).split(/\r\n|\r|\n/);
    if (lines.length === 1) { this.textContent = lines[0]; return; }
    const frag = wrap(newData(5, ""));
    lines.forEach((l, i) => {
      if (i > 0) frag.appendChild(this.ownerDocument.createElement("br"));
      if (l !== "") frag.appendChild(this.ownerDocument.createTextNode(l));
    });
    replaceAll(this, hOf(frag));
  }
}
reflectStr(HTMLElement, "title");
reflectStr(HTMLElement, "lang");
reflectEnum(HTMLElement, "dir", ["ltr", "rtl", "auto"], "");
reflectBool(HTMLElement, "hidden");
defineEventHandlers(HTMLElement.prototype, [
  "click", "dblclick", "mousedown", "mouseup", "mouseover", "mouseout", "mousemove", "contextmenu", "keydown", "keyup", "keypress",
  "focus", "blur", "change", "input", "submit", "reset", "select", "scroll", "wheel", "load", "error", "touchstart", "touchend", "slotchange",
]);
iface(HTMLElement);
INTERFACES.HTMLElement = HTMLElement;

class HTMLUnknownElement extends HTMLElement {}
iface(HTMLUnknownElement);
INTERFACES.HTMLUnknownElement = HTMLUnknownElement;
class SVGElement extends Element {}
iface(SVGElement);
INTERFACES.SVGElement = SVGElement;
class MathMLElement extends Element {}
iface(MathMLElement);
INTERFACES.MathMLElement = MathMLElement;

// ---- 단순 요소

for (const [name, tags] of [
  ["HTMLDivElement", ["div"]], ["HTMLSpanElement", ["span"]], ["HTMLParagraphElement", ["p"]], ["HTMLHeadElement", ["head"]],
  ["HTMLHtmlElement", ["html"]], ["HTMLBRElement", ["br"]], ["HTMLHRElement", ["hr"]], ["HTMLPreElement", ["pre"]],
  ["HTMLUListElement", ["ul"]], ["HTMLDListElement", ["dl"]], ["HTMLTableElement", ["table"]], ["HTMLTableRowElement", ["tr"]],
  ["HTMLTableSectionElement", ["thead", "tbody", "tfoot"]], ["HTMLTableCaptionElement", ["caption"]], ["HTMLLegendElement", ["legend"]],
  ["HTMLHeadingElement", ["h1", "h2", "h3", "h4", "h5", "h6"]], ["HTMLBodyElement", ["body"]], ["HTMLPictureElement", ["picture"]],
  ["HTMLMenuElement", ["menu"]], ["HTMLTableColElement", ["col", "colgroup"]],
]) define(name, tags, HTMLElement);
define("HTMLTitleElement", ["title"], HTMLElement, (C) => {
  acc(C, "text", function () { return op_tl_text_content(hOf(this)); }, function (v) { this.textContent = toDOMString(v); });
});
define("HTMLStyleElement", ["style"], HTMLElement, (C) => { reflectStr(C, "media"); reflectStr(C, "type"); reflectBool(C, "disabled"); });
define("HTMLTableCellElement", ["td", "th"], HTMLElement, (C) => {
  reflectLong(C, "colSpan", "colspan", 1); reflectLong(C, "rowSpan", "rowspan", 1); reflectStr(C, "headers"); reflectStr(C, "scope");
});
define("HTMLOListElement", ["ol"], HTMLElement, (C) => { reflectLong(C, "start", "start", 1); reflectBool(C, "reversed"); reflectStr(C, "type"); });
define("HTMLLIElement", ["li"], HTMLElement, (C) => { reflectLong(C, "value"); });
define("HTMLQuoteElement", ["q", "blockquote"], HTMLElement, (C) => { reflectURL(C, "cite"); });
define("HTMLModElement", ["ins", "del"], HTMLElement, (C) => { reflectURL(C, "cite"); reflectStr(C, "dateTime", "datetime"); });
define("HTMLDetailsElement", ["details"], HTMLElement, (C) => { reflectBool(C, "open"); reflectStr(C, "name"); });
// dialog: 화면에 띄우는 일은 없으므로 open 속성의 켜고 끔만 반영한다(모달·최상위 레이어는 없다)
define("HTMLDialogElement", ["dialog"], HTMLElement, (C) => {
  reflectBool(C, "open");
  defProp(C.prototype, "returnValue", { get() { return memo(this, "returnValue", () => ({ v: "" })).v; }, set(v) { memo(this, "returnValue", () => ({ v: "" })).v = toDOMString(v); }, enumerable: true, configurable: true });
  const open = function () { setAttribute(this, "open", ""); };
  defProp(C.prototype, "show", { value: open, writable: true, enumerable: true, configurable: true });
  defProp(C.prototype, "showModal", { value: open, writable: true, enumerable: true, configurable: true });
  defProp(C.prototype, "close", {
    value: function close(returnValue = undefined) {
      if (getAttr(this, "open") === null) return;
      removeAttribute(this, "open");
      if (returnValue !== undefined) this.returnValue = returnValue;
      this.dispatchEvent(new Event("close"));
    },
    writable: true, enumerable: true, configurable: true,
  });
});
define("HTMLFieldSetElement", ["fieldset"], HTMLElement, (C) => { reflectBool(C, "disabled"); reflectStr(C, "name"); });
define("HTMLLabelElement", ["label"], HTMLElement, (C) => { reflectStr(C, "htmlFor", "for"); });
define("HTMLBaseElement", ["base"], HTMLElement, (C) => {
  acc(C, "href", function () { const v = getAttr(this, "href"); if (v === null) return op_tl_doc_url(); const p = op_tl_url_parse(v, op_tl_doc_url()); return p ? p.href : v; }, function (v) { setAttribute(this, "href", toDOMString(v)); });
  reflectStr(C, "target");
});
define("HTMLMetaElement", ["meta"], HTMLElement, (C) => {
  reflectStr(C, "name"); reflectStr(C, "content"); reflectStr(C, "httpEquiv", "http-equiv"); reflectStr(C, "charset"); reflectStr(C, "media");
});
define("HTMLLinkElement", ["link"], HTMLElement, (C) => {
  reflectURL(C, "href"); reflectStr(C, "rel"); reflectStr(C, "type"); reflectStr(C, "media"); reflectStr(C, "as"); reflectStr(C, "hreflang");
  reflectStr(C, "integrity"); reflectStr(C, "crossOrigin", "crossorigin"); reflectBool(C, "disabled");
});
define("HTMLSourceElement", ["source"], HTMLElement, (C) => {
  reflectURL(C, "src"); reflectStr(C, "srcset"); reflectStr(C, "sizes"); reflectStr(C, "type"); reflectStr(C, "media");
});
define("HTMLImageElement", ["img"], HTMLElement, (C) => {
  reflectURL(C, "src"); reflectStr(C, "alt"); reflectStr(C, "srcset"); reflectStr(C, "sizes"); reflectStr(C, "loading"); reflectStr(C, "decoding");
  reflectStr(C, "crossOrigin", "crossorigin"); reflectLong(C, "width"); reflectLong(C, "height");
  acc(C, "currentSrc", function () { const v = getAttr(this, "src"); return v === null ? "" : resolveURL(v) ?? v; });
});
define("HTMLIFrameElement", ["iframe"], HTMLElement, (C) => {
  reflectURL(C, "src"); reflectStr(C, "name"); reflectStr(C, "srcdoc"); reflectStr(C, "width"); reflectStr(C, "height"); reflectStr(C, "loading");
});
define("HTMLTemplateElement", ["template"], HTMLElement, (C) => {
  acc(C, "content", function () { return wrap(op_tl_template_content(hOf(this))); });
});
define("HTMLSlotElement", ["slot"], HTMLElement, (C) => {
  reflectStr(C, "name");
  // HTML 4.12.3: assignedNodes({flatten})와 assignedElements({flatten})
  C.prototype.assignedNodes = function assignedNodes(options) {
    return wrapAll(op_tl_assigned_nodes(hOf(this), !!(isObject(options) && options.flatten)));
  };
  C.prototype.assignedElements = function assignedElements(options) {
    return wrapAll(op_tl_assigned_nodes(hOf(this), !!(isObject(options) && options.flatten))).filter((n) => n.nodeType === 1);
  };
  // 수동 배정: 노드(Element·Text)를 이 슬롯 몫으로 정한다. 슬롯이 수동 모드 shadow tree에 있지 않으면 아무 일도 없다
  C.prototype.assign = function assign(...nodes) {
    // 배정이 바뀌면 slotchange를 신호해야 하므로 바꾸기 전의 배정을 찍어 둔다(DOM "assign slottables": 배정이 달라지면 signal a slot change)
    const handles = nodes.map((n) => hOf(n));
    shadowBeforeAssign(hOf(this), handles);
    const st = op_tl_slot_assign(hOf(this), handles);
    if (st !== 0) throw domError("InvalidStateError", "Failed to execute 'assign' on 'HTMLSlotElement': invalid node");
  };
});
define("HTMLScriptElement", ["script"], HTMLElement, (C) => {
  reflectURL(C, "src"); reflectStr(C, "type"); reflectStr(C, "charset"); reflectBool(C, "defer");
  // HTML 4.12.1: async의 getter는 force async 표지(createElement로 만든 스크립트는 켜진 채 시작)나 속성이 있으면 true, setter는 표지를 끈다
  acc(C, "async", function () { return op_tl_script_force_async(hOf(this), false) || getAttr(this, "async") !== null; }, function (v) {
    op_tl_script_force_async(hOf(this), true);
    if (v) setAttribute(this, "async", ""); else removeAttribute(this, "async");
  });
  reflectBool(C, "noModule", "nomodule"); reflectStr(C, "integrity"); reflectStr(C, "crossOrigin", "crossorigin");
  acc(C, "text", function () { return op_tl_text_content(hOf(this)); }, function (v) { this.textContent = toDOMString(v); });
});

// ---- 하이퍼링크: URL 분해 속성

function urlParts(el) {
  const v = getAttr(el, "href");
  return v === null ? null : op_tl_url_parse(v, resolveURL("") ?? op_tl_doc_url());
}
function linkUrlParts(C) {
  for (const part of ["protocol", "host", "hostname", "port", "pathname", "search", "hash", "username", "password"]) {
    acc(C, part, function () { return urlParts(this)?.[part] ?? ""; }, function (v) {
      const p = urlParts(this);
      if (p === null) return;
      setAttribute(this, "href", op_tl_url_set(p.href, part, toDOMString(v)));
    });
  }
  acc(C, "origin", function () { return urlParts(this)?.origin ?? ""; });
  C.prototype.toString = function () { return this.href; };
}
define("HTMLAnchorElement", ["a"], HTMLElement, (C) => {
  reflectURL(C, "href"); reflectStr(C, "target"); reflectStr(C, "rel"); reflectStr(C, "download"); reflectStr(C, "type"); reflectStr(C, "hreflang");
  acc(C, "text", function () { return op_tl_text_content(hOf(this)); }, function (v) { this.textContent = toDOMString(v); });
  linkUrlParts(C);
});
define("HTMLAreaElement", ["area"], HTMLElement, (C) => {
  reflectURL(C, "href"); reflectStr(C, "target"); reflectStr(C, "rel"); reflectStr(C, "alt"); reflectStr(C, "download");
  linkUrlParts(C);
});

// ---- 폼 컨트롤: value·checkedness·selectedness는 JS 쪽 상태(dirty flag)와 속성(기본값)을 합친다

const formState = new WeakMap();
let formStateCount = 0; // 만들어진 상태 기록의 수(0이면 복제가 하위 트리를 훑지 않는다)
function fs(el) {
  let s = formState.get(el);
  if (s === undefined) {
    formState.set(el, (s = { value: null, checked: null, selected: null, none: false, opts: null }));
    formStateCount++;
  }
  return s;
}
// HTML "cloning steps": input과 textarea의 복제본은 원본의 값·checkedness(와 각각의 dirty 플래그)를 이어받는다.
// `null`이 "dirty가 아님"이므로 그대로 복사하면 dirty 플래그까지 함께 옮겨진다(dirty가 아니면 복제본은 계속 속성을 따른다).
setCloneHook({
  active: () => formStateCount > 0,
  copy(src, getClone) {
    const s = formState.get(src);
    if (s === undefined || (s.value === null && s.checked === null)) return;
    if (!isHtml(src, "input") && !isHtml(src, "textarea")) return;
    const c = fs(getClone());
    c.value = s.value;
    c.checked = s.checked;
  },
});
function isHtml(el, local) {
  const h = hOf(el);
  return op_tl_ns(h) === 0 && op_tl_local(h) === local;
}
function ownerForm(el) {
  return el.closest("form");
}

const INPUT_TYPES = ["hidden", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time", "datetime-local", "number", "range", "color", "checkbox", "radio", "file", "submit", "image", "reset", "button"];
define("HTMLInputElement", ["input"], HTMLElement, (C) => {
  reflectEnum(C, "type", INPUT_TYPES, "text");
  reflectStr(C, "name"); reflectBool(C, "disabled"); reflectBool(C, "readOnly", "readonly"); reflectBool(C, "required");
  reflectStr(C, "placeholder"); reflectStr(C, "defaultValue", "value"); reflectBool(C, "defaultChecked", "checked");
  reflectStr(C, "min"); reflectStr(C, "max"); reflectStr(C, "step"); reflectStr(C, "pattern"); reflectStr(C, "autocomplete");
  reflectBool(C, "multiple"); reflectStr(C, "accept"); reflectStr(C, "alt"); reflectURL(C, "src");
  acc(C, "value", function () {
    const s = fs(this);
    if (s.value !== null) return s.value;
    const v = getAttr(this, "value");
    if (v !== null) return v;
    const t = this.type;
    return t === "checkbox" || t === "radio" ? "on" : "";
  }, function (v) { fs(this).value = toDOMString(v); });
  acc(C, "checked", function () { const s = fs(this); return s.checked !== null ? s.checked : getAttr(this, "checked") !== null; }, function (v) { fs(this).checked = !!v; });
  acc(C, "form", function () { return ownerForm(this); });
});
define("HTMLTextAreaElement", ["textarea"], HTMLElement, (C) => {
  reflectStr(C, "name"); reflectBool(C, "disabled"); reflectBool(C, "readOnly", "readonly"); reflectBool(C, "required");
  reflectStr(C, "placeholder"); reflectLong(C, "rows", "rows", 2); reflectLong(C, "cols", "cols", 20);
  acc(C, "defaultValue", function () { return op_tl_text_content(hOf(this)); }, function (v) { this.textContent = toDOMString(v); });
  acc(C, "value", function () { const s = fs(this); return s.value !== null ? s.value : op_tl_text_content(hOf(this)).replace(/\r\n?/g, "\n"); }, function (v) { fs(this).value = toDOMString(v); });
  acc(C, "form", function () { return ownerForm(this); });
});
define("HTMLButtonElement", ["button"], HTMLElement, (C) => {
  reflectEnum(C, "type", ["submit", "reset", "button"], "submit"); reflectStr(C, "name"); reflectStr(C, "value"); reflectBool(C, "disabled");
  acc(C, "form", function () { return ownerForm(this); });
});
const formsResetting = new WeakSet(); // "locked for reset" 플래그가 서 있는 폼
define("HTMLFormElement", ["form"], HTMLElement, (C) => {
  reflectStr(C, "name"); reflectStr(C, "target"); reflectStr(C, "enctype"); reflectEnum(C, "method", ["get", "post", "dialog"], "get");
  acc(C, "action", function () { const v = getAttr(this, "action"); return v === null || v === "" ? op_tl_doc_url() : resolveURL(v) ?? v; }, function (v) { setAttribute(this, "action", toDOMString(v)); });
  acc(C, "elements", function () {
    return memo(this, "elements", () => liveHTMLCollection(() => op_tl_query(hOf(this), "input, button, select, textarea, fieldset, output, object", 1), wrap));
  });
  acc(C, "length", function () { return this.elements.length; });
  // HTML form.reset(): 취소할 수 있는 reset 이벤트 뒤에 폼 컨트롤을 각자의 기본 상태로 되돌린다
  defProp(C.prototype, "reset", {
    value: function reset() {
      // HTML "locked for reset": reset 리스너 안에서 같은 폼의 reset()을 다시 부르면 아무것도 하지 않는다
      if (formsResetting.has(this)) return;
      formsResetting.add(this);
      try {
        if (!this.dispatchEvent(new Event("reset", { bubbles: true, cancelable: true }))) return;
        for (const el of Array.from(this.elements)) resetControl(el);
      } finally {
        formsResetting.delete(this);
      }
    },
    writable: true, configurable: true, enumerable: true,
  });
});
/** 컨트롤의 reset algorithm: dirty 플래그를 거두어 값·checkedness가 다시 속성을 따르게 하고, select는 selectedness를 기본(selected 속성)으로 돌린다. */
function resetControl(el) {
  const s = formState.get(el);
  if (isHtml(el, "select")) {
    for (const o of el.options) {
      const os = formState.get(o);
      if (os !== undefined) os.selected = null;
    }
    // 일부러 비운 상태도 풀린다: selectedness setting algorithm이 다시 돈다(읽을 때 계산)
    if (s !== undefined) s.none = false;
  } else if (s !== undefined && (isHtml(el, "input") || isHtml(el, "textarea"))) {
    s.value = null;
    s.checked = null;
  }
}
define("HTMLSelectElement", ["select"], HTMLElement, (C) => {
  reflectStr(C, "name"); reflectBool(C, "disabled"); reflectBool(C, "multiple"); reflectBool(C, "required");
  acc(C, "options", function () { return memo(this, "options", () => liveHTMLCollection(() => op_tl_query(hOf(this), "option", 1), wrap)); });
  acc(C, "selectedIndex", function () { return selectedIndexOf(this); }, function (v) {
    // HTML selectedIndex 설정: 모든 option의 selectedness를 끄고 그 번호만 켠다. 번호가 범위 밖이면 아무것도 선택되지 않은 채로 둔다
    syncOptions(this);
    const opts = this.options;
    const idx = toLong(v);
    for (let i = 0; i < opts.length; i++) fs(opts[i]).selected = i === idx;
    markNone(this, idx < 0 || idx >= opts.length);
  });
  acc(C, "value", function () { const i = this.selectedIndex; return i < 0 ? "" : this.options[i].value; }, function (v) {
    // HTML value 설정: 값이 같은 첫 option만 선택한다. 없으면 아무것도 선택하지 않는다
    v = toDOMString(v);
    syncOptions(this);
    const opts = this.options;
    let found = false;
    for (let i = 0; i < opts.length; i++) {
      const hit = !found && opts[i].value === v;
      fs(opts[i]).selected = hit;
      if (hit) found = true;
    }
    markNone(this, !found);
  });
  acc(C, "length", function () { return this.options.length; });
  acc(C, "form", function () { return ownerForm(this); });
});
// option이 select 아래(optgroup 안 포함)에 들어오거나 나가는 순간 일부러 비운 상태를 푼다. 목록 비교가 아니라 변경 자체를 본다:
// 임시 option을 붙였다 떼어 최종 목록이 같아도 그 사이 selectedness setting algorithm이 돌았기 때문이다.
let anyNone = false; // 비운 상태가 한 번이라도 만들어졌는가(아니면 훅이 트리를 훑지 않는다)
function markNone(sel, v) {
  fs(sel).none = v;
  if (v) anyNone = true;
}
function isOptionish(h) {
  if (op_tl_kind(h) !== 1) return false;
  if (op_tl_ns(h) === 0 && op_tl_local(h) === "option") return true;
  return op_tl_query(h, "option", 1).length > 0;
}
setChildHook({
  active: () => anyNone,
  run(parentH, handles) {
    let h = parentH;
    while (h >= 0 && !(op_tl_kind(h) === 1 && op_tl_ns(h) === 0 && op_tl_local(h) === "select")) h = op_tl_rel(h, 0);
    if (h < 0) return;
    if (handles.some(isOptionish)) {
      const s = formState.get(wrap(h));
      if (s !== undefined) s.none = false;
    }
  },
});
/**
 * option 목록(문서 순서)이 지난번 확인 때와 달라졌으면(option이 들어오거나 나가거나 자리를 옮겼다) 일부러 비운 상태를 푼다.
 * HTML은 option이 삽입·제거될 때마다 selectedness setting algorithm을 다시 돌리므로 비운 채로 남지 않는다(선택이 없으면 첫 option을 고른다).
 * 그 계산은 읽을 때 하므로 여기서는 비운 표시만 거둔다. 선택 상태를 읽거나 바꾸기 전에 부른다.
 */
function syncOptions(sel) {
  const cur = op_tl_query(hOf(sel), "option", 1);
  const st = fs(sel);
  const prev = st.opts;
  st.opts = cur;
  if (prev === null) return;
  if (prev.length !== cur.length || prev.some((h, i) => h !== cur[i])) st.none = false;
}
function isSelected(opt) {
  const s = fs(opt);
  return s.selected !== null ? s.selected : getAttr(opt, "selected") !== null;
}
/** option이 비활성인가(자신의 disabled 또는 비활성 optgroup 안). */
function optionDisabled(opt) {
  if (getAttr(opt, "disabled") !== null) return true;
  const p = opt.parentNode;
  return p !== null && op_tl_ns(hOf(p)) === 0 && op_tl_local(hOf(p)) === "optgroup" && getAttr(p, "disabled") !== null;
}
/** 목록 상자(표시 크기가 1이 아님)인가: multiple이거나 size가 1보다 크다. */
function isListBox(sel) {
  if (sel.multiple) return true;
  const n = parseInt(getAttr(sel, "size") ?? "", 10);
  return Number.isFinite(n) && n > 1;
}
/**
 * HTML selectedness setting algorithm의 결과를 읽기 시점에 낸다. 선택된 option이 있으면 단일 선택은 마지막 것이 이긴다.
 * 하나도 없으면 목록 상자가 아닌 select는 비활성이 아닌 첫 option을 고르되, `selectedIndex`·`value` 대입으로 일부러 비운 상태는 비운 채로 둔다.
 */
function selectedIndexOf(sel) {
  syncOptions(sel);
  const opts = sel.options;
  const multiple = sel.multiple;
  let idx = -1;
  for (let i = 0; i < opts.length; i++) {
    if (isSelected(opts[i])) {
      idx = i;
      if (multiple) break;
    }
  }
  if (idx >= 0 || multiple || isListBox(sel) || fs(sel).none) return idx;
  for (let i = 0; i < opts.length; i++) if (!optionDisabled(opts[i])) return i;
  return -1;
}
/**
 * 추출(스냅샷)이 부른다: 스크립트가 정한 폼 컨트롤 상태를 모은다. HTML 4.10에서 `value`·`checked`·`selected` 속성은 기본값일 뿐이라
 * 문서 모델(속성)에는 이 상태가 없다. 상태는 wrapper에 붙으므로 wrapper가 없는 컨트롤은 건너뛰고 새 wrapper를 만들지 않는다(`peek`).
 * select는 그 select나 그 안의 option에 상태가 있을 때만 계산하고, 그때는 option마다 지금 selectedness를 싣는다(기본 선택·일부러 비운 상태 포함).
 */
// 넘기는 값의 크기: Rust 쪽은 값마다 따로 문자열을 만들므로, 페이지가 긴 문자열 하나를 수천 칸에 넣어도(JS에서는 한 문자열을 같이 쓴다)
// 넘는 양이 메모리를 키우지 않게 값 하나와 합계를 자른다. 값 하나는 스냅샷이 읽는 것보다 길면 된다(값은 200자, 이름 안의 값은 앞 16KiB까지 읽는다).
// 합계를 다 쓴 뒤의 컨트롤은 값을 싣지 않는다(그 컨트롤은 속성을 따른다). 스냅샷 출력 자체가 400KB 안이므로 합계는 그보다 넉넉하다.
// 자르기는 페이지가 바꿀 수 없는 원래 함수로 한다(`String.prototype.slice`를 바꿔 상한을 넘기지 못하게).
const LIVE_VALUE_MAX = 16384;
const LIVE_TOTAL_MAX = 1 << 20;
const StringSlice = String.prototype.slice;
function liveFormState() {
  const out = { values: [], checked: [], selects: [], selected: [] };
  if (formStateCount === 0) return out;
  let left = LIVE_TOTAL_MAX;
  const touched = (el) => el !== undefined && formState.get(el) !== undefined;
  for (const h of op_tl_query(ROOT, "input, textarea, select", 4)) {
    if (h < 0) break;
    const el = peek(h);
    if (el === undefined) continue;
    if (op_tl_local(h) === "select") {
      const optHs = op_tl_query(h, "option", 1);
      if (!touched(el) && !optHs.some((oh) => oh >= 0 && touched(peek(oh)))) continue;
      // 단일 선택은 select가 실제로 고른 하나(`selectedIndex`와 같은 계산), 여러 선택은 option마다의 selectedness다
      const multiple = getAttr(el, "multiple") !== null;
      const idx = multiple ? -1 : selectedIndexOf(el);
      out.selects.push(h);
      for (let i = 0; i < optHs.length; i++) {
        const oh = optHs[i];
        let on = i === idx;
        if (multiple) {
          const s = formState.get(peek(oh));
          on = s !== undefined && s.selected !== null ? s.selected : op_tl_attr_get(oh, "selected") !== null;
        }
        out.selected.push([oh, on]);
      }
      continue;
    }
    const s = formState.get(el);
    if (s === undefined) continue;
    if (s.value !== null && (left > 0 || s.value.length === 0)) {
      const n = MathMin(s.value.length, LIVE_VALUE_MAX, left);
      out.values.push([h, n < s.value.length ? apply(StringSlice, s.value, [0, n]) : s.value]);
      left -= n;
    }
    if (s.checked !== null) out.checked.push([h, s.checked]);
  }
  return out;
}
define("HTMLOptionElement", ["option"], HTMLElement, (C) => {
  reflectBool(C, "disabled"); reflectBool(C, "defaultSelected", "selected");
  acc(C, "value", function () { const v = getAttr(this, "value"); return v !== null ? v : this.text; }, function (v) { setAttribute(this, "value", toDOMString(v)); });
  acc(C, "label", function () { return getAttr(this, "label") ?? this.text; }, function (v) { setAttribute(this, "label", toDOMString(v)); });
  acc(C, "text", function () { return op_tl_text_content(hOf(this)).replace(/[ \t\n\f\r]+/g, " ").replace(/^ | $/g, ""); }, function (v) { this.textContent = toDOMString(v); });
  // 단일 선택 select 안의 option은 select가 실제로 고른 것과 같아야 한다(기본 선택된 첫 option도 selected다)
  acc(C, "selected", function () {
    const sel = this.closest("select");
    return sel !== null && !sel.multiple ? sel.options[selectedIndexOf(sel)] === this : isSelected(this);
  }, function (v) {
    fs(this).selected = !!v;
    const sel = this.closest("select");
    if (sel !== null) {
      // 대입은 select에 "다시 고르기"를 요청한다: 일부러 비운 상태는 풀린다
      fs(sel).none = false;
      if (v && !sel.multiple) for (const o of sel.options) if (o !== this) fs(o).selected = false;
    }
  });
});

// ---- 그 밖의 요소 인터페이스: 프레임워크가 instanceof·속성 반영으로 찾는 것들(레이아웃·재생은 없다)

define("HTMLDivElement", ["div"], HTMLElement);
define("HTMLSpanElement", ["span"], HTMLElement);
define("HTMLParagraphElement", ["p"], HTMLElement);
define("HTMLHeadingElement", ["h1", "h2", "h3", "h4", "h5", "h6"], HTMLElement);
define("HTMLBodyElement", ["body"], HTMLElement);
define("HTMLHeadElement", ["head"], HTMLElement);
define("HTMLHtmlElement", ["html"], HTMLElement);
define("HTMLBRElement", ["br"], HTMLElement);
define("HTMLHRElement", ["hr"], HTMLElement);
define("HTMLUListElement", ["ul"], HTMLElement);
define("HTMLDListElement", ["dl"], HTMLElement);
define("HTMLPreElement", ["pre"], HTMLElement);
define("HTMLMenuElement", ["menu"], HTMLElement);
define("HTMLTableElement", ["table"], HTMLElement);
define("HTMLTableRowElement", ["tr"], HTMLElement);
define("HTMLTableSectionElement", ["thead", "tbody", "tfoot"], HTMLElement);
define("HTMLTableCaptionElement", ["caption"], HTMLElement);
define("HTMLTableColElement", ["col", "colgroup"], HTMLElement);
define("HTMLPictureElement", ["picture"], HTMLElement);
define("HTMLLegendElement", ["legend"], HTMLElement);
define("HTMLDataListElement", ["datalist"], HTMLElement);
define("HTMLMapElement", ["map"], HTMLElement, (C) => { reflectStr(C, "name"); });
define("HTMLDataElement", ["data"], HTMLElement, (C) => { reflectStr(C, "value"); });
define("HTMLTimeElement", ["time"], HTMLElement, (C) => { reflectStr(C, "dateTime", "datetime"); });
define("HTMLOptGroupElement", ["optgroup"], HTMLElement, (C) => { reflectBool(C, "disabled"); reflectStr(C, "label"); });
define("HTMLTrackElement", ["track"], HTMLElement, (C) => { reflectURL(C, "src"); reflectStr(C, "kind"); reflectStr(C, "label"); reflectStr(C, "srclang"); });
define("HTMLEmbedElement", ["embed"], HTMLElement, (C) => { reflectURL(C, "src"); reflectStr(C, "type"); });
define("HTMLObjectElement", ["object"], HTMLElement, (C) => { reflectURL(C, "data"); reflectStr(C, "type"); reflectStr(C, "name"); });
define("HTMLProgressElement", ["progress"], HTMLElement, (C) => {
  acc(C, "max", function () { const n = parseFloat(getAttr(this, "max") ?? ""); return n > 0 ? n : 1; }, function (v) { setAttribute(this, "max", String(+v)); });
  acc(C, "value", function () { const n = parseFloat(getAttr(this, "value") ?? ""); return n >= 0 ? Math.min(n, this.max) : 0; }, function (v) { setAttribute(this, "value", String(+v)); });
  acc(C, "position", function () { return getAttr(this, "value") === null ? -1 : this.value / this.max; });
});
define("HTMLMeterElement", ["meter"], HTMLElement, (C) => {
  for (const [p, d] of [["min", 0], ["max", 1], ["value", 0], ["low", 0], ["high", 1], ["optimum", 0]]) {
    acc(C, p, function () { const n = parseFloat(getAttr(this, p) ?? ""); return Number.isFinite(n) ? n : d; }, function (v) { setAttribute(this, p, String(+v)); });
  }
});
define("HTMLOutputElement", ["output"], HTMLElement, (C) => {
  reflectStr(C, "name");
  acc(C, "value", function () { return this.textContent; }, function (v) { this.textContent = toDOMString(v); });
  acc(C, "defaultValue", function () { return this.textContent; }, function (v) { this.textContent = toDOMString(v); });
  acc(C, "form", function () { return ownerForm(this); });
});
define("HTMLCanvasElement", ["canvas"], HTMLElement, (C) => {
  reflectLong(C, "width", "width", 300); reflectLong(C, "height", "height", 150);
  // 그리기 표면이 없다: 2d·webgl 맥락은 null(지원하지 않는다는 표준의 답)이다
  C.prototype.getContext = function getContext() { return null; };
  C.prototype.toDataURL = function toDataURL() { return "data:,"; };
});
/** 미디어 요소: 재생 엔진이 없으므로 항상 멈춘 상태이고, play()는 약속을 거절하지 않고 바로 이행한다. */
function mediaElement(C) {
  reflectURL(C, "src"); reflectBool(C, "controls"); reflectBool(C, "autoplay"); reflectBool(C, "loop"); reflectBool(C, "defaultMuted", "muted");
  reflectStr(C, "preload"); reflectStr(C, "crossOrigin", "crossorigin");
  acc(C, "paused", function () { return true; });
  acc(C, "ended", function () { return false; });
  acc(C, "currentTime", function () { return 0; }, function () {});
  acc(C, "duration", function () { return NaN; });
  acc(C, "readyState", function () { return 0; });
  acc(C, "networkState", function () { return 0; });
  acc(C, "muted", function () { return getAttr(this, "muted") !== null; }, function (v) { if (v) setAttribute(this, "muted", ""); else removeAttribute(this, "muted"); });
  acc(C, "volume", function () { return 1; }, function () {});
  C.prototype.play = function play() { return Promise.resolve(); };
  C.prototype.pause = function pause() {};
  C.prototype.load = function load() {};
  C.prototype.canPlayType = function canPlayType() { return ""; };
}
const HTMLMediaElement = define("HTMLMediaElement", [], HTMLElement, mediaElement);
define("HTMLVideoElement", ["video"], HTMLMediaElement, (C) => { reflectLong(C, "width"); reflectLong(C, "height"); reflectURL(C, "poster"); reflectBool(C, "playsInline", "playsinline"); });
define("HTMLAudioElement", ["audio"], HTMLMediaElement);

// 제약 검증(HTML 4.10.15.3): 읽기에는 사용자 입력이 없으므로 규칙 검사는 하지 않고, setCustomValidity가 정한 사용자 정의 오류만 따른다
const customValidity = new WeakMap();
const validityOf = (el) => {
  const msg = customValidity.get(el) ?? "";
  const bad = msg !== "";
  return Object.freeze({
    badInput: false, customError: bad, patternMismatch: false, rangeOverflow: false, rangeUnderflow: false, stepMismatch: false,
    tooLong: false, tooShort: false, typeMismatch: false, valueMissing: false, valid: !bad,
  });
};
function constraintValidation(C) {
  acc(C, "willValidate", function () { return getAttr(this, "disabled") === null; });
  acc(C, "validity", function () { return validityOf(this); });
  acc(C, "validationMessage", function () { return customValidity.get(this) ?? ""; });
  C.prototype.setCustomValidity = function setCustomValidity(msg) { customValidity.set(this, toDOMString(msg)); };
  C.prototype.checkValidity = function checkValidity() {
    const ok = (customValidity.get(this) ?? "") === "";
    if (!ok) this.dispatchEvent(new Event("invalid", { cancelable: true }));
    return ok;
  };
  C.prototype.reportValidity = C.prototype.checkValidity;
}
for (const name of ["HTMLInputElement", "HTMLTextAreaElement", "HTMLSelectElement", "HTMLButtonElement", "HTMLFieldSetElement", "HTMLOutputElement", "HTMLObjectElement"]) {
  constraintValidation(INTERFACES[name]);
}
for (const m of ["checkValidity", "reportValidity"]) {
  INTERFACES.HTMLFormElement.prototype[m] = function () {
    return Array.from(this.elements ?? []).every((e) => typeof e.checkValidity !== "function" || e.checkValidity());
  };
}

setResolver((h, kind) => {
  switch (kind) {
    case 1: {
      const ns = op_tl_ns(h);
      if (ns === 0) {
        const local = op_tl_local(h);
        return HTML_CLASSES.get(local) ?? (local.includes("-") ? HTMLElement : HTMLUnknownElement);
      }
      return ns === 1 ? SVGElement : ns === 2 ? MathMLElement : Element;
    }
    case 3: return Text;
    case 8: return Comment;
    case 9: return HTMLDocument;
    case 10: return DocumentType;
    default: return op_tl_shadow_info(h).length > 0 ? ShadowRoot : DocumentFragment;
  }
});

export { INTERFACES, HTMLElement, setCustomConstruct, liveFormState };
