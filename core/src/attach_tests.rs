//! 탭에 세션을 붙이다 실패한 경우의 시험. 가짜 브라우저(`fakebrowser`)에서 도구를 심는 호출이 한 번 실패하게 해 두고,
//! 그 탭이 영영 "붙지 않은 탭"(창 번호 0, 동결 대상에서 조용히 빠짐)으로 남지 않고 다시 붙는지 본다.
use crate::controller::Controller;
use crate::fakebrowser::{FakeBrowser, Reply};
use crate::page_server::{FETCH_BASE, FetchServer};
use crate::settings::Settings;
use crate::util;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

async fn start(fb_setup: impl FnOnce(&FakeBrowser)) -> (FakeBrowser, Controller) {
    start_with(fb_setup, Vec::new()).await
}

async fn start_with(fb_setup: impl FnOnce(&FakeBrowser), page_scripts: Vec<String>) -> (FakeBrowser, Controller) {
    let (fb, link) = FakeBrowser::new();
    fb_setup(&fb);
    let data = std::env::temp_dir().join(format!("trcore-attach-{}-{}", std::process::id(), util::new_id()));
    std::fs::create_dir_all(&data).unwrap();
    let s = Settings { data_dir: data, auto: false, grace_ms: 0, tick_ms: 50, dwell_revive_ms: 0, page_scripts, ..Settings::default() };
    let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
    (fb, ctl)
}

async fn until(f: impl Fn() -> bool, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// 도구를 심는 첫 `Page.enable`이 실패한 탭: 예전에는 `attaching`에 남은 채 다시 붙이지 않아 영영 붙지 않은 탭(창 번호 0)이었다.
/// 지금은 붙지 못한 탭을 점점 길게 쉬며 다시 붙인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_whose_first_attach_failed_is_attached_again() {
    let fails = Arc::new(AtomicUsize::new(0));
    let f = fails.clone();
    let (_fb, ctl) = start(move |fb| {
        fb.add_page("T1", "https://a.example/", "A");
        fb.set_window("T1", 7);
        // 이 탭의 첫 `Page.enable`을 실패시킨다(렌더러가 바쁘거나 막 바뀌어 답하지 못한 경우)
        fb.set_hook(move |r| {
            if r.method == "Page.enable" && f.fetch_add(1, Ordering::SeqCst) == 0 {
                return Some(Reply::Err("Session with given id not found".into()));
            }
            None
        });
    })
    .await;
    let me = ctl.clone();
    assert!(
        until(move || me.list_tabs().iter().any(|t| t.id == "T1" && t.attached && t.window_id == 7), 10).await,
        "the tab stayed unattached after a failed first attach: {:?} (Page.enable calls: {})",
        ctl.list_tabs(),
        fails.load(Ordering::SeqCst)
    );
    assert!(fails.load(Ordering::SeqCst) >= 2, "the retry did not run");
}

/// A process swap can make the second history read fail after the first one succeeded.
/// If the user goes Back again during the swap, replace only the newly current entry.
#[tokio::test]
async fn a_restore_after_a_process_swap_rechecks_the_current_history_entry() {
    use crate::frozen_url::{at_zoom, build_lazy};
    use serde_json::json;

    let (fb, ctl) = start(|fb| fb.add_page("T1", "https://example.test/", "")).await;
    assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "T1" && t.attached), 5).await);
    ctl.0.st.lock().unwrap().history_dirty.remove("T1");
    let homes = ["older", "newer"].map(|id| build_lazy(FETCH_BASE, id, "https://example.test/", id));
    let zoom = homes.clone().map(|url| at_zoom(FETCH_BASE, &url, Some(100)));
    let expected = (zoom[0].clone(), homes[0].clone());
    let reads = AtomicUsize::new(0);
    fb.set_hook(move |r| {
        if r.method == "Page.getNavigationHistory" {
            let n = reads.fetch_add(1, Ordering::SeqCst);
            if n == 1 { return Some(Reply::Err("Not attached to an active page".into())); }
            return Some(Reply::Ok(json!({"entries":[{"id":1,"url":zoom[0]},{"id":2,"url":zoom[1]}], "currentIndex": usize::from(n == 0)})));
        }
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|s| s.contains("performance.getEntriesByType('navigation')")) {
            let href = &zoom[usize::from(reads.load(Ordering::SeqCst) == 1)];
            return Some(Reply::Ok(json!({"result":{"value":{"href":href,"doc":href}}})));
        }
        None
    });
    ctl.0.load_in_place_entry("T1").await;
    let replacements: Vec<_> = fb.calls("Runtime.evaluate").into_iter().filter_map(|r| {
        let expr = r.params["expression"].as_str()?;
        expr.contains("location.replace(to)").then(|| expr.to_owned())
    }).collect();
    assert_eq!(replacements.len(), 1, "must replace exactly one history entry");
    assert!(replacements[0].ends_with(&format!("({},{})", json!(expected.0), json!(expected.1))), "must replace the current entry on its default host");
}

