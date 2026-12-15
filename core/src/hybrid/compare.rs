//! 살아 있는 화면과 HTML 복사본의 화면을 견주는 검증 문턱.
//! 색 채널별 평균 절대 오차(MAE, 0~255, 채널마다 일정한 작은 치우침은 뺀다)와 회색조 SSIM(8x8 창, 4칸 걸음)을 재고, 64x64 조각마다 SSIM을 따로 봐서 한 곳이 통째로 틀린 것(빠진 그림·글꼴 바뀜)이 평균에 묻히지 않게 한다.
//!
//! 두 화면의 **색 공간**이 다를 수 있다(실측): 창이 있는 탭은 그 창이 있는 디스플레이의 색 공간(예: sRGB 모니터)으로, 창이 없는 숨은 대상은 시스템 기본 디스플레이(Display P3)로 찍힌다.
//! 같은 sRGB 색 (224,224,108)이 P3로 찍으면 (224,224,124)가 된다(한 채널 +16~21, 흰색은 그대로). 이는 내용 차이가 아니라 색 값의 부호화가 다른 것이라,
//! 두 쪽이 쓴 색 공간(`matchMedia('(color-gamut: p3)')`)을 알려 받아 P3인 쪽을 sRGB로 **정확히** 바꾼 뒤 견준다(`Space`). 화면 내용에서 변환을 맞추지 않으므로(예전의 최소제곱 행렬 맞춤은
//! 한 곳의 색 바뀜을 변환으로 설명해 통과시킬 수 있었다) 내용이 달라진 복사본은 색 공간이 어떻든 그대로 거절된다.
//! 큰 화면(전체 페이지)에서 메모리를 아끼려고 색 변환·평균 오차·회색조는 원본 화소를 한 번 훑으며 함께 구하고(전체 크기 RGB 사본을 만들지 않는다), SSIM 전에 원본 그림을 버린다.
use image::{DynamicImage, GrayImage};
use std::borrow::Cow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// 한 장 비교 결과.
#[derive(Debug, Clone, PartialEq)]
pub struct Cmp {
    pub mae: f64,
    pub ssim: f64,
    /// 가장 나쁜 64x64 조각의 SSIM.
    pub worst_patch: f64,
    /// SSIM 0.9 미만인 조각의 비율.
    pub bad_patches: f64,
    pub w: u32,
    pub h: u32,
    /// 비교에서 뺀 면적의 비율(살아 있던 화면을 두 번 찍은 사이에 바뀐 곳, `change_mask`). 빼지 않았으면 0.
    pub excluded: f64,
    /// 두 번 찍은 사이에 바뀐 면적의 비율(넓혀 잡은 칸 기준). 상한(`MAX_DYNAMIC`)을 넘어 빼지 않은 때도 적는다. 두 번째 화면이 없으면 0.
    pub dynamic: f64,
    /// 뺀 칸 가운데 복사본이 두 기준 화면 어느 쪽과도 맞지 않는 칸의 비율(`masked_cell_ok`). 뺀 칸이 없으면 0.
    pub masked_bad: f64,
}

/// 뺀 칸(바뀐 곳)도 버리지 않고 느슨한 문턱으로 본다: 복사본의 칸이 두 기준 화면 중 하나와 구조(16x16 칸 하나를 창 하나로 잰 회색조 SSIM, 이 값 이상)와
/// 밝기(`MASKED_MAX_MAE`·`MASKED_SPREAD`) **둘 다** 맞아야 한다. 움직이는 것의 다른 순간은 대개 넘고, 빈 상자·단색 사각형이 내용 자리를 차지하면 넘지 못한다.
pub const MASKED_MIN_SSIM: f64 = 0.5;
/// 같은 칸의 밝기 차이(회색조 평균 절대 오차, 0~255)의 기본 상한. SSIM만으로는 무늬 없는 두 칸이 밝기가 크게 달라도 높게 나오므로(회색 170 패널과 흰 칸이 0.92)
/// 밝기도 함께 본다: 바뀐 곳에 회색 패널이 있던 자리를 흰 빈칸으로 담은 복사본이 통과하지 못한다.
pub const MASKED_MAX_MAE: f64 = 12.0;
/// 두 기준 화면 사이에 그 칸이 바뀐 정도(두 기준끼리의 평균 절대 오차)의 이 배수까지는 밝기 차이를 받아 준다(`MASKED_MAX_MAE`보다 작아지지는 않는다).
/// 복사본은 두 기준보다 앞선 순간을 담으므로, 크게 움직이는 것(색이 바뀌는 띠·광고)은 두 기준 어느 쪽과도 다른 세 번째 순간일 수 있다. 두 번 찍은 사이의 변화는
/// 그 움직임의 폭을 아래에서 잰 값이라 몇 배까지 받는다. 거의 바뀌지 않은 칸(회색 170→180)은 그만큼 좁게 맞아야 한다.
pub const MASKED_SPREAD: f64 = 3.0;
/// 뺀 칸 가운데 맞지 않는 칸이 이 비율을 넘으면 떨어진다(바뀐 곳에 내용 대신 빈 패널이 있다).
pub const MAX_MASKED_BAD: f64 = 0.2;

/// 칸 하나(`x0..x1`, `y0..y1`)에서 `c`를 `r`과 견준 (회색조 SSIM, 평균 절대 오차).
fn cell_cmp(r: &[u8], c: &[u8], w: usize, (x0, x1, y0, y1): (usize, usize, usize, usize)) -> (f64, f64) {
    let (mut sa, mut sb, mut saa, mut sbb, mut sab, mut abs) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    for y in y0..y1 {
        for x in x0..x1 {
            let (p, q) = (f64::from(r[y * w + x]), f64::from(c[y * w + x]));
            sa += p;
            sb += q;
            saa += p * p;
            sbb += q * q;
            sab += p * q;
            abs += (p - q).abs();
        }
    }
    let n = ((x1 - x0) * (y1 - y0)).max(1) as f64;
    let (ma, mb) = (sa / n, sb / n);
    let (va, vb, cov) = (saa / n - ma * ma, sbb / n - mb * mb, sab / n - ma * mb);
    const C1: f64 = 6.5025;
    const C2: f64 = 58.5225;
    let ssim = ((2.0 * ma * mb + C1) * (2.0 * cov + C2)) / ((ma * ma + mb * mb + C1) * (va + vb + C2));
    (ssim, abs / n)
}

/// 뺀 칸 하나에서 복사본이 두 기준 중 하나와 맞는가: 같은 기준과 구조(`MASKED_MIN_SSIM`)와 밝기(`MASKED_MAX_MAE`, 그 칸이 두 기준 사이에 바뀐 만큼 `MASKED_SPREAD`배까지)가 둘 다 맞아야 한다.
fn masked_cell_ok(r1: &[u8], r2: &[u8], copy: &[u8], w: usize, cell: (usize, usize, usize, usize)) -> bool {
    let (_, moved) = cell_cmp(r1, r2, w, cell);
    let tol = MASKED_MAX_MAE.max(MASKED_SPREAD * moved);
    [r1, r2].iter().any(|r| {
        let (ssim, mae) = cell_cmp(r, copy, w, cell);
        ssim >= MASKED_MIN_SSIM && mae <= tol
    })
}

