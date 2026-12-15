// XMLHttpRequest(비동기만). 근거: WHATWG XHR 4(상태·open·send·abort·응답 처리, 이벤트 순서), 4.5(헤더 접근자), 4.7~4.9(응답 본문),
// Fetch(요청 수행은 Rust `fetchcore`: CORS·credentials·리다이렉트).
// 동기 XHR은 지원하지 않는다(블로킹으로 이벤트 루프를 멈추지 않는다: 설계 2.2의 drop). open(…, false)는 NotSupportedError다.
// responseType은 ""·text·json·arraybuffer·blob을 지원한다(document는 대입을 무시한다). 텍스트 응답은 XHR의 최종 인코딩(응답·overrideMimeType의 charset)으로 읽고 없으면 UTF-8이다(XML의 인코딩 선언은 읽지 않는다). responseXML은 항상 null이다.
import { op_tl_console, op_tl_xhr_text } from "ext:core/ops";
import { core } from "ext:core/mod.js";
import { domError, illegal, toDOMString, toUSVString, toUnsignedLong, requireArgs, isObject, iface, constants, INTERNAL } from "ext:tl/00_idl.js";
import { Event, EventTarget, defineEventHandlers, fireTrusted, hasListeners } from "ext:tl/01_events.js";
import { resolveURL } from "ext:tl/04_nodes.js";
import { URLSearchParams } from "ext:tl/08_navigation.js";
import { startFetch, isForbiddenRequestHeader } from "ext:tl/10_requests.js";
import { FormData } from "ext:tl/15_forms.js";
import { Blob } from "ext:tl/17_blob.js";

