//! 2단계 적대적 검수에서 나온 결함의 회귀 시험. 항목 번호는 검수 보고서의 번호(1~16)이며 시험 이름 앞에 붙인다.
//! 병적 입력은 크기를 키워 수정 전에는 수십 초가 들고 수정 후에는 한도에서 곧 끝나도록 잡았다(디버그 빌드 기준 문턱).
mod common;
use common::*;
use html5ever::{ns, LocalName};
use std::time::Instant;
use tabripple_read_model::decode::decode_html;
use tabripple_read_model::dom::mark;
use tabripple_read_model::extract::*;
use tabripple_read_model::parse::{parse_html_with, HtmlParser, ParseOptions, ParseStep, StopReason};
use tabripple_read_model::select::{query_selector_all, try_query_selector_all, try_query_selector_all_with, Selector, WorkLimitExceeded};
use tabripple_read_model::{parse_html, Document, DomError};
use url::Url;

fn doc(html: &str) -> Document {
    parse_html(html).document
}

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn text(html: &str) -> String {
    extract_text(&doc(html), 1_000_000).text
}

fn snap(html: &str) -> String {
    extract_snapshot(&doc(html), &url("https://example.test/"), &SnapshotOptions::default()).text
}

fn links(html: &str, base: &str) -> Vec<(String, String)> {
    extract_links(&doc(html), &url(base), &LinkLimits::default()).links.into_iter().map(|l| (l.text, l.href)).collect()
}

fn el(d: &mut Document, name: &str) -> tabripple_read_model::NodeKey {
    d.create_element(ns!(html), LocalName::from(name), vec![])
}

// ------------------------------------------------------------ 1. sweep과 멈춘 파서 ----

#[test]
fn r01_sweep_cannot_free_nodes_a_suspended_parser_still_needs() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><div id=a><p id=b><b id=c>text<script id=s></script>tail</b></p></div><p id=after>after</p>");
    let ParseStep::Script(_) = p.run() else { panic!("expected the script stop") };
    let (a, c) = {
        let d = p.document();
        (by_id(&d, "a"), by_id(&d, "c"))
    };
    // 스크립트가 열린 요소를 품은 subtree를 통째로 떼고, 호출자는 파서와 무관하게 Document::sweep을 부른다
    p.document_mut().remove(a).unwrap();
    let stats = p.document_mut().sweep(&[]);
    assert!(p.document().contains(c), "the open <b> must survive the sweep (freed {})", stats.freed);
    assert!(p.roots().contains(&c), "roots() lists the handles the parser keeps");
    // 파서가 패닉하지 않고 이어 가며, 뗀 subtree에 글자가 계속 붙는다
    assert_eq!(p.run(), ParseStep::NeedInput);
    let parsed = p.finish();
    assert_eq!(parsed.stopped, None);
    assert!(parsed.document.element_by_id("after").is_some());
    // 파서가 끝나면 고정이 풀려 다음 sweep이 떼어 낸 subtree를 회수한다
    let mut d = parsed.document;
    let freed = d.sweep(&[]).freed;
    assert!(freed > 0, "the detached subtree is collectable once the parser is gone");
}

#[test]
fn r01_parser_sweep_helper_keeps_the_parser_roots_and_the_extra_roots() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><div id=a><script></script><i id=open>x</i></div>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    let keep = {
        let mut d = p.document_mut();
        let k = el(&mut d, "section");
        k
    };
    let before = p.document().live_nodes();
    let s = p.sweep(&[keep]);
    assert!(p.document().contains(keep));
    assert_eq!(s.freed, 0, "nothing was garbage ({before} live)");
    assert_eq!(p.run(), ParseStep::NeedInput);
}

#[test]
fn r01_a_parser_whose_document_was_replaced_stops_with_an_error_instead_of_panicking() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><div><b><script></script>tail</b></div><p>more</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    // 파서가 쥔 핸들이 모두 낡게 된다(다른 문서로 바꿔 끼움)
    *p.document_mut() = Document::new();
    let step = p.run();
    assert_eq!(step, ParseStep::Stopped(StopReason::StaleNode));
    let parsed = p.finish();
    assert_eq!(parsed.stopped, Some(StopReason::StaleNode));
}

#[test]
fn r01_discard_refuses_nodes_the_parser_holds() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><b id=open><script></script>x");
    let ParseStep::Script(_) = p.run() else { panic!() };
    let open = by_id(&p.document(), "open");
    let mut d = p.document_mut();
    d.remove(open).unwrap();
    assert!(!d.discard(open), "the open element is still the parser's");
    assert!(d.contains(open));
}

// ------------------------------------------------------------ 2. template 순환 ----

#[test]
fn r02_a_template_cannot_be_inserted_into_its_own_contents() {
    let mut d = Document::new();
    let t = el(&mut d, "template");
    let c = d.template_contents(t).unwrap();
    assert_eq!(d.append_child(c, t), Err(DomError::HierarchyRequest));
    // 중간 요소를 거쳐도 마찬가지다
    let div = el(&mut d, "div");
    d.append_child(c, div).unwrap();
    assert_eq!(d.append_child(div, t), Err(DomError::HierarchyRequest));
    // 중첩 template의 내용에 바깥 template의 조상을 넣는 순환
    let inner = el(&mut d, "template");
    let ic = d.template_contents(inner).unwrap();
    d.append_child(c, inner).unwrap();
    assert_eq!(d.append_child(ic, t), Err(DomError::HierarchyRequest));
    assert_eq!(d.append_child(ic, inner), Err(DomError::HierarchyRequest));
    // 순환이 아닌 삽입은 여전히 된다
    let other = el(&mut d, "p");
    d.append_child(ic, other).unwrap();
    // 복제는 끝나며 템플릿 내용을 따라온다
    let copy = d.clone_node(t, true).unwrap();
    assert!(d.template_contents(copy).is_some());
    assert!(d.descendants(d.template_contents(copy).unwrap()).count() >= 2);
}

