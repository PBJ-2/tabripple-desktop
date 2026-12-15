//! settle의 "늦게 오는 요청" 규칙(DESIGN 3.3 정정 2·3·4): load 뒤에 문서가 바뀌지 않고 새 요청도 나가지 않은 시간이 0.35초 이어지고 본문이 이미 충분하면,
//! 응답이 아직 오지 않은 요청이 있어도 settle을 끝낸다. 본문이 거의 없는 문서와 문서가 계속 바뀌는 문서는 기다린다.
//! 단 페이지가 문서와 같은 origin으로 낸 fetch·XHR은 나간 지 1.5초가 안 됐으면 기다리고(요청 하나가 느려도 거기까지만 늘어난다), 조용한 창 + 0.1초 안에 도래할
//! 한 번짜리 타이머가 있으면 끝내지 않는다(정정 3·4; 요청이 없는 문서의 조용한 창은 +0.3초). 다른 origin으로 간 요청과 스스로를 다시 거는 타이머 사슬(셋째 고리부터)은
//! 기다리지 않는다(정정 4).
mod common;
mod site;
use site::*;
use std::time::{Duration, Instant};
use tabripple_read_session::LoopEnd;

const BASE: &str = "https://a.test";

fn page(body: &str) -> Reply {
    html(&format!("<!doctype html><html><head><title>t</title></head><body>{body}</body></html>"))
}

/// 본문 글자 수가 규칙의 문턱(200자)을 넘는 문단.
fn long_text() -> String {
    format!("<p id=main>{}</p>", "The quick brown fox jumps over the lazy dog. ".repeat(8))
}

#[test]
fn one_slow_request_holds_the_settle_for_at_most_1500ms_from_its_start() {
    let body = format!("{}<script>fetch('/slow').then(function(r){{ return r.text(); }}).then(function(t){{ document.title = t; }});</script>", long_text());
    let site = Site::routes(vec![("/", Box::new(move || page(&body))), ("/slow", Box::new(|| slow(text("late"), 4_000)))]);
    let started = Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    // 4초짜리 응답은 기다리지 않는다. 다만 요청이 나간 지 1.5초가 되기 전에는 문서가 조용해도 끝내지 않고, 1.5초가 되면 조용한 창 규칙으로 끝난다.
    // 끝날 때 아직 나가 있던 요청이 하나 남았다. 요청이 load 직전에 나갔으면 1.5초 지점이 settle 기한과 거의 겹쳐 Deadline으로 끝날 수도 있다
    assert!(matches!(out.completion.settle_end, Some(LoopEnd::Quiet | LoopEnd::Deadline)), "{:?}", out.completion.settle_end);
    assert_eq!(out.completion.pending_requests, 1);
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(1_400) && took < Duration::from_millis(2_300), "{took:?}");
    assert!(eval(&mut out, "document.getElementById('main').textContent").starts_with("The quick brown fox"));
}

