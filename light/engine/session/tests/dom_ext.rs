//! 문서 밖 구조·메시지·애니메이션 API: DOMParser, DOMImplementation, Range, Element.animate, MessageChannel, BroadcastChannel, window.postMessage,
//! blob URL, 추가 요소 인터페이스와 제약 검증. 근거: WHATWG DOM 5(Range), DOM Parsing, Web Animations, HTML 9.4·8.3·4.10.15.3.
mod common;
use common::{run, run_err, session, settle, PAGE};

#[test]
fn dom_parser_builds_a_detached_html_document_that_can_be_queried_and_imported() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "const d = new DOMParser().parseFromString('<!doctype html><title>T &amp; U</title><div id=box class=k><p>one</p><p>two</p></div><script>1</script>', 'text/html');
             const a = d.getElementById('box');
             [d.nodeType, d.title, d.documentElement.localName, d.head.localName, d.body.children.length, a.className, d.querySelectorAll('p').length, d.querySelector('html') === d.documentElement,
              d.body.firstElementChild === a, document.getElementById('box'), d.contentType, d.defaultView, a.ownerDocument === document, d.doctype, d.getElementsByTagName('p').length].join()"
        ),
        "9,T & U,html,head,2,k,2,true,true,,text/html,,true,,2"
    );
    // 가져와서 문서에 붙이면 내용이 들어오고, 스크립트는 실행되지 않는다
    assert_eq!(
        run(
            &mut s,
            "window.ran = false; const d2 = new DOMParser().parseFromString('<p id=x>hello</p><script>ran = true</script>', 'text/html');
             document.body.appendChild(document.importNode(d2.getElementById('x'), true)); document.body.appendChild(d2.querySelector('script'));
             [document.getElementById('x').textContent, ran].join()"
        ),
        "hello,false"
    );
    // 형식은 열거형이고, XML 계열은 이 읽기가 풀지 못한다
    assert_eq!(run(&mut s, "const r = []; for (const t of ['text/plain', 'application/xml']) { try { new DOMParser().parseFromString('<a/>', t); } catch (e) { r.push(e.name); } } r.join()"), "TypeError,NotSupportedError");
}

#[test]
fn xml_serializer_writes_xhtml_with_one_namespace_declaration_and_explicit_empty_tags() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "const f = document.createDocumentFragment(); const d = document.createElement('div'); d.setAttribute('title', 'a\"b&c'); d.innerHTML = 'x &lt; y<br><span></span><!--c--><svg><circle r=1></circle></svg>'; f.append(d, document.createTextNode('t&u'));
             new XMLSerializer().serializeToString(f)"
        ),
        "<div xmlns=\"http://www.w3.org/1999/xhtml\" title=\"a&quot;b&amp;c\">x &lt; y<br /><span></span><!--c--><svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"1\"/></svg></div>t&amp;u"
    );
}

#[test]
fn document_implementation_creates_html_documents() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "const d = document.implementation.createHTMLDocument('hi'); d.body.innerHTML = '<b>x</b>';
             [d.title, d.body.innerHTML, document.implementation.hasFeature(), d.documentElement.localName, document.implementation === document.implementation].join()"
        ),
        "hi,<b>x</b>,true,html,true"
    );
}

