//! 5단계: 실제 사이트에서 필요하다고 확인된 웹 API. 근거는 각 시험의 설명과 해당 JS 파일 머리말의 표준 절.
//! (스타일·CSSOM View 모형, matchMedia, custom elements, 트리 순회, 폼 제출, Blob·FormData, 관찰자, performance 항목, import map, 조용한 창)
mod common;
mod site;
use common::*;
use site::*;

const BASE: &str = "https://a.test";

fn page(body: &str) -> Reply {
    html(&format!("<!doctype html><html><head><title>t</title></head><body>{body}</body></html>"))
}

// ---- 인라인 스타일과 계산된 스타일 (CSSOM 6, HTML 3.2.6)

#[test]
fn inline_style_reads_and_writes_the_style_attribute() {
    let mut s = session("<!doctype html><div id=d style='color: red; margin:1px !important'></div>");
    assert_eq!(run(&mut s, "const d = document.getElementById('d'); [d.style.color, d.style.length, d.style.getPropertyPriority('margin'), d.style.cssText].join('|')"), "red|2|important|color: red; margin: 1px !important;");
    assert_eq!(run(&mut s, "d.style.backgroundColor = 'blue'; d.style.setProperty('--x', ' 3 '); d.style.removeProperty('color'); d.getAttribute('style')"), "margin: 1px !important; background-color: blue; --x: 3;");
    assert_eq!(run(&mut s, "d.style.cssText = 'display:none;;bad;width:10px'; [d.style.display, d.style.width, d.style.length, d.style.item(1)].join('|')"), "none|10px|2|width");
    // 속성이 바뀌면 선언도 바뀐다(속성이 정본이다)
    assert_eq!(run(&mut s, "d.setAttribute('style', 'top: 5px'); [d.style.top, d.style.display === ''].join()"), "5px,true");
    // 기능 검사: 접두사 별칭과 표준 속성이 모두 있다. 알 수 없는 속성은 없다
    assert_eq!(run(&mut s, "['WebkitAnimation' in d.style, 'touchAction' in d.style, 'MozAppearance' in d.style, 'notAProperty' in d.style].join()"), "true,true,false,false");
    assert_eq!(run(&mut s, "d.style = 'color: green'; d.style.color"), "green");
    assert_eq!(run(&mut s, "const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'); svg.style.fill = 'red'; svg.getAttribute('style')"), "fill: red;");
}

#[test]
fn computed_style_knows_only_inline_values_and_a_few_defaults() {
    let mut s = session("<!doctype html><div id=a style='display:flex'></div><span id=b></span><p id=c hidden></p><script id=sc></script>");
    assert_eq!(run(&mut s, "['a','b','c','sc'].map(i => getComputedStyle(document.getElementById(i)).display).join()"), "flex,inline,none,none");
    assert_eq!(run(&mut s, "const cs = getComputedStyle(document.getElementById('b')); [cs.visibility, cs.getPropertyValue('position'), cs.color === ''].join()"), "visible,static,true");
    assert_eq!(run(&mut s, "try { getComputedStyle(document.getElementById('b')).color = 'red'; 'no' } catch (e) { e.name }"), "NoModificationAllowedError");
    assert_eq!(run(&mut s, "try { getComputedStyle({}) } catch (e) { e.constructor.name }"), "TypeError");
}

#[test]
fn declaration_and_rule_splitting_skips_strings_escapes_and_nested_blocks() {
    let mut s = session("<!doctype html><div id=d></div>");
    // 따옴표·괄호 안의 세미콜론과 이스케이프된 따옴표는 선언을 가르지 않는다
    assert_eq!(run(&mut s, "const d = document.getElementById('d'); d.style.cssText = 'background: url(\"a;b.png\"); content: \"x\\\\\";y\"; color: red'; [d.style.length, d.style.color].join()"), "3,red");
    assert_eq!(run(&mut s, "d.style.cssText = 'background: url(a;b); color: blue'; [d.style.length, d.style.color].join()"), "2,blue");
    // 규칙: 중첩된 블록은 한 규칙이고, 블록 없는 @규칙은 ;에서 끝난다
    assert_eq!(run(&mut s, "const sh = new CSSStyleSheet(); sh.replaceSync('@import \"a;b.css\"; p { color: red } @media (min-width: 1px) { a { color: blue } b { color: green } } /* c */ i { top: 1px }'); sh.cssRules.length"), "4");
    assert_eq!(run(&mut s, "sh.cssRules[2].cssText.startsWith('@media')"), "true");
}

