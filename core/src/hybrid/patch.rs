//! 래스터 조각: 복사본이 안쪽을 담지 못하는 요소(프레임·객체·비디오·읽을 수 없는 캔버스·WebGL처럼 읽으면 비는 캔버스)를, 동결 때 이미 찍어 둔 **기준 화면**에서
//! 그 요소 자리를 오려 낸 그림(손실 없는 WebP)으로 바꾼다. 기준 화면은 이미지 복사본과 같은 화면이라 새로 드러나는 것은 없다(그림만 쓰고, 스크립트·프레임·주소는 없다).
//!
//! 기하(`plan`)는 CSS px로 따진다. 캡처 스크립트가 요소마다 뷰포트 기준 자리와 크기, 고정 위치 여부, 오려 쓸 수 있는 모양인지(`data-tr-pt`)를 적는다.
//! - 뷰포트 기준 화면은 뷰포트 `[0, vw] x [0, vh]`를, 전체 페이지 기준 화면은 문서 `[0, vw] x [0, full_h]`를 담는다(고정·sticky 요소는 전체 페이지 화면에서의 자리를 알 수 없어 뷰포트 화면만 쓴다).
//! - 요소가 한쪽에 다 들어가면 그쪽에서 오린다(뷰포트가 먼저: 사용자가 본 그대로다). 다 들어가는 쪽이 없으면 더 많이 담긴 쪽의 담긴 부분만 오려 그 자리에 둔다(`MIN_COVERAGE` 이상일 때).
//!   담기지 않은 부분은 예전처럼 빈 상자다. 그만큼도 담기지 않으면 조각을 만들지 않는다(빈 상자).
//! - 회전·확대 변형이 걸렸거나(테두리 상자와 배치 크기가 다르다) 요소나 조상에 투명도·필터·섞기가 걸려 있으면 오린 그림에 그 효과가 이미 들어 있어 복사본에서 두 번 걸린다: 조각을 만들지 않는다.
//! - 손가락 확대(visual viewport 배율 ≠ 1)면 뷰포트 좌표와 화면이 맞지 않아 만들지 않는다.
//! - 다른 고정·sticky 요소(도구 막대·떠 있는 단추)가 그 자리 위에 그려지면 만들지 않는다(`PatchBox::overlaid`): 오린 그림에 그 요소가 구워져, 복사본을 스크롤하면
//!   진짜 막대는 따라 움직이고 구워진 막대는 제자리에 남는다. 그 요소를 숨기고 다시 찍는 길은 기준 화면을 한 장 더 찍어야 해 쓰지 않는다(빈 상자로 둔다).
//! 화소는 기준 화면의 실제 크기로 맞춘다(배율 = 그림 너비 / CSS 뷰포트 너비: 화면 배율·브라우저 확대가 모두 들어 있다). 기준 화면이 P3로 찍혔으면 sRGB로 바꿔 담는다(복사본의 그림은 sRGB로 읽힌다).
use super::Env;
use super::compare::p3_to_srgb;
use image::RgbImage;

/// 캡처 스크립트가 적은 요소 하나(`data-tr-pt="vx|vy|w|h|fixed|plain"`, CSS px).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PatchBox {
    /// 뷰포트 기준 테두리 상자의 왼쪽 위.
    pub vx: f64,
    pub vy: f64,
    pub w: f64,
    pub h: f64,
    /// 요소나 조상이 `position: fixed`·`sticky`다.
    pub fixed: bool,
    /// 오린 그림을 그대로 둘 수 있는 모양이다(변형·투명도·필터·섞기 없음).
    pub plain: bool,
    /// 다른 고정·sticky 요소(도구 막대)가 이 자리 위에 그려진다: 오린 그림에 그 요소가 구워져, 복사본에서 화면을 움직이면 구워진 막대가 제자리에 남는다. 조각을 만들지 않는다.
    pub overlaid: bool,
}

