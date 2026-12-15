//! 창이 하나도 없을 때의 새 창: 크롬처럼 마지막 창을 닫아도 앱은 끝나지 않으므로(`Handler::browser_destroyed`) 독 아이콘 클릭, 독 메뉴, 파일 메뉴의 새 창은
//! 앱이 직접 새 창을 만들어 준다. 크롬의 `AppController`가 창이 없을 때 하는 일과 같다.
//!
//! - 창이 있으면 가장 앞의 일반 창에서 크롬 명령을 실행한다(`IDC_NEW_WINDOW` 등).
//! - 창이 없으면 새 탭 페이지로 창을 만들고, 만든 창에서 원래 명령을 실행한다(설정, 방문 기록 등).
//! - 새 시크릿 창은 창이 없으면 창 하나를 먼저 만들고 그 창에서 시크릿 창을 연 뒤 먼저 만든 창을 닫는다.
//!   크롬 시크릿 창은 크롬 명령으로만 열 수 있고, 그 명령은 창 안에서만 실행되기 때문이다(잠깐 창이 하나 더 보인다).
//!
//! 먼저 만든 창(임시 창)은 앱이 직접 만든 브라우저의 번호로만 가린다. "다음에 만들어진 브라우저"로 짐작하지 않는다:
//! 같은 때 에이전트 탭이나 다른 창이 만들어져도 그것을 임시 창으로 오해해 닫는 일이 없어야 한다.
//! 창은 동기 생성(`browser_host_create_browser_sync`)으로 만든다. 생성 호출이 도는 동안에는 UI 스레드가 이 호출뿐이므로 그 사이에 올라오는 브라우저는 우리 것이고,
//! 호출이 돌아온 뒤에 올라오는 브라우저는 돌려받은 번호로 알아본다.

use crate::menu::idc;
use cef::*;
use std::sync::Mutex;

/// `browser_ready`가 알려 주는 다음 일.
#[derive(Debug, PartialEq, Eq)]
enum Ready {
    Nothing,
    /// 이 브라우저(앱이 만든 창)에서 크롬 명령을 실행한다.
    Run { browser: i32, command: i32 },
    /// 시크릿 창이 떴다: 이 브라우저(임시 창)를 닫는다.
    CloseScaffold(i32),
}

/// 앱이 만든 창과 거기서 할 일. 모든 변경은 `Mutex` 안의 이 값에서만 하고, 브라우저 생성 호출은 잠금 밖에서 한다(생성 중에 `browser_ready`가 같은 잠금을 잡는다).
#[derive(Default)]
struct Pending {
    /// 창 생성 호출이 돌고 있다.
    creating: bool,
    /// 앱이 만든 창의 브라우저 번호(그 창이 `browser_ready`로 올라오기 전까지).
    own: Option<i32>,
    /// 만든 창이 `browser_ready`로 올라왔다(생성 호출 안에서 올라왔다면 돌려받은 번호를 다시 적지 않는다).
    own_seen: bool,
    /// 만든 창에서 실행할 크롬 명령.
    command: Option<i32>,
    /// 만드는 창이 시크릿 창을 위한 임시 창이다.
    wants_scaffold: bool,
    /// 시크릿 창을 열려고 앱이 만든 임시 창의 브라우저 번호. 이 번호만 닫는다.
    scaffold: Option<i32>,
    /// 임시 창에서 시크릿 창 명령을 실행했고 시크릿 창이 올라오기를 기다린다.
    incognito_opening: bool,
}

impl Pending {
    /// 창 생성을 시작한다(생성 호출 직전).
    fn begin(&mut self, command: Option<i32>, scaffold: bool) {
        self.creating = true;
        self.own = None;
        self.own_seen = false;
        self.command = command;
        self.wants_scaffold = scaffold;
        self.scaffold = None;
        self.incognito_opening = false;
    }

    /// 생성 호출이 돌아왔다. `id`는 돌려받은 브라우저의 번호(실패하면 None).
    fn finish_create(&mut self, id: Option<i32>) {
        self.creating = false;
        if !self.own_seen {
            self.own = id;
        }
    }

    /// 브라우저 하나가 올라왔다(UI 스레드).
    fn on_ready(&mut self, id: i32) -> Ready {
        // 생성 호출이 도는 동안 올라온 첫 브라우저는 그 호출이 만든 것이다
        if self.creating && self.own.is_none() && !self.own_seen {
            self.own = Some(id);
        }
        if self.own == Some(id) {
            self.own = None;
            self.own_seen = true;
            if std::mem::take(&mut self.wants_scaffold) {
                self.scaffold = Some(id);
            }
            return self.command.take().map_or(Ready::Nothing, |command| Ready::Run { browser: id, command });
        }
        // 임시 창에서 시크릿 창 명령을 실행하는 사이(또는 직후)에 올라온 브라우저가 시크릿 창이다. 임시 창은 우리가 만든 번호뿐이므로 다른 브라우저를 닫는 일은 없다
        if self.incognito_opening {
            self.incognito_opening = false;
            if let Some(scaffold) = self.scaffold.take() {
                return Ready::CloseScaffold(scaffold);
            }
        }
        Ready::Nothing
    }

