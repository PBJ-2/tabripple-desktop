//! 개발용: 덮는 화면의 효과(`src/overlay_fx.rs`)를 화면 밖에서 그려 PNG로 남긴다. 창을 띄우지 않는다(비트맵에만 그린다).
//!
//! 사용법: `cargo run --example overlay_fx_shots -- <출력 폴더>`
//! 모양(AI 작업 중·대기·사용자 조종·동작 줄이기·옮겨 가는 중)과 시간 몇 개, 흰 페이지·사진이 많은 페이지·어두운 페이지 위에 그린다.
//! 덮는 화면 전체(흐린 바탕, 화면 칸, 효과, AI 커서, 안내 글, 조종권 막대, 오른쪽 위 닫기 단추)는 앱과 같은 치수로 흉내 낸 그림이다:
//! 막대와 단추의 유리 재질(NSVisualEffectView)은 화면 밖에서 그려지지 않으므로 같은 색의 반투명 판으로 대신한다.
//! 끝에 효과 한 장을 그리는 데 드는 GPU 시간과 60장/초로 그릴 때의 CPU 사용률을 잰다.

#[path = "../src/overlay_fx.rs"]
mod overlay_fx;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use overlay_fx::{CLOSE_D, CLOSE_INSET, FxState, Geometry, Gpu, Look};
use std::time::{Duration, Instant};

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

/// 출력 배율(pt당 픽셀): 레티나 화면과 같게.
const OUT: f64 = 2.0;
/// 앱의 덮는 화면 치수(agent_ui.rs와 같다).
const OV_SIDE: f64 = 20.0;
const OV_TOP: f64 = CLOSE_INSET + CLOSE_D + 8.0;
const BAR_BOTTOM: f64 = 14.0;
const BAR_H: f64 = 44.0;
const CAPTION_H: f64 = 18.0;

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect { origin: NSPoint { x, y }, size: NSSize { width: w, height: h } }
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn rgba(r: f64, g: f64, b: f64, a: f64) -> Retained<AnyObject> {
    unsafe { msg_send![class!(NSColor), colorWithSRGBRed: r, green: g, blue: b, alpha: a] }
}

fn hex(v: u32, a: f64) -> Retained<AnyObject> {
    rgba(((v >> 16) & 0xff) as f64 / 255.0, ((v >> 8) & 0xff) as f64 / 255.0, (v & 0xff) as f64 / 255.0, a)
}

/// sRGB 비트맵(크기는 pt, 픽셀은 `scale`배).
fn bitmap(w: f64, h: f64, scale: f64) -> Retained<AnyObject> {
    unsafe {
        let a: Allocated<AnyObject> = msg_send![class!(NSBitmapImageRep), alloc];
        let null: *mut *mut u8 = std::ptr::null_mut();
        let rep: Retained<AnyObject> = msg_send![a, initWithBitmapDataPlanes: null, pixelsWide: (w * scale).round() as isize, pixelsHigh: (h * scale).round() as isize, bitsPerSample: 8isize, samplesPerPixel: 4isize, hasAlpha: true, isPlanar: false, colorSpaceName: &*ns("NSDeviceRGBColorSpace"), bytesPerRow: 0isize, bitsPerPixel: 0isize];
        let srgb: Retained<AnyObject> = msg_send![class!(NSColorSpace), sRGBColorSpace];
        let rep: Retained<AnyObject> = msg_send![&*rep, bitmapImageRepByRetaggingWithColorSpace: &*srgb];
        let _: () = msg_send![&*rep, setSize: NSSize { width: w, height: h }];
        rep
    }
}

/// 비트맵에 그린다(좌표는 pt, 왼쪽 아래 원점).
fn draw_into(rep: &AnyObject, f: impl FnOnce()) {
    unsafe {
        let ctx: Retained<AnyObject> = msg_send![class!(NSGraphicsContext), graphicsContextWithBitmapImageRep: rep];
        let _: () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
        let _: () = msg_send![class!(NSGraphicsContext), setCurrentContext: &*ctx];
        // NSImageInterpolationHigh
        let _: () = msg_send![&*ctx, setImageInterpolation: 3usize];
        f();
        let _: () = msg_send![&*ctx, flushGraphics];
        let _: () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
    }
}

fn fill(r: NSRect, color: &AnyObject, radius: f64) {
    unsafe {
        let p: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPathWithRoundedRect: r, xRadius: radius, yRadius: radius];
        let _: () = msg_send![color, setFill];
        let _: () = msg_send![&*p, fill];
    }
}

