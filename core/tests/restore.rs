//! 세션 복원 시험: 키를 늦게 받는 순서, 종료 때의 마지막 저장, 되살린 기록의 자리, 남겨 둔 지난 세션, 지우기, 번들 확장(핀·탭 그룹 다리)의 연결.
//! 헤드리스 Chrome for Testing(`--headless=new`, 임시 프로필)을 CDP로 다룬다. 창을 띄우지 않는다.
//! 실행: `cargo test --test restore [-- <이름 일부>]`.
//!
//! 한 시험이 하나의 결함을 지킨다:
//! - `late_key_*`: 키체인을 늦게 받아도 옛 세션·보관 목록을 덮어쓰지 않고(쓰기를 막은 채 먼저 읽고 합친다), 종료 중에 받아도 마지막 세션이 남는다.
//! - `final_save_*`: 끝내기 직전의 이동·기록이 마지막 저장에 담긴다.
//! - `history_rebuild_*`: 기록을 쌓는 동안 보이는 탭이 자리표시 화면을 되살리지 않고, 현재 항목에서 끝나며 스크롤이 돌아온다.
//! - `previous_session_*`: 남겨 둔 지난 세션은 이어서 열기로 바꿔도 지워지지 않고, 지우기는 이 파일도 지운다.
//! - `restore_releases_*`: 되살리는 창은 그 창의 탭을 모두 만든 뒤에야 보이고(`WindowHold`), 탭은 저장된 창에 그대로 들어간다.
//! - `bridge_*`: 확장 다리는 겹쳐 붙지 않고, 끝날 때 모두 떼고, 쉬는 중이어도 다시 깨운다.
mod support;

use serde_json::{Value, json};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, temp_dir};
use tabripple_core::cdp::Cdp;
use tabripple_core::frozen_url;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::session::{self, SavedNav, SavedSession, SavedTab, SavedWindow, Startup};
use tabripple_core::transport::connect_ws;
use tabripple_core::vault::{self, KeyBytes, KeyError, KeyProvider, Vault};
use tabripple_core::{Controller, Settings};

type Res = Result<String, String>;

const KEY: [u8; vault::KEY_LEN] = [0x5a; vault::KEY_LEN];

fn ensure(cond: bool, msg: impl Into<String>) -> Result<(), String> {
    if cond { Ok(()) } else { Err(msg.into()) }
}

async fn wait_for<F, Fut>(ms: u64, mut f: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if f().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// 늘 같은 키를 내주는 키체인 흉내.
struct Fixed;

impl KeyProvider for Fixed {
    fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
        Ok(vault::key_from(&KEY))
    }
}

struct Env {
    chrome: Chrome,
    ctl: Controller,
    cdp: Cdp,
    fx: Arc<Fixtures>,
    data: PathBuf,
    vault: Vault,
}

impl Env {
    /// `vault`로 컨트롤러를 시작한다. `data`가 있으면 그 폴더(이전 실행이 남긴 파일)를 쓴다. `args`는 크롬 명령줄에 더한다.
    async fn start(fx: &Arc<Fixtures>, args: &[&str], vault: Vault, data: Option<PathBuf>, tweak: impl FnOnce(&mut Settings)) -> Env {
        let chrome = Chrome::launch(args);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        let data = data.unwrap_or_else(|| temp_dir("data"));
        let mut s = Settings { data_dir: data.clone(), auto: false, grace_ms: 0, tick_ms: 300, dwell_revive_ms: 0, restore_session: true, vault: vault.clone(), ..Settings::default() };
        tweak(&mut s);
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let cdp = ctl.cdp().clone();
        Env { chrome, ctl, cdp, fx: fx.clone(), data, vault }
    }

    async fn ready(&self, id: &str) {
        let ok = wait_for(20_000, || async { self.ctl.list_tabs().iter().any(|t| t.id == id && t.attached) }).await;
        assert!(ok, "tab {id} not ready");
        sleep(300).await;
    }

    async fn open(&self, path: &str) -> String {
        let id = self.ctl.open(&self.fx.url(path), false).await.unwrap();
        self.ready(&id).await;
        id
    }

    async fn session_of(&self, id: &str) -> String {
        let r = self.cdp.browser("Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await.unwrap();
        r["sessionId"].as_str().unwrap().to_string()
    }

    /// 탭의 이동 기록(주소들, 현재 자리). 탭이 문서를 바꾸는 중이면 `Not attached to an active page`가 나므로 잠시 다시 해 본다. 끝내 못 읽으면 빈 기록.
    async fn history(&self, id: &str) -> (Vec<String>, i64) {
        for _ in 0..20 {
            let Some(s) = self.cdp.browser("Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await.ok().and_then(|r| r["sessionId"].as_str().map(String::from)) else {
                sleep(100).await;
                continue;
            };
            if let Ok(h) = self.cdp.page(&s, "Page.getNavigationHistory", json!({})).await {
                let urls = h["entries"].as_array().into_iter().flatten().map(|e| e["url"].as_str().unwrap_or("").to_string()).collect();
                return (urls, h["currentIndex"].as_i64().unwrap_or(-1));
            }
            sleep(100).await;
        }
        (Vec::new(), -1)
    }

    async fn url_of(&self, id: &str) -> String {
        let r = self.cdp.browser("Target.getTargetInfo", json!({ "targetId": id })).await.unwrap();
        r["targetInfo"]["url"].as_str().unwrap_or("").to_string()
    }

    /// 밖(키가 있는 금고)에서 본 세션 파일.
    fn saved(&self) -> Option<SavedSession> {
        session::load(&Vault::with_key(&KEY), &self.data.join(session::FILE))
    }

    fn saved_urls(&self) -> Vec<String> {
        self.saved().into_iter().flat_map(|s| s.windows).flat_map(|w| w.tabs).map(|t| t.url).collect()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.ctl.stop();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn tab(url: &str, active: bool) -> SavedTab {
    SavedTab { url: url.into(), title: "t".into(), active, ..Default::default() }
}

/// 키 있는 금고로 세션 파일을 데이터 폴더에 미리 써 둔다(이전 실행이 남긴 것).
fn seed(dir: &Path, file: &str, tabs: Vec<SavedTab>) {
    std::fs::create_dir_all(dir).unwrap();
    let s = SavedSession { windows: vec![SavedWindow { tabs, ..Default::default() }] };
    assert!(Vault::with_key(&KEY).write(&dir.join(file), "session", serde_json::to_string(&s).unwrap().as_bytes()).unwrap());
}

/// 복원이 창을 잡아 두고 보이는 차례를 적는 `WindowHold` 흉내. 보일 때마다 그때까지 만들어진 페이지 대상 수를 함께 적는다:
/// 컨트롤러의 연결은 대상이 만들어졌다는 이벤트를 `Target.createTarget`의 답보다 먼저 받아 내보내므로, 보이는 순간 받아 둔 이벤트 수가 그 창까지 만든 탭 수다.
struct HoldLog {
    next: std::sync::atomic::AtomicU64,
    events: std::sync::Mutex<Vec<(String, u64, usize)>>,
    created: std::sync::Mutex<(tokio::sync::broadcast::Receiver<tabripple_core::cdp::Event>, usize)>,
    /// `created`로 알린 (표, 그 창의 첫 탭 대상 id)
    firsts: std::sync::Mutex<Vec<(u64, String)>>,
}

impl HoldLog {
    fn note(&self, what: &str, token: u64) {
        let count = {
            let mut c = self.created.lock().unwrap();
            while let Ok(ev) = c.0.try_recv() {
                if ev.method == "Target.targetCreated" && ev.params["targetInfo"]["type"] == "page" {
                    c.1 += 1;
                }
            }
            c.1
        };
        self.events.lock().unwrap().push((what.to_string(), token, count));
    }
}

impl session::WindowHold for HoldLog {
    fn arm(&self) -> u64 {
        let token = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        self.note("arm", token);
        token
    }
    fn disarm(&self, token: u64) {
        self.note("disarm", token);
    }
    fn created(&self, token: u64, target: &str) {
        self.note("created", token);
        self.firsts.lock().unwrap().push((token, target.to_string()));
    }
    fn release(&self, token: u64) {
        self.note("release", token);
    }
    fn release_start(&self) {
        self.note("release_start", 0);
    }
    fn release_all(&self) {
        self.note("release_all", 0);
    }
}

/// 되살리는 창은 그 창의 탭을 모두 만든 뒤에야 보인다(창이 먼저 보여 탭이 하나씩 늘어나는 것이 보이지 않게). 새 창은 그 창의 첫 탭을 만들기 직전에 잡고(그 호출이 끝나면 표를 거둔다),
/// 시작 창은 첫 창의 탭을 다 만들고 시작 탭을 닫은 뒤에 보인다. 그리고 탭은 저장된 창에 그대로 들어간다(잡아 둔 창도 다음 탭이 들어가는 마지막 활성 창이다).
async fn restore_releases_each_window_after_its_tabs(fx: &Arc<Fixtures>) -> Res {
    let a: Vec<String> = (0..3).map(|i| fx.url(&format!("plain.html?hold-a{i}"))).collect();
    let b: Vec<String> = (0..2).map(|i| fx.url(&format!("plain.html?hold-b{i}"))).collect();
    let data = temp_dir("hold");
    std::fs::create_dir_all(&data).unwrap();
    let s = SavedSession {
        windows: vec![
            SavedWindow { tabs: vec![tab(&a[0], false), tab(&a[1], true), tab(&a[2], false)], ..Default::default() },
            SavedWindow { tabs: vec![tab(&b[0], true), tab(&b[1], false)], ..Default::default() },
        ],
    };
    assert!(Vault::with_key(&KEY).write(&data.join(session::FILE), "session", serde_json::to_string(&s).unwrap().as_bytes()).unwrap());
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    let log = Arc::new(HoldLog { next: Default::default(), events: Default::default(), created: std::sync::Mutex::new((e.cdp.subscribe(), 0)), firsts: Default::default() });
    e.ctl.set_window_hold(log.clone());
    e.ctl.restore_session().await;
    let events = log.events.lock().unwrap().clone();
    let pos = |what: &str, token: u64| events.iter().position(|(w, t, _)| w == what && *t == token);
    let count_at = |what: &str, token: u64| pos(what, token).map(|i| events[i].2);
    // 새 창마다: 잡기 → 표 거두기 → 보이기. 보일 때는 그 창의 탭이 모두 만들어져 있다
    let armed: Vec<u64> = events.iter().filter(|(w, _, _)| w == "arm").map(|(_, t, _)| *t).collect();
    for t in &armed {
        let (Some(arm), Some(dis), Some(rel)) = (pos("arm", *t), pos("disarm", *t), pos("release", *t)) else {
            return Err(format!("window hold {t} was not armed, disarmed and released in that order: {events:?}"));
        };
        ensure(arm < dis && dis < rel, format!("window hold {t} out of order: {events:?}"))?;
        // 앱이 잡은 창을 맞춰 볼 수 있게 그 창의 첫 탭을 알린다(표를 거둔 뒤, 보이기 전)
        ensure(pos("created", *t).is_some_and(|c| dis < c && c < rel), format!("window hold {t} was not told its first tab between disarm and release: {events:?}"))?;
    }
    let start_used = pos("release_start", 0).is_some();
    // 시작 창을 썼으면 첫 창은 시작 창이고 새로 잡는 창은 두 번째 창뿐이다. 아니면 두 창 모두 새 창이다
    let (first_shown, second_token) = if start_used { (count_at("release_start", 0), armed.first().copied()) } else { (armed.first().and_then(|t| count_at("release", *t)), armed.get(1).copied()) };
    ensure(armed.len() == if start_used { 1 } else { 2 }, format!("unexpected number of new windows held ({} with the start window used {start_used}): {events:?}", armed.len()))?;
    ensure(first_shown.is_some_and(|n| n >= 3), format!("the first window was shown before its 3 tabs were made: {events:?}"))?;
    let second_shown = second_token.and_then(|t| count_at("release", t));
    ensure(second_shown.is_some_and(|n| n >= 5), format!("the second window was shown before all 5 tabs were made: {events:?}"))?;
    ensure(pos("release_all", 0).is_some_and(|i| i == events.len() - 1 || events[i + 1..].iter().all(|(w, _, _)| w == "release_all")), format!("release_all did not close the restore: {events:?}"))?;
    // 탭은 저장된 창에 그대로 들어갔다
    let orig = |u: &str| frozen_url::parse(FETCH_BASE, u).and_then(|p| p.orig).unwrap_or_else(|| u.to_string());
    ensure(wait_for(15_000, || async { e.ctl.list_tabs().iter().filter(|t| orig(&t.url).contains("hold-")).count() == 5 }).await, "the restored tabs did not all appear")?;
    let tabs = e.ctl.list_tabs();
    let window_of = |u: &str| tabs.iter().find(|t| orig(&t.url) == u).map(|t| t.window_id);
    let wa: Vec<Option<i64>> = a.iter().map(|u| window_of(u)).collect();
    let wb: Vec<Option<i64>> = b.iter().map(|u| window_of(u)).collect();
    ensure(wa.iter().all(|w| w.is_some() && *w == wa[0]) && wb.iter().all(|w| w.is_some() && *w == wb[0]) && wa[0] != wb[0], format!("tabs landed in the wrong windows: first {wa:?}, second {wb:?}"))?;
    // 알린 첫 탭은 그 창의 첫 저장된 탭이다(두 번째 창은 b0)
    let firsts = log.firsts.lock().unwrap().clone();
    let url_of = |id: &str| tabs.iter().find(|t| t.id == id).map(|t| orig(&t.url));
    let second_first = second_token.and_then(|t| firsts.iter().find(|(f, _)| *f == t)).and_then(|(_, id)| url_of(id));
    ensure(second_first.as_deref() == Some(b[0].as_str()), format!("the second window's hold was told the wrong first tab ({second_first:?}): {firsts:?}"))?;
    Ok(format!("start window used {start_used}; first window shown after {first_shown:?} tabs, second after {second_shown:?}; {} hold events", events.len()))
}

fn nav(url: &str) -> SavedNav {
    SavedNav { url: url.into(), title: format!("title {url}"), post: false }
}

// ---------------------------------------------------------------------------------------------------------------------

/// 확장 다리를 올린 크롬 명령줄.
fn bridge_args() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bridge-ext");
    vec![format!("--load-extension={}", dir.display()), format!("--disable-extensions-except={}", dir.display())]
}

/// 확장 서비스 워커의 대상 정보(`attached`는 어느 클라이언트든 붙어 있는가).
async fn bridge_target(cdp: &Cdp) -> Option<Value> {
    let r = cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "service_worker" }] })).await.ok()?;
    let prefix = format!("chrome-extension://{}/", tabripple_core::bridge::EXTENSION_ID);
    r["targetInfos"].as_array()?.iter().find(|i| i["url"].as_str().is_some_and(|u| u.starts_with(&prefix))).cloned()
}

async fn bridge_env(fx: &Arc<Fixtures>) -> Env {
    let args = bridge_args();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    Env::start(fx, &refs, Vault::default(), None, |s| s.restore_session = false).await
}

/// 쉬는 중이라 서비스 워커가 사라져도(Chrome이 30초 쉰 워커를 끝낸다) 다음 호출이 워커를 깨워 다시 붙는다.
async fn bridge_wakes_an_idle_worker(fx: &Arc<Fixtures>) -> Res {
    let e = bridge_env(fx).await;
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
    // 붙어 있는 탭 하나(깨우는 명령은 페이지 세션에서 보낸다)
    let _tab = e.open("plain.html").await;
    ensure(e.ctl.session_bridge_ready().await, "the first call did not reach the bridge")?;
    // 쉬는 워커를 흉내 낸다: 세션을 떼고 워커를 끝낸다(DevTools가 붙어 있으면 Chrome은 워커를 끝내지 않는다)
    let t = bridge_target(&e.cdp).await.ok_or("no target")?;
    let tid = t["targetId"].as_str().unwrap().to_string();
    e.ctl.cdp().browser("Target.closeTarget", json!({ "targetId": tid })).await.ok();
    ensure(wait_for(10_000, || async { bridge_target(&e.cdp).await.is_none() }).await, "the worker target did not go away")?;
    // 끝난 워커에는 붙을 수 없다: 깨워야 한다
    let back = wait_for(20_000, || async { e.ctl.session_bridge_ready().await }).await;
    ensure(back, "the idle worker was never woken: the bridge stays dead")?;
    ensure(trace_text().contains("the idle session bridge extension was woken"), "the worker came back without being woken by the bridge")?;
    Ok("an idle worker was woken and answered".into())
}

/// 메뉴 막대의 방문 기록 메뉴: 확장이 최근에 닫은 탭(`chrome.sessions`)과 최근 방문(`chrome.history`)을 알려 주고, 고른 닫은 탭을 되살린다.
async fn bridge_fills_the_history_menu_and_restores_a_closed_tab(fx: &Arc<Fixtures>) -> Res {
    let e = bridge_env(fx).await;
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
    let _keep = e.open("plain.html?keep").await;
    let url = e.fx.url("plain.html?history-menu");
    let gone = e.open("plain.html?history-menu").await;
    e.ctl.close(&gone).await.map_err(|er| er.to_string())?;
    let listed = wait_for(10_000, || async { e.ctl.history_menu(10, 15).await.is_some_and(|j| j.contains("history-menu")) }).await;
    let json = e.ctl.history_menu(10, 15).await.ok_or("the bridge did not answer")?;
    ensure(listed, format!("the closed tab never showed up: {json}"))?;
    let v: Value = serde_json::from_str(&json).map_err(|er| er.to_string())?;
    let closed = v["closed"].as_array().ok_or("no closed list")?;
    let entry = closed.iter().find(|c| c["kind"] == "tab" && c["url"] == url.as_str()).ok_or(format!("the closed tab is not a tab entry: {json}"))?;
    let id = entry["id"].as_str().filter(|s| !s.is_empty()).ok_or("the closed tab has no session id")?.to_string();
    let visited: Vec<&str> = v["visited"].as_array().ok_or("no visited list")?.iter().filter_map(|x| x["url"].as_str()).collect();
    ensure(visited.contains(&url.as_str()), format!("the visited page is not listed: {visited:?}"))?;
    ensure(visited.iter().all(|u| !u.starts_with("tabripple:")), format!("the app's own pages are listed: {visited:?}"))?;
    ensure(e.ctl.restore_closed(&id).await, "restoring the closed tab failed")?;
    let back = wait_for(10_000, || async { e.ctl.list_tabs().iter().any(|t| t.url == url) }).await;
    ensure(back, "the restored tab did not open")?;
    Ok(format!("{} closed and {} visited entries; the closed tab came back", closed.len(), visited.len()))
}

