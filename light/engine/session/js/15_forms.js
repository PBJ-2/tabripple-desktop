// 폼: 제출(submit·requestSubmit·SubmitEvent), 항목 목록 만들기, FormData(문자열 값만), 마우스·키보드·포커스 이벤트, click/focus/blur,
// select.add/remove, Image·Option 생성자.
// 근거: WHATWG HTML 4.10.21(form submission: 항목 목록 구성, 인코딩 세 가지, 이동), 4.10.18.? (requestSubmit), XHR 5(FormData),
// UI Events(MouseEvent·KeyboardEvent·FocusEvent·InputEvent), HTML 6.4(focus), 4.10.7(select.add·remove), 4.8.3(Image), 4.10.10(Option).
// 지원하지 않는 것: 파일 항목(File·Blob이 없으므로 file 입력은 항목에서 빠진다), 제약 조건 검증(required·pattern 등은 검사하지 않는다),
// target이 새 창·이름 있는 창인 제출(창을 열 수 없으므로 아무 일도 하지 않고 console에 알린다), method=dialog.
import { op_tl_nav, op_tl_nav_post, op_tl_console, op_tl_doc_url, op_tl_url_parse, op_tl_url_set } from "ext:core/ops";
import { core } from "ext:core/mod.js";
import { domError, toDOMString, toUSVString, requireArgs, isCallable, isObject, iface, defProp, SymbolIterator } from "ext:tl/00_idl.js";
import { Event, UIEvent, fireTrusted } from "ext:tl/01_events.js";
import { Element, Document } from "ext:tl/04_nodes.js";
import { HTMLElement, INTERFACES } from "ext:tl/05_html.js";
import { URLSearchParams } from "ext:tl/08_navigation.js";

// ---- UI 이벤트

// UI Events의 EventInit 사전 멤버는 읽기 전용 속성으로 그대로 비친다(WebIDL 3.2.? dictionary member -> attribute).
// 멤버 이름과 WebIDL 형만 표로 적고, 접근자는 한곳에서 만든다. 값은 생성자에서 한 번만 받아 둔다.
const DICT_INIT = new WeakMap();
const IDL_CONVERT = {
  boolean: (v) => !!v,
  long: (v) => Number(v ?? 0) | 0,
  double: (v) => Number(v ?? 0),
  DOMString: (v) => (v === undefined ? "" : toDOMString(v)),
  object: (v) => v ?? null,
};
function takeInit(self, init) {
  DICT_INIT.set(self, init ?? {});
}
function reflectInit(ctor, members) {
  for (const [name, idlType] of Object.entries(members)) {
    const convert = IDL_CONVERT[idlType];
    defProp(ctor.prototype, name, {
      get() {
        const init = DICT_INIT.get(this);
        if (init === undefined) throw new TypeError(`Illegal invocation`);
        return convert(init[name]);
      },
      configurable: true,
    });
  }
}

