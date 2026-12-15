//! 호환성 회귀 시험: DOMString의 UTF-16 보존, SVG 조각 파싱, TextDecoder 스트리밍, 라이브 컬렉션 순회, 폼 복제, select 선택, rAF 취소, URL 호스트.
mod common;
use common::*;
use tabripple_read_session::{Limits, SessionConfig};

// ---- 23. DOMString: 문서는 UTF-8이고 짝 없는 서로게이트는 U+FFFD가 된다(Servo와 같은 모델). 저장소만 UTF-16 그대로다

#[test]
fn split_text_inside_a_surrogate_pair_yields_fffd_on_each_side_and_keeps_utf16_counts() {
    let mut s = session(PAGE);
    // 이모지 한 글자(서로게이트 쌍)의 가운데에서 자른다. 오프셋은 저장된 문자열의 UTF-16 코드 유닛으로 센다
    assert_eq!(
        run(
            &mut s,
            "var p = document.getElementById('b'); var t = document.createTextNode('a\\u{1F600}b'); p.appendChild(t);
             var tail = t.splitText(2);
             [t.data.length, t.data.charCodeAt(1).toString(16), tail.data.length, tail.data.charCodeAt(0).toString(16), tail.data.charCodeAt(1)].join()"
        ),
        "2,fffd,2,fffd,98"
    );
    // 짝이 맞는 글자의 오프셋은 그대로다: length·substringData·replaceData
    assert_eq!(
        run(
            &mut s,
            "var u = document.createTextNode('x\\u{1F600}y'); [u.length, u.substringData(1, 2) === '\\u{1F600}', u.substringData(3, 1), (u.replaceData(1, 2, 'Z'), u.data)].join()"
        ),
        "4,true,y,xZy"
    );
    // 짝 없는 서로게이트는 데이터·속성·주석 어디서든 U+FFFD로 돌아온다
    assert_eq!(
        run(
            &mut s,
            "var el = document.createElement('div'); el.setAttribute('x', 'a\\uD800b\\uDC00');
             var c = document.createComment('\\uDBFFz'); var tx = document.createTextNode('\\uD800'); el.append(tx);
             [el.getAttribute('x') === 'a\\uFFFDb\\uFFFD', c.data === '\\uFFFDz', tx.data === '\\uFFFD', el.textContent === '\\uFFFD'].join()"
        ),
        "true,true,true,true"
    );
}

#[test]
fn u10ffff_is_an_ordinary_character_in_data_html_and_selectors() {
    let mut s = session(PAGE);
    // 예전 이스케이프가 U+10FFFF와 U+10F000대 글자를 특별 취급했다. 이제는 그대로 오간다
    assert_eq!(
        run(
            &mut s,
            "var t = document.createTextNode('\\u{10FFFF}|\\u{10FFFF}\\u{10F000}|\\u{10F001}');
             [t.data === '\\u{10FFFF}|\\u{10FFFF}\\u{10F000}|\\u{10F001}', t.data.length].join()"
        ),
        "true,10"
    );
    // F5: innerHTML 왕복
    assert_eq!(
        run(
            &mut s,
            "var d = document.createElement('div'); d.innerHTML = '<p title=\"\\u{10FFFF}\\u{10F000}\">\\u{10FFFF}\\u{10F000}x</p>';
             var html = d.innerHTML; d.innerHTML = html;
             [d.innerHTML === html, d.textContent === '\\u{10FFFF}\\u{10F000}x', d.firstChild.title === '\\u{10FFFF}\\u{10F000}', html.length].join()"
        ),
        "true,true,true,25"
    );
    // F6: 속성 선택자와 id 조회
    assert_eq!(
        run(
            &mut s,
            "var e = document.createElement('i'); e.id = '\\u{10FFFF}'; document.body.appendChild(e);
             var f = document.createElement('i'); f.id = '\\u{10FFFF}\\u{10F000}'; document.body.appendChild(f);
             [document.querySelector('[id=\"\\u{10FFFF}\"]') === e, document.querySelector('[id=\"\\u{10FFFF}\\u{10F000}\"]') === f,
              document.getElementById('\\u{10FFFF}') === e, document.querySelectorAll('[id^=\"\\u{10FFFF}\"]').length].join()"
        ),
        "true,true,true,2"
    );
}