/// 방문 기록 메뉴의 "창 복원": 일반 프로필의 창이 하나도 없으면(시크릿 창만 남았다) 크롬은 되살리지 않는다(`sessions_api.cc`의 `kNoBrowserToRestoreSession`).
/// 일반 창을 먼저 열고 되살리며, 그렇게 연 도우미 창은 남기지 않는다(최근에 닫은 목록에도 남지 않는다).
async fn bridge_restores_a_closed_window_without_a_regular_window(fx: &Arc<Fixtures>) -> Res {
    let e = bridge_env(fx).await;
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
    // 시크릿 창 대신 기본 프로필이 아닌 문맥의 창: 일반 창을 모두 닫아도 브라우저가 이 창으로 살아 있다
    let ctx = e.cdp.browser("Target.createBrowserContext", json!({})).await.map_err(|x| x.to_string())?["browserContextId"].as_str().unwrap_or_default().to_string();
    let other = e.cdp.browser("Target.createTarget", json!({ "url": fx.url("plain.html?rw-private"), "browserContextId": ctx, "newWindow": true })).await.map_err(|x| x.to_string())?;
    let other = other["targetId"].as_str().ok_or("no target id")?.to_string();
    let (url_a, url_b) = (fx.url("plain.html?rw-a"), fx.url("plain.html?rw-b"));
    let a = e.open("plain.html?rw-a").await;
    let _b = e.open("plain.html?rw-b").await;
    // 일반 창을 모두 한꺼번에 닫는다(창으로 닫아야 "창" 항목이 된다). 확장은 일반 프로필의 창만 본다
    let w = bridge_target(&e.cdp).await.ok_or("no bridge target")?;
    let sess = e.cdp.browser("Target.attachToTarget", json!({ "targetId": w["targetId"], "flatten": true })).await.map_err(|x| x.to_string())?["sessionId"].as_str().unwrap_or_default().to_string();
    let expr = "(async()=>{const ws=await chrome.windows.getAll();for(const w of ws){await chrome.windows.remove(w.id);}return String(ws.length);})()";
    let out = e.cdp.page(&sess, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true })).await.map_err(|x| x.to_string())?;
    let _ = e.cdp.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
    ensure(out["result"]["value"].as_str().is_some_and(|n| n != "0"), format!("the extension could not close the windows: {out}"))?;
    let regular = |ctl: &Controller| ctl.list_tabs().into_iter().filter(|t| !ctl.is_private_tab(&t.id)).collect::<Vec<_>>();
    ensure(wait_for(10_000, || async { regular(&e.ctl).is_empty() && !e.ctl.list_tabs().iter().any(|t| t.id == a) }).await, "the regular windows did not close")?;
    ensure(e.ctl.list_tabs().iter().any(|t| t.id == other), "the other window closed too")?;
    // 컨트롤러가 아직 모르는 대상 id(새 창에 막 만들어진 탭일 수 있다)는 일반 탭으로 보지 않는다
    ensure(e.ctl.is_private_tab("0123456789ABCDEF0123456789ABCDEF"), "a target id the controller has not seen counted as a regular tab")?;
    ensure(e.ctl.tab_privacy(&other) == tabripple_core::doc::TabPrivacy::Private, "another context's tab is not private")?;
    // 닫은 창 항목(두 탭)
    let mut id = None;
    let listed = wait_for(10_000, || async {
        let Some(json) = e.ctl.history_menu(10, 15).await else { return false };
        let v: Value = serde_json::from_str(&json).unwrap_or_default();
        let found = v["closed"].as_array().into_iter().flatten().find(|c| {
            c["kind"] == "window" && c["tabs"].as_array().is_some_and(|t| t.iter().any(|x| x["url"] == url_a.as_str()) && t.iter().any(|x| x["url"] == url_b.as_str()))
        });
        found.is_some()
    })
    .await;
    if listed {
        let v: Value = serde_json::from_str(&e.ctl.history_menu(10, 15).await.unwrap_or_default()).unwrap_or_default();
        id = v["closed"].as_array().into_iter().flatten().find(|c| c["kind"] == "window" && c["tabs"].as_array().is_some_and(|t| t.iter().any(|x| x["url"] == url_a.as_str()))).and_then(|c| c["id"].as_str().map(String::from));
    }
    let id = id.ok_or("the closed window is not listed as a window entry")?;
    ensure(e.ctl.restore_closed(&id).await, "restoring the closed window failed with no regular window open")?;
    let back = wait_for(10_000, || async {
        let r = regular(&e.ctl);
        r.iter().any(|t| t.url == url_a) && r.iter().any(|t| t.url == url_b)
    })
    .await;
    ensure(back, format!("the window did not come back: {:?}", regular(&e.ctl).iter().map(|t| t.url.clone()).collect::<Vec<_>>()))?;
    // 되살리려고 연 도우미 창(새 탭 페이지)은 남지 않는다. 닫은 창에 있던 빈 탭(`about:blank`, 헤드리스 크롬의 첫 탭)은 되살아난 것이다
    let ntp = |url: &str| session::is_pristine(url) && url != "about:blank";
    let helper_gone = wait_for(5_000, || async { !regular(&e.ctl).iter().any(|t| ntp(&t.url)) }).await;
    ensure(helper_gone, format!("a helper tab was left open: {:?}", regular(&e.ctl).iter().map(|t| t.url.clone()).collect::<Vec<_>>()))?;
    let json = e.ctl.history_menu(10, 15).await.ok_or("the bridge did not answer")?;
    ensure(!json.contains("chrome://newtab"), format!("the helper tab shows up in recently closed: {json}"))?;
    Ok("a closed window came back with only another profile's window open, and no helper window was left".into())
}

/// 확장 서비스 워커에서 식을 돌려 값을 돌려받는다(약속은 기다린다). 예외가 나면 Err.
async fn ext_eval(cdp: &Cdp, expr: &str) -> Result<Value, String> {
    let w = bridge_target(cdp).await.ok_or("no bridge target")?;
    let sess = cdp.browser("Target.attachToTarget", json!({ "targetId": w["targetId"], "flatten": true })).await.map_err(|x| x.to_string())?["sessionId"].as_str().unwrap_or_default().to_string();
    let out = cdp.page(&sess, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true })).await.map_err(|x| x.to_string());
    let _ = cdp.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
    let out = out?;
    if out.get("exceptionDetails").is_some() {
        return Err(format!("the extension threw: {out}"));
    }
    Ok(out["result"]["value"].clone())
}

async fn create_tab(cdp: &Cdp, url: &str, new_window: bool) -> Result<String, String> {
    let r = cdp.browser("Target.createTarget", json!({ "url": url, "newWindow": new_window })).await.map_err(|x| x.to_string())?;
    r["targetId"].as_str().map(String::from).ok_or_else(|| format!("no target id: {r}"))
}

async fn window_of(cdp: &Cdp, id: &str) -> Option<i64> {
    cdp.browser("Browser.getWindowForTarget", json!({ "targetId": id })).await.ok()?["windowId"].as_i64()
}

/// 이 창의 탭(대상 id)을 탭 줄 차례대로. 확장이 본 것이다.
async fn ext_window_tabs(cdp: &Cdp, window: i64) -> Result<Vec<String>, String> {
    let expr = format!(
        "(async()=>{{const ts=await chrome.debugger.getTargets();const by=new Map(ts.filter((t)=>t.tabId!==undefined).map((t)=>[t.tabId,t.id]));\
         const tabs=await chrome.tabs.query({{windowId:{window}}});return JSON.stringify(tabs.map((t)=>by.get(t.id)||''));}})()"
    );
    let v = ext_eval(cdp, &expr).await?;
    serde_json::from_str(v.as_str().unwrap_or("[]")).map_err(|x| x.to_string())
}

/// 복원이 다른 창에 열린 탭을 제 창으로 되돌리는 확장 쪽(`bridge.js`의 `moveHome`). 진짜 크롬에서:
/// - DevTools가 준 창 번호(`Browser.getWindowForTarget`)가 확장의 창 번호와 같아, 기록한 창으로 저장된 차례대로 옮긴다.
/// - 닫힌 탭(옮기는 중에 사용자가 닫았다)이 끼어 있어도 나머지는 옮긴다(배열로 한 번에 옮기면 하나 때문에 모두 멈췄다).
/// - 기준 탭이 기록한 창에 없으면(사용자가 끌어 갔다) 아무것도 옮기지 않는다: 기준 탭이 지금 든 창으로 옮기지 않는다. 기록한 창이 없어졌어도 옮기지 않는다.
async fn bridge_moves_restored_tabs_only_into_their_recorded_window(fx: &Arc<Fixtures>) -> Res {
    let e = bridge_env(fx).await;
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
    ensure(e.ctl.session_bridge_ready().await, "the bridge did not answer")?;
    // 창이 하나뿐일 때 연 두 탭은 그 창에, 새 창을 만든 탭은 둘째 창에 든다
    let x1 = create_tab(&e.cdp, &fx.url("plain.html?mv-x1"), false).await?;
    let x2 = create_tab(&e.cdp, &fx.url("plain.html?mv-x2"), false).await?;
    let b0 = create_tab(&e.cdp, &fx.url("plain.html?mv-b0"), true).await?;
    sleep(500).await;
    let (w1, w1b, w2) = (window_of(&e.cdp, &x1).await, window_of(&e.cdp, &x2).await, window_of(&e.cdp, &b0).await);
    let (Some(w1), Some(w2)) = (w1, w2) else { return Err(format!("no window for the tabs: {w1:?} {w2:?}")) };
    ensure(w1b == Some(w1) && w1 != w2, format!("the tabs did not land as set up: x1 {w1}, x2 {w1b:?}, b0 {w2}"))?;
    let apply = |m: Value| {
        let plan = json!({ "moves": [m] }).to_string();
        format!("self.trBridge.apply({})", Value::String(plan))
    };

    // 기준 탭(x1)이 기록한 창(w2)에 없다: 사용자가 그 탭을 끌어 간 경우와 같다. 아무것도 옮기지 않고 이유를 알린다
    let out = ext_eval(&e.cdp, &apply(json!({ "window": w2, "anchors": [x1], "targets": [x1, x2] }))).await?;
    let failed: Vec<Value> = serde_json::from_str(out.as_str().unwrap_or("")).map_err(|x| format!("{x}: {out}"))?;
    ensure(failed.len() == 1 && failed[0].to_string().contains("left as it is"), format!("a move with its anchor in another window was not refused: {out}"))?;
    ensure(window_of(&e.cdp, &x1).await == Some(w1) && window_of(&e.cdp, &x2).await == Some(w1), "tabs moved although the anchor was not in the recorded window")?;
    // 기록한 창이 없어졌다
    let out = ext_eval(&e.cdp, &apply(json!({ "window": 2_000_000_000i64, "anchors": [b0], "targets": [x1] }))).await?;
    ensure(out.as_str().is_some_and(|s| s.contains("move")), format!("a move into a missing window was not refused: {out}"))?;
    ensure(window_of(&e.cdp, &x1).await == Some(w1), "a tab moved although the recorded window is gone")?;

    // 닫힌 탭이 끼어 있다(확장이 아는 탭 id가 이미 없다): 그 탭만 건너뛰고 나머지를 저장된 차례대로 기록한 창 끝으로 옮긴다
    let m = json!({ "window": w2, "anchors": [b0], "targets": [b0, x2, "STALE", x1] });
    let expr = format!(
        "(async()=>{{const ts=await chrome.debugger.getTargets();const tabOf=new Map(ts.filter((t)=>t.type==='page'&&t.tabId!==undefined).map((t)=>[t.id,t.tabId]));\
         tabOf.set('STALE',2147480000);await self.trBridge.moveHome({m},tabOf);return 'ok';}})()"
    );
    let out = ext_eval(&e.cdp, &expr).await?;
    ensure(out == json!("ok"), format!("the move failed: {out}"))?;
    ensure(window_of(&e.cdp, &x1).await == Some(w2) && window_of(&e.cdp, &x2).await == Some(w2), "the tabs were not moved into the recorded window")?;
    let order = ext_window_tabs(&e.cdp, w2).await?;
    ensure(order == vec![b0.clone(), x2.clone(), x1.clone()], format!("the window's tabs are not in the saved order: {order:?} (want {:?})", [&b0, &x2, &x1]))?;
    Ok(format!("DevTools window id {w2} is the extension's; refused a dragged anchor and a missing window; moved past a closed tab in order"))
}

/// 확장 서비스 워커가 예전 `bridge.js`를 돌려도 앱의 다리 함수가 쓰인다. 크롬은 한 번 등록한 확장 서비스 워커를 프로필에 저장해 두고, 명령줄로 올린
/// 확장의 `bridge.js`가 바뀌어도(매니페스트 `version`을 올려도) 다시 등록하지 않아 저장해 둔 예전 스크립트를 계속 돌린다
/// (2026-11-25: 사용자 프로필의 워커가 11-18 판이라 `moveHome`·`historyMenu`가 없었고, 예전 `apply`는 `moves`를 말없이 건너뛰어 복원이 잘못 간 탭을 옮기지 못했다).
async fn bridge_uses_the_apps_functions_even_when_chrome_runs_an_older_worker_script(fx: &Arc<Fixtures>) -> Res {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("bridge-ext");
    let ext = support::temp_dir("bridge-ext");
    let profile = support::temp_dir("bridge-profile");
    let manifest = std::fs::read_to_string(src.join("manifest.json")).map_err(|x| x.to_string())?;
    std::fs::write(ext.join("manifest.json"), &manifest).map_err(|x| x.to_string())?;
    // 예전 판: `moves`를 모르는 `apply`(그때 앱은 옮기기를 보내지 않았다)
    let old = "self.staleBridge = true;\nself.trBridge = { marker: 1, async state() { return '{\"tabs\":[],\"groups\":[]}'; }, async apply() { return '[]'; } };\n";
    std::fs::write(ext.join("bridge.js"), old).map_err(|x| x.to_string())?;
    // 뒤에 오는 `--user-data-dir`가 앞의 임시 프로필을 덮는다: 두 번의 실행이 한 프로필을 쓴다
    let args = [
        format!("--load-extension={}", ext.display()),
        format!("--disable-extensions-except={}", ext.display()),
        format!("--user-data-dir={}", profile.display()),
    ];
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    {
        let e = Env::start(fx, &refs, Vault::default(), None, |s| s.restore_session = false).await;
        ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
        sleep(1_000).await;
        // 크롬을 제대로 끝내 등록이 프로필에 남게 한다(죽이면 남지 않을 수 있다)
        let pid = e.chrome.pid as i32;
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        let quit = wait_for(20_000, || async { unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) == pid } }).await;
        ensure(quit, "chrome did not quit")?;
    }
    // 앱을 새 판으로 바꿨다: 확장 폴더의 `bridge.js`는 새것이다
    std::fs::copy(src.join("bridge.js"), ext.join("bridge.js")).map_err(|x| x.to_string())?;
    let e = Env::start(fx, &refs, Vault::default(), None, |s| s.restore_session = false).await;
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started again")?;
    ensure(e.ctl.session_bridge_ready().await, "the bridge did not answer")?;
    let stale = ext_eval(&e.cdp, "String(self.staleBridge === true)").await?;
    let has = ext_eval(&e.cdp, "[typeof self.trBridge.moveHome, typeof self.trBridge.historyMenu].join(',')").await?;
    drop(e);
    let _ = std::fs::remove_dir_all(&ext);
    let _ = std::fs::remove_dir_all(&profile);
    ensure(stale == json!("true"), format!("chrome re-registered the worker with the new script (staleBridge {stale}): this test no longer sets up an old worker"))?;
    ensure(has == json!("function,function"), format!("the bridge still runs the old worker's functions (moveHome, historyMenu: {has})"))?;
    Ok("chrome kept the old worker script; the app's bridge functions were used".into())
}

// ---- 키를 늦게 받는 순서 ----

fn archive_entry(id: &str, url: &str) -> tabripple_core::archive::Entry {
    tabripple_core::archive::Entry { id: id.into(), url: url.into(), title: id.into(), favicon: String::new(), archived_at: 1, post: false, copy: None, history: Vec::new(), index: 0 }
}

#[cfg(unix)]
async fn late_key_after_incomplete_wipe_ignores_both_old_sessions(fx: &Arc<Fixtures>) -> Res {
    use std::os::unix::fs::PermissionsExt;
    for startup_first in [true, false] {
        let data = temp_dir("wipe-locked");
        let old = fx.url("plain.html?old");
        let previous = fx.url("plain.html?previous");
        seed(&data, session::FILE, vec![tab(&old, true)]);
        seed(&data, session::PREV_FILE, vec![tab(&previous, true)]);
        let archive = data.join("archive.json");
        let sites = data.join(tabripple_core::liveapp::FILE);
        let disk = Vault::with_key(&KEY);
        tabripple_core::archive::Archive::open(archive.clone(), disk.clone()).add(archive_entry("old-entry", &old)).unwrap();
        let now = tabripple_core::util::now_ms();
        tabripple_core::liveapp::LiveApps::open(sites.clone(), disk.clone(), now).note(&old, tabripple_core::liveapp::Reason::Notifications, now);
        let v = Vault::open(&vault::Unavailable("denied"));
        let e = Env::start(fx, &[], v.clone(), Some(data.clone()), |_| {}).await;
        if startup_first { e.ctl.restore_session().await; }
        let original = std::fs::metadata(&data).unwrap().permissions();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o500)).unwrap();
        let report = e.ctl.wipe_all().await;
        std::fs::set_permissions(&data, original).unwrap();
        ensure(report.incomplete && e.saved_urls() == [old.clone()] && data.join(session::PREV_FILE).is_file()
            && tabripple_core::archive::load(&disk, &archive).len() == 1 && tabripple_core::liveapp::load(&disk, &sites).len() == 1,
            "expected the two sessions, archive and detected site to survive a failed wipe")?;
        let live = e.open("plain.html?live").await;
        ensure(v.retry_held(&Fixed), "key not received")?;
        e.ctl.vault_unlocked().await;
        if !startup_first { e.ctl.restore_session().await; }
        let offered = e.ctl.has_previous_session() || e.ctl.previous_session().is_some();
        let restored = e.ctl.restore_previous_session().await;
        let open: Vec<_> = e.ctl.list_tabs().into_iter().map(|t| (t.id, t.url)).collect();
        let saved = e.saved_urls();
        ensure(!offered && restored == 0 && open.iter().any(|(id, _)| id == &live)
            && open.iter().all(|(_, url)| url != &old && url != &previous) && saved == [fx.url("plain.html?live")],
            format!("startup_first={startup_first}: offered={offered}, restored={restored}, open={open:?}, saved={saved:?}"))?;
        let visible = (e.ctl.archive_search("").len(), e.ctl.live_apps().len());
        let stored = (tabripple_core::archive::load(&disk, &archive).len(), tabripple_core::liveapp::load(&disk, &sites).len());
        ensure(visible == (0, 0) && stored == (0, 0) && e.ctl.sync_archive_snapshot().0.is_empty(),
            format!("after unlock (archive, detected sites): visible={visible:?}, stored={stored:?}"))?;
        ensure(!e.ctl.wipe_all().await.incomplete && !data.join(session::PREV_FILE).exists(), "retry failed to clear the previous session")?;
    }
    Ok("unlock before and after startup kept only the live tab; no manual restore of wiped tabs".into())
}

