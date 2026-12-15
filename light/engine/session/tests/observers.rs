//! MutationObserver. 근거: WHATWG DOM 4.3. 알림은 변경마다가 아니라 microtask에서 한 번에 전달된다.
mod common;
use common::*;

#[test]
fn child_list_attributes_and_character_data_records() {
    let mut s = session(PAGE);
    let first = run(
        &mut s,
        "var recs = []; var r = document.getElementById('root'); var a = document.getElementById('a');
         var mo = new MutationObserver(function(list, obs){ recs.push(...list.map(function(x){ return x.type + ':' + x.target.nodeName + ':' + (x.attributeName || '') + ':' + String(x.oldValue) + ':' + x.addedNodes.length + '/' + x.removedNodes.length; })); recs.push('cb' + (obs === mo)); });
         mo.observe(r, { childList: true, attributes: true, characterData: true, subtree: true, attributeOldValue: true, characterDataOldValue: true });
         r.appendChild(document.createElement('i'));
         a.setAttribute('title', 'T'); a.setAttribute('title', 'U'); a.removeAttribute('title');
         a.firstChild.data = 'HELLO';
         r.lastChild.remove();
         recs.length",
    );
    // 스크립트가 도는 동안에는 전달되지 않고(결과 0), 스크립트가 끝난 뒤의 microtask checkpoint에서 한꺼번에 전달된다
    assert_eq!(first, "0");
    assert_eq!(
        run(&mut s, "recs.join(' ')"),
        "childList:DIV::null:1/0 attributes:P:title:null:0/0 attributes:P:title:T:0/0 attributes:P:title:U:0/0 characterData:#text::hello:0/0 childList:DIV::null:0/1 cbtrue"
    );
}

#[test]
fn options_filter_subtree_take_records_and_disconnect() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
        &mut s,
        "var seen = []; var r = document.getElementById('root'); var a = document.getElementById('a'); var b = document.getElementById('b');
         var mo = new MutationObserver(function(l){ seen.push(l.length); });
         mo.observe(r, { attributes: true, attributeFilter: ['title'] });
         a.setAttribute('title', 'x'); a.setAttribute('class', 'y'); r.setAttribute('title', 'r'); r.setAttribute('id', 'rr');
         mo.takeRecords().map(function(x){ return x.attributeName + ':' + x.target.id; }).join()",
        ),
        // 하위 트리가 아니면 자식의 변경은 보지 않는다; 필터에 없는 속성도 보지 않는다
        "title:rr"
    );
    assert_eq!(run(&mut s, "String(mo.takeRecords().length)"), "0");
    s.run_microtasks().unwrap();
    assert_eq!(run(&mut s, "seen.length"), "0");
    run(&mut s, "mo.observe(r, { attributes: true, subtree: true }); a.setAttribute('k', '1'); mo.disconnect(); a.setAttribute('k', '2');");
    s.run_microtasks().unwrap();
    assert_eq!(run(&mut s, "seen.length"), "0");
    // 관찰 옵션 검증
    for bad in ["{}", "{ attributeOldValue: true, attributes: false }", "{ attributeFilter: ['x'], attributes: false }", "{ characterDataOldValue: true, characterData: false }"] {
        let src = format!("try {{ new MutationObserver(function(){{}}).observe(document.body, {bad}); 'no' }} catch (e) {{ e.constructor.name }}");
        assert_eq!(run(&mut s, &src), "TypeError", "{bad}");
    }
    assert_eq!(run(&mut s, "try { new MutationObserver(); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    assert_eq!(run(&mut s, "try { new MutationObserver(function(){}).observe({}); 'no' } catch (e) { e.constructor.name }"), "TypeError");
}

#[test]
fn removed_subtree_changes_are_delivered_through_transient_registrations() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "var log = []; var r = document.getElementById('root'); var a = document.getElementById('a');
         var mo = new MutationObserver(function(l){ log.push(...l.map(function(x){ return x.type + ':' + x.target.nodeName; })); });
         mo.observe(r, { childList: true, attributes: true, subtree: true });
         a.remove(); a.setAttribute('title', 'after removal');",
    );
    s.run_microtasks().unwrap();
    // 떨어져 나간 노드 안의 변경도 알림 전까지는 계속 관찰된다
    assert_eq!(run(&mut s, "log.join()"), "childList:DIV,attributes:P");
    run(&mut s, "log = []; a.setAttribute('title', 'later');");
    s.run_microtasks().unwrap();
    // 알림이 한 번 지난 뒤에는 일시 등록이 사라진다
    assert_eq!(run(&mut s, "log.join()"), "");
}

