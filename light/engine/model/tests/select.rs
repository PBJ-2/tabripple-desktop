//! 선택자 시험. 근거: Selectors Level 4, WHATWG DOM 4.2.6(querySelector·matches·closest), HTML 4.16(상태 의사 클래스).
mod common;
use common::*;
use tabripple_read_model::parse::{parse_html_with, ParseOptions};
use tabripple_read_model::select::{closest, matches, query_selector, query_selector_all, Selector};
use tabripple_read_model::{parse_html, Document, NodeKey};

const PAGE: &str = r#"<!doctype html><html lang="ko"><body>
<div id="app" class="root wide"><header><nav class="top"><a href="/a" id="la">A</a><a href="https://x.test/b" id="lb" class="ext">B</a></nav></header>
<main><section id="s1"><h2>One</h2><p id="p1">p1</p><p id="p2" class="note">p2</p><p id="p3">p3</p></section>
<section id="s2" data-kind="Alpha-Beta"><ul id="u"><li id="i1">a</li><li id="i2" class="on">b</li><li id="i3">c</li><li id="i4">d</li></ul></section></main>
<form id="f"><input id="name" type="text" required><input id="pw" type="password"><input id="cb" type="checkbox" checked><input id="off" disabled>
<fieldset id="fs" disabled><legend><input id="inlegend"></legend><input id="infs"></fieldset>
<select id="sel"><option id="o1">x</option><option id="o2" selected>y</option></select><textarea id="ta" readonly></textarea><button id="btn">go</button></form>
<p id="empty"></p><p id="blank"> </p><div id="ce" contenteditable><span id="ince">e</span></div>
</div></body></html>"#;

fn doc() -> Document {
    parse_html(PAGE).document
}

fn ids(d: &Document, keys: &[NodeKey]) -> Vec<String> {
    keys.iter().map(|&k| d.attr(k, "id").unwrap_or("?").to_string()).collect()
}

fn all(d: &Document, sel: &str) -> Vec<String> {
    let s = Selector::parse(sel).unwrap_or_else(|e| panic!("{sel}: {e}"));
    ids(d, &query_selector_all(d, d.root(), &s))
}

#[test]
fn type_class_id_and_attribute_selectors() {
    let d = doc();
    assert_eq!(all(&d, "#p2"), ["p2"]);
    assert_eq!(all(&d, ".note"), ["p2"]);
    assert_eq!(all(&d, "div.root.wide"), ["app"]);
    assert_eq!(all(&d, "h2"), ["?"]);
    assert_eq!(all(&d, "a[href]"), ["la", "lb"]);
    assert_eq!(all(&d, "a[href^='https']"), ["lb"]);
    assert_eq!(all(&d, "a[href$='/a']"), ["la"]);
    assert_eq!(all(&d, "[data-kind|=alpha i]"), ["s2"], "case-insensitive flag");
    assert_eq!(all(&d, "[data-kind='alpha-beta']"), [] as [&str; 0], "values are case-sensitive by default");
    assert_eq!(all(&d, "[class~=on]"), ["i2"]);
    assert_eq!(all(&d, "a[href*='x.test']"), ["lb"]);
}

#[test]
fn html_names_are_case_insensitive_in_html_documents() {
    let d = doc();
    assert_eq!(all(&d, "SECTION#s1"), ["s1"]);
    assert_eq!(all(&d, "A[HREF]"), ["la", "lb"]);
    // id·class는 대소문자를 구분한다(standards mode)
    assert_eq!(all(&d, "#P1"), [] as [&str; 0]);
}

