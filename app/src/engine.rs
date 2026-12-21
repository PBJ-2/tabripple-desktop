//! 탭 컨트롤러가 사는 곳: tokio 런타임 하나와 컨트롤러 하나. CEF 쪽(스킴 핸들러·메뉴·단축키)은 여기를 통해서만 컨트롤러를 부른다.

use crate::pipe::Ends;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use tabripple_core::page_server::{PageServer, SchemeServer};
use tabripple_core::transport::pipe_link;
use tabripple_core::vault::Vault;
use tabripple_agent::settings_page::{self, SettingsSite};
use tabripple_core::seal::Sealer;
use tabripple_core::settings::UserPrefs;
use tabripple_core::{Controller, Settings, archive_page};
use tokio::runtime::{Builder, Runtime};

#[cfg(target_os = "macos")]
#[path = "approve.rs"]
pub(crate) mod approve;

/// 동결 화면 주소의 접두사. 컨트롤러가 탭 주소를 이 접두사로 알아본다.
pub const FROZEN_BASE: &str = "tabripple://frozen/";

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static CONTROLLER: OnceLock<Controller> = OnceLock::new();
static AGENT_SERVER: OnceLock<tabripple_agent::server::Server> = OnceLock::new();
static SETTINGS_SITE: OnceLock<Arc<SettingsSite>> = OnceLock::new();
static AGENT: OnceLock<Arc<tabripple_agent::Agent>> = OnceLock::new();

/// 에이전트가 연 탭인가(에이전트가 아직 시작하지 않았으면 아니다).
pub fn is_agent_tab(id: &str) -> bool {
    AGENT.get().is_some_and(|a| a.is_agent_tab(id))
}

/// 이 탭(대상 id)이 속한 작업공간의 id(`WorkspaceSummary::id`. 작업공간의 탭이 아니거나 그 작업공간이 끝났으면 None).
/// 숨김 창의 주인은 이 id로 적는다(`hidden_ws`).
pub fn workspace_instance_of_target(target: &str) -> Option<String> {
    AGENT.get().and_then(|a| a.workspace_instance_of_tab(target))
}

/// 사용자가 자기 창으로 가져간 작업공간 탭인가(대상 id). 그 탭이 연 팝업은 사용자에게 보인다(`handler::workspace_of_new_window`).
pub fn is_taken_target(target: &str) -> bool {
    AGENT.get().is_some_and(|a| a.is_taken_tab(target))
}

/// 이 탭(대상 id)이 속한 작업공간 이름(작업공간의 탭이 아니면 None).
pub fn workspace_of_target(target: &str) -> Option<String> {
    AGENT.get().and_then(|a| a.workspace_of_tab(target))
}

/// 사용자가 작업공간 탭 `beside`의 창에서 연 새 탭 `id`를 그 작업공간의 탭으로 올린다(`Agent::user_opened_tab_beside`).
pub fn user_opened_tab_beside(id: &str, beside: &str) -> bool {
    AGENT.get().is_some_and(|a| a.user_opened_tab_beside(id, beside))
}

/// 작업공간을 끝낸다(표시기의 '종료'): 실행 중인 명령은 취소를 기다리지 않고, 작업공간의 탭을 모두 닫는다. 결과는 에이전트의 `workspace.close`와 같고, 실패하면 표시기에 알린다.
#[cfg(target_os = "macos")]
pub fn end_workspace(name: String) {
    let (Some(agent), Some(runtime)) = (AGENT.get().cloned(), RUNTIME.get()) else { return };
    runtime.spawn(async move {
        // 사용자의 '종료' 단추: 조종권과 상관없이 끝낼 수 있고, 사용자가 조작하던 작업공간이면 떠나기 물음을 사용자에게 맡긴다
        let r = agent.user_end_workspace(&name).await;
        if let Err(e) = r {
            let text = match e.message.split_whitespace().next().and_then(|n| n.parse::<usize>().ok()) {
                Some(left) if e.message.contains("did not close") => tabripple_agent::workspace_strings::end_partial(left),
                _ => tabripple_agent::workspace_strings::END_FAILED.to_string(),
            };
            crate::agent_ui::post_error(text);
        }
    });
}

/// 조종권 막대의 단추가 부르는 에이전트 쪽 일(`Agent::user_take_over`·`user_return_control`·`user_stop`).
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlAction {
    TakeOver,
    Return,
    Stop,
}

/// 조종권을 바꾼다(조종권 막대). 런타임에서 하고 UI 스레드는 기다리지 않는다: 결과는 에이전트가 곧바로 내보내는 새 상태(`UiSnapshot`)로 표시기·덮는 화면에 닿는다.
/// 실패하면 덮는 화면에 알린다.
#[cfg(target_os = "macos")]
pub fn control(ws_id: String, action: ControlAction) {
    let (Some(agent), Some(runtime)) = (AGENT.get().cloned(), RUNTIME.get()) else {
        crate::agent_ui::post_control_error(ws_id, action, "the agent is not running".to_string());
        return;
    };
    runtime.spawn(async move {
        let r = match action {
            ControlAction::TakeOver => agent.user_take_over(&ws_id),
            ControlAction::Return => agent.user_return_control(&ws_id),
            ControlAction::Stop => agent.user_stop(&ws_id),
        };
        if let Err(e) = r {
            crate::agent_ui::post_control_error(ws_id, action, e);
        }
    });
}

