//! 동결 탭에 내린 크롬 명령 가운데 동결 화면이 아니라 진짜 페이지에 해야 하는 것: 새로고침, "이 탭 북마크", 확대·축소(Cmd +/-/0).
//! 동결 화면은 `tabripple://frozen/…` 주소와 원래 제목(옛 버전은 "⏸ " 표지를 붙였다)을 가진 정지 화면이다. 새로고침하면 같은 정지 화면이 다시 뜨고,
//! 북마크하면 그 내부 주소와 제목이 저장된다. 크롬의 명령을 가로채 탭을 먼저 되살린 뒤에 명령을 이어 한다.
//! 확대는 호스트별이라 복사본에서 확대하면 사이트가 아니라 복사본 호스트(같은 확대 단계의 복사본 모두, `copy_zoom.rs`)의 배율이 바뀌고
//! 되살리면 사이트는 원래 배율로 돌아온다. 그래서 크롬에서 그 페이지를 확대했을 때처럼 되살린 사이트를 확대한다(사용자가 고른 사이트 배율 변경이다).
//! 다시 하는 명령은 되살린 그 탭에만 건다(`replay_for`): 되살리는 사이 사용자가 같은 창의 다른 탭을 골라도 그 탭은 건드리지 않는다.
//! 페이지 자체에 하는 명령(인쇄, 페이지 저장, 소스 보기, 탭 복제, QR 코드, 바로가기 만들기, 내 기기로 보내기)도 복사본에 하면 내부 주소와 정지 화면을 인쇄·저장·복제한다:
//! 크롬에서는 늘 살아 있는 페이지에 하므로 되살린 뒤 같은 명령을 한다(`is_page_command`). 링크 이메일로 보내기와 링크 복사는 되살리지 않고 원래 주소로 한다
//! (`email_link`, 크롬도 주소와 제목만 쓴다). 페이지 오른쪽 클릭 메뉴의 같은 명령(새로고침, 다른 이름으로 저장, 인쇄, 소스 보기)도 이 길을 탄다(`keepmenu.rs`).
//! 크롬은 사본 주소(`tabripple://`)의 페이지 저장을 꺼 두므로 메뉴 막대의 저장(⌘S)은 앱 델리게이트가 받고(`save_page_from_menu`),
//! 사본의 오른쪽 클릭 메뉴는 크롬에서 그 자리를 오른쪽 클릭한 메뉴처럼 고친다(`copy_menu`: 되살림 앵커의 링크 메뉴 대신 페이지 메뉴, 사본 주소 항목 빼기).
use crate::engine::{controller, spawn};
use crate::handler::Handler;
use cef::*;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 되살린 뒤 진짜 페이지가 뜨기를 기다려 주는 시간. 넘기면 그냥 명령을 이어 한다(북마크가 영영 안 되는 일이 없게).
const LOAD_PATIENCE: Duration = Duration::from_secs(15);

/// 우리가 다시 실행하는 명령(가로채지 않고 통과시킨다)의 (브라우저 번호, 명령).
fn replaying() -> &'static Mutex<HashSet<(i32, i32)>> {
    static SET: OnceLock<Mutex<HashSet<(i32, i32)>>> = OnceLock::new();
    SET.get_or_init(Default::default)
}

/// 되살린 뒤 같은 명령을 다시 실행해야 하는가. 일반 새로고침은 되살리는 것이 곧 새로고침이다(진짜 페이지를 새로 불러온다).
/// 캐시를 건너뛰는 새로고침(Cmd+Shift+R)과 캐시를 비우는 새로고침은 되살리는 불러오기가 캐시를 그대로 쓰므로 되살린 페이지에 다시 해야 한다.
/// 북마크는 되살려 진짜 주소와 제목이 생긴 뒤에 해야 한다.
fn replays_after_revive(command: i32) -> bool {
    command != sys::IDC_RELOAD && revives_first(command)
}

/// 동결 탭에 내리면 먼저 되살리는 명령: 새로고침, 북마크, 확대, 페이지 자체에 하는 명령.
fn revives_first(command: i32) -> bool {
    is_reload(command) || command == sys::IDC_BOOKMARK_THIS_TAB || is_zoom(command) || is_page_command(command)
}

/// 페이지 자체에 하는 명령인가: 인쇄(크롬 인쇄 창, 시스템 인쇄 창), 페이지를 다른 이름으로 저장, 페이지 소스 보기, 탭 복제, QR 코드 만들기, 바로가기 만들기, 내 기기로 보내기.
/// 복사본에 하면 정지 화면을 인쇄·저장하고 `tabripple://` 주소의 소스·복제 탭·QR 코드·바로가기를 만든다. 되살린 진짜 페이지에 다시 한다.
fn is_page_command(command: i32) -> bool {
    [
        sys::IDC_PRINT,
        sys::IDC_BASIC_PRINT,
        sys::IDC_SAVE_PAGE,
        sys::IDC_VIEW_SOURCE,
        sys::IDC_DUPLICATE_TAB,
        sys::IDC_QRCODE_GENERATOR,
        sys::IDC_CREATE_SHORTCUT,
        sys::IDC_SEND_TAB_TO_SELF,
    ]
    .contains(&command)
}

/// 크롬의 "링크 이메일로 보내기"(`chrome::EmailPageLocation`)가 여는 메일 주소: 제목은 "Fwd: <페이지 제목>", 본문은 빈 줄 둘과 페이지 주소다.
/// 값은 크롬의 `base::EscapeQueryParamValue(…, false)`처럼 영숫자와 `-_.!~*'()`만 그대로 두고 나머지 바이트는 `%XX`로 쓴다.
fn email_link(url: &str, title: &str) -> String {
    fn escape(s: &str) -> String {
        s.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect()
    }
    format!("mailto:?subject=Fwd:%20{}&body=%0A%0A{}", escape(title), escape(url))
}

/// 링크 이메일로 보내기·링크 복사(UI 스레드): 동결 탭이면 원래 주소로 하고 true(크롬 명령은 하지 않는다). 시크릿 탭도 크롬처럼 한다.
fn act_on_original_url(tab: &str, command: i32) -> bool {
    let Some(info) = controller().and_then(|c| c.list_tabs().into_iter().find(|t| t.id == tab)) else { return false };
    if command == sys::IDC_EMAIL_PAGE_LOCATION {
        open_external(&email_link(&info.url, tabripple_core::frozen_mark::strip(&info.title)));
    } else {
        crate::menufeeds::copy_url_to_pasteboard(&info.url);
    }
    tabripple_core::trace::log(format!("frozen command: chrome command {command} on frozen tab {tab}: used the original address"));
    true
}

