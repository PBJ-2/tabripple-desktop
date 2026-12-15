//! 덮는 화면의 움직이는 효과: 시안 B(`design/agent-overlay-candidates/index.html`의 `fs-B`, 이고식 빛 테두리)를 Metal 조각 셰이더 하나로 그린다.
//! 가운데(페이지)는 고르게 옅게 어둡게 할 뿐 아무것도 그리지 않고, 효과는 모두 창 가장자리에 있다.
//!
//! 1. 페이지 어둡게(dim): 실시간 화면 칸(`stage`) 안을 고른 검정 5%(밝은 페이지)~8%(어두운 페이지)로 덮는다.
//! 2. 가장자리 빛(edge glow): 창의 둥근 모서리를 따라가는 연보라 띠. 바깥에서 안으로 옅어지고(가우스 깃 + 가는 선),
//!    양옆에서는 세로로 흐르는 밝기 사다리(양 끝 밝고 가운데 옅다, 이고와 같다)가 화면 높이 한 칸을 한 주기로 흐른다. 위쪽은 고른 옅은 빛이다.
//! 3. 아래쪽 진한 띠: 맨 아래 약 84pt에 걸쳐 진해진다.
//! 4. 점 격자(dot matrix): 가장자리 띠 안에만 7pt 간격의 네모 점을 기기 픽셀에 맞춰 또렷하게 찍는다. 평소에는 거의 보이지 않고,
//!    흐르는 밝은 띠가 지나가는 자리와 아래쪽에서 밝아진다.
//! 5. 사용자가 조종할 때의 옅은 테두리(rim): 창 둘레의 가는 선과 아래쪽 약 10pt 띠.
//!
//! 사용자가 직접 조작하는 동안(`Look::Held`)에는 같은 셰이더로 진짜 작업공간 창 위의 판에 그린다: 어둡게만 빼고 가장자리의 것은 그대로다.
//!
//! 밝은 곳에서는 점을 남보라로, 어두운 곳에서는 흰색으로 칠한다. 밝기는 앱이 이미 재는 값에서 얻는다: 화면 칸 안은 페이지 밝기 격자(`luma_grid`),
//! 밖(흐린 바탕)은 창의 밝게·어둡게 모양(`FxState::backdrop_light`).
//!
//! 모양(`Look`)마다 값(`FxValues`)이 있고, 모양이 바뀌면 `MORPH`초에 걸쳐 값 사이를 부드럽게 옮겨 간다(ease-in-out). 띠의 흐름은 시간에 쌓는 값이라
//! 속도가 바뀌어도 튀지 않는다. 동작 줄이기에서는 시간을 멈춘 한 장(같은 색과 빛)만 그린다.
//!
//! 이 파일은 앱의 다른 모듈에 기대지 않는다: 개발용 예제(`examples/overlay_fx_shots.rs`)가 같은 파일을 가져와 화면 밖에서 그려 본다.

#![allow(dead_code)]

use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSSize, NSString};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// 모양 사이를 옮겨 가는 시간(초)과 동작 줄이기일 때의 시간(초, 움직임 없이 옅어지기만 한다).
pub const MORPH: f64 = 0.35;
pub const MORPH_REDUCED: f64 = 0.2;
/// 화면 칸(페이지)의 밝기 격자: 가로·세로 칸 수. 효과는 칸마다의 밝기를 부드럽게 이어 밝은 곳에서는 진한 남보라 점, 어두운 곳에서는 흰 점을 그린다.
pub const LUMA_W: usize = 16;
pub const LUMA_H: usize = 10;
pub const LUMA_N: usize = LUMA_W * LUMA_H;

/// 덮는 화면 오른쪽 위의 닫기 단추: 지름과 창 가장자리에서의 거리(pt).
pub const CLOSE_D: f64 = 30.0;
pub const CLOSE_INSET: f64 = 10.0;

/// 이고의 강조색(연보라 `#7f9be0`). 진한 쪽 `#728bd7`과 점·테두리 색은 셰이더에 있다.
const ACCENT: [f32; 3] = [0x7f as f32 / 255.0, 0x9b as f32 / 255.0, 0xe0 as f32 / 255.0];

/// 효과의 모양.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// AI가 명령을 실행하고 있다: 옅게 어둡게, 흐르는 가장자리 빛과 점 격자, 진한 아래 띠.
    Working,
    /// AI가 조종하지만 다음 명령을 기다린다: 같은 효과를 옅고 느리게, 빛이 천천히 숨 쉰다.
    Idle,
    /// 사용자가 조종한다: 어둡게 하지 않고 효과를 거두며 창 둘레의 옅은 테두리만 남는다.
    User,
    /// 사용자가 진짜 작업공간 창을 직접 조작한다(직접 조작 창 위의 판에 그린다): 페이지는 어둡게 하지 않고(진짜 페이지가 또렷해야 한다),
    /// 가장자리 빛·아래 띠·점 격자는 AI가 기다릴 때(`Idle`)와 같게 옅고 느리게 숨 쉬며, 사용자 테두리를 더한다.
    /// AI 화면이 그대로 있고 지금은 사용자가 조작한다는 뜻이다(AI가 조작하는 것처럼 보이는 `Working`의 빛은 쓰지 않는다).
    Held,
    /// 효과 없음(AI 작업을 중지했다).
    Off,
}

/// 모양마다의 값. 모두 0..1의 세기이고, `scroll`·`breathe_rate`는 초당 속도다.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FxValues {
    /// 페이지를 어둡게 하는 세기: 1이면 검정 5%(밝은 페이지)~8%(어두운 페이지).
    pub dim: f32,
    pub glow: f32,
    pub bottom: f32,
    /// 가장자리 띠 안의 점 격자.
    pub dots: f32,
    pub rim: f32,
    /// 가장자리의 밝은 띠가 화면 높이만큼 흐르는 빈도(1/초): 0.2면 5초에 한 칸.
    pub scroll: f32,
    /// 빛이 숨 쉬는 깊이(0이면 숨 쉬지 않는다)와 빈도(1/초).
    pub breathe: f32,
    pub breathe_rate: f32,
}

impl FxValues {
    const ZERO: FxValues = FxValues { dim: 0.0, glow: 0.0, bottom: 0.0, dots: 0.0, rim: 0.0, scroll: 0.05, breathe: 0.0, breathe_rate: 0.2 };

    fn lerp(a: &FxValues, b: &FxValues, k: f32) -> FxValues {
        let m = |x: f32, y: f32| x + (y - x) * k;
        FxValues {
            dim: m(a.dim, b.dim),
            glow: m(a.glow, b.glow),
            bottom: m(a.bottom, b.bottom),
            dots: m(a.dots, b.dots),
            rim: m(a.rim, b.rim),
            scroll: m(a.scroll, b.scroll),
            breathe: m(a.breathe, b.breathe),
            breathe_rate: m(a.breathe_rate, b.breathe_rate),
        }
    }

    /// 보이는 것이 하나라도 있는가(없으면 그릴 일이 없다).
    pub fn visible(&self) -> bool {
        self.dim + self.glow + self.bottom + self.dots + self.rim > 0.002
    }
}

/// 모양의 값. AI 작업 중은 시안 B 그대로(띠가 5초에 화면 한 칸), 대기는 같은 모양을 옅고 약 3배 느리게 하고 빛이 숨 쉰다.
pub fn values(look: Look) -> FxValues {
    match look {
        Look::Working => FxValues { dim: 1.0, glow: 1.0, bottom: 1.0, dots: 1.0, rim: 0.0, scroll: 0.2, breathe: 0.0, breathe_rate: 0.2 },
        Look::Idle => FxValues { dim: 0.6, glow: 0.78, bottom: 0.72, dots: 0.6, rim: 0.0, scroll: 0.07, breathe: 0.45, breathe_rate: 0.18 },
        Look::User => FxValues { rim: 1.0, ..FxValues::ZERO },
        Look::Held => FxValues { dim: 0.0, rim: 1.0, ..values(Look::Idle) },
        Look::Off => FxValues::ZERO,
    }
}

/// ease-in-out(3차): 0 → 1.
pub fn ease_in_out(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    if x < 0.5 { 4.0 * x * x * x } else { 1.0 - (-2.0 * x + 2.0).powi(3) / 2.0 }
}

/// 효과를 놓을 자리(pt). `stage`는 실시간 화면 칸(덮는 화면 좌표, 왼쪽 아래 원점, x·y·폭·높이).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub width: f64,
    pub height: f64,
    pub stage: (f64, f64, f64, f64),
    pub stage_radius: f64,
    pub window_radius: f64,
    /// 그리는 해상도(pt당 픽셀): 창의 배율(`backingScaleFactor`). 점 격자가 기기 픽셀에 맞아야 또렷하므로 늘려 그리지 않는다.
    pub scale: f64,
}

impl Geometry {
    /// 그릴 픽셀 크기(1 이상).
    pub fn pixels(&self) -> (usize, usize) {
        (((self.width * self.scale).round() as usize).max(1), ((self.height * self.scale).round() as usize).max(1))
    }
}