impl PatchBox {
    /// `vx|vy|w|h|fixed|plain|overlaid`(마지막 칸이 없으면 겹치지 않은 것으로 본다).
    pub fn parse(s: &str) -> Option<PatchBox> {
        let v: Vec<&str> = s.split('|').collect();
        if v.len() != 6 && v.len() != 7 {
            return None;
        }
        let n = |i: usize| v[i].trim().parse::<f64>().ok().filter(|x| x.is_finite() && x.abs() < 1.0e7);
        let flag = |i: usize| match v[i].trim() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        };
        let overlaid = if v.len() == 7 { flag(6)? } else { false };
        Some(PatchBox { vx: n(0)?, vy: n(1)?, w: n(2)?.max(0.0), h: n(3)?.max(0.0), fixed: flag(4)?, plain: flag(5)?, overlaid })
    }
}

/// 어느 기준 화면에서 오리는가.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    View,
    Full,
}

/// 오릴 곳(CSS px). `x`·`y`는 그 기준 화면의 좌표(뷰포트 화면은 뷰포트 좌표, 전체 페이지 화면은 문서 좌표)이고, `ox`·`oy`는 담긴 부분이 요소의 테두리 상자 안에서 놓이는 자리다.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    pub from: From,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub ox: f64,
    pub oy: f64,
    /// 요소 면적 중 담긴 비율(1이면 통째로).
    pub coverage: f64,
}

/// 이만큼(요소 면적 대비)은 담겨야 일부만이라도 조각을 만든다.
pub const MIN_COVERAGE: f64 = 0.5;
/// 한 문서에 만드는 조각 수의 한도(캡처 스크립트도 같은 수까지만 적는다).
pub const MAX_PATCHES: usize = 64;
/// 조각 그림 바이트의 합 한도. 넘으면 남은 요소는 빈 상자다(자원 한도 `MAX_RESOURCE_BYTES` 안에서도 따로 센다).
pub const MAX_PATCH_BYTES: usize = 8 * 1024 * 1024;

