//! 작업공간이 쓰는 사용자의 크롬 프로필(에이전트의 `tabripple_agent::profiles`)의 앱 쪽: 그 프로필에 숨김 작업공간 창을 만든다.
//! 프로필은 사용자가 브라우저의 프로필 메뉴로 만들고 관리하는 사용자의 것이다. 앱은 프로필을 만들거나 지우지 않고, 그 프로필의 설정·세션 파일을 고치지 않는다.
//!
//! - 프로필 하나는 요청 문맥 하나다: `cache_path`가 `<크로미움 데이터 폴더>/<폴더 이름>`(`Profile 1` 등, `root_cache_path` 바로 아래)인 `CefRequestContext`.
//!   그 폴더가 없으면 문맥을 만들지 않는다(CEF는 없는 폴더에 새 프로필을 만든다: 프로필은 사용자만 만든다).
//!   사용자가 그 프로필을 이미 열어 두었으면(크롬이 프로필 메뉴로 만든 문맥) CEF는 같은 폴더의 문맥을 함께 쓴다(`CefBrowserContext::FromCachePath`):
//!   같은 크롬 프로필 하나에 사용자의 창과 에이전트의 숨김 창이 함께 든다. 문맥은 처음 쓸 때 만들고 앱이 끝날 때까지 들고 있다(UI 스레드의 `CONTEXTS`).
//! - 메모리 프로필로 물러섬 막기: CEF(크롬 런타임)는 `cache_path`가 데이터 폴더 바로 아래가 아니거나 쓸 수 없는 경로면 디스크 프로필 대신 메모리(시크릿) 프로필을 만든다
//!   (`ChromeBrowserContext::InitializeAsync`, `NormalizeCachePathAndSet`). 문맥이 준비되면 그 문맥의 폴더가 바로 그 프로필 폴더인지 보고, 아니면 창을 만들지 않는다.
//! - 창은 크롬 스타일 창이고 첫 탭은 에이전트가 받은 숨김 예약의 표지 주소다: 앱의 숨김 정책(`hidden_ws`)이 첫 표시 전에 그 창을 숨긴다.
//! - 문맥에는 사용자의 프로필이 원래 받는 것만 건다: 집에 전화하기 줄이기 설정(`privacy::apply_profile_prefs`, 크롬이 만든 프로필 문맥도 `guard::GuardContextHandler`에서
//!   똑같이 받는다), `tabripple://` 요청 검사, 그리고 스킴 처리기(작업공간 복원이 여는 자리표시·복사본 화면, 메모리에만 있는 등록이다).
//!   문맥을 만들 때 `accept_language_list`를 주지 않는다(주면 CEF가 그 값을 프로필의 언어 설정에 써 넣는다, `browser_prefs::SetInitialProfilePrefs`).
//! - 크롬 스스로의 세션 복원(`keep_users_startup`): 크롬은 프로필에 창이 하나도 없다가 생길 때 그 프로필의 시작 설정이 "이어서 열기"면 지난 세션을 되살린다
//!   (`SessionService::WindowOpened` → `RestoreIfNecessary`). 에이전트의 숨김 창이 그 첫 창이면 사용자의 지난 창들이 갑자기 뜨거나 숨김 창에 들어간다.
//!   그래서 그 프로필에 열린 창이 없을 때만, 숨김 창을 만드는 그 한 번(동기 생성)만 시작 설정을 "새 탭 페이지"로 두었다가 곧바로 사용자의 값으로 되돌린다.
//!   CEF는 그 프로필의 문맥을 처음 만들 때 시작 설정을 써 넣으므로(`ChromeBrowserContext::ProfileCreated`, `persist_session_cookies`가 0이면 "새 탭 페이지")
//!   그 프로필에 열린 창이 없을 때 앱이 문맥을 만들면 만들기 전에 정해 둔 사용자의 값으로 되돌린다: 이 실행에서 그 프로필의 탭이 닫힐 때 읽어 둔 살아 있는 값
//!   (`browser_closed`, 크롬은 `Preferences`를 늦게 쓴다), 없으면 `Preferences` 파일의 값. 지금 값이 앱·CEF가 둔 값이 아니면(더 새 값) 덮지 않는다. 사용자의 세션 파일은 건드리지 않는다.
//!   작업공간 창에는 `extra_info`로 세션 복원에서 빼 달라는 표시(`OMIT_FROM_SESSION_RESTORE`)를 싣는다: 탭리플의 CEF 패치(0002)가 있으면 크롬 세션에 들지 않는다.
//! - 창을 만들 때마다 그 프로필이 아직 사용자의 것인지 본다(목록에 있고 지우는 중이 아니다). 아니면 거절하고(`PROFILE_GONE`) 들고 있던 문맥을 놓는다:
//!   앱의 문맥은 그 프로필의 keep-alive를 쥐어 크롬이 지우기를 마치지 못하게 한다. 프로필 목록이 바뀔 때도 지운 프로필의 문맥을 놓는다(`release_gone_profiles`).
//! - 프로필 없는 작업공간 창(`DEFAULT_DIR`)도 앱이 전역 요청 문맥(사용자의 `Default`)에 만든다: CDP의 새 창은 크롬의 "마지막으로 쓴 프로필"에 열린다.
//! - 크롬은 창이 앞에 오면 그 프로필을 "마지막으로 쓴 프로필"(`profile.last_used`)로, 창이 열린 프로필을 "지난번 열린 프로필"(`profile.last_active_profiles`)로 적는다.
//!   숨김 작업공간 창만 있는 프로필이 그 값이 되지 않게 한다(`guard_local_state`). 사용자가 자기 창으로 쓰는 프로필은 그대로 둔다.
//! - 사용자가 직접 조작하는 작업공간 창의 Cmd+T는 그 작업공간의 탭으로 연다(`route_command`). Cmd+N 등 다른 명령은 크롬 그대로다(그 프로필의 새 창: 사용자의 프로필이다).
use cef::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tabripple_agent::profiles::{DEFAULT_DIR, PROFILE_GONE, UserProfile, dir_for, from_info_cache, valid_dir_name};

type Done = Box<dyn FnOnce(Result<(), String>) + Send>;

/// 창 하나를 열어 달라는 요청(문맥이 준비되기를 기다리는 동안 들고 있다).
struct Open {
    url: String,
    bounds: (i64, i64, i64, i64),
    done: Done,
}

/// 프로필 하나의 요청 문맥. `ready`는 문맥이 준비됐고 그 프로필 폴더의 디스크 프로필인가(아직 모르면 None).
struct Entry {
    context: RequestContext,
    ready: Option<bool>,
    waiting: Vec<Open>,
    /// 앱이 이 프로필의 첫 문맥을 만들어 CEF가 시작 설정을 써 넣었다: 되돌릴 사용자의 값(이 실행에서 읽어 둔 살아 있는 값이나 `Preferences` 파일, None이면 사용자가 정한 적 없다).
    /// 첫 창을 만든 뒤(또는 만들 창이 없어도 준비되면) 되돌리고 비운다.
    overwritten: Option<Option<i32>>,
    /// 이 문맥의 번호(`NEXT_CONTEXT`): 버린 문맥(메모리 프로필로 물러섬, 사용자가 지운 프로필)의 늦은 준비 알림을 새 문맥의 것으로 보지 않는다.
    generation: u64,
}

