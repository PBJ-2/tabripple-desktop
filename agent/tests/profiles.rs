//! 작업공간이 쓰는 사용자의 크롬 프로필(`tabripple_agent::profiles`) 시험: 헤드리스 Chrome for Testing + 코어 컨트롤러 + 에이전트. 창을 띄우지 않는다.
//! 실행: `cargo test --test profiles`.
//!
//! - `user_profile_workspaces_keep_their_own_logins`: 에이전트 쪽 흐름(이름으로 고르기, 묶기, 첫 창의 문맥 확인, 같은 프로필끼리 공유, 다른 프로필·사용자 프로필과 분리,
//!   web_read의 쿠키, 닫아도 남기, 동결·저장에서 빠지기, 없는 이름 거절, 기본 프로필은 평소의 작업공간). 프로필 목록은 데이터 폴더의 `Local State`다.
//!   헤드리스 크롬에는 디스크 프로필에 창을 만들 CDP 길이 없으므로(앱은 CEF 요청 문맥으로 만든다) 앱 대신 프로필마다 문맥 하나를 디스크 프로필처럼 쓰는
//!   가짜 창 주인(`ProfileHost`)을 쓴다.
//! - `a_chrome_profile_keeps_its_logins_across_a_restart_and_is_listed`: 디스크 쪽 사실(데이터 폴더 바로 아래의 `Profile 1`이 크로미움 프로필로 쿠키를
//!   다시 켠 뒤에도 남기고, 옆의 Default 프로필과 섞이지 않으며, 크로미움이 쓴 `Local State`에서 그 프로필을 읽는다). 진짜 크로미움을 껐다 켠다.
#[path = "../../core/tests/support.rs"]
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{Chrome, temp_dir};
use tabripple_agent::Agent;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::transport::connect_ws;
use tabripple_core::{Controller, Settings};

async fn wait_for(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    f()
}

/// 앱 대신 창을 만든다. 프로필마다 CDP 문맥 하나(같은 이름이면 같은 문맥)를 디스크 프로필처럼 쓴다. 숨김 예약은 늘 창이 가져간 것으로 답한다.
/// `users`를 정하면 그 문맥을 사용자 프로필(디스크의 `Default`)처럼 다룬다: 그 문맥의 탭만 사용자 프로필의 탭으로 알린다(`tabs_in_users_profile`).
/// 정하지 않으면 앱이 없는 환경처럼 알리지 않는다(브라우저의 기본 문맥이 사용자 계정이다).
/// `misplace`를 정하면 프로필 창을 그 문맥에 잘못 만든다(앱이 엉뚱한 프로필에 창을 만든 경우).
/// `confirm`을 정하면 앱처럼 탭이 프로필 폴더에 있는지 확인해 준다(`tabs_in_profile`): 그 문맥의 탭만 그 프로필의 탭이다. 정하지 않으면 가리지 못한다고 답한다.
struct ProfileHost {
    ctl: Controller,
    contexts: Arc<Mutex<HashMap<String, String>>>,
    next: AtomicU64,
    users: Arc<Mutex<Option<String>>>,
    misplace: Arc<Mutex<Option<String>>>,
    confirm: Arc<Mutex<Option<String>>>,
}

impl tabripple_agent::TabHost for ProfileHost {
    fn new_tab_beside(&self, opener: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
        let (cdp, opener) = (self.ctl.cdp().clone(), opener.to_string());
        tokio::spawn(async move {
            // 크롬의 "새 탭" 명령처럼 연 탭과 같은 프로필에 연다
            let ctx = cdp.browser("Target.getTargetInfo", json!({ "targetId": opener })).await.ok().and_then(|r| r.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from));
            let mut params = json!({ "url": "about:blank" });
            if let Some(c) = ctx {
                params["browserContextId"] = json!(c);
            }
            match cdp.browser("Target.createTarget", params).await {
                Ok(r) => done(Ok(r["targetId"].as_str().unwrap_or("").to_string())),
                Err(x) => done(Err(x.to_string())),
            }
        });
    }

    fn reserve_hidden_window(&self, _workspace: &str, _instance: &str) -> Option<tabripple_agent::HiddenReservation> {
        let token = self.next.fetch_add(1, Ordering::SeqCst);
        Some(tabripple_agent::HiddenReservation { token, url: tabripple_agent::hidden_window_url(token) })
    }

    fn finish_hidden_window(&self, _token: u64) -> bool {
        true
    }

    fn tabs_in_users_profile(&self, targets: Vec<String>, done: Box<dyn FnOnce(Option<Vec<String>>) + Send>) {
        let Some(users) = self.users.lock().unwrap().clone() else { return done(None) };
        let cdp = self.ctl.cdp().clone();
        tokio::spawn(async move {
            let mut found = Vec::new();
            for t in targets {
                let ctx = cdp.browser("Target.getTargetInfo", json!({ "targetId": t })).await.ok().and_then(|r| r.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from));
                if ctx.as_deref() == Some(users.as_str()) {
                    found.push(t);
                }
            }
            done(Some(found));
        });
    }

    fn tabs_in_profile(&self, targets: Vec<String>, _profile: &str, done: Box<dyn FnOnce(Option<Vec<String>>) + Send>) {
        let Some(want) = self.confirm.lock().unwrap().clone() else { return done(None) };
        let cdp = self.ctl.cdp().clone();
        tokio::spawn(async move {
            let mut found = Vec::new();
            for t in targets {
                let ctx = cdp.browser("Target.getTargetInfo", json!({ "targetId": t })).await.ok().and_then(|r| r.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from));
                if ctx.as_deref() == Some(want.as_str()) {
                    found.push(t);
                }
            }
            done(Some(found));
        });
    }

    fn open_profile_window(&self, profile: &str, url: &str, _bounds: (i64, i64, i64, i64), done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        let (cdp, contexts, profile, url) = (self.ctl.cdp().clone(), self.contexts.clone(), profile.to_string(), url.to_string());
        let misplace = self.misplace.lock().unwrap().clone();
        tokio::spawn(async move {
            let known = misplace.or_else(|| contexts.lock().unwrap().get(&profile).cloned());
            let ctx = match known {
                Some(c) => c,
                None => match cdp.browser("Target.createBrowserContext", json!({})).await {
                    Ok(r) => {
                        let c = r["browserContextId"].as_str().unwrap_or("").to_string();
                        contexts.lock().unwrap().insert(profile.clone(), c.clone());
                        c
                    }
                    Err(x) => return done(Err(x.to_string())),
                },
            };
            match cdp.browser("Target.createTarget", json!({ "url": url, "newWindow": true, "background": true, "browserContextId": ctx })).await {
                Ok(_) => done(Ok(())),
                Err(x) => done(Err(x.to_string())),
            }
        });
    }
}

