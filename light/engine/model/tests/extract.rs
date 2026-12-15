//! 추출기 시험(문서 모델만 쓰는 독립 입력). 계약은 설계 문서 2.3, 근거는 각 모듈 머리말.
//! 입력은 이 저장소의 fixture 파일과 코드 안의 작은 HTML이며 기존 엔진·헬퍼를 거치지 않는다.
mod common;
use std::time::Instant;
use tabripple_read_model::extract::*;
use tabripple_read_model::parse::{parse_html_with, ParseOptions};
use tabripple_read_model::{parse_html, Document};
use url::Url;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}.html", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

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

// ---------------------------------------------------------------- 본문 ----

#[test]
fn korean_page_text_matches_the_expected_reading() {
    let d = doc(&fixture("korean"));
    assert_eq!(document_title(&d), "탭리플 라이트 — 한글 시험 페이지");
    let t = extract_text(&d, 1_000_000);
    let expected = "홈 뉴스소개\n\n오늘의 주요 소식\n\n첫 문단입니다. 한글 조각이 붙어 있어도 단어가 갈라지지 않습니다. 둘째 줄은 소스에서 줄바꿈만 있었습니다.\n\n\
        블록 하나\n블록 둘\n\n이모지 😀와 결합 문자 é(e+◌́)와 전각　공백도 한 글자씩 셉니다.\n\n항목 하나\n항목 둘로 가는 링크\n\n이름 값\n가 1\n\n\
        되살린 글자\n\n스크린 리더에는 숨겨졌지만 화면에는 보이는 글자\n\n줄 하나\n  들여쓴 줄 둘\n\n© 2026 탭리플";
    assert_eq!(t.text, expected);
    // total_chars는 Unicode scalar 수(바이트도 UTF-16 단위도 아니다)
    assert_eq!(t.total_chars, expected.chars().count());
    assert!(expected.len() > expected.chars().count() * 2, "the fixture really is multi-byte");
}

#[test]
fn script_style_template_noscript_and_hidden_content_are_not_text() {
    let t = text(
        "<head><title>T</title><style>.x{}</style><script>var a='JS'</script></head><body>\
         <p>visible</p><script>JS2</script><style>CSS</style><template><p>TPL</p></template><noscript>NOSCRIPT</noscript>\
         <p hidden>HIDDEN</p><p style='display:none'>NONE</p><p style='DISPLAY : NONE !important'>NONE2</p>\
         <input type=hidden value=HID><iframe>FRAME</iframe><datalist><option>DL</option></datalist><dialog>CLOSED</dialog>\
         <dialog open>OPEN</dialog><div hidden style='display:block'>OVERRIDE</div><svg><title>SVGT</title><text>svgtext</text></svg></body>",
    );
    assert_eq!(t, "visible\n\nOPEN\nOVERRIDE\nsvgtext");
}

#[test]
fn whitespace_and_boundaries() {
    let cases: &[(&str, &str)] = &[
        ("<p>a</p><p>b</p>", "a\n\nb"),
        ("<div>a</div><div>b</div>", "a\nb"),
        ("<div>a<div>b</div>c</div>", "a\nb\nc"),
        ("a<br>b", "a\nb"),
        ("a<br><br>b", "a\n\nb"),
        ("<span>a</span> <span>b</span>", "a b"),
        ("<b>a</b><i>b</i>", "ab"),
        ("a<b> </b>b", "a b"),
        ("a \n\t b", "a b"),
        ("  \n <p> x </p> \n ", "x"),
        ("a&nbsp;&nbsp;b", "a b"),
        ("<table><tr><td>a<td>b<tr><td>c</table>", "a b\nc"),
        ("x<button>go</button>y", "x go y"),
        ("x<select><option>1<option>2</select>y", "x\n1\n2\ny"),
        ("<ul><li>a<li>b</ul>t", "a\nb\n\nt"),
        ("<pre>a\n  b\n</pre>after", "a\n  b\n\nafter"),
        ("<p style='white-space:pre'>a  b</p>", "a  b"),
        ("<textarea>one\n two</textarea>", "one\n two"),
        ("<h1>t</h1><p>p<br></p><p>q</p>", "t\n\np\n\nq"),
        ("<span>한</span><span>글</span> <span>자</span>", "한글 자"),
        ("<div>안녕</div><div>하세요</div>", "안녕\n하세요"),
        ("<p>\u{a0}</p><p>x</p>", "x"),
        ("<p>a\r\nb</p>", "a b"),
        ("", ""),
        ("   \n\n  ", ""),
    ];
    for (html, want) in cases {
        assert_eq!(text(html), *want, "{html:?}");
    }
}

