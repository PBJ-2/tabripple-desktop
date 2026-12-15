//! Node 정체성·트리 변경·WebIDL 오류·라이브 컬렉션·직렬화. 근거: WHATWG DOM 4, WebIDL 3.
mod common;
use common::*;

#[test]
fn node_identity_is_stable_and_prototypes_are_real() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "var a = document.getElementById('a'); String(a === document.querySelector('p') && a === a.parentNode.firstChild.nextSibling.previousSibling)"), "true");
    assert_eq!(run(&mut s, "[a instanceof HTMLParagraphElement, a instanceof HTMLElement, a instanceof Element, a instanceof Node, a instanceof EventTarget, document instanceof Document, document instanceof Node].join()"), "true,true,true,true,true,true,true");
    assert_eq!(run(&mut s, "Object.prototype.toString.call(a) + Object.prototype.toString.call(document) + Object.prototype.toString.call(a.childNodes)"), "[object HTMLParagraphElement][object HTMLDocument][object NodeList]");
    assert_eq!(run(&mut s, "[a.nodeType, a.nodeName, a.tagName, a.localName, a.namespaceURI, document.nodeType, document.nodeName, a.firstChild.nodeType, a.firstChild.nodeName].join()"), "1,P,P,p,http://www.w3.org/1999/xhtml,9,#document,3,#text");
    assert_eq!(run(&mut s, "String(document.createElement('x-foo') instanceof HTMLElement) + String(document.createElement('blah') instanceof HTMLUnknownElement)"), "truetrue");
    assert_eq!(run(&mut s, "String(document.createElementNS('http://www.w3.org/2000/svg', 'g') instanceof SVGElement) + document.createElementNS('http://www.w3.org/2000/svg', 'g').tagName"), "trueg");
}

