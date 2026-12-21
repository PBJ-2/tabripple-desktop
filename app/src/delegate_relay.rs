//! 크로미움의 맥 앱 델리게이트(`AppController`)가 앱 델리게이트 자리를 차지한 뒤에도 macOS가 앱 델리게이트에 보내는 일이 우리 델리게이트(`mac::AppDelegate`)에 닿게 한다.
//!
//! 왜: CEF는 크롬의 `AppController`를 시작할 때 만들지 않지만, 크롬 창이 메뉴 항목을 검사할 때(`BrowserNativeWidgetMac::ValidateUserInterfaceItem`:
//! 뒤로·새 탭·새로고침·주소창·인쇄·저장·탭 전환·탭 고정·다운로드 등 흔한 명령, 단축키를 누를 때도) `[AppController.sharedController keyWindowIsModal]`을 부른다.
//! `+sharedController`는 처음 불릴 때 `AppController`를 만들어 `NSApp.delegate`에 넣는다(`chrome/browser/app_controller_mac.mm`). 그 뒤로 macOS는 우리 델리게이트가 아니라
//! 그것에 보낸다. 그래서 다른 앱이 보낸 주소(`application:openURLs:`)는 크롬의 `-openStartupTabsReplacingNTP:`로 가서, 그것이 시작을 끝냈다는 표시(`_startupComplete`,
//! `-applicationDidFinishLaunching:`에서 켠다. 앱이 이미 켜진 뒤에 만들어진 그것에는 이 알림이 오지 않는다)가 꺼져 있으니 줄에 쌓이기만 하고 영영 열리지 않았다.
//! Finder에서 연 문서, 독 아이콘 클릭(`applicationShouldHandleReopen:…`)·독 메뉴, 앱 앞/뒤 알림(뒤에 둔 탭 동결), 창 없을 때나 저장·열기 패널에서의 크롬 메뉴 명령
//! (복사·붙여넣기 포함), Handoff도 같은 이유로 우리에게 오지 않았다. 시스템 종료·로그아웃·독의 "종료"(`applicationShouldTerminate:`)는 크롬 것이 구현하지 않아
//! AppKit 기본값으로 답하지만, 크로미움이 나중에 구현해도 우리 답("지금 끝내도 된다", 끝내기는 이어지는 `terminate:`가 한다, `mac.rs`)이 가도록 함께 넘긴다.
//! `applicationWillTerminate:`는 넘기지 않는다: 우리 `terminate:`는 AppKit의 것을 부르지 않으므로 AppKit은 이 알림을 보내지 않고(종료 Apple 이벤트는
//! `applicationShouldTerminate:` 다음 `terminate:`로 온다), 크로미움이 스스로 끝낼 때 보내는 것은 크로미움 것이 받아야 한다.
//!
//! 어떻게: 우리 `NSApplication`(`mac::SimpleApplication`)의 `setDelegate:`가 우리 것이 아닌 델리게이트를 받으면, 넣기 **전에** 그 클래스의 아래 메서드들(`RELAYED`)을
//! 우리 델리게이트에 그대로 넘기는 것으로 바꿔 둔다. 델리게이트 자리는 크로미움 것으로 둔다: `+sharedController`는 부를 때마다 `CHECK_EQ(NSApp.delegate, sharedController)`로
//! 확인하므로 자리를 되찾으면 다음 메뉴 검사에서 앱이 죽는다. 크롬이 자기 일에 쓰는 메서드(`keyWindowIsModal`·`allowApplicationToTerminate`·프로필 등)는 건드리지 않는다.
//! 넣기 전에 바꾸는 까닭: AppKit은 델리게이트를 넣을 때 그것이 답하는 메서드를 보고 앱 알림(앞으로 옴·물러남)에 등록한다.
//! Apple 이벤트 처리기를 따로 거는 길은 주소 열기만 고치고 독 메뉴·종료 물음은 고치지 못해 고르지 않았다.

use objc2::ffi;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, MessageReceiver, Sel};
use objc2::msg_send;
use std::ffi::CStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, Ordering};