/// 키를 늦게 받는 순간 옛 세션·보관 목록을 먼저 읽고 합친 다음에야 쓴다: 쓰기가 막힌 동안 자동 저장이 돌아도 디스크의 옛 세션이 그대로고,
/// 합친 뒤에는 옛 탭이 지금 열린 탭 옆에 되살아나며 옛 보관 항목이 목록에 남는다.
async fn late_key_keeps_the_old_data_until_it_is_merged(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("late-key");
    let (old_a, old_b) = (fx.url("plain.html?old-a"), fx.url("plain.html?old-b"));
    seed(&data, session::FILE, vec![tab(&old_a, true), tab(&old_b, false)]);
    tabripple_core::archive::Archive::open(data.join("archive.json"), Vault::with_key(&KEY)).add(archive_entry("old-entry", &fx.url("plain.html?archived"))).map_err(|e| e.to_string())?;

    let v = Vault::open(&vault::Unavailable("denied"));
    let e = Env::start(fx, &[], v.clone(), Some(data.clone()), |s| s.tick_ms = 200).await;
    e.ctl.restore_session().await;
    ensure(e.ctl.data_not_saved().is_some(), "the run should be keyless")?;
    let keyless = e.open("plain.html?keyless").await;
    ensure(e.ctl.list_tabs().iter().all(|t| t.url != old_a), "a keyless run restored the old session")?;
    ensure(e.ctl.archive_search("").is_empty(), "a keyless run saw the old archive")?;

    // 키를 받았다(쓰기는 막힌 채). 자동 저장이 여러 번 돌 시간을 준다
    ensure(v.retry_held(&Fixed), "the key was not received")?;
    sleep(1500).await;
    ensure(e.saved_urls() == [old_a.clone(), old_b.clone()], format!("the old session on disk was overwritten before it was merged: {:?}", e.saved_urls()))?;
    let old_archive = tabripple_core::archive::load(&Vault::with_key(&KEY), &data.join("archive.json"));
    ensure(old_archive.len() == 1, "the old archive on disk changed before the merge")?;

    e.ctl.vault_unlocked().await;
    ensure(!v.writes_held(), "writes stayed held after the unlock")?;
    let want = [old_a.clone(), old_b.clone(), e.fx.url("plain.html?keyless")];
    let open_all = wait_for(20_000, || async { want.iter().all(|w| e.ctl.list_tabs().iter().any(|t| &t.url == w || frozen_url::parse(FETCH_BASE, &t.url).and_then(|p| p.orig).as_deref() == Some(w.as_str()))) }).await;
    ensure(open_all, format!("the old tabs did not come back next to the open tab: {:?}", e.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;
    ensure(e.ctl.list_tabs().iter().any(|t| t.id == keyless), "the keyless tab disappeared")?;
    let saved_all = wait_for(10_000, || async { want.iter().all(|w| e.saved_urls().contains(w)) }).await;
    ensure(saved_all, format!("the session file lacks tabs after the unlock: {:?}", e.saved_urls()))?;
    ensure(e.ctl.archive_search("").iter().any(|x| x.id == "old-entry"), "the old archive entry is gone after the merge")?;
    ensure(tabripple_core::archive::load(&Vault::with_key(&KEY), &data.join("archive.json")).iter().any(|x| x.id == "old-entry"), "the merged archive was not written")?;
    Ok("old session kept while writes were held, then merged next to the keyless tab; old archive entry kept".into())
}

/// 종료가 시작된 뒤(키가 없어 마지막 저장은 아무것도 못 썼다) 키체인 다시 시도가 성공하면 마지막 세션이 파일에 남는다. 이때 옛 세션의 탭을 새로 열지는 않고 세션에 이어 적는다.
async fn late_key_during_quit_still_saves_the_final_session(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("late-quit");
    let old = fx.url("plain.html?old-only");
    seed(&data, session::FILE, vec![tab(&old, true)]);
    let v = Vault::open(&vault::Unavailable("denied"));
    let e = Env::start(fx, &[], v.clone(), Some(data.clone()), |s| s.tick_ms = 200).await;
    e.ctl.restore_session().await;
    let z1 = e.open("plain.html?z1").await;
    let _z2 = e.open("long.html?z2").await;
    // 끝내기가 시작된다: 키가 없어 쓰지 못한 채 창구만 닫힌다
    e.ctl.begin_quit();
    ensure(e.ctl.is_shutting_down() && e.saved_urls() == [old.clone()], format!("a keyless quit touched the old session: {:?}", e.saved_urls()))?;
    // 사용자가 종료 경고에서 "다시 시도"를 눌렀고 키를 받았다
    ensure(v.retry_held(&Fixed), "the key was not received")?;
    e.ctl.vault_unlocked().await;
    let want = [e.fx.url("plain.html?z1"), e.fx.url("long.html?z2"), old.clone()];
    ensure(want.iter().all(|w| e.saved_urls().contains(w)), format!("the final session lost tabs after the retry at quit: {:?}", e.saved_urls()))?;
    // 끝나는 중이라 옛 탭을 열지 않는다
    sleep(500).await;
    ensure(e.ctl.list_tabs().iter().all(|t| t.url != old) && e.ctl.list_tabs().iter().any(|t| t.id == z1), "the old tabs were opened while quitting")?;
    ensure(e.ctl.is_shutting_down(), "the quit state was lost")?;
    Ok(format!("final session after the retry at quit: {:?}", e.saved_urls().len()))
}

/// 키 없이 시작해 끝내기를 시작한 뒤(마지막 저장은 아무것도 못 썼다) 사용자가 이탈 확인 창에서 "나가기"를 눌러 탭 하나가 닫혔고, 그 다음 키체인 다시 시도가 성공했다.
/// 세션에는 끝내기를 시작한 순간의 탭이 모두 남아야 한다(닫힌 탭도). 에이전트 탭은 여전히 적히지 않는다.
async fn late_key_during_quit_keeps_the_tabs_that_closed_after_the_quit_began(fx: &Arc<Fixtures>) -> Res {
    let v = Vault::open(&vault::Unavailable("denied"));
    let e = Env::start(fx, &[], v.clone(), None, |s| s.tick_ms = 200).await;
    e.ctl.restore_session().await;
    let stay = e.open("plain.html?stay").await;
    let leave = e.open("long.html?leave").await;
    let agent = e.open("plain.html?agent").await;
    e.ctl.keep_out_of_session(&agent);
    e.ctl.begin_quit();
    // 사용자가 "나가기"를 눌렀다: 그 탭이 닫혔다(종료로 닫히는 탭은 사용자가 닫은 것이 아니다)
    e.cdp.browser("Target.closeTarget", json!({ "targetId": leave })).await.map_err(|x| x.to_string())?;
    ensure(wait_for(10_000, || async { e.ctl.list_tabs().iter().all(|t| t.id != leave) }).await, "the left tab never closed")?;
    ensure(v.retry_held(&Fixed), "the key was not received")?;
    e.ctl.vault_unlocked().await;
    let (stay_url, leave_url, agent_url) = (e.fx.url("plain.html?stay"), e.fx.url("long.html?leave"), e.fx.url("plain.html?agent"));
    let urls = e.saved_urls();
    ensure(urls.contains(&stay_url) && urls.contains(&leave_url), format!("the tab that closed after the quit began is missing from the final session: {urls:?}"))?;
    ensure(!urls.contains(&agent_url), format!("an agent tab was written to the session: {urls:?}"))?;
    ensure(e.ctl.list_tabs().iter().any(|t| t.id == stay), "the staying tab disappeared")?;
    Ok(format!("final session kept the tab that closed after the quit began: {} tabs", urls.len()))
}

/// 키를 받아 옛 세션을 합치는 중(저장이 쉬는 동안)에 끝내기가 시작되고, 사용자가 이탈 확인 창에서 "나가기"를 눌러 탭 하나가 닫혔다. 합치기가 끝난 뒤의 세션에는
/// 끝내기를 시작한 순간의 탭(닫힌 탭 포함)과 옛 세션의 탭이 모두 있어야 한다. 앱의 종료 경고는 키가 이미 있어 이 틈을 막지 않는다.
async fn late_key_quit_during_the_merge_keeps_the_quit_start_snapshot(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("late-merge-quit");
    let old = fx.url("plain.html?merge-old");
    seed(&data, session::FILE, vec![tab(&old, true)]);
    let v = Vault::open(&vault::Unavailable("denied"));
    let e = Env::start(fx, &[], v.clone(), Some(data.clone()), |s| s.tick_ms = 200).await;
    e.ctl.restore_session().await;
    let stay = e.open("plain.html?merge-stay").await;
    let leave = e.open("long.html?merge-leave").await;
    ensure(v.retry_held(&Fixed), "the key was not received")?;
    // 합치기가 길다: 쓰기가 열린 뒤 이 지연 동안 저장 허용이 내려가 있다
    e.ctl.inject_unlock_delay(5000);
    let ctl = e.ctl.clone();
    let unlocking = tokio::spawn(async move { ctl.vault_unlocked().await });
    ensure(wait_for(10_000, || async { !v.writes_held() }).await, "writes stayed held")?;
    // 합치는 중에 끝내기가 시작되고, 사용자가 "나가기"를 눌러 탭 하나가 닫힌다
    e.ctl.begin_quit();
    e.cdp.browser("Target.closeTarget", json!({ "targetId": leave })).await.map_err(|x| x.to_string())?;
    ensure(wait_for(10_000, || async { e.ctl.list_tabs().iter().all(|t| t.id != leave) }).await, "the left tab never closed")?;
    let _ = unlocking.await;
    let (stay_url, leave_url) = (e.fx.url("plain.html?merge-stay"), e.fx.url("long.html?merge-leave"));
    let urls = e.saved_urls();
    ensure(urls.contains(&stay_url) && urls.contains(&leave_url), format!("the tab that closed after the quit began is missing from the final session: {urls:?}"))?;
    ensure(urls.contains(&old), format!("the old session's tab is missing from the final session: {urls:?}"))?;
    ensure(e.ctl.list_tabs().iter().any(|t| t.id == stay), "the staying tab disappeared")?;
    Ok(format!("quit during the merge kept the quit-start tabs and the old tab: {} tabs", urls.len()))
}

/// 옛 세션에 있던 주소를 키 없이 시작한 실행에서 다시 열었고, 끝내기를 시작한 뒤 그 탭을 "나가기"로 닫았다. 키를 받아 옛 세션을 합쳐도 그 주소는 세션에 한 번만 남아야 한다
/// (쥔 모습의 탭과 이어 적는 옛 탭이 활성 여부·제목이 달라 다른 탭으로 보여 다음 실행에 같은 탭이 둘 열리던 결함).
async fn late_key_during_quit_does_not_duplicate_an_address_already_in_the_held_session(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("late-quit-dup");
    let dup = fx.url("plain.html?dup");
    seed(&data, session::FILE, vec![tab(&dup, true)]);
    let v = Vault::open(&vault::Unavailable("denied"));
    let e = Env::start(fx, &[], v.clone(), Some(data.clone()), |s| s.tick_ms = 200).await;
    e.ctl.restore_session().await;
    let _other = e.open("long.html?dup-other").await;
    let again = e.open("plain.html?dup").await;
    e.ctl.begin_quit();
    e.cdp.browser("Target.closeTarget", json!({ "targetId": again })).await.map_err(|x| x.to_string())?;
    ensure(wait_for(10_000, || async { e.ctl.list_tabs().iter().all(|t| t.id != again) }).await, "the left tab never closed")?;
    ensure(v.retry_held(&Fixed), "the key was not received")?;
    e.ctl.vault_unlocked().await;
    let urls = e.saved_urls();
    let n = urls.iter().filter(|u| **u == dup).count();
    ensure(n == 1, format!("the address {dup} is in the final session {n} times: {urls:?}"))?;
    ensure(urls.contains(&e.fx.url("long.html?dup-other")), format!("a held tab is missing: {urls:?}"))?;
    Ok(format!("the re-opened address appears once in the final session: {} tabs", urls.len()))
}

/// 키를 늦게 받는 동안(쓰기를 열고 옛 세션을 합쳐 되살리기까지, 큰 복사본을 옮기는 시간 포함) 자동 저장이 디스크의 옛 세션을 지금 열린 탭만 담은 세션으로 덮어쓰지 않는다.
async fn late_key_holds_session_saves_until_the_merge_is_done(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("late-hold");
    let (old_a, old_b) = (fx.url("plain.html?hold-a"), fx.url("plain.html?hold-b"));
    seed(&data, session::FILE, vec![tab(&old_a, true), tab(&old_b, false)]);
    let v = Vault::open(&vault::Unavailable("denied"));
    let e = Env::start(fx, &[], v.clone(), Some(data.clone()), |s| s.tick_ms = 200).await;
    e.ctl.restore_session().await;
    let _keyless = e.open("plain.html?hold-keyless").await;
    ensure(v.retry_held(&Fixed), "the key was not received")?;
    // 합치기가 길다(큰 복사본을 옮기는 시간을 흉내 낸다). 주기 작업 한 번은 확장이 없는 탭의 다리 읽기 때문에 3초 가까이 걸리므로 그보다 길게 잡는다
    e.ctl.inject_unlock_delay(8000);
    let ctl = e.ctl.clone();
    let unlocking = tokio::spawn(async move { ctl.vault_unlocked().await });
    // 쓰기가 열린 뒤 합치기가 끝나기 전: 자동 저장이 돌 때마다 디스크의 옛 세션이 그대로인지 본다
    ensure(wait_for(10_000, || async { !v.writes_held() }).await, "writes stayed held")?;
    let end = Instant::now() + Duration::from_millis(7000);
    while Instant::now() < end {
        let during = e.saved_urls();
        ensure(during == [old_a.clone(), old_b.clone()], format!("the old session on disk was overwritten before the merge finished: {during:?}"))?;
        sleep(100).await;
    }
    let _ = unlocking.await;
    let want = [old_a.clone(), old_b.clone(), e.fx.url("plain.html?hold-keyless")];
    ensure(wait_for(20_000, || async { want.iter().all(|w| e.saved_urls().contains(w)) }).await, format!("the merged session lacks tabs: {:?}", e.saved_urls()))?;
    Ok("the old session stayed on disk until the merge finished, then the merged session was written".into())
}

/// 키 없이 동결한 복사본은 메모리에만 있다가 키를 받으면 디스크로 옮겨 암호화된다.
async fn late_key_moves_memory_copies_to_disk(fx: &Arc<Fixtures>) -> Res {
    let v = Vault::open(&vault::Unavailable("denied"));
    let e = Env::start(fx, &[], v.clone(), None, |_| {}).await;
    e.ctl.restore_session().await;
    let a = e.open("long.html?mem").await;
    e.open("blank.html").await;
    let copy = match e.ctl.freeze_now(&a).await {
        tabripple_core::FreezeOutcome::Frozen { copy, .. } => copy,
        other => return Err(format!("not frozen: {other:?}")),
    };
    ensure(!e.data.join("copies").join(&copy).exists(), "a keyless run wrote a copy to disk")?;
    ensure(v.retry_held(&Fixed), "the key was not received")?;
    e.ctl.vault_unlocked().await;
    ensure(e.data.join("copies").join(&copy).is_dir(), "the in-memory copy was not moved to disk after the key arrived")?;
    // 암호화되어 있고(주소가 보이지 않는다) 다시 열면 색인에 있다
    let needle = b"long.html";
    let leaked = std::fs::read_dir(e.data.join("copies").join(&copy)).unwrap().flatten().any(|f| std::fs::read(f.path()).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle)));
    ensure(!leaked, "the moved copy is not encrypted")?;
    let store = tabripple_core::store::Store::open(&e.data.join("copies"), Vault::with_key(&KEY)).map_err(|x| x.to_string())?;
    ensure(store.meta(&copy).is_some(), "the moved copy is not in the on-disk index")?;
    Ok("a copy frozen without the key is on disk, encrypted, after the key arrived".into())
}

// ---- 마지막 저장 ----

/// 끝내기 직전의 이동이 아직 읽히지 않았어도(마지막으로 읽은 기록이 낡았다) 뒤로 가기 기록 전체가 버려지지 않는다.
/// 그리고 끝내기 전에 읽어 두면(`refresh_for_quit`) 방금 이동과 바뀐 창 크기가 마지막 저장에 담긴다.
async fn final_save_keeps_history_and_current_state(fx: &Arc<Fixtures>) -> Res {
    let e = Env::start(fx, &[], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    let a = e.open("plain.html?a").await;
    let s = e.session_of(&a).await;
    let go = |q: &'static str| {
        let (e, s, a) = (&e, s.clone(), a.clone());
        async move {
            let url = e.fx.url(&format!("plain.html?{q}"));
            e.cdp.page(&s, "Page.navigate", json!({ "url": url })).await.unwrap();
            assert!(wait_for(10_000, || async { e.url_of(&a).await == url }).await, "did not reach {url}");
        }
    };
    go("b").await;
    go("c").await;
    // 주기 작업이 한 번 읽은 것과 같다: 기록 [a, b, c]
    e.ctl.refresh_for_quit(3000).await;
    // 그 뒤의 이동은 읽히지 않았다
    go("d").await;
    let tab_of = |sess: Option<SavedSession>| sess.and_then(|s| s.windows.into_iter().next()).and_then(|w| w.tabs.into_iter().next());
    e.ctl.begin_quit();
    let t = tab_of(e.saved()).ok_or("nothing saved")?;
    let urls: Vec<&str> = t.history.iter().map(|n| n.url.rsplit('?').next().unwrap_or("")).collect();
    ensure(urls == ["a", "b", "c", "d"] && t.index == 3, format!("a stale history was discarded or misplaced: {urls:?} at {}", t.index))?;

    // 끝내기 전에 읽어 두는 길: 이동 하나와 창 크기 변경이 마지막 저장에 담긴다
    let e2 = Env::start(fx, &[], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e2.ctl.restore_session().await;
    let a2 = e2.open("plain.html?a").await;
    let s2 = e2.session_of(&a2).await;
    let url_b = e2.fx.url("plain.html?b");
    e2.cdp.page(&s2, "Page.navigate", json!({ "url": url_b })).await.map_err(|x| x.to_string())?;
    ensure(wait_for(10_000, || async { e2.url_of(&a2).await == url_b }).await, "did not reach b")?;
    let w = e2.cdp.browser("Browser.getWindowForTarget", json!({ "targetId": a2 })).await.map_err(|x| x.to_string())?;
    e2.cdp.browser("Browser.setWindowBounds", json!({ "windowId": w["windowId"], "bounds": { "width": 900, "height": 700 } })).await.map_err(|x| x.to_string())?;
    sleep(500).await;
    e2.ctl.refresh_for_quit(3000).await;
    e2.ctl.begin_quit();
    let win = e2.saved().and_then(|s| s.windows.into_iter().next()).ok_or("nothing saved")?;
    let t2 = win.tabs.first().ok_or("no tab saved")?;
    ensure(t2.history.len() == 2 && t2.index == 1, format!("history not refreshed before the final save: {:?}", t2.history))?;
    ensure(win.bounds.as_ref().is_some_and(|b| b.width == 900), format!("stale window bounds in the final save: {:?}", win.bounds))?;
    Ok("stale history kept as [a b c d]; a refresh before quit saved the newest history and the resized window".into())
}

/// 탭의 지금 세로 스크롤(읽지 못하면 -1).
async fn scroll_y(e: &Env, id: &str) -> i64 {
    let s = e.session_of(id).await;
    match e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "Math.round(scrollY)", "returnByValue": true })).await {
        Ok(r) => r["result"]["value"].as_i64().unwrap_or(-1),
        Err(_) => -1,
    }
}

