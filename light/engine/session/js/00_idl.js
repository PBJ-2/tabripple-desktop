// WebIDL 바탕: DOMException, 값 변환, 인터페이스 정의 도우미.
// 근거: WebIDL Living Standard 3.7(인터페이스 객체·프로토타입), 3.2(변환), 3.14(DOMException 이름·코드),
// WHATWG DOM 2.1(DOMException), ECMAScript 21.1.3.28(String.prototype.toWellFormed).
// 이 모듈이 평가될 때의 내장 함수를 붙잡아 두므로 페이지가 나중에 `Object.defineProperty` 등을 바꿔도 환경은 영향받지 않는다.

const {
  defineProperty: defProp,
  defineProperties: defProps,
  getOwnPropertyNames: ownNames,
  getOwnPropertyDescriptor: gopd,
  getPrototypeOf: getProto,
  setPrototypeOf: setProto,
  freeze,
} = Object;
const { apply, ownKeys } = Reflect;
const SymbolToStringTag = Symbol.toStringTag;
const SymbolIterator = Symbol.iterator;
const ErrorCapture = Error.captureStackTrace;
const NumberIsNaN = Number.isNaN;
const MathTrunc = Math.trunc;
const MathMax = Math.max;
const MathMin = Math.min;
const MathFloor = Math.floor;
const StringToWellFormed = String.prototype.toWellFormed;
const ArrayProtoValues = Array.prototype.values;

// DOMException 코드(WebIDL 3.14.1 표). 이름이 표에 없으면 코드는 0이다.
// 표의 행을 [코드, 이름, 상수 이름] 순서로 옮겼다. 이름이 없는 행(2·6·16)은 상수만 남아 있다.
const ERROR_TABLE = [
  [1, "IndexSizeError", "INDEX_SIZE_ERR"],
  [2, null, "DOMSTRING_SIZE_ERR"],
  [3, "HierarchyRequestError", "HIERARCHY_REQUEST_ERR"],
  [4, "WrongDocumentError", "WRONG_DOCUMENT_ERR"],
  [5, "InvalidCharacterError", "INVALID_CHARACTER_ERR"],
  [6, null, "NO_DATA_ALLOWED_ERR"],
  [7, "NoModificationAllowedError", "NO_MODIFICATION_ALLOWED_ERR"],
  [8, "NotFoundError", "NOT_FOUND_ERR"],
  [9, "NotSupportedError", "NOT_SUPPORTED_ERR"],
  [10, "InUseAttributeError", "INUSE_ATTRIBUTE_ERR"],
  [11, "InvalidStateError", "INVALID_STATE_ERR"],
  [12, "SyntaxError", "SYNTAX_ERR"],
  [13, "InvalidModificationError", "INVALID_MODIFICATION_ERR"],
  [14, "NamespaceError", "NAMESPACE_ERR"],
  [15, "InvalidAccessError", "INVALID_ACCESS_ERR"],
  [16, null, "VALIDATION_ERR"],
  [17, "TypeMismatchError", "TYPE_MISMATCH_ERR"],
  [18, "SecurityError", "SECURITY_ERR"],
  [19, "NetworkError", "NETWORK_ERR"],
  [20, "AbortError", "ABORT_ERR"],
  [21, "URLMismatchError", "URL_MISMATCH_ERR"],
  [22, "QuotaExceededError", "QUOTA_EXCEEDED_ERR"],
  [23, "TimeoutError", "TIMEOUT_ERR"],
  [24, "InvalidNodeTypeError", "INVALID_NODE_TYPE_ERR"],
  [25, "DataCloneError", "DATA_CLONE_ERR"],
];
const LEGACY_CODES = {};
const CONSTANT_NAMES = {};
for (const [code, name, constant] of ERROR_TABLE) {
  if (name !== null) LEGACY_CODES[name] = code;
  CONSTANT_NAMES[constant] = code;
}