#[test]
fn inner_html_and_text_content_produce_one_record_each() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "var log = []; var r = document.getElementById('root');
         new MutationObserver(function(l){ log.push(...l.map(function(x){ return x.addedNodes.length + '/' + x.removedNodes.length; })); }).observe(r, { childList: true });
         r.innerHTML = '<b>1</b><b>2</b><b>3</b>'; r.textContent = 'plain'; r.append('a', 'b');",
    );
    s.run_microtasks().unwrap();
    assert_eq!(run(&mut s, "log.join()"), "3/2,1/3,2/0");
}

#[test]
fn observer_callbacks_run_in_creation_order_and_may_mutate_further() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "var log = []; var r = document.getElementById('root');
         var m2 = new MutationObserver(function(){ log.push('m2'); });
         var m1 = new MutationObserver(function(){ log.push('m1'); if (log.length < 4) r.appendChild(document.createElement('x')); });
         m1.observe(r, { childList: true }); m2.observe(r, { childList: true });
         r.appendChild(document.createElement('y'));",
    );
    s.run_microtasks().unwrap();
    // 생성 순서(m2가 먼저 만들어졌다)로 전달되고, 콜백 안의 변경은 다음 바퀴로 이어진다
    assert_eq!(run(&mut s, "log.join()"), "m2,m1,m2,m1");
}

#[test]
fn recursive_observer_is_stopped_by_the_round_limit() {
    use tabripple_read_session::{EvalError, Limit, Limits, SessionConfig};
    let mut s = session_with(PAGE, SessionConfig { virtual_time: true, limits: Limits { max_observer_rounds: 500, ..Default::default() }, ..Default::default() });
    // 콜백이 같은 대상을 계속 바꾸면 스크립트 뒤의 microtask checkpoint가 끝나지 않으므로 한도로 끊긴다
    let err = run_err(
        &mut s,
        "var r = document.getElementById('root'); var n = 0;
         var mo = new MutationObserver(function(){ n++; r.appendChild(document.createElement('x')); });
         mo.observe(r, { childList: true }); r.appendChild(document.createElement('seed'));",
    );
    assert_eq!(err, EvalError::Halted(Limit::MutationLoop));
}

// ---- 일시 등록·겹친 등록·조각 기록 (검수 반영)

#[test]
fn transient_registrations_end_at_the_next_notify_even_without_records() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.seen = []; var r = document.getElementById('root'); globalThis.a = document.getElementById('a');
         var mo = new MutationObserver(function(l){ seen.push(...l.map(function(x){ return x.attributeName + '=' + x.target.id; })); });
         mo.observe(r, { attributes: true, subtree: true });
         a.remove();",
    );
    // 떼어 낸 뒤 변경이 없었던 노드(관찰자는 childList를 보지 않아 기록도 없다)도 알림이 한 번 지나가면 일시 등록이 지워진다.
    // 예전에는 기록이 없는 관찰자의 일시 등록이 영영 남아 한참 뒤의 변경까지 전달했다
    run(&mut s, "a.setAttribute('title', 'later');");
    assert_eq!(run(&mut s, "seen.join()"), "");
    // 떼어 낸 직후 같은 스크립트 안의 변경은 알림 전이므로 일시 등록으로 계속 본다
    run(&mut s, "var b = document.getElementById('b'); b.remove(); b.setAttribute('title', 'sync');");
    assert_eq!(run(&mut s, "seen.join()"), "title=b");
}