/// 뺀 칸 가운데 복사본(`copy`)이 첫 기준(`r1`)과도 둘째 기준(`r2`)과도 맞지 않는 칸의 비율(모두 회색조, 같은 크기). 뺀 칸이 없으면 0.
fn masked_bad_fraction(mask: &Mask, r1: &[u8], r2: &[u8], copy: &[u8], w: usize, h: usize) -> f64 {
    let (mut masked, mut bad) = (0usize, 0usize);
    for cy in 0..mask.rows {
        for cx in 0..mask.cols {
            if !mask.at(cx, cy) {
                continue;
            }
            masked += 1;
            let cell = (cx * MASK_CELL, ((cx + 1) * MASK_CELL).min(w), cy * MASK_CELL, ((cy + 1) * MASK_CELL).min(h));
            if !masked_cell_ok(r1, r2, copy, w, cell) {
                bad += 1;
            }
        }
    }
    if masked == 0 { 0.0 } else { bad as f64 / masked as f64 }
}

/// 바뀐 곳을 가리는 칸의 크기(화소).
pub const MASK_CELL: usize = 16;
/// 두 화면의 한 화소가 이만큼(채널 값 차이) 넘게 다르면 바뀐 것으로 본다. 같은 화면을 두 번 찍으면 화소가 그대로라 작게 둔다.
pub const CHANGE_TOL: u8 = 2;
/// 바뀐 면적이 이 비율을 넘으면 빼지 않고 예전처럼 다 견준다: 많이 움직이는 페이지의 복사본이 빼낸 곳 뒤에 숨어 통과하지 못하게 한다.
pub const MAX_DYNAMIC: f64 = 0.15;

/// 살아 있던 화면을 두 번 찍은 사이에 바뀐 곳(칸 단위). 바뀐 칸은 둘레 한 칸까지 넓혀 잡는다(움직이는 것의 가장자리).
#[derive(Debug, Clone, PartialEq)]
pub struct Mask {
    cols: usize,
    rows: usize,
    bits: Vec<bool>,
    /// 가린 칸의 비율.
    pub fraction: f64,
}

impl Mask {
    fn at(&self, cx: usize, cy: usize) -> bool {
        cx < self.cols && cy < self.rows && self.bits[cy * self.cols + cx]
    }

    /// 화소 `(x, y)`가 가린 칸에 드는가.
    pub fn covers(&self, x: usize, y: usize) -> bool {
        self.at(x / MASK_CELL, y / MASK_CELL)
    }

    /// `(x, y)`에서 시작하는 `n x n` 창이 가린 칸에 걸치는가.
    fn touches(&self, x: usize, y: usize, n: usize) -> bool {
        let (c0, c1, r0, r1) = (x / MASK_CELL, (x + n - 1) / MASK_CELL, y / MASK_CELL, (y + n - 1) / MASK_CELL);
        (r0..=r1).any(|r| (c0..=c1).any(|c| self.at(c, r)))
    }
}

/// 같은 크기(`w x h`)의 두 화소 배열(한 점당 채널 수 `sa`·`sb`, 앞 세 채널이 RGB)에서 바뀐 칸을 찾는다. 크기가 맞지 않으면 None.
pub fn change_mask(a: &[u8], sa: usize, b: &[u8], sb: usize, w: usize, h: usize) -> Option<Mask> {
    if w == 0 || h == 0 || sa < 3 || sb < 3 || a.len() != w * h * sa || b.len() != w * h * sb {
        return None;
    }
    let (cols, rows) = (w.div_ceil(MASK_CELL), h.div_ceil(MASK_CELL));
    let mut changed = vec![false; cols * rows];
    for y in 0..h {
        for x in 0..w {
            let (i, j) = ((y * w + x) * sa, (y * w + x) * sb);
            if (0..3).any(|c| a[i + c].abs_diff(b[j + c]) > CHANGE_TOL) {
                changed[(y / MASK_CELL) * cols + x / MASK_CELL] = true;
            }
        }
    }
    let mut bits = vec![false; cols * rows];
    for r in 0..rows {
        for c in 0..cols {
            if !changed[r * cols + c] {
                continue;
            }
            for rr in r.saturating_sub(1)..=(r + 1).min(rows - 1) {
                for cc in c.saturating_sub(1)..=(c + 1).min(cols - 1) {
                    bits[rr * cols + cc] = true;
                }
            }
        }
    }
    let fraction = bits.iter().filter(|b| **b).count() as f64 / bits.len() as f64;
    Some(Mask { cols, rows, bits, fraction })
}

/// 비교를 못 하는 이유.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfit {
    /// PNG를 읽지 못했다.
    Decode,
    /// 두 그림의 크기가 다르다(배치가 달라졌다는 뜻이다. 늘려 맞추지 않는다).
    Size { live: (u32, u32), copy: (u32, u32) },
    /// 부른 쪽이 기다리기를 그만뒀다(마감이 지났다): 하던 계산을 접었다.
    Cancelled,
    /// P3를 sRGB로 바꾸며 상당수 화소(`MAX_CLIPPED` 초과)가 sRGB 밖이라 잘렸다: 넓은 색역의 색을 잃은 복사본이 맞는 것으로 보일 수 있어 견주지 않는다.
    Gamut { clipped: usize, of: usize },
}

/// 스크린샷 화소 값이 부호화된 색 공간.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    Srgb,
    DisplayP3,
}

impl Space {
    /// `matchMedia('(color-gamut: p3)')`가 참이면 그 화면은 P3로 찍힌다.
    pub fn from_p3(p3: bool) -> Space {
        if p3 { Space::DisplayP3 } else { Space::Srgb }
    }
}

fn decode(png: &[u8]) -> Result<DynamicImage, Unfit> {
    image::load_from_memory_with_format(png, image::ImageFormat::Png).map_err(|_| Unfit::Decode)
}

// ---- 색 공간 변환(sRGB와 Display P3는 같은 전달 함수를 쓰고 원색만 다르다) ----

const ENC_N: usize = 16384;

struct Tables {
    /// 부호화 값(0~255) → 선형 값.
    lin: [f32; 256],
    /// 선형 값(0~1을 `ENC_N`칸으로) → 부호화 값.
    enc: Vec<u8>,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut lin = [0f32; 256];
        for (i, l) in lin.iter_mut().enumerate() {
            let c = i as f64 / 255.0;
            *l = (if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }) as f32;
        }
        let enc = (0..ENC_N)
            .map(|i| {
                let l = i as f64 / (ENC_N - 1) as f64;
                let c = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
                (c * 255.0).round().clamp(0.0, 255.0) as u8
            })
            .collect();
        Tables { lin, enc }
    })
}

/// 선형 Display P3 → 선형 sRGB.
const P3_TO_SRGB: [[f32; 3]; 3] = [[1.224_940_2, -0.224_940_2, 0.0], [-0.042_056_95, 1.042_056_95, 0.0], [-0.019_637_555, -0.078_636_045, 1.098_273_6]];

/// sRGB 밖의 색으로 보는 선형 값의 허용 오차(0~1 단위). 8비트 반올림이 어두운 색에서 만드는 오차보다 크다.
const GAMUT_TOL: f32 = 0.004;
/// 변환이 이 비율(화소 수 대비)을 넘는 화소를 sRGB 밖으로 잘라야 하면 견주지 않는다(`Unfit::Gamut`).
const MAX_CLIPPED: f64 = 0.005;

/// P3로 부호화된 화소를 sRGB 부호화 값으로(sRGB 밖의 색은 가장자리로 자른다).
pub fn p3_to_srgb(p: [u8; 3]) -> [u8; 3] {
    p3_to_srgb_clip(p).0
}

