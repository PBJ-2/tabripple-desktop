//! 세션 복원과 맞물린 앱 쪽 연결: 번들 확장(핀·탭 그룹) 올리기, 연결된 화면 목록(창 복원), 크롬의 시작 설정.
//!
//! - **번들 확장**: 크롬에는 탭을 고정하거나 그룹에 넣는 CDP 명령이 없어서, 앱 번들 안의 작은 확장(`core/bridge-ext`, `bridge.js`)을
//!   브라우저 프로세스 명령줄의 `--load-extension`으로 올린다. 컨트롤러가 CDP 파이프로 그 서비스 워커에 붙어 부른다(`core/src/bridge.rs`).
//!   릴리스는 밖에서 받은 명령줄을 쓰지 않으므로(`testenv::accepts_command_line`) 이 스위치는 앱이 직접 더한 것뿐이다.
//! - **시작 설정**: 크롬의 `session.restore_on_startup`(1 = 지난번에 중단한 위치에서 다시 시작, 4 = 특정 페이지, 5 = 새 탭 페이지)을 따른다.
//!   CEF overwrites this preference when enabling session cookies. Capture the Default profile's
//!   selection before initialization and repair only that write, before opening the first window.
use cef::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tabripple_core::Controller;
use tabripple_core::bounds::{Rect, ScreenSource};
use tabripple_core::session::Startup;

const PREF: &str = "session.restore_on_startup";
const URLS_PREF: &str = "session.startup_urls";
static BEFORE_CEF: OnceLock<(PathBuf, Option<i32>, bool)> = OnceLock::new();
static DEFERRED_REPAIR: Mutex<Option<i32>> = Mutex::new(None);

const LAST: i32 = 1;
const URLS: i32 = 4;

/// 번들 확장 폴더(`<앱>/Contents/Resources/bridge-ext`). 없거나 파일이 빠져 있으면 None.
fn extension_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.parent()?.join("Resources/bridge-ext");
    tabripple_core::bridge::extension_dir_ok(&dir).then_some(dir)
}

/// 브라우저 프로세스 명령줄에 번들 확장을 올리는 스위치를 더한다.
pub fn apply_bridge_switch(command_line: &mut CommandLine) {
    match extension_dir() {
        Some(dir) => {
            command_line.append_switch_with_value(Some(&CefString::from("load-extension")), Some(&CefString::from(dir.to_string_lossy().as_ref())));
        }
        None => tabripple_core::trace::log("restore: the bundled session bridge extension is missing; pins and tab groups cannot be restored"),
    }
}

// ---- 연결된 화면 ----

#[repr(C)]
#[derive(Clone, Copy)]
struct CgRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> CgRect;
    fn CGMainDisplayID() -> u32;
}

/// 지금 연결된 화면들(주 화면이 앞). 크롬 창 좌표와 같은 전역 좌표다(주 화면의 왼쪽 위가 원점).
struct Screens;

impl ScreenSource for Screens {
    fn displays(&self) -> Vec<Rect> {
        #[cfg(target_os = "macos")]
        {
            let mut ids = [0u32; 16];
            let mut count = 0u32;
            // SAFETY: 크기 16인 배열과 개수 자리를 넘긴다.
            if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 {
                return Vec::new();
            }
            // SAFETY: 인자가 없는 조회다.
            let main = unsafe { CGMainDisplayID() };
            let mut out: Vec<(bool, Rect)> = ids[..count as usize]
                .iter()
                .map(|id| {
                    // SAFETY: 방금 받은 화면 번호다.
                    let b = unsafe { CGDisplayBounds(*id) };
                    (*id == main, Rect { left: b.x as i64, top: b.y as i64, width: b.w as i64, height: b.h as i64 })
                })
                .collect();
            out.sort_by_key(|(is_main, _)| !*is_main);
            return out.into_iter().map(|(_, r)| r).collect();
        }
        #[cfg(not(target_os = "macos"))]
        Vec::new()
    }
}

