//! 시험 전용 "보이지 않는 모드"(`TABRIPPLE_HIDDEN=1`). 자동 시험이 사용자의 화면을 가리거나 포커스를 빼앗지 않게 한다.
//! 환경 변수가 없으면 아무것도 하지 않는다(앱 동작이 달라지지 않는다).
//!
//! 켜면 이 프로세스의 AppKit 호출 몇 개를 바꿔 끼운다(Objective-C 런타임의 메서드 구현 교체).
//! - `NSWindow`: 만들어지는 순간(`initWithContentRect:styleMask:backing:defer:screen:`)부터 투명도 0, 마우스 이벤트 무시.
//!   `setAlphaValue:`는 무엇이 들어와도 0으로 만든다(크롬이 창을 띄울 때 투명도를 0에서 1로 올리는 애니메이션을 못 쓰게).
//!   창은 순서만 평소처럼 앞으로 오므로 크로미움은 창이 보이는 것으로 알고 계속 그린다(화면에는 아무것도 나타나지 않는다).
//! - `NSApplication`: 활성화 정책을 `Accessory`로 고정하고(Dock·메뉴 막대에 나타나지 않는다), `activateIgnoringOtherApps:`는 아무것도 하지 않는다.
//! - `NSRunningApplication`: `activateWithOptions:`와 `activate`는 아무것도 하지 않는다(크롬이 이 길로 앞으로 나오려는 경우).
//!
//! 활성화를 막는 부분만 따로 `block_activation`이다(가상 화면 시험 `focus_sim.rs`가 쓴다).
//!
//! 아직 실제 앱에서 확인하지 못했다(이 모드를 켜고 `CGWindowListCopyWindowInfo`의 `kCGWindowIsOnscreen`·`kCGWindowAlpha`와
//! `NSWorkspace.frontmostApplication`을 실행 내내 지켜보는 시험이 필요하다).

use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::NSRect;
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

unsafe extern "C" {
    fn class_getInstanceMethod(cls: *const AnyClass, name: Sel) -> *mut c_void;
    fn method_setImplementation(method: *mut c_void, imp: *const c_void) -> *const c_void;
}

/// `NSApplicationActivationPolicyAccessory`
const POLICY_ACCESSORY: isize = 1;

static ORIG_WINDOW_INIT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_SET_ALPHA: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_SET_IGNORES_MOUSE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_SET_POLICY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// `cls`의 `sel` 구현을 `new`로 바꾸고 원래 구현을 `slot`에 적어 둔다. 없는 메서드면 false.
///
/// # Safety
/// `new`는 `sel`의 원래 서명과 같은 C 함수여야 한다.
unsafe fn replace(cls: &AnyClass, sel: Sel, new: *const c_void, slot: Option<&AtomicPtr<c_void>>) -> bool {
    let method = unsafe { class_getInstanceMethod(cls, sel) };
    if method.is_null() {
        return false;
    }
    let old = unsafe { method_setImplementation(method, new) };
    if let Some(slot) = slot {
        slot.store(old as *mut c_void, Ordering::SeqCst);
    }
    true
}

unsafe extern "C" fn window_init(this: *mut AnyObject, cmd: Sel, rect: NSRect, style: usize, backing: usize, defer: Bool, screen: *mut AnyObject) -> *mut AnyObject {
    // SAFETY: 원래 구현은 같은 서명이다.
    let orig: unsafe extern "C" fn(*mut AnyObject, Sel, NSRect, usize, usize, Bool, *mut AnyObject) -> *mut AnyObject =
        unsafe { std::mem::transmute(ORIG_WINDOW_INIT.load(Ordering::SeqCst)) };
    let window = unsafe { orig(this, cmd, rect, style, backing, defer, screen) };
    if let Some(w) = unsafe { window.as_ref() } {
        // `setAlphaValue:`는 아래에서 교체했으므로 어떤 값이든 0이 된다.
        let _: () = unsafe { msg_send![w, setAlphaValue: 0.0f64] };
        let _: () = unsafe { msg_send![w, setIgnoresMouseEvents: true] };
    }
    window
}

unsafe extern "C" fn window_set_alpha(this: *mut AnyObject, cmd: Sel, _alpha: f64) {
    let orig: unsafe extern "C" fn(*mut AnyObject, Sel, f64) = unsafe { std::mem::transmute(ORIG_SET_ALPHA.load(Ordering::SeqCst)) };
    unsafe { orig(this, cmd, 0.0) };
}

