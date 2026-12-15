// Custom elements. 근거: WHATWG HTML 4.13(custom elements: 이름 규칙, define, upgrade, 반응 콜백, whenDefined).
// 지원하는 것: 이름 규칙 검사, define(생성자·observedAttributes·네 가지 콜백 읽기), 이미 문서에 있는 요소의 upgrade(shadow tree 안 포함), createElement와 `new`로 만드는 요소,
// 삽입·제거 시 connectedCallback·disconnectedCallback, 관찰한 속성의 attributeChangedCallback, whenDefined, upgrade().
// 지원하지 않는 것: customized built-in(`is`), formAssociated, 다른 문서로 옮길 때의 adoptedCallback.
// 삽입·제거·속성 변경의 반응은 [CEReactions] 경계(변경 연산 하나)마다 요소별 큐에 쌓였다가 그 경계가 끝날 때 요소 순서대로 돈다(아래 "custom element reactions").
import { op_tl_query, op_tl_is_connected, op_tl_local, op_tl_ns, op_tl_create_element, op_tl_attr_names, op_tl_attr_get } from "ext:core/ops";
import { domError, toDOMString, requireArgs, isCallable, isObject, iface, defProp } from "ext:tl/00_idl.js";
import { reportError } from "ext:tl/01_events.js";
import { ROOT, wrap, setChildHook, setAttrHook, setReactionHook } from "ext:tl/03_registry.js";
import { Document, Element, hOf } from "ext:tl/04_nodes.js";
import { HTMLElement, setCustomConstruct } from "ext:tl/05_html.js";

const RESERVED = new Set(["annotation-xml", "color-profile", "font-face", "font-face-src", "font-face-uri", "font-face-format", "font-face-name", "missing-glyph"]);