/// 컨트롤러에 앱이 아는 것을 알린다(복원 전에 부른다).
pub fn wire(controller: &Controller) {
    controller.set_screen_source(Arc::new(Screens));
    #[cfg(target_os = "macos")]
    controller.set_window_hold(Arc::new(hold::Holds));
}

// ---- 되살리는 창을 탭이 다 들어올 때까지 덮어 두기 ----
//
// 복원은 탭을 하나씩 만든다(`Target.createTarget`을 차례로 기다린다). 창이 먼저 보이면 탭 줄이 한 칸씩 늘어나는 것이 보였고, 시작 창은 새 탭 하나로 먼저 떴다가
// 되살린 탭이 하나씩 붙은 뒤 새 탭이 사라졌다. 크롬은 창에 탭을 모두 넣은 뒤에 창을 보인다. 그래서 되살릴 창은 처음 표시될 때 덮어 두고(`veil.rs`),
// 코어가 그 창의 탭을 다 만들었다고 알리면 걷는다(`tabripple_core::session::WindowHold`).
// - 시작 창: 앱이 켜질 때 지난 세션을 이어서 열 것이면(시작 설정, 세션 파일) 첫 창을 만들기 직전에 표를 건다(`hold_start_window`). 처음 표시되는 사용자 창이 시작 창이다.
// - 복원이 만드는 새 창: 코어가 그 창의 첫 탭을 만드는 호출 직전에 표를 걸고(`arm`) 호출이 돌아오면 거둔다(`disarm`). 그 사이에 처음 표시되는 사용자 창이 그 창이다.
//   창은 그 호출 안에서 처음 표시되므로 표는 그때 잡을 수밖에 없다. 대신 호출이 만든 탭을 알게 되면(`created`) 잡은 창이 그 탭의 창인지 맞춰 보고(`verify`),
//   사용자가 같은 때 연 창(Cmd+N)을 잡았으면 그 창을 바로 보인다. 되살리는 창은 그때 이미 보이므로 덮지 않는다(예전처럼 탭이 하나씩 붙는 것이 보인다).
// - 덮인 창도 크로미움에는 보이는 창이라 키 창이 된다(이어 만드는 탭이 그 창으로 가려면 마지막 활성 창이어야 한다). 그래서 다른 창을 보던 사용자가 누른 키(Cmd+W …)는
//   보이지 않는 그 창으로 갔다(이미 창이 있을 때 지난 세션을 되살리기, 창이 여럿인 세션의 두 번째 창부터). 덮어 둔 새 창이 키 창일 때 키를 누르면 그 키를 처리하기 전에 창을 보인다(`key_down`).
//   앱이 켜질 때의 시작 창은 그때 유일한 창이라 그대로 둔다.
// 덮은 창은 시간이 다 되면 스스로 보인다(`START_HOLD_MS`, `WINDOW_HOLD_MS`): 복원이 멈추거나 실패해도 창이 보이지 않은 채 남지 않는다.
// 복원이 끝나면(`release_holds`, 코어의 `release_all`) 남은 표를 거두고 덮은 창을 모두 보인다.
#[cfg(target_os = "macos")]
pub use hold::{first_shown, hold_start_window, key_down, release_holds};

