//! 렌더러 버리기 흐름 시험. 가짜 브라우저(`fakebrowser`) 위에서 컨트롤러를 돌려, 크로미움이 탭의 화면을 새 대상으로 바꿔 끼우는 순서와
//! 그 사이에 끼어드는 일(다시 불러오기, 에이전트 사용, 확장 호출 실패)을 재현한다. 시험마다 어느 결함을 잡는지 적어 둔다.
use crate::controller::{Controller, Inner};
use crate::fakebrowser::{EXT_WORKER, FakeBrowser, Reply, Req};
use crate::page_server::{FETCH_BASE, FetchServer};
use crate::session::SavedNav;
use crate::settings::Settings;
use crate::{frozen_url, util};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Extra = Arc<Mutex<Option<Box<dyn Fn(&Req) -> Option<Reply> + Send + Sync>>>>;

struct Rig {
    fb: FakeBrowser,
    ctl: Controller,
    /// 시험이 요청별 답을 바꾸는 자리. 먼저 불린다.
    extra: Extra,
    /// 확장이 "아직 버려진 채"라고 답할 대상과 그중 활성인 대상.
    still: Arc<Mutex<(Vec<String>, Vec<String>)>>,
    /// 그중 크로미움이 아직 불러오기를 시작하지 않은 활성 대상(`idle`).
    idle: Arc<Mutex<Vec<String>>>,
    /// 버리기 요청이 오면 `(옛 id) → (새 id)`로 바꿔 끼운다.
    swaps: Arc<Mutex<Vec<(String, String)>>>,
}

fn expr(r: &Req) -> &str {
    r.params["expression"].as_str().unwrap_or("")
}

fn value(v: Value) -> Reply {
    Reply::Ok(json!({ "result": { "type": "string", "value": v } }))
}

fn nav(url: &str) -> SavedNav {
    SavedNav { url: url.into(), title: String::new(), post: false }
}

impl Rig {
    /// 자리표시 동결 화면인 탭들(`(대상 id, 원래 주소)`)을 가진 가짜 브라우저에 컨트롤러를 붙인다. 버리기를 켠다.
    async fn new(tabs: &[(&str, &str)]) -> Rig {
        Rig::with(tabs, |_| {}).await
    }

