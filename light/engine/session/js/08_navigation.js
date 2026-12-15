// URL·URLSearchParams·Location·History·task 게시.
// 근거: WHATWG URL(URL API, application/x-www-form-urlencoded 파서·직렬화), WHATWG HTML 7.4(Location),
// 7.5(History: pushState·replaceState·go, "URL and history update steps"), 7.4.2.3(조각 이동의 popstate·hashchange).
// 주소 파싱은 Rust의 `url` 크레이트(WHATWG 호환)가 한다. 이 파일은 객체 모양과 이력 상태만 맡는다.
// 문서를 떠나는 이동은 Rust에 요청만 남기고(`op_tl_nav`) 실제 새 문서 요청은 로더(4단계)가 한다.
import {
  op_tl_url_parse, op_tl_url_set, op_tl_doc_url, op_tl_history_url, op_tl_set_url, op_tl_nav, op_tl_task_post,
  op_tl_hist_init, op_tl_hist_push, op_tl_hist_replace, op_tl_hist_go, op_tl_nav_traverse,
} from "ext:core/ops";
import { core } from "ext:core/mod.js";
import {
  domError, illegal, toDOMString, toUSVString, requireArgs, isObject, isCallable, iface, constants, INTERNAL, defProp, SymbolIterator,
} from "ext:tl/00_idl.js";
import { PopStateEvent, HashChangeEvent, EventTarget, defineEventHandlers, registerTarget, fireTrusted, reportError } from "ext:tl/01_events.js";
import { documentBaseURL } from "ext:tl/04_nodes.js";

// ---- task 게시: 이벤트 루프의 "posted" task로 실행한다(HTML 8.1.7.1 task source)

const taskTable = new Map();
let nextTask = 1;
function postTask(fn) {
  const id = nextTask++;
  taskTable.set(id, fn);
  op_tl_task_post(id);
}
function runTask(id) {
  const fn = taskTable.get(id);
  taskTable.delete(id);
  if (fn === undefined) return;
  try { fn(); } catch (e) { reportError(e); }
}

// ---- application/x-www-form-urlencoded

function formEncode(s) {
  const bytes = core.encode(s);
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i];
    if ((b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5a) || (b >= 0x61 && b <= 0x7a) || b === 0x2a || b === 0x2d || b === 0x2e || b === 0x5f) out += String.fromCharCode(b);
    else if (b === 0x20) out += "+";
    else out += "%" + (b < 16 ? "0" : "") + b.toString(16).toUpperCase();
  }
  return out;
}

function formDecode(s) {
  s = s.replace(/\+/g, " ");
  const bytes = [];
  const enc = core.encode(s);
  for (let i = 0; i < enc.length; i++) {
    const c = enc[i];
    if (c === 0x25 && i + 2 < enc.length && isHex(enc[i + 1]) && isHex(enc[i + 2])) {
      bytes.push(parseInt(String.fromCharCode(enc[i + 1], enc[i + 2]), 16));
      i += 2;
    } else {
      bytes.push(c);
    }
  }
  return core.decode(new Uint8Array(bytes));
}
const isHex = (c) => (c >= 0x30 && c <= 0x39) || (c >= 0x41 && c <= 0x46) || (c >= 0x61 && c <= 0x66);

function parseForm(input) {
  const out = [];
  for (const seq of input.split("&")) {
    if (seq === "") continue;
    const i = seq.indexOf("=");
    out.push(i < 0 ? [formDecode(seq), ""] : [formDecode(seq.slice(0, i)), formDecode(seq.slice(i + 1))]);
  }
  return out;
}

