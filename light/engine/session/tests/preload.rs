//! 스크립트 앞서 가져오기(`src/preload.rs`, DESIGN 3.3 정정 5): 파서를 막는 외부 스크립트가 여럿 이어지는 문서는 가져오기를 한 번의 왕복 묶음으로 겹친다.
//! 관찰되는 동작은 그대로여야 한다: 실행 순서, 요청 수(같은 주소를 두 번 가져오지 않는다), 오류 이벤트, 쓰이지 않는 스크립트의 침묵.
mod common;
mod site;
use site::*;
use std::time::{Duration, Instant};

const BASE: &str = "https://a.test";

fn page(head: &str, body: &str) -> Reply {
    html(&format!("<!doctype html><html><head><title>t</title>{head}</head><body>{body}</body></html>"))
}

fn five_slow_scripts_site() -> std::rc::Rc<Site> {
    let head: String = (1..=5).map(|i| format!("<script src=/s{i}.js></script>")).collect();
    let mut routes: Vec<(&'static str, Box<dyn Fn() -> Reply>)> = vec![("/", Box::new(move || page(&head, "<p id=out></p>")))];
    let paths = ["/s1.js", "/s2.js", "/s3.js", "/s4.js", "/s5.js"];
    for (i, p) in paths.into_iter().enumerate() {
        let n = i + 1;
        routes.push((p, Box::new(move || slow(js(&format!("(window.order = window.order || []).push({n}); document.getElementById('out') && 0;")), 200))));
    }
    Site::routes(routes)
}

#[test]
fn parser_blocking_scripts_are_fetched_together_but_run_in_document_order() {
    let site = five_slow_scripts_site();
    let started = Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    let took = started.elapsed();
    assert_eq!(eval(&mut out, "window.order.join(',')"), "1,2,3,4,5");
    // 직렬로 가져오면 200ms 다섯 번(1초) 이상이다. 겹치면 한 번 분량에 가깝다(여유를 크게 둔다)
    assert!(took < Duration::from_millis(900), "{took:?}");
    // 같은 주소를 두 번 가져오지 않는다
    for i in 1..=5 {
        assert_eq!(site.find("GET", &format!("/s{i}.js")).len(), 1, "s{i}");
    }
}

#[test]
fn a_script_the_parser_never_reaches_is_not_run_and_reports_nothing() {
    // 안쪽을 글자로 읽는 요소 속의 스크립트는 목록에 들지 않는다(요청도 나가지 않는다). 모듈·nomodule도 마찬가지이다
    let body = "<template><script src=/t.js></script></template><script type=module src=/m.js></script><script nomodule src=/n.js></script><script src=/real.js></script>";
    let site = Site::routes(vec![("/", Box::new(move || page("", body))), ("/real.js", Box::new(|| js("window.ran = 'real';"))), ("/m.js", Box::new(|| js("window.mod = 1;")))]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "window.ran"), "real");
    assert!(site.find("GET", "/t.js").is_empty());
    assert!(site.find("GET", "/n.js").is_empty());
    assert_eq!(site.find("GET", "/m.js").len(), 1);
}

#[test]
fn a_failing_script_still_gets_its_error_event_at_its_own_place_and_later_scripts_run() {
    let head = "<script>document.addEventListener('error', function(e){ window.log=(window.log||[]).concat('a-error'); }, true);</script><script src=/a.js></script><script src=/b.js></script>";
    let site = Site::routes(vec![
        ("/", Box::new(move || page(head, ""))),
        ("/a.js", Box::new(|| resp(404, &[("content-type", "text/javascript")], "missing"))),
        ("/b.js", Box::new(|| js("window.log=(window.log||[]).concat('b-ran');"))),
    ]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "window.log.join(',')"), "a-error,b-ran");
}

#[test]
fn a_script_inserted_by_an_earlier_script_with_the_same_address_is_fetched_by_the_page_as_usual() {
    // 앞서 가져온 결과는 파서가 그 요소에 이를 때 쓰인다. 같은 주소를 나중에 스크립트가 또 넣으면 새 요청이다(결과를 두 번 쓰지 않는다)
    let head = "<script src=/dup.js></script><script>var s=document.createElement('script'); s.src='/dup.js'; document.head.appendChild(s);</script>";
    let site = Site::routes(vec![("/", Box::new(move || page(head, ""))), ("/dup.js", Box::new(|| js("window.count=(window.count||0)+1;")))]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "window.count"), "2");
    assert_eq!(site.find("GET", "/dup.js").len(), 2);
}