/// 주소를 macOS가 정한 앱으로 연다(메일 앱 등, 크롬의 `platform_util::OpenExternal`). 메인 스레드.
#[cfg(target_os = "macos")]
fn open_external(url: &str) {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool};
    use objc2_foundation::{NSString, NSURL};
    let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else { return };
    // SAFETY: NSWorkspace의 표준 메시지를 메인 스레드(CEF UI 스레드)에서 보낸다
    unsafe {
        let ws: *mut AnyObject = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        if let Some(ws) = ws.as_ref() {
            let _: Bool = msg_send![ws, openURL: &*ns_url];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn open_external(_: &str) {}

/// 이 명령이 확대·축소·실제 크기인가. 되살린 사이트에 다시 한다. 되살리지 못해 탭이 아직 복사본이면 하지 않는다(복사본 호스트의 배율을 바꾸게 된다).
fn is_zoom(command: i32) -> bool {
    command == sys::IDC_ZOOM_PLUS || command == sys::IDC_ZOOM_MINUS || command == sys::IDC_ZOOM_NORMAL
}

/// 되살린 탭에 명령을 다시 하는 방법. 크롬 명령(`execute_chrome_command`)은 탭이 아니라 창에 내려 그 창의 **지금 고른 탭**에 걸리므로
/// (CEF의 `ExecuteChromeCommand`는 `chrome::ExecuteCommandWithDisposition(창, …)`이고 확대·새로고침·북마크는 그 창의 활성 탭에 한다),
/// 되살리는 사이에 사용자가 같은 창의 다른 탭을 골랐으면 그 탭이 확대·새로고침·북마크된다. 그래서 탭을 집어 할 수 있는 것은 그 탭의 브라우저에 직접 한다.
#[derive(Debug, PartialEq)]
enum Replay {
    /// 그 탭의 확대·축소·실제 크기(`CefBrowserHost::Zoom`: 크롬의 `chrome::Zoom`과 같은 `PageZoom::Zoom`을 그 탭의 WebContents에 한다).
    Zoom(ZoomCommand),
    /// 그 탭을 캐시를 건너뛰고 새로고침한다(`CefBrowser::ReloadIgnoreCache`).
    ReloadIgnoringCache,
    /// 크롬 명령으로 한다(그 탭이 창에서 고른 탭일 때만: 북마크, 캐시 비우기).
    Chrome,
}

/// 되살린 탭(`selected`: 그 창에서 지금 고른 탭인가)에 `command`를 다시 하는 방법. None이면 하지 않는다:
/// 북마크는 고른 탭에만 걸리므로 다른 탭을 골랐으면 버린다(다른 탭을 북마크하지 않는다). 캐시를 비우는 새로고침은 고른 탭이 아니면
/// 캐시를 비우지 않고 그 탭만 캐시를 건너뛰고 새로고침한다.
fn replay_for(command: i32, selected: bool) -> Option<Replay> {
    match command {
        c if c == sys::IDC_ZOOM_PLUS => Some(Replay::Zoom(ZoomCommand::IN)),
        c if c == sys::IDC_ZOOM_MINUS => Some(Replay::Zoom(ZoomCommand::OUT)),
        c if c == sys::IDC_ZOOM_NORMAL => Some(Replay::Zoom(ZoomCommand::RESET)),
        c if c == sys::IDC_RELOAD_BYPASSING_CACHE => Some(Replay::ReloadIgnoringCache),
        c if c == sys::IDC_RELOAD_CLEARING_CACHE => Some(if selected { Replay::Chrome } else { Replay::ReloadIgnoringCache }),
        _ => selected.then_some(Replay::Chrome),
    }
}

/// 이 브라우저(탭)가 지금 동결 화면이면 그 탭의 대상 id.
fn frozen_target(browser: &Browser) -> Option<String> {
    let target = Handler::instance()?.lock().ok()?.target_of(browser.identifier())?;
    controller()?.list_tabs().into_iter().find(|t| t.id == target && t.frozen).map(|t| t.id)
}

/// 이 명령이 페이지 안 찾기(찾기 창 열기, 다음·이전 찾기)인가. 찾기는 페이지에 신뢰된 입력 이벤트를 보내지 않아, 되살리는 중인 탭의 위치 맞추기가
/// 사용자가 만졌다고 알 수 없다. 그대로 두면 찾은 글자가 있는 곳에서 저장 위치로 도로 끌어 가므로 이 명령이 내려오면 맞추기를 그만두게 한다.
fn is_find(command: i32) -> bool {
    command == sys::IDC_FIND || command == sys::IDC_FIND_NEXT || command == sys::IDC_FIND_PREVIOUS
}

/// 이 브라우저(탭)에서 사용자가 찾기를 썼음을 컨트롤러에 알린다(UI 스레드): 되살리는 중이면 위치 맞추기가 손을 뗀다(`Controller::note_find`).
fn note_find(browser: &Browser) {
    let Some(target) = Handler::instance().and_then(|h| h.lock().ok().and_then(|h| h.target_of(browser.identifier()))) else { return };
    if let Some(controller) = controller() {
        controller.note_find(&target);
    }
}

wrap_find_handler! {
    pub struct FindResults;

    impl FindHandler {
        /// 찾기 결과가 왔다(`CefBrowserHost::Find`로 한 찾기). 일치가 있으면 크로미움이 그 글자로 페이지를 옮기므로 되살리는 중인 위치 맞추기는 손을 뗀다.
        /// (크롬 모양 찾기 창의 결과는 이 처리기로 오지 않을 수 있다: 그 길은 위의 `is_find`로 `on_chrome_command`에서 잡는다)
        fn on_find_result(
            &self,
            browser: Option<&mut Browser>,
            _identifier: ::std::os::raw::c_int,
            count: ::std::os::raw::c_int,
            _selection_rect: Option<&Rect>,
            _active_match_ordinal: ::std::os::raw::c_int,
            _final_update: ::std::os::raw::c_int,
        ) {
            if let (Some(browser), true) = (browser, count > 0) {
                note_find(browser);
            }
        }
    }
}

/// 이 명령이 새로고침인가.
fn is_reload(command: i32) -> bool {
    command == sys::IDC_RELOAD || command == sys::IDC_RELOAD_BYPASSING_CACHE || command == sys::IDC_RELOAD_CLEARING_CACHE
}

/// 크롬의 앱 메뉴(툴바 ⋮) 항목·주소창 아이콘·툴바 단추를 보이고 켤지 묻는 질문에 내는 답: 늘 "크롬 기본대로"(1 = true).
/// CEF C++의 `CefCommandHandler` 기본 구현은 넷 다 true를 돌려주지만, cef-rs는 C 함수 자리를 모두 채우고 덮어쓰지 않은 메서드는 `Default::default()`(0 = false)를 돌려준다.
/// 그래서 `on_chrome_command`만 쓰면 크롬이 앱 메뉴의 모든 항목을 숨겨 ⋮ 메뉴에 "(비어있음)"만 남고, 주소창 아이콘(북마크 별, 확대, 번역 등)과 툴바 단추도 숨는다.
/// 우리는 크롬 UI를 숨기지 않으므로 넷 다 이 값을 돌려준다.
const CHROME_DEFAULT: ::std::os::raw::c_int = 1;

wrap_command_handler! {
    pub struct FrozenCommands;

    impl CommandHandler {
        /// 앱 메뉴(⋮) 항목: 크롬 기본대로 보인다(`CHROME_DEFAULT`).
        fn is_chrome_app_menu_item_visible(&self, _browser: Option<&mut Browser>, _command_id: ::std::os::raw::c_int) -> ::std::os::raw::c_int {
            CHROME_DEFAULT
        }

        /// 앱 메뉴(⋮) 항목: 크롬이 켜 둔 것은 켜 둔다(`CHROME_DEFAULT`).
        fn is_chrome_app_menu_item_enabled(&self, _browser: Option<&mut Browser>, _command_id: ::std::os::raw::c_int) -> ::std::os::raw::c_int {
            CHROME_DEFAULT
        }

        /// 주소창 아이콘(북마크 별, 확대, 번역, 비밀번호 등): 크롬 기본대로 보인다(`CHROME_DEFAULT`).
        fn is_chrome_page_action_icon_visible(&self, _icon_type: ChromePageActionIconType) -> ::std::os::raw::c_int {
            CHROME_DEFAULT
        }

        /// 툴바 단추(프로필, 미디어, 에너지 절약 등): 크롬 기본대로 보인다(`CHROME_DEFAULT`).
        fn is_chrome_toolbar_button_visible(&self, _button_type: ChromeToolbarButtonType) -> ::std::os::raw::c_int {
            CHROME_DEFAULT
        }

        /// 1을 돌려주면 크롬은 그 명령을 하지 않는다.
        fn on_chrome_command(&self, browser: Option<&mut Browser>, command_id: ::std::os::raw::c_int, _disposition: WindowOpenDisposition) -> ::std::os::raw::c_int {
            let Some(browser) = browser else { return 0 };
            // 앱이 창의 고른 탭을 크롬에게 묻는 중이다(`devtools::selected_in_window_of`): 답을 받고 명령은 하지 않는다
            if crate::devtools::answer_probe(browser, command_id) {
                return 1;
            }
            // 개발자 도구를 여는 명령이면 어느 탭에서 여는지 컨트롤러에 알린다(명령은 막지 않는다)
            crate::devtools::note_command(browser, command_id);
            // 찾기(Cmd+F·다음·이전): 되살리는 중인 탭의 위치 맞추기가 손을 떼게 한다. 명령은 막지 않는다(크롬이 찾기 창을 연다)
            if is_find(command_id) {
                note_find(browser);
                return 0;
            }
            // 사용자의 다른 크롬 프로필에 있는 작업공간 창의 새 탭(Cmd+T): 그 작업공간의 탭으로 연다(`profiles::route_command`)
            if crate::profiles::route_command(browser, command_id) {
                return 1;
            }
            // ⋮ 메뉴의 도움말 ▸ 정보(`IDC_ABOUT`): 크롬은 `chrome://help`를 여는데 CEF에는 그 화면이 없다(ERR_INVALID_URL). 메뉴 막대의 정보처럼 설정 화면의 버전 칸을 연다
            if command_id == sys::IDC_ABOUT {
                crate::engine::open_about();
                return 1;
            }
            // 닫은 탭 다시 열기: 앱을 다시 켠 직후에는 되살리지 않고 남겨 둔 지난 세션이 먼저다(`reopen.rs`)
            #[cfg(target_os = "macos")]
            if command_id == crate::reopen::COMMAND && crate::reopen::intercept() {
                return 1;
            }
            // 탭 닫기·창 닫기가 AI 작업공간 화면이 덮고 있는 창에 내려왔다(메뉴를 마우스로 골랐다. 단축키는 덮는 화면이 먼저 받는다):
            // 보이지 않는 탭·창 대신 덮는 화면을 닫는다(`agent_ui::close_overlay_on`)
            #[cfg(target_os = "macos")]
            if (command_id == sys::IDC_CLOSE_TAB || command_id == sys::IDC_CLOSE_WINDOW) && crate::agent_ui::close_overlay_on(crate::handler::window_of(browser)) {
                return 1;
            }
            // 창 닫기(Cmd+Shift+W, 파일 메뉴): 사용자가 열어 둔 작업공간 창이면 닫지 않고 다시 숨긴다(빨간 닫기 버튼과 같다). 작업공간을 끝내는 일은 따로다
            #[cfg(target_os = "macos")]
            if command_id == sys::IDC_CLOSE_WINDOW && crate::hidden_ws::hide_instead_of_close(crate::handler::window_of(browser)) {
                return 1;
            }
            i32::from(intercept(browser, command_id))
        }
    }
}

/// 동결 탭에 내린 명령을 진짜 페이지에 하게 가로챈다(UI 스레드). 가로챘으면 true(크롬·CEF는 그 명령을 하지 않는다).
/// 크롬 명령(`on_chrome_command`)과 페이지 오른쪽 클릭 메뉴의 명령(`keepmenu::KeepContextMenu`)이 함께 쓴다.
pub fn intercept(browser: &Browser, command_id: i32) -> bool {
    if command_id == sys::IDC_EMAIL_PAGE_LOCATION || command_id == sys::IDC_COPY_URL {
        return frozen_target(browser).is_some_and(|tab| act_on_original_url(&tab, command_id));
    }
    if !revives_first(command_id) {
        return false;
    }
    if replaying().lock().map(|mut s| s.remove(&(browser.identifier(), command_id))).unwrap_or(false) {
        return false;
    }
    let Some(tab) = frozen_target(browser) else { return false };
    let Some(controller) = controller().cloned() else { return false };
    tabripple_core::trace::log(format!("frozen command: chrome command {command_id} on frozen tab {tab}: reviving first"));
    // 일반 새로고침: 되살리면 진짜 페이지가 뜬다(그게 새로고침이 하려던 일이다). 캐시를 건너뛰거나 비우는 새로고침과 북마크:
    // 되살려 진짜 페이지가 뜬 뒤에 같은 명령을 다시 한다(캐시를 건너뛰는 불러오기, 진짜 주소와 제목).
    let again = replays_after_revive(command_id).then(|| (browser.identifier(), command_id));
    // 되살린 뒤 명령을 할 때 그 문서가 이 동결 탭의 원래 문서인지 견주려고 원래 주소를 적어 둔다
    let original = controller.list_tabs().into_iter().find(|t| t.id == tab).map(|t| t.url).unwrap_or_default();
    spawn(async move {
        if let Err(e) = controller.user_revive(&tab).await {
            tabripple_core::trace::log(format!("frozen command: revive of {tab} failed: {e}"));
        }
        let Some((browser_id, command)) = again else { return };
        let start = Instant::now();
        loop {
            let ready = controller.list_tabs().into_iter().find(|t| t.id == tab).is_none_or(|t| !t.frozen && !t.loading);
            if ready || start.elapsed() > LOAD_PATIENCE {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // 확대와 페이지 명령은 되살린 사이트에만 한다: 아직 복사본이면 복사본 호스트의 배율을 바꾸거나 정지 화면을 인쇄·저장하게 된다
        if (is_zoom(command) || is_page_command(command)) && controller.list_tabs().into_iter().any(|t| t.id == tab && t.frozen) {
            tabripple_core::trace::log(format!("frozen command: {tab} is still a copy: not running chrome command {command} on it"));
            return;
        }
        post_task(ThreadId::UI, Some(&mut ReplayCommand::new(browser_id, command, tab, original)));
    });
    true
}

/// 메뉴 막대의 "페이지를 다른 이름으로 저장…"(⌘S)을 어떻게 하는가.
#[derive(Debug, PartialEq)]
enum SaveRoute {
    /// 동결 탭: 되살린 진짜 페이지를 저장한다(`intercept`). 크롬은 `tabripple://` 사본을 저장할 수 없는 페이지로 보아 이 명령을 꺼 두지만
    /// (`chrome::CanSavePage` → `content::IsSavableURL`: http·https·file 등만. CEF의 스킴 등록에는 저장할 수 있는 스킴으로 올리는 선택지가 없다),
    /// 크롬에서는 그 페이지를 저장할 수 있으므로 켜 둔다.
    Revive,
    /// 살아 있는 탭: 크롬 명령 그대로.
    Chrome,
}

/// `frozen`: 키 창의 고른 탭이 동결 탭인가. `chrome_allows`: 크롬이 지금 그 창에서 페이지 저장을 할 수 있다고 하는가. None이면 메뉴 항목을 끈다.
fn save_route(frozen: bool, chrome_allows: bool) -> Option<SaveRoute> {
    if frozen {
        Some(SaveRoute::Revive)
    } else {
        chrome_allows.then_some(SaveRoute::Chrome)
    }
}

/// 키 창의 고른 탭과 그 탭의 저장 방법(UI 스레드).
#[cfg(target_os = "macos")]
fn save_target() -> Option<(Browser, SaveRoute)> {
    let crate::devtools::Selected::Browser(browser) = crate::devtools::key_window_selected() else { return None };
    let chrome_allows = browser.host().is_some_and(|h| h.can_execute_chrome_command(sys::IDC_SAVE_PAGE) != 0);
    let route = save_route(frozen_target(&browser).is_some(), chrome_allows)?;
    Some((browser, route))
}

/// 메뉴 막대의 "페이지를 다른 이름으로 저장…"을 켜 둘 것인가(UI 스레드, 메뉴를 열 때와 ⌘S를 누를 때).
#[cfg(target_os = "macos")]
pub fn save_page_enabled() -> bool {
    save_target().is_some()
}

/// 메뉴 막대의 "페이지를 다른 이름으로 저장…"(⌘S)을 눌렀다(UI 스레드). 동결 탭이면 되살린 뒤 진짜 페이지의 저장 창을 연다.
#[cfg(target_os = "macos")]
pub fn save_page_from_menu() {
    match save_target() {
        Some((browser, SaveRoute::Revive)) => {
            intercept(&browser, sys::IDC_SAVE_PAGE);
        }
        Some((browser, SaveRoute::Chrome)) => {
            if let Some(host) = browser.host() {
                host.execute_chrome_command(sys::IDC_SAVE_PAGE, WindowOpenDisposition::CURRENT_TAB);
            }
        }
        None => {}
    }
}

/// 사본 화면의 오른쪽 클릭 메뉴에서 "다른 이름으로 저장"(크롬의 `IDC_SAVE_PAGE`)을 대신하는 앱 몫 명령. 크롬은 사본 주소의 페이지 저장을 꺼 두고
/// CEF는 크롬 명령의 켜짐을 앱이 켜게 해 주지 않으므로(앱 몫 번호만 늘 켜진다) 같은 이름의 앱 항목으로 바꿔 끼우고, 누르면 되살린 진짜 페이지를 저장한다.
pub const SAVE_COMMAND: i32 = sys::cef_menu_id_t::MENU_ID_USER_FIRST as i32 + 2;

/// 메뉴 모형에서 읽은 구분선의 번호(크로미움 `ui::MenuModel::kSeparatorId`).
pub const SEPARATOR: i32 = -1;

/// 사본 화면의 오른쪽 클릭 메뉴를 고친 뒤의 한 자리.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Slot {
    /// 크롬이 만든 메뉴의 그 차례 항목을 그대로 둔다.
    Old(usize),
    /// 구분선을 넣는다.
    Sep,
    /// 이 명령의 항목을 넣는다.
    New(i32),
}

/// 크롬 링크 메뉴의 링크 항목(링크를 새 탭·창·시크릿 창·분할 화면·다른 프로필·다른 앱으로 열기, 링크 저장, 링크 주소·글 복사, 읽기 목록에 더하기).
/// `IDC_CONTENT_CONTEXT_OPENLINKNEWTAB`(50100)부터 크롬의 "Link items" 칸(50119까지), 프로필 항목 칸(`IDC_OPEN_LINK_IN_PROFILE_FIRST`부터 100개), 다른 앱으로 열기 하위 메뉴.
fn is_link_item(command: i32) -> bool {
    (sys::IDC_CONTENT_CONTEXT_OPENLINKNEWTAB..sys::IDC_CONTENT_CONTEXT_SAVEIMAGEAS).contains(&command)
        || (sys::IDC_OPEN_LINK_IN_PROFILE_FIRST..sys::IDC_OPEN_LINK_IN_PROFILE_FIRST + 100).contains(&command)
        || command == sys::IDC_CONTENT_CONTEXT_OPENLINKWITH
}

/// 크롬의 그림·동영상·소리 항목(그림 저장·주소 복사·그림 복사·새 탭에서 열기·이미지 검색, 동영상 프레임·저장·주소 …): 50120~50137, 그리고 그 주소의 QR 코드.
fn is_media_item(command: i32) -> bool {
    (sys::IDC_CONTENT_CONTEXT_SAVEIMAGEAS..=sys::IDC_CONTENT_CONTEXT_PICTUREINPICTURE).contains(&command) || command == sys::IDC_CONTENT_CONTEXT_GENERATE_QR_CODE
}

/// 사본 화면(동결 탭)의 오른쪽 클릭 메뉴를 크롬에서 그 페이지를 오른쪽 클릭한 메뉴처럼 고친 차례. `items`: 크롬이 만든 메뉴의 명령 번호(구분선은 `SEPARATOR`).
/// - `our_link`: 클릭한 링크가 사본의 것(`tabripple://`)이다. 이미지 복사본에서 링크가 아닌 곳은 모두 되살림 앵커(`<id>/revive`) 아래이고, HTML 복사본의 스크립트 링크
///   (`href="#"`)는 사본 주소로 풀린다. 크롬이라면 그 자리는 링크가 아니므로 링크 항목(새 탭에서 열기, 링크 주소 복사 …)을 뺀다: 사본 주소를 복사·열게 된다.
/// - `our_media`: 클릭한 그림이 사본의 자원이다. 사본은 원래 그림 주소를 남기지 않으므로(개인정보: 목록에 주소를 적지 않는다) 그림 항목을 뺀다.
///   "이미지 복사"도 뺀다: 그림과 함께 사본 주소를 담은 HTML을 클립보드에 넣고, 움직이는 그림은 투명한 자리 표시 그림이다. 되살린 뒤 복사하면 크롬과 같다.
/// - `page_menu`: 링크·그림 항목을 빼고 나면 크롬의 페이지 메뉴여야 하는 자리다(선택한 글·입력칸·진짜 링크가 없다): 맨 앞에 뒤로·앞으로·새로고침,
///   다른 이름으로 저장·인쇄를 넣고, 검사 앞에 페이지 소스 보기를 넣는다(크롬 페이지 메뉴의 차례).
/// 늘: 사본 주소로 링크를 만드는 "하이라이트 링크 복사"류는 빼고, 꺼져 있는 "다른 이름으로 저장"은 `SAVE_COMMAND`로 바꾼다.
/// 전송(Cast)도 뺀다: 크롬은 지금 탭 화면을 그대로 미러링하므로 되살리지 않은 정지 사본을 보내게 된다. 구분선은 앞뒤·겹친 것을 거둔다.
pub fn copy_menu(items: &[i32], our_link: bool, our_media: bool, page_menu: bool) -> Vec<Slot> {
    let link_to_text = [sys::IDC_CONTENT_CONTEXT_COPYLINKTOTEXT, sys::IDC_CONTENT_CONTEXT_RESHARELINKTOTEXT, sys::IDC_CONTENT_CONTEXT_REMOVELINKTOTEXT];
    let mut out: Vec<Slot> = Vec::with_capacity(items.len() + 10);
    if page_menu {
        out.extend([
            Slot::New(sys::IDC_BACK),
            Slot::New(sys::IDC_FORWARD),
            Slot::New(sys::IDC_RELOAD),
            Slot::Sep,
            Slot::New(SAVE_COMMAND),
            Slot::New(sys::IDC_PRINT),
            Slot::Sep,
        ]);
    }
    for (i, &command) in items.iter().enumerate() {
        if link_to_text.contains(&command) || command == sys::IDC_ROUTE_MEDIA || (our_link && is_link_item(command)) || (our_media && is_media_item(command)) {
            continue;
        }
        if page_menu && command == sys::IDC_CONTENT_CONTEXT_INSPECTELEMENT {
            out.extend([Slot::Sep, Slot::New(sys::IDC_VIEW_SOURCE)]);
        }
        out.push(if command == sys::IDC_SAVE_PAGE { Slot::New(SAVE_COMMAND) } else { Slot::Old(i) });
    }
    if page_menu && !items.contains(&sys::IDC_CONTENT_CONTEXT_INSPECTELEMENT) {
        out.extend([Slot::Sep, Slot::New(sys::IDC_VIEW_SOURCE)]);
    }
    // 구분선 거두기: 맨 앞·맨 뒤와 바로 앞이 구분선인 것
    let is_sep = |s: &Slot| matches!(s, Slot::Sep) || matches!(s, Slot::Old(i) if items[*i] == SEPARATOR);
    let mut tidy: Vec<Slot> = Vec::with_capacity(out.len());
    for s in out {
        if is_sep(&s) && tidy.last().is_none_or(is_sep) {
            continue;
        }
        tidy.push(s);
    }
    while tidy.last().is_some_and(is_sep) {
        tidy.pop();
    }
    tidy
}

/// 사본 화면의 오른쪽 클릭 메뉴를 고친다(`copy_menu`, UI 스레드). `page_url`이 사본이 아니면 아무것도 하지 않는다.
/// 고친 메뉴가 페이지 메뉴면(링크·그림 항목을 빼고 페이지 항목을 세웠다) true: 부른 쪽은 페이지 빈 곳의 메뉴처럼 다룬다(재우지 않기 항목).
pub fn fix_copy_menu(params: &ContextMenuParams, model: &MenuModel) -> bool {
    let page = CefString::from(&params.page_url()).to_string();
    if !tabripple_core::frozen_url::is_frozen(crate::engine::FROZEN_BASE, &page) {
        return false;
    }
    let ours = |u: &str| u.starts_with(&format!("{}:", crate::scheme_reg::SCHEME));
    let flags = sys::cef_context_menu_type_flags_t::from(params.type_flags()).0;
    let has = |f: sys::cef_context_menu_type_flags_t| flags & f.0 != 0;
    let link = has(sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_LINK);
    let media = has(sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_MEDIA);
    let our_link = link && ours(&CefString::from(&params.link_url()).to_string());
    let our_media = media && ours(&CefString::from(&params.source_url()).to_string());
    let page_menu = (our_link || our_media)
        && !(link && !our_link)
        && !(media && !our_media)
        && !has(sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_SELECTION)
        && !has(sys::cef_context_menu_type_flags_t::CM_TYPEFLAG_EDITABLE);
    let items: Vec<i32> = (0..model.count())
        .map(|i| if sys::cef_menu_item_type_t::from(model.type_at(i)) == sys::cef_menu_item_type_t::MENUITEMTYPE_SEPARATOR { SEPARATOR } else { model.command_id_at(i) })
        .collect();
    let plan = copy_menu(&items, our_link, our_media, page_menu);
    let kept: std::collections::HashSet<usize> = plan.iter().filter_map(|s| if let Slot::Old(i) = s { Some(*i) } else { None }).collect();
    for i in (0..items.len()).rev().filter(|i| !kept.contains(i)) {
        model.remove_at(i);
    }
    for (at, slot) in plan.iter().enumerate() {
        match slot {
            Slot::Old(_) => {}
            Slot::Sep => {
                model.insert_separator_at(at);
            }
            Slot::New(command) => {
                model.insert_item_at(at, *command, Some(&CefString::from(new_item_label(*command).as_str())));
            }
        }
    }
    tabripple_core::trace::log(format!("frozen menu: context menu on a copy fixed (link {our_link}, media {our_media}, page menu {page_menu})"));
    page_menu
}

/// 고친 메뉴에 넣는 항목의 이름: 크롬 페이지 메뉴와 같은 글(크로미움 번역, `menu.rs`).
fn new_item_label(command: i32) -> String {
    use crate::menu::{label, s};
    label(match command {
        c if c == sys::IDC_BACK => s::CONTEXT_BACK,
        c if c == sys::IDC_FORWARD => s::CONTEXT_FORWARD,
        c if c == sys::IDC_RELOAD => s::CONTEXT_RELOAD,
        c if c == sys::IDC_PRINT => s::CONTEXT_PRINT,
        c if c == sys::IDC_VIEW_SOURCE => s::CONTEXT_VIEW_SOURCE,
        _ => s::CONTEXT_SAVE_AS,
    })
}

/// 조각(`#`)만 다르면 같은 주소로 본다.
fn same_url_ignoring_fragment(a: &str, b: &str) -> bool {
    let strip = |s: &str| url::Url::parse(s).ok().map(|mut u| { u.set_fragment(None); u.to_string() });
    matches!((strip(a), strip(b)), (Some(x), Some(y)) if x == y)
}

wrap_task! {
    struct ReplayCommand {
        browser_id: i32,
        command: i32,
        tab: String,
        original: String,
    }

    impl Task {
        fn execute(&self) {
            let Some(browser) = Handler::instance().and_then(|h| h.lock().ok().and_then(|h| h.browser(self.browser_id))) else { return };
            let Some(host) = browser.host() else { return };
            // 그 사이 다시 동결 화면이 됐으면 하지 않는다(확대면 복사본 호스트의 배율을 바꾸게 된다)
            let url = browser.main_frame().map(|f| CefString::from(&f.url()).to_string()).unwrap_or_default();
            if tabripple_core::frozen_url::is_frozen(crate::engine::FROZEN_BASE, &url) {
                return;
            }
            // 명령을 하는 이 순간 그 탭이 창에서 고른(보이는) 탭인가: 아니면 크롬 명령은 고른 다른 탭에 걸린다(`replay_for`)
            let selected = controller().is_some_and(|c| c.list_tabs().into_iter().any(|t| t.id == self.tab && t.active));
            // 인쇄·저장·탭 복제 같은 페이지 명령은 되살린 그 원래 문서에만 한다: 그 사이 다른 곳으로 이동했으면 그 문서를 인쇄·저장·복제하게 된다
            if is_page_command(self.command) && !same_url_ignoring_fragment(&url, &self.original) {
                tabripple_core::trace::log(format!("frozen command: chrome command {} not replayed: the tab is no longer on the revived page", self.command));
                return;
            }
            match replay_for(self.command, selected) {
                Some(Replay::Zoom(zoom)) => host.zoom(zoom),
                Some(Replay::ReloadIgnoringCache) => browser.reload_ignore_cache(),
                Some(Replay::Chrome) => {
                    if let Ok(mut s) = replaying().lock() {
                        s.insert((self.browser_id, self.command));
                    }
                    host.execute_chrome_command(self.command, WindowOpenDisposition::CURRENT_TAB);
                    if let Ok(mut s) = replaying().lock() {
                        s.remove(&(self.browser_id, self.command));
                    }
                }
                None => tabripple_core::trace::log(format!("frozen command: chrome command {} not replayed: the revived tab is no longer the selected tab", self.command)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 크롬은 CEF의 C 함수 자리(`_cef_command_handler_t`)로 묻는다: 앱 메뉴(⋮) 항목, 주소창 아이콘, 툴바 단추를 숨기거나 끄지 않아야 한다.
    /// cef-rs가 덮어쓰지 않은 메서드에 0(false)을 돌려주어 ⋮ 메뉴가 "(비어있음)"만 보이던 회귀를 막는다. 실제 처리기를 만들어 C 함수 자리를 거쳐 부른다.
    #[test]
    fn the_command_handler_leaves_chrome_menus_icons_and_buttons_as_chrome_has_them() {
        let handler = FrozenCommands::new();
        for command in [sys::IDC_NEW_TAB, sys::IDC_NEW_WINDOW, sys::IDC_SHOW_HISTORY, sys::IDC_OPTIONS, sys::IDC_EXIT, sys::IDC_ZOOM_MENU, sys::IDC_BOOKMARKS_MENU, 0] {
            assert_eq!(handler.is_chrome_app_menu_item_visible(None, command), 1, "app menu item {command} must stay visible");
            assert_eq!(handler.is_chrome_app_menu_item_enabled(None, command), 1, "app menu item {command} must stay enabled");
        }
        for icon in [ChromePageActionIconType::BOOKMARK_STAR, ChromePageActionIconType::ZOOM, ChromePageActionIconType::TRANSLATE, ChromePageActionIconType::MANAGE_PASSWORDS, ChromePageActionIconType::FIND] {
            assert_eq!(handler.is_chrome_page_action_icon_visible(icon), 1);
        }
        for button in [ChromeToolbarButtonType::MEDIA, ChromeToolbarButtonType::BATTERY_SAVER, ChromeToolbarButtonType::AVATAR] {
            assert_eq!(handler.is_chrome_toolbar_button_visible(button), 1);
        }
        // 명령 자체는 가로채지 않는다(브라우저가 없으면 크롬이 그대로 한다)
        assert_eq!(handler.on_chrome_command(None, sys::IDC_NEW_TAB, WindowOpenDisposition::CURRENT_TAB), 0);
    }

    /// 찾기 명령(찾기 창 열기·다음·이전)은 되살리는 중인 위치 맞추기를 그만두게 하는 신호이고, 다른 명령은 아니다. 명령은 가로채지 않고(크롬이 찾기 창을 연다),
    /// 브라우저가 없으면 신호를 보내지 않고 지나간다.
    #[test]
    fn find_commands_cancel_the_pending_scroll_restore_but_are_not_intercepted() {
        for command in [sys::IDC_FIND, sys::IDC_FIND_NEXT, sys::IDC_FIND_PREVIOUS] {
            assert!(is_find(command), "{command} is a find command");
            assert_eq!(FrozenCommands::new().on_chrome_command(None, command, WindowOpenDisposition::CURRENT_TAB), 0);
        }
        for command in [sys::IDC_RELOAD, sys::IDC_ZOOM_PLUS, sys::IDC_BOOKMARK_THIS_TAB, sys::IDC_NEW_TAB, sys::IDC_FIND_MENU, 0] {
            assert!(!is_find(command), "{command} is not a find command");
        }
        // 브라우저 없이 부른 찾기 결과는 아무 일도 하지 않는다
        FindResults::new().on_find_result(None, 1, 3, None, 1, 1);
    }

    /// 캐시를 건너뛰거나 비우는 새로고침은 되살린 뒤 다시 실행하고(그렇지 않으면 되살리는 불러오기가 캐시를 그대로 써서 일반 새로고침이 된다),
    /// 일반 새로고침은 되살리는 것으로 끝나며, 북마크는 되살린 뒤에 다시 한다. 다른 명령은 가로채지 않는다.
    #[test]
    fn cache_bypassing_reloads_and_bookmarks_are_replayed_after_the_revive() {
        assert!(replays_after_revive(sys::IDC_RELOAD_BYPASSING_CACHE));
        assert!(replays_after_revive(sys::IDC_RELOAD_CLEARING_CACHE));
        assert!(replays_after_revive(sys::IDC_BOOKMARK_THIS_TAB));
        assert!(!replays_after_revive(sys::IDC_RELOAD), "a plain reload is the revive itself");
        assert!(!replays_after_revive(sys::IDC_BACK));
        // 확대·축소·실제 크기는 되살린 사이트에 한다(복사본 호스트의 배율을 바꾸지 않는다)
        for zoom in [sys::IDC_ZOOM_PLUS, sys::IDC_ZOOM_MINUS, sys::IDC_ZOOM_NORMAL] {
            assert!(is_zoom(zoom) && replays_after_revive(zoom));
        }
        assert!(!is_zoom(sys::IDC_RELOAD) && !is_zoom(sys::IDC_BOOKMARK_THIS_TAB));
    }

    /// 페이지 자체에 하는 명령(인쇄, 저장, 소스 보기, 탭 복제 …)은 동결 탭이면 되살린 진짜 페이지에 다시 한다(복사본의 정지 화면과 내부 주소를 쓰지 않는다).
    /// 링크 이메일로 보내기는 되살리지 않고 원래 주소로 크롬과 같은 메일 주소를 만든다.
    #[test]
    fn page_commands_run_on_the_revived_page_and_email_link_uses_the_original_address() {
        for command in [sys::IDC_PRINT, sys::IDC_BASIC_PRINT, sys::IDC_SAVE_PAGE, sys::IDC_VIEW_SOURCE, sys::IDC_DUPLICATE_TAB, sys::IDC_QRCODE_GENERATOR] {
            assert!(is_page_command(command) && revives_first(command) && replays_after_revive(command), "{command}");
            assert_eq!(replay_for(command, true), Some(Replay::Chrome), "{command}");
            assert_eq!(replay_for(command, false), None, "{command} must not hit another tab");
        }
        for command in [sys::IDC_EMAIL_PAGE_LOCATION, sys::IDC_COPY_URL, sys::IDC_NEW_TAB, sys::IDC_BACK] {
            assert!(!revives_first(command), "{command}");
        }
        assert_eq!(
            email_link("https://a.test/p?q=1&r=a b", "뉴스 & 날씨"),
            "mailto:?subject=Fwd:%20%EB%89%B4%EC%8A%A4%20%26%20%EB%82%A0%EC%94%A8&body=%0A%0Ahttps%3A%2F%2Fa.test%2Fp%3Fq%3D1%26r%3Da%20b"
        );
        assert!(is_reload(sys::IDC_RELOAD_BYPASSING_CACHE) && is_reload(sys::IDC_RELOAD_CLEARING_CACHE) && is_reload(sys::IDC_RELOAD));
    }

    /// 메뉴 막대의 페이지 저장(⌘S)은 동결 탭에서 늘 켜져 되살려 저장하고(크롬은 사본 주소라 꺼 둔다), 살아 있는 탭에서는 크롬이 켜 둔 때만 크롬 명령으로 한다.
    #[test]
    fn save_page_from_the_menu_bar_revives_a_frozen_tab_even_though_chrome_disables_it() {
        assert_eq!(save_route(true, false), Some(SaveRoute::Revive));
        assert_eq!(save_route(true, true), Some(SaveRoute::Revive));
        assert_eq!(save_route(false, true), Some(SaveRoute::Chrome));
        assert_eq!(save_route(false, false), None, "a page Chrome cannot save stays disabled");
        assert!(is_page_command(sys::IDC_SAVE_PAGE) && replays_after_revive(sys::IDC_SAVE_PAGE));
    }

    /// 사본의 오른쪽 클릭 메뉴: 되살림 앵커(사본 주소의 링크) 위의 링크 메뉴는 크롬의 페이지 메뉴가 되고(링크 항목을 빼고 페이지 항목을 세운다),
    /// 진짜 링크의 메뉴는 그대로이며, 사본 자원인 그림의 항목은 빠지고, 꺼진 "다른 이름으로 저장"은 앱 항목으로 바뀐다.
    #[test]
    fn copy_context_menus_become_the_page_menu_chrome_shows_for_that_spot() {
        use sys::*;
        let link_menu = [
            IDC_CONTENT_CONTEXT_OPENLINKNEWTAB,
            IDC_CONTENT_CONTEXT_OPENLINKNEWWINDOW,
            IDC_CONTENT_CONTEXT_OPENLINKOFFTHERECORD,
            IDC_CONTENT_CONTEXT_OPENLINKINPROFILE,
            SEPARATOR,
            IDC_CONTENT_CONTEXT_SAVELINKAS,
            IDC_CONTENT_CONTEXT_COPYLINKLOCATION,
            SEPARATOR,
            IDC_CONTENT_CONTEXT_INSPECTELEMENT,
        ];
        let shown = |plan: &[Slot], items: &[i32]| -> Vec<i32> {
            plan.iter().map(|s| match s { Slot::Old(i) => items[*i], Slot::Sep => SEPARATOR, Slot::New(c) => *c }).collect()
        };
        // 이미지 복사본의 빈 곳(되살림 앵커): 크롬의 페이지 메뉴
        assert_eq!(
            shown(&copy_menu(&link_menu, true, false, true), &link_menu),
            [IDC_BACK, IDC_FORWARD, IDC_RELOAD, SEPARATOR, SAVE_COMMAND, IDC_PRINT, SEPARATOR, IDC_VIEW_SOURCE, IDC_CONTENT_CONTEXT_INSPECTELEMENT]
        );
        // 사본 주소 링크 위에서 글을 골랐다: 링크 항목만 빠지고 고른 글의 항목이 남는다
        let with_selection = [IDC_CONTENT_CONTEXT_OPENLINKNEWTAB, IDC_CONTENT_CONTEXT_COPYLINKLOCATION, SEPARATOR, IDC_CONTENT_CONTEXT_COPY, IDC_CONTENT_CONTEXT_COPYLINKTOTEXT, SEPARATOR, IDC_CONTENT_CONTEXT_SEARCHWEBFOR, IDC_PRINT, SEPARATOR, IDC_CONTENT_CONTEXT_INSPECTELEMENT];
        assert_eq!(
            shown(&copy_menu(&with_selection, true, false, false), &with_selection),
            [IDC_CONTENT_CONTEXT_COPY, SEPARATOR, IDC_CONTENT_CONTEXT_SEARCHWEBFOR, IDC_PRINT, SEPARATOR, IDC_CONTENT_CONTEXT_INSPECTELEMENT]
        );
        // 진짜 링크(원래 주소): 링크 메뉴 그대로
        assert_eq!(shown(&copy_menu(&link_menu, false, false, false), &link_menu), link_menu);
        // 진짜 링크 안의 사본 그림: 링크 항목은 남고 그림 항목만 빠진다
        let image_in_link = [IDC_CONTENT_CONTEXT_OPENLINKNEWTAB, IDC_CONTENT_CONTEXT_COPYLINKLOCATION, SEPARATOR, IDC_CONTENT_CONTEXT_OPENIMAGENEWTAB, IDC_CONTENT_CONTEXT_SAVEIMAGEAS, IDC_CONTENT_CONTEXT_COPYIMAGE, IDC_CONTENT_CONTEXT_COPYIMAGELOCATION, IDC_CONTENT_CONTEXT_SEARCHLENSFORIMAGE, SEPARATOR, IDC_CONTENT_CONTEXT_INSPECTELEMENT];
        assert_eq!(
            shown(&copy_menu(&image_in_link, false, true, false), &image_in_link),
            [IDC_CONTENT_CONTEXT_OPENLINKNEWTAB, IDC_CONTENT_CONTEXT_COPYLINKLOCATION, SEPARATOR, IDC_CONTENT_CONTEXT_INSPECTELEMENT]
        );
        // HTML 복사본의 빈 곳: 크롬의 페이지 메뉴 그대로이되 꺼진 저장만 앱 항목으로 같은 자리에
        // 크롬이 페이지 메뉴에 넣은 전송(Cast)은 빠진다: 정지 사본을 미러링하게 된다
        let page = [IDC_BACK, IDC_FORWARD, IDC_RELOAD, SEPARATOR, IDC_SAVE_PAGE, IDC_PRINT, IDC_ROUTE_MEDIA, SEPARATOR, IDC_VIEW_SOURCE, IDC_CONTENT_CONTEXT_INSPECTELEMENT];
        assert_eq!(
            shown(&copy_menu(&page, false, false, false), &page),
            [IDC_BACK, IDC_FORWARD, IDC_RELOAD, SEPARATOR, SAVE_COMMAND, IDC_PRINT, SEPARATOR, IDC_VIEW_SOURCE, IDC_CONTENT_CONTEXT_INSPECTELEMENT]
        );
        let (first, last) = (cef_menu_id_t::MENU_ID_USER_FIRST as i32, cef_menu_id_t::MENU_ID_USER_LAST as i32);
        assert!((first..=last).contains(&SAVE_COMMAND) && SAVE_COMMAND != crate::keepmenu::TAB_COMMAND && SAVE_COMMAND != crate::keepmenu::SITE_COMMAND);
    }

    /// 되살린 탭에 다시 하는 명령은 그 탭에만 걸린다: 확대와 캐시를 건너뛰는 새로고침은 고른 탭인지와 상관없이 그 탭의 브라우저에 직접 하고,
    /// 창에 내리는 크롬 명령(북마크, 캐시 비우기)은 그 탭이 창에서 고른 탭일 때만 한다. 되살리는 사이 다른 탭을 골랐으면 그 다른 탭을 건드리지 않는다.
    #[test]
    fn a_replayed_command_only_ever_reaches_the_revived_tab() {
        for selected in [true, false] {
            assert_eq!(replay_for(sys::IDC_ZOOM_PLUS, selected), Some(Replay::Zoom(ZoomCommand::IN)));
            assert_eq!(replay_for(sys::IDC_ZOOM_MINUS, selected), Some(Replay::Zoom(ZoomCommand::OUT)));
            assert_eq!(replay_for(sys::IDC_ZOOM_NORMAL, selected), Some(Replay::Zoom(ZoomCommand::RESET)));
            assert_eq!(replay_for(sys::IDC_RELOAD_BYPASSING_CACHE, selected), Some(Replay::ReloadIgnoringCache));
        }
        assert_eq!(replay_for(sys::IDC_BOOKMARK_THIS_TAB, true), Some(Replay::Chrome));
        assert_eq!(replay_for(sys::IDC_BOOKMARK_THIS_TAB, false), None, "never bookmark the other tab");
        assert_eq!(replay_for(sys::IDC_RELOAD_CLEARING_CACHE, true), Some(Replay::Chrome));
        assert_eq!(replay_for(sys::IDC_RELOAD_CLEARING_CACHE, false), Some(Replay::ReloadIgnoringCache));
    }
}