/// 셰이더에 넘기는 값(MSL의 `Fx`와 같은 배치: float4만 쓴다).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Uniforms {
    /// x·y 그릴 크기(px), z pt당 px, w 가장자리 띠의 흐름(0..1).
    pub view: [f32; 4],
    /// 화면 칸(px, 왼쪽 위 원점): x·y·폭·높이.
    pub stage: [f32; 4],
    /// x 화면 칸 모서리 반지름(px), y 창 모서리 반지름(px), z 숨(빛에 곱한다), w 화면 칸 밖(흐린 바탕)이 밝은가(0 어두운 모양, 1 밝은 모양).
    pub radii: [f32; 4],
    /// 어둡게·가장자리 빛·아래 띠·점 격자.
    pub amount: [f32; 4],
    /// x 사용자 테두리(나머지는 비워 둔다).
    pub amount2: [f32; 4],
    /// rgb 강조색.
    pub accent: [f32; 4],
    /// 페이지 밝기 격자(`LUMA_W`×`LUMA_H`, 위 줄부터, 0..1)를 4개씩 묶었다.
    pub luma: [[f32; 4]; LUMA_N / 4],
}

impl Default for Uniforms {
    fn default() -> Uniforms {
        Uniforms { view: [0.0; 4], stage: [0.0; 4], radii: [0.0; 4], amount: [0.0; 4], amount2: [0.0; 4], accent: [0.0; 4], luma: [[0.0; 4]; LUMA_N / 4] }
    }
}

/// 덮는 화면 하나의 효과 상태: 모양 사이 옮겨 가기, 쌓인 띠의 흐름과 숨.
#[derive(Clone, Debug)]
pub struct FxState {
    last: Option<Instant>,
    scroll: f64,
    breath: f64,
    from: FxValues,
    to: FxValues,
    morph_at: Option<Instant>,
    morph_len: f64,
    pub look: Option<Look>,
    pub reduce: bool,
    /// 페이지 밝기 격자(`luma_grid`, 처음에는 어두운 빈 칸)와 화면 칸 밖의 흐린 바탕이 밝은 모양인가.
    pub luma: [f32; LUMA_N],
    pub backdrop_light: bool,
}

/// 동작 줄이기에서 멈춰 두는 띠의 자리: 양옆의 밝은 띠가 창 높이의 약 82% 자리(아래쪽)에 머문다(시안의 동작 줄이기 장면과 같다).
const FROZEN_SCROLL: f64 = 0.82;

impl FxState {
    pub fn new(_now: Instant) -> FxState {
        FxState {
            last: None,
            scroll: FROZEN_SCROLL,
            breath: 0.0,
            from: FxValues::ZERO,
            to: FxValues::ZERO,
            morph_at: None,
            morph_len: MORPH,
            look: None,
            reduce: false,
            luma: [0.0; LUMA_N],
            backdrop_light: true,
        }
    }

    /// 모양을 바꾼다. `animated`면 지금 값에서 새 값으로 옮겨 가고(동작 줄이기면 더 짧게), 아니면 바로 바꾼다.
    pub fn set_look(&mut self, look: Look, reduce: bool, animated: bool, now: Instant) {
        if self.look == Some(look) && self.reduce == reduce {
            return;
        }
        let cur = self.current(now);
        self.look = Some(look);
        self.reduce = reduce;
        // 직접 조작으로 옮겨 갈 때는 진짜 페이지 위다: 앞 모양의 어둡게를 이어받아 잠깐이라도 어둡게 하지 않는다
        self.from = if look == Look::Held { FxValues { dim: 0.0, ..cur } } else { cur };
        self.to = values(look);
        self.morph_len = if reduce { MORPH_REDUCED } else { MORPH };
        self.morph_at = animated.then_some(now);
        if reduce {
            self.scroll = FROZEN_SCROLL;
            self.breath = 0.0;
        }
    }

    /// 지금 값(옮겨 가는 중이면 그 사이).
    pub fn current(&self, now: Instant) -> FxValues {
        match self.morph_at {
            Some(at) => {
                let k = now.saturating_duration_since(at).as_secs_f64() / self.morph_len;
                if k >= 1.0 { self.to } else { FxValues::lerp(&self.from, &self.to, ease_in_out(k) as f32) }
            }
            None => self.to,
        }
    }

    pub fn morphing(&self, now: Instant) -> bool {
        self.morph_at.is_some_and(|at| now.saturating_duration_since(at).as_secs_f64() < self.morph_len)
    }

    /// 화면을 계속 다시 그려야 하는가: 옮겨 가는 중이거나, 동작 줄이기가 아니고 움직이는 효과(가장자리 빛·아래 띠·점 격자)가 보인다.
    pub fn animating(&self, now: Instant) -> bool {
        if self.morphing(now) {
            return true;
        }
        if self.reduce {
            return false;
        }
        let v = self.current(now);
        v.glow + v.bottom + v.dots > 0.002
    }

    /// 시간을 `now`까지 흘린다(동작 줄이기면 멈춰 둔다). 한 번에 0.1초 넘게는 흘리지 않는다(멈췄다 다시 그릴 때 튀지 않게).
    pub fn advance(&mut self, now: Instant) {
        let dt = self.last.map(|l| now.saturating_duration_since(l).as_secs_f64().min(0.1)).unwrap_or(0.0);
        self.last = Some(now);
        if self.reduce {
            return;
        }
        let v = self.current(now);
        self.scroll = (self.scroll + dt * v.scroll as f64).fract();
        self.breath = (self.breath + dt * v.breathe_rate as f64).fract();
    }

    /// 셰이더 값.
    pub fn uniforms(&self, g: &Geometry, now: Instant) -> Uniforms {
        let v = self.current(now);
        let s = g.scale;
        let (pw, ph) = g.pixels();
        let px = |x: f64| (x * s) as f32;
        // 숨: 1에서 깊이만큼 내려갔다 올라온다
        let breathe = 1.0 - v.breathe as f64 * 0.5 * (1.0 - (std::f64::consts::TAU * self.breath).cos());
        let stage_top = g.height - (g.stage.1 + g.stage.3);
        let mut u = Uniforms {
            view: [pw as f32, ph as f32, s as f32, self.scroll as f32],
            stage: [px(g.stage.0), px(stage_top), px(g.stage.2), px(g.stage.3)],
            radii: [px(g.stage_radius), px(g.window_radius), breathe as f32, if self.backdrop_light { 1.0 } else { 0.0 }],
            amount: [v.dim, v.glow, v.bottom, v.dots],
            amount2: [v.rim, 0.0, 0.0, 0.0],
            accent: [ACCENT[0], ACCENT[1], ACCENT[2], 1.0],
            luma: [[0.0; 4]; LUMA_N / 4],
        };
        for (i, v) in self.luma.iter().enumerate() {
            u.luma[i / 4][i % 4] = *v;
        }
        u
    }
}

#[repr(C)]
pub struct CGImageOpaque {
    _p: [u8; 0],
}
unsafe impl RefEncode for CGImageOpaque {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bits: usize, row: usize, space: *mut CGColorSpaceOpaque, info: u32) -> *mut c_void;
    fn CGBitmapContextCreateImage(ctx: *mut c_void) -> *mut CGImageOpaque;
    fn CGContextSetInterpolationQuality(ctx: *mut c_void, q: i32);
    fn CGContextDrawImage(ctx: *mut c_void, r: objc2_foundation::NSRect, image: *const CGImageOpaque);
    fn CGContextSetRGBFillColor(ctx: *mut c_void, r: f64, g: f64, b: f64, a: f64);
    fn CGContextFillRect(ctx: *mut c_void, r: objc2_foundation::NSRect);
    fn CGContextRelease(ctx: *mut c_void);
    fn CGImageRelease(image: *mut CGImageOpaque);
}

/// `kCGImageAlphaPremultipliedLast`(RGBA8).
const RGBA_PREMULTIPLIED: u32 = 1;

/// 그림(CGImage)의 밝기 격자(`LUMA_W`×`LUMA_H`, 위 줄부터, 0..1): 64×40으로 줄여 그린 뒤 4×4 칸씩 평균한다(한 번에 크게 줄이면 가는 글자가 사라지거나 튄다).
/// 밝기는 sRGB 값의 Rec. 709 가중합이다. 그림이 없으면 None.
///
/// # Safety
/// `image`는 살아 있는 CGImage여야 한다.
pub unsafe fn luma_grid(image: *const CGImageOpaque) -> Option<[f32; LUMA_N]> {
    if image.is_null() {
        return None;
    }
    const SW: usize = LUMA_W * 4;
    const SH: usize = LUMA_H * 4;
    let mut px = vec![0u8; SW * SH * 4];
    // SAFETY: 우리 버퍼에 그리는 CG 비트맵 문맥. 문맥은 이 안에서 놓는다.
    unsafe {
        let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        let ctx = CGBitmapContextCreate(px.as_mut_ptr() as *mut c_void, SW, SH, 8, SW * 4, space, RGBA_PREMULTIPLIED);
        if !space.is_null() {
            CGColorSpaceRelease(space);
        }
        if ctx.is_null() {
            return None;
        }
        // kCGInterpolationMedium
        CGContextSetInterpolationQuality(ctx, 4);
        let r = objc2_foundation::NSRect { origin: objc2_foundation::NSPoint { x: 0.0, y: 0.0 }, size: NSSize { width: SW as f64, height: SH as f64 } };
        CGContextSetRGBFillColor(ctx, 0.0, 0.0, 0.0, 1.0);
        CGContextFillRect(ctx, r);
        CGContextDrawImage(ctx, r, image);
        CGContextRelease(ctx);
    }
    // 비트맵의 첫 줄이 그림의 위 줄이다
    let mut out = [0f32; LUMA_N];
    for gy in 0..LUMA_H {
        for gx in 0..LUMA_W {
            let mut sum = 0.0;
            for y in gy * 4..gy * 4 + 4 {
                for x in gx * 4..gx * 4 + 4 {
                    let i = (y * SW + x) * 4;
                    sum += 0.2126 * px[i] as f32 + 0.7152 * px[i + 1] as f32 + 0.0722 * px[i + 2] as f32;
                }
            }
            out[gy * LUMA_W + gx] = sum / (16.0 * 255.0);
        }
    }
    Some(out)
}