thread_local! {
    /// 프로필 폴더 이름 → 요청 문맥(UI 스레드에서만 쓴다).
    static CONTEXTS: RefCell<HashMap<String, Entry>> = RefCell::new(HashMap::new());
    /// 항목을 넣기 전에 준비 알림이 온 문맥(프로필 폴더 이름, 문맥 번호, `context_ready`).
    static EARLY_READY: RefCell<std::collections::HashSet<(String, u64)>> = RefCell::new(std::collections::HashSet::new());
    /// 다음 문맥 번호.
    static NEXT_CONTEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
    /// `guard_local_state`가 건 설정값 감시(앱이 끝날 때까지 들고 있다).
    static WATCHES: RefCell<Vec<Registration>> = const { RefCell::new(Vec::new()) };
    /// 받아들인 "마지막으로 쓴 프로필"과 "지난번 열린 프로필"(`guard_local_state`).
    static ACCEPTED: RefCell<(Option<String>, Vec<String>)> = const { RefCell::new((None, Vec::new())) };
    /// "지난번 열린 프로필"에서 이 앱이 뺀 프로필(숨김 작업공간 창만 남았다): 사용자가 그 프로필에 다시 자기 창을 열면 다시 넣는다(`last_active_fix`).
    static REMOVED_ACTIVE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// 경로 끝의 `/`를 뗀다(CEF가 돌려주는 폴더 경로와 견줄 때).
fn trimmed(path: &str) -> &str {
    path.trim_end_matches('/')
}

/// 요청 문맥의 폴더(`path`)가 사용자의 기본 프로필의 것인가: 전역 문맥의 폴더(`global`, 크로미움의 사용자 데이터 폴더) 자체이거나 그 아래 `Default`.
/// 시크릿 문맥(폴더가 비었다), 사용자의 다른 크롬 프로필은 아니다.
pub fn is_users_profile_path(path: &str, global: &str) -> bool {
    let (path, global) = (trimmed(path), trimmed(global));
    !global.is_empty() && (path == global || path.strip_prefix(global) == Some("/Default"))
}

/// 이 브라우저(탭)가 사용자의 기본 프로필(디스크의 `Default` 프로필)의 것인가(UI 스레드). 전역 문맥의 폴더를 모르면 아니다.
pub fn in_users_profile(browser: &Browser, global_path: &str) -> bool {
    is_users_profile_path(&context_path(browser), global_path)
}

/// 브라우저(탭)의 요청 문맥 폴더(UI 스레드). 모르면 빈 글.
fn context_path(browser: &Browser) -> String {
    browser.host().and_then(|h| h.request_context()).map(|c| CefString::from(&c.cache_path()).to_string()).unwrap_or_default()
}

/// 이 브라우저(탭)의 프로필이 메모리 프로필(시크릿, CDP가 만든 문맥)인가(UI 스레드). CEF는 디스크 프로필의 요청 문맥에만 폴더를 준다
/// (`ChromeBrowserContext::GetOrCreateForProfile`: 메모리 프로필이면 `cache_path`를 비운다). 요청 문맥을 모르면 None.
pub fn off_the_record(browser: &Browser) -> Option<bool> {
    let context = browser.host()?.request_context()?;
    Some(trimmed(&CefString::from(&context.cache_path()).to_string()).is_empty())
}

/// 폴더 경로(요청 문맥의 `cache_path`)가 데이터 폴더(`root`) 바로 아래의 기본 프로필이 아닌 프로필 폴더면 그 폴더 이름(`Profile 1`).
pub fn profile_dir_of_path(path: &str, root: &str) -> Option<String> {
    let rest = trimmed(path).strip_prefix(trimmed(root))?.strip_prefix('/')?;
    (!trimmed(root).is_empty() && valid_dir_name(rest) && rest != DEFAULT_DIR).then(|| rest.to_string())
}

/// 이 브라우저(탭)가 기본 프로필이 아닌 사용자의 크롬 프로필의 것이면 그 폴더 이름(UI 스레드).
pub fn profile_of_browser(browser: &Browser) -> Option<String> {
    let root = chromium_root()?;
    profile_dir_of_path(&context_path(browser), &root.to_string_lossy())
}

/// 브라우저(탭)가 사용자의 창에 있는가(UI 스레드): 에이전트의 작업공간 탭이 아니고, 그 창이 작업공간 창(숨김·보임·조종권·팝업)이 아니다.
fn in_user_window(browser: &Browser, target: Option<&str>) -> bool {
    if target.is_some_and(crate::engine::is_agent_tab) {
        return false;
    }
    #[cfg(target_os = "macos")]
    return crate::hidden_ws::is_not_workspace(crate::handler::window_of(browser));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = browser;
        true
    }
}

/// 열린 브라우저(탭)와 그 대상 id(UI 스레드). 핸들러를 지금 잠글 수 없으면 빈 목록.
fn browsers_with_targets() -> Vec<(Browser, Option<String>)> {
    let Some(h) = crate::handler::Handler::instance() else { return Vec::new() };
    let Ok(h) = h.lock() else { return Vec::new() };
    h.browsers().into_iter().map(|b| (b.clone(), h.target_of(b.identifier()))).collect()
}

/// 폴더 경로 `path`의 프로필에 지금 열린 창(탭)이 있는가(UI 스레드, 에이전트의 숨김 창도 센다).
fn profile_has_window(path: &str) -> bool {
    browsers_with_targets().iter().any(|(b, _)| trimmed(&context_path(b)) == trimmed(path))
}

/// 사용자가 프로필 폴더 `dir`의 창을 자기 창으로 쓰고 있는가(UI 스레드): 작업공간 창이 아닌 그 프로필의 창이 있다.
/// 기본 프로필(`DEFAULT_DIR`)이면 `user_may_use_default`.
fn user_has_window_in(dir: &str) -> bool {
    if dir == DEFAULT_DIR {
        return user_may_use_default();
    }
    profile_windows(dir).1
}

/// 사용자가 기본 프로필을 자기 창으로 쓰고 있을 수 있는가(UI 스레드): 사용자 창(작업공간 창이 아닌 창)에 기본 프로필(전역 문맥)의 탭이나 시크릿 탭이 있다.
/// 시크릿 탭은 폴더가 없어 어느 프로필의 것인지 모른다(크롬은 시크릿 창을 앞에 두어도 그 원래 프로필을 "마지막으로 쓴 프로필"로 적는다): 사용자의 것일 수 있으니 센다.
/// 데이터 폴더를 모르면 쓰는 것으로 본다(되돌리지 않는 쪽).
fn user_may_use_default() -> bool {
    let Some(root) = chromium_root() else { return true };
    let root = root.to_string_lossy().into_owned();
    browsers_with_targets().iter().any(|(b, t)| {
        let path = context_path(b);
        (trimmed(&path).is_empty() || is_users_profile_path(&path, &root)) && in_user_window(b, t.as_deref())
    })
}

/// 프로필 폴더 `dir`을 지금 사용자의 프로필로 쓸 수 있는가(UI 스레드, "마지막으로 쓴 프로필"을 되돌릴 곳): 사용자의 목록에 있고 지우는 중이 아니다. 목록을 읽지 못하면 쓸 수 있다고 본다.
fn listed_and_kept(dir: &str) -> bool {
    profile_listed(dir) != Some(false)
}

/// 프로필 폴더 `dir`에 지금 열린 창(탭)이 있는가와, 그 가운데 사용자의 창(작업공간 창이 아닌 창)이 있는가(UI 스레드).
fn profile_windows(dir: &str) -> (bool, bool) {
    let Some(root) = chromium_root() else { return (false, false) };
    let root = root.to_string_lossy().into_owned();
    let mut any = false;
    for (b, t) in browsers_with_targets() {
        if profile_dir_of_path(&context_path(&b), &root).as_deref() == Some(dir) {
            any = true;
            if in_user_window(&b, t.as_deref()) {
                return (true, true);
            }
        }
    }
    (any, false)
}

/// 프로필 폴더 `dir`에 열린 창이 있는데 모두 작업공간 창이다(사용자의 창은 없다, UI 스레드).
fn only_workspace_windows_in(dir: &str) -> bool {
    profile_windows(dir) == (true, false)
}

/// `targets` 가운데 프로필 폴더 `dir`의 요청 문맥에 든 탭(UI 스레드, `TabHost::tabs_in_profile`).
fn targets_in_profile(targets: &[String], dir: &str) -> Vec<String> {
    let Some(root) = chromium_root() else { return Vec::new() };
    let want = dir_for(&root, dir).to_string_lossy().into_owned();
    browsers_with_targets()
        .into_iter()
        .filter_map(|(b, t)| t.filter(|t| targets.contains(t) && trimmed(&context_path(&b)) == trimmed(&want)))
        .collect()
}

type TabsDone = Box<dyn FnOnce(Option<Vec<String>>) + Send>;

wrap_task! {
    struct InProfile {
        targets: Vec<String>,
        dir: String,
        done: Arc<Mutex<Option<TabsDone>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(done) = self.done.lock().ok().and_then(|mut d| d.take()) else { return };
            done(Some(targets_in_profile(&self.targets, &self.dir)));
        }
    }
}

/// `TabHost::tabs_in_profile`(어느 스레드에서든): UI 스레드에서 가린다.
pub fn post_tabs_in_profile(targets: Vec<String>, dir: &str, done: TabsDone) {
    let mut task = InProfile::new(targets, dir.to_string(), Arc::new(Mutex::new(Some(done))));
    post_task(ThreadId::UI, Some(&mut task));
}

/// 전역(Local State) 설정의 사용자 프로필 목록(`profile.info_cache`, UI 스레드). 읽지 못하면 None.
fn list_user_profiles() -> Option<Vec<UserProfile>> {
    let global = preference_manager_get_global()?;
    let key = CefString::from("profile.info_cache");
    if global.has_preference(Some(&key)) != 1 {
        return None;
    }
    let mut value = global.preference(Some(&key))?;
    let text = CefString::from(&write_json(Some(&mut value), JsonWriterOptions::default())).to_string();
    let cache: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(from_info_cache(&cache))
}

/// 크롬이 지우는 중인 프로필의 폴더 이름 목록(Local State, `prefs::kProfilesDeleted`): 지우기가 끝나면(또는 다음 시작에 마저 지우면) 빠진다.
const DELETED_PROFILES: &str = "profiles.profile_basenames_deleted";

/// 전역 설정의 지우는 중인 프로필 폴더 이름들(UI 스레드). 읽지 못하면 None.
fn profiles_being_deleted(global: &PreferenceManager) -> Option<Vec<String>> {
    let key = CefString::from(DELETED_PROFILES);
    if global.has_preference(Some(&key)) != 1 {
        return Some(Vec::new());
    }
    let list = global.preference(Some(&key))?.list()?;
    Some((0..list.size()).map(|i| CefString::from(&list.string(i)).to_string()).collect())
}

/// 프로필 폴더 `dir`이 지금 사용자의 프로필인가(UI 스레드): 살아 있는 목록(`profile.info_cache`, 지우는 중이면 크롬이 임시 프로필로 바꿔 목록에서 빠진다)에 있고,
/// 지우는 중인 목록에 없다. 읽지 못하면 None(부른 쪽이 폴더만 본다).
fn profile_listed(dir: &str) -> Option<bool> {
    let listed = list_user_profiles()?.iter().any(|p| p.dir == dir);
    let deleting = profiles_being_deleted(&preference_manager_get_global()?)?.iter().any(|d| d == dir);
    Some(listed && !deleting)
}

