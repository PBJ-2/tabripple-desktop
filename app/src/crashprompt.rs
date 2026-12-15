//! 비정상 종료 뒤 복원 안내: 크롬이 충돌·강제 종료 뒤 첫 창에 띄우는 "페이지를 복원하시겠습니까?" 말풍선의 앱 판이다.
//!
//! 크롬의 말풍선(`SessionCrashedBubble`)은 크롬 자신의 시작 순서(`StartupBrowserCreator`)가 띄우는데 CEF에는 그 순서가 없어서 뜨지 않는다(앱에서 확인: 아무것도 뜨지 않았다).
//! 그래서 앱이 지난 실행이 비정상으로 끝났는지(`exitmark.rs`) 알아 같은 때에 같은 글(크로미움 번역 글, `menu::crash_prompt_texts`)로 묻는다.
//!
//! - 시작 설정이 "이어서 열기"면 묻지 않는다: 지난 세션을 그냥 되살린다(크롬도 그렇다).
//! - 시작 설정이 새 탭 페이지·특정 페이지면 지난 세션은 되살려지지 않고 `session-prev.json`에 남아 있다(`Controller::previous_offer`). 그 세션을 열지 묻는다.
//!   "복원"은 History 메뉴의 "이전 세션 복원"·⌘⇧T와 같은 길로 지난 세션의 모든 창을 열고, "취소"는 파일을 그대로 두어 나중에 같은 길로 열 수 있다.
//! - 첫 일반 창이 뜬 뒤에 그 창에 붙는 시트로 띄운다. 앱을 앞으로 가져오지 않는다(크롬 말풍선도 그렇다).
use crate::engine::controller;
use cef::*;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSString;
use std::sync::atomic::{AtomicBool, Ordering};

/// `NSAlertFirstButtonReturn`: 첫 단추("복원").
const RESTORE_RESPONSE: isize = 1000;
/// 첫 일반 창을 기다리는 횟수(300ms 간격: 30초).
const WAIT_TRIES: u32 = 100;

static SHOWN: AtomicBool = AtomicBool::new(false);

// Startup and late unlock can both finish first. Neither consumes the offer until
// the sheet is shown, and a retry from the quit dialog must not open another sheet.
#[derive(Debug, PartialEq)]
enum Offer {
    Stop,
    WaitForReopen,
    Ready,
}

fn plan(quitting: bool, closed: bool, available: bool) -> Offer {
    if quitting {
        Offer::Stop
    } else if closed {
        // Cancellation clears quit_requested before the controller reopens off-thread.
        Offer::WaitForReopen
    } else if available {
        Offer::Ready
    } else {
        Offer::Stop
    }
}

fn pending() -> Offer {
    if !crate::exitmark::previous_exit_unclean() || SHOWN.load(Ordering::SeqCst) {
        return Offer::Stop;
    }
    let Some(c) = controller() else { return Offer::Stop };
    plan(crate::handler::quit_requested(), c.is_shutting_down(), c.previous_offer())
}

pub fn offer() {
    if pending() != Offer::Stop {
        post(Poll::new(0), 300);
    }
}

#[test]
fn cancelled_quit_waits_for_reopen_and_rechecks_the_offer() {
    assert_eq!(plan(true, true, true), Offer::Stop);
    assert_eq!(plan(false, true, true), Offer::WaitForReopen);
    assert_eq!(plan(false, false, true), Offer::Ready);
    assert_eq!(plan(false, false, false), Offer::Stop);
}

fn post(mut task: Task, ms: i64) {
    post_delayed_task(ThreadId::UI, Some(&mut task), ms);
}

wrap_task! {
    struct Poll {
        tries: u32,
    }

    impl Task {
        fn execute(&self) {
            // 그 사이 사용자가 지난 세션을 직접 열었거나(메뉴·⌘⇧T) 남겨 둔 세션이 없으면 물을 것이 없다
            let offer = pending();
            if offer == Offer::Stop {
                return;
            }
            if offer == Offer::WaitForReopen || crate::openurl::front_user_browser().is_none() {
                if self.tries < WAIT_TRIES {
                    post(Poll::new(self.tries + 1), 300);
                }
                return;
            }
            // 창이 막 떠서 크기가 정해지기 전에 시트를 붙이지 않는다
            if self.tries < 3 {
                post(Poll::new(3), 700);
                return;
            }
            if !SHOWN.swap(true, Ordering::SeqCst) {
                show();
            }
        }
    }
}

/// UI 스레드에서 시트를 띄운다. 창이 없으면 앱 모달로 묻는다.
fn show() {
    let (title, message, restore, cancel) = crate::menu::crash_prompt_texts();
    tabripple_core::trace::log("crash prompt: asking whether to restore the previous session");
    // SAFETY: CEF UI 스레드는 맥의 메인 스레드다. 아래 메시지는 모두 AppKit 공개 API다.
    unsafe {
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&alert, setMessageText: &*NSString::from_str(&title)];
        let _: () = msg_send![&alert, setInformativeText: &*NSString::from_str(&message)];
        let _: () = msg_send![&alert, setAlertStyle: 0usize];
        // 첫 단추가 기본(Return)이다
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(&restore)];
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(&cancel)];
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        match crate::engine::approve::host_window(&app) {
            Some(window) => {
                let keep = alert.clone();
                let block = block2::RcBlock::new(move |response: isize| {
                    let _ = &keep;
                    answered(response);
                });
                let _: () = msg_send![&alert, beginSheetModalForWindow: &*window, completionHandler: &*block];
            }
            None => {
                let response: isize = msg_send![&alert, runModal];
                answered(response);
            }
        }
    }
}

fn answered(response: isize) {
    if response == RESTORE_RESPONSE {
        tabripple_core::trace::log("crash prompt: restore chosen");
        crate::engine::restore_previous_session();
    } else {
        tabripple_core::trace::log("crash prompt: dismissed, the previous session stays available");
    }
}
