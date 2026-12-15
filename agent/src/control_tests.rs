//! 조종권(`control`)과 작업공간의 끝(`UiSnapshot::ended`) 시험. 가짜 브라우저(`tabripple_core::fakebrowser`) 위에서 컨트롤러와 에이전트를 돌린다.
use crate::agent::{Agent, Workspace};
use crate::consent::{Answer, Dialog, ProgramLabel, PromptId, PromptTiming, Request};
use crate::error::Kind;
use crate::pairing::ClientId;
use crate::ui::{Control, HandoffReason};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tabripple_core::fakebrowser::FakeBrowser;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::settings::Settings;
use tabripple_core::{Controller, util};

const WS: &str = "ws-control-test";

/// 작업공간 `research`의 탭 `T1`과 사용자 탭 `U1`이 있는 가짜 브라우저·컨트롤러·에이전트. 탭 닫기 요청은 그 대상이 사라지게 한다.
async fn world() -> (FakeBrowser, Controller, Arc<Agent>) {
    world_with(None).await
}

async fn world_with(vault: Option<tabripple_core::vault::Vault>) -> (FakeBrowser, Controller, Arc<Agent>) {
    let (fb, link) = FakeBrowser::new();
    fb.add_page("T1", "https://site.test/a", "A");
    fb.add_page("U1", "https://user.test/", "user");
    let data = std::env::temp_dir().join(format!("trag-control-{}-{}", std::process::id(), util::new_id()));
    std::fs::create_dir_all(&data).unwrap();
    let mut s = Settings { data_dir: data.clone(), auto: false, tick_ms: 600_000, grace_ms: 3_600_000, keep_next_copies: 0, prewarm_after_ms: 0, ..Settings::default() };
    if let Some(vault) = vault {
        s.vault = vault;
    }
    let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
    let f = fb.clone();
    fb.set_hook(move |r| {
        if r.method == "Target.closeTarget" {
            f.destroyed(r.params["targetId"].as_str().unwrap_or(""));
        }
        // 이탈 확인 처리기가 없는 페이지: 사용자가 닫듯 닫으면(`Page.close`) 바로 닫힌다
        if r.method == "Page.close" {
            if let Some(t) = r.session.as_deref().and_then(|s| f.target_of(s)) {
                f.destroyed(&t);
            }
        }
        None
    });
    assert!(until(5_000, || ["T1", "U1"].iter().all(|id| ctl.list_tabs().iter().any(|t| t.id == *id && t.attached))).await, "tabs attached");
    let agent = Agent::new(ctl.clone(), &data);
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, "T1", Some("research".into()));
        st.workspaces.insert("research".into(), Workspace { window: 1, instance: WS.into() });
    }
    agent.publish_ui();
    (fb, ctl, agent)
}

async fn until(ms: u64, f: impl Fn() -> bool) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

fn control_in_ui(agent: &Agent) -> Option<Control> {
    agent.ui_snapshot().workspaces.iter().find(|w| w.id == WS).map(|w| w.control.clone())
}

async fn kind_of(agent: &Agent, method: &str, p: Value) -> Result<Kind, Value> {
    match agent.call(method, p).await {
        Ok(v) => Err(v),
        Err(e) => Ok(e.kind),
    }
}

/// 조종권이 사용자에게 있으면 작업공간의 페이지·탭 명령은 곧바로(기다리지 않고) 거절되고, 목록·상태 조회는 된다. 사용자 탭은 상관없다.
/// 중지하면 `stopped`로 거절된다. 표시기 상태에 조종권이 바로 실린다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn page_commands_are_refused_at_once_while_the_user_has_control() {
    let (_fb, _ctl, agent) = world().await;
    agent.user_take_over(WS).expect("take over");
    assert_eq!(control_in_ui(&agent), Some(Control::User { reason: HandoffReason::UserTookOver, message: None }), "published at once");
    for (m, p) in [
        ("page.snapshot", json!({ "tab": "T1" })),
        ("page.click", json!({ "tab": "T1", "selector": "#x" })),
        ("page.wait", json!({ "tab": "T1", "for": "load" })),
        ("page.eval", json!({ "tab": "T1", "expression": "1" })),
        ("page.dialog", json!({ "tab": "T1" })),
        ("tabs.activate", json!({ "tab": "T1" })),
        ("tabs.close", json!({ "tab": "T1" })),
        ("tabs.open", json!({ "url": "https://site.test/b", "workspace": "research" })),
        // 탭을 주지 않아도 그 작업공간의 지금 탭이면 같다
        ("page.read", json!({ "workspace": "research" })),
    ] {
        let t0 = Instant::now();
        assert_eq!(kind_of(&agent, m, p).await, Ok(Kind::UserInControl), "{m}");
        assert!(t0.elapsed() < Duration::from_millis(500), "{m} was refused at once, not queued");
    }
    let e = agent.call("page.snapshot", json!({ "tab": "T1" })).await.unwrap_err();
    assert!(e.message.contains("wait_control") && e.message.contains("Do not try another way"), "{}", e.message);
    // 조회는 된다
    let tabs = agent.call("tabs.list", json!({})).await.expect("tabs");
    assert!(tabs["tabs"].as_array().unwrap().iter().any(|t| t["id"] == "T1"));
    agent.call("status", json!({})).await.expect("status");
    agent.call("workspace.list", json!({})).await.expect("workspace_list");
    // web_read와 사용자 탭은 조종권을 따르지 않는다
    assert_eq!(agent.gate_of("web.read", Some(&(None, None))), None);
    assert_eq!(agent.gate_of("page.snapshot", Some(&(None, Some("U1".into())))), None);
    assert_ne!(kind_of(&agent, "page.wait", json!({ "tab": "U1", "for": "url", "value": "user.test", "timeout_ms": 500 })).await, Ok(Kind::UserInControl));
    // 중지: 돌려줄 수 없고 모두 거절된다
    agent.user_stop(WS).expect("stop");
    assert_eq!(control_in_ui(&agent), Some(Control::Stopped));
    assert_eq!(kind_of(&agent, "page.snapshot", json!({ "tab": "T1" })).await, Ok(Kind::Stopped));
    assert!(agent.user_return_control(WS).is_err() && agent.user_take_over(WS).is_err());
    assert_eq!(kind_of(&agent, crate::control::HANDOFF, json!({ "workspace": "research", "message": "x" })).await, Ok(Kind::Stopped));
    assert!(agent.user_take_over("ws-nope").is_err(), "an unknown workspace id is an error");
}

#[tokio::test]
async fn user_tab_read_is_required_even_for_activation_and_activity_needs_no_workspace() {
    let (fb, _, agent) = world().await;
    agent.user_end_workspace(WS).await.unwrap();
    let path = agent.dir.join("agent.json");
    std::fs::write(&path, r#"{"read_user_tabs":false,"control_user_tabs":true}"#).unwrap();
    let status = agent.call("status", json!({})).await.unwrap();
    assert_eq!(status["settings"]["control_user_tabs"], false);
    assert_eq!(agent.call("tabs.list", json!({})).await.unwrap()["tabs"], json!([]));
    for method in ["page.read", "tabs.activate", "tabs.close"] {
        assert_eq!(kind_of(&agent, method, json!({"tab":"U1"})).await, Ok(Kind::NotFound));
    }
    std::fs::write(&path, r#"{"read_user_tabs":true,"control_user_tabs":false}"#).unwrap();
    assert_eq!(kind_of(&agent, "tabs.activate", json!({"tab":"U1"})).await, Ok(Kind::Denied));
    assert!(fb.calls("Target.activateTarget").is_empty());
    let a = agent.clone();
    let waiting = tokio::spawn(async move { a.call("page.wait", json!({"tab":"U1", "for":"text", "value":"never", "timeout_ms":20_000})).await });
    assert!(until(3000, || agent.ui_snapshot().running_total == 1).await);
    assert!(agent.ui_snapshot().workspaces.is_empty());
    waiting.abort();
    assert!(until(3000, || agent.ui_snapshot().running_total == 0).await);
}

/// 작업공간 탭이 연 탭(팝업)도 그 작업공간의 탭이라 같이 막힌다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn popups_of_a_workspace_tab_are_gated_with_it() {
    let (fb, ctl, agent) = world().await;
    let info = json!({ "targetId": "P1", "type": "page", "title": "popup", "url": "https://site.test/login", "attached": false, "canAccessOpener": false, "browserContextId": "DEFAULT", "openerId": "T1" });
    fb.emit(None, "Target.targetCreated", json!({ "targetInfo": info }));
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "P1")).await);
    agent.user_take_over(WS).unwrap();
    assert_eq!(kind_of(&agent, "page.snapshot", json!({ "tab": "P1" })).await, Ok(Kind::UserInControl));
    assert_eq!(agent.workspace_of_tab("P1").as_deref(), Some("research"));
}

/// 실행 중인 기다리기는 사용자가 조종권을 가져가면 곧바로 `user_in_control`로 끝난다. 실행 중인 명령 수도 0으로 돌아간다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_in_flight_wait_is_cancelled_when_the_user_takes_over() {
    let (_fb, _ctl, agent) = world().await;
    let a = agent.clone();
    let waiting = tokio::spawn(async move { a.call("page.wait", json!({ "tab": "T1", "for": "text", "value": "never appears", "timeout_ms": 20_000 })).await });
    assert!(until(3_000, || agent.ui_snapshot().running_total == 1).await, "the wait is running");
    let t0 = Instant::now();
    agent.user_take_over(WS).unwrap();
    let r = tokio::time::timeout(Duration::from_secs(2), waiting).await.expect("cancelled promptly").unwrap();
    assert_eq!(r.unwrap_err().kind, Kind::UserInControl);
    assert!(t0.elapsed() < Duration::from_secs(1));
    assert!(until(2_000, || agent.ui_snapshot().running_total == 0).await, "nothing is running after the cancel");
    // 중지도 같다
    agent.user_return_control(WS).unwrap();
    let a = agent.clone();
    let waiting = tokio::spawn(async move { a.call("page.wait", json!({ "tab": "T1", "for": "text", "value": "never", "timeout_ms": 20_000 })).await });
    assert!(until(3_000, || agent.ui_snapshot().running_total == 1).await);
    agent.user_stop(WS).unwrap();
    let r = tokio::time::timeout(Duration::from_secs(2), waiting).await.expect("cancelled promptly").unwrap();
    assert_eq!(r.unwrap_err().kind, Kind::Stopped);
}

/// `handoff`는 글과 함께 조종권을 넘기고 곧바로 돌아온다. `wait_control`은 실행 중으로 세지 않고, 돌려받으면 지금 탭을 알려 준다.
/// 중지되면 `stopped`, 시간이 지나면 `timeout`(조종권은 사용자에게 남는다). 돌려받은 뒤 첫 응답에 알림이 붙는다(한 번만).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handoff_and_wait_control() {
    let (_fb, _ctl, agent) = world().await;
    let msg = "로그인이 필요합니다. 로그인한 뒤 돌려주세요.";
    let h = agent.call(crate::control::HANDOFF, json!({ "workspace": "research", "message": msg })).await.expect("handoff");
    assert_eq!(h["control"], "user");
    assert_eq!(control_in_ui(&agent), Some(Control::User { reason: HandoffReason::AgentAsked, message: Some(msg.into()) }));
    assert_eq!(kind_of(&agent, crate::control::HANDOFF, json!({ "workspace": "research" })).await, Ok(Kind::Invalid), "message is required");
    // 기다리는 동안 실행 중으로 세지 않는다
    let a = agent.clone();
    let waiting = tokio::spawn(async move { a.call(crate::control::WAIT_CONTROL, json!({ "workspace": "research", "timeout_secs": 30 })).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!waiting.is_finished());
    assert_eq!(agent.ui_snapshot().running_total, 0, "wait_control does not spin the indicator");
    agent.user_return_control(WS).unwrap();
    let v = tokio::time::timeout(Duration::from_secs(2), waiting).await.expect("woken").unwrap().expect("control is back");
    assert_eq!((v["control"].as_str(), v["tab"].as_str()), (Some("agent"), Some("T1")), "{v}");
    assert!(v["note"].as_str().unwrap().contains("snapshot"));
    assert_eq!(control_in_ui(&agent), Some(Control::Agent));
    // wait_control이 이미 알렸으니 다음 응답에는 알림이 없다
    let next = agent.call("tabs.activate", json!({ "tab": "T1" })).await.expect("activate");
    assert!(next.get("notice").is_none(), "{next}");
    // 돌려받은 뒤(기다리지 않았으면) 첫 응답에만 알림이 붙는다
    agent.user_take_over(WS).unwrap();
    agent.user_return_control(WS).unwrap();
    let first = agent.call("tabs.activate", json!({ "tab": "T1" })).await.expect("activate");
    assert_eq!(first["notice"], json!([crate::control::RETURNED_NOTICE]));
    let second = agent.call("tabs.activate", json!({ "tab": "T1" })).await.expect("activate");
    assert!(second.get("notice").is_none());
    // 이미 에이전트에게 있으면 바로 돌아온다
    let now = tokio::time::timeout(Duration::from_secs(2), agent.call(crate::control::WAIT_CONTROL, json!({ "workspace": "research" }))).await.expect("at once").expect("ok");
    assert_eq!(now["control"], "agent");
    // 시간이 지나면 timeout, 조종권은 사용자에게 남는다
    agent.call(crate::control::HANDOFF, json!({ "workspace": "research", "message": "2단계 인증 코드를 입력해 주세요." })).await.unwrap();
    let t = agent.call(crate::control::WAIT_CONTROL, json!({ "workspace": "research", "timeout_secs": 1 })).await.unwrap_err();
    assert_eq!(t.kind, Kind::Timeout);
    assert!(matches!(control_in_ui(&agent), Some(Control::User { .. })));
    assert_eq!(kind_of(&agent, crate::control::WAIT_CONTROL, json!({ "workspace": "research", "timeout_secs": 0 })).await, Ok(Kind::Invalid));
    // 중지되면 stopped
    let a = agent.clone();
    let waiting = tokio::spawn(async move { a.call(crate::control::WAIT_CONTROL, json!({ "workspace": "research", "timeout_secs": 30 })).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    agent.user_stop(WS).unwrap();
    let r = tokio::time::timeout(Duration::from_secs(2), waiting).await.expect("woken").unwrap();
    assert_eq!(r.unwrap_err().kind, Kind::Stopped);
    assert_eq!(kind_of(&agent, crate::control::HANDOFF, json!({ "workspace": "nope", "message": "x" })).await, Ok(Kind::NotFound));
}

/// 권한 요청 창은 작업공간 탭이면 조종권을 사용자에게 넘기고(그 작업공간 id), 사용자 탭이나 이미 사용자에게 있으면 아무것도 하지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_permission_prompt_hands_a_workspace_to_the_user_but_not_a_user_tab() {
    let (_fb, _ctl, agent) = world().await;
    assert_eq!(agent.permission_prompt_shown("U1", "notifications"), None, "a user tab is not a workspace");
    assert_eq!(control_in_ui(&agent), Some(Control::Agent));
    assert_eq!(agent.permission_prompt_shown("T1", "geolocation").as_deref(), Some(WS));
    assert_eq!(control_in_ui(&agent), Some(Control::User { reason: HandoffReason::Permission("geolocation".into()), message: None }));
    assert_eq!(agent.permission_prompt_shown("T1", "camera"), None, "already with the user");
    let e = agent.call("page.snapshot", json!({ "tab": "T1" })).await.unwrap_err();
    assert!(e.kind == Kind::UserInControl && e.message.contains("permission prompt (geolocation)"), "{}", e.message);
}

/// 탭의 대상이 바뀌어도(미리 그린 페이지의 활성화) 작업공간은 끝나지 않고 목록에 남으며 조종권도 이어진다. 마지막 탭이 정말 닫히면 끝난다.
/// `workspace_close`로 닫은 작업공간도 끝난 목록에 든다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_workspaces_that_really_ended_are_listed_as_ended() {
    let (fb, ctl, agent) = world().await;
    agent.user_take_over(WS).unwrap();
    fb.prerender("PR", "https://site.test/next");
    tokio::time::sleep(Duration::from_millis(100)).await;
    fb.destroyed("T1");
    tokio::time::sleep(Duration::from_millis(300)).await;
    fb.activate("PR", "next");
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "PR")).await, "the tab continues as PR");
    // 표시기 주기(0.4초)가 몇 번 돌도록 기다린다
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let snap = agent.ui_snapshot();
    assert!(snap.ended.is_empty(), "a target swap is not an end: {:?}", snap.ended);
    let w = snap.workspaces.iter().find(|w| w.id == WS).expect("the workspace is still listed");
    assert_eq!(w.tabs.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["PR"]);
    assert!(matches!(w.control, Control::User { .. }), "control survives the swap");
    assert_eq!(kind_of(&agent, "page.snapshot", json!({ "tab": "T1" })).await, Ok(Kind::UserInControl), "the old id still leads to the gated tab");
    // Queue End for the old instance; its last tab disappears before End can run.
    let held = agent.lock_creation("research").await;
    let mut ending = std::pin::pin!(agent.user_end_workspace(WS));
    std::future::poll_fn(|cx| {
        assert!(ending.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    }).await;
    fb.destroyed("PR");
    assert!(until(3_000, || agent.ui_snapshot().ended == [WS]).await, "{:?}", agent.ui_snapshot().ended);
    assert!(agent.ui_snapshot().workspaces.is_empty());
    // 같은 이름으로 다시 만든 작업공간은 새 id이고, 조종권도 처음부터 에이전트다. workspace_close로 닫으면 끝난 목록에 더해진다
    fb.created("T5", "https://site.test/c", "C");
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "T5" && t.attached)).await);
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, "T5", Some("research".into()));
        st.workspaces.insert("research".into(), Workspace { window: 1, instance: "ws-second".into() });
    }
    agent.publish_ui();
    assert_eq!(agent.ui_snapshot().workspaces[0].control, Control::Agent);
    drop(held);
    assert_eq!(ending.await.unwrap_err().kind, Kind::NotFound);
    assert!(ctl.list_tabs().iter().any(|t| t.id == "T5"));
    agent.call("workspace.close", json!({ "name": "research" })).await.expect("close");
    assert_eq!(agent.ui_snapshot().ended, [WS.to_string(), "ws-second".to_string()]);
}