/// 사용자의 기본 프로필(`Default`)을 크롬이 지우는 중인가(UI 스레드): 지우는 중인 목록(`profiles.profile_basenames_deleted`)에 있다.
/// 크롬은 프로필을 지우기로 정할 때 이 목록에 넣고, 올라 있던 프로필(기본 프로필은 CEF의 전역 문맥이 늘 쥐고 있다)은 다음 시작에 마저 지운 뒤에야 빼므로
/// 이 실행에서는 끝까지 남는다(`DeleteProfileHelper::CleanUpDeletedProfiles`). 읽지 못하면 아니다.
fn default_profile_being_deleted() -> bool {
    preference_manager_get_global().and_then(|g| profiles_being_deleted(&g)).is_some_and(|l| l.iter().any(|d| d == DEFAULT_DIR))
}

/// 프로필 폴더 `dir`(기본 프로필이 아닌 것)을 지금 쓸 수 있는가: 폴더가 있고, 사용자의 목록에 있으며 지우는 중이 아니다(목록을 읽지 못하면 폴더만 본다).
fn profile_usable(dir: &str, folder: &std::path::Path) -> bool {
    folder.is_dir() && profile_listed(dir) != Some(false)
}

/// 앱이 들고 있는 그 프로필의 문맥을 놓는다(UI 스레드): 사용자가 그 프로필을 지웠다. 문맥을 들고 있으면 크로미움이 그 프로필을 내리지 못해 지우기를 마치지 못한다
/// (CEF가 만든 문맥은 그 프로필의 keep-alive를 쥔다). 기다리던 창 요청은 `PROFILE_GONE`으로 실패한다.
fn drop_context(profile: &str) {
    let Some(entry) = CONTEXTS.with(|c| c.borrow_mut().remove(profile)) else { return };
    tabripple_core::trace::log("profiles: a browser profile the agent used was removed by the user; released its request context");
    for open in entry.waiting {
        (open.done)(Err(gone_error(profile)));
    }
}

fn gone_error(profile: &str) -> String {
    format!("{PROFILE_GONE}the browser profile folder {profile:?} is not one of the user's profiles any more (removed or being removed)")
}

/// 앱이 들고 있는 문맥 가운데 사용자가 지웠거나 지우는 중인 프로필의 것을 놓는다(UI 스레드, 프로필 목록이 바뀔 때).
fn release_gone_profiles() {
    let Some(root) = chromium_root() else { return };
    let held: Vec<String> = CONTEXTS.with(|c| c.borrow().keys().cloned().collect());
    for p in held {
        if !profile_usable(&p, &dir_for(&root, &p)) {
            drop_context(&p);
        }
    }
}

type ProfilesDone = Box<dyn FnOnce(Option<Vec<UserProfile>>) + Send>;

wrap_task! {
    struct ListProfiles {
        done: Arc<Mutex<Option<ProfilesDone>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(done) = self.done.lock().ok().and_then(|mut d| d.take()) else { return };
            done(list_user_profiles());
        }
    }
}

/// `TabHost::user_profiles`(어느 스레드에서든): UI 스레드에서 브라우저가 지금 아는 목록을 읽는다.
pub fn post_user_profiles(done: ProfilesDone) {
    let mut task = ListProfiles::new(Arc::new(Mutex::new(Some(done))));
    post_task(ThreadId::UI, Some(&mut task));
}

/// 크롬 명령(`FrozenCommands::on_chrome_command`, UI 스레드): 사용자가 조작하는(넘겨받은) 작업공간 창이 사용자의 다른 크롬 프로필에 있을 때,
/// 그 창의 새 탭(Cmd+T)은 같은 창에 만들고 그 작업공간의 탭으로 올린다(`Agent::user_opened_tab_beside`). 바꿔 실행했으면(크롬은 원래 명령을 하지 않는다) true.
/// 작업공간 탭이 아닌 창(사용자가 프로필 메뉴로 연 자기 창)과 다른 명령(Cmd+N 등: 그 프로필의 새 창, 사용자의 프로필이다)은 크롬 그대로다.
/// 앱·에이전트가 스스로 실행한 새 탭 명령(`NewTabBeside`)은 건드리지 않는다.
pub fn route_command(browser: &Browser, command: i32) -> bool {
    if command != sys::IDC_NEW_TAB || crate::handler::creating_tab() {
        return false;
    }
    if profile_of_browser(browser).is_none() {
        return false;
    }
    let Some(target) = crate::handler::target_of_browser(browser.identifier()) else { return false };
    if crate::engine::workspace_of_target(&target).is_none() {
        return false;
    }
    post_user_new_tab(target, 0);
    true
}

/// 작업공간 탭 `opener`의 창에 사용자의 새 탭을 만든다(다른 새 탭이 만들어지는 중이면 잠시 뒤 다시, 몇 번까지).
fn post_user_new_tab(opener: String, attempt: u32) {
    let retry = opener.clone();
    let beside = opener.clone();
    crate::handler::new_tab_beside_target(
        &opener,
        Box::new(move |r| match r {
            Ok(id) => {
                if !crate::engine::user_opened_tab_beside(&id, &beside) {
                    tabripple_core::trace::log("profiles: the user's new tab opened, but its workspace ended meanwhile");
                }
            }
            Err(e) if e.starts_with(tabripple_agent::HOST_NOT_READY) && attempt < 15 => {
                let mut task = UserNewTabRetry::new(retry, attempt + 1);
                post_delayed_task(ThreadId::UI, Some(&mut task), 150);
            }
            Err(e) => tabripple_core::trace::log(format!("profiles: the user's new tab in a workspace window could not be opened: {e}")),
        }),
    );
}

wrap_task! {
    struct UserNewTabRetry {
        opener: String,
        attempt: u32,
    }

    impl Task {
        fn execute(&self) {
            post_user_new_tab(self.opener.clone(), self.attempt);
        }
    }
}

/// 두 요청 문맥 폴더가 같은 프로필의 것인가: 같은 폴더이거나 둘 다 사용자의 기본 프로필(데이터 폴더 자체와 그 아래 `Default`)이다. 시크릿 문맥(빈 폴더)은 어느 것과도 아니다.
fn same_profile(a: &str, b: &str, root: &str) -> bool {
    let (ta, tb) = (trimmed(a), trimmed(b));
    !ta.is_empty() && !tb.is_empty() && (ta == tb || (is_users_profile_path(a, root) && is_users_profile_path(b, root)))
}

/// 사용자가 한 일(프로필 메뉴에서 다른 프로필 고르기 등)로 크롬이 "그 프로필의 창"을 찾아 숨은 작업공간 창을 올리려 했다(`hidden_ws`, 어느 스레드에서든).
/// 그 창은 숨긴 채 에이전트의 것으로 두고, 사용자에게는 같은 프로필의 사용자 창을 준다(`users_window_for`). `hidden_browser`는 숨은 창에 든 탭 하나의 브라우저 번호,
/// `newest`는 고를 때 가장 새 브라우저 번호(그 뒤에 숨은 창에 생긴 탭은 크롬이 고르기에 따라 연 페이지일 수 있다), `from_picker`는 프로필 선택 화면에서 고른 것이다.
pub fn post_users_window_for(hidden_browser: i32, newest: i32, from_picker: bool) {
    let waits = if from_picker { CHOSEN_PAGE_WAITS } else { 0 };
    post_task(ThreadId::UI, Some(&mut UsersWindow::new(hidden_browser, newest, waits, 0)));
}

/// 프로필 선택 화면에서 고른 뒤 크롬이 숨은 창에 페이지를 열기를 기다리는 횟수와 간격(밀리초). 크롬은 창을 올린 바로 뒤에 같은 차례에서 연다:
/// 기다리는 것은 앱이 그 탭을 알게 되는 때(메인 프레임 알림, 대상 id)다.
const CHOSEN_PAGE_WAITS: u32 = 5;
const CHOSEN_PAGE_POLL_MS: i64 = 100;

