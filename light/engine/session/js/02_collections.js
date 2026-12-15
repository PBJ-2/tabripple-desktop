// 인덱스로 읽는 컬렉션: NodeList(라이브·정적)·HTMLCollection(라이브)·DOMTokenList.
// 근거: WebIDL 3.9(legacy platform object의 인덱스·이름 속성), WHATWG DOM 4.2.10(NodeList·HTMLCollection),
// 7.1(DOMTokenList), "ordered set parser/serializer".
// 라이브 컬렉션은 접근마다 배열을 다시 만들지 않는다. 문서 변경 epoch가 바뀐 뒤 처음 읽을 때 한 번 채운다(설계 3.2).
// 채운 배열에는 노드 wrapper가 아니라 핸들(숫자)을 둔다. 컬렉션이 지난 wrapper를 붙잡아 분리 노드 회수를 막지 않게 하려는 것이며,
// 읽을 때마다 `map`이 wrapper를 찾는다. 인덱스 접근 때문에 Proxy를 쓰므로 상태는 비공개 필드 대신 WeakMap(키는 Proxy)에 둔다.
import { op_tl_epoch } from "ext:core/ops";
import { domError, illegal, toDOMString, requireArgs, toUnsignedLong, iface, defProp, ownKeys, SymbolIterator } from "ext:tl/00_idl.js";

const states = new WeakMap(); // Proxy -> 상태
const proxyOf = new WeakMap(); // 대상(target) -> Proxy
const ArrayPush = Array.prototype.push;
const ArrayIndexOf = Array.prototype.indexOf;
const ArrayMap = Array.prototype.map;
const reflectGet = Reflect.get;
const reflectHas = Reflect.has;
const identity = (x) => x;

function indexOf(prop) {
  if (typeof prop !== "string" || prop.length === 0) return -1;
  const c = prop.charCodeAt(0);
  if (c < 48 || c > 57) return -1;
  const n = +prop;
  return Number.isInteger(n) && n >= 0 && n < 4294967295 && `${n}` === prop ? n : -1;
}

/** 현재 원소(핸들) 배열. 라이브면 epoch가 바뀐 뒤 처음에만 다시 채운다. */
function raw(s) {
  if (s.live) {
    const e = op_tl_epoch();
    if (e !== s.token) {
      s.arr = s.fill();
      s.token = e;
    }
  }
  return s.arr;
}

/** wrapper로 바꾼 새 배열(캐시하지 않는다). */
function items(s) {
  const a = raw(s);
  return s.map === identity ? a : ArrayMap.call(a, s.map);
}

function sOf(target) {
  return states.get(proxyOf.get(target));
}

const handler = {
  get(target, prop, recv) {
    const i = indexOf(prop);
    if (i >= 0) {
      const s = states.get(recv);
      const a = raw(s);
      return i < a.length ? s.map(a[i]) : undefined;
    }
    if (typeof prop === "string" && target.__named && !reflectHas(target, prop)) {
      const s = states.get(recv);
      const hit = s && namedLookup(items(s), prop, target.__named);
      if (hit) return hit;
    }
    return reflectGet(target, prop, recv);
  },
  has(target, prop) {
    const i = indexOf(prop);
    if (i >= 0) return i < raw(sOf(target)).length;
    if (typeof prop === "string" && target.__named && !reflectHas(target, prop)) return !!namedLookup(items(sOf(target)), prop, target.__named);
    return reflectHas(target, prop);
  },
  ownKeys(target) {
    const n = raw(sOf(target)).length;
    const keys = [];
    for (let i = 0; i < n; i++) keys.push(`${i}`);
    return keys.concat(ownKeys(target));
  },
  getOwnPropertyDescriptor(target, prop) {
    const i = indexOf(prop);
    if (i >= 0) {
      const s = sOf(target);
      const a = raw(s);
      return i < a.length ? { value: s.map(a[i]), writable: false, enumerable: true, configurable: true } : undefined;
    }
    return Reflect.getOwnPropertyDescriptor(target, prop);
  },
  set(target, prop, value, recv) {
    if (indexOf(prop) >= 0) return false;
    return Reflect.set(target, prop, value, recv);
  },
  defineProperty(target, prop, desc) {
    if (indexOf(prop) >= 0) return false;
    return Reflect.defineProperty(target, prop, desc);
  },
  deleteProperty(target, prop) {
    const i = indexOf(prop);
    if (i >= 0) return i >= raw(sOf(target)).length;
    return Reflect.deleteProperty(target, prop);
  },
};