#[test]
fn extraction_of_script_made_text_has_no_internal_markers() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "var a = document.createElement('a'); a.setAttribute('href', '/p\\uD800'); a.textContent = 'l\\uD800\\u{10FFFF}';
         document.body.append(a, ' tail\\uDC00 \\u{10FFFF}');",
    );
    let (text, links) = s.with_doc(|d| {
        let t = tabripple_read_model::extract::extract_text(d, 100_000).text;
        let u = url::Url::parse("https://example.test/").unwrap();
        let l = tabripple_read_model::extract::extract_links(d, &u, &tabripple_read_model::extract::LinkLimits::default()).links;
        (t, l.into_iter().map(|l| format!("{}|{}", l.text, l.href)).collect::<Vec<_>>().join("\n"))
    });
    let marker = |c: char| ('\u{10F000}'..='\u{10F7FF}').contains(&c);
    assert!(!text.chars().any(marker) && !links.chars().any(marker), "{text:?} {links:?}");
    assert!(text.contains("l\u{FFFD}\u{10FFFF}") && text.contains("tail\u{FFFD} \u{10FFFF}"), "{text:?}");
    assert!(links.starts_with("l\u{FFFD}\u{10FFFF}|"), "{links:?}");
    // 짝 없는 서로게이트는 속성에 U+FFFD로 담겼다(링크 주소에서는 퍼센트 인코딩된 U+FFFD)
    assert!(links.contains("%EF%BF%BD"), "{links:?}");
}

#[test]
fn storage_keys_with_lone_surrogates_do_not_alias() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "localStorage.setItem('\\uD800', '1'); localStorage.setItem('\\uD801', '2'); localStorage.setItem('\\uFFFD', '3'); localStorage.setItem('\\u{10FFFF}', '4');
             [localStorage.length, localStorage.getItem('\\uD800'), localStorage.getItem('\\uD801'), localStorage.getItem('\\uFFFD'), localStorage.getItem('\\u{10FFFF}'),
              localStorage.key(0) === '\\uD800', localStorage.key(1) === '\\uD801'].join()"
        ),
        "4,1,2,3,4,true,true"
    );
    assert_eq!(run(&mut s, "localStorage.setItem('v', '\\uDC00x'); String(localStorage.getItem('v') === '\\uDC00x') + String(localStorage.removeItem('\\uD800') === undefined) + localStorage.length"), "truetrue4");
    // 키와 값을 같은 문자열로 되돌려 주고(짝 없는 서로게이트 포함) 속성 이름처럼도 읽힌다
    assert_eq!(run(&mut s, "String(localStorage['\\uD801']) + String(localStorage.hasOwnProperty('\\uD801')) + Object.keys(localStorage).length"), "2true4");
}

#[test]
fn storage_quota_counts_domstring_code_units_of_key_plus_value() {
    let cfg = SessionConfig { virtual_time: true, limits: Limits { max_storage_units: 10, ..Default::default() }, ..Default::default() };
    let mut s = session_with(PAGE, cfg);
    // 이모지는 2유닛, 짝 없는 서로게이트는 1유닛이다(UTF-8 바이트 수도 U+FFFD로 바꾼 길이도 아니다)
    assert_eq!(run(&mut s, "localStorage.setItem('ab', '\\u{1F600}'); localStorage.setItem('\\uD800', 'xxx'); localStorage.length"), "2");
    let over = |s: &mut tabripple_read_session::Session, k: &str, v: &str| run(s, &format!("try {{ localStorage.setItem('{k}', '{v}'); 'ok' }} catch (e) {{ e.name }}"));
    assert_eq!(over(&mut s, "k", "123456"), "QuotaExceededError"); // 7 -> 15
    assert_eq!(over(&mut s, "k", "12"), "QuotaExceededError"); // 3 -> 11
    assert_eq!(over(&mut s, "k", "1"), "ok"); // 2 -> 10
    // 지우면 자리가 나고(8), 값을 바꾸면 옛 값을 빼고 센다
    assert_eq!(run(&mut s, "localStorage.removeItem('k'); try { localStorage.setItem('\\uD800', 'xxxxxx'); 'ok' } catch (e) { e.name }"), "QuotaExceededError"); // 8 - 4 + 7
    assert_eq!(run(&mut s, "localStorage.setItem('\\uD800', 'x'); localStorage.setItem('q', 'yyy'); localStorage.length"), "3"); // 8 - 4 + 2 + 4 = 10
}