#[test]
fn visibility_hidden_can_be_undone_by_a_descendant() {
    assert_eq!(text("<div style='visibility:hidden'>a<span style='visibility:visible'>b</span><i>c</i></div>"), "b");
    assert_eq!(text("<div style='display:none'><span style='display:block'>x</span></div>y"), "y", "display:none cannot be undone by a child");
}

/// 본문의 문서 순서는 그대로 두고, 본문 영역(`<main>` 또는 `role=main`)이 몇 번째 글자에서 시작하는지(`main_offset`) 알린다.
/// 위키백과처럼 앞에 사이트 메뉴가 긴 문서에서 읽는 쪽이 그 자리부터 읽을 수 있게 한다(아무것도 빼지 않는다).
#[test]
fn the_main_region_start_is_reported_without_reordering() {
    let html = "<body><nav><a href=/>Main page</a> <a href=/r>Random</a></nav><div id=side>Tools<br>Appearance</div>\
                <main><h1>HTTP</h1><p>Hypertext transfer.</p></main><footer>Privacy</footer>";
    let r = extract_text(&doc(html), 1_000_000);
    let start = r.main_offset.expect("a main element");
    let rest: String = r.text.chars().skip(start).collect();
    assert!(rest.starts_with("HTTP\n\nHypertext transfer."), "{rest:?}");
    assert!(r.text.starts_with("Main page Random"), "document order is kept: {:?}", r.text);
    // role=main도 같다. 본문 영역이 없거나 보이는 글이 없으면 None
    let role = extract_text(&doc("<body><div>Menu</div><div role=\"main\"><p>Body</p></div>"), 100);
    assert_eq!(role.main_offset.map(|o| role.text.chars().skip(o).collect::<String>()), Some("Body".to_string()));
    assert_eq!(extract_text(&doc("<body><p>Only</p>"), 100).main_offset, None);
    assert_eq!(extract_text(&doc("<body><p>Menu</p><main hidden></main><p>After</p>"), 100).main_offset, None);
    // 보관하는 앞부분보다 뒤에 있어도 자리는 알린다(이어 읽을 자리다)
    let cut = extract_text(&doc(html), 5);
    assert_eq!(cut.main_offset, Some(start));
}

#[test]
fn total_chars_counts_everything_while_only_a_prefix_is_kept() {
    let d = doc("<body><p>😀한a</p><p>é</p>");
    let all = extract_text(&d, 100);
    assert_eq!(all.text, "😀한a\n\né");
    assert_eq!(all.total_chars, 6);
    let cut = extract_text(&d, 2);
    assert_eq!(cut.text, "😀한", "cut on a scalar boundary");
    assert_eq!(cut.total_chars, 6, "the total is not the prefix length");
    let none = extract_text(&d, 0);
    assert_eq!(none.text, "");
    assert_eq!(none.total_chars, 6);
    let big = format!("<body><p>{}</p>", "한".repeat(1_000_000));
    let r = extract_text(&doc(&big), 10);
    assert_eq!(r.text.chars().count(), 10);
    assert_eq!(r.total_chars, 1_000_000);
}

#[test]
fn malformed_html_still_reads_in_a_sensible_order() {
    let html = "<p>one<p>two<a href=/x>link<div>block</a>after</div><b>bold<i>both</b>it</i><table>stray<tr><td>cell</table>tail";
    let d = doc(html);
    // 인라인 조각은 소스에 공백이 없으면 붙는다(twolink, blockafter), 표 앞으로 옮겨진 "stray"도 앞 인라인에 이어진다
    assert_eq!(extract_text(&d, 1000).text, "one\n\ntwolink\n\nblockafter\nboldbothitstray\n\ncell\n\ntail");
    let l = extract_links(&d, &url("https://example.test/"), &LinkLimits::default());
    // 어긋난 </a>는 adoption agency가 a를 둘로 나눈다. 같은 주소라도 라벨이 다르면 별개 항목이다.
    assert_eq!(l.links.iter().map(|l| (l.text.as_str(), l.href.as_str())).collect::<Vec<_>>(), [("link", "https://example.test/x"), ("block", "https://example.test/x")]);
}