/// `[x, x+w) x [y, y+h)`와 `[0, cw) x [0, ch)`의 겹친 곳.
fn clip(x: f64, y: f64, w: f64, h: f64, cw: f64, ch: f64) -> Option<(f64, f64, f64, f64)> {
    let (x0, y0, x1, y1) = (x.max(0.0), y.max(0.0), (x + w).min(cw), (y + h).min(ch));
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

/// 요소를 어느 기준 화면의 어디서 오릴지 정한다. `full_h`는 전체 페이지 기준 화면이 담은 문서 높이(CSS px, 없으면 None). 오릴 수 없으면 None.
pub fn plan(b: &PatchBox, env: &Env, full_h: Option<u32>) -> Option<Plan> {
    if (env.zoom - 1.0).abs() > 1e-3 || !b.plain || b.overlaid || b.w < 1.0 || b.h < 1.0 {
        return None;
    }
    let area = b.w * b.h;
    let (vw, vh) = (env.vw.max(0) as f64, env.vh.max(0) as f64);
    let make = |from: From, ex: f64, ey: f64, (x, y, w, h): (f64, f64, f64, f64)| Plan { from, x, y, w, h, ox: x - ex, oy: y - ey, coverage: (w * h / area).min(1.0) };
    let view = clip(b.vx, b.vy, b.w, b.h, vw, vh).map(|r| make(From::View, b.vx, b.vy, r));
    let full = match full_h {
        Some(fh) if !b.fixed => {
            let (dx, dy) = (b.vx + env.scroll_x as f64, b.vy + env.scroll_y as f64);
            clip(dx, dy, b.w, b.h, vw, f64::from(fh)).map(|r| make(From::Full, dx, dy, r))
        }
        _ => None,
    };
    let whole = |p: &Option<Plan>| p.filter(|p| p.coverage >= 0.999);
    whole(&view).or(whole(&full)).or_else(|| {
        let best = match (view, full) {
            (Some(v), Some(f)) => Some(if f.coverage > v.coverage { f } else { v }),
            (v, f) => v.or(f),
        };
        best.filter(|p| p.coverage >= MIN_COVERAGE)
    })
}

/// 오릴 화소 사각형(그림의 화소). `scale`은 CSS px당 화소. 그림 밖은 잘라 낸다.
pub fn pixel_rect(p: &Plan, scale: f64, img_w: u32, img_h: u32) -> Option<(u32, u32, u32, u32)> {
    let x0 = (p.x * scale).round().clamp(0.0, f64::from(img_w)) as u32;
    let y0 = (p.y * scale).round().clamp(0.0, f64::from(img_h)) as u32;
    let x1 = ((p.x + p.w) * scale).round().clamp(0.0, f64::from(img_w)) as u32;
    let y1 = ((p.y + p.h) * scale).round().clamp(0.0, f64::from(img_h)) as u32;
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

/// 만든 조각: 그림(WebP)과 놓을 자리.
#[derive(Debug, Clone)]
pub struct Patch {
    pub webp: Vec<u8>,
    pub plan: Plan,
}

/// 조각을 내주는 쪽(정제기가 부른다).
pub trait Patcher {
    fn patch(&mut self, b: &PatchBox) -> Option<Patch>;

    /// 기준 화면에 통째로 담기는 요소만 조각을 만든다(일부만 담기면 None). 움직이는 그림처럼 담기지 않은 나머지를 빈 곳으로 둘 수 없는 요소가 쓴다.
    fn whole(&mut self, b: &PatchBox) -> Option<Patch> {
        self.patch(b).filter(|p| p.plan.coverage >= WHOLE)
    }
}

/// 통째로 담긴 것으로 보는 비율(반올림 여유).
pub const WHOLE: f64 = 0.999;

/// 기준 화면 두 장(뷰포트, 전체 페이지)에서 조각을 오린다. 그림은 처음 필요할 때 한 번만 푼다.
pub struct Raster<'a> {
    env: &'a Env,
    view: &'a [u8],
    full: Option<(&'a [u8], u32)>,
    p3: bool,
    view_img: Option<Option<RgbImage>>,
    full_img: Option<Option<RgbImage>>,
    made: usize,
    bytes: usize,
}

impl<'a> Raster<'a> {
    /// `view`·`full`은 PNG(`full`은 담은 문서 높이와 함께), `p3`는 기준 화면이 Display P3로 찍혔다.
    pub fn new(env: &'a Env, view: &'a [u8], full: Option<(&'a [u8], u32)>, p3: bool) -> Raster<'a> {
        Raster { env, view, full, p3, view_img: None, full_img: None, made: 0, bytes: 0 }
    }

    fn image(&mut self, from: From) -> Option<&RgbImage> {
        let (slot, png) = match from {
            From::View => (&mut self.view_img, Some(self.view)),
            From::Full => (&mut self.full_img, self.full.map(|f| f.0)),
        };
        slot.get_or_insert_with(|| png.and_then(|b| image::load_from_memory_with_format(b, image::ImageFormat::Png).ok()).map(|i| i.to_rgb8())).as_ref()
    }
}

impl Patcher for Raster<'_> {
    fn patch(&mut self, b: &PatchBox) -> Option<Patch> {
        self.cut(b, false)
    }

    /// 일부만 담기는 요소는 그림을 만들기 전에 거른다(쓰지 않을 조각이 한도를 먹지 않게).
    fn whole(&mut self, b: &PatchBox) -> Option<Patch> {
        self.cut(b, true)
    }
}

impl Raster<'_> {
    fn cut(&mut self, b: &PatchBox, whole: bool) -> Option<Patch> {
        if self.made >= MAX_PATCHES || self.bytes >= MAX_PATCH_BYTES {
            return None;
        }
        let p = plan(b, self.env, self.full.map(|f| f.1)).filter(|p| !whole || p.coverage >= WHOLE)?;
        let vw = self.env.vw.max(1) as f64;
        let p3 = self.p3;
        let img = self.image(p.from)?;
        let scale = f64::from(img.width()) / vw;
        let (x, y, w, h) = pixel_rect(&p, scale, img.width(), img.height())?;
        let mut sub = image::imageops::crop_imm(img, x, y, w, h).to_image();
        if p3 {
            for px in sub.pixels_mut() {
                px.0 = p3_to_srgb(px.0);
            }
        }
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp).encode(sub.as_raw(), w, h, image::ExtendedColorType::Rgb8).ok()?;
        if self.bytes + webp.len() > MAX_PATCH_BYTES {
            return None;
        }
        self.made += 1;
        self.bytes += webp.len();
        Some(Patch { webp, plan: p })
    }
}

/// PNG(캔버스를 읽은 그림)의 화소가 모두 투명한가. WebGL 캔버스는 그린 뒤에 버퍼가 비워져(`preserveDrawingBuffer: false`) 읽으면 투명한 그림이 나온다.
/// 읽지 못하는 그림은 투명하지 않은 것으로 본다(읽은 그림을 그대로 쓴다).
pub fn all_transparent(png: &[u8]) -> bool {
    match image::load_from_memory_with_format(png, image::ImageFormat::Png) {
        Ok(i) if i.color().has_alpha() => i.to_rgba8().pixels().all(|p| p.0[3] == 0),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vw: i64, vh: i64, sx: i64, sy: i64) -> Env {
        Env { vw, vh, dpr: 2.0, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: sx, scroll_y: sy }
    }

    fn pb(vx: f64, vy: f64, w: f64, h: f64) -> PatchBox {
        PatchBox { vx, vy, w, h, fixed: false, plain: true, overlaid: false }
    }

    #[test]
    fn the_mark_is_parsed_strictly() {
        assert_eq!(PatchBox::parse("10.5|-20|300|150|0|1"), Some(PatchBox { vx: 10.5, vy: -20.0, w: 300.0, h: 150.0, fixed: false, plain: true, overlaid: false }));
        assert_eq!(PatchBox::parse("1|2|3|4|1|0").map(|b| (b.fixed, b.plain)), Some((true, false)));
        assert_eq!(PatchBox::parse("1|2|3|4|0|1|1").map(|b| (b.plain, b.overlaid)), Some((true, true)));
        assert_eq!(PatchBox::parse("1|2|3|4|0|1|0").map(|b| b.overlaid), Some(false));
        for bad in ["1|2|3|4|1", "1|2|3|4|2|0", "a|2|3|4|0|0", "1|2|3|NaN|0|0", "1|2|3|4|0|0|9", "1|2|3|4|0|0|0|0", "1e9|0|1|1|0|1"] {
            assert_eq!(PatchBox::parse(bad), None, "{bad}");
        }
    }

    /// 뷰포트에 다 들어가면 뷰포트 화면에서(사용자가 본 그대로), 뷰포트 밖이면 전체 페이지 화면의 문서 자리에서 오린다.
    #[test]
    fn an_element_inside_the_viewport_comes_from_the_viewport_and_one_below_from_the_full_page() {
        let e = env(1280, 800, 0, 600);
        let p = plan(&pb(100.0, 50.0, 400.0, 300.0), &e, Some(4000)).unwrap();
        assert_eq!((p.from, p.x, p.y, p.coverage, p.ox, p.oy), (From::View, 100.0, 50.0, 1.0, 0.0, 0.0));
        // 뷰포트 아래(뷰포트 좌표 900 = 문서 1500)
        let p = plan(&pb(100.0, 900.0, 400.0, 300.0), &e, Some(4000)).unwrap();
        assert_eq!((p.from, p.x, p.y, p.coverage), (From::Full, 100.0, 1500.0, 1.0));
        // 위로 스크롤해 지나간 요소(뷰포트 좌표 -500 = 문서 100)
        let p = plan(&pb(0.0, -500.0, 200.0, 200.0), &e, Some(4000)).unwrap();
        assert_eq!((p.from, p.y), (From::Full, 100.0));
        // 전체 페이지 화면이 없으면 뷰포트 밖은 만들 수 없다
        assert_eq!(plan(&pb(100.0, 900.0, 400.0, 300.0), &e, None), None);
    }

    /// 걸쳐 있는 요소는 더 많이 담긴 쪽의 담긴 부분만 오리고, 그 부분이 요소 안 어디에 놓이는지 적는다. 절반도 안 담기면 만들지 않는다.
    #[test]
    fn a_partly_captured_element_gets_the_captured_part_or_nothing() {
        let e = env(1000, 800, 0, 0);
        // 전체 페이지 화면이 3000px까지: 문서 2800~3200에 걸친 요소는 위쪽 200px(절반)만 담긴다
        let p = plan(&pb(0.0, 2800.0, 500.0, 400.0), &e, Some(3000)).unwrap();
        assert_eq!((p.from, p.y, p.h, p.oy, p.coverage), (From::Full, 2800.0, 200.0, 0.0, 0.5));
        assert_eq!(plan(&pb(0.0, 2900.0, 500.0, 400.0), &e, Some(3000)), None, "a quarter is not enough");
        // 오른쪽으로 삐져나간 요소: 왼쪽 부분이 요소의 왼쪽에 놓인다
        let p = plan(&pb(700.0, 10.0, 400.0, 100.0), &e, Some(3000)).unwrap();
        assert_eq!((p.from, p.x, p.w, p.ox, p.coverage), (From::View, 700.0, 300.0, 0.0, 0.75));
        // 왼쪽 위로 삐져나간 요소: 담긴 부분은 요소 안에서 (100, 50)에 놓인다
        let p = plan(&pb(-100.0, -50.0, 400.0, 200.0), &env(1000, 800, 0, 50), None).unwrap();
        assert_eq!((p.x, p.y, p.ox, p.oy), (0.0, 0.0, 100.0, 50.0));
    }

    /// 고정·sticky 요소는 전체 페이지 화면에서의 자리를 알 수 없어 뷰포트 화면만 쓰고, 변형·효과가 걸렸거나 손가락 확대 중이면 만들지 않는다.
    #[test]
    fn fixed_transformed_and_pinch_zoomed_cases() {
        let e = env(1280, 800, 0, 2000);
        let fixed = PatchBox { fixed: true, ..pb(0.0, 600.0, 300.0, 300.0) };
        let p = plan(&fixed, &e, Some(4000)).unwrap();
        assert_eq!((p.from, p.h), (From::View, 200.0), "only the viewport part, never the full page");
        // 같은 자리의 고정이 아닌 요소는 전체 페이지 화면에서 통째로
        assert_eq!(plan(&PatchBox { fixed: false, ..fixed }, &e, Some(4000)).map(|p| (p.from, p.h)), Some((From::Full, 300.0)));
        assert_eq!(plan(&PatchBox { fixed: true, ..pb(0.0, 900.0, 300.0, 300.0) }, &e, Some(4000)), None);
        assert_eq!(plan(&PatchBox { plain: false, ..pb(0.0, 0.0, 300.0, 300.0) }, &e, Some(4000)), None);
        // 고정 도구 막대가 위에 그려지는 자리는 어느 기준 화면에서도 오리지 않는다(막대가 그림에 구워진다)
        assert_eq!(plan(&PatchBox { overlaid: true, ..pb(0.0, 0.0, 300.0, 300.0) }, &e, Some(4000)), None);
        assert_eq!(plan(&PatchBox { overlaid: true, ..pb(0.0, 900.0, 300.0, 300.0) }, &e, Some(4000)), None);
        assert_eq!(plan(&pb(0.0, 0.0, 300.0, 300.0), &Env { zoom: 1.5, ..e.clone() }, Some(4000)), None);
        assert_eq!(plan(&pb(0.0, 0.0, 0.5, 300.0), &e, Some(4000)), None);
    }

    /// 화소 사각형은 그림 배율로 늘리고 반올림하며 그림 밖은 잘라 낸다(DPR 2, 브라우저 확대가 들어간 배율도 같다).
    #[test]
    fn pixel_rects_follow_the_screenshot_scale_and_stay_inside() {
        let p = Plan { from: From::View, x: 10.25, y: 20.0, w: 100.5, h: 50.0, ox: 0.0, oy: 0.0, coverage: 1.0 };
        assert_eq!(pixel_rect(&p, 2.0, 2560, 1600), Some((21, 40, 201, 100)));
        assert_eq!(pixel_rect(&p, 1.0, 2560, 1600), Some((10, 20, 101, 50)));
        assert_eq!(pixel_rect(&Plan { x: 2550.0, ..p }, 1.0, 2560, 1600), Some((2550, 20, 10, 50)));
        assert_eq!(pixel_rect(&Plan { x: 3000.0, ..p }, 1.0, 2560, 1600), None);
        // 125% 확대: CSS 뷰포트 1024px가 1280px 그림
        assert_eq!(pixel_rect(&Plan { x: 100.0, w: 200.0, ..p }, 1280.0 / 1024.0, 1280, 800), Some((125, 25, 250, 63)));
    }

    fn png(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let img = RgbImage::from_fn(w, h, |x, y| image::Rgb(f(x, y)));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// 오린 그림은 기준 화면의 그 화소 그대로다(손실 없는 WebP). 뷰포트 밖의 요소는 전체 페이지 화면의 문서 자리에서 오린다. 한도를 넘으면 더 만들지 않는다.
    #[test]
    fn the_raster_crops_exact_pixels_from_the_right_reference() {
        let e = env(100, 50, 0, 30);
        let view = png(200, 100, |x, y| [(x % 251) as u8, (y * 2) as u8, 10]);
        let full = png(200, 400, |x, y| [(x % 251) as u8, (y % 256) as u8, 200]);
        let mut r = Raster::new(&e, &view, Some((&full, 200)), false);
        let got = r.patch(&pb(10.0, 5.0, 20.0, 10.0)).unwrap();
        let dec = image::load_from_memory_with_format(&got.webp, image::ImageFormat::WebP).unwrap().to_rgb8();
        assert_eq!(dec.dimensions(), (40, 20));
        assert_eq!(dec.get_pixel(0, 0).0, [20, 20, 10], "view pixel (20,10) at scale 2");
        let got = r.patch(&pb(10.0, 60.0, 20.0, 10.0)).unwrap();
        assert_eq!(got.plan.from, From::Full);
        let dec = image::load_from_memory_with_format(&got.webp, image::ImageFormat::WebP).unwrap().to_rgb8();
        assert_eq!(dec.get_pixel(0, 0).0, [20, 180, 200], "full-page pixel at document y 90 -> 180");
        let mut n = 2;
        while r.patch(&pb(0.0, 0.0, 4.0, 4.0)).is_some() {
            n += 1;
        }
        assert_eq!(n, MAX_PATCHES);
    }

    /// P3로 찍힌 기준 화면의 조각은 sRGB 값으로 담긴다.
    #[test]
    fn p3_references_give_srgb_patches() {
        let e = env(10, 10, 0, 0);
        let view = png(10, 10, |_, _| [224, 224, 124]);
        let got = Raster::new(&e, &view, None, true).patch(&pb(0.0, 0.0, 4.0, 4.0)).unwrap();
        let px = image::load_from_memory(&got.webp).unwrap().to_rgb8().get_pixel(0, 0).0;
        assert!(px.iter().zip([224u8, 224, 108]).all(|(a, b)| a.abs_diff(b) <= 1), "{px:?}");
    }

    #[test]
    fn transparent_canvas_reads_are_recognised() {
        let blank = {
            let mut out = Vec::new();
            image::DynamicImage::ImageRgba8(image::RgbaImage::new(8, 8)).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
            out
        };
        assert!(all_transparent(&blank));
        let mut drawn = image::RgbaImage::new(8, 8);
        drawn.put_pixel(3, 3, image::Rgba([1, 2, 3, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(drawn).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        assert!(!all_transparent(&out) && !all_transparent(&png(4, 4, |_, _| [0, 0, 0])) && !all_transparent(b"nope"));
    }
}