/// 멈춘(동결) 작업공간 탭을 뒤에서 되살린다: 사용자가 그 작업공간의 덮는 화면을 열었거나 직접 조작을 시작했다(`agent_ui::wake_visible_tab`).
/// 사용자가 고른 일이라 잠시 다시 얼리지 않는 말미가 붙는 `user_revive`로 한다. UI 스레드는 기다리지 않는다: 깨어난 탭의 화면은 화면 받기로 온다.
#[cfg(target_os = "macos")]
pub fn wake_tab(target: String) {
    let Some(controller) = controller().cloned() else { return };
    spawn(async move {
        if let Err(e) = controller.user_revive(&target).await {
            tabripple_core::trace::log(format!("agent-ui: could not wake the frozen workspace tab: {e}"));
        }
    });
}

/// 크로미움이 탭(대상 id `target`)에 권한 요청 창을 띄웠다: 그 탭이 AI 작업공간의 탭이면 에이전트가 조종권을 사용자에게 넘긴다(`Agent::permission_prompt_shown`).
/// 런타임에서 하고 UI 스레드는 기다리지 않는다. 넘어갔으면 표시기·덮는 화면이 새 상태를 보고 사용자에게 알린다.
#[cfg(target_os = "macos")]
pub fn permission_prompt_shown(target: String, kind: &'static str) {
    let (Some(agent), Some(runtime)) = (AGENT.get().cloned(), RUNTIME.get()) else { return };
    runtime.spawn(async move {
        if let Some(ws) = agent.permission_prompt_shown(&target, kind) {
            tabripple_core::trace::log(format!("agent-ui: a {kind} permission prompt handed workspace {ws} to the user"));
        }
    });
}

/// 작업공간의 화면 받기를 시작한다(미리보기). 받은 화면은 `slot`에 두고 UI 스레드가 가져간다. 돌려준 핸들을 버리면 멈춘다.
/// `paused`이면 멈춘 채로 시작한다(핸들의 `set_paused(false)`까지 받지 않는다).
#[cfg(target_os = "macos")]
pub fn preview_start(ws: &str, slot: Arc<crate::agent_ui::FrameSlot>, generation: u64, max_w: u32, max_h: u32, paused: bool) -> Option<tabripple_agent::PreviewHandle> {
    let runtime = RUNTIME.get()?;
    let agent = AGENT.get()?.clone();
    let _enter = runtime.enter();
    let (handle, mut rx) = agent.start_preview_with(ws, max_w, max_h, paused)?;
    runtime.spawn(async move {
        while let Some(f) = rx.recv().await {
            slot.put(generation, f);
        }
    });
    Some(handle)
}

/// 사용자가 작업공간 탭(대상 id들)을 자기 창으로 옮겼다: 그 탭들은 사용자 탭이 된다(`Agent::user_moved_tab_out`). 런타임에서 한다(UI 스레드는 기다리지 않는다).
pub fn user_moved_tabs_out(targets: Vec<String>) {
    let (Some(agent), Some(runtime)) = (AGENT.get().cloned(), RUNTIME.get()) else { return };
    runtime.spawn(async move {
        for t in &targets {
            agent.user_moved_tab_out(t);
        }
    });
}

/// 에이전트 작업공간 창들의 창 id(에이전트가 아직 시작하지 않았으면 없다).
pub fn agent_workspace_windows() -> Vec<i64> {
    AGENT.get().map(|a| a.workspace_windows()).unwrap_or_default()
}

/// 이 탭(대상 id)이 에이전트 탭인가. 앱을 끝낼 때 컨트롤러가 CDP로 닫는 탭을 가린다(`Handler::close_all_browsers`).
pub fn is_agent_target(target: &str) -> bool {
    controller().is_some_and(|c| c.is_kept_out_of_session(target))
}

/// 앱을 끝낼 때 이 탭(대상 id)을 이탈 확인 없이 닫는가: 에이전트가 조작하는(숨은) 작업공간의 탭이다. 사용자 탭과, 사용자가 조종권을 쥔 작업공간의 탭은 아니다:
/// 그 탭은 사용자 탭처럼 크로미움의 방식으로 닫아 확인 창을 사용자에게 맡긴다(`Controller::closes_quietly_on_quit`).
pub fn closes_quietly_on_quit(target: &str) -> bool {
    controller().is_some_and(|c| c.closes_quietly_on_quit(target))
}

/// 이 탭(대상 id)이 사용자가 다루는 탭인가(`Controller::is_users_tab`). 컨트롤러가 아직 없거나 모르는 탭이면 아니다.
pub fn is_users_tab(target: &str) -> bool {
    controller().is_some_and(|c| c.is_users_tab(target))
}

/// 이 탭(대상 id)을 에이전트가 기록에서 지우고 조용히 닫는 중인가(`Controller::is_quiet_closing`). 이탈 확인 창을 띄우지 않고 "떠나기"로 답할 탭을 가린다(`quit::LeavePrompt`).
pub fn is_quiet_closing(target: &str) -> bool {
    controller().is_some_and(|c| c.is_quiet_closing(target))
}

