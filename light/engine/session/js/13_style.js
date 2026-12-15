// 인라인 스타일, 계산된 스타일의 최소 모형, 레이아웃 없는 좌표, 뷰포트 모형(matchMedia·screen)과 스크롤 호출.
// 근거: CSSOM 6(CSSStyleDeclaration, cssText 직렬화), CSSOM View 4·5·6(DOMRect, 요소의 크기·스크롤 속성, Screen, MediaQueryList),
// Media Queries 4(값 비교), HTML 3.2.6(ElementCSSInlineStyle).
//
// 이 엔진에는 렌더링도 스타일시트 계단식(cascade)도 없다. 그래서 다음은 정직하게 한계를 둔다.
//  - `el.style`은 `style` 속성의 선언을 읽고 쓰는 것이 전부다. 단축 속성은 펼치지 않는다(`margin`을 넣어도 `marginTop`은 비어 있다).
//  - `getComputedStyle`은 인라인 선언 외에 display·visibility·position·opacity·overflow·direction 몇 가지의 기본값만 돌려준다.
//    나머지는 빈 문자열이다(스타일시트를 해석하지 않는다).
//  - 좌표와 크기는 모두 0이고 `getClientRects()`는 비어 있다: 레이아웃이 없다는 사실 그대로다.
//  - 뷰포트는 1280x800, 배율 1, 밝은 테마, 포인터 없음에 가까운 고정 모형이다. 미디어 쿼리는 이 모형으로만 계산한다.
import { op_tl_attr_get, op_tl_ns, op_tl_local } from "ext:core/ops";
import { DOMException, domError, toDOMString, toDouble, requireArgs, iface, defProp, isCallable } from "ext:tl/00_idl.js";
import { EventTarget, Event, fireTrusted } from "ext:tl/01_events.js";
import { setAttribute, wrap } from "ext:tl/03_registry.js";
import { Document, ShadowRoot, Element, hOf, memo } from "ext:tl/04_nodes.js";
import { HTMLElement, INTERFACES } from "ext:tl/05_html.js";

// ---- CSS 속성 이름표: 자주 쓰이는 표준 속성. 이름표에 없는 속성은 setProperty/getPropertyValue로만 다룬다

const PROPERTY_NAMES = (
  "align-content align-items align-self all animation animation-delay animation-direction animation-duration animation-fill-mode " +
  "animation-iteration-count animation-name animation-play-state animation-timing-function appearance aspect-ratio backdrop-filter " +
  "backface-visibility background background-attachment background-blend-mode background-clip background-color background-image " +
  "background-origin background-position background-position-x background-position-y background-repeat background-size border " +
  "border-bottom border-bottom-color border-bottom-left-radius border-bottom-right-radius border-bottom-style border-bottom-width " +
  "border-collapse border-color border-image border-left border-left-color border-left-style border-left-width border-radius " +
  "border-right border-right-color border-right-style border-right-width border-spacing border-style border-top border-top-color " +
  "border-top-left-radius border-top-right-radius border-top-style border-top-width border-width bottom box-shadow box-sizing " +
  "break-after break-before break-inside caption-side caret-color clear clip clip-path color color-scheme column-count column-gap " +
  "column-rule column-width columns contain content counter-increment counter-reset cursor direction display empty-cells fill " +
  "filter flex flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap float font font-family font-feature-settings " +
  "font-kerning font-size font-size-adjust font-stretch font-style font-variant font-variant-numeric font-weight gap grid " +
  "grid-area grid-auto-columns grid-auto-flow grid-auto-rows grid-column grid-column-end grid-column-start grid-gap grid-row " +
  "grid-row-end grid-row-start grid-template grid-template-areas grid-template-columns grid-template-rows height hyphens " +
  "image-rendering inset inset-block inset-inline isolation justify-content justify-items justify-self left letter-spacing " +
  "line-break line-height list-style list-style-image list-style-position list-style-type margin margin-block margin-bottom " +
  "margin-inline margin-left margin-right margin-top mask mask-image max-height max-width min-height min-width mix-blend-mode " +
  "object-fit object-position opacity order orphans outline outline-color outline-offset outline-style outline-width overflow " +
  "overflow-anchor overflow-wrap overflow-x overflow-y overscroll-behavior padding padding-block padding-bottom padding-inline " +
  "padding-left padding-right padding-top page-break-after page-break-before page-break-inside perspective perspective-origin " +
  "place-content place-items place-self pointer-events position quotes resize right rotate row-gap scale scroll-behavior " +
  "scroll-margin scroll-padding scroll-snap-align scroll-snap-type scrollbar-color scrollbar-gutter scrollbar-width shape-outside " +
  "stroke stroke-width tab-size table-layout text-align text-align-last text-decoration text-decoration-color text-decoration-line " +
  "text-decoration-style text-indent text-overflow text-rendering text-shadow text-size-adjust text-transform top touch-action " +
  "transform transform-box transform-origin transform-style transition transition-delay transition-duration transition-property " +
  "transition-timing-function translate unicode-bidi user-select vertical-align visibility white-space widows width will-change " +
  "word-break word-spacing word-wrap writing-mode z-index zoom"
).split(" ");
// Chrome이 접두사 별칭을 여전히 가진 속성: 기능 검사(`"WebkitAnimation" in el.style`)가 참이 되어야 접두사 없는 쪽을 고르지 않는다
const PREFIXED = PROPERTY_NAMES.filter((p) => /^(animation|transition|transform|appearance|user-select|backdrop-filter|filter|mask|box-sizing|box-shadow|flex|align-|justify-|order|perspective|backface|text-size-adjust|clip-path|hyphens|column)/.test(p));