    /// 이 브라우저에서 시크릿 창 명령을 실행하려 한다. 앱이 만든 임시 창일 때만 시크릿 창이 뜨기를 기다리고(true), 그 밖의 브라우저면 아무것도 걸지 않는다.
    fn arm_incognito(&mut self, browser: i32) -> bool {
        let ours = self.scaffold == Some(browser);
        self.incognito_opening = ours;
        ours
    }

    /// 시크릿 창 명령을 실행하지 못했다: 기다리지 않고, 임시 창은 평범한 새 창으로 남긴다.
    fn disarm_incognito(&mut self) {
        self.incognito_opening = false;
        self.scaffold = None;
    }
}

static PENDING: Mutex<Pending> = Mutex::new(Pending {
    creating: false,
    own: None,
    own_seen: false,
    command: None,
    wants_scaffold: false,
    scaffold: None,
    incognito_opening: false,
});

/// 첫 창이 한 번이라도 만들어졌다(그 전의 독 클릭은 켜지는 중이므로 새 창을 더하지 않는다).
static EVER_HAD_WINDOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 새 창이 나타나고 크롬 명령을 받을 수 있을 때까지 기다리는 시간(밀리초).
const SETTLE_MS: i64 = 400;

/// 새 탭 페이지로 새 창을 연다(UI 스레드). 클라이언트가 아직 없으면 아무것도 하지 않는다.
/// 창이 올라오면 `command`를 실행하고, `scaffold`이면 그 창을 시크릿 창을 위한 임시 창으로 다룬다.
/// 어느 브라우저가 우리 창인지는 동기 생성이 알려 준다(위 설명).
fn create_window(command: Option<i32>, scaffold: bool) {
    create_window_in(command, scaffold, None);
}

/// `create_window`를 요청 문맥 `context`에 한다(None이면 CEF가 고르는 기본: 전역 문맥).
fn create_window_in(command: Option<i32>, scaffold: bool, mut context: Option<RequestContext>) {
    let Some(mut client) = crate::openurl::client() else {
        tabripple_core::trace::log("windows: no client yet, cannot open a window");
        return;
    };
    let window_info = WindowInfo { runtime_style: RuntimeStyle::CHROME, ..Default::default() };
    let url = CefString::from(crate::app::DEFAULT_URL);
    pending().begin(command, scaffold);
    // 잠금을 쥐지 않고 부른다: 생성 중에 올라오는 브라우저가 `browser_ready`에서 같은 잠금을 잡는다
    let created = browser_host_create_browser_sync(Some(&window_info), Some(&mut client), Some(&url), Some(&BrowserSettings::default()), None, context.as_mut());
    let id = created.as_ref().map(|b| b.identifier());
    if id.is_none() {
        tabripple_core::trace::log("windows: the window could not be created");
    }
    pending().finish_create(id);
}

fn pending() -> std::sync::MutexGuard<'static, Pending> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// 크롬 명령을 실행한다. 실행했으면 true(명령이 지금 쓸 수 없으면 false).
fn execute(browser: &Browser, command: i32) -> bool {
    let Some(host) = browser.host() else { return false };
    if host.can_execute_chrome_command(command) == 0 {
        tabripple_core::trace::log(format!("windows: chrome command {command} is not available"));
        return false;
    }
    let how = if command == idc::NEW_INCOGNITO_WINDOW as i32 { WindowOpenDisposition::NEW_WINDOW } else { WindowOpenDisposition::CURRENT_TAB };
    host.execute_chrome_command(command, how);
    true
}

/// 앱을 앞으로 가져온다(독 메뉴·창 없는 메뉴에서 열었을 때 새 창이 다른 앱 뒤에 남지 않게).
/// 사용자가 시킨 일이므로 숨은 작업공간 창 때문에 거는 활성화 막기를 지나가고, 이어서 크로미움이 새 창을 띄우며 요청하는 활성화도 지나가게 한다(`hidden_ws::user_command`).
fn activate() {
    use objc2::{class, msg_send};
    crate::hidden_ws::user_command();
    // SAFETY: AppKit 표준 메시지, 메인 스레드(UI 스레드)에서 부른다.
    unsafe {
        let app: *mut objc2::runtime::AnyObject = msg_send![class!(NSApplication), sharedApplication];
        crate::hidden_ws::activate_app_for_user(&*app);
    }
}

/// 크롬 명령을 실행한다. 창이 있으면 가장 앞의 일반 창에서, 없으면 새 창을 만든 뒤 그 창에서. UI 스레드.
pub fn run_command(command: i32) {
    activate();
    if let Some(browser) = crate::openurl::front_user_browser() {
        execute(&browser, command);
        return;
    }
    tabripple_core::trace::log(format!("windows: no window, opening one for command {command}"));
    let incognito = command == idc::NEW_INCOGNITO_WINDOW as i32;
    // 새 창/새 탭은 새 창을 만드는 것으로 끝난다
    create_window((command != idc::NEW_WINDOW as i32 && command != idc::NEW_TAB as i32).then_some(command), incognito);
}

