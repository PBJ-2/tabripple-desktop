//! 개발자 도구가 어느 탭을 보는지 컨트롤러에 알린다. 컨트롤러가 개발자 도구 화면(`devtools://` 대상)만 보고는 어느 탭의 도구인지 알 수 없을 때가 있다
//! (크롬 안에서 여는 도구는 탭 번호를 주소에 싣지 않는다). 앞에 있던 탭(MRU)으로 짐작하면 창이 둘이고 창을 옮긴 일이 탭 보임 신호로 오지 않았을 때 엉뚱한 탭을 지킨다.
//!
//! 앱은 두 길로 안다.
//! - 도구를 여는 크롬 명령(`IDC_DEV_TOOLS` 등, 메뉴·단축키)이 어느 브라우저에 내려졌는가(`CommandHandler::on_chrome_command`의 `browser`).
//!   도구는 그 브라우저에서 열리므로 확실하다: 컨트롤러에 `devtools_opened_for`로 알린다.
//! - 위의 길로 오지 않은 경우(맥락 메뉴의 "검사" 등)에는 키 창의 활성 탭을 창 추적으로 알려 준다(`KeyWindowTab`): 컨트롤러가 짐작한 탭과 다르면 이쪽으로 바로잡는다.
//!   키 창은 AppKit의 `keyWindow`와 각 브라우저의 창 핸들이 든 `NSWindow`를 견줘서 가린다. 모르면 None이고 컨트롤러는 짐작을 그대로 둔다.
use crate::engine::controller;
use crate::handler::Handler;
use cef::*;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tabripple_core::tabs::KeyTabSource;

/// 개발자 도구를 여는 크롬 명령인가.
pub fn opens_devtools(command: i32) -> bool {
    matches!(command, sys::IDC_DEV_TOOLS | sys::IDC_DEV_TOOLS_CONSOLE | sys::IDC_DEV_TOOLS_DEVICES | sys::IDC_DEV_TOOLS_INSPECT | sys::IDC_DEV_TOOLS_TOGGLE)
}

/// 크롬 명령이 `browser`에 내려졌다(UI 스레드). 도구를 여는 명령이면 컨트롤러에 그 탭의 도구라고 알린다. 명령은 막지 않는다.
pub fn note_command(browser: &Browser, command: i32) {
    if !opens_devtools(command) {
        return;
    }
    let Some(target) = Handler::instance().and_then(|h| h.lock().ok().and_then(|h| h.target_of(browser.identifier()))) else { return };
    let Some(controller) = controller() else { return };
    tabripple_core::trace::log(format!("devtools: chrome command {command} was run on tab {target}"));
    controller.devtools_opened_for(&target);
}

/// 키 창의 활성 탭을 알려 준다(`KeyTabSource`).
pub struct KeyWindowTab;

/// UI 스레드 작업의 답을 기다리는 곳(작업 번호 → 답을 보낼 채널).
fn replies() -> &'static Mutex<HashMap<u64, std::sync::mpsc::Sender<Vec<String>>>> {
    static MAP: std::sync::OnceLock<Mutex<HashMap<u64, std::sync::mpsc::Sender<Vec<String>>>>> = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

/// UI 스레드 답을 기다려 주는 시간. 넘으면 모른다고 한다(컨트롤러는 짐작을 그대로 둔다).
const REPLY_WAIT: Duration = Duration::from_millis(1500);

impl KeyTabSource for KeyWindowTab {
    fn key_tab(&self) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
        Box::pin(async {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let id = NEXT.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = std::sync::mpsc::channel();
            replies().lock().ok()?.insert(id, tx);
            post_task(ThreadId::UI, Some(&mut AskKeyWindow::new(id)));
            // UI 스레드는 기다리지 않는다: 답은 별도 스레드가 기다린다
            let in_key_window = tokio::task::spawn_blocking(move || rx.recv_timeout(REPLY_WAIT).ok()).await.ok().flatten();
            if let Ok(mut m) = replies().lock() {
                m.remove(&id);
            }
            pick_active(in_key_window?, &controller()?.list_tabs())
        })
    }
}

/// 메뉴 막대 항목이 적용할 탭: 키 창(없으면 주 창)의 활성 탭을 지금 바로 알려 준다. UI 스레드(메뉴 항목을 확인하거나 실행하는 곳)에서만 부른다:
/// `KeyWindowTab`은 UI 스레드의 답을 기다리는 비동기 길이라 UI 스레드에서는 쓸 수 없다.
/// 탭의 `active` 표시는 렌더러의 보임 알림(visibilitychange)으로 고쳐지므로 탭을 막 바꾼 직후에는 앞 탭을 가리킬 수 있다. 그래서 먼저 크롬에게 그 창이 지금 고른 탭을 묻고
/// (`selected_in_window_of`), 물을 수 없을 때(창이 막 만들어지는 중 등)만 그 표시로 고른다.
pub fn key_window_tab_now() -> Option<String> {
    match key_window_selected() {
        Selected::Browser(b) => Handler::instance()?.lock().ok()?.target_of(b.identifier()),
        Selected::Tools | Selected::NoWindow => None,
        Selected::Unknown => pick_active(browsers_in_window(true), &controller()?.list_tabs()),
    }
}