#[cfg(target_os = "macos")]
mod hold {
    use cef::*;
    use objc2::runtime::AnyObject;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};
    use tabripple_core::session::Startup;

    /// 시작 창의 표 번호.
    const START: u64 = 0;
    /// 시작 창이 이 안에 처음 표시되지 않으면 표를 거둔다(그 뒤에 뜨는 창은 덮지 않는다).
    const START_ARM_LIFE: Duration = Duration::from_secs(15);
    /// 새 창의 표: 코어가 거두지 못했어도(호출이 끝나지 않는다) 이 뒤로는 창을 잡지 않는다.
    const WINDOW_ARM_LIFE: Duration = Duration::from_secs(5);
    /// 덮은 시작 창을 늦어도 이만큼(밀리초) 뒤에는 보인다. 평소 복원은 시작 창을 처음 표시한 뒤 1~2초 안에 첫 창의 탭을 다 만든다(컨트롤러 시작, 복원이 시작 탭을 기다리는 0.7초 포함).
    const START_HOLD_MS: i64 = 4000;
    /// 덮은 새 창을 늦어도 이만큼(밀리초) 뒤에는 보인다. 창 하나의 탭을 만드는 데 탭 수십 개도 보통 1초 안쪽이다.
    const WINDOW_HOLD_MS: i64 = 3000;
    /// 잡은 창이 복원이 만든 탭의 창인지 맞춰 보는 간격(밀리초)과 횟수. 탭의 대상 id는 브라우저가 만들어진 뒤 따로 물어 알게 된다(`handler::probe_target`).
    /// 끝내 알 수 없으면 잡은 창을 그대로 둔다(늦어도 `WINDOW_HOLD_MS` 뒤에 보인다).
    const VERIFY_MS: i64 = 20;
    const VERIFY_TRIES: u32 = 50;

    #[derive(Debug)]
    pub(super) struct Arm {
        pub(super) token: u64,
        pub(super) armed: Instant,
        pub(super) life: Duration,
        /// 이 표로 덮은 창(NSWindow 포인터). 0이면 아직 없다.
        pub(super) window: usize,
        pub(super) claimed: Option<Instant>,
    }

    static ARMS: Mutex<Vec<Arm>> = Mutex::new(Vec::new());
    static NEXT: AtomicU64 = AtomicU64::new(START + 1);

    fn arms() -> std::sync::MutexGuard<'static, Vec<Arm>> {
        ARMS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 처음 표시되는 사용자 창 `window`가 가져갈 표: 아직 창을 잡지 않은, 살아 있는 표 가운데 가장 먼저 건 것. 지난 표는 버린다.
    pub(super) fn claim(list: &mut Vec<Arm>, window: usize, now: Instant) -> Option<u64> {
        list.retain(|a| a.window != 0 || now.duration_since(a.armed) < a.life);
        let a = list.iter_mut().find(|a| a.window == 0)?;
        a.window = window;
        a.claimed = Some(now);
        Some(a.token)
    }

    /// 표를 건다(어느 스레드에서든).
    fn arm(token: u64, life: Duration) {
        arms().push(Arm { token, armed: Instant::now(), life, window: 0, claimed: None });
    }

    /// 앱이 켜지며 첫 창을 만들기 직전(UI 스레드): 지난 세션을 이어서 열 것이면 시작 창을 덮어 둘 표를 건다.
    /// 컨트롤러가 없는 실행(파이프 없음), 시작 설정이 새 탭·특정 페이지, 세션 파일이 없는 실행은 걸지 않는다.
    pub fn hold_start_window() {
        let startup_last = matches!(*super::STARTUP.lock().unwrap(), Some(Startup::Last));
        let has_session = crate::exitmark::profile().is_some_and(crate::exitmark::has_restorable_session);
        if !(crate::pipe::INSTALLED.load(Ordering::Relaxed) && startup_last && has_session) {
            return;
        }
        arm(START, START_ARM_LIFE);
        tabripple_core::trace::log("restore: the start window will stay covered until the restored tabs are in");
    }

    /// 사용자 창이 처음 표시된다(`hidden_ws::classify`, UI 스레드): 기다리던 표가 있으면 그 창을 덮고, 늦어도 정한 시간 뒤에는 보이게 걸어 둔다.
    pub fn first_shown(w: *mut AnyObject) {
        if w.is_null() {
            return;
        }
        let Some(token) = claim(&mut arms(), w as usize, Instant::now()) else { return };
        if !crate::veil::cover(w, crate::veil::Why::Restore(token)) {
            return;
        }
        let (what, limit) = if token == START { ("start window", START_HOLD_MS) } else { ("restored window", WINDOW_HOLD_MS) };
        tabripple_core::trace::log(format!("restore: {what} covered until its tabs are in (hold {token})"));
        post_delayed_task(ThreadId::UI, Some(&mut Show::new(token, true)), limit);
    }

    /// 표 `token`으로 덮은 창을 보인다(UI 스레드). `why`는 로그에 남길 까닭.
    fn show(token: u64, why: &str) {
        let claimed = {
            let mut list = arms();
            let i = list.iter().position(|a| a.token == token);
            i.map(|i| list.remove(i)).and_then(|a| a.claimed)
        };
        let n = crate::veil::uncover_restore(token);
        if n > 0 {
            let held = claimed.map_or(0, |c| c.elapsed().as_millis());
            tabripple_core::trace::log(format!("restore: window shown (hold {token}, {why}, covered {held} ms)"));
        }
    }

    /// 키 창을 덮어 둔 표(`key_held`)가 있을 때 키를 누르면 그 창을 보이는가: 복원이 만드는 새 창이면 보인다. 앱이 켜질 때의 시작 창(그때 유일한 창)은 그대로 둔다.
    pub(super) fn shows_on_key(key_held: Option<u64>) -> bool {
        key_held.is_some_and(|t| t != START)
    }

    /// 사용자가 키를 눌렀다(`SimpleApplication::sendEvent:`, 메인 스레드, 그 키를 처리하기 전). 키 창이 되살리느라 덮어 둔 새 창이면 지금 보인다:
    /// 그 키(Cmd+W …)가 사용자가 보지 못하는 창에서 처리되지 않게 한다. 남은 탭이 붙는 것은 보이지만 키는 보이는 창에 간다.
    pub fn key_down() {
        use objc2::{class, msg_send};
        // SAFETY: 표준 NSApplication 조회, 메인 스레드.
        let key: *mut AnyObject = unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            msg_send![app, keyWindow]
        };
        let held = crate::veil::restore_token(key);
        if shows_on_key(held) {
            if let Some(token) = held {
                show(token, "a key was pressed while it was the key window");
            }
        }
    }

    /// 잡은 창(`claimed`)이 복원이 만든 탭의 창(`actual`, 아직 모르면 None)과 맞는가.
    #[derive(Debug, PartialEq)]
    pub(super) enum Check {
        /// 맞다(또는 끝내 알 수 없다): 그대로 잡아 둔다.
        Held,
        /// 탭의 창을 아직 모른다: 조금 뒤에 다시 본다.
        Retry,
        /// 다른 창을 잡았다(사용자가 같은 때 연 창): 그 창을 바로 보인다.
        Wrong,
    }

    pub(super) fn check(claimed: usize, actual: Option<usize>, tries: u32) -> Check {
        match actual {
            Some(w) if w == claimed => Check::Held,
            Some(_) => Check::Wrong,
            None if tries < VERIFY_TRIES => Check::Retry,
            None => Check::Held,
        }
    }

    /// 표 `token`이 잡은 창이 창 만들기 호출이 만든 탭 `target`의 창인지 맞춰 본다(UI 스레드).
    fn verify(token: u64, target: &str, tries: u32) {
        let claimed = arms().iter().find(|a| a.token == token).map(|a| a.window);
        // 표가 이미 거둬졌거나(보였다, 잡은 창 없이 거뒀다) 아직 창을 잡지 않았다
        let Some(claimed) = claimed.filter(|w| *w != 0) else { return };
        // 핸들러를 다른 일이 쥐고 있으면 아직 모르는 것으로 보고 다시 본다
        let actual = crate::handler::Handler::instance()
            .and_then(|h| h.try_lock().ok().and_then(|h| h.browser_of_target(target)))
            .map(|b| crate::handler::window_of(&b) as usize)
            .filter(|w| *w != 0);
        match check(claimed, actual, tries) {
            Check::Held => {}
            Check::Retry => {
                post_delayed_task(ThreadId::UI, Some(&mut Verify::new(token, target.to_string(), tries + 1)), VERIFY_MS);
            }
            Check::Wrong => show(token, "it held a window opened at the same time, not the restored one"),
        }
    }

    wrap_task! {
        struct Verify {
            token: u64,
            target: String,
            tries: u32,
        }

        impl Task {
            fn execute(&self) {
                verify(self.token, &self.target, self.tries);
            }
        }
    }

    /// 복원이 끝났다(또는 하지 않는다): 남은 표를 거두고 덮은 창을 모두 보인다(UI 스레드).
    fn show_all() {
        arms().clear();
        let n = crate::veil::uncover_all_restore();
        if n > 0 {
            tabripple_core::trace::log(format!("restore: {n} window(s) still covered at the end of the restore are shown"));
        }
    }

    wrap_task! {
        struct Show {
            token: u64,
            timed_out: bool,
        }

        impl Task {
            fn execute(&self) {
                show(self.token, if self.timed_out { "the restore did not finish in time" } else { "its tabs are in" });
            }
        }
    }

    wrap_task! {
        struct ShowAll;

        impl Task {
            fn execute(&self) {
                show_all();
            }
        }
    }

    /// 복원이 끝났다(어느 스레드에서든): 덮은 창을 모두 보인다. 지난 세션을 되살리지 않는 시작, 컨트롤러가 시작하지 못한 실행도 이것으로 끝낸다.
    pub fn release_holds() {
        post_task(ThreadId::UI, Some(&mut ShowAll::new()));
    }

    /// 코어의 복원이 부른다(tokio 스레드). 표 걸기·거두기는 바로 하고(창이 처음 표시되는 것은 UI 스레드가 CDP 명령을 처리하는 동안이다), 보이기는 UI 스레드에 맡긴다.
    pub(super) struct Holds;

    impl tabripple_core::session::WindowHold for Holds {
        fn arm(&self) -> u64 {
            let token = NEXT.fetch_add(1, Ordering::SeqCst);
            arm(token, WINDOW_ARM_LIFE);
            token
        }

        fn disarm(&self, token: u64) {
            arms().retain(|a| !(a.token == token && a.window == 0));
        }

        fn created(&self, token: u64, target: &str) {
            post_task(ThreadId::UI, Some(&mut Verify::new(token, target.to_string(), 0)));
        }

        fn release(&self, token: u64) {
            post_task(ThreadId::UI, Some(&mut Show::new(token, false)));
        }

        fn release_start(&self) {
            post_task(ThreadId::UI, Some(&mut Show::new(START, false)));
        }

        fn release_all(&self) {
            release_holds();
        }
    }
}