let brand;
class DOMException {
  #message;
  #name;
  constructor(message = "", name = "Error") {
    this.#message = toDOMString(message);
    this.#name = toDOMString(name);
    ErrorCapture(this, DOMException);
  }
  get name() { return brand(this).#name; }
  get message() { return brand(this).#message; }
  get code() { return LEGACY_CODES[brand(this).#name] ?? 0; }
  static #brand(o) {
    if (!(#name in o)) throw illegal();
    return o;
  }
  static { brand = DOMException.#brand; }
}
setProto(DOMException.prototype, Error.prototype);
for (const k of ownNames(CONSTANT_NAMES)) {
  const d = { value: CONSTANT_NAMES[k], enumerable: true };
  defProp(DOMException, k, d);
  defProp(DOMException.prototype, k, d);
}

iface(DOMException);

function domError(name, message) {
  return new DOMException(message, name);
}

function illegal() {
  return new TypeError("Illegal invocation");
}

// ---- 값 변환(WebIDL 3.2)

function toDOMString(v) {
  if (typeof v === "string") return v;
  if (typeof v === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  return `${v}`;
}

function toUSVString(v) {
  return apply(StringToWellFormed, toDOMString(v), []);
}

function toBoolean(v) {
  return !!v;
}

function toDouble(v) {
  if (typeof v === "symbol" || typeof v === "bigint") throw new TypeError("Cannot convert value to a number");
  return +v;
}

function toUnsignedLong(v) {
  const n = toDouble(v);
  if (!isFinite(n)) return 0;
  return (MathTrunc(n) % 4294967296 + 4294967296) % 4294967296;
}

function toLong(v) {
  const n = toUnsignedLong(v);
  return n >= 2147483648 ? n - 4294967296 : n;
}

function toNullableDOMString(v) {
  return v === null || v === undefined ? null : toDOMString(v);
}

/** `Failed to execute 'method' on 'Iface': n arguments required, but only m present.` */
function requireArgs(got, need, iface, method) {
  if (got < need) {
    throw new TypeError(`Failed to execute '${method}' on '${iface}': ${need} argument${need > 1 ? "s" : ""} required, but only ${got} present.`);
  }
}

function isCallable(v) {
  return typeof v === "function";
}

function isObject(v) {
  return (typeof v === "object" && v !== null) || typeof v === "function";
}

// ---- 인터페이스 정의

/** 클래스를 WebIDL 인터페이스로 마무리한다: 멤버는 열거 가능, toStringTag 설정, 이름 고정. */
function iface(ctor, tag = ctor.name) {
  for (const target of [ctor.prototype, ctor]) {
    for (const k of ownKeys(target)) {
      if (k === "constructor" || k === "prototype" || k === "name" || k === "length") continue;
      const d = gopd(target, k);
      if (d.configurable && !d.enumerable) defProp(target, k, { ...d, enumerable: true });
    }
  }
  defProp(ctor.prototype, SymbolToStringTag, { value: tag, configurable: true });
  return ctor;
}

function constants(ctor, table) {
  for (const k of ownNames(table)) {
    const d = { value: table[k], enumerable: true };
    defProp(ctor, k, d);
    defProp(ctor.prototype, k, d);
  }
}

/** 전역에 비열거·쓰기 가능·설정 가능한 속성으로 노출한다(전역 인터페이스 객체와 같은 속성 모양). */
function expose(name, value) {
  defProp(globalThis, name, { value, writable: true, configurable: true, enumerable: false });
}

/** 비공개 토큰: 공개 생성자가 없는 인터페이스를 내부에서만 만들 수 있게 한다. */
const INTERNAL = freeze({});

export {
  DOMException, domError, illegal, toDOMString, toUSVString, toBoolean, toDouble, toUnsignedLong, toLong,
  toNullableDOMString, requireArgs, isCallable, isObject, iface, constants, expose, INTERNAL,
  defProp, defProps, ownNames, gopd, getProto, setProto, freeze, apply, ownKeys, SymbolIterator,
  SymbolToStringTag, NumberIsNaN, MathTrunc, MathMax, MathMin, MathFloor, ArrayProtoValues,
};