class MouseEvent extends UIEvent {
  constructor(type, init = {}) { super(type, init); takeInit(this, init); }
  get pageX() { return this.clientX; }
  get pageY() { return this.clientY; }
  get offsetX() { return this.clientX; }
  get offsetY() { return this.clientY; }
  getModifierState() { return false; }
}
reflectInit(MouseEvent, {
  screenX: "double", screenY: "double", clientX: "double", clientY: "double", button: "long", buttons: "long",
  ctrlKey: "boolean", shiftKey: "boolean", altKey: "boolean", metaKey: "boolean", relatedTarget: "object",
});
iface(MouseEvent);
class PointerEvent extends MouseEvent {
  constructor(type, init = {}) { super(type, init); }
}
reflectInit(PointerEvent, { pointerId: "long", pointerType: "DOMString", isPrimary: "boolean" });
iface(PointerEvent);
class KeyboardEvent extends UIEvent {
  constructor(type, init = {}) { super(type, init); takeInit(this, init); }
  getModifierState() { return false; }
}
reflectInit(KeyboardEvent, {
  key: "DOMString", code: "DOMString", location: "long", repeat: "boolean", isComposing: "boolean",
  ctrlKey: "boolean", shiftKey: "boolean", altKey: "boolean", metaKey: "boolean", keyCode: "long",
});
iface(KeyboardEvent);
class FocusEvent extends UIEvent {
  #related;
  constructor(type, init = {}) { super(type, init); this.#related = init?.relatedTarget ?? null; }
  get relatedTarget() { return this.#related; }
}
iface(FocusEvent);
class InputEvent extends UIEvent {
  constructor(type, init = {}) { super(type, init); takeInit(this, init); }
}
reflectInit(InputEvent, { data: "object", inputType: "DOMString", isComposing: "boolean" });
iface(InputEvent);
class SubmitEvent extends Event {
  #submitter;
  constructor(type, init = {}) { super(type, init); this.#submitter = init?.submitter ?? null; }
  get submitter() { return this.#submitter; }
}
iface(SubmitEvent);

// ---- 항목 목록 (HTML 4.10.21.4 "constructing the entry list")

const XHTML = "http://www.w3.org/1999/xhtml";
const isControl = (el, name) => el !== null && el.nodeType === 1 && el.namespaceURI === XHTML && el.localName === name;

function isSubmitButton(el) {
  if (isControl(el, "button")) return el.type === "submit";
  return isControl(el, "input") && (el.type === "submit" || el.type === "image");
}

/** 폼에 속한 제출 가능 요소를 문서 순서로 모아 [이름, 값] 목록을 만든다. 문자열 값만 다룬다. */
function constructEntries(form, submitter = null) {
  const entries = [];
  for (const el of Array.from(form.elements)) {
    if (el.closest("datalist") !== null || el.hasAttribute("disabled") || el.closest("fieldset[disabled]") !== null) continue;
    const name = el.getAttribute("name");
    if (isControl(el, "button")) {
      if (el !== submitter || name === null || name === "") continue;
      entries.push([name, el.value]);
      continue;
    }
    if (isControl(el, "input")) {
      const type = el.type;
      if (type === "image" || type === "file") continue; // 이미지 좌표와 파일은 만들지 않는다
      if (type === "submit" || type === "reset") {
        if (type === "submit" && el === submitter && name !== null && name !== "") entries.push([name, el.value]);
        continue;
      }
      if (name === null || name === "") continue;
      if ((type === "checkbox" || type === "radio") && !el.checked) continue;
      entries.push([name, el.value]);
      continue;
    }
    if (name === null || name === "") continue;
    if (isControl(el, "select")) {
      for (const o of Array.from(el.options)) {
        if (o.selected && !o.hasAttribute("disabled")) entries.push([name, o.value]);
      }
    } else if (isControl(el, "textarea")) {
      entries.push([name, el.value]);
    }
  }
  return entries;
}

const normalizeNewlines = (s) => s.replace(/\r\n|\r|\n/g, "\r\n");

function urlencoded(entries) {
  return new URLSearchParams(entries.map(([n, v]) => [normalizeNewlines(n), normalizeNewlines(v)])).toString();
}
function multipart(entries) {
  const boundary = `----TabRippleFormBoundary${Date.now().toString(36)}${Math.floor(Math.random() * 1e9).toString(36)}`;
  const esc = (s) => s.replace(/\r/g, "%0D").replace(/\n/g, "%0A").replace(/"/g, "%22");
  let body = "";
  for (const [n, v] of entries) {
    body += `--${boundary}\r\nContent-Disposition: form-data; name="${esc(n)}"\r\n\r\n${normalizeNewlines(v)}\r\n`;
  }
  body += `--${boundary}--\r\n`;
  return { boundary, body };
}

// ---- 제출 (HTML 4.10.21.3 "submit")

function attrOf(form, submitter, formAttr, attr) {
  if (submitter !== null && submitter.hasAttribute(formAttr)) return submitter.getAttribute(formAttr);
  return form.getAttribute(attr);
}

function submitForm(form, submitter) {
  const target = (attrOf(form, submitter, "formtarget", "target") ?? "").toLowerCase();
  if (target !== "" && target !== "_self" && target !== "_top" && target !== "_parent") {
    op_tl_console("warn", `form submission with target "${target}" ignored: this reader cannot open another window`);
    return;
  }
  const method = (attrOf(form, submitter, "formmethod", "method") ?? "get").toLowerCase();
  if (method === "dialog") return;
  const actionAttr = attrOf(form, submitter, "formaction", "action");
  let action = op_tl_doc_url();
  if (actionAttr !== null && actionAttr !== "") {
    const p = op_tl_url_parse(actionAttr, form.ownerDocument.baseURI);
    if (p === null) return;
    action = p.href;
  }
  const parsed = op_tl_url_parse(action, null);
  if (parsed === null || (parsed.protocol !== "http:" && parsed.protocol !== "https:")) {
    op_tl_console("warn", "form submission ignored: only http and https actions can be opened");
    return;
  }
  const entries = constructEntries(form, submitter);
  const enctype = (attrOf(form, submitter, "formenctype", "enctype") ?? "").toLowerCase();
  if (method === "post") {
    if (enctype === "multipart/form-data") {
      const { boundary, body } = multipart(entries);
      op_tl_nav_post(action, `multipart/form-data; boundary=${boundary}`, core.encode(body));
    } else if (enctype === "text/plain") {
      const body = entries.map(([n, v]) => `${normalizeNewlines(n)}=${normalizeNewlines(v)}\r\n`).join("");
      op_tl_nav_post(action, "text/plain", core.encode(body));
    } else {
      op_tl_nav_post(action, "application/x-www-form-urlencoded", core.encode(urlencoded(entries)));
    }
    return;
  }
  // GET: 주소의 쿼리를 폼 데이터로 바꾼다(HTML "mutate action URL")
  op_tl_nav(op_tl_url_set(action, "search", urlencoded(entries)), false, false);
}

const submitting = new WeakSet();
{
  const Form = INTERFACES.HTMLFormElement;
  defProp(Form.prototype, "submit", {
    value: function submit() {
      // HTML: submit()은 submit 이벤트를 보내지 않고 검증도 하지 않는다. 제출 중 다시 불리면 무시한다
      if (submitting.has(this)) return;
      submitting.add(this);
      try { submitForm(this, null); } finally { submitting.delete(this); }
    },
    writable: true, enumerable: true, configurable: true,
  });
  defProp(Form.prototype, "requestSubmit", {
    value: function requestSubmit(submitter = null) {
      if (submitter !== null && submitter !== undefined) {
        if (!(submitter instanceof HTMLElement) || !isSubmitButton(submitter)) throw new TypeError("Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not a submit button.");
        if (submitter.form !== this) throw domError("NotFoundError", "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not owned by this form element.");
      } else {
        submitter = null;
      }
      if (submitting.has(this)) return;
      submitting.add(this);
      try {
        const ok = this.dispatchEvent(new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter }));
        if (ok) submitForm(this, submitter);
      } finally {
        submitting.delete(this);
      }
    },
    writable: true, enumerable: true, configurable: true,
  });
  for (const name of ["HTMLButtonElement", "HTMLInputElement"]) {
    const C = INTERFACES[name];
    for (const [prop, attr] of [["formAction", "formaction"], ["formMethod", "formmethod"], ["formEnctype", "formenctype"], ["formTarget", "formtarget"]]) {
      defProp(C.prototype, prop, { get() { return this.getAttribute(attr) ?? ""; }, set(v) { this.setAttribute(attr, v); }, enumerable: true, configurable: true });
    }
  }
}

// ---- FormData (문자열 값만)

class FormData {
  #entries = [];
  constructor(form = undefined, submitter = undefined) {
    if (form !== undefined) {
      if (!(form instanceof INTERFACES.HTMLFormElement)) throw new TypeError("Failed to construct 'FormData': parameter 1 is not of type 'HTMLFormElement'.");
      if (submitter !== undefined && submitter !== null && (!isSubmitButton(submitter) || submitter.form !== form)) {
        throw new TypeError("Failed to construct 'FormData': The specified element is not a submit button.");
      }
      this.#entries = constructEntries(form, submitter ?? null);
    }
  }
  append(name, value, filename = undefined) {
    requireArgs(arguments.length, 2, "FormData", "append");
    this.#entries.push([toUSVString(name), toUSVString(value)]);
  }
  delete(name) {
    requireArgs(arguments.length, 1, "FormData", "delete");
    name = toUSVString(name);
    this.#entries = this.#entries.filter((e) => e[0] !== name);
  }
  get(name) {
    requireArgs(arguments.length, 1, "FormData", "get");
    name = toUSVString(name);
    return this.#entries.find((e) => e[0] === name)?.[1] ?? null;
  }
  getAll(name) {
    requireArgs(arguments.length, 1, "FormData", "getAll");
    name = toUSVString(name);
    return this.#entries.filter((e) => e[0] === name).map((e) => e[1]);
  }
  has(name) {
    requireArgs(arguments.length, 1, "FormData", "has");
    name = toUSVString(name);
    return this.#entries.some((e) => e[0] === name);
  }
  set(name, value, filename = undefined) {
    requireArgs(arguments.length, 2, "FormData", "set");
    name = toUSVString(name);
    value = toUSVString(value);
    const at = this.#entries.findIndex((e) => e[0] === name);
    if (at < 0) { this.#entries.push([name, value]); return; }
    this.#entries[at][1] = value;
    this.#entries = this.#entries.filter((e, i) => i <= at || e[0] !== name);
  }
  forEach(callback, thisArg = undefined) {
    requireArgs(arguments.length, 1, "FormData", "forEach");
    if (!isCallable(callback)) throw new TypeError("Failed to execute 'forEach' on 'FormData': parameter 1 is not of type 'Function'.");
    for (const [n, v] of this.#entries.slice()) callback.call(thisArg, v, n, this);
  }
  *entries() { for (const e of this.#entries.slice()) yield [e[0], e[1]]; }
  *keys() { for (const e of this.#entries.slice()) yield e[0]; }
  *values() { for (const e of this.#entries.slice()) yield e[1]; }
  [SymbolIterator]() { return this.entries(); }
  /** 본문으로 보낼 때의 직렬화(multipart/form-data). fetch·XHR이 쓴다. */
  static encode(fd) {
    const { boundary, body } = multipart(fd.#entries);
    return { bytes: core.encode(body), type: `multipart/form-data; boundary=${boundary}` };
  }
  static isFormData(o) { return isObject(o) && #entries in o; }
}
iface(FormData);

// ---- click·focus·blur

let focused = null;
function fireFocus(el, type, bubbles, related) {
  fireTrusted(el, new FocusEvent(type, { bubbles, composed: true, relatedTarget: related }));
}
const FOCUSABLE = "a[href], area[href], button, input:not([type=hidden]), select, textarea, [tabindex], iframe, [contenteditable]";
defProp(HTMLElement.prototype, "focus", {
  value: function focus() {
    if (!this.isConnected || !this.matches(FOCUSABLE) || this.hasAttribute("disabled") || focused === this) return;
    const prev = focused;
    if (prev !== null) { fireFocus(prev, "blur", false, this); fireFocus(prev, "focusout", true, this); }
    focused = this;
    fireFocus(this, "focus", false, prev);
    fireFocus(this, "focusin", true, prev);
  },
  writable: true, enumerable: true, configurable: true,
});
defProp(HTMLElement.prototype, "blur", {
  value: function blur() {
    if (focused !== this) return;
    focused = null;
    fireFocus(this, "blur", false, null);
    fireFocus(this, "focusout", true, null);
  },
  writable: true, enumerable: true, configurable: true,
});
defProp(HTMLElement.prototype, "tabIndex", {
  get() {
    const v = parseInt(this.getAttribute("tabindex") ?? "", 10);
    return Number.isFinite(v) ? v : this.matches("a[href], area[href], button, input:not([type=hidden]), select, textarea, iframe") ? 0 : -1;
  },
  set(v) { this.setAttribute("tabindex", String(Number(v) | 0)); },
  enumerable: true, configurable: true,
});
defProp(Document.prototype, "activeElement", {
  get() {
    if (focused !== null && focused.isConnected) return focused;
    return this.body;
  },
  enumerable: true, configurable: true,
});

defProp(HTMLElement.prototype, "click", {
  value: function click() {
    if (this.hasAttribute("disabled")) return;
    const ok = this.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, composed: true }));
    if (!ok) return;
    // 활성화 동작(HTML 6.? "activation behavior")
    if (isControl(this, "input") && (this.type === "checkbox" || this.type === "radio")) {
      if (this.type === "checkbox") this.checked = !this.checked;
      else if (!this.checked) this.checked = true;
      fireTrusted(this, new Event("input", { bubbles: true, composed: true }));
      fireTrusted(this, new Event("change", { bubbles: true }));
    } else if (isSubmitButton(this) && this.form !== null) {
      this.form.requestSubmit(this);
    } else if ((isControl(this, "a") || isControl(this, "area")) && this.hasAttribute("href")) {
      const href = this.href;
      if (/^https?:/i.test(href) && !/^_blank$/i.test(this.getAttribute("target") ?? "")) op_tl_nav(href, false, false);
    }
  },
  writable: true, enumerable: true, configurable: true,
});

// ---- select.add·remove, Option·Image 생성자

{
  const Select = INTERFACES.HTMLSelectElement;
  defProp(Select.prototype, "add", {
    value: function add(element, before = null) {
      requireArgs(arguments.length, 1, "HTMLSelectElement", "add");
      if (!isControl(element, "option") && !isControl(element, "optgroup")) throw new TypeError("Failed to execute 'add' on 'HTMLSelectElement': parameter 1 is not of type 'HTMLOptionElement or HTMLOptGroupElement'.");
      let ref = null;
      if (typeof before === "number") ref = this.options[before] ?? null;
      else if (before !== null && before !== undefined) ref = before;
      if (ref !== null && !this.contains(ref)) throw domError("NotFoundError", "Failed to execute 'add' on 'HTMLSelectElement': The node before which the new node is to be inserted is not a child of this node.");
      (ref === null ? this : ref.parentNode).insertBefore(element, ref);
    },
    writable: true, enumerable: true, configurable: true,
  });
  defProp(Select.prototype, "remove", {
    value: function remove(index) {
      if (arguments.length === 0) { Element.prototype.remove.call(this); return; }
      const o = this.options[Number(index) | 0];
      if (o !== undefined) o.remove();
    },
    writable: true, enumerable: true, configurable: true,
  });
  defProp(Select.prototype, "item", { value: function item(i) { return this.options[Number(i) | 0] ?? null; }, writable: true, enumerable: true, configurable: true });
}

function namedConstructor(name, Interface, make) {
  const F = {
    [name]: function (...args) {
      if (!new.target) throw new TypeError(`Failed to construct '${name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function.`);
      return make(...args);
    },
  }[name];
  F.prototype = Interface.prototype;
  defProp(F, "prototype", { writable: false });
  return F;
}
const Image = namedConstructor("Image", INTERFACES.HTMLImageElement, (width, height) => {
  const img = globalThis.document.createElement("img");
  if (width !== undefined) img.setAttribute("width", String(Number(width) | 0));
  if (height !== undefined) img.setAttribute("height", String(Number(height) | 0));
  return img;
});
const Option = namedConstructor("Option", INTERFACES.HTMLOptionElement, (text = "", value = undefined, defaultSelected = false, selected = false) => {
  const o = globalThis.document.createElement("option");
  if (text !== "") o.appendChild(globalThis.document.createTextNode(toDOMString(text)));
  if (value !== undefined) o.setAttribute("value", toDOMString(value));
  if (defaultSelected) o.setAttribute("selected", "");
  if (selected) o.selected = true;
  return o;
});

export { MouseEvent, PointerEvent, KeyboardEvent, FocusEvent, InputEvent, SubmitEvent, FormData, Image, Option, constructEntries };
