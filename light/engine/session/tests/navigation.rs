//! 이동 시험: location 이동, meta refresh, 이동 횟수 상한, 같은 문서 안의 history 이동, 주 문서 실패.
//! 근거: WHATWG HTML 7.4(탐색), 7.4.? meta refresh, 7.? history·같은 문서 이동.
mod common;
mod site;
use site::*;
use tabripple_read_session::ReadError;

const A: &str = "https://a.test";

fn page(body: &str) -> Reply {
    html(&format!("<!doctype html><html><head><title>t</title></head><body>{body}</body></html>"))
}

#[test]
fn location_navigation_drops_the_old_document_but_keeps_session_storage() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script>sessionStorage.setItem('k','v1'); window.old=1; setTimeout(function(){ document.title='OLD-TIMER'; }, 50); location.href='/two';</script>"))),
        ("/two", Box::new(|| page("<p id=p>second</p><script>window.seen=String(typeof old)+':'+sessionStorage.getItem('k');</script>"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(out.url.as_str(), "https://a.test/two");
    assert_eq!(out.completion.navigations, 1);
    // 이전 문서의 전역과 타이머는 이어지지 않는다. 같은 origin의 sessionStorage는 이어진다
    assert_eq!(eval(&mut out, "window.seen"), "undefined:v1");
    assert_eq!(eval(&mut out, "document.title"), "t", "the old document's timer must not run in the new document");
    assert_eq!(eval(&mut out, "document.getElementById('p').textContent"), "second");
}

#[test]
fn location_replace_and_assign_navigate_and_the_navigation_count_is_capped_at_ten() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script>location.replace('/b');</script>"))),
        ("/b", Box::new(|| page("<script>location.assign('/c');</script>"))),
        ("/c", Box::new(|| page("<p>end</p>"))),
    ]);
    let out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(out.url.as_str(), "https://a.test/c");
    assert_eq!(out.completion.navigations, 2);

    // 끝없이 이어지는 이동은 열한 번째에서 멈춘다
    let site = Site::new(|req| {
        let n: u32 = req.path().trim_start_matches("/n").parse().unwrap_or(0);
        page(&format!("<script>location.href='/n{}';</script>", n + 1))
    });
    assert_eq!(run_read(&site, &format!("{A}/")).err(), Some(ReadError::TooManyNavigations(10)));
    assert_eq!(site.requests().len(), 11, "the first document and ten navigations");
}

#[test]
fn meta_refresh_is_followed_when_it_fires_within_the_settle_window_and_ignored_beyond_it() {
    let site = Site::routes(vec![
        ("/", Box::new(|| html("<!doctype html><html><head><meta http-equiv=refresh content='1;url=/next'></head><body>first</body></html>"))),
        ("/next", Box::new(|| page("<p>next</p>"))),
        ("/far", Box::new(|| html("<!doctype html><html><head><meta http-equiv=refresh content='60;url=/next'></head><body>far</body></html>"))),
    ]);
    let out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(out.url.as_str(), "https://a.test/next");
    assert_eq!(out.completion.navigations, 1);
    let out = ok(run_read(&site, &format!("{A}/far")));
    assert_eq!(out.url.as_str(), "https://a.test/far", "a refresh beyond the settle window is not followed");
    assert_eq!(out.completion.navigations, 0);
}