/// UI 스레드. 사용자의 고르기로 크롬이 숨은 창에 페이지를 열었으면(프로필 선택 화면의 "수정": 프로필 관리 화면, `ProfilePickerFlowController::OnSwitchToProfileComplete`
/// → `ShowSettingsSubPage`는 크롬이 찾은 그 프로필의 창, 곧 숨은 창에 연다) 그 프로필의 새 사용자 창에 그 페이지를 열고 숨은 창의 것은 닫는다(`open_chosen_page`).
/// 아니면 숨은 창(`hidden_browser`가 든 창)과 같은 프로필의 사용자 창이 있으면 그 창을 앞으로 가져오고, 없으면 숨은 창의 탭에서 크롬의 "새 창" 명령으로
/// 그 프로필의 새 창을 연다(크롬의 `NewWindow`는 그 탭 프로필의 원래 프로필에 새 창을 연다: 표지 주소가 없는 새 탭 페이지 창이라 사용자 창이 된다).
/// 프로필 선택 화면에서 고른 것이면 그 페이지를 잠시(`waits`번) 기다린다. 다른 새 탭·새 창이 만들어지는 중이면 잠시 뒤 다시 한다(몇 번까지).
fn users_window_for(hidden_browser: i32, newest: i32, waits: u32, attempt: u32) {
    // 사용자가 시킨 일이다: 새 창을 띄우며 크로미움이 요청하는 앱 활성화가 숨은 창 때문에 건 막기에 걸리지 않게 한다
    #[cfg(target_os = "macos")]
    crate::hidden_ws::user_command();
    let browsers = browsers_with_targets();
    let Some((hidden, _)) = browsers.iter().find(|(b, _)| b.identifier() == hidden_browser) else {
        tabripple_core::trace::log("profiles: the hidden workspace window the user's profile choice found is gone; nothing to open");
        return;
    };
    #[cfg(target_os = "macos")]
    match chosen_page(hidden, &browsers, newest) {
        Some((page, url)) if !url.is_empty() => {
            open_chosen_page(hidden_browser, page, url, newest, attempt);
            return;
        }
        // 크롬이 연 페이지의 주소·대상 id를 아직 모르거나, 선택 화면에서 고른 뒤 크롬이 페이지를 열기를 아직 기다린다
        _ if waits > 0 => {
            post_delayed_task(ThreadId::UI, Some(&mut UsersWindow::new(hidden_browser, newest, waits - 1, attempt)), CHOSEN_PAGE_POLL_MS);
            return;
        }
        _ => {}
    }
    let path = context_path(hidden);
    let root = chromium_root().map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
    let users = browsers.iter().find(|(b, t)| b.identifier() != hidden_browser && same_profile(&context_path(b), &path, &root) && in_user_window(b, t.as_deref()));
    #[cfg(target_os = "macos")]
    if let Some((b, _)) = users {
        let w = crate::handler::window_of(b);
        if !w.is_null() {
            tabripple_core::trace::log("profiles: the user's profile choice found a hidden workspace window; raised the user's own window of that profile instead");
            // SAFETY: 사용자 창(NSWindow)에 보내는 표준 메시지, UI(메인) 스레드.
            unsafe {
                let _: () = objc2::msg_send![w, makeKeyAndOrderFront: std::ptr::null::<objc2::runtime::AnyObject>()];
            }
            return;
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = users;
    crate::handler::new_window_from(
        hidden_browser,
        false,
        Box::new(move |r| match r {
            Ok(_) => tabripple_core::trace::log("profiles: the user's profile choice found a hidden workspace window; opened the user's own new window of that profile instead"),
            Err(e) if e.starts_with(tabripple_agent::HOST_NOT_READY) && attempt < 15 => {
                post_delayed_task(ThreadId::UI, Some(&mut UsersWindow::new(hidden_browser, newest, 0, attempt + 1)), 150);
            }
            Err(e) => tabripple_core::trace::log(format!("profiles: the user's own window for the chosen profile could not be opened: {e}")),
        }),
    );
}

wrap_task! {
    struct UsersWindow {
        hidden_browser: i32,
        newest: i32,
        waits: u32,
        attempt: u32,
    }

    impl Task {
        fn execute(&self) {
            users_window_for(self.hidden_browser, self.newest, self.waits, self.attempt);
        }
    }
}

/// 사용자의 고르기 뒤에(`newest`보다 새 번호) 숨은 창(`hidden`이 든 창)에 생긴 탭 가운데 크롬이 고르기에 따라 연 페이지(에이전트의 탭이 아니다)와 그 주소(UI 스레드).
/// 대상 id를 아직 모르면(에이전트가 막 연 탭일 수도 있다) 주소를 빈 글로 돌려 다시 보게 한다. 주소를 아직 모를 때도 빈 글이다.
#[cfg(target_os = "macos")]
fn chosen_page(hidden: &Browser, browsers: &[(Browser, Option<String>)], newest: i32) -> Option<(i32, String)> {
    let window = crate::handler::window_of(hidden);
    if window.is_null() {
        return None;
    }
    let (b, t) = browsers.iter().find(|(b, _)| b.identifier() > newest && crate::handler::window_of(b) == window)?;
    let Some(t) = t else { return Some((b.identifier(), String::new())) };
    if crate::engine::is_agent_tab(t) {
        return None;
    }
    let real = |u: String| (!u.is_empty() && u != "about:blank").then_some(u);
    let url = b
        .main_frame()
        .and_then(|f| real(CefString::from(&f.url()).to_string()))
        .or_else(|| b.host().and_then(|h| h.visible_navigation_entry()).and_then(|e| real(CefString::from(&e.url()).to_string())))
        .unwrap_or_default();
    Some((b.identifier(), url))
}

/// 크롬이 고르기에 따라 숨은 창에 연 페이지(브라우저 번호 `page`, 주소 `url`)를 사용자에게 준다(UI 스레드): 숨은 창의 탭에서 크롬의 "새 창" 명령으로 그 프로필의
/// 새 사용자 창을 열고 그 첫 탭에 `url`을 연 뒤, 숨은 창의 그 탭을 닫는다(`ShowChosenPage`). 사용자는 새 탭 페이지가 아니라 고른 페이지(프로필 관리 화면 등)를 본다.
#[cfg(target_os = "macos")]
fn open_chosen_page(hidden_browser: i32, page: i32, url: String, newest: i32, attempt: u32) {
    crate::handler::new_window_from(
        hidden_browser,
        false,
        Box::new(move |r| match r {
            Ok(target) => {
                post_task(ThreadId::UI, Some(&mut ShowChosenPage::new(target, url, page)));
            }
            Err(e) if e.starts_with(tabripple_agent::HOST_NOT_READY) && attempt < 15 => {
                post_delayed_task(ThreadId::UI, Some(&mut UsersWindow::new(hidden_browser, newest, 0, attempt + 1)), 150);
            }
            Err(e) => tabripple_core::trace::log(format!("profiles: the user's own window for the chosen profile's page could not be opened: {e}")),
        }),
    );
}

wrap_task! {
    struct ShowChosenPage {
        target: String,
        url: String,
        page: i32,
    }

    impl Task {
        fn execute(&self) {
            let browsers = browsers_with_targets();
            let Some(frame) = browsers.iter().find(|(_, t)| t.as_deref() == Some(self.target.as_str())).and_then(|(b, _)| b.main_frame()) else {
                tabripple_core::trace::log("profiles: the user's new window for the chosen profile closed before its page could be opened");
                return;
            };
            frame.load_url(Some(&CefString::from(self.url.as_str())));
            if let Some(host) = browsers.iter().find(|(b, _)| b.identifier() == self.page).and_then(|(b, _)| b.host()) {
                host.close_browser(1);
            }
            tabripple_core::trace::log("profiles: the user's profile choice opened a page in a hidden workspace window; opened it in the user's own new window of that profile instead");
        }
    }
}

/// 크롬의 세션 시작 설정(1 = 이어서 열기, 5 = 새 탭 페이지).
const RESTORE_PREF: &str = "session.restore_on_startup";
const RESTORE_LAST: i32 = 1;
const RESTORE_NEW_TAB: i32 = 5;

/// 프로필 폴더의 `Preferences` 글에서 사용자의 시작 설정(정한 적 없으면 None).
fn restore_pref_in(preferences: &str) -> Option<i32> {
    let v: serde_json::Value = serde_json::from_str(preferences).ok()?;
    v.pointer("/session/restore_on_startup").and_then(serde_json::Value::as_i64).and_then(|n| i32::try_from(n).ok())
}

/// 문맥의 지금 시작 설정(UI 스레드). 읽지 못하면 None.
fn live_restore(context: &RequestContext) -> Option<i32> {
    let key = CefString::from(RESTORE_PREF);
    if context.has_preference(Some(&key)) != 1 {
        return None;
    }
    context.preference(Some(&key)).map(|v| v.int())
}

/// 사용자가 정한 시작 설정(UI 스레드, 살아 있는 값): 기본값이 아닌 값으로 적혀 있으면 그 값, 아니면 None(정한 적 없다, 되돌릴 때 크롬 기본으로).
fn users_live_restore(context: &RequestContext) -> Option<i32> {
    let set = context.all_preferences(0).is_some_and(|all| all.dictionary(Some(&CefString::from("session"))).is_some_and(|s| s.has_key(Some(&CefString::from("restore_on_startup"))) == 1));
    if set { live_restore(context) } else { None }
}

thread_local! {
    /// 이 실행에서 프로필 폴더마다 그 프로필의 탭이 닫힐 때 읽어 둔 사용자의 시작 설정(살아 있는 값, `browser_closed`).
    static LIVE_RESTORE: RefCell<HashMap<String, Option<i32>>> = RefCell::new(HashMap::new());
}

/// 이 실행에서 읽어 둔 그 프로필의 살아 있는 시작 설정(읽은 적 없으면 None, 읽었는데 정한 적 없으면 Some(None)).
fn remembered_restore(profile: &str) -> Option<Option<i32>> {
    LIVE_RESTORE.with(|m| m.borrow().get(profile).copied())
}

/// 브라우저(탭)가 닫혔다(UI 스레드, `Handler::browser_destroyed`: 핸들러를 잠근 채 부르므로 여기서 핸들러를 잠그지 않는다).
/// 기본 프로필이 아닌 프로필의 탭이면 그 프로필의 살아 있는 시작 설정을 적어 두고(마지막 창이 닫힌 뒤 앱이 그 프로필의 문맥을 처음 만들 때 되돌릴 값),
/// "지난번 열린 프로필"을 다시 본다: 사용자가 그 프로필의 마지막 자기 창을 닫아 숨김 작업공간 창만 남았으면 그 프로필을 뺀다(크롬은 창이 남았으니 목록을 고치지 않는다).
pub fn browser_closed(browser: &Browser) {
    let Some(dir) = profile_of_browser(browser) else { return };
    // 끝내는 중에는 읽지 않는다: 이 실행에서 그 문맥을 다시 만들 일이 없다(탭이 하나씩 닫히며 모든 설정을 여러 번 직렬화하지 않게)
    if !crate::handler::quit_requested() {
        if let Some(context) = browser.host().and_then(|h| h.request_context()) {
            let live = users_live_restore(&context);
            LIVE_RESTORE.with(|m| m.borrow_mut().insert(dir, live));
        }
    }
    post_scrub();
}

/// 시작 설정을 되돌려도 되는가: 지금 값이 CEF가 문맥을 만들며 써 넣은 값이나 앱이 창을 만드는 동안 둔 값("새 탭 페이지")일 때만.
/// 그 사이 다른 값이 됐으면(사용자나 동기화가 더 새로 바꿨다) 앱이 든 값이 더 오래된 것이므로 쓰지 않는다.
fn may_put_back(live: Option<i32>) -> bool {
    live == Some(RESTORE_NEW_TAB)
}

/// 시작 설정을 사용자의 값 `value`로 되돌린다(UI 스레드): 정한 적 없으면(None) 크롬 기본으로, 정한 값이면 그 값으로. 지금 값과 같으면 쓰지 않는다.
/// 지금 값이 앱·CEF가 둔 "새 탭 페이지"가 아니면 더 새 값이므로 쓰지 않는다(`may_put_back`).
fn put_back_restore(context: &RequestContext, value: Option<i32>) {
    let live = live_restore(context);
    if value.is_some() && live == value {
        return;
    }
    if !may_put_back(live) {
        tabripple_core::trace::log("profiles: the profile's startup setting changed after the app opened its window; left the newer value");
        return;
    }
    match value {
        Some(v) => crate::privacy::set_all(context, &[(RESTORE_PREF, crate::privacy::Pref::Int(v))], "browser profile"),
        None => crate::privacy::reset_pref(context, RESTORE_PREF, "browser profile"),
    }
}

wrap_task! {
    struct OpenProfileWindow {
        profile: String,
        url: String,
        bounds: (i64, i64, i64, i64),
        done: Arc<Mutex<Option<Done>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(done) = self.done.lock().ok().and_then(|mut d| d.take()) else { return };
            open_window(&self.profile, Open { url: self.url.clone(), bounds: self.bounds, done });
        }
    }
}

/// 에이전트의 요청(`TabHost::open_profile_window`)을 UI 스레드로 넘긴다.
pub fn post_open_window(profile: &str, url: &str, bounds: (i64, i64, i64, i64), done: Done) {
    let mut task = OpenProfileWindow::new(profile.to_string(), url.to_string(), bounds, Arc::new(Mutex::new(Some(done))));
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct CancelOpen {
        url: String,
    }

    impl Task {
        fn execute(&self) {
            cancel_open(&self.url);
        }
    }
}

/// 에이전트가 창 만들기를 그만뒀다(숨김 예약을 창이 가져가지 못한 채 거뒀다, 첫 탭 주소 `url`): 문맥이 준비되기를 기다리는 그 창 요청이 있으면 버린다.
/// 이미 만들기를 시작한 창은 늦게 나타나도 숨김 정책이 숨기고 닫는다(`hidden_ws`의 거둔 예약).
pub fn post_cancel_open(url: &str) {
    let mut task = CancelOpen::new(url.to_string());
    post_task(ThreadId::UI, Some(&mut task));
}

/// UI 스레드. 기다리는 창 요청 가운데 첫 탭 주소가 `url`인 것을 빼고 실패로 답한다.
fn cancel_open(url: &str) {
    let dropped: Vec<Open> = CONTEXTS.with(|c| {
        let mut c = c.borrow_mut();
        let mut out = Vec::new();
        for e in c.values_mut() {
            let (gone, keep): (Vec<Open>, Vec<Open>) = std::mem::take(&mut e.waiting).into_iter().partition(|o| o.url == url);
            e.waiting = keep;
            out.extend(gone);
        }
        out
    });
    for open in dropped {
        tabripple_core::trace::log("profiles: a workspace window request was cancelled before its profile was ready; no window is opened");
        (open.done)(Err("the request was cancelled".into()));
    }
}

/// 크로미움의 사용자 데이터 폴더(`root_cache_path`, `main.rs`의 `profile_dir`).
/// 전역 문맥의 `cache_path`는 쓰지 않는다: 크롬 런타임에서는 그 값이 `<데이터 폴더>/Default`(사용자 프로필 폴더)라서 그 아래 폴더는 `root_cache_path` 바로 아래가 아니다.
fn chromium_root() -> Option<std::path::PathBuf> {
    Some(crate::profile_dir())
}

/// UI 스레드. 프로필 폴더 `profile`의 문맥을 (없으면 만들어) 쓰고, 준비됐으면 창을 만들고, 아직이면 준비될 때 만든다. 폴더가 없으면 만들지 않고 거절한다.
/// 사용자가 그 프로필을 지웠거나 지우는 중이면(앱이 문맥을 이미 들고 있어도) 거절하고 그 문맥을 놓는다(`PROFILE_GONE`).
/// `DEFAULT_DIR`이면 사용자의 기본 프로필(앱의 전역 요청 문맥)에 만든다: 크롬의 "마지막으로 쓴 프로필"에 기대지 않는다.
fn open_window(profile: &str, open: Open) {
    if profile == DEFAULT_DIR {
        // 사용자가 다른 프로필을 둔 채 프로필 선택 화면에서 기본 프로필을 지웠으면(지우기는 앱을 끝낼 때 마친다) CEF의 전역 문맥은 지우는 중인 그 프로필을 아직 가리킨다:
        // 거기에 창을 만들면 크롬이 앱을 멈춘다(`CreateBrowserWindow`의 CHECK: 지우는 중인 프로필에는 창을 만들지 않는다). 만들지 않고 거절한다
        if default_profile_being_deleted() {
            tabripple_core::trace::log("profiles: the user's default browser profile is being removed; no workspace window is opened in it");
            (open.done)(Err(gone_error(DEFAULT_DIR)));
            return;
        }
        let Some(context) = request_context_get_global_context() else {
            (open.done)(Err("the browser's default request context is not available".into()));
            return;
        };
        // 시작 설정을 건드리지 않는다: 기본 프로필의 크롬 세션은 탭리플이 다룬다(`restore.rs`, `exitmark::drop_chromium_session`). 예전의 CDP 길과 같다
        create_browser(context, open);
        return;
    }
    if !valid_dir_name(profile) {
        (open.done)(Err(format!("{profile:?} is not a browser profile folder the agent can open")));
        return;
    }
    let Some(root) = chromium_root() else {
        (open.done)(Err("the browser's data folder is unknown".into()));
        return;
    };
    let dir = dir_for(&root, profile);
    if !profile_usable(profile, &dir) {
        tabripple_core::trace::log("profiles: the requested browser profile is no longer one of the user's profiles; no window is opened");
        drop_context(profile);
        (open.done)(Err(gone_error(profile)));
        return;
    }
    let ready = CONTEXTS.with(|c| c.borrow().get(profile).map(|e| e.ready));
    match ready {
        Some(Some(true)) => {
            let context = CONTEXTS.with(|c| c.borrow().get(profile).map(|e| e.context.clone()));
            if let Some(context) = context {
                create_browsers(&context, &dir.to_string_lossy(), vec![open], None);
            }
        }
        Some(Some(false)) => (open.done)(Err(format!("the browser could not open profile {profile:?} on disk"))),
        Some(None) => CONTEXTS.with(|c| {
            if let Some(e) = c.borrow_mut().get_mut(profile) {
                e.waiting.push(open);
            }
        }),
        None => {
            // 프로필은 사용자가 만든다: 폴더가 없으면 CEF에 맡기지 않는다(맡기면 CEF가 그 자리에 새 프로필을 만든다)
            if !dir.is_dir() {
                tabripple_core::trace::log("profiles: the requested browser profile folder does not exist; no profile is created");
                (open.done)(Err(format!("the browser profile folder {profile:?} does not exist; TabRipple does not create profiles")));
                return;
            }
            let path = dir.to_string_lossy().into_owned();
            // 그 프로필에 열린 창이 있으면 크롬이 만든 그 프로필의 문맥이 살아 있어 CEF는 그것을 함께 쓰고 시작 설정을 써 넣지 않는다.
            // 열린 창이 없으면 이 문맥이 그 프로필의 첫 문맥일 수 있어 CEF가 시작 설정을 써 넣는다: 되돌릴 사용자의 값을 먼저 정해 둔다.
            // 이 실행에서 그 프로필의 창이 닫힐 때 읽어 둔 살아 있는 값이 있으면 그것(크롬은 `Preferences`를 몇 초 늦게 쓰므로 사용자가 방금 바꾼 값은 파일에 아직 없을 수 있다),
            // 없으면(이 실행에서 그 프로필의 창이 없었다: 바꿀 화면도 없었다) 파일의 값
            let shared = profile_has_window(&path);
            let overwritten = (!shared).then(|| remembered_restore(profile).unwrap_or_else(|| std::fs::read_to_string(dir.join("Preferences")).ok().as_deref().and_then(restore_pref_in)));
            let settings = RequestContextSettings {
                cache_path: CefString::from(path.as_str()),
                // 0이면 CEF가 처음 만드는 문맥에 "새 탭 페이지"를 써 넣는다(크롬이 프로필 메뉴로 만든 문맥과 같다): 첫 창이 사용자의 지난 세션을 되살리지 않는다.
                // 사용자의 값은 첫 창을 만든 뒤 되돌린다(`create_browsers`)
                persist_session_cookies: 0,
                ..Default::default()
            };
            let generation = NEXT_CONTEXT.with(|n| n.replace(n.get() + 1));
            let mut handler = ProfileContextHandler::new(profile.to_string(), generation);
            let Some(context) = request_context_create_context(Some(&settings), Some(&mut handler)) else {
                (open.done)(Err("the browser could not create a request context for the profile".into()));
                return;
            };
            tabripple_core::trace::log(format!("profiles: opening the request context of a user's browser profile ({})", if shared { "the profile has open windows" } else { "no open window in it" }));
            CONTEXTS.with(|c| c.borrow_mut().insert(profile.to_string(), Entry { context, ready: None, waiting: vec![open], overwritten, generation }));
            // 크로미움이 그 프로필을 이미 올려 두었으면 준비 알림이 만들기 호출 안에서(항목을 넣기 전에) 왔다: 지금 처리한다
            if EARLY_READY.with(|e| e.borrow_mut().remove(&(profile.to_string(), generation))) {
                context_ready(profile, generation);
            }
        }
    }
}

/// 준비된 문맥이 바로 그 프로필 폴더의 디스크 프로필인가: 문맥의 폴더가 그 폴더와 같고 폴더가 있다.
/// CEF는 폴더가 데이터 폴더 바로 아래가 아니거나 쓸 수 없는 경로면 폴더를 비우고 메모리 프로필을 만든다(모듈 설명).
fn on_disk(context: &RequestContext, expected: &std::path::Path) -> bool {
    let got = CefString::from(&context.cache_path()).to_string();
    trimmed(&got) == trimmed(&expected.to_string_lossy()) && expected.is_dir()
}

/// 문맥이 준비됐다(UI 스레드): 디스크 프로필인지 보고 기다리던 창을 만들거나 실패로 답한다.
fn context_ready(profile: &str, generation: u64) {
    match CONTEXTS.with(|c| c.borrow().get(profile).map(|e| e.generation)) {
        None => {
            // 만들기 호출이 아직 돌아오지 않았다(이미 올라 있던 프로필은 알림이 그 안에서 바로 온다): 항목을 넣은 뒤 처리한다.
            // 버린 문맥의 늦은 알림이면 그 번호의 항목은 다시 생기지 않으므로 쓰이지 않는다
            EARLY_READY.with(|e| e.borrow_mut().insert((profile.to_string(), generation)));
            return;
        }
        // 버린 문맥(메모리 프로필로 물러섬, 지운 프로필)의 늦은 알림: 지금 문맥의 것이 아니다
        Some(g) if g != generation => return,
        Some(_) => {}
    }
    let Some(root) = chromium_root() else { return };
    let dir = dir_for(&root, profile);
    let (context, waiting, overwritten) = CONTEXTS.with(|c| {
        let mut c = c.borrow_mut();
        let Some(e) = c.get_mut(profile) else { return (None, Vec::new(), None) };
        (Some(e.context.clone()), std::mem::take(&mut e.waiting), e.overwritten.take())
    });
    let Some(context) = context else { return };
    let disk = on_disk(&context, &dir);
    CONTEXTS.with(|c| {
        if let Some(e) = c.borrow_mut().get_mut(profile) {
            e.ready = Some(disk);
        }
    });
    if !disk {
        tabripple_core::trace::log("profiles: the browser did not open the profile on disk (it fell back to an in-memory profile); no window is opened in it");
        // 다음 요청은 문맥을 새로 만들어 다시 해 본다(메모리 프로필로 물러선 문맥은 버린다)
        CONTEXTS.with(|c| c.borrow_mut().remove(profile));
        for open in waiting {
            (open.done)(Err(format!("the browser could not open profile {profile:?} on disk")));
        }
        return;
    }
    create_browsers(&context, &dir.to_string_lossy(), waiting, overwritten);
}

/// 크롬 스타일 창들을 만든다(UI 스레드, 동기 생성). 첫 탭은 숨김 예약의 표지 주소라 숨김 정책이 첫 표시 전에 창을 숨긴다.
/// 크롬 스스로의 세션 복원을 막되 사용자의 시작 설정은 남긴다(모듈 설명): 그 프로필에 열린 창이 없으면 만드는 동안만 "새 탭 페이지"로 두고 만든 뒤 사용자의 값으로 되돌린다.
/// `overwritten`은 앱이 처음 만든 문맥이라 CEF가 써 넣기 전의 사용자의 값이다(만들 창이 없어도 되돌린다).
fn create_browsers(context: &RequestContext, path: &str, opens: Vec<Open>, overwritten: Option<Option<i32>>) {
    let first = !opens.is_empty() && !profile_has_window(path);
    let users_value = overwritten.or_else(|| first.then(|| live_restore(context)));
    if first && live_restore(context) == Some(RESTORE_LAST) {
        crate::privacy::set_all(context, &[(RESTORE_PREF, crate::privacy::Pref::Int(RESTORE_NEW_TAB))], "browser profile");
    }
    for open in opens {
        create_browser(context.clone(), open);
    }
    if let Some(v) = users_value {
        put_back_restore(context, v);
    }
}

/// 작업공간 창을 만들 때 CEF에 넘기는 `extra_info`의 열쇠: 참이면 그 창(과 그 창에서 열린 팝업)을 크롬의 세션 복원에서 뺀다
/// (`Browser::CreateParams::omit_from_session_restore`). 이 열쇠를 읽는 것은 탭리플의 CEF 패치(`scripts/patches/chromium/0002-…`)다:
/// 패치 없이 빌드한 CEF는 이 값을 렌더러에 넘기기만 하고 무시한다(그때 에이전트 창은 그 프로필의 크롬 세션에 든다, 문서 3절).
pub const OMIT_FROM_SESSION_RESTORE: &str = "tabripple_omit_from_session_restore";

/// 작업공간 창을 만드는 동기 호출 `f`를 그 안의 앱 활성화를 막은 채 돌린다(macOS: `hidden_ws::creating_workspace_window`). 다른 플랫폼은 그대로 부른다.
fn quietly_creating<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "macos")]
    return crate::hidden_ws::creating_workspace_window(f);
    #[cfg(not(target_os = "macos"))]
    f()
}