function namedLookup(els, name, mode = 1) {
  if (name === "") return undefined;
  if (mode === 2) {
    // NamedNodeMap: 속성 이름으로 찾는다
    for (let i = 0; i < els.length; i++) if (els[i].name === name) return els[i];
    return undefined;
  }
  for (let i = 0; i < els.length; i++) if (els[i].getAttribute("id") === name) return els[i];
  for (let i = 0; i < els.length; i++) {
    if (els[i].namespaceURI === "http://www.w3.org/1999/xhtml" && els[i].getAttribute("name") === name) return els[i];
  }
  return undefined;
}

function make(proto, s, named) {
  const target = { __proto__: proto };
  if (named) defProp(target, "__named", { value: named });
  const p = new Proxy(target, handler);
  proxyOf.set(target, p);
  states.set(p, s);
  return p;
}

function st(o) {
  const s = states.get(o);
  if (!s) throw illegal();
  return s;
}

// 라이브 컬렉션의 이터레이터: WebIDL의 iterable은 다음 값을 읽을 때마다 컬렉션의 길이와 `item`을 다시 읽는다.
// 시작할 때 배열을 복사해 두지 않으므로 순회 중 추가·삭제가 반영된다. `what`은 0 키, 1 값, 2 [키, 값].
function* liveIterator(s, what) {
  for (let i = 0; i < raw(s).length; i++) {
    if (what === 0) yield i;
    else if (what === 1) yield s.map(raw(s)[i]);
    else yield [i, s.map(raw(s)[i])];
  }
}

class NodeList {
  constructor() { throw new TypeError("Illegal constructor"); }
  get length() { return raw(st(this)).length; }
  item(index) {
    requireArgs(arguments.length, 1, "NodeList", "item");
    const s = st(this);
    const a = raw(s);
    const i = toUnsignedLong(index);
    return i < a.length ? s.map(a[i]) : null;
  }
  forEach(cb, thisArg = undefined) {
    requireArgs(arguments.length, 1, "NodeList", "forEach");
    if (typeof cb !== "function") throw new TypeError("Failed to execute 'forEach' on 'NodeList': parameter 1 is not of type 'Function'.");
    // Web IDL: 값 이터레이터(인덱스 속성)의 forEach는 Array.prototype.forEach처럼 호출한다. 길이는 처음에 한 번만 읽고
    // (순회 중 늘어난 자리는 방문하지 않는다), 그 사이 줄어서 없어진 자리는 건너뛴다. 키·값·엔트리 이터레이터만 next마다 길이를 다시 읽는다.
    const s = st(this);
    const len = raw(s).length;
    for (let i = 0; i < len; i++) {
      const a = raw(s);
      if (i < a.length) cb.call(thisArg, s.map(a[i]), i, this);
    }
  }
  keys() { return liveIterator(st(this), 0); }
  values() { return liveIterator(st(this), 1); }
  entries() { return liveIterator(st(this), 2); }
}
defProp(NodeList.prototype, SymbolIterator, { value: NodeList.prototype.values, writable: true, configurable: true });
iface(NodeList);