/// 크롬 명령 번호 범위(`cef_command_ids.h`의 `IDC_*`). 우리 메뉴 태그(90000대)와 겹치지 않는다.
fn is_chrome_command(tag: isize) -> bool {
    (33_000..60_000).contains(&tag)
}

/// 앱 델리게이트의 `commandDispatch:`(키 창도 주 창도 없을 때만 여기로 온다: 앱이 뒤에 있어 창이 키 창이 아닌 때 등).
/// 크롬의 `AppController`처럼 창 없이 열 수 있는 명령은 새 창을 먼저 열고, 그 밖의 크롬 명령은 가장 앞의 일반 창에서 실행한다.
pub fn dispatch(tag: isize) {
    crate::hidden_ws::user_command();
    if crate::menu::WORKS_WITHOUT_WINDOW.contains(&tag) {
        run_command(tag as i32);
    } else if is_chrome_command(tag) {
        if let Some(browser) = crate::openurl::front_user_browser() {
            execute(&browser, tag as i32);
        }
    }
}

/// 델리게이트가 받은 메뉴 항목을 켜 둘 것인가: 창 없이 열 수 있는 명령이거나, 일반 창이 있고 크롬이 그 명령을 지금 실행할 수 있을 때.
pub fn can_run(tag: isize) -> bool {
    if crate::menu::WORKS_WITHOUT_WINDOW.contains(&tag) {
        return true;
    }
    is_chrome_command(tag) && crate::openurl::front_user_browser().and_then(|b| b.host()).is_some_and(|h| h.can_execute_chrome_command(tag as i32) != 0)
}

/// 독 아이콘을 눌렀을 때 본 사용자 브라우저 창 하나의 모습(`reopen_action`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserWindow {
    /// 화면에 보인다(최소화되지 않았다).
    OnScreen,
    /// 독에 최소화돼 있다.
    Minimized,
    /// 있지만 보이는지 모른다: 첫 표시 전이거나 첫 표시를 미루는 중, 탭의 창을 아직 모른다, 앱이 숨겨져 있다(독 클릭이 막 앱을 다시 보이는 중이다).
    Unknown,
}

/// 독 아이콘 클릭(`applicationShouldHandleReopen:hasVisibleWindows:`)에 할 일.
#[derive(Debug, PartialEq, Eq)]
pub enum Reopen {
    /// 끝내는 중: 아무것도 하지 않고 AppKit에도 아무것도 하지 말라고 답한다(크롬의 `IsTryingToQuit`).
    Ignore,
    /// AppKit에 맡긴다(앱을 앞으로 가져오는 평소 동작). 켜지는 중이거나 화면에 사용자 창이 있다.
    AppKit,
    /// 사용자 창이 모두 최소화돼 있다: 이 차례(가장 최근에 쓴 것)의 최소화를 푼다.
    Unminimize(usize),
    /// 사용자 창이 없다: 새 창을 연다.
    NewWindow,
}

impl Reopen {
    /// AppKit에 줄 답: 평소 동작을 하게 둘 때만 YES.
    pub fn reply(&self) -> bool {
        matches!(self, Reopen::AppKit)
    }
}

/// 독 클릭에 할 일을 정한다. `windows`는 사용자 브라우저 창(작업공간 창이 아닌 창, 시크릿 창 포함)을 가장 최근에 쓴 것부터 둔 것이다(`user_windows`).
/// AppKit이 알려 주는 "보이는 창이 있다"(`hasVisibleWindows`)는 쓰지 않는다: 그것은 표시기·덮는 화면 같은 앱의 보조 창과, 화면 순서에는 있되 투명한
/// 숨은 작업공간 창까지 센다. 그래서 사용자 창이 없는데도 "있다"가 와서 예전에는 새 창이 뜨지 않았다. 크롬도 그 값이 참이면 브라우저 창이 있는지 다시 본다
/// (`app_controller_mac.mm`의 `GetBrowserWindows`: 앱 창을 뺀 모든 브라우저 창, 시크릿 창 포함).
pub fn reopen_action(quitting: bool, started: bool, windows: &[UserWindow]) -> Reopen {
    if quitting {
        return Reopen::Ignore;
    }
    // 켜지는 중이면 복원이 첫 창을 만든다. 화면에 있거나 있는지 모르는 사용자 창이 있으면 새 창을 더하지 않는다
    if !started || windows.iter().any(|w| matches!(w, UserWindow::OnScreen | UserWindow::Unknown)) {
        return Reopen::AppKit;
    }
    match windows.iter().position(|w| *w == UserWindow::Minimized) {
        Some(i) => Reopen::Unminimize(i),
        None => Reopen::NewWindow,
    }
}