/// 크롬 스타일 창 하나를 만든다(동기: 돌아왔을 때 크롬은 그 창을 이미 세션에 열린 창으로 적었다, 패치한 CEF면 세션에서 빠진 창이다).
fn create_browser(mut context: RequestContext, open: Open) {
    let Some(mut client) = crate::openurl::client() else {
        (open.done)(Err("the app is not ready to open windows yet".into()));
        return;
    };
    let (x, y, w, h) = open.bounds;
    let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let window_info = WindowInfo { runtime_style: RuntimeStyle::CHROME, bounds: Rect { x: clamp(x), y: clamp(y), width: clamp(w), height: clamp(h) }, ..Default::default() };
    let url = CefString::from(open.url.as_str());
    let mut extra = dictionary_value_create();
    if let Some(d) = &extra {
        d.set_bool(Some(&CefString::from(OMIT_FROM_SESSION_RESTORE)), 1);
    }
    // 크롬 스타일 창은 이 호출 안에서 탭을 넣기 전에 먼저 보이며 앱부터 활성화한다: 그 활성화가 사용자가 쓰던 앱을 밀어내지 않게 막는다(`quietly_creating`)
    let made = quietly_creating(|| browser_host_create_browser_sync(Some(&window_info), Some(&mut client), Some(&url), Some(&BrowserSettings::default()), extra.as_mut(), Some(&mut context)));
    (open.done)(if made.is_some() { Ok(()) } else { Err("the browser refused to create the window".into()) });
}