/// 동결이 이 탭(대상 id)에 교체 명령을 보내 평가하는 중인가(`Controller::is_freeze_replacing`). 그 사이 동결이 일으킨 이탈 확인 창을 크로미움 기본 창으로 띄우지 않게 가린다(`quit::LeavePrompt`).
/// 동결이 자리를 기다리거나 캡처하는 사이 사용자가 탭을 닫아 뜬 확인 창은 가리지 않는다.
pub fn is_freeze_replacing(target: &str) -> bool {
    controller().is_some_and(|c| c.is_freeze_replacing(target))
}

/// 기본 창을 막고 쥐고 있던 이탈 확인에 앱이 "머물기"로 직접 답한다(`Controller::forget_suppressed_unload`): 그 닫힘을 종료 취소로 읽지 않는다.
pub fn forget_suppressed_unload(target: &str) {
    if let Some(c) = controller() {
        c.forget_suppressed_unload(target);
    }
}

/// 에이전트 쪽 탭(`source`: 대상 id)이 링크를 새 탭으로 열려 한다. 에이전트가 그 열기를 맡으면 true(크롬의 열기는 취소한다), 사용자 탭이면 false.
/// 만드는 일은 런타임에서 하고 UI 스레드는 기다리지 않는다. 실패하면 로그만 남긴다(만든 탭은 에이전트가 닫는다).
pub fn open_agent_link(source: &str, url: &str, referrer: &str, target: tabripple_agent::LinkTarget) -> bool {
    let (Some(agent), Some(runtime)) = (AGENT.get(), RUNTIME.get()) else { return false };
    let Some(owner) = agent.link_owner(source) else { return false };
    let (agent, source, url, referrer) = (agent.clone(), source.to_string(), url.to_string(), referrer.to_string());
    runtime.spawn(async move {
        match agent.open_link(&source, owner, &url, &referrer, target).await {
            Ok(id) => tabripple_core::trace::log(format!("agent link open: new tab {id} ({target:?})")),
            Err(e) => tabripple_core::trace::log(format!("agent link open refused or failed ({})", e.kind.as_str())),
        }
    });
    true
}

/// 설정은 코어 기본값(메모리 예산 500MB, 직전 탭은 언제나 살림, 유예 10초, 보관 상한 30개, mail.google.com 제외 등)에 저장 폴더와 암호화 금고를 정하고,
/// 설정 화면에서 저장해 둔 값(재우지 않을 사이트, 메모리 예산, 깊이 재우기)이 있으면 그 값을 얹는다. 저장한 값은 금고로 열릴 때만 받는다(`UserPrefs::load`).
/// 시험은 `TABRIPPLE_SETTINGS_JSON`으로 값을 바꾼다(금고는 바꾸지 못한다).
fn settings(data_dir: PathBuf, vault: Vault) -> Settings {
    let mut base = Settings { data_dir, auto: crate::testenv::auto_enabled(), restore_session: true, vault, ..Settings::default() };
    if let Some(saved) = UserPrefs::load(&base.vault, &base.data_dir) {
        // 강한 메모리 절약 표지는 다음 시작의 명령줄 스위치를 정한다(`memsave.rs`). 저장된 값과 어긋나 있으면(표지만 지워졌다 등) 맞춰 둔다
        if let Err(e) = tabripple_core::settings::mark_strong_memory(&base.data_dir, saved.strong_memory_saving) {
            tabripple_core::trace::log(format!("cannot update the strong memory saving marker: {e}"));
        }
        saved.apply(&mut base);
    }
    let mut settings = crate::testenv::settings_override(base);
    // 크롬 설정 화면(chrome://settings) 안에 탭리플 설정 칸을 그리는 스크립트와, 그 칸이 앱을 부르는 바인딩(격리 세계에만 있다).
    // 파일에 실리지 않는 값이라 시험용 덮어쓰기 뒤에 넣는다
    // 세이프 브라우징 키가 없는 실행(공개 실험판 등)은 크롬 보안 화면의 보호 단계를 고를 수 없게 하고 까닭을 알린다(`apikey::install`이 CEF보다 먼저 정한다)
    settings.page_scripts = vec![tabripple_agent::chrome_settings::script_with(crate::apikey::present())];
    settings.page_bindings = vec![tabripple_agent::chrome_settings::BINDING.to_string()];
    settings
}

/// 설정 잠금 기록을 연다(AI 설정과 허락 목록의 기준 값, `tabripple_core::seal`). 제품은 키체인 항목 하나, 시험 실행은 그 실행 동안만 쓰는 메모리 기록이다.
/// 키체인에 기록이 없어도 이 데이터 폴더에서 앱이 돈 적이 있으면(금고 안의 표식) 처음 실행으로 보지 않는다.
/// 키체인 호출은 허락 창을 기다릴 수 있어 막히는 스레드에서 부른다.
fn open_sealer(data_dir: &Path) -> Sealer {
    if crate::testenv::test_port().is_some() {
        return Sealer::open(Arc::new(tabripple_core::seal::MemLedger::default()), false);
    }
    #[cfg(target_os = "macos")]
    let sealer = Sealer::open(Arc::new(tabripple_core::keychain::MacLedger::new()), tabripple_core::seal::ran_before(data_dir));
    #[cfg(not(target_os = "macos"))]
    let sealer = {
        let _ = data_dir;
        Sealer::unavailable("no key store on this platform yet")
    };
    sealer
}