#[test]
fn history_and_hash_moves_keep_the_document() {
    let site = Site::routes(vec![("/", Box::new(|| page("<p id=p>keep</p><script>history.pushState({a:1}, '', '/pushed'); location.hash='#x'; window.mark=1;</script>")))]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(out.completion.navigations, 0);
    assert_eq!(site.requests().len(), 1);
    assert_eq!(out.url.as_str(), "https://a.test/pushed#x");
    assert_eq!(eval(&mut out, "String(window.mark) + ':' + document.getElementById('p').textContent"), "1:keep");
}

#[test]
fn session_history_carries_across_documents_with_push_replace_reload_and_traversal() {
    let site = Site::routes(vec![
        // 첫 문서: 같은 문서 안 항목 하나(pushState) 뒤에 location으로 새 문서를 연다
        ("/", Box::new(|| page("<script>history.pushState({a:1}, '', '/p1'); location.href='/two';</script>"))),
        // 두 번째 문서는 push로 열렸다: [/, /p1, /two]. replace로 세 번째 문서를 연다
        ("/two", Box::new(|| page("<script>sessionStorage.setItem('two', history.length + ':' + history.state); location.replace('/three');</script>"))),
        // 세 번째 문서는 replace로 열렸다(항목 수 그대로). 한 번 새로고침한 뒤(항목 수 그대로) 뒤로 간다: 첫 문서가 연 항목이라 그 문서를 다시 불러온다
        (
            "/three",
            Box::new(|| {
                page(
                    "<script>if (!sessionStorage.getItem('reloaded')) { sessionStorage.setItem('reloaded','1'); location.reload(); } \
                     else { sessionStorage.setItem('three', String(history.length)); history.back(); }</script>",
                )
            }),
        ),
        // 기록의 둘째 항목(첫 문서의 pushState 항목)을 다시 불러온 문서: 주소와 상태가 그 항목의 것이다
        ("/p1", Box::new(|| page("<script>window.info = [history.length, JSON.stringify(history.state), sessionStorage.getItem('two'), sessionStorage.getItem('three')].join('|');</script>"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    // 이동: push(/two), replace(/three), reload, back(/p1)
    assert_eq!(out.completion.navigations, 4);
    assert_eq!(out.url.as_str(), "https://a.test/p1");
    assert_eq!(eval(&mut out, "window.info"), "3|{\"a\":1}|3:null|3");
    assert_eq!(site.find("GET", "/three").len(), 2, "the reload fetches the document again");
}

/// 새로 고침은 그 문서를 나누던 모든 항목의 문서를 바꾼다(HTML session history). pushState 항목에서 새로 고친 뒤 뒤로 가면
/// 문서를 다시 받지 않고 새 문서 안에서 같은 문서 이동(popstate)을 한다.
#[test]
fn a_reload_replaces_the_document_of_every_entry_that_shared_it() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script>history.pushState({n:1}, '', '/p1'); location.reload();</script>"))),
        (
            "/p1",
            Box::new(|| {
                page(
                    "<script>window.R=[]; window.mark='reloaded'; addEventListener('popstate', function(e){ R.push('pop:'+location.pathname+':'+JSON.stringify(e.state)); }); \
                     history.back();</script>",
                )
            }),
        ),
    ]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(out.completion.navigations, 1, "only the reload navigates; the back traversal stays in the reloaded document");
    assert_eq!(site.find("GET", "/").len(), 1, "back() must not fetch the first document again");
    assert_eq!(out.url.as_str(), "https://a.test/");
    assert_eq!(eval(&mut out, "window.mark + '|' + R.join()"), "reloaded|pop:/:null");
}

/// 새로 고침이 다른 origin으로 리다이렉트되면 그 문서는 원래 origin의 항목들이 나눠 갖지 않는다(HTML session history: 항목이 가리키는 문서는
/// 같은 origin의 문서여야 한다). 그 항목으로 되돌아가면 B 문서가 A의 저장소와 기록 상태를 쥔 채 계속 도는 대신 A 문서를 다시 받는다.
#[test]
fn a_reload_that_lands_on_another_origin_is_not_adopted_by_the_old_origins_entries() {
    let redirected = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = redirected.clone();
    let site = Site::new(move |req| match req.url.as_str() {
        "https://a.test/" => page(
            "<script>if (!sessionStorage.getItem('d')) { sessionStorage.setItem('d', '1'); history.pushState({n: 1}, '', '/p1'); location.reload(); } \
             else { window.mark = 'a-again'; }</script>",
        ),
        "https://a.test/p1" if !flag.replace(true) => redirect(302, "https://b.test/landing"),
        "https://b.test/landing" => page("<script>sessionStorage.setItem('who', 'b'); history.back();</script>"),
        _ => resp(404, &[("content-type", "text/plain")], "not found"),
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(out.url.as_str(), "https://a.test/", "the traversal back to A's entry leaves B's document");
    assert_eq!(site.find("GET", "/").len(), 2, "A's document is fetched again, not borrowed from the B document");
    assert_eq!(eval(&mut out, "String(window.mark) + '|' + location.origin + '|' + sessionStorage.getItem('who')"), "a-again|https://a.test|null");
}

/// Navigation API의 `entries()`는 같은 origin이고 현재 항목에 이어진 항목만 보인다(HTML 7.7 "get the session history entries for the
/// navigation API"). 다른 origin을 거쳐 온 기록의 주소는 이 문서에 드러나지 않고, `history.length`는 전체를 센다.
#[test]
fn navigation_entries_hide_cross_origin_history() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => page("<script>location.href = 'https://b.test/x';</script>"),
        "https://b.test/x" => page("<script>location.href = 'https://a.test/two';</script>"),
        "https://a.test/two" => page(
            "<script>history.pushState(null, '', '/three'); \
             window.r = [navigation.entries().map((e) => e.url).join(), navigation.currentEntry.index, navigation.canGoBack, history.length].join('|');</script>",
        ),
        _ => resp(404, &[("content-type", "text/plain")], "not found"),
    });
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(eval(&mut out, "window.r"), "https://a.test/two,https://a.test/three|1|true|4");
}

/// 폼 제출(POST)의 `Origin` 헤더는 제출한 문서의 origin이다(Fetch "append a request `Origin` header": request origin은 탐색을 시작한 문서).
/// 도착할 문서의 origin을 싣던 때는 다른 origin으로 가는 제출이 마치 그 서버 자신이 보낸 것처럼 보였다.
#[test]
fn a_cross_origin_form_post_carries_the_submitting_documents_origin() {
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => page("<form action='https://b.test/submit' method=post><input name=q value=1></form><script>document.forms[0].submit();</script>"),
        "https://b.test/submit" => page("<p id=done>posted</p>"),
        _ => resp(404, &[("content-type", "text/plain")], "not found"),
    });
    let out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(out.url.as_str(), "https://b.test/submit");
    let posts = site.find("POST", "/submit");
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].header("origin"), Some("https://a.test"), "the Origin is the submitting document's, not the destination's");
}