// ---- 24. SVG 조각 파싱

#[test]
fn svg_fragment_parsing_creates_svg_elements() {
    let mut s = session("<!doctype html><html><body><svg id=s></svg><div id=d></div></body></html>");
    assert_eq!(
        run(
            &mut s,
            "var svg = document.getElementById('s'); svg.innerHTML = '<circle r=\"1\"/><foreignObject><div id=inner></div></foreignObject>';
             var ns = 'http://www.w3.org/2000/svg';
             [svg.firstChild.namespaceURI === ns, svg.firstChild.localName, svg.children[1].localName, svg.children[1].namespaceURI === ns,
              document.getElementById('inner').namespaceURI === 'http://www.w3.org/1999/xhtml'].join()"
        ),
        "true,circle,foreignObject,true,true"
    );
    // HTML 맥락은 그대로 HTML 요소를 만든다
    assert_eq!(run(&mut s, "var d = document.getElementById('d'); d.innerHTML = '<circle></circle>'; String(d.firstChild.namespaceURI === 'http://www.w3.org/1999/xhtml')"), "true");
    // insertAdjacentHTML도 맥락 요소의 이름 공간을 따른다
    assert_eq!(run(&mut s, "svg.insertAdjacentHTML('beforeend', '<rect/>'); String(svg.lastChild.namespaceURI === 'http://www.w3.org/2000/svg')"), "true");
}

// ---- 25. TextDecoder 스트리밍