/// `p3_to_srgb`와 같고, 허용 오차(`GAMUT_TOL`)보다 크게 sRGB 밖이라 잘렸는지도 돌려준다.
fn p3_to_srgb_clip(p: [u8; 3]) -> ([u8; 3], bool) {
    let t = tables();
    let l = [t.lin[p[0] as usize], t.lin[p[1] as usize], t.lin[p[2] as usize]];
    let mut out = [0u8; 3];
    let mut clipped = false;
    for (r, o) in out.iter_mut().enumerate() {
        let raw = P3_TO_SRGB[r][0] * l[0] + P3_TO_SRGB[r][1] * l[1] + P3_TO_SRGB[r][2] * l[2];
        clipped |= raw < -GAMUT_TOL || raw > 1.0 + GAMUT_TOL;
        let v = raw.clamp(0.0, 1.0);
        *o = t.enc[(v * (ENC_N - 1) as f32 + 0.5) as usize];
    }
    (out, clipped)
}

/// 화소 바이트의 보기: RGB·RGBA는 복사 없이 빌려 쓰고, 그 밖의 형식만 RGB로 바꿔 소유한다.
fn rgb_view(img: &DynamicImage) -> (Cow<'_, [u8]>, usize) {
    match img {
        DynamicImage::ImageRgb8(i) => (Cow::Borrowed(i.as_raw().as_slice()), 3),
        DynamicImage::ImageRgba8(i) => (Cow::Borrowed(i.as_raw().as_slice()), 4),
        other => (Cow::Owned(other.to_rgb8().into_raw()), 3),
    }
}

/// 취소를 확인하는 간격(화소 수).
const CANCEL_EVERY: usize = 16384;

/// 살아 있는 화면(`live_png`, 색 공간 `live_space`)과 복사본의 화면(`copy_png`, `copy_space`)을 견준다. 색 공간이 다르면 P3인 쪽을 sRGB로 바꾼 뒤 잰다.
/// `cancel`이 켜지면(부른 쪽이 마감에 걸려 기다리기를 그만뒀다) 하던 계산을 접고 `Unfit::Cancelled`를 돌려준다.
pub fn compare(live_png: &[u8], copy_png: &[u8], live_space: Space, copy_space: Space, cancel: &AtomicBool) -> Result<Cmp, Unfit> {
    compare_masked(live_png, None, copy_png, live_space, copy_space, &Strips::default(), cancel)
}

/// 견주지 않는 띠: 안쪽 스크롤 상자에서 늘 보이는 스크롤 막대(마우스를 쓰는 맥)가 차지한 자리. 사진의 CSS px(x, y, 폭, 높이)와 그 사진의 CSS 폭(`css_w`)으로 적는다.
/// 복사본을 검증하는 숨은 대상은 창이 없어 뷰포트 밖까지 한 번 찍으면 안쪽 막대가 모두 겹치는 막대로 바뀐다(실측): 살아 있던 탭의 사진에만 막대가 그려진다.
/// 띠 안의 화소만 빼고(SSIM 칸에서는 두 사진이 같은 값으로 보인다), 띠 밖의 차이(상자가 막대 폭만큼 넓어져 글이 다시 줄바꿈된 것 등)는 그대로 잰다.
#[derive(Clone, Debug, Default)]
pub struct Strips {
    pub css_w: f64,
    pub rects: Vec<[f64; 4]>,
}

impl Strips {
    /// 사진 화소(`w`×`h`)마다 띠 안인가. 띠가 없으면 없다. 띠는 걸친 화소까지 넣는다(바깥쪽으로 올림).
    fn mask(&self, w: u32, h: u32) -> Option<Vec<bool>> {
        if self.rects.is_empty() || !(self.css_w > 0.0) {
            return None;
        }
        let k = f64::from(w) / self.css_w;
        let mut m = vec![false; w as usize * h as usize];
        for r in &self.rects {
            let x0 = (r[0] * k).floor().clamp(0.0, f64::from(w)) as usize;
            let y0 = (r[1] * k).floor().clamp(0.0, f64::from(h)) as usize;
            let x1 = ((r[0] + r[2]) * k).ceil().clamp(0.0, f64::from(w)) as usize;
            let y1 = ((r[1] + r[3]) * k).ceil().clamp(0.0, f64::from(h)) as usize;
            for y in y0..y1 {
                m[y * w as usize + x0..y * w as usize + x1].fill(true);
            }
        }
        Some(m)
    }
}