/** 4.13.? "valid custom element name": 소문자로 시작하고 하이픈을 가지며 ASCII 대문자가 없다. */
function validName(name) {
  return /^[a-z][^\sA-Z]*-[^\sA-Z]*$/u.test(name) && !RESERVED.has(name) && !/[\u0000-\u001f\u007f-\u009f"'<>=/\\&]/u.test(name);
}

const byName = new Map(); // 이름 -> 정의
const byCtor = new Map(); // 생성자 -> 정의
const waiting = new Map(); // 이름 -> [resolve]
const state = new WeakMap(); // 요소 wrapper -> { def, connected, failed }
const stack = []; // 생성 스택: upgrade가 지금 다루는 요소들
let selectorText = "";

const isConnected = (el) => op_tl_is_connected(hOf(el));

function rebuildSelector() {
  selectorText = Array.from(byName.keys(), (n) => n.replace(/[^a-z0-9_-]/g, (c) => `\\${c}`)).join(",");
}

/** 정의가 있는 요소 후보: `root`의 후손(과 자신)에서 이름이 등록된 것. */
function candidates(root) {
  if (byName.size === 0) return [];
  const out = [];
  const h = hOf(root);
  if (root.nodeType === 1 && op_tl_ns(h) === 0 && byName.has(op_tl_local(h))) out.push(root);
  // mode 4: shadow-including 후손. shadow tree 안의 요소도 upgrade 대상이다(HTML "upgrade candidates"는 shadow-including 순서)
  for (const x of op_tl_query(h, selectorText, 4)) out.push(wrap(x));
  return out;
}

function callback(el, name, args) {
  const fn = state.get(el)?.def.callbacks[name];
  if (fn === undefined) return;
  try {
    Reflect.apply(fn, el, args);
  } catch (e) {
    reportError(e);
  }
}

/** 4.13.? "upgrade an element": 같은 wrapper에서 생성자를 돌려 객체를 그 요소로 만든다. */
function upgrade(el) {
  if (state.has(el)) return;
  const h = hOf(el);
  if (op_tl_ns(h) !== 0) return;
  const def = byName.get(op_tl_local(h));
  if (def === undefined) return;
  const rec = { def, connected: false, failed: false };
  state.set(el, rec);
  stack.push(el);
  try {
    const result = Reflect.construct(def.ctor, [], def.ctor);
    if (result !== el) throw new TypeError("The result of constructing a custom element must be the element it was created for.");
  } catch (e) {
    rec.failed = true;
    state.delete(el);
    reportError(e);
    return;
  } finally {
    stack.pop();
  }
  // 이미 있는 관찰 속성은 attributeChangedCallback으로 알린다
  for (const name of op_tl_attr_names(h)) {
    if (def.observed.has(name)) callback(el, "attributeChangedCallback", [name, null, op_tl_attr_get(h, name), null]);
  }
  if (isConnected(el)) {
    rec.connected = true;
    callback(el, "connectedCallback", []);
  }
}

// HTMLElement 생성자가 부른다: upgrade 중이면 그 요소를, 아니면 새 요소를 만들어 돌려준다
setCustomConstruct((NewTarget) => {
  const def = byCtor.get(NewTarget);
  if (def === undefined) throw new TypeError("Illegal constructor");
  const upgrading = stack.length > 0 ? stack[stack.length - 1] : null;
  if (upgrading !== null && op_tl_local(hOf(upgrading)) === def.name) {
    // upgrade 중이면 새로 만들지 않고 그 요소가 `this`가 된다(프로토타입만 정의한 클래스로 바꾼다)
    Object.setPrototypeOf(upgrading, NewTarget.prototype);
    return upgrading;
  }
  const el = wrap(op_tl_create_element("", def.name));
  Object.setPrototypeOf(el, NewTarget.prototype);
  state.set(el, { def, connected: false, failed: false });
  return el;
});

class CustomElementRegistry {
  define(name, constructor, options = undefined) {
    requireArgs(arguments.length, 2, "CustomElementRegistry", "define");
    name = toDOMString(name);
    if (!isCallable(constructor) || !constructor.prototype) throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': parameter 2 is not of type 'Function'.");
    if (!validName(name)) throw domError("SyntaxError", `Failed to execute 'define' on 'CustomElementRegistry': "${name}" is not a valid custom element name`);
    if (byName.has(name)) throw domError("NotSupportedError", `Failed to execute 'define' on 'CustomElementRegistry': the name "${name}" has already been used with this registry`);
    if (byCtor.has(constructor)) throw domError("NotSupportedError", "Failed to execute 'define' on 'CustomElementRegistry': this constructor has already been used with this registry");
    if (isObject(options) && options.extends !== undefined) throw domError("NotSupportedError", "Failed to execute 'define' on 'CustomElementRegistry': customized built-in elements are not supported by this reader");
    const proto = constructor.prototype;
    if (!isObject(proto)) throw new TypeError("The custom element constructor's prototype is not an object.");
    const callbacks = {};
    for (const cb of ["connectedCallback", "disconnectedCallback", "attributeChangedCallback"]) {
      const fn = proto[cb];
      if (fn !== undefined && fn !== null) {
        if (!isCallable(fn)) throw new TypeError(`The '${cb}' property of the custom element prototype is not a function.`);
        callbacks[cb] = fn;
      }
    }
    const observed = new Set();
    if (callbacks.attributeChangedCallback !== undefined) {
      const list = constructor.observedAttributes;
      if (list !== undefined && list !== null) for (const a of list) observed.add(toDOMString(a));
    }
    const def = { name, ctor: constructor, callbacks, observed };
    byName.set(name, def);
    byCtor.set(constructor, def);
    rebuildSelector();
    for (const el of candidates(wrap(ROOT))) upgrade(el);
    const w = waiting.get(name);
    if (w !== undefined) {
      waiting.delete(name);
      for (const r of w) r(constructor);
    }
  }
  get(name) {
    requireArgs(arguments.length, 1, "CustomElementRegistry", "get");
    return byName.get(toDOMString(name))?.ctor;
  }
  getName(constructor) {
    requireArgs(arguments.length, 1, "CustomElementRegistry", "getName");
    return byCtor.get(constructor)?.name ?? null;
  }
  whenDefined(name) {
    requireArgs(arguments.length, 1, "CustomElementRegistry", "whenDefined");
    name = toDOMString(name);
    if (!validName(name)) return Promise.reject(domError("SyntaxError", `Failed to execute 'whenDefined' on 'CustomElementRegistry': "${name}" is not a valid custom element name`));
    const def = byName.get(name);
    if (def !== undefined) return Promise.resolve(def.ctor);
    return new Promise((resolve) => {
      const l = waiting.get(name);
      if (l === undefined) waiting.set(name, [resolve]);
      else l.push(resolve);
    });
  }
  upgrade(root) {
    requireArgs(arguments.length, 1, "CustomElementRegistry", "upgrade");
    if (!(root instanceof Element) && root.nodeType !== 11 && root.nodeType !== 9) throw new TypeError("Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.");
    for (const el of candidates(root)) upgrade(el);
  }
}
iface(CustomElementRegistry);
const customElements = Object.create(CustomElementRegistry.prototype);

/** 문서 전체를 훑어 아직 upgrade되지 않은 후보를 upgrade한다(파서가 만든 요소는 스크립트 경계에서 발견된다). */
function scan(doc) {
  if (byName.size === 0) return;
  for (const el of candidates(doc)) upgrade(el);
}

// ---- custom element reactions (HTML 4.13.6)
// 반응은 요소마다 큐(`queues`)에 쌓이고, 쌓은 요소는 현재 element queue(`frames`의 맨 위)에도 들어간다. [CEReactions] 경계(03_registry.js의 변경 연산)가
// 끝나면 그 element queue를 앞에서부터 훑으며 요소의 반응을 비워 낼 때까지 모두 돌린다: 한 요소의 반응이 모두 끝나야 다음 요소로 간다.
// 그래서 부모와 자식을 한꺼번에 옮기면 부모의 disconnected·connected, 그다음 자식의 disconnected·connected 순서가 된다.
// 경계 밖에서 쌓이는 반응(frames가 비었거나 큐가 꺼진 칸)은 그 자리에서 바로 돈다.
const frames = []; // element queue의 스택: { q: 요소 배열, level } | null(요소 정의가 없어 쌓을 것이 없는 칸)
const queues = new WeakMap(); // 요소 wrapper -> 아직 돌지 않은 반응 배열
let running = 0; // 반응(사용자 콜백)을 돌리는 중첩 깊이: 콜백 안에서 부른 변경 연산은 바깥 큐에 합류하지 않고 자기 큐를 쌓는다

function runReaction(el, r) {
  running++;
  try {
    if (r.upgrade) upgrade(el);
    else callback(el, r.name, r.args);
  } finally {
    running--;
  }
}

function react(el, r) {
  const top = frames.length > 0 ? frames[frames.length - 1] : null;
  if (top === null) { runReaction(el, r); return; }
  let q = queues.get(el);
  if (q === undefined) { q = []; queues.set(el, q); }
  q.push(r);
  top.q.push(el);
}

function drain(elements) {
  for (let i = 0; i < elements.length; i++) {
    const el = elements[i];
    const q = queues.get(el);
    if (q === undefined) continue;
    while (q.length > 0) runReaction(el, q.shift());
    queues.delete(el);
  }
}

setReactionHook({
  // 같은 흐름 안에서 [CEReactions] 연산이 다른 연산을 부르면(append가 조각에 모으며 삽입하는 것처럼) 바깥 연산의 element queue에 합류한다:
  // 표준에서 안쪽 알고리즘은 따로 경계를 만들지 않는다. 콜백 안에서 부른 연산(running이 다른 칸)만 자기 큐를 쌓는다.
  begin() {
    const top = frames.length > 0 ? frames[frames.length - 1] : null;
    if (top !== null && top.level === running) frames.push(top);
    else frames.push(byName.size > 0 ? { q: [], level: running } : null);
  },
  end() {
    const f = frames.pop();
    if (f === null || (frames.length > 0 && frames[frames.length - 1] === f)) return;
    if (f.q.length > 0) drain(f.q);
  },
});

// 삽입·제거 때 연결 상태가 바뀐 요소의 반응을 쌓는다
setChildHook({
  active: () => byName.size > 0,
  run(_parentH, handles, phase) {
    for (const h of handles) {
      const root = wrap(h);
      if (root === null || (root.nodeType !== 1 && root.nodeType !== 11)) continue;
      for (const el of candidates(root)) {
        const rec = state.get(el);
        if (rec === undefined) { react(el, { upgrade: true }); continue; }
        // DOM "remove" 단계: 연결돼 있던 사용자 정의 요소는 어디로 가든 disconnectedCallback을 받는다. 연결된 부모 사이로 옮긴 요소는 트리가 이미
        // 바뀌어 지금도 연결돼 보이지만, 표준은 제거(disconnected)와 삽입(connected)을 둘 다 보낸다.
        if (phase === "remove") {
          if (rec.connected) { rec.connected = false; react(el, { name: "disconnectedCallback", args: [] }); }
          continue;
        }
        const now = isConnected(el);
        if (now && !rec.connected) { rec.connected = true; react(el, { name: "connectedCallback", args: [] }); }
        else if (!now && rec.connected) { rec.connected = false; react(el, { name: "disconnectedCallback", args: [] }); }
      }
    }
  },
});

setAttrHook({
  active: () => byName.size > 0,
  run(el, name, oldValue, newValue) {
    const rec = state.get(el);
    if (rec !== undefined && rec.def.observed.has(name)) react(el, { name: "attributeChangedCallback", args: [name, oldValue, newValue, null] });
  },
});

// document.createElement: 정의가 있는 이름이면 그 자리에서 upgrade한다(표준은 생성자를 동기로 돌린다)
const nativeCreate = Document.prototype.createElement;
defProp(Document.prototype, "createElement", {
  value: function createElement(...args) {
    const el = Reflect.apply(nativeCreate, this, args);
    if (byName.size > 0) upgrade(el);
    return el;
  },
  writable: true, enumerable: true, configurable: true,
});

export { CustomElementRegistry, customElements, scan };
void HTMLElement;