/// 탭 표에서 잠깐 안 보이는 탭은 장부에서 지우지 않는다(닫힘이 확인되면 바로 지운다).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tab_missing_for_a_moment_stays_in_the_ledger() {
    let (_fb, _ctl, agent) = world().await;
    {
        let mut st = agent.state.lock().unwrap();
        // 컨트롤러가 아직 모르는 탭(닫힘도 확인되지 않았다)
        agent.own(&mut st, "GHOST", Some("research".into()));
    }
    agent.prune();
    assert!(agent.is_agent_tab("GHOST"), "kept while it may come back");
    {
        let mut st = agent.state.lock().unwrap();
        st.missing.insert("GHOST".into(), Instant::now() - Duration::from_secs(10));
    }
    agent.prune();
    assert!(!agent.is_agent_tab("GHOST"), "dropped once missing for longer than the grace");
    assert!(agent.ui_snapshot().ended.is_empty(), "T1 still holds the workspace");
}

/// 소켓으로 온 요청의 클라이언트(시험용). 세션 열쇠가 "지금 탭"을 가른다.
fn client(name: &str) -> ClientId {
    let label = |n: &str| ProgramLabel { name: n.into(), signature: "개발자 서명 없음".into(), path: format!("/bin/{n}") };
    ClientId { key: format!("path:/bin/{name} <- (none)"), id: format!("{:08x}", crate::pairing::fnv(name) as u32), program: label(name), connector: label("tabripple"), session: format!("{name}:1") }
}

async fn kind_as(agent: &Agent, c: &ClientId, method: &str, p: Value) -> Result<Kind, Value> {
    match agent.call_as(Some(c.clone()), method, p).await {
        Ok(v) => Err(v),
        Err(e) => Ok(e.kind),
    }
}

/// 두 번째 작업공간 `other`(탭 `T2`, id `ws-other`)를 더한다.
async fn add_other(fb: &FakeBrowser, ctl: &Controller, agent: &Agent) {
    fb.created("T2", "https://other.test/", "B");
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "T2" && t.attached)).await, "T2 attached");
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, "T2", Some("other".into()));
        st.workspaces.insert("other".into(), Workspace { window: 2, instance: "ws-other".into() });
    }
    agent.publish_ui();
}

/// 에이전트(소켓으로 온 요청)는 조종권이 사용자에게 있거나 중지된 작업공간을 닫지 못한다(탭 닫기도). 사용자가 조작하던 창의 입력이 말없이 사라지면 안 된다.
/// 사용자의 '종료'(앱 안의 `workspace.close`, `user_end_workspace`)는 그래도 끝낸다. 조종권이 에이전트에게 있으면 에이전트도 닫을 수 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_cannot_close_a_workspace_the_user_holds_but_the_end_button_still_works() {
    let (fb, ctl, agent) = world().await;
    let c = client("claude");
    agent.user_take_over(WS).unwrap();
    assert_eq!(kind_as(&agent, &c, "workspace.close", json!({ "name": "research" })).await, Ok(Kind::UserInControl));
    assert_eq!(kind_as(&agent, &c, "tabs.close", json!({ "tab": "T1" })).await, Ok(Kind::UserInControl));
    agent.user_stop(WS).unwrap();
    assert_eq!(kind_as(&agent, &c, "workspace.close", json!({ "name": "research" })).await, Ok(Kind::Stopped));
    assert!(fb.calls("Target.closeTarget").is_empty() && fb.calls("Page.close").is_empty(), "nothing was closed");
    assert!(ctl.list_tabs().iter().any(|t| t.id == "T1"));
    // 사용자의 종료 단추: 중지된 작업공간도 끝낸다(id로)
    agent.user_end_workspace(WS).await.expect("the user's End works on a stopped workspace");
    assert_eq!(agent.ui_snapshot().ended, [WS.to_string()]);
    assert!(!ctl.list_tabs().iter().any(|t| t.id == "T1"));
    // 조종권이 에이전트에게 있는 작업공간은 에이전트가 닫는다
    add_other(&fb, &ctl, &agent).await;
    agent.call_as(Some(c.clone()), "workspace.close", json!({ "name": "other" })).await.expect("the agent closes its own workspace");
    assert_eq!(agent.ui_snapshot().ended, [WS.to_string(), "ws-other".to_string()]);
    // 앱의 옛 길(클라이언트 없는 workspace.close)도 사용자가 쥔 작업공간을 끝낸다
    fb.created("T3", "https://site.test/c", "C");
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "T3" && t.attached)).await);
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, "T3", Some("third".into()));
        st.workspaces.insert("third".into(), Workspace { window: 3, instance: "ws-third".into() });
    }
    agent.user_take_over("ws-third").unwrap();
    agent.call("workspace.close", json!({ "name": "third" })).await.expect("the End button through the old app path");
    assert!(agent.ui_snapshot().ended.contains(&"ws-third".to_string()));
}

/// 사용자가 조종권을 쥔 작업공간을 끝내면 이탈 확인 창에 대신 답하지 않는다: 사용자가 닫듯 닫고(`Page.close`), 확인 창은 사용자에게 남긴다.
/// 사용자가 떠나기를 고르면 그때 끝난다. 에이전트가 조작하는(숨은) 작업공간을 끝낼 때는 그대로 떠나기로 답하며 조용히 닫는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_a_workspace_the_user_holds_leaves_the_leave_prompt_to_the_user() {
    let (fb, ctl, agent) = world().await;
    // 페이지마다 이탈 확인 처리기가 있다: 닫기(`Page.close`)와 새 탭 페이지로의 이동이 확인 창을 띄운다
    let f = fb.clone();
    fb.set_hook(move |r| {
        let unload = json!({ "type": "beforeunload", "message": "", "url": "https://site.test/a" });
        match r.method.as_str() {
            "Target.closeTarget" => f.destroyed(r.params["targetId"].as_str().unwrap_or("")),
            "Page.close" | "Page.navigate" => f.emit(r.session.as_deref(), "Page.javascriptDialogOpening", unload),
            _ => {}
        }
        None
    });
    let held = agent.lock_creation("research").await;
    let mut queued = Box::pin({
        let a = agent.clone();
        async move { a.user_end_workspace(WS).await }
    });
    std::future::poll_fn(|cx| {
        assert!(queued.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    }).await;
    agent.user_take_over(WS).unwrap();
    agent.user_stop(WS).unwrap();
    drop(held);
    assert_eq!(queued.await.unwrap_err().kind, Kind::Stopped);
    assert!(fb.calls("Page.close").is_empty() && fb.calls("Page.navigate").is_empty() && fb.calls("Target.closeTarget").is_empty());
    assert!(agent.user_end_workspace(&Agent::ui_end_target(WS, false)).await.is_err(), "a stale hidden click cannot prompt");
    let a = agent.clone();
    let ending = tokio::spawn(async move { a.user_end_workspace(&Agent::ui_end_target(WS, true)).await });
    assert!(until(3_000, || agent.dialog_of("T1").is_some()).await, "the page asked to confirm leaving");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(fb.calls("Page.handleJavaScriptDialog").is_empty(), "the prompt was answered for the user");
    assert!(fb.calls("Page.navigate").is_empty() && fb.calls("Target.closeTarget").is_empty(), "closed like the user's own close");
    assert!(!ending.is_finished(), "the end waits for the user's answer");
    // 사용자가 떠나기를 골랐다: 탭이 닫히고 작업공간이 끝난다
    let sess = ctl.session_of("T1").unwrap();
    fb.emit(Some(&sess), "Page.javascriptDialogClosed", json!({ "result": true }));
    fb.destroyed("T1");
    let r = tokio::time::timeout(Duration::from_secs(5), ending).await.expect("ends after the user leaves").unwrap();
    r.expect("ended");
    assert_eq!(agent.ui_snapshot().ended, [WS.to_string()]);
    // 에이전트가 조작하는 작업공간: 확인 창에 떠나기로 답하며 닫는다
    add_other(&fb, &ctl, &agent).await;
    agent.user_end_workspace("ws-other").await.expect("ended");
    assert!(until(3_000, || fb.calls("Page.handleJavaScriptDialog").iter().any(|r| r.params["accept"] == true)).await, "the hidden window's prompt is answered");
    assert!(agent.ui_snapshot().ended.contains(&"ws-other".to_string()));
}

#[tokio::test]
async fn a_stale_end_never_closes_a_namesake_or_quietly_discards_a_returned_workspace() {
    let (fb, ctl, agent) = world().await;
    move_research_to(&agent, "ws-1");
    assert_eq!(agent.user_end_workspace("ws-1").await.unwrap_err().kind, Kind::NotFound);
    agent.user_take_over(WS).unwrap();
    let held = agent.lock_creation("ws-1").await;
    let target = Agent::ui_end_target(WS, true);
    let mut ending = std::pin::pin!(agent.user_end_workspace(&target));
    std::future::poll_fn(|cx| {
        assert!(ending.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    }).await;
    agent.user_return_control(WS).unwrap();
    drop(held);
    assert!(ending.await.is_err());
    assert!(agent.user_end_workspace(&target).await.is_err(), "the return may also precede dispatch");
    assert!(fb.calls("Page.close").is_empty() && fb.calls("Page.navigate").is_empty() && fb.calls("Target.closeTarget").is_empty());
    assert!(ctl.list_tabs().iter().any(|t| t.id == "T1"));
}

/// 사용자가 머물기를 고르면 탭과 작업공간이 남고, 종료는 남은 탭 수를 알린다(앱이 '일부를 닫지 못했다'를 보인다).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn staying_on_the_page_keeps_the_workspace() {
    let (fb, ctl, agent) = world().await;
    let f = fb.clone();
    fb.set_hook(move |r| {
        if r.method == "Page.close" {
            f.emit(r.session.as_deref(), "Page.javascriptDialogOpening", json!({ "type": "beforeunload", "message": "", "url": "" }));
        }
        None
    });
    agent.user_take_over(WS).unwrap();
    let a = agent.clone();
    let ending = tokio::spawn(async move { a.user_end_workspace(WS).await });
    assert!(until(3_000, || agent.dialog_of("T1").is_some()).await);
    let sess = ctl.session_of("T1").unwrap();
    fb.emit(Some(&sess), "Page.javascriptDialogClosed", json!({ "result": false }));
    let e = tokio::time::timeout(Duration::from_secs(8), ending).await.expect("answers after the user stays").unwrap().unwrap_err();
    assert!(e.message.starts_with("1 of 1 tabs") && e.message.contains("did not close"), "{}", e.message);
    assert!(agent.ui_snapshot().ended.is_empty());
    assert!(matches!(control_in_ui(&agent), Some(Control::User { .. })), "the user keeps control");
}