#[test]
fn reflected_event_members_dom_rect_json_and_blob_parts_follow_their_idl() {
    let mut s = session("<!doctype html><div id=d></div>");
    assert_eq!(run(&mut s, "const k = new KeyboardEvent('keydown', { key: 'a', ctrlKey: 1, keyCode: 65.7 }); [k.key, k.code === '', k.ctrlKey, k.shiftKey, k.keyCode, k.location].join()"), "a,true,true,false,65,0");
    assert_eq!(run(&mut s, "const m = new PointerEvent('pointerdown', { clientX: 3, pointerType: 'mouse', relatedTarget: document.body }); [m.clientX, m.pageX, m.pointerType, m.pointerId, m.relatedTarget === document.body, m instanceof MouseEvent].join()"), "3,3,mouse,0,true,true");
    assert_eq!(run(&mut s, "try { Object.getOwnPropertyDescriptor(KeyboardEvent.prototype, 'key').get.call({}) } catch (e) { e.constructor.name }"), "TypeError");
    assert_eq!(run(&mut s, "JSON.stringify(new DOMRect(1, 2, -3, 4))"), r#"{"x":1,"y":2,"width":-3,"height":4,"top":2,"right":1,"bottom":6,"left":-2}"#);
    // 뷰는 buffer 전체가 아니라 자기 범위만 복사해 넣는다
    assert_eq!(run(&mut s, "const buf = new Uint8Array([1, 2, 3, 4, 5]).buffer; new Blob([new Uint8Array(buf, 1, 3), buf.slice(0, 2)]).size"), "5");
    assert_eq!(run(&mut s, "const o = new MutationObserver(() => {}); const t = document.createElement('i'); o.observe(t, { attributes: true }); t.setAttribute('a', 'b'); const r = o.takeRecords()[0]; [r.type, r.attributeName, r.target === t, r.addedNodes.length].join()"), "attributes,a,true,0");
}

#[test]
fn geometry_is_honestly_zero_without_layout() {
    let mut s = session("<!doctype html><div id=d>x</div>");
    assert_eq!(run(&mut s, "const d = document.getElementById('d'); const r = d.getBoundingClientRect(); [r.width, r.height, r.top, d.offsetWidth, d.clientHeight, d.scrollTop, d.getClientRects().length, String(d.offsetParent), document.scrollingElement === document.documentElement].join()"), "0,0,0,0,0,0,0,null,true");
    // 루트와 body만 뷰포트 모형의 크기를 가진다
    assert_eq!(run(&mut s, "[document.body.clientWidth, document.documentElement.clientHeight, document.body.getBoundingClientRect().width, document.documentElement.getClientRects().length].join()"), "1280,800,1280,1");
    assert_eq!(run(&mut s, "d.scrollIntoView(); scrollTo(0, 100); [scrollY, innerWidth, screen.width, devicePixelRatio, r instanceof DOMRect, r instanceof DOMRectReadOnly].join()"), "0,1280,1280,1,true,true");
}

#[test]
fn match_media_evaluates_against_the_fixed_viewport_model() {
    let mut s = session(PAGE);
    assert_eq!(
        run(&mut s, "['(min-width: 1000px)', '(max-width: 600px)', 'screen and (min-width: 40em)', 'print', '(prefers-color-scheme: dark)', '(prefers-color-scheme: light)', 'not all and (monochrome)', '(prefers-reduced-motion: no-preference)', '(min-resolution: 2dppx)', '(hover: hover), (max-width: 1px)', '(orientation: landscape)'].map(q => matchMedia(q).matches).join()"),
        "true,false,true,false,false,true,true,true,false,true,true"
    );
    assert_eq!(run(&mut s, "const m = matchMedia('(min-width: 1px)'); typeof m.addEventListener + typeof m.addListener + m.media + (m instanceof EventTarget)"), "functionfunction(min-width: 1px)true");
}

// ---- 트리 순회 (DOM 6)

#[test]
fn tree_walker_and_node_iterator_follow_the_dom_traversal_algorithms() {
    let mut s = session("<!doctype html><body><div id=r><p id=a>x<b id=b>y</b></p><!--c--><i id=i></i></div>");
    assert_eq!(run(&mut s, "const r = document.getElementById('r'); const w = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT); const out = []; while (w.nextNode()) out.push(w.currentNode.id); out.join()"), "a,b,i");
    assert_eq!(run(&mut s, "w.currentNode = r; [w.firstChild().id, w.nextSibling().id, String(w.nextSibling()), w.parentNode().id, w.lastChild().id, w.previousNode().id].join()"), "a,i,null,r,i,b");
    // REJECT는 하위 트리를 건너뛰고 SKIP은 자식은 본다
    assert_eq!(run(&mut s, "const rej = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT, n => n.id === 'a' ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT); const o2 = []; while (rej.nextNode()) o2.push(rej.currentNode.id); o2.join()"), "i");
    assert_eq!(run(&mut s, "const skp = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT, { acceptNode: n => n.id === 'a' ? NodeFilter.FILTER_SKIP : NodeFilter.FILTER_ACCEPT }); const o3 = []; while (skp.nextNode()) o3.push(skp.currentNode.id); o3.join()"), "b,i");
    assert_eq!(run(&mut s, "const it = document.createNodeIterator(r, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_COMMENT); const o4 = []; let n; while ((n = it.nextNode())) o4.push(n.nodeName + ':' + n.data); const back = it.previousNode().data; o4.join() + '|' + back"), "#text:x,#text:y,#comment:c|c");
    assert_eq!(run(&mut s, "try { document.createTreeWalker(r, 1, function f(n) { return w2.nextNode() ? 1 : 1; }); var w2 = document.createTreeWalker(r, 1, n => w2.nextNode() ? 1 : 1); w2.nextNode(); 'no' } catch (e) { e.name }"), "InvalidStateError");
}

// ---- custom elements (HTML 4.13)

#[test]
fn custom_elements_upgrade_existing_and_new_elements_with_callbacks() {
    let mut s = session("<!doctype html><body><my-a id=pre x=1></my-a>");
    assert_eq!(
        run(
            &mut s,
            "const log = []; class A extends HTMLElement { static observedAttributes = ['x']; constructor() { super(); log.push('ctor'); } connectedCallback() { log.push('conn'); this.textContent = 'hi'; } disconnectedCallback() { log.push('disc'); } attributeChangedCallback(n, o, v) { log.push(`attr:${n}:${o}:${v}`); } } \
             customElements.define('my-a', A); const pre = document.getElementById('pre'); [log.join(), pre instanceof A, pre.textContent, customElements.get('my-a') === A, customElements.getName(A)].join('|')"
        ),
        "ctor,attr:x:null:1,conn|true|hi|true|my-a"
    );
    assert_eq!(run(&mut s, "log.length = 0; pre.setAttribute('x', '2'); pre.remove(); document.body.appendChild(pre); log.join()"), "attr:x:1:2,disc,conn");
    // createElement와 new는 정의가 있으면 그 자리에서 만든다
    assert_eq!(run(&mut s, "log.length = 0; const e = document.createElement('my-a'); const f = new A(); [log.join(), e instanceof A, f instanceof A, f.localName, e.isConnected].join('|')"), "ctor,ctor|true|true|my-a|false");
    // innerHTML로 붙인 것은 삽입될 때 upgrade된다
    assert_eq!(run(&mut s, "log.length = 0; document.body.innerHTML = '<div><my-a></my-a></div>'; log.join()"), "disc,ctor,conn");
    assert_eq!(run(&mut s, "customElements.whenDefined('my-a').then(c => globalThis.def = c === A); 0"), "0");
    assert_eq!(run(&mut s, "const bad = []; for (const n of ['a', 'Ab-c', 'font-face']) { try { customElements.define(n, class extends HTMLElement {}); } catch (e) { bad.push(e.name); } } try { customElements.define('my-a', class extends HTMLElement {}); } catch (e) { bad.push(e.name); } bad.join()"), "SyntaxError,SyntaxError,SyntaxError,NotSupportedError");
    // Shadow DOM은 tests/shadow.rs가 다룬다: 여기서는 attachShadow가 더는 거절하지 않는다는 것만 본다
    assert_eq!(run(&mut s, "String(document.createElement('div').attachShadow({ mode: 'open' }) instanceof ShadowRoot)"), "true");
    assert_eq!(run(&mut s, "try { new HTMLElement() } catch (e) { e.constructor.name }"), "TypeError");
}

/// DOM 삽입("insert")은 노드를 먼저 옛 부모에서 제거한다("remove"). 연결된 부모 사이로 옮긴 사용자 정의 요소는 disconnectedCallback과
/// connectedCallback을 차례로 받는다(DOM 4.2.2 "insert" 3~, "remove"). 하위 요소와 replaceChildren·replaceChild·조각 삽입도 같다.
#[test]
fn moving_a_connected_custom_element_between_connected_parents_fires_both_reactions() {
    let mut s = session("<!doctype html><body><div id=p1><my-m id=a><my-m id=inner></my-m></my-m></div><div id=p2></div>");
    run(
        &mut s,
        "globalThis.log = []; class M extends HTMLElement { connectedCallback() { log.push('c:' + this.id); } disconnectedCallback() { log.push('d:' + this.id); } } customElements.define('my-m', M); const p1 = document.getElementById('p1'), p2 = document.getElementById('p2'), a = document.getElementById('a'); log.length = 0; 0",
    );
    // appendChild: 옛 자리에서 제거되고 새 자리에 삽입된다(안쪽 요소도 같다)
    // 요소마다 반응 큐가 있고 한 요소의 반응을 모두 비운 뒤 다음 요소로 간다(HTML 4.13.6 "invoke custom element reactions"): 부모의 둘, 자식의 둘
    assert_eq!(run(&mut s, "p2.appendChild(a); log.join()"), "d:a,c:a,d:inner,c:inner");
    // insertBefore, 같은 부모 안에서 순서만 바꿔도 마찬가지
    assert_eq!(run(&mut s, "log.length = 0; p2.insertBefore(a, null); log.join()"), "d:a,c:a,d:inner,c:inner");
    // replaceChildren / replaceChild로 옮겨도 둘 다 받는다
    assert_eq!(run(&mut s, "log.length = 0; p1.replaceChildren(a); log.join()"), "d:a,c:a,d:inner,c:inner");
    assert_eq!(run(&mut s, "log.length = 0; const x = document.createElement('i'); p2.appendChild(x); log.length = 0; p2.replaceChild(a, x); log.join()"), "d:a,c:a,d:inner,c:inner");
    // 한 연산 안의 여러 요소도 요소 순서다: 형제 둘을 한 번에 옮기면 앞 형제의 반응이 모두 끝나고 뒤 형제로 간다
    assert_eq!(
        run(&mut s, "log.length = 0; const s1 = document.createElement('my-m'); s1.id = 's1'; const s2 = document.createElement('my-m'); s2.id = 's2'; p1.append(s1, s2); log.length = 0; p2.append(s1, s2); log.join()"),
        "d:s1,c:s1,d:s2,c:s2"
    );
    // 연결되지 않은 곳에서 연결된 곳으로(connected만), 연결된 곳에서 떼어 내기(disconnected만)는 그대로이다
    assert_eq!(run(&mut s, "log.length = 0; a.remove(); const frag = document.createDocumentFragment(); frag.appendChild(a); const mid = log.join(); p2.appendChild(frag); [mid, log.join()].join('|')"), "d:a,d:inner|d:a,d:inner,c:a,c:inner");
}

#[test]
fn custom_elements_parsed_after_the_defining_script_are_upgraded_before_later_scripts_and_events() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                "<script>class T extends HTMLElement { connectedCallback() { this.innerHTML = '<a href=\"/ch1\">One</a>'; } } customElements.define('my-toc', T);</script>\
                 <my-toc id=t></my-toc><p>after</p><script>window.seen = document.getElementById('t').innerHTML;</script><my-toc id=late></my-toc>",
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "seen"), "<a href=\"/ch1\">One</a>");
    assert_eq!(eval(&mut out, "document.getElementById('late').innerHTML"), "<a href=\"/ch1\">One</a>");
    let ex = out.extract(&tabripple_read_session::ExtractOptions { max_chars: 1000, snapshot: false, snapshot_max_bytes: 1000 });
    // 두 요소가 같은 링크(주소와 라벨)를 만들어도 고유 링크는 하나다
    assert_eq!(ex.links.total, 1);
}

