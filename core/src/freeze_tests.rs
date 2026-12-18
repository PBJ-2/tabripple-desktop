//! 동결의 확인·교체 흐름 시험. 가짜 브라우저(`fakebrowser`) 위에서 컨트롤러를 돌려, 확인하지 못한 소리·캡처의 한도 시간과
//! 교체가 띄운 이탈 확인 창을 닫는 흐름을 정해진 순서로 재현한다.
use crate::controller::{Controller, Inner};
use crate::fakebrowser::{FakeBrowser, Reply};
use crate::freeze::FreezeOutcome;
use crate::page::Guard;
use crate::page_server::{FETCH_BASE, FetchServer};
use crate::policy::Skip;
use crate::settings::Settings;
use crate::util;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Rig {
    fb: FakeBrowser,
    ctl: Controller,
}

impl Rig {
    /// `(대상 id, 주소)` 탭들을 가진 가짜 브라우저에 컨트롤러를 붙인다. 주기 작업은 끈다. 탭은 모두 숨겨진 것으로 둔다.
    async fn new(tabs: &[(&str, &str)]) -> Rig {
        let (fb, link) = FakeBrowser::new();
        for (id, url) in tabs {
            fb.add_page(id, url, "title");
        }
        let data = std::env::temp_dir().join(format!("trcore-freeze-{}-{}", std::process::id(), util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = Settings { data_dir: data, auto: false, grace_ms: 0, live_recent: 0, recent_hold_ms: 0, tick_ms: 600_000, dwell_revive_ms: 0, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let rig = Rig { fb, ctl };
        for (id, _) in tabs {
            let id = id.to_string();
            assert!(rig.until(|| rig.ctl.list_tabs().iter().any(|t| t.id == id && t.attached)).await, "tab {id} did not attach");
        }
        {
            let mut st = rig.ctl.0.st.lock().unwrap();
            for (id, _) in tabs {
                st.tabs.get_mut(id).unwrap().visible = false;
            }
        }
        rig
    }

    fn inner(&self) -> Arc<Inner> {
        self.ctl.0.clone()
    }

    async fn until(&self, f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        f()
    }
}

/// 확인하지 못한 소리·캡처의 한도 시간(`uncertain_ms`)은 캡처까지 깨끗하게 확인됐을 때만 처음부터 센다.
/// 예전에는 캡처를 보지 않는 중간 확인이 깨끗하다며 세던 시간을 지웠고, 교체 직전 확인이 알 수 없음을 보고 한도를 처음부터 다시 세어
/// 한도가 지날 때마다 캡처하고 지우기를 끝없이 되풀이했다(구글 시트 탭이 140분 넘게 얼지 않았다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_uncertainty_limit_is_not_restarted_by_a_check_that_skipped_capture() {
    let rig = Rig::new(&[("A", "https://sheets.test/d/1")]).await;
    let inner = rig.inner();
    rig.ctl.tune(|t| t.uncertain_ms = 150);
    // 엔진이 캡처 요청을 알려 주고 이 탭은 요청한 적이 없다: 한도가 지날 수 있다
    rig.ctl.set_capture_signal(true);
    let unknown = Guard { uncertain: true, ..Guard::default() };
    let clean = Guard::default();
    // 첫 확인(캡처까지): 알 수 없다. 한도 안이라 막는다
    assert!(inner.uncertain_verdict("A", true, &unknown), "unknown capture blocks within the limit");
    tokio::time::sleep(Duration::from_millis(200)).await;
    // 한도가 지났다: 캡처까지 본 확인이 통과시킨다
    assert!(!inner.uncertain_verdict("A", true, &unknown), "past the limit the guard lets the freeze go on");
    // 캡처하는 사이의 확인은 캡처를 보지 않는다: 깨끗해도 세던 시간을 지우지 않는다
    assert!(!inner.uncertain_verdict("A", false, &clean));
    // 그래서 교체 직전 확인이 여전히 알 수 없음을 봐도 한도를 처음부터 세지 않고 통과시킨다
    assert!(!inner.uncertain_blocks("A"), "the replace-time check restarted the uncertainty limit");
    // 입력 중이라 힙을 훑지 않은 확인도 캡처를 확인한 것이 아니다
    assert!(!inner.uncertain_verdict("A", true, &Guard { dirty: true, ..Guard::default() }));
    assert!(!inner.uncertain_blocks("A"));
    // 캡처까지 깨끗하게 확인되면 지운다: 그 뒤 다시 알 수 없게 되면 처음부터 센다
    assert!(!inner.uncertain_verdict("A", true, &clean));
    assert!(inner.uncertain_blocks("A"), "a clean capture check should restart the limit for a new unknown");
}

/// 캡처를 확인하지 못한 채 한도 시간이 지나도, 캡처가 꺼져 있다는 것을 따로 알 때만 얼린다. 엔진이 캡처 요청을 알려 주지 않거나,
/// 이 탭이 카메라·마이크·화면 공유를 요청한 적이 있으면(트랙만 쥐고 녹음하는 탭) 계속 막는다. 엔진이 캡처 중이라고 알리면 교체 직전에도 막는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_capture_freezes_after_the_limit_only_when_capture_is_known_off() {
    let rig = Rig::new(&[("A", "https://rec.test/studio"), ("B", "https://docs.test/d/1")]).await;
    let inner = rig.inner();
    rig.ctl.tune(|t| t.uncertain_ms = 100);
    assert!(inner.uncertain_blocks("A") && inner.uncertain_blocks("B"), "within the limit");
    tokio::time::sleep(Duration::from_millis(150)).await;
    // 엔진이 알려 주지 않는다: 어느 탭의 캡처도 꺼져 있다고 모른다
    assert!(inner.uncertain_blocks("A") && inner.uncertain_blocks("B"), "the limit ran out without an independent capture signal");
    rig.ctl.set_capture_signal(true);
    rig.ctl.note_capture_request("A");
    assert!(inner.uncertain_blocks("A"), "a tab that asked for the microphone was frozen on an unknown capture check");
    assert!(!inner.uncertain_blocks("B"), "a tab that never asked for capture stays blocked past the limit");
    // 엔진이 어느 탭의 요청인지 아직 모른다(신호를 믿을 수 없다): 다시 막는다
    rig.ctl.set_capture_signal(false);
    assert!(inner.uncertain_blocks("B"));
    rig.ctl.set_capture_signal(true);
    // 캡처 중이라는 알림은 교체 직전에도 막는다
    rig.ctl.set_capturing("B", true);
    assert!(inner.uncertain_blocks("B"), "a capturing tab is not known to be off");
    let session = inner.session_of("B").unwrap();
    let r = inner.replace_with("B", &session, "https://docs.test/d/1", &format!("{FETCH_BASE}zz/view"), 0, inner.media_asks("B"), false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::Capturing)))), "{r:?}");
    assert!(rig.fb.calls("Runtime.evaluate").iter().all(|c| !c.params["expression"].as_str().unwrap_or("").contains("zz/view")), "the replace was sent");
    // 닫힌 탭의 요청은 잊는다
    rig.ctl.0.on_target_gone("A");
    assert!(!inner.st.lock().unwrap().capture_requests.contains_key("A"));
}

/// 저장된 마이크 허용이 있는 탭은 요청하자마자 녹음을 시작한다. 교체 직전의 마지막 확인이 그 프레임을 지나간 뒤(다른 프레임을 훑거나 실행 문맥을 기다리는 사이)
/// 요청하면 그 확인은 스트림을 보지 못한다: 엔진의 요청 알림으로 알아보고 교체하지 않는다. 예전에는 캡처 중이라는 알림만 봐서 그대로 교체해 막 시작된 녹음이 끊겼다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_request_after_the_last_scan_stops_the_replace() {
    let rig = Rig::new(&[("A", "https://meet.test/room")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    let to = format!("{FETCH_BASE}zz/view");
    let asks0 = inner.media_asks("A");
    let ctl = rig.ctl.clone();
    rig.fb.set_hook(move |r| {
        // 교체 명령을 보내기 전 실행 문맥을 기다리는 사이 마이크를 요청한다(캡처 중이라는 알림은 아직 오지 않았다)
        if r.method == "Page.createIsolatedWorld" {
            ctl.note_capture_request("A");
        }
        None
    });
    let r = inner.replace_with("A", &session, "https://meet.test/room", &to, 0, asks0, false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::Media)))), "{r:?}");
    let sent = || rig.fb.calls("Runtime.evaluate").iter().any(|c| c.params["expression"].as_str().unwrap_or("").contains("zz/view"));
    assert!(!sent(), "the replace was sent after the tab asked for the microphone");
    // 다음 동결도 방금 요청한 탭은 캡처 중이라는 알림이 오기 전이라도 캡처 중으로 본다
    rig.fb.set_hook(|_| None);
    let r = inner.replace_with("A", &session, "https://meet.test/room", &to, 0, inner.media_asks("A"), false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::Capturing)))), "{r:?}");
    assert!(!sent());
    // 요청한 지 오래된 탭은 다시 얼릴 수 있다(캡처 중이면 엔진이 알린다)
    inner.st.lock().unwrap().capture_requests.get_mut("A").unwrap().last = 0;
    let to2 = to.clone();
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("zz/view")) {
            return Some(Reply::Ok(json!({ "result": { "type": "string", "value": "ok" } })));
        }
        if r.method == "Target.getTargetInfo" {
            return Some(Reply::Ok(json!({ "targetInfo": { "targetId": "A", "url": to2 } })));
        }
        None
    });
    let r = inner.replace_with("A", &session, "https://meet.test/room", &to, 0, inner.media_asks("A"), false, false).await;
    assert!(r.is_ok(), "{r:?}");
}

/// 교체 직전 확인을 지난 뒤 새 복사본 문서에 걸 스크립트(`js::SWAP_IN`)의 등록 답을 기다리는 사이 큰 업로드가 시작되면 교체 명령을 보내지 않는다(`Skip::Transfer`).
/// 예전에는 명령을 보내기 직전의 확인(`give_up`)이 전송을 보지 않아 막 시작된 업로드가 교체로 끊겼다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_that_starts_while_the_swap_script_registers_stops_the_replace() {
    let rig = Rig::new(&[("A", "https://drive.test/upload")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    let to = format!("{FETCH_BASE}zz/view");
    let i2 = inner.clone();
    let swap_script = |r: &crate::fakebrowser::Req| r.method == "Page.addScriptToEvaluateOnNewDocument" && r.params["source"].as_str().is_some_and(|s| s.contains("zz/view"));
    rig.fb.set_hook(move |r| {
        if swap_script(r) {
            let mut st = i2.st.lock().unwrap();
            let t = st.transfers.entry("A".into()).or_default();
            t.will_be_sent("up", "XHR", "POST", true, util::now_ms());
            t.body_len("up", 1 << 30);
        }
        None
    });
    assert!(!inner.transfers_busy("A"), "the upload started before the replace checks");
    let swap = crate::freeze::Swap { x: 0, y: 1200, img: None };
    let r = inner.replace_with_swap("A", &session, "https://drive.test/upload", &to, 0, inner.media_asks("A"), false, false, Some(swap)).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::Transfer)))), "{r:?}");
    assert_eq!(rig.fb.calls("Page.addScriptToEvaluateOnNewDocument").iter().filter(|c| swap_script(c)).count(), 1, "the swap script was not registered");
    assert!(
        rig.fb.calls("Runtime.evaluate").iter().all(|c| !c.params["expression"].as_str().unwrap_or("").contains("zz/view")),
        "the replace was sent while an upload was running"
    );
}

/// 교체가 끝난 뒤 새 문서 스크립트(`js::SWAP_IN`)를 거두는 답이 늦어도 교체는 곧바로 끝난 것으로 돌아온다(거두기는 기다리지 않고 보내기만 한다).
/// 예전에는 그 답을 동결의 제한 시간 안에서 기다려, 답이 늦으면 이미 복사본으로 바뀐 탭의 동결이 시간 초과로 보고되고 HTML 복사본 재료도 버려졌다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_reply_to_removing_the_swap_script_does_not_hold_the_replace() {
    let rig = Rig::new(&[("A", "https://news.test/a")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    let to = format!("{FETCH_BASE}zz/view");
    let to2 = to.clone();
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("zz/view")) {
            return Some(Reply::Ok(json!({ "result": { "type": "string", "value": "ok" } })));
        }
        if r.method == "Target.getTargetInfo" {
            return Some(Reply::Ok(json!({ "targetInfo": { "targetId": "A", "url": to2 } })));
        }
        // 거두기의 답이 오지 않는다
        if r.method == "Page.removeScriptToEvaluateOnNewDocument" {
            return Some(Reply::Pending);
        }
        None
    });
    let swap = crate::freeze::Swap { x: 0, y: 1200, img: Some((vec![0xFF, 0xD8, 0xFF], 1000.0, 800.0)) };
    let t0 = Instant::now();
    let run = inner.replace_with_swap("A", &session, "https://news.test/a", &to, 0, inner.media_asks("A"), false, false, Some(swap));
    let r = tokio::time::timeout(Duration::from_secs(3), run).await;
    assert!(matches!(r, Ok(Ok(()))), "the replace waited for the removal reply: {r:?} after {:?}", t0.elapsed());
    assert!(rig.until(|| rig.fb.calls("Page.removeScriptToEvaluateOnNewDocument").len() == 1).await, "the swap script was not removed");
}