/// 설정 화면의 응답기(에이전트가 시작된 뒤에 있다).
pub fn settings_site() -> Option<&'static Arc<SettingsSite>> {
    SETTINGS_SITE.get()
}

/// 앱이 맨 앞인지(NSApplication 활성). 컨트롤러가 뜨기 전에 온 알림도 시작할 때 넘긴다.
static APP_ACTIVE: AtomicBool = AtomicBool::new(true);

/// 앱이 지금 맨 앞인가(`app_active`가 마지막으로 받은 값).
pub fn is_app_active() -> bool {
    APP_ACTIVE.load(Ordering::SeqCst)
}

/// 앱이 맨 앞에 왔다/물러났다(`mac.rs`). 오래 물러나 있으면 보이는 탭도 동결하고, 돌아오면 곧바로 되살린다.
pub fn app_active(active: bool) {
    #[cfg(target_os = "macos")]
    crate::hidden_ws::log_shown_frames("app activity changed");
    // 보이지 않는 시험 모드(`TABRIPPLE_HIDDEN=1`)는 앱이 맨 앞으로 오지 못하게 막으므로 NSApplication은 늘 비활성이다.
    // 그대로 넘기면 5분 뒤 보이는 탭까지 동결되고(`deep_freeze_ms`) 오래 보기 되살림은 끝내 돌지 않는다: 늘 맨 앞으로 본다.
    let active = active || crate::testenv::hidden();
    APP_ACTIVE.store(active, Ordering::SeqCst);
    tabripple_core::trace::log(format!("app {}", if active { "became active" } else { "resigned active" }));
    if let Some(controller) = controller() {
        controller.set_app_active(active);
    }
    // 오래 떠나 있으면 탭 동결 뒤에 브라우저 쪽 캐시·malloc도 내놓는다(`idle.rs`)
    #[cfg(target_os = "macos")]
    crate::idle::app_activity_changed(active);
}

/// 데이터를 디스크에 쓸 금고를 연다. 제품은 키체인의 키(없으면 만든다), 시험 실행은 주입한 키. 키체인이 거부하거나 잠겨 있으면
/// 메모리 전용 금고가 되어 이번 실행 동안 복사본·세션·보관 목록을 디스크에 쓰지 않는다. 키체인 호출은 허락 창을 기다릴 수 있어 막히는 스레드에서 부른다.
/// 시험 번들에서 시험 포트가 열린 실행은 키체인을 건드리지 않고 `testenv::test_vault_key`(구동기가 같은 키로 파일을 풀어 본다), 없으면 그 실행 동안만 쓰는 무작위 키를 쓴다.
fn open_vault() -> Vault {
    // 시험: 키체인 거부를 흉내 내라고 한 실행(`keychain.rs`)
    #[cfg(target_os = "macos")]
    if let Some(v) = crate::keychain::open_simulated() {
        return v;
    }
    if crate::testenv::test_port().is_some() {
        return match crate::testenv::test_vault_key() {
            Some(k) => Vault::with_key(&k),
            None => Vault::ephemeral(),
        };
    }
    #[cfg(target_os = "macos")]
    let vault = Vault::open(&tabripple_core::keychain::MacKeychain);
    #[cfg(not(target_os = "macos"))]
    let vault = Vault::open(&tabripple_core::vault::Unavailable("no key store on this platform yet"));
    vault
}

/// 예전 빌드가 프로필 폴더 바로 아래에 평문으로 남긴 탭 목록(`session.json`, `tabs`·`mru` 칸)을 지운다. 크롬은 이 이름의 파일을 쓰지 않는다.
fn remove_legacy_root_session(profile: &Path) {
    let path = profile.join("session.json");
    let Ok(bytes) = std::fs::read(&path) else { return };
    let old_shape = serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|v| v.get("tabs").is_some() && v.get("mru").is_some());
    if old_shape {
        let _ = std::fs::remove_file(&path);
        tabripple_core::trace::log("removed a plaintext tab list left by an older build");
    }
}