fn stroke(r: NSRect, color: &AnyObject, radius: f64, width: f64) {
    unsafe {
        let p: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPathWithRoundedRect: r, xRadius: radius, yRadius: radius];
        let _: () = msg_send![&*p, setLineWidth: width];
        let _: () = msg_send![color, setStroke];
        let _: () = msg_send![&*p, stroke];
    }
}

fn font(size: f64, weight: f64) -> Retained<AnyObject> {
    unsafe { msg_send![class!(NSFont), systemFontOfSize: size, weight: weight] }
}

fn attributed(text: &str, font: &AnyObject, color: &AnyObject) -> Retained<AnyObject> {
    unsafe {
        let d: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), dictionary];
        let _: () = msg_send![&*d, setObject: font, forKey: &*ns("NSFont")];
        let _: () = msg_send![&*d, setObject: color, forKey: &*ns("NSColor")];
        let a: Allocated<AnyObject> = msg_send![class!(NSAttributedString), alloc];
        msg_send![a, initWithString: &*ns(text), attributes: &*d]
    }
}

fn text_w(text: &str, f: &AnyObject) -> f64 {
    let s = attributed(text, f, &rgba(0.0, 0.0, 0.0, 1.0));
    let size: NSSize = unsafe { msg_send![&*s, size] };
    size.width.ceil()
}

fn text(s: &str, at: NSPoint, size: f64, weight: f64, color: &AnyObject) {
    let a = attributed(s, &font(size, weight), color);
    unsafe {
        let _: () = msg_send![&*a, drawAtPoint: at];
    }
}

/// SF Symbols 그림을 `color`로 `r`에 그린다.
fn symbol(name: &str, size: f64, weight: f64, color: &AnyObject, r: NSRect) {
    unsafe {
        let img: Option<Retained<AnyObject>> = msg_send![class!(NSImage), imageWithSystemSymbolName: &*ns(name), accessibilityDescription: std::ptr::null::<NSString>()];
        let Some(img) = img else { return };
        let sized: Retained<AnyObject> = msg_send![class!(NSImageSymbolConfiguration), configurationWithPointSize: size, weight: weight];
        let colors: Retained<AnyObject> = msg_send![class!(NSArray), arrayWithObject: color];
        let palette: Retained<AnyObject> = msg_send![class!(NSImageSymbolConfiguration), configurationWithPaletteColors: &*colors];
        let cfg: Retained<AnyObject> = msg_send![&*sized, configurationByApplyingConfiguration: &*palette];
        let img: Option<Retained<AnyObject>> = msg_send![&*img, imageWithSymbolConfiguration: &*cfg];
        let Some(img) = img else { return };
        let s: NSSize = msg_send![&*img, size];
        let at = rect(r.origin.x + (r.size.width - s.width) / 2.0, r.origin.y + (r.size.height - s.height) / 2.0, s.width, s.height);
        let _: () = msg_send![&*img, drawInRect: at, fromRect: rect(0.0, 0.0, 0.0, 0.0), operation: 2usize, fraction: 1.0f64];
    }
}

fn draw_rep(rep: &AnyObject, r: NSRect) {
    unsafe {
        let _: Bool = msg_send![rep, drawInRect: r, fromRect: rect(0.0, 0.0, 0.0, 0.0), operation: 2usize, fraction: 1.0f64, respectFlipped: true, hints: std::ptr::null::<AnyObject>()];
    }
}
use objc2::runtime::Bool;

fn clip_rounded(r: NSRect, radius: f64) {
    unsafe {
        let p: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPathWithRoundedRect: r, xRadius: radius, yRadius: radius];
        let _: () = msg_send![&*p, addClip];
    }
}

fn save() {
    unsafe {
        let _: () = msg_send![class!(NSGraphicsContext), saveGraphicsState];
    }
}

