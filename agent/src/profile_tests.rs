//! 작업공간이 쓰는 사용자의 크롬 프로필(`profiles`) 시험: 고르기·묶기·목록·복원. 가짜 브라우저(`tabripple_core::fakebrowser`) 위에서 컨트롤러와 에이전트를 돌린다.
//! 창을 실제로 만드는 길(앱의 `TabHost::open_profile_window`)은 헤드리스 시험(`tests/profiles.rs`)이 가짜 창 주인으로 본다.
use crate::agent::{Agent, Workspace};
use crate::error::Kind;
use crate::profiles::{LOCAL_STATE, UserProfile};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tabripple_core::fakebrowser::FakeBrowser;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use crate::wspersist::{SavedWorkspace, SavedWorkspaces};
use tabripple_core::session::SavedTab;
use tabripple_core::settings::Settings;
use tabripple_core::vault::Vault;
use tabripple_core::{Controller, util};

/// 시험의 `Local State`: 사용자의 기본 프로필과 사용자가 만든 프로필들(표시 이름 "업무"는 둘).
const LOCAL_STATE_JSON: &str = r#"{"profile": {"last_used": "Default", "info_cache": {
    "Default": { "name": "사용자 1" },
    "Profile 1": { "name": "회사" },
    "Profile 2": { "name": "other" },
    "Profile 3": { "name": "업무" },
    "Profile 4": { "name": "업무" }
}}}"#;

/// 작업공간 `research`(프로필 없음)의 탭 `T1`이 있는 가짜 브라우저와 에이전트. 에이전트 데이터 폴더는 `<root>/tabripple`이고,
/// 크로미움 데이터 폴더(`root`)의 `Local State`에 사용자의 프로필 목록이 있다.
async fn world() -> (FakeBrowser, Controller, Arc<Agent>, PathBuf) {
    world_with(None, None).await
}

/// 시험 금고 키(작업공간 저장 파일을 미리 써 둘 때).
const KEY: [u8; tabripple_core::vault::KEY_LEN] = [0x3c; tabripple_core::vault::KEY_LEN];

/// `world`와 같되, 지난 실행이 저장한 작업공간(`saved`, 시험 키로 암호화해 미리 써 둔다)과 이 실행의 금고(`vault`, 없으면 시험 키)를 정한다.
/// 금고를 키 없는 것(`Vault::memory_only`)으로 주면 키를 아직 받지 못해 저장 파일을 열 수 없는 실행이다.
async fn world_with(saved: Option<SavedWorkspaces>, vault: Option<Vault>) -> (FakeBrowser, Controller, Arc<Agent>, PathBuf) {
    let (fb, link) = FakeBrowser::new();
    fb.add_page("T1", "https://site.test/a", "A");
    let root = std::env::temp_dir().join(format!("trag-profiles-{}-{}", std::process::id(), util::new_id()));
    let data = root.join("tabripple");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(root.join(LOCAL_STATE), LOCAL_STATE_JSON).unwrap();
    if let Some(saved) = saved {
        assert!(Vault::with_key(&KEY).write(&data.join(crate::wspersist::FILE), "workspaces", serde_json::to_string(&saved).unwrap().as_bytes()).unwrap());
    }
    let vault = vault.unwrap_or_else(|| Vault::with_key(&KEY));
    let s = Settings { data_dir: data.clone(), auto: false, tick_ms: 600_000, grace_ms: 3_600_000, keep_next_copies: 0, prewarm_after_ms: 0, vault, ..Settings::default() };
    let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "T1" && t.attached)).await, "tab attached");
    let agent = Agent::new(ctl.clone(), &data);
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, "T1", Some("research".into()));
        st.workspaces.insert("research".into(), Workspace { window: 1, instance: "ws-profile-test".into() });
    }
    (fb, ctl, agent, root)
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

fn kind(r: crate::error::Res<serde_json::Value>) -> Option<Kind> {
    r.err().map(|e| e.kind)
}

/// 명령줄: `workspace create acme --profile 회사`, `open <url> --workspace w --profile "Profile 1"`, `profiles`. 프로필 지우기 명령은 없다.
#[test]
fn the_cli_reads_profile_commands() {
    let parse = |args: &[&str]| crate::cli::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let tool = |args: &[&str]| match parse(args).unwrap().1 {
        crate::cli::Command::Tool { tool, params } => (tool.rpc, params),
        other => panic!("{other:?}"),
    };
    assert_eq!(tool(&["workspace", "create", "acme", "--profile", "회사"]), ("workspace.create", json!({ "name": "acme", "profile": "회사" })));
    assert_eq!(tool(&["open", "https://blog.example.com/", "--workspace", "acme", "--profile", "Profile 1"]).1, json!({ "url": "https://blog.example.com/", "workspace": "acme", "profile": "Profile 1" }));
    assert_eq!(tool(&["profiles"]), ("profile.list", json!({})));
    assert!(parse(&["profile", "delete", "회사"]).is_err(), "agents cannot delete the user's profiles");
    assert!(crate::tools::TOOLS.iter().all(|t| t.name != "profile_delete"));
    let listed = crate::render::render(
        "profile.list",
        &json!({ "profiles": [{ "name": "사용자 1", "dir": "Default", "default": true, "workspaces": [] }, { "name": "회사", "dir": "Profile 1", "default": false, "workspaces": ["acme"] }] }),
    );
    assert_eq!(listed, "사용자 1  (Default)  default\n회사  (Profile 1)  used by acme");
}