class HTMLCollection {
  constructor() { throw new TypeError("Illegal constructor"); }
  get length() { return raw(st(this)).length; }
  item(index) {
    requireArgs(arguments.length, 1, "HTMLCollection", "item");
    const s = st(this);
    const a = raw(s);
    const i = toUnsignedLong(index);
    return i < a.length ? s.map(a[i]) : null;
  }
  namedItem(name) {
    requireArgs(arguments.length, 1, "HTMLCollection", "namedItem");
    return namedLookup(items(st(this)), toDOMString(name)) ?? null;
  }
}
defProp(HTMLCollection.prototype, SymbolIterator, { value: function values() { return liveIterator(st(this), 1); }, writable: true, configurable: true });
iface(HTMLCollection);

/** 라이브 NodeList: `fill`은 현재 핸들 배열을, `map`은 핸들을 wrapper로 바꾸는 함수를 준다. */
function liveNodeList(fill, map) {
  return make(NodeList.prototype, { fill, map, live: true, arr: [], token: undefined }, false);
}
/** 정적 NodeList(querySelectorAll 결과). 결과 시점의 wrapper 배열이다. */
function staticNodeList(arr) {
  return make(NodeList.prototype, { fill: null, map: identity, live: false, arr, token: undefined }, false);
}
function liveHTMLCollection(fill, map) {
  return make(HTMLCollection.prototype, { fill, map, live: true, arr: [], token: undefined }, 1);
}

class NamedNodeMap {
  constructor() { throw new TypeError("Illegal constructor"); }
  get length() { return raw(st(this)).length; }
  item(index) {
    requireArgs(arguments.length, 1, "NamedNodeMap", "item");
    const s = st(this);
    const a = raw(s);
    const i = toUnsignedLong(index);
    return i < a.length ? s.map(a[i]) : null;
  }
  getNamedItem(name) {
    requireArgs(arguments.length, 1, "NamedNodeMap", "getNamedItem");
    return namedLookup(items(st(this)), toDOMString(name), 2) ?? null;
  }
}
defProp(NamedNodeMap.prototype, SymbolIterator, { value: function values() { return liveIterator(st(this), 1); }, writable: true, configurable: true });
iface(NamedNodeMap);

/** 요소의 `attributes`: `fill`은 속성 이름 배열, `map`은 이름을 Attr 객체로 바꾼다. */
function liveNamedNodeMap(fill, map) {
  return make(NamedNodeMap.prototype, { fill, map, live: true, arr: [], token: undefined }, 2);
}

// ---- DOMTokenList

function parseTokens(s) {
  const out = [];
  if (s === null || s === undefined) return out;
  for (const t of s.split(/[ \t\n\f\r]+/)) {
    if (t !== "" && ArrayIndexOf.call(out, t) < 0) ArrayPush.call(out, t);
  }
  return out;
}

function checkToken(t, method) {
  t = toDOMString(t);
  if (t === "") throw domError("SyntaxError", `Failed to execute '${method}' on 'DOMTokenList': The token provided must not be empty.`);
  if (/[ \t\n\f\r]/.test(t)) throw domError("InvalidCharacterError", `Failed to execute '${method}' on 'DOMTokenList': The token provided ('${t}') contains HTML space characters, which are not valid in tokens.`);
  return t;
}

function tstate(o) {
  const s = states.get(o);
  if (!s || !s.tokens) throw illegal();
  return s;
}

function update(s, tokens) {
  if (!s.has() && tokens.length === 0) return;
  s.set(tokens.join(" "));
}

// 라이브 이터레이터: Array 이터레이터처럼 next마다 현재 토큰 목록과 길이를 다시 읽는다(순회 중 class 변경이 반영된다). `what`은 0 키, 1 값, 2 [키, 값].
function* tokenIterator(s, what) {
  for (let i = 0; ; i++) {
    const a = parseTokens(s.get());
    if (i >= a.length) return;
    if (what === 0) yield i;
    else if (what === 1) yield a[i];
    else yield [i, a[i]];
  }
}

