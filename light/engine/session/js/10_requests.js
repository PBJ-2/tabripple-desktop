// Headers·Request·Response·fetch. 근거: WHATWG Fetch 2.2(헤더 이름·값 규칙, header list·guard, forbidden request-header, CORS-safelisted),
// 5(Headers), 6.2~6.4(Body 믹스인·Request·Response), 5.5(fetch() 메서드), WHATWG DOM 3(AbortSignal 연동).
// 요청의 실제 수행(리다이렉트·CORS·credentials·preflight)은 Rust(`fetchcore`)가 한다. 이 파일은 공개 객체의 JS 의미와 입력 검사만 맡는다.
// 본문으로 string·URLSearchParams·FormData(문자열 값)·Blob·ArrayBuffer·typed array를 받는다.
// `response.body`·`request.body`는 본문 전체를 한 덩어리로 내는 ReadableStream이다(응답은 다 받은 뒤에 넘어오므로 도착하는 대로 나누지는 않는다).
// 지원하지 않는 것(성공 스텁을 만들지 않는다): ReadableStream을 본문으로 넘기기, `Response.formData()`, keepalive, 캐시 모드.
import { op_tl_fetch, op_tl_fetch_new, op_tl_fetch_cancel, op_tl_url_parse, op_tl_console } from "ext:core/ops";
import { core } from "ext:core/mod.js";
import {
  domError, illegal, toDOMString, toUSVString, requireArgs, isCallable, isObject, iface, INTERNAL, defProp, SymbolIterator,
} from "ext:tl/00_idl.js";
import { AbortController, AbortSignal } from "ext:tl/01_events.js";
import { resolveURL } from "ext:tl/04_nodes.js";
import { URLSearchParams } from "ext:tl/08_navigation.js";
import { FormData } from "ext:tl/15_forms.js";
import { Blob } from "ext:tl/17_blob.js";
import { streamOfBytes, streamDisturbed, streamLocked, streamTake } from "ext:tl/20_streams.js";

const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const EMPTY = new Uint8Array(0);

// ---- 헤더 분류 (Fetch 2.2)