#[test]
fn combinators_and_structural_pseudo_classes() {
    let d = doc();
    assert_eq!(all(&d, "section > p"), ["p1", "p2", "p3"]);
    assert_eq!(all(&d, "h2 + p"), ["p1"]);
    assert_eq!(all(&d, "h2 ~ p"), ["p1", "p2", "p3"]);
    assert_eq!(all(&d, "main section ul li"), ["i1", "i2", "i3", "i4"]);
    assert_eq!(all(&d, "li:first-child"), ["i1"]);
    assert_eq!(all(&d, "li:last-child"), ["i4"]);
    assert_eq!(all(&d, "li:nth-child(2n)"), ["i2", "i4"]);
    assert_eq!(all(&d, "li:nth-last-child(1)"), ["i4"]);
    assert_eq!(all(&d, "li:nth-child(odd):not(.on)"), ["i1", "i3"]);
    assert_eq!(all(&d, "p:only-of-type"), [] as [&str; 0]);
    assert_eq!(all(&d, "ul:only-child"), ["u"]);
    assert_eq!(all(&d, "section:nth-of-type(2)"), ["s2"]);
    assert_eq!(all(&d, "p:empty"), ["empty"]);
    assert_eq!(all(&d, ":root"), ["?"]);
    assert_eq!(all(&d, ":is(#i1, #i3)"), ["i1", "i3"]);
    assert_eq!(all(&d, ":where(.top, #u) > *"), ["la", "lb", "i1", "i2", "i3", "i4"]);
    assert_eq!(all(&d, "section:has(ul)"), ["s2"]);
    assert_eq!(all(&d, "section:has(> h2)"), ["s1"]);
    assert_eq!(all(&d, "li:nth-child(1 of .on)"), ["i2"]);
    assert_eq!(all(&d, "li:nth-child(2 of .on)"), [] as [&str; 0]);
}

#[test]
fn form_state_pseudo_classes_follow_html() {
    let d = doc();
    assert_eq!(all(&d, "input:checked"), ["cb"]);
    assert_eq!(all(&d, "option:checked"), ["o2"]);
    assert_eq!(all(&d, "input:required"), ["name"]);
    assert_eq!(all(&d, "input:optional"), ["pw", "cb", "off", "inlegend", "infs"]);
    // fieldset[disabled]의 후손은 비활성이지만 첫 legend 안은 아니다(4.16.3)
    assert_eq!(all(&d, ":disabled"), ["off", "fs", "infs"]);
    assert_eq!(all(&d, "input:enabled"), ["name", "pw", "cb", "inlegend"]);
    assert_eq!(all(&d, "textarea:read-only"), ["ta"]);
    assert_eq!(all(&d, "input:read-write"), ["name", "pw", "inlegend"]);
    assert_eq!(all(&d, "#ince:read-write"), ["ince"], "contenteditable descendants are editable");
    assert_eq!(all(&d, "a:any-link"), ["la", "lb"]);
    assert_eq!(all(&d, "a:link"), ["la", "lb"]);
}

#[test]
fn user_action_states_match_nothing_in_a_static_read() {
    let d = doc();
    for s in [":hover", ":active", ":focus", ":focus-within", ":focus-visible", ":visited", "a:target"] {
        assert_eq!(all(&d, s), [] as [&str; 0], "{s}");
    }
}

#[test]
fn query_selector_is_scoped_but_evaluates_against_the_whole_tree() {
    let d = doc();
    let s2 = by_id(&d, "s2");
    let sel = Selector::parse("main li").unwrap();
    // 범위는 s2의 자손이지만 선택자는 범위 밖 조상(main)을 볼 수 있다
    assert_eq!(ids(&d, &query_selector_all(&d, s2, &sel)), ["i1", "i2", "i3", "i4"]);
    assert_eq!(d.attr(query_selector(&d, s2, &sel).unwrap(), "id"), Some("i1"));
    // 범위 자신은 결과에 들어가지 않는다
    let me = Selector::parse("section").unwrap();
    assert!(query_selector(&d, s2, &me).is_none());
    // :scope는 범위 요소
    let sc = Selector::parse(":scope > ul > li.on").unwrap();
    assert_eq!(ids(&d, &query_selector_all(&d, s2, &sc)), ["i2"]);
    assert!(query_selector_all(&d, by_id(&d, "s1"), &sc).is_empty());
}

