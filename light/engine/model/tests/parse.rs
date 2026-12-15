//! 파서 연결부 시험. 근거: WHATWG HTML 13.2.6(트리 구성: 암묵 요소, 포맷 요소 adoption agency, 표 foster parenting,
//! template 내용 조각), 13.2.6.4.x의 script 끝 태그 처리, 4.12.1.x document.write의 삽입 지점.
mod common;
use common::*;
use tabripple_read_model::dom::mark;
use tabripple_read_model::parse::{parse_fragment_into, ParseOptions};
use tabripple_read_model::{parse_html, HtmlParser, NodeKind, ParseStep};

#[test]
fn implied_elements_are_created_for_a_bare_fragment_of_text() {
    let p = parse_html("hello");
    assert_eq!(outline(&p.document, p.document.root()), "html(head,body(\"hello\"))");
}

#[test]
fn adoption_agency_repairs_misnested_formatting_elements() {
    // WHATWG 13.2.6.4.7 "adoption agency algorithm": </b>가 열린 <i>를 걸쳐 닫히면 i가 복제되어 이어진다
    let p = parse_html("<!doctype html><p>two<b>bold<i>both</b>italic</i>");
    assert_eq!(body_outline(&p.document), "body(p(\"two\",b(\"bold\",i(\"both\")),i(\"italic\")))");
    assert!(p.error_count > 0, "the repair is a parse error");
}

#[test]
fn unclosed_paragraphs_and_table_rows_close_implicitly() {
    let p = parse_html("<!doctype html><p>one<p>two<table><tr><td>a<td>b<tr><td>c</table>after");
    assert_eq!(body_outline(&p.document), "body(p(\"one\"),p(\"two\"),table(tbody(tr(td(\"a\"),td(\"b\")),tr(td(\"c\")))),\"after\")");
}

#[test]
fn foster_parenting_moves_stray_table_content_before_the_table() {
    // 13.2.6.1 foster parenting: 표 안에 놓일 수 없는 글자와 요소는 표 앞으로 간다
    let p = parse_html("<!doctype html><table>stray<b>bold</b><tr><td>x</table>");
    assert_eq!(body_outline(&p.document), "body(\"stray\",b(\"bold\"),table(tbody(tr(td(\"x\")))))");
}

#[test]
fn nesting_rules_unwrap_nested_anchors_and_forms() {
    let p = parse_html("<!doctype html><a href=1>x<a href=2>y</a></a><form id=f1><form id=f2>z</form></form>");
    let b = body_outline(&p.document);
    assert_eq!(b, "body(a(\"x\"),a(\"y\"),form(\"z\"))", "{b}");
}

#[test]
fn comments_doctype_and_raw_text_elements() {
    let p = parse_html("<!DOCTYPE html><!--c--><title>T &amp; U</title><style>a<b{}</style><script>if(1<2)x='</p>'</script><textarea>&lt;p&gt;</textarea>");
    let d = &p.document;
    assert_eq!(d.kind(d.first_child(d.root()).unwrap()), Some(NodeKind::Doctype));
    assert_eq!(d.text_content(by_id_or(d, "title")), "T & U");
    let body = body_outline(d);
    assert!(body.contains("textarea(\"<p>\")"), "{body}");
    assert!(d.descendants(d.root()).any(|k| d.character_data(k) == Some("a<b{}")), "style text is raw");
    assert!(d.descendants(d.root()).any(|k| d.character_data(k) == Some("if(1<2)x='</p>'")), "script text is raw");
}

fn by_id_or(d: &tabripple_read_model::Document, tag: &str) -> tabripple_read_model::NodeKey {
    d.descendants(d.root()).find(|&k| d.element(k).is_some_and(|e| &*e.local == tag)).expect("tag")
}

#[test]
fn character_references_are_decoded() {
    let p = parse_html("<p title=\"a&quot;b&#x41;\">&lt;&amp;&copy;&#128512;&nbsp;&bogus;&notit;</p>");
    let d = &p.document;
    let para = by_id_or(d, "p");
    assert_eq!(d.attr(para, "title"), Some("a\"bA"));
    // 모르는 이름은 그대로 남고, 세미콜론 없는 옛 이름(&not)은 본문에서 풀린다(13.2.5.72)
    assert_eq!(d.text_content(para), "<&©😀\u{a0}&bogus;¬it;");
}