fn restore() {
    unsafe {
        let _: () = msg_send![class!(NSGraphicsContext), restoreGraphicsState];
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    /// 흰 바탕의 글 페이지.
    Article,
    /// 사진·색이 많은 쇼핑 페이지(스크린숏 같은).
    Shop,
    /// 어두운 페이지.
    Dark,
}

/// 흉내 낸 웹 페이지(`w`×`h` pt).
fn page(kind: Page, w: f64, h: f64) -> Retained<AnyObject> {
    let rep = bitmap(w, h, OUT);
    let dark = kind == Page::Dark;
    let (bg, ink, soft, line) = if dark { (0x16181d, 0xe8eaf0, 0x9aa0ad, 0x2a2e37) } else { (0xffffff, 0x1d1f24, 0x6b7280, 0xe6e8ec) };
    draw_into(&rep, || {
        fill(rect(0.0, 0.0, w, h), &hex(bg, 1.0), 0.0);
        // 머리줄
        fill(rect(0.0, h - 56.0, w, 56.0), &hex(if dark { 0x1d2027 } else { 0xfafafa }, 1.0), 0.0);
        fill(rect(0.0, h - 57.0, w, 1.0), &hex(line, 1.0), 0.0);
        text(if kind == Page::Shop { "MARKETPLACE" } else { "The Daily Notes" }, NSPoint { x: 28.0, y: h - 38.0 }, 18.0, 0.4, &hex(ink, 1.0));
        let mut x = w - 360.0;
        for item in ["News", "Topics", "Search", "Sign in"] {
            text(item, NSPoint { x, y: h - 35.0 }, 13.0, 0.0, &hex(soft, 1.0));
            x += 80.0;
        }
        match kind {
            Page::Article | Page::Dark => {
                text("How small teams ship calm software", NSPoint { x: 80.0, y: h - 130.0 }, 30.0, 0.5, &hex(ink, 1.0));
                text("A long read on focus, review and the quiet parts of the job", NSPoint { x: 80.0, y: h - 162.0 }, 15.0, 0.0, &hex(soft, 1.0));
                fill(rect(80.0, h - 420.0, 520.0, 230.0), &hex(if dark { 0x2b3545 } else { 0xdfe7f1 }, 1.0), 10.0);
                fill(rect(120.0, h - 390.0, 180.0, 120.0), &hex(if dark { 0x3d4b63 } else { 0xb9c9dd }, 1.0), 60.0);
                let mut y = h - 460.0;
                while y > 40.0 {
                    let lw = if (y as i64 / 22) % 5 == 4 { 300.0 } else { 520.0 };
                    fill(rect(80.0, y, lw, 8.0), &hex(if dark { 0x3a3f4a } else { 0xd5d8de }, 1.0), 4.0);
                    y -= 22.0;
                }
                // 오른쪽 칸
                for i in 0..4 {
                    let top = h - 120.0 - i as f64 * 120.0;
                    fill(rect(w - 380.0, top - 96.0, 300.0, 96.0), &hex(if dark { 0x1f232b } else { 0xf4f5f7 }, 1.0), 10.0);
                    fill(rect(w - 364.0, top - 80.0, 64.0, 64.0), &hex([0xf2b8a2, 0xa8d5ba, 0xb7c4f4, 0xf5d68a][i], 1.0), 8.0);
                    fill(rect(w - 288.0, top - 30.0, 180.0, 9.0), &hex(if dark { 0x4a505c } else { 0xc9ccd3 }, 1.0), 4.0);
                    fill(rect(w - 288.0, top - 50.0, 130.0, 9.0), &hex(if dark { 0x3a3f4a } else { 0xdde0e5 }, 1.0), 4.0);
                }
            }
            Page::Shop => {
                // 큰 배너
                fill(rect(24.0, h - 330.0, w - 48.0, 250.0), &hex(0xffb86b, 1.0), 14.0);
                fill(rect(w * 0.55, h - 320.0, w * 0.4, 230.0), &hex(0xff7a59, 1.0), 120.0);
                text("Autumn sale", NSPoint { x: 60.0, y: h - 170.0 }, 40.0, 0.6, &hex(0x2b1a0e, 1.0));
                text("Up to 40% off on outdoor gear", NSPoint { x: 62.0, y: h - 205.0 }, 17.0, 0.0, &hex(0x5a3a22, 1.0));
                fill(rect(62.0, h - 270.0, 140.0, 40.0), &hex(0x2b1a0e, 1.0), 20.0);
                text("Shop now", NSPoint { x: 98.0, y: h - 258.0 }, 15.0, 0.4, &hex(0xffffff, 1.0));
                let colors = [0x6aa6ff, 0x7bd389, 0xf6c453, 0xe07a9a, 0x9b8cf2, 0x52c7c2];
                let cw = (w - 48.0 - 5.0 * 16.0) / 6.0;
                for (i, c) in colors.iter().enumerate() {
                    let x = 24.0 + i as f64 * (cw + 16.0);
                    fill(rect(x, h - 560.0, cw, 200.0), &hex(0xf3f4f6, 1.0), 12.0);
                    fill(rect(x + 14.0, h - 500.0, cw - 28.0, 120.0), &hex(*c, 1.0), 10.0);
                    fill(rect(x + 14.0, h - 525.0, cw * 0.7, 9.0), &hex(0xc9ccd3, 1.0), 4.0);
                    fill(rect(x + 14.0, h - 545.0, cw * 0.4, 9.0), &hex(0x1d1f24, 1.0), 4.0);
                }
                let mut y = h - 600.0;
                while y > 30.0 {
                    fill(rect(24.0, y, w - 48.0, 9.0), &hex(0xe3e5e9, 1.0), 4.0);
                    y -= 24.0;
                }
            }
        }
    });
    rep
}

/// 덮는 화면 밑의 사용자 창(흐리게 비친다): 작은 그림으로 줄였다 늘려 흐리게 하고 밝은 막을 덮는다(FullScreenUI 재질 흉내).
fn backdrop(w: f64, h: f64, dark: bool) -> Retained<AnyObject> {
    let src = page(if dark { Page::Dark } else { Page::Shop }, w, h);
    let tiny = bitmap(w / 24.0, h / 24.0, 1.0);
    draw_into(&tiny, || draw_rep(&src, rect(0.0, 0.0, w / 24.0, h / 24.0)));
    let out = bitmap(w, h, OUT);
    draw_into(&out, || {
        draw_rep(&tiny, rect(0.0, 0.0, w, h));
        let veil = if dark { rgba(0.12, 0.12, 0.14, 0.72) } else { rgba(0.96, 0.96, 0.97, 0.72) };
        fill(rect(0.0, 0.0, w, h), &veil, 0.0);
    });
    out
}

/// 효과를 그린 RGBA8(미리 곱한 알파)을 비트맵으로.
fn fx_rep(bytes: &[u8], px: (usize, usize), w: f64, h: f64) -> Retained<AnyObject> {
    let rep = bitmap(w, h, px.0 as f64 / w);
    unsafe {
        let data: *mut u8 = msg_send![&*rep, bitmapData];
        let row: isize = msg_send![&*rep, bytesPerRow];
        for y in 0..px.1 {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().add(y * px.0 * 4), data.add(y * row as usize), px.0 * 4);
        }
    }
    rep
}