let replaceList;
class URLSearchParams {
  #list = [];
  #update = null; // URL이 붙인 갱신 함수
  constructor(init = undefined, token = undefined, update = undefined) {
    if (token === INTERNAL) {
      this.#list = parseForm(init);
      this.#update = update;
      return;
    }
    if (init === undefined) return;
    if (isObject(init)) {
      if (init instanceof URLSearchParams) { this.#list = init.#list.map((p) => [p[0], p[1]]); return; }
      if (typeof init[SymbolIterator] === "function") {
        for (const pair of init) {
          const p = Array.from(pair);
          if (p.length !== 2) throw new TypeError("Failed to construct 'URLSearchParams': Sequence initializer must only contain pair elements");
          this.#list.push([toUSVString(p[0]), toUSVString(p[1])]);
        }
      } else {
        for (const k of Reflect.ownKeys(init)) {
          if (typeof k === "string" && Object.getOwnPropertyDescriptor(init, k)?.enumerable) this.#list.push([toUSVString(k), toUSVString(init[k])]);
        }
      }
      return;
    }
    let s = toUSVString(init);
    if (s.startsWith("?")) s = s.slice(1);
    this.#list = parseForm(s);
  }
  static #b(o) {
    if (!(#list in o)) throw illegal();
    return o;
  }
  #changed() {
    if (this.#update !== null) this.#update(this.toString());
  }
  get size() { return URLSearchParams.#b(this).#list.length; }
  append(name, value) {
    URLSearchParams.#b(this);
    requireArgs(arguments.length, 2, "URLSearchParams", "append");
    this.#list.push([toUSVString(name), toUSVString(value)]);
    this.#changed();
  }
  delete(name, value = undefined) {
    URLSearchParams.#b(this);
    requireArgs(arguments.length, 1, "URLSearchParams", "delete");
    name = toUSVString(name);
    const v = value === undefined ? undefined : toUSVString(value);
    this.#list = this.#list.filter((p) => !(p[0] === name && (v === undefined || p[1] === v)));
    this.#changed();
  }
  get(name) {
    URLSearchParams.#b(this);
    requireArgs(arguments.length, 1, "URLSearchParams", "get");
    name = toUSVString(name);
    return this.#list.find((p) => p[0] === name)?.[1] ?? null;
  }
  getAll(name) {
    URLSearchParams.#b(this);
    requireArgs(arguments.length, 1, "URLSearchParams", "getAll");
    name = toUSVString(name);
    return this.#list.filter((p) => p[0] === name).map((p) => p[1]);
  }
  has(name, value = undefined) {
    URLSearchParams.#b(this);
    requireArgs(arguments.length, 1, "URLSearchParams", "has");
    name = toUSVString(name);
    const v = value === undefined ? undefined : toUSVString(value);
    return this.#list.some((p) => p[0] === name && (v === undefined || p[1] === v));
  }
  set(name, value) {
    URLSearchParams.#b(this);
    requireArgs(arguments.length, 2, "URLSearchParams", "set");
    name = toUSVString(name); value = toUSVString(value);
    const i = this.#list.findIndex((p) => p[0] === name);
    if (i < 0) {
      this.#list.push([name, value]);
    } else {
      this.#list[i][1] = value;
      this.#list = this.#list.filter((p, j) => j <= i || p[0] !== name);
    }
    this.#changed();
  }
  sort() {
    URLSearchParams.#b(this);
    // 이름을 UTF-16 코드 유닛 순으로 안정 정렬한다
    this.#list = this.#list.map((p, i) => [p, i]).sort((a, b) => (a[0][0] < b[0][0] ? -1 : a[0][0] > b[0][0] ? 1 : a[1] - b[1])).map((x) => x[0]);
    this.#changed();
  }
  forEach(cb, thisArg = undefined) {
    URLSearchParams.#b(this);
    requireArgs(arguments.length, 1, "URLSearchParams", "forEach");
    if (!isCallable(cb)) throw new TypeError("Failed to execute 'forEach' on 'URLSearchParams': parameter 1 is not of type 'Function'.");
    for (let i = 0; i < this.#list.length; i++) cb.call(thisArg, this.#list[i][1], this.#list[i][0], this);
  }
  keys() { return URLSearchParams.#b(this).#list.map((p) => p[0])[SymbolIterator](); }
  values() { return URLSearchParams.#b(this).#list.map((p) => p[1])[SymbolIterator](); }
  entries() { return URLSearchParams.#b(this).#list.map((p) => [p[0], p[1]])[SymbolIterator](); }
  toString() { return URLSearchParams.#b(this).#list.map((p) => formEncode(p[0]) + "=" + formEncode(p[1])).join("&"); }
  static {
    replaceList = (o, search) => { o.#list = parseForm(search.startsWith("?") ? search.slice(1) : search); };
  }
}
defProp(URLSearchParams.prototype, SymbolIterator, { value: URLSearchParams.prototype.entries, writable: true, configurable: true });
iface(URLSearchParams);

// ---- URL

class URL {
  #p;
  #sp = null;
  constructor(url, base = undefined) {
    requireArgs(arguments.length, 1, "URL", "constructor");
    const parts = op_tl_url_parse(toUSVString(url), base === undefined ? null : toUSVString(base));
    if (!parts) throw new TypeError(`Failed to construct 'URL': Invalid URL`);
    this.#p = parts;
  }
  static #b(o) {
    if (!(#p in o)) throw illegal();
    return o;
  }
  static canParse(url, base = undefined) {
    requireArgs(arguments.length, 1, "URL", "canParse");
    return op_tl_url_parse(toUSVString(url), base === undefined ? null : toUSVString(base)) !== null;
  }
  static parse(url, base = undefined) {
    requireArgs(arguments.length, 1, "URL", "parse");
    return URL.canParse(url, base) ? new URL(url, base) : null;
  }
  #set(part, value) {
    const href = op_tl_url_set(this.#p.href, part, toUSVString(value));
    const parts = op_tl_url_parse(href, null);
    if (parts) {
      this.#p = parts;
      if (part === "search" && this.#sp !== null) replaceList(this.#sp, parts.search);
    }
  }
  get href() { return URL.#b(this).#p.href; }
  set href(v) {
    const parts = op_tl_url_parse(toUSVString(v), null);
    if (!parts) throw new TypeError("Failed to set the 'href' property on 'URL': Invalid URL");
    URL.#b(this).#p = parts;
    if (this.#sp !== null) replaceList(this.#sp, parts.search);
  }
  get origin() { return URL.#b(this).#p.origin; }
  get protocol() { return URL.#b(this).#p.protocol; }
  set protocol(v) { URL.#b(this).#set("protocol", v); }
  get username() { return URL.#b(this).#p.username; }
  set username(v) { URL.#b(this).#set("username", v); }
  get password() { return URL.#b(this).#p.password; }
  set password(v) { URL.#b(this).#set("password", v); }
  get host() { return URL.#b(this).#p.host; }
  set host(v) { URL.#b(this).#set("host", v); }
  get hostname() { return URL.#b(this).#p.hostname; }
  set hostname(v) { URL.#b(this).#set("hostname", v); }
  get port() { return URL.#b(this).#p.port; }
  set port(v) { URL.#b(this).#set("port", v); }
  get pathname() { return URL.#b(this).#p.pathname; }
  set pathname(v) { URL.#b(this).#set("pathname", v); }
  get search() { return URL.#b(this).#p.search; }
  set search(v) { URL.#b(this).#set("search", v); }
  get hash() { return URL.#b(this).#p.hash; }
  set hash(v) { URL.#b(this).#set("hash", v); }
  get searchParams() {
    URL.#b(this);
    return (this.#sp ??= new URLSearchParams(this.#p.search.slice(1), INTERNAL, (q) => this.#set("search", q === "" ? "" : "?" + q)));
  }
  toString() { return URL.#b(this).#p.href; }
  toJSON() { return URL.#b(this).#p.href; }
}
iface(URL);

// ---- 문서 주소와 이력

const withoutFragment = (u) => { const i = u.indexOf("#"); return i < 0 ? u : u.slice(0, i); };
const fragmentOf = (u) => { const i = u.indexOf("#"); return i < 0 ? null : u.slice(i + 1); };
const parts = () => op_tl_url_parse(op_tl_doc_url(), null);

function cloneState(v) {
  try {
    return core.structuredClone(v);
  } catch (e) {
    throw domError("DataCloneError", `Failed to execute 'pushState' on 'History': ${e && e.message ? e.message : "The object could not be cloned."}`);
  }
}

// 세션 기록(HTML "session history")은 문서 이동 사이에서 이어지므로 원본은 Rust의 읽기 수명 저장소에 있고, 여기 `entries`는 이 문서가 시작될 때의 거울이다.
// 바뀔 때마다 `op_tl_hist_*`로 알린다. 항목의 `same`은 이 문서가 연 항목인가: 같은 문서의 항목끼리는 문서를 바꾸지 않고 오가고(popstate),
// 다른 문서의 항목에 닿으면 그 문서를 다시 불러온다(`op_tl_nav_traverse`).
const EMPTY_BYTES = new Uint8Array(0);
// Navigation API(HTML 7.7)의 항목 `key`(자리 식별)와 `id`(항목 식별). 이 문서 안에서만 유일하면 된다.
let keySeq = 0;
function newKey() { return `tl-${(++keySeq).toString(36)}`; }
// 이 모듈은 시작 스냅샷에 들어간다(DESIGN 3.5): 문서에 닿는 일은 모듈을 평가할 때가 아니라 세션이 `initHistory()`를 부를 때 한다.
const entries = [];
let index = 0;
/** 세션 시작 때 한 번 부른다: Rust 쪽 기록을 이 문서의 거울로 옮긴다. */
function initHistory() {
  const initial = op_tl_hist_init();
  entries.length = 0;
  for (const e of initial.entries) {
    let state = null;
    if (e.has_state) {
      try { state = core.deserialize(e.state); } catch (_) { state = null; }
    }
    entries.push({ url: e.url, state, same: e.same, sameOrigin: e.same_origin, key: newKey(), id: newKey() });
  }
  index = initial.index;
}
/**
 * Navigation API(HTML 7.7)가 보이는 항목의 범위 [lo, hi]: 현재 항목에 이어진, 현재 문서와 같은 origin의 항목만이다
 * ("get the session history entries for the navigation API": same origin이고 현재 항목에 contiguous). 다른 origin의 주소는 드러나지 않는다.
 */
function visibleRange() {
  let lo = index, hi = index;
  while (lo > 0 && entries[lo - 1].sameOrigin) lo--;
  while (hi < entries.length - 1 && entries[hi + 1].sameOrigin) hi++;
  return [lo, hi];
}
const entryUrl = (i) => entries[i].url;
/** 상태를 문서 사이에서 이어지도록 직렬화한다(없으면 null). */
const stateBytes = (v) => (v === null ? null : core.serialize(v));
function recordPush(url, state) {
  entries.length = index + 1;
  entries.push({ url, state, same: true, sameOrigin: true, key: newKey(), id: newKey() });
  index = entries.length - 1;
  const b = stateBytes(state);
  op_tl_hist_push(url, b !== null, b ?? EMPTY_BYTES);
}
function recordReplace(url, state) {
  // 바꿔도 자리(key)는 그대로고 항목(id)만 새로 난다
  entries[index] = { url, state, same: true, sameOrigin: true, key: entries[index].key, id: newKey() };
  const b = stateBytes(state);
  op_tl_hist_replace(url, b !== null, b ?? EMPTY_BYTES);
}
let scrollRestoration = "auto";

/** 같은 문서 안 이동의 URL 갱신과 이벤트(조각 이동·이력 이동 공통). */
function traverseTo(newIndex, oldUrl) {
  index = newIndex;
  op_tl_hist_go(newIndex);
  const url = entryUrl(index);
  op_tl_set_url(url);
  const win = globalThis;
  fireTrusted(win, new PopStateEvent("popstate", { state: entries[index].state }));
  if (withoutFragment(oldUrl) === withoutFragment(url) && fragmentOf(oldUrl) !== fragmentOf(url)) {
    fireTrusted(win, new HashChangeEvent("hashchange", { oldURL: oldUrl, newURL: url }));
  }
}

/** 문서 이동 요청. 조각만 다른 주소는 문서 안 이동이다(HTML "navigate to a fragment"). */
function navigate(url, replace) {
  const cur = op_tl_doc_url();
  if (fragmentOf(url) !== null && withoutFragment(url) === withoutFragment(cur)) {
    if (url === cur && !replace) { /* 같은 주소로 이동해도 새 항목은 만든다 */ }
    const old = cur;
    if (replace) {
      // 현재 항목을 바꾼다(항목 수는 그대로). 조각 이동이므로 이벤트는 새 항목을 만드는 경우와 같다
      recordReplace(url, null);
    } else {
      recordPush(url, null);
    }
    op_tl_set_url(url);
    // 이벤트는 task로 보낸다(스크립트 실행 중에 리스너가 끼어들지 않는다)
    postTask(() => {
      fireTrusted(globalThis, new PopStateEvent("popstate", { state: null }));
      if (fragmentOf(old) !== fragmentOf(url)) fireTrusted(globalThis, new HashChangeEvent("hashchange", { oldURL: old, newURL: url }));
    });
    return;
  }
  op_tl_nav(url, replace, false);
}

function resolveForNavigation(v) {
  const p = op_tl_url_parse(toUSVString(v), documentBaseURL());
  if (!p) throw domError("SyntaxError", `Failed to set the 'href' property on 'Location': '${v}' is not a valid URL.`);
  return p.href;
}

class Location {
  constructor() { throw new TypeError("Illegal constructor"); }
  get href() { return op_tl_doc_url(); }
  set href(v) { navigate(resolveForNavigation(v), false); }
  get origin() { return parts().origin; }
  get protocol() { return parts().protocol; }
  set protocol(v) { navigate(op_tl_url_set(op_tl_doc_url(), "protocol", toUSVString(v)), false); }
  get host() { return parts().host; }
  set host(v) { navigate(op_tl_url_set(op_tl_doc_url(), "host", toUSVString(v)), false); }
  get hostname() { return parts().hostname; }
  set hostname(v) { navigate(op_tl_url_set(op_tl_doc_url(), "hostname", toUSVString(v)), false); }
  get port() { return parts().port; }
  set port(v) { navigate(op_tl_url_set(op_tl_doc_url(), "port", toUSVString(v)), false); }
  get pathname() { return parts().pathname; }
  set pathname(v) { navigate(op_tl_url_set(op_tl_doc_url(), "pathname", toUSVString(v)), false); }
  get search() { return parts().search; }
  set search(v) { navigate(op_tl_url_set(op_tl_doc_url(), "search", toUSVString(v)), false); }
  get hash() { return parts().hash; }
  set hash(v) {
    const cur = op_tl_doc_url();
    const next = op_tl_url_set(cur, "hash", toUSVString(v));
    if (next !== cur) navigate(next, false);
  }
  assign(url) {
    requireArgs(arguments.length, 1, "Location", "assign");
    navigate(resolveForNavigation(url), false);
  }
  replace(url) {
    requireArgs(arguments.length, 1, "Location", "replace");
    navigate(resolveForNavigation(url), true);
  }
  reload() { op_tl_nav(op_tl_doc_url(), true, true); }
  toString() { return op_tl_doc_url(); }
}
iface(Location);

class History {
  constructor() { throw new TypeError("Illegal constructor"); }
  get length() { return entries.length; }
  get state() { return entries[index].state; }
  get scrollRestoration() { return scrollRestoration; }
  set scrollRestoration(v) {
    v = toDOMString(v);
    if (v === "auto" || v === "manual") scrollRestoration = v;
  }
  pushState(data, unused, url = undefined) { stateChange(data, url, false, "pushState"); }
  replaceState(data, unused, url = undefined) { stateChange(data, url, true, "replaceState"); }
  go(delta = 0) {
    delta = Number(delta);
    if (!Number.isFinite(delta)) delta = 0;
    delta = Math.trunc(delta);
    if (delta === 0) { op_tl_nav(op_tl_doc_url(), true, true); return; }
    const target = index + delta;
    if (target < 0 || target >= entries.length) return;
    const old = op_tl_doc_url();
    // 다른 문서가 연 항목이면 이 문서를 떠나 그 문서를 다시 불러온다(읽기 하나 안에서 같은 기록을 이어 간다)
    if (entries[target].same) postTask(() => traverseTo(target, old));
    else postTask(() => op_tl_nav_traverse(target));
  }
  back() { this.go(-1); }
  forward() { this.go(1); }
}
iface(History);

function stateChange(data, url, replace, method) {
  const cloned = cloneState(data);
  let resolved = null;
  if (url !== undefined && url !== null) {
    resolved = op_tl_history_url(toUSVString(url));
    if (resolved === null) throw domError("SecurityError", `Failed to execute '${method}' on 'History': A history state object with URL '${url}' cannot be created in a document with origin '${parts().origin}'.`);
  }
  const target = resolved ?? entryUrl(index);
  if (replace) recordReplace(target, cloned);
  else recordPush(target, cloned);
  op_tl_set_url(target);
}

// ---- Navigation API (HTML 7.7): window.navigation
// 이 엔진은 스냅샷을 만드는 엔진이라 이동을 가로채지 않는다. 그래서 `navigate`·`currententrychange` 같은 이벤트는 보내지 않고,
// 항목 목록(entries·currentEntry·index·key·id)과 이동 메서드만 둔다. 이 객체가 있어야 사이트가 이 API를 흉내 내는
// 폴리필(예: reddit의 @virtualstate/navigation)을 켜지 않는다. 폴리필이 켜지면 replaceState마다 페이지 전체를 다시 받아 그린다.

const entryWrappers = new WeakMap();
class NavigationHistoryEntry extends EventTarget {
  #entry;
  constructor(token, entry) {
    super();
    if (token !== INTERNAL) throw illegal();
    this.#entry = entry;
  }
  get key() { return this.#entry.key; }
  get id() { return this.#entry.id; }
  get url() { return this.#entry.url; }
  get index() {
    const at = entries.indexOf(this.#entry);
    const [lo, hi] = visibleRange();
    return at >= lo && at <= hi ? at - lo : -1;
  }
  get sameDocument() { return this.#entry.same; }
  getState() {
    const s = this.#entry.navState;
    return s === undefined ? undefined : cloneState(s);
  }
  /** Navigation이 현재 항목의 상태를 바꿀 때 쓴다. */
  static setState(w, v) { w.#entry.navState = cloneState(v); }
}
defineEventHandlers(NavigationHistoryEntry.prototype, ["dispose"]);
iface(NavigationHistoryEntry);

function wrapEntry(entry) {
  let w = entryWrappers.get(entry);
  if (w === undefined) {
    w = new NavigationHistoryEntry(INTERNAL, entry);
    registerTarget(w);
    entryWrappers.set(entry, w);
  }
  return w;
}

const navResult = (committed, finished) => {
  // 아무도 받지 않아도 미처리 거부로 보고되지 않게 한다(HTML: 반환값을 쓰지 않는 호출은 흔하다)
  committed.catch(() => {});
  finished.catch(() => {});
  return { committed, finished };
};
const navRejected = (name, message) => {
  const e = domError(name, message);
  return navResult(Promise.reject(e), Promise.reject(e));
};
/** 문서를 떠나는 이동: 이 문서에서는 끝나지 않는다(HTML: 문서가 사라지면 약속은 그대로 남는다). */
const navLeaves = () => navResult(new Promise(() => {}), new Promise(() => {}));

class Navigation extends EventTarget {
  constructor(token) {
    super();
    if (token !== INTERNAL) throw illegal();
  }
  get currentEntry() { return wrapEntry(entries[index]); }
  get transition() { return null; }
  get activation() { return null; }
  get canGoBack() { return index > visibleRange()[0]; }
  get canGoForward() { return index < visibleRange()[1]; }
  entries() {
    const [lo, hi] = visibleRange();
    return entries.slice(lo, hi + 1).map(wrapEntry);
  }
  updateCurrentEntry(options) {
    requireArgs(arguments.length, 1, "Navigation", "updateCurrentEntry");
    NavigationHistoryEntry.setState(wrapEntry(entries[index]), options?.state);
  }
  navigate(url, options = undefined) {
    requireArgs(arguments.length, 1, "Navigation", "navigate");
    const target = resolveForNavigation(url);
    const replace = options?.history === "replace";
    const cur = op_tl_doc_url();
    const sameDoc = fragmentOf(target) !== null && withoutFragment(target) === withoutFragment(cur);
    navigate(target, replace);
    if (!sameDoc) return navLeaves();
    if (options && options.state !== undefined) NavigationHistoryEntry.setState(wrapEntry(entries[index]), options.state);
    const e = wrapEntry(entries[index]);
    return navResult(Promise.resolve(e), Promise.resolve(e));
  }
  reload() {
    op_tl_nav(op_tl_doc_url(), true, true);
    return navLeaves();
  }
  traverseTo(key) {
    requireArgs(arguments.length, 1, "Navigation", "traverseTo");
    key = toDOMString(key);
    const [lo, hi] = visibleRange();
    let at = entries.findIndex((e) => e.key === key);
    if (at < lo || at > hi) at = -1;
    if (at < 0) return navRejected("InvalidStateError", "Invalid key");
    if (at === index) {
      const e = wrapEntry(entries[index]);
      return navResult(Promise.resolve(e), Promise.resolve(e));
    }
    const doc = entries[at].same;
    History.prototype.go.call(history, at - index);
    if (!doc) return navLeaves();
    const e = wrapEntry(entries[at]);
    return navResult(Promise.resolve(e), Promise.resolve(e));
  }
  back() {
    if (index <= visibleRange()[0]) return navRejected("InvalidStateError", "Cannot go back");
    return this.traverseTo(entries[index - 1].key);
  }
  forward() {
    if (index >= visibleRange()[1]) return navRejected("InvalidStateError", "Cannot go forward");
    return this.traverseTo(entries[index + 1].key);
  }
}
defineEventHandlers(Navigation.prototype, ["navigate", "navigatesuccess", "navigateerror", "currententrychange"]);
iface(Navigation);

const location = Object.create(Location.prototype);
const history = Object.create(History.prototype);
const navigation = new Navigation(INTERNAL);
registerTarget(navigation);

export { URL, URLSearchParams, Location, History, Navigation, NavigationHistoryEntry, location, history, navigation, postTask, runTask, navigate, initHistory };