#[test]
fn adjacent_text_chunks_merge_into_one_text_node() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<p>he");
    assert_eq!(p.run(), ParseStep::NeedInput);
    p.push("llo &am");
    assert_eq!(p.run(), ParseStep::NeedInput);
    p.push("p; world</p>");
    assert_eq!(p.run(), ParseStep::NeedInput);
    let d = p.finish().document;
    assert_eq!(body_outline(&d), "body(p(\"hello & world\"))");
}

#[test]
fn template_contents_live_in_a_separate_fragment() {
    let p = parse_html("<!doctype html><body><template id=t><p>hi</p><template><b>deep</b></template></template><div id=d></div>");
    let d = &p.document;
    let t = by_id(d, "t");
    assert_eq!(d.children(t).count(), 0, "contents are not children");
    let c = d.template_contents(t).expect("contents");
    assert_eq!(d.kind(c), Some(NodeKind::Fragment));
    assert_eq!(outline(d, c), "p(\"hi\"),template(template{b(\"deep\")})");
    let inner_p = d.first_child(c).unwrap();
    assert!(!d.is_connected(inner_p), "template contents belong to no connected tree");
    assert!(d.is_connected(t));
    // 연결된 트리 순회에는 템플릿 내용이 나오지 않는다
    assert!(d.descendants(d.root()).all(|k| k != inner_p));
}

#[test]
fn noscript_is_text_when_scripting_is_on_and_markup_when_off() {
    let on = parse_html("<body><noscript><p>enable js</p></noscript>");
    assert_eq!(body_outline(&on.document), "body(noscript(\"<p>enable js</p>\"))");
    let off = tabripple_read_model::parse::parse_html_with("<body><noscript><p>enable js</p></noscript>", &ParseOptions { scripting: false, ..Default::default() });
    assert_eq!(body_outline(&off.document), "body(noscript(p(\"enable js\")))");
}

#[test]
fn svg_and_mathml_foreign_content_keep_their_namespaces() {
    let p = parse_html("<body><svg viewBox='0 0 1 1'><clipPath/><foreignObject><p>html</p></foreignObject></svg><math><mi>x</mi></math>");
    let d = &p.document;
    let svg = by_id_or(d, "svg");
    assert_eq!(&*d.element(svg).unwrap().ns, "http://www.w3.org/2000/svg");
    assert!(d.element(svg).unwrap().attrs.iter().any(|a| &*a.name == "viewBox"), "svg attribute names get their camel case back");
    assert!(d.descendants(d.root()).any(|k| d.element(k).is_some_and(|e| &*e.local == "clipPath")));
    let html_p = by_id_or(d, "p");
    assert_eq!(&*d.element(html_p).unwrap().ns, "http://www.w3.org/1999/xhtml");
    assert_eq!(&*d.element(by_id_or(d, "math")).unwrap().ns, "http://www.w3.org/1998/Math/MathML");
}

#[test]
fn nesting_beyond_the_limit_stops_with_a_reason_instead_of_taking_quadratic_time() {
    // html5ever는 시작 태그마다 열린 요소 스택을 훑어 깊이에 제곱 비용이 든다(200,000겹이면 수십 초).
    // 한도를 넘으면 파싱을 끊고 사유를 알린다. 빈 문서 성공으로 위장하지 않는다.
    let mut html = String::from("<!doctype html><body>");
    for _ in 0..200_000 {
        html.push_str("<div>");
    }
    let t = std::time::Instant::now();
    let p = parse_html(&html);
    assert_eq!(p.stopped, Some(tabripple_read_model::parse::StopReason::TooDeep));
    assert!(t.elapsed().as_secs() < 5, "stopping took {:?}", t.elapsed());
    assert!(p.max_depth > 1_024 && p.max_depth < 1_024 + 4_096, "stopped at depth {}", p.max_depth);
    // 지금까지 만든 부분은 쓸 수 있다
    assert!(p.document.live_nodes() > 1_000);
}

#[test]
fn the_node_limit_stops_a_flat_flood_too() {
    let html = format!("<body>{}", "<i></i>".repeat(10_000));
    let p = tabripple_read_model::parse::parse_html_with(&html, &ParseOptions { max_nodes: 2_000, ..Default::default() });
    assert_eq!(p.stopped, Some(tabripple_read_model::parse::StopReason::TooManyNodes));
    let ok = tabripple_read_model::parse::parse_html_with(&html, &ParseOptions { max_nodes: 20_000, ..Default::default() });
    assert_eq!(ok.stopped, None);
}