fn save_png(rep: &AnyObject, path: &str) {
    unsafe {
        let props: Retained<AnyObject> = msg_send![class!(NSDictionary), dictionary];
        // NSBitmapImageFileTypePNG
        let data: Retained<AnyObject> = msg_send![rep, representationUsingType: 4usize, properties: &*props];
        let ok: Bool = msg_send![&*data, writeToFile: &*ns(path), atomically: true];
        assert!(ok.as_bool(), "could not write {path}");
    }
}

/// 한 장의 장면.
struct Shot {
    name: &'static str,
    page: Page,
    look: Look,
    /// 앞 모양(옮겨 가는 중을 그리려면)과 옮겨 가기 시작한 뒤의 시간(초).
    from: Option<(Look, f64)>,
    t: f64,
    reduce: bool,
    size: (f64, f64),
    /// AI 커서(화면 칸 비율 0..1, 위 원점)와 말풍선 글.
    cursor: Option<((f64, f64), &'static str)>,
    status: &'static str,
    button: &'static str,
    /// 막대의 실행 표시(돈다), 대기 표시(숨 쉰다).
    spin: Option<bool>,
}

fn stage_area(w: f64, h: f64) -> NSRect {
    let caption_y = BAR_BOTTOM + BAR_H + 8.0;
    let bottom = caption_y + CAPTION_H + 8.0;
    rect(OV_SIDE, bottom, w - 2.0 * OV_SIDE, (h - OV_TOP - bottom).max(0.0))
}

fn render(gpu: &Gpu, s: &Shot, dir: &str) {
    let (w, h) = s.size;
    let stage = stage_area(w, h);
    // 앱과 같이 창의 배율(레티나 2배)로 그린다
    let geo = Geometry { width: w, height: h, stage: (stage.origin.x, stage.origin.y, stage.size.width, stage.size.height), stage_radius: 12.0, window_radius: 12.0, scale: OUT };
    // 시간을 흘려 그 순간의 효과 상태를 만든다
    let t0 = Instant::now();
    let at = |secs: f64| t0 + Duration::from_secs_f64(secs);
    let mut fx = FxState::new(t0);
    let start_look = s.from.map(|f| f.0).unwrap_or(s.look);
    fx.set_look(start_look, s.reduce, false, t0);
    let morph_at = s.from.map(|f| s.t - f.1);
    let cursor_pt = s.cursor.map(|((fx_, fy), _)| (stage.origin.x + fx_ * stage.size.width, h - (stage.origin.y + stage.size.height - fy * stage.size.height)));
    let mut k = 0.0;
    while k <= s.t + 1e-9 {
        let now = at(k);
        if let Some(m) = morph_at
            && k >= m
            && fx.look != Some(s.look)
        {
            fx.set_look(s.look, s.reduce, true, now);
        }
        fx.advance(now);
        k += 1.0 / 60.0;
    }
    // 앱과 같이: 화면 칸에 보이는 페이지의 밝기 격자와, 흐린 바탕의 모양(어두운 페이지 장면은 어둡게 모양으로 본다)
    let dark = s.page == Page::Dark;
    let pg = page(s.page, stage.size.width, stage.size.height);
    fx.luma = overlay_fx::luma_grid_of(&pg).expect("page brightness");
    fx.backdrop_light = !dark;
    let u = fx.uniforms(&geo, at(s.t));
    let px = geo.pixels();
    let (bytes, _) = gpu.render_offscreen(px, &u).unwrap();
    let fxr = fx_rep(&bytes, px, w, h);
    let back = backdrop(w, h, dark);
    let out = bitmap(w, h, OUT);
    draw_into(&out, || {
        // 창 모서리(12pt)로 자른 덮는 화면
        clip_rounded(rect(0.0, 0.0, w, h), 12.0);
        draw_rep(&back, rect(0.0, 0.0, w, h));
        // 화면 칸: 둥근 모서리 12pt
        save();
        clip_rounded(stage, 12.0);
        draw_rep(&pg, stage);
        restore();
        draw_rep(&fxr, rect(0.0, 0.0, w, h));
        // AI 커서와 말풍선
        if let (Some(end), Some((_, label))) = (cursor_pt, s.cursor) {
            let (cx, cy) = (end.0, h - end.1);
            unsafe {
                let p: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPath];
                let pts = [(1.0, 21.0), (1.0, 4.0), (5.0, 8.0), (8.0, 1.5), (10.5, 2.5), (7.5, 9.0), (13.0, 9.0)];
                let _: () = msg_send![&*p, moveToPoint: NSPoint { x: cx + pts[0].0 - 1.0, y: cy + pts[0].1 - 21.0 }];
                for (x, y) in &pts[1..] {
                    let _: () = msg_send![&*p, lineToPoint: NSPoint { x: cx + x - 1.0, y: cy + y - 21.0 }];
                }
                let _: () = msg_send![&*p, closePath];
                let _: () = msg_send![&*rgba(1.0, 1.0, 1.0, 1.0), setFill];
                let _: () = msg_send![&*p, fill];
                let _: () = msg_send![&*p, setLineWidth: 1.2f64];
                let _: () = msg_send![&*rgba(0.12, 0.12, 0.14, 1.0), setStroke];
                let _: () = msg_send![&*p, stroke];
            }
            let f = font(11.0, 0.23);
            let pw = text_w(label, &f) + 18.0;
            let pill = rect(cx + 14.0, cy - 40.0, pw, 20.0);
            fill(rect(pill.origin.x, pill.origin.y - 1.0, pill.size.width, pill.size.height), &rgba(0.0, 0.0, 0.0, 0.10), 10.0);
            fill(pill, &rgba(1.0, 1.0, 1.0, 1.0), 10.0);
            text(label, NSPoint { x: pill.origin.x + 9.0, y: pill.origin.y + 3.0 }, 11.0, 0.23, &rgba(0.24, 0.24, 0.26, 1.0));
        }
        // 보기 전용 안내(막대 위 가운데)
        if s.look != Look::User {
            let cap = "AI가 조작하는 동안에는 화면을 볼 수만 있어요. 직접 조작하려면 '직접 조작하기'를 눌러 주세요.";
            let f = font(11.0, 0.0);
            let cw = text_w(cap, &f);
            let ink = if dark { rgba(1.0, 1.0, 1.0, 0.62) } else { rgba(0.0, 0.0, 0.0, 0.55) };
            text(cap, NSPoint { x: (w - cw) / 2.0, y: BAR_BOTTOM + BAR_H + 8.0 + 1.0 }, 11.0, 0.0, &ink);
        }
        bar(s, w);
        close_button(w, h, dark);
    });
    let path = format!("{dir}/{}.png", s.name);
    save_png(&out, &path);
    println!("{path}");
}