/// 제출한 문서의 referrer policy가 `Origin`을 정한다: same-origin이면 다른 origin으로 가는 제출은 `null`, no-referrer도 `null`이다
/// (Fetch "append a request `Origin` header": no-referrer는 serializedOrigin을 `null`로 바꾼 뒤 붙인다. 헤더를 빼지 않는다).
#[test]
fn a_form_post_follows_the_submitting_documents_referrer_policy() {
    let form = "<form action='https://b.test/submit' method=post><input name=q value=1></form><script>document.forms[0].submit();</script>";
    for (policy, expected) in [("same-origin", Some("null")), ("no-referrer", Some("null")), ("origin", Some("https://a.test"))] {
        let doc = format!("<meta name=referrer content={policy}>{form}");
        let site = Site::new(move |req| match req.url.as_str() {
            "https://a.test/" => page(&doc),
            "https://b.test/submit" => page("<p>posted</p>"),
            _ => resp(404, &[("content-type", "text/plain")], "not found"),
        });
        ok(run_read(&site, &format!("{A}/")));
        assert_eq!(site.find("POST", "/submit")[0].header("origin"), expected, "policy {policy}");
    }
    // 응답 헤더 `Referrer-Policy`도 같다
    let site = Site::new(|req| match req.url.as_str() {
        "https://a.test/" => match page("<form action='https://b.test/submit' method=post></form><script>document.forms[0].submit();</script>") {
            Reply::Ok(mut p, d) => {
                p.headers.push(("referrer-policy".into(), "same-origin".into()));
                Reply::Ok(p, d)
            }
            r => r,
        },
        _ => page("<p>posted</p>"),
    });
    ok(run_read(&site, &format!("{A}/")));
    assert_eq!(site.find("POST", "/submit")[0].header("origin"), Some("null"));
}