wrap_request_context_handler! {
    struct ProfileContextHandler {
        profile: String,
        generation: u64,
    }

    impl RequestContextHandler {
        // 사용자의 프로필이 원래 받는 것(집에 전화하기 줄이기 설정)과 스킴 처리기를 걸고 기다리던 창을 만든다
        fn on_request_context_initialized(&self, request_context: Option<&mut RequestContext>) {
            if let Some(context) = request_context {
                crate::privacy::apply_profile_prefs(context);
                crate::scheme::register_factories_on(context);
                // 그 프로필의 크롬 "항상 활성 상태로 유지할 사이트"도 탭리플 목록으로 한 번 옮긴다(`memsave`, 프로필마다 한 번)
                crate::memsave::profile_opened(context);
            }
            context_ready(&self.profile, self.generation);
        }

        // 브라우저 없는 요청(서비스 워커 등)에도 사용자 프로필과 같은 `tabripple://` 검사를 건다(`guard.rs`)
        fn resource_request_handler(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            is_navigation: i32,
            is_download: i32,
            request_initiator: Option<&CefString>,
            disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            crate::guard::GuardContextHandler::new().resource_request_handler(browser, frame, request, is_navigation, is_download, request_initiator, disable_default_handling)
        }
    }
}

/// "마지막으로 쓴 프로필"이 `now`로 바뀌었다: 받아들이면 None, 숨김 작업공간 창만 있는 프로필이라 되돌려야 하면 되돌릴 값.
/// 받아들인 값 그대로, 사용자가 자기 창으로 쓰는 프로필(`user_uses`, 기본 프로필도 같다: CEF가 기본 프로필의 숨김 작업공간 창을 보이며 활성 창으로 적어도 바뀐다)은 받아들인다.
/// 되돌릴 값은 앞서 받아들인 값(없으면 기본 프로필)이다. 그 프로필을 지금 쓸 수 없으면(`usable`: 사용자가 지웠다. 크롬은 지운 프로필 대신 다른 프로필을 적는다)
/// 크롬의 값을 받아들인다: 지운 프로필로 되돌리면 크롬이 다음 시작에 없는 프로필을 열려 한다.
pub fn last_used_fix(now: &str, accepted: Option<&str>, user_uses: impl Fn(&str) -> bool, usable: impl Fn(&str) -> bool) -> Option<String> {
    if now.is_empty() || Some(now) == accepted || user_uses(now) {
        return None;
    }
    let back = accepted.filter(|a| !a.is_empty()).unwrap_or(DEFAULT_DIR);
    (back != now && usable(back)).then(|| back.to_string())
}