#[test]
fn shell_hints_count_scripts_and_quote_the_noscript_notice() {
    let d = doc("<title>App</title><div id=root></div><script>/*spa*/</script><script src=a.js></script><noscript>You need to enable JavaScript to run this app.</noscript>");
    let h = shell_hints(&d);
    assert_eq!(h.scripts, 2);
    assert_eq!(h.noscript, "You need to enable JavaScript to run this app.");
    let none = shell_hints(&doc("<p>hi</p>"));
    assert_eq!((none.scripts, none.noscript.as_str()), (0, ""));
    let long = format!("<noscript>{}</noscript>", "x ".repeat(1000));
    assert_eq!(shell_hints(&doc(&long)).noscript.chars().count(), NOSCRIPT_HINT_CHARS);
    // 쓸 수 있는 본문이 거의 없는 껍데기라는 사실이 글자 수로 드러난다
    assert!(extract_text(&d, 1000).total_chars < 50);
}

// ---------------------------------------------------------------- 링크 ----

#[test]
fn link_contract_on_the_links_fixture() {
    let got = links(&fixture("links"), "https://example.test/guide/");
    // base는 처음 나오는 href 있는 <base>(/docs/guide/)이고, area 링크도 문서 순서에 들어간다
    let want: Vec<(&str, &str)> = vec![
        ("Intro", "https://example.test/docs/guide/intro.html"),
        ("Intro again with another label", "https://example.test/docs/guide/intro.html"),
        ("API", "https://example.test/docs/ref/api.html?x=1&y=2#top"),
        ("Absolute path", "https://example.test/abs/path"),
        ("Other host", "https://other.test:8443/p?q=%ED%95%9C%EA%B8%80"),
        ("Protocol relative", "https://cdn.test/x"),
        ("Mail", "mailto:me@example.test?subject=Hi"),
        ("Call", "tel:+821012345678"),
        // `#section`은 base(/docs/guide/)로 절대화하면 다른 문서(/docs/guide/)의 조각이므로 실제 링크다. 빈 주소는 계약대로 빠진다.
        ("Same page fragment", "https://example.test/docs/guide/#section"),
        ("Same document without fragment", "https://example.test/guide/"),
        ("Aria label wins", "https://example.test/label-aria"),
        ("Image label", "https://example.test/label-img"),
        ("Title fallback", "https://example.test/label-title"),
        ("Area link", "https://example.test/area"),
        ("Line one two", "https://example.test/multi"),
    ];
    let want: Vec<(String, String)> = want.into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    assert_eq!(got, want);
}

#[test]
fn links_the_contract_excludes() {
    let got = links(
        "<a href=''>e</a><a href='   '>b</a><a href='#x'>f</a><a href='javascript:1'>j</a><a href=' JaVaScRiPt:1'>j2</a><a href='data:text/plain,x'>d</a>\
         <a href='vbscript:x'>v</a><a href='blob:https://a/1'>bl</a><a href='about:blank'>ab</a><a href='ws://x.test/'>ws</a><a>none</a>\
         <a href='/ok'>ok</a>",
        "https://example.test/p",
    );
    assert_eq!(got, [("ok".to_string(), "https://example.test/ok".to_string())]);
}