    /// `new`에 설정을 더 고칠 길을 준다. 살려 두기(`keep_next_copies`)와 미리 불러오기는 이 시험들이 다루는 일이 아니라 끈다.
    async fn with(tabs: &[(&str, &str)], tune: impl FnOnce(&mut Settings)) -> Rig {
        let (fb, link) = FakeBrowser::new();
        for (i, (id, orig)) in tabs.iter().enumerate() {
            fb.add_page(id, &frozen_url::build_lazy(FETCH_BASE, &format!("c{i}"), orig, "title"), "title");
        }
        let data = std::env::temp_dir().join(format!("trcore-discard-{}-{}", std::process::id(), util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let mut s = Settings { data_dir: data, auto: false, grace_ms: 0, tick_ms: 600_000, dwell_revive_ms: 0, discard_frozen: true, keep_next_copies: 0, prewarm_after_ms: 0, ..Settings::default() };
        tune(&mut s);
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let rig = Rig { fb, ctl, extra: Default::default(), still: Default::default(), idle: Default::default(), swaps: Default::default() };
        rig.install_hook();
        for (id, _) in tabs {
            let id = id.to_string();
            assert!(rig.until(|| rig.ctl.list_tabs().iter().any(|t| t.id == id && t.attached)).await, "tab {id} did not attach");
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

    fn install_hook(&self) {
        let (fb, extra, still, swaps, idle) = (self.fb.clone(), self.extra.clone(), self.still.clone(), self.swaps.clone(), self.idle.clone());
        self.fb.set_hook(move |r| {
            if let Some(f) = extra.lock().unwrap().as_ref() {
                if let Some(reply) = f(r) {
                    return Some(reply);
                }
            }
            let on_ext = r.session.as_deref().is_some_and(|s| fb.target_of(s).as_deref() == Some(EXT_WORKER));
            if !(on_ext && r.method == "Runtime.evaluate") {
                return None;
            }
            let e = expr(r);
            if e.contains("chrome.tabs.discard") {
                // 크로미움이 탭의 화면을 새 대상으로 바꿔 끼운다: 새 대상이 나타나고 옛 대상이 사라진다
                let target = e.split("const target = \"").nth(1).and_then(|s| s.split('"').next()).unwrap_or("").to_string();
                let new = swaps.lock().unwrap().iter().find(|(old, _)| *old == target).map(|(_, new)| new.clone())?;
                let url = fb.page_url(&target).unwrap_or_default();
                fb.created(&new, &url, "title");
                fb.destroyed(&target);
                return Some(value(json!(json!({ "ok": true, "target": new }).to_string())));
            }
            if e.contains("discarded: true") {
                let (still, active) = still.lock().unwrap().clone();
                let idle = idle.lock().unwrap().clone();
                return Some(value(json!(json!({ "still": still, "active": active, "idle": idle }).to_string())));
            }
            Some(value(json!("ok")))
        });
    }

    /// 이 탭을 버릴 수 있는 모습으로 만든다(보이지 않은 지 오래됐다).
    fn quiet(&self, id: &str) {
        let mut st = self.ctl.0.st.lock().unwrap();
        st.discard_since.insert(id.to_string(), 0);
        if let Some(t) = st.tabs.get_mut(id) {
            t.last_active = 0;
            t.visible = false;
        }
    }

    fn will_swap(&self, old: &str, new: &str) {
        self.swaps.lock().unwrap().push((old.into(), new.into()));
    }

    /// 확장에 보낸 "버려라" 요청의 수.
    fn discard_commands(&self) -> usize {
        self.fb.calls("Runtime.evaluate").iter().filter(|r| expr(r).contains("chrome.tabs.discard")).count()
    }

    /// 버리기를 한 번 돌리고(맡기 → 버리기) 끝나기를 기다린다.
    async fn discard_once(&self, id: &str) {
        self.quiet(id);
        let me = self.inner();
        let id = id.to_string();
        let claimed = me.claim_discard();
        assert_eq!(claimed.as_deref(), Some(id.as_str()), "the tab was not picked for discarding");
        me.discard(&id).await;
    }
}

fn orig_of(tab: &str) -> String {
    format!("https://site.test/{tab}")
}

/// 결함 2: 버리면 뒤로/앞으로 가기 기록이 세션에서 사라졌다(새 id로 옮기지 않아 빈 기록이 저장됐다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discard_keeps_the_back_forward_history_in_the_saved_session() {
    let rig = Rig::new(&[("T1", &orig_of("T1"))]).await;
    rig.will_swap("T1", "T2");
    {
        let mut st = rig.ctl.0.st.lock().unwrap();
        st.history.insert("T1".into(), (vec![nav("https://site.test/a"), nav(&orig_of("T1")), nav("https://site.test/c")], 1));
        st.history_dirty.insert("T1".into());
        st.history_built.insert("T1".into());
    }
    let saved = |inner: &Inner| inner.snapshot().windows.iter().flat_map(|w| w.tabs.iter()).map(|t| (t.history.len(), t.index)).collect::<Vec<_>>();
    assert_eq!(saved(&rig.inner()), vec![(3, 1)], "precondition: the live tab saves its history");

    rig.discard_once("T1").await;
    assert!(rig.until(|| rig.ctl.list_tabs().iter().any(|t| t.id == "T2")).await, "the tab continues as T2");

    assert_eq!(saved(&rig.inner()), vec![(3, 1)], "the discarded tab still saves its back/forward history");
    let st = rig.ctl.0.st.lock().unwrap();
    assert!(st.history_dirty.contains("T2") && st.history_built.contains("T2") && !st.history.contains_key("T1"));
}

/// 결함 5: 확장 호출이 실패하면 세션을 잊기만 하고 떼지 않아, 다시 붙을 때마다 DevTools 세션이 하나씩 남았다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_extension_call_detaches_the_devtools_session() {
    let rig = Rig::new(&[("T1", &orig_of("T1"))]).await;
    rig.will_swap("T1", "T2");
    let fb = rig.fb.clone();
    *rig.extra.lock().unwrap() = Some(Box::new(move |r| {
        let on_ext = r.session.as_deref().is_some_and(|s| fb.target_of(s).as_deref() == Some(EXT_WORKER));
        (on_ext && r.method == "Runtime.evaluate" && expr(r).contains("chrome.tabs.discard")).then(|| Reply::Err("the worker went away".into()))
    }));
    rig.discard_once("T1").await;
    assert_eq!(rig.fb.calls("Runtime.evaluate").iter().filter(|r| expr(r).contains("chrome.tabs.discard")).count(), 1, "the call was made and failed");
    assert!(rig.inner().st.lock().unwrap().discard_sess.is_none(), "the session is forgotten");
    assert!(rig.fb.extension_sessions().is_empty(), "and detached, not left attached to the extension worker");
    assert!(rig.ctl.list_tabs().iter().any(|t| t.id == "T1"), "the tab is untouched");
}

/// 결함 5: 앱이 끝날 때 확장 서비스 워커에 붙은 버리기용 세션이 남았다(확장 다리 세션만 뗐다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_detaches_the_extension_session_used_for_discarding() {
    let rig = Rig::new(&[("T1", &orig_of("T1"))]).await;
    rig.will_swap("T1", "T2");
    rig.discard_once("T1").await;
    assert_eq!(rig.fb.extension_sessions().len(), 1, "the discard call left one session on the extension worker");
    rig.ctl.close_agent_tabs();
    assert!(rig.until(|| rig.fb.extension_sessions().is_empty()).await, "the session is detached when the app ends");
    assert!(rig.inner().st.lock().unwrap().discard_sess.is_none());
}

/// 결함 5: 주기 작업·감시·이벤트가 한꺼번에 확장 세션을 찾으면 둘 다 붙어 하나가 어디에도 적히지 못한 채 남았다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_callers_share_one_extension_session() {
    let rig = Rig::new(&[("T1", &orig_of("T1"))]).await;
    let me = rig.inner();
    let (a, b, c) = tokio::join!(me.discard_session(), me.discard_session(), me.discard_session());
    assert!(a.is_some() && a == b && b == c, "all callers got the same session");
    assert_eq!(rig.fb.extension_sessions().len(), 1, "only one attach was made");
}

