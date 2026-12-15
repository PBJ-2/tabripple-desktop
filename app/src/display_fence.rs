//! 시험 전용 화면 울타리(`TABRIPPLE_TEST_DISPLAY=<CGDirectDisplayID>`, 시험 포트가 있을 때만). **`test-switches` 기능으로 만든 빌드에만 있다**
//! (판단 규칙 `decide`만 단위 시험에서도 컴파일된다). 시험 구동기가 Agent Screen 가상 디스플레이에서 앱을 돌릴 때 그 디스플레이 번호를 넘긴다.
//!
//! 왜: 구동기는 첫 창만 `--window-position`으로 가상 디스플레이에 띄울 수 있고, 그 뒤에 창이 움직이는 길은 앱 밖에서 막을 수 없었다.
//! - 디스플레이 배치가 바뀌면(다른 세션이 가상 디스플레이를 만들거나 닫을 때, 사용자 모니터가 잠들거나 깰 때) macOS가 창을 다른 디스플레이로 옮긴다.
//!   2026-11-19 실행에서 1280×860 창이 주 디스플레이의 한가운데(320, 110)에 네 번 나타났다. 크로미움은 브라우저 창마다 명령줄 위치를 적용하므로
//!   (`browser_window_state.cc`의 `GetSavedWindowBoundsAndShowState`) 그 자리는 크로미움이 정한 것이 아니다.
//! - 앱 자신도 절대 좌표로 창을 옮긴다: 세션 복원의 창 자리(`core/src/bounds.rs`의 `place_window`, 지난 실행 때의 배치에서 적은 좌표),
//!   에이전트 작업 창(`agent.rs`의 `reference_bounds` + 30), CDP `Browser.setWindowBounds`·`Target.createTarget`의 `left`·`top`.
//! - 구동기의 감시(40ms마다 창 목록)는 창이 사용자 화면에 이미 나타난 뒤에야 알고 앱을 끝낸다.
//!
//! 그래서 앱 안에서 막는다. 창이 사용자 디스플레이(울타리 화면이 아닌 화면)에 걸치는 자리로 가거나 그런 자리에서 앞으로 나오려 하면:
//! - 울타리 화면이 연결되어 있으면 창을 그 화면 안으로 옮긴다(크기가 크면 줄인다).
//! - 울타리 화면을 찾지 못하면(배치가 바뀌는 중, 디스플레이가 닫힘) 창을 투명하게 하고 마우스 이벤트를 받지 않게 한다(가린다). 울타리 안으로 돌아오면 원래 투명도로 되돌린다.
//!
//! 막는 길: `NSWindow`의 `setFrame:display:`·`setFrame:display:animate:`·`setFrameOrigin:`·`setFrameTopLeftPoint:`(창을 옮기기 전에),
//! `orderWindow:relativeTo:`·`orderFrontRegardless`(창이 보이기 전에), 그리고 AppKit 밖(창 서버)에서 옮긴 경우는 `NSWindowDidMove`·`NSWindowDidChangeScreen`·
//! `NSWindowDidDeminiaturize`·`NSApplicationDidChangeScreenParameters` 알림에서 곧바로 되돌린다(이 경우만 옮겨진 뒤에 안다).
//! 어느 화면에도 걸치지 않는 창(화면 밖에 둔 창)과 울타리 안의 창은 그대로 둔다.

/// 전역 화면 좌표(코코아: 주 화면 왼쪽 아래가 원점, 위로 +)의 사각형.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Frame {
    fn overlaps(&self, o: &Frame) -> bool {
        self.x < o.x + o.w && o.x < self.x + self.w && self.y < o.y + o.h && o.y < self.y + self.h
    }
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    /// 사용자 디스플레이에 걸치지 않는다: 그대로 둔다(가려 둔 창이면 다시 보이게 한다).
    Keep,
    /// 울타리 화면 안의 이 자리로 옮긴다.
    Move(Frame),
    /// 울타리 화면이 없거나 옮겨도 사용자 디스플레이에 걸친다: 가린다.
    Veil,
}