#[test]
fn base_element_rules() {
    // href 없는 base는 건너뛰고 첫 href 있는 base를 쓴다
    let h = "<head><base target=_blank><base href='/b/'><base href='/c/'></head><a href='x'>x</a>";
    assert_eq!(links(h, "https://example.test/dir/page")[0].1, "https://example.test/b/x");
    // 해석할 수 없는 base(href가 URL이 아님)는 없는 것으로 보고 문서 주소를 쓴다
    let unparsable = "<head><base href='https://[::1'></head><a href='x'>x</a>";
    assert_eq!(links(unparsable, "https://example.test/dir/page")[0].1, "https://example.test/dir/x");
    // 같은 문서 판정은 문서 주소 기준이다: base가 다른 문서를 가리키면 `#top`은 그 문서의 조각이라 실제 링크이고,
    // 문서 주소 자신에 조각을 붙인 절대 주소만 같은 문서 이동으로 빠진다
    let frag = "<head><base href='https://other.test/'></head><a href='#top'>t</a><a href='https://example.test/dir/page#top'>same</a><a href='https://other.test/#top'>other</a>";
    let got = links(frag, "https://example.test/dir/page");
    assert_eq!(got, [("t".to_string(), "https://other.test/#top".to_string()), ("other".to_string(), "https://other.test/#top".to_string())]);
}

#[test]
fn links_are_capped_and_keep_document_order() {
    let mut html = String::from("<body>");
    for i in 0..6_000 {
        html.push_str(&format!("<a href='/p/{i}'>l{i}</a>"));
    }
    let d = doc(&html);
    let r = extract_links(&d, &url("https://example.test/"), &LinkLimits::default());
    assert_eq!(r.total, 5_000);
    assert_eq!(r.links.len(), 5_000);
    assert_eq!(r.links[0].href, "https://example.test/p/0");
    assert_eq!(r.links[4_999].href, "https://example.test/p/4999");
}

#[test]
fn oversized_urls_are_dropped_and_labels_are_trimmed() {
    let ok_path = "a".repeat(2_000 - "https://example.test/".len());
    let long_path = "a".repeat(3_000);
    let big_label = "라".repeat(10_000);
    let html = format!("<a href='/{long_path}'>too long</a><a href='/{ok_path}'>exact</a><a href='/l'>{big_label}</a>");
    let d = doc(&html);
    let r = extract_links(&d, &url("https://example.test/"), &LinkLimits::default());
    assert_eq!(r.links.len(), 2, "the 3,000 character URL is dropped, not truncated");
    assert_eq!(r.links[0].href.chars().count(), 2_000);
    let label = &r.links[1].text;
    assert!(label.chars().count() <= 200, "label is {} chars", label.chars().count());
    assert!(label.ends_with('…'));
}

#[test]
fn labels_come_from_the_accessible_name() {
    let got = links(
        "<a href='/1' aria-label='  Spaced   label '>visible</a><a href='/2'><img alt='alt text'></a><a href='/3'><span aria-hidden=true>x</span>y</a>\
         <a href='/4' aria-labelledby='n'>ignored</a><span id=n>by id</span><a href='/5'><svg><title>svg title</title></svg></a>\
         <a href='/6'><b>bold</b> <i>it</i></a>",
        "https://example.test/",
    );
    let labels: Vec<&str> = got.iter().map(|g| g.0.as_str()).collect();
    assert_eq!(labels, ["Spaced label", "alt text", "y", "by id", "svg title", "bold it"]);
}

// ---------------------------------------------------------------- 스냅샷 ----

#[test]
fn snapshot_keeps_the_established_line_formats() {
    // 기존 helper 통합 시험이 확인하는 형식
    let s = extract_snapshot(
        &doc("<!doctype html><title>JS page</title><h1>Static heading</h1><p id=o></p><a href=\"/next?x=1\">Next page</a><a href=\"javascript:alert(1)\">bad</a>"),
        &url("http://127.0.0.1:9/js"),
        &SnapshotOptions::default(),
    );
    assert!(s.text.contains("- heading \"Static heading\" [level=1]"), "{}", s.text);
    assert!(s.text.contains("- link \"Next page\" -> http://127.0.0.1:9/next?x=1"), "{}", s.text);
    assert!(!s.text.contains("javascript:"), "{}", s.text);
    assert!(!s.truncated);
}