unsafe extern "C" fn window_set_ignores_mouse(this: *mut AnyObject, cmd: Sel, _ignore: Bool) {
    let orig: unsafe extern "C" fn(*mut AnyObject, Sel, Bool) = unsafe { std::mem::transmute(ORIG_SET_IGNORES_MOUSE.load(Ordering::SeqCst)) };
    unsafe { orig(this, cmd, Bool::YES) };
}

unsafe extern "C" fn app_set_policy(this: *mut AnyObject, cmd: Sel, _policy: isize) -> Bool {
    let orig: unsafe extern "C" fn(*mut AnyObject, Sel, isize) -> Bool = unsafe { std::mem::transmute(ORIG_SET_POLICY.load(Ordering::SeqCst)) };
    unsafe { orig(this, cmd, POLICY_ACCESSORY) }
}

// 막은 활성화 호출은 로그에 남긴다: 시험이 "앱을 앞으로 가져오려 했다"를 확인한다(종료 중 이탈 확인 창을 사용자 앞에 가져오는 일, `quit.rs`).
unsafe extern "C" fn activate_ignoring(_this: *mut AnyObject, _cmd: Sel, _flag: Bool) {
    tabripple_core::trace::log("virtual focus: app activation requested (blocked)");
}

unsafe extern "C" fn activate_with_options(_this: *mut AnyObject, _cmd: Sel, _options: usize) -> Bool {
    tabripple_core::trace::log("virtual focus: app activation requested (blocked)");
    Bool::NO
}

unsafe extern "C" fn activate_plain(_this: *mut AnyObject, _cmd: Sel) {
    tabripple_core::trace::log("virtual focus: app activation requested (blocked)");
}

/// 앱이 `TABRIPPLE_HIDDEN=1`로 떴을 때만 부른다. NSApplication이 만들어진 뒤, 창이 하나라도 만들어지기 전에(CEF 초기화 전에) 메인 스레드에서 한 번.
pub fn install() {
    // SAFETY: 아래 교체 함수들은 각각 바꾸는 메서드와 같은 서명이다(AppKit 헤더 기준).
    unsafe {
        let window = class!(NSWindow);
        let app = class!(NSApplication);
        replace(window, sel!(initWithContentRect:styleMask:backing:defer:screen:), window_init as *const c_void, Some(&ORIG_WINDOW_INIT));
        replace(window, sel!(setAlphaValue:), window_set_alpha as *const c_void, Some(&ORIG_SET_ALPHA));
        replace(window, sel!(setIgnoresMouseEvents:), window_set_ignores_mouse as *const c_void, Some(&ORIG_SET_IGNORES_MOUSE));
        replace(app, sel!(setActivationPolicy:), app_set_policy as *const c_void, Some(&ORIG_SET_POLICY));
        // 정책은 지금 바로 한 번 건다(이후 누가 바꾸려 해도 위 교체가 Accessory로 고정한다).
        let ns_app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let _: Bool = msg_send![ns_app, setActivationPolicy: POLICY_ACCESSORY];
    }
    block_activation();
    tabripple_core::trace::log("hidden mode: windows transparent, activation blocked");
}

/// 이 프로세스가 앱을 앞으로 가져오는 길(`NSApplication`·`NSRunningApplication`의 활성화 호출)을 모두 막는다.
/// 창과 메뉴 막대는 평소처럼 두므로 화면에 보이고 메뉴도 손쉬운 사용으로 열 수 있다. 가상 화면 시험(`focus_sim.rs`)과 보이지 않는 모드가 쓴다.
/// 메인 스레드에서 CEF 초기화 전에 한 번.
pub fn block_activation() {
    // SAFETY: 아래 교체 함수들은 각각 바꾸는 메서드와 같은 서명이다(AppKit 헤더 기준).
    unsafe {
        let app = class!(NSApplication);
        let running = class!(NSRunningApplication);
        replace(app, sel!(activateIgnoringOtherApps:), activate_ignoring as *const c_void, None);
        replace(app, sel!(activate), activate_plain as *const c_void, None);
        replace(running, sel!(activateWithOptions:), activate_with_options as *const c_void, None);
        replace(running, sel!(activate), activate_plain as *const c_void, None);
    }
}