/// 창이 `frame`으로 가려 할 때 할 일. `fence`는 울타리 화면(없으면 None), `others`는 나머지 화면들(사용자 디스플레이).
pub fn decide(frame: Frame, fence: Option<Frame>, others: &[Frame]) -> Decision {
    let on_user = |f: &Frame| others.iter().any(|o| f.overlaps(o));
    if !on_user(&frame) {
        return Decision::Keep;
    }
    let Some(fence) = fence else { return Decision::Veil };
    let w = frame.w.min(fence.w);
    let h = frame.h.min(fence.h);
    let moved = Frame { x: frame.x.clamp(fence.x, fence.x + fence.w - w), y: frame.y.clamp(fence.y, fence.y + fence.h - h), w, h };
    // 울타리 화면이 사용자 화면과 겹치면(화면 미러링) 옮겨도 보인다
    if on_user(&moved) { Decision::Veil } else { Decision::Move(moved) }
}

#[cfg(feature = "test-switches")]
pub use hooks::install;

#[cfg(feature = "test-switches")]
mod hooks {
    use super::{Decision, Frame, decide};
    use block2::RcBlock;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
    use objc2::{class, msg_send, sel};
    use objc2_foundation::{NSPoint, NSRect, NSSize, ns_string};
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

    unsafe extern "C" {
        fn class_getInstanceMethod(cls: *const AnyClass, name: Sel) -> *mut c_void;
        fn method_setImplementation(method: *mut c_void, imp: *const c_void) -> *const c_void;
    }

    static DISPLAY: AtomicU32 = AtomicU32::new(0);
    static ORIG_SET_FRAME: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static ORIG_SET_FRAME_ANIMATE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static ORIG_SET_ORIGIN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static ORIG_SET_TOP_LEFT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static ORIG_ORDER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static ORIG_ORDER_FRONT_REGARDLESS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static ORIG_SET_ALPHA: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    /// 가려 둔 창: (창 객체 주소, 창 번호, 앱이 원한 투명도, 원래 마우스 무시 여부). 주소만으로 가리면 같은 주소에 새로 만든 창을 오해할 수 있어 창 번호도 본다.
    struct Veiled {
        ptr: usize,
        number: isize,
        alpha: f64,
        ignores: bool,
    }
    static VEILED: Mutex<Vec<Veiled>> = Mutex::new(Vec::new());

    fn rect(f: Frame) -> NSRect {
        NSRect::new(NSPoint::new(f.x, f.y), NSSize::new(f.w, f.h))
    }

    fn frame(r: NSRect) -> Frame {
        Frame { x: r.origin.x, y: r.origin.y, w: r.size.width, h: r.size.height }
    }

    /// 지금 연결된 화면들을 (울타리 화면, 나머지)로 가른다(코코아 좌표).
    fn screens() -> (Option<Frame>, Vec<Frame>) {
        let want = DISPLAY.load(Ordering::SeqCst);
        let (mut fence, mut others) = (None, Vec::new());
        // SAFETY: AppKit·Foundation의 표준 조회 메시지만 쓴다. 메인 스레드(창 메서드·알림 안)에서 부른다.
        unsafe {
            let list: *mut AnyObject = msg_send![class!(NSScreen), screens];
            if list.is_null() {
                return (None, others);
            }
            let n: usize = msg_send![list, count];
            for i in 0..n {
                let screen: *mut AnyObject = msg_send![list, objectAtIndex: i];
                let f: NSRect = msg_send![screen, frame];
                let desc: *mut AnyObject = msg_send![screen, deviceDescription];
                let num: *mut AnyObject = if desc.is_null() { std::ptr::null_mut() } else { msg_send![desc, objectForKey: ns_string!("NSScreenNumber")] };
                let id: u32 = if num.is_null() { 0 } else { msg_send![num, unsignedIntValue] };
                if id == want && fence.is_none() {
                    fence = Some(frame(f));
                } else {
                    others.push(frame(f));
                }
            }
        }
        (fence, others)
    }