#[test]
fn forms_and_aria_fixture_snapshot() {
    let s = extract_snapshot(&doc(&fixture("forms-aria")), &url("https://example.test/"), &SnapshotOptions::default()).text;
    for line in [
        "- banner",
        "- navigation \"Primary\"",
        "      - link \"Beta\" [current] -> https://example.test/b",
        "  - heading \"Explicit level\" [level=3]",
        "  - heading \"Div heading\" [level=4]",
        "  - form \"Sign in\"",
        "    - textbox \"User name\" [required]: \"alice\"",
        "    - textbox \"Secret field\"",
        "    - textbox\n",
        "    - textbox \"Email address\"",
        "    - checkbox \"Remember me\" [checked]",
        "    - radio \"Radio one\"\n",
        "    - button \"Log in\"",
        "    - button \"Submit\"",
        "    - button \"Image submit\"",
        "    - combobox \"Search the catalog\"",
        "    - combobox \"Plan\": \"Pro\"",
        "    - textbox \"Notes\": \"first note\"",
        "    - group \"Locked group\" [disabled]",
        "      - textbox \"Locked input\" [disabled]",
        "    - button \"Menu\" [collapsed]",
        "    - button \"Toggle\" [pressed] [disabled]",
        "    - textbox \"Fixed\" [readonly]: \"read only value\"",
        "    - textbox \"Bad value\" [invalid]: \"x\"",
        "  - img \"A logo\"",
        "  - img \"Titled image\"",
        "  - img \"Chart\"",
        "  - table \"Quarterly numbers\"",
        "      - rowheader",
        "  - figure \"Figure caption\"",
        "  - group [expanded]",
        "  - button \"Fake button\"",
        "  - link \"Unknown first, link second\"\n",
        "  - link \"inside\" -> https://example.test/p",
        "  - region \"Named section\"",
        "  - link \"Linked image\" -> https://example.test/img",
        "- contentinfo",
    ] {
        assert!(s.contains(line), "missing {line:?} in\n{s}");
    }
    // 이름 없는 장식 이미지, 숨긴 입력, 데이터 목록은 줄이 없다
    for gone in ["B logo", "HIDDEN-TOKEN", "c.png", "b.png", "datalist", "javascript:"] {
        assert!(!s.contains(gone), "unexpected {gone:?}");
    }
    // 첫 section은 이름이 없어 landmark가 아니고, article 안의 header·footer도 landmark가 아니다
    assert!(!s.contains("region\n") && !s.lines().any(|l| l.trim() == "- region"));
    assert_eq!(s.lines().filter(|l| l.trim_start().starts_with("- banner")).count(), 1);
    assert_eq!(s.lines().filter(|l| l.trim_start().starts_with("- contentinfo")).count(), 1);
}

#[test]
fn password_values_never_reach_the_snapshot_or_names() {
    let html = "<form>\
        <input type=password value='SECRET-A' aria-label='Pass'>\
        <input type=PASSWORD value='SECRET-B'>\
        <input type=password id=p3 value='SECRET-C' placeholder='hint' title='tt'>\
        <label for=e>Secret: <input type=password value='SECRET-D'> end</label><input id=e>\
        <button aria-labelledby=p3>b</button>\
        <div id=host>Name <input type=password value='SECRET-E'></div><input aria-labelledby=host>\
        </form>";
    let s = snap(html);
    assert!(!s.contains("SECRET"), "{s}");
    assert!(s.contains("- textbox \"Pass\"\n"), "{s}");
    assert!(s.contains("- textbox \"tt\"\n"), "title fallback, no value: {s}");
    assert!(s.contains("- textbox \"Secret: end\"\n"), "{s}");
    assert!(!extract_text(&doc(html), 10_000).text.contains("SECRET"));
}