/// `window.name` 확인(버리기 앞의 비동기 일)에 답하지 않고 붙들어 둔다. 붙든 요청의 번호가 들어오기를 기다릴 수 있다.
fn hold_window_name(rig: &Rig) -> Arc<Mutex<Option<u64>>> {
    let held = Arc::new(Mutex::new(None));
    let h = held.clone();
    *rig.extra.lock().unwrap() = Some(Box::new(move |r| {
        (r.method == "Runtime.evaluate" && expr(r) == "window.name").then(|| {
            *h.lock().unwrap() = Some(r.id);
            Reply::Pending
        })
    }));
    held
}

/// 결함 3: 버리기를 맡은 뒤 사용자나 에이전트가 그 탭을 되살렸는데도(앞선 비동기 일이 끝난 뒤) 버리기 명령을 보내 되살린 페이지를 없앴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_revived_while_the_discard_was_pending_is_not_discarded() {
    let orig = orig_of("T1");
    let rig = Rig::new(&[("T1", &orig)]).await;
    rig.will_swap("T1", "T2");
    let held = hold_window_name(&rig);
    rig.quiet("T1");
    let me = rig.inner();
    assert_eq!(me.claim_discard().as_deref(), Some("T1"));
    let task = tokio::spawn({
        let me = me.clone();
        async move { me.discard("T1").await }
    });
    let req = {
        assert!(rig.until(|| held.lock().unwrap().is_some()).await, "the discard is waiting on the window.name check");
        held.lock().unwrap().unwrap()
    };

    // 그 사이 되살림이 시작돼 새 문서로 넘어갔다
    me.revive("T1").await.expect("revive");
    rig.fb.changed("T1", &orig, "title");
    assert!(rig.until(|| !me.st.lock().unwrap().frozen.contains_key("T1")).await, "the tab left the frozen screen");
    rig.fb.complete(req, Reply::Ok(json!({ "result": { "type": "string", "value": "" } })));
    task.await.unwrap();

    assert_eq!(rig.discard_commands(), 0, "the revived page was not sent to the browser to be discarded");
    assert!(rig.ctl.list_tabs().iter().any(|t| t.id == "T1"), "the revived tab keeps its id");
    assert!(!me.st.lock().unwrap().discarded.contains("T2") && me.st.lock().unwrap().discarding.is_empty());
}