/// 검사를 빠져나간 처리기가 교체 때 이탈 확인 창을 띄우면(교체 명령이 답하지 않는다) 한도 시간 뒤 "머물기"로 닫고 탭을 그대로 둔다.
/// 그 "머물기"는 종료 취소로 읽히지 않게 먼저 종료 확인 목록에서 뺀다. 앱이 끝나는 중이면 닫지 않는다: 그 창은 끝내기가 사용자에게 보이고 센다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leave_prompt_raised_by_the_replace_is_dismissed_with_stay() {
    let rig = Rig::new(&[("A", "https://mail.test/compose")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    let to = format!("{FETCH_BASE}zz/view");
    let (fb, sess) = (rig.fb.clone(), session.clone());
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("zz/view")) {
            // 교체 명령: 페이지가 떠나기를 묻는다. 창이 닫힐 때까지 명령은 답하지 않는다
            fb.emit(Some(&sess), "Page.javascriptDialogOpening", json!({ "url": "https://mail.test/compose", "message": "", "type": "beforeunload", "hasBrowserHandler": true }));
            return Some(Reply::Pending);
        }
        if r.method == "Page.handleJavaScriptDialog" {
            fb.emit(Some(&sess), "Page.javascriptDialogClosed", json!({ "result": false, "userInput": "" }));
            return Some(Reply::Ok(json!({})));
        }
        None
    });
    let r = inner.replace_with("A", &session, "https://mail.test/compose", &to, 0, inner.media_asks("A"), false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::BeforeUnload)))), "{r:?}");
    let stays = rig.fb.calls("Page.handleJavaScriptDialog");
    assert!(stays.len() == 1 && stays[0].params["accept"] == json!(false), "answered {stays:?}");
    assert!(rig.until(|| inner.st.lock().unwrap().dialogs.is_empty()).await, "the dialog stayed recorded as open");
    assert!(inner.st.lock().unwrap().unload_dialogs.is_empty(), "the freeze's own prompt stayed on the quit prompt list");
    // 창이 떠 있는 사이 앱이 끝나기 시작했다: 한도가 지나도 창을 사용자에게 맡긴다
    let (fb, ctl, sess) = (rig.fb.clone(), rig.ctl.clone(), session.clone());
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("zz/view")) {
            fb.emit(Some(&sess), "Page.javascriptDialogOpening", json!({ "url": "https://mail.test/compose", "message": "", "type": "beforeunload", "hasBrowserHandler": true }));
            ctl.quit_pending(true);
            return Some(Reply::Pending);
        }
        None
    });
    let r = inner.replace_with("A", &session, "https://mail.test/compose", &to, 0, inner.media_asks("A"), false, false).await;
    assert!(matches!(r, Err(Err(_))), "{r:?}");
    assert_eq!(rig.fb.calls("Page.handleJavaScriptDialog").len(), 1, "a prompt was answered for the user while quitting");
}

/// 앱은 Cmd+Q를 받은 순간 끝내기가 시작됐다고 알린다(`quit_pending`). 세션을 닫는 `begin_quit`은 마지막 저장 앞의 새로 읽기(최대 2초) 뒤라서,
/// 그 사이에도 동결은 교체 명령을 보내지 않는다(보내면 그 이동이 띄운 확인 창이 끝내기의 것과 섞인다). 그 사이 뜬 확인 창은 끝내기의 것으로 적는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quit_that_has_started_stops_the_replace_before_the_session_closes() {
    let rig = Rig::new(&[("A", "https://mail.test/compose")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    let to = format!("{FETCH_BASE}zz/view");
    rig.ctl.quit_pending(true);
    assert!(!rig.ctl.is_shutting_down(), "the session is not closed yet");
    // 코어의 이벤트 처리는 대신 답하지 않고 끝내기의 확인 창으로 적는다
    rig.fb.emit(Some(&session), "Page.javascriptDialogOpening", json!({ "url": "https://mail.test/compose", "message": "", "type": "beforeunload", "hasBrowserHandler": true }));
    assert!(rig.until(|| inner.st.lock().unwrap().unload_dialogs.contains(&session)).await, "the prompt did not go on the quit prompt list");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rig.fb.calls("Page.handleJavaScriptDialog").is_empty(), "the prompt was answered for the user while quitting");
    {
        let mut st = inner.st.lock().unwrap();
        st.dialogs.clear();
        st.unload_dialogs.clear();
    }
    // 교체 명령도 보내지 않는다
    let sent = Arc::new(AtomicBool::new(false));
    let sent2 = sent.clone();
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("zz/view")) {
            sent2.store(true, Ordering::SeqCst);
            return Some(Reply::Ok(json!({ "result": { "type": "string", "value": "became-active" } })));
        }
        None
    });
    let r = inner.replace_with("A", &session, "https://mail.test/compose", &to, 0, inner.media_asks("A"), false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::Busy)))), "{r:?}");
    assert!(!sent.load(Ordering::SeqCst), "the replace was sent after Cmd+Q");
    // 끝내기가 취소됐다: 다시 보낸다
    rig.ctl.quit_pending(false);
    let r = inner.replace_with("A", &session, "https://mail.test/compose", &to, 0, inner.media_asks("A"), false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::BecameActive)))), "{r:?}");
    assert!(sent.load(Ordering::SeqCst), "the replace was not sent after the quit was cancelled");
}

/// 동결이 자리를 기다리거나 캡처하는 사이에는 탭을 "동결 중"으로 잡았어도(`is_freezing`) 이탈 확인을 가리지 않는다: 그때 사용자가 탭을 닫아 뜬 확인 창은 사용자의 것이다.
/// 교체 명령(`send_replace`의 평가)을 보낸 동안만 `is_freeze_replacing`이 참이고, 끝나면 내려간다. 교체를 보내기 전에 이미 대화 상자가 떠 있으면 교체를 보내지 않고 닫지도 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn is_freeze_replacing_is_true_only_while_replace_eval_is_in_flight() {
    let rig = Rig::new(&[("A", "https://mail.test/compose")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    let to = format!("{FETCH_BASE}zz/view");
    let claim = inner.claim_freeze("A").await;
    assert!(rig.ctl.is_freezing("A"), "the claim did not mark the tab as freezing");
    assert!(!rig.ctl.is_freeze_replacing("A"), "a claimed tab that has not sent the replace counted as replacing");
    let during = Arc::new(AtomicBool::new(false));
    let (ctl, during2) = (rig.ctl.clone(), during.clone());
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("zz/view")) {
            during2.store(ctl.is_freeze_replacing("A"), Ordering::SeqCst);
            return Some(Reply::Ok(json!({ "result": { "type": "string", "value": "became-active" } })));
        }
        None
    });
    let r = inner.replace_with("A", &session, "https://mail.test/compose", &to, 0, inner.media_asks("A"), false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::BecameActive)))), "{r:?}");
    assert!(during.load(Ordering::SeqCst), "the tab was not marked as replacing while the replace eval ran");
    assert!(!rig.ctl.is_freeze_replacing("A"), "the replacing mark stayed after the replace returned");
    assert!(rig.ctl.is_freezing("A"), "the claim should still be held");

    // 교체를 보내기 전에 이미 대화 상자가 떠 있다(사용자의 것): 교체를 보내지 않고, 표지도 올리지 않고, 닫지도 않는다
    let sent = Arc::new(AtomicBool::new(false));
    let (ctl, sent2) = (rig.ctl.clone(), sent.clone());
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("zz/view")) {
            sent2.store(true, Ordering::SeqCst);
            assert!(!ctl.is_freeze_replacing("A"));
            return Some(Reply::Ok(json!({ "result": { "type": "string", "value": "ok" } })));
        }
        None
    });
    inner.st.lock().unwrap().dialogs.insert(session.clone());
    let r = inner.replace_with("A", &session, "https://mail.test/compose", &to, 0, inner.media_asks("A"), false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::Dialog)))), "{r:?}");
    assert!(!sent.load(Ordering::SeqCst), "the replace was sent on top of an open dialog");
    assert!(!rig.ctl.is_freeze_replacing("A"));
    assert!(rig.fb.calls("Page.handleJavaScriptDialog").is_empty(), "the user's own dialog was dismissed by the freeze");
    // 교체가 바깥 제한 시간으로 취소되면(`ReplaceGuard::drop`) 열림 알림이 아직 코어에 도착하지 않았더라도 억제한 이탈 확인 창이 고립되지 않도록 뒤에서 "머물기"로 닫는다
    inner.st.lock().unwrap().dialogs.clear();
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("zz/view")) {
            return Some(Reply::Pending);
        }
        None
    });
    let cancelled = tokio::time::timeout(
        Duration::from_millis(120),
        inner.replace_with("A", &session, "https://mail.test/compose", &to, 0, inner.media_asks("A"), false, false),
    )
    .await;
    assert!(cancelled.is_err(), "expected outer deadline timeout");
    assert!(!rig.ctl.is_freeze_replacing("A"), "replacing mark survived outer cancellation");
    assert!(
        rig.until(|| rig.fb.calls("Page.handleJavaScriptDialog").iter().any(|c| c.params["accept"] == json!(false))).await,
        "outer timeout left the freeze-suppressed dialog open before Opening arrived"
    );
    drop(claim);
}

/// 앱이 기본 창을 막고 쥐고 있던 이탈 확인에 "머물기"로 직접 답하면(`forget_suppressed_unload`) 그 닫힘(`result: false`)을 종료 취소로 읽지 않는다.
/// 열림 알림이 이미 처리됐든 아직 오는 중이든 같고, 열림이 오는 중이던 때 적어 둔 무시 표지는 그 열림 하나로 쓰이고 사라져 뒤의 진짜 취소는 여전히 알아챈다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forget_suppressed_unload_prevents_spurious_quit_cancel() {
    let rig = Rig::new(&[("A", "https://mail.test/compose")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    let opening = json!({ "url": "https://mail.test/compose", "message": "", "type": "beforeunload", "hasBrowserHandler": true });
    let closed = json!({ "result": false, "userInput": "" });

    // 열림이 이미 처리됐다
    rig.fb.emit(Some(&session), "Page.javascriptDialogOpening", opening.clone());
    rig.ctl.begin_quit();
    assert!(rig.ctl.is_shutting_down());
    assert!(rig.until(|| rig.ctl.open_unload_prompts() == vec!["A".to_string()]).await, "the prompt did not go on the quit prompt list");
    rig.ctl.forget_suppressed_unload("A");
    assert!(rig.ctl.open_unload_prompts().is_empty(), "the answered prompt is still waited on");
    rig.fb.emit(Some(&session), "Page.javascriptDialogClosed", closed.clone());
    assert!(rig.until(|| inner.st.lock().unwrap().dialogs.is_empty()).await, "the closed event was not handled");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rig.ctl.is_shutting_down(), "the answered stay was read as a quit cancel");
    assert!(inner.st.lock().unwrap().ignore_next_unload_open.is_empty(), "a mark was left although the opening had arrived");

    // 열림이 아직 오는 중이다
    assert!(inner.st.lock().unwrap().tabs.get("A").is_some_and(|t| t.attached));
    rig.ctl.forget_suppressed_unload("A");
    assert!(inner.st.lock().unwrap().ignore_next_unload_open.contains(&session), "the in-flight opening was not marked");
    rig.fb.emit(Some(&session), "Page.javascriptDialogOpening", opening.clone());
    rig.fb.emit(Some(&session), "Page.javascriptDialogClosed", closed.clone());
    assert!(rig.until(|| inner.st.lock().unwrap().ignore_next_unload_open.is_empty()).await, "the ignore mark was not consumed by the opening");
    assert!(rig.until(|| inner.st.lock().unwrap().dialogs.is_empty()).await, "the closed event was not handled");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rig.ctl.is_shutting_down(), "the answered stay was read as a quit cancel");
    assert!(inner.st.lock().unwrap().unload_dialogs.is_empty());
    assert!(rig.ctl.open_unload_prompts().is_empty());

    // `Page.enable`은 끝났지만 아직 `Tab::attached`가 거짓인 구간에서도 무시 표지가 걸린다
    inner.st.lock().unwrap().tabs.get_mut("A").unwrap().attached = false;
    assert!(inner.st.lock().unwrap().page_enabled.contains(&session), "setup_session should record page_enabled");
    rig.ctl.forget_suppressed_unload("A");
    assert!(inner.st.lock().unwrap().ignore_next_unload_open.contains(&session), "the pre-attached in-flight opening was not marked");
    // 열림 알림이 유실된 채 닫힘만 와도 무시 표지는 지워져 다음 진짜 창에 남지 않는다
    rig.fb.emit(Some(&session), "Page.javascriptDialogClosed", closed.clone());
    assert!(rig.until(|| inner.st.lock().unwrap().ignore_next_unload_open.is_empty()).await, "closed did not clear stale ignore mark");
    assert!(rig.ctl.is_shutting_down());
    inner.st.lock().unwrap().tabs.get_mut("A").unwrap().attached = true;

    // 표지는 한 번 쓰이고 사라졌다: 사용자가 진짜로 취소하면 종료가 취소된다
    rig.fb.emit(Some(&session), "Page.javascriptDialogOpening", opening);
    assert!(rig.until(|| rig.ctl.open_unload_prompts() == vec!["A".to_string()]).await, "a real prompt did not go on the quit prompt list");
    rig.fb.emit(Some(&session), "Page.javascriptDialogClosed", closed);
    assert!(rig.until(|| !rig.ctl.is_shutting_down()).await, "a real cancel no longer cancels the quit");
}