// ---- 폼 (HTML 4.10.21)

#[test]
fn form_submission_builds_the_entry_list_and_navigates_with_get_or_post() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    "<form id=f action='/target?old=1#frag' method=post><input name=a value='x y'><input name=b type=checkbox checked><input name=c type=checkbox>\
                     <input name=h type=hidden value='\u{d55c}'><input name=off value=1 disabled><select name=s><option value=1>1<option value=2 selected>2</select>\
                     <textarea name=t>l1\nl2</textarea><button name=go value=pressed>Go</button><input type=submit name=sub value=S></form>\
                     <form id=g action='/search?z=9' method=get><input name=q value='r&d'></form>\
                     <script>document.getElementById('f').onsubmit = e => { window.sub = e.submitter && e.submitter.name; };\
                     document.addEventListener('DOMContentLoaded', () => document.getElementById('f').requestSubmit(document.querySelector('button')));</script>",
                )
            }),
        ),
        ("/target?old=1", Box::new(|| page("<p>posted</p>"))),
        ("/search?z=9", Box::new(|| page("<p>searched</p>"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    let post = &site.find("POST", "/target?old=1");
    assert_eq!(post.len(), 1, "{:?}", site.paths());
    assert_eq!(post[0].header("content-type"), Some("application/x-www-form-urlencoded"));
    assert_eq!(String::from_utf8_lossy(&post[0].body), "a=x+y&b=on&h=%ED%95%9C&s=2&t=l1%0D%0Al2&go=pressed");
    assert_eq!(eval(&mut out, "document.body.textContent.trim()"), "posted");
    // 문서 주소는 action의 조각을 그대로 가진다
    assert_eq!(out.url.as_str(), "https://a.test/target?old=1#frag");
    // 제출 버튼이 아닌 submit()은 submit 이벤트도 버튼 항목도 만들지 않는다
    let site2 = Site::routes(vec![
        ("/", Box::new(|| page("<form id=g action='/search?z=9' method=get><input name=q value='r&d'><button name=b value=1></button></form><script>document.getElementById('g').submit();</script>"))),
        ("/search?q=r%26d", Box::new(|| page("<p>searched</p>"))),
    ]);
    let out2 = ok(run_read(&site2, &format!("{BASE}/")));
    assert_eq!(out2.url.as_str(), "https://a.test/search?q=r%26d");
}

#[test]
fn form_submit_event_can_cancel_and_targets_other_than_self_do_nothing() {
    let mut s = session("<!doctype html><form id=f action='/x'><input name=a value=1></form><form id=g target=_blank><input name=a></form>");
    assert_eq!(run(&mut s, "const f = document.getElementById('f'), g = document.getElementById('g'); let seen = 0; f.addEventListener('submit', e => { seen++; e.preventDefault(); }); f.requestSubmit(); g.submit(); [seen, String(globalThis.__nav)].join()"), "1,undefined");
    assert!(s.take_navigation().is_none(), "a prevented or window-targeting submission must not navigate");
    // 다른 폼의 제출 버튼은 NotFoundError, 제출 버튼이 아닌 요소는 TypeError
    assert_eq!(run(&mut s, "const bt = document.createElement('button'); const r = []; try { f.requestSubmit(bt) } catch (e) { r.push(e.name) } try { f.requestSubmit(document.createElement('div')) } catch (e) { r.push(e.constructor.name) } r.join()"), "NotFoundError,TypeError");
}

#[test]
fn form_data_and_blob_hold_text_entries_and_bytes() {
    let mut s = session("<!doctype html><form id=f><input name=a value=1><input name=a value=2><input name=b value=x></form>");
    assert_eq!(run(&mut s, "const f = document.getElementById('f'); const fd = new FormData(f); fd.append('c', 'z'); fd.set('b', 'y'); [fd.getAll('a').join('+'), fd.get('b'), fd.has('c'), [...fd.keys()].join(''), String(fd.get('none'))].join('|')"), "1+2|y|true|aabc|null");
    assert_eq!(run(&mut s, "fd.delete('a'); [...fd].map(e => e.join('=')).join('&')"), "b=y&c=z");
    assert_eq!(run(&mut s, "const b = new Blob(['ab', new Uint8Array([99]), new Blob(['d'])], { type: 'Text/Plain' }); [b.size, b.type, b.slice(1, 3).size, b.slice(-2).size, b instanceof Blob, new File(['x'], 'n.txt').name].join()"), "4,text/plain,2,2,true,n.txt");
    assert_eq!(run(&mut s, "globalThis.t = ''; b.text().then(v => { t = v; }); 0"), "0");
    settle(&mut s, 10);
    assert_eq!(run(&mut s, "t"), "abcd");
}

#[test]
fn fetch_accepts_form_data_and_blob_bodies() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script>var fd = new FormData(); fd.append('k', 'v'); fetch('/post', { method: 'POST', body: fd }); fetch('/blob', { method: 'POST', body: new Blob(['zz'], { type: 'text/x' }) }); fetch('/get').then(r => r.blob()).then(b => { window.gotType = b.type + ':' + b.size; });</script>"))),
        ("/post", Box::new(|| text("ok"))),
        ("/blob", Box::new(|| text("ok"))),
        ("/get", Box::new(|| resp(200, &[("content-type", "text/plain")], "12345"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    let p = &site.find("POST", "/post")[0];
    assert!(p.header("content-type").unwrap().starts_with("multipart/form-data; boundary="));
    assert!(String::from_utf8_lossy(&p.body).contains("name=\"k\"\r\n\r\nv\r\n"));
    let b = &site.find("POST", "/blob")[0];
    assert_eq!((b.header("content-type"), b.body.as_slice()), (Some("text/x"), &b"zz"[..]));
    assert_eq!(eval(&mut out, "gotType"), "text/plain:5");
}

// ---- 이벤트 클래스, focus, click, select.add, Image·Option

#[test]
fn ui_events_focus_click_and_named_constructors() {
    let mut s = session("<!doctype html><button id=b>x</button><input id=i type=checkbox><select id=s><option>a</select><a id=l href='/go'>go</a>");
    assert_eq!(run(&mut s, "const b = document.getElementById('b'), i = document.getElementById('i'), s = document.getElementById('s'), l = document.getElementById('l'); const log = []; b.addEventListener('click', e => log.push(e.constructor.name + e.bubbles)); b.click(); log.join()"), "MouseEventtrue");
    assert_eq!(run(&mut s, "i.click(); i.click(); i.checked"), "false");
    assert_eq!(run(&mut s, "b.addEventListener('focus', () => log.push('focus')); b.addEventListener('blur', () => log.push('blur')); b.focus(); const was = document.activeElement === b; b.blur(); [was, document.activeElement === document.body, log.slice(1).join()].join()"), "true,true,focus,blur");
    assert_eq!(run(&mut s, "s.add(new Option('B', 'b', false, true)); s.add(document.createElement('option'), 0); [s.options.length, s.value, s.options[0].value].join()"), "3,b,");
    assert_eq!(run(&mut s, "s.remove(0); const im = new Image(3, 4); [s.length, im.localName, im.getAttribute('width'), im instanceof HTMLImageElement, new KeyboardEvent('keydown', { key: 'a' }).key, new InputEvent('input', { data: 'z' }).data].join()"), "2,img,3,true,a,z");
    assert_eq!(run(&mut s, "l.click(); 0"), "0");
    let nav = s.take_navigation().expect("click on a link navigates");
    assert_eq!(nav.url, "https://example.test/go");
}

// ---- 관찰자, performance

#[test]
fn intersection_observer_reports_connected_targets_once_and_resize_observer_never_fires() {
    let mut s = session("<!doctype html><div id=a></div><div id=b></div>");
    assert_eq!(run(&mut s, "const a = document.getElementById('a'), b = document.getElementById('b'); globalThis.got = []; const io = new IntersectionObserver((es, o) => { got.push(es.map(e => e.target.id + e.isIntersecting + e.intersectionRatio).join(), o === io); }); io.observe(a); io.observe(b); new ResizeObserver(() => got.push('resize')).observe(a); got.length"), "0");
    settle(&mut s, 50);
    assert_eq!(run(&mut s, "got.join('|')"), "atrue1,btrue1|true");
    assert_eq!(run(&mut s, "io.takeRecords().length + ',' + io.thresholds[0] + ',' + io.rootMargin"), "0,0,0px 0px 0px 0px");
}

#[test]
fn performance_marks_and_measures_are_recorded_and_observable() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "globalThis.seen = []; new PerformanceObserver(l => l.getEntries().forEach(e => seen.push(e.entryType + ':' + e.name))).observe({ entryTypes: ['mark', 'measure'] }); performance.mark('a'); performance.mark('b', { detail: { k: 1 } }); const m = performance.measure('ab', 'a', 'b'); [performance.getEntriesByType('mark').length, m.entryType, m.duration >= 0, performance.getEntriesByName('b')[0].detail.k, performance.measure('nav', 'navigationStart').startTime].join()"), "2,measure,true,1,0");
    settle(&mut s, 20);
    assert_eq!(run(&mut s, "seen.join()"), "mark:a,mark:b,measure:ab,measure:nav");
    assert_eq!(run(&mut s, "performance.clearMarks(); [performance.getEntriesByType('mark').length, performance.getEntriesByType('resource').length, PerformanceObserver.supportedEntryTypes.join()].join('|')"), "0|0|mark,measure");
    assert_eq!(run(&mut s, "try { performance.measure('x', 'nope') } catch (e) { e.name }"), "SyntaxError");
}

#[test]
fn node_is_equal_node_compares_structure() {
    let mut s = session("<!doctype html><div id=a class=k><p>t</p><!--c--></div><div id=b class=k><p>t</p><!--c--></div><div id=c class=k><p>t2</p></div>");
    assert_eq!(run(&mut s, "const a = document.getElementById('a'), b = document.getElementById('b'), c = document.getElementById('c'); [a.isEqualNode(b), a.isEqualNode(c), a.cloneNode(true).isEqualNode(a), a.isEqualNode(null), a.firstChild.isEqualNode(b.firstChild)].join()"), "false,false,true,false,true");
    assert_eq!(run(&mut s, "b.setAttribute('id', 'a'); [a.isEqualNode(b), document.createTextNode('x').isEqualNode(document.createTextNode('x'))].join()"), "true,true");
}

#[test]
fn window_get_selection_is_empty_and_dialog_toggles_open() {
    let mut s = session("<!doctype html><dialog id=d>x</dialog>");
    assert_eq!(run(&mut s, "const sel = getSelection(); [sel.rangeCount, sel.type, sel.isCollapsed, String(sel), document.getSelection() === sel].join()"), "0,None,true,,true");
    assert_eq!(run(&mut s, "const d = document.getElementById('d'); let closed = 0; d.addEventListener('close', () => closed++); d.showModal(); const o = d.open; d.close('r'); [o, d.open, d.returnValue, closed].join()"), "true,false,r,1");
}

// ---- import map (HTML 8.1.5.?)

#[test]
fn import_maps_resolve_bare_specifiers_with_imports_scopes_and_prefixes() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                page(
                    r#"<script type="importmap">{"imports": {"lib": "/vendor/lib.js", "util/": "/vendor/util/", "blocked": null},
                       "scopes": {"/vendor/": {"lib": "/vendor/lib-scoped.js"}}}</script>
                       <script type=module>import l from 'lib'; import u from 'util/a.js'; import s from '/vendor/uses-lib.js';
                       window.r = [l, u, s].join();
                       import('blocked').catch(e => { window.blocked = e.name; });</script>"#,
                )
            }),
        ),
        ("/vendor/lib.js", Box::new(|| js("export default 'lib';"))),
        ("/vendor/lib-scoped.js", Box::new(|| js("export default 'scoped';"))),
        ("/vendor/util/a.js", Box::new(|| js("export default 'util-a';"))),
        ("/vendor/uses-lib.js", Box::new(|| js("import l from 'lib'; export default 'uses:' + l;"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "r"), "lib,util-a,uses:scoped");
    assert_eq!(eval(&mut out, "blocked"), "TypeError");
}

