//! macOS 앱 껍데기: CEF가 요구하는 NSApplication 서브클래스와, 메뉴·종료를 맡는 앱 델리게이트.
//! CEF 공식 cefsimple 예제(tauri-apps/cef-rs examples/cefsimple)를 바탕으로 했다.

use crate::handler::Handler;
use crate::{engine, menu, windows};
use cef::application_mac::{CefAppProtocol, CrAppControlProtocol, CrAppProtocol};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, extern_methods, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSApp, NSApplication, NSApplicationDelegate, NSApplicationTerminateReply, NSEvent, NSMenu, NSUserInterfaceValidations,
    NSValidatedUserInterfaceItem,
};
use objc2_foundation::{NSArray, NSBundle, NSObjectNSThreadPerformAdditions, NSURL};
use std::cell::Cell;

/// 크로미움 UI 언어(`CefSettings.locale`): macOS 언어 설정에서 번들이 고른 현지화 이름(예: "ko", "pt-BR").
/// 번들에 `<언어>.lproj`를 둔 것(build.sh)이 매칭 대상이라 macOS가 언어 우선순위·지역 규칙에 따라 골라 준다.
/// 영어나 못 고른 경우는 빈 문자열로 두어 CEF 기본(en-US)을 쓴다.
pub fn ui_locale() -> String {
    let localizations = NSBundle::mainBundle().preferredLocalizations();
    let Some(first) = localizations.firstObject() else { return String::new() };
    let name = first.to_string();
    if name.eq_ignore_ascii_case("english") || name.eq_ignore_ascii_case("en") { String::new() } else { name }
}

/// 앱 델리게이트가 직접 받는 항목(키 창이 없을 때 포함)이 켜져 있는가: TabRipple 메뉴 항목, 독 메뉴 항목, 창 없이도 열 수 있는 크롬 명령.
fn menu_item_enabled(tag: isize) -> bool {
    // "이전 세션 복원"은 남겨 둔 지난 세션이 있을 때만 켜진다
    if tag == menu::RESTORE_PREVIOUS_TAG {
        return engine::has_previous_session();
    }
    // "닫은 탭 다시 열기"는 열 것(지난 세션이나 크롬의 닫은 항목)이 있을 때만 켜진다
    if tag == menu::REOPEN_TAG {
        return crate::reopen::enabled();
    }
    windows::can_run(tag)
        || [menu::ARCHIVE_TAG, menu::DEVICES_TAG, menu::PREVIOUS_TAB_TAG, menu::ABOUT_TAG, menu::SETTINGS_TAG, menu::WIPE_TAG, menu::DOCK_NEW_WINDOW_TAG, menu::DOCK_NEW_INCOGNITO_TAG].contains(&tag)
}

/// 종료 Apple 이벤트에 앞서 AppKit이 묻는 `applicationShouldTerminate:`의 답. 늘 "지금 끝내도 된다"이고, 실제 끝내기는 이어서 오는 `terminate:`가 한다.
///
/// 왜 이 답인가(macOS AppKit 종료 경로 동작 확인): 종료 Apple 이벤트 처리기(`-[NSApplication _handleAEQuit]`)는 `_shouldTerminate`로 이 델리게이트 메서드를 부르고,
/// "끝내도 된다"면 다음 런 루프 차례에 `_terminateFromSender:askIfShouldTerminate:NO saveWindows:`를 거쳐 `[NSApp terminate:]`를 보낸다(우리가 덮어쓴 `terminate:`).
/// "나중에"(`TerminateLater`)는 `replyToApplicationShouldTerminate:`가 올 때까지 이벤트 처리기 안에서 모달 런 루프를 돌리므로 끝내기 전체(이탈 확인 창, 다운로드·키체인 질문,
/// 메시지 루프 끝내기)가 그 안에 갇힌다. "취소"는 로그아웃·재시동을 곧바로 되돌린다(사용자는 묻는 창을 보기도 전에 "TabRipple이 로그아웃을 취소했다"를 본다).
/// 크롬도 같다: 크롬의 `AppController`는 이 메서드를 구현하지 않아(AppKit 기본값 "끝내도 된다") 모든 종료가 `-[BrowserCrApplication terminate:]`로 간다
/// (`chrome_browser_application_mac.mm`: "The standard -applicationShouldTerminate: is not supported"). 로그아웃 중 사용자가 "머물기"를 고르면 앱이 끝나지 않으므로
/// 로그아웃은 macOS(loginwindow)가 이 앱이 끝나지 않았다고 알리며 멈춘다. 크롬과 같다.
const SYSTEM_QUIT_REPLY: NSApplicationTerminateReply = NSApplicationTerminateReply::TerminateNow;

