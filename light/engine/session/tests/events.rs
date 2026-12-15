//! 이벤트: 경로·단계·옵션·취소·핸들러 속성. 근거: WHATWG DOM 2.9 "dispatch", 2.7 "inner invoke".
mod common;
use common::*;

const TREE: &str = "<!doctype html><body><div id=o><div id=m><span id=t>x</span></div></div>";

#[test]
fn capture_target_bubble_order_and_phases() {
    let mut s = session(TREE);
    let out = run(
        &mut s,
        "var log = []; var o = document.getElementById('o'), m = document.getElementById('m'), t = document.getElementById('t');
         function rec(tag){ return function(e){ log.push(tag + e.eventPhase + (e.currentTarget === this ? '' : '!') + (e.target === t ? '' : '?')); }; }
         window.addEventListener('e', rec('Wc'), true); window.addEventListener('e', rec('Wb'));
         document.addEventListener('e', rec('Dc'), true); document.addEventListener('e', rec('Db'));
         o.addEventListener('e', rec('Oc'), true); o.addEventListener('e', rec('Ob'));
         m.addEventListener('e', rec('Mc'), true); m.addEventListener('e', rec('Mb'));
         t.addEventListener('e', rec('Tb')); t.addEventListener('e', rec('Tc'), true);
         var res = t.dispatchEvent(new Event('e', { bubbles: true, cancelable: true }));
         log.join(' ') + ' ' + res",
    );
    // 캡처는 바깥에서 안으로, 대상에서는 캡처 리스너가 먼저(등록 순서와 무관), 버블은 안에서 바깥으로
    assert_eq!(out, "Wc1 Dc1 Oc1 Mc1 Tc2 Tb2 Mb3 Ob3 Db3 Wb3 true");
}

