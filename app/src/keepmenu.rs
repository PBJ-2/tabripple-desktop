//! 재우지 않기의 앱 쪽 들머리: 탭을 사본으로 바꾸지 않도록 정하는 일을 설정 화면까지 가지 않고 바로 하게 한다.
//!
//! - **메뉴 막대의 "탭" 메뉴** (`menu.rs`): "이 탭 재우지 않기"(⌥⌘Z), "이 사이트 재우지 않기"(⇧⌥⌘Z). 지금 보는 창의 활성 탭에 적용되고, 켜져 있으면 체크 표시가 붙는다.
//!   메뉴를 열 때마다 `validateUserInterfaceItem:`(`mac.rs`)이 지금 상태로 체크 표시와 켜짐·꺼짐을 맞춘다.
//! - **페이지를 오른쪽 클릭한 메뉴** (이 파일의 `KeepContextMenu`): 같은 두 항목이 끝에 붙는다. 링크·이미지·선택한 글·입력칸을 클릭한 메뉴에는 붙이지 않는다(그 메뉴는 그 대상의 일을 하는 메뉴다).
//!   사본 화면에서 클릭해도 같다: 누르면 그 탭을 되살리고 앞으로 얼리지 않는다. 사본의 메뉴는 먼저 크롬의 그 자리 메뉴처럼 고친다(`frozen_cmd::fix_copy_menu`):
//!   이미지 복사본의 빈 곳은 되살림 앵커(링크) 아래라 크롬이 링크 메뉴를 만들지만, 고치면 페이지 메뉴가 되어 이 항목도 붙는다.
//! - **사본 화면의 단추** (`tabripple_core::frozen_page`): 마우스를 올리면 나타나는 "이 탭 재우지 않기".
//!
//! 크롬의 탭 줄 오른쪽 클릭 메뉴(`TabMenuModel`)는 CEF가 항목을 더하게 열어 주지 않는다: `CefContextMenuHandler`는 웹 페이지 메뉴만 받고,
//! `CefCommandHandler`는 크롬이 가진 명령을 가로채거나 앱 메뉴 항목을 숨길 수만 있다(새 항목은 없다). 그래서 위 둘을 쓴다.

use crate::engine::{controller, spawn};
use crate::handler::Handler;
use cef::*;
use tabripple_agent::settings_strings as text;
use tabripple_core::keep::KeepView;

/// 오른쪽 클릭 메뉴 항목의 명령 번호(`MENU_ID_USER_FIRST`부터 `MENU_ID_USER_LAST` 사이가 앱 몫이다).
pub const TAB_COMMAND: i32 = sys::cef_menu_id_t::MENU_ID_USER_FIRST as i32;
pub const SITE_COMMAND: i32 = TAB_COMMAND + 1;

// CefContextMenuParams::GetTypeFlags 비트(cef_context_menu_type_flags_t)
const CM_LINK: u32 = 4;
const CM_MEDIA: u32 = 8;
const CM_SELECTION: u32 = 16;
const CM_EDITABLE: u32 = 32;

/// 이 메뉴 종류에 항목을 붙이는가: 페이지나 프레임의 빈 곳을 클릭한 메뉴만.
pub fn shows_on(type_flags: u32) -> bool {
    type_flags & (CM_LINK | CM_MEDIA | CM_SELECTION | CM_EDITABLE) == 0
}

/// 항목이 눌릴 수 있는가: "이 사이트"는 이미 목록에 있으면(끌 수 있다) 늘 되고, 아니면 더할 수 있을 때만 된다.
pub fn enabled(view: &KeepView, site: bool) -> bool {
    !site || view.site || view.site_addable
}

/// 이 항목이 켜져(체크돼) 있는가.
pub fn checked(view: &KeepView, site: bool) -> bool {
    if site { view.site } else { view.tab }
}

/// 키 창의 활성 탭과 그 재우지 않기 상태(UI 스레드). 키 창이 없거나 얼릴 수 없는 페이지(설정·크롬 화면 등)면 None: 메뉴가 꺼진다.
#[cfg(target_os = "macos")]
pub fn current() -> Option<(String, KeepView)> {
    let Some(target) = crate::devtools::key_window_tab_now() else {
        tabripple_core::trace::log("keep: menu: no active tab found in the key or main window");
        return None;
    };
    let view = controller()?.keep_view(&target);
    if view.is_none() {
        tabripple_core::trace::log(format!("keep: menu: tab {target} cannot be kept awake (not a web page)"));
    }
    Some((target, view?))
}

