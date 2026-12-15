// Streams: ReadableStream(기본 reader), WritableStream, TransformStream, TextDecoderStream, TextEncoderStream, 큐잉 전략.
// 근거: WHATWG Streams 4(ReadableStream), 5(reader), 6(기본 controller), 7(WritableStream), 8(TransformStream), Encoding 8(TextDecoderStream·TextEncoderStream).
// 이 읽기에 필요한 만큼의 구현이다: 응답 본문(`Response.body`)을 청크로 읽고 `pipeThrough`로 글자로 바꾸는 쓰임새가 중심이다.
// 지원하지 않는 것: 바이트 스트림과 BYOB reader, 큐 크기 계산(`size()`)의 반영(청크마다 1로 센다), 신호(`AbortSignal`)를 받는 pipeTo,
// 쓰기 쪽의 역압(쓰기는 순서대로 이어 붙이지만 `desiredSize`는 늘 1이다), 스트림의 transfer.
import { requireArgs, iface, defProp, isObject, isCallable, INTERNAL, illegal, toDOMString } from "ext:tl/00_idl.js";

const rsState = new WeakMap(); // ReadableStream -> 내부 상태
const wsState = new WeakMap(); // WritableStream -> 내부 상태

const typeError = (m) => new TypeError(m);
const noop = () => {};

// ---- ReadableStream

function rsPullIfNeeded(s) {
  if (!s.started || s.state !== "readable" || s.closeRequested) return;
  if (!(s.reads.length > 0 || s.hwm - s.queue.length > 0)) return;
  if (s.pulling) { s.pullAgain = true; return; }
  s.pulling = true;
  Promise.resolve()
    .then(() => s.pullAlgo(s.controller))
    .then(() => {
      s.pulling = false;
      if (s.pullAgain) { s.pullAgain = false; rsPullIfNeeded(s); }
    }, (e) => rsError(s, e));
}
function rsFinishClose(s) {
  if (s.state !== "readable") return;
  s.state = "closed";
  s.queue.length = 0;
  for (const r of s.reads.splice(0)) r.resolve({ value: undefined, done: true });
  s.reader?.closedResolve();
}
function rsError(s, e) {
  if (s.state !== "readable") return;
  s.state = "errored";
  s.stored = e;
  s.queue.length = 0;
  for (const r of s.reads.splice(0)) r.reject(e);
  s.reader?.closedReject(e);
}
function rsEnqueue(s, chunk) {
  if (s.closeRequested || s.state !== "readable") throw typeError("Failed to execute 'enqueue' on 'ReadableStreamDefaultController': Cannot enqueue a chunk into a closed or errored stream.");
  if (s.reads.length > 0) s.reads.shift().resolve({ value: chunk, done: false });
  else s.queue.push(chunk);
  rsPullIfNeeded(s);
}
function rsClose(s) {
  if (s.closeRequested || s.state !== "readable") throw typeError("Failed to execute 'close' on 'ReadableStreamDefaultController': Cannot close a closed or errored stream.");
  s.closeRequested = true;
  if (s.queue.length === 0) rsFinishClose(s);
}
function rsRead(s) {
  s.disturbed = true;
  if (s.state === "closed") return Promise.resolve({ value: undefined, done: true });
  if (s.state === "errored") return Promise.reject(s.stored);
  if (s.queue.length > 0) {
    const value = s.queue.shift();
    if (s.closeRequested && s.queue.length === 0) rsFinishClose(s);
    else rsPullIfNeeded(s);
    return Promise.resolve({ value, done: false });
  }
  return new Promise((resolve, reject) => {
    s.reads.push({ resolve, reject });
    rsPullIfNeeded(s);
  });
}
function rsCancel(s, reason) {
  s.disturbed = true;
  if (s.state === "closed") return Promise.resolve();
  if (s.state === "errored") return Promise.reject(s.stored);
  rsFinishClose(s);
  return Promise.resolve().then(() => s.cancelAlgo(reason)).then(() => undefined);
}