// ---- 시작 설정 ----

static STARTUP: Mutex<Option<Startup>> = Mutex::new(None);

// The global CEF cache path may name the data root or Default itself. Neither the last-used
// profile in Local State nor a sibling profile owns the app's saved session.
pub fn before_cef(root: &Path) {
    use tabripple_agent::TabHost;
    tabripple_core::doc::install_session_profile_check(|targets, done| {
        // The host checks each tab against the global cache path. Only trust that path once
        // decide_startup has verified that it is actually the configured Default profile.
        if STARTUP.lock().unwrap().is_none() {
            return done(None);
        }
        crate::handler::CefTabHost.tabs_in_users_profile(targets, done);
    });
    let saved = saved_mode(root, |path| std::fs::read(path).ok());
    let _ = BEFORE_CEF.set((root.to_path_buf(), saved, has_chromium_session(root)));
}

// exitmark has already consumed the unsaved marker. Check before CEF creates this run's files.
pub(crate) fn has_chromium_session(root: &Path) -> bool {
    std::fs::read_dir(root.join("Default/Sessions")).is_ok_and(|entries| {
        entries.flatten().any(|e| e.file_name().to_string_lossy().starts_with("Session_") && e.path().is_file())
    })
}

fn saved_mode(root: &Path, read: impl Fn(&Path) -> Option<Vec<u8>>) -> Option<i32> {
    let dir = root.join("Default");
    ["Secure Preferences", "Preferences"].into_iter().find_map(|file| {
        let prefs: serde_json::Value = serde_json::from_slice(&read(&dir.join(file))?).ok()?;
        let mode = prefs.pointer("/session/restore_on_startup")?.as_i64()?;
        i32::try_from(mode).ok().filter(|v| matches!(*v, 0 | LAST | URLS | 5))
    })
}

