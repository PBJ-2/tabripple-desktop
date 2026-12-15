// EventTarget·Event·AbortSignal. 근거: WHATWG DOM 2.1~2.9(Event, EventTarget, "dispatch", "inner invoke"),
// 3(AbortController·AbortSignal). 리스너는 대상 wrapper 안의 비공개 저장소에만 있으므로(설계 3.2 (d))
// 분리된 노드와 클로저의 순환은 JS 힙 안에서만 이어져 V8이 회수한다.
import { op_tl_now, op_tl_script_error, op_tl_trip } from "ext:core/ops";
import {
  domError, illegal, toDOMString, toBoolean, toDouble, requireArgs, isCallable, isObject, iface, constants,
  INTERNAL, defProp, apply,
} from "ext:tl/00_idl.js";

const kPath = Symbol("path");
const MAX_DISPATCH_DEPTH = 256;
let dispatchDepth = 0;

// ---- 오류 보고(HTML 8.1.5.5 "report an exception")

let reportHook = null;
function setReportHook(fn) {
  reportHook = fn;
}
function reportError(e) {
  if (reportHook) {
    try { reportHook(e); return; } catch (_) { /* 보고 중 오류는 삼킨다 */ }
  }
  try { op_tl_script_error(String(e && e.message !== undefined ? e.message : e), String((e && e.stack) || "")); } catch (_) { /* */ }
}

// ---- Event

let evState;