/// 메뉴 막대 항목을 눌렀다(UI 스레드): 지금 키 창의 활성 탭에 적용한다.
#[cfg(target_os = "macos")]
pub fn toggle_from_menu(site: bool) {
    if let Some((target, _)) = current() {
        toggle(target, site);
    }
}

/// 이 탭에 대해 "이 탭"(`site == false`)이나 "이 사이트"의 켜짐을 뒤집는다. 켜면 동결 화면인 탭은 곧바로 되살아난다.
pub fn toggle(target: String, site: bool) {
    let Some(controller) = controller().cloned() else { return };
    spawn(async move {
        let Some(view) = controller.keep_view(&target) else { return };
        let on = !checked(&view, site);
        let done = if site { controller.set_site_keep(&target, on).await.map(|_| ()) } else { controller.set_tab_keep(&target, on).await };
        let what = if site { "site" } else { "tab" };
        match done {
            Ok(()) => tabripple_core::trace::log(format!("keep: {what} of {target} is now {}", if on { "kept awake" } else { "back to normal" })),
            // 설정 파일에 쓰지 못했다면 컨트롤러가 변경을 되돌렸다: 아래에서 항목을 지금 상태로 다시 맞추므로 체크 표시는 켜지지 않은 채로 남는다
            Err(tabripple_core::keep::KeepError::SaveFailed) => {
                tabripple_core::trace::log(format!("keep: the {what} of {target} was NOT changed: the settings file could not be saved (the menu check mark stays as it was)"))
            }
            Err(e) => tabripple_core::trace::log(format!("keep: could not change the {what} of {target}: {e:?}")),
        }
        // 메뉴 막대 항목의 체크 표시를 바로 맞춘다(메뉴를 열 때의 확인을 기다리지 않는다: 손쉬운 사용 도구와 단축키로 누른 뒤에도 항목이 지금 상태를 가리킨다)
        post_task(ThreadId::UI, Some(&mut RefreshItems::new()));
    });
}

wrap_task! {
    struct RefreshItems;

    impl Task {
        fn execute(&self) {
            #[cfg(target_os = "macos")]
            refresh_items();
        }
    }
}

/// 메뉴 막대의 두 항목에 지금 키 창의 활성 탭 상태를 적는다(UI 스레드): 체크 표시와 켜짐·꺼짐.
#[cfg(target_os = "macos")]
pub fn refresh_items() {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    let view = current().map(|(_, v)| v);
    // SAFETY: AppKit의 표준 조회 메시지만 쓰고, UI 스레드에서 부른다. 모든 포인터는 AppKit이 준 살아 있는 메뉴·항목이다.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let main: *mut AnyObject = msg_send![app, mainMenu];
        if main.is_null() {
            return;
        }
        let count: isize = msg_send![main, numberOfItems];
        for i in 0..count {
            let top: *mut AnyObject = msg_send![main, itemAtIndex: i];
            let sub: *mut AnyObject = if top.is_null() { std::ptr::null_mut() } else { msg_send![top, submenu] };
            if sub.is_null() {
                continue;
            }
            for (tag, site) in [(crate::menu::KEEP_TAB_TAG, false), (crate::menu::KEEP_SITE_TAG, true)] {
                let item: *mut AnyObject = msg_send![sub, itemWithTag: tag];
                if item.is_null() {
                    continue;
                }
                let state: isize = view.as_ref().is_some_and(|v| checked(v, site)).into();
                let _: () = msg_send![item, setState: state];
                let _: () = msg_send![item, setEnabled: Bool::new(view.as_ref().is_some_and(|v| enabled(v, site)))];
            }
        }
    }
}

/// 이 브라우저(탭)의 대상 id.
fn target_of(browser: &Browser) -> Option<String> {
    Handler::instance()?.lock().ok()?.target_of(browser.identifier())
}