/// 넘기는 메서드의 모양(인자·반환 형). 넘기는 함수(`imp`)가 이 모양대로 받아 그대로 보낸다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// `- (void)x:(id)a`
    Void1,
    /// `- (BOOL)x:(id)a`
    Bool1,
    /// `- (NSApplicationTerminateReply)x:(id)a`
    Reply1,
    /// `- (id)x:(id)a`
    Object1,
    /// `- (BOOL)x:(id)a y:(BOOL)b`
    BoolObjectBool,
    /// `- (void)x:(id)a y:(id)b`
    Void2,
    /// `- (BOOL)x:(id)a y:(id)b`
    Bool2,
    /// `- (BOOL)x:(id)a y:(id)b z:(id)c`
    Bool3,
}

/// 크로미움 델리게이트가 받으면 우리 델리게이트로 넘기는 메서드. 우리 델리게이트가 구현한 앱 델리게이트 메서드는 모두 여기 있어야 한다(시험이 확인한다).
/// - `application:openURLs:`: 다른 앱이 보낸 주소와 Finder에서 연 문서(`odoc`) 모두 여기로 온다(델리게이트가 이것을 구현하면 AppKit은 `application:openFiles:` 대신 이것을 부른다).
/// - `validateUserInterfaceItem:`·`commandDispatch:`: 창이 하나도 없거나 키 창이 크롬 창이 아닐 때(저장·열기·인쇄 패널) 크롬 명령 메뉴 항목(대상 없음)은 응답 체인을 따라
///   앱 델리게이트에 닿는다(`windows.rs`가 처리). 크롬의 `CommandDispatcher`도 창이 처리하지 못한 항목을 `[NSApp delegate] validateUserInterfaceItem:`으로 묻는다.
/// - Handoff(`…UserActivity…`): 크로미움 것도 받은 주소를 시작이 끝날 때까지 쌓아 두기만 한다.
/// - 우리 메뉴 항목(보관함·설정·재우지 않기 등)과 독 메뉴 항목은 대상을 우리 델리게이트로 정해 두었으므로 넘길 필요가 없다.
pub const RELAYED: &[(&CStr, Shape)] = &[
    (c"application:openURLs:", Shape::Void2),
    (c"applicationShouldHandleReopen:hasVisibleWindows:", Shape::BoolObjectBool),
    (c"applicationDockMenu:", Shape::Object1),
    (c"applicationShouldTerminate:", Shape::Reply1),
    (c"applicationDidBecomeActive:", Shape::Void1),
    (c"applicationDidResignActive:", Shape::Void1),
    (c"applicationSupportsSecureRestorableState:", Shape::Bool1),
    (c"application:willContinueUserActivityWithType:", Shape::Bool2),
    (c"application:continueUserActivity:restorationHandler:", Shape::Bool3),
    (c"validateUserInterfaceItem:", Shape::Bool1),
    (c"commandDispatch:", Shape::Void1),
];

/// 넘겨받을 우리 델리게이트(한 번 정하고 놓지 않는다).
static TARGET: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
/// 이미 바꾼 클래스(같은 클래스를 두 번 바꾸지 않고 흔적도 한 번만 남긴다).
static ADOPTED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// 넘겨받을 우리 델리게이트를 정한다(델리게이트를 넣기 전에, 메인 스레드). 프로세스가 끝날 때까지 쥔다.
pub fn set_target(ours: &AnyObject) {
    // SAFETY: 한 번 더 쥐고 놓지 않는다(앱 델리게이트는 프로세스 수명 동안 산다)
    let retained: *mut AnyObject = unsafe { msg_send![ours, retain] };
    TARGET.store(retained, Ordering::Release);
}

fn target() -> Option<&'static AnyObject> {
    // SAFETY: `set_target`이 쥐고 놓지 않은 객체이거나 null이다
    unsafe { TARGET.load(Ordering::Acquire).as_ref() }
}