/// `profile`은 사용자의 프로필을 표시 이름(한국어 그대로)이나 폴더 이름으로 고른다. 없는 이름은 있는 이름들과 함께, 겹치는 이름은 폴더 이름을 쓰라며 거절하고,
/// 아무것도 만들지 않는다. 기본 프로필은 "프로필 없음"(평소의 작업공간)이다.
#[tokio::test]
async fn a_requested_profile_resolves_to_one_of_the_users_profiles() {
    let (fb, ctl, agent, root) = world().await;
    let req = |p: &str| json!({ "profile": p });
    assert_eq!(agent.requested_profile(&req("회사"), None).await.unwrap().as_deref(), Some("Profile 1"));
    assert_eq!(agent.requested_profile(&req("Profile 2"), None).await.unwrap().as_deref(), Some("Profile 2"));
    assert_eq!(agent.requested_profile(&req("Profile 4"), None).await.unwrap().as_deref(), Some("Profile 4"), "the folder name settles a duplicated name");
    assert_eq!(agent.requested_profile(&json!({}), None).await.unwrap(), None);
    for default in ["사용자 1", "Default"] {
        assert_eq!(agent.requested_profile(&req(default), None).await.unwrap().as_deref(), Some(crate::profiles::DEFAULT_DIR));
    }
    let e = agent.requested_profile(&req("acme"), None).await.unwrap_err();
    assert!(e.kind == Kind::Invalid && e.message.contains("회사 (Profile 1)") && e.message.contains("profile button"), "{}", e.message);
    let e = agent.requested_profile(&req("업무"), None).await.unwrap_err();
    assert!(e.kind == Kind::Invalid && e.message.contains("Profile 3, Profile 4") && e.message.contains("folder name"), "{}", e.message);

    // 없는 프로필로 열기: 탭도 묶임도 만들지 않고, 데이터 폴더에 아무 폴더도 생기지 않는다
    let before = fb.calls("Target.createTarget").len();
    let dirs = |root: &PathBuf| std::fs::read_dir(root).unwrap().filter_map(Result::ok).map(|e| e.file_name()).collect::<Vec<_>>();
    let had = dirs(&root);
    assert_eq!(kind(agent.call("tabs.open", json!({ "url": "https://site.test/b", "workspace": "fresh", "profile": "acme" })).await), Some(Kind::Invalid));
    assert_eq!(kind(agent.call("workspace.create", json!({ "name": "fresh", "profile": "업무" })).await), Some(Kind::Invalid));
    assert_eq!(fb.calls("Target.createTarget").len(), before);
    assert_eq!(agent.profile_of("fresh"), None);
    assert_eq!(dirs(&root), had, "a profile folder was created");

    // 기본 프로필을 달라고 해도 이미 프로필 없이 열린 작업공간은 그대로 쓴다(묶지 않는다)
    agent.check_profile_request("research", Some(crate::profiles::DEFAULT_DIR)).unwrap();
    assert_eq!(agent.bind_profile("research", Some(crate::profiles::DEFAULT_DIR)).unwrap(), None);
    assert_eq!(agent.profile_of("research"), None);
    // 목록을 읽을 수 없으면 고르지 않는다(사용자 프로필로 물러서지 않는다)
    std::fs::remove_file(root.join(LOCAL_STATE)).unwrap();
    assert_eq!(agent.requested_profile(&req("회사"), None).await.unwrap_err().kind, Kind::Unavailable);
    // 이미 묶인 작업공간에 그 폴더 이름을 다시 주면(web_read의 fallback) 목록 없이도 그대로다
    agent.bind_profile("blog", Some("Profile 1")).unwrap();
    assert_eq!(agent.requested_profile(&req("Profile 1"), Some("blog")).await.unwrap().as_deref(), Some("Profile 1"));
    assert_eq!(agent.requested_profile(&req("Profile 1"), Some("other-ws")).await.unwrap_err().kind, Kind::Unavailable);
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 작업공간은 처음 열 때 정한 프로필을 닫을 때까지 쓴다: 다른 프로필(기본 프로필도)은 거절하고, 프로필을 주지 않은 호출은 묶인 프로필을 쓴다.
/// 프로필 없이 이미 열린 작업공간에는 프로필을 붙이지 못한다. 폴더 이름으로 쓸 수 없는 값은 거절한다.
#[tokio::test]
async fn a_workspace_keeps_the_profile_it_was_opened_with() {
    let (_fb, ctl, agent, root) = world().await;
    agent.user_profiles().await.unwrap();
    assert_eq!(agent.bind_profile("acme", Some("Profile 1")).unwrap(), Some("Profile 1".into()));
    assert_eq!(agent.bind_profile("acme", Some("Profile 1")).unwrap(), Some("Profile 1".into()));
    assert_eq!(agent.bind_profile("acme", None).unwrap(), Some("Profile 1".into()), "a later call without profile keeps the bound one");
    let other = agent.bind_profile("acme", Some("Profile 2")).unwrap_err();
    assert!(other.kind == Kind::Invalid && other.message.contains("uses profile \"회사\" (Profile 1), not \"other\" (Profile 2)"), "{}", other.message);
    let default = agent.bind_profile("acme", Some(crate::profiles::DEFAULT_DIR)).unwrap_err();
    assert!(default.kind == Kind::Invalid && default.message.contains("\"사용자 1\" (Default)"), "{}", default.message);
    let open = agent.bind_profile("research", Some("Profile 1")).unwrap_err();
    assert!(open.message.contains("already open without a profile") && open.message.contains("user's default profile"), "{}", open.message);
    assert_eq!(agent.bind_profile("research", None).unwrap(), None);
    for bad in ["../Default", "a/b", "", ".."] {
        assert_eq!(agent.bind_profile("fresh", Some(bad)).unwrap_err().kind, Kind::Invalid, "{bad:?}");
    }
    assert_eq!(agent.profile_of("fresh"), None, "a refused name binds nothing");
    // 같은 프로필을 두 작업공간이 함께 쓸 수 있다
    assert_eq!(agent.bind_profile("acme-2", Some("Profile 1")).unwrap(), Some("Profile 1".into()));
    // 사용자 창과 프로필은 함께 쓰지 못한다(창을 만들기 전에 거절)
    let r = agent.call("tabs.open", json!({ "url": "https://site.test/b", "user_window": true, "profile": "회사" })).await;
    assert_eq!(kind(r), Some(Kind::Invalid));
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 앱이 없는 에이전트(창을 만들어 줄 `TabHost`가 없다)는 프로필 작업공간의 창을 만들지 못하고 그렇다고 알린다. 사용자 프로필로 물러서지 않는다.
/// `profiles`는 사용자의 프로필과 그 프로필을 쓰는 작업공간을 보이고, 작업공간을 닫으면 묶임이 풀린다(프로필은 그대로다).
#[tokio::test]
async fn without_the_app_a_profile_workspace_is_not_opened_in_the_users_profile() {
    let (fb, ctl, agent, root) = world().await;
    let before = fb.calls("Target.createTarget").len();
    let e = agent.call("workspace.create", json!({ "name": "acme", "profile": "회사" })).await.unwrap_err();
    assert!(e.message.contains("need the TabRipple app"), "{}", e.message);
    assert_eq!(fb.calls("Target.createTarget").len(), before, "no tab was created through CDP");
    assert!(ctl.list_tabs().iter().all(|t| t.id == "T1"));
    let list = agent.call("profile.list", json!({})).await.unwrap();
    let rows = list["profiles"].as_array().unwrap();
    assert_eq!(rows.len(), 5, "{list}");
    assert_eq!((rows[0]["dir"].as_str(), rows[0]["name"].as_str(), rows[0]["default"].as_bool()), (Some("Default"), Some("사용자 1"), Some(true)));
    let acme = rows.iter().find(|r| r["dir"] == "Profile 1").unwrap();
    assert_eq!((acme["name"].as_str(), acme["default"].as_bool()), (Some("회사"), Some(false)));
    assert_eq!(acme["workspaces"], json!(["acme"]));
    let ws = agent.call("workspace.list", json!({})).await.unwrap();
    assert!(ws["workspaces"].as_array().unwrap().iter().all(|w| w["name"] != "acme"), "a workspace without a window is not listed: {ws}");
    let closed = agent.call("workspace.close", json!({ "name": "acme" })).await.unwrap();
    assert_eq!((closed["profile"].as_str(), closed["profile_dir"].as_str()), (Some("회사"), Some("Profile 1")), "{closed}");
    assert_eq!(agent.profile_of("acme"), None);
    assert!(root.join(LOCAL_STATE).exists());
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 앱의 목록 대신 쓰는 창 주인: 브라우저가 지금 아는 프로필 목록을 준다(`Local State` 파일에는 아직 없는, 사용자가 방금 추가한 프로필도).
struct LiveProfilesHost(Vec<UserProfile>);

impl crate::agent::TabHost for LiveProfilesHost {
    fn new_tab_beside(&self, _opener: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
        done(Err("not in this test".into()));
    }
    fn reserve_hidden_window(&self, _workspace: &str, _instance: &str) -> Option<crate::agent::HiddenReservation> {
        None
    }
    fn finish_hidden_window(&self, _token: u64) -> bool {
        false
    }
    fn user_profiles(&self, done: Box<dyn FnOnce(Option<Vec<UserProfile>>) + Send>) {
        done(Some(self.0.clone()));
    }
}

/// 앱이 있으면 브라우저가 지금 아는 목록을 쓴다: 크롬이 `Local State`를 아직 쓰지 않았어도 방금 추가한 프로필을 고를 수 있다.
#[tokio::test]
async fn the_apps_live_profile_list_wins_over_the_local_state_file() {
    let (_fb, ctl, agent, root) = world().await;
    assert_eq!(agent.requested_profile(&json!({ "profile": "새 프로필" }), None).await.unwrap_err().kind, Kind::Invalid);
    let live = vec![UserProfile { dir: "Default".into(), name: "사용자 1".into() }, UserProfile { dir: "Profile 5".into(), name: "새 프로필".into() }];
    agent.set_tab_host(Arc::new(LiveProfilesHost(live)));
    assert_eq!(agent.requested_profile(&json!({ "profile": "새 프로필" }), None).await.unwrap().as_deref(), Some("Profile 5"));
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

fn saved(name: &str, profile: Option<&str>, urls: &[&str]) -> SavedWorkspace {
    SavedWorkspace { name: name.into(), isolated: profile.is_some(), profile: profile.map(String::from), tabs: urls.iter().map(|u| SavedTab { url: u.to_string(), title: u.to_string(), ..Default::default() }).collect() }
}

/// 저장된 작업공간의 프로필이 사용자의 목록에서 없어졌으면(사용자가 지웠다) 그 작업공간을 되살리지 않고 프로필을 만들지도 않는다. 작업공간은 파일에 남는다.
/// 있는 프로필의 작업공간은 그 프로필에 묶어 연다(여기서는 앱이 없어 창을 만들지 못하고 파일에 남는다).
#[tokio::test]
async fn a_saved_workspace_whose_profile_is_gone_is_not_restored() {
    let file = SavedWorkspaces { workspaces: vec![
        saved("gone", Some("Profile 9"), &["https://gone.test/"]),
        saved("blog", Some("Profile 1"), &["https://blog.test/"]),
        saved("prior", Some("Profile 1"), &["https://prior.test/"]),
    ] };
    let (fb, ctl, agent, root) = world_with(Some(file), None).await;
    // 저장본을 읽기 전에 프로필 없이 끝낸 동명 작업은 Profile 1의 복원을 막지 않는다.
    agent.note_workspace_closed("blog", None).unwrap();
    agent.note_workspace_closed("prior", Some("Profile 1")).unwrap();
    let before = fb.calls("Target.createTarget").len();
    assert_eq!(agent.restore_workspaces().await, 0);
    assert_eq!(agent.profile_of("prior"), None);
    assert_eq!(agent.saved_profile_of("prior").unwrap().as_deref(), Some("Profile 1"));
    assert_eq!(agent.profile_of("gone"), None, "a workspace was bound to a profile that no longer exists");
    assert_eq!(agent.profile_of("blog").as_deref(), Some("Profile 1"));
    let carried = agent.carried_workspaces();
    let gone = carried.iter().find(|w| w.name == "gone").expect("the workspace stays in the file");
    assert_eq!((gone.profile.as_deref(), gone.tabs.len()), (Some("Profile 9"), 1));
    assert!(carried.iter().any(|w| w.name == "blog"));
    assert_eq!(fb.calls("Target.createTarget").len(), before);
    assert!(!root.join("Profile 9").exists(), "the missing profile was recreated");
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 같은 이름의 작업공간이 다른 프로필(여기서는 프로필 없이)로 열려 있으면, 저장된 프로필 작업공간의 탭은 열린 탭과 주소가 같아도 열린 것으로 치지 않는다:
/// 파일에 그대로 남고, 그 이름의 프로필 없는 작업공간을 닫아도 지워지지 않는다.
#[tokio::test]
async fn a_saved_profile_workspace_is_not_matched_against_a_same_named_workspace_of_another_profile() {
    let file = SavedWorkspaces { workspaces: vec![saved("research", Some("Profile 1"), &["https://site.test/a"])] };
    let (_fb, ctl, agent, root) = world_with(Some(file), None).await;
    agent.restore_workspaces().await;
    let carried = agent.carried_workspaces();
    let kept = carried.iter().find(|w| w.name == "research").expect("the profile workspace stays in the file");
    assert_eq!(kept.profile.as_deref(), Some("Profile 1"));
    assert_eq!(kept.tabs.len(), 1, "its tab was counted as open because a tab of another profile has the same address");
    assert_eq!(agent.profile_of("research"), None, "the open workspace keeps its own (no) profile");
    // 프로필 없는 research를 닫는 일은 프로필 Profile 1로 저장된 research를 버리지 않는다
    agent.forget_carried_workspace("research", None);
    assert_eq!(agent.carried_workspaces().len(), 1);
    agent.forget_carried_workspace("research", Some("Profile 1"));
    assert!(agent.carried_workspaces().is_empty());
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 작업공간을 프로필에 묶는 일은 그 작업공간의 만들기 잠금 안에서 한다: 잠금을 기다리는 동안(작업공간 닫기, 프로필 없이 여는 호출이 쥐고 있다) 묶지 않는다.
#[tokio::test]
async fn binding_waits_for_the_workspace_creation_lock() {
    let (_fb, ctl, agent, root) = world().await;
    let held = agent.lock_creation("race").await;
    let a = agent.clone();
    let opening = tokio::spawn(async move { a.call("tabs.open", json!({ "url": "https://site.test/b", "workspace": "race", "profile": "회사" })).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(agent.profile_of("race"), None, "bound before the creation lock was taken");
    drop(held);
    // 앱이 없으니 창은 만들지 못한다. 묶기는 잠금을 얻은 뒤에 일어났다
    let e = opening.await.unwrap().unwrap_err();
    assert!(e.message.contains("need the TabRipple app"), "{}", e.message);
    assert_eq!(agent.profile_of("race").as_deref(), Some("Profile 1"));
    // 미리 살피기는 묶지 않는다: 거절될 요청은 잠금 없이도 바로 거절된다
    let e = agent.call("tabs.open", json!({ "url": "https://site.test/b", "workspace": "research", "profile": "회사" })).await.unwrap_err();
    assert_eq!(e.kind, Kind::Invalid);
    assert_eq!(agent.profile_of("research"), None);
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 응답하기 전에 탭이 묶인 프로필의 문맥에 있는지 본다: 프로필에 묶였는데 사용자 프로필의 탭이면, 묶이지 않았는데 프로필 문맥의 탭이면 실패한다.
#[tokio::test]
async fn a_tab_outside_its_workspaces_bound_profile_is_refused() {
    let (fb, ctl, agent, root) = world().await;
    fb.set_hook(|r| {
        (r.method == "Target.getTargetInfo").then(|| {
            let id = r.params["targetId"].as_str().unwrap_or("").to_string();
            let ctx = if id == "P1" { "CTX-ACME" } else { "DEFAULT" };
            tabripple_core::fakebrowser::Reply::Ok(json!({ "targetInfo": { "targetId": id, "browserContextId": ctx } }))
        })
    });
    {
        let mut st = agent.state.lock().unwrap();
        st.bindings.insert("blog".into(), "Profile 1".into());
        st.contexts.insert("blog".into(), crate::agent::WsContext { id: "CTX-ACME".into(), logins: Default::default(), profile: Some("Profile 1".into()) });
    }
    agent.check_bound_context("P1", "blog", Some("Profile 1"), false).await.unwrap();
    let e = agent.check_bound_context("T1", "blog", Some("Profile 1"), false).await.unwrap_err();
    assert!(e.message.contains("did not open inside profile"), "{}", e.message);
    agent.check_bound_context("T1", "research", None, false).await.unwrap();
    let e = agent.check_bound_context("P1", "research", None, false).await.unwrap_err();
    assert!(e.message.contains("uses none"), "{}", e.message);
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// web_read의 계정: 열린 작업공간의 묶임(과 그 프로필의 문맥), 아직 되살아나지 않은 저장된 프로필 작업공간이면 거절(사용자 쿠키로 물러서지 않는다), 저장 파일을 열 수 없으면 거절.
/// 작업공간을 주지 않은 읽기는 늘 사용자의 계정이다(`default`가 프로필로 저장돼 있거나 프로필에 묶여 있어도).
#[tokio::test]
async fn web_read_resolves_one_account_and_refuses_one_it_cannot_know() {
    use crate::light::ReadAccount;
    let file = SavedWorkspaces { workspaces: vec![saved("blog", Some("acme"), &["https://blog.test/"]), saved("default", Some("home"), &["https://home.test/"])] };
    let (_fb, ctl, agent, root) = world_with(Some(file.clone()), None).await;
    assert_eq!(agent.read_account("research").unwrap(), ReadAccount::Owner);
    assert_eq!(agent.read_account("fresh").unwrap(), ReadAccount::Owner);
    let e = agent.read_account("blog").unwrap_err();
    assert!(e.kind == Kind::Unavailable && e.message.contains("saved with profile \"acme\""), "{}", e.message);
    let e = agent.call("web.read", json!({ "url": "https://blog.test/", "workspace": "blog" })).await.unwrap_err();
    assert!(e.message.contains("saved with profile \"acme\""), "{}", e.message);
    // 작업공간 없이 읽으면 사용자의 계정이다(기본 작업공간이 프로필 home으로 저장돼 있어도)
    assert_eq!(agent.web_read_account(&json!({ "url": "https://home.test/" })).unwrap(), ReadAccount::Owner);
    assert!(matches!(agent.web_read_account(&json!({ "url": "https://home.test/", "workspace": "default" })), Err(e) if e.message.contains("saved with profile \"home\"")));
    // 묶이면 그 프로필이다. 그 프로필의 문맥을 이미 알면(같은 프로필의 다른 작업공간이라도) 그 문맥도 정한다
    agent.bind_profile("blog", Some("acme")).unwrap();
    assert_eq!(agent.read_account("blog").unwrap(), ReadAccount::Profile { name: "acme".into(), context: None });
    agent.state.lock().unwrap().contexts.insert("blog-2".into(), crate::agent::WsContext { id: "CTX-ACME".into(), logins: Default::default(), profile: Some("acme".into()) });
    assert_eq!(agent.read_account("blog").unwrap(), ReadAccount::Profile { name: "acme".into(), context: Some("CTX-ACME".into()) });
    // 기본 작업공간이 프로필에 묶여도 작업공간 없는 읽기는 사용자 계정이다
    agent.bind_profile("default", Some("home")).unwrap();
    assert_eq!(agent.web_read_account(&json!({ "url": "https://home.test/" })).unwrap(), ReadAccount::Owner);
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);

    let (_fb, ctl, agent, root) = world_with(Some(file), Some(Vault::memory_only())).await;
    let e = agent.read_account("anything").unwrap_err();
    assert!(e.message.contains("cannot read its saved workspaces"), "{}", e.message);
    assert_eq!(agent.read_account("research").unwrap(), ReadAccount::Owner, "an open workspace needs no file");
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 가벼운 읽기도 조종권을 따른다: 사용자가 쥔 작업공간을 읽으면 `page.read`처럼 곧바로 거절한다.
#[tokio::test]
async fn web_read_follows_workspace_control() {
    let (_fb, ctl, agent, root) = world().await;
    agent.user_take_over("ws-profile-test").unwrap();
    let e = agent.call("web.read", json!({ "url": "https://site.test/x", "workspace": "research", "cookies": false })).await.unwrap_err();
    assert_eq!(e.kind, Kind::UserInControl, "{}", e.message);
    agent.user_stop("ws-profile-test").unwrap();
    let e = agent.call("web.read", json!({ "url": "https://site.test/x", "workspace": "research", "cookies": false })).await.unwrap_err();
    assert_eq!(e.kind, Kind::Stopped, "{}", e.message);
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 작업공간 없는 읽기는 사용자 계정이라, 그 `fallback`은 프로필에 묶인(또는 프로필로 저장돼 아직 되살아나지 않은) `default` 작업공간에 탭을 열지 않고 거절한다.
#[tokio::test]
async fn a_plain_web_read_fallback_never_opens_in_a_profile_default_workspace() {
    let file = SavedWorkspaces { workspaces: vec![saved("default", Some("home"), &["https://home.test/"])] };
    let (fb, ctl, agent, root) = world_with(Some(file), None).await;
    let before = fb.calls("Target.createTarget").len();
    // 가벼운 엔진은 시험에서 이 주소를 읽지 못한다(헬퍼가 없거나 이름을 풀 수 없다): fallback으로 간다
    let read = json!({ "url": "https://home.test/", "fallback": true, "cookies": false, "timeout_ms": 5000 });
    let e = agent.call("web.read", read.clone()).await.unwrap_err();
    assert!(e.kind == Kind::Unavailable && e.message.contains("fallback tab would open in workspace \"default\"") && e.message.contains("saved with profile \"home\""), "{}", e.message);
    agent.bind_profile("default", Some("home")).unwrap();
    let e = agent.call("web.read", read).await.unwrap_err();
    assert!(e.kind == Kind::Invalid && e.message.contains("uses profile \"home\"") && e.message.contains("no tab was opened"), "{}", e.message);
    assert_eq!(fb.calls("Target.createTarget").len(), before, "no tab was opened for the fallback");
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 탭마다 문맥을 정해 주는 가짜 브라우저 답(`Target.getTargetInfo`)과, 묻는 탭의 쿠키(`Network.getCookies`).
fn contexts_hook(fb: &FakeBrowser, map: &'static [(&'static str, &'static str)]) {
    fb.set_hook(move |r| match r.method.as_str() {
        "Target.getTargetInfo" => {
            let id = r.params["targetId"].as_str().unwrap_or("").to_string();
            let ctx = map.iter().find(|(t, _)| *t == id).map(|(_, c)| *c).unwrap_or("DEFAULT");
            Some(tabripple_core::fakebrowser::Reply::Ok(json!({ "targetInfo": { "targetId": id, "browserContextId": ctx } })))
        }
        "Network.getCookies" => Some(tabripple_core::fakebrowser::Reply::Ok(json!({ "cookies": [
            { "name": "sid", "value": "v", "domain": "blog.test", "path": "/", "secure": true, "session": true }
        ] }))),
        _ => None,
    });
}

/// 정한 프로필 계정의 쿠키는 그 문맥의 탭에서만 가져온다. 사용자에게 묻는 사이 작업공간이 닫혀 다른 계정으로 다시 열렸으면(묶임·문맥이 바뀌었다) 읽지 않고 실패한다.
#[tokio::test]
async fn profile_cookies_come_only_from_the_resolved_context() {
    let (fb, ctl, agent, root) = world().await;
    contexts_hook(&fb, &[("P1", "CTX-ACME"), ("P2", "CTX-STALE")]);
    fb.created("P2", "https://blog.test/old", "old");
    fb.created("P1", "https://blog.test/", "B");
    assert!(until(5_000, || ["P1", "P2"].iter().all(|id| ctl.list_tabs().iter().any(|t| t.id == *id && t.attached))).await);
    {
        let mut st = agent.state.lock().unwrap();
        agent.own(&mut st, "P2", Some("blog".into()));
        agent.own(&mut st, "P1", Some("blog".into()));
        st.bindings.insert("blog".into(), "acme".into());
        st.contexts.insert("blog".into(), crate::agent::WsContext { id: "CTX-ACME".into(), logins: Default::default(), profile: Some("acme".into()) });
    }
    let url = url::Url::parse("https://blog.test/post").unwrap();
    let (cookies, note) = agent.profile_cookies("blog", &url, "acme", Some("CTX-ACME")).await.unwrap();
    assert_eq!((cookies.len(), note), (1, None));
    let asked: Vec<Option<String>> = fb.calls("Network.getCookies").into_iter().map(|r| r.session).collect();
    assert_eq!(asked, vec![Some(ctl.session_of("P1").unwrap())], "only the tab in the resolved context was asked");
    // 계정을 정할 때 그 프로필의 창이 없었다(문맥을 몰랐다): 쿠키 없이 읽고 알린다
    let (cookies, note) = agent.profile_cookies("blog", &url, "acme", None).await.unwrap();
    assert!(cookies.is_empty() && note.is_some_and(|n| n.contains("no open tab")));
    // 정한 문맥이 지금 작업공간의 문맥과 다르다
    let e = agent.profile_cookies("blog", &url, "acme", Some("CTX-GONE")).await.unwrap_err();
    assert!(e.message.contains("changed accounts"), "{}", e.message);
    // 작업공간이 닫혀 다른 프로필로 다시 열렸다
    {
        let mut st = agent.state.lock().unwrap();
        st.contexts.remove("blog");
        st.bindings.insert("blog".into(), "other".into());
    }
    let e = agent.profile_cookies("blog", &url, "acme", Some("CTX-ACME")).await.unwrap_err();
    assert!(e.message.contains("changed accounts"), "{}", e.message);
    agent.state.lock().unwrap().bindings.remove("blog");
    assert!(agent.profile_cookies("blog", &url, "acme", Some("CTX-ACME")).await.is_err(), "a closed workspace is not read as its old account");
    assert_eq!(fb.calls("Network.getCookies").len(), 1, "no cookies were taken after the account changed");
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// `fallback` 탭은 그 주소로 보내기 전에 정한 계정의 문맥에 있어야 한다.
#[tokio::test]
async fn the_fallback_tab_must_sit_in_the_resolved_account_before_it_navigates() {
    use crate::light::ReadAccount;
    let (fb, ctl, agent, root) = world().await;
    contexts_hook(&fb, &[("P1", "CTX-ACME"), ("I1", "CTX-ISO")]);
    {
        let mut st = agent.state.lock().unwrap();
        st.contexts.insert("blog".into(), crate::agent::WsContext { id: "CTX-ACME".into(), logins: Default::default(), profile: Some("acme".into()) });
        st.contexts.insert("iso".into(), crate::agent::WsContext { id: "CTX-ISO".into(), logins: Default::default(), profile: None });
    }
    let owner = ReadAccount::Owner;
    let acme = ReadAccount::Profile { name: "acme".into(), context: Some("CTX-ACME".into()) };
    let acme_late = ReadAccount::Profile { name: "acme".into(), context: None };
    // 사용자 계정: 사용자 프로필(기본 문맥)이나 그 작업공간의 격리 문맥, 프로필에 묶이지 않은 작업공간
    agent.check_read_account("T1", "research", None, &owner).await.unwrap();
    agent.check_read_account("I1", "iso", None, &owner).await.unwrap();
    assert!(agent.check_read_account("I1", "research", None, &owner).await.is_err(), "another workspace's isolated context");
    assert!(agent.check_read_account("P1", "research", None, &owner).await.is_err(), "a profile's context");
    assert!(agent.check_read_account("T1", "research", Some("acme"), &owner).await.is_err(), "the workspace got bound to a profile");
    // 프로필 계정: 그 프로필에 묶였고, 정한(또는 지금 아는) 그 프로필의 문맥
    agent.check_read_account("P1", "blog", Some("acme"), &acme).await.unwrap();
    agent.check_read_account("P1", "blog", Some("acme"), &acme_late).await.unwrap();
    assert!(agent.check_read_account("T1", "blog", Some("acme"), &acme).await.is_err());
    assert!(agent.check_read_account("P1", "blog", Some("other"), &acme).await.is_err());
    assert!(agent.check_read_account("P1", "blog", None, &acme).await.is_err());
    assert!(agent.check_read_account("P1", "research", Some("acme"), &acme_late).await.is_err(), "no known context of the profile in that workspace");
    // 끝에서 끝: 계정이 맞지 않으면 고른 빈 탭을 그 주소로 보내지 않는다(다시 쓰는 빈 탭이라 닫지도 않는다)
    fb.created("B1", "about:blank", "");
    assert!(until(5_000, || ctl.list_tabs().iter().any(|t| t.id == "B1" && t.attached)).await);
    agent.own(&mut agent.state.lock().unwrap(), "B1", Some("research".into()));
    let open = json!({ "url": "https://site.test/next", "workspace": "research" });
    let e = agent.tabs_open_noting(&open, None, Some(&acme)).await.unwrap_err();
    assert!(e.message.contains("changed accounts"), "{}", e.message);
    assert!(fb.calls("Page.navigate").is_empty(), "the tab was sent to the page before its account was checked");
    assert!(ctl.list_tabs().iter().any(|t| t.id == "B1"), "a reused tab is left open");
    let _ = agent.tabs_open_noting(&open, None, Some(&owner)).await;
    assert!(!fb.calls("Page.navigate").is_empty(), "the user's account matches: it navigates");
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 사용자가 프로필 작업공간 창에서 연 새 탭(Cmd+T)은 그 작업공간의 탭이 된다. 작업공간 탭이 아닌 탭 옆에 연 것은 아니다.
#[tokio::test]
async fn a_tab_the_user_opened_in_a_workspace_window_joins_that_workspace() {
    let (_fb, ctl, agent, root) = world().await;
    assert!(agent.user_opened_tab_beside("T9", "T1"));
    assert_eq!(agent.workspace_of_tab("T9").as_deref(), Some("research"));
    assert!(!agent.user_opened_tab_beside("T10", "unknown"));
    assert_eq!(agent.workspace_of_tab("T10"), None);
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 앱 대신 사용자 프로필(디스크의 `Default` 프로필)에 든 탭을 알려 주는 창 주인(`TabHost::tabs_in_users_profile`).
struct UsersProfileHost(std::sync::Mutex<Vec<String>>);

impl crate::agent::TabHost for UsersProfileHost {
    fn new_tab_beside(&self, _opener: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
        done(Err("not in this test".into()));
    }
    fn reserve_hidden_window(&self, _workspace: &str, _instance: &str) -> Option<crate::agent::HiddenReservation> {
        None
    }
    fn finish_hidden_window(&self, _token: u64) -> bool {
        false
    }
    fn tabs_in_users_profile(&self, targets: Vec<String>, done: Box<dyn FnOnce(Option<Vec<String>>) + Send>) {
        let users = self.0.lock().unwrap().clone();
        done(Some(targets.into_iter().filter(|t| users.contains(t)).collect()));
    }
}

/// 크롬의 "마지막으로 쓴 프로필"(CDP의 기본 문맥)이 사용자의 다른 프로필로 바뀐 브라우저: 탭 `U1`·`T1`은 사용자의 기본 프로필(`CTX-USER`),
/// `A1`은 마지막으로 쓴 다른 프로필(`CTX-LAST-USED`)에 있다. 쿠키는 문맥마다 값이 다르다(문맥을 주지 않으면 마지막으로 쓴 프로필의 것).
/// `explicit_ok`가 거짓이면 문맥을 밝힌 `Storage.getCookies`가 실패한다(크로미움이 디스크 프로필의 문맥을 찾지 못하는 경우).
fn last_used_profile_hook(fb: &FakeBrowser, explicit_ok: Arc<std::sync::atomic::AtomicBool>) {
    use tabripple_core::fakebrowser::Reply;
    let cookie = |v: &str| json!({ "cookies": [{ "name": "sid", "value": v, "domain": "site.test", "path": "/", "secure": true, "session": true }] });
    let fb2 = fb.clone();
    fb.set_hook(move |r| match r.method.as_str() {
        "Target.getBrowserContexts" => Some(Reply::Ok(json!({ "defaultBrowserContextId": "CTX-LAST-USED", "browserContextIds": [] }))),
        "Target.getTargetInfo" => {
            let id = r.params["targetId"].as_str().unwrap_or("").to_string();
            let ctx = if id == "A1" { "CTX-LAST-USED" } else { "CTX-USER" };
            Some(Reply::Ok(json!({ "targetInfo": { "targetId": id, "browserContextId": ctx } })))
        }
        "Storage.getCookies" => Some(match r.params.get("browserContextId").and_then(|v| v.as_str()) {
            None => Reply::Ok(cookie("last-used-profile")),
            Some(_) if !explicit_ok.load(std::sync::atomic::Ordering::SeqCst) => Reply::Err("Failed to find browser context".into()),
            Some("CTX-USER") => Reply::Ok(cookie("user")),
            Some("CTX-LAST-USED") => Reply::Ok(cookie("last-used-profile")),
            Some(other) => Reply::Err(format!("Failed to find browser context for id {other}")),
        }),
        "Network.getCookies" | "Network.getAllCookies" => {
            let target = r.session.as_deref().and_then(|s| fb2.target_of(s)).unwrap_or_default();
            Some(Reply::Ok(cookie(if target == "A1" { "last-used-profile-tab" } else { "user-tab" })))
        }
        _ => None,
    });
}

/// 로그인 허용 사이트(`login_sites`)의 쿠키를 격리된 작업공간 문맥에 복사할 때도 사용자 프로필은 앱이 확인한 문맥이다: 크롬의 "마지막으로 쓴 프로필"이
/// 사용자의 다른 프로필로 바뀌어 있어도 그 프로필의 쿠키를 복사하지 않는다. 크로미움이 그 문맥을 밝힌 읽기를 받지 않으면 그 문맥의 열린 탭에 묻고,
/// 사용자 프로필을 확인한 적이 없으면 아무것도 복사하지 않고 허용 사이트로 가는 이동에 그 사실을 알린다.
#[tokio::test]
async fn login_sites_are_copied_from_the_users_profile_not_the_last_used_one() {
    use std::collections::HashMap;
    let (fb, ctl, agent, root) = world().await;
    std::fs::write(root.join("tabripple").join("agent.json"), r#"{"login_sites": ["site.test"]}"#).unwrap();
    let explicit_ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
    last_used_profile_hook(&fb, explicit_ok.clone());
    fb.created("U1", "https://site.test/u", "U");
    fb.created("A1", "about:blank", "");
    assert!(until(5_000, || ["U1", "A1"].iter().all(|id| ctl.list_tabs().iter().any(|t| t.id == *id && t.attached))).await);
    let isolate = |ws: &str| {
        agent.state.lock().unwrap().contexts.insert(ws.into(), crate::agent::WsContext { id: format!("CTX-{ws}"), logins: HashMap::new(), profile: None });
    };
    // 그 문맥에 넣은 쿠키 값들
    let copied = |ctx: &str| -> Vec<String> {
        fb.calls("Storage.setCookies")
            .into_iter()
            .filter(|r| r.params["browserContextId"] == ctx)
            .flat_map(|r| r.params["cookies"].as_array().cloned().unwrap_or_default())
            .map(|c| c["value"].as_str().unwrap_or("").to_string())
            .collect()
    };
    let host = Arc::new(UsersProfileHost(std::sync::Mutex::new(vec!["U1".into()])));
    agent.set_tab_host(host.clone());

    isolate("one");
    assert_eq!(agent.sync_logins("one", Some("https://site.test/inbox")).await, None);
    assert_eq!(copied("CTX-one"), vec!["user".to_string()], "the last used profile's login was copied as the user's");
    assert!(fb.calls("Storage.getCookies").iter().all(|r| r.params.get("browserContextId").is_some()), "cookies were read without naming the context");

    // 크로미움이 사용자 프로필의 문맥을 밝힌 읽기를 받지 않는다(디스크 프로필이 마지막으로 쓴 프로필이 아니다): 그 문맥의 열린 탭에 묻는다
    explicit_ok.store(false, std::sync::atomic::Ordering::SeqCst);
    isolate("two");
    assert_eq!(agent.sync_logins("two", Some("https://site.test/inbox")).await, None);
    assert_eq!(copied("CTX-two"), vec!["user-tab".to_string()]);
    let a1 = ctl.session_of("A1").unwrap();
    assert!(!fb.calls("Network.getAllCookies").is_empty());
    assert!(fb.calls("Network.getAllCookies").iter().all(|r| r.session.as_deref() != Some(a1.as_str())), "the last used profile's tab was asked");
    explicit_ok.store(true, std::sync::atomic::Ordering::SeqCst);

    // 사용자 프로필을 확인한 적이 없다: 아무것도 복사하지 않는다. 허용 사이트로 가는 이동이면 알릴 글을 돌려주고, 아니면 돌려주지 않는다
    host.0.lock().unwrap().clear();
    agent.state.lock().unwrap().owner_context = None;
    isolate("three");
    assert_eq!(agent.sync_logins("three", None).await, None);
    let note = agent.sync_logins("three", Some("https://site.test/inbox")).await.expect("a note for the login site");
    assert!(note.contains("login_sites") && note.contains("site.test") && note.contains("could not confirm"), "{note}");
    assert!(copied("CTX-three").is_empty(), "cookies were copied without knowing the user's profile");
    assert!(agent.state.lock().unwrap().contexts["three"].logins.is_empty(), "an uncopied site was remembered as copied");
    // 알림은 그 탭의 다음 응답에 한 번 실린다
    agent.note_logins("T1", Some(note.clone()));
    agent.note_logins("T1", Some(note.clone()));
    assert_eq!(agent.state.lock().unwrap().notices.get("T1"), Some(&vec![note]));
    assert!(fb.calls("Storage.getCookies").iter().all(|r| r.params.get("browserContextId").is_some()));
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// `workspace` 없는 web_read의 계정(사용자 계정)은 앱이 사용자 프로필에 있다고 확인한 탭의 문맥이다: 크롬의 "마지막으로 쓴 프로필"이 사용자의 다른 프로필로
/// 바뀌어 있어도 그 프로필의 쿠키를 싣지 않고, 사용자 프로필에 있는 작업공간 탭을 `fallback` 탭으로 거절하지 않는다.
#[tokio::test]
async fn the_users_account_is_the_profile_the_app_confirms_not_the_last_used_one() {
    use crate::light::ReadAccount;
    let (fb, ctl, agent, root) = world().await;
    let explicit_ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
    last_used_profile_hook(&fb, explicit_ok.clone());
    fb.created("U1", "https://site.test/u", "U");
    fb.created("A1", "about:blank", "");
    assert!(until(5_000, || ["U1", "A1"].iter().all(|id| ctl.list_tabs().iter().any(|t| t.id == *id && t.attached))).await);
    let url = url::Url::parse("https://site.test/post").unwrap();
    let values = |c: &[serde_json::Value]| c.iter().map(|c| c["value"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>();

    // 앱이 없으면 프로필을 가릴 수 없다: 브라우저의 기본 문맥이 사용자 계정이고, 그 문맥을 밝혀 읽는다
    let (c, note) = agent.light_cookies(&url).await;
    assert_eq!((values(&c), note), (vec!["last-used-profile".to_string()], None));
    let asked: Vec<serde_json::Value> = fb.calls("Storage.getCookies").into_iter().map(|r| r.params["browserContextId"].clone()).collect();
    assert_eq!(asked, vec![json!("CTX-LAST-USED")]);

    // 앱이 있으면 앱이 사용자 프로필의 탭이라고 한 탭(U1)의 문맥이 사용자 계정이다
    let host = Arc::new(UsersProfileHost(std::sync::Mutex::new(vec!["U1".into()])));
    agent.set_tab_host(host.clone());
    let (c, note) = agent.light_cookies(&url).await;
    assert_eq!((values(&c), note), (vec!["user".to_string()], None), "the last used profile's cookies were sent as the user's");
    assert!(fb.calls("Storage.getCookies").iter().all(|r| r.params.get("browserContextId").is_some()), "cookies were read without naming the context");
    // 사용자 프로필에 있는 작업공간 탭(T1)은 다른 프로필이 마지막으로 쓰였어도 사용자 계정의 탭이다. 마지막으로 쓴 프로필의 탭(A1)은 아니다
    agent.check_read_account("T1", "research", None, &ReadAccount::Owner).await.unwrap();
    assert!(agent.check_read_account("A1", "research", None, &ReadAccount::Owner).await.is_err(), "a tab of the last used profile passed as the user's");

    // 크로미움이 그 문맥을 밝힌 쿠키 읽기를 받지 않으면 그 문맥의 열린 탭에 묻는다(마지막으로 쓴 프로필의 탭에는 묻지 않는다)
    explicit_ok.store(false, std::sync::atomic::Ordering::SeqCst);
    let (c, note) = agent.light_cookies(&url).await;
    assert_eq!((values(&c), note), (vec!["user-tab".to_string()], None));
    let a1 = ctl.session_of("A1").unwrap();
    assert!(fb.calls("Network.getCookies").iter().all(|r| r.session.as_deref() != Some(a1.as_str())), "the last used profile's tab was asked");
    explicit_ok.store(true, std::sync::atomic::Ordering::SeqCst);

    // 지금 앱이 확인해 주는 탭이 없으면 이 실행에서 확인한 문맥을 쓴다
    host.0.lock().unwrap().clear();
    assert_eq!(values(&agent.light_cookies(&url).await.0), vec!["user".to_string()]);
    agent.check_read_account("T1", "research", None, &ReadAccount::Owner).await.unwrap();
    // 확인한 적이 없으면 사용자의 로그인을 쓰지 않고, 사용자 계정의 탭이라고 보지 않는다(마지막으로 쓴 프로필로 물러서지 않는다)
    agent.state.lock().unwrap().owner_context = None;
    let (c, note) = agent.light_cookies(&url).await;
    assert!(c.is_empty() && note.is_some_and(|n| n.contains("could not confirm")), "{c:?}");
    assert!(agent.check_read_account("T1", "research", None, &ReadAccount::Owner).await.is_err());
    assert!(agent.check_read_account("A1", "research", None, &ReadAccount::Owner).await.is_err());
    assert!(fb.calls("Storage.getCookies").iter().all(|r| r.params.get("browserContextId").is_some()));
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}

/// 앱처럼 작업공간 창을 만들어 주는 창 주인(`TabHost::open_profile_window`): 부탁받은 프로필 폴더를 적고, 가짜 브라우저에 표지 주소의 탭 하나를 만든다.
/// `users`는 그 탭이 사용자의 기본 프로필에 있다고 확인해 줄지, `gone`은 사용자의 목록에서 없어진 프로필(앱이 `PROFILE_GONE`으로 거절한다)이다.
struct AppWindowHost {
    fb: FakeBrowser,
    asked: std::sync::Mutex<Vec<String>>,
    users: bool,
    gone: Vec<String>,
}

impl crate::agent::TabHost for AppWindowHost {
    fn new_tab_beside(&self, _opener: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
        done(Err("not in this test".into()));
    }
    fn reserve_hidden_window(&self, _workspace: &str, _instance: &str) -> Option<crate::agent::HiddenReservation> {
        Some(crate::agent::HiddenReservation { token: 7, url: crate::agent::hidden_window_url(0x5eed) })
    }
    fn finish_hidden_window(&self, _token: u64) -> bool {
        true
    }
    fn opens_default_profile_windows(&self) -> bool {
        true
    }
    fn open_profile_window(&self, profile: &str, url: &str, _bounds: (i64, i64, i64, i64), done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        self.asked.lock().unwrap().push(profile.to_string());
        if self.gone.iter().any(|g| g == profile) {
            done(Err(format!("{}the profile was removed", crate::profiles::PROFILE_GONE)));
            return;
        }
        let id = format!("W{}", self.asked.lock().unwrap().len());
        self.fb.created(&id, url, "");
        done(Ok(()));
    }
    fn tabs_in_users_profile(&self, targets: Vec<String>, done: Box<dyn FnOnce(Option<Vec<String>>) + Send>) {
        done(Some(if self.users { targets.into_iter().filter(|t| t.starts_with('W')).collect() } else { Vec::new() }));
    }
    fn user_profiles(&self, done: Box<dyn FnOnce(Option<Vec<UserProfile>>) + Send>) {
        let all = [("Default", "사용자 1"), ("Profile 1", "회사")];
        done(Some(all.iter().filter(|(d, _)| !self.gone.iter().any(|g| g == d)).map(|(d, n)| UserProfile { dir: d.to_string(), name: n.to_string() }).collect()));
    }
}

/// 프로필 없는 작업공간의 창은 앱이 사용자의 기본 프로필(전역 요청 문맥)에 만든다: CDP의 새 창(`Target.createTarget`, 문맥 없음)은 크롬의 "마지막으로 쓴 프로필"에 열리기 때문이다.
/// 앱이 그 탭을 사용자의 기본 프로필에 있다고 확인하지 못하면 그 탭을 닫고 실패한다(다른 계정의 창을 작업공간으로 주지 않는다).
#[tokio::test]
async fn a_workspace_without_a_profile_opens_in_the_users_default_profile_through_the_app() {
    let (fb, ctl, agent, root) = world().await;
    let host = Arc::new(AppWindowHost { fb: fb.clone(), asked: Default::default(), users: true, gone: Vec::new() });
    agent.set_tab_host(host.clone());
    let before = fb.calls("Target.createTarget").len();
    let r = agent.call("tabs.open", json!({ "url": "https://site.test/b", "workspace": "fresh" })).await.unwrap();
    assert_eq!(*host.asked.lock().unwrap(), vec!["Default".to_string()], "the app was not asked for a window in the user's default profile");
    assert_eq!(fb.calls("Target.createTarget").len(), before, "the window was made through CDP (Chrome's last used profile)");
    assert_eq!(r["tab"].as_str(), Some("W1"), "{r}");
    assert_eq!(agent.workspace_of_tab("W1").as_deref(), Some("fresh"));
    assert_eq!(agent.profile_of("fresh"), None, "the default profile is not a binding");
    // CEF는 크롬 스타일 창의 `WindowInfo.bounds`를 버린다: 에이전트가 숨긴 창을 CDP로 그 자리에 놓는다(사용자 창이 없으니 기본 자리)
    let placed = fb.calls("Browser.setWindowBounds");
    assert_eq!(placed.len(), 1, "the new workspace window was not placed");
    assert_eq!(placed[0].params["bounds"], json!({ "left": 60, "top": 60, "width": 1100, "height": 760, "windowState": "normal" }));

    // 사용자가 브라우저에서 기본 프로필을 지웠다(앱이 지우는 중이라고 거절한다): 다른 실패가 아니라 그 까닭으로 거절한다
    let (fb3, ctl3, agent3, root3) = world().await;
    let host3 = Arc::new(AppWindowHost { fb: fb3.clone(), asked: Default::default(), users: true, gone: vec!["Default".into()] });
    agent3.set_tab_host(host3.clone());
    let before3 = fb3.calls("Target.createTarget").len();
    let e = agent3.call("tabs.open", json!({ "url": "https://site.test/b", "workspace": "fresh" })).await.unwrap_err();
    assert_eq!(e.kind, Kind::NotFound, "{}", e.message);
    assert!(e.message.contains("default browser profile was removed"), "{}", e.message);
    assert_eq!(fb3.calls("Target.createTarget").len(), before3, "the agent fell back to a CDP window in Chrome's last used profile");
    ctl3.stop();
    let _ = std::fs::remove_dir_all(root3);

    // 앱이 사용자의 기본 프로필에 있다고 확인하지 못한 창은 닫고 실패한다
    let (fb2, ctl2, agent2, root2) = world().await;
    let host2 = Arc::new(AppWindowHost { fb: fb2.clone(), asked: Default::default(), users: false, gone: Vec::new() });
    agent2.set_tab_host(host2.clone());
    let e = agent2.call("tabs.open", json!({ "url": "https://site.test/b", "workspace": "fresh" })).await.unwrap_err();
    assert!(e.message.contains("did not open inside the user's default profile"), "{}", e.message);
    assert!(until(3_000, || fb2.calls("Target.closeTarget").iter().any(|c| c.params["targetId"] == "W1")).await, "the unconfirmed window was left open");
    assert_eq!(agent2.workspace_of_tab("W1"), None);
    ctl.stop();
    ctl2.stop();
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(root2);
}

/// 작업공간이 묶인 프로필을 사용자가 브라우저에서 지웠으면, 그 작업공간의 창을 다시 만들 때 그 프로필에 열지 않고 거절하며 묶임을 푼다.
/// 에이전트가 아는 목록에 아직 있어도 앱이 `PROFILE_GONE`으로 거절하면 같다(앱은 지우는 중인 프로필도 거절한다).
#[tokio::test]
async fn a_workspace_whose_profile_the_user_removed_is_refused_and_unbound() {
    let (fb, ctl, agent, root) = world().await;
    // 에이전트의 목록에서 이미 빠진 프로필(사용자가 지웠다): 앱에 창을 부탁하지 않는다
    let host = Arc::new(AppWindowHost { fb: fb.clone(), asked: Default::default(), users: true, gone: vec!["Profile 1".into()] });
    agent.set_tab_host(host.clone());
    agent.state.lock().unwrap().bindings.insert("blog".into(), "Profile 1".into());
    let e = agent.call("tabs.open", json!({ "url": "https://site.test/b", "workspace": "blog" })).await.unwrap_err();
    assert_eq!(e.kind, Kind::NotFound, "{}", e.message);
    assert!(e.message.contains("no longer exists"), "{}", e.message);
    assert!(host.asked.lock().unwrap().is_empty(), "a window was requested in a removed profile");
    assert_eq!(agent.profile_of("blog"), None, "the binding to the removed profile stayed");

    // 에이전트의 목록에는 아직 있지만 앱이 지우는 중이라고 거절한다
    struct Deleting(AppWindowHost);
    impl crate::agent::TabHost for Deleting {
        fn new_tab_beside(&self, o: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
            self.0.new_tab_beside(o, done)
        }
        fn reserve_hidden_window(&self, w: &str, i: &str) -> Option<crate::agent::HiddenReservation> {
            self.0.reserve_hidden_window(w, i)
        }
        fn finish_hidden_window(&self, t: u64) -> bool {
            self.0.finish_hidden_window(t)
        }
        fn open_profile_window(&self, p: &str, u: &str, b: (i64, i64, i64, i64), done: Box<dyn FnOnce(Result<(), String>) + Send>) {
            self.0.open_profile_window(p, u, b, done)
        }
        fn user_profiles(&self, done: Box<dyn FnOnce(Option<Vec<UserProfile>>) + Send>) {
            done(Some(vec![UserProfile { dir: "Default".into(), name: "사용자 1".into() }, UserProfile { dir: "Profile 1".into(), name: "회사".into() }]));
        }
    }
    let deleting = Arc::new(Deleting(AppWindowHost { fb: fb.clone(), asked: Default::default(), users: true, gone: vec!["Profile 1".into()] }));
    agent.set_tab_host(deleting.clone());
    agent.state.lock().unwrap().bindings.insert("blog".into(), "Profile 1".into());
    let e = agent.call("tabs.open", json!({ "url": "https://site.test/b", "workspace": "blog" })).await.unwrap_err();
    assert_eq!(e.kind, Kind::NotFound, "{}", e.message);
    assert_eq!(*deleting.0.asked.lock().unwrap(), vec!["Profile 1".to_string()]);
    assert_eq!(agent.profile_of("blog"), None);
    assert!(ctl.list_tabs().iter().all(|t| t.id == "T1"), "no tab was opened");
    ctl.stop();
    let _ = std::fs::remove_dir_all(root);
}