    fn number(window: *mut AnyObject) -> isize {
        // SAFETY: 살아 있는 창에 보내는 조회 메시지다.
        unsafe { msg_send![window, windowNumber] }
    }

    fn set_alpha_raw(window: *mut AnyObject, alpha: f64) {
        // SAFETY: 원래 구현은 `-[NSWindow setAlphaValue:]`의 서명이다(설치 전에는 부르지 않는다).
        unsafe {
            let orig: unsafe extern "C" fn(*mut AnyObject, Sel, f64) = std::mem::transmute(ORIG_SET_ALPHA.load(Ordering::SeqCst));
            orig(window, sel!(setAlphaValue:), alpha);
        }
    }

    fn veil(window: *mut AnyObject, why: &str) {
        let mut v = VEILED.lock().unwrap();
        let num = number(window);
        if v.iter().any(|e| e.ptr == window as usize && e.number == num) {
            return;
        }
        // SAFETY: 살아 있는 창에 보내는 표준 메시지다.
        let (alpha, ignores): (f64, Bool) = unsafe { (msg_send![window, alphaValue], msg_send![window, ignoresMouseEvents]) };
        v.push(Veiled { ptr: window as usize, number: num, alpha, ignores: ignores.as_bool() });
        drop(v);
        set_alpha_raw(window, 0.0);
        // SAFETY: 위와 같다.
        let _: () = unsafe { msg_send![window, setIgnoresMouseEvents: true] };
        tabripple_core::trace::log(format!("test display fence: window {num} hidden ({why})"));
    }

    fn unveil(window: *mut AnyObject) {
        let num = number(window);
        let found = {
            let mut v = VEILED.lock().unwrap();
            let i = v.iter().position(|e| e.ptr == window as usize && e.number == num);
            i.map(|i| v.remove(i))
        };
        if let Some(e) = found {
            set_alpha_raw(window, e.alpha);
            // SAFETY: 살아 있는 창에 보내는 표준 메시지다.
            let _: () = unsafe { msg_send![window, setIgnoresMouseEvents: e.ignores] };
            tabripple_core::trace::log(format!("test display fence: window {num} shown again on the test display"));
        }
    }

    /// 창이 `want`로 가려 한다: 갈 자리(옮겨야 하면 울타리 안의 자리)를 돌려주고, 가려야 하면 가린다.
    fn fenced(window: *mut AnyObject, want: NSRect) -> NSRect {
        let (fence, others) = screens();
        match decide(frame(want), fence, &others) {
            Decision::Keep => {
                unveil(window);
                want
            }
            Decision::Move(to) => {
                unveil(window);
                tabripple_core::trace::log(format!("test display fence: window {} kept on the test display ({:?} -> {to:?})", number(window), frame(want)));
                rect(to)
            }
            Decision::Veil => {
                veil(window, if fence.is_none() { "the test display is not connected" } else { "the test display overlaps a user display" });
                want
            }
        }
    }

    /// 지금 자리를 다시 본다(창이 보이려 할 때, 창 서버가 창을 옮긴 뒤).
    fn enforce(window: *mut AnyObject) {
        if window.is_null() {
            return;
        }
        // SAFETY: 살아 있는 창에 보내는 표준 메시지다. `setFrame:display:`는 아래에서 바꿔 끼운 구현으로 간다(울타리를 한 번 더 거쳐도 같은 자리다).
        unsafe {
            let now: NSRect = msg_send![window, frame];
            let to = fenced(window, now);
            if frame(to) != frame(now) {
                let _: () = msg_send![window, setFrame: to, display: true];
            }
        }
    }