#[test]
fn navigating_to_the_current_url_replaces_the_entry() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<script>location.href='/x';</script>"))),
        ("/x", Box::new(|| page("<script>if (!sessionStorage.getItem('n')) { sessionStorage.setItem('n','1'); location.assign(location.href); } else { sessionStorage.setItem('len', String(history.length)); }</script>"))),
    ]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    // 주소가 같은 이동은 새 항목을 만들지 않는다(HTML navigate: history handling이 auto일 때 replace): [/, /x] 그대로 둘이다
    assert_eq!(out.completion.navigations, 2);
    assert_eq!(eval(&mut out, "sessionStorage.getItem('len')"), "2");
}

#[test]
fn the_main_document_is_followed_through_redirects_and_its_failures_fail_the_read() {
    let site = Site::routes(vec![
        ("/", Box::new(|| redirect(302, "/landing"))),
        ("/landing", Box::new(|| page("<p>landed</p>"))),
        ("/gone", Box::new(|| resp(404, &[("content-type", "text/html")], "<!doctype html><title>nope</title><p>missing</p>"))),
        ("/pdf", Box::new(|| resp(200, &[("content-type", "application/pdf")], "%PDF-1.4"))),
        ("/plain", Box::new(|| text("a < b\nline two"))),
        ("/down", Box::new(|| blocked("connection refused"))),
    ]);
    let out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!((out.status, out.url.as_str()), (200, "https://a.test/landing"));
    // 결과의 형식은 매개변수 없는 소문자 MIME이다("text/html; charset=utf-8"이 아니라)
    assert_eq!(out.content_type, "text/html");
    // 상태 코드가 404여도 본문은 문서로 읽는다(상태는 그대로 알린다)
    let out = ok(run_read(&site, &format!("{A}/gone")));
    assert_eq!(out.status, 404);
    // 읽을 수 없는 형식, 연결 실패는 읽기를 실패시킨다
    assert!(matches!(run_read(&site, &format!("{A}/pdf")), Err(ReadError::NotReadable { .. })));
    assert!(matches!(run_read(&site, &format!("{A}/down")), Err(ReadError::Navigation(_))));
    // text/plain은 pre 하나를 가진 문서가 되고 글자는 마크업으로 읽히지 않는다
    let mut out = ok(run_read(&site, &format!("{A}/plain")));
    assert_eq!(eval(&mut out, "document.querySelector('pre').textContent"), "a < b\nline two");
}

/// 본문이 없는 오류 상태(빈 429·403·503)는 빈 문서로 성공하지 않고 상태 코드를 밝힌 탐색 실패가 된다(Chromium의 ERR_HTTP_RESPONSE_CODE_FAILURE).
/// 본문이 있는 오류 상태와 본문 없는 성공 상태는 전처럼 문서로 읽는다.
#[test]
fn an_error_status_with_an_empty_body_fails_the_read_and_names_the_status() {
    let site = Site::routes(vec![
        ("/limited", Box::new(|| resp(429, &[("retry-after", "30")], ""))),
        ("/waf", Box::new(|| resp(403, &[("content-type", "text/html")], ""))),
        ("/to-limited", Box::new(|| page("<script>location.href='/limited';</script>"))),
        ("/oops", Box::new(|| resp(500, &[("content-type", "text/html")], "<!doctype html><title>err</title><p>server error page</p>"))),
        ("/empty-ok", Box::new(|| resp(204, &[], ""))),
    ]);
    for (path, status) in [("/limited", "429"), ("/waf", "403"), ("/to-limited", "429")] {
        match run_read(&site, &format!("{A}{path}")) {
            Err(ReadError::Navigation(m)) => assert!(m.contains(&format!("HTTP {status}")) && m.contains("empty body") && m.contains("/limited") == (status == "429"), "{path}: {m}"),
            Err(e) => panic!("{path}: expected a navigation failure, got {e:?}"),
            Ok(o) => panic!("{path}: an empty HTTP {} was reported as a readable page", o.status),
        }
    }
    let mut out = ok(run_read(&site, &format!("{A}/oops")));
    assert_eq!(out.status, 500);
    let ex = out.extract(&tabripple_read_session::ExtractOptions { max_chars: 1000, snapshot: false, snapshot_max_bytes: 0 });
    assert!(ex.text.text.contains("server error page"), "{}", ex.text.text);
    assert_eq!(ok(run_read(&site, &format!("{A}/empty-ok"))).status, 204);
}

