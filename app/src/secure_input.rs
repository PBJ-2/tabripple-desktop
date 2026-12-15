//! 비밀번호 칸이 켠 보안 입력(Secure Event Input)이 키 창이 아닌 창에 남지 않게 한다.
//!
//! 왜: 보안 입력이 켜져 있는 동안 macOS는 다른 앱(Logi Options+ 같은 장치 프로그램, 텍스트 확장 도구)에 키 입력을 보이지 않는다.
//! 크로미움은 웹 페이지의 비밀번호 칸에 포커스가 있으면 `ui::ScopedPasswordInputEnabler`로 보안 입력을 켜는데(`RenderWidgetHostViewMac::SetTextInputActive`),
//! 이 판(CEF 156)은 창이 키 창에서 물러날 때 그것을 끄지 않는다: `OnWindowIsKeyChanged(false)`가 `is_window_key_`를 먼저 거짓으로 바꾼 뒤 `SetActive(false)`를 부르고,
//! `SetActive`는 `HasFocus()`일 때만 `SetTextInputActive(false)`를 부르는데, 기본으로 켜진 `kRWHVMacHasFocusReturnsFalseForNonKeyWindow` 때문에
//! 그 순간 `HasFocus()`는 이미 거짓이다(`render_widget_host_view_mac.mm`의 `SetActive`·`OnWindowIsKeyChanged`·`HasFocus`).
//! 그래서 보안 입력은 그 창이 다시 키 창이 되어 다시 셀 때까지 켜진 채 남는다. 사용자 창은 사용자가 돌아오면 풀리지만, 작업공간 창은 다시 숨으면(`hidden_ws::conceal`)
//! 키 창이 될 수 없어 그 탭이 닫히거나 다른 사이트로 갈 때까지 풀리지 않는다. 직접 조작(로그인 넘겨받기)에서 비밀번호를 친 뒤 조종권을 돌려주는 흐름이 바로 이 경우다.
//! 숨은 창에서도 켜진다: 에이전트가 비밀번호 칸이 포커스된 탭으로 돌아오면 크롬은 보이는 창이라고 보고 그 탭에 포커스를 돌려주고
//! (`BrowserView::OnActiveTabChanged` → `RestoreFocus` → `RenderWidgetHostViewMac::Focus`), 그 길(`is_getting_focus_`)은 키 창이 아니어도 보안 입력을 켠다.
//!
//! 고치는 길: 크로미움 자신의 해제 경로를 쓴다. 크로미움은 웹 콘텐츠가 첫 응답자에서 물러날 때(`resignFirstResponder` → `OnFirstResponderChanged(false)`)
//! 페이지가 아직 포커스를 가진 동안이면 `SetTextInputActive(false)`로 보안 입력을 끈다. 그래서
//! - 창이 키 창에서 물러나기 직전(`resignKeyWindow`, 크로미움이 물러남을 알기 전)에 첫 응답자가 비밀번호 칸에 포커스가 있는 웹 콘텐츠
//!   (또는 비밀번호 칸을 떠났지만 크로미움이 아직 보안 입력을 쥐고 있을 수 있는 웹 콘텐츠, 아래 `LEFT_PASSWORD_KEY`)이고 보안 입력이 켜져 있으면
//!   첫 응답자를 내려놓고(`park`) 그 뷰를 적어 둔다.
//! - 그 창이 다시 키 창이 되기 직전(`becomeKeyWindow`)에 적어 둔 뷰를 첫 응답자로 되돌린다: 그 뒤 크로미움이 키 창이 된 것을 보고 포커스와 보안 입력을 평소처럼 다시 정한다.
//!   사용자는 돌아와서 하던 칸에 그대로 이어 칠 수 있다.
//! - 키 창이 될 수 없는 창(숨긴 작업공간 창)에서 비밀번호 칸에 포커스가 있는 웹 콘텐츠가 첫 응답자가 된 뒤 보안 입력이 켜져 있으면 내려놓는다.
//!   이때 크로미움은 방금 포커스를 준 상태라 끄는 길을 탄다.
//!
//! 보안 입력을 직접 끄지(`DisableSecureEventInput`) 않는다. 시스템의 켜기 횟수와 크로미움의 횟수(`g_password_input_counter`)가 어긋나면
//! 크로미움이 나중에 끌 때 시스템 횟수가 0 밑으로 내려가 다음 비밀번호 칸에서 켜지지 않을 수 있다(보안 입력이 꼭 필요한 곳에서 빠진다).
//! 보안 입력이 꺼져 있으면 아무것도 하지 않는다(평소 포커스 동작은 그대로). `IsSecureEventInputEnabled`는 시스템 전체 값이라 다른 창·다른 앱의 비밀번호 칸으로도 켜진다:
//! 그래서 내려놓는 것은 그 뷰 자신의 입력 상태가 비밀번호 칸일 때(크로미움이 바로 그 뷰로 보안 입력을 켠 때)뿐이다(`view_holds_password`).
//! 보통 편집기에 포커스가 있는 창은 건드리지 않는다(내려놓으면 그 페이지에 쓸데없는 blur가 간다).
//!
//! 지금 입력 상태만으로는 모자란 때가 있다: 비밀번호 칸에 포커스를 둔 뒤 같은 페이지의 편집할 수 없는 곳을 누르면 뷰의 입력 상태는 `TEXT_INPUT_TYPE_NONE`이 되지만,
//! 크로미움은 그때 활성 위젯이 없어(`TextInputManager`가 비운다) `OnUpdateTextInputStateCalled`에서 `SetTextInputActive`를 부르지 않고 보안 입력을 그대로 쥔다.
//! 그래서 뷰의 `setTextInputType:`을 후크해(`text_input_type_changing`) 비밀번호 칸 상태에서 `NONE`으로 간 뷰에 표시를 해 둔다(`LEFT_PASSWORD_KEY`, 뷰에 붙여 뷰와 함께 사라진다).
//! 표시는 크로미움이 보안 입력을 다시 정할 때 지운다: 키 창의 첫 응답자인 채로 편집 칸으로 갔을 때(새 상태로 다시 정한다), 키 창에서 첫 응답자가 되었을 때·창이 키 창이 될 때
//! (`OnFirstResponderChanged(true)`·`SetActive(true)`가 지금 상태로 다시 정한다), 내려놓았을 때(크로미움이 끈다). 키 창에서 물러날 때 첫 응답자에 이 표시가 있으면 내려놓는다.
//! 숨은 창에서 포커스를 받을 때는 표시를 보지 않는다: 그 길(`is_getting_focus_`)은 지금 상태로 다시 정하므로 `NONE`이면 크로미움이 스스로 끈다.
//! 시스템 값(`kCGSSessionSecureInputPID`)으로 우리 프로세스가 쥐었는지 보는 길은 쓰지 않는다: 문서에 없는 값이고, 프로세스 단위라 어느 창의 어느 뷰가 쥐었는지 모르며,
//! 다른 앱도 함께 쥐면 그 앱의 번호만 보여 놓친다.
//!
//! 첫 응답자 바꾸기 안에서는 첫 응답자를 바꾸지 않는다. `makeFirstResponder:`의 원래 구현은 안에서 같은 창에 다시 불릴 수 있다
//! (크로미움이 네이티브 포커스를 비우면 첫 응답자 콜백 `NativeWidgetMacNSWindowHost::OnIsFirstResponderChanged`가 저장해 둔 뷰를 곧바로 되돌린다).
//! 그 안에서 내려놓거나 되돌리면 크로미움의 포커스 처리와 엇갈리므로, 그동안 생긴 일은 미뤄 두었다가 맨 바깥 호출이 끝난 뒤에 한다(`changing_first_responder`·`drain`).
//!
//! 모든 함수는 메인 스레드의 창 후크(`hidden_ws`)에서만 부른다.

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{class, msg_send, sel};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// 어느 프로세스든 보안 입력을 켜 두었으면 참(`Boolean`).
    fn IsSecureEventInputEnabled() -> u8;
}