#[test]
fn range_selects_clones_deletes_and_makes_contextual_fragments() {
    let mut s = session("<!doctype html><body><div id=d>0<b id=b>bold</b>2<i>it</i></div><p id=p>hello world</p>");
    assert_eq!(
        run(
            &mut s,
            "const r = document.createRange(); const d = document.getElementById('d'), p = document.getElementById('p');
             const out = [r.collapsed, r.startContainer === document];
             r.selectNodeContents(d); out.push(r.startOffset, r.endOffset, r.commonAncestorContainer === d, r.collapsed);
             r.selectNode(document.getElementById('b')); out.push(r.startContainer === d, r.startOffset, r.endOffset);
             r.setStart(p.firstChild, 6); r.setEnd(p.firstChild, 11); out.push(r.toString());
             const clone = r.cloneContents(); out.push(clone.textContent);
             r.deleteContents(); out.push(p.textContent, r.collapsed);
             r.collapse(true); out.push(r.startOffset);
             r.setStart(d, 3); out.push(r.endContainer === d, r.endOffset >= 3);
             const c = r.cloneRange(); out.push(c !== r, c.startOffset === r.startOffset);
             out.join()"
        ),
        "true,true,0,4,true,false,true,1,2,world,world,hello ,true,6,false,true,true,true"
    );
    assert_eq!(
        run(
            &mut s,
            "const r2 = document.createRange(); r2.selectNodeContents(document.getElementById('d'));
             const f = r2.createContextualFragment('<u>a</u>text<s>b</s>'); [f.nodeType, f.childNodes.length, f.firstChild.localName, f.querySelectorAll('u,s').length].join()"
        ),
        "11,3,u,2"
    );
    // 컨테이너에 걸친 삭제는 이 읽기에서 풀지 않는다
    assert!(format!("{:?}", run_err(&mut s, "const r3 = document.createRange(); r3.setStart(document.getElementById('d'), 0); r3.setEnd(document.getElementById('p'), 1); r3.deleteContents();")).contains("NotSupportedError"));
}

/// Range는 살아 있다(DOM "live ranges"): 노드가 들어오고 나가거나 글자가 바뀌면 끝점이 규칙대로 따라 움직인다.
#[test]
fn ranges_follow_insertions_removals_and_text_changes() {
    let mut s = session("<!doctype html><body><div id=d>0<b id=b>bold</b>2<i id=i>it</i></div><p id=p>hello world</p><p id=q>abcdef</p>");
    run(
        &mut s,
        "globalThis.d = document.getElementById('d'); globalThis.b = document.getElementById('b'); globalThis.p = document.getElementById('p'); globalThis.q = document.getElementById('q');
         globalThis.pos = (r) => [r.startContainer.nodeName, r.startOffset, r.endContainer.nodeName, r.endOffset].join(':'); 0",
    );
    // 삽입: 기준 자식 뒤의 끝점이 밀린다(기준 자식 앞과 기준 자식 자리 자체는 그대로)
    assert_eq!(
        run(&mut s, "globalThis.r = document.createRange(); r.setStart(d, 2); r.setEnd(d, 3); const before = pos(r); d.insertBefore(document.createElement('u'), d.firstChild); [before, pos(r)].join('|')"),
        "DIV:2:DIV:3|DIV:3:DIV:4"
    );
    run(&mut s, "d.appendChild(document.createElement('em')); 0");
    assert_eq!(run(&mut s, "pos(r)"), "DIV:3:DIV:4");
    // 제거: 뒤쪽 끝점이 당겨진다. 끝점이 들어 있던 노드를 떼면 (부모, 그 자리)로 온다
    assert_eq!(run(&mut s, "d.removeChild(d.firstChild); pos(r)"), "DIV:2:DIV:3");
    assert_eq!(
        run(&mut s, "globalThis.rb = document.createRange(); rb.setStart(b.firstChild, 1); rb.setEnd(b.firstChild, 3); d.removeChild(b); pos(rb) + '|' + pos(r)"),
        "DIV:1:DIV:1|DIV:1:DIV:2"
    );
    // 글자 바꾸기(replaceData·insertData·deleteData): 바뀐 구간 안의 끝점은 구간 시작으로, 뒤의 끝점은 길이 차이만큼 움직인다
    assert_eq!(
        run(&mut s, "globalThis.t = p.firstChild; globalThis.rt = document.createRange(); rt.setStart(t, 2); rt.setEnd(t, 8); t.replaceData(0, 3, 'XY'); pos(rt)"),
        "#text:0:#text:7"
    );
    assert_eq!(run(&mut s, "t.insertData(1, 'abc'); pos(rt)"), "#text:0:#text:10");
    assert_eq!(run(&mut s, "t.deleteData(1, 5); pos(rt)"), "#text:0:#text:5");
    assert_eq!(run(&mut s, "t.data = 'new'; pos(rt)"), "#text:0:#text:0");
    // splitText: 쪼갠 지점 뒤의 끝점은 새 노드로 가고, 쪼갠 노드 바로 뒤를 가리키던 부모의 끝점은 하나 늘어난다
    assert_eq!(
        run(&mut s, "globalThis.u = q.firstChild; globalThis.r4 = document.createRange(); r4.setStart(u, 1); r4.setEnd(u, 5); globalThis.r5 = document.createRange(); r5.setStart(q, 1); r5.setEnd(q, 1); globalThis.tail = u.splitText(3); [pos(r4), pos(r5), r4.endContainer === tail].join('|')"),
        "#text:1:#text:2|P:2:P:2|true"
    );
    // normalize: 합쳐지는 글자 노드 안의 끝점은 합친 노드 안으로 들어오고, 그 자리를 가리키던 부모의 끝점도 같다
    assert_eq!(
        run(&mut s, "globalThis.r7 = document.createRange(); r7.setStart(q, 1); r7.setEnd(q, 1); q.normalize(); [pos(r4), pos(r5), pos(r7), q.childNodes.length, u.data].join('|')"),
        "#text:1:#text:5|P:1:P:1|#text:3:#text:3|1|abcdef"
    );
    // replaceChildren·textContent: 지워진 내용 안과 부모 위의 끝점은 (부모, 0)이 된다
    assert_eq!(
        run(&mut s, "globalThis.ri = document.createRange(); ri.setStart(document.getElementById('i').firstChild, 1); ri.setEnd(d, 1); d.textContent = 'x'; pos(ri) + '|' + d.childNodes.length"),
        "DIV:0:DIV:0|1"
    );
    // 다른 부모로 옮기면 옛 부모에서 떼는 규칙이 먼저 적용되고 새 부모의 삽입 규칙이 따른다
    assert_eq!(
        run(&mut s, "globalThis.src = document.createElement('div'); src.innerHTML = '<a>1</a><a>2</a><a>3</a>'; const rs = document.createRange(); rs.setStart(src, 2); rs.setEnd(src, 3); const mid = src.childNodes[1]; const hop = document.createRange(); hop.setStart(mid.firstChild, 0); hop.setEnd(mid.firstChild, 1); document.body.appendChild(mid); [pos(rs), pos(hop)].join('|')"),
        "DIV:1:DIV:2|DIV:1:DIV:1"
    );
    // Range.insertNode: 접힌 range는 넣은 노드를 감싸게 된다
    assert_eq!(
        run(&mut s, "globalThis.ra = document.createRange(); ra.setStart(d, 1); ra.collapse(true); const ins = document.createElement('s'); ra.insertNode(ins); pos(ra) + '|' + (d.childNodes[1] === ins)"),
        "DIV:1:DIV:2|true"
    );
}