/// 조종권 막대(앱의 `make_bar`·`bar_apply`와 같은 치수): 어두운 유리 판, 손잡이, 실행 표시가 도는 아이콘, 두 줄 글, 단추들.
fn bar(s: &Shot, w: f64) {
    let title = "쇼핑 비교";
    let tf = font(13.0, 0.3);
    let sf = font(11.0, 0.23);
    let cf = font(12.0, 0.23);
    let text_wd = text_w(title, &tf).max(text_w(s.status, &sf)).clamp(80.0, 360.0);
    let bw = text_w(s.button, &cf) + 24.0;
    let stop_w = text_w("중지", &cf) + 24.0;
    let icon_box = 24.0;
    let width = (10.0 + 8.0 + 8.0 + icon_box + 10.0 + text_wd + 14.0 + bw + 6.0 + stop_w + 8.0).ceil();
    let x0 = ((w - width) / 2.0).round();
    let r = rect(x0, BAR_BOTTOM, width, BAR_H);
    // 그림자와 판
    fill(rect(r.origin.x, r.origin.y - 2.0, r.size.width, r.size.height), &rgba(0.0, 0.0, 0.0, 0.18), 13.0);
    fill(r, &rgba(28.0 / 255.0, 30.0 / 255.0, 38.0 / 255.0, 0.80), 13.0);
    stroke(rect(r.origin.x + 0.25, r.origin.y + 0.25, r.size.width - 0.5, r.size.height - 0.5), &rgba(1.0, 1.0, 1.0, 0.10), 12.75, 0.5);
    let mid = r.origin.y + BAR_H / 2.0;
    let mut x = r.origin.x + 10.0;
    for gx in [1.5, 5.0] {
        fill(rect(x + gx, mid - 7.0, 1.5, 14.0), &hex(0x757985, 1.0), 0.75);
    }
    x += 8.0 + 8.0;
    // 실행 표시: 아이콘 둘레의 고리(트랙)와 도는 호
    let ring = rect(x + 1.0, mid - icon_box / 2.0 + 1.0, icon_box - 2.0, icon_box - 2.0);
    if let Some(spin) = s.spin {
        unsafe {
            let track: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPathWithOvalInRect: ring];
            let _: () = msg_send![&*track, setLineWidth: 1.5f64];
            let _: () = msg_send![&*rgba(1.0, 1.0, 1.0, if spin { 0.14 } else { 0.22 }), setStroke];
            let _: () = msg_send![&*track, stroke];
            if spin {
                let c = NSPoint { x: ring.origin.x + ring.size.width / 2.0, y: ring.origin.y + ring.size.height / 2.0 };
                // 앱의 실행 표시와 같이: 머리가 시계 방향 끝에 있고 꼬리는 반시계 쪽으로 옅어진다(시계 방향으로 돈다)
                for i in 0..24 {
                    let a0 = 60.0 + i as f64 * 11.0;
                    let arc: Retained<AnyObject> = msg_send![class!(NSBezierPath), bezierPath];
                    let _: () = msg_send![&*arc, appendBezierPathWithArcWithCenter: c, radius: ring.size.width / 2.0, startAngle: a0, endAngle: a0 + 11.5, clockwise: false];
                    let _: () = msg_send![&*arc, setLineWidth: 1.6f64];
                    let k = 1.0 - i as f64 / 24.0;
                    let _: () = msg_send![&*rgba(0.84 + 0.16 * k, 0.88 + 0.12 * k, 1.0, k.powf(1.3)), setStroke];
                    let _: () = msg_send![&*arc, stroke];
                }
            }
        }
    }
    symbol(if s.look == Look::User { "hand.point.up.left" } else { "cursorarrow.rays" }, if s.spin.is_some() { 12.0 } else { 15.0 }, 0.23, &rgba(1.0, 1.0, 1.0, 1.0), rect(x, mid - icon_box / 2.0, icon_box, icon_box));
    x += icon_box + 10.0;
    text(title, NSPoint { x, y: mid + 0.5 }, 13.0, 0.3, &rgba(1.0, 1.0, 1.0, 1.0));
    text(s.status, NSPoint { x, y: mid - 15.5 }, 11.0, 0.23, &hex(0xd8e7ff, 1.0));
    let chip_y = mid - 14.0;
    let mut right = r.origin.x + width - 8.0;
    right -= stop_w;
    chip_bg(rect(right, chip_y, stop_w, 28.0));
    text("중지", NSPoint { x: right + 12.0, y: chip_y + 6.0 }, 12.0, 0.23, &hex(0xe65847, 1.0));
    right -= 6.0 + bw;
    chip_bg(rect(right, chip_y, bw, 28.0));
    text(s.button, NSPoint { x: right + 12.0, y: chip_y + 6.0 }, 12.0, 0.23, &rgba(1.0, 1.0, 1.0, 1.0));
}