/// 받은 요청의 Cookie 헤더를 본문에 되돌려 주는 작은 서버.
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
                let mut cookie = String::new();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                    if h.to_ascii_lowercase().starts_with("cookie:") {
                        cookie = h[7..].trim().to_string();
                    }
                }
                let body = format!("<!doctype html><title>echo</title><h1>Echo page</h1><p>cookie=[{cookie}]</p><p>and enough words to be readable text for the reader.</p>");
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body.as_bytes());
            });
        }
    });
    port
}

fn target_dir() -> PathBuf {
    std::env::current_exe().unwrap().ancestors().nth(3).map(PathBuf::from).unwrap()
}

/// 가벼운 읽기 헬퍼를 이 체크아웃의 소스로 빌드하고(바뀐 게 없으면 cargo가 바로 끝낸다) 에이전트에 알린다(`tests/integration.rs`와 같다).
fn ensure_helper() {
    static READY: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    READY.get_or_init(|| {
        let light = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../light");
        let target = target_dir();
        let st = std::process::Command::new("cargo")
            .args(["build", "-p", "tabripple-light", "--manifest-path"])
            .arg(light.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .status()
            .expect("cargo");
        let bin = target.join("debug/tabripple-light");
        assert!(st.success() && bin.is_file(), "could not build the light helper");
        // SAFETY: 시험 시작 때 한 번만, 다른 스레드가 환경을 읽기 전에 바꾼다
        unsafe { std::env::set_var(tabripple_agent::light::HELPER_ENV, bin.canonicalize().unwrap()) };
    });
}

struct Env {
    _chrome: Chrome,
    ctl: Controller,
    agent: Arc<Agent>,
    data: PathBuf,
    /// 창 주인이 사용자 프로필로 다루는 문맥(`ProfileHost::users`).
    users: Arc<Mutex<Option<String>>>,
    /// 창 주인이 프로필 창을 잘못 만들 문맥(`ProfileHost::misplace`).
    misplace: Arc<Mutex<Option<String>>>,
    /// 창 주인이 프로필의 탭으로 확인해 주는 문맥(`ProfileHost::confirm`).
    confirm: Arc<Mutex<Option<String>>>,
}

/// 작업공간 저장 파일을 미리 써 두는 시험의 금고 키.
const WS_KEY: [u8; tabripple_core::vault::KEY_LEN] = [0x5a; tabripple_core::vault::KEY_LEN];

/// 시험의 사용자 프로필 목록(데이터 폴더의 `Local State`): 기본 프로필과 사용자가 만든 프로필들.
const LOCAL_STATE: &str = r#"{"profile": {"info_cache": {
    "Default": { "name": "사용자 1" },
    "Profile 1": { "name": "회사" },
    "Profile 2": { "name": "other" },
    "Profile 3": { "name": "racer" }
}}}"#;

impl Env {
    async fn new() -> Env {
        Env::with_data(temp_dir("agent-profiles")).await
    }

