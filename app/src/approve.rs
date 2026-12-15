//! 에이전트의 확인 창(맥): 새 클라이언트 연결 허락과 데이터 유출 잠금의 확인을 NSAlert로 묻는다.
//! 무엇을 물을지(글)와 판단은 모두 `tabripple_agent`(`consent`, `pairing`, `egress`)에 있고, 여기는 창을 띄워 고른 단추를 돌려주기만 한다.
//!
//! - UI 스레드(메인 스레드)에서 띄운다. 크롬 창이 있으면 그 창에 붙은 시트로 띄워 앱 전체를 멈추지 않고(모달 창은 크로미움의 UI 작업을 멈춘다),
//!   창이 없으면 앱 모달로 띄운다. Dock 아이콘을 튀게 하고 앱을 앞으로 가져온다.
//! - 허용은 오른쪽, 거부는 왼쪽이다. 기본 단추가 없어 Return으로는 답하지 않으며, Escape는 거부다.
//! - 시험 포트(`TABRIPPLE_TEST_PORT`, 시험 구동기 전용)가 열린 실행에서는 창을 띄우지 않고 허용한다. 이 실행은 이미 127.0.0.1에 CDP 포트를 열어 둔 상태라
//!   더 지킬 것이 없고, 창 없는 자동 시험이 멈추지 않게 하기 위해서다.
use cef::*;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSString;
use std::sync::{Arc, Mutex};
use tabripple_agent::consent::{Answer, Approver, Dialog, PromptId};

type Done = Box<dyn FnOnce(Answer) + Send>;

/// `NSAlertFirstButtonReturn`: 첫 번째 단추(허용).
const ALLOW_RESPONSE: isize = 1000;
/// `NSAlertSecondButtonReturn`: 두 번째 단추(거부).
const DENY_RESPONSE: isize = 1001;
/// `NSAlertStyleWarning`
const STYLE_WARNING: usize = 0;
/// `NSCriticalRequest`: 앱이 앞에 올 때까지 Dock 아이콘이 튄다.
const CRITICAL_REQUEST: isize = 0;

pub struct MacApprover;

impl Approver for MacApprover {
    fn ask(&self, id: PromptId, dialog: Dialog, done: Done) {
        if crate::testenv::test_port().is_some() {
            tabripple_core::trace::log(format!("agent approval auto-allowed (test port): {}", dialog.title));
            done(Answer::Yes);
            return;
        }
        let mut task = ShowAlert::new(id, Arc::new(dialog), Arc::new(Mutex::new(Some(done))));
        post_task(ThreadId::UI, Some(&mut task));
    }

    fn dismiss(&self, id: PromptId) {
        let mut task = DismissAlert::new(id);
        post_task(ThreadId::UI, Some(&mut task));
    }
}

thread_local! {
    /// 지금 떠 있는 확인 창(UI 스레드 전용).
    static CURRENT: std::cell::RefCell<Option<(PromptId, Retained<AnyObject>)>> = const { std::cell::RefCell::new(None) };
}

fn take_current(id: PromptId) -> Option<Retained<AnyObject>> {
    CURRENT.with(|c| {
        let mut current = c.borrow_mut();
        if current.as_ref().is_some_and(|(shown, _)| *shown == id) {
            return current.take().map(|(_, alert)| alert);
        }
        None
    })
}

wrap_task! {
    struct DismissAlert {
        id: PromptId,
    }

    impl Task {
        fn execute(&self) {
            if let Some(alert) = take_current(self.id) {
                close_alert(&alert);
            }
        }
    }
}

/// 시트는 붙은 창에서 거두고, 앱 모달 창은 모달 세션을 중단한다.
fn close_alert(alert: &AnyObject) {
    tabripple_core::trace::log("agent approval dialog dismissed (no answer)");
    // SAFETY: UI 스레드(메인 스레드)에서만 부른다. 아래 메시지는 모두 AppKit 공개 API다.
    unsafe {
        let window: Retained<AnyObject> = msg_send![alert, window];
        let parent: Option<Retained<AnyObject>> = msg_send![&window, sheetParent];
        match parent {
            Some(parent) => {
                // `NSModalResponseCancel`(0): 허용이 아닌 응답
                let _: () = msg_send![&parent, endSheet: &*window, returnCode: 0isize];
            }
            None => {
                let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
                let _: () = msg_send![&app, abortModal];
            }
        }
    }
}