/// `NSApplication.delegate`가 `delegate`로 바뀌기 직전에 부른다(`mac::SimpleApplication`의 `setDelegate:`). 우리 델리게이트가 아니면 그 클래스가 받는 앱 델리게이트 메서드를
/// 우리에게 넘기게 바꾸고, 넘기는 메서드 수를 돌려준다(우리 것이거나 넘길 곳이 아직 없으면 0).
pub fn before_delegate_change(delegate: &AnyObject) -> usize {
    let Some(ours) = target() else { return 0 };
    if std::ptr::eq(ours, delegate) {
        return 0;
    }
    // KVO가 감싼 클래스가 아니라 원래 클래스를 바꾼다(`-class`)
    // SAFETY: 어느 객체든 `-class`에 답한다
    let cls: &AnyClass = unsafe { msg_send![delegate, class] };
    adopt(cls, ours)
}

/// `cls`의 `RELAYED` 메서드를 `ours`로 넘기는 것으로 바꾼다(없으면 더한다). 바꾼 메서드 수.
/// 뿌리 클래스(`NSObject` 등)와 `ours`의 클래스는 바꾸지 않는다: 다른 모든 객체가 같이 바뀌거나 자기에게 끝없이 넘기게 된다.
fn adopt(cls: &AnyClass, ours: &AnyObject) -> usize {
    let our_class = ours.class();
    if std::ptr::eq(cls, our_class) || cls.superclass().is_none() {
        return 0;
    }
    let mut count = 0;
    for &(name, shape) in RELAYED {
        let sel = Sel::register(name);
        // 형 표기는 우리 델리게이트의 같은 메서드 것을 쓴다(우리가 구현하지 않은 것은 넘기지 않는다)
        let Some(method) = our_class.instance_method(sel) else { continue };
        // SAFETY: 살아 있는 클래스의 메서드에서 형 표기 문자열을 읽는다
        let types = unsafe { ffi::method_getTypeEncoding(method) };
        if types.is_null() {
            continue;
        }
        // SAFETY: `imp(shape)`는 그 메서드의 인자·반환 형(형 표기와 같은 모양)으로 받는 함수다. 클래스 하나의 메서드 표만 바꾼다(상위 클래스는 그대로)
        unsafe { ffi::class_replaceMethod(cls as *const AnyClass as *mut AnyClass, sel, imp(shape), types) };
        count += 1;
    }
    let first = {
        let mut adopted = ADOPTED.lock().unwrap_or_else(|e| e.into_inner());
        let key = cls as *const AnyClass as usize;
        let first = !adopted.contains(&key);
        if first {
            adopted.push(key);
        }
        first
    };
    if first {
        tabripple_core::trace::log(format!("app delegate: {} took the app delegate's place; relaying {count} of its app delegate method(s) to ours", cls.name().to_string_lossy()));
    }
    count
}

/// 모양에 맞는 넘기는 함수.
fn imp(shape: Shape) -> Imp {
    // SAFETY: 모두 `self`·`_cmd` 뒤에 모양대로 인자를 받는 C 함수다. 메서드 표에는 형을 지운 `Imp`로 넣는다(부르는 쪽은 형 표기대로 부른다)
    unsafe {
        match shape {
            Shape::Void1 => std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject), Imp>(relay_void1),
            Shape::Bool1 => std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool, Imp>(relay_bool1),
            Shape::Reply1 => std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize, Imp>(relay_reply1),
            Shape::Object1 => std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject, Imp>(relay_object1),
            Shape::BoolObjectBool => std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Bool) -> Bool, Imp>(relay_bool_object_bool),
            Shape::Void2 => std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject), Imp>(relay_void2),
            Shape::Bool2 => std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool, Imp>(relay_bool2),
            Shape::Bool3 => std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject) -> Bool, Imp>(relay_bool3),
        }
    }
}

// 넘기는 함수들: 받은 셀렉터(`cmd`)와 인자를 그대로 우리 델리게이트에 보낸다. 넘길 곳이 없으면(있을 수 없지만) AppKit 기본값으로 답한다.

unsafe extern "C-unwind" fn relay_void1(_this: *mut AnyObject, cmd: Sel, a: *mut AnyObject) {
    if let Some(t) = target() {
        // SAFETY: 우리 델리게이트가 `cmd`를 같은 모양으로 구현했다(`adopt`가 확인하고 넣었다)
        unsafe { t.send_message::<_, ()>(cmd, (a,)) }
    }
}