    /// 데이터 폴더 `data`(작업공간 파일을 미리 써 둘 수 있다)와 시험 키 금고로 시작한다. 그 폴더의 `Local State`에 사용자의 프로필 목록을 둔다.
    async fn with_data(data: PathBuf) -> Env {
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(tabripple_agent::profiles::LOCAL_STATE), LOCAL_STATE).unwrap();
        let chrome = Chrome::launch(&[]);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        let s = Settings { data_dir: data.clone(), auto: false, grace_ms: 0, tick_ms: 200, vault: tabripple_core::vault::Vault::with_key(&WS_KEY), ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("controller");
        let dir = data.join("tabripple");
        std::fs::create_dir_all(&dir).unwrap();
        let agent = Agent::new(ctl.clone(), &dir);
        let (users, misplace, confirm): (Arc<Mutex<Option<String>>>, Arc<Mutex<Option<String>>>, Arc<Mutex<Option<String>>>) = Default::default();
        agent.set_tab_host(Arc::new(ProfileHost {
            ctl: ctl.clone(),
            contexts: Default::default(),
            next: AtomicU64::new(1),
            users: users.clone(),
            misplace: misplace.clone(),
            confirm: confirm.clone(),
        }));
        assert!(wait_for(10_000, || ctl.list_tabs().iter().any(|t| t.attached)).await, "the start tab did not attach");
        Env { _chrome: chrome, ctl, agent, data, users, misplace, confirm }
    }

    async fn call(&self, method: &str, params: Value) -> Value {
        match self.agent.call(method, params.clone()).await {
            Ok(v) => v,
            Err(e) => panic!("{method} {params}: {} {}", e.kind.as_str(), e.message),
        }
    }

    async fn fail(&self, method: &str, params: Value) -> (String, String) {
        match self.agent.call(method, params.clone()).await {
            Ok(v) => panic!("{method} {params} unexpectedly succeeded: {v}"),
            Err(e) => (e.kind.as_str().to_string(), e.message),
        }
    }

    async fn browser(&self, method: &str, params: Value) -> Value {
        self.ctl.cdp().browser(method, params).await.expect(method)
    }

    async fn context_of(&self, tab: &str) -> String {
        self.browser("Target.getTargetInfo", json!({ "targetId": tab })).await.pointer("/targetInfo/browserContextId").and_then(Value::as_str).unwrap_or("").to_string()
    }