/// 활성 탭이 아니던 살아 있는 탭의 스크롤 위치도 되살린다: 다시 켜면 그 탭은 자리표시 화면이고, 열어 보면 저장한 자리로 간다.
/// 예전에는 활성 탭만 맞춰 그 탭을 되살리면 맨 위였다. 되살리기 전에 다시 끝내도(다음 실행) 그 자리가 세션에 남는다.
async fn a_background_tabs_scroll_is_restored_when_it_is_revived(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("bg-scroll");
    let (front, back) = (fx.url("plain.html?front"), fx.url("long.html?bg"));
    let mut bg = tab(&back, false);
    bg.scroll = Some((0, 900));
    seed(&data, session::FILE, vec![tab(&front, true), bg]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data), |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    let placeholder = |e: &Env| e.ctl.list_tabs().into_iter().find(|t| t.url == back).map(|t| t.id);
    ensure(wait_for(20_000, || async { placeholder(&e).is_some_and(|id| e.ctl.list_tabs().iter().any(|t| t.id == id && t.frozen && t.attached)) }).await, "the background tab did not open as a placeholder")?;
    let id = placeholder(&e).ok_or("no background tab")?;
    // 되살리기 전에 다시 끝낸다: 자리가 세션에 남는다
    e.ctl.refresh_for_quit(3000).await;
    e.ctl.begin_quit();
    let kept = e.saved().into_iter().flat_map(|s| s.windows).flat_map(|w| w.tabs).find(|t| t.url == back).and_then(|t| t.scroll);
    ensure(kept == Some((0, 900)), format!("the placeholder lost its saved scroll at the next quit: {kept:?}"))?;
    e.ctl.cancel_shutdown();
    e.ctl.revive(&id).await.map_err(|x| x.to_string())?;
    ensure(wait_for(10_000, || async { e.url_of(&id).await == back }).await, "the placeholder did not revive")?;
    let y = wait_for(10_000, || async { (scroll_y(&e, &id).await - 900).abs() <= 2 }).await;
    ensure(y, format!("the revived background tab is at {} instead of 900", scroll_y(&e, &id).await))?;
    Ok("a background live tab revived at its saved scroll 900, and the placeholder kept it across another quit".into())
}

/// 복사본을 읽다(동결 때의 자리에서 옮겨) 끝내면 다음 실행이 읽던 자리로 연다: 세션은 동결 때의 자리가 아니라 읽던 자리를 적고,
/// 복원은 그 복사본을 읽던 자리로 보인다. 예전에는 동결 때의 자리로 돌아갔다.
async fn quitting_while_reading_a_copy_keeps_the_reading_position(fx: &Arc<Fixtures>) -> Res {
    let e = Env::start(fx, &[], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    let a = e.open("long.html?reading").await;
    let orig = e.fx.url("long.html?reading");
    e.open("plain.html?other").await;
    let out = e.ctl.freeze_now(&a).await;
    ensure(matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }), format!("not frozen: {out:?}"))?;
    e.ctl.activate(&a).await.map_err(|x| x.to_string())?;
    sleep(1500).await;
    // 사용자가 복사본을 읽어 내려가다 앱을 끝낸다(끝내기 전에 읽어 두는 길이 읽던 자리를 본다)
    let s = e.session_of(&a).await;
    e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "scrollTo(0, 1500)" })).await.map_err(|x| x.to_string())?;
    ensure(wait_for(3000, || async { (scroll_y(&e, &a).await - 1500).abs() <= 2 }).await, "the copy did not scroll")?;
    e.ctl.refresh_for_quit(3000).await;
    e.ctl.begin_quit();
    let saved = e.saved().into_iter().flat_map(|s| s.windows).flat_map(|w| w.tabs).find(|t| t.url == orig).ok_or("the copy tab was not saved")?;
    ensure(saved.copy.is_some() && saved.scroll == Some((0, 1500)), format!("saved {:?} with copy {:?} instead of the reading position 1500", saved.scroll, saved.copy))?;
    let data = temp_dir("reading-restore");
    copy_dir(&e.data, &data);
    drop(e);
    // 다음 실행에서 이 탭이 뒤쪽 탭으로 복사본째 열리게 한다(활성 탭은 진짜 페이지로 열린다)
    seed(&data, session::FILE, vec![tab(&fx.url("plain.html?front"), true), SavedTab { active: false, ..saved }]);

    let e2 = Env::start(fx, &[], Vault::with_key(&KEY), Some(data), |s| s.tick_ms = 600_000).await;
    e2.ctl.restore_session().await;
    let copy_tab = std::sync::Mutex::new(None);
    let found = wait_for(20_000, || async {
        for t in e2.ctl.list_tabs() {
            let u = e2.url_of(&t.id).await;
            if frozen_url::parse(FETCH_BASE, &u).is_some_and(|p| !p.lazy && p.orig.as_deref() == Some(orig.as_str())) {
                *copy_tab.lock().unwrap() = Some(t.id);
                return true;
            }
        }
        false
    })
    .await;
    ensure(found, "the copy was not restored as a copy")?;
    let id = copy_tab.into_inner().unwrap().unwrap();
    e2.ready(&id).await;
    e2.ctl.activate(&id).await.map_err(|x| x.to_string())?;
    let y = wait_for(10_000, || async { (scroll_y(&e2, &id).await - 1500).abs() <= 2 }).await;
    ensure(y, format!("the restored copy is at {} instead of the reading position 1500", scroll_y(&e2, &id).await))?;
    Ok("the session kept the reading position 1500 of a scrolled copy and the restored copy opened there".into())
}

// ---- 되살린 기록 ----

/// 활성 탭의 기록을 쌓는 동안 보이는 탭이 자리표시 화면을 되살리지 않는다: 쌓은 기록은 [자리표시, 현재(진짜 페이지), 자리표시]이고 현재 항목에서 끝나며,
/// 뒤에 앞으로 가기 항목이 있어도 저장된 스크롤로 돌아온다.
async fn history_rebuild_keeps_placeholders_ends_on_the_current_entry_and_scrolls(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("rebuild");
    let (a, b, c) = (fx.url("long.html?e=a"), fx.url("long.html?e=b"), fx.url("long.html?e=c"));
    let mut t = tab(&b, true);
    t.history = vec![nav(&a), nav(&b), nav(&c)];
    t.index = 1;
    t.scroll = Some((0, 700));
    seed(&data, session::FILE, vec![t]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.restore_session().await;
    let id = {
        let found = wait_for(20_000, || async { e.ctl.list_tabs().iter().any(|t| t.url == b) }).await;
        ensure(found, format!("the current entry's tab never appeared: {:?}", e.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;
        e.ctl.list_tabs().into_iter().find(|t| t.url == b).unwrap().id
    };
    // 쌓기가 끝나고 자리가 잡힐 때까지
    ensure(wait_for(20_000, || async { e.history(&id).await.0.len() >= 3 }).await, format!("history not rebuilt: {:?}", e.history(&id).await))?;
    sleep(2500).await;
    let (urls, cur) = e.history(&id).await;
    let skip = usize::from(urls.first().is_some_and(|u| u == "about:blank"));
    let urls: Vec<String> = urls.into_iter().skip(skip).collect();
    let cur = cur - skip as i64;
    ensure(urls.len() == 3 && cur == 1, format!("history {urls:?} at {cur}"))?;
    let origin_of = |u: &str| frozen_url::parse(FETCH_BASE, u).filter(|p| p.lazy).and_then(|p| p.orig);
    ensure(origin_of(&urls[0]).as_deref() == Some(a.as_str()), format!("the first entry is not its placeholder (a visible tab revived it): {}", urls[0]))?;
    ensure(urls[1] == b, format!("the current entry is not the real page: {urls:?}"))?;
    ensure(origin_of(&urls[2]).as_deref() == Some(c.as_str()), format!("the forward entry is not its placeholder: {}", urls[2]))?;
    let s = e.session_of(&id).await;
    let y = wait_for(10_000, || async {
        let r = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "Math.round(scrollY)", "returnByValue": true })).await.unwrap();
        (r["result"]["value"].as_i64().unwrap_or(-1) - 700).abs() <= 2
    })
    .await;
    ensure(y, "the saved scroll position was lost on a tab with forward history")?;
    Ok("placeholder / real current page / placeholder, ends on the current entry at scroll 700".into())
}