/// "지난번 열린 프로필" 목록 `list`(바뀌었거나, 창이 닫혀 다시 본다)에서 사용자가 자기 창으로 쓰지 않는데 숨김 작업공간 창 때문에 든 프로필을 뺀 목록(바꿀 것이 없으면 None).
/// 기본 프로필과 사용자가 자기 창으로 쓰는 프로필(`user_uses`)은 남는다. 앞서 받아들인 항목도 남되(켜질 때의 목록은 지난 실행의 사용자의 것이다),
/// 지금 그 프로필에 열린 창이 작업공간 창뿐이면(`agent_only`: 사용자가 그 프로필의 마지막 자기 창을 닫았다) 뺀다: 크롬은 창이 남아 목록을 고치지 않는다.
/// 앞서 이 길이 뺀 프로필(`removed`)에 사용자가 다시 자기 창을 열었으면 목록 끝에 다시 넣는다: 숨김 작업공간 창이 그 프로필에 남아 있어 크롬의 창 수는 0이 된 적이 없으므로
/// 크롬은 다시 넣지 않는다(`ProfileManager::OnBrowserOpened`는 그 프로필의 첫 창일 때만 넣는다).
pub fn last_active_fix(list: &[String], accepted: &[String], removed: &[String], user_uses: impl Fn(&str) -> bool, agent_only: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let mut kept: Vec<String> = list.iter().filter(|n| n.as_str() == DEFAULT_DIR || user_uses(n) || (accepted.contains(n) && !agent_only(n))).cloned().collect();
    for r in removed {
        if !kept.contains(r) && user_uses(r) {
            kept.push(r.clone());
        }
    }
    (kept != list).then_some(kept)
}

const LAST_USED: &str = "profile.last_used";
const LAST_ACTIVE: &str = "profile.last_active_profiles";

/// 전역(Local State) 설정의 두 값을 읽는다(UI 스레드).
fn read_local_state(global: &PreferenceManager) -> (Option<String>, Vec<String>) {
    let used_key = CefString::from(LAST_USED);
    let used = (global.has_preference(Some(&used_key)) == 1).then(|| global.preference(Some(&used_key)).map(|v| CefString::from(&v.string()).to_string()).unwrap_or_default());
    let active_key = CefString::from(LAST_ACTIVE);
    let active = (global.has_preference(Some(&active_key)) == 1)
        .then(|| global.preference(Some(&active_key)).and_then(|v| v.list()))
        .flatten()
        .map(|l| (0..l.size()).map(|i| CefString::from(&l.string(i)).to_string()).collect())
        .unwrap_or_default();
    (used, active)
}

/// 두 값이 숨김 작업공간 창 때문에 바뀌었으면 되돌린다(UI 스레드). 받아들인 값을 새로 적는다.
fn scrub_local_state() {
    let Some(global) = preference_manager_get_global() else { return };
    let (used, active) = read_local_state(&global);
    let (accepted_used, accepted_active) = ACCEPTED.with(|a| a.borrow().clone());
    let mut final_used = used.clone();
    if let Some(now) = &used {
        if let (Some(fix), Some(mut value)) = (last_used_fix(now, accepted_used.as_deref(), user_has_window_in, listed_and_kept), value_create()) {
            value.set_string(Some(&CefString::from(fix.as_str())));
            let mut error = CefString::from("");
            if global.set_preference(Some(&CefString::from(LAST_USED)), Some(&mut value), Some(&mut error)) == 1 {
                tabripple_core::trace::log("profiles: the last used profile was one only a hidden workspace window uses; set back");
                final_used = Some(fix);
            } else {
                tabripple_core::trace::log(format!("profiles: could not reset the last used profile: {error}"));
            }
        }
    }
    let mut final_active = active.clone();
    let removed = REMOVED_ACTIVE.with(|r| r.borrow().clone());
    if let Some(kept) = last_active_fix(&active, &accepted_active, &removed, user_has_window_in, only_workspace_windows_in) {
        if let (Some(mut new_list), Some(mut value)) = (list_value_create(), value_create()) {
            new_list.set_size(kept.len());
            for (i, n) in kept.iter().enumerate() {
                new_list.set_string(i, Some(&CefString::from(n.as_str())));
            }
            value.set_list(Some(&mut new_list));
            let mut error = CefString::from("");
            if global.set_preference(Some(&CefString::from(LAST_ACTIVE)), Some(&mut value), Some(&mut error)) == 1 {
                REMOVED_ACTIVE.with(|r| {
                    let mut r = r.borrow_mut();
                    for n in active.iter().filter(|n| !kept.contains(n)) {
                        if !r.contains(n) {
                            r.push(n.clone());
                        }
                    }
                });
                final_active = kept;
            } else {
                tabripple_core::trace::log(format!("profiles: could not clean the last active profiles: {error}"));
            }
        }
    }
    // 목록에 있는 프로필(다시 넣었거나 크롬이 넣었다)은 더 이상 "뺀 프로필"이 아니다
    REMOVED_ACTIVE.with(|r| r.borrow_mut().retain(|n| !final_active.contains(n)));
    ACCEPTED.with(|a| *a.borrow_mut() = (final_used, final_active));
}

/// 사용자 창이 처음 보였다(UI 스레드, `hidden_ws`가 창을 사용자 창으로 정할 때): 앞서 "지난번 열린 프로필"에서 뺀 프로필이 있으면 다시 본다
/// (그 프로필에 사용자가 다시 창을 열었으면 목록에 다시 넣는다, `last_active_fix`).
pub fn user_window_shown() {
    if REMOVED_ACTIVE.with(|r| !r.borrow().is_empty()) {
        post_scrub();
    }
}