/// 사용자 브라우저 창과 그 모습, 가장 최근에 쓴 것부터(UI 스레드). 우리 탭(`Handler`의 브라우저)이 든 창만 센다: 표시기·덮는 화면 같은 앱의 보조 창,
/// 작업공간이 지금 가진 창(숨김·보임·직접 조작·그 팝업)과 사이트가 연 팝업 창은 빼고, 시크릿 창은 넣는다(시크릿 창은 크롬과 같다.
/// 크롬은 팝업 창도 세지만 여기서는 빼서, 화면에 팝업만 남았으면 최소화된 사용자 창을 펴거나 새 창을 연다).
/// 핸들러를 지금 잠글 수 없으면 모르는 창 하나로 본다(새 창을 잘못 더하지 않는다).
fn user_windows() -> Vec<(usize, UserWindow)> {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool};
    // 컨트롤러에서 읽을 것은 핸들러를 잠그기 전에 읽는다
    let mru = crate::engine::controller().map(|c| c.mru()).unwrap_or_default();
    let Some(handler) = crate::handler::Handler::instance() else { return Vec::new() };
    let Ok(h) = handler.try_lock() else { return vec![(0, UserWindow::Unknown)] };
    // 탭마다 지금 든 창(브라우저에서 바로 읽는다)과 탭 사용 순서에서의 차례
    let tabs: Vec<(usize, usize)> = h
        .browsers()
        .iter()
        .map(|b| {
            let rank = h.target_of(b.identifier()).and_then(|t| mru.iter().position(|m| *m == t)).unwrap_or(usize::MAX);
            (crate::handler::window_of(b) as usize, rank)
        })
        .collect();
    drop(h);
    // 작업공간이 지금 가진 창(숨김, 보임, 직접 조작, 그 팝업)과 사이트가 연 팝업 창은 사용자 창이 아니다. 창 자체에 적힌 상태로 정한다(`user_window_order`).
    // 팝업인지 보는 것은 핸들러를 잠그므로 위에서 잠금을 놓은 뒤에 본다
    let left_out = |w: usize| {
        let ptr = w as *mut AnyObject;
        !ptr.is_null() && left_out_of_reopen(crate::hidden_ws::is_hidden(ptr) || crate::hidden_ws::is_shown(ptr), crate::handler::is_popup_window(ptr.cast()))
    };
    user_window_order(&tabs, &crate::window_order::recent(), left_out)
        .into_iter()
        .map(|w| {
            let ptr = w as *mut AnyObject;
            if ptr.is_null() {
                return (w, UserWindow::Unknown);
            }
            // 첫 표시를 미루는 중인 창(작업공간 창인지 정하는 중, 투명하다)
            if crate::hidden_ws::is_pending(ptr) {
                return (w, UserWindow::Unknown);
            }
            // SAFETY: 열린 브라우저의 창(NSWindow)에 보내는 표준 조회, 메인 스레드. 아직 표시 전인 창은 보이지 않으므로 모르는 창이 된다
            let (visible, mini): (Bool, Bool) = unsafe { (msg_send![ptr, isVisible], msg_send![ptr, isMiniaturized]) };
            (w, if mini.as_bool() { UserWindow::Minimized } else if visible.as_bool() { UserWindow::OnScreen } else { UserWindow::Unknown })
        })
        .collect()
}

/// 독 클릭이 사용자 창으로 세지 않는 창인가: 작업공간이 지금 가진 창(`owned_by_workspace`)과 사이트가 연 팝업 창(`popup`, `handler::is_popup_window`).
/// 팝업을 사용자 창으로 세면 마지막으로 쓴 창이 팝업일 때 최소화된 사용자 창 대신 그 팝업이 앞에 서고, 화면에 팝업만 있으면 최소화된 창을 펴지 않았다.
/// 팝업인지 모르면(핸들러를 지금 잠글 수 없다) 사용자 창으로 센다: 새 창을 잘못 더하지 않는다.
fn left_out_of_reopen(owned_by_workspace: bool, popup: Option<bool>) -> bool {
    owned_by_workspace || popup == Some(true)
}