/// 런타임을 띄우고 파이프로 컨트롤러를 시작한다. 시작은 뒤에서 이뤄지며(`controller()`가 준비될 때까지 None),
/// 실패해도 앱은 평범한 Chrome처럼 계속 쓸 수 있다. `profile`은 앱 데이터 폴더(`TabRipple Desktop`)다.
pub fn start(ends: Ends, profile: PathBuf) {
    let runtime = RUNTIME.get_or_init(|| {
        Builder::new_multi_thread().worker_threads(2).enable_all().thread_name("tabripple-core").build().expect("tokio runtime")
    });
    runtime.spawn(async move {
        let link = pipe_link(ends.reader, ends.writer);
        let server = |_site| -> Arc<dyn PageServer> { Arc::new(SchemeServer::new(FROZEN_BASE)) };
        let data_dir = profile.join("tabripple");
        remove_legacy_root_session(&profile);
        let vault = tokio::task::spawn_blocking(open_vault).await.unwrap_or_else(|_| Vault::memory_only());
        if !vault.persistent() {
            eprintln!("tabripple: 경고: 키체인에서 데이터 암호화 키를 가져오지 못했습니다. 이번 실행에서는 탭 사본, 세션, 보관함을 디스크에 저장하지 않습니다.");
            // 이 실행이 충돌하면 크로미움의 세션 파일이 탭의 유일한 기록이다: 다음 실행이 그 파일을 치우지 않게 표지를 남긴다(`exitmark.rs`)
            crate::exitmark::note_session_unsaved(&profile);
        }
        // 보이는 표시(메뉴 막대)와 다시 시도, 종료 전 경고(`keychain.rs`)
        #[cfg(target_os = "macos")]
        crate::keychain::report(&vault);
        match Controller::start(link, settings(data_dir.clone(), vault), FROZEN_BASE, server).await {
            Ok(controller) => {
                // 탭별 메모리: 렌더러가 알려 준 pid의 phys_footprint
                controller.set_footprint_source(Arc::new(crate::footprint::CefFootprint));
                controller.set_startup(crate::restore::startup_choice());
                let _ = CONTROLLER.set(controller.clone());
                // 컨트롤러가 서기 전에 열린 프로필의 크롬 "항상 활성" 목록을 탭리플 목록으로 옮긴다(`memsave`)
                crate::memsave::controller_ready();
                // 카메라·마이크·화면 공유 요청을 알려 주기 시작한다(컨트롤러가 생기기 전에 온 요청도 이때 알린다, `handler::flush_capture_requests`)
                crate::handler::flush_capture_requests();
                // 컨트롤러가 생기기 전에 끝내기가 시작됐으면 지금 알린다(`handler::set_quit_requested`)
                crate::handler::sync_quit_pending();
                // 세션 파일을 디스크에 쓰는 데 성공하면(평소 자동 저장 포함) "세션 저장 안 됨" 표지를 거둔다: 키를 늦게 받은 직후의 저장이 실패했어도
                // 뒤의 저장이 성공하면 표지가 남아 다음 실행이 크로미움 세션을 치우지 않고(창이 두 번 되살아남) 지나가지 않게 한다
                controller.on_session_written(|| {
                    if let Some(profile) = crate::exitmark::profile() {
                        crate::exitmark::note_session_saved(profile);
                    }
                });
                // 키는 있는데 복사본을 디스크에 남기지 못하는 상태(복사본 색인을 읽지 못했다)로 시작했다면 표시를 띄운다
                #[cfg(target_os = "macos")]
                crate::keychain::watch_copies();
                // 받는 중인 파일이 있는지 알아 둔다: 끝내기 전에 크롬처럼 묻는다(`quit.rs`)
                crate::downloads::start(&controller);
                controller.set_app_active(APP_ACTIVE.load(Ordering::SeqCst));
                // 연결된 화면 목록과 크롬의 시작 설정(이어서 열기·새 탭 페이지·특정 페이지)을 알린다
                crate::restore::wire(&controller);
                // 개발자 도구가 어느 탭을 보는지 앱이 모를 때 키 창의 활성 탭으로 가린다(`devtools`)
                controller.set_key_tab_source(Arc::new(crate::devtools::KeyWindowTab));
                // 앱이 뒤에 있는 동안 보이는 탭을 얼릴 때 그 창이 정말 화면에 보이는지 묻는다(가려진 창이면 페이지 전체를 찍는다, `onscreen`)
                controller.set_on_screen_source(Arc::new(crate::onscreen::WindowOnScreen));
                crate::restore::await_profile(&controller).await;
                // 스킴 핸들러가 컨트롤러를 찾을 수 있게 된 뒤에 지난 세션을 되살린다(그 전에는 동결 화면 요청이 원래 주소로 가 버린다)
                controller.restore_session().await;
                // 복원이 끝났다: 덮어 둔 창이 남았으면 보인다(되살리지 않는 시작, 세션이 비었던 시작도 시작 창을 여기서 보인다)
                #[cfg(target_os = "macos")]
                crate::restore::release_holds();
                // 지난 세션이 되살아난 뒤에야 바깥에서 와서 기다리던 주소를 연다(되살리는 중에 탭을 더하면 복원이 건너뛰어진다)
                crate::openurl::ready();
                // 지난 실행이 충돌·강제 종료로 끝났고 시작 설정 때문에 지난 세션을 되살리지 않았다면, 첫 창이 뜬 뒤 복원할지 묻는다(`crashprompt.rs`)
                #[cfg(target_os = "macos")]
                post_crash_prompt();
                start_agent(controller, &profile, &data_dir).await;
            }
            Err(e) => {
                tabripple_core::trace::log(format!("controller start failed: {e}"));
                eprintln!("tabripple: 컨트롤러를 시작하지 못했습니다: {}", tabripple_core::trace::scrub(&e.to_string()));
                // 되살릴 수 없다: 덮어 둔 시작 창을 바로 보인다
                #[cfg(target_os = "macos")]
                crate::restore::release_holds();
                crate::openurl::ready();
            }
        }
    });
}

/// 비정상 종료 뒤 복원 안내를 UI 스레드에 맡긴다. 안내는 되살리지 않고 남겨 둔 지난 세션이 있을 때만 뜬다(시작 설정이 이어서 열기면 그 세션은 이미 되살아났다).
#[cfg(target_os = "macos")]
fn post_crash_prompt() {
    wrap_offer::post();
}

#[cfg(target_os = "macos")]
mod wrap_offer {
    use cef::*;

    wrap_task! {
        struct Offer;

        impl Task {
            fn execute(&self) {
                crate::crashprompt::offer();
            }
        }
    }