wrap_context_menu_handler! {
    pub struct KeepContextMenu;

    impl ContextMenuHandler {
        /// 페이지 빈 곳의 오른쪽 클릭 메뉴 끝에 "이 탭 재우지 않기"·"이 사이트 재우지 않기"를 붙인다(켜져 있으면 체크 표시).
        fn on_before_context_menu(&self, browser: Option<&mut Browser>, _frame: Option<&mut Frame>, params: Option<&mut ContextMenuParams>, model: Option<&mut MenuModel>) {
            let (Some(browser), Some(params), Some(model)) = (browser, params, model) else { return };
            // 사본 화면: 크롬에서 그 자리를 오른쪽 클릭한 메뉴처럼 고친다(되살림 앵커의 링크 메뉴는 페이지 메뉴로, `frozen_cmd::fix_copy_menu`)
            let page_menu = crate::frozen_cmd::fix_copy_menu(params, model);
            if !page_menu && !shows_on(sys::cef_context_menu_type_flags_t::from(params.type_flags()).0) {
                return;
            }
            let Some(view) = target_of(browser).and_then(|t| controller().and_then(|c| c.keep_view(&t))) else { return };
            tabripple_core::trace::log(format!("keep: context menu items added (tab {}, site {})", view.tab, view.site));
            model.add_separator();
            for (command, site, label) in [(TAB_COMMAND, false, text::KEEP_TAB), (SITE_COMMAND, true, text::KEEP_SITE)] {
                model.add_check_item(command, Some(&CefString::from(label)));
                model.set_checked(command, i32::from(checked(&view, site)));
                model.set_enabled(command, i32::from(enabled(&view, site)));
            }
        }

        fn on_context_menu_command(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            command_id: ::std::os::raw::c_int,
            _event_flags: EventFlags,
        ) -> ::std::os::raw::c_int {
            // 사본 메뉴의 "다른 이름으로 저장"(`frozen_cmd::SAVE_COMMAND`): 되살린 진짜 페이지를 저장한다. 그 사이 이미 되살아났으면 크롬 명령 그대로
            if command_id == crate::frozen_cmd::SAVE_COMMAND {
                if let Some(b) = browser.filter(|b| !crate::frozen_cmd::intercept(b, sys::IDC_SAVE_PAGE)).and_then(|b| b.host()) {
                    b.execute_chrome_command(sys::IDC_SAVE_PAGE, WindowOpenDisposition::CURRENT_TAB);
                }
                return 1;
            }
            if command_id != TAB_COMMAND && command_id != SITE_COMMAND {
                // 동결 탭의 새로고침·다른 이름으로 저장·인쇄·소스 보기: 복사본이 아니라 되살린 진짜 페이지에 한다(`frozen_cmd::intercept`)
                return browser.is_some_and(|b| crate::frozen_cmd::intercept(b, command_id)).into();
            }
            if let Some(target) = browser.and_then(|b| target_of(b)) {
                toggle(target, command_id == SITE_COMMAND);
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(tab: bool, site: bool, addable: bool) -> KeepView {
        KeepView { tab, site, entry: "a.test".into(), site_addable: addable }
    }

    /// 항목은 페이지·프레임의 빈 곳(링크·미디어·선택·입력칸이 아닌 곳)을 클릭한 메뉴에만 붙는다.
    #[test]
    fn the_items_are_only_added_to_the_menu_of_the_bare_page() {
        assert!(shows_on(0) && shows_on(1) && shows_on(2) && shows_on(1 | 2));
        for flag in [CM_LINK, CM_MEDIA, CM_SELECTION, CM_EDITABLE] {
            assert!(!shows_on(1 | flag), "{flag}");
        }
        assert_eq!((CM_LINK, CM_MEDIA, CM_SELECTION, CM_EDITABLE), (4, 8, 16, 32));
    }

    #[test]
    fn the_check_marks_follow_the_state_and_a_full_list_greys_out_only_adding() {
        let v = view(true, false, true);
        assert!(checked(&v, false) && !checked(&v, true));
        assert!(enabled(&v, false) && enabled(&v, true));
        // 목록이 가득 차 더할 수 없는 사이트: 켤 수 없다. 이미 들어 있는 사이트는 가득 차 있어도 끌 수 있다
        assert!(!enabled(&view(false, false, false), true));
        assert!(enabled(&view(false, true, false), true));
        assert!(enabled(&view(false, false, false), false), "the tab switch never depends on the list");
    }

    #[test]
    fn the_commands_are_inside_the_range_cef_leaves_to_the_app() {
        let (first, last) = (sys::cef_menu_id_t::MENU_ID_USER_FIRST as i32, sys::cef_menu_id_t::MENU_ID_USER_LAST as i32);
        assert!(TAB_COMMAND >= first && SITE_COMMAND <= last && TAB_COMMAND != SITE_COMMAND);
    }
}