/// 사용자 창(NSWindow 포인터)을 가장 최근에 쓴 것부터. `tabs`는 우리 탭마다 (지금 든 창, 탭 사용 순서에서의 차례)다.
/// 가장 최근에 쓴 창은 마지막으로 주 창이 된 창이다(`recent`, `window_order`). 켜진 뒤 주 창이 된 적이 없는 창끼리는 그 창의 탭 가운데 가장 최근에 쓴 탭의 차례로 줄 세운다.
/// 탭 사용 순서만 보면 창 두 개가 모두 보일 때 다른 창을 써도 차례가 바뀌지 않는다(그 순서는 탭이 보이거나 가려질 때만 바뀐다).
/// 빼는 창(`left_out`: 작업공간이 지금 가진 창과 사이트가 연 팝업 창, `left_out_of_reopen`)은 차례와 상관없이 빠진다.
/// 작업공간 창인지는 창 자체로 정한다(지금 그 창을 작업공간이 가졌는가, `hidden_ws`). 컨트롤러가 탭마다 기억하는 창 번호로 정하지 않는다:
/// 그 번호는 CDP로 돌아가며 다시 물어 맞추므로(`pins.rs`의 `refresh_windows`) 사용자가 탭을 다른 창으로 끌어 옮긴 직후에는 옛 창을 가리킨다.
/// 아직 열린 작업공간에서 하나뿐인 사용자 창으로 끌어 온 탭이 그 낡은 번호로 사용자 창 전체를 작업공간 창으로 빼면 독 클릭이 창을 하나 더 만들었다.
fn user_window_order(tabs: &[(usize, usize)], recent: &[usize], left_out: impl Fn(usize) -> bool) -> Vec<usize> {
    // (창, 가장 최근에 쓴 탭의 차례)
    let mut seen: Vec<(usize, usize)> = Vec::new();
    for &(w, rank) in tabs {
        match seen.iter_mut().find(|(sw, _)| *sw == w) {
            Some(entry) => entry.1 = entry.1.min(rank),
            None => seen.push((w, rank)),
        }
    }
    seen.sort_by_key(|&(w, rank)| (crate::window_order::rank(recent, w), rank));
    seen.into_iter().map(|(w, _)| w).filter(|w| !left_out(*w)).collect()
}

/// 독 아이콘을 눌러 앱을 다시 열었다(`applicationShouldHandleReopen:hasVisibleWindows:`, UI 스레드). 할 일을 하고 AppKit에 줄 답을 돌려준다.
/// 사용자 창이 화면에 있으면 AppKit에 맡기고, 모두 최소화돼 있으면 가장 최근에 쓴 창의 최소화를 풀고, 없으면 새 창을 연다(`reopen_action`).
pub fn reopen(appkit_saw_visible: bool) -> bool {
    let windows = user_windows();
    let shapes: Vec<UserWindow> = windows.iter().map(|(_, s)| *s).collect();
    let action = reopen_action(crate::handler::quit_requested(), EVER_HAD_WINDOW.load(std::sync::atomic::Ordering::SeqCst), &shapes);
    let count = |s: UserWindow| shapes.iter().filter(|x| **x == s).count();
    tabripple_core::trace::log(format!(
        "windows: dock click (AppKit sees visible windows: {appkit_saw_visible}; user windows: {} on screen, {} minimized, {} unknown) -> {action:?}",
        count(UserWindow::OnScreen),
        count(UserWindow::Minimized),
        count(UserWindow::Unknown)
    ));
    match action {
        Reopen::Unminimize(i) => {
            let w = windows[i].0 as *mut objc2::runtime::AnyObject;
            // SAFETY: 방금 고른 열린 브라우저 창(NSWindow)에 보내는 표준 메시지, 메인 스레드. 앱 활성화는 독 클릭이 한다
            unsafe {
                let _: () = objc2::msg_send![w, deminiaturize: std::ptr::null::<objc2::runtime::AnyObject>()];
            }
        }
        // 새 창은 기존 브라우저의 "새 창" 명령이 아니라 앱이 직접 만든다(`run_command`가 창이 없을 때 하는 것과 같다): 남은 브라우저가 작업공간·시크릿 탭뿐이면
        // 그 탭에서 명령을 실행해 그 프로필의 창이 열릴 수 있다
        Reopen::NewWindow => {
            activate();
            create_window(None, false);
        }
        Reopen::Ignore | Reopen::AppKit => {}
    }
    action.reply()
}

/// 끝내기가 취소됐다(`quit::cancelled`, UI 스레드): 끝내는 중에 사용자 창이 모두 닫혔으면(이탈 확인 창에서 "나가기"로 마지막 탭이 닫혔다) 새 창을 연다.
/// 사용자는 끝내지 않기로 했는데 창 없이 남으면 앱이 반쯤 끝난 것처럼 보인다. 최소화된 창이나 있는지 모르는 창이 있으면 열지 않는다.
pub fn reopen_after_cancelled_quit() {
    let shapes: Vec<UserWindow> = user_windows().into_iter().map(|(_, s)| s).collect();
    if needs_window_after_cancel(EVER_HAD_WINDOW.load(std::sync::atomic::Ordering::SeqCst), &shapes) {
        tabripple_core::trace::log("windows: the quit was cancelled with no user window left; opening a new window");
        activate();
        create_window(None, false);
    }
}

/// 끝내기 취소 뒤 새 창을 열어야 하는가: 켜진 뒤 창이 있었고(켜지는 중이면 복원이 연다) 사용자 창이 하나도 없다.
fn needs_window_after_cancel(started: bool, windows: &[UserWindow]) -> bool {
    started && windows.is_empty()
}