unsafe extern "C-unwind" fn relay_bool1(_this: *mut AnyObject, cmd: Sel, a: *mut AnyObject) -> Bool {
    // SAFETY: 위와 같다
    target().map_or(Bool::NO, |t| unsafe { t.send_message(cmd, (a,)) })
}

unsafe extern "C-unwind" fn relay_reply1(_this: *mut AnyObject, cmd: Sel, a: *mut AnyObject) -> usize {
    // SAFETY: 위와 같다. 넘길 곳이 없으면 AppKit 기본(`NSTerminateNow` = 1)
    target().map_or(1, |t| unsafe { t.send_message(cmd, (a,)) })
}

unsafe extern "C-unwind" fn relay_object1(_this: *mut AnyObject, cmd: Sel, a: *mut AnyObject) -> *mut AnyObject {
    // SAFETY: 위와 같다. 돌려받은 객체(자동 해제 대기)를 그대로 돌려준다(쥐거나 놓지 않는다)
    target().map_or(std::ptr::null_mut(), |t| unsafe { t.send_message(cmd, (a,)) })
}

unsafe extern "C-unwind" fn relay_bool_object_bool(_this: *mut AnyObject, cmd: Sel, a: *mut AnyObject, b: Bool) -> Bool {
    // SAFETY: 위와 같다
    target().map_or(Bool::YES, |t| unsafe { t.send_message(cmd, (a, b)) })
}

unsafe extern "C-unwind" fn relay_void2(_this: *mut AnyObject, cmd: Sel, a: *mut AnyObject, b: *mut AnyObject) {
    if let Some(t) = target() {
        // SAFETY: 위와 같다
        unsafe { t.send_message::<_, ()>(cmd, (a, b)) }
    }
}

unsafe extern "C-unwind" fn relay_bool2(_this: *mut AnyObject, cmd: Sel, a: *mut AnyObject, b: *mut AnyObject) -> Bool {
    // SAFETY: 위와 같다. 넘길 곳이 없으면 받지 않는다(AppKit이 기본대로 처리한다)
    target().map_or(Bool::NO, |t| unsafe { t.send_message(cmd, (a, b)) })
}

unsafe extern "C-unwind" fn relay_bool3(_this: *mut AnyObject, cmd: Sel, a: *mut AnyObject, b: *mut AnyObject, c: *mut AnyObject) -> Bool {
    // SAFETY: 위와 같다
    target().map_or(Bool::NO, |t| unsafe { t.send_message(cmd, (a, b, c)) })
}