/// 기록을 쌓는 동안 되살리라는 요청(탭이 보이게 됐다, 눌렀다, 오래 봤다 …)이 몇 번을 와도 자리표시 화면은 그대로다: 되살리면 그 항목이 진짜 주소로 바뀐다.
/// 쌓기가 끝나면 모든 항목이 자리표시 화면이고 현재 항목(마지막)만 진짜 페이지다.
async fn history_rebuild_ignores_revive_requests_while_building(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("rebuild-revive");
    let urls: Vec<String> = (0..24).map(|i| fx.url(&format!("plain.html?e={i}"))).collect();
    let mut t = tab(urls.last().unwrap(), true);
    t.history = urls.iter().map(|u| nav(u)).collect();
    t.index = urls.len() - 1;
    seed(&data, session::FILE, vec![t]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    let ctl = e.ctl.clone();
    let restoring = tokio::spawn(async move { ctl.restore_session().await });
    // 쌓는 동안 되살리라는 요청을 계속 보낸다
    let mut pestered = 0;
    let mut id = None;
    let end = Instant::now() + Duration::from_secs(60);
    while !restoring.is_finished() && Instant::now() < end {
        if let Some(t) = e.ctl.list_tabs().into_iter().find(|t| t.frozen) {
            id = Some(t.id.clone());
            let _ = e.ctl.user_revive(&t.id).await;
            pestered += 1;
        }
        sleep(40).await;
    }
    let _ = restoring.await;
    let id = id.ok_or("the restored tab was never a placeholder")?;
    ensure(pestered > 0, "no revive request was sent while rebuilding")?;
    ensure(wait_for(20_000, || async { e.history(&id).await.0.len() >= 24 }).await, format!("history not rebuilt: {:?}", e.history(&id).await.0.len()))?;
    sleep(1500).await;
    let (entries, cur) = e.history(&id).await;
    let skip = usize::from(entries.first().is_some_and(|u| u == "about:blank"));
    let entries: Vec<String> = entries.into_iter().skip(skip).collect();
    ensure(entries.len() == 24 && cur - skip as i64 == 23, format!("history length {} at {}", entries.len(), cur))?;
    let real: Vec<usize> = entries.iter().enumerate().filter(|(_, u)| !frozen_url::is_frozen(FETCH_BASE, u)).map(|(i, _)| i).collect();
    ensure(real == [23], format!("entries revived while the history was being rebuilt: real pages at {real:?} after {pestered} revive requests"))?;
    Ok(format!("{pestered} revive requests during the rebuild changed nothing"))
}

// ---- 남겨 둔 지난 세션 ----

/// 이어서 열기로 시작해도 남겨 둔 지난 세션은 지워지지 않고 키가 없는 실행에서도 그대로다. 새 탭 페이지로 시작하면 가장 최근 세션 하나로 바뀌고(탭이 없는 세션은 바꾸지 않는다),
/// "이전 세션 복원"은 그 세션을 열고 파일을 지운다.
async fn previous_session_is_never_deleted_implicitly(fx: &Arc<Fixtures>) -> Res {
    let (cur, pa, pb) = (fx.url("plain.html?cur"), fx.url("plain.html?prev-a"), fx.url("plain.html?prev-b"));
    let prev_file = |d: &Path| d.join(session::PREV_FILE);
    let prev_urls = |d: &Path| session::load(&Vault::with_key(&KEY), &prev_file(d)).map(|s| s.windows.into_iter().flat_map(|w| w.tabs).map(|t| t.url).collect::<Vec<_>>());

    // 1) 이어서 열기: 남겨 둔 지난 세션이 그대로다
    let data = temp_dir("prev-last");
    seed(&data, session::FILE, vec![tab(&cur, true)]);
    seed(&data, session::PREV_FILE, vec![tab(&pa, true), tab(&pb, false)]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.restore_session().await;
    ensure(prev_urls(&data) == Some(vec![pa.clone(), pb.clone()]), format!("continue-where-you-left-off deleted the kept session: {:?}", prev_urls(&data)))?;
    ensure(e.ctl.has_previous_session() && e.ctl.previous_session() == Some((1, 2)), "the kept session is not offered")?;
    // 2) "이전 세션 복원": 탭을 열고 파일을 지운다
    let n = e.ctl.restore_previous_session().await;
    ensure(n == 2, format!("restored {n} tabs"))?;
    ensure(wait_for(15_000, || async { [&pa, &pb].iter().all(|w| e.ctl.list_tabs().iter().any(|t| &&t.url == w || frozen_url::parse(FETCH_BASE, &t.url).and_then(|p| p.orig).as_deref() == Some(w.as_str()))) }).await, "the kept session's tabs did not open")?;
    ensure(!prev_file(&data).exists() && !e.ctl.has_previous_session(), "the kept session file stayed after it was restored")?;
    drop(e);

    // 3) 키 없이 이어서 열기: 파일은 그대로(예전에는 지웠다)
    let data = temp_dir("prev-keyless");
    seed(&data, session::FILE, vec![tab(&cur, true)]);
    seed(&data, session::PREV_FILE, vec![tab(&pa, true)]);
    let before = std::fs::read(prev_file(&data)).unwrap();
    let e = Env::start(fx, &[], Vault::open(&vault::Unavailable("denied")), Some(data.clone()), |_| {}).await;
    e.ctl.restore_session().await;
    ensure(std::fs::read(prev_file(&data)).ok().as_deref() == Some(before.as_slice()), "a keyless continue deleted or changed the kept session")?;
    drop(e);

    // 4) 새 탭 페이지로 시작: 지난 세션이 가장 최근 하나로 바뀐다
    let data = temp_dir("prev-newtab");
    seed(&data, session::FILE, vec![tab(&cur, true)]);
    seed(&data, session::PREV_FILE, vec![tab(&pa, true), tab(&pb, false)]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.set_startup(Startup::NewTab);
    e.ctl.restore_session().await;
    ensure(prev_urls(&data) == Some(vec![cur.clone()]), format!("the kept session was not replaced by the newest one: {:?}", prev_urls(&data)))?;
    drop(e);

    // 5) 탭이 없는 세션은 남겨 둔 세션을 바꾸지 않는다
    let data = temp_dir("prev-empty");
    seed(&data, session::FILE, Vec::new());
    seed(&data, session::PREV_FILE, vec![tab(&pa, true)]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.set_startup(Startup::NewTab);
    e.ctl.restore_session().await;
    ensure(prev_urls(&data) == Some(vec![pa.clone()]), format!("an empty session replaced the kept one: {:?}", prev_urls(&data)))?;
    Ok("kept across continue (also keyless), replaced only by a newer non-empty session, restored on request".into())
}

/// "이전 세션 복원"은 이미 일반 탭으로 열려 있는 주소를 겹쳐 열지 않는다(보통 복원처럼). 열려 있지 않은 탭만 연다.
/// 남겨 둔 탭이 모두 이미 열려 있어도 지난 세션을 되살린 것이므로 파일은 지운다.
async fn previous_session_restore_does_not_duplicate_open_tabs(fx: &Arc<Fixtures>) -> Res {
    let (cur, pa, pb) = (fx.url("plain.html?dup-cur"), fx.url("plain.html?dup-a"), fx.url("plain.html?dup-b"));
    let data = temp_dir("prev-dup");
    seed(&data, session::FILE, vec![tab(&cur, true)]);
    seed(&data, session::PREV_FILE, vec![tab(&pa, true), tab(&pb, false)]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.restore_session().await;
    // 지난 세션의 탭 하나(a)가 지금 이미 열려 있다
    let open_a = e.open("plain.html?dup-a").await;
    let n = e.ctl.restore_previous_session().await;
    ensure(n == 1, format!("restored {n} tabs, expected only the one that was not open"))?;
    let orig = |u: &str| frozen_url::parse(FETCH_BASE, u).and_then(|p| p.orig).unwrap_or_else(|| u.to_string());
    ensure(wait_for(15_000, || async { e.ctl.list_tabs().iter().any(|t| orig(&t.url) == pb) }).await, "the tab that was not open did not come back")?;
    sleep(500).await;
    let count = |w: &str| e.ctl.list_tabs().iter().filter(|t| orig(&t.url) == w).count();
    ensure(count(&pa) == 1, format!("the already open tab was opened again: {} tabs on {pa}", count(&pa)))?;
    ensure(e.ctl.list_tabs().iter().any(|t| t.id == open_a), "the open tab was closed")?;
    ensure(!data.join(session::PREV_FILE).exists(), "the kept session stayed after it was restored")?;
    drop(e);

    // 모두 이미 열려 있으면 아무 탭도 더하지 않고 파일은 지운다
    let data = temp_dir("prev-dup-all");
    seed(&data, session::FILE, vec![tab(&cur, true)]);
    seed(&data, session::PREV_FILE, vec![tab(&pa, true)]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.restore_session().await;
    e.open("plain.html?dup-a").await;
    let before = e.ctl.list_tabs().len();
    let n = e.ctl.restore_previous_session().await;
    sleep(700).await;
    ensure(n == 0 && e.ctl.list_tabs().len() == before, format!("restored {n} tabs although all were open ({} -> {})", before, e.ctl.list_tabs().len()))?;
    ensure(!data.join(session::PREV_FILE).exists(), "the kept session stayed although everything in it was open")?;
    Ok("only the closed tab was opened; a fully open session adds nothing and is consumed".into())
}

/// 닫은 탭 다시 열기(⌘⇧T)의 근거: 되살리지 않고 이번 실행이 남겨 둔 지난 세션은 열 것으로 내놓고(`previous_offer`), 이어서 열기로 되살렸거나 열고 난 뒤에는 내놓지 않는다.
/// 이번 실행에서 탭을 닫으면 `closed_this_run`이 서고, 그때부터는 크로미움의 닫은 항목이 지난 세션보다 앞선다.
async fn reopen_offers_the_previous_session_until_something_is_closed(fx: &Arc<Fixtures>) -> Res {
    use tabripple_core::session::Reopen;
    let (cur, pa, pb) = (fx.url("plain.html?ro-cur"), fx.url("plain.html?ro-a"), fx.url("plain.html?ro-b"));
    // 새 탭 페이지로 시작: 세션 파일이 지난 세션으로 남는다
    let data = temp_dir("reopen-newtab");
    seed(&data, session::FILE, vec![tab(&pa, true), tab(&pb, false)]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.set_startup(Startup::NewTab);
    e.ctl.restore_session().await;
    ensure(e.ctl.previous_offer() && !e.ctl.closed_this_run(), "the kept previous session is not offered right after a start on the new tab page")?;
    ensure(e.ctl.reopen_plan(false) == Reopen::PreviousSession, "nothing closed yet and Chromium has nothing: the previous session should open")?;
    ensure(e.ctl.reopen_plan(true) == Reopen::PreviousSession, "stale Chromium entries must not come before the previous session")?;
    // 탭을 열고 닫는다: 사용자가 닫은 것이다
    let t = e.open("plain.html?ro-open").await;
    ensure(!e.ctl.closed_this_run(), "opening a tab counted as a closure")?;
    e.ctl.close(&t).await.map_err(|x| x.to_string())?;
    ensure(wait_for(10_000, || async { e.ctl.closed_this_run() }).await, "closing a tab was not noticed")?;
    ensure(e.ctl.reopen_plan(true) == Reopen::Chromium, "after a closure Chromium's entry comes first")?;
    ensure(e.ctl.reopen_plan(false) == Reopen::PreviousSession, "with Chromium's list used up the previous session is next")?;
    // 지난 세션을 열면 더는 내놓지 않는다
    let n = e.ctl.restore_previous_session().await;
    ensure(n == 2 && !e.ctl.previous_offer() && e.ctl.reopen_plan(false) == Reopen::Nothing, format!("restored {n} tabs; offer still {}", e.ctl.previous_offer()))?;
    drop(e);

    // 이어서 열기: 되살렸고, 옛날에 남겨 둔 파일은 내놓지 않는다
    let data = temp_dir("reopen-last");
    seed(&data, session::FILE, vec![tab(&cur, true)]);
    seed(&data, session::PREV_FILE, vec![tab(&pa, true)]);
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.restore_session().await;
    ensure(e.ctl.has_previous_session() && !e.ctl.previous_offer(), "an old kept file was offered after the session was continued")?;
    ensure(e.ctl.reopen_plan(false) == Reopen::Nothing, "nothing should reopen after continuing the session")?;
    // 끝내는 중에 닫히는 탭은 사용자가 닫은 것이 아니다
    e.ctl.begin_shutdown();
    let id = e.ctl.list_tabs().first().map(|t| t.id.clone()).ok_or("no tab after the restore")?;
    let _ = e.ctl.close(&id).await;
    sleep(800).await;
    ensure(!e.ctl.closed_this_run(), "a tab closed by the quit counted as a closure")?;
    Ok("offered until something is closed, then Chromium's entries first; consumed once opened; not offered after continue; quit closures do not count".into())
}

/// 키는 받았는데 복사본을 디스크로 옮기지 못하면(복사본 폴더에 쓸 수 없다) "저장 안 됨"으로 알리고, 쓸 수 있게 되면 주기 작업이 다시 옮겨 알림이 사라진다.
async fn a_failed_copy_move_is_reported_and_retried(fx: &Arc<Fixtures>) -> Res {
    use std::os::unix::fs::PermissionsExt;
    let v = Vault::open(&vault::Unavailable("denied"));
    let e = Env::start(fx, &[], v.clone(), None, |s| s.tick_ms = 200).await;
    e.ctl.restore_session().await;
    let a = e.open("long.html?move-fail").await;
    e.open("blank.html").await;
    let copy = match e.ctl.freeze_now(&a).await {
        tabripple_core::FreezeOutcome::Frozen { copy, .. } => copy,
        other => return Err(format!("not frozen: {other:?}")),
    };
    let copies = e.data.join("copies");
    // 복사본 폴더에 새 폴더를 만들 수 없다(디스크가 가득 찬 것과 같은 모양의 실패). 시험이 어떻게 끝나든 폴더를 되돌려 지울 수 있게 한다
    struct Writable(PathBuf);
    impl Drop for Writable {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }
    let _guard = Writable(copies.clone());
    std::fs::set_permissions(&copies, std::fs::Permissions::from_mode(0o500)).map_err(|x| x.to_string())?;
    let restore_mode = || std::fs::set_permissions(&copies, std::fs::Permissions::from_mode(0o700));
    ensure(v.retry_held(&Fixed), "the key was not received")?;
    e.ctl.vault_unlocked().await;
    ensure(e.ctl.data_not_saved().is_some(), "the copy move failed but the controller reported that everything is saved")?;
    ensure(!copies.join(&copy).exists(), "the copy reached the disk although the folder was read-only")?;
    // 몇 주기를 지나도 그대로 알린다
    sleep(800).await;
    ensure(e.ctl.data_not_saved().is_some(), "the failure notice disappeared by itself")?;
    // 쓸 수 있게 되면 주기 작업이 옮긴다
    restore_mode().map_err(|x| x.to_string())?;
    let moved = wait_for(10_000, || async { copies.join(&copy).is_dir() }).await;
    ensure(moved, "the copy was never moved to disk after the folder became writable (no periodic retry)")?;
    ensure(wait_for(5_000, || async { e.ctl.data_not_saved().is_none() }).await, "the notice stayed after the copy was saved")?;
    Ok("a failed move is reported as not saved, retried every tick, and cleared once the copy is on disk".into())
}

// ---- 지우기 ----

/// 데이터 지우기는 남겨 둔 지난 세션과 에이전트 작업공간 파일도 지운다(탭 주소와 제목이 든 기록이다).
async fn wipe_all_removes_the_kept_session_and_workspaces_file(fx: &Arc<Fixtures>) -> Res {
    let data = temp_dir("wipe-all");
    seed(&data, session::PREV_FILE, vec![tab(&fx.url("plain.html?prev"), true)]);
    let ws = data.join(session::WORKSPACES_FILE);
    ensure(Vault::with_key(&KEY).write(&ws, "workspaces", br#"{"workspaces":[]}"#).unwrap(), "seed")?;
    let e = Env::start(fx, &[], Vault::with_key(&KEY), Some(data.clone()), |_| {}).await;
    e.ctl.restore_session().await;
    ensure(data.join(session::PREV_FILE).exists() && ws.exists(), "seed files missing")?;
    e.ctl.wipe_all().await;
    ensure(!data.join(session::PREV_FILE).exists(), "session-prev.json survived the wipe")?;
    ensure(!ws.exists(), "workspaces.json survived the wipe")?;
    ensure(!e.ctl.has_previous_session(), "the wiped session is still offered")?;
    Ok("session-prev.json and workspaces.json are removed".into())
}

async fn bridge_attached(cdp: &Cdp) -> Option<bool> {
    bridge_target(cdp).await.map(|t| t["attached"] == json!(true))
}

/// 여러 곳이 동시에 확장 다리를 부르면 DevTools 세션은 하나만 붙고, 끝내기가 시작되면 모두 떨어진다(붙은 채 창이 닫히면 앱이 끝나지 않는 일이 있었다).
async fn bridge_attaches_once_and_detaches_at_quit(fx: &Arc<Fixtures>) -> Res {
    let e = bridge_env(fx).await;
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
    let _tab = e.open("plain.html").await;
    let before = trace_text().matches("bridge: attached to the session bridge extension").count();
    let calls = futures_util::future::join_all((0..6).map(|_| e.ctl.session_bridge_ready())).await;
    ensure(calls.iter().all(|ok| *ok), format!("calls {calls:?}"))?;
    let attaches = trace_text().matches("bridge: attached to the session bridge extension").count() - before;
    ensure(attaches == 1, format!("{attaches} sessions attached for six simultaneous calls"))?;
    ensure(bridge_attached(&e.cdp).await == Some(true), "the bridge session is not attached")?;
    // 끝내기가 시작된다: 붙은 세션이 모두 떨어지고, 이 뒤로는 다시 붙지 않는다
    e.ctl.begin_shutdown();
    ensure(wait_for(10_000, || async { bridge_attached(&e.cdp).await == Some(false) }).await, "the bridge session stayed attached after quit began")?;
    ensure(!e.ctl.session_bridge_ready().await, "the bridge re-attached while quitting")?;
    sleep(500).await;
    ensure(bridge_attached(&e.cdp).await == Some(false), "the bridge attached again while quitting")?;
    Ok("one session for six calls; detached when quit began and not re-attached".into())
}

/// 끝내기 직전의 읽기는 탭 줄 자리를 읽은 뒤 모든 탭의 창 소속을 다시 묻는다. 돌아가며 3개만 보면 끌어서 다른 창으로 옮긴 탭이 낡은 창에 남은 채 저장된다.
/// 탭 여섯 개를 두 번째 창으로 옮기고(확장의 `chrome.tabs.move`: 컨트롤러는 모른다) 주기 작업이 돌지 않는 상태에서 끝내기 직전 읽기와 마지막 저장을 한다.
async fn final_save_follows_tabs_moved_between_windows(fx: &Arc<Fixtures>) -> Res {
    let args = bridge_args();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let e = Env::start(fx, &refs, Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
    // 첫 창의 탭 여섯 개
    let mut moved = Vec::new();
    for i in 0..6 {
        moved.push(e.open(&format!("plain.html?m{i}")).await);
    }
    // 두 번째 창의 탭(새 탭은 가장 최근 창에 열리므로 첫 창의 탭을 모두 연 뒤에 만든다)
    let r = e.cdp.browser("Target.createTarget", json!({ "url": fx.url("plain.html?w2-home"), "newWindow": true })).await.map_err(|x| x.to_string())?;
    let home = r["targetId"].as_str().ok_or("no target id")?.to_string();
    e.ready(&home).await;
    let window_of = |id: &str| e.ctl.list_tabs().into_iter().find(|t| t.id == id).map(|t| t.window_id);
    ensure(window_of(&home) != window_of(&moved[0]), "the second window did not get its own window id")?;
    // 확장으로 여섯 개를 두 번째 창으로 옮긴다
    let w = bridge_target(&e.cdp).await.ok_or("no bridge target")?;
    let sess = e.cdp.browser("Target.attachToTarget", json!({ "targetId": w["targetId"], "flatten": true })).await.map_err(|x| x.to_string())?["sessionId"].as_str().unwrap_or_default().to_string();
    let ids = serde_json::to_string(&moved).unwrap();
    let expr = format!(
        "(async()=>{{const t=await chrome.debugger.getTargets();const m=new Map(t.filter(x=>x.type==='page'&&x.tabId!==undefined).map(x=>[x.id,x.tabId]));\
         const dest=await chrome.tabs.get(m.get({home:?}));await chrome.tabs.move({ids}.map(x=>m.get(x)),{{windowId:dest.windowId,index:-1}});return 'ok';}})()"
    );
    let out = e.cdp.page(&sess, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true })).await.map_err(|x| x.to_string())?;
    ensure(out["result"]["value"] == json!("ok"), format!("the extension could not move the tabs: {out}"))?;
    let _ = e.cdp.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
    // 컨트롤러는 아직 모른다(주기 작업은 돌지 않는다)
    ensure(window_of(&moved[5]) != window_of(&home), "the controller already knew about the move")?;
    e.ctl.refresh_for_quit(5000).await;
    e.ctl.begin_quit();
    let saved = e.saved().ok_or("nothing saved")?;
    let home_url = fx.url("plain.html?w2-home");
    let win = saved.windows.iter().find(|w| w.tabs.iter().any(|t| t.url == home_url)).ok_or("the second window is not in the session")?;
    let in_win: Vec<&str> = win.tabs.iter().map(|t| t.url.as_str()).collect();
    let missing: Vec<usize> = (0..6).filter(|i| !in_win.contains(&fx.url(&format!("plain.html?m{i}")).as_str())).collect();
    ensure(missing.is_empty(), format!("tabs {missing:?} moved to the second window were saved in their old window: {:?}", saved.windows.iter().map(|w| w.tabs.iter().map(|t| t.url.rsplit('?').next().unwrap_or("")).collect::<Vec<_>>()).collect::<Vec<_>>()))?;
    Ok(format!("all six moved tabs were saved with the second window ({} tabs there)", win.tabs.len()))
}

/// 붙는 데 몇 초 걸리는 새 탭도 창 번호를 바로 알아서, 그 사이 끝내거나 저장해도 같은 창의 탭으로 적힌다(예전에는 창 번호 없음(0)이 혼자만의 창으로 저장됐다).
async fn a_tab_that_is_slow_to_attach_is_saved_in_its_window(fx: &Arc<Fixtures>) -> Res {
    let e = Env::start(fx, &[], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    let first = e.open("plain.html?first").await;
    // 둘째 탭은 붙이기가 2.6초 걸린다: 만든 직후(붙기 전)에 끝내기 위한 마지막 저장을 한다
    e.ctl.inject_prepare_delay(2600);
    let second = e.ctl.open(&fx.url("plain.html?second"), false).await.map_err(|x| x.to_string())?;
    e.ctl.inject_prepare_delay(0);
    ensure(wait_for(5000, || async { e.ctl.list_tabs().iter().any(|t| t.id == second) }).await, "the new tab never showed up in the table")?;
    ensure(e.ctl.list_tabs().iter().any(|t| t.id == second && !t.attached), "the new tab was already attached: the delay did not hold")?;
    ensure(wait_for(2000, || async { e.ctl.list_tabs().iter().any(|t| t.id == second && t.window_id != 0) }).await, "the new tab had no window id before it attached")?;
    e.ctl.begin_quit();
    let saved = e.saved().ok_or("nothing saved")?;
    let urls: Vec<Vec<&str>> = saved.windows.iter().map(|w| w.tabs.iter().map(|t| t.url.rsplit('?').next().unwrap_or("")).collect()).collect();
    ensure(saved.windows.len() == 1 && saved.windows[0].tabs.len() == 2, format!("the two tabs of one window were saved as {urls:?}"))?;
    let _ = first;
    Ok(format!("a tab saved before it attached stays in its window: {urls:?}"))
}

/// 컨트롤러가 놓친 페이지(대상 발견 이벤트가 유실됐거나 켜지는 동안 크로미움이 스스로 만든 탭)는 주기 작업이 대상 목록에서 다시 올려 붙인다.
/// 모르는 탭은 동결도 세션 저장도 에이전트 목록도 지나쳐 버린다.
async fn a_page_the_controller_missed_is_adopted_again(fx: &Arc<Fixtures>) -> Res {
    let e = Env::start(fx, &[], Vault::with_key(&KEY), None, |s| s.tick_ms = 300).await;
    e.ctl.restore_session().await;
    let kept = e.open("plain.html?kept").await;
    let missed = e.open("plain.html?missed").await;
    e.ctl.inject_forget_tab(&missed);
    ensure(!e.ctl.list_tabs().iter().any(|t| t.id == missed), "the tab was not removed from the table")?;
    ensure(wait_for(10_000, || async { e.ctl.list_tabs().iter().any(|t| t.id == missed) }).await, "the controller never adopted the page it had missed")?;
    ensure(wait_for(15_000, || async { e.ctl.list_tabs().iter().any(|t| t.id == missed && t.attached) }).await, "the adopted page was never attached")?;
    ensure(e.ctl.list_tabs().iter().any(|t| t.id == kept), "a known tab was lost")?;
    ensure(wait_for(10_000, || async { e.saved_urls().iter().any(|u| u.contains("missed")) }).await, "the adopted page is not in the saved session")?;
    Ok("a page missing from the table was adopted, attached and saved in the session".into())
}

/// 확장 다리에 붙는 도중 부른 쪽이 버려져도(끝내기 직전 읽기가 시간 안에 끝나지 않았다) 이미 보낸 붙이기 요청이 나중에 성공해 세션이 붙은 채 남지 않는다.
/// 붙이기는 로컬 파이프에서 1ms 안팎에 끝나므로, 부른 쪽을 0.1ms부터 25µs씩 늦춘 시각에 버려 보며(붙이기 요청이 가는 도중에 걸릴 때까지)
/// 끝내기를 시작하면 붙은 세션이 모두 떨어지는지 본다.
async fn bridge_attach_cancelled_midway_is_detached_at_quit(fx: &Arc<Fixtures>) -> Res {
    let e = bridge_env(fx).await;
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
    let _tab = e.open("plain.html").await;
    let mut attached_after_cancel = 0;
    for step in 0..80u64 {
        ensure(wait_for(5_000, || async { bridge_attached(&e.cdp).await != Some(true) }).await, format!("step {step}: the bridge was still attached before the call"))?;
        let us = 100 + step * 25;
        let _ = tokio::time::timeout(Duration::from_micros(us), e.ctl.session_bridge_ready()).await;
        sleep(120).await;
        if bridge_attached(&e.cdp).await == Some(true) {
            attached_after_cancel += 1;
        }
        e.ctl.begin_shutdown();
        let freed = wait_for(4_000, || async { bridge_attached(&e.cdp).await != Some(true) }).await;
        e.ctl.cancel_shutdown();
        ensure(freed, format!("step {step} (cancelled after {us} us): a bridge session attached by a cancelled call stayed attached after quit began"))?;
    }
    Ok(format!("no session leaked in 80 cancelled calls ({attached_after_cancel} of them had attached before the quit)"))
}

/// 확대 수준(`partition.per_host_zoom_levels`)을 적어 둔 크롬 프로필 폴더와 그 명령줄 인자. 호스트마다 (호스트, 수준).
fn zoom_profile(hosts: &[(&str, f64)]) -> (PathBuf, String) {
    zoom_profile_with_default(None, hosts)
}

/// `zoom_profile`에 크롬 기본 배율(`partition.default_zoom_level`의 확대 수준)을 더한다.
fn zoom_profile_with_default(default: Option<f64>, hosts: &[(&str, f64)]) -> (PathBuf, String) {
    let prof = temp_dir("zoomprofile");
    std::fs::create_dir_all(prof.join("Default")).unwrap();
    let map: serde_json::Map<String, Value> = hosts.iter().map(|(h, l)| (h.to_string(), json!(l))).collect();
    let mut prefs = json!({ "partition": { "per_host_zoom_levels": { "x": map } } });
    if let Some(d) = default {
        prefs["partition"]["default_zoom_level"] = json!({ "x": d });
    }
    std::fs::write(prof.join("Default/Preferences"), prefs.to_string()).unwrap();
    let arg = format!("--user-data-dir={}", prof.display());
    (prof, arg)
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (p, q) = (e.path(), to.join(e.file_name()));
        if p.is_dir() {
            copy_dir(&p, &q);
        } else {
            std::fs::copy(&p, &q).unwrap();
        }
    }
}

/// 110%로 보던 사이트에서 언 탭은 앱을 다시 켜 복원해도 그 복사본의 확대 단계 호스트(`frozen_url::zoom_base`)로 열려 살아 있던 배율로 보인다
/// (복원은 복사본 id만 남기므로 복사본에 적은 확대 단계 `Meta::zoom`으로 주소를 다시 만든다).
async fn a_zoomed_sites_copy_is_restored_on_its_zoom_host(fx: &Arc<Fixtures>) -> Res {
    let level = frozen_url::zoom_level(110).ok_or("no level")?;
    let zbase = frozen_url::zoom_base(FETCH_BASE, Some(110));
    let zhost = zbase.split("//").nth(1).and_then(|r| r.split('/').next()).unwrap_or_default().to_string();
    let seeded = [("127.0.0.1", level), (zhost.as_str(), level)];
    let (prof1, arg1) = zoom_profile(&seeded);
    let e = Env::start(fx, &[&arg1], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    let a = e.open("plain.html?zoomed").await;
    e.open("plain.html?front").await;
    let out = e.ctl.freeze_now(&a).await;
    ensure(matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }), format!("not frozen: {out:?}"))?;
    let frozen_at = e.url_of(&a).await;
    ensure(frozen_at.starts_with(&zbase), format!("the copy is not on its zoom host: {frozen_at}"))?;
    e.ctl.refresh_for_quit(3000).await;
    e.ctl.begin_quit();
    let data = temp_dir("zoom-restore");
    copy_dir(&e.data, &data);
    drop(e);
    let _ = std::fs::remove_dir_all(&prof1);

    let (prof2, arg2) = zoom_profile(&seeded);
    let e2 = Env::start(fx, &[&arg2], Vault::with_key(&KEY), Some(data), |s| s.tick_ms = 600_000).await;
    e2.ctl.restore_session().await;
    let zoomed_orig = e2.fx.url("plain.html?zoomed");
    let found = std::sync::Mutex::new(String::new());
    let ok = wait_for(15_000, || async {
        for t in e2.ctl.list_tabs() {
            let u = e2.url_of(&t.id).await;
            if frozen_url::parse(FETCH_BASE, &u).and_then(|p| p.orig).as_deref() == Some(zoomed_orig.as_str()) {
                *found.lock().unwrap() = format!("{} {u}", t.id);
                return u.starts_with(&zbase);
            }
        }
        false
    })
    .await;
    let found = found.into_inner().unwrap();
    let _ = std::fs::remove_dir_all(&prof2);
    ensure(ok, format!("the restored copy is not on its zoom host: {found:?}"))?;
    Ok(format!("frozen at {}…, restored at {}…", &frozen_at[..frozen_at.len().min(40)], &found[..found.len().min(60)]))
}

/// 크롬 기본 배율을 110%로 둔 사용자: 항목이 없는 사이트(110%로 보인다)에서 언 탭은 110% 단계의 호스트에 열리고(그 호스트도 항목 없이 기본 배율 110%다),
/// 앱을 다시 켜 복원해도 그 호스트로 열려 110%로 보이며(innerWidth·devicePixelRatio가 살아 있던 탭과 같다), 되살리면 110%로 돌아온다.
async fn a_copy_under_a_110_percent_default_is_restored_at_110_percent(fx: &Arc<Fixtures>) -> Res {
    let l110 = frozen_url::zoom_level(110).ok_or("no level")?;
    let zbase = frozen_url::zoom_base(FETCH_BASE, Some(110));
    const PROBE: &str = "[innerWidth, innerHeight, devicePixelRatio]";
    async fn eval(e: &Env, id: &str, expr: &str) -> Value {
        for _ in 0..30 {
            let s = e.session_of(id).await;
            if let Ok(r) = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await {
                if let Some(v) = r.pointer("/result/value") {
                    return v.clone();
                }
            }
            sleep(200).await;
        }
        Value::Null
    }
    let (prof1, arg1) = zoom_profile_with_default(Some(l110), &[]);
    let e = Env::start(fx, &[&arg1], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    let a = e.open("plain.html?default110").await;
    let live = eval(&e, &a, PROBE).await;
    ensure((live[2].as_f64().unwrap_or(0.0) - 1.1).abs() < 0.01, format!("the site is not at the 110% default: {live}"))?;
    e.open("plain.html?front").await;
    let out = e.ctl.freeze_now(&a).await;
    ensure(matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }), format!("not frozen: {out:?}"))?;
    let frozen_at = e.url_of(&a).await;
    ensure(frozen_at.starts_with(&zbase), format!("the copy is not on the 110% host: {frozen_at}"))?;
    e.ctl.refresh_for_quit(3000).await;
    e.ctl.begin_quit();
    let data = temp_dir("zoom-default-restore");
    copy_dir(&e.data, &data);
    drop(e);
    let _ = std::fs::remove_dir_all(&prof1);

    let (prof2, arg2) = zoom_profile_with_default(Some(l110), &[]);
    let e2 = Env::start(fx, &[&arg2], Vault::with_key(&KEY), Some(data), |s| s.tick_ms = 600_000).await;
    e2.ctl.restore_session().await;
    let orig = e2.fx.url("plain.html?default110");
    let found = std::sync::Mutex::new(None::<(String, String)>);
    let ok = wait_for(15_000, || async {
        for t in e2.ctl.list_tabs() {
            let u = e2.url_of(&t.id).await;
            if frozen_url::parse(FETCH_BASE, &u).and_then(|p| p.orig).as_deref() == Some(orig.as_str()) {
                *found.lock().unwrap() = Some((t.id.clone(), u.clone()));
                return u.starts_with(&zbase);
            }
        }
        false
    })
    .await;
    let found = found.into_inner().unwrap();
    let result = async {
        ensure(ok, format!("the restored copy is not on the 110% host: {found:?}"))?;
        let (tab, _) = found.clone().ok_or("no restored tab")?;
        let restored = eval(&e2, &tab, PROBE).await;
        ensure(restored == live, format!("the restored copy shows {restored}, the live page was {live}"))?;
        e2.ctl.revive(&tab).await.map_err(|e| e.to_string())?;
        let back = wait_for(15_000, || async { !frozen_url::is_frozen(FETCH_BASE, &e2.url_of(&tab).await) && eval(&e2, &tab, PROBE).await == live }).await;
        let revived = eval(&e2, &tab, PROBE).await;
        ensure(back, format!("after revive the page shows {revived}, it was {live}"))?;
        Ok(format!("live {live}, restored copy {restored}, revived {revived}"))
    }
    .await;
    let _ = std::fs::remove_dir_all(&prof2);
    result
}

// ---- 복원한 탭의 제목·아이콘 ----

/// 탭을 `url`로 옮기고 그 주소가 될 때까지 기다린다.
async fn goto(e: &Env, id: &str, url: &str) -> Result<(), String> {
    let s = e.session_of(id).await;
    e.cdp.page(&s, "Page.navigate", json!({ "url": url })).await.map_err(|x| x.to_string())?;
    ensure(wait_for(10_000, || async { e.url_of(id).await == url }).await, format!("tab {id} did not reach {url}"))?;
    sleep(400).await;
    Ok(())
}

/// 복원 동안 탭마다 본 것: (복원 시작부터 ms, 무엇). 무엇은 `nav <주소>`(주 프레임이 새 문서로 갔다)나 `title <제목>`(탭의 제목이 바뀌었다).
type Seen = std::collections::BTreeMap<String, Vec<(u128, String)>>;

/// 탭 제목을 `until`까지 10ms마다 읽어 바뀔 때마다 적는다. 크로미움은 제목만 바뀔 때 `Target.targetInfoChanged`를 보내지 않으므로 이벤트로는 알 수 없다
/// (탭 줄은 제목을 모아서 고치므로, 이보다 촘촘히 읽으면 탭 줄이 보일 수 있는 제목은 모두 잡힌다).
async fn poll_titles(cdp: Cdp, t0: Instant, stop: Arc<std::sync::atomic::AtomicBool>) -> Seen {
    let mut seen = Seen::new();
    let mut title: std::collections::HashMap<String, String> = Default::default();
    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
        if let Ok(r) = cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "page" }] })).await {
            let at = t0.elapsed().as_millis();
            for i in r["targetInfos"].as_array().into_iter().flatten() {
                let (Some(t), Some(ti)) = (i["targetId"].as_str(), i["title"].as_str()) else { continue };
                if title.get(t).map(String::as_str) != Some(ti) {
                    title.insert(t.to_string(), ti.to_string());
                    seen.entry(t.to_string()).or_default().push((at, format!("title {ti}")));
                }
            }
        }
        sleep(10).await;
    }
    seen
}

