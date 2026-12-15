// 문서 밖 구조를 다루는 웹 API: DOMParser·DOMImplementation·XMLSerializer, Range, Element.animate, MessageChannel·BroadcastChannel·MessageEvent, URL.createObjectURL.
// 근거: WHATWG DOM 5(Range), 4.5(DOMImplementation), DOM Parsing 2.? (DOMParser), Web Animations 1(Animation), HTML 9.4(채널 메시징), 8.3(MessageEvent), File API(blob URL).
// 문서가 하나뿐이므로 DOMParser·createHTMLDocument가 돌려주는 "문서"는 분리된 `html` 요소를 감싼 얇은 겉껍질이다. 그 안의 노드는 이 문서의 노드와 같은 소속이라
// importNode·adoptNode는 복제·떼어 내기로 줄어든다. 타이밍·레이아웃이 없으므로 Animation은 만들어지자마자 끝난 것으로 둔다.
// 지원하지 않는 것: XML로 파싱하는 DOMParser(text/html만), Range의 둘 이상 컨테이너에 걸친 삭제·복제, Transferable, blob: 주소 fetch.
import { op_tl_doc_url, op_tl_rel, op_tl_within, op_tl_charge_work } from "ext:core/ops";
import {
  domError, toDOMString, requireArgs, iface, defProp, isObject, isCallable, INTERNAL, illegal,
} from "ext:tl/00_idl.js";
import { Event, EventTarget, defineEventHandlers, fireTrusted } from "ext:tl/01_events.js";
import { ROOT, wrap, setRangeHook } from "ext:tl/03_registry.js";
import { Node, Document, Element, Text, CharacterData, hOf } from "ext:tl/04_nodes.js";
import { Blob } from "ext:tl/17_blob.js";

const mainDoc = () => wrap(ROOT);
const later = (f, ms = 0) => globalThis.setTimeout(f, ms);

// ---- 분리된 html 요소를 감싼 문서

const idSelector = (id) => `[id="${String(id).replace(/["\\]/g, "\\$&")}"]`;