define_class! {
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct AppDelegate;

    impl AppDelegate {
        /// 메인 스레드에서 메인 메뉴를 만든다(크롬의 메뉴 구성과 단축키, TabRipple 메뉴. `menu.rs`).
        #[unsafe(method(createApplication:))]
        unsafe fn create_application(&self, _object: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().expect("Not running on the main thread");
            let app = NSApp(mtm);
            assert!(app.isKindOfClass(SimpleApplication::class()));
            assert!(app.delegate().unwrap().isKindOfClass(AppDelegate::class()));

            menu::install(mtm, self);
            menu::install_tab_key_fallback(mtm);
            // 처음 상태(이후 바뀌면 아래 알림이 온다). 가상 포커스 시험(`focus_sim.rs`)은 앱이 활성이 되지 못하므로 "맨 앞"에서 시작한다.
            engine::app_active(app.isActive() || crate::testenv::virtual_focus());
        }

        #[unsafe(method(openArchive:))]
        unsafe fn open_archive(&self, _sender: Option<&AnyObject>) {
            engine::open_archive();
        }

        #[unsafe(method(openDevices:))]
        unsafe fn open_devices(&self, _sender: Option<&AnyObject>) {
            engine::open_devices();
        }

        #[unsafe(method(togglePrevious:))]
        unsafe fn toggle_previous(&self, _sender: Option<&AnyObject>) {
            engine::toggle_previous();
        }

        /// History 메뉴의 "이전 세션 복원": 되살리지 않고 남겨 둔 지난 세션을 연다.
        #[unsafe(method(restorePreviousSession:))]
        unsafe fn restore_previous_session(&self, _sender: Option<&AnyObject>) {
            engine::restore_previous_session();
        }

        /// File 메뉴의 "닫은 탭 다시 열기"(⌘⇧T): 다시 켠 직후에는 지난 세션의 모든 창을, 아니면 크롬의 닫은 탭·창을 연다(`reopen.rs`).
        #[unsafe(method(reopenClosedTab:))]
        unsafe fn reopen_closed_tab(&self, _sender: Option<&AnyObject>) {
            crate::reopen::run();
        }

        /// File 메뉴의 "페이지를 다른 이름으로 저장…"(⌘S): 키 창의 고른 탭을 저장한다. 동결 탭이면 되살린 진짜 페이지를 저장한다(`frozen_cmd.rs`).
        #[unsafe(method(savePage:))]
        unsafe fn save_page(&self, _sender: Option<&AnyObject>) {
            crate::frozen_cmd::save_page_from_menu();
        }

        /// Tab 메뉴의 "이 탭 재우지 않기": 지금 보는 창의 활성 탭을 켜거나 끈다(`keepmenu.rs`).
        #[unsafe(method(toggleKeepTab:))]
        unsafe fn toggle_keep_tab(&self, _sender: Option<&AnyObject>) {
            crate::keepmenu::toggle_from_menu(false);
        }

        /// Tab 메뉴의 "이 사이트 재우지 않기": 지금 보는 사이트를 "재우지 않을 사이트"에 더하거나 뺀다.
        #[unsafe(method(toggleKeepSite:))]
        unsafe fn toggle_keep_site(&self, _sender: Option<&AnyObject>) {
            crate::keepmenu::toggle_from_menu(true);
        }

        /// 앱 메뉴의 "TabRipple Desktop 정보": 설정 화면의 보안 및 프라이버시 칸(버전)을 연다(`engine::open_about`).
        #[unsafe(method(openAbout:))]
        unsafe fn open_about(&self, _sender: Option<&AnyObject>) {
            engine::open_about();
        }

        #[unsafe(method(openSettings:))]
        unsafe fn open_settings(&self, _sender: Option<&AnyObject>) {
            engine::open_settings();
        }

        /// 지우기 확인 화면만 연다(지우는 일은 그 화면의 단추가 한다).
        #[unsafe(method(openWipeConfirm:))]
        unsafe fn open_wipe_confirm(&self, _sender: Option<&AnyObject>) {
            engine::open_wipe_confirm();
        }

        /// 크롬 명령 메뉴 항목을 받아 줄 키 창이 없다(창이 하나도 없다). 창 없이 열 수 있는 것만 새 창을 열어 처리한다(`windows.rs`).
        #[unsafe(method(commandDispatch:))]
        unsafe fn command_dispatch(&self, sender: Option<&AnyObject>) {
            let tag: isize = match sender {
                Some(s) => msg_send![s, tag],
                None => return,
            };
            windows::dispatch(tag);
        }

        /// 독 메뉴의 "새 창".
        #[unsafe(method(dockNewWindow:))]
        unsafe fn dock_new_window(&self, _sender: Option<&AnyObject>) {
            windows::run_command(menu::idc::NEW_WINDOW as i32);
        }

        /// 독 메뉴의 "새 시크릿 창".
        #[unsafe(method(dockNewIncognitoWindow:))]
        unsafe fn dock_new_incognito_window(&self, _sender: Option<&AnyObject>) {
            windows::run_command(menu::idc::NEW_INCOGNITO_WINDOW as i32);
        }

        /// Handoff: 다른 기기(아이폰 사파리 등)에서 보던 웹 페이지를 이어 보겠냐고 macOS가 묻는다. 웹 페이지면 받는다(`NSUserActivityTypes`, build.sh).
        #[unsafe(method(application:willContinueUserActivityWithType:))]
        unsafe fn application_will_continue_user_activity(&self, _app: Option<&AnyObject>, activity_type: Option<&objc2_foundation::NSString>) -> Bool {
            Bool::new(activity_type.is_some_and(|t| crate::openurl::handoff_accepts(&t.to_string())))
        }

        /// Handoff로 온 웹 페이지를 다른 앱이 보낸 주소처럼 탭으로 연다(`openurl.rs`, 거르기도 같다). 다른 종류의 활동은 받지 않는다(NO).
        /// `restorationHandler`는 부르지 않는다(되살릴 창 객체를 주지 않는다).
        #[unsafe(method(application:continueUserActivity:restorationHandler:))]
        unsafe fn application_continue_user_activity(&self, _app: Option<&AnyObject>, activity: Option<&AnyObject>, _restoration_handler: Option<&AnyObject>) -> Bool {
            let Some(activity) = activity else { return Bool::NO };
            let kind: Option<Retained<objc2_foundation::NSString>> = msg_send![activity, activityType];
            let page: Option<Retained<NSURL>> = msg_send![activity, webpageURL];
            let url = page.and_then(|u| u.absoluteString()).map(|s| s.to_string());
            let Some(url) = crate::openurl::handoff_url(&kind.map(|k| k.to_string()).unwrap_or_default(), url.as_deref()) else {
                return Bool::NO;
            };
            tabripple_core::trace::log("open url: a web page handed off from another device");
            // 다른 앱이 주소를 보냈을 때와 같다: 그 탭이 앞으로 나오는 활성화를 숨은 작업공간 창 때문에 막지 않는다
            crate::hidden_ws::user_command();
            crate::openurl::on_open(vec![url]);
            Bool::YES
        }
    }

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        /// macOS가 끝내도 되냐고 묻는다: 종료 Apple 이벤트(독 메뉴의 "종료", 로그아웃·재시동·시스템 종료, 활성 상태 보기의 "종료")가 여기로 온다.
        /// 여기서는 아무것도 시작하지 않고 "지금 끝내도 된다"로만 답한다(`SYSTEM_QUIT_REPLY`). 그러면 AppKit이 곧바로 우리 `terminate:`를 불러
        /// Cmd+Q와 같은 끝내기(`quit.rs`)가 돈다: 이탈 확인 창을 먼저 받고, 에이전트 탭은 확인을 모두 받은 뒤에 닫고, "머물기"면 아무것도 닫지 않는다.
        /// 예전에는 여기서 끝내는 중 표시와 `engine::begin_shutdown`(세션 마감, 에이전트 탭 닫기)을 먼저 해서, 사용자가 "머물기"를 골라도 에이전트 탭이 이미 닫혔다.
        #[unsafe(method(applicationShouldTerminate:))]
        unsafe fn application_should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
            tabripple_core::trace::log("quit: macOS asked whether to quit (Dock Quit, logout, restart or shutdown); the quit runs in terminate:");
            SYSTEM_QUIT_REPLY
        }

        /// 앱이 맨 앞에 왔다: 컨트롤러에 알린다. 앱을 떠난 동안 동결한 보이는 탭은 복사본이 그대로 보이고, 보기만 해서는 되살리지 않는다(누르면 되살린다).
        #[unsafe(method(applicationDidBecomeActive:))]
        unsafe fn application_did_become_active(&self, _notification: &AnyObject) {
            engine::app_active(true);
        }

        /// 앱이 맨 앞에서 물러났다: 오래 돌아오지 않으면 보이는 탭도 동결한다(`Settings::deep_freeze_ms`).
        #[unsafe(method(applicationDidResignActive:))]
        unsafe fn application_did_resign_active(&self, _notification: &AnyObject) {
            engine::app_active(false);
        }

        /// Dock 아이콘을 눌러 이미 떠 있는 앱을 다시 열 때. 마지막 창을 닫아도 앱은 끝나지 않으므로(크롬처럼), 사용자 브라우저 창이 없으면 새 창을 연다(`windows::reopen`).
        /// 사용자 창이 화면에 있으면 평소처럼 macOS가 앱을 앞으로 가져오게 두고, 모두 최소화돼 있으면 가장 최근에 쓴 창을 편다. 끝내는 중이면 아무것도 하지 않는다.
        /// AppKit의 `hasVisibleWindows`로 정하지 않는다: 표시기 같은 보조 창과 숨은 작업공간 창도 보이는 창으로 센다(로그에만 남긴다).
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        unsafe fn application_should_handle_reopen(&self, _sender: &NSApplication, has_visible_windows: Bool) -> Bool {
            // 사용자가 독 아이콘을 눌렀다: 이어지는 앱 활성화는 숨은 작업공간 창 때문에 막지 않는다
            crate::hidden_ws::user_command();
            Bool::new(windows::reopen(has_visible_windows.as_bool()))
        }

        /// 독 아이콘 메뉴: 새 창, 새 시크릿 창(열린 창 목록은 macOS가 붙인다).
        #[unsafe(method_id(applicationDockMenu:))]
        unsafe fn application_dock_menu(&self, _sender: &NSApplication) -> Option<Retained<NSMenu>> {
            let mtm = MainThreadMarker::new().expect("Not running on the main thread");
            Some(menu::dock_menu(mtm, self))
        }

        /// 다른 앱이 이 앱으로 주소·문서를 열어 달라고 보냈다(기본 브라우저로 온 링크, Finder에서 연 HTML·PDF·이미지). 탭으로 연다(`openurl.rs`).
        /// 어떤 주소를 열지는 거기서 거른다(`tabripple://` 등은 거절).
        #[unsafe(method(application:openURLs:))]
        unsafe fn application_open_urls(&self, _sender: &NSApplication, urls: &NSArray<NSURL>) {
            let list: Vec<String> = urls.iter().filter_map(|u| u.absoluteString()).map(|s| s.to_string()).collect();
            tabripple_core::trace::log(format!("open url: application:openURLs: called with {} url(s)", list.len()));
            // 다른 앱이 주소를 열어 달라고 보냈다: 그 주소를 연 탭·창이 앞으로 나오는 활성화는 숨은 작업공간 창 때문에 막지 않는다
            crate::hidden_ws::user_command();
            crate::openurl::on_open(list);
        }

        /// 상태 복원 아카이브를 안전한 인코딩으로 만들게 한다(macOS 12+). https://crrev.com/c737387656
        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        unsafe fn application_supports_secure_restorable_state(&self, _sender: &NSApplication) -> Bool {
            Bool::YES
        }
    }

    unsafe impl NSUserInterfaceValidations for AppDelegate {
        #[unsafe(method(validateUserInterfaceItem:))]
        unsafe fn validate_user_interface_item(&self, item: &ProtocolObject<dyn NSValidatedUserInterfaceItem>) -> Bool {
            let tag = item.tag();
            // 재우지 않기 항목: 메뉴를 열 때마다 지금 보는 탭의 상태로 체크 표시를 맞추고, 얼릴 수 없는 페이지(설정·크롬 화면)에서는 끈다
            if tag == menu::KEEP_TAB_TAG || tag == menu::KEEP_SITE_TAG {
                let site = tag == menu::KEEP_SITE_TAG;
                let view = crate::keepmenu::current().map(|(_, v)| v);
                let state: isize = view.as_ref().is_some_and(|v| crate::keepmenu::checked(v, site)).into();
                let _: () = msg_send![item, setState: state];
                return Bool::new(view.is_some_and(|v| crate::keepmenu::enabled(&v, site)));
            }
            if tag == menu::SAVE_PAGE_TAG {
                return Bool::new(crate::frozen_cmd::save_page_enabled());
            }
            Bool::new(menu_item_enabled(tag))
        }
    }
}