/// DOM "insert"의 조각 단계: 조각의 자식을 모두 조각에서 떼므로(remove) 조각 위의 끝점은 (조각, 0)이 되고, 자식 안의 끝점도 자식을 따라 가지 않고 (조각, 0)이 된다.
/// 받는 부모의 기준 자식 뒤 끝점은 자식 수만큼 밀린다.
#[test]
fn inserting_a_fragment_empties_it_for_ranges_and_does_not_carry_ranges_inside_its_children() {
    let mut s = session("<!doctype html><body><div id=t><u></u></div>");
    run(
        &mut s,
        "globalThis.t = document.getElementById('t'); globalThis.pos = (r) => [r.startContainer.nodeName, r.startOffset, r.endContainer.nodeName, r.endOffset].join(':');
         globalThis.frag = document.createDocumentFragment(); frag.append(document.createElement('b'), document.createTextNode('hey'));
         globalThis.onFrag = document.createRange(); onFrag.setStart(frag, 1); onFrag.setEnd(frag, 2);
         globalThis.inChild = document.createRange(); inChild.setStart(frag.lastChild, 1); inChild.setEnd(frag.lastChild, 2);
         globalThis.after = document.createRange(); after.setStart(t, 1); after.setEnd(t, 1);
         t.insertBefore(frag, t.firstChild); 0",
    );
    assert_eq!(run(&mut s, "pos(onFrag)"), "#document-fragment:0:#document-fragment:0");
    assert_eq!(run(&mut s, "pos(inChild)"), "#document-fragment:0:#document-fragment:0");
    assert_eq!(run(&mut s, "pos(after)"), "DIV:3:DIV:3");
    // 끝에 붙일 때(기준 자식이 없을 때)도 조각 쪽 끝점은 같다
    assert_eq!(
        run(&mut s, "const f2 = document.createDocumentFragment(); f2.append(document.createElement('i')); const e2 = document.createRange(); e2.setStart(f2, 0); e2.setEnd(f2, 1); t.appendChild(f2); pos(e2)"),
        "#document-fragment:0:#document-fragment:0"
    );
}