#[test]
fn an_import_map_after_module_resolution_started_is_ignored_with_a_warning() {
    let site = Site::routes(vec![(
        "/",
        Box::new(|| {
            page(
                r#"<script type=module>window.first = 'ran';</script><script type="importmap">{"imports": {"x": "/x.js"}}</script>
                   <script type=module>import('x').then(() => { window.second = 'loaded'; }, e => { window.second = e.name; });</script>"#,
            )
        }),
    )]);
    let mut out = ok(run_read(&site, &format!("{BASE}/")));
    assert_eq!(eval(&mut out, "first + ',' + second"), "ran,TypeError");
    assert!(out.console().iter().any(|c| c.level == "warn" && c.text.contains("import map")), "{:?}", out.console());
}

/// import map이 정규화해 쥔 주소는 본문보다 훨씬 커질 수 있다(`./v1`이 기준 주소 전체로 풀린다). 문서와 같은 메모리 장부(`max_native_bytes`)에 세어
/// 넘으면 읽기를 Memory로 끊는다. 한도 안의 작은 지도는 그대로 받는다.
#[test]
fn import_map_entries_are_charged_to_the_native_byte_budget() {
    let entries = |n: usize| (0..n).map(|i| format!("\"k{i}\":\"./v{i}\"")).collect::<Vec<_>>().join(",");
    let run = |n: usize| {
        let body = format!("<script type=\"importmap\">{{\"imports\":{{{}}}}}</script>", entries(n));
        let site = Site::routes(vec![("/dir/", Box::new(move || page(&body)))]);
        let mut cfg = base_cfg();
        // 본문은 한도 안이지만 정규화한 주소(기준 주소가 붙는다)까지 세면 넘는 크기
        cfg.session.limits.max_native_bytes = 16 * 1024;
        run_read_with(&site, &format!("{BASE}/dir/"), cfg)
    };
    assert!(run(10).is_ok(), "a small import map fits the budget");
    // 400항목: 본문 약 10KB, 정규화한 항목은 (96 + 키 + 주소) × 400이 넘는다
    let big = run(400);
    assert!(matches!(big, Err(tabripple_read_session::ReadError::Halted(tabripple_read_session::Limit::Memory))), "an import map whose normalized entries exceed the budget stops the read: {:?}", big.map(|o| o.console()));
}