#[test]
fn text_decoder_stream_keeps_incomplete_sequences_between_calls() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "var d = new TextDecoder(); var out = [];
             out.push(d.decode(new Uint8Array([0xE2, 0x82]), { stream: true }));
             out.push(d.decode(new Uint8Array([0xAC, 0x41]), { stream: true }));
             out.push(d.decode());
             // 4바이트 글자를 1 + 3으로 나눈다
             out.push(d.decode(new Uint8Array([0xF0]), { stream: true }), d.decode(new Uint8Array([0x9F, 0x98, 0x80]), { stream: true }), d.decode());
             out.join('|')"
        ),
        "|\u{20AC}A|||\u{1F600}|"
    );
    // 끝나지 않은 채 스트림이 닫히면 대체 문자 하나로 비우고 상태를 되돌린다
    assert_eq!(run(&mut s, "var e = new TextDecoder(); var a = e.decode(new Uint8Array([0xE2, 0x82]), { stream: true }); var b = e.decode(); var c = e.decode(new Uint8Array([0x61])); a + '|' + b.charCodeAt(0).toString(16) + b.length + '|' + c"), "|fffd1|a");
    // 이미 잘못된 시퀀스는 기다리지 않는다
    assert_eq!(run(&mut s, "var f = new TextDecoder(); f.decode(new Uint8Array([0xE0, 0x80]), { stream: true }).length"), "2");
    // fatal이면 끝나지 않은 채 닫힐 때 오류
    assert_eq!(run(&mut s, "var g = new TextDecoder('utf-8', { fatal: true }); g.decode(new Uint8Array([0xE2]), { stream: true }); try { g.decode(); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    // BOM은 스트림 맨 앞의 하나만 걷는다
    assert_eq!(run(&mut s, "var h = new TextDecoder(); h.decode(new Uint8Array([0xEF, 0xBB]), { stream: true }) + h.decode(new Uint8Array([0xBF, 0x61, 0xEF, 0xBB, 0xBF]), { stream: true }).length + '|' + h.decode().length"), "2|0");
}

#[test]
fn text_decoder_strips_the_bom_once_per_stream_and_keeps_later_ones() {
    let mut s = session(PAGE);
    // 스트림 중간에서 조각이 BOM으로 시작해도 글자 U+FEFF로 남는다(core.decode가 조각마다 걷던 때는 사라졌다)
    assert_eq!(
        run(
            &mut s,
            "var d = new TextDecoder(); var a = d.decode(new Uint8Array([0x61]), { stream: true });
             var b = d.decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x62]), { stream: true });
             [a, b.length, b.charCodeAt(0).toString(16), b.charAt(1)].join()"
        ),
        "a,2,feff,b"
    );
    // 맨 앞 조각이 BOM뿐이어도 그 하나만 걷고, 바로 이어지는 조각의 BOM은 남는다
    assert_eq!(
        run(
            &mut s,
            "var e = new TextDecoder(); var x = e.decode(new Uint8Array([0xEF, 0xBB, 0xBF]), { stream: true });
             var y = e.decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x63]), { stream: true });
             [x.length, y.length, y.charCodeAt(0).toString(16)].join()"
        ),
        "0,2,feff"
    );
    // 스트림이 끝나면 다음 스트림은 다시 맨 앞의 BOM을 건다. 스트리밍이 아닌 호출도 한 번만 걷는다
    assert_eq!(
        run(
            &mut s,
            "var f = new TextDecoder(); f.decode(new Uint8Array([0x61]), { stream: true }); f.decode();
             [f.decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x64])), new TextDecoder().decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF, 0x65])).length].join()"
        ),
        "d,2"
    );
    // ignoreBOM이면 첫 BOM도 글자로 남는다
    assert_eq!(run(&mut s, "var g = new TextDecoder('utf-8', { ignoreBOM: true }); var o = g.decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x66])); o.length + o.charCodeAt(0).toString(16)"), "2feff");
    // fatal 검사는 BOM이 든 조각에서도 맞는다(스트리밍이 아닌 호출은 각각 하나의 스트림이므로 각자 맨 앞 BOM을 건다)
    assert_eq!(run(&mut s, "var h = new TextDecoder('utf-8', { fatal: true }); h.decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x67])) + h.decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x68]))"), "gh");
    assert_eq!(run(&mut s, "var k = new TextDecoder('utf-8', { fatal: true }); k.decode(new Uint8Array([0x69]), { stream: true }) + k.decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x6a]))"), "i\u{FEFF}j");
}

// ---- 26. 라이브 컬렉션의 이터레이터

#[test]
fn live_collection_iterators_see_changes_during_iteration() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "var root = document.getElementById('root'); var seen = [];
             for (var n of root.childNodes) { seen.push(n.id || n.nodeName); if (n.id === 'a') root.appendChild(document.createElement('i')); }
             var seen2 = [];
             for (var c of root.children) { seen2.push(c.id || c.localName); if (c.id === 'a') root.appendChild(document.createElement('u')); }
             var seen3 = [];
             root.childNodes.forEach(function(n){ seen3.push(n.id || n.nodeName); if (n.id === 'b') root.lastChild.remove(); });
             seen.join() + '|' + seen2.join() + '|' + seen3.join()"
        ),
        "a,b,I|a,b,i,u|a,b,I"
    );
    // 키·엔트리도 같다
    assert_eq!(run(&mut s, "var ks = []; var l = root.childNodes; for (var k of l.keys()) { ks.push(k); if (k === 0) root.appendChild(document.createElement('z')); } ks.join()"), "0,1,2,3");
    // 정적 NodeList(querySelectorAll)는 그대로 시작할 때의 모습이다
    assert_eq!(run(&mut s, "var st = root.querySelectorAll('*'); var cnt = 0; for (var x of st) { cnt++; root.appendChild(document.createElement('q')); } String(cnt === st.length)"), "true");
}