/// 키 창(없으면 주 창)이 지금 고른 탭. UI 스레드에서만 부른다.
pub enum Selected {
    /// 그 탭의 브라우저.
    Browser(Browser),
    /// 개발자 도구 창이다(도구가 보는 탭이 아니다: 메뉴 항목을 적용할 탭이 없다).
    Tools,
    /// 키·주 창이 브라우저 창이 아니다(설정 창 등)거나 창이 없다.
    NoWindow,
    /// 브라우저 창이지만 크롬에게 물을 수 없었다.
    Unknown,
}

/// 키 창(없으면 주 창)이 지금 고른 탭을 크롬에게 묻는다(UI 스레드).
pub fn key_window_selected() -> Selected {
    let Some(any) = browsers_of_window(true).into_iter().next() else { return Selected::NoWindow };
    match selected_in_window_of(&any) {
        Some(b) if b.main_frame().is_some_and(|f| CefString::from(&f.url()).to_string().starts_with("devtools://")) => Selected::Tools,
        Some(b) => Selected::Browser(b),
        None => Selected::Unknown,
    }
}

/// 키 창(없으면 주 창)에 든 브라우저 하나(UI 스레드): 그 창에 크롬 명령을 내릴 때 쓴다(명령은 그 창의 고른 탭에 걸린다). 브라우저 창이 아니면 None.
pub fn key_window_browser() -> Option<Browser> {
    browsers_of_window(true).into_iter().next()
}

/// 창에서 고른 탭을 알아보는 데 쓰는 크롬 명령. 크롬은 창에 내려진 명령을 그 창이 고른 탭(`GetActiveWebContents`)의 브라우저와 함께
/// `CommandHandler::on_chrome_command`로 알려 준다(CEF `ChromeBrowserDelegate::HandleCommand` → `ChromeBrowserHostImpl::GetBrowserForBrowser`).
/// 확대 하위 메뉴의 자리 표시일 뿐 크롬의 `BrowserCommandController`에 처리하는 곳이 없어, 혹시 가로채지 못해도 하는 일이 없다. 모든 창에서 처음부터 켜져 있다.
const PROBE_COMMAND: i32 = sys::IDC_ZOOM_MENU;

/// 고른 탭 묻기 한 번의 상태(시험할 수 있게 브라우저 대신 아무 값이나 담는다).
struct Probe<T> {
    asking: bool,
    answer: Option<T>,
}

impl<T> Probe<T> {
    const fn new() -> Self {
        Probe { asking: false, answer: None }
    }

    fn begin(&mut self) {
        self.asking = true;
        self.answer = None;
    }

    /// 크롬이 명령을 알려 왔다. 묻는 중이고 묻는 명령이면 답을 받고 true(그 명령은 가로챈다). 그 밖에는 손대지 않는다(false).
    fn answer(&mut self, command: i32, value: impl FnOnce() -> T) -> bool {
        if !self.asking || command != PROBE_COMMAND {
            return false;
        }
        self.answer = Some(value());
        true
    }

    fn finish(&mut self) -> Option<T> {
        self.asking = false;
        self.answer.take()
    }
}

thread_local! {
    /// 지금 묻는 중인 것(UI 스레드).
    static PROBE: std::cell::RefCell<Probe<Browser>> = const { std::cell::RefCell::new(Probe::new()) };
}

/// `browser`가 든 창이 지금 고른 탭의 브라우저(UI 스레드). 크롬에게 묻는다: 그 창에 명령을 내리면 크롬이 고른 탭의 브라우저로 알려 주고, 앱은 그 명령을 가로챈다
/// (`answer_probe`). 명령은 같은 호출 안에서 처리되므로 답은 곧바로 있다. 그 창이 지금 명령을 받지 못하면(고른 탭이 아직 없다 등) None.
/// 핸들러 잠금을 쥔 채 부르지 않는다.
pub fn selected_in_window_of(browser: &Browser) -> Option<Browser> {
    let host = browser.host()?;
    if host.can_execute_chrome_command(PROBE_COMMAND) == 0 {
        return None;
    }
    PROBE.with(|p| p.borrow_mut().begin());
    host.execute_chrome_command(PROBE_COMMAND, WindowOpenDisposition::CURRENT_TAB);
    PROBE.with(|p| p.borrow_mut().finish())
}