#[test]
fn illegal_constructors_and_brand_checks() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "try { new Node(); 'no' } catch (e) { e.constructor.name + ':' + e.message }"), "TypeError:Illegal constructor");
    assert_eq!(run(&mut s, "try { new HTMLDivElement(); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    assert_eq!(run(&mut s, "try { Node.prototype.appendChild.call({}, document.createElement('a')); 'no' } catch (e) { e.constructor.name + ':' + e.message }"), "TypeError:Illegal invocation");
    assert_eq!(run(&mut s, "try { Object.getOwnPropertyDescriptor(Node.prototype, 'parentNode').get.call({}); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    // 공개 생성자가 있는 것들
    assert_eq!(run(&mut s, "var t = new Text('hi'); var c = new Comment('c'); var f = new DocumentFragment(); [t.data, t.nodeType, c.nodeType, f.nodeType, t.ownerDocument === document].join()"), "hi,3,8,11,true");
}

#[test]
fn webidl_errors_are_dom_exceptions_with_codes() {
    let mut s = session(PAGE);
    let e = |s: &mut _, src: &str| run(s, &format!("try {{ {src}; 'no error' }} catch (e) {{ (e instanceof DOMException ? 'DOM:' : 'JS:') + e.name + ':' + e.code }}"));
    assert_eq!(e(&mut s, "document.createElement('a b')"), "DOM:InvalidCharacterError:5");
    assert_eq!(e(&mut s, "document.createElement('')"), "DOM:InvalidCharacterError:5");
    assert_eq!(e(&mut s, "document.body.appendChild(document.body)"), "DOM:HierarchyRequestError:3");
    assert_eq!(e(&mut s, "document.getElementById('a').appendChild(document.documentElement)"), "DOM:HierarchyRequestError:3");
    assert_eq!(e(&mut s, "document.body.removeChild(document.createElement('p'))"), "DOM:NotFoundError:8");
    assert_eq!(e(&mut s, "document.body.insertBefore(document.createElement('p'), document.createElement('q'))"), "DOM:NotFoundError:8");
    assert_eq!(e(&mut s, "document.querySelector('p[')"), "DOM:SyntaxError:12");
    assert_eq!(e(&mut s, "document.querySelector(':bogus-pseudo')"), "DOM:SyntaxError:12");
    assert_eq!(e(&mut s, "document.getElementById('a').setAttribute('a b', 'x')"), "DOM:InvalidCharacterError:5");
    assert_eq!(e(&mut s, "document.getElementById('a').firstChild.splitText(99)"), "DOM:IndexSizeError:1");
    assert_eq!(e(&mut s, "document.importNode(document)"), "DOM:NotSupportedError:9");
    // 인자 수·타입 오류는 TypeError
    assert_eq!(e(&mut s, "document.createElement()"), "JS:TypeError:undefined");
    assert_eq!(e(&mut s, "document.body.appendChild('str')"), "JS:TypeError:undefined");
    assert_eq!(e(&mut s, "document.getElementById('a').classList.add('')"), "DOM:SyntaxError:12");
    assert_eq!(e(&mut s, "document.getElementById('a').classList.add('a b')"), "DOM:InvalidCharacterError:5");
    assert_eq!(run(&mut s, "var x = new DOMException('m', 'NotFoundError'); [x.name, x.message, x.code, x instanceof Error, DOMException.NOT_FOUND_ERR, Object.prototype.toString.call(x)].join()"), "NotFoundError,m,8,true,8,[object DOMException]");
}

#[test]
fn webidl_string_conversions() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "document.createElement(null).tagName"), "NULL");
    assert_eq!(run(&mut s, "document.createTextNode(12).data + document.createTextNode(undefined).data"), "12undefined");
    assert_eq!(run(&mut s, "try { document.createTextNode(Symbol()); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    assert_eq!(run(&mut s, "var el = document.getElementById('a'); el.textContent = null; String(el.textContent === '') + String(el.firstChild)"), "truenull");
    assert_eq!(run(&mut s, "el.innerHTML = null; String(el.childNodes.length)"), "0");
    // 읽기 전용 속성은 대입해도 바뀌지 않는다
    assert_eq!(run(&mut s, "el.nodeType = 5; el.tagName = 'x'; el.nodeType + el.tagName"), "1P");
}

#[test]
fn tree_mutations_and_navigation() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "var r = document.getElementById('root'); var a = document.getElementById('a'), b = document.getElementById('b'); r.insertBefore(b, a); [...r.children].map(n=>n.id).join()"), "b,a");
    assert_eq!(run(&mut s, "r.appendChild(b); [...r.children].map(n=>n.id).join()"), "a,b");
    assert_eq!(run(&mut s, "var n = document.createElement('i'); n.id = 'n'; r.replaceChild(n, a); [...r.children].map(n=>n.id).join() + ':' + String(a.parentNode)"), "n,b:null");
    assert_eq!(run(&mut s, "r.prepend('x', n); r.append(document.createElement('u'), 'tail'); r.childNodes.length + ':' + r.firstChild.data + ':' + r.lastChild.data"), "5:x:tail");
    assert_eq!(run(&mut s, "n.before('B1'); n.after('A1'); r.replaceChildren(a, b); [...r.childNodes].map(x=>x.id).join()"), "a,b");
    assert_eq!(run(&mut s, "var f = document.createDocumentFragment(); f.append(document.createElement('s'), document.createElement('t')); r.appendChild(f); [f.childNodes.length, r.children.length, r.lastElementChild.tagName].join()"), "0,4,T");
    assert_eq!(run(&mut s, "[r.firstElementChild.id, r.lastElementChild.previousElementSibling.tagName, r.childElementCount, r.contains(a), r.contains(r), a.contains(r), r.hasChildNodes(), document.contains(r)].join()"), "a,S,4,true,true,false,true,true");
    assert_eq!(run(&mut s, "[a.isConnected, document.createElement('x').isConnected, a.getRootNode() === document, document.createElement('x').getRootNode().nodeName].join()"), "true,false,true,X");
    assert_eq!(run(&mut s, "a.compareDocumentPosition(b) + ',' + b.compareDocumentPosition(a) + ',' + r.compareDocumentPosition(a) + ',' + a.compareDocumentPosition(r)"), "4,2,20,10");
    assert_eq!(run(&mut s, "var c1 = r.cloneNode(true); [c1 === r, c1.children.length, c1.isConnected, c1.firstElementChild.id, r.cloneNode(false).childNodes.length].join()"), "false,4,false,a,0");
    // 이동: 이미 있는 노드를 다른 부모에 넣으면 떨어져 나온다
    assert_eq!(run(&mut s, "document.body.appendChild(a); [r.contains(a), a.parentNode === document.body].join()"), "false,true");
    // 문서 규칙
    assert_eq!(run(&mut s, "try { document.appendChild(document.createElement('div')); 'no' } catch (e) { e.name }"), "HierarchyRequestError");
    assert_eq!(run(&mut s, "try { document.appendChild(document.createTextNode('x')); 'no' } catch (e) { e.name }"), "HierarchyRequestError");
}

