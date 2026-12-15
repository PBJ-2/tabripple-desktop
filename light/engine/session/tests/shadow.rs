//! Shadow DOM: attachShadow, ShadowRoot, 슬롯, slotchange, 이벤트 재지정·composedPath, getRootNode, 선언적 shadow root, custom element,
//! flat tree 순서의 추출. 근거: WHATWG DOM 4.2.2(Shadow tree), 4.2.8(ShadowRoot), 2.9(event path), HTML 4.12.3(slot),
//! HTML 13.2.6.4.? (선언적 shadow root), CSS Scoping(flat tree).
mod common;
mod site;
use common::{run, run_err, session, settle};
use site::*;

const HOST_PAGE: &str = "<!doctype html><body><div id=host><span slot=a id=sa>A</span><b id=plain>P</b><i slot=zz id=sz>Z</i></div><p id=after>after</p></body>";

// ---- attachShadow와 shadowRoot

#[test]
fn attach_shadow_returns_a_shadow_root_with_its_mode_and_only_open_roots_are_visible() {
    let mut s = session(HOST_PAGE);
    assert_eq!(
        run(
            &mut s,
            "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open' });
             [sr instanceof ShadowRoot, sr instanceof DocumentFragment, sr.nodeType, sr.nodeName, sr.mode, sr.host === h, h.shadowRoot === sr,
              sr.delegatesFocus, sr.slotAssignment, sr.clonable, sr.serializable, sr.isConnected, sr.ownerDocument === document, sr.parentNode, Object.prototype.toString.call(sr)].join()"
        ),
        "true,true,11,#document-fragment,open,true,true,false,named,false,false,true,true,,[object ShadowRoot]"
    );
    assert_eq!(
        run(
            &mut s,
            "const c = document.createElement('section'); const cr = c.attachShadow({ mode: 'closed', delegatesFocus: true, clonable: true, serializable: true, slotAssignment: 'manual' });
             [c.shadowRoot, cr.mode, cr.host === c, cr.delegatesFocus, cr.clonable, cr.serializable, cr.slotAssignment, cr.isConnected].join()"
        ),
        ",closed,true,true,true,true,manual,false"
    );
}

#[test]
fn attach_shadow_rejects_bad_hosts_bad_options_and_a_second_root() {
    let mut s = session(HOST_PAGE);
    let r = run(
        &mut s,
        "const out = [];
         const t = (f) => { try { f(); out.push('ok'); } catch (e) { out.push(e.name); } };
         t(() => document.createElement('input').attachShadow({ mode: 'open' }));
         t(() => document.createElement('a').attachShadow({ mode: 'open' }));
         t(() => document.createElement('custom-el').attachShadow({ mode: 'open' }));
         t(() => document.createElement('bad-name').attachShadow({ mode: 'open' }));
         t(() => document.createElementNS('http://www.w3.org/2000/svg', 'g').attachShadow({ mode: 'open' }));
         t(() => document.createElement('div').attachShadow({ mode: 'nope' }));
         t(() => document.createElement('div').attachShadow({}));
         t(() => document.createElement('div').attachShadow());
         t(() => document.createElement('div').attachShadow({ mode: 'open', slotAssignment: 'x' }));
         const d = document.createElement('div'); d.attachShadow({ mode: 'open' });
         t(() => d.attachShadow({ mode: 'open' }));
         t(() => d.attachShadow({ mode: 'closed' }));
         out.join()",
    );
    // input은 호스트가 될 수 없다(NotSupportedError). 인자 잘못은 TypeError
    assert_eq!(r, "NotSupportedError,NotSupportedError,ok,ok,NotSupportedError,TypeError,TypeError,TypeError,TypeError,NotSupportedError,NotSupportedError");
    // ShadowRoot 생성자는 열려 있지 않다
    assert!(format!("{:?}", run_err(&mut s, "new ShadowRoot()")).contains("Illegal constructor"));
}