impl AppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = AppDelegate::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}

#[derive(Default)]
pub struct SimpleApplicationIvars {
    handling_send_event: Cell<Bool>,
}

define_class!(
    /// CEF가 요구하는 프로토콜(`CefAppProtocol`)을 구현한 `NSApplication` 서브클래스.
    #[unsafe(super(NSApplication))]
    #[ivars = SimpleApplicationIvars]
    pub struct SimpleApplication;

    impl SimpleApplication {
        #[unsafe(method(sendEvent:))]
        unsafe fn send_event(&self, event: &NSEvent) {
            let was_sending_event = self.is_handling_send_event();
            if !was_sending_event {
                self.set_handling_send_event(true);
            }

            // 키 창이 되살리느라 덮어 둔(보이지 않는) 창이면 키를 처리하기 전에 보인다(`restore.rs`). `NSEventTypeKeyDown` = 10
            let kind: usize = msg_send![event, type];
            if kind == 10 {
                crate::restore::key_down();
            }

            let _: () = msg_send![super(self), sendEvent:event];

            if !was_sending_event {
                self.set_handling_send_event(false);
            }
        }

        /// 기본 `terminate:`는 `exit()`로 바로 끝내 Chromium이 정리할 틈이 없다. 대신 브라우저를 닫고,
        /// 마지막 브라우저가 닫히면 `Handler::on_before_close`가 메시지 루프를 끝낸다(그 뒤 main이 `shutdown()`).
        /// 크롬처럼 이탈 확인 창이 뜰 탭을 먼저 하나씩 앞으로 가져와 사용자 답을 받고, 그 뒤에 나머지를 닫는다(`quit.rs`).
        /// 보내는 쪽은 nil일 수 있다: 종료 Apple 이벤트(독의 "종료", 로그아웃·재시동)에서 AppKit은 `_terminateFromSender:`에 nil을 넘겨 이 메서드를 부른다.
        #[unsafe(method(terminate:))]
        unsafe fn terminate(&self, _sender: Option<&AnyObject>) {
            let closing = Handler::instance().is_some_and(|h| h.lock().expect("Failed to lock Handler").is_closing());
            // 끝내기가 이어지는 중이면(마지막 탭이 마지막 저장보다 먼저 사라져 루프 끝내기를 미뤘다, `quit::end_message_loop`) 다시 누른 것으로 끝내기에 맡긴다:
            // 여기서 세션을 마감하면 다운로드·키체인 질문에 답하기 전에 에이전트 탭이 닫힌다
            if closing && !crate::quit::in_progress() {
                // 마지막 브라우저가 이미 닫히는 중이다: 세션만 마지막으로 저장해 둔다(이미 저장했으면 아무 일도 없다)
                engine::begin_shutdown();
                return;
            }
            // 설정의 "종료하기 전에 확인"이 켜져 있으면 크롬처럼 ⌘Q를 길게 누르기를 받는다(`confirm_quit`). 끝내는 중에 다시 누른 것은 묻지 않는다
            if !crate::quit::in_progress() && !confirm_quit() {
                return;
            }
            // 사용자가 앱을 끝냈다: 이어서 닫히는 탭은 세션에 남긴다(창을 하나씩 닫는 것과 다르다)
            crate::quit::start();
        }

        /// 앱 델리게이트가 바뀐다. 크로미움이 메뉴 항목을 검사하다 자기 `AppController`를 만들어 이 자리에 넣으면(`+[AppController sharedController]`), 넣기 전에
        /// 그것이 받는 앱 델리게이트 메서드(주소 열기·독 아이콘·독 메뉴·종료 물음 등)를 우리 델리게이트로 넘기게 바꾼다(`delegate_relay.rs`). 자리는 그것에 그대로 준다.
        #[unsafe(method(setDelegate:))]
        unsafe fn set_delegate(&self, delegate: Option<&AnyObject>) {
            if let Some(d) = delegate {
                crate::delegate_relay::before_delegate_change(d);
            }
            let _: () = msg_send![super(self), setDelegate: delegate];
        }

        /// 크로미움이 종료를 취소하면(이탈 확인 창에서 취소 등) `cancelTerminate:`를 보낸다. 받지 못하면 앱이 처리 안 된 셀렉터로 죽는다.
        /// 취소됐으니 세션 저장과 복사본 정리를 다시 시작한다(다음 종료는 그때 상태를 저장한다).
        #[unsafe(method(cancelTerminate:))]
        unsafe fn cancel_terminate(&self, _sender: Option<&AnyObject>) {
            crate::quit::cancelled();
            engine::cancel_shutdown();
        }
    }

    unsafe impl CrAppControlProtocol for SimpleApplication {
        #[unsafe(method(setHandlingSendEvent:))]
        unsafe fn _set_handling_send_event(&self, handling_send_event: Bool) {
            self.ivars().handling_send_event.set(handling_send_event);
        }
    }

    unsafe impl CrAppProtocol for SimpleApplication {
        #[unsafe(method(isHandlingSendEvent))]
        unsafe fn _is_handling_send_event(&self) -> Bool {
            self.ivars().handling_send_event.get()
        }
    }

    unsafe impl CefAppProtocol for SimpleApplication {}
);