class ParsedDocument {
  #root;
  constructor(token, root) {
    if (token !== INTERNAL) throw illegal();
    this.#root = root;
  }
  get nodeType() { return 9; }
  get nodeName() { return "#document"; }
  get documentElement() { return this.#root; }
  get doctype() { return null; }
  get head() { return this.#root.querySelector(":scope > head"); }
  get body() { return this.#root.querySelector(":scope > body"); }
  get title() { return this.#root.querySelector("title")?.textContent.trim().replace(/\s+/g, " ") ?? ""; }
  get contentType() { return "text/html"; }
  get characterSet() { return "UTF-8"; }
  get compatMode() { return "CSS1Compat"; }
  get readyState() { return "complete"; }
  get URL() { return op_tl_doc_url(); }
  get documentURI() { return op_tl_doc_url(); }
  get defaultView() { return null; }
  get ownerDocument() { return null; }
  get childNodes() { return [this.#root]; }
  get children() { return [this.#root]; }
  get firstChild() { return this.#root; }
  get firstElementChild() { return this.#root; }
  get lastChild() { return this.#root; }
  get lastElementChild() { return this.#root; }
  get implementation() { return implementation; }
  get forms() { return this.#root.querySelectorAll("form"); }
  get images() { return this.#root.querySelectorAll("img"); }
  get links() { return this.#root.querySelectorAll("a[href], area[href]"); }
  get scripts() { return this.#root.querySelectorAll("script"); }
  querySelector(sel) { return this.#root.matches(sel) ? this.#root : this.#root.querySelector(sel); }
  querySelectorAll(sel) {
    if (!this.#root.matches(sel)) return this.#root.querySelectorAll(sel);
    return [this.#root, ...this.#root.querySelectorAll(sel)];
  }
  getElementById(id) { return this.#root.querySelector(idSelector(id)); }
  getElementsByTagName(name) { return this.#root.getElementsByTagName(name); }
  getElementsByClassName(names) { return this.#root.getElementsByClassName(names); }
  contains(n) { return n === this || this.#root.contains(n); }
  createElement(...a) { return mainDoc().createElement(...a); }
  createElementNS(...a) { return mainDoc().createElementNS(...a); }
  createTextNode(...a) { return mainDoc().createTextNode(...a); }
  createComment(...a) { return mainDoc().createComment(...a); }
  createDocumentFragment() { return mainDoc().createDocumentFragment(); }
  createRange() { return new Range(); }
  importNode(node, deep = false) { return node.cloneNode(!!deep); }
  adoptNode(node) { node.parentNode?.removeChild(node); return node; }
  getRootNode() { return this; }
  hasChildNodes() { return true; }
  get [Symbol.toStringTag]() { return "HTMLDocument"; }
}

function parseHTMLDocument(markup) {
  const root = mainDoc().createElement("html");
  // `html` 요소를 맥락으로 한 조각 파싱: head·body가 알아서 생긴다
  root.innerHTML = markup;
  return new ParsedDocument(INTERNAL, root);
}

class DOMParser {
  parseFromString(string, type) {
    requireArgs(arguments.length, 2, "DOMParser", "parseFromString");
    string = toDOMString(string);
    type = toDOMString(type);
    if (!["text/html", "text/xml", "application/xml", "application/xhtml+xml", "image/svg+xml"].includes(type)) {
      throw new TypeError(`Failed to execute 'parseFromString' on 'DOMParser': The provided value '${type}' is not a valid enum value of type SupportedType.`);
    }
    if (type !== "text/html") throw domError("NotSupportedError", `Failed to execute 'parseFromString' on 'DOMParser': ${type} is not supported by this reader (text/html only).`);
    return parseHTMLDocument(string);
  }
}
iface(DOMParser);

class DOMImplementation {
  constructor(token) { if (token !== INTERNAL) throw illegal(); }
  createHTMLDocument(title = undefined) {
    const t = title === undefined ? "" : `<title>${toDOMString(title).replace(/&/g, "&amp;").replace(/</g, "&lt;")}</title>`;
    return parseHTMLDocument(`<!doctype html><html><head>${t}</head><body></body></html>`);
  }
  createDocument() { throw domError("NotSupportedError", "Failed to execute 'createDocument' on 'DOMImplementation': XML documents are not supported by this reader."); }
  createDocumentType() { throw domError("NotSupportedError", "Failed to execute 'createDocumentType' on 'DOMImplementation': not supported by this reader."); }
  hasFeature() { return true; }
}
iface(DOMImplementation);
const implementation = new DOMImplementation(INTERNAL);
defProp(Document.prototype, "implementation", { get() { return implementation; }, enumerable: true, configurable: true });

// ---- XMLSerializer (DOM Parsing 3: XML serialization). 접두사와 이름 공간 선언은 HTML 트리에 있는 만큼만 다룬다

const XHTML = "http://www.w3.org/1999/xhtml";
const VOID = new Set(["area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input", "keygen", "link", "menuitem", "meta", "param", "source", "track", "wbr"]);
const escText = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const escAttr = (s) => escText(s).replace(/"/g, "&quot;");

function serializeXML(node, inheritedNS) {
  switch (node.nodeType) {
    case 1: {
      const ns = node.namespaceURI;
      const name = node.localName;
      let out = `<${name}`;
      if (ns !== inheritedNS && ns !== null) out += ` xmlns="${escAttr(ns)}"`;
      for (const a of node.attributes) {
        if (a.name === "xmlns") continue; // 위에서 이름 공간 선언을 직접 정한다
        out += ` ${a.name}="${escAttr(a.value)}"`;
      }
      const kids = ns === XHTML && name === "template" && node.content ? node.content.childNodes : node.childNodes;
      if (kids.length === 0) {
        if (ns === XHTML) return out + (VOID.has(name) ? " />" : `></${name}>`);
        return out + "/>";
      }
      out += ">";
      const childNS = ns ?? inheritedNS;
      for (const k of kids) out += serializeXML(k, childNS);
      return out + `</${name}>`;
    }
    case 3: return escText(node.data);
    case 8: return `<!--${node.data}-->`;
    case 9: return (node.doctype ? serializeXML(node.doctype, null) : "") + (node.documentElement ? serializeXML(node.documentElement, null) : "");
    case 10: return `<!DOCTYPE ${node.name}>`;
    case 11: {
      let out = "";
      for (const k of node.childNodes) out += serializeXML(k, null);
      return out;
    }
    default: return "";
  }
}

class XMLSerializer {
  serializeToString(root) {
    requireArgs(arguments.length, 1, "XMLSerializer", "serializeToString");
    if (root instanceof ParsedDocument) return serializeXML(root.documentElement, null);
    if (!(root instanceof Node)) throw new TypeError("Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.");
    return serializeXML(root, null);
  }
}
iface(XMLSerializer);

// ---- Range

const lengthOf = (n) => (n instanceof CharacterData ? n.length : n.childNodes.length);
const indexOf = (n) => Array.prototype.indexOf.call(n.parentNode.childNodes, n);

/** DOM 5.? "position of a boundary point relative to another": -1 앞, 0 같음, 1 뒤. */
function cmpPoint(a, ao, b, bo) {
  if (a === b) return ao === bo ? 0 : ao < bo ? -1 : 1;
  // a가 b 뒤에 오면(자손 포함) 순서를 뒤집어 계산한다
  if (b.compareDocumentPosition(a) & 4) return -cmpPoint(b, bo, a, ao);
  if (a.contains(b)) {
    let child = b;
    while (child.parentNode !== a) child = child.parentNode;
    return indexOf(child) < ao ? 1 : -1;
  }
  return -1;
}

// live range(DOM 5.? "live ranges"): 문서를 바꾸면 range의 끝점이 따라 움직인다. 모든 range는 약한 참조로 등록해 두고(range가 쓰이지 않게 되면 회수된다),
// 변경 규칙은 `setRangeHook`으로 건 훅이 적용한다. 살아 있는 range가 없으면 훅이 꺼져 있어 변경에 비용이 없다.
// 변경 하나가 모든 range를 훑지 않도록 컨테이너 핸들 -> range 집합의 색인(`byContainer`)을 둔다: 삽입·글자 바꾸기·쪼개기는 해당 컨테이너의 range만 만지고,
// 제거는 지워지는 노드 안에 든 컨테이너만 골라(`prep`) 만진다. 훑은 걸음은 세션의 작업량 장부(`op_tl_charge_work`, `Limits::max_work`)에 올린다.
const liveRanges = new Set(); // WeakRef<Range>
const byContainer = new Map(); // 컨테이너 핸들 -> Set<WeakRef<Range>>(시작이나 끝 어느 쪽이든 그 컨테이너에 있는 range)
let pruneAt = 64;
let rangeInternals;

function linkRange(h, ref) {
  let s = byContainer.get(h);
  if (s === undefined) { s = new Set(); byContainer.set(h, s); }
  s.add(ref);
}
function unlinkRange(h, ref) {
  const s = byContainer.get(h);
  if (s === undefined) return;
  s.delete(ref);
  if (s.size === 0) byContainer.delete(h);
}
/** 회수된 range를 집합과 색인에서 걷어 낸다. */
function pruneRanges() {
  for (const ref of liveRanges) if (ref.deref() === undefined) liveRanges.delete(ref);
  for (const [h, s] of byContainer) {
    for (const ref of s) if (ref.deref() === undefined) s.delete(ref);
    if (s.size === 0) byContainer.delete(h);
  }
  pruneAt = Math.max(64, liveRanges.size * 2);
}
const charge = (units) => { if (units > 0) op_tl_charge_work(units); };

class Range {
  #sc; #so; #ec; #eo; #sh; #eh; #ref;
  constructor() {
    this.#ref = new WeakRef(this);
    this.#sc = this.#ec = mainDoc();
    this.#so = this.#eo = 0;
    this.#sh = this.#eh = hOf(this.#sc);
    linkRange(this.#sh, this.#ref);
    liveRanges.add(this.#ref);
    if (liveRanges.size > pruneAt) pruneRanges();
  }
  /** 끝점을 바꾸는 유일한 길: 컨테이너가 달라지면 색인도 맞춘다. */
  #place(sc, so, ec, eo) {
    const sh = hOf(sc);
    const eh = hOf(ec);
    if (sh !== this.#sh || eh !== this.#eh) {
      unlinkRange(this.#sh, this.#ref);
      unlinkRange(this.#eh, this.#ref);
      linkRange(sh, this.#ref);
      linkRange(eh, this.#ref);
      this.#sh = sh;
      this.#eh = eh;
    }
    this.#sc = sc; this.#so = so; this.#ec = ec; this.#eo = eo;
  }
  static {
    // 훅이 쓰는 규칙들. 컨테이너 색인으로 해당 range만 만지고, 만진 걸음 수를 작업량으로 올린다.
    const each = (h, cb) => {
      const s = byContainer.get(h);
      if (s === undefined) return 0;
      for (const ref of [...s]) {
        const r = ref.deref();
        if (r === undefined) { s.delete(ref); continue; }
        cb(r);
      }
      return s.size;
    };
    rangeInternals = {
      /** parent의 index번째 자식 앞에 count개가 들어왔다: 그 뒤를 가리키던 끝점이 count만큼 밀린다. */
      insert(h, index, count) {
        charge(1 + each(h, (r) => {
          if (r.#sh === h && r.#so > index) r.#so += count;
          if (r.#eh === h && r.#eo > index) r.#eo += count;
        }));
      },
      /**
       * `root` 안(자신 포함)에 든 끝점을 지금 트리에서 찾아 둔다: [{ r, s, e }](s·e는 시작·끝이 안에 있는가).
       * 바꾸기 전에 불러야 한다(바꾼 뒤에는 어느 끝점이 안에 있었는지 알 수 없다). `earlier`가 있으면 거기 이미 든 끝점은 뺀다
       * (먼저 일어난 제거가 옮긴 끝점을 뒤의 제거가 다시 옮기지 않게).
       */
      prep(root, earlier = null) {
        const found = [];
        if (byContainer.size === 0) return found;
        const hs = [];
        if (op_tl_rel(root, 1) < 0) {
          // 자식이 없으면 컨테이너로 가능한 것은 자기 자신뿐이다
          if (byContainer.has(root)) hs.push(root);
          charge(1);
        } else {
          const keys = [...byContainer.keys()];
          const inside = op_tl_within(root, keys);
          for (let i = 0; i < inside.length; i++) hs.push(keys[inside[i]]);
        }
        const skip = new Map();
        if (earlier !== null) for (const f of earlier) skip.set(f.r, f);
        const entries = new Map(); // range -> found 항목(시작과 끝이 서로 다른 컨테이너에 있어도 range마다 한 항목)
        for (const h of hs) {
          for (const ref of byContainer.get(h)) {
            const r = ref.deref();
            if (r === undefined) continue;
            const before = skip.get(r);
            const s = r.#sh === h && !(before !== undefined && before.s);
            const e = r.#eh === h && !(before !== undefined && before.e);
            if (!s && !e) continue;
            let entry = entries.get(r);
            if (entry === undefined) { entry = { r, s: false, e: false }; entries.set(r, entry); found.push(entry); }
            entry.s = entry.s || s;
            entry.e = entry.e || e;
          }
        }
        return found;
      },
      /** `prep`이 찾아 둔 끝점을 (h, offset)으로 옮긴다. */
      moveTo(found, h, offset) {
        if (found.length === 0) return;
        const node = wrap(h);
        for (const f of found) {
          const r = f.r;
          r.#place(f.s ? node : r.#sc, f.s ? offset : r.#so, f.e ? node : r.#ec, f.e ? offset : r.#eo);
        }
        charge(found.length);
      },
      /** h의 index번째 자식이 떼였다: h 안의 index 뒤를 가리키던 끝점이 하나 당겨진다. */
      shift(h, index) {
        charge(1 + each(h, (r) => {
          if (r.#sh === h && r.#so > index) r.#so -= 1;
          if (r.#eh === h && r.#eo > index) r.#eo -= 1;
        }));
      },
      /** 글자 노드의 [offset, offset+count)를 length 글자로 바꿨다. */
      data(h, offset, count, length) {
        charge(1 + each(h, (r) => {
          const fix = (o) => (o > offset && o <= offset + count ? offset : o > offset + count ? o + length - count : o);
          if (r.#sh === h) r.#so = fix(r.#so);
          if (r.#eh === h) r.#eo = fix(r.#eo);
        }));
      },
      /** node를 offset에서 쪼개 뒤쪽을 tail로 넣었다: offset 뒤의 끝점은 tail로 옮기고, node 바로 뒤를 가리키던 부모의 끝점은 하나 늘린다. */
      split(node, offset, tail) {
        const h = hOf(node);
        let n = each(h, (r) => {
          const toTail = (c, o) => (c === node && o > offset);
          const s = r.#sh === h && toTail(r.#sc, r.#so);
          const e = r.#eh === h && toTail(r.#ec, r.#eo);
          if (s || e) r.#place(s ? tail : r.#sc, s ? r.#so - offset : r.#so, e ? tail : r.#ec, e ? r.#eo - offset : r.#eo);
        });
        const parent = node.parentNode;
        if (parent !== null) {
          const ph = hOf(parent);
          if (byContainer.has(ph)) {
            const at = indexOf(node);
            n += each(ph, (r) => {
              if (r.#sh === ph && r.#so === at + 1) r.#so += 1;
              if (r.#eh === ph && r.#eo === at + 1) r.#eo += 1;
            });
          }
        }
        charge(1 + n);
      },
      /** normalize: from의 글자가 node 끝(length 뒤)에 합쳐진다: from 안의 끝점과 from 자리를 가리키던 부모의 끝점이 node 안으로 들어온다. */
      merge(node, from, length) {
        const fh = hOf(from);
        let n = each(fh, (r) => {
          const s = r.#sh === fh;
          const e = r.#eh === fh;
          r.#place(s ? node : r.#sc, s ? r.#so + length : r.#so, e ? node : r.#ec, e ? r.#eo + length : r.#eo);
        });
        const parent = from.parentNode;
        if (parent !== null) {
          const ph = hOf(parent);
          if (byContainer.has(ph)) {
            const at = indexOf(from);
            n += each(ph, (r) => {
              const s = r.#sh === ph && r.#so === at;
              const e = r.#eh === ph && r.#eo === at;
              if (s || e) r.#place(s ? node : r.#sc, s ? length : r.#so, e ? node : r.#ec, e ? length : r.#eo);
            });
          }
        }
        charge(1 + n);
      },
    };
  }
  get startContainer() { return this.#sc; }
  get startOffset() { return this.#so; }
  get endContainer() { return this.#ec; }
  get endOffset() { return this.#eo; }
  get collapsed() { return this.#sc === this.#ec && this.#so === this.#eo; }
  get commonAncestorContainer() {
    let c = this.#sc;
    while (c !== null && !c.contains(this.#ec)) c = c.parentNode;
    return c;
  }
  #check(node, offset, what) {
    if (!(node instanceof Node)) throw new TypeError(`Failed to execute '${what}' on 'Range': parameter 1 is not of type 'Node'.`);
    if (node.nodeType === 10) throw domError("InvalidNodeTypeError", `Failed to execute '${what}' on 'Range': The node provided is a doctype.`);
    if (offset > lengthOf(node)) throw domError("IndexSizeError", `Failed to execute '${what}' on 'Range': There is no child at offset ${offset}.`);
  }
  setStart(node, offset) {
    requireArgs(arguments.length, 2, "Range", "setStart");
    offset >>>= 0;
    this.#check(node, offset, "setStart");
    if (cmpPoint(node, offset, this.#ec, this.#eo) > 0) this.#place(node, offset, node, offset);
    else this.#place(node, offset, this.#ec, this.#eo);
  }
  setEnd(node, offset) {
    requireArgs(arguments.length, 2, "Range", "setEnd");
    offset >>>= 0;
    this.#check(node, offset, "setEnd");
    if (cmpPoint(node, offset, this.#sc, this.#so) < 0) this.#place(node, offset, node, offset);
    else this.#place(this.#sc, this.#so, node, offset);
  }
  setStartBefore(n) { this.setStart(n.parentNode, indexOf(n)); }
  setStartAfter(n) { this.setStart(n.parentNode, indexOf(n) + 1); }
  setEndBefore(n) { this.setEnd(n.parentNode, indexOf(n)); }
  setEndAfter(n) { this.setEnd(n.parentNode, indexOf(n) + 1); }
  selectNode(n) {
    if (n.parentNode === null) throw domError("InvalidNodeTypeError", "Failed to execute 'selectNode' on 'Range': the node has no parent.");
    const i = indexOf(n);
    this.#place(n.parentNode, i, n.parentNode, i + 1);
  }
  selectNodeContents(n) {
    this.#check(n, 0, "selectNodeContents");
    this.#place(n, 0, n, lengthOf(n));
  }
  collapse(toStart = false) {
    if (toStart) this.#place(this.#sc, this.#so, this.#sc, this.#so);
    else this.#place(this.#ec, this.#eo, this.#ec, this.#eo);
  }
  cloneRange() {
    const r = new Range();
    r.#place(this.#sc, this.#so, this.#ec, this.#eo);
    return r;
  }
  detach() {}
  compareBoundaryPoints(how, other) {
    const [a, ao, b, bo] = how === 0 ? [this.#sc, this.#so, other.#sc, other.#so] : how === 1 ? [this.#ec, this.#eo, other.#sc, other.#so]
      : how === 2 ? [this.#ec, this.#eo, other.#ec, other.#eo] : [this.#sc, this.#so, other.#ec, other.#eo];
    return cmpPoint(a, ao, b, bo);
  }
  isPointInRange(node, offset) { return cmpPoint(node, offset, this.#sc, this.#so) >= 0 && cmpPoint(node, offset, this.#ec, this.#eo) <= 0; }
  /** DOM Parsing "createContextualFragment": 시작 컨테이너(글자 노드면 그 부모)를 맥락으로 조각을 파싱한다. */
  createContextualFragment(html) {
    requireArgs(arguments.length, 1, "Range", "createContextualFragment");
    let ctx = this.#sc;
    if (ctx.nodeType === 3 || ctx.nodeType === 8) ctx = ctx.parentNode;
    if (ctx === null || ctx.nodeType !== 1 || ctx.localName === "html") ctx = mainDoc().createElement("body");
    const holder = ctx.cloneNode(false);
    holder.innerHTML = toDOMString(html);
    const frag = mainDoc().createDocumentFragment();
    while (holder.firstChild !== null) frag.appendChild(holder.firstChild);
    return frag;
  }
  #sameContainer(what) {
    if (this.#sc !== this.#ec) throw domError("NotSupportedError", `Failed to execute '${what}' on 'Range': a range across containers is not supported by this reader.`);
    return this.#sc;
  }
  deleteContents() {
    const c = this.#sameContainer("deleteContents");
    if (c instanceof CharacterData) c.deleteData(this.#so, this.#eo - this.#so);
    else for (const k of Array.from(c.childNodes).slice(this.#so, this.#eo)) c.removeChild(k);
    this.#eo = this.#so;
  }
  extractContents() {
    const frag = this.cloneContents();
    this.deleteContents();
    return frag;
  }
  cloneContents() {
    const c = this.#sameContainer("cloneContents");
    const frag = mainDoc().createDocumentFragment();
    if (c instanceof CharacterData) frag.appendChild(c.cloneNode(false)).data = c.data.slice(this.#so, this.#eo);
    else for (const k of Array.from(c.childNodes).slice(this.#so, this.#eo)) frag.appendChild(k.cloneNode(true));
    return frag;
  }
  /** DOM 5 `insertNode` 단계 1~17. 기준 노드 정하기 -> (글자면 쪼개기) -> 노드 자신이 기준이면 다음 형제로 -> 옛 부모에서 떼기 -> 새 끝 자리 재기 -> 넣기. */
  insertNode(node) {
    requireArgs(arguments.length, 1, "Range", "insertNode");
    if (!(node instanceof Node)) throw new TypeError("Failed to execute 'insertNode' on 'Range': parameter 1 is not of type 'Node'.");
    const c = this.#sc;
    if (c.nodeType === 7 || c.nodeType === 8 || (c.nodeType === 3 && c.parentNode === null) || node === c) {
      throw domError("HierarchyRequestError", "Failed to execute 'insertNode' on 'Range': the start of this range cannot contain the node.");
    }
    let reference = c.nodeType === 3 ? c : (c.childNodes[this.#so] ?? null);
    const parent = reference === null ? c : reference.parentNode;
    // 떼기 전에 알 수 있는 계층 오류는 먼저 던진다(표준은 검사를 맨 앞에 둔다): 노드가 부모의 조상이면 아무것도 바꾸지 않는다
    if (node.nodeType !== 11 && node.contains(parent)) throw domError("HierarchyRequestError", "Failed to execute 'insertNode' on 'Range': the new child contains the parent.");
    if (c.nodeType === 3) reference = c.splitText(this.#so);
    if (node === reference) reference = reference.nextSibling;
    // 옛 부모에서 떼는 일이 끝난 뒤의 자리를 새 끝 자리로 잡는다(그 전에 재면 같은 부모 안에서 옮길 때 한 칸씩 어긋나 범위를 넘는다)
    if (node.parentNode !== null) node.parentNode.removeChild(node);
    const newOffset = (reference !== null ? indexOf(reference) : lengthOf(parent)) + (node.nodeType === 11 ? node.childNodes.length : 1);
    parent.insertBefore(node, reference);
    if (this.collapsed) this.#place(this.#sc, this.#so, parent, newOffset);
  }
  surroundContents(parent) {
    const frag = this.extractContents();
    parent.appendChild(frag);
    this.insertNode(parent);
    this.selectNode(parent);
  }
  toString() {
    if (this.#sc === this.#ec) {
      if (this.#sc instanceof CharacterData) return this.#sc.data.slice(this.#so, this.#eo);
      return Array.from(this.#sc.childNodes).slice(this.#so, this.#eo).map((k) => k.textContent ?? "").join("");
    }
    return "";
  }
  getBoundingClientRect() { return new globalThis.DOMRect(0, 0, 0, 0); }
  getClientRects() { return []; }
}
for (const [k, v] of Object.entries({ START_TO_START: 0, START_TO_END: 1, END_TO_END: 2, END_TO_START: 3 })) {
  defProp(Range, k, { value: v, enumerable: true });
  defProp(Range.prototype, k, { value: v, enumerable: true });
}
iface(Range);
// DOM 4.2.3 "insert"·"remove"와 4.10 "replace data"·"split a Text node"·"normalize"가 정하는 끝점 보정
setRangeHook({
  active: () => liveRanges.size > 0,
  // 핸들(숫자)을 받는 규칙: 03_registry.js가 트리를 바꾸기 전에 `prep`으로 끝점을 찾아 두고, 바꾼 뒤에 `remove`·`moveTo`로 옮긴다.
  insert: rangeInternals.insert,
  prep: rangeInternals.prep,
  moveTo: rangeInternals.moveTo,
  /** DOM "remove"의 range 단계: 지워진 노드 안의 끝점(`found`)은 (parent, index)로, parent의 index 뒤쪽 끝점은 하나 당겨진다. */
  remove(found, parent, index) {
    rangeInternals.moveTo(found, parent, index);
    rangeInternals.shift(parent, index);
  },
  data(node, offset, count, length) { rangeInternals.data(hOf(node), offset, count, length); },
  split: rangeInternals.split,
  merge: rangeInternals.merge,
});
defProp(Document.prototype, "createRange", { value: function createRange() { return new Range(); }, writable: true, enumerable: true, configurable: true });

// ---- 애니메이션: 시간이 없으므로 만들어지자마자 끝난다

class Animation extends EventTarget {
  #state = "finished"; #finished = Promise.resolve(); #ready = Promise.resolve();
  constructor(token) {
    super();
    if (token !== INTERNAL) throw illegal();
    this.#finished = Promise.resolve(this);
    this.#ready = Promise.resolve(this);
    // finish 이벤트는 만들어진 다음 마이크로태스크에 한 번 간다
    queueMicrotask(() => { if (this.#state === "finished") fireTrusted(this, new Event("finish")); });
  }
  get playState() { return this.#state; }
  get pending() { return false; }
  get replaceState() { return "active"; }
  get finished() { return this.#finished; }
  get ready() { return this.#ready; }
  get currentTime() { return 0; }
  set currentTime(v) {}
  get startTime() { return null; }
  get playbackRate() { return 1; }
  set playbackRate(v) {}
  get effect() { return null; }
  get timeline() { return null; }
  get id() { return ""; }
  set id(v) {}
  play() { this.#state = "finished"; }
  pause() {}
  finish() { this.#state = "finished"; }
  cancel() { this.#state = "idle"; queueMicrotask(() => fireTrusted(this, new Event("cancel"))); }
  reverse() {}
  persist() {}
  commitStyles() {}
  updatePlaybackRate() {}
}
defineEventHandlers(Animation.prototype, ["finish", "cancel", "remove"]);
iface(Animation);
defProp(Element.prototype, "animate", {
  value: function animate(keyframes, options = undefined) {
    requireArgs(arguments.length, 1, "Element", "animate");
    return new Animation(INTERNAL);
  },
  writable: true, enumerable: true, configurable: true,
});
defProp(Element.prototype, "getAnimations", { value: function getAnimations() { return []; }, writable: true, enumerable: true, configurable: true });
defProp(Document.prototype, "getAnimations", { value: function getAnimations() { return []; }, writable: true, enumerable: true, configurable: true });

// ---- 메시지: MessageEvent, MessageChannel, BroadcastChannel

class MessageEvent extends Event {
  #data; #origin; #lastEventId; #source; #ports;
  constructor(type, init = undefined) {
    super(type, init);
    this.#data = init?.data ?? null;
    this.#origin = init?.origin === undefined ? "" : toDOMString(init.origin);
    this.#lastEventId = init?.lastEventId === undefined ? "" : toDOMString(init.lastEventId);
    this.#source = init?.source ?? null;
    this.#ports = Object.freeze(Array.from(init?.ports ?? []));
  }
  get data() { return this.#data; }
  get origin() { return this.#origin; }
  get lastEventId() { return this.#lastEventId; }
  get source() { return this.#source; }
  get ports() { return this.#ports; }
}
iface(MessageEvent);

const cloneMessage = (m) => globalThis.structuredClone(m);

class MessagePort extends EventTarget {
  #peer = null; #started = false; #closed = false; #queue = []; #scheduled = 0;
  constructor(token) {
    super();
    if (token !== INTERNAL) throw illegal();
  }
  static pair() {
    const a = new MessagePort(INTERNAL), b = new MessagePort(INTERNAL);
    a.#peer = b; b.#peer = a;
    return [a, b];
  }
  postMessage(message, transfer = undefined) {
    requireArgs(arguments.length, 1, "MessagePort", "postMessage");
    const peer = this.#peer;
    const data = cloneMessage(message);
    if (this.#closed || peer === null || peer.#closed) return;
    peer.#queue.push(data);
    peer.#schedule();
  }
  start() { this.#started = true; this.#schedule(); }
  close() { this.#closed = true; this.#queue.length = 0; if (this.#peer !== null) this.#peer.#peer = null; this.#peer = null; }
  /** onmessage 대입은 start()를 겸한다(HTML 9.4.? "message port"의 이벤트 핸들러 활성화). */
  get onmessage() { return this.#onmessage; }
  set onmessage(f) { this.#onmessage = isCallable(f) ? f : null; if (this.#onmessage) this.start(); }
  #onmessage = null;
  /**
   * 메시지마다 task 하나(HTML 9.4.3 "port message queue": 포트가 켜져 있으면 task 하나가 큐의 맨 앞 메시지 하나를 전한다).
   * 한 task에 몰아 주면 task 수 한도 밖에서 일이 돌고 메시지 사이에 microtask checkpoint가 빠진다. 큐에 있는 만큼 미리 게시해
   * (연쇄로 게시하면 중첩 수준 때문에 지연이 붙는다) 아직 게시하지 않은 메시지가 없게 한다.
   */
  #schedule() {
    if (!this.#started) return;
    while (this.#scheduled < this.#queue.length) {
      this.#scheduled++;
      later(() => {
        this.#scheduled--;
        if (this.#closed || this.#queue.length === 0) return;
        const data = this.#queue.shift();
        const ev = new MessageEvent("message", { data });
        fireTrusted(this, ev);
        if (this.#onmessage) { try { this.#onmessage.call(this, ev); } catch (e) { globalThis.reportError(e); } }
      });
    }
  }
}
defineEventHandlers(MessagePort.prototype, ["messageerror"]);
iface(MessagePort);

class MessageChannel {
  #p1; #p2;
  constructor() { [this.#p1, this.#p2] = MessagePort.pair(); }
  get port1() { return this.#p1; }
  get port2() { return this.#p2; }
}
iface(MessageChannel);

const channels = new Map(); // 이름 -> BroadcastChannel 집합
class BroadcastChannel extends EventTarget {
  #name; #closed = false; #onmessage = null;
  constructor(name) {
    super();
    requireArgs(arguments.length, 1, "BroadcastChannel", "constructor");
    this.#name = toDOMString(name);
    if (!channels.has(this.#name)) channels.set(this.#name, new Set());
    channels.get(this.#name).add(this);
  }
  get name() { return this.#name; }
  get onmessage() { return this.#onmessage; }
  set onmessage(f) { this.#onmessage = isCallable(f) ? f : null; }
  postMessage(message) {
    requireArgs(arguments.length, 1, "BroadcastChannel", "postMessage");
    if (this.#closed) throw domError("InvalidStateError", "Failed to execute 'postMessage' on 'BroadcastChannel': Channel is closed");
    for (const other of channels.get(this.#name) ?? []) {
      if (other === this || other.#closed) continue;
      const data = cloneMessage(message);
      later(() => {
        if (other.#closed) return;
        const ev = new MessageEvent("message", { data, origin: globalThis.location?.origin ?? "" });
        fireTrusted(other, ev);
        if (other.#onmessage) { try { other.#onmessage.call(other, ev); } catch (e) { globalThis.reportError(e); } }
      });
    }
  }
  close() { this.#closed = true; channels.get(this.#name)?.delete(this); }
}
iface(BroadcastChannel);

/** `window.postMessage`: 같은 창으로 보내는 메시지를 다음 태스크에 `message` 이벤트로 전한다. */
function windowPostMessage(win, message, targetOrigin) {
  const origin = globalThis.location?.origin ?? "";
  if (typeof targetOrigin === "string" && targetOrigin !== "*" && targetOrigin !== "/" && targetOrigin !== origin) return;
  const data = cloneMessage(message);
  later(() => fireTrusted(win, new MessageEvent("message", { data, origin, source: win })));
}

// ---- blob URL

const blobUrls = new Map();
function createObjectURL(obj) {
  requireArgs(arguments.length, 1, "URL", "createObjectURL");
  if (!Blob.isBlob(obj)) throw new TypeError("Failed to execute 'createObjectURL' on 'URL': Overload resolution failed.");
  const url = `blob:${globalThis.location?.origin ?? "null"}/${globalThis.crypto.randomUUID()}`;
  blobUrls.set(url, obj);
  return url;
}
function revokeObjectURL(url) {
  requireArgs(arguments.length, 1, "URL", "revokeObjectURL");
  blobUrls.delete(toDOMString(url));
}

export { DOMParser, DOMImplementation, XMLSerializer, Range, Animation, MessageEvent, MessagePort, MessageChannel, BroadcastChannel, windowPostMessage, createObjectURL, revokeObjectURL, blobUrls };
void isObject;
