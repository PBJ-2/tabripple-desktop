//! `<style>`의 `sheet`와 `document.styleSheets`. 근거: HTML 4.2.6(update a style block), CSSOM 6.2(StyleSheetList).
//! styled-components 같은 CSS-in-JS는 빈 `<style>`을 문서에 넣고 `sheet.insertRule`로 규칙을 채운다. 시트가 없으면 앱이 렌더링 중에 죽는다.
mod common;
use common::{run, session, PAGE};

#[test]
fn a_connected_style_element_has_a_sheet_that_keeps_inserted_rules() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "const st = document.createElement('style');
             const before = st.sheet;
             document.head.appendChild(st);
             st.appendChild(document.createTextNode(''));
             const sh = st.sheet;
             const i = sh.insertRule('.a { color: red }', 0);
             [before, typeof sh, sh === st.sheet, sh.ownerNode === st, i, st.sheet.cssRules.length, sh instanceof CSSStyleSheet].join()"
        ),
        ",object,true,true,0,1,true"
    );
}

#[test]
fn the_sheet_follows_the_element_text_and_connection() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "const st = document.createElement('style');
             st.textContent = 'p { margin: 0 } b { top: 1px }';
             document.head.appendChild(st);
             const n1 = st.sheet.cssRules.length;
             st.textContent = 'p { margin: 0 }';
             const n2 = st.sheet.cssRules.length;
             st.remove();
             [n1, n2, st.sheet].join()"
        ),
        "2,1,"
    );
    // type이 CSS가 아니면 시트가 없다
    assert_eq!(run(&mut s, "const t = document.createElement('style'); t.type = 'text/x'; document.head.appendChild(t); String(t.sheet)"), "null");
}

#[test]
fn document_style_sheets_lists_connected_style_sheets_in_tree_order() {
    let mut s = session(PAGE);
    assert_eq!(
        run(
            &mut s,
            "const n0 = document.styleSheets.length;
             const a = document.createElement('style'); a.textContent = 'a { top: 0 }'; document.head.appendChild(a);
             const b = document.createElement('style'); b.textContent = 'b { top: 0 }'; document.body.appendChild(b);
             const l = document.styleSheets;
             [n0, l.length, l.item(0) === a.sheet, l[1] === b.sheet, l.item(5), typeof StyleSheetList, [...l].length].join()"
        ),
        "0,2,true,true,,function,2"
    );
}

// ---- `<link rel=stylesheet>` (HTML 4.2.4·4.6.7.18, 4.12.1 script-blocking style sheet, CSSOM 6.1 origin-clean)

mod site;
use site::*;

const SHEET_LOG: &str = "<script>window.E = [];\
    document.addEventListener('load', (e) => E.push('load:' + e.target.getAttribute('href')), true);\
    document.addEventListener('error', (e) => E.push('error:' + e.target.getAttribute('href')), true);</script>";

fn css(body: &str) -> Reply {
    resp(200, &[("content-type", "text/css; charset=utf-8")], body)
}

/// 문서 앞쪽의 같은 origin 시트는 뒤따르는 스크립트가 실행되기 전에 규칙과 함께 목록에 오른다. 다른 origin 시트는 받지 않고 목록에만 올라
/// 규칙을 읽으면 SecurityError다. 가져오지 못한 시트와 형식이 CSS가 아닌 응답은 목록에 없고 요소에 error가 간다.
#[test]
fn linked_style_sheets_are_registered_before_the_scripts_that_follow_them() {
    let site = Site::new(|req| match (req.url.as_str(), req.path().as_str()) {
        (_, "/") => html(&format!(
            "<!doctype html><html><head>{SHEET_LOG}\
             <link rel=stylesheet href=/a.css media=print><link rel='Alternate STYLESHEET' href=https://cdn.test/x.css>\
             <link rel=stylesheet href=/missing.css><link rel=stylesheet href=/wrong.css><link rel=preload as=style href=/pre.css>\
             <script>window.R = [document.styleSheets.length, document.styleSheets[0].cssRules.length, document.styleSheets[0].cssRules[1].selectorText,\
               document.styleSheets[0].href, document.styleSheets[0].ownerNode === document.querySelector('link'), document.styleSheets[0].media,\
               document.querySelector('link').sheet === document.styleSheets[0], document.styleSheets[1].href,\
               (() => {{ try {{ document.styleSheets[1].cssRules; return 'readable'; }} catch (e) {{ return e.name; }} }})(),\
               document.querySelector('[href=\"/missing.css\"]').sheet, E.slice().sort().join()];</script>\
             </head><body><p>x</p></body></html>"
        )),
        (_, "/a.css") => slow(css("p { color: red } .b { top: 0 } @media print { p { margin: 0 } }"), 80),
        (_, "/wrong.css") => resp(200, &[("content-type", "text/html")], "p { color: blue }"),
        _ => resp(404, &[("content-type", "text/plain")], "not found"),
    });
    let mut out = ok(run_read(&site, "https://a.test/"));
    assert_eq!(
        eval(&mut out, "R.join('|')"),
        "2|3|.b|https://a.test/a.css|true|print|true|https://cdn.test/x.css|SecurityError||error:/missing.css,error:/wrong.css,load:/a.css,load:https://cdn.test/x.css"
    );
    // 다른 origin 시트와 rel=preload는 요청하지 않는다. 같은 origin 시트는 CSS를 받는다고 알린다
    let paths: Vec<String> = site.requests().iter().map(|r| r.url.clone()).collect();
    assert!(!paths.iter().any(|u| u.contains("cdn.test") || u.contains("pre.css")), "{paths:?}");
    let a = &site.find("GET", "/a.css")[0];
    assert!(a.header("accept").unwrap().starts_with("text/css"), "{:?}", a.headers);
    // 시트 하나의 상한(2MiB)은 요청과 함께 통로에 간다: 중개자가 거기서 읽기를 멈춘다. 문서 요청에는 따로 상한이 없다
    assert_eq!(a.max_bytes, Some(2 * 1024 * 1024));
    assert_eq!(site.find("GET", "/")[0].max_bytes, None);
    // 규칙을 읽을 수 없는 시트는 바꿀 수도 없다. 요소를 떼면 목록과 sheet에서 빠진다
    assert_eq!(
        eval(&mut out, "const x = document.styleSheets[1]; let r; try { x.insertRule('p{}', 0); r = 'inserted'; } catch (e) { r = e.name; }\
                        const a = document.styleSheets[0]; a.insertRule('.z { top: 1px }', 1); a.deleteRule(0); const ar = a.cssRules.length + a.cssRules[0].selectorText;\
                        document.querySelector('link').remove(); [r, ar, document.styleSheets.length, String(document.querySelector('link') && document.querySelector('link').sheet && document.querySelector('link').sheet.href)].join('|')"),
        "SecurityError|3.z|1|https://cdn.test/x.css"
    );
}