// CEF writes LAST for persist_session_cookies=1 even when the user explicitly chose 5
// (Chrome's own default, omitted from all_preferences(0)). Never replace a policy or a newer
// live choice, and never import raw page URLs from preference files into navigation commands.
fn startup_mode(saved: Option<i32>, live: Option<i32>, writable: bool) -> i32 {
    match live {
        Some(LAST) if writable => saved.unwrap_or(LAST),
        Some(value) => value,
        None => saved.unwrap_or(LAST),
    }
}

fn int_pref(context: &RequestContext, name: &str) -> Option<i32> {
    let key = CefString::from(name);
    (context.has_preference(Some(&key)) == 1).then(|| context.preference(Some(&key)).map(|v| v.int())).flatten()
}

fn urls_pref(context: &RequestContext) -> Vec<String> {
    let key = CefString::from(URLS_PREF);
    if context.has_preference(Some(&key)) != 1 {
        return Vec::new();
    }
    let Some(list) = context.preference(Some(&key)).and_then(|v| v.list()) else { return Vec::new() };
    (0..list.size()).map(|i| CefString::from(&list.string(i)).to_string()).filter(|u| !u.is_empty()).collect()
}

/// 크롬 설정값 → 시작할 때 여는 것. 1(이어서)·4(특정 페이지)·5(새 탭) 밖의 값(옛 "홈페이지" 0 포함)은 새 탭 페이지로 본다.
pub fn startup_from(value: i32, urls: Vec<String>) -> Startup {
    match value {
        LAST => Startup::Last,
        URLS if !urls.is_empty() => Startup::Urls(urls),
        _ => Startup::NewTab,
    }
}

