// Web Storage: localStorage·sessionStorage. 근거: WHATWG HTML 12.2(Storage 인터페이스, 이름 있는 속성 getter·setter·deleter),
// 12.2.1 quota. 저장소는 읽기 세션 동안의 메모리뿐이고 origin별로 나뉜다(Rust 쪽 `StorageStore`).
// 키 순서는 처음 넣은 순서다. 용량을 넘으면 QuotaExceededError다.
//
// 키와 값은 DOMString 그대로(UTF-16 코드 유닛) Rust 쪽에 담긴다: 짝 없는 서로게이트만 다른 두 키가 한 키로 겹치지 않는다.
// 문서의 글자와 달리 저장소는 U+FFFD로 바꾸지 않는다. 짝이 맞는 문자열은 그대로, 짝 없는 서로게이트가 든 문자열은 코드 유닛 배열로 넘긴다.
import {
  op_tl_storage_available, op_tl_storage_len, op_tl_storage_clear, op_tl_storage_key as rawKey, op_tl_storage_get as rawGet,
  op_tl_storage_set as rawSet, op_tl_storage_remove as rawRemove,
} from "ext:core/ops";
import { domError, illegal, toDOMString, requireArgs, toUnsignedLong, iface, ownKeys } from "ext:tl/00_idl.js";

const uncurry = Function.prototype.bind.bind(Function.prototype.call);
const isWellFormed = uncurry(String.prototype.isWellFormed);
const charCodeAt = uncurry(String.prototype.charCodeAt);
const fromCharCode = String.fromCharCode;

function toWire(s) {
  if (isWellFormed(s)) return s;
  const a = new Array(s.length);
  for (let i = 0; i < a.length; i++) a[i] = charCodeAt(s, i);
  return a;
}
function fromWire(v) {
  if (typeof v === "string" || v === null) return v;
  let s = "";
  for (let i = 0; i < v.length; i += 4096) s += fromCharCode(...v.slice(i, i + 4096));
  return s;
}
const op_tl_storage_key = (session, index) => fromWire(rawKey(session, index));
const op_tl_storage_get = (session, name) => fromWire(rawGet(session, toWire(name)));
const op_tl_storage_set = (session, name, value) => rawSet(session, toWire(name), toWire(value));
const op_tl_storage_remove = (session, name) => rawRemove(session, toWire(name));

const sessions = new WeakMap(); // Proxy -> 세션 저장소 여부

function sess(o) {
  const s = sessions.get(o);
  if (s === undefined) throw illegal();
  return s;
}

function setItem(session, key, value) {
  if (op_tl_storage_set(session, key, value) !== 0) {
    throw domError("QuotaExceededError", `Failed to execute 'setItem' on 'Storage': Setting the value of '${key}' exceeded the quota.`);
  }
}

class Storage {
  constructor() { throw new TypeError("Illegal constructor"); }
  get length() { return op_tl_storage_len(sess(this)); }
  key(index) {
    requireArgs(arguments.length, 1, "Storage", "key");
    return op_tl_storage_key(sess(this), toUnsignedLong(index));
  }
  getItem(key) {
    requireArgs(arguments.length, 1, "Storage", "getItem");
    return op_tl_storage_get(sess(this), toDOMString(key));
  }
  setItem(key, value) {
    requireArgs(arguments.length, 2, "Storage", "setItem");
    setItem(sess(this), toDOMString(key), toDOMString(value));
  }
  removeItem(key) {
    requireArgs(arguments.length, 1, "Storage", "removeItem");
    op_tl_storage_remove(sess(this), toDOMString(key));
  }
  clear() { op_tl_storage_clear(sess(this)); }
}
iface(Storage);

const handler = {
  get(target, prop, recv) {
    // 이름 있는 속성은 프로토타입 멤버(length, getItem 등)에 가려진다
    if (typeof prop === "string" && !Reflect.has(target, prop)) {
      const v = op_tl_storage_get(sessions.get(recv), prop);
      if (v !== null) return v;
    }
    return Reflect.get(target, prop, recv);
  },
  set(target, prop, value, recv) {
    if (typeof prop === "string") {
      setItem(sessions.get(recv), prop, toDOMString(value));
      return true;
    }
    return Reflect.set(target, prop, value, recv);
  },
  deleteProperty(target, prop) {
    if (typeof prop === "string") {
      op_tl_storage_remove(sessions.get(proxies.get(target)), prop);
      return true;
    }
    return Reflect.deleteProperty(target, prop);
  },
  has(target, prop) {
    if (typeof prop === "string" && !Reflect.has(target, prop) && op_tl_storage_get(sessions.get(proxies.get(target)), prop) !== null) return true;
    return Reflect.has(target, prop);
  },
  ownKeys(target) {
    const s = sessions.get(proxies.get(target));
    const keys = [];
    const n = op_tl_storage_len(s);
    for (let i = 0; i < n; i++) keys.push(op_tl_storage_key(s, i));
    return keys.concat(ownKeys(target));
  },
  getOwnPropertyDescriptor(target, prop) {
    if (typeof prop === "string" && !Reflect.has(target, prop)) {
      const v = op_tl_storage_get(sessions.get(proxies.get(target)), prop);
      if (v !== null) return { value: v, writable: true, enumerable: true, configurable: true };
    }
    return Reflect.getOwnPropertyDescriptor(target, prop);
  },
  defineProperty(target, prop, desc) {
    if (typeof prop === "string" && "value" in desc) {
      setItem(sessions.get(proxies.get(target)), prop, toDOMString(desc.value));
      return true;
    }
    return false;
  },
};
const proxies = new WeakMap(); // 대상 -> Proxy

function makeStorage(session) {
  const target = { __proto__: Storage.prototype };
  const p = new Proxy(target, handler);
  proxies.set(target, p);
  sessions.set(p, session);
  return p;
}

/** origin이 불투명하면 저장소를 쓸 수 없다(SecurityError). */
function checkAvailable() {
  if (!op_tl_storage_available()) throw domError("SecurityError", "Storage is disabled for documents with an opaque origin.");
}

let local = null;
let session = null;
function localStorage() {
  checkAvailable();
  return (local ??= makeStorage(false));
}
function sessionStorage() {
  checkAvailable();
  return (session ??= makeStorage(true));
}

export { Storage, localStorage, sessionStorage };