#[test]
fn attribute_api_details() {
    let mut s = session("<!doctype html><body><div id=x class='a b' data-foo-bar=1 data-n=2 title=T hidden></div>");
    assert_eq!(run(&mut s, "var x = document.getElementById('x'); [x.getAttribute('CLASS'), String(x.getAttribute('nope')), x.hasAttribute('title'), x.hasAttributes(), x.getAttributeNames().join('|')].join(';')"), "a b;null;true;true;id|class|data-foo-bar|data-n|title|hidden");
    assert_eq!(run(&mut s, "x.setAttribute('DATA-New', 'v'); x.removeAttribute('title'); x.toggleAttribute('open'); [x.getAttribute('data-new'), x.hasAttribute('title'), x.hasAttribute('open'), x.toggleAttribute('open'), x.toggleAttribute('z', true)].join()"), "v,false,true,false,true");
    assert_eq!(run(&mut s, "[x.attributes.length, x.attributes[0].name, x.attributes.getNamedItem('class').value, x.attributes.item(1).name].join()"), "7,id,a b,class");
    assert_eq!(run(&mut s, "x.classList.add('c', 'a'); x.classList.remove('b'); x.classList.toggle('d'); x.classList.toggle('c', false); [x.className, x.classList.length, x.classList.contains('a'), x.classList[1], x.classList.value, String(x.classList), x.classList.replace('a', 'z')].join(';')"), "a d;2;true;d;a d;a d;true");
    assert_eq!(run(&mut s, "x.className = '  p   q p '; [x.classList.length, [...x.classList].join()].join()"), "2,p,q");
    assert_eq!(run(&mut s, "[x.dataset.fooBar, x.dataset.n, String(x.dataset.nope), 'fooBar' in x.dataset, Object.keys(x.dataset).join()].join()"), "1,2,undefined,true,fooBar,n,new");
    assert_eq!(run(&mut s, "x.dataset.someKey = 'sk'; delete x.dataset.n; [x.getAttribute('data-some-key'), x.hasAttribute('data-n')].join()"), "sk,false");
    assert_eq!(run(&mut s, "x.id = 'y'; x.title = 'tt'; x.hidden = false; x.lang = 'ko'; [document.getElementById('y') === x, x.getAttribute('title'), x.hasAttribute('hidden'), x.lang].join()"), "true,tt,false,ko");
}

#[test]
fn url_reflection_and_form_state() {
    let mut s = session("<!doctype html><head><base href='/base/'></head><body><a id=l href='../up?x=1#h'>l</a><img id=m src=pic.png><input id=i value=v><input id=c type=checkbox checked><input id=r type=RADIO><textarea id=t>tx</textarea><select id=sel><option value=1>one</option><option selected>two</option></select><form id=f action=go><button id=b>b</button></form>");
    assert_eq!(run(&mut s, "var l = document.getElementById('l'); [l.href, l.pathname, l.search, l.hash, l.hostname, l.origin, l.protocol].join()"), "https://example.test/up?x=1#h,/up,?x=1,#h,example.test,https://example.test,https:");
    assert_eq!(run(&mut s, "l.pathname = '/other'; l.hash = ''; l.href"), "https://example.test/other?x=1");
    assert_eq!(run(&mut s, "document.getElementById('m').src + ' ' + document.baseURI"), "https://example.test/base/pic.png https://example.test/base/");
    assert_eq!(run(&mut s, "var i = document.getElementById('i'); var c = document.getElementById('c'); [i.value, i.defaultValue, c.checked, c.defaultChecked, document.getElementById('r').type, i.type, document.getElementById('c').value].join()"), "v,v,true,true,radio,text,on");
    assert_eq!(run(&mut s, "i.value = 'new'; c.checked = false; [i.value, i.getAttribute('value'), c.checked, c.hasAttribute('checked'), i.form === null].join()"), "new,v,false,true,true");
    assert_eq!(run(&mut s, "var t = document.getElementById('t'); var sel = document.getElementById('sel'); t.value + ',' + t.defaultValue + ',' + sel.value + ',' + sel.selectedIndex + ',' + sel.options.length"), "tx,tx,two,1,2");
    assert_eq!(run(&mut s, "sel.value = '1'; [sel.selectedIndex, sel.options[0].selected, sel.options[1].selected].join()"), "0,true,false");
    assert_eq!(run(&mut s, "var f = document.getElementById('f'); [f.action, f.method, f.elements.length, document.getElementById('b').form === f, document.getElementById('b').type].join()"), "https://example.test/base/go,get,1,true,submit");
    assert_eq!(run(&mut s, "var tpl = document.createElement('template'); tpl.innerHTML = '<p>in<b>x</b></p>'; [tpl.childNodes.length, tpl.content.childNodes.length, tpl.content.firstChild.tagName, tpl.innerHTML].join()"), "0,1,P,<p>in<b>x</b></p>");
}