impl SimpleApplication {
    extern_methods! {
        #[unsafe(method(sharedApplication))]
        fn shared_application() -> Retained<Self>;

        #[unsafe(method(setHandlingSendEvent:))]
        fn set_handling_send_event(&self, handling_send_event: bool);

        #[unsafe(method(isHandlingSendEvent))]
        fn is_handling_send_event(&self) -> bool;
    }
}

pub fn setup_simple_application() {
    let _ = SimpleApplication::shared_application();

    // NSApp을 먼저 건드렸다면 SimpleApplication이 아니게 된다. 그런 일이 없는지 확인한다.
    assert!(NSApp(MainThreadMarker::new().expect("Not running on the main thread")).isKindOfClass(SimpleApplication::class()));
}

pub fn setup_app_delegate() -> Retained<AppDelegate> {
    let mtm = MainThreadMarker::new().expect("Not running on the main thread");

    let delegate = AppDelegate::new(mtm);
    let delegate_proto = ProtocolObject::<dyn NSApplicationDelegate>::from_retained(delegate.clone());
    let app = NSApp(mtm);
    assert!(app.isKindOfClass(SimpleApplication::class()));
    // 나중에 크로미움의 `AppController`가 이 자리를 차지해도 앱 델리게이트 메서드는 이 델리게이트로 온다(`delegate_relay.rs`)
    crate::delegate_relay::set_target(&delegate);
    app.setDelegate(Some(&delegate_proto));
    assert!(app.delegate().unwrap().isKindOfClass(AppDelegate::class()));

    unsafe {
        delegate.performSelectorOnMainThread_withObject_waitUntilDone(sel!(createApplication:), None, false);
    }

    delegate
}

