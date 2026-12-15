//! 이벤트 보조 구조(abort 알고리즘)와 탐색·문서 수명 주기 회귀 시험.
mod common;
use common::*;

const INITIAL: &str = "https://example.test/dir/page.html?q=1";

// ---- 16. abort 알고리즘은 공개 리스너가 아니다

#[test]
fn an_abort_listener_cannot_stop_signal_bound_listener_removal() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "var ac = new AbortController(); var hits = 0;
             ac.signal.addEventListener('abort', function(e){ e.stopImmediatePropagation(); });
             var el = document.getElementById('a');
             el.addEventListener('x', function(){ hits++; }, { signal: ac.signal });
             ac.abort(); el.dispatchEvent(new Event('x')); String(hits)"
        ),
        "0"
    );
    // abort 이벤트의 순서: 알고리즘(리스너 제거)이 먼저, 그다음 이벤트
    assert_eq!(
        run(
            &mut s,
            "var ac2 = new AbortController(); var seen = [];
             var el2 = document.getElementById('b');
             el2.addEventListener('y', function(){ seen.push('y'); }, { signal: ac2.signal });
             ac2.signal.addEventListener('abort', function(){ el2.dispatchEvent(new Event('y')); seen.push('abort'); });
             ac2.abort(); seen.join()"
        ),
        "abort"
    );
    // any()로 합친 신호도 끊긴다
    assert_eq!(
        run(&mut s, "var a = new AbortController(); var any = AbortSignal.any([a.signal]); var fired = 0; any.addEventListener('abort', function(){ fired++; }); a.abort(); String(fired) + String(any.aborted)"),
        "1true"
    );
}

// ---- 17. 지운 리스너는 신호가 붙잡지 않는다

#[test]
fn removed_signal_bound_listeners_are_not_retained_by_the_signal() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.ac = new AbortController();
         (function(){
           var el = document.getElementById('a');
           var f = function(){}; el.addEventListener('x', f, { signal: ac.signal }); el.removeEventListener('x', f); globalThis.w1 = new WeakRef(f);
           var g = function(){}; el.addEventListener('y', g, { signal: ac.signal, once: true }); el.dispatchEvent(new Event('y')); globalThis.w2 = new WeakRef(g);
           var h = function(){}; el.addEventListener('z', h, { signal: ac.signal }); globalThis.w3 = new WeakRef(h);
         })()",
    );
    s.collect();
    s.force_gc();
    // 지우거나 한 번 실행된 리스너는 풀려나고, 아직 등록된 리스너는 남아 있다
    assert_eq!(run(&mut s, "String(w1.deref() === undefined) + ',' + String(w2.deref() === undefined) + ',' + String(w3.deref() !== undefined)"), "true,true,true");
}

// ---- 19~20. 탐색

#[test]
fn back_navigation_restores_the_initial_url() {
    let mut s = session(PAGE);
    run(&mut s, "globalThis.log = []; addEventListener('popstate', function(e){ log.push(String(e.state) + '@' + location.href); }); history.pushState({ a: 1 }, '', '/other'); history.pushState({ b: 2 }, '', '/third');");
    assert_eq!(run(&mut s, "location.pathname"), "/third");
    run(&mut s, "history.go(-2);");
    settle(&mut s, 10);
    assert_eq!(run(&mut s, "location.href"), INITIAL);
    assert_eq!(run(&mut s, "log.join()"), format!("null@{INITIAL}"));
    assert_eq!(s.url(), INITIAL);
    // 한 칸씩 앞으로·뒤로도 같은 주소를 돌려준다
    run(&mut s, "history.forward();");
    settle(&mut s, 10);
    assert_eq!(run(&mut s, "location.pathname + ':' + history.state.a"), "/other:1");
}

#[test]
fn fragment_location_replace_fires_hashchange_without_adding_an_entry() {
    let mut s = session(PAGE);
    run(&mut s, "globalThis.log = []; addEventListener('hashchange', function(e){ log.push(e.oldURL + '>' + e.newURL); }); globalThis.n0 = history.length; location.replace('#x');");
    // 스크립트가 도는 동안에는 이벤트가 오지 않는다
    assert_eq!(run(&mut s, "log.length + ':' + location.hash"), "0:#x");
    settle(&mut s, 10);
    assert_eq!(run(&mut s, "log.join()"), format!("{INITIAL}>{INITIAL}#x"));
    assert_eq!(run(&mut s, "String(history.length === n0)"), "true");
    // 같은 조각으로 다시 바꾸면 hashchange가 없다
    run(&mut s, "log = []; location.replace('#x');");
    settle(&mut s, 10);
    assert_eq!(run(&mut s, "String(log.length)"), "0");
}

// ---- 21~22. 문서 수명 주기

#[test]
fn microtasks_run_between_readystatechange_and_domcontentloaded() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.log = [];
         document.addEventListener('readystatechange', function(){ log.push('rsc:' + document.readyState); Promise.resolve().then(function(){ log.push('micro'); }); });
         document.addEventListener('DOMContentLoaded', function(){ log.push('dcl'); });
         window.addEventListener('load', function(){ log.push('load'); Promise.resolve().then(function(){ log.push('micro2'); }); });",
    );
    s.lifecycle("interactive").unwrap();
    assert_eq!(run(&mut s, "log.join()"), "rsc:interactive,micro,dcl");
    s.lifecycle("complete").unwrap();
    assert_eq!(run(&mut s, "log.join()"), "rsc:interactive,micro,dcl,rsc:complete,micro,load,micro2");
}

#[test]
fn window_load_event_targets_the_document() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.info = [];
         addEventListener('load', function(e){ info.push(String(e.target === document), String(e.currentTarget === window), String(e.eventPhase), String(e.isTrusted), String(e.composedPath()[0] === window)); });
         document.addEventListener('load', function(){ info.push('doc-listener'); });",
    );
    s.lifecycle("interactive").unwrap();
    s.lifecycle("complete").unwrap();
    assert_eq!(run(&mut s, "info.join()"), "true,true,2,true,true");
}