/// 막대의 칩(앱의 `chip`): 막대보다 조금 어두운 바탕과 가는 밝은 테두리.
fn chip_bg(r: NSRect) {
    fill(r, &rgba(0.0, 0.0, 0.0, 0.2), 8.0);
    stroke(rect(r.origin.x + 0.25, r.origin.y + 0.25, r.size.width - 0.5, r.size.height - 0.5), &rgba(1.0, 1.0, 1.0, 0.07), 7.75, 0.5);
}

/// 오른쪽 위 닫기 단추(앱의 `make_close_button`): 어두운 유리 원, 흰 X, 가는 밝은 테두리. `state` 0 그대로, 1 마우스를 올림, 2 누르는 중.
fn close_at(r: NSRect, state: u8) {
    fill(rect(r.origin.x, r.origin.y - 1.0, r.size.width, r.size.height), &rgba(0.0, 0.0, 0.0, 0.16), CLOSE_D / 2.0);
    fill(r, &rgba(28.0 / 255.0, 30.0 / 255.0, 38.0 / 255.0, 0.62), CLOSE_D / 2.0);
    if state > 0 {
        fill(r, &rgba(1.0, 1.0, 1.0, if state == 1 { 0.16 } else { 0.26 }), CLOSE_D / 2.0);
    }
    stroke(rect(r.origin.x + 0.25, r.origin.y + 0.25, r.size.width - 0.5, r.size.height - 0.5), &rgba(1.0, 1.0, 1.0, 0.16), CLOSE_D / 2.0, 0.5);
    symbol("xmark", 12.0, 0.3, &rgba(1.0, 1.0, 1.0, 0.95), r);
}

