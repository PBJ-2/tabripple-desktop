//! 크로미움이 동결 탭의 렌더러를 버려 탭의 대상 id가 바뀔 때(`tabripple_core`의 `discard`) 에이전트의 장부가 따라가는지.
//! 가짜 브라우저(`tabripple_core::fakebrowser`) 위에서 컨트롤러가 실제로 탭을 버리게 하고(주기 작업이 2초쯤 뒤 버린다), 에이전트 쪽 결과를 본다.
use crate::agent::{Agent, Workspace};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tabripple_core::fakebrowser::{EXT_WORKER, FakeBrowser, Reply};
use tabripple_core::frozen_url;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::settings::Settings;
use tabripple_core::{Controller, util};

const ORIG: &str = "https://site.test/page";

fn string_reply(s: &str) -> Reply {
    Reply::Ok(json!({ "result": { "type": "string", "value": s } }))
}

/// `T1`이 동결 화면(자리표시)인 가짜 브라우저와 컨트롤러. 확장이 버리라는 명령을 받으면 `T1`을 `T2`로 바꿔 끼운다.
async fn world() -> (FakeBrowser, Controller, Arc<Agent>, std::path::PathBuf) {
    world_ids("T1", "T2").await
}

/// `world`의 탭 id를 고른 판: 동결 화면 탭 `old`가 버려지면 `new`로 바뀐다.
async fn world_ids(old: &'static str, new: &'static str) -> (FakeBrowser, Controller, Arc<Agent>, std::path::PathBuf) {
    let (fb, link) = FakeBrowser::new();
    fb.add_page(old, &frozen_url::build_lazy(FETCH_BASE, "c1", ORIG, "page"), "page");
    let data = std::env::temp_dir().join(format!("trag-rekey-{}-{}", std::process::id(), util::new_id()));
    std::fs::create_dir_all(&data).unwrap();
    // 주기 작업이 보이지 않은 지 2초 지난 동결 화면 탭을 버린다. 동결 판단은 길게 미뤄 이 탭만 다룬다.
    // 다음에 열릴 탭의 렌더러 유지(`keep_next_copies`)는 끈다: 하나뿐인 동결 탭이 최근에 본 탭으로 꼽혀 버려지지 않는다(이 시험이 다루는 일이 아니다)
    let s = Settings { data_dir: data.clone(), auto: true, tick_ms: 100, grace_ms: 3_600_000, deep_freeze_ms: 0, dwell_revive_ms: 0, discard_frozen: true, keep_next_copies: 0, ..Settings::default() };
    let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
    let f = fb.clone();
    fb.set_hook(move |r| {
        if r.method == "Target.closeTarget" {
            f.destroyed(r.params["targetId"].as_str().unwrap_or(""));
            return None;
        }
        let on_ext = r.session.as_deref().is_some_and(|s| f.target_of(s).as_deref() == Some(EXT_WORKER));
        if !(on_ext && r.method == "Runtime.evaluate") {
            return None;
        }
        let e = r.params["expression"].as_str().unwrap_or("");
        if e.contains("chrome.tabs.discard") {
            let url = f.page_url(old)?;
            f.created(new, &url, "page");
            f.destroyed(old);
            return Some(string_reply(&json!({ "ok": true, "target": new }).to_string()));
        }
        if e.contains("discarded: true") {
            return Some(string_reply(&json!({ "still": [], "active": [] }).to_string()));
        }
        Some(string_reply("ok"))
    });
    let agent = Agent::new(ctl.clone(), &data);
    (fb, ctl, agent, data)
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

/// 결함 1: 버려진 작업공간 탭이 에이전트 장부에서 사라졌다(`prune`이 옛 id를 지워 소속·주인·붙들기·지금 탭이 없어지고, 작업공간 목록·저장·닫기가 그 탭을 놓쳤다).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_discarded_workspace_tab_stays_in_the_workspace() {
    let (fb, ctl, agent, _data) = world().await;
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "T1" && t.attached)).await, "T1 attached");
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, "T1", Some("research".into()));
        st.workspaces.insert("research".into(), Workspace { window: 1, instance: "ws-test".into() });
        st.set_owner("T1", "session-a");
        st.set_current("session-a", Some("research"), "T1");
        st.holds.insert("T1".to_string(), Instant::now() + Duration::from_secs(3_600));
        st.enforcing.insert("T1".to_string());
    }
    assert_eq!(agent.workspace_tabs("research"), ["T1"]);

    assert!(until(10_000, || ctl.list_tabs().iter().any(|t| t.id == "T2")).await, "the frozen tab was discarded and continues as T2");
    assert!(!ctl.list_tabs().iter().any(|t| t.id == "T1"));

    // 목록·저장은 새 id의 탭을 작업공간의 탭으로 본다
    assert_eq!(agent.workspace_tabs("research"), ["T2"], "the workspace still has its tab");
    let saved = agent.workspace_snapshot();
    let tabs: Vec<(&str, &str)> = saved.workspaces.iter().flat_map(|w| w.tabs.iter().map(move |t| (w.name.as_str(), t.url.as_str()))).collect();
    assert_eq!(tabs, [("research", ORIG)], "the workspace save still includes the tab, so it comes back after a restart");
    {
        let st = agent.state.lock().unwrap();
        assert_eq!(st.agent_tabs.get("T2"), Some(&Some("research".to_string())));
        assert_eq!(st.owners.get("T2").map(String::as_str), Some("session-a"), "the owning client session is kept");
        assert!(st.holds.contains_key("T2"), "the hold is kept");
        assert!(!st.enforcing.contains("T2"), "an old target's pending check must not block the new target");
        assert_eq!(st.sessions["session-a"].current.get("research").map(String::as_str), Some("T2"), "the session's current tab follows");
        assert!(!st.agent_tabs.contains_key("T1") && !st.holds.contains_key("T1"));
    }
    assert!(agent.is_agent_tab("T2"));

    // 요청이 오가도 장부가 지워지지 않고, 작업공간 목록과 닫기가 그 탭을 다룬다
    let list = agent.call("workspace.list", json!({})).await.expect("workspace.list");
    assert_eq!(list["workspaces"][0]["tabs"], json!(["T2"]));
    // 옛 id를 쥔 클라이언트는 새 id로 이어진다
    let used = agent.call("tabs.hold", json!({ "tab": "T1", "minutes": 5 })).await.expect("an old tab id still names the tab");
    assert_eq!(used["tab"], "T2");
    let closed = agent.call("workspace.close", json!({ "name": "research" })).await.expect("workspace.close");
    assert_eq!(closed["closed_tabs"], 1);
    assert!(fb.calls("Target.closeTarget").iter().any(|r| r.params["targetId"] == "T2"), "the discarded tab was closed with its workspace");
}