#[test]
fn token_list_iterators_are_live_and_for_each_follows_array_semantics() {
    let mut s = session(PAGE);
    // F9: values·keys·entries·@@iterator는 next마다 현재 토큰 목록을 다시 읽는다(순회 중 class 변경이 반영된다)
    assert_eq!(
        run(
            &mut s,
            "var el = document.getElementById('a'); el.className = 'p q'; var vs = [];
             for (var t of el.classList) { vs.push(t); if (t === 'p') el.classList.add('r'); }
             el.className = 'p q'; var ks = [];
             for (var k of el.classList.keys()) { ks.push(k); if (k === 0) el.classList.add('r'); }
             el.className = 'p q'; var es = [];
             for (var e of el.classList.entries()) { es.push(e.join(':')); if (e[0] === 0) el.classList.remove('q'); }
             el.className = 'p q'; var vv = [];
             for (var v of el.classList.values()) { vv.push(v); if (v === 'p') el.classList.remove('p'); }
             [vs, ks, es, vv].map(function(x){ return x.join(); }).join('|')"
        ),
        "p,q,r|0,1,2|0:p|p"
    );
    // forEach는 Array.prototype.forEach처럼 처음의 길이만 돈다: 늘어난 토큰은 방문하지 않고, 줄어서 없어진 자리는 건너뛴다
    assert_eq!(
        run(
            &mut s,
            "el.className = 'p q'; var f1 = []; el.classList.forEach(function(t){ f1.push(t); if (t === 'p') el.classList.add('r'); });
             el.className = 'p q r'; var f2 = []; el.classList.forEach(function(t){ f2.push(t); if (t === 'p') el.classList.remove('r'); });
             f1.join() + '|' + f2.join()"
        ),
        "p,q|p,q"
    );
}

#[test]
fn node_list_for_each_reads_the_length_once_like_array_for_each() {
    // Web IDL: 값 이터레이터(인덱스 속성)의 forEach는 Array.prototype.forEach처럼 호출한다(길이는 처음 한 번). 반면 이터레이터는 live다.
    // (길이를 매번 다시 읽는 것은 pair iterator의 forEach 알고리즘이다. NodeList는 해당하지 않는다.)
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "var root = document.getElementById('root'); var grown = [];
             root.childNodes.forEach(function(n){ grown.push(n.id); if (n.id === 'a') root.appendChild(document.createElement('i')); });
             var shrunk = [];
             root.childNodes.forEach(function(n){ shrunk.push(n.id || n.nodeName); if (n.id === 'a') root.lastChild.remove(); });
             var live = []; for (var n of root.childNodes) { live.push(n.id || n.nodeName); if (n.id === 'a') root.appendChild(document.createElement('u')); }
             [grown, shrunk, live].map(function(x){ return x.join(); }).join('|')"
        ),
        "a,b|a,b|a,b,U"
    );
}

// ---- 27. 복제는 폼 컨트롤 상태를 가져간다

#[test]
fn cloning_copies_form_control_state() {
    let mut s = session("<!doctype html><html><body><form id=f><input id=i value=attr><input id=c type=checkbox><textarea id=t>default</textarea></form></body></html>");
    assert_eq!(
        run(
            &mut s,
            "var i = document.getElementById('i'); var c = document.getElementById('c'); var t = document.getElementById('t');
             i.value = 'typed'; c.checked = true; t.value = 'edited';
             var shallow = i.cloneNode(); var deep = document.getElementById('f').cloneNode(true);
             var di = deep.querySelector('#i'); var dc = deep.querySelector('#c'); var dt = deep.querySelector('#t');
             [shallow.value, di.value, String(dc.checked), dt.value, di.getAttribute('value'), dt.textContent].join()"
        ),
        "typed,typed,true,edited,attr,default"
    );
    // dirty가 아닌 컨트롤은 복제본도 속성을 계속 따른다
    assert_eq!(
        run(&mut s, "var f2 = document.createElement('input'); f2.setAttribute('value', 'a'); var cl = f2.cloneNode(); cl.setAttribute('value', 'b'); cl.value + String(cl.checked)"),
        "bfalse"
    );
    // importNode도 같은 복제 단계를 쓴다
    assert_eq!(run(&mut s, "document.importNode(i, false).value"), "typed");
}

