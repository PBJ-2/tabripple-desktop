// 전역 환경: Window, 타이머·microtask, console, performance, navigator, 인코딩, 난수와 모든 인터페이스의 노출. 이 파일이 진입점이다.
// 근거: WHATWG HTML 8.1(전역 객체, 타이머, "report an exception", queueMicrotask), 8.9(Navigator),
// WHATWG Encoding(TextEncoder·TextDecoder), WHATWG Infra(forgiving-base64: atob·btoa), W3C Hi-Res Time(performance.now),
// Web Crypto(getRandomValues·randomUUID만), WHATWG Console.
// 노출하지 않는 것(지원하지 않음, 성공 스텁도 만들지 않음): iframe 창, IndexedDB, Worker, WebSocket, 레이아웃 좌표(0으로 고정).
// matchMedia·getComputedStyle·스크롤 호출은 13_style.js의 고정 뷰포트 모형으로 답한다(렌더링이 없다는 한계는 그 파일 머리말).
import {
  op_tl_now, op_tl_timer_add, op_tl_timer_clear, op_tl_console, op_tl_script_error, op_tl_random, op_tl_doc_url, op_tl_url_parse,
} from "ext:core/ops";
import { core } from "ext:core/mod.js";
import {
  DOMException, domError, illegal, toDOMString, toLong, requireArgs, isCallable, iface, expose, defProp, setProto, freeze,
} from "ext:tl/00_idl.js";
import * as ev from "ext:tl/01_events.js";
import * as col from "ext:tl/02_collections.js";
import * as reg from "ext:tl/03_registry.js";
import * as nodes from "ext:tl/04_nodes.js";
import { INTERFACES, liveFormState } from "ext:tl/05_html.js";
import * as obs from "ext:tl/06_observers.js";
import * as store from "ext:tl/07_storage.js";
import * as nav from "ext:tl/08_navigation.js";
import * as req from "ext:tl/10_requests.js";
import * as xhr from "ext:tl/11_xhr.js";
import * as scripts from "ext:tl/12_scripts.js";
import * as css from "ext:tl/13_style.js";
import * as custom from "ext:tl/14_custom.js";
import * as forms from "ext:tl/15_forms.js";
import * as misc from "ext:tl/16_misc.js";
import * as blob from "ext:tl/17_blob.js";
import "ext:tl/18_shadow.js";
import * as domext from "ext:tl/19_dom_ext.js";
import * as streams from "ext:tl/20_streams.js";

const { EventTarget, ErrorEvent, fireTrusted, registerTarget, defineEventHandlers } = ev;
const enqueue = globalThis.queueMicrotask;

// ---- Window: 전역 객체 자신이 이벤트 대상이다

function Window() {
  throw new TypeError("Illegal constructor");
}
Window.prototype = Object.create(EventTarget.prototype, { constructor: { value: Window, writable: true, configurable: true } });
defProp(Window.prototype, Symbol.toStringTag, { value: "Window", configurable: true });
setProto(globalThis, Window.prototype);
// 전역 객체를 키로 쓰는 WeakMap 항목은 스냅샷에서 되살리면 찾을 수 없다(되살린 전역 객체의 해시가 다르다). 그래서 이 등록은 모듈을 평가할 때가 아니라
// 되살린 뒤(`init`)에 한다.
function bindWindow() {
  registerTarget(globalThis);
  ev.setWindowObject(globalThis);
  nodes.setWindow(globalThis);
}

// ---- 오류 보고 (HTML "report an exception")

let reporting = false;
function describe(e) {
  try {
    if (e !== null && typeof e === "object" && "message" in e) return String(e.message);
    return String(e);
  } catch (_) {
    return "[unprintable error]";
  }
}
ev.setReportHook((e) => {
  if (reporting) return;
  reporting = true;
  try {
    const msg = describe(e);
    const event = new ErrorEvent("error", { cancelable: true, message: msg, error: e });
    fireTrusted(globalThis, event);
    if (!event.defaultPrevented) {
      op_tl_script_error(msg, e !== null && typeof e === "object" && typeof e.stack === "string" ? e.stack : "");
      op_tl_console("error", "Uncaught " + msg);
    }
  } finally {
    reporting = false;
  }
});

// ---- 타이머 (HTML 8.6 timers)

const timers = new Map(); // id -> { fn, args, repeat }