/// 끝내는 사이 그 탭이 연 팝업도 처음 탭과 같은 규칙을 따른다: 사용자가 머물기를 골라 끝내기가 멈추면 늦게 온 팝업도 닫지 않는다.
/// 결함이던 경우: 늦게 온 탭은 두 번째 차례에서 확인 창도, 사용자 창에 든 탭인지도 보지 않고 조용히 닫혔다(머물기를 골라도).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_popup_that_arrives_while_the_user_stays_is_not_closed() {
    let (fb, ctl, agent) = world().await;
    fb.created("T2", "https://site.test/b", "B");
    assert!(until(3_000, || ctl.session_of("T2").is_ok()).await);
    agent.own(&mut agent.state.lock().unwrap(), "T2", Some("research".into()));
    let f = fb.clone();
    fb.set_hook(move |r| {
        if r.method == "Target.closeTarget" {
            f.destroyed(r.params["targetId"].as_str().unwrap_or(""));
        }
        // T1은 닫히고 T2는 떠나기를 묻는 사이 팝업을 연다.
        if r.method == "Page.close" {
            match f.target_of(r.session.as_deref()?)?.as_str() {
                "T1" => f.destroyed("T1"),
                "T2" => {
                    f.emit(r.session.as_deref(), "Page.javascriptDialogOpening", json!({ "type": "beforeunload", "message": "", "url": "" }));
                    f.opened_by("P1", "https://site.test/popup", "popup", "T2");
                }
                _ => {}
            }
        }
        None
    });
    agent.user_take_over(WS).unwrap();
    let a = agent.clone();
    let ending = tokio::spawn(async move { a.user_end_workspace(WS).await });
    // 끝내기가 확인 창을 보고 그 탭을 골랐다(사용자에게 보였다)
    assert!(until(3_000, || fb.calls("Target.activateTarget").iter().any(|c| c.params["targetId"] == "T2")).await, "the prompting tab was not shown");
    assert!(until(3_000, || agent.workspace_of_tab("P1").as_deref() == Some("research") && ctl.session_of("P1").is_ok()).await, "the popup joined the workspace");
    let sess = ctl.session_of("T2").unwrap();
    fb.emit(Some(&sess), "Page.javascriptDialogClosed", json!({ "result": false }));
    let e = tokio::time::timeout(Duration::from_secs(8), ending).await.expect("answers after the user stays").unwrap().unwrap_err();
    assert_eq!(agent.workspace_tabs("research").len(), 2);
    assert!(e.message.starts_with("2 of 3 tabs") && e.message.contains("did not close"), "{}", e.message);
    assert!(!fb.calls("Target.closeTarget").iter().any(|c| c.params["targetId"] == "P1"), "the popup was closed after the user chose to stay");
    assert_eq!(fb.calls("Page.close").len(), 2);
    assert!(ctl.session_of("P1").is_ok() && ctl.session_of("T1").is_err());
    let f = fb.clone();
    fb.set_hook(move |r| {
        if r.method == "Page.close" {
            f.destroyed(&f.target_of(r.session.as_deref()?)?);
        }
        None
    });
    let retry = tokio::time::timeout(Duration::from_secs(5), agent.user_end_workspace(WS)).await.unwrap().unwrap();
    assert_eq!(retry["closed_tabs"], 2);
    assert!(agent.workspace_tabs("research").is_empty() && ctl.session_of("U1").is_ok());
}