#[test]
fn transient_registrations_do_not_keep_removed_nodes_alive() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.mo = new MutationObserver(function(){}); mo.observe(document.body, { attributes: true, subtree: true });
         (function(){ var x = document.createElement('div'); document.body.appendChild(x); x.remove(); globalThis.w = new WeakRef(x); })();",
    );
    s.collect();
    s.force_gc();
    assert_eq!(run(&mut s, "String(w.deref() === undefined)"), "true");
}

#[test]
fn overlapping_registrations_keep_old_value_when_any_asks_for_it() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.got = []; var r = document.getElementById('root'); var a = document.getElementById('a');
         var mo = new MutationObserver(function(l){ got.push(...l.map(function(x){ return String(x.oldValue); })); });
         mo.observe(a, { attributes: true, attributeOldValue: true });
         mo.observe(r, { attributes: true, subtree: true });
         a.setAttribute('title', 'x'); a.setAttribute('title', 'y');",
    );
    assert_eq!(run(&mut s, "got.join()"), "null,x");
    // 요청한 등록이 없으면 옛 값은 null이다
    run(&mut s, "got = []; var m2 = new MutationObserver(function(l){ got.push(...l.map(function(x){ return String(x.oldValue); })); }); m2.observe(a, { attributes: true }); m2.observe(r, { attributes: true, subtree: true }); a.setAttribute('title', 'z');");
    assert_eq!(run(&mut s, "got.join()"), "y,null");
}

#[test]
fn inserting_a_fragment_records_the_removal_on_the_fragment() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.log = []; var f = document.createDocumentFragment(); f.append(document.createElement('x'), document.createElement('y'));
         var mo = new MutationObserver(function(l){ l.forEach(function(x){ log.push(x.target.nodeName + ':' + x.addedNodes.length + '/' + x.removedNodes.length); }); });
         mo.observe(f, { childList: true }); mo.observe(document.body, { childList: true });
         document.body.appendChild(f);",
    );
    assert_eq!(run(&mut s, "log.join()"), "#document-fragment:0/2,BODY:2/0");
    // replaceChildren에 조각을 넘길 때도 같다
    run(
        &mut s,
        "log = []; var g = document.createDocumentFragment(); g.append(document.createElement('q'));
         var m2 = new MutationObserver(function(l){ l.forEach(function(x){ log.push(x.target.nodeName + ':' + x.addedNodes.length + '/' + x.removedNodes.length); }); });
         m2.observe(g, { childList: true }); m2.observe(document.getElementById('root'), { childList: true });
         document.getElementById('root').replaceChildren(g);",
    );
    assert_eq!(run(&mut s, "log.join()"), "#document-fragment:0/1,DIV:1/2");
}

#[test]
fn transient_registrations_are_removed_per_observer_right_before_that_observers_delivery() {
    let mut s = session(PAGE);
    // A는 childList도 본다(기록이 생겨 알림이 돈다), B는 속성만 본다. A가 먼저 만들어져 먼저 알림을 받는다.
    // A의 콜백이 도는 동안 B의 일시 등록은 아직 살아 있으므로 떼어 낸 노드의 변경이 B의 기록이 된다(예전에는 알림 시작 때 모두 지웠다).
    run(
        &mut s,
        "globalThis.log = []; var x = document.getElementById('a');
         var A = new MutationObserver(function(l){ log.push('A:' + l.map(function(r){ return r.type; }).join('+')); x.setAttribute('title', 'from-A'); });
         var B = new MutationObserver(function(l){ log.push('B:' + l.map(function(r){ return r.type + '/' + r.attributeName; }).join('+')); });
         A.observe(document.body, { childList: true, attributes: true, subtree: true });
         B.observe(document.body, { attributes: true, subtree: true });
         x.remove();",
    );
    // A는 자기 일시 등록이 이미 지워졌으므로 자기 변경을 보지 않는다
    assert_eq!(run(&mut s, "log.join()"), "A:childList,B:attributes/title");
    // 알림이 끝나면 B의 일시 등록도 지워진다
    run(&mut s, "log = []; x.setAttribute('title', 'after');");
    assert_eq!(run(&mut s, "log.join()"), "");
}