#[test]
fn accessible_name_sources_and_their_order() {
    let cases: &[(&str, &str)] = &[
        // aria-labelledby > aria-label > native label > content
        ("<span id=a>First</span><span id=b>Second</span><button aria-labelledby='b a' aria-label='L'>C</button>", "- button \"Second First\""),
        ("<button aria-label='  Spaced  out '>content</button>", "- button \"Spaced out\""),
        ("<label for=x>Label for</label><input id=x aria-label='Own'>", "- textbox \"Own\""),
        ("<label for=x>Label  for</label><input id=x title='T' placeholder='P'>", "- textbox \"Label for\""),
        ("<label>Wrapping <input id=x></label>", "- textbox \"Wrapping\""),
        ("<label>Two <input id=a><input id=b></label>", "- textbox \"Two\"\n- textbox\n"),
        ("<input title='T' placeholder='P'>", "- textbox \"T\""),
        ("<input placeholder='Only P'>", "- textbox \"Only P\""),
        ("<button>  Click\n me </button>", "- button \"Click me\""),
        ("<button title='Tip'></button>", "- button \"Tip\""),
        ("<button><div>a</div><div>b</div></button>", "- button \"a b\""),
        ("<button>x<span aria-label='Inner'>ignored</span>y</button>", "- button \"x Inner y\""),
        ("<button>go<span hidden>HID</span><span aria-hidden=true>AH</span></button>", "- button \"go\""),
        ("<button><img alt='pic'>after</button>", "- button \"pic after\""),
        ("<label for=x>Name <input value=Bob> done</label><input id=x>", "- textbox \"Name Bob done\""),
        ("<input type=button value='Val'>", "- button \"Val\""),
        ("<input type=reset>", "- button \"Reset\""),
        ("<input type=image alt='Go' src=x>", "- button \"Go\""),
        ("<fieldset><legend>Group <b>legend</b></legend></fieldset>", "- group \"Group legend\""),
        ("<table><caption>Cap</caption><tr><td>x</table>", "- table \"Cap\""),
        ("<figure><figcaption>Fc</figcaption>body</figure>", "- figure \"Fc\""),
        ("<img src=x alt='  Alt  text '>", "- img \"Alt text\""),
        ("<img src=x title='Only title'>", "- img \"Only title\""),
        ("<svg><title>Svg  Title</title></svg>", ""),
        ("<svg aria-label='Chart'><title>t</title></svg>", "- img \"Chart\""),
        ("<h2><a href=/x>Linked</a> heading</h2>", "- heading \"Linked heading\" [level=2]\n  - link \"Linked\" -> https://example.test/x"),
        ("<div role=button aria-label=Custom>x</div>", "- button \"Custom\""),
        ("<select aria-label=S><option>One<option selected>Two</select>", "- combobox \"S\": \"Two\""),
        ("<select aria-label=S multiple><option selected>A<option selected>B<option>C</select>", "- listbox \"S\": \"A B\""),
        ("<textarea aria-label=T>  some   text </textarea>", "- textbox \"T\": \"some text\""),
        ("<input type=range value=7 aria-label=R>", "- slider \"R\""),
        ("<input type=number value=3 aria-label=N>", "- spinbutton \"N\""),
        ("<input type=search aria-label=Q>", "- searchbox \"Q\""),
    ];
    for (html, want) in cases {
        let s = snap(html);
        assert!(s.contains(want) || (want.is_empty() && !s.contains("img")), "{html}\n  want {want:?}\n  got:\n{s}");
    }
}

#[test]
fn role_attribute_handling() {
    assert!(snap("<div role='foo bar link'>x</div>").contains("- link \"x\""), "first known token wins");
    assert!(snap("<div role='  LINK '>x</div>").contains("- link"), "case and spaces");
    assert!(snap("<div role='foo'>x</div>").contains("- text \"x\""), "unknown only: generic");
    assert!(!snap("<ul role='presentation'><li role=none>x</li></ul>").contains("list"));
    assert!(snap("<a href=/x role=button>x</a>").contains("- button \"x\""), "explicit role beats native");
    assert!(!snap("<a role=link>x</a>").contains("->"), "no href, no destination");
}