thread_local! {
    /// 두 값을 고치는 일을 이미 다음 차례로 넘겨 두었다(알림이 여러 번 와도 한 번만 고친다).
    static SCRUB_POSTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

wrap_task! {
    struct ScrubLocalState;

    impl Task {
        fn execute(&self) {
            SCRUB_POSTED.with(|s| s.set(false));
            // 감시를 걸기 전(켜지는 중)에는 받아들인 값이 아직 없다: 고치지 않는다
            if WATCHES.with(|w| w.borrow().is_empty()) {
                return;
            }
            release_gone_profiles();
            scrub_local_state();
        }
    }
}

/// 두 값 고치기와 지운 프로필의 문맥 놓기를 UI 스레드의 다음 차례로 넘긴다(이미 넘겼으면 한 번만, 어느 일 안에서든: 핸들러를 잠근 채 불러도 된다).
fn post_scrub() {
    if SCRUB_POSTED.with(|s| s.replace(true)) {
        return;
    }
    let mut task = ScrubLocalState::new();
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_preference_observer! {
    struct LocalStateWatch;

    impl PreferenceObserver {
        // 바뀐 알림 안에서는 고치지 않고 다음 차례로 넘긴다(UI 스레드): 알림 안에서 같은 값을 쓰면 CEF가 그 값의 관찰자 목록을 도는 중에
        // 다시 알림을 보내는데, 크로미움(맥 빌드)의 관찰자 목록은 도는 중에 다시 들어오는 것을 막아(`ObserverListReentrancyPolicy::kDisallowReentrancy`) 앱이 멈춘다.
        // 넘긴 차례는 지금 쌓인 일 바로 뒤에 돈다. 고치면서 생긴 알림은 고친 값을 다시 볼 뿐이다(받아들인 값이라 쓰지 않는다)
        fn on_preference_changed(&self, _name: Option<&CefString>) {
            post_scrub();
        }
    }
}

/// 켜질 때의 두 값을 받아들인 값으로 적고(지난 실행의 사용자의 값이다), 그 뒤로 바뀔 때마다 숨김 작업공간 창 때문인지 본다(UI 스레드, CEF 문맥이 준비된 뒤).
/// 프로필 목록(`profile.info_cache`)과 지우는 중인 프로필 목록이 바뀔 때도 본다: 사용자가 지운 프로필의 문맥을 놓는다(`release_gone_profiles`).
pub fn guard_local_state() {
    let Some(global) = preference_manager_get_global() else { return };
    let start = read_local_state(&global);
    ACCEPTED.with(|a| *a.borrow_mut() = start);
    for name in [LAST_USED, LAST_ACTIVE, "profile.info_cache", DELETED_PROFILES] {
        let mut observer = LocalStateWatch::new();
        if let Some(reg) = global.add_preference_observer(Some(&CefString::from(name)), Some(&mut observer)) {
            WATCHES.with(|w| w.borrow_mut().push(reg));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/Users/x/Library/Application Support/TabRipple Desktop";

    /// 사용자 계정(기본 프로필)의 탭은 전역 문맥의 폴더나 그 아래 `Default`의 탭뿐이다. 사용자의 다른 크롬 프로필은 아니다.
    #[test]
    fn only_the_default_profile_is_the_users_account() {
        assert!(is_users_profile_path(ROOT, ROOT));
        assert!(is_users_profile_path(&format!("{ROOT}/"), ROOT));
        assert!(is_users_profile_path(&format!("{ROOT}/Default"), ROOT));
        for other in ["", "/elsewhere", &format!("{ROOT}/Profile 1"), &format!("{ROOT}/Defaults"), &format!("{ROOT}2")] {
            assert!(!is_users_profile_path(other, ROOT), "{other:?}");
        }
        assert!(!is_users_profile_path("", ""));
    }

    /// 요청 문맥의 폴더가 데이터 폴더 바로 아래의 기본 프로필이 아닌 프로필 폴더일 때만 그 폴더 이름이다.
    #[test]
    fn a_context_folder_names_a_profile_only_directly_under_the_data_folder() {
        assert_eq!(profile_dir_of_path(&format!("{ROOT}/Profile 1"), ROOT).as_deref(), Some("Profile 1"));
        assert_eq!(profile_dir_of_path(&format!("{ROOT}/Profile 1/"), &format!("{ROOT}/")).as_deref(), Some("Profile 1"));
        for other in ["", ROOT, &format!("{ROOT}/Default"), &format!("{ROOT}/Default/x"), &format!("{ROOT}2/Profile 1"), "/elsewhere/Profile 1"] {
            assert_eq!(profile_dir_of_path(other, ROOT), None, "{other:?}");
        }
        assert_eq!(profile_dir_of_path("/Profile 1", ""), None, "an unknown data folder names nothing");
    }

    /// 사용자의 시작 설정은 프로필의 `Preferences`에서 읽는다(정한 적 없으면 None).
    #[test]
    fn the_users_startup_setting_is_read_from_the_profile_preferences() {
        assert_eq!(restore_pref_in(r#"{"session":{"restore_on_startup":1,"startup_urls":[]}}"#), Some(1));
        assert_eq!(restore_pref_in(r#"{"session":{"restore_on_startup":4}}"#), Some(4));
        assert_eq!(restore_pref_in(r#"{"session":{}}"#), None);
        assert_eq!(restore_pref_in(r#"{"profile":{"name":"회사"}}"#), None);
        assert_eq!(restore_pref_in("not json"), None);
    }

    /// "마지막으로 쓴 프로필": 숨김 작업공간 창만 있는 프로필로 바뀌면 앞서 받아들인 값으로 되돌린다. 사용자가 자기 창으로 쓰는 프로필, 기본 프로필은 받아들인다.
    #[test]
    fn the_last_used_profile_follows_the_users_own_windows_only() {
        let users = |d: &str| d == "Profile 2";
        let all = |_: &str| true;
        assert_eq!(last_used_fix("Profile 1", Some("Default"), users, all).as_deref(), Some("Default"), "only the agent's hidden window is in Profile 1");
        assert_eq!(last_used_fix("Profile 1", Some("Profile 2"), users, all).as_deref(), Some("Profile 2"), "back to the profile the user used last");
        assert_eq!(last_used_fix("Profile 1", None, users, all).as_deref(), Some("Default"));
        assert_eq!(last_used_fix("Profile 2", Some("Default"), users, all), None, "the user uses Profile 2 in their own window");
        assert_eq!(last_used_fix("Profile 1", Some("Profile 1"), users, all), None, "already accepted (e.g. the value at start)");
        // 기본 프로필도 같다: 사용자가 Profile 2를 쓰는 동안 기본 프로필의 숨김 작업공간 창이 활성 창으로 적혀 바뀌었으면 되돌린다
        assert_eq!(last_used_fix("Default", Some("Profile 2"), users, all).as_deref(), Some("Profile 2"), "a hidden Default workspace window became active");
        let default_too = |d: &str| d == "Profile 2" || d == "Default";
        assert_eq!(last_used_fix("Default", Some("Profile 2"), default_too, all), None, "the user brought their own Default window to the front");
        assert_eq!(last_used_fix("Default", None, users, all), None, "nothing else to go back to");
        // 되돌릴 프로필을 사용자가 지웠다(크롬이 다른 프로필을 적었다): 크롬의 값을 받아들인다
        let not_p2 = |d: &str| d != "Profile 2";
        assert_eq!(last_used_fix("Profile 1", Some("Profile 2"), |_: &str| false, not_p2), None, "Chrome moved off a removed profile");
        assert_eq!(last_used_fix("Default", Some("Profile 2"), |_: &str| false, not_p2), None);
        assert_eq!(last_used_fix("Profile 1", None, |_: &str| false, |d: &str| d != "Default"), None, "the default profile is being removed too");
    }

    /// "지난번 열린 프로필": 새로 든 프로필 가운데 사용자가 자기 창으로 쓰지 않는 것만 뺀다. 켜질 때 받아들인 항목과 기본 프로필은 남는다.
    #[test]
    fn the_last_active_profiles_keep_what_the_user_has_open() {
        let list = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let users = |d: &str| d == "Profile 2";
        // 지금 열린 창이 작업공간 창뿐인 프로필
        let agent_only = |d: &str| d == "Profile 1";
        let none: Vec<String> = Vec::new();
        assert_eq!(last_active_fix(&list(&["Default", "Profile 1"]), &list(&["Default"]), &none, users, agent_only), Some(list(&["Default"])));
        assert_eq!(last_active_fix(&list(&["Default", "Profile 2"]), &list(&["Default"]), &none, users, agent_only), None);
        assert_eq!(last_active_fix(&list(&["Profile 3", "Profile 1"]), &list(&["Profile 3"]), &none, users, agent_only), Some(list(&["Profile 3"])));
        assert_eq!(last_active_fix(&list(&["Default"]), &list(&[]), &none, users, agent_only), None);
        assert_eq!(last_active_fix(&list(&[]), &list(&["Default"]), &none, users, agent_only), None);
        // 사용자가 Profile 1의 마지막 자기 창을 닫아 숨김 작업공간 창만 남았다: 앞서 받아들였어도 뺀다(크롬은 창이 남아 목록을 고치지 않는다)
        assert_eq!(last_active_fix(&list(&["Default", "Profile 1"]), &list(&["Default", "Profile 1"]), &none, users, agent_only), Some(list(&["Default"])));
        // 켜질 때 받아들인 항목 가운데 지금 창이 없는 프로필(지난 실행의 사용자의 것)과 사용자 창이 있는 프로필은 남는다
        let nothing_open = |_: &str| false;
        assert_eq!(last_active_fix(&list(&["Default", "Profile 3"]), &list(&["Default", "Profile 3"]), &none, users, nothing_open), None);
        assert_eq!(last_active_fix(&list(&["Profile 2"]), &list(&["Profile 2"]), &none, users, |_: &str| true), None, "a profile the user has a window in stays");
        // 앞서 뺀 Profile 2에 사용자가 다시 자기 창을 열었다: 크롬은 다시 넣지 않으므로(창 수가 0이 된 적이 없다) 다시 넣는다
        let removed = list(&["Profile 2", "Profile 1"]);
        assert_eq!(last_active_fix(&list(&["Default"]), &list(&["Default"]), &removed, users, agent_only), Some(list(&["Default", "Profile 2"])));
        assert_eq!(last_active_fix(&list(&["Default", "Profile 2"]), &list(&["Default"]), &removed, users, agent_only), None, "already back in the list");
        assert_eq!(last_active_fix(&list(&["Default"]), &list(&["Default"]), &list(&["Profile 1"]), users, agent_only), None, "still only the agent's window there");
    }

    /// 사용자의 시작 설정을 되돌리는 것은 지금 값이 CEF·앱이 둔 "새 탭 페이지"일 때뿐이다: 그 사이 다른 값이 됐으면 그쪽이 더 새 값이다.
    #[test]
    fn the_startup_setting_is_put_back_only_over_the_value_the_app_left() {
        assert!(may_put_back(Some(RESTORE_NEW_TAB)));
        assert!(!may_put_back(Some(RESTORE_LAST)), "the user (or sync) set it again after the app's window");
        assert!(!may_put_back(Some(4)));
        assert!(!may_put_back(None));
    }

    /// 숨은 작업공간 창과 같은 프로필의 사용자 창: 같은 폴더이거나 둘 다 기본 프로필(데이터 폴더와 그 아래 `Default`)이다. 시크릿 문맥과 다른 프로필은 아니다.
    #[test]
    fn a_users_window_of_the_same_profile_is_found_by_its_context_folder() {
        let p1 = format!("{ROOT}/Profile 1");
        assert!(same_profile(&p1, &format!("{p1}/"), ROOT));
        assert!(same_profile(ROOT, &format!("{ROOT}/Default"), ROOT));
        assert!(same_profile(&format!("{ROOT}/Default"), &format!("{ROOT}/Default"), ROOT));
        assert!(!same_profile(&p1, &format!("{ROOT}/Profile 2"), ROOT));
        assert!(!same_profile(&p1, &format!("{ROOT}/Default"), ROOT));
        assert!(!same_profile("", "", ROOT), "incognito contexts have no folder");
        assert!(!same_profile(&p1, "", ROOT));
    }
}