/// 크로미움의 맥 앱 델리게이트(`AppController`)가 쥔 keep-alive를 끝낼 때 어떻게 할지.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeAppController {
    /// 만들어지지 않았다(앱 델리게이트가 아직 우리 것이다): 놓을 것이 없다.
    NotCreated,
    /// 만들어졌고 keep-alive를 놓았다(`-allowApplicationToTerminate`).
    Released,
    /// 만들어졌는데 놓는 메시지를 받지 않는다(크로미움이 이름을 바꿨다): 감시 스레드가 마무리한다.
    CannotRelease,
}

/// 앱 델리게이트가 크로미움의 `AppController`인가, 그것이 `-allowApplicationToTerminate`를 받는가로 할 일을 정한다.
pub fn chrome_app_controller_step(is_app_controller: bool, can_release: bool) -> ChromeAppController {
    match (is_app_controller, can_release) {
        (false, _) => ChromeAppController::NotCreated,
        (true, true) => ChromeAppController::Released,
        (true, false) => ChromeAppController::CannotRelease,
    }
}

/// 끝내기 흔적에 남길 글. `delegate`는 앱 델리게이트의 클래스 이름이다(주소·제목은 없다).
pub fn describe_chrome_app_controller(delegate: &str, step: ChromeAppController) -> String {
    match step {
        ChromeAppController::NotCreated => {
            format!("quit: Chromium's AppController was never created (app delegate {delegate}); nothing else of ours holds the message loop")
        }
        ChromeAppController::Released => {
            format!("quit: released the keep-alive of Chromium's AppController (app delegate {delegate}, created by Chromium's menu validation)")
        }
        ChromeAppController::CannotRelease => format!(
            "quit: Chromium's AppController holds the message loop (app delegate {delegate}) but does not answer allowApplicationToTerminate; the watchdog ends the process"
        ),
    }
}