// ---- 28. select의 선택

#[test]
fn select_selection_follows_the_html_algorithms() {
    let mut s = session("<!doctype html><html><body><select id=s><option>a<option>b<option>c</select><select id=m multiple><option>x<option>y</select><select id=d><option disabled>p<option>q</select><select id=l><option selected>1<option selected>2</select></body></html>");
    // 기본은 첫 option이 선택되고 option.selected도 같다
    assert_eq!(run(&mut s, "var sel = document.getElementById('s'); [sel.selectedIndex, sel.value, sel.options[0].selected, sel.options[1].selected].join()"), "0,a,true,false");
    // selectedIndex = -1은 비운 채로 남는다(읽을 때 선택을 지어내지 않는다)
    assert_eq!(run(&mut s, "sel.selectedIndex = -1; [sel.selectedIndex, JSON.stringify(sel.value), sel.options[0].selected].join()"), "-1,\"\",false");
    // 맞는 값이 없는 value 대입도 비운다, 맞는 값이면 그것을 고른다
    assert_eq!(run(&mut s, "sel.value = 'zzz'; var r1 = sel.selectedIndex; sel.value = 'b'; r1 + ',' + sel.selectedIndex + ',' + sel.options[1].selected"), "-1,1,true");
    // option.selected = false로 비우면 select가 다시 고른다(첫 option)
    assert_eq!(run(&mut s, "sel.options[1].selected = false; sel.selectedIndex + ',' + sel.options[0].selected"), "0,true");
    // multiple은 기본 선택이 없다
    assert_eq!(run(&mut s, "var m = document.getElementById('m'); String(m.selectedIndex) + m.options[0].selected"), "-1false");
    // 비활성 option은 건너뛴다
    assert_eq!(run(&mut s, "String(document.getElementById('d').selectedIndex)"), "1");
    // selected 속성이 둘이면 마지막이 이긴다
    assert_eq!(run(&mut s, "var l = document.getElementById('l'); l.selectedIndex + ',' + l.options[0].selected + ',' + l.options[1].selected"), "1,false,true");
}

#[test]
fn an_emptied_select_is_reselected_when_options_are_inserted_or_removed_and_on_reset() {
    let mut s = session("<!doctype html><html><body><form id=f><select id=s><option>a<option>b<option>c</select><input id=i value=attr><textarea id=t>def</textarea></form></body></html>");
    // 비운 상태(-1)는 option이 들어오면 풀린다: 선택이 없으니 첫 option이 고른다
    assert_eq!(
        run(
            &mut s,
            "var sel = document.getElementById('s'); sel.selectedIndex = -1; var r0 = sel.selectedIndex;
             var od = document.createElement('option'); od.textContent = 'd'; sel.appendChild(od); var r1 = sel.selectedIndex + ':' + sel.options[0].selected;
             sel.selectedIndex = -1; sel.options[0].remove(); var r2 = sel.selectedIndex + ':' + sel.value;
             sel.value = 'zzz'; sel.innerHTML = '<option>x<option>y'; var r3 = sel.selectedIndex + ':' + sel.value;
             sel.selectedIndex = -1; sel.removeChild(sel.lastChild); var r4 = sel.selectedIndex;
             [r0, r1, r2, r3, r4].join('|')"
        ),
        "-1|0:true|0:b|0:x|0"
    );
    // option 목록이 그대로이면 비운 상태가 남는다(속성·글자·자기 자신의 변경은 삽입도 제거도 아니다)
    assert_eq!(
        run(&mut s, "sel.selectedIndex = -1; sel.setAttribute('title', 't'); sel.options[0].textContent = 'xx'; sel.options[0].setAttribute('value', 'v'); sel.selectedIndex + ',' + JSON.stringify(sel.value)"),
        "-1,\"\""
    );
    // reset: select는 selected 속성 기본으로, input·textarea는 속성·본문 기본값으로 돌아가고 reset 이벤트가 먼저 간다
    assert_eq!(
        run(
            &mut s,
            "var i = document.getElementById('i'); var t = document.getElementById('t'); var f = document.getElementById('f');
             sel.selectedIndex = -1; i.value = 'typed'; t.value = 'edited'; var evs = [];
             f.addEventListener('reset', function(e){ evs.push(e.type + e.bubbles + e.cancelable); });
             f.reset();
             [sel.selectedIndex, i.value, t.value, evs.join()].join('|')"
        ),
        "0|attr|def|resettruetrue"
    );
    // reset 이벤트를 취소하면 아무것도 바뀌지 않는다
    assert_eq!(
        run(&mut s, "f.addEventListener('reset', function(e){ e.preventDefault(); }); sel.selectedIndex = -1; i.value = 'again'; f.reset(); [sel.selectedIndex, i.value].join('|')"),
        "-1|again"
    );
}