    /// 작업공간 `ws`에서 주소를 열고 페이지 글을 읽는다.
    async fn open_read(&self, ws: &str, url: &str) -> (String, String) {
        let tab = self.call("tabs.open", json!({ "url": url, "workspace": ws })).await["tab"].as_str().unwrap().to_string();
        let text = self.call("page.read", json!({ "tab": tab })).await["text"].as_str().unwrap_or("").to_string();
        (tab, text)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.ctl.stop();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_profile_workspaces_keep_their_own_logins() {
    ensure_helper();
    let e = Env::new().await;
    let port = echo_server();
    let echo = format!("http://127.0.0.1:{port}/echo");
    // 사용자 프로필의 로그인
    e.browser("Storage.setCookies", json!({ "cookies": [{ "name": "sid", "value": "user-session", "domain": "127.0.0.1", "path": "/", "httpOnly": true }] })).await;
    let default_ctx = e.browser("Target.getBrowserContexts", json!({})).await["defaultBrowserContextId"].as_str().unwrap().to_string();

    // 사용자의 프로필 목록
    let profiles = e.call("profile.list", json!({})).await;
    let names: Vec<&str> = profiles["profiles"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(names, vec!["사용자 1", "회사", "other", "racer"], "{profiles}");
    // 없는 이름은 있는 이름들과 함께 거절하고 아무것도 만들지 않는다
    let (kind, msg) = e.fail("workspace.create", json!({ "name": "nope", "profile": "acme" })).await;
    assert!(kind == "invalid" && msg.contains("회사 (Profile 1)"), "{kind} {msg}");
    // 기본 프로필을 고르면 평소의(프로필 없는) 작업공간이다
    let plain = e.call("workspace.create", json!({ "name": "plain", "profile": "사용자 1" })).await;
    assert!(plain["profile"].is_null() && plain["profile_dir"].is_null(), "{plain}");
    assert_eq!(e.context_of(plain["tab"].as_str().unwrap()).await, default_ctx);
    e.call("workspace.close", json!({ "name": "plain" })).await;

    // 작업공간 acme를 프로필 "회사"(Profile 1)로 만든다: 사용자의 기본 프로필이 아닌 그 프로필의 문맥이고, 사용자의 로그인은 보이지 않는다
    let made = e.call("workspace.create", json!({ "name": "acme", "profile": "회사" })).await;
    assert!(made["profile"] == "회사" && made["profile_dir"] == "Profile 1", "{made}");
    let first = made["tab"].as_str().unwrap().to_string();
    let acme_ctx = e.context_of(&first).await;
    assert!(!acme_ctx.is_empty() && acme_ctx != default_ctx, "the profile workspace runs in the user's default profile");
    assert_eq!(e.ctl.tab_privacy(&first), tabripple_core::doc::TabPrivacy::Private, "core treated a tab of another profile as a regular tab of the default profile");
    let (tab, text) = e.open_read("acme", &echo).await;
    assert!(text.contains("cookie=[]"), "the profile saw the user's login: {text}");
    // 그 프로필에서 로그인하면(쿠키) 그 프로필에만 남는다
    let s = e.ctl.session_of(&tab).unwrap();
    e.ctl.cdp().page(&s, "Runtime.evaluate", json!({ "expression": "document.cookie='nid=acme-login; path=/; max-age=3600'" })).await.unwrap();
    e.call("page.goto", json!({ "tab": tab, "url": echo })).await;
    let text = e.call("page.read", json!({ "tab": tab })).await["text"].as_str().unwrap_or("").to_string();
    assert!(text.contains("nid=acme-login") && !text.contains("user-session"), "{text}");
    let user = e.browser("Storage.getCookies", json!({})).await.to_string();
    assert!(!user.contains("acme-login"), "a profile cookie reached the user's profile");

    // 같은 프로필을 쓰는 다른 작업공간은 같은 로그인을 본다. 다른 프로필은 보지 않는다
    let (t2, text) = e.open_read_with_profile("acme-2", "Profile 1", &echo).await;
    assert!(text.contains("nid=acme-login"), "a second workspace with the same profile did not share its login: {text}");
    assert_eq!(e.context_of(&t2).await, acme_ctx);
    let (t3, text) = e.open_read_with_profile("other", "other", &echo).await;
    assert!(text.contains("cookie=[]"), "another profile saw acme's login: {text}");
    assert_ne!(e.context_of(&t3).await, acme_ctx);

    // 묶인 프로필은 바꿀 수 없다. 프로필을 주지 않은 호출은 묶인 프로필을 쓴다
    let (kind, msg) = e.fail("workspace.create", json!({ "name": "acme", "profile": "other" })).await;
    assert!(kind == "invalid" && msg.contains("uses profile"), "{kind} {msg}");
    let again = e.call("tabs.open", json!({ "url": echo, "workspace": "acme" })).await;
    assert!(again["profile"] == "회사" && again["profile_dir"] == "Profile 1", "{again}");
    assert_eq!(e.context_of(again["tab"].as_str().unwrap()).await, acme_ctx);
    let list = e.call("workspace.list", json!({})).await;
    let row = list["workspaces"].as_array().unwrap().iter().find(|w| w["name"] == "acme").cloned().unwrap();
    assert!(row["profile"] == "회사" && row["profile_dir"] == "Profile 1" && row["isolated"] == true, "{row}");

    // isolate_workspaces와 login_sites는 프로필에 사용자의 쿠키를 복사하지 않는다
    std::fs::write(e.agent.log_path().parent().unwrap().join("agent.json"), r#"{"isolate_workspaces": true, "login_sites": ["127.0.0.1"]}"#).unwrap();
    e.call("page.goto", json!({ "tab": t3, "url": echo })).await;
    let text = e.call("page.read", json!({ "tab": t3 })).await["text"].as_str().unwrap_or("").to_string();
    assert!(text.contains("cookie=[]"), "login_sites copied the user's cookie into a named profile: {text}");
    std::fs::write(e.agent.log_path().parent().unwrap().join("agent.json"), "{}").unwrap();

    // web_read: 프로필 작업공간을 주면 그 프로필의 쿠키를, 주지 않으면 사용자의 쿠키를 싣는다(섞지 않는다)
    let r = e.call("web.read", json!({ "url": echo, "workspace": "acme" })).await;
    let text = r["text"].as_str().unwrap_or("");
    assert!(text.contains("nid=acme-login") && !text.contains("user-session"), "web_read in the profile: {r}");
    let r = e.call("web.read", json!({ "url": echo })).await;
    let text = r["text"].as_str().unwrap_or("");
    assert!(text.contains("user-session") && !text.contains("acme-login"), "web_read without workspace: {r}");
    // 기본 작업공간이 프로필에 묶여 있어도 작업공간을 주지 않은 web_read는 사용자의 쿠키를 싣는다
    let d = e.call("workspace.create", json!({ "name": "default", "profile": "회사" })).await;
    assert_eq!(d["profile_dir"], "Profile 1", "{d}");
    let r = e.call("web.read", json!({ "url": echo })).await;
    let text = r["text"].as_str().unwrap_or("");
    assert!(text.contains("user-session") && !text.contains("acme-login"), "web_read without workspace while default uses a profile: {r}");
    e.call("workspace.close", json!({ "name": "default" })).await;

    // 프로필 탭은 동결(디스크 복사본)하지 않고 사용자 세션에도 들지 않는다. 작업공간 저장에는 프로필 이름과 함께 든다
    let frozen = format!("{:?}", e.ctl.freeze_now(&tab).await);
    assert!(frozen.contains("Private") && e.ctl.copy_bytes() == 0, "a profile tab was frozen to disk: {frozen}");
    let snap = e.agent.workspace_snapshot();
    let saved = snap.workspaces.iter().find(|w| w.name == "acme").expect("acme saved");
    assert_eq!(saved.profile.as_deref(), Some("Profile 1"), "saved by folder name, which survives a rename");

    // 닫아도 프로필(로그인)은 남는다: 사용자의 프로필이다
    let closed = e.call("workspace.close", json!({ "name": "acme" })).await;
    assert!(closed["profile_dir"] == "Profile 1" && closed["context_disposed"] == false, "{closed}");
    let (_t4, text) = e.open_read_with_profile("acme", "회사", &echo).await;
    assert!(text.contains("nid=acme-login"), "the login was gone after the workspace was closed and opened again: {text}");
    let profiles = e.call("profile.list", json!({})).await;
    let row = profiles["profiles"].as_array().unwrap().iter().find(|p| p["dir"] == "Profile 1").cloned().unwrap();
    assert_eq!(row["workspaces"], json!(["acme", "acme-2"]), "{profiles}");
    // 사용자 쿠키는 그대로다
    assert!(e.browser("Storage.getCookies", json!({})).await.to_string().contains("user-session"));
}

impl Env {
    async fn open_read_with_profile(&self, ws: &str, profile: &str, url: &str) -> (String, String) {
        let tab = self.call("tabs.open", json!({ "url": url, "workspace": ws, "profile": profile })).await["tab"].as_str().unwrap().to_string();
        let text = self.call("page.read", json!({ "tab": tab })).await["text"].as_str().unwrap_or("").to_string();
        (tab, text)
    }
}

/// 지난 실행이 저장한 프로필 작업공간은 같은 프로필로 되살아난다(사용자의 기본 프로필로 열리지 않는다). 사용자가 그 사이 지운 프로필의 작업공간은
/// 되살리지 않고(프로필을 다시 만들지 않는다) 저장 파일에 남긴다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saved_profile_workspace_comes_back_in_its_profile() {
    use tabripple_agent::wspersist::{SavedWorkspace, SavedWorkspaces};
    let port = echo_server();
    let data = temp_dir("agent-profiles-restore");
    let dir = data.join("tabripple");
    std::fs::create_dir_all(&dir).unwrap();
    let tab = |path: &str| tabripple_core::session::SavedTab { url: format!("http://127.0.0.1:{port}/{path}"), title: path.into(), ..Default::default() };
    let saved = SavedWorkspaces {
        workspaces: vec![
            SavedWorkspace { name: "acme".into(), isolated: true, profile: Some("Profile 1".into()), tabs: vec![tab("a"), tab("b")] },
            SavedWorkspace { name: "gone".into(), isolated: true, profile: Some("Profile 9".into()), tabs: vec![tab("c")] },
        ],
    };
    let file = dir.join(tabripple_agent::wspersist::FILE);
    assert!(tabripple_core::vault::Vault::with_key(&WS_KEY).write(&file, "workspaces", serde_json::to_string(&saved).unwrap().as_bytes()).unwrap());
    let e = Env::with_data(data.clone()).await;
    let opened = e.agent.restore_workspaces().await;
    assert_eq!(opened, 2, "both tabs of acme were restored, and nothing of the workspace whose profile is gone");
    assert_eq!(e.agent.profile_of("acme").as_deref(), Some("Profile 1"));
    assert_eq!(e.agent.profile_of("gone"), None);
    assert!(e.agent.carried_workspaces().iter().any(|w| w.name == "gone" && w.profile.as_deref() == Some("Profile 9")), "the workspace left the file");
    assert!(!data.join("Profile 9").exists(), "the missing profile was recreated");
    let default_ctx = e.browser("Target.getBrowserContexts", json!({})).await["defaultBrowserContextId"].as_str().unwrap().to_string();
    let list = e.call("workspace.list", json!({})).await;
    let row = list["workspaces"].as_array().unwrap().iter().find(|w| w["name"] == "acme").cloned().expect("acme restored");
    let tabs: Vec<String> = row["tabs"].as_array().unwrap().iter().filter_map(|t| t.as_str().map(String::from)).collect();
    assert_eq!(tabs.len(), 2);
    let ctxs: std::collections::HashSet<String> = futures_ctx(&e, &tabs).await;
    assert!(ctxs.len() == 1 && !ctxs.contains(&default_ctx), "restored tabs left the profile: {ctxs:?}");
}

/// 같은 작업공간을 프로필 없이 여는 호출과 프로필을 주고 여는 호출이 동시에 와도, 알린 프로필과 탭이 든 문맥이 어긋나지 않는다:
/// 묶기와 첫 탭 만들기가 한 잠금 안에서 일어나므로 둘 중 먼저 잠금을 잡은 쪽이 작업공간의 프로필을 정하고, 다른 쪽은 그것을 따르거나 거절된다.
/// 작업공간을 닫는 호출 뒤에서 기다리던 프로필 열기는 닫힌 뒤 새로 묶어 그 프로필에 연다(풀린 묶임으로 사용자 프로필에 열지 않는다).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_opens_never_report_a_profile_the_tab_is_not_in() {
    let e = Env::new().await;
    let port = echo_server();
    let echo = format!("http://127.0.0.1:{port}/echo");
    let default_ctx = e.browser("Target.getBrowserContexts", json!({})).await["defaultBrowserContextId"].as_str().unwrap().to_string();
    for round in 0..4 {
        let ws = format!("race-{round}");
        let plain = e.agent.call("tabs.open", json!({ "url": echo, "workspace": ws }));
        let named = e.agent.call("tabs.open", json!({ "url": echo, "workspace": ws, "profile": "racer" }));
        let (a, b) = if round % 2 == 0 { tokio::join!(plain, named) } else { let (b, a) = tokio::join!(named, plain); (a, b) };
        let bound = e.agent.profile_of(&ws);
        for r in [&a, &b].into_iter().filter_map(|r| r.as_ref().ok()) {
            let ctx = e.context_of(r["tab"].as_str().unwrap()).await;
            assert_eq!(r["profile_dir"].as_str(), bound.as_deref(), "round {round}: reported {r} but the workspace is bound to {bound:?}");
            if bound.is_some() {
                assert_ne!(ctx, default_ctx, "round {round}: a tab reported in profile racer is in the user's profile");
            } else {
                assert_eq!(ctx, default_ctx, "round {round}: a tab reported without a profile is in a profile");
            }
        }
        assert!(a.is_ok() || b.is_ok(), "round {round}: both opens failed: {a:?} {b:?}");
        // 프로필 없이 열린 작업공간에 프로필을 달라는 쪽만 거절될 수 있다
        if let Err(err) = &b {
            assert!(err.message.contains("already open without a profile"), "round {round}: {}", err.message);
        }
        e.agent.call("workspace.close", json!({ "name": ws })).await.unwrap();
    }
    // 닫기 뒤에서 기다린 프로필 열기: 닫기가 묶임을 푼 뒤 새로 묶어 그 프로필에 연다
    let first = e.call("tabs.open", json!({ "url": echo, "workspace": "reopen", "profile": "racer" })).await;
    let racer_ctx = e.context_of(first["tab"].as_str().unwrap()).await;
    let closing = e.agent.call("workspace.close", json!({ "name": "reopen" }));
    let opening = e.agent.call("tabs.open", json!({ "url": echo, "workspace": "reopen", "profile": "racer" }));
    let (closed, opened) = tokio::join!(closing, opening);
    closed.unwrap();
    let opened = opened.unwrap();
    assert_eq!(opened["profile"], "racer", "{opened}");
    assert_eq!(e.context_of(opened["tab"].as_str().unwrap()).await, racer_ctx, "the reopened tab left profile racer");
}

/// 크롬의 "마지막으로 쓴 프로필"(CDP의 기본 문맥)이 사용자 프로필이 아닐 때(작업공간 프로필 창이 앞에 와서 바뀌었고 앱이 아직 되돌리지 않았다):
/// `workspace` 없는 web_read는 앱이 사용자 프로필이라고 확인한 문맥의 쿠키를 싣고, 마지막으로 쓴 프로필의 쿠키는 싣지 않는다.
/// `fallback` 탭이 마지막으로 쓴 프로필에 만들어졌으면 그 주소로 보내지 않는다.
/// 헤드리스 크롬은 기본 문맥을 바꿀 수 없으므로 반대로 꾸민다: CDP가 만든 문맥 하나를 사용자 프로필로 삼고, 기본 문맥을 마지막으로 쓴 작업공간 프로필로 본다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_web_read_uses_the_users_profile_even_when_another_profile_was_used_last() {
    ensure_helper();
    let e = Env::new().await;
    let port = echo_server();
    let echo = format!("http://127.0.0.1:{port}/echo");
    let users = e.browser("Target.createBrowserContext", json!({})).await["browserContextId"].as_str().unwrap().to_string();
    let user_tab = e.browser("Target.createTarget", json!({ "url": "about:blank", "browserContextId": users, "newWindow": true, "background": true })).await["targetId"].as_str().unwrap().to_string();
    assert!(wait_for(10_000, || e.ctl.list_tabs().iter().any(|t| t.id == user_tab && t.attached)).await, "the user's tab did not attach");
    let cookie = |v: &str| json!([{ "name": "sid", "value": v, "domain": "127.0.0.1", "path": "/", "httpOnly": true }]);
    e.browser("Storage.setCookies", json!({ "cookies": cookie("user-session"), "browserContextId": users })).await;
    e.browser("Storage.setCookies", json!({ "cookies": cookie("last-used-login") })).await;
    *e.users.lock().unwrap() = Some(users.clone());

    let r = e.call("web.read", json!({ "url": echo })).await;
    let text = r["text"].as_str().unwrap_or("");
    assert!(text.contains("sid=user-session") && !text.contains("last-used-login"), "web_read without workspace used the last used profile: {r}");
    assert_eq!(r["cookies_used"], 1, "{r}");

    // fallback: 기본 작업공간의 새 탭은 문맥 없이 만들어져 마지막으로 쓴 프로필에 든다. 사용자 계정의 탭이 아니므로 그 주소로 보내지 않는다
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (kind, msg) = e.fail("web.read", json!({ "url": format!("http://127.0.0.1:{closed}/"), "fallback": true, "timeout_ms": 15_000 })).await;
    assert!(kind == "failed" && msg.contains("changed accounts"), "{kind} {msg}");
}

/// 격리된 작업공간(`isolate_workspaces`)에 로그인 허용 사이트(`login_sites`)의 쿠키를 복사할 때도 크롬의 "마지막으로 쓴 프로필"이 아니라
/// 앱이 사용자 프로필이라고 확인한 문맥에서 복사한다. 사용자 프로필을 확인한 적이 없으면 아무것도 복사하지 않고 그 탭의 응답에 알린다.
/// 꾸밈은 위 시험과 같다(CDP가 만든 문맥 하나가 사용자 프로필, 기본 문맥이 마지막으로 쓴 작업공간 프로필).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn login_sites_are_copied_from_the_users_profile_even_when_another_profile_was_used_last() {
    let e = Env::new().await;
    let port = echo_server();
    let echo = format!("http://127.0.0.1:{port}/echo");
    std::fs::write(e.data.join("tabripple").join("agent.json"), r#"{"isolate_workspaces": true, "login_sites": ["127.0.0.1"]}"#).unwrap();
    let users = e.browser("Target.createBrowserContext", json!({})).await["browserContextId"].as_str().unwrap().to_string();
    let cookie = |v: &str| json!([{ "name": "sid", "value": v, "domain": "127.0.0.1", "path": "/", "httpOnly": true }]);
    e.browser("Storage.setCookies", json!({ "cookies": cookie("user-session"), "browserContextId": users })).await;
    e.browser("Storage.setCookies", json!({ "cookies": cookie("last-used-login") })).await;
    *e.users.lock().unwrap() = Some(users.clone());

    // 사용자 프로필의 탭이 아직 없다(확인한 적이 없다): 로그인 없이 열리고, 그 사실을 알린다
    let early = e.call("tabs.open", json!({ "url": echo, "workspace": "early" })).await;
    let tab = early["tab"].as_str().unwrap().to_string();
    let text = e.call("page.read", json!({ "tab": tab })).await["text"].as_str().unwrap_or("").to_string();
    assert!(text.contains("cookie=[]"), "a login was copied without knowing the user's profile: {text}");
    assert!(early["notice"].to_string().contains("login_sites") && early["notice"].to_string().contains("could not confirm"), "{early}");

    let user_tab = e.browser("Target.createTarget", json!({ "url": "about:blank", "browserContextId": users, "newWindow": true, "background": true })).await["targetId"].as_str().unwrap().to_string();
    assert!(wait_for(10_000, || e.ctl.list_tabs().iter().any(|t| t.id == user_tab && t.attached)).await, "the user's tab did not attach");
    // 크로미움이 문맥을 밝힌 읽기를 받지 않을 때 쓰는 길(그 문맥의 탭에 쿠키 전부를 묻기)도 그 탭의 프로필의 쿠키만 준다
    let s = e.ctl.session_of(&user_tab).unwrap();
    let all = e.ctl.cdp().page(&s, "Network.getAllCookies", json!({})).await.expect("Network.getAllCookies");
    let values: Vec<&str> = all["cookies"].as_array().unwrap().iter().filter_map(|c| c["value"].as_str()).collect();
    assert_eq!(values, vec!["user-session"], "{all}");
    let (_, text) = e.open_read("iso", &echo).await;
    assert!(text.contains("sid=user-session") && !text.contains("last-used-login"), "login_sites copied the last used profile's login: {text}");
}

/// 앱이 프로필 작업공간의 창을 사용자 프로필(디스크의 `Default`)에 잘못 만들었으면, 다른 프로필이 마지막으로 쓰여 그 문맥이 CDP의 기본 문맥이 아니어도
/// 그 창을 프로필 창으로 받지 않는다(사용자의 로그인이 작업공간으로 가지 않는다). 제자리에 만들면 받는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_profile_window_that_lands_in_the_users_profile_is_refused_even_when_another_profile_was_used_last() {
    let e = Env::new().await;
    let users = e.browser("Target.createBrowserContext", json!({})).await["browserContextId"].as_str().unwrap().to_string();
    let user_tab = e.browser("Target.createTarget", json!({ "url": "about:blank", "browserContextId": users, "newWindow": true, "background": true })).await["targetId"].as_str().unwrap().to_string();
    assert!(wait_for(10_000, || e.ctl.list_tabs().iter().any(|t| t.id == user_tab && t.attached)).await, "the user's tab did not attach");
    *e.users.lock().unwrap() = Some(users.clone());
    let default_ctx = e.browser("Target.getBrowserContexts", json!({})).await["defaultBrowserContextId"].as_str().unwrap().to_string();