/// 지금 앱 델리게이트의 클래스 이름(로그용). 메인 스레드에서 부른다.
pub fn app_delegate_class() -> String {
    let Some(mtm) = MainThreadMarker::new() else { return "unknown (not on the main thread)".into() };
    let app = NSApp(mtm);
    // SAFETY: 메인 스레드에서 `NSApplication.delegate`와 `className`만 읽는다
    unsafe {
        let delegate: *mut AnyObject = msg_send![&*app, delegate];
        match delegate.as_ref() {
            Some(d) => {
                let name: Retained<objc2_foundation::NSString> = msg_send![d, className];
                name.to_string()
            }
            None => "none".into(),
        }
    }
}

/// 크로미움의 `AppController`가 이 프로세스에 만들어져 있으면 그것이 쥔 keep-alive(`KeepAliveOrigin::APP_CONTROLLER`)를 놓는다. 흔적에 남길 글을 돌려준다.
///
/// 왜: 크롬 스타일 CEF에서 메시지 루프는 크로미움의 `KeepAliveRegistry`가 빌 때(`BrowserProcessImpl::Unpin`) 끝난다. `CefQuitMessageLoop`는
/// CEF가 쥔 것(`CefMainRunner::keep_alive_`) 하나만 놓는다. CEF는 크롬의 `AppController`를 시작할 때 만들지 않지만(`chrome_runtime.patch`가
/// `ChromeBrowserMainPartsMac::PreCreateThreads`에서 뺀다), 크롬 창이 메뉴 항목을 검사할 때(`BrowserNativeWidgetMac::ValidateUserInterfaceItem`)
/// 탭 고정·사이트 음소거·탭 그룹·다른 탭 닫기·오른쪽 탭 닫기·탭 검색·북마크 관리자·다운로드·중지 항목이면 `[AppController.sharedController keyWindowIsModal]`을
/// 부른다. 그 한 번으로 `AppController`가 만들어져 앱 델리게이트 자리를 차지하고(`+sharedController`), `-init`에서 keep-alive를 쥔다.
/// 크롬은 그것을 `-applicationWillTerminate:`나 `-allowApplicationToTerminate`에서 놓는데, CEF로는 둘 다 오지 않는다(`didEndMainMessageLoop`도 패치로 빠졌다).
/// 그래서 사용자가 탭·창·북마크 메뉴를 한 번이라도 열었으면 탭이 모두 닫혀도 루프가 끝나지 않았다. 놓는 것은 끝내기가 루프를 끝내라고 한 뒤뿐이다:
/// 그 전에 놓으면 크롬 창이 모두 닫힐 때 앱이 끝나 버린다(크롬 맥처럼 창 없이 남아야 한다). 놓은 뒤 다른 keep-alive가 없으면 크로미움이 바로 루프를 끝낸다.
/// 이미 놓았으면(두 번째 부름) 다시 놓아도 아무 일도 없다. 메인 스레드에서 부른다.
pub fn release_chrome_app_controller() -> String {
    let Some(mtm) = MainThreadMarker::new() else { return "quit: could not check Chromium's AppController (not on the main thread)".into() };
    let app = NSApp(mtm);
    let delegate_name = app_delegate_class();
    // SAFETY: 메인 스레드에서 앱 델리게이트의 클래스를 보고, 크로미움의 `AppController`일 때만 그 공개 메서드(인자 없음, 반환 없음)를 부른다.
    // `AppController.sharedController`는 부르지 않는다(없으면 새로 만들어 keep-alive를 쥔다)
    unsafe {
        let delegate: *mut AnyObject = msg_send![&*app, delegate];
        let Some(delegate) = delegate.as_ref() else {
            return describe_chrome_app_controller(&delegate_name, ChromeAppController::NotCreated);
        };
        let is_app_controller = objc2::runtime::AnyClass::get(c"AppController").is_some_and(|cls| {
            let kind: Bool = msg_send![delegate, isKindOfClass: cls];
            kind.as_bool()
        });
        let can_release: Bool = msg_send![delegate, respondsToSelector: sel!(allowApplicationToTerminate)];
        let step = chrome_app_controller_step(is_app_controller, can_release.as_bool());
        if step == ChromeAppController::Released {
            let _: () = msg_send![delegate, allowApplicationToTerminate];
        }
        describe_chrome_app_controller(&delegate_name, step)
    }
}