fn repair(context: &RequestContext, value: i32) {
    crate::privacy::set_all(context, &[(PREF, crate::privacy::Pref::Int(value))], "startup");
    if int_pref(context, PREF) != Some(value) {
        tabripple_core::trace::log("restore: could not reinstate the saved startup mode; using it for this launch");
    }
}

// Run on the UI thread after the first Default browser has been created. Until then Chromium
// needs LAST to recover the only copy of an unsaved run. Never override a newer live choice.
pub fn browser_ready(browser: &Browser) {
    if DEFERRED_REPAIR.lock().unwrap().is_none() { return; }
    let Some(context) = request_context_get_global_context() else { return };
    let path = CefString::from(&context.cache_path()).to_string();
    if !crate::profiles::in_users_profile(browser, &path) { return; }
    let Some(value) = DEFERRED_REPAIR.lock().unwrap().take() else { return };
    if int_pref(&context, PREF) == Some(LAST) && context.can_set_preference(Some(&CefString::from(PREF))) == 1 {
        repair(&context, value);
    }
}

/// UI thread, after profile initialization but before creating the first window.
pub fn decide_startup(context: &RequestContext) {
    let path = CefString::from(&context.cache_path()).to_string();
    let Some((root, saved, recovery)) = BEFORE_CEF.get() else { return };
    let matches = |root: &Path| crate::profiles::is_users_profile_path(&path, &root.to_string_lossy());
    if !matches(root) && !root.canonicalize().is_ok_and(|resolved| matches(&resolved)) {
        tabripple_core::trace::log("restore: global cache path is not the configured Default profile");
        return;
    }
    let saved = *saved;
    let live = int_pref(context, PREF);
    let writable = live.is_some() && context.can_set_preference(Some(&CefString::from(PREF))) == 1;
    let value = startup_mode(saved, live, writable);
    if live == Some(LAST) && value != LAST {
        if *recovery {
            *DEFERRED_REPAIR.lock().unwrap() = Some(value);
        } else {
            repair(context, value);
        }
    }
    let (value, urls) = test_choice().unwrap_or_else(|| (value, urls_pref(context)));
    tabripple_core::trace::log(format!("restore: startup mode {value} (before CEF {saved:?}, live {live:?})"));
    *STARTUP.lock().unwrap() = Some(startup_from(value, urls));
}