#[test]
fn a_deep_tree_within_a_raised_limit_parses_and_drops_without_recursion() {
    // 호출 스택이 얕은 시험 스레드에서도 깊은 트리가 돌아야 한다(추출기·Drop·순회가 재귀하지 않는다)
    let depth = 10_000;
    let mut html = String::with_capacity(depth * 5 + 64);
    html.push_str("<!doctype html><body>");
    for _ in 0..depth {
        html.push_str("<div>");
    }
    html.push_str("<p id=deepest>bottom</p>");
    let p = tabripple_read_model::parse::parse_html_with(&html, &ParseOptions { max_depth: 20_000, ..Default::default() });
    assert_eq!(p.stopped, None);
    let d = &p.document;
    let deepest = by_id(d, "deepest");
    let mut n = 0usize;
    let mut cur = Some(deepest);
    while let Some(k) = cur {
        n += 1;
        cur = d.parent(k);
    }
    assert!(n > depth, "ancestor chain is {n} long");
    assert!(d.is_connected(deepest));
    assert_eq!(d.text_content(d.body().unwrap()), "bottom");
    drop(p);
}

#[test]
fn many_unclosed_formatting_elements_do_not_blow_up() {
    // adoption agency는 외부 반복 8회로 제한된다. 수만 개의 열린 <b>와 어긋난 닫기도 끝나야 한다.
    let mut html = String::from("<!doctype html><body>");
    for _ in 0..400 {
        html.push_str("<b><i>");
    }
    html.push_str("x</b></i>y</b></i>");
    let p = parse_html(&html);
    assert_eq!(p.stopped, None);
    assert!(p.document.live_nodes() > 800);
}

#[test]
fn parser_inserted_scripts_are_marked() {
    let p = parse_html("<script id=a></script><body><script id=b></script><svg><script id=c></script></svg>");
    let d = &p.document;
    for id in ["a", "b", "c"] {
        let k = by_id(d, id);
        assert_ne!(d.mark_bits(k) & mark::PARSER_INSERTED, 0, "{id}");
    }
}

#[test]
fn the_parser_stops_after_each_script_end_tag_and_resumes_in_order() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><p id=a>A</p><script id=s1>one</script><p id=b>B</p><script id=s2>two</script><p id=c>C</p>");
    let ParseStep::Script(s1) = p.run() else { panic!("expected a script stop") };
    {
        let d = p.document();
        assert_eq!(d.attr(s1, "id"), Some("s1"));
        // 멈춘 시점: 앞쪽은 만들어졌고 뒤쪽은 아직 파싱 전이다(전체를 먼저 파싱한 뒤 실행하지 않는다)
        assert!(d.element_by_id("a").is_some());
        assert_eq!(d.text_content(s1), "one");
        assert!(d.element_by_id("b").is_none() && d.element_by_id("c").is_none());
    }
    let ParseStep::Script(s2) = p.run() else { panic!("expected the second stop") };
    {
        let d = p.document();
        assert_eq!(d.attr(s2, "id"), Some("s2"));
        assert!(d.element_by_id("b").is_some() && d.element_by_id("c").is_none());
    }
    assert_eq!(p.run(), ParseStep::NeedInput);
    let d = p.finish().document;
    assert_eq!(body_outline(&d), "body(p(\"A\"),script(\"one\"),p(\"B\"),script(\"two\"),p(\"C\"))");
}

#[test]
fn a_script_may_change_the_dom_before_the_parser_continues() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><div id=host><script id=s></script><span>after</span></div>");
    let ParseStep::Script(s) = p.run() else { panic!() };
    {
        // 스크립트가 같은 부모에 요소를 붙이고 자기 속성을 바꾼다
        let mut d = p.document_mut();
        let parent = d.parent(s).unwrap();
        let ns = html5ever::ns!(html);
        let b = d.create_element(ns, html5ever::LocalName::from("b"), vec![]);
        let t = d.create_text("added");
        d.append_child(b, t).unwrap();
        d.append_child(parent, b).unwrap();
        d.set_attribute(s, "data-ran", "1").unwrap();
    }
    assert_eq!(p.run(), ParseStep::NeedInput);
    let d = p.finish().document;
    assert_eq!(body_outline(&d), "body(div(script,b(\"added\"),span(\"after\")))");
    assert_eq!(d.attr(by_id(&d, "s"), "data-ran"), Some("1"));
}