/// 알림을 허용한 탭이 숨겨진 채 일하는지(라이브 앱으로 둘지, `focus::notify_active`)는 탭 세션의 GET 조회 밖의 일도 본다: POST로 묻는 조회(GraphQL 읽기)의 응답 본문,
/// 그 탭의 전용 워커와 같은 출처의 공유 워커가 하는 요청·WebSocket 메시지. `keepalive` 비콘은 응답이 와도 아니다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_work_counts_post_reads_and_worker_traffic() {
    let rig = Rig::new(&[("A", "https://mail.test/inbox"), ("B", "https://other.test/")]).await;
    let inner = rig.inner();
    let sess = inner.session_of("A").unwrap();
    {
        let mut st = inner.st.lock().unwrap();
        for id in ["A", "B"] {
            st.tabs.get_mut(id).unwrap().last_active = 0;
        }
    }
    let worked = |id: &str| inner.st.lock().unwrap().hidden_activity.contains_key(id);
    let forget = || inner.st.lock().unwrap().hidden_activity.clear();
    let sent = |s: &str, id: &str, loader: &str| {
        rig.fb.emit(Some(s), "Network.requestWillBeSent", json!({ "requestId": id, "loaderId": loader, "type": "Fetch", "request": { "method": "POST", "hasPostData": true } }));
    };
    let body = |s: &str, id: &str| rig.fb.emit(Some(s), "Network.dataReceived", json!({ "requestId": id, "dataLength": 200, "encodedDataLength": 200 }));
    // `keepalive` 비콘(요청 id를 로더 id로도 쓴다): 응답 본문이 와도 일한 흔적이 아니다
    sent(&sess, "k1", "k1");
    body(&sess, "k1");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!worked("A"), "a keepalive beacon counted as hidden work");
    // POST로 묻는 조회: 응답 본문이 오면 일한 흔적이다
    sent(&sess, "q1", "DOC");
    body(&sess, "q1");
    assert!(rig.until(|| worked("A")).await, "a POST read with a response body was not counted");
    forget();
    // 전용 워커의 WebSocket 메시지
    rig.fb.emit(Some(&sess), "Target.attachedToTarget", json!({ "sessionId": "W1", "targetInfo": { "targetId": "w1", "type": "worker", "url": "https://mail.test/w.js" }, "waitingForDebugger": true }));
    assert!(rig.until(|| inner.st.lock().unwrap().worker_sessions.contains_key("W1")).await, "the dedicated worker was not kept");
    assert!(rig.until(|| rig.fb.calls("Network.enable").iter().any(|c| c.session.as_deref() == Some("W1"))).await);
    assert!(rig.fb.calls("Runtime.runIfWaitingForDebugger").iter().any(|c| c.session.as_deref() == Some("W1")), "the worker was left paused");
    rig.fb.emit(Some("W1"), "Network.webSocketFrameReceived", json!({ "requestId": "ws", "timestamp": 1, "response": { "opcode": 1, "mask": false, "payloadData": "x" } }));
    assert!(rig.until(|| worked("A")).await, "a dedicated worker's WebSocket message was not counted");
    forget();
    // 워커의 POST 조회도
    sent("W1", "q2", "WDOC");
    body("W1", "q2");
    assert!(rig.until(|| worked("A")).await, "a dedicated worker's POST read was not counted");
    forget();
    // 공유 워커에는 붙지 않는다: 직접 붙인 세션이 남아 있으면 크로미움은 다시 시작된 공유 워커를 멈춰 세운다(그 사이트를 다시 열면 공유 워커가 영영 시작하지 못했다)
    for ev in ["Target.targetCreated", "Target.targetInfoChanged"] {
        rig.fb.emit(None, ev, json!({ "targetInfo": { "targetId": "sw1", "type": "shared_worker", "url": "https://mail.test/shared.js", "attached": false } }));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.fb.calls("Target.attachToTarget").iter().all(|c| c.params["targetId"] != json!("sw1")), "attached to the shared worker");
    assert!(!worked("A") && !worked("B"));
    // 떼어진 워커는 잊는다
    rig.fb.emit(None, "Target.detachedFromTarget", json!({ "sessionId": "W1" }));
    assert!(rig.until(|| !inner.st.lock().unwrap().worker_sessions.contains_key("W1")).await);
}

/// 알림을 허용한 탭이 지켜보는 시간 동안 아무 일도 하지 않아 동결을 시작했는데 캡처하는 사이 새 소식을 받았다(WebSocket 메시지 등): 라이브 앱 표시는
/// 주기마다만 맞춰지므로 교체 직전에 다시 맞춰 보고 얼리지 않는다. 예전에는 그대로 교체해 그 메시지가 띄울 알림이 사라졌다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_that_resumes_during_capture_stops_the_replace() {
    let rig = Rig::new(&[("A", "https://mail.test/inbox")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    rig.ctl.tune(|t| t.notify_activity_ms = 1_000);
    {
        let mut st = inner.st.lock().unwrap();
        st.tabs.get_mut("A").unwrap().last_active = 0;
        st.nav_at.insert("A".into(), 0);
        st.live_tabs.insert("A".into(), ("mail.test".into(), 0));
        st.live_reason.insert("A".into(), crate::liveapp::Reason::Notifications);
    }
    // 동결을 시작할 때: 지켜보는 시간이 지났고 흔적이 없다(라이브가 아니다)
    inner.refresh_live_flags();
    assert!(!rig.ctl.list_tabs().iter().any(|t| t.id == "A" && t.live_app), "the idle notifying tab should be freezable");
    // 캡처하는 사이 실시간 연결이 메시지를 받았다(표시는 아직 맞춰지지 않았다)
    rig.fb.emit(Some(&session), "Network.webSocketFrameReceived", json!({ "requestId": "ws", "timestamp": 1, "response": { "opcode": 1, "mask": false, "payloadData": "x" } }));
    assert!(rig.until(|| inner.st.lock().unwrap().hidden_activity.contains_key("A")).await);
    let r = inner.replace_with("A", &session, "https://mail.test/inbox", &format!("{FETCH_BASE}zz/view"), 0, inner.media_asks("A"), false, false).await;
    assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::LiveApp)))), "{r:?}");
    assert!(rig.fb.calls("Runtime.evaluate").iter().all(|c| !c.params["expression"].as_str().unwrap_or("").contains("zz/view")), "the replace was sent");
}

/// 떠나기를 물은 문서는 다시 캡처하지 않는다: 같은 문서이고 사용자가 그 뒤 그 문서를 누르거나 키를 치지 않았을 때만. 다른 문서로 갔거나 사용자가 문서를 만졌으면 다시 해 본다.
/// 탭에 돌아왔다 가기만 한 것은 세지 않는다(크로미움의 이탈 확인 창이 그 탭을 앞으로 가져와, 그것으로 가리면 사용자가 탭을 떠날 때마다 다시 물었다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_document_that_asked_is_skipped_until_it_navigates_or_the_user_touches_it() {
    let rig = Rig::new(&[("A", "https://mail.test/compose")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    let loader = Arc::new(std::sync::Mutex::new("L1".to_string()));
    let inputs = Arc::new(std::sync::Mutex::new(json!(3)));
    let (l2, i2) = (loader.clone(), inputs.clone());
    rig.fb.set_hook(move |r| {
        if r.method == "Page.getFrameTree" {
            return Some(Reply::Ok(json!({ "frameTree": { "frame": { "id": "A", "loaderId": l2.lock().unwrap().clone() } } })));
        }
        if r.method == "Runtime.evaluate" && r.params["expression"].as_str().is_some_and(|e| e.contains("__trInputs")) {
            return Some(Reply::Ok(json!({ "result": { "value": i2.lock().unwrap().clone() } })));
        }
        None
    });
    assert!(!inner.asked_to_stay("A", &session).await, "nothing asked yet");
    inner.note_asked_to_stay("A", &session, "L1").await;
    assert!(inner.asked_to_stay("A", &session).await, "the same document is skipped");
    // 탭에 돌아왔다 갔다(그 탭을 앞으로 가져온 것은 확인 창 자신일 수 있다): 문서를 만지지 않았으면 그대로 건너뛴다
    {
        let mut st = inner.st.lock().unwrap();
        st.tabs.get_mut("A").unwrap().last_active += 1;
    }
    assert!(inner.asked_to_stay("A", &session).await, "and stays skipped after the tab was only shown");
    // 다른 문서로 갔다
    *loader.lock().unwrap() = "L2".into();
    assert!(!inner.asked_to_stay("A", &session).await, "a new document is tried again");
    assert!(!inner.st.lock().unwrap().unload_prompted.contains_key("A"));
    // 같은 문서인데 사용자가 그 문서를 눌렀다
    inner.note_asked_to_stay("A", &session, "L2").await;
    assert!(inner.asked_to_stay("A", &session).await);
    *inputs.lock().unwrap() = json!(4);
    assert!(!inner.asked_to_stay("A", &session).await, "the user touched the document: try again");
    // 만진 횟수를 읽지 못하면 적지 않는다(다음에 다시 해 본다)
    *inputs.lock().unwrap() = Value::Null;
    inner.note_asked_to_stay("A", &session, "L2").await;
    assert!(!inner.st.lock().unwrap().unload_prompted.contains_key("A"));
}

/// 되살림 덮개의 화면 찍기는 차례를 기다리는 시간까지 몫 안이다: 같은 탭의 찍기가 한도에 걸려 버려진 채 차례를 쥐고 있으면(그 명령이 끝날 때까지 놓지 않는다)
/// 기다리지 않고 덮개를 건너뛰며, 새 찍기를 보내지도 않는다. 예전에는 다음 시도가 그 차례를 한도 밖에서 기다려 이동이 30초쯤 늦었다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cover_shot_skips_a_tab_whose_turn_is_held_by_an_abandoned_screenshot() {
    let rig = Rig::new(&[("A", "https://a.test/")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    rig.fb.set_hook(|r| (r.method == "Page.captureScreenshot").then_some(Reply::Pending));
    // 다른 찍기(마지막 화면 등)가 한도에 걸려 떠났다: 크로미움은 아직 그 찍기를 하고 있고 차례도 그 명령이 쥐고 있다
    let r = inner.capture_screenshot("A", &session, json!({ "format": "png" }), Duration::from_millis(50)).await;
    assert!(matches!(r, Err(crate::error::Error::Timeout(_))), "{r:?}");
    assert!(inner.capture_locks.stuck("A"));
    let sent = rig.fb.calls("Page.captureScreenshot").len();
    let t = Instant::now();
    assert!(inner.cover_shot("A", &session, Duration::from_secs(5)).await.is_none());
    assert!(t.elapsed() < Duration::from_millis(200), "waited {:?} for a turn that will not come", t.elapsed());
    assert_eq!(rig.fb.calls("Page.captureScreenshot").len(), sent, "a second screenshot was stacked on the hung one");
    // 버려진 명령이 끝나면 차례가 풀리고 다시 찍는다
    let id = rig.fb.calls("Page.captureScreenshot")[0].id;
    rig.fb.set_hook(|_| None);
    rig.fb.complete(id, Reply::Ok(json!({ "data": "AAAA" })));
    assert!(rig.until(|| !inner.capture_locks.stuck("A")).await);
    assert!(inner.cover_shot("A", &session, Duration::from_secs(5)).await.is_some());
}

/// 덮개 화면 찍기가 한도에 걸리면 다시 보내지 않는다(그 사이 크로미움은 이 탭을 찍지 못하고 있다), 거절은 몫 안에서 다시 해 본다.
/// 다른 찍기가 차례를 오래 쥐어도 기다리는 시간은 몫을 넘지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cover_shot_never_waits_past_its_budget() {
    let rig = Rig::new(&[("A", "https://a.test/")]).await;
    let inner = rig.inner();
    let session = inner.session_of("A").unwrap();
    // 답하지 않는 찍기: 한 번만 보내고 몫이 끝나면 떠난다
    rig.fb.set_hook(|r| (r.method == "Page.captureScreenshot").then_some(Reply::Pending));
    let t = Instant::now();
    assert!(inner.cover_shot("A", &session, Duration::from_millis(300)).await.is_none());
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(250) && took < Duration::from_millis(800), "took {took:?}");
    assert_eq!(rig.fb.calls("Page.captureScreenshot").len(), 1, "a timed-out cover shot was sent again");
    let id = rig.fb.calls("Page.captureScreenshot")[0].id;
    rig.fb.complete(id, Reply::Ok(json!({ "data": "AAAA" })));
    // 다른 찍기가 차례를 쥐고 오래 놓지 않는다(버려진 것은 아니다): 몫까지만 기다린다
    assert!(rig.until(|| inner.capture_locks.try_lock("A").is_some()).await);
    rig.fb.set_hook(|_| None);
    let held = inner.capture_locks.lock("A").await;
    let t = Instant::now();
    assert!(inner.cover_shot("A", &session, Duration::from_millis(300)).await.is_none());
    assert!(t.elapsed() < Duration::from_millis(800), "took {:?}", t.elapsed());
    drop(held);
    // 탭을 막 보이게 한 직후의 거절은 다시 해 본다
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n2 = n.clone();
    rig.fb.set_hook(move |r| {
        (r.method == "Page.captureScreenshot" && n2.fetch_add(1, Ordering::SeqCst) < 2).then(|| Reply::Err("Not attached to an active page".into()))
    });
    assert!(inner.cover_shot("A", &session, Duration::from_secs(5)).await.is_some(), "a refused shot was not retried");
    assert_eq!(n.load(Ordering::SeqCst), 3);
}

