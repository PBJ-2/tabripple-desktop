//! 시험 전용 가상 포커스(`TABRIPPLE_VIRTUAL_FOCUS=1`, 시험 포트가 있을 때만). **`test-switches` 기능으로 만든 빌드에만 있다.**
//!
//! 가상 화면(Agent Screen)에서 시험할 때 사용자의 앞 앱과 포커스를 건드리지 않으려는 것이다. 두 가지를 한다.
//! - 앱을 앞으로 가져오는 길(`NSApplication`·`NSRunningApplication`의 활성화 호출)을 모두 막는다(`hidden::block_activation`).
//!   크로미움은 탭을 전환하거나 새 탭을 앞으로 열 때 앱을 활성화하는데, 그러면 사용자가 쓰던 앱이 뒤로 밀린다.
//! - 앱이 맨 앞에 오고 물러나는 일은 신호로 흉내 낸다. 구동기가 `SIGUSR1`을 보내면 "앱에서 물러남", `SIGUSR2`를 보내면 "앱이 맨 앞에 옴"이다.
//!   앱 델리게이트의 `applicationDidResignActive:`·`applicationDidBecomeActive:`를 진짜 알림이 부르는 것과 같은 메인 스레드에서 그대로 부르므로
//!   (`mac.rs` → `engine::app_active`) 컨트롤러가 보는 길은 진짜 활성 변화와 같다. 크로미움 자신의 활성 알림 관찰자는 건드리지 않는다.
//!   시작할 때 앱은 "맨 앞"인 상태다(`mac.rs`): 진짜 앱은 한 번도 활성이 되지 않으므로 신호가 없으면 늘 그 상태다.

use objc2::runtime::AnyObject;
use objc2::{class, msg_send, sel};
use objc2_foundation::ns_string;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static RESIGN: AtomicBool = AtomicBool::new(false);
static BECOME: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(sig: libc::c_int) {
    // 신호 처리기에서는 원자 변수만 만진다
    if sig == libc::SIGUSR1 {
        RESIGN.store(true, Ordering::SeqCst);
    } else {
        BECOME.store(true, Ordering::SeqCst);
    }
}

/// 앱이 만들어지고 CEF가 초기화되기 전에 한 번 부른다: 신호 처리기를 걸고 신호를 알림으로 바꿔 주는 스레드를 띄운다.
/// 시험 포트가 열리기 전에 걸어야 구동기의 첫 신호가 앱을 죽이지 않는다.
pub fn install() {
    // SAFETY: 처리기는 원자 변수에 쓰기만 한다.
    unsafe {
        libc::signal(libc::SIGUSR1, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGUSR2, on_signal as *const () as libc::sighandler_t);
    }
    std::thread::Builder::new()
        .name("focus-sim".into())
        .spawn(|| {
            loop {
                std::thread::sleep(Duration::from_millis(20));
                if RESIGN.swap(false, Ordering::SeqCst) {
                    deliver(false);
                }
                if BECOME.swap(false, Ordering::SeqCst) {
                    deliver(true);
                }
            }
        })
        .expect("focus-sim thread");
    tabripple_core::trace::log("virtual focus: activation blocked, SIGUSR1 = resign active, SIGUSR2 = become active");
}

/// 앱 델리게이트에 `applicationDidBecomeActive:`/`applicationDidResignActive:`를 메인 스레드에서 보낸다(진짜 알림이 부르는 메서드 그대로).
fn deliver(active: bool) {
    let (selector, name) = if active {
        (sel!(applicationDidBecomeActive:), ns_string!("NSApplicationDidBecomeActiveNotification"))
    } else {
        (sel!(applicationDidResignActive:), ns_string!("NSApplicationDidResignActiveNotification"))
    };
    // SAFETY: 모두 AppKit·Foundation의 표준 메시지다. 델리게이트가 아직 없으면(nil) 아무 일도 일어나지 않는다.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let delegate: *mut AnyObject = msg_send![app, delegate];
        let note: *mut AnyObject = msg_send![class!(NSNotification), notificationWithName: name, object: app];
        let _: () = msg_send![delegate, performSelectorOnMainThread: selector, withObject: note, waitUntilDone: false];
    }
    tabripple_core::trace::log(format!("virtual focus: delivered {}", if active { "applicationDidBecomeActive" } else { "applicationDidResignActive" }));
}