/// `compare`에 살아 있던 화면의 두 번째 사진(`live2_png`, 첫 사진과 ~200ms 뒤에 같은 조건으로 찍었다)을 더한다: 두 사진 사이에 바뀐 곳(돌아가는 광고·시계·영상·움직이는 것)은
/// 복사본이 어떤 순간을 담았든 한 사진과 꼭 맞출 수 없으므로 평균 오차·SSIM·조각 검사에서 뺀다(`change_mask`). 문턱은 그대로다.
/// 뺀 칸도 무시하지는 않는다: 칸마다 복사본이 두 사진 중 하나와 느슨한 문턱(`MASKED_MIN_SSIM`·`MASKED_MAX_MAE`)으로는 맞아야 하고, 맞지 않는 칸이
/// `MAX_MASKED_BAD`를 넘으면 떨어진다(`Cmp::masked_bad`, 바뀐 자리에 빈 패널이 숨는 것을 막는다).
/// 바뀐 면적이 `MAX_DYNAMIC`를 넘거나 두 번째 사진을 쓸 수 없으면 빼지 않고 `compare`와 같다. 뺀 비율은 `Cmp::excluded`에 남는다.
/// `strips`(안쪽 상자의 스크롤 막대 자리) 안의 화소는 어느 검사에도 넣지 않는다.
pub fn compare_masked(live_png: &[u8], live2_png: Option<&[u8]>, copy_png: &[u8], live_space: Space, copy_space: Space, strips: &Strips, cancel: &AtomicBool) -> Result<Cmp, Unfit> {
    // 마감에 걸려 부른 쪽이 떠났다면 PNG 하나를 더 풀거나 큰 회색조 버퍼를 잡기 전에 접는다(전체 페이지에서 한 번에 수십 MiB)
    let cancelled = || cancel.load(Ordering::Relaxed);
    if cancelled() {
        return Err(Unfit::Cancelled);
    }
    let la = decode(live_png)?;
    if cancelled() {
        return Err(Unfit::Cancelled);
    }
    // 색 공간이 다를 때만 P3인 쪽을 바꾼다
    let (conv_a, conv_b) = (live_space != copy_space && live_space == Space::DisplayP3, live_space != copy_space && copy_space == Space::DisplayP3);
    let luma = |p: [u8; 3]| ((2126 * u32::from(p[0]) + 7152 * u32::from(p[1]) + 722 * u32::from(p[2])) / 10000) as u8;
    // 바뀐 곳: 두 번째 사진은 칸을 찾고 회색조만 남긴 뒤 버린다(복사본의 그림과 함께 쥐지 않는다). 그 회색조로 뺀 칸이 둘째 기준과 맞는지 본다
    let mut dynamic = 0.0;
    let mask = live2_png.and_then(|b| decode(b).ok()).and_then(|l2| {
        if (l2.width(), l2.height()) != (la.width(), la.height()) {
            return None;
        }
        let ((ra, sa), (r2, s2)) = (rgb_view(&la), rgb_view(&l2));
        let m = change_mask(&ra, sa, &r2, s2, la.width() as usize, la.height() as usize)?;
        dynamic = m.fraction;
        if !(m.fraction > 0.0 && m.fraction <= MAX_DYNAMIC) {
            return None;
        }
        let g2: Vec<u8> = (0..la.width() as usize * la.height() as usize)
            .map(|i| {
                let p = [r2[i * s2], r2[i * s2 + 1], r2[i * s2 + 2]];
                luma(if conv_a { p3_to_srgb_clip(p).0 } else { p })
            })
            .collect();
        Some((m, g2))
    });
    let (mask, g2) = match mask {
        Some((m, g)) => (Some(m), g),
        None => (None, Vec::new()),
    };
    if cancelled() {
        return Err(Unfit::Cancelled);
    }
    let lb = decode(copy_png)?;
    if (la.width(), la.height()) != (lb.width(), lb.height()) {
        return Err(Unfit::Size { live: (la.width(), la.height()), copy: (lb.width(), lb.height()) });
    }
    let (w, h) = (la.width(), la.height());
    let n = w as usize * h as usize;
    if cancelled() {
        return Err(Unfit::Cancelled);
    }
    let (mut ga, mut gb) = (vec![0u8; n], vec![0u8; n]);
    let (mut abs, mut sum, mut sq) = (0u64, [0i64; 3], [0i64; 3]);
    let mae = {
        let ((ra, sa), (rb, sb)) = (rgb_view(&la), rgb_view(&lb));
        // (화소, sRGB 밖이라 잘렸는가)
        let at = |raw: &[u8], stride: usize, i: usize, conv: bool| {
            let p = [raw[i * stride], raw[i * stride + 1], raw[i * stride + 2]];
            if conv { p3_to_srgb_clip(p) } else { (p, false) }
        };
        let mut clipped = 0usize;
        // 가린 칸(살아 있던 화면에서 바뀐 곳)의 화소는 오차에 넣지 않는다
        let wu = w as usize;
        // 스크롤 막대 띠의 화소는 복사본 쪽도 살아 있던 화면의 값으로 둔다: SSIM 칸이 띠에 걸쳐도 띠 안은 같은 값이고, 띠 밖만 견준다
        let strip = strips.mask(w, h);
        let in_strip = |i: usize| strip.as_ref().is_some_and(|s| s[i]);
        let masked = |i: usize| mask.as_ref().is_some_and(|m| m.covers(i % wu, i / wu)) || in_strip(i);
        let mut used = 0usize;
        for i in 0..n {
            if i % CANCEL_EVERY == 0 && cancel.load(Ordering::Relaxed) {
                return Err(Unfit::Cancelled);
            }
            let ((a, ca), (b, cb)) = (at(&ra, sa, i, conv_a), at(&rb, sb, i, conv_b));
            ga[i] = luma(a);
            if in_strip(i) {
                gb[i] = ga[i];
                continue;
            }
            clipped += usize::from(ca || cb);
            gb[i] = luma(b);
            if masked(i) {
                continue;
            }
            used += 1;
            for c in 0..3 {
                let d = i64::from(b[c]) - i64::from(a[c]);
                abs += d.unsigned_abs();
                sum[c] += d;
                sq[c] += d * d;
            }
        }
        // 변환이 sRGB 밖의 색을 상당수 잘라 냈다면 넓은 색역의 색이 어떻게 됐는지 이 견줌으로는 알 수 없다(잘린 색은 복사본이 잃은 색과 같아 보인다): 견주지 않는다
        if clipped as f64 > MAX_CLIPPED * n as f64 {
            return Err(Unfit::Gamut { clipped, of: n });
        }
        // 채널마다 일정한 작은 치우침만 있으면 그 치우침을 빼고 잰다(`UNIFORM`)
        let nf = used.max(1) as f64;
        let raw = abs as f64 / (used.max(1) * 3) as f64;
        let means: Vec<f64> = sum.iter().map(|s| *s as f64 / nf).collect();
        let uniform = (0..3).all(|c| {
            let var = (sq[c] as f64 / nf - means[c] * means[c]).max(0.0);
            means[c].abs() <= MAX_OFFSET && var.sqrt() <= UNIFORM_STD
        });
        if uniform && used > 0 {
            let mut adjusted = 0f64;
            for i in 0..n {
                if i % CANCEL_EVERY == 0 && cancel.load(Ordering::Relaxed) {
                    return Err(Unfit::Cancelled);
                }
                if masked(i) {
                    continue;
                }
                let ((a, _), (b, _)) = (at(&ra, sa, i, conv_a), at(&rb, sb, i, conv_b));
                for c in 0..3 {
                    adjusted += ((f64::from(b[c]) - f64::from(a[c])) - means[c]).abs();
                }
            }
            raw.min(adjusted / (used * 3) as f64)
        } else {
            raw
        }
    };
    // 원본 그림은 여기서 버린다(SSIM은 회색조만 본다)
    drop((la, lb));
    let (a, b) = (GrayImage::from_raw(w, h, ga).ok_or(Unfit::Decode)?, GrayImage::from_raw(w, h, gb).ok_or(Unfit::Decode)?);
    let mut c = ssim_blocks(&a, &b, mask.as_ref(), cancel).ok_or(Unfit::Cancelled)?;
    c.mae = mae;
    c.excluded = mask.as_ref().map(|m| m.fraction).unwrap_or(0.0);
    c.dynamic = dynamic;
    // 뺀 칸도 복사본이 두 기준 중 하나와는 맞아야 한다(뺀 곳 뒤에 빈 패널이 숨어 통과하지 못하게)
    c.masked_bad = mask.as_ref().map(|m| masked_bad_fraction(m, a.as_raw(), &g2, b.as_raw(), w as usize, h as usize)).unwrap_or(0.0);
    Ok(c)
}

/// 일정한 치우침으로 보는 한도: 채널 평균 차이가 이 안(0~255 단위)이고 차이의 표준편차가 `UNIFORM_STD` 이하일 때만 치우침을 뺀다.
const MAX_OFFSET: f64 = 8.0;
const UNIFORM_STD: f64 = 2.5;

/// 평균 절대 오차(0~255). 두 화면 사이에 **채널마다 일정한 작은 치우침**만 있으면 그 치우침을 빼고 잰다.
/// 치우침으로 보는 조건은 채널 평균 차이가 `MAX_OFFSET` 이하이고 차이가 거의 한결같을 때(표준편차 `UNIFORM_STD` 이하)다. 한 곳이 통째로 다르거나 곳곳이 다른 차이는
/// 분산이 커서 조건에 들지 않으므로 그대로 잰다(SSIM·조각 검사는 이와 상관없이 따로 본다). `ch`는 한 점당 채널 수(그림 바이트는 채널이 번갈아 놓인다).
pub fn robust_mae(pa: &[u8], pb: &[u8], ch: usize) -> f64 {
    let ch = ch.max(1);
    let len = pa.len().min(pb.len());
    let n = (len / ch).max(1) as f64;
    let raw = pa.iter().zip(pb.iter()).map(|(x, y)| u64::from(x.abs_diff(*y))).sum::<u64>() as f64 / len.max(1) as f64;
    let (mut sum, mut sq) = (vec![0i64; ch], vec![0i64; ch]);
    for (i, (x, y)) in pa.iter().zip(pb.iter()).enumerate() {
        let d = i64::from(*y) - i64::from(*x);
        sum[i % ch] += d;
        sq[i % ch] += d * d;
    }
    let means: Vec<f64> = sum.iter().map(|s| *s as f64 / n).collect();
    let uniform = (0..ch).all(|c| {
        let var = (sq[c] as f64 / n - means[c] * means[c]).max(0.0);
        means[c].abs() <= MAX_OFFSET && var.sqrt() <= UNIFORM_STD
    });
    if !uniform {
        return raw;
    }
    let adjusted = pa.iter().zip(pb.iter()).enumerate().map(|(i, (x, y))| ((f64::from(*y) - f64::from(*x)) - means[i % ch]).abs()).sum::<f64>() / len.max(1) as f64;
    adjusted.min(raw)
}