/// import map이 쥔 바이트는 문서와 한 장부에 있다: 뒤따라 파싱되는 문서(스트리밍 파서)와 조각 파싱(`innerHTML`)이 보는 남은 자리도 그만큼 줄어든다.
/// 지도를 받은 뒤에 같은 한도 전체를 다시 쓸 수 있으면 노드 바이트와 지도 바이트의 합이 한도를 넘는다.
#[test]
fn import_map_bytes_shrink_the_allowance_of_later_document_and_fragment_parsing() {
    let entries = (0..60).map(|i| format!("\"k{i}\":\"./v{i}\"")).collect::<Vec<_>>().join(",");
    let map = format!("<script type=\"importmap\">{{\"imports\":{{{entries}}}}}</script>");
    let run = |with_map: bool, tail: String| {
        let body = format!("{}{tail}", if with_map { map.as_str() } else { "" });
        let site = Site::routes(vec![("/dir/", Box::new(move || page(&body)))]);
        let mut cfg = base_cfg();
        // 지도의 정규화 항목은 약 7KB, 문서는 1KB 남짓이라 6KB 글자를 더하면 지도를 뺀 나머지(약 3.6KB)를 넘고 한도 전체(12KB) 안에는 든다
        cfg.session.limits.max_native_bytes = 12 * 1024;
        run_read_with(&site, &format!("{BASE}/dir/"), cfg)
    };
    let memory = |r: Result<_, tabripple_read_session::ReadError>| matches!(r, Err(tabripple_read_session::ReadError::Halted(tabripple_read_session::Limit::Memory)));
    let big_text = format!("<p>{}</p>", "x".repeat(6000));
    let big_fragment = "<script>document.body.appendChild(document.createElement('div')).innerHTML = '<p>' + 'x'.repeat(6000);</script>".to_owned();
    // 지도가 없으면 둘 다 한도 안이다
    assert!(run(false, big_text.clone()).is_ok(), "the text fits without the import map");
    assert!(run(false, big_fragment.clone()).is_ok(), "the fragment fits without the import map");
    // 작은 뒷글은 지도가 있어도 받는다
    assert!(run(true, "<p>short</p>".to_owned()).is_ok());
    // 지도가 있으면 같은 글이 남은 자리를 넘는다: 스트리밍 파서
    assert!(memory(run(true, big_text)), "the parser budget excludes the import map bytes");
    // 조각 파싱도 같다
    assert!(memory(run(true, big_fragment)), "the fragment parse budget excludes the import map bytes");
}