/// 탐색 기한 안에 load에 이르지 못한 문서는 덜 불러온 본문을 성공으로 내지 않고 탐색 실패가 된다(호출자가 브라우저 탭으로 다시 읽을 수 있게).
#[test]
fn a_document_that_does_not_finish_loading_before_the_deadline_fails_the_read() {
    let site = Site::routes(vec![
        ("/", Box::new(|| page("<p>partial text that arrived early</p><script src=/stuck.js></script><p>rest</p>"))),
        ("/stuck.js", Box::new(|| slow(js("document.title='late';"), 1_500))),
        ("/fine", Box::new(|| page("<p>whole</p><script src=/quick.js></script>"))),
        ("/quick.js", Box::new(|| slow(js("document.title='quick';"), 20))),
    ]);
    let short = |path: &str| tabripple_read_session::ReadJob {
        url: url::Url::parse(&format!("{A}{path}")).unwrap(),
        timeout: std::time::Duration::from_millis(300),
        settle: std::time::Duration::from_millis(200),
    };
    match common::block_on(tabripple_read_session::read(short("/"), port(&site), real_cfg())) {
        Err(ReadError::Navigation(m)) => assert!(m.contains("300 ms") && m.contains("deadline"), "{m}"),
        Err(e) => panic!("expected a navigation failure, got {e:?}"),
        Ok(o) => panic!("an unfinished page was reported as a success (load_fired={})", o.completion.load_fired),
    }
    // 기한 안에 load까지 간 문서는 그대로 성공한다
    let out = ok(common::block_on(tabripple_read_session::read(short("/fine"), port(&site), real_cfg())));
    assert!(out.completion.load_fired);
}

/// window.navigation(HTML 7.7)이 있어야 사이트가 이 API의 폴리필을 켜지 않는다. 항목 목록은 history와 함께 움직인다.
#[test]
fn window_navigation_exposes_entries_that_follow_history() {
    let site = Site::routes(vec![("/", Box::new(|| page("<script>\
        window.r = [];\
        const n = window.navigation;\
        const first = n.currentEntry;\
        r.push(typeof n, n instanceof EventTarget, n.entries().length, n.currentEntry.index, n.canGoBack, n.canGoForward, n.transition === null);\
        history.pushState({a: 1}, '', '/p1');\
        r.push(n.entries().length, n.currentEntry.index, n.currentEntry.url, n.canGoBack, n.currentEntry.key !== first.key, first.index);\
        const key = n.currentEntry.key, id = n.currentEntry.id;\
        history.replaceState({a: 2}, '', '/p2');\
        r.push(n.currentEntry.key === key, n.currentEntry.id !== id, n.currentEntry.url, n.entries().length);\
        n.updateCurrentEntry({state: {s: 7}});\
        r.push(n.currentEntry.getState().s, n.currentEntry === n.currentEntry);\
        r.push(typeof Navigation, typeof NavigationHistoryEntry, n.currentEntry instanceof NavigationHistoryEntry);\
        window.back = n.forward().committed.then(() => 'resolved', (e) => e.name);\
        </script>")))]);
    let mut out = ok(run_read(&site, &format!("{A}/")));
    assert_eq!(
        eval(&mut out, "r.join()"),
        "object,true,1,0,false,false,true,2,1,https://a.test/p1,true,true,0,true,true,https://a.test/p2,2,7,true,function,function,true"
    );
    // 앞으로 갈 항목이 없으면 InvalidStateError로 거부된다
    assert_eq!(eval(&mut out, "typeof window.back"), "object");
}