/// NSImage·NSBitmapImageRep의 밝기 격자(`luma_grid`). 메인 스레드에서 부른다(NSImage의 CGImage를 만든다).
pub fn luma_grid_of(image: &AnyObject) -> Option<[f32; LUMA_N]> {
    // SAFETY: 응답하는지 확인하고 부르는 표준 메시지. 돌려받은 CGImage는 이 자동 해제 풀 안에서만 쓴다.
    objc2::rc::autoreleasepool(|_| unsafe {
        let is_image: objc2::runtime::Bool = msg_send![image, respondsToSelector: objc2::sel!(CGImageForProposedRect:context:hints:)];
        let cg: *const CGImageOpaque = if is_image.as_bool() {
            msg_send![image, CGImageForProposedRect: std::ptr::null_mut::<objc2_foundation::NSRect>(), context: std::ptr::null::<AnyObject>(), hints: std::ptr::null::<AnyObject>()]
        } else {
            msg_send![image, CGImage]
        };
        luma_grid(cg)
    })
}

/// 셰이더 원본(MSL). 실행 중에 `newLibraryWithSource:`로 컴파일한다.
pub const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Fx {
    float4 view;
    float4 stage;
    float4 radii;
    float4 amount;
    float4 amount2;
    float4 accent;
    float4 luma[40];
};

// 시안 B의 색: 진한 연보라 #728bd7, 밝은 곳의 점 #556bcc, 밝은 곳의 사용자 테두리 선 #b0bfef
constant float3 DEEP = float3(0.447, 0.545, 0.843);
constant float3 INK = float3(0.333, 0.420, 0.800);
constant float3 MIST = float3(0.690, 0.749, 0.937);

struct VOut { float4 pos [[position]]; };

vertex VOut fx_vertex(uint vid [[vertex_id]]) {
    // 화면을 덮는 삼각형 하나
    float2 p = float2(float((vid << 1) & 2), float(vid & 2));
    VOut o;
    o.pos = float4(p * 2.0 - 1.0, 0.0, 1.0);
    return o;
}