/// Range.insertNode는 노드를 옛 부모에서 뗀 뒤에 새 끝 자리를 잰다(DOM 5 단계 13~15). 같은 부모 안의 자식을 옮겨도 끝 자리가 범위를 넘지 않는다.
#[test]
fn range_insert_node_moving_an_existing_child_keeps_the_end_in_bounds() {
    let mut s = session("<!doctype html><body><div id=p><a id=a1></a><a id=a2></a><a id=a3></a></div>");
    run(&mut s, "globalThis.p = document.getElementById('p'); globalThis.a1 = document.getElementById('a1'); globalThis.pos = (r) => [r.startContainer.nodeName, r.startOffset, r.endContainer.nodeName, r.endOffset].join(':'); 0");
    // 부모의 끝에 접힌 range: a1을 떼면 길이가 2가 되고 끝에 붙이면 3이 된다
    assert_eq!(
        run(&mut s, "const r = document.createRange(); r.setStart(p, 3); r.collapse(true); r.insertNode(a1); [pos(r), p.childNodes.length, p.lastChild === a1, r.endOffset <= p.childNodes.length].join('|')"),
        "DIV:2:DIV:3|3|true|true"
    );
    // 기준 자식 앞에 접힌 range: 앞 형제를 옮기면 뗀 뒤의 자리를 쓴다
    assert_eq!(
        run(&mut s, "const q = document.createRange(); q.setStart(p, 2); q.collapse(true); const first = p.firstChild; q.insertNode(first); [pos(q), p.childNodes[q.startOffset] === first].join('|')"),
        "DIV:1:DIV:2|true"
    );
    // 기준 노드 자신을 넣으면 그 다음 형제 앞에 둔다(자기 자신 앞에 넣지 않는다)
    assert_eq!(
        run(&mut s, "const w = document.createRange(); w.setStart(p, 1); w.collapse(true); const same = p.childNodes[1]; w.insertNode(same); [p.childNodes[1] === same, p.childNodes.length, w.endOffset <= p.childNodes.length].join()"),
        "true,3,true"
    );
    // 노드가 부모의 조상이면 아무것도 바꾸지 않고 던진다
    assert_eq!(
        run(&mut s, "const bad = document.createRange(); bad.setStart(a1, 0); bad.collapse(true); let n; try { bad.insertNode(p); n = 'inserted'; } catch (e) { n = e.name; } [n, p.parentNode === document.body].join()"),
        "HierarchyRequestError,true"
    );
}