// ---- 29. rAF 취소

#[test]
fn a_frame_callback_can_cancel_a_later_callback_in_the_same_frame() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.log = []; var id2; var id1 = requestAnimationFrame(function(){ log.push('first'); cancelAnimationFrame(id2); });
         id2 = requestAnimationFrame(function(){ log.push('second'); });
         var id3 = requestAnimationFrame(function(){ log.push('third'); });",
    );
    settle(&mut s, 100);
    assert_eq!(run(&mut s, "log.join()"), "first,third");
    // 다음 프레임에 등록한 콜백은 영향이 없다
    run(&mut s, "log = []; var later; requestAnimationFrame(function(){ later = requestAnimationFrame(function(){ log.push('next'); }); }); ");
    settle(&mut s, 100);
    assert_eq!(run(&mut s, "log.join()"), "next");
}

// ---- 30. URL 호스트 대입

#[test]
fn invalid_port_in_a_host_assignment_keeps_the_existing_port() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "var u = new URL('https://a.test:8080/x'); u.host = 'b.test:99999'; var h1 = u.host;
             u.host = 'c.test:9090'; var h2 = u.host; u.host = 'd.test'; var h3 = u.host; [h1, h2, h3].join()"
        ),
        "b.test:8080,c.test:9090,d.test:9090"
    );
}

#[test]
fn an_emptied_select_is_reselected_even_when_a_temporary_option_restores_the_same_list() {
    let mut s = session("<!doctype html><html><body><select id=s><option>a<option>b</select><select id=g><optgroup id=og><option>x<option>y</optgroup></select></body></html>");
    assert_eq!(
        run(
            &mut s,
            "var sel = document.getElementById('s'); sel.selectedIndex = -1;
             var t = document.createElement('option'); sel.appendChild(t); sel.removeChild(t);
             sel.selectedIndex + ':' + sel.value"
        ),
        "0:a"
    );
    // optgroup 안의 삽입·제거도 같다
    assert_eq!(
        run(
            &mut s,
            "var g = document.getElementById('g'); var og = document.getElementById('og'); g.selectedIndex = -1;
             var t2 = document.createElement('option'); og.appendChild(t2); og.removeChild(t2);
             g.selectedIndex + ':' + g.value"
        ),
        "0:x"
    );
}

#[test]
fn form_reset_called_from_a_reset_listener_does_not_recurse() {
    let mut s = session("<!doctype html><html><body><form id=f><input id=i value=d></form></body></html>");
    assert_eq!(
        run(
            &mut s,
            "var f = document.getElementById('f'); var i = document.getElementById('i'); var n = 0;
             f.addEventListener('reset', function(){ n++; f.reset(); });
             i.value = 'x'; f.reset(); var a = n + ':' + i.value;
             f.reset(); a + '|' + n"
        ),
        "1:d|2"
    );
}