/// 명령줄은 탭 id를 앞 8자리로 보여 주고(`opened tab 23861B34`) 앞부분으로 부르게 한다. 동결된 탭의 id가 바뀐 뒤에도 그 앞부분이 새 id로 이어진다.
/// (예전에는 옛 id 전체로만 이어져, 앞 8자리로 부르면 `not_found`였다.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_short_id_of_a_discarded_tab_still_names_it() {
    const OLD: &str = "23861B34EB48CEA780B27D64F655E83C";
    const NEW: &str = "A740FA5D51D0B2CF0A8B7F3B2E8C11AA";
    let (_fb, ctl, agent, _data) = world_ids(OLD, NEW).await;
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == OLD && t.attached)).await, "the tab attached");
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, OLD, Some("research".into()));
        st.workspaces.insert("research".into(), Workspace { window: 1, instance: "ws-test".into() });
    }
    assert!(until(10_000, || ctl.list_tabs().iter().any(|t| t.id == NEW)).await, "the frozen tab was discarded and continues under a new id");
    for q in ["23861B34", "23861b34", OLD] {
        let used = agent.call("tabs.hold", json!({ "tab": q, "minutes": 5 })).await.unwrap_or_else(|e| panic!("{q}: {}", e.message));
        assert_eq!(used["tab"], NEW, "{q}");
    }
    // 바뀐 탭의 옛 id와 겹치지 않는 앞부분은 여전히 찾지 못한다
    assert!(agent.call("tabs.hold", json!({ "tab": "99999999", "minutes": 5 })).await.is_err());
}

/// 옛 id의 앞부분이 그 뒤 다른 탭을 가리켰으면, 그 탭이 닫힌 뒤에도 바뀐 탭으로 잇지 않는다.
/// 탭 B(`AB12…`)의 id가 바뀐 뒤 `ab`는 살아 있는 탭 A(`AB34…`)를 가리켰다. A가 닫힌 뒤 `close --tab ab`가 B를 닫으면 엉뚱한 탭을 다룬다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_short_id_that_named_a_closed_tab_does_not_jump_to_a_rekeyed_one() {
    const B_OLD: &str = "AB12000000000000000000000000000B";
    const B_NEW: &str = "C0FFEE00000000000000000000000000";
    const A: &str = "AB34000000000000000000000000000A";
    let (fb, ctl, agent, _data) = world_ids(B_OLD, B_NEW).await;
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == B_OLD && t.attached)).await, "B attached");
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, B_OLD, Some("research".into()));
        st.workspaces.insert("research".into(), Workspace { window: 1, instance: "ws-test".into() });
    }
    assert!(until(10_000, || ctl.list_tabs().iter().any(|t| t.id == B_NEW)).await, "B was discarded and continues under a new id");
    fb.created(A, "https://site.test/a", "a");
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == A)).await, "A appeared");
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, A, Some("research".into()));
    }
    let used = agent.call("tabs.hold", json!({ "tab": "ab", "minutes": 5 })).await.expect("ab names the live tab A");
    assert_eq!(used["tab"], A);

    fb.destroyed(A);
    assert!(until(5_000, || !ctl.list_tabs().iter().any(|t| t.id == A)).await, "A closed");
    let err = agent.call("tabs.hold", json!({ "tab": "ab", "minutes": 5 })).await.expect_err("ab named A, which is gone: it must not now name B");
    assert!(matches!(err.kind, crate::error::Kind::NotFound), "{}", err.message);
    // B의 옛 id에만 맞는 앞부분과 옛 id 전체는 여전히 B로 이어진다
    for q in ["ab12", B_OLD] {
        let used = agent.call("tabs.hold", json!({ "tab": q, "minutes": 5 })).await.unwrap_or_else(|e| panic!("{q}: {}", e.message));
        assert_eq!(used["tab"], B_NEW, "{q}");
    }
}