/// 브라우저가 만들어졌다(`Handler::browser_created`, UI 스레드). 창이 없어서 새로 만든 창이면 기다리던 명령을 실행하고,
/// 시크릿 창을 위해 먼저 만든 창이 있으면 시크릿 창이 뜬 뒤 그 창을 닫는다.
pub fn browser_ready(browser: &Browser) {
    EVER_HAD_WINDOW.store(true, std::sync::atomic::Ordering::SeqCst);
    let next = pending().on_ready(browser.identifier());
    match next {
        Ready::Run { browser, command } => {
            post_delayed_task(ThreadId::UI, Some(&mut RunLater::new(browser, command)), SETTLE_MS);
        }
        Ready::CloseScaffold(scaffold) => {
            post_delayed_task(ThreadId::UI, Some(&mut CloseScaffold::new(scaffold)), SETTLE_MS);
        }
        Ready::Nothing => {}
    }
}

wrap_task! {
    struct RunLater {
        browser_id: i32,
        command: i32,
    }

    impl Task {
        fn execute(&self) {
            let browser = crate::handler::Handler::instance().and_then(|h| h.lock().ok().and_then(|h| h.browser(self.browser_id)));
            let Some(browser) = browser else { return };
            if self.command == idc::RESTORE_TAB as i32 {
                // 크롬은 창 없이 닫은 항목을 그대로 되살린다(`OpenWindowWithRestoredTabs`). 앱은 명령을 내릴 창을 먼저 만들었으므로, 되살린 뒤 그 창(빈 새 탭 하나)을 닫는다.
                // 크로미움은 닫은 창을 새 창으로, 원래 창이 없는 탭도 새 창으로 되살린다(`TabRestoreServiceHelper::RestoreTab`, 되살리기는 이 호출 안에서 끝난다)
                if execute(&browser, self.command) {
                    if let Some(host) = browser.host() {
                        host.close_browser(1);
                    }
                }
                return;
            }
            if self.command != idc::NEW_INCOGNITO_WINDOW as i32 {
                execute(&browser, self.command);
                return;
            }
            // 시크릿 창은 앱이 만든 임시 창에서만 이 길로 연다. 시크릿 창이 이 호출 안에서 올라오므로 먼저 기다림을 걸어 둔다
            if !pending().arm_incognito(self.browser_id) {
                return;
            }
            if !execute(&browser, self.command) {
                // 시크릿 창을 열 수 없다: 임시 창을 닫지 않고 평범한 새 창으로 둔다
                pending().disarm_incognito();
            }
        }
    }
}