/// 렌더러가 죽은 탭(크롬 "앗, 이런!" 화면)은 그대로 둔다: 얼리지 않고 이유를 `Crashed`로 남기며, 새로고침하면 풀린다.
/// 크롬 156의 V8은 네이버 지도에서 우리 힙 훑기(`Runtime.queryObjects`) 중에 렌더러를 죽였다(SIGBUS, 오류 코드 10). 죽을 때 그 세션의 훑기가 끝나지 않았으면
/// 그 사이트는 앱이 도는 동안 다시 훑지 않는다. 훑기와 상관없이 죽은 탭의 사이트는 그대로 훑는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crashed_tab_is_left_alone_and_a_site_our_heap_scan_crashed_is_never_scanned_again() {
    let rig = Rig::new(&[("A", "https://map.naver.test/p/train"), ("B", "https://other.test/")]).await;
    let inner = rig.inner();
    let sa = inner.session_of("A").unwrap();
    // 훑는 사이 렌더러가 죽는다: 명령은 실패로 돌아오고 브라우저는 죽었다고 알린다
    let fb = rig.fb.clone();
    rig.fb.set_hook(move |r| {
        if r.method == "Runtime.queryObjects" {
            fb.emit(None, "Target.targetCrashed", json!({ "targetId": "A", "status": "crashed", "errorCode": 10 }));
            return Some(Reply::Err("Target crashed".into()));
        }
        None
    });
    let heap = inner.st.lock().unwrap().heap_scans.clone();
    assert!(crate::sense::query_objects(&inner.cdp, &sa, Some("map.naver.test"), &heap, json!({ "prototypeObjectId": "1" })).await.is_err());
    assert!(rig.until(|| inner.st.lock().unwrap().tabs.get("A").is_some_and(|t| t.crashed)).await, "the crash was not noticed");
    assert!(heap.is_unsafe("map.naver.test"), "the site our scan crashed is still scanned");
    assert_eq!(rig.ctl.skip_reason("A"), Some(Skip::Crashed));
    assert_eq!(rig.ctl.freeze_now("A").await, FreezeOutcome::Skipped(Skip::Crashed));
    let (scan, _) = inner.heap_scan("A").await;
    assert!(scan.heap.is_unsafe("map.naver.test"), "{scan:?}");
    // 훑지 말아야 할 페이지에서 훑을 프레임이 있으면 훑지 않고 알 수 없는 것으로 답한다
    rig.fb.set_hook(|r| (r.method == "Page.getFrameTree").then(|| Reply::Ok(json!({ "frameTree": { "frame": { "id": "A", "url": "https://map.naver.test/p/train" } } }))));
    let before = rig.fb.calls("Runtime.queryObjects").len();
    assert_eq!(crate::sense::hidden_live(&inner.cdp, &sa, &scan).await, crate::sense::Live::Unknown);
    assert_eq!(rig.fb.calls("Runtime.queryObjects").len(), before, "the page was scanned again");
    // 새로고침하면 새 렌더러가 그린다: 다시 얼릴 수 있지만 그 사이트는 여전히 훑지 않는다
    rig.fb.emit(Some(&sa), "Page.frameNavigated", json!({ "frame": { "id": "A", "loaderId": "L2", "url": "https://map.naver.test/p/train" }, "type": "Navigation" }));
    assert!(rig.until(|| inner.st.lock().unwrap().tabs.get("A").is_some_and(|t| !t.crashed)).await, "a reload did not clear the crash");
    assert_eq!(rig.ctl.skip_reason("A"), None);
    assert_eq!(crate::sense::hidden_live(&inner.cdp, &sa, &inner.heap_scan("A").await.0).await, crate::sense::Live::Unknown);
    assert_eq!(rig.fb.calls("Runtime.queryObjects").len(), before, "the page was scanned after a reload");

    // 우리 훑기가 없을 때 죽은 탭: 그대로 두지만 그 사이트를 훑지 않을 까닭은 없다
    rig.fb.emit(None, "Target.targetCrashed", json!({ "targetId": "B", "status": "crashed", "errorCode": 10 }));
    assert!(rig.until(|| inner.st.lock().unwrap().tabs.get("B").is_some_and(|t| t.crashed)).await);
    assert!(!heap.is_unsafe("other.test"));
}

/// 라이브 앱 확인의 열린 실시간 연결은 네트워크 알림으로 센 것을 먼저 본다: 힙 훑기가 렌더러를 죽인 사이트에서도 연결이 열린 메신저는 라이브 앱이다.
/// 예전에는 그런 사이트에서 확인 없이 "없다"고 해 숨은 메신저가 보호를 잃었다. 세어 둔 연결이 있으면 힙을 훑지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_websocket_is_seen_without_a_heap_scan_even_on_a_site_that_must_not_be_scanned() {
    let rig = Rig::new(&[("A", "https://chat.test/inbox"), ("B", "https://mail.test/")]).await;
    let inner = rig.inner();
    let sa = inner.session_of("A").unwrap();
    inner.st.lock().unwrap().heap_scans.mark_unsafe("chat.test");
    assert!(!inner.realtime_open("A").await, "no connection yet");
    rig.fb.emit(Some(&sa), "Network.webSocketCreated", json!({ "requestId": "ws1", "url": "wss://chat.test/socket" }));
    assert!(rig.until(|| inner.st.lock().unwrap().transfers.get("A").is_some_and(|t| t.realtime_open())).await, "the socket was not counted");
    assert!(inner.realtime_open("A").await, "an open WebSocket on a site we must not scan was not seen");
    rig.fb.emit(Some(&sa), "Network.webSocketClosed", json!({ "requestId": "ws1", "timestamp": 2 }));
    assert!(rig.until(|| inner.st.lock().unwrap().transfers.get("A").is_some_and(|t| !t.realtime_open())).await);
    assert!(!inner.realtime_open("A").await, "a closed WebSocket still counted");
    // 다른 사이트의 탭이 연 EventSource도 센다. 어느 쪽도 힙을 훑지 않았다
    let sb = inner.session_of("B").unwrap();
    rig.fb.emit(Some(&sb), "Network.requestWillBeSent", json!({ "requestId": "es", "type": "EventSource", "request": { "url": "https://mail.test/events", "method": "GET" } }));
    assert!(rig.until(|| inner.st.lock().unwrap().transfers.get("B").is_some_and(|t| t.realtime_open())).await);
    assert!(inner.realtime_open("B").await);
    assert!(rig.fb.calls("Runtime.queryObjects").is_empty(), "a heap scan was sent");
}

/// 전용 워커가 WebSocket을 연 채 끝나면 닫힘 알림 없이 떨어질 수 있다: 떨어진 워커 세션이 연 연결은 지운다(남기면 그 탭이 영영 라이브 앱으로 보였다).
/// 다른 프로세스 iframe의 렌더러가 죽어도 그 iframe이 연 연결을 지운다. 탭 자신이 연 연결은 남는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connections_of_a_worker_or_frame_that_went_away_are_dropped() {
    let rig = Rig::new(&[("A", "https://chat.test/inbox")]).await;
    let inner = rig.inner();
    let sa = inner.session_of("A").unwrap();
    let open = |n: usize| inner.st.lock().unwrap().transfers.get("A").map_or(0, |t| t.realtime_len()) == n;
    rig.fb.emit(Some(&sa), "Target.attachedToTarget", json!({ "sessionId": "W1", "targetInfo": { "targetId": "w1", "type": "worker", "url": "https://chat.test/w.js" }, "waitingForDebugger": true }));
    rig.fb.emit(Some(&sa), "Target.attachedToTarget", json!({ "sessionId": "K1", "waitingForDebugger": true,
        "targetInfo": { "targetId": "F1", "type": "iframe", "url": "https://widget.test/embed", "title": "", "attached": true } }));
    assert!(rig.until(|| { let st = inner.st.lock().unwrap(); st.worker_sessions.contains_key("W1") && st.child_sessions.contains_key("K1") }).await);
    rig.fb.emit(Some(&sa), "Network.webSocketCreated", json!({ "requestId": "tab-ws", "url": "wss://chat.test/socket" }));
    rig.fb.emit(Some("W1"), "Network.webSocketCreated", json!({ "requestId": "worker-ws", "url": "wss://chat.test/worker" }));
    rig.fb.emit(Some("K1"), "Network.webSocketCreated", json!({ "requestId": "frame-ws", "url": "wss://widget.test/live" }));
    assert!(rig.until(|| open(3)).await, "the three sockets were not counted");
    // 워커가 끝났다: 닫힘 알림 없이 떨어진다
    rig.fb.emit(None, "Target.detachedFromTarget", json!({ "sessionId": "W1" }));
    assert!(rig.until(|| open(2)).await, "the gone worker's socket still counted");
    // iframe의 렌더러가 죽었다
    rig.fb.emit(None, "Target.targetCrashed", json!({ "targetId": "F1", "status": "crashed", "errorCode": 10 }));
    assert!(rig.until(|| open(1)).await, "the crashed frame's socket still counted");
    assert!(inner.st.lock().unwrap().transfers.get("A").is_some_and(|t| t.realtime_open()), "the tab's own socket was dropped");
    rig.fb.emit(Some(&sa), "Network.webSocketClosed", json!({ "requestId": "tab-ws", "timestamp": 2 }));
    assert!(rig.until(|| open(0)).await);
}