// 둥근 사각형의 부호 거리(안쪽이 음수). b는 반폭·반높이, r은 모서리 반지름
static float sd_round_rect(float2 p, float2 b, float r) {
    r = min(r, min(b.x, b.y));
    float2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// 아래(dst) 위에 src(미리 곱한 알파)를 얹는다
static float4 over(float4 dst, float4 src) {
    return src + dst * (1.0 - src.a);
}

// 페이지 밝기 격자(16×10, 위 줄부터)의 한 칸
static float luma_cell(constant Fx& u, int x, int y) {
    int k = y * 16 + x;
    return u.luma[k >> 2][k & 3];
}

// 화면 칸 안의 자리 uv(0..1, 위 원점)의 페이지 밝기: 격자를 부드럽게 잇는다
static float page_luma(constant Fx& u, float2 uv) {
    float2 g = clamp(uv * float2(16.0, 10.0) - 0.5, float2(0.0), float2(15.0, 9.0));
    int2 i0 = int2(floor(g));
    int2 i1 = min(i0 + 1, int2(15, 9));
    float2 f = g - float2(i0);
    float a = mix(luma_cell(u, i0.x, i0.y), luma_cell(u, i1.x, i0.y), f.x);
    float b = mix(luma_cell(u, i0.x, i1.y), luma_cell(u, i1.x, i1.y), f.x);
    return mix(a, b, f.y);
}

// 이고의 세로로 흐르는 밝기 사다리: 한 칸(창 높이)의 양 끝에서 1, 가운데서 0. 왼쪽·오른쪽 가장자리를 따라 흐르고,
// 위·아래 가장자리는 0.3으로 고르다(모서리 근처 24pt에 걸쳐 바뀐다). q·size는 pt, scroll은 흐른 칸 수(0..1)
static float band_ramp(float2 q, float2 size, float scroll) {
    float phase = fract(q.y / size.y - scroll);
    float ramp = smoothstep(0.0, 1.0, abs(phase - 0.5) * 2.0);
    float dx = min(q.x, size.x - q.x);
    float dy = min(q.y, size.y - q.y);
    float side = smoothstep(-24.0, 24.0, dy - dx);
    return mix(0.3, ramp, side);
}

// 미리 곱한 알파의 색
static float4 paint(float3 rgb, float a) {
    return float4(rgb * a, a);
}

fragment float4 fx_fragment(VOut in [[stage_in]], constant Fx& u [[buffer(0)]]) {
    float2 px = in.pos.xy;
    float dpr = max(u.view.z, 0.25);
    float2 pt = px / dpr;
    float2 size = u.view.xy / dpr;
    float scroll = u.view.w;
    float3 accent = u.accent.rgb;
    float dim = u.amount.x;
    float glow = u.amount.y;
    float bottom = u.amount.z;
    float dots = u.amount.w;
    float rim = u.amount2.x;
    float breathe = u.radii.z;

    // 실시간 화면 칸 안인가(모서리를 따라 1px 부드럽게)
    float2 sc = u.stage.xy + u.stage.zw * 0.5;
    float sd = sd_round_rect(px - sc, u.stage.zw * 0.5, u.radii.x);
    float in_stage = clamp(0.5 - sd, 0.0, 1.0) * step(1.0, u.stage.z) * step(1.0, u.stage.w);

    // 밑이 어두운가(시안의 u_dark, 0 밝다, 1 어둡다): 화면 칸 안은 페이지 밝기 격자, 밖은 흐린 바탕의 모양(밝게·어둡게)
    float2 suv = clamp((px - u.stage.xy) / max(u.stage.zw, float2(1.0)), 0.0, 1.0);
    float light = mix(u.radii.w, page_luma(u, suv), in_stage);
    float dark = 1.0 - smoothstep(0.35, 0.75, light);

    // 1. 페이지 어둡게: 화면 칸 안을 어디서나 같은 6% 검정으로. 칸마다 밝기를 따라 바꾸면 밝은 그림 곁의
    //    같은 회색이 덜 어두워져 얼룩져 보인다
    float da = 0.06 * dim * in_stage;
    float4 c = float4(0.0, 0.0, 0.0, da);

    // 창 가장자리에서 안으로 들어온 거리(pt)와 아래에서 올라온 거리. 가운데는 어둡게만 한다:
    // 빛의 깃은 96pt 안쪽에서 1/1000 아래, 점 격자는 52pt, 아래 띠는 84pt, 사용자 테두리는 10pt 안에만 있다
    float2 p = pt - size * 0.5;
    float wd = max(-sd_round_rect(p, size * 0.5, u.radii.y / dpr), 0.0);
    float yb = size.y - pt.y;
    if (wd > 96.0 && yb > 84.0) {
        return c;
    }
    float ramp = band_ramp(pt, size, scroll);

    // 2. 가장자리 빛: 넓은 깃 + 밝은 안쪽 선. 흐르는 띠의 밝은 자리에서 알파 약 0.8, 띠 사이에서 약 0.2
    if (glow > 0.002) {
        float feather = exp(-wd * wd / (2.0 * 26.0 * 26.0));
        float line = exp(-wd / 1.8);
        float k = 0.25 + 0.75 * ramp;
        float a = (feather * mix(0.78, 0.66, dark) + line * 0.40) * k * 0.8 * glow * breathe;
        c = over(c, paint(mix(accent, DEEP, dark), a));
    }

    // 3. 아래쪽 진한 띠(약 84pt): 아래로 갈수록 진한 연보라
    if (bottom > 0.002 && yb < 84.0) {
        float bb = pow(clamp(1.0 - yb / 84.0, 0.0, 1.0), 1.7);
        c = over(c, paint(mix(accent, DEEP, bb), bb * 0.62 * bottom * breathe));
    }

    // 4. 점 격자: 7pt 칸에 약 1.5pt 네모 점, 둘 다 기기 픽셀 단위로 맞춰 또렷하다(격자는 창 가운데에 맞춘다).
    //    가장자리 띠(안으로 6~46pt) 안에만 있고, 평소에는 거의 보이지 않다가 흐르는 밝은 띠가 지나가는 자리와 아래쪽에서 밝아진다
    if (dots > 0.002 && wd < 52.0) {
        float cell = max(3.0, floor(7.0 * dpr + 0.5));
        float dsz = max(1.0, floor(1.5 * dpr + 0.5));
        float2 org = floor(u.view.xy * 0.5) - floor(u.view.xy * 0.5 / cell) * cell;
        float2 pxi = floor(px) - org;
        float2 ci = floor(pxi / cell);
        float2 m = pxi - ci * cell;
        if (m.x < dsz && m.y < dsz) {
            // 이 점의 가운데(pt): 점 하나는 한 값으로 칠해 가장자리가 갈라지지 않는다
            float2 cc = (ci * cell + org + dsz * 0.5) / dpr;
            float cwd = -sd_round_rect(cc - size * 0.5, size * 0.5, u.radii.y / dpr);
            float inband = (1.0 - smoothstep(6.0, 46.0, cwd)) * smoothstep(2.0, 5.0, cwd);
            float cr = band_ramp(cc, size, scroll);
            float cbot = pow(clamp(1.0 - (size.y - cc.y) / 70.0, 0.0, 1.0), 1.5);
            float lit = max(pow(cr, 4.0), cbot * 0.55);
            float a = inband * (0.05 + 0.95 * lit) * mix(0.85, 0.9, dark) * dots * breathe;
            c = over(c, paint(mix(INK, float3(1.0), dark), a));
        }
    }

    // 5. 사용자가 조종할 때의 옅은 테두리: 창 둘레의 가는 선과 아래쪽 약 10pt 띠(#cdd8f9 → #b6c8fc)
    if (rim > 0.002) {
        float hair = 1.0 - smoothstep(0.3, 1.6, wd);
        c = over(c, paint(mix(MIST, accent, dark), hair * mix(0.75, 0.7, dark) * rim));
        float kb = clamp(1.0 - yb / 10.0, 0.0, 1.0);
        float3 col = mix(float3(0.804, 0.847, 0.976), float3(0.714, 0.784, 0.988), kb);
        col = mix(col, DEEP, dark * 0.5);
        c = over(c, paint(col, pow(kb, 1.2) * mix(0.95, 0.85, dark) * rim));
    }
    return c;
}
"#;

// ---- Metal ----

/// `MTLClearColor`·`MTLRegion`·`CAFrameRateRange`: 메시지 인코딩을 맞추려고 둔다. Metal의 구조체는 이름 없는 typedef라 런타임 인코딩의 이름이 `?`다.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MTLClearColor {
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub alpha: f64,
}
unsafe impl Encode for MTLClearColor {
    const ENCODING: Encoding = Encoding::Struct("?",&[f64::ENCODING, f64::ENCODING, f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MTLOrigin {
    pub x: usize,
    pub y: usize,
    pub z: usize,
}
unsafe impl Encode for MTLOrigin {
    const ENCODING: Encoding = Encoding::Struct("?",&[usize::ENCODING, usize::ENCODING, usize::ENCODING]);
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MTLSize {
    pub width: usize,
    pub height: usize,
    pub depth: usize,
}
unsafe impl Encode for MTLSize {
    const ENCODING: Encoding = Encoding::Struct("?",&[usize::ENCODING, usize::ENCODING, usize::ENCODING]);
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MTLRegion {
    pub origin: MTLOrigin,
    pub size: MTLSize,
}
unsafe impl Encode for MTLRegion {
    const ENCODING: Encoding = Encoding::Struct("?",&[MTLOrigin::ENCODING, MTLSize::ENCODING]);
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CAFrameRateRange {
    pub minimum: f32,
    pub maximum: f32,
    pub preferred: f32,
}
unsafe impl Encode for CAFrameRateRange {
    const ENCODING: Encoding = Encoding::Struct("CAFrameRateRange", &[f32::ENCODING, f32::ENCODING, f32::ENCODING]);
}

#[repr(C)]
pub struct CGColorSpaceOpaque {
    _p: [u8; 0],
}
unsafe impl RefEncode for CGColorSpaceOpaque {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColorSpace", &[]));
}

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> *mut AnyObject;
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: *const c_void;
    fn CGColorSpaceCreateWithName(name: *const c_void) -> *mut CGColorSpaceOpaque;
    fn CGColorSpaceRelease(space: *mut CGColorSpaceOpaque);
}

/// `MTLPixelFormatBGRA8Unorm`.
const BGRA8: usize = 80;

/// 효과 층의 그릴 판(drawable) 수(`maximumDrawableCount`, 층이 받는 값은 2~3). `make_layer`가 정해 둔다.
pub const DRAWABLES: usize = 3;

/// 화면에 아직 보이지 않은 장 가운데 다음 장을 막는 장의 수(`FrameGate`): 한 장이 화면에 보일 때까지 다음 장은 그릴 판을 청하지 않는다.
pub const MAX_IN_FLIGHT: usize = 1;

/// 화면에 보이지 않은 채 쥐고 있을 수 있는 그릴 판의 수. 판 하나는 늘 화면에 걸려 있으므로, 이만큼 쥐고 있어도 판 모음에 빈 판이 하나 남는다:
/// `nextDrawable`이 판을 기다리지 않는다.
pub const MAX_HELD: usize = DRAWABLES - 1;

/// GPU가 끝낸 뒤 이만큼(초) 지나도 화면에 보였다는 알림이 없으면 그 장은 다음 장을 막지 않는다(판은 여전히 쥔 것으로 센다, `MAX_HELD`).
/// 창 크기를 바꾸는 중처럼 화면에 보이기가 늦어질 때 효과가 멈추지 않게 한다.
pub const STALE: f64 = 0.1;

/// GPU가 끝낸 뒤 이만큼(초) 지나도 알림이 없으면 그 판은 시스템이 버린 것으로 보고 세지 않는다: 알림이 끝내 오지 않아도 효과가 영영 멈추지 않게.
pub const FORGET: f64 = 1.0;

/// `MTLCommandBufferStatusError`.
const CB_ERROR: usize = 5;

/// 한 층에 그리라고 보낸 장들의 자리. 그릴 판은 GPU가 그 장을 끝냈을 때가 아니라 화면에 보이고 다음 장에 밀려났을 때 판 모음으로 돌아간다.
/// 그래서 장은 화면에 보였다는 알림(`addPresentedHandler`)이 와야 풀린다(명령 버퍼가 실패하거나 보내지 못한 장도 풀린다).
/// 풀리지 않은 장이 있으면 다음 장은 그릴 판을 청하지 않고 건너뛴다(`Gpu::draw`): 판이 모두 쓰이는 중에 `nextDrawable`을 부르면
/// 판이 날 때까지 메인 스레드가 최대 1초 멈춘다(창 크기를 바꾸는 중 GPU가 끝낸 판이 화면에 보이기를 기다리며 쌓일 때 등).
/// 알림은 Metal의 스레드에서 오므로 여러 스레드가 함께 쓴다(잠금은 몇 줄 동안만 쥔다).
#[derive(Clone, Debug, Default)]
pub struct FrameGate(Arc<Mutex<GateState>>);

#[derive(Debug, Default)]
struct GateState {
    next_id: u64,
    /// 보냈고 아직 화면에 보였다는 알림이 없는 장: 번호와 GPU가 끝낸 때.
    frames: Vec<(u64, Option<Instant>)>,
    /// GPU가 그리지 못한 장이 있었다(`take_failed`).
    failed: bool,
}

/// `FrameGate`에서 시작한 한 장. 어느 알림이 먼저 오든, 여러 번 오든 한 번만 풀린다.
#[derive(Clone, Debug)]
pub struct FrameTicket {
    gate: FrameGate,
    id: u64,
}

impl FrameGate {
    /// 한 장을 시작한다. 그릴 판을 기다리게 될 수 있으면 None이다(이번 장은 건너뛴다, `busy_at`).
    pub fn begin(&self) -> Option<FrameTicket> {
        self.begin_at(Instant::now())
    }

    pub fn begin_at(&self, now: Instant) -> Option<FrameTicket> {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if Self::blocked(&mut s, now) {
            return None;
        }
        let id = s.next_id;
        s.next_id += 1;
        s.frames.push((id, None));
        Some(FrameTicket { gate: self.clone(), id })
    }

    /// 지금은 다음 장을 그릴 수 없는가: 아직 화면에 보이지 않은 장이 다음 장을 막거나, 쥔 판이 `MAX_HELD`개다.
    pub fn busy(&self) -> bool {
        self.busy_at(Instant::now())
    }

    pub fn busy_at(&self, now: Instant) -> bool {
        Self::blocked(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()), now)
    }

    fn blocked(s: &mut GateState, now: Instant) -> bool {
        let age = |done: Option<Instant>| done.map(|d| now.saturating_duration_since(d).as_secs_f64());
        s.frames.retain(|&(_, done)| age(done).is_none_or(|a| a < FORGET));
        let blocking = s.frames.iter().filter(|&&(_, done)| age(done).is_none_or(|a| a < STALE)).count();
        blocking >= MAX_IN_FLIGHT || s.frames.len() >= MAX_HELD
    }

    /// GPU가 그리지 못한 장이 있었으면 true를 돌려주고 잊는다: 부른 쪽은 그 장이 화면에 그려지지 않았다고 보고 다시 그린다.
    pub fn take_failed(&self) -> bool {
        std::mem::take(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()).failed)
    }

    /// 같은 자리인가(복사본끼리).
    pub fn same(&self, other: &FrameGate) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    fn release(&self, id: u64) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).frames.retain(|&(f, _)| f != id);
    }
}

impl FrameTicket {
    /// 명령 버퍼가 끝났다(`ok`가 아니면 실패: 그 장은 화면에 보이지 않으므로 풀고, 실패했다고 적어 둔다).
    pub fn gpu_done(&self, ok: bool, now: Instant) {
        let mut s = self.gate.0.lock().unwrap_or_else(|e| e.into_inner());
        if !ok {
            s.failed = true;
            s.frames.retain(|&(f, _)| f != self.id);
        } else if let Some(f) = s.frames.iter_mut().find(|(f, _)| *f == self.id) {
            f.1.get_or_insert(now);
        }
    }