/// 결함 3: 에이전트가 쓰겠다고 알린(`mark_busy`) 탭을 버리기가 앞선 비동기 일이 끝난 뒤 그대로 버렸다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_an_agent_leased_while_the_discard_was_pending_is_not_discarded() {
    let rig = Rig::new(&[("T1", &orig_of("T1"))]).await;
    rig.will_swap("T1", "T2");
    let held = hold_window_name(&rig);
    rig.quiet("T1");
    let me = rig.inner();
    assert_eq!(me.claim_discard().as_deref(), Some("T1"));
    let task = tokio::spawn({
        let me = me.clone();
        async move { me.discard("T1").await }
    });
    assert!(rig.until(|| held.lock().unwrap().is_some()).await);
    let req = held.lock().unwrap().unwrap();

    rig.ctl.mark_busy("T1", 60_000);
    rig.fb.complete(req, Reply::Ok(json!({ "result": { "type": "string", "value": "" } })));
    task.await.unwrap();

    assert_eq!(rig.discard_commands(), 0, "a leased tab is not discarded");
    assert!(rig.ctl.list_tabs().iter().any(|t| t.id == "T1"));
}

/// 결함 3: 버리라는 명령이 이미 나간 뒤에 오는 되살림은 옛 대상에서 일하지 말고, 버리기가 끝나기를 기다렸다가 새 대상을 불러와 이어 가야 한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revive_during_an_in_flight_discard_waits_and_continues_on_the_new_target() {
    let orig = orig_of("T1");
    let rig = Rig::new(&[("T1", &orig)]).await;
    let sent = Arc::new(Mutex::new(None));
    {
        let (fb, sent) = (rig.fb.clone(), sent.clone());
        *rig.extra.lock().unwrap() = Some(Box::new(move |r| {
            let on_ext = r.session.as_deref().is_some_and(|s| fb.target_of(s).as_deref() == Some(EXT_WORKER));
            (on_ext && r.method == "Runtime.evaluate" && expr(r).contains("chrome.tabs.discard")).then(|| {
                *sent.lock().unwrap() = Some(r.id);
                Reply::Pending
            })
        }));
    }
    rig.quiet("T1");
    let me = rig.inner();
    assert_eq!(me.claim_discard().as_deref(), Some("T1"));
    let discarding = tokio::spawn({
        let me = me.clone();
        async move { me.discard("T1").await }
    });
    assert!(rig.until(|| sent.lock().unwrap().is_some()).await, "the discard command is on its way");
    let cmd = sent.lock().unwrap().unwrap();

    let reviving = tokio::spawn({
        let me = me.clone();
        async move { me.revive("T1").await }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!reviving.is_finished(), "the revive waits for the discard outcome instead of acting on the old target");

    // 크로미움이 탭의 화면을 바꿔 끼웠다
    rig.fb.created("T2", &rig.fb.page_url("T1").unwrap(), "title");
    rig.fb.destroyed("T1");
    rig.fb.complete(cmd, value(json!(json!({ "ok": true, "target": "T2" }).to_string())));
    discarding.await.unwrap();
    reviving.await.unwrap().expect("revive");

    let revived_on: Vec<Option<String>> = rig
        .fb
        .calls("Runtime.evaluate")
        .iter()
        .filter(|r| expr(r).contains("location.replace"))
        .map(|r| r.session.as_deref().and_then(|s| rig.fb.target_of(s)))
        .collect();
    assert_eq!(revived_on, [Some("T2".to_string())], "the original address was opened on the tab's new target");
}

/// 복사본이 있는 동결 화면 탭으로 바꾼다(저장 위치는 세로 100).
fn give_copy(rig: &Rig, id: &str, orig: &str) {
    use crate::store::{Fidelity, Layers, Meta, PageText, Tile};
    let meta = Meta {
        id: "cp1".into(), target_id: id.into(), url: orig.into(), title: "t".into(), favicon: String::new(), ts: 1, scroll_x: 0, scroll_y: 100,
        vw: 1000, vh: 800, dpr: 1.0, page_w: 1000, page_h: 3000, full_h: 3000, tiles: vec![Tile { y: 0, h: 3000, ok: true }], overlay: None, bytes: 10,
        fid: Fidelity::default(), no_store: false, post: false, retired: None, hybrid: None, zoom: None,
    };
    rig.inner().store.save(meta, &Layers::default(), &PageText::default(), &[]).unwrap();
    rig.fb.changed(id, &frozen_url::build(FETCH_BASE, "cp1", orig), "t");
}