/// 크롬이 지금 소리가 나지 않는다고 하는 탭은 최근(10분 안에) 소리를 낸 증거가 있을 때만 iframe의 붙지 않은 미디어를 찾는다:
/// 재생 중인 `new Audio()`가 조용한 구간을 지나는 중일 수 있다. 증거가 없으면(앱을 켠 직후, 읽기가 끊긴 사이) 훑지 않는다: 훑기는 렌더러를 죽일 수 있다.
/// 크롬에게 묻지 못하면(다리가 답하지 않음) 예전처럼 훑고, 지금 소리가 나면 훑지 않고도 재생 중이다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_chrome_calls_silent_is_scanned_only_with_recent_sound() {
    let rig = Rig::new(&[("A", "https://radio.test/"), ("B", "https://other.test/")]).await;
    let inner = rig.inner();
    let sounding = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (s2, b2) = (sounding.clone(), broken.clone());
    inner.st.lock().unwrap().bridge_sess = Some("BR".into());
    rig.fb.set_hook(move |r| {
        (r.session.as_deref() == Some("BR") && r.params["expression"].as_str().is_some_and(|e| e.contains("trBridge.audible()"))).then(|| {
            if b2.load(std::sync::atomic::Ordering::SeqCst) {
                return Reply::Err("bridge gone".into());
            }
            let answer = json!({ "known": ["A", "B"], "audible": *s2.lock().unwrap() }).to_string();
            Reply::Ok(json!({ "result": { "type": "string", "value": answer } }))
        })
    });
    // 읽기를 막 시작했다(기록이 없다): 크롬의 말대로 소리가 나지 않는 탭이다
    let (scan, audible) = inner.heap_scan("A").await;
    assert_eq!(audible, Some(false));
    assert!(!scan.iframe_media, "a tab chrome calls silent was scanned without any evidence of sound");
    // B만 3분 전에 소리를 냈다(읽기가 그 뒤로 끊겼어도 증거는 남는다). A는 11분 전에 냈다
    let now = util::now_ms();
    {
        let mut st = inner.st.lock().unwrap();
        st.audible_log = Default::default();
        st.audible_log.note(["A"], now - 11 * 60_000);
        st.audible_log.note(["B"], now - 3 * 60_000);
    }
    assert!(!inner.heap_scan("A").await.0.iframe_media, "a tab whose last sound is older than the window was still scanned");
    assert!(inner.heap_scan("B").await.0.iframe_media, "a tab that played sound 3 minutes ago (now in a quiet passage) was not scanned");
    // 다리가 답하지 않으면 크롬의 소리 상태를 모른다: 예전처럼 훑는다
    broken.store(true, std::sync::atomic::Ordering::SeqCst);
    let (scan, audible) = inner.heap_scan("A").await;
    assert_eq!(audible, None);
    assert!(scan.iframe_media, "without chrome's answer the iframe media scan must look");
    broken.store(false, std::sync::atomic::Ordering::SeqCst);
    // 지금 소리가 나면 훑지 않고도 재생 중이다
    sounding.lock().unwrap().push("A".into());
    assert_eq!(inner.heap_scan("A").await.1, Some(true));
    assert_eq!(rig.ctl.freeze_now("A").await, FreezeOutcome::Skipped(Skip::Media));
}

/// 캡처 확인(`sense::any_live`)이 프로토타입에서 꺼내는 진짜 게터들(가짜 브라우저의 `Runtime.getProperties` 답).
fn native_getters() -> Reply {
    Reply::Ok(json!({ "result": [
        { "name": "active", "get": { "objectId": "g", "description": "function get active() { [native code] }" } },
        { "name": "readyState", "get": { "objectId": "g", "description": "function get readyState() { [native code] }" } } ] }))
}

/// 다른 프로세스 iframe(자기 세션)을 훑다 그 iframe의 렌더러가 죽으면 탭의 사이트가 아니라 그 iframe의 사이트를 다시 훑지 않는다.
/// 예전에는 탭의 호스트를 적어, 죽인 iframe의 사이트는 다음 동결에 또 훑고(또 죽이고) 탭 자신의 사이트는 괜히 훑지 않았다. 확인도 세션마다 그 세션의 사이트로 한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_in_a_cross_site_frame_is_learned_for_the_frame_site() {
    let rig = Rig::new(&[("A", "https://news.test/article")]).await;
    let inner = rig.inner();
    let sa = inner.session_of("A").unwrap();
    rig.fb.emit(Some(&sa), "Target.attachedToTarget", json!({ "sessionId": "K1", "waitingForDebugger": true,
        "targetInfo": { "targetId": "F1", "type": "iframe", "url": "https://map.naver.test/embed", "title": "", "attached": true } }));
    assert!(rig.until(|| inner.st.lock().unwrap().child_sessions.contains_key("K1")).await, "the frame session was not adopted");
    let fb = rig.fb.clone();
    let sa2 = sa.clone();
    rig.fb.set_hook(move |r| {
        let tree = |id: &str, url: &str| Reply::Ok(json!({ "frameTree": { "frame": { "id": id, "url": url } } }));
        match (r.method.as_str(), r.session.as_deref()) {
            ("Page.getFrameTree", Some("K1")) => Some(tree("F1", "https://map.naver.test/embed")),
            ("Page.getFrameTree", Some(s)) if s == sa2 => Some(tree("A", "https://news.test/article")),
            ("Runtime.evaluate", _) if r.params["expression"].as_str().is_some_and(|e| e.ends_with(".prototype")) => Some(Reply::Ok(json!({ "result": { "objectId": "proto" } }))),
            ("Runtime.getProperties", _) => Some(native_getters()),
            ("Runtime.queryObjects", Some("K1")) => {
                fb.emit(None, "Target.targetCrashed", json!({ "targetId": "F1", "status": "crashed", "errorCode": 10 }));
                Some(Reply::Err("Target crashed".into()))
            }
            _ => None,
        }
    });
    let (scan, _) = inner.heap_scan("A").await;
    assert_eq!(crate::sense::hidden_live(&inner.cdp, "K1", &scan).await, crate::sense::Live::Unknown);
    assert!(rig.until(|| scan.heap.is_unsafe("map.naver.test")).await, "the frame's site was not learned");
    assert!(!scan.heap.is_unsafe("news.test"), "the tab's own site was blamed for its frame's crash");
    // 그 iframe은 다시 훑지 않고(알 수 없음), 탭의 페이지는 그대로 훑는다
    let frame_scans = |rig: &Rig| rig.fb.calls("Runtime.queryObjects").into_iter().filter(|q| q.session.as_deref() == Some("K1")).count();
    let before = frame_scans(&rig);
    assert_eq!(crate::sense::hidden_live(&inner.cdp, "K1", &scan).await, crate::sense::Live::Unknown);
    assert_eq!(frame_scans(&rig), before, "the frame that crashed was scanned again");
    let top_before = rig.fb.calls("Runtime.queryObjects").len();
    crate::sense::hidden_live(&inner.cdp, &sa, &scan).await;
    assert!(rig.fb.calls("Runtime.queryObjects").len() > top_before, "the tab's own page was no longer scanned");
}

/// 한 세션에 힙 훑기가 겹쳐도(라이브 앱 확인과 동결 확인) 먼저 끝난 훑기가 다른 훑기의 기록을 지우지 않는다: 남은 훑기 중에 렌더러가 죽으면 그 사이트를 배운다.
/// 그리고 훑을 사이트가 훑으면 안 되는 곳이 됐는지는 훑기마다 보내기 직전에 본다: 동결 하나가 프레임을 차례로 훑는 사이 다른 탭의 훑기가 그 사이트를 죽였으면 남은 훑기를 하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_heap_scans_are_tracked_per_request_and_the_blacklist_is_checked_before_each() {
    let rig = Rig::new(&[("A", "https://map.naver.test/p/train"), ("B", "https://maps.test/")]).await;
    let inner = rig.inner();
    let sa = inner.session_of("A").unwrap();
    rig.fb.set_hook(|r| (r.method == "Runtime.queryObjects" && r.params["prototypeObjectId"] == "slow").then_some(Reply::Pending));
    let heap = inner.st.lock().unwrap().heap_scans.clone();
    let slow = {
        let (cdp, sa, heap) = (inner.cdp.clone(), sa.clone(), heap.clone());
        tokio::spawn(async move { crate::sense::query_objects(&cdp, &sa, Some("map.naver.test"), &heap, json!({ "prototypeObjectId": "slow" })).await })
    };
    assert!(rig.until(|| rig.fb.calls("Runtime.queryObjects").iter().any(|q| q.params["prototypeObjectId"] == "slow")).await);
    // 겹친 훑기가 먼저 끝난다
    assert!(crate::sense::query_objects(&inner.cdp, &sa, Some("map.naver.test"), &heap, json!({ "prototypeObjectId": "fast" })).await.is_ok());
    rig.fb.emit(None, "Target.targetCrashed", json!({ "targetId": "A", "status": "crashed", "errorCode": 10 }));
    assert!(rig.until(|| heap.is_unsafe("map.naver.test")).await, "a crash during the slower overlapping scan was not learned");
    slow.abort();

    // 확인을 시작할 때 읽어 둔 허락으로 훑지 않는다: 첫 훑기 뒤 그 사이트가 막히면 남은 훑기를 보내지 않고 알 수 없는 것으로 답한다
    let sb = inner.session_of("B").unwrap();
    let (scan, _) = inner.heap_scan("B").await;
    let blocker = heap.clone();
    rig.fb.set_hook(move |r| match r.method.as_str() {
        "Page.getFrameTree" => Some(Reply::Ok(json!({ "frameTree": { "frame": { "id": "B", "url": "https://maps.test/" } } }))),
        "Runtime.evaluate" if r.params["expression"].as_str().is_some_and(|e| e.ends_with(".prototype")) => Some(Reply::Ok(json!({ "result": { "objectId": "proto" } }))),
        "Runtime.getProperties" => Some(native_getters()),
        "Runtime.queryObjects" => {
            blocker.mark_unsafe("maps.test");
            Some(Reply::Ok(json!({ "objects": { "objectId": "arr" } })))
        }
        "Runtime.callFunctionOn" => Some(Reply::Ok(json!({ "result": { "value": false } }))),
        _ => None,
    });
    assert_eq!(crate::sense::hidden_live(&inner.cdp, &sb, &scan).await, crate::sense::Live::Unknown);
    assert_eq!(rig.fb.calls("Runtime.queryObjects").into_iter().filter(|q| q.session.as_deref() == Some(sb.as_str())).count(), 1, "scanned after the site was blacklisted");
}

/// 힙 훑기는 다른 길로 답을 모를 때만 한다. 엔진이 모든 탭의 캡처 요청을 알려 주고 이 탭은 요청한 적이 없으면 카메라·마이크·화면 공유 스트림을 찾지 않는다
/// (네이버 지도처럼 사용자가 눌러 본 보안 문맥 페이지는 모두 훑었고, 그 훑기가 렌더러를 죽였다). 요청한 탭과 엔진 신호가 없을 때는 예전처럼 찾는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_capture_heap_scan_runs_only_when_the_engine_cannot_rule_capture_out() {
    let rig = Rig::new(&[("A", "https://map.naver.test/p/train")]).await;
    let inner = rig.inner();
    assert!(inner.heap_scan("A").await.0.capture, "without the engine's capture signal the scan must look");
    rig.ctl.set_capture_signal(true);
    let (scan, audible) = inner.heap_scan("A").await;
    assert!(!scan.capture, "{scan:?}");
    // 확장 다리가 없으면 크롬의 소리 상태를 모른다: iframe의 붙지 않은 미디어는 계속 찾는다
    assert_eq!(audible, None);
    assert!(scan.iframe_media);
    // 아무것도 훑을 것이 없으면 프레임도 읽지 않는다
    let sa = inner.session_of("A").unwrap();
    let none = crate::sense::Scan { capture: false, iframe_media: false, heap: Default::default() };
    let before = rig.fb.calls("Page.getFrameTree").len();
    assert_eq!(crate::sense::hidden_live(&inner.cdp, &sa, &none).await, crate::sense::Live::No);
    assert_eq!(rig.fb.calls("Page.getFrameTree").len(), before);
    rig.ctl.note_capture_request("A");
    assert!(inner.heap_scan("A").await.0.capture, "a tab that asked for the camera must still be scanned");
}