fn close_button(w: f64, h: f64, _dark: bool) {
    close_at(rect(w - CLOSE_INSET - CLOSE_D, h - CLOSE_INSET - CLOSE_D, CLOSE_D, CLOSE_D), 0);
}

/// 닫기 단추의 세 상태(그대로·마우스를 올림·누르는 중)를 밝은 바탕과 어두운 바탕 위에 크게 그린다. 툴팁 글도 옆에 적는다.
fn close_states(dir: &str) {
    let (w, h) = (360.0, 150.0);
    let out = bitmap(w, h, 3.0);
    draw_into(&out, || {
        fill(rect(0.0, 75.0, w, 75.0), &hex(0xe9ecf4, 1.0), 0.0);
        fill(rect(0.0, 0.0, w, 75.0), &hex(0x1b1e26, 1.0), 0.0);
        for (row, y) in [(0, 97.0), (1, 22.0)] {
            for s in 0..3u8 {
                close_at(rect(30.0 + s as f64 * 60.0, y, CLOSE_D, CLOSE_D), s);
            }
            let ink = if row == 0 { rgba(0.0, 0.0, 0.0, 0.6) } else { rgba(1.0, 1.0, 1.0, 0.6) };
            text("rest / hover / pressed", NSPoint { x: 210.0, y: y + 8.0 }, 11.0, 0.0, &ink);
        }
    });
    let path = format!("{dir}/12-close-button-states.png");
    save_png(&out, &path);
    println!("{path}");
}

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "overlay-shots".into());
    std::fs::create_dir_all(&dir).unwrap();
    let gpu = Gpu::shared().expect("Metal");
    println!("shader compile: {:.1} ms", gpu.compile_ms);
    let big = (1280.0, 800.0);
    let work = |name, page, t, cursor| Shot {
        name,
        page,
        look: Look::Working,
        from: None,
        t,
        reduce: false,
        size: big,
        cursor,
        status: "AI가 조작하고 있어요",
        button: "직접 조작하기",
        spin: Some(true),
    };
    let idle = |name, t| Shot { name, look: Look::Idle, cursor: None, status: "AI가 다음 명령을 기다리고 있어요", spin: Some(false), ..work("", Page::Article, t, None) };
    let user = |name, page| Shot { name, look: Look::User, cursor: None, status: "직접 조작하고 있어요", button: "AI에게 돌려주기", spin: None, ..work("", page, 2.0, None) };
    let shots = vec![
        work("01-working-article-t0", Page::Article, 2.0, Some(((0.32, 0.42), "누르는 중"))),
        work("02-working-article-t1", Page::Article, 3.4, Some(((0.55, 0.30), "입력하는 중"))),
        work("03-working-article-t2", Page::Article, 6.1, Some(((0.70, 0.62), "스크롤하는 중"))),
        work("04-working-shop", Page::Shop, 4.2, Some(((0.40, 0.55), "누르는 중"))),
        work("05-working-dark", Page::Dark, 2.7, Some(((0.25, 0.35), "페이지를 읽는 중"))),
        idle("06-idle-a", 1.0),
        idle("07-idle-b-breath", 3.8),
        // 대기 중 흰 페이지의 3장 연속(숨의 가장 밝을 때 → 가장 옅을 때 → 다시 밝아지는 중, 약 1.4초 간격): 숨과 느린 흐름이 보이는가
        idle("13-idle-seq-1", 5.6),
        idle("13-idle-seq-2", 8.4),
        idle("13-idle-seq-3", 9.8),
        user("08-user-in-control", Page::Article),
        user("14-user-in-control-dark", Page::Dark),
        Shot { name: "09-morph-working-to-user-175ms", from: Some((Look::Working, 0.175)), ..user("", Page::Article) },
        Shot { name: "10-reduce-motion-working", reduce: true, ..work("", Page::Article, 2.0, Some(((0.32, 0.42), "누르는 중"))) },
        Shot { name: "11-small-window", size: (560.0, 380.0), ..work("", Page::Shop, 2.0, Some(((0.5, 0.4), "누르는 중"))) },
    ];
    for s in &shots {
        render(gpu, s, &dir);
    }
    close_states(&dir);
    bench(gpu);
}