/// 사용자가 쥔 작업공간을 끝내면 확인 창을 띄울 탭을 하나씩, 그 탭을 창 안에서 고른 뒤 닫는다: 뒤쪽 탭의 확인 창도 사용자 눈에 보인다.
/// 한 탭에서 머물기를 고르면 거기서 멈추고 다음 탭은 닫지 않는다.
/// 결함이던 경우: 모든 탭을 한꺼번에 닫아, 창에 보이지 않는 뒤쪽 탭의 확인 창에는 사용자가 닿을 수 없었다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_a_held_workspace_asks_one_selected_tab_at_a_time_and_stops_when_the_user_stays() {
    let (fb, ctl, agent) = world().await;
    fb.created("T2", "https://site.test/b", "B");
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "T2" && t.attached)).await);
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, "T2", Some("research".into()));
    }
    // 두 페이지 모두 사용자가 건드렸고 이탈 확인 처리기가 있다: 닫기(`Page.close`)가 확인 창을 띄운다
    let f = fb.clone();
    fb.set_hook(move |r| {
        let expr = r.params["expression"].as_str().unwrap_or("");
        match r.method.as_str() {
            "Runtime.evaluate" if expr.contains("userActivation") => Some(tabripple_core::fakebrowser::Reply::Ok(json!({ "result": { "type": "boolean", "value": true } }))),
            "Runtime.evaluate" if expr == "window" => Some(tabripple_core::fakebrowser::Reply::Ok(json!({ "result": { "type": "object", "objectId": "win" } }))),
            "DOMDebugger.getEventListeners" => Some(tabripple_core::fakebrowser::Reply::Ok(json!({ "listeners": [{ "type": "beforeunload" }] }))),
            "Page.close" => {
                f.emit(r.session.as_deref(), "Page.javascriptDialogOpening", json!({ "type": "beforeunload", "message": "", "url": "" }));
                None
            }
            _ => None,
        }
    });
    let closed_tabs = |fb: &FakeBrowser| -> Vec<String> { fb.calls("Page.close").iter().filter_map(|r| r.session.as_deref().and_then(|s| fb.target_of(s))).collect() };
    let activated = |fb: &FakeBrowser| -> Vec<String> { fb.calls("Target.activateTarget").iter().map(|r| r.params["targetId"].as_str().unwrap_or("").to_string()).collect() };
    agent.user_take_over(WS).unwrap();
    agent.user_stop(WS).unwrap();
    // 첫 끝내기: T1에서 머문다. T2는 건드리지 않는다
    let a = agent.clone();
    let ending = tokio::spawn(async move { a.user_end_workspace(WS).await });
    assert!(until(3_000, || agent.dialog_of("T1").is_some()).await, "T1 asked first");
    assert_eq!(activated(&fb), ["T1".to_string()], "T1 was selected in its window before it was closed");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(closed_tabs(&fb), ["T1".to_string()], "only one tab is asked at a time");
    let s1 = ctl.session_of("T1").unwrap();
    fb.emit(Some(&s1), "Page.javascriptDialogClosed", json!({ "result": false }));
    let e = tokio::time::timeout(Duration::from_secs(8), ending).await.expect("stops after the user stays").unwrap().unwrap_err();
    assert!(e.message.starts_with("2 of 2 tabs") && e.message.contains("did not close"), "{}", e.message);
    assert_eq!(closed_tabs(&fb), ["T1".to_string()], "the next tab was closed after the user stayed");
    assert!(agent.ui_snapshot().ended.is_empty());
    assert_eq!(control_in_ui(&agent), Some(Control::Stopped));
    assert!(!ctl.closes_quietly_on_quit("T1"));
    for (method, params) in [
        ("workspace.create", json!({"name":"research"})),
        ("tabs.open", json!({"workspace":"research", "url":"https://site.test/new"})),
        ("tabs.hold", json!({"tab":"T1"})),
        ("tabs.release", json!({"tab":"T1"})),
        ("page.read", json!({"tab":"T1"})),
    ] {
        assert_eq!(kind_of(&agent, method, params).await, Ok(Kind::Stopped), "{method}");
    }
    // 다시 끝낸다: T1에서 떠나면 T2를 골라 닫고, T2에서도 떠나면 작업공간이 끝난다
    let a = agent.clone();
    let ending = tokio::spawn(async move { a.user_end_workspace(WS).await });
    assert!(until(3_000, || closed_tabs(&fb).len() == 2 && agent.dialog_of("T1").is_some()).await, "T1 asked again");
    fb.emit(Some(&s1), "Page.javascriptDialogClosed", json!({ "result": true }));
    fb.destroyed("T1");
    assert!(until(3_000, || agent.dialog_of("T2").is_some()).await, "T2 asked after T1 closed");
    assert_eq!(activated(&fb).last().map(String::as_str), Some("T2"), "T2 was selected before it was closed");
    let s2 = ctl.session_of("T2").unwrap();
    fb.emit(Some(&s2), "Page.javascriptDialogClosed", json!({ "result": true }));
    fb.destroyed("T2");
    tokio::time::timeout(Duration::from_secs(5), ending).await.expect("ends after the user leaves both").unwrap().expect("ended");
    assert_eq!(agent.ui_snapshot().ended, [WS.to_string()]);
    assert!(fb.calls("Page.handleJavaScriptDialog").is_empty(), "a prompt was answered for the user");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_skips_a_tab_moved_while_another_tab_asks_to_leave() {
    enum Movement { Notified, InUserWindow, Unknown }
    for movement in [Movement::Notified, Movement::InUserWindow, Movement::Unknown] {
        let (fb, ctl, agent) = world().await;
        let host = Arc::new(SlowHost { windows: std::sync::Mutex::new(Some(vec![])), ..Default::default() });
        agent.set_tab_host(host.clone());
        for id in ["T2", "T3"] {
            fb.created(id, "https://site.test/draft", "Draft");
            assert!(until(2_000, || ctl.session_of(id).is_ok()).await);
            agent.own(&mut agent.state.lock().unwrap(), id, Some("research".into()));
        }
        let browser = fb.clone();
        fb.set_hook(move |r| {
            if r.method == "Page.close" {
                let id = browser.target_of(r.session.as_deref()?)?;
                if id == "T1" {
                    browser.emit(r.session.as_deref(), "Page.javascriptDialogOpening", json!({"type":"beforeunload", "message":"", "url":""}));
                } else {
                    browser.destroyed(&id);
                }
            }
            None
        });
        agent.user_take_over(WS).unwrap();
        let a = agent.clone();
        let ending = tokio::spawn(async move { a.user_end_workspace(WS).await });
        assert!(until(3_000, || agent.dialog_of("T1").is_some()).await);
        let draft = ctl.session_of("T2").unwrap();
        match movement {
            Movement::Notified => assert!(agent.user_moved_tab_out("T2")),
            Movement::InUserWindow => *host.windows.lock().unwrap() = Some(vec!["T2".into()]),
            Movement::Unknown => *host.windows.lock().unwrap() = None,
        }
        fb.emit(Some(&ctl.session_of("T1").unwrap()), "Page.javascriptDialogClosed", json!({"result":true}));
        fb.destroyed("T1");
        let result = tokio::time::timeout(Duration::from_secs(5), ending).await.unwrap().unwrap();
        assert!(!fb.calls("Page.close").iter().any(|r| r.session.as_ref() == Some(&draft)), "closed the moved tab: {result:?}");
        if matches!(movement, Movement::Unknown) {
            assert!(result.is_err());
            assert_eq!(fb.calls("Page.close").len(), 1);
            assert_eq!(agent.workspace_tabs("research"), ["T2", "T3"]);
            continue;
        }
        let receipt = result.unwrap();
        assert_eq!((receipt["closed_tabs"].as_u64(), receipt["kept_user_tabs"].as_u64()), (Some(2), Some(1)));
        assert!(agent.is_taken_tab("T2") && ctl.session_of("T2").is_ok() && ctl.session_of("U1").is_ok());
        assert!(ctl.session_of("T3").is_err());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_taken_tab_only_replaces_a_failed_workspace_restore_if_it_landed() {
    for landed in [false, true] {
        check_taken_restore(landed).await;
    }
}

async fn check_taken_restore(landed: bool) {
    use crate::wspersist::{FILE, SavedWorkspace, SavedWorkspaces, load};
    use tabripple_core::{fakebrowser::Reply, session::SavedTab};

    let (fb, ctl, agent) = world().await;
    let host = Arc::new(SlowHost { windows: std::sync::Mutex::new(Some(vec![])), ..Default::default() });
    agent.set_tab_host(host.clone());
    let path = agent.dir.join(FILE);
    let tab = SavedTab { url: "https://site.test/b".into(), keep: true, ..Default::default() };
    let saved = SavedWorkspaces { workspaces: vec![SavedWorkspace { name: "research".into(), tabs: vec![tab], ..Default::default() }] };
    assert!(ctl.vault().write(&path, "workspaces", &serde_json::to_vec(&saved).unwrap()).unwrap());
    fb.set_hook(|r| (r.method == "Page.navigate" && r.params["url"] == "https://site.test/b").then_some(Reply::Pending));
    let a = agent.clone();
    let restore = tokio::spawn(async move { a.restore_workspaces().await });
    assert!(until(3_000, || host.pending.lock().unwrap().is_some()).await);
    fb.created("L1", "about:blank", "");
    let done = host.pending.lock().unwrap().take().unwrap();
    done(Ok("L1".into()));
    assert!(until(3_000, || !fb.calls("Page.navigate").is_empty()).await);
    if landed {
        fb.changed("L1", "https://site.test/b", "B");
        assert!(until(3_000, || ctl.capture_tabs(&["L1".into()]).first().is_some_and(|t| t.url == "https://site.test/b")).await);
    }
    assert!(agent.user_moved_tab_out("L1"));
    fb.complete(fb.calls("Page.navigate")[0].id, Reply::Err("Not attached to an active page".into()));
    assert_eq!(restore.await.unwrap(), 0);
    assert!(agent.is_taken_tab("L1") && ctl.list_tabs().iter().any(|t| t.id == "L1"));
    agent.save_workspaces_now();
    let saved = load(&ctl.vault(), &path).unwrap();
    let mut want = vec!["https://site.test/a"];
    if !landed { want.push("https://site.test/b"); }
    assert_eq!(saved.workspaces.iter().flat_map(|w| &w.tabs).map(|t| t.url.as_str()).collect::<Vec<_>>(), want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quitting_during_workspace_restore_stops_new_requests_and_keeps_pending_tabs_in_order() {
    use crate::wspersist::{FILE, SavedWorkspace, SavedWorkspaces, load};
    use tabripple_core::session::SavedTab;

    let (fb, ctl, agent) = world().await;
    let host = Arc::new(SlowHost { windows: std::sync::Mutex::new(Some(vec![])), ..Default::default() });
    agent.set_tab_host(host.clone());
    let path = agent.dir.join(FILE);
    let tabs = ["b", "c", "d"].map(|s| SavedTab { url: format!("https://site.test/{s}"), ..Default::default() });
    let saved = SavedWorkspaces { workspaces: vec![SavedWorkspace { name: "research".into(), tabs: tabs.into(), ..Default::default() }] };
    assert!(ctl.vault().write(&path, "workspaces", &serde_json::to_vec(&saved).unwrap()).unwrap());
    agent.set_restore_limits(1, 2);
    let a = agent.clone();
    let restore = tokio::spawn(async move { a.restore_workspaces().await });
    assert!(until(3_000, || host.pending.lock().unwrap().is_some()).await);
    let done = host.pending.lock().unwrap().take().unwrap();
    agent.save_workspaces_for_quit(true, &[]).unwrap();
    ctl.begin_quit();
    // 마지막 저장이 복원 응답보다 빠르면 이 파일만으로 다음 실행을 시작해야 한다.
    agent.save_workspaces_for_quit(false, &[]).unwrap();
    let before_reply = load(&ctl.vault(), &path).unwrap();
    let urls: Vec<_> = before_reply.workspaces.iter().flat_map(|w| &w.tabs).map(|t| t.url.as_str()).collect();
    assert_eq!(urls, ["https://site.test/a", "https://site.test/b", "https://site.test/c", "https://site.test/d"]);
    fb.created("L1", "about:blank", "");
    done(Ok("L1".into()));
    assert!(until(3_000, || restore.is_finished() || host.pending.lock().unwrap().is_some()).await);
    assert!(host.pending.lock().unwrap().is_none(), "requested another tab during quit");
    assert_eq!(restore.await.unwrap(), 0);
    assert!(fb.calls("Page.navigate").is_empty() && agent.is_agent_tab("L1"));
    agent.save_workspaces_for_quit(false, &[]).unwrap();
    let saved = load(&ctl.vault(), &path).unwrap();
    let urls: Vec<_> = saved.workspaces.iter().flat_map(|w| &w.tabs).map(|t| t.url.as_str()).collect();
    assert_eq!(urls, ["https://site.test/a", "https://site.test/b", "https://site.test/c", "https://site.test/d"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_one_workspace_during_restore_drops_its_overflow_before_the_next_save() {
    for pending in [false, true] {
        check_end_during_restore(pending).await;
    }
}

async fn check_end_during_restore(pending: bool) {
    use crate::wspersist::{FILE, SavedWorkspace, SavedWorkspaces, load};
    use tabripple_core::session::SavedTab;

    let (fb, ctl, agent) = world().await;
    add_other(&fb, &ctl, &agent).await;
    let path = agent.dir.join(FILE);
    let tab = |url: &str| SavedTab { url: url.into(), ..Default::default() };
    let mut saved = SavedWorkspaces { workspaces: vec![
        SavedWorkspace { name: "research".into(), tabs: vec![tab("https://site.test/a"), tab("https://site.test/overflow")], ..Default::default() },
        SavedWorkspace { name: "other".into(), tabs: vec![tab("https://other.test/")], ..Default::default() },
    ] };
    if pending {
        saved.workspaces.reverse();
    }
    assert!(ctl.vault().write(&path, "workspaces", &serde_json::to_vec(&saved).unwrap()).unwrap());
    agent.set_restore_limits(2, 0);
    let blocked = agent.lock_creation("other").await;
    let mut restoring = std::pin::pin!(agent.restore_workspaces());
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut restoring).await.is_err());
    // 시스템 종료 때 쓰는 즉시 저장에서도 미처리 작업공간의 열린 탭이 두 번 들어가지 않는다.
    assert!(!agent.save_workspaces());
    assert!(agent.save_workspaces_now());
    let during = load(&ctl.vault(), &path).unwrap();
    assert_eq!(during.workspaces.iter().find(|w| w.name == "other").unwrap().tabs.len(), 1);
    assert_eq!(during.workspaces.iter().find(|w| w.name == "research").unwrap().tabs.len(), 2);
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), agent.user_end_workspace(WS)).await.unwrap().unwrap()["closed_tabs"], 1);
    let immediate = load(&ctl.vault(), &path).unwrap();
    drop(blocked);
    assert_eq!(restoring.await, 0);
    agent.save_workspaces_now();
    let after = load(&ctl.vault(), &path).unwrap();
    let names = |s: SavedWorkspaces| s.workspaces.into_iter().map(|w| w.name).collect::<Vec<_>>();
    assert_eq!([names(immediate), names(after)], [["other"], ["other"]]);
    assert!(agent.carried_workspaces().is_empty());
}

#[tokio::test]
async fn unreadable_workspace_file_survives_new_saves_until_wipe() {
    use crate::wspersist::{FILE, load};
    use tabripple_core::{archive::QUARANTINE_DIR, vault::Vault};
    let (_fb, ctl, agent) = world().await;
    let path = agent.dir.join(FILE);
    let dir = agent.dir.join(QUARANTINE_DIR);
    let old = Vault::with_key(&[7; tabripple_core::vault::KEY_LEN]);
    let mut previous = agent.workspace_snapshot();
    previous.workspaces[0].name = "previous".into();
    assert!(old.write(&path, "workspaces", &serde_json::to_vec(&previous).unwrap()).unwrap());
    let original = std::fs::read(&path).unwrap();
    // 격리 폴더를 만들지 못하면 주기 저장과 종료 저장 모두 원본을 건드리지 않는다.
    assert!(agent.saved_profile_of("previous").is_err());
    std::fs::File::create_new(&dir).unwrap();
    assert_eq!(agent.restore_workspaces().await, 0);
    assert!(!agent.save_workspaces(), "periodic save replaced the unreadable original");
    assert!(!agent.save_workspaces_now());
    assert!(!agent.save_workspaces_for_quit(true, &[]).unwrap());
    assert!(std::fs::read(&path).unwrap() == original);
    std::fs::remove_file(&dir).unwrap();
    assert_eq!(agent.restore_workspaces().await, 0);
    assert!(agent.save_workspaces());
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).collect();
    assert_eq!(files.len(), 1);
    assert!(std::fs::read(&files[0]).unwrap() == original);
    assert_eq!(load(&old, &files[0]), Some(previous));
    assert_eq!(load(&ctl.vault(), &path).unwrap().workspaces[0].name, "research");
    agent.wipe_all().await;
    assert!(!dir.exists() && !path.exists());
    ctl.stop();
    let _ = std::fs::remove_dir_all(&agent.dir);
}

#[cfg(unix)]
#[tokio::test]
async fn wipe_reports_a_retained_file_in_both_settings_views_until_retry() {
    use crate::settings_page::{BASE, Request as PageRequest, SettingsSite};
    use crate::settings_strings::WIPE_DONE;
    use std::os::unix::fs::PermissionsExt;
    let (_fb, ctl, agent) = world().await;
    let site = SettingsSite::new(BASE, agent.clone());
    let card = || site.chrome_view()["cards"].as_array().unwrap().iter().find(|c| c["id"] == "wipe").unwrap().clone();
    let log = agent.dir.join("agent.log.1");
    for folder in [tabripple_core::archive::QUARANTINE_DIR, "copies/old"] {
        let dir = agent.dir.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("synthetic");
        std::fs::write(&file, b"old data").unwrap();
        std::fs::write(&log, b"old log").unwrap();
        let original = std::fs::metadata(&dir).unwrap().permissions();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        for blocked in [true, false] {
            site.chrome_act("wipe", vec![("confirm".into(), "yes".into())], None);
            let finished = until(3000, || card()["running"] == false).await;
            if blocked && dir.exists() {
                std::fs::set_permissions(&dir, original.clone()).unwrap();
            }
            assert!(finished && !log.exists(), "wipe stopped at {folder}");
            assert_eq!(file.exists(), blocked, "{folder}");
            let html = String::from_utf8(site.respond(&PageRequest { method: "GET", url: BASE, body: &[] }).body).unwrap();
            let view = card();
            let rows = view["rows"].as_array().unwrap();
            assert!(rows.iter().any(|r| r["kind"] == "wipe" && r["disabled"] == false));
            assert_eq!(html.contains(WIPE_DONE), !blocked);
            assert_eq!(rows.iter().any(|r| r["kind"] == "done"), !blocked);
            let warning = rows.iter().find(|r| r["kind"] == "warn");
            assert_eq!(warning.is_some(), blocked);
            if let Some(w) = warning {
                assert!(w["text"].as_str().is_some_and(|s| !s.is_empty() && html.contains(s)));
                assert!(w["until"].as_u64().unwrap() > util::now_ms());
            }
        }
    }
    ctl.stop();
    let _ = std::fs::remove_dir_all(&agent.dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wiping_during_quit_does_not_restore_an_already_closed_workspace_tab() {
    let (fb, ctl, agent) = world().await;
    agent.restore_workspaces().await;
    add_other(&fb, &ctl, &agent).await;
    agent.user_take_over(WS).unwrap();
    assert!(agent.save_workspaces_for_quit(true, &[]).unwrap());
    let path = agent.dir.join(crate::wspersist::FILE);
    assert_eq!(crate::wspersist::load(&ctl.vault(), &path).unwrap().workspaces.len(), 2);
    fb.destroyed("T1");
    assert!(until(3_000, || !ctl.list_tabs().iter().any(|t| t.id == "T1")).await);
    agent.wipe_all().await;
    assert!(agent.save_workspaces_for_quit(false, &["T1".into()]).unwrap());
    let saved = crate::wspersist::load(&ctl.vault(), &path).unwrap();
    assert_eq!(saved.workspaces.len(), 1, "quit restored wiped data");
    assert_eq!(saved.workspaces[0].name, "other");
    assert_eq!(saved.workspaces[0].tabs[0].url, "https://other.test/");
    assert!(ctl.list_tabs().iter().any(|t| t.id == "U1"));
}

/// 키를 못 받고 시작한 실행에서 끝내기 중에 키가 오면 저장하면서 열린 탭과 짝지은 옛 탭은 더 복원하지 않는다:
/// 끝내기를 취소한 뒤 사용자가 그 탭을 닫아도 다시 열리거나(되살아나) 파일에 되돌아오지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tab_matched_by_the_quit_save_is_not_reopened_after_cancel_and_close() {
    use crate::wspersist::{FILE, SavedWorkspace, SavedWorkspaces, load};
    use tabripple_core::session::SavedTab;
    use tabripple_core::vault::{KEY_LEN, KeyBytes, KeyError, KeyProvider, Unavailable, Vault, key_from};

    struct Key;
    impl KeyProvider for Key {
        fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
            Ok(key_from(&[9; KEY_LEN]))
        }
    }
    let vault = Vault::open(&Unavailable("denied"));
    let (fb, ctl, agent) = world_with(Some(vault.clone())).await;
    let path = agent.dir.join(FILE);
    let saved = SavedWorkspaces { workspaces: vec![SavedWorkspace { name: "research".into(), tabs: vec![SavedTab { url: "https://site.test/a".into(), ..Default::default() }], ..Default::default() }] };
    assert!(Vault::with_key(&[9; KEY_LEN]).write(&path, "workspaces", &serde_json::to_vec(&saved).unwrap()).unwrap());
    assert_eq!(agent.restore_workspaces().await, 0, "a keyless start read the file");
    assert!(!agent.save_workspaces_for_quit(true, &[]).unwrap());
    ctl.begin_quit();
    assert!(vault.retry(&Key));
    // 키가 끝내기 도중에 왔다: 옛 작업공간을 열지 않고, 열린 탭과 짝지어 저장한다
    assert_eq!(agent.restore_workspaces().await, 0);
    assert_eq!(load(&vault, &path).unwrap().workspaces[0].tabs.len(), 1);
    ctl.cancel_shutdown();
    fb.destroyed("T1");
    assert!(until(3_000, || !ctl.list_tabs().iter().any(|t| t.id == "T1")).await);
    assert_eq!(agent.restore_workspaces().await, 0);
    assert!(agent.carried_workspaces().is_empty(), "the closed tab was kept to be reopened: {:?}", agent.carried_workspaces());
    assert!(fb.calls("Target.createTarget").is_empty(), "the closed tab was opened again");
    agent.save_workspaces();
    let after = load(&vault, &path).unwrap();
    assert!(after.workspaces.iter().all(|w| w.tabs.is_empty()), "the closed tab returned to the file: {after:?}");
}

/// 반복된 종료 저장에서 이미 짝지은 열린 탭이 같은 주소의 다른 원본 탭까지 또 삼키지 않고, 원래 `keep=true`도 마지막 저장까지 남는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_quit_saves_preserve_duplicate_urls_and_matched_keep() {
    use crate::wspersist::{FILE, SavedWorkspace, SavedWorkspaces, load};
    use tabripple_core::session::SavedTab;
    use tabripple_core::vault::{KEY_LEN, KeyBytes, KeyError, KeyProvider, Unavailable, Vault, key_from};

    struct Key;
    impl KeyProvider for Key {
        fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
            Ok(key_from(&[10; KEY_LEN]))
        }
    }
    let vault = Vault::open(&Unavailable("denied"));
    let (_fb, ctl, agent) = world_with(Some(vault.clone())).await;
    let path = agent.dir.join(FILE);
    let saved = SavedWorkspaces {
        workspaces: vec![SavedWorkspace {
            name: "research".into(),
            tabs: vec![
                SavedTab { url: "https://site.test/a".into(), keep: true, ..Default::default() },
                SavedTab { url: "https://site.test/a".into(), keep: false, ..Default::default() },
            ],
            ..Default::default()
        }],
    };
    assert!(Vault::with_key(&[10; KEY_LEN]).write(&path, "workspaces", &serde_json::to_vec(&saved).unwrap()).unwrap());
    assert_eq!(agent.restore_workspaces().await, 0);
    ctl.begin_quit();
    assert!(vault.retry(&Key));
    assert_eq!(agent.restore_workspaces().await, 0);
    // 첫 종료 저장 뒤 마지막 종료 저장이 한 번 더 실행돼도 중복 주소 2건과 첫 탭의 keep=true가 모두 유지돼야 한다
    let _ = agent.save_workspaces_for_quit(true, &[]).unwrap();
    let _ = agent.save_workspaces_for_quit(false, &[]).unwrap();
    let after = load(&vault, &path).unwrap();
    assert_eq!(after.workspaces.len(), 1);
    assert_eq!(after.workspaces[0].tabs.len(), 2, "duplicate-URL tab was dropped: {after:?}");
    assert!(after.workspaces[0].tabs[0].keep, "matched keep=true was lost on the final quit save: {after:?}");
}

/// 사용자가 조종권을 쥔 작업공간의 탭은 앱을 끝낼 때 사용자 탭처럼 이탈 확인을 거친다(`Controller::closes_quietly_on_quit`). 돌려주면 다시 조용히 닫는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quitting_asks_about_a_workspace_only_while_the_user_holds_it() {
    let (_fb, ctl, agent) = world().await;
    assert!(ctl.closes_quietly_on_quit("T1"), "the agent's hidden workspace closes quietly");
    agent.user_take_over(WS).unwrap();
    assert!(!ctl.closes_quietly_on_quit("T1"), "held by the user: its leave prompt is left to the user");
    agent.user_return_control(WS).unwrap();
    assert!(ctl.closes_quietly_on_quit("T1"));
    agent.user_take_over(WS).unwrap();
    agent.user_stop(WS).unwrap();
    assert!(!ctl.closes_quietly_on_quit("T1"), "Stop must not discard the user's edits on quit");
    assert!(!ctl.closes_quietly_on_quit("U1"), "the user's own tab");
}