/// `on_chrome_command`가 맨 먼저 부른다. 고른 탭을 묻는 명령이면 답을 받아 두고 true(크롬은 그 명령을 하지 않는다).
pub fn answer_probe(browser: &Browser, command: i32) -> bool {
    PROBE.with(|p| p.borrow_mut().answer(command, || browser.clone()))
}

/// 키 창에 든 브라우저들의 대상 중 그 창의 활성 탭. 개발자 도구 화면 자신은 고르지 않는다(도구가 보는 탭을 가리는 것이다).
fn pick_active(in_key_window: Vec<String>, tabs: &[tabripple_core::TabView]) -> Option<String> {
    // 창 하나에는 활성 탭이 하나다. 창을 가리지 못해 여러 창의 활성 탭이 후보면 가장 최근에 쓴 탭을 고른다
    tabs.iter().filter(|t| t.active && !t.url.starts_with("devtools://") && in_key_window.contains(&t.id)).max_by_key(|t| t.last_active).map(|t| t.id.clone())
}

wrap_task! {
    struct AskKeyWindow {
        id: u64,
    }

    impl Task {
        fn execute(&self) {
            let targets = browsers_in_key_window();
            if let Some(tx) = replies().lock().ok().and_then(|mut m| m.remove(&self.id)) {
                let _ = tx.send(targets);
            }
        }
    }
}

/// 키 창이 보여 주는 브라우저들의 대상 id(UI 스레드). 앱이 앞에 없어 키 창이 없으면 빈 목록.
fn browsers_in_key_window() -> Vec<String> {
    browsers_in_window(false)
}

/// 키 창이 보여 주는 브라우저들의 대상 id. `fallback_main`이면 키 창이 없을 때 주 창(`mainWindow`: 앱이 뒤로 물러나도 마지막 주 창이 남는다), 그것도 없으면 가장 앞의 창을 쓴다.
/// 그 창이 브라우저 창이 아니면 빈 목록이다: 다른 창의 탭으로 대신하지 않는다.
/// 메뉴 막대 항목이 쓴다: 메뉴를 누를 때 앱은 앞에 있지만, 가상 디스플레이에서 도는 시험은 앱이 앞으로 나오지 못해 키 창이 없다.
fn browsers_in_window(fallback_main: bool) -> Vec<String> {
    let browsers = browsers_of_window(fallback_main);
    let Some(handler) = Handler::instance() else { return Vec::new() };
    let Ok(h) = handler.lock() else { return Vec::new() };
    browsers.iter().filter_map(|b| h.target_of(b.identifier())).collect()
}

/// 키 창(`fallback_main`이면 위와 같이 주 창, 가장 앞의 창)에 든 브라우저들. 그 창이 브라우저 창이 아니면 빈 목록이다.
#[cfg(target_os = "macos")]
fn browsers_of_window(fallback_main: bool) -> Vec<Browser> {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    let Some(handler) = Handler::instance() else { return Vec::new() };
    let Ok(h) = handler.lock() else { return Vec::new() };
    let mut out = Vec::new();
    // SAFETY: AppKit의 표준 조회 메시지와 CEF가 준 `NSView`(또는 `NSWindow`)만 쓰고, UI 스레드에서 부른다.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        // 숨긴 AI 작업공간 창은 사용자가 보는 창이 아니다(`hidden_ws`, 확인 창의 `approve::host_window`와 같은 기준): 그 창의 탭에 메뉴 항목을 적용하지 않는다.
        // 숨긴 창은 키·주 창이 될 수 없지만, 보이던 작업공간 창을 닫기 단추로 다시 숨기면 주 창 자리에 남을 수 있고, 가장 앞의 창으로는 언제나 나올 수 있다
        let seen = |w: *mut AnyObject| -> *mut AnyObject { if !w.is_null() && crate::hidden_ws::is_hidden(w) { std::ptr::null_mut() } else { w } };
        let mut key: *mut AnyObject = seen(msg_send![app, keyWindow]);
        if key.is_null() && fallback_main {
            key = seen(msg_send![app, mainWindow]);
        }
        // 주 창도 없으면(앱이 한 번도 활성이 되지 못했다) 가장 앞의, 보이는 창(숨긴 작업공간 창은 건너뛴다)
        if key.is_null() && fallback_main {
            let windows: *mut AnyObject = msg_send![app, orderedWindows];
            if !windows.is_null() {
                let n: usize = msg_send![windows, count];
                for i in 0..n {
                    let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                    let visible: Bool = if w.is_null() { Bool::NO } else { msg_send![w, isVisible] };
                    if visible.as_bool() && !seen(w).is_null() {
                        key = w;
                        break;
                    }
                }
            }
        }
        if key.is_null() && !fallback_main {
            return out;
        }
        for b in h.browsers() {
            let Some(host) = b.host() else { continue };
            let handle = host.window_handle() as *mut AnyObject;
            let Some(obj) = handle.as_ref() else { continue };
            let is_window: Bool = msg_send![obj, isKindOfClass: class!(NSWindow)];
            let window: *mut AnyObject = if is_window.as_bool() { handle } else { msg_send![obj, window] };
            if !key.is_null() && window == key {
                out.push(b.clone());
            }
        }
    }
    // 가린 창이 브라우저 창이 아니거나(설정 화면 창, 키·주 창이 없는 경우 포함) 그 창의 탭을 못 찾았으면 빈 목록이다: 메뉴 항목은 꺼진다.
    // 다른 창에 있는 탭이나 뒤에 있는 탭에 대신 적용하지 않는다(보고 있지 않은 탭·사이트가 바뀌면 안 된다)
    out
}