class DOMTokenList {
  constructor() { throw new TypeError("Illegal constructor"); }
  get length() { return parseTokens(tstate(this).get()).length; }
  get value() { return tstate(this).get() ?? ""; }
  set value(v) { tstate(this).set(toDOMString(v)); }
  item(index) {
    requireArgs(arguments.length, 1, "DOMTokenList", "item");
    return parseTokens(tstate(this).get())[toUnsignedLong(index)] ?? null;
  }
  contains(token) {
    requireArgs(arguments.length, 1, "DOMTokenList", "contains");
    return ArrayIndexOf.call(parseTokens(tstate(this).get()), toDOMString(token)) >= 0;
  }
  add(...tokens) {
    const s = tstate(this);
    const checked = tokens.map((t) => checkToken(t, "add"));
    const cur = parseTokens(s.get());
    for (const t of checked) if (ArrayIndexOf.call(cur, t) < 0) ArrayPush.call(cur, t);
    update(s, cur);
  }
  remove(...tokens) {
    const s = tstate(this);
    const checked = tokens.map((t) => checkToken(t, "remove"));
    update(s, parseTokens(s.get()).filter((t) => ArrayIndexOf.call(checked, t) < 0));
  }
  toggle(token, force = undefined) {
    const s = tstate(this);
    requireArgs(arguments.length, 1, "DOMTokenList", "toggle");
    token = checkToken(token, "toggle");
    const cur = parseTokens(s.get());
    const i = ArrayIndexOf.call(cur, token);
    if (i >= 0) {
      if (force === undefined || !force) {
        cur.splice(i, 1);
        update(s, cur);
        return false;
      }
      return true;
    }
    if (force === undefined || force) {
      ArrayPush.call(cur, token);
      update(s, cur);
      return true;
    }
    return false;
  }
  replace(token, replacement) {
    const s = tstate(this);
    requireArgs(arguments.length, 2, "DOMTokenList", "replace");
    token = checkToken(token, "replace");
    replacement = checkToken(replacement, "replace");
    const cur = parseTokens(s.get());
    const i = ArrayIndexOf.call(cur, token);
    if (i < 0) return false;
    const j = ArrayIndexOf.call(cur, replacement);
    if (j >= 0 && j !== i) {
      cur[Math.min(i, j)] = replacement;
      cur.splice(Math.max(i, j), 1);
    } else {
      cur[i] = replacement;
    }
    update(s, cur);
    return true;
  }
  supports() {
    throw new TypeError("Failed to execute 'supports' on 'DOMTokenList': DOMTokenList has no supported tokens.");
  }
  forEach(cb, thisArg = undefined) {
    requireArgs(arguments.length, 1, "DOMTokenList", "forEach");
    if (typeof cb !== "function") throw new TypeError("Failed to execute 'forEach' on 'DOMTokenList': parameter 1 is not of type 'Function'.");
    // 값 이터레이터의 forEach는 Array.prototype.forEach처럼 처음의 길이만큼만 돌고, 그 사이 사라진 자리는 건너뛴다
    const s = tstate(this);
    const len = parseTokens(s.get()).length;
    for (let i = 0; i < len; i++) {
      const a = parseTokens(s.get());
      if (i < a.length) cb.call(thisArg, a[i], i, this);
    }
  }
  keys() { return tokenIterator(tstate(this), 0); }
  values() { return tokenIterator(tstate(this), 1); }
  entries() { return tokenIterator(tstate(this), 2); }
  toString() { return tstate(this).get() ?? ""; }
}
defProp(DOMTokenList.prototype, SymbolIterator, { value: DOMTokenList.prototype.values, writable: true, configurable: true });
iface(DOMTokenList);

/** `get`은 속성 값(없으면 null), `set`은 값 대입, `has`는 속성이 있는지. 속성 문자열이 곧 상태이므로 접근마다 파싱한다. */
function makeTokenList(get, set, has) {
  const s = { tokens: true, get, set, has, live: false, map: identity, token: undefined };
  defProp(s, "arr", { get: () => parseTokens(get()) });
  return make(DOMTokenList.prototype, s, false);
}

export { NodeList, HTMLCollection, DOMTokenList, NamedNodeMap, liveNodeList, staticNodeList, liveHTMLCollection, liveNamedNodeMap, makeTokenList };