/// 겹치는 키는 합칠 때 버려지므로 장부에 올리지 않는다: 같은 지도를 거듭 써도, 정규화하면 같아지는 키를 적어도 쥔 항목만 센다.
#[test]
fn import_map_duplicate_keys_are_charged_once() {
    let imports = (0..40).map(|i| format!("\"k{i}\":\"./v{i}\"")).collect::<Vec<_>>().join(",");
    let map = format!("<script type=\"importmap\">{{\"imports\":{{{imports}}}}}</script>");
    // 정규화하면 같은 키(`/dir/k0`과 `./k0`은 모두 https://a.test/dir/k0)를 두 번 적은 지도
    let aliased = (0..40).flat_map(|i| [format!("\"/dir/k{i}\":\"./v{i}\""), format!("\"./k{i}\":\"./v{i}\"")]).collect::<Vec<_>>().join(",");
    let aliased = format!("<script type=\"importmap\">{{\"imports\":{{{aliased}}}}}</script>");
    let run = |body: String| {
        let site = Site::routes(vec![("/dir/", Box::new(move || page(&body)))]);
        let mut cfg = base_cfg();
        // 항목 40개는 약 5KB, 문서는 지도 본문(약 1KB)이 더해진다: 한 번은 들고 두 번은 넘는 한도
        cfg.session.limits.max_native_bytes = 8 * 1024;
        run_read_with(&site, &format!("{BASE}/dir/"), cfg)
    };
    assert!(run(map.clone()).is_ok(), "one copy fits");
    let mut out = ok(run(format!("{map}{map}{map}")));
    assert_eq!(eval(&mut out, "1 + 1"), "2");
    let aliased_twice = run(aliased);
    assert!(aliased_twice.is_ok(), "keys that normalize to the same address are kept once and charged once: {:?}", aliased_twice.map(|o| o.console()));
}