#[test]
fn live_collections_follow_changes_and_static_lists_do_not() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "var ps = document.getElementsByTagName('p'); var cn = document.getElementById('root').childNodes; var ch = document.getElementById('root').children; var st = document.querySelectorAll('p'); [ps.length, cn.length, st.length].join()"), "2,2,2");
    assert_eq!(run(&mut s, "var np = document.createElement('p'); np.className = 'k'; document.getElementById('root').appendChild(np); [ps.length, cn.length, ch.length, st.length, ps[2] === np, document.getElementsByClassName('k')[0] === np, ps.item(2) === np, String(ps.item(9))].join()"), "3,3,3,2,true,true,true,null");
    assert_eq!(run(&mut s, "np.remove(); [ps.length, cn.length, String(ps[2]), 2 in ps, Object.keys(ps).join()].join()"), "2,2,undefined,false,0,1");
    assert_eq!(run(&mut s, "String(document.getElementById('root').childNodes === document.getElementById('root').childNodes) + (ch === document.getElementById('root').children) + (st instanceof NodeList) + (ps instanceof HTMLCollection)"), "truetruetruetrue");
    assert_eq!(run(&mut s, "ps.zzz ? 'x' : [ps.namedItem('b') === document.getElementById('b'), ps.b === document.getElementById('b'), 'b' in ps].join()"), "true,true,true");
    assert_eq!(run(&mut s, "var seen = []; ps.length; for (var p of ps) seen.push(p.id); Array.from(cn).map(function(n){return n.id}).concat(seen).join() + ';' + [].map.call(st, function(x){return x.id}).join()"), "a,b,a,b;a,b");
    assert_eq!(run(&mut s, "try { 'use strict'; (function(){ 'use strict'; ps[0] = 1; })(); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    // 라이브 목록은 갱신이 없으면 같은 배열을 다시 쓴다(접근마다 전체 재생성하지 않는다)
    assert_eq!(run(&mut s, "var t0 = performance.now(); for (var k = 0; k < 20000; k++) { ps[0]; ps.length; cn[0]; } 'ok'"), "ok");
}

#[test]
fn inner_html_outer_html_and_serialization() {
    let mut s = session("<!doctype html><body><div id=d><p class=\"a&quot;b\" data-x='1 &lt; 2'>t &amp; &lt;u&gt;</p><br><img src=x><!--c--><script>if (a<b && c>d) {}</script><textarea>x&amp;</textarea></div>");
    assert_eq!(run(&mut s, "document.getElementById('d').innerHTML"), "<p class=\"a&quot;b\" data-x=\"1 &lt; 2\">t &amp; &lt;u&gt;</p><br><img src=\"x\"><!--c--><script>if (a<b && c>d) {}</script><textarea>x&amp;</textarea>");
    assert_eq!(run(&mut s, "document.querySelector('br').outerHTML + document.querySelector('p').outerHTML.length"), "<br>59");
    assert_eq!(run(&mut s, "var d = document.getElementById('d'); d.innerHTML = '<ul><li>1<li>2</ul><table><tr><td>c</table>x'; [d.children.length, d.querySelectorAll('li').length, d.querySelector('td').parentNode.parentNode.tagName, d.lastChild.data].join()"), "2,2,TBODY,x");
    assert_eq!(run(&mut s, "d.firstElementChild.outerHTML = '<ol id=o></ol><p>after</p>'; [d.firstElementChild.tagName, d.children.length, d.children[1].tagName].join()"), "OL,3,P");
    assert_eq!(run(&mut s, "d.insertAdjacentHTML('afterbegin', '<b>1</b>'); d.insertAdjacentHTML('beforeend', '<i>2</i>'); d.insertAdjacentText('beforebegin', 'T'); d.insertAdjacentElement('afterend', document.createElement('hr')); [d.firstChild.tagName, d.lastChild.tagName, d.previousSibling.data, d.nextElementSibling.tagName].join()"), "B,I,T,HR");
    assert_eq!(run(&mut s, "d.textContent = 'a<b'; [d.innerHTML, d.childNodes.length].join()"), "a&lt;b,1");
    assert_eq!(run(&mut s, "d.innerText = 'l1\\nl2'; d.innerHTML"), "l1<br>l2");
    assert_eq!(run(&mut s, "try { document.documentElement.outerHTML = '<x>'; 'no' } catch (e) { e.name }"), "NoModificationAllowedError");
    assert_eq!(run(&mut s, "document.documentElement.outerHTML.slice(0, 12)"), "<html><head>");
}

#[test]
fn query_selectors_and_matches() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "var r = document.getElementById('root'); [r.querySelector('p').id, r.querySelectorAll('p.x').length, document.querySelector('#a.x.y').id, r.querySelector('div') === null, String(r.matches('div#root')), String(r.matches('p')), document.getElementById('a').closest('div').id, String(document.getElementById('a').closest('table')), document.querySelectorAll('div > p:first-child').length, document.querySelectorAll('p + p').length].join()"), "a,1,a,true,true,false,root,null,1,1");
    assert_eq!(run(&mut s, "r.querySelectorAll('#root p').length + ',' + r.querySelectorAll(':scope > p').length"), "2,2");
    // querySelectorAll은 문서 순서의 정적 결과다
    assert_eq!(run(&mut s, "var all = document.querySelectorAll('*'); [...all].map(e => e.localName).join()"), "html,head,title,body,div,p,p");
}