    unsafe extern "C" fn set_frame(this: *mut AnyObject, cmd: Sel, want: NSRect, display: Bool) {
        let to = fenced(this, want);
        let orig: unsafe extern "C" fn(*mut AnyObject, Sel, NSRect, Bool) = unsafe { std::mem::transmute(ORIG_SET_FRAME.load(Ordering::SeqCst)) };
        unsafe { orig(this, cmd, to, display) }
    }

    unsafe extern "C" fn set_frame_animate(this: *mut AnyObject, cmd: Sel, want: NSRect, display: Bool, animate: Bool) {
        let to = fenced(this, want);
        let orig: unsafe extern "C" fn(*mut AnyObject, Sel, NSRect, Bool, Bool) = unsafe { std::mem::transmute(ORIG_SET_FRAME_ANIMATE.load(Ordering::SeqCst)) };
        unsafe { orig(this, cmd, to, display, animate) }
    }

    /// 자리만 바꾸는 길: 울타리가 크기까지 줄여야 하면 `setFrame:display:`로 한 번에 옮긴다.
    unsafe extern "C" fn set_frame_origin(this: *mut AnyObject, cmd: Sel, origin: NSPoint) {
        let now: NSRect = unsafe { msg_send![this, frame] };
        let want = NSRect::new(origin, now.size);
        let to = fenced(this, want);
        if to.size != now.size {
            let _: () = unsafe { msg_send![this, setFrame: to, display: true] };
            return;
        }
        let orig: unsafe extern "C" fn(*mut AnyObject, Sel, NSPoint) = unsafe { std::mem::transmute(ORIG_SET_ORIGIN.load(Ordering::SeqCst)) };
        unsafe { orig(this, cmd, to.origin) }
    }

    /// 왼쪽 위 꼭짓점(코코아 좌표: 창의 윗변)으로 옮기는 길.
    unsafe extern "C" fn set_frame_top_left(this: *mut AnyObject, cmd: Sel, top_left: NSPoint) {
        let now: NSRect = unsafe { msg_send![this, frame] };
        let want = NSRect::new(NSPoint::new(top_left.x, top_left.y - now.size.height), now.size);
        let to = fenced(this, want);
        if to.size != now.size {
            let _: () = unsafe { msg_send![this, setFrame: to, display: true] };
            return;
        }
        let orig: unsafe extern "C" fn(*mut AnyObject, Sel, NSPoint) = unsafe { std::mem::transmute(ORIG_SET_TOP_LEFT.load(Ordering::SeqCst)) };
        unsafe { orig(this, cmd, NSPoint::new(to.origin.x, to.origin.y + to.size.height)) }
    }

    /// 창을 순서에 넣는 길(`orderFront:`·`makeKeyAndOrderFront:`·`orderBack:` 등이 이리로 온다). 빼는 것(`NSWindowOut` = 0)은 그대로 둔다.
    unsafe extern "C" fn order_window(this: *mut AnyObject, cmd: Sel, place: isize, other: isize) {
        if place != 0 {
            enforce(this);
        }
        let orig: unsafe extern "C" fn(*mut AnyObject, Sel, isize, isize) = unsafe { std::mem::transmute(ORIG_ORDER.load(Ordering::SeqCst)) };
        unsafe { orig(this, cmd, place, other) }
    }

