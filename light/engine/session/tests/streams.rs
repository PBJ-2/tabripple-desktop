//! Streams: ReadableStream·WritableStream·TransformStream, 글자 변환 스트림, Response·Request·Blob의 본문 스트림.
//! 근거: WHATWG Streams 4~8, Encoding 8(TextDecoderStream), Fetch 6.2(body), File API(Blob.stream).
mod common;
use common::{run, session, settle, PAGE};

/// 약속으로 끝나는 식을 돌리고 결과(`globalThis.out`)를 읽는다.
fn go(src: &str) -> String {
    let mut s = session(PAGE);
    run(&mut s, &format!("globalThis.out = 'pending'; (async () => {{ {src} }})().then((v) => {{ out = String(v); }}, (e) => {{ out = 'ERR ' + e.name + ': ' + e.message; }}); 0"));
    settle(&mut s, 200);
    run(&mut s, "out")
}

#[test]
fn a_readable_stream_hands_out_chunks_in_order_then_reports_done() {
    assert_eq!(
        go("const s = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); } });
            const r = s.getReader(); const got = [];
            for (;;) { const { value, done } = await r.read(); if (done) break; got.push(value); }
            return [got.join(''), s.locked, (await r.read()).done].join();"),
        "ab,true,true"
    );
}

#[test]
fn pull_based_sources_are_asked_only_when_there_is_demand_and_cancel_runs_the_source_cancel() {
    assert_eq!(
        go("let n = 0, canceled = null; const s = new ReadableStream({ pull(c) { n++; c.enqueue(n); if (n === 5) c.close(); }, cancel(r) { canceled = r; } }, { highWaterMark: 0 });
            const r = s.getReader(); const before = n; const a = (await r.read()).value; const b = (await r.read()).value; await r.cancel('why');
            return [before, a, b, n, canceled, (await r.read()).done].join();"),
        "0,1,2,2,why,true"
    );
}

#[test]
fn errors_reject_pending_and_later_reads_and_the_closed_promise() {
    assert_eq!(
        go("let ctl; const s = new ReadableStream({ start(c) { ctl = c; } }); const r = s.getReader();
            const p = r.read().catch((e) => 'read:' + e.message); const closed = r.closed.catch((e) => 'closed:' + e.message);
            ctl.error(new Error('boom')); return [await p, await closed, await r.read().catch((e) => e.message)].join();"),
        "read:boom,closed:boom,boom"
    );
}

#[test]
fn locking_rules_release_lock_and_async_iteration() {
    assert_eq!(
        go("const s = ReadableStream.from(['x', 'y', 'z']); const r = s.getReader(); let e1; try { s.getReader(); } catch (e) { e1 = e.name; }
            const first = (await r.read()).value; r.releaseLock(); const rest = []; for await (const v of s) rest.push(v);
            return [e1, first, rest.join(''), s.locked].join();"),
        "TypeError,x,yz,false"
    );
}

#[test]
fn tee_gives_both_branches_every_chunk() {
    assert_eq!(
        go("const [a, b] = new ReadableStream({ start(c) { c.enqueue(1); c.enqueue(2); c.close(); } }).tee();
            const read = async (s) => { const out = []; for await (const v of s) out.push(v); return out.join(''); };
            return [await read(a), await read(b)].join('|');"),
        "12|12"
    );
}

#[test]
fn transform_streams_and_pipe_through_run_the_transformer_and_flush() {
    assert_eq!(
        go("const up = new TransformStream({ transform(chunk, c) { c.enqueue(chunk.toUpperCase()); }, flush(c) { c.enqueue('!'); } });
            const out = []; const r = ReadableStream.from(['a', 'b']).pipeThrough(up).getReader();
            for (;;) { const { value, done } = await r.read(); if (done) break; out.push(value); }
            return out.join('');"),
        "AB!"
    );
}

#[test]
fn text_decoder_stream_joins_a_multibyte_character_split_across_chunks_and_text_encoder_stream_encodes() {
    assert_eq!(
        go("const euro = [0xE2, 0x82, 0xAC]; const src = ReadableStream.from([new Uint8Array([0x61, euro[0]]), new Uint8Array([euro[1]]), new Uint8Array([euro[2], 0x62])]);
            const r = src.pipeThrough(new TextDecoderStream()).getReader(); let s = '';
            for (;;) { const { value, done } = await r.read(); if (done) break; s += value; }
            const enc = ReadableStream.from(['h\\u00e9', '\\ud83d', '\\ude00']).pipeThrough(new TextEncoderStream()).getReader(); const bytes = [];
            for (;;) { const { value, done } = await enc.read(); if (done) break; bytes.push(...value); }
            return [s, new TextDecoder().decode(new Uint8Array(bytes)), new TextDecoderStream().encoding].join('|');"),
        "a\u{20ac}b|h\u{e9}\u{1f600}|utf-8"
    );
}

/// transform·flush가 던지면 읽는 쪽도 그 오류로 끝난다(Streams 6.4 TransformStreamError). 예전에는 읽는 쪽이 영영 대기했다.
#[test]
fn a_throwing_transformer_errors_the_readable_side_too() {
    assert_eq!(
        go("const ts = new TransformStream({ transform(chunk) { throw new Error('boom'); } });
            const w = ts.writable.getWriter(), r = ts.readable.getReader();
            const wrote = w.write(1).then(() => 'w:ok', (e) => 'w:' + e.message);
            const read = r.read().then(() => 'r:ok', (e) => 'r:' + e.message);
            const closed = r.closed.then(() => 'closed:ok', (e) => 'closed:' + e.message);
            return (await Promise.race([Promise.all([wrote, read, closed]), new Promise((res) => setTimeout(() => res(['timeout']), 100))])).join();"),
        "w:boom,r:boom,closed:boom"
    );
    assert_eq!(
        go("const ts = new TransformStream({ flush() { throw new Error('flushed'); } });
            const w = ts.writable.getWriter(), r = ts.readable.getReader();
            const read = r.read().then(() => 'r:ok', (e) => 'r:' + e.message);
            const closing = w.close().then(() => 'c:ok', (e) => 'c:' + e.message);
            return (await Promise.race([Promise.all([closing, read]), new Promise((res) => setTimeout(() => res(['timeout']), 100))])).join();"),
        "c:flushed,r:flushed"
    );
}

/// 쓰기가 실패해 스트림이 errored가 되면 줄 서 있던 write와 close는 싱크를 부르지 않고 저장된 오류로 거부된다(Streams 5).
#[test]
fn queued_writes_and_close_do_not_reach_the_sink_after_a_failed_write() {
    assert_eq!(
        go("const calls = []; const ws = new WritableStream({ write(c) { calls.push('w' + c); if (c === 1) throw new Error('x'); }, close() { calls.push('close'); } });
            const w = ws.getWriter();
            const a = w.write(1).then(() => 'w1:ok', (e) => 'w1:' + e.message);
            const b = w.write(2).then(() => 'w2:ok', (e) => 'w2:' + e.message);
            const c = w.close().then(() => 'close:ok', (e) => 'close:' + e.message);
            const res = await Promise.all([a, b, c]);
            return [calls.join('+'), ...res].join();"),
        "w1,w1:x,w2:x,close:x"
    );
    // abort는 줄 선 일을 버린다: abort 뒤에는 싱크의 write가 더 불리지 않는다
    assert_eq!(
        go("const calls = []; const ws = new WritableStream({ write(c) { calls.push('w' + c); return new Promise((r) => setTimeout(r, 10)); }, abort(r) { calls.push('abort:' + r); } });
            const w = ws.getWriter();
            const a = w.write(1).catch(() => 'w1:rej');
            await new Promise((r) => setTimeout(r, 0));
            const b = w.write(2).catch(() => 'w2:rej');
            await w.abort('stop'); await Promise.all([a, b]); await new Promise((r) => setTimeout(r, 50));
            return calls.join('+');"),
        "w1+abort:stop"
    );
}

#[test]
fn writable_streams_write_in_order_and_close_once() {
    assert_eq!(
        go("const log = []; const ws = new WritableStream({ write(chunk) { return new Promise((r) => setTimeout(() => { log.push(chunk); r(); }, chunk === 'slow' ? 20 : 0)); }, close() { log.push('closed'); } });
            const w = ws.getWriter(); w.write('slow'); w.write('fast'); await w.close(); const again = await w.write('late').catch((e) => e.name);
            await ReadableStream.from(['p', 'q']).pipeTo(new WritableStream({ write(c) { log.push(c); } }));
            return [log.join(), again, ws.locked].join('|');"),
        "slow,fast,closed,p,q|TypeError|true"
    );
}

#[test]
fn response_and_request_bodies_are_streams_and_reading_marks_the_body_used() {
    assert_eq!(
        go("const res = new Response('hello'); const before = res.bodyUsed; const body = res.body; const r = body.getReader();
            const chunk = (await r.read()).value; const end = (await r.read()).done;
            const again = await res.text().catch((e) => e.name);
            const none = new Response(null).body; const req = new Request('https://a.test/', { method: 'POST', body: 'xyz' });
            const viaText = new Response('t'); await viaText.text(); const stream2 = await Promise.resolve().then(() => viaText.body.getReader()).catch((e) => e.name);
            return [before, res.bodyUsed, chunk instanceof Uint8Array, new TextDecoder().decode(chunk), end, again, String(none), req.body instanceof ReadableStream, res.body === body, stream2].join('|');"),
        "false|true|true|hello|true|TypeError|null|true|true|TypeError"
    );
    // reddit이 쓰는 모양: 본문 -> TextDecoderStream -> reader
    assert_eq!(
        go("const res = new Response('<p>a</p><!-- suspense-chunk-start --><p>b</p>'); const rd = res.body.pipeThrough(new TextDecoderStream()).getReader(); let t = '';
            for (;;) { const { done, value } = await rd.read(); if (done) break; t += value; } rd.releaseLock(); return t.split('<!-- suspense-chunk-start -->').length;"),
        "2"
    );
}

/// Fetch 6.2: 본문의 used는 스트림이 disturbed인 것이고, unusable은 disturbed이거나 잠긴(locked) 것이다. 읽기 메서드와 clone()은 unusable이면 거부하고,
/// 스트림을 cancel()하면 본문은 쓰인 것이 된다. 메서드로 읽어 간 본문의 스트림은 잠기고 disturbed다.
#[test]
fn body_usability_follows_the_streams_locked_and_disturbed_state() {
    // 잠긴 본문: 읽기 메서드와 clone()이 거부되고, 아직 used는 아니다
    assert_eq!(
        go("const res = new Response('abc'); const rd = res.body.getReader();
            const t = await res.text().then(() => 'read', (e) => e.name + ':' + /locked/.test(e.message));
            let c; try { res.clone(); c = 'cloned'; } catch (e) { c = e.name; }
            const used = res.bodyUsed; rd.releaseLock();
            const after = await res.text();
            return [t, c, used, after].join();"),
        "TypeError:true,TypeError,false,abc"
    );
    // cancel()은 본문을 disturbed로 만든다
    assert_eq!(
        go("const res = new Response('abc'); const before = res.bodyUsed; await res.body.cancel(); const used = res.bodyUsed;
            const t = await res.text().then(() => 'read', (e) => e.name); let c; try { res.clone(); c = 'cloned'; } catch (e) { c = e.name; }
            return [before, used, t, c].join();"),
        "false,true,TypeError,TypeError"
    );
    // 메서드로 읽어 간 본문의 스트림은 잠기고 disturbed이며, 읽지 않은 본문의 clone은 따로 읽을 수 있다
    assert_eq!(
        go("const a = new Response('xy'); const b = a.clone(); const ta = await a.text();
            const tb = await b.text(); const stream = a.body;
            return [ta, tb, a.bodyUsed, b.bodyUsed, stream.locked, a.body === stream].join();"),
        "xy,xy,true,true,true,true"
    );
    // 이미 읽힌 스트림으로는 reader가 만들어지지 않는다. Request도 같다(다른 Request에서 만들 때 본문을 넘겨받는다)
    assert_eq!(
        go("const req = new Request('https://a.test/', { method: 'POST', body: 'q' }); const rd = req.body.getReader();
            let ctor; try { new Request(req); ctor = 'built'; } catch (e) { ctor = e.name; }
            let cl; try { req.clone(); cl = 'cloned'; } catch (e) { cl = e.name; }
            rd.releaseLock();
            const moved = new Request(req); const old = req.bodyUsed; const text = await moved.text();
            const again = new Request('https://a.test/', { method: 'POST', body: 'z' }); const copy = again.clone(); const orig = await again.text() + await copy.text();
            return [ctor, cl, old, text, orig].join();"),
        "TypeError,TypeError,true,q,zz"
    );
}

/// Fetch "Request constructor": 입력 Request의 본문은 init에 새 본문이 없을 때만 넘겨받고 unusable 검사도 그때만 한다.
/// 잠기거나 읽힌 입력 Request에 새 본문을 주면 입력의 본문은 쓰지 않으므로 만들 수 있고, 입력의 본문은 그대로다.
#[test]
fn a_locked_or_used_input_request_is_fine_when_init_supplies_a_replacement_body() {
    assert_eq!(
        go("const req = new Request('https://a.test/', { method: 'POST', body: 'old' }); const rd = req.body.getReader();
            const swapped = new Request(req, { body: 'new' }); const text = await swapped.text();
            let noBody; try { new Request(req); noBody = 'built'; } catch (e) { noBody = e.name; }
            let nullBody; try { new Request(req, { body: null }); nullBody = 'built'; } catch (e) { nullBody = e.name; }
            rd.releaseLock();
            const used = new Request('https://a.test/', { method: 'POST', body: 'u' }); await used.text();
            const again = new Request(used, { body: 'v' }); const t2 = await again.text();
            let usedPlain; try { new Request(used); usedPlain = 'built'; } catch (e) { usedPlain = e.name; }
            // 새 본문으로 만든 요청은 입력의 본문을 가져가지 않는다
            const fresh = new Request('https://a.test/', { method: 'POST', body: 'keep' }); new Request(fresh, { body: 'other' });
            return [text, noBody, nullBody, t2, usedPlain, fresh.bodyUsed, await fresh.text()].join();"),
        "new,TypeError,TypeError,v,TypeError,false,keep"
    );
}

#[test]
fn blob_stream_yields_its_bytes() {
    assert_eq!(
        go("const b = new Blob(['ab', 'c']); const r = b.stream().getReader(); const a = await r.read(); const e = await r.read(); const empty = await new Blob([]).stream().getReader().read();
            return [new TextDecoder().decode(a.value), e.done, empty.done].join();"),
        "abc,true,true"
    );
}