unsafe extern "C" {
    fn objc_setAssociatedObject(obj: *mut AnyObject, key: *const c_void, value: *mut AnyObject, policy: usize);
    fn objc_getAssociatedObject(obj: *const AnyObject, key: *const c_void) -> *mut AnyObject;
}

/// 창 후크가 이 모듈을 부르는 때.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moment {
    /// 창이 키 창에서 물러나기 직전(`resignKeyWindow`, 원래 구현 전).
    WillResignKey,
    /// 키 창이 될 수 없는 창(숨긴·아직 정하지 않은 작업공간 창)에서 첫 응답자가 바뀐 직후(`makeFirstResponder:`, 원래 구현 뒤).
    FocusedInNeverKeyWindow,
    /// 창이 키 창이 되기 직전(`becomeKeyWindow`, 원래 구현 전).
    WillBecomeKey,
}

/// 그때 창의 사정. `secure_input`은 마지막에만, 필요할 때만 묻는다(시스템 호출).
pub(crate) struct Facts {
    /// 부모 창이 없는 창이다. 자식 창(`<input type=date>` 같은 팝업 위젯의 창)은 건드리지 않는다: 그 뷰는 첫 응답자에서 물러나면 닫힌다.
    pub top_level: bool,
    /// 지금 첫 응답자가 이 창의 웹 콘텐츠 뷰(`RenderWidgetHostViewCocoa`)이고, 그 페이지의 포커스가 비밀번호 칸이다(`holds_password`).
    /// 크로미움은 바로 이때 그 뷰로 보안 입력을 켠다. 보안 입력이 켜져 있어도(`IsSecureEventInputEnabled`는 시스템 전체 값이라 다른 창·다른 앱의 비밀번호 칸일 수 있다)
    /// 이 창의 포커스가 보통 편집기면 내려놓지 않는다: 내려놓으면 그 페이지에 쓸데없는 blur가 간다.
    pub password_responder: bool,
    /// 지금 첫 응답자인 웹 콘텐츠 뷰가 비밀번호 칸에서 편집할 수 없는 곳으로 옮겼고, 크로미움이 그 뒤 보안 입력을 다시 정하지 않았다(`LEFT_PASSWORD_KEY`).
    /// 크로미움은 아직 그 뷰로 보안 입력을 쥐고 있을 수 있다.
    pub left_password: bool,
    /// 내려놓았던 웹 콘텐츠 뷰가 아직 살아 있고 이 창에 붙어 있다(그 사이 탭을 바꿨으면 떨어져 있다).
    pub parked_here: bool,
    /// 지금 이 창에 첫 응답자가 없다(창 자신). 그 사이 사용자가 다른 칸(주소창 같은 것)을 골랐으면 되돌리지 않는다.
    pub nothing_focused: bool,
    /// 지금 되돌리는 중이다(되돌리기가 부른 첫 응답자 바꾸기를 다시 내려놓지 않는다).
    pub restoring: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    /// 웹 콘텐츠를 첫 응답자에서 내려놓고 적어 둔다.
    Park,
    /// 적어 둔 웹 콘텐츠를 첫 응답자로 되돌린다.
    Restore,
    Nothing,
}