function camel(dashed) {
  return dashed.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
}

// ---- 선언 목록 파싱·직렬화 (CSSOM 6.7.2 serialize a CSS declaration block)

// CSS Syntax 3 4.3: 문자열 토큰(닫히지 않은 것도 끝까지)과 이스케이프는 한 덩어리이고, 구분에 쓰이는 기호는 그 밖에서만 뜻이 있다.
const NESTING_MARKS = /\\[\s\S]|"(?:[^"\\]|\\[\s\S])*"?|'(?:[^'\\]|\\[\s\S])*'?|[(){};]/g;

/** 문자열·이스케이프 밖의 `( ) { } ;`를 [기호, 위치]로 차례로 내놓는다. */
function* marks(text) {
  const scan = new RegExp(NESTING_MARKS.source, "g");
  for (let hit = scan.exec(text); hit !== null; hit = scan.exec(text)) {
    if (hit[0].length === 1 && "(){};".includes(hit[0])) yield [hit[0], hit.index];
  }
}

/** 세미콜론으로 선언을 가른다. 따옴표·괄호 안의 세미콜론은 가르지 않는다. */
function splitDeclarations(text) {
  const out = [];
  let parens = 0;
  let start = 0;
  for (const [mark, at] of marks(text)) {
    if (mark === "(") parens++;
    else if (mark === ")") parens = Math.max(0, parens - 1);
    else if (mark === ";" && parens === 0) {
      out.push(text.slice(start, at));
      start = at + 1;
    }
  }
  out.push(text.slice(start));
  return out;
}

function parseDeclarations(text) {
  const decls = [];
  for (const raw of splitDeclarations(text)) {
    const colon = raw.indexOf(":");
    if (colon < 0) continue;
    let name = raw.slice(0, colon).trim();
    let value = raw.slice(colon + 1).trim();
    if (name === "" || value === "") continue;
    if (!name.startsWith("--")) name = name.toLowerCase();
    let important = false;
    const m = /!\s*important$/i.exec(value);
    if (m !== null) {
      important = true;
      value = value.slice(0, m.index).trim();
      if (value === "") continue;
    }
    const at = decls.findIndex((d) => d.name === name);
    if (at >= 0) decls.splice(at, 1);
    decls.push({ name, value, important });
  }
  return decls;
}

function serializeDeclarations(decls) {
  return decls.map((d) => `${d.name}: ${d.value}${d.important ? " !important" : ""};`).join(" ");
}

const TOKEN = {};

// 계산된 스타일이 아는 몇 가지 기본값(스타일시트를 해석하지 않으므로 UA 기본값만이다)
const BLOCK_TAGS = new Set(["address", "article", "aside", "blockquote", "body", "dd", "details", "dialog", "div", "dl", "dt", "fieldset", "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hgroup", "hr", "html", "legend", "main", "menu", "nav", "ol", "p", "pre", "search", "section", "summary", "ul"]);
const HIDDEN_TAGS = new Set(["area", "base", "basefont", "datalist", "head", "link", "meta", "noembed", "noframes", "param", "rp", "script", "style", "template", "title"]);

function defaultDisplay(el) {
  const h = hOf(el);
  if (op_tl_ns(h) !== 0) return "inline";
  const local = op_tl_local(h);
  if (HIDDEN_TAGS.has(local) || op_tl_attr_get(h, "hidden") !== null) return "none";
  if (BLOCK_TAGS.has(local)) return "block";
  if (local === "li") return "list-item";
  if (local === "table") return "table";
  if (local === "tr") return "table-row";
  if (local === "td" || local === "th") return "table-cell";
  return "inline";
}