class ReadableStreamDefaultController {
  #s;
  constructor(token, s) {
    if (token !== INTERNAL) throw illegal();
    this.#s = s;
  }
  get desiredSize() {
    const s = this.#s;
    return s.state === "errored" ? null : s.state === "closed" ? 0 : s.hwm - s.queue.length;
  }
  enqueue(chunk = undefined) { rsEnqueue(this.#s, chunk); }
  close() { rsClose(this.#s); }
  error(e = undefined) { rsError(this.#s, e); }
}
iface(ReadableStreamDefaultController);

class ReadableStreamDefaultReader {
  #s;
  constructor(stream) {
    const s = rsState.get(stream);
    if (s === undefined) throw typeError("Failed to construct 'ReadableStreamDefaultReader': parameter 1 is not of type 'ReadableStream'.");
    if (s.reader !== null) throw typeError("Failed to construct 'ReadableStreamDefaultReader': Cannot construct a ReadableStreamDefaultReader for a locked ReadableStream");
    this.#s = s;
    const r = { closedResolve: noop, closedReject: noop, closed: null };
    r.closed = new Promise((res, rej) => { r.closedResolve = res; r.closedReject = rej; });
    r.closed.catch(noop);
    s.reader = r;
    this.#reader = r;
    if (s.state === "closed") r.closedResolve();
    else if (s.state === "errored") r.closedReject(s.stored);
  }
  #reader;
  get closed() { return this.#reader.closed; }
  read() {
    const s = this.#s;
    if (s.reader !== this.#reader) return Promise.reject(typeError("Failed to execute 'read' on 'ReadableStreamDefaultReader': This readable stream reader has been released and cannot be used to read from its previous owner stream"));
    return rsRead(s);
  }
  cancel(reason = undefined) {
    const s = this.#s;
    if (s.reader !== this.#reader) return Promise.reject(typeError("Failed to execute 'cancel' on 'ReadableStreamDefaultReader': This readable stream reader has been released and cannot be used to cancel its previous owner stream"));
    return rsCancel(s, reason);
  }
  releaseLock() {
    const s = this.#s;
    if (s.reader !== this.#reader) return;
    for (const r of s.reads.splice(0)) r.reject(typeError("Failed to read: the reader was released"));
    s.reader = null;
  }
}
iface(ReadableStreamDefaultReader);

class ReadableStream {
  constructor(underlyingSource = undefined, strategy = undefined) {
    const src = underlyingSource ?? {};
    if (!isObject(src)) throw typeError("Failed to construct 'ReadableStream': The provided value is not of type 'UnderlyingSource'.");
    if (src.type !== undefined && src.type !== null && toDOMString(src.type) !== "") {
      throw new RangeError("Failed to construct 'ReadableStream': byte streams are not supported by this reader.");
    }
    const hwm = strategy?.highWaterMark === undefined ? 1 : Number(strategy.highWaterMark);
    if (!(hwm >= 0)) throw new RangeError("Failed to construct 'ReadableStream': The strategy's highWaterMark is invalid.");
    const s = {
      state: "readable", stored: undefined, queue: [], reads: [], reader: null, closeRequested: false, pulling: false, pullAgain: false,
      started: false, hwm, disturbed: false, controller: null,
      pullAlgo: isCallable(src.pull) ? (c) => src.pull.call(src, c) : noop,
      cancelAlgo: isCallable(src.cancel) ? (r) => src.cancel.call(src, r) : noop,
    };
    rsState.set(this, s);
    s.controller = new ReadableStreamDefaultController(INTERNAL, s);
    const started = isCallable(src.start) ? src.start.call(src, s.controller) : undefined;
    Promise.resolve(started).then(() => { s.started = true; rsPullIfNeeded(s); }, (e) => rsError(s, e));
  }
  static #s(o) {
    const s = rsState.get(o);
    if (s === undefined) throw illegal();
    return s;
  }
  get locked() { return ReadableStream.#s(this).reader !== null; }
  getReader(options = undefined) {
    ReadableStream.#s(this);
    if (options?.mode !== undefined && toDOMString(options.mode) === "byob") throw typeError("Failed to execute 'getReader' on 'ReadableStream': BYOB readers are not supported by this reader.");
    return new ReadableStreamDefaultReader(this);
  }
  cancel(reason = undefined) {
    const s = ReadableStream.#s(this);
    if (s.reader !== null) return Promise.reject(typeError("Failed to execute 'cancel' on 'ReadableStream': Cannot cancel a stream that already has a reader"));
    return rsCancel(s, reason);
  }
  tee() {
    if (ReadableStream.#s(this).reader !== null) throw typeError("Failed to execute 'tee' on 'ReadableStream': Cannot tee a stream that already has a reader");
    const reader = this.getReader();
    const state = [{ canceled: false, c: null }, { canceled: false, c: null }];
    let inflight = null;
    const pull = () => (inflight ??= reader.read().then(({ value, done }) => {
      inflight = null;
      for (const b of state) {
        if (b.canceled) continue;
        if (done) b.c.close(); else b.c.enqueue(value);
      }
    }, (e) => { inflight = null; for (const b of state) if (!b.canceled) b.c.error(e); }));
    const cancel = (i) => (reason) => {
      state[i].canceled = true;
      return state[1 - i].canceled ? reader.cancel(reason) : undefined;
    };
    const branches = [0, 1].map((i) => new ReadableStream({ start(c) { state[i].c = c; }, pull, cancel: cancel(i) }));
    reader.closed.catch((e) => { for (const b of state) if (!b.canceled) { try { b.c.error(e); } catch { /* 이미 닫힘 */ } } });
    return branches;
  }
  pipeTo(destination, options = undefined) {
    const s = ReadableStream.#s(this);
    if (!(destination instanceof WritableStream)) return Promise.reject(typeError("Failed to execute 'pipeTo' on 'ReadableStream': parameter 1 is not of type 'WritableStream'."));
    if (s.reader !== null) return Promise.reject(typeError("Failed to execute 'pipeTo' on 'ReadableStream': Cannot pipe a locked stream"));
    const reader = this.getReader();
    const writer = destination.getWriter();
    return (async () => {
      try {
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          await writer.write(value);
        }
        if (!options?.preventClose) await writer.close();
      } catch (e) {
        if (!options?.preventCancel) reader.cancel(e).catch(noop);
        if (!options?.preventAbort) writer.abort(e).catch(noop);
        throw e;
      } finally {
        reader.releaseLock();
        writer.releaseLock();
      }
    })();
  }
  pipeThrough(transform, options = undefined) {
    requireArgs(arguments.length, 1, "ReadableStream", "pipeThrough");
    if (!isObject(transform) || !(transform.readable instanceof ReadableStream) || !(transform.writable instanceof WritableStream)) {
      throw typeError("Failed to execute 'pipeThrough' on 'ReadableStream': parameter 1 is not of type 'ReadableWritablePair'.");
    }
    if (this.locked) throw typeError("Failed to execute 'pipeThrough' on 'ReadableStream': Cannot pipe a locked stream");
    this.pipeTo(transform.writable, options).catch(noop);
    return transform.readable;
  }
  values(options = undefined) {
    const reader = this.getReader();
    const preventCancel = !!options?.preventCancel;
    return {
      next: () => reader.read().then((r) => { if (r.done) reader.releaseLock(); return r; }),
      return: (value) => {
        const p = preventCancel ? Promise.resolve() : reader.cancel(value);
        return p.then(() => { reader.releaseLock(); return { value, done: true }; });
      },
      [Symbol.asyncIterator]() { return this; },
    };
  }
  static from(iterable) {
    const it = iterable?.[Symbol.asyncIterator]?.() ?? iterable?.[Symbol.iterator]?.();
    if (it === undefined) throw typeError("Failed to execute 'from' on 'ReadableStream': The provided value is not iterable.");
    return new ReadableStream({
      pull(c) {
        return Promise.resolve(it.next()).then((r) => { if (r.done) c.close(); else c.enqueue(r.value); });
      },
      cancel(reason) { return it.return?.(reason); },
    }, { highWaterMark: 0 });
  }
}
defProp(ReadableStream.prototype, Symbol.asyncIterator, { value: ReadableStream.prototype.values, writable: true, configurable: true });
iface(ReadableStream);

// ---- WritableStream

class WritableStreamDefaultController {
  #s;
  constructor(token, s) {
    if (token !== INTERNAL) throw illegal();
    this.#s = s;
  }
  error(e = undefined) { wsError(this.#s, e); }
  get signal() { return new AbortController().signal; }
}
iface(WritableStreamDefaultController);

function wsError(s, e) {
  if (s.state !== "writable") return;
  s.state = "errored";
  s.stored = e;
  s.writer?.closedReject(e);
}
function wsEnqueueOp(s, op) {
  // 줄 선 일이 차례가 됐을 때 스트림이 이미 errored이면(앞선 write가 실패했거나 abort됐다) 싱크를 부르지 않고 저장된 오류로 거부한다
  // (Streams 5: 오류가 나면 줄 선 write와 close 요청은 모두 저장된 오류로 거부되고 싱크는 더 불리지 않는다)
  const p = s.chain.then(() => {
    if (s.state === "errored") throw s.stored;
    return op();
  });
  s.chain = p.catch((e) => { wsError(s, e); });
  return p;
}

class WritableStreamDefaultWriter {
  #s; #w;
  constructor(stream) {
    const s = wsState.get(stream);
    if (s === undefined) throw typeError("Failed to construct 'WritableStreamDefaultWriter': parameter 1 is not of type 'WritableStream'.");
    if (s.writer !== null) throw typeError("Failed to construct 'WritableStreamDefaultWriter': Cannot construct a WritableStreamDefaultWriter for a locked WritableStream");
    this.#s = s;
    const w = { closedResolve: noop, closedReject: noop, closed: null };
    w.closed = new Promise((res, rej) => { w.closedResolve = res; w.closedReject = rej; });
    w.closed.catch(noop);
    s.writer = w;
    this.#w = w;
    if (s.state === "closed") w.closedResolve();
    else if (s.state === "errored") w.closedReject(s.stored);
  }
  #check(what) {
    if (this.#s.writer !== this.#w) throw typeError(`Failed to execute '${what}' on 'WritableStreamDefaultWriter': This writable stream writer has been released and cannot be used to ${what} to its previous owner stream`);
  }
  get closed() { return this.#w.closed; }
  get ready() { return Promise.resolve(); }
  get desiredSize() { return this.#s.state === "writable" ? 1 : this.#s.state === "closed" ? 0 : null; }
  write(chunk = undefined) {
    try { this.#check("write"); } catch (e) { return Promise.reject(e); }
    const s = this.#s;
    if (s.state === "errored") return Promise.reject(s.stored);
    if (s.state !== "writable" || s.closing) return Promise.reject(typeError("Failed to execute 'write' on 'WritableStreamDefaultWriter': Cannot write to a closing or closed stream"));
    return wsEnqueueOp(s, () => s.writeAlgo(chunk, s.controller));
  }
  close() {
    try { this.#check("close"); } catch (e) { return Promise.reject(e); }
    const s = this.#s;
    if (s.state === "errored") return Promise.reject(s.stored);
    if (s.state !== "writable" || s.closing) return Promise.reject(typeError("Failed to execute 'close' on 'WritableStreamDefaultWriter': Cannot close a closing or closed stream"));
    s.closing = true;
    return wsEnqueueOp(s, () => s.closeAlgo()).then(() => { s.state = "closed"; this.#w.closedResolve(); });
  }
  abort(reason = undefined) {
    try { this.#check("abort"); } catch (e) { return Promise.reject(e); }
    const s = this.#s;
    if (s.state !== "writable") return Promise.resolve();
    wsError(s, reason);
    return Promise.resolve().then(() => s.abortAlgo(reason)).then(() => undefined);
  }
  releaseLock() {
    if (this.#s.writer === this.#w) this.#s.writer = null;
  }
}
iface(WritableStreamDefaultWriter);

class WritableStream {
  constructor(underlyingSink = undefined, strategy = undefined) {
    const sink = underlyingSink ?? {};
    if (!isObject(sink)) throw typeError("Failed to construct 'WritableStream': The provided value is not of type 'UnderlyingSink'.");
    const s = {
      state: "writable", stored: undefined, writer: null, closing: false, controller: null, chain: Promise.resolve(),
      writeAlgo: isCallable(sink.write) ? (c, ctl) => sink.write.call(sink, c, ctl) : noop,
      closeAlgo: isCallable(sink.close) ? () => sink.close.call(sink) : noop,
      abortAlgo: isCallable(sink.abort) ? (r) => sink.abort.call(sink, r) : noop,
    };
    wsState.set(this, s);
    s.controller = new WritableStreamDefaultController(INTERNAL, s);
    if (isCallable(sink.start)) {
      const started = Promise.resolve().then(() => sink.start.call(sink, s.controller));
      s.chain = started.catch((e) => { wsError(s, e); });
    }
  }
  static #s(o) {
    const s = wsState.get(o);
    if (s === undefined) throw illegal();
    return s;
  }
  get locked() { return WritableStream.#s(this).writer !== null; }
  getWriter() { WritableStream.#s(this); return new WritableStreamDefaultWriter(this); }
  abort(reason = undefined) {
    const s = WritableStream.#s(this);
    if (s.writer !== null) return Promise.reject(typeError("Failed to execute 'abort' on 'WritableStream': Cannot abort a stream that already has a writer"));
    const w = new WritableStreamDefaultWriter(this);
    return w.abort(reason).finally(() => w.releaseLock());
  }
  close() {
    const s = WritableStream.#s(this);
    if (s.writer !== null) return Promise.reject(typeError("Failed to execute 'close' on 'WritableStream': Cannot close a stream that already has a writer"));
    const w = new WritableStreamDefaultWriter(this);
    return w.close().finally(() => w.releaseLock());
  }
}
iface(WritableStream);

// ---- TransformStream

class TransformStreamDefaultController {
  #rc; #err;
  constructor(token, rc, err) {
    if (token !== INTERNAL) throw illegal();
    this.#rc = rc;
    this.#err = err;
  }
  get desiredSize() { return this.#rc.desiredSize; }
  enqueue(chunk = undefined) { this.#rc.enqueue(chunk); }
  error(e = undefined) { this.#err(e); }
  terminate() { try { this.#rc.close(); } catch { /* 이미 닫힘 */ } }
}
iface(TransformStreamDefaultController);

class TransformStream {
  #readable; #writable;
  constructor(transformer = undefined, writableStrategy = undefined, readableStrategy = undefined) {
    const t = transformer ?? {};
    if (!isObject(t)) throw typeError("Failed to construct 'TransformStream': The provided value is not of type 'Transformer'.");
    let rc = null;
    let ctl = null;
    const readable = new ReadableStream({
      start(c) { rc = c; },
      cancel() {},
    }, { highWaterMark: readableStrategy?.highWaterMark ?? 0 });
    const fail = (e) => { try { rc.error(e); } catch { /* 이미 닫힘 */ } wsError(wsState.get(writable), e); };
    ctl = new TransformStreamDefaultController(INTERNAL, rc, fail);
    // Streams 6.4: start·transform·flush가 던지거나 거부하면 TransformStreamError가 읽는 쪽도 오류로 만든다(안 그러면 읽는 쪽이 영영 대기한다)
    const failing = (f) => (...args) => {
      let r;
      try { r = f(...args); } catch (e) { fail(e); throw e; }
      return Promise.resolve(r).catch((e) => { fail(e); throw e; });
    };
    const writable = new WritableStream({
      start: failing(() => (isCallable(t.start) ? t.start.call(t, ctl) : undefined)),
      write: failing((chunk) => (isCallable(t.transform) ? t.transform.call(t, chunk, ctl) : ctl.enqueue(chunk))),
      close: failing(() => Promise.resolve(isCallable(t.flush) ? t.flush.call(t, ctl) : undefined).then(() => { try { rc.close(); } catch { /* terminate됨 */ } })),
      abort: (reason) => { try { rc.error(reason); } catch { /* 이미 닫힘 */ } },
    }, writableStrategy);
    this.#readable = readable;
    this.#writable = writable;
  }
  get readable() { return this.#readable; }
  get writable() { return this.#writable; }
}
iface(TransformStream);

// ---- 글자 변환 스트림

class TextDecoderStream {
  #dec; #ts;
  constructor(label = "utf-8", options = undefined) {
    const dec = new globalThis.TextDecoder(label, options);
    this.#dec = dec;
    this.#ts = new TransformStream({
      transform(chunk, c) {
        const s = dec.decode(chunk, { stream: true });
        if (s !== "") c.enqueue(s);
      },
      flush(c) {
        const s = dec.decode();
        if (s !== "") c.enqueue(s);
      },
    });
  }
  get encoding() { return this.#dec.encoding; }
  get fatal() { return this.#dec.fatal; }
  get ignoreBOM() { return this.#dec.ignoreBOM; }
  get readable() { return this.#ts.readable; }
  get writable() { return this.#ts.writable; }
}
iface(TextDecoderStream);

class TextEncoderStream {
  #ts;
  constructor() {
    const enc = new globalThis.TextEncoder();
    let high = ""; // 청크 끝의 짝 없는 앞 서로게이트는 다음 청크와 이어 붙인다
    this.#ts = new TransformStream({
      transform(chunk, c) {
        let s = high + toDOMString(chunk);
        high = "";
        const last = s.charCodeAt(s.length - 1);
        if (last >= 0xd800 && last <= 0xdbff) { high = s[s.length - 1]; s = s.slice(0, -1); }
        if (s !== "") c.enqueue(enc.encode(s));
      },
      flush(c) {
        if (high !== "") c.enqueue(enc.encode(high));
      },
    });
  }
  get encoding() { return "utf-8"; }
  get readable() { return this.#ts.readable; }
  get writable() { return this.#ts.writable; }
}
iface(TextEncoderStream);

// ---- 큐잉 전략

class CountQueuingStrategy {
  #hwm;
  constructor(init) {
    requireArgs(arguments.length, 1, "CountQueuingStrategy", "constructor");
    this.#hwm = Number(init?.highWaterMark);
  }
  get highWaterMark() { return this.#hwm; }
  get size() { return () => 1; }
}
iface(CountQueuingStrategy);
class ByteLengthQueuingStrategy {
  #hwm;
  constructor(init) {
    requireArgs(arguments.length, 1, "ByteLengthQueuingStrategy", "constructor");
    this.#hwm = Number(init?.highWaterMark);
  }
  get highWaterMark() { return this.#hwm; }
  get size() { return (chunk) => chunk.byteLength; }
}
iface(ByteLengthQueuingStrategy);

/** 한 덩어리 바이트(없으면 빈 스트림)를 읽을 때까지 기다리는 스트림: 응답·요청·Blob의 `body`/`stream()`이 쓴다. `onRead`는 첫 읽기 때 한 번 불린다. */
function streamOfBytes(bytes, onRead = undefined) {
  return new ReadableStream({
    pull(c) {
      if (onRead !== undefined) onRead(c);
      if (bytes.length > 0) c.enqueue(new Uint8Array(bytes));
      c.close();
    },
  }, { highWaterMark: 0 });
}

/** Fetch 6.2 "is disturbed" / "is locked": 본문 스트림이 읽혔거나 취소됐는가 / reader가 쥐고 있는가. */
function streamDisturbed(stream) { return rsState.get(stream).disturbed; }
function streamLocked(stream) { return rsState.get(stream).reader !== null; }
/**
 * 본문 전체를 내부에서 이미 읽어 갔다(Fetch "consume body"의 "fully read body"): 스트림은 잠기고(reader를 쥔 것처럼) disturbed가 되며 닫힌다.
 * reader를 놓을 방법은 없다(읽어 간 본문의 스트림은 이후 쓰이지 않는다).
 */
function streamTake(stream) {
  const s = rsState.get(stream);
  s.disturbed = true;
  if (s.reader === null) s.reader = { closedResolve: noop, closedReject: noop, closed: Promise.resolve() };
  rsFinishClose(s);
}

export {
  streamDisturbed, streamLocked, streamTake,
  ReadableStream, ReadableStreamDefaultReader, ReadableStreamDefaultController, WritableStream, WritableStreamDefaultWriter,
  WritableStreamDefaultController, TransformStream, TransformStreamDefaultController, TextDecoderStream, TextEncoderStream,
  CountQueuingStrategy, ByteLengthQueuingStrategy, streamOfBytes,
};