/// 보이는 탭의 마지막 화면은 자리가 자리 잡으면 한 번 찍고, 자리·문서가 그대로면 다시 찍지 않는다. 고정 탭(동결하지 않는다)은 찍지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_screen_is_taken_once_while_nothing_changes_and_never_for_a_tab_that_cannot_freeze() {
    use base64::Engine;
    let rig = Rig::new(&[("A", "https://news.test/a"), ("P", "https://pinned.test/p")]).await;
    let inner = rig.inner();
    {
        let mut st = inner.st.lock().unwrap();
        st.tabs.get_mut("A").unwrap().visible = true;
        let p = st.tabs.get_mut("P").unwrap();
        p.visible = true;
        p.pinned = true;
    }
    // 1280x800 JPEG 머리(SOF)만 있는 그림
    let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x03, 0x20, 0x05, 0x00, 0x01, 0x01, 0x11, 0x00];
    let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
    rig.fb.set_hook(move |r| (r.method == "Page.captureScreenshot").then(|| Reply::Ok(json!({ "data": data }))));
    for _ in 0..4 {
        inner.overlay_tick().await;
    }
    let sa = inner.session_of("A").unwrap();
    let shots: Vec<_> = rig.fb.calls("Page.captureScreenshot").iter().map(|c| c.session.clone()).collect();
    assert_eq!(shots, [Some(sa)], "one shot of the unchanged tab, none of the pinned tab");
    assert!(inner.st.lock().unwrap().probes.contains_key("P"), "the pinned tab's scroll is still read for the session");
}

/// 그대로인 화면의 마지막 화면은 앱이 맨 앞이면 20초, 뒤에 있으면 60초가 지나야 다시 찍는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unchanged_last_screen_is_retaken_sooner_while_the_app_is_in_front() {
    use base64::Engine;
    let rig = Rig::new(&[("A", "https://news.test/a")]).await;
    let inner = rig.inner();
    inner.st.lock().unwrap().tabs.get_mut("A").unwrap().visible = true;
    let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x03, 0x20, 0x05, 0x00, 0x01, 0x01, 0x11, 0x00];
    let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
    rig.fb.set_hook(move |r| (r.method == "Page.captureScreenshot").then(|| Reply::Ok(json!({ "data": data }))));
    let age = |ms: u64| inner.st.lock().unwrap().shots.get_mut("A").unwrap().taken = util::now_ms() - ms;
    inner.overlay_tick().await;
    inner.overlay_tick().await;
    assert_eq!(rig.fb.calls("Page.captureScreenshot").len(), 1);
    age(30_000);
    inner.overlay_tick().await;
    assert_eq!(rig.fb.calls("Page.captureScreenshot").len(), 2, "in front, a 30 s old shot is retaken");
    inner.set_app_active(false);
    age(30_000);
    inner.overlay_tick().await;
    assert_eq!(rig.fb.calls("Page.captureScreenshot").len(), 2, "behind, a 30 s old shot is kept");
}

/// 동결하지 않는 탭(고정 탭)은 화면 비교를 하지 않으므로 지난 "그대로" 기록을 지운다: 고정을 풀었을 때 낡은 기록으로 곧바로 동결되지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_that_stops_being_compared_loses_its_old_still_record() {
    let rig = Rig::new(&[("P", "https://pinned.test/p")]).await;
    let inner = rig.inner();
    inner.set_app_active(false);
    {
        let mut st = inner.st.lock().unwrap();
        let p = st.tabs.get_mut("P").unwrap();
        p.visible = true;
        p.pinned = true;
        st.still.insert("P".into(), crate::focus::Still { url: "https://pinned.test/p".into(), hash: 1, stable_since: 0, samples: 9, last: util::now_ms() });
    }
    inner.still_tick().await;
    assert!(!inner.st.lock().unwrap().still.contains_key("P"));
    assert!(rig.fb.calls("Page.captureScreenshot").is_empty(), "the pinned tab is not sampled");
}

impl Rig {
    /// 알림 허용 확인(라이브 앱 알아내기)을 끈다: 계획한 동결(`freeze_planned`)이 그 확인을 거치지 않고 동결 흐름으로 바로 간다.
    fn without_live_checks(&self, tweak: impl FnOnce(&mut Settings)) {
        let mut s = self.ctl.settings();
        s.detect_live_apps = false;
        tweak(&mut s);
        self.ctl.set_settings(s);
    }

    /// 가짜 브라우저가 답하지 않는 주 프레임 트리(`Page.getFrameTree`)를 그 세션의 탭 것으로 답한다. 동결 흐름이 가드·문서 종류를 읽으려면 있어야 한다.
    fn frame_tree(fb: &FakeBrowser, r: &crate::fakebrowser::Req) -> Option<Reply> {
        let id = fb.target_of(r.session.as_deref()?)?;
        let url = fb.page_url(&id)?;
        (r.method == "Page.getFrameTree").then(|| Reply::Ok(json!({ "frameTree": { "frame": { "id": id, "loaderId": "L1", "url": url } } })))
    }

    /// 교체 명령(`js::replace_script`)이 이 탭에 나갔는가.
    fn replace_sent(&self, id: &str) -> bool {
        self.fb.calls("Runtime.evaluate").iter().any(|c| self.fb.target_of(c.session.as_deref().unwrap_or("")).as_deref() == Some(id)
            && c.params["expression"].as_str().is_some_and(|e| crate::js::script_name(e) == "freeze-replace"))
    }
}

/// 동결 자리를 기다리는 자동 동결은 고른 뒤 사용자가 그 탭에 다녀갔으면 그만둔다. 예전에는 다녀간 뒤 다시 숨겨진 탭을 차례가 오자마자
/// 사본으로 바꿨다(고를 때의 쉰 시간·바닥 판단을 다시 보지 않았다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_automatic_freeze_is_dropped_when_the_user_visits_the_tab_before_its_turn() {
    let rig = Rig::new(&[("A", "https://a.test/x"), ("B", "https://b.test/y")]).await;
    let inner = rig.inner();
    rig.without_live_checks(|_| {});
    {
        let mut st = inner.st.lock().unwrap();
        st.tabs.get_mut("A").unwrap().last_active = 1_000;
        st.tabs.get_mut("B").unwrap().visible = true;
    }
    let slots = inner.freeze_slots.acquire_many(crate::controller::FREEZE_SLOTS as u32).await.unwrap();
    let plan = inner.plan_freezes();
    assert_eq!(plan.freeze, ["A"]);
    let run = tokio::spawn(inner.clone().freeze_planned("A".into(), plan.job("A")));
    assert!(rig.until(|| inner.st.lock().unwrap().picked.contains_key("A")).await, "the freeze did not queue");
    // 사용자가 A를 보고 B로 돌아온다. 그다음 차례가 온다
    {
        let mut st = inner.st.lock().unwrap();
        let now = util::now_ms();
        st.tabs.activate("A", now);
        st.tabs.activate("B", now + 1);
    }
    drop(slots);
    assert_eq!(run.await.unwrap(), Some(FreezeOutcome::Skipped(Skip::BecameActive)));
    assert!(!rig.replace_sent("A"), "the tab the user just left was replaced");
}

/// 앱을 오래 떠난 동안의 계획에서 보이는 채로 얼려도 되는 것은 이번에 떠난 동안 새로 찍어 그대로임을 확인한 보던 탭뿐이다.
/// 같은 계획의 보통 탭이 그 사이 보이게 되면 그만두고(예전에는 계획 전체가 보이는 탭 허락을 받아 그대로 얼렸다), 마지막 표본이 오래된 보던 탭은 계획에 들지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_freshly_verified_still_head_may_be_frozen_while_visible() {
    let rig = Rig::new(&[("H1", "https://h1.test/"), ("V", "https://v.test/"), ("H2", "https://h2.test/")]).await;
    let inner = rig.inner();
    rig.without_live_checks(|s| s.deep_freeze_ms = 1_000);
    let now = util::now_ms();
    inner.inactive_since.store(now - 60_000, std::sync::atomic::Ordering::SeqCst);
    {
        let mut st = inner.st.lock().unwrap();
        for (id, win, visible) in [("H1", 1, true), ("V", 1, false), ("H2", 2, true)] {
            let t = st.tabs.get_mut(id).unwrap();
            (t.window_id, t.visible, t.last_active) = (win, visible, if visible { now - 60_000 } else { 1_000 });
        }
        let still = |url: &str, last: u64| crate::focus::Still { url: url.into(), hash: 1, stable_since: now - 50_000, samples: 5, last };
        st.still.insert("H1".into(), still("https://h1.test/", now - 500));
        st.still.insert("H2".into(), still("https://h2.test/", now - 40_000));
    }
    let plan = inner.plan_freezes();
    assert!(plan.deep, "{plan:?}");
    let mut planned = plan.freeze.clone();
    planned.sort();
    assert_eq!(planned, ["H1", "V"], "a head whose last sample is old was planned");
    assert_eq!((plan.job("H1").deep, plan.job("V").deep), (true, false));
    // V가 그 사이 보이게 됐다(앱은 여전히 뒤에 있다): 보통 탭은 숨겨진 동안만 얼린다
    rig.fb.set_metrics("V", json!({ "href": "https://v.test/", "x": 0, "y": 0, "vw": 1000, "vh": 800, "dpr": 1, "vis": "visible", "ready": "complete", "us": false }));
    let fb = rig.fb.clone();
    rig.fb.set_hook(move |r| Rig::frame_tree(&fb, r));
    assert_eq!(inner.clone().freeze_planned("V".into(), plan.job("V")).await, Some(FreezeOutcome::Skipped(Skip::BecameActive)));
    assert!(!rig.replace_sent("V"));
}

/// 목록에 없는 편집기도 동결하려던 때 화면 대부분이 캔버스로 드러나면 자동으로 얼리지 않고, 그 문서 동안 계획에서 빠지며 이유가 남는다.
/// 사용자가 직접 재울 때는 이 확인을 하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_canvas_editor_found_at_capture_time_is_left_out_of_automatic_freezes() {
    let rig = Rig::new(&[("A", "https://board.test/b/1"), ("B", "https://b.test/y")]).await;
    let inner = rig.inner();
    rig.without_live_checks(|_| {});
    {
        let mut st = inner.st.lock().unwrap();
        st.tabs.get_mut("A").unwrap().last_active = 1_000;
        st.tabs.get_mut("B").unwrap().visible = true;
        st.cur_loader.insert("A".into(), "L1".into());
    }
    rig.fb.set_hook(|r| {
        (r.method == "Runtime.evaluate" && r.params["expression"].as_str() == Some(crate::js::CANVAS_APP)).then(|| Reply::Ok(json!({ "result": { "type": "boolean", "value": true } })))
    });
    let probes = || rig.fb.calls("Runtime.evaluate").iter().filter(|c| c.params["expression"].as_str() == Some(crate::js::CANVAS_APP)).count();
    let plan = inner.plan_freezes();
    assert_eq!(plan.freeze, ["A"]);
    assert_eq!(inner.clone().freeze_planned("A".into(), plan.job("A")).await, Some(FreezeOutcome::Skipped(Skip::Editor)));
    assert!(!rig.replace_sent("A"));
    inner.st.lock().unwrap().retry_after.clear();
    assert!(inner.plan_freezes().freeze.is_empty(), "the canvas editor was planned again");
    assert_eq!(rig.ctl.skip_reason("A"), Some(Skip::Editor));
    let before = probes();
    let _ = rig.ctl.freeze_now("A").await;
    assert_eq!(probes(), before, "a manual sleep asked whether the page is an editor");
}

/// 되살릴 때 돌려 놓을 상태(안쪽 스크롤 등)를 읽지 못하면 자동 동결은 교체하지 않고 실패로 남긴다(다음에 다시 해 본다). 예전에는 빈 상태로 교체해
/// 되살리면 맨 위로 돌아갔다. 사용자가 직접 재우면 빈 상태로라도 계속한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_automatic_freeze_that_cannot_read_the_restore_state_does_not_replace_the_page() {
    let rig = Rig::new(&[("A", "https://a.test/x"), ("B", "https://b.test/y")]).await;
    let inner = rig.inner();
    rig.without_live_checks(|_| {});
    {
        let mut st = inner.st.lock().unwrap();
        st.tabs.get_mut("A").unwrap().last_active = 1_000;
        st.tabs.get_mut("B").unwrap().visible = true;
    }
    let fb = rig.fb.clone();
    rig.fb.set_hook(move |r| {
        (r.method == "Runtime.evaluate" && r.params["expression"].as_str() == Some(crate::js::CAPTURE_FIDELITY))
            .then(|| Reply::Err("Execution context was destroyed".into()))
            .or_else(|| Rig::frame_tree(&fb, r))
    });
    let plan = inner.plan_freezes();
    let out = inner.clone().freeze_planned("A".into(), plan.job("A")).await;
    assert!(matches!(&out, Some(FreezeOutcome::Failed(e)) if e.contains("restore")), "{out:?}");
    assert!(rig.fb.calls("Page.captureScreenshot").is_empty() && !rig.replace_sent("A"));
    assert_eq!(rig.ctl.skip_reason("A"), Some(Skip::FreezeFailed));
    // 사용자가 직접 재우면 계속 찍는다
    let _ = rig.ctl.freeze_now("A").await;
    assert!(!rig.fb.calls("Page.captureScreenshot").is_empty(), "a manual sleep stopped at the restore state");
}