/// 탭을 주지 않은 명령은 조종권을 확인할 때 찾은 탭에서 실행된다: 확인과 실행 사이에 같은 세션의 다른 호출이 "지금 탭"을
/// 사용자가 조작하는 작업공간으로 옮겨도 그쪽에서 실행되지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tabless_command_runs_on_the_tab_its_gate_checked() {
    let (fb, ctl, agent) = world().await;
    add_other(&fb, &ctl, &agent).await;
    agent.user_take_over("ws-other").unwrap();
    let c = client("claude");
    // 찾은 탭을 박은 뒤 지금 탭이 바뀌어도 실행은 박은 탭에서 한다
    crate::agent::CLIENT
        .scope(Some(c.clone()), async {
            agent.state.lock().unwrap().set_current(&c.session, Some("research"), "T1");
            let pinned = agent.pin_tab("page.dialog", json!({})).expect("pinned");
            assert_eq!(pinned["tab"], "T1");
            agent.state.lock().unwrap().set_current(&c.session, Some("other"), "T2");
            let v = agent.dispatch("page.dialog", &pinned).await.expect("ran");
            assert_eq!(v["tab"], "T1", "the command moved to the tab the user holds");
        })
        .await;
    // 두 호출을 동시에: 하나는 탭 없이 페이지 명령, 하나는 지금 탭을 두 작업공간 사이로 옮긴다. 명령은 research(T1)에서 되거나 user_in_control로 거절될 뿐,
    // 사용자가 쥔 T2에서 실행되는 일은 없다
    agent.state.lock().unwrap().set_current(&c.session, Some("research"), "T1");
    for i in 0..150 {
        let (a, b) = (agent.clone(), agent.clone());
        let (c1, c2) = (c.clone(), c.clone());
        let flip = if i % 2 == 0 { "other" } else { "research" };
        let (r, _) = tokio::join!(
            tokio::spawn(async move { a.call_as(Some(c1), "page.dialog", json!({})).await }),
            tokio::spawn(async move { b.call_as(Some(c2), "workspace.create", json!({ "name": flip })).await }),
        );
        match r.unwrap() {
            Ok(v) => assert_eq!(v["tab"], "T1", "round {i}: ran on {v}"),
            Err(e) => assert_eq!(e.kind, Kind::UserInControl, "round {i}: {}", e.message),
        }
    }
}

/// 허락이 취소된 뒤에는, 그 전에 읽은 요청도 실행하지 않는다(실행 직전에 허락을 다시 본다).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_read_before_a_revocation_is_not_run() {
    let (_fb, _ctl, agent) = world().await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    let line = json!({ "jsonrpc": "2.0", "id": 9, "method": crate::control::HANDOFF, "params": { "workspace": "research", "message": "로그인해 주세요." } }).to_string();
    agent.revoke_clients(&c.id).expect("revoked");
    let reply = crate::server::dispatch_approved(&agent, line.as_bytes(), &c, None).await;
    assert_eq!((reply["id"].as_i64(), reply["error"]["data"]["kind"].as_str()), (Some(9), Some("denied")), "{reply}");
    assert_eq!(control_in_ui(&agent), Some(Control::Agent), "the revoked request did not run");
    // 허락이 있으면 실행한다
    agent.approve_client(&c, 2);
    let reply = crate::server::dispatch_approved(&agent, line.as_bytes(), &c, None).await;
    assert_eq!(reply["result"]["control"], "user", "{reply}");
}

type Prompt = (PromptId, Box<dyn FnOnce(Answer) + Send>);

struct PendingApproval {
    requests: tokio::sync::mpsc::UnboundedSender<Prompt>,
    dismissed: tokio::sync::mpsc::UnboundedSender<PromptId>,
}

impl crate::consent::Approver for PendingApproval {
    fn ask(&self, id: PromptId, _: Dialog, done: Box<dyn FnOnce(Answer) + Send>) {
        assert!(self.requests.send((id, done)).is_ok());
    }

    fn dismiss(&self, id: PromptId) {
        assert!(self.dismissed.send(id).is_ok());
    }
}

#[tokio::test]
async fn a_delayed_dismissal_cannot_answer_the_next_approval_prompt() {
    let (_, _, agent) = world().await;
    let (requests, mut shown) = tokio::sync::mpsc::unbounded_channel();
    let (dismissed, mut queued_dismissals) = tokio::sync::mpsc::unbounded_channel();
    agent.set_approver(Arc::new(PendingApproval { requests, dismissed }));
    let ask = || {
        let agent = agent.clone();
        let c = client("claude");
        tokio::spawn(async move { agent.ask_answer(&Request::Client { program: c.program, connector: c.connector }).await })
    };

    agent.set_prompt_timing(PromptTiming { timeout: Duration::from_millis(10), ..Default::default() });
    let a = ask();
    let (id_a, finish_a) = shown.recv().await.unwrap();
    assert_eq!(a.await.unwrap(), Answer::NoAnswer);

    agent.set_prompt_timing(PromptTiming::default());
    let b = ask();
    let (id_b, finish_b) = shown.recv().await.unwrap();
    // Deliver the queued UI dismissal only after B is shown.
    let dismiss = queued_dismissals.try_recv().unwrap();
    assert_eq!(dismiss, id_a);
    assert_ne!(dismiss, id_b);
    finish_a(Answer::NoAnswer);
    finish_b(Answer::Yes);
    assert_eq!(b.await.unwrap(), Answer::Yes);

    let c = ask();
    let (_, finish_c) = shown.recv().await.unwrap();
    finish_c(Answer::NoAnswer);
    assert_eq!(c.await.unwrap(), Answer::NoAnswer);
    assert!(queued_dismissals.try_recv().is_err(), "an already closed dialog is not dismissed again");
}

fn compact_request(op: &str, session: &str, budget: Duration, params: Value) -> String {
    format!("{}\n", json!({"id": 1, "method": crate::server::compact::METHOD, "params": params,
        "script": {"operation": op, "session": session, "budget_ns": budget.as_nanos() as u64}}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_approval_pauses_deadline_and_disconnect_withdraws_it() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (fb, _, agent) = world().await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    std::fs::write(agent.log_path().with_file_name("agent.json"), "{\"egress_lock_minutes\":5}").unwrap();
    agent.taint("test");
    let (asks, mut requested) = tokio::sync::mpsc::unbounded_channel();
    let (dismissed, mut dismissals) = tokio::sync::mpsc::unbounded_channel();
    agent.set_approver(Arc::new(PendingApproval { requests: asks, dismissed }));
    let (name, _) = crate::server::compact::script_workspace(&c, &[], None, "named.task", 0).unwrap();
    {
        let mut st = agent.state.lock().unwrap();
        let ws = st.workspaces.remove("research").unwrap();
        st.workspaces.insert(name.clone(), ws);
        agent.own(&mut st, "T1", Some(name));
    }
    let (mut peer, server) = tokio::net::UnixStream::pair().unwrap();
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c.clone()));
    let budget = Duration::from_millis(300);
    peer.write_all(compact_request("page.goto", "named.task", budget, json!({"tab": "T1", "url": "https://other.test/?q=demo"})).as_bytes()).await.unwrap();
    let (id, late) = tokio::time::timeout(Duration::from_secs(3), requested.recv()).await.unwrap().expect("egress asks");
    let mut reply = String::new();
    let mut peer = BufReader::new(peer);
    assert!(tokio::time::timeout(budget + Duration::from_millis(50), peer.read_line(&mut reply)).await.is_err(), "approval time is not a script timeout");
    assert!(fb.calls("Page.navigate").is_empty(), "no action has run");
    drop(peer);
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), dismissals.recv()).await.expect("approval withdrawn on disconnect"), Some(id));
    late(Answer::Yes);
    handled.await.unwrap();
    assert!(fb.calls("Page.navigate").is_empty(), "a late approval cannot start navigation");

    let (mut peer, server) = tokio::net::UnixStream::pair().unwrap();
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c));
    peer.write_all(compact_request("page.goto", "named.task", budget, json!({"tab": "T1", "url": "https://other.test/?q=demo"})).as_bytes()).await.unwrap();
    let (_, allow) = tokio::time::timeout(Duration::from_secs(3), requested.recv()).await.unwrap().expect("a new request can ask");
    tokio::time::sleep(budget + Duration::from_millis(50)).await;
    allow(Answer::Yes);
    let mut peer = BufReader::new(peer);
    tokio::time::timeout(Duration::from_secs(3), peer.read_line(&mut reply)).await.unwrap().unwrap();
    let res: Value = serde_json::from_str(&reply).unwrap();
    assert!(res["script_paused_ns"].as_u64().unwrap() > budget.as_nanos() as u64, "{res}");
    assert_eq!(fb.calls("Page.navigate").len(), 1, "approved action ran once");
    drop(peer);
    handled.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_shared_approval_outlives_the_first_connection_but_not_the_last() {
    use tokio::io::{AsyncWriteExt, BufReader};
    let (_, _, agent) = world().await;
    let (asks, mut requested) = tokio::sync::mpsc::unbounded_channel();
    let (dismissed, mut dismissals) = tokio::sync::mpsc::unbounded_channel();
    agent.set_approver(Arc::new(PendingApproval { requests: asks, dismissed }));
    let c = client("claude");
    let mut peers = Vec::new();
    for _ in 0..2 {
        let (peer, server) = tokio::net::UnixStream::pair().unwrap();
        let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c.clone()));
        let mut peer = BufReader::new(peer);
        peer.get_mut().write_all(compact_request("tabs.list", "mcp", Duration::from_secs(2), json!({})).as_bytes()).await.unwrap();
        assert_eq!(compact_reply(&mut peer).await["method"], crate::server::PAIRING_WAITING);
        peers.push((peer, handled));
    }
    let (_, allow) = tokio::time::timeout(Duration::from_secs(3), requested.recv()).await.unwrap().unwrap();
    let (first, first_task) = peers.remove(0);
    drop(first);
    first_task.await.unwrap();
    let (mut next, next_task) = peers.pop().unwrap();
    allow(Answer::Yes);
    let response = compact_reply(&mut next).await;
    assert!(response["result"]["tabs"].is_array(), "the still-connected waiter received the approval: {response}");
    assert!(requested.try_recv().is_err(), "both waiters used one prompt");
    assert!(tokio::time::timeout(Duration::from_millis(50), dismissals.recv()).await.is_err());
    drop(next);
    next_task.await.unwrap();

    let (peer, server) = tokio::net::UnixStream::pair().unwrap();
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, client("codex")));
    let mut peer = BufReader::new(peer);
    peer.get_mut().write_all(compact_request("tabs.list", "mcp", Duration::from_secs(2), json!({})).as_bytes()).await.unwrap();
    assert_eq!(compact_reply(&mut peer).await["method"], crate::server::PAIRING_WAITING);
    let (id, late) = tokio::time::timeout(Duration::from_secs(3), requested.recv()).await.unwrap().unwrap();
    drop(peer);
    handled.await.unwrap();
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), dismissals.recv()).await.expect("last disconnect dismisses the prompt"), Some(id));
    late(Answer::Yes);
    assert!(!agent.client_approved(&client("codex").key));
}

#[test]
fn compact_cli_scope_uses_the_agent_process_not_the_terminal() {
    use crate::pairing::{Proc, Signer, script_invoker};
    let process = |pid, ppid, path: &str| Proc { pid, ppid, path: path.to_owned(), signer: Signer::Other, args: Vec::new(), start: pid as u64 * 10 };
    let terminal = process(10, 1, "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal");
    let chain = |pid| vec![process(pid + 2, pid + 1, "/usr/local/bin/tabripple"), process(pid + 1, pid, "/bin/zsh"), process(pid, 10, "/opt/bin/claude"), terminal.clone()];
    let c = client("claude");
    let scope = |chain: &[Proc]| crate::server::compact::script_workspace(&c, chain, None, "cli", 0).unwrap().0;
    let left = chain(100);
    let right = chain(200);
    assert_eq!(script_invoker(&left).unwrap().pid, 100);
    assert_ne!(scope(&left), scope(&right));
    let mut second_command = left.clone();
    second_command[0].pid = 500;
    assert_eq!(scope(&left), scope(&second_command));
    let mut reused_pid = left.clone();
    reused_pid[2].start += 1;
    assert_ne!(scope(&left), scope(&reused_pid));
    assert!(script_invoker(&[process(22, 21, "/usr/local/bin/tabripple"), process(21, 10, "/bin/zsh"), terminal]).is_none());
}

#[test]
fn compact_cli_scope_survives_transparent_wrappers() {
    use crate::pairing::{Proc, Signer, identify};
    let process = |pid, ppid, path: &str, args: &[&str]| Proc {
        pid, ppid, path: path.to_owned(), signer: Signer::Other,
        args: args.iter().map(|s| (*s).to_owned()).collect(), start: pid as u64 * 10,
    };
    let agent = process(20, 10, "/opt/bin/claude", &["claude"]);
    let terminal = process(10, 1, "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal", &["Terminal"]);
    let scope = |chain: &[Proc]| {
        let id = identify(chain).unwrap();
        crate::server::compact::script_workspace(&id, chain, None, "cli", 0).unwrap().0
    };
    let direct = [process(31, 20, "/usr/local/bin/tabripple", &[]), agent.clone(), terminal.clone()];
    let mut parent = agent.clone();
    let mut wrapped = vec![terminal, agent];
    for (n, (path, args)) in [
        ("/bin/zsh", &["zsh"][..]), ("/opt/bin/gtimeout", &["gtimeout", "10"]), ("/opt/bin/timeout", &["timeout", "10"]),
        ("/usr/bin/perl5.34", &["perl", "-we", "system @ARGV", "tabripple"]), ("/usr/bin/env", &["env"]),
        ("/usr/bin/nice", &["nice"]), ("/usr/bin/xargs", &["xargs"]),
    ].into_iter().enumerate() {
        let wrapper = process(100 + n as i32, parent.pid, path, args);
        wrapped.push(wrapper.clone());
        let chain: Vec<_> = std::iter::once(process(500, wrapper.pid, "/usr/local/bin/tabripple", &[])).chain(wrapped.iter().rev().cloned()).collect();
        assert_eq!(scope(&direct), scope(&chain), "{path}");
        parent = wrapper;
    }
    let named_perl = [process(32, 21, "/usr/local/bin/tabripple", &[]), process(21, 20, "/usr/bin/perl", &["perl", "/opt/agent.pl"]), direct[1].clone()];
    assert_ne!(scope(&direct), scope(&named_perl), "a Perl script can itself be a distinct agent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_deadline_cancels_work_queued_inside_the_app() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (fb, _, agent) = world().await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    let (name, _) = crate::server::compact::script_workspace(&c, &[], None, "named.task", 0).unwrap();
    let held = agent.lock_tab(&format!("script-use:{name}")).await;
    let (mut peer, server) = tokio::net::UnixStream::pair().unwrap();
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c));
    peer.write_all(compact_request("tabs.open", "named.task", Duration::from_millis(80), json!({"url": "https://other.test/"})).as_bytes()).await.unwrap();
    let mut peer = BufReader::new(peer);
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(3), peer.read_line(&mut reply)).await.unwrap().unwrap();
    let res: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(res["error"]["data"]["kind"], "timeout", "{res}");
    drop(held);
    drop(peer);
    handled.await.unwrap();
    assert!(fb.calls("Page.navigate").is_empty() && fb.calls("Target.createTarget").is_empty());
}