class ProgressEvent extends Event {
  #lengthComputable; #loaded; #total;
  constructor(type, init = {}) {
    super(type, init);
    this.#lengthComputable = !!init?.lengthComputable;
    this.#loaded = Number(init?.loaded ?? 0);
    this.#total = Number(init?.total ?? 0);
  }
  get lengthComputable() { return this.#lengthComputable; }
  get loaded() { return this.#loaded; }
  get total() { return this.#total; }
}
iface(ProgressEvent);

const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
let timerFns = { set: null, clear: null };
/** 09_globals.js가 타이머 함수를 넘겨 준다(페이지가 전역 setTimeout을 바꿔도 XHR 시간 제한은 영향받지 않는다). */
function setTimerFns(set, clear) { timerFns = { set, clear }; }

const UNSENT = 0, OPENED = 1, HEADERS_RECEIVED = 2, LOADING = 3, DONE = 4;

const UPLOAD_EVENTS = ["loadstart", "progress", "abort", "error", "load", "timeout", "loadend"];
class XMLHttpRequestEventTarget extends EventTarget {}
defineEventHandlers(XMLHttpRequestEventTarget.prototype, UPLOAD_EVENTS);
iface(XMLHttpRequestEventTarget);

class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {
  constructor(token) {
    if (token !== INTERNAL) throw new TypeError("Illegal constructor");
    super();
  }
}
iface(XMLHttpRequestUpload);

class XMLHttpRequest extends XMLHttpRequestEventTarget {
  #state = UNSENT; #method = ""; #url = ""; #headers = []; #sendFlag = false; #withCredentials = false; #timeout = 0; #responseType = "";
  #status = 0; #statusText = ""; #respHeaders = []; #respBytes = null; #respURL = ""; #upload; #run = null; #timer = 0; #error = false; #mime = null;
  #cache = undefined; #object = undefined;
  constructor() {
    super();
    this.#upload = new XMLHttpRequestUpload(INTERNAL);
  }
  static #b(o) {
    if (!(#state in o)) throw illegal();
    return o;
  }
  get readyState() { return XMLHttpRequest.#b(this).#state; }
  get status() { return XMLHttpRequest.#b(this).#status; }
  get statusText() { return XMLHttpRequest.#b(this).#statusText; }
  get responseURL() { return XMLHttpRequest.#b(this).#respURL; }
  get upload() { return XMLHttpRequest.#b(this).#upload; }
  get withCredentials() { return XMLHttpRequest.#b(this).#withCredentials; }
  set withCredentials(v) {
    const x = XMLHttpRequest.#b(this);
    if ((x.#state !== UNSENT && x.#state !== OPENED) || x.#sendFlag) throw domError("InvalidStateError", "Failed to set the 'withCredentials' property on 'XMLHttpRequest': The value may only be set if the object's state is UNSENT or OPENED.");
    x.#withCredentials = !!v;
  }
  get timeout() { return XMLHttpRequest.#b(this).#timeout; }
  set timeout(v) { XMLHttpRequest.#b(this).#timeout = toUnsignedLong(v); }
  get responseType() { return XMLHttpRequest.#b(this).#responseType; }
  set responseType(v) {
    const x = XMLHttpRequest.#b(this);
    v = toDOMString(v);
    if (x.#state === LOADING || x.#state === DONE) throw domError("InvalidStateError", "Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be set if the object's state is LOADING or DONE.");
    // document는 지원하지 않으므로 대입을 무시한다(알 수 없는 값을 무시하는 표준의 열거형 규칙과 같다)
    if (v === "" || v === "text" || v === "json" || v === "arraybuffer" || v === "blob") x.#responseType = v;
  }
  open(method, url, async = true, user = undefined, password = undefined) {
    const x = XMLHttpRequest.#b(this);
    requireArgs(arguments.length, 2, "XMLHttpRequest", "open");
    method = toDOMString(method);
    if (!TOKEN.test(method)) throw domError("SyntaxError", `Failed to execute 'open' on 'XMLHttpRequest': '${method}' is not a valid HTTP method.`);
    const up = method.toUpperCase();
    if (up === "CONNECT" || up === "TRACE" || up === "TRACK") throw domError("SecurityError", `Failed to execute 'open' on 'XMLHttpRequest': '${method}' HTTP method is unsupported.`);
    const abs = resolveURL(toUSVString(url));
    if (abs === null) throw domError("SyntaxError", `Failed to execute 'open' on 'XMLHttpRequest': Invalid URL`);
    if (arguments.length >= 3 && !async) throw domError("NotSupportedError", "Failed to execute 'open' on 'XMLHttpRequest': synchronous requests are not supported by this reader.");
    x.#abortRun();
    x.#method = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"].includes(up) ? up : method;
    x.#url = abs.replace(/#.*$/, "");
    x.#headers = [];
    x.#sendFlag = false;
    x.#error = false;
    x.#respBytes = null; x.#status = 0; x.#statusText = ""; x.#respHeaders = []; x.#respURL = ""; x.#cache = undefined; x.#object = undefined;
    if (x.#state !== OPENED) {
      x.#state = OPENED;
      fireTrusted(x, new Event("readystatechange"));
    }
    void user; void password;
  }
  setRequestHeader(name, value) {
    const x = XMLHttpRequest.#b(this);
    requireArgs(arguments.length, 2, "XMLHttpRequest", "setRequestHeader");
    name = toDOMString(name);
    value = toDOMString(value).replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, "");
    if (x.#state !== OPENED || x.#sendFlag) throw domError("InvalidStateError", "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': The object's state must be OPENED.");
    if (!TOKEN.test(name) || /[\u0000\r\n]/.test(value)) throw domError("SyntaxError", `Failed to execute 'setRequestHeader' on 'XMLHttpRequest': '${name}' is not a valid HTTP header field name.`);
    if (isForbiddenRequestHeader(name, value)) return; // 금지된 헤더는 조용히 무시한다
    const n = name.toLowerCase();
    const i = x.#headers.findIndex((e) => e[0] === n);
    if (i >= 0) x.#headers[i][1] += ", " + value; else x.#headers.push([n, value]);
  }
  send(body = null) {
    const x = XMLHttpRequest.#b(this);
    if (x.#state !== OPENED || x.#sendFlag) throw domError("InvalidStateError", "Failed to execute 'send' on 'XMLHttpRequest': The object's state must be OPENED.");
    let bytes = null;
    if (body !== null && body !== undefined && x.#method !== "GET" && x.#method !== "HEAD") {
      let type = null;
      if (typeof body === "string") { bytes = core.encode(toUSVString(body)); type = "text/plain;charset=UTF-8"; }
      else if (body instanceof URLSearchParams) { bytes = core.encode(body.toString()); type = "application/x-www-form-urlencoded;charset=UTF-8"; }
      else if (body instanceof ArrayBuffer) bytes = new Uint8Array(body.slice(0));
      else if (ArrayBuffer.isView(body)) bytes = new Uint8Array(body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength));
      else if (Blob.isBlob(body)) { bytes = new Uint8Array(Blob.bytesOf(body)); type = body.type === "" ? null : body.type; }
      else if (FormData.isFormData(body)) ({ bytes, type } = FormData.encode(body));
      else throw domError("NotSupportedError", "Failed to execute 'send' on 'XMLHttpRequest': this body type is not supported by this reader (use a string, URLSearchParams, FormData, Blob, ArrayBuffer or a typed array).");
      if (type !== null && !x.#headers.some((e) => e[0] === "content-type")) x.#headers.push(["content-type", type]);
    }
    // XHR send(): upload 객체에 리스너가 있으면(upload listener flag) 요청의 use-CORS-preflight 플래그를 켠다.
    // loadstart를 보내기 전에 정해야 한다(그 리스너가 upload 리스너를 더해도 이 요청에는 영향이 없다)
    const preflight = hasListeners(x.#upload, UPLOAD_EVENTS);
    x.#sendFlag = true;
    x.#error = false;
    x.#progress("loadstart", 0, 0);
    if (!x.#sendFlag) return; // loadstart 리스너가 abort()했다
    const run = startFetch({ url: x.#url, method: x.#method, headers: x.#headers, mode: "cors", credentials: x.#withCredentials ? "include" : "same-origin", redirect: "follow", preflight }, bytes);
    x.#run = run;
    if (x.#timeout > 0 && timerFns.set !== null) {
      x.#timer = timerFns.set(() => {
        if (x.#run !== run) return;
        x.#timer = 0;
        x.#abortRun();
        x.#fail("timeout");
      }, x.#timeout);
    }
    run.promise.then((reply) => {
      if (x.#run !== run) return; // abort()·open()으로 이 요청은 버려졌다(늦은 응답은 버린다)
      x.#run = null;
      x.#clearTimer();
      if (reply.error !== null) {
        op_tl_console("warn", `XMLHttpRequest to ${x.#url} failed: ${reply.error}`);
        x.#fail("error");
        return;
      }
      x.#status = reply.status;
      x.#statusText = reply.status_text;
      x.#respHeaders = reply.headers;
      x.#respURL = reply.url.replace(/#.*$/, "");
      x.#respBytes = reply.body;
      x.#cache = undefined; x.#object = undefined;
      x.#state = HEADERS_RECEIVED;
      fireTrusted(x, new Event("readystatechange"));
      if (x.#state !== HEADERS_RECEIVED || x.#run !== null) return;
      x.#state = LOADING;
      fireTrusted(x, new Event("readystatechange"));
      if (x.#state !== LOADING) return;
      x.#progress("progress", reply.body.length, reply.body.length);
      x.#sendFlag = false;
      x.#state = DONE;
      fireTrusted(x, new Event("readystatechange"));
      x.#progress("load", reply.body.length, reply.body.length);
      x.#progress("loadend", reply.body.length, reply.body.length);
    }, () => {
      if (x.#run !== run) return;
      x.#run = null;
      x.#clearTimer();
      x.#fail("error");
    });
  }
  /** XHR "handle errors": 요청이 실패했다(오류·시간 초과). 상태는 DONE, 이벤트 순서는 readystatechange → type → loadend. */
  #fail(type) {
    this.#sendFlag = false;
    this.#state = DONE;
    this.#error = true;
    this.#status = 0;
    this.#statusText = "";
    this.#respBytes = null;
    this.#respHeaders = [];
    fireTrusted(this, new Event("readystatechange"));
    this.#progress(type, 0, 0);
    this.#progress("loadend", 0, 0);
  }
  #progress(type, loaded, total) {
    fireTrusted(this, new ProgressEvent(type, { loaded, total, lengthComputable: total > 0 }));
  }
  #clearTimer() {
    if (this.#timer !== 0 && timerFns.clear !== null) timerFns.clear(this.#timer);
    this.#timer = 0;
  }
  #abortRun() {
    this.#clearTimer();
    const r = this.#run;
    this.#run = null;
    if (r !== null) r.cancel();
  }
  abort() {
    const x = XMLHttpRequest.#b(this);
    const active = (x.#state === OPENED && x.#sendFlag) || x.#state === HEADERS_RECEIVED || x.#state === LOADING;
    x.#abortRun();
    if (active) {
      x.#sendFlag = false;
      x.#state = DONE;
      x.#status = 0; x.#statusText = ""; x.#respBytes = null; x.#respHeaders = [];
      fireTrusted(x, new Event("readystatechange"));
      x.#progress("abort", 0, 0);
      x.#progress("loadend", 0, 0);
    }
    if (x.#state === DONE) x.#state = UNSENT; // 이벤트 없이 UNSENT로 돌아간다
  }
  getResponseHeader(name) {
    const x = XMLHttpRequest.#b(this);
    requireArgs(arguments.length, 1, "XMLHttpRequest", "getResponseHeader");
    if (x.#state < HEADERS_RECEIVED || x.#error) return null;
    const n = toDOMString(name).toLowerCase();
    const vs = x.#respHeaders.filter((e) => e[0] === n).map((e) => e[1]);
    return vs.length === 0 ? null : vs.join(", ");
  }
  getAllResponseHeaders() {
    const x = XMLHttpRequest.#b(this);
    if (x.#state < HEADERS_RECEIVED || x.#error) return "";
    const names = [...new Set(x.#respHeaders.map((e) => e[0]))].sort();
    return names.map((n) => `${n}: ${x.#respHeaders.filter((e) => e[0] === n).map((e) => e[1]).join(", ")}\r\n`).join("");
  }
  overrideMimeType(mime) {
    const x = XMLHttpRequest.#b(this);
    requireArgs(arguments.length, 1, "XMLHttpRequest", "overrideMimeType");
    if (x.#state === LOADING || x.#state === DONE) throw domError("InvalidStateError", "Failed to execute 'overrideMimeType' on 'XMLHttpRequest': MimeType cannot be overridden when the state is LOADING or DONE.");
    x.#mime = toDOMString(mime);
  }
  get responseText() {
    const x = XMLHttpRequest.#b(this);
    if (x.#responseType !== "" && x.#responseType !== "text") throw domError("InvalidStateError", "Failed to read the 'responseText' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'text' (was '" + x.#responseType + "').");
    if (x.#state !== LOADING && x.#state !== DONE) return "";
    return x.#text();
  }
  #text() {
    if (this.#respBytes === null) return "";
    // XHR "text response": 최종 인코딩(응답 MIME의 charset, overrideMimeType의 charset이 이긴다)으로 읽고, 없으면 UTF-8이다
    // (페이지가 getResponseHeader를 바꿔도 영향받지 않도록 내부 목록에서 읽는다)
    let ct = "";
    for (const e of this.#respHeaders) if (e[0] === "content-type") ct = ct === "" ? e[1] : ct + ", " + e[1];
    this.#cache ??= op_tl_xhr_text(this.#respBytes, ct, this.#mime ?? "");
    return this.#cache;
  }
  get response() {
    const x = XMLHttpRequest.#b(this);
    const t = x.#responseType;
    if (t === "" || t === "text") return x.#state === LOADING || x.#state === DONE ? x.#text() : "";
    if (x.#state !== DONE || x.#respBytes === null) return null;
    // 같은 응답의 두 번째 접근은 같은 객체를 돌려준다(XHR "response object")
    if (x.#object !== undefined) return x.#object;
    if (t === "arraybuffer") {
      x.#object = x.#respBytes.buffer.slice(x.#respBytes.byteOffset, x.#respBytes.byteOffset + x.#respBytes.byteLength);
    } else if (t === "json") {
      // JSON 응답은 인코딩 선언과 상관없이 바이트를 UTF-8로 읽어 파싱한다(XHR "JSON response")
      try { x.#object = JSON.parse(core.decode(x.#respBytes)); } catch (_) { x.#object = null; }
    } else if (t === "blob") {
      let ct = "";
      for (const e of x.#respHeaders) if (e[0] === "content-type") ct = ct === "" ? e[1] : ct + ", " + e[1];
      x.#object = new Blob([x.#respBytes], { type: x.#mime ?? ct });
    } else {
      return null;
    }
    return x.#object;
  }
  get responseXML() {
    const x = XMLHttpRequest.#b(this);
    if (x.#responseType !== "" && x.#responseType !== "document") throw domError("InvalidStateError", "Failed to read the 'responseXML' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'document'.");
    return null;
  }
}
constants(XMLHttpRequest, { UNSENT, OPENED, HEADERS_RECEIVED, LOADING, DONE });
defineEventHandlers(XMLHttpRequest.prototype, ["readystatechange"]);
iface(XMLHttpRequest);

void isObject;
export { XMLHttpRequest, XMLHttpRequestEventTarget, XMLHttpRequestUpload, ProgressEvent, setTimerFns };