/// 크롬 설정 > 모양의 "종료하기 전에 확인"(전역 설정 `browser.confirm_to_quit`, `prefs::kConfirmToQuitEnabled`).
const CONFIRM_TO_QUIT_PREF: &str = "browser.confirm_to_quit";
/// `ConfirmQuitResult`(`app_controller_mac.h`): 사용자가 ⌘Q를 길게 누르지 않고 뗐다.
const CONFIRM_QUIT_ABORTED: isize = 2;
/// `ConfirmQuitResult`: 사용자가 ⌘Q를 길게 눌렀다(또는 두 번 눌렀다). 패널은 이때 크로미움 창을 모두 투명하게 해 둔다.
const CONFIRM_QUIT_CONFIRMED: isize = 1;

/// 이번 끝내기 시도를 "⌘Q를 길게 누르기" 패널이 받았다(`confirm_quit`): 패널이 크로미움 창을 모두 투명하게 해 두었다.
static QUIT_PANEL_FADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 끝내기가 취소됐다(`quit::cancelled`): 이 시도를 패널이 받았으면 패널이 한 일을 되돌린다. 크롬이 끝내기 취소 때 부르는
/// `-[AppController cancelConfirmQuitPanel]`이 패널을 거두고 투명하게 한 창을 다시 보이게 한다(`-[ConfirmQuitPanelController cancel]`).
/// 패널은 길게 누르기가 끝나면 크로미움 창과 그 자식 창을 모두 투명도 0으로 바꾸는데(`hideAllWindowsWithDuration:`), 우리 끝내기는 크롬의
/// `tryToTerminateApplication`을 거치지 않으므로 크로미움이 이것을 대신 부르지 않는다. 부르지 않으면 다운로드 질문의 "다운로드 계속"이나 이탈 확인 창의
/// "머물기" 뒤에 앱이 보이지 않는 창으로 남았다. 메인 스레드에서 부른다.
pub fn restore_after_quit_panel() {
    if !QUIT_PANEL_FADED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let Some(class) = objc2::runtime::AnyClass::get(c"AppController") else { return };
    // SAFETY: 메인 스레드에서 크로미움의 `+sharedController`(패널을 띄울 때 이미 만들어진 것을 돌려준다)와, 그것이 받을 때만 `-cancelConfirmQuitPanel`(인자·반환 없음)을 부른다
    let restored = unsafe {
        let controller: *mut AnyObject = msg_send![class, sharedController];
        controller.as_ref().is_some_and(|c| {
            let answers: Bool = msg_send![c, respondsToSelector: sel!(cancelConfirmQuitPanel)];
            if answers.as_bool() {
                let _: () = msg_send![c, cancelConfirmQuitPanel];
            }
            answers.as_bool()
        })
    };
    tabripple_core::trace::log(if restored { "quit: the confirm-to-quit panel was cancelled and the windows it faded are shown again" } else { "quit: could not cancel the confirm-to-quit panel" });
}