/// 아무도 보지 않는 에이전트 탭이어도 에이전트가 지금 일하는 탭(`keep`)과 양식 전송(POST)의 결과 문서는 쉬는 시간이 지나도 계획에 들지 않고,
/// 에이전트의 상한도 고르지 않는다. 결함이던 경우: 에이전트가 양식을 보낸 뒤 생각하는 사이 하나뿐인 작업 탭이 잠들고, 깨울 때 GET으로 다시 불려 결과가 사라졌다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_tab_it_is_working_in_or_showing_a_post_result_is_not_put_to_sleep() {
    let rig = Rig::new(&[("POST", "https://shop.test/thanks"), ("WORK", "https://a.test/x"), ("IDLE", "https://b.test/y")]).await;
    let inner = rig.inner();
    rig.without_live_checks(|_| {});
    {
        let mut st = inner.st.lock().unwrap();
        for id in ["POST", "WORK", "IDLE"] {
            st.tabs.get_mut(id).unwrap().last_active = 1_000;
        }
        st.cur_loader.insert("POST".into(), "L1".into());
        st.docs.insert("POST".into(), vec![("L1".into(), crate::doc::DocInfo { post: true, no_store: Some(false), status: Some(200) })]);
    }
    let all = ["POST", "WORK", "IDLE"].map(String::from).into();
    rig.ctl.set_unattended(all, ["WORK".to_string()].into());
    assert_eq!(inner.plan_freezes().freeze, ["IDLE"]);
    assert!(!rig.ctl.agent_may_freeze("POST") && !rig.ctl.agent_may_freeze("WORK"), "the cap may pick a POST result or the tab the agent works in");
    assert!(rig.ctl.agent_may_freeze("IDLE"));
}

/// 동결 자리를 기다리는 에이전트 탭의 자동 동결은 차례가 왔을 때 그 탭이 에이전트가 일하는 탭이 됐거나 양식 전송(POST) 결과를 띄웠으면 그만둔다.
/// 결함이던 경우: 고를 때만 보아서, 기다리는 사이 POST 결과가 된 탭을 그대로 얼려 깨울 때 GET으로 다시 불렀다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_agent_freeze_is_dropped_when_the_tab_becomes_the_working_tab_or_a_post_result() {
    let rig = Rig::new(&[("WORK", "https://a.test/x"), ("POST", "https://shop.test/thanks")]).await;
    let inner = rig.inner();
    rig.without_live_checks(|_| {});
    let fb = rig.fb.clone();
    rig.fb.set_hook(move |r| Rig::frame_tree(&fb, r));
    let all: std::collections::HashSet<String> = ["WORK", "POST"].map(String::from).into();
    rig.ctl.set_unattended(all.clone(), Default::default());
    let slots = inner.freeze_slots.acquire_many(crate::controller::FREEZE_SLOTS as u32).await.unwrap();
    let runs = ["WORK", "POST"].map(|id| {
        let ctl = rig.ctl.clone();
        tokio::spawn(async move { ctl.freeze_auto(id).await })
    });
    assert!(rig.until(|| ["WORK", "POST"].iter().all(|id| inner.st.lock().unwrap().picked.contains_key(*id))).await, "the freezes did not queue");
    // 기다리는 사이 에이전트가 WORK를 다시 쓰고, POST는 양식 결과 문서로 바뀐다
    rig.ctl.set_unattended(all, ["WORK".to_string()].into());
    {
        let mut st = inner.st.lock().unwrap();
        st.cur_loader.insert("POST".into(), "L1".into());
        st.docs.insert("POST".into(), vec![("L1".into(), crate::doc::DocInfo { post: true, no_store: Some(false), status: Some(200) })]);
    }
    drop(slots);
    for run in runs {
        assert_eq!(run.await.unwrap(), Some(FreezeOutcome::Skipped(Skip::Busy)));
    }
    assert!(!rig.replace_sent("WORK") && !rig.replace_sent("POST"));
}

/// 에이전트의 상한이 재우는 탭도 자동 동결이다: 되살릴 때 돌려 놓을 상태를 읽지 못하면 교체하지 않고 실패로 남기며, 쉬는 동안 상한이 다시 고르지 않는다.
/// 결함이던 경우: 상한이 사용자가 직접 재우는 길(`freeze_now`)을 써서 편집기도 얼리고 빈 상태로라도 교체했다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_cap_freezes_with_automatic_rules() {
    let rig = Rig::new(&[("A", "https://a.test/x")]).await;
    rig.without_live_checks(|_| {});
    rig.ctl.set_unattended(["A".to_string()].into(), Default::default());
    let fb = rig.fb.clone();
    rig.fb.set_hook(move |r| {
        (r.method == "Runtime.evaluate" && r.params["expression"].as_str() == Some(crate::js::CAPTURE_FIDELITY))
            .then(|| Reply::Err("Execution context was destroyed".into()))
            .or_else(|| Rig::frame_tree(&fb, r))
    });
    assert!(rig.ctl.agent_may_freeze("A"));
    let out = rig.ctl.freeze_auto("A").await;
    assert!(matches!(&out, Some(FreezeOutcome::Failed(e)) if e.contains("restore")), "{out:?}");
    assert!(rig.fb.calls("Page.captureScreenshot").is_empty() && !rig.replace_sent("A"));
    assert!(!rig.ctl.agent_may_freeze("A"), "the cap would pick the failed tab again at once");
}

/// 숨은 양식 전송(POST) 결과를 살아 있는 채로 뜨는 중에 사용자가 그 탭으로 오면, 한창이던 타일 하나만 끝나고 뷰포트 밖까지 찍기를 더 보내지 않는다.
/// 결함이던 경우: 남은 타일을 모두 찍은 뒤에야 버려, 그동안 보이는 페이지가 묶인 최소 크기로 남고 찍기마다 보기 크기가 바뀌었다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_post_copy_sends_no_more_shots_once_the_user_comes_to_the_tab() {
    let rig = Rig::new(&[("A", "https://shop.test/thanks")]).await;
    let inner = rig.inner();
    rig.without_live_checks(|s| s.auto = true);
    {
        let mut st = inner.st.lock().unwrap();
        st.cur_loader.insert("A".into(), "L1".into());
        st.docs.insert("A".into(), vec![("L1".into(), crate::doc::DocInfo { post: true, no_store: Some(false), status: Some(200) })]);
        st.nav_at.insert("A".into(), 0);
    }
    // 긴 페이지(타일 여러 장). 첫 타일은 답을 미룬다
    let fb = rig.fb.clone();
    rig.fb.set_hook(move |r| match r.method.as_str() {
        "Page.getLayoutMetrics" => Some(Reply::Ok(json!({ "cssContentSize": { "width": 1000, "height": 9000 } }))),
        "Runtime.evaluate" if r.params["expression"].as_str().unwrap_or("").contains("data-tr-pin-") => Some(Reply::Ok(json!({ "result": { "type": "object", "value": [] } }))),
        "Page.captureScreenshot" if fb.calls("Page.captureScreenshot").len() == 1 => Some(Reply::Pending),
        _ => Rig::frame_tree(&fb, r),
    });
    let shots = || rig.fb.calls("Page.captureScreenshot");
    let run = tokio::spawn({
        let inner = inner.clone();
        async move { inner.post_copy_tick().await }
    });
    assert!(rig.until(|| !shots().is_empty()).await, "the first tile was not sent");
    assert_eq!(shots()[0].params["captureBeyondViewport"], json!(true));
    // 그 타일이 한창일 때 사용자가 탭으로 온다
    inner.st.lock().unwrap().tabs.get_mut("A").unwrap().visible = true;
    rig.fb.complete(shots()[0].id, Reply::Ok(json!({ "data": "AAAA" })));
    tokio::time::timeout(Duration::from_secs(5), run).await.expect("the post copy ended").unwrap();
    assert_eq!(shots().len(), 1, "shots were sent after the user came to the tab");
    assert!(!inner.st.lock().unwrap().post_copies.contains_key("A"));
}

/// 다른 프로세스의 iframe(앱스토어 커넥트 안의 idmsa.apple.com 로그인 창)은 멈춘 채 붙는다. 도구를 심는 명령이 답하지 않아도(CDP 한 번에 30초까지 기다린다)
/// 한도(`events::RESUME_BOUND`) 안에 출발시켜야 로그인 창이 멈춰 서지 않는다. 심는 일이 나중에 끝나도 출발은 다시 보내지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_cross_origin_iframe_is_resumed_promptly_and_only_once() {
    let rig = Rig::new(&[("A", "https://appstoreconnect.apple.com/")]).await;
    let sess = rig.inner().session_of("A").unwrap();
    let stall = Arc::new(AtomicBool::new(true));
    rig.fb.set_hook({
        let stall = stall.clone();
        move |r| (r.session.as_deref() == Some("F1") && r.method != "Runtime.runIfWaitingForDebugger" && stall.load(Ordering::SeqCst)).then_some(Reply::Pending)
    });
    let resumes = || rig.fb.calls("Runtime.runIfWaitingForDebugger").into_iter().filter(|c| c.session.as_deref() == Some("F1")).count();
    let started = Instant::now();
    rig.fb.emit(
        Some(&sess),
        "Target.attachedToTarget",
        json!({ "sessionId": "F1", "targetInfo": { "targetId": "f1", "type": "iframe", "url": "https://idmsa.apple.com/appleauth/auth/authorize/signin" }, "waitingForDebugger": true }),
    );
    assert!(rig.until(|| resumes() > 0).await, "the stalled iframe was never resumed");
    assert!(started.elapsed() < Duration::from_secs(2), "the iframe was resumed only after {:?}", started.elapsed());
    assert!(rig.fb.calls("Network.enable").iter().any(|c| c.session.as_deref() == Some("F1")), "setup did not start before the resume");
    // 심는 일이 풀려 끝까지 간다: 출발은 그대로 한 번이다
    stall.store(false, Ordering::SeqCst);
    for c in rig.fb.calls("Network.enable").into_iter().filter(|c| c.session.as_deref() == Some("F1")) {
        rig.fb.complete(c.id, Reply::Ok(json!({})));
    }
    assert!(rig.until(|| rig.fb.calls("Target.setAutoAttach").iter().any(|c| c.session.as_deref() == Some("F1"))).await, "the iframe setup did not finish after the stall");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(resumes(), 1, "the iframe was resumed twice");
}

/// 도구를 제때 심은 iframe은 심은 뒤에 한 번만 출발시킨다(한도를 기다리지 않는다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_promptly_set_up_iframe_is_resumed_once_after_setup() {
    let rig = Rig::new(&[("A", "https://a.test/")]).await;
    let sess = rig.inner().session_of("A").unwrap();
    let started = Instant::now();
    rig.fb.emit(Some(&sess), "Target.attachedToTarget", json!({ "sessionId": "F2", "targetInfo": { "targetId": "f2", "type": "iframe", "url": "https://b.test/" }, "waitingForDebugger": true }));
    let of = |m: &str| rig.fb.calls(m).into_iter().filter(|c| c.session.as_deref() == Some("F2")).collect::<Vec<_>>();
    assert!(rig.until(|| !of("Runtime.runIfWaitingForDebugger").is_empty()).await, "the iframe was never resumed");
    assert!(started.elapsed() < crate::events::RESUME_BOUND, "a prompt setup waited for the bound");
    let auto = of("Target.setAutoAttach");
    assert!(!auto.is_empty() && auto[0].id < of("Runtime.runIfWaitingForDebugger")[0].id, "resumed before the tools were in place");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(of("Runtime.runIfWaitingForDebugger").len(), 1);
}