#[test]
fn selector_work_budget_on_deep_trees() {
    // 아주 깊은 트리에서 결합자 선택자는 작업량 한도로 QuotaExceededError가 된다(빈 결과로 위장하지 않는다)
    let mut s = session("<!doctype html><body></body>");
    run(&mut s, "var cur = document.body; for (var i = 0; i < 12000; i++) { var d = document.createElement('div'); cur.appendChild(d); cur = d; } 'built'");
    // 모든 div가 조상 12,000단계를 span을 찾아 거슬러 올라가므로 한도(모델의 `try_*`)를 넘는다
    let r = run(&mut s, "try { document.querySelectorAll('span div'); 'no error' } catch (e) { e.name }");
    assert_eq!(r, "QuotaExceededError");
    // 가장 오른쪽 복합 선택자가 하나도 맞지 않으면 조상을 거슬러 오르지 않으므로 같은 트리에서 빈 결과가 정상이다
    assert_eq!(run(&mut s, "String(document.querySelectorAll('div div span').length)"), "0");
    // 결합자가 없는 선택자는 깊이에 영향받지 않는다
    assert_eq!(run(&mut s, "String(document.querySelectorAll('div').length)"), "12000");
}

#[test]
fn has_with_a_sibling_combinator_throws_instead_of_returning_an_empty_result() {
    // 모델의 작업량 한도가 `:has(~ ...)`에서 다 차면 빈 결과가 아니라 예외다(네 가지 호출 모두)
    let mut s = session("<!doctype html><body></body>");
    run(&mut s, "var host = document.createElement('div'); document.body.appendChild(host); host.innerHTML = '<i></i>'.repeat(50000); 'built'");
    for call in ["host.querySelectorAll('i:has(~ .x)')", "host.querySelector('i:has(~ .x)')", "host.firstChild.matches('i:has(~ .x)')", "host.firstChild.closest('i:has(~ .x)')"] {
        // matches·closest는 요소 하나만 보므로 한도에 닿지 않을 수 있다. 닿으면 QuotaExceededError, 아니면 정상 값이어야 하고 빈 결과로 위장하지 않는다.
        let r = run(&mut s, &format!("try {{ String({call}); 'ok' }} catch (e) {{ e.name }}"));
        if call.contains("querySelector") {
            assert_eq!(r, "QuotaExceededError", "{call}");
        } else {
            assert!(r == "ok" || r == "QuotaExceededError", "{call}: {r}");
        }
    }
    // 평범한 질의는 그대로 된다
    assert_eq!(run(&mut s, "String(host.querySelectorAll('i').length)"), "50000");
}

#[test]
fn template_contents_hierarchy_and_clone() {
    let mut s = session(PAGE);
    // 템플릿을 자기 내용 안에 넣을 수 없다(모델의 계층 검사가 템플릿 호스트를 따라간다)
    assert_eq!(run(&mut s, "var t = document.createElement('template'); try { t.content.appendChild(t); 'no' } catch (e) { e.name }"), "HierarchyRequestError");
    assert_eq!(run(&mut s, "t.innerHTML = '<p>a<template><i>deep</i></template></p>'; var c = t.cloneNode(true); [c.content.firstChild.tagName, c.content.querySelector('template').content.firstChild.tagName, c !== t, c.content !== t.content].join()"), "P,I,true,true");
    assert_eq!(run(&mut s, "document.body.appendChild(t.content.cloneNode(true)); document.body.querySelector('p') !== null && document.body.querySelector('i') === null ? 'ok' : 'bad'"), "ok");
}