/// `rx`로 들어오는 CDP 이벤트에서 페이지 탭마다 주 프레임이 새 문서로 간 것을 `until`까지 적는다.
async fn record_tabs(mut rx: tokio::sync::broadcast::Receiver<tabripple_core::cdp::Event>, t0: Instant, stop: Arc<std::sync::atomic::AtomicBool>) -> Seen {
    let mut seen = Seen::new();
    let mut sess: std::collections::HashMap<String, String> = Default::default();
    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
        let ev = match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
            Ok(Ok(ev)) => ev,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(_)) => break,
            Err(_) => continue,
        };
        let at = t0.elapsed().as_millis();
        match ev.method.as_str() {
            "Target.attachedToTarget" => {
                if let (Some(s), Some(t)) = (ev.params["sessionId"].as_str(), ev.params["targetInfo"]["targetId"].as_str()) {
                    sess.insert(s.to_string(), t.to_string());
                }
            }
            "Page.frameNavigated" if ev.params["frame"]["parentId"].is_null() => {
                let Some(t) = ev.session.as_deref().and_then(|s| sess.get(s)) else { continue };
                let u = ev.params["frame"]["url"].as_str().unwrap_or("");
                seen.entry(t.clone()).or_default().push((at, format!("nav {u}")));
            }
            "Page.navigatedWithinDocument" => {
                let Some(t) = ev.session.as_deref().and_then(|s| sess.get(s)) else { continue };
                if ev.params["frameId"].as_str() == Some(t.as_str()) {
                    let u = ev.params["url"].as_str().unwrap_or("");
                    seen.entry(t.clone()).or_default().push((at, format!("same-doc {u}")));
                }
            }
            _ => {}
        }
    }
    seen
}

/// 다시 켜서 복원한 동결 탭은 처음 그려질 때부터 마지막 제목과 아이콘이다: 탭마다 복사본 문서를 한 번만 열고(뒤로/앞으로 가기 기록을 쌓느라
/// 자리표시 화면을 차례로 열었다 돌아오지 않는다), 제목은 한 번만 정해지며, 그 문서가 동결 때 받아 둔 사이트 아이콘을 `<head>`에 들고 있다.
async fn restored_frozen_tabs_show_their_final_title_and_icon_at_once(fx: &Arc<Fixtures>) -> Res {
    let e = Env::start(fx, &[], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    // 기록이 있는 탭 둘(아이콘이 있는 사이트로 끝나는 것, 아이콘 없는 페이지로 끝나는 것)과 기록이 없는 탭 하나
    let a = e.open("plain.html?fl-a0").await;
    goto(&e, &a, &fx.url("icon.html?fl-a1")).await?;
    goto(&e, &a, &fx.url("plain.html?fl-a2")).await?;
    goto(&e, &a, &fx.url("icon.html?fl-a3")).await?;
    let b = e.open("icon.html?fl-b0").await;
    goto(&e, &b, &fx.url("plain.html?fl-b1")).await?;
    goto(&e, &b, &fx.url("icon.html?fl-b2")).await?;
    // 뒤로 가서 앞으로 가기 항목이 남은 탭
    let s = e.session_of(&b).await;
    let _ = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "history.back()" })).await;
    ensure(wait_for(10_000, || async { e.url_of(&b).await == fx.url("plain.html?fl-b1") }).await, "history.back did not land")?;
    sleep(400).await;
    let c = e.open("icon.html?fl-c").await;
    e.open("plain.html?fl-front").await;
    let mut frozen = Vec::new();
    for id in [&a, &b, &c] {
        // 얼리기 점검(`guard`)이 바쁜 기계에서 시간을 넘기면 다시 해 본다(이 시험이 보는 것은 복원이다)
        let mut out = e.ctl.freeze_now(id).await;
        for _ in 0..2 {
            if matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }) {
                break;
            }
            sleep(1000).await;
            out = e.ctl.freeze_now(id).await;
        }
        ensure(matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }), format!("not frozen: {out:?}"))?;
        frozen.push(frozen_url::parse(FETCH_BASE, &e.url_of(id).await).and_then(|p| p.orig).unwrap_or_default());
    }
    e.ctl.refresh_for_quit(3000).await;
    e.ctl.begin_quit();
    let data = temp_dir("title-flip");
    copy_dir(&e.data, &data);
    drop(e);

    let (a3, b1, cc) = (fx.url("icon.html?fl-a3"), fx.url("plain.html?fl-b1"), fx.url("icon.html?fl-c"));
    ensure(frozen == [a3.clone(), b1.clone(), cc.clone()], format!("frozen at the wrong entries: {frozen:?}"))?;

    // 다시 켠다(크롬 UI의 뒤로 가기를 부르려고 확장 다리를 올린다)
    let args = bridge_args();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let mark = trace_text().len();
    let e2 = Env::start(fx, &refs, Vault::with_key(&KEY), Some(data), |s| s.tick_ms = 600_000).await;
    let t0 = Instant::now();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rec = tokio::spawn(record_tabs(e2.cdp.subscribe(), t0, stop.clone()));
    let titles = tokio::spawn(poll_titles(e2.cdp.clone(), t0, stop.clone()));
    e2.ctl.restore_session().await;
    sleep(2000).await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut seen = rec.await.map_err(|x| x.to_string())?;
    for (t, mut evs) in titles.await.map_err(|x| x.to_string())? {
        seen.entry(t).or_default().append(&mut evs);
    }
    for evs in seen.values_mut() {
        evs.sort_by_key(|(ms, _)| *ms);
    }
    let short = |s: &str| {
        let s = s.replace(FETCH_BASE, "F/");
        if s.chars().count() > 70 { format!("{}…", s.chars().take(70).collect::<String>()) } else { s }
    };
    let log_of = |t: &str| seen.get(t).map(|evs| evs.iter().map(|(ms, w)| format!("{ms}ms {}", short(w))).collect::<Vec<_>>().join(" | ")).unwrap_or_default();
    let restored = trace_text()[mark..].to_string();

    // 복원한 탭: 원래 주소 → 탭
    let mut tabs = std::collections::HashMap::new();
    for t in e2.ctl.list_tabs() {
        let u = e2.url_of(&t.id).await;
        if let Some(p) = frozen_url::parse(FETCH_BASE, &u) {
            tabs.insert(p.orig.clone().unwrap_or_default(), (t.id.clone(), u, p));
        }
    }
    let mut icons = Vec::new();
    // 앞으로 가기 항목의 제목이 잠깐 보인 시간(ms)
    let mut flashes: Vec<u128> = Vec::new();
    for orig in [&a3, &b1, &cc] {
        let (tid, url, p) = tabs.get(orig).ok_or(format!("{orig} was not restored as a frozen tab: {:?}", tabs.keys().collect::<Vec<_>>()))?;
        let log = log_of(tid);
        // 문서는 한 번만 열렸다: 복사본 그대로(시험의 CDP 서버는 빈 탭을 만든 뒤 옮기므로 그 빈 페이지는 뺀다)
        let navs: Vec<&str> = seen.get(tid).into_iter().flatten().filter_map(|(_, w)| w.strip_prefix("nav ")).filter(|u| *u != "about:blank").collect();
        ensure(navs.len() == 1 && navs[0] == url.as_str() && !p.lazy, format!("{orig}: the tab loaded {} documents, not just its copy: {log}", navs.len()))?;
        let served = restored.lines().filter(|l| l.contains(&format!("site: copy {} opened as", &p.id[..6]))).count();
        ensure(served == 1, format!("{orig}: the copy was served {served} times: {log}"))?;
        // 제목은 한 번 정해지면 그대로다. 그 전에는 문서가 제목을 내기 전의 빈 값·주소뿐이다(크롬이 어느 탭에나 잠깐 보이는 값).
        // 앞으로 가기 항목이 있는 탭은 그 항목에 제 제목을 적고 돌아오는 몇 ms 동안 그 제목일 수 있다(`make_in_place`): 곧바로(100ms 안) 제 제목으로 돌아와야 한다
        let fwd: Vec<String> = if *orig == b1 { vec!["Mail 메일".to_string()] } else { Vec::new() };
        let all_ts: Vec<(u128, &str)> = seen[tid].iter().filter_map(|(ms, w)| w.strip_prefix("title ").map(|t| (*ms, t))).collect();
        let fin = all_ts.last().ok_or(format!("{orig}: no title seen"))?.1;
        let copy_title = if *orig == b1 { "plain" } else { "Mail 메일" };
        ensure(fin == copy_title, format!("{orig}: the final title is not the copy's: {fin:?} ({log})"))?;
        let brief = |k: usize| fwd.iter().any(|f| f == all_ts[k].1) && all_ts.get(k + 1).is_some_and(|(ms, t)| *t == fin && ms - all_ts[k].0 <= 100);
        for k in (0..all_ts.len()).filter(|k| brief(*k)) {
            flashes.push(all_ts[k + 1].0 - all_ts[k].0);
        }
        let ts: Vec<&str> = all_ts.iter().enumerate().filter(|(k, _)| !brief(*k)).map(|(_, (_, t))| *t).collect();
        let at = ts.iter().position(|t| *t == fin).unwrap();
        let before_ok = ts[..at].iter().all(|t| t.is_empty() || *t == "about:blank" || t.contains(".invalid/"));
        ensure(before_ok && ts[at..].iter().all(|t| *t == fin), format!("{orig}: the tab title changed {} times: {log}", all_ts.len()))?;
        // 아이콘: 복사본 문서가 처음부터 하나를 머리에 들고 있다
        let s = e2.session_of(tid).await;
        let r = e2.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "[...document.querySelectorAll('link[rel~=icon]')].map(l => l.getAttribute('href'))", "returnByValue": true })).await.map_err(|x| x.to_string())?;
        let links: Vec<String> = r["result"]["value"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
        ensure(links.len() == 1 && links[0].starts_with("data:image/svg+xml;base64,"), format!("{orig}: the copy does not carry one tab icon: {links:?}"))?;
        icons.push(links[0].clone());
    }
    ensure(icons[0] != icons[1] && icons[0] == icons[2], "the copies of the page with a site icon and the page without one show the same tab icon")?;

    // 기록: 앞뒤 항목은 자리표시 화면이고 불러왔을 때와 같은 제목이다(크롬의 뒤로/앞으로 가기 메뉴에 항목마다 제 제목이 보인다). 현재 항목은 복사본.
    let entries = |h: &Value| -> Vec<(String, String)> {
        h["entries"].as_array().into_iter().flatten().map(|x| (x["url"].as_str().unwrap_or("").to_string(), x["title"].as_str().unwrap_or("").to_string())).filter(|(u, _)| u != "about:blank").collect()
    };
    let lazy_orig = |u: &str| frozen_url::parse(FETCH_BASE, u).filter(|p| p.lazy).and_then(|p| p.orig);
    let (ta, tb, tc) = (tabs[&a3].0.clone(), tabs[&b1].0.clone(), tabs[&cc].0.clone());
    let ha = e2.cdp.page(&e2.session_of(&ta).await, "Page.getNavigationHistory", json!({})).await.map_err(|x| x.to_string())?;
    let ea = entries(&ha);
    let want_a = [(fx.url("plain.html?fl-a0"), "plain".to_string()), (fx.url("icon.html?fl-a1"), "Mail 메일".to_string()), (fx.url("plain.html?fl-a2"), "plain".to_string())];
    ensure(ea.len() == 4 && ea[..3].iter().zip(&want_a).all(|((u, t), (o, wt))| lazy_orig(u).as_deref() == Some(o.as_str()) && t == wt) && ea[3].0 == tabs[&a3].1, format!("tab a history: {ea:?}"))?;
    let hb = e2.cdp.page(&e2.session_of(&tb).await, "Page.getNavigationHistory", json!({})).await.map_err(|x| x.to_string())?;
    let eb = entries(&hb);
    let cur_b = hb["currentIndex"].as_u64().unwrap_or(0) as usize - (hb["entries"].as_array().map_or(0, |v| v.len()) - eb.len());
    ensure(
        eb.len() == 3 && cur_b == 1 && lazy_orig(&eb[0].0).as_deref() == Some(fx.url("icon.html?fl-b0").as_str()) && eb[0].1 == "Mail 메일"
            && eb[1].0 == tabs[&b1].1 && eb[1].1 == "plain"
            && lazy_orig(&eb[2].0).as_deref() == Some(fx.url("icon.html?fl-b2").as_str()) && eb[2].1 == "Mail 메일",
        format!("tab b history: {eb:?} at {cur_b}"),
    )?;
    let hc = e2.cdp.page(&e2.session_of(&tc).await, "Page.getNavigationHistory", json!({})).await.map_err(|x| x.to_string())?;
    ensure(entries(&hc).len() == 1, format!("tab c history: {:?}", entries(&hc)))?;

    // 크롬 UI의 뒤로/앞으로 가기(사용자 활성화 없이 만든 항목은 건너뛴다)로 문서 안에서 만든 항목에 가면 그 항목의 자리표시 화면이 열린다
    ensure(wait_for(30_000, || async { bridge_target(&e2.cdp).await.is_some() }).await, "the extension service worker never started")?;
    let sw_target = bridge_target(&e2.cdp).await.ok_or("no service worker")?;
    let sw = e2.cdp.browser("Target.attachToTarget", json!({ "targetId": sw_target["targetId"], "flatten": true })).await.map_err(|x| x.to_string())?;
    let sws = sw["sessionId"].as_str().unwrap_or("").to_string();
    let go = |tid: String, how: &'static str| {
        let (cdp, sws) = (e2.cdp.clone(), sws.clone());
        async move {
            let js = format!("(async () => {{ const t = (await chrome.debugger.getTargets()).find(x => x.id === '{tid}'); try {{ await chrome.tabs.{how}(t.tabId); return 'ok'; }} catch (e) {{ return 'ERR ' + e.message; }} }})()");
            cdp.page(&sws, "Runtime.evaluate", json!({ "expression": js, "awaitPromise": true, "returnByValue": true })).await.map(|v| v["result"]["value"].as_str().unwrap_or("").to_string()).unwrap_or_else(|x| x.to_string())
        }
    };
    let shows = |tid: String, needle: String| {
        let e2 = &e2;
        async move {
            wait_for(10_000, || {
                let (tid, needle) = (tid.clone(), needle.clone());
                async move {
                    let s = e2.session_of(&tid).await;
                    let expr = format!("!!document.querySelector('a[href*=\"revive?lz=1\"]') && document.body.innerText.includes({})", json!(needle));
                    e2.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await.is_ok_and(|v| v["result"]["value"] == true)
                }
            })
            .await
        }
    };
    for (step, (how, needle)) in [("goBack", "fl-a2"), ("goBack", "fl-a1"), ("goBack", "fl-a0")].into_iter().enumerate() {
        let r = go(ta.clone(), how).await;
        ensure(r == "ok", format!("tab a back step {step}: {r}"))?;
        ensure(shows(ta.clone(), needle.to_string()).await, format!("tab a back step {step}: the placeholder of {needle} did not open ({})", e2.url_of(&ta).await))?;
        // 자리표시 화면은 복사본의 확대 단계 호스트가 아니라 기본 호스트에서 열린다
        ensure(wait_for(5_000, || async { e2.url_of(&ta).await.starts_with(FETCH_BASE) }).await, format!("tab a back step {step}: the placeholder is not on the default host ({})", e2.url_of(&ta).await))?;
    }
    let r = go(tb.clone(), "goForward").await;
    ensure(r == "ok", format!("tab b forward: {r}"))?;
    ensure(shows(tb.clone(), "fl-b2".into()).await, format!("tab b forward: the placeholder of fl-b2 did not open ({})", e2.url_of(&tb).await))?;

    // 세션에는 문서 안에서 만든 항목도 원래 주소·제목으로 적힌다
    e2.ctl.refresh_for_quit(3000).await;
    e2.ctl.begin_quit();
    let saved = e2.saved().ok_or("no saved session")?;
    let st = saved.windows.iter().flat_map(|w| &w.tabs).find(|t| t.history.iter().any(|n| n.url == a3)).ok_or("tab a is not in the saved session")?;
    let got: Vec<(&str, &str)> = st.history.iter().map(|n| (n.url.as_str(), n.title.as_str())).collect();
    let want = vec![(fx.url("plain.html?fl-a0"), "plain"), (fx.url("icon.html?fl-a1"), "Mail 메일"), (fx.url("plain.html?fl-a2"), "plain"), (a3.clone(), "Mail 메일")];
    ensure(got.iter().zip(&want).all(|((u, t), (wu, wt))| u == wu && t == wt) && got.len() == 4, format!("tab a saved history: {got:?}"))?;
    let sb = saved.windows.iter().flat_map(|w| &w.tabs).find(|t| t.history.iter().any(|n| n.url == b1)).ok_or("tab b is not in the saved session")?;
    let got: Vec<(&str, &str)> = sb.history.iter().map(|n| (n.url.as_str(), n.title.as_str())).collect();
    let want = vec![(fx.url("icon.html?fl-b0"), "Mail 메일"), (b1.clone(), "plain"), (fx.url("icon.html?fl-b2"), "Mail 메일")];
    ensure(got.iter().zip(&want).all(|((u, t), (wu, wt))| u == wu && t == wt) && got.len() == 3, format!("tab b saved history: {got:?}"))?;
    let summary: Vec<String> = [&ta, &tb, &tc].iter().map(|t| format!("{}: {}", &t[..6], log_of(t))).collect();
    Ok(format!("one document and one title per restored tab (forward-entry title seen for {flashes:?} ms); back/forward opens the in-place entries\n{}", summary.join("\n")))
}