/// 앱의 추가 문서 스크립트(`Settings::page_scripts`)는 탭마다 최상위 세션에 격리 세계로, 이미 열린 문서에도 돌게(`runImmediately`) 심긴다.
/// 하나를 심지 못해도 탭은 그대로 붙는다(동결·입력 확인 도구는 이 스크립트와 상관없다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_scripts_are_planted_in_every_tab_and_a_failed_one_does_not_block_attaching() {
    const OURS: &str = "/*tr-page-script*/void 0";
    const BROKEN: &str = "/*tr-broken*/void 0";
    let (fb, ctl) = start_with(
        |fb| {
            fb.add_page("T1", "https://a.example/", "A");
            fb.add_page("T2", "chrome://settings/", "Settings");
            fb.set_hook(|r| {
                if r.method == "Page.addScriptToEvaluateOnNewDocument" && r.params["source"] == BROKEN {
                    return Some(Reply::Err("cannot plant".into()));
                }
                None
            });
        },
        vec![BROKEN.to_string(), OURS.to_string()],
    )
    .await;
    let me = ctl.clone();
    assert!(until(move || ["T1", "T2"].iter().all(|id| me.list_tabs().iter().any(|t| t.id == *id && t.attached)), 10).await, "{:?}", ctl.list_tabs());
    let planted: Vec<_> = fb.calls("Page.addScriptToEvaluateOnNewDocument").into_iter().filter(|q| q.params["source"] == OURS).collect();
    let mut targets: Vec<String> = planted.iter().filter_map(|q| q.session.as_deref().and_then(|s| fb.target_of(s))).collect();
    targets.sort();
    targets.dedup();
    assert_eq!(targets, vec!["T1", "T2"], "planted once per tab session");
    for q in &planted {
        assert_eq!(q.params["worldName"], crate::js::WORLD, "isolated world only");
        assert_eq!(q.params["runImmediately"], true, "also runs in the document that is already open");
    }
    // 설정 사본에는 실리지 않는다(주기마다 복사되는 값에 큰 글을 싣지 않는다)
    assert!(ctl.settings().page_scripts.is_empty());
}

/// 개발자 도구 화면(`devtools://`)에는 도구를 심지 않는다: 직접 붙이지도 다시 붙여 보지도 않고, 자동 붙이기로 멈춘 채 붙어 오면 출발만 시킨다.
/// 표에는 남아 도구가 보는 탭을 지킨다. 예전에는 입력 추적 도구가 개발자 도구 안의 누름마다 수만 개의 노드를 훑어 개발자 도구가 굼떴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn devtools_screens_are_listed_but_never_tooled() {
    use serde_json::json;
    const DT: &str = "devtools://devtools/bundled/devtools_app.html?remoteBase=x&targetType=tab&can_dock=true";
    let (fb, ctl) = start(|fb| {
        fb.add_page("T1", "https://a.example/", "A");
        fb.add_page("D1", DT, "DevTools");
    })
    .await;
    assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "T1" && t.attached), 5).await);
    // 제품의 브라우저 수준 자동 붙이기처럼 멈춘 채 붙어 온 개발자 도구 화면
    fb.emit(None, "Target.attachedToTarget", json!({ "sessionId": "DS", "waitingForDebugger": true,
        "targetInfo": { "targetId": "D1", "type": "page", "title": "DevTools", "url": DT, "attached": true } }));
    assert!(until(|| fb.calls("Runtime.runIfWaitingForDebugger").iter().any(|q| q.session.as_deref() == Some("DS")), 5).await, "a paused DevTools screen must be resumed");
    // 다시 붙여 보는 주기(`retry_attach`)가 여러 번 돌 시간
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!fb.calls("Target.attachToTarget").iter().any(|q| q.params["targetId"] == "D1"), "the controller attached to the DevTools screen itself");
    let tooling = ["Page.enable", "Network.enable", "Runtime.addBinding", "Page.addScriptToEvaluateOnNewDocument", "Target.setAutoAttach"];
    let sent: Vec<String> = tooling.iter().flat_map(|m| fb.calls(m)).filter(|q| q.session.as_deref() == Some("DS")).map(|q| q.method).collect();
    assert!(sent.is_empty(), "tooling reached the DevTools screen: {sent:?}");
    assert!(ctl.list_tabs().iter().any(|t| t.id == "D1" && !t.attached), "the DevTools screen stays in the table: {:?}", ctl.list_tabs());
}