    pub fn post() {
        let mut task = Offer::new();
        post_task(ThreadId::UI, Some(&mut task));
    }
}

/// 설정 화면 "보안 및 프라이버시" 칸의 빌드·실행 상태. 엔진 버전은 이 앱이 맞춰 빌드된 CEF 바인딩의 크로미움 버전이다
/// (CEF는 API 해시가 다른 프레임워크와는 시작하지 않으므로 실제로 실린 엔진과 같다). 세이프 브라우징 켜짐은 그릴 때마다 `safebrowsing_pref::get`이 채운다.
fn security_status() -> settings_page::SecurityStatus {
    use cef::sys::{CHROME_VERSION_BUILD, CHROME_VERSION_MAJOR, CHROME_VERSION_MINOR, CHROME_VERSION_PATCH};
    settings_page::SecurityStatus {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        engine_version: format!("Chromium {CHROME_VERSION_MAJOR}.{CHROME_VERSION_MINOR}.{CHROME_VERSION_BUILD}.{CHROME_VERSION_PATCH}"),
        safebrowsing_available: crate::apikey::present(),
        safebrowsing_enabled: None,
        public_alpha: crate::apikey::PUBLIC_ALPHA,
        device_sync_compiled: cfg!(feature = "device-sync"),
    }
}

/// 크롬 설정의 세이프 브라우징 켜짐(`safebrowsing.enabled`, 기본 프로필)을 UI 스레드에서 읽어 둔 값. 설정 화면은 UI 스레드가 아닌 곳에서 그려지므로
/// 크롬 설정을 직접 읽지 않고 이 값을 본다. 값이 바뀌면 관찰자가 다시 읽는다. 아직 읽지 못했으면 모른다(None).
mod safebrowsing_pref {
    use cef::*;
    use std::sync::atomic::{AtomicU8, Ordering};

    /// 0: 모름, 1: 꺼짐, 2: 켜짐.
    static STATE: AtomicU8 = AtomicU8::new(0);

    thread_local! {
        /// 관찰자 등록(UI 스레드). 앱이 끝날 때까지 쥔다(놓으면 지켜보기가 끝난다).
        static WATCH: std::cell::RefCell<Option<cef::Registration>> = const { std::cell::RefCell::new(None) };
    }

    pub fn get() -> Option<bool> {
        match STATE.load(Ordering::Relaxed) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }

    /// UI 스레드: 지금 값을 읽어 둔다.
    fn read() {
        use cef::{ImplPreferenceManager, ImplValue};
        let Some(context) = cef::request_context_get_global_context() else { return };
        let key = cef::CefString::from(crate::privacy::SAFE_BROWSING_ENABLED);
        let value = if context.has_preference(Some(&key)) == 1 { context.preference(Some(&key)).map(|v| v.bool() != 0) } else { None };
        STATE.store(
            match value {
                Some(false) => 1,
                Some(true) => 2,
                None => 0,
            },
            Ordering::Relaxed,
        );
    }

    cef::wrap_preference_observer! {
        struct Watch;

        impl PreferenceObserver {
            // 알림 안에서는 읽지 않고 UI 스레드의 다음 차례로 넘긴다(`memsave::KeepActiveWatch`와 같다)
            fn on_preference_changed(&self, _name: Option<&cef::CefString>) {
                cef::post_task(cef::ThreadId::UI, Some(&mut Read::new()));
            }
        }
    }

    cef::wrap_task! {
        struct Read;

        impl Task {
            fn execute(&self) {
                read();
            }
        }
    }

    cef::wrap_task! {
        struct Start;

        impl Task {
            fn execute(&self) {
                use cef::ImplPreferenceManager;
                read();
                if WATCH.with(|w| w.borrow().is_some()) {
                    return;
                }
                let Some(context) = cef::request_context_get_global_context() else { return };
                let mut observer = Watch::new();
                if let Some(reg) = context.add_preference_observer(Some(&cef::CefString::from(crate::privacy::SAFE_BROWSING_ENABLED)), Some(&mut observer)) {
                    WATCH.with(|w| *w.borrow_mut() = Some(reg));
                }
            }
        }
    }

    /// 값을 읽고 바뀔 때마다 다시 읽기 시작한다(아무 스레드, 프로필이 열린 뒤).
    pub fn watch() {
        cef::post_task(cef::ThreadId::UI, Some(&mut Start::new()));
    }
}