/// 무엇을 할지 정한다. `secure_input`은 다른 조건이 다 맞을 때만 부른다.
pub(crate) fn decide(moment: Moment, f: &Facts, secure_input: impl FnOnce() -> bool) -> Act {
    let park = match moment {
        Moment::WillResignKey => f.top_level && (f.password_responder || f.left_password),
        // 이 길은 크로미움이 지금 상태로 다시 정한다: 표시(`left_password`)는 보지 않는다
        Moment::FocusedInNeverKeyWindow => f.top_level && f.password_responder && !f.restoring,
        Moment::WillBecomeKey => return if f.parked_here && f.nothing_focused { Act::Restore } else { Act::Nothing },
    };
    if park && secure_input() { Act::Park } else { Act::Nothing }
}

/// 웹 콘텐츠 뷰의 입력 상태가 `new_type`으로 바뀐 뒤 그 뷰의 표시(크로미움이 아직 보안 입력을 쥐고 있을 수 있다)를 정한다.
/// `was_password`: 바뀌기 전 상태가 비밀번호 칸이었다. `focused_in_key`: 그 뷰가 키 창의 첫 응답자다(크로미움의 `HasFocus()`).
fn left_password_after(marked: bool, was_password: bool, new_type: i32, focused_in_key: bool) -> bool {
    if new_type == TEXT_INPUT_TYPE_NONE {
        // 편집할 수 없는 곳으로 갔다: 활성 위젯이 없어 크로미움은 보안 입력을 그대로 둔다
        marked || was_password
    } else if focused_in_key {
        // 편집 칸으로 갔다: 크로미움이 새 상태로 다시 정한다(비밀번호 칸이면 지금 상태로 안다)
        false
    } else {
        // 키 창의 첫 응답자가 아니면 크로미움은 다시 정하지 않는다
        marked
    }
}

static PARKED_KEY: u8 = 0;
/// 뷰에 붙이는 표시의 키. 값을 `PARKED_KEY`와 다르게 둔다(같은 값의 두 static이 한 주소로 합쳐지지 않게).
static LEFT_PASSWORD_KEY: u8 = 1;

thread_local! {
    static RESTORING: Cell<bool> = const { Cell::new(false) };
    /// 지금 몇 겹의 `makeFirstResponder:` 원래 구현 안에 있는가. 0보다 크면 첫 응답자를 바꾸지 않고 `QUEUE`에 미룬다.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// 미뤄 둔 일을 하는 중이다(그 일이 부른 첫 응답자 바꾸기가 다시 일을 하지 않고 같은 줄에 넣게).
    static DRAINING: Cell<bool> = const { Cell::new(false) };
    /// 미뤄 둔 일: (창, 때). 창은 붙들어 둔다.
    static QUEUE: RefCell<VecDeque<(Retained<AnyObject>, Moment)>> = const { RefCell::new(VecDeque::new()) };
}

/// 미룰지 정한다: `makeFirstResponder:` 안(`depth` > 0)이거나 미뤄 둔 일을 하는 중이면 미룬다.
/// 첫 응답자 바꾸기 안에서 첫 응답자를 다시 바꾸면(내려놓기·되돌리기) 크로미움의 첫 응답자 콜백과 엇갈린다: 맨 바깥 호출이 끝난 뒤에 한다.
fn must_defer(depth: u32, draining: bool) -> bool {
    depth > 0 || draining
}

/// 한 번 미뤄 둔 일을 다 하는 동안 같은 (창, 때)는 한 번만 한다: 내려놓기가 부른 콜백이 다시 같은 일을 넣어도 돌고 돌지 않는다.
fn first_time(done: &mut Vec<(usize, Moment)>, w: usize, moment: Moment) -> bool {
    if done.contains(&(w, moment)) {
        return false;
    }
    done.push((w, moment));
    true
}

struct Flag(&'static std::thread::LocalKey<Cell<bool>>);

impl Drop for Flag {
    fn drop(&mut self) {
        self.0.with(|f| f.set(false));
    }
}

/// 미뤄 둔 일을 차례로 한다(미룰 때가 아닐 때만).
fn drain() {
    if must_defer(DEPTH.with(Cell::get), DRAINING.with(Cell::get)) {
        return;
    }
    DRAINING.with(|d| d.set(true));
    let _draining = Flag(&DRAINING);
    let mut done = Vec::new();
    while let Some((w, moment)) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
        let p = Retained::as_ptr(&w) as *mut AnyObject;
        if first_time(&mut done, p as usize, moment) {
            act(p, moment);
        }
    }
}

/// 창 `w`의 `moment` 일을 한다. `makeFirstResponder:` 안이면 맨 바깥 호출이 끝날 때까지 미룬다.
fn run(w: *mut AnyObject, moment: Moment) {
    // SAFETY: `w`는 후크가 받은 살아 있는 창이다(메인 스레드).
    let Some(win) = (unsafe { Retained::retain(w) }) else { return };
    QUEUE.with(|q| q.borrow_mut().push_back((win, moment)));
    if must_defer(DEPTH.with(Cell::get), DRAINING.with(Cell::get)) {
        tabripple_core::trace::log(format!("secure-input: {moment:?} deferred until the first-responder change in progress finishes"));
        return;
    }
    drain();
}

fn secure_input_on() -> bool {
    // SAFETY: 인자 없는 HIToolbox 조회.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// 크로미움의 웹 콘텐츠 뷰 클래스. CEF 프레임워크가 올라오기 전이면 없다.
fn web_view_class() -> Option<&'static AnyClass> {
    AnyClass::get(c"RenderWidgetHostViewCocoa")
}

fn is_web_view(v: *mut AnyObject) -> bool {
    if v.is_null() {
        return false;
    }
    let Some(cls) = web_view_class() else { return false };
    // SAFETY: `v`는 살아 있는 Objective-C 객체(창의 첫 응답자)다.
    let yes: Bool = unsafe { msg_send![v, isKindOfClass: cls] };
    yes.as_bool()
}