#[test]
fn states_follow_native_and_aria_attributes() {
    let s = snap(
        "<input type=checkbox aria-label=a checked><input type=checkbox aria-label=b><input type=checkbox aria-label=c aria-checked=true>\
         <div role=checkbox aria-checked=mixed aria-label=d></div><div role=switch aria-checked=true aria-label=e></div>\
         <details><summary>s</summary>x</details><details open><summary>t</summary>y</details>\
         <button aria-expanded=true>x1</button><button aria-expanded=false>x2</button>\
         <select aria-label=sel><option selected>o</option></select><div role=listbox><div role=option aria-selected=true>on</div></div>\
         <fieldset disabled><legend><input aria-label=inleg></legend><input aria-label=infs></fieldset>\
         <button disabled>d</button><div role=button aria-disabled=true>ad</div><input aria-label=req required><div role=textbox aria-required=true aria-readonly=true aria-label=ar></div>\
         <h5>five</h5><div role=heading>noLevel</div><li aria-level=2>x</li>",
    );
    for want in [
        "- checkbox \"a\" [checked]",
        "- checkbox \"b\"\n",
        "- checkbox \"c\"\n",
        "- checkbox \"d\" [checked=mixed]",
        "- switch \"e\" [checked]",
        "- group [collapsed]",
        "- group [expanded]",
        "- button \"x1\" [expanded]",
        "- button \"x2\" [collapsed]",
        "- option \"on\" [selected]",
        "- textbox \"inleg\"\n",
        "- textbox \"infs\" [disabled]",
        "- button \"d\" [disabled]",
        "- button \"ad\" [disabled]",
        "- textbox \"req\" [required]",
        "- textbox \"ar\" [required] [readonly]",
        "- heading \"five\" [level=5]",
        "- heading \"noLevel\" [level=2]",
        "- listitem [level=2]",
    ] {
        assert!(s.contains(want), "missing {want:?}\n{s}");
    }
}

#[test]
fn text_lines_merge_inline_runs_and_break_at_blocks() {
    let s = snap("<div>one <b>two</b> three<div>four</div>five</div><p>six <a href=/x>seven</a> eight</p>");
    assert_eq!(
        s,
        "- text \"one two three\"\n- text \"four\"\n- text \"five\"\n- paragraph\n  - text \"six\"\n  - link \"seven\" -> https://example.test/x\n  - text \"eight\"\n"
    );
}

#[test]
fn hidden_content_is_not_in_the_snapshot() {
    let s = snap(
        "<p>shown</p><p hidden>H1</p><div style='display:none'><a href=/n>H2</a></div><div aria-hidden='true'><a href=/a>H3</a></div>\
         <div style='visibility:hidden'><a href=/v>H4</a><span style='visibility:visible'>back</span></div><template><a href=/t>H5</a></template>\
         <noscript><a href=/s>H6</a></noscript><script>H7</script>",
    );
    assert_eq!(s, "- paragraph\n  - text \"shown\"\n- text \"back\"\n");
}

#[test]
fn snapshot_budget_cuts_at_line_boundaries_and_says_so() {
    let mut html = String::from("<body>");
    for i in 0..200 {
        html.push_str(&format!("<h2>Heading number {i}</h2>"));
    }
    let d = doc(&html);
    let full = extract_snapshot(&d, &url("https://example.test/"), &SnapshotOptions::default());
    assert!(!full.truncated);
    for max in [0usize, 10, 100, 1_000, full.text.len() - 1] {
        let s = extract_snapshot(&d, &url("https://example.test/"), &SnapshotOptions { max_bytes: max, ..Default::default() });
        assert!(s.truncated, "max {max}");
        assert!(s.text.len() <= max, "max {max}, got {}", s.text.len());
        assert!(s.text.is_empty() || s.text.ends_with('\n'), "whole lines only");
        assert!(full.text.starts_with(&s.text), "a prefix of the full snapshot");
    }
    let exact = extract_snapshot(&d, &url("https://example.test/"), &SnapshotOptions { max_bytes: full.text.len(), ..Default::default() });
    assert!(!exact.truncated);
    assert_eq!(exact.text, full.text);
}

#[test]
fn the_snapshot_budget_counts_bytes_not_characters() {
    let d = doc("<body><h1>가나다라마바사</h1><h1>아자차카타파하</h1>");
    let full = extract_snapshot(&d, &url("https://example.test/"), &SnapshotOptions::default());
    let line_bytes = full.text.lines().next().unwrap().len() + 1;
    assert!(line_bytes > full.text.lines().next().unwrap().chars().count() + 1);
    let one = extract_snapshot(&d, &url("https://example.test/"), &SnapshotOptions { max_bytes: line_bytes, ..Default::default() });
    assert_eq!(one.text.lines().count(), 1);
    assert!(one.truncated);
}

