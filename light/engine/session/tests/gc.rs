//! 강제 GC 시험(설계 문서 3.2: 이 네 시험이 통과하기 전에는 wrapper 캐시 최적화를 합치지 않는다).
//! `force-gc` 기능(자기 자신을 dev-dependency로 다시 의존해 켠다)으로 노출된 `Session::collect`/`force_gc`를 쓴다.
//! WeakRef는 만들거나 읽은 작업이 끝날 때까지 대상을 붙잡으므로(KeepDuringJob) 관찰은 항상 GC와 다른 `eval`에서 한다.
mod common;
use common::*;

#[test]
fn gc_1_expando_survives_when_every_js_reference_is_dropped() {
    let mut s = session(PAGE);
    run(&mut s, "(function(){ var el = document.createElement('div'); el.id = 'e1'; document.body.appendChild(el); el.expando = { v: 42 }; el.sym = Symbol.for('s'); globalThis.w = new WeakRef(el); })()");
    for _ in 0..3 {
        s.collect();
    }
    // wrapper를 다시 찾으면 같은 객체이고 expando가 그대로다
    assert_eq!(run(&mut s, "var e = document.getElementById('e1'); String(e.expando.v) + ',' + String(e.sym === Symbol.for('s')) + ',' + String(w.deref() === e)"), "42,true,true");
    // 문서에 달린 채라면 arena 노드도 남아 있다
    assert!(s.live_nodes() > 0);
}

#[test]
fn gc_2_listener_fires_exactly_once_after_wrapper_references_are_dropped() {
    let mut s = session(PAGE);
    run(&mut s, "globalThis.hits = 0; (function(){ var el = document.getElementById('a'); el.addEventListener('ping', function(e){ hits++; }); el.parentNode.addEventListener('ping', function(){ hits += 10; }); })()");
    for _ in 0..3 {
        s.collect();
    }
    assert_eq!(run(&mut s, "document.getElementById('a').dispatchEvent(new Event('ping', { bubbles: true })); String(hits)"), "11");
    // 두 번째 디스패치도 정확히 한 번씩
    assert_eq!(run(&mut s, "document.getElementById('a').dispatchEvent(new Event('ping')); String(hits)"), "12");
}

#[test]
fn gc_3_repeated_subtree_create_and_remove_does_not_grow() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.build = function(){
           var root = document.createElement('section');
           for (var i = 0; i < 40; i++) {
             var row = document.createElement('div');
             row.className = 'row';
             row.expando = { i: i, payload: new Array(50).fill(i) };
             row.addEventListener('click', function(){ return row; });
             for (var j = 0; j < 10; j++) { var c = document.createElement('span'); c.textContent = 't' + j; row.appendChild(c); }
             root.appendChild(row);
           }
           document.body.appendChild(root);
           globalThis.keep = root.childNodes[3];
           root.remove();
           globalThis.keep = null;
         }",
    );
    let baseline_nodes = {
        s.collect();
        s.live_nodes()
    };
    let mut nodes = Vec::new();
    let mut heaps = Vec::new();
    for _ in 0..12 {
        run(&mut s, "build()");
        let st = s.collect();
        assert!(st.freed > 0, "each round must free its detached subtree");
        nodes.push(s.live_nodes());
        s.collect();
        heaps.push(s.heap_used());
    }
    assert!(nodes.iter().all(|&n| n == baseline_nodes), "arena live nodes must not grow: baseline {baseline_nodes}, got {nodes:?}");
    // 힙은 워밍업 뒤로 계속 늘지 않는다(몇 번의 GC 잔여는 허용)
    let warm = heaps[3] as f64;
    let last = *heaps.last().unwrap() as f64;
    assert!(last < warm * 1.25 + 512.0 * 1024.0, "heap grew: {heaps:?}");
    let js = s.js_stats();
    assert!(js.cached < 200, "wrapper cache must be pruned: {js:?}");
}

#[test]
fn gc_4_detached_cycle_between_node_and_listener_closure_is_collected() {
    let mut s = session(PAGE);
    let before = {
        s.collect();
        s.live_nodes()
    };
    run(
        &mut s,
        "(function(){
           var d = document.createElement('div');
           var child = document.createElement('span');
           d.appendChild(child);
           d.addEventListener('click', function(){ return [d, child]; });   // 리스너 클로저가 노드를 붙잡는다
           child.expando = d;                                               // 노드끼리도 서로 붙잡는다
           globalThis.wd = new WeakRef(d);
           globalThis.wc = new WeakRef(child);
         })()",
    );
    assert!(s.live_nodes() >= before + 2);
    s.collect();
    s.collect();
    assert_eq!(run(&mut s, "String(wd.deref() === undefined) + ',' + String(wc.deref() === undefined)"), "true,true");
    s.collect();
    assert_eq!(s.live_nodes(), before, "the arena must reclaim the detached subtree");
}

#[test]
fn detached_tree_state_survives_while_any_wrapper_of_that_tree_is_held() {
    // 분리된 트리의 한 wrapper만 쥐고 있어도 같은 트리의 다른 wrapper(expando)가 산다(트리 단위 그룹)
    let mut s = session(PAGE);
    run(&mut s, "(function(){ var root = document.createElement('div'); var kid = document.createElement('b'); root.appendChild(kid); kid.expando = 'alive'; globalThis.held = root; })()");
    for _ in 0..3 {
        s.collect();
    }
    assert_eq!(run(&mut s, "held.firstChild.expando"), "alive");
    // 쥐고 있는 것을 놓으면 모두 회수된다
    run(&mut s, "globalThis.wk = new WeakRef(held.firstChild); held = null;");
    s.collect();
    s.collect();
    assert_eq!(run(&mut s, "String(wk.deref() === undefined)"), "true");
}