// ---- 복원이 문서 안에서 만든 기록 항목 ----

/// 확장 다리의 서비스 워커에 붙은 세션.
async fn bridge_session(e: &Env) -> Result<String, String> {
    ensure(wait_for(30_000, || async { bridge_target(&e.cdp).await.is_some() }).await, "the extension service worker never started")?;
    let sw_target = bridge_target(&e.cdp).await.ok_or("no service worker")?;
    let sw = e.cdp.browser("Target.attachToTarget", json!({ "targetId": sw_target["targetId"], "flatten": true })).await.map_err(|x| x.to_string())?;
    Ok(sw["sessionId"].as_str().unwrap_or("").to_string())
}

/// 확장 다리에서 탭 `tid`(CDP 대상 id)를 두고 `body`(크롬 탭 번호 `tabId`를 쓰는 async 함수 본문)를 돌려 돌려준 문자열을 받는다.
async fn on_tab(e: &Env, sws: &str, tid: &str, body: &str) -> String {
    let js = format!(
        "(async () => {{ const t = (await chrome.debugger.getTargets()).find(x => x.id === '{tid}'); if (!t) return 'ERR no tab'; const tabId = t.tabId; try {{ {body} }} catch (e) {{ return 'ERR ' + e.message; }} }})()"
    );
    e.cdp.page(sws, "Runtime.evaluate", json!({ "expression": js, "awaitPromise": true, "returnByValue": true })).await.map(|v| v["result"]["value"].as_str().unwrap_or("").to_string()).unwrap_or_else(|x| x.to_string())
}

/// 탭이 지금 보이는 것: 주소(`href`), 이 문서를 처음 불러온 주소(`doc`), 자리표시 화면이면 그 글(`placeholder`), 문서 제목.
/// (배율은 보지 않는다: 헤드리스의 뒤에 있는 탭은 `devicePixelRatio`가 앞 문서 호스트의 배율로 남는다(실측). 앱에서는 호스트마다 배율을 맞춘다(`app/src/copy_zoom.rs`))
async fn showing(e: &Env, tid: &str) -> Value {
    let expr = "({ href: location.href, doc: (performance.getEntriesByType('navigation')[0] || {}).name || '', placeholder: document.querySelector('a[href*=\"revive?lz=1\"]') ? document.body.innerText : null, title: document.title })";
    for _ in 0..10 {
        let s = e.session_of(tid).await;
        if let Ok(v) = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await {
            if v.pointer("/result/value/href").is_some() {
                return v["result"]["value"].clone();
            }
        }
        sleep(100).await;
    }
    Value::Null
}

/// 화면이 기대한 항목의 제 문서인가: 자리표시 화면(`needle`이 그 원래 주소의 일부)은 기본 호스트에서(복원이 처음부터 불러왔을 때와 같은 주소), 복사본(`copy`)은 그 주소 그대로.
/// 어느 쪽이든 문서를 처음 불러온 주소가 지금 주소와 같은 동결 id다(다른 항목의 문서가 아니다).
fn own_page(v: &Value, want: &Want) -> bool {
    let (href, doc) = (v["href"].as_str().unwrap_or(""), v["doc"].as_str().unwrap_or(""));
    let id = |u: &str| frozen_url::parse(FETCH_BASE, u).map(|p| p.id);
    if id(href).is_none() || id(href) != id(doc) {
        return false;
    }
    match want {
        Want::Placeholder(needle) => {
            href.starts_with(FETCH_BASE) && v["placeholder"].as_str().is_some_and(|t| t.contains(needle))
        }
        Want::Copy(url) => href == url && v["placeholder"].is_null(),
    }
}

#[derive(Debug)]
enum Want {
    Placeholder(&'static str),
    Copy(String),
}

/// 탭이 기대한 항목의 제 문서를 보일 때까지 기다리고, 잠시 뒤에도 그대로인지 본다(늦게 온 새로고침이 다른 항목을 불러오지 않는다).
async fn lands(e: &Env, tid: &str, want: &Want, what: &str) -> Result<(), String> {
    let ok = wait_for(10_000, || async { own_page(&showing(e, tid).await, want) }).await;
    ensure(ok, format!("{what}: expected {want:?}, the tab shows {}", showing(e, tid).await))?;
    sleep(700).await;
    let v = showing(e, tid).await;
    ensure(own_page(&v, want), format!("{what}: reached {want:?} but then shows {v}"))
}

/// 기록 항목의 원래 주소들과 현재 자리(빈 페이지 항목은 뺀다).
async fn origs(e: &Env, tid: &str) -> (Vec<String>, i64) {
    let (urls, cur) = e.history(tid).await;
    let skip = urls.iter().take_while(|u| *u == "about:blank").count();
    let o = urls.iter().skip(skip).map(|u| frozen_url::parse(FETCH_BASE, u).and_then(|p| p.orig).unwrap_or_else(|| u.clone())).collect();
    (o, cur - skip as i64)
}

/// 복원이 복사본 문서 안에서 만든 기록 항목은 어느 길로 가든 제 문서를 보인다:
/// - 뒤로 가서 연 자리표시 화면(POST)은 복사본의 확대 단계 호스트가 아니라 기본 호스트에서 열린다(복사본의 배율로 보이지 않는다).
/// - 그 뒤 앞으로 가서 돌아온 복사본 항목은 복사본을 보인다(주소만 복사본이고 화면은 자리표시 화면이지 않다).
/// - 복제한 탭도 같다(복제한 탭은 항목을 그대로 받지만 컨트롤러가 기록을 쌓은 탭이 아니다).
/// - 뒤로 가기를 빠르게 두 번 누르면 두 칸 뒤로 간다(앞 항목을 불러오느라 뒤 이동이 버려지지 않는다). 다른 항목이 바뀌지 않는다.
/// - 크롬의 뒤로/앞으로 가기 메뉴에는 항목마다 기록된 제목이 보이고, 탭 제목은 복사본의 제목이다.
async fn in_place_entries_each_show_their_own_page(fx: &Arc<Fixtures>) -> Res {
    let level = frozen_url::zoom_level(110).ok_or("no level")?;
    let zbase = frozen_url::zoom_base(FETCH_BASE, Some(110));
    let zhost = zbase.split("//").nth(1).and_then(|r| r.split('/').next()).unwrap_or_default().to_string();
    let seeded = [("127.0.0.1", level), (zhost.as_str(), level)];
    let (prof1, arg1) = zoom_profile(&seeded);
    let e = Env::start(fx, &[&arg1], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    // a: [a0 a1 (a2) a3], b: [b0 b1 b2 b3 (b4)]
    let a = e.open("plain.html?ip-a0").await;
    for p in ["plain.html?ip-a1", "icon.html?ip-a2", "plain.html?ip-a3"] {
        goto(&e, &a, &fx.url(p)).await?;
    }
    let s = e.session_of(&a).await;
    let _ = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "history.back()" })).await;
    ensure(wait_for(10_000, || async { e.url_of(&a).await == fx.url("icon.html?ip-a2") }).await, "history.back did not land")?;
    sleep(400).await;
    let b = e.open("plain.html?ip-b0").await;
    for p in ["plain.html?ip-b1", "plain.html?ip-b2", "plain.html?ip-b3", "icon.html?ip-b4"] {
        goto(&e, &b, &fx.url(p)).await?;
    }
    e.open("plain.html?ip-front").await;
    for id in [&a, &b] {
        let mut out = e.ctl.freeze_now(id).await;
        for _ in 0..2 {
            if matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }) {
                break;
            }
            sleep(1000).await;
            out = e.ctl.freeze_now(id).await;
        }
        ensure(matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }), format!("not frozen: {out:?}"))?;
        let at = e.url_of(id).await;
        ensure(at.starts_with(&zbase), format!("the copy is not on its zoom host: {at}"))?;
    }
    e.ctl.refresh_for_quit(3000).await;
    e.ctl.begin_quit();
    let data = temp_dir("in-place");
    copy_dir(&e.data, &data);
    drop(e);
    let _ = std::fs::remove_dir_all(&prof1);

    // 앞뒤 항목을 양식 전송(POST) 결과로 적는다: 그 자리표시 화면은 열어도 저절로 되살아나지 않아 무엇이 보이는지 볼 수 있다. 제목은 항목마다 다르게
    let path = data.join(session::FILE);
    let mut saved = session::load(&Vault::with_key(&KEY), &path).ok_or("no saved session")?;
    for t in saved.windows.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
        let idx = t.index;
        for (i, n) in t.history.iter_mut().enumerate() {
            if let (true, Some(tag)) = (i != idx, n.url.split_once('?').map(|(_, q)| q.to_string()).filter(|q| q.starts_with("ip-"))) {
                n.post = true;
                n.title = format!("entry {tag}");
            }
        }
    }
    ensure(Vault::with_key(&KEY).write(&path, "session", serde_json::to_string(&saved).unwrap().as_bytes()).unwrap_or(false), "could not rewrite the session")?;

    let (prof2, arg2) = zoom_profile(&seeded);
    let mut args = bridge_args();
    args.push(arg2);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let e2 = Env::start(fx, &refs, Vault::with_key(&KEY), Some(data), |s| s.tick_ms = 600_000).await;
    let result = async {
        e2.ctl.restore_session().await;
        let (a2, b4) = (fx.url("icon.html?ip-a2"), fx.url("icon.html?ip-b4"));
        let found = std::sync::Mutex::new(std::collections::HashMap::new());
        let ok = wait_for(20_000, || async {
            for t in e2.ctl.list_tabs() {
                let u = e2.url_of(&t.id).await;
                if let Some(o) = frozen_url::parse(FETCH_BASE, &u).and_then(|p| p.orig).filter(|o| *o == a2 || *o == b4) {
                    found.lock().unwrap().insert(o, (t.id.clone(), u));
                }
            }
            found.lock().unwrap().len() == 2
        })
        .await;
        let found = found.into_inner().unwrap();
        ensure(ok, format!("the frozen tabs were not restored: {found:?}"))?;
        let ((ta, ca), (tb, cb)) = (found[&a2].clone(), found[&b4].clone());
        ensure(ca.starts_with(&zbase) && cb.starts_with(&zbase), format!("the copies are not on their zoom host: {ca} {cb}"))?;
        ensure(wait_for(20_000, || async { origs(&e2, &ta).await.0.len() == 4 && origs(&e2, &tb).await.0.len() == 5 }).await, "the histories were not rebuilt")?;
        sleep(1500).await;
        let (oa, ia) = origs(&e2, &ta).await;
        let want_a: Vec<String> = ["plain.html?ip-a0", "plain.html?ip-a1", "icon.html?ip-a2", "plain.html?ip-a3"].iter().map(|p| fx.url(p)).collect();
        ensure(oa == want_a && ia == 2, format!("tab a history: {oa:?} at {ia}"))?;
        lands(&e2, &ta, &Want::Copy(ca.clone()), "tab a after the restore").await?;

        // 4. 항목마다 제 제목(뒤로/앞으로 가기 메뉴), 탭 제목은 복사본의 것
        let h = e2.cdp.page(&e2.session_of(&ta).await, "Page.getNavigationHistory", json!({})).await.map_err(|x| x.to_string())?;
        let titles: Vec<String> = h["entries"].as_array().into_iter().flatten().filter(|x| x["url"] != "about:blank").map(|x| x["title"].as_str().unwrap_or("").to_string()).collect();
        let want_t = vec!["entry ip-a0".to_string(), "entry ip-a1".to_string(), "Mail 메일".to_string(), "entry ip-a3".to_string()];
        ensure(titles == want_t, format!("tab a entry titles: {titles:?}"))?;
        let tab_title = e2.cdp.browser("Target.getTargetInfo", json!({ "targetId": ta })).await.map_err(|x| x.to_string())?["targetInfo"]["title"].as_str().unwrap_or("").to_string();
        let doc_title = showing(&e2, &ta).await["title"].as_str().unwrap_or("").to_string();
        ensure(tab_title == "Mail 메일" && doc_title == tab_title, format!("tab a title {tab_title:?}, document title {doc_title:?}"))?;

        let sws = bridge_session(&e2).await?;
        let go = |tid: String, how: &'static str| {
            let (e2, sws) = (&e2, sws.clone());
            async move {
                let r = on_tab(e2, &sws, &tid, &format!("await chrome.tabs.{how}(tabId); return 'ok';")).await;
                ensure(r == "ok", format!("{how}: {r}"))
            }
        };

        // 2. 복제한 탭: 항목을 그대로 받는다. 뒤로 가면 그 항목의 자리표시 화면이 기본 호스트에서 열린다
        let dup = on_tab(&e2, &sws, &ta, "const d = await chrome.tabs.duplicate(tabId); for (let i = 0; i < 50; i++) { const x = (await chrome.debugger.getTargets()).find(y => y.tabId === d.id); if (x) return x.id; await new Promise(r => setTimeout(r, 100)); } return 'ERR no target';").await;
        ensure(!dup.starts_with("ERR") && !dup.is_empty(), format!("duplicate: {dup}"))?;
        lands(&e2, &dup, &Want::Copy(ca.clone()), "the duplicate").await?;
        let (od, id_) = origs(&e2, &dup).await;
        ensure(od == want_a && id_ == 2, format!("the duplicate's history: {od:?} at {id_}"))?;
        go(dup.clone(), "goBack").await?;
        lands(&e2, &dup, &Want::Placeholder("ip-a1"), "the duplicate, back").await?;
        // 확대 단계 호스트에서 기본 호스트로 옮긴 이동은 앱의 요청 검사가 들이도록 (복사본 호스트, 그 주소)로 적혀 있었다(`frozen_url::admit_move`).
        // 헤드리스에는 그 검사가 없어 적힌 것이 남아 있다: 여기서 한 번(이동마다 하나) 쓴다
        let landed = showing(&e2, &dup).await["href"].as_str().unwrap_or("").to_string();
        let zorigin = zbase.split('/').take(3).collect::<Vec<_>>().join("/");
        let mut admitted = 0;
        while frozen_url::admit_move(FETCH_BASE, &zorigin, &landed) {
            admitted += 1;
        }
        ensure(admitted >= 1, format!("the move from {zorigin} to {landed} was not registered for the request guard"))?;
        go(dup.clone(), "goForward").await?;
        lands(&e2, &dup, &Want::Copy(ca.clone()), "the duplicate, forward").await?;

        // 1·5. 뒤로(POST 자리표시 화면: 기본 호스트) → 앞으로(복사본) → … 어느 이동 뒤에도 그 항목의 문서다
        let steps: [(&'static str, Want); 8] = [
            ("goBack", Want::Placeholder("ip-a1")),
            ("goForward", Want::Copy(ca.clone())),
            ("goBack", Want::Placeholder("ip-a1")),
            ("goBack", Want::Placeholder("ip-a0")),
            ("goForward", Want::Placeholder("ip-a1")),
            ("goForward", Want::Copy(ca.clone())),
            ("goForward", Want::Placeholder("ip-a3")),
            ("goBack", Want::Copy(ca.clone())),
        ];
        for (k, (how, want)) in steps.iter().enumerate() {
            go(ta.clone(), how).await?;
            lands(&e2, &ta, want, &format!("tab a step {k} ({how})")).await?;
        }
        let (oa, ia) = origs(&e2, &ta).await;
        ensure(oa == want_a && ia == 2, format!("tab a history after the steps: {oa:?} at {ia}"))?;

        // 3. 뒤로 가기를 빠르게 두 번: 두 칸 뒤의 항목에 서고 그 항목의 문서를 보인다. 처음은 같은 문서 안의 항목들, 다음은 그 문서가 떠난 뒤
        let want_b: Vec<String> = ["plain.html?ip-b0", "plain.html?ip-b1", "plain.html?ip-b2", "plain.html?ip-b3", "icon.html?ip-b4"].iter().map(|p| fx.url(p)).collect();
        lands(&e2, &tb, &Want::Copy(cb.clone()), "tab b after the restore").await?;
        // 두 번째 뒤로 가기는 첫 이동이 커밋되자마자(탭 주소가 바뀌자마자: 그 항목의 문서를 부르기 시작하는 때), 그다음은 60ms 뒤에 누른다
        for (gap, want, at) in [(-1, Want::Placeholder("ip-b2"), 2), (60, Want::Placeholder("ip-b0"), 0)] {
            let wait = if gap < 0 {
                "for (let i = 0; i < 3000 && (await chrome.tabs.get(tabId)).url === u0; i++) await new Promise(r => setTimeout(r, 1));".to_string()
            } else {
                format!("await new Promise(r => setTimeout(r, {gap}));")
            };
            let r = on_tab(&e2, &sws, &tb, &format!("const u0 = (await chrome.tabs.get(tabId)).url; chrome.tabs.goBack(tabId); {wait} await chrome.tabs.goBack(tabId); return 'ok';")).await;
            ensure(r == "ok", format!("double back ({gap} ms): {r}"))?;
            lands(&e2, &tb, &want, &format!("tab b double back ({gap} ms)")).await?;
            let (ob, ib) = origs(&e2, &tb).await;
            ensure(ob == want_b && ib == at, format!("tab b history after a double back ({gap} ms): {ob:?} at {ib}"))?;
        }
        Ok(format!("copy {}… · duplicate {} · titles {:?}", &ca[..ca.len().min(40)], &dup[..6], titles))
    }
    .await;
    drop(e2);
    let _ = std::fs::remove_dir_all(&prof2);
    result
}