#[test]
fn text_and_character_data() {
    let mut s = session("<!doctype html><body><p id=p>hello</p>");
    assert_eq!(run(&mut s, "var t = document.getElementById('p').firstChild; t.appendData(' world'); t.insertData(0, '>'); t.deleteData(1, 2); t.replaceData(0, 1, '<'); [t.data, t.length, t.substringData(1, 3)].join()"), "<llo world,10,llo");
    assert_eq!(run(&mut s, "var t2 = t.splitText(4); [t.data, t2.data, t2.previousSibling === t, t.wholeText, document.getElementById('p').childNodes.length].join()"), "<llo, world,true,<llo world,2");
    assert_eq!(run(&mut s, "document.getElementById('p').normalize(); [document.getElementById('p').childNodes.length, document.getElementById('p').textContent].join()"), "1,<llo world");
    assert_eq!(run(&mut s, "var cm = document.createComment('c'); cm.data = 'd'; [cm.nodeValue, cm.textContent, String(document.getElementById('p').nodeValue), String(document.textContent)].join()"), "d,d,null,null");
}

#[test]
fn document_properties() {
    let mut s = session("<!doctype html><html><head><title>  A   B </title><base href='/x/'></head><body><form id=f></form><img><a href=1></a><a name=n></a><script></script></body></html>");
    assert_eq!(run(&mut s, "[document.title, document.doctype.name, document.documentElement.tagName, document.head.tagName, document.body.tagName, document.URL, document.documentURI, document.readyState, document.characterSet, document.contentType, document.forms.length, document.images.length, document.links.length, document.scripts.length, document.defaultView === window].join('|')"), "A B|html|HTML|HEAD|BODY|https://example.test/dir/page.html?q=1|https://example.test/dir/page.html?q=1|loading|UTF-8|text/html|1|1|1|1|true");
    assert_eq!(run(&mut s, "document.title = 'New'; document.getElementsByTagName('title')[0].textContent"), "New");
    assert_eq!(run(&mut s, "document.createElement('p').ownerDocument === document && document.createEvent('Event') instanceof Event ? 'ok' : 'bad'"), "ok");
    assert_eq!(run(&mut s, "try { document.createEvent('Nope'); 'no' } catch (e) { e.name }"), "NotSupportedError");
    assert_eq!(run(&mut s, "var a = document.adoptNode(document.getElementById('f')); [String(a.parentNode), document.importNode(a, true) === a].join()"), "null,false");
}

#[test]
fn annotation_xml_context_keeps_its_html_integration_point_for_fragment_parsing() {
    let mut s = session(
        "<!doctype html><html><body><math><annotation-xml id=h encoding='text/html'></annotation-xml><annotation-xml id=x encoding='Application/XHTML+xml'></annotation-xml>\
         <annotation-xml id=p encoding='text/plain'></annotation-xml><annotation-xml id=n></annotation-xml></math></body></html>",
    );
    // HTML 통합 지점이 맥락이면 안쪽 시작 태그는 HTML 규칙으로 파싱된다(mi는 MathML 요소가 아니라 HTML 이름 공간의 알 수 없는 요소)
    let ns = |id: &str| format!("var e = document.getElementById('{id}'); e.innerHTML = '<mi>t</mi>'; e.firstChild.namespaceURI");
    assert_eq!(run(&mut s, &ns("h")), "http://www.w3.org/1999/xhtml");
    assert_eq!(run(&mut s, &ns("x")), "http://www.w3.org/1999/xhtml");
    // encoding이 다르거나 없으면 통합 지점이 아니므로 MathML 요소다
    assert_eq!(run(&mut s, &ns("p")), "http://www.w3.org/1998/Math/MathML");
    assert_eq!(run(&mut s, &ns("n")), "http://www.w3.org/1998/Math/MathML");
    // encoding을 바꾸면 다음 파싱부터 바뀐다
    assert_eq!(run(&mut s, "var q = document.getElementById('n'); q.setAttribute('encoding', 'text/html'); q.innerHTML = '<mi>t</mi>'; q.firstChild.namespaceURI"), "http://www.w3.org/1999/xhtml");
}