#[test]
fn document_write_is_parsed_at_the_insertion_point() {
    // 타당성: 파서가 스크립트 끝 태그에서 멈추고, 쓴 글자가 남은 입력의 맨 앞에 들어가 그 자리에서 파싱된다
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><p>1</p><script id=s></script><p>3</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write("<p>2</p><b>bold");
    assert_eq!(p.run(), ParseStep::NeedInput);
    let d = p.finish().document;
    // 쓴 글자 뒤에 원래 입력이 이어진다: <b>가 열린 채 <p>3</p>가 이어진다
    assert_eq!(body_outline(&d), "body(p(\"1\"),script,p(\"2\"),b(\"bold\",p(\"3\")))");
}

#[test]
fn document_write_may_emit_a_script_that_runs_before_the_rest_of_the_page() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><script id=outer></script><p id=tail>tail</p>");
    let ParseStep::Script(outer) = p.run() else { panic!() };
    assert_eq!(p.document().attr(outer, "id"), Some("outer"));
    p.write("<script id=inner></script><i id=mid>mid</i>");
    // 쓴 스크립트는 바깥 스크립트가 끝난 뒤, 원래 입력의 나머지보다 먼저 멈춘다
    let ParseStep::Script(inner) = p.run() else { panic!("the written script must stop the parser too") };
    {
        let d = p.document();
        assert_eq!(d.attr(inner, "id"), Some("inner"));
        assert!(d.element_by_id("mid").is_none() && d.element_by_id("tail").is_none());
    }
    p.write("<u id=late>late</u>");
    assert_eq!(p.run(), ParseStep::NeedInput);
    let d = p.finish().document;
    assert_eq!(body_outline(&d), "body(script,script,u(\"late\"),i(\"mid\"),p(\"tail\"))");
}

#[test]
fn document_write_at_the_end_of_the_input_still_works() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<body><p>x</p><script></script>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write("<em>tail</em>");
    assert_eq!(p.run(), ParseStep::NeedInput);
    assert_eq!(body_outline(&p.finish().document), "body(p(\"x\"),script,em(\"tail\"))");
}

#[test]
fn document_write_from_consecutive_scripts_keeps_the_open_element_across_writes() {
    // 첫 스크립트가 여는 태그를, 둘째 스크립트가 내용과 닫는 태그를 쓴다. 열린 요소가 파서 상태로 이어진다.
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<body><script id=s1></script><script id=s2></script><p id=tail>t</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write("<b>");
    let ParseStep::Script(s2) = p.run() else { panic!("the second script follows the written <b>") };
    assert_eq!(p.document().attr(s2, "id"), Some("s2"));
    p.write("x</b>");
    assert_eq!(p.run(), ParseStep::NeedInput);
    let d = p.finish().document;
    assert_eq!(body_outline(&d), "body(script,b(script,\"x\"),p(\"t\"))");
}

#[test]
fn a_stopped_script_that_is_never_resumed_is_finished_without_running() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<body><script>never()</script><p>after</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    let d = p.finish().document;
    assert_eq!(body_outline(&d), "body(script(\"never()\"),p(\"after\"))");
}

#[test]
fn fragment_parsing_uses_the_context_element() {
    let p = parse_html("<!doctype html><body><ul id=u></ul><table id=t></table>");
    let doc = p.document;
    // li는 ul 맥락에서 그대로, td는 tr 맥락에서만 살아남는다
    let (doc, root, stopped) = parse_fragment_into(doc, "ul", &ParseOptions::default(), "<li>a<li>b");
    assert_eq!(stopped, None);
    assert_eq!(outline(&doc, root), "html(li(\"a\"),li(\"b\"))");
    let (doc, root2, _) = parse_fragment_into(doc, "tr", &ParseOptions::default(), "<td>x</td><td>y</td>");
    assert_eq!(outline(&doc, root2), "html(td(\"x\"),td(\"y\"))");
    let (doc, root3, _) = parse_fragment_into(doc, "div", &ParseOptions::default(), "<td>x</td>text");
    assert_eq!(outline(&doc, root3), "html(\"xtext\")", "td outside a table context is dropped");
    // 분리된 조각 루트는 연결되어 있지 않다
    assert!(!doc.is_connected(root));
}

#[test]
fn quirks_mode_follows_the_doctype() {
    use markup5ever::interface::QuirksMode;
    assert_eq!(parse_html("<!doctype html><p>").document.quirks_mode(), QuirksMode::NoQuirks);
    assert_eq!(parse_html("<p>no doctype").document.quirks_mode(), QuirksMode::Quirks);
}