/// 자식을 자기 후손으로 바꾸면(replaceChild·replaceWith) 자식을 뗄 때 후손 안의 끝점도 (부모, 자리)로 간다. 뒤따르는 "옛 부모에서 떼기"가 그 끝점을
/// 떼어진 자식 안으로 되돌리지 않는다.
#[test]
fn replacing_a_child_with_its_own_descendant_moves_ranges_to_the_parent() {
    let mut s = session("<!doctype html><body><div id=p><section id=s><em id=e>txt</em></section></div><div id=p2><section id=s2><em id=e2>abc</em></section></div>");
    run(&mut s, "globalThis.pos = (r) => [r.startContainer.nodeName, r.startOffset, r.endContainer.nodeName, r.endOffset].join(':'); 0");
    assert_eq!(
        run(&mut s, "const p = document.getElementById('p'), sec = document.getElementById('s'), e = document.getElementById('e'); const r = document.createRange(); r.setStart(e.firstChild, 1); r.setEnd(e.firstChild, 2); const rs = document.createRange(); rs.setStart(sec, 1); rs.setEnd(sec, 1); p.replaceChild(e, sec); [pos(r), pos(rs), p.firstChild === e, r.startContainer.isConnected].join('|')"),
        "DIV:0:DIV:0|DIV:0:DIV:0|true|true"
    );
    assert_eq!(
        run(&mut s, "const p2 = document.getElementById('p2'), s2 = document.getElementById('s2'), e2 = document.getElementById('e2'); const r2 = document.createRange(); r2.setStart(e2.firstChild, 0); r2.setEnd(e2.firstChild, 3); s2.replaceWith(e2); [pos(r2), p2.firstChild === e2].join('|')"),
        "DIV:0:DIV:0|true"
    );
}

/// replaceChildren(node)에서 node가 지워지는 부모 안에 있어도 끝점은 한 번만 옮겨진다((부모, 0)).
#[test]
fn replace_children_with_a_descendant_collapses_ranges_to_the_parent_once() {
    let mut s = session("<!doctype html><body><div id=p><section><em id=e>txt</em></section></div>");
    assert_eq!(
        run(&mut s, "const p = document.getElementById('p'), e = document.getElementById('e'); const r = document.createRange(); r.setStart(e.firstChild, 1); r.setEnd(e.firstChild, 2); p.replaceChildren(e); [r.startContainer.nodeName, r.startOffset, r.endContainer.nodeName, r.endOffset, p.childNodes.length].join(':')"),
        "DIV:0:DIV:0:1"
    );
}

/// 변경 하나는 영향 받는 range만 만진다: 관계없는 컨테이너에 range가 아무리 많아도 변경의 작업량은 그 수에 따르지 않는다. 작업량은 세션 장부에 오른다.
#[test]
fn live_ranges_are_indexed_by_container_and_charge_their_work() {
    let mut s = session("<!doctype html><body><div id=box></div><div id=other></div>");
    run(
        &mut s,
        "const box = document.getElementById('box'); globalThis.ts = []; for (let i = 0; i < 2000; i++) { const n = document.createTextNode('t' + i); box.appendChild(n); ts.push(n); }
         globalThis.rs = []; for (const n of ts) { const r = document.createRange(); r.setStart(n, 0); r.setEnd(n, 1); rs.push(r); }
         globalThis.other = document.getElementById('other'); 0",
    );
    let before = s.work_used();
    // 관계없는 부모에 자식을 2000번 넣고 뺀다: range가 2000개 있어도 변경마다 상수 걸음이다
    run(&mut s, "for (let i = 0; i < 2000; i++) { const x = document.createElement('i'); other.appendChild(x); other.removeChild(x); } 0");
    let spent = s.work_used() - before;
    assert!(spent > 0, "the range work is charged to the ledger");
    assert!(spent < 2000 * 2 * 20, "unrelated mutations cost a constant per mutation, not per range: {spent}");
    // 영향 받는 변경은 해당 range만 따라간다
    // (바꾼 구간 [0, 2) 안의 끝 1은 구간 시작 0으로 가고, 이웃 range는 그대로다)
    assert_eq!(run(&mut s, "ts[7].data = 'abc'; [rs[7].startOffset, rs[7].endOffset, rs[8].endOffset].join()"), "0,0,1");
}