    *e.misplace.lock().unwrap() = Some(users.clone());
    let (kind, msg) = e.fail("workspace.create", json!({ "name": "acme", "profile": "회사" })).await;
    assert!(kind == "failed" && msg.contains("did not open inside profile"), "{kind} {msg}");
    let mut in_users = 0;
    for _ in 0..50 {
        in_users = tabs_in_context(&e, &users).await;
        if in_users == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(in_users, 1, "the misplaced window's tab was left open in the user's profile");

    *e.misplace.lock().unwrap() = None;
    let made = e.call("workspace.create", json!({ "name": "acme", "profile": "회사" })).await;
    let ctx = e.context_of(made["tab"].as_str().unwrap()).await;
    assert!(ctx != users && ctx != default_ctx, "the profile workspace runs in the user's profile");
}

/// 사용자가 그 프로필을 자기 창으로 쓰고 있으면 크롬의 "마지막으로 쓴 프로필"(CDP의 기본 문맥)이 그 프로필일 수 있다. 앱이 새 창의 탭이 그 프로필 폴더에
/// 있다고 확인해 주면(`TabHost::tabs_in_profile`) 그 창을 받는다. 앱이 다른 폴더라고 하면 받지 않는다.
/// 헤드리스 크롬은 기본 문맥을 바꿀 수 없으므로 반대로 꾸민다: 프로필 "회사"의 문맥이 곧 CDP의 기본 문맥이다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_profile_the_user_used_last_is_accepted_when_the_app_confirms_the_window() {
    let e = Env::new().await;
    let default_ctx = e.browser("Target.getBrowserContexts", json!({})).await["defaultBrowserContextId"].as_str().unwrap().to_string();
    *e.misplace.lock().unwrap() = Some(default_ctx.clone());
    *e.confirm.lock().unwrap() = Some(default_ctx.clone());
    let made = e.call("workspace.create", json!({ "name": "acme", "profile": "회사" })).await;
    assert_eq!(e.context_of(made["tab"].as_str().unwrap()).await, default_ctx);
    assert_eq!(made["profile_dir"], "Profile 1", "{made}");
    // 앱이 그 탭은 그 프로필 폴더에 있지 않다고 답한다(엉뚱한 프로필에 열렸다): 받지 않는다
    *e.confirm.lock().unwrap() = Some("SOMEWHERE-ELSE".into());
    *e.misplace.lock().unwrap() = None;
    let (kind, msg) = e.fail("workspace.create", json!({ "name": "other", "profile": "other" })).await;
    assert!(kind == "failed" && msg.contains("did not open inside profile"), "{kind} {msg}");
}