#[test]
fn a_shadow_tree_is_separate_from_the_light_tree_for_queries_ids_and_contains() {
    let mut s = session(HOST_PAGE);
    assert_eq!(
        run(
            &mut s,
            "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open' });
             sr.innerHTML = '<div id=in class=k><slot name=a></slot><slot></slot></div><span id=host>dup</span>';
             [document.getElementById('in'), document.querySelector('.k'), document.querySelectorAll('slot').length, document.getElementsByTagName('slot').length,
              sr.getElementById('in').id, sr.querySelector('.k').localName, sr.querySelectorAll('slot').length,
              document.getElementById('host') === h, sr.getElementById('host').textContent,
              document.contains(sr.firstChild), sr.contains(sr.firstChild), h.contains(sr.firstChild), sr.firstChild.isConnected,
              document.documentElement.innerHTML.includes('<slot'), h.innerHTML.includes('<slot'), sr.innerHTML.startsWith('<div id=\"in\"')].join()"
        ),
        ",,0,0,in,div,2,true,dup,false,true,false,true,false,false,true"
    );
}

#[test]
fn get_root_node_stops_at_the_shadow_root_unless_composed() {
    let mut s = session(HOST_PAGE);
    assert_eq!(
        run(
            &mut s,
            "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open' }); sr.innerHTML = '<p id=p><b id=b>x</b></p>';
             const b = sr.getElementById('b'); const loose = document.createElement('div'); const lsr = loose.attachShadow({ mode: 'open' }); lsr.innerHTML = '<u id=u></u>';
             [b.getRootNode() === sr, b.getRootNode({ composed: false }) === sr, b.getRootNode({ composed: true }) === document,
              sr.getRootNode() === sr, sr.getRootNode({ composed: true }) === document,
              lsr.firstChild.getRootNode({ composed: true }) === loose, h.getRootNode() === document,
              b.parentNode.parentNode === sr, b.closest('p').id, b.closest('#host'), sr.host.contains(b)].join()"
        ),
        "true,true,true,true,true,true,true,true,p,,false"
    );
}

#[test]
fn shadow_hosts_cannot_be_adopted_away_but_clone_follows_the_clonable_flag() {
    let mut s = session(HOST_PAGE);
    assert_eq!(
        run(
            &mut s,
            "const a = document.createElement('div'); const ar = a.attachShadow({ mode: 'open', clonable: true }); ar.innerHTML = '<i>k</i>';
             const b = document.createElement('div'); b.attachShadow({ mode: 'open' }).innerHTML = '<i>n</i>';
             const ca = a.cloneNode(false), cb = b.cloneNode(true);
             [ca.shadowRoot !== null && ca.shadowRoot !== ar, ca.shadowRoot.innerHTML, ca.shadowRoot.clonable, cb.shadowRoot, document.importNode(a, true).shadowRoot !== null].join()"
        ),
        "true,<i>k</i>,true,,true"
    );
}

#[test]
fn set_html_unsafe_parses_declarative_shadow_roots_but_inner_html_does_not() {
    let mut s = session(HOST_PAGE);
    assert_eq!(
        run(
            &mut s,
            "const a = document.createElement('div'); a.innerHTML = '<p id=x><template shadowrootmode=open><b>in</b></template></p>';
             const b = document.createElement('div'); b.setHTMLUnsafe('<p id=y><template shadowrootmode=open shadowrootclonable><b>in</b></template></p>');
             [a.firstChild.shadowRoot, a.firstChild.firstChild.localName, b.firstChild.shadowRoot.mode, b.firstChild.shadowRoot.clonable, b.firstChild.shadowRoot.innerHTML, b.firstChild.childNodes.length].join()"
        ),
        ",template,open,true,<b>in</b>,0"
    );
}

// ---- 슬롯

#[test]
fn slots_get_their_assigned_nodes_by_name_and_flatten_nested_slots() {
    let mut s = session(HOST_PAGE);
    let r = run(
        &mut s,
        "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open' });
         sr.innerHTML = '<slot name=a id=A><em>fa</em></slot><slot id=D><em>fd</em></slot><slot name=none id=N><em>fn</em></slot>';
         const A = sr.getElementById('A'), D = sr.getElementById('D'), N = sr.getElementById('N');
         const ids = (l) => l.map((n) => n.id || n.nodeName).join('+');
         [ids(A.assignedNodes()), ids(D.assignedNodes()), ids(N.assignedNodes()), ids(N.assignedNodes({ flatten: true })), ids(A.assignedElements()),
          document.getElementById('sa').assignedSlot === A, document.getElementById('plain').assignedSlot === D, document.getElementById('sz').assignedSlot,
          document.getElementById('after').assignedSlot, A.name, D.name === '', A instanceof HTMLSlotElement].join()",
    );
    // 이름 없는 슬롯에는 slot 속성이 없는 자식이, 이름 있는 슬롯에는 같은 이름의 자식이 배정된다. 배정이 없는 슬롯의 flatten은 대체 내용
    assert_eq!(r, "sa,plain,,EM,sa,true,true,,,a,true,true");
}