    unsafe extern "C" fn order_front_regardless(this: *mut AnyObject, cmd: Sel) {
        enforce(this);
        let orig: unsafe extern "C" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(ORIG_ORDER_FRONT_REGARDLESS.load(Ordering::SeqCst)) };
        unsafe { orig(this, cmd) }
    }

    /// 가려 둔 창은 앱이 투명도를 바꿔도 0으로 두고 원한 값만 적어 둔다(크로미움이 창을 띄울 때 투명도를 올린다).
    unsafe extern "C" fn set_alpha(this: *mut AnyObject, cmd: Sel, alpha: f64) {
        let num = number(this);
        let held = {
            let mut v = VEILED.lock().unwrap();
            match v.iter_mut().find(|e| e.ptr == this as usize && e.number == num) {
                Some(e) => {
                    e.alpha = alpha;
                    true
                }
                None => false,
            }
        };
        let orig: unsafe extern "C" fn(*mut AnyObject, Sel, f64) = unsafe { std::mem::transmute(ORIG_SET_ALPHA.load(Ordering::SeqCst)) };
        unsafe { orig(this, cmd, if held { 0.0 } else { alpha }) }
    }

    /// `cls`의 `sel` 구현을 `new`로 바꾸고 원래 구현을 `slot`에 적어 둔다.
    ///
    /// # Safety
    /// `new`는 `sel`의 원래 서명과 같은 C 함수여야 한다.
    unsafe fn replace(cls: &AnyClass, sel: Sel, new: *const c_void, slot: &AtomicPtr<c_void>) {
        let method = unsafe { class_getInstanceMethod(cls, sel) };
        assert!(!method.is_null(), "NSWindow has no {sel:?}");
        let old = unsafe { method_setImplementation(method, new) };
        slot.store(old as *mut c_void, Ordering::SeqCst);
    }

    /// 앱이 `TABRIPPLE_TEST_DISPLAY`로 떴을 때만 부른다. NSApplication이 만들어진 뒤, 창이 하나라도 만들어지기 전에(CEF 초기화 전에) 메인 스레드에서 한 번.
    pub fn install(display: u32) {
        DISPLAY.store(display, Ordering::SeqCst);
        // SAFETY: 아래 교체 함수들은 각각 바꾸는 메서드와 같은 서명이다(AppKit 헤더 기준). 알림 블록은 알림 센터가 복사해 둔다.
        unsafe {
            let window = class!(NSWindow);
            replace(window, sel!(setAlphaValue:), set_alpha as *const c_void, &ORIG_SET_ALPHA);
            replace(window, sel!(setFrame:display:), set_frame as *const c_void, &ORIG_SET_FRAME);
            replace(window, sel!(setFrame:display:animate:), set_frame_animate as *const c_void, &ORIG_SET_FRAME_ANIMATE);
            replace(window, sel!(setFrameOrigin:), set_frame_origin as *const c_void, &ORIG_SET_ORIGIN);
            replace(window, sel!(setFrameTopLeftPoint:), set_frame_top_left as *const c_void, &ORIG_SET_TOP_LEFT);
            replace(window, sel!(orderWindow:relativeTo:), order_window as *const c_void, &ORIG_ORDER);
            replace(window, sel!(orderFrontRegardless), order_front_regardless as *const c_void, &ORIG_ORDER_FRONT_REGARDLESS);

            let center: *mut AnyObject = msg_send![class!(NSNotificationCenter), defaultCenter];
            // 창 하나가 옮겨졌다(창 서버가 옮긴 경우 포함): 보이는 창이면 다시 본다
            let one = RcBlock::new(|note: *mut AnyObject| {
                let window: *mut AnyObject = msg_send![note, object];
                if !window.is_null() {
                    let visible: Bool = msg_send![window, isVisible];
                    if visible.as_bool() {
                        enforce(window);
                    }
                }
            });
            for name in [ns_string!("NSWindowDidMoveNotification"), ns_string!("NSWindowDidChangeScreenNotification"), ns_string!("NSWindowDidDeminiaturizeNotification")] {
                let _: *mut AnyObject = msg_send![center, addObserverForName: name, object: std::ptr::null_mut::<AnyObject>(), queue: std::ptr::null_mut::<AnyObject>(), usingBlock: &*one];
            }
            // 화면 배치가 바뀌었다: 이 앱의 보이는 창을 모두 다시 본다(울타리 화면이 사라졌으면 가리고, 돌아왔으면 그 안으로 옮긴다)
            let all = RcBlock::new(|_note: *mut AnyObject| {
                let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
                let windows: *mut AnyObject = msg_send![app, windows];
                if windows.is_null() {
                    return;
                }
                let n: usize = msg_send![windows, count];
                for i in 0..n {
                    let window: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                    let visible: Bool = msg_send![window, isVisible];
                    if visible.as_bool() {
                        enforce(window);
                    }
                }
            });
            let _: *mut AnyObject = msg_send![
                center,
                addObserverForName: ns_string!("NSApplicationDidChangeScreenParametersNotification"),
                object: std::ptr::null_mut::<AnyObject>(),
                queue: std::ptr::null_mut::<AnyObject>(),
                usingBlock: &*all
            ];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 사용자 디스플레이 둘(주 화면 1920×1080, 오른쪽 1920×1080)과 그 오른쪽 위의 가상 디스플레이 1600×1000(코코아 좌표: 위로 +).
    const MAIN: Frame = Frame { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
    const SIDE: Frame = Frame { x: 1920.0, y: 0.0, w: 1920.0, h: 1080.0 };
    const FENCE: Frame = Frame { x: 3840.0, y: 1080.0, w: 1600.0, h: 1000.0 };

    fn f(x: f64, y: f64, w: f64, h: f64) -> Frame {
        Frame { x, y, w, h }
    }

    #[test]
    fn a_window_on_the_test_display_stays() {
        assert_eq!(decide(f(3870.0, 1110.0, 1280.0, 860.0), Some(FENCE), &[MAIN, SIDE]), Decision::Keep);
    }

    #[test]
    fn a_window_off_every_display_stays_where_it_is() {
        // 화면 밖에 둔 창은 아무에게도 보이지 않는다(일부러 숨겨 둔 창을 끌어오지 않는다)
        assert_eq!(decide(f(-20000.0, -20000.0, 800.0, 600.0), Some(FENCE), &[MAIN, SIDE]), Decision::Keep);
        assert_eq!(decide(f(-20000.0, -20000.0, 800.0, 600.0), None, &[MAIN]), Decision::Keep);
    }

    #[test]
    fn a_window_moved_onto_a_user_display_goes_back_onto_the_test_display() {
        // 2026-11-19에 실제로 나타난 자리: 주 화면 한가운데의 1280×860 창
        assert_eq!(decide(f(320.0, 110.0, 1280.0, 860.0), Some(FENCE), &[MAIN, SIDE]), Decision::Move(f(3840.0, 1080.0, 1280.0, 860.0)));
        // 가상 디스플레이에서 오른쪽 사용자 화면으로 반쯤 걸친 창은 가상 디스플레이 안으로 밀려 들어온다
        let straddle = decide(f(3500.0, 900.0, 800.0, 400.0), Some(FENCE), &[MAIN, SIDE]);
        assert_eq!(straddle, Decision::Move(f(3840.0, 1080.0, 800.0, 400.0)));
        // 울타리보다 큰 창은 줄여서 넣는다
        assert_eq!(decide(f(10.0, 10.0, 2400.0, 1400.0), Some(FENCE), &[MAIN]), Decision::Move(FENCE));
    }

    #[test]
    fn without_the_test_display_a_window_on_a_user_display_is_hidden() {
        assert_eq!(decide(f(320.0, 110.0, 1280.0, 860.0), None, &[MAIN, SIDE]), Decision::Veil);
    }

    #[test]
    fn a_mirrored_test_display_hides_the_window() {
        // 가상 디스플레이가 주 화면을 미러링하면(같은 자리) 그 안으로 옮겨도 사용자에게 보인다
        assert_eq!(decide(f(30.0, 30.0, 800.0, 600.0), Some(MAIN), &[MAIN]), Decision::Veil);
    }

    #[test]
    fn with_no_user_display_nothing_changes() {
        // 사용자 모니터가 꺼져 가상 디스플레이만 남았다(가상 디스플레이가 주 화면이 된다)
        assert_eq!(decide(f(30.0, 30.0, 1280.0, 860.0), Some(f(0.0, 0.0, 1600.0, 1000.0)), &[]), Decision::Keep);
    }
}