#[test]
fn huge_labels_are_bounded_everywhere() {
    let big = "가".repeat(2_000_000);
    let html = format!(
        "<body><button aria-label='{big}'>x</button><a href='/l'>{big}</a><input placeholder='{big}'><h1>{big}</h1><img alt='{big}'>\
         <div role=button title='{big}'></div><p>{big}</p><input value='{big}' aria-label=v><textarea aria-label=t>{big}</textarea>"
    );
    let d = doc(&html);
    let t = Instant::now();
    let s = extract_snapshot(&d, &url("https://example.test/"), &SnapshotOptions::default());
    let l = extract_links(&d, &url("https://example.test/"), &LinkLimits::default());
    let tx = extract_text(&d, 400_000);
    assert!(t.elapsed().as_secs() < 20, "took {:?}", t.elapsed());
    for line in s.text.lines() {
        assert!(line.chars().count() < 1_200, "a snapshot line has {} chars", line.chars().count());
    }
    assert!(s.text.len() < 20_000, "snapshot is {} bytes", s.text.len());
    let name = s.text.lines().find(|l| l.contains("- button")).unwrap();
    assert!(name.contains('…'));
    assert!(l.links[0].text.chars().count() <= 200);
    assert_eq!(tx.text.chars().count(), 400_000);
    assert!(tx.total_chars > 2_000_000);
}

#[test]
fn indentation_is_clamped_for_very_nested_lists() {
    let mut html = String::from("<!doctype html><body>");
    for _ in 0..2_000 {
        html.push_str("<ul><li>");
    }
    html.push_str("x");
    let d = parse_html_with(&html, &ParseOptions { max_depth: 10_000, ..Default::default() }).document;
    let s = extract_snapshot(&d, &url("https://example.test/"), &SnapshotOptions { max_bytes: 400_000, ..Default::default() });
    let max_indent = s.text.lines().map(|l| l.len() - l.trim_start().len()).max().unwrap();
    assert!(max_indent <= 80, "indent {max_indent}");
    assert!(s.text.lines().count() > 3_000);
}

#[test]
fn a_very_deep_document_extracts_without_recursion() {
    use html5ever::{ns, LocalName};
    let mut d = Document::new();
    let html = d.create_element(ns!(html), LocalName::from("html"), vec![]);
    d.append_child(d.root(), html).unwrap();
    let body = d.create_element(ns!(html), LocalName::from("body"), vec![]);
    d.append_child(html, body).unwrap();
    let mut cur = body;
    for i in 0..300_000 {
        let tag = if i % 3 == 0 { "div" } else if i % 3 == 1 { "span" } else { "section" };
        let n = d.create_element(ns!(html), LocalName::from(tag), vec![]);
        d.append_child(cur, n).unwrap();
        cur = n;
    }
    let a = d.create_element(ns!(html), LocalName::from("a"), vec![]);
    d.set_attribute(a, "href", "/deep").unwrap();
    let t = d.create_text("deep link");
    d.append_child(a, t).unwrap();
    d.append_child(cur, a).unwrap();
    let u = url("https://example.test/");
    assert_eq!(extract_text(&d, 100).text, "deep link");
    assert_eq!(extract_links(&d, &u, &LinkLimits::default()).links[0].href, "https://example.test/deep");
    assert!(extract_snapshot(&d, &u, &SnapshotOptions::default()).text.contains("- link \"deep link\" -> https://example.test/deep"));
    assert_eq!(shell_hints(&d).scripts, 0);
    assert_eq!(document_title(&d), "");
}

#[test]
fn the_extractors_only_read() {
    let d = doc(&fixture("forms-aria"));
    let epoch = d.epoch();
    let n = d.live_nodes();
    let u = url("https://example.test/");
    let _ = extract_text(&d, 1000);
    let _ = extract_links(&d, &u, &LinkLimits::default());
    let _ = extract_snapshot(&d, &u, &SnapshotOptions::default());
    let _ = shell_hints(&d);
    assert_eq!((d.epoch(), d.live_nodes()), (epoch, n));
}