#[test]
fn nested_slots_flatten_through_a_slot_assigned_to_another_slot() {
    let mut s = session("<!doctype html><body><outer-x id=o><span id=s>text</span></outer-x>");
    assert_eq!(
        run(
            &mut s,
            "const o = document.getElementById('o'); const osr = o.attachShadow({ mode: 'open' });
             osr.innerHTML = '<inner-x id=i><slot id=os></slot></inner-x>';
             const i = osr.getElementById('i'); const isr = i.attachShadow({ mode: 'open' }); isr.innerHTML = '<slot id=is></slot>';
             const os = osr.getElementById('os'), is = isr.getElementById('is');
             [os.assignedNodes().map((n) => n.id).join(), is.assignedNodes().map((n) => n.id).join(), is.assignedNodes({ flatten: true }).map((n) => n.id).join(),
              document.getElementById('s').assignedSlot === os, os.assignedSlot === is].join('|')"
        ),
        "s|os|s|true|true"
    );
}

#[test]
fn closed_shadow_trees_hide_assigned_slot_from_the_page() {
    let mut s = session(HOST_PAGE);
    assert_eq!(
        run(
            &mut s,
            "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'closed' }); sr.innerHTML = '<slot></slot>';
             [document.getElementById('plain').assignedSlot, sr.firstChild.assignedNodes().length, h.shadowRoot].join()"
        ),
        ",1,"
    );
}

#[test]
fn manual_slot_assignment_uses_assign_and_ignores_slot_attributes() {
    let mut s = session(HOST_PAGE);
    assert_eq!(
        run(
            &mut s,
            "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open', slotAssignment: 'manual' });
             sr.innerHTML = '<slot id=m></slot><slot id=n name=a></slot>'; const m = sr.getElementById('m'), n = sr.getElementById('n');
             const before = m.assignedNodes().length + '/' + n.assignedNodes().length;
             m.assign(document.getElementById('sa'), document.getElementById('plain'));
             const after = m.assignedNodes().map((x) => x.id).join() + '/' + n.assignedNodes().length;
             n.assign(document.getElementById('plain'));
             before + '|' + after + '|' + m.assignedNodes().map((x) => x.id).join() + '|' + n.assignedNodes().map((x) => x.id).join()"
        ),
        "0/0|sa,plain/0|sa|plain"
    );
}

#[test]
fn slot_assignment_follows_attribute_and_tree_changes() {
    let mut s = session(HOST_PAGE);
    assert_eq!(
        run(
            &mut s,
            "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open' }); sr.innerHTML = '<slot name=a id=A></slot><slot id=D></slot>';
             const A = sr.getElementById('A'), D = sr.getElementById('D'); const ids = (s) => s.assignedNodes().map((n) => n.id).join('+');
             const log = [ids(A), ids(D)];
             document.getElementById('plain').setAttribute('slot', 'a'); log.push(ids(A), ids(D));
             A.setAttribute('name', 'zz'); log.push(ids(A), ids(D));
             const t = document.createTextNode('txt'); h.append(t); log.push(D.assignedNodes().length);
             h.removeChild(document.getElementById('sz')); log.push(ids(A));
             sr.removeChild(D); log.push(D.assignedNodes().length);
             log.join('|')"
        ),
        "sa|plain|sa+plain||sz||1||0"
    );
}

// ---- slotchange