#[test]
fn removed_then_reinserted_node_keeps_its_state() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.holder = document.getElementById('root');
         globalThis.kk = document.createElement('i'); kk.expando = 9;
         kk.addEventListener('q', function(){ globalThis.q = (globalThis.q || 0) + 1; });
         holder.appendChild(kk); kk.remove();",
    );
    for _ in 0..3 {
        s.collect();
    }
    run(&mut s, "holder.appendChild(kk);");
    for _ in 0..3 {
        s.collect();
    }
    assert_eq!(run(&mut s, "kk.dispatchEvent(new Event('q')); kk.expando + ':' + (holder.lastElementChild === kk) + ':' + q"), "9:true:1");
}

// ---- AbortSignal.any의 의존 그래프는 납작하고, 리스너가 있는 의존 신호는 원본이 살아 있는 동안 산다

fn collect_twice(s: &mut tabripple_read_session::Session) {
    for _ in 0..2 {
        s.collect();
        s.force_gc();
    }
}

#[test]
fn nested_any_keeps_propagating_after_the_middle_signal_is_collected() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.c = new AbortController(); globalThis.fired = 0; globalThis.mid = null;
         globalThis.outer = (function(){ var inner = AbortSignal.any([c.signal]); globalThis.wInner = new WeakRef(inner); return AbortSignal.any([inner]); })();
         outer.addEventListener('abort', function(){ fired++; });",
    );
    collect_twice(&mut s);
    // 가운데 신호는 아무도 쥐고 있지 않으므로 회수된다. 바깥 신호는 원본에 직접 매달려 있어 끊기지 않는다
    assert_eq!(run(&mut s, "String(wInner.deref() === undefined)"), "true");
    assert_eq!(run(&mut s, "c.abort(); [outer.aborted, fired, outer.reason === c.signal.reason].join()"), "true,1,true");
    // 의존 신호가 의존 신호를 낳는 세 겹도 같다
    run(
        &mut s,
        "globalThis.c2 = new AbortController(); globalThis.hit = 0;
         globalThis.deep = (function(){ var a = AbortSignal.any([c2.signal]); var b = AbortSignal.any([a]); return AbortSignal.any([b, a]); })();
         deep.onabort = function(){ hit++; };",
    );
    collect_twice(&mut s);
    assert_eq!(run(&mut s, "c2.abort(); [deep.aborted, hit].join()"), "true,1");
}

#[test]
fn a_dependent_signal_with_listeners_survives_while_its_source_lives_and_one_without_is_collected() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.c = new AbortController(); globalThis.fired = 0;
         (function(){
           AbortSignal.any([c.signal]).addEventListener('abort', function(){ fired += 1; });
           AbortSignal.any([c.signal]).onabort = function(){ fired += 10; };
           var el = document.getElementById('a'); el.addEventListener('x', function(){}, { signal: AbortSignal.any([c.signal]) });
           globalThis.wPlain = new WeakRef(AbortSignal.any([c.signal]));
         })();",
    );
    collect_twice(&mut s);
    assert_eq!(run(&mut s, "String(wPlain.deref() === undefined)"), "true");
    assert_eq!(run(&mut s, "c.abort(); String(fired)"), "11");
    // 끊긴 뒤에는 원본이 더 이상 붙잡지 않는다(다시 끊을 수 없는 신호를 쥐고 있지 않는다)
    collect_twice(&mut s);
}

#[test]
fn dependent_signals_are_marked_aborted_before_the_source_abort_event_runs() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "var a = new AbortController(); var d1 = AbortSignal.any([a.signal]); var d2 = AbortSignal.any([a.signal]); var log = [];
             a.signal.addEventListener('abort', function(){ log.push('src:' + d1.aborted + d2.aborted); });
             d1.addEventListener('abort', function(){ log.push('d1'); }); d2.addEventListener('abort', function(){ log.push('d2'); });
             a.abort(); log.join()"
        ),
        "src:truetrue,d1,d2"
    );
}


#[test]
fn a_dependent_signal_is_collected_once_its_listeners_and_algorithms_are_removed() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.c = new AbortController(); globalThis.ws = [];
         (function(){
           var el = document.getElementById('a');
           var f = function(){};
           var d1 = AbortSignal.any([c.signal]); d1.addEventListener('abort', f); d1.removeEventListener('abort', f); ws.push(new WeakRef(d1));
           var d2 = AbortSignal.any([c.signal]); d2.onabort = function(){}; d2.onabort = null; ws.push(new WeakRef(d2));
           var d3 = AbortSignal.any([c.signal]); var ac = new AbortController();
           d3.addEventListener('abort', f, { signal: ac.signal }); ac.abort(); ws.push(new WeakRef(d3));
           var d4 = AbortSignal.any([c.signal]); el.addEventListener('x', f, { signal: d4 }); el.removeEventListener('x', f); ws.push(new WeakRef(d4));
           var d5 = AbortSignal.any([c.signal]); d5.addEventListener('abort', f, { once: true }); d5.dispatchEvent(new Event('abort')); ws.push(new WeakRef(d5));
         })();",
    );
    collect_twice(&mut s);
    assert_eq!(run(&mut s, "ws.map(function(w){ return w.deref() === undefined; }).join()"), "true,true,true,true,true");
    // 다시 리스너를 붙인 신호는 다시 붙잡힌다
    run(&mut s, "globalThis.fired = 0; (function(){ var d = AbortSignal.any([c.signal]); d.onabort = function(){ fired++; }; d.onabort = null; d.onabort = function(){ fired += 2; }; })();");
    collect_twice(&mut s);
    assert_eq!(run(&mut s, "c.abort(); String(fired)"), "2");
}