fn metrics_at(href: &str, y: i64) -> Value {
    json!({ "href": href, "x": 0, "y": y, "vw": 1000, "vh": 800, "dpr": 1, "vis": "hidden", "ready": "complete", "us": false })
}

/// 결함 6: 버리면 읽던 위치를 잃고 복사본을 처음 얼린 자리로 되돌아갔다(되살릴 때도 사용자가 옮긴 줄 모르고 저장 위치로 갔다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_discard_keeps_where_the_user_stopped_reading_in_the_frozen_copy() {
    let orig = orig_of("T1");
    let rig = Rig::new(&[("T1", &orig)]).await;
    give_copy(&rig, "T1", &orig);
    assert!(rig.until(|| rig.inner().st.lock().unwrap().frozen.get("T1").is_some_and(|f| !f.lazy)).await, "T1 shows the copy");
    // 사용자가 복사본을 저장 위치(100)에서 700까지 내려 읽었다
    let frozen = frozen_url::build(FETCH_BASE, "cp1", &orig);
    rig.fb.set_metrics("T1", metrics_at(&frozen, 700));
    rig.fb.set_metrics("T2", metrics_at(&frozen, 0));
    rig.inner().st.lock().unwrap().frozen.get_mut("T1").unwrap().home = Some(crate::controller::Home { x: 0, y: 100, vw: 1000, vh: 800 });

    rig.will_swap("T1", "T2");
    rig.discard_once("T1").await;
    assert!(rig.until(|| rig.inner().st.lock().unwrap().discarded.contains("T2")).await);

    // 다시 보면 크로미움이 복사본을 처음부터 그린다: 앱이 읽던 위치(700)로 돌려 놓아야 한다
    assert!(rig.inner().ensure_live("T2", false).await);
    let scrolled = |fb: &FakeBrowser| -> Vec<String> {
        fb.calls("Runtime.evaluate").iter().map(|r| expr(r).to_string()).filter(|e| e.starts_with(&format!("({})(", crate::revive::COPY_HOME))).filter_map(|e| e.rsplit_once(")(").map(|(_, a)| a.to_string())).collect()
    };
    rig.fb.set_metrics("T2", metrics_at(&frozen, 700));
    rig.inner().go_home("T2").await;
    assert_eq!(scrolled(&rig.fb).last().map(String::as_str), Some("0,700,true)"), "the new screen is scrolled to where the user stopped, not the freeze position");

    // 되살릴 때도 그 자리(사용자가 옮기지 않은 채 읽던 위치)에서 이어 간다
    rig.inner().revive("T2").await.expect("revive");
    let at = rig.inner().st.lock().unwrap().restore.get("T2").map(|r| (r.x, r.y));
    assert_eq!(at, Some((0, 700)), "the revived page is restored to the reading position");
}

/// 결함 7: 버려진 탭은 세션이 붙지 않은 탭이라 창 소속을 다시 묻는 대상에서 빠졌다. 버려진 탭을 다른 창으로 옮겨도 낡은 창에 남은 채 세션에 저장됐다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_discarded_tab_moved_to_another_window_is_followed_by_the_window_check() {
    let rig = Rig::new(&[("T1", &orig_of("T1"))]).await;
    rig.will_swap("T1", "T2");
    rig.discard_once("T1").await;
    assert!(rig.until(|| rig.inner().st.lock().unwrap().discarded.contains("T2")).await);
    let window = |id: &str| rig.ctl.list_tabs().iter().find(|t| t.id == id).map(|t| t.window_id);
    assert_eq!(window("T2"), Some(1));

    rig.fb.set_window("T2", 2);
    rig.inner().st.lock().unwrap().window_check.insert("T2".into());
    rig.inner().refresh_windows().await;
    assert_eq!(window("T2"), Some(2), "the periodic window check asked the browser about the discarded tab");

    // 끝내기 직전의 전체 확인도 같다
    rig.fb.set_window("T2", 3);
    rig.inner().refresh_windows_all().await;
    assert_eq!(window("T2"), Some(3), "the check at quit covers discarded tabs");
}