/// 껍데기가 아닌 문서(내비게이션 + "Loading")도 페이지가 낸 요청의 응답을 기다린다. 조용한 창(350ms)보다 늦은 600ms에 온 API 응답을 잃지 않는다.
#[test]
fn a_page_with_a_nav_block_still_waits_for_its_young_api_request() {
    let body = format!("{}<div id=out>Loading</div><script>fetch('/api').then(function(r){{ return r.text(); }}).then(function(t){{ document.getElementById('out').textContent = t; }});</script>", long_text());
    let site = Site::routes(vec![("/", Box::new(move || page(&body))), ("/api", Box::new(|| slow(text("the api answer"), 600)))]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('out').textContent"), "the api answer");
    assert_eq!(out.completion.pending_requests, 0);
}

/// 한 번짜리 타이머가 조용한 창 + 300ms 안에 도래하면 settle을 끝내지 않는다: 그 타이머가 요청을 내고 내용을 만든다.
#[test]
fn a_pending_timer_inside_the_quiet_window_plus_300ms_keeps_the_settle_open() {
    let body = format!(
        "{}<div id=out>Loading</div><script>setTimeout(function(){{ fetch('/api').then(function(r){{ return r.text(); }}).then(function(t){{ document.getElementById('out').textContent = t; }}); }}, 480);</script>",
        long_text()
    );
    let site = Site::routes(vec![("/", Box::new(move || page(&body))), ("/api", Box::new(|| slow(text("late answer"), 100)))]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('out').textContent"), "late answer");
    // 반대로 먼 타이머(조용한 창 + 300ms 밖)는 기다리지 않는다
    let far = format!("{}<div id=out>Loading</div><script>setTimeout(function(){{ document.getElementById('out').textContent = 'too late'; }}, 1_200);</script>", long_text());
    let site = Site::routes(vec![("/", Box::new(move || page(&far)))]);
    let started = Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('out').textContent"), "Loading");
    assert!(started.elapsed() < Duration::from_millis(900), "{:?}", started.elapsed());
}

#[test]
fn a_shell_page_with_little_text_waits_for_the_request_that_fills_it() {
    // 본문이 문턱보다 적으면 요청이 가져올 내용을 기다린다(0.5초 조용한 창보다 늦게 와도 놓치지 않는다)
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<div id=app></div><script>fetch('/data').then(function(r){ return r.text(); }).then(function(t){ document.getElementById('app').textContent = t; });</script>"))),
        ("/data", Box::new(|| slow(text("content that arrived after the quiet window"), 800))),
    ]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('app').textContent"), "content that arrived after the quiet window");
    assert_eq!(out.completion.pending_requests, 0);
}

#[test]
fn a_page_that_keeps_changing_is_not_cut_while_the_changes_continue() {
    // 0.3초마다 문서를 바꾸는 동안에는 조용한 창이 계속 다시 시작되어 느린 요청이 남아 있어도 끝내지 않는다(0.5초 조용해진 뒤에야 끝낸다)
    let body = format!(
        "{}<script>fetch('/slow'); var n = 0; var id = setInterval(function(){{ n++; document.getElementById('main').setAttribute('data-n', n); if (n === 3) clearInterval(id); }}, 300);</script>",
        long_text()
    );
    let site = Site::routes(vec![("/", Box::new(move || page(&body))), ("/slow", Box::new(|| slow(text("late"), 4_000)))]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('main').getAttribute('data-n')"), "3");
    assert!(matches!(out.completion.settle_end, Some(LoopEnd::Quiet | LoopEnd::Deadline)), "{:?}", out.completion.settle_end);
    assert_eq!(out.completion.pending_requests, 1);
}

#[test]
fn a_response_that_arrives_inside_the_quiet_window_is_kept() {
    let body = format!("{}<div id=extra></div><script>fetch('/fast').then(function(r){{ return r.text(); }}).then(function(t){{ document.getElementById('extra').textContent = t; }});</script>", long_text());
    let site = Site::routes(vec![("/", Box::new(move || page(&body))), ("/fast", Box::new(|| slow(text("arrived"), 300)))]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('extra').textContent"), "arrived");
    assert_eq!(out.completion.pending_requests, 0);
}

// ---- 정정 4: 분석·광고 신호와 되풀이 타이머는 기다리지 않는다

/// 다른 origin(같은 사이트의 다른 호스트라도)으로 간 요청은 응답이 오지 않아도 settle을 붙들지 않는다. 문서와 같은 origin의 API는 기다린다.
/// 재현: github은 load 직전에 collector.github.com으로 신호(POST) 하나를 보내는데 그 응답이 오지 않아 읽기가 기한(1.5초)까지 늘어났다.
#[test]
fn a_request_to_another_origin_does_not_hold_the_settle_but_the_pages_own_api_does() {
    let body = format!(
        "{}<div id=out>Loading</div><script>fetch('https://collector.a.test/collect', {{ method: 'POST', body: 'x' }}); fetch('/api').then(function(r){{ return r.text(); }}).then(function(t){{ document.getElementById('out').textContent = t; }});</script>",
        long_text()
    );
    let site = Site::new(move |req| {
        if req.url.starts_with("https://collector.a.test/") {
            slow(text("ok"), 4_000)
        } else if req.path() == "/api" {
            slow(text("the api answer"), 600)
        } else {
            page(&body)
        }
    });
    let started = Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    // 같은 origin의 API는 조용한 창(350ms)보다 늦은 600ms에 와도 읽고, 4초 걸리는 신호는 기다리지 않는다
    assert_eq!(eval(&mut out, "document.getElementById('out').textContent"), "the api answer");
    assert_eq!(out.completion.pending_requests, 1);
    assert!(matches!(out.completion.settle_end, Some(LoopEnd::Quiet)), "{:?}", out.completion.settle_end);
    let took = started.elapsed();
    assert!(took < Duration::from_millis(1_400), "{took:?}");
}

/// `setTimeout`으로 100ms마다 스스로를 다시 거는 상태 확인(gov.uk의 입력창 감시)은 settle을 기한까지 늘리지 않는다.
#[test]
fn a_self_rearming_timer_chain_does_not_hold_the_settle() {
    let body = format!("{}<script>var n = 0; (function poll() {{ n++; setTimeout(poll, 100); }})();</script>", long_text());
    let site = Site::routes(vec![("/", Box::new(move || page(&body)))]);
    let started = Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert!(matches!(out.completion.settle_end, Some(LoopEnd::Quiet)), "{:?}", out.completion.settle_end);
    let took = started.elapsed();
    assert!(took < Duration::from_millis(1_200), "{took:?}");
    // 사슬은 살아서 돌았다(끝낼 때 지운 것이 아니라 기다리지 않았을 뿐이다)
    assert!(eval(&mut out, "n").parse::<u32>().unwrap() >= 3);
}

/// 사슬의 처음 두 고리는 한 번짜리 타이머로 센다: 두 단계로 나눠 일하다 마지막에 요청을 내는 코드는 기다린다.
#[test]
fn the_first_two_links_of_a_timer_chain_still_hold_the_settle() {
    let body = format!(
        "{}<div id=out>Loading</div><script>setTimeout(function(){{ setTimeout(function(){{ fetch('/api').then(function(r){{ return r.text(); }}).then(function(t){{ document.getElementById('out').textContent = t; }}); }}, 200); }}, 200);</script>",
        long_text()
    );
    let site = Site::routes(vec![("/", Box::new(move || page(&body))), ("/api", Box::new(|| slow(text("two steps later"), 100)))]);
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert_eq!(eval(&mut out, "document.getElementById('out').textContent"), "two steps later");
    assert_eq!(out.completion.pending_requests, 0);
}

/// 한 걸음씩 늘어나거나 들쭉날쭉한 지연으로 이어지는 유한한 사슬은 기다린다: 마지막 고리가 요청을 내므로, 사슬의 길이만 보고 되풀이되는 상태 확인으로 잘못 보면
/// 요청이 나가기 전에 settle이 끝난다(50ms -> 50ms -> 300ms -> fetch가 약 174ms에 끝났다). 되풀이로 보는 것은 비슷한 간격(±25%)이 거듭될 때와
/// 문서를 바꾸지 않고 1.5초 넘게 이어진 사슬뿐이다.
#[test]
fn a_finite_timer_loader_with_irregular_or_growing_delays_is_waited_for() {
    let read_chain = |chain: &str| {
        let body = format!("{}<div id=out>Loading</div><script>{chain}</script>", long_text());
        let site = Site::routes(vec![("/", Box::new(move || page(&body))), ("/api", Box::new(|| slow(text("the loader's answer"), 60)))]);
        let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
        (eval(&mut out, "document.getElementById('out').textContent"), out.completion.pending_requests)
    };
    let request = "fetch('/api').then(function(r){ return r.text(); }).then(function(t){ document.getElementById('out').textContent = t; });";
    // 50 -> 50 -> 300 -> 요청: 셋째 고리의 간격이 앞과 다르다
    let (a, pending) = read_chain(&format!("setTimeout(function(){{ setTimeout(function(){{ setTimeout(function(){{ {request} }}, 300); }}, 50); }}, 50);"));
    assert_eq!((a.as_str(), pending), ("the loader's answer", 0));
    // 100 -> 200 -> 400 -> 요청: 지연이 두 배씩 늘어난다
    let (b, pending) = read_chain(&format!("setTimeout(function(){{ setTimeout(function(){{ setTimeout(function(){{ {request} }}, 400); }}, 200); }}, 100);"));
    assert_eq!((b.as_str(), pending), ("the loader's answer", 0));
}

/// 상태 확인 `setInterval`이 매 걸음 지연이 다른 `setTimeout`을 걸어도(npm: 100ms 간격 확인이 500ms 타이머를 건다) 문서를 바꾸지 않으면 settle을 늘리지 않는다.
#[test]
fn a_heartbeat_interval_that_arms_longer_timeouts_does_not_hold_the_settle() {
    let body = format!(
        "{}<script>setTimeout(function(){{ setTimeout(function(){{ setInterval(function(){{ window.ticks = (window.ticks || 0) + 1; setTimeout(function(){{ window.late = (window.late || 0) + 1; }}, 500); }}, 100); }}, 10); }}, 10);</script>",
        long_text()
    );
    let site = Site::routes(vec![("/", Box::new(move || page(&body)))]);
    let started = Instant::now();
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    assert!(matches!(out.completion.settle_end, Some(LoopEnd::Quiet)), "{:?}", out.completion.settle_end);
    assert!(started.elapsed() < Duration::from_millis(1_100), "{:?}", started.elapsed());
    assert!(eval(&mut out, "window.ticks").parse::<u32>().unwrap() >= 2);
}

/// 다른 origin의 응답이 약속을 풀어 새 타이머를 걸면 그 타이머가 도래할 때 깨어난다. 잠자는 시각을 처음 한 번만 정하면 이 타이머는 처음에 정한 시각까지 밀린다.
/// 응답이 오지 않는 요청이 하나 더 있으면 V8 이벤트 루프가 계속 Pending이라 이 응답은 "진행"으로도 잡히지 않는다.
#[test]
fn a_timer_scheduled_by_a_cross_origin_completion_wakes_the_wait_when_due() {
    let body = format!(
        "{}<script>fetch('https://hold.a.test/x'); fetch('https://quick.a.test/y').then(function(r){{ return r.text(); }}).then(function(){{ window.t0 = Date.now(); setTimeout(function(){{ window.lag = Date.now() - window.t0; }}, 40); }});</script>",
        long_text()
    );
    let cors = |ms: u64| slow(resp(200, &[("access-control-allow-origin", "*"), ("content-type", "text/plain")], "ok"), ms);
    let site = Site::new(move |req| {
        if req.url.starts_with("https://hold.a.test/") {
            cors(4_000)
        } else if req.url.starts_with("https://quick.a.test/") {
            cors(100)
        } else {
            page(&body)
        }
    });
    let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
    let lag: i64 = eval(&mut out, "String(window.lag)").parse().unwrap_or(-1);
    assert!((40..160).contains(&lag), "the 40ms timer ran {lag}ms after it was scheduled");
}

/// 응답이 오지 않는 요청이 남아 있는 문서(분석 신호)에서는 마지막 문서 변경 뒤 약 0.8초 안에 도래하는 타이머까지만 기다린다.
/// 재현: github의 캐시 만료 타이머(약 0.9초 뒤)가 읽기를 기한까지 늘렸고 본문에는 아무것도 더하지 않았다.
#[test]
fn with_a_request_still_out_only_timers_near_the_quiet_window_are_waited_for() {
    let read_with_timer = |delay_ms: u32| {
        let body = format!(
            "{}<div id=out>Loading</div><script>fetch('https://collector.a.test/x'); setTimeout(function(){{ document.getElementById('out').textContent = 'changed'; }}, {delay_ms});</script>",
            long_text()
        );
        let site = Site::new(move |req| if req.url.starts_with("https://collector.a.test/") { slow(text("ok"), 4_000) } else { page(&body) });
        let started = Instant::now();
        let mut out = ok(run_read_with(&site, &format!("{BASE}/"), real_cfg()));
        (eval(&mut out, "document.getElementById('out').textContent"), started.elapsed())
    };
    // 0.5초 타이머는 기다린다
    let (near, _) = read_with_timer(500);
    assert_eq!(near, "changed");
    // 0.95초 타이머는 기다리지 않는다: 문서가 조용해진 지 0.35초가 되는 시각에 끝낸다
    let (far, _) = read_with_timer(950);
    assert_eq!(far, "Loading");
}