function timerDelay(v) {
  const d = Number(v);
  if (!Number.isFinite(d)) return 0;
  const n = Math.trunc(d) | 0;
  return n < 0 ? 0 : n;
}

function addTimer(name, handler, timeout, args, repeat) {
  if (handler === undefined && args.length === 0 && timeout === undefined) {
    throw new TypeError(`Failed to execute '${name}' on 'Window': 1 argument required, but only 0 present.`);
  }
  let fn;
  if (isCallable(handler)) {
    fn = handler;
  } else {
    const code = toDOMString(handler);
    fn = () => (0, eval)(code);
  }
  const id = op_tl_timer_add(timerDelay(timeout), repeat);
  if (id === 0) return 0; // 한도를 넘어 세션이 끊긴다
  timers.set(id, { fn, args, repeat });
  return id;
}

function setTimeout(handler, timeout = 0, ...args) {
  if (arguments.length === 0) throw new TypeError("Failed to execute 'setTimeout' on 'Window': 1 argument required, but only 0 present.");
  return addTimer("setTimeout", handler, timeout, args, false);
}
function setInterval(handler, timeout = 0, ...args) {
  if (arguments.length === 0) throw new TypeError("Failed to execute 'setInterval' on 'Window': 1 argument required, but only 0 present.");
  return addTimer("setInterval", handler, timeout, args, true);
}
function clearTimer(id) {
  // WebIDL `long`: 소수 id는 버림으로 정수 id가 된다(Rust 쪽 표와 JS 쪽 표가 같은 키로 지운다)
  const n = toLong(id);
  if (n < 1) return;
  op_tl_timer_clear(n);
  timers.delete(n);
}
function timerFire(id) {
  const t = timers.get(id);
  if (t === undefined) return;
  if (!t.repeat) timers.delete(id);
  try {
    t.fn.apply(globalThis, t.args);
  } catch (e) {
    ev.reportError(e);
  }
}
ev.setScheduler((fn, ms) => setTimeout(fn, ms));
xhr.setTimerFns((fn, ms) => setTimeout(fn, ms), clearTimer);