/// 결함 7: 아직 붙지 않은 탭(막 열렸다)의 창 확인을 묻지도 않고 버렸다. 물을 수 없는 탭의 확인은 남겨 두고, 버려진 탭은 물을 대상이다.
#[test]
fn window_checks_cover_discarded_tabs_and_keep_what_cannot_be_asked_yet() {
    let mut st = crate::controller::State::default();
    for id in ["live", "opening", "discarded", "unknown"] {
        st.tabs.upsert(id, "https://a.com/", "", None, 0);
    }
    st.tabs.get_mut("live").unwrap().attached = true;
    // 창 번호를 이미 아는 채 아직 붙지 않은 탭만 확인을 미룬다. 창 번호를 모르는 탭(0)은 붙기 전에도 묻는다: 모르는 채 저장되면 혼자만의 창이 된다
    st.tabs.get_mut("opening").unwrap().window_id = 5;
    st.discarded.insert("discarded".into());
    for id in ["opening", "discarded", "closed"] {
        st.window_check.insert(id.into());
    }
    let mut ids = crate::pins::pick_window_checks(&mut st, usize::MAX);
    ids.sort();
    assert_eq!(ids, ["discarded", "live", "unknown"], "the discarded tab and the one without a window id are asked, the not yet attached one with a known window is not");
    assert!(st.window_check.contains("opening") && !st.window_check.contains("discarded") && !st.window_check.contains("closed"), "an unaskable tab's check waits; a closed tab's check is dropped");
}

/// 결함 4: 프로그램이 탭을 앞으로 가져오면(`Controller::activate`) 렌더러가 붙기도 전에 버려진 표시가 지워져, 되살림이 "붙지 않은 탭"으로 실패했다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activating_a_discarded_tab_keeps_it_on_the_wake_path_until_it_is_attached() {
    let rig = Rig::new(&[("T1", &orig_of("T1"))]).await;
    rig.will_swap("T1", "T2");
    rig.discard_once("T1").await;
    assert!(rig.until(|| rig.inner().st.lock().unwrap().discarded.contains("T2")).await, "T2 is a discarded tab");

    rig.ctl.activate("T2").await.expect("activate");
    assert!(rig.inner().st.lock().unwrap().discarded.contains("T2"), "the marker stays until the renderer is attached");

    assert!(rig.inner().ensure_live("T2", false).await, "the tab wakes up");
    let inner = rig.inner();
    let st = inner.st.lock().unwrap();
    assert!(st.session_of_tab.contains_key("T2") && !st.discarded.contains("T2"), "attached, and no longer marked as discarded");
}

/// 활성인데 렌더러가 없고 크로미움이 불러오기를 시작하지 않은 탭은 0.1초를 기다리지 않고 곧바로 다시 불러온다(그 0.1초가 그대로 흰 화면이었다).
/// 크로미움이 이미 불러오는 중이면(`idle`이 아니다) 다시 불러오라고 하지 않는다: 불러오기가 두 번이 된다. 그래도 그대로이면 0.1초 뒤에 불러온다(옛 길).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_active_discarded_tab_is_reloaded_at_once_unless_chromium_is_already_loading_it() {
    let rig = Rig::new(&[("T1", &orig_of("T1"))]).await;
    rig.will_swap("T1", "T2");
    rig.discard_once("T1").await;
    assert!(rig.until(|| rig.inner().st.lock().unwrap().discarded.contains("T2")).await, "T2 is a discarded tab");
    let reloads = || rig.fb.calls("Runtime.evaluate").iter().filter(|r| expr(r).contains("chrome.tabs.reload")).count();
    // 불러오는 중: 곧바로 다시 불러오지 않는다
    *rig.still.lock().unwrap() = (vec!["T2".into()], vec!["T2".into()]);
    rig.inner().wake_discarded().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(reloads(), 0, "chromium is loading it itself: a reload now would load it twice");
    assert!(rig.until(|| reloads() == 1).await, "if it is still without a renderer 100 ms later it is reloaded after all");
    // 불러오지 않고 있다: 곧바로(같은 탭에 다시 불러오게 하는 최소 간격 `KICK_GAP_MS`가 지난 뒤)
    tokio::time::sleep(Duration::from_millis(600)).await;
    *rig.idle.lock().unwrap() = vec!["T2".into()];
    rig.inner().wake_discarded().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(reloads(), 2, "not loading: reloaded within 50 ms, without the 100 ms wait");
    // 렌더러가 붙지 않아도 같은 탭에 요청이 쏟아지지 않는다
    rig.inner().wake_discarded().await;
    rig.inner().wake_discarded().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(reloads(), 2, "no reload storm for a tab that stays without a renderer");
    // 곧바로를 끄면 옛 길(기다린 뒤)이다
    tokio::time::sleep(Duration::from_millis(600)).await;
    let mut s = rig.inner().settings();
    s.wake_at_once = false;
    *rig.inner().settings.write().unwrap() = s;
    rig.inner().wake_discarded().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(reloads(), 2, "with the switch off it waits");
    assert!(rig.until(|| reloads() == 3).await);
}