/// 효과 한 장의 GPU 시간과, 60장/초로 그릴 때(앱과 같은 CPU 일: 값 계산 + 명령 인코딩, GPU가 끝나기를 기다리지 않는다) 이 프로세스의 CPU 사용률.
fn bench(gpu: &Gpu) {
    // 앱은 창의 배율(레티나 2배)로 그린다. 1배는 비교용이다
    for (w, h, scale) in [(1280.0, 800.0, 1.0), (1280.0, 800.0, 2.0), (1728.0, 1080.0, 2.0)] {
        let geo = Geometry { width: w, height: h, stage: (20.0, 100.0, w - 40.0, h - 148.0), stage_radius: 12.0, window_radius: 12.0, scale };
        let t0 = Instant::now();
        let mut fx = FxState::new(t0);
        fx.set_look(Look::Working, false, false, t0);
        let mut gpu_ms = Vec::new();
        for i in 0..30 {
            let now = t0 + Duration::from_millis(i * 16);
            fx.advance(now);
            let (_, ms) = gpu.render_offscreen(geo.pixels(), &fx.uniforms(&geo, now)).unwrap();
            gpu_ms.push(ms);
        }
        gpu_ms.sort_by(f64::total_cmp);
        println!("gpu per frame {}x{}pt at {}x: median {:.2} ms, max {:.2} ms", w, h, scale, gpu_ms[gpu_ms.len() / 2], gpu_ms[gpu_ms.len() - 1]);
    }
    // CPU: 60장/초로 3초 동안(화면 밖 텍스처에 그리되 결과를 읽지 않는다는 점만 앱과 다르다)
    let geo = Geometry { width: 1280.0, height: 800.0, stage: (20.0, 100.0, 1240.0, 652.0), stage_radius: 12.0, window_radius: 12.0, scale: 2.0 };
    let t0 = Instant::now();
    let mut fx = FxState::new(t0);
    fx.set_look(Look::Working, false, false, t0);
    let target = gpu.make_target(geo.pixels()).expect("texture");
    let cpu0 = cpu_secs();
    let wall0 = Instant::now();
    let frames = 180;
    for i in 0..frames {
        let due = wall0 + Duration::from_secs_f64(i as f64 / 60.0);
        if let Some(d) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
        let now = Instant::now();
        fx.advance(now);
        let u = fx.uniforms(&geo, now);
        gpu.submit(&target, &u);
    }
    let wall = wall0.elapsed().as_secs_f64();
    let cpu = cpu_secs() - cpu0;
    println!("cpu at 60 fps over {wall:.2}s: {:.1}% of one core", cpu / wall * 100.0);
}

fn cpu_secs() -> f64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    tv(ru.ru_utime) + tv(ru.ru_stime)
}