/// 작업량 장부(`Limits::max_work`)를 넘으면 세션이 끊긴다: range가 많은 문서에서 부분 트리를 거듭 떼고 붙이는 일이 끝없이 이어지지 않는다.
#[test]
fn range_work_over_the_ledger_limit_halts_the_session() {
    use tabripple_read_session::{EvalError, Limit, Limits, SessionConfig};
    let cfg = SessionConfig { virtual_time: true, limits: Limits { max_work: 5_000, ..Default::default() }, ..Default::default() };
    let mut s = common::session_with("<!doctype html><body><div id=box></div>", cfg);
    run(
        &mut s,
        "const box = document.getElementById('box'); for (let i = 0; i < 300; i++) { const d = document.createElement('p'); d.textContent = 'x'; box.appendChild(d); }
         globalThis.rs = []; for (const d of Array.from(box.children)) { const r = document.createRange(); r.setStart(d.firstChild, 0); r.setEnd(d.firstChild, 1); rs.push(r); } 0",
    );
    // 가지가 달린 노드를 뗄 때마다 컨테이너 300개를 조상 사슬로 걸러야 한다
    let err = run_err(&mut s, "for (let i = 0; i < 1000; i++) { const w = document.createElement('div'); w.appendChild(document.createElement('b')); document.body.appendChild(w); document.body.removeChild(w); }");
    assert_eq!(err, EvalError::Halted(Limit::Wall));
}

/// range가 이만큼 많아도 변경이 range 수에 비례해 느려지지 않는다(예전에는 변경마다 모든 range를 훑어 시간 상한에 걸렸다).
#[test]
fn many_live_ranges_do_not_make_unrelated_mutations_quadratic() {
    use std::time::Duration;
    use tabripple_read_session::{Limits, SessionConfig};
    let cfg = SessionConfig { virtual_time: true, limits: Limits { sync_wall: Some(Duration::from_secs(5)), ..Default::default() }, ..Default::default() };
    let mut s = common::session_with("<!doctype html><body><div id=box></div><div id=other></div>", cfg);
    run(
        &mut s,
        "const box = document.getElementById('box'); const f = document.createDocumentFragment(); const ts = [];
         for (let i = 0; i < 40000; i++) { const n = document.createTextNode('t'); f.appendChild(n); ts.push(n); }
         box.appendChild(f); globalThis.rs = []; for (const n of ts) { const r = document.createRange(); r.setStart(n, 0); rs.push(r); }
         globalThis.other = document.getElementById('other'); 0",
    );
    let out = run(&mut s, "for (let i = 0; i < 40000; i++) { const x = document.createElement('i'); other.appendChild(x); other.removeChild(x); } rs.length");
    assert_eq!(out, "40000");
}

#[test]
fn element_animate_finishes_at_once_and_fires_finish() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.log = []; const el = document.getElementById('a'); const an = el.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 300 });
         an.onfinish = () => log.push('onfinish'); an.addEventListener('finish', () => log.push('event'));
         an.finished.then((x) => log.push('finished:' + (x === an))); log.push(an.playState, an.pending, el.getAnimations().length, an instanceof Animation); 0",
    );
    settle(&mut s, 20);
    assert_eq!(run(&mut s, "log.join()"), "finished,false,0,true,onfinish,event,finished:true");
}

#[test]
fn message_channel_delivers_clones_in_order_after_the_current_task() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.got = []; const ch = new MessageChannel(); const obj = { n: 1 };
         ch.port1.onmessage = (e) => got.push('p1:' + JSON.stringify(e.data) + ':' + (e instanceof MessageEvent));
         ch.port2.addEventListener('message', (e) => got.push('p2:' + e.data)); ch.port2.start();
         ch.port2.postMessage(obj); obj.n = 2; ch.port1.postMessage('hi'); got.push('sync'); 0",
    );
    assert_eq!(run(&mut s, "got.join()"), "sync");
    settle(&mut s, 20);
    // 보낸 시점의 복사본이 가고(`n`이 1), 받는 쪽마다 따로 도착한다
    assert_eq!(run(&mut s, "got.sort().join()"), "p1:{\"n\":1}:true,p2:hi,sync");
    // 닫힌 포트로는 가지 않는다
    assert_eq!(run(&mut s, "got.length = 0; const c2 = new MessageChannel(); c2.port1.onmessage = () => got.push('x'); c2.port1.close(); c2.port2.postMessage(1); 0"), "0");
    settle(&mut s, 20);
    assert_eq!(run(&mut s, "got.length"), "0");
}