    /// 그 장이 화면에 보였다(또는 보이지 않고 버려졌다): 판 모음에 빈 판이 생긴다.
    pub fn presented(&self) {
        self.gate.release(self.id);
    }

    /// 그 장을 보내지 못했다(그릴 판이나 명령 버퍼가 없었다).
    pub fn cancel(&self) {
        self.gate.release(self.id);
    }
}

/// 장치·명령 큐·파이프라인(앱에 하나). Metal의 이 객체들은 어느 스레드에서 써도 된다(Apple 문서: MTLDevice·MTLCommandQueue·MTLRenderPipelineState는 스레드 안전).
pub struct Gpu {
    pub device: Retained<AnyObject>,
    queue: Retained<AnyObject>,
    pipeline: Retained<AnyObject>,
    /// 셰이더를 컴파일하는 데 든 시간(ms).
    pub compile_ms: f64,
}

// SAFETY: 위 문서대로 Metal 장치·큐·파이프라인 상태는 스레드 안전하고, 여기서는 바꾸지 않는다(새 명령 버퍼를 만들 뿐이다).
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

static GPU: OnceLock<Result<Gpu, String>> = OnceLock::new();

impl Gpu {
    /// 앱에 하나인 장치·파이프라인. 처음 부를 때 셰이더를 컴파일한다(다른 스레드가 컴파일 중이면 끝날 때까지 기다린다).
    pub fn shared() -> Result<&'static Gpu, String> {
        GPU.get_or_init(Gpu::new).as_ref().map_err(|e| e.clone())
    }

    /// 다 준비됐으면 그것(컴파일 중이거나 아직이면 None).
    pub fn ready() -> Option<&'static Gpu> {
        GPU.get().and_then(|g| g.as_ref().ok())
    }

    /// 뒤에서 미리 컴파일해 둔다: 덮는 화면을 처음 열 때 메인 스레드가 기다리지 않게.
    pub fn warm() {
        static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if GPU.get().is_some() || STARTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let _ = std::thread::Builder::new().name("overlay-fx-warm".into()).spawn(|| {
            let _ = Gpu::shared();
        });
    }

    fn new() -> Result<Gpu, String> {
        let started = Instant::now();
        // SAFETY: 표준 Metal 호출. Create·new로 시작하는 것은 +1로 받은 객체를 Retained가 놓는다. 오류 객체는 자동 해제 풀에 있는 동안 읽는다.
        objc2::rc::autoreleasepool(|_| unsafe {
            let raw = MTLCreateSystemDefaultDevice();
            let device: Retained<AnyObject> = Retained::from_raw(raw).ok_or_else(|| "no Metal device".to_string())?;
            let mut err: *mut AnyObject = std::ptr::null_mut();
            let lib: Option<Retained<AnyObject>> = msg_send![&*device, newLibraryWithSource: &*NSString::from_str(SHADER), options: std::ptr::null::<AnyObject>(), error: &mut err];
            let lib = lib.ok_or_else(|| format!("shader did not compile: {}", describe(err)))?;
            let vf: Option<Retained<AnyObject>> = msg_send![&*lib, newFunctionWithName: &*NSString::from_str("fx_vertex")];
            let ff: Option<Retained<AnyObject>> = msg_send![&*lib, newFunctionWithName: &*NSString::from_str("fx_fragment")];
            let (vf, ff) = (vf.ok_or("no vertex function")?, ff.ok_or("no fragment function")?);
            let da: Allocated<AnyObject> = msg_send![class!(MTLRenderPipelineDescriptor), alloc];
            let desc: Retained<AnyObject> = msg_send![da, init];
            let _: () = msg_send![&*desc, setVertexFunction: &*vf];
            let _: () = msg_send![&*desc, setFragmentFunction: &*ff];
            let atts: *mut AnyObject = msg_send![&*desc, colorAttachments];
            let a0: *mut AnyObject = msg_send![atts, objectAtIndexedSubscript: 0usize];
            let _: () = msg_send![a0, setPixelFormat: BGRA8];
            let mut err: *mut AnyObject = std::ptr::null_mut();
            let pipeline: Option<Retained<AnyObject>> = msg_send![&*device, newRenderPipelineStateWithDescriptor: &*desc, error: &mut err];
            let pipeline = pipeline.ok_or_else(|| format!("no pipeline: {}", describe(err)))?;
            let queue: Option<Retained<AnyObject>> = msg_send![&*device, newCommandQueue];
            let queue = queue.ok_or("no command queue")?;
            Ok(Gpu { device, queue, pipeline, compile_ms: started.elapsed().as_secs_f64() * 1000.0 })
        })
    }

    /// 텍스처 `target`에 한 장을 그리는 명령을 명령 버퍼에 넣는다.
    unsafe fn encode(&self, cb: &AnyObject, target: &AnyObject, u: &Uniforms) {
        // SAFETY: 부른 쪽이 살아 있는 명령 버퍼와 텍스처를 준다. 값은 setFragmentBytes로 복사된다(4KB 미만).
        unsafe {
            let rpd: Retained<AnyObject> = msg_send![class!(MTLRenderPassDescriptor), renderPassDescriptor];
            let atts: *mut AnyObject = msg_send![&*rpd, colorAttachments];
            let a0: *mut AnyObject = msg_send![atts, objectAtIndexedSubscript: 0usize];
            let _: () = msg_send![a0, setTexture: target];
            // MTLLoadActionClear, MTLStoreActionStore
            let _: () = msg_send![a0, setLoadAction: 2usize];
            let _: () = msg_send![a0, setStoreAction: 1usize];
            let _: () = msg_send![a0, setClearColor: MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 0.0 }];
            let enc: Option<Retained<AnyObject>> = msg_send![cb, renderCommandEncoderWithDescriptor: &*rpd];
            let Some(enc) = enc else { return };
            let _: () = msg_send![&*enc, setRenderPipelineState: &*self.pipeline];
            let _: () = msg_send![&*enc, setFragmentBytes: u as *const Uniforms as *const c_void, length: std::mem::size_of::<Uniforms>(), atIndex: 0usize];
            // MTLPrimitiveTypeTriangle
            let _: () = msg_send![&*enc, drawPrimitives: 3usize, vertexStart: 0usize, vertexCount: 3usize];
            let _: () = msg_send![&*enc, endEncoding];
        }
    }

    /// 효과를 그릴 `CAMetalLayer`를 만든다(투명, sRGB, 그릴 크기는 `draw`가 맞춘다). 배율(`contentsScale`)은 부른 쪽이 창에 맞춰 정한다.
    pub fn make_layer(&self) -> Retained<AnyObject> {
        // SAFETY: 표준 CAMetalLayer 생성과 설정. 색 공간은 층이 붙든 뒤 우리 몫을 놓는다.
        unsafe {
            let l: Retained<AnyObject> = msg_send![class!(CAMetalLayer), layer];
            let _: () = msg_send![&*l, setDevice: &*self.device];
            let _: () = msg_send![&*l, setPixelFormat: BGRA8];
            let _: () = msg_send![&*l, setFramebufferOnly: true];
            let _: () = msg_send![&*l, setOpaque: false];
            // 판의 수를 `FrameGate`의 셈과 맞춘다. 판을 기다리는 시간의 상한(1초)은 켜 둔다: 꺼지면 판이 날 때까지 영영 기다린다.
            // 더 짧게 정하는 방법은 없으므로 메인 스레드는 판이 남을 때만 청한다(`FrameGate`).
            let _: () = msg_send![&*l, setMaximumDrawableCount: DRAWABLES];
            let _: () = msg_send![&*l, setAllowsNextDrawableTimeout: true];
            let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            if !space.is_null() {
                let _: () = msg_send![&*l, setColorspace: space as *const CGColorSpaceOpaque];
                CGColorSpaceRelease(space);
            }
            // 보통은 기기 픽셀 그대로 그린다. 창 크기를 바꾸는 중 그릴 크기가 잠깐 층과 어긋나 늘어날 때만 부드럽게
            let _: () = msg_send![&*l, setMagnificationFilter: &*NSString::from_str("linear")];
            l
        }
    }

    /// 층에 한 장을 그린다. 그릴 크기가 `pixels`와 다르면 맞춘다. 앞 장이 아직 화면에 보이지 않았거나(`gate`) 그릴 판(drawable)을 얻지 못하면
    /// 이번 장은 건너뛰고 false다: 메인 스레드는 그릴 판을 기다리지 않는다. 건너뛴 장은 부른 쪽이 곧 다시 그린다.
    /// 보낸 장을 GPU가 그리지 못하면(명령 버퍼 실패) `gate`에 적고(`FrameGate::take_failed`) Metal의 스레드에서 `on_failed`를 부른다:
    /// 부른 쪽은 메인 스레드로 넘겨 다시 그린다.
    pub fn draw(&self, layer: &AnyObject, gate: &FrameGate, pixels: (usize, usize), u: &Uniforms, on_failed: fn(&FrameGate)) -> bool {
        let Some(ticket) = gate.begin() else { return false };
        // SAFETY: 표준 CAMetalLayer·MTLDrawable·MTLCommandBuffer 메시지. 자동 해제 풀 안에서 그릴 판을 쓰고 놓는다.
        // 알림 블록은 `ticket`(Arc)만 쓰므로 Metal의 스레드에서 불려도 된다. 장은 한 번만 풀리므로 알림이 겹쳐도 된다.
        let sent = objc2::rc::autoreleasepool(|_| unsafe {
            let cur: NSSize = msg_send![layer, drawableSize];
            let want = NSSize { width: pixels.0 as f64, height: pixels.1 as f64 };
            if (cur.width - want.width).abs() > 0.5 || (cur.height - want.height).abs() > 0.5 {
                let _: () = msg_send![layer, setDrawableSize: want];
            }
            let drawable: Option<Retained<AnyObject>> = msg_send![layer, nextDrawable];
            let Some(drawable) = drawable else { return false };
            let tex: *mut AnyObject = msg_send![&*drawable, texture];
            if tex.is_null() {
                return false;
            }
            let cb: Option<Retained<AnyObject>> = msg_send![&*self.queue, commandBuffer];
            let Some(cb) = cb else { return false };
            self.encode(&cb, &*tex, u);
            // 화면에 보였다는 알림(보이지 않고 버려진 판도 알린다). 없는 시스템이면 GPU가 끝냈을 때 푼다.
            let notified: Bool = msg_send![&*drawable, respondsToSelector: sel!(addPresentedHandler:)];
            let notified = notified.as_bool();
            if notified {
                let t = ticket.clone();
                let shown = block2::RcBlock::new(move |_d: *mut AnyObject| t.presented());
                let _: () = msg_send![&*drawable, addPresentedHandler: &*shown];
            }
            let _: () = msg_send![&*cb, presentDrawable: &*drawable];
            let (t, g) = (ticket.clone(), gate.clone());
            let done = block2::RcBlock::new(move |cb: *mut AnyObject| {
                let status: usize = if cb.is_null() { 0 } else { msg_send![cb, status] };
                let ok = status != CB_ERROR;
                t.gpu_done(ok, Instant::now());
                if !notified {
                    t.presented();
                }
                if !ok {
                    on_failed(&g);
                }
            });
            let _: () = msg_send![&*cb, addCompletedHandler: &*done];
            let _: () = msg_send![&*cb, commit];
            true
        });
        if !sent {
            ticket.cancel();
        }
        sent
    }

    /// 화면 밖 그릴 판(GPU 전용 저장). 예제가 앱과 같은 CPU 일을 잴 때 쓴다(`submit`).
    pub fn make_target(&self, pixels: (usize, usize)) -> Option<Retained<AnyObject>> {
        // SAFETY: 표준 Metal 텍스처 생성. MTLTextureUsageRenderTarget, MTLStorageModePrivate.
        unsafe {
            let desc: Retained<AnyObject> = msg_send![class!(MTLTextureDescriptor), texture2DDescriptorWithPixelFormat: BGRA8, width: pixels.0, height: pixels.1, mipmapped: false];
            let _: () = msg_send![&*desc, setUsage: 4usize];
            let _: () = msg_send![&*desc, setStorageMode: 2usize];
            msg_send![&*self.device, newTextureWithDescriptor: &*desc]
        }
    }

    /// `target`에 한 장을 그리라고 보내고 기다리지 않는다(앱이 층에 그릴 때와 같은 CPU 일).
    pub fn submit(&self, target: &AnyObject, u: &Uniforms) {
        // SAFETY: 표준 MTLCommandBuffer 메시지, 자동 해제 풀 안.
        objc2::rc::autoreleasepool(|_| unsafe {
            let cb: Option<Retained<AnyObject>> = msg_send![&*self.queue, commandBuffer];
            if let Some(cb) = cb {
                self.encode(&cb, target, u);
                let _: () = msg_send![&*cb, commit];
            }
        })
    }

    /// 화면 밖 텍스처에 한 장을 그려 RGBA8(미리 곱한 알파, 위에서 아래로) 바이트와 GPU가 쓴 시간(ms)을 돌려준다. 시험과 예제가 쓴다.
    pub fn render_offscreen(&self, pixels: (usize, usize), u: &Uniforms) -> Result<(Vec<u8>, f64), String> {
        let (w, h) = pixels;
        // SAFETY: 표준 Metal 호출. 관리 저장(Managed) 텍스처를 그린 뒤 CPU로 동기화하고 읽는다.
        objc2::rc::autoreleasepool(|_| unsafe {
            let desc: Retained<AnyObject> = msg_send![class!(MTLTextureDescriptor), texture2DDescriptorWithPixelFormat: BGRA8, width: w, height: h, mipmapped: false];
            // MTLTextureUsageShaderRead | RenderTarget, MTLStorageModeManaged
            let _: () = msg_send![&*desc, setUsage: 1usize | 4];
            let _: () = msg_send![&*desc, setStorageMode: 1usize];
            let tex: Option<Retained<AnyObject>> = msg_send![&*self.device, newTextureWithDescriptor: &*desc];
            let tex = tex.ok_or("no texture")?;
            let cb: Option<Retained<AnyObject>> = msg_send![&*self.queue, commandBuffer];
            let cb = cb.ok_or("no command buffer")?;
            self.encode(&cb, &tex, u);
            let blit: Option<Retained<AnyObject>> = msg_send![&*cb, blitCommandEncoder];
            if let Some(blit) = blit {
                let _: () = msg_send![&*blit, synchronizeResource: &*tex];
                let _: () = msg_send![&*blit, endEncoding];
            }
            let _: () = msg_send![&*cb, commit];
            let _: () = msg_send![&*cb, waitUntilCompleted];
            let start: f64 = msg_send![&*cb, GPUStartTime];
            let end: f64 = msg_send![&*cb, GPUEndTime];
            let mut bgra = vec![0u8; w * h * 4];
            let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: w, height: h, depth: 1 } };
            let _: () = msg_send![&*tex, getBytes: bgra.as_mut_ptr() as *mut c_void, bytesPerRow: w * 4, fromRegion: region, mipmapLevel: 0usize];
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            Ok((bgra, (end - start).max(0.0) * 1000.0))
        })
    }
}