/// `no-store` 문서(은행·결제·계정 화면)에서 나간 쓰기 요청의 본문은 쥐지 않는다. 같은 요청 id의 앞선 건과 실패한 건은 그래도 지운다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_from_a_no_store_document_are_not_kept() {
    let rig = Rig::new(&[("A", "https://a.test/notes/1")]).await;
    let inner = rig.inner();
    let sess = inner.session_of("A").unwrap();
    let sent = |id: &str| {
        let p = json!({ "requestId": id, "frameId": "A", "type": "Fetch", "documentURL": "https://a.test/notes/1", "wallTime": 1.0,
            "request": { "url": "https://a.test/api/notes/save", "method": "POST", "headers": { "Content-Type": "application/json" }, "postData": "{\"body\":\"my draft\"}" } });
        inner.note_write(Some(&sess), "Network.requestWillBeSent", &p);
    };
    let ok = |id: &str| inner.note_write(Some(&sess), "Network.responseReceived", &json!({ "requestId": id, "response": { "status": 200 } }));
    let doc = |no_store: bool| {
        let mut st = inner.st.lock().unwrap();
        st.cur_loader.insert("A".into(), "L1".into());
        st.docs.insert("A".into(), vec![("L1".into(), crate::doc::DocInfo { post: false, no_store: Some(no_store), status: Some(200) })]);
    };
    doc(false);
    sent("r1");
    ok("r1");
    assert_eq!(inner.tab_saves("A").len(), 1, "an ordinary document's save is kept");
    doc(true);
    sent("r2");
    ok("r2");
    assert_eq!(inner.tab_saves("A").len(), 1, "a no-store document's write was kept");
    // 리다이렉트로 같은 요청이 다시 오면 앞선 건은 지운다
    sent("r1");
    assert!(inner.tab_saves("A").is_empty(), "the earlier entry for the same request stayed");
    assert!(inner.st.lock().unwrap().writes.get("A").is_none_or(|w| w.saves().is_empty()));
}

/// 도구를 심는 일이 `RESUME_BOUND`를 넘겨 먼저 출발한 다른 프로세스 iframe `F1`(탭 `A` 소속)을 만들고, 심는 일이 끝난 뒤 `FROM_START` 확인에 `probe`로 답한다.
/// `F1`의 가드(`js::GUARD`)는 `late`로 불렸을 때만 입력 중이라고 답한다. 출발시키는 순간 이 iframe이 이미 표시돼 있었는지를 함께 돌려준다.
async fn late_resumed_iframe(probe: &'static str) -> (Rig, bool) {
    let rig = Rig::new(&[("A", "https://appstoreconnect.apple.com/")]).await;
    let inner = rig.inner();
    let sess = inner.session_of("A").unwrap();
    let stall = Arc::new(AtomicBool::new(true));
    let marked = Arc::new(AtomicBool::new(false));
    rig.fb.set_hook({
        let (stall, marked, inner) = (stall.clone(), marked.clone(), inner.clone());
        let a_sess = sess.clone();
        move |r| {
            let tree = |id: &str| Reply::Ok(json!({ "frameTree": { "frame": { "id": id, "loaderId": "L1", "url": "https://idmsa.apple.com/" } } }));
            let expr = r.params["expression"].as_str().unwrap_or("");
            match (r.session.as_deref(), r.method.as_str()) {
                (Some("F1"), "Runtime.runIfWaitingForDebugger") => {
                    marked.store(inner.st.lock().unwrap().child_hooks_late.contains("F1"), Ordering::SeqCst);
                    None
                }
                (Some("F1"), "Runtime.evaluate") if expr == crate::js::FROM_START => Some(Reply::Ok(json!({ "result": { "value": probe } }))),
                (Some("F1"), "Runtime.evaluate") if expr.contains("\"holdMs\"") => Some(Reply::Ok(json!({ "result": { "value": { "dirty": expr.contains("\"late\":true") } } }))),
                (Some("F1"), "Page.getFrameTree") => Some(tree("f1")),
                (Some("F1"), _) if stall.load(Ordering::SeqCst) => Some(Reply::Pending),
                (Some(s), "Page.getFrameTree") if s == a_sess => Some(tree("A")),
                _ => None,
            }
        }
    });
    rig.fb.emit(
        Some(&sess),
        "Target.attachedToTarget",
        json!({ "sessionId": "F1", "targetInfo": { "targetId": "f1", "type": "iframe", "url": "https://idmsa.apple.com/appleauth/auth/authorize/signin" }, "waitingForDebugger": true }),
    );
    let resumed = || rig.fb.calls("Runtime.runIfWaitingForDebugger").into_iter().any(|c| c.session.as_deref() == Some("F1"));
    assert!(rig.until(resumed).await, "the stalled iframe was never resumed");
    // 심는 일이 풀려 끝까지 가면 컨트롤러가 이 iframe이 만져졌는지 묻는다. 심는 명령은 한꺼번에 보냈으므로 모두 답을 기다리고 있다
    stall.store(false, Ordering::SeqCst);
    for m in ["Network.enable", "Page.addScriptToEvaluateOnNewDocument", "Target.setAutoAttach"] {
        for c in rig.fb.calls(m).into_iter().filter(|c| c.session.as_deref() == Some("F1")) {
            rig.fb.complete(c.id, Reply::Ok(json!({})));
        }
    }
    let probed = || rig.fb.calls("Runtime.evaluate").iter().any(|c| c.session.as_deref() == Some("F1") && c.params["expression"].as_str() == Some(crate::js::FROM_START));
    assert!(rig.until(probed).await, "the late iframe was never asked whether it was touched");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let marked = marked.load(Ordering::SeqCst);
    (rig, marked)
}

/// 도구를 심는 일이 한도를 넘겨 먼저 출발한 iframe은 출발시키기 전에 늦은 것으로 표시한다(그 사이 사용자가 친 글을 도구가 못 봤을 수 있다).
/// 도구가 다 깔린 뒤 사용자가 만진 적이 없다고 확인되면(`from-start`) 표시를 풀고, 만졌으면 그 iframe이 떨어질 때까지 남겨 동결이 `late`로 확인한다.
/// 예전에는 표시가 없어 `late: false`로 확인했고, 먼저 출발한 iframe의 제어 양식에 친 글을 놓친 채 얼려 잃었다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_iframe_is_marked_before_resume_and_cleared_only_if_untouched() {
    let (rig, marked) = late_resumed_iframe("from-start").await;
    assert!(marked, "the iframe was resumed before it was marked late");
    assert!(!rig.inner().st.lock().unwrap().child_hooks_late.contains("F1"), "an iframe nobody touched stayed marked");

    let (rig, marked) = late_resumed_iframe("touched").await;
    let inner = rig.inner();
    assert!(marked, "the iframe was resumed before it was marked late");
    assert!(inner.st.lock().unwrap().child_hooks_late.contains("F1"), "a touched iframe was cleared");
    // 동결의 가드는 그 iframe을 `late`로 확인한다: 입력 중으로 보고 얼리지 않는다
    let guards = |late: bool| {
        rig.fb
            .calls("Runtime.evaluate")
            .iter()
            .filter(|c| c.session.as_deref() == Some("F1") && c.params["expression"].as_str().is_some_and(|e| e.contains("\"holdMs\"") && e.contains("\"late\":true") == late))
            .count()
    };
    assert_eq!(rig.ctl.freeze_now("A").await, FreezeOutcome::Skipped(Skip::FormInput), "a touched late iframe was frozen");
    assert!(guards(true) > 0, "the late iframe was checked without `late`");
    assert_eq!(guards(false), 0);
}

/// 늦게 붙은 iframe의 표시는 그 세션이 떨어지면 지운다. 같은 세션이 아닌 iframe의 표시는 그대로다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_late_mark_of_an_iframe_goes_when_its_session_detaches() {
    let (rig, marked) = late_resumed_iframe("touched").await;
    let inner = rig.inner();
    assert!(marked);
    inner.st.lock().unwrap().child_hooks_late.insert("OTHER".into());
    inner.st.lock().unwrap().child_sessions.insert("OTHER".into(), "A".into());
    rig.fb.emit(None, "Target.detachedFromTarget", json!({ "sessionId": "F1" }));
    assert!(rig.until(|| !inner.st.lock().unwrap().child_hooks_late.contains("F1")).await, "the mark outlived the session");
    assert!(inner.st.lock().unwrap().child_hooks_late.contains("OTHER"), "another iframe's mark was dropped");
    // 탭이 닫히면 그 탭 iframe의 표시도 정리된다
    inner.on_target_gone("A");
    let mut st = inner.st.lock().unwrap();
    st.prune_child_marks();
    assert!(st.child_hooks_late.is_empty(), "marks of a closed tab's iframes stayed");
}

/// 쓰기 요청의 본문을 쥘지는 요청을 보낸 프레임의 문서가 가른다(`State::frame_no_store`): 탭의 최상위 문서만 보면
/// (1) 캐시되는 페이지 안의 no-store iframe의 본문을 쥐고, (2) no-store 페이지 안의 캐시되는 편집기 iframe의 저장 근거를 버렸다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_is_kept_or_dropped_by_its_own_frames_document() {
    let rig = Rig::new(&[("A", "https://a.test/page")]).await;
    let inner = rig.inner();
    let sa = inner.session_of("A").unwrap();
    rig.fb.emit(Some(&sa), "Target.attachedToTarget", json!({ "sessionId": "K1", "waitingForDebugger": true,
        "targetInfo": { "targetId": "F1", "type": "iframe", "url": "https://widget.test/editor", "title": "", "attached": true } }));
    assert!(rig.until(|| { let st = inner.st.lock().unwrap(); st.child_sessions.contains_key("K1") && st.child_frames.contains_key("K1") }).await);
    let top = |no_store: bool| {
        let mut st = inner.st.lock().unwrap();
        st.cur_loader.insert("A".into(), "L1".into());
        st.docs.insert("A".into(), vec![("L1".into(), crate::doc::DocInfo { post: false, no_store: Some(no_store), status: Some(200) })]);
    };
    // 그 iframe 문서의 응답(`Cache-Control`)을 그 세션의 이벤트로 알린다
    let frame_doc = |cache_control: &str| {
        let p = json!({ "requestId": "doc", "frameId": "F1", "loaderId": "LF", "type": "Document", "response": { "status": 200, "headers": { "Cache-Control": cache_control } } });
        inner.note_network(Some("K1"), "Network.responseReceived", &p);
    };
    let save = |session: &str, frame: &str, id: &str| {
        let p = json!({ "requestId": id, "frameId": frame, "type": "Fetch", "documentURL": "https://widget.test/editor", "wallTime": 1.0,
            "request": { "url": "https://widget.test/api/notes/save", "method": "POST", "headers": { "Content-Type": "application/json" }, "postData": "{\"body\":\"my draft\"}" } });
        inner.note_write(Some(session), "Network.requestWillBeSent", &p);
        inner.note_write(Some(session), "Network.responseReceived", &json!({ "requestId": id, "response": { "status": 200 } }));
    };
    let kept = |frame: &str| inner.tab_saves("A").iter().filter(|w| w["frame"] == frame).count();
    // 1) 캐시되는 최상위 페이지 + no-store iframe: iframe의 본문을 쥐지 않는다
    top(false);
    frame_doc("no-store");
    save("K1", "F1", "w1");
    assert_eq!(kept("F1"), 0, "a no-store iframe's write was kept under a cacheable page");
    // 2) no-store 최상위 페이지 + 캐시되는 편집기 iframe: iframe의 저장은 쥔다
    top(true);
    frame_doc("max-age=60");
    save("K1", "F1", "w2");
    assert_eq!(kept("F1"), 1, "a cacheable editor iframe's save was dropped under a no-store page");
    // 응답을 아직 못 본 iframe은 주 문서와 무관하다(다른 프로세스 세션): 쥔다. 탭 세션이 보낸 하위 프레임은 주 문서를 따른다
    inner.st.lock().unwrap().frame_no_store.clear();
    save("K1", "F1", "w3");
    assert_eq!(kept("F1"), 2, "an unknown out-of-process frame followed the page's no-store");
    save(&sa, "SUB", "w4");
    assert_eq!(kept("SUB"), 0, "an unknown same-process subframe ignored the page's no-store");
    // 그 iframe이 떨어지면 표시도 지운다
    frame_doc("no-store");
    assert!(inner.st.lock().unwrap().frame_no_store.contains_key(&("A".to_string(), "F1".to_string())));
    rig.fb.emit(None, "Target.detachedFromTarget", json!({ "sessionId": "K1" }));
    assert!(rig.until(|| !inner.st.lock().unwrap().frame_no_store.contains_key(&("A".to_string(), "F1".to_string()))).await, "the frame's mark outlived its session");
}