wrap_task! {
    struct CloseScaffold {
        browser_id: i32,
    }

    impl Task {
        fn execute(&self) {
            let browser = crate::handler::Handler::instance().and_then(|h| h.lock().ok().and_then(|h| h.browser(self.browser_id)));
            if let Some(host) = browser.and_then(|b| b.host()) {
                tabripple_core::trace::log("windows: closing the helper window used to open the incognito window");
                host.close_browser(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INCOGNITO: i32 = idc::NEW_INCOGNITO_WINDOW as i32;

    /// 끝내기를 취소했는데 끝내는 동안 사용자 창이 모두 닫혔으면 새 창을 연다(창 없이 반쯤 끝난 앱으로 남지 않게). 최소화된 창·있는지 모르는 창이 있거나
    /// 켜지는 중(복원이 창을 연다)이면 열지 않는다.
    #[test]
    fn a_cancelled_quit_with_no_user_window_left_opens_one() {
        assert!(needs_window_after_cancel(true, &[]));
        assert!(!needs_window_after_cancel(false, &[]), "starting up: the restore opens the windows");
        for w in [UserWindow::OnScreen, UserWindow::Minimized, UserWindow::Unknown] {
            assert!(!needs_window_after_cancel(true, &[w]), "{w:?}");
        }
    }

    /// 생성 호출이 돌아온 뒤에 올라오는 경우(번호는 돌려받은 값으로 안다).
    fn scaffold_created_after_the_call(p: &mut Pending, id: i32) {
        p.begin(Some(INCOGNITO), true);
        p.finish_create(Some(id));
    }

    #[test]
    fn an_unrelated_browser_created_first_is_never_taken_for_the_scaffold() {
        let mut p = Pending::default();
        scaffold_created_after_the_call(&mut p, 10);
        // 에이전트 탭(77)이 임시 창보다 먼저 올라온다: 아무 일도 하지 않고, 임시 창으로 오해하지도 않는다
        assert_eq!(p.on_ready(77), Ready::Nothing);
        assert!(!p.arm_incognito(77), "an unrelated browser is not the scaffold");
        // 진짜 임시 창(10)이 올라오면 명령이 그 창에 실린다
        assert_eq!(p.on_ready(10), Ready::Run { browser: 10, command: INCOGNITO });
        assert!(p.arm_incognito(10));
        // 시크릿 창(11)이 뜨면 닫는 것은 우리가 만든 임시 창뿐이다
        assert_eq!(p.on_ready(11), Ready::CloseScaffold(10));
        // 그 뒤에 올라오는 브라우저는 아무것도 닫게 하지 않는다
        assert_eq!(p.on_ready(78), Ready::Nothing);
    }

    #[test]
    fn a_browser_created_during_the_call_is_ours_and_leaves_no_stale_claim() {
        let mut p = Pending::default();
        p.begin(Some(INCOGNITO), true);
        // 생성 호출 안에서 올라온 브라우저(10)가 우리 창이다
        assert_eq!(p.on_ready(10), Ready::Run { browser: 10, command: INCOGNITO });
        p.finish_create(Some(10));
        assert!(p.own.is_none(), "the id returned by the call must not be claimed a second time");
        assert!(p.arm_incognito(10));
        assert_eq!(p.on_ready(11), Ready::CloseScaffold(10));
        // 임시 창은 한 번만 닫는다
        assert_eq!(p.on_ready(12), Ready::Nothing);
    }

    #[test]
    fn nothing_closes_when_the_incognito_command_could_not_run() {
        let mut p = Pending::default();
        scaffold_created_after_the_call(&mut p, 10);
        assert_eq!(p.on_ready(10), Ready::Run { browser: 10, command: INCOGNITO });
        assert!(p.arm_incognito(10));
        // 명령을 실행하지 못했다: 임시 창은 평범한 새 창으로 남고, 뒤에 올라오는 브라우저가 그 창을 닫게 하지 않는다
        p.disarm_incognito();
        assert_eq!(p.on_ready(11), Ready::Nothing);
    }

    #[test]
    fn a_plain_window_runs_its_command_only_in_the_window_the_app_created() {
        let mut p = Pending::default();
        p.begin(Some(idc::NEW_INCOGNITO_WINDOW as i32 + 1), false);
        p.finish_create(Some(20));
        // 다른 브라우저(탭)가 먼저 올라와도 명령을 가로채지 못한다
        assert_eq!(p.on_ready(5), Ready::Nothing);
        assert_eq!(p.on_ready(20), Ready::Run { browser: 20, command: INCOGNITO + 1 });
        // 임시 창이 아니므로 시크릿 창이 떠도 닫을 것이 없다
        assert!(!p.arm_incognito(20));
        assert_eq!(p.on_ready(21), Ready::Nothing);
    }

    /// 독 클릭: 사용자 브라우저 창으로만 정한다. 예전에는 AppKit이 "보이는 창이 있다"고 하면(표시기·덮는 화면 같은 보조 창, 투명한 숨은 작업공간 창도 센다)
    /// 그대로 맡겨, 사용자 창이 없거나 모두 최소화돼 있어도 아무 창도 나오지 않았다.
    #[test]
    fn a_dock_click_decides_on_user_browser_windows_only() {
        use UserWindow::*;
        // 보조 창이나 숨은 작업공간 창만 있다(사용자 창 없음): 새 창
        assert_eq!(reopen_action(false, true, &[]), Reopen::NewWindow);
        // 사용자 창이 모두 최소화돼 있다: 가장 최근에 쓴 창(맨 앞)을 편다. 새 창은 만들지 않는다
        assert_eq!(reopen_action(false, true, &[Minimized, Minimized]), Reopen::Unminimize(0));
        // 화면에 사용자 창이 있다: macOS의 평소 동작(앱을 앞으로)
        assert_eq!(reopen_action(false, true, &[Minimized, OnScreen]), Reopen::AppKit);
        // 있는지 모르는 창(첫 표시 전, 앱이 막 다시 보이는 중)이 있으면 새 창을 더하지 않는다
        assert_eq!(reopen_action(false, true, &[Unknown]), Reopen::AppKit);
        assert_eq!(reopen_action(false, true, &[Minimized, Unknown]), Reopen::AppKit);
    }

    /// 작업공간 창인지는 지금 그 창을 작업공간이 가졌는지로 정한다. 사용자가 아직 열린 작업공간에서 탭을 끌어 하나뿐인 사용자 창으로 옮긴 직후에는
    /// 컨트롤러가 그 탭의 창 번호를 아직 옛 작업공간 창으로 안다(창 소속은 CDP로 돌아가며 다시 묻는다, `pins.rs`의 `refresh_windows`).
    /// 그 낡은 번호로 정하면 사용자 창 전체가 작업공간 창으로 빠져 독 클릭이 창을 하나 더 만들었다.
    #[test]
    fn a_tab_just_dragged_out_of_a_workspace_does_not_hide_the_user_window() {
        const USER: usize = 0x10;
        const WORKSPACE: usize = 0x20;
        let owned = |w: usize| w == WORKSPACE;
        // 사용자 창: 방금 옮겨 온 탭(가장 최근, 컨트롤러는 아직 작업공간 창에 있다고 안다)과 원래 탭. 작업공간 창에는 에이전트 탭이 남았다
        let tabs = [(USER, 0), (USER, 2), (WORKSPACE, 1)];
        assert_eq!(user_window_order(&tabs, &[], owned), vec![USER]);
        // 옮겨 온 탭 하나만 든 새 창(탭을 창 밖으로 끌어 놓았다)도 사용자 창이다
        let tabs = [(USER, 0), (WORKSPACE, 1)];
        assert_eq!(user_window_order(&tabs, &[], owned), vec![USER]);
        // 거꾸로 사용자 탭을 작업공간 창으로 끌어 넣었어도(컨트롤러는 아직 사용자 창에 있다고 안다) 작업공간 창은 사용자 창이 아니다
        let tabs = [(WORKSPACE, 0), (USER, 1)];
        assert_eq!(user_window_order(&tabs, &[], owned), vec![USER]);
    }

    #[test]
    fn user_windows_come_most_recently_used_first() {
        let tabs = [(0x30, 5), (0x10, 3), (0x30, 1), (0x20, 2)];
        assert_eq!(user_window_order(&tabs, &[], |_| false), vec![0x30, 0x20, 0x10]);
    }

    /// 창 두 개가 모두 보이면 탭 사용 순서는 바뀌지 않는다: 가장 최근에 쓴 창은 마지막으로 주 창이 된 창이고(독 클릭이 펼 창),
    /// 주 창이 된 적이 없는 창은 그 뒤에 탭 사용 순서로 온다. 작업공간 창은 마지막으로 썼어도 빠진다.
    #[test]
    fn the_window_that_became_main_last_is_the_most_recent() {
        let tabs = [(0x10, 0), (0x20, 1), (0x30, 2)];
        assert_eq!(user_window_order(&tabs, &[0x30, 0x10], |_| false), vec![0x30, 0x10, 0x20]);
        assert_eq!(user_window_order(&tabs, &[0x20, 0x30, 0x10], |_| false), vec![0x20, 0x30, 0x10]);
        assert_eq!(user_window_order(&tabs, &[0x20, 0x30], |w| w == 0x20), vec![0x30, 0x10]);
    }

    /// 사이트가 연 팝업 창은 독 클릭이 세는 사용자 창이 아니다: 마지막으로 쓴 창이 팝업이어도 앞에 서지 않고,
    /// 화면에 팝업만 있고 사용자 창은 최소화돼 있으면 그 사용자 창을 편다. 팝업인지 모르면(핸들러를 잠글 수 없다) 사용자 창으로 센다.
    #[test]
    fn a_site_popup_is_not_a_user_window_for_a_dock_click() {
        const USER: usize = 0x10;
        const POPUP: usize = 0x20;
        const WORKSPACE: usize = 0x30;
        const UNSURE: usize = 0x40;
        let left_out = |w: usize| left_out_of_reopen(w == WORKSPACE, if w == POPUP { Some(true) } else if w == UNSURE { None } else { Some(false) });
        let tabs = [(POPUP, 0), (USER, 1), (WORKSPACE, 2), (UNSURE, 3)];
        assert_eq!(user_window_order(&tabs, &[POPUP, WORKSPACE, USER], left_out), vec![USER, UNSURE]);
        // 화면에 팝업만 있고 사용자 창은 최소화돼 있다: 팝업이 빠지므로 독 클릭은 그 사용자 창을 편다
        let tabs = [(POPUP, 0), (USER, 1)];
        let order = user_window_order(&tabs, &[POPUP, USER], left_out);
        assert_eq!(order, vec![USER]);
        assert_eq!(reopen_action(false, true, &[UserWindow::Minimized]), Reopen::Unminimize(0));
        // 팝업만 남았으면 사용자 창이 없다: 새 창을 연다
        assert!(user_window_order(&[(POPUP, 0)], &[POPUP], left_out).is_empty());
    }

    #[test]
    fn a_dock_click_while_quitting_or_starting_opens_nothing() {
        use UserWindow::*;
        // 끝내는 중: 아무것도 하지 않고 AppKit에도 하지 말라고 한다(크롬과 같다). 최소화된 창도 펴지 않는다
        assert_eq!(reopen_action(true, true, &[]), Reopen::Ignore);
        assert_eq!(reopen_action(true, true, &[Minimized]), Reopen::Ignore);
        assert!(!Reopen::Ignore.reply());
        // 켜지는 중(첫 창 전): 복원이 창을 만든다. 새 창을 더하지 않는다
        assert_eq!(reopen_action(false, false, &[]), Reopen::AppKit);
        // AppKit에 맡길 때만 YES
        assert!(Reopen::AppKit.reply() && !Reopen::NewWindow.reply() && !Reopen::Unminimize(0).reply());
    }

    #[test]
    fn a_new_window_command_without_a_follow_up_runs_nothing() {
        let mut p = Pending::default();
        p.begin(None, false);
        p.finish_create(Some(30));
        assert_eq!(p.on_ready(30), Ready::Nothing);
        // 생성이 실패했으면(번호 없음) 아무 브라우저도 우리 것으로 보지 않는다
        p.begin(Some(INCOGNITO), true);
        p.finish_create(None);
        assert_eq!(p.on_ready(31), Ready::Nothing);
        assert!(!p.arm_incognito(31));
    }
}