class Event {
  #type; #target = null; #current = null; #phase = 0; #bubbles; #cancelable; #composed; #canceled = false;
  #stopProp = false; #stopImm = false; #dispatching = false; #initialized = true; #inPassive = false;
  #path = []; #time; #trusted = false;
  constructor(type, init = {}) {
    requireArgs(arguments.length, 1, "Event", "constructor");
    if (init !== undefined && init !== null && !isObject(init)) throw new TypeError("Failed to construct 'Event': The provided value is not of type 'EventInit'.");
    this.#type = toDOMString(type);
    this.#bubbles = toBoolean(init?.bubbles);
    this.#cancelable = toBoolean(init?.cancelable);
    this.#composed = toBoolean(init?.composed);
    this.#time = op_tl_now();
    // isTrusted는 LegacyUnforgeable: 인스턴스의 접근자이며 페이지가 바꿀 수 없다
    defProp(this, "isTrusted", { get: () => this.#trusted, enumerable: true, configurable: false });
  }
  get type() { return Event.#b(this).#type; }
  get target() { return Event.#b(this).#target; }
  get srcElement() { return Event.#b(this).#target; }
  get currentTarget() { return Event.#b(this).#current; }
  get eventPhase() { return Event.#b(this).#phase; }
  get bubbles() { return Event.#b(this).#bubbles; }
  get cancelable() { return Event.#b(this).#cancelable; }
  get composed() { return Event.#b(this).#composed; }
  get defaultPrevented() { return Event.#b(this).#canceled; }
  get returnValue() { return !Event.#b(this).#canceled; }
  set returnValue(v) { if (!toBoolean(v)) Event.#b(this).#cancel(); }
  get timeStamp() { return Event.#b(this).#time; }
  get cancelBubble() { return Event.#b(this).#stopProp; }
  set cancelBubble(v) { if (toBoolean(v)) Event.#b(this).#stopProp = true; }
  composedPath() { const e = Event.#b(this); return e.#dispatching ? composedPathOf(e.#path, e.#current) : []; }
  stopPropagation() { Event.#b(this).#stopProp = true; }
  stopImmediatePropagation() { const e = Event.#b(this); e.#stopProp = true; e.#stopImm = true; }
  preventDefault() { Event.#b(this).#cancel(); }
  initEvent(type, bubbles = false, cancelable = false) {
    const e = Event.#b(this);
    requireArgs(arguments.length, 1, "Event", "initEvent");
    if (e.#dispatching) return;
    e.#initialized = true; e.#stopProp = false; e.#stopImm = false; e.#canceled = false; e.#target = null;
    e.#type = toDOMString(type); e.#bubbles = toBoolean(bubbles); e.#cancelable = toBoolean(cancelable);
  }
  #cancel() {
    if (this.#cancelable && !this.#inPassive) this.#canceled = true;
  }
  static #b(o) {
    if (!(#type in o)) throw illegal();
    return o;
  }
  // 내부 접근(디스패치 알고리즘이 쓴다). 페이지에는 노출되지 않는 클래스 정적 블록 안의 함수다.
  static {
    evState = {
      // `target`은 DOM의 "legacy target override"가 있을 때만 경로의 첫 칸의 shadow-adjusted target과 다르다(window의 load 이벤트는 target이 document)
      begin(e, path, target) {
        if (e.#dispatching || !e.#initialized) throw domError("InvalidStateError", "The event is already being dispatched.");
        e.#dispatching = true; e.#path = path; e.#target = target;
      },
      // 칸을 부르기 전에 단계, currentTarget, 그리고 이 칸에서 보이는 target(DOM "invoke"의 1단계: shadow 경계를 넘을 때마다 다시 겨냥한 값)을 정한다
      phase(e, p, cur, target) { e.#phase = p; e.#current = cur; e.#target = target; },
      // `clearTargets`: 경로가 shadow tree 안에서 끝났으면(shadow 밖으로 나가지 못했다) 끝난 뒤 target을 비운다(DOM "dispatch"의 끝)
      end(e, clearTargets) {
        e.#dispatching = false; e.#phase = 0; e.#current = null; e.#path = []; e.#stopProp = false; e.#stopImm = false; e.#inPassive = false;
        if (clearTargets) e.#target = null;
        return !e.#canceled;
      },
      stopped: (e) => e.#stopProp,
      stoppedNow: (e) => e.#stopImm,
      type: (e) => e.#type,
      bubbles: (e) => e.#bubbles,
      passive: (e, v) => { e.#inPassive = v; },
      isEvent: (o) => isObject(o) && #type in o,
      trust: (e) => { e.#trusted = true; },
    };
  }
}
constants(Event, { NONE: 0, CAPTURING_PHASE: 1, AT_TARGET: 2, BUBBLING_PHASE: 3 });
iface(Event);

class CustomEvent extends Event {
  #detail;
  constructor(type, init = {}) {
    super(type, init);
    this.#detail = init?.detail === undefined ? null : init.detail;
  }
  get detail() { return this.#detail; }
  initCustomEvent(type, bubbles = false, cancelable = false, detail = null) {
    this.initEvent(type, bubbles, cancelable);
    this.#detail = detail;
  }
}
iface(CustomEvent);

class UIEvent extends Event {
  #view; #detail;
  constructor(type, init = {}) {
    super(type, init);
    this.#view = init?.view ?? null;
    this.#detail = init?.detail ? Number(init.detail) : 0;
  }
  get view() { return this.#view; }
  get detail() { return this.#detail; }
}
iface(UIEvent);

class ErrorEvent extends Event {
  #message; #filename; #lineno; #colno; #error;
  constructor(type, init = {}) {
    super(type, init);
    this.#message = init?.message === undefined ? "" : toDOMString(init.message);
    this.#filename = init?.filename === undefined ? "" : toDOMString(init.filename);
    this.#lineno = init?.lineno >>> 0;
    this.#colno = init?.colno >>> 0;
    this.#error = init?.error;
  }
  get message() { return this.#message; }
  get filename() { return this.#filename; }
  get lineno() { return this.#lineno; }
  get colno() { return this.#colno; }
  get error() { return this.#error; }
}
iface(ErrorEvent);

class PopStateEvent extends Event {
  #state;
  constructor(type, init = {}) {
    super(type, init);
    this.#state = init?.state === undefined ? null : init.state;
  }
  get state() { return this.#state; }
}
iface(PopStateEvent);

class HashChangeEvent extends Event {
  #oldURL; #newURL;
  constructor(type, init = {}) {
    super(type, init);
    this.#oldURL = init?.oldURL === undefined ? "" : toDOMString(init.oldURL);
    this.#newURL = init?.newURL === undefined ? "" : toDOMString(init.newURL);
  }
  get oldURL() { return this.#oldURL; }
  get newURL() { return this.#newURL; }
}
iface(HashChangeEvent);

// ---- EventTarget

function flattenOptions(options) {
  if (typeof options === "boolean") return { capture: options, once: false, passive: undefined, signal: undefined };
  if (options === undefined || options === null) return { capture: false, once: false, passive: undefined, signal: undefined };
  if (!isObject(options)) return { capture: !!options, once: false, passive: undefined, signal: undefined };
  const signal = options.signal;
  if (signal !== undefined && !(AbortSignal.isSignal(signal))) throw new TypeError("Failed to execute 'addEventListener' on 'EventTarget': Failed to read the 'signal' property from 'AddEventListenerOptions': Failed to convert value to 'AbortSignal'.");
  return { capture: toBoolean(options.capture), once: toBoolean(options.once), passive: options.passive === undefined ? undefined : toBoolean(options.passive), signal };
}

// 대상별 상태는 비공개 필드가 아니라 WeakMap에 둔다: 전역 객체(window)도 같은 방식으로 이벤트 대상이 되어야 하기 때문이다.
const targets = new WeakMap(); // 대상 -> { l: Map<type, 기록 배열> | null, handlers: Map<name, {value}> | null }
// 리스너가 하나도 없는 대상은 WeakMap 항목을 만들지 않는다(노드 wrapper마다 상태 객체를 달지 않으려는 것이다).
const EMPTY = Object.freeze({ l: null, handlers: null });
let isBranded;
function targetState(o, create = false) {
  // WebIDL: [Global] 인터페이스의 연산을 this 없이 부르면(`addEventListener(...)`) 전역 객체가 this다
  if (o === undefined || o === null) o = globalThis;
  if (!isObject(o)) throw illegal();
  let s = targets.get(o);
  if (s === undefined) {
    if (!isBranded(o)) throw illegal();
    if (!create) return EMPTY;
    s = { l: null, handlers: null };
    targets.set(o, s);
  }
  return s;
}
/** EventTarget 클래스로 만들어지지 않은 객체(전역 객체 등)를 이벤트 대상으로 등록한다. */
function registerTarget(o) {
  if (!targets.has(o)) targets.set(o, { l: null, handlers: null });
}
/** 대상에 살아 있는 abort 리스너(또는 함수가 걸린 onabort 핸들러)가 있는가. */
function hasAbortListener(o) {
  const list = targets.get(o)?.l?.get("abort");
  return list !== undefined && list.some((r) => !r.removed && (r.handler === null || isCallable(r.handler.value)));
}
// `slotchange` 리스너가 처음 생기면 18_shadow.js가 알림을 계산하기 시작한다(리스너가 하나도 없으면 슬롯 배정을 비교하지 않는다)
let slotchangeHook = null;
function setSlotchangeHook(f) {
  slotchangeHook = f;
}
function addRec(st, type, rec, dedupe, owner) {
  if (rec.signal && rec.signal.aborted) return;
  if (type === "slotchange" && slotchangeHook !== null) slotchangeHook();
  st.l ??= new Map();
  let list = st.l.get(type);
  if (!list) st.l.set(type, (list = []));
  if (dedupe) {
    for (const r of list) if (r.callback === rec.callback && r.capture === rec.capture && r.handler === null) return;
  }
  list.push(rec);
  if (rec.signal) {
    // DOM "abort algorithms": 신호가 끊길 때 이벤트를 보내기 전에 내부에서 리스너를 지운다. 공개 abort 리스너가 아니므로
    // 페이지의 abort 리스너(stopImmediatePropagation 포함)가 이 정리를 막지 못하고, 리스너가 지워지면 항목도 함께 버린다.
    // 대상은 약하게 쥔다(신호가 알고리즘으로 대상까지 붙잡지 않게)
    const ownerRef = new WeakRef(owner);
    rec.abortAlgo = () => {
      rec.removed = true;
      const i = list.indexOf(rec);
      if (i >= 0) list.splice(i, 1);
      if (type === "abort") signalInternals.sync(ownerRef.deref());
    };
    signalInternals.add(rec.signal, rec.abortAlgo);
  }
}
/** 리스너 기록을 목록에서 뺀다. 신호에 묶인 기록은 신호가 쥔 abort 알고리즘 항목도 버린다(콜백을 붙잡지 않게). */
function dropRec(list, i, owner, type) {
  const r = list[i];
  r.removed = true;
  list.splice(i, 1);
  if (r.abortAlgo) {
    signalInternals.remove(r.signal, r.abortAlgo);
    r.abortAlgo = null;
  }
  // 마지막 abort 리스너가 빠졌으면 의존 신호를 붙잡아 둘 근거가 사라진다
  if (type === "abort") signalInternals.sync(owner);
}
let signalInternals;
let handlerSlots;
class EventTarget {
  #brand = true;
  static { isBranded = (o) => #brand in o; }
  addEventListener(type, callback, options = undefined) {
    const t = targetState(this, true);
    requireArgs(arguments.length, 2, "EventTarget", "addEventListener");
    type = toDOMString(type);
    if (callback === null || callback === undefined) return;
    if (!isObject(callback)) throw new TypeError("Failed to execute 'addEventListener' on 'EventTarget': parameter 2 is not of type 'Object'.");
    const o = flattenOptions(options);
    addRec(t, type, { callback, capture: o.capture, once: o.once, passive: o.passive, signal: o.signal, removed: false, handler: null }, true, this);
    if (type === "abort") signalInternals.sync(this);
  }
  removeEventListener(type, callback, options = undefined) {
    const t = targetState(this);
    requireArgs(arguments.length, 2, "EventTarget", "removeEventListener");
    type = toDOMString(type);
    if (callback === null || callback === undefined) return;
    const capture = flattenOptions(options).capture;
    const list = t.l?.get(type);
    if (!list) return;
    for (let i = 0; i < list.length; i++) {
      const r = list[i];
      if (r.callback === callback && r.capture === capture && r.handler === null) {
        dropRec(list, i, this, type);
        return;
      }
    }
  }
  dispatchEvent(event) {
    targetState(this);
    if (!evState.isEvent(event)) throw new TypeError("Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.");
    return dispatchOn(this ?? globalThis, event);
  }
  [kPath](event) {
    return [pathEntry(this, this)];
  }
}

/**
 * 이벤트 경로의 한 칸(DOM "event path"의 struct). `adjusted`는 이 칸에서의 shadow-adjusted target이고, 같은 트리 안의 칸은 null이다.
 * `rootClosed`는 닫힌 shadow root이고 `slotClosed`는 닫힌 트리 안의 슬롯이다(composedPath가 이 표지로 닫힌 트리의 안을 가린다).
 */
function pathEntry(node, adjusted, rootClosed = false, slotClosed = false) {
  return { node, adjusted, rootClosed, slotClosed };
}

/**
 * DOM "composedPath": 지금 listener가 도는 칸(currentTarget)에서 보이는 경로. 닫힌 shadow tree 안쪽의 칸은 그 트리 밖의 listener에게 숨기고,
 * 열린 쪽은 그대로 보인다. 숨김 수준을 세는 방식은 표준의 단계 그대로다.
 */
function composedPathOf(path, current) {
  const out = [];
  if (path.length === 0) return out;
  out.push(current);
  let currentIndex = 0;
  let currentHidden = 0;
  for (let i = path.length - 1; i >= 0; i--) {
    if (path[i].rootClosed) currentHidden++;
    if (path[i].node === current) { currentIndex = i; break; }
    if (path[i].slotClosed) currentHidden--;
  }
  const currentLevel = currentHidden;
  let level = currentLevel;
  let max = currentLevel;
  for (let i = currentIndex - 1; i >= 0; i--) {
    if (path[i].rootClosed) level++;
    if (level <= max) out.unshift(path[i].node);
    if (path[i].slotClosed) level--;
    if (level < max) max = level;
  }
  level = currentLevel;
  max = currentLevel;
  for (let i = currentIndex + 1; i < path.length; i++) {
    if (path[i].slotClosed) level++;
    if (level <= max) out.push(path[i].node);
    if (path[i].rootClosed) level--;
    if (level < max) max = level;
  }
  return out;
}

/** DOM "dispatch": 경로를 만들고 캡처·대상·버블 순으로 리스너를 부른다. */
function dispatchOn(self, event, targetOverride) {
    if (dispatchDepth >= MAX_DISPATCH_DEPTH) {
      op_tl_trip(0);
      throw domError("InvalidStateError", "Event dispatch nested too deeply.");
    }
    const path = self[kPath](event);
    if (targetOverride !== undefined) path[0] = pathEntry(path[0].node, targetOverride, path[0].rootClosed, path[0].slotClosed);
    // 칸마다 보이는 target: 그 칸이나 그 앞(대상 쪽)에서 가장 가까운 shadow-adjusted target
    const seen = new Array(path.length);
    let last = null;
    for (let i = 0; i < path.length; i++) {
      if (path[i].adjusted !== null) last = path[i].adjusted;
      seen[i] = last;
    }
    evState.begin(event, path, seen[0]);
    dispatchDepth++;
    try {
      const type = evState.type(event);
      for (let i = path.length - 1; i >= 0; i--) {
        const cur = path[i];
        evState.phase(event, cur.adjusted !== null ? 2 : 1, cur.node, seen[i]);
        invoke(cur.node, event, type, true);
        if (evState.stopped(event)) break;
      }
      if (!evState.stopped(event)) {
        for (let i = 0; i < path.length; i++) {
          const cur = path[i];
          if (cur.adjusted === null && !evState.bubbles(event)) continue;
          evState.phase(event, cur.adjusted !== null ? 2 : 3, cur.node, seen[i]);
          invoke(cur.node, event, type, false);
          if (evState.stopped(event)) break;
        }
      }
    } finally {
      dispatchDepth--;
    }
    return evState.end(event, path.clearTargets === true);
  }
function invoke(target, event, type, capturing) {
    const list = targets.get(target)?.l?.get(type);
    if (!list || list.length === 0) return;
    for (const r of list.slice()) {
      if (r.removed || r.capture !== capturing) continue;
      if (r.once) {
        const i = list.indexOf(r);
        if (i >= 0) dropRec(list, i, target, type);
        else r.removed = true;
      }
      const cb = r.callback;
      evState.passive(event, r.passive === true || (r.passive === undefined && isPassiveDefault(target, type)));
      try {
        if (r.handler !== null) {
          // 이벤트 핸들러 IDL 속성: 현재 값이 함수일 때만 부른다
          const fn = r.handler.value;
          if (isCallable(fn)) {
            if (type === "error" && ErrorEvent.prototype.isPrototypeOf(event) && isWindowLike(target)) {
              const res = apply(fn, target, [event.message, event.filename, event.lineno, event.colno, event.error]);
              if (res === true) event.preventDefault();
            } else {
              const res = apply(fn, target, [event]);
              if (res === false && type !== "beforeunload") event.preventDefault();
            }
          }
        } else if (isCallable(cb)) {
          apply(cb, target, [event]);
        } else {
          const h = cb.handleEvent;
          if (isCallable(h)) apply(h, cb, [event]);
        }
      } catch (e) {
        reportError(e);
      }
      evState.passive(event, false);
      if (evState.stoppedNow(event)) return;
    }
  }
// 이벤트 핸들러 IDL 속성 저장소
handlerSlots = {
  get(o, name) { return targetState(o).handlers?.get(name)?.value ?? null; },
  set(o, name, value) {
    const st = targetState(o, true);
    st.handlers ??= new Map();
    let rec = st.handlers.get(name);
    const v = isCallable(value) ? value : null;
    if (!rec) {
      if (v === null) return;
      rec = { value: v };
      st.handlers.set(name, rec);
      addRec(st, name, { callback: null, capture: false, once: false, passive: undefined, signal: undefined, removed: false, handler: rec }, false, o);
      if (name === "abort") signalInternals.sync(o);
    } else {
      rec.value = v;
      if (name === "abort") signalInternals.sync(o);
    }
  },
};
iface(EventTarget);

function isPassiveDefault(target, type) {
  return isWindowLike(target) && (type === "touchstart" || type === "touchmove" || type === "wheel" || type === "mousewheel");
}
let windowObject = null;
function isWindowLike(t) {
  return t === windowObject;
}
function setWindowObject(w) {
  windowObject = w;
}

/** `on<name>` 이벤트 핸들러 속성을 프로토타입에 정의한다(HTML 8.1.8.1). */
function defineEventHandlers(proto, names) {
  for (const name of names) {
    defProp(proto, "on" + name, {
      get() { return handlerSlots.get(this, name); },
      set(v) { handlerSlots.set(this, name, v); },
      enumerable: true, configurable: true,
    });
  }
}

/** `target`에 `types` 중 하나의 리스너(이벤트 핸들러 속성 포함)가 하나라도 등록돼 있는가(XHR의 "upload listener flag"). */
function hasListeners(target, types) {
  const t = targetState(target);
  if (t.l === null || t.l === undefined) return false;
  for (const ty of types) {
    const list = t.l.get(ty);
    if (list === undefined) continue;
    for (const r of list) {
      // 값이 null인 이벤트 핸들러 속성은 비활성이다(HTML "event handler"의 activate/deactivate): 리스너로 세지 않는다
      if (r.removed) continue;
      if (r.handler !== null && r.handler.value === null) continue;
      return true;
    }
  }
  return false;
}

/** 내부에서 신뢰된 이벤트를 만들어 보낸다(`isTrusted`가 참). `targetOverride`는 DOM의 legacy target override다. */
function fireTrusted(target, event, targetOverride = undefined) {
  evState.trust(event);
  targetState(target);
  return dispatchOn(target, event, targetOverride);
}

// ---- AbortController / AbortSignal (DOM 3)

// AbortSignal.any의 의존 그래프(DOM "create a dependent abort signal"): 의존 신호의 원본(source)은 항상 의존 신호가 아닌 신호로
// 납작하게 만든다. 그래서 any(any(x))의 바깥 신호는 x에 직접 매달리고, 가운데 신호가 GC로 사라져도 전달이 끊기지 않는다.
//   #deps    원본 -> 의존 신호(WeakRef): 아무도 쥐지 않은 의존 신호는 원본이 붙잡지 않는다
//   #sources 의존 신호 -> 원본(WeakRef): 의존 신호가 다른 원본으로 끊길 때 자기를 원본의 #pinned에서 빼는 데 쓴다
//   #pinned  원본 -> abort 리스너·알고리즘이 있는 의존 신호(강한 참조): DOM은 원본이 살아 있고 의존 신호에 abort 리스너나
//            알고리즘이 있으면 그 신호를 수집하지 말라고 한다(`any([x]).onabort = f`만 남겨도 f가 불려야 한다)
class AbortSignal extends EventTarget {
  #aborted = false; #reason = undefined; #deps = null; #algos = null; #dependent = false; #sources = null; #pinned = null; #pinnedAtSources = false;
  constructor(token) {
    if (token !== INTERNAL) throw new TypeError("Illegal constructor");
    super();
  }
  get aborted() { return AbortSignal.#b(this).#aborted; }
  get reason() { return AbortSignal.#b(this).#reason; }
  throwIfAborted() { const s = AbortSignal.#b(this); if (s.#aborted) throw s.#reason; }
  static abort(reason = undefined) {
    const s = new AbortSignal(INTERNAL);
    s.#aborted = true;
    s.#reason = reason === undefined ? domError("AbortError", "signal is aborted without reason") : reason;
    return s;
  }
  static timeout(ms) {
    const s = new AbortSignal(INTERNAL);
    scheduleOnce(() => s.#fire(domError("TimeoutError", "signal timed out")), toDouble(ms));
    return s;
  }
  static any(signals) {
    const s = new AbortSignal(INTERNAL);
    const list = Array.from(signals);
    for (const x of list) {
      if (x.aborted) { s.#aborted = true; s.#reason = x.reason; return s; }
    }
    // DOM "create a dependent abort signal": 입력이 의존 신호면 그 신호의 원본으로 갈음해 의존 신호가 아닌 원본만 모은다
    const sources = new Set();
    for (const x of list) {
      if (!x.#dependent) {
        sources.add(x);
      } else if (x.#sources !== null) {
        for (const ref of x.#sources) {
          const src = ref.deref();
          if (src !== undefined) sources.add(src);
        }
      }
    }
    s.#dependent = true;
    s.#sources = [];
    // 의존 신호는 약하게 쥔다: 합성 신호를 아무도 쥐고 있지 않으면 원본 신호가 그것을 붙잡지 않는다
    for (const src of sources) {
      (src.#deps ??= new Set()).add(new WeakRef(s));
      s.#sources.push(new WeakRef(src));
    }
    return s;
  }
  /** 의존 신호에 abort 리스너·알고리즘이 생기면 원본이 살아 있는 동안 그 신호를 붙잡는다. */
  #pin() {
    if (!this.#dependent || this.#aborted || this.#pinnedAtSources) return;
    this.#pinnedAtSources = true;
    for (const ref of this.#sources) {
      const src = ref.deref();
      if (src !== undefined) (src.#pinned ??= new Set()).add(this);
    }
  }
  /** 알고리즘이나 살아 있는 abort 리스너가 하나라도 있으면 붙잡고, 모두 사라지면 놓는다. */
  #sync() {
    if (!this.#dependent || this.#aborted) return;
    if ((this.#algos !== null && this.#algos.size > 0) || hasAbortListener(this)) this.#pin();
    else this.#unpin();
  }
  #unpin() {
    if (!this.#pinnedAtSources) return;
    this.#pinnedAtSources = false;
    for (const ref of this.#sources) ref.deref()?.#pinned?.delete(this);
  }
  static isSignal(o) { return isObject(o) && #aborted in o; }
  static create() { return new AbortSignal(INTERNAL); }
  static fire(s, reason) { s.#fire(reason); }
  #fire(reason) {
    if (this.#aborted) return;
    this.#aborted = true;
    this.#reason = reason === undefined ? domError("AbortError", "signal is aborted without reason") : reason;
    // DOM "signal abort": 의존 신호의 aborted·reason을 먼저 모두 정하고(원본의 abort 이벤트가 도는 동안 이미 aborted다),
    // 원본의 알고리즘 -> abort 이벤트를 돌린 뒤 의존 신호마다 같은 단계를 돈다
    const deps = this.#deps;
    this.#deps = null;
    this.#pinned = null;
    const toRun = [this];
    if (deps !== null) {
      for (const ref of deps) {
        const d = ref.deref();
        if (d !== undefined && !d.#aborted) {
          d.#aborted = true;
          d.#reason = this.#reason;
          toRun.push(d);
        }
      }
    }
    for (const s of toRun) s.#runAbortSteps();
  }
  #runAbortSteps() {
    this.#unpin();
    const algos = this.#algos;
    this.#algos = null;
    if (algos !== null) for (const fn of algos) { try { fn(); } catch (e) { reportError(e); } }
    fireTrusted(this, new Event("abort"));
  }
  static {
    signalInternals = {
      add(s, fn) {
        const x = AbortSignal.#b(s);
        (x.#algos ??= new Set()).add(fn);
        x.#pin();
      },
      remove(s, fn) { s.#algos?.delete(fn); s.#sync(); },
      /** abort 리스너·onabort 핸들러·알고리즘이 바뀐 대상이 신호이면 붙잡아 둘 근거가 아직 있는지 다시 따진다. */
      sync(o) { if (isObject(o) && #aborted in o) o.#sync(); },
    };
  }
  static #b(o) {
    if (!(#aborted in o)) throw illegal();
    return o;
  }
}
defineEventHandlers(AbortSignal.prototype, ["abort"]);
iface(AbortSignal);

class AbortController {
  #signal = AbortSignal.create();
  get signal() { return this.#signal; }
  abort(reason = undefined) { AbortSignal.fire(this.#signal, reason); }
}
iface(AbortController);

// timers.js가 채우는 한 번짜리 예약(AbortSignal.timeout이 쓴다)
let scheduleOnce = (fn, ms) => { throw new Error("timers not ready"); };
function setScheduler(fn) {
  scheduleOnce = fn;
}
/** 다른 모듈이 쓰는 한 번짜리 예약(관찰자 전달 등). 같은 타이머 표를 지나므로 settle 판정과 한도가 그대로 적용된다. */
function later(fn, ms) {
  return scheduleOnce(fn, ms);
}

export {
  later, kPath, pathEntry, EventTarget, Event, CustomEvent, UIEvent, ErrorEvent, PopStateEvent, HashChangeEvent, AbortSignal, AbortController,
  defineEventHandlers, fireTrusted, hasListeners, registerTarget, reportError, setReportHook, setWindowObject, setScheduler, setSlotchangeHook,
};