wrap_task! {
    struct ShowAlert {
        id: PromptId,
        dialog: Arc<Dialog>,
        done: Arc<Mutex<Option<Done>>>,
    }

    impl Task {
        fn execute(&self) {
            show(self.id, &self.dialog, self.done.clone());
        }
    }
}

fn finish(id: PromptId, done: &Arc<Mutex<Option<Done>>>, response: isize) {
    let answer = match (take_current(id).is_some(), response) {
        (true, ALLOW_RESPONSE) => Answer::Yes,
        (true, DENY_RESPONSE) => Answer::No,
        _ => Answer::NoAnswer,
    };
    if let Some(d) = done.lock().expect("approval lock").take() {
        d(answer);
    }
}

/// 시트를 붙일 창: 주 창, 없으면 보이는 창 중 시트가 붙어 있지 않은 맨 앞의 것.
///
/// # Safety
/// 메인 스레드에서만 부른다.
pub(crate) unsafe fn host_window(app: &AnyObject) -> Option<Retained<AnyObject>> {
    let main: Option<Retained<AnyObject>> = unsafe { msg_send![app, mainWindow] };
    let usable = |w: &AnyObject| -> bool {
        let visible: bool = unsafe { msg_send![w, isVisible] };
        let sheet: Option<Retained<AnyObject>> = unsafe { msg_send![w, attachedSheet] };
        // 숨긴 작업공간 창은 보이는 창이 아니다: 그 창에 붙은 시트는 아무도 보지 못한다
        visible && sheet.is_none() && !crate::hidden_ws::is_hidden(w as *const AnyObject as *mut AnyObject)
    };
    if let Some(w) = main.filter(|w| usable(w)) {
        return Some(w);
    }
    let windows: Retained<AnyObject> = unsafe { msg_send![app, orderedWindows] };
    let n: usize = unsafe { msg_send![&windows, count] };
    (0..n).map(|i| -> Retained<AnyObject> { unsafe { msg_send![&windows, objectAtIndex: i] } }).find(|w| usable(w))
}

/// UI 스레드에서 확인 창을 띄운다.
fn show(id: PromptId, d: &Dialog, done: Arc<Mutex<Option<Done>>>) {
    // SAFETY: CEF UI 스레드는 맥의 메인 스레드다. 아래 메시지는 모두 AppKit 공개 API다.
    unsafe {
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&alert, setMessageText: &*NSString::from_str(&d.title)];
        let _: () = msg_send![&alert, setInformativeText: &*NSString::from_str(&d.body)];
        let _: () = msg_send![&alert, setAlertStyle: STYLE_WARNING];
        // 첫 단추는 오른쪽에 놓인다. Return은 어느 단추에도 연결하지 않는다.
        let allow: Retained<AnyObject> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(&d.allow)];
        let deny: Retained<AnyObject> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(&d.deny)];
        let _: () = msg_send![&allow, setKeyEquivalent: &*NSString::from_str("")];
        let _: () = msg_send![&deny, setKeyEquivalent: &*NSString::from_str("\u{1b}")];
        let alert_window: Retained<AnyObject> = msg_send![&alert, window];
        let _: () = msg_send![&alert_window, setDefaultButtonCell: None::<&AnyObject>];
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        let _: isize = msg_send![&app, requestUserAttention: CRITICAL_REQUEST];
        // 승인 창은 언제나 앞으로 나온다: 숨은 작업공간 창 때문에 거는 활성화 차단을 지나간다
        crate::hidden_ws::activate_app_for_user(&app);
        // 새 요청을 기다리기 시작했으면 이전 창의 응답은 이미 끝났다. 거두는 작업이 아직 실행되지 않았을 수 있다.
        if let Some((_, previous)) = CURRENT.with(|c| c.replace(Some((id, alert.clone())))) {
            close_alert(&previous);
        }
        match host_window(&app) {
            Some(window) => {
                let done2 = done.clone();
                let block = block2::RcBlock::new(move |response: isize| finish(id, &done2, response));
                let _: () = msg_send![&alert, beginSheetModalForWindow: &*window, completionHandler: &*block];
            }
            None => {
                let response: isize = msg_send![&alert, runModal];
                finish(id, &done, response);
            }
        }
    }
}