// ---- 처리되지 않은 Promise 거부(HTML 8.1.5.? "unhandled promise rejections"): unhandledrejection 이벤트를 창에 보내고
// 취소되지 않으면 콘솔·오류 목록에 남긴다. 어느 쪽이든 읽기는 계속된다(deno_core의 기본 동작은 이벤트 루프를 오류로 끝낸다).
class PromiseRejectionEvent extends ev.Event {
  #promise; #reason;
  constructor(type, init) {
    super(type, init);
    this.#promise = init?.promise;
    this.#reason = init?.reason;
  }
  get promise() { return this.#promise; }
  get reason() { return this.#reason; }
}
iface(PromiseRejectionEvent);
core.setUnhandledPromiseRejectionHandler((promise, reason) => {
  try {
    const event = new PromiseRejectionEvent("unhandledrejection", { cancelable: true, promise, reason });
    fireTrusted(globalThis, event);
    if (!event.defaultPrevented) {
      const msg = describe(reason);
      op_tl_script_error("Uncaught (in promise) " + msg, reason !== null && typeof reason === "object" && typeof reason.stack === "string" ? reason.stack : "");
      op_tl_console("error", "Uncaught (in promise) " + msg);
    }
  } catch (_) {
    /* 보고 중 오류는 삼킨다 */
  }
  return true;
});

function queueMicrotask(callback) {
  requireArgs(arguments.length, 1, "Window", "queueMicrotask");
  if (!isCallable(callback)) throw new TypeError("Failed to execute 'queueMicrotask' on 'Window': parameter 1 is not of type 'Function'.");
  enqueue(() => {
    try { callback(); } catch (e) { ev.reportError(e); }
  });
}

// requestAnimationFrame: 렌더링이 없으므로 16ms 간격의 프레임 task가 콜백 목록을 한 번씩 비운다(HTML 8.1.7.3의 최소 모형).
let frameId = 0;
let frameCallbacks = new Map();
let runningBatch = null; // 지금 실행 중인 프레임의 콜백 목록(같은 프레임의 뒤쪽 콜백을 취소할 수 있어야 한다)
let frameTimer = 0;
function runFrame() {
  frameTimer = 0;
  const batch = frameCallbacks;
  frameCallbacks = new Map();
  runningBatch = batch;
  const now = op_tl_now();
  try {
    // Map 순회는 아직 지나가지 않은 항목의 삭제를 반영한다: 앞 콜백이 취소한 뒤쪽 콜백은 실행하지 않는다
    for (const cb of batch.values()) {
      try { cb(now); } catch (e) { ev.reportError(e); }
    }
  } finally {
    runningBatch = null;
  }
}
function requestAnimationFrame(callback) {
  requireArgs(arguments.length, 1, "Window", "requestAnimationFrame");
  if (!isCallable(callback)) throw new TypeError("Failed to execute 'requestAnimationFrame' on 'Window': The callback provided as parameter 1 is not a function.");
  const id = ++frameId;
  frameCallbacks.set(id, callback);
  if (frameTimer === 0) {
    const now = op_tl_now();
    frameTimer = setTimeout(runFrame, 16 - (now % 16));
  }
  return id;
}
function cancelAnimationFrame(id) {
  const n = Number(id);
  frameCallbacks.delete(n);
  if (runningBatch !== null) runningBatch.delete(n);
}

// ---- console

function fmt(v) {
  switch (typeof v) {
    case "string": return v;
    case "function": return `[Function${v.name ? ": " + v.name : ""}]`;
    case "symbol": return v.toString();
    case "bigint": return `${v}n`;
    case "object":
      if (v === null) return "null";
      if (v instanceof Error) return v.stack || `${v.name}: ${v.message}`;
      try { return JSON.stringify(v); } catch (_) { return Object.prototype.toString.call(v); }
    default: return String(v);
  }
}
function log(level) {
  return function (...args) {
    op_tl_console(level, args.map(fmt).join(" "));
  };
}
const consoleObject = {
  log: log("log"), info: log("info"), debug: log("debug"), warn: log("warn"), error: log("error"), trace: log("trace"),
  dir: log("log"), table: log("log"),
  assert(cond, ...args) { if (!cond) op_tl_console("error", "Assertion failed" + (args.length ? ": " + args.map(fmt).join(" ") : "")); },
  clear() {},
};
defProp(consoleObject, Symbol.toStringTag, { value: "console", configurable: true });

// ---- performance·navigator·crypto

// 시작 스냅샷에 들어가는 모듈이므로 평가 시각을 박아 두지 않는다. 세션이 시작될 때 `init()`이 정한다.
let timeOrigin = 0;
class Performance extends EventTarget {
  now() { return op_tl_now(); }
  get timeOrigin() { return timeOrigin; }
  toJSON() { return { timeOrigin }; }
}
iface(Performance);
misc.installPerformance(Performance);

class Navigator {
  get userAgent() { return "TabRippleLight/1.0"; }
  get appName() { return "Netscape"; }
  get appVersion() { return "1.0 (TabRippleLight)"; }
  get platform() { return ""; }
  get vendor() { return ""; }
  get language() { return "en-US"; }
  get languages() { return freeze(["en-US", "en"]); }
  get webdriver() { return true; }
  get onLine() { return true; }
  get hardwareConcurrency() { return 1; }
  get cookieEnabled() { return true; }
}
iface(Navigator);

function randomBytes(n) {
  return new Uint8Array(op_tl_random(n));
}
class Crypto {
  getRandomValues(array) {
    requireArgs(arguments.length, 1, "Crypto", "getRandomValues");
    if (!ArrayBuffer.isView(array) || array instanceof DataView || array instanceof Float32Array || array instanceof Float64Array) {
      throw domError("TypeMismatchError", "The data argument must be an integer-type TypedArray.");
    }
    if (array.byteLength > 65536) throw domError("QuotaExceededError", "The ArrayBufferView's byte length exceeds the number of bytes of entropy available via this API (65536).");
    new Uint8Array(array.buffer, array.byteOffset, array.byteLength).set(randomBytes(array.byteLength));
    return array;
  }
  randomUUID() {
    const b = randomBytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
  }
}
iface(Crypto);

// ---- 인코딩

class TextEncoder {
  get encoding() { return "utf-8"; }
  encode(input = "") { return core.encode(toDOMString(input)); }
  encodeInto(source, destination) {
    requireArgs(arguments.length, 2, "TextEncoder", "encodeInto");
    source = toDOMString(source);
    if (!(destination instanceof Uint8Array)) throw new TypeError("Failed to execute 'encodeInto' on 'TextEncoder': parameter 2 is not of type 'Uint8Array'.");
    let read = 0;
    let written = 0;
    for (const ch of source) {
      const bytes = core.encode(ch);
      if (written + bytes.length > destination.length) break;
      destination.set(bytes, written);
      written += bytes.length;
      read += ch.length;
    }
    return { read, written };
  }
}
iface(TextEncoder);

const UTF8_LABELS = ["utf-8", "utf8", "unicode-1-1-utf-8"];
/** 끝이 아직 끝나지 않은 UTF-8 시퀀스의 바이트 수(없으면 0). 스트리밍 디코딩이 다음 조각으로 넘겨 이어 붙인다. */
function incompleteTail(b) {
  const n = b.length;
  for (let back = 1; back <= 3 && back <= n; back++) {
    const c = b[n - back];
    if ((c & 0xc0) === 0x80) continue; // 이어짐 바이트: 앞쪽에서 시작 바이트를 찾는다
    const need = c >= 0xc2 && c <= 0xdf ? 2 : c >= 0xe0 && c <= 0xef ? 3 : c >= 0xf0 && c <= 0xf4 ? 4 : 0;
    if (need === 0 || need <= back) return 0; // 시작 바이트가 아니거나 시퀀스가 이미 끝났다
    if (back >= 2) {
      // 둘째 바이트가 허용 범위를 벗어났으면 이미 잘못된 시퀀스다(기다리지 않고 대체 문자로 처리한다)
      const s = b[n - back + 1];
      const lo = c === 0xe0 ? 0xa0 : c === 0xf0 ? 0x90 : 0x80;
      const hi = c === 0xed ? 0x9f : c === 0xf4 ? 0x8f : 0xbf;
      if (s < lo || s > hi) return 0;
    }
    return back;
  }
  return 0;
}

class TextDecoder {
  #fatal; #ignoreBOM; #pending = null; #bomSeen = false;
  constructor(label = "utf-8", options = {}) {
    const l = toDOMString(label).trim().toLowerCase();
    if (!UTF8_LABELS.includes(l)) throw new RangeError(`Failed to construct 'TextDecoder': The encoding label provided ('${label}') is invalid or not supported.`);
    this.#fatal = !!options?.fatal;
    this.#ignoreBOM = !!options?.ignoreBOM;
  }
  get encoding() { return "utf-8"; }
  get fatal() { return this.#fatal; }
  get ignoreBOM() { return this.#ignoreBOM; }
  decode(input = undefined, options = undefined) {
    // 스트리밍(`{ stream: true }`): 끝에서 끝나지 않은 시퀀스는 다음 호출로 넘기고, 스트리밍이 아닌 호출이 남은 것을 비우며 상태를 되돌린다
    const stream = options !== undefined && options !== null && !!options.stream;
    let bytes = new Uint8Array(0);
    if (input !== undefined) {
      if (input instanceof ArrayBuffer || (typeof SharedArrayBuffer !== "undefined" && input instanceof SharedArrayBuffer)) bytes = new Uint8Array(input);
      else if (ArrayBuffer.isView(input)) bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
      else throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
    }
    if (this.#pending !== null) {
      const joined = new Uint8Array(this.#pending.length + bytes.length);
      joined.set(this.#pending, 0);
      joined.set(bytes, this.#pending.length);
      bytes = joined;
      this.#pending = null;
    }
    if (stream) {
      const keep = incompleteTail(bytes);
      if (keep > 0) {
        this.#pending = bytes.slice(bytes.length - keep);
        bytes = bytes.subarray(0, bytes.length - keep);
      }
    }
    // core.decode는 조각마다 맨 앞의 BOM을 걷는다. BOM 처리는 아래에서 스트림당 한 번만 하므로, BOM으로 시작하는 조각에는
    // 덤으로 BOM 하나를 앞에 붙여 core가 그것만 걷게 한다(스트림 중간의 BOM과 ignoreBOM의 BOM은 글자로 남아야 한다)
    let s;
    if (bytes.length === 0) {
      s = "";
    } else if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
      const padded = new Uint8Array(bytes.length + 3);
      padded.set([0xef, 0xbb, 0xbf], 0);
      padded.set(bytes, 3);
      s = core.decode(padded);
    } else {
      s = core.decode(bytes);
    }
    if (this.#fatal && s.includes("�")) {
      const back = core.encode(s);
      if (back.length !== bytes.length || back.some((b, i) => b !== bytes[i])) {
        this.#reset();
        throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid for encoding utf-8");
      }
    }
    // 첫 BOM만 걷는다: 조각이 여러 개여도 스트림의 맨 앞 하나뿐이다
    if (!this.#bomSeen && s.length > 0) {
      if (!this.#ignoreBOM && s.charCodeAt(0) === 0xfeff) s = s.slice(1);
      this.#bomSeen = true;
    }
    if (!stream) this.#reset();
    return s;
  }
  #reset() {
    this.#pending = null;
    this.#bomSeen = false;
  }
}
iface(TextDecoder);

const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
function btoa(data) {
  requireArgs(arguments.length, 1, "Window", "btoa");
  const s = toDOMString(data);
  let out = "";
  for (let i = 0; i < s.length; i += 3) {
    const a = s.charCodeAt(i);
    const b = i + 1 < s.length ? s.charCodeAt(i + 1) : NaN;
    const c = i + 2 < s.length ? s.charCodeAt(i + 2) : NaN;
    if (a > 255 || b > 255 || c > 255) throw domError("InvalidCharacterError", "Failed to execute 'btoa' on 'Window': The string to be encoded contains characters outside of the Latin1 range.");
    const n = (a << 16) | ((b || 0) << 8) | (c || 0);
    out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + (Number.isNaN(b) ? "=" : B64[(n >> 6) & 63]) + (Number.isNaN(c) ? "=" : B64[n & 63]);
  }
  return out;
}
function atob(data) {
  requireArgs(arguments.length, 1, "Window", "atob");
  let s = toDOMString(data).replace(/[\t\n\f\r ]+/g, "");
  if (s.length % 4 === 0) s = s.replace(/==?$/, "");
  if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) throw domError("InvalidCharacterError", "Failed to execute 'atob' on 'Window': The string to be decoded is not correctly encoded.");
  let out = "";
  let buf = 0;
  let bits = 0;
  for (const ch of s) {
    buf = (buf << 6) | B64.indexOf(ch);
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out += String.fromCharCode((buf >> bits) & 255);
    }
  }
  return out;
}

function structuredClone(value, options = undefined) {
  requireArgs(arguments.length, 1, "Window", "structuredClone");
  try {
    return core.structuredClone(value);
  } catch (e) {
    throw domError("DataCloneError", e && e.message ? e.message : "The object could not be cloned.");
  }
}

// ---- 문서 수명 주기(로더가 부른다)

/**
 * "interactive"는 readystatechange(단계 0) 다음 DOMContentLoaded(단계 1), "complete"는 readystatechange(단계 0) 다음 window load(단계 1).
 * 단계마다 따로 불리고 Rust가 단계 사이에 microtask checkpoint를 한다: 앞 이벤트의 리스너가 건 Promise 작업은 다음 이벤트보다 먼저 돈다.
 */
function lifecycle(step, phase) {
  const doc = reg.wrap(reg.ROOT);
  // 파서가 마지막으로 만든 custom element 후보를 문서 이벤트 전에 upgrade한다
  if (step === "interactive" && phase === 0) custom.scan(doc);
  if (step === "interactive") {
    if (phase === 0) nodes.setReadyState("interactive");
    else fireTrusted(doc, new ev.Event("DOMContentLoaded", { bubbles: true }));
  } else if (step === "complete") {
    if (phase === 0) nodes.setReadyState("complete");
    // window의 load는 경로의 첫 항목이 window이지만 event.target은 document다(DOM의 legacy target override)
    else fireTrusted(globalThis, new ev.Event("load"), doc);
  }
}

// ---- 전역 속성

function getter(name, get, set) {
  defProp(globalThis, name, { get, set, configurable: true, enumerable: true });
}
function value(name, v) {
  defProp(globalThis, name, { value: v, writable: true, configurable: true, enumerable: true });
}

const performanceObject = Object.create(Performance.prototype);
registerTarget(performanceObject);
const navigatorObject = Object.create(Navigator.prototype);
const cryptoObject = Object.create(Crypto.prototype);

for (const k of ["window", "self", "top", "parent", "frames"]) getter(k, () => globalThis);
getter("document", () => reg.wrap(reg.ROOT));
getter("location", () => nav.location, (v) => { nav.location.href = v; });
getter("history", () => nav.history);
getter("navigation", () => nav.navigation);
getter("localStorage", () => store.localStorage());
getter("sessionStorage", () => store.sessionStorage());
getter("navigator", () => navigatorObject);
getter("performance", () => performanceObject);
getter("crypto", () => cryptoObject);
getter("screen", () => css.screenObject);
getter("customElements", () => custom.customElements);
getter("origin", () => op_tl_url_parse(op_tl_doc_url(), null)?.origin ?? "null");
value("name", "");
value("closed", false);
value("isSecureContext", true);
// 뷰포트는 레이아웃이 없는 읽기용 고정 모형이다(좌표를 꾸미지 않는다)
value("innerWidth", 1280);
value("innerHeight", 800);
value("outerWidth", 1280);
value("outerHeight", 800);
value("devicePixelRatio", 1);
value("scrollX", 0);
value("scrollY", 0);
value("pageXOffset", 0);
value("pageYOffset", 0);
defineEventHandlers(Window.prototype, [
  "load", "error", "unload", "beforeunload", "popstate", "hashchange", "resize", "scroll", "message", "pagehide", "pageshow",
  "online", "offline", "visibilitychange", "focus", "blur", "unhandledrejection", "rejectionhandled",
]);

expose("setTimeout", setTimeout);
expose("setInterval", setInterval);
expose("clearTimeout", clearTimer);
expose("clearInterval", clearTimer);
expose("queueMicrotask", queueMicrotask);
expose("requestAnimationFrame", requestAnimationFrame);
expose("cancelAnimationFrame", cancelAnimationFrame);
expose("reportError", (e) => ev.reportError(e));
expose("getComputedStyle", css.getComputedStyle);
expose("getSelection", misc.getSelection);
expose("matchMedia", css.matchMedia);
// 레이아웃과 스크롤 위치가 없다: 스크롤 호출은 받아 주되 아무 일도 하지 않는다
for (const name of ["scroll", "scrollTo", "scrollBy"]) expose(name, { [name]() {} }[name]);
expose("structuredClone", structuredClone);
expose("atob", atob);
expose("btoa", btoa);
expose("console", consoleObject);

for (const [name, ctor] of Object.entries({
  Window, DOMException, EventTarget, Event: ev.Event, CustomEvent: ev.CustomEvent, UIEvent: ev.UIEvent, ErrorEvent,
  PopStateEvent: ev.PopStateEvent, HashChangeEvent: ev.HashChangeEvent, AbortSignal: ev.AbortSignal, AbortController: ev.AbortController,
  NodeList: col.NodeList, HTMLCollection: col.HTMLCollection, DOMTokenList: col.DOMTokenList, NamedNodeMap: col.NamedNodeMap,
  Node: nodes.Node, CharacterData: nodes.CharacterData, Text: nodes.Text, Comment: nodes.Comment, DocumentType: nodes.DocumentType,
  DocumentFragment: nodes.DocumentFragment, ShadowRoot: nodes.ShadowRoot, Element: nodes.Element, Attr: nodes.Attr, Document: nodes.Document, HTMLDocument: nodes.HTMLDocument,
  ...INTERFACES,
  MutationObserver: obs.MutationObserver, MutationRecord: obs.MutationRecord,
  Storage: store.Storage, URL: nav.URL, URLSearchParams: nav.URLSearchParams, Location: nav.Location, History: nav.History,
  Navigation: nav.Navigation, NavigationHistoryEntry: nav.NavigationHistoryEntry,
  Performance, Navigator, Crypto, TextEncoder, TextDecoder,
  Headers: req.Headers, Request: req.Request, Response: req.Response, XMLHttpRequest: xhr.XMLHttpRequest,
  XMLHttpRequestEventTarget: xhr.XMLHttpRequestEventTarget, XMLHttpRequestUpload: xhr.XMLHttpRequestUpload, ProgressEvent: xhr.ProgressEvent,
  PromiseRejectionEvent,
  CSSStyleDeclaration: css.CSSStyleDeclaration, CSSStyleSheet: css.CSSStyleSheet, StyleSheetList: css.StyleSheetList, CSSRule: css.CSSRule, CSS: css.CSS, DOMRect: css.DOMRect, DOMRectReadOnly: css.DOMRectReadOnly,
  MediaQueryList: css.MediaQueryList, Screen: css.Screen,
  CustomElementRegistry: custom.CustomElementRegistry,
  MouseEvent: forms.MouseEvent, PointerEvent: forms.PointerEvent, KeyboardEvent: forms.KeyboardEvent, FocusEvent: forms.FocusEvent,
  InputEvent: forms.InputEvent, SubmitEvent: forms.SubmitEvent, FormData: forms.FormData, Image: forms.Image, Option: forms.Option,
  NodeFilter: misc.NodeFilter, TreeWalker: misc.TreeWalker, NodeIterator: misc.NodeIterator,
  IntersectionObserver: misc.IntersectionObserver, IntersectionObserverEntry: misc.IntersectionObserverEntry,
  ResizeObserver: misc.ResizeObserver, ResizeObserverEntry: misc.ResizeObserverEntry,
  PerformanceEntry: misc.PerformanceEntry, PerformanceMark: misc.PerformanceMark, PerformanceMeasure: misc.PerformanceMeasure,
  PerformanceObserver: misc.PerformanceObserver, Blob: blob.Blob, File: blob.File, Selection: misc.Selection,
  DOMParser: domext.DOMParser, DOMImplementation: domext.DOMImplementation, XMLSerializer: domext.XMLSerializer, Range: domext.Range, Animation: domext.Animation,
  MessageEvent: domext.MessageEvent, MessagePort: domext.MessagePort, MessageChannel: domext.MessageChannel, BroadcastChannel: domext.BroadcastChannel,
  ReadableStream: streams.ReadableStream, ReadableStreamDefaultReader: streams.ReadableStreamDefaultReader,
  ReadableStreamDefaultController: streams.ReadableStreamDefaultController, WritableStream: streams.WritableStream,
  WritableStreamDefaultWriter: streams.WritableStreamDefaultWriter, WritableStreamDefaultController: streams.WritableStreamDefaultController,
  TransformStream: streams.TransformStream, TransformStreamDefaultController: streams.TransformStreamDefaultController,
  TextDecoderStream: streams.TextDecoderStream, TextEncoderStream: streams.TextEncoderStream,
  CountQueuingStrategy: streams.CountQueuingStrategy, ByteLengthQueuingStrategy: streams.ByteLengthQueuingStrategy,
})) expose(name, ctor);
expose("postMessage", function postMessage(message, targetOrigin = "*") {
  requireArgs(arguments.length, 1, "Window", "postMessage");
  domext.windowPostMessage(globalThis, message, typeof targetOrigin === "object" && targetOrigin !== null ? targetOrigin.targetOrigin ?? "*" : toDOMString(targetOrigin));
});
defProp(nav.URL, "createObjectURL", { value: domext.createObjectURL, writable: true, configurable: true, enumerable: true });
defProp(nav.URL, "revokeObjectURL", { value: domext.revokeObjectURL, writable: true, configurable: true, enumerable: true });
expose("fetch", req.fetch);

// ---- Rust가 부르는 진입점(한 번 꺼낸 뒤 전역에서 지운다)

defProp(globalThis, "__tl_entry", {
  value: freeze({
    // 세션이 시작될 때 한 번 부른다. 스냅샷에서 되살린 환경에 이 문서·이 시각의 상태를 채운다(스냅샷에는 페이지 데이터가 없다).
    init() {
      timeOrigin = Date.now();
      bindWindow();
      nav.initHistory();
      hideDenoNamespace();
    },
    timerFire,
    taskRun: nav.runTask,
    regroup: reg.regroup,
    live: reg.liveDetached,
    stats: reg.stats,
    lifecycle,
    execScript: scripts.execScript,
    scriptEvent: scripts.scriptEvent,
    reportMessage: scripts.reportMessage,
    document: () => reg.wrap(reg.ROOT),
    formState: liveFormState,
    linkSheet: css.registerLinkSheet,
  }),
  configurable: true,
});

// 페이지가 deno_core 내부에 닿는 길을 막는다. 스냅샷에서 되살린 런타임은 시작할 때 `Deno.core`에서 자기 콜백을 읽으므로,
// 이 일은 모듈을 평가할 때가 아니라 되살린 뒤(`init`)에 한다. 소스를 평가해 시작해도 같은 순서로 `init`에서 한다.
function hideDenoNamespace() {
  try {
    delete globalThis.Deno;
  } catch (_) {
    /* 지울 수 없으면 아래에서 가린다 */
  }
  if ("Deno" in globalThis) defProp(globalThis, "Deno", { value: undefined, configurable: true });
}
void illegal;