/// 복원된 탭 중 원래 주소가 `orig`인 복사본 탭(대상 id, 주소).
async fn find_copy(e: &Env, orig: &str) -> Option<(String, String)> {
    for t in e.ctl.list_tabs() {
        let u = e.url_of(&t.id).await;
        if frozen_url::parse(FETCH_BASE, &u).and_then(|p| p.orig).is_some_and(|o| o == orig) {
            return Some((t.id.clone(), u));
        }
    }
    None
}

/// 탭을 기록의 `delta`칸 옆 항목으로 옮긴다(브라우저의 뒤로/앞으로 가기 단추처럼 브라우저가 시작한다).
async fn step_history(e: &Env, tid: &str, delta: i64) -> Result<(), String> {
    let s = e.session_of(tid).await;
    let h = e.cdp.page(&s, "Page.getNavigationHistory", json!({})).await.map_err(|x| x.to_string())?;
    let at = h["currentIndex"].as_i64().unwrap_or(-1) + delta;
    let id = h.pointer(&format!("/entries/{at}/id")).and_then(Value::as_i64).ok_or(format!("no entry at {at}: {h}"))?;
    e.cdp.page(&s, "Page.navigateToHistoryEntry", json!({ "entryId": id })).await.map(|_| ()).map_err(|x| x.to_string())
}

/// 복원이 문서 안에서 만든 기록 항목을 보는 검사가 기다리다 그만둔 뒤에도 항목이 다른 항목의 문서에 남지 않는다:
/// - 기록을 다 쌓고 "쌓는 중" 표시를 풀기 전에 누른 뒤로 가기(탭 a): 그동안 검사는 아무것도 하지 않으므로, 다 쌓은 뒤 지금 선 항목을 다시 보고 그 항목의 문서를 불러온다.
/// - 다른 항목의 문서에 선 사이 시작된 뒤로/앞으로 가기가 커밋 없이 끝났다(탭 b: 서버가 204로 답해 이동이 일어나지 않는다. 멈춤 단추도 같은 소식이다):
///   검사가 기다리던 이동이 끝났다는 소식(`Page.frameStoppedLoading`)에 그 항목의 문서를 불러온다.
async fn in_place_entries_recover_after_a_back_during_the_rebuild_or_a_traversal_that_never_commits(fx: &Arc<Fixtures>) -> Res {
    let e = Env::start(fx, &[], Vault::with_key(&KEY), None, |s| s.tick_ms = 600_000).await;
    e.ctl.restore_session().await;
    // a: [a0 a1 (a2)], b: [b0 b1 (b2)]
    let a = e.open("plain.html?sr-a0").await;
    for p in ["plain.html?sr-a1", "icon.html?sr-a2"] {
        goto(&e, &a, &fx.url(p)).await?;
    }
    let b = e.open("plain.html?sr-b0").await;
    for p in ["plain.html?sr-b1", "icon.html?sr-b2"] {
        goto(&e, &b, &fx.url(p)).await?;
    }
    e.open("plain.html?sr-front").await;
    for id in [&a, &b] {
        let mut out = e.ctl.freeze_now(id).await;
        for _ in 0..2 {
            if matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }) {
                break;
            }
            sleep(1000).await;
            out = e.ctl.freeze_now(id).await;
        }
        ensure(matches!(out, tabripple_core::FreezeOutcome::Frozen { replaced: true, .. }), format!("not frozen: {out:?}"))?;
    }
    e.ctl.refresh_for_quit(3000).await;
    e.ctl.begin_quit();
    let data = temp_dir("in-place-recover");
    copy_dir(&e.data, &data);
    drop(e);

    // 앞 항목을 양식 전송(POST) 결과로 적는다: 그 자리표시 화면은 열어도 저절로 되살아나지 않아 무엇이 보이는지 볼 수 있다
    let path = data.join(session::FILE);
    let mut saved = session::load(&Vault::with_key(&KEY), &path).ok_or("no saved session")?;
    for t in saved.windows.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
        let idx = t.index;
        for (i, n) in t.history.iter_mut().enumerate() {
            if i != idx && n.url.contains("?sr-") {
                n.post = true;
            }
        }
    }
    ensure(Vault::with_key(&KEY).write(&path, "session", serde_json::to_string(&saved).unwrap().as_bytes()).unwrap_or(false), "could not rewrite the session")?;

    // 뒤로-앞으로 캐시를 끈다: Q로 다시 갈 때 캐시에서 돌아오지 않고 서버에 묻는다(unload 처리기·웹 잠금·no-store를 둔 페이지도 캐시에서 돌아왔다)
    let e2 = Env::start(fx, &["--disable-features=BackForwardCache"], Vault::with_key(&KEY), Some(data), |s| s.tick_ms = 600_000).await;
    // 기록을 다 쌓은 뒤 "쌓는 중" 표시를 4초 더 둔다: 그 사이에 뒤로 가기를 누른다
    e2.ctl.inject_rebuild_hold(4000);
    let result = async {
        let restored = std::sync::atomic::AtomicBool::new(false);
        let restore = async {
            e2.ctl.restore_session().await;
            restored.store(true, std::sync::atomic::Ordering::SeqCst);
        };
        let during = async {
            let a2 = fx.url("icon.html?sr-a2");
            ensure(wait_for(20_000, || async { find_copy(&e2, &a2).await.is_some() }).await, "tab a was not restored")?;
            let (ta, ca) = find_copy(&e2, &a2).await.ok_or("tab a")?;
            ensure(wait_for(20_000, || async { origs(&e2, &ta).await == (vec![fx.url("plain.html?sr-a0"), fx.url("plain.html?sr-a1"), a2.clone()], 2) }).await, format!("tab a history was not built: {:?}", origs(&e2, &ta).await))?;
            step_history(&e2, &ta, -1).await?;
            let a1 = fx.url("plain.html?sr-a1");
            ensure(wait_for(5_000, || async { frozen_url::parse(FETCH_BASE, &e2.url_of(&ta).await).and_then(|p| p.orig) == Some(a1.clone()) }).await, "tab a did not go back")?;
            sleep(600).await;
            // 아직 쌓는 중이다: 그 항목은 복사본의 문서를 보이고 있다(검사가 쌓는 중에는 아무것도 하지 않는다)
            let v = showing(&e2, &ta).await;
            let id = |u: &str| frozen_url::parse(FETCH_BASE, u).map(|p| p.id);
            ensure(!restored.load(std::sync::atomic::Ordering::SeqCst), "the rebuild ended before the back was seen; the hold is too short")?;
            ensure(id(v["doc"].as_str().unwrap_or("")) == id(&ca), format!("during the rebuild the entry already shows {v}"))?;
            Ok::<_, String>((ta, ca))
        };
        let (_, during) = tokio::join!(restore, during);
        let (ta, _) = during?;
        // 다 쌓은 뒤: 그 항목의 문서(기본 호스트의 자리표시 화면)를 보인다
        lands(&e2, &ta, &Want::Placeholder("sr-a1"), "tab a, back during the rebuild").await?;

        // 탭 b: 복사본 문서 → 진짜 페이지 Q(다시 가면 204) → 뒤로(복사본 문서를 다시 불러온다. 문서 안에서 만든 항목은 여전히 그 문서의 항목이다)
        let (tb, cb) = find_copy(&e2, &fx.url("icon.html?sr-b2")).await.ok_or("tab b was not restored")?;
        lands(&e2, &tb, &Want::Copy(cb.clone()), "tab b after the restore").await?;
        // no-store: 뒤로/앞으로 가기는 HTTP 캐시의 응답을 다시 쓰므로, 저장하지 않게 해야 다시 갈 때 서버에 묻는다
        let q = fx.url("once/plain.html?sr-q&nostore");
        goto(&e2, &tb, &q).await?;
        step_history(&e2, &tb, -1).await?;
        lands(&e2, &tb, &Want::Copy(cb.clone()), "tab b, back from the real page").await?;
        // 복사본 문서 안에서 뒤로(b1: 같은 문서 안의 항목이라 화면은 복사본 그대로) 간 직후 Q로 앞으로 간다: Q는 204라 커밋되지 않는다
        let hits0 = support::hits("once/plain.html");
        let s = e2.session_of(&tb).await;
        let js = "new Promise((r) => { const t = setTimeout(() => r('no popstate'), 3000); addEventListener('popstate', () => { clearTimeout(t); history.go(2); r(location.href); }, { once: true }); history.back(); })";
        let r = e2.cdp.page(&s, "Runtime.evaluate", json!({ "expression": js, "awaitPromise": true, "returnByValue": true })).await.map_err(|x| x.to_string())?;
        let at = r["result"]["value"].as_str().unwrap_or("").to_string();
        ensure(frozen_url::parse(FETCH_BASE, &at).and_then(|p| p.orig) == Some(fx.url("plain.html?sr-b1")), format!("back inside the copy: {r}"))?;
        if !wait_for(5_000, || async { support::hits("once/plain.html") > hits0 }).await {
            return Err(format!("the forward to Q never reached the server: history {:?}, showing {}", origs(&e2, &tb).await, showing(&e2, &tb).await));
        }
        lands(&e2, &tb, &Want::Placeholder("sr-b1"), "tab b, after a forward that never committed").await?;
        let (ob, ib) = origs(&e2, &tb).await;
        let want_b = vec![fx.url("plain.html?sr-b0"), fx.url("plain.html?sr-b1"), fx.url("icon.html?sr-b2"), q.clone()];
        ensure(ob == want_b && ib == 1, format!("tab b history: {ob:?} at {ib}"))?;
        Ok("a back during the rebuild and a forward that never committed both end on the entry's own page".to_string())
    }
    .await;
    drop(e2);
    result
}

pub async fn all(fx: &Arc<Fixtures>, filter: &str) -> i32 {
    type Case = (&'static str, for<'a> fn(&'a Arc<Fixtures>) -> std::pin::Pin<Box<dyn Future<Output = Res> + Send + 'a>>);
    macro_rules! case {
        ($f:ident) => {
            (stringify!($f), |fx| Box::pin($f(fx)))
        };
    }
    let cases: Vec<Case> = vec![
        #[cfg(unix)]
        case!(late_key_after_incomplete_wipe_ignores_both_old_sessions),
        case!(late_key_keeps_the_old_data_until_it_is_merged),
        case!(late_key_during_quit_still_saves_the_final_session),
        case!(late_key_during_quit_keeps_the_tabs_that_closed_after_the_quit_began),
        case!(late_key_quit_during_the_merge_keeps_the_quit_start_snapshot),
        case!(late_key_during_quit_does_not_duplicate_an_address_already_in_the_held_session),
        case!(late_key_holds_session_saves_until_the_merge_is_done),
        case!(late_key_moves_memory_copies_to_disk),
        case!(a_failed_copy_move_is_reported_and_retried),
        case!(final_save_keeps_history_and_current_state),
        case!(a_background_tabs_scroll_is_restored_when_it_is_revived),
        case!(quitting_while_reading_a_copy_keeps_the_reading_position),
        case!(a_zoomed_sites_copy_is_restored_on_its_zoom_host),
        case!(a_copy_under_a_110_percent_default_is_restored_at_110_percent),
        case!(restored_frozen_tabs_show_their_final_title_and_icon_at_once),
        case!(in_place_entries_each_show_their_own_page),
        case!(in_place_entries_recover_after_a_back_during_the_rebuild_or_a_traversal_that_never_commits),
        case!(final_save_follows_tabs_moved_between_windows),
        case!(a_tab_that_is_slow_to_attach_is_saved_in_its_window),
        case!(a_page_the_controller_missed_is_adopted_again),
        case!(history_rebuild_keeps_placeholders_ends_on_the_current_entry_and_scrolls),
        case!(history_rebuild_ignores_revive_requests_while_building),
        case!(previous_session_is_never_deleted_implicitly),
        case!(previous_session_restore_does_not_duplicate_open_tabs),
        case!(restore_releases_each_window_after_its_tabs),
        case!(reopen_offers_the_previous_session_until_something_is_closed),
        case!(wipe_all_removes_the_kept_session_and_workspaces_file),
        case!(bridge_wakes_an_idle_worker),
        case!(bridge_fills_the_history_menu_and_restores_a_closed_tab),
        case!(bridge_restores_a_closed_window_without_a_regular_window),
        case!(bridge_moves_restored_tabs_only_into_their_recorded_window),
        case!(bridge_uses_the_apps_functions_even_when_chrome_runs_an_older_worker_script),
        case!(bridge_attaches_once_and_detaches_at_quit),
        case!(bridge_attach_cancelled_midway_is_detached_at_quit),
    ];
    let mut failed = 0;
    println!("| test | result | detail |\n|---|---|---|");
    for (name, f) in cases {
        if !filter.is_empty() && !name.contains(filter) {
            continue;
        }
        let t0 = Instant::now();
        let r = match tokio::time::timeout(Duration::from_secs(150), f(fx)).await {
            Ok(r) => r,
            Err(_) => Err("timeout (150 s)".into()),
        };
        let secs = t0.elapsed().as_secs();
        match r {
            Ok(d) => println!("| {name} | PASS ({secs}s) | {d} |"),
            Err(d) => {
                failed += 1;
                println!("| {name} | FAIL ({secs}s) | {d} |");
            }
        }
    }
    failed
}

/// 코어의 진단 로그(`trace`)를 이 시험이 읽는 파일로 보낸다. 로그에는 결정이 한 줄씩 남는다(확장을 깨웠다 등).
static TRACE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn trace_text() -> String {
    TRACE.get().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()
}

#[tokio::main]
async fn main() {
    let trace = std::env::temp_dir().join(format!("trcore-restore-trace-{}.log", std::process::id()));
    tabripple_core::trace::set_file(&trace);
    let _ = TRACE.set(trace);
    let filter = std::env::args().skip(1).find(|a| !a.starts_with('-')).unwrap_or_default();
    let fx = Arc::new(Fixtures::start(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")));
    let failed = all(&fx, &filter).await;
    std::process::exit(if failed == 0 { 0 } else { 1 });
}