#[test]
fn non_bubbling_stop_propagation_and_prevent_default() {
    let mut s = session(TREE);
    assert_eq!(
        run(&mut s, "var log = []; var o = document.getElementById('o'), t = document.getElementById('t');
          o.addEventListener('e', function(){ log.push('o'); }); t.addEventListener('e', function(){ log.push('t'); });
          t.dispatchEvent(new Event('e')); log.join()"),
        "t"
    );
    assert_eq!(
        run(&mut s, "log = []; o.addEventListener('b', function(e){ log.push('o'); }); document.addEventListener('b', function(){ log.push('d'); });
          t.addEventListener('b', function(e){ log.push('t1'); e.stopPropagation(); }); t.addEventListener('b', function(){ log.push('t2'); });
          t.dispatchEvent(new Event('b', { bubbles: true })); log.join()"),
        "t1,t2"
    );
    assert_eq!(
        run(&mut s, "log = []; t.addEventListener('s', function(e){ log.push('a'); e.stopImmediatePropagation(); }); t.addEventListener('s', function(){ log.push('b'); });
          t.dispatchEvent(new Event('s')); log.join()"),
        "a"
    );
    assert_eq!(
        run(&mut s, "var ev = new Event('c', { cancelable: true }); t.addEventListener('c', function(e){ e.preventDefault(); });
          var r1 = t.dispatchEvent(ev); var ev2 = new Event('n'); t.addEventListener('n', function(e){ e.preventDefault(); });
          [r1, ev.defaultPrevented, t.dispatchEvent(ev2), ev2.defaultPrevented].join()"),
        "false,true,true,false"
    );
}

#[test]
fn listener_options_once_passive_signal_and_dedupe() {
    let mut s = session(TREE);
    assert_eq!(
        run(&mut s, "var t = document.getElementById('t'); var n = 0; function f(){ n++; }
          t.addEventListener('e', f); t.addEventListener('e', f); t.addEventListener('e', f, true);
          t.dispatchEvent(new Event('e')); var a = n; t.removeEventListener('e', f); t.dispatchEvent(new Event('e')); var b = n; t.removeEventListener('e', f, true); t.dispatchEvent(new Event('e'));
          [a, b, n].join()"),
        "2,3,3"
    );
    assert_eq!(run(&mut s, "var k = 0; t.addEventListener('o', function(){ k++; }, { once: true }); t.dispatchEvent(new Event('o')); t.dispatchEvent(new Event('o')); k"), "1");
    assert_eq!(
        run(&mut s, "var p; t.addEventListener('p', function(e){ e.preventDefault(); p = e.defaultPrevented; }, { passive: true }); t.dispatchEvent(new Event('p', { cancelable: true })); String(p)"),
        "false"
    );
    assert_eq!(
        run(&mut s, "var ac = new AbortController(); var z = 0; t.addEventListener('z', function(){ z++; }, { signal: ac.signal }); t.dispatchEvent(new Event('z')); ac.abort(); t.dispatchEvent(new Event('z')); [z, ac.signal.aborted].join()"),
        "1,true"
    );
    assert_eq!(run(&mut s, "var ac2 = new AbortController(); ac2.abort(); var y = 0; t.addEventListener('y', function(){ y++; }, { signal: ac2.signal }); t.dispatchEvent(new Event('y')); y"), "0");
    // 리스너 객체의 handleEvent
    assert_eq!(run(&mut s, "var h = { handleEvent: function(e){ this.got = e.type; } }; t.addEventListener('h', h); t.dispatchEvent(new Event('h')); h.got"), "h");
    // 디스패치 중에 추가한 리스너는 이번 디스패치에서 불리지 않는다
    assert_eq!(run(&mut s, "var late = 0; t.addEventListener('l', function(){ t.addEventListener('l', function(){ late++; }); }); t.dispatchEvent(new Event('l')); var first = late; t.dispatchEvent(new Event('l')); [first, late].join()"), "0,1");
}

#[test]
fn event_object_shape_and_errors() {
    let mut s = session(TREE);
    assert_eq!(run(&mut s, "var e = new CustomEvent('x', { detail: { a: 1 }, bubbles: true }); [e.type, e.detail.a, e.bubbles, e.cancelable, e.isTrusted, e.eventPhase, String(e.target), String(e.currentTarget), e instanceof Event, Object.prototype.toString.call(e)].join()"), "x,1,true,false,false,0,null,null,true,[object CustomEvent]");
    assert_eq!(run(&mut s, "try { new Event(); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    assert_eq!(run(&mut s, "try { document.dispatchEvent({}); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    // isTrusted는 바꿀 수 없다
    assert_eq!(run(&mut s, "try { 'use strict'; Object.defineProperty(e, 'isTrusted', { value: true }); 'no' } catch (x) { x.constructor.name }"), "TypeError");
    // 디스패치 중인 이벤트를 다시 보내면 InvalidStateError
    assert_eq!(run(&mut s, "var t = document.getElementById('t'); var ev = new Event('r'); var err; t.addEventListener('r', function(){ try { t.dispatchEvent(ev); } catch (x) { err = x.name; } }); t.dispatchEvent(ev); err"), "InvalidStateError");
    // 리스너의 예외는 디스패치를 막지 않고 보고된다
    assert_eq!(run(&mut s, "var order = []; t.addEventListener('q', function(){ throw new Error('boom'); }); t.addEventListener('q', function(){ order.push('second'); }); t.dispatchEvent(new Event('q')); order.join()"), "second");
    let errs = s.script_errors();
    assert!(errs.iter().any(|e| e.message == "boom"), "{errs:?}");
}

#[test]
fn event_handler_attributes_and_window_error_event() {
    let mut s = session(TREE);
    assert_eq!(
        run(&mut s, "var t = document.getElementById('t'); var log = []; t.onclick = function(e){ log.push('h' + (this === t)); }; t.addEventListener('click', function(){ log.push('l'); });
          t.dispatchEvent(new Event('click')); var first = log.join(); t.onclick = null; t.dispatchEvent(new Event('click')); [first, log.join(), String(t.onclick)].join(';')"),
        "hlt".replace("hlt", "htrue,l;htrue,l,l;null")
    );
    // false를 돌려주면 취소된다
    assert_eq!(run(&mut s, "t.onsubmit = function(){ return false; }; var ev = new Event('submit', { cancelable: true }); t.dispatchEvent(ev); String(ev.defaultPrevented)"), "true");
    // window.onerror는 (message, source, line, col, error) 인자를 받고 true면 보고를 막는다
    assert_eq!(
        run(&mut s, "var got; window.onerror = function(m, src, l, c, err){ got = m + '|' + (err instanceof Error); return true; };
          setTimeout(function(){ throw new Error('late'); }, 0); 'set'"),
        "set"
    );
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "got"), "late|true");
    assert!(s.script_errors().iter().all(|e| e.message != "late"), "a handled error must not be recorded");
    // 처리하지 않은 오류는 기록된다
    run(&mut s, "window.onerror = null; setTimeout(function(){ throw new Error('unhandled'); }, 0)");
    settle(&mut s, 50);
    assert!(s.script_errors().iter().any(|e| e.message == "unhandled"));
}

#[test]
fn lifecycle_events_and_ready_state() {
    let mut s = session(TREE);
    run(&mut s, "var log = []; document.addEventListener('readystatechange', function(){ log.push('rs:' + document.readyState); }); document.addEventListener('DOMContentLoaded', function(e){ log.push('dcl:' + e.bubbles); }); window.addEventListener('DOMContentLoaded', function(){ log.push('win-dcl'); }); window.addEventListener('load', function(e){ log.push('load:' + (e.target === document)); }); document.addEventListener('load', function(){ log.push('doc-load'); }, true);");
    s.lifecycle("interactive").expect("interactive");
    s.lifecycle("complete").expect("complete");
    // load 이벤트는 문서를 지나 가지 않고 window에서만 불린다
    assert_eq!(run(&mut s, "log.join()"), "rs:interactive,dcl:true,win-dcl,rs:complete,load:true");
}