// Fetch 2.2 "forbidden request-header name"의 표(정규 목록)를 공백으로 이은 한 줄로 둔다.
const FORBIDDEN = new Set((
  "accept-charset accept-encoding access-control-request-headers access-control-request-method connection content-length " +
  "cookie cookie2 date dnt expect host keep-alive origin referer set-cookie te trailer transfer-encoding upgrade via"
).split(" "));
function isForbiddenRequestHeader(name, value) {
  const n = name.toLowerCase();
  if (FORBIDDEN.has(n) || n.startsWith("proxy-") || n.startsWith("sec-")) return true;
  // X-HTTP-Method-Override 계열이 금지된 메서드를 가리키면 금지다
  if (n === "x-http-method-override" || n === "x-http-method" || n === "x-method-override") {
    for (const m of String(value).split(",")) if (/^(connect|trace|track)$/i.test(m.trim())) return true;
  }
  return false;
}
function isForbiddenResponseHeader(name) {
  const n = name.toLowerCase();
  return n === "set-cookie" || n === "set-cookie2";
}
function isSafelistedRequestHeader(name, value) {
  if (value.length > 128) return false;
  const n = name.toLowerCase();
  const unsafe = /[\u0000-\u0008\u000a-\u001f"():<>?@[\\\]{}\u007f]/;
  switch (n) {
    case "accept": return !/[\u0000-\u0008\u000a-\u001f"():<>?@[\\\]{}\u007f]/.test(value);
    case "accept-language": case "content-language": return /^[0-9A-Za-z *,\-.;=]*$/.test(value);
    case "content-type": {
      if (unsafe.test(value)) return false;
      const essence = value.split(";")[0].trim().toLowerCase();
      return essence === "application/x-www-form-urlencoded" || essence === "multipart/form-data" || essence === "text/plain";
    }
    case "range": return /^bytes=\d+-\d*$/.test(value);
    default: return false;
  }
}

// no-CORS-safelisted request-header(Fetch 2.2): 이름이 네 가지 중 하나이고 CORS-safelisted이기도 하다(`range`는 빠진다)
function isNoCorsSafelistedRequestHeader(name, value) {
  const n = name.toLowerCase();
  return (n === "accept" || n === "accept-language" || n === "content-language" || n === "content-type") && isSafelistedRequestHeader(name, value);
}

const trimHttp =(v) => v.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, "");
function normalizeValue(v) {
  const s = trimHttp(toDOMString(v));
  if (/[\u0000\r\n]/.test(s)) throw new TypeError(`Failed to execute 'append' on 'Headers': Invalid value`);
  return s;
}
function checkName(name, method) {
  name = toDOMString(name);
  if (!TOKEN.test(name)) throw new TypeError(`Failed to execute '${method}' on 'Headers': Invalid name`);
  return name;
}

// ---- Headers

let headerInternals;
class Headers {
  #list = []; // [소문자 이름, 값]
  #guard = "none";
  constructor(init = undefined) {
    if (init === undefined) return;
    this.#fill(init);
  }
  static #b(o) {
    if (!(#list in o)) throw illegal();
    return o;
  }
  #fill(init) {
    if (init instanceof Headers) {
      for (const [k, v] of init.#list) this.#add(k, v, "constructor");
    } else if (isObject(init)) {
      if (typeof init[SymbolIterator] === "function") {
        for (const pair of init) {
          const p = Array.from(pair);
          if (p.length !== 2) throw new TypeError("Failed to construct 'Headers': Invalid value");
          this.#add(p[0], p[1], "constructor");
        }
      } else {
        for (const k of Reflect.ownKeys(init)) {
          if (typeof k === "string" && Object.getOwnPropertyDescriptor(init, k)?.enumerable) this.#add(k, init[k], "constructor");
        }
      }
    } else {
      throw new TypeError("Failed to construct 'Headers': The provided value is not of type '(record<ByteString, ByteString> or sequence<sequence<ByteString>>)'.");
    }
  }
  /** guard 규칙(Fetch 5.2 "append")에 따라 넣는다. 금지된 헤더는 조용히 무시한다. */
  #add(name, value, method) {
    name = checkName(name, method);
    value = normalizeValue(value);
    if (this.#guard === "immutable") throw new TypeError(`Failed to execute '${method}' on 'Headers': Headers are immutable`);
    if (this.#guard === "request" && isForbiddenRequestHeader(name, value)) return;
    if (this.#guard === "request-no-cors") {
      // Fetch 5.2 "append": 같은 이름의 앞선 값과 ", "로 이은 값으로 safelist를 따진다
      const n = name.toLowerCase();
      const earlier = [];
      for (const e of this.#list) if (e[0] === n) earlier.push(e[1]);
      const combined = earlier.length === 0 ? value : earlier.join(", ") + ", " + value;
      if (!isNoCorsSafelistedRequestHeader(name, combined)) return;
    }
    if (this.#guard === "response" && isForbiddenResponseHeader(name)) return;
    this.#list.push([name.toLowerCase(), value]);
  }
  #combined() {
    // 이름순(바이트 순)으로 같은 이름은 ", "로 잇는다. set-cookie는 하나씩 따로 낸다.
    const names = [...new Set(this.#list.map((e) => e[0]))].sort();
    const out = [];
    for (const n of names) {
      if (n === "set-cookie") {
        for (const e of this.#list) if (e[0] === n) out.push([n, e[1]]);
      } else {
        out.push([n, this.#list.filter((e) => e[0] === n).map((e) => e[1]).join(", ")]);
      }
    }
    return out;
  }
  append(name, value) {
    Headers.#b(this);
    requireArgs(arguments.length, 2, "Headers", "append");
    this.#add(name, value, "append");
  }
  delete(name) {
    Headers.#b(this);
    requireArgs(arguments.length, 1, "Headers", "delete");
    name = checkName(name, "delete");
    if (this.#guard === "immutable") throw new TypeError("Failed to execute 'delete' on 'Headers': Headers are immutable");
    if (this.#guard === "request" && isForbiddenRequestHeader(name, "")) return;
    if (this.#guard === "response" && isForbiddenResponseHeader(name)) return;
    const n = name.toLowerCase();
    this.#list = this.#list.filter((e) => e[0] !== n);
  }
  get(name) {
    Headers.#b(this);
    requireArgs(arguments.length, 1, "Headers", "get");
    const n = checkName(name, "get").toLowerCase();
    const vs = this.#list.filter((e) => e[0] === n).map((e) => e[1]);
    return vs.length === 0 ? null : vs.join(", ");
  }
  getSetCookie() {
    return Headers.#b(this).#list.filter((e) => e[0] === "set-cookie").map((e) => e[1]);
  }
  has(name) {
    Headers.#b(this);
    requireArgs(arguments.length, 1, "Headers", "has");
    const n = checkName(name, "has").toLowerCase();
    return this.#list.some((e) => e[0] === n);
  }
  set(name, value) {
    Headers.#b(this);
    requireArgs(arguments.length, 2, "Headers", "set");
    name = checkName(name, "set");
    value = normalizeValue(value);
    if (this.#guard === "immutable") throw new TypeError("Failed to execute 'set' on 'Headers': Headers are immutable");
    if (this.#guard === "request" && isForbiddenRequestHeader(name, value)) return;
    if (this.#guard === "request-no-cors" && !isNoCorsSafelistedRequestHeader(name, value)) return;
    if (this.#guard === "response" && isForbiddenResponseHeader(name)) return;
    const n = name.toLowerCase();
    const i =this.#list.findIndex((e) => e[0] === n);
    if (i < 0) { this.#list.push([n, value]); return; }
    this.#list[i][1] = value;
    this.#list = this.#list.filter((e, j) => j <= i || e[0] !== n);
  }
  forEach(cb, thisArg = undefined) {
    Headers.#b(this);
    requireArgs(arguments.length, 1, "Headers", "forEach");
    if (!isCallable(cb)) throw new TypeError("Failed to execute 'forEach' on 'Headers': parameter 1 is not of type 'Function'.");
    for (const [k, v] of this.#combined()) cb.call(thisArg, v, k, this);
  }
  keys() { return Headers.#b(this).#combined().map((e) => e[0])[SymbolIterator](); }
  values() { return Headers.#b(this).#combined().map((e) => e[1])[SymbolIterator](); }
  entries() { return Headers.#b(this).#combined()[SymbolIterator](); }
  static {
    headerInternals = {
      // guard를 정하고 header list를 통째로 바꾼다(guard 규칙을 거치지 않는다: 응답을 만들 때 쓴다)
      make(pairs, guard) {
        const h = new Headers();
        h.#list = pairs.map((p) => [p[0].toLowerCase(), p[1]]);
        h.#guard = guard;
        return h;
      },
      setGuard(h, guard) { h.#guard = guard; },
      pairs(h) { return h.#list.map((e) => [e[0], e[1]]); },
      clone(h, guard) { const c = new Headers(); c.#list = h.#list.map((e) => [e[0], e[1]]); c.#guard = guard; return c; },
    };
  }
}
defProp(Headers.prototype, SymbolIterator, { value: Headers.prototype.entries, writable: true, configurable: true });
iface(Headers);

// ---- Body 믹스인 (Fetch 6.2): 본문은 한 번만 읽을 수 있다

const kBody = Symbol("body");
function bodyExtract(init) {
  if (init === null || init === undefined) return { bytes: null, type: null };
  if (typeof init === "string") return { bytes: core.encode(toUSVString(init)), type: "text/plain;charset=UTF-8" };
  if (init instanceof URLSearchParams) return { bytes: core.encode(init.toString()), type: "application/x-www-form-urlencoded;charset=UTF-8" };
  if (init instanceof ArrayBuffer) return { bytes: new Uint8Array(init.slice(0)), type: null };
  if (ArrayBuffer.isView(init)) return { bytes: new Uint8Array(init.buffer.slice(init.byteOffset, init.byteOffset + init.byteLength)), type: null };
  if (Blob.isBlob(init)) return { bytes: new Uint8Array(Blob.bytesOf(init)), type: init.type === "" ? null : init.type };
  if (FormData.isFormData(init)) return FormData.encode(init);
  throw new TypeError("The provided body type is not supported by this reader (use a string, URLSearchParams, FormData, Blob, ArrayBuffer or a typed array).");
}

/**
 * 본문 상태. Fetch 6.2: 본문이 있으면 그 스트림이 disturbed일 때 "used"이고, disturbed이거나 잠겨(locked) 있으면 "unusable"이다.
 * 스트림이 정본이다: `body`의 reader로 읽거나 `cancel()`한 것, 리더를 쥐고 있는 것이 모두 본문에 반영된다.
 * 스트림을 만들기 전에 `text()` 같은 메서드로 읽거나 다른 요청이 본문을 넘겨받았으면 `taken`이고, 스트림은 만들어지는 때부터 읽힌 모양(잠기고 disturbed)이다.
 * 본문 전체가 이미 메모리에 있으므로 스트림은 한 덩어리를 내는 뷰다. null 본문은 스트림이 없고 한 번도 used가 아니다.
 */
class BodyState {
  constructor(bytes) {
    this.bytes = bytes; // Uint8Array | null
    this.taken = false;
    this.stream_ = undefined;
  }
  get used() {
    return this.bytes !== null && (this.taken || (this.stream_ !== undefined && streamDisturbed(this.stream_)));
  }
  get unusable() {
    return this.used || (this.stream_ !== undefined && streamLocked(this.stream_));
  }
  /** 본문을 넘겨받았다(`text()` 같은 읽기, fetch가 보낸 본문, 다른 Request의 본문 이전): 스트림이 있으면 읽힌 모양이 된다. */
  take() {
    if (this.bytes === null) return;
    this.taken = true;
    if (this.stream_ !== undefined) streamTake(this.stream_);
  }
  consume(what) {
    if (this.bytes === null) return Promise.resolve(EMPTY);
    if (this.unusable) return Promise.reject(new TypeError(`Failed to execute '${what}': body stream ${this.used ? "already read" : "is locked"}`));
    this.take();
    return Promise.resolve(this.bytes);
  }
  /** `body` 속성. null 본문은 null이다. */
  stream() {
    if (this.bytes === null) return null;
    if (this.stream_ === undefined) {
      this.stream_ = streamOfBytes(this.bytes);
      if (this.taken) streamTake(this.stream_);
    }
    return this.stream_;
  }
}

const bodyMethods = {
  text() { return this[kBody].consume("text").then((b) => core.decode(b)); },
  json() { return this[kBody].consume("json").then((b) => JSON.parse(core.decode(b))); },
  arrayBuffer() { return this[kBody].consume("arrayBuffer").then((b) => b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength)); },
  bytes() { return this[kBody].consume("bytes").then((b) => new Uint8Array(b)); },
  blob() {
    const type = this.headers.get("content-type") ?? "";
    return this[kBody].consume("blob").then((b) => new Blob([b], { type }));
  },
};

// ---- Request

const METHODS = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"];
function normalizeMethod(m) {
  m = toDOMString(m);
  if (!TOKEN.test(m)) throw new TypeError(`Failed to construct 'Request': '${m}' is not a valid HTTP method.`);
  const up = m.toUpperCase();
  if (up === "CONNECT" || up === "TRACE" || up === "TRACK") throw new TypeError(`Failed to construct 'Request': '${m}' HTTP method is unsupported.`);
  return METHODS.includes(up) ? up : m;
}
const MODES = ["same-origin", "no-cors", "cors", "navigate"];
const CREDS = ["omit", "same-origin", "include"];
const REDIRECTS = ["follow", "error", "manual"];
function enumOf(v, list, what) {
  v = toDOMString(v);
  if (!list.includes(v)) throw new TypeError(`Failed to construct 'Request': The provided value '${v}' is not a valid enum value of type ${what}.`);
  return v;
}

function parseRequestURL(input, method) {
  const abs = resolveURL(toUSVString(input));
  if (abs === null) throw new TypeError(`Failed to execute '${method}': Failed to parse URL from ${input}`);
  const p = op_tl_url_parse(abs, null);
  if (p.username !== "" || p.password !== "") throw new TypeError(`Failed to execute '${method}': Request cannot be constructed from a URL that includes credentials: ${input}`);
  return p.href.replace(/#.*$/, "");
}

let cloningRequest = false;
class Request {
  #url; #method; #headers; #mode; #credentials; #redirect; #signal; #referrer;
  constructor(input, init = undefined) {
    requireArgs(arguments.length, 1, "Request", "constructor");
    if (init !== undefined && init !== null && !isObject(init)) throw new TypeError("Failed to construct 'Request': The provided value is not of type 'RequestInit'.");
    init = init ?? {};
    let bytes = null;
    let type = null;
    let signal = null;
    let guardless;
    let inherited = null; // 입력 Request에서 넘겨받을 본문 상태(모든 검사를 마친 뒤에 take한다)
    if (input instanceof Request) {
      this.#url = input.#url; this.#method = input.#method; this.#mode = input.#mode; this.#credentials = input.#credentials;
      this.#redirect = input.#redirect; signal = input.#signal; this.#referrer = input.#referrer;
      guardless = headerInternals.pairs(input.#headers);
      // Fetch "Request constructor"(단계 34~42): 입력의 본문은 init에 새 본문이 없을 때(initBody가 null)만 넘겨받고, unusable(읽혔거나 잠김) 검사도
      // 그때만 한다. 새 본문(`{ body: "x" }`)이 있으면 입력의 본문은 건드리지도 검사하지도 않는다. 복제(clone)는 본문을 가져가지 않는다
      if (init.body === undefined || init.body === null) {
        if (input[kBody].bytes !== null && input[kBody].unusable) throw new TypeError("Failed to construct 'Request': Cannot construct a Request with a Request object that has already been used.");
        bytes = input[kBody].bytes;
        inherited = bytes !== null ? input[kBody] : null;
      }
    } else {
      this.#url = parseRequestURL(input, "Request");
      this.#method = "GET"; this.#mode = "cors"; this.#credentials = "same-origin"; this.#redirect = "follow"; this.#referrer = "about:client";
      guardless = [];
    }
    if (init.method !== undefined) this.#method = normalizeMethod(init.method);
    if (init.mode !== undefined) {
      const m = enumOf(init.mode, MODES, "RequestMode");
      if (m === "navigate") throw new TypeError("Failed to construct 'Request': Cannot construct a Request with a RequestInit whose mode member is set as 'navigate'.");
      this.#mode = m;
    }
    if (init.credentials !== undefined) this.#credentials = enumOf(init.credentials, CREDS, "RequestCredentials");
    if (init.redirect !== undefined) this.#redirect = enumOf(init.redirect, REDIRECTS, "RequestRedirect");
    if (init.signal !== undefined && init.signal !== null) {
      if (!(init.signal instanceof AbortSignal)) throw new TypeError("Failed to construct 'Request': member signal is not of type AbortSignal.");
      signal = init.signal;
    } else if (init.signal === null) {
      signal = null;
    }
    if (this.#mode === "no-cors" && !["GET", "HEAD", "POST"].includes(this.#method)) throw new TypeError(`Failed to construct 'Request': '${this.#method}' is unsupported in no-cors mode.`);
    // 헤더: guard는 request(no-cors이면 request-no-cors)
    const guard = this.#mode === "no-cors" ? "request-no-cors" : "request";
    this.#headers = headerInternals.make([], guard);
    for (const [k, v] of guardless) this.#headers.append(k, v);
    if (init.headers !== undefined) {
      const h = new Headers(init.headers);
      headerInternals.setGuard(this.#headers, guard);
      // init.headers는 기존 목록을 대체한다
      this.#headers = headerInternals.make([], guard);
      for (const [k, v] of headerInternals.pairs(h)) this.#headers.append(k, v);
    }
    if (init.body !== undefined && init.body !== null) {
      if (this.#method === "GET" || this.#method === "HEAD") throw new TypeError("Failed to construct 'Request': Request with GET/HEAD method cannot have body.");
      const e = bodyExtract(init.body);
      bytes = e.bytes;
      type = e.type;
    }
    if ((this.#method === "GET" || this.#method === "HEAD") && bytes !== null) throw new TypeError("Failed to construct 'Request': Request with GET/HEAD method cannot have body.");
    if (type !== null && !this.#headers.has("content-type")) this.#headers.append("content-type", type);
    if (inherited !== null && !cloningRequest) inherited.take();
    this.#signal = signal ?? new AbortController().signal;
    this[kBody] = new BodyState(bytes);
  }
  static #b(o) {
    if (!(#url in o)) throw illegal();
    return o;
  }
  get url() { return Request.#b(this).#url; }
  get method() { return Request.#b(this).#method; }
  get headers() { return Request.#b(this).#headers; }
  get mode() { return Request.#b(this).#mode; }
  get credentials() { return Request.#b(this).#credentials; }
  get redirect() { return Request.#b(this).#redirect; }
  get signal() { return Request.#b(this).#signal; }
  get referrer() { return Request.#b(this).#referrer; }
  get cache() { return "default"; }
  get destination() { return ""; }
  get bodyUsed() { return Request.#b(this)[kBody].used; }
  get body() { return Request.#b(this)[kBody].stream(); }
  clone() {
    Request.#b(this);
    // Fetch "clone": 본문이 unusable(읽혔거나 잠김)이면 TypeError. 복제본은 본문을 따로 가지므로 이쪽 본문은 그대로 쓸 수 있다
    if (this[kBody].unusable) throw new TypeError("Failed to execute 'clone' on 'Request': Request body is already used");
    cloningRequest = true;
    let r;
    try { r = new Request(this); } finally { cloningRequest = false; }
    r[kBody] = new BodyState(this[kBody].bytes);
    return r;
  }
  text() { return Request.#b(this) && bodyMethods.text.call(this); }
  json() { return Request.#b(this) && bodyMethods.json.call(this); }
  arrayBuffer() { return Request.#b(this) && bodyMethods.arrayBuffer.call(this); }
  bytes() { return Request.#b(this) && bodyMethods.bytes.call(this); }
  blob() { return Request.#b(this) && bodyMethods.blob.call(this); }
}
iface(Request);

// ---- Response

const NULL_BODY = [101, 103, 204, 205, 304];
let responseInternals;
class Response {
  #type = "default"; #url = ""; #status = 200; #statusText = ""; #headers; #redirected = false;
  constructor(body = null, init = undefined) {
    if (init !== undefined && init !== null && !isObject(init)) throw new TypeError("Failed to construct 'Response': The provided value is not of type 'ResponseInit'.");
    init = init ?? {};
    const status = init.status === undefined ? 200 : Math.trunc(Number(init.status));
    if (!(status >= 200 && status <= 599)) throw new RangeError(`Failed to construct 'Response': The status provided (${init.status}) is outside the range [200, 599].`);
    const text = init.statusText === undefined ? "" : toDOMString(init.statusText);
    if (/[^\t -~\u0080-ÿ]/.test(text)) throw new TypeError("Failed to construct 'Response': Invalid statusText");
    this.#status = status;
    this.#statusText = text;
    this.#headers = headerInternals.make([], "response");
    if (init.headers !== undefined) for (const [k, v] of headerInternals.pairs(new Headers(init.headers))) this.#headers.append(k, v);
    let bytes = null;
    if (body !== null && body !== undefined) {
      if (NULL_BODY.includes(status)) throw new TypeError("Failed to construct 'Response': Response with null body status cannot have body");
      const e = bodyExtract(body);
      bytes = e.bytes;
      if (e.type !== null && !this.#headers.has("content-type")) this.#headers.append("content-type", e.type);
    }
    this[kBody] = new BodyState(bytes);
  }
  static #b(o) {
    if (!(#status in o)) throw illegal();
    return o;
  }
  static error() {
    const r = new Response(null, { status: 200 });
    r.#type = "error"; r.#status = 0;
    headerInternals.setGuard(r.#headers, "immutable");
    return r;
  }
  static redirect(url, status = 302) {
    requireArgs(arguments.length, 1, "Response", "redirect");
    const href = op_tl_url_parse(toUSVString(url), resolveURL("") ?? null)?.href;
    if (!href) throw new TypeError(`Failed to execute 'redirect' on 'Response': Invalid URL ${url}`);
    status = Number(status);
    if (![301, 302, 303, 307, 308].includes(status)) throw new RangeError("Failed to execute 'redirect' on 'Response': Invalid status code");
    const r = new Response(null, { status: 200 });
    r.#status = status;
    r.#headers = headerInternals.make([["location", href]], "immutable");
    return r;
  }
  static json(data, init = undefined) {
    requireArgs(arguments.length, 1, "Response", "json");
    const text = JSON.stringify(data);
    if (text === undefined) throw new TypeError("Failed to execute 'json' on 'Response': The data is not JSON serializable");
    const r = new Response(text, init);
    if (!(init && init.headers && new Headers(init.headers).has("content-type"))) r.#headers.set("content-type", "application/json");
    return r;
  }
  get type() { return Response.#b(this).#type; }
  get url() { return Response.#b(this).#url; }
  get redirected() { return Response.#b(this).#redirected; }
  get status() { return Response.#b(this).#status; }
  get ok() { const s = Response.#b(this).#status; return s >= 200 && s <= 299; }
  get statusText() { return Response.#b(this).#statusText; }
  get headers() { return Response.#b(this).#headers; }
  get bodyUsed() { return Response.#b(this)[kBody].used; }
  get body() { return Response.#b(this)[kBody].stream(); }
  clone() {
    Response.#b(this);
    if (this[kBody].unusable) throw new TypeError("Failed to execute 'clone' on 'Response': Response body is already used");
    const r = new Response(null, { status: 200 });
    r.#type = this.#type; r.#url = this.#url; r.#status = this.#status; r.#statusText = this.#statusText; r.#redirected = this.#redirected;
    r.#headers = headerInternals.clone(this.#headers, this.#type === "basic" || this.#type === "cors" ? "immutable" : "response");
    r[kBody] = new BodyState(this[kBody].bytes);
    return r;
  }
  text() { return Response.#b(this) && bodyMethods.text.call(this); }
  json() { return Response.#b(this) && bodyMethods.json.call(this); }
  arrayBuffer() { return Response.#b(this) && bodyMethods.arrayBuffer.call(this); }
  bytes() { return Response.#b(this) && bodyMethods.bytes.call(this); }
  blob() { return Response.#b(this) && bodyMethods.blob.call(this); }
  static {
    // fetch()가 Rust의 응답으로 만든다. 헤더는 이미 응답 tainting에 따라 걸러져 있다.
    responseInternals = {
      fromReply(reply, head = false) {
        const r = new Response(null, { status: 200 });
        r.#type = reply.kind === "opaqueredirect" ? "opaqueredirect" : reply.kind;
        r.#url = reply.kind === "opaque" || reply.kind === "opaqueredirect" ? "" : reply.url.replace(/#.*$/, "");
        r.#status = reply.status;
        r.#statusText = reply.status_text;
        // 불투명 응답의 URL 목록은 비어 있으므로 리다이렉트된 적도 없다(Fetch의 opaque filtered response)
        r.#redirected = reply.kind === "opaque" ? false : reply.redirected;
        r.#headers = headerInternals.make(reply.headers, "immutable");
        // Fetch: 본문이 null인 응답은 HEAD 요청의 응답, null body status(101·103·204·205·304), 불투명 응답뿐이다. 그 밖의 응답은 본문이 비어 있어도
        // 본문(빈 스트림)이 있으므로 읽으면 bodyUsed가 켜지고 두 번째 읽기는 거부된다
        const nullBody = head || NULL_BODY.includes(reply.status) || reply.kind === "opaque" || reply.kind === "opaqueredirect";
        r[kBody] = new BodyState(nullBody ? null : reply.body);
        return r;
      },
    };
  }
}
iface(Response);

// ---- fetch

/**
 * Rust에 요청 하나를 맡기고 결과를 기다린다(fetch·XHR 공통). 취소하면 요청을 끊고 늦은 응답은 버려진다.
 * `req`: { url, method, headers: [[이름, 값]], mode, credentials, redirect }, `bytes`: Uint8Array | null.
 * 돌려주는 객체의 `cancel()`로 취소하고, `promise`는 Rust의 답(`error`가 있으면 실패)으로 풀린다.
 */
function startFetch(req, bytes) {
  const id = op_tl_fetch_new();
  const promise = op_tl_fetch(id, { ...req, has_body: bytes !== null }, bytes ?? EMPTY);
  return { promise, cancel: () => op_tl_fetch_cancel(id) };
}

function fetch(input, init = undefined) {
  return new Promise((resolve, reject) => {
    let req;
    try {
      requireArgs(arguments.length, 1, "Window", "fetch");
      req = new Request(input, init);
    } catch (e) {
      reject(e);
      return;
    }
    const signal = req.signal;
    if (signal.aborted) {
      reject(signal.reason);
      return;
    }
    const bytes = req[kBody].bytes;
    req[kBody].take();
    const pairs = headerInternals.pairs(req.headers);
    const run = startFetch({ url: req.url, method: req.method, headers: pairs, mode: req.mode, credentials: req.credentials, redirect: req.redirect }, bytes);
    let done = false;
    const onAbort = () => {
      if (done) return;
      done = true;
      run.cancel();
      reject(signal.reason);
    };
    signal.addEventListener("abort", onAbort, { once: true });
    run.promise.then((reply) => {
      if (done) return; // 이미 중단돼 거절했다(늦은 응답은 버린다)
      done = true;
      signal.removeEventListener("abort", onAbort);
      if (reply.error !== null) {
        // 이유는 페이지에 알려 주지 않는다(표준). 진단용으로만 콘솔에 남긴다
        op_tl_console("warn", `Failed to fetch ${req.url}: ${reply.error}`);
        reject(new TypeError("Failed to fetch"));
        return;
      }
      resolve(responseInternals.fromReply(reply, req.method === "HEAD"));
    }, (e) => {
      if (done) return;
      done = true;
      signal.removeEventListener("abort", onAbort);
      reject(new TypeError("Failed to fetch"));
      void e;
    });
  });
}

export { Headers, Request, Response, fetch, startFetch, isForbiddenRequestHeader, isSafelistedRequestHeader };
void domError;
