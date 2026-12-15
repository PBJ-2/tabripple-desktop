//! AI 작업공간 표시기: 사용자 브라우저 창 오른쪽 위의 숫자 원, 마우스를 올렸을 때 나오는 실시간 미리보기, 누르면 그 창을 덮는 작업공간 화면과 조종권 막대.
//!
//! - 표시기는 창마다 하나다. 자리는 titlebar accessory(오른쪽)가 잡고, 원 자체는 창 틀 뷰 위에 그 자리 가운데·탭 줄 높이 가운데에 놓는다
//!   (accessory 띠는 탭 줄보다 낮아 그 안에 두면 원이 위로 치우친다). 원 밖은 누름을 받지 않아 밑의 탭 줄·창 끌기를 막지 않는다. 작업공간이 하나도 없으면 숨긴다.
//!   창이 macOS 전체 화면(영상 전체 화면, 초록 단추)에 들어가는 동안과 그 안에서는 원을 숨기고 accessory를 창에서 뗀다(`fullscreen_hides`, `apply_indicator_fs`).
//!   이고 브라우저처럼 흰 원에 굵은 검은 숫자, 옅은 회색 고리다(세 자리부터는 가로로 긴 알약). 명령이 실행 중이면 고리 위를 짙은 회색 호가 천천히 돈다.
//!   사용자의 확인이 필요한 작업공간(AI가 도움을 요청했거나 권한 요청 창이 떴다)이 있으면 고리가 연보라로 숨 쉰다. 동작 줄이기에서는 움직이지 않는다.
//!   값은 모두 에이전트의 `UiSnapshot`에서 온다.
//! - 작업공간이 하나면 표시기에 마우스를 올리는 즉시(약 100ms) 그 작업공간의 실시간 화면이 표시기 밑에서 펼쳐진다.
//!   둘 이상이면 목록이 펼쳐지고, 행에 마우스를 올리면 그 작업공간의 화면이 목록 밑에서 펼쳐진다. 마우스가 벗어나면(약 150ms 여유 뒤) 접힌다. Esc로도 접는다.
//! - 미리보기는 숨긴 창 자체를 보이는 것이 아니라 그 탭의 화면(`Page.startScreencast`)을 받아 비활성 패널에 그린다. 창을 보이게 하거나 키·메인 창이 되거나
//!   앱을 활성화하지 않으므로 사용자가 입력하던 곳의 포커스를 건드리지 않는다. 숨긴 창을 크기를 바꿔 펼치면 페이지 뷰포트가 흔들려 에이전트의 작업이 어긋나기 때문이다.
//! - 클릭(작업공간이 하나면 표시기·미리보기, 둘 이상이면 행)은 누른 표시기가 있는 사용자 창을 통째로 덮는 작업공간 화면(`Overlay`)을 연다.
//!   AI가 조종권을 가진 동안 덮는 화면은 보기 전용이다: 숨긴 작업공간 창은 보이지도, 크기가 바뀌지도 않고 같은 화면 받기(`ensure_stream`)를 크게 받아 그린다.
//!   페이지가 조금 어두워지고 창 모서리를 따라 연보라 빛과 점 격자가 흐르며(`overlay_fx`, Metal 셰이더), AI가 누르는 자리에는
//!   AI 커서와 하는 일을 적은 말풍선이 움직인다(`Activity`). 누른 자리에서 물결이 퍼진다.
//!   아래 가운데의 조종권 막대(`Bar`)에서 '직접 조작하기'·'AI에게 돌려주기'·'중지'를 고른다. 조종권이 사용자에게 오면(단추, AI의 요청, 권한 요청 창)
//!   숨은 작업공간 창 자체를 덮은 창 자리에 그대로 띄워(`hidden_ws::take_over_show`) 진짜 입력(한글 입력기, 선택 목록, 파일 고르기, 권한 말풍선)을 받게 하고,
//!   돌려주면 다시 숨기고 보기 전용 화면으로 돌아간다. 덮는 화면은 그 창의 자식 창이라 창을 옮기면 함께 움직이고, 크기·전체 화면이 바뀌면 다시 맞춘다.
//!   Esc(보기 전용일 때)·Cmd-W·오른쪽 위 닫기 단추(보기 전용일 때)·막대의 닫기 단추(직접 조작 중일 때)·창 닫기로 닫히고, 작업공간이 정말 끝났을 때(`UiSnapshot::ended`)만 스스로 닫힌다. 잠깐 목록에서 빠진 것은 기다린다.
//!   닫힌 까닭은 데이터 폴더의 `overlay.log`에 남는다(`overlaylog`). 작업공간을 끝내는 일은 '종료' 단추다(행·미리보기).
//! - 덮는 화면은 앱에 하나다. 그 화면이 덮은 창의 표시기만 쉰다(덮는 화면 밑에 있다): 다른 사용자 창의 표시기는 그대로 미리보기를 펼치고 누를 수 있다.
//!   다른 창에서 덮는 화면을 열면 앞 창의 덮는 화면은 닫히고 새 창으로 옮겨 간다. 화면 받기는 둘이다: 덮는 화면의 것(`overlay_stream`)과 미리보기의 것(`stream`).
//!   미리보기가 덮는 화면과 같은 작업공간이면 덮는 화면의 화면 받기를 함께 쓴다(한 탭의 화면 받기는 하나뿐이라 둘을 켜면 앞의 것이 멈춘다).
//! - 덮는 화면(또는 그 밑의 창)에 키 입력이 있는 동안 단축키는 숨은 페이지에 닿지 않는다(`overlay_key`): Esc·Cmd-W·Cmd-Shift-W·Cmd-.는 덮는 화면을 닫고,
//!   앱 단위 단축키(Cmd-Q·Cmd-H·Cmd-Option-H·Cmd-`·Cmd-N·Cmd-Shift-N)만 그대로 보내며, 나머지 Cmd·Control 조합은 삼킨다.
//!   메뉴를 마우스로 골라 탭·창 닫기가 덮은 창에 내려와도 덮는 화면만 닫는다(`close_overlay_on`, `frozen_cmd`).
//!
//! 모든 AppKit 호출은 메인(UI) 스레드에서만 한다. 상태는 스레드 로컬 하나(`UI`)에 있다.

use crate::hidden_ws;
use cef::*;
use objc2::encode::{Encoding, RefEncode};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool, NSObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{NSView, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tabripple_agent::{Control, FrameMeta, HandoffReason, PreviewFrame, PreviewHandle, UiSnapshot, WorkspaceSummary, workspace_strings as t};

const ROLE_INDICATOR: isize = 1;
const ROLE_PREVIEW: isize = 2;
const ROLE_LIST: isize = 3;
const ROLE_ROW: isize = 4;
/// 덮는 화면의 실시간 화면 칸: 누르면 보기 전용 안내를 깜빡여 보인다.
const ROLE_STAGE: isize = 5;

/// 마우스를 올린 뒤 펼치기까지, 벗어난 뒤 접기까지의 여유(초).
const OPEN_DELAY: f64 = 0.10;
const CLOSE_GRACE: f64 = 0.15;
/// 펼치고 접는 애니메이션 길이(초).
const ANIM: f64 = 0.20;
/// 미리보기의 화면 칸(560×370)과 그 밑의 이름·상태 줄. 화면이 작으면 비율대로 줄인다(`preview_size`).
const PREVIEW_IMG_W: f64 = 560.0;
const PREVIEW_IMG_H: f64 = 370.0;
const FOOTER_H: f64 = 44.0;
const PREVIEW_W: f64 = PREVIEW_IMG_W + 2.0;
const LIST_W: f64 = 320.0;
const ROW_H: f64 = 48.0;

/// 표시기 원의 지름과 둘레 여백(그림자가 잘리지 않게). 실행 중 표시는 원 안쪽 가장자리에 그린다.
const IND_D: f64 = 26.0;
const IND_PAD: f64 = 2.0;
/// 표시기 자리(accessory)의 높이와 원 양옆 여백.
const IND_BAND_H: f64 = 28.0;
const IND_SIDE: f64 = 6.0;
/// 표시기 원의 바탕·숫자 색. 밝게·어둡게 모두 같은 흰 원이다(이고와 같이 색은 페이지에만 쓴다).
const IND_DISC: (f64, f64, f64) = (1.0, 1.0, 1.0);
const IND_DISC_HOVER: (f64, f64, f64) = (0.94, 0.94, 0.96);
const IND_INK: (f64, f64, f64) = (0.11, 0.11, 0.12);
/// 실행 중인 명령 수가 0이 된 뒤에도 고리를 계속 돌리는 시간: 이어지는 명령(도구 호출, 스크립트 단계) 사이의 짧은 틈에 고리가 멈췄다 처음부터 다시 돌지 않게 한다.
const IND_RUN_HOLD: Duration = Duration::from_millis(1800);
/// 꼬리 달린 호가 한 바퀴 도는 시간(초)과, 나타나는·사라지는(확인이 필요해져 빨리 사라지는) 시간(초).
const IND_SWEEP_TURN: f64 = 2.0;
const IND_SWEEP_FADE_IN: f64 = 0.18;
const IND_SWEEP_FADE_OUT: f64 = 0.40;
const IND_SWEEP_FADE_QUICK: f64 = 0.14;
/// 연보라(이고의 강조색 `#7f9be0`, 진한 쪽 `#728bd7`): 확인이 필요하다는 고리와 덮는 화면의 빛.
const PERIWINKLE: (f64, f64, f64) = (0x7f as f64 / 255.0, 0x9b as f64 / 255.0, 0xe0 as f64 / 255.0);
/// 조종권 막대의 상태 글 `#d8e7ff`와 '중지' 글 `#e65847`.
const BAR_STATUS: (f64, f64, f64) = (0xd8 as f64 / 255.0, 0xe7 as f64 / 255.0, 1.0);
const BAR_RED: (f64, f64, f64) = (0xe6 as f64 / 255.0, 0x58 as f64 / 255.0, 0x47 as f64 / 255.0);

/// 덮는 화면이 받는 화면의 최대 크기(픽셀): 큰 JPEG를 매 장 푸는 비용을 막는다.
const OVERLAY_STREAM_MAX: (u32, u32) = (2048, 1280);
/// 덮는 화면의 효과를 다시 그리는 최소 간격(초): AI가 기다리는 동안(느리게 흐른다)은 30장/초로 줄인다.
const FX_IDLE_FRAME: f64 = 1.0 / 30.0;
/// AI 커서가 새 자리로 옮겨 가는 시간(초)과, 새 동작 없이(실행 중도 아닐 때) 커서를 남겨 두는 시간(초).
const CURSOR_MOVE: f64 = 0.45;
const CURSOR_STALE: f64 = 3.0;
/// 막대 단추를 누른 뒤 상태가 바뀌기를 기다리는 시간(초)과 오류를 보이는 시간(초).
const BAR_PENDING: f64 = 3.0;
const BAR_ERROR: f64 = 5.0;
/// 덮는 화면 오른쪽 위 닫기 단추의 tag(막대의 닫기 단추와 기록을 나눈다).
const CLOSE_TAG_CORNER: isize = 1;
/// 중지 확인 창의 취소 단추. 계약의 문구 목록(`workspace_strings`)에 없어 앱에 둔다: 검수 전 초안이다.
const STOP_CONFIRM_CANCEL: &str = "취소";

// ---- CoreGraphics ----

/// `CGPathRef`·`CGColorRef`가 가리키는 불투명 구조체: 메시지 인코딩(`^{CGPath=}`, `^{CGColor=}`)을 맞추려고 둔다.
#[repr(C)]
pub struct CGPathOpaque {
    _p: [u8; 0],
}
unsafe impl RefEncode for CGPathOpaque {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGPath", &[]));
}
#[repr(C)]
pub struct CGColorOpaque {
    _p: [u8; 0],
}
unsafe impl RefEncode for CGColorOpaque {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPathCreateWithRoundedRect(rect: NSRect, corner_w: f64, corner_h: f64, transform: *const std::ffi::c_void) -> *const CGPathOpaque;
    fn CGPathCreateWithEllipseInRect(rect: NSRect, transform: *const std::ffi::c_void) -> *const CGPathOpaque;
    fn CGPathCreateMutable() -> *mut CGPathOpaque;
    fn CGPathMoveToPoint(path: *mut CGPathOpaque, transform: *const std::ffi::c_void, x: f64, y: f64);
    fn CGPathAddLineToPoint(path: *mut CGPathOpaque, transform: *const std::ffi::c_void, x: f64, y: f64);
    fn CGPathCloseSubpath(path: *mut CGPathOpaque);
    fn CGPathRelease(path: *const CGPathOpaque);
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    /// Core Animation의 시계(초). 층의 시간도 이 시계를 따른다: 도는 애니메이션의 위상을 이 시계에 맞춘다(`animate_layer_synced`).
    fn CACurrentMediaTime() -> f64;
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    /// 손쉬운 사용 화면 설정(동작 줄이기·투명도 줄이기·대비 높이기)이 바뀌었다. `NSWorkspace`의 알림 센터로 온다.
    static NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification: &'static NSString;
}

// ---- 뷰 ----

pub struct ViewIvars {
    role: Cell<isize>,
    index: Cell<isize>,
}

define_class! {
    /// 마우스를 올리고 누르는 것을 받는 뷰: 표시기 본체, 미리보기·목록의 바탕, 목록의 행.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    pub struct HoverView;

    impl HoverView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let b = self.bounds();
            let role = self.ivars().role.get();
            if role == ROLE_INDICATOR {
                draw_indicator(b);
                return;
            }
            // SAFETY: 표준 AppKit 그리기. 동적 색은 그릴 때 현재 모양(밝게·어둡게)으로 풀린다.
            unsafe {
                let (radius, fill, line): (f64, Option<&str>, bool) = match role {
                    ROLE_PREVIEW | ROLE_LIST => (10.0, Some("windowBackgroundColor"), true),
                    ROLE_ROW => (6.0, if hovered_row() == self.ivars().index.get() { Some("quaternaryLabelColor") } else { None }, false),
                    _ => (0.0, None, false),
                };
                if let Some(name) = fill {
                    let color: Retained<AnyObject> = match name {
                        "quaternaryLabelColor" => msg_send![class!(NSColor), quaternaryLabelColor],
                        _ => msg_send![class!(NSColor), windowBackgroundColor],
                    };
                    let inset = if role == ROLE_ROW { NSRect { origin: NSPoint { x: 4.0, y: 2.0 }, size: NSSize { width: b.size.width - 8.0, height: b.size.height - 4.0 } } } else { b };
                    let path: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPathWithRoundedRect: inset, xRadius: radius, yRadius: radius];
                    let _: () = msg_send![&*color, setFill];
                    let _: () = msg_send![&*path, fill];
                    if line {
                        let sep: Retained<AnyObject> = msg_send![class!(NSColor), separatorColor];
                        let edge = NSRect { origin: NSPoint { x: 0.5, y: 0.5 }, size: NSSize { width: b.size.width - 1.0, height: b.size.height - 1.0 } };
                        let outline: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPathWithRoundedRect: edge, xRadius: radius, yRadius: radius];
                        let _: () = msg_send![&*sep, setStroke];
                        let _: () = msg_send![&*outline, stroke];
                    }
                }
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &AnyObject) {
            on_enter(self, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &AnyObject) {
            on_enter(self, false);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &AnyObject) {
            on_click(self);
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&AnyObject>) -> Bool {
            Bool::YES
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> Bool {
            Bool::NO
        }

        /// 표시기는 원(알약) 안만 누름을 받는다: 둘레의 여백과 그 밖은 밑의 탭 줄·창 끌기로 간다.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, p: NSPoint) -> *mut AnyObject {
            if self.ivars().role.get() == ROLE_INDICATOR {
                // SAFETY: 표준 NSView 좌표 변환. `p`는 부모 뷰 좌표다.
                let inside = unsafe {
                    let sup: *mut AnyObject = msg_send![self, superview];
                    let local: NSPoint = msg_send![self, convertPoint: p, fromView: sup];
                    let hidden: Bool = msg_send![self, isHiddenOrHasHiddenAncestor];
                    !hidden.as_bool() && indicator_hit(self.bounds(), local)
                };
                return if inside { self as *const Self as *mut AnyObject } else { std::ptr::null_mut() };
            }
            unsafe { msg_send![super(self), hitTest: p] }
        }
    }
}

define_class! {
    /// 누름을 받지 않는 뷰(효과 층을 얹는 판): 밑의 뷰가 그대로 누름을 받는다.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    pub struct PassView;

    impl PassView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _p: NSPoint) -> *mut AnyObject {
            std::ptr::null_mut()
        }
    }
}

impl PassView {
    fn new(frame: NSRect) -> Retained<AnyObject> {
        let this = Self::alloc(mtm()).set_ivars(());
        let v: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // SAFETY: PassView는 NSView다.
        unsafe { Retained::cast_unchecked(v) }
    }
}

/// 단추 바탕색(sRGB 0..1): 그대로일 때, 마우스를 올렸을 때, 누르는 동안.
pub struct ButtonIvars {
    rest: Cell<[f64; 4]>,
    hot: Cell<[f64; 4]>,
    down: Cell<[f64; 4]>,
    inside: Cell<bool>,
}

define_class! {
    /// 조종권 막대와 덮는 화면 오른쪽 위의 단추: 막대(비활성 패널)가 키 창이 아니어도 첫 누름에 눌리고, 마우스를 올리면 밝아지며 누르는 동안 더 밝다.
    #[unsafe(super(objc2_app_kit::NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ButtonIvars]
    pub struct BarButton;

    impl BarButton {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&AnyObject>) -> Bool {
            Bool::YES
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> Bool {
            Bool::NO
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &AnyObject) {
            self.ivars().inside.set(true);
            self.paint();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &AnyObject) {
            self.ivars().inside.set(false);
            self.paint();
        }

        /// 누르는 동안의 바탕을 칠하고 AppKit의 누름 추적(끝나면 동작을 보낸다)을 그대로 돌린 뒤 되돌린다.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &AnyObject) {
            let enabled: Bool = unsafe { msg_send![self, isEnabled] };
            if enabled.as_bool() {
                self.set_fill(self.ivars().down.get());
            }
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
            self.paint();
        }

        #[unsafe(method(setEnabled:))]
        fn set_enabled(&self, on: Bool) {
            let _: () = unsafe { msg_send![super(self), setEnabled: on] };
            self.paint();
        }
    }
}

impl BarButton {
    /// 바탕색 셋을 주고 만든다(마우스가 들어오고 나가는 것을 지켜본다).
    fn new(frame: NSRect, rest: [f64; 4], hot: [f64; 4], down: [f64; 4]) -> Retained<BarButton> {
        let this = BarButton::alloc(mtm()).set_ivars(ButtonIvars { rest: Cell::new(rest), hot: Cell::new(hot), down: Cell::new(down), inside: Cell::new(false) });
        // SAFETY: 표준 NSButton·NSTrackingArea 생성. mouseEnteredAndExited(0x1), activeAlways(0x80)라 앱이 뒤에 있어도, inVisibleRect(0x200)라 크기가 바뀌어도 따라간다.
        unsafe {
            let b: Retained<BarButton> = msg_send![super(this), initWithFrame: frame];
            let _: () = msg_send![&*b, setWantsLayer: true];
            let a: Allocated<AnyObject> = msg_send![class!(NSTrackingArea), alloc];
            let area: Retained<AnyObject> = msg_send![a, initWithRect: rect(0.0, 0.0, 0.0, 0.0), options: 0x1usize | 0x80 | 0x200, owner: &*b, userInfo: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&*b, addTrackingArea: &*area];
            b.paint();
            b
        }
    }

    fn set_fill(&self, c: [f64; 4]) {
        // SAFETY: 층을 가진 뷰(setWantsLayer)의 층 바탕색. 뷰의 층이라 바꿔도 암묵 애니메이션이 없다.
        unsafe {
            let l: *mut AnyObject = msg_send![self, layer];
            if !l.is_null() {
                let color = rgba(c[0], c[1], c[2], c[3]);
                let _: () = msg_send![l, setBackgroundColor: cg(&color)];
            }
        }
    }

    /// 지금 상태(누를 수 있는가, 마우스가 위에 있는가)의 바탕을 칠한다.
    fn paint(&self) {
        let enabled: Bool = unsafe { msg_send![self, isEnabled] };
        let iv = self.ivars();
        self.set_fill(if enabled.as_bool() && iv.inside.get() { iv.hot.get() } else { iv.rest.get() });
    }
}

/// 표시기 뷰 `b` 안의 점 `p`가 원(알약) 안인가(가장자리에서 1pt 여유).
fn indicator_hit(b: NSRect, p: NSPoint) -> bool {
    let shape = rect(b.origin.x + IND_PAD, b.origin.y + IND_PAD, (b.size.width - 2.0 * IND_PAD).max(0.0), (b.size.height - 2.0 * IND_PAD).max(0.0));
    let r = shape.size.height / 2.0;
    if r <= 0.0 {
        return false;
    }
    // 알약: 가운데 선분에서의 거리가 반지름 안
    let cy = shape.origin.y + r;
    let x0 = shape.origin.x + r;
    let x1 = (shape.origin.x + shape.size.width - r).max(x0);
    let dx = if p.x < x0 { x0 - p.x } else if p.x > x1 { p.x - x1 } else { 0.0 };
    let dy = p.y - cy;
    dx * dx + dy * dy <= (r + 1.0) * (r + 1.0)
}

impl HoverView {
    fn new(mtm: MainThreadMarker, frame: NSRect, role: isize, index: isize) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars { role: Cell::new(role), index: Cell::new(index) });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        // SAFETY: 표준 NSTrackingArea. activeAlways(0x80)라 앱이 뒤에 있어도, inVisibleRect(0x200)라 크기가 바뀌어도 따라간다.
        unsafe {
            let a: Allocated<AnyObject> = msg_send![class!(NSTrackingArea), alloc];
            let area: Retained<AnyObject> = msg_send![a, initWithRect: frame, options: 0x1usize | 0x80 | 0x200, owner: &*view, userInfo: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&*view, addTrackingArea: &*area];
        }
        view
    }
}

define_class! {
    /// 단추와 지연 호출을 받는 객체(메인 스레드에 하나).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct Controller;

    impl Controller {
        #[unsafe(method(openCheck:))]
        fn open_check(&self, _o: Option<&AnyObject>) {
            open_check();
        }

        #[unsafe(method(closeCheck:))]
        fn close_check(&self, _o: Option<&AnyObject>) {
            close_check();
        }

        #[unsafe(method(logIndicator:))]
        fn log_indicator(&self, _o: Option<&AnyObject>) {
            if let Some(w) = with_ui(|u| u.indicators.first().map(|i| i.window.clone())) {
                if let Some(r) = indicator_screen_rect(&w) {
                    log_rect("indicator", r);
                }
            }
        }

        #[unsafe(method(finishFold:))]
        fn finish_fold(&self, _o: Option<&AnyObject>) {
            finish_fold();
        }

        #[unsafe(method(releaseCheck:))]
        fn release_check(&self, _o: Option<&AnyObject>) {
            release_check();
        }

        #[unsafe(method(sweepMovedTabs:))]
        fn sweep_moved_tabs(&self, _o: Option<&AnyObject>) {
            sweep_moved_tabs();
        }

        #[unsafe(method(installIndicator:))]
        fn install_indicator(&self, window: &AnyObject) {
            install_indicator(window as *const AnyObject as *mut AnyObject);
        }

        #[unsafe(method(endPressed:))]
        fn end_pressed(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            end_workspace_at(tag);
        }

        #[unsafe(method(releaseRetired:))]
        fn release_retired(&self, _o: Option<&AnyObject>) {
            let gone: Vec<Overlay> = RETIRED.with(|r| std::mem::take(&mut *r.borrow_mut()));
            drop(gone);
        }

        /// 닫기 단추: 덮는 화면 오른쪽 위의 것(tag 1)과 직접 조작 중 막대의 것. 덮는 화면만 닫는다(조종권과 작업공간은 그대로다).
        #[unsafe(method(overlayClosePressed:))]
        fn overlay_close_pressed(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            close_overlay(true, if tag == CLOSE_TAG_CORNER { "close button (top right)" } else { "close button (control bar)" });
        }

        /// 효과의 시계(`fx_clock_start`)가 울렸다.
        #[unsafe(method(fxTick:))]
        fn fx_tick(&self, _o: Option<&AnyObject>) {
            fx_tick();
        }

        /// 미뤄 둔 페이지 밝기 재기(`overlay_sample_luma`).
        #[unsafe(method(overlayLumaLater:))]
        fn overlay_luma_later(&self, _o: Option<&AnyObject>) {
            overlay_sample_luma(true);
            fx_kick();
        }

        /// 덮는 화면이 가려지거나 다시 보인다(덮은 창의 최소화, 앱 숨기기, 다른 공간 포함): 효과와 화면 받기를 멈추거나 다시 켠다.
        #[unsafe(method(overlayOcclusionChanged:))]
        fn overlay_occlusion_changed(&self, _note: &AnyObject) {
            fx_kick();
            sync_stream_pause();
        }

        /// 미뤄 둔(또는 건너뛴) 효과 한 장(`fx_redraw_soon`).
        #[unsafe(method(fxRedraw:))]
        fn fx_redraw(&self, _o: Option<&AnyObject>) {
            fx_redraw();
        }

        /// 손쉬운 사용 화면 설정(동작 줄이기)이 바뀌었다.
        #[unsafe(method(motionSettingChanged:))]
        fn motion_setting_changed(&self, _note: &AnyObject) {
            motion_setting_changed();
        }

        /// 끌어 놓은 막대를 놓을 수 있는 자리로 옮길 때가 됐다(`bar_moved`).
        #[unsafe(method(barSettle:))]
        fn bar_settle(&self, _o: Option<&AnyObject>) {
            bar_settle_now();
        }

        /// 조종권 막대의 '직접 조작하기'·'AI에게 돌려주기'.
        #[unsafe(method(barButtonPressed:))]
        fn bar_button_pressed(&self, _sender: &AnyObject) {
            bar_button_pressed();
        }

        /// 조종권 막대의 '중지': 확인 창을 띄운다.
        #[unsafe(method(barStopPressed:))]
        fn bar_stop_pressed(&self, _sender: &AnyObject) {
            bar_stop_pressed();
        }

        /// 조종권 막대를 사용자가 끌어 옮겼다(덮는 화면이 함께 옮긴 것은 자리가 그대로다).
        #[unsafe(method(barMoved:))]
        fn bar_moved(&self, _note: &AnyObject) {
            bar_moved();
        }

        /// 직접 조작 중인 작업공간 창이 옮겨지거나 크기·배율이 바뀌었다: 막대와 가장자리 빛 판을 따라 놓는다.
        #[unsafe(method(takeOverWindowChanged:))]
        fn take_over_window_changed(&self, _note: &AnyObject) {
            place_bar();
            place_take_over_glow();
        }

        /// 표시기가 붙은 창의 크기·전체 화면이 바뀌었다: 전체 화면이면 표시기를 숨기고, 아니면 탭 줄 높이 가운데에 다시 놓는다.
        #[unsafe(method(indicatorWindowChanged:))]
        fn indicator_window_changed(&self, note: &AnyObject) {
            let w: *mut AnyObject = unsafe { msg_send![note, object] };
            let name: Retained<NSString> = unsafe { msg_send![note, name] };
            indicator_window_changed(w, fs_note(&name.to_string()));
        }

        /// 전체 화면 전환이 끝났다는 알림이 오지 않은 창(전환 실패)도 `FS_TRANSITION_MAX`초 뒤에는 창 상태대로 표시기를 맞춘다.
        #[unsafe(method(indicatorFsSettle:))]
        fn indicator_fs_settle(&self, _o: Option<&AnyObject>) {
            indicator_fs_settle();
        }

        #[unsafe(method(overlaySyncLater:))]
        fn overlay_sync_later(&self, _o: Option<&AnyObject>) {
            overlay_sync();
        }

        #[unsafe(method(placeIndicators:))]
        fn place_indicators(&self, _o: Option<&AnyObject>) {
            let windows: Vec<Retained<AnyObject>> = with_ui(|u| u.indicators.iter().map(|i| i.window.clone()).collect());
            for w in windows {
                place_indicator_of(Retained::as_ptr(&w) as *mut AnyObject);
            }
        }

        /// 고리를 계속 돌리는 시간(`IND_RUN_HOLD`)이 끝났거나, 사라진 호의 회전을 거둘 때가 됐다(`refresh`).
        #[unsafe(method(indicatorHoldTick:))]
        fn indicator_hold_tick(&self, _o: Option<&AnyObject>) {
            refresh();
        }

        /// 덮는 화면이 열린 동안 0.5초마다: AI 커서를 오래된 동작이면 거두고, 막대의 기다림·오류 표시를 끝낸다.
        #[unsafe(method(overlayTick:))]
        fn overlay_tick(&self, _o: Option<&AnyObject>) {
            overlay_tick();
        }

        /// 덮는 화면의 주인 창이 크기·전체 화면·배율을 바꿨다.
        #[unsafe(method(overlayParentChanged:))]
        fn overlay_parent_changed(&self, note: &AnyObject) {
            let name: Retained<NSString> = unsafe { msg_send![note, name] };
            // 크기를 바꾸는 동안에는 자리만 맞추고, 다 바꾼 뒤에 받는 화면의 크기를 다시 본다
            overlay_relayout(name.to_string() != "NSWindowDidResizeNotification");
        }

        #[unsafe(method(overlayParentWillClose:))]
        fn overlay_parent_will_close(&self, _note: &AnyObject) {
            close_overlay(false, "its window closed");
        }

        /// 덮은 창이 키 창이 됐다(앱을 다시 앞으로 가져왔다, 창 메뉴에서 골랐다): 키 입력이 덮는 화면 밑의 숨은 페이지로 가지 않게 덮는 화면을 키 창으로 둔다.
        /// 직접 조작 중이면 사용자가 조작하는 작업공간 창을 키 창으로 둔다.
        #[unsafe(method(overlayParentBecameKey:))]
        fn overlay_parent_became_key(&self, _note: &AnyObject) {
            let target = UI.with(|u| {
                u.try_borrow().ok().and_then(|u| u.overlay.as_ref().map(|o| match &o.take {
                    Some(t) => t.window.clone(),
                    None => any(&o.win),
                }))
            });
            if let Some(win) = target {
                unsafe {
                    let _: () = msg_send![&*win, makeKeyWindow];
                }
            }
        }
    }
}

define_class! {
    /// 사용자 창을 덮는 작업공간 화면의 창. 테두리 없는 창은 기본으로 키 창이 될 수 없어, 사용자가 열었을 때 Esc를 받도록 키 창이 되게 한다.
    /// 키 입력은 페이지로 보내지 않는다(보기 전용): 다루지 않는 키를 삼켜 경고음도 내지 않는다. Esc·단축키는 키 감시(`install_key_monitor`)가 먼저 받고,
    /// 감시를 거치지 않은 단축키도 `performKeyEquivalent:`가 같은 규칙(`overlay_key`)으로 받는다: 메뉴(응답 체인)를 타고 밑의 브라우저 창에 닿지 않게.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    pub struct OverlayWindow;

    impl OverlayWindow {
        /// 직접 조작 중에는 키 창이 되지 않는다: 키 입력은 사용자가 조작하는 작업공간 창의 것이다.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> Bool {
            let taking = UI.with(|u| u.try_borrow().map(|u| u.overlay.as_ref().is_some_and(|o| o.take.is_some())).unwrap_or(false));
            Bool::new(!taking)
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> Bool {
            Bool::NO
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, _event: &AnyObject) {}

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &AnyObject) -> Bool {
            // AppKit이 키 창이 아닌 창에도 단축키를 물어볼 수 있다: 덮는 화면이나 덮은 창에 키 입력이 있을 때만 가로챈다(다른 창의 Cmd-W는 그 창의 것이다)
            let parent = UI.with(|u| u.try_borrow().ok().and_then(|u| u.overlay.as_ref().map(|o| o.parent.clone())));
            let focused = unsafe {
                let me: Bool = msg_send![self, isKeyWindow];
                me.as_bool() || parent.is_some_and(|p| {
                    let k: Bool = msg_send![&*p, isKeyWindow];
                    k.as_bool()
                })
            };
            if !focused {
                return unsafe { msg_send![super(self), performKeyEquivalent: event] };
            }
            match overlay_key_of_event(event) {
                OverlayKey::Close => {
                    close_overlay(true, "key equivalent");
                    Bool::YES
                }
                OverlayKey::Swallow => Bool::YES,
                OverlayKey::Pass | OverlayKey::Plain => unsafe { msg_send![super(self), performKeyEquivalent: event] },
            }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            close_overlay(true, "escape");
        }
    }
}

// ---- 상태 ----

#[derive(Clone)]
struct Ind {
    window: Retained<AnyObject>,
    /// 원: 창 틀 뷰(콘텐츠 뷰의 부모) 위, 자리(`accessory`)의 가운데·탭 줄 높이 가운데에 놓는다(`place_indicator`).
    view: Retained<HoverView>,
    /// 오른쪽 titlebar accessory: 원이 놓일 가로 자리를 잡는다. 누름은 받지 않는다(`PassView`).
    accessory: Retained<AnyObject>,
    slot: Retained<AnyObject>,
    /// 원 안의 숫자.
    label: Retained<AnyObject>,
    /// 원 안쪽 가장자리의 옅은 고리(`track`)와 확인이 필요할 때 숨 쉬는 연보라 고리(`pulse`), 둘 다 `CAShapeLayer`.
    track: Retained<AnyObject>,
    pulse: Retained<AnyObject>,
    /// 실행 중 고리 위를 도는 꼬리 달린 호: 원뿔 그라데이션(`sweep`, `CAGradientLayer`)을 돌리고, 그 위 층(`sweep_host`)을 고리 모양 마스크(`sweep_mask`)로 자른다.
    /// 마스크는 돌지 않으므로 세 자리 숫자의 알약 모양도 흔들리거나 잘리지 않는다. 나타나고 사라질 때는 `sweep_host`의 투명도만 바꾼다.
    sweep_host: Retained<AnyObject>,
    sweep_mask: Retained<AnyObject>,
    sweep: Retained<AnyObject>,
    /// 마지막으로 맞춘 고리의 크기와 상태(`apply_indicator_ring`).
    ring: RingApplied,
    /// 창의 전체 화면 전환이 시작된 때(`NSWindowWillEnter/ExitFullScreenNotification`). 전환이 끝나면(`Did…`) 없다(`fs_since_after`).
    fs_since: Option<Instant>,
}

/// 덮는 화면의 모양. AI가 조종하면 페이지가 조금 어두워지고 가장자리에 빛과 점 격자가 흐르며, 사용자가 조종하면 어둡게 하지 않고 창 둘레에 옅은 테두리만 남는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Preset {
    /// AI가 조종하고 명령이 실행 중이다.
    Working,
    /// AI가 조종하지만 실행 중인 명령이 없다: 같은 효과를 옅고 느리게, 빛이 숨 쉰다.
    Idle,
    /// 사용자가 조종한다.
    User,
    /// 사용자가 AI 작업을 중지했다.
    Stopped,
}

/// 덮는 화면의 효과 상태와 그 효과를 놓을 자리(마지막으로 맞춘 것), 마지막으로 그린 때.
/// 효과는 한 벌이다: 보기 전용 화면에서는 덮는 화면의 판에, 직접 조작 중에는 작업공간 창 위의 가장자리 빛 판에 그린다(`fx_place`).
/// 그래서 직접 조작을 시작하거나 끝낼 때 빛의 흐름이 끊기지 않고 모양만 옮겨 간다.
struct FxRun {
    state: crate::overlay_fx::FxState,
    /// 덮는 화면의 자리(`overlay_relayout`)와 직접 조작 창의 자리(`held_geometry`, 직접 조작 중에만).
    geo: Option<crate::overlay_fx::Geometry>,
    held_geo: Option<crate::overlay_fx::Geometry>,
    drawn_at: Option<Instant>,
    /// 아직 화면에 보이지 않은 장(있으면 다음 장은 건너뛴다)과, 마지막으로 그린 장이 아무것도 없는 빈 장이었는가.
    gate: crate::overlay_fx::FrameGate,
    blank_drawn: bool,
    /// 페이지 밝기 격자를 마지막으로 잰 때(`overlay_sample_luma`)와, 너무 잦아 미뤄 둔 재기가 있는가.
    luma_at: Option<Instant>,
    luma_later: bool,
}

/// 페이지 밝기 격자를 다시 재는 최소 간격(초): 화면은 초당 수십 장 올 수 있다.
const LUMA_EVERY: f64 = 0.25;

/// 조종권 막대의 상태 단추.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarAction {
    TakeOver,
    Return,
}

/// 덮는 화면 아래 가운데의 조종권 막대(어두운 반투명 판). 덮는 화면의 자식 창이고, 직접 조작 중에는 그 작업공간 창의 자식 창이다.
#[derive(Clone)]
struct Bar {
    win: Retained<AnyObject>,
    handle: Retained<AnyObject>,
    icon: Retained<AnyObject>,
    /// 아이콘 둘레의 실행 표시: 옅은 고리(`spin_track`)와 그 위를 도는 꼬리 달린 호(`spin_arc`, 원뿔 그라데이션을 고리 모양으로 자른 층).
    spinner: Retained<AnyObject>,
    spin_track: Retained<AnyObject>,
    spin_arc: Retained<AnyObject>,
    /// 마지막으로 맞춘 실행 표시(`Spin`)와 동작 줄이기: 같으면 애니메이션을 다시 붙이지 않는다.
    spin_applied: std::rc::Rc<Cell<Option<(Spin, bool)>>>,
    title: Retained<AnyObject>,
    status: Retained<AnyObject>,
    message: Retained<AnyObject>,
    button: Retained<AnyObject>,
    stop: Retained<AnyObject>,
    close: Retained<AnyObject>,
}

/// 막대 아이콘 둘레의 실행 표시.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spin {
    /// 명령이 실행 중이다: 꼬리 달린 호가 돈다.
    Running,
    /// AI가 다음 명령을 기다린다: 옅은 고리가 천천히 숨 쉰다.
    Waiting,
    /// 보이지 않는다(사용자가 조종한다, 중지했다).
    Hidden,
}

/// 직접 조작: 덮은 창 자리에 띄운 작업공간 창과 그 창 안의 가장자리 빛 판.
#[derive(Clone)]
struct TakeOver {
    window: Retained<AnyObject>,
    /// 작업공간 창의 창 틀 뷰, 콘텐츠 뷰(크로미움의 탭 줄·페이지) 바로 위에 얹은 판(`PassView`, 누름은 밑으로 통과): 덮는 화면과 같은 셰이더로
    /// 가장자리 빛만 그린다(`Look::Held`). 창 안의 뷰라서 창과 함께 움직이고 커지며(전체 화면 Space 포함), 창이 숨으면 함께 숨고,
    /// 그 창의 자식 창(권한 말풍선, 선택 목록)·팝업 창·조종권 막대는 언제나 그 위에 있다. 창 틀 뷰가 없으면 None.
    glow: Option<Retained<AnyObject>>,
    /// 그 판의 `CAMetalLayer`(Metal을 쓸 수 없으면 None: 빛 없이 직접 조작한다).
    glow_layer: Option<Retained<AnyObject>>,
}

/// AI 커서(흰 화살표와 말풍선)와 누른 자리의 물결을 그리는 층들.
#[derive(Clone)]
struct Cursor {
    /// 화살표 끝이 원점인 묶음 층. 이 층의 자리를 옮겨 커서를 움직인다.
    group: Retained<AnyObject>,
    arrow: Retained<AnyObject>,
    pill: Retained<AnyObject>,
    text: Retained<AnyObject>,
}

/// 사용자 창을 덮는 작업공간 화면.
#[derive(Clone)]
struct Overlay {
    /// 덮는 사용자 창(이 창의 자식 창이다).
    parent: Retained<AnyObject>,
    win: Retained<OverlayWindow>,
    /// 보여 주는 작업공간의 이름과 id: 같은 이름으로 다시 만든 작업공간은 다른 id다.
    ws: String,
    ws_id: String,
    root: Retained<AnyObject>,
    /// 밑의 사용자 창을 흐리게 가리는 바탕.
    effect: Retained<AnyObject>,
    stage: Retained<HoverView>,
    image: Retained<AnyObject>,
    placeholder: Retained<AnyObject>,
    /// 화면 칸 위의 판(누름은 통과): AI 커서와 누른 자리의 물결 고리.
    cursor_view: Retained<AnyObject>,
    cursor: Cursor,
    /// 덮는 화면 전체 위, AI 커서 밑의 판(누름은 통과): 효과를 그리는 `CAMetalLayer`(`fx_layer`, Metal을 쓸 수 없으면 없다)와 그 상태.
    fx_view: Retained<AnyObject>,
    fx_layer: Option<Retained<AnyObject>>,
    fx: std::rc::Rc<RefCell<FxRun>>,
    /// 오른쪽 위의 닫기 단추(어두운 유리 원과 그 안의 단추).
    close_box: Retained<AnyObject>,
    /// 보기 전용 안내(막대 위).
    caption: Retained<AnyObject>,
    bar: Bar,
    /// 받은 화면의 크기: 화면 칸을 그 비율에 맞춘다.
    image_size: Option<(f64, f64)>,
    /// 지금 화면 받기가 보이는 탭(대상 id)과 그 화면의 메타데이터: AI 커서의 자리를 정한다.
    frame_tab: Option<String>,
    meta: Option<FrameMeta>,
    /// 마지막으로 맞춘 (효과 모양, 동작 줄이기): 모양은 작업공간 상태와 직접 조작 중인가로 정한다(`fx_look`).
    applied: Option<(crate::overlay_fx::Look, bool)>,
    /// 작업공간이 잠깐 상태 목록에서 빠져 기다리는 중.
    waiting: bool,
    /// AI 커서: 본 동작 번호(처음 본 것은 이미 지난 동작으로 친다), 그 번호가 바뀐 때, 커서를 마지막으로 둔 자리(화면 칸 좌표).
    seq_seen: Option<Option<u64>>,
    seq_at: Option<Instant>,
    cursor_at: Option<NSPoint>,
    /// 직접 조작 중이면 그 창.
    take: Option<TakeOver>,
    /// 직접 조작 화면을 띄우지 못한 조종권 상태와 실패 횟수: 점점 길게 기다리며 다시 해 본다(`take_retry_due`).
    take_retry: Option<TakeRetry>,
    /// 사용자가 '직접 조작하기'를 누른 때: 그 직후에 사용자가 가져간 조종권으로 띄우는 작업공간 창은 키 창이 된다(`take_over_makes_key`).
    /// AI가 넘겨주거나 권한 요청으로 넘어온 조종권에는 쓰지 않는다.
    user_asked: Option<Instant>,
    /// 'AI에게 돌려주기'로 작업공간 창을 먼저 다시 숨기고 에이전트의 새 상태를 기다리는 중: 그동안 옛 상태로 다시 띄우지 않는다.
    handing_back: Option<Instant>,
    /// 이 덮는 화면이 깨우라고 한 멈춘 탭들: 한 번만 깨운다(`tab_to_wake`).
    woken: Vec<String>,
    /// 사용자가 막대를 기본 자리에서 옮긴 거리.
    bar_offset: (f64, f64),
    /// 막대의 상태 단추를 누르고 상태가 바뀌기를 기다리는 중(누른 단추, 누른 때).
    pending: Option<(BarAction, Instant)>,
    /// 막대에 잠깐 보이는 오류(글, 보인 때).
    error: Option<(String, Instant)>,
}

struct WorkspaceList {
    win: Retained<AnyObject>,
    document: Retained<AnyObject>,
    /// 목록 창 좌표. 부모 창을 옮겨도 두 패널의 간격이 유지된다.
    preview: NSRect,
}

struct Panel {
    win: Retained<AnyObject>,
    name: Option<Retained<AnyObject>>,
    image: Option<Retained<AnyObject>>,
    placeholder: Option<Retained<AnyObject>>,
    note: Option<Retained<AnyObject>>,
}

struct Stream {
    ws: String,
    generation: u64,
    /// 요청한 최대 크기(픽셀).
    size: (u32, u32),
    handle: PreviewHandle,
    /// 그리는 곳이 보이지 않아 화면 받기를 멈춰 두었다(`sync_stream_pause`).
    paused: bool,
    slot: Arc<FrameSlot>,
    started: Instant,
    frames: u64,
    first_logged: bool,
    window_start: Instant,
    window_frames: u64,
    window_bytes: usize,
    /// 마지막으로 받은 화면: 패널이 화면보다 늦게 만들어져도(변하지 않는 페이지는 새 화면이 오지 않는다) 바로 그린다.
    last: Option<Vec<u8>>,
    /// 보여 줄 탭이 없다는 알림을 받았다: 패널을 만들 때 빈 상태를 보인다.
    empty: bool,
}

#[derive(Default)]
struct Ui {
    snap: UiSnapshot,
    controller: Option<Retained<Controller>>,
    indicators: Vec<Ind>,
    /// 마우스가 들어와 있는 뷰들: (역할, 번호).
    inside: Vec<(isize, isize)>,
    /// 펼쳐진 것: 열어 준 표시기 창과 두 패널.
    open_window: Option<Retained<AnyObject>>,
    list: Option<WorkspaceList>,
    preview: Option<Panel>,
    /// 미리보기가 보여 주는 작업공간.
    preview_ws: Option<String>,
    /// 목록에서 마우스가 있는 행.
    hover_row: isize,
    /// 단추 번호(tag)와 목록의 행 번호가 가리키는 작업공간 이름: 목록을 만들 때 행마다 적어 둔다. 행을 누르거나 올렸을 때 지금 상태의 순서가 아니라 이 이름으로 찾는다.
    button_names: Vec<String>,
    /// 목록 행의 둘째 줄(상태·탭 수·제목) 글자 칸: 상태가 바뀌면 그 자리에서 고친다.
    row_subs: Vec<Retained<AnyObject>>,
    /// 미리보기의 화면 받기. 미리보기가 덮는 화면과 같은 작업공간을 보이면 없다(덮는 화면의 것을 함께 쓴다).
    stream: Option<Stream>,
    /// 창을 덮는 작업공간 화면(열려 있으면, 앱에 하나).
    overlay: Option<Overlay>,
    /// 덮는 화면의 화면 받기.
    overlay_stream: Option<Stream>,
    generation: u64,
    opened_at: Option<Instant>,
    monitor_installed: bool,
    last_logged: Option<(usize, u32, usize)>,
    /// 끝난 작업공간 id와 그 창을 본 횟수: 그 창에 남은 탭을 잠시 뒤에 본다(`release_check`).
    ended: Vec<(String, u32)>,
    /// 멈춘 탭의 저장된 화면: 탭마다 읽어 둔 것과 진짜 화면 대신 보이고 있는 것(`saved_screen`).
    saved: SavedScreens,
    /// 직접 조작을 띄운 작업공간 id들: 그 작업공간의 팝업(로그인 창)이 보이고 있을 수 있다. 직접 조작 창이 먼저 닫혀도(마지막 탭을 닫았다)
    /// 조종권이 돌아가거나 덮는 화면을 닫을 때 그 팝업을 다시 숨긴다(`popups_to_hide`).
    popup_ws: Vec<String>,
    /// 표시기 고리의 유지 상태: 실행 중이었다가 멈추면 그 시점부터 `IND_RUN_HOLD` 동안 계속 돌린다(`held_running`).
    run_hold: RunHold,
}

/// 직접 조작을 띄웠다: 작업공간 `ws_id`의 팝업이 보일 수 있다.
fn note_popup_ws(list: &mut Vec<String>, ws_id: &str) {
    if !list.iter().any(|w| w == ws_id) {
        list.push(ws_id.to_string());
    }
}

/// 팝업을 다시 숨길 작업공간 id들. `returned`면(그 작업공간의 조종권이 돌아갔다) 그 작업공간 하나를, 아니면(덮는 화면을 닫는다, `overlay_ws`의 것)
/// 기록된 모든 작업공간과 덮는 화면의 작업공간을 돌려주고 기록에서 지운다. 직접 조작 창이 이미 없어도 작업공간으로 찾으므로 빠뜨리지 않는다.
fn popups_to_hide(list: &mut Vec<String>, overlay_ws: &str, returned: bool) -> Vec<String> {
    if returned {
        list.retain(|w| w != overlay_ws);
        return vec![overlay_ws.to_string()];
    }
    let mut out = std::mem::take(list);
    note_popup_ws(&mut out, overlay_ws);
    out
}

thread_local! {
    static UI: RefCell<Ui> = RefCell::new(Ui { hover_row: -1, ..Default::default() });
}

fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> R {
    UI.with(|u| f(&mut u.borrow_mut()))
}

fn hovered_indicator() -> bool {
    UI.with(|u| u.try_borrow().map(|u| u.inside.iter().any(|(r, _)| *r == ROLE_INDICATOR)).unwrap_or(false))
}

fn hovered_row() -> isize {
    UI.with(|u| u.try_borrow().map(|u| u.hover_row).unwrap_or(-1))
}

/// 덮는 화면이 이 사용자 창을 덮고 있는가: 그 창의 표시기는 덮는 화면 밑에 있어 마우스를 올리거나 누를 수 없다(다른 창의 표시기는 그대로 쓴다).
fn is_covered(w: *const AnyObject) -> bool {
    !w.is_null() && UI.with(|u| u.try_borrow().map(|u| u.overlay.as_ref().is_some_and(|o| std::ptr::eq(Retained::as_ptr(&o.parent), w))).unwrap_or(false))
}

/// 화면 좌표 `p`에서 맨 위에 보이는 창이 표시기 창 `w`이거나 우리 목록·미리보기 패널인가. 다른 창(다른 사용자 창, 다른 앱 창)이 표시기를 덮고 있으면
/// 그 표시기는 마우스 아래에 없다: 패널은 떠 있는 층에 뜨므로(`make_panel`) 덮인 표시기가 펼치면 앞의 창 위로 패널이 나와 클릭을 가로챈다.
fn indicator_on_top(w: *const AnyObject, p: NSPoint) -> bool {
    if w.is_null() {
        return false;
    }
    // SAFETY: 표준 NSWindow 메시지(메인 스레드).
    unsafe {
        let top: isize = msg_send![class!(NSWindow), windowNumberAtPoint: p, belowWindowWithWindowNumber: 0isize];
        let own: isize = msg_send![w, windowNumber];
        if top == own {
            return true;
        }
        let panels = with_ui(|u| [u.list.as_ref().map(|l| l.win.clone()), u.preview.as_ref().map(|l| l.win.clone())]);
        panels.iter().flatten().any(|pw| {
            let n: isize = msg_send![&**pw, windowNumber];
            n == top
        })
    }
}

thread_local! {
    /// 덮는 화면이 닫힌 뒤 잠시 붙들어 두는 것: 닫기 단추·키 처리처럼 그 창의 메서드 안에서 닫았을 때 그 메서드가 끝나기 전에 창이 풀리지 않게 한다(`releaseRetired:`).
    static RETIRED: RefCell<Vec<Overlay>> = const { RefCell::new(Vec::new()) };
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("agent_ui runs on the main thread")
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// 어떤 Objective-C 객체든 `AnyObject`로 붙든다.
fn any<T: objc2::Message>(r: &Retained<T>) -> Retained<AnyObject> {
    // SAFETY: 모든 Objective-C 객체는 AnyObject다.
    unsafe { Retained::cast_unchecked::<AnyObject>(r.clone()) }
}

fn controller() -> Retained<Controller> {
    if let Some(c) = with_ui(|u| u.controller.clone()) {
        return c;
    }
    let c: Retained<Controller> = unsafe { msg_send![super(Controller::alloc(mtm()).set_ivars(())), init] };
    with_ui(|u| u.controller = Some(c.clone()));
    install_key_monitor();
    // 동작 줄이기를 켜거나 끄면 표시기와 덮는 화면이 다음 상태를 기다리지 않고 바로 따른다(`motion_setting_changed`).
    // SAFETY: 표준 NSWorkspace·NSNotificationCenter 메시지, 메인 스레드. 컨트롤러는 앱이 끝날 때까지 산다(한 번만 만든다).
    unsafe {
        let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        let center: *mut AnyObject = msg_send![ws, notificationCenter];
        let _: () = msg_send![center, addObserver: &*c, selector: sel!(motionSettingChanged:), name: NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification, object: std::ptr::null::<AnyObject>()];
    }
    c
}

fn schedule(selector: Sel, after: f64) {
    let c = controller();
    // SAFETY: 표준 NSObject 지연 호출.
    unsafe {
        let _: () = msg_send![class!(NSObject), cancelPreviousPerformRequestsWithTarget: &*c, selector: selector, object: std::ptr::null::<AnyObject>()];
        let _: () = msg_send![&*c, performSelector: selector, withObject: std::ptr::null::<AnyObject>(), afterDelay: after];
    }
}

fn cancel(selector: Sel) {
    let c = controller();
    // SAFETY: 표준 NSObject 지연 호출 취소.
    unsafe {
        let _: () = msg_send![class!(NSObject), cancelPreviousPerformRequestsWithTarget: &*c, selector: selector, object: std::ptr::null::<AnyObject>()];
    }
}

// ---- 외부에서 부르는 곳 ----

/// 사용자 창이 표시됐다(`hidden_ws`의 표시 후크): 표시기를 붙인다. 이미 붙었으면 아무것도 하지 않는다.
pub fn user_window_shown(w: *mut AnyObject) {
    if w.is_null() {
        return;
    }
    // SAFETY: 표준 NSWindow 메시지.
    let ok = unsafe {
        let mask: usize = msg_send![w, styleMask];
        let child: *mut AnyObject = msg_send![w, parentWindow];
        let panel: Bool = msg_send![w, isKindOfClass: class!(NSPanel)];
        // NSWindowStyleMaskTitled, NSWindowStyleMaskFullSizeContentView
        wants_indicator(mask & 1 != 0, mask & (1 << 15) != 0, !child.is_null(), panel.as_bool())
    };
    if !ok || with_ui(|u| u.indicators.iter().any(|i| Retained::as_ptr(&i.window) as *mut AnyObject == w)) {
        return;
    }
    // 크로미움이 창을 다 꾸민 뒤에 붙인다
    let c = controller();
    unsafe {
        let _: () = msg_send![&*c, performSelector: sel!(installIndicator:), withObject: w, afterDelay: 0.05f64];
    }
}

/// 이 창에 표시기를 붙이는가: 제목 막대가 있는 최상위 일반 창(자식 창·패널이 아님)이고, 크로미움이 제목 막대 자리까지 직접 그리는 창(탭 줄이 있는 창)이다.
/// 크로미움은 탭 줄이 있는 창만 콘텐츠를 제목 막대 밑까지 넓히고(`NSWindowStyleMaskFullSizeContentView`, `full_size_content`) 탭 줄을 그 자리에 그린다.
/// 사이트가 `window.open`으로 연 팝업처럼 탭 줄이 없는 창은 이 비트가 없고 AppKit이 제목 막대와 제목 글자를 그린다.
/// 그런 창에 titlebar accessory를 붙이면(숨긴 것이어도) AppKit이 제목 글자를 신호등 자리로 옮겨 좁게 놓아 제목이 신호등과 겹친다
/// (2026-11-25 사용자 제보: 팝업 창 제목 첫 글자가 가려짐. 같은 팝업을 크롬 155는 신호등 오른쪽에 온전히 그린다).
/// 팝업은 사이트가 잠깐 여는 창이라 표시기가 없어도 된다: 작업공간은 탭 줄이 있는 사용자 창의 표시기로 본다.
fn wants_indicator(titled: bool, full_size_content: bool, child: bool, panel: bool) -> bool {
    titled && full_size_content && !child && !panel
}

/// 에이전트의 새 상태(UI 스레드).
pub fn update(snap: UiSnapshot) {
    let (changed, gone, returned, saved_gone) = with_ui(|u| {
        let changed = u.snap != snap;
        // 작업공간 id로 본다: 끝나자마자 같은 이름으로 다시 만들어진 작업공간도 끝난 것은 끝난 것이다
        let gone: Vec<String> = u.snap.workspaces.iter().map(|w| w.id.clone()).filter(|id| !snap.workspaces.iter().any(|w| &w.id == id)).collect();
        let returned = control_returned(&u.snap, &snap);
        // 저장된 화면을 보이던 탭이 작업공간에서 빠졌다(닫혔다): 그 화면을 거둔다
        let tabs: Vec<(String, Vec<String>)> = snap.workspaces.iter().map(|w| (w.name.clone(), w.tabs.iter().map(|t| t.id.clone()).collect())).collect();
        let saved_gone = u.saved.tabs_changed(&tabs);
        u.snap = snap;
        for id in gone.iter() {
            if !u.ended.iter().any(|(x, _)| x == id) {
                u.ended.push((id.clone(), 0));
            }
        }
        (changed, !gone.is_empty(), returned, saved_gone)
    });
    // 조종권이 에이전트에게 돌아갔다: 그 작업공간에 떠 있던 권한 요청 창은 다음에 넘어올 때 고르지 않는다
    forget_returned_prompts(&returned);
    if saved_gone {
        tabripple_core::trace::log("agent-ui: the tab whose saved screen was shown left the workspace; showing the workspace's other frozen tab instead");
        repaint_saved();
    }
    if gone {
        // 끝난 작업공간의 탭이 다 닫힌 뒤에 본다: 그때도 탭이 남은 그 작업공간의 창은 사용자가 끌어 넣은 탭이나 다른 작업공간의 탭을 담고 있다
        schedule(sel!(releaseCheck:), 2.0);
    }
    if changed {
        refresh();
    }
    sweep_moved_tabs();
}

thread_local! {
    /// 지난 점검 때 탭마다 든 창과 창마다 사용자 창이었는지(`handler::workspace_tabs_moved_to_user_windows`).
    static SEEN_IN_WORKSPACE: RefCell<crate::handler::TabPlaces> = RefCell::new(crate::handler::TabPlaces::default());
}

/// 사용자가 작업공간 탭을 자기 창으로 옮겼으면 그 탭을 사용자 탭으로 돌린다(에이전트가 그 탭을 놓는다. 표시기에서도 빠진다).
/// 탭 끌기는 알림이 없어, 작업공간이 있는 동안 0.5초마다 본다.
fn sweep_moved_tabs() {
    let moved = SEEN_IN_WORKSPACE.with(|s| crate::handler::workspace_tabs_moved_to_user_windows(&mut s.borrow_mut()));
    if !moved.is_empty() {
        tabripple_core::trace::log(format!("agent-ui: the user moved {} workspace tab(s) into a user window; they become user tabs", moved.len()));
        crate::engine::user_moved_tabs_out(moved);
    }
    if with_ui(|u| !u.snap.workspaces.is_empty()) {
        schedule(sel!(sweepMovedTabs:), 0.5);
    }
}

/// 끝난 작업공간의 창을 어떻게 할지(`decide_ended_window`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum EndedWindow {
    /// 아직 정할 수 없다(대상 id를 모르는 탭, 닫히는 중인 탭이 있다): 잠시 뒤 다시 본다.
    Wait,
    /// 남은 탭이 없다: 창은 스스로 닫힌다.
    Leave,
    /// 남은 탭이 모두 살아 있는 다른 작업공간 하나의 것이다: 그 작업공간의 창이 된다(숨김·보임 상태는 그대로).
    Reown(String),
    /// 그 밖(사용자 탭이 있거나 여러 작업공간의 탭이 섞였다): 보이는 사용자 창이 된다.
    Release,
}

/// 끝난 작업공간 `owner`의 창에 남은 탭(`tabs`)을 보고 그 창을 어떻게 할지 정한다. `live`는 지금 살아 있는 작업공간 id들이다.
/// 주인이 없는 숨은 창은 남기지 않는다: 다른 작업공간 하나의 탭만 남았을 때만 그 작업공간의 창이 되고, 나머지는 모두 사용자 창이 된다.
/// `last`면(기다릴 만큼 기다렸다) 정할 수 없는 탭도 사용자 탭으로 보고 정한다.
fn decide_ended_window(owner: &str, tabs: &[crate::handler::TabOwner], live: &[String], last: bool) -> EndedWindow {
    use crate::handler::TabOwner;
    if tabs.is_empty() {
        return EndedWindow::Leave;
    }
    let unsure = |t: &TabOwner| match t {
        TabOwner::Unknown | TabOwner::Closing => true,
        TabOwner::Workspace(id) => id == owner || !live.contains(id),
        TabOwner::User => false,
    };
    if !last && tabs.iter().any(unsure) {
        return EndedWindow::Wait;
    }
    let mut ws: Vec<&String> = Vec::new();
    for t in tabs {
        match t {
            TabOwner::Workspace(id) if id != owner && live.contains(id) => {
                if !ws.contains(&id) {
                    ws.push(id);
                }
            }
            // 사용자 탭, 그리고 기다려도 정해지지 않은 탭
            _ => return EndedWindow::Release,
        }
    }
    match ws.as_slice() {
        [only] => EndedWindow::Reown((*only).clone()),
        _ => EndedWindow::Release,
    }
}

/// 끝난 작업공간의 창을 정리한다: 다른 작업공간 하나의 탭만 남은 창은 그 작업공간의 창으로 넘기고, 그 밖에 탭이 남은 창은 보이는 사용자 창으로 돌린다.
/// 아직 정할 수 없는 창이 있으면 잠시 뒤 다시 본다(여러 번 기다린 뒤에는 사용자 창으로 돌린다).
fn release_check() {
    const RETRY: f64 = 0.5;
    const LAST_TRY: u32 = 8;
    let (ended, live): (Vec<(String, u32)>, Vec<String>) = with_ui(|u| (std::mem::take(&mut u.ended), u.snap.workspaces.iter().map(|w| w.id.clone()).collect()));
    // 그 사이 다시 살아난 작업공간(탭이 다시 생겼다)의 창은 그 작업공간의 창으로 남는다
    let ended: Vec<(String, u32)> = ended.into_iter().filter(|(id, _)| !live.contains(id)).collect();
    if ended.is_empty() {
        return;
    }
    let ids: Vec<String> = ended.iter().map(|(id, _)| id.clone()).collect();
    let mut again: Vec<String> = Vec::new();
    for (w, owner, tabs) in crate::handler::windows_owned_by(&ids) {
        let tries = ended.iter().find(|(id, _)| *id == owner).map(|(_, n)| *n).unwrap_or(0);
        let decision = decide_ended_window(&owner, &tabs, &live, tries >= LAST_TRY);
        tabripple_core::trace::log(format!("agent-ui: workspace {owner} ended; its window holds {} tab(s) {tabs:?}: {decision:?}", tabs.len()));
        match decision {
            EndedWindow::Wait => {
                if !again.contains(&owner) {
                    again.push(owner);
                }
            }
            EndedWindow::Leave => {}
            EndedWindow::Reown(to) => hidden_ws::reown(w, &to),
            EndedWindow::Release => hidden_ws::release(w),
        }
    }
    if !again.is_empty() {
        with_ui(|u| {
            for (id, n) in ended.iter().filter(|(id, _)| again.contains(id)) {
                u.ended.push((id.clone(), n + 1));
            }
        });
        schedule(sel!(releaseCheck:), RETRY);
    }
}

// ---- 표시기 ----

/// 표시기가 제 창에서 받는 알림(`indicatorWindowChanged:`).
const INDICATOR_NOTES: [&str; 6] = [
    "NSWindowDidResizeNotification",
    "NSWindowWillEnterFullScreenNotification",
    "NSWindowDidEnterFullScreenNotification",
    "NSWindowWillExitFullScreenNotification",
    "NSWindowDidExitFullScreenNotification",
    "NSWindowDidChangeBackingPropertiesNotification",
];

fn install_indicator(w: *mut AnyObject) {
    let mtm = mtm();
    // 창이 이미 닫혔거나 숨은 창이 되었으면 붙이지 않는다
    if w.is_null() || hidden_ws::is_hidden(w) || with_ui(|u| u.indicators.iter().any(|i| Retained::as_ptr(&i.window) as *mut AnyObject == w)) {
        return;
    }
    let geo = indicator_geometry(1);
    let frame = rect(0.0, 0.0, geo.view_w, geo.view_h);
    let view = HoverView::new(mtm, frame, ROLE_INDICATOR, 0);
    // SAFETY: 표준 AppKit 뷰·accessory·CAShapeLayer 생성. 모두 메인 스레드.
    unsafe {
        let label: Retained<AnyObject> = msg_send![class!(NSTextField), labelWithString: &*ns("0")];
        let _: () = msg_send![&*label, setAlignment: 1isize];
        let ink = rgba(IND_INK.0, IND_INK.1, IND_INK.2, 1.0);
        let _: () = msg_send![&*label, setTextColor: &*ink];
        let _: () = msg_send![&*view, addSubview: &*label];
        // 고리는 뷰의 층 위에 직접 얹는다(AppKit이 그리는 원 위, 숫자 칸과는 겹치지 않는다)
        let _: () = msg_send![&*view, setWantsLayer: true];
        let host: *mut AnyObject = msg_send![&*view, layer];
        let track = shape_layer();
        let pulse = shape_layer();
        let (sweep_host, sweep_mask, sweep) = indicator_sweep_layers();
        if !host.is_null() {
            for l in [&track, &sweep_host, &pulse] {
                let _: () = msg_send![host, addSublayer: &**l];
            }
            // 흰 원이 밝은 탭 줄 위에서도 떠 보이게 옅은 그림자
            let shadow = rgba(0.0, 0.0, 0.0, 1.0);
            let _: () = msg_send![host, setShadowColor: cg(&shadow)];
            let _: () = msg_send![host, setShadowOpacity: 0.18f32];
            let _: () = msg_send![host, setShadowRadius: 1.5f64];
            let _: () = msg_send![host, setShadowOffset: NSSize { width: 0.0, height: -0.5 }];
        }
        // 가로 자리: 오른쪽 accessory가 잡는다. 그 안은 비워 두고(누름은 통과) 원은 창 틀 뷰 위에 따로 놓는다
        let slot = PassView::new(rect(0.0, 0.0, geo.view_w + 2.0 * IND_SIDE, IND_BAND_H));
        let acc_alloc: Allocated<AnyObject> = msg_send![class!(NSTitlebarAccessoryViewController), alloc];
        let accessory: Retained<AnyObject> = msg_send![acc_alloc, init];
        let _: () = msg_send![&*accessory, setView: &*slot];
        // NSLayoutAttributeRight
        let _: () = msg_send![&*accessory, setLayoutAttribute: 2isize];
        // 이미 전체 화면인 창에는 붙이지 않는다: 전체 화면을 빠져나올 때 붙인다(`apply_indicator_fs`)
        if !style_fullscreen(w) {
            let _: () = msg_send![w, addTitlebarAccessoryViewController: &*accessory];
        }
        let _: () = msg_send![&*view, setHidden: true];
        let content: *mut AnyObject = msg_send![w, contentView];
        let frame_view: *mut AnyObject = if content.is_null() { std::ptr::null_mut() } else { msg_send![content, superview] };
        if frame_view.is_null() {
            tabripple_core::trace::log("agent-ui: the window has no frame view; no indicator");
            return;
        }
        // NSWindowAbove: 탭 줄(콘텐츠 뷰)과 제목 막대 위
        let _: () = msg_send![frame_view, addSubview: &*view, positioned: 1isize, relativeTo: std::ptr::null::<AnyObject>()];
        let win: Retained<AnyObject> = Retained::retain(w).expect("window");
        let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
        let c = controller();
        for n in INDICATOR_NOTES {
            let _: () = msg_send![&*center, addObserver: &*c, selector: sel!(indicatorWindowChanged:), name: &*ns(n), object: w];
        }
        with_ui(|u| u.indicators.push(Ind { window: win, view, accessory, slot, label, track, pulse, sweep_host, sweep_mask, sweep, ring: RingApplied::default(), fs_since: None }));
    }
    tabripple_core::trace::log("agent-ui: indicator installed in a user window");
    refresh();
}

/// 표시기를 놓을 자리(창 좌표, 왼쪽 아래 원점). 세로는 탭 줄 높이 가운데(`row_center`: 크롬이 신호등 단추를 탭 줄 가운데에 둔다),
/// 가로는 accessory가 잡은 자리(`slot`, 창 좌표)의 가운데다. 둘을 알 수 없거나 엉뚱하면(전체 화면에서 신호등이 숨었다 등) 창 위쪽 오른쪽에 둔다.
fn indicator_place(win_w: f64, win_h: f64, row_center: Option<f64>, slot: Option<NSRect>, size: (f64, f64)) -> NSRect {
    const FALLBACK_FROM_TOP: f64 = 22.0;
    let cy = row_center.filter(|y| *y > win_h - 90.0 && *y < win_h - size.1 / 2.0 + 0.5).unwrap_or(win_h - FALLBACK_FROM_TOP);
    let cx = slot
        .filter(|r| r.size.width >= size.0 && r.origin.x >= win_w - 260.0 && r.origin.x + r.size.width <= win_w + 0.5)
        .map(|r| r.origin.x + r.size.width / 2.0)
        .unwrap_or(win_w - IND_SIDE - size.0 / 2.0);
    rect((cx - size.0 / 2.0).round(), (cy - size.1 / 2.0).round(), size.0, size.1)
}

/// 창 `w`의 표시기를 탭 줄 높이 가운데·accessory 자리 가운데에 놓는다.
fn place_indicator_of(w: *mut AnyObject) {
    let parts = with_ui(|u| u.indicators.iter().find(|i| Retained::as_ptr(&i.window) as *mut AnyObject == w).map(|i| (i.view.clone(), i.slot.clone(), i.window.clone(), i.fs_since)));
    let Some((view, slot, window, fs_since)) = parts else { return };
    // 전체 화면에서는 표시기가 숨어 있다: 크롬이 창 틀을 꾸리는 동안 창 틀 뷰를 건드리지 않는다
    if window_fs_hides(&window, fs_since) {
        return;
    }
    // SAFETY: 표준 NSWindow·NSView 메시지, 메인 스레드.
    unsafe {
        let frame: NSRect = msg_send![&*window, frame];
        let content: *mut AnyObject = msg_send![&*window, contentView];
        let frame_view: *mut AnyObject = msg_send![&*view, superview];
        if content.is_null() || frame_view.is_null() {
            return;
        }
        // 신호등(닫기 단추)의 가운데: 크롬은 신호등을 탭 줄 높이 가운데에 둔다
        let close: *mut AnyObject = msg_send![&*window, standardWindowButton: 0usize];
        let row_center = (!close.is_null())
            .then(|| {
                let hidden: Bool = msg_send![close, isHiddenOrHasHiddenAncestor];
                let in_win: *mut AnyObject = msg_send![close, window];
                if hidden.as_bool() || in_win != Retained::as_ptr(&window) as *mut AnyObject {
                    return None;
                }
                let b: NSRect = msg_send![close, bounds];
                let r: NSRect = msg_send![close, convertRect: b, toView: std::ptr::null::<AnyObject>()];
                Some(r.origin.y + r.size.height / 2.0)
            })
            .flatten();
        let slot_rect = {
            let in_win: *mut AnyObject = msg_send![&*slot, window];
            let hidden: Bool = msg_send![&*slot, isHiddenOrHasHiddenAncestor];
            (in_win == Retained::as_ptr(&window) as *mut AnyObject && !hidden.as_bool()).then(|| {
                let b: NSRect = msg_send![&*slot, bounds];
                let r: NSRect = msg_send![&*slot, convertRect: b, toView: std::ptr::null::<AnyObject>()];
                r
            })
        };
        let b: NSRect = msg_send![&*view, bounds];
        let at = indicator_place(frame.size.width, frame.size.height, row_center, slot_rect, (b.size.width, b.size.height));
        let local: NSRect = msg_send![frame_view, convertRect: at, fromView: std::ptr::null::<AnyObject>()];
        let _: () = msg_send![&*view, setFrame: local];
        // 크롬이 창 틀에 뷰를 새로 얹었으면(전체 화면 전환 등) 다시 맨 위로
        let subs: Retained<AnyObject> = msg_send![frame_view, subviews];
        let last: *mut AnyObject = msg_send![&*subs, lastObject];
        if last != Retained::as_ptr(&view) as *mut AnyObject {
            let _: () = msg_send![frame_view, addSubview: &*view, positioned: 1isize, relativeTo: std::ptr::null::<AnyObject>()];
        }
    }
}

// ---- 전체 화면 ----
//
// 창이 macOS 전체 화면(웹 페이지의 영상 전체 화면도 크로미움은 창 전체 화면으로 들어간다)이면 표시기 원을 숨기고 accessory를 창에서 뗀다.
// - accessory: 제목 막대 안에 놓이는 오른쪽 accessory는 `hidden`이 듣지 않는다(AppKit 헤더: `hidden`은 위·아래 accessory에만 적용된다.
//   크로미움도 같은 문제(crbug.com/40261565)로 영상 전체 화면에서 자기 탭 줄 accessory를 `removeFromParentViewController`로 떼고,
//   `immersive_mode_tabbed_controller_cocoa.mm`). 우리 것이 붙어 있으면 전체 화면에서 제목 막대 띠(검은 띠와 그 아래 가로 줄)가 영상 위에 남는다.
// - 원: 창 틀 뷰에 얹혀 있어 전체 화면에서는 탭 줄(크로미움이 AppKit의 전체 화면 도구 막대 창으로 옮긴다)을 따라가지 못하고 영상·페이지 위에 홀로 뜬다.
//   초록 단추 전체 화면에서도 같다: 탭 줄이 자동으로 숨으면 원만 남고, 늘 보이게 하면 원이 탭 줄 창과 겹친다(신호등·accessory 자리를 잃어 창 오른쪽 위 고정 자리로 간다).
//   그래서 전체 화면 동안에는 어느 쪽이든 숨긴다.

/// 전체 화면 전환이 끝났다는 알림이 오지 않아도(전체 화면에 들어가지 못했다) 이만큼(초) 지나면 창 상태(`styleMask`)만 본다.
const FS_TRANSITION_MAX: f64 = 3.0;

/// 표시기 창이 받은 알림.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FsNote {
    WillEnter,
    DidEnter,
    WillExit,
    DidExit,
    /// 크기·배율 바뀜 등 전체 화면 전환과 상관없는 알림.
    Other,
}

fn fs_note(name: &str) -> FsNote {
    match name {
        "NSWindowWillEnterFullScreenNotification" => FsNote::WillEnter,
        "NSWindowDidEnterFullScreenNotification" => FsNote::DidEnter,
        "NSWindowWillExitFullScreenNotification" => FsNote::WillExit,
        "NSWindowDidExitFullScreenNotification" => FsNote::DidExit,
        _ => FsNote::Other,
    }
}

/// 알림 `note`를 받은 뒤의 전환 시작 때: 들어가거나 나오기 시작하면 지금(`now`), 끝나면 없음, 그 밖은 그대로.
fn fs_since_after(note: FsNote, was: Option<Instant>, now: Instant) -> Option<Instant> {
    match note {
        FsNote::WillEnter | FsNote::WillExit => Some(now),
        FsNote::DidEnter | FsNote::DidExit => None,
        FsNote::Other => was,
    }
}

/// 전체 화면 때문에 표시기를 숨기고 accessory를 떼는가: 창이 전체 화면이거나(`styleMask`의 전체 화면 비트) 전환이 시작된 지 `FS_TRANSITION_MAX`초가 안 됐다.
/// 나오는 전환 동안에도 숨긴다: 크로미움이 탭 줄을 창으로 되돌리기 전에 원이 영상 위에 먼저 나타나지 않게, 다 나온 뒤(`DidExit`) 제자리에 보인다.
fn fullscreen_hides(style_fullscreen: bool, since_secs: Option<f64>) -> bool {
    style_fullscreen || since_secs.is_some_and(|s| s < FS_TRANSITION_MAX)
}

/// Show the workspace count when there are workspaces to open. Otherwise
/// show the active command count, without inventing a workspace or preview.
fn indicator_count(snap: &UiSnapshot) -> usize {
    if snap.workspaces.is_empty() { snap.running_total as usize } else { snap.workspaces.len() }
}

/// 표시기 원을 보이는가: 작업공간이나 실행 중인 명령이 있고 전체 화면 때문에 숨기지 않는다.
fn indicator_shows(count: usize, fs_hidden: bool) -> bool {
    count > 0 && !fs_hidden
}

/// 창이 전체 화면인가(`NSWindowStyleMaskFullScreen`, 1 << 14). 전환 중에 이 비트가 언제 바뀌는지에 기대지 않으려고 전환은 알림(`fs_since`)으로 따로 본다.
fn style_fullscreen(w: *const AnyObject) -> bool {
    if w.is_null() {
        return false;
    }
    // SAFETY: 표준 NSWindow 메시지(메인 스레드).
    let mask: usize = unsafe { msg_send![w, styleMask] };
    mask & (1 << 14) != 0
}

fn window_fs_hides(window: &AnyObject, since: Option<Instant>) -> bool {
    fullscreen_hides(style_fullscreen(window), since.map(|t| t.elapsed().as_secs_f64()))
}

/// 표시기 하나를 창의 전체 화면 상태에 맞춘다: 숨길 때는 accessory를 떼고 원을 숨기며, 아닐 때는 accessory를 다시 붙이고 작업공간이 있으면 원을 보인다.
/// 숨기는가를 돌려준다.
fn apply_indicator_fs(ind: &Ind, count: usize) -> bool {
    let hides = window_fs_hides(&ind.window, ind.fs_since);
    // SAFETY: 표준 NSWindow·NSViewController·NSView 메시지(메인 스레드).
    unsafe {
        let ctrls: Retained<AnyObject> = msg_send![&*ind.window, titlebarAccessoryViewControllers];
        let attached: Bool = msg_send![&*ctrls, containsObject: &*ind.accessory];
        if hides && attached.as_bool() {
            let _: () = msg_send![&*ind.accessory, removeFromParentViewController];
            tabripple_core::trace::log("agent-ui: the window is (entering) full screen; indicator hidden, titlebar accessory removed");
        } else if !hides && !attached.as_bool() {
            let _: () = msg_send![&*ind.window, addTitlebarAccessoryViewController: &*ind.accessory];
            tabripple_core::trace::log("agent-ui: the window left full screen; titlebar accessory and indicator restored");
        }
        let _: () = msg_send![&*ind.view, setHidden: !indicator_shows(count, hides)];
    }
    hides
}

/// 목록에서 버린 표시기를 창에서 뗀다: accessory·원과, 이 표시기가 그 창에 건 알림(`install_indicator`). 그 창의 다른 알림(덮는 화면 등)은 그대로 둔다.
fn detach_indicator(ind: &Ind) {
    // SAFETY: 표준 NSWindow·NSViewController·NSView·NSNotificationCenter 메시지(메인 스레드).
    unsafe {
        let ctrls: Retained<AnyObject> = msg_send![&*ind.window, titlebarAccessoryViewControllers];
        let attached: Bool = msg_send![&*ctrls, containsObject: &*ind.accessory];
        if attached.as_bool() {
            let _: () = msg_send![&*ind.accessory, removeFromParentViewController];
        }
        let _: () = msg_send![&*ind.view, removeFromSuperview];
        let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
        let c = controller();
        for n in INDICATOR_NOTES {
            let _: () = msg_send![&*center, removeObserver: &*c, name: &*ns(n), object: &*ind.window];
        }
    }
}

/// 표시기 창 `w`가 알림 `note`를 받았다: 전체 화면 전환을 기록하고 표시기를 맞춘다. 숨기면 그 창에서 펼친 목록·미리보기를 접는다.
fn indicator_window_changed(w: *mut AnyObject, note: FsNote) {
    let now = Instant::now();
    let found = with_ui(|u| {
        let i = u.indicators.iter_mut().find(|i| Retained::as_ptr(&i.window) as *mut AnyObject == w)?;
        i.fs_since = fs_since_after(note, i.fs_since, now);
        Some((i.clone(), indicator_count(&u.snap), u.open_window.as_ref().is_some_and(|o| Retained::as_ptr(o) as *mut AnyObject == w)))
    });
    let Some((ind, count, opened_here)) = found else { return };
    if matches!(note, FsNote::WillEnter | FsNote::WillExit) {
        schedule(sel!(indicatorFsSettle:), FS_TRANSITION_MAX + 0.1);
    }
    if apply_indicator_fs(&ind, count) {
        // 패널은 사라진 원을 가리키고 있다
        if opened_here {
            close_ui(false);
        }
        return;
    }
    place_indicator_of(w);
    // 다시 붙인 accessory 자리는 AppKit이 배치한 뒤에 정해진다
    if note == FsNote::DidExit {
        schedule(sel!(placeIndicators:), 0.05);
    }
}

/// 전환이 끝났다는 알림을 받지 못한 창도 창 상태대로 맞춘다. 아직 전환 중인 창이 있으면 다시 본다.
fn indicator_fs_settle() {
    let windows: Vec<Retained<AnyObject>> = with_ui(|u| u.indicators.iter().map(|i| i.window.clone()).collect());
    for w in windows {
        indicator_window_changed(Retained::as_ptr(&w) as *mut AnyObject, FsNote::Other);
    }
    if with_ui(|u| u.indicators.iter().any(|i| i.fs_since.is_some_and(|t| t.elapsed().as_secs_f64() < FS_TRANSITION_MAX))) {
        schedule(sel!(indicatorFsSettle:), 0.5);
    }
}

/// 표시기의 크기: 뷰 폭·높이, 원(또는 알약)의 자리, 숫자 글자 크기.
#[derive(Clone, Copy, Debug, PartialEq)]
struct IndicatorGeometry {
    view_w: f64,
    view_h: f64,
    shape: NSRect,
    font: f64,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect { origin: NSPoint { x, y }, size: NSSize { width: w, height: h } }
}

/// 작업공간 `count`개를 담는 표시기의 크기. 원의 지름은 `IND_D`이고 숫자는 굵고 크게 쓴다.
/// 두 자리까지는 원 안에 들어가고, 숫자가 원에 들어가지 않을 때만(세 자리부터) 가로로 늘인 알약이 된다. 둘레에 그림자 몫 `IND_PAD`를 둔다.
fn indicator_geometry(count: usize) -> IndicatorGeometry {
    let d = IND_D;
    let digits = count.max(1).to_string().len();
    let font: f64 = match digits {
        1 => 15.0,
        2 => 13.0,
        _ => 12.0,
    };
    // 굵은 고정폭 숫자 한 자의 폭은 글자 크기의 약 0.6배다
    let text_w = digits as f64 * 0.6 * font;
    let w = if text_w <= d - 8.0 { d } else { (text_w + 14.0).ceil() };
    IndicatorGeometry { view_w: w + 2.0 * IND_PAD, view_h: d + 2.0 * IND_PAD, shape: rect(IND_PAD, IND_PAD, w, d), font }
}

/// 표시기의 원(알약)을 그린다: 밝게·어둡게 모두 흰 바탕. 마우스가 올라오면 조금 어두워진다. 테두리는 고리 층(`apply_indicator_ring`)이 그린다.
fn draw_indicator(b: NSRect) {
    let shape = rect(IND_PAD, IND_PAD, (b.size.width - 2.0 * IND_PAD).max(0.0), (b.size.height - 2.0 * IND_PAD).max(0.0));
    let radius = shape.size.height / 2.0;
    let (r, g, bl) = if hovered_indicator() { IND_DISC_HOVER } else { IND_DISC };
    // SAFETY: 표준 AppKit 그리기.
    unsafe {
        let path: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPathWithRoundedRect: shape, xRadius: radius, yRadius: radius];
        let fill = rgba(r, g, bl, 1.0);
        let _: () = msg_send![&*fill, setFill];
        let _: () = msg_send![&*path, fill];
    }
}

/// 표시기 고리의 유지 상태(`held_running`).
/// 실행 중이던 명령이 끝나는 순간부터 `IND_RUN_HOLD`를 세야, 오래 걸린 명령(예: 10초)이 끝난 뒤에도 다음 명령 사이의 짧은 틈을 이어 준다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RunHold {
    #[default]
    Idle,
    Running,
    Holding(Instant),
}

/// 실행 중인 명령이 있는가를 고리에 보일 값으로 바꾼다. 실행 중이면 계속 돌리고, 실행 중이었다가 멈추면 그 시점부터 `hold` 동안
/// 도는 것으로 친다(이어지는 명령 사이의 짧은 틈). 그 남은 시간을 함께 돌려준다: 그때 다시 맞춰야 고리가 멈춘다.
fn held_running(running: bool, state: &mut RunHold, now: Instant, hold: Duration) -> (bool, Option<Duration>) {
    if running {
        *state = RunHold::Running;
        return (true, None);
    }
    match *state {
        RunHold::Running => {
            if hold.is_zero() {
                *state = RunHold::Idle;
                (false, None)
            } else {
                *state = RunHold::Holding(now + hold);
                (true, Some(hold))
            }
        }
        RunHold::Holding(until) if until > now => (true, Some(until - now)),
        RunHold::Holding(_) | RunHold::Idle => {
            *state = RunHold::Idle;
            (false, None)
        }
    }
}

/// 표시기 고리에 보일 상태: 도는 중(`held_running`), 확인 필요, 동작 줄이기.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RingState {
    running: bool,
    needs: bool,
    reduce: bool,
}

impl RingState {
    /// 꼬리 달린 호가 도는가: 확인이 필요하면 연보라 고리만 보이고, 동작 줄이기면 돌지 않는다.
    fn spin(self) -> bool {
        self.running && !self.needs && !self.reduce
    }
}

/// 표시기 하나에 마지막으로 맞춘 고리: 크기(뷰 폭·높이, 반올림)와 창 배율(×100), 상태, 사라지는 호가 다 사라지는 때(그때 회전을 거둔다).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RingApplied {
    geo: Option<(i64, i64, i64)>,
    state: Option<RingState>,
    off_at: Option<Instant>,
}

/// 상태가 바뀔 때 꼬리 달린 호에 할 일.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SweepChange {
    /// 그대로 둔다(도는 중이면 회전을 끊지 않는다).
    Keep,
    /// 회전이 없으면 붙이고 투명도를 1로 올린다. 사라지던 중이면 돌던 자리에서 그대로 다시 나타난다.
    FadeIn,
    /// 이 시간(초)에 걸쳐 투명도를 0으로 내리고, 다 사라진 뒤에 회전을 거둔다.
    FadeOut(f64),
    /// 바로 숨기고 회전을 거둔다(동작 줄이기).
    Stop,
}

/// `before`에서 `now`로 바뀔 때 호에 할 일. 확인이 필요해지면 연보라 고리가 깔끔하게 보이도록 빨리 사라진다.
fn sweep_change(before: Option<RingState>, now: RingState) -> SweepChange {
    let was = before.is_some_and(|b| b.spin());
    match (was, now.spin()) {
        (false, true) => SweepChange::FadeIn,
        (true, false) if now.reduce => SweepChange::Stop,
        (true, false) if now.needs => SweepChange::FadeOut(IND_SWEEP_FADE_QUICK),
        (true, false) => SweepChange::FadeOut(IND_SWEEP_FADE_OUT),
        _ => SweepChange::Keep,
    }
}

/// 원뿔 그라데이션 정사각형의 한 변: 뷰의 대각선 이상이라 어느 각도로 돌려도 원이나 알약 전체를 덮는다.
fn sweep_side(view_w: f64, view_h: f64) -> f64 {
    view_w.hypot(view_h).ceil()
}

/// 꼬리 달린 호의 층 셋(`Ind::sweep_host`, `sweep_mask`, `sweep`)을 만든다. 크기는 `layout_indicator_ring`이 맞춘다. 처음에는 보이지 않는다.
fn indicator_sweep_layers() -> (Retained<AnyObject>, Retained<AnyObject>, Retained<AnyObject>) {
    // SAFETY: 표준 CALayer·CAShapeLayer·CAGradientLayer 생성과 속성 설정(메인 스레드).
    unsafe {
        let host: Retained<AnyObject> = msg_send![class!(CALayer), layer];
        let mask = shape_layer();
        let white = rgba(1.0, 1.0, 1.0, 1.0);
        let _: () = msg_send![&*mask, setStrokeColor: cg(&white)];
        let _: () = msg_send![&*mask, setFillColor: std::ptr::null::<CGColorOpaque>()];
        let _: () = msg_send![&*mask, setLineWidth: 2.2f64];
        let _: () = msg_send![&*host, setMask: &*mask];
        let _: () = msg_send![&*host, setOpacity: 0.0f32];
        let sweep: Retained<AnyObject> = msg_send![class!(CAGradientLayer), layer];
        let _: () = msg_send![&*sweep, setType: &*ns("conic")];
        let _: () = msg_send![&*sweep, setStartPoint: NSPoint { x: 0.5, y: 0.5 }];
        let _: () = msg_send![&*sweep, setEndPoint: NSPoint { x: 0.5, y: 1.0 }];
        // 원뿔 그라데이션은 위에서 반시계 방향으로 칠해진다(`Bar`의 `spin_arc`와 같다): 진한 머리를 0에 두고 꼬리를 반시계 쪽으로 흐리게 늘어뜨려,
        // 시계 방향으로 돌릴 때 머리가 앞선다. 머리 뒤 절반가량은 비워 둔다
        let ink = |a: f64| rgba(IND_INK.0, IND_INK.1, IND_INK.2, a);
        let tail = [ink(0.82), ink(0.34), ink(0.0), ink(0.0)];
        let cgs: Vec<&AnyObject> = tail.iter().map(|c| &*(cg(c) as *const AnyObject)).collect();
        let _: () = msg_send![&*sweep, setColors: &*array(&cgs)];
        let stops = [number(0.0), number(0.24), number(0.58), number(1.0)];
        let _: () = msg_send![&*sweep, setLocations: &*array(&[&*stops[0], &*stops[1], &*stops[2], &*stops[3]])];
        let _: () = msg_send![&*host, addSublayer: &*sweep];
        (host, mask, sweep)
    }
}

/// 고리 층들의 자리와 모양을 표시기 크기와 창의 배율(`scale`)에 맞춘다. 돌고 있는 회전과 숨 쉬는 애니메이션은 건드리지 않는다.
/// 직접 얹은 층은 AppKit이 배율을 맞춰 주지 않는다: 맞추지 않으면 레티나 화면에서 2pt 고리가 1배로 그려져 흐리다.
fn layout_indicator_ring(ind: &Ind, geo: IndicatorGeometry, scale: f64) {
    const LINE: f64 = 2.0;
    let inset = LINE / 2.0 + 0.5;
    let ring = rect(geo.shape.origin.x + inset, geo.shape.origin.y + inset, geo.shape.size.width - 2.0 * inset, geo.shape.size.height - 2.0 * inset);
    let radius = ring.size.height / 2.0;
    let full = rect(0.0, 0.0, geo.view_w, geo.view_h);
    let side = sweep_side(geo.view_w, geo.view_h);
    // SAFETY: 표준 CALayer·CAShapeLayer 메시지(메인 스레드).
    without_actions(|| unsafe {
        for l in [&ind.track, &ind.pulse, &ind.sweep_host, &ind.sweep_mask, &ind.sweep] {
            let _: () = msg_send![&**l, setContentsScale: scale];
        }
        for (l, width) in [(&ind.track, LINE), (&ind.pulse, 2.5)] {
            let _: () = msg_send![&**l, setFrame: full];
            set_rounded_path(l, ring, radius);
            let _: () = msg_send![&**l, setLineWidth: width];
            let _: () = msg_send![&**l, setFillColor: std::ptr::null::<CGColorOpaque>()];
        }
        let _: () = msg_send![&*ind.sweep_host, setFrame: full];
        let _: () = msg_send![&*ind.sweep_mask, setFrame: full];
        set_rounded_path(&ind.sweep_mask, ring, radius);
        // 회전은 표현 층에만 걸리고 모델의 변환은 그대로다: 크기와 가운데만 바꾸면 도는 위상이 이어진다
        let _: () = msg_send![&*ind.sweep, setBounds: rect(0.0, 0.0, side, side)];
        let _: () = msg_send![&*ind.sweep, setPosition: NSPoint { x: geo.view_w / 2.0, y: geo.view_h / 2.0 }];
    });
}

/// 고리를 맞춘다. 늘 옅은 고리(`track`)가 원 안쪽 가장자리에 있고, 실행 중이면 그 위를 꼬리 달린 호가 2초에 한 바퀴 시계 방향으로 돈다.
/// 호의 위상은 Core Animation 시계에 맞춰(`animate_layer_synced`) 멈췄다 다시 돌아도 처음 각도로 돌아가지 않고, 창이 여럿이어도 같은 각도로 돈다.
/// 확인이 필요하면 호는 사라지고 연보라 고리(`pulse`)가 1.2초 주기로 숨 쉰다. 동작 줄이기면 돌거나 숨 쉬지 않고 고리 색만 바꾼다.
/// 크기가 바뀌면 모양만, 상태가 바뀌면 애니메이션만 고친다. 새로 맞춘 값과, 사라지는 호의 회전을 거둘 때까지 남은 시간을 돌려준다.
fn apply_indicator_ring(ind: &Ind, geo: IndicatorGeometry, state: RingState, now: Instant) -> (RingApplied, Option<Duration>) {
    const SPIN_KEY: &str = "transform.rotation.z";
    let mut ring = ind.ring;
    let scale = backing_scale(Retained::as_ptr(&ind.window));
    let geo_key = (geo.view_w.round() as i64, geo.view_h.round() as i64, (scale * 100.0).round() as i64);
    if ring.geo != Some(geo_key) {
        layout_indicator_ring(ind, geo, scale);
        ring.geo = Some(geo_key);
    }
    let before = ring.state;
    if before != Some(state) {
        let mut change = sweep_change(before, state);
        // 사라지던 중에 동작 줄이기를 켰다: 다 사라지기를 기다리지 않는다
        if change == SweepChange::Keep && state.reduce && ring.off_at.is_some() {
            change = SweepChange::Stop;
        }
        // SAFETY: 표준 CALayer·CAShapeLayer·CAAnimation 메시지(메인 스레드).
        without_actions(|| unsafe {
            // 실행 중인데 돌 수 없으면(동작 줄이기) 고리를 조금 진하게 해 실행 중임을 보인다
            let track_alpha = if state.running && state.reduce && !state.needs { 0.34 } else { 0.09 };
            let track_color = rgba(0.0, 0.0, 0.0, track_alpha);
            let _: () = msg_send![&*ind.track, setStrokeColor: cg(&track_color)];
            let _: () = msg_send![&*ind.track, setHidden: state.needs];
            if before.map(|b| (b.needs, b.reduce)) != Some((state.needs, state.reduce)) {
                let p = rgba(PERIWINKLE.0, PERIWINKLE.1, PERIWINKLE.2, 1.0);
                let _: () = msg_send![&*ind.pulse, removeAllAnimations];
                let _: () = msg_send![&*ind.pulse, setStrokeColor: cg(&p)];
                let _: () = msg_send![&*ind.pulse, setHidden: !state.needs];
                let _: () = msg_send![&*ind.pulse, setOpacity: if state.reduce { 0.95f32 } else { 1.0f32 }];
                if state.needs && !state.reduce {
                    animate_layer(&ind.pulse, "opacity", &number(0.35), &number(1.0), 1.2, true, "easeInEaseOut");
                }
            }
            match change {
                SweepChange::Keep => {}
                SweepChange::FadeIn => {
                    let spinning: *mut AnyObject = msg_send![&*ind.sweep, animationForKey: &*ns(SPIN_KEY)];
                    if spinning.is_null() {
                        animate_layer_synced(&ind.sweep, SPIN_KEY, &number(0.0), &number(-std::f64::consts::TAU), IND_SWEEP_TURN);
                    }
                    fade_layer(&ind.sweep_host, 1.0, IND_SWEEP_FADE_IN, "easeOut");
                    ring.off_at = None;
                }
                SweepChange::FadeOut(secs) => {
                    fade_layer(&ind.sweep_host, 0.0, secs, "easeInEaseOut");
                    // 애니메이션은 이 트랜잭션이 끝난 뒤에 시작한다: 조금 더 기다렸다 회전을 거둔다
                    ring.off_at = Some(now + Duration::from_secs_f64(secs + 0.05));
                }
                SweepChange::Stop => {
                    let _: () = msg_send![&*ind.sweep_host, removeAllAnimations];
                    let _: () = msg_send![&*ind.sweep_host, setOpacity: 0.0f32];
                    let _: () = msg_send![&*ind.sweep, removeAnimationForKey: &*ns(SPIN_KEY)];
                    ring.off_at = None;
                }
            }
        });
        ring.state = Some(state);
    }
    // 다 사라진 호는 회전도 거둔다: 쉬는 창에 도는 애니메이션을 남기지 않는다
    match ring.off_at {
        Some(at) if at > now => (ring, Some(at - now)),
        Some(_) => {
            // SAFETY: 표준 CALayer 메시지(메인 스레드).
            unsafe {
                let _: () = msg_send![&*ind.sweep, removeAnimationForKey: &*ns(SPIN_KEY)];
            }
            ring.off_at = None;
            (ring, None)
        }
        None => (ring, None),
    }
}

/// 시스템의 '동작 줄이기' 설정.
fn reduce_motion() -> bool {
    // SAFETY: 표준 NSWorkspace 조회.
    unsafe {
        let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        let r: Bool = msg_send![ws, accessibilityDisplayShouldReduceMotion];
        r.as_bool()
    }
}

// ---- Core Animation 도우미 ----

fn shape_layer() -> Retained<AnyObject> {
    // SAFETY: 표준 CAShapeLayer 생성.
    unsafe { msg_send![class!(CAShapeLayer), layer] }
}

/// 층의 모양을 둥근 사각형으로 둔다(반지름은 사각형에 들어가게 줄인다).
fn set_rounded_path(layer: &AnyObject, r: NSRect, radius: f64) {
    if r.size.width <= 0.0 || r.size.height <= 0.0 {
        return;
    }
    let radius = radius.min(r.size.width / 2.0).min(r.size.height / 2.0).max(0.0);
    // SAFETY: CGPath를 만들어 층에 주고(층이 붙든다) 우리 몫은 놓는다.
    unsafe {
        let p = CGPathCreateWithRoundedRect(r, radius, radius, std::ptr::null());
        if p.is_null() {
            return;
        }
        let _: () = msg_send![layer, setPath: p];
        CGPathRelease(p);
    }
}

/// NSColor의 CGColor(지금 모양으로 푼 값).
fn cg(color: &AnyObject) -> *const CGColorOpaque {
    // SAFETY: 표준 NSColor 메시지. 돌려받은 CGColor는 색 객체가 살아 있는 동안 쓴다(층에 줄 때 층이 붙든다).
    unsafe { msg_send![color, CGColor] }
}

fn rgba(r: f64, g: f64, b: f64, a: f64) -> Retained<AnyObject> {
    // SAFETY: 표준 NSColor 생성.
    unsafe { msg_send![class!(NSColor), colorWithSRGBRed: r, green: g, blue: b, alpha: a] }
}

fn number(v: f64) -> Retained<AnyObject> {
    // SAFETY: 표준 NSNumber 생성.
    unsafe { msg_send![class!(NSNumber), numberWithDouble: v] }
}

fn array(items: &[&AnyObject]) -> Retained<AnyObject> {
    // SAFETY: 표준 NSMutableArray 메시지.
    unsafe {
        let a: Retained<AnyObject> = msg_send![class!(NSMutableArray), array];
        for i in items {
            let _: () = msg_send![&*a, addObject: *i];
        }
        a
    }
}

/// 층의 속성 `key`를 `from`에서 `to`로 끝없이 되풀이해 움직인다(`autoreverse`면 오갔다 돌아온다).
fn animate_layer(layer: &AnyObject, key: &str, from: &AnyObject, to: &AnyObject, duration: f64, autoreverse: bool, timing: &str) {
    animate_layer_at(layer, key, from, to, duration, autoreverse, timing, 0.0);
}

/// `animate_layer`처럼 끝없이 되풀이하되(고른 속도, 오가지 않는다), 위상을 Core Animation 시계에 맞춘다: 언제 붙여도 그 시각의 위상에서 시작한다.
/// 그래서 멈췄다 다시 붙여도 처음 자리로 돌아가지 않고, 여러 층에 따로 붙여도 같은 위상으로 움직인다.
fn animate_layer_synced(layer: &AnyObject, key: &str, from: &AnyObject, to: &AnyObject, duration: f64) {
    // SAFETY: 인자 없는 Core Animation 시계 조회.
    let offset = unsafe { CACurrentMediaTime() }.rem_euclid(duration);
    animate_layer_at(layer, key, from, to, duration, false, "linear", offset);
}

#[allow(clippy::too_many_arguments)]
fn animate_layer_at(layer: &AnyObject, key: &str, from: &AnyObject, to: &AnyObject, duration: f64, autoreverse: bool, timing: &str, time_offset: f64) {
    // SAFETY: 표준 CABasicAnimation 생성과 층에 붙이기.
    unsafe {
        let a: Retained<AnyObject> = msg_send![class!(CABasicAnimation), animationWithKeyPath: &*ns(key)];
        let _: () = msg_send![&*a, setFromValue: from];
        let _: () = msg_send![&*a, setToValue: to];
        let _: () = msg_send![&*a, setDuration: duration];
        let _: () = msg_send![&*a, setRepeatCount: f32::INFINITY];
        let _: () = msg_send![&*a, setAutoreverses: autoreverse];
        let _: () = msg_send![&*a, setRemovedOnCompletion: false];
        let _: () = msg_send![&*a, setTimeOffset: time_offset];
        let f: Retained<AnyObject> = msg_send![class!(CAMediaTimingFunction), functionWithName: &*ns(timing)];
        let _: () = msg_send![&*a, setTimingFunction: &*f];
        let _: () = msg_send![layer, addAnimation: &*a, forKey: &*ns(key)];
    }
}

/// 층의 투명도를 지금 보이는 값에서 `to`로 `duration`초에 걸쳐 옮긴다. 옮기는 중에 다시 부르면 그 자리에서 이어서 옮긴다(되돌아가도 튀지 않는다).
fn fade_layer(layer: &AnyObject, to: f32, duration: f64, timing: &str) {
    // SAFETY: 표준 CALayer·CABasicAnimation 메시지(메인 스레드). 표현 층은 아직 그려지지 않았으면 없다.
    unsafe {
        let shown: *mut AnyObject = msg_send![layer, presentationLayer];
        let from: f32 = if shown.is_null() { msg_send![layer, opacity] } else { msg_send![shown, opacity] };
        without_actions(|| {
            let _: () = msg_send![layer, setOpacity: to];
        });
        let a: Retained<AnyObject> = msg_send![class!(CABasicAnimation), animationWithKeyPath: &*ns("opacity")];
        let _: () = msg_send![&*a, setFromValue: &*number(from as f64)];
        let _: () = msg_send![&*a, setToValue: &*number(to as f64)];
        let _: () = msg_send![&*a, setDuration: duration];
        let f: Retained<AnyObject> = msg_send![class!(CAMediaTimingFunction), functionWithName: &*ns(timing)];
        let _: () = msg_send![&*a, setTimingFunction: &*f];
        let _: () = msg_send![layer, addAnimation: &*a, forKey: &*ns("fade")];
    }
}

/// 층 속성을 바꿀 때 Core Animation의 기본 전환(0.25초)을 끈다.
fn without_actions(f: impl FnOnce()) {
    // SAFETY: 표준 CATransaction 메시지.
    unsafe {
        let _: () = msg_send![class!(CATransaction), begin];
        let _: () = msg_send![class!(CATransaction), setDisableActions: true];
    }
    f();
    unsafe {
        let _: () = msg_send![class!(CATransaction), commit];
    }
}

/// 사용자의 확인이 필요한 조종권 상태인가: AI가 도움을 요청했거나 권한 요청 창이 떠서 넘어왔다(사용자가 스스로 가져간 것은 아니다).
fn needs_you(c: &Control) -> bool {
    matches!(c, Control::User { reason: HandoffReason::AgentAsked | HandoffReason::Permission(_), .. })
}

/// 표시기의 툴팁·접근성 이름: 확인이 필요한 작업공간이 있으면 그것을, 사용자가 직접 조작 중인 작업공간이 있으면 그것을(덮는 화면을 닫아도 AI는
/// 조종권이 돌아올 때까지 멈춰 있다: 사용자가 그 작업공간을 다시 찾게), 아니면 실행 중인 명령 수를.
fn indicator_tip(count: usize, running: usize, needs: usize, held: usize) -> String {
    if needs > 0 {
        t::indicator_needs_you(count)
    } else if held > 0 {
        format!("{} · {}", t::indicator_idle(count), t::ROW_USER)
    } else if running > 0 {
        t::indicator_running(count, running)
    } else {
        t::indicator_idle(count)
    }
}

/// 목록 행·미리보기의 상태 글: 조종권(중지됨, 확인이 필요함, 직접 조작 중)이 먼저고, AI가 조종하면 실행 중·대기 중.
fn row_status(w: &WorkspaceSummary) -> &'static str {
    match &w.control {
        Control::Stopped => t::ROW_STOPPED,
        c if needs_you(c) => t::ROW_NEEDS_YOU,
        Control::User { .. } => t::ROW_USER,
        Control::Agent if w.running > 0 => t::ROW_RUNNING,
        Control::Agent => t::ROW_IDLE,
    }
}

/// 닫혔거나 사라진 창의 표시기를 정리하고, 남은 표시기를 지금 상태로 그린다.
fn refresh() {
    // SAFETY: isHidden은 표준 NSApplication 메시지(메인 스레드).
    let app_hidden = unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let hidden: Bool = msg_send![app, isHidden];
        hidden.as_bool()
    };
    let (snap, inds, dropped): (UiSnapshot, Vec<Ind>, Vec<Ind>) = with_ui(|u| {
        // 닫힌 창의 표시기는 버린다(창은 닫힌 뒤 보이지 않는다). 앱을 가린 동안(Cmd+H)은 모든 창이 보이지 않으므로 버리지 않는다:
        // 버리면 다시 보일 때 같은 창에 표시기를 새로 붙여 accessory가 둘이 됐다
        let mut dropped = Vec::new();
        if !app_hidden {
            // SAFETY: isVisible·isMiniaturized는 표준 NSWindow 메시지.
            u.indicators.retain(|i| unsafe {
                let vis: Bool = msg_send![&*i.window, isVisible];
                let mini: Bool = msg_send![&*i.window, isMiniaturized];
                let keep = vis.as_bool() || mini.as_bool();
                if !keep {
                    dropped.push(i.clone());
                }
                keep
            });
        }
        (u.snap.clone(), u.indicators.clone(), dropped)
    });
    // 버린 표시기는 창에서도 뗀다: 창이 닫히지 않고 잠깐 내려간 것이었다면 다시 보일 때 새로 붙는 표시기와 겹치지 않게
    for ind in dropped {
        detach_indicator(&ind);
    }
    let n = snap.workspaces.len();
    let running = snap.running_total as usize;
    let needs = snap.workspaces.iter().filter(|w| needs_you(&w.control)).count();
    let key = (n, snap.running_total, needs);
    if with_ui(|u| std::mem::replace(&mut u.last_logged, Some(key))) != Some(key) {
        tabripple_core::trace::log(format!("agent-ui: {n} workspace(s), {running} command(s) running, {needs} need the user, {} indicator(s)", inds.len()));
        // 시험이 마우스를 둘 자리: 레이아웃이 끝난 뒤에 한 번 남긴다
        if n > 0 {
            schedule(sel!(logIndicator:), 0.5);
        }
    }
    let reduce = reduce_motion();
    let held = snap.workspaces.iter().filter(|w| matches!(w.control, Control::User { .. })).count();
    let tip = indicator_tip(n, running, needs, held);
    let count = indicator_count(&snap);
    let geo = indicator_geometry(count);
    // 고리는 명령 사이의 짧은 틈에도 계속 돈다(툴팁은 실제 실행 수를 쓴다). 표시기가 사라지면 기다리던 시간도 버린다
    let now = Instant::now();
    let (spin_running, hold_left) = with_ui(|u| {
        if count == 0 {
            u.run_hold = RunHold::Idle;
        }
        held_running(running > 0, &mut u.run_hold, now, IND_RUN_HOLD)
    });
    let state = RingState { running: spin_running, needs: needs > 0, reduce };
    let mut next_tick = hold_left;
    let mut applied: Vec<(Retained<HoverView>, RingApplied)> = Vec::new();
    for ind in inds {
        // SAFETY: 표준 AppKit 메시지.
        apply_indicator_fs(&ind, count);
        unsafe {
            let _: () = msg_send![&*ind.slot, setFrameSize: NSSize { width: geo.view_w + 2.0 * IND_SIDE, height: IND_BAND_H }];
            let _: () = msg_send![&*ind.label, setStringValue: &*ns(&count.to_string())];
            let font: Retained<AnyObject> = msg_send![class!(NSFont), monospacedDigitSystemFontOfSize: geo.font, weight: 0.4f64];
            let _: () = msg_send![&*ind.label, setFont: &*font];
            let line = (geo.font * 1.25).ceil();
            let _: () = msg_send![&*ind.label, setFrame: rect(geo.shape.origin.x, (geo.shape.origin.y + (geo.shape.size.height - line) / 2.0).round(), geo.shape.size.width, line)];
            let _: () = msg_send![&*ind.view, setFrameSize: NSSize { width: geo.view_w, height: geo.view_h }];
            let _: () = msg_send![&*ind.view, setToolTip: &*ns(&tip)];
            let _: () = msg_send![&*ind.view, setAccessibilityLabel: &*ns(&tip)];
            let _: () = msg_send![&*ind.view, setNeedsDisplay: true];
        }
        place_indicator_of(Retained::as_ptr(&ind.window) as *mut AnyObject);
        let (ring, left) = apply_indicator_ring(&ind, geo, state, now);
        if let Some(left) = left {
            next_tick = Some(next_tick.map_or(left, |t| t.min(left)));
        }
        applied.push((ind.view.clone(), ring));
    }
    with_ui(|u| {
        for (view, ring) in applied {
            if let Some(i) = u.indicators.iter_mut().find(|i| Retained::as_ptr(&i.view) == Retained::as_ptr(&view)) {
                i.ring = ring;
            }
        }
    });
    // 계속 돌리는 시간이 끝나거나 사라진 호의 회전을 거둘 때 다시 맞춘다. 기다릴 것이 없으면 남은 예약도 지운다
    match next_tick {
        Some(left) => schedule(sel!(indicatorHoldTick:), left.as_secs_f64().max(0.05)),
        // 컨트롤러가 아직 없으면 예약도 없다: 지우려고 만들지 않는다
        None if with_ui(|u| u.controller.is_some()) => cancel(sel!(indicatorHoldTick:)),
        None => {}
    }
    // accessory 자리의 폭을 바꿨으면 AppKit이 다시 배치한 뒤에 한 번 더 놓는다
    if count > 0 {
        schedule(sel!(placeIndicators:), 0.05);
    }
    overlay_sync();
    rebuild_list_if_open();
    update_preview_notes();
}

// ---- 마우스 ----

fn on_enter(view: &HoverView, entered: bool) {
    hover_change(view.ivars().role.get(), view.ivars().index.get(), entered, Some(view));
}

/// 마우스가 (역할, 번호)인 뷰에 들어왔다/나갔다. 트래킹 영역의 알림(`view`가 있다)과 마우스 이동 이벤트에서 계산한 위치(`view`가 없다) 모두 여기로 온다.
fn hover_change(role: isize, index: isize, entered: bool, view: Option<&HoverView>) {
    // 덮는 화면의 화면 칸은 펼치기·접기와 상관없다(누름만 받는다)
    if role == ROLE_STAGE {
        return;
    }
    // 덮는 화면 밑에 있는 표시기의 알림은 받지 않는다(그 창만: 다른 창의 표시기는 그대로 펼친다). 위치 계산 길(`pointer_at`)은 덮인 창을 처음부터 빼고 본다
    if role == ROLE_INDICATOR {
        if let Some(view) = view {
            let w: *const AnyObject = unsafe { msg_send![view, window] };
            if is_covered(w) {
                return;
            }
            // 숨은 표시기(창이 전체 화면이다)에 들어온 알림은 받지 않는다
            let hidden: Bool = unsafe { msg_send![view, isHiddenOrHasHiddenAncestor] };
            if entered && hidden.as_bool() {
                return;
            }
            // 다른 창이 덮은 표시기에 들어온 알림은 받지 않는다(나가는 알림은 받는다)
            if entered && !indicator_on_top(w, unsafe { msg_send![class!(NSEvent), mouseLocation] }) {
                return;
            }
        }
    }
    let already = with_ui(|u| u.inside.contains(&(role, index)));
    if already == entered {
        return;
    }
    tabripple_core::trace::log(format!("agent-ui: pointer {} role {role} index {index}", if entered { "entered" } else { "left" }));
    with_ui(|u| {
        let id = (role, index);
        if entered {
            if !u.inside.contains(&id) {
                u.inside.push(id);
            }
        } else {
            u.inside.retain(|x| *x != id);
        }
    });
    if role == ROLE_ROW {
        let row = if entered { index } else { hovered_row() };
        with_ui(|u| u.hover_row = row);
        if let Some(view) = view {
            unsafe {
                let _: () = msg_send![view, setNeedsDisplay: true];
            }
        }
        if entered {
            if let Some(name) = with_ui(|u| u.button_names.get(index as usize).cloned()) {
                show_preview_for(&name);
            }
        }
    }
    if role == ROLE_INDICATOR {
        if let Some(view) = view {
            unsafe {
                let _: () = msg_send![view, setNeedsDisplay: true];
            }
        }
        // 한 개면 펼치기 전에 화면 받기를 미리 시작한다(펼친 순간 첫 장이 이미 와 있도록)
        if entered {
            if let Some(name) = with_ui(|u| (u.snap.workspaces.len() == 1).then(|| u.snap.workspaces[0].name.clone())) {
                with_ui(|u| u.opened_at = Some(Instant::now()));
                // SAFETY: 표준 NSView 조회.
                let window: *const AnyObject = view.map_or(std::ptr::null(), |v| unsafe { msg_send![v, window] });
                ensure_stream(&name, preview_stream_size(backing_scale(window)));
            }
        }
    }
    reschedule();
}

fn reschedule() {
    let (open, inside_any, inside_indicator) = with_ui(|u| (u.open_window.is_some(), !u.inside.is_empty(), u.inside.iter().any(|(r, _)| *r == ROLE_INDICATOR)));
    if !open && inside_indicator {
        cancel(sel!(closeCheck:));
        schedule(sel!(openCheck:), OPEN_DELAY);
    } else if open && !inside_any {
        schedule(sel!(closeCheck:), CLOSE_GRACE);
    } else if open && inside_any {
        cancel(sel!(closeCheck:));
    } else {
        cancel(sel!(openCheck:));
        // 펼치지 않은 채 마우스가 지나가기만 했다: 미리 받던 화면을 멈춘다
        if with_ui(|u| u.stream.is_some() && u.open_window.is_none()) {
            stop_stream();
        }
    }
}

fn open_check() {
    let inside_indicator = with_ui(|u| u.open_window.is_none() && u.inside.iter().any(|(r, _)| *r == ROLE_INDICATOR));
    if inside_indicator {
        open_ui();
    }
}

fn close_check() {
    if with_ui(|u| u.open_window.is_some() && u.inside.is_empty()) {
        close_ui(true);
    }
}

fn on_click(view: &HoverView) {
    let role = view.ivars().role.get();
    let index = view.ivars().index.get();
    tabripple_core::trace::log(format!("agent-ui: click on role {role} index {index}"));
    if role == ROLE_STAGE {
        flash_caption();
        return;
    }
    let name = match role {
        ROLE_INDICATOR => with_ui(|u| (u.snap.workspaces.len() == 1).then(|| u.snap.workspaces[0].name.clone())),
        // 행이 만들어질 때 적어 둔 작업공간: 그 사이 작업공간 구성이 바뀌어도 사용자가 본 행의 작업공간을 연다
        ROLE_ROW => with_ui(|u| u.button_names.get(index as usize).cloned()),
        ROLE_PREVIEW => with_ui(|u| u.preview_ws.clone()),
        _ => None,
    };
    let Some(name) = name else { return };
    // 덮을 창: 표시기를 누르면 그 표시기의 창, 미리보기·목록(사용자 창의 자식 패널)을 누르면 그것을 펼친 표시기의 창
    let parent: *mut AnyObject = match role {
        ROLE_INDICATOR => unsafe { msg_send![view, window] },
        _ => with_ui(|u| u.open_window.as_ref().map(|w| Retained::as_ptr(w) as *mut AnyObject)).unwrap_or(std::ptr::null_mut()),
    };
    // 덮는 화면 밑의 표시기(누를 수 없는 자리다): 아무것도 하지 않는다
    if role == ROLE_INDICATOR && is_covered(parent) {
        return;
    }
    open_overlay(&name, parent);
}

/// 덮는 화면이 덮고 있지 않은 첫 사용자 창(없으면 덮인 창이라도).
fn first_user_window() -> *mut AnyObject {
    with_ui(|u| {
        let covered = u.overlay.as_ref().map(|o| Retained::as_ptr(&o.parent));
        let free = u.indicators.iter().find(|i| Some(Retained::as_ptr(&i.window)) != covered);
        free.or(u.indicators.first()).map(|i| Retained::as_ptr(&i.window) as *mut AnyObject)
    })
    .unwrap_or(std::ptr::null_mut())
}

/// '종료'를 누른 작업공간의 화면을 어떻게 할지(`end_view`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndView {
    /// 직접 조작 화면으로 띄운다(이미 떠 있으면 그대로): 끝내기가 페이지의 이탈 확인 창을 사용자에게 맡기므로 그 창이 보여야 한다.
    Reveal,
    /// 그 작업공간을 보이던 덮는 화면을 닫는다(사용자가 끝냈다. 끝난 목록을 기다리지 않는다).
    CloseOverlay,
    /// 그 작업공간을 보이는 덮는 화면이 없다: 그대로.
    Nothing,
}

/// 조종권이 사용자에게 있는가(`held`), 그 작업공간을 보이는 덮는 화면이 열려 있는가(`overlay_open`)로 정한다.
/// 사용자가 쥔 작업공간은 덮는 화면을 닫았어도(조종권은 돌려주지 않았다) 다시 띄운다: 숨은 창에 뜬 확인 창에는 사용자가 닿을 수 없다.
fn end_view(held: bool, overlay_open: bool) -> EndView {
    match (held, overlay_open) {
        (true, _) => EndView::Reveal,
        (false, true) => EndView::CloseOverlay,
        (false, false) => EndView::Nothing,
    }
}

/// 작업공간 `name`(id `id`)을 직접 조작 화면으로 띄운다: 그 작업공간의 덮는 화면이 없으면 연다(조종권이 사용자에게 있으면 덮는 화면은 진짜 창을 띄운다).
/// 덮는 화면을 둘 사용자 창은 `parent`(null이거나 숨은 창이면 첫 사용자 창). 직접 조작 창이 떠 있으면 true.
fn reveal_take_over(name: &str, id: &str, parent: *mut AnyObject) -> bool {
    if with_ui(|u| u.overlay.as_ref().is_some_and(|o| o.ws_id == id)) {
        overlay_sync();
    } else {
        open_overlay(name, parent);
    }
    with_ui(|u| u.overlay.as_ref().is_some_and(|o| o.ws_id == id && o.take.is_some()))
}

/// 사용자가 조종권을 쥔 작업공간의 탭(대상 id `target`)에 사용자가 답할 것이 뜬다(앱을 끝낼 때의 이탈 확인 창, `quit.rs`): 그 작업공간 창이 숨어 있으면
/// 직접 조작 화면으로 띄운다. 조종권이 사용자에게 없거나 작업공간의 탭이 아니면 아무것도 하지 않는다(false). 직접 조작 창이 떠 있으면 true.
pub fn reveal_held_workspace_of(target: &str) -> bool {
    let Some(ws_id) = crate::engine::workspace_instance_of_target(target) else { return false };
    let ws = with_ui(|u| u.snap.workspaces.iter().find(|w| w.id == ws_id && wants_take_over(&w.control)).map(|w| w.name.clone()));
    let Some(name) = ws else { return false };
    reveal_take_over(&name, &ws_id, std::ptr::null_mut())
}

fn end_workspace_at(tag: isize) {
    let name = with_ui(|u| match tag {
        t if t < 0 => u.preview_ws.clone(),
        t => u.button_names.get(t as usize).cloned(),
    });
    let Some(name) = name else { return };
    tabripple_core::trace::log(format!("agent-ui: ending workspace {name:?}"));
    // 사용자가 직접 조작하던 작업공간이면 덮는 화면을 닫지 않고, 닫혀 있으면 다시 띄운다: 끝내기는 페이지의 '사이트에서 나가시겠습니까?' 물음을
    // 사용자에게 맡기는데(`Agent::user_end_workspace`) 그 물음은 직접 조작 창에 붙는 시트라, 창이 숨어 있으면 보이지 않는다. 에이전트는 물을 탭을 하나씩
    // 그 창 안에서 골라 보이며 닫는다. 작업공간이 끝나면(`ended`) 덮는 화면이 스스로 닫히고, 사용자가 머무르기를 고르면 그대로 남는다
    let Some((id, held, open)) = with_ui(|u| {
        let ws = u.snap.workspaces.iter().find(|w| w.name == name)?;
        Some((ws.id.clone(), wants_take_over(&ws.control), u.overlay.as_ref().is_some_and(|o| o.ws_id == ws.id)))
    }) else { return };
    match end_view(held, open) {
        EndView::Reveal => {
            let parent = with_ui(|u| u.open_window.as_ref().map(|w| Retained::as_ptr(w) as *mut AnyObject)).unwrap_or(std::ptr::null_mut());
            if !reveal_take_over(&name, &id, parent) {
                // Never start a leave prompt on a window the user cannot see.
                close_ui(false);
                show_error(t::SHOW_FAILED);
                return;
            }
        }
        EndView::CloseOverlay => close_overlay(true, "the user ended its workspace"),
        EndView::Nothing => {}
    }
    close_ui(false);
    crate::engine::end_workspace(tabripple_agent::Agent::ui_end_target(&id, held));
}

/// 작업공간을 끝내지 못했다는 알림(마지막 상태 줄). 눈에 띄는 곳이 없어 표시기의 툴팁에 잠깐 싣는다.
pub fn show_error(text: &str) {
    tabripple_core::trace::log(format!("agent-ui: {text}"));
    with_ui(|u| {
        for i in &u.indicators {
            unsafe {
                let _: () = msg_send![&*i.view, setToolTip: &*ns(text)];
            }
        }
    });
}

// ---- 미리보기 화면 받기 ----

pub struct FrameSlot {
    frame: Mutex<Option<PreviewFrame>>,
    pending: std::sync::atomic::AtomicBool,
}

impl FrameSlot {
    pub fn new() -> Arc<FrameSlot> {
        Arc::new(FrameSlot { frame: Mutex::new(None), pending: std::sync::atomic::AtomicBool::new(false) })
    }

    /// 새 화면을 두고(앞의 것은 버린다: 느린 UI를 따라 쌓지 않는다), UI 스레드에 가져가라고 알린다.
    pub fn put(self: &Arc<Self>, generation: u64, f: PreviewFrame) {
        *self.frame.lock().unwrap() = Some(f);
        if !self.pending.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let mut task = PullFrame::new(generation, self.clone());
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_task! {
    struct PullFrame {
        generation: u64,
        slot: Arc<FrameSlot>,
    }

    impl Task {
        fn execute(&self) {
            self.slot.pending.store(false, std::sync::atomic::Ordering::SeqCst);
            let f = self.slot.frame.lock().unwrap().take();
            if let Some(f) = f {
                preview_frame(self.generation, f);
            }
        }
    }
}

wrap_task! {
    struct PostSnapshot {
        snap: UiSnapshot,
    }

    impl Task {
        fn execute(&self) {
            update(self.snap.clone());
        }
    }
}

/// 에이전트의 표시기 상태를 UI 스레드로 보낸다(tokio 쪽에서 부른다).
pub fn post_snapshot(snap: UiSnapshot) {
    let mut task = PostSnapshot::new(snap);
    post_task(ThreadId::UI, Some(&mut task));
}

/// 미리보기 패널이 받는 화면의 최대 크기(픽셀): 2배 화면의 화면 칸.
const PREVIEW_STREAM: (u32, u32) = ((PREVIEW_IMG_W * 2.0) as u32, (PREVIEW_IMG_H * 2.0) as u32);

/// 미리보기 패널이 받을 화면의 크기(픽셀): 화면 칸 × 그 창이 있는 화면의 배율(1~2). 1배 화면에서는 2배 크기로 받지 않는다
/// (크로미움이 찍어 JPEG로 만드는 일과 앱이 푸는 일이 화면 크기에 비례한다).
fn preview_stream_size(backing_scale: f64) -> (u32, u32) {
    let s = backing_scale.clamp(1.0, 2.0);
    (((PREVIEW_IMG_W * s).round() as u32).min(PREVIEW_STREAM.0), ((PREVIEW_IMG_H * s).round() as u32).min(PREVIEW_STREAM.1))
}

/// 창의 배율(`backingScaleFactor`). 창이 없으면 2.
fn backing_scale(window: *const AnyObject) -> f64 {
    if window.is_null() {
        return 2.0;
    }
    // SAFETY: 살아 있는 NSWindow에 보내는 표준 조회.
    unsafe { msg_send![window, backingScaleFactor] }
}

/// 이미 받는 크기(`have`)로 원하는 크기(`want`)를 그릴 수 있는가: 작게 받던 화면을 크게 늘려 흐리게 그리지 않는다.
fn stream_covers(have: (u32, u32), want: (u32, u32)) -> bool {
    have.0 >= want.0 && have.1 >= want.1
}

/// 화면 받기 하나를 시작한다(마지막 화면 `carry`를 넘겨받는다). `paused`이면 멈춘 채로 시작한다(`Stream::set_paused`). 시작하지 못하면 None.
fn start_stream(ws: &str, want: (u32, u32), carry: Option<(Option<Vec<u8>>, bool)>, paused: bool) -> Option<Stream> {
    let generation = with_ui(|u| {
        u.generation += 1;
        u.generation
    });
    let slot = FrameSlot::new();
    let Some(handle) = crate::engine::preview_start(ws, slot.clone(), generation, want.0, want.1, paused) else {
        tabripple_core::trace::log(format!("agent-ui: could not start the screen stream for workspace {ws:?}"));
        return None;
    };
    let now = Instant::now();
    let (last, empty) = carry.unwrap_or((None, false));
    if paused {
        tabripple_core::trace::log(format!("agent-ui: screen stream of workspace {ws:?} starts paused (not visible)"));
    }
    Some(Stream { ws: ws.to_string(), generation, size: want, handle, paused, slot, started: now, frames: 0, first_logged: false, window_start: now, window_frames: 0, window_bytes: 0, last, empty })
}

/// 미리보기가 작업공간 `ws`의 화면을 최대 `want` 크기로 받는다. 같은 작업공간을 이미 그만큼 크게 받고 있으면 그대로 둔다.
/// 덮는 화면이 같은 작업공간을 보이고 있으면 그 화면 받기를 함께 쓴다(한 탭의 화면 받기는 하나뿐이다): 미리보기 몫은 멈춘다.
/// 같은 작업공간을 더 크게 받으려고 다시 시작할 때는 마지막 화면을 넘겨받는다(변하지 않는 페이지는 새 화면이 늦게 온다). 시작하지 못하면 false.
fn ensure_stream(ws: &str, want: (u32, u32)) -> bool {
    if with_ui(|u| u.overlay_stream.as_ref().is_some_and(|s| s.ws == ws)) {
        stop_stream();
        with_ui(|u| {
            u.opened_at.get_or_insert_with(Instant::now);
        });
        return true;
    }
    if with_ui(|u| u.stream.as_ref().is_some_and(|s| s.ws == ws && stream_covers(s.size, want))) {
        return true;
    }
    let carry = with_ui(|u| u.stream.as_ref().filter(|s| s.ws == ws).map(|s| (s.last.clone(), s.empty)));
    stop_stream();
    // 미리보기의 것은 패널이 떠 있는 동안만 있으므로 멈추지 않는다(`stream_should_pause`)
    let Some(s) = start_stream(ws, want, carry, false) else { return false };
    with_ui(|u| {
        u.opened_at.get_or_insert(s.started);
        u.stream = Some(s);
    });
    true
}

/// 덮는 화면이 작업공간 `ws`의 화면을 최대 `want` 크기로 받는다. 미리보기가 같은 작업공간을 받고 있으면 그것을 넘겨받거나(크기가 넉넉하면 그대로)
/// 마지막 화면을 이어받아 다시 시작한다: 같은 탭에 화면 받기 둘을 켜지 않는다. 시작하지 못하면 false.
fn ensure_overlay_stream(ws: &str, want: (u32, u32)) -> bool {
    if with_ui(|u| u.overlay_stream.as_ref().is_some_and(|s| s.ws == ws && stream_covers(s.size, want))) {
        return true;
    }
    // 미리보기가 같은 작업공간을 넉넉한 크기로 받고 있다: 그대로 넘겨받는다
    if with_ui(|u| {
        let fits = u.stream.as_ref().is_some_and(|s| s.ws == ws && stream_covers(s.size, want));
        if fits {
            u.overlay_stream = u.stream.take();
        }
        fits
    }) {
        return true;
    }
    let (mine, preview) = with_ui(|u| (u.overlay_stream.take(), u.stream.as_ref().is_some_and(|s| s.ws == ws).then(|| u.stream.take()).flatten()));
    let carry = [mine.as_ref(), preview.as_ref()].into_iter().flatten().find(|s| s.ws == ws).map(|s| (s.last.clone(), s.empty));
    // 덮는 화면이 보이지 않아 멈춰 둔 화면 받기를 바꾼다(가려진 동안 배율·크기가 바뀌었다): 새것도 멈춘 채로 시작한다.
    // 가려짐 알림은 상태가 바뀔 때만 오므로 여기서 이어 주지 않으면 다시 보일 때까지 보이지 않는 화면을 받는다. 다시 보이면 그 알림이 켠다
    let paused = mine.as_ref().is_some_and(|s| s.paused);
    log_stopped(mine);
    log_stopped(preview);
    let Some(s) = start_stream(ws, want, carry, paused) else { return false };
    with_ui(|u| u.overlay_stream = Some(s));
    true
}

/// 화면 받기를 멈출지(`true`) 켤지: 덮는 화면의 것은 그 화면이 보이지 않는 동안(덮은 창을 최소화했다, 앱을 숨겼다, 다른 창에 가려졌다, 다른 공간에 있다) 멈춘다.
/// 같은 작업공간을 보이는 미리보기 패널이 떠 있으면 그 패널이 함께 그리므로 멈추지 않는다. 미리보기의 것은 패널이 떠 있는 동안만 있으므로 멈추지 않는다.
fn stream_should_pause(overlay_stream: bool, overlay_shown: bool, preview_shares: bool) -> bool {
    overlay_stream && !overlay_shown && !preview_shares
}

/// 덮는 화면의 창이 화면에 보이는가: 보이는 창이고 가려지지 않았다.
fn overlay_shown(o: &Overlay) -> bool {
    // SAFETY: 표준 NSWindow 조회.
    unsafe {
        let visible: Bool = msg_send![&*o.win, isVisible];
        let occlusion: usize = msg_send![&*o.win, occlusionState];
        // NSWindowOcclusionStateVisible
        visible.as_bool() && occlusion & (1 << 1) != 0
    }
}

/// 화면 받기의 멈춤을 지금 보이는 것에 맞춘다(덮는 화면이 가려지거나 다시 보일 때, 화면 받기나 미리보기 패널이 바뀔 때 부른다).
/// 멈춘 동안 크로미움은 화면을 찍지도 JPEG로 만들지도 않는다. 다시 켜면 지금 화면을 한 장 바로 받는다.
fn sync_stream_pause() {
    let overlay = with_ui(|u| u.overlay.clone());
    let shown = overlay.as_ref().is_some_and(overlay_shown);
    with_ui(|u| {
        let shares = u.preview.is_some() && u.overlay_stream.as_ref().is_some_and(|s| u.preview_ws.as_deref() == Some(s.ws.as_str()));
        let pause = stream_should_pause(overlay.is_some() && u.overlay_stream.is_some(), shown, shares);
        if let Some(s) = u.overlay_stream.as_mut() {
            s.set_paused(pause);
        }
        if let Some(s) = u.stream.as_mut() {
            s.set_paused(false);
        }
    });
}

impl Stream {
    fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.handle.set_paused(paused);
        tabripple_core::trace::log(format!("agent-ui: screen stream of workspace {:?} {}", self.ws, if paused { "paused (not visible)" } else { "resumed" }));
    }
}

fn log_stopped(s: Option<Stream>) {
    if let Some(s) = s {
        if s.frames > 0 {
            let secs = s.started.elapsed().as_secs_f64().max(0.001);
            tabripple_core::trace::log(format!("agent-ui: preview stopped after {:.1}s, {} frames ({:.1} fps overall)", secs, s.frames, s.frames as f64 / secs));
        }
    }
}

/// 미리보기의 화면 받기를 멈춘다(덮는 화면의 것은 그대로).
fn stop_stream() {
    let s = with_ui(|u| u.stream.take());
    log_stopped(s);
}

/// 이 번호(`generation`)의 화면 받기: 미리보기의 것이거나 덮는 화면의 것.
fn stream_of(u: &mut Ui, generation: u64) -> Option<&mut Stream> {
    if u.stream.as_ref().is_some_and(|s| s.generation == generation) {
        return u.stream.as_mut();
    }
    u.overlay_stream.as_mut().filter(|s| s.generation == generation)
}

/// 미리보기 패널이 그리는 화면 받기: 덮는 화면과 같은 작업공간이면 덮는 화면의 것.
fn preview_source(u: &Ui) -> Option<&Stream> {
    let ws = u.preview_ws.as_deref()?;
    match u.overlay_stream.as_ref().filter(|s| s.ws == ws) {
        Some(s) => Some(s),
        None => u.stream.as_ref().filter(|s| s.ws == ws),
    }
}

/// 받은 화면 한 장을 그린다(UI 스레드). 화면이 아니라 알림이면: 다른 탭으로 옮겼으면 앞 화면을 지우고 불러오는 중을, 보여 줄 탭이 없으면 앞 화면을 지우고 빈 상태를 보인다.
/// 덮는 화면이 받은 화면의 비율을 처음 알았거나 그 비율이 바뀌었다: 화면 칸을 그 비율에 맞춘다.
fn overlay_note_image(size: NSSize) {
    if size.width <= 0.0 || size.height <= 0.0 {
        return;
    }
    let changed = with_ui(|u| match u.overlay.as_mut() {
        Some(o) if o.image_size != Some((size.width, size.height)) => {
            o.image_size = Some((size.width, size.height));
            true
        }
        _ => false,
    });
    if changed {
        overlay_relayout(false);
    }
    overlay_sample_luma(false);
}

/// 덮는 화면에 보이는 화면의 밝기 격자를 다시 잰다(`overlay_fx::luma_grid_of`): 효과가 밝은 곳에는 남보라 점·진한 빛을, 어두운 곳에는 흰 점을 그린다.
/// 화면이 없으면(불러오는 중, 어두운 빈 칸) 어둡다고 본다. `LUMA_EVERY`초 안에 다시 오면 미뤄 두었다가 한 번 잰다(멈춘 페이지는 새 화면이 더 오지 않는다).
fn overlay_sample_luma(force: bool) {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    {
        let mut run = o.fx.borrow_mut();
        if !force && run.luma_at.is_some_and(|t| t.elapsed().as_secs_f64() < LUMA_EVERY) {
            if !run.luma_later {
                run.luma_later = true;
                schedule(sel!(overlayLumaLater:), LUMA_EVERY);
            }
            return;
        }
    }
    // SAFETY: 표준 NSImageView 조회, 메인 스레드.
    let img: Option<Retained<AnyObject>> = unsafe { msg_send![&*o.image, image] };
    let grid = img.as_deref().and_then(crate::overlay_fx::luma_grid_of).unwrap_or([0.0; crate::overlay_fx::LUMA_N]);
    let mut run = o.fx.borrow_mut();
    run.state.luma = grid;
    run.luma_at = Some(Instant::now());
    run.luma_later = false;
}

/// 창의 모양이 밝은가(어둡게 모양이 아니다): 덮는 화면의 흐린 바탕이 밝게 보인다.
fn appearance_light(w: &AnyObject) -> bool {
    // SAFETY: 표준 NSAppearance 조회.
    unsafe {
        let ap: Option<Retained<AnyObject>> = msg_send![w, effectiveAppearance];
        let Some(ap) = ap else { return true };
        let (aqua, dark) = (ns("NSAppearanceNameAqua"), ns("NSAppearanceNameDarkAqua"));
        let names = array(&[&*aqua, &*dark]);
        let best: Option<Retained<NSString>> = msg_send![&*ap, bestMatchFromAppearancesWithNames: &*names];
        best.is_none_or(|b| b.to_string() != "NSAppearanceNameDarkAqua")
    }
}

// ---- 멈춘(동결) 탭: 저장해 둔 화면 ----
//
// 에이전트는 멈춘 탭의 화면을 받지 않는다(되살리지 않으려고). 작업공간의 탭이 모두 멈췄으면 화면 받기는 "보여 줄 탭이 없다"고만 알려,
// 미리보기가 빈 상태를 보였다. 이제 멈춘 탭이 동결 때 저장한 마지막 화면(복사본의 뷰포트 이미지)을 대신 보인다. 미리보기(마우스 올리기)는 깨우지 않고
// 네트워크도 쓰지 않는다. 덮는 화면(누르기)과 직접 조작은 보이는 탭을 뒤에서 깨우고, 깨어난 탭의 진짜 화면이 오면 그것으로 바꾼다.

/// 미리보기 아랫줄에 붙는 "저장된 화면" 표시(2026-11-21 제미나이 검수 확정).
const FROZEN_NOTE: &str = "저장된 화면";
/// 저장된 화면도 없는 멈춘 탭의 자리 글(검수 확정).
const FROZEN_NO_IMAGE: &str = "탭이 멈춰 있어요. 누르면 탭을 다시 불러올 수 있어요.";
/// 덮는 화면이 저장된 화면을 보이며 탭을 깨우는 동안의 안내(막대 위, 검수 확정).
const FROZEN_WAKING: &str = "저장된 화면이에요. 최신 화면을 불러오고 있어요.";

/// 화면 칸에 보일 것(`screen_choice`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    /// 받은 진짜 화면.
    Live,
    /// 멈춘 탭의 저장된 화면.
    Saved,
    /// 멈춘 탭인데 저장된 화면을 읽지 못했다: 멈춰 있다는 안내.
    Frozen,
    /// 보여 줄 탭이 없다.
    Empty,
    /// 불러오는 중.
    Loading,
}

/// 화면 칸에 무엇을 보일지: 진짜 화면이 왔으면 그것, 아니면 멈춘 탭의 저장된 화면(다른 탭으로 옮겨 가는 중이어도: 깨운 탭의 첫 화면을 기다린다),
/// 저장된 화면이 없는 멈춘 탭이면 그 안내, 보여 줄 탭이 없으면 빈 상태, 그 밖에는 불러오는 중.
fn screen_choice(live_frame: bool, says_nothing: bool, frozen: bool, saved: bool) -> Screen {
    if live_frame {
        Screen::Live
    } else if saved {
        Screen::Saved
    } else if frozen && says_nothing {
        Screen::Frozen
    } else if says_nothing {
        Screen::Empty
    } else {
        Screen::Loading
    }
}

/// 작업공간의 탭 하나: (대상 id, 멈췄으면 그 탭이 보여 주는 복사본의 id). 탭이 깨어났다가 다시 멈추면 새 복사본을 보여 주므로 복사본 id가 바뀐다.
type TabFreeze = (String, Option<String>);

/// 저장된 화면을 보일 탭: 작업공간의 탭(보이는 탭이 먼저) 가운데 첫 멈춘 탭과 그 복사본.
fn stand_in_tab(tabs: &[TabFreeze]) -> Option<(&str, &str)> {
    tabs.iter().find_map(|(id, copy)| copy.as_deref().map(|c| (id.as_str(), c)))
}

/// 화면을 보이는 곳.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    /// 마우스를 올린 미리보기: 보기만 한다.
    Hover,
    /// 누른 덮는 화면, 직접 조작: 사용자가 이 작업공간을 보려고 골랐다.
    Overlay,
}

/// 뒤에서 깨울 탭: 덮는 화면·직접 조작에서만, 작업공간의 보이는 탭(첫 탭)이 멈췄고 이 덮는 화면이 아직 깨우지 않았을 때. 미리보기는 깨우지 않는다.
fn tab_to_wake<'a>(view: View, tabs: &'a [TabFreeze], woken: &[String]) -> Option<&'a str> {
    if view != View::Overlay {
        return None;
    }
    let (id, copy) = tabs.first()?;
    (copy.is_some() && !woken.contains(id)).then_some(id.as_str())
}

/// 작업공간 `name`의 탭(보이는 탭이 먼저)과 멈춘 탭이 보여 주는 복사본의 id. 컨트롤러가 없으면 모두 멈추지 않은 것으로 본다.
/// 멈춘 탭인데 복사본을 모르면 빈 id로 둔다(그 화면은 읽지 못해 멈춰 있다는 안내가 된다).
fn frozen_tabs(name: &str) -> Vec<TabFreeze> {
    let ids: Vec<String> = with_ui(|u| u.snap.workspaces.iter().find(|w| w.name == name).map(|w| w.tabs.iter().map(|t| t.id.clone()).collect()).unwrap_or_default());
    let Some(c) = crate::engine::controller().filter(|_| !ids.is_empty()) else { return ids.into_iter().map(|id| (id, None)).collect() };
    let frozen: Vec<String> = c.list_tabs().into_iter().filter(|t| t.frozen).map(|t| t.id).collect();
    ids.into_iter()
        .map(|id| {
            let copy = frozen.contains(&id).then(|| c.frozen_copy(&id).unwrap_or_default());
            (id, copy)
        })
        .collect()
}

/// 읽어 둔 저장된 화면을 탭 몇 개까지 두는가(보이고 있는 것은 넘어도 버리지 않는다).
const SAVED_KEEP: usize = 8;

/// 작업공간의 저장된 화면을 보일 수 있는가(`SavedScreens::lookup`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Saved {
    /// 멈춘 탭이 없다.
    NotFrozen,
    /// 멈춘 탭의 저장된 화면을 메인 스레드 밖에서 읽는 중.
    Loading,
    /// 멈춘 탭인데 저장된 화면이 없다.
    NoImage,
    Image(Vec<u8>),
}

impl Saved {
    fn jpeg(&self) -> Option<&[u8]> {
        match self {
            Saved::Image(j) => Some(j),
            _ => None,
        }
    }
}

/// 화면 칸에 무엇을 보일지(`screen_choice`): 진짜 화면이 없을 때 저장된 화면 상태 `s`에 따라. 읽는 중이면 불러오는 중을 보인다.
fn saved_choice(says_nothing: bool, s: &Saved) -> Screen {
    match s {
        Saved::Loading => Screen::Loading,
        _ => screen_choice(false, says_nothing, *s != Saved::NotFrozen, s.jpeg().is_some()),
    }
}

/// 멈춘 탭의 저장된 화면. 복사본 파일을 읽고 푸는 일은 메인 스레드를 100 ms 넘게 막을 수 있어 다른 스레드에서 하고(`load_saved_screen`),
/// 여기에는 (탭 id, 복사본 id)마다 읽은 것과, 진짜 화면 대신 보이고 있는 것을 (작업공간 이름, 탭 id, 복사본 id)로 적어 둔다.
/// 복사본 id까지 보는 것은, 탭이 깨어났다가 다시 멈추면 새 복사본에 새 화면이 저장되기 때문이다: 탭 id로만 적으면 다시 멈춘 탭에 옛 화면을 보였다.
/// 보이고 있는 탭이 작업공간에서 빠지면(닫혔다) 그 화면은 거둔다: 다른 멈춘 탭이 남아 있어도 닫힌 탭의 화면을 보이지 않는다.
#[derive(Default)]
struct SavedScreens {
    /// 읽은 (탭, 복사본)과 그 JPEG(저장된 화면이 없으면 None), 오래된 것이 앞.
    loaded: Vec<(String, String, Option<Vec<u8>>)>,
    /// 읽는 중인 (탭, 복사본).
    loading: Vec<(String, String)>,
    /// 진짜 화면 대신 보이고 있는 것: (작업공간 이름, 탭 id, 복사본 id).
    shown: Vec<(String, String, String)>,
}

impl SavedScreens {
    fn image_of(&self, tab: &str, copy: &str) -> Option<&Option<Vec<u8>>> {
        self.loaded.iter().find(|(t, c, _)| t == tab && c == copy).map(|(_, _, j)| j)
    }

    /// 작업공간 `ws`(탭은 `tabs`, 보이는 탭이 먼저)에 보일 저장된 화면과, 새로 읽기 시작할 (탭, 복사본).
    /// 이미 보이고 있는 것이 먼저다: 그 탭이 아직 작업공간에 있고, 깨우는 중이거나(더 이상 멈춘 탭이 아니다) 같은 복사본으로 멈춰 있으면.
    /// 그 탭이 다른 복사본으로 다시 멈췄으면 옛 화면이므로 거둔다. 아니면 첫 멈춘 탭의 지금 복사본 것이다.
    fn lookup(&mut self, ws: &str, tabs: &[TabFreeze]) -> (Saved, Option<(String, String)>) {
        if let Some(i) = self.shown.iter().position(|(w, _, _)| w == ws) {
            let (_, tab, copy) = &self.shown[i];
            let current = tabs.iter().find(|(id, _)| id == tab).is_some_and(|(_, now)| now.as_ref().is_none_or(|c| c == copy));
            if let Some(Some(j)) = current.then(|| self.image_of(tab, copy)).flatten() {
                return (Saved::Image(j.clone()), None);
            }
            // 보이던 탭이 닫혔거나(작업공간에서 빠졌다) 다시 멈춰 새 화면이 저장됐다: 거두고 지금 멈춘 탭을 고른다
            self.shown.remove(i);
        }
        // 이 작업공간에서 깨어난 탭과 다른 복사본으로 다시 멈춘 탭의 읽은 것은 버린다
        self.loaded.retain(|(t, c, _)| !tabs.iter().any(|(id, now)| id == t && now.as_deref() != Some(c.as_str())));
        let Some((tab, copy)) = stand_in_tab(tabs) else { return (Saved::NotFrozen, None) };
        match self.image_of(tab, copy) {
            Some(Some(j)) => {
                let j = j.clone();
                self.shown.push((ws.to_string(), tab.to_string(), copy.to_string()));
                (Saved::Image(j), None)
            }
            Some(None) => (Saved::NoImage, None),
            None if self.loading.iter().any(|(t, c)| t == tab && c == copy) => (Saved::Loading, None),
            None => {
                self.loading.push((tab.to_string(), copy.to_string()));
                (Saved::Loading, Some((tab.to_string(), copy.to_string())))
            }
        }
    }

    /// 탭 `tab`의 복사본 `copy`의 저장된 화면을 다 읽었다. 보이고 있지 않은 오래된 것부터 버려 `SAVED_KEEP`개까지 둔다.
    fn finished(&mut self, tab: &str, copy: &str, jpeg: Option<Vec<u8>>) {
        self.loading.retain(|(t, c)| !(t == tab && c == copy));
        self.loaded.retain(|(t, c, _)| !(t == tab && c == copy));
        self.loaded.push((tab.to_string(), copy.to_string(), jpeg));
        while self.loaded.len() > SAVED_KEEP {
            let Some(i) = self.loaded.iter().position(|(t, c, _)| !self.shown.iter().any(|(_, st, sc)| st == t && sc == c)) else { break };
            self.loaded.remove(i);
        }
    }

    /// 작업공간 `ws`의 진짜 화면이 왔다: 대신 보이던 저장된 화면을 거둔다. 거둔 것이 있었는가.
    fn live(&mut self, ws: &str) -> bool {
        let before = self.shown.len();
        self.shown.retain(|(w, _, _)| w != ws);
        self.shown.len() != before
    }

    fn is_shown(&self, ws: &str) -> bool {
        self.shown.iter().any(|(w, _, _)| w == ws)
    }

    /// 새 상태(`workspaces`: 작업공간 이름과 그 탭 id들)에서 보이던 탭이 그 작업공간에서 빠졌으면 거둔다. 작업공간 자체가 잠깐 빠진 것은 기다린다.
    /// 거둔 것이 있었는가(그 화면 칸을 다시 그린다).
    fn tabs_changed(&mut self, workspaces: &[(String, Vec<String>)]) -> bool {
        let before = self.shown.len();
        self.shown.retain(|(w, tab, _)| workspaces.iter().find(|(name, _)| name == w).is_none_or(|(_, tabs)| tabs.contains(tab)));
        self.shown.len() != before
    }

    /// 지금 열린 미리보기·덮는 화면(`keep`)이 보이지 않는 작업공간의 것은 거둔다.
    fn keep_only(&mut self, keep: &[String]) {
        self.shown.retain(|(w, _, _)| keep.contains(w));
    }
}

/// 작업공간 `name`의 저장된 화면. 읽지 않은 멈춘 탭이면 다른 스레드에서 읽기 시작하고 `Saved::Loading`을 돌려준다:
/// 다 읽으면 메인 스레드에서 화면 칸을 다시 그린다(`saved_screen_loaded`).
fn saved_screen(name: &str) -> Saved {
    let tabs = frozen_tabs(name);
    let (saved, load) = with_ui(|u| u.saved.lookup(name, &tabs));
    if let Some((tab, copy)) = load {
        load_saved_screen(tab, copy);
    }
    saved
}

/// 동결 탭 `tab`이 보여 주는 복사본 `copy`의 마지막 활성 화면(JPEG)을 메인 스레드 밖에서 읽는다. 되살리지도 네트워크를 쓰지도 않는다(`Controller::copy_screen`).
fn load_saved_screen(tab: String, copy: String) {
    let Some(c) = crate::engine::controller().cloned() else {
        with_ui(|u| u.saved.finished(&tab, &copy, None));
        return;
    };
    let (t, cp) = (tab.clone(), copy.clone());
    let spawned = std::thread::Builder::new().name("saved-screen".into()).spawn(move || {
        let started = Instant::now();
        let jpeg = (!cp.is_empty()).then(|| c.copy_screen(&cp)).flatten().map(|(jpeg, _, _)| jpeg);
        let mut task = SavedScreenReady::new(t, cp, jpeg, started.elapsed().as_millis() as u64);
        post_task(ThreadId::UI, Some(&mut task));
    });
    if spawned.is_err() {
        tabripple_core::trace::log("agent-ui: could not start reading a frozen tab's saved screen");
        with_ui(|u| u.saved.finished(&tab, &copy, None));
    }
}

wrap_task! {
    struct SavedScreenReady {
        tab: String,
        copy: String,
        jpeg: Option<Vec<u8>>,
        ms: u64,
    }

    impl Task {
        fn execute(&self) {
            saved_screen_loaded(&self.tab, &self.copy, self.jpeg.clone(), self.ms);
        }
    }
}

/// 멈춘 탭의 저장된 화면을 다 읽었다(UI 스레드): 진짜 화면이 없는 화면 칸을 다시 그린다.
fn saved_screen_loaded(tab: &str, copy: &str, jpeg: Option<Vec<u8>>, ms: u64) {
    let kb = jpeg.as_ref().map(|j| j.len() / 1024);
    with_ui(|u| u.saved.finished(tab, copy, jpeg));
    match kb {
        Some(kb) => tabripple_core::trace::log(format!("agent-ui: read a frozen tab's saved screen off the main thread ({kb} KB in {ms} ms)")),
        None => tabripple_core::trace::log(format!("agent-ui: a frozen tab has no saved screen (looked off the main thread in {ms} ms)")),
    }
    repaint_saved();
}

/// 진짜 화면이 없는 미리보기·덮는 화면의 화면 칸을 저장된 화면 상태에 맞춰 다시 그린다(읽기를 마쳤다, 보이던 탭이 닫혔다).
fn repaint_saved() {
    let preview_waiting = with_ui(|u| u.preview.is_some() && preview_source(u).is_none_or(|s| s.last.is_none()));
    if preview_waiting {
        paint_last();
    }
    let overlay = with_ui(|u| {
        let o = u.overlay.as_ref()?;
        let s = u.overlay_stream.as_ref().filter(|s| s.ws == o.ws);
        s.is_none_or(|s| s.last.is_none()).then(|| (o.ws.clone(), o.image.clone(), o.placeholder.clone(), s.is_some_and(|s| s.empty)))
    });
    if let Some((ws, image, placeholder, empty)) = overlay {
        let saved = saved_screen(&ws);
        if let Some(size) = show_choice(&image, &placeholder, saved_choice(empty, &saved), saved.jpeg()) {
            overlay_note_image(size);
        }
    }
    update_preview_notes();
    apply_caption();
}

/// 화면 칸 하나(이미지 뷰, 자리 글)에 `choice`를 보인다(진짜 화면은 부른 쪽이 그린다). 그린 저장된 화면의 크기를 돌려준다.
fn show_choice(image: &AnyObject, placeholder: &AnyObject, choice: Screen, saved: Option<&[u8]>) -> Option<NSSize> {
    match (choice, saved) {
        (Screen::Saved, Some(jpeg)) => paint(image, placeholder, jpeg),
        (Screen::Frozen, _) => {
            show_placeholder(image, placeholder, FROZEN_NO_IMAGE);
            None
        }
        (Screen::Empty, _) => {
            show_placeholder(image, placeholder, t::PREVIEW_EMPTY);
            None
        }
        (Screen::Loading, _) => {
            show_placeholder(image, placeholder, t::PREVIEW_LOADING);
            None
        }
        _ => None,
    }
}

/// 덮는 화면·직접 조작이 작업공간 `name`의 보이는 탭이 멈췄으면 뒤에서 깨운다(한 번만). 깨운 탭의 진짜 화면이 오면 저장된 화면을 그것으로 바꾼다.
fn wake_visible_tab(name: &str) {
    let tabs = frozen_tabs(name);
    let woken = with_ui(|u| u.overlay.as_ref().map(|o| o.woken.clone()).unwrap_or_default());
    let Some(tab) = tab_to_wake(View::Overlay, &tabs, &woken).map(str::to_string) else { return };
    with_overlay(|x| x.woken.push(tab.clone()));
    tabripple_core::trace::log("agent-ui: waking the workspace's frozen visible tab in the background");
    crate::overlaylog::line("waking the frozen visible tab");
    crate::engine::wake_tab(tab);
}

/// 지금 열린 미리보기·덮는 화면이 보이지 않는 작업공간의 저장된 화면은 버린다.
fn prune_stand_ins() {
    with_ui(|u| {
        let keep: Vec<String> = u.preview_ws.iter().cloned().chain(u.overlay.as_ref().map(|o| o.ws.clone())).collect();
        u.saved.keep_only(&keep);
    });
}

/// 덮는 화면의 막대 위 안내: 저장된 화면을 보이는 동안은 그렇다고, 아니면 AI가 조종하는 동안의 보기 전용 안내.
fn apply_caption() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    let saved = with_ui(|u| u.saved.is_shown(&o.ws));
    let agent = overlay_ws().is_none_or(|w| w.control == Control::Agent);
    // SAFETY: 표준 NSTextField 메시지, 메인 스레드.
    unsafe {
        let _: () = msg_send![&*o.caption, setStringValue: &*ns(if saved { FROZEN_WAKING } else { t::OVERLAY_VIEW_ONLY })];
        let _: () = msg_send![&*o.caption, setHidden: !(saved || agent)];
    }
}

fn preview_frame(generation: u64, f: PreviewFrame) {
    // 이 화면을 그릴 곳: 같은 작업공간을 보이는 미리보기 패널, 그리고 이것이 덮는 화면의 화면 받기면 덮는 화면
    let (ws, image_view, overlay_view) = with_ui(|u| {
        let in_preview = u.stream.as_ref().is_some_and(|s| s.generation == generation);
        let in_overlay = u.overlay_stream.as_ref().is_some_and(|s| s.generation == generation);
        let ws = match (in_preview, in_overlay) {
            (true, _) => u.stream.as_ref().map(|s| s.ws.clone()),
            (_, true) => u.overlay_stream.as_ref().map(|s| s.ws.clone()),
            _ => None,
        };
        let Some(ws) = ws else { return (None, None, None) };
        let image = u.preview.as_ref().filter(|_| u.preview_ws.as_deref() == Some(ws.as_str())).and_then(|p| p.image.clone().zip(p.placeholder.clone()));
        let overlay = u.overlay.as_ref().filter(|o| in_overlay && o.ws == ws).map(|o| (o.image.clone(), o.placeholder.clone()));
        (Some(ws), image, overlay)
    });
    // 덮는 화면의 AI 커서는 화면이 보이는 탭과 그 화면의 크기(메타데이터)로 자리를 정한다
    if overlay_view.is_some() {
        let tab = (!f.tab.is_empty()).then(|| f.tab.clone());
        let meta = if f.jpeg.is_empty() { None } else { f.meta };
        let changed = with_ui(|u| match u.overlay.as_mut() {
            Some(o) if o.frame_tab != tab || o.meta != meta => {
                o.frame_tab = tab;
                o.meta = meta;
                true
            }
            _ => false,
        });
        if changed {
            sync_cursor_now();
        }
    }
    if f.jpeg.is_empty() {
        let live = with_ui(|u| match stream_of(u, generation) {
            Some(s) => {
                s.last = None;
                s.empty = f.is_nothing();
                true
            }
            None => false,
        });
        if live {
            tabripple_core::trace::log(if f.is_nothing() { "agent-ui: preview has nothing to show" } else { "agent-ui: preview switched to another tab" });
            // 살아 있는 탭이 없다(모두 멈췄다), 깨운 탭으로 옮겨 가는 중: 멈춘 탭의 저장된 화면이 있으면 그것을 보인다
            let saved = ws.as_deref().map(saved_screen).unwrap_or(Saved::NotFrozen);
            let choice = saved_choice(f.is_nothing(), &saved);
            if let Some((image, placeholder)) = &image_view {
                show_choice(image, placeholder, choice, saved.jpeg());
            }
            if let Some((image, placeholder)) = &overlay_view {
                if let Some(size) = show_choice(image, placeholder, choice, saved.jpeg()) {
                    overlay_note_image(size);
                }
            }
            update_preview_notes();
            apply_caption();
        }
        return;
    }
    // 진짜 화면이 왔다: 대신 보이던 저장된 화면을 거둔다
    let had_stand_in = with_ui(|u| {
        if let Some(s) = stream_of(u, generation) {
            s.empty = false;
        }
        ws.as_deref().is_some_and(|w| u.saved.live(w))
    });
    if had_stand_in {
        tabripple_core::trace::log("agent-ui: the live screen replaced the frozen tab's saved screen");
        update_preview_notes();
        apply_caption();
    }
    // 패널이 아직 없어도(미리 받는 중) 지표는 센다
    let bytes = f.jpeg.len();
    let latency = with_ui(|u| {
        let opened_at = u.opened_at;
        let s = stream_of(u, generation)?;
        s.frames += 1;
        s.window_frames += 1;
        s.window_bytes += bytes;
        let first = if s.first_logged { None } else { opened_at.map(|o| o.elapsed()) };
        if first.is_some() {
            s.first_logged = true;
        }
        first
    });
    if let Some(d) = latency {
        tabripple_core::trace::log(format!("agent-ui: preview first frame {} ms after the pointer reached the indicator", d.as_millis()));
    }
    with_ui(|u| {
        if let Some(s) = stream_of(u, generation) {
            let el = s.window_start.elapsed();
            if el >= Duration::from_secs(2) {
                let fps = s.window_frames as f64 / el.as_secs_f64();
                tabripple_core::trace::log(format!("agent-ui: preview {:.1} fps ({} frames in {} ms, avg {} KB)", fps, s.window_frames, el.as_millis(), s.window_bytes / s.window_frames.max(1) as usize / 1024));
                s.window_start = Instant::now();
                s.window_frames = 0;
                s.window_bytes = 0;
            }
        }
    });
    with_ui(|u| {
        if let Some(s) = stream_of(u, generation) {
            s.last = Some(f.jpeg.clone());
        }
    });
    if image_view.is_none() && overlay_view.is_none() {
        return;
    }
    let Some(img) = decode(&f.jpeg) else { return };
    if let Some((image, placeholder)) = image_view {
        show_image(&image, &placeholder, &img);
    }
    if let Some((image, placeholder)) = overlay_view {
        show_image(&image, &placeholder, &img);
        overlay_note_image(unsafe { msg_send![&*img, size] });
    }
}

/// 화면을 지우고 자리 글(불러오는 중, 보여 줄 화면이 없음)을 보인다.
fn show_placeholder(image: &AnyObject, placeholder: &AnyObject, text: &str) {
    // SAFETY: 표준 NSImageView·NSTextField 메시지, 메인 스레드.
    unsafe {
        let _: () = msg_send![image, setImage: std::ptr::null::<AnyObject>()];
        let _: () = msg_send![placeholder, setStringValue: &*ns(text)];
        let _: () = msg_send![placeholder, setHidden: false];
    }
}

/// JPEG 바이트를 NSImage로 푼다(한 장을 미리보기와 덮는 화면이 함께 쓴다).
fn decode(jpeg: &[u8]) -> Option<Retained<AnyObject>> {
    // SAFETY: JPEG 바이트에서 NSImage를 만든다.
    unsafe {
        let data: Retained<AnyObject> = msg_send![class!(NSData), dataWithBytes: jpeg.as_ptr() as *const std::ffi::c_void, length: jpeg.len()];
        let a: Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
        msg_send![a, initWithData: &*data]
    }
}

/// 이미지를 이미지 뷰에 두고 자리 글을 숨긴다.
fn show_image(image: &AnyObject, placeholder: &AnyObject, img: &AnyObject) {
    // SAFETY: 표준 NSImageView·NSTextField 메시지, 메인 스레드.
    unsafe {
        let _: () = msg_send![image, setImage: img];
        let _: () = msg_send![placeholder, setHidden: true];
    }
}

/// JPEG 바이트를 이미지 뷰에 그린다. 그린 이미지의 크기를 돌려준다.
fn paint(image: &AnyObject, placeholder: &AnyObject, jpeg: &[u8]) -> Option<NSSize> {
    let img = decode(jpeg)?;
    show_image(image, placeholder, &img);
    Some(unsafe { msg_send![&*img, size] })
}

// ---- 펼치기 ----

/// 창의 표시기가 화면에서 차지하는 자리. 숨은 표시기(작업공간이 없다, 창이 전체 화면이다)는 자리가 없다: 마우스를 올려도 펼치지 않는다.
fn indicator_screen_rect(window: &AnyObject) -> Option<NSRect> {
    let view = with_ui(|u| u.indicators.iter().find(|i| std::ptr::eq(Retained::as_ptr(&i.window), window)).map(|i| i.view.clone()))?;
    // SAFETY: 표준 NSView/NSWindow 좌표 변환.
    unsafe {
        let hidden: Bool = msg_send![&*view, isHiddenOrHasHiddenAncestor];
        if hidden.as_bool() {
            return None;
        }
        let b: NSRect = msg_send![&*view, bounds];
        let in_window: NSRect = msg_send![&*view, convertRect: b, toView: std::ptr::null::<AnyObject>()];
        Some(msg_send![window, convertRectToScreen: in_window])
    }
}

fn open_ui() {
    // 미리보기를 펼치는 지금, 덮는 화면의 효과 셰이더를 뒤에서 컴파일해 둔다(처음 한 번, 약 75ms): 누를 때 메인 스레드가 기다리지 않게
    crate::overlay_fx::Gpu::warm();
    // 마우스가 있는 표시기의 창. 덮는 화면이 덮은 창은 뺀다(그 창의 표시기는 덮는 화면 밑에 있다)
    // 숨은 표시기(창이 전체 화면이다)의 창도 뺀다
    let free = |u: &Ui, i: &Ind| {
        let hidden: Bool = unsafe { msg_send![&*i.view, isHiddenOrHasHiddenAncestor] };
        !hidden.as_bool() && !u.overlay.as_ref().is_some_and(|o| Retained::as_ptr(&o.parent) == Retained::as_ptr(&i.window))
    };
    // 마우스 아래의 표시기 가운데 다른 창에 덮이지 않은 것(겹친 두 창의 표시기라면 앞 창의 것). `indicator_on_top`은 UI 상태를 읽으므로 후보를 먼저 꺼내 둔다
    let candidates: Vec<(Retained<AnyObject>, Retained<HoverView>)> = with_ui(|u| {
        if u.inside.iter().any(|(r, _)| *r == ROLE_INDICATOR) { u.indicators.iter().filter(|i| free(u, i)).map(|i| (i.window.clone(), i.view.clone())).collect() } else { Vec::new() }
    });
    let mouse: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
    let hovered = candidates.into_iter().find(|(w, v)| unsafe { hover_over(v) } && indicator_on_top(Retained::as_ptr(w), mouse)).map(|(w, _)| w);
    let window = hovered.or_else(|| with_ui(|u| u.indicators.iter().find(|i| free(u, i)).map(|i| i.window.clone())));
    let Some(window) = window else { return };
    let Some(anchor) = indicator_screen_rect(&window) else { return };
    let names: Vec<String> = with_ui(|u| u.snap.workspaces.iter().map(|w| w.name.clone()).collect());
    if names.is_empty() {
        return;
    }
    with_ui(|u| {
        u.open_window = Some(window.clone());
        u.opened_at.get_or_insert_with(Instant::now);
    });
    // 접히던 중에 다시 펼친다: 접던 패널(투명해지는 중)은 기다리지 않고 지금 떼어 낸다. 그대로 두면 아무도 치우지 않아 투명한 패널이 창에 붙은 채 남는다
    cancel(sel!(finishFold:));
    finish_fold();
    rebuild_list_if_open();
    log_rect("indicator", anchor);
    tabripple_core::trace::log(format!("agent-ui: unfolded ({} workspace(s))", names.len()));
}

/// 마우스가 이 뷰 위에 있는가(`inside`는 역할만 담으므로 창 좌표로 확인한다).
unsafe fn hover_over(view: &HoverView) -> bool {
    unsafe {
        let w: *mut AnyObject = msg_send![view, window];
        if w.is_null() {
            return false;
        }
        let p: NSPoint = msg_send![w, mouseLocationOutsideOfEventStream];
        let local: NSPoint = msg_send![view, convertPoint: p, fromView: std::ptr::null::<AnyObject>()];
        let b: NSRect = msg_send![view, bounds];
        local.x >= b.origin.x && local.x <= b.origin.x + b.size.width && local.y >= b.origin.y && local.y <= b.origin.y + b.size.height
    }
}

fn make_panel(parent: &AnyObject, frame: NSRect) -> Retained<AnyObject> {
    // SAFETY: 표준 NSPanel. 비활성(nonactivating) 패널, 테두리 없음, 투명 바탕. 키·메인 창이 되지 않는다.
    unsafe {
        let a: Allocated<AnyObject> = msg_send![class!(NSPanel), alloc];
        let win: Retained<AnyObject> = msg_send![a, initWithContentRect: frame, styleMask: (1usize << 7), backing: 2usize, defer: false];
        let clear: Retained<AnyObject> = msg_send![class!(NSColor), clearColor];
        let _: () = msg_send![&*win, setOpaque: false];
        let _: () = msg_send![&*win, setBackgroundColor: &*clear];
        let _: () = msg_send![&*win, setHasShadow: true];
        let _: () = msg_send![&*win, setReleasedWhenClosed: false];
        let _: () = msg_send![&*win, setHidesOnDeactivate: false];
        let _: () = msg_send![&*win, setExcludedFromWindowsMenu: true];
        let _: () = msg_send![&*win, setBecomesKeyOnlyIfNeeded: true];
        // 포인터가 목록·미리보기 안에서 움직이는 것도 받아야 행 위로 옮겼을 때 미리보기가 바뀐다
        let _: () = msg_send![&*win, setAcceptsMouseMovedEvents: true];
        // Exposé·창 순환에서 빠지고 전체 화면 창 위에도 나올 수 있게
        let _: () = msg_send![&*win, setCollectionBehavior: (1usize << 3) | (1 << 6) | (1 << 8)];
        // 탭리플이 뒤에 있어도 앞의 다른 앱 창에 가리지 않게 떠 있는 패널 층(NSFloatingWindowLevel 3)에 둔다. 표시기 창이 그보다 높으면 그 층을 따른다
        let lvl: isize = msg_send![parent, level];
        let _: () = msg_send![&*win, setLevel: lvl.max(3)];
        let _: () = msg_send![&*win, setAlphaValue: 0.0f64];
        hidden_ws::mark_user(Retained::as_ptr(&win) as *mut AnyObject);
        win
    }
}

fn label(text: &str, size: f64, bold: bool, frame: NSRect, secondary: bool) -> Retained<AnyObject> {
    unsafe {
        let l: Retained<AnyObject> = msg_send![class!(NSTextField), labelWithString: &*ns(text)];
        let font: Retained<AnyObject> = if bold { msg_send![class!(NSFont), boldSystemFontOfSize: size] } else { msg_send![class!(NSFont), systemFontOfSize: size] };
        let _: () = msg_send![&*l, setFont: &*font];
        let color: Retained<AnyObject> = if secondary { msg_send![class!(NSColor), secondaryLabelColor] } else { msg_send![class!(NSColor), labelColor] };
        let _: () = msg_send![&*l, setTextColor: &*color];
        let _: () = msg_send![&*l, setFrame: frame];
        // NSLineBreakByTruncatingTail
        let _: () = msg_send![&*l, setLineBreakMode: 4usize];
        l
    }
}

fn end_button(frame: NSRect, tag: isize) -> Retained<AnyObject> {
    unsafe {
        let a: Allocated<AnyObject> = msg_send![class!(NSButton), alloc];
        let b: Retained<AnyObject> = msg_send![a, initWithFrame: frame];
        let _: () = msg_send![&*b, setTitle: &*ns(t::END_BUTTON)];
        let _: () = msg_send![&*b, setBezelStyle: 1usize];
        let _: () = msg_send![&*b, setControlSize: 1isize];
        let font: Retained<AnyObject> = msg_send![class!(NSFont), systemFontOfSize: 11.0f64];
        let _: () = msg_send![&*b, setFont: &*font];
        let c = controller();
        let _: () = msg_send![&*b, setTarget: &*c];
        let _: () = msg_send![&*b, setAction: sel!(endPressed:)];
        let _: () = msg_send![&*b, setTag: tag];
        let _: () = msg_send![&*b, setToolTip: &*ns(t::END_BUTTON_HELP)];
        b
    }
}

/// 창이 있는 화면의 보이는 영역(메뉴 막대·Dock 제외).
fn screen_visible(window: &AnyObject) -> Option<NSRect> {
    // SAFETY: 표준 NSWindow·NSScreen 조회.
    unsafe {
        let screen: *mut AnyObject = msg_send![window, screen];
        (!screen.is_null()).then(|| msg_send![screen, visibleFrame])
    }
}

const PANEL_GAP: f64 = 6.0;

/// 두 패널을 한 번에 배치한다. 화면 끝에서 미리보기만 위로 밀면 목록을 가린다.
/// 표시기 아래가 좁으면 위로 펼치고, 목록이 길면 행 대신 스크롤 영역의 높이를 줄인다.
fn popup_frames(anchor: NSRect, visible: Option<NSRect>, count: usize) -> (NSRect, NSRect) {
    let (pw, mut ph) = preview_size(visible.map(|v| v.size));
    let mut lh = if count > 1 { count as f64 * ROW_H + 2.0 * PANEL_GAP } else { 0.0 };
    let gap = if count > 1 { PANEL_GAP } else { 0.0 };
    let mut above = false;
    if let Some(v) = visible {
        let below = anchor.origin.y - v.origin.y - 2.0 * PANEL_GAP;
        let over = v.max().y - anchor.max().y - 2.0 * PANEL_GAP;
        above = below < lh + gap + ph && over > below;
        let room = if above { over } else { below };
        ph = ph.min(room - gap - lh.min((room / 3.0).max(2.0 * ROW_H + 2.0 * PANEL_GAP)));
        lh = lh.min(room - gap - ph);
    }
    let right = anchor.max().x;
    let list_y = if above { anchor.max().y + PANEL_GAP } else { anchor.origin.y - PANEL_GAP - lh };
    let preview_y = if above { list_y + lh + gap } else { list_y - gap - ph };
    let place = |r| visible.map_or(r, |v| clamp_rect(r, v));
    (place(rect(right - LIST_W, list_y, LIST_W, lh)), place(rect(right - pw, preview_y, pw, ph)))
}

fn clamp_rect(mut r: NSRect, vf: NSRect) -> NSRect {
    r.origin.x = r.origin.x.min(vf.origin.x + vf.size.width - r.size.width - 6.0).max(vf.origin.x + 6.0);
    r.origin.y = r.origin.y.max(vf.origin.y + 6.0).min(vf.origin.y + vf.size.height - r.size.height - 6.0);
    r
}

/// 미리보기 패널의 크기(폭, 높이): 화면 칸 560×370 밑에 이름·상태 줄. 화면(보이는 영역 `visible`)이 작으면 화면 칸의 비율을 지키며 줄인다.
fn preview_size(visible: Option<NSSize>) -> (f64, f64) {
    let mut scale: f64 = 1.0;
    if let Some(v) = visible {
        let max_w = (v.width - 24.0).max(0.0);
        let max_h = (v.height * 0.75 - FOOTER_H).max(0.0);
        scale = scale.min(max_w / PREVIEW_W).min(max_h / PREVIEW_IMG_H).max(0.45);
    }
    ((PREVIEW_IMG_W * scale).round() + 2.0, (PREVIEW_IMG_H * scale).round() + FOOTER_H + 1.0)
}

/// 이미지가 도착하기 전부터 최종 프레임에 둔다. 펼칠 때는 투명도만 바꾼다.
fn build_preview_panel(window: &AnyObject, target: NSRect, ws: &str) {
    let mtm = mtm();
    let (pw, ph) = (target.size.width, target.size.height);
    let win = make_panel(window, target);
    let content = HoverView::new(mtm, rect(0.0, 0.0, pw, ph), ROLE_PREVIEW, 0);
    unsafe {
        let _: () = msg_send![&*content, setAutoresizingMask: 18usize];
        let ia: Allocated<AnyObject> = msg_send![class!(NSImageView), alloc];
        let image: Retained<AnyObject> = msg_send![ia, initWithFrame: rect(1.0, FOOTER_H, pw - 2.0, ph - FOOTER_H - 1.0)];
        let _: () = msg_send![&*image, setImageScaling: 3isize];
        let _: () = msg_send![&*image, setAutoresizingMask: 18usize];
        let placeholder = label(t::PREVIEW_LOADING, 12.0, false, rect(0.0, FOOTER_H + (ph - FOOTER_H) / 2.0 - 8.0, pw, 16.0), true);
        let _: () = msg_send![&*placeholder, setAlignment: 1isize];
        let note = label("", 11.0, false, rect(12.0, 6.0, pw - 90.0, 14.0), true);
        let name = label(ws, 13.0, true, rect(12.0, 22.0, pw - 90.0, 17.0), false);
        let idx = -1isize;
        let end = end_button(rect(pw - 64.0, 10.0, 52.0, 22.0), idx);
        let _: () = msg_send![&*content, addSubview: &*image];
        let _: () = msg_send![&*content, addSubview: &*placeholder];
        let _: () = msg_send![&*content, addSubview: &*name];
        let _: () = msg_send![&*content, addSubview: &*note];
        let _: () = msg_send![&*content, addSubview: &*end];
        let _: () = msg_send![&*content, setToolTip: &*ns(t::OPEN_HELP)];
        let _: () = msg_send![&*win, setContentView: &*content];
        // 둥근 모서리 안에서 이미지가 잘리게
        let _: () = msg_send![&*content, setWantsLayer: true];
        let layer: *mut AnyObject = msg_send![&*content, layer];
        let _: () = msg_send![layer, setCornerRadius: 10.0f64];
        let _: () = msg_send![layer, setMasksToBounds: true];
        with_ui(|u| {
            u.preview = Some(Panel { win: win.clone(), name: Some(name), image: Some(image), placeholder: Some(placeholder), note: Some(note) });
            u.preview_ws = Some(ws.to_string());
        });
        let _: () = msg_send![window, addChildWindow: &*win, ordered: 1isize];
        unfold(&win);
        log_rect("preview", target);
    }
    // 패널이 덮는 화면의 화면 받기를 함께 그리면 덮는 화면이 가려져 있어도 받는다
    sync_stream_pause();
    paint_last();
    update_preview_notes();
}

/// 이미 받아 둔 마지막 화면을 미리보기 패널에 그린다.
fn paint_last() {
    let parts = with_ui(|u| {
        let ws = u.preview_ws.clone()?;
        let (last, empty) = preview_source(u).map(|s| (s.last.clone(), s.empty)).unwrap_or((None, false));
        let p = u.preview.as_ref()?;
        Some((ws, p.image.clone()?, p.placeholder.clone()?, last, empty))
    });
    match parts {
        Some((_, i, p, Some(jpeg), _)) => {
            paint(&i, &p, &jpeg);
        }
        // 아직 화면이 없다(보여 줄 탭이 없다는 알림을 패널보다 먼저 받았을 수 있다): 멈춘 탭이면 저장된 화면을 곧바로 보인다
        Some((ws, i, p, None, empty)) => {
            let saved = saved_screen(&ws);
            show_choice(&i, &p, saved_choice(empty, &saved), saved.jpeg());
        }
        None => {}
    }
}

fn build_list_panel(window: &AnyObject, target: NSRect, preview: NSRect, offset_from_top: f64) {
    let mtm = mtm();
    let rows: Vec<(String, String)> = with_ui(|u| u.snap.workspaces.iter().map(|w| (w.name.clone(), row_sub(w))).collect());
    let doc_h = rows.len() as f64 * ROW_H;
    let h = target.size.height;
    let win = make_panel(window, target);
    let content = HoverView::new(mtm, rect(0.0, 0.0, LIST_W, h), ROLE_LIST, 0);
    unsafe {
        let _: () = msg_send![&*content, setAutoresizingMask: 18usize];
        let a: Allocated<AnyObject> = msg_send![class!(NSScrollView), alloc];
        let scroll: Retained<AnyObject> = msg_send![a, initWithFrame: rect(0.0, PANEL_GAP, LIST_W, h - 2.0 * PANEL_GAP)];
        let _: () = msg_send![&*scroll, setDrawsBackground: false];
        let _: () = msg_send![&*scroll, setHasVerticalScroller: (doc_h > h - 2.0 * PANEL_GAP)];
        let viewport: NSSize = msg_send![&*scroll, contentSize];
        let w = viewport.width;
        let document = plain_view(rect(0.0, 0.0, w, doc_h));
        for (i, (name, sub)) in rows.iter().enumerate() {
            let y = doc_h - (i + 1) as f64 * ROW_H;
            let row = HoverView::new(mtm, rect(0.0, y, w, ROW_H), ROLE_ROW, i as isize);
            let nm = label(name, 13.0, true, rect(12.0, 25.0, w - 96.0, 17.0), false);
            let sb = label(sub, 11.0, false, rect(12.0, 8.0, w - 96.0, 14.0), true);
            let idx = with_ui(|u| {
                u.button_names.push(name.clone());
                u.row_subs.push(sb.clone());
                u.button_names.len() as isize - 1
            });
            let end = end_button(rect(w - 72.0, 13.0, 52.0, 22.0), idx);
            let _: () = msg_send![&*row, addSubview: &*nm];
            let _: () = msg_send![&*row, addSubview: &*sb];
            let _: () = msg_send![&*row, addSubview: &*end];
            let _: () = msg_send![&*row, setToolTip: &*ns(t::OPEN_HELP)];
            let _: () = msg_send![&*document, addSubview: &*row];
        }
        let _: () = msg_send![&*scroll, setDocumentView: &*document];
        let _: () = msg_send![&*content, addSubview: &*scroll];
        let _: () = msg_send![&*win, setContentView: &*content];
        let y = (doc_h - viewport.height - offset_from_top).max(0.0);
        let _: () = msg_send![&*document, scrollPoint: NSPoint { x: 0.0, y }];
        let local: NSRect = msg_send![&*win, convertRectFromScreen: preview];
        with_ui(|u| u.list = Some(WorkspaceList { win: win.clone(), document, preview: local }));
        let _: () = msg_send![window, addChildWindow: &*win, ordered: 1isize];
        unfold(&win);
        log_rect("list", target);
        for i in 0..rows.len() {
            let row_y = target.origin.y + PANEL_GAP + doc_h - (i + 1) as f64 * ROW_H - y;
            log_rect(&format!("row {i}"), rect(target.origin.x, row_y, w, ROW_H));
        }
    }
}

/// 목록 행의 둘째 줄: 상태 · 탭 수 · 보이는 탭의 제목.
fn row_sub(w: &tabripple_agent::WorkspaceSummary) -> String {
    format!("{} · {} · {}", row_status(w), t::tab_count(w.tabs.len()), w.tabs.first().map(|t| t.title.clone()).unwrap_or_default())
}

/// 목록이 열려 있을 때 상태가 바뀌었다: 작업공간 구성(이름과 순서)이 같으면 각 행의 상태·탭 수·제목을 그 자리에서 고치고, 다르면 목록을 다시 만든다.
/// 하나만 남으면 그 작업공간의 미리보기로 바꾸고, 모두 사라지면 접는다.
fn rebuild_list_if_open() {
    let Some(window) = with_ui(|u| u.open_window.clone()) else { return };
    let (names, subs) = with_ui(|u| u.snap.workspaces.iter().map(|w| (w.name.clone(), row_sub(w))).unzip::<_, _, Vec<_>, Vec<_>>());
    if names.is_empty() {
        close_ui(false);
        return;
    }
    if names.len() == 1 && with_ui(|u| u.list.is_none() && u.preview_ws.as_ref() == names.first()) {
        return;
    }
    if with_ui(|u| u.button_names == names) {
        let labels: Vec<Retained<AnyObject>> = with_ui(|u| u.row_subs.clone());
        for (l, s) in labels.iter().zip(subs.iter()) {
            // SAFETY: 표준 NSTextField 메시지, 메인 스레드.
            unsafe {
                let _: () = msg_send![&**l, setStringValue: &*ns(s)];
            }
        }
        return;
    }
    let Some(anchor) = indicator_screen_rect(&window) else { close_ui(false); return };
    let (lf, pf) = popup_frames(anchor, screen_visible(&window), names.len());
    let (list, preview, shown) = with_ui(|u| {
        u.hover_row = -1;
        u.inside.retain(|(role, _)| *role == ROLE_INDICATOR);
        u.button_names.clear();
        u.row_subs.clear();
        (u.list.take(), u.preview.take(), u.preview_ws.take())
    });
    let mut offset = 0.0;
    if let Some(list) = list {
        let bounds: NSRect = unsafe { msg_send![&*list.document, bounds] };
        let visible: NSRect = unsafe { msg_send![&*list.document, visibleRect] };
        offset = bounds.max().y - visible.max().y;
        discard_panel(&list.win, &window);
    }
    if let Some(p) = preview {
        discard_panel(&p.win, &window);
    }
    if names.len() > 1 {
        build_list_panel(&window, lf, pf, offset);
    }
    if names.len() == 1 {
        build_preview_panel(&window, pf, &names[0]);
        show_preview_for(&names[0]);
    } else if let Some(ws) = shown.filter(|ws| names.contains(ws)) {
        show_preview_for(&ws);
    } else if with_ui(|u| u.preview.is_none()) {
        stop_stream();
        sync_stream_pause();
    }
    pointer_at(unsafe { msg_send![class!(NSEvent), mouseLocation] });
    reschedule();
    tabripple_core::trace::log(format!("agent-ui: list rebuilt for {} workspace(s)", names.len()));
}

fn update_preview_notes() {
    let info = with_ui(|u| {
        let ws = u.preview_ws.clone()?;
        let w = u.snap.workspaces.iter().find(|w| w.name == ws)?;
        // 멈춘 탭의 저장된 화면을 보이는 중이면 그렇다고 적는다(진짜 화면이 아니다)
        let saved = u.saved.is_shown(&ws);
        let text = if saved { format!("{} · {FROZEN_NOTE} · {}", row_status(w), ws_detail(w)) } else { format!("{} · {}", row_status(w), ws_detail(w)) };
        Some((u.preview.as_ref().and_then(|p| p.note.clone())?, text))
    });
    if let Some((note, text)) = info {
        unsafe {
            let _: () = msg_send![&*note, setStringValue: &*ns(&text)];
        }
    }
}

/// 작업공간의 탭 수와 보이는 탭의 호스트(없으면 제목): `탭 2개 · example.com`.
fn ws_detail(w: &tabripple_agent::WorkspaceSummary) -> String {
    let tab = w.tabs.first();
    let host = tab.map(|t| host_of(&t.url)).unwrap_or_default();
    format!("{} · {}", t::tab_count(w.tabs.len()), if host.is_empty() { tab.map(|t| t.title.clone()).unwrap_or_default() } else { host })
}

/// 주소의 호스트 부분(목록에 주소 전체를 싣지 않는다).
fn host_of(url: &str) -> String {
    url.split("://").nth(1).map(|r| r.split(['/', '?', '#']).next().unwrap_or("")).unwrap_or(url).to_string()
}

/// 목록의 행에 마우스를 올렸다: 그 작업공간의 화면을 보인다.
fn show_preview_for(ws: &str) {
    let scale = with_ui(|u| u.open_window.as_ref().map(|w| backing_scale(Retained::as_ptr(w))));
    ensure_stream(ws, preview_stream_size(scale.unwrap_or(2.0)));
    tabripple_core::trace::log(format!("agent-ui: preview shows workspace {ws:?}"));
    let (window, has_preview, list_rect) = with_ui(|u| (u.open_window.clone(), u.preview.is_some(), u.list.as_ref().map(|l| (l.win.clone(), l.preview))));
    let Some(window) = window else { return };
    // 이미 이 작업공간의 미리보기가 떠 있으면 화면 받기만 이어 간다
    if has_preview {
        if with_ui(|u| u.preview_ws.as_deref() == Some(ws)) {
            return;
        }
        // 작업공간이 바뀌었다: 화면을 비우고 새로 받는다(패널은 그대로 두어 부드럽게 바뀐다)
        let (image, placeholder) = with_ui(|u| (u.preview.as_ref().and_then(|p| p.image.clone()), u.preview.as_ref().and_then(|p| p.placeholder.clone())));
        if let (Some(i), Some(p)) = (image, placeholder) {
            show_placeholder(&i, &p, t::PREVIEW_LOADING);
        }
        with_ui(|u| u.preview_ws = Some(ws.to_string()));
        sync_stream_pause();
        if let Some(n) = with_ui(|u| u.preview.as_ref().and_then(|p| p.name.clone())) {
            unsafe {
                let _: () = msg_send![&*n, setStringValue: &*ns(ws)];
            }
        }
        // 덮는 화면이 이미 받고 있는 작업공간이면 그 마지막 화면을 바로 그린다(변하지 않는 페이지는 새 화면이 늦게 온다)
        paint_last();
        update_preview_notes();
        return;
    }
    let Some((list, local)) = list_rect else { return };
    let target: NSRect = unsafe { msg_send![&*list, convertRectToScreen: local] };
    build_preview_panel(&window, target, ws);
}

fn unfold(win: &AnyObject) {
    fade_panel(win, 1.0);
    unsafe {
        let _: () = msg_send![win, orderFront: std::ptr::null::<AnyObject>()];
    }
}

/// 펼치고 접는 동안에도 두 패널은 각자의 자리를 지킨다.
fn fade_panel(win: &AnyObject, alpha: f64) {
    unsafe {
        let ctx = class!(NSAnimationContext);
        let _: () = msg_send![ctx, beginGrouping];
        let cur: Retained<AnyObject> = msg_send![ctx, currentContext];
        let _: () = msg_send![&*cur, setDuration: ANIM];
        if let Some(tf) = objc2::runtime::AnyClass::get(c"CAMediaTimingFunction") {
            let f: Retained<AnyObject> = msg_send![tf, functionWithName: &*ns("easeOut")];
            let _: () = msg_send![&*cur, setTimingFunction: &*f];
        }
        let anim: Retained<AnyObject> = msg_send![win, animator];
        let _: () = msg_send![&*anim, setAlphaValue: alpha];
        let _: () = msg_send![ctx, endGrouping];
    }
}

fn discard_panel(win: &AnyObject, parent: &AnyObject) {
    unsafe {
        let _: () = msg_send![parent, removeChildWindow: win];
        let _: () = msg_send![win, orderOut: std::ptr::null::<AnyObject>()];
    }
}

/// 접는다. `animated`면 제자리에서 투명해진 뒤 사라진다.
fn close_ui(animated: bool) {
    cancel(sel!(openCheck:));
    cancel(sel!(closeCheck:));
    let (window, list, preview) = with_ui(|u| {
        u.inside.clear();
        u.hover_row = -1;
        u.preview_ws = None;
        u.button_names.clear();
        u.row_subs.clear();
        (u.open_window.take(), u.list.take(), u.preview.take())
    });
    // 미리보기의 화면 받기만 멈춘다(덮는 화면의 것은 그대로: 패널이 함께 그리던 그것이 이제 보이지 않으면 멈춘다)
    stop_stream();
    sync_stream_pause();
    with_ui(|u| u.opened_at = None);
    prune_stand_ins();
    let Some(window) = window else { return };
    let panels: Vec<_> = [list.map(|p| p.win), preview.map(|p| p.win)].into_iter().flatten().collect();
    if animated {
        for p in &panels {
            // 사라지는 패널은 누름을 받지 않는다.
            unsafe { let _: () = msg_send![&**p, setIgnoresMouseEvents: true]; }
            fade_panel(p, 0.0);
        }
        FOLDING.with(|f| f.borrow_mut().extend(panels.into_iter().map(|p| (p, window.clone()))));
        schedule(sel!(finishFold:), ANIM + 0.05);
    } else {
        for p in &panels {
            discard_panel(p, &window);
        }
        // 앞서 접히던 패널도 함께 치운다
        cancel(sel!(finishFold:));
        finish_fold();
    }
    tabripple_core::trace::log("agent-ui: folded");
}

thread_local! {
    static FOLDING: RefCell<Vec<(Retained<AnyObject>, Retained<AnyObject>)>> = const { RefCell::new(Vec::new()) };
}

fn finish_fold() {
    // 접던 패널만 치운다(새로 펼친 패널은 FOLDING에 없다)
    let items: Vec<_> = FOLDING.with(|f| f.borrow_mut().drain(..).collect());
    if !items.is_empty() {
        tabripple_core::trace::log(format!("agent-ui: removed {} folded panel(s)", items.len()));
    }
    for (win, parent) in items {
        unsafe {
            let _: () = msg_send![&*parent, removeChildWindow: &*win];
            let _: () = msg_send![&*win, orderOut: std::ptr::null::<AnyObject>()];
        }
    }
}

// ---- 덮는 화면 ----

/// 덮는 화면 안의 자리(덮은 창 좌표, 왼쪽 아래 원점): 실시간 화면을 놓을 칸과 그 밑의 보기 전용 안내. 조종권 막대는 안내 밑 가운데에 따로 뜬다(`bar_origin`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct OverlayLayout {
    stage_area: NSRect,
    caption: NSRect,
}

/// 덮는 화면의 여백: 둘레(가장자리 빛이 보이는 자리), 위(오른쪽 위 닫기 단추가 화면 칸을 가리지 않는 띠), 막대 밑, 막대 높이, 안내 글 높이.
const OV_SIDE: f64 = 20.0;
const OV_TOP: f64 = crate::overlay_fx::CLOSE_INSET + crate::overlay_fx::CLOSE_D + 8.0;
const BAR_BOTTOM: f64 = 14.0;
const BAR_H: f64 = 44.0;
/// AI가 남긴 요청 글이 있어 세 줄이 되는 막대의 높이.
const BAR_H_TALL: f64 = 60.0;
const CAPTION_H: f64 = 18.0;

/// 폭 `w`, 높이 `h`인 덮는 화면의 자리. 막대(보통 높이) 위에 안내 글, 그 위에 화면 칸을 둔다. 창이 아주 작아도 크기가 음수가 되지 않는다.
fn overlay_layout(w: f64, h: f64) -> OverlayLayout {
    let inner_w = (w - 2.0 * OV_SIDE).max(0.0);
    let caption_y = (BAR_BOTTOM + BAR_H + 8.0).min((h - CAPTION_H).max(0.0));
    let caption = rect(OV_SIDE, caption_y, inner_w, CAPTION_H.min(h));
    let bottom = caption.origin.y + caption.size.height + 8.0;
    let top = (h - OV_TOP).max(0.0);
    OverlayLayout { stage_area: rect(OV_SIDE, bottom.min(top), inner_w, (top - bottom).max(0.0)), caption }
}

/// 덮는 화면의 모양(`Preset`)을 작업공간 상태에서 정한다.
fn preset_of(w: &WorkspaceSummary) -> Preset {
    match &w.control {
        Control::Agent if w.running > 0 => Preset::Working,
        Control::Agent => Preset::Idle,
        Control::User { .. } => Preset::User,
        Control::Stopped => Preset::Stopped,
    }
}

/// 모양에 맞는 효과(`overlay_fx::values`가 값을 정한다: 옅게 어둡게, 가장자리에 흐르는 빛, 사용자일 때의 옅은 테두리).
/// 진짜 작업공간 창을 띄워 직접 조작하는 동안(`taken`)은 그 창 위에 가장자리 빛을 그대로 두고 어둡게만 뺀다(`Look::Held`).
fn fx_look(p: Preset, taken: bool) -> crate::overlay_fx::Look {
    use crate::overlay_fx::Look;
    if taken {
        return Look::Held;
    }
    match p {
        Preset::Working => Look::Working,
        Preset::Idle => Look::Idle,
        Preset::User => Look::User,
        Preset::Stopped => Look::Off,
    }
}

/// 효과를 그리는 곳(`fx_place`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FxPlace {
    /// 덮는 화면의 판(보기 전용 화면).
    Overlay,
    /// 직접 조작 창 안의 가장자리 빛 판.
    TakeOverGlow,
    /// 그릴 곳이 없다: 직접 조작 중인데 빛 판이 없다(창 틀 뷰가 없거나 Metal을 쓸 수 없다). 투명하게 비켜 둔 덮는 화면에는 그리지 않는다.
    Nowhere,
}

/// 직접 조작 중인가(`taken`), 그 창에 빛 판이 있는가(`has_glow`)로 효과를 그릴 곳을 정한다.
fn fx_place(taken: bool, has_glow: bool) -> FxPlace {
    match (taken, has_glow) {
        (false, _) => FxPlace::Overlay,
        (true, true) => FxPlace::TakeOverGlow,
        (true, false) => FxPlace::Nowhere,
    }
}

/// 직접 조작 창 안의 빛 판에 효과를 놓을 자리: 창 전체(폭 `w`, 높이 `h`, pt). 진짜 페이지가 창을 다 채우므로 화면 칸도 창 전체로 둔다:
/// 점과 빛의 색이 마지막으로 잰 페이지 밝기를 따른다. 어둡게는 `Look::Held`가 하지 않는다.
fn held_geometry(w: f64, h: f64, window_radius: f64, scale: f64) -> crate::overlay_fx::Geometry {
    let (w, h) = (w.max(0.0), h.max(0.0));
    crate::overlay_fx::Geometry { width: w, height: h, stage: (0.0, 0.0, w, h), stage_radius: window_radius, window_radius, scale: scale.max(1.0) }
}

/// 막대 아이콘 둘레의 실행 표시.
fn spin_of(w: &WorkspaceSummary) -> Spin {
    match &w.control {
        Control::Agent if w.running > 0 => Spin::Running,
        Control::Agent => Spin::Waiting,
        _ => Spin::Hidden,
    }
}

/// 조종권이 사용자에게 있으면 덮는 화면 대신 진짜 작업공간 창을 그 자리에 띄운다.
fn wants_take_over(c: &Control) -> bool {
    c.user_held()
}

/// 덮는 화면을 어떻게 할지(`overlay_fate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// 작업공간이 상태 목록에 있다: 보인다.
    Show,
    /// 목록에서 잠깐 빠졌다(대상 교체, 미리 그리기 활성화, 버려진 탭의 새 id): 닫지 않고 불러오는 중을 보인다.
    Wait,
    /// 작업공간이 정말 끝났다(`UiSnapshot::ended`): 닫는다.
    Close,
}

/// 작업공간 `ws_id`를 보이는 덮는 화면을 새 상태 `snap`에서 어떻게 할지. 끝난 목록에 있을 때만 닫는다: 목록에서 빠졌다는 것만으로는 닫지 않는다.
fn overlay_fate(ws_id: &str, snap: &UiSnapshot) -> Fate {
    if snap.workspaces.iter().any(|w| w.id == ws_id) {
        Fate::Show
    } else if snap.ended.iter().any(|id| id == ws_id) {
        Fate::Close
    } else {
        Fate::Wait
    }
}

/// 조종권 막대에 보일 것: 첫 줄(작업공간 이름), 상태 줄, AI가 남긴 요청 글(있으면 셋째 줄), 상태 단추, '중지' 단추를 보이는가, 아이콘(SF Symbols 이름).
#[derive(Clone, Debug, PartialEq)]
struct BarText {
    title: String,
    status: &'static str,
    message: Option<String>,
    button: Option<BarAction>,
    stop: bool,
    symbol: &'static str,
}

/// 작업공간 상태에서 조종권 막대의 글과 단추를 정한다. AI가 조종하는데 실행 중인 명령이 없으면 기다린다고 쓴다(조작하고 있지 않으므로).
fn bar_text(w: &WorkspaceSummary) -> BarText {
    let title = w.name.clone();
    match &w.control {
        Control::Agent => BarText {
            title,
            status: if w.running > 0 { t::BAR_AGENT } else { t::OVERLAY_IDLE },
            message: None,
            button: Some(BarAction::TakeOver),
            stop: true,
            symbol: "cursorarrow.rays",
        },
        Control::User { reason: HandoffReason::UserTookOver, .. } => {
            BarText { title, status: t::BAR_USER, message: None, button: Some(BarAction::Return), stop: true, symbol: "hand.point.up.left" }
        }
        Control::User { reason: HandoffReason::AgentAsked, message } => BarText {
            title,
            status: t::BAR_AGENT_ASKED,
            message: message.as_ref().map(|m| m.trim().to_string()).filter(|m| !m.is_empty()),
            button: Some(BarAction::Return),
            stop: true,
            symbol: "hand.raised",
        },
        Control::User { reason: HandoffReason::Permission(_), .. } => {
            BarText { title, status: t::BAR_PERMISSION, message: None, button: Some(BarAction::Return), stop: true, symbol: "hand.raised" }
        }
        Control::Stopped => BarText { title, status: t::BAR_STOPPED, message: None, button: None, stop: false, symbol: "stop.circle" },
    }
}

/// 조종권 막대의 안쪽 여백과 칸 사이(pt).
const BAR_PAD_L: f64 = 10.0;
const BAR_HANDLE_W: f64 = 8.0;
/// 아이콘(15pt 그림)과 그 둘레 실행 표시가 차지하는 칸.
const BAR_ICON: f64 = 24.0;
const BAR_CHIP_H: f64 = 28.0;
const BAR_CLOSE_W: f64 = 28.0;
const BAR_PAD_R: f64 = 8.0;
const BAR_TEXT_MAX: f64 = 360.0;
/// 막대 글 칸의 글꼴(크기, 굵기): 첫 줄(작업공간 이름), 상태 줄(오류도 여기에), AI가 남긴 요청 글. 글 칸을 만들 때와 폭을 잴 때 같은 값을 쓴다.
const BAR_TITLE_FONT: (f64, f64) = (13.0, 0.3);
const BAR_STATUS_FONT: (f64, f64) = (11.0, 0.23);
const BAR_MESSAGE_FONT: (f64, f64) = (12.0, 0.0);
/// NSTextField 글 칸이 글 양옆에 두는 여백(줄 조각 여백 2pt씩). 글 칸 폭을 잰 글 폭과 똑같이 주면 끝 두 글자가 말줄임표로 잘린다
/// ("AI가 조작하고 있어요"는 글 폭 94pt인데 98pt가 되어야 다 보인다).
const LABEL_INSET: f64 = 4.0;

/// 막대 글 칸의 폭: 줄마다 잰 글 폭(`text_width`) 중 가장 긴 것에 글 칸 여백을 더하고 80pt~`BAR_TEXT_MAX`로 가둔다.
/// 막대 폭(`bar_width`)과 세 글 칸의 자리가 모두 이 값을 쓴다. 이보다 긴 글만 말줄임표로 잘린다.
fn bar_text_slot(line_widths: &[f64]) -> f64 {
    let widest = line_widths.iter().copied().fold(0.0f64, f64::max);
    (widest + LABEL_INSET).clamp(80.0, BAR_TEXT_MAX)
}

/// 막대의 폭: 손잡이·아이콘·글(가장 긴 줄, 최대 `BAR_TEXT_MAX`)·상태 단추·'중지'·닫기. 단추 폭이 없으면 그 칸과 그 앞 간격을 뺀다.
/// 닫기(`close`)는 직접 조작 중에만 막대에 있다: 보기 전용 화면에서는 덮는 화면 오른쪽 위의 닫기 단추가 그 일을 한다.
fn bar_width(text_w: f64, button_w: Option<f64>, stop_w: Option<f64>, close: bool) -> f64 {
    let mut w = BAR_PAD_L + BAR_HANDLE_W + 8.0 + BAR_ICON + 10.0 + text_w.clamp(80.0, BAR_TEXT_MAX) + 14.0;
    if let Some(b) = button_w {
        w += b + 6.0;
    }
    if let Some(s) = stop_w {
        w += s + 6.0;
    }
    if close {
        w += BAR_CLOSE_W;
    } else {
        // 마지막 단추 뒤의 간격은 오른쪽 여백이 맡는다
        w -= 6.0;
    }
    (w + BAR_PAD_R).ceil()
}

/// 막대의 자리(화면 좌표): 덮은 창(`host`) 아래 가운데에서 사용자가 옮긴 거리(`offset`)만큼. 창 밖으로 나가지 않게 가두고,
/// 위쪽 띠(`OV_TOP`, 오른쪽 위 닫기 단추와 창의 탭 줄 자리)에는 올라가지 않는다.
fn bar_origin(host: NSRect, size: (f64, f64), offset: (f64, f64)) -> NSPoint {
    let x = host.origin.x + (host.size.width - size.0) / 2.0 + offset.0;
    let y = host.origin.y + BAR_BOTTOM + offset.1;
    let max_x = (host.origin.x + host.size.width - size.0 - 8.0).max(host.origin.x + 8.0);
    let max_y = (host.origin.y + host.size.height - size.1 - OV_TOP).max(host.origin.y + 8.0);
    NSPoint { x: x.clamp(host.origin.x + 8.0, max_x).round(), y: y.clamp(host.origin.y + 8.0, max_y).round() }
}

/// 사용자가 막대를 `frame`(화면 좌표)에 끌어 놓았다: 적어 둘 거리(기본 자리에서)와 막대가 머물 자리. 창 밖이나 위쪽 띠(오른쪽 위 닫기 단추 자리)에
/// 놓았으면 `bar_origin`이 가두는 가장 가까운 자리로 돌아간다: 보기 전용 화면에서는 막대에 닫기가 없어 오른쪽 위 단추가 유일한 닫기다.
fn bar_settle(host: NSRect, frame: NSRect) -> ((f64, f64), NSPoint) {
    let base = (host.origin.x + (host.size.width - frame.size.width) / 2.0, host.origin.y + BAR_BOTTOM);
    let at = bar_origin(host, (frame.size.width, frame.size.height), (frame.origin.x - base.0, frame.origin.y - base.1));
    ((at.x - base.0, at.y - base.1), at)
}

/// AI 동작의 자리(탭의 레이아웃 뷰포트 CSS px)를 화면 칸 `stage`(덮는 화면 좌표, 왼쪽 아래 원점) 위의 점으로 옮긴다.
/// 화면 받기 한 장은 장치 폭·높이(`css_w`·`css_h`, DIP)를 덮고, 확대(`page_scale`)된 페이지는 그만큼 크게 그려진다. 화면 밖의 자리면 None.
fn activity_point(point: (f64, f64), meta: &FrameMeta, stage: NSRect) -> Option<NSPoint> {
    if meta.css_w <= 0.0 || meta.css_h <= 0.0 || stage.size.width <= 0.0 || stage.size.height <= 0.0 || !point.0.is_finite() || !point.1.is_finite() {
        return None;
    }
    let scale = if meta.page_scale > 0.0 { meta.page_scale } else { 1.0 };
    let top = meta.offset_top.max(0.0);
    let fx = point.0 * scale / meta.css_w;
    let fy = (point.1 * scale + top) / (meta.css_h + top);
    if !(0.0..=1.0).contains(&fx) || !(0.0..=1.0).contains(&fy) {
        return None;
    }
    Some(NSPoint { x: stage.origin.x + fx * stage.size.width, y: stage.origin.y + stage.size.height - fy * stage.size.height })
}

/// AI 커서를 보이는가: 실행 중인 명령이 있거나, 마지막 동작을 본 지 `CURSOR_STALE`초가 지나지 않았다(이 덮는 화면을 연 뒤에 본 동작만 센다).
fn cursor_visible(since_last: Option<Duration>, running: bool) -> bool {
    running || since_last.is_some_and(|d| d.as_secs_f64() < CURSOR_STALE)
}

/// `content` 비율 그대로 `area` 안에 가장 크게 들어가는, 가운데에 놓인 사각형(픽셀 경계에 맞춘다). 비율을 모르면 `area` 그대로.
fn aspect_fit(content: Option<(f64, f64)>, area: NSRect) -> NSRect {
    let Some((cw, ch)) = content.filter(|(w, h)| *w > 0.0 && *h > 0.0) else { return area };
    if area.size.width <= 0.0 || area.size.height <= 0.0 {
        return area;
    }
    let s = (area.size.width / cw).min(area.size.height / ch);
    let (w, h) = ((cw * s).round(), (ch * s).round());
    rect((area.origin.x + (area.size.width - w) / 2.0).round(), (area.origin.y + (area.size.height - h) / 2.0).round(), w, h)
}

/// 덮는 화면이 받을 화면의 최대 크기(픽셀): 화면 칸 크기 × 배율. 너무 작거나 크지 않게 자른다.
fn overlay_stream_size(area: NSRect, scale: f64) -> (u32, u32) {
    let px = |v: f64, max: u32| ((v * scale.max(1.0)).round() as u32).clamp(320, max);
    (px(area.size.width, OVERLAY_STREAM_MAX.0), px(area.size.height, OVERLAY_STREAM_MAX.1))
}

/// 누름을 받지 않고 층을 직접 얹는 뷰(layer-hosting)와 그 층.
fn layer_host(frame: NSRect) -> (Retained<AnyObject>, Retained<AnyObject>) {
    let v = PassView::new(frame);
    // SAFETY: 표준 CALayer 생성과 NSView 설정. setLayer: 다음 setWantsLayer:면 그 층을 직접 쓰는 뷰가 된다.
    unsafe {
        let l: Retained<AnyObject> = msg_send![class!(CALayer), layer];
        let _: () = msg_send![&*v, setLayer: &*l];
        let _: () = msg_send![&*v, setWantsLayer: true];
        (v, l)
    }
}

fn plain_layer() -> Retained<AnyObject> {
    // SAFETY: 표준 CALayer 생성.
    unsafe { msg_send![class!(CALayer), layer] }
}

fn system_font(size: f64, weight: f64) -> Retained<AnyObject> {
    // SAFETY: 표준 NSFont 생성.
    unsafe { msg_send![class!(NSFont), systemFontOfSize: size, weight: weight] }
}

/// 글꼴·색을 입힌 글.
fn attributed(text: &str, font: &AnyObject, color: &AnyObject) -> Retained<AnyObject> {
    // SAFETY: 표준 NSDictionary·NSAttributedString 생성. 속성 이름은 NSFontAttributeName("NSFont"), NSForegroundColorAttributeName("NSColor").
    unsafe {
        let d: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), dictionary];
        let _: () = msg_send![&*d, setObject: font, forKey: &*ns("NSFont")];
        let _: () = msg_send![&*d, setObject: color, forKey: &*ns("NSColor")];
        let a: Allocated<AnyObject> = msg_send![class!(NSAttributedString), alloc];
        msg_send![a, initWithString: &*ns(text), attributes: &*d]
    }
}

/// 글이 그 글꼴로 차지하는 폭(pt).
fn text_width(text: &str, font: &AnyObject) -> f64 {
    let clear = rgba(0.0, 0.0, 0.0, 1.0);
    let s = attributed(text, font, &clear);
    // SAFETY: 표준 NSAttributedString 크기 조회.
    let size: NSSize = unsafe { msg_send![&*s, size] };
    size.width.ceil()
}

/// SF Symbols 그림(없으면 None).
fn symbol_image(name: &str, size: f64) -> Option<Retained<AnyObject>> {
    // SAFETY: 표준 NSImage·NSImageSymbolConfiguration 생성.
    unsafe {
        let img: Option<Retained<AnyObject>> = msg_send![class!(NSImage), imageWithSystemSymbolName: &*ns(name), accessibilityDescription: std::ptr::null::<NSString>()];
        let img = img?;
        let cfg: Option<Retained<AnyObject>> = msg_send![class!(NSImageSymbolConfiguration), configurationWithPointSize: size, weight: 0.23f64];
        match cfg {
            Some(c) => {
                let sized: Option<Retained<AnyObject>> = msg_send![&*img, imageWithSymbolConfiguration: &*c];
                Some(sized.unwrap_or(img))
            }
            None => Some(img),
        }
    }
}

fn plain_view(frame: NSRect) -> Retained<AnyObject> {
    // SAFETY: 표준 NSView 생성.
    unsafe {
        let a: Allocated<AnyObject> = msg_send![class!(NSView), alloc];
        msg_send![a, initWithFrame: frame]
    }
}

/// 작업공간 `name`의 화면으로 사용자 창 `parent`를 덮는다. 이미 그 창에서 그 작업공간을 보고 있으면 그대로 둔다. 다른 것을 보고 있었으면 바꾼다.
fn open_overlay(name: &str, parent: *mut AnyObject) {
    let id = with_ui(|u| u.snap.workspaces.iter().find(|w| w.name == name).map(|w| w.id.clone()));
    let parent = if parent.is_null() || hidden_ws::is_hidden(parent) { first_user_window() } else { parent };
    let (Some(id), false) = (id, parent.is_null()) else {
        show_error(t::SHOW_FAILED);
        return;
    };
    if with_ui(|u| u.overlay.as_ref().is_some_and(|o| o.ws_id == id && Retained::as_ptr(&o.parent) as *mut AnyObject == parent)) {
        return;
    }
    // 같은 작업공간을 이미 받고 있는 화면 받기(다른 창의 덮는 화면, 이 창의 미리보기)는 멈추지 않고 넘겨받는다: 마지막 화면을 바로 그리고, 탭의 화면 받기를 다시 켜지 않는다
    let reuse: Option<Stream> = with_ui(|u| {
        if u.overlay_stream.as_ref().is_some_and(|s| s.ws == name) {
            u.overlay_stream.take()
        } else if u.stream.as_ref().is_some_and(|s| s.ws == name) {
            u.stream.take()
        } else {
            None
        }
    });
    let carry = reuse.as_ref().and_then(|s| s.last.clone());
    // 덮는 화면은 앱에 하나다: 다른 창(또는 다른 작업공간)의 덮는 화면은 닫고 이 창으로 옮긴다. 키 입력은 새 덮는 화면이 받는다
    close_overlay(false, if with_ui(|u| u.overlay.is_some()) { "moved to another window or workspace" } else { "replaced" });
    // 미리보기·목록은 접는다
    close_ui(false);
    with_ui(|u| u.overlay_stream = reuse);
    // SAFETY: 표시기가 붙은 사용자 창(살아 있다)을 붙든다.
    let Some(parent) = (unsafe { Retained::retain(parent) }) else { return };
    let mtm = mtm();
    let frame: NSRect = unsafe { msg_send![&*parent, frame] };
    let scale: f64 = unsafe { msg_send![&*parent, backingScaleFactor] };
    let bounds = rect(0.0, 0.0, frame.size.width, frame.size.height);
    // SAFETY: 표준 AppKit 창·뷰·층 생성과 설정. 모두 메인 스레드.
    let overlay = unsafe {
        let this = OverlayWindow::alloc(mtm).set_ivars(());
        let win: Retained<OverlayWindow> = msg_send![super(this), initWithContentRect: frame, styleMask: 0usize, backing: 2usize, defer: false];
        // 숨김 창 정책이 작업공간 창으로 보지 않게, 처음 보이기 전에 사용자 창으로 적는다
        hidden_ws::mark_user(Retained::as_ptr(&win) as *mut AnyObject);
        let clear: Retained<AnyObject> = msg_send![class!(NSColor), clearColor];
        let _: () = msg_send![&*win, setOpaque: false];
        let _: () = msg_send![&*win, setBackgroundColor: &*clear];
        let _: () = msg_send![&*win, setHasShadow: false];
        let _: () = msg_send![&*win, setReleasedWhenClosed: false];
        let _: () = msg_send![&*win, setExcludedFromWindowsMenu: true];
        // 창 순환·Exposé에서 따로 나오지 않고, 전체 화면 창 위에도 나올 수 있게
        let _: () = msg_send![&*win, setCollectionBehavior: (1usize << 3) | (1 << 6) | (1 << 8)];
        let lvl: isize = msg_send![&*parent, level];
        let _: () = msg_send![&*win, setLevel: lvl];
        let _: () = msg_send![&*win, setTitle: &*ns(name)];
        let _: () = msg_send![&*win, setAlphaValue: 0.0f64];

        // 바탕: 밑의 사용자 창을 흐리게 비추는 반투명 막(밝게·어둡게를 따른다). 창 모서리에 맞춰 둥글게 자른다
        let root = plain_view(bounds);
        let _: () = msg_send![&*root, setWantsLayer: true];
        let root_layer: *mut AnyObject = msg_send![&*root, layer];
        let radius = window_corner_radius(&parent);
        if !root_layer.is_null() {
            let _: () = msg_send![root_layer, setCornerRadius: radius];
            let _: () = msg_send![root_layer, setMasksToBounds: true];
        }
        let ea: Allocated<AnyObject> = msg_send![class!(NSVisualEffectView), alloc];
        let effect: Retained<AnyObject> = msg_send![ea, initWithFrame: bounds];
        // NSVisualEffectMaterialFullScreenUI, 창 뒤를 섞는다, 늘 활성
        let _: () = msg_send![&*effect, setMaterial: 15isize];
        let _: () = msg_send![&*effect, setBlendingMode: 0isize];
        let _: () = msg_send![&*effect, setState: 1isize];
        let _: () = msg_send![&*root, addSubview: &*effect];

        // 실시간 화면 칸: 어두운 바탕에 둥근 모서리. 받은 화면의 비율에 맞춰 크기가 정해진다. 누르면 보기 전용 안내를 깜빡인다
        let stage = HoverView::new(mtm, bounds, ROLE_STAGE, 0);
        let _: () = msg_send![&*stage, setWantsLayer: true];
        let stage_layer: *mut AnyObject = msg_send![&*stage, layer];
        if !stage_layer.is_null() {
            let _: () = msg_send![stage_layer, setCornerRadius: 12.0f64];
            let _: () = msg_send![stage_layer, setMasksToBounds: true];
            let bg = rgba(0.06, 0.07, 0.09, 1.0);
            let _: () = msg_send![stage_layer, setBackgroundColor: cg(&bg)];
        }
        let _: () = msg_send![&*stage, setToolTip: &*ns(t::OVERLAY_VIEW_ONLY)];
        let ia: Allocated<AnyObject> = msg_send![class!(NSImageView), alloc];
        let image: Retained<AnyObject> = msg_send![ia, initWithFrame: bounds];
        let _: () = msg_send![&*image, setImageScaling: 3isize];
        let _: () = msg_send![&*image, setAutoresizingMask: 18usize];
        let placeholder = label(t::PREVIEW_LOADING, 13.0, false, bounds, false);
        let _: () = msg_send![&*placeholder, setAlignment: 1isize];
        let soft = rgba(1.0, 1.0, 1.0, 0.75);
        let _: () = msg_send![&*placeholder, setTextColor: &*soft];
        let _: () = msg_send![&*stage, addSubview: &*image];
        let _: () = msg_send![&*stage, addSubview: &*placeholder];
        let _: () = msg_send![&*root, addSubview: &*stage];

        // 덮는 화면 전체 위의 판: 효과(페이지 어둡게, 가장자리 빛, 아래 띠, 점 격자, 사용자 테두리)를 Metal 셰이더로 그린다.
        // 셰이더는 표시기에 마우스를 올릴 때 뒤에서 미리 컴파일해 둔다(`Gpu::warm`). Metal을 쓸 수 없으면 효과 없이 연다
        let fx_view = PassView::new(bounds);
        let fx_layer = match crate::overlay_fx::Gpu::shared() {
            Ok(gpu) => {
                let l = gpu.make_layer();
                let _: () = msg_send![&*fx_view, setLayer: &*l];
                let _: () = msg_send![&*fx_view, setWantsLayer: true];
                Some(l)
            }
            Err(e) => {
                tabripple_core::trace::log(format!("agent-ui: the overlay effect is off: {e}"));
                None
            }
        };
        let _: () = msg_send![&*root, addSubview: &*fx_view];

        // 그 위의 판: AI 커서와 누른 자리의 물결 고리(누름은 화면 칸으로 통과)
        let (cursor_view, cursor_layer) = layer_host(bounds);
        let cursor = make_cursor(scale);
        let _: () = msg_send![&*cursor_layer, addSublayer: &*cursor.group];
        let _: () = msg_send![&*root, addSubview: &*cursor_view];

        // 보기 전용 안내(막대 위 가운데)
        let caption = label(t::OVERLAY_VIEW_ONLY, 11.0, false, bounds, true);
        let _: () = msg_send![&*caption, setAlignment: 1isize];
        let _: () = msg_send![&*caption, setAlphaValue: 0.8f64];
        let _: () = msg_send![&*root, addSubview: &*caption];
        // 오른쪽 위 닫기 단추: 맨 위에 두어 화면 칸·효과·커서가 가리지 않는다(막대는 위쪽 띠로 올라가지 않는다, `bar_origin`)
        let close_box = make_close_button();
        let _: () = msg_send![&*root, addSubview: &*close_box];
        let _: () = msg_send![&*win, setContentView: &*root];
        Overlay {
            parent: parent.clone(),
            win,
            ws: name.to_string(),
            ws_id: id,
            root,
            effect,
            stage,
            image,
            placeholder,
            cursor_view,
            cursor,
            fx_view,
            fx_layer,
            fx: std::rc::Rc::new(RefCell::new(FxRun { state: crate::overlay_fx::FxState::new(Instant::now()), geo: None, held_geo: None, drawn_at: None, gate: Default::default(), blank_drawn: false, luma_at: None, luma_later: false })),
            close_box,
            caption,
            bar: make_bar(),
            image_size: None,
            frame_tab: None,
            meta: None,
            applied: None,
            waiting: false,
            seq_seen: None,
            seq_at: None,
            cursor_at: None,
            take: None,
            take_retry: None,
            // 덮는 화면을 연 것은 '직접 조작하기'가 아니다: 열 때 띄우는 창은 사용자가 덮는 화면·덮은 창을 보고 있을 때만 키 창이 된다(`take_over_makes_key`)
            user_asked: None,
            handing_back: None,
            woken: Vec::new(),
            bar_offset: (0.0, 0.0),
            pending: None,
            error: None,
        }
    };
    let win = overlay.win.clone();
    let (image, placeholder) = (overlay.image.clone(), overlay.placeholder.clone());
    with_ui(|u| u.overlay = Some(overlay));
    // 이미 받아 둔 화면이 있으면 바로 그린다(칸의 비율도 그 화면에 맞춘다). 없고 보이는 탭이 멈췄으면 그 탭의 저장된 화면을 그린다
    let drawn = match carry {
        Some(jpeg) => paint(&image, &placeholder, &jpeg),
        None => {
            let saved = saved_screen(name);
            show_choice(&image, &placeholder, saved_choice(false, &saved), saved.jpeg())
        }
    };
    if let Some(size) = drawn {
        with_ui(|u| {
            if let Some(o) = u.overlay.as_mut() {
                o.image_size = Some((size.width, size.height));
            }
        });
    }
    // 효과가 밝은 페이지와 어두운 페이지를 알아보게 처음 그린 화면의 밝기를 잰다
    overlay_sample_luma(true);
    // 사용자가 이 작업공간을 보려고 눌렀다: 보이는 탭이 멈췄으면 뒤에서 깨운다(깨어나면 진짜 화면으로 바뀐다)
    wake_visible_tab(name);
    // 자리를 맞추고 화면 받기를 이 화면의 크기로 시작한다
    overlay_relayout(true);
    if with_ui(|u| u.overlay_stream.as_ref().is_none_or(|s| s.ws != name)) {
        close_overlay(false, "no screen stream");
        show_error(t::SHOW_FAILED);
        return;
    }
    let bar = with_ui(|u| u.overlay.as_ref().map(|o| o.bar.win.clone()));
    // SAFETY: 표준 NSNotificationCenter·NSWindow 메시지.
    unsafe {
        let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
        let c = controller();
        for n in ["NSWindowDidResizeNotification", "NSWindowDidEndLiveResizeNotification", "NSWindowDidEnterFullScreenNotification", "NSWindowDidExitFullScreenNotification", "NSWindowDidChangeBackingPropertiesNotification"] {
            let _: () = msg_send![&*center, addObserver: &*c, selector: sel!(overlayParentChanged:), name: &*ns(n), object: &*parent];
        }
        let _: () = msg_send![&*center, addObserver: &*c, selector: sel!(overlayParentWillClose:), name: &*ns("NSWindowWillCloseNotification"), object: &*parent];
        // 덮은 창이 나중에 키 창이 되면(앱을 다시 앞으로 가져왔다) 키 입력을 덮는 화면으로 옮긴다
        let _: () = msg_send![&*center, addObserver: &*c, selector: sel!(overlayParentBecameKey:), name: &*ns("NSWindowDidBecomeKeyNotification"), object: &*parent];
        // 덮는 화면이 가려지거나(다른 앱 창, 다른 공간) 다시 보이면 효과를 멈추거나 다시 그린다
        let _: () = msg_send![&*center, addObserver: &*c, selector: sel!(overlayOcclusionChanged:), name: &*ns("NSWindowDidChangeOcclusionStateNotification"), object: &*win];
        // 사용자 창 바로 위에 붙인다: 창을 옮기면 함께 움직이고 다른 창을 올리지 않는다
        let _: () = msg_send![&*parent, addChildWindow: &*win, ordered: 1isize];
        let _: () = msg_send![&*win, orderFront: std::ptr::null::<AnyObject>()];
        // 조종권 막대는 덮는 화면 위의 자식 창이다(직접 조작 중에는 작업공간 창 위로 옮긴다)
        if let Some(bar) = &bar {
            let _: () = msg_send![&*win, addChildWindow: &**bar, ordered: 1isize];
            let _: () = msg_send![&**bar, orderFront: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&*center, addObserver: &*c, selector: sel!(barMoved:), name: &*ns("NSWindowDidMoveNotification"), object: &**bar];
        }
    }
    // 상태에 맞춘다: 조종권이 이미 사용자에게 있으면 여기서 진짜 작업공간 창을 띄운다
    overlay_sync();
    // 다른 창에서 넘겨받은 화면 받기가 그 창에서 가려져 멈춰 있었을 수 있다: 다시 켠다(방금 띄운 창의 가려짐 상태는 늦게 정해진다.
    // 이 창이 가려져 있으면 가려짐 알림이 와서 멈춘다)
    with_ui(|u| {
        if let Some(s) = u.overlay_stream.as_mut() {
            s.set_paused(false);
        }
    });
    let taking = with_ui(|u| u.overlay.as_ref().is_some_and(|o| o.take.is_some()));
    // SAFETY: 표준 NSApplication·NSWindow·NSAnimationContext 메시지.
    unsafe {
        if !taking {
            // 사용자가 누른 창이 앞에 있는 앱일 때만 키 창으로 만든다(Esc를 받는다). 앱을 활성화하지는 않는다
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let active: Bool = msg_send![app, isActive];
            if active.as_bool() {
                let _: () = msg_send![&*win, makeKeyWindow];
            }
            let ctx = class!(NSAnimationContext);
            let _: () = msg_send![ctx, beginGrouping];
            let cur: Retained<AnyObject> = msg_send![ctx, currentContext];
            let _: () = msg_send![&*cur, setDuration: ANIM];
            let anim: Retained<AnyObject> = msg_send![&*win, animator];
            let _: () = msg_send![&*anim, setAlphaValue: 1.0f64];
            let _: () = msg_send![ctx, endGrouping];
        }
        let key: Bool = msg_send![&*win, isKeyWindow];
        tabripple_core::trace::log(format!("agent-ui: overlay key window {}", key.as_bool()));
    }
    schedule(sel!(overlayTick:), 0.5);
    log_rect("overlay", frame);
    crate::overlaylog::line(if taking { "opened (the user holds control: take-over view)" } else { "opened" });
    tabripple_core::trace::log(format!("agent-ui: overlay opened for workspace {name:?} over a user window"));
}

/// 사용자 창의 모서리 반지름(알 수 있으면). 덮는 화면의 모서리를 그 창에 맞춘다.
fn window_corner_radius(w: &AnyObject) -> f64 {
    // SAFETY: 응답하는지 확인한 뒤 부르는 읽기 전용 조회. 모르면 보통 창의 값.
    unsafe {
        let s = sel!(_cornerRadius);
        let ok: Bool = msg_send![w, respondsToSelector: s];
        if ok.as_bool() {
            let r: f64 = msg_send![w, _cornerRadius];
            if (4.0..=40.0).contains(&r) {
                return r;
            }
        }
    }
    12.0
}

/// 덮는 화면을 사용자 창의 지금 자리·크기에 맞추고 안의 것들을 다시 놓는다. `check_stream`이면 화면 칸 크기에 맞게 화면 받기 크기도 다시 본다.
fn overlay_relayout(check_stream: bool) {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    // SAFETY: 표준 AppKit 메시지, 메인 스레드.
    let (frame, scale): (NSRect, f64) = unsafe { (msg_send![&*o.parent, frame], msg_send![&*o.parent, backingScaleFactor]) };
    let (w, h) = (frame.size.width, frame.size.height);
    let bounds = rect(0.0, 0.0, w, h);
    let l = overlay_layout(w, h);
    let stage = aspect_fit(o.image_size, l.stage_area);
    let local = rect(0.0, 0.0, stage.size.width, stage.size.height);
    // SAFETY: 표준 AppKit 메시지, 메인 스레드.
    unsafe {
        // 덮는 화면을 옮기면 자식 창인 막대도 함께 옮겨진다: 그 이동은 사용자가 끈 것이 아니다(`bar_moved`)
        BAR_PLACING.with(|p| p.set(true));
        let _: () = msg_send![&*o.win, setFrame: frame, display: true];
        BAR_PLACING.with(|p| p.set(false));
        for v in [&o.root, &o.effect, &o.fx_view] {
            let _: () = msg_send![&**v, setFrame: bounds];
        }
        let _: () = msg_send![&*o.stage, setFrame: stage];
        let _: () = msg_send![&*o.cursor_view, setFrame: stage];
        let _: () = msg_send![&*o.image, setFrame: local];
        let _: () = msg_send![&*o.placeholder, setFrame: rect(0.0, (stage.size.height / 2.0 - 9.0).round(), stage.size.width, 18.0)];
        let _: () = msg_send![&*o.caption, setFrame: l.caption];
        let _: () = msg_send![&*o.close_box, setFrame: close_button_frame(w, h)];
    }
    without_actions(|| unsafe {
        let host: *mut AnyObject = msg_send![&*o.cursor_view, layer];
        if !host.is_null() {
            let _: () = msg_send![host, setFrame: local];
        }
        if let Some(fx) = &o.fx_layer {
            let _: () = msg_send![&**fx, setFrame: bounds];
            // 효과는 창의 기기 픽셀로 그린다(점 격자가 또렷하게, `Geometry::scale`)
            let _: () = msg_send![&**fx, setContentsScale: scale];
        }
    });
    // 효과를 새 자리·크기로 곧 다시 그린다(멈춰 있어도: 늘어난 옛 그림이 남지 않게). 여기서 바로 그리지 않는다:
    // 크기를 바꾸는 동안 이 함수는 잇달아 불리고, 직접 조작 중(덮는 화면이 투명하다)이나 효과가 없을 때는 그릴 일이 없다(`fx_redraw`)
    o.fx.borrow_mut().state.backdrop_light = appearance_light(&o.win);
    o.fx.borrow_mut().geo = Some(crate::overlay_fx::Geometry {
        width: w,
        height: h,
        stage: (stage.origin.x, stage.origin.y, stage.size.width, stage.size.height),
        stage_radius: 12.0,
        window_radius: window_corner_radius(&o.parent),
        scale,
    });
    fx_redraw_soon(0.0);
    if check_stream {
        let want = overlay_stream_size(l.stage_area, scale);
        ensure_overlay_stream(&o.ws, want);
    }
    // 직접 조작 중이면 진짜 작업공간 창을 덮은 창 자리에 맞춘다
    if let Some(take) = &o.take {
        // SAFETY: 표준 NSWindow 메시지.
        unsafe {
            let _: () = msg_send![&*take.window, setFrame: frame, display: true];
        }
    }
    place_bar();
    place_take_over_glow();
    sync_cursor_now();
}

fn with_overlay<R>(f: impl FnOnce(&mut Overlay) -> R) -> Option<R> {
    with_ui(|u| u.overlay.as_mut().map(f))
}

/// 덮는 화면이 보이는 작업공간의 지금 상태(상태 목록에 없으면 None).
fn overlay_ws() -> Option<WorkspaceSummary> {
    with_ui(|u| {
        let id = u.overlay.as_ref()?.ws_id.clone();
        u.snap.workspaces.iter().find(|w| w.id == id).cloned()
    })
}

/// 덮는 화면을 지금 상태에 맞춘다: 그 작업공간이 정말 끝났으면 닫고, 잠깐 빠졌으면 기다리고, 아니면 조종권에 맞춰 보기 전용 화면과 직접 조작을 오가며
/// 막대·모양·AI 커서를 고친다.
fn overlay_sync() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    let (fate, ws) = with_ui(|u| (overlay_fate(&o.ws_id, &u.snap), u.snap.workspaces.iter().find(|w| w.id == o.ws_id).cloned()));
    let ws = match (fate, ws) {
        (Fate::Close, _) => {
            close_overlay(true, "its workspace ended");
            return;
        }
        (Fate::Show, Some(ws)) => ws,
        _ => {
            if !o.waiting {
                with_overlay(|x| x.waiting = true);
                show_placeholder(&o.image, &o.placeholder, t::PREVIEW_LOADING);
                // 화면 칸이 어두운 빈 칸이 됐다: 효과도 어두운 곳의 모양(흰 점)으로
                overlay_sample_luma(true);
                fx_kick();
                tabripple_core::trace::log("agent-ui: the overlay's workspace is missing from the state for now; the overlay waits");
                crate::overlaylog::line("waiting: the workspace is missing from the state for now (not closed)");
            }
            return;
        }
    };
    if o.waiting {
        with_overlay(|x| x.waiting = false);
        tabripple_core::trace::log("agent-ui: the overlay's workspace is back in the state");
    }
    // 누른 단추가 이룬 상태가 왔으면 기다림을 끝낸다
    with_overlay(|x| {
        if let Some((a, _)) = x.pending {
            let done = match a {
                BarAction::TakeOver => wants_take_over(&ws.control),
                BarAction::Return => !wants_take_over(&ws.control),
            };
            if done {
                x.pending = None;
            }
        }
    });
    sync_take_over(&ws);
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    bar_apply(&o, &ws);
    place_bar();
    overlay_apply_look();
    let detail = ws_detail(&ws);
    // 보기 전용 안내는 AI가 조종하는 동안만(저장된 화면을 보이는 동안은 그 안내)
    apply_caption();
    // SAFETY: 표준 NSView 메시지.
    unsafe {
        let _: () = msg_send![&*o.root, setAccessibilityLabel: &*ns(&format!("{} · {} · {detail}", ws.name, bar_text(&ws).status))];
    }
    sync_cursor(&ws);
}

/// 효과 모양을 지금 작업공간 상태와 직접 조작 여부에 맞춘다(`fx_look`). 바뀌었으면 옮겨 간다(처음이면 효과 없는 데서 나타난다).
/// 작업공간이 상태 목록에서 잠깐 빠졌으면 그대로 둔다(돌아오면 `overlay_sync`가 맞춘다).
fn overlay_apply_look() {
    let (Some(o), Some(ws)) = (with_ui(|u| u.overlay.clone()), overlay_ws()) else { return };
    let look = fx_look(preset_of(&ws), o.take.is_some());
    let reduce = reduce_motion();
    if o.applied != Some((look, reduce)) {
        apply_look(&o, look, reduce, o.applied.is_some());
        with_overlay(|x| x.applied = Some((look, reduce)));
        tabripple_core::trace::log(format!("agent-ui: overlay shows workspace {:?} {look:?}", o.ws));
    }
}

/// 마지막으로 맞춘 모양(`applied`)의 동작 줄이기가 지금 설정(`reduce`)과 다른가: 다르면 효과와 막대 아이콘 둘레의 표시를 바로 다시 맞춘다.
fn motion_stale(applied: Option<(crate::overlay_fx::Look, bool)>, reduce: bool) -> bool {
    applied.is_some_and(|(_, r)| r != reduce)
}

/// '동작 줄이기'가 바뀌었을 수 있다(설정 알림, 주기 점검): 열린 덮는 화면의 효과(직접 조작 중이면 그 창 위의 빛)와 막대 아이콘 둘레의 표시를
/// 다음 상태를 기다리지 않고 지금 설정에 맞춘다.
fn overlay_apply_motion() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    let reduce = reduce_motion();
    // 막대의 표시는 (모양, 동작 줄이기)가 같으면 그대로 둔다(`apply_spinner`)
    if let Some(ws) = overlay_ws() {
        apply_spinner(&o.bar, spin_of(&ws), reduce);
    }
    if let (true, Some((look, _))) = (motion_stale(o.applied, reduce), o.applied) {
        apply_look(&o, look, reduce, true);
        with_overlay(|x| x.applied = Some((look, reduce)));
        tabripple_core::trace::log(format!("agent-ui: reduce motion is now {reduce}; the overlay effect follows"));
    }
}

/// 시스템의 손쉬운 사용 화면 설정(동작 줄이기 등)이 바뀌었다: 표시기의 고리와 열린 덮는 화면을 바로 맞춘다.
fn motion_setting_changed() {
    refresh();
    overlay_apply_motion();
}

/// 모양을 바꾼다(`animated`면 `overlay_fx::MORPH`초에 걸쳐 ease-in-out으로 옮겨 간다). 처음 열 때는 효과가 없는 데서 옮겨 가 부드럽게 나타난다.
/// 동작 줄이기면 시간을 멈춘 한 장을 그린다(색과 빛은 같고 움직이지 않는다).
fn apply_look(o: &Overlay, look: crate::overlay_fx::Look, reduce: bool, animated: bool) {
    // 처음 맞추는 모양도 옮겨 간다: 아무 효과 없는 상태(`FxState::new`)에서 덮는 화면이 나타나는 동안 효과가 함께 나타난다
    let first = o.fx.borrow().state.look.is_none();
    o.fx.borrow_mut().state.set_look(look, reduce, animated || first, Instant::now());
    fx_kick();
}

// ---- 덮는 화면의 효과: 그리기와 시계 ----

thread_local! {
    /// 효과를 다시 그리는 시계: 화면 새로 고침에 맞춘 `CADisplayLink`(macOS 14부터) 또는 60장/초 `NSTimer`. 그릴 일이 없으면 없다.
    static FX_CLOCK: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

/// 이번에 효과를 한 장 그릴 일이 있는가. 덮는 화면이 보여야 하고(`fx_visible`: 직접 조작 중에는 투명하다), 보이는 효과가 있거나
/// 마지막으로 그린 장이 빈 장이 아니어야 한다(효과가 다 사라진 뒤에는 빈 장 한 장으로 지우고 더 그리지 않는다).
fn fx_frame_due(shown: bool, effect_visible: bool, blank_drawn: bool) -> bool {
    shown && (effect_visible || !blank_drawn)
}

impl FxRun {
    /// GPU가 그리지 못한 장이 있었으면 마지막 장이 빈 장으로 그려졌다고 보지 않는다: 빈 장은 보낼 때 그려졌다고 적으므로,
    /// 그 장이 실패했으면 층에 효과가 남아 있다. 다음 그리기(`fx_draw`)가 다시 지운다.
    fn note_failed_frames(&mut self) {
        if self.gate.take_failed() {
            self.blank_drawn = false;
        }
    }
}

/// Metal의 스레드에서 부른다: 보낸 장을 GPU가 그리지 못했다(`overlay_fx::Gpu::draw`). UI(메인) 스레드로 넘겨 다시 그린다.
fn fx_frame_failed(gate: &crate::overlay_fx::FrameGate) {
    let mut task = FxFrameFailed::new(gate.clone());
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct FxFrameFailed {
        gate: crate::overlay_fx::FrameGate,
    }

    impl Task {
        fn execute(&self) {
            // 그사이 덮는 화면이 바뀌었으면 그 화면의 일이 아니다
            let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
            if !o.fx.borrow().gate.same(&self.gate) {
                return;
            }
            o.fx.borrow_mut().note_failed_frames();
            fx_redraw_soon(0.0);
        }
    }
}

/// 지금 효과를 그리는 곳(`fx_place`).
fn fx_place_of(o: &Overlay) -> FxPlace {
    fx_place(o.take.is_some(), o.take.as_ref().is_some_and(|t| t.glow.is_some() && t.glow_layer.is_some()))
}

/// 지금 효과를 그리는 층·뷰·창(그릴 곳이 없으면 None).
fn fx_target(o: &Overlay) -> Option<(Retained<AnyObject>, Retained<AnyObject>, Retained<AnyObject>)> {
    match (fx_place_of(o), &o.take) {
        (FxPlace::Overlay, _) => o.fx_layer.as_ref().map(|l| (l.clone(), o.fx_view.clone(), any(&o.win))),
        (FxPlace::TakeOverGlow, Some(t)) => match (&t.glow_layer, &t.glow) {
            (Some(l), Some(v)) => Some((l.clone(), v.clone(), t.window.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// 효과를 그릴 곳이 보이는가: 그 창(덮는 화면, 직접 조작 중이면 작업공간 창)이 보이고 가려지지 않았다. 직접 조작 창은 투명하게 숨겨졌어도(`hidden_ws::conceal`) 보이지 않는 것으로 친다.
/// 덮는 화면은 투명한 데서 나타나며 효과도 함께 나타나므로 투명도를 보지 않는다.
fn fx_visible(o: &Overlay) -> bool {
    let Some((_, _, win)) = fx_target(o) else { return false };
    // SAFETY: 표준 NSWindow 조회.
    unsafe {
        let visible: Bool = msg_send![&*win, isVisible];
        let occlusion: usize = msg_send![&*win, occlusionState];
        let alpha: f64 = msg_send![&*win, alphaValue];
        // NSWindowOcclusionStateVisible
        visible.as_bool() && occlusion & (1 << 1) != 0 && (o.take.is_none() || alpha > 0.0)
    }
}

/// 효과를 지금 상태로 한 장 그린다. `force`가 아니면 AI가 기다리는 동안(느리게 흐른다)과 직접 조작 중에는 30장/초로 건너뛴다.
/// 그릴 곳(`fx_target`: 덮는 화면, 직접 조작 중이면 그 창 위의 빛 판)이 보이지 않으면, 또 효과가 다 사라져 빈 장을 이미 그렸으면 그리지 않는다(`fx_frame_due`).
/// 메인 스레드는 그릴 판을 기다리지 않는다: 앞 장이 아직 화면에 보이지 않았거나 판이 없으면 이번 장을 건너뛰고 false다(곧 다시 그려야 한다).
fn fx_draw(o: &Overlay, force: bool) -> bool {
    let (Some((layer, _, _)), Some(gpu)) = (fx_target(o), crate::overlay_fx::Gpu::ready()) else { return true };
    let now = Instant::now();
    let shown = fx_visible(o);
    let mut run = o.fx.borrow_mut();
    let geo = if o.take.is_some() { run.held_geo } else { run.geo };
    let Some(geo) = geo else { return true };
    run.note_failed_frames();
    if !fx_frame_due(shown, run.state.current(now).visible(), run.blank_drawn) {
        return true;
    }
    let slow = matches!(run.state.look, Some(crate::overlay_fx::Look::Idle | crate::overlay_fx::Look::Held)) && !run.state.morphing(now);
    if !force && slow && run.drawn_at.is_some_and(|d| now.duration_since(d).as_secs_f64() < FX_IDLE_FRAME - 0.004) {
        return true;
    }
    run.state.advance(now);
    let u = run.state.uniforms(&geo, now);
    let blank = !run.state.current(now).visible();
    if gpu.draw(&layer, &run.gate, geo.pixels(), &u, fx_frame_failed) {
        run.drawn_at = Some(now);
        run.blank_drawn = blank;
        return true;
    }
    false
}

/// 건너뛴 장을 다시 그려 보기까지의 시간(초): 한 장의 GPU 일은 이보다 훨씬 짧다.
const FX_RETRY: f64 = 1.0 / 60.0;

/// 효과를 `after`초 뒤에 한 장 다시 그린다(`fx_redraw`). 그 전에 여러 번 불러도 한 번만 그린다: 창 크기를 바꾸는 동안 크기 알림이 잇달아 와도
/// 한 번 그린다. 크기를 바꾸는 동안(이벤트 추적 모드)에도 그리도록 공통 모드로 미룬다.
fn fx_redraw_soon(after: f64) {
    let c = controller();
    // SAFETY: 표준 NSObject 지연 호출과 NSArray 생성, 메인 스레드.
    unsafe {
        let _: () = msg_send![class!(NSObject), cancelPreviousPerformRequestsWithTarget: &*c, selector: sel!(fxRedraw:), object: std::ptr::null::<AnyObject>()];
        let modes: Retained<AnyObject> = msg_send![class!(NSArray), arrayWithObject: &*ns("kCFRunLoopCommonModes")];
        let _: () = msg_send![&*c, performSelector: sel!(fxRedraw:), withObject: std::ptr::null::<AnyObject>(), afterDelay: after, inModes: &*modes];
    }
}

/// 미뤄 둔 한 장을 그린다. 이번에도 건너뛰었으면(앞 장이 아직 화면에 보이지 않았다) 조금 뒤에 다시 해 본다. 그릴 일이 없으면(투명, 가려짐, 빈 장) 그만둔다:
/// 다시 보이게 되면 `fx_kick`이 그린다.
fn fx_redraw() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    if !fx_draw(&o, true) {
        fx_redraw_soon(FX_RETRY);
    }
}

/// 효과의 상태가 바뀌었다(모양, 보임): 한 장을 바로 그리고, 움직이는 효과면 시계를 켠다.
fn fx_kick() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    if !fx_visible(&o) {
        fx_clock_stop();
        return;
    }
    // 밝게·어둡게 모양이 바뀌었을 수 있다(흐린 바탕이 따라 바뀐다)
    if let Some((_, _, win)) = fx_target(&o) {
        o.fx.borrow_mut().state.backdrop_light = appearance_light(&win);
    }
    if !fx_draw(&o, true) {
        fx_redraw_soon(FX_RETRY);
    }
    if o.fx.borrow().state.animating(Instant::now()) {
        fx_clock_start(&o);
    }
}

/// 시계가 울렸다: 한 장을 그리고, 그릴 일이 끝났거나(동작 줄이기, 사용자 모양으로 다 옮겨 갔다) 보이지 않으면 시계를 끈다.
fn fx_tick() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else {
        fx_clock_stop();
        return;
    };
    if !fx_visible(&o) {
        fx_clock_stop();
        return;
    }
    // 건너뛴 장은 다음 울림에 그린다
    fx_draw(&o, false);
    if !o.fx.borrow().state.animating(Instant::now()) {
        // 마지막 값(옮겨 가기가 끝난 모양)으로 한 장 더 그리고 멈춘다. 그 장을 건너뛰었으면 곧 다시 그린다
        if !fx_draw(&o, true) {
            fx_redraw_soon(FX_RETRY);
        }
        fx_clock_stop();
    }
}

/// 효과의 시계를 켠다. 화면 새로 고침 시계는 지금 그리는 곳의 뷰(`fx_target`)에 맞춘다: 직접 조작 중에는 덮는 화면이 가려져 있으므로
/// 그 뷰의 시계는 멈출 수 있다. 그리는 곳이 바뀌면 시계를 끄고 다시 켠다(`fx_retarget`).
fn fx_clock_start(o: &Overlay) {
    if FX_CLOCK.with(|c| c.borrow().is_some()) {
        return;
    }
    let Some((_, view, _)) = fx_target(o) else { return };
    let c = controller();
    // SAFETY: 표준 NSView·CADisplayLink·NSTimer·NSRunLoop 메시지, 메인 스레드. 시계는 대상(controller)을 붙들고, 끌 때 invalidate로 놓는다.
    let clock: Option<Retained<AnyObject>> = unsafe {
        let can: Bool = msg_send![&*view, respondsToSelector: sel!(displayLinkWithTarget:selector:)];
        let mode = ns("kCFRunLoopCommonModes");
        let run_loop: Retained<AnyObject> = msg_send![class!(NSRunLoop), mainRunLoop];
        if can.as_bool() {
            // 그 화면의 새로 고침에 맞추되 120Hz 화면에서도 60장/초를 넘지 않는다
            let link: Option<Retained<AnyObject>> = msg_send![&*view, displayLinkWithTarget: &*c, selector: sel!(fxTick:)];
            link.inspect(|l| {
                let _: () = msg_send![&**l, setPreferredFrameRateRange: crate::overlay_fx::CAFrameRateRange { minimum: 30.0, maximum: 60.0, preferred: 60.0 }];
                let _: () = msg_send![&**l, addToRunLoop: &*run_loop, forMode: &*mode];
            })
        } else {
            let timer: Option<Retained<AnyObject>> = msg_send![class!(NSTimer), timerWithTimeInterval: 1.0f64 / 60.0, target: &*c, selector: sel!(fxTick:), userInfo: std::ptr::null::<AnyObject>(), repeats: true];
            timer.inspect(|t| {
                let _: () = msg_send![&**t, setTolerance: 0.004f64];
                let _: () = msg_send![&*run_loop, addTimer: &**t, forMode: &*mode];
            })
        }
    };
    FX_CLOCK.with(|c| *c.borrow_mut() = clock);
}

fn fx_clock_stop() {
    if let Some(clock) = FX_CLOCK.with(|c| c.borrow_mut().take()) {
        // SAFETY: CADisplayLink·NSTimer 모두 invalidate에 답한다.
        unsafe {
            let _: () = msg_send![&*clock, invalidate];
        }
    }
}

/// 효과를 그리는 곳이 바뀌었다(직접 조작을 시작했다, 끝냈다): 옛 곳의 시계를 끄고, 모양을 지금 상태에 맞춰(`Look::Held`로, 또는 그 반대로 옮겨 간다)
/// 새 곳에 바로 한 장 그린 뒤 그 곳의 시계를 켠다. 새 곳의 층에는 아직 아무것도 없으므로 옛 곳에서 빈 장을 그렸어도 한 장은 그린다.
fn fx_retarget() {
    fx_clock_stop();
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    o.fx.borrow_mut().blank_drawn = false;
    overlay_apply_look();
    fx_kick();
}

/// AI 커서 층들: 끝이 원점인 흰 화살표(짙은 테두리), 그 오른쪽 아래의 흰 말풍선. 처음에는 투명하다.
fn make_cursor(scale: f64) -> Cursor {
    // SAFETY: 표준 CALayer·CAShapeLayer·CATextLayer 생성과 설정. CGPath는 층에 주고 우리 몫은 놓는다.
    unsafe {
        let group = plain_layer();
        let _: () = msg_send![&*group, setAnchorPoint: NSPoint { x: 0.0, y: 0.0 }];
        let _: () = msg_send![&*group, setBounds: rect(0.0, 0.0, 0.0, 0.0)];
        let _: () = msg_send![&*group, setOpacity: 0.0f32];
        let black = rgba(0.0, 0.0, 0.0, 1.0);
        // 화살표: 층 안에서 끝이 (1, 21)이다. 층을 (-1, -21)에 두면 끝이 묶음의 원점에 온다
        let arrow = shape_layer();
        let _: () = msg_send![&*arrow, setFrame: rect(-1.0, -21.0, 16.0, 22.0)];
        let p = CGPathCreateMutable();
        if !p.is_null() {
            let pts = [(1.0, 21.0), (1.0, 4.0), (5.0, 8.0), (8.0, 1.5), (10.5, 2.5), (7.5, 9.0), (13.0, 9.0)];
            CGPathMoveToPoint(p, std::ptr::null(), pts[0].0, pts[0].1);
            for (x, y) in &pts[1..] {
                CGPathAddLineToPoint(p, std::ptr::null(), *x, *y);
            }
            CGPathCloseSubpath(p);
            let _: () = msg_send![&*arrow, setPath: p as *const CGPathOpaque];
            CGPathRelease(p);
        }
        let white = rgba(1.0, 1.0, 1.0, 1.0);
        let ink = rgba(0.12, 0.12, 0.14, 1.0);
        let _: () = msg_send![&*arrow, setFillColor: cg(&white)];
        let _: () = msg_send![&*arrow, setStrokeColor: cg(&ink)];
        let _: () = msg_send![&*arrow, setLineWidth: 1.2f64];
        let _: () = msg_send![&*arrow, setLineJoin: &*ns("round")];
        let _: () = msg_send![&*arrow, setShadowColor: cg(&black)];
        let _: () = msg_send![&*arrow, setShadowOpacity: 0.35f32];
        let _: () = msg_send![&*arrow, setShadowRadius: 2.0f64];
        let _: () = msg_send![&*arrow, setShadowOffset: NSSize { width: 0.0, height: -1.0 }];
        let _: () = msg_send![&*group, addSublayer: &*arrow];
        // 말풍선: 흰 알약에 회색 글(11pt)
        let pill = plain_layer();
        let _: () = msg_send![&*pill, setFrame: rect(14.0, -40.0, 80.0, 20.0)];
        let _: () = msg_send![&*pill, setBackgroundColor: cg(&white)];
        let _: () = msg_send![&*pill, setCornerRadius: 10.0f64];
        let edge = rgba(0.0, 0.0, 0.0, 0.08);
        let _: () = msg_send![&*pill, setBorderColor: cg(&edge)];
        let _: () = msg_send![&*pill, setBorderWidth: 0.5f64];
        let _: () = msg_send![&*pill, setShadowColor: cg(&black)];
        let _: () = msg_send![&*pill, setShadowOpacity: 0.22f32];
        let _: () = msg_send![&*pill, setShadowRadius: 3.0f64];
        let _: () = msg_send![&*pill, setShadowOffset: NSSize { width: 0.0, height: -1.0 }];
        let text: Retained<AnyObject> = msg_send![class!(CATextLayer), layer];
        let _: () = msg_send![&*text, setFrame: rect(9.0, 3.0, 62.0, 14.0)];
        let font = system_font(11.0, 0.23);
        let _: () = msg_send![&*text, setFont: Retained::as_ptr(&font) as *const std::ffi::c_void];
        let _: () = msg_send![&*text, setFontSize: 11.0f64];
        let grey = rgba(0.24, 0.24, 0.26, 1.0);
        let _: () = msg_send![&*text, setForegroundColor: cg(&grey)];
        let _: () = msg_send![&*text, setTruncationMode: &*ns("end")];
        let _: () = msg_send![&*text, setContentsScale: scale.max(1.0)];
        let _: () = msg_send![&*pill, addSublayer: &*text];
        let _: () = msg_send![&*group, addSublayer: &*pill];
        Cursor { group, arrow, pill, text }
    }
}

/// 누른 자리에 연보라 물결이 퍼졌다 사라진다(동작 줄이기면 퍼지지 않고 옅어지기만 한다). 다 끝나면 층을 뗀다.
fn ripple(host: &AnyObject, at: NSPoint, reduce: bool) {
    const R: f64 = 18.0;
    // SAFETY: 표준 CAShapeLayer·CATransaction 메시지. 끝난 뒤 층을 떼는 블록은 층을 붙든다.
    unsafe {
        let l = shape_layer();
        let _: () = msg_send![&*l, setFrame: rect(at.x - R, at.y - R, 2.0 * R, 2.0 * R)];
        let p = CGPathCreateWithEllipseInRect(rect(0.0, 0.0, 2.0 * R, 2.0 * R), std::ptr::null());
        if !p.is_null() {
            let _: () = msg_send![&*l, setPath: p];
            CGPathRelease(p);
        }
        let fill = rgba(PERIWINKLE.0, PERIWINKLE.1, PERIWINKLE.2, 0.28);
        let line = rgba(PERIWINKLE.0, PERIWINKLE.1, PERIWINKLE.2, 0.9);
        let _: () = msg_send![&*l, setFillColor: cg(&fill)];
        let _: () = msg_send![&*l, setStrokeColor: cg(&line)];
        let _: () = msg_send![&*l, setLineWidth: 2.0f64];
        let _: () = msg_send![host, addSublayer: &*l];
        let _: () = msg_send![class!(CATransaction), begin];
        let gone = l.clone();
        let done = block2::RcBlock::new(move || {
            let _: () = msg_send![&*gone, removeFromSuperlayer];
        });
        let _: () = msg_send![class!(CATransaction), setCompletionBlock: &*done];
        if !reduce {
            animate_once(&l, "transform.scale", &number(0.35), &number(1.5), 0.55, "easeOut");
        }
        animate_once(&l, "opacity", &number(0.9), &number(0.0), if reduce { 0.4 } else { 0.55 }, "easeOut");
        let _: () = msg_send![&*l, setOpacity: 0.0f32];
        let _: () = msg_send![class!(CATransaction), commit];
    }
}

/// 층의 투명도를 바꾼다(0.25초, 동작 줄이기면 0.15초).
fn fade(layer: &AnyObject, to: f32, reduce: bool) {
    // SAFETY: 표준 CATransaction·CALayer 메시지.
    unsafe {
        let cur: f32 = msg_send![layer, opacity];
        if (cur - to).abs() < 0.01 {
            return;
        }
        let _: () = msg_send![class!(CATransaction), begin];
        let _: () = msg_send![class!(CATransaction), setAnimationDuration: if reduce { 0.15 } else { 0.25 }];
        let _: () = msg_send![layer, setOpacity: to];
        let _: () = msg_send![class!(CATransaction), commit];
    }
}

/// 지금 상태로 AI 커서를 맞춘다(화면이 바뀌었을 때, 주기 점검).
fn sync_cursor_now() {
    if let Some(ws) = overlay_ws() {
        sync_cursor(&ws);
    }
}

/// AI 커서를 그 작업공간의 마지막 동작(`Activity`)에 맞춘다. 동작 번호가 바뀌면 새 자리로 부드럽게 옮기고(누르기는 물결), 말풍선에 하는 일을 쓴다.
/// 덮는 화면을 연 뒤 새 동작이 없고 실행 중도 아니면, 마지막 동작 뒤 `CURSOR_STALE`초가 지났으면, 다른 탭의 동작이면, AI가 조종하지 않으면 숨긴다.
/// 자리가 없는 동작(이동·읽기)은 화살표를 그대로 두거나(앞서 둔 자리가 있으면) 화면 칸 위 가운데에 말풍선만 보인다.
fn sync_cursor(ws: &WorkspaceSummary) {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    let reduce = reduce_motion();
    let act = ws.activity.clone();
    let seq = act.as_ref().map(|a| a.seq);
    let (changed, at) = with_overlay(|x| {
        // 처음 본 번호는 이 덮는 화면을 열기 전의 동작이다: 바뀐 것으로 치지 않는다
        let changed = matches!(x.seq_seen, Some(prev) if prev != seq && seq.is_some());
        x.seq_seen = Some(seq);
        if changed {
            x.seq_at = Some(Instant::now());
        }
        (changed, x.seq_at)
    })
    .unwrap_or((false, None));
    let running = ws.running > 0;
    let agent = ws.control == Control::Agent;
    let same_tab = act.as_ref().is_some_and(|a| o.frame_tab.as_deref().is_none_or(|t| t == a.tab));
    let Some(a) = act.filter(|_| o.take.is_none() && agent && same_tab && cursor_visible(at.map(|t| t.elapsed()), running)) else {
        fade(&o.cursor.group, 0.0, reduce);
        if o.take.is_some() || !agent {
            with_overlay(|x| x.cursor_at = None);
        }
        return;
    };
    // SAFETY: 표준 CALayer 메시지.
    let stage: NSRect = unsafe {
        let host: *mut AnyObject = msg_send![&*o.cursor_view, layer];
        if host.is_null() { rect(0.0, 0.0, 0.0, 0.0) } else { msg_send![host, bounds] }
    };
    let point = a.point.and_then(|p| o.meta.as_ref().and_then(|m| activity_point(p, m, stage)));
    let font = system_font(11.0, 0.23);
    let pw = (text_width(&a.label, &font) + 18.0).clamp(40.0, 320.0);
    let place = |pt: NSPoint| -> (f64, f64) {
        // 말풍선이 화면 칸 밖으로 나가면 화살표의 왼쪽·위로 옮긴다
        let x = if pt.x + 14.0 + pw > stage.size.width { -(pw + 6.0) } else { 14.0 };
        let y = if pt.y - 40.0 < 0.0 { 6.0 } else { -40.0 };
        (x, y)
    };
    let c = &o.cursor;
    // SAFETY: 표준 CALayer·CATextLayer·CATransaction 메시지.
    unsafe {
        let shown: f32 = msg_send![&*c.group, opacity];
        match point {
            Some(pt) => {
                let (px, py) = place(pt);
                without_actions(|| {
                    let _: () = msg_send![&*c.text, setString: &*ns(&a.label)];
                    let _: () = msg_send![&*c.pill, setFrame: rect(px, py, pw, 20.0)];
                    let _: () = msg_send![&*c.text, setFrame: rect(9.0, 3.0, pw - 18.0, 14.0)];
                    let _: () = msg_send![&*c.arrow, setHidden: false];
                });
                let glide = shown > 0.5 && o.cursor_at.is_some() && changed && !reduce;
                if glide {
                    let _: () = msg_send![class!(CATransaction), begin];
                    let _: () = msg_send![class!(CATransaction), setAnimationDuration: CURSOR_MOVE];
                    let f: Retained<AnyObject> = msg_send![class!(CAMediaTimingFunction), functionWithName: &*ns("easeInEaseOut")];
                    let _: () = msg_send![class!(CATransaction), setAnimationTimingFunction: &*f];
                    let _: () = msg_send![&*c.group, setPosition: pt];
                    let _: () = msg_send![class!(CATransaction), commit];
                } else {
                    without_actions(|| {
                        let _: () = msg_send![&*c.group, setPosition: pt];
                    });
                }
                with_overlay(|x| x.cursor_at = Some(pt));
                if changed && a.kind == tabripple_agent::ActivityKind::Press {
                    let host: *mut AnyObject = msg_send![&*o.cursor_view, layer];
                    if !host.is_null() {
                        ripple(&*host, pt, reduce);
                    }
                }
            }
            None => {
                let anchor = o.cursor_at.unwrap_or(NSPoint { x: (stage.size.width / 2.0 - 14.0 - pw / 2.0).max(0.0), y: stage.size.height - 12.0 + 20.0 });
                let (px, py) = if o.cursor_at.is_some() { place(anchor) } else { (14.0, -40.0) };
                without_actions(|| {
                    let _: () = msg_send![&*c.text, setString: &*ns(&a.label)];
                    let _: () = msg_send![&*c.pill, setFrame: rect(px, py, pw, 20.0)];
                    let _: () = msg_send![&*c.text, setFrame: rect(9.0, 3.0, pw - 18.0, 14.0)];
                    let _: () = msg_send![&*c.arrow, setHidden: o.cursor_at.is_none()];
                    let _: () = msg_send![&*c.group, setPosition: anchor];
                });
            }
        }
    }
    fade(&o.cursor.group, 1.0, reduce);
}

/// 층 속성 `key`를 `from`에서 `to`로 한 번 움직인다(끝나면 애니메이션은 떼고 모델 값이 남는다).
fn animate_once(layer: &AnyObject, key: &str, from: &AnyObject, to: &AnyObject, duration: f64, timing: &str) {
    // SAFETY: 표준 CABasicAnimation 생성과 층에 붙이기.
    unsafe {
        let a: Retained<AnyObject> = msg_send![class!(CABasicAnimation), animationWithKeyPath: &*ns(key)];
        let _: () = msg_send![&*a, setFromValue: from];
        let _: () = msg_send![&*a, setToValue: to];
        let _: () = msg_send![&*a, setDuration: duration];
        let f: Retained<AnyObject> = msg_send![class!(CAMediaTimingFunction), functionWithName: &*ns(timing)];
        let _: () = msg_send![&*a, setTimingFunction: &*f];
        let _: () = msg_send![layer, addAnimation: &*a, forKey: &*ns(key)];
    }
}

// ---- 조종권 막대 ----

thread_local! {
    /// 막대를 우리가 옮기는 중: 그 이동은 사용자가 끈 것으로 치지 않는다(`bar_moved`).
    static BAR_PLACING: Cell<bool> = const { Cell::new(false) };
}

/// 막대의 글 칸.
fn bar_label(size: f64, weight: f64, color: &AnyObject) -> Retained<AnyObject> {
    // SAFETY: 표준 NSTextField 생성과 설정.
    unsafe {
        let l: Retained<AnyObject> = msg_send![class!(NSTextField), labelWithString: &*ns("")];
        let _: () = msg_send![&*l, setFont: &*system_font(size, weight)];
        let _: () = msg_send![&*l, setTextColor: color];
        // NSLineBreakByTruncatingTail
        let _: () = msg_send![&*l, setLineBreakMode: 4usize];
        l
    }
}

/// 막대의 단추(이고처럼 막대보다 조금 어두운 칩, 마우스를 올리면 밝아진다): 글(색 `color`)과 툴팁, 누르면 `action`.
fn chip(title: &str, color: &AnyObject, help: &str, action: Sel) -> Retained<AnyObject> {
    let b = BarButton::new(rect(0.0, 0.0, 80.0, BAR_CHIP_H), [0.0, 0.0, 0.0, 0.2], [1.0, 1.0, 1.0, 0.1], [1.0, 1.0, 1.0, 0.17]);
    let b = any(&b);
    // SAFETY: BarButton(NSButton) 설정. 메인 스레드.
    unsafe {
        let _: () = msg_send![&*b, setBordered: false];
        let _: () = msg_send![&*b, setTitle: &*ns(title)];
        let _: () = msg_send![&*b, setAttributedTitle: &*attributed(title, &system_font(12.0, 0.23), color)];
        let l: *mut AnyObject = msg_send![&*b, layer];
        if !l.is_null() {
            let edge = rgba(1.0, 1.0, 1.0, 0.07);
            let _: () = msg_send![l, setCornerRadius: 8.0f64];
            let _: () = msg_send![l, setBorderColor: cg(&edge)];
            let _: () = msg_send![l, setBorderWidth: 0.5f64];
        }
        let c = controller();
        let _: () = msg_send![&*b, setTarget: &*c];
        let _: () = msg_send![&*b, setAction: action];
        let _: () = msg_send![&*b, setToolTip: &*ns(help)];
        b
    }
}

/// 조종권 막대: 어두운 반투명 판(둥근 사각형) 위에 손잡이·아이콘·두 줄 글·상태 단추·'중지'·닫기. 비활성 패널이라 눌러도 키 창을 빼앗지 않는다.
fn make_bar() -> Bar {
    // SAFETY: 표준 NSPanel·NSVisualEffectView·NSImageView 생성과 설정. 모두 메인 스레드.
    unsafe {
        let a: Allocated<AnyObject> = msg_send![class!(NSPanel), alloc];
        // 테두리 없음 + NSWindowStyleMaskNonactivatingPanel
        let win: Retained<AnyObject> = msg_send![a, initWithContentRect: rect(0.0, 0.0, 320.0, BAR_H), styleMask: (1usize << 7), backing: 2usize, defer: false];
        hidden_ws::mark_app_window(Retained::as_ptr(&win) as *mut AnyObject);
        let clear: Retained<AnyObject> = msg_send![class!(NSColor), clearColor];
        let _: () = msg_send![&*win, setOpaque: false];
        let _: () = msg_send![&*win, setBackgroundColor: &*clear];
        let _: () = msg_send![&*win, setHasShadow: true];
        let _: () = msg_send![&*win, setReleasedWhenClosed: false];
        let _: () = msg_send![&*win, setHidesOnDeactivate: false];
        let _: () = msg_send![&*win, setExcludedFromWindowsMenu: true];
        let _: () = msg_send![&*win, setBecomesKeyOnlyIfNeeded: true];
        // 판의 빈 곳(손잡이·글)을 끌면 막대가 옮겨진다
        let _: () = msg_send![&*win, setMovableByWindowBackground: true];
        let _: () = msg_send![&*win, setCollectionBehavior: (1usize << 3) | (1 << 6) | (1 << 8)];
        let dark: *mut AnyObject = msg_send![class!(NSAppearance), appearanceNamed: &*ns("NSAppearanceNameDarkAqua")];
        if !dark.is_null() {
            let _: () = msg_send![&*win, setAppearance: dark];
        }
        let bounds = rect(0.0, 0.0, 320.0, BAR_H);
        let ea: Allocated<AnyObject> = msg_send![class!(NSVisualEffectView), alloc];
        let glass: Retained<AnyObject> = msg_send![ea, initWithFrame: bounds];
        // NSVisualEffectMaterialHUDWindow, 창 뒤를 섞는다, 늘 활성
        let _: () = msg_send![&*glass, setMaterial: 13isize];
        let _: () = msg_send![&*glass, setBlendingMode: 0isize];
        let _: () = msg_send![&*glass, setState: 1isize];
        let _: () = msg_send![&*glass, setWantsLayer: true];
        let gl: *mut AnyObject = msg_send![&*glass, layer];
        if !gl.is_null() {
            let _: () = msg_send![gl, setCornerRadius: 13.0f64];
            let _: () = msg_send![gl, setMasksToBounds: true];
        }
        // 이고의 막대처럼 어둡게(rgba(28,30,38,0.78) 정도로 보이는 유리)와 가는 밝은 테두리: 밝은 페이지와 연보라 띠 위에서 판의 가장자리가 보이게
        let tint = plain_view(bounds);
        let _: () = msg_send![&*tint, setAutoresizingMask: 18usize];
        let _: () = msg_send![&*tint, setWantsLayer: true];
        let tl: *mut AnyObject = msg_send![&*tint, layer];
        if !tl.is_null() {
            let bg = rgba(0.11, 0.118, 0.149, 0.62);
            let edge = rgba(1.0, 1.0, 1.0, 0.1);
            let _: () = msg_send![tl, setBackgroundColor: cg(&bg)];
            let _: () = msg_send![tl, setCornerRadius: 13.0f64];
            let _: () = msg_send![tl, setBorderColor: cg(&edge)];
            let _: () = msg_send![tl, setBorderWidth: 0.5f64];
        }
        let _: () = msg_send![&*glass, addSubview: &*tint];
        // 실행 표시: 아이콘 둘레의 옅은 고리와, 그 위를 도는 꼬리 달린 호(원뿔 그라데이션을 고리 모양 마스크로 자른다)
        let (spinner, sl) = layer_host(rect(0.0, 0.0, BAR_ICON, BAR_ICON));
        let ring_box = rect(0.0, 0.0, BAR_ICON, BAR_ICON);
        let ring_path = rect(1.0, 1.0, BAR_ICON - 2.0, BAR_ICON - 2.0);
        let ring = |l: &AnyObject, color: &AnyObject| {
            let _: () = msg_send![l, setFrame: ring_box];
            let p = CGPathCreateWithEllipseInRect(ring_path, std::ptr::null());
            if !p.is_null() {
                let _: () = msg_send![l, setPath: p];
                CGPathRelease(p);
            }
            let _: () = msg_send![l, setFillColor: std::ptr::null::<CGColorOpaque>()];
            let _: () = msg_send![l, setStrokeColor: cg(color)];
            let _: () = msg_send![l, setLineWidth: 1.6f64];
        };
        let spin_track = shape_layer();
        ring(&spin_track, &rgba(1.0, 1.0, 1.0, 0.16));
        let spin_arc: Retained<AnyObject> = msg_send![class!(CAGradientLayer), layer];
        let _: () = msg_send![&*spin_arc, setFrame: ring_box];
        let _: () = msg_send![&*spin_arc, setType: &*ns("conic")];
        let _: () = msg_send![&*spin_arc, setStartPoint: NSPoint { x: 0.5, y: 0.5 }];
        let _: () = msg_send![&*spin_arc, setEndPoint: NSPoint { x: 0.5, y: 1.0 }];
        // 원뿔 그라데이션은 위에서 시작해 반시계 방향으로 칠해진다(화면 밖에서 그려 확인했다): 밝은 머리를 0에 두면 꼬리가 반시계 쪽으로 늘어져,
        // 시계 방향으로 돌릴 때 머리가 앞선다
        let tail = [rgba(1.0, 1.0, 1.0, 1.0), rgba(0.84, 0.88, 1.0, 0.0), rgba(0.84, 0.88, 1.0, 0.0)];
        let cgs: Vec<&AnyObject> = tail.iter().map(|c| &*(cg(c) as *const AnyObject)).collect();
        let _: () = msg_send![&*spin_arc, setColors: &*array(&cgs)];
        let stops = [number(0.0), number(0.45), number(1.0)];
        let _: () = msg_send![&*spin_arc, setLocations: &*array(&[&*stops[0], &*stops[1], &*stops[2]])];
        let arc_mask = shape_layer();
        ring(&arc_mask, &rgba(1.0, 1.0, 1.0, 1.0));
        let _: () = msg_send![&*spin_arc, setMask: &*arc_mask];
        let _: () = msg_send![&*sl, addSublayer: &*spin_track];
        let _: () = msg_send![&*sl, addSublayer: &*spin_arc];
        let _: () = msg_send![&*glass, addSubview: &*spinner];
        // 손잡이: 가는 회색 막대 둘(#757985)
        let (handle, hl) = layer_host(rect(0.0, 0.0, BAR_HANDLE_W, 18.0));
        let grip = rgba(0x75 as f64 / 255.0, 0x79 as f64 / 255.0, 0x85 as f64 / 255.0, 1.0);
        for x in [1.5, 5.0] {
            let g = plain_layer();
            let _: () = msg_send![&*g, setFrame: rect(x, 2.0, 1.5, 14.0)];
            let _: () = msg_send![&*g, setBackgroundColor: cg(&grip)];
            let _: () = msg_send![&*g, setCornerRadius: 0.75f64];
            let _: () = msg_send![&*hl, addSublayer: &*g];
        }
        let ia: Allocated<AnyObject> = msg_send![class!(NSImageView), alloc];
        let icon: Retained<AnyObject> = msg_send![ia, initWithFrame: rect(0.0, 0.0, BAR_ICON, BAR_ICON)];
        let white = rgba(1.0, 1.0, 1.0, 1.0);
        let _: () = msg_send![&*icon, setContentTintColor: &*white];
        let title = bar_label(BAR_TITLE_FONT.0, BAR_TITLE_FONT.1, &white);
        let status_color = rgba(BAR_STATUS.0, BAR_STATUS.1, BAR_STATUS.2, 1.0);
        let status = bar_label(BAR_STATUS_FONT.0, BAR_STATUS_FONT.1, &status_color);
        let soft = rgba(1.0, 1.0, 1.0, 0.92);
        let message = bar_label(BAR_MESSAGE_FONT.0, BAR_MESSAGE_FONT.1, &soft);
        let button = chip(t::BAR_TAKE_OVER, &white, t::BAR_TAKE_OVER_HELP, sel!(barButtonPressed:));
        let red = rgba(BAR_RED.0, BAR_RED.1, BAR_RED.2, 1.0);
        let stop = chip(t::BAR_STOP, &red, t::BAR_STOP_HELP, sel!(barStopPressed:));
        // 닫기: 그림만(접근성 이름은 '닫기'). 직접 조작 중에만 보인다(`bar_apply`): 보기 전용 화면에서는 오른쪽 위 닫기 단추가 있다
        let close = chip(t::OVERLAY_CLOSE, &white, t::OVERLAY_CLOSE_HELP, sel!(overlayClosePressed:));
        if let Some(x) = symbol_image("xmark", 11.0) {
            let _: () = msg_send![&*close, setImage: &*x];
            // NSImageOnly
            let _: () = msg_send![&*close, setImagePosition: 1usize];
            let dim_white = rgba(1.0, 1.0, 1.0, 0.85);
            let _: () = msg_send![&*close, setContentTintColor: &*dim_white];
        }
        let _: () = msg_send![&*close, setAccessibilityLabel: &*ns(t::OVERLAY_CLOSE)];
        for v in [&handle, &icon, &title, &status, &message, &button, &stop, &close] {
            let _: () = msg_send![&*glass, addSubview: &**v];
        }
        let _: () = msg_send![&*win, setContentView: &*glass];
        Bar { win, handle, icon, spinner, spin_track, spin_arc, spin_applied: std::rc::Rc::new(Cell::new(None)), title, status, message, button, stop, close }
    }
}

/// 막대를 지금 상태로 채우고 크기를 맞춘다: 글(오류가 있으면 상태 줄에 오류), 아이콘, 상태 단추(누르고 기다리는 동안은 누를 수 없다), '중지'.
fn bar_apply(o: &Overlay, ws: &WorkspaceSummary) {
    let text = bar_text(ws);
    let error = o.error.as_ref().filter(|(_, at)| at.elapsed().as_secs_f64() < BAR_ERROR).map(|(e, _)| e.clone());
    let waiting = o.pending.is_some_and(|(_, at)| at.elapsed().as_secs_f64() < BAR_PENDING);
    let status = error.clone().unwrap_or_else(|| text.status.to_string());
    let message = if error.is_some() { None } else { text.message.clone() };
    let b = &o.bar;
    let title_font = system_font(BAR_TITLE_FONT.0, BAR_TITLE_FONT.1);
    let status_font = system_font(BAR_STATUS_FONT.0, BAR_STATUS_FONT.1);
    let message_font = system_font(BAR_MESSAGE_FONT.0, BAR_MESSAGE_FONT.1);
    let chip_font = system_font(12.0, 0.23);
    // 글 칸 폭: 잰 글 폭에 글 칸 여백을 더한다(빠뜨리면 짧은 상태 글도 끝이 잘렸다)
    let text_w = bar_text_slot(&[
        text_width(&text.title, &title_font),
        text_width(&status, &status_font),
        message.as_deref().map(|m| text_width(m, &message_font)).unwrap_or(0.0),
    ]);
    let button_title = text.button.map(|a| match a {
        BarAction::TakeOver => (t::BAR_TAKE_OVER, t::BAR_TAKE_OVER_HELP),
        BarAction::Return => (t::BAR_RETURN, t::BAR_RETURN_HELP),
    });
    let button_w = button_title.map(|(s, _)| text_width(s, &chip_font) + 24.0);
    let stop_w = text.stop.then(|| text_width(t::BAR_STOP, &chip_font) + 24.0);
    // 막대의 닫기는 직접 조작 중에만: 그때는 덮는 화면(과 그 오른쪽 위 닫기 단추)이 투명하게 비켜 있다
    let close = o.take.is_some();
    let width = bar_width(text_w, button_w, stop_w, close);
    apply_spinner(&o.bar, spin_of(ws), reduce_motion());
    let height = if message.is_some() { BAR_H_TALL } else { BAR_H };
    let white = rgba(1.0, 1.0, 1.0, 1.0);
    // SAFETY: 표준 AppKit 메시지, 메인 스레드.
    unsafe {
        // 창 제목(보이지 않는다): 손쉬운 사용·시험이 이 작업공간의 막대를 알아본다
        let _: () = msg_send![&*b.win, setTitle: &*ns(&text.title)];
        let _: () = msg_send![&*b.title, setStringValue: &*ns(&text.title)];
        let _: () = msg_send![&*b.status, setStringValue: &*ns(&status)];
        let status_color = if error.is_some() { rgba(BAR_RED.0, BAR_RED.1, BAR_RED.2, 1.0) } else { rgba(BAR_STATUS.0, BAR_STATUS.1, BAR_STATUS.2, 1.0) };
        let _: () = msg_send![&*b.status, setTextColor: &*status_color];
        let _: () = msg_send![&*b.message, setStringValue: &*ns(message.as_deref().unwrap_or(""))];
        let _: () = msg_send![&*b.message, setToolTip: &*ns(message.as_deref().unwrap_or(""))];
        let _: () = msg_send![&*b.message, setHidden: message.is_none()];
        if let Some(img) = symbol_image(text.symbol, if spin_of(ws) == Spin::Hidden { 15.0 } else { 12.0 }) {
            let _: () = msg_send![&*b.icon, setImage: &*img];
        }
        match button_title {
            Some((s, help)) => {
                let _: () = msg_send![&*b.button, setTitle: &*ns(s)];
                let color = if waiting { rgba(1.0, 1.0, 1.0, 0.45) } else { white.clone() };
                let _: () = msg_send![&*b.button, setAttributedTitle: &*attributed(s, &chip_font, &color)];
                let _: () = msg_send![&*b.button, setToolTip: &*ns(help)];
                let _: () = msg_send![&*b.button, setEnabled: !waiting];
                let _: () = msg_send![&*b.button, setHidden: false];
            }
            None => {
                let _: () = msg_send![&*b.button, setHidden: true];
            }
        }
        let _: () = msg_send![&*b.stop, setHidden: !text.stop];
        // 자리: 왼쪽부터 손잡이·아이콘·글, 오른쪽부터 닫기·'중지'·상태 단추
        let mid = height / 2.0;
        let mut x = BAR_PAD_L;
        let _: () = msg_send![&*b.handle, setFrame: rect(x, (mid - 9.0).round(), BAR_HANDLE_W, 18.0)];
        x += BAR_HANDLE_W + 8.0;
        let icon_box = rect(x, (mid - BAR_ICON / 2.0).round(), BAR_ICON, BAR_ICON);
        let _: () = msg_send![&*b.icon, setFrame: icon_box];
        let _: () = msg_send![&*b.spinner, setFrame: icon_box];
        x += BAR_ICON + 10.0;
        let tw = text_w;
        if message.is_some() {
            let _: () = msg_send![&*b.title, setFrame: rect(x, height - 8.0 - 17.0, tw, 17.0)];
            let _: () = msg_send![&*b.status, setFrame: rect(x, height - 8.0 - 17.0 - 15.0, tw, 15.0)];
            let _: () = msg_send![&*b.message, setFrame: rect(x, 7.0, tw, 16.0)];
        } else {
            let _: () = msg_send![&*b.title, setFrame: rect(x, (mid + 0.5).round(), tw, 17.0)];
            let _: () = msg_send![&*b.status, setFrame: rect(x, (mid - 15.5).round(), tw, 15.0)];
        }
        let chip_y = (mid - BAR_CHIP_H / 2.0).round();
        // 오른쪽 끝부터 채운다: 앞 칸이 있으면 6pt를 띄운다
        let mut right = width - BAR_PAD_R;
        let mut gap = 0.0;
        let _: () = msg_send![&*b.close, setHidden: !close];
        if close {
            right -= BAR_CLOSE_W;
            gap = 6.0;
            let _: () = msg_send![&*b.close, setFrame: rect(right, chip_y, BAR_CLOSE_W, BAR_CHIP_H)];
        }
        if let Some(sw) = stop_w {
            right -= gap + sw;
            gap = 6.0;
            let _: () = msg_send![&*b.stop, setFrame: rect(right, chip_y, sw, BAR_CHIP_H)];
        }
        if let Some(bw) = button_w {
            right -= gap + bw;
            let _: () = msg_send![&*b.button, setFrame: rect(right, chip_y, bw, BAR_CHIP_H)];
        }
        let f: NSRect = msg_send![&*b.win, frame];
        if (f.size.width - width).abs() > 0.5 || (f.size.height - height).abs() > 0.5 {
            BAR_PLACING.with(|p| p.set(true));
            let _: () = msg_send![&*b.win, setContentSize: NSSize { width, height }];
            BAR_PLACING.with(|p| p.set(false));
            let _: () = msg_send![&*b.win, invalidateShadow];
        }
        let content: *mut AnyObject = msg_send![&*b.win, contentView];
        if !content.is_null() {
            let _: () = msg_send![content, setAccessibilityLabel: &*ns(&format!("{} · {status}", text.title))];
        }
    }
}

/// 막대 아이콘 둘레의 실행 표시를 맞춘다: 실행 중이면 꼬리 달린 호가 1초에 한 바퀴 시계 방향으로 돌고, 기다리면 옅은 고리가 숨 쉬며, 아니면 감춘다.
/// 동작 줄이기에서는 돌지도 숨 쉬지도 않는다(실행 중이면 호가 멈춘 채 보인다).
fn apply_spinner(b: &Bar, spin: Spin, reduce: bool) {
    if b.spin_applied.get() == Some((spin, reduce)) {
        return;
    }
    b.spin_applied.set(Some((spin, reduce)));
    // SAFETY: 표준 NSView·CALayer 메시지, 메인 스레드.
    without_actions(|| unsafe {
        let _: () = msg_send![&*b.spin_arc, removeAllAnimations];
        let _: () = msg_send![&*b.spin_track, removeAllAnimations];
        let _: () = msg_send![&*b.spinner, setHidden: spin == Spin::Hidden];
        let _: () = msg_send![&*b.spin_arc, setHidden: spin != Spin::Running];
        let _: () = msg_send![&*b.spin_track, setOpacity: if spin == Spin::Waiting { 1.0f32 } else { 0.8 }];
        match spin {
            // 위상을 시계에 맞춘다: 명령 사이에 기다림으로 바뀌었다 다시 돌아도 호가 처음 각도로 튀지 않는다
            Spin::Running if !reduce => animate_layer_synced(&b.spin_arc, "transform.rotation.z", &number(0.0), &number(-std::f64::consts::TAU), 1.0),
            Spin::Waiting if !reduce => animate_layer(&b.spin_track, "opacity", &number(0.45), &number(1.0), 1.6, true, "easeInEaseOut"),
            _ => {}
        }
    });
}

/// 덮는 화면 오른쪽 위 닫기 단추의 자리(덮는 화면 좌표, 왼쪽 아래 원점): 창이 아무리 작아도 창 안 오른쪽 위다.
fn close_button_frame(w: f64, h: f64) -> NSRect {
    use crate::overlay_fx::{CLOSE_D, CLOSE_INSET};
    rect((w - CLOSE_INSET - CLOSE_D).max(0.0), (h - CLOSE_INSET - CLOSE_D).max(0.0), CLOSE_D, CLOSE_D)
}

/// 덮는 화면 오른쪽 위의 닫기 단추: 막대와 같은 어두운 유리 원(흐린 재질 + 어두운 막 + 가는 밝은 테두리)에 흰 X.
/// 마우스를 올리면 밝아지고 누르는 동안 더 밝다. 툴팁·접근성 이름은 막대의 닫기와 같다. 누르면 덮는 화면만 닫는다(`overlayClosePressed:`).
fn make_close_button() -> Retained<AnyObject> {
    use crate::overlay_fx::CLOSE_D;
    let r = CLOSE_D / 2.0;
    let bounds = rect(0.0, 0.0, CLOSE_D, CLOSE_D);
    // SAFETY: 표준 NSView·NSVisualEffectView·NSButton 생성과 설정, 메인 스레드.
    unsafe {
        let holder = plain_view(bounds);
        let _: () = msg_send![&*holder, setWantsLayer: true];
        let dark: *mut AnyObject = msg_send![class!(NSAppearance), appearanceNamed: &*ns("NSAppearanceNameDarkAqua")];
        if !dark.is_null() {
            let _: () = msg_send![&*holder, setAppearance: dark];
        }
        let hl: *mut AnyObject = msg_send![&*holder, layer];
        if !hl.is_null() {
            let edge = rgba(1.0, 1.0, 1.0, 0.16);
            let _: () = msg_send![hl, setCornerRadius: r];
            let _: () = msg_send![hl, setMasksToBounds: true];
            let _: () = msg_send![hl, setBorderColor: cg(&edge)];
            let _: () = msg_send![hl, setBorderWidth: 0.5f64];
        }
        let ea: Allocated<AnyObject> = msg_send![class!(NSVisualEffectView), alloc];
        let glass: Retained<AnyObject> = msg_send![ea, initWithFrame: bounds];
        // NSVisualEffectMaterialHUDWindow, 창 안(덮는 화면의 흐린 바탕과 효과)을 섞는다, 늘 활성
        let _: () = msg_send![&*glass, setMaterial: 13isize];
        let _: () = msg_send![&*glass, setBlendingMode: 1isize];
        let _: () = msg_send![&*glass, setState: 1isize];
        let _: () = msg_send![&*holder, addSubview: &*glass];
        let tint = plain_view(bounds);
        let _: () = msg_send![&*tint, setWantsLayer: true];
        let tl: *mut AnyObject = msg_send![&*tint, layer];
        if !tl.is_null() {
            let bg = rgba(0.11, 0.118, 0.149, 0.5);
            let _: () = msg_send![tl, setBackgroundColor: cg(&bg)];
        }
        let _: () = msg_send![&*holder, addSubview: &*tint];
        let b = any(&BarButton::new(bounds, [1.0, 1.0, 1.0, 0.0], [1.0, 1.0, 1.0, 0.16], [1.0, 1.0, 1.0, 0.26]));
        let _: () = msg_send![&*b, setBordered: false];
        // 제목은 그림 뒤에 숨는다(그림만 보인다): 손쉬운 사용·시험이 막대의 닫기와 같은 이름으로 찾는다
        let _: () = msg_send![&*b, setTitle: &*ns(t::OVERLAY_CLOSE)];
        if let Some(x) = symbol_image("xmark", 12.0) {
            let _: () = msg_send![&*b, setImage: &*x];
            // NSImageOnly
            let _: () = msg_send![&*b, setImagePosition: 1usize];
            let white = rgba(1.0, 1.0, 1.0, 0.95);
            let _: () = msg_send![&*b, setContentTintColor: &*white];
        }
        let l: *mut AnyObject = msg_send![&*b, layer];
        if !l.is_null() {
            let _: () = msg_send![l, setCornerRadius: r];
        }
        let _: () = msg_send![&*b, setTag: CLOSE_TAG_CORNER];
        let c = controller();
        let _: () = msg_send![&*b, setTarget: &*c];
        let _: () = msg_send![&*b, setAction: sel!(overlayClosePressed:)];
        let _: () = msg_send![&*b, setToolTip: &*ns(t::OVERLAY_CLOSE_HELP)];
        let _: () = msg_send![&*b, setAccessibilityLabel: &*ns(t::OVERLAY_CLOSE)];
        let _: () = msg_send![&*holder, addSubview: &*b];
        holder
    }
}

/// 막대를 지금 상태로 다시 채우고 놓는다(직접 조작을 시작하거나 끝내 막대의 닫기 단추가 나타나거나 사라질 때).
fn bar_refresh() {
    let (Some(o), Some(ws)) = (with_ui(|u| u.overlay.clone()), overlay_ws()) else { return };
    bar_apply(&o, &ws);
    place_bar();
}

/// 막대를 덮은 창(직접 조작 중이면 그 작업공간 창) 아래 가운데, 사용자가 옮긴 만큼 떨어진 자리에 놓는다.
fn place_bar() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    // SAFETY: 표준 NSWindow 메시지.
    unsafe {
        let host: NSRect = match &o.take {
            Some(t) => msg_send![&*t.window, frame],
            None => msg_send![&*o.parent, frame],
        };
        let f: NSRect = msg_send![&*o.bar.win, frame];
        let at = bar_origin(host, (f.size.width, f.size.height), o.bar_offset);
        if (at.x - f.origin.x).abs() < 0.5 && (at.y - f.origin.y).abs() < 0.5 {
            return;
        }
        BAR_PLACING.with(|p| p.set(true));
        let _: () = msg_send![&*o.bar.win, setFrameOrigin: at];
        BAR_PLACING.with(|p| p.set(false));
    }
}

/// 사용자가 막대를 끌어 옮겼다: 기본 자리에서 떨어진 거리를 적어 둔다(창 크기가 바뀌어도 그만큼 떨어진 자리에 둔다).
/// 놓을 수 없는 자리(창 밖, 오른쪽 위 닫기 단추가 있는 위쪽 띠)면 가둔 거리를 적고, 끌기가 끝나면 막대를 그 자리로 옮긴다(`bar_settle_now`).
fn bar_moved() {
    if BAR_PLACING.with(|p| p.get()) {
        return;
    }
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    // SAFETY: 표준 NSWindow 메시지.
    let (host, f): (NSRect, NSRect) = unsafe {
        let host = match &o.take {
            Some(t) => msg_send![&*t.window, frame],
            None => msg_send![&*o.parent, frame],
        };
        (host, msg_send![&*o.bar.win, frame])
    };
    let (offset, at) = bar_settle(host, f);
    with_overlay(|x| x.bar_offset = offset);
    if (at.x - f.origin.x).abs() >= 0.5 || (at.y - f.origin.y).abs() >= 0.5 {
        // 끄는 중에 옮기면 끌기와 다툰다: 마우스를 놓은 뒤에 옮긴다
        schedule(sel!(barSettle:), BAR_SETTLE);
    }
}

/// 끌어 놓은 막대를 가둔 자리로 옮기기 전에 기다리는 시간(초): 끌기가 끝났는지 이 간격으로 본다.
const BAR_SETTLE: f64 = 0.08;

/// 막대를 끌어 놓을 수 없는 자리에 두었다: 마우스 단추를 놓았으면 적어 둔(가둔) 자리로 옮기고, 아직 끄는 중이면 다시 기다린다.
fn bar_settle_now() {
    // SAFETY: 표준 NSEvent 클래스 조회.
    let pressed: usize = unsafe { msg_send![class!(NSEvent), pressedMouseButtons] };
    if pressed != 0 {
        if with_ui(|u| u.overlay.is_some()) {
            schedule(sel!(barSettle:), BAR_SETTLE);
        }
        return;
    }
    place_bar();
}

/// '직접 조작하기'·'AI에게 돌려주기'를 눌렀다: 에이전트에 조종권을 바꾸라고 하고, 상태가 바뀔 때까지 단추를 누를 수 없게 둔다.
fn bar_button_pressed() {
    let (Some(o), Some(ws)) = (with_ui(|u| u.overlay.clone()), overlay_ws()) else { return };
    let Some(action) = bar_text(&ws).button else { return };
    if o.pending.is_some() {
        return;
    }
    tabripple_core::trace::log(format!("agent-ui: control bar: {action:?} pressed"));
    with_overlay(|x| x.pending = Some((action, Instant::now())));
    let what = match action {
        BarAction::TakeOver => {
            // 사용자가 직접 고른 직접 조작: 띄우는 작업공간 창을 키 창으로 만든다
            with_overlay(|x| x.user_asked = Some(Instant::now()));
            crate::engine::ControlAction::TakeOver
        }
        BarAction::Return => {
            hand_back("the user gave control back to the AI");
            crate::engine::ControlAction::Return
        }
    };
    // 에이전트에는 창을 다시 숨긴 뒤에 알린다(`hand_back`)
    crate::engine::control(ws.id.clone(), what);
    if let Some(o) = with_ui(|u| u.overlay.clone()) {
        bar_apply(&o, &ws);
        place_bar();
    }
    // 단추를 누른 그 창이 덮는 화면이면(키를 잃지 않게) 그대로 둔다. 결과는 에이전트의 새 상태로 온다(`overlay_sync`)
}

/// 조종권을 에이전트에게 돌리기 전에('AI에게 돌려주기') 직접 조작하던 작업공간 창을 먼저 다시 숨기고 원래 자리·크기로 되돌린다(AppKit, 지금 이 자리에서).
/// 그 뒤에 에이전트를 부르므로, 에이전트의 `wait_control`이 돌아왔을 때 페이지는 이미 숨은 창의 크기다. 에이전트의 새 상태가 올 때까지는 옛 상태(사용자 조종)로
/// 창을 다시 띄우지 않는다(`handing_back`). 에이전트가 거절하면(`control_error`) 다시 띄운다.
fn hand_back(why: &str) {
    with_overlay(|x| x.handing_back = Some(Instant::now()));
    exit_take_over(why, true);
}

/// Stop cancels automation. Leave the real window, focus and form contents alone.
fn stop_confirmed(ws_id: &str) {
    tabripple_core::trace::log("agent-ui: control bar: stop confirmed");
    crate::engine::control(ws_id.to_string(), crate::engine::ControlAction::Stop);
}

/// '중지'를 눌렀다: 확인 창을 띄우고, 중지를 고르면 에이전트에 중지하라고 한다.
fn bar_stop_pressed() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    let ws_id = o.ws_id.clone();
    let host: Retained<AnyObject> = match &o.take {
        Some(t) => t.window.clone(),
        None => any(&o.win),
    };
    // SAFETY: 표준 NSAlert 메시지, 메인 스레드. 끝난 뒤 부를 블록은 작업공간 id만 붙든다.
    unsafe {
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&*alert, setMessageText: &*ns(t::STOP_CONFIRM_TITLE)];
        let _: () = msg_send![&*alert, setInformativeText: &*ns(t::STOP_CONFIRM_BODY)];
        // NSAlertStyleWarning
        let _: () = msg_send![&*alert, setAlertStyle: 0usize];
        // 첫 단추가 기본(Return)이 되지 않게: 취소를 먼저 달고 Esc로 고르게 한다. 중지(파괴적)는 둘째 단추이고 키가 없다
        let cancel: Retained<AnyObject> = msg_send![&*alert, addButtonWithTitle: &*ns(STOP_CONFIRM_CANCEL)];
        let _: () = msg_send![&*cancel, setKeyEquivalent: &*ns("\u{1b}")];
        let stop: Retained<AnyObject> = msg_send![&*alert, addButtonWithTitle: &*ns(t::STOP_CONFIRM_BUTTON)];
        let _: () = msg_send![&*stop, setHasDestructiveAction: true];
        let _: () = msg_send![&*stop, setKeyEquivalent: &*ns("")];
        let block = block2::RcBlock::new(move |response: isize| {
            // NSAlertSecondButtonReturn
            if response == 1001 {
                stop_confirmed(&ws_id);
            } else {
                tabripple_core::trace::log("agent-ui: control bar: stop cancelled");
            }
        });
        let _: () = msg_send![&*alert, beginSheetModalForWindow: &*host, completionHandler: &*block];
    }
}

/// 보기 전용 화면을 눌렀다: 조작할 수 없다는 안내를 밝게 깜빡이고 '직접 조작하기' 단추를 잠깐 연보라로 비춘다.
fn flash_caption() {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    if o.take.is_some() {
        return;
    }
    // SAFETY: 표준 NSView·NSAnimationContext·CABasicAnimation 메시지.
    unsafe {
        let _: () = msg_send![&*o.caption, setAlphaValue: 1.0f64];
        let ctx = class!(NSAnimationContext);
        let _: () = msg_send![ctx, beginGrouping];
        let cur: Retained<AnyObject> = msg_send![ctx, currentContext];
        let _: () = msg_send![&*cur, setDuration: 1.4f64];
        let anim: Retained<AnyObject> = msg_send![&*o.caption, animator];
        let _: () = msg_send![&*anim, setAlphaValue: 0.8f64];
        let _: () = msg_send![ctx, endGrouping];
        let hidden: Bool = msg_send![&*o.bar.button, isHidden];
        let l: *mut AnyObject = msg_send![&*o.bar.button, layer];
        if !hidden.as_bool() && !l.is_null() {
            let from = rgba(PERIWINKLE.0, PERIWINKLE.1, PERIWINKLE.2, 0.75);
            let a: Retained<AnyObject> = msg_send![class!(CABasicAnimation), animationWithKeyPath: &*ns("backgroundColor")];
            let _: () = msg_send![&*a, setFromValue: &*(cg(&from) as *const AnyObject)];
            let _: () = msg_send![&*a, setDuration: 1.0f64];
            let _: () = msg_send![l, addAnimation: &*a, forKey: &*ns("flash")];
        }
    }
}

/// 덮는 화면이 열린 동안의 주기 점검: 누르고 기다리던 단추와 오류 표시를 끝낼 때가 됐으면 막대를 다시 그리고, AI 커서를 오래된 동작이면 거둔다.
fn overlay_tick() {
    let Some(expired) = with_overlay(|x| {
        let mut changed = false;
        if x.pending.is_some_and(|(_, at)| at.elapsed().as_secs_f64() >= BAR_PENDING) {
            x.pending = None;
            changed = true;
        }
        if x.error.as_ref().is_some_and(|(_, at)| at.elapsed().as_secs_f64() >= BAR_ERROR) {
            x.error = None;
            changed = true;
        }
        // 돌려주기를 에이전트가 받지 않았다(새 상태가 오지 않았다): 조종권은 아직 사용자에게 있으니 창을 다시 띄운다
        if x.handing_back.is_some_and(|at| at.elapsed().as_secs_f64() >= BAR_PENDING) {
            x.handing_back = None;
            changed = true;
        }
        // 띄우지 못한 직접 조작 화면을 다시 해 볼 때가 됐다(덮는 화면을 다시 열지 않아도 되게)
        if x.take.is_none() && x.take_retry.as_ref().is_some_and(|r| take_retry_due(Some(r), &r.control, Instant::now())) {
            changed = true;
        }
        changed
    }) else {
        return;
    };
    if expired {
        overlay_sync();
    } else {
        // 설정 알림을 놓쳤어도 동작 줄이기를 0.5초 안에 따른다(상태가 바뀌지 않는 대기 중에도)
        overlay_apply_motion();
        sync_cursor_now();
    }
    if with_ui(|u| u.overlay.is_some()) {
        schedule(sel!(overlayTick:), 0.5);
    }
}

wrap_task! {
    struct PostControlError {
        ws_id: String,
        action: crate::engine::ControlAction,
        message: String,
    }

    impl Task {
        fn execute(&self) {
            control_error(&self.ws_id, self.action, &self.message);
        }
    }
}

/// 조종권 바꾸기가 실패했다는 알림을 UI 스레드로 보낸다(런타임에서 부른다).
pub fn post_control_error(ws_id: String, action: crate::engine::ControlAction, message: String) {
    let mut task = PostControlError::new(ws_id, action, message);
    post_task(ThreadId::UI, Some(&mut task));
}

/// 조종권 바꾸기가 실패했다: 기다리던 단추를 다시 누를 수 있게 하고, 직접 조작을 시작하지 못했으면 막대에 그렇다고 보인다.
fn control_error(ws_id: &str, action: crate::engine::ControlAction, message: &str) {
    // 에이전트가 돌려준 글은 사용자 문구가 아니다: 기록에만 남긴다
    tabripple_core::trace::log(format!("agent-ui: control change {action:?} failed: {message}"));
    crate::overlaylog::line(&format!("control change {action:?} failed"));
    let mine = with_overlay(|x| {
        if x.ws_id != ws_id {
            return false;
        }
        x.pending = None;
        if action == crate::engine::ControlAction::TakeOver {
            x.error = Some((t::TAKE_OVER_FAILED.to_string(), Instant::now()));
        }
        // 돌려주기를 에이전트가 받지 않았다: 먼저 숨긴 작업공간 창을 지금 조종권(사용자)에 맞춰 다시 띄운다
        x.handing_back = None;
        true
    });
    if mine == Some(true) {
        overlay_sync();
    }
}

// ---- 직접 조작: 진짜 작업공간 창을 덮은 창 자리에 ----

/// 직접 조작 화면을 띄우지 못했을 때: 몇 번째 실패부터 막대에 알리는가, 다시 해 보기까지 기다리는 시간(처음 0.25초, 두 배씩, 4초까지).
const TAKE_RETRY_NOTICE_AFTER: u32 = 5;
const TAKE_RETRY_FIRST: f64 = 0.25;
const TAKE_RETRY_MAX: f64 = 4.0;
/// '직접 조작하기'를 누른 뒤 이 시간(초) 안에 띄우는 작업공간 창만 사용자가 고른 것으로 보고 키 창으로 만든다(AI가 넘겨준 조종권에는 쓰지 않는다).
const USER_ASK_FRESH: f64 = 5.0;
/// 아직 답하지 않은 권한 요청 창을 기억하는 수: 조종권이 넘어온 뒤 덮는 화면을 열 때 그 탭의 창을 띄운다(시간으로는 잊지 않는다, `note_prompt`).
const PERMISSION_KEEP: usize = 8;

/// 직접 조작 화면을 띄우지 못한 조종권 상태, 그 상태에서 실패한 횟수, 마지막 실패한 때.
#[derive(Clone, Debug, PartialEq)]
struct TakeRetry {
    control: Control,
    failures: u32,
    last: Instant,
}

/// `failures`번 실패한 뒤 다시 해 보기까지 기다리는 시간.
fn take_retry_delay(failures: u32) -> Duration {
    let n = failures.saturating_sub(1).min(16) as i32;
    Duration::from_secs_f64((TAKE_RETRY_FIRST * 2f64.powi(n)).min(TAKE_RETRY_MAX))
}

/// 지금 조종권 `control`로 직접 조작 화면을 띄워 볼 때인가: 실패한 적이 없거나 조종권이 바뀌었으면 바로, 아니면 기다림이 지난 뒤.
fn take_retry_due(r: Option<&TakeRetry>, control: &Control, now: Instant) -> bool {
    match r {
        Some(r) if &r.control == control => now.saturating_duration_since(r.last) >= take_retry_delay(r.failures),
        _ => true,
    }
}

/// 띄우기가 또 실패했다: 같은 조종권이면 횟수를 늘리고, 조종권이 바뀌었으면 처음부터 센다.
fn take_failed_again(prev: Option<&TakeRetry>, control: &Control, now: Instant) -> TakeRetry {
    let failures = match prev {
        Some(r) if &r.control == control => r.failures.saturating_add(1),
        _ => 1,
    };
    TakeRetry { control: control.clone(), failures, last: now }
}

/// 실패를 막대에 알릴 때인가: 몇 번 다시 해 봐도 띄우지 못했다(한두 번의 실패는 준비가 덜 된 것이라 조용히 다시 한다).
fn take_failure_notice(failures: u32) -> bool {
    failures >= TAKE_RETRY_NOTICE_AFTER
}

/// 직접 조작을 어떻게 할지(`take_over_move`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TakeMove {
    /// 작업공간 창을 띄운다.
    Enter,
    /// 띄운 창을 다시 숨긴다.
    Exit,
    Stay,
}

/// 조종권이 사용자에게 있는가(`wants_user`), 지금 띄워 두었는가(`taken`), 돌려주기로 먼저 숨기고 에이전트의 답을 기다리는 중인가(`handing_back`),
/// 띄우기를 다시 해 볼 때인가(`retry_due`)로 정한다. 돌려주는 중에는 옛 상태(사용자 조종)가 와도 다시 띄우지 않는다.
fn take_over_move(wants_user: bool, taken: bool, handing_back: bool, retry_due: bool) -> TakeMove {
    match (wants_user && !handing_back, taken) {
        (true, false) if retry_due => TakeMove::Enter,
        (false, true) => TakeMove::Exit,
        _ => TakeMove::Stay,
    }
}

/// 띄우는 작업공간 창을 키 창으로 만드는가. 앱이 앞에 있을 때만, 그리고
/// - 지금 덮는 화면·덮은 창·막대가 키 창이면(사용자가 보고 있다) 언제나,
/// - 아니면 사용자가 방금 '직접 조작하기'를 눌러 가져간 조종권일 때만(`automatic`이 아니다).
/// AI가 넘겨주거나 권한 요청 창으로 넘어온 조종권(`automatic`)은 그 순간 사용자가 보고 있지 않으면, 방금 덮는 화면을 열었거나 단추를 눌렀더라도
/// 사용자가 다른 창에서 입력하던 키를 빼앗지 않는다. 앱은 어느 경우에도 활성화하지 않는다.
fn take_over_makes_key(app_active: bool, automatic: bool, user_clicked_ago: Option<Duration>, user_looking: bool) -> bool {
    app_active && (user_looking || (!automatic && user_clicked_ago.is_some_and(|d| d.as_secs_f64() < USER_ASK_FRESH)))
}

/// 사용자가 고르지 않고 넘어온 조종권인가: 에이전트가 넘겨주었거나 권한 요청 창이 떴다.
fn automatic_handoff(c: &Control) -> bool {
    matches!(c, Control::User { reason: HandoffReason::AgentAsked | HandoffReason::Permission(_), .. })
}

/// 직접 조작할 창을 고르는 차례(`reveal_order`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevealSource {
    /// 권한 요청 창이 뜬 탭의 창.
    PermissionTab,
    /// 덮는 화면이 보이던 탭의 창.
    ShownTab,
    /// 에이전트가 마지막으로 동작한 탭의 창.
    ActivityTab,
    /// 작업공간의 보이는 탭(목록의 첫 탭)의 창.
    FirstTab,
}

/// 직접 조작 창을 띄운 뒤 그 작업공간의 권한 요청 기록을 지우는가: 권한 요청 창으로 넘어온 조종권이면 기록으로 그 창을 띄웠다(`reveal_order`).
/// 그 밖의 조종권은 기록을 쓰지 않으므로 그대로 둔다(그 뒤에 넘어올 조종권이 쓴다).
fn take_over_uses_up_prompts(c: &Control) -> bool {
    matches!(c, Control::User { reason: HandoffReason::Permission(_), .. })
}

/// 조종권이 넘어온 까닭에 따라 띄울 창을 찾는 차례. 권한 요청이면 그 창이 뜬 탭의 창이 먼저다(보이던 탭의 창에는 권한 요청 창이 없을 수 있다).
fn reveal_order(c: &Control) -> &'static [RevealSource] {
    use RevealSource::*;
    match c {
        Control::User { reason: HandoffReason::Permission(_), .. } => &[PermissionTab, ShownTab, ActivityTab, FirstTab],
        _ => &[ShownTab, ActivityTab, FirstTab],
    }
}

/// 아직 답하지 않은 권한 요청 창 하나: 뜬 탭(브라우저 번호, 대상 id), 크로미움의 요청 번호, 뜬 때.
#[derive(Clone, Debug, PartialEq)]
struct PromptRecord {
    browser: i32,
    prompt: u64,
    target: Option<String>,
    at: Instant,
}

/// 권한 요청 창이 떴다: 탭마다 가장 최근 것 하나만, 모두 `PERMISSION_KEEP`개까지(오래된 것부터 버린다). 시간이 지났다고 잊지 않는다:
/// 사용자가 한참 뒤에 작업공간을 열어도 아직 떠 있는 권한 요청 창의 창을 띄운다. 크로미움 기본 창은 답해도 닫힘을 알려 주지 않으므로,
/// 그 기록으로 직접 조작 창을 한 번 띄우면(`take_over_uses_up_prompts`) 그 작업공간의 기록은 지운다. 탭이 다른 문서로 이동해도 지운다.
fn note_prompt(list: &mut Vec<PromptRecord>, rec: PromptRecord) {
    list.retain(|r| r.browser != rec.browser);
    list.push(rec);
    let extra = list.len().saturating_sub(PERMISSION_KEEP);
    list.drain(..extra);
}

/// 권한 요청 창이 닫혔다(답했다, 거절했다, 페이지가 거뒀다: `prompt`), 또는 그 탭이 닫혔다(`prompt` 없음): 그 기록을 지운다.
/// 같은 탭에 새로 뜬 요청은 옛 요청의 닫힘으로 지우지 않는다.
fn forget_prompt(list: &mut Vec<PromptRecord>, browser: i32, prompt: Option<u64>) {
    list.retain(|r| !(r.browser == browser && prompt.is_none_or(|p| p == r.prompt)));
}

/// 작업공간 `ws_id`의 조종권이 `since`에 에이전트에게 돌아갔다(또는 작업공간이 끝났다): 그때까지 그 작업공간의 탭(`owner`)에 뜬 기록을 지운다.
/// 주인을 지금 알 수 없는 기록은 남긴다(개수가 정해져 있다).
fn forget_prompts_of(list: &mut Vec<PromptRecord>, ws_id: &str, since: Instant, owner: impl Fn(&PromptRecord) -> Option<String>) {
    list.retain(|r| !(r.at <= since && owner(r).as_deref() == Some(ws_id)));
}

/// 기록된 권한 요청 창의 탭(브라우저 번호, 대상 id), 최근 것이 앞.
fn prompts_newest_first(list: &[PromptRecord]) -> Vec<(i32, Option<String>)> {
    list.iter().rev().map(|r| (r.browser, r.target.clone())).collect()
}

/// 조종권이 사용자에게서 에이전트에게 돌아간(또는 끝난) 작업공간 id들: 지난 상태 `old`에서 사용자가 가졌고 새 상태 `new`에서는 아니다.
fn control_returned(old: &UiSnapshot, new: &UiSnapshot) -> Vec<String> {
    old.workspaces
        .iter()
        .filter(|w| w.control.user_held())
        .filter(|w| !new.workspaces.iter().any(|n| n.id == w.id && n.control.user_held()))
        .map(|w| w.id.clone())
        .collect()
}

thread_local! {
    /// 아직 답하지 않은 권한 요청 창, 오래된 것이 앞.
    static PERMISSION_TABS: RefCell<Vec<PromptRecord>> = const { RefCell::new(Vec::new()) };
}

/// 크로미움이 탭(브라우저 번호 `browser`, 대상 id `target`)에 권한 요청 창(`prompt`)을 띄웠다(UI 스레드, `handler`): 조종권이 넘어오면 그 탭의 창을 띄우려고 기억한다.
pub fn permission_prompt_on(browser: i32, prompt: u64, target: Option<String>) {
    PERMISSION_TABS.with(|p| note_prompt(&mut p.borrow_mut(), PromptRecord { browser, prompt, target, at: Instant::now() }));
}

/// 권한 요청 창이 닫혔다(UI 스레드, `handler`): 더 이상 그 탭의 창을 고르지 않는다.
pub fn permission_prompt_dismissed(browser: i32, prompt: u64) {
    PERMISSION_TABS.with(|p| forget_prompt(&mut p.borrow_mut(), browser, Some(prompt)));
}

/// 탭이 닫혔다(UI 스레드, `handler`): 그 탭에 떠 있던 권한 요청 창의 기록을 지운다.
pub fn permission_tab_closed(browser: i32) {
    PERMISSION_TABS.with(|p| forget_prompt(&mut p.borrow_mut(), browser, None));
}

/// 기록된 권한 요청 창이 뜬 탭의 창.
fn prompt_window(browser: i32, target: Option<&str>) -> *mut AnyObject {
    let w = crate::handler::window_of_browser(browser);
    if !w.is_null() {
        return w;
    }
    target.map(crate::handler::window_of_target).unwrap_or(std::ptr::null_mut())
}

/// 조종권이 에이전트에게 돌아간 작업공간들(`control_returned`)의 권한 요청 기록을 지운다(메인 스레드).
fn forget_returned_prompts(returned: &[String]) {
    if returned.is_empty() {
        return;
    }
    let now = Instant::now();
    PERMISSION_TABS.with(|p| {
        let mut p = p.borrow_mut();
        for ws in returned {
            forget_prompts_of(&mut p, ws, now, |r| {
                let w = prompt_window(r.browser, r.target.as_deref());
                (!w.is_null()).then(|| hidden_ws::owner_of(w)).flatten()
            });
        }
    });
}

/// 작업공간 `ws_id`의 창 가운데 가장 최근에 권한 요청 창이 뜬 탭의 창. 그 창이 팝업이면 None: 팝업은 직접 조작 창 위에 함께 보이므로(`hidden_ws::reveal_popups_of`)
/// 직접 조작 창은 보이던 탭의 창으로 둔다.
fn permission_window(ws_id: &str) -> Option<*mut AnyObject> {
    let tabs = PERMISSION_TABS.with(|p| prompts_newest_first(&p.borrow()));
    for (browser, target) in tabs {
        let w = prompt_window(browser, target.as_deref());
        if w.is_null() || hidden_ws::owner_of(w).as_deref() != Some(ws_id) {
            continue;
        }
        if crate::handler::is_popup_window(w as *mut std::ffi::c_void) == Some(true) {
            return None;
        }
        return Some(w);
    }
    None
}

/// 직접 조작할 작업공간 창: `reveal_order`의 차례대로 찾아 이 작업공간의 창으로 정해진 첫 창.
fn take_over_window(o: &Overlay, ws: &WorkspaceSummary) -> Option<*mut AnyObject> {
    let owned = |w: *mut AnyObject| (!w.is_null() && hidden_ws::owner_of(w).as_deref() == Some(ws.id.as_str())).then_some(w);
    let of_tab = |t: Option<&str>| t.map(crate::handler::window_of_target).and_then(owned);
    reveal_order(&ws.control).iter().find_map(|s| match s {
        RevealSource::PermissionTab => permission_window(&ws.id),
        RevealSource::ShownTab => of_tab(o.frame_tab.as_deref()),
        RevealSource::ActivityTab => of_tab(ws.activity.as_ref().map(|a| a.tab.as_str())),
        RevealSource::FirstTab => of_tab(ws.tabs.first().map(|t| t.id.as_str())),
    })
}

/// 사용자가 덮는 화면(또는 그 밑의 창, 막대)을 보고 있는가: 앱의 키 창이 그 가운데 하나다.
fn user_looking_at(o: &Overlay) -> bool {
    // SAFETY: 표준 NSApplication 조회, 메인 스레드.
    let key: *mut AnyObject = unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        msg_send![app, keyWindow]
    };
    !key.is_null() && [Retained::as_ptr(&o.win) as *mut AnyObject, Retained::as_ptr(&o.parent) as *mut AnyObject, Retained::as_ptr(&o.bar.win) as *mut AnyObject].contains(&key)
}

/// 조종권에 맞춰 직접 조작을 시작하거나 끝낸다(`take_over_move`). 띄우지 못하면 점점 길게 기다리며 다시 해 본다(`take_retry_due`).
fn sync_take_over(ws: &WorkspaceSummary) {
    let Some(o) = with_ui(|u| u.overlay.clone()) else { return };
    let wants = wants_take_over(&ws.control);
    if !wants {
        // 조종권이 돌아갔다: 기다리던 것을 거두고, 직접 조작 중에 보인 팝업은 다시 숨긴다
        with_overlay(|x| {
            x.take_retry = None;
            x.handing_back = None;
        });
        for id in with_ui(|u| popups_to_hide(&mut u.popup_ws, &ws.id, true)) {
            hidden_ws::hide_popups_of(&id);
        }
    }
    let handing = matches!(ws.control, Control::User { .. }) && o.handing_back.is_some_and(|at| at.elapsed().as_secs_f64() < BAR_PENDING);
    let due = take_retry_due(o.take_retry.as_ref(), &ws.control, Instant::now());
    match take_over_move(wants, o.take.is_some(), handing, due) {
        TakeMove::Enter => enter_take_over(&o, ws),
        TakeMove::Exit => exit_take_over("control went back to the agent", true),
        TakeMove::Stay => {}
    }
}

/// 조종권 상태의 이름(기록용, 사용자 글이 아니다).
fn control_name(c: &Control) -> String {
    match c {
        Control::Agent => "agent".to_string(),
        Control::User { reason: HandoffReason::UserTookOver, .. } => "user took over".to_string(),
        Control::User { reason: HandoffReason::AgentAsked, .. } => "the agent asked".to_string(),
        Control::User { reason: HandoffReason::Permission(k), .. } => format!("permission prompt {}", k.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(40).collect::<String>()),
        Control::Stopped => "stopped".to_string(),
    }
}

/// 직접 조작을 시작한다: 조종권이 넘어온 까닭에 맞는 작업공간 창(`take_over_window`)을 덮은 창 자리에 띄우고, 막대를 그 창 위로 옮기고
/// 그 창 안에 가장자리 빛 판을 얹으며(`install_take_over_glow`), 보기 전용 화면은 투명하게 비켜 둔다. 키 창은 사용자가 고르거나 보고 있을 때만 된다(`take_over_makes_key`).
/// 띄우지 못하면(보이던 탭이 닫히는 중, 창이 아직 연결되지 않았다) 점점 길게 기다리며 다시 해 보고, 몇 번 실패한 뒤에야 막대에 알린다.
/// A window failure is not consent to return control. Retry until the user decides.
fn enter_take_over(o: &Overlay, ws: &WorkspaceSummary) {
    // 직접 조작할 페이지가 멈춘 탭이면 뒤에서 깨운다(덮는 화면을 열 때 이미 깨웠으면 다시 하지 않는다)
    wake_visible_tab(&ws.name);
    let w = take_over_window(o, ws);
    // SAFETY: 표준 NSApplication 조회, 메인 스레드.
    let active: bool = unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let a: Bool = msg_send![app, isActive];
        a.as_bool()
    };
    let make_key = take_over_makes_key(active, automatic_handoff(&ws.control), o.user_asked.map(|at| at.elapsed()), user_looking_at(o));
    let shown = match w {
        Some(w) => hidden_ws::take_over_show(w, Retained::as_ptr(&o.parent) as *mut AnyObject, make_key),
        None => Err("the window of the workspace tab was not found"),
    };
    let Some(w) = w.filter(|_| shown.is_ok()) else {
        let why = shown.err().unwrap_or("no window");
        let retry = take_failed_again(o.take_retry.as_ref(), &ws.control, Instant::now());
        let (failures, delay) = (retry.failures, take_retry_delay(retry.failures));
        let notice = take_failure_notice(failures);
        tabripple_core::trace::log(format!("agent-ui: could not show the workspace window for the user to take over (try {failures}): {why}; trying again in {:.2}s", delay.as_secs_f64()));
        crate::overlaylog::line(&format!("take-over failed (try {failures}): {why} ({})", control_name(&ws.control)));
        with_overlay(|x| {
            x.take_retry = Some(retry);
            if notice {
                x.pending = None;
                x.error = Some((t::TAKE_OVER_FAILED.to_string(), Instant::now()));
            }
        });
        // 막대(오류 글)는 부른 쪽(`overlay_sync`)이 곧 다시 그린다
        schedule(sel!(overlaySyncLater:), delay.as_secs_f64());
        return;
    };
    // SAFETY: 띄운 작업공간 창(살아 있다)을 붙든다. 표준 NSWindow·NSNotificationCenter 메시지.
    let Some(window) = (unsafe { Retained::retain(w) }) else { return };
    let (glow, glow_layer) = install_take_over_glow(&window);
    unsafe {
        let _: () = msg_send![&*o.win, removeChildWindow: &*o.bar.win];
        let _: () = msg_send![&*window, addChildWindow: &*o.bar.win, ordered: 1isize];
        let _: () = msg_send![&*o.bar.win, orderFront: std::ptr::null::<AnyObject>()];
        // 보기 전용 화면은 비켜 둔다: 투명하고 누름을 받지 않는다(키 창도 되지 않는다, `canBecomeKeyWindow`)
        let _: () = msg_send![&*o.win, setIgnoresMouseEvents: true];
        let _: () = msg_send![&*o.win, setAlphaValue: 0.0f64];
        let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
        let c = controller();
        // 옮기기·크기·배율(다른 화면으로 옮겼다): 막대와 빛 판을 맞춘다. 가려짐: 빛을 멈추거나 다시 그린다. 모두 끝낼 때 이 창의 알림을 한꺼번에 거둔다
        for n in ["NSWindowDidResizeNotification", "NSWindowDidMoveNotification", "NSWindowDidChangeBackingPropertiesNotification"] {
            let _: () = msg_send![&*center, addObserver: &*c, selector: sel!(takeOverWindowChanged:), name: &*ns(n), object: &*window];
        }
        let _: () = msg_send![&*center, addObserver: &*c, selector: sel!(overlayOcclusionChanged:), name: &*ns("NSWindowDidChangeOcclusionStateNotification"), object: &*window];
    }
    // 이 작업공간의 팝업이 보이기 시작했다: 직접 조작 창이 먼저 사라져도 나중에 다시 숨길 수 있게 작업공간으로 적어 둔다
    with_ui(|u| note_popup_ws(&mut u.popup_ws, &ws.id));
    let lit = glow_layer.is_some();
    with_overlay(|x| {
        x.take = Some(TakeOver { window, glow, glow_layer });
        x.pending = None;
        x.error = None;
        x.take_retry = None;
        // 사용자가 고른 것은 이번 한 번으로 썼다: 나중에 AI가 넘겨주는 조종권으로 띄울 때 키를 빼앗지 않게
        x.user_asked = None;
    });
    place_take_over_glow();
    // 효과는 이제 직접 조작 창 위의 빛 판에 그린다: 어둡게는 걷히고 가장자리 빛은 그대로 흐르며 사용자 테두리가 나타난다(`Look::Held`)
    fx_retarget();
    // 막대에 닫기 단추가 나타난다(덮는 화면과 그 오른쪽 위 닫기 단추는 투명하게 비켜 있다)
    bar_refresh();
    // 권한 요청 창 때문에 넘어온 조종권이면 그 요청 창이 뜬 창을 방금 띄웠다: 그 작업공간의 기록은 할 일을 다 했으므로 지운다.
    // 크로미움 기본 창은 답해도 닫힘이 오지 않아(`handler::PermissionWatch`) 남겨 두면 답한 지 한참 뒤에도 옛 요청 창의 창을 띄운다
    if take_over_uses_up_prompts(&ws.control) {
        forget_returned_prompts(std::slice::from_ref(&ws.id));
    }
    crate::overlaylog::line(&format!("take-over shown ({}; edge glow {})", control_name(&ws.control), if lit { "on" } else { "unavailable" }));
    tabripple_core::trace::log(format!("agent-ui: the user holds control of workspace {:?}; its real window is shown in place ({})", ws.name, control_name(&ws.control)));
}

/// 직접 조작을 끝낸다: 가장자리 빛 판을 거두고, `rehide`면 작업공간 창을 다시 숨기고 원래 자리로 돌린다(창이 닫히는 중이면 하지 않는다).
/// 덮는 화면을 닫는 길이 아니면 막대를 보기 전용 화면 위로 되돌리고 그 화면을 다시 보인다(효과도 그 화면으로 돌아가 상태에 맞는 모양으로 옮겨 간다).
/// 빛 판은 어느 길로 끝나든(돌려주기, 중지, 닫기, 창이 닫혔다, 작업공간이 끝났다) 여기서 창에서 떼어 낸다: 다시 쓰는 작업공간 창에 남지 않는다.
fn exit_take_over(why: &str, rehide: bool) {
    exit_take_over_to(why, rehide, true);
}

fn exit_take_over_to(why: &str, rehide: bool, back_to_view: bool) {
    let Some((o, take)) = with_ui(|u| u.overlay.as_mut().and_then(|o| o.take.take().map(|t| (o.clone(), t)))) else { return };
    // 빛 판에 맞춘 시계를 끈다(판이 창에서 떨어지면 그 시계는 더 울리지 않을 수 있다). 다시 켜는 것은 `fx_retarget`이 한다
    fx_clock_stop();
    o.fx.borrow_mut().held_geo = None;
    remove_take_over_glow(&take);
    // SAFETY: 표준 NSWindow·NSNotificationCenter 메시지, 메인 스레드.
    unsafe {
        let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
        let c = controller();
        let _: () = msg_send![&*center, removeObserver: &*c, name: std::ptr::null::<NSString>(), object: &*take.window];
        let was_key: Bool = msg_send![&*take.window, isKeyWindow];
        let _: () = msg_send![&*take.window, removeChildWindow: &*o.bar.win];
        if rehide {
            hidden_ws::take_over_end(Retained::as_ptr(&take.window) as *mut AnyObject);
        }
        if !back_to_view {
            let _: () = msg_send![&*o.bar.win, orderOut: std::ptr::null::<AnyObject>()];
            crate::overlaylog::line(&format!("take-over ended ({why})"));
            return;
        }
        let _: () = msg_send![&*o.win, addChildWindow: &*o.bar.win, ordered: 1isize];
        let _: () = msg_send![&*o.bar.win, orderFront: std::ptr::null::<AnyObject>()];
        let _: () = msg_send![&*o.win, setIgnoresMouseEvents: false];
        let _: () = msg_send![&*o.win, setAlphaValue: 1.0f64];
        // 사용자가 조작하던 창이 키 창이었으면 키 입력을 덮는 화면으로(Esc를 받는다)
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let active: Bool = msg_send![app, isActive];
        if active.as_bool() && (was_key.as_bool() || !rehide) {
            let _: () = msg_send![&*o.win, makeKeyWindow];
        }
    }
    // 보기 전용 화면으로 돌아왔다: 막대의 닫기는 오른쪽 위 닫기 단추에 자리를 넘기고, 효과는 덮는 화면에 다시 그린다
    // (지금 상태의 모양으로 옮겨 간다. 돌려주기로 새 상태를 기다리는 동안은 사용자 모양이다)
    bar_refresh();
    fx_retarget();
    crate::overlaylog::line(&format!("take-over ended ({why})"));
    tabripple_core::trace::log(format!("agent-ui: take-over ended ({why})"));
}

/// 직접 조작 창 `window`의 창 틀 뷰(콘텐츠 뷰의 부모)에, 콘텐츠 뷰 바로 위로 가장자리 빛 판을 얹는다: 누름을 받지 않는 판(`PassView`)에
/// 덮는 화면과 같은 효과 층(`overlay_fx::Gpu::make_layer`)을 얹는다. 크로미움의 탭 줄·페이지 위, 신호등 단추(제목 막대 뷰) 밑이다.
/// 창 안의 뷰라서 따로 창을 띄우는 것과 달리 창의 자리·크기·Space·숨김을 그대로 따르고, 그 창의 자식 창(권한 말풍선, 선택 목록)과
/// 팝업 창·조종권 막대를 가리지 않는다. 창 틀 뷰가 없으면 (None, None), Metal을 쓸 수 없으면 판도 얹지 않는다(빛 없이 직접 조작한다).
fn install_take_over_glow(window: &AnyObject) -> (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) {
    let gpu = match crate::overlay_fx::Gpu::shared() {
        Ok(g) => g,
        Err(e) => {
            tabripple_core::trace::log(format!("agent-ui: no edge glow on the take-over window: {e}"));
            return (None, None);
        }
    };
    // SAFETY: 표준 NSWindow·NSView 조회, 메인 스레드.
    let (content, frame_view): (*mut AnyObject, *mut AnyObject) = unsafe {
        let content: *mut AnyObject = msg_send![window, contentView];
        (content, if content.is_null() { std::ptr::null_mut() } else { msg_send![content, superview] })
    };
    if frame_view.is_null() {
        tabripple_core::trace::log("agent-ui: the take-over window has no frame view; no edge glow");
        return (None, None);
    }
    // SAFETY: 표준 NSView·CALayer 생성과 설정, 메인 스레드. setLayer: 다음 setWantsLayer:면 그 층을 직접 쓰는 뷰가 된다.
    unsafe {
        let bounds: NSRect = msg_send![frame_view, bounds];
        let view = PassView::new(bounds);
        let layer = gpu.make_layer();
        let _: () = msg_send![&*view, setLayer: &*layer];
        let _: () = msg_send![&*view, setWantsLayer: true];
        // 창 틀 뷰와 함께 커진다(크기 알림 사이에도 늘어난 판이 창 밖으로 나가지 않게). 그릴 크기는 `place_take_over_glow`가 맞춘다
        let _: () = msg_send![&*view, setAutoresizingMask: 18usize];
        let _: () = msg_send![&*view, setAccessibilityElement: false];
        // NSWindowAbove: 콘텐츠 뷰 바로 위
        let _: () = msg_send![frame_view, addSubview: &*view, positioned: 1isize, relativeTo: content];
        (Some(view), Some(layer))
    }
}

/// 빛 판이 창 틀 뷰에서 콘텐츠 뷰 바로 위에 있는가(`subviews`에서 콘텐츠 뷰의 바로 다음). 판이나 콘텐츠 뷰가 목록에 없으면 false.
fn glow_right_above_content(subviews: &[usize], content: usize, glow: usize) -> bool {
    match (subviews.iter().position(|v| *v == content), subviews.iter().position(|v| *v == glow)) {
        (Some(c), Some(g)) => g == c + 1,
        _ => false,
    }
}

/// 직접 조작 중이면 빛 판을 작업공간 창에 맞춘다: 창 틀 뷰의 크기, 그 창의 배율·모서리, 효과를 놓을 자리(`held_geometry`)를 맞추고 곧 한 장 다시 그린다.
/// 크로미움이 창 틀 뷰에 뷰를 새로 얹었거나 콘텐츠 뷰를 바꿨으면 판을 다시 콘텐츠 뷰 바로 위로 옮긴다.
fn place_take_over_glow() {
    let Some((take, fx)) = with_ui(|u| u.overlay.as_ref().and_then(|o| o.take.clone().map(|t| (t, o.fx.clone())))) else { return };
    let (Some(view), Some(layer)) = (take.glow.as_ref(), take.glow_layer.as_ref()) else { return };
    // SAFETY: 표준 NSWindow·NSView·CALayer 메시지, 메인 스레드.
    let (bounds, scale) = unsafe {
        let content: *mut AnyObject = msg_send![&*take.window, contentView];
        let frame_view: *mut AnyObject = if content.is_null() { std::ptr::null_mut() } else { msg_send![content, superview] };
        if frame_view.is_null() {
            return;
        }
        let subs: Retained<AnyObject> = msg_send![frame_view, subviews];
        let n: usize = msg_send![&*subs, count];
        let list: Vec<usize> = (0..n).map(|i| {
            let v: *mut AnyObject = msg_send![&*subs, objectAtIndex: i];
            v as usize
        }).collect();
        if !glow_right_above_content(&list, content as usize, Retained::as_ptr(view) as usize) {
            let _: () = msg_send![frame_view, addSubview: &**view, positioned: 1isize, relativeTo: content];
            tabripple_core::trace::log("agent-ui: the take-over edge glow was put back right above the page");
        }
        let bounds: NSRect = msg_send![frame_view, bounds];
        let scale: f64 = msg_send![&*take.window, backingScaleFactor];
        let _: () = msg_send![&**view, setFrame: bounds];
        (bounds, scale)
    };
    without_actions(|| unsafe {
        let _: () = msg_send![&**layer, setFrame: rect(0.0, 0.0, bounds.size.width, bounds.size.height)];
        // 효과는 창의 기기 픽셀로 그린다(점 격자가 또렷하게)
        let _: () = msg_send![&**layer, setContentsScale: scale];
    });
    fx.borrow_mut().held_geo = Some(held_geometry(bounds.size.width, bounds.size.height, window_corner_radius(&take.window), scale));
    fx_redraw_soon(0.0);
}

/// 빛 판을 작업공간 창에서 떼어 낸다. 판이 그 창에 붙어 있을 때만 떼므로, 창이 닫히는 중이거나 이미 떨어졌어도 된다. 판의 마지막 장은 판과 함께 사라진다.
fn remove_take_over_glow(take: &TakeOver) {
    let Some(view) = take.glow.as_ref() else { return };
    // SAFETY: 표준 NSView 메시지, 메인 스레드.
    unsafe {
        let sup: *mut AnyObject = msg_send![&**view, superview];
        if !sup.is_null() {
            let _: () = msg_send![&**view, removeFromSuperview];
        }
    }
}

/// 사용자가 직접 조작하던 작업공간 창을 빨간 닫기 단추·최소화·창 닫기 명령으로 닫았다(`hidden_ws`가 이미 다시 숨겼다): 직접 조작을 끝내고 덮는 화면도 닫는다.
pub fn window_hidden(w: *mut AnyObject) {
    if !is_take_over_window(w) {
        return;
    }
    exit_take_over_to("the user closed or minimized the take-over window", true, false);
    close_overlay(true, "the user closed the take-over window");
}

/// 직접 조작하던 작업공간 창이 정말 닫혔다(마지막 탭을 닫았다): 직접 조작을 끝낸다. 덮는 화면은 남아 상태에 따라 다른 탭의 창을 띄우거나 기다린다.
pub fn taken_over_window_closed(w: *mut AnyObject) {
    if !is_take_over_window(w) {
        return;
    }
    exit_take_over("the take-over window closed", false);
    // 창을 닫는 호출 안이다: 상태 맞추기(다른 창을 띄울 수 있다)는 그 뒤에 한다
    schedule(sel!(overlaySyncLater:), 0.1);
}

fn is_take_over_window(w: *mut AnyObject) -> bool {
    !w.is_null() && UI.with(|u| u.try_borrow().map(|u| u.overlay.as_ref().and_then(|o| o.take.as_ref()).is_some_and(|t| Retained::as_ptr(&t.window) as *mut AnyObject == w)).unwrap_or(false))
}

/// 덮는 화면을 닫는다. `restore_focus`면(사용자가 닫았다) 덮는 화면이 키 창이었을 때 키 입력을 그 사용자 창으로 돌려준다.
fn close_overlay(restore_focus: bool, why: &str) {
    // 직접 조작 중이면 먼저 끝낸다: 작업공간 창을 다시 숨기고 원래 자리로
    let took_key = with_ui(|u| u.overlay.as_ref().and_then(|o| o.take.as_ref().map(|t| t.window.clone())))
        .is_some_and(|w| unsafe {
            let k: Bool = msg_send![&*w, isKeyWindow];
            k.as_bool()
        });
    exit_take_over_to(why, true, false);
    let Some(o) = with_ui(|u| u.overlay.take()) else { return };
    // 직접 조작 중에 보인 팝업을 다시 숨긴다: 직접 조작 창이 먼저 닫혀(마지막 탭을 닫았다) 위에서 숨기지 못했어도 작업공간으로 찾는다
    for id in with_ui(|u| popups_to_hide(&mut u.popup_ws, &o.ws_id, false)) {
        hidden_ws::hide_popups_of(&id);
    }
    cancel(sel!(overlayTick:));
    cancel(sel!(barSettle:));
    cancel(sel!(fxRedraw:));
    fx_clock_stop();
    // SAFETY: 표준 AppKit·NSNotificationCenter 메시지, 메인 스레드.
    unsafe {
        let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
        let c = controller();
        let _: () = msg_send![&*center, removeObserver: &*c, name: std::ptr::null::<NSString>(), object: &*o.parent];
        let _: () = msg_send![&*center, removeObserver: &*c, name: std::ptr::null::<NSString>(), object: &*o.bar.win];
        let _: () = msg_send![&*center, removeObserver: &*c, name: std::ptr::null::<NSString>(), object: &*o.win];
        let was_key: Bool = msg_send![&*o.win, isKeyWindow];
        let was_key = Bool::new(was_key.as_bool() || took_key);
        let _: () = msg_send![&*o.win, removeChildWindow: &*o.bar.win];
        let _: () = msg_send![&*o.bar.win, orderOut: std::ptr::null::<AnyObject>()];
        let _: () = msg_send![&*o.parent, removeChildWindow: &*o.win];
        let _: () = msg_send![&*o.win, orderOut: std::ptr::null::<AnyObject>()];
        let visible: Bool = msg_send![&*o.parent, isVisible];
        let refocus = restore_focus && was_key.as_bool() && visible.as_bool();
        if refocus {
            let _: () = msg_send![&*o.parent, makeKeyWindow];
        }
        let back: Bool = msg_send![&*o.parent, isKeyWindow];
        tabripple_core::trace::log(format!("agent-ui: overlay was key {}; the covered window is key {}", was_key.as_bool(), back.as_bool()));
    }
    // 덮는 화면의 화면 받기: 다른 창의 미리보기가 같은 작업공간을 함께 쓰고 있으면 그 미리보기의 것으로 넘기고, 아니면 멈춘다
    let (handed, stopped) = with_ui(|u| {
        let s = u.overlay_stream.take();
        let shared = s.as_ref().is_some_and(|s| u.preview.is_some() && u.preview_ws.as_deref() == Some(s.ws.as_str()));
        if shared {
            let old = std::mem::replace(&mut u.stream, s);
            (true, old)
        } else {
            (false, s)
        }
    });
    log_stopped(stopped);
    if handed {
        tabripple_core::trace::log("agent-ui: the open preview keeps the overlay's screen stream");
    }
    // 넘겨받은 미리보기는 보이므로 멈춰 두었던 화면 받기를 다시 켠다
    sync_stream_pause();
    // 그 창의 메서드(닫기 단추, 키 처리) 안에서 닫았을 수 있다: 창은 잠시 뒤에 놓는다
    RETIRED.with(|r| r.borrow_mut().push(o));
    schedule(sel!(releaseRetired:), 0.5);
    prune_stand_ins();
    crate::overlaylog::line(&format!("closed ({why})"));
    tabripple_core::trace::log(format!("agent-ui: overlay closed ({why})"));
}

// ---- 키: Esc와 단축키 ----

/// 덮는 화면(또는 그 밑의 창)에 키 입력이 있을 때 눌린 키를 어떻게 할지(`overlay_key`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayKey {
    /// 덮는 화면을 닫는다(Esc, Cmd-W, Cmd-Shift-W, Cmd-.).
    Close,
    /// 그대로 보낸다: 숨은 페이지와 상관없는 앱 단위 단축키(끝내기, 가리기, 창 순환, 새 창).
    Pass,
    /// 삼킨다: 덮은 창의 탭·페이지에 걸리는 단축키(새로고침, 주소창, 탭 고르기·닫기·열기, 확대, 인쇄, 찾기, 개발자 도구 …).
    Swallow,
    /// Cmd·Control이 없는 보통 키: 키 창에 보낸다(덮는 화면은 삼키고 경고음도 내지 않는다).
    Plain,
}

const FLAG_SHIFT: usize = 1 << 17;
const FLAG_CONTROL: usize = 1 << 18;
const FLAG_OPTION: usize = 1 << 19;
const FLAG_COMMAND: usize = 1 << 20;
const KEY_ESCAPE: u16 = 53;

/// 덮는 화면이 키를 받을 때의 규칙. `key`는 수정 키를 뺀 글자(소문자), `code`는 가상 키 번호, `flags`는 `NSEventModifierFlags`.
/// 덮는 화면이 키 창이면 메뉴의 단축키는 응답 체인을 타고 주 창(덮은 사용자 창)에 내려간다: Cmd-W가 보이지 않는 탭을 닫고, Cmd-R·Cmd-L·Cmd-숫자·Cmd-[ ]도
/// 보이지 않는 페이지에 걸린다. 그래서 앱 단위 단축키만 보내고 나머지 Cmd·Control 조합은 삼킨다. 닫기에 해당하는 것은 덮는 화면을 닫는다.
fn overlay_key(key: &str, code: u16, flags: usize) -> OverlayKey {
    let (cmd, ctrl, opt, shift) = (flags & FLAG_COMMAND != 0, flags & FLAG_CONTROL != 0, flags & FLAG_OPTION != 0, flags & FLAG_SHIFT != 0);
    if code == KEY_ESCAPE {
        return OverlayKey::Close;
    }
    if !cmd && !ctrl {
        return OverlayKey::Plain;
    }
    if !cmd {
        // Control만: ⌃⇥(다음 탭) 같은 탭 단축키
        return OverlayKey::Swallow;
    }
    match key {
        "w" | "." if !ctrl => OverlayKey::Close,
        // 끝내기, 가리기·다른 앱 가리기, 창 순환. Cmd-Shift-H는 기록 > 홈(덮인 탭이 이동한다)이라 보내지 않는다
        "h" if !ctrl && !shift => OverlayKey::Pass,
        "q" | "`" | "~" if !ctrl => OverlayKey::Pass,
        // 새 창·새 시크릿 창: 숨은 페이지에 걸리지 않고 앞에 새 창이 열린다
        "n" if !ctrl && !opt => OverlayKey::Pass,
        _ => OverlayKey::Swallow,
    }
}

/// 이 키 이벤트의 수정 키를 뺀 글자(소문자). 한글 같은 입력기에서 라틴 글자가 아니면 가상 키 번호로 단축키 글자를 정한다.
fn key_of_event(event: &AnyObject) -> (String, u16, usize) {
    // SAFETY: 표준 NSEvent 조회(키 이벤트에만 부른다).
    let (chars, code, flags): (Option<Retained<NSString>>, u16, usize) = unsafe { (msg_send![event, charactersIgnoringModifiers], msg_send![event, keyCode], msg_send![event, modifierFlags]) };
    let text = chars.map(|c| c.to_string().to_lowercase()).unwrap_or_default();
    let key = if !text.is_empty() && text.is_ascii() { text } else { ansi_key(code).to_string() };
    (key, code, flags)
}

/// 미국식 배열의 가상 키 번호가 가리키는 글자(덮는 화면이 다루는 것만).
fn ansi_key(code: u16) -> &'static str {
    match code {
        13 => "w",
        12 => "q",
        4 => "h",
        45 => "n",
        47 => ".",
        50 => "`",
        _ => "",
    }
}

fn overlay_key_of_event(event: &AnyObject) -> OverlayKey {
    let (key, code, flags) = key_of_event(event);
    overlay_key(&key, code, flags)
}

/// 사용자가 메뉴(마우스)로 고른 탭 닫기·창 닫기가 덮는 화면이 덮은 창 `w`에 내려왔다(`frozen_cmd`): 그 창의 보이지 않는 탭·창 대신 덮는 화면을 닫는다.
/// 덮는 화면이 그 창을 덮고 있지 않으면 false(명령은 평소대로).
pub fn close_overlay_on(w: *mut AnyObject) -> bool {
    // 덮은 창에 내려온 명령만 받는다: 다른 창(다른 사용자 창, 직접 조작 중인 작업공간 창)의 탭·창 닫기는 그 창의 것이다
    if !is_covered(w) {
        return false;
    }
    close_overlay(true, "close command on the covered window");
    true
}

fn install_key_monitor() {
    if with_ui(|u| std::mem::replace(&mut u.monitor_installed, true)) {
        return;
    }
    install_mouse_monitor();
    // keyDown(1 << 10)을 보되 그대로 통과시킨다: 사용자의 입력은 건드리지 않는다. 덮는 화면이나 그 밑의 창에 키 입력이 있을 때만
    // Esc·닫기 단축키는 덮는 화면을 닫고, 숨은 페이지에 걸릴 단축키는 삼킨다(`overlay_key`). 다른 창에서 누른 키는 그 창의 것이다
    let block = block2::RcBlock::new(|event: *mut AnyObject| -> *mut AnyObject {
        if event.is_null() {
            return event;
        }
        let (overlay, open) = UI.with(|u| u.try_borrow().map(|u| (u.overlay.as_ref().filter(|o| o.take.is_none()).map(|o| (o.win.clone(), o.parent.clone())), u.open_window.is_some())).unwrap_or((None, false)));
        // 덮는 화면이나 덮은 창에서 온 키만 본다(직접 조작 중이면 덮는 화면은 비켜 있고 키는 작업공간 창의 것이다). 시트·다른 창의 키는 그 창의 것이다
        // SAFETY: 표준 NSEvent·NSWindow 조회.
        let from: *mut AnyObject = unsafe { msg_send![event, window] };
        let focus = overlay.as_ref().filter(|(w, p)| from == Retained::as_ptr(w) as *mut AnyObject || from == Retained::as_ptr(p) as *mut AnyObject).and_then(|(w, p)| unsafe {
            let a: Bool = msg_send![&**w, isKeyWindow];
            let b: Bool = msg_send![&**p, isKeyWindow];
            (a.as_bool() || b.as_bool()).then_some((a.as_bool(), w.clone()))
        });
        let action = overlay_key_of_event(unsafe { &*event });
        match (focus, action) {
            (Some(_), OverlayKey::Close) => {
                let code: u16 = unsafe { msg_send![event, keyCode] };
                close_overlay(true, if code == KEY_ESCAPE { "escape" } else { "key equivalent" });
                return std::ptr::null_mut();
            }
            (Some(_), OverlayKey::Swallow) => {
                let (key, _, flags) = key_of_event(unsafe { &*event });
                tabripple_core::trace::log(format!("agent-ui: key equivalent {key:?} (flags {:#x}) swallowed while the overlay has the keyboard", flags & (FLAG_SHIFT | FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND)));
                return std::ptr::null_mut();
            }
            // 덮은 창이 키 창이다(덮는 화면으로 옮기기 전): 보통 키가 숨은 페이지에 들어가지 않게 삼키고 덮는 화면을 키 창으로
            (Some((false, win)), OverlayKey::Plain) => {
                unsafe {
                    let _: () = msg_send![&*win, makeKeyWindow];
                }
                return std::ptr::null_mut();
            }
            (None, OverlayKey::Close) if open => {
                let code: u16 = unsafe { msg_send![event, keyCode] };
                if code == KEY_ESCAPE {
                    close_ui(true);
                }
            }
            _ => {}
        }
        event
    });
    unsafe {
        let _: *mut AnyObject = msg_send![class!(NSEvent), addLocalMonitorForEventsMatchingMask: (1u64 << 10), handler: &*block];
    }
    std::mem::forget(block);
}

/// 시험·진단용: 펼쳐진 패널의 개수(목록, 미리보기).
pub fn open_state() -> (bool, bool) {
    with_ui(|u| (u.list.is_some(), u.preview.is_some()))
}

wrap_task! {
    struct PostError {
        text: String,
    }

    impl Task {
        fn execute(&self) {
            show_error(&self.text);
        }
    }
}

/// 작업공간을 끝내지 못했다는 알림을 UI 스레드로 보낸다.
pub fn post_error(text: String) {
    let mut task = PostError::new(text);
    post_task(ThreadId::UI, Some(&mut task));
}

/// 화면 좌표(AppKit: 왼쪽 아래 원점)를 CGWindow·가상 디스플레이가 쓰는 왼쪽 위 원점 좌표로 바꾼다: (x, y, w, h).
fn cg_rect(r: NSRect) -> (i64, i64, i64, i64) {
    // SAFETY: 첫 화면(주 화면)의 높이를 읽는다.
    let primary_h: f64 = unsafe {
        let screens: Retained<AnyObject> = msg_send![class!(NSScreen), screens];
        let first: Option<Retained<AnyObject>> = msg_send![&*screens, firstObject];
        match first {
            Some(s) => {
                let f: NSRect = msg_send![&*s, frame];
                f.size.height
            }
            None => 0.0,
        }
    };
    (r.origin.x.round() as i64, (primary_h - r.origin.y - r.size.height).round() as i64, r.size.width.round() as i64, r.size.height.round() as i64)
}

/// 시험이 마우스를 둘 자리를 알 수 있게 진단 로그에 남긴다.
fn log_rect(what: &str, r: NSRect) {
    let (x, y, w, h) = cg_rect(r);
    tabripple_core::trace::log(format!("agent-ui: {what} rect {x} {y} {w} {h}"));
}

// ---- 마우스 이동 이벤트로 위치를 계산하는 길 ----
//
// 트래킹 영역(`HoverView`)은 실제 마우스가 윈도우서버의 추적으로 알려 주는 알림이다. 같은 일을 마우스 이동 이벤트(mouseMoved)의 위치로도 한다:
// 이벤트가 오는 길이 달라도(합성 입력, 앱이 뒤에 있을 때의 일부 경우) 같은 상태로 모이게 하려는 것이다. 두 길 모두 `hover_change`가 받는다.

fn contains(r: NSRect, p: NSPoint, slop: f64) -> bool {
    p.x >= r.origin.x - slop && p.x <= r.origin.x + r.size.width + slop && p.y >= r.origin.y - slop && p.y <= r.origin.y + r.size.height + slop
}

/// 화면 좌표 `p`에 마우스가 있다: 표시기·미리보기·목록·행 가운데 어디에 걸치는지 계산해 들어오고 나간 곳을 알린다.
fn pointer_at(p: NSPoint) {
    let mut now: Vec<(isize, isize)> = Vec::new();
    // 덮는 화면이 덮은 창의 표시기는 빼고 본다(그 위의 포인터는 덮는 화면 위에 있다)
    let windows: Vec<Retained<AnyObject>> = with_ui(|u| {
        let covered = u.overlay.as_ref().map(|o| Retained::as_ptr(&o.parent));
        u.indicators.iter().filter(|i| Some(Retained::as_ptr(&i.window)) != covered).map(|i| i.window.clone()).collect()
    });
    for w in &windows {
        if indicator_screen_rect(w).is_some_and(|r| contains(r, p, 1.0)) && indicator_on_top(Retained::as_ptr(w), p) {
            now.push((ROLE_INDICATOR, 0));
        }
    }
    let (list, preview) = with_ui(|u| (u.list.as_ref().map(|l| l.win.clone()), u.preview.as_ref().map(|l| l.win.clone())));
    if let Some(l) = list {
        let f: NSRect = unsafe { msg_send![&*l, frame] };
        if contains(f, p, 1.0) {
            now.push((ROLE_LIST, 0));
            // NSScrollView가 잘라 낸 행과 스크롤 막대까지 실제 누름 판정과 같게 본다.
            unsafe {
                let content: Retained<NSView> = msg_send![&*l, contentView];
                let local: NSPoint = msg_send![&*l, convertPointFromScreen: p];
                let mut hit: *mut AnyObject = msg_send![&*content, hitTest: local];
                while let Some(view) = hit.as_ref() {
                    if let Some(row) = view.downcast_ref::<HoverView>() {
                        if row.ivars().role.get() == ROLE_ROW {
                            now.push((ROLE_ROW, row.ivars().index.get()));
                        }
                        break;
                    }
                    hit = msg_send![view, superview];
                }
            }
        }
    }
    if let Some(pv) = preview {
        let f: NSRect = unsafe { msg_send![&*pv, frame] };
        if contains(f, p, 1.0) {
            now.push((ROLE_PREVIEW, 0));
        }
    }
    let before: Vec<(isize, isize)> = with_ui(|u| u.inside.clone());
    for id in before.iter().filter(|id| !now.contains(id)) {
        hover_change(id.0, id.1, false, None);
    }
    for id in now.iter().filter(|id| !before.contains(id)) {
        hover_change(id.0, id.1, true, None);
    }
}

thread_local! {
    static MOVES: Cell<u64> = const { Cell::new(0) };
}

fn install_mouse_monitor() {
    // mouseMoved(1 << 5), leftMouseDragged(1 << 6): 이벤트는 그대로 통과시킨다
    let block = block2::RcBlock::new(|event: *mut AnyObject| -> *mut AnyObject {
        if !event.is_null() {
            // SAFETY: 이벤트의 창과 창 안 좌표를 화면 좌표로 바꾼다.
            unsafe {
                let win: *mut AnyObject = msg_send![event, window];
                if !win.is_null() {
                    let p: NSPoint = msg_send![event, locationInWindow];
                    let sp: NSPoint = msg_send![win, convertPointToScreen: p];
                    MOVES.with(|m| {
                        m.set(m.get() + 1);
                        if m.get() <= 120 || m.get() % 50 == 0 {
                            let wn: *const AnyObject = win;
                            tabripple_core::trace::log(format!("agent-ui: mouse moved #{} to screen ({:.0}, {:.0}) in window {:p}", m.get(), sp.x, sp.y, wn));
                        }
                    });
                    pointer_at(sp);
                }
            }
        }
        event
    });
    unsafe {
        let _: *mut AnyObject = msg_send![class!(NSEvent), addLocalMonitorForEventsMatchingMask: ((1u64 << 5) | (1u64 << 6)), handler: &*block];
    }
    std::mem::forget(block);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::TabOwner::{Closing, Unknown, User, Workspace};

    fn ws(id: &str) -> crate::handler::TabOwner {
        Workspace(id.to_string())
    }

    #[test]
    fn an_ended_workspace_window_with_a_personal_tab_becomes_a_user_window_even_beside_another_workspace_tab() {
        let live = vec!["B".to_string()];
        // 결함이던 경우: 사용자 탭과 다른 작업공간(B)의 탭이 함께 남았다. 숨긴 채 두면 사용자 탭을 다시 볼 길이 없다
        assert_eq!(decide_ended_window("A", &[User, ws("B")], &live, false), EndedWindow::Release);
        assert_eq!(decide_ended_window("A", &[User], &live, false), EndedWindow::Release);
    }

    #[test]
    fn an_ended_workspace_window_holding_only_one_other_workspace_s_tabs_passes_to_it() {
        let live = vec!["B".to_string(), "C".to_string()];
        assert_eq!(decide_ended_window("A", &[ws("B"), ws("B")], &live, false), EndedWindow::Reown("B".into()));
        // 여러 작업공간이 섞였으면 어느 작업공간의 창도 아니다: 사용자 창
        assert_eq!(decide_ended_window("A", &[ws("B"), ws("C")], &live, false), EndedWindow::Release);
        // 탭이 없으면 창은 스스로 닫힌다
        assert_eq!(decide_ended_window("A", &[], &live, false), EndedWindow::Leave);
    }

    #[test]
    fn full_screen_notifications_track_the_transition() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(700);
        assert_eq!(fs_note("NSWindowWillEnterFullScreenNotification"), FsNote::WillEnter);
        assert_eq!(fs_note("NSWindowDidEnterFullScreenNotification"), FsNote::DidEnter);
        assert_eq!(fs_note("NSWindowWillExitFullScreenNotification"), FsNote::WillExit);
        assert_eq!(fs_note("NSWindowDidExitFullScreenNotification"), FsNote::DidExit);
        assert_eq!(fs_note("NSWindowDidResizeNotification"), FsNote::Other);
        // 들어가거나 나오기 시작하면 그때부터 전환 중이고, 끝나면 전환이 아니다. 크기 바뀜 등은 전환 상태를 바꾸지 않는다
        assert_eq!(fs_since_after(FsNote::WillEnter, None, t0), Some(t0));
        assert_eq!(fs_since_after(FsNote::Other, Some(t0), t1), Some(t0));
        assert_eq!(fs_since_after(FsNote::DidEnter, Some(t0), t1), None);
        assert_eq!(fs_since_after(FsNote::WillExit, None, t1), Some(t1));
        assert_eq!(fs_since_after(FsNote::DidExit, Some(t1), t1), None);
        assert_eq!(fs_since_after(FsNote::Other, None, t1), None);
    }

    #[test]
    fn the_indicator_hides_in_full_screen_and_during_the_transitions() {
        // 보통 창: 작업공간이 있으면 보인다
        assert!(!fullscreen_hides(false, None));
        assert!(indicator_shows(1, false));
        let mut snap = UiSnapshot { running_total: 2, ..Default::default() };
        assert_eq!(indicator_count(&snap), 2);
        assert!(indicator_shows(indicator_count(&snap), false));
        assert!(!indicator_shows(indicator_count(&snap), true));
        assert_eq!(indicator_tip(0, 2, 0, 0), t::indicator_running(0, 2));
        snap.workspaces.push(summary(Control::Agent, 1));
        assert_eq!(indicator_count(&snap), 1, "when present, count workspaces, not commands");
        assert!(!indicator_shows(indicator_count(&UiSnapshot::default()), false));
        // 전체 화면(영상 전체 화면도 창 전체 화면이다): 작업공간이 있어도 숨긴다
        assert!(fullscreen_hides(true, None));
        assert!(!indicator_shows(1, true));
        assert!(!indicator_shows(3, fullscreen_hides(true, None)));
        // 들어가기 시작했지만 아직 비트가 서지 않았다, 나오는 중이다: 숨긴다
        assert!(fullscreen_hides(false, Some(0.0)));
        assert!(fullscreen_hides(false, Some(FS_TRANSITION_MAX - 0.01)));
        // 전환이 끝났다는 알림이 오지 않았다(들어가지 못했다): 얼마 뒤에는 창 상태대로 다시 보인다
        assert!(!fullscreen_hides(false, Some(FS_TRANSITION_MAX)));
        assert!(fullscreen_hides(true, Some(FS_TRANSITION_MAX + 10.0)));
    }

    #[test]
    fn only_tabbed_user_windows_get_the_indicator_not_popups_that_show_their_title() {
        // 탭 줄이 있는 창: 크로미움이 콘텐츠를 제목 막대 밑까지 넓혀 탭 줄을 그린다(styleMask 0x800f)
        assert!(wants_indicator(true, true, false, false));
        // 결함이던 경우: window.open 팝업(탭 줄 없음, styleMask 0xf, AppKit이 제목을 그린다). accessory를 붙이면 제목이 신호등과 겹쳤다
        assert!(!wants_indicator(true, false, false, false));
        // 제목 막대가 없는 창, 자식 창, 패널
        assert!(!wants_indicator(false, true, false, false));
        assert!(!wants_indicator(true, true, true, false));
        assert!(!wants_indicator(true, true, false, true));
    }

    #[test]
    fn the_indicator_is_a_26pt_circle_with_a_big_number_until_the_number_no_longer_fits() {
        let one = indicator_geometry(1);
        assert_eq!((one.shape.size.width, one.shape.size.height), (26.0, 26.0), "one digit: a 26pt circle, not a small eyeball");
        assert_eq!((one.view_w, one.view_h), (30.0, 30.0), "two points of shadow room on each side");
        assert_eq!((one.shape.origin.x, one.shape.origin.y), (IND_PAD, IND_PAD), "the circle is centred in its view");
        assert!(one.font >= 14.0, "a big number, not a small badge: {}", one.font);
        let two = indicator_geometry(12);
        assert_eq!(two.shape.size.width, IND_D, "two digits still fit inside the circle");
        let three = indicator_geometry(120);
        assert!(three.shape.size.width > IND_D, "three digits widen it into a capsule");
        assert_eq!(three.shape.size.height, IND_D, "the capsule keeps the circle's height");
        assert!(three.shape.size.width >= 3.0 * 0.6 * three.font, "the digits fit inside the capsule");
    }

    #[test]
    fn the_indicator_sits_on_the_tab_row_centre_inside_its_reserved_slot() {
        let size = (30.0, 30.0);
        // 신호등 가운데가 위에서 22pt(탭 줄 44pt): 원도 그 높이 가운데, accessory 자리(오른쪽 42pt)의 가운데
        let slot = rect(1200.0 - 42.0, 800.0 - 28.0, 42.0, 28.0);
        let r = indicator_place(1200.0, 800.0, Some(800.0 - 22.0), Some(slot), size);
        assert_eq!(r.origin.y + r.size.height / 2.0, 800.0 - 22.0, "vertically centred on the tab row, not on the 28pt accessory band");
        assert_eq!(r.origin.x + r.size.width / 2.0, 1200.0 - 21.0, "horizontally centred in the reserved slot");
        // 띠의 가운데(위에서 14pt)였다면 원이 위로 치우친다: 그 값과 다르다
        assert!(r.origin.y + r.size.height / 2.0 < 800.0 - 14.0);
        // 신호등을 모르면(전체 화면) 위에서 22pt, 자리를 모르면 오른쪽 끝에서 6pt 안쪽
        let f = indicator_place(1200.0, 800.0, None, None, size);
        assert_eq!(f.origin.y + 15.0, 800.0 - 22.0);
        assert_eq!(f.origin.x + 30.0, 1200.0 - IND_SIDE);
        // 엉뚱한 값(창 아래쪽의 신호등, 왼쪽 끝의 자리)은 쓰지 않는다
        let g = indicator_place(1200.0, 800.0, Some(100.0), Some(rect(0.0, 772.0, 42.0, 28.0)), size);
        assert_eq!((g.origin.x, g.origin.y), (f.origin.x, f.origin.y));
    }

    #[test]
    fn only_the_circle_takes_clicks_so_the_tab_strip_around_it_stays_usable() {
        let b = rect(0.0, 0.0, 30.0, 30.0);
        assert!(indicator_hit(b, NSPoint { x: 15.0, y: 15.0 }));
        assert!(indicator_hit(b, NSPoint { x: 2.5, y: 15.0 }), "the edge of the circle");
        assert!(!indicator_hit(b, NSPoint { x: 0.5, y: 0.5 }), "the corner of the view is outside the circle");
        assert!(!indicator_hit(b, NSPoint { x: 15.0, y: 29.9 }), "just outside the top of the circle");
        assert!(!indicator_hit(rect(0.0, 0.0, 0.0, 0.0), NSPoint { x: 0.0, y: 0.0 }));
        // 알약(세 자리): 가운데 긴 부분도 받는다
        let wide = rect(0.0, 0.0, 50.0, 30.0);
        assert!(indicator_hit(wide, NSPoint { x: 25.0, y: 4.0 }));
        assert!(!indicator_hit(wide, NSPoint { x: 1.0, y: 1.0 }));
    }

    #[test]
    fn the_ring_keeps_spinning_across_brief_gaps_between_commands() {
        let t0 = Instant::now();
        let hold = IND_RUN_HOLD;
        let mut state = RunHold::Idle;
        assert_eq!(held_running(true, &mut state, t0, hold), (true, None));
        assert_eq!(state, RunHold::Running);
        // 10초 동안 다른 새로고침 없이 오래 실행된 명령이 끝나도, 끝난 시점부터 hold만큼 유지된다
        let end1 = t0 + Duration::from_secs(10);
        assert_eq!(held_running(false, &mut state, end1, hold), (true, Some(hold)));
        assert_eq!(state, RunHold::Holding(end1 + hold));
        // 600ms 뒤에 다른 새로고침이 와도 남은 시간만큼 계속 돈다
        let mid = end1 + Duration::from_millis(600);
        assert_eq!(held_running(false, &mut state, mid, hold), (true, Some(hold - Duration::from_millis(600))));
        // 다음 명령이 시작되면 다시 실행 중 상태가 된다
        let next = end1 + Duration::from_millis(700);
        assert_eq!(held_running(true, &mut state, next, hold), (true, None));
        assert_eq!(state, RunHold::Running);
        // 두 번째 명령이 끝난 뒤 hold가 지나기 직전까지는 돌고, 지나면 멈춘다
        let end2 = next + Duration::from_secs(5);
        assert_eq!(held_running(false, &mut state, end2, hold), (true, Some(hold)));
        assert_eq!(held_running(false, &mut state, end2 + hold - Duration::from_millis(1), hold), (true, Some(Duration::from_millis(1))));
        assert_eq!(held_running(false, &mut state, end2 + hold, hold), (false, None));
        assert_eq!(state, RunHold::Idle);
        // 표시기가 사라지면(`refresh`가 상태를 비운다) 바로 멈춘다
        held_running(true, &mut state, t0, hold);
        state = RunHold::Idle;
        assert_eq!(held_running(false, &mut state, t0, hold), (false, None));
    }

    #[test]
    fn the_comet_fades_in_and_out_without_restarting_and_hides_for_the_needs_you_ring() {
        let s = |running, needs, reduce| RingState { running, needs, reduce };
        assert_eq!(sweep_change(None, s(true, false, false)), SweepChange::FadeIn);
        assert_eq!(sweep_change(None, s(false, false, false)), SweepChange::Keep);
        // 같은 상태로 다시 맞춰도 도는 회전을 끊지 않는다
        assert_eq!(sweep_change(Some(s(true, false, false)), s(true, false, false)), SweepChange::Keep);
        assert_eq!(sweep_change(Some(s(true, false, false)), s(false, false, false)), SweepChange::FadeOut(IND_SWEEP_FADE_OUT));
        // 확인이 필요해지면 연보라 고리가 보이도록 빨리 사라진다
        assert_eq!(sweep_change(Some(s(true, false, false)), s(true, true, false)), SweepChange::FadeOut(IND_SWEEP_FADE_QUICK));
        assert_eq!(sweep_change(Some(s(true, true, false)), s(true, false, false)), SweepChange::FadeIn);
        // 동작 줄이기는 돌지 않는다: 바로 거둔다
        assert_eq!(sweep_change(Some(s(true, false, false)), s(true, false, true)), SweepChange::Stop);
        assert_eq!(sweep_change(Some(s(true, false, true)), s(true, false, false)), SweepChange::FadeIn);
    }

    #[test]
    fn the_rotating_comet_square_covers_circles_and_capsules_at_any_angle() {
        for count in [1, 12, 120, 1200] {
            let g = indicator_geometry(count);
            let side = sweep_side(g.view_w, g.view_h);
            // 돌린 정사각형의 내접원(반지름 side/2)이 뷰의 모서리까지 닿는다
            assert!(side / 2.0 >= g.view_w.hypot(g.view_h) / 2.0, "{count}: {side} for {}x{}", g.view_w, g.view_h);
            assert_eq!(side, side.ceil());
        }
    }

    #[test]
    fn the_overlay_keeps_the_stage_caption_and_control_bar_apart_and_never_negative() {
        let l = overlay_layout(1280.0, 800.0);
        assert!(l.stage_area.origin.y >= l.caption.origin.y + l.caption.size.height, "the stage sits above the caption");
        assert!(l.caption.origin.y >= BAR_BOTTOM + BAR_H, "the caption sits above the control bar: nothing hides the bar");
        assert!(l.stage_area.origin.y + l.stage_area.size.height <= 800.0 - OV_TOP);
        assert!(l.stage_area.size.width > 1200.0 && l.stage_area.size.height > 650.0, "most of the window shows the agent's screen: {:?}", l.stage_area);
        // 오른쪽 위 닫기 단추는 화면 칸 위의 띠에 있다: 페이지를 가리지 않고 창 안에 있다
        let close = close_button_frame(1280.0, 800.0);
        assert!(close.origin.y >= l.stage_area.origin.y + l.stage_area.size.height + 4.0, "{close:?} vs {:?}", l.stage_area);
        assert!(close.origin.x + close.size.width <= 1280.0 - 8.0 && close.origin.y + close.size.height <= 800.0 - 8.0);
        let small = close_button_frame(120.0, 60.0);
        assert!(small.origin.x >= 0.0 && small.origin.y >= 0.0 && small.origin.x + small.size.width <= 120.0, "inside even a tiny window: {small:?}");
        for (w, h) in [(0.0, 0.0), (40.0, 30.0), (200.0, 90.0)] {
            let l = overlay_layout(w, h);
            for r in [l.stage_area, l.caption] {
                assert!(r.size.width >= 0.0 && r.size.height >= 0.0 && r.origin.y >= 0.0, "{w}x{h}: {r:?}");
            }
        }
    }

    fn summary(control: Control, running: u32) -> WorkspaceSummary {
        WorkspaceSummary { name: "리서치".into(), id: "ws-1".into(), tabs: vec![], running, control, activity: None }
    }

    fn user(reason: HandoffReason, message: Option<&str>) -> Control {
        Control::User { reason, message: message.map(String::from) }
    }

    #[test]
    fn the_control_bar_text_and_buttons_follow_who_holds_control() {
        let a = bar_text(&summary(Control::Agent, 2));
        assert_eq!((a.title.as_str(), a.status, a.button, a.stop, a.message.clone()), ("리서치", t::BAR_AGENT, Some(BarAction::TakeOver), true, None));
        // AI가 조종하지만 아무것도 실행하지 않으면 조작하고 있다고 쓰지 않는다
        assert_eq!(bar_text(&summary(Control::Agent, 0)).status, t::OVERLAY_IDLE);
        let took = bar_text(&summary(user(HandoffReason::UserTookOver, None), 0));
        assert_eq!((took.status, took.button, took.stop), (t::BAR_USER, Some(BarAction::Return), true));
        let asked = bar_text(&summary(user(HandoffReason::AgentAsked, Some("  로그인이 필요합니다. 로그인한 뒤 돌려주세요. ")), 0));
        assert_eq!(asked.status, t::BAR_AGENT_ASKED);
        assert_eq!(asked.message.as_deref(), Some("로그인이 필요합니다. 로그인한 뒤 돌려주세요."), "the agent's own words, trimmed, as the extra line");
        assert_eq!(asked.button, Some(BarAction::Return));
        assert_eq!(bar_text(&summary(user(HandoffReason::AgentAsked, Some("   ")), 0)).message, None, "a blank message adds no empty line");
        let perm = bar_text(&summary(user(HandoffReason::Permission("notifications".into()), None), 0));
        assert_eq!((perm.status, perm.button), (t::BAR_PERMISSION, Some(BarAction::Return)));
        let stopped = bar_text(&summary(Control::Stopped, 0));
        assert_eq!((stopped.status, stopped.button, stopped.stop), (t::BAR_STOPPED, None, false), "after Stop there is nothing to take over or stop");
    }

    #[test]
    fn rows_and_the_indicator_say_when_a_workspace_needs_the_user() {
        assert_eq!(row_status(&summary(Control::Agent, 1)), t::ROW_RUNNING);
        assert_eq!(row_status(&summary(Control::Agent, 0)), t::ROW_IDLE);
        assert_eq!(row_status(&summary(user(HandoffReason::AgentAsked, None), 0)), t::ROW_NEEDS_YOU);
        assert_eq!(row_status(&summary(user(HandoffReason::Permission("geolocation".into()), None), 3)), t::ROW_NEEDS_YOU);
        assert_eq!(row_status(&summary(user(HandoffReason::UserTookOver, None), 0)), t::ROW_USER, "the user took it: nothing is asked of them");
        assert_eq!(row_status(&summary(Control::Stopped, 1)), t::ROW_STOPPED);
        assert_eq!(indicator_tip(2, 1, 1, 1), t::indicator_needs_you(2));
        assert_eq!(indicator_tip(2, 1, 0, 0), t::indicator_running(2, 1));
        assert_eq!(indicator_tip(2, 0, 0, 0), t::indicator_idle(2));
        assert!(needs_you(&user(HandoffReason::AgentAsked, None)) && !needs_you(&user(HandoffReason::UserTookOver, None)) && !needs_you(&Control::Agent));
    }

    #[test]
    fn after_the_overlay_closes_the_indicator_still_says_a_workspace_is_held_by_the_user() {
        // 사용자가 조종권을 쥔 채 덮는 화면을 닫았다: AI는 멈춰 있으니 표시기가 그것을 말한다(확인이 필요한 것이 있으면 그것이 먼저)
        assert_eq!(indicator_tip(1, 0, 0, 1), format!("{} · {}", t::indicator_idle(1), t::ROW_USER));
        assert!(indicator_tip(1, 0, 0, 1).ends_with("직접 조작 중"));
        assert_eq!(indicator_tip(2, 0, 1, 2), t::indicator_needs_you(2), "a workspace waiting for the user outranks one the user took");
        assert_eq!(indicator_tip(2, 1, 0, 1), format!("{} · {}", t::indicator_idle(2), t::ROW_USER), "the paused one is named even while another runs");
    }

    fn at(base: Instant, secs: f64) -> Instant {
        base + Duration::from_secs_f64(secs)
    }

    #[test]
    fn a_failed_take_over_is_retried_with_growing_waits_and_reported_only_after_several_tries() {
        let took = user(HandoffReason::UserTookOver, None);
        let t0 = Instant::now();
        assert!(take_retry_due(None, &took, t0), "never failed: try now");
        let r1 = take_failed_again(None, &took, t0);
        assert_eq!(r1.failures, 1);
        assert!(!take_failure_notice(r1.failures), "one failure (the shown tab was closing, the window not mapped yet) is not shown");
        assert!(!take_retry_due(Some(&r1), &took, at(t0, 0.1)));
        assert!(take_retry_due(Some(&r1), &took, at(t0, 0.25)), "the first retry comes quickly");
        let waits: Vec<f64> = (1..=8).map(|n| take_retry_delay(n).as_secs_f64()).collect();
        assert_eq!(waits, vec![0.25, 0.5, 1.0, 2.0, 4.0, 4.0, 4.0, 4.0], "doubling, then capped: it keeps trying");
        let mut r = r1;
        for _ in 0..3 {
            r = take_failed_again(Some(&r), &took, r.last);
        }
        assert_eq!(r.failures, 4);
        assert!(!take_failure_notice(r.failures));
        r = take_failed_again(Some(&r), &took, r.last);
        assert!(take_failure_notice(r.failures), "after five tries the bar says it could not open");
        assert!(take_retry_due(Some(&r), &took, at(r.last, 4.0)), "still recoverable: the next try comes without reopening the overlay");
        // 조종권이 바뀌면(돌려줬다가 다시 가져갔다, AI가 넘겨줬다) 처음부터 센다
        let asked = user(HandoffReason::AgentAsked, None);
        assert!(take_retry_due(Some(&r), &asked, r.last), "a new hand-off is tried at once");
        assert_eq!(take_failed_again(Some(&r), &asked, r.last).failures, 1);
    }

    #[test]
    fn handing_control_back_hides_the_window_before_the_agent_is_told_and_never_reshows_it_from_the_old_state() {
        use TakeMove::*;
        // 조종권이 사용자에게 왔다: 띄운다(다시 해 볼 때가 됐을 때만)
        assert_eq!(take_over_move(true, false, false, true), Enter);
        assert_eq!(take_over_move(true, false, false, false), Stay, "waiting for the next retry");
        assert_eq!(take_over_move(true, true, false, true), Stay, "already shown");
        // 'AI에게 돌려주기'를 눌렀다: 먼저 숨기고(`hand_back`), 에이전트의 새 상태가 오기 전까지 옛 상태(사용자)가 와도 다시 띄우지 않는다
        assert_eq!(take_over_move(true, true, true, true), Exit, "hide first, before the agent hears about it");
        assert_eq!(take_over_move(true, false, true, true), Stay, "the old state must not bring the window back");
        // 에이전트가 받았다: 숨긴 채
        assert_eq!(take_over_move(false, false, false, true), Stay);
        assert_eq!(take_over_move(false, true, false, true), Exit, "control went back some other way: hide");
        // 에이전트가 거절했다(기다림을 거뒀다): 조종권은 아직 사용자에게 있으니 다시 띄운다
        assert_eq!(take_over_move(true, false, false, true), Enter);
    }

    #[test]
    fn only_a_users_own_choice_or_their_gaze_lets_the_taken_over_window_take_the_keyboard() {
        let fresh = Some(Duration::from_millis(300));
        let stale = Some(Duration::from_secs(60));
        // 사용자가 '직접 조작하기'를 눌러 가져간 조종권
        assert!(take_over_makes_key(true, false, fresh, false), "the user just pressed '직접 조작하기'");
        assert!(!take_over_makes_key(true, false, stale, false), "an old click does not authorise a later show");
        assert!(take_over_makes_key(true, false, None, true), "the user is looking at the overlay, the window it covers or the bar");
        // AI가 넘겨주었거나 권한 요청 창이 떴다
        assert!(take_over_makes_key(true, true, None, true), "automatic hand-off while the user looks at the overlay: they get the keyboard");
        assert!(!take_over_makes_key(true, true, None, false), "the AI asked (or a permission prompt) while the user types elsewhere: do not steal focus");
        // 결함이던 경우: 덮는 화면을 열거나 단추를 누른 뒤 5초 안에 AI가 넘겨주면, 사용자가 이미 다른 창에서 입력하고 있어도 키를 빼앗았다
        assert!(!take_over_makes_key(true, true, fresh, false), "a recent click or overlay open does not let an automatic hand-off take the keyboard");
        for automatic in [false, true] {
            assert!(!take_over_makes_key(false, automatic, fresh, true), "never while the app is in the background (and never activate it)");
        }
    }

    #[test]
    fn only_an_agent_request_or_a_permission_prompt_is_an_automatic_hand_off() {
        assert!(automatic_handoff(&user(HandoffReason::AgentAsked, Some("로그인"))));
        assert!(automatic_handoff(&user(HandoffReason::Permission("camera".into()), None)));
        assert!(!automatic_handoff(&user(HandoffReason::UserTookOver, None)), "'직접 조작하기' is the user's own choice");
        assert!(!automatic_handoff(&Control::Agent) && !automatic_handoff(&Control::Stopped));
    }

    #[test]
    fn a_permission_hand_off_reveals_the_tab_that_shows_the_prompt_first() {
        use RevealSource::*;
        assert_eq!(reveal_order(&user(HandoffReason::Permission("camera".into()), None)).first(), Some(&PermissionTab));
        for c in [user(HandoffReason::UserTookOver, None), user(HandoffReason::AgentAsked, Some("로그인")), Control::Agent] {
            let order = reveal_order(&c);
            assert_eq!(order.first(), Some(&ShownTab), "{c:?}: the tab the overlay was showing");
            assert!(!order.contains(&PermissionTab), "{c:?}: an old prompt does not pick the window");
            assert!(order.contains(&FirstTab), "{c:?}: falls back to the workspace's visible tab");
        }
    }

    /// 결함이던 경우: 크로미움 기본 권한 요청 창은 답해도 닫힘이 오지 않아(CEF 156은 처리기가 0을 돌려준 요청에 `OnDismissPermissionPrompt`를 부르지 않는다)
    /// 답한 요청의 기록이 남고, 나중에 직접 조작 창을 띄울 때 옛 요청 창이 뜬 창을 골랐다. 그 기록으로 한 번 띄우면 그 작업공간의 기록을 지운다.
    #[test]
    fn a_prompt_record_is_used_once_by_the_take_over_it_caused() {
        assert!(take_over_uses_up_prompts(&user(HandoffReason::Permission("notifications".into()), None)));
        for c in [user(HandoffReason::UserTookOver, None), user(HandoffReason::AgentAsked, None), Control::Agent, Control::Stopped] {
            assert!(!take_over_uses_up_prompts(&c), "{c:?} does not use the records, so it leaves them for a later hand-off");
        }
        // 기록을 지우는 것은 그 작업공간의 것만, 그때까지 뜬 것만(`forget_prompts_of`)
        let at = Instant::now();
        let rec = |browser: i32| PromptRecord { browser, prompt: 1, target: None, at };
        let mut list = vec![rec(1), rec(2)];
        forget_prompts_of(&mut list, "ws-a", Instant::now(), |r| Some(if r.browser == 1 { "ws-a" } else { "ws-b" }.to_string()));
        assert_eq!(list, vec![rec(2)]);
        // 다른 문서로 이동한 탭(`PermissionNavigation`)의 기록은 그 탭의 것만 지운다
        let mut list = vec![rec(1), rec(2)];
        forget_prompt(&mut list, 2, None);
        assert_eq!(list, vec![rec(1)]);
    }

    /// 시험용 탭 목록: 멈춘 탭은 복사본 "1"을 보여 준다.
    fn tabs(list: &[(&str, bool)]) -> Vec<TabFreeze> {
        list.iter().map(|(id, f)| (id.to_string(), f.then(|| "1".to_string()))).collect()
    }

    fn load(tab: &str) -> Option<(String, String)> {
        Some((tab.to_string(), "1".to_string()))
    }

    #[test]
    fn a_workspace_whose_tabs_are_all_frozen_shows_the_saved_screen_instead_of_nothing() {
        // 결함이던 경우: 탭 둘이 모두 멈춘 작업공간 "demo"는 "보여 줄 화면이 없어요"만 보였다
        assert_eq!(screen_choice(false, true, true, true), Screen::Saved);
        // 저장된 화면을 읽지 못한 멈춘 탭: 빈 상태가 아니라 멈춰 있다는 안내
        assert_eq!(screen_choice(false, true, true, false), Screen::Frozen);
        // 정말 탭이 없다(멈춘 탭도 없다): 빈 상태
        assert_eq!(screen_choice(false, true, false, false), Screen::Empty);
        // 깨운 탭으로 옮겨 가는 중(첫 화면을 기다린다): 불러오는 중으로 지우지 않고 저장된 화면을 그대로
        assert_eq!(screen_choice(false, false, true, true), Screen::Saved);
        assert_eq!(screen_choice(false, false, false, false), Screen::Loading);
        // 진짜 화면이 오면 언제나 그것
        assert_eq!(screen_choice(true, false, true, true), Screen::Live);
        assert_eq!(screen_choice(true, true, false, false), Screen::Live);
    }

    #[test]
    fn the_saved_screen_is_read_off_the_main_thread_once_per_tab_with_the_loading_placeholder_meanwhile() {
        let mut s = SavedScreens::default();
        let demo = tabs(&[("a", true), ("b", true)]);
        // 결함이던 경우: 복사본 파일을 메인 스레드에서 읽고 풀어 AppKit을 100 ms 넘게 멈췄다. 이제 읽기를 맡기고 그동안은 불러오는 중을 보인다
        assert_eq!(s.lookup("demo", &demo), (Saved::Loading, load("a")), "start reading the visible frozen tab");
        assert_eq!(saved_choice(true, &Saved::Loading), Screen::Loading);
        assert_eq!(s.lookup("demo", &demo), (Saved::Loading, None), "already being read: not again");
        s.finished("a", "1", Some(vec![1]));
        assert_eq!(s.lookup("demo", &demo), (Saved::Image(vec![1]), None));
        assert!(s.is_shown("demo"));
        assert_eq!(saved_choice(true, &Saved::Image(vec![1])), Screen::Saved);
        // 진짜 화면이 왔다: 거둔다. 다시 모두 멈추면 읽어 둔 것을 쓴다(다시 읽지 않는다)
        assert!(s.live("demo"));
        assert!(!s.is_shown("demo"));
        assert_eq!(s.lookup("demo", &demo), (Saved::Image(vec![1]), None));
        // 저장된 화면이 없는 멈춘 탭: 멈춰 있다는 안내
        let lone = tabs(&[("c", true)]);
        assert_eq!(s.lookup("lone", &lone).1, load("c"));
        s.finished("c", "1", None);
        assert_eq!(s.lookup("lone", &lone), (Saved::NoImage, None));
        assert_eq!(saved_choice(true, &Saved::NoImage), Screen::Frozen);
        // 멈춘 탭이 없다
        assert_eq!(s.lookup("live", &tabs(&[("d", false)])), (Saved::NotFrozen, None));
        assert_eq!(saved_choice(true, &Saved::NotFrozen), Screen::Empty);
        assert_eq!(saved_choice(false, &Saved::NotFrozen), Screen::Loading);
    }

    #[test]
    fn a_shown_saved_screen_belongs_to_its_tab_and_goes_away_when_that_tab_closes() {
        let mut s = SavedScreens::default();
        let both = tabs(&[("a", true), ("b", true)]);
        s.lookup("demo", &both);
        s.finished("a", "1", Some(vec![1]));
        assert_eq!(s.lookup("demo", &both).0, Saved::Image(vec![1]));
        // 깨우는 중이라 보이는 탭이 더 이상 멈춘 탭이 아니어도 진짜 화면이 올 때까지 그대로
        assert_eq!(s.lookup("demo", &tabs(&[("a", false), ("b", true)])).0, Saved::Image(vec![1]));
        // 결함이던 경우: 저장된 화면을 작업공간 이름으로 적어 두어, 보이던 탭 "a"가 닫히고 "b"가 멈춘 채 남으면 닫힌 탭의 화면이 그대로 남았다
        assert!(s.tabs_changed(&[("demo".to_string(), vec!["b".to_string()])]), "the tab left the workspace: drop its image");
        assert!(!s.is_shown("demo"));
        assert_eq!(s.lookup("demo", &tabs(&[("b", true)])), (Saved::Loading, load("b")), "the remaining frozen tab's own screen is read");
        s.finished("b", "1", Some(vec![2]));
        assert_eq!(s.lookup("demo", &tabs(&[("b", true)])).0, Saved::Image(vec![2]));
        // 고르는 때에도 같다: 상태가 오기 전에 다시 그려도 닫힌 탭의 화면을 보이지 않는다
        let mut s = SavedScreens::default();
        s.lookup("demo", &both);
        s.finished("a", "1", Some(vec![1]));
        s.lookup("demo", &both);
        assert_eq!(s.lookup("demo", &tabs(&[("b", true)])), (Saved::Loading, load("b")));
        // 작업공간이 상태 목록에서 잠깐 빠진 것은 기다린다
        let mut s = SavedScreens::default();
        s.lookup("demo", &both);
        s.finished("a", "1", Some(vec![1]));
        s.lookup("demo", &both);
        assert!(!s.tabs_changed(&[]), "the workspace is missing for a moment: keep");
        assert!(s.is_shown("demo"));
        // 열린 화면이 보이지 않는 작업공간의 것은 거둔다
        s.keep_only(&["other".to_string()]);
        assert!(!s.is_shown("demo"));
    }

    #[test]
    fn saved_screens_are_cached_per_tab_up_to_a_limit_but_a_shown_one_is_kept() {
        let mut s = SavedScreens::default();
        let first = tabs(&[("t0", true)]);
        s.lookup("w0", &first);
        s.finished("t0", "1", Some(vec![0]));
        s.lookup("w0", &first);
        for i in 1..20 {
            s.finished(&format!("t{i}"), "1", Some(vec![i as u8]));
        }
        assert_eq!(s.loaded.len(), SAVED_KEEP);
        assert_eq!(s.lookup("w0", &first).0, Saved::Image(vec![0]), "the image on screen is never evicted");
        // 깨어난 탭의 읽은 것은 버린다(다시 멈추면 새 화면이 저장된다)
        s.lookup("w19", &tabs(&[("t19", false)]));
        assert!(s.loaded.iter().all(|(t, _, _)| t != "t19"));
    }

    /// 결함이던 경우: 사용자가 조종권을 돌려주지 않고 덮는 화면을 닫은 뒤 '종료'를 누르면 작업공간 창이 숨은 채로 남아, 페이지의 이탈 확인 창에 닿을 수 없었다.
    #[test]
    fn ending_a_workspace_the_user_holds_shows_its_window_even_after_the_overlay_was_closed() {
        assert_eq!(end_view(true, false), EndView::Reveal, "overlay closed, control kept: show the take-over view again");
        assert_eq!(end_view(true, true), EndView::Reveal, "already shown: keep it (not closed before the prompt)");
        assert_eq!(end_view(false, true), EndView::CloseOverlay, "the agent's (hidden) workspace: the overlay closes at once");
        assert_eq!(end_view(false, false), EndView::Nothing);
    }

    /// 결함이던 경우: 읽어 둔 저장된 화면을 탭 id로만 적어, 탭이 깨어났다가(그 사이 화면 칸을 다시 그리지 않았다) 다시 멈추면 새 복사본 대신 옛 화면을 보였다.
    #[test]
    fn a_tab_that_woke_and_froze_again_shows_its_new_saved_screen() {
        let frozen = |copy: &str| vec![("a".to_string(), Some(copy.to_string()))];
        let mut s = SavedScreens::default();
        assert_eq!(s.lookup("demo", &frozen("c1")).1, Some(("a".to_string(), "c1".to_string())));
        s.finished("a", "c1", Some(vec![1]));
        assert_eq!(s.lookup("demo", &frozen("c1")).0, Saved::Image(vec![1]));
        // 깨우는 중(복사본 없음): 진짜 화면이 올 때까지 보이던 것을 그대로
        assert_eq!(s.lookup("demo", &[("a".to_string(), None)]).0, Saved::Image(vec![1]));
        // 깨어나 있는 동안 다시 그리지 않은 채 새 복사본으로 다시 멈췄다: 옛 화면을 거두고 새 복사본의 화면을 읽는다
        assert_eq!(s.lookup("demo", &frozen("c2")), (Saved::Loading, Some(("a".to_string(), "c2".to_string()))), "the old copy's screen was shown again");
        assert!(!s.is_shown("demo"));
        assert!(s.loaded.iter().all(|(_, c, _)| c != "c1"), "the old copy's screen is dropped");
        // 늦게 온 옛 복사본의 읽기 결과는 새 복사본의 화면이 되지 않는다
        s.finished("a", "c1", Some(vec![1]));
        assert_eq!(s.lookup("demo", &frozen("c2")), (Saved::Loading, None));
        s.finished("a", "c2", Some(vec![2]));
        assert_eq!(s.lookup("demo", &frozen("c2")).0, Saved::Image(vec![2]));
        // 보이지 않는 동안(덮는 화면을 닫았다) 깨어났다 다시 멈춰도 같다
        s.keep_only(&[]);
        assert_eq!(s.lookup("demo", &frozen("c3")).1, Some(("a".to_string(), "c3".to_string())));
    }

    #[test]
    fn the_saved_screen_comes_from_the_visible_tab_first() {
        assert_eq!(stand_in_tab(&tabs(&[("a", true), ("b", true)])), Some(("a", "1")), "the visible tab (listed first)");
        assert_eq!(stand_in_tab(&tabs(&[("a", false), ("b", true)])), Some(("b", "1")));
        assert_eq!(stand_in_tab(&tabs(&[("a", false)])), None);
        assert_eq!(stand_in_tab(&[]), None);
    }

    #[test]
    fn hovering_never_wakes_a_frozen_tab_but_opening_the_workspace_wakes_its_visible_tab_once() {
        let demo = tabs(&[("a", true), ("b", true)]);
        assert_eq!(tab_to_wake(View::Hover, &demo, &[]), None, "a hover preview only looks: no waking, no network");
        assert_eq!(tab_to_wake(View::Overlay, &demo, &[]), Some("a"), "the click (overlay, take-over) wakes the visible tab");
        assert_eq!(tab_to_wake(View::Overlay, &demo, &["a".to_string()]), None, "once per overlay");
        assert_eq!(tab_to_wake(View::Overlay, &tabs(&[("a", false), ("b", true)]), &[]), None, "the visible tab is live: the screen stream shows it, nothing to wake");
        assert_eq!(tab_to_wake(View::Overlay, &[], &[]), None);
    }

    #[test]
    fn permission_prompts_are_remembered_per_tab_and_bounded() {
        PERMISSION_TABS.with(|p| p.borrow_mut().clear());
        for i in 0..20 {
            permission_prompt_on(i, i as u64, Some(format!("t{i}")));
        }
        permission_prompt_on(19, 100, Some("t19b".into()));
        PERMISSION_TABS.with(|p| {
            let p = p.borrow();
            assert_eq!(p.len(), PERMISSION_KEEP, "only the latest few are kept");
            assert_eq!(p.last().map(|r| (r.browser, r.target.clone())), Some((19, Some("t19b".into()))), "a tab is kept once, with its newest target id");
            assert_eq!(p.iter().filter(|r| r.browser == 19).count(), 1);
        });
        // 답한 요청과 닫힌 탭은 잊는다
        permission_prompt_dismissed(19, 100);
        permission_tab_closed(18);
        PERMISSION_TABS.with(|p| assert!(p.borrow().iter().all(|r| r.browser != 19 && r.browser != 18)));
        PERMISSION_TABS.with(|p| p.borrow_mut().clear());
    }

    #[test]
    fn popups_shown_during_take_over_are_hidden_again_by_workspace_even_after_the_host_window_closed() {
        let mut tracked = Vec::new();
        // 직접 조작을 띄웠다(로그인 팝업이 함께 보인다). 다시 띄워도 한 번만 적는다
        note_popup_ws(&mut tracked, "ws-1");
        note_popup_ws(&mut tracked, "ws-1");
        assert_eq!(tracked, vec!["ws-1".to_string()]);
        // 결함이던 경우: 직접 조작 창의 마지막 탭이 닫혀 직접 조작 창을 잃은 뒤 덮는 화면을 닫으면, 직접 조작 창을 거쳐서만 팝업을 숨겨서 로그인 팝업이 남았다.
        // 덮는 화면을 닫을 때는 직접 조작 창이 있든 없든 적어 둔 작업공간으로 숨긴다
        assert_eq!(popups_to_hide(&mut tracked, "ws-1", false), vec!["ws-1".to_string()]);
        assert!(tracked.is_empty());
        // 적어 둔 것이 없어도 덮는 화면의 작업공간은 숨긴다. 다른 작업공간으로 옮겨 간 뒤라도 옛 작업공간의 것도 숨긴다
        assert_eq!(popups_to_hide(&mut tracked, "ws-2", false), vec!["ws-2".to_string()]);
        note_popup_ws(&mut tracked, "ws-1");
        assert_eq!(popups_to_hide(&mut tracked, "ws-2", false), vec!["ws-1".to_string(), "ws-2".to_string()]);
        // 조종권이 돌아갔다: 그 작업공간만 숨기고 지운다
        note_popup_ws(&mut tracked, "ws-1");
        note_popup_ws(&mut tracked, "ws-3");
        assert_eq!(popups_to_hide(&mut tracked, "ws-1", true), vec!["ws-1".to_string()]);
        assert_eq!(tracked, vec!["ws-3".to_string()]);
    }

    fn prompt(browser: i32, prompt: u64, at: Instant) -> PromptRecord {
        PromptRecord { browser, prompt, target: Some(format!("t{browser}")), at }
    }

    #[test]
    fn a_pending_permission_prompt_is_remembered_until_it_is_answered_its_tab_closes_or_control_returns() {
        // 결함이던 경우: 10분이 지나면 잊어서, 사용자가 나중에 작업공간을 열면 권한 요청 창이 아닌 다른 창이 떴다
        let long_ago = Instant::now().checked_sub(Duration::from_secs(3 * 3600)).unwrap_or_else(Instant::now);
        let mut list = Vec::new();
        note_prompt(&mut list, prompt(1, 10, long_ago));
        note_prompt(&mut list, prompt(2, 20, Instant::now()));
        assert_eq!(prompts_newest_first(&list), vec![(2, Some("t2".into())), (1, Some("t1".into()))], "an hours-old prompt that is still up is still picked");
        // 같은 탭의 옛 요청이 닫혀도 새로 뜬 요청은 남는다
        note_prompt(&mut list, prompt(1, 11, Instant::now()));
        forget_prompt(&mut list, 1, Some(10));
        assert!(list.iter().any(|r| r.browser == 1 && r.prompt == 11));
        // 답했다
        forget_prompt(&mut list, 1, Some(11));
        assert!(list.iter().all(|r| r.browser != 1));
        // 탭이 닫혔다
        forget_prompt(&mut list, 2, None);
        assert!(list.is_empty());
        // 조종권이 에이전트에게 돌아갔다: 그 작업공간의 기록만, 그때까지 뜬 것만 지운다
        let returned_at = Instant::now();
        let owner = |r: &PromptRecord| match r.browser {
            3 | 4 => Some("ws-1".to_string()),
            5 => Some("ws-2".to_string()),
            _ => None,
        };
        note_prompt(&mut list, prompt(3, 30, returned_at));
        note_prompt(&mut list, prompt(5, 50, returned_at));
        note_prompt(&mut list, prompt(6, 60, returned_at));
        note_prompt(&mut list, prompt(4, 40, returned_at + Duration::from_secs(1)));
        forget_prompts_of(&mut list, "ws-1", returned_at, owner);
        let left: Vec<i32> = list.iter().map(|r| r.browser).collect();
        assert_eq!(left, vec![5, 6, 4], "other workspaces, unknown owners and prompts that appeared later stay");
    }

    #[test]
    fn control_returns_when_the_user_held_it_and_the_new_state_does_not() {
        let held = UiSnapshot { workspaces: vec![summary(user(HandoffReason::Permission("camera".into()), None), 0)], ..Default::default() };
        let agent = UiSnapshot { workspaces: vec![summary(Control::Agent, 0)], ..Default::default() };
        let stopped = UiSnapshot { workspaces: vec![summary(Control::Stopped, 0)], ..Default::default() };
        assert_eq!(control_returned(&held, &agent), vec!["ws-1".to_string()]);
        assert!(control_returned(&held, &stopped).is_empty());
        assert_eq!(control_returned(&stopped, &UiSnapshot::default()), vec!["ws-1".to_string()]);
        assert_eq!(control_returned(&held, &UiSnapshot::default()), vec!["ws-1".to_string()], "the workspace ended");
        assert!(control_returned(&held, &held).is_empty());
        // 에이전트가 조종하던 중에 뜬 요청(조종권이 아직 넘어오기 전 상태)은 돌아간 것이 아니다
        assert!(control_returned(&agent, &agent).is_empty());
        assert!(control_returned(&agent, &held).is_empty());
    }

    #[test]
    fn the_overlay_closes_only_when_its_workspace_really_ended() {
        let live = UiSnapshot { workspaces: vec![summary(Control::Agent, 0)], ..Default::default() };
        assert_eq!(overlay_fate("ws-1", &live), Fate::Show);
        // 결함이던 경우: 대상 교체 같은 순간에 목록에서 잠깐 빠진 상태를 받으면 닫혔다
        let blip = UiSnapshot { revision: 7, ..Default::default() };
        assert_eq!(overlay_fate("ws-1", &blip), Fate::Wait, "missing for a moment: wait, do not close");
        let ended = UiSnapshot { ended: vec!["other".into(), "ws-1".into()], ..Default::default() };
        assert_eq!(overlay_fate("ws-1", &ended), Fate::Close);
        // 같은 이름으로 다시 만든 작업공간(다른 id)이 살아 있어도 이 id가 끝났으면 닫는다
        let mut again = summary(Control::Agent, 0);
        again.id = "ws-2".into();
        let recreated = UiSnapshot { workspaces: vec![again], ended: vec!["ws-1".into()], ..Default::default() };
        assert_eq!(overlay_fate("ws-1", &recreated), Fate::Close);
        assert_eq!(overlay_fate("ws-2", &recreated), Fate::Show);
    }

    #[test]
    fn the_overlay_look_morphs_between_the_agent_and_user_presets() {
        use crate::overlay_fx::values;
        let working = values(fx_look(preset_of(&summary(Control::Agent, 1)), false));
        assert!(working.dim > 0.0 && working.glow == 1.0 && working.scroll > 0.0 && working.rim == 0.0, "agent at work: light dim, flowing edge glow");
        let idle = values(fx_look(preset_of(&summary(Control::Agent, 0)), false));
        assert!(idle.scroll > 0.0 && idle.scroll < working.scroll && idle.glow < working.glow && idle.breathe > 0.0, "nothing running: quieter and slower, but still alive");
        let user_p = values(fx_look(preset_of(&summary(user(HandoffReason::UserTookOver, None), 0)), false));
        assert!(user_p.dim == 0.0 && user_p.glow == 0.0 && user_p.rim == 1.0, "user in control: no dim, only the bottom rim");
        assert_eq!(preset_of(&summary(Control::Stopped, 0)), Preset::Stopped);
        assert!(!values(fx_look(Preset::Stopped, false)).visible());
        // 막대 아이콘의 실행 표시: 실행 중이면 돌고, 기다리면 숨 쉬고, 사용자에게 있으면 없다
        assert_eq!(spin_of(&summary(Control::Agent, 2)), Spin::Running);
        assert_eq!(spin_of(&summary(Control::Agent, 0)), Spin::Waiting);
        assert_eq!(spin_of(&summary(user(HandoffReason::AgentAsked, None), 0)), Spin::Hidden);
        assert!(wants_take_over(&user(HandoffReason::Permission("camera".into()), None)) && !wants_take_over(&Control::Agent));
    }

    #[test]
    fn stopping_keeps_the_real_page_editable_and_reveals_it_again_for_end() {
        let held = wants_take_over(&Control::Stopped);
        assert_eq!(take_over_move(held, true, false, true), TakeMove::Stay);
        assert_eq!(take_over_move(held, false, false, true), TakeMove::Enter);
        assert_eq!(end_view(held, false), EndView::Reveal);
        assert_eq!(bar_text(&summary(Control::Stopped, 0)).button, None);
    }

    #[test]
    fn an_agent_action_point_maps_through_the_frame_metadata_onto_the_fitted_stage() {
        let meta = FrameMeta { css_w: 1280.0, css_h: 800.0, offset_top: 0.0, page_scale: 1.0 };
        // 화면 칸: 1600×1000 화면을 1000×600 칸에 맞추면 960×600, 가운데
        let stage = aspect_fit(Some((1600.0, 1000.0)), rect(20.0, 90.0, 1000.0, 600.0));
        assert_eq!(stage, rect(40.0, 90.0, 960.0, 600.0));
        let p = activity_point((640.0, 400.0), &meta, stage).unwrap();
        assert_eq!((p.x, p.y), (40.0 + 480.0, 90.0 + 300.0), "the page centre lands on the stage centre");
        let tl = activity_point((0.0, 0.0), &meta, stage).unwrap();
        assert_eq!((tl.x, tl.y), (40.0, 90.0 + 600.0), "CSS top-left is the stage's top-left (AppKit y grows upward)");
        // 확대된 페이지: 같은 CSS 자리가 두 배 멀리 그려진다
        let zoomed = FrameMeta { page_scale: 2.0, ..meta };
        let z = activity_point((320.0, 200.0), &zoomed, stage).unwrap();
        assert_eq!((z.x, z.y), (p.x, p.y));
        // 화면 밖·잘못된 값은 커서를 두지 않는다
        assert!(activity_point((1281.0, 10.0), &meta, stage).is_none());
        assert!(activity_point((10.0, -1.0), &meta, stage).is_none());
        assert!(activity_point((f64::NAN, 1.0), &meta, stage).is_none());
        assert!(activity_point((1.0, 1.0), &FrameMeta { css_w: 0.0, ..meta }, stage).is_none());
    }

    #[test]
    fn the_agent_cursor_disappears_once_its_last_action_is_stale() {
        assert!(cursor_visible(Some(Duration::from_millis(500)), false));
        assert!(!cursor_visible(Some(Duration::from_secs(4)), false), "more than 3 s without a new action and nothing running");
        assert!(cursor_visible(Some(Duration::from_secs(40)), true), "still running: keep it");
        assert!(!cursor_visible(None, false), "an action from before the overlay opened is not shown");
        assert!(cursor_visible(None, true));
    }

    #[test]
    fn the_control_bar_hugs_its_content_and_stays_inside_the_window() {
        let w = bar_width(150.0, Some(90.0), Some(46.0), false);
        assert!(w > 150.0 + 90.0 + 46.0 && w < 520.0, "{w}");
        assert!(bar_width(150.0, None, None, false) < w, "no buttons after Stop");
        assert_eq!(bar_width(150.0, Some(90.0), Some(46.0), true), w + 6.0 + BAR_CLOSE_W, "the bar's own close button (take-over only) adds its slot and a gap");
        assert_eq!(bar_width(9_999.0, None, None, false), bar_width(BAR_TEXT_MAX, None, None, false), "long text is truncated, the bar does not grow forever");
        let host = rect(100.0, 50.0, 1200.0, 800.0);
        let at = bar_origin(host, (400.0, BAR_H), (0.0, 0.0));
        assert_eq!((at.x, at.y), (100.0 + 400.0, 50.0 + BAR_BOTTOM), "bottom centre, 14pt above the edge");
        // 사용자가 끌어 옮긴 만큼, 그러나 창 밖으로도, 오른쪽 위 닫기 단추의 띠로도 나가지 않는다
        let moved = bar_origin(host, (400.0, BAR_H), (-2_000.0, 5_000.0));
        assert_eq!((moved.x, moved.y), (108.0, 50.0 + 800.0 - BAR_H - OV_TOP));
        let close = close_button_frame(1200.0, 800.0);
        assert!(moved.y - 50.0 + BAR_H <= close.origin.y, "the dragged bar never covers the top-right close button");
        // 막대보다 좁은 창이어도 왼쪽 위로 밀려 보인다
        let tiny = bar_origin(rect(0.0, 0.0, 200.0, 40.0), (400.0, BAR_H), (0.0, 0.0));
        assert_eq!((tiny.x, tiny.y), (8.0, 8.0));
    }

    #[test]
    fn the_bar_text_slot_adds_the_label_inset_to_the_widest_line() {
        // 결함이던 경우: 상태 줄 "AI가 조작하고 있어요"의 글 폭(94pt)을 그대로 글 칸 폭으로 써서 "AI가 조작하고 있..."으로 잘렸다
        assert_eq!(bar_text_slot(&[36.0, 94.0, 0.0]), 94.0 + LABEL_INSET, "the widest line plus the label's own padding");
        assert_eq!(bar_text_slot(&[94.0, 36.0]), bar_text_slot(&[36.0, 94.0]), "whichever line is widest");
        assert_eq!(bar_text_slot(&[10.0]), 80.0, "a short line still gets the minimum slot");
        assert_eq!(bar_text_slot(&[9_999.0]), BAR_TEXT_MAX, "only genuinely long text is truncated");
        assert_eq!(bar_text_slot(&[BAR_TEXT_MAX - LABEL_INSET]), BAR_TEXT_MAX, "text that fits the cap with its padding is not cut");
        let slot = bar_text_slot(&[200.0]);
        assert_eq!(bar_width(slot, None, None, false), bar_width(200.0 + LABEL_INSET, None, None, false), "the bar is sized from the same slot as the labels");
    }

    /// 막대 글 칸(NSTextField)이 실제로 요구하는 폭과 막대가 내주는 폭을 대조한다. 창은 만들지 않는다(화면에 아무것도 뜨지 않는다).
    #[test]
    fn every_bar_line_fits_its_label_without_an_ellipsis() {
        let color = rgba(1.0, 1.0, 1.0, 1.0);
        let asked = bar_text(&summary(user(HandoffReason::AgentAsked, Some("로그인이 필요합니다. 로그인한 뒤 돌려주세요.")), 0));
        let mut lines: Vec<(String, (f64, f64))> = vec![("demo".into(), BAR_TITLE_FONT), ("리서치".into(), BAR_TITLE_FONT)];
        // 모든 조종권 상태의 상태 줄과 오류
        for c in [
            Control::Agent,
            user(HandoffReason::UserTookOver, None),
            user(HandoffReason::AgentAsked, None),
            user(HandoffReason::Permission("notifications".into()), None),
            Control::Stopped,
        ] {
            for running in [0, 2] {
                lines.push((bar_text(&summary(c.clone(), running)).status.to_string(), BAR_STATUS_FONT));
            }
        }
        lines.push((t::TAKE_OVER_FAILED.to_string(), BAR_STATUS_FONT));
        lines.push((asked.message.clone().expect("handoff message"), BAR_MESSAGE_FONT));
        for (s, (size, weight)) in &lines {
            let measured = text_width(s, &system_font(*size, *weight));
            let slot = bar_text_slot(&[measured]);
            let label = bar_label(*size, *weight, &color);
            // SAFETY: 표준 NSTextField·NSCell 조회.
            let need: NSSize = unsafe {
                let _: () = msg_send![&*label, setStringValue: &*ns(s)];
                let cell: *mut AnyObject = msg_send![&*label, cell];
                msg_send![cell, cellSizeForBounds: rect(0.0, 0.0, 10_000.0, 100.0)]
            };
            if measured + LABEL_INSET <= BAR_TEXT_MAX {
                assert!(need.width <= slot, "{s:?}: the label needs {}pt but gets {slot}pt, so it would end in an ellipsis", need.width);
            }
        }
    }

    /// 화면 좌표의 두 사각형이 겹치는가.
    fn overlaps(a: NSRect, b: NSRect) -> bool {
        a.origin.x < b.origin.x + b.size.width && b.origin.x < a.origin.x + a.size.width && a.origin.y < b.origin.y + b.size.height && b.origin.y < a.origin.y + a.size.height
    }

    /// 덮은 창 `host`의 오른쪽 위 닫기 단추(화면 좌표).
    fn close_on_screen(host: NSRect) -> NSRect {
        let c = close_button_frame(host.size.width, host.size.height);
        rect(host.origin.x + c.origin.x, host.origin.y + c.origin.y, c.size.width, c.size.height)
    }

    #[test]
    fn a_bar_dropped_on_the_close_button_settles_below_it_and_stays_clear_after_a_resize() {
        let host = rect(100.0, 50.0, 1280.0, 800.0);
        let close = close_on_screen(host);
        for h in [BAR_H, BAR_H_TALL] {
            // 오른쪽 위 구석(닫기 단추 위)에 끌어 놓았다
            let dropped = rect(host.origin.x + host.size.width - 420.0, host.origin.y + host.size.height - h, 420.0, h);
            assert!(overlaps(dropped, close), "the drop covers the close button");
            let (offset, at) = bar_settle(host, dropped);
            let settled = rect(at.x, at.y, 420.0, h);
            assert!(!overlaps(settled, close), "the bar settles clear of the close button: {settled:?} vs {close:?}");
            assert_eq!(bar_origin(host, (420.0, h), offset), at, "the stored offset places the bar where it settled");
            // 창을 줄이거나 키워도 닫기 단추를 가리지 않는다
            for resized in [rect(100.0, 50.0, 520.0, 260.0), rect(0.0, 0.0, 2400.0, 1400.0), rect(300.0, 200.0, 430.0, 140.0)] {
                let p = bar_origin(resized, (420.0, h), offset);
                assert!(!overlaps(rect(p.x, p.y, 420.0, h), close_on_screen(resized)), "after a resize to {resized:?}");
            }
        }
        // 막대를 둘 수 있는 자리에 놓았으면 그 자리에 그대로 머문다
        let free = rect(300.0, 300.0, 420.0, BAR_H);
        let (offset, at) = bar_settle(host, free);
        assert_eq!((at.x, at.y), (300.0, 300.0));
        assert_eq!(bar_origin(host, (420.0, BAR_H), offset), at);
    }

    #[test]
    fn the_effect_is_not_drawn_while_the_overlay_is_see_through_or_already_blank() {
        assert!(!fx_frame_due(false, true, false), "take-over (the overlay is see-through) or occluded: no frame");
        assert!(fx_frame_due(true, true, true), "a visible effect is drawn");
        assert!(fx_frame_due(true, false, false), "once the effect fades out one blank frame clears the layer");
        assert!(!fx_frame_due(true, false, true), "and after that nothing is drawn (no blank frames on every resize)");
    }

    /// 마지막 빈 장(효과를 지우는 장)은 보낼 때 그려졌다고 적는다. 그 명령 버퍼가 실패하면 층에 효과가 남으므로 다시 그려야 한다.
    #[test]
    fn a_clearing_frame_that_failed_on_the_gpu_is_drawn_again() {
        let t0 = Instant::now();
        let gate = crate::overlay_fx::FrameGate::default();
        let mut run = FxRun { state: crate::overlay_fx::FxState::new(t0), geo: None, held_geo: None, drawn_at: Some(t0), gate: gate.clone(), blank_drawn: true, luma_at: None, luma_later: false };
        // 성공한 빈 장은 그대로 끝난다
        let ok = gate.begin_at(t0).expect("clear");
        ok.gpu_done(true, t0);
        ok.presented();
        run.note_failed_frames();
        assert!(!fx_frame_due(true, false, run.blank_drawn), "a cleared layer is not drawn again");
        // 실패한 빈 장(Metal의 스레드에서 알린다)은 다시 그린다
        let failed = gate.begin_at(t0).expect("clear");
        std::thread::spawn(move || failed.gpu_done(false, Instant::now())).join().unwrap();
        run.note_failed_frames();
        assert!(fx_frame_due(true, false, run.blank_drawn), "the failed clear is retried");
        assert!(!gate.busy_at(t0), "and the gate lets it go out");
        // 한 번 다시 그린 뒤에는 실패를 다시 보지 않는다
        run.blank_drawn = true;
        run.note_failed_frames();
        assert!(!fx_frame_due(true, false, run.blank_drawn));
    }

    #[test]
    fn turning_reduce_motion_on_or_off_resyncs_the_open_overlay_at_once() {
        use crate::overlay_fx::Look;
        assert!(motion_stale(Some((Look::Idle, false)), true), "reduce motion turned on while idle");
        assert!(motion_stale(Some((Look::Working, true)), false), "and turned off again");
        assert!(!motion_stale(Some((Look::Idle, true)), true), "unchanged: nothing to redo");
        assert!(!motion_stale(None, true), "no look applied yet: the first sync applies it");
        assert!(motion_stale(Some((Look::Held, false)), true), "the take-over edge glow follows reduce motion the same way");
    }

    /// 직접 조작 중(진짜 작업공간 창을 띄웠다)에는 조종권이 어떻게 넘어왔든 같은 가장자리 빛을 그 창 위에 두고 페이지는 어둡게 하지 않는다.
    /// 직접 조작이 끝나면(돌려주기·닫기) 상태에 맞는 덮는 화면의 모양으로 돌아간다.
    #[test]
    fn the_take_over_window_keeps_the_edge_glow_without_dimming_the_page() {
        use crate::overlay_fx::{values, Look};
        for c in [user(HandoffReason::UserTookOver, None), user(HandoffReason::AgentAsked, Some("sign in please")), user(HandoffReason::Permission("camera".into()), None)] {
            let p = preset_of(&summary(c, 0));
            assert_eq!(fx_look(p, true), Look::Held);
            assert_eq!(fx_look(p, false), Look::User, "the overlay while the window is not (yet) shown: the user rim only");
        }
        let held = values(Look::Held);
        let watching = values(fx_look(preset_of(&summary(Control::Agent, 0)), false));
        assert_eq!(held.dim, 0.0, "the real page is never dimmed while the user operates it");
        assert!(held.glow > 0.0 && held.bottom > 0.0 && held.dots > 0.0 && held.rim > 0.0, "the edge glow, bottom band, dots and user rim stay: {held:?}");
        assert!(held.glow == watching.glow && held.scroll == watching.scroll, "the same glow as the watching overlay of a waiting AI");
        // 돌려주거나 중지하면 덮는 화면의 모양으로
        assert_eq!(fx_look(preset_of(&summary(Control::Agent, 1)), false), Look::Working);
        assert_eq!(fx_look(Preset::Stopped, false), Look::Off);
    }

    /// 효과를 그리는 곳: 보기 전용 화면이면 덮는 화면, 직접 조작 중이면 그 창 위의 빛 판뿐이다. 빛 판이 없으면(창 틀 뷰가 없다, Metal이 없다)
    /// 투명하게 비켜 둔 덮는 화면에 그리지 않는다(아무 데도 그리지 않는다).
    #[test]
    fn the_effect_draws_on_the_take_over_glow_only_while_taken_over() {
        assert_eq!(fx_place(false, false), FxPlace::Overlay);
        assert_eq!(fx_place(false, true), FxPlace::Overlay, "a glow layer left over is never drawn once the take-over ended");
        assert_eq!(fx_place(true, true), FxPlace::TakeOverGlow);
        assert_eq!(fx_place(true, false), FxPlace::Nowhere);
    }

    /// 빛 판의 자리는 창 전체다: 화면 칸도 창 전체(진짜 페이지가 창을 채운다), 모서리는 창의 것, 배율은 1 아래로 내려가지 않는다.
    #[test]
    fn the_take_over_glow_covers_the_whole_window() {
        let g = held_geometry(1280.0, 800.0, 10.0, 2.0);
        assert_eq!((g.width, g.height, g.scale), (1280.0, 800.0, 2.0));
        assert_eq!(g.stage, (0.0, 0.0, 1280.0, 800.0));
        assert_eq!((g.stage_radius, g.window_radius), (10.0, 10.0));
        assert_eq!(g.pixels(), (2560, 1600), "drawn in device pixels so the dots stay crisp");
        let tiny = held_geometry(-5.0, 0.0, 12.0, 0.0);
        assert_eq!((tiny.width, tiny.height, tiny.scale), (0.0, 0.0, 1.0), "a collapsing window never gives a negative size");
        assert_eq!(tiny.pixels(), (1, 1));
        // 셰이더 값: 어둡게 없이 창 전체가 화면 칸이다
        let t0 = Instant::now();
        let mut s = crate::overlay_fx::FxState::new(t0);
        s.set_look(crate::overlay_fx::Look::Held, false, false, t0);
        let u = s.uniforms(&g, t0);
        assert_eq!(u.amount[0], 0.0, "no dim");
        assert_eq!(u.stage, [0.0, 0.0, 2560.0, 1600.0]);
    }

    /// 빛 판은 창 틀 뷰에서 콘텐츠 뷰(탭 줄·페이지) 바로 위에 있어야 한다: 그보다 위(제목 막대 뷰 위)면 신호등 단추를 덮고, 밑이면 페이지에 가린다.
    #[test]
    fn the_take_over_glow_sits_right_above_the_page() {
        let (content, glow, titlebar) = (10usize, 20usize, 30usize);
        assert!(glow_right_above_content(&[content, glow, titlebar], content, glow));
        assert!(!glow_right_above_content(&[content, titlebar, glow], content, glow), "chromium added a view in between: put it back");
        assert!(!glow_right_above_content(&[glow, content, titlebar], content, glow), "below the page");
        assert!(!glow_right_above_content(&[content, titlebar], content, glow), "detached: put it back");
        assert!(!glow_right_above_content(&[glow, titlebar], content, glow), "the content view was replaced");
    }

    #[test]
    fn the_hover_preview_is_560_by_370_and_shrinks_to_fit_a_small_screen() {
        assert_eq!(preview_size(None), (562.0, 370.0 + FOOTER_H + 1.0));
        assert_eq!(preview_size(Some(NSSize { width: 1440.0, height: 900.0 })), (562.0, 415.0), "a normal screen gets the full size");
        let (w, h) = preview_size(Some(NSSize { width: 500.0, height: 400.0 }));
        assert!(w <= 500.0 - 12.0 && h <= 400.0, "{w}x{h}");
        let img = (w - 2.0, h - FOOTER_H - 1.0);
        assert!((img.0 / img.1 - 560.0 / 370.0).abs() < 0.02, "the image keeps its aspect: {img:?}");
        assert_eq!(PREVIEW_STREAM, (1120, 740), "the stream is sharp at 2x for the bigger image");
        let r = clamp_rect(rect(-50.0, -50.0, 562.0, 415.0), rect(0.0, 0.0, 1440.0, 900.0));
        assert_eq!((r.origin.x, r.origin.y), (6.0, 6.0));
        let r = clamp_rect(rect(1300.0, 800.0, 562.0, 415.0), rect(0.0, 0.0, 1440.0, 900.0));
        assert_eq!((r.origin.x, r.origin.y), (1440.0 - 562.0 - 6.0, 900.0 - 415.0 - 6.0), "kept fully on screen");
    }

    #[test]
    fn the_workspace_list_and_preview_fit_together_as_membership_changes() {
        let screen = rect(-800.0, 120.0, 800.0, 600.0);
        for y in [140.0, 410.0, 680.0] {
            let badge = rect(-42.0, y, 26.0, 26.0);
            for count in [1, 2, 40, 2, 1] {
                let (list, preview) = popup_frames(badge, Some(screen), count);
                for r in [list, preview] {
                    assert!(r.origin.y >= screen.origin.y + PANEL_GAP && r.max().y <= screen.max().y - PANEL_GAP);
                    assert!(r.origin.x >= screen.origin.x && r.max().x <= screen.max().x);
                }
                assert!(preview.size.height > FOOTER_H);
                if count == 1 {
                    assert_eq!(list.size.height, 0.0);
                } else {
                    assert!(list.max().y + PANEL_GAP <= preview.origin.y || preview.max().y + PANEL_GAP <= list.origin.y);
                    let viewport = list.size.height - 2.0 * PANEL_GAP;
                    assert!(viewport >= ROW_H);
                    assert_eq!(viewport < count as f64 * ROW_H, count == 40);
                }
            }
        }
    }

    #[test]
    fn the_preview_stream_is_the_image_size_times_the_screen_scale_and_no_larger() {
        assert_eq!(preview_stream_size(2.0), PREVIEW_STREAM);
        assert_eq!(preview_stream_size(1.0), (560, 370), "a 1x screen does not take a 2x stream");
        assert_eq!(preview_stream_size(3.0), PREVIEW_STREAM, "capped at 2x");
        assert_eq!(preview_stream_size(0.0), (560, 370), "a bogus scale counts as 1x");
        assert!(stream_covers(PREVIEW_STREAM, preview_stream_size(1.0)), "a 2x stream already running covers a 1x panel");
    }

    #[test]
    fn the_overlay_stream_pauses_only_while_nobody_can_see_it() {
        // (an overlay stream, the overlay is on screen, an open preview panel draws the same workspace)
        assert!(!stream_should_pause(true, true, false), "visible overlay: keep streaming");
        assert!(stream_should_pause(true, false, false), "occluded, minimized, hidden app or another space: pause");
        assert!(!stream_should_pause(true, false, true), "the hover preview shares the stream: keep streaming");
        assert!(!stream_should_pause(false, false, false), "no overlay stream: nothing to pause");
    }

    #[test]
    fn the_live_screen_is_fitted_without_distortion_and_centered() {
        let area = rect(32.0, 38.0, 1000.0, 600.0);
        let wide = aspect_fit(Some((1600.0, 800.0)), area);
        assert_eq!((wide.size.width, wide.size.height), (1000.0, 500.0));
        assert_eq!(wide.origin.y, 38.0 + 50.0);
        let tall = aspect_fit(Some((800.0, 1200.0)), area);
        assert_eq!((tall.size.width, tall.size.height), (400.0, 600.0));
        assert_eq!(tall.origin.x, 32.0 + 300.0);
        // 비율을 모르거나 이상하면 칸 그대로
        assert_eq!(aspect_fit(None, area), area);
        assert_eq!(aspect_fit(Some((0.0, 10.0)), area), area);
    }

    #[test]
    fn the_overlay_asks_for_a_sharp_but_bounded_stream_and_a_small_one_is_restarted() {
        assert_eq!(overlay_stream_size(rect(0.0, 0.0, 800.0, 500.0), 2.0), (1600, 1000));
        assert_eq!(overlay_stream_size(rect(0.0, 0.0, 1800.0, 1100.0), 2.0), OVERLAY_STREAM_MAX, "capped");
        assert_eq!(overlay_stream_size(rect(0.0, 0.0, 50.0, 0.0), 1.0), (320, 320), "floored");
        // 미리보기로 받던 작은 화면으로는 덮는 화면을 그리지 않는다(다시 시작한다). 큰 화면을 받는 중이면 미리보기는 그대로 쓴다
        let want = overlay_stream_size(rect(0.0, 0.0, 1200.0, 700.0), 2.0);
        assert!(!stream_covers(PREVIEW_STREAM, want));
        assert!(stream_covers(want, PREVIEW_STREAM));
        assert!(stream_covers(want, want));
    }

    #[test]
    fn while_the_overlay_has_the_keyboard_close_keys_close_it_and_tab_shortcuts_never_reach_the_hidden_page() {
        use OverlayKey::*;
        let cmd = FLAG_COMMAND;
        // Esc(수정 키와 상관없이), Cmd-W, Cmd-Shift-W, Cmd-.는 덮는 화면을 닫는다: 보이지 않는 탭·창을 닫지 않는다
        assert_eq!(overlay_key("\u{1b}", KEY_ESCAPE, 0), Close);
        assert_eq!(overlay_key("w", 13, cmd), Close);
        assert_eq!(overlay_key("w", 13, cmd | FLAG_SHIFT), Close);
        assert_eq!(overlay_key(".", 47, cmd), Close);
        // 덮은 창의 탭·페이지에 걸리는 단축키는 삼킨다
        for k in ["r", "l", "t", "1", "9", "[", "]", "{", "}", "=", "-", "0", "f", "p", "s", "d", "y", ","] {
            assert_eq!(overlay_key(k, 0, cmd), Swallow, "Cmd-{k}");
        }
        assert_eq!(overlay_key("t", 17, cmd | FLAG_SHIFT), Swallow, "Cmd-Shift-T reopens a tab in the covered window");
        assert_eq!(overlay_key("r", 15, cmd | FLAG_SHIFT), Swallow);
        assert_eq!(overlay_key("i", 34, cmd | FLAG_OPTION), Swallow, "developer tools");
        assert_eq!(overlay_key("h", 4, cmd), Pass, "hide the app");
        assert_eq!(overlay_key("h", 4, cmd | FLAG_SHIFT), Swallow, "Cmd-Shift-H is History > Home in the covered tab");
        assert_eq!(overlay_key("\u{f703}", 124, cmd | FLAG_OPTION), Swallow, "Cmd-Option-Right selects the next tab");
        assert_eq!(overlay_key("\t", 48, FLAG_CONTROL), Swallow, "Control-Tab selects the next tab");
        assert_eq!(overlay_key("w", 13, cmd | FLAG_CONTROL), Swallow);
        // 앱 단위 단축키는 그대로 보낸다
        assert_eq!(overlay_key("q", 12, cmd), Pass);
        assert_eq!(overlay_key("h", 4, cmd), Pass);
        assert_eq!(overlay_key("h", 4, cmd | FLAG_OPTION), Pass);
        assert_eq!(overlay_key("`", 50, cmd), Pass);
        assert_eq!(overlay_key("n", 45, cmd), Pass);
        assert_eq!(overlay_key("n", 45, cmd | FLAG_SHIFT), Pass);
        // 보통 키는 키 창의 몫이다(덮는 화면은 삼킨다)
        assert_eq!(overlay_key("a", 0, 0), Plain);
        assert_eq!(overlay_key("a", 0, FLAG_SHIFT | FLAG_OPTION), Plain);
    }

    #[test]
    fn a_non_latin_input_source_still_finds_the_shortcut_by_key_code() {
        assert_eq!(ansi_key(13), "w");
        assert_eq!(ansi_key(12), "q");
        assert_eq!(ansi_key(15), "", "keys the overlay does not care about map to nothing (swallowed with Cmd)");
        assert_eq!(overlay_key(ansi_key(13), 13, FLAG_COMMAND), OverlayKey::Close);
        assert_eq!(overlay_key(ansi_key(15), 15, FLAG_COMMAND), OverlayKey::Swallow);
    }

    #[test]
    fn undecidable_tabs_wait_and_the_last_try_never_leaves_a_hidden_window_without_owner() {
        let live = vec!["B".to_string()];
        for tabs in [vec![Unknown, ws("B")], vec![Closing, User], vec![ws("gone")], vec![ws("A")]] {
            assert_eq!(decide_ended_window("A", &tabs, &live, false), EndedWindow::Wait, "{tabs:?}");
            assert_eq!(decide_ended_window("A", &tabs, &live, true), EndedWindow::Release, "{tabs:?}: after waiting it becomes the user's window");
        }
    }
}