/// "종료하기 전에 확인"이 켜져 있으면 크롬과 같은 "⌘Q를 길게 눌러 종료" 패널을 띄워 답을 받는다(크로미움의 `-[AppController confirmQuitIfNeeded]`,
/// 문구는 크로미움 것이다). 끝내도 되면 true. 패널은 키보드 ⌘Q에만 뜨고(독의 "종료", 로그아웃은 묻지 않는다), 창이 없으면 뜨지 않는다(크로미움이 가린다).
/// 설정이 꺼져 있으면 `AppController`를 부르지 않는다: 아직 없으면 `+sharedController`가 새로 만들어 앱 델리게이트 자리와 keep-alive를 쥔다
/// (메뉴 검사로 만들어진 것과 같은 상태이고, 끝낼 때 `release_chrome_app_controller`가 놓는다). 메인 스레드에서 부른다.
fn confirm_quit() -> bool {
    use cef::{ImplPreferenceManager, ImplValue};
    let enabled = cef::preference_manager_get_global()
        .and_then(|g| g.preference(Some(&cef::CefString::from(CONFIRM_TO_QUIT_PREF))))
        .is_some_and(|v| v.bool() != 0);
    if !enabled {
        return true;
    }
    let Some(class) = objc2::runtime::AnyClass::get(c"AppController") else { return true };
    // SAFETY: 메인 스레드에서 크로미움의 공개 클래스 메서드 `+sharedController`와, 그것이 받을 때만 공개 메서드 `-confirmQuitIfNeeded`(인자 없음, NSInteger 반환)를 부른다
    let result: isize = unsafe {
        let controller: *mut AnyObject = msg_send![class, sharedController];
        let Some(controller) = controller.as_ref() else { return true };
        let answers: Bool = msg_send![controller, respondsToSelector: sel!(confirmQuitIfNeeded)];
        if !answers.as_bool() {
            return true;
        }
        msg_send![controller, confirmQuitIfNeeded]
    };
    tabripple_core::trace::log(format!("quit: confirm-to-quit panel answered {result}"));
    QUIT_PANEL_FADED.store(result == CONFIRM_QUIT_CONFIRMED, std::sync::atomic::Ordering::SeqCst);
    result != CONFIRM_QUIT_ABORTED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_controller_keep_alive_is_released_only_when_chromium_made_one() {
        // 우리 델리게이트가 그대로면 아무것도 보내지 않는다(놓는 메서드가 있어도)
        assert_eq!(chrome_app_controller_step(false, true), ChromeAppController::NotCreated);
        assert_eq!(chrome_app_controller_step(false, false), ChromeAppController::NotCreated);
        assert_eq!(chrome_app_controller_step(true, true), ChromeAppController::Released);
        // 크로미움이 메서드 이름을 바꿨으면 보내지 않는다(받지 않는 메시지는 앱을 죽인다)
        assert_eq!(chrome_app_controller_step(true, false), ChromeAppController::CannotRelease);
    }

    #[test]
    fn app_controller_log_lines_name_the_delegate_class_only() {
        let released = describe_chrome_app_controller("AppController", ChromeAppController::Released);
        assert!(released.starts_with("quit: released the keep-alive of Chromium's AppController"), "{released}");
        assert!(released.contains("app delegate AppController"), "{released}");
        let ours = describe_chrome_app_controller("AppDelegate", ChromeAppController::NotCreated);
        assert!(ours.contains("never created") && ours.contains("app delegate AppDelegate"), "{ours}");
        let stuck = describe_chrome_app_controller("AppController", ChromeAppController::CannotRelease);
        assert!(stuck.contains("does not answer allowApplicationToTerminate"), "{stuck}");
    }

    /// 독의 "종료"·로그아웃·재시동이 묻는 `applicationShouldTerminate:`는 "지금 끝내도 된다"로만 답하고 아무것도 시작하지 않는다: 끝내기는 이어서 오는 `terminate:`(`quit.rs`)가
    /// Cmd+Q와 똑같이 한다. 여기서 끝내는 중 표시를 올리거나 세션을 마감하면(예전) 사용자가 이탈 확인 창에 답하기 전에 에이전트 탭이 닫히고 "머물기"로도 되돌릴 수 없다.
    #[test]
    fn a_system_quit_question_only_answers_and_leaves_the_quit_to_terminate() {
        let _turn = crate::handler::QUIT_FLAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::handler::set_quit_requested(false);
        let epoch = crate::handler::quit_epoch();
        // AppKit이 보내는 그대로 객체 수준 메시지로 부른다(델리게이트를 만들고 놓지 않는다: 메인 스레드 전용 객체를 시험 스레드에서 해제하지 않으려는 것이다)
        let delegate: *mut AnyObject = unsafe { msg_send![AppDelegate::class(), new] };
        let sender = NSObject::new();
        let reply: NSApplicationTerminateReply = unsafe { msg_send![delegate, applicationShouldTerminate: &*sender] };
        assert_eq!(reply, NSApplicationTerminateReply::TerminateNow, "AppKit then sends terminate:, which runs the same quit as Cmd+Q");
        assert!(!crate::handler::quit_requested(), "the quit flag is raised by terminate: (quit::start), not by the question");
        assert_eq!(crate::handler::quit_epoch(), epoch, "no quit attempt starts before terminate:");
    }

    #[test]
    fn menu_items_are_enabled_only_when_we_or_chrome_handle_them() {
        assert!(menu_item_enabled(34014));
        assert!(menu_item_enabled(menu::ARCHIVE_TAG));
        assert!(menu_item_enabled(menu::PREVIOUS_TAB_TAG));
        assert!(menu_item_enabled(menu::SETTINGS_TAG) && menu_item_enabled(menu::WIPE_TAG) && menu_item_enabled(menu::ABOUT_TAG));
        assert!(!menu_item_enabled(0));
        // 닫은 탭 다시 열기는 열 것이 있을 때만 켜진다(컨트롤러가 없으면 없다)
        assert!(!menu_item_enabled(menu::REOPEN_TAG));
    }
}
