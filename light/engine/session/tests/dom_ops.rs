//! DOM 소유 관계와 변경 연산 회귀 시험: template 내용의 wrapper 수명, 실패한 replaceChildren, replaceWith·replaceChild, 이벤트 경로.
mod common;
use common::*;

// ---- 11. template 내용의 wrapper는 template과 함께 산다

#[test]
fn template_content_expandos_and_listeners_survive_gc_while_the_template_is_held() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.hits = 0;
         (function(){
           var t = document.createElement('template'); t.innerHTML = '<p id=tp>x</p>';
           var c = t.content; c.expando = { v: 7 }; c.addEventListener('ping', function(){ hits++; });
           c.firstChild.mark = 'inner'; globalThis.keep = t;
         })()",
    );
    for _ in 0..3 {
        s.collect();
    }
    assert_eq!(run(&mut s, "keep.content.expando.v + ',' + keep.content.firstChild.mark"), "7,inner");
    assert_eq!(run(&mut s, "keep.content.dispatchEvent(new Event('ping')); String(hits)"), "1");
}

#[test]
fn connected_template_content_wrappers_survive_gc_with_no_js_references() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "(function(){
           var t = document.createElement('template'); t.id = 'tpl'; t.innerHTML = '<p>y</p>';
           t.content.expando = 'kept'; t.content.firstChild.mark = 'kept2'; document.body.appendChild(t);
         })()",
    );
    for _ in 0..3 {
        s.collect();
    }
    assert_eq!(run(&mut s, "var c = document.getElementById('tpl').content; c.expando + ',' + c.firstChild.mark"), "kept,kept2");
}

// ---- 12. 실패한 replaceChildren은 내용을 지우지 않는다

#[test]
fn failed_replace_children_leaves_the_content_untouched() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "var d = document.createElement('div'); d.innerHTML = '<b>1</b><i>2</i>';
             var name; try { d.replaceChildren(d); } catch (e) { name = e.name; }
             name + ':' + d.innerHTML"
        ),
        "HierarchyRequestError:<b>1</b><i>2</i>"
    );
    // 문서에 글자를 넣는 것도 거절되고 문서 요소는 그대로다
    assert_eq!(
        run(&mut s, "var n2; try { document.replaceChildren(document.createTextNode('x')); } catch (e) { n2 = e.name; } n2 + ':' + document.documentElement.nodeName + ':' + document.childNodes.length"),
        "HierarchyRequestError:HTML:2"
    );
    // 문서 요소를 다른 요소로 바꾸는 replaceChildren은 된다(기존 자식은 모두 사라지므로)
    assert_eq!(run(&mut s, "var h2 = document.createElement('html'); document.replaceChildren(h2); String(document.documentElement === h2) + ':' + document.childNodes.length"), "true:1");
}

// ---- 13. replaceWith

#[test]
fn replace_with_itself_keeps_the_node_in_place_and_uses_the_viable_next_sibling() {
    let mut s = session(PAGE);
    assert_eq!(run(&mut s, "var a = document.getElementById('a'); a.replaceWith(a); document.getElementById('root').innerHTML"), "<p id=\"a\" class=\"x y\">hello</p><p id=\"b\">world</p>");
    assert_eq!(run(&mut s, "String(a.parentNode === document.getElementById('root'))"), "true");
    // 인자에 자기 자신이 섞여도 바꾼 자리에서 살아 있다
    assert_eq!(run(&mut s, "a.replaceWith('x', a); document.getElementById('root').innerHTML"), "x<p id=\"a\" class=\"x y\">hello</p><p id=\"b\">world</p>");
    assert_eq!(run(&mut s, "a.replaceWith(document.createElement('hr'), 'tail'); document.getElementById('root').innerHTML"), "x<hr>tail<p id=\"b\">world</p>");
    assert_eq!(run(&mut s, "String(a.parentNode)"), "null");
}

// ---- 14. replaceChild는 교체로 검사한다