/// 작업공간을 닫는 사이 그 탭이 연 팝업(장부에 오르기 전에 생겼다)도 함께 닫힌다: 연 탭이 사라지면 주인 없는 탭으로 남는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_popup_opened_during_workspace_close_is_closed_too() {
    let (fb, ctl, agent) = world().await;
    let f = fb.clone();
    fb.set_hook(move |r| {
        if r.method == "Target.closeTarget" {
            let id = r.params["targetId"].as_str().unwrap_or("");
            // 닫히기 직전에 팝업을 연다
            if id == "T1" {
                f.opened_by("P1", "https://site.test/popup", "popup", "T1");
            }
            f.destroyed(id);
        }
        None
    });
    agent.call_as(None, "workspace.close", json!({ "name": "research" })).await.expect("closed");
    assert!(until(3_000, || !ctl.list_tabs().iter().any(|t| t.id == "P1")).await, "the late popup was left open: {:?}", ctl.list_tabs().iter().map(|t| &t.id).collect::<Vec<_>>());
    assert!(ctl.list_tabs().iter().any(|t| t.id == "U1"), "the user's tab was closed");
}

/// 탭 하나 닫기는 탭이 정말 사라졌을 때만 닫았다고 답한다(남은 탭을 닫힌 것으로 알면 그 탭은 주인 없이 남는다).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_a_tab_that_stays_open_is_reported() {
    let (fb, ctl, agent) = world().await;
    // 브라우저가 닫기 요청을 받고도 탭을 닫지 않는다
    fb.set_hook(|_| None);
    let r = agent.call_as(None, "tabs.close", json!({ "tab": "T1" })).await;
    assert_eq!(r.as_ref().err().map(|e| e.kind), Some(Kind::Failed), "{r:?}");
    assert!(ctl.list_tabs().iter().any(|t| t.id == "T1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn url_guard_reports_failed_navigation_and_close_without_claiming_success() {
    use tabripple_core::fakebrowser::Reply;
    for case in ["navigation", "errorText", "close"] {
        let (fb, ctl, agent) = world().await;
        std::fs::write(agent.dir.join("agent.json"), r#"{"allow_local_urls":false}"#).unwrap();
        fb.set_hook(move |r| match r.method.as_str() {
            "Target.attachToTarget" if r.params["targetId"] == "P1" => Some(Reply::Err("not attached".into())),
            "Target.closeTarget" => Some(Reply::Err("close refused".into())),
            "Page.getNavigationHistory" => Some(Reply::Ok(json!({"currentIndex":0,"entries":[{"id":1,"url":"chrome://version/"}]}))),
            "Page.navigate" if case == "errorText" => Some(Reply::Ok(json!({"errorText":"net::ERR_ABORTED"}))),
            "Page.navigate" => Some(Reply::Err("navigation refused".into())),
            _ => None,
        });
        let id = if case == "close" {
            fb.created("P1", "about:blank", "Popup");
            assert!(until(2_000, || agent.view("P1").is_some()).await);
            assert!(ctl.session_of("P1").is_err());
            agent.own(&mut agent.state.lock().unwrap(), "P1", Some("research".into()));
            "P1"
        } else { "T1" };
        agent.enforce_url(id, "chrome://version/").await;
        let method = if case == "close" { "Target.closeTarget" } else { "Page.navigate" };
        assert_eq!(fb.calls(method).len(), 1);
        let list = agent.call("tabs.list", json!({})).await.unwrap();
        let tab = list["tabs"].as_array().unwrap().iter().find(|t| t["id"] == id).unwrap();
        let notice = tab["notice"][0].as_str().unwrap();
        assert!(notice.contains("failed") && !notice.contains("was sent back"), "{case}: {notice}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_url_check_does_not_block_the_next_one() {
    use tabripple_core::fakebrowser::Reply;
    let (fb, _ctl, agent) = world().await;
    std::fs::write(agent.dir.join("agent.json"), r#"{"allow_local_urls":false}"#).unwrap();
    fb.set_hook(|r| match r.method.as_str() {
        "Target.getTargetInfo" => Some(Reply::Ok(json!({"targetInfo":{"url":"chrome://version/"}}))),
        "Page.getNavigationHistory" => Some(Reply::Pending),
        _ => None,
    });
    let a = agent.clone();
    let checking = tokio::spawn(async move {
        a.under_control("research", async {
            a.enforce_now("T1").await;
            Ok(json!({}))
        }).await
    });
    assert!(until(2_000, || !fb.calls("Page.getNavigationHistory").is_empty()).await);
    tokio::time::timeout(Duration::from_secs(2), agent.enforce_url("T1", "chrome://version/")).await.unwrap();
    assert_eq!(fb.calls("Page.getNavigationHistory").len(), 1, "duplicate check while the first is in flight");
    agent.user_take_over(WS).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), checking).await.unwrap().unwrap();
    assert_eq!(result.unwrap_err().kind, Kind::UserInControl);
    assert!(fb.calls("Page.navigateToHistoryEntry").is_empty() && fb.calls("Page.navigate").is_empty());
    agent.user_return_control(WS).unwrap();
    fb.set_hook(|r| (r.method == "Page.getNavigationHistory").then(|| Reply::Ok(json!({
        "currentIndex":1, "entries":[{"id":7,"url":"https://site.test/a"},{"id":8,"url":"chrome://version/"}]
    }))));
    agent.enforce_url("T1", "chrome://version/").await;
    let moves = fb.calls("Page.navigateToHistoryEntry");
    assert_eq!(moves.len(), 1, "the next policy check did not send the tab back");
    assert_eq!(moves[0].params["entryId"], 7);
    assert_eq!(agent.state.lock().unwrap().notices["T1"].len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn url_guard_leaves_a_tab_taken_during_history_lookup_alone() {
    use tabripple_core::fakebrowser::Reply;
    const BLOCKED: &str = "chrome://settings/";
    for back in [true, false] {
        let (fb, ctl, agent) = world().await;
        std::fs::write(agent.dir.join("agent.json"), r#"{"allow_local_urls":false}"#).unwrap();
        fb.set_hook(|r| (r.method == "Page.getNavigationHistory").then_some(Reply::Pending));
        let a = agent.clone();
        let checking = tokio::spawn(async move { a.enforce_url("T1", BLOCKED).await });
        assert!(until(2_000, || !fb.calls("Page.getNavigationHistory").is_empty()).await);
        let request = fb.calls("Page.getNavigationHistory").last().unwrap().id;
        assert!(agent.user_moved_tab_out("T1"));
        let mut entries = vec![json!({"id":2,"url":BLOCKED})];
        if back {
            entries.insert(0, json!({"id":1,"url":"https://site.test/a"}));
        }
        fb.complete(request, Reply::Ok(json!({"currentIndex":entries.len()-1,"entries":entries})));
        tokio::time::timeout(Duration::from_secs(2), checking).await.unwrap().unwrap();
        assert!(fb.calls("Page.navigateToHistoryEntry").is_empty(), "sent a user tab back");
        assert!(fb.calls("Page.navigate").is_empty(), "replaced a user tab with a blank page");
        assert!(ctl.session_of("T1").is_ok() && fb.calls("Target.closeTarget").is_empty());
        let st = agent.state.lock().unwrap();
        assert!(!st.enforcing.contains("T1") && !st.notices.contains_key("T1"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_one_workspace_tab_checks_its_window_before_erasing_history() {
    for moved in [true, false] {
        let (fb, ctl, agent) = world().await;
        let host = Arc::new(SlowHost::default());
        *host.windows.lock().unwrap() = moved.then(|| vec!["T1".into()]);
        agent.set_tab_host(host.clone());
        let result = agent.call("tabs.close", json!({"tab":"T1"})).await;
        assert!(fb.calls("Target.closeTarget").is_empty(), "closed without confirming ownership: {result:?}");
        assert!(fb.calls("Page.navigate").is_empty() && fb.calls("Page.resetNavigationHistory").is_empty());
        assert!(result.is_err() && ctl.session_of("T1").is_ok());
        assert_eq!(agent.is_taken_tab("T1"), moved);
        assert_eq!(agent.is_agent_tab("T1"), !moved);
        if !moved {
            *host.windows.lock().unwrap() = Some(vec![]);
            let result = agent.call("tabs.close", json!({"tab":"T1"})).await.unwrap();
            assert_eq!(result["closed"], "T1");
            assert!(ctl.session_of("T1").is_err());
        }
    }
}

type SiblingReply = Box<dyn FnOnce(Result<String, String>) + Send>;
#[derive(Default)]
struct SlowHost {
    pending: std::sync::Mutex<Option<SiblingReply>>,
    windows: std::sync::Mutex<Option<Vec<String>>>,
    late_close: std::sync::Mutex<Option<(String, bool)>>,
}
impl crate::agent::TabHost for SlowHost {
    fn close_unused_sibling(&self, target: String, permit: Box<dyn FnOnce(Option<&str>) -> bool + Send>) {
        let hidden_owner = self.windows.lock().unwrap().as_ref().filter(|user| !user.contains(&target)).map(|_| WS);
        *self.late_close.lock().unwrap() = Some((target, permit(hidden_owner)));
    }
    fn new_tab_beside(&self, _opener: &str, done: SiblingReply) {
        *self.pending.lock().unwrap() = Some(done);
    }
    fn tabs_in_user_windows(&self, _: Vec<String>, done: Box<dyn FnOnce(Vec<String>) + Send>) {
        if let Some(ids) = self.windows.lock().unwrap().clone() {
            done(ids);
        }
    }
    fn reserve_hidden_window(&self, _: &str, _: &str) -> Option<crate::agent::HiddenReservation> {
        None
    }
    fn finish_hidden_window(&self, _: u64) -> bool {
        false
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_waits_for_confirmed_window_ownership_before_closing_tabs() {
    let (fb, ctl, agent) = world().await;
    let host = Arc::new(SlowHost::default());
    agent.set_tab_host(host.clone());
    let first = agent.user_end_workspace(WS).await;
    assert!(fb.calls("Target.closeTarget").is_empty(), "closed a tab without a window lookup: {first:?}");
    assert!(first.is_err());
    *host.windows.lock().unwrap() = Some(vec!["T1".into()]);
    let result = agent.user_end_workspace(WS).await.unwrap();
    assert_eq!(result["kept_user_tabs"], 1);
    assert!(agent.is_taken_tab("T1"));
    assert!(ctl.list_tabs().iter().any(|t| t.id == "T1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sibling_moved_before_registration_is_not_navigated_or_claimed() {
    for (link, confirmed) in [(false, true), (false, false), (true, true), (true, false)] {
        let (fb, ctl, agent) = world().await;
        let host = Arc::new(SlowHost::default());
        *host.windows.lock().unwrap() = confirmed.then(|| vec!["L1".into()]);
        agent.set_tab_host(host.clone());
        let a = agent.clone();
        let opening = tokio::spawn(async move {
            let url = "https://site.test/never";
            if link {
                a.open_link("T1", Some("research".into()), url, "", crate::LinkTarget::BackgroundTab).await.map(|_| ())
            } else {
                a.call("tabs.open", json!({"workspace":"research", "url":url, "timeout_ms":200})).await.map(|_| ())
            }
        });
        assert!(until(3_000, || host.pending.lock().unwrap().is_some()).await);
        fb.created("L1", "about:blank", "");
        let done = host.pending.lock().unwrap().take().unwrap();
        done(Ok("L1".into()));
        let result = tokio::time::timeout(Duration::from_secs(4), opening).await.unwrap().unwrap();
        assert!(fb.calls("Page.navigate").is_empty(), "navigated a tab in the user's window");
        assert!(result.is_err() && !agent.is_agent_tab("L1"));
        assert_eq!(agent.is_taken_tab("L1"), confirmed);
        assert_eq!(agent.workspace_tabs("research"), ["T1"]);
        assert!(ctl.list_tabs().iter().any(|t| t.id == "L1"));
        assert!(fb.calls("Target.closeTarget").is_empty() && fb.calls("Page.close").is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn takeover_during_sibling_creation_keeps_the_tab_until_user_end() {
    let (fb, ctl, agent) = world().await;
    let host = Arc::new(SlowHost { windows: std::sync::Mutex::new(Some(vec![])), ..Default::default() });
    agent.set_tab_host(host.clone());
    let a = agent.clone();
    let opening = tokio::spawn(async move {
        a.call("tabs.open", json!({"workspace":"research", "url":"https://site.test/never"})).await
    });
    assert!(until(3_000, || host.pending.lock().unwrap().is_some()).await);
    agent.user_take_over(WS).unwrap();
    assert_eq!(opening.await.unwrap().unwrap_err().kind, Kind::UserInControl);
    let mut ending = std::pin::pin!(agent.user_end_workspace(WS));
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut ending).await.is_err());
    assert!(fb.calls("Page.close").is_empty());
    fb.created("L1", "about:blank", "");
    let done = host.pending.lock().unwrap().take().unwrap();
    done(Ok("L1".into()));
    assert!(until(3_000, || agent.workspace_tabs("research").iter().any(|t| t == "L1")).await, "late tab orphaned");
    assert!(fb.calls("Page.navigate").iter().all(|r| r.params["url"] != "https://site.test/never"));
    assert!(fb.calls("Target.closeTarget").is_empty());
    assert_eq!(ending.await.unwrap()["closed_tabs"], 2);
    assert!(until(3_000, || !ctl.list_tabs().iter().any(|t| t.id == "L1")).await);
    assert!(ctl.list_tabs().iter().any(|t| t.id == "U1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_sibling_in_a_user_window_is_never_navigated_or_closed() {
    let (fb, ctl, agent) = world().await;
    let host = Arc::new(SlowHost { windows: std::sync::Mutex::new(Some(vec!["L1".into()])), ..Default::default() });
    agent.set_tab_host(host.clone());
    assert_eq!(agent.open_sibling("T1").await.unwrap(), None);
    fb.created("L1", "about:blank", "");
    assert!(until(2_000, || ctl.session_of("L1").is_ok()).await);
    let done = host.pending.lock().unwrap().take().unwrap();
    done(Ok("L1".into()));
    assert!(until(2_000, || host.late_close.lock().unwrap().is_some()).await);
    assert_eq!(*host.late_close.lock().unwrap(), Some(("L1".into(), false)));
    assert!(fb.calls("Target.closeTarget").is_empty(), "closed a tab in a user window");
    assert!(fb.calls("Page.navigate").is_empty() && fb.calls("Page.close").is_empty());
    assert!(ctl.list_tabs().iter().any(|t| t.id == "L1"));
}

/// 시간 초과 후에도 원래 작업공간의 조종권이 에이전트에게 있을 때만 닫기를 허용한다.
/// 잠금 경합도 닫기를 거부하는 사유다. 여기서는 생성 이벤트와 즉시 실행하는 SlowHost의
/// 승인 검사를 같은 스레드에서 처리해 조종권 차이만 비교한다.
#[tokio::test]
async fn a_late_sibling_can_only_be_closed_while_the_agent_still_has_control() {
    for takeover in [false, true] {
        let (fb, ctl, agent) = world().await;
        let host = Arc::new(SlowHost { windows: std::sync::Mutex::new(Some(vec![])), ..Default::default() });
        agent.set_tab_host(host.clone());
        assert_eq!(agent.open_sibling("T1").await.unwrap(), None);
        if takeover { agent.user_take_over(WS).unwrap(); }
        fb.created("L1", "about:blank", "");
        assert!(until(2_000, || ctl.session_of("L1").is_ok()).await);
        let done = host.pending.lock().unwrap().take().unwrap();
        done(Ok("L1".into()));
        assert!(until(3_000, || host.late_close.lock().unwrap().is_some()).await);
        assert_eq!(*host.late_close.lock().unwrap(), Some(("L1".into(), !takeover)));
        assert!(fb.calls("Page.navigate").is_empty());
    }
}

/// 페이지 명령이 만든 요소 핸들은 명령이 오류로 끝나도, 취소돼도 그 묶음째 놓인다(묶음 없이 만들면 문서가 사라질 때까지 페이지에 남는다).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn element_handles_are_released_on_error_and_cancellation() {
    use crate::cdpx::{object_of, with_objects};
    let (fb, ctl, _agent) = world().await;
    let s = ctl.session_of("T1").unwrap();
    let cdp = ctl.cdp().clone();
    let failed: Result<(), ()> = with_objects(&cdp, async {
        let _ = object_of(&cdp, &s, 7).await;
        Err(())
    })
    .await;
    assert!(failed.is_err());
    let (c, s2) = (cdp.clone(), s.clone());
    let cancelled = tokio::spawn(async move {
        with_objects(&c, async {
            let _ = object_of(&c, &s2, 8).await;
            std::future::pending::<()>().await
        })
        .await
    });
    assert!(until(3_000, || fb.calls("DOM.resolveNode").len() == 2).await);
    cancelled.abort();
    let groups: Vec<Value> = fb.calls("DOM.resolveNode").iter().map(|r| r.params["objectGroup"].clone()).collect();
    assert!(groups.iter().all(Value::is_string) && groups[0] != groups[1], "each command gets its own group: {groups:?}");
    let released = || fb.calls("Runtime.releaseObjectGroup").iter().filter(|r| r.session.as_deref() == Some(s.as_str())).map(|r| r.params["objectGroup"].clone()).collect::<Vec<_>>();
    assert!(until(3_000, || groups.iter().all(|g| released().contains(g))).await, "released {:?} of {groups:?}", released());
}

/// `cli` 스크립트 작업공간은 연결이 끝나도 남는다. 그 작업공간을 쓰던 에이전트 프로세스가 끝나면(다시 이어 쓸 수 없다) 20분을 기다리지 않고 닫는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_workspace_closes_when_its_agent_process_ends() {
    let (fb, _, agent) = world().await;
    let mut owner = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
    let pid = owner.id() as i32;
    let start = crate::pairing::inspect(pid).expect("the owner process").start;
    let name = format!("{}cli-owner", crate::agent::SCRIPT_PREFIX);
    move_research_to(&agent, &name);
    agent.state.lock().unwrap().script_owners.insert(name.clone(), (pid, start));
    // 프로세스가 살아 있는 동안은 남는다
    tokio::time::sleep(Duration::from_secs(16)).await;
    assert!(agent.state.lock().unwrap().workspaces.contains_key(&name), "closed while its agent process was alive");
    owner.kill().unwrap();
    owner.wait().unwrap();
    assert!(until(20_000, || !agent.state.lock().unwrap().workspaces.contains_key(&name)).await, "the workspace outlived its agent process");
    assert!(fb.calls("Target.closeTarget").iter().any(|c| c.params["targetId"] == "T1"), "its tab was not closed");
}

/// 주인으로 적힌 프로세스(감싸는 실행기일 수 있다)가 끝나도, 그 `cli` 작업공간을 쓰는 연결이 열려 있거나 15초 안에 썼으면 닫지 않는다.
/// 결함이던 경우: 실행기만 끝나고 연결은 그대로 쓰는 중인 작업공간을 다음 정리 때 닫았다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_workspace_still_in_use_outlives_its_launcher() {
    let (_fb, _, agent) = world().await;
    let mut owner = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
    let pid = owner.id() as i32;
    let start = crate::pairing::inspect(pid).expect("the owner process").start;
    owner.kill().unwrap();
    owner.wait().unwrap();
    let name = format!("{}cli-in-use", crate::agent::SCRIPT_PREFIX);
    move_research_to(&agent, &name);
    agent.state.lock().unwrap().script_owners.insert(name.clone(), (pid, start));
    let conn = agent.script_connection(&name);
    assert!(!agent.state.lock().unwrap().script_owner_gone(&name), "closed while a connection still uses it");
    drop(conn);
    agent.state.lock().unwrap().script_touched.insert(name.clone(), Instant::now());
    assert!(!agent.state.lock().unwrap().script_owner_gone(&name), "closed right after its last request");
    agent.state.lock().unwrap().script_touched.insert(name.clone(), Instant::now() - Duration::from_secs(16));
    assert!(agent.state.lock().unwrap().script_owner_gone(&name), "an unused workspace of an ended process stays");
}

fn move_research_to(agent: &Agent, name: &str) {
    let mut st = agent.state.lock().unwrap();
    let ws = st.workspaces.remove("research").unwrap();
    st.workspaces.insert(name.into(), ws);
    agent.own(&mut st, "T1", Some(name.into()));
}

async fn compact_reply(peer: &mut tokio::io::BufReader<tokio::net::UnixStream>) -> Value {
    use tokio::io::AsyncBufReadExt;
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(3), peer.read_line(&mut line)).await.expect("compact response deadline").unwrap();
    serde_json::from_str(&line).expect("compact JSON response")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_private_eof_releases_only_unattended_work_and_end_clears_tracking() {
    use tokio::io::{AsyncWriteExt, BufReader};
    for (session, held) in [("mcp", false), ("one-shot", false), ("mcp", true), ("one-shot", true)] {
        let (_fb, ctl, agent) = world().await;
        let c = client("claude");
        agent.approve_client(&c, 1);
        let (peer, server) = tokio::net::UnixStream::pair().unwrap();
        let mut peer = BufReader::new(peer);
        let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c));
        let list = compact_request("tabs.list", session, Duration::from_secs(3), json!({}));
        peer.get_mut().write_all(list.as_bytes()).await.unwrap();
        assert!(compact_reply(&mut peer).await["error"].is_null());
        let name = agent.state.lock().unwrap().script_conns.keys().next().unwrap().clone();
        move_research_to(&agent, &name);
        peer.get_mut().write_all(list.as_bytes()).await.unwrap();
        assert_eq!(compact_reply(&mut peer).await["result"]["tabs"][0]["id"], "T1");
        if held {
            let handoff = compact_request(crate::control::HANDOFF, session, Duration::from_secs(3), json!({"message":"Review"}));
            peer.get_mut().write_all(handoff.as_bytes()).await.unwrap();
            let reply = compact_reply(&mut peer).await;
            assert!(reply["error"].is_null(), "{reply}");
            if session == "mcp" { agent.user_stop(WS).unwrap(); }
        }
        drop(peer);
        tokio::time::timeout(Duration::from_secs(5), handled).await.unwrap().unwrap();
        assert_eq!(ctl.list_tabs().iter().any(|t| t.id == "T1"), held);
        if held {
            assert!(control_in_ui(&agent).unwrap().user_held());
            assert!(agent.state.lock().unwrap().script_touched.contains_key(&name));
            agent.user_end_workspace(WS).await.unwrap();
        }
        assert!(ctl.list_tabs().iter().any(|t| t.id == "U1"));
        let st = agent.state.lock().unwrap();
        assert!(!st.workspaces.contains_key(&name) && !st.script_touched.contains_key(&name) && !st.script_conns.contains_key(&name));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_named_workspace_survives_disconnect_until_explicit_finish() {
    use tokio::io::{AsyncWriteExt, BufReader};
    let (fb, ctl, agent) = world().await;
    add_other(&fb, &ctl, &agent).await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    let (name, _) = crate::server::compact::script_workspace(&c, &[], None, "named.task", 0).unwrap();
    move_research_to(&agent, &name);
    let mut peers = Vec::new();
    for _ in 0..2 {
        let (peer, server) = tokio::net::UnixStream::pair().unwrap();
        let mut peer = BufReader::new(peer);
        let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c.clone()));
        peer.get_mut().write_all(compact_request("tabs.list", "named.task", Duration::from_secs(3), json!({})).as_bytes()).await.unwrap();
        assert_eq!(compact_reply(&mut peer).await["result"]["tabs"][0]["id"], "T1");
        peers.push((peer, handled));
    }
    let (first, handled) = peers.pop().unwrap();
    drop(first);
    handled.await.unwrap();
    assert_eq!(agent.state.lock().unwrap().script_conns[&name], 1);
    let (mut last, handled) = peers.pop().unwrap();
    last.get_mut().write_all(compact_request("workspace.close", "named.task", Duration::from_secs(3), json!({})).as_bytes()).await.unwrap();
    let reply = compact_reply(&mut last).await;
    assert_eq!(reply["result"]["closed_tabs"], 1, "{reply}");
    assert_eq!(reply["result"]["kept_user_tabs"], 0);
    assert!(ctl.list_tabs().iter().any(|t| t.id == "U1"));
    assert_eq!(agent.workspace_of_tab("T2").as_deref(), Some("other"));
    assert_eq!(agent.ui_snapshot().ended, [WS]);
    assert!(!agent.state.lock().unwrap().script_touched.contains_key(&name));
    drop(last);
    handled.await.unwrap();
}

#[tokio::test]
async fn compact_return_after_a_long_handoff_restarts_only_its_own_idle_clock() {
    use tokio::io::{AsyncWriteExt, BufReader};
    let (fb, ctl, agent) = world().await;
    add_other(&fb, &ctl, &agent).await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    let name = |session| crate::server::compact::script_workspace(&c, &[], None, session, 0).unwrap().0;
    let (a, b) = (name("named.a"), name("named.b"));
    move_research_to(&agent, &a);
    {
        let mut st = agent.state.lock().unwrap();
        let other = st.workspaces.remove("other").unwrap();
        st.workspaces.insert(b.clone(), other);
        agent.own(&mut st, "T2", Some(b.clone()));
    }
    let mut peers = Vec::new();
    for (session, op, params) in [
        ("named.a", crate::control::HANDOFF, json!({"message":"Review"})),
        ("named.b", "tabs.list", json!({})),
    ] {
        let (peer, server) = tokio::net::UnixStream::pair().unwrap();
        let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c.clone()));
        let mut peer = BufReader::new(peer);
        peer.get_mut().write_all(compact_request(op, session, Duration::from_secs(3), params).as_bytes()).await.unwrap();
        let reply = compact_reply(&mut peer).await;
        assert!(reply["error"].is_null(), "{reply}");
        peers.push((peer, handled));
    }
    // Neither script polls during the handoff. Only B was actually idle.
    let old = Instant::now() - Duration::from_secs(21 * 60);
    {
        let mut st = agent.state.lock().unwrap();
        for key in [&a, &b] { *st.script_touched.get_mut(key).unwrap() = old; }
    }
    let returned_at = Instant::now();
    agent.user_return_control(WS).unwrap();
    assert!(until(20_000, || agent.ui_snapshot().ended.iter().any(|id| id == "ws-other")).await, "idle sweep ran");
    assert_eq!(agent.ui_snapshot().ended, ["ws-other"], "the returned task must survive the sweep");
    // The sweep may visit B first. Check A before the next request can refresh it.
    assert!(agent.state.lock().unwrap().script_touched.get(&a).is_some_and(|t| *t >= returned_at));
    assert!(ctl.list_tabs().iter().any(|t| t.id == "U1"));
    let first = &mut peers[0].0;
    first.get_mut().write_all(compact_request("page.current", "named.a", Duration::from_secs(3), json!({})).as_bytes()).await.unwrap();
    let reply = compact_reply(first).await;
    assert_eq!(reply["result"]["tab"], "T1", "{reply}");
    assert_eq!(reply["result"]["notice"], json!([crate::control::RETURNED_NOTICE]));
    for (peer, handled) in peers {
        drop(peer);
        handled.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_interrupted_first_open_is_tracked_for_cleanup() {
    use tabripple_core::fakebrowser::Reply;
    use tokio::io::AsyncWriteExt;
    let (fb, ctl, agent) = world().await;
    let browser = fb.clone();
    fb.set_hook(move |r| match r.method.as_str() {
        "Target.createTarget" => {
            browser.created("FIRST", "about:blank", "");
            browser.set_window("FIRST", 3);
            Some(Reply::Ok(json!({"targetId": "FIRST"})))
        }
        "Target.closeTarget" => {
            browser.destroyed(r.params["targetId"].as_str().unwrap());
            None
        }
        _ => None,
    });
    let c = client("claude");
    agent.approve_client(&c, 1);
    let (mut peer, server) = tokio::net::UnixStream::pair().unwrap();
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c));
    peer.write_all(compact_request("tabs.open", "mcp", Duration::from_secs(20), json!({"url": "https://site.test/new"})).as_bytes()).await.unwrap();
    assert!(until(5_000, || !fb.calls("Page.navigate").is_empty()).await, "first open is waiting on navigation");
    let name = agent.workspace_of_tab("FIRST").unwrap();
    assert!(agent.state.lock().unwrap().script_touched.contains_key(&name), "the idle reaper sees the workspace before open replies");
    drop(peer);
    tokio::time::timeout(Duration::from_secs(5), handled).await.unwrap().unwrap();
    assert!(ctl.list_tabs().iter().all(|t| t.id != "FIRST"), "EOF closed the interrupted first tab");
    assert!(!agent.state.lock().unwrap().script_touched.contains_key(&name));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_interrupted_replacement_open_restores_idle_tracking_after_prune() {
    use tabripple_core::fakebrowser::Reply;
    use tokio::io::AsyncWriteExt;
    let (fb, _, agent) = world().await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    let (name, _) = crate::server::compact::script_workspace(&c, &[], None, "named.task", 0).unwrap();
    move_research_to(&agent, &name);
    fb.set_hook(|r| match r.method.as_str() {
        "Runtime.evaluate" if r.params["expression"].as_str().is_some_and(|expr| expr.contains("window.open")) => Some(Reply::Err("popup blocked".into())),
        "Target.createTarget" => Some(Reply::Pending),
        _ => None,
    });
    let (mut peer, server) = tokio::net::UnixStream::pair().unwrap();
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c));
    peer.write_all(compact_request("tabs.open", "named.task", Duration::from_secs(20), json!({"url": "https://site.test/new"})).as_bytes()).await.unwrap();
    assert!(until(3_000, || !fb.calls("Target.createTarget").is_empty()).await);
    assert!(agent.state.lock().unwrap().script_touched.contains_key(&name));
    fb.destroyed("T1");
    assert!(until(8_000, || {
        agent.prune();
        !agent.state.lock().unwrap().script_touched.contains_key(&name)
    }).await, "the last old tab was pruned before creation replied");
    fb.created("NEXT", "about:blank", "");
    fb.set_window("NEXT", 3);
    fb.complete(fb.calls("Target.createTarget")[0].id, Reply::Ok(json!({"targetId": "NEXT"})));
    assert!(until(5_000, || !fb.calls("Page.navigate").is_empty()).await);
    drop(peer);
    tokio::time::timeout(Duration::from_secs(5), handled).await.unwrap().unwrap();
    assert_eq!(agent.workspace_tabs(&name), ["NEXT"]);
    let st = agent.state.lock().unwrap();
    assert!(st.workspaces.contains_key(&name) && st.script_touched.contains_key(&name), "the named replacement must remain eligible for idle cleanup after EOF");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_open_queued_on_creation_does_not_outlive_its_caller_or_workspace() {
    use tokio::io::{AsyncWriteExt, BufReader};
    for disconnect in [true, false] {
        let (fb, _, agent) = world().await;
        let c = client("claude");
        agent.approve_client(&c, 1);
        let (name, _) = crate::server::compact::script_workspace(&c, &[], None, "named.task", 0).unwrap();
        move_research_to(&agent, &name);
        let held = agent.lock_creation(&name).await;
        let mut ending = std::pin::pin!(agent.user_end_workspace(WS));
        if !disconnect {
            // Queue End first, but hold the lock until the socket has targeted the old instance.
            std::future::poll_fn(|cx| {
                assert!(ending.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            }).await;
        }
        let (peer, server) = tokio::net::UnixStream::pair().unwrap();
        let mut peer = BufReader::new(peer);
        let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c));
        peer.get_mut().write_all(compact_request("tabs.open", "named.task", Duration::from_secs(15), json!({"url": "https://site.test/new"})).as_bytes()).await.unwrap();
        let expected = if disconnect { 1 } else { 2 };
        assert!(until(3_000, || agent.running.snapshot().get(&Some(name.clone())) == Some(&expected)).await, "the open has entered dispatch while creation is locked");
        if disconnect {
            drop(peer);
            tokio::time::timeout(Duration::from_secs(3), handled).await.expect("EOF cancels without waiting for the creation lock").unwrap();
            drop(held);
            ending.await.unwrap();
        } else {
            drop(held);
            ending.await.unwrap();
            let reply = compact_reply(&mut peer).await;
            assert_eq!(reply["error"]["data"]["kind"], "not_found", "{reply}");
            drop(peer);
            handled.await.unwrap();
        }
        assert!(fb.calls("Target.createTarget").is_empty());
        assert!(fb.calls("Page.navigate").iter().all(|r| r.params["url"] != "https://site.test/new"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_an_isolated_workspace_requires_a_page_list_before_disposal() {
    use tabripple_core::fakebrowser::Reply;
    let (fb, ctl, agent) = world().await;
    fb.created("L1", "https://site.test/draft", "Draft");
    assert!(until(2_000, || ctl.session_of("L1").is_ok()).await);
    {
        let mut st = agent.state.lock().unwrap();
        st.contexts.insert("research".into(), crate::agent::WsContext { id: "ISOLATED".into(), logins: Default::default(), profile: None });
        agent.own(&mut st, "L1", Some("research".into()));
    }
    assert!(agent.user_moved_tab_out("L1"));
    let browser = fb.clone();
    fb.set_hook(move |r| match r.method.as_str() {
        "Target.closeTarget" => {
            browser.destroyed(r.params["targetId"].as_str().unwrap());
            None
        }
        "Target.getTargets" if r.params == json!({}) => Some(Reply::Err("target list unavailable".into())),
        _ => None,
    });
    let result = agent.call("workspace.close", json!({"name":"research"})).await.unwrap();
    assert_eq!(result["closed_tabs"], 1);
    assert!(fb.calls("Target.disposeBrowserContext").is_empty(), "disposed without a page list: {result}");
    assert_eq!(result["context_disposed"], false);
    assert!(agent.is_taken_tab("L1") && ctl.session_of("L1").is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_finish_disposes_the_context_after_its_reply_deadline() {
    use tabripple_core::fakebrowser::Reply;
    use tokio::io::{AsyncWriteExt, BufReader};
    let (fb, ctl, agent) = world().await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    let (name, _) = crate::server::compact::script_workspace(&c, &[], None, "named.task", 0).unwrap();
    move_research_to(&agent, &name);
    agent.state.lock().unwrap().contexts.insert(name.clone(), crate::agent::WsContext { id: "ISOLATED".into(), logins: Default::default(), profile: None });
    let (checks, mut checking) = tokio::sync::mpsc::unbounded_channel();
    let browser = fb.clone();
    fb.set_hook(move |r| match r.method.as_str() {
        "Target.closeTarget" => {
            browser.destroyed(r.params["targetId"].as_str().unwrap());
            None
        }
        "Target.getTargets" if r.params == json!({}) => {
            let _ = checks.send(r.id);
            Some(Reply::Pending)
        }
        _ => None,
    });
    let (peer, server) = tokio::net::UnixStream::pair().unwrap();
    let mut peer = BufReader::new(peer);
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c));
    peer.get_mut().write_all(compact_request("workspace.close", "named.task", Duration::from_secs(1), json!({})).as_bytes()).await.unwrap();
    let check = tokio::time::timeout(Duration::from_secs(2), checking.recv()).await.unwrap().unwrap();
    assert!(ctl.list_tabs().iter().all(|t| t.id != "T1"), "finish already closed its tabs");
    assert!(!agent.state.lock().unwrap().contexts.contains_key(&name));
    assert_eq!(compact_reply(&mut peer).await["error"]["data"]["kind"], "timeout");
    drop(peer);
    handled.await.unwrap();
    fb.complete(check, Reply::Ok(json!({"targetInfos": []})));
    assert!(until(2_000, || fb.calls("Target.disposeBrowserContext").iter().any(|r| r.params["browserContextId"] == "ISOLATED")).await,
        "the server must dispose the isolated context after the finish request is gone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_eval_replies_at_its_deadline_without_waiting_for_the_page_promise() {
    use tabripple_core::fakebrowser::Reply;
    use tokio::io::{AsyncWriteExt, BufReader};
    let (fb, _, agent) = world().await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    let (name, _) = crate::server::compact::script_workspace(&c, &[], None, "named.task", 0).unwrap();
    move_research_to(&agent, &name);
    fb.set_hook(|r| (r.method == "Runtime.evaluate" && r.params["awaitPromise"] == true).then_some(Reply::Pending));
    let (peer, server) = tokio::net::UnixStream::pair().unwrap();
    let mut peer = BufReader::new(peer);
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, c));
    peer.get_mut().write_all(compact_request("page.eval", "named.task", Duration::from_millis(250), json!({"tab":"T1", "expression":"new Promise(() => {})"})).as_bytes()).await.unwrap();
    assert_eq!(compact_reply(&mut peer).await["error"]["data"]["kind"], "timeout");
    assert!(fb.calls("Runtime.evaluate").iter().any(|r| r.params["awaitPromise"] == true), "eval reached the browser");
    peer.get_mut().write_all(compact_request("tabs.list", "named.task", Duration::from_secs(1), json!({})).as_bytes()).await.unwrap();
    assert_eq!(compact_reply(&mut peer).await["result"]["tabs"][0]["id"], "T1");
    drop(peer);
    handled.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compact_socket_cannot_close_or_resolve_another_programs_pages() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_fb, _, agent) = world().await;
    let (a, b) = (client("claude"), client("codex"));
    let (name, _) = crate::server::compact::script_workspace(&a, &[], None, "named.task", 0).unwrap();
    let (other, _) = crate::server::compact::script_workspace(&b, &[], None, "named.task", 0).unwrap();
    assert_ne!(name, other);
    {
        let mut st = agent.state.lock().unwrap();
        let ws = st.workspaces.remove("research").unwrap();
        st.workspaces.insert(name.clone(), ws);
        agent.own(&mut st, "T1", Some(name.clone()));
    }
    assert_eq!(kind_as(&agent, &b, "workspace.close", json!({"workspace": "default", "name": format!(" {name} ")})).await, Ok(Kind::NotFound));
    assert_eq!(kind_as(&agent, &b, "page.current", json!({"tab": "T1"})).await, Ok(Kind::NotFound));
    agent.approve_client(&b, 1);
    let (peer, server) = tokio::net::UnixStream::pair().unwrap();
    let handled = tokio::spawn(crate::server::handle(agent.clone(), server, b));
    let mut peer = BufReader::new(peer);
    let budget = Duration::from_secs(3);
    for (op, params) in [
        ("page.current", json!({"workspace": name, "tab": "T1"})),
        ("workspace.close", json!({"name": name})),
    ] {
        peer.get_mut().write_all(compact_request(op, "named.task", budget, params).as_bytes()).await.unwrap();
        let mut reply = String::new();
        tokio::time::timeout(budget, peer.read_line(&mut reply)).await.unwrap().unwrap();
        let res: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(res["error"]["data"]["kind"], "not_found", "{res}");
        assert_eq!(agent.workspace_of_tab("T1").as_deref(), Some(name.as_str()));
    }
    drop(peer);
    handled.await.unwrap();
}

/// 한 연결의 요청 자리가 모두 찼어도 읽는 쪽은 멈추지 않는다: 넘친 요청은 실행하지 않고 곧바로 오류로 답하고, 사용자만 쓰는 요청은 답한다.
/// 자리를 쥔 요청이 끝나면 다시 받는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saturated_connection_still_answers_and_refuses_extra_requests_at_once() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (_fb, _ctl, agent) = world().await;
    let c = client("claude");
    agent.approve_client(&c, 1);
    agent.user_take_over(WS).unwrap();
    let (mine, theirs) = tokio::net::UnixStream::pair().unwrap();
    tokio::spawn(crate::server::handle(agent.clone(), theirs, c.clone()));
    let (r, mut w) = mine.into_split();
    let mut lines = BufReader::new(r).lines();
    let send = |id: i64, method: &str, params: Value| format!("{}\n", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    let mut out = String::new();
    for i in 0..16 {
        out.push_str(&send(100 + i, crate::control::WAIT_CONTROL, json!({ "workspace": "research", "timeout_secs": 30 })));
    }
    out.push_str(&send(1, "status", json!({})));
    out.push_str(&send(2, crate::agent::CLIENTS, json!({})));
    w.write_all(out.as_bytes()).await.unwrap();
    let mut early = Vec::new();
    for _ in 0..2 {
        let l = tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap_or_else(|_| panic!("only {early:?} answered")).unwrap().unwrap();
        early.push(serde_json::from_str::<Value>(&l).unwrap());
    }
    early.sort_by_key(|v| v["id"].as_i64());
    assert_eq!(early[0]["id"], 1);
    assert!(early[0]["error"]["message"].as_str().unwrap().contains("too many concurrent requests"), "{}", early[0]);
    assert_eq!(early[1]["id"], 2);
    assert!(early[1]["result"]["clients"].is_array(), "{}", early[1]);
    // 돌려주면 기다리던 요청이 모두 답하고, 자리가 다시 난다
    agent.user_return_control(WS).unwrap();
    let mut ids = Vec::new();
    for _ in 0..16 {
        let l = tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.expect("the waits answer").unwrap().unwrap();
        ids.push(serde_json::from_str::<Value>(&l).unwrap()["id"].as_i64().unwrap());
    }
    ids.sort();
    assert_eq!(ids, (100..116).collect::<Vec<_>>());
    w.write_all(send(3, "status", json!({})).as_bytes()).await.unwrap();
    let l = tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await.unwrap().unwrap().unwrap();
    assert!(serde_json::from_str::<Value>(&l).unwrap()["result"].is_object(), "{l}");
}

/// 방문 기록 동기화가 켜져 있으면, 사용자 창의 탭을 이동시키기 전에 브라우저가 그 탭의 에이전트 표시를 받는다(표시가 늦으면 첫 방문이 사용자의 방문으로 기록된다).
/// 작업공간 창의 탭은 창 단위로 표시되므로 기다릴 것이 없다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_user_window_tab_has_its_agent_mark_in_the_browser_before_the_agent_navigates_it() {
    use tabripple_core::fakebrowser::Reply;
    let (fb, ctl, agent) = world().await;
    agent.own(&mut agent.state.lock().unwrap(), "U1", None);
    ctl.set_agent_tab_marks(true);
    // The browser is slow to take the mark: nothing may be navigated before it answers.
    fb.set_hook(|r| (r.method == "TabRippleSync.markAgentTab").then_some(Reply::Pending));
    let navigating = { let agent = agent.clone(); tokio::spawn(async move { let _ = agent.navigate("U1", "https://user.test/next", 3_000).await; }) };
    assert!(until(5_000, || !fb.calls("TabRippleSync.markAgentTab").is_empty()).await, "the mark is sent");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fb.calls("Page.navigate").is_empty(), "the tab is not navigated while the browser has not taken the mark");
    for r in fb.calls("TabRippleSync.markAgentTab") { fb.complete(r.id, Reply::Ok(json!({}))); }
    assert!(until(5_000, || !fb.calls("Page.navigate").is_empty()).await, "navigated once the mark is in");
    navigating.abort();
    // A tab in a workspace window needs no mark of its own.
    let marks = fb.calls("TabRippleSync.markAgentTab").len();
    let navigating = { let agent = agent.clone(); tokio::spawn(async move { let _ = agent.navigate("T1", "https://site.test/next", 500).await; }) };
    assert!(until(5_000, || fb.calls("Page.navigate").len() >= 2).await);
    assert_eq!(fb.calls("TabRippleSync.markAgentTab").len(), marks);
    navigating.abort();
}