/// 시험: 시작 설정을 환경 변수로 정한다(`TABRIPPLE_TEST_STARTUP=<값>`, 특정 페이지는 `TABRIPPLE_TEST_STARTUP_URLS=<주소>,<주소>`). 시험 번들에서 시험 포트가 열린 실행만.
/// 시험용 프로필은 크롬이 보호하는 설정(`Secure Preferences`)을 다음 실행에서 되돌려, 설정 화면에서 고른 값을 재실행 시험으로 볼 수 없다.
fn test_choice() -> Option<(i32, Vec<String>)> {
    #[cfg(feature = "test-switches")]
    {
        crate::testenv::test_port()?;
        let value: i32 = std::env::var("TABRIPPLE_TEST_STARTUP").ok()?.parse().ok()?;
        let urls = std::env::var("TABRIPPLE_TEST_STARTUP_URLS").map(|v| v.split(',').filter(|u| !u.is_empty()).map(String::from).collect()).unwrap_or_default();
        return Some((value, urls));
    }
    #[cfg(not(feature = "test-switches"))]
    None
}

/// Publish before the keychain retry can see the controller. An unknown preference must not
/// inherit the standalone controller's Last mode.
pub fn startup_choice() -> Startup {
    STARTUP.lock().unwrap().clone().unwrap_or(Startup::NewTab)
}