pub fn compare_gray(a: &GrayImage, b: &GrayImage) -> Cmp {
    let mut c = ssim_blocks(a, b, None, &AtomicBool::new(false)).expect("not cancelled");
    c.mae = robust_mae(a.as_raw(), b.as_raw(), 1);
    c
}

/// 회색조 SSIM과 조각별 SSIM(`mae`는 부른 쪽이 채운다). 가린 칸(`mask`)에 걸치는 창은 빼고 잰다. `cancel`이 켜지면 None.
fn ssim_blocks(a: &GrayImage, b: &GrayImage, mask: Option<&Mask>, cancel: &AtomicBool) -> Option<Cmp> {
    let (w, h) = a.dimensions();
    let (pa, pb) = (a.as_raw(), b.as_raw());
    const C1: f64 = 6.5025;
    const C2: f64 = 58.5225;
    let (wu, hu) = (w as usize, h as usize);
    let window = |x0: usize, y0: usize| -> f64 {
        let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0u32, 0u32, 0u32, 0u32, 0u32);
        for y in y0..y0 + 8 {
            let row = y * wu + x0;
            let (ra, rb) = (&pa[row..row + 8], &pb[row..row + 8]);
            for k in 0..8 {
                let (p, q) = (u32::from(ra[k]), u32::from(rb[k]));
                sa += p;
                sb += q;
                saa += p * p;
                sbb += q * q;
                sab += p * q;
            }
        }
        let n = 64.0;
        let (ma, mb) = (f64::from(sa) / n, f64::from(sb) / n);
        let (va, vb, cov) = (f64::from(saa) / n - ma * ma, f64::from(sbb) / n - mb * mb, f64::from(sab) / n - ma * mb);
        ((2.0 * ma * mb + C1) * (2.0 * cov + C2)) / ((ma * ma + mb * mb + C1) * (va + vb + C2))
    };
    let (bw, bh) = (wu.div_ceil(64), hu.div_ceil(64));
    let mut block_sum = vec![0f64; bw * bh];
    let mut block_n = vec![0u32; bw * bh];
    let (mut total, mut count) = (0f64, 0u64);
    let mut y = 0;
    while y + 8 <= hu {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let mut x = 0;
        while x + 8 <= wu {
            if mask.is_some_and(|m| m.touches(x, y, 8)) {
                x += 4;
                continue;
            }
            let s = window(x, y);
            total += s;
            count += 1;
            let bi = (y / 64) * bw + x / 64;
            block_sum[bi] += s;
            block_n[bi] += 1;
            x += 4;
        }
        y += 4;
    }
    // 창이 거의 없는 가장자리 조각은 뺀다
    let blocks: Vec<f64> = block_sum.iter().zip(&block_n).filter(|(_, n)| **n > 8).map(|(s, n)| s / f64::from(*n)).collect();
    let worst = blocks.iter().cloned().fold(1.0, f64::min);
    let bad = blocks.iter().filter(|s| **s < 0.9).count() as f64 / blocks.len().max(1) as f64;
    Some(Cmp { mae: 0.0, ssim: if count == 0 { 1.0 } else { total / count as f64 }, worst_patch: worst, bad_patches: bad, w, h, excluded: 0.0, dynamic: 0.0, masked_bad: 0.0 })
}

/// 검증 문턱. 시제품 단계에서 쉬운 페이지(게시판·문서·단순 페이지)는 SSIM 0.994 이상이었고, 복잡한 사이트(네이버 0.895 등)는 한참 아래였다.
pub const MIN_SSIM: f64 = 0.99;
pub const MAX_MAE: f64 = 3.0;
/// 한 조각이라도 이보다 나쁘면 통째로 빠진 곳이 있는 것으로 본다.
pub const MIN_WORST_PATCH: f64 = 0.55;
/// SSIM 0.9 미만 조각이 이 비율을 넘으면 큰 영역이 어긋난 것이다.
pub const MAX_BAD_PATCHES: f64 = 0.02;