/// `ui::TEXT_INPUT_TYPE_NONE`: 포커스가 편집할 수 없는 곳에 있다(`ui/base/ime/text_input_type.h`).
const TEXT_INPUT_TYPE_NONE: i32 = 0;
/// `ui::TEXT_INPUT_TYPE_PASSWORD`(`ui/base/ime/text_input_type.h`).
const TEXT_INPUT_TYPE_PASSWORD: i32 = 2;
/// `ui::TEXT_INPUT_FLAG_HAS_BEEN_PASSWORD`·`TEXT_INPUT_FLAG_HAS_BEEN_CUSTOM_PASSWORD`(`ui/base/ime/text_input_flags.h`): 비밀번호를 보이게 바꾼 칸.
const TEXT_INPUT_FLAGS_HAS_BEEN_PASSWORD: i32 = (1 << 12) | (1 << 14);

/// 크로미움이 보안 입력을 켜는 칸인가. `RenderWidgetHostViewMac::SetTextInputActive`의 조건과 같다.
fn holds_password(input_type: i32, flags: i32) -> bool {
    input_type == TEXT_INPUT_TYPE_PASSWORD || flags & TEXT_INPUT_FLAGS_HAS_BEEN_PASSWORD != 0
}

/// 웹 콘텐츠 뷰 `v`의 페이지 포커스가 비밀번호 칸인가. 뷰는 크로미움이 알려 준 입력 상태를 그대로 들고 있다
/// (`RenderWidgetHostNSViewBridge::SetTextInputState` → `-setTextInputType:`·`-setTextInputFlags:`, 속성 `textInputType`·`textInputFlags`).
/// 그 속성이 없는 판이면 모른다고 보고 거짓.
fn view_holds_password(v: *mut AnyObject) -> bool {
    if v.is_null() {
        return false;
    }
    // SAFETY: `v`는 살아 있는 Objective-C 객체다. 두 속성은 `int`·C++ 열거형(`@encode`는 둘 다 `i`)이고, 있는지 먼저 묻는다.
    unsafe {
        let has_type: Bool = msg_send![v, respondsToSelector: sel!(textInputType)];
        let has_flags: Bool = msg_send![v, respondsToSelector: sel!(textInputFlags)];
        if !has_type.as_bool() || !has_flags.as_bool() {
            return false;
        }
        let input_type: i32 = msg_send![v, textInputType];
        let flags: i32 = msg_send![v, textInputFlags];
        holds_password(input_type, flags)
    }
}

/// 뷰 `v`에 비밀번호 칸을 떠난 표시가 있는가.
fn left_password(v: *mut AnyObject) -> bool {
    // SAFETY: `v`는 살아 있는 Objective-C 객체다. 연결된 값은 `NSNull` 또는 nil이다.
    !v.is_null() && unsafe { !objc_getAssociatedObject(v, &LEFT_PASSWORD_KEY as *const u8 as *const c_void).is_null() }
}

fn set_left_password(v: *mut AnyObject, on: bool) {
    if v.is_null() {
        return;
    }
    // SAFETY: 뷰에 `NSNull` 싱글턴을 붙이거나 뗀다(OBJC_ASSOCIATION_RETAIN_NONATOMIC = 1). 뷰가 사라지면 함께 사라진다.
    unsafe {
        let value: *mut AnyObject = if on { msg_send![class!(NSNull), null] } else { std::ptr::null_mut() };
        objc_setAssociatedObject(v, &LEFT_PASSWORD_KEY as *const u8 as *const c_void, value, 1);
    }
}

/// 표시가 있으면 지운다(크로미움이 보안 입력을 다시 정했다). `why`는 흔적에 남긴다.
fn forget_left_password(v: *mut AnyObject, why: &str) {
    if left_password(v) {
        set_left_password(v, false);
        tabripple_core::trace::log(format!("secure-input: web content left a password field earlier; mark cleared ({why})"));
    }
}

/// 뷰 `v`가 키 창의 첫 응답자인가(크로미움의 `HasFocus()`와 같은 뜻).
fn focused_in_key_window(v: *mut AnyObject) -> bool {
    // SAFETY: 표준 NSView·NSWindow 메시지, 메인 스레드.
    unsafe {
        let w: *mut AnyObject = msg_send![v, window];
        if w.is_null() {
            return false;
        }
        let key: Bool = msg_send![w, isKeyWindow];
        let responder: *mut AnyObject = msg_send![w, firstResponder];
        key.as_bool() && responder == v
    }
}

/// 입력 상태가 `new_type`으로 바뀐 뒤 뷰 `v`의 표시를 고친다.
fn note_input_type(v: *mut AnyObject, was_password: bool, new_type: i32, focused_in_key: bool) {
    let before = left_password(v);
    let after = left_password_after(before, was_password, new_type, focused_in_key);
    if after != before {
        set_left_password(v, after);
        tabripple_core::trace::log(if after {
            "secure-input: web content left a password field for a spot that is not editable; Chromium may still hold secure input"
        } else {
            "secure-input: web content moved to an editable field; Chromium settles secure input again"
        });
    }
}

/// 웹 콘텐츠 뷰(`RenderWidgetHostViewCocoa`)의 `setTextInputType:` 후크가 원래 구현을 이것으로 감싸 부른다.
/// 크로미움은 입력 상태가 바뀔 때마다 이것을 부른다(`RenderWidgetHostNSViewBridge::SetTextInputState`, 그 뒤 `setTextInputFlags:`).
pub(crate) fn text_input_type_changing(v: *mut AnyObject, new_type: i32, original: impl FnOnce()) {
    let mut was_password = false;
    guarded("input state read", || was_password = view_holds_password(v));
    original();
    guarded("input state change", || note_input_type(v, was_password, new_type, focused_in_key_window(v)));
}