/// NSError의 설명(없으면 "unknown").
unsafe fn describe(err: *mut AnyObject) -> String {
    if err.is_null() {
        return "unknown".into();
    }
    // SAFETY: 살아 있는(자동 해제 풀 안의) NSError.
    unsafe {
        let d: Option<Retained<NSString>> = msg_send![err, localizedDescription];
        d.map(|s| s.to_string()).unwrap_or_else(|| "unknown".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn geo() -> Geometry {
        Geometry { width: 400.0, height: 300.0, stage: (20.0, 80.0, 360.0, 200.0), stage_radius: 12.0, window_radius: 12.0, scale: 1.0 }
    }

    /// (x, y)(왼쪽 위 원점) 픽셀의 RGBA.
    fn at(img: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        let i = (y * w + x) * 4;
        [img[i], img[i + 1], img[i + 2], img[i + 3]]
    }

    #[test]
    fn the_uniform_block_matches_the_shader_struct_layout() {
        // MSL의 Fx: float4 6개 + 밝기 격자 float4 40개
        assert_eq!(std::mem::size_of::<Uniforms>(), (6 + LUMA_N / 4) * 16);
        assert!(std::mem::size_of::<Uniforms>() < 4096, "setFragmentBytes takes at most 4KB");
    }

    #[test]
    fn the_looks_follow_the_agent_and_user_presets() {
        let w = values(Look::Working);
        assert!(w.dim == 1.0 && w.glow == 1.0 && w.bottom == 1.0 && w.dots == 1.0 && w.rim == 0.0 && w.breathe == 0.0, "agent at work: light dim and every edge layer");
        let i = values(Look::Idle);
        assert!(i.glow < w.glow && i.dots < w.dots && i.scroll < w.scroll && i.scroll > 0.0 && i.breathe > 0.0, "waiting: quieter and slower but still moving and breathing");
        let u = values(Look::User);
        assert!(u.dim == 0.0 && u.glow == 0.0 && u.bottom == 0.0 && u.dots == 0.0 && u.rim == 1.0, "user in control: no dim, only the faint rim");
        let h = values(Look::Held);
        assert_eq!(h.dim, 0.0, "take-over: the real page is never dimmed");
        assert!(h.glow == i.glow && h.bottom == i.bottom && h.dots == i.dots && h.scroll == i.scroll && h.breathe == i.breathe, "take-over keeps the quiet edge glow of a waiting AI");
        assert_eq!(h.rim, 1.0, "take-over adds the user rim");
        assert!(!values(Look::Off).visible());
    }

    /// 직접 조작 중의 판: 가운데(진짜 페이지)는 아무것도 그리지 않고, 가장자리 빛·아래 띠와 사용자 테두리만 그린다. 페이지 밝기 격자가 창 전체를 덮어도(화면 칸 = 창) 어둡게 하지 않는다.
    #[test]
    fn the_take_over_look_draws_only_at_the_window_edge() {
        let gpu = match Gpu::shared() {
            Ok(g) => g,
            Err(e) if e.contains("no Metal device") => return,
            Err(e) => panic!("{e}"),
        };
        let g = Geometry { width: 400.0, height: 300.0, stage: (0.0, 0.0, 400.0, 300.0), stage_radius: 12.0, window_radius: 12.0, scale: 1.0 };
        let (w, h) = g.pixels();
        let t0 = Instant::now();
        for reduce in [false, true] {
            let mut s = FxState::new(t0);
            s.set_look(Look::Held, reduce, false, t0);
            s.advance(t0);
            s.luma = [1.0; LUMA_N];
            let img = gpu.render_offscreen((w, h), &s.uniforms(&g, t0)).unwrap().0;
            for yy in (100..200).step_by(7) {
                for xx in (110..290).step_by(7) {
                    assert_eq!(at(&img, w, xx, yy), [0, 0, 0, 0], "the real page stays clear at ({xx}, {yy}) (reduce {reduce})");
                }
            }
            let edge = at(&img, w, 1, 150);
            assert!(edge[3] > 60 && edge[2] > edge[0], "periwinkle glow and rim at the edge (reduce {reduce}): {edge:?}");
            let bottom = at(&img, w, 200, h - 1);
            assert!(bottom[3] > 180, "the bottom band and the rim (reduce {reduce}): {bottom:?}");
        }
    }

    #[test]
    fn a_look_change_morphs_with_ease_in_out_over_350ms() {
        let t0 = Instant::now();
        let mut s = FxState::new(t0);
        s.set_look(Look::Working, false, false, t0);
        assert_eq!(s.current(t0), values(Look::Working), "the first look is set without a morph");
        s.set_look(Look::User, false, true, t0);
        let mid = s.current(t0 + Duration::from_millis(175));
        assert!((mid.dim - 0.5).abs() < 0.05 && (mid.rim - 0.5).abs() < 0.05, "half way at half the time: {mid:?}");
        let early = s.current(t0 + Duration::from_millis(50));
        assert!(early.dim > 0.95, "ease-in: it starts slowly: {}", early.dim);
        assert_eq!(s.current(t0 + Duration::from_millis(360)), values(Look::User));
        assert!(s.morphing(t0 + Duration::from_millis(300)) && !s.morphing(t0 + Duration::from_millis(400)));
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-9 && ease_in_out(0.0) == 0.0 && ease_in_out(1.0) == 1.0);
    }

    #[test]
    fn taking_over_never_dims_the_real_page_even_while_morphing() {
        let t0 = Instant::now();
        for (from, reduce) in [(Look::Working, false), (Look::Idle, false), (Look::Working, true)] {
            let mut s = FxState::new(t0);
            s.set_look(from, reduce, false, t0);
            s.set_look(Look::Held, reduce, true, t0);
            for ms in [0, 50, 100, 175, 300] {
                let v = s.current(t0 + Duration::from_millis(ms));
                assert_eq!(v.dim, 0.0, "{from:?} → Held at {ms}ms (reduce {reduce}): {v:?}");
            }
        }
    }

    #[test]
    fn idle_keeps_moving_but_reduce_motion_and_the_user_look_stop_the_clock() {
        let t0 = Instant::now();
        let mut s = FxState::new(t0);
        s.set_look(Look::Idle, false, false, t0);
        assert!(s.animating(t0), "waiting for the next command still flows and breathes");
        let before = s.uniforms(&geo(), t0);
        s.advance(t0);
        s.advance(t0 + Duration::from_millis(50));
        s.advance(t0 + Duration::from_millis(100));
        let after = s.uniforms(&geo(), t0 + Duration::from_millis(100));
        assert!(after.view[3] != before.view[3] && after.radii[2] < before.radii[2], "the bands scroll and the glow breathes while idle");
        s.set_look(Look::User, false, true, t0 + Duration::from_millis(100));
        assert!(s.animating(t0 + Duration::from_millis(200)), "frames run through the morph");
        assert!(!s.animating(t0 + Duration::from_secs(2)), "the user look is static: no frames needed");
        let mut r = FxState::new(t0);
        r.set_look(Look::Working, true, false, t0);
        r.advance(t0);
        r.advance(t0 + Duration::from_millis(100));
        assert!(!r.animating(t0 + Duration::from_millis(100)), "reduce motion draws one still frame");
        assert_eq!(r.uniforms(&geo(), t0), r.uniforms(&geo(), t0 + Duration::from_millis(100)), "reduce motion: time does not move");
    }

    #[test]
    fn a_long_pause_does_not_make_the_flow_jump() {
        let t0 = Instant::now();
        let mut s = FxState::new(t0);
        s.set_look(Look::Working, false, false, t0);
        s.advance(t0);
        let f0 = s.uniforms(&geo(), t0).view[3];
        s.advance(t0 + Duration::from_secs(30));
        let f1 = s.uniforms(&geo(), t0 + Duration::from_secs(30)).view[3];
        assert!((f1 - f0).abs() < 0.03, "a hidden overlay resumes where it was: {f0} -> {f1}");
    }

    #[test]
    fn the_stage_maps_to_top_left_device_pixels() {
        let g = geo();
        let mut s = FxState::new(Instant::now());
        s.set_look(Look::Working, false, false, Instant::now());
        let u = s.uniforms(&Geometry { scale: 2.0, ..g }, Instant::now());
        assert_eq!(u.view[..3], [800.0, 600.0, 2.0]);
        assert_eq!(u.stage, [40.0, 40.0, 720.0, 400.0]);
        assert_eq!(u.radii[..2], [24.0, 24.0], "corner radii in device pixels");
    }

    /// 앱이 부르는 메시지의 인자 형식이 런타임의 것과 맞는가(디버그 빌드의 objc2는 틀리면 멈춘다): 화면 새로 고침 시계의 빈도 범위.
    #[test]
    fn the_display_link_frame_rate_range_matches_the_runtime_encoding() {
        let Some(cls) = objc2::runtime::AnyClass::get(c"CADisplayLink") else { return };
        let Some(m) = cls.instance_method(objc2::sel!(setPreferredFrameRateRange:)) else { return };
        let arg = m.argument_type(2).expect("one argument");
        let arg = arg.to_str().expect("ascii encoding");
        assert!(CAFrameRateRange::ENCODING.equivalent_to_str(arg), "runtime says {arg}");
    }

    /// 앱이 쓰는 층에 그려 본다(창에 붙이지 않은 층): 그릴 크기 맞추기, 그릴 판 얻기, 내보내기까지.
    #[test]
    fn the_effect_layer_takes_a_frame() {
        let gpu = match Gpu::shared() {
            Ok(g) => g,
            Err(e) if e.contains("no Metal device") => return,
            Err(e) => panic!("{e}"),
        };
        let layer = gpu.make_layer();
        let t0 = Instant::now();
        let mut s = FxState::new(t0);
        s.set_look(Look::Working, false, false, t0);
        let u = s.uniforms(&geo(), t0);
        let n: usize = unsafe { msg_send![&*layer, maximumDrawableCount] };
        assert_eq!(n, DRAWABLES, "the layer has as many drawables as the gate counts on");
        let timeout: Bool = unsafe { msg_send![&*layer, allowsNextDrawableTimeout] };
        assert!(timeout.as_bool(), "nextDrawable never waits forever");
        let gate = FrameGate::default();
        fn no_fail(_: &FrameGate) {
            panic!("the frame failed on the GPU");
        }
        assert!(gpu.draw(&layer, &gate, (64, 48), &u, no_fail), "a drawable was available and the frame was committed");
        let size: NSSize = unsafe { msg_send![&*layer, drawableSize] };
        assert_eq!((size.width, size.height), (64.0, 48.0));
        // 그 장이 화면에 보였다는 알림이 오면(창에 붙지 않은 층이면 버려졌다는 알림이나, 늦으면 `STALE`) 다음 장을 그릴 수 있다
        let waited = Instant::now();
        while gate.busy() && waited.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!gate.busy(), "the frame left the gate");        assert!(!gate.take_failed());
        // 앞 장이 아직 화면에 보이지 않았으면 그릴 판을 청하지 않고(기다리지 않고) 건너뛴다: 층도 건드리지 않는다
        let held = FrameGate::default();
        let t = held.begin().expect("first frame");
        assert!(!gpu.draw(&layer, &held, (32, 24), &u, no_fail), "a frame not yet on screen makes this one skip");
        let size: NSSize = unsafe { msg_send![&*layer, drawableSize] };
        assert_eq!((size.width, size.height), (64.0, 48.0), "the skipped frame did not touch the layer");
        t.presented();
        assert!(gpu.draw(&layer, &held, (32, 24), &u, no_fail), "once it is on screen the next frame goes out");
    }

    /// GPU가 끝낸 장도 화면에 보이기 전에는 그 판이 판 모음으로 돌아가지 않으므로 다음 장을 막는다: 창 크기를 바꾸는 중에 끝낸 판이 쌓여도
    /// `nextDrawable`이 메인 스레드를 멈추게 하지 않는다. 보였다는 알림이 오거나 명령 버퍼가 실패하면 풀린다.
    #[test]
    fn a_frame_blocks_the_next_one_until_its_drawable_is_presented_not_merely_finished() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let g = FrameGate::default();
        assert!(!g.busy_at(t0));
        let a = g.begin_at(t0).expect("first frame");
        assert!(g.busy_at(t0) && g.begin_at(t0).is_none(), "a second frame does not start while the first is in flight");
        a.gpu_done(true, at(5));
        assert!(g.busy_at(at(6)), "the GPU finished, but the drawable is not on screen yet: still held");
        a.presented();
        assert!(!g.busy_at(at(7)), "presented: its drawable can come back");
        let b = g.begin_at(at(8)).expect("next frame");
        // 알림이 겹치거나(실패 뒤 버려졌다는 알림) 앞 장의 알림이 늦게 와도 지금 장은 풀리지 않는다
        a.presented();
        a.cancel();
        assert!(g.busy_at(at(9)), "a stale ticket does not free the current frame");
        // 실패한 명령 버퍼는 화면에 보이지 않는다: 바로 풀고 실패를 알린다(한 번만)
        b.gpu_done(false, at(10));
        assert!(!g.busy_at(at(10)), "a failed command buffer frees the gate");
        assert!(g.take_failed() && !g.take_failed(), "the failure is reported once");
        // 보내지 못한 장은 바로 풀린다
        let c = g.begin_at(at(11)).expect("frame after the failure");
        c.cancel();
        assert!(!g.busy_at(at(11)));
        let other = g.clone();
        let _d = other.begin_at(at(12)).expect("clones share the gate");
        assert!(g.busy_at(at(12)) && g.same(&other) && !g.same(&FrameGate::default()));
    }

    /// 보였다는 알림이 늦으면(창 크기를 바꾸는 중) 한 장 더 그리되, 화면에 걸린 판 하나와 함께 판 모음을 다 쓰지는 않는다.
    /// 알림이 끝내 오지 않는 판은 `FORGET` 뒤에 세지 않는다(효과가 영영 멈추지 않게).
    #[test]
    fn late_presentation_never_lets_held_drawables_fill_the_pool() {
        const { assert!(MAX_IN_FLIGHT < MAX_HELD && MAX_HELD < DRAWABLES, "one drawable is on screen and one stays free") };
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let stale = (STALE * 1000.0) as u64;
        let g = FrameGate::default();
        let a = g.begin_at(t0).expect("first frame");
        assert!(g.busy_at(at(stale + 50)), "not finished on the GPU yet: never stale");
        a.gpu_done(true, at(10));
        assert!(g.busy_at(at(10 + stale - 1)), "finished but not yet presented");
        let b = g.begin_at(at(10 + stale)).expect("presentation is late: one more frame");
        b.gpu_done(true, at(10 + stale + 5));
        let late = at(10 + stale * 3);
        assert!(g.busy_at(late), "{MAX_HELD} drawables held off screen plus the one on screen fill the pool: skip, do not wait");
        b.presented();
        assert!(!g.busy_at(late), "one came back");
        let forget = (FORGET * 1000.0) as u64;
        let c = g.begin_at(late).expect("frame");
        c.gpu_done(true, late + Duration::from_millis(5));
        assert!(g.busy_at(at(10 + forget - 1)), "a never-presented drawable still counts until FORGET");
        assert!(!g.busy_at(at(10 + forget + 1)), "after FORGET it is taken as discarded");
    }

    /// 왼쪽 절반이 흰색, 오른쪽 절반이 검은색인 그림.
    fn half_white() -> *mut CGImageOpaque {
        unsafe {
            let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            let ctx = CGBitmapContextCreate(std::ptr::null_mut(), 320, 200, 8, 0, space, RGBA_PREMULTIPLIED);
            CGColorSpaceRelease(space);
            let r = |x: f64, w: f64| objc2_foundation::NSRect { origin: objc2_foundation::NSPoint { x, y: 0.0 }, size: NSSize { width: w, height: 200.0 } };
            CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
            CGContextFillRect(ctx, r(0.0, 160.0));
            CGContextSetRGBFillColor(ctx, 0.0, 0.0, 0.0, 1.0);
            CGContextFillRect(ctx, r(160.0, 160.0));
            let img = CGBitmapContextCreateImage(ctx);
            CGContextRelease(ctx);
            img
        }
    }

    #[test]
    fn the_page_brightness_grid_follows_the_picture() {
        let img = half_white();
        let g = unsafe { luma_grid(img) }.expect("grid");
        unsafe { CGImageRelease(img) };
        for y in 0..LUMA_H {
            assert!(g[y * LUMA_W] > 0.95 && g[y * LUMA_W + 6] > 0.95, "left half is white: row {y}");
            assert!(g[y * LUMA_W + 9] < 0.05 && g[y * LUMA_W + 15] < 0.05, "right half is black: row {y}");
        }
        assert!(unsafe { luma_grid(std::ptr::null()) }.is_none());
    }

    /// 점 격자는 가장자리 띠 안에만 기기 픽셀에 맞춰 또렷하게 찍히고(2배에서 14px 칸에 3px 점, 번짐 없음), 밝은 곳에서는 남보라, 어두운 곳에서는 흰색이다.
    /// 가운데는 고른 옅은 어둡게뿐이다.
    #[test]
    fn edge_dots_are_crisp_indigo_on_light_and_white_on_dark_and_the_centre_is_clean() {
        let gpu = match Gpu::shared() {
            Ok(g) => g,
            Err(e) if e.contains("no Metal device") => return,
            Err(e) => panic!("{e}"),
        };
        let g = Geometry { scale: 2.0, ..geo() };
        let (w, h) = g.pixels();
        let t0 = Instant::now();
        let draw = |light: bool| {
            let mut s = FxState::new(t0);
            s.set_look(Look::Working, false, false, t0);
            s.luma = [if light { 1.0 } else { 0.0 }; LUMA_N];
            s.backdrop_light = light;
            gpu.render_offscreen((w, h), &s.uniforms(&g, t0)).unwrap().0
        };
        // 격자는 창 가운데에 맞춘다: 800×600px에서 14px 칸의 첫 점은 x 8px, y 6px. 왼쪽 가장자리에서 약 25pt 안쪽 점 칸(x 50~52px)을,
        // 밝은 띠가 머무는 높이(창의 약 82%, y 496px)에서 본다. 점 바로 오른쪽(53px)과 그 옆(54px)은 점이 아니다(빛의 깃만 픽셀마다 조금씩 옅어진다)
        let (y, dot, edge, gap) = (496, 52, 53, 54);
        for light in [true, false] {
            let img = draw(light);
            let (d, e, s) = (at(&img, w, dot, y), at(&img, w, edge, y), at(&img, w, gap, y));
            assert!(d[3] as i32 - e[3] as i32 > 40, "a dot stands out from the pixel next to it (light {light}): {d:?} {e:?}");
            assert!((e[3] as i32 - s[3] as i32).abs() <= 3, "no soft edge: the pixel next to a dot is like the gap (light {light}): {e:?} {s:?}");
            let (dr, db) = (d[0] as f32 - s[0] as f32, d[2] as f32 - s[2] as f32);
            if light {
                assert!(dr < db * 0.6, "indigo dots on a light page: {d:?} over {s:?}");
            } else {
                assert!(dr > db * 0.8, "white dots on a dark page: {d:?} over {s:?}");
            }
            // 가운데(가장자리 빛과 아래 띠에서 먼 곳)는 모두 같은 검정 몇 %다: 얼룩도 점도 없다
            let mid = at(&img, w, 400, 300);
            assert!(mid[0] == 0 && mid[1] == 0 && mid[2] == 0 && (10..=24).contains(&mid[3]), "a flat light dim in the centre: {mid:?}");
            for yy in (200..400).step_by(3) {
                for xx in (220..580).step_by(3) {
                    assert_eq!(at(&img, w, xx, yy), mid, "the centre is clean at ({xx}, {yy})");
                }
            }
        }
    }

    /// 셰이더를 실제로 컴파일해 화면 밖에 그려 본다: 모양마다 보여야 할 것이 보이는가.
    #[test]
    fn the_shader_compiles_and_each_look_draws_what_it_should() {
        let gpu = match Gpu::shared() {
            Ok(g) => g,
            Err(e) if e.contains("no Metal device") => return,
            Err(e) => panic!("{e}"),
        };
        let g = geo();
        let (w, h) = g.pixels();
        let t0 = Instant::now();
        let draw = |look: Look, reduce: bool| {
            let mut s = FxState::new(t0);
            s.set_look(look, reduce, false, t0);
            s.advance(t0);
            gpu.render_offscreen((w, h), &s.uniforms(&g, t0)).unwrap().0
        };
        let working = draw(Look::Working, false);
        // 화면 칸 한가운데: 페이지가 옅게 어두워진다(검정 5~8%)
        let mid = at(&working, w, 200, 120);
        assert!(mid[..3] == [0, 0, 0] && (10..=24).contains(&mid[3]), "agent at work dims the page lightly: {mid:?}");
        // 왼쪽 가장자리: 연보라 빛(파랑이 빨강보다 크다)
        let edge = at(&working, w, 1, 150);
        assert!(edge[3] > 60 && edge[2] > edge[0], "periwinkle glow hugs the edge: {edge:?}");
        // 맨 아래: 진한 띠
        let bottom = at(&working, w, 200, h - 2);
        assert!(bottom[3] > 150 && bottom[2] > bottom[0], "a strong bottom band: {bottom:?}");
        let user = draw(Look::User, false);
        assert_eq!(at(&user, w, 200, 120)[3], 0, "user in control: the page is not dimmed");
        assert!(at(&user, w, 0, 150)[3] > 100, "user in control: a hairline rim all round: {:?}", at(&user, w, 0, 150));
        assert_eq!(at(&user, w, 4, 150)[3], 0, "user in control: no side glow");
        let rim = at(&user, w, 200, h - 1);
        assert!(rim[3] > 180, "user in control: the bottom of the rim is a little thicker: {rim:?}");
        assert_eq!(at(&user, w, 200, h - 14)[3], 0, "the rim is thin");
        let off = draw(Look::Off, false);
        assert!(off.iter().all(|b| *b == 0), "off draws nothing");
        // 동작 줄이기: 같은 모양으로 그린다(멈춘 시간)
        let still = draw(Look::Working, true);
        assert!(at(&still, w, 200, 120) == mid && at(&still, w, 200, h - 2)[3] > 150, "reduce motion keeps the look, only the motion stops");
    }
}