/// 에이전트 제어 서버를 연다: 데이터 폴더의 유닉스 소켓(0600). 이미 다른 앱이 소켓을 갖고 있으면(같은 프로필을 두 앱이 쓰는 일은 CEF가 막지만) 열지 않는다.
/// 실패해도 앱은 그대로 쓸 수 있다.
async fn start_agent(controller: Controller, profile: &Path, data_dir: &Path) {
    let vault = controller.vault();
    let agent = tabripple_agent::Agent::new(controller, data_dir);
    // 설정 잠금: 소켓을 열기 전에 건다(그 전에는 어떤 프로그램도 붙지 못하므로 기준 없는 순간에 허락 목록이 쓰이지 않는다)
    let dir = data_dir.to_path_buf();
    let sealer = tokio::task::spawn_blocking(move || open_sealer(&dir)).await.unwrap_or_else(|_| Sealer::unavailable("the key lookup stopped"));
    let sealer = Arc::new(sealer);
    agent.set_sealer(sealer.clone());
    // 키체인 기록이 만들어졌으면 "이 폴더에서 돈 적이 있다" 표식을 금고에 남긴다(키체인 항목만 지워서 처음 실행처럼 보이게 하지 못하게)
    if sealer.recorded() && crate::testenv::test_port().is_none() {
        tabripple_core::seal::mark_ran(&vault, data_dir);
    }
    safebrowsing_pref::watch();
    let site = SettingsSite::with_security(settings_page::BASE, agent.clone(), security_status(), Some(safebrowsing_pref::get));
    // 크롬 설정 화면의 탭리플 칸이 보내는 요청을 받는다(크롬 설정 화면의 격리 세계에서 온 것만, `chrome_settings::verify`)
    #[cfg(feature = "device-sync")]
    {
        let sync = crate::sync_app::start(agent.controller().clone(), data_dir);
        tabripple_agent::chrome_settings::serve_with_sync(agent.controller().clone(), site.clone(), Some(sync));
    }
    // 기기 동기화를 뺀 빌드(공개 알파)는 동기화 칸을 크롬 설정 화면에 넣지 않는다
    #[cfg(not(feature = "device-sync"))]
    tabripple_agent::chrome_settings::serve(agent.controller().clone(), site.clone());
    let _ = SETTINGS_SITE.set(site);
    agent.set_tab_host(Arc::new(crate::handler::CefTabHost));
    let _ = AGENT.set(agent.clone());
    // 표시기(사용자 창 오른쪽 위)가 에이전트의 작업공간 상태를 따라가게 한다
    #[cfg(target_os = "macos")]
    {
        let mut rx = agent.subscribe_ui();
        tokio::spawn(async move {
            loop {
                let snap = rx.borrow_and_update().clone();
                crate::agent_ui::post_snapshot(snap);
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
    }
    // 지난 실행의 작업공간을 같은 이름으로 되살리고 그 뒤로 1초마다 저장한다(작업공간 탭은 사용자 세션에 들어가지 않는다)
    agent.start_workspace_persistence();
    // 새 클라이언트 연결과 데이터 유출 잠금은 사용자에게 묻는다(등록하지 않으면 모두 거부된다)
    #[cfg(target_os = "macos")]
    agent.set_approver(Arc::new(approve::MacApprover));
    let socket = crate::testenv::agent_socket().unwrap_or_else(|| tabripple_agent::server::socket_path(profile));
    match tabripple_agent::server::serve(agent, socket.clone()).await {
        Ok(server) => {
            tabripple_core::trace::log(format!("agent socket listening: {}", socket.display()));
            let _ = AGENT_SERVER.set(server);
        }
        Err(e) => {
            // 다른 프로그램이 소켓 자리를 차지했으면 그 실행 파일이 오류에 들어 있다. 에이전트 명령은 앱이 아닌 주인을 믿지 않는다
            tabripple_core::trace::log(format!("WARNING agent socket not started: {e}"));
            eprintln!("tabripple: 경고: AI 제어용 소켓을 열지 못했습니다: {e}");
        }
    }
}

pub fn controller() -> Option<&'static Controller> {
    CONTROLLER.get()
}

pub fn spawn(task: impl Future<Output = ()> + Send + 'static) {
    if let Some(runtime) = RUNTIME.get() {
        runtime.spawn(task);
    }
}

/// 보관함을 새 탭으로 연다(메뉴 "보관함"). 새로 열어야 그 시점의 목록이 보인다.
pub fn open_archive() {
    if let Some(controller) = controller().cloned() {
        spawn(async move {
            if let Err(e) = controller.open(archive_page::BASE, false).await {
                eprintln!("tabripple: 보관함을 열지 못했습니다: {e}");
            }
        });
    }
}

/// 크롬 설정 화면의 탭리플 칸을 새 탭으로 연다(메뉴 "TabRipple 설정…"). 설정 값은 열 때 저장된 실제 값으로 그린다.
pub fn open_settings() {
    open_internal(tabripple_agent::chrome_settings::section_url(None));
}

/// 탭리플 데이터 지우기의 확인 창을 연다(메뉴 "탭리플 데이터 지우기…"): 크롬 설정 화면의 탭리플 칸을 새 탭으로 열고 확인 창을 띄운다.
/// 메뉴만으로는 아무것도 지우지 않는다: 확인 창의 단추를 누르면 `Controller::wipe_all`을 부르고, 지운 개수를 그 칸에 보여 준다.
/// 앱 메뉴의 "TabRipple Desktop 정보": 크롬 설정 화면의 탭리플 칸에서 "보안 및 프라이버시"(앱·엔진 버전, 세이프 브라우징 상태)를 연다.
/// 크롬 명령(`IDC_ABOUT`)은 `chrome://help`를 여는데 CEF에는 그 화면이 없어 "사이트에 연결할 수 없음"(ERR_INVALID_URL)이 떴다.
pub fn open_about() {
    open_internal(tabripple_agent::chrome_settings::section_url(Some("security")));
}

pub fn open_wipe_confirm() {
    open_internal(tabripple_agent::chrome_settings::section_url(Some("wipe")));
}

pub fn open_devices() {
    open_internal(crate::sync_app::DEVICES.into());
}

fn open_internal(url: String) {
    if let Some(controller) = controller().cloned() {
        spawn(async move {
            if let Err(e) = controller.open(&url, false).await {
                eprintln!("tabripple: 설정 화면을 열지 못했습니다: {e}");
            }
        });
    }
}

/// 직전에 쓰던 탭으로 전환한다(Ctrl+Tab).
pub fn toggle_previous() {
    tabripple_core::trace::log("toggle previous requested");
    if let Some(controller) = controller().cloned() {
        spawn(async move {
            if let Err(e) = controller.toggle_previous().await {
                eprintln!("tabripple: 직전 탭으로 전환하지 못했습니다: {e}");
            }
        });
    }
}

/// 에이전트 작업공간을 지금 마지막으로 한 번 저장한다(종료가 시작됐어도 쓴다). 에이전트 탭이 닫히기 전에 모든 종료 길이 부른다:
/// 시스템 종료(`begin_shutdown`)와 Cmd+Q·Dock 종료(`quit.rs`가 시작할 때와 에이전트 탭을 닫기 직전에).
pub fn save_workspaces_now() {
    if let Some(agent) = AGENT.get() {
        agent.save_workspaces_now();
    }
}

/// 앱 끝내기(`quit.rs`)의 마지막 작업공간 저장. `save_workspaces_now`와 같고, 쓰다가 실패했으면 Err(끝내기가 실행 표지를 남긴다).
/// `first`는 이번 끝내기 시도의 첫 저장이다: 뒤의 저장은 그 사이 끝내기가 닫은 탭(`quit_closed`: 닫아 본 탭의 대상 id)을 남긴다(`Agent::save_workspaces_for_quit`).
pub fn save_workspaces_for_quit(first: bool, quit_closed: &[String]) -> std::io::Result<()> {
    match AGENT.get() {
        Some(agent) => agent.save_workspaces_for_quit(first, quit_closed).map(|_| ()),
        None => Ok(()),
    }
}

/// 키체인 키를 늦게 받았다: 에이전트 작업공간을 디스크의 옛 작업공간과 합쳐 되살리고 저장을 이어 간다(`keychain.rs`가 컨트롤러의 `vault_unlocked` 다음에 부른다).
pub async fn workspaces_unlocked() {
    if let Some(agent) = AGENT.get().cloned() {
        agent.workspaces_unlocked().await;
    }
}

/// 남겨 둔 지난 세션이 있는가(History 메뉴의 "이전 세션 복원"을 켜고 끈다).
pub fn has_previous_session() -> bool {
    controller().is_some_and(|c| c.has_previous_session())
}

/// 남겨 둔 지난 세션을 여는 중이다. 열리는 동안 한 번 더 누르면(⌘⇧T를 연달아 누르는 등) 아직 열리지 않은 같은 탭을 또 열어 겹치므로 무시한다.
static RESTORING_PREVIOUS: AtomicBool = AtomicBool::new(false);

/// 남겨 둔 지난 세션을 연다(History 메뉴의 "이전 세션 복원", 닫은 탭 다시 열기(⌘⇧T), 비정상 종료 뒤 복원 안내). 열린 탭은 그대로 두고 저장된 창을 새 창으로 연다.
pub fn restore_previous_session() {
    if let Some(controller) = controller().cloned() {
        if RESTORING_PREVIOUS.swap(true, Ordering::SeqCst) {
            tabripple_core::trace::log("previous session: already being restored, ignoring the request");
            return;
        }
        spawn(async move {
            let n = controller.restore_previous_session().await;
            RESTORING_PREVIOUS.store(false, Ordering::SeqCst);
            tabripple_core::trace::log(format!("menu: previous session restored ({n} tabs)"));
        });
    }
}

/// 앱 종료(Cmd+Q·시스템 종료)가 시작됐다: 지금 열린 탭을 세션에 마지막으로 저장하고, 이어서 창이 닫히며 탭이 사라져도 세션을 지우지 않는다.
pub fn begin_shutdown() {
    // 에이전트 탭이 닫히기 전에 작업공간을 마지막으로 저장한다(시스템 종료는 곧바로 에이전트 탭을 닫는다)
    save_workspaces_now();
    if let Some(controller) = controller() {
        controller.begin_shutdown();
    }
}

/// 시작했던 종료가 취소됐다(크로미움의 `cancelTerminate:`): 세션 저장과 복사본 정리를 다시 시작한다.
pub fn cancel_shutdown() {
    tabripple_core::trace::log("terminate cancelled by chromium");
    if let Some(controller) = controller() {
        controller.cancel_shutdown();
    }
}

/// 앱을 끝낼 때: 에이전트 소켓을 닫고 주기 작업을 멈춘다.
pub fn stop() {
    if let Some(server) = AGENT_SERVER.get() {
        server.stop();
    }
    if let Some(controller) = controller() {
        controller.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_old_root_tab_list_is_removed() {
        let dir = std::env::temp_dir().join(format!("tr-app-legacy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("session.json"), r#"{"windows":[]}"#).unwrap();
        remove_legacy_root_session(&dir);
        assert!(dir.join("session.json").exists(), "an unknown file must stay");
        std::fs::write(dir.join("session.json"), r#"{"tabs":[{"url":"https://a.example/"}],"mru":[0],"bounds":[0,0,1,1]}"#).unwrap();
        remove_legacy_root_session(&dir);
        assert!(!dir.join("session.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