/// 활성 탭의 양옆 탭은 렌더러를 버리지 않는다(다시 볼 때 흰 화면이 비치지 않게). 한도를 넘는 탭과 메모리 예산을 넘었을 때는 평소처럼 버린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tabs_next_to_the_active_one_keep_their_renderer_until_memory_runs_short() {
    let rig = Rig::with(&[("A", &orig_of("A")), ("B", &orig_of("B")), ("C", &orig_of("C")), ("D", &orig_of("D"))], |s| s.keep_next_copies = 4).await;
    let inner = rig.inner();
    {
        let mut st = inner.st.lock().unwrap();
        for (i, id) in ["A", "B", "C", "D"].iter().enumerate() {
            let t = st.tabs.get_mut(id).unwrap();
            t.strip = Some(i as i64);
            t.window_id = 1;
            t.visible = *id == "C";
            t.last_active = 0;
            st.discard_since.insert(id.to_string(), 0);
        }
    }
    let me = rig.inner();
    // 맡지 못한 탭은 "보이지 않은 지 얼마나 됐나"가 지워지므로 맡을 때마다 오래된 것으로 되돌린다
    let quiet = |me: &Arc<Inner>| {
        let mut st = me.st.lock().unwrap();
        for id in ["A", "B", "D"] {
            st.discard_since.insert(id.to_string(), 0);
        }
    };
    // C가 활성이다: 오른쪽 D, 왼쪽 B, 최근에 본 A(처음 만든 순서의 맨 앞)가 후보다. 모두 살려 둔다
    assert_eq!(me.claim_discard(), None, "the neighbours and the last viewed are kept");
    {
        let st = me.st.lock().unwrap();
        let mut keep: Vec<&String> = st.keep_next.iter().collect();
        keep.sort();
        assert_eq!(keep, ["A", "B", "D"]);
    }
    // 합계 한도 1: 오른쪽 이웃 D만 남는다
    let mut s = me.settings();
    s.keep_next_copies = 1;
    *me.settings.write().unwrap() = s;
    quiet(&me);
    assert_eq!(me.claim_discard().as_deref(), Some("A"), "only the right neighbour D is kept now");
    me.st.lock().unwrap().discarding.clear();
    me.st.lock().unwrap().discard_retry.insert("A".into(), u64::MAX);
    quiet(&me);
    assert_eq!(me.claim_discard().as_deref(), Some("B"));
    me.st.lock().unwrap().discarding.clear();
    me.st.lock().unwrap().discard_retry.insert("B".into(), u64::MAX);
    quiet(&me);
    assert_eq!(me.claim_discard(), None, "D is kept, C is the visible tab");
    // 메모리 예산을 넘었다: 모두 풀어 평소처럼 버린다
    me.st.lock().unwrap().last_plan.over = true;
    me.st.lock().unwrap().discard_retry.clear();
    quiet(&me);
    assert_eq!(me.claim_discard().as_deref(), Some("A"));
    assert!(me.st.lock().unwrap().keep_next.is_empty(), "under memory pressure nothing is kept");
}