/// 문맥 `ctx`에 든 탭의 수.
async fn tabs_in_context(e: &Env, ctx: &str) -> usize {
    let mut n = 0;
    for t in e.ctl.list_tabs() {
        if e.context_of(&t.id).await == ctx {
            n += 1;
        }
    }
    n
}

async fn futures_ctx(e: &Env, tabs: &[String]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for t in tabs {
        out.insert(e.context_of(t).await);
    }
    out
}

/// CDP 웹소켓으로 한 번 붙어 명령 하나를 보내고 답을 받는다.
async fn once(chrome: &Chrome, method: &str, params: Value) -> Value {
    let cdp = tabripple_core::cdp::Cdp::start(connect_ws(&chrome.ws_url).await.expect("ws"));
    cdp.browser(method, params).await.unwrap_or(Value::Null)
}

/// 크로미움을 깨끗이 끝내고(쿠키를 디스크에 쓰게) 프로세스가 사라질 때까지 기다린다.
async fn quit(chrome: Chrome) {
    let pid = chrome.pid as i32;
    let _ = once(&chrome, "Browser.close", json!({})).await;
    // 끝난 자식 프로세스를 거둔다(거두지 않으면 좀비로 남아 있는 것처럼 보인다). `Chrome`의 drop이 다시 거두려 하면 오류가 나지만 무시한다
    // SAFETY: 이 시험이 띄운 자식 프로세스의 번호다. WNOHANG이라 기다리지 않는다
    let gone = wait_for(15_000, || unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } == pid).await;
    assert!(gone, "chromium did not quit");
    drop(chrome);
}