/// import map의 진단도 콘솔의 크기 한도(`max_console_bytes`)를 따른다.
#[test]
fn import_map_warnings_respect_the_console_cap() {
    let maps = "<script type=\"importmap\">{</script>".repeat(40);
    let site = Site::routes(vec![("/", Box::new(move || page(&maps)))]);
    let mut cfg = base_cfg();
    cfg.session.limits.max_console_bytes = 200;
    let out = ok(run_read_with(&site, &format!("{BASE}/"), cfg));
    let console = out.console();
    let total: usize = console.iter().map(|c| c.text.len()).sum();
    assert!(!console.is_empty(), "the first warnings are kept");
    assert!(total <= 200, "{total} console bytes for a 200 byte cap: {console:?}");
}

// ---- 조용한 창

#[test]
fn settle_ends_when_the_page_is_quiet_and_the_next_timer_is_far() {
    // 먼 타이머(분석 도구가 거는 종류)는 기다리지 않는다. 가까운 타이머와 그 뒤에 이어지는 변화는 기다린다.
    let site = Site::routes(vec![(
        "/",
        Box::new(|| page("<p id=o>0</p><script>setTimeout(function(){ document.getElementById('o').textContent='near'; }, 80); setTimeout(function(){ document.getElementById('o').textContent='far'; }, 1200);</script>")),
    )]);
    let started = std::time::Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('o').textContent"), "near");
    assert_eq!(out.completion.settle_end, Some(tabripple_read_session::LoopEnd::Quiet));
    assert!(started.elapsed() < std::time::Duration::from_millis(1000), "{:?}", started.elapsed());
}

#[test]
fn a_heartbeat_timer_that_changes_nothing_does_not_hold_the_settle_open() {
    // 문서를 바꾸지 않고 100ms마다 도는 타이머(상태 확인)는 다음 타이머가 가까워도 400ms 조용하면 끝낸다.
    // (gov.uk/browse: 이 타이머 때문에 내용이 같은데 읽기가 기한까지 늘어났다)
    let site = Site::routes(vec![("/", Box::new(|| page("<p id=o>x</p><script>setInterval(function(){ window.__beat = (window.__beat || 0) + 1; }, 100);</script>")))]);
    let started = std::time::Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(out.completion.settle_end, Some(tabripple_read_session::LoopEnd::Quiet));
    assert!(started.elapsed() < std::time::Duration::from_millis(1100), "{:?}", started.elapsed());
    assert_eq!(eval(&mut out, "document.getElementById('o').textContent"), "x");
}