/// 한 장이 문턱을 넘는가. 넘지 못하면 가장 먼저 걸린 이유(짧은 코드).
pub fn passes(c: &Cmp) -> Result<(), &'static str> {
    if c.ssim < MIN_SSIM {
        Err("ssim")
    } else if c.mae > MAX_MAE {
        Err("mae")
    } else if c.worst_patch < MIN_WORST_PATCH {
        Err("missing_block")
    } else if c.bad_patches > MAX_BAD_PATCHES {
        Err("patches")
    } else if c.masked_bad > MAX_MASKED_BAD {
        Err("changed_area")
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> GrayImage {
        GrayImage::from_fn(w, h, |x, y| image::Luma([f(x, y)]))
    }

    fn png(g: &GrayImage) -> Vec<u8> {
        let mut out = Vec::new();
        image::DynamicImage::ImageLuma8(g.clone()).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// 같은 색 공간으로 견준다.
    fn compare_same(a: &[u8], b: &[u8]) -> Result<Cmp, Unfit> {
        compare(a, b, Space::Srgb, Space::Srgb, &AtomicBool::new(false))
    }

    /// 글자 비슷한 무늬(줄무늬).
    fn text(x: u32, y: u32) -> u8 {
        if (x / 3 + y / 5) % 4 == 0 { 40 } else { 235 }
    }

    #[test]
    fn identical_images_pass_with_perfect_scores() {
        let a = img(320, 200, text);
        let c = compare_same(&png(&a), &png(&a)).unwrap();
        assert!(c.ssim > 0.9999 && c.mae == 0.0 && c.worst_patch > 0.9999 && c.bad_patches == 0.0, "{c:?}");
        assert!(passes(&c).is_ok());
    }

    #[test]
    fn a_missing_block_is_caught_by_the_patch_check_though_the_average_barely_moves() {
        // 글줄이 드문 페이지(대부분 빈 바탕)
        let sparse = |x: u32, y: u32| if y % 60 < 12 && x % 5 < 3 { 40 } else { 235 };
        let a = img(1280, 800, sparse);
        // 192x144 조각 하나가 통째로 비어 있다(빠진 그림)
        let b = img(1280, 800, |x, y| if (100..292).contains(&x) && (100..244).contains(&y) { 235 } else { sparse(x, y) });
        let c = compare_gray(&a, &b);
        assert!(c.ssim >= MIN_SSIM && c.mae <= MAX_MAE, "the global numbers alone would pass it: {c:?}");
        assert!(passes(&c).is_err(), "{c:?}");
    }

    /// 안쪽 상자의 스크롤 막대 띠는 견주지 않지만, 띠 바로 옆의 차이는 그대로 잡힌다(띠는 걸친 화소까지만, 화면 배율에 맞춰 넓힌다).
    #[test]
    fn a_scrollbar_strip_is_left_out_and_nothing_next_to_it() {
        let sparse = |x: u32, y: u32| if y % 60 < 12 && x % 5 < 3 { 40 } else { 235 };
        let a = img(1280, 800, sparse);
        // 살아 있던 화면에만 막대(x 600..630 화소 = CSS 300..315, 화면 배율 2)가 그려졌다
        let bar = img(1280, 800, |x, y| if (600..630).contains(&x) && (100..500).contains(&y) { 120 } else { sparse(x, y) });
        let strips = Strips { css_w: 640.0, rects: vec![[300.0, 50.0, 15.0, 200.0]] };
        let c = compare_masked(&png(&bar), None, &png(&a), Space::Srgb, Space::Srgb, &strips, &AtomicBool::new(false)).unwrap();
        assert!(passes(&c).is_ok() && c.mae == 0.0, "{c:?}");
        // 같은 띠에서 한 칸 비켜난 차이는 뺄 수 없다
        let next = img(1280, 800, |x, y| if (630..660).contains(&x) && (100..500).contains(&y) { 120 } else { sparse(x, y) });
        let c = compare_masked(&png(&next), None, &png(&a), Space::Srgb, Space::Srgb, &strips, &AtomicBool::new(false)).unwrap();
        assert!(passes(&c).is_err(), "{c:?}");
    }

    #[test]
    fn small_noise_passes_and_a_global_shift_fails() {
        let a = img(400, 300, text);
        let noisy = img(400, 300, |x, y| text(x, y).saturating_add(((x * 7 + y * 13) % 3) as u8));
        assert!(passes(&compare_gray(&a, &noisy)).is_ok(), "{:?}", compare_gray(&a, &noisy));
        let shifted = img(400, 300, |x, y| text(x + 2, y));
        assert!(passes(&compare_gray(&a, &shifted)).is_err());
    }

    fn rgb_png(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let g = image::RgbImage::from_fn(w, h, |x, y| image::Rgb(f(x, y)));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(g).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// 글자 무늬에 색을 입힌 바탕.
    fn colored(x: u32, y: u32) -> [u8; 3] {
        let t = text(x, y);
        [t, t.saturating_sub(10), t.saturating_sub(30)]
    }

    fn raw_mae(a: &[u8], b: &[u8]) -> f64 {
        let (a, b) = (image::load_from_memory(a).unwrap().to_rgb8(), image::load_from_memory(b).unwrap().to_rgb8());
        a.as_raw().iter().zip(b.as_raw()).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.as_raw().len() as f64
    }

    #[test]
    fn a_uniform_small_colour_offset_is_accepted_but_a_local_difference_is_not() {
        let live = rgb_png(400, 300, colored);
        // 색 공간 차이: 채널마다 일정한 치우침(+4, +3, +5)이 화면 전체에 있다. 치우침을 빼지 않은 평균 오차는 문턱(3)을 넘는다
        let shifted = rgb_png(400, 300, |x, y| {
            let c = colored(x, y);
            [c[0] + 4, c[1] + 3, c[2] + 5]
        });
        let c = compare_same(&live, &shifted).unwrap();
        assert!(c.mae < 0.1, "the uniform offset is removed before the average: {c:?}");
        assert!(passes(&c).is_ok(), "{c:?}");
        assert!(raw_mae(&live, &shifted) > MAX_MAE, "without the correction this would fail the threshold");
        // 한 곳(전체의 20%)이 다르다: 차이가 고르지 않아 치우침으로 보지 않고 그대로 거절한다
        let local = rgb_png(400, 300, |x, y| if x < 80 { [colored(x, y)[0] / 2 + 100, 20, 200] } else { colored(x, y) });
        let c = compare_same(&live, &local).unwrap();
        assert!(c.mae > MAX_MAE, "{c:?}");
        assert!(passes(&c).is_err(), "{c:?}");
        // 치우침이 크면(8 초과) 일정해도 뺀 값을 쓰지 않는다
        let big = rgb_png(400, 300, |x, y| {
            let c = colored(x, y);
            [c[0] + 12, c[1] + 12, c[2] + 12]
        });
        assert!(compare_same(&live, &big).unwrap().mae > MAX_MAE);
    }

    /// 여러 색의 블록과 글자 무늬(실제 페이지처럼 색이 다양하다).
    fn palette(x: u32, y: u32) -> [u8; 3] {
        let base: [[u8; 3]; 6] = [[224, 224, 108], [219, 191, 87], [133, 224, 108], [129, 228, 129], [90, 120, 200], [250, 250, 250]];
        let c = base[((x / 40 + y / 30) % 6) as usize];
        if (x / 3 + y / 5) % 7 == 0 { [30, 30, 30] } else { c }
    }

    /// sRGB로 부호화된 화소를 P3로 부호화한 값(시험용: 표와 별개로 계산한다).
    fn srgb_to_p3(c: [u8; 3]) -> [u8; 3] {
        let dec = |v: u8| {
            let c = f64::from(v) / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let enc = |l: f64| {
            let l = l.clamp(0.0, 1.0);
            (255.0 * if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }).round() as u8
        };
        let (r, g, b) = (dec(c[0]), dec(c[1]), dec(c[2]));
        [enc(0.8224621 * r + 0.1775380 * g), enc(0.0331941 * r + 0.9668058 * g), enc(0.0170827 * r + 0.0723974 * g + 0.9105199 * b)]
    }

    /// 실측한 색 어긋남(창이 있는 탭은 sRGB, 창이 없는 숨은 대상은 P3로 찍는다): (224,224,108)이 (224,224,124)로, 흰색은 흰색으로 찍힌다.
    /// 색 공간을 알려 주면 P3를 sRGB로 정확히 바꿔 통과하고, 알려 주지 않으면(같은 공간으로 견주면) 평균 오차 때문에 거절된다.
    #[test]
    fn the_measured_srgb_vs_p3_colour_drift_is_accepted_only_when_the_spaces_are_declared() {
        // 실측 값 그대로
        assert_eq!(srgb_to_p3([224, 224, 108]), [224, 224, 124]);
        assert!(srgb_to_p3([219, 191, 87]).iter().zip([215u8, 192, 103]).all(|(a, b)| a.abs_diff(b) <= 1), "{:?}", srgb_to_p3([219, 191, 87]));
        assert_eq!(srgb_to_p3([255, 255, 255]), [255, 255, 255]);
        // 변환 표가 같은 값을 거꾸로 돌려준다
        assert!(p3_to_srgb([224, 224, 124]).iter().zip([224u8, 224, 108]).all(|(a, b)| a.abs_diff(b) <= 1), "{:?}", p3_to_srgb([224, 224, 124]));
        assert_eq!(p3_to_srgb([255, 255, 255]), [255, 255, 255]);

        let live = rgb_png(640, 360, palette);
        let copy = rgb_png(640, 360, |x, y| srgb_to_p3(palette(x, y)));
        assert!(raw_mae(&live, &copy) > MAX_MAE, "the undeclared drift alone fails the threshold: {}", raw_mae(&live, &copy));
        let undeclared = compare_same(&live, &copy).unwrap();
        assert!(passes(&undeclared).is_err(), "{undeclared:?}");
        let declared = compare(&live, &copy, Space::Srgb, Space::DisplayP3, &AtomicBool::new(false)).unwrap();
        assert!(declared.mae < 1.0 && passes(&declared).is_ok(), "{declared:?}");
        // 반대로 살아 있는 쪽이 P3이고 복사본이 sRGB여도 같다
        let rev = compare(&copy, &live, Space::DisplayP3, Space::Srgb, &AtomicBool::new(false)).unwrap();
        assert!(rev.mae < 1.0 && passes(&rev).is_ok(), "{rev:?}");
        // 두 쪽이 같은 공간이면 바꾸지 않는다(같은 P3끼리는 그대로 같다)
        let same = compare(&copy, &copy, Space::DisplayP3, Space::DisplayP3, &AtomicBool::new(false)).unwrap();
        assert!(same.mae == 0.0 && passes(&same).is_ok());
        // 색 공간이 맞아도 내용이 빠진 복사본(한 곳 15%가 흰색)은 거절된다
        let missing = rgb_png(640, 360, |x, y| if x < 96 { [250, 250, 250] } else { srgb_to_p3(palette(x, y)) });
        let m = compare(&live, &missing, Space::Srgb, Space::DisplayP3, &AtomicBool::new(false)).unwrap();
        assert!(passes(&m).is_err(), "{m:?}");
    }

    /// 한 곳의 색만 바뀐 복사본은 어떤 색 공간 설정에서도 통과하지 않는다. 예전의 3x3 행렬 맞춤은 파란 판 하나의 색(#2864F0 → #5A64BE)을 R·B 섞기로 설명해
    /// 평균 오차 0으로 통과시켰다(원래 평균 오차 16.67). 이제 화면 내용으로 변환을 맞추지 않으므로 그대로 16.67이다.
    #[test]
    fn a_page_whose_one_panel_changed_colour_is_never_certified_by_a_colour_transform() {
        let live = rgb_png(768, 256, |x, _| if x < 384 { [0x28, 0x64, 0xF0] } else if x < 576 { [255, 255, 255] } else { [0x40, 0xC0, 0x40] });
        let attack = rgb_png(768, 256, |x, _| if x < 384 { [0x5A, 0x64, 0xBE] } else if x < 576 { [255, 255, 255] } else { [0x40, 0xC0, 0x40] });
        for (ls, cs) in [(Space::Srgb, Space::Srgb), (Space::Srgb, Space::DisplayP3), (Space::DisplayP3, Space::Srgb), (Space::DisplayP3, Space::DisplayP3)] {
            // 이 그림의 파란 판은 P3로 읽으면 sRGB 밖이라 변환 쪽이 견주기를 거절할 수도 있다(어느 쪽이든 통과하지 않는다)
            match compare(&live, &attack, ls, cs, &AtomicBool::new(false)) {
                Ok(c) => assert!(c.mae > MAX_MAE && passes(&c).is_err(), "{ls:?}/{cs:?}: {c:?}"),
                Err(e) => assert!(matches!(e, Unfit::Gamut { .. }) && ls != cs, "{ls:?}/{cs:?}: {e:?}"),
            }
        }
        let same = compare_same(&live, &attack).unwrap();
        assert!((same.mae - 16.67).abs() < 0.1, "{same:?}");
    }

    /// P3를 sRGB로 바꿀 때 상당수 화소가 sRGB 밖이라 잘리면(넓은 색역의 색을 잃은 복사본이 잘린 색과 같아 보인다) 견주지 않고 거절한다.
    /// 정상적인 sRGB 내용(원색·어두운 색 포함)은 P3로 부호화돼도 잘리지 않는다.
    #[test]
    fn a_comparison_that_would_clip_wide_gamut_colours_is_refused_instead_of_matching() {
        // P3 초록 (0,255,0)은 sRGB 밖이다: 변환하면 sRGB 초록 (0,255,0)으로 잘려, 그 색을 잃은 쪽(sRGB 초록)과 같아 보인다
        let live = rgb_png(256, 256, |_, _| [0, 255, 0]);
        let copy = rgb_png(256, 256, |_, _| [0, 255, 0]);
        assert!(matches!(compare(&live, &copy, Space::Srgb, Space::DisplayP3, &AtomicBool::new(false)), Err(Unfit::Gamut { .. })));
        assert!(matches!(compare(&copy, &live, Space::DisplayP3, Space::Srgb, &AtomicBool::new(false)), Err(Unfit::Gamut { .. })));
        // 같은 공간끼리는 변환이 없어 그대로 견준다
        assert!(compare(&live, &copy, Space::DisplayP3, Space::DisplayP3, &AtomicBool::new(false)).is_ok());
        // 작은 부분(0.2%)만 잘리면 견준다
        let few = rgb_png(256, 256, |x, y| if x < 2 && y < 16 { [0, 255, 0] } else { srgb_to_p3(palette(x, y)) });
        let base = rgb_png(256, 256, |x, y| if x < 2 && y < 16 { [0, 255, 0] } else { palette(x, y) });
        assert!(compare(&base, &few, Space::Srgb, Space::DisplayP3, &AtomicBool::new(false)).is_ok());
        // sRGB의 원색·흑백은 P3로 부호화한 뒤 되돌려도 잘리지 않는다
        let prim = |x: u32, _| [[255, 0, 0], [0, 255, 0], [0, 0, 255], [0, 0, 0], [255, 255, 255], [1, 2, 3], [0, 0, 10]][(x / 8 % 7) as usize];
        let live = rgb_png(224, 64, prim);
        let copy = rgb_png(224, 64, |x, y| srgb_to_p3(prim(x, y)));
        assert!(compare(&live, &copy, Space::Srgb, Space::DisplayP3, &AtomicBool::new(false)).is_ok(), "sRGB primaries survive the round trip without clipping");
    }

    /// 부른 쪽이 기다리기를 그만두면(마감) 계산을 접는다.
    #[test]
    fn a_cancelled_comparison_stops_early() {
        let a = rgb_png(640, 360, palette);
        let stop = AtomicBool::new(true);
        assert_eq!(compare(&a, &a, Space::Srgb, Space::Srgb, &stop), Err(Unfit::Cancelled));
    }

    /// 취소는 두 PNG를 푸는 사이와 큰 버퍼를 잡기 전에도 본다: 첫 그림을 푸는 동안 취소되면 둘째 그림(여기서는 깨진 파일)을 풀려 하지 않고 `Cancelled`로 접는다.
    #[test]
    fn cancellation_is_checked_between_the_decodes_not_only_in_the_pixel_loops() {
        // 푸는 데 시간이 걸리는 큰 잡음 그림
        let big = rgb_png(3000, 3000, |x, y| [(x * 7 + y * 13) as u8, (x ^ y) as u8, (x.wrapping_mul(31) ^ y.wrapping_mul(17)) as u8]);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let flip = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1));
            s.store(true, Ordering::SeqCst);
        });
        let r = compare(&big, b"not a png", Space::Srgb, Space::Srgb, &stop);
        flip.join().unwrap();
        assert_eq!(r, Err(Unfit::Cancelled), "a garbage second file must not turn a cancellation into a decode error");
        // 취소가 없으면 같은 입력은 깨진 파일이라 `Decode`다
        assert_eq!(compare(&big, b"not a png", Space::Srgb, Space::Srgb, &AtomicBool::new(false)), Err(Unfit::Decode));
    }

    fn masked(live: &[u8], live2: Option<&[u8]>, copy: &[u8]) -> Result<Cmp, Unfit> {
        compare_masked(live, live2, copy, Space::Srgb, Space::Srgb, &Strips::default(), &AtomicBool::new(false))
    }

    /// 바뀐 칸은 둘레 한 칸까지 넓혀 잡고, 같은 두 화면이면 바뀐 곳이 없다. 채널 수가 다른 두 배열(RGB·RGBA)도 견준다.
    #[test]
    fn the_change_mask_marks_changed_cells_and_their_neighbours() {
        let (w, h) = (64usize, 64usize);
        let a = vec![200u8; w * h * 3];
        let mut b = vec![200u8; w * h * 4];
        assert_eq!(change_mask(&a, 3, &b, 4, w, h).unwrap().fraction, 0.0);
        // 화소 하나가 문턱(CHANGE_TOL)만큼만 다르면 바뀐 것이 아니다
        b[(20 * w + 20) * 4] = 200 + CHANGE_TOL;
        assert_eq!(change_mask(&a, 3, &b, 4, w, h).unwrap().fraction, 0.0);
        // 칸 (1,1)의 화소 하나가 바뀌었다: 4x4 칸 중 (0..=2, 0..=2) 아홉 칸을 가린다
        b[(20 * w + 20) * 4] = 120;
        let m = change_mask(&a, 3, &b, 4, w, h).unwrap();
        assert_eq!(m.fraction, 9.0 / 16.0);
        assert!(m.covers(0, 0) && m.covers(47, 47) && !m.covers(48, 0) && !m.covers(0, 48));
        // 크기가 맞지 않으면 없다
        assert!(change_mask(&a, 3, &b[..10], 4, w, h).is_none());
    }

    /// 두 기준 화면 사이에 바뀐 곳(돌아가는 광고)은 엄격한 문턱에서 빼고, 복사본이 그 자리에 두 기준 중 어느 한 순간을 담았으면 떨어뜨리지 않는다.
    /// 문턱은 그대로라 바뀌지 않은 곳에 빠진 조각이 있으면 여전히 떨어진다.
    #[test]
    fn a_region_that_changed_between_the_reference_shots_is_left_out_of_the_gate() {
        let (w, h) = (640u32, 480u32);
        let ad = |x: u32, y: u32| (64..192).contains(&x) && (64..160).contains(&y);
        let live = png(&img(w, h, text));
        // 두 번째 화면: 광고 자리가 다른 그림이 됐다(전체의 ~4% + 둘레)
        let live2 = png(&img(w, h, |x, y| if ad(x, y) { 255 - text(x, y) } else { text(x, y) }));
        // 복사본은 광고 자리에 두 번째 화면의 순간을 담았다(첫 기준과는 다르다)
        let copy = png(&img(w, h, |x, y| if ad(x, y) { 255 - text(x, y) } else { text(x, y) }));
        let plain = masked(&live, None, &copy).unwrap();
        assert!(passes(&plain).is_err(), "without the second shot the ad fails the copy: {plain:?}");
        let c = masked(&live, Some(&live2), &copy).unwrap();
        assert!(passes(&c).is_ok(), "{c:?}");
        assert!(c.excluded > 0.0 && c.excluded <= MAX_DYNAMIC && c.excluded == c.dynamic && c.masked_bad == 0.0, "{c:?}");
        // 바뀌지 않은 곳에 빠진 조각이 있으면 뺀 것과 상관없이 떨어진다
        let broken = png(&img(w, h, |x, y| if ad(x, y) { 255 - text(x, y) } else if (320..480).contains(&x) && (240..400).contains(&y) { 235 } else { text(x, y) }));
        assert!(passes(&masked(&live, Some(&live2), &broken).unwrap()).is_err());
        // 두 번째 화면이 같으면(움직이는 것이 없다) 빼지 않는다
        let same = masked(&live, Some(&live), &copy).unwrap();
        assert_eq!((same.excluded, same.dynamic), (0.0, 0.0));
        assert_eq!(same, plain);
    }

    /// 바뀐 곳은 무시하지 않는다: 그 자리에 내용 대신 단색 사각형(빈 패널·빠진 광고 틀)이 있으면 두 기준 어느 쪽과도 맞지 않아 떨어진다.
    #[test]
    fn a_changed_region_replaced_by_a_flat_rectangle_fails() {
        let (w, h) = (640u32, 480u32);
        let ad = |x: u32, y: u32| (64..192).contains(&x) && (64..160).contains(&y);
        let live = png(&img(w, h, text));
        let live2 = png(&img(w, h, |x, y| if ad(x, y) { 255 - text(x, y) } else { text(x, y) }));
        for fill in [90u8, 235, 255] {
            let flat = png(&img(w, h, |x, y| if ad(x, y) { fill } else { text(x, y) }));
            let c = masked(&live, Some(&live2), &flat).unwrap();
            assert!(c.excluded > 0.0, "{c:?}");
            assert!(c.masked_bad > MAX_MASKED_BAD, "fill {fill}: {c:?}");
            assert_eq!(passes(&c), Err("changed_area"), "fill {fill}: {c:?}");
        }
        // 첫 기준의 순간을 담은 복사본은 그대로 통과한다
        let c = masked(&live, Some(&live2), &live).unwrap();
        assert!(passes(&c).is_ok() && c.masked_bad == 0.0, "{c:?}");
    }

    /// 바뀐 곳이 무늬 없는 회색 패널이면(두 기준에서 170·180) 흰 빈칸을 담은 복사본의 칸 SSIM이 높게 나온다(밝기 항만 0.9 남짓):
    /// 밝기도 맞아야 하므로 떨어진다. 패널이 두 기준 사이 어느 밝기(175)이거나 한쪽과 같으면 통과한다.
    #[test]
    fn a_blank_copy_of_a_flat_gray_panel_that_changed_fails() {
        let (w, h) = (640u32, 480u32);
        let panel = |x: u32, y: u32| (64..192).contains(&x) && (64..160).contains(&y);
        let shot = |fill: u8| png(&img(w, h, |x, y| if panel(x, y) { fill } else { text(x, y) }));
        let (live, live2) = (shot(170), shot(180));
        let c = masked(&live, Some(&live2), &shot(255)).unwrap();
        assert!(c.excluded > 0.0 && c.excluded <= MAX_DYNAMIC, "{c:?}");
        assert!(c.masked_bad > MAX_MASKED_BAD, "{c:?}");
        assert_eq!(passes(&c), Err("changed_area"), "{c:?}");
        for fill in [170u8, 175, 180] {
            let c = masked(&live, Some(&live2), &shot(fill)).unwrap();
            assert!(passes(&c).is_ok() && c.masked_bad == 0.0, "fill {fill}: {c:?}");
        }
        // 크게 움직이는 것(색이 단계로 도는 띠, 회색조 50·87·136·172)은 복사본이 두 기준 어느 쪽과도 다른 세 번째 순간이어도 통과한다:
        // 두 기준 사이에 바뀐 폭이 커서 그만큼 넓게 받는다
        for (a, b, copy) in [(172u8, 136u8, 50u8), (87, 50, 172), (136, 50, 172), (50, 136, 87)] {
            let c = masked(&shot(a), Some(&shot(b)), &shot(copy)).unwrap();
            assert!(passes(&c).is_ok() && c.masked_bad == 0.0, "{a}/{b} copy {copy}: {c:?}");
        }
    }

    /// 바뀐 면적이 상한을 넘으면(화면 대부분이 움직인다, 스크롤했다) 아무것도 빼지 않는다: 복사본이 뺀 곳 뒤에 숨어 통과하지 못한다. 크기가 다르거나 깨진 두 번째 화면도 빼지 않는다.
    #[test]
    fn too_much_change_or_an_unusable_second_shot_excludes_nothing() {
        let (w, h) = (320u32, 240u32);
        let live = png(&img(w, h, text));
        let copy = png(&img(w, h, |x, y| if x < 160 { 235 } else { text(x, y) }));
        let moved = png(&img(w, h, |x, y| text(x + 3, y)));
        let c = masked(&live, Some(&moved), &copy).unwrap();
        assert!(c.dynamic > MAX_DYNAMIC && c.excluded == 0.0, "{c:?}");
        assert!(passes(&c).is_err());
        for bad in [png(&img(w, h + 1, text)), b"not a png".to_vec()] {
            let c = masked(&live, Some(&bad), &copy).unwrap();
            assert_eq!((c.excluded, c.dynamic), (0.0, 0.0));
        }
    }

    #[test]
    fn different_sizes_and_garbage_are_unfit_not_stretched() {
        let a = png(&img(100, 100, text));
        let b = png(&img(100, 101, text));
        assert!(matches!(compare_same(&a, &b), Err(Unfit::Size { .. })));
        assert_eq!(compare_same(&a, b"not a png"), Err(Unfit::Decode));
    }
}