/// 사용자가 프로필 메뉴로 만든 크롬 프로필(데이터 폴더 바로 아래의 `Profile 1`)은 크로미움을 껐다 켜도 로그인이 남고, 옆의 `Default`와 섞이지 않는다.
/// 크로미움이 쓴 `Local State`의 프로필 목록(`profile.info_cache`)에서 그 프로필을 읽는다(`profiles::read_local_state`). 프로필 폴더는 크로미움이 만든다(시험은 폴더를 만들지 않는다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chrome_profile_keeps_its_logins_across_a_restart_and_is_listed() {
    let root = temp_dir("profile-root");
    let user_data = format!("--user-data-dir={}", root.display());
    let profile_dir = tabripple_agent::profiles::dir_for(&root, "Profile 1");
    let as_profile = |name: &'static str| [user_data.clone(), format!("--profile-directory={name}")];
    let launch = |flags: [String; 2]| Chrome::launch(&[flags[0].as_str(), flags[1].as_str()]);
    let expires = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 3600) as f64;
    let cookie = json!({ "cookies": [{ "name": "nid", "value": "acme-login", "domain": "acme.test", "path": "/", "expires": expires }] });
    let has_login = |r: &Value| r.to_string().contains("acme-login");

    // 프로필 Profile 1에서 로그인(영속 쿠키)한다
    let chrome = launch(as_profile("Profile 1"));
    once(&chrome, "Storage.setCookies", cookie.clone()).await;
    assert!(has_login(&once(&chrome, "Storage.getCookies", json!({})).await));
    quit(chrome).await;
    assert!(profile_dir.is_dir(), "the profile lives directly under the data folder");
    let listed = tabripple_agent::profiles::read_local_state(&root).expect("chromium wrote Local State");
    let p1 = listed.iter().find(|p| p.dir == "Profile 1").unwrap_or_else(|| panic!("Profile 1 is not in {listed:?}"));
    assert!(!p1.name.is_empty() && !p1.is_default());
    assert_eq!(tabripple_agent::profiles::find(&listed, "Profile 1").unwrap().dir, "Profile 1");

    // 다시 켜도 그 프로필에는 로그인이 남아 있다
    let chrome = launch(as_profile("Profile 1"));
    assert!(has_login(&once(&chrome, "Storage.getCookies", json!({})).await), "the login did not survive a restart");
    quit(chrome).await;

    // 같은 데이터 폴더의 사용자 기본 프로필(Default)은 그 로그인을 보지 않는다
    let chrome = launch(as_profile("Default"));
    assert!(!has_login(&once(&chrome, "Storage.getCookies", json!({})).await), "the user's default profile saw the other profile's login");
    quit(chrome).await;
    let _ = std::fs::remove_dir_all(&root);
}