/// 창 `w`의 지금 사정(메인 스레드).
fn facts(w: *mut AnyObject) -> Facts {
    // SAFETY: 표준 NSWindow·NSView 메시지, 메인 스레드. `parked_view`는 살아 있는 뷰만 돌려준다.
    unsafe {
        let parent: *mut AnyObject = msg_send![w, parentWindow];
        let responder: *mut AnyObject = msg_send![w, firstResponder];
        let parked_here = parked_view(w).is_some_and(|v| {
            let vw: *mut AnyObject = msg_send![&*v, window];
            vw == w
        });
        let web_responder = responder != w && is_web_view(responder);
        Facts {
            top_level: parent.is_null(),
            password_responder: web_responder && view_holds_password(responder),
            left_password: web_responder && left_password(responder),
            parked_here,
            nothing_focused: responder.is_null() || responder == w,
            restoring: RESTORING.with(Cell::get),
        }
    }
}

/// 적어 둔 웹 콘텐츠 뷰(살아 있을 때만). 약한 참조라 뷰가 사라지면 비어 있다.
fn parked_view(w: *mut AnyObject) -> Option<Retained<AnyObject>> {
    // SAFETY: 연결된 값은 `NSPointerArray`(약한 참조) 또는 nil이다. 꺼낸 포인터는 곧바로 붙든다(메인 스레드).
    unsafe {
        let list = objc_getAssociatedObject(w, &PARKED_KEY as *const u8 as *const c_void);
        if list.is_null() {
            return None;
        }
        let n: usize = msg_send![list, count];
        if n == 0 {
            return None;
        }
        // `pointerAtIndex:`는 객체가 아니라 `void *`를 돌려준다(`^v`): 객체로 받으면 objc2가 서명이 다르다고 멈춘다
        let v: *mut c_void = msg_send![list, pointerAtIndex: 0usize];
        Retained::retain(v as *mut AnyObject)
    }
}

fn set_parked(w: *mut AnyObject, view: *mut AnyObject) {
    // SAFETY: 약한 포인터 배열을 창에 붙인다(OBJC_ASSOCIATION_RETAIN_NONATOMIC = 1). `view`가 null이면 지운다.
    unsafe {
        let list: *mut AnyObject = if view.is_null() {
            std::ptr::null_mut()
        } else {
            let list: *mut AnyObject = msg_send![class!(NSPointerArray), weakObjectsPointerArray];
            let _: () = msg_send![list, addPointer: view as *mut c_void];
            list
        };
        objc_setAssociatedObject(w, &PARKED_KEY as *const u8 as *const c_void, list, 1);
    }
}

/// 첫 응답자인 웹 콘텐츠를 내려놓는다. 크로미움이 아직 페이지에 포커스가 있다고 보는 동안 부르면 크로미움이 보안 입력을 끈다.
fn park(w: *mut AnyObject, why: &str) {
    // SAFETY: 표준 NSWindow 메시지, 메인 스레드.
    unsafe {
        let responder: *mut AnyObject = msg_send![w, firstResponder];
        set_parked(w, responder);
        // 내려놓으면 크로미움이 보안 입력을 끈다(페이지가 아직 포커스를 가졌다): 표시는 여기서 끝난다
        set_left_password(responder, false);
        let ok: Bool = msg_send![w, makeFirstResponder: std::ptr::null_mut::<AnyObject>()];
        let still = secure_input_on();
        tabripple_core::trace::log(format!("secure-input: {why}: web content set down as first responder (done {}, secure input still on {still})", ok.as_bool()));
    }
}

fn restore(w: *mut AnyObject) {
    let Some(v) = parked_view(w) else { return };
    set_parked(w, std::ptr::null_mut());
    RESTORING.with(|r| r.set(true));
    let ok: Bool = {
        // 패닉으로 풀려도 되돌리는 중 표시가 남지 않게
        let _restoring = Flag(&RESTORING);
        // SAFETY: 표준 NSWindow 메시지, 메인 스레드. `v`는 붙든 뷰이고 이 창에 붙어 있다(`facts`가 확인했다).
        unsafe { msg_send![w, makeFirstResponder: &*v] }
    };
    tabripple_core::trace::log(format!("secure-input: web content is first responder again as its window becomes key (done {})", ok.as_bool()));
}

fn act(w: *mut AnyObject, moment: Moment) {
    if w.is_null() {
        return;
    }
    match decide(moment, &facts(w), secure_input_on) {
        Act::Park => park(
            w,
            match moment {
                Moment::WillResignKey => "the window is resigning key",
                _ => "focus landed in a window that never becomes key",
            },
        ),
        Act::Restore => restore(w),
        Act::Nothing => {
            // 되돌리지 않은 기록은 버린다: 다음에 엉뚱한 때 되돌리지 않게
            if moment == Moment::WillBecomeKey && parked_view(w).is_some() {
                set_parked(w, std::ptr::null_mut());
            }
        }
    }
    if moment == Moment::WillBecomeKey {
        // 원래 구현이 키 창이 되었다고 알리면 크로미움이 첫 응답자 뷰의 보안 입력을 지금 상태로 다시 정한다(`SetActive(true)`)
        // SAFETY: 표준 NSWindow 메시지, 메인 스레드.
        let responder: *mut AnyObject = unsafe { msg_send![w, firstResponder] };
        if responder != w && is_web_view(responder) {
            forget_left_password(responder, "its window becomes key");
        }
    }
}

/// 창 후크(`extern "C"`, Objective-C가 부른다)에서 부르는 일은 모두 이것으로 감싼다: 패닉이 후크 밖 Objective-C 프레임으로 풀리지 않게 여기서 멈춘다
/// (넘어가면 앱이 그 자리에서 죽는다). 실패하면 첫 응답자는 그대로 두고 미뤄 둔 일은 버린다.
fn guarded(what: &str, f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        let _ = QUEUE.try_with(|q| q.try_borrow_mut().map(|mut q| q.clear()));
        tabripple_core::trace::log(format!("secure-input: {what} failed; first responder left as it was"));
    }
}