/// 메시지마다 task가 하나이고 task가 끝날 때마다 microtask checkpoint가 있다(HTML 9.4.3). 한 task에 몰아 전하면 task 수 한도 밖에서
/// 일이 돌고, 앞 메시지 핸들러의 Promise 반응이 다음 메시지 뒤로 밀린다.
#[test]
fn message_channel_delivers_each_message_as_its_own_task_with_a_microtask_checkpoint() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.got = []; const ch = new MessageChannel();
         ch.port1.onmessage = (e) => { got.push('m' + e.data); Promise.resolve().then(() => got.push('micro' + e.data)); };
         for (let i = 1; i <= 4; i++) ch.port2.postMessage(i); 0",
    );
    let report = settle(&mut s, 20);
    assert_eq!(run(&mut s, "got.join()"), "m1,micro1,m2,micro2,m3,micro3,m4,micro4");
    assert!(report.tasks >= 4, "each message is a task: {}", report.tasks);
    // start() 전에 쌓인 메시지도 하나씩 전해진다
    run(
        &mut s,
        "got.length = 0; const c = new MessageChannel(); c.port2.addEventListener('message', (e) => { got.push('a' + e.data); Promise.resolve().then(() => got.push('u' + e.data)); });
         c.port1.postMessage(1); c.port1.postMessage(2); c.port2.start(); 0",
    );
    settle(&mut s, 20);
    assert_eq!(run(&mut s, "got.join()"), "a1,u1,a2,u2");
}

#[test]
fn broadcast_channel_and_window_post_message() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.got = []; const a = new BroadcastChannel('c'), b = new BroadcastChannel('c'), other = new BroadcastChannel('d');
         a.onmessage = () => got.push('self'); b.onmessage = (e) => got.push('b:' + e.data.k); other.onmessage = () => got.push('other');
         a.postMessage({ k: 7 });
         window.addEventListener('message', (e) => got.push('win:' + e.data + ':' + (e.source === window) + ':' + e.origin)); window.postMessage('m', '*'); window.postMessage('no', 'https://elsewhere.test'); 0",
    );
    settle(&mut s, 20);
    assert_eq!(run(&mut s, "got.sort().join()"), "b:7,win:m:true:https://example.test");
}

#[test]
fn object_urls_are_recorded_per_blob() {
    let mut s = session(PAGE);
    assert_eq!(
        run(&mut s, "const u = URL.createObjectURL(new Blob(['x'], { type: 'text/plain' })); const v = URL.createObjectURL(new Blob(['y'])); URL.revokeObjectURL(u); [u.startsWith('blob:https://example.test/'), u !== v].join()"),
        "true,true"
    );
    assert!(format!("{:?}", run_err(&mut s, "URL.createObjectURL({})")).contains("TypeError"));
}

#[test]
fn more_html_interfaces_and_constraint_validation() {
    let mut s = session("<!doctype html><body><div id=d></div><data id=da value=7>x</data><input id=i><form id=f><input id=j></form><progress id=pg value=3 max=10></progress><canvas id=cv></canvas><video id=v></video>");
    assert_eq!(
        run(
            &mut s,
            "const g = (id) => document.getElementById(id);
             [g('d') instanceof HTMLDivElement, g('da') instanceof HTMLDataElement, g('da').value, document.body instanceof HTMLBodyElement, document.querySelector('h1') === null,
              g('pg').position, g('cv').getContext('2d'), g('cv').width, g('v').paused, g('v') instanceof HTMLMediaElement || g('v') instanceof HTMLVideoElement].join()"
        ),
        "true,true,7,true,true,0.3,,300,true,true"
    );
    assert_eq!(
        run(
            &mut s,
            "const i = document.getElementById('i'); const out = [i.checkValidity(), i.validity.valid, i.willValidate];
             i.setCustomValidity('bad'); out.push(i.checkValidity(), i.validity.customError, i.validationMessage);
             let inv = 0; i.addEventListener('invalid', () => inv++); i.reportValidity(); out.push(inv);
             out.push(document.getElementById('f').checkValidity()); i.setCustomValidity(''); out.push(i.checkValidity());
             out.join()"
        ),
        "true,true,true,false,true,bad,1,true,true"
    );
}