/// 시험 전용(`test-switches`): 크로미움이 메뉴 항목을 검사할 때처럼 `[AppController sharedController]`를 불러 앱 델리게이트 자리를 넘긴다. 메인 스레드에서 부른다.
/// 이 상태(실제 사용에서 단축키나 메뉴를 한 번 쓰면 되는 상태)에서도 주소 열기·독 아이콘 등이 우리에게 닿는지 시험 구동기가 확인하려는 것이다.
#[cfg(feature = "test-switches")]
pub fn summon_chrome_app_controller() -> String {
    let Some(cls) = AnyClass::get(c"AppController") else { return "no AppController class in this process".into() };
    // SAFETY: 크로미움이 메뉴 검사에서 부르는 것과 같은 클래스 메서드(인자 없음, 객체를 돌려준다)
    let _: *mut AnyObject = unsafe { msg_send![cls, sharedController] };
    crate::mac::app_delegate_class()
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::encode::Encode;
    use objc2::rc::Retained;
    use objc2::runtime::NSObject;
    use objc2::{ClassType, define_class, sel};

    static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn calls() -> Vec<String> {
        CALLS.lock().unwrap().clone()
    }

    fn note(s: &str) {
        CALLS.lock().unwrap().push(s.to_string());
    }

    define_class!(
        /// 우리 델리게이트 대신 넘겨받는 쪽(받은 것을 적는다). `mac::AppDelegate`와 같은 모양으로 구현한다.
        #[unsafe(super(NSObject))]
        struct RelayOurs;

        impl RelayOurs {
            #[unsafe(method(application:openURLs:))]
            fn open_urls(&self, _sender: *mut AnyObject, urls: *mut AnyObject) {
                note(&format!("ours: openURLs {}", !urls.is_null()));
            }
            #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
            fn reopen(&self, _sender: *mut AnyObject, visible: Bool) -> Bool {
                note(&format!("ours: reopen visible={}", visible.as_bool()));
                Bool::new(!visible.as_bool())
            }
            #[unsafe(method(applicationDockMenu:))]
            fn dock_menu(&self, _sender: *mut AnyObject) -> *mut AnyObject {
                note("ours: dock menu");
                self as *const Self as *mut AnyObject
            }
            #[unsafe(method(applicationShouldTerminate:))]
            fn should_terminate(&self, _sender: *mut AnyObject) -> usize {
                note("ours: should terminate");
                // NSTerminateCancel: 기본값(1)이 아닌 답이 그대로 돌아가는지 본다
                0
            }
            #[unsafe(method(applicationDidBecomeActive:))]
            fn became_active(&self, _n: *mut AnyObject) {
                note("ours: active");
            }
            #[unsafe(method(applicationDidResignActive:))]
            fn resigned_active(&self, _n: *mut AnyObject) {
                note("ours: inactive");
            }
            #[unsafe(method(applicationSupportsSecureRestorableState:))]
            fn secure_state(&self, _app: *mut AnyObject) -> Bool {
                note("ours: secure state");
                Bool::YES
            }
            #[unsafe(method(application:willContinueUserActivityWithType:))]
            fn will_continue(&self, _app: *mut AnyObject, _kind: *mut AnyObject) -> Bool {
                note("ours: will continue handoff");
                Bool::YES
            }
            #[unsafe(method(application:continueUserActivity:restorationHandler:))]
            fn continue_activity(&self, _app: *mut AnyObject, activity: *mut AnyObject, _handler: *mut AnyObject) -> Bool {
                note(&format!("ours: handoff {}", !activity.is_null()));
                Bool::YES
            }
            #[unsafe(method(validateUserInterfaceItem:))]
            fn validate(&self, _item: *mut AnyObject) -> Bool {
                note("ours: validate");
                Bool::YES
            }
            #[unsafe(method(commandDispatch:))]
            fn command(&self, _sender: *mut AnyObject) {
                note("ours: command");
            }
        }
    );

    define_class!(
        /// 크로미움의 `AppController`를 흉내 낸다: 주소를 받으면 삼키고(시작이 끝나지 않았다며 줄에 쌓는다), 자기 일에 쓰는 메서드가 있다.
        #[unsafe(super(NSObject))]
        struct FakeChromeController;

        impl FakeChromeController {
            #[unsafe(method(application:openURLs:))]
            fn open_urls(&self, _sender: *mut AnyObject, _urls: *mut AnyObject) {
                note("chrome: queued the urls until startup completes");
            }
            #[unsafe(method(applicationDockMenu:))]
            fn dock_menu(&self, _sender: *mut AnyObject) -> *mut AnyObject {
                note("chrome: dock menu");
                std::ptr::null_mut()
            }
            #[unsafe(method(keyWindowIsModal))]
            fn key_window_is_modal(&self) -> Bool {
                note("chrome: keyWindowIsModal");
                Bool::NO
            }
            /// 크로미움이 스스로 끝낼 때 보내는 알림의 정리. 넘기지 않는다(크로미움 것이 받는다).
            #[unsafe(method(applicationWillTerminate:))]
            fn will_terminate(&self, _n: *mut AnyObject) {
                note("chrome: teardown");
            }
            #[unsafe(method(application:continueUserActivity:restorationHandler:))]
            fn continue_activity(&self, _app: *mut AnyObject, _activity: *mut AnyObject, _handler: *mut AnyObject) -> Bool {
                note("chrome: queued the handoff until startup completes");
                Bool::YES
            }
        }
    );

    /// 크로미움 델리게이트가 자리를 차지하면(바꾸기 전) 주소는 그것이 삼키고 우리에게 오지 않는다. 바꾼 뒤에는 모든 앱 델리게이트 메서드가 우리에게 오고
    /// 답도 그대로 돌아가며, 크롬이 자기 일에 쓰는 메서드는 그대로다. 우리 델리게이트로 돌아올 때는 아무것도 바꾸지 않는다.
    #[test]
    fn a_foreign_app_delegate_relays_every_app_delegate_call_to_ours() {
        let ours: Retained<RelayOurs> = unsafe { msg_send![RelayOurs::class(), new] };
        let chrome: Retained<FakeChromeController> = unsafe { msg_send![FakeChromeController::class(), new] };
        let nothing: *mut AnyObject = std::ptr::null_mut();
        let urls: Retained<NSObject> = NSObject::new();
        let urls_ptr = Retained::as_ptr(&urls) as *mut AnyObject;

        // 바꾸기 전: 크롬이 삼킨다(이 버그)
        let _: () = unsafe { msg_send![&*chrome, application: nothing, openURLs: urls_ptr] };
        let responds: Bool = unsafe { msg_send![&*chrome, respondsToSelector: sel!(applicationDidBecomeActive:)] };
        assert_eq!(calls(), vec!["chrome: queued the urls until startup completes"]);
        assert!(!responds.as_bool(), "before the relay AppKit would not even register it for the became-active notification");
        CALLS.lock().unwrap().clear();

        set_target(&ours);
        // 우리 델리게이트를 넣을 때는 바꾸지 않는다
        assert_eq!(before_delegate_change(&ours), 0);
        assert_eq!(before_delegate_change(&chrome), RELAYED.len());
        assert_eq!(before_delegate_change(&chrome), RELAYED.len(), "doing it again changes nothing");

        // 다른 앱이 보낸 주소·Finder에서 연 문서
        let _: () = unsafe { msg_send![&*chrome, application: nothing, openURLs: urls_ptr] };
        // 창이 없을 때 독 아이콘 클릭, 독 메뉴
        let reopen: Bool = unsafe { msg_send![&*chrome, applicationShouldHandleReopen: nothing, hasVisibleWindows: Bool::NO] };
        let menu: *mut AnyObject = unsafe { msg_send![&*chrome, applicationDockMenu: nothing] };
        // 로그아웃·시스템 종료
        let reply: usize = unsafe { msg_send![&*chrome, applicationShouldTerminate: nothing] };
        // 앱이 앞으로 옴·물러남(뒤에 둔 탭 동결)
        let _: () = unsafe { msg_send![&*chrome, applicationDidBecomeActive: nothing] };
        let _: () = unsafe { msg_send![&*chrome, applicationDidResignActive: nothing] };
        let secure: Bool = unsafe { msg_send![&*chrome, applicationSupportsSecureRestorableState: nothing] };
        // Handoff
        let will: Bool = unsafe { msg_send![&*chrome, application: nothing, willContinueUserActivityWithType: urls_ptr] };
        let handed: Bool = unsafe { msg_send![&*chrome, application: nothing, continueUserActivity: urls_ptr, restorationHandler: nothing] };
        // 창이 없거나 저장·열기 패널이 키 창일 때의 크롬 메뉴 명령(복사·붙여넣기 포함)
        let valid: Bool = unsafe { msg_send![&*chrome, validateUserInterfaceItem: nothing] };
        let _: () = unsafe { msg_send![&*chrome, commandDispatch: nothing] };
        // 크롬이 자기 일에 쓰는 메서드는 그대로
        let modal: Bool = unsafe { msg_send![&*chrome, keyWindowIsModal] };
        let responds: Bool = unsafe { msg_send![&*chrome, respondsToSelector: sel!(applicationDidBecomeActive:)] };

        assert_eq!(
            calls(),
            vec![
                "ours: openURLs true",
                "ours: reopen visible=false",
                "ours: dock menu",
                "ours: should terminate",
                "ours: active",
                "ours: inactive",
                "ours: secure state",
                "ours: will continue handoff",
                "ours: handoff true",
                "ours: validate",
                "ours: command",
                "chrome: keyWindowIsModal",
            ]
        );
        assert!(reopen.as_bool(), "our answer comes back");
        assert_eq!(menu, Retained::as_ptr(&ours) as *mut AnyObject, "our dock menu comes back");
        assert_eq!(reply, 0, "our terminate reply comes back");
        assert!(secure.as_bool() && will.as_bool() && handed.as_bool());
        assert!(valid.as_bool() && !modal.as_bool());
        assert!(responds.as_bool(), "AppKit now registers it for the became-active notification");

        // 크로미움이 스스로 끝낼 때의 정리는 크로미움 것 그대로다
        CALLS.lock().unwrap().clear();
        let _: () = unsafe { msg_send![&*chrome, applicationWillTerminate: nothing] };
        assert_eq!(calls(), vec!["chrome: teardown"]);
        // 크롬 클래스의 상위(`NSObject`)는 그대로다
        let plain = NSObject::new();
        let plain_responds: Bool = unsafe { msg_send![&*plain, respondsToSelector: sel!(application:openURLs:)] };
        assert!(!plain_responds.as_bool());
    }

    /// 뿌리 클래스는 바꾸지 않는다(모든 객체가 같이 바뀐다).
    #[test]
    fn root_classes_are_never_changed() {
        let ours: Retained<RelayOurs> = unsafe { msg_send![RelayOurs::class(), new] };
        assert_eq!(adopt(NSObject::class(), &ours), 0);
        assert_eq!(adopt(RelayOurs::class(), &ours), 0, "our own class would relay to itself");
    }

    fn expected(shape: Shape) -> (String, Vec<String>) {
        let id = <*mut AnyObject as Encode>::ENCODING.to_string();
        let b = <Bool as Encode>::ENCODING.to_string();
        let v = <() as objc2::encode::EncodeReturn>::ENCODING_RETURN.to_string();
        match shape {
            Shape::Void1 => (v, vec![id]),
            Shape::Bool1 => (b, vec![id]),
            Shape::Reply1 => (<usize as Encode>::ENCODING.to_string(), vec![id]),
            Shape::Object1 => (id.clone(), vec![id]),
            Shape::BoolObjectBool => (b.clone(), vec![id, b]),
            Shape::Void2 => (v, vec![id.clone(), id]),
            Shape::Bool2 => (b, vec![id.clone(), id]),
            Shape::Bool3 => (b, vec![id.clone(), id.clone(), id]),
        }
    }

    /// 실제 우리 델리게이트(`mac::AppDelegate`)가 넘기는 메서드를 모두 그 모양대로 구현했다. 그리고 우리 델리게이트의 메서드는 모두 넘기거나(앱 델리게이트 메서드)
    /// 대상을 우리 델리게이트로 정한 메뉴 항목의 것이다: 새로 더한 앱 델리게이트 메서드를 여기 넣지 않으면 이 시험이 실패한다.
    #[test]
    fn our_app_delegate_implements_every_relayed_method_and_relays_every_delegate_method() {
        let cls = crate::mac::AppDelegate::class();
        for &(name, shape) in RELAYED {
            let m = cls.instance_method(Sel::register(name)).unwrap_or_else(|| panic!("AppDelegate does not implement {name:?}"));
            let (ret, args) = expected(shape);
            assert_eq!(m.return_type().to_string_lossy(), ret, "{name:?} return type");
            assert_eq!(m.arguments_count(), args.len() + 2, "{name:?} argument count");
            for (i, a) in args.iter().enumerate() {
                assert_eq!(m.argument_type(i + 2).unwrap().to_string_lossy(), *a, "{name:?} argument {i}");
            }
        }
        // 대상을 우리 델리게이트로 정해 둔 메뉴 항목·시작 때 한 번 부르는 메서드(넘기지 않아도 우리에게 온다)
        let own_target = [
            "createApplication:",
            "openArchive:",
            "openDevices:",
            "togglePrevious:",
            "restorePreviousSession:",
            "reopenClosedTab:",
            "savePage:",
            "toggleKeepTab:",
            "toggleKeepSite:",
            "openAbout:",
            "openSettings:",
            "openWipeConfirm:",
            "dockNewWindow:",
            "dockNewIncognitoWindow:",
        ];
        let relayed: Vec<&str> = RELAYED.iter().map(|(n, _)| n.to_str().unwrap()).collect();
        for m in cls.instance_methods().iter() {
            let name = m.name().name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "dealloc" {
                continue;
            }
            assert!(relayed.contains(&name.as_str()) || own_target.contains(&name.as_str()), "{name}: relay it (RELAYED) or give its menu item an explicit target");
        }
    }
}