#[test]
fn r02_sweep_keeps_a_template_alive_while_a_node_inside_its_contents_is_held() {
    let mut d = Document::new();
    let t = el(&mut d, "template");
    let c = d.template_contents(t).unwrap();
    let x = el(&mut d, "span");
    d.append_child(c, x).unwrap();
    let s = d.sweep(&[x]);
    assert!(d.contains(t) && d.contains(c) && d.contains(x), "freed {}", s.freed);
}

// ------------------------------------------------------------ 3. write·finish의 한도 ----

#[test]
fn r03_document_write_obeys_max_nodes() {
    let opts = ParseOptions { max_nodes: 2_000, ..Default::default() };
    let mut p = HtmlParser::new(&opts);
    p.push("<body><script></script><p>tail</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    let t = Instant::now();
    p.write(&"<i></i>".repeat(300_000));
    assert_eq!(p.run(), ParseStep::Stopped(StopReason::TooManyNodes));
    let nodes = p.document().live_nodes();
    eprintln!("TIMING r03 write 300k nodes: {:.2}s, nodes built {nodes}", t.elapsed().as_secs_f64());
    assert!(nodes < 5_000, "write built {nodes} nodes past the limit");
    assert_eq!(p.finish().stopped, Some(StopReason::TooManyNodes));
}

#[test]
fn r03_document_write_obeys_max_depth() {
    let opts = ParseOptions { max_depth: 100, ..Default::default() };
    let mut p = HtmlParser::new(&opts);
    p.push("<body><script></script>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write(&"<div>".repeat(100_000));
    assert_eq!(p.run(), ParseStep::Stopped(StopReason::TooDeep));
    assert!(p.document().live_nodes() < 5_000, "write built {} nodes past the depth limit", p.document().live_nodes());
}

#[test]
fn r03_finish_after_a_script_stop_still_enforces_the_limits() {
    let opts = ParseOptions { max_nodes: 2_000, ..Default::default() };
    let mut p = HtmlParser::new(&opts);
    p.push("<body><script></script>");
    p.push(&"<i></i>".repeat(300_000));
    let ParseStep::Script(_) = p.run() else { panic!() };
    let t = Instant::now();
    let parsed = p.finish();
    eprintln!("TIMING r03 finish 300k nodes: {:.2}s, nodes built {}", t.elapsed().as_secs_f64(), parsed.document.live_nodes());
    assert_eq!(parsed.stopped, Some(StopReason::TooManyNodes));
    assert!(parsed.document.live_nodes() < 5_000, "finish built {} nodes", parsed.document.live_nodes());
}

// ------------------------------------------------------------ 4. 속성 폭주 ----

#[test]
fn r04_an_attribute_flood_stops_at_the_per_element_cap_instead_of_taking_quadratic_time() {
    let mut s = String::from("<body><div");
    for i in 0..160_000 {
        s.push_str(&format!(" a{i}"));
    }
    s.push_str(">x</div><p>after</p>");
    let t = Instant::now();
    let p = parse_html_with(&s, &ParseOptions::default());
    eprintln!("TIMING r04 160k attributes: {:.2}s", t.elapsed().as_secs_f64());
    assert_eq!(p.stopped, Some(StopReason::TooManyAttributes));
    assert!(t.elapsed().as_secs() < 5, "took {:?}", t.elapsed());
    // 한도 안의 속성은 그대로 받아들인다
    let ok = parse_html_with("<body><div a1 a2 a3 b='1'>x</div>", &ParseOptions::default());
    assert_eq!(ok.stopped, None);
}

#[test]
fn r04_the_attribute_cap_counts_quoted_values_end_tags_and_text_that_only_looks_like_tags() {
    let opts = ParseOptions { max_attributes_per_element: 50, ..Default::default() };
    let flood = |tag: &str| format!("<body><{tag} {}>x", (0..60).map(|i| format!("k{i}='v>{i}'")).collect::<Vec<_>>().join(" "));
    assert_eq!(parse_html_with(&flood("div"), &opts).stopped, Some(StopReason::TooManyAttributes), "quoted values containing > do not end the tag");
    // 스크립트·주석·textarea 안은 태그가 아니다
    let hidden = format!("<body><script>if (a < b) {{ x = '<i {}>'; }}</script><!-- <p {}> --><textarea><b {}></textarea><p>ok</p>", "q ".repeat(80), "q ".repeat(80), "q ".repeat(80));
    let p = parse_html_with(&hidden, &opts);
    assert_eq!(p.stopped, None, "attribute-like text inside raw text and comments is not a tag");
    assert!(p.document.element_by_id("none").is_none());
}

#[test]
fn r04_attribute_bytes_are_budgeted_per_tag() {
    let opts = ParseOptions { max_attribute_bytes: 10_000, ..Default::default() };
    let big = format!("<body><b>{}", format!("<i {}></i>", (0..20).map(|i| format!("data-{i}='{}'", "v".repeat(1_000))).collect::<Vec<_>>().join(" ")));
    let p = parse_html_with(&big, &opts);
    assert_eq!(p.stopped, Some(StopReason::AttributeBytes));
    assert!(p.document.live_nodes() < 100);
    // 한 태그의 한도이므로 작은 태그가 여럿이면 합이 한도를 넘어도 된다
    let many = format!("<body>{}", (0..100).map(|i| format!("<i data-x='{}' id=i{i}></i>", "v".repeat(1_000))).collect::<String>());
    assert_eq!(parse_html_with(&many, &opts).stopped, None);
    let small = parse_html_with("<body><i data-x='abc'></i>", &opts);
    assert_eq!(small.stopped, None);
}

#[test]
fn r04_merging_attributes_of_repeated_html_tags_is_linear() {
    // <html>가 본문에서 거듭 나오면 속성을 합친다. 합친 속성이 수만 개가 되어도 제곱 시간이 들지 않아야 한다.
    let opts = ParseOptions { max_attributes_per_element: 200_000, ..Default::default() };
    let mut s = String::from("<!doctype html><html a=1><body>");
    for t in 0..200 {
        s.push_str("<html");
        for i in 0..400 {
            s.push_str(&format!(" t{t}_{i}"));
        }
        s.push('>');
    }
    let t = Instant::now();
    let p = parse_html_with(&s, &opts);
    eprintln!("TIMING r04 merge 80k attributes over 200 tags: {:.2}s", t.elapsed().as_secs_f64());
    assert_eq!(p.stopped, None);
    assert_eq!(p.document.element(p.document.document_element().unwrap()).unwrap().attrs.len(), 1 + 200 * 400);
    assert!(t.elapsed().as_secs() < 10, "took {:?}", t.elapsed());
}

// ------------------------------------------------------------ 5. 선택자 작업 예산 ----

#[test]
fn r05_has_with_a_sibling_combinator_returns_an_error_instead_of_taking_quadratic_time() {
    let html = format!("<body>{}", "<i></i>".repeat(50_000));
    let d = doc(&html);
    let sel = Selector::parse("i:has(~ .x)").unwrap();
    let t = Instant::now();
    let r = try_query_selector_all(&d, d.root(), &sel);
    eprintln!("TIMING r05 :has(~ .x) over 50k siblings: {:.2}s", t.elapsed().as_secs_f64());
    assert_eq!(r, Err(WorkLimitExceeded));
    assert!(t.elapsed().as_secs() < 5, "took {:?}", t.elapsed());
    // 이전 시그니처는 조용히 빈 결과로 끝난다(같은 시간 안에)
    let t = Instant::now();
    assert!(query_selector_all(&d, d.root(), &sel).is_empty());
    assert!(t.elapsed().as_secs() < 5);
}

#[test]
fn r05_ordinary_and_moderate_queries_stay_within_the_default_budget() {
    let d = doc(&format!("<body>{}<b class=x></b>", "<i></i>".repeat(50_000)));
    let all = Selector::parse("i").unwrap();
    assert_eq!(try_query_selector_all(&d, d.root(), &all).unwrap().len(), 50_000);
    // 형제가 적으면 :has(~ ...)도 정상이다
    let small = doc("<body><i></i><i></i><b class=x></b>");
    let has = Selector::parse("i:has(~ .x)").unwrap();
    assert_eq!(try_query_selector_all(&small, small.root(), &has).unwrap().len(), 2);
    // 한도를 직접 정하면 아주 작은 한도는 모자란다
    assert_eq!(try_query_selector_all_with(&small, small.root(), &has, 2), Err(WorkLimitExceeded));
}

// ------------------------------------------------------------ 6. 이름 계산의 작업량 ----

#[test]
fn r06_huge_labels_are_read_only_as_far_as_the_name_needs_and_once_per_id() {
    let mut s = String::from("<body><div id=big aria-label=\"");
    s.push_str(&"word ".repeat(3_200_000));
    s.push_str("\"></div>");
    for _ in 0..1_500 {
        s.push_str("<button aria-labelledby=big></button>");
    }
    let d = parse_html_with(&s, &ParseOptions { max_depth: 10_000, ..Default::default() }).document;
    let t = Instant::now();
    let sn = extract_snapshot(&d, &url("https://e.test/"), &SnapshotOptions::default());
    eprintln!("TIMING r06 1500 refs to a 16 MB aria-label: {:.2}s", t.elapsed().as_secs_f64());
    assert!(t.elapsed().as_secs() < 5, "took {:?}", t.elapsed());
    let line = sn.text.lines().find(|l| l.starts_with("- button")).expect("a button line");
    assert!(line.starts_with("- button \"word word word"), "{line}");
    assert!(line.contains("…\""), "the name is cut at the cap: {}", &line[line.len().saturating_sub(20)..]);
}

#[test]
fn r06_many_huge_label_contents_share_a_bounded_extraction_budget() {
    // 글자가 없는 요소 수십만 개를 담은 label 하나를 id가 같은 컨트롤 수천 개가 가리켜도(이름이 비어 한도에 닿지 않는다) 추출이 끝난다
    let mut s = String::from("<body><label for=c>");
    s.push_str(&"<span></span>".repeat(100_000));
    s.push_str("</label>");
    for _ in 0..3_000 {
        s.push_str("<input id=c>");
    }
    let d = parse_html_with(&s, &ParseOptions { max_depth: 10_000, ..Default::default() }).document;
    let t = Instant::now();
    let sn = extract_snapshot(&d, &url("https://e.test/"), &SnapshotOptions::default());
    eprintln!("TIMING r06 3000 controls sharing a 100k-element label: {:.2}s", t.elapsed().as_secs_f64());
    assert!(t.elapsed().as_secs() < 5, "took {:?}", t.elapsed());
    assert_eq!(sn.text.matches("- textbox").count(), 3_000, "every control still gets its line");
}

// ------------------------------------------------------------ 7. document.write 순서와 즉시 처리 ----

#[test]
fn r07_consecutive_writes_come_in_call_order_and_are_parsed_synchronously() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><script id=s></script><p id=tail>t</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write("<b id=w1>1</b>");
    // 호출자가 `run`을 부르기 전에 이미 문서에 보인다
    assert!(p.document().element_by_id("w1").is_some(), "written content is observable right after write()");
    assert!(p.document().element_by_id("tail").is_none(), "the rest of the page is still unparsed");
    p.write("<i id=w2>2</i>");
    p.write("<u id=w3>3</u>");
    assert_eq!(p.run(), ParseStep::NeedInput);
    let d = p.finish().document;
    assert_eq!(body_outline(&d), "body(script,b(\"1\"),i(\"2\"),u(\"3\"),p(\"t\"))");
}

#[test]
fn r07_a_written_script_is_reported_after_the_writing_script_and_later_writes_follow_the_written_text() {
    let mut p = HtmlParser::new(&ParseOptions::default());
    p.push("<!doctype html><body><script id=outer></script><p id=tail>t</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write("<script id=inner></script><u id=w1>x</u>");
    assert!(p.document().element_by_id("inner").is_some(), "the tokenizer ran up to the nested script");
    assert!(p.document().element_by_id("w1").is_none(), "and stopped there");
    // 같은 바깥 스크립트가 이어서 쓴 글자는 앞서 쓴 글자 뒤, 원래 입력 앞이다
    p.write("<em id=w2>y</em>");
    let ParseStep::Script(inner) = p.run() else { panic!("the nested script is reported by the next run") };
    assert_eq!(p.document().attr(inner, "id"), Some("inner"));
    // 안쪽 스크립트가 쓴 글자는 그 스크립트 바로 뒤, 앞서 쓴 글자 앞이다
    p.write("<s id=z>z</s>");
    assert_eq!(p.run(), ParseStep::NeedInput);
    let d = p.finish().document;
    assert_eq!(body_outline(&d), "body(script,script,s(\"z\"),u(\"x\"),em(\"y\"),p(\"t\"))");
}

// ------------------------------------------------------------ 8. template 중첩과 max_depth ----

#[test]
fn r08_nested_templates_count_toward_max_depth() {
    let html = format!("<body>{}", "<template>".repeat(60_000));
    let t = Instant::now();
    let p = parse_html(&html);
    eprintln!("TIMING r08 60k nested templates: {:.2}s, nodes {}", t.elapsed().as_secs_f64(), p.document.live_nodes());
    assert_eq!(p.stopped, Some(StopReason::TooDeep));
    assert!(p.document.live_nodes() < 10_000);
    // 한도 안의 중첩은 받아들이고, 한도를 낮추면 같은 입력이 걸린다
    let shallow = format!("<body>{}x{}", "<template>".repeat(40), "</template>".repeat(40));
    assert_eq!(parse_html(&shallow).stopped, None);
    let p = parse_html_with(&shallow, &ParseOptions { max_depth: 20, ..Default::default() });
    assert_eq!(p.stopped, Some(StopReason::TooDeep));
}

// ------------------------------------------------------------ 9. 복제와 already started ----

#[test]
fn r09_clone_preserves_the_already_started_flag_but_not_the_parser_marks() {
    let mut d = doc("<body><div id=host><script id=s>1</script></div>");
    let s = by_id(&d, "s");
    assert_ne!(d.mark_bits(s) & mark::PARSER_INSERTED, 0);
    d.set_mark(s, mark::SCRIPT_STARTED);
    let copy = d.clone_node(s, false).unwrap();
    assert_ne!(d.mark_bits(copy) & mark::SCRIPT_STARTED, 0, "a cloned script must not run again");
    assert_eq!(d.mark_bits(copy) & mark::PARSER_INSERTED, 0);
    // 깊은 복제에서도 자손 스크립트에 따라온다
    let host = by_id(&d, "host");
    let deep = d.clone_node(host, true).unwrap();
    let inner = d.first_child(deep).unwrap();
    assert_ne!(d.mark_bits(inner) & mark::SCRIPT_STARTED, 0);
    // 실행된 적 없는 스크립트의 복제본은 표지가 없다
    let fresh = doc("<script id=f></script>");
    let mut fresh = fresh;
    let f = by_id(&fresh, "f");
    let c = fresh.clone_node(f, false).unwrap();
    assert_eq!(fresh.mark_bits(c) & mark::SCRIPT_STARTED, 0);
}

// ------------------------------------------------------------ 10. 인코딩 미리 읽기 ----

const KR: [u8; 4] = [0xC7, 0xD1, 0xB1, 0xDB]; // "한글" (EUC-KR)

fn page(head: &str) -> Vec<u8> {
    let mut v = head.as_bytes().to_vec();
    v.extend_from_slice(&KR);
    v
}

#[test]
fn r10_charset_inside_comments_is_ignored() {
    let d = decode_html(&page("<!-- <meta charset=shift_jis> --><meta charset=euc-kr>"), None);
    assert_eq!((d.encoding, d.source), ("EUC-KR", "meta"));
    // 주석만 있으면 meta가 없는 것이다
    let d = decode_html(&page("<!-- <meta charset=euc-kr> -->"), None);
    assert_ne!(d.source, "meta");
    // `<!-->`는 곧바로 닫히는 주석이다
    let d = decode_html(&page("<!--><meta charset=euc-kr>"), None);
    assert_eq!((d.encoding, d.source), ("EUC-KR", "meta"));
}

#[test]
fn r10_charset_in_unrelated_tags_and_attribute_values_is_ignored() {
    let d = decode_html(&page("<div data-x=\"charset=big5\" title='<meta charset=big5>'></div><a title=\"<meta charset=shift_jis>\">"), None);
    assert_ne!(d.source, "meta", "{:?}", d.encoding);
    // content 속성에만 charset이 있고 http-equiv가 없으면 쓰지 않는다
    let d = decode_html(&page("<meta content=\"text/html; charset=big5\">"), None);
    assert_ne!(d.source, "meta");
    // http-equiv가 content-type이 아니면 쓰지 않는다
    let d = decode_html(&page("<meta http-equiv=refresh content=\"0; charset=big5\">"), None);
    assert_ne!(d.source, "meta");
    let d = decode_html(&page("<meta http-equiv=content-type content=\"text/html; charset=euc-kr\">"), None);
    assert_eq!((d.encoding, d.source), ("EUC-KR", "meta"));
}

#[test]
fn r10_unknown_labels_are_skipped_and_the_scan_continues() {
    let d = decode_html(&page("<meta charset=klingon><meta charset=euc-kr>"), None);
    assert_eq!((d.encoding, d.source), ("EUC-KR", "meta"));
    let d = decode_html(&page("<meta http-equiv=content-type content=\"text/html; charset=klingon\"><meta charset=euc-kr>"), None);
    assert_eq!((d.encoding, d.source), ("EUC-KR", "meta"));
    // 같은 meta 안에서 처음 나온 속성이 이긴다
    let d = decode_html(&page("<meta charset=euc-kr charset=big5>"), None);
    assert_eq!(d.encoding, "EUC-KR");
    // 따옴표로 감싼 값 안의 공백과 `>`를 태그 끝으로 오해하지 않는다
    let d = decode_html(&page("<meta name='a>b' content='x' charset = \"euc-kr\">"), None);
    assert_eq!(d.encoding, "EUC-KR");
}

// ------------------------------------------------------------ 11. 닫힌 details ----

#[test]
fn r11_a_closed_details_shows_only_its_first_summary() {
    let t = text("<details><p>before</p><summary>Sum</summary>body <a href=/x>link</a><summary>second</summary></details><p>next</p>");
    assert_eq!(t, "Sum\n\nnext");
    let l = links("<details><summary>S</summary><a href=/x>hidden link</a></details><a href=/y>shown</a>", "https://example.test/");
    assert_eq!(l, [("shown".to_string(), "https://example.test/y".to_string())]);
    let s = snap("<details><summary>Sum</summary><p>secret</p><button>b</button></details>");
    assert!(s.contains("Sum") && !s.contains("secret") && !s.contains("button"), "{s}");
    assert!(s.contains("[collapsed]"), "{s}");
    // 열려 있으면 모두 보인다
    assert_eq!(text("<details open><summary>Sum</summary>body</details>"), "Sum\nbody");
    let s = snap("<details open><summary>Sum</summary><p>shown</p></details>");
    assert!(s.contains("shown") && s.contains("[expanded]"), "{s}");
    // summary가 없는 닫힌 details는 기본 요약만 보이고 내용은 숨는다
    assert_eq!(text("<details>only body</details><p>x</p>"), "x");
}

// ------------------------------------------------------------ 12. 인라인 !important ----

#[test]
fn r12_inline_important_beats_later_normal_declarations() {
    assert_eq!(text("<p style='display:none !important; display:block'>H</p><p>v</p>"), "v");
    assert_eq!(text("<p style='display:block !important; display:none'>S</p><p>v</p>"), "S\n\nv");
    assert_eq!(text("<p style='visibility:hidden !important; visibility:visible'>H</p><p>v</p>"), "v");
    assert_eq!(text("<p style='visibility:visible !important; visibility:hidden'>S</p><p>v</p>"), "S\n\nv");
    // 같은 중요도에서는 마지막이 이긴다
    assert_eq!(text("<p style='display:none !important; display:block !important'>S</p>"), "S");
    assert_eq!(text("<p style='display:block; display:none'>H</p><p>v</p>"), "v");
    // 작성자 스타일은 UA의 [hidden]보다 앞선다
    assert_eq!(text("<div hidden style='display:block !important'>S</div>"), "S");
    // white-space도 같은 순서를 따른다
    assert_eq!(text("<div style='white-space:pre !important; white-space:normal'>a   b</div>"), "a   b");
}

#[test]
fn r12_an_invalid_important_display_does_not_lock_out_a_later_valid_declaration() {
    assert_eq!(text("<p style='display:bogus !important; display:none'>H</p><p>v</p>"), "v");
    assert_eq!(text("<p style='display:none; display:bogus !important'>H</p><p>v</p>"), "v");
    assert_eq!(text("<p style='display:none !important; display:bogus !important'>H</p><p>v</p>"), "v");
    // 올바른 값은 그대로 따른다(여러 키워드 값 포함)
    assert_eq!(text("<p style='display:bogus !important; display:block flex'>S</p>"), "S");
    assert_eq!(text("<p style='display:block; display:none flex'>S</p>"), "S");
}

// ------------------------------------------------------------ 2차 검수: 입력 훑기를 없애고 토크나이저가 한도를 지킨다 ----

fn attrs(n: usize) -> String {
    (0..n).map(|i| format!("k{i}")).collect::<Vec<_>>().join(" ")
}

fn cap50() -> ParseOptions {
    ParseOptions { max_attributes_per_element: 50, ..Default::default() }
}

#[test]
fn p2_01_a_comment_closed_by_bang_dash_dash_gt_does_not_hide_a_flood() {
    let html = format!("<body><!-- x --!><i {}>y", attrs(80));
    assert_eq!(parse_html_with(&html, &cap50()).stopped, Some(StopReason::TooManyAttributes));
}

#[test]
fn p2_02_an_svg_title_is_not_raw_text_so_a_flood_inside_it_is_caught() {
    let html = format!("<body><svg><title><i {}></i></title></svg>", attrs(80));
    assert_eq!(parse_html_with(&html, &cap50()).stopped, Some(StopReason::TooManyAttributes));
    // 같은 글자가 HTML title 안이면 글자일 뿐이다
    let html = format!("<head><title><i {}></i></title></head><body>ok", attrs(80));
    assert_eq!(parse_html_with(&html, &cap50()).stopped, None);
}

#[test]
fn p2_03_a_flood_split_over_three_writes_is_caught() {
    let mut p = HtmlParser::new(&cap50());
    p.push("<body><script></script><p>tail</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write(&format!("<i {}", attrs(30)));
    p.write(&format!(" {}", (30..60).map(|i| format!("k{i}")).collect::<Vec<_>>().join(" ")));
    p.write(&format!(" {} >", (60..90).map(|i| format!("k{i}")).collect::<Vec<_>>().join(" ")));
    assert_eq!(p.run(), ParseStep::Stopped(StopReason::TooManyAttributes));
}

#[test]
fn p2_04_tag_like_text_in_a_written_textarea_is_not_a_flood() {
    let mut p = HtmlParser::new(&cap50());
    p.push("<body><script></script><p>tail</p>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write(&format!("<textarea><b {}", attrs(80)));
    p.write(&format!("></textarea><p id=ok>after</p>"));
    let ParseStep::NeedInput = p.run() else { panic!("a textarea body is text") };
    assert!(p.finish().stopped.is_none());
}

#[test]
fn p2_05_cdata_double_escaped_script_and_a_textarea_fragment_are_text() {
    let o = cap50();
    let flood = attrs(80);
    let cdata = format!("<body><svg><![CDATA[<i {flood}>]]></svg><p>ok</p>");
    assert_eq!(parse_html_with(&cdata, &o).stopped, None);
    let script = format!("<body><script><!--<script></script><i {flood}></script>--></script><p>ok</p>");
    let p = parse_html_with(&script, &o);
    assert_eq!(p.stopped, None);
    assert!(p.document.live_nodes() > 0);
    let (_doc, _root, stopped) = tabripple_read_model::parse::parse_fragment_into(Document::new(), "textarea", &o, &format!("<b {flood}></b>"));
    assert_eq!(stopped, None);
    // 문맥이 div면 같은 글자가 태그이므로 걸린다
    let (_d, _r, stopped) = tabripple_read_model::parse::parse_fragment_into(Document::new(), "div", &o, &format!("<b {flood}></b>"));
    assert_eq!(stopped, Some(StopReason::TooManyAttributes));
}

#[test]
fn p2_06_the_flood_stays_fast_and_a_duplicate_name_flood_is_linear_too() {
    let mut s = String::from("<body><div");
    for i in 0..160_000 {
        s.push_str(&format!(" a{i}"));
    }
    s.push_str(">x</div>");
    let t = Instant::now();
    let p = parse_html_with(&s, &ParseOptions::default());
    let el = t.elapsed();
    eprintln!("TIMING p2 160k distinct attributes: {:.3}s", el.as_secs_f64());
    assert_eq!(p.stopped, Some(StopReason::TooManyAttributes));
    assert!(el.as_millis() < 1_000, "took {el:?}");
    // 한도를 160,000 너머로 올려도 중복 검사는 선형이다(옛 html5ever는 여기서 25초가 걸렸다)
    let t = Instant::now();
    let p = parse_html_with(&s, &ParseOptions { max_attributes_per_element: 200_000, ..Default::default() });
    let el = t.elapsed();
    eprintln!("TIMING p2 160k distinct attributes, cap raised (all kept): {:.3}s", el.as_secs_f64());
    assert_eq!(p.stopped, None);
    assert!(el.as_millis() < 1_000, "took {el:?}");
    // 같은 이름을 되풀이해도 한 이름으로 센다
    let dup = format!("<body><div {}>x</div>", "a ".repeat(300_000));
    let t = Instant::now();
    let p = parse_html_with(&dup, &ParseOptions::default());
    eprintln!("TIMING p2 300k duplicate attributes: {:.3}s", t.elapsed().as_secs_f64());
    assert_eq!(p.stopped, None);
    assert!(t.elapsed().as_millis() < 1_000);
}

// ------------------------------------------------------------ 13·14. base와 링크 ----

#[test]
fn r13_fragment_only_hrefs_resolve_against_the_base_before_being_dropped() {
    let l = links("<head><base href='https://other.test/dir/'></head><a href='#x'>f</a><a href='https://example.test/page#x'>same</a>", "https://example.test/page");
    assert_eq!(l, [("f".to_string(), "https://other.test/dir/#x".to_string())]);
    // base가 없으면 같은 문서의 조각이므로 뺀다
    assert!(links("<a href='#x'>f</a><a href='#'>g</a>", "https://example.test/page").is_empty());
    // 문서 주소와 같은 base여도 뺀다
    assert!(links("<head><base href='https://example.test/page'></head><a href='#x'>f</a>", "https://example.test/page").is_empty());
}

#[test]
fn r14_a_non_http_base_does_not_fabricate_http_links() {
    for base in ["data:text/html,hi", "mailto:a@b.test", "javascript:alert(1)"] {
        let html = format!("<head><base href='{base}'></head><a href='x'>rel</a><a href='/abs'>root</a><a href='https://ok.test/p'>abs</a>");
        let l = links(&html, "https://example.test/dir/page");
        assert_eq!(l, [("abs".to_string(), "https://ok.test/p".to_string())], "base {base}");
    }
    let d = doc("<head><base href='data:text/html,hi'></head>");
    assert_eq!(base_url(&d, &url("https://example.test/")).scheme(), "data");
    // 스냅샷의 링크 목적지도 같은 규칙이다
    let s = snap("<head><base href='data:text/html,hi'></head><a href='x'>rel</a>");
    assert!(s.contains("link \"rel\"") && !s.contains("->"), "{s}");
}

// ------------------------------------------------------------ 15. 숨은 뿌리를 가리킨 이름 ----

#[test]
fn r15_a_referenced_hidden_root_contributes_its_visible_descendants() {
    let name = |html: &str| {
        let s = snap(html);
        let line = s.lines().find(|l| l.starts_with("- button")).unwrap_or_else(|| panic!("{s}")).to_string();
        line
    };
    // visibility:hidden 뿌리: 자손이 상속으로만 숨어 있으므로 이름에 든다. 스스로 숨긴 자손은 빠진다.
    let l = name("<div id=l style='visibility:hidden'><span>Hello</span> <span style='visibility:hidden'>no</span> <span hidden>no2</span><span>World</span></div><button aria-labelledby=l></button>");
    assert_eq!(l, "- button \"Hello World\"");
    // hidden 속성과 display:none 뿌리
    let l = name("<div id=l hidden><b>Hi</b> <i hidden>x</i> there</div><button aria-labelledby=l></button>");
    assert_eq!(l, "- button \"Hi there\"");
    let l = name("<div id=l style='display:none'><b>Hi</b><em aria-hidden=true>x</em></div><button aria-labelledby=l></button>");
    assert_eq!(l, "- button \"Hi\"");
    // 가리키지 않은 숨은 요소는 여전히 이름에 들지 않는다
    let l = name("<button>Shown<span style='visibility:hidden'>Gone</span></button>");
    assert_eq!(l, "- button \"Shown\"");
}

// ------------------------------------------------------------ 16. select 기본값 ----

#[test]
fn r16_a_single_select_defaults_to_the_first_non_disabled_option() {
    let v = |html: &str| {
        let s = snap(html);
        let line = s.lines().find(|l| l.contains("combobox") || l.contains("listbox")).unwrap_or_else(|| panic!("{s}")).to_string();
        line.split_once(": ").map(|(_, v)| v.to_string()).unwrap_or_default()
    };
    assert_eq!(v("<select><option disabled>A</option><option>B</option><option>C</option></select>"), "\"B\"");
    assert_eq!(v("<select><optgroup disabled><option>A</option></optgroup><option>B</option></select>"), "\"B\"");
    // selected가 있으면 비활성이어도 그것이다. 둘 이상이면 마지막이다.
    assert_eq!(v("<select><option>A</option><option selected disabled>B</option></select>"), "\"B\"");
    assert_eq!(v("<select><option selected>A</option><option selected>B</option><option>C</option></select>"), "\"B\"");
    // 모두 비활성이면 기본값이 없다
    assert_eq!(v("<select><option disabled>A</option></select>"), "");
    // 여러 줄 목록과 multiple에는 기본 선택이 없다
    assert_eq!(v("<select size=3><option>A</option><option>B</option></select>"), "");
    assert_eq!(v("<select multiple><option>A</option></select>"), "");
    // 이름 계산 안에서도 같다
    let s = snap("<a href=/x>Pick <select><option disabled>A</option><option>B</option></select></a>");
    assert!(s.contains("link \"Pick B\""), "{s}");
}

// ------------------------------------------------------------ 속성 바이트: 진행 중인 속성 ----

const CAP: usize = 10_000;

fn cap_opts() -> ParseOptions {
    ParseOptions { max_attribute_bytes: CAP, ..Default::default() }
}

/// 입력을 여러 번 `push`·`run`으로 나눠 먹이며 멈출 때까지 센다. 멈추지 않으면 None.
fn feed_until_stopped(p: &mut HtmlParser, piece: &str, pushes: usize) -> Option<StopReason> {
    for _ in 0..pushes {
        p.push(piece);
        if let ParseStep::Stopped(r) = p.run() {
            return Some(r);
        }
    }
    None
}

#[test]
fn ab_unterminated_huge_value_stops_across_many_pushes() {
    let mut p = HtmlParser::new(&cap_opts());
    p.push("<body><i a='");
    assert_eq!(p.run(), ParseStep::NeedInput);
    let piece = "v".repeat(64 * 1024);
    // 한도 10 KB 뒤에는 한 번(64 KB)만 더 먹고 멈춘다
    assert_eq!(feed_until_stopped(&mut p, &piece, 100), Some(StopReason::AttributeBytes));
    assert_eq!(p.finish().stopped, Some(StopReason::AttributeBytes));
}

#[test]
fn ab_unterminated_huge_value_stops_under_write() {
    let mut p = HtmlParser::new(&cap_opts());
    p.push("<body><script></script>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write("<i a='");
    let piece = "v".repeat(64 * 1024);
    for _ in 0..20 {
        p.write(&piece);
    }
    assert_eq!(p.run(), ParseStep::Stopped(StopReason::AttributeBytes));
}

#[test]
fn ab_unterminated_huge_value_stops_in_a_fragment() {
    let (_d, _r, stopped) = tabripple_read_model::parse::parse_fragment_into(Document::new(), "div", &cap_opts(), &format!("<i a='{}", "v".repeat(5_000_000)));
    assert_eq!(stopped, Some(StopReason::AttributeBytes));
}

#[test]
fn ab_unquoted_and_char_ref_values_are_counted() {
    let mut p = HtmlParser::new(&cap_opts());
    p.push("<body><i a=");
    assert_eq!(feed_until_stopped(&mut p, &"&amp;".repeat(20_000), 20), Some(StopReason::AttributeBytes));
    let mut p = HtmlParser::new(&cap_opts());
    p.push("<body><i a=");
    assert_eq!(feed_until_stopped(&mut p, &"x".repeat(50_000), 20), Some(StopReason::AttributeBytes));
}

#[test]
fn ab_duplicate_attribute_with_a_huge_value_is_counted() {
    let html = format!("<body><i a=1 a='{}'></i>", "v".repeat(1_000_000));
    assert_eq!(parse_html_with(&html, &cap_opts()).stopped, Some(StopReason::AttributeBytes));
    let (_d, _r, stopped) = tabripple_read_model::parse::parse_fragment_into(Document::new(), "div", &cap_opts(), &html);
    assert_eq!(stopped, Some(StopReason::AttributeBytes));
    let mut p = HtmlParser::new(&cap_opts());
    p.push("<body><i a=1 a='");
    assert_eq!(feed_until_stopped(&mut p, &"v".repeat(64 * 1024), 100), Some(StopReason::AttributeBytes));
}

#[test]
fn ab_huge_unterminated_attribute_name_stops() {
    let mut p = HtmlParser::new(&cap_opts());
    p.push("<body><i ");
    assert_eq!(feed_until_stopped(&mut p, &"n".repeat(64 * 1024), 100), Some(StopReason::AttributeBytes));
    let mut p = HtmlParser::new(&cap_opts());
    p.push("<body><script></script>");
    let ParseStep::Script(_) = p.run() else { panic!() };
    p.write("<i ");
    for _ in 0..20 {
        p.write(&"n".repeat(64 * 1024));
    }
    assert_eq!(p.run(), ParseStep::Stopped(StopReason::AttributeBytes));
    let (_d, _r, stopped) = tabripple_read_model::parse::parse_fragment_into(Document::new(), "div", &cap_opts(), &format!("<i {}", "n".repeat(5_000_000)));
    assert_eq!(stopped, Some(StopReason::AttributeBytes));
}

#[test]
fn ab_the_tokenizer_buffer_stays_near_the_cap() {
    use html5ever::tendril::StrTendril;
    use html5ever::tokenizer::{BufferQueue, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts};
    struct Null;
    impl TokenSink for Null {
        type Handle = ();
        fn process_token(&self, _: Token, _: u64) -> TokenSinkResult<()> {
            TokenSinkResult::Continue
        }
    }
    for head in ["<i a='", "<i a=1 a='", "<i ", "<i a="] {
        let tok = Tokenizer::new(Null, TokenizerOpts { max_attr_bytes_per_tag: CAP, ..Default::default() });
        let q = BufferQueue::default();
        q.push_back(StrTendril::from_slice(head));
        let _ = tok.feed(&q);
        for _ in 0..200 {
            q.push_back(StrTendril::from_slice(&"v".repeat(64 * 1024)));
            let _ = tok.feed(&q);
            assert!(tok.attr_bytes_held() <= CAP, "held {} bytes after {head:?}", tok.attr_bytes_held());
        }
        assert_eq!(tok.attr_limit(), Some(html5ever::tokenizer::AttrLimit::Bytes), "{head:?}");
    }
}

#[test]
fn ab_ordinary_tags_within_the_cap_still_parse() {
    let p = parse_html_with(&format!("<body><i a='{}' b=2 a=3>ok</i>", "v".repeat(4_000)), &cap_opts());
    assert_eq!(p.stopped, None);
}

// ------------------------------------------------------------ display 검증: CSS 주석 ----

#[test]
fn css_comments_do_not_invalidate_display() {
    let vis = |style: &str| text(&format!("<body><div style=\"{style}\">SHOWN</div>")) == "SHOWN";
    for s in [
        "display:none;display:grid/**/",
        "display:none;display:/**/grid",
        "display:none;display:inline/**/flex",
        "display:none;display:/* a;b:c */grid",
        "display:none;display:GRID /* x */ !important",
        "display:none;display:contents",
        "display:none;display:flow-root",
        "display:none;display:-webkit-box",
        "display:none;display:grid",
        "display:none;display:inline flex",
        "display:none;display:  inline \t flex  ",
    ] {
        assert!(vis(s), "{s} should be visible");
    }
    for s in ["display:none/**/", "display:/**/none", "display:no/**/ne;display:none", "/* display:block */display:none", "display:grid;display:/**/NONE/**/"] {
        assert!(!vis(s), "{s} should be hidden");
    }
    // 주석 안의 선언은 없는 것이고, 문자열 안의 `/*`는 주석이 아니다
    assert!(vis("display:none/* ;display:grid */;display:grid"));
    assert!(vis("display:grid;/* display:none */"));
    assert!(vis("display:none;content:'/*';display:grid"));
    // 닫히지 않은 주석은 끝까지 이어진다
    assert!(vis("display:none;display:grid/* never closed"));
    assert!(!vis("display:grid;display:none/* never closed ;display:grid"));
}