const COMPUTED_DEFAULTS = { visibility: "visible", position: "static", opacity: "1", overflow: "visible", direction: "ltr", "pointer-events": "auto", "z-index": "auto" };

class CSSStyleDeclaration {
  #el; #computed; #text = null; #decls = [];
  constructor(token, el, computed) {
    if (token !== TOKEN) throw new TypeError("Illegal constructor");
    this.#el = el;
    this.#computed = computed;
  }
  #list() {
    const text = op_tl_attr_get(hOf(this.#el), "style") ?? "";
    if (text !== this.#text) {
      this.#text = text;
      this.#decls = parseDeclarations(text);
    }
    return this.#decls;
  }
  #store(decls) {
    const text = serializeDeclarations(decls);
    this.#text = text;
    this.#decls = decls;
    setAttribute(this.#el, "style", text);
  }
  #writable(method) {
    if (this.#computed) throw domError("NoModificationAllowedError", `Failed to execute '${method}' on 'CSSStyleDeclaration': These styles are computed, and therefore the '${method}' property is read-only.`);
  }
  get length() { return this.#computed ? 0 : this.#list().length; }
  item(index) {
    requireArgs(arguments.length, 1, "CSSStyleDeclaration", "item");
    const i = Number(index);
    const l = this.#computed ? [] : this.#list();
    return Number.isInteger(i) && i >= 0 && i < l.length ? l[i].name : "";
  }
  getPropertyValue(property) {
    requireArgs(arguments.length, 1, "CSSStyleDeclaration", "getPropertyValue");
    let name = toDOMString(property);
    if (!name.startsWith("--")) name = name.toLowerCase();
    const d = this.#list().find((x) => x.name === name);
    if (d !== undefined) return d.value;
    if (!this.#computed) return "";
    if (name === "display") return defaultDisplay(this.#el);
    return COMPUTED_DEFAULTS[name] ?? "";
  }
  getPropertyPriority(property) {
    requireArgs(arguments.length, 1, "CSSStyleDeclaration", "getPropertyPriority");
    let name = toDOMString(property);
    if (!name.startsWith("--")) name = name.toLowerCase();
    return this.#list().find((x) => x.name === name)?.important ? "important" : "";
  }
  setProperty(property, value, priority = "") {
    requireArgs(arguments.length, 2, "CSSStyleDeclaration", "setProperty");
    this.#writable("setProperty");
    let name = toDOMString(property);
    if (!name.startsWith("--")) name = name.toLowerCase();
    value = value === null ? "" : toDOMString(value).trim();
    if (value === "") { this.removeProperty(name); return; }
    priority = toDOMString(priority).toLowerCase();
    if (priority !== "" && priority !== "important") return;
    const decls = this.#list().filter((d) => d.name !== name);
    decls.push({ name, value, important: priority === "important" });
    this.#store(decls);
  }
  removeProperty(property) {
    requireArgs(arguments.length, 1, "CSSStyleDeclaration", "removeProperty");
    this.#writable("removeProperty");
    let name = toDOMString(property);
    if (!name.startsWith("--")) name = name.toLowerCase();
    const decls = this.#list();
    const at = decls.findIndex((d) => d.name === name);
    if (at < 0) return "";
    const old = decls[at].value;
    this.#store(decls.filter((_, i) => i !== at));
    return old;
  }
  get cssText() { return this.#computed ? "" : serializeDeclarations(this.#list()); }
  set cssText(v) {
    this.#writable("cssText");
    this.#store(parseDeclarations(toDOMString(v)));
  }
  get parentRule() { return null; }
  get cssFloat() { return this.getPropertyValue("float"); }
  set cssFloat(v) { this.setProperty("float", v); }
}
for (const dashed of PROPERTY_NAMES) {
  const get = function () { return this.getPropertyValue(dashed); };
  const set = function (v) { this.setProperty(dashed, v); };
  const names = [camel(dashed)];
  if (PREFIXED.includes(dashed)) {
    const base = camel(dashed);
    names.push("webkit" + base[0].toUpperCase() + base.slice(1), "Webkit" + base[0].toUpperCase() + base.slice(1));
  }
  for (const n of names) {
    if (n !== "float") defProp(CSSStyleDeclaration.prototype, n, { get, set, enumerable: true, configurable: true });
  }
}
iface(CSSStyleDeclaration);

// ElementCSSInlineStyle: HTMLElement·SVGElement·MathMLElement
for (const C of [HTMLElement, INTERFACES.SVGElement, INTERFACES.MathMLElement]) {
  defProp(C.prototype, "style", {
    get() { return memo(this, "style", () => new CSSStyleDeclaration(TOKEN, this, false)); },
    set(v) { this.style.cssText = v; },
    enumerable: true, configurable: true,
  });
}

function getComputedStyle(element, pseudo = undefined) {
  requireArgs(arguments.length, 1, "Window", "getComputedStyle");
  if (!(element instanceof Element)) throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
  return new CSSStyleDeclaration(TOKEN, element, true);
}

// ---- CSSStyleSheet(구성 가능한 스타일시트): 규칙 텍스트를 보관할 뿐 선택자 매칭이나 계단식에는 쓰지 않는다

/** 최상위 `{ }` 블록(또는 `;`로 끝나는 @규칙)마다 규칙 하나로 가른다. 따옴표·괄호 안의 기호는 건너뛴다. */
function splitRules(text) {
  const rules = [];
  let blocks = 0;
  let start = 0;
  text = text.replace(/\/\*[\s\S]*?\*\//g, "");
  const cut = (at) => {
    rules.push(text.slice(start, at + 1).trim());
    start = at + 1;
  };
  for (const [mark, at] of marks(text)) {
    if (mark === "{") blocks++;
    else if (mark === "}" && blocks > 0) {
      blocks--;
      if (blocks === 0) cut(at);
    } else if (mark === ";" && blocks === 0) cut(at);
  }
  const rest = text.slice(start).trim();
  if (rest !== "") rules.push(rest);
  return rules.filter((r) => r !== "");
}

const SHEET_TOKEN = {};
/** `<style>` 요소가 만든 시트 -> 그 요소(ownerNode). */
const ownerOf = new WeakMap();
class CSSRule {
  #text;
  constructor(token, text) {
    if (token !== SHEET_TOKEN) throw new TypeError("Illegal constructor");
    this.#text = text;
  }
  get cssText() { return this.#text; }
  get selectorText() { const i = this.#text.indexOf("{"); return i < 0 ? "" : this.#text.slice(0, i).trim(); }
  get parentRule() { return null; }
}
iface(CSSRule);

/** `<link>`가 만든 시트의 주소(`href`)와, 다른 origin이라 규칙을 읽을 수 없는 시트(CSSOM의 origin-clean 플래그가 꺼진 시트). */
const hrefOf = new WeakMap();
const notOriginClean = new WeakSet();
/** 규칙을 읽거나 바꾸기 전: origin-clean이 아닌 시트는 SecurityError(CSSOM 6.1). */
function requireClean(sheet, what) {
  if (notOriginClean.has(sheet)) throw domError("SecurityError", `Failed to ${what} on 'CSSStyleSheet': Cannot access rules`);
}
let fillRules = null; // (시트, 글자) -> 규칙을 채운다. 페이지가 바꿀 수 있는 replaceSync를 거치지 않는다

class CSSStyleSheet {
  // 링크 시트의 규칙 글자는 처음 읽거나 바꿀 때 가른다(`#source`): 대부분의 페이지는 규칙을 읽지 않으므로 가른 사본을 미리 만들지 않는다
  #rules = []; #source = null; #disabled = false; #media;
  static {
    fillRules = (sheet, text) => { sheet.#rules = []; sheet.#source = text; };
  }
  #list() {
    if (this.#source !== null) {
      this.#rules = splitRules(this.#source);
      this.#source = null;
    }
    return this.#rules;
  }
  constructor(options = undefined) {
    this.#media = options?.media === undefined ? "" : toDOMString(options.media);
    this.#disabled = !!options?.disabled;
  }
  get cssRules() {
    requireClean(this, "read the 'cssRules' property");
    return Object.freeze(this.#list().map((t) => new CSSRule(SHEET_TOKEN, t)));
  }
  get rules() {
    requireClean(this, "read the 'rules' property");
    return this.cssRules;
  }
  get disabled() { return this.#disabled; }
  set disabled(v) { this.#disabled = !!v; }
  get media() { return this.#media; }
  get href() { return hrefOf.get(this) ?? null; }
  get ownerNode() { return ownerOf.get(this) ?? null; }
  get ownerRule() { return null; }
  get parentStyleSheet() { return null; }
  get title() { return null; }
  get type() { return "text/css"; }
  insertRule(rule, index = 0) {
    requireArgs(arguments.length, 1, "CSSStyleSheet", "insertRule");
    requireClean(this, "execute 'insertRule'");
    const parts = splitRules(toDOMString(rule));
    if (parts.length !== 1) throw domError("SyntaxError", "Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to parse the rule.");
    index = Number(index) >>> 0;
    if (index > this.#list().length) throw domError("IndexSizeError", "Failed to execute 'insertRule' on 'CSSStyleSheet': The index provided is larger than the maximum index.");
    this.#rules.splice(index, 0, parts[0]);
    return index;
  }
  deleteRule(index) {
    requireArgs(arguments.length, 1, "CSSStyleSheet", "deleteRule");
    requireClean(this, "execute 'deleteRule'");
    index = Number(index) >>> 0;
    if (index >= this.#list().length) throw domError("IndexSizeError", "Failed to execute 'deleteRule' on 'CSSStyleSheet': The index provided is larger than the maximum index.");
    this.#rules.splice(index, 1);
  }
  replaceSync(text) {
    requireArgs(arguments.length, 1, "CSSStyleSheet", "replaceSync");
    this.#rules = splitRules(toDOMString(text));
    this.#source = null;
  }
  replace(text) {
    requireArgs(arguments.length, 1, "CSSStyleSheet", "replace");
    this.#rules = splitRules(toDOMString(text));
    this.#source = null;
    return Promise.resolve(this);
  }
}
iface(CSSStyleSheet);

// 문서와 shadow root가 공유하는 adoptedStyleSheets: 목록을 보관만 한다(스타일 계산을 하지 않으므로 효과는 없다)
const adopted = new WeakMap();
for (const C of [Document, ShadowRoot]) {
  defProp(C.prototype, "adoptedStyleSheets", {
    get() { return adopted.get(this) ?? (adopted.set(this, []), adopted.get(this)); },
    set(v) {
      const list = Array.from(v);
      if (!list.every((s) => s instanceof CSSStyleSheet)) throw new TypeError(`Failed to set the 'adoptedStyleSheets' property on '${C.name}': Failed to convert value to 'CSSStyleSheet'.`);
      adopted.set(this, list);
    },
    enumerable: true, configurable: true,
  });
}

// ---- `<style>`의 sheet와 document.styleSheets (HTML 4.2.6 "update a style block", CSSOM 6.2 StyleSheetList)
// 시트는 요소가 문서에 연결돼 있을 때만 있다. 요소의 글자가 바뀌면 시트를 그 글자로 다시 만들고, 글자가 그대로면(스크립트가
// insertRule로 규칙을 넣은 경우: styled-components의 빠른 모드) 시트를 그대로 둔다. 규칙은 보관만 하고 계단식에는 쓰지 않는다.

const styleSheetOf = new WeakMap();
function sheetOfStyle(el) {
  if (!el.isConnected) {
    styleSheetOf.delete(el);
    return null;
  }
  const type = el.getAttribute("type");
  if (type !== null && type !== "" && type.trim().toLowerCase() !== "text/css") return null;
  const text = el.textContent;
  let held = styleSheetOf.get(el);
  if (held === undefined) {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(text);
    ownerOf.set(sheet, el);
    held = { sheet, text };
    styleSheetOf.set(el, held);
  } else if (held.text !== text) {
    held.sheet.replaceSync(text);
    held.text = text;
  }
  return held.sheet;
}
defProp(INTERFACES.HTMLStyleElement.prototype, "sheet", { get() { return sheetOfStyle(this); }, enumerable: true, configurable: true });

class StyleSheetList {
  constructor(token, sheets) {
    if (token !== SHEET_TOKEN) throw new TypeError("Illegal constructor");
    sheets.forEach((s, i) => defProp(this, i, { value: s, enumerable: true }));
    defProp(this, "length", { value: sheets.length });
  }
  item(index) { return this[Number(index) >>> 0] ?? null; }
  [Symbol.iterator]() { return Array.prototype[Symbol.iterator].call(this); }
}
iface(StyleSheetList);
// ---- `<link rel=stylesheet>`의 시트 (HTML 4.2.4 "fetch and process the linked resource", 4.6.7.18 "stylesheet")
// 로더(`style.rs`)가 가져온 결과를 `registerLinkSheet`로 알린다: 같은 origin 시트는 규칙 글자와 함께, 다른 origin 시트는 규칙 없이(origin-clean이 아님),
// 가져오지 못한 시트는 실패로. 시트는 요소가 문서에 붙어 있고 rel에 stylesheet가 있는 동안만 보인다.
const linkSheetOf = new WeakMap(); // link 요소 -> 그 시트
const relIsStylesheet = (rel) => rel !== null && rel.split(/[\t\n\f\r ]+/).some((t) => t.toLowerCase() === "stylesheet");
function sheetOfLink(el) {
  const s = linkSheetOf.get(el);
  if (s === undefined || !el.isConnected || !relIsStylesheet(op_tl_attr_get(hOf(el), "rel"))) return null;
  return s;
}
defProp(INTERFACES.HTMLLinkElement.prototype, "sheet", { get() { return sheetOfLink(this); }, enumerable: true, configurable: true });

/** 로더가 부른다: `code` 0은 같은 origin 시트(`text`가 규칙), 1은 다른 origin 시트(규칙을 읽을 수 없다), 2는 실패. 그 요소에 load·error를 보낸다. */
function registerLinkSheet(h, code, text, href) {
  const el = wrap(h);
  if (el === null) return;
  if (code === 2) {
    linkSheetOf.delete(el);
    fireTrusted(el, new Event("error"));
    return;
  }
  const sheet = new CSSStyleSheet({ media: op_tl_attr_get(h, "media") ?? "" });
  if (code === 0) fillRules(sheet, text);
  else notOriginClean.add(sheet);
  ownerOf.set(sheet, el);
  hrefOf.set(sheet, href);
  linkSheetOf.set(el, sheet);
  fireTrusted(el, new Event("load"));
}

defProp(Document.prototype, "styleSheets", {
  get() {
    const sheets = [];
    for (const el of this.querySelectorAll("style, link")) {
      const s = op_tl_local(hOf(el)) === "link" ? sheetOfLink(el) : sheetOfStyle(el);
      if (s !== null) sheets.push(s);
    }
    return new StyleSheetList(SHEET_TOKEN, sheets);
  },
  enumerable: true, configurable: true,
});

// ---- CSS 이름공간: escape와 supports

const CSS = {
  // CSSOM 6.6.1 serialize an identifier
  escape(value) {
    requireArgs(arguments.length, 1, "CSS", "escape");
    const s = toDOMString(value);
    let out = "";
    for (let i = 0; i < s.length; i++) {
      const code = s.codePointAt(i);
      if (code > 0xffff) i++;
      const ch = String.fromCodePoint(code);
      if (code === 0) out += "�";
      else if ((code >= 1 && code <= 0x1f) || code === 0x7f || (i === 0 && code >= 0x30 && code <= 0x39) || (i === 1 && code >= 0x30 && code <= 0x39 && s[0] === "-")) out += `\\${code.toString(16)} `;
      else if (i === 0 && code === 0x2d && s.length === 1) out += "\\-";
      else if (code >= 0x80 || code === 0x2d || code === 0x5f || (code >= 0x30 && code <= 0x39) || (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a)) out += ch;
      else out += `\\${ch}`;
    }
    return out;
  },
  // 값 문법을 해석하지 않으므로 속성 이름을 아는지만 본다(두 인자 형태). 조건 문자열 형태는 속성 이름 하나만 알아본다
  supports(a, b = undefined) {
    requireArgs(arguments.length, 1, "CSS", "supports");
    if (arguments.length >= 2) {
      const name = toDOMString(a).trim().toLowerCase();
      return (PROPERTY_NAMES.includes(name) || name.startsWith("--")) && toDOMString(b).trim() !== "";
    }
    const m = /^\(?\s*([a-z-]+)\s*:\s*[^)]+\)?$/i.exec(toDOMString(a).trim());
    return m !== null && PROPERTY_NAMES.includes(m[1].toLowerCase());
  },
};
defProp(CSS, Symbol.toStringTag, { value: "CSS", configurable: true });

// ---- DOMRect와 레이아웃 없는 좌표

const RECT_MEMBERS = ["x", "y", "width", "height", "top", "right", "bottom", "left"];

class DOMRectReadOnly {
  #x; #y; #w; #h;
  constructor(x = 0, y = 0, width = 0, height = 0) {
    this.#x = toDouble(x); this.#y = toDouble(y); this.#w = toDouble(width); this.#h = toDouble(height);
  }
  get x() { return this.#x; }
  get y() { return this.#y; }
  get width() { return this.#w; }
  get height() { return this.#h; }
  get top() { return Math.min(this.#y, this.#y + this.#h); }
  get right() { return Math.max(this.#x, this.#x + this.#w); }
  get bottom() { return Math.max(this.#y, this.#y + this.#h); }
  get left() { return Math.min(this.#x, this.#x + this.#w); }
  // WebIDL 3.7: [Default] toJSON은 정의된 순서대로 읽기 전용 속성 여덟 개를 담은 객체를 만든다.
  toJSON() {
    const out = {};
    for (const key of RECT_MEMBERS) out[key] = this[key];
    return out;
  }
  static fromRect(other = {}) { return new DOMRectReadOnly(other.x, other.y, other.width, other.height); }
}
iface(DOMRectReadOnly);
class DOMRect extends DOMRectReadOnly {
  #x; #y; #w; #h;
  constructor(x = 0, y = 0, width = 0, height = 0) {
    super(x, y, width, height);
    this.#x = toDouble(x); this.#y = toDouble(y); this.#w = toDouble(width); this.#h = toDouble(height);
  }
  get x() { return this.#x; } set x(v) { this.#x = toDouble(v); }
  get y() { return this.#y; } set y(v) { this.#y = toDouble(v); }
  get width() { return this.#w; } set width(v) { this.#w = toDouble(v); }
  get height() { return this.#h; } set height(v) { this.#h = toDouble(v); }
  get top() { return Math.min(this.#y, this.#y + this.#h); }
  get right() { return Math.max(this.#x, this.#x + this.#w); }
  get bottom() { return Math.max(this.#y, this.#y + this.#h); }
  get left() { return Math.min(this.#x, this.#x + this.#w); }
  static fromRect(other = {}) { return new DOMRect(other.x, other.y, other.width, other.height); }
}
iface(DOMRect);

// 문서 루트(html)와 body는 뷰포트 모형만큼의 크기를 가진다(CSSOM View: 루트의 clientWidth·clientHeight는 뷰포트 크기다).
// 반응형 페이지가 `body.clientWidth >= 1080` 같은 검사로 데스크톱 배치를 고르기 때문이다. 그 밖의 요소는 배치가 없어 0이다.
const SIZE_GETTERS = ["offsetWidth", "offsetHeight", "clientWidth", "clientHeight", "scrollWidth", "scrollHeight"];
const OFFSET_GETTERS = ["offsetLeft", "offsetTop", "clientLeft", "clientTop"];
function isViewportSized(el) {
  const h = hOf(el);
  if (op_tl_ns(h) !== 0) return false;
  const local = op_tl_local(h);
  return local === "html" || local === "body";
}
for (const name of SIZE_GETTERS) {
  const target = name.startsWith("offset") ? HTMLElement : Element;
  const vertical = name.endsWith("Height");
  defProp(target.prototype, name, { get() { return isViewportSized(this) ? (vertical ? VIEWPORT.height : VIEWPORT.width) : 0; }, enumerable: true, configurable: true });
}
for (const name of OFFSET_GETTERS) {
  const target = name.startsWith("offset") ? HTMLElement : Element;
  defProp(target.prototype, name, { get() { return 0; }, enumerable: true, configurable: true });
}
defProp(HTMLElement.prototype, "offsetParent", { get() { return null; }, enumerable: true, configurable: true });
for (const name of ["scrollTop", "scrollLeft"]) {
  defProp(Element.prototype, name, { get() { return 0; }, set(v) { toDouble(v); }, enumerable: true, configurable: true });
}
function geometry(proto) {
  defProp(proto, "getBoundingClientRect", {
    value: function getBoundingClientRect() {
      return isViewportSized(this) ? new DOMRect(0, 0, VIEWPORT.width, VIEWPORT.height) : new DOMRect(0, 0, 0, 0);
    },
    writable: true, enumerable: true, configurable: true,
  });
  defProp(proto, "getClientRects", { value: function getClientRects() { return isViewportSized(this) ? [new DOMRect(0, 0, VIEWPORT.width, VIEWPORT.height)] : []; }, writable: true, enumerable: true, configurable: true });
  for (const m of ["scrollIntoView", "scrollTo", "scrollBy", "scroll"]) {
    defProp(proto, m, { value: { [m]() {} }[m], writable: true, enumerable: true, configurable: true });
  }
}
geometry(Element.prototype);

// ---- 미디어 쿼리: 고정 뷰포트 모형으로 계산한다

const VIEWPORT = { width: 1280, height: 800 };

function lengthToPx(text) {
  const m = /^(-?[\d.]+)(px|em|rem|vw|vh)?$/.exec(text.trim());
  if (m === null) return NaN;
  const n = Number(m[1]);
  switch (m[2]) {
    case "em": case "rem": return n * 16;
    case "vw": return (n * VIEWPORT.width) / 100;
    case "vh": return (n * VIEWPORT.height) / 100;
    default: return n;
  }
}

/** 미디어 기능 하나. 이 모형이 모르는 기능은 `null`이다(Media Queries 4: 알 수 없는 기능을 가진 쿼리는 통째로 거짓이다). */
function evalFeature(raw) {
  const m = /^\s*([a-z-]+)\s*(?::\s*(.+?)\s*)?$/i.exec(raw);
  if (m === null) return null;
  const name = m[1].toLowerCase();
  const value = m[2]?.toLowerCase();
  const num = (v, px) => { const n = value === undefined ? NaN : lengthToPx(value); return Number.isNaN(n) ? null : v(px, n); };
  switch (name) {
    case "width": return value === undefined ? true : num((a, b) => a === b, VIEWPORT.width) ?? false;
    case "min-width": return num((a, b) => a >= b, VIEWPORT.width) ?? false;
    case "max-width": return num((a, b) => a <= b, VIEWPORT.width) ?? false;
    case "height": return value === undefined ? true : num((a, b) => a === b, VIEWPORT.height) ?? false;
    case "min-height": return num((a, b) => a >= b, VIEWPORT.height) ?? false;
    case "max-height": return num((a, b) => a <= b, VIEWPORT.height) ?? false;
    case "orientation": return value === undefined ? true : value === "landscape";
    case "prefers-color-scheme": return value === "light";
    case "prefers-reduced-motion": return value === "no-preference";
    case "prefers-contrast": return value === "no-preference";
    case "prefers-reduced-data": return value === "no-preference";
    case "hover": case "any-hover": return value === undefined ? true : value === "hover";
    case "pointer": case "any-pointer": return value === undefined ? true : value === "fine";
    case "display-mode": return value === "browser";
    case "color": return value === undefined ? true : Number(value) <= 8;
    case "monochrome": return value === undefined ? false : Number(value) === 0;
    case "min-monochrome": return value !== undefined && Number(value) <= 0;
    case "max-monochrome": return value !== undefined && Number(value) >= 0;
    case "resolution": case "min-resolution": case "max-resolution": {
      const dppx = /^([\d.]+)(dppx|x|dpi)$/.exec(value ?? "");
      if (dppx === null) return false;
      const n = dppx[2] === "dpi" ? Number(dppx[1]) / 96 : Number(dppx[1]);
      return name === "resolution" ? n === 1 : name === "min-resolution" ? 1 >= n : 1 <= n;
    }
    case "-webkit-min-device-pixel-ratio": return value !== undefined && 1 >= Number(value);
    case "-webkit-max-device-pixel-ratio": return value !== undefined && 1 <= Number(value);
    case "-webkit-device-pixel-ratio": return value !== undefined && Number(value) === 1;
    default: return null;
  }
}

function evalMediaQuery(query) {
  query = query.trim().toLowerCase();
  if (query === "") return true;
  let negate = false;
  if (query.startsWith("not ")) { negate = true; query = query.slice(4).trim(); }
  else if (query.startsWith("only ")) query = query.slice(5).trim();
  let ok = true;
  const type = /^(all|screen|print|speech|tty|tv|projection|handheld|braille|embossed|aural)\b/.exec(query);
  if (type !== null) {
    ok = type[1] === "all" || type[1] === "screen";
    query = query.slice(type[0].length).trim();
    if (query.startsWith("and")) query = query.slice(3).trim();
  }
  for (const part of query.split(/\band\b/)) {
    const p = part.trim();
    if (p === "") continue;
    const m = /^\((.*)\)$/s.exec(p);
    if (m === null) return false;
    const r = evalFeature(m[1]);
    if (r === null) return false; // 모르는 기능이 있으면 `not`이 붙어 있어도 쿼리 전체가 거짓이다
    if (!r) ok = false;
  }
  return negate ? !ok : ok;
}

function evalMediaList(text) {
  return text.split(",").some((q) => evalMediaQuery(q));
}

const MQ_TOKEN = {};
class MediaQueryList extends EventTarget {
  #media; #matches;
  constructor(token, media) {
    if (token !== MQ_TOKEN) throw new TypeError("Illegal constructor");
    super();
    this.#media = media;
    this.#matches = evalMediaList(media);
  }
  get media() { return this.#media; }
  get matches() { return this.#matches; }
  addListener(callback) { if (callback !== null && callback !== undefined) this.addEventListener("change", callback); }
  removeListener(callback) { if (callback !== null && callback !== undefined) this.removeEventListener("change", callback); }
}
iface(MediaQueryList);

function matchMedia(query) {
  requireArgs(arguments.length, 1, "Window", "matchMedia");
  return new MediaQueryList(MQ_TOKEN, toDOMString(query));
}

class Screen {
  get width() { return VIEWPORT.width; }
  get height() { return VIEWPORT.height; }
  get availWidth() { return VIEWPORT.width; }
  get availHeight() { return VIEWPORT.height; }
  get availLeft() { return 0; }
  get availTop() { return 0; }
  get colorDepth() { return 24; }
  get pixelDepth() { return 24; }
}
iface(Screen);
const screenObject = Object.create(Screen.prototype);

export { CSSStyleSheet, StyleSheetList, CSSRule, CSSStyleDeclaration, CSS, DOMRect, DOMRectReadOnly, MediaQueryList, Screen, screenObject, getComputedStyle, matchMedia, geometry, VIEWPORT, registerLinkSheet };
void DOMException; void Event; void isCallable;