/// The CEF target probe and CDP discovery can finish in either order. Until both identify
/// Default, do not navigate or rebuild history. NewTab keeps the old session for manual restore.
pub async fn await_profile(controller: &Controller) {
    use std::time::Duration;
    let ready = async {
        while STARTUP.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        controller.set_startup(startup_choice());
        while !controller.confirm_session_profile().await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(15), ready).await.is_err() {
        tabripple_core::trace::log("restore: startup profile or preference unavailable; keeping the previous session for manual restore");
        controller.set_startup(Startup::NewTab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_choices_survive_cef_cookie_initialization() {
        let root = Path::new("synthetic");
        let urls = vec!["https://one.example/".to_string(), "https://two.example/".to_string()];
        for (mode, expected) in [(5, Startup::NewTab), (4, Startup::Urls(urls.clone())), (1, Startup::Last)] {
            for file in ["Secure Preferences", "Preferences"] {
                let prefs = serde_json::json!({"session": {"restore_on_startup": mode, "startup_urls": urls}});
                let saved = saved_mode(root, |path| {
                    assert_eq!(path.parent(), Some(Path::new("synthetic/Default")));
                    (path == root.join("Default").join(file)).then(|| prefs.to_string().into_bytes())
                });
                let restored = startup_mode(saved, Some(LAST), true);
                assert_eq!(restored, mode);
                assert_eq!(startup_from(restored, urls.clone()), expected);
            }
        }
    }

    #[test]
    fn startup_repair_respects_live_changes_and_managed_preferences() {
        let saved = saved_mode(Path::new("synthetic"), |path| {
            Some(if path.ends_with("Secure Preferences") {
                br#"{"session":{"restore_on_startup":5}}"#.to_vec()
            } else {
                br#"{"session":{"restore_on_startup":1}}"#.to_vec()
            })
        });
        assert_eq!(saved, Some(5));
        assert_eq!(startup_mode(saved, Some(LAST), false), LAST);
        assert_eq!(startup_mode(saved, Some(URLS), true), URLS);
        assert_eq!(startup_mode(Some(URLS), Some(5), true), 5);
        assert_eq!(startup_mode(None, Some(LAST), true), LAST);
    }

    #[test]
    fn the_chrome_setting_picks_what_to_open() {
        let urls = vec!["https://a.example/".to_string()];
        assert_eq!(startup_from(1, vec![]), Startup::Last);
        assert_eq!(startup_from(4, urls.clone()), Startup::Urls(urls));
        // 특정 페이지인데 주소가 없으면 크롬처럼 새 탭 페이지
        assert_eq!(startup_from(4, vec![]), Startup::NewTab);
        assert_eq!(startup_from(5, vec![]), Startup::NewTab);
        assert_eq!(startup_from(0, vec![]), Startup::NewTab, "the old home page setting opens the new tab page");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_hold_is_taken_once_by_the_first_window_shown_while_it_waits() {
        use hold::{Arm, claim};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let arm = |token: u64, ago_ms: u64, life_ms: u64| Arm { token, armed: now - Duration::from_millis(ago_ms), life: Duration::from_millis(life_ms), window: 0, claimed: None };
        // 먼저 건 표부터 가져간다. 가져간 표는 다른 창이 다시 가져가지 못한다
        let mut list = vec![arm(0, 100, 15_000), arm(4, 10, 5_000)];
        assert_eq!(claim(&mut list, 0xA0, now), Some(0));
        assert_eq!(claim(&mut list, 0xB0, now), Some(4));
        assert_eq!(claim(&mut list, 0xC0, now), None, "no hold is waiting: a later window is never covered");
        assert_eq!(list.iter().map(|a| a.window).collect::<Vec<_>>(), vec![0xA0, 0xB0]);
        // 시간이 지난 표는 창을 잡지 않고 버려진다(가져간 표는 보일 때까지 남는다)
        let mut list = vec![arm(9, 6_000, 5_000)];
        assert_eq!(claim(&mut list, 0xD0, now), None);
        assert!(list.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_key_press_shows_a_covered_restored_window_but_not_the_start_window() {
        use hold::shows_on_key;
        // 복원이 만드는 새 창이 덮인 채 키 창이다(사용자는 다른 창을 보고 있다): 키를 처리하기 전에 보인다
        assert!(shows_on_key(Some(3)));
        // 앱이 켜질 때의 시작 창은 그때 유일한 창이다: 전처럼 탭이 다 들어올 때까지 덮어 둔다
        assert!(!shows_on_key(Some(0)));
        // 키 창이 덮여 있지 않거나 끝내기로만 덮였다
        assert!(!shows_on_key(None));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_hold_that_took_a_window_the_restore_did_not_make_lets_it_go() {
        use hold::{Check, check};
        // 잡은 창이 복원이 만든 탭의 창이면 그대로 잡아 둔다
        assert_eq!(check(0xA0, Some(0xA0), 0), Check::Held);
        // 사용자가 같은 때 연 창(Cmd+N)을 잡았다: 그 창을 바로 보인다
        assert_eq!(check(0xA0, Some(0xB0), 0), Check::Wrong);
        assert_eq!(check(0xA0, Some(0xB0), 49), Check::Wrong);
        // 탭의 창을 아직 모른다: 다시 보고, 끝내 모르면 잡아 둔 채 시간이 다 되기를 기다린다
        assert_eq!(check(0xA0, None, 0), Check::Retry);
        assert_eq!(check(0xA0, None, 49), Check::Retry);
        assert_eq!(check(0xA0, None, 50), Check::Held);
    }
}
