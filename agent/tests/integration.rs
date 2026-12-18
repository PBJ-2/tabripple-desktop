//! 통합 시험: 헤드리스 Chrome for Testing + 코어 컨트롤러 + 에이전트 서비스. 창을 띄우지 않는다.
//! 실행: `cargo test --test integration [-- <이름 일부>]`.
#[path = "../../core/tests/support.rs"]
mod support;

use serde_json::{Value, json};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, temp_dir};
use base64::Engine;
use tabripple_agent::Agent;
use tabripple_agent::consent::{Answer, PromptId};
use tabripple_agent::settings_page::{Request as SettingsRequest, SettingsSite};
use tabripple_core::cdp::{Cdp, Event};
use tabripple_core::page_server::{FETCH_BASE, FetchServer, PageServer};
use tabripple_core::transport::connect_ws;
use tabripple_core::{Controller, Settings};

type Res = Result<String, String>;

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

struct Env {
    _chrome: Chrome,
    ctl: Controller,
    agent: Arc<Agent>,
    fx: Arc<Fixtures>,
    dir: PathBuf,
    approver: Arc<TestApprover>,
    /// 브라우저로 보낸 CDP 메시지(JSON 글) 전부, 보낸 순서대로.
    sent: Arc<std::sync::Mutex<Vec<String>>>,
}

/// 브라우저로 보내는 메시지를 모아 두고 그대로 넘기는 전송로(어떤 명령을 보냈는지 보는 시험용).
struct RecordingTransport {
    inner: Arc<dyn tabripple_core::transport::Transport>,
    sent: Arc<std::sync::Mutex<Vec<String>>>,
}

impl tabripple_core::transport::Transport for RecordingTransport {
    fn send(&self, msg: String) -> tabripple_core::error::Result<()> {
        if RECORD_SENT.load(std::sync::atomic::Ordering::Relaxed) {
            self.sent.lock().unwrap().push(msg.clone());
        }
        self.inner.send(msg)
    }
}

/// 보낸 메시지를 모을지. 메모리를 재는 긴 측정은 끈다(모은 글이 계속 쌓여 증가세를 꾸며 낸다).
static RECORD_SENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// 앱의 확인 창 대신: 정해 둔 대로 답하고 받은 글을 모은다.
struct TestApprover {
    allow: std::sync::Mutex<bool>,
    delay_ms: std::sync::atomic::AtomicU64,
    asked: std::sync::Mutex<Vec<tabripple_agent::Dialog>>,
    /// 켜면 아무도 대답하지 않는다(자리를 비운 사용자): 확인 창이 시간 초과로 끝난다.
    silent: std::sync::atomic::AtomicBool,
    /// 시간이 지나 거둬들인 확인 창의 수(`Approver::dismiss`).
    dismissed: std::sync::atomic::AtomicUsize,
}

impl TestApprover {
    fn new(allow: bool) -> Arc<TestApprover> {
        Arc::new(TestApprover { allow: std::sync::Mutex::new(allow), delay_ms: 0.into(), asked: Default::default(), silent: false.into(), dismissed: 0.into() })
    }
    fn set(&self, allow: bool) {
        *self.allow.lock().unwrap() = allow;
    }
    fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
    fn last(&self) -> Option<tabripple_agent::Dialog> {
        self.asked.lock().unwrap().last().cloned()
    }
}

impl tabripple_agent::Approver for TestApprover {
    fn ask(&self, _id: PromptId, dialog: tabripple_agent::Dialog, done: Box<dyn FnOnce(Answer) + Send>) {
        self.asked.lock().unwrap().push(dialog);
        if self.silent.load(std::sync::atomic::Ordering::SeqCst) {
            // 대답하지 않는다. 늦게 대답이 와도 버려져야 한다: 시간 초과 뒤에 허용을 보낸다
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(900));
                done(Answer::Yes);
            });
            return;
        }
        let (yes, delay) = (*self.allow.lock().unwrap(), self.delay_ms.load(std::sync::atomic::Ordering::SeqCst));
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay));
            done(if yes { Answer::Yes } else { Answer::No });
        });
    }

    fn dismiss(&self, _id: PromptId) {
        self.dismissed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 예전 기본값(로컬 주소·자바스크립트 실행·사용자 탭 조작이 꺼짐): 사용자가 설정 화면에서 이 허용들을 끈 모습. 제한이 걸렸을 때의 동작을 본다.
/// (지금의 기본값은 셋 다 켬이다. `Env::new`는 기본값으로 시작한다.)
const STRICT: &str = r#"{"allow_local_urls": false, "allow_eval": false, "control_user_tabs": false}"#;

impl Env {
    async fn new(fx: &Arc<Fixtures>) -> Env {
        Env::with(fx, |_| {}, None).await
    }

    /// 세 허용을 끈 설정(`STRICT`)으로 시작한다.
    async fn strict(fx: &Arc<Fixtures>) -> Env {
        Env::with(fx, |_| {}, Some(STRICT)).await
    }

    async fn with(fx: &Arc<Fixtures>, tweak: impl FnOnce(&mut Settings), agent_json: Option<&str>) -> Env {
        Env::build(fx, tweak, agent_json, |site| Arc::new(FetchServer::new(site))).await
    }

    /// 화면 배율 `dsf`(`--force-device-scale-factor`)와 크롬 기본 확대 수준 `zoom_level`(프로필 설정 `partition.default_zoom_level`,
    /// 배율은 1.2의 거듭제곱: 0.5228이면 110%)로 띄운다. 레티나 화면에서 기본 배율을 110%로 둔 사용자의 탭은 `devicePixelRatio`가 2.2다.
    async fn zoomed(fx: &Arc<Fixtures>, dsf: f64, zoom_level: f64) -> Env {
        let prof = temp_dir("zoomprofile");
        std::fs::create_dir_all(prof.join("Default")).unwrap();
        std::fs::write(prof.join("Default/Preferences"), json!({ "partition": { "default_zoom_level": { "x": zoom_level } } }).to_string()).unwrap();
        let flags = [format!("--force-device-scale-factor={dsf}"), format!("--user-data-dir={}", prof.display())];
        let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
        Env::build_with(fx, &flags, |_| {}, None, |site| Arc::new(FetchServer::new(site))).await
    }

    /// `make_server`로 동결 화면(과 그 밖의 가로챌 주소)을 내주는 방식을 고른다.
    async fn build(
        fx: &Arc<Fixtures>,
        tweak: impl FnOnce(&mut Settings),
        agent_json: Option<&str>,
        make_server: impl FnOnce(Arc<tabripple_core::site::FrozenSite>) -> Arc<dyn tabripple_core::page_server::PageServer>,
    ) -> Env {
        Env::build_with(fx, &[], tweak, agent_json, make_server).await
    }

    /// `build`에 크롬 인자(`chrome_flags`)를 더한다.
    async fn build_with(
        fx: &Arc<Fixtures>,
        chrome_flags: &[&str],
        tweak: impl FnOnce(&mut Settings),
        agent_json: Option<&str>,
        make_server: impl FnOnce(Arc<tabripple_core::site::FrozenSite>) -> Arc<dyn tabripple_core::page_server::PageServer>,
    ) -> Env {
        let chrome = Chrome::launch(chrome_flags);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let link = tabripple_core::transport::Link { transport: Arc::new(RecordingTransport { inner: link.transport, sent: sent.clone() }), incoming: link.incoming };
        let data = temp_dir("agent-data");
        let mut s = Settings { data_dir: data.clone(), auto: false, grace_ms: 0, tick_ms: 200, ..Settings::default() };
        tweak(&mut s);
        let ctl = Controller::start(link, s, FETCH_BASE, make_server).await.expect("controller");
        let dir = data.join("agent");
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(j) = agent_json {
            std::fs::write(dir.join("agent.json"), j).unwrap();
        }
        let agent = Agent::new(ctl.clone(), &dir);
        // 확인 창은 기본으로 허용한다(묻는 일 자체를 보는 시험은 따로 답을 바꾼다)
        let approver = TestApprover::new(true);
        agent.set_approver(approver.clone());
        // 시작할 때 열려 있는 about:blank 탭(사용자 탭 역할)이 붙을 때까지
        wait_for(10_000, || async { ctl.list_tabs().iter().any(|t| t.attached) }).await;
        Env { _chrome: chrome, ctl, agent, fx: fx.clone(), dir, approver, sent }
    }

    /// 보낸 명령 중 `method`인 것들의 (세션, 매개변수), 보낸 순서대로.
    fn sent_calls(&self, method: &str) -> Vec<(Option<String>, Value)> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|m| serde_json::from_str::<Value>(m).ok())
            .filter(|v| v["method"] == method)
            .map(|v| (v["sessionId"].as_str().map(String::from), v["params"].clone()))
            .collect()
    }

    fn settings(&self, json: &str) {
        std::fs::write(self.dir.join("agent.json"), json).unwrap();
    }

    async fn browser(&self, method: &str, params: Value) -> Result<Value, String> {
        self.ctl.cdp().browser(method, params).await.map_err(|x| x.to_string())
    }

    async fn context_of(&self, tab: &str) -> Option<String> {
        self.browser("Target.getTargetInfo", json!({ "targetId": tab })).await.ok().and_then(|r| r.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from))
    }

    async fn default_context(&self) -> Option<String> {
        self.browser("Target.getBrowserContexts", json!({})).await.ok().and_then(|r| r["defaultBrowserContextId"].as_str().map(String::from))
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.agent.call(method, params).await.map_err(|e| format!("{}: {}", e.kind.as_str(), e.message))
    }

    /// 실패해야 하는 호출: 오류 종류와 메시지를 돌려준다.
    async fn fail(&self, method: &str, params: Value) -> Result<(String, String), String> {
        match self.agent.call(method, params).await {
            Ok(v) => Err(format!("{method} unexpectedly succeeded: {v}")),
            Err(e) => Ok((e.kind.as_str().to_string(), e.message)),
        }
    }

    async fn open(&self, ws: &str, path: &str) -> Result<String, String> {
        let v = self.call("tabs.open", json!({ "url": self.fx.url(path), "workspace": ws })).await?;
        v["tab"].as_str().map(String::from).ok_or_else(|| "no tab".to_string())
    }

    async fn snapshot(&self, tab: &str) -> Result<String, String> {
        Ok(self.call("page.snapshot", json!({ "tab": tab })).await?["text"].as_str().unwrap_or("").to_string())
    }

    fn view(&self, tab: &str) -> Option<tabripple_core::TabView> {
        self.ctl.list_tabs().into_iter().find(|t| t.id == tab)
    }

    async fn read_text(&self, tab: &str) -> Result<String, String> {
        Ok(self.call("page.read", json!({ "tab": tab })).await?["text"].as_str().unwrap_or("").to_string())
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.ctl.stop();
        let _ = std::fs::remove_dir_all(self.dir.parent().unwrap());
    }
}

/// 스냅샷 글에서 `needle`이 든 줄의 `[ref=eN]`.
fn ref_of(snapshot: &str, needle: &str) -> Result<String, String> {
    let line = snapshot.lines().find(|l| l.contains(needle)).ok_or_else(|| format!("no line with {needle:?} in:\n{snapshot}"))?;
    let i = line.find("[ref=").ok_or_else(|| format!("no ref on {line:?}"))? + 5;
    Ok(line[i..].split(']').next().unwrap_or("").to_string())
}

// ---- 사례 ----

async fn workspace_and_tabs(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    e.settings(r#"{"read_user_tabs": true, "control_user_tabs": false}"#);
    let user_tabs: Vec<String> = e.ctl.list_tabs().into_iter().map(|t| t.id).collect();
    ensure(!user_tabs.is_empty(), "no user tab at start")?;
    let ws = e.call("workspace.create", json!({ "name": "w1" })).await?;
    ensure(ws["created"] == true && ws["window"].as_i64().unwrap_or(0) > 0, format!("{ws}"))?;
    let user_window = e.view(&user_tabs[0]).map(|t| t.window_id).unwrap_or(0);
    ensure(ws["window"].as_i64() != Some(user_window), "workspace shares the user's window")?;
    // 첫 열기는 만들어 둔 빈 탭을 쓰고, 두 번째는 같은 창의 새 탭이다
    let a = e.open("w1", "form.html").await?;
    ensure(a == ws["tab"].as_str().unwrap(), "first open should reuse the blank first tab")?;
    let b = e.open("w1", "page2.html").await?;
    ensure(a != b, "second open reused the first tab")?;
    let (va, vb) = (e.view(&a).unwrap(), e.view(&b).unwrap());
    ensure(va.window_id == vb.window_id && va.window_id == ws["window"].as_i64().unwrap(), format!("windows {} {} vs {}", va.window_id, vb.window_id, ws["window"]))?;
    let list = e.call("tabs.list", json!({})).await?;
    let tabs = list["tabs"].as_array().unwrap();
    let mine = |id: &str| tabs.iter().find(|t| t["id"] == id).cloned().unwrap_or(Value::Null);
    ensure(mine(&a)["workspace"] == "w1" && mine(&a)["agent"] == true && mine(&user_tabs[0])["agent"] == false, format!("{list}"))?;
    ensure(mine(&b)["busy"] == true, "an agent tab that was just used must be busy")?;
    let only = e.call("tabs.list", json!({ "workspace": "w1" })).await?;
    ensure(only["tabs"].as_array().unwrap().len() == 2, format!("workspace filter: {only}"))?;
    // 사용자의 창에 열기: 기본(사용자 프로필 공유)이면 된다
    let u = e.call("tabs.open", json!({ "url": e.fx.url("page2.html"), "user_window": true })).await?;
    let uid = u["tab"].as_str().unwrap();
    let wu = e.view(uid).unwrap().window_id;
    ensure(wu == user_window, format!("user-window tab went to window {wu}, user's is {user_window}"))?;
    ensure(u["workspace"].is_null(), "user-window tab has a workspace")?;
    // 격리를 켜면 사용자 창에 열기는 거부되고, 사용자 프로필에서 연 에이전트 탭은 더 쓰지 못한다(닫기는 된다)
    e.settings(r#"{"read_user_tabs": true, "isolate_workspaces": true}"#);
    let refused = e.fail("tabs.open", json!({ "url": e.fx.url("page2.html"), "user_window": true })).await?;
    ensure(refused.0 == "denied" && refused.1.contains("isolate_workspaces"), format!("{refused:?}"))?;
    let stale = e.fail("page.read", json!({ "tab": uid })).await?;
    ensure(stale.0 == "denied" && stale.1.contains("isolate_workspaces"), format!("{stale:?}"))?;
    e.settings(r#"{"read_user_tabs": true, "control_user_tabs": false}"#);
    // 닫기: 사용자가 조작을 껐으면 에이전트가 연 탭만, 사용자 탭은 거부
    let denied = e.fail("tabs.close", json!({ "tab": user_tabs[0] })).await?;
    ensure(denied.0 == "denied", format!("{denied:?}"))?;
    e.call("tabs.close", json!({ "tab": uid })).await?;
    let closed = e.call("workspace.close", json!({ "name": "w1" })).await?;
    ensure(closed["closed_tabs"] == 2, format!("{closed}"))?;
    ensure(e.view(&user_tabs[0]).is_some(), "the user's tab was closed")?;
    ensure(e.call("workspace.list", json!({})).await?["workspaces"].as_array().unwrap().is_empty(), "workspace remains listed")?;
    Ok("separate window, same window for new tabs, user window open, close rules".into())
}

async fn snapshot_form(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "form.html").await?;
    let s1 = e.snapshot(&t).await?;
    for want in ["heading \"Sign-up form\" [level=1]", "link \"Next page\"", "[href=http://127.0.0.1:", "textbox \"Your name\"", "combobox \"Country\"", "value=\"Korea\"", "checkbox \"I agree\"", "button \"Submit form\"", "button \"Say hello\""] {
        ensure(s1.contains(want), format!("snapshot lacks {want:?}:\n{s1}"))?;
    }
    ensure(!s1.contains("Hidden button"), "hidden element is in the snapshot")?;
    ensure(s1.len() < 2500, format!("snapshot is {} chars for a tiny page", s1.len()))?;
    // 자기 라벨 안에 든 입력칸(`<label>Nickname: <input></label>`)도 보이고, 조작 전용 스냅샷에도 남으며, 그 번호로 입력할 수 있다
    let interactive_text = e.call("page.snapshot", json!({ "tab": t, "interactive": true })).await?["text"].as_str().unwrap_or("").to_string();
    for want in ["textbox \"Nickname:\"", "textbox \"Delivery notes:\""] {
        ensure(s1.contains(want) && interactive_text.contains(want), format!("a control wrapped in its label is missing ({want:?}):\n{s1}\n---\n{interactive_text}"))?;
    }
    let nick = ref_of(&s1, "textbox \"Nickname:\"")?;
    let typed = e.call("page.type", json!({ "tab": t, "ref": nick, "text": "Ada" })).await?;
    ensure(typed["value"] == "Ada", format!("typing into the wrapped field: {typed}"))?;
    let s1 = e.snapshot(&t).await?;
    let s2 = e.snapshot(&t).await?;
    ensure(s1 == s2, format!("a second snapshot differs:\n{s1}\n---\n{s2}"))?;
    let small = e.call("page.snapshot", json!({ "tab": t, "max_chars": 300 })).await?;
    ensure(small["truncated"] == true && small["text"].as_str().unwrap().contains("[truncated:"), format!("{small}"))?;
    let interactive = e.call("page.snapshot", json!({ "tab": t, "interactive": true })).await?;
    ensure(interactive["text"].as_str().unwrap().len() < s1.len(), "interactive snapshot is not smaller")?;
    Ok(format!("{} chars, stable and bounded", s1.len()))
}

async fn type_click_submit(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "form.html").await?;
    let s = e.snapshot(&t).await?;
    let name = ref_of(&s, "textbox \"Your name\"")?;
    let email = ref_of(&s, "textbox \"Email\"")?;
    let country = ref_of(&s, "combobox \"Country\"")?;
    let terms = ref_of(&s, "checkbox \"I agree\"")?;
    let submit = ref_of(&s, "button \"Submit form\"")?;
    let typed = e.call("page.type", json!({ "tab": t, "ref": name, "text": "Ada Lovelace" })).await?;
    ensure(typed["value"] == "Ada Lovelace" && typed["via"] == "keyboard", format!("{typed}"))?;
    // 다시 입력하면 바꿔 쓴다. append면 이어 쓴다
    e.call("page.type", json!({ "tab": t, "ref": name, "text": "Ada" })).await?;
    let appended = e.call("page.type", json!({ "tab": t, "ref": name, "text": " King", "append": true })).await?;
    ensure(appended["value"] == "Ada King", format!("{appended}"))?;
    e.call("page.type", json!({ "tab": t, "ref": name, "text": "Ada Lovelace" })).await?;
    e.call("page.type", json!({ "tab": t, "ref": email, "text": "ada@example.com" })).await?;
    let sel = e.call("page.select", json!({ "tab": t, "ref": country, "value": "Japan" })).await?;
    ensure(sel["selected"]["value"] == "jp", format!("{sel}"))?;
    let by_value = e.call("page.select", json!({ "tab": t, "ref": country, "value": "us", "by": "value" })).await?;
    ensure(by_value["selected"]["label"] == "United States", format!("{by_value}"))?;
    e.call("page.select", json!({ "tab": t, "ref": country, "value": "Japan" })).await?;
    let bad = e.fail("page.select", json!({ "tab": t, "ref": country, "value": "Atlantis" })).await?;
    ensure(bad.1.contains("no option matching"), format!("{bad:?}"))?;
    e.call("page.click", json!({ "tab": t, "ref": terms })).await?;
    let after = e.snapshot(&t).await?;
    ensure(after.contains("checkbox \"I agree\"") && after.lines().any(|l| l.contains("I agree") && l.contains("[checked]")), format!("checkbox not checked:\n{after}"))?;
    ensure(after.contains("value=\"Ada Lovelace\"") && after.contains("value=\"Japan\""), format!("values missing:\n{after}"))?;
    let clicked = e.call("page.click", json!({ "tab": t, "ref": submit })).await?;
    ensure(clicked["navigated"] == true && clicked["url"].as_str().unwrap().contains("result.html?"), format!("{clicked}"))?;
    let text = e.read_text(&t).await?;
    ensure(text.contains("Got: name=Ada Lovelace&email=ada@example.com&country=jp&terms=on"), format!("result page said {text:?}"))?;
    // 클릭 결과가 화면에서만 끝나지 않았는지: 이동 전 페이지의 버튼으로 돌아가 상태가 이어지는지는 back으로
    let back = e.call("page.back", json!({ "tab": t })).await?;
    ensure(back["url"].as_str().unwrap().ends_with("form.html"), format!("{back}"))?;
    Ok(format!("form filled and submitted; result read: {text:?}"))
}

/// 작업공간의 지금 마지막 동작.
fn activity_of(e: &Env, ws: &str) -> Option<tabripple_agent::Activity> {
    e.agent.ui_snapshot().workspaces.into_iter().find(|w| w.name == ws).and_then(|w| w.activity)
}

/// 요소 한가운데(페이지에서 직접 잰 값, CSS px).
async fn center_of(e: &Env, tab: &str, sel: &str) -> Result<(f64, f64), String> {
    let v = e.call("page.eval", json!({ "tab": tab, "expression": format!("(()=>{{const r=document.querySelector({sel:?}).getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]}})()") })).await?;
    Ok((v["value"][0].as_f64().unwrap_or(-1.0), v["value"][1].as_f64().unwrap_or(-1.0)))
}

/// 보이는 페이지 동작마다 작업공간의 `Activity`가 바뀐다: 번호가 오르고, 말풍선 글은 준 `label` 아니면 기본 글, 좌표는 요소 한가운데(스크롤은 뷰포트 한가운데).
/// 미리보기 화면에는 그린 페이지의 크기(`FrameMeta`)가 실린다. 사용자가 조종권을 가져가면 진짜 페이지의 기다리기도 곧바로 끝난다.
async fn activity_frames_and_take_over_on_a_real_page(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("act", "form.html").await?;
    let opened = activity_of(&e, "act").ok_or("no activity after open")?;
    ensure(opened.kind == tabripple_agent::ActivityKind::Navigate && opened.point.is_none() && opened.label == "페이지를 여는 중", format!("{opened:?}"))?;
    let s = e.snapshot(&t).await?;
    let read = activity_of(&e, "act").ok_or("no activity")?;
    ensure(read.kind == tabripple_agent::ActivityKind::Read && read.seq > opened.seq, format!("{read:?}"))?;
    let hello = ref_of(&s, "button \"Say hello\"")?;
    let name = ref_of(&s, "textbox \"Your name\"")?;
    e.call("page.click", json!({ "tab": t, "ref": hello })).await?;
    let click = activity_of(&e, "act").ok_or("no activity")?;
    let (hx, hy) = center_of(&e, &t, "#hello").await?;
    let (px, py) = click.point.ok_or("a click has a point")?;
    ensure(click.kind == tabripple_agent::ActivityKind::Press && click.label == "누르는 중" && click.tab == t && click.seq > read.seq, format!("{click:?}"))?;
    ensure((px - hx).abs() < 2.0 && (py - hy).abs() < 2.0, format!("click point ({px},{py}) vs element center ({hx},{hy})"))?;
    e.call("page.type", json!({ "tab": t, "ref": name, "text": "Ada", "label": "이름을 입력하는 중" })).await?;
    let typed = activity_of(&e, "act").ok_or("no activity")?;
    let (nx, ny) = center_of(&e, &t, "#n").await?;
    let (tx, ty) = typed.point.ok_or("typing has a point")?;
    ensure(typed.kind == tabripple_agent::ActivityKind::Type && typed.label == "이름을 입력하는 중" && typed.seq > click.seq, format!("{typed:?}"))?;
    ensure((tx - nx).abs() < 2.0 && (ty - ny).abs() < 2.0, format!("type point ({tx},{ty}) vs field center ({nx},{ny})"))?;
    // 미리보기 화면의 크기
    let (h, mut rx) = e.agent.start_preview("act", 400, 300).ok_or("no preview")?;
    let mut meta = None;
    let end = Instant::now() + Duration::from_secs(6);
    while meta.is_none() && Instant::now() < end {
        e.call("page.eval", json!({ "tab": t, "expression": "document.body.style.background = 'hsl(' + (Date.now() % 360) + ',60%,60%)'; 1" })).await?;
        if let Ok(Some(f)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            if !f.jpeg.is_empty() {
                meta = f.meta;
            }
        }
    }
    drop(h);
    let meta = meta.ok_or("no frame with metadata")?;
    ensure(meta.css_w > 100.0 && meta.css_h > 100.0 && meta.page_scale > 0.0, format!("{meta:?}"))?;
    // 진짜 페이지의 기다리기도 사용자가 가져가면 곧바로 끝나고, 그 뒤 명령은 곧바로 거절된다
    let ws_id = e.agent.ui_snapshot().workspaces.iter().find(|w| w.name == "act").map(|w| w.id.clone()).ok_or("no workspace")?;
    let agent = e.agent.clone();
    let tab = t.clone();
    let waiting = tokio::spawn(async move { agent.call("page.wait", json!({ "tab": tab, "for": "text", "value": "never shown", "timeout_ms": 30_000 })).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t0 = Instant::now();
    e.agent.user_take_over(&ws_id).map_err(|x| x)?;
    let r = tokio::time::timeout(Duration::from_secs(3), waiting).await.map_err(|_| "the wait was not cancelled")?.map_err(|x| x.to_string())?;
    let took = t0.elapsed().as_millis();
    ensure(r.as_ref().is_err_and(|x| x.kind == tabripple_agent::Kind::UserInControl), format!("{:?}", r.map(|_| ())))?;
    let (kind, _) = e.fail("page.click", json!({ "tab": t, "ref": hello })).await?;
    ensure(kind == "user_in_control", kind)?;
    e.agent.user_return_control(&ws_id)?;
    let back = e.call("page.click", json!({ "tab": t, "ref": hello })).await?;
    ensure(back["notice"].to_string().contains("returned control"), format!("{back}"))?;
    Ok(format!("open/read/click/type activities with points; frame {:.0}x{:.0}; take-over cancelled a wait in {took} ms", meta.css_w, meta.css_h))
}

async fn keys_and_enter(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "keyform.html").await?;
    let s = e.snapshot(&t).await?;
    let q = ref_of(&s, "textbox \"Query\"")?;
    let pw = ref_of(&s, "Password")?;
    let secret = e.call("page.type", json!({ "tab": t, "ref": pw, "text": "hunter22" })).await?;
    ensure(secret["value"].as_str().unwrap().contains("hidden") && !secret.to_string().contains("hunter22"), format!("password leaked: {secret}"))?;
    e.call("page.type", json!({ "tab": t, "ref": q, "text": "rust agents" })).await?;
    // Enter 키로 보낸다(폼이 이동한다)
    let pressed = e.call("page.press", json!({ "tab": t, "key": "Enter", "ref": q })).await?;
    ensure(pressed["navigated"] == true && pressed["url"].as_str().unwrap().contains("q=rust+agents"), format!("{pressed}"))?;
    ensure(e.fail("page.press", json!({ "tab": t, "key": "Hyper+x" })).await?.0 == "invalid", "bad key accepted")?;
    // type의 submit 옵션
    e.call("page.back", json!({ "tab": t })).await?;
    let s = e.snapshot(&t).await?;
    let q = ref_of(&s, "textbox \"Query\"")?;
    let sent = e.call("page.type", json!({ "tab": t, "ref": q, "text": "again", "submit": true })).await?;
    ensure(sent["navigated"] == true && sent["url"].as_str().unwrap().contains("q=again"), format!("{sent}"))?;
    Ok("press Enter and type+submit navigate; password value hidden".into())
}

async fn links_back_goto_and_policy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "form.html").await?;
    let s = e.snapshot(&t).await?;
    let link = ref_of(&s, "link \"Next page\"")?;
    let c = e.call("page.click", json!({ "tab": t, "ref": link })).await?;
    ensure(c["navigated"] == true && c["url"].as_str().unwrap().ends_with("page2.html") && c["title"] == "Page two", format!("{c}"))?;
    let g = e.call("page.goto", json!({ "tab": t, "url": e.fx.url("long.html") })).await?;
    ensure(g["loaded"] == true && g["title"] == "Long page", format!("{g}"))?;
    e.call("page.back", json!({ "tab": t })).await?;
    // 정책: 사용자가 허용을 끄면 file://, chrome://, javascript: 은 막는다(열기·이동 모두)
    for url in ["file:///etc/hosts", "chrome://version", "javascript:alert(1)", "data:text/html,hi", "devtools://devtools/x", "tabripple://archive/"] {
        let a = e.fail("tabs.open", json!({ "url": url })).await?;
        let b = e.fail("page.goto", json!({ "tab": t, "url": url })).await?;
        ensure(a.0 == "denied" && b.0 == "denied", format!("{url}: {a:?} {b:?}"))?;
    }
    ensure(e.fail("page.goto", json!({ "tab": t, "url": "example.com" })).await?.0 == "denied", "schemeless url accepted")?;
    // 설정으로 로컬 주소를 허용하면 열린다
    let f = e.dir.join("local.html");
    std::fs::write(&f, "<title>Local file</title><p>from disk</p>").unwrap();
    std::fs::write(e.dir.join("agent.json"), r#"{"allow_local_urls": true}"#).unwrap();
    let opened = e.call("tabs.open", json!({ "url": format!("file://{}", f.display()) })).await?;
    ensure(opened["title"] == "Local file", format!("{opened}"))?;
    // 스냅샷 머리줄과 응답의 제목은 문서의 지금 제목이다(크로미움이 늦게 알리는 탭 제목, 파일 이름이 아니다)
    let lt = opened["tab"].as_str().unwrap_or("");
    for _ in 0..3 {
        let g = e.call("page.goto", json!({ "tab": lt, "url": format!("file://{}?again", f.display()) })).await?;
        let snap = e.call("page.snapshot", json!({ "tab": lt })).await?;
        ensure(
            snap["title"] == "Local file" && snap["text"].as_str().unwrap_or("").starts_with("page \"Local file\""),
            format!("snapshot right after goto ({}) names the page {:?}: {:?}", g["title"], snap["title"], snap["text"].as_str().unwrap_or("").lines().next()),
        )?;
    }
    // 허용을 다시 끄면 막힌다(요청마다 설정을 읽는다)
    std::fs::write(e.dir.join("agent.json"), STRICT).unwrap();
    ensure(e.fail("page.goto", json!({ "tab": t, "url": format!("file://{}", f.display()) })).await?.0 == "denied", "setting change not honored")?;
    // 설정 파일을 지우면 지금의 기본값(로컬 주소 허용)이다. 그래도 설정 화면은 어떤 설정으로도 닫혀 있다
    std::fs::remove_file(e.dir.join("agent.json")).unwrap();
    let by_default = e.call("page.goto", json!({ "tab": t, "url": format!("file://{}", f.display()) })).await?;
    ensure(by_default["title"] == "Local file", format!("{by_default}"))?;
    ensure(e.fail("page.goto", json!({ "tab": t, "url": "tabripple://settings/" })).await?.0 == "denied", "the settings page opened for an agent")?;
    // 외부 프로그램 주소(`tel:`)는 정책이 막지 않는다: 크로미움의 외부 프로토콜 처리에 맡기므로 이 탭은 그대로다
    let before = target_url(&e, &t).await;
    let ext = e.call("page.goto", json!({ "tab": t, "url": "tel:+821012345678" })).await;
    ensure(ext.is_ok() && target_url(&e, &t).await == before, format!("tel: goto: {ext:?}, tab at {}", target_url(&e, &t).await))?;
    Ok("click-navigation, goto, back; file/chrome/javascript/data/devtools refused when the user turned the permissions off, open by default; settings page always closed; tel: handed to the browser".into())
}

async fn iframes(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "frames.html").await?;
    // 다른 프로세스 iframe은 붙는 데 시간이 걸린다
    let ok = wait_for(8000, || async { e.ctl.child_frames(&t).len() == 1 }).await;
    ensure(ok, format!("cross-site iframe never attached: {:?}", e.ctl.child_frames(&t)))?;
    let s = e.snapshot(&t).await?;
    ensure(s.matches("textbox \"Frame input\"").count() == 2 && s.matches("button \"Frame button\"").count() == 2, format!("both frames' content expected:\n{s}"))?;
    ensure(s.contains("iframe \"Same frame\"") && s.contains("iframe \"Cross frame\""), format!("iframe lines:\n{s}"))?;
    ensure(!s.contains("content not available"), format!("an iframe came back empty:\n{s}"))?;
    let inputs: Vec<&str> = s.lines().filter(|l| l.contains("textbox \"Frame input\"")).collect();
    let (r_same, r_cross) = (ref_of(inputs[0], "textbox")?, ref_of(inputs[1], "textbox")?);
    ensure(r_same != r_cross, "iframe elements share a ref")?;
    let buttons: Vec<&str> = s.lines().filter(|l| l.contains("button \"Frame button\"")).collect();
    let (b_same, b_cross) = (ref_of(buttons[0], "button")?, ref_of(buttons[1], "button")?);
    // 같은 프로세스 iframe
    let t1 = e.call("page.type", json!({ "tab": t, "ref": r_same, "text": "same-frame" })).await?;
    ensure(t1["value"] == "same-frame", format!("{t1}"))?;
    e.call("page.click", json!({ "tab": t, "ref": b_same })).await?;
    e.call("page.wait", json!({ "tab": t, "for": "text", "value": "frame clicked: same-frame", "timeout_ms": 4000 })).await?;
    // 다른 프로세스 iframe
    let t2 = e.call("page.type", json!({ "tab": t, "ref": r_cross, "text": "cross-frame" })).await?;
    ensure(t2["value"] == "cross-frame", format!("{t2}"))?;
    e.call("page.click", json!({ "tab": t, "ref": b_cross })).await?;
    e.call("page.wait", json!({ "tab": t, "for": "text", "value": "frame clicked: cross-frame", "timeout_ms": 4000 })).await?;
    let s2 = e.snapshot(&t).await?;
    ensure(s2.contains("text: frame clicked: same-frame") && s2.contains("text: frame clicked: cross-frame"), format!("results missing:\n{s2}"))?;
    ensure(ref_of(inputs[0], "textbox")? == ref_of(&s2.lines().filter(|l| l.contains("textbox \"Frame input\"")).next().unwrap(), "textbox")?, "iframe ref changed between snapshots")?;
    Ok("same-process and cross-site iframes: snapshot, type, click all work".into())
}

async fn stale_refs(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "form.html").await?;
    let s = e.snapshot(&t).await?;
    let hello = ref_of(&s, "button \"Say hello\"")?;
    let go = ref_of(&s, "button \"Submit form\"")?;
    // 이동하면 옛 번호는 낡은 것이다
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("page2.html") })).await?;
    let stale = e.fail("page.click", json!({ "tab": t, "ref": hello })).await?;
    ensure(stale.0 == "stale" && stale.1.contains("snapshot"), format!("{stale:?}"))?;
    // 같은 주소로 돌아와도(새 문서) 옛 번호는 쓸 수 없고, 새 스냅샷의 번호만 쓴다
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("form.html") })).await?;
    ensure(e.fail("page.click", json!({ "tab": t, "ref": hello })).await?.0 == "stale", "ref survived a reload of the same url")?;
    let s2 = e.snapshot(&t).await?;
    let hello2 = ref_of(&s2, "button \"Say hello\"")?;
    ensure(hello2 != hello && hello2 != go, format!("fresh ref {hello2} should be a new number (old {hello})"))?;
    e.call("page.click", json!({ "tab": t, "ref": hello2 })).await?;
    ensure(e.snapshot(&t).await?.contains("Hello clicked"), "click had no visible effect")?;
    // 노드가 사라지면 낡음
    e.call("page.click", json!({ "tab": t, "ref": ref_of(&e.snapshot(&t).await?, "button \"Say hello\"")? })).await?;
    ensure(e.fail("page.click", json!({ "tab": t, "ref": "e999" })).await?.0 == "stale", "unknown ref should say stale")?;
    ensure(e.fail("page.click", json!({ "tab": t, "ref": "zzz" })).await?.0 == "invalid", "malformed ref should say invalid")?;
    ensure(e.fail("page.click", json!({ "tab": t })).await?.0 == "invalid", "missing ref accepted")?;
    // CSS 선택자
    let via = e.call("page.click", json!({ "tab": t, "selector": "#hello" })).await?;
    ensure(via["clicked"].as_str().is_some(), format!("{via}"))?;
    ensure(e.fail("page.click", json!({ "tab": t, "selector": "#nope" })).await?.0 == "not_found", "missing selector")?;
    ensure(e.fail("page.click", json!({ "tab": t, "selector": "###" })).await?.0 == "invalid", "bad selector")?;
    Ok("refs go stale on navigation, never get reused; selectors work".into())
}

async fn waits(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "form.html").await?;
    let s = e.snapshot(&t).await?;
    e.call("page.click", json!({ "tab": t, "ref": ref_of(&s, "button \"Load later\"")? })).await?;
    let w = e.call("page.wait", json!({ "tab": t, "for": "text", "value": "Loaded later" })).await?;
    ensure(w["matched"] == true && w["waited_ms"].as_u64().unwrap_or(9999) < 3000, format!("{w}"))?;
    e.call("page.wait", json!({ "tab": t, "for": "selector", "value": "#late" })).await?;
    let hidden = e.fail("page.wait", json!({ "tab": t, "for": "selector", "value": "#hidden", "timeout_ms": 400 })).await?;
    ensure(hidden.0 == "timeout", format!("{hidden:?}"))?;
    e.call("page.wait", json!({ "tab": t, "for": "selector", "value": "#hidden", "state": "attached", "timeout_ms": 1000 })).await?;
    let miss = e.fail("page.wait", json!({ "tab": t, "for": "text", "value": "never appears", "timeout_ms": 500 })).await?;
    ensure(miss.0 == "timeout" && miss.1.contains("form.html"), format!("{miss:?}"))?;
    e.call("page.wait", json!({ "tab": t, "for": "url", "value": "form.html" })).await?;
    e.call("page.wait", json!({ "tab": t, "for": "load" })).await?;
    ensure(e.fail("page.wait", json!({ "tab": t, "for": "text" })).await?.0 == "invalid", "wait text without value")?;
    ensure(e.fail("page.wait", json!({ "tab": t, "for": "moon" })).await?.0 == "invalid", "bad wait kind")?;
    // 이동을 기다린다: 클릭하면서 동시에
    let agent = e.agent.clone();
    let tab = t.clone();
    let waiter = tokio::spawn(async move { agent.call("page.wait", json!({ "tab": tab, "for": "navigation", "timeout_ms": 8000 })).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // 대기 중에 이동이 일어난다(대기는 탭 잠금을 쥐고 있으므로 컨트롤러로 직접 이동시킨다)
    let nav = e.ctl.cdp().page(&e.ctl.session_of(&t).unwrap(), "Page.navigate", json!({ "url": e.fx.url("page2.html") })).await;
    ensure(nav.is_ok(), "navigate failed")?;
    let done = waiter.await.map_err(|x| x.to_string())?.map_err(|x| x.message)?;
    ensure(done["url"].as_str().unwrap().ends_with("page2.html"), format!("{done}"))?;
    Ok("text/selector/url/load/navigation waits and timeouts".into())
}

async fn scroll_and_cover(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "long.html").await?;
    let top = e.call("page.scroll", json!({ "tab": t, "direction": "top" })).await?;
    ensure(top["at_top"] == true && top["max_scroll_y"].as_i64().unwrap_or(0) > 2000, format!("{top}"))?;
    let down = e.call("page.scroll", json!({ "tab": t, "direction": "down" })).await?;
    ensure(down["scroll_y"].as_i64().unwrap_or(0) > 300, format!("wheel scroll did nothing: {down}"))?;
    let up = e.call("page.scroll", json!({ "tab": t, "direction": "up", "amount": 100 })).await?;
    ensure(up["scroll_y"].as_i64().unwrap() < down["scroll_y"].as_i64().unwrap(), format!("{up}"))?;
    e.call("page.scroll", json!({ "tab": t, "direction": "top" })).await?;
    // 화면 밖의 버튼도 알아서 스크롤해 누른다
    let s = e.snapshot(&t).await?;
    let b = ref_of(&s, "button \"Bottom button\"")?;
    let clicked = e.call("page.click", json!({ "tab": t, "ref": b })).await?;
    ensure(clicked["title"] == "bottom clicked", format!("off-screen click did not land: {clicked}; scroll {:?}", e.call("page.scroll", json!({ "tab": t, "direction": "down", "amount": 0 })).await))?;
    let bottom = e.call("page.scroll", json!({ "tab": t, "direction": "bottom" })).await?;
    ensure(bottom["at_bottom"] == true, format!("{bottom}"))?;
    // 덮인 버튼: 오류로 알려 주고 force면 누른다
    let c = e.open("w", "covered.html").await?;
    let s = e.snapshot(&c).await?;
    let under = ref_of(&s, "button \"Under overlay\"")?;
    let covered = e.fail("page.click", json!({ "tab": c, "ref": under })).await?;
    ensure(covered.0 == "failed" && covered.1.contains("covered by") && covered.1.contains("div#ov"), format!("{covered:?}"))?;
    ensure(title_of(&e, &c).await == "Covered", "a refused click still changed the page")?;
    e.call("page.click", json!({ "tab": c, "ref": under, "force": true })).await?;
    // 강제로 눌러도 실제로는 가린 요소가 받는다: 제목은 그대로여야 한다(거짓 성공을 만들지 않는다)
    ensure(title_of(&e, &c).await == "Covered", "the overlay should have swallowed the forced click")?;
    Ok("wheel scroll, auto scroll for off-screen click, covered element refused".into())
}

/// 응답 머리를 늦게 보내는 서버로 `goto`해도 `timeout_ms` 안에 돌아온다(아직 끝나지 않았다고 알리고, 이동은 브라우저에서 이어진다).
/// 예전에는 `Page.navigate`가 서버의 응답을 기다리는 동안 기한을 보지 않아, timeout_ms=1000으로 8초 걸리는 페이지에 8초를 묶여 있다가 loaded=true로 답했다.
async fn goto_returns_at_its_timeout_on_a_slow_server(fx: &Arc<Fixtures>) -> Res {
    use std::io::{BufRead, BufReader, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|x| x.to_string())?;
    let port = l.local_addr().map_err(|x| x.to_string())?.port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap_or(0);
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                line.clear();
                while r.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                    line.clear();
                }
                let (ctype, body) = match path.as_str() {
                    // 바로 오지만 그 안의 그림이 느려 load 이벤트가 늦다. 누르면 이동하지 않고 제목만 바꾸는 단추가 있다
                    "/page" => ("text/html", "<!doctype html><title>Fast page</title><p>readable now</p><button onclick=\"document.title='pressed'\">Press</button>\
<a id=save href=\"#\" onclick=\"event.preventDefault();setTimeout(()=>history.pushState(null,'','/page?saved'),300)\">Save</a><a id=nc href=\"/nocontent\">No content</a><img src=\"/slow.png\">\
<button id=spa onclick=\"setTimeout(()=>history.pushState(null,'','/page?spa'),300)\">Save draft</button>"),
                    // 이동을 시작하지만 들어오지 않는다(204)
                    "/nocontent" => {
                        let _ = write!(s, "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                        return;
                    }
                    // 읽는 중에 곧바로 다음 문서로 넘기는 문서(그 사이 문서를 다 됐다고 알리지 않는다), 넘겨 간 문서는 느리게 온다
                    "/hop" => ("text/html", "<!doctype html><title>Hop</title><script>location.replace('/dest')</script><p>intermediate</p>"),
                    "/dest" => {
                        std::thread::sleep(Duration::from_millis(1500));
                        ("text/html", "<!doctype html><title>Destination</title><p>arrived</p>")
                    }
                    // 곧바로 넘기고 넘겨 간 문서가 바로 온다: 처음 볼 때 이미 넘겨 간 문서일 수 있다
                    "/hopfast" => ("text/html", "<!doctype html><title>Hop</title><script>location.replace('/fastdest')</script>"),
                    "/fastdest" => ("text/html", "<!doctype html><title>Fast destination</title><p>here</p>"),
                    // 문서는 바로 오지만 폼은 늦게 오는 지연 스크립트가 그린다
                    "/defer" => ("text/html", "<!doctype html><title>Deferred</title><script defer src=\"/late.js\"></script><p>shell</p>"),
                    "/late.js" => {
                        std::thread::sleep(Duration::from_millis(1200));
                        ("application/javascript", "document.body.insertAdjacentHTML('beforeend','<form id=f><input name=q></form>')")
                    }
                    _ => {
                        std::thread::sleep(Duration::from_millis(3000));
                        ("text/html", "<!doctype html><title>Slow page</title><p>finally</p>")
                    }
                };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    let e = Env::new(fx).await;
    let t = e.open("w", "page2.html").await?;
    let t0 = Instant::now();
    let g = e.call("page.goto", json!({ "tab": t, "url": format!("http://127.0.0.1:{port}/slow"), "timeout_ms": 800 })).await?;
    let took = t0.elapsed().as_millis();
    ensure(took < 2000 && g["loaded"] == false, format!("goto with timeout_ms=800 took {took} ms and said {g}"))?;
    // 이동은 이어지고, wait로 끝을 기다릴 수 있다
    e.call("page.wait", json!({ "tab": t, "for": "text", "value": "finally", "timeout_ms": 8000 })).await?;
    ensure(title_of(&e, &t).await == "Slow page", "the navigation did not continue after goto returned")?;
    // 문서는 바로 왔는데 그림이 load 이벤트를 늦춘다: 읽을 수 있게 되면 돌아오고(기본 기한 15초를 다 쓰지 않는다) 그렇다고 알린다
    let t1 = Instant::now();
    let fast = e.call("page.goto", json!({ "tab": t, "url": format!("http://127.0.0.1:{port}/page") })).await?;
    let took_fast = t1.elapsed().as_millis();
    ensure(took_fast < 2000 && fast["loaded"] == false && fast["ready_state"] == "interactive" && fast["title"] == "Fast page", format!("goto to a page with a slow image took {took_fast} ms and said {fast}"))?;
    // 그림이 아직 오는 중에 이동하지 않는 단추를 누르면 이동하지 않았다고 알린다(불러오는 중 표시는 누르기 전부터 있었다)
    let pressed = e.call("page.click", json!({ "tab": t, "selector": "button" })).await?;
    ensure(pressed["navigated"] == false && pressed["title"] == "pressed", format!("a click while the image was still loading said {pressed}"))?;
    // 이동을 시작했지만 들어오지 않는 링크(204): 그림이 아직 오는 중이어도, 다 온 뒤에도 이동하지 않았다고 알린다
    let t_nc = Instant::now();
    let nc = e.call("page.click", json!({ "tab": t, "selector": "#nc" })).await?;
    let took_nc = t_nc.elapsed().as_millis();
    ensure(nc["navigated"] == false && nc["title"] == "pressed", format!("a 204 link while the image was still loading said {nc}"))?;
    // 저장 요청을 기다렸다가(300 ms) 경로를 바꾸는 링크: 이동으로 알린다
    let saved = e.call("page.click", json!({ "tab": t, "selector": "#save" })).await?;
    ensure(saved["navigated"] == true && saved["url"].as_str().is_some_and(|u| u.ends_with("/page?saved")), format!("a link that changed the route after a save said {saved}"))?;
    e.call("page.wait", json!({ "tab": t, "for": "load", "timeout_ms": 8000 })).await?;
    let t_nc2 = Instant::now();
    let nc2 = e.call("page.click", json!({ "tab": t, "selector": "#nc" })).await?;
    let took_nc2 = t_nc2.elapsed().as_millis();
    ensure(nc2["navigated"] == false && took_nc2 < 2000, format!("a 204 link on a loaded page took {took_nc2} ms and said {nc2}"))?;
    // 폼 밖의 단추가 저장을 기다렸다가(300 ms) 경로를 바꾼다: 이동으로 알린다
    let spa = e.call("page.click", json!({ "tab": t, "selector": "#spa" })).await?;
    ensure(spa["navigated"] == true && spa["url"].as_str().is_some_and(|u| u.ends_with("/page?spa")), format!("a standalone button that changed the route after a save said {spa}"))?;
    // 문서가 읽히는 중에 스크립트가 곧바로 다른 문서로 넘긴다: 넘기기 전의 문서를 다 됐다고 알리지 않고 넘겨 간 문서를 기다린다
    let hop = e.call("page.goto", json!({ "tab": t, "url": format!("http://127.0.0.1:{port}/hop") })).await?;
    ensure(hop["title"] == "Destination" && hop["ready_state"] != "loading", format!("goto to a page that redirects at once said {hop}"))?;
    // 넘겨 간 문서가 바로 오면 요청한 문서를 보기 전에 넘어가 있다: 기한까지 기다리지 않고 넘겨 간 문서로 돌아온다
    let t_hf = Instant::now();
    let hopfast = e.call("page.goto", json!({ "tab": t, "url": format!("http://127.0.0.1:{port}/hopfast"), "timeout_ms": 8000 })).await?;
    let took_hf = t_hf.elapsed().as_millis();
    ensure(
        took_hf < 3000 && hopfast["url"].as_str().is_some_and(|u| u.ends_with("/fastdest")) && hopfast["ready_state"] != "loading",
        format!("goto to a page that redirects at once to a fast page took {took_hf} ms and said {hopfast}"),
    )?;
    // 지연 스크립트가 폼을 그리는 페이지: 그 스크립트가 돈 뒤(DOMContentLoaded)에 돌아온다
    let t2 = Instant::now();
    let deferred = e.call("page.goto", json!({ "tab": t, "url": format!("http://127.0.0.1:{port}/defer") })).await?;
    let took_defer = t2.elapsed().as_millis();
    let form = eval_in(&e, &t, "!!document.getElementById('f')").await?;
    ensure(form == true && deferred["ready_state"] != "loading", format!("goto returned before the deferred script drew the form ({took_defer} ms): {deferred}"))?;
    Ok(format!(
        "goto returned after {took} ms with loaded=false; the page arrived later; a readable page with a slow image returned after {took_fast} ms; a deferred-script page after {took_defer} ms with its form; \
         a 204 link said not navigated after {took_nc} ms (loading) and {took_nc2} ms (loaded); an at-once redirect reported its destination"
    ))
}

/// 부드러운 스크롤(`scroll-behavior: smooth`, MDN 등)을 쓰는 페이지에서도 scroll의 응답은 스크롤이 끝난 자리다.
/// 예전에는 300ms 뒤의 중간 자리를 알려 `bottom`이 4184 of 11036, `top`이 3769로 끝나 at_bottom·at_top이 거짓이었다.
async fn scroll_replies_where_a_smooth_scroll_ends(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "smooth.html").await?;
    let bottom = e.call("page.scroll", json!({ "tab": t, "direction": "bottom" })).await?;
    let max = bottom["max_scroll_y"].as_i64().unwrap_or(0);
    ensure(max > 10_000 && bottom["at_bottom"] == true && bottom["scroll_y"] == max, format!("bottom: {bottom}"))?;
    let top = e.call("page.scroll", json!({ "tab": t, "direction": "top" })).await?;
    ensure(top["at_top"] == true && top["scroll_y"] == 0, format!("top: {top}"))?;
    let down = e.call("page.scroll", json!({ "tab": t, "direction": "down", "amount": 3000 })).await?;
    let now = eval_in(&e, &t, "Math.round(scrollY)").await?.as_i64().unwrap_or(-1);
    ensure(down["scroll_y"] == now && (2900..=3100).contains(&now), format!("down 3000: replied {}, the page is at {now}", down["scroll_y"]))?;
    let into = e.call("page.scroll", json!({ "tab": t, "selector": "#end" })).await?;
    let now = eval_in(&e, &t, "Math.round(scrollY)").await?.as_i64().unwrap_or(-1);
    ensure(into["scroll_y"] == now && now > 10_000, format!("scroll into view: replied {}, the page is at {now}", into["scroll_y"]))?;
    // 문서는 고정하고 안쪽 영역이 스크롤하는 페이지: 그 영역을 움직이고 그 자리를 알린다
    let inner = e.open("w", "innerscroll.html").await?;
    let main_y = || eval_in(&e, &inner, "Math.round(document.getElementById('main').scrollTop)");
    let bottom = e.call("page.scroll", json!({ "tab": inner, "direction": "bottom" })).await?;
    let at = main_y().await?.as_i64().unwrap_or(-1);
    ensure(bottom["at_bottom"] == true && bottom["scroll_y"] == at && at > 5_000 && bottom["max_scroll_y"] == at, format!("inner bottom: {bottom}, #main at {at}"))?;
    let up = e.call("page.scroll", json!({ "tab": inner, "direction": "up", "amount": 1000 })).await?;
    let at_up = main_y().await?.as_i64().unwrap_or(-1);
    ensure(up["scroll_y"] == at_up && at_up < at, format!("inner up: {up}, #main at {at_up}"))?;
    let top = e.call("page.scroll", json!({ "tab": inner, "direction": "top" })).await?;
    ensure(top["at_top"] == true && main_y().await? == 0, format!("inner top: {top}"))?;
    Ok(format!("bottom {max}, top 0, down to {now}; inner area bottom {at}"))
}

async fn read_frozen_without_waking(fx: &Arc<Fixtures>) -> Res {
    // 쓰는 중인 탭은 동결이 거절한다(`busy_tabs_are_not_frozen`): 이 시험은 바로 동결하려고 사용 중 표시를 0초로 둔다
    // 격리된 작업공간의 탭은 동결하지 않으므로(`isolated_workspace_tabs_are_never_frozen`) 사용자 프로필을 쓰는 작업공간으로 본다
    let e = Env::with(fx, |_| {}, Some(r#"{"busy_secs": 0, "share_user_profile": true}"#)).await;
    let a = e.open("w", "long.html").await?;
    let live = e.read_text(&a).await?;
    ensure(live.contains("Top heading") && live.contains("The end marker"), format!("live read: {live:?}"))?;
    let _b = e.open("w", "page2.html").await?; // 새 탭이 앞으로 와서 a는 뒤로 간다
    ensure(wait_for(5000, || async { e.view(&a).is_some_and(|v| !v.active) }).await, "tab a stayed active")?;
    let out = e.ctl.freeze_now(&a).await;
    ensure(matches!(out, tabripple_core::FreezeOutcome::Frozen { .. }), format!("freeze: {out:?}"))?;
    ensure(e.view(&a).unwrap().frozen, "not frozen")?;
    let list = e.call("tabs.list", json!({})).await?;
    ensure(list["tabs"].as_array().unwrap().iter().any(|t| t["id"] == a.as_str() && t["frozen"] == true), "tabs.list does not show the frozen state")?;
    let r = e.call("page.read", json!({ "tab": a })).await?;
    ensure(r["from_copy"] == true && r["frozen"] == true && r["text"].as_str().unwrap() == live, format!("frozen read differs: {r}"))?;
    ensure(r["url"].as_str().unwrap().ends_with("long.html"), format!("frozen read reports {}", r["url"]))?;
    ensure(e.view(&a).unwrap().frozen, "reading woke the tab")?;
    // 조작하려면 되살린다
    let snap = e.call("page.snapshot", json!({ "tab": a })).await?;
    ensure(snap["text"].as_str().unwrap().contains("Bottom button"), format!("{snap}"))?;
    ensure(!e.view(&a).unwrap().frozen, "snapshot of a frozen tab did not wake it")?;
    Ok("frozen tab read from its copy without waking; snapshot wakes it".into())
}

async fn busy_tabs_are_not_frozen(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |s| {
        s.auto = true;
        s.live_recent = 0;
        s.grace_ms = 300;
    }, Some(r#"{"busy_secs": 3, "share_user_profile": true}"#)).await;
    if let Some(p) = std::env::var_os("TR_TRACE") {
        tabripple_core::trace::set_file(std::path::Path::new(&p));
    }
    let a = e.open("w", "form.html").await?;
    let b = e.open("w", "page2.html").await?;
    ensure(wait_for(5000, || async { e.view(&a).is_some_and(|v| !v.active) }).await, "a stayed active")?;
    // 쓰는 시간(3초)은 벽시계로 센다. 부하가 큰 기계에서 이 프로세스가 몇 초 멈추면(`Instant`는 그동안 흐르지 않는다: 실측으로 sleep(1800)이 벽시계 6.7초 걸렸다)
    // 쓰는 시간이 정당하게 끝나므로 그 회차는 검사하지 않고 다시 한다. 멈추지 않은 회차는 엄격하게 본다.
    let strict = |what: &'static str, method: &'static str| {
        let (e, a) = (&e, a.clone());
        async move {
            for _ in 0..5 {
                let wall = std::time::SystemTime::now();
                e.call(method, json!({ "tab": a })).await?;
                tokio::time::sleep(Duration::from_millis(1800)).await;
                let (frozen, busy) = (e.view(&a).unwrap().frozen, e.ctl.is_busy(&a));
                if wall.elapsed().unwrap_or_default() >= Duration::from_millis(2600) {
                    continue; // 프로세스가 멈췄다: 쓰는 시간이 지났을 수 있다
                }
                ensure(!frozen && busy, format!("{what}: frozen {frozen}, busy {busy}"))?;
                return Ok::<(), String>(());
            }
            Err(format!("{what}: the process stalled in every round"))
        }
    };
    // 마지막 사용 시각을 지금으로
    let t0 = Instant::now();
    strict("a busy tab was frozen after its snapshot", "page.snapshot").await?;
    // 쓰는 동안 계속 연장된다
    strict("reading did not extend busy", "page.read").await?;
    // 에이전트가 다른 탭으로 옮겨 가 쉬면 보통대로 동결된다(작업공간에서 마지막에 쓴 탭은 지금 일하는 탭이라 재우지 않는다)
    e.call("page.read", json!({ "tab": b })).await?;
    let frozen = wait_for(12_000, || async { e.view(&a).is_some_and(|v| v.frozen) }).await;
    ensure(frozen, format!("idle workspace tab never froze (skip {:?})", e.ctl.skip_reason(&a)))?;
    ensure(t0.elapsed() > Duration::from_millis(4500), format!("froze after only {:?}", t0.elapsed()))?;
    Ok(format!("busy for 3s after each use, then frozen normally at {:.1}s", t0.elapsed().as_secs_f32()))
}

async fn user_tabs_are_read_only(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"read_user_tabs": true, "control_user_tabs": false}"#)).await;
    let user = e.ctl.list_tabs().into_iter().next().ok_or("no user tab")?.id;
    for (m, p) in [
        ("page.click", json!({ "tab": user, "selector": "body" })),
        ("page.type", json!({ "tab": user, "selector": "body", "text": "x" })),
        ("page.goto", json!({ "tab": user, "url": e.fx.url("page2.html") })),
        ("page.press", json!({ "tab": user, "key": "Enter" })),
        ("page.scroll", json!({ "tab": user })),
        ("page.back", json!({ "tab": user })),
        ("tabs.close", json!({ "tab": user })),
    ] {
        let r = e.fail(m, p).await?;
        ensure(r.0 == "denied", format!("{m} on a user tab: {r:?}"))?;
    }
    // 읽기는 된다
    e.call("page.snapshot", json!({ "tab": user })).await?;
    e.call("page.read", json!({ "tab": user })).await?;
    e.call("page.screenshot", json!({ "tab": user })).await?;
    // 설정을 켜면 조작도 된다
    std::fs::write(e.dir.join("agent.json"), r#"{"control_user_tabs": true}"#).unwrap();
    e.call("page.goto", json!({ "tab": user, "url": e.fx.url("page2.html") })).await?;
    // 기본값(파일 없음)도 조작을 허용한다. 시크릿 탭과 사용자가 숨긴 사이트의 탭은 조작은커녕 보이지도 않는다
    std::fs::remove_file(e.dir.join("agent.json")).unwrap();
    e.call("page.click", json!({ "tab": user, "selector": "body" })).await?;
    e.call("page.scroll", json!({ "tab": user })).await?;
    let incog_ctx = e.browser("Target.createBrowserContext", json!({})).await?["browserContextId"].as_str().unwrap_or("").to_string();
    let incog = user_open(&e, &e.fx.url("page2.html?incognito=1"), Some(&incog_ctx)).await?;
    ensure(e.fail("page.click", json!({ "tab": incog, "selector": "body" })).await?.0 == "not_found", "an incognito tab could be operated")?;
    ensure(e.fail("tabs.close", json!({ "tab": incog })).await?.0 == "not_found", "an incognito tab could be closed")?;
    e.settings(r#"{"sensitive_sites": ["127.0.0.1/page2.html"]}"#);
    ensure(e.fail("page.click", json!({ "tab": user, "selector": "body" })).await?.0 == "not_found", "a listed sensitive-site tab could be operated")?;
    Ok("user tabs: read ok, every mutation denied while control_user_tabs is off; on by default; incognito and listed sites stay out of reach".into())
}

async fn eval_is_gated(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "form.html").await?;
    let off = e.fail("page.eval", json!({ "tab": t, "expression": "1+1" })).await?;
    ensure(off.0 == "denied" && off.1.contains("allow_eval"), format!("{off:?}"))?;
    std::fs::write(e.dir.join("agent.json"), r#"{"allow_eval": true}"#).unwrap();
    let on = e.call("page.eval", json!({ "tab": t, "expression": "document.title + ' ' + (6*7)" })).await?;
    ensure(on["value"] == "Agent form 42", format!("{on}"))?;
    let err = e.fail("page.eval", json!({ "tab": t, "expression": "nope.x" })).await?;
    ensure(err.1.contains("ReferenceError"), format!("{err:?}"))?;
    // 기본값(파일 없음)에서도 켜져 있다. 결과는 가리지 않는다: 페이지의 자바스크립트가 보는 값이 그대로 돌아온다
    std::fs::remove_file(e.dir.join("agent.json")).unwrap();
    let by_default = e.call("page.eval", json!({ "tab": t, "expression": "document.cookie = 'tok=secret-1234; path=/'; document.cookie" })).await?;
    ensure(by_default["value"].as_str().is_some_and(|v| v.contains("secret-1234")), format!("eval result was altered: {by_default}"))?;
    Ok("eval refused when the user turned it off, works when enabled and by default; results are returned unmasked".into())
}

async fn title_of(e: &Env, tab: &str) -> String {
    let r = e.ctl.cdp().page(&e.ctl.session_of(tab).unwrap(), "Runtime.evaluate", json!({ "expression": "document.title", "returnByValue": true })).await.unwrap();
    r["result"]["value"].as_str().unwrap_or("").to_string()
}

fn png_size(b: &[u8]) -> (u32, u32) {
    let be = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    (be(16), be(20))
}

fn shot_bytes(v: &Value) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(v["data"].as_str().ok_or("no image data")?).map_err(|x| x.to_string())
}

async fn screenshots(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "long.html").await?;
    let vp = e.call("page.screenshot", json!({ "tab": t, "format": "png" })).await?;
    let bytes = shot_bytes(&vp)?;
    ensure(bytes.starts_with(&[0x89, b'P', b'N', b'G']) && bytes.len() > 500, "bad viewport png")?;
    let (w, h) = png_size(&bytes);
    ensure(w > 400 && h > 200 && w.max(h) <= 1568, format!("viewport {w}x{h}"))?;
    let full = e.call("page.screenshot", json!({ "tab": t, "full": true, "format": "png", "max_px": 900 })).await?;
    let fb = shot_bytes(&full)?;
    let (fw, fh) = png_size(&fb);
    ensure(fw.max(fh) <= 900 && fh > fw, format!("full page {fw}x{fh} should be tall but bounded to 900px"))?;
    let jpg = e.call("page.screenshot", json!({ "tab": t })).await?;
    let jb = shot_bytes(&jpg)?;
    ensure(jb.starts_with(&[0xFF, 0xD8]) && jb.len() < 2_500_000, "bad jpeg")?;
    // 그림은 응답에만 실리고 디스크(데이터 폴더)에는 남지 않는다
    ensure(vp.get("path").is_none() && !e.dir.join("agent-shots").exists(), format!("a screenshot was written to disk: {:?}", vp.get("path")))?;
    Ok(format!("viewport {w}x{h}, full {fw}x{fh} (max 900), jpeg {} bytes", jb.len()))
}

async fn action_log(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "keyform.html").await?;
    let s = e.snapshot(&t).await?;
    let pw = ref_of(&s, "Password")?;
    e.call("page.type", json!({ "tab": t, "ref": pw, "text": "super-secret-pw" })).await?;
    let _ = e.fail("page.goto", json!({ "tab": t, "url": "file:///etc/hosts" })).await?;
    let raw = std::fs::read_to_string(e.agent.log_path()).map_err(|x| x.to_string())?;
    ensure(!raw.contains("keyform.html") && !raw.contains("page.type"), "agent.log is not encrypted on disk")?;
    let log = e.agent.read_log().join("\n");
    let methods: Vec<String> = log.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).map(|v| format!("{}={}", v["method"].as_str().unwrap_or(""), v["outcome"].as_str().unwrap_or("").split(':').next().unwrap_or(""))).collect();
    ensure(methods.contains(&"tabs.open=ok".to_string()) && methods.contains(&"page.type=ok".to_string()) && methods.contains(&"page.goto=denied".to_string()), format!("{methods:?}"))?;
    ensure(!log.contains("super-secret-pw"), "typed text leaked into the log")?;
    ensure(log.contains("text_chars"), "no length recorded for typed text")?;
    Ok(format!("{} log lines, no typed content", log.lines().count()))
}

fn short_sock(tag: &str) -> PathBuf {
    // Bind relative to the isolated test cwd when the scratch root itself is longer than macOS sun_path.
    let base = if std::env::var_os("TABRIPPLE_TEST_SOCKET_CWD").is_some() { "." } else { "/tmp" };
    let d = PathBuf::from(base).join(format!("tra-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[cfg(feature = "script")]
async fn compact_script_batches_a_real_form_and_cannot_read_another_workspace(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let outside = e.open("outside", "page2.html").await?;
    let profile = short_sock("script");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|e| e.to_string())?;
    let url = json!(e.fx.url("form.html"));
    let outside = json!(outside);
    let checks = tokio::task::spawn_blocking(move || -> Result<(), String> {
        use tabripple_agent::script::ScriptSession;
        let s = ScriptSession::new(path.clone(), None).map_err(|e| e.to_string())?;
        let run = |source| s.run(source).map_err(|e| e.to_string());
        let code = format!(r#"
            const p = open({url});
            const snap = p.snapshot();
            const ref = snap.split('\n').find(line => line.includes('Your name')).match(/ref=(e\d+)/)[1];
            p.fill(ref, 'Sample Reader');
            p.click('#go');
            p.wait('url', 'result.html');
            print(p.read().text);
        "#);
        ensure(run(&code)?.contains("Got: name=Sample Reader"), "the form submission was not verified")?;
        ensure(run("print(page().read().text)")?.contains("Got: name=Sample Reader"), "page did not survive the next script")?;
        ensure(run("page().eval(() => location.href)").is_err_and(|e| e.contains("denied")), "the script bypassed allow_eval=false")?;
        let cross = format!("page({outside}).snapshot()");
        ensure(run(&cross).is_err_and(|e| e.contains("not_found")), "script reached a tab outside its workspace")?;
        s.close().map_err(|e| e.to_string())?;
        let cli_session = || ScriptSession::for_cli(path.clone(), Some("test-resume")).map(|(s, _)| s).map_err(|e| e.to_string());
        ensure(cli_session()?.run(&format!("open({url});")).map_err(|e| e.to_string())?.is_empty(), "the CLI runner echoed an action result")?;
        let resumed = cli_session()?.run("print(page().url()); finish();").map_err(|e| e.to_string())?;
        ensure(resumed.trim() == url.as_str().unwrap(), "separate CLI sessions did not share their named workspace")?;
        let mut c = tabripple_agent::client::Client::connect(&path).map_err(|e| e.to_string())?;
        let list = c.call("workspace.list", json!({})).map_err(|e| e.to_string())?;
        ensure(list["workspaces"].as_array().is_some_and(|ws| ws.len() == 1 && ws[0]["name"] == "outside"), format!("cleanup touched the wrong workspace: {list}"))
    }).await.map_err(|e| e.to_string())?;
    server.stop();
    let _ = std::fs::remove_dir_all(&profile);
    checks?;
    Ok("real ref entry, submit, condition wait, eval, resume, scope and close".into())
}

#[cfg(feature = "script")]
async fn compact_mcp_cancellation_keeps_earlier_tabs_until_eof(fx: &Arc<Fixtures>) -> Res {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let e = Env::strict(fx).await;
    let profile = short_sock("cancel");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|e| e.to_string())?;
    let agent = e.agent.clone();
    let url = fx.url("page2.html");
    let result = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let session = tabripple_agent::script::ScriptSession::new(path, None).map_err(|e| e.to_string())?;
        let (peer, mcp) = UnixStream::pair().map_err(|e| e.to_string())?;
        peer.set_read_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
        std::thread::scope(|scope| {
            let serve = scope.spawn(|| {
                let r = mcp.try_clone()?;
                tabripple_agent::mcp::serve_compact(BufReader::new(r), mcp, &session)
            });
            let mut peer = BufReader::new(peer);
            let run = |id, script: &str| json!({"jsonrpc":"2.0", "id":id, "method":"tools/call", "params":{"name":"run", "arguments":{"script":script}}});
            let send = |peer: &mut BufReader<UnixStream>, request: Value| writeln!(peer.get_mut(), "{request}").map_err(|e| e.to_string());
            let receive = |peer: &mut BufReader<UnixStream>| -> Result<Value, String> {
                let mut line = String::new();
                peer.read_line(&mut line).map_err(|e| e.to_string())?;
                serde_json::from_str(&line).map_err(|e| e.to_string())
            };
            send(&mut peer, run(1, &format!("open({}); print(page().url());", json!(url))))?;
            let opened = receive(&mut peer)?;
            ensure(opened["result"]["content"][0]["text"] == url, format!("open failed: {opened}"))?;
            let wait_running = |expected| {
                let end = Instant::now() + Duration::from_secs(3);
                while Instant::now() < end {
                    if agent.ui_snapshot().running_total == expected { return Ok(()); }
                    std::thread::park_timeout(Duration::from_millis(10));
                }
                Err(format!("expected {expected} running workspace commands"))
            };
            wait_running(0)?;
            send(&mut peer, json!([run(2, "page().wait('selector', '#never-exists', 30000)"), run(3, "print(page().url())")]))?;
            wait_running(1)?;
            send(&mut peer, json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":2}}))?;
            let response = receive(&mut peer)?;
            ensure(response.as_array().is_some_and(|rs| rs.len() == 1 && rs[0]["id"] == 3 && rs[0]["result"]["content"][0]["text"] == url),
                format!("only the uncancelled call should reply, with the earlier tab's URL: {response}"))?;
            drop(peer); // Real MCP EOF, unlike the cancelled request above.
            serve.join().unwrap().map_err(|e| e.to_string())
        })
    }).await.map_err(|e| e.to_string())?;
    let end = Instant::now() + Duration::from_secs(5);
    while !e.agent.ui_snapshot().workspaces.is_empty() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    server.stop();
    let _ = std::fs::remove_dir_all(profile);
    result?;
    ensure(e.agent.ui_snapshot().workspaces.is_empty(), "MCP EOF did not reclaim the workspace")?;
    Ok("cancelled a live selector wait, then read the same tab before EOF reclaimed it".into())
}

async fn socket_rpc_cli_and_mcp(fx: &Arc<Fixtures>) -> Res {
    use std::os::unix::fs::PermissionsExt;
    let e = Env::strict(fx).await;
    let profile = short_sock("rpc");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    let mode = std::fs::metadata(&path).map_err(|x| x.to_string())?.permissions().mode() & 0o777;
    let dir_mode = std::fs::metadata(path.parent().unwrap()).map_err(|x| x.to_string())?.permissions().mode() & 0o777;
    ensure(mode == 0o600 && dir_mode == 0o700, format!("socket mode {mode:o}, dir mode {dir_mode:o}"))?;
    // 하나의 앱만 소켓을 가진다
    let second = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await;
    ensure(second.as_ref().err().is_some_and(|x| x.kind() == std::io::ErrorKind::AddrInUse), "a second server took the socket")?;
    let url = e.fx.url("form.html");
    let p2 = path.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        use tabripple_agent::client::Client;
        let mut c = Client::connect(&p2).map_err(|x| x.message)?;
        let status = c.call("status", json!({})).map_err(|x| x.message)?;
        // 사용자 탭(시작 때의 빈 탭)은 기본으로 보여 수에 든다
        if status["tabs"].as_u64().unwrap_or(0) < 1 || status["user_tabs"] != "visible" || status["version"].as_str().is_none() {
            return Err(format!("status {status}"));
        }
        let open = c.call("tabs.open", json!({ "url": url, "workspace": "rpc" })).map_err(|x| x.message)?;
        let tab = open["tab"].as_str().ok_or("no tab")?.to_string();
        let err = c.call("nope.nothing", json!({})).err().ok_or("unknown method succeeded")?;
        if err.kind != tabripple_agent::Kind::Invalid {
            return Err(format!("{err:?}"));
        }
        let denied = c.call("tabs.open", json!({ "url": "file:///etc/hosts" })).err().ok_or("file url succeeded")?;
        if denied.kind != tabripple_agent::Kind::Denied {
            return Err(format!("{denied:?}"));
        }
        // CLI: 같은 소켓으로
        let g = tabripple_agent::cli::Global { socket: Some(p2.clone()), json: false, ..Default::default() };
        let run = |args: &[&str]| -> Result<String, String> {
            let (_, cmd) = tabripple_agent::cli::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())?;
            match cmd {
                tabripple_agent::cli::Command::Tool { tool, params } => tabripple_agent::cli::run_tool(&g, tool, params),
                other => Err(format!("{other:?}")),
            }
        };
        let tabs = run(&["tabs", "--workspace", "rpc"])?;
        if !tabs.contains(&tab[..8]) || !tabs.contains("workspace:rpc") {
            return Err(format!("cli tabs: {tabs}"));
        }
        let snap = run(&["snapshot", "--tab", &tab[..8], "--interactive"])?;
        if !snap.contains("textbox \"Your name\"") {
            return Err(format!("cli snapshot: {snap}"));
        }
        let name_ref = snap.lines().find(|l| l.contains("Your name")).and_then(|l| l.split("[ref=").nth(1)).and_then(|r| r.split(']').next()).ok_or("no ref")?.to_string();
        let typed = run(&["type", &name_ref, "Grace Hopper", "--tab", &tab[..8]])?;
        if !typed.contains("Grace Hopper") {
            return Err(format!("cli type: {typed}"));
        }
        let json_out = {
            let gj = tabripple_agent::cli::Global { socket: Some(p2.clone()), json: true, ..Default::default() };
            let (_, cmd) = tabripple_agent::cli::parse(&["read".to_string(), "--json".to_string()])?;
            match cmd {
                tabripple_agent::cli::Command::Tool { tool, params } => tabripple_agent::cli::run_tool(&gj, tool, params)?,
                _ => String::new(),
            }
        };
        let jv: Value = serde_json::from_str(&json_out).map_err(|x| format!("{x}: {json_out}"))?;
        if !jv["text"].as_str().unwrap_or("").contains("Sign-up form") {
            return Err(format!("cli read --json: {json_out}"));
        }
        // MCP: 같은 소켓을 호출 단위로 연결해 쓴다
        let backend = tabripple_agent::mcp::SocketBackend::new(p2.clone());
        let input = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "it", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "tabs", "arguments": {} } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "snapshot", "arguments": { "tab": tab, "interactive": true } } }),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "click", "arguments": { "ref": "e9999", "tab": tab } } }),
            json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "screenshot", "arguments": { "tab": tab, "max_px": 600 } } }),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let mut out = Vec::new();
        tabripple_agent::mcp::serve(input.as_bytes(), &mut out, &backend).map_err(|x| x.to_string())?;
        let mut lines: Vec<Value> = String::from_utf8(out).map_err(|x| x.to_string())?.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        // 도구 호출은 따로 처리되어 끝나는 차례로 답한다
        lines.sort_by_key(|v| v["id"].as_i64());
        if lines.len() != 6 {
            return Err(format!("expected 6 mcp replies, got {}", lines.len()));
        }
        let text = |i: usize| lines[i]["result"]["content"][0]["text"].as_str().unwrap_or("").to_string();
        if lines[0]["result"]["serverInfo"]["name"] != "tabripple" || lines[1]["result"]["tools"].as_array().map(Vec::len) != Some(tabripple_agent::tools::TOOLS.len()) {
            return Err(format!("mcp init/list: {} {}", lines[0], lines[1]));
        }
        if !text(2).contains(&tab[..8]) || !text(3).contains("[ref=") {
            return Err(format!("mcp tabs/snapshot: {} | {}", text(2), text(3)));
        }
        if lines[4]["result"]["isError"] != true || !text(4).contains("stale") {
            return Err(format!("mcp stale: {}", lines[4]));
        }
        let img = &lines[5]["result"]["content"][1];
        if img["type"] != "image" || img["data"].as_str().map(str::len).unwrap_or(0) < 200 {
            return Err(format!("mcp screenshot has no image block: {}", lines[5]));
        }
        Ok(format!("status+open+errors over the socket; cli tabs/snapshot/type/--json; mcp 6 replies incl. image ({} b64)", img["data"].as_str().unwrap().len()))
    })
    .await
    .map_err(|x| x.to_string())??;
    // 죽은 서버가 남긴 소켓 파일은 치우고 다시 시작한다
    server.stop();
    ensure(!path.exists(), "stop() left the socket file")?;
    drop(std::os::unix::net::UnixListener::bind(&path).map_err(|x| x.to_string())?); // 죽은 서버가 남긴 소켓 파일: 파일은 있고 듣는 쪽은 없다
    let revived = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| format!("stale socket not replaced: {x}"))?;
    revived.stop();
    let _ = std::fs::remove_dir_all(&profile);
    Ok(result)
}

/// 받은 글을 줄마다 채널로 보내는 출력(MCP 서버의 응답을 오는 대로 본다).
struct LineSender {
    buf: Vec<u8>,
    tx: std::sync::mpsc::Sender<Value>,
}

impl std::io::Write for LineSender {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        while let Some(i) = self.buf.iter().position(|c| *c == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let _ = self.tx.send(serde_json::from_slice(&line).unwrap_or(Value::Null));
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 한 연결(앱의 소켓)과 MCP 서버(`tabripple mcp`)에서 `wait_control`이 기다리는 동안 같은 연결의 다른 요청(상태, ping, 다른 도구 호출)이 먼저 답을 받는다.
/// 기다리던 호출은 사용자가 돌려준 뒤 자기 `id`로 답한다.
async fn requests_on_one_connection_are_answered_while_wait_control_waits(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let profile = short_sock("conc");
    let path = tabripple_agent::server::socket_path(&profile);
    let _server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    e.open("conc", "form.html").await?;
    let ws = ws_id_of(&e, "conc").ok_or("no workspace")?;
    let (p2, agent) = (path.clone(), e.agent.clone());
    let detail = tokio::task::spawn_blocking(move || -> Result<String, String> {
        use std::io::{BufRead, BufReader, Write};
        // 1) 소켓 한 연결: wait_control 뒤에 보낸 status가 먼저 답한다
        agent.user_take_over(&ws)?;
        let mut s = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(10))).ok();
        let wait = json!({ "jsonrpc": "2.0", "id": 1, "method": "workspace.wait_control", "params": { "workspace": "conc", "timeout_secs": 60 } });
        let status = json!({ "jsonrpc": "2.0", "id": 2, "method": "status" });
        s.write_all(format!("{wait}\n{status}\n").as_bytes()).map_err(|x| x.to_string())?;
        let mut r = BufReader::new(s.try_clone().map_err(|x| x.to_string())?);
        let mut next = || -> Result<Value, String> {
            loop {
                let mut l = String::new();
                if r.read_line(&mut l).map_err(|x| format!("no reply: {x}"))? == 0 {
                    return Err("connection closed".into());
                }
                let v: Value = serde_json::from_str(&l).map_err(|x| format!("{x}: {l}"))?;
                if v.get("id").is_some() {
                    return Ok(v);
                }
            }
        };
        let first = next()?;
        if first["id"] != 2 || first["result"]["version"].as_str().is_none() {
            return Err(format!("status did not answer while wait_control waited: {first}"));
        }
        agent.user_return_control(&ws)?;
        let second = next()?;
        if second["id"] != 1 || second["result"]["control"] != "agent" {
            return Err(format!("wait_control: {second}"));
        }
        // 2) MCP 서버: ping과 status 도구가 기다리는 wait_control보다 먼저 답한다
        agent.user_take_over(&ws)?;
        let (tx, rx) = std::sync::mpsc::channel();
        let input = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "it", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "wait_control", "arguments": { "workspace": "conc", "timeout_secs": 60 } } }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "status", "arguments": {} } }),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let p3 = p2.clone();
        let mcp = std::thread::spawn(move || {
            let backend = tabripple_agent::mcp::SocketBackend::new(p3);
            tabripple_agent::mcp::serve(input.as_bytes(), LineSender { buf: Vec::new(), tx }, &backend).map_err(|x| x.to_string())
        });
        let mut early = Vec::new();
        for _ in 0..3 {
            let v = rx.recv_timeout(Duration::from_secs(10)).map_err(|_| format!("mcp answered only {early:?} while wait_control waited"))?;
            early.push(v["id"].as_i64().unwrap_or(-1));
            if v["id"] == 4 && v["result"]["isError"] != false {
                return Err(format!("mcp status: {v}"));
            }
        }
        if early != [1, 3, 4] {
            return Err(format!("mcp reply order while waiting: {early:?}"));
        }
        agent.user_return_control(&ws)?;
        let last = rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "wait_control did not answer after the return")?;
        if last["id"] != 2 || last["result"]["isError"] != false {
            return Err(format!("mcp wait_control: {last}"));
        }
        mcp.join().map_err(|_| "mcp thread panicked")??;
        Ok(format!("socket: status answered before wait_control; mcp: {early:?} then 2"))
    })
    .await
    .map_err(|x| x.to_string())??;
    let _ = std::fs::remove_dir_all(&profile);
    Ok(detail)
}

/// `nc -U`로 소켓에 상태 요청 한 줄을 보내고 3초 안에 받은 출력. `exe`는 실행할 nc(이름을 바꾼 사본일 수 있다).
fn nc_status(exe: &std::path::Path, sock: &std::path::Path) -> Result<String, String> {
    use std::io::{Read, Write};
    let mut child = std::process::Command::new(exe)
        .arg("-U")
        .arg(sock)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|x| format!("spawn {}: {x}", exe.display()))?;
    child.stdin.take().unwrap().write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"status\"}\n").map_err(|x| x.to_string())?;
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end && child.try_wait().ok().flatten().is_none() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    let mut out = String::new();
    let _ = child.stdout.take().unwrap().read_to_string(&mut out);
    Ok(out)
}

/// 가벼운 읽기 헬퍼(`tabripple-light`, 웹 페이지의 스크립트를 돌린다)가 같은 사용자로 제어 소켓에 붙어도 요청을 받지 않는다.
/// 헬퍼의 샌드박스가 유닉스 소켓을 막는 데 더한 이중 방어: 이름이 `tabripple-light`인 실행 파일(nc 사본)은 끊기고, 같은 nc는 답을 받는다.
async fn light_helper_cannot_use_the_control_socket(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let profile = short_sock("peer");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    let fake = profile.join("bin").join("tabripple-light");
    std::fs::create_dir_all(fake.parent().unwrap()).map_err(|x| x.to_string())?;
    std::fs::copy("/usr/bin/nc", &fake).map_err(|x| x.to_string())?;
    let (p2, f2) = (path.clone(), fake.clone());
    let (plain, helper) = tokio::task::spawn_blocking(move || -> Result<(String, String), String> { Ok((nc_status(std::path::Path::new("/usr/bin/nc"), &p2)?, nc_status(&f2, &p2)?)) }).await.map_err(|x| x.to_string())??;
    server.stop();
    let _ = std::fs::remove_dir_all(&profile);
    ensure(plain.contains("\"result\""), format!("control: plain nc got no answer: {plain:?}"))?;
    ensure(helper.trim().is_empty(), format!("a process named tabripple-light was answered: {helper:?}"))?;
    ensure(!tabripple_agent::server::is_light_helper(Some(std::process::id() as i32)), "this test process was taken for the helper")?;
    Ok("a peer named tabripple-light is dropped without an answer; the same nc under its own name gets one".into())
}

async fn too_long_socket_path_is_refused(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let long = PathBuf::from(format!("/tmp/{}/agent.sock", "x".repeat(120)));
    let r = tabripple_agent::server::serve(e.agent.clone(), long).await;
    ensure(r.err().is_some_and(|x| x.to_string().contains("longer than")), "long path accepted")?;
    Ok("refused with a clear message".into())
}

async fn malformed_requests(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let profile = short_sock("bad");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    let p2 = path.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::{BufRead, BufReader, Write};
        let mut s = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        s.write_all(b"this is not json\n{\"jsonrpc\":\"2.0\",\"id\":5}\n{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tabs.list\"}\n").map_err(|x| x.to_string())?;
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut lines = Vec::new();
        while lines.len() < 3 {
            let mut l = String::new();
            r.read_line(&mut l).map_err(|x| x.to_string())?;
            let v = serde_json::from_str::<Value>(&l).map_err(|x| format!("{x}: {l}"))?;
            // 처음 연결한 클라이언트에는 허락을 기다린다는 알림이 먼저 온다
            if v["method"] != "pairing.waiting" {
                lines.push(v);
            }
        }
        // 한 연결의 요청은 동시에 처리되어(wait_control 등) 답의 순서는 정해져 있지 않다: 순서가 아니라 id와 오류 코드로 짝을 맞춘다
        let has = |f: &dyn Fn(&Value) -> bool| lines.iter().any(f);
        if !has(&|v| v["error"]["code"] == -32700 && v["id"].is_null())
            || !has(&|v| v["error"]["code"] == -32600 && v["id"] == 5)
            || !has(&|v| v["id"] == 6 && !v["result"]["tabs"].is_null())
        {
            return Err(format!("{lines:?}"));
        }
        Ok(())
    })
    .await
    .map_err(|x| x.to_string())??;
    server.stop();
    let _ = std::fs::remove_dir_all(&profile);
    Ok("parse error, invalid request, then a normal call on the same connection".into())
}

async fn target_url(e: &Env, tab: &str) -> String {
    let r = e.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": tab })).await.unwrap();
    r["targetInfo"]["url"].as_str().unwrap_or("").to_string()
}

/// 페이지가 준 링크·폼 주소도 열기·이동과 같은 정책을 받는다: `javascript:` 링크는 eval을 켜지 않으면 눌러도 실행되지 않는다
/// 페이지가 스스로 가진 `javascript:` 링크·폼은 `allow_eval`과 상관없이 된다(에이전트가 넣은 코드가 아니라 페이지의 동작이다).
/// 막히는 것은 정책 밖의 주소(여기서는 `allow_local_urls`를 끈 설정의 `file:` 링크)다.
async fn page_links_follow_the_url_policy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "links.html").await?;
    let s = e.snapshot(&t).await?;
    let js = ref_of(&s, "link \"Run script link\"")?;
    e.call("page.click", json!({ "tab": t, "ref": js })).await?;
    ensure(wait_for(3000, || async { title_of(&e, &t).await == "pwned" }).await, "the page's own javascript: link did not run with allow_eval off")?;
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("links.html") })).await?;
    ensure(title_of(&e, &t).await == "Links", "the page did not reload")?;
    e.call("page.click", json!({ "tab": t, "selector": "#fb" })).await?;
    ensure(wait_for(3000, || async { title_of(&e, &t).await == "formpwned" }).await, "the page's own javascript: form did not run with allow_eval off")?;
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("links.html") })).await?;
    let js = ref_of(&e.snapshot(&t).await?, "link \"Run script link\"")?;
    e.call("page.press", json!({ "tab": t, "key": "Enter", "ref": js })).await?;
    ensure(wait_for(3000, || async { title_of(&e, &t).await == "pwned" }).await, "Enter on the page's own javascript: link did not run with allow_eval off")?;
    // 같은 출처의 평범한 링크는 그대로 된다
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("links.html") })).await?;
    let s = e.snapshot(&t).await?;
    let ok = e.call("page.click", json!({ "tab": t, "ref": ref_of(&s, "link \"Normal link\"")? })).await?;
    ensure(ok["navigated"] == true && ok["title"] == "Page two", format!("{ok}"))?;
    // 정책 밖의 주소는 막힌다: allow_local_urls를 끈 설정에서 file: 링크
    let sl = e.open("w", "secretlink.html").await?;
    let snap = e.snapshot(&sl).await?;
    let file_ref = ref_of(&snap, "link \"Secret file link\"")?;
    let denied = e.fail("page.click", json!({ "tab": sl, "ref": file_ref })).await?;
    ensure(denied.0 == "denied" && denied.1.contains("file:") && title_of(&e, &sl).await == "Secret link", format!("{denied:?}"))?;
    // allow_local_urls를 켜면(allow_eval은 그대로 꺼진 채) 같은 링크는 정책이 막지 않는다
    std::fs::write(e.dir.join("agent.json"), r#"{"allow_local_urls": true, "allow_eval": false}"#).unwrap();
    let allowed = e.call("page.click", json!({ "tab": sl, "ref": file_ref })).await;
    ensure(allowed.is_ok(), format!("allow_local_urls on: {allowed:?}"))?;
    Ok("the page's own javascript: link, script form and Enter work with allow_eval off; normal link works; a file: link is refused until allow_local_urls".into())
}

/// 클릭은 그 좌표에서 실제로 맞는 노드가 받는다: 단추(`div role=button`) 안을 꽉 채운 막히는 링크, `force`로 누른 덮은 링크도 막힌다.
/// 막히는 주소는 `allow_local_urls`를 끈 설정의 `file:` 링크다(`javascript:` 링크는 페이지의 동작이라 `allow_eval`과 상관없이 된다).
async fn click_guard_checks_the_node_actually_hit(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "wrapped-file.html").await?;
    for sel in ["#wrap", "#wraptext"] {
        let r = e.fail("page.click", json!({ "tab": t, "selector": sel })).await?;
        ensure(r.0 == "denied" && r.1.contains("file:"), format!("{sel}: {r:?}"))?;
        ensure(target_url(&e, &t).await.ends_with("wrapped-file.html"), format!("{sel}: the wrapped file: link was followed"))?;
    }
    // 덮인 단추: 그냥 누르면 덮였다고 알리고, force로 누르면 덮은 링크가 받으므로 막는다
    let covered = e.fail("page.click", json!({ "tab": t, "selector": "#under" })).await?;
    ensure(covered.0 == "failed" && covered.1.contains("covered by"), format!("{covered:?}"))?;
    let forced = e.fail("page.click", json!({ "tab": t, "selector": "#under", "force": true })).await?;
    ensure(forced.0 == "denied" && forced.1.contains("file:"), format!("force: {forced:?}"))?;
    ensure(title_of(&e, &t).await == "Wrapped", "the covering file: link was followed")?;
    // 대조군: 평범한 링크를 감싼 단추
    let ok = e.call("page.click", json!({ "tab": t, "selector": "#wrapok" })).await?;
    ensure(ok["navigated"] == true && ok["title"] == "Page two", format!("{ok}"))?;
    // 같은 모양의 javascript: 링크는 allow_eval이 꺼져 있어도 눌린다: 단추 안을 꽉 채운 링크가 페이지의 동작을 실행한다
    let js = e.open("w", "wrapped.html").await?;
    e.call("page.click", json!({ "tab": js, "selector": "#wrap" })).await?;
    ensure(wait_for(3000, || async { title_of(&e, &js).await == "pwned" }).await, "a wrapped javascript: link did not run with allow_eval off")?;
    Ok("wrapped file: links (element and text hit) and a forced click on a covering link refused; a wrapped normal link works; a wrapped javascript: link runs with allow_eval off".into())
}

/// 입력칸에서 Enter(`type submit`·`press Enter`)로 하는 암묵적 제출은 폼의 기본 단추(트리 순서 첫 제출 단추, `form=`으로 이어진 것 포함)의 `formaction`과 폼의 `action`을 모두 본다
async fn implicit_submission_checks_the_default_button(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "implicit-file.html").await?;
    for q in ["q1", "q3", "q5", "q6", "q2", "q8"] {
        let r = e.fail("page.type", json!({ "tab": t, "selector": format!("#{q}"), "text": "hello", "submit": true })).await?;
        ensure(r.0 == "denied" && title_of(&e, &t).await == "Implicit", format!("{q}: {r:?}; title {:?}", title_of(&e, &t).await))?;
    }
    let enter = e.fail("page.press", json!({ "tab": t, "key": "Enter", "selector": "#q1" })).await?;
    ensure(enter.0 == "denied" && title_of(&e, &t).await == "Implicit", format!("Enter in q1: {enter:?}"))?;
    let enter5 = e.fail("page.press", json!({ "tab": t, "key": "Enter", "selector": "#q5" })).await?;
    ensure(enter5.0 == "denied" && title_of(&e, &t).await == "Implicit", format!("Enter in q5: {enter5:?}"))?;
    // 안전한 기본 단추(첫 제출 단추)가 있으면 뒤의 위험한 단추 때문에 막지 않는다
    let ok4 = e.call("page.type", json!({ "tab": t, "selector": "#q4", "text": "four", "submit": true })).await?;
    ensure(ok4["navigated"] == true && ok4["url"].as_str().unwrap_or("").contains("result.html?"), format!("q4: {ok4}"))?;
    ensure(e.read_text(&t).await?.contains("Got: q=four"), "q4 result page not reached")?;
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("implicit-file.html") })).await?;
    let ok7 = e.call("page.type", json!({ "tab": t, "selector": "#q7", "text": "seven", "submit": true })).await?;
    ensure(ok7["navigated"] == true && ok7["url"].as_str().unwrap_or("").contains("q=seven"), format!("q7: {ok7}"))?;
    let log = e.agent.read_log().join("\n");
    ensure(!log.is_empty() && !log.contains("tra-blocked"), "a page address leaked into agent.log")?;
    // 같은 모양의 javascript: 폼은 allow_eval이 꺼져 있어도 제출된다(페이지의 동작)
    let js = e.open("w", "implicit.html").await?;
    e.call("page.type", json!({ "tab": js, "selector": "#q1", "text": "hello", "submit": true })).await?;
    ensure(wait_for(3000, || async { title_of(&e, &js).await == "fa-pwned" }).await, "a javascript: formaction on the default button did not run with allow_eval off")?;
    Ok("implicit submission refused for a file: formaction on the default button (also form= associated, second submit button after type=button), a file: action hidden by name=action, and a file: action; a safe default button still submits; a javascript: formaction runs with allow_eval off".into())
}

/// iframe 안에서 초점이 있는 `javascript:` 링크에 Enter를 눌러도 `allow_eval`과 상관없이 페이지의 동작이 실행되고(같은 출처·다른 출처 모두),
/// 평범한 링크는 다른 출처 프레임 안에서도 초점을 따라가 통과한다
async fn enter_in_iframes_is_guarded(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "focus-frames.html").await?;
    ensure(wait_for(8000, || async { e.ctl.child_frames(&t).len() == 1 }).await, "cross-site iframe never attached")?;
    let s = e.snapshot(&t).await?;
    let script: Vec<&str> = s.lines().filter(|l| l.contains("link \"Frame script link\"")).collect();
    let normal: Vec<&str> = s.lines().filter(|l| l.contains("link \"Frame normal link\"")).collect();
    ensure(script.len() == 2 && normal.len() == 2, format!("expected both frames' links:\n{s}"))?;
    let (js_same, js_cross) = (ref_of(script[0], "link")?, ref_of(script[1], "link")?);
    let (ok_same, ok_cross) = (ref_of(normal[0], "link")?, ref_of(normal[1], "link")?);
    // 같은 출처 프레임의 링크에 Enter: allow_eval이 꺼져 있어도 페이지의 동작이 실행된다
    let enter = e.call("page.press", json!({ "tab": t, "key": "Enter", "ref": js_same })).await;
    ensure(enter.is_ok(), format!("same-origin Enter: {enter:?}"))?;
    ensure(wait_for(4000, || async { e.snapshot(&t).await.is_ok_and(|s| s.contains("RAN-JS")) }).await, "the same-origin script link should run with allow_eval off")?;
    // 다른 출처 프레임의 링크도 막지 않는다(Space는 링크를 활성화하지 않지만 같은 검사를 거쳐 오류 없이 지나간다)
    let enter = e.call("page.press", json!({ "tab": t, "key": "Enter", "ref": js_cross })).await;
    ensure(enter.is_ok(), format!("cross-origin Enter: {enter:?}"))?;
    let space = e.call("page.press", json!({ "tab": t, "key": "Space" })).await;
    ensure(space.is_ok(), format!("Space on a focused script link: {space:?}"))?;
    // 평범한 링크는 된다(다른 출처 프레임 안에서도 초점을 따라가 통과시킨다)
    let ok = e.call("page.press", json!({ "tab": t, "key": "Enter", "ref": ok_cross })).await;
    ensure(ok.is_ok(), format!("Enter on a normal link in the cross-origin frame: {ok:?}"))?;
    let _ = ok_same;
    Ok("Enter on a focused javascript: link inside same-origin and cross-origin iframes runs the page's own action with allow_eval off; normal link in the cross-origin frame works".into())
}

/// 정책이 막은 링크를 기록에는 종류만 남긴다(주소·덮은 요소 이름은 호출한 쪽에만 간다)
async fn policy_errors_log_only_the_link_class(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "secretlink.html").await?;
    let s = e.snapshot(&t).await?;
    // 페이지의 javascript: 링크는 막히지 않는다(allow_eval과 상관없다)
    e.call("page.click", json!({ "tab": t, "ref": ref_of(&s, "link \"Secret script link\"")? })).await?;
    let file = e.fail("page.click", json!({ "tab": t, "ref": ref_of(&s, "link \"Secret file link\"")? })).await?;
    ensure(file.0 == "denied" && file.1.contains("FILE-SECRET-5520"), format!("{file:?}"))?;
    let c = e.open("w", "covered.html").await?;
    let cs = e.snapshot(&c).await?;
    let covered = e.fail("page.click", json!({ "tab": c, "ref": ref_of(&cs, "button \"Under overlay\"")? })).await?;
    ensure(covered.1.contains("div#ov"), format!("{covered:?}"))?;
    let log = e.agent.read_log().join("\n");
    for leak in ["LINK-SECRET-7741", "FILE-SECRET-5520", "/tmp/", "div#ov", "void(0)"] {
        ensure(!log.contains(leak), format!("{leak:?} leaked into agent.log:\n{log}"))?;
    }
    ensure(log.contains("file: link refused") && log.contains("covered by another element") && !log.contains("javascript: link refused"), format!("class texts missing:\n{log}"))?;
    Ok("denied link errors log 'file: link refused'; the page's javascript: link is not refused; covered-element names stay out of agent.log".into())
}

/// 페이지가 스스로 만든 `blob:` 문서로 이동하는 것은 `allow_eval`과 상관없이 막지 않는다(페이지의 동작이다: 생성한 문서, 팝업 모두).
/// 정책 밖의 주소(`allow_local_urls`를 끈 설정의 `chrome://`)에 탭이 가 있으면 도구를 부르는 중이든 아니든 이전 페이지로 되돌리고 알린다.
async fn blob_self_navigation_is_sent_back_and_reported(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "links.html").await?;
    // 1) 페이지가 만든 blob: 문서로 가는 단추: 그대로 이동하고 알림이 없다
    let blob_button = ref_of(&e.snapshot(&t).await?, "button \"Go to blob\"")?;
    let clicked = e.call("page.click", json!({ "tab": t, "ref": blob_button })).await?;
    ensure(wait_for(6000, || async { target_url(&e, &t).await.starts_with("blob:") }).await, format!("the page's own blob: document did not open: {clicked}"))?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    ensure(target_url(&e, &t).await.starts_with("blob:"), format!("the blob: page was sent back, tab is at {}", target_url(&e, &t).await))?;
    let list = e.call("tabs.list", json!({})).await?;
    ensure(list["tabs"].as_array().unwrap().iter().all(|x| x["id"] != t.as_str() || x["notice"].as_array().is_none_or(|n| n.is_empty())), format!("a notice for a blob: page: {list}"))?;
    // 2) 팝업(에이전트의 탭이 연 탭)이 blob: 문서로 열려도 같다
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("links.html") })).await?;
    let pop_button = ref_of(&e.snapshot(&t).await?, "button \"Open blob window\"")?;
    let before: std::collections::HashSet<String> = e.ctl.list_tabs().into_iter().map(|x| x.id).collect();
    e.call("page.click", json!({ "tab": t, "ref": pop_button })).await?;
    let mut popup = None;
    let t0 = Instant::now();
    while popup.is_none() && t0.elapsed() < Duration::from_secs(8) {
        popup = e.ctl.list_tabs().into_iter().find(|x| !before.contains(&x.id)).map(|x| x.id);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let popup = popup.ok_or("no blob popup appeared")?;
    ensure(wait_for(8000, || async { target_url(&e, &popup).await.starts_with("blob:") }).await, format!("blob popup is at {}", target_url(&e, &popup).await))?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    ensure(target_url(&e, &popup).await.starts_with("blob:"), format!("the blob popup was sent away: {}", target_url(&e, &popup).await))?;
    // 3) 정책 밖의 주소: 도구를 부르는 사이에 탭이 chrome://로 가면(브라우저가 연 것) 감시가 되돌리고 알린다
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("links.html") })).await?;
    let session = e.ctl.session_of(&t).map_err(|x| x.to_string())?;
    e.ctl.cdp().page(&session, "Page.navigate", json!({ "url": "chrome://version" })).await.map_err(|x| x.to_string())?;
    let mut late_note = false;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(8) && !late_note {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let list = e.call("tabs.list", json!({})).await?;
        late_note = list["tabs"].as_array().unwrap().iter().any(|x| {
            x["id"] == t.as_str() && x["notice"].as_array().is_some_and(|n| n.iter().any(|n| n.as_str().is_some_and(|n| n.contains("blocked") && n.contains("chrome://"))))
        });
    }
    ensure(late_note, "the watcher never reported the tab at a refused address")?;
    ensure(wait_for(6000, || async { target_url(&e, &t).await.ends_with("links.html") }).await, format!("tab is at {}", target_url(&e, &t).await))?;
    // 허용을 켜면 같은 주소에 머문다
    std::fs::write(e.dir.join("agent.json"), r#"{"allow_local_urls": true, "allow_eval": false}"#).unwrap();
    e.ctl.cdp().page(&session, "Page.navigate", json!({ "url": "chrome://version" })).await.map_err(|x| x.to_string())?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    ensure(target_url(&e, &t).await.starts_with("chrome://"), format!("allow_local_urls should leave the tab at chrome://, it is at {}", target_url(&e, &t).await))?;
    Ok("the page's own blob: document and blob: popup work with allow_eval off; a tab at a refused address (chrome:// with allow_local_urls off) is sent back and reported, left alone when allowed".into())
}

/// 에이전트의 탭이 연 탭(`target=_blank`, `window.open`)은 같은 작업공간의 에이전트 탭이고, 작업공간을 닫으면 함께 닫힌다
async fn popups_belong_to_the_workspace(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "links.html").await?;
    let s = e.snapshot(&t).await?;
    let known = |e: &Env| -> std::collections::HashSet<String> { e.ctl.list_tabs().into_iter().map(|x| x.id).collect() };
    let mut popups = Vec::new();
    for target in [ref_of(&s, "link \"Open in new tab\"")?, ref_of(&s, "button \"Open window\"")?] {
        let before = known(&e);
        e.call("page.click", json!({ "tab": t, "ref": target })).await?;
        let t0 = Instant::now();
        let mut fresh = None;
        while fresh.is_none() && t0.elapsed() < Duration::from_secs(8) {
            fresh = e.ctl.list_tabs().into_iter().find(|x| !before.contains(&x.id) && !popups.contains(&x.id)).map(|x| x.id);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        popups.push(fresh.ok_or("no popup tab appeared")?);
    }
    // 장부에 올라가는 데는 한 번의 호출이면 된다
    let list = e.call("tabs.list", json!({})).await?;
    for id in &popups {
        let row = list["tabs"].as_array().unwrap().iter().find(|x| x["id"] == id.as_str()).cloned().ok_or("popup not listed")?;
        ensure(row["agent"] == true && row["workspace"] == "w", format!("popup row {row}"))?;
    }
    // 팝업은 에이전트가 조작할 수 있다(로그인 팝업 등)
    e.call("page.snapshot", json!({ "tab": popups[0] })).await?;
    e.call("page.goto", json!({ "tab": popups[0], "url": e.fx.url("page2.html") })).await?;
    let closed = e.call("workspace.close", json!({ "name": "w" })).await?;
    ensure(closed["closed_tabs"].as_u64().unwrap_or(0) >= 3, format!("{closed}"))?;
    ensure(popups.iter().all(|id| e.view(id).is_none()), "a popup survived workspace.close")?;
    Ok("target=_blank and window.open tabs are agent tabs in the same workspace, controllable, and closed with it".into())
}

struct FakeHost {
    ctl: Controller,
    made: Arc<std::sync::Mutex<Vec<String>>>,
    /// 숨김 창 예약을 창이 가져갔다고 답하는가(false면 앱이 그 창을 숨기지 못한 경우를 흉내 낸다).
    claims: bool,
    /// 사용자 창에 들어 있다고 답할 탭(사용자가 자기 창으로 끌어 옮긴 탭을 흉내 낸다).
    in_user_windows: Arc<std::sync::Mutex<Vec<String>>>,
}

impl tabripple_agent::TabHost for FakeHost {
    fn new_tab_beside(&self, opener: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
        let (cdp, made, opener) = (self.ctl.cdp().clone(), self.made.clone(), opener.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            // 크롬의 "새 탭" 명령처럼 연 탭과 같은 프로필(브라우저 문맥)에 연다
            let ctx = cdp.browser("Target.getTargetInfo", json!({ "targetId": opener })).await.ok().and_then(|r| r.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from));
            let mut params = json!({ "url": "about:blank" });
            if let Some(c) = ctx {
                params["browserContextId"] = json!(c);
            }
            match cdp.browser("Target.createTarget", params).await {
                Ok(r) => {
                    let id = r["targetId"].as_str().unwrap_or("").to_string();
                    made.lock().unwrap().push(id.clone());
                    done(Ok(id));
                }
                Err(x) => done(Err(x.to_string())),
            }
        });
    }

    fn reserve_hidden_window(&self, _workspace: &str, _instance: &str) -> Option<tabripple_agent::HiddenReservation> {
        Some(tabripple_agent::HiddenReservation { token: 1, url: tabripple_agent::hidden_window_url(1) })
    }

    fn finish_hidden_window(&self, _token: u64) -> bool {
        self.claims
    }

    fn tabs_in_user_windows(&self, targets: Vec<String>, done: Box<dyn FnOnce(Vec<String>) + Send>) {
        let inside = self.in_user_windows.lock().unwrap().clone();
        done(targets.into_iter().filter(|t| inside.contains(t)).collect());
    }
}

/// 사용자가 작업공간 탭을 자기 창으로 끌어 옮긴 직후(앱이 탭 끌기를 알아채기 전에) 작업공간을 끝내도 그 탭은 닫히지 않고 사용자 탭이 된다. 나머지 탭은 닫힌다.
async fn ending_a_workspace_keeps_the_tabs_the_user_took_into_their_windows(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let in_user = Arc::new(std::sync::Mutex::new(Vec::new()));
    e.agent.set_tab_host(Arc::new(FakeHost { ctl: e.ctl.clone(), made: Default::default(), claims: true, in_user_windows: in_user.clone() }));
    let a = e.open("end", "form.html").await?;
    let b = e.open("end", "page2.html").await?;
    in_user.lock().unwrap().push(b.clone());
    let closed = e.call("workspace.close", json!({ "name": "end" })).await?;
    ensure(closed["closed_tabs"] == 1 && closed["kept_user_tabs"] == 1, format!("{closed}"))?;
    ensure(wait_for(4000, || async { e.view(&a).is_none() }).await, "the workspace tab outside the user's windows stayed open")?;
    ensure(e.view(&b).is_some(), "the tab in the user's window was closed")?;
    ensure(!e.agent.is_agent_tab(&b) && e.agent.workspace_of_tab(&b).is_none(), "the kept tab is still an agent tab")?;
    let list = e.call("workspace.list", json!({})).await?;
    ensure(list["workspaces"].as_array().is_none_or(|w| w.is_empty()), format!("{list}"))?;
    // 격리된 작업공간: 남긴 탭이 그 문맥을 쓰므로 문맥을 버리지 않는다(버리면 그 탭이 닫힌다)
    e.settings(r#"{"isolate_workspaces": true}"#);
    let c = e.open("endiso", "form.html").await?;
    let d = e.open("endiso", "page2.html").await?;
    in_user.lock().unwrap().push(d.clone());
    let closed = e.call("workspace.close", json!({ "name": "endiso" })).await?;
    ensure(closed["closed_tabs"] == 1 && closed["kept_user_tabs"] == 1 && closed["context_disposed"] == false, format!("{closed}"))?;
    ensure(wait_for(4000, || async { e.view(&c).is_none() }).await, "the isolated workspace tab outside the user's windows stayed open")?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    ensure(e.view(&d).is_some(), "the kept tab of the isolated workspace was closed with its context")?;
    Ok("workspace.close closed the workspace tab and kept the one in a user window as a user tab (isolated: its context stays for it)".into())
}

/// 같은 작업공간의 미리보기를 새로 켠 뒤 앞선 미리보기가 늦게 멈춰도 새 미리보기는 계속 화면을 받는다: 앞선 것이 같은 탭의 화면 받기를 끄지 않는다.
async fn an_old_preview_stopping_late_does_not_stop_a_newer_one(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("pv", "long.html").await?;
    // 계속 다시 그리는 페이지로 만든다(화면 받기는 새로 그린 화면이 있을 때만 온다)
    e.call("page.eval", json!({ "tab": t, "expression": "setInterval(() => { document.body.style.background = 'hsl(' + (Date.now() % 360) + ',60%,60%)'; }, 40); 1" })).await?;
    // 화면(알림이 아닌 JPEG)이 5초 안에 오는가
    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<tabripple_agent::PreviewFrame>) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while let Ok(Some(f)) = tokio::time::timeout(end.saturating_duration_since(Instant::now()), rx.recv()).await {
            if !f.jpeg.is_empty() {
                return true;
            }
        }
        false
    }
    let (a, mut ra) = e.agent.start_preview("pv", 400, 300).ok_or("no preview")?;
    ensure(next(&mut ra).await, "the first preview got no frame")?;
    // 표시기에서 마우스를 옮긴 것처럼: 앞선 미리보기를 멈추자마자 같은 탭의 미리보기를 새로 켠다. 앞선 작업의 끄기가 새 켜기보다 늦게 도착할 수 있다
    drop(a);
    drop(ra);
    let (b, mut rb) = e.agent.start_preview("pv", 400, 300).ok_or("no second preview")?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    while rb.try_recv().is_ok() {}
    ensure(next(&mut rb).await, "the newer preview stopped receiving frames after the older one stopped")?;
    drop(b);
    Ok("the newer preview kept its frames after the older preview of the same tab stopped".into())
}

/// 미리보기가 계속 바뀌는 탭을 받는 동안(확인을 늦춰 둔 채) 덮는 화면처럼 더 새로운 미리보기가 같은 탭을 가져가면,
/// 앞선 미리보기는 살아 있어도 화면을 더 받지 않고, 새 미리보기는 초당 30장 안팎으로 받는다(앞선 것의 늦은 확인이 새 화면 받기에 섞이지 않는다).
async fn a_newer_preview_takes_over_a_live_one_and_the_older_one_goes_quiet(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("pt", "long.html").await?;
    e.call("page.eval", json!({ "tab": t, "expression": "setInterval(() => { document.body.style.background = 'hsl(' + (Date.now() % 360) + ',60%,60%)'; }, 16); 1" })).await?;
    async fn collect(rx: &mut tokio::sync::mpsc::UnboundedReceiver<tabripple_agent::PreviewFrame>, ms: u64) -> usize {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut n = 0;
        while let Ok(Some(f)) = tokio::time::timeout(end.saturating_duration_since(Instant::now()), rx.recv()).await {
            n += usize::from(!f.jpeg.is_empty());
        }
        n
    }
    let (a, mut ra) = e.agent.start_preview("pt", 400, 300).ok_or("no preview")?;
    ensure(collect(&mut ra, 1000).await > 0, "the first preview got no frame")?;
    let (b, mut rb) = e.agent.start_preview("pt", 400, 300).ok_or("no second preview")?;
    collect(&mut rb, 500).await;
    while ra.try_recv().is_ok() {}
    let (old, new) = tokio::join!(collect(&mut ra, 2000), collect(&mut rb, 2000));
    let fps = new as f64 / 2.0;
    ensure(old == 0, format!("the older preview still got {old} frames after the newer one took the tab"))?;
    ensure(fps >= 5.0 && fps <= 36.0, format!("{fps} frames/s for the newer preview (want live but at most about 30)"))?;
    drop((a, b));
    Ok(format!("older preview: 0 frames after the takeover; newer: {fps:.1} frames/s"))
}

/// 멈춘 채로 시작한 미리보기는 페이지가 계속 바뀌어도 화면을 받지 않고(보던 탭은 따라간다), 켜면 곧바로 지금 화면을 받는다.
async fn a_preview_started_paused_takes_nothing_until_resumed(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("pp", "long.html").await?;
    e.call("page.eval", json!({ "tab": t, "expression": "setInterval(() => { document.body.style.background = 'hsl(' + (Date.now() % 360) + ',60%,60%)'; }, 16); 1" })).await?;
    async fn collect(rx: &mut tokio::sync::mpsc::UnboundedReceiver<tabripple_agent::PreviewFrame>, ms: u64) -> (usize, bool) {
        let end = Instant::now() + Duration::from_millis(ms);
        let (mut frames, mut switched) = (0, false);
        while let Ok(Some(f)) = tokio::time::timeout(end.saturating_duration_since(Instant::now()), rx.recv()).await {
            frames += usize::from(!f.jpeg.is_empty());
            switched |= f.is_switch();
        }
        (frames, switched)
    }
    let (h, mut rx) = e.agent.start_preview_with("pp", 400, 300, true).ok_or("no preview")?;
    let (paused, switched) = collect(&mut rx, 1500).await;
    ensure(paused == 0, format!("{paused} frames arrived from a preview started paused"))?;
    ensure(switched, "the paused preview did not pick the tab to show")?;
    let resumed_at = Instant::now();
    h.set_paused(false);
    let first = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(f) = rx.recv().await {
            if !f.jpeg.is_empty() {
                return Some(f.at);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
    .map(|a| a.saturating_duration_since(resumed_at).as_millis());
    ensure(first.is_some(), "no frame after resuming a preview started paused")?;
    drop(h);
    Ok(format!("0 frames while started paused; the first frame {} ms after resuming", first.unwrap_or(0)))
}

/// 계속 바뀌는 페이지의 미리보기는 초당 30장 안팎으로만 오고, 움직임이 멎으면 멎은 화면이 한 장 더 온다(확인을 늦춘 사이 크로미움이 버린 마지막 모습이 남지 않게).
/// 멈춘(`set_paused`) 동안은 화면이 오지 않고, 다시 켜면 그사이 바뀐 뒤 변하지 않는 페이지라도 지금 화면이 곧바로 온다.
async fn the_preview_is_paced_settles_with_a_last_frame_and_pauses(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("pc", "long.html").await?;
    let (h, mut rx) = e.agent.start_preview("pc", 400, 300).ok_or("no preview")?;
    // 받은 화면(JPEG)의 도착 시각을 `ms` 동안 모은다
    async fn collect(rx: &mut tokio::sync::mpsc::UnboundedReceiver<tabripple_agent::PreviewFrame>, ms: u64) -> Vec<Instant> {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut out = Vec::new();
        while let Ok(Some(f)) = tokio::time::timeout(end.saturating_duration_since(Instant::now()), rx.recv()).await {
            if !f.jpeg.is_empty() {
                out.push(f.at);
            }
        }
        out
    }
    collect(&mut rx, 1000).await;
    // 1. 16ms마다 다시 그리는 페이지: 2초 동안 받은 수
    e.call("page.eval", json!({ "tab": t, "expression": "window.__spin = setInterval(() => { document.body.style.background = 'hsl(' + (Date.now() % 360) + ',60%,60%)'; }, 16); 1" })).await?;
    collect(&mut rx, 500).await;
    let busy = collect(&mut rx, 2000).await;
    let fps = busy.len() as f64 / 2.0;
    ensure(fps >= 5.0 && fps <= 36.0, format!("{fps} frames/s while the page redraws every 16 ms (want live but at most about 30)"))?;
    // 2. 멈추면 멎은 화면이 한 장 더 온다: 마지막으로 그린 화면 뒤 0.2초가 지나서 오는 화면은 다시 시작하며 받은 그것이다
    e.call("page.eval", json!({ "tab": t, "expression": "clearInterval(window.__spin); document.body.style.background = 'rgb(10,20,30)'; 1" })).await?;
    let stopped = Instant::now();
    let after = collect(&mut rx, 2000).await;
    ensure(after.iter().any(|a| a.saturating_duration_since(stopped) >= Duration::from_millis(200)), format!("no settle frame after the motion stopped (frames at {:?} ms)", after.iter().map(|a| a.saturating_duration_since(stopped).as_millis()).collect::<Vec<_>>()))?;
    // 3. 멈춘 동안은 페이지가 바뀌어도 화면이 오지 않는다(멈추기 전에 이미 오던 화면은 봐준다)
    h.set_paused(true);
    e.call("page.eval", json!({ "tab": t, "expression": "window.__spin = setInterval(() => { document.body.style.background = 'hsl(' + (Date.now() % 360) + ',60%,60%)'; }, 16); 1" })).await?;
    collect(&mut rx, 300).await;
    let paused = collect(&mut rx, 1500).await;
    ensure(paused.is_empty(), format!("{} frames arrived while paused", paused.len()))?;
    // 4. 멈춘 사이 바뀌고 멎은 페이지: 다시 켜면 곧바로 지금 화면이 온다
    e.call("page.eval", json!({ "tab": t, "expression": "clearInterval(window.__spin); document.body.style.background = 'rgb(200,30,30)'; 1" })).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let resumed_at = Instant::now();
    h.set_paused(false);
    let resumed = collect(&mut rx, 2000).await;
    let first = resumed.first().map(|a| a.saturating_duration_since(resumed_at).as_millis());
    ensure(first.is_some_and(|ms| ms < 1500), format!("no frame of the still page after resuming (first after {first:?} ms)"))?;
    drop(h);
    Ok(format!("{fps:.1} frames/s on a page redrawing at 60 Hz; a settle frame after it stopped; nothing while paused; the current screen {} ms after resuming", first.unwrap_or(0)))
}

/// 미리보기가 보던 탭이 닫히면 같은 작업공간의 다음 탭으로 옮겨 갔다고 알리고(닫힌 탭의 화면을 계속 보이지 않게), 보여 줄 탭이 하나도 없으면 그렇다고 알린다.
async fn the_preview_moves_on_from_a_closed_tab_and_says_when_nothing_is_left(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let a = e.open("pz", "long.html").await?;
    let b = e.open("pz", "page2.html").await?;
    let (h, mut rx) = e.agent.start_preview("pz", 400, 300).ok_or("no preview")?;
    // 처음 고른 탭(옮겼다는 알림)과 그 화면
    let first = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.ok().flatten().ok_or("no first notice")?;
    ensure(first.is_switch() && (first.tab == a || first.tab == b), format!("first notice: tab {:?}, {} bytes", first.tab, first.jpeg.len()))?;
    let (shown, other) = if first.tab == a { (a.clone(), b.clone()) } else { (b.clone(), a.clone()) };
    e.call("tabs.close", json!({ "tab": shown })).await?;
    let mut moved = false;
    let end = Instant::now() + Duration::from_secs(6);
    while Instant::now() < end && !moved {
        if let Ok(Some(f)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            moved = f.is_switch() && f.tab == other;
        }
    }
    ensure(moved, "the preview did not move on to the other tab after the shown one closed")?;
    e.call("tabs.close", json!({ "tab": other })).await?;
    let mut nothing = false;
    let end = Instant::now() + Duration::from_secs(6);
    while Instant::now() < end && !nothing {
        if let Ok(Some(f)) = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            nothing = f.is_nothing();
        }
    }
    ensure(nothing, "the preview never said that nothing is left to show")?;
    drop(h);
    Ok("closed shown tab -> moved to the other tab; last tab closed -> 'nothing to show'".into())
}

/// 앱이 새 작업공간 창을 숨기지 못했으면(예약을 가져간 창이 없다) 만들기는 실패하고 그 창의 탭은 닫힌다: 숨지 않았을 수 있는 창도, 아무도 모르는 숨은 창도 남지 않는다.
async fn a_workspace_window_that_could_not_be_hidden_is_closed(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, None).await;
    e.agent.set_tab_host(Arc::new(FakeHost { ctl: e.ctl.clone(), made: Default::default(), claims: false, in_user_windows: Default::default() }));
    let r = e.call("workspace.create", json!({ "name": "nohide" })).await;
    ensure(r.is_err(), format!("creation succeeded although the window was not hidden: {r:?}"))?;
    let marker = tabripple_agent::hidden_window_url(1);
    ensure(wait_for(5000, || async { !e.ctl.list_tabs().iter().any(|t| t.url == marker) }).await, "the tab of the window that was not hidden stayed open")?;
    let list = e.call("workspace.list", json!({})).await?;
    ensure(list["workspaces"].as_array().is_none_or(|a| a.is_empty()), format!("{list}"))?;
    Ok("an unclaimed workspace window fails the creation and its tab is closed".into())
}

/// 같은 작업공간에 동시에 여는 호출들은 서로 다른 탭을 받고, 그 사이에 사용자가 연 탭을 가로채지 않는다(앱이 알려 준 정확한 id만 쓴다)
/// 작업공간의 탭과 그 탭이 연 팝업은 세션 파일에 들어가지 않는다(앱을 다시 켜면 작업공간 창이 사용자 창으로 되살아나던 문제). 사용자 창에 연 탭은 남는다.
async fn workspace_tabs_stay_out_of_the_session(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |s| s.restore_session = true, Some(r#"{"share_user_profile": true}"#)).await;
    e.ctl.restore_session().await;
    let saved = |e: &Env| -> Vec<String> {
        let path = e.dir.parent().unwrap().join("session.json");
        let v: Value = tabripple_core::session::load(&e.ctl.vault(), &path).and_then(|s| serde_json::to_value(s).ok()).unwrap_or(Value::Null);
        v["windows"].as_array().into_iter().flatten().flat_map(|w| w["tabs"].as_array().cloned().unwrap_or_default()).filter_map(|t| t["url"].as_str().map(String::from)).collect()
    };
    let t = e.open("w", "links.html").await?;
    let s = e.snapshot(&t).await?;
    let before: std::collections::HashSet<String> = e.ctl.list_tabs().into_iter().map(|x| x.id).collect();
    e.call("page.click", json!({ "tab": t, "ref": ref_of(&s, "link \"Open in new tab\"")? })).await?;
    ensure(wait_for(8000, || async { e.ctl.list_tabs().iter().any(|x| !before.contains(&x.id) && x.url.contains("page2.html")) }).await, "no popup tab appeared")?;
    // 사용자 창에 연 에이전트 탭은 사용자 창에 남는다
    e.call("tabs.open", json!({ "url": e.fx.url("result.html"), "user_window": true })).await?;
    let user_url = e.fx.url("result.html");
    ensure(wait_for(8000, || async { saved(&e).contains(&user_url) }).await, format!("session not saved: {:?}", saved(&e)))?;
    let urls = saved(&e);
    ensure(!urls.iter().any(|u| u.contains("links.html") || u.contains("page2.html")), format!("workspace tabs were saved: {urls:?}"))?;
    // 격리 작업공간(DevTools가 만든 브라우저 문맥)의 탭도 세션에 들지 않는다: 코어가 기본 프로필 밖의 탭으로 본다
    e.settings(r#"{"isolate_workspaces": true}"#);
    let iso = e.open("iso", "form.html").await?;
    ensure(e.ctl.is_private_tab(&iso), "core did not treat an isolated workspace tab as private")?;
    e.ctl.sweep().await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let urls = saved(&e);
    ensure(!urls.iter().any(|u| u.contains("form.html")), format!("an isolated workspace tab was saved: {urls:?}"))?;
    e.ctl.begin_shutdown();
    let urls = saved(&e);
    ensure(urls == [user_url.clone()], format!("final save: {urls:?}"))?;
    Ok("workspace tab and its popup (shared profile) and an isolated workspace tab stayed out of the periodic and final save; the user-window tab stayed".into())
}

async fn concurrent_opens_get_their_own_tabs(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"read_user_tabs": true}"#)).await;
    let made = Arc::new(std::sync::Mutex::new(Vec::new()));
    e.agent.set_tab_host(Arc::new(FakeHost { ctl: e.ctl.clone(), made: made.clone(), claims: true, in_user_windows: Default::default() }));
    e.call("workspace.create", json!({ "name": "w" })).await?;
    let open = |path: &'static str| {
        let (agent, url) = (e.agent.clone(), e.fx.url(path));
        async move { agent.call("tabs.open", json!({ "url": url, "workspace": "w" })).await.map(|v| v["tab"].as_str().unwrap_or("").to_string()).map_err(|x| x.message) }
    };
    let user_opens = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        e.ctl.open(&e.fx.url("long.html"), false).await.map_err(|x| x.to_string())
    };
    let (a, b, c, d, user) = tokio::join!(open("form.html"), open("page2.html"), open("long.html"), open("result.html"), user_opens);
    let ids = [a?, b?, c?, d?];
    let user = user?;
    let distinct: std::collections::HashSet<&String> = ids.iter().collect();
    ensure(distinct.len() == 4, format!("two calls got the same tab: {ids:?}"))?;
    ensure(!ids.contains(&user), "an agent call adopted the tab the user opened meanwhile")?;
    let made = made.lock().unwrap().clone();
    ensure(made.len() == 3 && made.iter().all(|m| ids.contains(m)), format!("host made {made:?}, calls got {ids:?}"))?;
    // 각 탭은 자기가 연 페이지를 보여 준다(서로의 탭에 덮어쓰지 않았다)
    let titles: std::collections::HashSet<String> = futures_titles(&e, &ids).await;
    ensure(titles.len() == 4, format!("titles {titles:?}"))?;
    let list = e.call("tabs.list", json!({})).await?;
    let row = list["tabs"].as_array().unwrap().iter().find(|x| x["id"] == user.as_str()).cloned().ok_or("user tab not listed")?;
    ensure(row["agent"] == false, format!("{row}"))?;
    Ok("4 concurrent opens -> 4 distinct tabs, 3 created via the host with their exact ids; the user's tab stayed the user's".into())
}

async fn futures_titles(e: &Env, ids: &[String]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for id in ids {
        out.insert(title_of(e, id).await);
    }
    out
}

/// 오류 메시지에 든 값(기다린 글자, 고른 값, 식)은 호출한 쪽에는 가고 `agent.log`에는 남지 않는다
async fn secrets_in_errors_stay_out_of_the_log(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "form.html").await?;
    let s = e.snapshot(&t).await?;
    let country = ref_of(&s, "combobox \"Country\"")?;
    let wait = e.fail("page.wait", json!({ "tab": t, "for": "text", "value": "wait-secret-4411", "timeout_ms": 300 })).await?;
    ensure(wait.0 == "timeout" && wait.1.contains("wait-secret-4411"), format!("the caller should see the value: {wait:?}"))?;
    let sel = e.fail("page.select", json!({ "tab": t, "ref": country, "value": "select-secret-7788" })).await?;
    ensure(sel.1.contains("select-secret-7788"), format!("{sel:?}"))?;
    std::fs::write(e.dir.join("agent.json"), r#"{"allow_eval": true}"#).unwrap();
    let ev = e.fail("page.eval", json!({ "tab": t, "expression": "throw new Error('eval-secret-9922')" })).await?;
    ensure(ev.1.contains("eval-secret-9922"), format!("{ev:?}"))?;
    let bad = e.fail("page.wait", json!({ "tab": t, "for": "selector", "value": "##bad-secret-3355", "timeout_ms": 300 })).await?;
    ensure(bad.1.contains("bad-secret-3355"), format!("{bad:?}"))?;
    let log = e.agent.read_log().join("\n");
    for secret in ["wait-secret-4411", "select-secret-7788", "eval-secret-9922", "bad-secret-3355"] {
        ensure(!log.contains(secret), format!("{secret} leaked into agent.log"))?;
    }
    ensure(log.contains("timed out after 300 ms waiting for text"), "the timeout itself should still be logged")?;
    Ok("wait/select/eval/selector errors: full text to the caller, no requested value in agent.log".into())
}

// ---- 가벼운 읽기(web.read) ----

/// 이 시험 실행 파일을 만든 빌드 폴더. 실행 파일은 `<빌드 폴더>/<프로필>/deps/integration-…`에 있으므로 거기서 두 단계 위다.
/// 저장소 위치로 짐작하지 않는다: 빌드 폴더는 CARGO_TARGET_DIR이나 `.cargo/config.toml`로 정해지고, worktree에서는 저장소 밖(원본의 desktop/target)일 수 있다.
fn target_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    exe.ancestors().nth(3).map(PathBuf::from).ok_or_else(|| format!("no build folder above {}", exe.display()))
}

/// 시험이 쓰는 헬퍼 실행 파일 위치(이 시험과 같은 빌드 폴더의 디버그 빌드).
fn helper_bin() -> Result<PathBuf, String> {
    Ok(target_dir()?.join("debug/tabripple-light"))
}

/// 헬퍼 실행 파일을 이 체크아웃의 소스로 한 번 빌드한다(바뀐 게 없으면 cargo가 바로 끝낸다). 환경 변수로 에이전트에 알린다.
/// 빌드 폴더를 여러 체크아웃이 함께 쓰므로, 파일이 있다는 것만으로는 이 체크아웃의 헬퍼라는 보장이 없어 매번 cargo에 맡긴다.
fn ensure_helper() -> Result<(), String> {
    static READY: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    READY
        .get_or_init(|| {
            let light = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../light");
            let (target, bin) = (target_dir()?, helper_bin()?);
            let st = std::process::Command::new("cargo")
                .args(["build", "-p", "tabripple-light", "--manifest-path"])
                .arg(light.join("Cargo.toml"))
                .arg("--target-dir")
                .arg(&target)
                .status()
                .map_err(|e| e.to_string())?;
            if !st.success() || !bin.is_file() {
                return Err(format!("could not build the light helper into {}", bin.display()));
            }
            // 이 프로세스의 환경 변수는 시험 시작 때 한 번만 바꾼다
            unsafe { std::env::set_var(tabripple_agent::light::HELPER_ENV, bin.canonicalize().map_err(|e| e.to_string())?) };
            Ok(())
        })
        .clone()
}

/// 받은 요청의 Cookie·User-Agent 헤더를 본문에 되돌려 주는 작은 서버.
fn echo_server() -> u16 {
    use std::io::{BufRead, BufReader, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first = String::new();
                if r.read_line(&mut first).unwrap_or(0) == 0 {
                    return;
                }
                let (mut cookie, mut ua) = (String::new(), String::new());
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                    let low = h.to_ascii_lowercase();
                    if low.starts_with("cookie:") {
                        cookie = h[7..].trim().to_string();
                    } else if low.starts_with("user-agent:") {
                        ua = h[11..].trim().to_string();
                    }
                }
                let body = format!("<!doctype html><title>echo</title><h1>Echo page</h1><p>cookie=[{cookie}]</p><p>agent=[{ua}] and enough words to be readable text.</p>");
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body.as_bytes());
            });
        }
    });
    port
}

async fn web_read_reads_without_a_tab(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::new(fx).await;
    let before = e.ctl.list_tabs().len();
    let t0 = Instant::now();
    let r = e.call("web.read", json!({ "url": e.fx.url("light-article.html"), "snapshot": true })).await?;
    let ms = t0.elapsed().as_millis();
    ensure(r["engine"] == "light", format!("{r}"))?;
    let text = r["text"].as_str().unwrap_or("");
    ensure(text.contains("Plain reading page") && text.contains("script says 42"), format!("text: {text}"))?;
    ensure(r["title"] == "Light article" && r["status"] == 200, format!("{r}"))?;
    let links = r["links"].as_array().cloned().unwrap_or_default();
    ensure(links.len() == 1 && links[0]["href"] == e.fx.url("page2.html") && links[0]["text"] == "relative link", format!("links {links:?}"))?;
    ensure(r["snapshot"].as_str().is_some_and(|s| s.contains("heading \"Plain reading page\"") && s.contains("link \"relative link\"")), format!("{}", r["snapshot"]))?;
    ensure(r.get("needs_tab").is_none() && r.get("hints").is_none(), format!("{r}"))?;
    ensure(e.ctl.list_tabs().len() == before, "web.read opened a tab")?;
    // max_chars
    let short = e.call("web.read", json!({ "url": e.fx.url("light-article.html"), "max_chars": 12 })).await?;
    ensure(short["text"].as_str().map(|t| t.chars().count()) == Some(12) && short["truncated"] == true, format!("{short}"))?;
    ensure(short["next_offset"] == 12 && short["offset"] == 0, format!("a cut web_read must say where to read on: {short}"))?;
    // 이어 읽기: offset부터 돌려준다. 이어 붙이면 처음부터 한 번에 읽은 글과 같다
    let rest = e.call("web.read", json!({ "url": e.fx.url("light-article.html"), "offset": 12 })).await?;
    let joined = format!("{}{}", short["text"].as_str().unwrap_or(""), rest["text"].as_str().unwrap_or(""));
    ensure(joined == text && rest["offset"] == 12 && rest["truncated"] == false && rest["next_offset"].is_null(), format!("continued text differs: {rest}"))?;
    // 본문 영역(<main>)의 시작을 알린다: 순서는 그대로이고, 그 자리부터 읽으면 앞의 사이트 메뉴를 건너뛴다
    let nav = e.call("web.read", json!({ "url": e.fx.url("light-main.html") })).await?;
    let m = nav["main_offset"].as_u64().ok_or(format!("no main_offset: {nav}"))?;
    ensure(nav["text"].as_str().unwrap_or("").starts_with("Main page"), format!("document order changed: {}", nav["text"]))?;
    ensure(tabripple_agent::render::render("web.read", &nav).contains(&format!("skip the site navigation with offset={m}]")), "the hint is not printed")?;
    let main = e.call("web.read", json!({ "url": e.fx.url("light-main.html"), "offset": m })).await?;
    ensure(main["text"].as_str().unwrap_or("").starts_with("Article heading\n\nThe article body starts here"), format!("from main_offset: {}", main["text"]))?;
    // 같은 주소를 크로미움 탭으로 읽은 글과 비교한다
    let tab = e.open("cmp", "light-article.html").await?;
    let chromium = e.read_text(&tab).await?;
    ensure(chromium.contains("script says 42") && text.contains("Plain reading page"), "quality comparison")?;
    Ok(format!("engine=light in {ms} ms, no tab opened; text {} chars (chromium {} chars)", text.chars().count(), chromium.chars().count()))
}

async fn web_read_follows_the_open_url_policy(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::strict(fx).await;
    for bad in ["file:///etc/hosts", "javascript:alert(1)", "data:text/html,x", "chrome://settings", "example.com"] {
        let (kind, msg) = e.fail("web.read", json!({ "url": bad })).await?;
        ensure(kind == "denied" || kind == "invalid", format!("{bad}: {kind} {msg}"))?;
    }
    // 로컬 주소를 풀어도 헬퍼는 http(s)만 읽는다
    let local = Env::with(fx, |_| {}, Some(r#"{"allow_local_urls": true}"#)).await;
    let (kind, msg) = local.fail("web.read", json!({ "url": "file:///etc/hosts" })).await?;
    ensure(kind == "invalid" && msg.contains("http(s)"), format!("{kind} {msg}"))?;
    // 정책 밖 주소가 있어도 fallback이 우회로가 되지 않는다
    let (kind, _) = e.fail("web.read", json!({ "url": "file:///etc/hosts", "fallback": true })).await?;
    ensure(kind == "denied", format!("fallback bypassed the policy: {kind}"))?;
    Ok("file/javascript/data/chrome refused (also with fallback); allow_local_urls still not readable by the light engine".into())
}

async fn web_read_sends_only_this_sites_cookies(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::new(fx).await;
    let port = echo_server();
    // 브라우저(크로미움)의 쿠키 항아리: 127.0.0.1용(HttpOnly), localhost용(다른 사이트), 경로가 다른 쿠키
    e.ctl
        .cdp()
        .browser(
            "Storage.setCookies",
            json!({ "cookies": [
                { "name": "sid", "value": "alpha-session", "domain": "127.0.0.1", "path": "/", "httpOnly": true },
                { "name": "theirs", "value": "must-not-leak", "domain": "localhost", "path": "/" },
                { "name": "elsewhere", "value": "wrong-path", "domain": "127.0.0.1", "path": "/admin" },
            ] }),
        )
        .await
        .map_err(|x| x.to_string())?;
    let url = format!("http://127.0.0.1:{port}/echo");
    // 기본: 이 주소에 갈 사용자의 쿠키만 싣는다(다른 사이트·다른 경로의 쿠키는 빠진다)
    let r = e.call("web.read", json!({ "url": url })).await?;
    let text = r["text"].as_str().unwrap_or("");
    ensure(text.contains("sid=alpha-session"), format!("login cookie missing by default: {text}"))?;
    ensure(!text.contains("must-not-leak") && !text.contains("wrong-path"), format!("another site's or path's cookie leaked: {text}"))?;
    ensure(r["cookies_used"] == 1, format!("{r}"))?;
    // isolate_workspaces: 로그인 허용 사이트가 없으면 쿠키를 하나도 싣지 않고 그렇다고 알린다. 허용하면 그 사이트의 쿠키만
    e.settings(r#"{"isolate_workspaces": true}"#);
    let none = e.call("web.read", json!({ "url": url })).await?;
    ensure(none["text"].as_str().is_some_and(|t| t.contains("cookie=[]")), format!("cookies sent without login_sites while isolated: {none}"))?;
    ensure(none["notice"].to_string().contains("login_sites"), format!("{none}"))?;
    e.settings(r#"{"isolate_workspaces": true, "login_sites": ["127.0.0.1"]}"#);
    let granted = e.call("web.read", json!({ "url": url })).await?;
    let gtext = granted["text"].as_str().unwrap_or("");
    ensure(gtext.contains("sid=alpha-session") && !gtext.contains("must-not-leak") && granted["cookies_used"] == 1, format!("isolated + login_sites: {granted}"))?;
    e.settings("{}");
    // 요청한 쪽에 쿠키 값이 되돌아오는 곳은 페이지가 에코한 본문뿐이다. 기록에는 값이 없다
    let anon = e.call("web.read", json!({ "url": url, "cookies": false })).await?;
    ensure(anon["text"].as_str().is_some_and(|t| t.contains("cookie=[]")), format!("{anon}"))?;
    // 사용자 에이전트는 가벼운 엔진 이름이고 Chrome이 아니다
    ensure(text.contains("TabRippleLight") && !text.contains("Chrome"), format!("{text}"))?;
    let log = e.agent.read_log().join("\n");
    ensure(!log.contains("alpha-session") && !log.contains("must-not-leak"), "cookie values reached agent.log")?;
    ensure(log.contains("\"web.read\""), "web.read was not logged")?;
    Ok("default: only the 127.0.0.1 / path-matching cookie was sent; isolate_workspaces: none without login_sites, that site's with it; cookies=false sends none; values not logged".into())
}

async fn web_read_says_when_it_cannot_and_falls_back_only_on_request(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::new(fx).await;
    let before = e.ctl.list_tabs().len();
    // 자바스크립트 앱 껍데기: 알리고 open을 권한다. 탭은 열지 않는다
    let r = e.call("web.read", json!({ "url": e.fx.url("light-shell.html") })).await?;
    ensure(r["engine"] == "light" && r["needs_tab"] == true && r["suggestion"].as_str().is_some_and(|s| s.contains("open")), format!("{r}"))?;
    ensure(e.ctl.list_tabs().len() == before, "a tab was opened silently")?;
    // 닫힌 포트: 실패하고 open을 권한다
    let dead = { let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().port() };
    let (kind, msg) = e.fail("web.read", json!({ "url": format!("http://127.0.0.1:{dead}/x"), "timeout_ms": 5000 })).await?;
    ensure(kind == "failed" && msg.contains("open"), format!("{kind}: {msg}"))?;
    ensure(e.ctl.list_tabs().len() == before, "a tab was opened silently after a failure")?;
    // fallback=true: 작업공간 탭으로 바꿔 읽고 그렇다고 표시한다
    let f = e.call("web.read", json!({ "url": e.fx.url("light-shell.html"), "fallback": true, "workspace": "fb" })).await?;
    ensure(f["engine"] == "chromium-tab" && f["fallback_reason"].as_str().is_some_and(|s| s.contains("readable text") || s.contains("app shell")) && f["tab"].is_string(), format!("{f}"))?;
    ensure(e.ctl.list_tabs().len() == before + 1, "fallback should have opened exactly one workspace tab")?;
    // 헬퍼를 못 찾으면 unavailable
    unsafe { std::env::set_var(tabripple_agent::light::HELPER_ENV, "/nonexistent/tabripple-light") };
    let (kind, msg) = e.fail("web.read", json!({ "url": e.fx.url("light-article.html") })).await?;
    ensure_helper_restore()?;
    ensure(kind == "unavailable" && msg.contains("not installed"), format!("{kind}: {msg}"))?;
    Ok("needs_tab + suggestion, failure suggests open, no silent tab; fallback opens one tab and says so; missing helper is `unavailable`".into())
}

/// `web_read`의 `fallback` 탭이 응답 머리를 늦게 보내는 서버로 이동해 기한 안에 끝나지 않아도, 아직 빈 탭(about:blank)의 빈 글을 성공으로 돌려주지 않는다.
/// 진짜 문서가 오기를 web_read의 기한(`timeout_ms`)까지 기다려 읽고, 그 안에 오지 않으면 `timeout`이다.
/// (예전에는 탭 열기의 15초 기한이 지나면 곧바로 읽어 `engine: chromium-tab`, 빈 글로 성공했다.)
async fn web_read_fallback_waits_for_the_real_document(fx: &Arc<Fixtures>) -> Res {
    use std::io::{BufRead, BufReader, Write};
    ensure_helper()?;
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|x| x.to_string())?;
    let port = l.local_addr().map_err(|x| x.to_string())?.port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (mut line, mut head) = (String::new(), String::new());
                while r.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                    head.push_str(&line);
                    line.clear();
                }
                // 가벼운 엔진에는 글 없는 문서를 곧바로 준다(그래서 fallback으로 탭을 연다).
                // 브라우저에는 응답 머리와 문서 앞부분(제목)을 곧바로 보내 문서가 바뀌게 하고, 본문은 `ms`만큼 늦게 보낸다: 그동안 탭에는 글 없는 문서가 있다
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<!doctype html><title>Slow page</title>");
                let _ = s.flush();
                if !(head.contains("TabRippleLight") || head.starts_with("GET /favicon")) {
                    let ms = head.split_once("ms=").and_then(|(_, r)| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|n| n.parse().ok()).unwrap_or(0);
                    std::thread::sleep(Duration::from_millis(ms));
                    let _ = write!(s, "<p>The slow document finally arrived.</p>");
                }
            });
        }
    });
    let e = Env::new(fx).await;
    // 탭 열기의 이동 기한(15초)보다 늦게 오는 문서: web_read의 기한(기본 20초) 안이므로 기다려 읽는다
    let t0 = Instant::now();
    let r = e.call("web.read", json!({ "url": format!("http://127.0.0.1:{port}/slow?ms=17000"), "fallback": true, "workspace": "slowfb" })).await?;
    ensure(
        r["engine"] == "chromium-tab" && r["text"].as_str().is_some_and(|t| t.contains("finally arrived")),
        format!("the fallback answered before the document came (after {} ms): {r}", t0.elapsed().as_millis()),
    )?;
    // web_read의 기한 안에 오지 않으면 빈 글로 성공하지 않고 timeout이다
    let t1 = Instant::now();
    let (kind, msg) = e.fail("web.read", json!({ "url": format!("http://127.0.0.1:{port}/slow?ms=8000"), "fallback": true, "workspace": "slowfb", "timeout_ms": 2000 })).await?;
    let took = t1.elapsed().as_millis();
    ensure(kind == "timeout" && took < 6000, format!("a fallback past its deadline: {kind} after {took} ms: {msg}"))?;
    Ok(format!("a document slower than the tab's 15 s navigation deadline was read after {} ms; past timeout_ms the fallback timed out after {took} ms", t0.elapsed().as_millis() - took))
}

/// `web_read`의 `timeout_ms`는 호출 전체의 기한이다: 가벼운 엔진이 쓴 시간을 fallback 탭이 새로 받지 않는다.
/// 가벼운 엔진이 늦게 빈 문서를 주거나 답을 받지 못하고, 탭의 문서도 늦으면, 탭을 연 채 처음부터 센 기한에 `timeout`이고 그 탭을 알린다.
async fn web_read_timeout_covers_the_whole_call(fx: &Arc<Fixtures>) -> Res {
    use std::io::{BufRead, BufReader, Write};
    ensure_helper()?;
    let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|x| x.to_string())?;
    let port = l.local_addr().map_err(|x| x.to_string())?.port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (mut line, mut head) = (String::new(), String::new());
                while r.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                    head.push_str(&line);
                    line.clear();
                }
                let arg = |k: &str| head.split_once(&format!("{k}=")).and_then(|(_, r)| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|n| n.parse().ok()).unwrap_or(0);
                // 가벼운 엔진에는 `light` ms 뒤에 글 없는 문서를 준다(그래서 fallback으로 탭을 연다).
                // 브라우저에는 응답 머리와 제목을 곧바로 보내고 본문은 `tab` ms 뒤에 보낸다
                if head.contains("TabRippleLight") {
                    std::thread::sleep(Duration::from_millis(arg("light")));
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<!doctype html><title>Slow</title>");
                    return;
                }
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<!doctype html><title>Slow</title>");
                let _ = s.flush();
                if !head.starts_with("GET /favicon") {
                    std::thread::sleep(Duration::from_millis(arg("tab")));
                    let _ = write!(s, "<p>The slow document finally arrived.</p>");
                }
            });
        }
    });
    let e = Env::new(fx).await;
    async fn tabs_of(e: &Env, ws: &str) -> Vec<Value> {
        e.call("tabs.list", json!({ "workspace": ws })).await.map(|v| v["tabs"].as_array().cloned().unwrap_or_default()).unwrap_or_default()
    }
    // 가벼운 엔진이 2.5초를 쓰고 탭의 문서는 8초 뒤에 온다: 기한 4초는 호출을 시작한 때부터다(예전에는 탭이 4초를 새로 받아 6.5초 넘게 걸렸다)
    let t0 = Instant::now();
    let (kind, msg) = e.fail("web.read", json!({ "url": format!("http://127.0.0.1:{port}/a?light=2500&tab=8000"), "fallback": true, "workspace": "dl", "timeout_ms": 4000 })).await?;
    let took = t0.elapsed().as_millis();
    let opened = tabs_of(&e, "dl").await;
    let tab = opened.first().and_then(|t| t["id"].as_str()).unwrap_or("").to_string();
    ensure(kind == "timeout" && (3900..5200).contains(&took), format!("the fallback did not stop at the call's deadline: {kind} after {took} ms: {msg}"))?;
    ensure(opened.len() == 1 && msg.contains(&tab[..tab.len().min(8)]), format!("the timeout does not name the fallback tab {tab}: {msg}"))?;
    // 가벼운 엔진이 답을 받지 못해도 기한 안에 멈추고, 남은 시간이 fallback 탭의 몫이다: 탭의 문서도 늦으면 처음부터 센 기한에 끝난다
    let t1 = Instant::now();
    let (kind, msg) = e.fail("web.read", json!({ "url": format!("http://127.0.0.1:{port}/b?light=30000&tab=30000"), "fallback": true, "workspace": "dl2", "timeout_ms": 3000 })).await?;
    let took2 = t1.elapsed().as_millis();
    let opened2 = tabs_of(&e, "dl2").await;
    let tab2 = opened2.first().and_then(|t| t["id"].as_str()).unwrap_or("").to_string();
    ensure(kind == "timeout" && (2900..4200).contains(&took2), format!("a stalled light engine overran the call's deadline: {kind} after {took2} ms: {msg}"))?;
    ensure(opened2.len() == 1 && msg.contains(&tab2[..tab2.len().min(8)]), format!("the timeout does not name the fallback tab {tab2}: {msg}"))?;
    // fallback이 없어도 가벼운 엔진은 기한 안에 멈춘다(헬퍼는 받지 못한 요청을 실패로 알린다)
    let t2 = Instant::now();
    let (kind, msg) = e.fail("web.read", json!({ "url": format!("http://127.0.0.1:{port}/c?light=30000"), "timeout_ms": 2000 })).await?;
    let took3 = t2.elapsed().as_millis();
    ensure(took3 < 2300 && msg.contains("open"), format!("the light engine overran timeout_ms: {kind} after {took3} ms: {msg}"))?;
    Ok(format!("timed out after {took} ms with tab {} named; stalled light engine + slow tab {took2} ms; light only {took3} ms", &tab[..tab.len().min(8)]))
}

/// 불러오는 중에 뜬 대화 상자(`<script>alert()</script>`)가 fallback 탭을 막으면 `timeout`이 아니라 `blocked`로 그 대화 상자와 탭을 알린다(계약: blocked → `dialog`).
/// 그 탭에서 대화 상자에 답하면 페이지가 마저 불러와진다.
async fn web_read_fallback_reports_a_dialog_that_blocks_loading(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::new(fx).await;
    let t0 = Instant::now();
    let (kind, msg) = e.fail("web.read", json!({ "url": e.fx.url("alert-on-load.html"), "fallback": true, "workspace": "dlg", "timeout_ms": 10000 })).await?;
    let took = t0.elapsed().as_millis();
    let listed = e.call("tabs.list", json!({ "workspace": "dlg" })).await?;
    let tab = listed["tabs"][0]["id"].as_str().unwrap_or("").to_string();
    ensure(
        kind == "blocked" && msg.contains("Please confirm your region") && msg.contains("alert") && !tab.is_empty() && msg.contains(&tab[..8]) && took < 8000,
        format!("a dialog during the fallback's load: {kind} after {took} ms: {msg}"),
    )?;
    ensure(listed["tabs"][0]["dialog"]["type"] == "alert", format!("the named tab shows no dialog: {listed}"))?;
    e.call("page.dialog", json!({ "tab": tab, "action": "accept" })).await?;
    e.call("page.wait", json!({ "tab": tab, "for": "text", "value": "Region ok.", "timeout_ms": 5000 })).await?;
    let text = e.read_text(&tab).await?;
    ensure(text.contains("Region ok."), format!("the page did not finish after the dialog was answered: {text}"))?;
    Ok(format!("blocked after {took} ms naming the alert and tab {}; answering it let the page finish", &tab[..8]))
}

/// 작업공간 이름 → 작업공간 id(표시기 상태).
fn ws_id_of(e: &Env, name: &str) -> Option<String> {
    e.agent.ui_snapshot().workspaces.into_iter().find(|w| w.name == name).map(|w| w.id)
}

/// `web_read`의 `fallback`이 여는 작업공간 탭도 조종권을 따른다: 조종권이 사용자에게 있거나 중지된 작업공간에는 탭을 열지 않고 거절한다
/// (작업공간을 주지 않으면 `open`처럼 기본 작업공간). 가벼운 읽기 자체는 조종권과 상관없이 된다. 돌려받은 뒤 첫 대체 읽기에는 알림이 붙는다.
async fn web_read_fallback_follows_workspace_control(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::new(fx).await;
    let shell = e.fx.url("light-shell.html");
    let t = e.open("fbc", "form.html").await?;
    let fbc = ws_id_of(&e, "fbc").ok_or("no workspace fbc")?;
    e.agent.user_take_over(&fbc)?;
    let before: Vec<String> = e.ctl.list_tabs().into_iter().map(|t| t.id).collect();
    let (kind, msg) = e.fail("web.read", json!({ "url": shell, "fallback": true, "workspace": "fbc" })).await?;
    ensure(kind == "user_in_control" && msg.contains("\"fbc\""), format!("{kind}: {msg}"))?;
    // 기본 작업공간(작업공간을 주지 않은 대체 읽기)도 같다
    e.call("tabs.open", json!({ "url": e.fx.url("page2.html") })).await?;
    let default = ws_id_of(&e, "default").ok_or("no default workspace")?;
    e.agent.user_take_over(&default)?;
    let with_default: Vec<String> = e.ctl.list_tabs().into_iter().map(|t| t.id).collect();
    let (kind, _) = e.fail("web.read", json!({ "url": shell, "fallback": true })).await?;
    ensure(kind == "user_in_control", format!("default workspace: {kind}"))?;
    let now: Vec<String> = e.ctl.list_tabs().into_iter().map(|t| t.id).collect();
    ensure(now.len() == with_default.len() && with_default.len() == before.len() + 1, format!("a refused fallback opened a tab: {} -> {} -> {}", before.len(), with_default.len(), now.len()))?;
    ensure(e.view(&t).is_some_and(|v| v.url.ends_with("/form.html")), "the user's page in fbc was navigated")?;
    // 가벼운 읽기도 그 작업공간의 조종권을 따른다(탭을 쓰지 않아도 그 작업공간의 계정으로 읽는다): 거절된다. 다른 작업공간으로 읽는 것은 된다
    let (kind, _) = e.fail("web.read", json!({ "url": e.fx.url("light-article.html"), "workspace": "fbc" })).await?;
    ensure(kind == "user_in_control", format!("light read of a taken-over workspace: {kind}"))?;
    let light = e.call("web.read", json!({ "url": e.fx.url("light-article.html"), "workspace": "elsewhere" })).await?;
    ensure(light["engine"] == "light", format!("{light}"))?;
    // 중지된 작업공간은 stopped
    e.agent.user_stop(&fbc)?;
    let (kind, _) = e.fail("web.read", json!({ "url": shell, "fallback": true, "workspace": "fbc" })).await?;
    ensure(kind == "stopped", format!("stopped workspace: {kind}"))?;
    // 돌려받으면 대체 읽기가 다시 되고 알림이 붙는다
    e.agent.user_return_control(&default)?;
    let f = e.call("web.read", json!({ "url": shell, "fallback": true })).await?;
    ensure(f["engine"] == "chromium-tab" && f["notice"].to_string().contains("returned control"), format!("{f}"))?;
    Ok("fallback and light read refused (user_in_control / stopped, named and default workspace) without opening or moving a tab; another workspace's light read unaffected; works again after return".into())
}

/// 작업공간을 처음 만드는 `open`도 그 작업공간의 조종권을 따른다: 첫 페이지를 불러오는 동안 사용자가 조종권을 가져가면 곧바로 `user_in_control`로,
/// 중지하면 `stopped`로 끝난다(성공을 돌려주지 않는다). 보통의 첫 열기는 그대로 된다.
async fn the_first_open_of_a_workspace_is_cancelled_by_a_take_over(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let mut took = Vec::new();
    for (name, stop) in [("first-take", false), ("first-stop", true)] {
        let agent = e.agent.clone();
        let url = e.fx.url(&format!("hang?{name}"));
        let opening = tokio::spawn(async move { agent.call("tabs.open", json!({ "url": url, "workspace": name, "timeout_ms": 30_000 })).await });
        ensure(wait_for(10_000, || async { ws_id_of(&e, name).is_some() }).await, format!("workspace {name} was not created"))?;
        // 첫 페이지를 불러오는 중이 되도록 조금 기다린다
        tokio::time::sleep(Duration::from_millis(500)).await;
        ensure(!opening.is_finished(), "the hanging open finished early")?;
        let id = ws_id_of(&e, name).ok_or("no workspace id")?;
        let t0 = Instant::now();
        if stop { e.agent.user_stop(&id)? } else { e.agent.user_take_over(&id)? }
        let r = tokio::time::timeout(Duration::from_secs(3), opening).await.map_err(|_| format!("{name}: the first open was not cancelled"))?.map_err(|x| x.to_string())?;
        let want = if stop { tabripple_agent::Kind::Stopped } else { tabripple_agent::Kind::UserInControl };
        ensure(r.as_ref().is_err_and(|x| x.kind == want), format!("{name}: {:?}", r.map(|v| v.to_string()).map_err(|x| x.kind)))?;
        took.push(t0.elapsed().as_millis());
    }
    // 보통의 첫 열기
    let t = e.open("first-normal", "form.html").await?;
    ensure(e.view(&t).is_some_and(|v| v.url.ends_with("/form.html")), "a normal first open did not load")?;
    Ok(format!("take-over / stop cancelled the first open in {took:?} ms; a normal first open still works"))
}

/// 크로미움이 프로필에 쓴 최근에 닫은 탭 목록 파일(`Default/Sessions/Tabs_*`)을 모두 이어 붙인 바이트. 주소는 그 안에 UTF-8 글자로 든다.
fn closed_tab_lists(profile: &std::path::Path) -> Vec<u8> {
    let dir = profile.join("Default").join("Sessions");
    let mut all = Vec::new();
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with("Tabs_") {
            all.extend(std::fs::read(entry.path()).unwrap_or_default());
        }
    }
    all
}

fn has(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// 에이전트가 닫은 탭(닫기 도구, 작업공간 닫기, 이탈 확인 처리기가 있는 페이지 포함)은 사용자의 최근에 닫은 탭 목록(⌘⇧T, 크로미움 `TabRestoreService`가 쓰는
/// 프로필의 `Sessions/Tabs_*`)에 남지 않는다. 같은 크롬에서 사용자 탭을 보통으로 닫으면 남는다(대조군: 파일을 읽는 방법이 맞다는 것도 보인다).
async fn agent_tabs_stay_out_of_recently_closed_tabs(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let tok = tabripple_core::util::new_id();
    let mark = |what: &str| format!("{what}-{tok}");
    // 사용자 탭: 보통으로 닫는다
    let u = user_open(&e, &e.fx.url(&format!("page2.html?{}", mark("user-closed"))), None).await?;
    e.ctl.close(&u).await.map_err(|x| x.to_string())?;
    // 에이전트 탭: 기록을 둘 쌓고 닫기 도구로 닫는다
    let a = e.open("rc", &format!("form.html?{}", mark("agent-first"))).await?;
    e.call("page.goto", json!({ "tab": a, "url": e.fx.url(&format!("page2.html?{}", mark("agent-second"))) })).await?;
    e.call("tabs.close", json!({ "tab": a })).await?;
    // 이탈 확인 처리기가 있고 사용자 활성화가 있는 페이지: 확인 창에 막히지 않고 닫힌다
    let b = e.open("rc", &format!("form.html?{}", mark("agent-unload"))).await?;
    e.call("page.eval", json!({ "tab": b, "expression": "addEventListener('beforeunload', (ev) => { ev.preventDefault(); ev.returnValue = 'stay'; }); 1" })).await?;
    let s = e.snapshot(&b).await?;
    e.call("page.click", json!({ "tab": b, "ref": ref_of(&s, "button \"Say hello\"")? })).await?;
    let t0 = Instant::now();
    e.call("tabs.close", json!({ "tab": b })).await?;
    let unload_ms = t0.elapsed().as_millis();
    ensure(e.view(&b).is_none(), "the tab with a beforeunload handler did not close")?;
    // 작업공간 닫기
    let c = e.open("rc", &format!("page2.html?{}", mark("agent-workspace"))).await?;
    e.call("workspace.close", json!({ "name": "rc" })).await?;
    ensure(e.view(&c).is_none(), "workspace_close left its tab")?;
    // 크로미움은 목록을 몇 초 뒤에 파일로 쓴다: 대조군이 보일 때까지 기다린 뒤 조금 더 기다려 늦게 쓰인 것도 본다
    let profile = e._chrome.profile().to_path_buf();
    let user_seen = wait_for(20_000, || async { has(&closed_tab_lists(&profile), &mark("user-closed")) }).await;
    ensure(user_seen, format!("the user's closed tab never reached {}/Default/Sessions/Tabs_*", profile.display()))?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let lists = closed_tab_lists(&profile);
    let leaked: Vec<String> = ["agent-first", "agent-second", "agent-unload", "agent-workspace"].iter().map(|w| mark(w)).filter(|m| has(&lists, m)).collect();
    ensure(leaked.is_empty(), format!("agent pages recorded as recently closed: {leaked:?}"))?;
    Ok(format!("user tab recorded, 4 agent pages not ({} bytes of Tabs_*); beforeunload page closed in {unload_ms} ms", lists.len()))
}

fn ensure_helper_restore() -> Result<(), String> {
    let bin = helper_bin()?;
    unsafe { std::env::set_var(tabripple_agent::light::HELPER_ENV, bin.canonicalize().map_err(|e| e.to_string())?) };
    Ok(())
}

async fn web_read_limits_stop_runaway_pages(fx: &Arc<Fixtures>) -> Res {
    use std::io::{BufRead, BufReader, Write};
    ensure_helper()?;
    let e = Env::new(fx).await;
    // 무한 루프 페이지와 메모리를 마구 먹는 페이지를 주는 서버
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first = String::new();
                if r.read_line(&mut first).unwrap_or(0) == 0 {
                    return;
                }
                let body = if first.contains("/loop") {
                    "<title>loop</title><script>while(true){}</script>"
                } else {
                    "<title>mem</title><script>var a=[];for(var i=0;i<400;i++){a.push(new Array(1000000).fill(i));}</script>"
                };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body.as_bytes());
            });
        }
    });
    let t = Instant::now();
    let (kind, msg) = e.fail("web.read", json!({ "url": format!("http://127.0.0.1:{port}/loop"), "timeout_ms": 1000 })).await?;
    let loop_secs = t.elapsed().as_secs();
    ensure(kind == "timeout" && msg.contains("open") && loop_secs < 20, format!("loop: {kind} {msg} after {loop_secs}s"))?;
    let t = Instant::now();
    let (kind, msg) = e.fail("web.read", json!({ "url": format!("http://127.0.0.1:{port}/mem"), "timeout_ms": 30000 })).await?;
    let mem_secs = t.elapsed().as_secs();
    ensure(kind == "failed" && msg.contains("memory") && mem_secs < 40, format!("mem: {kind} {msg} after {mem_secs}s"))?;
    // 끝난 헬퍼는 남지 않는다
    tokio::time::sleep(Duration::from_millis(500)).await;
    // 이 시험 프로세스가 띄운 헬퍼만 본다: 빌드 폴더를 함께 쓰는 다른 체크아웃의 시험이 같은 경로의 헬퍼를 동시에 돌릴 수 있다
    let bin = helper_bin()?;
    let left = std::process::Command::new("pgrep")
        .args(["-P", &std::process::id().to_string(), "-f"])
        .arg(&bin)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    ensure(left.is_empty(), format!("helper processes left running: {left}"))?;
    Ok(format!("runaway script -> timeout in {loop_secs}s; memory hog -> failed in {mem_secs}s; no helper left"))
}

async fn web_read_bounds_hostile_metadata_and_oversized_answers(fx: &Arc<Fixtures>) -> Res {
    use std::io::{BufRead, BufReader, Write};
    ensure_helper()?;
    let e = Env::new(fx).await;
    // 제목·링크 글·링크 주소가 각각 1MB인 적대적 페이지
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first = String::new();
                if r.read_line(&mut first).unwrap_or(0) == 0 {
                    return;
                }
                let mb = "T".repeat(1_000_000);
                let body = format!(
                    "<!doctype html><title>{mb}</title><h1>Hostile page</h1><p>some readable body text for the page to count as real content.</p>\
                     <a href=\"/a\">{mb}</a><a href=\"/{mb}\">huge url</a><a href=\"/b\">normal link</a>"
                );
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body.as_bytes());
            });
        }
    });
    let r = e.call("web.read", json!({ "url": format!("http://127.0.0.1:{port}/"), "snapshot": true, "max_chars": 1000 })).await?;
    let title = r["title"].as_str().unwrap_or("");
    ensure(title.chars().count() <= 300 && title.starts_with("TTT"), format!("title {} chars", title.chars().count()))?;
    let links = r["links"].as_array().cloned().unwrap_or_default();
    ensure(links.iter().all(|l| l["text"].as_str().unwrap_or("").chars().count() <= 200 && l["href"].as_str().unwrap_or("").chars().count() <= 2000), "link text/url over the limit")?;
    ensure(links.iter().any(|l| l["text"] == "normal link"), format!("{links:?}"))?;
    ensure(r.to_string().len() < 100_000, format!("response is {} bytes", r.to_string().len()))?;
    ensure(r["snapshot"].as_str().is_some_and(|s| s.len() <= 1000), "snapshot over max_chars")?;

    // 헬퍼가 상한을 넘는 한 줄(6MiB, 개행 없음)을 쏟아내면 읽다가 멈추고 헬퍼를 죽인다
    let fake = e.dir.join("fake-light-helper.sh");
    std::fs::write(&fake, "#!/bin/sh\nread l\n/usr/bin/head -c 6291456 /dev/zero | /usr/bin/tr '\\000' x\n").map_err(|x| x.to_string())?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).map_err(|x| x.to_string())?;
    }
    unsafe { std::env::set_var(tabripple_agent::light::HELPER_ENV, &fake) };
    let t = Instant::now();
    let res = e.fail("web.read", json!({ "url": e.fx.url("light-article.html") })).await;
    ensure_helper_restore()?;
    let (kind, msg) = res?;
    ensure(kind == "failed" && msg.contains("oversized"), format!("{kind}: {msg}"))?;
    ensure(t.elapsed() < Duration::from_secs(10), format!("took {:?}", t.elapsed()))?;
    Ok("1MB title/labels/URLs -> title<=300, labels<=200, urls<=2000, response small; a 6MiB helper line -> read stops at 4MiB, helper killed, `failed` + open hint".into())
}

async fn web_read_leaves_other_partitions_cookies_out(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::new(fx).await;
    let port = echo_server();
    // 크로미움에 실제로 분할 쿠키를 넣고(최상위 사이트가 127.0.0.1인 것, 다른 사이트인 것), 크로미움이 돌려주는 키 모양 그대로 걸러지는지 본다
    let set = |name: &str, value: &str, site: &str| {
        json!({ "name": name, "value": value, "domain": "127.0.0.1", "path": "/", "secure": true, "partitionKey": { "topLevelSite": site, "hasCrossSiteAncestor": false } })
    };
    e.ctl
        .cdp()
        .browser("Storage.setCookies", json!({ "cookies": [
            set("mine", "partition-mine", "http://127.0.0.1"),
            set("theirs", "partition-theirs", "https://other.test"),
            { "name": "plain", "value": "unpartitioned-ok", "domain": "127.0.0.1", "path": "/" },
        ] }))
        .await
        .map_err(|x| x.to_string())?;
    e.settings(r#"{"login_sites": ["127.0.0.1"]}"#);
    let all = e.ctl.cdp().browser("Storage.getCookies", json!({})).await.map_err(|x| x.to_string())?;
    let shape = all["cookies"].as_array().cloned().unwrap_or_default().into_iter().filter(|c| c["name"] == "theirs" || c["name"] == "mine").map(|c| c["partitionKey"].to_string()).collect::<Vec<_>>();
    let url = format!("http://127.0.0.1:{port}/echo");
    let r = e.call("web.read", json!({ "url": url })).await?;
    let text = r["text"].as_str().unwrap_or("");
    ensure(text.contains("plain=unpartitioned-ok"), format!("unpartitioned cookie missing: {text} (keys {shape:?})"))?;
    ensure(text.contains("mine=partition-mine"), format!("this site's own partition missing: {text} (keys {shape:?})"))?;
    ensure(!text.contains("partition-theirs"), format!("another partition's cookie leaked: {text} (keys {shape:?})"))?;
    Ok(format!("another site's partition not sent, unpartitioned sent; chromium key shapes: {shape:?}"))
}

async fn web_read_cli_and_mcp(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::strict(fx).await;
    let profile = short_sock("webread");
    let path = tabripple_agent::server::socket_path(&profile);
    let _server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    let url = e.fx.url("light-article.html");
    let p2 = path.clone();
    tokio::task::spawn_blocking(move || -> Result<String, String> {
        let g = tabripple_agent::cli::Global { socket: Some(p2.clone()), json: false, ..Default::default() };
        let (_, cmd) = tabripple_agent::cli::parse(&["web".to_string(), "read".to_string(), url.clone(), "--snapshot".to_string()])?;
        let out = match cmd {
            tabripple_agent::cli::Command::Tool { tool, params } => tabripple_agent::cli::run_tool(&g, tool, params)?,
            other => return Err(format!("{other:?}")),
        };
        if !out.starts_with("engine: light") || !out.contains("script says 42") || !out.contains("snapshot:") || !out.contains("relative link") {
            return Err(format!("cli web read: {out}"));
        }
        let backend = tabripple_agent::mcp::SocketBackend::new(p2.clone());
        let input = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "it", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "web_read", "arguments": { "url": url } } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "web_read", "arguments": { "url": "file:///etc/hosts" } } }),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let mut out = Vec::new();
        tabripple_agent::mcp::serve(input.as_bytes(), &mut out, &backend).map_err(|x| x.to_string())?;
        let mut lines: Vec<Value> = String::from_utf8(out).map_err(|x| x.to_string())?.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        // 도구 호출은 따로 처리되어 끝나는 차례로 답한다
        lines.sort_by_key(|v| v["id"].as_i64());
        if lines.len() != 4 {
            return Err(format!("expected 4 mcp replies, got {}", lines.len()));
        }
        let tools = lines[1]["result"]["tools"].as_array().cloned().unwrap_or_default();
        if !tools.iter().any(|t| t["name"] == "web_read" && t["inputSchema"]["required"] == json!(["url"])) {
            return Err("web_read is missing from tools/list".into());
        }
        let text = |i: usize| lines[i]["result"]["content"][0]["text"].as_str().unwrap_or("").to_string();
        if lines[2]["result"]["isError"] == true || !text(2).starts_with("engine: light") || !text(2).contains("script says 42") {
            return Err(format!("mcp web_read: {}", lines[2]));
        }
        if lines[3]["result"]["isError"] != true || !text(3).contains("denied") {
            return Err(format!("mcp web_read file url: {}", lines[3]));
        }
        Ok("cli `web read` and mcp `web_read` work, policy errors are reported".to_string())
    })
    .await
    .map_err(|x| x.to_string())?
}

// ---- 개인정보: 사용자 탭 숨김, 작업공간 격리, 페어링, 유출 잠금 ----

/// 사용자처럼 탭을 연다(에이전트를 거치지 않는다). 로드가 끝날 때까지 기다린다.
async fn user_open(e: &Env, url: &str, ctx: Option<&str>) -> Result<String, String> {
    let mut p = json!({ "url": url });
    if let Some(c) = ctx {
        p["browserContextId"] = json!(c);
    }
    let r = e.browser("Target.createTarget", p).await?;
    let id = r["targetId"].as_str().ok_or("no target id")?.to_string();
    let ok = wait_for(10_000, || async { e.view(&id).is_some_and(|v| v.attached && !v.loading && v.url.starts_with("http")) }).await;
    ensure(ok, format!("user tab {url} did not load"))?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    Ok(id)
}

/// 탭의 페이지에서 식을 평가한다(사용자가 한 일 흉내).
async fn eval_in(e: &Env, tab: &str, expr: &str) -> Result<Value, String> {
    let s = e.ctl.session_of(tab).map_err(|x| x.to_string())?;
    let r = e.ctl.cdp().page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await.map_err(|x| x.to_string())?;
    Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

fn listed(list: &Value, id: &str) -> bool {
    list["tabs"].as_array().into_iter().flatten().any(|t| t["id"] == id)
}

/// 기본: 사용자 탭(no-store 문서 포함)을 읽을 수 있고 입력값도 보인다. 시크릿 탭과 사용자가 적은 `sensitive_sites`는 늘 숨는다.
/// 좁히는 설정을 하나씩 켜면 그만큼 숨는다: `read_user_tabs: false`(모두), `hide_sensitive_sites`(no-store·알 수 없는 문서, 기본 민감 목록),
/// `hide_user_tab_values`(입력값).
async fn user_tab_visibility_defaults_and_opt_ins(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let page = user_open(&e, &e.fx.url("page2.html"), None).await?;
    let nostore = user_open(&e, &e.fx.url("result.html?nostore=1"), None).await?;
    let incog_ctx = e.browser("Target.createBrowserContext", json!({})).await?["browserContextId"].as_str().unwrap_or("").to_string();
    let incog = user_open(&e, &e.fx.url("page2.html?incognito=1"), Some(&incog_ctx)).await?;
    let form = user_open(&e, &e.fx.url("form.html"), None).await?;
    eval_in(&e, &form, "document.querySelector('input[type=text],input:not([type])').value='MyPrivateDraft-42'").await?;
    // 고른 값을 드러내는 컨트롤(라벨이 감싼 select, 여러 개 고르는 select, 라디오, 체크박스, aria 목록, contenteditable)
    let choices = user_open(&e, &e.fx.url("choices.html"), None).await?;
    eval_in(
        &e,
        &choices,
        "document.getElementById('country').value='Peru'; document.getElementById('colors').options[1].selected=true; \
         document.getElementById('gold').checked=true; document.getElementById('news').checked=true; \
         document.getElementById('large').setAttribute('aria-selected','true'); \
         document.getElementById('bio').textContent='MyBio-99'; document.getElementById('notes').textContent='MyNotes-77'; \
         document.getElementById('draft').textContent='MyHeading-55'; document.getElementById('memo').textContent='MyMemo-44'; \
         document.getElementById('plainbox').textContent='MyPlain-33'; document.getElementById('summary').textContent='MySummary-22'; \
         document.getElementById('editbtn').textContent='MyButton-11'; \
         for (const i of [1,2,3,4,6]) document.getElementById('e'+i).textContent='MyEditable-'+i; document.querySelector('#e7 b').textContent='MyEditable-7'; \
         document.getElementById('e5-first').textContent='MyEditable-5'; document.getElementById('e5').append(' and the rest of the draft')",
    )
    .await?;
    // 기본: 보이고 읽히고 찍히고 조작된다(no-store 문서도). 시크릿 탭은 없는 탭이다
    let list = e.call("tabs.list", json!({})).await?;
    ensure(list["user_tabs"] == "visible" && listed(&list, &page) && listed(&list, &nostore) && !listed(&list, &incog), format!("default listing: {list}"))?;
    ensure(!e.read_text(&page).await?.is_empty() && !e.read_text(&nostore).await?.is_empty(), "a user tab was not readable by default")?;
    e.call("page.screenshot", json!({ "tab": nostore })).await?;
    ensure(e.fail("page.screenshot", json!({ "tab": incog })).await?.0 == "not_found", "an incognito tab could be captured")?;
    e.call("page.click", json!({ "tab": page, "selector": "body" })).await?;
    ensure(e.fail("page.click", json!({ "tab": incog, "selector": "body" })).await?.0 == "not_found", "an incognito tab could be operated")?;
    let snap = e.snapshot(&form).await?;
    ensure(snap.contains("MyPrivateDraft-42"), format!("a user tab's typed value was hidden by default:\n{snap}"))?;
    let picked = e.snapshot(&choices).await?;
    ensure(picked.contains("[selected]") && picked.contains("[checked]") && picked.contains("MyBio-99"), format!("a user tab's choices were hidden by default:\n{picked}"))?;
    // 사용자가 적은 민감 사이트는 기본에서도 숨는다
    e.settings(r#"{"sensitive_sites": ["127.0.0.1/page2.html"]}"#);
    ensure(!listed(&e.call("tabs.list", json!({})).await?, &page), "a listed sensitive-site tab was shown")?;
    ensure(e.fail("page.read", json!({ "tab": page })).await?.0 == "not_found", "a listed sensitive-site tab was readable")?;
    // Disabling read hides user tabs even if control is still enabled.
    e.settings(r#"{"read_user_tabs": false}"#);
    ensure(!listed(&e.call("tabs.list", json!({})).await?, &page), "read_user_tabs=false alone exposed a user tab")?;
    e.settings(r#"{"read_user_tabs": false, "control_user_tabs": true}"#);
    let list = e.call("tabs.list", json!({})).await?;
    ensure(!listed(&list, &page) && list["user_tabs"] == "hidden", format!("a user tab was listed with read_user_tabs off: {list}"))?;
    for (m, p) in [("page.read", json!({ "tab": page })), ("page.snapshot", json!({ "tab": page })), ("page.screenshot", json!({ "tab": page })), ("tabs.activate", json!({ "tab": page })), ("page.read", json!({ "tab": &page[..6] }))] {
        let (kind, _) = e.fail(m, p).await?;
        ensure(kind == "not_found", format!("{m} on a hidden user tab: {kind}"))?;
    }
    ensure(e.call("status", json!({})).await?["tabs"] == 0, "status counted hidden user tabs")?;
    // hide_sensitive_sites → no-store 문서의 탭이 숨는다(보통 탭은 그대로)
    e.settings(r#"{"hide_sensitive_sites": true}"#);
    let list = e.call("tabs.list", json!({})).await?;
    ensure(listed(&list, &page) && !listed(&list, &nostore) && !listed(&list, &incog), format!("hide_sensitive_sites listing: {list}"))?;
    ensure(e.fail("page.screenshot", json!({ "tab": nostore })).await?.0 == "not_found", "a no-store tab could be captured with hide_sensitive_sites")?;
    // hide_user_tab_values → 사용자 탭의 입력값이 가려진다
    e.settings(r#"{"hide_user_tab_values": true}"#);
    let snap = e.snapshot(&form).await?;
    ensure(!snap.contains("MyPrivateDraft-42") && snap.contains("value=[hidden]"), format!("a user tab's typed value leaked with hide_user_tab_values:\n{snap}"))?;
    // 고른 옵션·체크 상태·편집 영역의 글도 가려진다(라벨이 감싼 컨트롤도)
    let picked = e.snapshot(&choices).await?;
    let named_by_choice = picked.lines().any(|l| (l.contains("combobox") || l.contains("listbox")) && ["Peru", "Teal"].iter().any(|v| l.contains(v)));
    ensure(
        !picked.contains("[selected]") && !picked.contains("[checked]") && !picked.contains("checked=false") && !picked.contains("MyBio") && !picked.contains("MyNotes") && !named_by_choice,
        format!("a user tab's chosen value leaked with hide_user_tab_values:\n{picked}"),
    )?;
    ensure(picked.contains("value=[hidden]") && picked.contains("checked=hidden"), format!("the hidden choices are not marked hidden:\n{picked}"))?;
    // 편집 가능한 영역 자체가 이름을 가진 요소여도(제목·단추·링크·칸, 역할이 textbox인 div, 자기 글을 이름으로 대는 aria-labelledby) 그 이름·값으로 글이 새지 않는다.
    // 글에서 나올 수 없는 이름(aria-label, title, 영역 밖 라벨을 가리키는 aria-labelledby)은 남는다
    ensure(
        !["MyHeading", "MyMemo", "MyPlain", "MySummary", "MyButton", "MyEditable"].iter().any(|v| picked.contains(v)),
        format!("an editable root's own name or value leaked with hide_user_tab_values:\n{picked}"),
    )?;
    ensure(
        picked.contains("textbox \"Memo\"") && picked.contains("textbox \"Summary\"") && picked.contains("\"Titled box\""),
        format!("a name that cannot come from an editable root's text was hidden:\n{picked}"),
    )?;
    // read와 이어 쓰기의 응답도 같다: 입력칸 값과 편집 영역의 글(그 안의 링크 포함)이 나오지 않고, 페이지의 글은 남는다
    let form_read = e.call("page.read", json!({ "tab": form })).await?.to_string();
    let choices_read = e.call("page.read", json!({ "tab": choices })).await?.to_string();
    ensure(!form_read.contains("MyPrivateDraft") && form_read.contains("Sign-up form"), format!("read leaked a typed value with hide_user_tab_values: {form_read}"))?;
    ensure(
        !["MyBio", "MyNotes", "MyHeading", "MyMemo", "MyPlain", "MySummary", "MyButton", "MyEditable"].iter().any(|v| choices_read.contains(v)) && choices_read.contains("Newsletter"),
        format!("read leaked an editable region's text with hide_user_tab_values: {choices_read}"),
    )?;
    // 가리는 것은 편집 영역의 자리다: 한 글자짜리 초안이 문서의 그 글자를 모두 지우거나, 초안과 같은 글의 공개 링크를 지우지 않는다.
    // 초안 안의 링크만 빠지고 링크 수도 그만큼이다
    let mixed = user_open(&e, &e.fx.url("result.html?draft"), None).await?;
    eval_in(
        &e,
        &mixed,
        "document.body.insertAdjacentHTML('beforeend', '<p>Tea Time at Ten</p><p><a href=\"/terms\">Terms</a></p>\
         <div contenteditable>T</div><div contenteditable>Terms <a href=\"/secret-draft\">Draft link</a> <a href=\"/terms\">Terms</a> <a href=\"/terms\">Terms   of mine</a> <a href=\"/terms\">Draft<b>Split</b></a></div>\
         <p>After the drafts</p><iframe srcdoc=\"<p>PublicFrameText</p>\"></iframe><div contenteditable><iframe srcdoc=\"<p>DraftFrameText</p>\"></iframe></div>\
         <p><a href=\"/wrap\">Card <span contenteditable>WrapCaption</span></a></p>')",
    )
    .await?;
    e.call("page.wait", json!({ "tab": mixed, "for": "text", "value": "PublicFrameText", "timeout_ms": 5000 })).await?;
    let mixed_read = e.call("page.read", json!({ "tab": mixed })).await?;
    let text = mixed_read["text"].as_str().unwrap_or("");
    let links = mixed_read["links"].as_array().cloned().unwrap_or_default();
    ensure(
        text.contains("Tea Time at Ten") && text.contains("After the drafts") && text.matches("[hidden]").count() == 3 && !text.contains("Draft link"),
        format!("read masked the wrong text with hide_user_tab_values: {text:?}"),
    )?;
    // 초안 속 링크는 공개 링크와 주소(·글)가 같아도 요소로 갈라 빠진다. 공개 링크는 하나로 남는다
    ensure(
        links.iter().filter(|l| l["text"] == "Terms" && l["href"].as_str().is_some_and(|h| h.ends_with("/terms"))).count() == 1
            && !mixed_read.to_string().contains("secret-draft")
            && !mixed_read.to_string().contains("of mine")
            && !mixed_read.to_string().contains("Split")
            && mixed_read["links_total"] == links.len(),
        format!("read dropped a public link or kept the draft's link with hide_user_tab_values: {mixed_read}"),
    )?;
    // 편집 영역을 품은 링크도 빠진다(그 글에 초안이 든다)
    ensure(
        !mixed_read.to_string().contains("WrapCaption") && !links.iter().any(|l| l["href"].as_str().is_some_and(|h| h.ends_with("/wrap"))),
        format!("read kept a link that wraps an editable region with hide_user_tab_values: {mixed_read}"),
    )?;
    // 편집 영역 안에 놓인 iframe은 읽지 않고(뺀 프레임으로 센다), 밖의 iframe은 읽는다
    ensure(
        text.contains("PublicFrameText") && !mixed_read.to_string().contains("DraftFrameText") && mixed_read["frames_withheld"].as_u64().unwrap_or(0) >= 1,
        format!("read handled a frame inside an editable region wrongly with hide_user_tab_values: {mixed_read}"),
    )?;
    let appended = e.call("page.type", json!({ "tab": form, "selector": "#n", "text": "-more", "append": true })).await?;
    ensure(!appended.to_string().contains("MyPrivateDraft") && appended["value_matches"] == true, format!("type --append echoed the user's value: {appended}"))?;
    // 에이전트 작업공간의 탭은 가리지 않는다
    let own = e.open("w", "choices.html").await?;
    eval_in(&e, &own, "document.getElementById('e5-first').textContent='AgentDraft-66'; document.getElementById('e5').append(' and more')").await?;
    let own_snap = e.snapshot(&own).await?;
    ensure(own_snap.contains("AgentDraft-66"), format!("an agent workspace tab's editable text was hidden:\n{own_snap}"))?;
    Ok("default: user tabs (no-store too) listed/read/captured/operated, values shown, incognito and the user's sensitive_sites hidden; read_user_tabs=false, hide_sensitive_sites and hide_user_tab_values each narrow it".into())
}

async fn secret_fields_are_never_shown(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "keyform.html").await?;
    let s = e.snapshot(&t).await?;
    e.call("page.type", json!({ "tab": t, "ref": ref_of(&s, "Query")?, "text": "visible-query" })).await?;
    e.call("page.type", json!({ "tab": t, "ref": ref_of(&s, "Password")?, "text": "hunter2-secret" })).await?;
    let s = e.snapshot(&t).await?;
    ensure(!s.contains("hunter2-secret") && s.contains("visible-query"), format!("password shown or query hidden:\n{s}"))?;
    let pw = s.lines().find(|l| l.contains("Password")).unwrap_or("");
    ensure(!pw.contains("value=") || pw.contains("value=[hidden]"), format!("password line: {pw}"))?;
    Ok(format!("password line: {}", pw.trim()))
}

async fn workspaces_are_isolated_from_the_users_logins(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let port = echo_server();
    let echo = format!("http://127.0.0.1:{port}/echo");
    e.browser("Storage.setCookies", json!({ "cookies": [
        { "name": "sid", "value": "user-session", "domain": "127.0.0.1", "path": "/", "httpOnly": true },
        { "name": "theirs", "value": "localhost-only", "domain": "localhost", "path": "/" },
    ] })).await?;
    let default_ctx = e.default_context().await.ok_or("no default context")?;
    // 기본: 작업공간은 사용자의 프로필(기본 문맥)에서 열리고 사용자의 로그인을 쓴다
    let shared = e.open("shared", "page2.html").await?;
    ensure(e.context_of(&shared).await.as_deref() == Some(default_ctx.as_str()), "a default workspace left the user's profile")?;
    e.call("page.goto", json!({ "tab": shared, "url": echo })).await?;
    ensure(e.read_text(&shared).await?.contains("sid=user-session"), "a default workspace did not see the user's login")?;
    // isolate_workspaces를 켜면: 작업공간은 별도 브라우저 문맥이고 사용자의 쿠키가 없다
    e.settings(r#"{"isolate_workspaces": true}"#);
    let a = e.open("iso", "page2.html").await?;
    let ctx = e.context_of(&a).await.ok_or("no context")?;
    ensure(ctx != default_ctx, "the workspace runs in the user's default browser context")?;
    e.call("page.goto", json!({ "tab": a, "url": echo })).await?;
    let text = e.read_text(&a).await?;
    ensure(text.contains("cookie=[]"), format!("a workspace saw the user's cookies: {text}"))?;
    // 같은 작업공간의 다음 탭도 같은 문맥이다
    let b = e.open("iso", "page2.html").await?;
    ensure(e.context_of(&b).await.as_deref() == Some(ctx.as_str()), "the second workspace tab left the workspace's context")?;
    // 작업공간에서 생긴 쿠키는 사용자 프로필로 새지 않는다
    eval_in(&e, &a, "document.cookie='agent=made-in-workspace; path=/'").await?;
    let user = e.browser("Storage.getCookies", json!({})).await?.to_string();
    ensure(!user.contains("made-in-workspace"), "a workspace cookie reached the user's profile")?;
    // 허용한 사이트(127.0.0.1)의 쿠키만 복사된다: 이미 연 작업공간에도 다음 이동 때 들어간다
    e.settings(r#"{"isolate_workspaces": true, "login_sites": ["127.0.0.1"]}"#);
    e.call("page.goto", json!({ "tab": a, "url": echo })).await?;
    let text = e.read_text(&a).await?;
    ensure(text.contains("sid=user-session") && !text.contains("localhost-only"), format!("granted cookie missing or other cookie copied: {text}"))?;
    let g = e.open("granted", "page2.html").await?;
    e.call("page.goto", json!({ "tab": g, "url": echo })).await?;
    ensure(e.read_text(&g).await?.contains("sid=user-session"), "a new workspace did not get the granted login")?;
    // 사용자 쪽 로그인이 바뀌면 다음 이동 때 따라간다
    e.browser("Storage.setCookies", json!({ "cookies": [{ "name": "sid", "value": "rotated-session", "domain": "127.0.0.1", "path": "/", "httpOnly": true }] })).await?;
    e.call("page.goto", json!({ "tab": g, "url": echo })).await?;
    ensure(e.read_text(&g).await?.contains("sid=rotated-session"), "a changed user login was not synced")?;
    // 허용을 빼면 그 작업공간의 쿠키를 지운다
    e.settings(r#"{"isolate_workspaces": true}"#);
    e.call("page.goto", json!({ "tab": g, "url": echo })).await?;
    let text = e.read_text(&g).await?;
    ensure(text.contains("cookie=[]"), format!("a revoked login stayed in the workspace: {text}"))?;
    // 격리된 문맥의 탭은 동결(디스크에 복사본 쓰기)하지 않는다: 코어가 기본 프로필 밖의 탭으로 본다
    let frozen = format!("{:?}", e.ctl.freeze_now(&a).await);
    ensure(frozen.contains("Private") && e.ctl.copy_bytes() == 0, format!("an isolated workspace tab was frozen to disk: {frozen}"))?;
    // 작업공간을 닫으면 문맥을 버린다
    let closed = e.call("workspace.close", json!({ "name": "iso" })).await?;
    let ctxs = e.browser("Target.getBrowserContexts", json!({})).await?;
    ensure(closed["context_disposed"] == true && !ctxs.to_string().contains(&ctx), format!("context not disposed: {closed} {ctxs}"))?;
    Ok("default: workspace in the user's profile with the user's login; isolate_workspaces: separate browser context, no user cookies; same context for sibling tabs; workspace cookies stay out of the profile; only login_sites cookies copied, synced on change, cleared on revoke; context disposed on close".into())
}

/// 소켓에 직접 붙어 요청 한 줄을 보내고, 받은 줄들(알림 포함)을 돌려준다(연결이 닫히거나 응답 id를 받으면 멈춘다).
fn raw_exchange(stream: &mut std::os::unix::net::UnixStream, req: &str) -> Result<Vec<Value>, String> {
    use std::io::{BufRead, BufReader, Write};
    stream.write_all(format!("{req}\n").as_bytes()).map_err(|x| x.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut r = BufReader::new(stream.try_clone().map_err(|x| x.to_string())?);
    let mut out = Vec::new();
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).map_err(|x| x.to_string())? == 0 {
            break;
        }
        let v: Value = serde_json::from_str(&l).map_err(|x| format!("{x}: {l}"))?;
        let done = v.get("id").is_some();
        out.push(v);
        if done {
            break;
        }
    }
    Ok(out)
}

async fn new_clients_need_the_users_approval(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let profile = short_sock("pair");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    e.approver.delay_ms.store(300, std::sync::atomic::Ordering::SeqCst);
    let store = e.dir.join(tabripple_agent::pairing::STORE_FILE);
    let p2 = path.clone();
    let approver = e.approver.clone();
    let detail = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let status = r#"{"jsonrpc":"2.0","id":1,"method":"status"}"#;
        // 1) 처음 연결: 기다린다는 알림이 먼저 오고, 허용되면 답이 온다
        let mut s = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s, status)?;
        if lines.len() != 2 || lines[0]["method"] != "pairing.waiting" || !lines[0]["params"]["message"].as_str().unwrap_or("").contains("Waiting for approval in TabRipple") || lines[1]["result"].is_null() {
            return Err(format!("first connection: {lines:?}"));
        }
        let d = approver.last().ok_or("no dialog shown")?;
        if approver.count() != 1 || !d.body.contains("요청한 프로그램") {
            return Err(format!("dialog: {d:?}"));
        }
        // 2) 허락은 저장되어 다시 묻지 않는다
        let mut s2 = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s2, status)?;
        if lines.len() != 1 || lines[0]["result"].is_null() || approver.count() != 1 {
            return Err(format!("second connection: {lines:?}, dialogs {}", approver.count()));
        }
        // 3) 취소하면 열린 연결의 다음 요청부터 거부된다
        let removed = tabripple_agent::pairing::revoke(&store, "all")?;
        let lines = raw_exchange(&mut s2, status)?;
        if removed.len() != 1 || lines[0]["error"]["data"]["kind"] != "denied" || !lines[0]["error"]["message"].as_str().unwrap_or("").contains("revoked") {
            return Err(format!("after revoke: {lines:?}"));
        }
        // 4) 거부하면 오류로 끊고, 이번 실행 동안은 다시 묻지 않는다
        approver.set(false);
        let mut s3 = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s3, status)?;
        let last = lines.last().cloned().unwrap_or(Value::Null);
        if last["id"] != Value::Null || last["error"]["data"]["kind"] != "denied" || approver.count() != 2 {
            return Err(format!("denied connection: {lines:?}"));
        }
        let mut s4 = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s4, status)?;
        if lines.len() != 1 || lines[0]["error"]["data"]["kind"] != "denied" || approver.count() != 2 {
            return Err(format!("re-asked after a denial: {lines:?}, dialogs {}", approver.count()));
        }
        // 클라이언트 라이브러리도 거부를 denied 오류로 받는다
        let err = tabripple_agent::client::Client::connect(&p2).and_then(|mut c| c.call("status", json!({}))).err().ok_or("denied client got an answer")?;
        if err.kind != tabripple_agent::Kind::Denied {
            return Err(format!("{err:?}"));
        }
        Ok(format!("dialog title {:?}", d.title))
    })
    .await
    .map_err(|x| x.to_string())??;
    server.stop();
    let _ = std::fs::remove_dir_all(&profile);
    Ok(format!("waiting notice then answer; approval stored; revoke cuts an open connection; denial closes and is not re-asked; {detail}"))
}

/// 허락 물려받기(실제 소켓과 실제 자식 프로세스): 이 시험 프로세스를 "허락한 프로그램"으로 적어 두고, 이 프로세스가 띄운 perl이 소켓에 직접 붙는다.
/// 직접 띄운 자식은 확인 창 없이 들어오고(`tabripple clients`와 동작 기록에 물려받은 것으로 남는다), 허락을 취소하면 열린 연결도 끊긴다.
/// 부모가 끝나 launchd 밑으로 옮겨 간 자식과, 물려받기를 끈 뒤의 자식은 확인 창으로 묻는다.
async fn approved_programs_pass_their_approval_to_children(fx: &Arc<Fixtures>) -> Res {
    use std::io::{BufRead, Write};
    use tabripple_agent::pairing::{Approved, Proc, Signer, Store};
    let e = Env::new(fx).await;
    let profile = short_sock("inherit");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    let store_path = e.dir.join(tabripple_agent::pairing::STORE_FILE);
    // 이 시험 프로세스를 요청한 프로그램으로 하는 허락(확인 창에서 허용한 것과 같은 열쇠)
    let me = tabripple_agent::pairing::inspect(std::process::id() as i32).ok_or("inspect self")?;
    let connector = Proc { pid: 2, ppid: me.pid, path: "/opt/tabripple/tabripple".into(), signer: Signer::Other, args: vec!["tabripple".into(), "mcp".into()], start: me.start };
    let parent = tabripple_agent::pairing::identify(&[connector, me.clone()]).ok_or("identify")?;
    let approval = Approved { id: parent.id.clone(), key: parent.key.clone(), program: parent.program.name.clone(), program_path: parent.program.path.clone(), connector: "tabripple".into(), approved_at: 1, root_script: None };
    let approve_me = {
        let path = store_path.clone();
        move || Store { clients: vec![approval.clone()] }.save(&path)
    };
    approve_me().map_err(|x| x.to_string())?;
    let work = temp_dir("inherit");
    let script = work.join("client.pl");
    // 소켓에 붙어(앞서 TR_DELAY초 기다린다) 줄마다 요청을 보내고 응답(알림 포함)을 그대로 옮긴다. 출력 파일을 주면 status 한 번만 묻는다
    std::fs::write(
        &script,
        r#"use IO::Socket::UNIX; use IO::Handle;
my ($sock, $out) = @ARGV;
select(undef, undef, undef, $ENV{TR_DELAY} || 0);
my $s = IO::Socket::UNIX->new(Type => SOCK_STREAM(), Peer => $sock) or die "connect: $!";
my $o; if ($out) { open($o, '>', $out) or die "open: $!"; } else { $o = \*STDOUT; }
$o->autoflush(1); $s->autoflush(1);
sub ask { my $l = shift; print $s "$l\n"; while (my $r = <$s>) { print $o $r; return if $r =~ /"id"\s*:/; } print $o "EOF\n"; exit 0; }
if ($out) { ask('{"jsonrpc":"2.0","id":1,"method":"status"}'); exit 0; }
while (my $l = <STDIN>) { chomp $l; ask($l); }
"#,
    )
    .map_err(|x| x.to_string())?;
    let (agent, approver, sock, store2) = (e.agent.clone(), e.approver.clone(), path.clone(), store_path.clone());
    let detail = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let status = r#"{"jsonrpc":"2.0","id":1,"method":"status"}"#;
        // 1) 이 프로세스가 직접 띄운 자식: 묻지 않고 받는다
        let mut child = std::process::Command::new("/usr/bin/perl").arg(&script).arg(&sock).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().map_err(|x| x.to_string())?;
        let mut tx = child.stdin.take().ok_or("stdin")?;
        let mut rx = std::io::BufReader::new(child.stdout.take().ok_or("stdout")?);
        let mut exchange = |line: &str| -> Result<Vec<Value>, String> {
            writeln!(tx, "{line}").map_err(|x| x.to_string())?;
            let mut out = Vec::new();
            loop {
                let mut l = String::new();
                if rx.read_line(&mut l).map_err(|x| x.to_string())? == 0 || l.trim() == "EOF" {
                    return Ok(out);
                }
                let v: Value = serde_json::from_str(&l).map_err(|x| format!("{x}: {l}"))?;
                let done = v.get("id").is_some();
                out.push(v);
                if done {
                    return Ok(out);
                }
            }
        };
        let lines = exchange(status)?;
        if lines.len() != 1 || lines[0]["result"].is_null() || approver.count() != 0 {
            return Err(format!("a direct child was not let in silently: {lines:?}, dialogs {}", approver.count()));
        }
        // 2) `tabripple clients`에 물려받은 연결로 보이고(저장하지 않는다), 동작 기록에 물려준 쪽과 함께 남는다
        let live = agent.inherited_clients();
        if live.len() != 1 || live[0].inherited_from != parent.id || live[0].parent_pid != me.pid || !live[0].connector.contains("client.pl") {
            return Err(format!("inherited list: {live:?}"));
        }
        if Store::load(&store2).clients.len() != 1 {
            return Err("the inherited connection was saved as an approval".into());
        }
        let log = agent.read_log().into_iter().filter(|l| l.contains(tabripple_agent::pairing::INHERIT_EVENT)).collect::<Vec<_>>();
        if log.len() != 1 || !log[0].contains(&parent.id) || !log[0].contains(&format!("\"parent_pid\":{}", me.pid)) || log[0].contains("http") {
            return Err(format!("log: {log:?}"));
        }
        // 3) 물려준 허락을 취소하면 열린 연결의 다음 요청부터 끊긴다
        tabripple_agent::pairing::revoke(&store2, "all")?;
        let lines = exchange(status)?;
        let msg = lines.last().and_then(|l| l["error"]["message"].as_str()).unwrap_or("").to_string();
        if lines.last().map(|l| l["error"]["data"]["kind"].clone()) != Some(json!("denied")) || !msg.contains("inherited") {
            return Err(format!("after revoking the parent: {lines:?}"));
        }
        if !agent.inherited_clients().is_empty() {
            return Err(format!("still listed after the revocation: {:?}", agent.inherited_clients()));
        }
        drop(tx);
        let _ = child.wait();
        // 4) 부모가 끝나 launchd 밑으로 옮겨 간 자식(셸이 뒤로 돌리고 먼저 끝난다): 사슬에 허락한 프로그램이 없어 묻는다
        approve_me().map_err(|x| x.to_string())?;
        let out = work.join("orphan.out");
        let cmd = format!("TR_DELAY=0.7 /usr/bin/perl '{}' '{}' '{}' </dev/null >/dev/null 2>&1 &", script.display(), sock.display(), out.display());
        std::process::Command::new("/bin/sh").arg("-c").arg(&cmd).status().map_err(|x| x.to_string())?;
        let end = Instant::now() + Duration::from_secs(10);
        let text = loop {
            let t = std::fs::read_to_string(&out).unwrap_or_default();
            if t.lines().any(|l| l.contains("\"id\"")) || Instant::now() > end {
                break t;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        if !text.contains("pairing.waiting") || !text.contains("\"result\"") || approver.count() != 1 {
            return Err(format!("an orphaned child was not asked: {text:?}, dialogs {}", approver.count()));
        }
        // 5) 물려받기를 끄면 직접 띄운 자식도 묻는다(여기서는 거부한다)
        agent.save_settings(&tabripple_agent::settings::AgentSettings { inherit_clients: false, ..agent.settings() }).map_err(|x| x.to_string())?;
        approver.set(false);
        let out2 = work.join("off.out");
        std::process::Command::new("/usr/bin/perl").arg(&script).arg(&sock).arg(&out2).status().map_err(|x| x.to_string())?;
        let text = std::fs::read_to_string(&out2).unwrap_or_default();
        if !text.contains("pairing.waiting") || !text.contains("denied") || approver.count() != 2 {
            return Err(format!("with inheritance off: {text:?}, dialogs {}", approver.count()));
        }
        Ok(format!("inherited from {} (pid {}) at depth 1", parent.program.name, me.pid))
    })
    .await
    .map_err(|x| x.to_string())??;
    server.stop();
    let _ = std::fs::remove_dir_all(&profile);
    Ok(format!("a direct child got in without a dialog and was listed and logged; revoking the parent cut it; an orphan and inheritance-off were asked; {detail}"))
}

/// 확인 창에 대답하지 못한 채 시간이 지나면 그 연결은 거부되지만 거부로 기억하지 않는다: 만료된 창은 거둬들이고, 같은 프로그램이 다시 연결하면 다시 묻되
/// 1분(여기서는 줄인 간격)에 한 번까지만 묻는다. 시간 초과 뒤에 도착한 대답은 버려진다. 사용자가 직접 거부하면 그대로 10분 동안 다시 묻지 않는다.
async fn a_missed_approval_prompt_is_asked_again_but_an_explicit_denial_stays(fx: &Arc<Fixtures>) -> Res {
    use std::sync::atomic::Ordering::SeqCst;
    let e = Env::new(fx).await;
    let profile = short_sock("pairmiss");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    e.agent.set_prompt_timing(tabripple_agent::PromptTiming { timeout: Duration::from_millis(300), min_gap: Duration::from_millis(2500) });
    e.approver.silent.store(true, SeqCst);
    let store = e.dir.join(tabripple_agent::pairing::STORE_FILE);
    let approver = e.approver.clone();
    let p2 = path.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let status = r#"{"jsonrpc":"2.0","id":1,"method":"status"}"#;
        let msg = |lines: &[Value]| lines.last().and_then(|l| l["error"]["message"].as_str()).unwrap_or("").to_string();
        // 1) 아무도 대답하지 않는다: 거부되지만 사용자의 거부로 기억하지 않고, 만료된 창을 거둔다
        let mut s1 = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s1, status)?;
        let last = lines.last().cloned().unwrap_or(Value::Null);
        if last["error"]["data"]["kind"] != "denied" || !msg(&lines).contains("nobody answered") || approver.count() != 1 || approver.dismissed.load(SeqCst) != 1 {
            return Err(format!("missed prompt: {lines:?}, dialogs {}, dismissed {}", approver.count(), approver.dismissed.load(SeqCst)));
        }
        // 2) 바로 다시 연결해도 창이 쏟아지지 않는다: 간격 안에서는 묻지 않고 거부한다
        let mut s2 = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s2, status)?;
        if lines.last().map(|l| l["error"]["data"]["kind"].clone()) != Some(json!("denied")) || !msg(&lines).contains("try again") || approver.count() != 1 {
            return Err(format!("flood guard: {lines:?}, dialogs {}", approver.count()));
        }
        // 3) 간격이 지나면 다시 묻는다. 시간 초과 뒤에 온 허용(900ms)은 버려졌으므로 허락 목록은 비어 있다
        std::thread::sleep(Duration::from_millis(2700));
        if !tabripple_agent::pairing::Store::load(&store).clients.is_empty() {
            return Err("a late answer after the timeout approved the client".into());
        }
        approver.silent.store(false, SeqCst);
        let mut s3 = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s3, status)?;
        if lines.len() != 2 || lines[1]["result"].is_null() || approver.count() != 2 {
            return Err(format!("asked again after the gap: {lines:?}, dialogs {}", approver.count()));
        }
        // 4) 사용자가 직접 거부하면 간격이 지나도 10분 동안 다시 묻지 않는다
        tabripple_agent::pairing::revoke(&store, "all")?;
        approver.set(false);
        let mut s4 = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s4, status)?;
        if lines.last().map(|l| l["error"]["data"]["kind"].clone()) != Some(json!("denied")) || approver.count() != 3 || approver.dismissed.load(SeqCst) != 1 {
            return Err(format!("explicit deny: {lines:?}, dialogs {}", approver.count()));
        }
        std::thread::sleep(Duration::from_millis(2700));
        let mut s5 = std::os::unix::net::UnixStream::connect(&p2).map_err(|x| x.to_string())?;
        let lines = raw_exchange(&mut s5, status)?;
        if lines.len() != 1 || !msg(&lines).contains("declined") || approver.count() != 3 {
            return Err(format!("denial must stay during the cooldown: {lines:?}, dialogs {}", approver.count()));
        }
        Ok(())
    })
    .await
    .map_err(|x| x.to_string())??;
    server.stop();
    let _ = std::fs::remove_dir_all(&profile);
    Ok("no answer in time: denied for that connection only, expired dialog dismissed, flood guard within the gap, asked again after it, late answer dropped; an explicit denial still holds during the cooldown".into())
}

/// 허락의 기준은 앱이 쥔 기록이다. `tabripple clients revoke`는 실행 중인 앱에 부탁해 취소하고(프로그램 허락 없이, 확인 창 없이),
/// 앱이 꺼져 있으면 파일을 고치지 않고 거절한다. 꺼진 사이 옛 파일을 되돌려 놓아도 취소는 유지된다.
async fn clients_are_revoked_through_the_running_app(fx: &Arc<Fixtures>) -> Res {
    use tabripple_agent::cli::{Command, Global, run_clients};
    use tabripple_agent::pairing::{Approved, Store};
    let e = Env::new(fx).await;
    let ledger = Arc::new(tabripple_core::seal::MemLedger::default());
    let sealer = Arc::new(tabripple_core::seal::Sealer::open(ledger.clone(), false));
    e.agent.set_sealer(sealer.clone());
    let file = e.dir.join(tabripple_agent::pairing::STORE_FILE);
    let mk = |id: &str, name: &str| Approved {
        id: id.into(),
        key: format!("path:/bin/{name} <- (none)"),
        program: name.into(),
        program_path: format!("/bin/{name}"),
        connector: "tabripple".into(),
        approved_at: tabripple_core::util::now_ms(),
        root_script: None,
    };
    let both = Store { clients: vec![mk("1a2b3c4d", "claude"), mk("5e6f7a8b", "codex")] };
    tabripple_agent::lock::write_clients(&file, Some(&sealer), &both).map_err(|x| x.to_string())?;
    let old_file = std::fs::read(&file).map_err(|x| x.to_string())?;
    let profile = short_sock("revoke");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    let (agent, approver) = (e.agent.clone(), e.approver.clone());
    let p2 = path.clone();
    let (file2, both2) = (file.clone(), both.clone());
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let (file, both) = (file2, both2);
        let g = Global { socket: Some(p2.clone()), ..Default::default() };
        let gj = Global { socket: Some(p2.clone()), json: true, ..Default::default() };
        // 앱이 켜져 있다: 목록은 앱의 기록, 파일에만 적은 항목은 보이지 않는다
        let mut forged = both.clone();
        forged.clients.push(mk("deadbeef", "malware"));
        forged.save(&file).map_err(|x| x.to_string())?;
        let list = run_clients(&g, &Command::Clients)?;
        if !list.contains("1a2b3c4d  claude") || !list.contains("5e6f7a8b  codex") || list.contains("malware") {
            return Err(format!("list while the app runs: {list}"));
        }
        let json: Value = serde_json::from_str(&run_clients(&gj, &Command::Clients)?).map_err(|x| x.to_string())?;
        if json["clients"].as_array().map(Vec::len) != Some(2) || json["ignored"] != 1 {
            return Err(format!("json list: {json}"));
        }
        // 취소: 앱이 기록과 파일을 함께 바꾼다. 프로그램 허락도 확인 창도 필요 없다
        let out = run_clients(&g, &Command::Revoke("1a2b".into()))?;
        if out != "revoked 1a2b3c4d  claude" || approver.count() != 0 {
            return Err(format!("revoke: {out:?}, dialogs {}", approver.count()));
        }
        if agent.approved_clients().0.iter().any(|c| c.id == "1a2b3c4d") || Store::load(&file).clients.iter().any(|c| c.id == "1a2b3c4d") {
            return Err("the revoked program is still approved or still in the file".into());
        }
        if run_clients(&g, &Command::Revoke("1a2b".into())).is_ok() || run_clients(&g, &Command::Revoke("".into())).is_ok() {
            return Err("revoking nothing succeeded".into());
        }
        // 사용자용 요청은 허락을 건너뛰지만 다른 요청은 그대로 묻는다: 같은 연결의 첫 일반 요청에서 확인 창이 뜬다
        let mut c = tabripple_agent::client::Client::connect(&p2).map_err(|x| x.message)?;
        c.call("agent.clients", json!({})).map_err(|x| x.message)?;
        if approver.count() != 0 {
            return Err("a user-only request raised the approval dialog".into());
        }
        c.call("status", json!({})).map_err(|x| x.message)?;
        if approver.count() != 1 {
            return Err(format!("a normal request on the same connection must ask: {} dialogs", approver.count()));
        }
        Ok(())
    })
    .await
    .map_err(|x| x.to_string())??;
    // 앱이 멈췄다. 옛 파일(취소 전)을 되돌려 놓아도 취소는 그대로, 명령줄 취소는 거절하고 파일을 고치지 않는다
    server.stop();
    std::fs::write(&file, &old_file).map_err(|x| x.to_string())?;
    let g = Global { socket: Some(path.clone()), ..Default::default() };
    let err = run_clients(&g, &Command::Revoke("5e6f".into())).err().ok_or("revoke succeeded while the app was off")?;
    ensure(err == tabripple_agent::cli::REVOKE_NEEDS_APP, format!("message: {err}"))?;
    ensure(std::fs::read(&file).map_err(|x| x.to_string())? == old_file, "the command line edited the file")?;
    let again = tabripple_core::seal::Sealer::open(ledger.clone(), false);
    let (kept, ignored) = tabripple_agent::lock::read_clients(&file, Some(&again));
    ensure(kept.clients.iter().any(|c| c.id == "5e6f7a8b") && !kept.clients.iter().any(|c| c.id == "1a2b3c4d") && ignored == 1, format!("after the replay: {:?} ignored {ignored}", kept.clients))?;
    // 앱이 꺼져 있을 때의 목록은 파일에서 보여 주되(안내는 표준 오류), 파일을 고치지 않는다
    // (시험의 에이전트 폴더는 소켓 폴더와 달라서 파일을 소켓 폴더에 복사해 둔다. 앱에서는 같은 폴더다)
    let beside_socket = g.agent_dir().join(tabripple_agent::pairing::STORE_FILE);
    std::fs::write(&beside_socket, &old_file).map_err(|x| x.to_string())?;
    ensure(run_clients(&g, &Command::Clients)?.contains("claude"), "the offline list does not show the file")?;
    ensure(std::fs::read(&beside_socket).map_err(|x| x.to_string())? == old_file, "listing edited the file")?;
    let _ = std::fs::remove_dir_all(&profile);
    Ok("list from the app's record; revoke via the socket without a dialog; replayed old file stays revoked; revoke refused while the app is off".into())
}

/// 프로그램 허락 없이 받는 사용자용 요청(`agent.clients`, `agent.clients.revoke`)은 자기 결과만 돌려준다:
/// 에이전트 탭이 막힌 일(주소 조각이 든다)을 싣지도 가져가지도 않아, 허락받은 에이전트가 나중에 그 알림을 그대로 받는다.
async fn clients_rpcs_for_unpaired_callers_leave_notices_alone(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "links.html").await?;
    // 탭이 정책 밖의 주소(allow_local_urls를 끈 설정의 chrome://)로 간다 → 감시가 되돌리고 알림을 쌓는다(도구를 부르지 않아 아무 응답에도 실리지 않았다)
    e.ctl
        .cdp()
        .page(&e.ctl.session_of(&t).unwrap(), "Page.navigate", json!({ "url": "chrome://version" }))
        .await
        .map_err(|x| x.to_string())?;
    // 이동과 되돌림(알림 쌓기)이 끝날 때까지 기다린다. 알림이 쌓였는지는 마지막에 확인한다
    tokio::time::sleep(Duration::from_millis(2500)).await;
    ensure(wait_for(8000, || async { target_url(&e, &t).await.ends_with("links.html") }).await, "the tab was not sent back")?;
    // 허락받지 않은 접속(확인 창이 뜨지 않는다)이 사용자용 요청을 여러 번 보낸다
    let profile = short_sock("notice");
    let path = tabripple_agent::server::socket_path(&profile);
    let server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    let p2 = path.clone();
    let replies = tokio::task::spawn_blocking(move || -> Result<Vec<Value>, String> {
        let mut c = tabripple_agent::client::Client::connect(&p2).map_err(|x| x.message)?;
        let mut out = vec![c.call("agent.clients", json!({})).map_err(|x| x.message)?];
        out.push(c.call("agent.clients", json!({ "tab": "nope", "workspace": "w" })).map_err(|x| x.message)?);
        // 실패하는 취소의 오류에도 알림이 붙지 않는다
        let err = c.call("agent.clients.revoke", json!({ "which": "zzzzzzzz" })).err().ok_or("revoking nothing succeeded")?;
        out.push(json!({ "error": err.message }));
        Ok(out)
    })
    .await
    .map_err(|x| x.to_string())??;
    server.stop();
    let _ = std::fs::remove_dir_all(&profile);
    for r in &replies {
        ensure(!r.to_string().contains("blocked") && !r.to_string().contains("chrome://") && r.get("notice").is_none(), format!("a notice leaked to an unpaired caller: {r}"))?;
    }
    ensure(e.approver.count() == 0, "a user-only request raised the approval dialog")?;
    // 같은 앱 안에서 부른 사용자용 요청(클라이언트 없음)도 같다
    let local = e.call("agent.clients", json!({})).await?;
    ensure(local.get("notice").is_none(), format!("{local}"))?;
    // 알림은 그대로 남아 있어, 허락받은 에이전트의 다음 호출이 받는다
    let list = e.call("tabs.list", json!({})).await?;
    let notes: Vec<&Value> = list["tabs"].as_array().unwrap().iter().filter(|x| x["id"] == t.as_str()).flat_map(|x| x["notice"].as_array().into_iter().flatten()).collect();
    ensure(notes.iter().any(|n| n.as_str().is_some_and(|n| n.contains("blocked") && n.contains("chrome://"))), format!("the pending notice was consumed or lost: {list}"))?;
    Ok("agent.clients and agent.clients.revoke from an unpaired socket client (and from inside the app) carry no notice and leave the pending one for the next tab call".into())
}

async fn clients_refuse_a_squatted_socket(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let profile = short_sock("squat");
    let path = tabripple_agent::server::socket_path(&profile);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|x| x.to_string())?;
    // 같은 사용자의 다른 프로그램(nc, 연결을 계속 받는다)이 소켓 자리를 먼저 차지했다
    let mut squatter = std::process::Command::new("/usr/bin/nc").arg("-lkU").arg(&path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().map_err(|x| x.to_string())?;
    let up = wait_for(5000, || async { path.exists() }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let p2 = path.clone();
    let err = tokio::task::spawn_blocking(move || tabripple_agent::client::Client::connect(&p2).err()).await.map_err(|x| x.to_string())?;
    // 앱 쪽: 살아 있는 주인이 있으면 시작하지 않고 그 실행 파일을 알린다
    let r = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await;
    let _ = squatter.kill();
    let _ = squatter.wait();
    let _ = std::fs::remove_dir_all(&profile);
    let err = err.ok_or("the client trusted a socket owned by nc")?;
    ensure(up && err.kind == tabripple_agent::Kind::Denied && err.message.contains("/usr/bin/nc") && err.message.contains("Nothing was sent"), format!("{err:?}"))?;
    let msg = r.err().map(|x| x.to_string()).unwrap_or_default();
    ensure(msg.contains("/usr/bin/nc"), format!("server did not name the squatter: {msg:?}"))?;
    Ok(format!("client: {}; server: {msg}", err.message))
}

async fn egress_lock_asks_before_data_leaves(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"login_sites": ["127.0.0.1"]}"#)).await;
    e.approver.set(false);
    // 기본(잠금 끔): 로그인 허용 사이트를 읽은 뒤에도 다른 사이트로 데이터가 실린 이동을 묻지 않는다
    let t = e.call("tabs.open", json!({ "url": e.fx.url("page2.html"), "workspace": "x" })).await?["tab"].as_str().unwrap_or("").to_string();
    e.call("page.goto", json!({ "tab": t, "url": e.fx.alt_url("page2.html?d=lock-off") })).await?;
    ensure(e.approver.count() == 0 && e.call("status", json!({})).await?["egress_locked"] == false, "the egress lock acted while it is off by default")?;
    // 켜면(egress_lock_minutes) 잠금 전: 다른 사이트(localhost)로 데이터가 실린 이동도 묻지 않는다
    e.settings(r#"{"login_sites": ["127.0.0.1"], "egress_lock_minutes": 60}"#);
    e.call("page.goto", json!({ "tab": t, "url": e.fx.alt_url("page2.html?d=before-lock") })).await?;
    ensure(e.approver.count() == 0 && e.call("status", json!({})).await?["egress_locked"] == false, "asked or locked before anything logged-in was read")?;
    // 로그인 허용 사이트(127.0.0.1)의 페이지를 열면 잠긴다
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("page2.html") })).await?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == true, "opening a login site did not engage the lock")?;
    // 잠금 중: 다른 사이트로 쿼리가 실린 이동 → 묻고, 거부되면 막는다
    let (kind, msg) = e.fail("page.goto", json!({ "tab": t, "url": e.fx.alt_url("page2.html?d=secret-data") })).await?;
    ensure(kind == "denied" && msg.contains("egress lock") && e.approver.count() == 1, format!("{kind}: {msg}"))?;
    ensure(e.approver.last().is_some_and(|d| d.body.contains("localhost")), "the dialog did not name the destination")?;
    let (kind, _) = e.fail("tabs.open", json!({ "url": e.fx.alt_url("page2.html?d=1"), "workspace": "other" })).await?;
    ensure(kind == "denied", "another workspace was a way around the lock")?;
    let (kind, _) = e.fail("web.read", json!({ "url": e.fx.alt_url("light-article.html?d=1") })).await?;
    ensure(kind == "denied", "web_read was a way around the lock")?;
    // 데이터가 없는 이동과 허용 사이트로의 이동은 묻지 않는다
    let n = e.approver.count();
    e.call("page.goto", json!({ "tab": t, "url": e.fx.alt_url("form.html") })).await?;
    e.call("page.goto", json!({ "tab": t, "url": e.fx.url("page2.html?q=fine") })).await?;
    ensure(e.approver.count() == n, "asked for a payload-free or login-site navigation")?;
    // 다른 사이트 페이지에 입력 → 묻는다. 허용하면 그 사이트는 다시 묻지 않는다
    e.call("page.goto", json!({ "tab": t, "url": e.fx.alt_url("form.html") })).await?;
    let s = e.snapshot(&t).await?;
    let name = ref_of(&s, "textbox \"Your name\"")?;
    let (kind, _) = e.fail("page.type", json!({ "tab": t, "ref": name, "text": "secret" })).await?;
    ensure(kind == "denied", "typing into another site was not stopped")?;
    e.approver.set(true);
    e.call("page.type", json!({ "tab": t, "ref": name, "text": "allowed" })).await?;
    let asked = e.approver.count();
    e.call("page.type", json!({ "tab": t, "ref": name, "text": "again" })).await?;
    ensure(e.approver.count() == asked, "asked again for a site the user allowed")?;
    let log = e.agent.read_log().join("\n");
    ensure(log.contains("egress lock refused") && !log.contains("secret-data"), "refusal not logged or payload logged")?;
    Ok(format!("{} dialogs: query navigation, other workspace and web_read refused; plain links and login sites free; typing asked once per site", e.approver.count()))
}

async fn egress_lock_engages_when_a_workspace_shares_the_users_profile(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    // 잠금을 끄면(기본) 공유 프로필에서 읽어도 아무 일이 없다
    let t = e.open("shared", "page2.html").await?;
    e.call("page.read", json!({ "tab": t })).await?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == false, "the lock engaged while egress_lock_minutes is 0")?;
    // 격리된 작업공간에서 읽는 것은 사용자의 로그인이 아니므로(로그인 허용 사이트가 아니면) 잠그지 않는다
    e.settings(r#"{"isolate_workspaces": true, "egress_lock_minutes": 60}"#);
    let iso = e.open("iso", "page2.html").await?;
    for m in ["page.read", "page.snapshot", "page.screenshot"] {
        e.call(m, json!({ "tab": iso })).await?;
    }
    ensure(e.call("status", json!({})).await?["egress_locked"] == false, "reading an isolated workspace engaged the lock")?;
    // 사용자의 프로필을 같이 쓰는 작업공간(기본)에서 읽으면 잠긴다
    e.settings(r#"{"egress_lock_minutes": 60}"#);
    let shared = e.open("shared2", "page2.html").await?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == false, "opening a page engaged the lock")?;
    e.call("page.read", json!({ "tab": shared })).await?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == true, "reading in a workspace on the user's profile did not engage the lock")?;
    // 잠금 중: 다른 사이트로 데이터를 실은 이동은 묻고, 거부되면 막는다
    e.approver.set(false);
    let (kind, msg) = e.fail("page.goto", json!({ "tab": shared, "url": e.fx.alt_url("page2.html?d=secret-data") })).await?;
    ensure(kind == "denied" && msg.contains("egress lock") && e.approver.count() == 1, format!("{kind}: {msg}"))?;
    Ok("lock off by default; isolated reads free; shared-profile read engages the lock and a query navigation to another site is asked".into())
}

async fn cookies_removed_from_the_profile_leave_the_workspace(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let port = echo_server();
    let echo = format!("http://127.0.0.1:{port}/echo");
    e.browser("Storage.setCookies", json!({ "cookies": [
        { "name": "sid", "value": "user-session", "domain": "127.0.0.1", "path": "/", "httpOnly": true },
        { "name": "keep", "value": "also-here", "domain": "127.0.0.1", "path": "/" },
        { "name": "theirs", "value": "localhost-only", "domain": "localhost", "path": "/" },
    ] })).await?;
    e.settings(r#"{"isolate_workspaces": true, "login_sites": ["127.0.0.1", "localhost"]}"#);
    let t = e.open("iso", "page2.html").await?;
    e.call("page.goto", json!({ "tab": t, "url": echo })).await?;
    let text = e.read_text(&t).await?;
    ensure(text.contains("sid=user-session") && text.contains("keep=also-here"), format!("granted cookies were not copied: {text}"))?;
    let ctx = e.context_of(&t).await.ok_or("no context")?;
    // 사용자가 쿠키 하나를 지운다(지난 만료 시각으로 덮어쓰기): 다음 이동 때 작업공간에서도 빠진다
    e.browser("Storage.setCookies", json!({ "cookies": [{ "name": "sid", "value": "gone", "domain": "127.0.0.1", "path": "/", "expires": 1.0 }] })).await?;
    e.call("page.goto", json!({ "tab": t, "url": echo })).await?;
    let text = e.read_text(&t).await?;
    ensure(!text.contains("sid=") && text.contains("keep=also-here"), format!("a deleted cookie stayed, or a kept one went: {text}"))?;
    // 다른 허용 사이트(localhost)의 쿠키는 그대로다
    let theirs = e.browser("Storage.getCookies", json!({ "browserContextId": ctx })).await?.to_string();
    ensure(theirs.contains("localhost-only"), "another grant's cookie was cleared")?;
    // 허용 사이트의 쿠키를 모두 지우면 빈 묶음으로도 작업공간이 비워진다
    e.browser("Storage.setCookies", json!({ "cookies": [{ "name": "keep", "value": "gone", "domain": "127.0.0.1", "path": "/", "expires": 1.0 }] })).await?;
    e.call("page.goto", json!({ "tab": t, "url": echo })).await?;
    let text = e.read_text(&t).await?;
    ensure(text.contains("cookie=[]"), format!("an emptied cookie set stayed in the workspace: {text}"))?;
    let theirs = e.browser("Storage.getCookies", json!({ "browserContextId": ctx })).await?.to_string();
    ensure(theirs.contains("localhost-only"), "another grant's cookie was cleared by the empty set")?;
    Ok("a cookie removed from the profile is removed from the workspace on the next navigation; emptied set clears; other grants untouched".into())
}

async fn workspace_made_cookies_survive_a_change_of_another_grants_cookies(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let port = echo_server();
    let (mail, docs) = (format!("http://mail.shared-test.localhost:{port}/echo"), format!("http://docs.shared-test.localhost:{port}/echo"));
    e.browser("Storage.setCookies", json!({ "cookies": [
        { "name": "mail-sid", "value": "m1", "domain": "mail.shared-test.localhost", "path": "/" },
        { "name": "mail-pref", "value": "p1", "domain": "mail.shared-test.localhost", "path": "/" },
        { "name": "docs-sid", "value": "d1", "domain": "docs.shared-test.localhost", "path": "/" },
        { "name": "profile-shared", "value": "s1", "domain": ".shared-test.localhost", "path": "/" },
    ] })).await?;
    e.settings(r#"{"isolate_workspaces": true, "login_sites": ["mail.shared-test.localhost", "docs.shared-test.localhost"]}"#);
    let t = e.open("iso", "page2.html").await?;
    e.call("page.goto", json!({ "tab": t, "url": mail })).await?;
    let text = e.read_text(&t).await?;
    ensure(text.contains("mail-sid=m1") && text.contains("mail-pref=p1") && text.contains("profile-shared=s1"), format!("granted cookies were not copied: {text}"))?;
    let ctx = e.context_of(&t).await.ok_or("no context")?;
    // 작업공간에서 Docs에 로그인했다: 두 허용 사이트가 같이 쓰는 상위 도메인에 작업공간만의 세션 쿠키가 생긴다
    e.browser("Storage.setCookies", json!({ "browserContextId": ctx, "cookies": [
        { "name": "ws-session", "value": "docs-login", "domain": ".shared-test.localhost", "path": "/" },
        { "name": "ws-docs-host", "value": "docs-only", "domain": "docs.shared-test.localhost", "path": "/" },
    ] })).await?;
    // 사용자 프로필의 Mail 쿠키 값이 바뀐다: 사용자 쪽에서 사라진 것이 없으므로 작업공간만의 쿠키는 그대로여야 한다
    e.browser("Storage.setCookies", json!({ "cookies": [{ "name": "mail-sid", "value": "m2", "domain": "mail.shared-test.localhost", "path": "/" }] })).await?;
    e.call("page.goto", json!({ "tab": t, "url": mail })).await?;
    let text = e.read_text(&t).await?;
    ensure(text.contains("mail-sid=m2") && text.contains("ws-session=docs-login"), format!("a changed profile cookie dropped the workspace's own cookie: {text}"))?;
    e.call("page.goto", json!({ "tab": t, "url": docs })).await?;
    let text = e.read_text(&t).await?;
    ensure(text.contains("docs-sid=d1") && text.contains("ws-session=docs-login") && text.contains("ws-docs-host=docs-only"), format!("the Docs login was lost: {text}"))?;
    // 사용자가 Mail 쿠키 하나와 상위 도메인 쿠키를 프로필에서 지운다: 복사했던 것이므로 작업공간에서도 빠지고, 작업공간이 만든 것은 남는다
    e.browser("Storage.setCookies", json!({ "cookies": [
        { "name": "mail-pref", "value": "gone", "domain": "mail.shared-test.localhost", "path": "/", "expires": 1.0 },
        { "name": "profile-shared", "value": "gone", "domain": ".shared-test.localhost", "path": "/", "expires": 1.0 },
    ] })).await?;
    e.call("page.goto", json!({ "tab": t, "url": mail })).await?;
    let text = e.read_text(&t).await?;
    ensure(!text.contains("mail-pref=") && !text.contains("profile-shared="), format!("a cookie the user deleted stayed in the workspace: {text}"))?;
    ensure(text.contains("mail-sid=m2") && text.contains("ws-session=docs-login"), format!("a kept or workspace-made cookie went: {text}"))?;
    e.call("page.goto", json!({ "tab": t, "url": docs })).await?;
    let text = e.read_text(&t).await?;
    ensure(text.contains("docs-sid=d1") && text.contains("ws-session=docs-login") && text.contains("ws-docs-host=docs-only") && !text.contains("profile-shared="), format!("Docs cookies after the deletion: {text}"))?;
    Ok("a changed or deleted profile cookie of one grant expires only cookies copied earlier; a workspace-made cookie on the shared parent domain survives".into())
}

async fn activity_is_summarised_per_workspace(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("alpha", "page2.html?token=SHOULD-NOT-BE-LOGGED").await?;
    e.call("page.read", json!({ "tab": t })).await?;
    e.open("beta", "form.html").await?;
    let _ = e.fail("page.goto", json!({ "tab": t, "url": "file:///etc/hosts" })).await?;
    let log = e.agent.read_log().join("\n");
    ensure(!log.contains("SHOULD-NOT-BE-LOGGED") && !log.contains("page2.html") && !log.contains("/etc/hosts"), format!("a URL reached agent.log: {log}"))?;
    let raw = std::fs::read_to_string(e.agent.log_path()).map_err(|x| x.to_string())?;
    ensure(!raw.contains("alpha") && !raw.contains("127.0.0.1"), "agent.log is not encrypted on disk")?;
    let sum = tabripple_agent::audit::summarize(&log, None);
    let a = sum.get("alpha").ok_or(format!("no alpha in {sum:?}"))?;
    ensure(a.methods.get("page.read") == Some(&1) && a.outcomes.get("denied") == Some(&1) && a.sites.contains("127.0.0.1"), format!("{a:?}"))?;
    ensure(sum.contains_key("beta"), "beta missing")?;
    // `tabripple activity`: 명령줄은 키가 없어 앱에 소켓으로 묻고, 앱이 풀어 요약한 것을 받는다
    let profile = short_sock("activity");
    let path = tabripple_agent::server::socket_path(&profile);
    let _server = tabripple_agent::server::serve(e.agent.clone(), path.clone()).await.map_err(|x| x.to_string())?;
    let (text, only_beta) = tokio::task::spawn_blocking(move || -> Result<(String, String), String> {
        let g = tabripple_agent::cli::Global { socket: Some(path.clone()), ..Default::default() };
        let gj = tabripple_agent::cli::Global { socket: Some(path), json: true, ..Default::default() };
        Ok((tabripple_agent::cli::run_activity(&g, None)?, tabripple_agent::cli::run_activity(&gj, Some("beta"))?))
    })
    .await
    .map_err(|x| x.to_string())??;
    ensure(text.contains("alpha: ") && text.contains("beta: ") && text.contains("127.0.0.1") && !text.contains("SHOULD-NOT"), format!("cli activity: {text}"))?;
    let jb: Value = serde_json::from_str(&only_beta).map_err(|x| format!("{x}: {only_beta}"))?;
    ensure(jb.get("beta").is_some() && jb.get("alpha").is_none(), format!("cli activity beta --json: {only_beta}"))?;
    let _ = std::fs::remove_dir_all(&profile);
    Ok(text.replace('\n', " / "))
}

// ---- 설정 화면(`tabripple://settings/`) ----

/// 시험에서 설정 화면이 서는 주소(제품은 CEF 스킴 핸들러가 `tabripple://settings/`로 내준다).
const SB: &str = "http://tabripple.invalid/s/";

/// 설정 화면 주소를 `Fetch`로 가로채 `SettingsSite`가 답하게 하는 시험용 서버. 동결 화면은 `FetchServer`가 그대로 맡는다.
struct SettingsFetch {
    inner: FetchServer,
    site: Arc<std::sync::OnceLock<Arc<SettingsSite>>>,
}

impl PageServer for SettingsFetch {
    fn base(&self) -> &str {
        self.inner.base()
    }

    fn attach_before_navigate(&self) -> bool {
        true
    }

    fn attach<'a>(&'a self, cdp: &'a Cdp, session: &'a str) -> std::pin::Pin<Box<dyn Future<Output = tabripple_core::error::Result<()>> + Send + 'a>> {
        // 부르는 즉시 보낸다(`PageServer::attach`): 멈춰 선 채 붙은 페이지는 답을 기다리지 않고 출발한다
        let patterns = json!([{ "urlPattern": format!("{}*", self.inner.base()) }, { "urlPattern": format!("{SB}*") }]);
        let reply = cdp.page_now(session, "Fetch.enable", json!({ "patterns": patterns }));
        Box::pin(async move {
            reply.await?;
            Ok(())
        })
    }

    fn handle<'a>(&'a self, cdp: &'a Cdp, ev: &'a Event) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let url = ev.params.pointer("/request/url").and_then(Value::as_str).unwrap_or("");
            if ev.method != "Fetch.requestPaused" || !url.starts_with(SB) {
                return self.inner.handle(cdp, ev).await;
            }
            let (Some(session), Some(rid), Some(site)) = (ev.session.as_deref(), ev.params.get("requestId").and_then(Value::as_str), self.site.get()) else { return };
            let method = ev.params.pointer("/request/method").and_then(Value::as_str).unwrap_or("GET");
            let mut body = Vec::new();
            for entry in ev.params.pointer("/request/postDataEntries").and_then(Value::as_array).into_iter().flatten() {
                if let Some(b) = entry.get("bytes").and_then(Value::as_str).and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok()) {
                    body.extend(b);
                }
            }
            let r = site.respond(&SettingsRequest { method, url, body: &body });
            let headers: Vec<Value> = r.headers.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect();
            let mut p = json!({ "requestId": rid, "responseCode": r.status, "responseHeaders": headers });
            if !r.body.is_empty() {
                p["body"] = json!(base64::engine::general_purpose::STANDARD.encode(&r.body));
            }
            let _ = cdp.page(session, "Fetch.fulfillRequest", p).await;
        })
    }
}

/// 탭의 페이지에서 식을 평가하고 약속이면 기다린다.
async fn eval_await(e: &Env, tab: &str, expr: &str) -> Result<Value, String> {
    let s = e.ctl.session_of(tab).map_err(|x| x.to_string())?;
    let r = e.ctl.cdp().page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true, "awaitPromise": true })).await.map_err(|x| x.to_string())?;
    Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

/// 식이 true가 될 때까지(이동 중의 오류는 아직으로 본다).
async fn becomes_true(e: &Env, tab: &str, expr: &str) -> bool {
    wait_for(10_000, || async { matches!(eval_await(e, tab, expr).await, Ok(Value::Bool(true))) }).await
}

/// 설정 화면에서 누르기: 선택자의 첫 요소를 누른다.
async fn press(e: &Env, tab: &str, selector: &str) -> Result<(), String> {
    let ok = eval_await(e, tab, &format!("(()=>{{const b=document.querySelector({});if(!b)return false;b.click();return true}})()", serde_json::to_string(selector).unwrap())).await?;
    ensure(ok == Value::Bool(true), format!("nothing to press: {selector}"))
}

/// 웹 페이지가 설정 화면으로 보내는 요청(POST 본문, 가로챈 주소). 보냈다는 것만 돌려준다(응답은 읽지 못한다).
fn web_post(path: &str, query: &str, body: &str) -> String {
    format!(
        "fetch({}, {{method:'POST',mode:'no-cors',headers:{{'content-type':'application/x-www-form-urlencoded'}},body:{}}}).then(()=>'sent').catch(x=>String(x))",
        serde_json::to_string(&format!("{SB}{path}{query}")).unwrap(),
        serde_json::to_string(body).unwrap()
    )
}

/// 설정은 설정 화면의 양식으로만 바뀐다: 웹 페이지가 보낸 요청(열쇠 없음·틀린 열쇠·GET·본문 밖의 열쇠)은 아무것도 바꾸지 못하고,
/// 화면 자신의 양식(저장·추가·삭제·허용 취소·지우기)은 실제 값을 바꾸어 다시 그린 화면에 보이며 다시 켠 뒤에도 이어진다.
/// AI 설정 파일을 앱 밖에서 넓히면 적용되지 않고 화면이 알린다.
async fn settings_page_changes_only_through_its_own_forms(fx: &Arc<Fixtures>) -> Res {
    let slot: Arc<std::sync::OnceLock<Arc<SettingsSite>>> = Arc::default();
    let e = {
        let slot = slot.clone();
        Env::build(fx, |_| {}, None, move |site| Arc::new(SettingsFetch { inner: FetchServer::new(site), site: slot })).await
    };
    // 키체인 대신 메모리 기록(다시 켠 앱은 같은 기록을 이어 받는다)
    let ledger = Arc::new(tabripple_core::seal::MemLedger::default());
    let sealer = Arc::new(tabripple_core::seal::Sealer::open(ledger.clone(), false));
    e.agent.set_sealer(sealer.clone());
    let site = SettingsSite::new(SB, e.agent.clone());
    let _ = slot.set(site.clone());
    let data = e.ctl.settings().data_dir;
    let clients_file = e.dir.join(tabripple_agent::pairing::STORE_FILE);
    // 허락한 프로그램 하나(설정 화면의 허용 취소 시험)
    let approved = tabripple_agent::pairing::Approved {
        id: "1a2b3c4d".into(),
        key: "team:ABCDE12345/com.example.agent <- (none)".into(),
        program: "example-agent".into(),
        program_path: "/Applications/Example.app/Contents/MacOS/example-agent".into(),
        connector: "tabripple".into(),
        approved_at: tabripple_core::util::now_ms(),
        root_script: None,
    };
    tabripple_agent::lock::write_clients(&clients_file, Some(&sealer), &tabripple_agent::pairing::Store { clients: vec![approved] }).map_err(|x| x.to_string())?;

    // 설정 탭과 웹 페이지 탭
    let page = e.ctl.open(SB, false).await.map_err(|x| x.to_string())?;
    ensure(wait_for(10_000, || async { e.view(&page).is_some_and(|v| v.attached && !v.loading && v.url.starts_with(SB)) }).await, "settings tab did not load")?;
    let shown = becomes_true(&e, &page, "!!document.querySelector('input[name=t]')").await;
    let doc = eval_await(&e, &page, "location.href + ' | ' + document.title + ' | ' + document.body.innerText.slice(0, 120)").await.unwrap_or(Value::Null);
    ensure(shown, format!("the settings page did not render: {doc}"))?;
    let token = eval_await(&e, &page, "document.querySelector('input[name=t]').value").await?.as_str().unwrap_or("").to_string();
    ensure(token.len() == 32 && token.chars().all(|c| c.is_ascii_hexdigit()), format!("token {token:?}"))?;
    let web = user_open(&e, &fx.url("page2.html"), None).await?;

    // 1. 웹 페이지가 보낸 요청은 아무것도 바꾸지 못한다
    let before = (e.ctl.prefs(), e.agent.settings(), e.agent.approved_clients().0.len());
    let actions = [
        ("never-add", "d=evil.example.com"),
        ("never-remove", "d=mail.google.com"),
        ("live-forget", "h=x.com"),
        // 체크 상자가 빠진 전송은 자동 감지를 끄는 요청이다
        ("live-detect", ""),
        ("memory", "budget=0"),
        ("ai", "egress=0&busy=60&allow_eval=1&allow_local_urls=1&control_user_tabs=1&login_sites=bank.com"),
        ("ai-reseal", ""),
        ("client-revoke", "id=1a2b3c4d"),
        ("wipe", "confirm=yes"),
    ];
    let wrong = "0".repeat(32);
    for (path, payload) in actions {
        let sent = [
            // 열쇠 없음, 틀린 열쇠, 본문 밖(주소)에 실린 열쇠
            eval_await(&e, &web, &web_post(path, "", payload)).await?,
            eval_await(&e, &web, &web_post(path, "", &format!("{payload}&t={wrong}"))).await?,
            eval_await(&e, &web, &web_post(path, &format!("?t={token}"), payload)).await?,
            // GET: 열쇠를 알아도(주소에 실어도) 일이 일어나지 않는다
            eval_await(&e, &web, &format!("fetch({}, {{mode:'no-cors'}}).then(()=>'sent').catch(x=>String(x))", serde_json::to_string(&format!("{SB}{path}?{payload}&t={token}")).unwrap())).await?,
        ];
        ensure(sent.iter().all(|s| s == "sent"), format!("{path}: the requests were not sent: {sent:?}"))?;
    }
    // 웹 페이지의 양식 전송(탭 이동)도 같다: 열쇠가 없어 403 화면이 뜬다
    eval_await(&e, &web, &format!(
        "(()=>{{const f=document.createElement('form');f.method='post';f.action={};for(const [k,v] of [['budget','0'],['deep','1']]){{const i=document.createElement('input');i.name=k;i.value=v;f.appendChild(i)}}document.body.appendChild(f);f.submit();return 'submitted'}})()",
        serde_json::to_string(&format!("{SB}memory")).unwrap()
    ))
    .await?;
    ensure(becomes_true(&e, &web, &format!("location.href.startsWith({}) && document.body.innerText.includes('확인할 수 없어')", serde_json::to_string(&format!("{SB}memory")).unwrap())).await, "the form navigation did not reach the refusal page")?;
    // 웹 페이지는 설정 화면을 읽어 열쇠를 가져가지 못한다(출처가 다른 읽기는 막힌다)
    let read = eval_await(&e, &user_open(&e, &fx.url("page2.html"), None).await?, &format!("fetch({}).then(r=>r.text()).then(t=>'read:'+t.length).catch(x=>'blocked:'+x.name)", serde_json::to_string(SB).unwrap())).await?;
    ensure(read.as_str().is_some_and(|s| s.starts_with("blocked:")), format!("a web page could read the settings page: {read}"))?;
    // 같은 요청을 서버에 직접 보내 상태 코드를 확인한다
    let r = |method: &str, path: &str, body: &str| site.respond(&SettingsRequest { method, url: &format!("{SB}{path}"), body: body.as_bytes() }).status;
    ensure(r("POST", "memory", "budget=0") == 403 && r("POST", "memory", &format!("budget=0&t={wrong}")) == 403, "a post without the token is not refused")?;
    ensure(r("GET", &format!("memory?budget=0&t={token}"), "") == 405 && r("POST", "", &format!("t={token}")) == 405 && r("GET", "nope", "") == 404, "wrong methods or paths are not refused")?;
    let after = (e.ctl.prefs(), e.agent.settings(), e.agent.approved_clients().0.len());
    ensure(before == after, format!("a web page changed settings: {before:?} -> {after:?}"))?;
    ensure(!e.dir.join("agent.json").exists(), "agent.json was written by a refused request")?;
    // 지우기도 일어나지 않았다
    let _ = eval_await(&e, &page, "location.reload(), 'x'").await;
    ensure(becomes_true(&e, &page, "document.body.innerText.includes('재우지 않을 사이트') && !document.body.innerText.includes('지웠어요') && !document.body.innerText.includes('지우는 중')").await, "the page shows a wipe that nobody asked for")?;

    // 2. 화면 자신의 양식은 실제 값을 바꾼다. 메모리
    eval_await(&e, &page, "(()=>{const f=document.querySelector('form[action$=\"/memory\"]');f.querySelector('select[name=budget]').value='800';f.querySelector('input[name=deep]').checked=false;f.querySelector('input[name=archive]').checked=true;f.querySelector('select[name=max_tabs]').value='50';return true})()").await?;
    ensure(!e.ctl.settings().auto_archive && !e.ctl.prefs().auto_archive, "automatic archiving is on before anyone turned it on")?;
    press(&e, &page, "form[action$=\"/memory\"] button[type=submit]").await?;
    ensure(wait_for(10_000, || async { e.ctl.prefs().budget_mb == 800 && !e.ctl.prefs().deep_sleep }).await, "memory form did not change the settings")?;
    ensure(e.ctl.settings().deep_freeze_ms == 0 && e.ctl.settings().budget_mb == 800, "the controller did not take the new values")?;
    ensure(e.ctl.settings().auto_archive && e.ctl.settings().max_tabs == 50 && e.ctl.prefs().auto_archive, format!("archive settings: {:?}", e.ctl.prefs()))?;
    ensure(
        becomes_true(&e, &page, "document.querySelector('select[name=budget]').value==='800' && !document.querySelector('input[name=deep]').checked && document.querySelector('input[name=archive]').checked && document.querySelector('select[name=max_tabs]').value==='50' && document.body.innerText.includes('메모리 설정을 저장했어요.')").await,
        "the page does not show the saved memory settings with a result line",
    )?;
    // 3. 재우지 않을 사이트 추가·삭제
    eval_await(&e, &page, "(()=>{document.querySelector('form[action$=\"/never-add\"] input[name=d]').value='https://News.Example.org/path?x=1';return true})()").await?;
    press(&e, &page, "form[action$=\"/never-add\"] button[type=submit]").await?;
    ensure(wait_for(10_000, || async { e.ctl.prefs().never_freeze.iter().any(|d| d == "news.example.org") }).await, "never-add did not add the normalized domain")?;
    ensure(becomes_true(&e, &page, "document.body.innerText.includes('news.example.org') && document.body.innerText.includes('재우지 않을 사이트에 추가했어요')").await, "the page does not list the new domain")?;
    press(&e, &page, "form[action$=\"/never-remove\"] input[name=d][value=\"mail.google.com\"] ~ button").await?;
    ensure(wait_for(10_000, || async { !e.ctl.prefs().never_freeze.iter().any(|d| d == "mail.google.com") }).await, "never-remove did not remove the domain")?;
    ensure(e.ctl.settings().never_freeze == e.ctl.prefs().never_freeze, "the controller policy differs from the saved list")?;
    // 4. AI 조종: 저장은 파일과 키체인 기록을 함께 바꾼다
    eval_await(&e, &page, "(()=>{const f=document.querySelector('form[action$=\"/ai\"]');f.querySelector('input[name=allow_eval]').checked=false;f.querySelector('input[name=allow_local_urls]').checked=false;f.querySelector('input[name=control_user_tabs]').checked=false;f.querySelector('input[name=read_user_tabs]').checked=false;f.querySelector('select[name=egress]').value='30';f.querySelector('textarea[name=sensitive_sites]').value='bank.example\\nmail.example/inbox';return true})()").await?;
    // 새 기본값: 처음 화면에서 내 탭 조작, 로컬 파일 열기, 자바스크립트 실행이 켜져 있었다
    ensure(e.agent.settings().allow_eval && e.agent.settings().allow_local_urls && e.agent.settings().control_user_tabs, "the new defaults are not on before the first save")?;
    press(&e, &page, "form[action$=\"/ai\"] button[type=submit]").await?;
    ensure(wait_for(10_000, || async { !e.agent.settings().allow_eval }).await, "the AI form did not change the settings")?;
    let s = e.agent.settings();
    ensure(!s.read_user_tabs && !s.control_user_tabs && s.egress_lock_minutes == 30 && s.sensitive_sites == vec!["bank.example", "mail.example/inbox"] && !s.allow_local_urls && s.share_user_profile, format!("{s:?}"))?;
    ensure(e.dir.join("agent.json").exists() && sealer.recorded() && !e.dir.join("agent.json.seal").exists(), "the settings were not written and recorded")?;
    ensure(
        becomes_true(&e, &page, "!document.querySelector('input[name=allow_eval]').checked && !document.querySelector('input[name=control_user_tabs]').checked && !document.querySelector('input[name=read_user_tabs]').checked && document.querySelector('select[name=egress]').value==='30' && document.body.innerText.includes('AI 제어 설정을 저장했어요.')").await,
        "the page does not show the saved AI settings",
    )?;
    // 5. 앱 밖에서 파일을 넓히면 적용되지 않고 화면이 알린다(좁히는 변경은 받는다)
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(e.dir.join("agent.json")).map_err(|x| x.to_string())?).map_err(|x| x.to_string())?;
    file["allow_local_urls"] = json!(true);
    file["control_user_tabs"] = json!(true);
    file["allow_eval"] = json!(true);
    file["hide_user_tab_values"] = json!(true);
    std::fs::write(e.dir.join("agent.json"), file.to_string()).map_err(|x| x.to_string())?;
    let s = e.agent.settings();
    ensure(!s.allow_local_urls && !s.control_user_tabs && !s.allow_eval && s.hide_user_tab_values, format!("outside edit: {s:?}"))?;
    let _ = eval_await(&e, &page, "location.reload(), 'x'").await;
    ensure(becomes_true(&e, &page, "!!document.querySelector('form[action$=\"/ai-reseal\"]') && document.body.innerText.includes('앱 외부에서 AI 설정 파일이 변경된 것을')").await, "the page did not report the outside edit")?;
    press(&e, &page, "form[action$=\"/ai-reseal\"] button[type=submit]").await?;
    ensure(wait_for(10_000, || async { e.agent.settings_state().ignored.is_empty() }).await, "reseal did not clear the notice")?;
    let s = e.agent.settings();
    ensure(s.hide_user_tab_values && !s.allow_eval && !s.allow_local_urls, format!("after reseal: {s:?}"))?;
    ensure(!std::fs::read_to_string(e.dir.join("agent.json")).map_err(|x| x.to_string())?.contains("\"allow_local_urls\": true"), "reseal did not rewrite the file")?;
    // 파일을 비워 써도(`{}`) 저장한 보호는 기본값으로 풀리지 않는다: 숨길 사이트와 전송 확인은 그대로이고 화면이 알린다
    let kept_file = std::fs::read_to_string(e.dir.join("agent.json")).map_err(|x| x.to_string())?;
    std::fs::write(e.dir.join("agent.json"), "{}").map_err(|x| x.to_string())?;
    let s = e.agent.settings();
    ensure(s.sensitive_sites == vec!["bank.example", "mail.example/inbox"] && s.egress_lock_minutes == 30 && !s.read_user_tabs, format!("an empty agent.json released saved protection: {s:?}"))?;
    ensure(!e.agent.settings_state().ignored.is_empty(), "the empty file was not reported")?;
    std::fs::write(e.dir.join("agent.json"), kept_file).map_err(|x| x.to_string())?;
    ensure(e.agent.settings_state().ignored.is_empty(), "the restored file is still reported")?;
    // 6. 허용한 프로그램의 취소
    ensure(becomes_true(&e, &page, "document.body.innerText.includes('example-agent') && document.body.innerText.includes('/Applications/Example.app') && document.body.innerText.includes('ABCDE12345')").await, "the approved program is not listed with its signer and path")?;
    press(&e, &page, "form[action$=\"/client-revoke\"] button[type=submit]").await?;
    ensure(wait_for(10_000, || async { e.agent.approved_clients().0.is_empty() }).await, "revoke did not remove the program")?;
    ensure(!tabripple_agent::pairing::Store::load(&clients_file).clients.iter().any(|c| c.id == "1a2b3c4d"), "the revoked program is still in the approval file")?;
    // 7. 데이터 지우기: 확인 화면을 거쳐야 한다
    press(&e, &page, "#wipe a.button").await?;
    ensure(becomes_true(&e, &page, "location.search==='?confirm=wipe' && !!document.querySelector('form[action$=\"/wipe\"] input[name=confirm][value=yes]')").await, "the confirm page did not open")?;
    press(&e, &page, "form[action$=\"/wipe\"] button.danger").await?;
    ensure(becomes_true(&e, &page, "document.body.innerText.includes('탭리플 데이터를 지웠어요.') && document.body.innerText.includes('탭 사본 0개') && document.body.innerText.includes('보관함 항목 0개')").await, "the wipe result is not shown")?;

    // 8. 다시 켠 앱: 같은 열쇠로 저장한 값이 그대로 이어진다
    let prefs = tabripple_core::settings::UserPrefs::load(&e.ctl.vault(), &data).ok_or("prefs file did not open")?;
    ensure(prefs.budget_mb == 800 && !prefs.deep_sleep && prefs.auto_archive && prefs.max_tabs == 50 && prefs.never_freeze == vec!["news.example.org"], format!("{prefs:?}"))?;
    let again = tabripple_core::seal::Sealer::open(ledger.clone(), false);
    let st = tabripple_agent::lock::read_settings(&e.dir, Some(&again));
    ensure(st.effective == e.agent.settings() && st.ignored.is_empty() && !st.effective.allow_eval && !st.effective.control_user_tabs, format!("{st:?}"))?;
    Ok("web posts/gets/forms/reads change nothing; the page's own forms save memory, domains, AI settings, revoke and wipe; outside widening is refused".into())
}

// ---- 세션별 지금 탭 ----

/// 시험용 클라이언트: 프로그램 이름과 실행(pid)이 세션을 가른다.
fn client(program: &str, pid: i32) -> tabripple_agent::pairing::ClientId {
    use tabripple_agent::consent::ProgramLabel;
    let label = |n: &str| ProgramLabel { name: n.into(), signature: "개발자 서명 없음".into(), path: format!("/bin/{n}") };
    tabripple_agent::pairing::ClientId { key: format!("path:/bin/{program} <- (none)"), id: format!("{pid:08x}"), program: label(program), connector: label("tabripple"), session: format!("{program}:{pid}") }
}

impl Env {
    async fn call_as(&self, c: &tabripple_agent::pairing::ClientId, method: &str, params: Value) -> Result<Value, String> {
        self.agent.call_as(Some(c.clone()), method, params).await.map_err(|e| format!("{}: {}", e.kind.as_str(), e.message))
    }

    async fn fail_as(&self, c: &tabripple_agent::pairing::ClientId, method: &str, params: Value) -> Result<(String, String), String> {
        match self.agent.call_as(Some(c.clone()), method, params).await {
            Ok(v) => Err(format!("{method} unexpectedly succeeded: {v}")),
            Err(e) => Ok((e.kind.as_str().to_string(), e.message)),
        }
    }

    async fn open_as(&self, c: &tabripple_agent::pairing::ClientId, ws: &str, path: &str) -> Result<String, String> {
        let v = self.call_as(c, "tabs.open", json!({ "url": self.fx.url(path), "workspace": ws })).await?;
        v["tab"].as_str().map(String::from).ok_or_else(|| "no tab".to_string())
    }

    async fn url_of_read(&self, c: &tabripple_agent::pairing::ClientId, params: Value) -> Result<String, String> {
        Ok(self.call_as(c, "page.read", params).await?["url"].as_str().unwrap_or("").to_string())
    }
}

/// 탭을 지정하지 않은 호출이 쓰는 "지금 탭"은 클라이언트 세션마다, 작업공간마다 따로다: 두 에이전트(또는 한 에이전트의 두 세션)가 같은 앱을 써도 서로의 탭을 집지 않는다.
async fn the_current_tab_belongs_to_each_session_and_workspace(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let (a, b, c) = (client("claude", 100), client("claude", 200), client("codex", 300));
    // 같은 작업공간 w에서 두 세션이 각자 탭을 연다
    let ta = e.open_as(&a, "w", "form.html").await?;
    let tb = e.open_as(&b, "w", "page2.html").await?;
    ensure(ta != tb, "both sessions got the same tab")?;
    let (ua, ub) = (e.url_of_read(&a, json!({})).await?, e.url_of_read(&b, json!({})).await?);
    ensure(ua.ends_with("/form.html") && ub.ends_with("/page2.html"), format!("A reads {ua}, B reads {ub}: each session must get its own current tab"))?;
    // 세션 A의 다른 작업공간: 지정하지 않으면 마지막에 쓴 작업공간의 탭, workspace를 주면 그 작업공간의 탭
    let tax = e.open_as(&a, "x", "long.html").await?;
    ensure(e.url_of_read(&a, json!({})).await?.ends_with("/long.html"), "A's no-tab call must follow the workspace it used last")?;
    ensure(e.url_of_read(&a, json!({ "workspace": "w" })).await?.ends_with("/form.html"), "workspace=w must pick A's own current tab there")?;
    ensure(e.url_of_read(&a, json!({ "workspace": "x" })).await?.ends_with("/long.html"), "workspace=x")?;
    // 지정해서 쓴 탭이 그 작업공간의 지금 탭이 되고, 마지막 작업공간도 그쪽이 된다
    e.call_as(&a, "page.snapshot", json!({ "tab": ta })).await?;
    ensure(e.url_of_read(&a, json!({})).await?.ends_with("/form.html"), "using a tab by id makes it the current one")?;
    // B는 x를 쓴 적이 없다: A가 연 탭이 있어도 B의 지금 탭이 아니다. 오류가 이유를 말한다
    let none = e.fail_as(&b, "page.read", json!({ "workspace": "x" })).await?;
    ensure(none.0 == "invalid" && none.1.contains("no tab given") && none.1.contains("other sessions"), format!("{none:?}"))?;
    // 처음 보는 세션(다른 프로그램)은 지금 탭이 없다. 에이전트 탭이 있어도 남의 것을 집지 않는다
    let fresh = e.fail_as(&c, "page.snapshot", json!({})).await?;
    ensure(fresh.0 == "invalid" && fresh.1.contains("no current tab") && fresh.1.contains("other sessions or clients"), format!("{fresh:?}"))?;
    // 다른 세션의 탭도 id로 지정하면 쓴다(허락된 범위에서)
    let cross = e.call_as(&c, "page.read", json!({ "tab": tb })).await?;
    ensure(cross["url"].as_str().is_some_and(|u| u.ends_with("/page2.html")), format!("{cross}"))?;
    // 그렇게 써도 B의 지금 탭은 그대로, C는 이제 그 탭이 자기 지금 탭이다
    ensure(e.url_of_read(&b, json!({})).await?.ends_with("/page2.html"), "B's current tab changed because C used it by id")?;
    ensure(e.url_of_read(&c, json!({})).await?.ends_with("/page2.html"), "C's current tab after naming it")?;
    // 목록: 이 세션의 지금 탭에만 current 표시가 붙는다
    let list_a = e.call_as(&a, "tabs.list", json!({})).await?;
    let cur = |list: &Value, id: &str| list["tabs"].as_array().unwrap().iter().find(|t| t["id"] == id).map(|t| t["current"] == true).unwrap_or(false);
    ensure(cur(&list_a, &ta) && cur(&list_a, &tax) && !cur(&list_a, &tb), format!("A's current marks: {list_a}"))?;
    let list_b = e.call_as(&b, "tabs.list", json!({})).await?;
    ensure(cur(&list_b, &tb) && !cur(&list_b, &ta) && !cur(&list_b, &tax), format!("B's current marks: {list_b}"))?;
    // 세션의 지금 탭이 닫히면 이 세션이 연 탭이 하나뿐일 때만 그것으로 이어진다
    e.call_as(&b, "tabs.close", json!({ "tab": tb })).await?;
    let gone = e.fail_as(&b, "page.read", json!({})).await?;
    ensure(gone.0 == "invalid" && gone.1.contains("no tab given"), format!("B after its tab closed: {gone:?}"))?;
    let tb2 = e.open_as(&b, "w", "result.html").await?;
    e.call_as(&a, "page.read", json!({})).await?;
    ensure(e.url_of_read(&b, json!({})).await?.ends_with("/result.html") && !tb2.is_empty(), "B follows its new tab")?;
    // 클라이언트 없는 호출(앱 안, 라이브러리)은 예전처럼 하나의 세션이다
    let local = e.open("w", "page2.html").await?;
    ensure(e.call("page.read", json!({})).await?["tab"] == local.as_str(), "calls without a client share one session")?;
    ensure(e.url_of_read(&a, json!({ "workspace": "x" })).await?.ends_with("/long.html"), "A is unaffected by the local session")?;
    Ok("current tab is per client session and per workspace; explicit tab= still crosses sessions; lists mark only the caller's current tab".into())
}

// ---- 대화 상자 ----

async fn click_text(e: &Env, tab: &str, needle: &str) -> Result<Value, String> {
    let s = e.snapshot(tab).await?;
    let r = ref_of(&s, needle)?;
    e.call("page.click", json!({ "tab": tab, "ref": r })).await
}

async fn page_status(e: &Env, tab: &str) -> String {
    eval_in(e, tab, "document.getElementById('out').textContent").await.ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

/// 자바스크립트 대화 상자는 목록과 오류에 드러나고, 에이전트가 답할 때만 답한다(저절로 받아들이지 않는다).
async fn javascript_dialogs_are_listed_blocking_and_answered_only_by_the_agent(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "dialogs.html").await?;
    // alert: 누른 호출이 멈추지 않고 막혔다고 알린다
    let t0 = Instant::now();
    let blocked = match click_text(&e, &t, "button \"Show alert\"").await {
        Ok(v) => return Err(format!("the click that opened an alert reported success: {v}")),
        Err(m) => m,
    };
    ensure(blocked.starts_with("blocked:") && blocked.contains("alert dialog") && blocked.contains("Heads up") && blocked.contains("dialog accept"), format!("{blocked}"))?;
    ensure(t0.elapsed() < Duration::from_secs(8), format!("the blocked click took {:?}", t0.elapsed()))?;
    // 목록에 보인다
    let list = e.call("tabs.list", json!({ "workspace": "w" })).await?;
    let row = list["tabs"].as_array().unwrap().iter().find(|x| x["id"] == t.as_str()).cloned().ok_or("tab not listed")?;
    ensure(row["dialog"]["type"] == "alert" && row["dialog"]["message"] == "Heads up", format!("{row}"))?;
    ensure(tabripple_agent::render::render("tabs.list", &list).contains("BLOCKED by alert dialog"), "the rendered list does not say why the tab is blocked")?;
    // 다른 도구는 이유를 대며 실패한다
    for (m, p) in [("page.snapshot", json!({ "tab": t })), ("page.read", json!({ "tab": t })), ("page.eval", json!({ "tab": t, "expression": "1" })), ("page.screenshot", json!({ "tab": t }))] {
        let r = e.fail(m, p).await?;
        ensure(r.0 == "blocked" && r.1.contains("alert") && r.1.contains("Heads up"), format!("{m}: {r:?}"))?;
    }
    // 저절로 받아들이지 않는다: 한참 지나도 그대로다
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let still = e.call("page.dialog", json!({ "tab": t })).await?;
    ensure(still["pending"] == true && still["dialogs"][0]["type"] == "alert", format!("{still}"))?;
    ensure(tabripple_agent::render::render("page.dialog", &still).contains("alert dialog open: \"Heads up\""), "render")?;
    // 글자는 prompt에만, 답하는 말이 틀리면 거절
    let wrong = e.fail("page.dialog", json!({ "tab": t, "action": "accept", "text": "x" })).await?;
    ensure(wrong.0 == "invalid" && wrong.1.contains("alert"), format!("{wrong:?}"))?;
    let bad = e.fail("page.dialog", json!({ "tab": t, "action": "explode" })).await?;
    ensure(bad.0 == "invalid", format!("{bad:?}"))?;
    let done = e.call("page.dialog", json!({ "tab": t, "action": "accept" })).await?;
    ensure(done["handled"] == "accept" && done["type"] == "alert", format!("{done}"))?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "alert done" }).await, "the page did not continue after the alert was accepted")?;
    ensure(e.call("page.dialog", json!({ "tab": t })).await?["pending"] == false, "the dialog is still listed after it was answered")?;
    e.snapshot(&t).await?;
    let none = e.fail("page.dialog", json!({ "tab": t, "action": "accept" })).await?;
    ensure(none.0 == "failed" && none.1.contains("no JavaScript dialog"), format!("{none:?}"))?;

    // confirm: 취소하면 false, 확인하면 true
    let r = click_text(&e, &t, "button \"Show confirm\"").await;
    ensure(r.is_err_and(|m| m.contains("confirm dialog") && m.contains("Really?")), "confirm did not block")?;
    e.call("page.dialog", json!({ "tab": t, "action": "dismiss" })).await?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "confirm:false" }).await, format!("dismissed confirm gave {:?}", page_status(&e, &t).await))?;
    let _ = click_text(&e, &t, "button \"Show confirm\"").await;
    e.call("page.dialog", json!({ "tab": t, "action": "accept" })).await?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "confirm:true" }).await, format!("accepted confirm gave {:?}", page_status(&e, &t).await))?;

    // prompt: 기본 글자가 보이고, 글자로 답할 수 있다
    let _ = click_text(&e, &t, "button \"Show prompt\"").await;
    let p = e.call("page.dialog", json!({ "tab": t })).await?;
    ensure(p["dialogs"][0]["type"] == "prompt" && p["dialogs"][0]["message"] == "Your name?" && p["dialogs"][0]["default_prompt"] == "Grace", format!("{p}"))?;
    let ans = e.call("page.dialog", json!({ "tab": t, "action": "accept", "text": "Ada" })).await?;
    ensure(ans["answer"] == "Ada", format!("{ans}"))?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "prompt:Ada" }).await, format!("prompt answer gave {:?}", page_status(&e, &t).await))?;
    // 글자 없이 받아들이면 페이지의 기본 글자
    let _ = click_text(&e, &t, "button \"Show prompt\"").await;
    let def = e.call("page.dialog", json!({ "tab": t, "action": "accept" })).await?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "prompt:Grace" }).await, format!("default answer gave {:?}", page_status(&e, &t).await))?;
    // 응답도 페이지가 받은 답(기본 글자)을 알린다
    ensure(def["answer"] == "Grace" && tabripple_agent::render::render("page.dialog", &def).contains("with the answer \"Grace\""), format!("the default answer is not reported: {def}"))?;
    let _ = click_text(&e, &t, "button \"Show prompt\"").await;
    e.call("page.dialog", json!({ "tab": t, "action": "dismiss" })).await?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "prompt:null" }).await, "dismissed prompt is null")?;

    // beforeunload: 이동을 가로막는 확인 창. 취소하면 머물고 받아들이면 떠난다
    click_text(&e, &t, "button \"Guard on\"").await?;
    let r = click_text(&e, &t, "link \"Leave page\"").await;
    let msg = r.err().ok_or("leaving a guarded page did not open a beforeunload dialog")?;
    ensure(msg.contains("beforeunload"), format!("{msg}"))?;
    e.call("page.dialog", json!({ "tab": t, "action": "dismiss" })).await?;
    tokio::time::sleep(Duration::from_millis(600)).await;
    ensure(e.view(&t).is_some_and(|v| v.url.ends_with("/dialogs.html")), "dismissing beforeunload should stay on the page")?;
    let _ = click_text(&e, &t, "link \"Leave page\"").await;
    e.call("page.dialog", json!({ "tab": t, "action": "accept" })).await?;
    ensure(wait_for(8000, || async { e.view(&t).is_some_and(|v| v.url.ends_with("/page2.html")) }).await, "accepting beforeunload should leave the page")?;
    // 사용자 탭 조작을 끈 설정에서는 답하는 것도 조작이라 거절하고 보기만 된다
    Ok("alert/confirm/prompt/beforeunload: listed with type, message and default text, every tool fails with kind blocked, nothing is answered automatically, accept/dismiss/text work".into())
}

/// 첫 대화 상자에 답하는 사이 페이지가 곧바로 두 번째를 띄워도, 두 번째는 장부에 남아 목록과 오류에 보이고 따로 답할 수 있다.
async fn answering_one_dialog_does_not_erase_the_next_one(fx: &Arc<Fixtures>) -> Res {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            tabripple_agent::pageops::test_delay_forgetting_dialogs(0);
        }
    }
    let e = Env::new(fx).await;
    let t = e.open("w", "dialogs-chain.html").await?;
    // 답한 뒤 장부를 지우기 전에 잠시 멈춰, 그 사이에 페이지가 두 번째 대화 상자를 띄우게 한다(늘 일어나는 틈은 아니라서 넓혀서 본다)
    tabripple_agent::pageops::test_delay_forgetting_dialogs(500);
    let _reset = Reset;
    for round in 0..3 {
        let r = click_text(&e, &t, "button \"Show two alerts\"").await;
        ensure(r.is_err_and(|m| m.starts_with("blocked:") && m.contains("first")), format!("round {round}: the click did not report the first alert"))?;
        let done = e.call("page.dialog", json!({ "tab": t, "action": "accept" })).await?;
        ensure(done["message"] == "first", format!("round {round}: {done}"))?;
        // 답이 끝난 바로 뒤의 장부가 최종이다: 두 번째가 떠 있다면 보여야 한다
        let shown = wait_for(5000, || async { e.call("page.dialog", json!({ "tab": t })).await.is_ok_and(|v| v["pending"] == true && v["dialogs"][0]["message"] == "second") }).await;
        ensure(shown, format!("round {round}: the second dialog is open in the page but missing from the list"))?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let blocked = e.fail("page.snapshot", json!({ "tab": t })).await?;
        ensure(blocked.0 == "blocked" && blocked.1.contains("second"), format!("round {round}: {blocked:?}"))?;
        let done = e.call("page.dialog", json!({ "tab": t, "action": "accept" })).await?;
        ensure(done["message"] == "second", format!("round {round}: {done}"))?;
        ensure(wait_for(5000, || async { page_status(&e, &t).await == "both done" }).await, format!("round {round}: the page did not finish"))?;
        ensure(e.call("page.dialog", json!({ "tab": t })).await?["pending"] == false, format!("round {round}: a dialog is still listed after both were answered"))?;
        eval_in(&e, &t, "document.getElementById('out').textContent='idle'").await?;
    }
    Ok("3 rounds of an alert followed at once by another, with the ledger cleanup held back 500 ms: the second stays listed after the first is answered".into())
}

/// 사용자 탭 조작을 끄면 대화 상자에 답하는 것도 조작이다(보기만 된다).
async fn answering_a_dialog_on_a_user_tab_needs_control(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"control_user_tabs": false, "read_user_tabs": true}"#)).await;
    let user = e.ctl.list_tabs().into_iter().next().ok_or("no user tab")?.id;
    let list = e.call("page.dialog", json!({ "tab": user })).await?;
    ensure(list["pending"] == false, format!("{list}"))?;
    let denied = e.fail("page.dialog", json!({ "tab": user, "action": "accept" })).await?;
    ensure(denied.0 == "denied", format!("{denied:?}"))?;
    Ok("list works on a user tab, accept is denied while control_user_tabs is off".into())
}

// ---- 파일 올리기 ----

fn write_file(dir: &std::path::Path, name: &str, body: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p.to_string_lossy().to_string()
}

/// 파일 올리기: 파일 선택칸에는 바로, 맞춤 올리기 단추·라벨은 선택 창을 가로채서. 경로는 있는 일반 파일이어야 한다.
async fn upload_attaches_files_to_inputs_and_choosers(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "upload.html").await?;
    let dir = temp_dir("upload-files");
    let a = write_file(&dir, "a.txt", "alpha-content");
    let b = write_file(&dir, "b.csv", "x,y\n1,2\n");
    let s = e.snapshot(&t).await?;

    // 1) 여러 개를 받는 선택칸: 셀렉터로 직접
    let r = e.call("page.upload", json!({ "tab": t, "selector": "#multi", "paths": [a, b] })).await?;
    ensure(r["via"] == "input" && r["attached"] == true && r["uploaded"].as_array().map(Vec::len) == Some(2), format!("{r}"))?;
    ensure(r["page_sees"][0]["name"] == "a.txt" && r["page_sees"][1]["name"] == "b.csv" && r["page_sees"][0]["size"] == 13, format!("{r}"))?;
    ensure(r["uploaded"][0]["bytes"] == 13 && r["accept"] == ".txt,.csv", format!("{r}"))?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "multi:a.txt,b.csv" }).await, format!("the page's change handler saw {:?}", page_status(&e, &t).await))?;
    let body = eval_in(&e, &t, "document.getElementById('body').textContent").await?;
    ensure(body == "alpha-content", format!("the page read {body:?} from the file"))?;
    let text = tabripple_agent::render::render("page.upload", &r);
    ensure(text.contains("a.txt (13 bytes)") && text.contains("file list now shows: a.txt, b.csv"), text)?;

    // 2) 한 개만 받는 칸에 둘: 거절하고 아무것도 붙이지 않는다
    let many = e.fail("page.upload", json!({ "tab": t, "selector": "#one", "paths": [a, b] })).await?;
    ensure(many.0 == "invalid" && many.1.contains("accepts one file"), format!("{many:?}"))?;
    ensure(eval_in(&e, &t, "document.getElementById('one').files.length").await? == 0, "a refused upload still attached files")?;
    // ref로도 된다(스냅샷의 ref): 한 개
    let one_ref = ref_of(&s, "Pick one")?;
    let r = e.call("page.upload", json!({ "tab": t, "ref": one_ref, "paths": [b] })).await?;
    ensure(r["via"] == "input" && r["attached"] == true, format!("{r}"))?;
    // 파일 하나는 목록 대신 글 하나로도 준다(예전부터 받던 형식): 인자 형식 검사가 막지 않는다
    let r = e.call("page.upload", json!({ "tab": t, "selector": "#one", "paths": a.clone() })).await?;
    ensure(r["attached"] == true && r["page_sees"][0]["name"] == "a.txt", format!("a single string path: {r}"))?;

    // 3) 숨은 파일 선택칸을 여는 맞춤 단추: 눌러 선택 창이 열리면 거기에 붙인다(선택 창은 화면에 뜨지 않는다)
    let pick = ref_of(&s, "button \"Choose a file\"")?;
    let r = e.call("page.upload", json!({ "tab": t, "ref": pick, "paths": [a] })).await?;
    ensure(r["via"] == "chooser" && r["attached"] == true && r["page_sees"][0]["name"] == "a.txt", format!("{r}"))?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "hid:a.txt" }).await, format!("chooser upload gave {:?}", page_status(&e, &t).await))?;
    // 한 개만 받는 선택 창에 둘
    let two = e.fail("page.upload", json!({ "tab": t, "selector": "#pick", "paths": [a, b] })).await?;
    ensure(two.0 == "invalid" && two.1.contains("accepts one file"), format!("{two:?}"))?;
    // 라벨을 눌러 여는 선택 창(여러 개 허용)
    let r = e.call("page.upload", json!({ "tab": t, "selector": "#lab", "paths": [a, b] })).await?;
    ensure(r["via"] == "chooser" && r["page_sees"].as_array().map(Vec::len) == Some(2), format!("{r}"))?;
    ensure(wait_for(5000, || async { page_status(&e, &t).await == "hid2:a.txt,b.csv" }).await, format!("label chooser gave {:?}", page_status(&e, &t).await))?;
    // 선택 창을 여는 단추가 아니면 알려 준다(가로채기는 꺼진다)
    let none = e.fail("page.upload", json!({ "tab": t, "selector": "#plain", "paths": [a] })).await?;
    ensure(none.0 == "failed" && none.1.contains("did not open a file chooser"), format!("{none:?}"))?;
    // 성공해도 실패해도 가로채기는 꺼져 있다: 켠 횟수만큼 껐고 마지막은 끄기다
    let calls = e.sent_calls("Page.setInterceptFileChooserDialog");
    let on = calls.iter().filter(|c| c.1["enabled"] == true).count();
    ensure(on > 0 && calls.len() == on * 2 && calls.last().is_some_and(|c| c.1["enabled"] == false), format!("{} on, {} calls in all", on, calls.len()))?;

    // 4) 경로 검사: 상대 경로, 없는 파일, 폴더, 데이터 폴더 안의 파일은 한꺼번에 이유를 대고 아무것도 올리지 않는다
    let secret = write_file(e.dir.parent().unwrap(), "cookies.sqlite", "not for pages");
    let sub = dir.to_string_lossy().to_string();
    let bad = e.fail("page.upload", json!({ "tab": t, "selector": "#multi", "paths": ["relative.txt", format!("{sub}/missing.txt"), sub, secret] })).await?;
    ensure(bad.0 == "invalid" && bad.1.starts_with("nothing was uploaded:"), format!("{bad:?}"))?;
    for want in ["not an absolute path", "missing.txt\" cannot be read", "is a folder", "inside TabRipple's data folder"] {
        ensure(bad.1.contains(want), format!("{want:?} missing from {}", bad.1))?;
    }
    let empty = e.fail("page.upload", json!({ "tab": t, "selector": "#multi", "paths": [] })).await?;
    ensure(empty.0 == "invalid" && empty.1.contains("paths is required"), format!("{empty:?}"))?;
    // 조작을 끄면 사용자 탭에는 올릴 수 없다
    e.settings(r#"{"control_user_tabs": false}"#);
    let user = e.ctl.list_tabs().into_iter().find(|x| !e.agent.is_agent_tab(&x.id)).map(|x| x.id).ok_or("no user tab")?;
    let denied = e.fail("page.upload", json!({ "tab": user, "selector": "body", "paths": [a] })).await?;
    ensure(denied.0 == "denied", format!("{denied:?}"))?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok("file inputs by ref/selector, hidden inputs via an intercepted chooser (button and label), page-visible file list verified, bad paths refused together, one-file inputs refuse several".into())
}

/// 파일은 최상위 문서가 아니라 선택칸이 든 프레임이 받는다: 유출 잠금 중에는 그 프레임과 위의 모든 프레임이 허용 사이트여야 하고, 아니면 사용자에게 묻는다.
async fn upload_asks_for_every_frame_that_receives_the_files(fx: &Arc<Fixtures>) -> Res {
    let dir = temp_dir("upload-frames");
    let a = write_file(&dir, "a.txt", "alpha-content");
    let login = r#"{"login_sites": ["127.0.0.1"], "egress_lock_minutes": 60}"#;

    // 1) 허용 사이트(127.0.0.1)의 페이지 안에 허용하지 않은 사이트(localhost)의 iframe이 있다: 최상위 문서만 보면 묻지 않고 붙는다
    let e = Env::with(fx, |_| {}, Some(login)).await;
    e.approver.set(false);
    let t = e.open("w", "upload-frames.html").await?;
    ensure(wait_for(8000, || async { e.ctl.child_frames(&t).len() == 1 }).await, format!("cross-site iframe never attached: {:?}", e.ctl.child_frames(&t)))?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == true, "opening a login site did not engage the lock")?;
    let s = e.snapshot(&t).await?;
    let (input, choose) = (ref_of(&s, "Frame file")?, ref_of(&s, "button \"Frame choose\"")?);
    ensure(e.approver.count() == 0, "asked before anything was uploaded")?;
    let denied = e.fail("page.upload", json!({ "tab": t, "ref": input, "paths": [a] })).await?;
    ensure(denied.0 == "denied" && denied.1.contains("egress lock"), format!("{denied:?}"))?;
    ensure(e.approver.count() == 1 && e.approver.last().is_some_and(|d| d.body.contains("localhost")), "the dialog did not name the frame's site")?;
    // 숨은 선택칸을 여는 단추도 같다
    let denied = e.fail("page.upload", json!({ "tab": t, "ref": choose, "paths": [a] })).await?;
    ensure(denied.0 == "denied" && e.approver.count() == 2, format!("chooser: {denied:?} after {} questions", e.approver.count()))?;
    ensure(!e.snapshot(&t).await?.contains("fi:a.txt"), "a refused upload still attached the file to the frame")?;
    // 허용하면 붙고, 그 사이트는 다시 묻지 않는다
    e.approver.set(true);
    let r = e.call("page.upload", json!({ "tab": t, "ref": input, "paths": [a] })).await?;
    ensure(r["via"] == "input" && r["attached"] == true && e.approver.count() == 3, format!("{r}"))?;
    ensure(wait_for(5000, || async { e.snapshot(&t).await.is_ok_and(|s| s.contains("fi:a.txt")) }).await, "the frame never saw the file")?;
    // 허용한 사이트의 프레임에서 선택 창을 여는 단추: 더 묻지 않는다. (다른 프로세스 iframe 안에서는 크로미움이 선택 창 열림을 알리지 않아 붙지 못할 수 있다: 그건 이 시험이 보는 것이 아니다)
    let r = e.call("page.upload", json!({ "tab": t, "ref": choose, "paths": [a] })).await;
    ensure(r.as_ref().err().is_none_or(|m| !m.contains("egress lock")) && e.approver.count() == 3, format!("{r:?} after {} questions", e.approver.count()))?;
    drop(e);

    // 2) 허용 사이트의 페이지 > 허용하지 않은 사이트의 iframe > 허용 사이트의 iframe: 선택칸이 든 프레임은 허용 사이트여도 사이에 낀 프레임이 허용되지 않았으면 묻는다
    let e = Env::with(fx, |_| {}, Some(login)).await;
    e.approver.set(false);
    let t = e.open("w", "upload-nested.html").await?;
    ensure(wait_for(8000, || async { e.ctl.child_frames(&t).len() >= 2 }).await, format!("nested iframes never attached: {:?}", e.ctl.child_frames(&t)))?;
    let s = e.snapshot(&t).await?;
    let input = ref_of(&s, "Frame file")?;
    let denied = e.fail("page.upload", json!({ "tab": t, "ref": input, "paths": [a] })).await?;
    ensure(denied.0 == "denied" && denied.1.contains("egress lock") && e.approver.count() == 1, format!("{denied:?} after {} questions", e.approver.count()))?;
    ensure(e.approver.last().is_some_and(|d| d.body.contains("localhost")), "the dialog did not name the middle frame's site")?;
    e.approver.set(true);
    let r = e.call("page.upload", json!({ "tab": t, "ref": input, "paths": [a] })).await?;
    ensure(r["attached"] == true, format!("{r}"))?;
    drop(e);

    // 3) 허용하지 않은 사이트(localhost)의 프레임이 스스로 만든 blob:https/http 문서로 옮겨 갔다: 주소는 blob:이지만 출처는 그 사이트라서 똑같이 묻는다
    let e = Env::with(fx, |_| {}, Some(login)).await;
    e.approver.set(false);
    let t = e.open("w", "upload-blob.html").await?;
    ensure(wait_for(8000, || async { e.ctl.child_frames(&t).len() == 1 }).await, format!("cross-site iframe never attached: {:?}", e.ctl.child_frames(&t)))?;
    ensure(wait_for(8000, || async { e.snapshot(&t).await.is_ok_and(|s| s.contains("Blob file")) }).await, "the frame never moved to its blob: document")?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == true, "opening a login site did not engage the lock")?;
    let input = ref_of(&e.snapshot(&t).await?, "Blob file")?;
    let denied = e.fail("page.upload", json!({ "tab": t, "ref": input, "paths": [a] })).await?;
    ensure(denied.0 == "denied" && denied.1.contains("egress lock") && e.approver.count() == 1, format!("blob: frame was not asked: {denied:?} after {} questions", e.approver.count()))?;
    ensure(e.approver.last().is_some_and(|d| d.body.contains("localhost")), "the dialog did not name the blob: frame's real site")?;
    ensure(!e.snapshot(&t).await?.contains("bf:a.txt"), "a refused upload still attached the file to the blob: frame")?;
    e.approver.set(true);
    let r = e.call("page.upload", json!({ "tab": t, "ref": input, "paths": [a] })).await?;
    ensure(r["attached"] == true, format!("{r}"))?;
    drop(e);

    // 4) 허용 사이트의 페이지가 품은 data: 문서: 출처가 불투명해 어느 사이트로 갈지 말할 수 없으니 허용으로 바뀌지 않고 막는다
    let e = Env::with(fx, |_| {}, Some(login)).await;
    e.approver.set(true);
    let t = e.open("w", "upload-data.html").await?;
    ensure(wait_for(8000, || async { e.snapshot(&t).await.is_ok_and(|s| s.contains("Data file")) }).await, "the data: frame's input never showed")?;
    let input = ref_of(&e.snapshot(&t).await?, "Data file")?;
    let denied = e.fail("page.upload", json!({ "tab": t, "ref": input, "paths": [a] })).await?;
    ensure(denied.0 == "denied" && denied.1.contains("egress lock") && denied.1.contains("opaque"), format!("data: frame was not refused: {denied:?}"))?;
    drop(e);

    // 5) 허용 사이트의 페이지가 품은 sandbox="allow-scripts" iframe: 주소는 허용 사이트의 blob:이거나 허용 사이트의 주소지만 문서의 출처는 불투명하다.
    //    주소로 허용 사이트로 오인하면 확인 없이 올라가므로, 허용(approver=true)이어도 막아야 한다
    let e = Env::with(fx, |_| {}, Some(login)).await;
    e.approver.set(true);
    let t = e.open("w", "upload-sandbox.html").await?;
    ensure(
        wait_for(8000, || async { e.snapshot(&t).await.is_ok_and(|s| s.contains("Sandbox blob file") && s.contains("Sandbox url file")) }).await,
        "the sandboxed frames' inputs never showed",
    )?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == true, "opening a login site did not engage the lock")?;
    let s = e.snapshot(&t).await?;
    for label in ["Sandbox blob file", "Sandbox url file"] {
        let input = ref_of(&s, label)?;
        let denied = e.fail("page.upload", json!({ "tab": t, "ref": input, "paths": [a] })).await?;
        ensure(denied.0 == "denied" && denied.1.contains("egress lock") && denied.1.contains("opaque"), format!("{label}: sandboxed frame was not refused: {denied:?}"))?;
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok("an unapproved child frame, a frame between two approved ones, and a blob: document an unapproved frame made for itself make the upload ask (input and chooser); a data: frame and a sandboxed (opaque-origin) blob:/same-site frame inside an approved page are refused as opaque; an approved site is not asked again".into())
}

/// 선택 창 가로채기는 올리기 호출이 어떻게 끝나든 꺼진다: 대화 상자가 떠서 호출이 취소돼도 남지 않는다(남으면 사용자가 손으로 고르는 파일 선택 창이 삼켜진다).
async fn a_cancelled_chooser_upload_turns_interception_off(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "upload-dialog.html").await?;
    let dir = temp_dir("upload-cancel");
    let a = write_file(&dir, "a.txt", "alpha-content");
    let pick = ref_of(&e.snapshot(&t).await?, "button \"Choose after asking\"")?;
    let err = e.fail("page.upload", json!({ "tab": t, "ref": pick, "paths": [a] })).await?;
    ensure(err.0 == "blocked" && err.1.contains("alert"), format!("{err:?}"))?;
    let calls = e.sent_calls("Page.setInterceptFileChooserDialog");
    ensure(calls.first().is_some_and(|c| c.1["enabled"] == true), "the upload never turned interception on")?;
    // 취소된 호출이 스스로 끈다(대화 상자는 일부러 열어 둔다: 답하면 페이지가 진짜 선택 창을 열려 한다)
    let off = wait_for(3000, || async { e.sent_calls("Page.setInterceptFileChooserDialog").last().is_some_and(|c| c.1["enabled"] == false) }).await;
    let calls = e.sent_calls("Page.setInterceptFileChooserDialog");
    ensure(off, format!("interception was left on after the dialog cancelled the upload: {calls:?}"))?;
    ensure(calls.first().map(|c| &c.0) == calls.last().map(|c| &c.0), "interception was turned off on another session than it was turned on")?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok("a dialog that cancels a chooser upload still sends the interception-off command to the same session".into())
}

// ---- 쉬는 시간 ----

/// 쉬는 시간은 기본 5분이고, 쓸 때마다 늘어나며, 진행 중인 호출은 그 내내 보호되고, `hold`는 더 오래 붙들고 `release`로 푼다.
async fn the_busy_lease_is_long_renewed_in_flight_and_holdable(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    ensure(e.agent.settings().busy_secs == 300, format!("default busy_secs is {}", e.agent.settings().busy_secs))?;
    let t = e.open("w", "form.html").await?;
    ensure(e.ctl.is_busy(&t), "a tab just opened by the agent is not busy")?;
    // 짧은 쉬는 시간(1초)으로 줄여 만료를 본다
    e.settings(r#"{"busy_secs": 1}"#);
    e.call("page.snapshot", json!({ "tab": t })).await?;
    ensure(e.ctl.is_busy(&t), "busy right after a call")?;
    tokio::time::sleep(Duration::from_millis(1400)).await;
    ensure(!e.ctl.is_busy(&t), "the lease did not expire after busy_secs")?;
    // 진행 중인 호출은 쉬는 시간보다 오래 걸려도 보호된다: 3초 걸리는 식을 돌리는 동안 계속 바쁘다
    let running = {
        let (agent, t) = (e.agent.clone(), t.clone());
        tokio::spawn(async move { agent.call("page.eval", json!({ "tab": t, "expression": "new Promise(r => setTimeout(() => r('slow done'), 3000))" })).await.map_err(|x| x.message) })
    };
    let mut always_busy = true;
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        always_busy &= e.ctl.is_busy(&t);
    }
    ensure(always_busy, "the tab was not busy for the whole duration of a slow call")?;
    let slow = running.await.map_err(|x| x.to_string())??;
    ensure(slow["value"] == "slow done", format!("{slow}"))?;
    // 끝난 뒤 쉬는 시간이 다시 흐른다
    tokio::time::sleep(Duration::from_millis(1400)).await;
    ensure(!e.ctl.is_busy(&t), "the lease did not start again after the slow call")?;
    // hold: 쉬는 시간이 지나도 바쁘다. 다른 호출이 쉬는 시간을 줄이지 못한다. 목록에 보인다
    let held = e.call("tabs.hold", json!({ "tab": t, "minutes": 5 })).await?;
    ensure(held["held"] == true && held["minutes"] == 5, format!("{held}"))?;
    e.call("page.snapshot", json!({ "tab": t })).await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    ensure(e.ctl.is_busy(&t), "a held tab became idle after a call shortened its lease")?;
    let list = e.call("tabs.list", json!({ "workspace": "w" })).await?;
    ensure(list["tabs"][0]["held_secs"].as_u64().is_some_and(|s| s > 250 && s <= 300), format!("{list}"))?;
    ensure(tabripple_agent::render::render("tabs.list", &list).contains("held:5m"), "render")?;
    // release: 이제 쉬는 시간(1초)만 지나면 바쁘지 않다
    let rel = e.call("tabs.release", json!({ "tab": t })).await?;
    ensure(rel["was_held"] == true && rel["held"] == false, format!("{rel}"))?;
    tokio::time::sleep(Duration::from_millis(1400)).await;
    ensure(!e.ctl.is_busy(&t), "a released tab stayed busy")?;
    ensure(e.call("tabs.release", json!({ "tab": t })).await?["was_held"] == false, "releasing twice")?;
    let bad = e.fail("tabs.hold", json!({ "tab": t, "minutes": 0 })).await?;
    ensure(bad.0 == "invalid", format!("{bad:?}"))?;
    Ok("5-minute default; every call renews it and protects the tab for its whole duration; hold outlasts the idle time and later calls; release returns to the idle time".into())
}

/// 설정 화면에서 쉬는 시간을 바꾸면 AI가 이미 쓴 탭에도 바로 새 값이 적용된다(마지막으로 쓴 때부터 센다).
/// 예전에는 쓸 때 정한 만료 시각을 그대로 두어, 5분을 30분으로 늘려도 이미 쓴 탭은 5분 뒤에 얼었다.
async fn a_changed_busy_time_applies_to_tabs_already_used(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "form.html").await?;
    e.settings(r#"{"busy_secs": 1}"#);
    e.call("page.snapshot", json!({ "tab": t })).await?;
    // 설정 화면이 저장하는 길(`update_settings`)로 바꾼다. 그 뒤로 이 탭은 쓰지 않는다
    let set_busy = |secs: u64| e.agent.update_settings(|cur| Ok::<_, ()>(tabripple_agent::AgentSettings { busy_secs: secs, ..cur.clone() })).map_err(|_| "update".to_string())?.map_err(|x| x.to_string());
    // 늘린다(1초 → 5분): 마지막으로 쓴 지 1초가 지나도 바쁘다
    set_busy(300)?;
    tokio::time::sleep(Duration::from_millis(1400)).await;
    ensure(e.ctl.is_busy(&t), "lengthening the idle time did not extend the protection of a tab the agent had already used")?;
    // 줄인다(5분 → 1초): 마지막으로 쓴 지 1초가 지났으므로 곧바로 바쁘지 않다
    set_busy(1)?;
    ensure(!e.ctl.is_busy(&t), "shortening the idle time left a tab the agent had already used protected for the old time")?;
    // 다시 늘린다: 마지막으로 쓴 때부터 세므로 다시 보호된다
    set_busy(300)?;
    ensure(e.ctl.is_busy(&t), "lengthening again did not count from the last use")?;
    Ok("a changed idle time applies at once to tabs the agent already used, counted from their last use, both longer and shorter".into())
}

/// 탭을 쓰던 호출이 설정을 저장하기 전에 읽은 쉬는 시간을 저장 뒤에 알려도 새 값이 그대로다.
/// 예전에는 호출이 1초를 읽고 → 설정 화면이 5분을 저장해 알리고 → 호출이 늦게 1초를 알려, 저장한 5분이 1초로 되돌아갔다.
async fn a_stale_busy_time_read_before_a_save_does_not_undo_it(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "form.html").await?;
    e.settings(r#"{"busy_secs": 1}"#);
    e.call("page.snapshot", json!({ "tab": t })).await?;
    // 호출이 번호를 받고 1초를 읽은 채 멈춰 있는 동안(`sync_busy_idle`의 두 단계를 나눠 재현한다)
    let stale = e.ctl.busy_idle_ticket();
    let read = e.agent.settings().busy_secs * 1000;
    // 설정 화면이 5분을 저장한다
    e.agent.update_settings(|cur| Ok::<_, ()>(tabripple_agent::AgentSettings { busy_secs: 300, ..cur.clone() })).map_err(|_| "update".to_string())?.map_err(|x| x.to_string())?;
    // 호출이 이제야 읽은 1초를 알린다
    e.ctl.set_busy_idle_ms(read, stale);
    tokio::time::sleep(Duration::from_millis(1400)).await;
    ensure(e.ctl.is_busy(&t), "a busy time read before the save overwrote the saved 5 minutes")?;
    // 그다음 호출은 저장된 5분을 알린다
    e.call("page.snapshot", json!({ "tab": t })).await?;
    tokio::time::sleep(Duration::from_millis(1400)).await;
    ensure(e.ctl.is_busy(&t), "the next call did not keep the saved 5 minutes")?;
    Ok("a busy time read before a save and published after it is dropped; the saved value stays".into())
}

/// 붙든(`hold`) 탭은 뒤에 온 더 짧은 하한이 붙들기를 줄이지 못한다: 조종권을 기다리는 동안 작업공간 탭을 10초씩 붙드는 일(`wait_control`)이
/// 5분 붙들기를 10초로 바꾸어, 쉬는 시간이 짧으면 붙든 탭이 10초 뒤에 얼었다. 풀기(`release`)만 붙들기를 끝낸다.
async fn a_hold_is_not_cut_short_by_a_later_shorter_minimum(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let held = e.open("w", "form.html").await?;
    // 지금 탭은 다른 탭이다(조종권을 돌려받으면 지금 탭만 다시 쓴다)
    let other = e.open("w", "form.html").await?;
    ensure(held != other, "the second open reused the first tab")?;
    e.settings(r#"{"busy_secs": 1}"#);
    e.call("tabs.hold", json!({ "tab": held, "minutes": 5 })).await?;
    let ws = ws_id_of(&e, "w").ok_or("no workspace")?;
    e.agent.user_take_over(&ws)?;
    let waiting = {
        let agent = e.agent.clone();
        tokio::spawn(async move { agent.call("workspace.wait_control", json!({ "workspace": "w", "timeout_secs": 60 })).await.map_err(|x| x.message) })
    };
    // 기다림이 시작되자마자 작업공간 탭을 10초 붙든다
    tokio::time::sleep(Duration::from_millis(500)).await;
    e.agent.user_return_control(&ws)?;
    waiting.await.map_err(|x| x.to_string())??;
    tokio::time::sleep(Duration::from_millis(11_000)).await;
    ensure(e.ctl.is_busy(&held), "waiting for control cut a 5-minute hold down to 10 seconds")?;
    // 풀면 쉬는 시간(1초)만 남는다
    e.call("tabs.release", json!({ "tab": held })).await?;
    tokio::time::sleep(Duration::from_millis(1400)).await;
    ensure(!e.ctl.is_busy(&held), "a released tab stayed busy")?;
    Ok("a later 10 s minimum (wait_control) does not shorten a 5-minute hold; release ends it".into())
}

// ---- 한도 ----

/// 본문은 20만 바이트가 넘어도 끝 표지까지 이어 읽을 수 있고, 총 글자 수는 실제 페이지의 것이다. 링크는 나눠 읽고 걸러 본다.
async fn read_continues_with_true_totals_and_links_paginate(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "longread.html").await?;
    let first = e.call("page.read", json!({ "tab": t, "max_chars": 5000 })).await?;
    let total = first["total_chars"].as_u64().ok_or("no total")?;
    ensure(total > 250_000, format!("total_chars {total} should be the whole page, not the old 200000-byte cut"))?;
    ensure(first["truncated"] == true && first["next_offset"] == 5000 && first["offset"] == 0 && first["source_truncated"] == false, format!("{}", first.to_string().chars().take(300).collect::<String>()))?;
    // 이어 읽어 이어 붙이면 한 번에 읽은 것과 같고, 끝 표지가 있다
    let mut all = first["text"].as_str().unwrap().to_string();
    let mut next = first["next_offset"].as_u64();
    let mut pages = 1;
    while let Some(off) = next {
        let r = e.call("page.read", json!({ "tab": t, "max_chars": 60_000, "offset": off })).await?;
        ensure(r["total_chars"].as_u64() == Some(total), "the total changed while paging")?;
        all.push_str(r["text"].as_str().unwrap());
        next = r["next_offset"].as_u64();
        pages += 1;
        ensure(pages < 20, "paging did not end")?;
    }
    ensure(all.chars().count() as u64 == total && all.trim_end().ends_with("END-MARKER"), format!("paged {} of {total} chars; tail {:?}", all.chars().count(), all.chars().rev().take(30).collect::<String>().chars().rev().collect::<String>()))?;
    let whole = e.call("page.read", json!({ "tab": t, "max_chars": 1_000_000 })).await?;
    ensure(whole["text"].as_str() == Some(all.as_str()) && whole["truncated"] == false && whole["next_offset"].is_null(), "paged text differs from one big read")?;
    // 렌더: 잘리면 이어 읽을 자리가 글에 적힌다
    let text = tabripple_agent::render::render("page.read", &first);
    ensure(text.contains("[text cut: characters 0-5000 of") && text.contains("read on with offset=5000]"), "render of a cut read")?;
    // 링크: 기본 150개씩, 전체 300, 이어 읽기
    ensure(first["links"].as_array().map(Vec::len) == Some(150) && first["links_total"] == 300 && first["next_link_offset"] == 150, format!("links {} total {} next {}", first["links"].as_array().map(Vec::len).unwrap_or(0), first["links_total"], first["next_link_offset"]))?;
    let more = e.call("page.read", json!({ "tab": t, "max_chars": 10, "link_offset": 150, "link_limit": 200 })).await?;
    ensure(more["links"].as_array().map(Vec::len) == Some(150) && more["next_link_offset"].is_null() && more["links"][149]["text"] == "Link number 300", format!("{}", more["links"][149]))?;
    // 걸러 보기: "number 29"는 29, 290-299 (11개)
    let f = e.call("page.read", json!({ "tab": t, "max_chars": 10, "link_filter": "NUMBER 29" })).await?;
    ensure(f["links_total"] == 11 && f["links_unfiltered_total"] == 300 && f["links_filtered"] == true && f["links"].as_array().map(Vec::len) == Some(11), format!("{} {}", f["links_total"], f["links_unfiltered_total"]))?;
    let by_url = e.call("page.read", json!({ "tab": t, "max_chars": 10, "link_filter": "/link/7", "link_limit": 3 })).await?;
    ensure(by_url["links_total"] == 11 && by_url["links"].as_array().map(Vec::len) == Some(3) && by_url["next_link_offset"] == 3, format!("{}", by_url["links_total"]))?;
    let rendered = tabripple_agent::render::render("page.read", &by_url);
    ensure(rendered.contains("[links 1-3 of 11 matching the filter (of 300 links); read on with link_offset=3]"), rendered.lines().last().unwrap_or("").to_string())?;
    // 동결한 탭의 저장본에서 읽을 때도 총량을 적는다(저장본은 예전 한도로 저장된다)
    Ok(format!("text {total} chars paged to END-MARKER in {pages} reads; 300 links paged 150 at a time, filtered by text and URL"))
}

/// 긴 페이지의 스크린샷은 잘리면 잘렸다고 알리고 띠로 이어 찍을 수 있다. 줄어든 정도도 알린다.
async fn screenshots_report_cropping_and_continue_by_bands(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "tall.html").await?;
    let full = e.call("page.screenshot", json!({ "tab": t, "full": true, "format": "jpeg" })).await?;
    ensure(full["cropped"] == true && full["captured_css"]["height"] == 16000 && full["captured_css"]["y"] == 0 && full["next_y"] == 16000, format!("full: {:?} next {:?}", full["captured_css"], full["next_y"]))?;
    ensure(full["page_css_size"][1].as_f64().is_some_and(|h| h >= 20000.0) && full["downscaled"] == true && full["brought_to_front"] == false, format!("{:?}", full["page_css_size"]))?;
    let text = tabripple_agent::render::render("page.screenshot", &full);
    ensure(text.contains("[cropped: the image shows y=0-16000 of the page's 20000 CSS px; capture the next band with y=16000]") && text.contains("unreadable"), text)?;
    // 이어서 마지막 띠
    let last = e.call("page.screenshot", json!({ "tab": t, "y": 16000 })).await?;
    ensure(last["cropped"] == true && last["next_y"].is_null() && last["captured_css"]["y"] == 16000 && last["captured_css"]["height"] == 4000, format!("{:?} {:?}", last["captured_css"], last["next_y"]))?;
    ensure(tabripple_agent::render::render("page.screenshot", &last).contains("that is the end of the page"), "end of page")?;
    // 읽을 만한 띠: 높이 800, 줄어들지 않는다
    let band = e.call("page.screenshot", json!({ "tab": t, "y": 0, "height": 800, "max_px": 2000, "format": "png" })).await?;
    let (bw, bh) = png_size(&shot_bytes(&band)?);
    ensure(band["cropped"] == true && band["next_y"] == 800 && band["captured_css"]["height"] == 800 && bw > 400 && bh >= 700, format!("band {bw}x{bh} {:?}", band["captured_css"]))?;
    ensure(band["scale"].as_f64().is_some_and(|s| s > 0.9), format!("{}", band["scale"]))?;
    // 뷰포트는 잘렸다고 하지 않는다. 페이지 끝을 넘은 y는 거절
    let vp = e.call("page.screenshot", json!({ "tab": t })).await?;
    ensure(vp["cropped"] == false && vp["next_y"].is_null(), format!("{vp}").chars().take(200).collect::<String>())?;
    let past = e.fail("page.screenshot", json!({ "tab": t, "y": 99999 })).await?;
    ensure(past.0 == "invalid" && past.1.contains("below the end of the page"), format!("{past:?}"))?;
    // 같은 탭이 다른 탭에 가려져도 앞으로 가져오지 않고 찍는다(안 되면 foreground를 안내하는 오류)
    let other = e.open("w", "page2.html").await?;
    let hidden = e.call("page.screenshot", json!({ "tab": t })).await;
    match hidden {
        Ok(v) => ensure(v["brought_to_front"] == false, "a hidden tab was brought to the front without being asked")?,
        Err(m) => ensure(m.contains("foreground=true"), format!("a hidden tab failed without explaining: {m}"))?,
    }
    let _ = other;
    Ok("cropping reported with captured_css and next_y, bands continue to the end, downscale flagged, viewport never cropped, hidden tab never silently fronted".into())
}

/// 브라우저 확대가 걸린 탭(레티나 2배 × 기본 배율 110% = devicePixelRatio 2.2)의 스크린샷도 `captured_css`가 말하는 구간을 그대로 담는다.
/// 크로미움은 clip을 확대된 단위로 읽어서, CSS px를 그대로 넘기면 그림이 화면의 왼쪽 위 1/1.1만 담고 오른쪽·아래가 잘렸다.
/// 보이는 화면(맨 위, 스크롤한 뒤), 띠, 전체 페이지 모두 네 귀퉁이 근처의 색 표지가 응답이 말한 자리에 있고, 그림 크기는 CSS px × scale × dpr이다.
async fn screenshots_hold_the_whole_area_at_a_browser_zoom(fx: &Arc<Fixtures>) -> Res {
    let e = Env::zoomed(fx, 2.0, 1.1f64.ln() / 1.2f64.ln()).await;
    let t = e.open("w", "zoomshot.html").await?;
    let dpr = eval_in(&e, &t, "devicePixelRatio").await?.as_f64().unwrap_or(0.0);
    ensure((dpr - 2.2).abs() < 0.01, format!("the test browser should have devicePixelRatio 2.2, it has {dpr}"))?;
    let cw = eval_in(&e, &t, "document.documentElement.clientWidth").await?.as_f64().unwrap_or(0.0);
    let vh = eval_in(&e, &t, "innerHeight").await?.as_f64().unwrap_or(0.0);
    // (이름, 요청, 찍기 전 스크롤, [(CSS x, 구간 안의 CSS y, 기대 색)])
    type Probe = (f64, f64, [u8; 3]);
    let (blue, orange, magenta, yellow, cyan, green, red, white) = ([0, 0, 255], [255, 136, 0], [255, 0, 255], [255, 255, 0], [0, 255, 255], [0, 255, 0], [255, 0, 0], [255, 255, 255]);
    let cases: Vec<(&str, Value, i64, Vec<Probe>)> = vec![
        ("viewport", json!({ "tab": t, "format": "png", "max_px": 1000 }), 0, vec![(20.0, 20.0, blue), (cw - 20.0, 20.0, orange), (20.0, vh - 20.0, magenta)]),
        ("scrolled viewport", json!({ "tab": t, "format": "png", "max_px": 1000 }), 1000, vec![(20.0, 20.0, yellow), (cw - 20.0, 20.0, cyan), (cw - 20.0, 80.0, white)]),
        ("band", json!({ "tab": t, "format": "png", "y": 2900, "height": 200, "max_px": 1000 }), 0, vec![(cw - 20.0, 120.0, green), (20.0, 120.0, white), (cw - 20.0, 20.0, white)]),
        ("full page", json!({ "tab": t, "format": "png", "full": true, "max_px": 2000 }), 0, vec![(20.0, 20.0, blue), (cw - 20.0, 3980.0, red), (cw - 20.0, 3020.0, green), (cw - 20.0, 1020.0, cyan)]),
    ];
    let mut shots = Vec::new();
    for (name, params, scroll, probes) in cases {
        eval_in(&e, &t, &format!("scrollTo(0, {scroll})")).await?;
        let v = e.call("page.screenshot", params).await?;
        let (iw, ih) = png_size(&shot_bytes(&v)?);
        let (w, h) = (v["captured_css"]["width"].as_f64().unwrap_or(0.0), v["captured_css"]["height"].as_f64().unwrap_or(0.0));
        let scale = v["scale"].as_f64().unwrap_or(0.0);
        // 그림의 크기는 응답이 말한 구간 × scale × dpr이다(가로·세로 모두, 반올림 차이만: 응답의 scale은 소수 셋째 자리까지라 0.5%까지 봐준다)
        let off = |px: u32, want: f64| (px as f64 - want).abs() <= 2.0_f64.max(want * 0.005);
        ensure(
            v["fallback_view"] == false && off(iw, w * scale * dpr) && off(ih, h * scale * dpr) && off(iw, w * v["px_per_css"].as_f64().unwrap_or(0.0)),
            format!("{name}: the image is {iw}x{ih} px, but the response says {w}x{h} CSS px at scale {scale} and dpr {dpr}, which is {:.0}x{:.0} px", w * scale * dpr, h * scale * dpr),
        )?;
        shots.push((name, v, iw, ih, w, h, probes));
    }
    // 그림을 페이지에서 풀어 표지 자리의 색을 본다(스크린샷을 다 찍은 뒤라 페이지가 바뀌어도 상관없다)
    let s = e.ctl.session_of(&t).map_err(|x| x.to_string())?;
    let mut seen = Vec::new();
    for (name, v, iw, ih, w, h, probes) in shots {
        let (sx, sy) = (iw as f64 / w, ih as f64 / h);
        let pts: Vec<(f64, f64)> = probes.iter().map(|(x, y, _)| (x * sx, y * sy)).collect();
        let js = format!(
            "(async () => {{ const img = new Image(); img.src = 'data:image/png;base64,{}'; await img.decode(); const c = document.createElement('canvas'); c.width = img.width; c.height = img.height; \
             const g = c.getContext('2d'); g.drawImage(img, 0, 0); return {}.map(([x, y]) => Array.from(g.getImageData(Math.round(x), Math.round(y), 1, 1).data).slice(0, 3)); }})()",
            v["data"].as_str().unwrap_or(""),
            serde_json::to_string(&pts).unwrap()
        );
        let r = e.ctl.cdp().page(&s, "Runtime.evaluate", json!({ "expression": js, "awaitPromise": true, "returnByValue": true })).await.map_err(|x| x.to_string())?;
        let got: Vec<[u8; 3]> = serde_json::from_value(r.pointer("/result/value").cloned().unwrap_or(Value::Null)).map_err(|x| format!("{name}: no pixels: {x} {r}"))?;
        for ((x, y, want), px) in probes.iter().zip(&got) {
            let near = want.iter().zip(px).all(|(a, b)| (*a as i32 - *b as i32).abs() <= 40);
            ensure(near, format!("{name}: at CSS ({x:.0},{y:.0}) of the captured area the image shows {px:?}, the page has {want:?} there (image {iw}x{ih} for {w}x{h} CSS px)"))?;
        }
        seen.push(format!("{name} {iw}x{ih}"));
    }
    Ok(format!("dpr {dpr}: {}", seen.join(", ")))
}

/// 표면 캡처가 시간 안에 오지 않아 표면이 아닌 뷰에서 찍은 그림은 clip과 scale을 따르지 않는다: 응답은 요청한 띠가 아니라 실제로 담긴 것을 알리거나, 띠 요청이면 오류다.
async fn a_fallback_screenshot_says_what_it_really_shows(fx: &Arc<Fixtures>) -> Res {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            tabripple_agent::pageops::test_force_surface_timeout(false);
        }
    }
    let e = Env::new(fx).await;
    let t = e.open("w", "tall.html").await?;
    let dpr = eval_in(&e, &t, "window.devicePixelRatio").await?.as_f64().unwrap_or(1.0);
    tabripple_agent::pageops::test_force_surface_timeout(true);
    let _reset = Reset;
    // 보이는 화면: 대신 찍어 주되, 줄이라고 한 배율(max_px=400)은 따르지 않았으니 줄었다고 하지 않고 그림에 실제로 담긴 크기를 알린다
    let vp = e.call("page.screenshot", json!({ "tab": t, "format": "png", "max_px": 400 })).await?;
    ensure(vp["fallback_view"] == true && vp["cropped"] == false && vp["next_y"].is_null() && vp["full"] == false, format!("{vp}").chars().take(300).collect::<String>())?;
    let (pw, ph) = png_size(&shot_bytes(&vp)?);
    let (cw, chh) = (vp["captured_css"]["width"].as_f64().unwrap_or(0.0), vp["captured_css"]["height"].as_f64().unwrap_or(0.0));
    let scale = vp["scale"].as_f64().unwrap_or(0.0);
    ensure((pw as f64 - cw * dpr * scale).abs() <= 2.0 && (ph as f64 - chh * dpr * scale).abs() <= 2.0, format!("image {pw}x{ph} but the response says {cw}x{chh} CSS px at scale {scale} (dpr {dpr})"))?;
    ensure((vp["downscaled"] == true) == (scale < 0.999), format!("downscaled={} with scale {scale}", vp["downscaled"]))?;
    let text = tabripple_agent::render::render("page.screenshot", &vp);
    ensure(text.contains("browser view as it is now") && text.contains("foreground=true"), text)?;
    // 띠와 전체 페이지: 뷰를 띠로 이름 붙이지 않는다. 오류로 알리고, foreground를 주면 정확히 찍는다
    for params in [json!({ "tab": t, "y": 5000, "height": 800 }), json!({ "tab": t, "full": true })] {
        let r = e.call("page.screenshot", params.clone()).await;
        ensure(r.as_ref().is_err_and(|m| m.starts_with("timeout:") && m.contains("foreground=true")), format!("{params}: {:?}", r.map(|v| v["captured_css"].clone())))?;
    }
    // 작업공간 탭은 foreground를 줘도 앞으로 가져오지 않는다(작업공간 창은 사용자가 고를 때만 보인다): 그대로 실패한다
    let ws_band = e.call("page.screenshot", json!({ "tab": t, "y": 5000, "height": 800, "foreground": true })).await;
    ensure(ws_band.as_ref().is_err_and(|m| m.starts_with("timeout:")), format!("a workspace tab was brought to the front for a screenshot: {:?}", ws_band.map(|v| v["brought_to_front"].clone())))?;
    // 사용자 창에 연 탭은 foreground=true로 앞으로 가져와 정확히 찍는다
    let u = e.call("tabs.open", json!({ "url": e.fx.url("tall.html"), "user_window": true })).await?;
    let ut = u["tab"].as_str().ok_or("no user-window tab")?.to_string();
    let band = e.call("page.screenshot", json!({ "tab": ut, "y": 5000, "height": 800, "foreground": true })).await?;
    ensure(band["fallback_view"] == false && band["captured_css"]["y"] == 5000 && band["captured_css"]["height"] == 800 && band["brought_to_front"] == true, format!("{:?}", band["captured_css"]))?;
    Ok(format!("viewport fallback reports image {pw}x{ph} at scale {scale}; band and full requests fail with a foreground hint; a workspace tab stays behind even with foreground=true; foreground=true captures the exact band of a user-window tab"))
}

/// eval은 큰 결과를 조용히 자르지 않는다: 잘리면 알리고, 식을 다시 돌리지 않고 이어 읽는다.
async fn eval_results_are_paged_not_cut_silently(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "form.html").await?;
    let small = e.call("page.eval", json!({ "tab": t, "expression": "({a: 1, b: [2, 3]})" })).await?;
    ensure(small["value"] == json!({ "a": 1, "b": [2, 3] }) && small["truncated"] == false && small["partial"] == false, format!("{small}"))?;
    // 5만 글자: 첫 20000자와 이어 읽을 자리
    e.call("page.eval", json!({ "tab": t, "expression": "window.__n = (window.__n || 0) + 1; 'x'" })).await?;
    let big = e.call("page.eval", json!({ "tab": t, "expression": "window.__n++; 'y'.repeat(50000)" })).await?;
    ensure(big["truncated"] == true && big["total_chars"] == 50002 && big["next_offset"] == 20000 && big["value"].as_str().map(|s| s.chars().count()) == Some(20000), format!("{} {}", big["total_chars"], big["next_offset"]))?;
    ensure(tabripple_agent::render::render("page.eval", &big).contains("read on with offset=20000 and no expression]"), "render")?;
    // 식 없이 이어 읽는다: 식을 다시 돌리지 않는다(__n이 늘지 않는다)
    let mut text = big["value"].as_str().unwrap().to_string();
    let mut next = big["next_offset"].as_u64();
    while let Some(off) = next {
        let r = e.call("page.eval", json!({ "tab": t, "offset": off })).await?;
        text.push_str(r["value"].as_str().unwrap());
        next = r["next_offset"].as_u64();
    }
    ensure(text == format!("\"{}\"", "y".repeat(50000)), "continued pieces do not add up to the JSON text")?;
    let runs = eval_in(&e, &t, "window.__n").await?;
    ensure(runs == 2, format!("the expression ran again while continuing: __n = {runs}"))?;
    // 작은 max_chars도 된다. 식과 offset을 함께 주면 거절, 이어 읽을 결과가 없는 탭은 안내
    let tiny = e.call("page.eval", json!({ "tab": t, "offset": 49990, "max_chars": 5 })).await?;
    ensure(tiny["value"] == "yyyyy" && tiny["next_offset"] == 49995, format!("{tiny}"))?;
    let mixed = e.fail("page.eval", json!({ "tab": t, "expression": "1", "offset": 5 })).await?;
    ensure(mixed.0 == "invalid" && mixed.1.contains("not run again"), format!("{mixed:?}"))?;
    let fresh = e.open("w", "page2.html").await?;
    let none = e.fail("page.eval", json!({ "tab": fresh, "offset": 5 })).await?;
    ensure(none.0 == "invalid" && none.1.contains("no earlier eval result"), format!("{none:?}"))?;
    // 한 번에 다 담긴 결과는 쥐지 않는다(이어 읽을 것이 없다): 끝내지 않는 에이전트의 탭마다 결과가 쌓이지 않는다
    e.call("page.eval", json!({ "tab": t, "expression": "'z'.repeat(1000)" })).await?;
    let kept = e.agent.debug_counts()["eval_cache_chars"].as_u64();
    ensure(kept == Some(0), format!("a result that fit in one reply was kept: {kept:?} chars"))?;
    Ok("small results stay plain values; big ones come in slices with total_chars/next_offset and continue without re-running the expression".into())
}

// ---- 막은 새 탭 링크 ----

/// 새 탭으로 열려던 링크를 정책이 막으면 로그가 아니라 에이전트가 받는 응답의 알림으로 알린다.
async fn refused_new_tab_links_reach_the_agent_as_a_notice(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    let t = e.open("w", "links.html").await?;
    let owner = e.agent.link_owner(&t).ok_or("the agent tab has no owner")?;
    let before = e.ctl.list_tabs().len();
    let r = e.agent.open_link(&t, owner.clone(), "file:///etc/hosts", "", tabripple_agent::LinkTarget::BackgroundTab).await;
    ensure(r.as_ref().is_err_and(|x| x.kind == tabripple_agent::Kind::Denied), format!("{r:?}"))?;
    let r2 = e.agent.open_link(&t, owner, "javascript:void(0)", "", tabripple_agent::LinkTarget::ForegroundTab).await;
    ensure(r2.is_err(), "a javascript: link was opened")?;
    ensure(e.ctl.list_tabs().len() == before, "a refused link created a tab")?;
    // 다음 호출의 응답에 알림이 실린다(한 번만)
    let snap = e.call("page.snapshot", json!({ "tab": t })).await?;
    let notes: Vec<String> = snap["notice"].as_array().ok_or("no notice on the next call")?.iter().filter_map(|n| n.as_str().map(String::from)).collect();
    ensure(notes.iter().any(|n| n.contains("file:///etc/hosts") && n.contains("refused") && n.contains("new tab") && n.contains("allow_local_urls")), format!("{notes:?}"))?;
    ensure(notes.iter().any(|n| n.contains("javascript:void(0)") && n.contains("allow_eval")), format!("{notes:?}"))?;
    ensure(tabripple_agent::render::render("page.snapshot", &snap).contains("[notice] blocked: the page tried to open file:///etc/hosts"), "render")?;
    let again = e.call("page.snapshot", json!({ "tab": t })).await?;
    ensure(again.get("notice").is_none(), "the notice was delivered twice")?;
    // 탭 목록에도 실린다
    let _ = e.agent.open_link(&t, Some("w".into()), "file:///etc/passwd", "", tabripple_agent::LinkTarget::BackgroundTab).await;
    let list = e.call("tabs.list", json!({})).await?;
    ensure(list.to_string().contains("file:///etc/passwd"), "the tab list carried no notice")?;
    Ok("refused middle/cmd-click links leave a notice naming the url and the setting on the source tab, delivered once with the next call or in the list".into())
}

/// 작업공간 탭에서 누른 Shift+클릭(새 창)이 그 작업공간을 끝낸 뒤에 처리되면 작업공간을 다시 만들지 않고, 사용자가 누른 링크이므로 사용자의 보이는 새 창에 연다.
async fn a_link_from_an_ended_workspace_does_not_bring_it_back(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("sc", "links.html").await?;
    let owner = e.agent.link_owner(&t).ok_or("the workspace tab has no owner")?;
    ensure(owner.as_deref() == Some("sc"), format!("{owner:?}"))?;
    e.call("workspace.close", json!({ "name": "sc" })).await?;
    let id = e.agent.open_link(&t, owner, &e.fx.url("page2.html"), "", tabripple_agent::LinkTarget::Window).await.map_err(|x| x.message)?;
    let list = e.call("workspace.list", json!({})).await?;
    ensure(list["workspaces"].as_array().is_none_or(|w| w.is_empty()), format!("the ended workspace came back: {list}"))?;
    ensure(!e.agent.is_agent_tab(&id), "the link opened as an agent tab")?;
    ensure(wait_for(5000, || async { e.view(&id).is_some_and(|v| v.url.contains("page2.html")) }).await, "the link did not open")?;
    Ok("a new-window link handled after its workspace ended opened as the user's tab without recreating the workspace".into())
}

// ---- 뒤에서 열기 ----

/// 만들기·열기는 기본이 뒤에서다: 앞으로 가져오지 않았다고 응답이 말한다. 작업공간은 `foreground`를 줘도 숨은 채이고(사용자가 표시기에서 고를 때만 보인다),
/// 사용자 창에 연 탭(`user_window`)만 `foreground`로 앞으로 가져온다.
async fn tabs_open_in_the_background_unless_asked(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let created = e.call("workspace.create", json!({ "name": "bg" })).await?;
    ensure(created["foreground"] == false, format!("{created}"))?;
    let tab = e.call("tabs.open", json!({ "url": e.fx.url("form.html"), "workspace": "bg" })).await?;
    ensure(tab["foreground"] == false, format!("{tab}"))?;
    ensure(!tabripple_agent::render::render("tabs.open", &tab).contains("brought to the front"), "render says the tab was fronted")?;
    // 보이는 탭 하나를 두고, 새 탭을 열어도 사용자 창의 탭 상태가 바뀌지 않는다
    let user = e.ctl.list_tabs().into_iter().find(|x| !e.agent.is_agent_tab(&x.id)).ok_or("no user tab")?;
    let user_active_before = user.active;
    let second = e.call("tabs.open", json!({ "url": e.fx.url("page2.html"), "workspace": "bg" })).await?;
    ensure(second["foreground"] == false, format!("{second}"))?;
    let user_after = e.view(&user.id).ok_or("user tab gone")?;
    ensure(user_after.active == user_active_before, "opening an agent tab changed which tab is active in the user's window")?;
    // 작업공간 탭은 foreground를 줘도 앞으로 나오지 않는다
    let ws_fg = e.call("tabs.open", json!({ "url": e.fx.url("result.html"), "workspace": "bg", "foreground": true })).await?;
    ensure(ws_fg["foreground"] == false, format!("a workspace tab was brought to the front: {ws_fg}"))?;
    ensure(!tabripple_agent::render::render("tabs.open", &ws_fg).contains("brought to the front"), "render says the workspace tab was fronted")?;
    let hidden_ws = e.call("workspace.create", json!({ "name": "fg", "foreground": true })).await?;
    ensure(hidden_ws["foreground"] == false, format!("a workspace was brought to the front: {hidden_ws}"))?;
    let user_after = e.view(&user.id).ok_or("user tab gone")?;
    ensure(user_after.active == user_active_before, "a workspace call with foreground=true changed which tab is active in the user's window")?;
    // 사용자 창에 연 탭은 foreground로 앞으로 나온다
    let shown = e.call("tabs.open", json!({ "url": e.fx.url("result.html"), "user_window": true, "foreground": true })).await?;
    ensure(shown["foreground"] == true, format!("{shown}"))?;
    ensure(tabripple_agent::render::render("tabs.open", &shown).contains("(brought to the front)"), "render")?;
    Ok("workspace.create and tabs.open report foreground:false by default and leave the user's tab alone; workspaces stay hidden even with foreground=true; a user-window tab comes to the front only with foreground=true".into())
}

// ---- 작업공간 저장·복원 ----

const WS_KEY: [u8; tabripple_core::vault::KEY_LEN] = [0x33; tabripple_core::vault::KEY_LEN];

struct WsKey;

impl tabripple_core::vault::KeyProvider for WsKey {
    fn load_or_create(&self) -> Result<tabripple_core::vault::KeyBytes, tabripple_core::vault::KeyError> {
        Ok(tabripple_core::vault::key_from(&WS_KEY))
    }
}

/// 키 있는 금고로 작업공간 파일을 미리 써 둔다(이전 실행이 남긴 것). `(이름, 탭 주소들)`.
fn seed_workspaces(path: &std::path::Path, list: &[(&str, Vec<String>)]) {
    let saved = tabripple_agent::wspersist::SavedWorkspaces {
        workspaces: list
            .iter()
            .map(|(name, urls)| tabripple_agent::wspersist::SavedWorkspace {
                name: name.to_string(),
                isolated: false,
                profile: None,
                tabs: urls.iter().map(|u| tabripple_core::session::SavedTab { url: u.clone(), title: u.clone(), ..Default::default() }).collect(),
            })
            .collect(),
    };
    assert!(tabripple_core::vault::Vault::with_key(&WS_KEY).write(path, "workspaces", serde_json::to_string(&saved).unwrap().as_bytes()).unwrap());
}

/// 키 있는 금고로 읽은 작업공간 파일: 이름 → 탭 주소들(저장된 순서).
fn saved_workspaces(path: &std::path::Path) -> std::collections::BTreeMap<String, Vec<String>> {
    tabripple_agent::wspersist::load(&tabripple_core::vault::Vault::with_key(&WS_KEY), path)
        .map(|s| s.workspaces.into_iter().map(|w| (w.name, w.tabs.into_iter().map(|t| t.url).collect())).collect())
        .unwrap_or_default()
}

/// 열린 작업공간의 탭 수(작업공간 이름 → 수).
async fn workspace_tab_counts(e: &Env) -> std::collections::BTreeMap<String, usize> {
    let list = e.call("workspace.list", json!({})).await.unwrap_or(Value::Null);
    list["workspaces"].as_array().into_iter().flatten().map(|w| (w["name"].as_str().unwrap_or("").to_string(), w["tabs"].as_array().map(Vec::len).unwrap_or(0))).collect()
}

async fn incomplete_workspace_wipe(fx: &Arc<Fixtures>) -> Result<Env, String> {
    use std::os::unix::fs::PermissionsExt;
    let v = tabripple_core::vault::Vault::open(&tabripple_core::vault::Unavailable("denied"));
    let e = Env::with(fx, |s| {
        // 제품처럼 코어가 지우는 폴더와 에이전트가 저장하는 폴더를 맞춘다.
        s.data_dir = s.data_dir.join("agent");
        s.vault = v.clone();
    }, None).await;
    let path = e.dir.join("workspaces.json");
    seed_workspaces(&path, &[("old", vec![fx.url("plain.html?old")])]);
    let original_file = std::fs::read(&path).map_err(|x| x.to_string())?;
    ensure(e.agent.restore_workspaces().await == 0, "restored without a key")?;
    let site = SettingsSite::new(SB, e.agent.clone());
    let original = std::fs::metadata(&e.dir).map_err(|x| x.to_string())?.permissions();
    std::fs::set_permissions(&e.dir, std::fs::Permissions::from_mode(0o500)).map_err(|x| x.to_string())?;
    site.chrome_act("wipe", vec![("confirm".into(), "yes".into())], None);
    let warned = wait_for(3000, || async {
        site.chrome_view()["cards"].as_array().unwrap().iter().any(|c| c["id"] == "wipe" && c["rows"].as_array().unwrap().iter().any(|r| r["kind"] == "warn"))
    }).await;
    std::fs::set_permissions(&e.dir, original).map_err(|x| x.to_string())?;
    ensure(warned && std::fs::read(&path).ok() == Some(original_file), "expected a failed wipe with the old file left on disk")?;
    Ok(e)
}

#[cfg(target_os = "macos")]
async fn restart_after_incomplete_workspace_wipe(fx: &Arc<Fixtures>) -> Res {
    for replace in [false, true] {
        let old = incomplete_workspace_wipe(fx).await?;
        old.ctl.stop();
        let url = fx.url("plain.html?replacement");
        // Env가 끝날 때 임시 폴더를 지우므로, 복사하지 않고 폴더째 옮겨 원래 파일을 유지한다.
        let e = Env::with(fx, |s| {
            s.data_dir = s.data_dir.join("agent");
            std::fs::rename(&old.dir, &s.data_dir).unwrap();
            s.vault = tabripple_core::vault::Vault::with_key(&WS_KEY);
            if replace {
                seed_workspaces(&s.data_dir.join("workspaces.json"), &[("old", vec![url.clone()])]);
            }
        }, None).await;
        drop(old);
        let path = e.dir.join("workspaces.json");
        let visible = saved_workspaces(&path);
        let restored = e.agent.restore_workspaces().await;
        let open = workspace_tab_counts(&e).await;
        let expected = if replace { [("old".to_string(), vec![url])].into() } else { std::collections::BTreeMap::new() };
        ensure(visible == expected && restored == expected.len() && open.len() == expected.len() && e.agent.carried_workspaces().is_empty(),
            format!("replace={replace}, visible={visible:?}, restored={restored}, open={open:?}"))?;
        e.agent.save_workspaces_now();
        ensure(saved_workspaces(&path) == expected, "save after restart changed the restored list")?;
        if replace {
            e.call("workspace.close", json!({"name":"old"})).await?;
            ensure(tabripple_agent::wspersist::load(&e.ctl.vault(), &path).is_some_and(|s| s.workspaces.is_empty()), "closed replacement remained on disk")?;
        }
    }
    Ok("restart skipped the retained workspace file and restored only a newly saved namesake".into())
}

/// 전체 삭제 요청 뒤에는 지우지 못한 작업공간 파일도 늦게 받은 키로 다시 열지 않는다.
async fn late_key_does_not_reopen_workspaces_after_an_incomplete_wipe(fx: &Arc<Fixtures>) -> Res {
    let e = incomplete_workspace_wipe(fx).await?;
    let path = e.dir.join("workspaces.json");
    let v = e.ctl.vault();
    e.open("live", "plain.html?new").await?;
    ensure(v.retry_held(&WsKey), "key not received")?;
    e.ctl.vault_unlocked().await;
    e.agent.workspaces_unlocked().await;
    e.agent.restore_workspaces().await;
    e.agent.save_workspaces();
    let open = workspace_tab_counts(&e).await;
    let saved = saved_workspaces(&path);
    ensure(open.len() == 1 && open.get("live") == Some(&1) && saved.len() == 1 && saved.get("live") == Some(&vec![fx.url("plain.html?new")]),
        format!("after incomplete wipe and unlock: open {open:?}, saved {saved:?}"))?;
    e.call("workspace.close", json!({"name": "live"})).await?;
    let closed = tabripple_agent::wspersist::load(&v, &path).ok_or("could not read the snapshot after closing live")?;
    ensure(closed.workspaces.is_empty(), "closing live left its saved tabs behind")?;
    Ok("a failed wipe was reported; unlock kept only new work and closing it immediately cleared the snapshot".into())
}

/// 키를 못 받은 채 시작해 작업공간 파일을 못 읽었다면 읽기 전에는 저장하지 않는다. 키를 늦게 받으면 옛 작업공간을 읽어 키 없이 만든 작업공간과 합쳐 되살린 뒤에야 저장한다.
async fn late_key_merges_old_workspaces_before_saving(fx: &Arc<Fixtures>) -> Res {
    let v = tabripple_core::vault::Vault::open(&tabripple_core::vault::Unavailable("denied"));
    let e = Env::with(fx, |s| s.vault = v.clone(), None).await;
    let path = e.dir.join("workspaces.json");
    let (old_a, old_b, live_url) = (e.fx.url("plain.html?old-a"), e.fx.url("plain.html?old-b"), e.fx.url("plain.html?live"));
    let unseen = e.fx.url("plain.html?unseen");
    let prior = e.fx.url("plain.html?prior");
    seed_workspaces(&path, &[("old", vec![old_a.clone()]), ("shared", vec![old_b.clone()]), ("ended", vec![unseen.clone()]), ("reused", vec![prior.clone()])]);
    // 시작: 키가 없어 파일을 못 연다. 읽은 것으로 치지 않으므로 저장하지 않는다
    ensure(e.agent.restore_workspaces().await == 0, "a keyless start restored something")?;
    e.open("shared", "plain.html?live").await?;
    let ended = e.open("ended", "plain.html?closed-before-unlock").await?;
    let closed = e.call("workspace.close", json!({"name": "ended"})).await?;
    ensure(closed["closed_tabs"] == 1 && e.view(&ended).is_none(), "workspace was not closed before unlock")?;
    e.open("reused", "plain.html?first-run").await?;
    e.call("workspace.close", json!({"name": "reused"})).await?;
    let replacement = e.open("reused", "plain.html?replacement").await?;
    e.open("reused-previous-1", "plain.html?occupied").await?;
    ensure(!e.agent.save_workspaces() && !e.agent.save_workspaces_now(), "workspaces were saved before the file was read")?;
    let before = saved_workspaces(&path);
    ensure(before.get("old") == Some(&vec![old_a.clone()]), format!("the old file changed while keyless: {before:?}"))?;

    // 키를 늦게 받았다
    ensure(v.retry_held(&WsKey), "the key was not received")?;
    // 합치기 전(쓰기가 막힌 동안)에는 이 앞의 저장도 파일을 못 건드린다
    ensure(!e.agent.save_workspaces_now(), "a save ran before the old workspaces were merged")?;
    e.ctl.vault_unlocked().await;
    e.agent.workspaces_unlocked().await;
    ensure(
        wait_for(20_000, || async { let c = workspace_tab_counts(&e).await; c.get("old") == Some(&1) && c.get("shared") == Some(&2) }).await,
        format!("the old workspaces did not come back next to the one made without the key: {:?}", workspace_tab_counts(&e).await),
    )?;
    ensure(e.agent.save_workspaces_now(), "nothing was saved after the merge")?;
    let after = saved_workspaces(&path);
    let shared = after.get("shared").cloned().unwrap_or_default();
    let counts = workspace_tab_counts(&e).await;
    ensure(after.get("ended") == Some(&vec![unseen]) && !counts.contains_key("ended"),
        format!("closed before unlock: saved {after:?}, open {counts:?}"))?;
    ensure(after.get("old") == Some(&vec![old_a]) && shared.contains(&old_b) && shared.contains(&live_url) && shared.len() == 2, format!("the saved workspaces lost tabs: {after:?}"))?;
    ensure(counts.get("reused") == Some(&1) && e.view(&replacement).is_some(), "unlock opened the prior tab in a new workspace")?;
    e.call("workspace.close", json!({"name": "reused"})).await?;
    let closed = saved_workspaces(&path);
    let replacement_url = e.fx.url("plain.html?replacement");
    ensure(after.get("reused") == Some(&vec![replacement_url.clone()])
        && after.get("reused-previous-1") == Some(&vec![e.fx.url("plain.html?occupied")])
        && after.get("reused-previous-2") == Some(&vec![prior])
        && !closed.contains_key("reused") && closed.len() + 1 == after.len()
        && closed.iter().all(|(name, urls)| after.get(name) == Some(urls)),
        format!("name reused: saved {after:?}, after close {closed:?}"))?;
    let next = Env::with(fx, |s| s.vault = tabripple_core::vault::Vault::with_key(&WS_KEY), None).await;
    std::fs::copy(&path, next.dir.join("workspaces.json")).map_err(|err| err.to_string())?;
    next.agent.restore_workspaces().await;
    let reopened = workspace_tab_counts(&next).await;
    ensure(reopened.len() == closed.len() && closed.iter().all(|(name, urls)| reopened.get(name) == Some(&urls.len())),
        format!("next run: saved {closed:?}, open {reopened:?}"))?;
    Ok("unlock merged active work; closing a replacement did not remove unseen work from the previous run".into())
}

/// 종료 중에 키를 받으면 옛 작업공간을 새로 열지 않고 그대로 파일에 이어 적는다: 키 없이 만든 작업공간과 옛 작업공간이 모두 마지막 저장에 남는다.
async fn a_key_received_while_quitting_keeps_the_old_workspaces_in_the_final_save(fx: &Arc<Fixtures>) -> Res {
    for retry in ["none", "before notification", "writes held", "before final save", "after final save", "matching old tab", "write failed", "final write failed"] {
        check_quit_unlock(fx, retry).await?;
    }
    Ok("quit/unlock preserved old and live work through a failed write without duplicates or manually closed tabs; cancel resumed restoration".into())
}

async fn check_quit_unlock(fx: &Arc<Fixtures>, retry: &str) -> Result<(), String> {
    let v = tabripple_core::vault::Vault::open(&tabripple_core::vault::Unavailable("denied"));
    let e = Env::with(fx, |s| s.vault = v.clone(), None).await;
    let path = e.dir.join("workspaces.json");
    let (old_url, live_url) = (e.fx.url("plain.html?quit-old"), e.fx.url("plain.html?quit-live"));
    let mut seed = vec![("old", vec![old_url.clone()])];
    if retry == "matching old tab" {
        seed.push(("live", vec![live_url.clone()]));
    }
    seed_workspaces(&path, &seed);
    e.agent.restore_workspaces().await;
    let live = e.open("live", "plain.html?quit-live").await?;
    let deferred = matches!(retry, "after final save" | "write failed");
    let closing = deferred || matches!(retry, "before final save" | "matching old tab" | "final write failed");
    let manual = if closing { Some(e.open("live", "plain.html?manual").await?) } else { None };
    ensure(!e.agent.save_workspaces_for_quit(true, &[]).map_err(|err| err.to_string())?, "wrote before unlock")?;
    e.ctl.begin_quit();
    if let Some(manual) = manual {
        e.ctl.close(&manual).await.map_err(|err| err.to_string())?;
        e.ctl.close_asking(&live).await.map_err(|err| err.to_string())?;
        ensure(wait_for(5_000, || async { e.view(&manual).is_none() && e.view(&live).is_none() }).await, "tabs stayed open")?;
        if deferred {
            ensure(!e.agent.save_workspaces_for_quit(false, std::slice::from_ref(&live)).map_err(|err| err.to_string())?, "final write before unlock")?;
        }
        let before = saved_workspaces(&path);
        ensure(before.len() == seed.len() && seed.iter().all(|(name, urls)| before.get(*name) == Some(urls)), "keyless quit changed the file")?;
    }
    ensure(v.retry_held(&WsKey), "the key was not received")?;
    if retry == "writes held" {
        // 초기 복원이 키를 받았지만 아직 쓰기를 허용하지 않은 시점에 시작됐다.
        e.agent.restore_workspaces().await;
    }
    e.ctl.vault_unlocked().await;
    if retry == "before notification" {
        // 주기적인 재시도가 키 수신 알림보다 먼저 실행됐다.
        e.agent.restore_workspaces().await;
        e.agent.save_workspaces();
    }
    if matches!(retry, "write failed" | "final write failed") {
        use std::os::unix::fs::PermissionsExt;
        if !deferred {
            e.agent.workspaces_unlocked().await;
        }
        // 원본은 읽을 수 있지만 임시 파일을 만들 수 없다. 다음 주기에는 쓰기가 가능하다.
        let original = std::fs::metadata(&e.dir).map_err(|err| err.to_string())?.permissions();
        std::fs::set_permissions(&e.dir, std::fs::Permissions::from_mode(0o500)).map_err(|err| err.to_string())?;
        let reported = if deferred {
            e.agent.workspaces_unlocked().await;
            None
        } else {
            Some(e.agent.save_workspaces_for_quit(false, std::slice::from_ref(&live)))
        };
        std::fs::set_permissions(&e.dir, original).map_err(|err| err.to_string())?;
        ensure(!matches!(reported, Some(Ok(_))), "final save did not report a write error")?;
        let failed = saved_workspaces(&path);
        ensure(failed.len() == 1 && failed.get("old") == Some(&vec![old_url.clone()]), "first write did not leave the old file intact")?;
        e.agent.restore_workspaces().await;
        e.agent.restore_workspaces().await; // 성공한 뒤의 다음 주기가 빈 목록으로 덮어쓰면 안 된다.
    } else {
        e.agent.workspaces_unlocked().await;
    }
    if matches!(retry, "before final save" | "matching old tab") {
        e.agent.save_workspaces_for_quit(false, &[live]).map_err(|err| err.to_string())?;
    }
    let saved = saved_workspaces(&path);
    let counts = workspace_tab_counts(&e).await;
    ensure(saved.get("old") == Some(&vec![old_url]) && saved.get("live") == Some(&vec![live_url]) && !counts.contains_key("old"),
        format!("quit unlock (retry: {retry}): saved {saved:?}, open {counts:?}"))?;
    if retry == "before notification" {
        e.ctl.cancel_shutdown();
        e.agent.restore_workspaces().await;
        let resumed = workspace_tab_counts(&e).await;
        ensure(resumed.get("old") == Some(&1) && resumed.get("live") == Some(&1), format!("cancelled quit: {resumed:?}"))?;
        e.agent.save_workspaces();
        ensure(saved_workspaces(&path) == saved, "cancelled quit changed the saved tabs")?;
    }
    Ok(())
}

/// 한 번에 여는 작업공간·탭 수의 상한을 넘는 저장된 탭은 열지 않아도 파일에서 지워지지 않는다. 사용자가 작업공간을 닫으면 그 작업공간의 남은 탭도 함께 버려진다.
async fn workspace_restore_never_drops_what_it_did_not_open(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |s| s.vault = tabripple_core::vault::Vault::with_key(&WS_KEY), None).await;
    let path = e.dir.join("workspaces.json");
    let urls = |tag: &str, n: usize| (0..n).map(|i| e.fx.url(&format!("plain.html?{tag}{i}"))).collect::<Vec<_>>();
    let (a_urls, b_urls) = (urls("a", 3), urls("b", 2));
    seed_workspaces(&path, &[("wa", a_urls.clone()), ("wb", b_urls.clone())]);
    // 한 탭에 뒤로 가기 기록이 있어도 복원한 탭 수는 늘어나지 않는다.
    let vault = tabripple_core::vault::Vault::with_key(&WS_KEY);
    let mut seed = tabripple_agent::wspersist::load(&vault, &path).unwrap();
    let first = &mut seed.workspaces[0].tabs[0];
    first.history = [e.fx.url("plain.html?prior"), first.url.clone()].map(|url| tabripple_core::session::SavedNav { url, ..Default::default() }).into();
    first.index = 1;
    assert!(vault.write(&path, "workspaces", &serde_json::to_vec(&seed).unwrap()).unwrap());
    e.agent.set_restore_limits(1, 2);
    let opened = e.agent.restore_workspaces().await;
    ensure(opened == 2, format!("expected two tabs of the first workspace to open, got {opened}: {:?} / {:?}", workspace_tab_counts(&e).await, e.agent.carried_workspaces()))?;
    let counts = workspace_tab_counts(&e).await;
    ensure(counts.get("wa") == Some(&2) && !counts.contains_key("wb"), format!("opened: {counts:?}"))?;
    ensure(e.agent.save_workspaces_now(), "no save after the restore")?;
    let saved = saved_workspaces(&path);
    ensure(saved.get("wa") == Some(&a_urls) && saved.get("wb") == Some(&b_urls), format!("the save dropped tabs that were not opened: {saved:?}"))?;
    ensure(e.agent.carried_workspaces().iter().map(|w| w.tabs.len()).sum::<usize>() == 3, "the not-opened tabs are not kept")?;
    // 사용자(에이전트)가 연 작업공간을 닫으면 그 작업공간의 남은 탭도 버려진다. 아직 열지 않은 작업공간은 파일에 그대로 남는다
    e.call("workspace.close", json!({ "name": "wa" })).await?;
    // 다음 주기 저장 전에 앱이 중단돼도 종료한 작업공간은 복원 파일에 없어야 한다.
    let after = saved_workspaces(&path);
    ensure(!after.contains_key("wa") && after.get("wb") == Some(&b_urls), format!("after closing wa: {after:?}"))?;
    // 데이터 지우기가 파일을 지웠다: 남겨 둔 탭을 잊고, 다음 저장이 지운 기록을 되살리지 않는다
    std::fs::remove_file(&path).map_err(|x| x.to_string())?;
    e.agent.forget_saved_workspaces();
    e.agent.save_workspaces_now();
    ensure(saved_workspaces(&path).is_empty(), format!("the wipe was undone by the next save: {:?}", saved_workspaces(&path)))?;
    Ok("tabs beyond the limits stayed in the file until their workspace was closed or the data was wiped".into())
}

/// 스크롤한 페이지에서 누르기: 가려졌는지와 실제로 맞는 노드는 문서 좌표로 묻는다(`DOM.getNodeForLocation`). 예전에는 뷰포트 좌표를 그대로 넘겨
/// 화면 위쪽(문서의 위)에 있는 다른 요소를 맞은 노드로 봤다: 덮이지 않은 링크를 "가려졌다"며 거절하고(Hacker News의 More 링크),
/// force로 누르면 그 엉뚱한 노드(여기서는 file: 링크)의 주소 검사로 막았다.
async fn clicks_on_a_scrolled_page_test_the_node_under_the_pointer(fx: &Arc<Fixtures>) -> Res {
    let e = Env::strict(fx).await;
    for force in [false, true] {
        let t = e.open("w", "scrolled.html").await?;
        let sc = e.call("page.scroll", json!({ "tab": t, "direction": "down", "amount": 200 })).await?;
        ensure(sc["scroll_y"] == 200, format!("scroll: {sc}"))?;
        let c = e.call("page.click", json!({ "tab": t, "selector": "#target", "force": force })).await?;
        ensure(c["navigated"] == true && c["title"] == "Page two", format!("force={force}: {c}"))?;
    }
    // 대조군: 정말로 가려진 요소는 스크롤한 페이지에서도 가려졌다고 알린다
    let c = e.open("w", "covered.html").await?;
    let covered = e.fail("page.click", json!({ "tab": c, "selector": "#under" })).await?;
    ensure(covered.0 == "failed" && covered.1.contains("div#ov"), format!("{covered:?}"))?;
    Ok("an uncovered link on a scrolled page is clicked (with and without force); a covered one is still refused".into())
}

/// `type`이 칸의 실제 상태를 알린다: 제출하면 칸을 비우는 페이지(할 일 앱)는 Enter 뒤의 값을, 긴 값은 잘렸다는 표시와 전체 길이를,
/// 글을 버리는 칸(숫자 칸에 글자)은 성공 대신 오류를 주고 Enter를 누르지 않는다.
async fn type_reports_the_field_as_it_is_and_refuses_rejected_text(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "agentops.html").await?;
    let r = e.call("page.type", json!({ "tab": t, "selector": "#todo", "text": "Read the 2012 observation", "submit": true })).await?;
    ensure(r["value"] == "" && r["submitted_value"] == "Read the 2012 observation" && r["submitted"] == true, format!("{r}"))?;
    let todos = e.call("page.eval", json!({ "tab": t, "expression": "document.getElementById('todos').textContent" })).await?;
    ensure(todos["value"] == "Read the 2012 observation", format!("{todos}"))?;
    let text = tabripple_agent::render::render("page.type", &r);
    ensure(text.contains("field value now \"\" (it was \"Read the 2012 observation\" when Enter was pressed)"), text)?;
    // 233글자 한글: 칸에는 다 들어가고, 응답은 200글자만 되돌려 주되 잘렸다고 알린다
    let long: String = "가".repeat(233);
    let r = e.call("page.type", json!({ "tab": t, "selector": "#long", "text": long })).await?;
    ensure(r["value"].as_str().map(|v| v.chars().count()) == Some(200) && r["value_truncated"] == true && r["value_chars"] == 233 && r["value_matches"] == true, format!("{r}"))?;
    ensure(tabripple_agent::render::render("page.type", &r).contains("(first 200 of 233 chars)"), "the cut is not printed")?;
    // 숫자 칸에 글자: 칸이 버린다. 오류이고 Enter는 누르지 않았다
    e.call("page.eval", json!({ "tab": t, "expression": "window.__enters=0;document.getElementById('num').addEventListener('keydown',ev=>{if(ev.key==='Enter')window.__enters++});1" })).await?;
    let (kind, msg) = e.fail("page.type", json!({ "tab": t, "selector": "#num", "text": "abc", "submit": true })).await?;
    ensure(kind == "failed" && msg.contains("type=number") && msg.contains("did not take the text"), format!("{kind}: {msg}"))?;
    let enters = e.call("page.eval", json!({ "tab": t, "expression": "window.__enters" })).await?;
    ensure(enters["value"] == 0, format!("Enter was pressed on a rejected value: {enters}"))?;
    let ok = e.call("page.type", json!({ "tab": t, "selector": "#num", "text": "42" })).await?;
    ensure(ok["value"] == "42" && ok["value_matches"] == true, format!("{ok}"))?;
    // 받자마자 글을 가져가고 칸을 비우는 칸(바코드 칸): 실패가 아니다. 글은 한 번만 들어갔고(스크립트로 다시 넣지 않는다) Enter도 한 번이다
    let r = e.call("page.type", json!({ "tab": t, "selector": "#scan", "text": "SKU-123", "submit": true })).await?;
    ensure(r["consumed_by_page"] == true && r["value"] == "" && r["value_matches"] == false && r["via"] == "keyboard" && r["submitted"] == true, format!("{r}"))?;
    let seen = e.call("page.eval", json!({ "tab": t, "expression": "[window.__scanned, window.__scanEnters]" })).await?;
    ensure(seen["value"] == json!([["SKU-123"], 1]), format!("the page got: {seen}"))?;
    ensure(tabripple_agent::render::render("page.type", &r).contains("Do not type it again"), "the consumed input is not printed")?;
    // beforeinput을 막기만 하고 스크립트로 넣은 값도 지우는 칸(숫자만): 받은 것이 아니라 거절이다. Enter는 누르지 않는다
    let (kind, msg) = e.fail("page.type", json!({ "tab": t, "selector": "#numw", "text": "abc", "submit": true })).await?;
    ensure(kind == "failed" && msg.contains("did not take the text"), format!("{kind}: {msg}"))?;
    let enters = e.call("page.eval", json!({ "tab": t, "expression": "window.__numwEnters" })).await?;
    ensure(enters["value"] == 0, format!("Enter was pressed on a rejected value: {enters}"))?;
    // beforeinput을 막고 제 화면에 옮기는 칸(PIN 패드): 칸은 비어 있어도 받은 것이다
    // 다만 칸이 글을 담은 적이 없어 확실하지 않으므로 submit을 달라고 해도 Enter는 누르지 않고 그렇다고 알린다
    let r = e.call("page.type", json!({ "tab": t, "selector": "#pin", "text": "12a", "submit": true })).await?;
    ensure(r["consumed_by_page"] == true && r["value"] == "" && r["submitted"] == false && r["submit_skipped"] == true, format!("{r}"))?;
    let shown = e.call("page.eval", json!({ "tab": t, "expression": "[document.getElementById('pinview').textContent, window.__pinEnters]" })).await?;
    ensure(shown["value"] == json!(["12*", 0]), format!("{shown}"))?;
    ensure(tabripple_agent::render::render("page.type", &r).contains("Enter was NOT pressed"), "the skipped Enter is not printed")?;
    // Enter를 누를 때의 값은 따로 길이와 잘림을 단다
    let long: String = "나".repeat(233);
    let r = e.call("page.type", json!({ "tab": t, "selector": "#todo", "text": long, "submit": true })).await?;
    ensure(r["value"] == "" && r["value_truncated"] == false && r["submitted_value_chars"] == 233 && r["submitted_value_truncated"] == true, format!("{r}"))?;
    ensure(r["submitted_value"].as_str().map(|v| v.chars().count()) == Some(200), format!("{r}"))?;
    ensure(tabripple_agent::render::render("page.type", &r).contains(", first 200 of 233 chars when Enter was pressed)"), "the cut submitted value is not printed as cut")?;
    Ok("submitted value and the value after Enter, a long value flagged as cut, rejected text refused without Enter".into())
}

/// 초점을 받지 않는 요소(꺼진 칸)에 키를 누르라고 하면 거절한다: 예전에는 `focus()`가 아무 일도 하지 않은 채 성공으로 보고, 키는 앞서 초점이 있던 칸으로 갔다.
async fn press_on_an_element_that_cannot_take_focus_is_refused(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "agentops.html").await?;
    e.call("page.type", json!({ "tab": t, "selector": "#first", "text": "x" })).await?;
    let (kind, msg) = e.fail("page.press", json!({ "tab": t, "selector": "#dis", "key": "b" })).await?;
    ensure(kind == "failed" && msg.contains("could not focus"), format!("{kind}: {msg}"))?;
    let v = e.call("page.eval", json!({ "tab": t, "expression": "[document.getElementById('first').value, document.getElementById('dis').value]" })).await?;
    ensure(v["value"] == json!(["x", ""]), format!("the key went somewhere: {v}"))?;
    // 초점을 받는 칸은 그대로 된다
    let p = e.call("page.press", json!({ "tab": t, "selector": "#first", "key": "b" })).await?;
    ensure(p["pressed"] == "b", format!("{p}"))?;
    Ok("a key aimed at a disabled field is refused and goes nowhere".into())
}

/// 같은 문서 안의 이동(pushState, #조각)도 이동이다: 누르기와 뒤로 가기가 navigated로 알리고, `wait navigation`이 끝난다.
/// 새 작업공간 탭의 첫 페이지에서 뒤로 가기는 탭을 만들 때의 빈 문서로 가지 않고 돌아갈 페이지가 없다고 알린다.
async fn back_and_wait_see_same_document_navigations(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "agentops.html").await?;
    let pushed = e.call("page.click", json!({ "tab": t, "selector": "#push" })).await?;
    ensure(pushed["navigated"] == true && pushed["url"].as_str().unwrap_or("").ends_with("?pushed=1"), format!("{pushed}"))?;
    let back = e.call("page.back", json!({ "tab": t })).await?;
    ensure(back["navigated"] == true && back["url"].as_str().unwrap_or("").ends_with("agentops.html"), format!("back over pushState: {back}"))?;
    let frag = e.call("page.click", json!({ "tab": t, "selector": "#frag" })).await?;
    ensure(frag["navigated"] == true && frag["url"].as_str().unwrap_or("").ends_with("#section-two"), format!("{frag}"))?;
    let back = e.call("page.back", json!({ "tab": t })).await?;
    ensure(back["navigated"] == true && !back["url"].as_str().unwrap_or("#").contains('#'), format!("back over a fragment: {back}"))?;
    e.call("page.eval", json!({ "tab": t, "expression": "setTimeout(()=>history.pushState({},'','?later=1'),300);1" })).await?;
    let w = e.call("page.wait", json!({ "tab": t, "for": "navigation", "timeout_ms": 4000 })).await?;
    ensure(w["url"].as_str().unwrap_or("").ends_with("?later=1"), format!("{w}"))?;
    // 새 작업공간의 첫 페이지
    let fresh = e.open("fresh", "page2.html").await?;
    let (kind, msg) = e.fail("page.back", json!({ "tab": fresh })).await?;
    ensure(kind == "failed" && msg.contains("no earlier page"), format!("{kind}: {msg}"))?;
    ensure(target_url(&e, &fresh).await.ends_with("page2.html"), "the first page was left")?;
    // 중간에 직접 연 빈 페이지는 돌아갈 수 있는 페이지다(A → about:blank → B에서 뒤로 가기는 about:blank로)
    e.call("page.goto", json!({ "tab": fresh, "url": "about:blank" })).await?;
    e.call("page.goto", json!({ "tab": fresh, "url": e.fx.url("agentops.html") })).await?;
    let back = e.call("page.back", json!({ "tab": fresh })).await?;
    ensure(back["navigated"] == true && back["url"] == "about:blank", format!("back to an explicit blank page: {back}"))?;
    let back = e.call("page.back", json!({ "tab": fresh })).await?;
    ensure(back["url"].as_str().unwrap_or("").ends_with("page2.html"), format!("{back}"))?;
    Ok("pushState and fragment navigations report navigated, back over them too, wait navigation ends; no back to the blank start page".into())
}

/// 보이는 요소 기다리기는 맞는 요소 중 하나라도 보이면 끝난다(숨은 모바일용 짝이 앞에 있어도).
async fn wait_for_a_visible_selector_looks_past_hidden_duplicates(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "agentops.html").await?;
    let w = e.call("page.wait", json!({ "tab": t, "for": "selector", "value": ".ctl", "timeout_ms": 3000 })).await?;
    ensure(w["matched"] == true, format!("{w}"))?;
    let (kind, _) = e.fail("page.wait", json!({ "tab": t, "for": "selector", "value": "#mobile", "timeout_ms": 500 })).await?;
    ensure(kind == "timeout", "a hidden element counted as visible")?;
    e.call("page.wait", json!({ "tab": t, "for": "selector", "value": "#mobile", "state": "attached", "timeout_ms": 500 })).await?;
    // 자리는 차지하지만 visibility:hidden인 요소는 보이지 않는다(맞는 요소 모두에 같은 규칙)
    let (kind, _) = e.fail("page.wait", json!({ "tab": t, "for": "selector", "value": ".ghost", "timeout_ms": 500 })).await?;
    ensure(kind == "timeout", "a visibility:hidden element counted as visible")?;
    Ok("visible waits look at every match".into())
}

/// 새 탭을 여는 누르기는 연 탭의 id를 알린다(`opened_tabs`): 에이전트가 그 탭으로 이어 갈 수 있다.
async fn click_reports_the_tabs_it_opened(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "agentops.html").await?;
    let one = e.call("page.click", json!({ "tab": t, "selector": "#pop" })).await?;
    let ids: Vec<String> = one["opened_tabs"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    ensure(ids.len() == 1 && one["navigated"] == false, format!("{one}"))?;
    ensure(tabripple_agent::render::render("page.click", &one).contains(&format!("opened 1 new tab(s): {}", ids[0])), "the new tab is not printed")?;
    // 알린 탭은 같은 작업공간의 에이전트 탭이라 바로 쓸 수 있다
    let read = e.call("page.read", json!({ "tab": ids[0] })).await?;
    ensure(read["text"].as_str().unwrap_or("").contains("You reached page two"), format!("{read}"))?;
    let win = e.call("page.click", json!({ "tab": t, "selector": "#winopen" })).await?;
    let won: Vec<&str> = win["opened_tabs"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    ensure(won.len() == 1 && won[0] != ids[0], format!("{win}"))?;
    let plain = e.call("page.click", json!({ "tab": t, "selector": "#first" })).await?;
    ensure(plain["opened_tabs"] == json!([]), format!("{plain}"))?;
    Ok("target=_blank and window.open clicks name the tabs they opened".into())
}

/// 사용자 탭이 숨기는 사이트에 연 탭은 탭 목록처럼 `opened_tabs`에도 나오지 않는다.
async fn opened_tabs_hide_tabs_the_listing_hides(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"sensitive_sites": ["127.0.0.1/page2.html"]}"#)).await;
    let user = user_open(&e, &e.fx.url("agentops.html"), None).await?;
    let before: Vec<String> = e.ctl.list_tabs().into_iter().map(|v| v.id).collect();
    let c = e.call("page.click", json!({ "tab": user, "selector": "#pop" })).await?;
    ensure(c["opened_tabs"] == json!([]), format!("a hidden tab id was reported: {c}"))?;
    // 탭은 정말 열렸다(숨었을 뿐)
    let opened = wait_for(5000, || async { e.ctl.list_tabs().iter().any(|v| !before.contains(&v.id) && v.url.ends_with("page2.html")) }).await;
    ensure(opened, "the click did not open a tab")?;
    Ok("a tab the user's click opened on a hidden site is not named in opened_tabs".into())
}

/// `read`는 iframe·frameset의 글을 프레임마다 머리를 달아 담고(숨은 iframe은 뺀다), PDF는 글을 뽑지 못했다고 알린다.
/// 링크를 하나도 달라고 하지 않으면(link_limit=0) 이어 읽을 자리를 가리키지 않는다. 형식이 틀린 인자는 거절한다.
async fn read_includes_frames_and_says_what_a_pdf_is(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::new(fx).await;
    let t = e.open("w", "readframes.html").await?;
    wait_for(8000, || async { e.ctl.child_frames(&t).len() == 1 }).await;
    let r = e.call("page.read", json!({ "tab": t })).await?;
    let text = r["text"].as_str().unwrap_or("");
    ensure(text.starts_with("Outer text") && text.contains("Frame input") && text.contains("You reached page two"), format!("{text:?}"))?;
    ensure(r["frames"].as_array().map(Vec::len) == Some(2) && !text.contains("hidden frame text"), format!("{r}"))?;
    ensure(text.contains("[frame 1: \"inner\" ") && r["total_chars"].as_u64() == Some(text.chars().count() as u64), format!("{r}"))?;
    let fs = e.open("w", "frameset.html").await?;
    let r = e.call("page.read", json!({ "tab": fs })).await?;
    let text = r["text"].as_str().unwrap_or("");
    ensure(text.contains("Frame input") && text.contains("You reached page two"), format!("frameset: {text:?}"))?;
    // PDF: 탭으로 열어 읽어도, web_read의 fallback으로 읽어도 빈 글을 소리 없이 주지 않는다
    let pdf = e.open("w", "doc.pdf").await?;
    let r = e.call("page.read", json!({ "tab": pdf })).await?;
    ensure(r["pdf"] == true && r["content_type"] == "application/pdf" && r["note"].as_str().unwrap_or("").contains("PDF"), format!("{r}"))?;
    ensure(tabripple_agent::render::render("page.read", &r).contains("its text is not extracted"), "the PDF note is not printed")?;
    let w = e.call("web.read", json!({ "url": e.fx.url("doc.pdf"), "fallback": true, "workspace": "w" })).await?;
    ensure(w["engine"] == "chromium-tab" && w["pdf"] == true && w["tab"].as_str().is_some(), format!("{w}"))?;
    ensure(tabripple_agent::render::render("web.read", &w).contains("its text is not extracted"), "web_read does not print the PDF note")?;
    // link_limit=0
    let links = e.open("w", "links.html").await?;
    let r = e.call("page.read", json!({ "tab": links, "link_limit": 0, "link_offset": 3 })).await?;
    let out = tabripple_agent::render::render("page.read", &r);
    ensure(r["next_link_offset"].is_null() && out.contains("none listed (link_limit=0)") && !out.contains("read on with link_offset"), out)?;
    // 형식이 틀린 인자: 기본값으로 조용히 실행하지 않는다
    let (kind, msg) = e.fail("page.read", json!({ "tab": links, "max_chars": "16" })).await?;
    ensure(kind == "invalid" && msg.contains("max_chars must be a whole number"), format!("{kind}: {msg}"))?;
    Ok("iframe and frameset text included with headers, hidden iframe left out, PDFs explained, link_limit=0 has no cursor, mistyped arguments refused".into())
}

/// `web_read`의 링크도 `read`처럼 나눠 읽는다(`link_limit`, `link_offset`, `link_filter`). 잘린 개요는 글에도 잘렸다고 적는다.
async fn web_read_links_page_like_read(fx: &Arc<Fixtures>) -> Res {
    ensure_helper()?;
    let e = Env::new(fx).await;
    let url = e.fx.url("longread.html");
    let first = e.call("web.read", json!({ "url": url, "max_chars": 100, "link_limit": 100 })).await?;
    ensure(first["links"].as_array().map(Vec::len) == Some(100) && first["links_total"] == 300 && first["next_link_offset"] == 100, format!("{}", first["links_total"]))?;
    ensure(tabripple_agent::render::render("web.read", &first).contains("[links 1-100 of 300; read on with link_offset=100]"), "web_read cursor not printed")?;
    let last = e.call("web.read", json!({ "url": url, "max_chars": 10, "link_offset": 290 })).await?;
    ensure(last["links"].as_array().map(Vec::len) == Some(10) && last["next_link_offset"].is_null() && last["links"][9]["text"] == "Link number 300", format!("{}", last["links"]))?;
    let f = e.call("web.read", json!({ "url": url, "max_chars": 10, "link_filter": "NUMBER 29" })).await?;
    ensure(f["links"].as_array().map(Vec::len) == Some(11) && f["links_total"] == 11 && f["links_unfiltered_total"] == 300 && f["links_filtered"] == true, format!("{f}"))?;
    let none = e.call("web.read", json!({ "url": url, "max_chars": 10, "link_limit": 0 })).await?;
    ensure(none["links"] == json!([]) && none["links_total"] == 300 && none["next_link_offset"].is_null(), format!("{none}"))?;
    let snap = e.call("web.read", json!({ "url": url, "max_chars": 200, "snapshot": true })).await?;
    ensure(snap["snapshot_truncated"] == true && tabripple_agent::render::render("web.read", &snap).contains("[snapshot cut"), "a cut snapshot is not printed as cut")?;
    Ok("web_read links paginate and filter like read; a cut snapshot says so".into())
}

/// `read`가 iframe 글에도 최상위 문서와 같은 사이트 규칙을 쓴다. 격리된 작업공간에서 허용하지 않은 사이트의 페이지가 로그인 허용 사이트의 iframe을
/// 품었으면, 그 글을 돌려주면서 유출 잠금을 건다(예전에는 잠금 없이 돌려줬다). 사용자 탭은 숨기는 사이트(`sensitive_sites`)의 iframe 글을 빼고,
/// `hide_sensitive_sites`면 문서 종류를 확인할 수 없는 iframe 글을 모두 뺀다.
async fn read_applies_the_site_rules_to_each_frame(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"isolate_workspaces": true, "login_sites": ["localhost"], "egress_lock_minutes": 60}"#)).await;
    let t = e.open("iso", "readframes.html").await?;
    wait_for(8000, || async { e.ctl.child_frames(&t).len() == 1 }).await;
    ensure(e.call("status", json!({})).await?["egress_locked"] == false, "opening a page on a site that is not a login site engaged the lock")?;
    let r = e.call("page.read", json!({ "tab": t })).await?;
    ensure(r["text"].as_str().unwrap_or("").contains("You reached page two"), format!("{r}"))?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == true, "reading a login site's frame did not engage the lock")?;
    // 사용자 탭: 숨기는 사이트의 iframe은 빼고 그렇다고 알린다
    let e = Env::new(fx).await;
    let user = user_open(&e, &e.fx.url("readframes.html"), None).await?;
    wait_for(8000, || async { e.ctl.child_frames(&user).len() == 1 }).await;
    let all = e.call("page.read", json!({ "tab": user })).await?;
    ensure(all["text"].as_str().unwrap_or("").contains("You reached page two") && all["frames_withheld"] == 0, format!("{all}"))?;
    e.settings(r#"{"sensitive_sites": ["localhost"]}"#);
    let r = e.call("page.read", json!({ "tab": user })).await?;
    let text = r["text"].as_str().unwrap_or("");
    ensure(text.contains("Frame input") && !text.contains("You reached page two") && r["frames_withheld"] == 1, format!("{r}"))?;
    ensure(tabripple_agent::render::render("page.read", &r).contains("1 iframe(s) left out by the agent's site rules"), "the withheld frame is not printed")?;
    e.settings(r#"{"hide_sensitive_sites": true}"#);
    let r = e.call("page.read", json!({ "tab": user })).await?;
    let text = r["text"].as_str().unwrap_or("");
    // 숨은 iframe(display:none)은 규칙이 뺀 수에 들지 않는다(보이는지 먼저 본다)
    ensure(text.contains("Outer text") && !text.contains("Frame input") && !text.contains("You reached page two") && r["frames_withheld"] == 2, format!("{r}"))?;
    Ok("a login site's frame engages the egress lock; user tabs leave out frames of hidden sites (and all frames with hide_sensitive_sites)".into())
}

/// `read`는 사람이 볼 수 있는 iframe의 글만 담는다: visibility:hidden, 투명한 조상, 화면 밖, 1px 상자에 잘린 iframe은 뺀다(에이전트 탭과 사용자 탭 모두).
async fn read_takes_text_only_from_visible_frames(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let agent = e.open("w", "hiddenframes.html").await?;
    let user = user_open(&e, &e.fx.url("hiddenframes.html"), None).await?;
    for t in [&agent, &user] {
        wait_for(8000, || async { e.ctl.child_frames(t).len() == 1 }).await;
        let r = e.call("page.read", json!({ "tab": t })).await?;
        let text = r["text"].as_str().unwrap_or("");
        ensure(text.contains("shown frame text") && text.contains("You reached page two"), format!("{r}"))?;
        for hidden in ["visibility hidden frame text", "transparent frame text", "offscreen frame text", "clipped frame text"] {
            ensure(!text.contains(hidden), format!("{hidden:?} was read: {text:?}"))?;
        }
        ensure(r["frames"].as_array().map(Vec::len) == Some(2), format!("{r}"))?;
    }
    Ok("hidden, transparent, offscreen and clipped iframes are left out; visible ones are read".into())
}

/// iframe 읽기는 시간과 개수가 묶여 있다: 답하지 않는 iframe 하나가 `read`를 30초씩 묶지 않고 읽지 못한 프레임으로 알린다. 글 없는 프레임도 개수 한도에 센다.
/// 돌려줄 글자 범위가 이미 차면 iframe을 더 읽지 않고 그렇다고 알리며, offset으로 이어 읽으면 읽는다.
async fn read_bounds_the_time_and_count_of_frame_reads(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    // 글자 범위가 본문으로 찼다: iframe은 아직 보지 않았다
    let t = e.open("w", "readframes.html").await?;
    wait_for(8000, || async { e.ctl.child_frames(&t).len() == 1 }).await;
    let r = e.call("page.read", json!({ "tab": t, "max_chars": 5 })).await?;
    ensure(r["truncated"] == true && r["frames_pending"] == true && r["frames"] == json!([]), format!("{r}"))?;
    ensure(tabripple_agent::render::render("page.read", &r).contains("read when you continue with offset"), "pending frames are not printed")?;
    let r = e.call("page.read", json!({ "tab": t, "offset": 11, "max_chars": 100000 })).await?;
    ensure(r["frames_pending"] == false && r["frames"].as_array().map(Vec::len) == Some(2) && r["text"].as_str().unwrap_or("").contains("You reached page two"), format!("{r}"))?;
    // 글 없는 iframe 45개 뒤의 글 있는 iframe: 읽으려 한 프레임 40개에서 멈추고 나머지 6개를 읽지 못했다고 알린다
    let many = e.open("w", "manyframes.html").await?;
    wait_for(8000, || async { eval_in(&e, &many, "document.querySelectorAll('iframe').length").await.ok() == Some(json!(46)) }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = e.call("page.read", json!({ "tab": many })).await?;
    ensure(!r["text"].as_str().unwrap_or("").contains("last frame text") && r["frames_unread"] == 6, format!("{r}"))?;
    // 답하지 않는 iframe(렌더러를 붙잡는 스크립트)
    let slow = e.open("w", "slowframe.html").await?;
    wait_for(8000, || async { e.ctl.child_frames(&slow).len() == 1 }).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let t0 = Instant::now();
    let r = e.call("page.read", json!({ "tab": slow })).await?;
    let took = t0.elapsed();
    ensure(took < Duration::from_secs(8), format!("read took {took:?} with a busy frame"))?;
    let text = r["text"].as_str().unwrap_or("");
    ensure(text.contains("Outer slow-frame text") && !text.contains("busy frame text") && r["frames_unread"].as_u64() >= Some(1), format!("{r}"))?;
    ensure(tabripple_agent::render::render("page.read", &r).contains("could not be read"), "the unread frame is not printed")?;
    Ok(format!("pending frames reported and read on with offset; frames without text count toward the limit; a busy frame took {took:?} and was reported unread"))
}

/// iframe 글이 읽기 한도(200만 글자)에서 잘리면 `source_truncated`로 알린다(예전에는 잘린 것을 버리고 false라고 했다).
async fn read_reports_frame_text_cut_at_the_limit(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "bigframe.html").await?;
    wait_for(8000, || async { eval_in(&e, &t, "(()=>{try{return document.getElementById('big').contentDocument.getElementById('t').textContent.length}catch(e){return 0}})()").await.ok() == Some(json!(2_100_000)) }).await;
    let r = e.call("page.read", json!({ "tab": t, "offset": 2_000_000, "max_chars": 10 })).await?;
    ensure(r["source_truncated"] == true && r["frames"][0]["chars"] == 2_000_000 && r["truncated"] == true, format!("{}", json!({ "source_truncated": r["source_truncated"], "frames": r["frames"], "truncated": r["truncated"], "frames_unread": r["frames_unread"] })))?;
    ensure(tabripple_agent::render::render("page.read", &r).contains("more text than the reader's own limit"), "the cut is not printed")?;
    Ok("frame text cut at 2,000,000 characters is reported as source_truncated".into())
}

/// `snapshot`도 iframe에 `read`와 같은 규칙을 쓴다(예전에는 모든 iframe을 규칙 없이 담았다): 로그인 허용 사이트의 iframe을 담으면 유출 잠금을 걸고,
/// 사용자 탭은 숨기는 사이트의 iframe을 빼며(`frames_withheld`), 보이지 않는 iframe은 담지 않고, 답하지 않는 iframe은 기다리지 않고 `frames_unread`로 알린다.
async fn snapshot_applies_the_frame_rules_of_read(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"isolate_workspaces": true, "login_sites": ["localhost"], "egress_lock_minutes": 60}"#)).await;
    let t = e.open("iso", "readframes.html").await?;
    wait_for(8000, || async { e.ctl.child_frames(&t).len() == 1 }).await;
    ensure(e.call("status", json!({})).await?["egress_locked"] == false, "opening the page engaged the lock")?;
    let s = e.call("page.snapshot", json!({ "tab": t })).await?;
    ensure(s["text"].as_str().unwrap_or("").contains("Second page"), format!("{s}"))?;
    ensure(e.call("status", json!({})).await?["egress_locked"] == true, "a snapshot of a login site's frame did not engage the lock")?;
    let e = Env::new(fx).await;
    let user = user_open(&e, &e.fx.url("readframes.html"), None).await?;
    wait_for(8000, || async { e.ctl.child_frames(&user).len() == 1 }).await;
    e.settings(r#"{"sensitive_sites": ["localhost"]}"#);
    let s = e.call("page.snapshot", json!({ "tab": user })).await?;
    let text = s["text"].as_str().unwrap_or("");
    ensure(text.contains("Frame input") && !text.contains("Second page") && s["frames_withheld"] == 1, format!("{s}"))?;
    ensure(tabripple_agent::render::render("page.snapshot", &s).contains("1 iframe(s) left out by the agent's site rules"), "the withheld frame is not printed")?;
    e.settings(r#"{"hide_sensitive_sites": true}"#);
    let s = e.call("page.snapshot", json!({ "tab": user })).await?;
    let text = s["text"].as_str().unwrap_or("");
    ensure(!text.contains("Frame input") && !text.contains("Second page") && s["frames_withheld"] == 2, format!("{s}"))?;
    // 보이지 않는 iframe
    let hidden = e.open("w", "hiddenframes.html").await?;
    wait_for(8000, || async { e.ctl.child_frames(&hidden).len() == 1 }).await;
    let s = e.call("page.snapshot", json!({ "tab": hidden })).await?;
    let text = s["text"].as_str().unwrap_or("");
    ensure(text.contains("shown frame text") && text.contains("Second page"), format!("{text}"))?;
    for gone in ["visibility hidden frame text", "transparent frame text", "offscreen frame text", "clipped frame text"] {
        ensure(!text.contains(gone), format!("{gone:?} is in the snapshot: {text}"))?;
    }
    // 답하지 않는 iframe
    let slow = e.open("w", "slowframe.html").await?;
    wait_for(8000, || async { e.ctl.child_frames(&slow).len() == 1 }).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let t0 = Instant::now();
    let s = e.call("page.snapshot", json!({ "tab": slow })).await?;
    let took = t0.elapsed();
    ensure(took < Duration::from_secs(12) && s["frames_unread"].as_u64() >= Some(1) && s["text"].as_str().unwrap_or("").contains("Outer slow-frame text"), format!("{took:?}: {s}"))?;
    Ok(format!("login-site frame locks, hidden-site frames withheld, invisible frames left out, a busy frame reported unread after {took:?}"))
}

/// iframe 글과 트리는 승인한 문서의 것만 돌려준다: 숨기는 주소와 보통 주소를 20ms마다 오가는 iframe을 여러 번 읽어도,
/// 승인한 뒤 숨기는 주소로 넘어간 문서의 글은 한 번도 나오지 않는다(읽은 뒤 로더·주소가 바뀌었으면 버린다).
async fn frame_content_is_bound_to_the_approved_document(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"sensitive_sites": ["127.0.0.1/flip-secret.html"]}"#)).await;
    let user = user_open(&e, &e.fx.url("flip.html"), None).await?;
    let (mut plain, mut dropped) = (0, 0);
    for i in 0..40 {
        let (m, key) = if i % 4 == 3 { ("page.snapshot", "text") } else { ("page.read", "text") };
        let r = e.call(m, json!({ "tab": user })).await?;
        let text = r[key].as_str().unwrap_or("");
        ensure(!text.contains("SECRET FLIP TEXT") && !text.contains("Secret button"), format!("{m} returned the hidden document: {text}"))?;
        plain += usize::from(text.contains("plain flip text"));
        dropped += (r["frames_unread"].as_u64().unwrap_or(0) + r["frames_withheld"].as_u64().unwrap_or(0)) as usize;
    }
    Ok(format!("40 reads/snapshots of a flipping frame never returned the hidden document ({plain} with the plain one, {dropped} frames dropped or withheld)"))
}

/// 이어 읽기의 offset은 지난번에 읽지 못한 iframe이 이번에 읽혀도 어긋나지 않는다: 지난번에 담은 iframe을 먼저, 새로 읽힌 iframe은 그 뒤에 둔다
/// (여기서는 트리에서 앞선 iframe이 처음에는 숨어 있다가 보이게 된다).
async fn read_offsets_stay_stable_when_a_frame_appears_before_another(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "growframes.html").await?;
    let whole = e.call("page.read", json!({ "tab": t, "max_chars": 100000 })).await?;
    let full = whole["text"].as_str().unwrap_or("").to_string();
    ensure(full.contains("BRAVO-END") && !full.contains("ALPHA-LATE"), format!("{full:?}"))?;
    let cut = full.find("b150").ok_or("no b150")?;
    let cut = full[..cut].chars().count();
    let first = e.call("page.read", json!({ "tab": t, "max_chars": cut })).await?;
    ensure(first["next_offset"] == cut, format!("{first}"))?;
    ensure(wait_for(5000, || async { eval_in(&e, &t, "document.getElementById('alpha').style.visibility").await.ok() == Some(json!("visible")) }).await, "the first frame did not become visible")?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let next = e.call("page.read", json!({ "tab": t, "offset": cut, "max_chars": 100000 })).await?;
    let text = next["text"].as_str().unwrap_or("");
    let rest: String = full.chars().skip(cut).collect();
    ensure(text.starts_with(&rest) && text.contains("ALPHA-LATE") && next["frames_shifted"] == false, format!("continued with {:?}", text.chars().take(80).collect::<String>()))?;
    // 처음부터 다시 읽으면 트리 차례대로(이제 보이는 첫 iframe이 먼저): 이어 읽기만 지난 차례를 지킨다
    let fresh = e.call("page.read", json!({ "tab": t, "max_chars": 100000 })).await?;
    let ft = fresh["text"].as_str().unwrap_or("");
    ensure(ft.find("ALPHA-LATE") < ft.find("BRAVO-START"), format!("a fresh read does not follow the tree order: {:?}", ft.chars().take(120).collect::<String>()))?;
    Ok("a continued read keeps the frames it already returned in place and appends the new one".into())
}

/// 본문이 돌려줄 글자 범위를 채우면 iframe을 묻지 않는다: 답하지 않는 iframe이 있어도 시간을 쓰지 않고, iframe이 있다고만 알린다.
async fn read_skips_frames_when_the_page_text_fills_the_window(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let slow = e.open("w", "slowframe.html").await?;
    wait_for(8000, || async { e.ctl.child_frames(&slow).len() == 1 }).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let t0 = Instant::now();
    let r = e.call("page.read", json!({ "tab": slow, "max_chars": 5 })).await?;
    let took = t0.elapsed();
    ensure(took < Duration::from_millis(1000) && r["frames_pending"] == true && r["frames_unread"] == 0 && r["truncated"] == true, format!("{took:?}: {r}"))?;
    Ok(format!("a window filled by the page text returned in {took:?} without asking the busy frame"))
}

/// 부분 스냅샷(`root=<iframe ref>`)은 그 iframe을 먼저 본다: 앞의 iframe 45개가 개수 한도(40)를 다 써도 그 안의 내용이 나온다.
async fn scoped_snapshot_reaches_a_frame_past_the_limit(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "manyframes.html").await?;
    wait_for(8000, || async { eval_in(&e, &t, "document.querySelectorAll('iframe').length").await.ok() == Some(json!(46)) }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let full = e.call("page.snapshot", json!({ "tab": t })).await?;
    let text = full["text"].as_str().unwrap_or("");
    ensure(!text.contains("last frame text") && full["frames_unread"].as_u64() >= Some(1), format!("{full}"))?;
    let line = text.lines().find(|l| l.contains("iframe \"Last frame\"")).ok_or(format!("no iframe line: {text}"))?;
    let r = line.split("[ref=").nth(1).and_then(|x| x.split(']').next()).ok_or(format!("no ref: {line}"))?;
    let scoped = e.call("page.snapshot", json!({ "tab": t, "root": r })).await?;
    ensure(scoped["text"].as_str().unwrap_or("").contains("last frame text"), format!("{scoped}"))?;
    Ok("root=<iframe ref> reads that iframe even when the frames before it use up the limit".into())
}

// ---- 측정(기본 실행에 들지 않는다: 이름을 그대로 줘야 돈다) ----

/// 측정용 가짜 메모리 값: 살아 있는 탭마다 40MB(제품처럼 예산(`budget_mb`)으로 동결을 정하게 한다. 헤드리스 시험에는 탭별 메모리가 없다).
struct FlatFootprint(Controller);

impl tabripple_core::FootprintSource for FlatFootprint {
    fn sample(&self) -> tabripple_core::ProcSample {
        let mut s = tabripple_core::ProcSample::default();
        for (i, t) in self.0.list_tabs().into_iter().filter(|t| !t.frozen && t.attached).enumerate() {
            let pid = 900_000 + i as u32;
            s.tab_pids.insert(t.id, vec![pid]);
            s.pid_bytes.insert(pid, 40 * 1_048_576);
        }
        s
    }
}

/// `type`이 대화 상자에 막혀 중간에 끝나도(명령이 버려진다) 넣는 동안 칸에 건 지켜보기(듣개·관찰자)를 페이지에 남기지 않는다.
async fn an_interrupted_type_leaves_no_probe_on_the_field(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let t = e.open("w", "typealert.html").await?;
    let blocked = e.fail("page.type", json!({ "tab": t, "selector": "#q", "text": "hello" })).await?;
    ensure(blocked.0 == "blocked", format!("{blocked:?}"))?;
    e.call("page.dialog", json!({ "tab": t, "action": "accept" })).await?;
    let probes = "Object.getOwnPropertyNames(document.querySelector('#q')).filter(n => n.startsWith('__tabrippleType')).length";
    let left = wait_for(5000, || async { eval_in(&e, &t, probes).await.ok() == Some(json!(0)) }).await;
    ensure(left, format!("the typing probe stayed on the field: {:?}", eval_in(&e, &t, probes).await))?;
    Ok("the probe was removed after the interrupted type".into())
}

/// 작업공간마다 살아 있는 탭은 6개까지다: 7번째를 열면 쉬는 시간이 지난 가장 오래 안 쓴 탭(창의 보던 탭이어도)이 잠든다.
/// 여는 호출은 그 동결을 기다리지 않는다: 동결은 뒤에서 끝나고 살아 있는 탭이 6개로 돌아온다.
/// 탭은 닫지 않으므로 에이전트가 그 탭을 다시 쓰면 되살아나 같은 페이지에서 명령이 돈다.
async fn workspace_tab_cap_sleeps_the_oldest_and_it_wakes_on_use(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"busy_secs": 1}"#)).await;
    let mut tabs = Vec::new();
    for i in 0..6 {
        let t = e.call("tabs.open", json!({ "url": e.fx.url(&format!("page2.html?cap-{i}")), "workspace": "cap" })).await?;
        tabs.push(t["tab"].as_str().unwrap().to_string());
    }
    let first = tabs[0].clone();
    let view = |id: &str| e.ctl.list_tabs().into_iter().find(|t| t.id == id);
    // 가장 오래된 탭을 창의 보던 탭으로 만든다(새 탭은 앞에 열린다)
    e.ctl.activate(&first).await.map_err(|e| e.to_string())?;
    ensure(wait_for(3000, || async { view(&first).is_some_and(|t| t.active) }).await, "the first tab did not become the window's visible tab")?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let t0 = Instant::now();
    e.call("tabs.open", json!({ "url": e.fx.url("page2.html?cap-6"), "workspace": "cap" })).await?;
    let open_ms = t0.elapsed().as_millis();
    let live = || e.ctl.list_tabs().into_iter().filter(|t| !t.frozen && e.agent.workspace_of_tab(&t.id).as_deref() == Some("cap")).count();
    ensure(wait_for(15_000, || async { live() <= 6 }).await, format!("{} live workspace tabs after the 7th open", live()))?;
    let live = live();
    // 가장 오래 안 쓴 탭(보던 탭)을 먼저 고른다. 7번째 탭이 같은 창에서 앞에 열리며 보던 탭이 바뀌면(자동 동결의 "다녀감") 그 탭은 이번에 건너뛰고
    // 다음으로 오래된 탭이 잠든다. 에이전트가 지금 쓰는 탭(마지막에 쓴 탭)은 잠들지 않는다
    let slept = tabs.iter().find(|id| view(id).is_some_and(|t| t.frozen)).cloned().ok_or("no tab of the workspace was put to sleep")?;
    ensure(slept != tabs[5], "the tab the agent used last was put to sleep")?;
    let n = tabs.iter().position(|id| *id == slept).unwrap();
    let r = e.call("page.eval", json!({ "tab": slept, "expression": "location.search" })).await?;
    ensure(r["value"] == format!("?cap-{n}"), format!("eval on the woken tab: {r}"))?;
    // 깨워서 다시 불렀다는 것을 그 명령의 응답이 알린다(에이전트가 잠들기 전 페이지 상태를 그대로 믿지 않게)
    ensure(r["woken"] == true && r["woken_note"].to_string().contains("was asleep"), format!("the reply did not say the tab was reloaded: {r}"))?;
    ensure(view(&slept).is_some_and(|t| !t.frozen), "the tab did not wake for the command")?;
    Ok(format!("7th open took {open_ms} ms; {live} live after; tab {n} slept and woke for eval"))
}

/// 상한은 에이전트가 일하는 동안에도 맞는다: 쉬는 시간(기본 5분) 안에 쓴 탭이어도, 붙들지 않았고 호출이 끝난 탭이면 재운다.
/// 결함이던 경우: 쉬는 시간 안에 쓴 탭은 고르지 않아, 에이전트 셋이 쉬지 않고 탭을 열면 모두 살아 있었다(실제 앱에서 45개, 16GB).
async fn the_cap_holds_while_agents_keep_working(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, None).await;
    let mut last = Vec::new();
    for ws in ["busy-a", "busy-b", "busy-c"] {
        let mut t = String::new();
        for i in 0..8 {
            t = e.call("tabs.open", json!({ "url": e.fx.url(&format!("page2.html?{ws}-{i}")), "workspace": ws })).await?["tab"].as_str().unwrap_or("").to_string();
            e.call("page.eval", json!({ "tab": t, "expression": "document.title" })).await?;
        }
        last.push(t);
    }
    let live = |ws: Option<&str>| e.ctl.list_tabs().into_iter().filter(|t| !t.frozen).filter_map(|t| e.agent.workspace_of_tab(&t.id)).filter(|w| ws.is_none_or(|x| x == w)).count();
    // 호출이 끝난 탭은 붙든 기한(기본 15초)이 지나면 고를 수 있다
    let within = || live(None) <= 12 && ["busy-a", "busy-b", "busy-c"].iter().all(|ws| live(Some(ws)) <= 6);
    let counts = || ["busy-a", "busy-b", "busy-c"].map(|ws| live(Some(ws)));
    ensure(wait_for(40_000, || async { within() }).await, format!("{:?} live workspace tabs of 24 while the idle time has not passed", counts()))?;
    // 작업공간마다 마지막에 쓴 탭은 살아 있다
    ensure(last.iter().all(|id| e.view(id).is_some_and(|t| !t.frozen)), "a workspace's working tab was put to sleep")?;
    Ok(format!("{} live of 24 with the default idle time", live(None)))
}

/// 잠든 탭을 깨운 명령은 결과를 그대로 돌려주고 깨웠다는 것을 따로 싣는다(`woken`): 정책이 막은 일(`notice`)이 아니라 스크립트가 멈추지 않는다.
/// 잠들기 전 스냅샷의 요소 번호로 누르면 `stale`이고, 그 오류가 탭을 다시 불렀다고 알린다.
async fn a_command_that_wakes_a_sleeping_tab_says_so_without_a_notice(fx: &Arc<Fixtures>) -> Res {
    // 쓰는 중인 탭은 동결이 거절한다: 바로 재우려고 사용 중 표시를 0초로 둔다. 사용자 프로필을 같이 쓰는 작업공간이어야 동결한다
    let e = Env::with(fx, |_| {}, Some(r#"{"busy_secs": 0, "share_user_profile": true}"#)).await;
    let a = e.open("w", "long.html").await?;
    let b = e.open("w", "long.html").await?;
    let old = ref_of(&e.snapshot(&a).await?, "Bottom button")?;
    let _front = e.open("w", "page2.html").await?; // 새 탭이 앞으로 와서 a, b는 뒤로 간다
    for t in [&a, &b] {
        ensure(wait_for(5000, || async { e.view(t).is_some_and(|v| !v.active) }).await, "a tab stayed active")?;
        let out = e.ctl.freeze_now(t).await;
        ensure(matches!(out, tabripple_core::FreezeOutcome::Frozen { .. }), format!("freeze: {out:?}"))?;
    }
    let (kind, msg) = e.fail("page.click", json!({ "tab": a, "ref": old })).await?;
    ensure(kind == "stale" && msg.contains("was asleep"), format!("click with a ref from before the sleep: {kind}: {msg}"))?;
    ensure(e.view(&a).is_some_and(|v| !v.frozen), "the click did not wake the tab")?;
    let snap = e.call("page.snapshot", json!({ "tab": b })).await?;
    ensure(snap["woken"] == true && snap.get("notice").is_none(), format!("snapshot of a sleeping tab: {snap}"))?;
    ensure(snap["text"].as_str().is_some_and(|t| t.contains("Bottom button")), format!("the woken snapshot lost its result: {snap}"))?;
    Ok("a stale ref after the sleep says the tab was reloaded; the woken snapshot keeps its result and carries woken, not notice".into())
}

/// 새 작업공간의 첫 탭도 모든 작업공간을 합친 상한(12개)에 든다: 다른 작업공간의 탭이 12개 살아 있으면 여는 순간 가장 오래 안 쓴 탭을 재우기 시작한다.
/// 결함이던 경우: 첫 탭은 상한을 보지 않고 열려, 1초마다 도는 작업이 돌 때까지 상한을 넘었다.
async fn the_first_tab_of_a_new_workspace_counts_against_the_total_cap(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with(fx, |_| {}, Some(r#"{"busy_secs": 1}"#)).await;
    let mut older = Vec::new();
    for ws in ["cap-a", "cap-b"] {
        for i in 0..6 {
            let t = e.call("tabs.open", json!({ "url": e.fx.url(&format!("page2.html?{ws}-{i}")), "workspace": ws })).await?;
            older.push(t["tab"].as_str().unwrap().to_string());
        }
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let sleeping = || older.iter().filter(|id| e.ctl.is_freezing(id) || e.ctl.list_tabs().iter().any(|t| t.id == **id && t.frozen)).count();
    ensure(sleeping() == 0, "a tab slept before the cap was reached")?;
    e.call("tabs.open", json!({ "url": e.fx.url("page2.html?cap-c"), "workspace": "cap-c" })).await?;
    ensure(sleeping() >= 1, "opening the first tab of a new workspace did not start putting a tab to sleep")?;
    let live = || e.ctl.list_tabs().into_iter().filter(|t| !t.frozen && e.agent.workspace_of_tab(&t.id).is_some()).count();
    ensure(wait_for(15_000, || async { live() <= 12 }).await, format!("{} live workspace tabs", live()))?;
    Ok(format!("{} live workspace tabs after the 13th open", live()))
}

/// 한 에이전트의 긴 세션 하나: 스킬이 시키는 대로 배치마다 새 페이지를 열어(`open`) 읽고, 링크를 누르고, `eval`을 부른다.
/// 오래 쓰는 탭 하나(`main`)는 `goto`로 다시 쓰며 스냅샷을 찍는다. 다섯 배치마다 새 탭 링크(팝업)도 누른다. 끝내기(`finish`)는 부르지 않는다.
async fn agent_batch(e: &Env, ws: &str, i: usize, main: &mut Option<String>) -> Result<(), String> {
    let t = e.call("tabs.open", json!({ "url": e.fx.url(&format!("session.html?{ws}-{i}")), "workspace": ws })).await?["tab"].as_str().unwrap_or("").to_string();
    e.call("page.read", json!({ "tab": t, "max_chars": 3000 })).await?;
    let snap = e.call("page.snapshot", json!({ "tab": t, "interactive": true, "max_chars": 4000 })).await?;
    let text = snap["text"].as_str().unwrap_or("");
    if i % 5 == 0 {
        let pop = ref_of(text, "Open details")?;
        e.call("page.click", json!({ "tab": t, "ref": pop })).await?;
    }
    let next = ref_of(text, "Next page")?;
    e.call("page.click", json!({ "tab": t, "ref": next })).await?;
    e.call("page.eval", json!({ "tab": t, "expression": "document.title" })).await?;
    let m = match main.clone() {
        Some(m) => {
            e.call("page.goto", json!({ "tab": m, "url": e.fx.url(&format!("session.html?{ws}-main-{i}")) })).await?;
            m
        }
        None => {
            let m = e.call("tabs.open", json!({ "url": e.fx.url(&format!("session.html?{ws}-main-{i}")), "workspace": ws })).await?["tab"].as_str().unwrap_or("").to_string();
            *main = Some(m.clone());
            m
        }
    };
    e.call("page.snapshot", json!({ "tab": m, "max_chars": 60000 })).await?;
    e.call("page.type", json!({ "tab": m, "selector": "#q", "text": format!("query {i}") })).await?;
    // 큰 결과를 한 번에 다 받는 `eval`(이어 읽을 것이 없다)
    e.call("page.eval", json!({ "tab": m, "expression": "window.cache.slice(0, 2000).join(',')", "max_chars": 65536 })).await?;
    Ok(())
}

/// 측정 한 줄: 작업공간마다 살아 있는 탭 / 전체 탭, 브라우저의 페이지 대상·붙은 대상, 에이전트 장부, (가끔) 렌더러 메모리.
async fn measure_row(e: &Env, chrome_pid: u32, wss: &[String], label: &str, footprint: bool) -> String {
    let tabs = e.ctl.list_tabs();
    let per_ws: Vec<String> = wss
        .iter()
        .map(|w| {
            let mine: Vec<_> = tabs.iter().filter(|t| e.agent.workspace_of_tab(&t.id).as_deref() == Some(w.as_str())).collect();
            format!("{}/{}", mine.iter().filter(|t| !t.frozen).count(), mine.len())
        })
        .collect();
    let live: usize = tabs.iter().filter(|t| !t.frozen && e.agent.workspace_of_tab(&t.id).is_some()).count();
    let active: usize = tabs.iter().filter(|t| !t.frozen && t.active && e.agent.workspace_of_tab(&t.id).is_some()).count();
    let targets = e.browser("Target.getTargets", json!({})).await.ok();
    let infos = targets.as_ref().and_then(|r| r["targetInfos"].as_array().cloned()).unwrap_or_default();
    let pages = infos.iter().filter(|t| t["type"] == "page").count();
    let attached = infos.iter().filter(|t| t["attached"] == true).count();
    let c = e.agent.debug_counts();
    let mem = if footprint {
        let r = support::renderer_mbs(chrome_pid);
        format!("{} MB / {} renderers", r.values().sum::<u64>(), r.len())
    } else {
        String::new()
    };
    format!("{label} | {} | {live} ({active} active) | {pages} | {attached} | {} | {} | {mem}", per_ws.join(" "), c["refs"], c["eval_cache_chars"])
}

/// 긴 에이전트 세션의 자원 증가를 잰다: 에이전트 `agents`명이 동시에 `batches`번씩 배치를 돌리고(끝내기 없음), 배치마다 한 줄을 남긴다.
/// 시간은 줄였다: 쉬는 시간(`busy_secs`) 2초, 쓰지 않은 탭 동결(`freeze_after_ms`)·바닥 유지(`recent_hold_ms`) 20초, 배치 사이 0.5초.
/// 끝에 작업공간을 닫고 다시 잰다(세션이 처음으로 돌아오는지).
async fn measure_sessions(fx: &Arc<Fixtures>, agents: usize, batches: usize) -> Res {
    RECORD_SENT.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Ok(p) = std::env::var("TR_MEASURE_TRACE") {
        tabripple_core::trace::set_file(std::path::Path::new(&p));
    }
    // 동결 화면의 렌더러 버리기(`discard`)는 헤드리스 크롬에서 일어나지 않는다(확장을 올려도 바꿔 끼운 대상이 나오지 않는다): 동결 화면마다 렌더러가 남는다
    let e = Env::with(fx, |s| {
        s.auto = true;
        s.freeze_after_ms = 20_000;
        s.recent_hold_ms = 20_000;
        s.deep_freeze_ms = 0;
    }, Some(r#"{"busy_secs": 2}"#)).await;
    e.ctl.set_footprint_source(Arc::new(FlatFootprint(e.ctl.clone())));
    let pid = e._chrome.pid;
    let wss: Vec<String> = (0..agents).map(|k| format!("agent{k}")).collect();
    let mut rows = vec![measure_row(&e, pid, &wss, "start", true).await];
    let mut mains: Vec<Option<String>> = vec![None; agents];
    let t0 = Instant::now();
    for i in 0..batches {
        let runs = wss.iter().zip(mains.iter_mut()).map(|(w, m)| agent_batch(&e, w, i, m));
        for r in futures_util::future::join_all(runs).await {
            r.map_err(|x| format!("batch {i}: {x}"))?;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        rows.push(measure_row(&e, pid, &wss, &format!("b{:02} {:>3}s", i + 1, t0.elapsed().as_secs()), (i + 1) % 10 == 0).await);
    }
    // 바쁜 시간이 다 지나고 주기 작업이 돌 때까지
    tokio::time::sleep(Duration::from_secs(6)).await;
    rows.push(measure_row(&e, pid, &wss, "settled", true).await);
    for w in &wss {
        let _ = e.call("workspace.close", json!({ "name": w })).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    rows.push(measure_row(&e, pid, &wss, "closed", true).await);
    println!("\nmeasure {agents} agent(s) x {batches} batches\nrow | live/all per workspace | live agent tabs | page targets | attached targets | refs | eval cache chars | renderers");
    for r in &rows {
        println!("{r}");
    }
    RECORD_SENT.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(format!("{} rows", rows.len()))
}

/// 같은 페이지를 200번 읽는 동안 그 페이지의 실행 문맥(격리된 세계 포함)이 쌓이는지 잰다. 읽기는 부를 때마다 격리된 세계를 만들어 달라고 한다
/// (`Page.createIsolatedWorld`: 읽기, 이동 감시, 프레임 가시성). 문맥 수는 따로 붙은 세션에서 `Runtime.enable`이 알려 주는 문맥을 센다
/// (앱의 연결과 다른 연결로 붙으므로 앱은 이 세션을 보지 않는다).
async fn measure_read_contexts(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx).await;
    let tab = e.open("w", "frames.html").await?;
    let probe = Cdp::start(connect_ws(&e._chrome.ws_url).await.map_err(|x| x.to_string())?);
    let count = || async {
        let mut rx = probe.subscribe();
        let a = probe.browser("Target.attachToTarget", json!({ "targetId": tab, "flatten": true })).await.map_err(|x| x.to_string())?;
        let sess = a["sessionId"].as_str().ok_or("no session")?.to_string();
        probe.page(&sess, "Runtime.enable", json!({})).await.map_err(|x| x.to_string())?;
        let mut names = std::collections::BTreeMap::<String, usize>::new();
        while let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            if ev.method == "Runtime.executionContextCreated" && ev.session.as_deref() == Some(sess.as_str()) {
                let name = ev.params.pointer("/context/name").and_then(Value::as_str).unwrap_or("").to_string();
                *names.entry(if name.is_empty() { "main".into() } else { name }).or_default() += 1;
            }
        }
        let _ = probe.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
        Ok::<_, String>(names)
    };
    let mut rows = vec![format!("reads 0: {:?}", count().await?)];
    for i in 1..=200 {
        e.call("page.read", json!({ "tab": tab })).await?;
        if i % 50 == 0 {
            rows.push(format!("reads {i}: {:?}", count().await?));
        }
    }
    println!("\nmeasure read contexts\n{}", rows.join("\n"));
    Ok(rows.last().cloned().unwrap_or_default())
}

async fn measure_agent_sessions_1(fx: &Arc<Fixtures>) -> Res {
    measure_sessions(fx, 1, 40).await
}

async fn measure_agent_sessions_3(fx: &Arc<Fixtures>) -> Res {
    measure_sessions(fx, 3, 40).await
}

#[tokio::main]
async fn main() {
    let filter = std::env::args().skip(1).find(|a| !a.starts_with("--")).unwrap_or_default();
    let fx = Arc::new(Fixtures::start(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")));
    type Case = (&'static str, for<'a> fn(&'a Arc<Fixtures>) -> std::pin::Pin<Box<dyn Future<Output = Res> + Send + 'a>>);
    macro_rules! case {
        ($f:ident) => {
            (stringify!($f), |fx| Box::pin($f(fx)))
        };
    }
    let cases: Vec<Case> = vec![
        case!(workspace_and_tabs),
        case!(snapshot_form),
        case!(type_click_submit),
        case!(activity_frames_and_take_over_on_a_real_page),
        case!(keys_and_enter),
        case!(links_back_goto_and_policy),
        case!(iframes),
        case!(stale_refs),
        case!(waits),
        case!(scroll_and_cover),
        case!(scroll_replies_where_a_smooth_scroll_ends),
        case!(goto_returns_at_its_timeout_on_a_slow_server),
        case!(read_frozen_without_waking),
        case!(busy_tabs_are_not_frozen),
        case!(user_tabs_are_read_only),
        case!(opened_tabs_hide_tabs_the_listing_hides),
        case!(eval_is_gated),
        case!(screenshots),
        case!(action_log),
        case!(socket_rpc_cli_and_mcp),
        #[cfg(feature = "script")]
        case!(compact_script_batches_a_real_form_and_cannot_read_another_workspace),
        #[cfg(feature = "script")]
        case!(compact_mcp_cancellation_keeps_earlier_tabs_until_eof),
        case!(requests_on_one_connection_are_answered_while_wait_control_waits),
        case!(light_helper_cannot_use_the_control_socket),
        case!(too_long_socket_path_is_refused),
        case!(malformed_requests),
        case!(page_links_follow_the_url_policy),
        case!(click_guard_checks_the_node_actually_hit),
        case!(implicit_submission_checks_the_default_button),
        case!(enter_in_iframes_is_guarded),
        case!(policy_errors_log_only_the_link_class),
        case!(blob_self_navigation_is_sent_back_and_reported),
        case!(popups_belong_to_the_workspace),
        case!(workspace_tabs_stay_out_of_the_session),
        case!(concurrent_opens_get_their_own_tabs),
        case!(a_workspace_window_that_could_not_be_hidden_is_closed),
        case!(ending_a_workspace_keeps_the_tabs_the_user_took_into_their_windows),
        case!(an_old_preview_stopping_late_does_not_stop_a_newer_one),
        case!(the_preview_moves_on_from_a_closed_tab_and_says_when_nothing_is_left),
        case!(the_preview_is_paced_settles_with_a_last_frame_and_pauses),
        case!(a_newer_preview_takes_over_a_live_one_and_the_older_one_goes_quiet),
        case!(a_preview_started_paused_takes_nothing_until_resumed),
        case!(secrets_in_errors_stay_out_of_the_log),
        case!(web_read_reads_without_a_tab),
        case!(web_read_follows_the_open_url_policy),
        case!(web_read_sends_only_this_sites_cookies),
        case!(web_read_says_when_it_cannot_and_falls_back_only_on_request),
        case!(web_read_fallback_waits_for_the_real_document),
        case!(web_read_timeout_covers_the_whole_call),
        case!(web_read_fallback_reports_a_dialog_that_blocks_loading),
        case!(web_read_fallback_follows_workspace_control),
        case!(the_first_open_of_a_workspace_is_cancelled_by_a_take_over),
        case!(agent_tabs_stay_out_of_recently_closed_tabs),
        case!(web_read_limits_stop_runaway_pages),
        case!(web_read_bounds_hostile_metadata_and_oversized_answers),
        case!(web_read_leaves_other_partitions_cookies_out),
        case!(web_read_cli_and_mcp),
        case!(user_tab_visibility_defaults_and_opt_ins),
        case!(secret_fields_are_never_shown),
        case!(workspaces_are_isolated_from_the_users_logins),
        case!(new_clients_need_the_users_approval),
        case!(approved_programs_pass_their_approval_to_children),
        case!(a_missed_approval_prompt_is_asked_again_but_an_explicit_denial_stays),
        case!(clients_are_revoked_through_the_running_app),
        case!(clients_rpcs_for_unpaired_callers_leave_notices_alone),
        case!(clients_refuse_a_squatted_socket),
        case!(egress_lock_asks_before_data_leaves),
        case!(egress_lock_engages_when_a_workspace_shares_the_users_profile),
        case!(cookies_removed_from_the_profile_leave_the_workspace),
        case!(workspace_made_cookies_survive_a_change_of_another_grants_cookies),
        case!(activity_is_summarised_per_workspace),
        case!(settings_page_changes_only_through_its_own_forms),
        case!(the_current_tab_belongs_to_each_session_and_workspace),
        case!(javascript_dialogs_are_listed_blocking_and_answered_only_by_the_agent),
        case!(answering_one_dialog_does_not_erase_the_next_one),
        case!(answering_a_dialog_on_a_user_tab_needs_control),
        case!(upload_attaches_files_to_inputs_and_choosers),
        case!(upload_asks_for_every_frame_that_receives_the_files),
        case!(a_cancelled_chooser_upload_turns_interception_off),
        case!(the_busy_lease_is_long_renewed_in_flight_and_holdable),
        case!(a_changed_busy_time_applies_to_tabs_already_used),
        case!(a_stale_busy_time_read_before_a_save_does_not_undo_it),
        case!(a_hold_is_not_cut_short_by_a_later_shorter_minimum),
        case!(read_continues_with_true_totals_and_links_paginate),
        case!(screenshots_report_cropping_and_continue_by_bands),
        case!(a_fallback_screenshot_says_what_it_really_shows),
        case!(screenshots_hold_the_whole_area_at_a_browser_zoom),
        case!(eval_results_are_paged_not_cut_silently),
        case!(refused_new_tab_links_reach_the_agent_as_a_notice),
        case!(a_link_from_an_ended_workspace_does_not_bring_it_back),
        case!(tabs_open_in_the_background_unless_asked),
        #[cfg(target_os = "macos")]
        case!(restart_after_incomplete_workspace_wipe),
        case!(late_key_does_not_reopen_workspaces_after_an_incomplete_wipe),
        case!(late_key_merges_old_workspaces_before_saving),
        case!(a_key_received_while_quitting_keeps_the_old_workspaces_in_the_final_save),
        case!(workspace_restore_never_drops_what_it_did_not_open),
        case!(clicks_on_a_scrolled_page_test_the_node_under_the_pointer),
        case!(type_reports_the_field_as_it_is_and_refuses_rejected_text),
        case!(press_on_an_element_that_cannot_take_focus_is_refused),
        case!(back_and_wait_see_same_document_navigations),
        case!(wait_for_a_visible_selector_looks_past_hidden_duplicates),
        case!(click_reports_the_tabs_it_opened),
        case!(read_includes_frames_and_says_what_a_pdf_is),
        case!(web_read_links_page_like_read),
        case!(read_applies_the_site_rules_to_each_frame),
        case!(read_takes_text_only_from_visible_frames),
        case!(read_bounds_the_time_and_count_of_frame_reads),
        case!(read_reports_frame_text_cut_at_the_limit),
        case!(snapshot_applies_the_frame_rules_of_read),
        case!(frame_content_is_bound_to_the_approved_document),
        case!(read_offsets_stay_stable_when_a_frame_appears_before_another),
        case!(read_skips_frames_when_the_page_text_fills_the_window),
        case!(scoped_snapshot_reaches_a_frame_past_the_limit),
        case!(workspace_tab_cap_sleeps_the_oldest_and_it_wakes_on_use),
        case!(the_cap_holds_while_agents_keep_working),
        case!(a_command_that_wakes_a_sleeping_tab_says_so_without_a_notice),
        case!(the_first_tab_of_a_new_workspace_counts_against_the_total_cap),
        case!(an_interrupted_type_leaves_no_probe_on_the_field),
    ];
    // 측정은 이름을 그대로 줄 때만 돈다(오래 걸리고 통과·실패를 가리지 않는다)
    let explicit: Vec<Case> = vec![case!(measure_agent_sessions_1), case!(measure_agent_sessions_3), case!(measure_read_contexts)];
    let measuring = explicit.iter().any(|(name, _)| *name == filter);
    let cases: Vec<Case> = if measuring { explicit.into_iter().filter(|(name, _)| *name == filter).collect() } else { cases };
    let mut failed = 0;
    println!("| test | result | detail |\n|---|---|---|");
    for (name, f) in cases {
        if !filter.is_empty() && !name.contains(&filter) {
            continue;
        }
        let t0 = Instant::now();
        let limit = Duration::from_secs(if measuring { 1800 } else { 120 });
        let r = match tokio::time::timeout(limit, f(&fx)).await {
            Ok(r) => r,
            Err(_) => Err("timeout (120 s)".into()),
        };
        let secs = t0.elapsed().as_secs();
        match r {
            Ok(d) => println!("| {name} | PASS ({secs}s) | {} |", d.replace('\n', " ")),
            Err(d) => {
                failed += 1;
                println!("| {name} | FAIL ({secs}s) | {} |", d.replace('\n', " / "));
            }
        }
    }
    std::process::exit(if failed == 0 { 0 } else { 1 });
}