/// 시트가 늦어도 스크립트는 기다림의 상한(0.5초)까지만 미뤄지고, 시트는 도착하면 목록에 오르며 load는 그 뒤에 나간다.
#[test]
fn a_late_style_sheet_holds_scripts_only_up_to_the_wait_limit() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                html("<!doctype html><html><head><link rel=stylesheet href=/late.css>\
                      <script>window.T = [performance.now(), document.styleSheets.length];\
                      addEventListener('load', () => { T.push(document.styleSheets.length); });</script></head><body><p>x</p></body></html>")
            }),
        ),
        ("/late.css", Box::new(|| slow(css("p { top: 0 }"), 2_200))),
    ]);
    let started = std::time::Instant::now();
    let mut out = ok(run_read_with(&site, "https://a.test/", real_cfg()));
    let t: Vec<f64> = eval(&mut out, "T.join()").split(',').map(|v| v.parse().unwrap()).collect();
    assert!(t[0] >= 450.0 && t[0] < 1_100.0, "the script waited {} ms", t[0]);
    assert_eq!((t[1], t[2]), (0.0, 1.0), "the script ran without the sheet; load came after it arrived");
    assert!(started.elapsed() >= std::time::Duration::from_millis(2_200));
    assert!(out.console().iter().any(|c| c.text.contains("wait limit")));
}

fn short_job(path: &str, timeout_ms: u64) -> tabripple_read_session::ReadJob {
    tabripple_read_session::ReadJob {
        url: url::Url::parse(&format!("https://a.test{path}")).unwrap(),
        timeout: std::time::Duration::from_millis(timeout_ms),
        settle: std::time::Duration::from_millis(300),
    }
}

/// 다 파싱한 문서의 load를 미루는 것이 멈춘 시트뿐이면 탐색 기한에서 시트를 놓아주고 읽기는 성공한다(시트는 본문을 바꾸지 않는다).
/// 파싱이나 스크립트가 끝나지 않은 문서는 그대로 탐색 실패다(navigation.rs).
#[test]
fn a_stalled_style_sheet_does_not_turn_a_parsed_document_into_a_failed_read() {
    let site = Site::routes(vec![
        ("/", Box::new(|| html(&format!("<!doctype html><html><head>{SHEET_LOG}<link rel=stylesheet href=/stuck.css></head><body><p>the whole article</p></body></html>")))),
        ("/stuck.css", Box::new(|| slow(css("p { top: 0 }"), 30_000))),
    ]);
    let started = std::time::Instant::now();
    let mut out = ok(common::block_on(tabripple_read_session::read(short_job("/", 1_000), port(&site), real_cfg())));
    assert!(started.elapsed() < std::time::Duration::from_secs(4), "{:?}", started.elapsed());
    assert!(out.completion.load_fired);
    let x = out.extract(&tabripple_read_session::ExtractOptions { max_chars: 1_000, snapshot: false, snapshot_max_bytes: 0 });
    assert!(x.text.text.contains("the whole article"), "{:?}", x.text.text);
    assert_eq!(eval(&mut out, "document.readyState"), "complete");
}

/// 시트 하나는 `STYLE_LOAD_LIMIT`(5초) 안에 오지 않으면 실패(error)로 끝나고, 문서의 load는 그 뒤 곧바로 나간다(읽기 기한까지 붙잡지 않는다).
#[test]
fn a_style_sheet_that_never_arrives_fails_after_its_own_limit_and_releases_load() {
    let site = Site::routes(vec![
        (
            "/",
            Box::new(|| {
                html(&format!(
                    "<!doctype html><html><head>{SHEET_LOG}<link rel=stylesheet href=/stuck.css></head><body><p>x</p>\
                     <script>addEventListener('load', () => E.push('doc-load:' + Math.round(performance.now() / 1000)));</script></body></html>"
                ))
            }),
        ),
        ("/stuck.css", Box::new(|| slow(css("p { top: 0 }"), 30_000))),
    ]);
    let started = std::time::Instant::now();
    let mut out = ok(common::block_on(tabripple_read_session::read(short_job("/", 20_000), port(&site), real_cfg())));
    let took = started.elapsed();
    assert!(took >= std::time::Duration::from_secs(5) && took < std::time::Duration::from_secs(9), "{took:?}");
    assert_eq!(eval(&mut out, "E.join()"), "error:/stuck.css,doc-load:5");
    assert_eq!(site.dropped.borrow().as_slice(), ["/stuck.css"], "the stalled request was cancelled");
}