#[test]
fn slotchange_is_queued_for_the_slot_when_its_assignment_changes_and_bubbles_without_composing() {
    let mut s = session(HOST_PAGE);
    run(
        &mut s,
        "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open' }); sr.innerHTML = '<div id=w><slot name=a id=A></slot><slot id=D></slot></div>';
         globalThis.log = []; globalThis.A = sr.getElementById('A'); globalThis.D = sr.getElementById('D'); globalThis.sr = sr; globalThis.h = h;
         const rec = (tag) => (e) => log.push(tag + ':' + (e.target.id || e.target.nodeName) + (e.target === e.currentTarget ? '' : '^') + ',' + e.bubbles + ',' + e.composed + ',' + e.isTrusted);
         A.addEventListener('slotchange', rec('A')); D.addEventListener('slotchange', rec('D')); sr.addEventListener('slotchange', rec('SR')); h.addEventListener('slotchange', rec('H')); document.addEventListener('slotchange', rec('DOC'));
         0",
    );
    // 리스너가 달린 뒤의 변경만 알린다. 변경 직후에는 아직 알림이 없고(마이크로태스크), 같은 슬롯의 여러 변경은 한 번으로 모인다
    assert_eq!(run(&mut s, "h.appendChild(document.createElement('u')); h.appendChild(document.createElement('u')); log.length"), "0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "log.join(' ')"), "D:D,true,false,true SR:D^,true,false,true");
    // slot 속성 변경: 옛 슬롯과 새 슬롯 모두에 알린다
    run(&mut s, "log.length = 0; document.getElementById('sa').setAttribute('slot', ''); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "log.join(' ')"), "A:A,true,false,true SR:A^,true,false,true D:D,true,false,true SR:D^,true,false,true");
    // 배정이 안 바뀌는 변경은 알리지 않는다
    run(&mut s, "log.length = 0; document.getElementById('plain').setAttribute('title', 't'); h.setAttribute('data-x', '1'); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "log.length"), "0");
    // 제거
    run(&mut s, "h.removeChild(document.getElementById('sa')); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "log.filter((x) => x.startsWith('D:')).length"), "1");
}

/// 수동 배정에서도 `slot.assign()`이 배정을 바꾸면 슬롯에 slotchange가 간다(DOM "assign slottables": 달라지면 signal a slot change).
/// 같은 배정을 다시 해도, 노드를 다른 슬롯으로 옮겨도 정확히 영향을 받은 슬롯에만 간다.
#[test]
fn manual_slot_assignment_signals_slotchange() {
    let mut s = session(HOST_PAGE);
    run(
        &mut s,
        "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open', slotAssignment: 'manual' });
         sr.innerHTML = '<slot id=m></slot><slot id=n></slot>'; globalThis.m = sr.getElementById('m'); globalThis.n = sr.getElementById('n');
         globalThis.log = []; m.addEventListener('slotchange', () => log.push('m')); n.addEventListener('slotchange', () => log.push('n'));
         globalThis.sa = document.getElementById('sa'); globalThis.plain = document.getElementById('plain'); 0",
    );
    run(&mut s, "m.assign(sa, plain); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "log.join()"), "m");
    // 같은 배정을 되풀이하면 바뀐 것이 없다
    run(&mut s, "log.length = 0; m.assign(sa, plain); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "log.length"), "0");
    // 노드를 다른 슬롯으로 옮기면 두 슬롯 모두에 알린다
    run(&mut s, "log.length = 0; n.assign(plain); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "log.sort().join()"), "m,n");
    // 배정을 비우는 것도 변경이다
    run(&mut s, "log.length = 0; m.assign(); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "log.join()"), "m");
}

/// `slot.assign()`은 노드를 다른 슬롯의 수동 배정에서 뺀다. 그 슬롯이 다른 shadow root에 있어도 빠진 슬롯의 배정이 달라졌으므로 거기에도 slotchange가 간다:
/// 두 shadow root 모두 전후를 비교해야 한다(받는 쪽 root만 찍으면 빠지는 슬롯은 놓친다). 노드는 새 슬롯의 호스트 자식이 아니라 B는 달라지지 않는다.
#[test]
fn reassigning_a_node_to_a_slot_in_another_shadow_root_signals_the_slot_it_left() {
    let mut s = session("<!doctype html><body><div id=h1><span id=x></span></div><div id=h2></div>");
    run(
        &mut s,
        "globalThis.log = [];
         const mk = (id, name) => { const h = document.getElementById(id); const sr = h.attachShadow({ mode: 'open', slotAssignment: 'manual' }); sr.innerHTML = '<slot></slot>';
           const slot = sr.firstChild; slot.addEventListener('slotchange', () => log.push(name)); return slot; };
         globalThis.A = mk('h1', 'A'); globalThis.B = mk('h2', 'B'); globalThis.x = document.getElementById('x'); A.assign(x); 0",
    );
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "[log.join(), A.assignedNodes().length].join('|')"), "A|1");
    // 다른 shadow root의 슬롯으로 다시 배정: A는 x를 잃는다(B는 x의 부모가 호스트가 아니라 받지 못한다)
    run(&mut s, "log.length = 0; B.assign(x); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "[A.assignedNodes().length, log.sort().join()].join('|')"), "0|A");
}

#[test]
fn slotchange_fires_for_a_slot_with_fallback_content_when_the_fallback_changes() {
    let mut s = session("<!doctype html><body><div id=host></div>");
    run(
        &mut s,
        "const h = document.getElementById('host'); const sr = h.attachShadow({ mode: 'open' }); sr.innerHTML = '<slot id=F><em>f</em></slot>';
         globalThis.n = 0; globalThis.F = sr.getElementById('F'); F.onslotchange = () => { n++; }; 0",
    );
    run(&mut s, "F.appendChild(document.createElement('i')); 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "n"), "1");
}

#[test]
fn slotchange_fires_when_a_slot_with_assigned_nodes_is_added_to_the_shadow_tree() {
    let mut s = session(HOST_PAGE);
    run(
        &mut s,
        "const h = document.getElementById('host'); globalThis.sr = h.attachShadow({ mode: 'open' }); globalThis.n = []; sr.addEventListener('slotchange', (e) => n.push(e.target.name)); 0",
    );
    run(&mut s, "sr.innerHTML = '<slot name=a></slot><slot name=empty></slot>'; 0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "n.join()"), "a");
}

// ---- 이벤트: 재지정과 composedPath

const NESTED: &str = "<!doctype html><body><div id=host><span id=light>L</span></div>";

fn nested_session(mode: &str) -> tabripple_read_session::Session {
    let mut s = session(NESTED);
    run(
        &mut s,
        &format!(
            "const host = document.getElementById('host'); const sr = host.attachShadow({{ mode: '{mode}' }});
             sr.innerHTML = '<div id=outer><button id=btn><slot id=sl></slot></button></div>';
             globalThis.sr = sr; globalThis.host = host; globalThis.btn = sr.getElementById('btn'); globalThis.outer = sr.getElementById('outer'); globalThis.sl = sr.getElementById('sl');
             globalThis.light = document.getElementById('light'); globalThis.log = [];
             const name = (n) => n === document ? 'doc' : n === window ? 'win' : n === sr ? 'SR' : (n.id || n.nodeName);
             globalThis.rec = (tag) => (e) => log.push(tag + '>' + name(e.target) + '[' + e.composedPath().map(name).join('/') + ']');
             0"
        ),
    );
    s
}

#[test]
fn composed_events_are_retargeted_for_listeners_outside_the_shadow_tree() {
    let mut s = nested_session("open");
    run(
        &mut s,
        "btn.addEventListener('click', rec('btn')); sr.addEventListener('click', rec('sr')); host.addEventListener('click', rec('host')); document.addEventListener('click', rec('doc')); window.addEventListener('click', rec('win'));
         btn.click(); 0",
    );
    // 안쪽 listener는 진짜 대상을, 호스트 위의 listener는 호스트를 대상으로 본다. 열린 트리의 composedPath는 전부 보인다
    assert_eq!(
        run(&mut s, "log.join(' ')"),
        "btn>btn[btn/outer/SR/host/BODY/HTML/doc/win] sr>btn[btn/outer/SR/host/BODY/HTML/doc/win] host>host[btn/outer/SR/host/BODY/HTML/doc/win] doc>host[btn/outer/SR/host/BODY/HTML/doc/win] win>host[btn/outer/SR/host/BODY/HTML/doc/win]"
    );
}

#[test]
fn composed_path_hides_the_inside_of_a_closed_shadow_tree_from_outside_listeners() {
    let mut s = nested_session("closed");
    run(&mut s, "btn.addEventListener('click', rec('btn')); sr.addEventListener('click', rec('sr')); host.addEventListener('click', rec('host')); document.addEventListener('click', rec('doc')); btn.click(); 0");
    assert_eq!(
        run(&mut s, "log.join(' ')"),
        "btn>btn[btn/outer/SR/host/BODY/HTML/doc/win] sr>btn[btn/outer/SR/host/BODY/HTML/doc/win] host>host[host/BODY/HTML/doc/win] doc>host[host/BODY/HTML/doc/win]"
    );
}

#[test]
fn events_that_are_not_composed_stop_at_the_shadow_root_and_light_children_see_slot_ancestors() {
    let mut s = nested_session("open");
    run(
        &mut s,
        "btn.addEventListener('x', rec('btn')); sr.addEventListener('x', rec('sr')); host.addEventListener('x', rec('host')); document.addEventListener('x', rec('doc'));
         btn.dispatchEvent(new Event('x', { bubbles: true })); log.push('--');
         btn.dispatchEvent(new Event('x', { bubbles: true, composed: true })); log.push('--');
         light.dispatchEvent(new Event('x', { bubbles: true })); 0",
    );
    let out = run(&mut s, "log.join(' ')");
    let (a, rest) = out.split_once(" -- ").unwrap();
    let (b, c) = rest.split_once(" -- ").unwrap();
    assert_eq!(a, "btn>btn[btn/outer/SR] sr>btn[btn/outer/SR]");
    assert!(b.starts_with("btn>btn[btn/outer/SR/host/") && b.contains("host>host[") && b.contains("doc>host["), "{b}");
    // 슬롯에 배정된 light 노드의 경로에는 shadow tree 안의 슬롯과 그 조상이 들어간다(light의 뿌리는 문서이므로 대상은 재지정되지 않는다)
    let p = "light/sl/btn/outer/SR/host/BODY/HTML/doc/win";
    assert_eq!(c, format!("btn>light[{p}] sr>light[{p}] host>light[{p}] doc>light[{p}]"));
}

#[test]
fn event_target_is_adjusted_per_listener_and_cleared_when_the_path_ends_inside_a_shadow_tree() {
    let mut s = nested_session("open");
    assert_eq!(
        run(
            &mut s,
            "let seenTarget; document.addEventListener('x', (e) => { seenTarget = e.target === host; });
             const e = new Event('x', { bubbles: true, composed: true }); btn.dispatchEvent(e);
             [seenTarget, e.currentTarget, e.composedPath().length, e.eventPhase].join()"
        ),
        "true,,0,0"
    );
    // 마지막으로 불린 칸의 대상이 디스패치 뒤에도 남는다: 문서까지 갔으면 호스트
    assert_eq!(run(&mut s, "const e2 = new Event('y', { bubbles: true, composed: true }); btn.dispatchEvent(e2); String(e2.target === host)"), "true");
    // 이벤트가 shadow tree 안에서 끝나면 DOM의 clearTargets로 target이 null이 된다
    assert_eq!(run(&mut s, "const e3 = new Event('z', { bubbles: true }); btn.dispatchEvent(e3); String(e3.target) + ',' + e3.composedPath().length"), "null,0");
}

#[test]
fn listeners_on_the_host_run_at_target_for_both_capture_and_bubble_in_dom_order() {
    let mut s = nested_session("open");
    assert_eq!(
        run(
            &mut s,
            "const order = [];
             sr.addEventListener('z', () => order.push('sr-capture'), true); sr.addEventListener('z', () => order.push('sr-bubble'));
             host.addEventListener('z', () => order.push('host-capture'), true); host.addEventListener('z', () => order.push('host-bubble'));
             btn.addEventListener('z', () => order.push('btn-capture'), true); btn.addEventListener('z', () => order.push('btn'));
             btn.dispatchEvent(new Event('z', { bubbles: true, composed: true })); order.join()"
        ),
        // host는 재지정된 대상(AT_TARGET)이라 캡처 리스너는 캡처 단계에, 그 밖의 리스너는 버블 단계에 한 번씩 돈다
        "host-capture,sr-capture,btn-capture,btn,sr-bubble,host-bubble"
    );
}

#[test]
fn stop_propagation_inside_a_shadow_tree_keeps_the_event_from_the_host() {
    let mut s = nested_session("open");
    assert_eq!(
        run(
            &mut s,
            "let hits = 0; host.addEventListener('click', () => hits++); outer.addEventListener('click', (e) => e.stopPropagation()); btn.click(); hits"
        ),
        "0"
    );
}

#[test]
fn form_control_events_made_by_the_reader_are_composed() {
    let mut s = session("<!doctype html><body><div id=host></div>");
    assert_eq!(
        run(
            &mut s,
            "const host = document.getElementById('host'); const sr = host.attachShadow({ mode: 'open' }); sr.innerHTML = '<input id=i type=checkbox>';
             const hits = []; host.addEventListener('click', (e) => hits.push('click:' + (e.target === host))); host.addEventListener('input', (e) => hits.push('input:' + (e.target === host))); host.addEventListener('change', () => hits.push('change'));
             sr.getElementById('i').click(); hits.join()"
        ),
        // click과 input은 composed, change는 아니다
        "click:true,input:true"
    );
}

// ---- custom element와 shadow tree

#[test]
fn custom_elements_attach_shadow_in_their_constructor_and_inner_elements_are_upgraded() {
    let mut s = session("<!doctype html><body><x-card id=c><span slot=title>T</span></x-card><div id=h2></div>");
    assert_eq!(
        run(
            &mut s,
            "const log = [];
             class Inner extends HTMLElement { connectedCallback() { log.push('inner:' + (this.getRootNode() instanceof ShadowRoot) + ':' + this.isConnected); } }
             class Card extends HTMLElement {
               constructor() { super(); this.attachShadow({ mode: 'open' }).innerHTML = '<x-inner id=in></x-inner><slot name=title></slot>'; log.push('ctor'); }
               connectedCallback() { log.push('card'); }
             }
             customElements.define('x-card', Card); customElements.define('x-inner', Inner);
             const c = document.getElementById('c');
             const late = document.createElement('div'); late.attachShadow({ mode: 'open' }).innerHTML = '<x-inner></x-inner>';
             document.getElementById('h2').append(late);
             [c instanceof Card, c.shadowRoot.getElementById('in') instanceof Inner, log.join()].join('|')"
        ),
        "true|true|ctor,card,inner:true:true,inner:true:true"
    );
}

#[test]
fn upgrade_and_define_reach_elements_inside_shadow_trees_defined_later() {
    let mut s = session("<!doctype html><body><div id=h></div>");
    assert_eq!(
        run(
            &mut s,
            "const sr = document.getElementById('h').attachShadow({ mode: 'open' }); sr.innerHTML = '<late-el id=l>x</late-el>';
             const before = sr.getElementById('l').constructor === HTMLElement;
             customElements.define('late-el', class extends HTMLElement { constructor() { super(); this.dataset.up = '1'; } });
             before + ',' + sr.getElementById('l').dataset.up"
        ),
        "true,1"
    );
}

// ---- 추출: flat tree 순서

#[test]
fn extraction_reads_the_flat_tree_in_order_with_slotted_light_children_and_fallbacks() {
    let mut s = session(
        "<!doctype html><body><my-box id=b><h2 slot=head>Head <a href=\"/h\">hl</a></h2><p>Body text</p><p slot=nope>unslotted</p></my-box><p>tail</p>",
    );
    run(
        &mut s,
        "const sr = document.getElementById('b').attachShadow({ mode: 'open' });
         sr.innerHTML = '<div><p>before</p><slot name=head></slot><section><slot></slot></section><slot name=empty><i>fallback <a href=\"/f\">fl</a></i></slot><p>after</p></div>'; 0",
    );
    let (text, links) = s.with_doc(|d| {
        let t = tabripple_read_model::extract::extract_text(d, 100_000).text;
        let u = url::Url::parse("https://example.test/").unwrap();
        let l = tabripple_read_model::extract::extract_links(d, &u, &tabripple_read_model::extract::LinkLimits::default()).links;
        (t, l.into_iter().map(|l| format!("{}|{}", l.text, l.href)).collect::<Vec<_>>())
    });
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle:?} not in {text:?}"));
    // 본문 순서: shadow tree의 앞 글, 슬롯된 머리글, 슬롯된 본문, 대체 내용, 뒷 글, 호스트 뒤의 글
    assert!(at("before") < at("Head") && at("Head") < at("Body text") && at("Body text") < at("fallback") && at("fallback") < at("after") && at("after") < at("tail"), "{text:?}");
    // 배정받지 못한 light 자식은 렌더되지 않으므로 글에도 없다
    assert!(!text.contains("unslotted"), "{text:?}");
    // 링크도 같은 순서
    assert_eq!(links, vec!["hl|https://example.test/h", "fl|https://example.test/f"]);
}

// ---- 파서가 만든 선언적 shadow root와 reddit 모양 페이지

fn page(body: &str) -> Reply {
    html(&format!("<!doctype html><html><head><title>t</title></head><body>{body}</body></html>"))
}

#[test]
fn a_declarative_shadow_root_in_the_page_is_extracted_and_scripts_see_it() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "<post-card id=pc><template shadowrootmode=open><h3>Declared title</h3><a href=\"/post/1\">open</a><slot></slot></template><span>Slotted body</span></post-card>\
                 <script>window.seen = document.getElementById('pc').shadowRoot.querySelector('h3').textContent + '|' + document.getElementById('pc').children.length;</script>",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, "https://a.test/"));
    assert_eq!(eval(&mut out, "seen"), "Declared title|1");
    let ex = out.extract(&tabripple_read_session::ExtractOptions { max_chars: 10_000, snapshot: true, snapshot_max_bytes: 20_000 });
    let t = &ex.text.text;
    assert!(t.find("Declared title").unwrap() < t.find("Slotted body").unwrap(), "{t}");
    assert_eq!(ex.links.links.iter().map(|l| l.href.as_str()).collect::<Vec<_>>(), vec!["https://a.test/post/1"]);
    let snap = ex.snapshot.expect("snapshot").text;
    assert!(snap.contains("Declared title") && snap.contains("/post/1"), "{snap}");
}

/// reddit 모양: 정의 스크립트가 web component를 등록하고, 컴포넌트는 shadow tree에 글과 링크를 그리며, 서버는 일부를 선언적 shadow root로 보낸다.
fn reddit_like() -> Reply {
    page(
        "<shreddit-app id=app>\
           <shreddit-post id=p1 post-title=\"First post\" permalink=\"/r/x/comments/1/first/\"><template shadowrootmode=open>\
             <article><h2><slot name=title></slot></h2><slot name=text-body></slot><faceplate-tracker><a href=\"/r/x/comments/1/first/\">comments</a></faceplate-tracker></article>\
           </template><span slot=title>First post</span><div slot=text-body><p>Body of the first post.</p></div></shreddit-post>\
           <shreddit-post id=p2 post-title=\"Second post\" permalink=\"/r/x/comments/2/second/\"></shreddit-post>\
         </shreddit-app>\
         <script type=module>\
           class Post extends HTMLElement {\
             connectedCallback() {\
               if (this.shadowRoot) return;\
               const sr = this.attachShadow({ mode: 'open' });\
               sr.innerHTML = '<article><h2><slot name=title></slot></h2><a href=\"' + this.getAttribute('permalink') + '\">comments</a></article>';\
               const t = document.createElement('span'); t.slot = 'title'; t.textContent = this.getAttribute('post-title'); this.append(t);\
             }\
           }\
           customElements.define('shreddit-post', Post);\
           window.ready = document.querySelectorAll('shreddit-post').length;\
         </script>",
    )
}

#[test]
fn a_reddit_like_page_with_declarative_and_script_built_web_components_reads_completely() {
    let site = Site::routes(vec![("/", Box::new(reddit_like))]);
    let mut out = ok(run_read(&site, "https://a.test/"));
    assert_eq!(eval(&mut out, "ready"), "2");
    // 선언적 root는 정의 시점에 upgrade되어도 그대로이고(connectedCallback이 건너뜀), 두 번째는 스크립트가 만든다
    assert_eq!(eval(&mut out, "document.getElementById('p1').shadowRoot.querySelectorAll('slot').length + ',' + document.getElementById('p2').shadowRoot.querySelectorAll('slot').length"), "2,1");
    let ex = out.extract(&tabripple_read_session::ExtractOptions { max_chars: 10_000, snapshot: false, snapshot_max_bytes: 1000 });
    let t = &ex.text.text;
    assert!(t.find("First post").unwrap() < t.find("Body of the first post.").unwrap() && t.find("Body of the first post.").unwrap() < t.find("Second post").unwrap(), "{t}");
    let hrefs: Vec<&str> = ex.links.links.iter().map(|l| l.href.as_str()).collect();
    assert_eq!(hrefs, vec!["https://a.test/r/x/comments/1/first/", "https://a.test/r/x/comments/2/second/"]);
}