/// 추측 요청은 settle을 붙들지 않는다: 파서가 끝내 이르지 않는 스크립트(SVG 안의 `<script>`는 실행되지 않는다)를 앞서 가져오려고 낸 느린 요청 때문에
/// 짧은 문서의 settle이 기한(1.5초)까지 늘어나면 안 된다. 파서가 이른 스크립트의 요청만 센다.
#[test]
fn a_preload_the_parser_never_reaches_does_not_hold_the_settle_open() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("", "<p id=out>short</p><svg><script src=/never.js></script></svg>"))),
        ("/never.js", Box::new(|| slow(js("window.never = 1;"), 4_000))),
    ]);
    let started = Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    let took = started.elapsed();
    // 스캐너는 SVG 안의 script도 가져올 후보로 본다(이름 공간을 모른다): 요청은 나갔고, 응답은 4초 뒤에야 오며, 그 스크립트는 실행되지 않는다
    assert_eq!(site.find("GET", "/never.js").len(), 1);
    assert!(took < Duration::from_millis(1_000), "the read waited for a script that never runs: {took:?}");
    assert!(matches!(out.completion.settle_end, Some(tabripple_read_session::LoopEnd::Idle | tabripple_read_session::LoopEnd::Quiet)), "{:?}", out.completion.settle_end);
    assert_eq!(out.completion.pending_requests, 0, "a speculative request is not pending work of the read");
    assert_eq!(eval(&mut out, "String(window.never)"), "undefined");
}

/// 파서가 이른 스크립트의 앞서 가져오기는 기다릴 일이다: 슬롯이 이어받은 뒤에는 진짜 일로 센다.
#[test]
fn a_preload_the_parser_reaches_still_counts_as_work_to_wait_for() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("", "<p id=out>short</p><script src=/late.js></script><p id=after>after</p>"))),
        ("/late.js", Box::new(|| slow(js("document.getElementById('out').textContent = 'late ran';"), 500))),
    ]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('out').textContent"), "late ran");
}

/// 문서 이동으로 버려진 앞서 가져오기는 통로의 자리를 쥔 채 남는다(중개자의 답이 올 때까지). 추측 요청은 마지막 자리를 차지하지 않고(진짜 일의 자리를
/// 2개 남긴다), 새 문서는 자리가 날 때까지 추측 요청을 내보내지 않으므로 새 문서의 스크립트가 "처리 중 요청이 너무 많다"로 실패하지 않는다.
#[test]
fn cancelled_preloads_do_not_starve_the_next_documents_scripts() {
    let head_a: String = "<script>location.href='/b';</script>".to_owned() + &(1..=6).map(|i| format!("<script src=/a{i}.js></script>")).collect::<String>();
    let head_b: String = (1..=4).map(|i| format!("<script src=/b{i}.js></script>")).collect();
    let mut routes: Vec<(&'static str, Box<dyn Fn() -> Reply>)> = vec![
        ("/", Box::new(move || page(&head_a, "<p>a</p>"))),
        ("/b", Box::new(move || page(&head_b, "<p id=out>b</p>"))),
    ];
    for p in ["/a1.js", "/a2.js", "/a3.js", "/a4.js", "/a5.js", "/a6.js"] {
        routes.push((p, Box::new(|| slow(js("window.fromA = 1;"), 1_500))));
    }
    for (i, p) in ["/b1.js", "/b2.js", "/b3.js", "/b4.js"].into_iter().enumerate() {
        let n = i + 1;
        routes.push((p, Box::new(move || slow(js(&format!("(window.order = window.order || []).push({n});")), 30))));
    }
    let site = Site::routes(routes);
    let capped = CappedPort::new(&site, 8, Duration::from_millis(700));
    let port: std::rc::Rc<dyn tabripple_read_session::FetchPort> = capped.clone();
    let mut out = ok(common::block_on(tabripple_read_session::read(job(&format!("{BASE}/")), port, real_cfg())));
    assert_eq!(out.url.as_str(), "https://a.test/b");
    assert_eq!(eval(&mut out, "(window.order || []).join(',')"), "1,2,3,4", "every script of the next document ran");
    assert_eq!(capped.refused.load(std::sync::atomic::Ordering::SeqCst), 0, "no request was refused for lack of outstanding slots");
    // 추측 요청은 동시 한도(6)에서 진짜 일의 자리 2개를 남긴다: 첫 문서의 앞서 가져오기는 4개를 넘지 않는다
    let from_a = (1..=6).filter(|i| !site.find("GET", &format!("/a{i}.js")).is_empty()).count();
    assert!(from_a <= 4, "speculative requests took {from_a} of 6 slots");
    assert!(out.console().iter().all(|c| !c.text.contains("script not loaded")), "{:?}", out.console());
}