#[cfg(not(target_os = "macos"))]
fn browsers_of_window(_fallback_main: bool) -> Vec<Browser> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabripple_core::TabView;

    fn tab(id: &str, url: &str, active: bool) -> TabView {
        TabView {
            id: id.into(), url: url.into(), title: id.into(), pinned: false, active, frozen: false, loading: false, attached: true, opener: None, window_id: 0,
            last_active: 0, live_app: false, memory: None,
        }
    }

    /// 도구를 여는 명령만 알린다: 새로고침·북마크·탭 이동 같은 명령은 아니다.
    #[test]
    fn only_the_commands_that_open_devtools_are_reported() {
        for c in [sys::IDC_DEV_TOOLS, sys::IDC_DEV_TOOLS_CONSOLE, sys::IDC_DEV_TOOLS_DEVICES, sys::IDC_DEV_TOOLS_INSPECT, sys::IDC_DEV_TOOLS_TOGGLE] {
            assert!(opens_devtools(c), "{c}");
        }
        for c in [sys::IDC_RELOAD, sys::IDC_BOOKMARK_THIS_TAB, sys::IDC_BACK, sys::IDC_NEW_TAB] {
            assert!(!opens_devtools(c), "{c}");
        }
    }

    /// 키 창에 든 브라우저 가운데 그 창에서 활성인 탭을 고른다: 다른 창의 활성 탭도, 키 창의 가려진 탭도, 도구 화면도 아니다.
    #[test]
    fn the_key_windows_active_tab_is_picked() {
        let tabs = vec![tab("a1", "https://a.com/", false), tab("a2", "https://a2.com/", true), tab("b1", "https://b.com/", true), tab("dev", "devtools://devtools/bundled/x.html", true)];
        assert_eq!(pick_active(vec!["a1".into(), "a2".into()], &tabs).as_deref(), Some("a2"));
        assert_eq!(pick_active(vec!["b1".into()], &tabs).as_deref(), Some("b1"));
        assert_eq!(pick_active(vec!["dev".into()], &tabs), None, "the tools window is not the tab being inspected");
        assert_eq!(pick_active(vec![], &tabs), None, "no key window");
    }

    /// 고른 탭을 묻는 명령은 앱이 물을 때만 가로챈다: 묻지 않을 때 같은 명령이 와도, 물을 때 다른 명령이 와도 크롬에 그대로 둔다.
    #[test]
    fn the_probe_only_takes_its_own_command_while_asking() {
        let mut p: Probe<i32> = Probe::new();
        assert!(!p.answer(PROBE_COMMAND, || 1), "not asking: the command is Chrome's");
        p.begin();
        assert!(!p.answer(sys::IDC_ZOOM_PLUS, || 2), "another command is not the answer");
        assert!(p.answer(PROBE_COMMAND, || 3));
        assert_eq!(p.finish(), Some(3));
        assert!(!p.answer(PROBE_COMMAND, || 4), "asking ended");
        // 크롬이 명령을 알려 오지 않았다(창이 명령을 받지 못했다): 답이 없다. 지난 답이 남지 않는다
        p.begin();
        assert_eq!(p.finish(), None);
    }

    /// 묻는 명령은 크롬이 처리하지 않는 자리 표시 명령이고, 앱이 따로 다루는 명령(확대·새로고침·개발자 도구)과 겹치지 않는다.
    #[test]
    fn the_probe_command_is_inert() {
        assert!(!opens_devtools(PROBE_COMMAND));
        for c in [sys::IDC_ZOOM_PLUS, sys::IDC_ZOOM_MINUS, sys::IDC_ZOOM_NORMAL, sys::IDC_RELOAD, sys::IDC_BOOKMARK_THIS_TAB, sys::IDC_CLOSE_TAB, sys::IDC_CLOSE_WINDOW] {
            assert_ne!(PROBE_COMMAND, c);
        }
    }
}