#[test]
fn results_are_a_static_list_in_document_order() {
    let mut d = doc();
    let sel = Selector::parse("li").unwrap();
    let before = query_selector_all(&d, d.root(), &sel);
    let extra = d.create_element(html5ever::ns!(html), html5ever::LocalName::from("li"), vec![]);
    let u = by_id(&d, "u");
    d.insert_before(u, extra, d.first_child(u)).unwrap();
    assert_eq!(before.len(), 4, "an earlier result does not change");
    let after = query_selector_all(&d, d.root(), &sel);
    assert_eq!(after.len(), 5);
    assert_eq!(after[0], extra, "document order");
}

#[test]
fn matches_and_closest() {
    let d = doc();
    let p2 = by_id(&d, "p2");
    assert!(matches(&d, p2, &Selector::parse("section > .note").unwrap()));
    assert!(!matches(&d, p2, &Selector::parse("ul p").unwrap()));
    assert_eq!(d.attr(closest(&d, p2, &Selector::parse("section, main").unwrap()).unwrap(), "id"), Some("s1"));
    assert_eq!(closest(&d, p2, &Selector::parse("p").unwrap()), Some(p2), "closest includes the element itself");
    assert!(closest(&d, p2, &Selector::parse("table").unwrap()).is_none());
    // 요소가 아닌 노드는 일치하지 않는다
    let text = d.first_child(p2).unwrap();
    assert!(!matches(&d, text, &Selector::parse("*").unwrap()));
}

#[test]
fn invalid_and_unsupported_selectors_are_errors_not_empty_results() {
    for bad in ["", "   ", "div[", "div >", "> div", ":unknown", "p:made-up(1)", "::before", "p::after", "a:hover:", "[=x]", "div,,p", ".1x", "#"] {
        let e = Selector::parse(bad).err();
        assert!(e.is_some(), "{bad:?} should be a syntax error");
        assert_eq!(e.unwrap().message, bad);
    }
}

#[test]
fn escapes_and_unicode_identifiers() {
    let d = parse_html("<body><p id='a:b' class='한글 ok'>x</p><p id='1num'>y</p><div class='a.b'>z</div>").document;
    let q = |s: &str| query_selector_all(&d, d.root(), &Selector::parse(s).unwrap()).len();
    assert_eq!(q("#a\\:b"), 1);
    assert_eq!(q(".한글"), 1);
    assert_eq!(q("#\\31 num"), 1);
    assert_eq!(q(".a\\.b"), 1);
    assert_eq!(q("[id='a:b']"), 1);
}

#[test]
fn quirks_mode_makes_class_and_id_case_insensitive() {
    let q = parse_html("<p id=X class=Y>x</p>").document;
    let std = parse_html_with("<!doctype html><p id=X class=Y>x</p>", &ParseOptions::default()).document;
    let count = |d: &Document, s: &str| query_selector_all(d, d.root(), &Selector::parse(s).unwrap()).len();
    assert_eq!(count(&q, "#x"), 1);
    assert_eq!(count(&q, ".y"), 1);
    assert_eq!(count(&std, "#x"), 0);
    assert_eq!(count(&std, ".y"), 0);
}

#[test]
fn matching_on_a_deep_tree_does_not_use_the_call_stack() {
    // 조상 사슬이 수만 겹이어도 하위 결합자 검사는 반복으로 돈다(첫 조상에서 일치하는 경우)
    let mut html = String::from("<!doctype html><body>");
    for _ in 0..5_000 {
        html.push_str("<div>");
    }
    html.push_str("<p id=leaf class=t>x</p>");
    let d = parse_html_with(&html, &ParseOptions { max_depth: 10_000, ..Default::default() }).document;
    assert_eq!(all(&d, "div div p.t"), ["leaf"]);
    assert_eq!(all(&d, "body > div > div p"), ["leaf"]);
    assert_eq!(all(&d, "div:first-child p"), ["leaf"]);
}
