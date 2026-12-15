// Blob·File(바이트를 메모리에 가진 것). 근거: W3C File API 3(Blob: 생성, slice, text·arrayBuffer·bytes), 4(File).
// 지원하지 않는 것: 파일 시스템 접근, blob: 주소의 fetch(URL.createObjectURL은 주소만 기록한다).
import { core } from "ext:core/mod.js";
import { toDOMString, toUSVString, toLong, requireArgs, isObject, iface, domError } from "ext:tl/00_idl.js";
import { streamOfBytes } from "ext:tl/20_streams.js";

const EMPTY = new Uint8Array(0);

function bytesOfPart(part) {
  if (part instanceof ArrayBuffer || ArrayBuffer.isView(part)) {
    // File API 3.1: BufferSource는 가리키는 바이트만 복사해 넣는다(뷰는 buffer 전체가 아니라 byteOffset부터 byteLength까지).
    const window = part instanceof ArrayBuffer ? new Uint8Array(part) : new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
    return Uint8Array.from(window);
  }
  if (Blob.isBlob(part)) return Blob.bytesOf(part);
  return core.encode(toUSVString(part));
}

function normalizeType(t) {
  t = t === undefined ? "" : toDOMString(t);
  return /^[\x20-\x7e]*$/.test(t) ? t.toLowerCase() : "";
}

class Blob {
  #bytes; #type;
  constructor(blobParts = undefined, options = undefined) {
    if (blobParts !== undefined && (blobParts === null || typeof blobParts[Symbol.iterator] !== "function")) {
      throw new TypeError("Failed to construct 'Blob': The provided value cannot be converted to a sequence.");
    }
    const chunks = [];
    let total = 0;
    for (const p of blobParts ?? []) {
      const b = bytesOfPart(p);
      chunks.push(b);
      total += b.length;
    }
    const bytes = new Uint8Array(total);
    let at = 0;
    for (const c of chunks) { bytes.set(c, at); at += c.length; }
    this.#bytes = bytes;
    this.#type = normalizeType(options?.type);
  }
  get size() { return this.#bytes.length; }
  get type() { return this.#type; }
  slice(start = undefined, end = undefined, contentType = undefined) {
    const size = this.#bytes.length;
    const rel = (v, d) => (v === undefined ? d : toLong(v) < 0 ? Math.max(size + toLong(v), 0) : Math.min(toLong(v), size));
    const from = rel(start, 0);
    const to = rel(end, size);
    const b = new Blob([], { type: contentType });
    b.#bytes = this.#bytes.slice(from, Math.max(from, to));
    return b;
  }
  text() { return Promise.resolve(core.decode(this.#bytes)); }
  arrayBuffer() { return Promise.resolve(this.#bytes.buffer.slice(this.#bytes.byteOffset, this.#bytes.byteOffset + this.#bytes.byteLength)); }
  bytes() { return Promise.resolve(new Uint8Array(this.#bytes)); }
  stream() { return streamOfBytes(this.#bytes); }
  /** 이 엔진 안에서 본문으로 보낼 때 쓴다. */
  static bytesOf(blob) { return blob.#bytes; }
  static isBlob(o) { return isObject(o) && #bytes in o; }
}
iface(Blob);

class File extends Blob {
  #name; #lastModified;
  constructor(fileBits, fileName, options = undefined) {
    requireArgs(arguments.length, 2, "File", "constructor");
    super(fileBits, options);
    this.#name = toUSVString(fileName);
    this.#lastModified = options?.lastModified === undefined ? Date.now() : Number(options.lastModified);
  }
  get name() { return this.#name; }
  get lastModified() { return this.#lastModified; }
  get webkitRelativePath() { return ""; }
}
iface(File);

export { Blob, File };
void EMPTY;