/// `resignKeyWindow` 후크가 원래 구현 전에 부른다.
pub(crate) fn will_resign_key(w: *mut AnyObject) {
    guarded("resign key", || run(w, Moment::WillResignKey));
}

/// `becomeKeyWindow` 후크가 원래 구현 전에 부른다.
pub(crate) fn will_become_key(w: *mut AnyObject) {
    guarded("become key", || run(w, Moment::WillBecomeKey));
}

/// `makeFirstResponder:` 후크가 원래 구현을 이것으로 감싸 부른다: 도는 동안(안에서 다시 불린 것까지) 첫 응답자를 바꾸는 일은 미뤄 둔다.
pub(crate) fn changing_first_responder<R>(original: impl FnOnce() -> R) -> R {
    struct Depth;
    impl Drop for Depth {
        fn drop(&mut self) {
            DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
    DEPTH.with(|d| d.set(d.get() + 1));
    let _depth = Depth;
    original()
}

/// `makeFirstResponder:` 후크가 원래 구현 뒤에 부른다. `before`: 원래 구현 전의 첫 응답자(값만 비교한다).
/// `focused_in_never_key`: 키 창이 될 수 없는 창에서 무언가가 첫 응답자가 되었다. 맨 바깥 호출이 끝났으면 미뤄 둔 일을 한다.
pub(crate) fn first_responder_changed(w: *mut AnyObject, before: *mut AnyObject, focused_in_never_key: impl FnOnce() -> bool) {
    guarded("first responder change", || {
        // 키 창에서 웹 콘텐츠가 새로 첫 응답자가 되었다: 크로미움이 그 뷰의 보안 입력을 지금 상태로 다시 정한다(`OnFirstResponderChanged(true)`).
        // 이미 첫 응답자였던 뷰를 다시 고른 것은 크로미움에 닿지 않으므로 표시를 그대로 둔다.
        // SAFETY: 표준 NSWindow 메시지, 메인 스레드.
        let (key, now): (Bool, *mut AnyObject) = unsafe { (msg_send![w, isKeyWindow], msg_send![w, firstResponder]) };
        if key.as_bool() && now != before && now != w && is_web_view(now) {
            forget_left_password(now, "it became first responder in the key window");
        }
        // 되돌리기가 부른 첫 응답자 바꾸기는 다시 내려놓지 않는다
        if !RESTORING.with(Cell::get) && focused_in_never_key() {
            run(w, Moment::FocusedInNeverKeyWindow);
        } else {
            drain();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 비밀번호 칸에 포커스가 있는 웹 콘텐츠가 첫 응답자인 창.
    fn web(top_level: bool) -> Facts {
        Facts { top_level, password_responder: true, left_password: false, parked_here: false, nothing_focused: false, restoring: false }
    }

    /// 보통 편집기(또는 편집할 수 없는 곳)에 포커스가 있는 웹 콘텐츠가 첫 응답자인 창. `left`: 그 뷰가 비밀번호 칸을 떠난 표시가 있다.
    fn plain(left: bool) -> Facts {
        Facts { password_responder: false, left_password: left, ..web(true) }
    }

    #[test]
    fn a_password_field_left_for_a_blank_spot_is_still_set_down_when_the_app_is_switched() {
        // 비밀번호 칸에 포커스(키 창의 첫 응답자) → 같은 페이지의 빈 곳을 누름(입력 상태 NONE, 크로미움은 보안 입력을 그대로 쥔다) → 다른 앱으로 감
        let view: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
        let v = Retained::as_ptr(&view) as *mut AnyObject;
        note_input_type(v, true, TEXT_INPUT_TYPE_NONE, true);
        assert!(left_password(v), "the view is marked when it leaves the password field for a spot that is not editable");
        let at_switch = Facts { left_password: left_password(v), ..plain(false) };
        assert_eq!(decide(Moment::WillResignKey, &at_switch, || true), Act::Park);
        // 빈 곳을 한 번 더 눌러도(NONE → NONE) 표시는 남는다
        note_input_type(v, false, TEXT_INPUT_TYPE_NONE, true);
        assert!(left_password(v));
        // 내려놓으면 크로미움이 끈다: 표시를 지운다
        set_left_password(v, false);
        assert!(!left_password(v));
    }

    #[test]
    fn the_mark_lasts_until_chromium_settles_secure_input_again() {
        // 비밀번호 칸 → 빈 곳: 키 창이든 아니든 표시한다(키 창이 아닐 때 쥔 것인지 알 수 없다)
        assert!(left_password_after(false, true, TEXT_INPUT_TYPE_NONE, true));
        assert!(left_password_after(false, true, TEXT_INPUT_TYPE_NONE, false));
        // 보통 칸 → 빈 곳: 크로미움은 쥐지 않았다
        assert!(!left_password_after(false, false, TEXT_INPUT_TYPE_NONE, true));
        // 표시가 있는 뷰가 키 창의 첫 응답자인 채로 편집 칸으로 갔다: 크로미움이 새 상태로 다시 정한다
        assert!(!left_password_after(true, false, 1, true));
        assert!(!left_password_after(true, true, 1, true));
        // 키 창의 첫 응답자가 아닐 때의 바뀜은 크로미움이 다시 정하지 않는다: 표시는 남는다
        assert!(left_password_after(true, false, 1, false));
        // 비밀번호 칸 → 보통 칸(키 창): 크로미움이 끈다
        assert!(!left_password_after(false, true, 1, true));
    }

    #[test]
    fn an_ordinary_editor_is_not_set_down_without_a_reason_of_its_own() {
        // 보통 편집기에서 다른 앱으로 간다, 보안 입력이 꺼져 있다: 평소 동작 그대로
        assert_eq!(decide(Moment::WillResignKey, &plain(false), || false), Act::Nothing);
        // 표시가 있어도 보안 입력이 꺼져 있으면 크로미움은 쥐고 있지 않다
        assert_eq!(decide(Moment::WillResignKey, &plain(true), || false), Act::Nothing);
        // 다른 앱·다른 창의 비밀번호 칸으로 보안 입력이 켜져 있어도 이 뷰가 쥘 까닭이 없으면 건드리지 않는다
        assert_eq!(decide(Moment::WillResignKey, &plain(false), || true), Act::Nothing);
        // 숨은 작업공간 창의 보통 편집기가 포커스를 받았다, 다른 창의 비밀번호 칸이 보안 입력을 켰다: 빼앗지 않는다.
        // 이 길은 크로미움이 지금 상태로 다시 정하므로 표시가 있어도 내려놓지 않는다
        assert_eq!(decide(Moment::FocusedInNeverKeyWindow, &plain(false), || true), Act::Nothing);
        assert_eq!(decide(Moment::FocusedInNeverKeyWindow, &plain(true), || true), Act::Nothing);
        // 자식 창(팝업 위젯)은 표시가 있어도 건드리지 않는다
        assert_eq!(decide(Moment::WillResignKey, &Facts { top_level: false, ..plain(true) }, || panic!("not asked")), Act::Nothing);
    }

    #[test]
    fn a_window_leaving_key_with_secure_input_on_sets_its_web_content_down_first() {
        // 직접 조작 창에서 비밀번호를 치고 조종권을 돌려준다(창이 숨으며 키 창에서 물러난다), 사용자 창에서 비밀번호 칸에 둔 채 다른 앱으로 간다
        assert_eq!(decide(Moment::WillResignKey, &web(true), || true), Act::Park);
        // 보안 입력이 꺼져 있으면 평소 동작 그대로
        assert_eq!(decide(Moment::WillResignKey, &web(true), || false), Act::Nothing);
        // 첫 응답자가 웹 콘텐츠가 아니면(주소창 같은 크롬 자체 칸은 크롬이 스스로 끈다) 건드리지 않는다
        let omnibox = Facts { password_responder: false, ..web(true) };
        assert_eq!(decide(Moment::WillResignKey, &omnibox, || panic!("not asked")), Act::Nothing);
        // 보통 편집기에 포커스가 있는 페이지: 보안 입력이 다른 창·다른 앱의 비밀번호 칸으로 켜져 있어도 이 창 탓이 아니다
        let editor = Facts { password_responder: false, ..web(true) };
        assert_eq!(decide(Moment::WillResignKey, &editor, || true), Act::Nothing);
        // 자식 창의 팝업 위젯은 첫 응답자에서 물러나면 닫힌다: 건드리지 않는다
        assert_eq!(decide(Moment::WillResignKey, &web(false), || panic!("not asked")), Act::Nothing);
    }

    #[test]
    fn focus_given_back_inside_a_hidden_workspace_window_is_set_down_when_it_turned_secure_input_on() {
        // 에이전트가 비밀번호 칸이 포커스된 탭으로 돌아왔다: 크롬이 그 탭에 포커스를 돌려주며 보안 입력을 켰다
        assert_eq!(decide(Moment::FocusedInNeverKeyWindow, &web(true), || true), Act::Park);
        assert_eq!(decide(Moment::FocusedInNeverKeyWindow, &web(true), || false), Act::Nothing);
        // 되돌리는 중에 부른 첫 응답자 바꾸기는 내려놓지 않는다
        let restoring = Facts { restoring: true, ..web(true) };
        assert_eq!(decide(Moment::FocusedInNeverKeyWindow, &restoring, || panic!("not asked")), Act::Nothing);
        // 사용자가 다른 창에서 비밀번호를 치는 동안(보안 입력은 시스템 전체로 켜져 있다) 숨은 창의 보통 편집기가 포커스를 받았다: 그 포커스를 빼앗지 않는다
        let editor = Facts { password_responder: false, ..web(true) };
        assert_eq!(decide(Moment::FocusedInNeverKeyWindow, &editor, || true), Act::Nothing);
    }

    #[test]
    fn only_the_fields_chromium_turns_secure_input_on_for_count_as_holding_a_password() {
        assert!(holds_password(TEXT_INPUT_TYPE_PASSWORD, 0));
        // 비밀번호 보이기로 type=text가 된 칸도 크로미움은 계속 보안 입력을 켠다
        assert!(holds_password(1, 1 << 12));
        assert!(holds_password(1, 1 << 14));
        // 보통 글자 칸(1), 글 상자(TEXT_AREA), 포커스 없음(0)
        assert!(!holds_password(1, 0));
        assert!(!holds_password(0, 0));
        assert!(!holds_password(7, 1 << 3));
    }

    /// 입력 상태를 크로미움의 `RenderWidgetHostViewCocoa`처럼(`textInputType`·`textInputFlags`, 둘 다 `i`) 들고 있는 시험 뷰.
    fn fake_web_view(input_type: i32, flags: i32) -> Retained<AnyObject> {
        static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        static TYPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
        static FLAGS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
        extern "C" fn text_input_type(_: *mut AnyObject, _: objc2::runtime::Sel) -> i32 {
            TYPE.load(std::sync::atomic::Ordering::SeqCst)
        }
        extern "C" fn text_input_flags(_: *mut AnyObject, _: objc2::runtime::Sel) -> i32 {
            FLAGS.load(std::sync::atomic::Ordering::SeqCst)
        }
        let cls = *CLASS.get_or_init(|| {
            let mut b = objc2::runtime::ClassBuilder::new(c"TRFakeWebContentView", class!(NSObject)).expect("test class is new");
            unsafe {
                b.add_method(sel!(textInputType), text_input_type as extern "C" fn(*mut AnyObject, objc2::runtime::Sel) -> i32);
                b.add_method(sel!(textInputFlags), text_input_flags as extern "C" fn(*mut AnyObject, objc2::runtime::Sel) -> i32);
            }
            b.register() as *const AnyClass as usize
        });
        TYPE.store(input_type, std::sync::atomic::Ordering::SeqCst);
        FLAGS.store(flags, std::sync::atomic::Ordering::SeqCst);
        let cls = unsafe { &*(cls as *const AnyClass) };
        unsafe { msg_send![cls, new] }
    }

    #[test]
    fn the_view_is_asked_for_its_own_input_state() {
        let password = fake_web_view(TEXT_INPUT_TYPE_PASSWORD, 0);
        assert!(view_holds_password(Retained::as_ptr(&password) as *mut AnyObject));
        let editor = fake_web_view(1, 0);
        assert!(!view_holds_password(Retained::as_ptr(&editor) as *mut AnyObject));
        // 그 속성이 없는 판의 뷰: 모른다고 보고 건드리지 않는다
        let plain: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
        assert!(!view_holds_password(Retained::as_ptr(&plain) as *mut AnyObject));
        assert!(!view_holds_password(std::ptr::null_mut()));
    }

    #[test]
    fn the_parked_view_is_kept_weakly_and_read_back_with_the_right_message_types() {
        // 시험 빌드는 메시지 서명을 검사한다(objc2 debug_assertions): `pointerAtIndex:`는 객체가 아니라 `void *`를 돌려준다
        let holder: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
        let w = Retained::as_ptr(&holder) as *mut AnyObject;
        assert!(parked_view(w).is_none());
        objc2::rc::autoreleasepool(|_| {
            let view: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
            set_parked(w, Retained::as_ptr(&view) as *mut AnyObject);
            let back = parked_view(w).expect("the parked view is read back while it lives");
            assert_eq!(Retained::as_ptr(&back), Retained::as_ptr(&view));
        });
        // 뷰가 사라지면 기록은 비어 있다(약한 참조)
        assert!(parked_view(w).is_none());
        set_parked(w, std::ptr::null_mut());
        assert!(parked_view(w).is_none());
    }

    #[test]
    fn a_panic_in_work_called_from_a_window_hook_stops_before_the_hook_and_leaves_no_state_behind() {
        // 후크는 Objective-C가 부르는 `extern "C"` 함수라 패닉이 넘어가면 앱이 죽는다: 여기서 멈춰야 한다
        guarded("test", || {
            DRAINING.with(|d| d.set(true));
            let _draining = Flag(&DRAINING);
            RESTORING.with(|r| r.set(true));
            let _restoring = Flag(&RESTORING);
            changing_first_responder::<()>(|| panic!("a message signature did not match"));
        });
        assert!(!DRAINING.with(Cell::get) && !RESTORING.with(Cell::get));
        assert_eq!(DEPTH.with(Cell::get), 0);
        assert!(QUEUE.with(|q| q.borrow().is_empty()));
    }

    #[test]
    fn nothing_changes_the_first_responder_from_inside_a_first_responder_change() {
        // 크로미움의 첫 응답자 콜백이 `makeFirstResponder:` 안에서 다시 부른 경우: 미뤘다가 맨 바깥 호출이 끝난 뒤에 한다
        assert!(must_defer(1, false));
        assert!(must_defer(2, false));
        // 미뤄 둔 일을 하는 중에 그 일이 부른 첫 응답자 바꾸기: 같은 줄에 넣는다(다시 안으로 들어가 돌지 않는다)
        assert!(must_defer(0, true));
        assert!(!must_defer(0, false));
        // 한 번 다 하는 동안 같은 창의 같은 일은 한 번만
        let mut done = Vec::new();
        assert!(first_time(&mut done, 0x10, Moment::FocusedInNeverKeyWindow));
        assert!(!first_time(&mut done, 0x10, Moment::FocusedInNeverKeyWindow));
        assert!(first_time(&mut done, 0x10, Moment::WillBecomeKey));
        assert!(first_time(&mut done, 0x20, Moment::FocusedInNeverKeyWindow));
    }

    #[test]
    fn a_first_responder_change_keeps_count_of_nesting_even_when_the_original_is_entered_again() {
        assert_eq!(DEPTH.with(Cell::get), 0);
        let inner = changing_first_responder(|| {
            assert_eq!(DEPTH.with(Cell::get), 1);
            changing_first_responder(|| DEPTH.with(Cell::get))
        });
        assert_eq!(inner, 2);
        assert_eq!(DEPTH.with(Cell::get), 0, "back to zero once the outermost call returns");
    }

    #[test]
    fn the_web_content_is_focused_again_when_its_window_becomes_key_unless_something_else_took_focus() {
        let back = Facts { top_level: true, password_responder: false, left_password: false, parked_here: true, nothing_focused: true, restoring: false };
        assert_eq!(decide(Moment::WillBecomeKey, &back, || panic!("not asked")), Act::Restore);
        // 그 사이 탭을 바꿨다(적어 둔 뷰가 창에서 떨어졌다): 크롬이 새 탭의 포커스를 스스로 정한다
        assert_eq!(decide(Moment::WillBecomeKey, &Facts { parked_here: false, ..back }, || true), Act::Nothing);
        // 사용자가 다른 칸을 골랐다
        assert_eq!(decide(Moment::WillBecomeKey, &Facts { nothing_focused: false, ..back }, || true), Act::Nothing);
    }
}