#[test]
fn the_document_element_can_be_replaced() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "var old = document.documentElement; var n = document.createElement('html');
             var r = document.replaceChild(n, old);
             String(r === old) + ':' + String(document.documentElement === n) + ':' + String(old.parentNode)"
        ),
        "true:true:null"
    );
    assert_eq!(run(&mut s, "var n2 = document.createElement('html'); document.documentElement.replaceWith(n2); String(document.documentElement === n2)"), "true");
    // 요소가 둘이 되거나 doctype 앞으로 오는 교체는 여전히 거절된다
    let mut t = session(PAGE);
    assert_eq!(
        run(
            &mut t,
            "var f = document.createDocumentFragment(); f.append(document.createElement('a'), document.createElement('b'));
             var e1; try { document.replaceChild(f, document.documentElement); } catch (e) { e1 = e.name; }
             var e2; try { document.replaceChild(document.createElement('x'), document.doctype); } catch (e) { e2 = e.name; }
             var e3; try { document.replaceChild(document.createTextNode('t'), document.documentElement); } catch (e) { e3 = e.name; }
             e1 + ',' + e2 + ',' + e3 + ',' + document.documentElement.nodeName + ',' + document.childNodes.length"
        ),
        "HierarchyRequestError,HierarchyRequestError,HierarchyRequestError,HTML,2"
    );
}

#[test]
fn a_doctype_can_be_replaced_by_an_element_when_the_document_has_no_element() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "document.removeChild(document.documentElement);
             var c = document.createComment('c'); document.appendChild(c);
             var dt = document.doctype;
             var n = document.createElement('html');
             var r = document.replaceChild(n, dt);
             String(r === dt) + ':' + String(document.documentElement === n) + ':' + String(dt.parentNode) + ':' + document.childNodes.length"
        ),
        "true:true:null:2"
    );
    // doctype이 바뀌는 자리 뒤에 따라오면 요소로 바꿀 수 없다(주석을 요소로 바꾸는데 뒤에 doctype이 있다)
    let mut t = session(PAGE);
    assert_eq!(
        run(
            &mut t,
            "document.removeChild(document.documentElement);
             var c = document.createComment('c'); document.insertBefore(c, document.doctype);
             var e; try { document.replaceChild(document.createElement('html'), c); } catch (x) { e = x.name; }
             e + ':' + document.childNodes.length + ':' + String(document.documentElement)"
        ),
        "HierarchyRequestError:2:null"
    );
}

#[test]
fn replace_child_makes_one_mutation_record() {
    let mut s = session(PAGE);
    run(
        &mut s,
        "globalThis.log = []; var r = document.getElementById('root'); var a = document.getElementById('a'); var b = document.getElementById('b');
         var mo = new MutationObserver(function(l){ l.forEach(function(x){ log.push(x.type + ':' + x.addedNodes.length + '/' + x.removedNodes.length + ':' + (x.previousSibling && x.previousSibling.id) + ':' + (x.nextSibling && x.nextSibling.id)); }); });
         mo.observe(r, { childList: true });
         r.replaceChild(document.createElement('s'), a);",
    );
    assert_eq!(run(&mut s, "log.join()"), "childList:1/1:null:b");
}

// ---- 15. 이벤트 경로는 어떤 wrapper가 이미 있는지와 무관하다

#[test]
fn event_path_is_built_from_the_native_tree() {
    let mut s = session(PAGE);
    // 대상 `a` 말고는 조상 wrapper가 만들어지지 않은 상태에서 경로를 읽는다
    assert_eq!(
        run(
            &mut s,
            "var out; document.getElementById('a').addEventListener('ping', function(e){ out = e.composedPath().map(function(n){ return n === window ? 'window' : n.nodeName; }).join('>'); });
             document.getElementById('a').dispatchEvent(new Event('ping', { bubbles: true })); out"
        ),
        "P>DIV>BODY>HTML>#document>window"
    );
}
