//! 동결 중(탭이 아직 살아 있는 동안)에 HTML 복사본의 재료를 모은다. 네트워크로 새로 받는 것은 없다.
//!
//! 순서: ① 격리 세계에서 살아 있는 DOM 직렬화(`js::HYBRID_CAPTURE`: 한 번의 동기 호출로 임시 표지를 달고 떼기까지) → 일찍 걸러낼 수 있는 페이지(노드 수·캔버스·프레임)는 여기서 판정한다
//! ② 기준 화면(PNG)을 뷰포트와 전체 페이지(높이 한도까지)로 찍는다 → ③ 타일을 모두 찍은 **뒤에** MHTML(하위 자원의 출처) → ④ MHTML에 없는 글꼴·포스터는 개발자 도구의 자원 캐시에서만(`Page.getResourceContent`).
//! 캡처 때문에 이미지 복사본의 동결이 오래 걸리지 않게, 이 모든 일은 **하나의 마감**(`CAPTURE_DEADLINE`, 동결에 제한 시간이 있으면 그 남은 시간까지 줄인다) 아래에서 돈다:
//! 호출마다 주는 시간은 남은 시간에서 나오고(`left`), 캐시 자원 읽기는 시도 횟수에도 상한이 있으며, 마감이 지나면 이 일만 접고(`capture_deadline` 판정) 이미지 복사본의 동결은 이어 간다.
//! 에이전트가 탭을 쓰겠다고 하면(`must_yield`) 그 자리에서 그만둔다.
use super::compare;
use super::mhtml::Part;
use super::patch;
use super::{CAPTURE_DEADLINE, Env, FULL_CAP_H, Fallback, MAX_ANIMATED, MAX_ANIM_SCAN_MS,MAX_ATTR_ELEMENTS, MAX_ATTR_MS, MAX_CANVAS_BYTES, MAX_CANVAS_PIXELS, MAX_CSSOM_CHECK, MAX_CSS_RULES, MAX_HTML_BYTES, MAX_MHTML_BYTES, MAX_NODES, MAX_SCRIPT_MS};
use crate::controller::Inner;
use crate::js;
use crate::page;
use base64::Engine;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// 검증 일감 하나가 쥐는 재료.
pub(crate) struct Capture {
    pub env: Env,
    pub html: String,
    /// 문서의 `data-tr-css=n` `<style>`이 쓸 살아 있는 규칙 글(CSS 객체 모델로만 넣은 규칙).
    pub live_css: Vec<String>,
    /// 문서의 `data-tr-an=n` 요소에 덧붙일 애니메이션 표지(`속성:값 !important;`: 시작 시각 또는 스크립트 애니메이션의 지금 값).
    pub anim: Vec<String>,
    /// 끝난 애니메이션을 다 찾지 못했다(`sanitize::Source::anim_cut`).
    pub anim_cut: bool,
    /// 문서의 `attr()` 표지(`data-tr-ar`) 맨 앞에 적은 이번 재료 모으기만의 무작위 값(`sanitize::Source::ar_nonce`).
    pub ar_nonce: String,
    pub base: String,
    pub mhtml: Vec<u8>,
    /// MHTML에 없던 글꼴·포스터 등(캐시에서 얻었다).
    pub extra: Vec<Part>,
    /// 뷰포트 기준 화면(PNG).
    pub ref_view: Vec<u8>,
    /// 전체 페이지(높이 `h` CSS px까지) 기준 화면(PNG). 페이지가 뷰포트보다 길지 않으면 없다.
    pub ref_full: Option<(Vec<u8>, u32)>,
    /// 같은 조건으로 `ref_view`보다 `SECOND_SHOT_GAP` 넘게 뒤에 다시 찍은 뷰포트 화면: 두 화면 사이에 바뀐 곳(돌아가는 광고·시계·영상)을 검증에서 뺀다(`compare::compare_masked`).
    /// 시간이 모자라거나 못 찍었으면 없다(빼지 않고 예전처럼 견준다).
    pub ref_view2: Option<Vec<u8>>,
    /// `ref_full`의 두 번째 화면(같은 높이). 첫 번째를 찍는 데 든 시간의 두 배가 남았을 때만 찍는다.
    pub ref_full2: Option<Vec<u8>>,
    /// 안쪽 상자의 늘 보이는 스크롤 막대 자리(문서 CSS px, `js::HYBRID_SCROLLBAR_STRIPS`)와 그때의 스크롤 위치: 검증이 이 띠만 견주지 않는다.
    pub strips: compare::Strips,
    pub strip_scroll: (f64, f64),
    /// 검증하는 숨은 대상에서 그 상자들이 살아 있던 탭처럼 막대 자리를 남기게 하는 상자마다의 규칙 글(`js::HYBRID_SCROLLBAR_STRIPS`의 `room`, `strip_boxes`와 같은 순서).
    pub strip_room: Vec<String>,
    /// 그 규칙이 묶는 상자들(`[선택자, 폭, 높이, 세로 막대, 가로 막대, 안쪽 여백 넷, box-sizing]`): 규칙을 붙이기 전에 검증 대상에서 저절로 같은 크기·여백인지 본다(`js::HYBRID_SCROLLER_CHECK`).
    pub strip_boxes: Value,
    /// 기준 화면이 P3로 찍혔다(`color-gamut: p3`): 숨은 대상의 화면과 색 공간이 다르면 검증이 바꿔서 견준다(`compare`).
    pub live_p3: bool,
    pub capture_ms: u64,
    /// 살아 있던 문서의 보이는 글 줄 해시(`js::HYBRID_CAPTURE`의 `lines`): 검증이 복사본에만 보이는 글을 찾는다.
    pub lines: Vec<String>,
    /// 동결 때 정의돼 있던 사용자 정의 요소 이름(`sanitize::Source::defined`).
    pub defined: Vec<String>,
    /// 그려진 글이 쓰던 불러온 웹 글꼴 이름(소문자, `sanitize::Source::fonts`).
    pub fonts: Vec<String>,
    /// 기준 화면 밖에서 찍어 본 빈 상자의 바탕(`sanitize::Source::fills`).
    pub fills: Vec<(String, Option<[u8; 3]>)>,
}

/// 재료를 모으지 않고 판정만 남긴다(시간이 모자란 동결 등).
pub(crate) fn capture_skipped(env: Env, reason: &'static str) -> Prepared {
    Prepared::Rejected { env, reason: Fallback::new(reason), capture_ms: 0 }
}

pub(crate) enum Prepared {
    Ready(Box<Capture>),
    /// 일찍 걸러졌다(검증할 필요가 없다): 판정만 남긴다.
    Rejected { env: Env, reason: Fallback, capture_ms: u64 },
}

/// 한 번의 호출에 줄 수 있는 시간의 상한. 실제로 주는 시간은 이것과 마감까지 남은 시간 중 작은 쪽이다.
const EVAL_LIMIT: Duration = Duration::from_millis(1000);
const SHOT_LIMIT: Duration = Duration::from_millis(1500);
const SNAPSHOT_LIMIT: Duration = Duration::from_millis(1500);
/// 두 번째 기준 화면은 첫 번째보다 이만큼 넘게 뒤에 찍는다(MHTML·캐시 읽기가 그 사이를 채우고, 모자라면 기다린다).
const SECOND_SHOT_GAP: Duration = Duration::from_millis(200);
/// 두 번째 기준 화면은 덤이다: 찍고 나서도 마감까지 이만큼은 남아야 시작한다(재료 모으기 전체가 `capture_deadline`에 걸리지 않게).
const SECOND_SHOT_MARGIN: Duration = Duration::from_millis(60);
const RESOURCE_LIMIT: Duration = Duration::from_millis(300);
/// 보이는 글을 한 번 더 읽는 데 줄 시간(`HYBRID_TEXT_LINES`). 넘기면 첫 읽기만 쓴다(검사가 더 엄해질 뿐 숨은 글을 놓치지 않는다).
const TEXT_AGAIN_LIMIT: Duration = Duration::from_millis(300);
/// 스크립트로 고친 스타일시트를 가려내는 데 줄 시간(`HYBRID_SHEET_EDITED`). 뒤의 글꼴·그림 몫은 따로 남긴다.
const SHEET_CHECK_LIMIT: Duration = Duration::from_millis(400);
/// 캐시에서 가져올 자원 하나의 크기·개수·합 한도.
const EXTRA_ONE: usize = 4 * 1024 * 1024;
const EXTRA_COUNT: usize = 48;
const EXTRA_TOTAL: usize = 12 * 1024 * 1024;
/// 캐시 자원을 읽어 보는 횟수의 상한(실패한 시도도 센다): 글꼴·그림이 수백 개인 페이지가 마감까지 시도만 하며 시간을 쓰지 않게 한다.
pub(crate) const RESOURCE_ATTEMPTS: usize = 10;
/// HTTP 캐시에서만 꺼내 보는 글꼴·그림 주소의 수와 시간의 상한.
const CACHE_ONLY_URLS: usize = 64;
const CACHE_ONLY_LIMIT: Duration = Duration::from_millis(1500);
/// 원본 글로 다시 받을 스타일시트의 수 상한(시도 횟수). 문서가 아는 스타일시트를 모으는 스크립트(`js::HYBRID_SHEETS`)의 상한과 같다:
/// 더 적게 두면 뒤에 붙은 스타일시트(GitHub 이슈 화면은 34개 중 32번째인 모듈 CSS가 댓글 상자의 `border: var(…) solid`를 쥔다)가 MHTML의 빈 값으로 남아 테두리가 사라졌다.
/// 바이트 합(`EXTRA_TOTAL`)과 뒤의 글꼴·그림 읽기에 남길 시간(`later_reserve`)이 함께 묶는다.
const MAX_SHEET_READS: usize = 64;
/// 스타일시트 읽기가 끝난 뒤 마감까지 늘 남기는 시간: 남은 일(자원 목록 정리, 판정)이 마감에 걸려 모은 재료 전체가 `capture_deadline`이 되지 않게.
const TAIL_RESERVE: Duration = Duration::from_millis(30);
/// 뒤에서 개발자 도구로 읽을 글꼴·그림 하나에 남기는 시간. 실측(2026-11-30): 같은 호출(`Page.getResourceContent`)이 시험 페이지에서 0.3~4.4ms,
/// GitHub 저장소·README·이슈 화면의 스타일시트 20~34개에서 평균 2.4~3.0ms였다. 큰 그림(`EXTRA_ONE`까지)의 base64 전송을 감안해 그 열 배쯤을 잡는다.
const READ_RESERVE: Duration = Duration::from_millis(25);
/// 뒤의 HTTP 캐시 읽기(`js::HYBRID_CACHE_ONLY`, 페이지 안에서 한 번에 도는 호출 하나)에 남기는 시간. 실측: 글꼴 한두 개에 1.2~2.2ms. 주소 `CACHE_ONLY_URLS`개를 감안해 넉넉히 잡는다.
const CACHE_ONLY_RESERVE: Duration = Duration::from_millis(100);

/// 스타일시트를 다시 읽는 동안 마감까지 남겨 둘 시간: 뒤에서 읽을 글꼴·그림(MHTML에 없는 것, `pending`개)이 있으면 그 읽기에 쓸 시간을 먼저 떼어 둔다
/// (스타일시트가 많은 페이지에서 그림·글꼴이 시간을 잃어 빠지지 않게). 읽을 것이 없으면(GitHub 화면은 그림이 모두 MHTML에 있다) 스타일시트가 마감 직전까지 쓴다.
/// 예전처럼 300ms를 늘 떼어 두면 재료 모으기가 늦게 닿는 페이지(GitHub 저장소 화면은 남은 시간이 280ms쯤이었다)에서 스타일시트를 하나도 다시 읽지 못했다.
fn later_reserve(pending: usize) -> Duration {
    if pending == 0 {
        return TAIL_RESERVE;
    }
    TAIL_RESERVE + READ_RESERVE * pending.min(RESOURCE_ATTEMPTS) as u32 + CACHE_ONLY_RESERVE
}
/// MHTML은 자원을 base64 글로 담으므로 자원 바이트의 합보다 이만큼 부푼다(머리글 포함 어림).
const ARCHIVE_INFLATE: f64 = 1.4;

/// 캔버스가 이만큼(뷰포트 면적 대비) 넘게 화면을 차지하면 캔버스가 주인공인 페이지다(시트·지도·그림판·차트 앱): 정지 그림으로 복사하지 않는다.
const CANVAS_HEAVY_RATIO: f64 = 0.25;
/// 프레임(iframe·객체)이 이만큼 넘게 차지하면 안쪽을 담지 못하는 복사본은 쓸모가 없다.
const FRAME_HEAVY_RATIO: f64 = 0.3;

/// 조각(`patch`)으로도 담지 못하는 (캔버스 면적, 프레임 면적)(CSS px²). 캡처 스크립트의 `stat`(읽지 못한 캔버스 면적 `canvasUnread`, 모든 프레임 면적 `frameArea`)에서
/// 조각을 오릴 수 있는 후보(`cands`: [종류, x, y, w, h, 고정, 그대로, 위에 고정 요소])의 면적을 뺀다(일부만 담기는 것은 담기는 만큼). 후보 수 한도를 넘어 적지 못한 요소는 담지 못하는 쪽에 남는다.
/// `full_h`는 전체 페이지 기준 화면이 담을 문서 높이(찍지 않으면 None).
pub(crate) fn unpatched_areas(stat: &Value, cands: &Value, env: &Env, full_h: Option<u32>) -> (f64, f64) {
    let (mut canvas, mut frame) = (stat["canvasUnread"].as_f64().unwrap_or(0.0), stat["frameArea"].as_f64().unwrap_or(0.0));
    for c in cands.as_array().into_iter().flatten() {
        let n = |i: usize| c[i].as_f64().unwrap_or(0.0);
        let b = patch::PatchBox { vx: n(1), vy: n(2), w: n(3), h: n(4), fixed: c[5] == json!(1), plain: c[6] == json!(1), overlaid: c[7] == json!(1) };
        let Some(p) = patch::plan(&b, env, full_h) else { continue };
        let covered = b.w * b.h * p.coverage;
        match c[0].as_str() {
            Some("c") => canvas -= covered,
            Some("f") => frame -= covered,
            _ => {}
        }
    }
    (canvas.max(0.0), frame.max(0.0))
}

/// 복사본에서 빈 상자로 남을 것(프레임, `blob:` 그림)이 이만큼(CSS px²) 넘게 기준 화면 밖에 있으면 HTML 복사본을 만들지 않는다.
const BLANK_MIN_AREA: f64 = 64.0 * 64.0;

/// 복사본에서 빈 상자가 될 것 가운데 기준 화면(뷰포트, 문서 위쪽 `full_h`까지)이 담지 않아 검증이 보지 못하는 부분이 큰 것의 종류(`frame`·`blob_image`).
/// 프레임은 기준 화면 안이면 오린 조각이 대신하고, 밖이면 빈 상자로 남는다(예전에는 화면 아래의 동영상·지도 프레임이 빈 칸인 채 통과했다).
/// `cands`의 프레임(`f`)과 `blanks`의 `blob:` 그림은 [종류, x, y, w, h, …](뷰포트 기준)이다. 고정 요소는 늘 뷰포트 안이라 담긴다.
/// 돌려주는 것은 그런 상자마다 (종류, 요소의 표지 `data-tr-bk`, [x, y, w, h] 문서 기준 CSS px)다. 표지는 프레임이 `f` + `cands` 안의 번호, `blob:` 그림이 `b` + `blanks` 안의 번호다.
/// 그 자리에 살아 있는 페이지가 실제로 무언가 그렸는지는 `Inner::painted`가 본다.
fn unverified_blanks(cands: &Value, blanks: &Value, env: &Env, full_h: Option<u32>) -> Vec<(&'static str, String, [f64; 4])> {
    let (top, bottom) = (env.scroll_y as f64, (env.scroll_y + env.vh) as f64);
    let fh = full_h.map_or(0.0, f64::from);
    let shown = |a: f64, b: f64| -> f64 {
        let o = |lo: f64, hi: f64| (b.min(hi) - a.max(lo)).max(0.0);
        o(top, bottom) + o(0.0, fh) - o(top.max(0.0), bottom.min(fh))
    };
    let frames = cands.as_array().into_iter().flatten().enumerate().filter(|(_, c)| c[0] == json!("f")).map(|(i, c)| (format!("f{i}"), c));
    let blobs = blanks.as_array().into_iter().flatten().enumerate().map(|(i, c)| (format!("b{i}"), c));
    frames
        .chain(blobs)
        .filter_map(|(key, c)| {
            let n = |i: usize| c[i].as_f64().unwrap_or(0.0);
            let (x, y, w, h) = (n(1) + env.scroll_x as f64, n(2) + top, n(3), n(4));
            (w * (h - shown(y, y + h)) >= BLANK_MIN_AREA).then_some((if c[0] == json!("f") { "frame" } else { "blob_image" }, key, [x, y, w, h]))
        })
        .collect()
}

/// 빈 상자를 견줄 때 상자 둘레로 함께 찍는 폭(CSS px): 상자 안이 둘레(페이지 바탕)와 같은 한 가지 색이면 복사본의 빈 상자와 다르게 보이지 않는다.
const BLANK_RING: f64 = 4.0;
/// 한 가지 색으로 보는 채널 차이의 상한.
const BLANK_TOLERANCE: i16 = 12;
/// 빈 상자를 하나씩 찍어 보는 수의 상한. 더 많으면 보지 않고 HTML 복사본을 만들지 않는다.
const BLANK_SHOTS: usize = 4;

/// 상자와 둘레를 찍은 PNG(둘레 폭 `ring` 화소)에서 상자 안이 한 가지 색이면 복사본의 빈 상자에 칠할 바탕: 그 색이 둘레(페이지 바탕)의 절반 넘는 곳과 같으면
/// `Some(None)`(칠하지 않는다: 빈 상자가 바탕을 비쳐 보인다), 다르면 `Some(Some(그 색))`. 한 가지 색이 아니면(무언가 그렸다) None.
/// 둘레의 한쪽이 옆의 다른 것에 닿아 있어도(바로 위의 상자 등) 나머지 바탕과 같으면 바탕과 같은 색으로 본다.
fn box_fill(png: &[u8], ring: u32) -> Option<Option<[u8; 3]>> {
    let img = image::load_from_memory(png).ok()?.to_rgb8();
    let (w, h) = img.dimensions();
    let inside = |x: u32, y: u32| x >= ring && y >= ring && x + ring < w && y + ring < h;
    let first = img.enumerate_pixels().find(|(x, y, _)| inside(*x, *y)).map(|(_, _, p)| p.0)?;
    let same = |p: &image::Rgb<u8>| p.0.iter().zip(first).all(|(&a, b)| (i16::from(a) - i16::from(b)).abs() <= BLANK_TOLERANCE);
    let (mut around, mut matching) = (0usize, 0usize);
    for (x, y, p) in img.enumerate_pixels() {
        if inside(x, y) {
            if !same(p) {
                return None;
            }
        } else {
            around += 1;
            matching += usize::from(same(p));
        }
    }
    Some((matching * 2 <= around).then_some(first))
}

/// MHTML 글에서 `Content-Location:` 머리글의 주소들(이미 가진 자원).
/// 두 번 읽은 보이는 글의 줄 해시를 합친다: 같은 줄은 두 읽기 가운데 많이 나온 쪽의 수만큼 남는다.
fn union_lines<'a>(mut first: Vec<String>, again: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut have: HashMap<String, usize> = HashMap::new();
    for l in &first {
        *have.entry(l.clone()).or_default() += 1;
    }
    for l in again {
        match have.get_mut(l) {
            Some(n) if *n > 0 => *n -= 1,
            _ => first.push(l.to_string()),
        }
    }
    first
}

fn locations(mhtml: &[u8]) -> HashSet<String> {
    let text = String::from_utf8_lossy(mhtml);
    text.lines().filter_map(|l| l.strip_prefix("Content-Location:").map(|v| v.trim().split('#').next().unwrap_or("").to_string())).collect()
}

/// 화면 가장자리에서 스크롤바가 배치에 차지하는 너비(CSS px). 0이면 배치에 스크롤바 자리가 없다.
pub(crate) const GUTTER_JS: &str = "innerWidth-document.documentElement.clientWidth";

/// 그림을 한 장 찍어(작은 조각이면 된다) 렌더러가 배치를 새로 하게 한다. 보이지 않는 탭과 숨은 대상은 그림을 그리지 않아, `Emulation.setScrollbarsHidden`이 배치에 반영되지 않고
/// 스크롤바 자리가 남은 채 있다(실측: 위키백과·MDN 같은 사이트의 살아 있는 탭도 15px, 숨은 대상은 해커 뉴스도 15px). 전체 페이지 방식(`captureBeyondViewport`)으로 찍어야 반영된다.
pub(crate) fn frame_nudge() -> Value {
    json!({ "format": "jpeg", "quality": 1, "captureBeyondViewport": true, "clip": { "x": 0, "y": 0, "width": 1, "height": 1, "scale": 1 } })
}

/// 기준 화면을 찍는 동안만 살아 있던 탭의 스크롤바를 숨긴다. 버려질 때(끝·일찍 나감·마감에 잘림) 되돌린다.
/// 복사본을 검증하는 숨은 대상은 스크롤바를 숨기고 찍으므로(`verify`), 기준 화면도 같은 조건이어야 스크롤바의 자리와 막대가 내용 차이로 읽히지 않는다.
struct UnhideScrollbars {
    cdp: crate::cdp::Cdp,
    session: String,
}

impl UnhideScrollbars {
    /// `gone`: 동결을 그만둬야 하는가(사용자가 탭으로 왔다, 에이전트가 잡았다). 그러면 배치를 새로 하는 찍기를 더 보내지 않는다.
    async fn hide(inner: &Inner, session: &str, id: &str, gone: &(dyn Fn() -> bool + Sync)) -> UnhideScrollbars {
        let cdp = inner.cdp.clone();
        let gutter = |cdp: crate::cdp::Cdp| async move { tokio::time::timeout(EVAL_LIMIT, page::eval_top(&cdp, session, id, GUTTER_JS)).await.ok().and_then(|r| r.ok()).and_then(|v| v.as_f64()).unwrap_or(0.0) };
        let before = gutter(cdp.clone()).await;
        // 되돌리는 것을 숨기기 전에 만든다: 아래의 어느 기다림에서 바깥 마감에 잘려도(숨기는 명령의 답, 찍기 차례와 조용한 상태, 배치) 버려지며 되돌린다.
        // 숨기는 명령의 답을 기다리다 잘려도 그 명령은 이미 나가 돌 수 있으므로 늘 되돌린다
        let guard = UnhideScrollbars { cdp: cdp.clone(), session: session.to_string() };
        let on = tokio::time::timeout(EVAL_LIMIT, cdp.page(session, "Emulation.setScrollbarsHidden", json!({ "hidden": true }))).await.is_ok_and(|r| r.is_ok());
        if on && before > 0.0 {
            // 스크롤바가 자리를 차지하던 탭이면 그 자리가 사라질 때까지 기다린다(짧게. 안 사라져도 찍는다: 그러면 검증이 정직하게 거절한다).
            // 이 작은 찍기도 뷰포트 밖까지 찍는 것이라 보기 크기를 바꾼다: 다른 찍기처럼 차례와 조용한 상태(`freeze::quiet`)를 거친다
            for _ in 0..4 {
                if gone() {
                    break;
                }
                let _ = inner.capture_screenshot(id, session, frame_nudge(), EVAL_LIMIT).await;
                if gutter(cdp.clone()).await <= 0.0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
        guard
    }
}

impl Drop for UnhideScrollbars {
    fn drop(&mut self) {
        let (cdp, session) = (self.cdp.clone(), self.session.clone());
        tokio::spawn(async move {
            let _ = tokio::time::timeout(EVAL_LIMIT, cdp.page(&session, "Emulation.setScrollbarsHidden", json!({ "hidden": false }))).await;
        });
    }
}

/// `js::HYBRID_SCROLLBAR_STRIPS`의 답에서 띠(문서 CSS px)를 꺼낸다. 수가 아닌 값이 든 띠는 버린다.
fn scrollbar_strips(v: &Value) -> compare::Strips {
    let rects = v["strips"].as_array().into_iter().flatten().filter_map(|r| {
        let a = r.as_array()?;
        let n: Vec<f64> = a.iter().filter_map(Value::as_f64).filter(|x| x.is_finite()).collect();
        (n.len() == 4 && a.len() == 4).then(|| [n[0], n[1], n[2], n[3]])
    });
    compare::Strips { css_w: v["vw"].as_f64().unwrap_or(0.0), rects: rects.collect() }
}

/// 전체 페이지 기준 화면(높이 `h` CSS px)을 찍는 인자. `clip`은 브라우저 확대 배율(`z`)이 곱해진 화면 단위다.
fn full_params(m: &page::Metrics, h: u32, z: f64) -> Value {
    json!({ "format": "png", "captureBeyondViewport": true, "clip": { "x": 0, "y": 0, "width": m.vw as f64 * z, "height": f64::from(h) * z, "scale": 1 } })
}

fn b64(v: &Value) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(v.get("data")?.as_str()?).ok()
}

impl Inner {
    /// 살아 있는 페이지가 상자 `b`(문서 기준 CSS px) 자리에 무언가 그렸는가: 상자와 둘레(`BLANK_RING`)를 함께 찍어 한 가지 색이 아니면 그렸다고 본다(None).
    /// 한 가지 색이면 복사본의 빈 상자가 그 자리를 같게 보이도록 칠할 바탕(`box_fill`). 찍지 못하면 그렸다고 본다(HTML 복사본을 만들지 않는다).
    /// `z`는 브라우저 확대 배율이다(`full_params`).
    async fn painted(&self, id: &str, session: &str, b: [f64; 4], z: f64, limit: Duration) -> Option<Option<[u8; 3]>> {
        let [x, y, w, h] = b;
        let (x0, y0) = ((x - BLANK_RING).max(0.0), (y - BLANK_RING).max(0.0));
        let (cw, ch) = (x + w + BLANK_RING - x0, y + h + BLANK_RING - y0);
        let scale = (256.0 / cw.max(ch)).min(1.0);
        let params = json!({ "format": "png", "captureBeyondViewport": true, "clip": { "x": x0 * z, "y": y0 * z, "width": cw * z, "height": ch * z, "scale": scale } });
        let png = self.capture_screenshot(id, session, params, limit).await.ok().as_ref().and_then(b64)?;
        box_fill(&png, ((x - x0).min(y - y0) * z * scale).floor() as u32)
    }

    /// 이 탭의 HTML 복사본 재료를 모은다. 에이전트가 탭을 잡았거나 할 수 없는 일(스크립트 평가가 안 되는 문서)이면 None이고, 판정을 남길 만한 이유가 있으면 `Rejected`.
    /// `full_h`는 문서 전체 높이(CSS px). 호출하는 쪽이 이미 가드(`guard_skip`)와 같은 주소·같은 문서 확인(`changed_since`)을 따로 한다.
    /// `limit`은 이 일에 줄 수 있는 시간(동결에 제한 시간이 있으면 저장·교체에 남길 시간을 뺀 값). 실제 마감은 `limit`과 `CAPTURE_DEADLINE` 중 작은 쪽이다.
    /// 사용자가 이 탭으로 오면(`came_into_view`, `deep`은 동결과 같다) 뷰포트 밖까지 찍기를 더 보내지 않고 그 자리에서 None으로 그만둔다:
    /// 그 찍기마다 보기 크기가 바뀌고, 끝나야 동결이 페이지의 `resize`를 붙잡던 것(`freeze::quiet`)을 놓는다.
    pub(crate) async fn hybrid_capture(&self, id: &str, session: &str, m: &page::Metrics, full_h: u32, gen0: u64, deep: bool, fetch_missing: bool, limit: Duration) -> Option<Prepared> {
        let t0 = Instant::now();
        let total = limit.min(CAPTURE_DEADLINE);
        let env = Env { vw: m.vw, vh: m.vh, dpr: m.dpr, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: m.x, scroll_y: m.y };
        // 안쪽 일이 어느 지점에서 멈추든(응답을 기다리는 중이든) 마감에 잘려 나간다. 잘려 나간 호출의 뒤늦은 응답은 전송로가 버린다.
        match tokio::time::timeout(total, self.hybrid_capture_within(id, session, m, full_h, gen0, deep, fetch_missing, t0 + total)).await {
            Ok(r) => r,
            Err(_) => Some(Prepared::Rejected { env, reason: Fallback::with("capture_deadline", format!("{} ms", total.as_millis())), capture_ms: t0.elapsed().as_millis() as u64 }),
        }
    }

    async fn hybrid_capture_within(&self, id: &str, session: &str, m: &page::Metrics, full_h: u32, gen0: u64, deep: bool, fetch_missing: bool, deadline: Instant) -> Option<Prepared> {
        let t0 = Instant::now();
        // 동결을 그만둬야 하는가: 에이전트가 탭을 잡았거나 사용자가 탭으로 왔다(이미지 복사본의 타일 찍기와 같은 조건). 뷰포트 밖까지 찍기마다 보내기 직전에 본다
        let gone = || self.must_yield(id, gen0) || self.came_into_view(id, deep);
        let env = Env { vw: m.vw, vh: m.vh, dpr: m.dpr, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: m.x, scroll_y: m.y };
        let reject = |env: Env, reason: Fallback, t0: Instant| Some(Prepared::Rejected { env, reason, capture_ms: t0.elapsed().as_millis() as u64 });
        // 마감까지 남은 시간(호출마다 주는 시간의 상한). 0이면 더 시작하지 않는다.
        let left = || deadline.saturating_duration_since(Instant::now());
        let late = |env: Env, t0: Instant| Some(Prepared::Rejected { env, reason: Fallback::with("capture_deadline", format!("{} ms", t0.elapsed().as_millis())), capture_ms: t0.elapsed().as_millis() as u64 });

        // ⓪ 배치를 기준 화면과 같게: 스크롤바를 숨긴 배치에서 DOM을 읽어야 요소의 자리(조각을 오릴 곳, `patch`)가 기준 화면과 맞는다(스크롤바 자리가 사라지면 가운데 정렬 배치가 옮겨 간다)
        if left().is_zero() {
            return late(env, t0);
        }
        // 브라우저 쪽 확대 배율(Cmd +/-): 전체 페이지 기준 화면의 `clip`은 이 배율이 곱해진 화면 단위로 읽힌다(`freeze::tile_params`). 검증은 복사본 주소의 배율과 견준다
        let env = match tokio::time::timeout(EVAL_LIMIT.min(left()), self.cdp.page(session, "Page.getLayoutMetrics", json!({}))).await {
            Ok(Ok(lm)) => Env { page_zoom: crate::freeze::page_zoom(&lm), ..env },
            _ => return if left().is_zero() { late(env, t0) } else { reject(env, Fallback::with("capture_failed", "layout metrics"), t0) },
        };
        // 기준 화면도 스크롤바 없이 찍는다(복사본을 검증하는 숨은 대상이 스크롤바를 숨기고 찍는 것과 같게). 사용자가 스크롤한 직후의 막대나 배치에 낀 막대 자리가 화면 비교에서 내용 차이로 읽히지 않게 한다.
        // 이 설정은 잠깐만 쓰고(어느 길로 끝나든 `UnhideScrollbars`가 되돌린다) 탭의 다른 것은 건드리지 않는다.
        let _unhide = UnhideScrollbars::hide(self, session, id, &gone).await;
        if gone() {
            return None;
        }

        // ① 살아 있는 DOM
        if left().is_zero() {
            return late(env, t0);
        }
        // 렌더러 쪽 시간 예산도 마감까지 남은 시간을 넘지 않게 한다(호출한 쪽이 300ms만 남겼는데 스크립트가 600ms를 쓰면 기다리는 쪽이 떠난 뒤에도 렌더러가 붙잡힌다)
        let script_ms = MAX_SCRIPT_MS.min(left().as_millis() as u64);
        // `attr()` 표지(`data-tr-ar`) 맨 앞에 적을 이번 재료 모으기만의 무작위 값: 정제기는 이 값으로 시작하는 표지만 믿는다(페이지가 같은 이름의 속성을 미리 달아 두어도)
        let ar_nonce = crate::util::new_id();
        let opts = json!({ "maxNodes": MAX_NODES, "maxCanvasBytes": MAX_CANVAS_BYTES, "maxCanvasPixels": MAX_CANVAS_PIXELS, "maxCssRules": MAX_CSS_RULES, "maxHtmlBytes": MAX_HTML_BYTES, "maxMs": script_ms, "maxCssomCheck": MAX_CSSOM_CHECK, "maxAnimated": MAX_ANIMATED, "maxAnimScanMs": MAX_ANIM_SCAN_MS, "maxPatches": patch::MAX_PATCHES, "maxAttrMs": MAX_ATTR_MS, "maxAttrEls": MAX_ATTR_ELEMENTS, "arNonce": ar_nonce, "fullH": full_h.min(FULL_CAP_H) });
        let raw = match tokio::time::timeout(EVAL_LIMIT.min(left()), page::call_top(&self.cdp, session, id, js::HYBRID_CAPTURE, &[opts])).await {
            Ok(Ok(v)) => v,
            _ => return reject(env, Fallback::new("capture_failed"), t0),
        };
        let Some(doc) = raw.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) else { return reject(env, Fallback::new("capture_failed"), t0) };
        if doc["ok"] != json!(true) {
            let why = doc["why"].as_str().unwrap_or("");
            return match why {
                "too_many_nodes" => reject(env, Fallback::with("too_many_nodes", doc["nodes"].to_string()), t0),
                // 직렬화를 시작하기 전에 결과 글이 한도를 넘을 것으로 어림했다(`data:` 그림·큰 인라인 글)
                "html_budget" => reject(env, Fallback::with("document_too_large", "estimated over the cap before serializing"), t0),
                "script_budget" | "css_budget" => reject(env, Fallback::with("capture_budget", why.to_string()), t0),
                _ => reject(env, Fallback::with("capture_failed", why.chars().take(40).collect::<String>()), t0),
            };
        }
        let env = Env { zoom: doc["zoom"].as_f64().filter(|z| z.is_finite() && *z > 0.0).unwrap_or(1.0), dark: doc["dark"] == json!(true), ..env };
        let h = full_h.min(FULL_CAP_H);
        let html = doc["html"].as_str().unwrap_or("").to_string();
        let strings = |k: &str| -> Vec<String> { doc[k].as_array().into_iter().flatten().map(|v| v.as_str().unwrap_or("").to_string()).collect() };
        // 보이는 글은 바로 뒤에 한 번 더 읽어 두 읽기의 줄을 합친다: 페이지가 읽는 그 순간에만 잠깐 그리지 않던 글(스크롤바를 숨겨 폭이 바뀐 뒤 다시 그리는 중이던 단추 글 등)이
        // 복사본에만 보이는 글로 잡히지 않게. 숨은 글은 어느 읽기에도 들지 않는다
        let mut lines = strings("lines");
        if let Ok(Ok(again)) = tokio::time::timeout(TEXT_AGAIN_LIMIT.min(left()), page::eval_top(&self.cdp, session, id, js::HYBRID_TEXT_LINES)).await {
            lines = union_lines(lines, again.as_array().into_iter().flatten().filter_map(Value::as_str));
        }
        let (live_css, anim) = (strings("css"), strings("anim"));
        let side = live_css.iter().chain(&anim).map(String::len).sum::<usize>();
        if html.len() + side > MAX_HTML_BYTES {
            return reject(env, Fallback::with("document_too_large", format!("{} KiB", (html.len() + side) / 1024)), t0);
        }
        // 안쪽을 담지 못하는 프레임·캔버스는 기준 화면에서 오린 조각이 대신한다(`patch`). 조각으로도 담지 못하는 면적(기준 화면 밖, 변형·효과가 걸린 것)이 크면 그런 페이지는 복사본이 쓸모없다:
        // 캔버스가 주인공인 페이지(시트·지도·그림판)와 프레임이 화면을 채우는 페이지를 일찍 거른다
        let stat = &doc["stat"];
        let (canvas_area, frame_area) = unpatched_areas(stat, &doc["cands"], &env, (i64::from(h) > m.vh).then_some(h));
        let view_area = (m.vw.max(1) * m.vh.max(1)) as f64;
        if canvas_area > CANVAS_HEAVY_RATIO * view_area {
            return reject(env, Fallback::with("canvas_heavy", format!("{} canvases", stat["canvases"])), t0);
        }
        if frame_area > FRAME_HEAVY_RATIO * view_area {
            return reject(env, Fallback::with("frame_heavy", format!("{} frames", stat["frames"])), t0);
        }
        // 기준 화면 밖에서 빈 상자가 될 것은 살아 있는 페이지가 그 자리에 실제로 무언가 그렸을 때만 거른다. 한 가지 색으로만 보였으면(빈 프레임, 흰 문서를 띄운 프레임,
        // 한 가지 색 그림) 복사본의 빈 상자를 그 색으로 칠해(페이지 바탕과 같으면 칠하지 않아) 같게 보인다
        let blanks = unverified_blanks(&doc["cands"], &doc["blanks"], &env, (i64::from(h) > m.vh).then_some(h));
        if let Some((kind, _, _)) = blanks.first().filter(|_| blanks.len() > BLANK_SHOTS) {
            return reject(env, Fallback::with("blank_box", *kind), t0);
        }
        // 찍어 본 빈 상자마다 복사본에서 칠할 바탕(요소의 표지 `data-tr-bk`별, `sanitize::Source::fills`). 찍어 보지 않은 상자는 요소 자신의 바탕 그대로다
        let mut fills = Vec::new();
        for (kind, key, b) in blanks {
            if left().is_zero() {
                return late(env, t0);
            }
            if gone() {
                return None;
            }
            match self.painted(id, session, b, env.page_zoom, SHOT_LIMIT.min(left())).await {
                Some(fill) => fills.push((key, fill)),
                None => return reject(env, Fallback::with("blank_box", kind), t0),
            }
        }
        if gone() {
            return None;
        }

        // ② 기준 화면(손실 없는 PNG: 검증이 압축 흔적에 속지 않게)
        if left().is_zero() {
            return late(env, t0);
        }
        let tv = Instant::now();
        let ref_view = match self.capture_screenshot(id, session, json!({ "format": "png" }), SHOT_LIMIT.min(left())).await.ok().as_ref().and_then(b64) {
            Some(b) => b,
            None => return if left().is_zero() { late(env, t0) } else { reject(env, Fallback::new("screenshot_failed"), t0) },
        };
        let shot1 = Instant::now();
        let view_ms = shot1 - tv;
        let mut full_ms = Duration::ZERO;
        // 페이지가 뷰포트보다 길면 전체 페이지 기준 화면이 꼭 있어야 한다. 못 찍었는데 없는 것으로 넘기면 검증이 전체 페이지 비교를 건너뛰어 아래쪽이 어긋난 복사본이 통과한다.
        let ref_full = if i64::from(h) > m.vh {
            if gone() {
                return None;
            }
            if left().is_zero() {
                return late(env, t0);
            }
            let z = env.page_zoom;
            // 같은 크기로 먼저 작게 한 번 찍는다: 뷰포트 밖까지 찍는 동안 문서 뿌리의 크기를 묶어 두면(`freeze::quiet`) 크기를 바꿔도 배치가 그대로라
            // 안쪽 스크롤 상자는 앞서 찍은 타일 자리에 맞춘 그리기 범위를 그대로 써서, 처음 찍는 큰 화면에서는 그 범위 밖 상자의 내용이 비어 나온다
            // (실측: 크롬 155, 높이 4000px 기준 화면에서 가운데 코드 상자 셋이 빈 상자로 찍혀 HTML 복사본이 `missing_block`으로 떨어졌다)
            let mut warm = full_params(m, h, z);
            warm["clip"]["scale"] = json!(0.1);
            let _ = self.capture_screenshot(id, session, warm, SHOT_LIMIT.min(left())).await;
            if gone() {
                return None;
            }
            let t = Instant::now();
            match self.capture_screenshot(id, session, full_params(m, h, z), SHOT_LIMIT.min(left())).await.ok().as_ref().and_then(b64) {
                Some(b) => {
                    full_ms = t.elapsed();
                    Some((b, h))
                }
                None => return if left().is_zero() { late(env, t0) } else { reject(env, Fallback::with("fullpage_reference_failed", format!("{h} px")), t0) },
            }
        } else {
            None
        };
        // 안쪽 상자의 늘 보이는 스크롤 막대 자리: 기준 화면과 같은 상태에서 잰다(검증이 그 띠만 견주지 않는다, `compare::Strips`). 못 재면 띠 없이 견준다
        let (strips, strip_scroll, strip_room, strip_boxes) = match tokio::time::timeout(EVAL_LIMIT.min(left()), page::eval_top(&self.cdp, session, id, js::HYBRID_SCROLLBAR_STRIPS)).await {
            Ok(Ok(v)) => (
                scrollbar_strips(&v),
                (v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0)),
                v["room"].as_array().into_iter().flatten().map(|r| r.as_str().unwrap_or("").to_string()).collect(),
                v.get("boxes").filter(|b| b.is_array()).cloned().unwrap_or_else(|| json!([])),
            ),
            _ => (compare::Strips::default(), (0.0, 0.0), Vec::new(), json!([])),
        };
        // 색 공간 표지(`doc.p3`)는 기준 화면보다 먼저 쟀다. 그 사이에 창이 다른 디스플레이로 옮겨 갔다면 기준 화면은 다른 색 공간으로 찍혔을 수 있으니, 기준 화면 뒤에 다시 재서 달라졌거나 못 쟀으면 HTML 복사본을 포기한다.
        if left().is_zero() {
            return late(env, t0);
        }
        let live_p3 = doc["p3"] == json!(true);
        let after = match tokio::time::timeout(EVAL_LIMIT.min(left()), page::eval_top(&self.cdp, session, id, js::HYBRID_GAMUT)).await {
            Ok(Ok(v)) => v.as_bool(),
            _ => None,
        };
        if after != Some(live_p3) {
            return if left().is_zero() { late(env, t0) } else { reject(env, Fallback::with("gamut_changed", if after.is_none() { "unverified" } else { "display changed during capture" }), t0) };
        }
        if gone() {
            return None;
        }

        // ③ MHTML: 타일과 기준 화면을 모두 찍은 뒤에. 크로미움이 통째로 만들어 보낸 뒤에야 크기를 알 수 있으므로(그 순간 문자열과 파싱 결과가 메모리에 오른다),
        // 만들기 전에 이미 불러온 자원의 크기로 어림해 한도를 넘을 것 같으면 아예 부르지 않는다.
        if left().is_zero() {
            return late(env, t0);
        }
        if let Some(est) = self.estimate_archive_bytes(session, id, EVAL_LIMIT.min(left())).await {
            if est > MAX_MHTML_BYTES as u64 {
                return reject(env, Fallback::with("mhtml_too_large", format!("estimated {} MiB", est / (1024 * 1024))), t0);
            }
        }
        if left().is_zero() {
            return late(env, t0);
        }
        let mut snap = match tokio::time::timeout(SNAPSHOT_LIMIT.min(left()), self.cdp.page(session, "Page.captureSnapshot", json!({ "format": "mhtml" }))).await {
            Ok(Ok(v)) => v,
            _ => return if left().is_zero() { late(env, t0) } else { reject(env, Fallback::new("snapshot_failed"), t0) },
        };
        // 응답 값에서 글을 꺼내(복사하지 않는다) 길이를 본 뒤 바이트로 바꾼다(`into_bytes`도 같은 할당을 쓴다)
        let data = match snap.get_mut("data").map(Value::take) {
            Some(Value::String(s)) => s,
            _ => String::new(),
        };
        if data.is_empty() {
            return reject(env, Fallback::new("snapshot_failed"), t0);
        }
        if data.len() > MAX_MHTML_BYTES {
            return reject(env, Fallback::with("mhtml_too_large", format!("{} MiB", data.len() / (1024 * 1024))), t0);
        }
        let mhtml = data.into_bytes();

        // ④ 캐시에 있는 글꼴·포스터
        let extra = match self.cached_resources(session, id, &m.href, &locations(&mhtml), &strings("sprites"), fetch_missing, deadline).await {
            Some(Ok(extra)) => extra,
            Some(Err(f)) => return reject(env, f, t0),
            None => return late(env, t0),
        };

        // ⑤ 두 번째 기준 화면(덤): 첫 화면과 사이를 두고 같은 조건(스크롤바 숨김, 같은 자리)으로 다시 찍는다. 그 사이에 바뀐 곳은 복사본이 어떤 순간을 담았든 맞출 수 없어 검증에서 뺀다.
        // 마감이 가까우면 찍지 않는다(이 일 때문에 HTML 복사본을 잃지 않는다). 창이 다른 디스플레이로 옮겨 갔다면 두 화면이 통째로 달라 뺄 몫의 상한을 넘으므로 쓰이지 않는다.
        // 이 탭을 찍을 차례(`capture_locks`)를 기다리는 시간도 이 화면의 몫(`b`, 마감 - 여유) 안에 넣는다: 다른 찍기가 차례를 오래 쥐어도 마감 전에 이 화면만 포기하고,
        // 모은 재료는 그대로 낸다(바깥 마감에 잘려 `capture_deadline`이 되지 않는다).
        let (mut ref_view2, mut ref_full2) = (None, None);
        if !gone() {
            let wait = SECOND_SHOT_GAP.saturating_sub(shot1.elapsed());
            if left() > wait + SECOND_SHOT_MARGIN * 2 {
                tokio::time::sleep(wait).await;
                let budget = |need: Duration| left().checked_sub(SECOND_SHOT_MARGIN).filter(|b| *b > need);
                // 차례를 몫 안에서만 기다리고, 차례를 얻었을 때 남은 몫이 같은 화면을 처음 찍은 시간(`need`)보다 많을 때만 보낸다(`capture_screenshot_by`).
                // 보낸 찍기가 몫을 넘기면 이 화면은 버리고 바로 다음으로 가지만, 이 탭의 차례는 크로미움이 그 찍기를 끝낼 때까지 쥐어 둔다(다른 찍기가 겹치지 않게)
                let optional_shot = |params: Value, b: Duration, need: Duration| async move {
                    let deadline = Instant::now() + SHOT_LIMIT.min(b);
                    self.capture_screenshot_by(id, session, params, deadline, need).await.ok().as_ref().and_then(b64)
                };
                if let Some(b) = budget(view_ms) {
                    ref_view2 = optional_shot(json!({ "format": "png" }), b, view_ms).await;
                }
                if ref_view2.is_some() && ref_full.is_some() {
                    if gone() {
                        return None;
                    }
                    if let Some(b) = budget(full_ms * 2) {
                        ref_full2 = optional_shot(full_params(m, h, env.page_zoom), b, full_ms).await;
                    }
                }
            }
        }
        Some(Prepared::Ready(Box::new(Capture {
            env,
            html,
            live_css,
            anim,
            anim_cut: doc["animCut"] == json!(true),
            ar_nonce,
            base: doc["base"].as_str().unwrap_or(&m.href).to_string(),
            mhtml,
            extra,
            ref_view,
            ref_full,
            ref_view2,
            ref_full2,
            strips,
            strip_scroll,
            strip_room,
            strip_boxes,
            live_p3,
            capture_ms: t0.elapsed().as_millis() as u64,
            lines,
            defined: strings("defined"),
            fonts: strings("fonts"),
            fills,
        })))
    }

    /// MHTML에 없는 글꼴·그림(비디오 포스터 등)을 개발자 도구의 자원 캐시(`Page.getResourceContent`)에서 꺼낸다. 캐시에 없으면 없는 것이다: **동결 때 네트워크로 새로 받지 않는다.**
    /// (실측: 이 캐시는 그림은 내주지만 글꼴은 내주지 않는다. 웹 글꼴을 쓰는 페이지는 글꼴이 빠져 검증에서 이미지 복사본으로 남는다. 개발 설정 `hybrid_fetch_resources`를 켜면 못 얻은 것을
    /// 브라우저의 HTTP 캐시를 먼저 쓰는 가져오기(`Network.loadNetworkResource`)로 얻는다. 기본은 끔이다.)
    ///
    /// 마감(`deadline`)과 시도 횟수 상한(`RESOURCE_ATTEMPTS`) 안에서만 읽는다. 호출마다 주는 시간은 `RESOURCE_LIMIT`과 남은 시간 중 작은 쪽이고, 마감이 지나면 None(이 재료는 쓸 수 없다)이다.
    /// 스크립트로 고친 스타일시트를 가려내지 못했으면 `Err`(HTML 복사본을 만들지 않는다).
    /// `sprites`: `<use>`가 가리키는 같은 출처의 바깥 SVG 파일(`js::HYBRID_CAPTURE`의 `sprites`). MHTML에도 자원 트리에도 오르지 않아 HTTP 캐시에서만 꺼낸다.
    async fn cached_resources(&self, session: &str, id: &str, top: &str, have: &HashSet<String>, sprites: &[String], fetch: bool, deadline: Instant) -> Option<Result<Vec<Part>, Fallback>> {
        let left = || deadline.saturating_duration_since(Instant::now());
        if left().is_zero() {
            return None;
        }
        let Ok(Ok(tree)) = tokio::time::timeout(EVAL_LIMIT.min(left()), self.cdp.page(session, "Page.getResourceTree", json!({}))).await else { return if left().is_zero() { None } else { Some(Ok(Vec::new())) } };
        let frame = tree.pointer("/frameTree/frame/id").and_then(Value::as_str).unwrap_or("").to_string();
        let mut out = Vec::new();
        let mut total = 0usize;
        // 스타일시트는 MHTML에 이미 있어도 원본 글로 다시 받는다: 크로미움이 MHTML에 쓰는 스타일시트 글은 CSS 객체 모델에서 다시 쓴 것이라 `var()`가 든 약식 속성(`border: 1px solid var(--c)`)이 빈 값으로 빠진다
        // (위키백과의 그림 상자 테두리, `figure[typeof~="mw:File/Thumb"]`가 그렇게 사라져 배치가 한 칸씩 어긋났다). 읽지 못하면 MHTML의 글이 그대로 쓰인다. 횟수는 글꼴·그림의 상한과 따로 센다.
        // 주소는 문서가 아는 스타일시트(`document.styleSheets`)에서 얻는다: 자원 트리에는 스타일시트가 거의 오르지 않는다(실측).
        let urls: Vec<String> = match tokio::time::timeout(EVAL_LIMIT.min(left()), page::eval_top(&self.cdp, session, id, js::HYBRID_SHEETS)).await {
            Ok(Ok(v)) => v.as_array().into_iter().flatten().filter_map(|u| u.as_str().map(String::from)).collect(),
            _ => Vec::new(),
        };
        // 뒤에서 읽을 글꼴·그림(아래 두 단계가 보는 것과 같은 조건)의 수로 남길 시간을 정한다(`later_reserve`). 앱이 쥐어 둔 글꼴(`FontStore`)도 세어 조금 넉넉하다
        let pending = tree
            .pointer("/frameTree/resources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|r| matches!(r["type"].as_str().unwrap_or(""), "Font" | "Image") && r["url"].as_str().is_some_and(|u| crate::util::is_http(u) && !have.contains(u.split('#').next().unwrap_or(""))))
            .count();
        let reserve = later_reserve(pending);
        let mut sheets = 0usize;
        for url in urls.iter().map(String::as_str) {
            if sheets >= MAX_SHEET_READS || total >= EXTRA_TOTAL || left() <= reserve {
                break;
            }
            if !crate::util::is_http(url) {
                continue;
            }
            sheets += 1;
            let got = tokio::time::timeout(RESOURCE_LIMIT.min(left().saturating_sub(reserve)), self.cdp.page(session, "Page.getResourceContent", json!({ "frameId": frame, "url": url }))).await;
            // 글(문자열)로 오는 것만: 이진으로 온 것은 스타일시트가 아니다
            let body = match got {
                Ok(Ok(v)) if v["base64Encoded"] != json!(true) => v["content"].as_str().unwrap_or("").as_bytes().to_vec(),
                _ => continue,
            };
            if body.is_empty() || body.len() > EXTRA_ONE || total + body.len() > EXTRA_TOTAL {
                continue;
            }
            total += body.len();
            out.push(Part { location: url.to_string(), ctype: "text/css".to_string(), body });
        }
        // 페이지가 스크립트로 고친 스타일시트는 원본 글을 그대로 쓰지 않는다: 원본에는 그 고침이 없어 살아 있는 페이지가 숨긴 것이 복사본에 보였다.
        // 바뀌지 않은 규칙은 원본 글로, 고치거나 넣은 규칙만 살아 있는 글로 쓴 글로 바꾼다(`js::HYBRID_SHEET_EDITED`). 견주는 글의 합은 `MAX_CSSOM_CHECK`까지.
        // 견주기는 따로 짧은 시간(`SHEET_CHECK_LIMIT`)만 쓰고 뒤의 글꼴·그림 몫(`reserve`)은 건드리지 않는다. 견주지 못했으면 HTML 복사본을 만들지 않는다(고침을 모른 채 받아들이지 않는다)
        let mut checked = 0usize;
        let pairs: Vec<Value> = out
            .iter()
            .take_while(|p| {
                checked += p.body.len();
                checked <= MAX_CSSOM_CHECK
            })
            .map(|p| json!([p.location, String::from_utf8_lossy(&p.body)]))
            .collect();
        if !pairs.is_empty() {
            let limit = SHEET_CHECK_LIMIT.min(left().saturating_sub(reserve));
            let Ok(Ok(v)) = tokio::time::timeout(limit, page::call_top(&self.cdp, session, id, js::HYBRID_SHEET_EDITED, &[Value::Array(pairs)])).await else {
                return Some(Err(Fallback::new("sheet_check")));
            };
            for e in v.as_array().into_iter().flatten() {
                let (Some(url), Some(text)) = (e[0].as_str(), e[1].as_str()) else { continue };
                if let Some(p) = out.iter_mut().find(|p| p.location == url) {
                    total = total - p.body.len() + text.len();
                    p.body = text.as_bytes().to_vec();
                }
            }
        }
        // 글꼴·그림의 개수 상한(`EXTRA_COUNT`)은 스타일시트를 빼고 센다(스타일시트가 많은 페이지에서 글꼴이 자리를 잃지 않게)
        let kept_sheets = out.len();
        // 글꼴은 먼저 앱이 페이지를 불러올 때 지나간 응답에서 쥐어 둔 것(`store::FontStore`, 이 탭의 최상위 출처로만 꺼낸다)을 쓴다: 요청도 호출도 없고 다른 출처의 글꼴도 담긴다
        let store = super::store::FontStore::global();
        for r in tree.pointer("/frameTree/resources").and_then(Value::as_array).into_iter().flatten() {
            if out.len() - kept_sheets >= EXTRA_COUNT || total >= EXTRA_TOTAL {
                break;
            }
            let url = r["url"].as_str().unwrap_or("");
            if r["type"].as_str() != Some("Font") || !crate::util::is_http(url) || have.contains(url.split('#').next().unwrap_or("")) || out.iter().any(|p| p.location == url) {
                continue;
            }
            let Some((mime, body)) = store.get(top, url) else { continue };
            if body.len() > EXTRA_ONE || total + body.len() > EXTRA_TOTAL {
                continue;
            }
            total += body.len();
            out.push(Part { location: url.to_string(), ctype: if mime.is_empty() { r["mimeType"].as_str().unwrap_or("").to_string() } else { mime }, body: body.to_vec() });
        }
        let mut attempts = 0usize;
        for r in tree.pointer("/frameTree/resources").and_then(Value::as_array).into_iter().flatten() {
            if out.len() - kept_sheets >= EXTRA_COUNT || total >= EXTRA_TOTAL || attempts >= RESOURCE_ATTEMPTS {
                break;
            }
            let ty = r["type"].as_str().unwrap_or("");
            let url = r["url"].as_str().unwrap_or("");
            if !matches!(ty, "Font" | "Image") || !crate::util::is_http(url) || have.contains(url.split('#').next().unwrap_or("")) || out.iter().any(|p| p.location == url) {
                continue;
            }
            if left().is_zero() {
                return None;
            }
            attempts += 1;
            let got = tokio::time::timeout(RESOURCE_LIMIT.min(left()), self.cdp.page(session, "Page.getResourceContent", json!({ "frameId": frame, "url": url }))).await;
            let body = match got {
                Ok(Ok(v)) if v["base64Encoded"] == json!(true) => base64::engine::general_purpose::STANDARD.decode(v["content"].as_str().unwrap_or("")).unwrap_or_default(),
                Ok(Ok(v)) => v["content"].as_str().unwrap_or("").as_bytes().to_vec(),
                _ if fetch => self.load_cached(session, &frame, url, deadline).await.unwrap_or_default(),
                _ => continue,
            };
            if body.is_empty() || body.len() > EXTRA_ONE || total + body.len() > EXTRA_TOTAL {
                continue;
            }
            total += body.len();
            out.push(Part { location: url.to_string(), ctype: r["mimeType"].as_str().unwrap_or("").to_string(), body });
        }
        // 개발자 도구 캐시가 내주지 않은 같은 출처의 글꼴·그림(실측: 웹 글꼴 파일은 거의 내주지 않는다)은 브라우저의 HTTP 캐시에서만 꺼낸다: 네트워크로 가지 않으므로 동결은 새로 받지 않는다.
        // 읽기 횟수 상한(`RESOURCE_ATTEMPTS`)은 개발자 도구 호출에만 걸리고, 이것은 페이지 안에서 한 번에 돌아 호출 한 번이다.
        if !left().is_zero() && out.len() - kept_sheets < EXTRA_COUNT && total < EXTRA_TOTAL {
            let mut seen: HashSet<String> = out.iter().map(|p| p.location.clone()).collect();
            let mut mimes: HashMap<String, String> = HashMap::new();
            let mut want: Vec<String> = Vec::new();
            for r in tree.pointer("/frameTree/resources").and_then(Value::as_array).into_iter().flatten() {
                let url = r["url"].as_str().unwrap_or("");
                if want.len() >= CACHE_ONLY_URLS || !matches!(r["type"].as_str().unwrap_or(""), "Font" | "Image") || !crate::util::is_http(url) {
                    continue;
                }
                let bare = url.split('#').next().unwrap_or("");
                if have.contains(bare) || !seen.insert(url.to_string()) {
                    continue;
                }
                mimes.insert(url.to_string(), r["mimeType"].as_str().unwrap_or("").to_string());
                want.push(url.to_string());
            }
            for url in sprites {
                if want.len() < CACHE_ONLY_URLS && crate::util::is_http(url) && !have.contains(url.as_str()) && seen.insert(url.clone()) {
                    mimes.insert(url.clone(), "image/svg+xml".to_string());
                    want.push(url.clone());
                }
            }
            if !want.is_empty() {
                let room = (EXTRA_COUNT - (out.len() - kept_sheets)).min(want.len());
                want.truncate(room);
                let args = [json!(want), json!(EXTRA_ONE), json!(EXTRA_TOTAL - total)];
                // 이 캐시 읽기는 페이지가 새 소식을 물은 것이 아니다(`transfers::OwnFetch`)
                let _own = self.own_fetch(id);
                if let Ok(Ok(v)) = tokio::time::timeout(CACHE_ONLY_LIMIT.min(left()), page::call_top(&self.cdp, session, id, js::HYBRID_CACHE_ONLY, &args)).await {
                    for item in v.as_array().into_iter().flatten() {
                        let (Some(url), Some(b64)) = (item[0].as_str(), item[2].as_str()) else { continue };
                        let Ok(body) = base64::engine::general_purpose::STANDARD.decode(b64) else { continue };
                        if body.is_empty() || body.len() > EXTRA_ONE || total + body.len() > EXTRA_TOTAL || out.len() - kept_sheets >= EXTRA_COUNT || !mimes.contains_key(url) {
                            continue;
                        }
                        total += body.len();
                        let ctype = mimes.get(url).filter(|m| !m.is_empty()).cloned().unwrap_or_else(|| item[1].as_str().unwrap_or("").to_string());
                        out.push(Part { location: url.to_string(), ctype, body });
                    }
                }
            }
        }
        // 마감이 지난 채 끝났다면 읽다 만 것이다
        if left().is_zero() { None } else { Some(Ok(out)) }
    }

    /// 이미 불러온 자원의 크기로 MHTML 크기를 어림한다(바이트, base64로 부푼 뒤의 크기). 알 수 없으면 None(그냥 진행하고 만들어진 뒤의 크기 검사에 맡긴다).
    async fn estimate_archive_bytes(&self, session: &str, id: &str, limit: Duration) -> Option<u64> {
        let v = tokio::time::timeout(limit, page::call_top(&self.cdp, session, id, js::HYBRID_SIZE_ESTIMATE, &[])).await.ok()?.ok()?;
        let raw = v.as_f64().filter(|n| n.is_finite() && *n >= 0.0)?;
        Some((raw * ARCHIVE_INFLATE) as u64)
    }

    /// 개발 설정 `hybrid_fetch_resources`: 브라우저가 HTTP 캐시를 먼저 쓰며 가져온다(쿠키는 보내지 않는다). 한도(`EXTRA_ONE`)를 넘으면 버린다. 읽기마다 남은 시간(`deadline`)을 넘지 않는다.
    async fn load_cached(&self, session: &str, frame: &str, url: &str, deadline: Instant) -> Option<Vec<u8>> {
        let left = || deadline.saturating_duration_since(Instant::now());
        let r = tokio::time::timeout(
            RESOURCE_LIMIT.min(left()),
            self.cdp.page(session, "Network.loadNetworkResource", json!({ "frameId": frame, "url": url, "options": { "disableCache": false, "includeCredentials": false } })),
        )
        .await
        .ok()?
        .ok()?;
        let res = &r["resource"];
        let handle = res["stream"].as_str()?.to_string();
        let ok = res["success"] == json!(true) && res["httpStatusCode"].as_u64().is_none_or(|c| (200..300).contains(&c));
        let mut out: Vec<u8> = Vec::new();
        let mut complete = false;
        while ok && out.len() <= EXTRA_ONE && !left().is_zero() {
            let Ok(Ok(c)) = tokio::time::timeout(RESOURCE_LIMIT.min(left()), self.cdp.page(session, "IO.read", json!({ "handle": handle, "size": 65536 }))).await else { break };
            let data = c["data"].as_str().unwrap_or("");
            if c["base64Encoded"] == json!(true) {
                out.extend(base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default());
            } else {
                out.extend_from_slice(data.as_bytes());
            }
            if c["eof"] == json!(true) {
                complete = true;
                break;
            }
        }
        let _ = self.cdp.page(session, "IO.close", json!({ "handle": handle })).await;
        (complete && out.len() <= EXTRA_ONE).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_are_read_from_content_location_headers() {
        let m = b"Content-Type: multipart/related\r\n\r\n--B\r\nContent-Location: http://a.test/x.css\r\n\r\nbody\r\n--B\r\nContent-Location: http://a.test/i.png#frag\r\n\r\n--B--";
        let l = locations(m);
        assert!(l.contains("http://a.test/x.css") && l.contains("http://a.test/i.png") && l.len() == 2);
    }

    /// 재료를 읽는 순간에만 그리지 않던 줄(뒤의 읽기에만 있는 `c`)도 살아 있던 글로 친다. 같은 줄은 많이 나온 읽기의 수만큼 남는다.
    #[test]
    fn a_line_seen_in_either_reading_counts_as_live_text() {
        let lines = union_lines(vec!["a".into(), "b".into(), "b".into()], ["b", "c", "c"].into_iter());
        assert_eq!(lines, ["a", "b", "b", "c", "c"]);
    }

    // ---- 가짜 브라우저로 보는 마감·횟수·기준 화면·크기 어림 ----
    use crate::controller::Controller;
    use crate::fakebrowser::{FakeBrowser, Reply};
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// 가짜 페이지의 동작: 자원 읽기를 늦추거나(`slow`, 답이 오지 않는다) 실패시키고(`fail`), 큰 페이지로 어림하게 하고, 전체 페이지 화면 찍기를 실패시킨다.
    #[derive(Default)]
    struct Page {
        slow_resources: AtomicBool,
        fail_resources: AtomicBool,
        estimate_bytes: AtomicUsize,
        fail_full_shot: AtomicBool,
        resource_calls: AtomicUsize,
        snapshot_calls: AtomicUsize,
        /// 재료 모으기 스크립트가 받은 `maxMs`(밀리초).
        max_ms: AtomicUsize,
        /// 기준 화면을 찍은 뒤 다시 잰 `color-gamut: p3`.
        gamut_after: AtomicBool,
        /// 스크립트가 직렬화 전에 `html_budget`으로 접는다.
        html_budget: AtomicBool,
        /// 문서가 스타일시트 하나(`https://a.test/s.css`)를 쓴다고 답하고, 그 원본 글을 내준다.
        has_sheet: AtomicBool,
        /// 페이지가 그 스타일시트를 CSS 객체 모델로 고쳤다고 답한다(`js::HYBRID_SHEET_EDITED`).
        sheet_edited: AtomicBool,
        /// 고친 스타일시트를 가려내는 질문에 답하지 않는다.
        sheet_check_hangs: AtomicBool,
        /// 살아 있는 탭의 스크롤바 자리(px). 배치를 새로 하게 하는 작은 그림을 찍으면 0이 된다.
        gutter: AtomicUsize,
        /// 브라우저의 HTTP 캐시에서만 꺼내는 질문(`only-if-cached`)에 글꼴 하나(`f0.woff2`)를 내준다.
        cache_hit: AtomicBool,
        /// 네트워크로 가져오는 읽기(`Network.loadNetworkResource`)가 온 횟수.
        network_loads: AtomicUsize,
        /// 뷰포트 기준 화면(`clip`·`quality` 없는 찍기)이 온 횟수.
        view_shots: AtomicUsize,
        /// 두 번째부터의 뷰포트 기준 화면에 답하지 않는다(시험이 `complete`로 나중에 답한다).
        pending_view2: AtomicBool,
        /// 자원 트리에 글꼴·그림이 없다(뒤에서 읽을 것이 없는 페이지: GitHub 화면처럼 그림이 모두 MHTML에 있다).
        no_media: AtomicBool,
    }

    async fn start(page: Arc<Page>) -> (FakeBrowser, Controller, String) {
        let (fb, link) = FakeBrowser::new();
        fb.add_page("T1", "https://a.test/", "A");
        let p = page.clone();
        fb.set_hook(move |r| {
            let expr = r.params["expression"].as_str().unwrap_or("");
            match r.method.as_str() {
                "Runtime.evaluate" if expr.contains("getHTML") => {
                    if let Some(n) = expr.rsplit("\"maxMs\":").next().map(|t| t.chars().take_while(char::is_ascii_digit).collect::<String>()).and_then(|t| t.parse::<usize>().ok()) {
                        p.max_ms.store(n, Ordering::SeqCst);
                    }
                    if p.html_budget.load(Ordering::SeqCst) {
                        return Some(Reply::Ok(json!({ "result": { "type": "string", "value": json!({ "ok": false, "why": "html_budget" }).to_string() } })));
                    }
                    let doc = json!({ "ok": true, "base": "https://a.test/", "html": "<!doctype html><html><head></head><body><p>x</p></body></html>", "zoom": 1, "dark": false, "stat": { "canvasArea": 0, "frameArea": 0, "big": 0, "canvases": 0, "frames": 0 } });
                    Some(Reply::Ok(json!({ "result": { "type": "string", "value": doc.to_string() } })))
                }
                // 기준 화면 뒤에 다시 묻는 색역 질문(`getHTML` 스크립트의 `p3`는 위에서 없는 값이라 거짓)
                "Runtime.evaluate" if expr.contains("color-gamut") => Some(Reply::Ok(json!({ "result": { "type": "boolean", "value": p.gamut_after.load(Ordering::SeqCst) } }))),
                "Runtime.evaluate" if expr.contains("replaceSync") && p.sheet_check_hangs.load(Ordering::SeqCst) => Some(Reply::Pending),
                "Runtime.evaluate" if expr.contains("replaceSync") => {
                    let edited = if p.sheet_edited.load(Ordering::SeqCst) && expr.contains("https://a.test/s.css") { json!([["https://a.test/s.css", "a{border:1px solid var(--c,red)}\n.h { display: none; }"]]) } else { json!([]) };
                    Some(Reply::Ok(json!({ "result": { "type": "object", "value": edited } })))
                }
                "Runtime.evaluate" if expr.contains("document.styleSheets") => {
                    let urls: Vec<&str> = if p.has_sheet.load(Ordering::SeqCst) { vec!["https://a.test/s.css"] } else { Vec::new() };
                    Some(Reply::Ok(json!({ "result": { "type": "object", "value": urls } })))
                }
                "Page.getResourceContent" if r.params["url"].as_str().is_some_and(|u| u.ends_with(".css")) => Some(Reply::Ok(json!({ "content": "a{border:1px solid var(--c,red)}", "base64Encoded": false }))),
                "Runtime.evaluate" if expr.contains("only-if-cached") => {
                    let hit = if p.cache_hit.load(Ordering::SeqCst) { json!([["https://a.test/f0.woff2", "font/woff2", "d09GMgAAAAA="]]) } else { json!([]) };
                    Some(Reply::Ok(json!({ "result": { "type": "object", "value": hit } })))
                }
                "Network.loadNetworkResource" => {
                    p.network_loads.fetch_add(1, Ordering::SeqCst);
                    Some(Reply::Err("no network".into()))
                }
                "Runtime.evaluate" if expr.contains("getEntriesByType") => Some(Reply::Ok(json!({ "result": { "type": "number", "value": p.estimate_bytes.load(Ordering::SeqCst) } }))),
                "Runtime.evaluate" if expr.contains("clientWidth") => Some(Reply::Ok(json!({ "result": { "type": "number", "value": p.gutter.load(Ordering::SeqCst) } }))),
                "Page.captureScreenshot" => {
                    if r.params.get("quality").is_some() {
                        p.gutter.store(0, Ordering::SeqCst);
                        return Some(Reply::Ok(json!({ "data": "AAAA" })));
                    }
                    if r.params.get("clip").is_some() && p.fail_full_shot.load(Ordering::SeqCst) {
                        return Some(Reply::Err("capture failed".into()));
                    }
                    if r.params.get("clip").is_none() && p.view_shots.fetch_add(1, Ordering::SeqCst) >= 1 && p.pending_view2.load(Ordering::SeqCst) {
                        return Some(Reply::Pending);
                    }
                    Some(Reply::Ok(json!({ "data": "AAAA" })))
                }
                "Page.captureSnapshot" => {
                    p.snapshot_calls.fetch_add(1, Ordering::SeqCst);
                    Some(Reply::Ok(json!({ "data": "MIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=B\r\n\r\n--B--\r\n" })))
                }
                "Page.getResourceTree" => {
                    let res: Vec<Value> = (0..if p.no_media.load(Ordering::SeqCst) { 0 } else { 40 }).map(|i| json!({ "url": format!("https://a.test/f{i}.woff2"), "type": "Font", "mimeType": "font/woff2" })).collect();
                    Some(Reply::Ok(json!({ "frameTree": { "frame": { "id": "T1" }, "resources": res } })))
                }
                "Page.getResourceContent" => {
                    p.resource_calls.fetch_add(1, Ordering::SeqCst);
                    if p.slow_resources.load(Ordering::SeqCst) {
                        Some(Reply::Pending)
                    } else if p.fail_resources.load(Ordering::SeqCst) {
                        Some(Reply::Err("No resource with given URL found".into()))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        });
        let data = std::env::temp_dir().join(format!("trcore-capture-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = Settings { data_dir: data, auto: false, grace_ms: 0, tick_ms: 50, dwell_revive_ms: 0, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let mut session = None;
        for _ in 0..200 {
            if let Ok(s) = ctl.0.session_of("T1") {
                session = Some(s);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (fb, ctl, session.expect("the fake tab attached"))
    }

    fn metrics() -> page::Metrics {
        page::Metrics { href: "https://a.test/".into(), x: 0, y: 0, vw: 1000, vh: 800, dpr: 1.0, visible: false, ready: "complete".into(), user_scrolled: false, user_acted: false }
    }

    fn reason(p: &Option<Prepared>) -> String {
        match p {
            Some(Prepared::Rejected { reason, .. }) => reason.reason.to_string(),
            Some(Prepared::Ready(_)) => "ready".into(),
            None => "yielded".into(),
        }
    }

    /// 기준 화면은 스크롤바를 숨기고, 스크롤바 자리가 배치에서 사라진 뒤에 찍는다(숨은 대상의 복사본 화면이 스크롤바를 숨기고 찍히므로). 찍고 나면 탭의 스크롤바를 되돌린다.
    /// 예전에는 스크롤바 자리 15px가 남은 배치로 찍어, 위키백과·MDN처럼 스크롤바가 자리를 차지하는 사이트는 내용이 같아도 오른쪽 열이 어긋나 거절됐다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_reference_screen_is_taken_without_the_scrollbar_gutter_and_the_tab_gets_its_scrollbars_back() {
        let page = Arc::new(Page::default());
        page.gutter.store(15, Ordering::SeqCst);
        let (fb, ctl, session) = start(page.clone()).await;
        assert_eq!(reason(&ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await), "ready");
        assert_eq!(page.gutter.load(Ordering::SeqCst), 0, "the layout was refreshed before the reference screen");
        let hidden = || fb.calls("Emulation.setScrollbarsHidden").iter().map(|r| r.params["hidden"].as_bool()).collect::<Vec<_>>();
        for _ in 0..100 {
            if hidden().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(hidden(), vec![Some(true), Some(false)], "hidden for the shot, restored afterwards");
        let shots = fb.calls("Page.captureScreenshot");
        assert!(shots[0].params.get("quality").is_some() && shots[1].params.get("quality").is_none(), "the small layout-refreshing shot comes before the reference shot");
        ctl.stop();
    }

    /// 스크롤바를 숨긴 뒤 배치를 새로 하는 찍기가 차례를 기다리는 동안 바깥 마감이 재료 모으기를 잘라도 탭의 스크롤바는 되돌아온다.
    /// 예전에는 되돌리는 것을 그 기다림 뒤에 만들어, 잘리면 살아 있는 탭이 스크롤바를 숨긴 채 남았다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_capture_cut_off_while_the_scrollbars_are_hidden_gives_them_back() {
        let page = Arc::new(Page::default());
        page.gutter.store(15, Ordering::SeqCst);
        let (fb, ctl, session) = start(page.clone()).await;
        // 다른 찍기가 이 탭의 차례를 마감 너머까지 쥔다: 배치를 새로 하는 찍기는 차례를 기다리다 잘린다
        let inner = ctl.0.clone();
        let holder = tokio::spawn(async move {
            let _turn = inner.capture_locks.lock("T1").await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let got = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false, Duration::from_millis(300)).await;
        assert_eq!(reason(&got), "capture_deadline");
        assert!(fb.calls("Page.captureScreenshot").is_empty(), "cut off while waiting for the turn");
        let hidden = || fb.calls("Emulation.setScrollbarsHidden").iter().map(|r| r.params["hidden"].as_bool()).collect::<Vec<_>>();
        for _ in 0..100 {
            if hidden().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(hidden(), vec![Some(true), Some(false)], "the live tab got its scrollbars back");
        holder.abort();
        ctl.stop();
    }

    /// 자원 읽기의 답이 오지 않아도 재료 모으기는 마감(1.5초) 안에 끝나고 판정(`capture_deadline`)만 남긴다. 예전에는 호출마다 1.2초씩, 횟수 제한 없이 기다렸다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_resource_path_ends_at_the_hard_deadline_with_a_fallback_reason() {
        let page = Arc::new(Page::default());
        page.slow_resources.store(true, Ordering::SeqCst);
        let (_fb, ctl, session) = start(page.clone()).await;
        let t = Instant::now();
        let got = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await;
        let took = t.elapsed();
        assert_eq!(reason(&got), "capture_deadline");
        assert!(took >= Duration::from_millis(1200) && took < Duration::from_millis(2000), "took {took:?}");
        assert!(page.resource_calls.load(Ordering::SeqCst) <= 6, "per-call time comes from the remaining time: {} calls", page.resource_calls.load(Ordering::SeqCst));
        ctl.stop();
    }

    /// 이미지 복사본 동결에 남은 시간이 적으면 그 안에서 끝낸다(마감은 `limit`으로 더 줄어든다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_capture_never_outlives_the_time_the_image_freeze_can_spare() {
        let page = Arc::new(Page::default());
        page.slow_resources.store(true, Ordering::SeqCst);
        let (_fb, ctl, session) = start(page.clone()).await;
        let t = Instant::now();
        let got = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,Duration::from_millis(400)).await;
        assert_eq!(reason(&got), "capture_deadline");
        assert!(t.elapsed() < Duration::from_millis(900), "took {:?}", t.elapsed());
        ctl.stop();
    }

    /// 두 번째 기준 화면은 덤이다: 첫 화면보다 `SECOND_SHOT_GAP` 넘게 뒤에 찍고, 그만큼 기다릴 시간이 없으면 찍지 않고 재료는 그대로 낸다(`capture_deadline`이 되지 않는다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_second_reference_shot_is_taken_later_and_only_when_time_allows() {
        let page = Arc::new(Page::default());
        let (fb, ctl, session) = start(page.clone()).await;
        let t = Instant::now();
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => assert!(c.ref_view2.is_some() && c.ref_full2.is_none(), "view only: the page fits"),
            other => panic!("{}", reason(&other)),
        }
        assert!(t.elapsed() >= SECOND_SHOT_GAP, "waited for the gap: {:?}", t.elapsed());
        let refs = || fb.calls("Page.captureScreenshot").into_iter().filter(|r| r.params.get("quality").is_none()).count();
        assert_eq!(refs(), 2);
        // 남은 시간이 기다릴 만큼 되지 않는다: 두 번째 화면 없이 낸다
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,Duration::from_millis(250)).await {
            Some(Prepared::Ready(c)) => assert!(c.ref_view2.is_none()),
            other => panic!("{}", reason(&other)),
        }
        assert_eq!(refs(), 3);
        ctl.stop();
    }

    /// 두 번째 기준 화면이 이 탭을 찍을 차례를 기다리는 시간도 그 화면의 몫 안이다: 다른 찍기가 차례를 마감 너머까지 쥐어도 두 번째 화면만 포기하고 모은 재료는 낸다
    /// (예전에는 차례를 기다리는 동안 바깥 마감에 잘려 다 모은 재료를 `capture_deadline`으로 버렸다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_shot_stuck_behind_another_capture_never_discards_the_material() {
        let page = Arc::new(Page::default());
        let (_fb, ctl, session) = start(page.clone()).await;
        // 재료를 다 모은 뒤(MHTML을 찍은 뒤) 다른 찍기가 이 탭의 차례를 오래 쥔다
        let (inner, p) = (ctl.0.clone(), page.clone());
        let holder = tokio::spawn(async move {
            while p.snapshot_calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let _turn = inner.capture_locks.lock("T1").await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let t = Instant::now();
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => assert!(c.ref_view2.is_none() && c.ref_full2.is_none(), "the optional shot gave up"),
            other => panic!("the collected material was discarded: {}", reason(&other)),
        }
        assert!(t.elapsed() < CAPTURE_DEADLINE, "took {:?}", t.elapsed());
        holder.abort();
        ctl.stop();
    }

    /// 보낸 두 번째 기준 화면이 몫 안에 끝나지 않으면 그 화면만 버리고 재료는 바로 내지만, 이 탭의 차례는 크로미움이 그 찍기를 실제로 끝낼 때까지 쥐어 둔다:
    /// 그 사이에 다른 찍기(앱을 떠난 동안의 화면 비교 등)가 겹치지 않는다. 답이 오면 놓는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_timed_out_optional_shot_keeps_the_tab_turn_until_chromium_finishes_it() {
        let page = Arc::new(Page::default());
        page.pending_view2.store(true, Ordering::SeqCst);
        let (fb, ctl, session) = start(page.clone()).await;
        let t = Instant::now();
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => assert!(c.ref_view2.is_none(), "the unanswered shot is given up"),
            other => panic!("the collected material was discarded: {}", reason(&other)),
        }
        assert!(t.elapsed() < CAPTURE_DEADLINE, "took {:?}", t.elapsed());
        let views = || fb.calls("Page.captureScreenshot").into_iter().filter(|r| r.params.get("quality").is_none() && r.params.get("clip").is_none()).collect::<Vec<_>>();
        let sent = views();
        assert_eq!(sent.len(), 2, "the second shot was sent");
        assert!(ctl.0.capture_locks.try_lock("T1").is_none(), "the turn is still held while Chromium is capturing");
        fb.complete(sent[1].id, Reply::Ok(json!({ "data": "AAAA" })));
        let free = async {
            loop {
                if ctl.0.capture_locks.try_lock("T1").is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(2), free).await.expect("released once the command finished");
        ctl.stop();
    }

    /// 덤 화면은 차례를 얻었을 때 남은 시간이 그만한 찍기에 드는 시간보다 적으면 보내지 않는다(보내 놓고 버리지 않는다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_optional_shot_is_not_sent_without_enough_time_left_after_the_turn() {
        let page = Arc::new(Page::default());
        let (fb, ctl, session) = start(page.clone()).await;
        let shots = || fb.calls("Page.captureScreenshot").len();
        let before = shots();
        let deadline = Instant::now() + Duration::from_millis(200);
        let inner = ctl.0.clone();
        let holder = tokio::spawn(async move {
            let _turn = inner.capture_locks.lock("T1").await;
            tokio::time::sleep(Duration::from_millis(170)).await;
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        let r = ctl.0.capture_screenshot_by("T1", &session, json!({ "format": "png" }), deadline, Duration::from_millis(100)).await;
        assert!(matches!(r, Err(crate::error::Error::Timeout(_))), "{r:?}");
        assert_eq!(shots(), before, "nothing was sent");
        holder.await.unwrap();
        // 시간이 넉넉하면 보낸다
        let r = ctl.0.capture_screenshot_by("T1", &session, json!({ "format": "png" }), Instant::now() + Duration::from_secs(1), Duration::from_millis(100)).await;
        assert!(r.is_ok() && shots() == before + 1, "{r:?}");
        ctl.stop();
    }

    /// 스크립트가 직렬화 전에 크기를 어림해 접으면(`html_budget`) 판정은 `document_too_large`이고 기준 화면·MHTML은 건드리지 않는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pre_serialization_size_give_up_is_a_document_too_large_verdict() {
        let page = Arc::new(Page::default());
        page.html_budget.store(true, Ordering::SeqCst);
        let (_fb, ctl, session) = start(page.clone()).await;
        let got = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await;
        assert_eq!(reason(&got), "document_too_large");
        assert_eq!(page.snapshot_calls.load(Ordering::SeqCst), 0);
        ctl.stop();
    }

    /// 기준 화면을 찍는 사이 창이 다른 디스플레이로 옮겨 가 색역이 달라졌으면 HTML 복사본을 포기한다(MHTML도 만들지 않는다). 같으면 평소처럼 진행한다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_display_change_between_the_reading_and_the_reference_screenshot_drops_the_html_copy() {
        let page = Arc::new(Page::default());
        let (_fb, ctl, session) = start(page.clone()).await;
        assert_eq!(reason(&ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await), "ready");
        page.gamut_after.store(true, Ordering::SeqCst);
        let before = page.snapshot_calls.load(Ordering::SeqCst);
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Rejected { reason, .. }) => assert_eq!(reason.reason, "gamut_changed"),
            other => panic!("expected gamut_changed, got {}", reason(&other)),
        }
        assert_eq!(page.snapshot_calls.load(Ordering::SeqCst), before, "no snapshot after the display changed");
        ctl.stop();
    }

    /// 렌더러 쪽 시간 예산은 고정 600ms가 아니라 이 일에 남은 시간 안이다(호출한 쪽이 300ms만 줬으면 스크립트도 300ms를 넘기지 않는다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_script_budget_never_exceeds_the_time_the_caller_has_left() {
        let page = Arc::new(Page::default());
        let (_fb, ctl, session) = start(page.clone()).await;
        let _ = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,Duration::from_millis(300)).await;
        let n = page.max_ms.load(Ordering::SeqCst);
        assert!(n > 0 && n <= 300, "the script was given {n} ms with 300 ms left");
        let _ = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await;
        assert_eq!(page.max_ms.load(Ordering::SeqCst), MAX_SCRIPT_MS as usize, "with plenty of time the usual budget applies");
        ctl.stop();
    }

    /// 문서의 스타일시트는 MHTML의 다시 쓴 글이 아니라 원본 글로 받는다(`var()`가 든 약식 속성이 빈 값으로 빠지지 않게). 스타일시트가 없으면 읽지 않는다.
    /// 페이지가 스크립트로 고친 스타일시트는 고친 글로 바꾸고, 고쳤는지 가려내지 못하면 HTML 복사본을 만들지 않는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_documents_stylesheets_are_read_as_their_original_text() {
        let page = Arc::new(Page::default());
        let (_fb, ctl, session) = start(page.clone()).await;
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => assert!(c.extra.iter().all(|p| !p.ctype.contains("css")), "no sheet, nothing read"),
            other => panic!("{}", reason(&other)),
        }
        page.has_sheet.store(true, Ordering::SeqCst);
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => {
                let s = c.extra.iter().find(|p| p.location == "https://a.test/s.css").expect("the sheet was read");
                assert_eq!((s.ctype.as_str(), String::from_utf8_lossy(&s.body).contains("var(--c,red)")), ("text/css", true));
            }
            other => panic!("{}", reason(&other)),
        }
        // 페이지가 스크립트로 고친 스타일시트는 고친 글(바뀌지 않은 규칙은 원본 글, 고친 규칙만 살아 있는 글)로 바꾼다
        page.sheet_edited.store(true, Ordering::SeqCst);
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => {
                let s = c.extra.iter().find(|p| p.location == "https://a.test/s.css").expect("the edited sheet is kept");
                let body = String::from_utf8_lossy(&s.body);
                assert!(body.contains("var(--c,red)") && body.contains(".h { display: none; }"), "{body}");
            }
            other => panic!("{}", reason(&other)),
        }
        // 고쳤는지 가려내지 못하면(답이 없다) 원본 글을 쓴 채 받아들이지 않고 HTML 복사본을 만들지 않는다
        page.sheet_check_hangs.store(true, Ordering::SeqCst);
        let got = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await;
        assert_eq!(reason(&got), "sheet_check");
        ctl.stop();
    }

    /// 스타일시트 읽기가 마감까지 남기는 시간은 뒤에서 읽을 글꼴·그림의 수로 정한다(개발자 도구 읽기는 `RESOURCE_ATTEMPTS`번까지만 센다). 읽을 것이 없으면 꼬리만 남긴다.
    #[test]
    fn the_time_kept_for_later_reads_follows_what_is_left_to_read() {
        assert_eq!(later_reserve(0), TAIL_RESERVE);
        assert_eq!(later_reserve(3), TAIL_RESERVE + READ_RESERVE * 3 + CACHE_ONLY_RESERVE);
        assert_eq!(later_reserve(500), later_reserve(RESOURCE_ATTEMPTS));
        assert!(later_reserve(RESOURCE_ATTEMPTS) < CAPTURE_DEADLINE / 3, "most of the deadline stays usable");
    }

    /// 마감이 가까울 때(남은 시간 250ms): 뒤에서 읽을 글꼴·그림이 없으면 스타일시트를 다시 읽고(예전에는 300ms를 늘 떼어 두어 하나도 못 읽었다),
    /// 읽을 것이 있으면 스타일시트보다 그 읽기에 시간을 남겨 HTTP 캐시의 글꼴이 재료에 든다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stylesheets_never_take_the_time_left_for_fonts_and_images() {
        let page = Arc::new(Page::default());
        page.has_sheet.store(true, Ordering::SeqCst);
        page.no_media.store(true, Ordering::SeqCst);
        let (_fb, ctl, session) = start(page.clone()).await;
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,Duration::from_millis(250)).await {
            Some(Prepared::Ready(c)) => assert!(c.extra.iter().any(|p| p.location == "https://a.test/s.css"), "nothing left to read later: the sheet is read"),
            other => panic!("{}", reason(&other)),
        }
        page.no_media.store(false, Ordering::SeqCst);
        page.cache_hit.store(true, Ordering::SeqCst);
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,Duration::from_millis(250)).await {
            Some(Prepared::Ready(c)) => {
                assert!(c.extra.iter().any(|p| p.location == "https://a.test/f0.woff2"), "the font from the HTTP cache keeps its time");
                assert!(c.extra.iter().all(|p| p.location != "https://a.test/s.css"), "the sheet gives way");
            }
            other => panic!("{}", reason(&other)),
        }
        ctl.stop();
    }

    /// 개발자 도구 캐시가 글꼴을 내주지 않아도(실측) 같은 출처의 글꼴은 브라우저의 HTTP 캐시에서만 꺼내 재료에 넣는다. 네트워크 읽기(`loadNetworkResource`)는 한 번도 하지 않는다(기본 설정).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fonts_the_devtools_cache_withholds_are_taken_from_the_http_cache_only() {
        let page = Arc::new(Page::default());
        page.fail_resources.store(true, Ordering::SeqCst);
        page.cache_hit.store(true, Ordering::SeqCst);
        let (_fb, ctl, session) = start(page.clone()).await;
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => {
                let f = c.extra.iter().find(|p| p.location == "https://a.test/f0.woff2").expect("the font came from the HTTP cache");
                assert_eq!((f.ctype.as_str(), f.body.as_slice()), ("font/woff2", b"wOF2\0\0\0\0".as_slice()));
                assert_eq!(c.extra.len(), 1, "only what the cache returned");
            }
            other => panic!("{}", reason(&other)),
        }
        assert_eq!(page.network_loads.load(Ordering::SeqCst), 0, "freezing never goes to the network by default");
        ctl.stop();
    }

    /// 페이지가 불러올 때 쥐어 둔 글꼴(`store::FontStore`)은 개발자 도구·캐시를 부르지 않고 재료에 들어간다. 이 탭의 최상위 출처로 쥔 것만 쓴다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fonts_kept_from_the_page_load_are_used_without_any_read() {
        let page = Arc::new(Page::default());
        page.fail_resources.store(true, Ordering::SeqCst);
        let (_fb, ctl, session) = start(page.clone()).await;
        // 다른 시험과 겹치지 않는 최상위 출처(가짜 자원 트리의 글꼴은 a.test에 있다)
        let m = page::Metrics { href: "https://fontstore.test/article".into(), ..metrics() };
        let store = super::super::store::FontStore::global();
        let font = |tag: u8| super::super::store::test_font(64, tag);
        assert!(store.put("https://fontstore.test/", "https://a.test/f1.woff2", "font/woff2", font(1)));
        assert!(store.put("https://elsewhere.test/", "https://a.test/f2.woff2", "font/woff2", font(2)), "kept for another site");
        match ctl.0.hybrid_capture("T1", &session, &m, 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => {
                let f = c.extra.iter().find(|p| p.location == "https://a.test/f1.woff2").expect("the kept font");
                assert_eq!((f.ctype.as_str(), f.body.as_slice()), ("font/woff2", font(1).as_slice()));
                assert!(!c.extra.iter().any(|p| p.location == "https://a.test/f2.woff2"), "another site's font is never used");
            }
            other => panic!("{}", reason(&other)),
        }
        // 쥔 글꼴은 읽기 시도를 쓰지 않는다: 나머지 후보로 상한까지 시도했다
        assert_eq!(page.resource_calls.load(Ordering::SeqCst), RESOURCE_ATTEMPTS);
        assert_eq!(page.network_loads.load(Ordering::SeqCst), 0);
        ctl.stop();
    }

    /// 자원 읽기가 모두 실패해도 시도 횟수에 상한이 있다(예전에는 후보 48개를 모두 시도했다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failing_resource_reads_are_bounded_in_number() {
        let page = Arc::new(Page::default());
        page.fail_resources.store(true, Ordering::SeqCst);
        let (_fb, ctl, session) = start(page.clone()).await;
        let t = Instant::now();
        let got = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await;
        assert_eq!(reason(&got), "ready");
        assert_eq!(page.resource_calls.load(Ordering::SeqCst), RESOURCE_ATTEMPTS);
        assert!(t.elapsed() < Duration::from_millis(1500), "took {:?}", t.elapsed());
        ctl.stop();
    }

    /// 페이지가 뷰포트보다 긴데 전체 페이지 기준 화면을 못 찍었으면 "뷰포트에 들어간다"가 아니라 실패로 판정한다(검증이 전체 페이지 비교를 건너뛰지 않게).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_full_page_reference_is_a_fallback_not_a_skipped_gate() {
        let page = Arc::new(Page::default());
        let (_fb, ctl, session) = start(page.clone()).await;
        // 뷰포트에 들어가는 페이지(높이 600 <= 800): 전체 기준 화면은 필요 없다
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => assert!(c.ref_full.is_none()),
            other => panic!("fits in the viewport: {}", reason(&other)),
        }
        // 긴 페이지(3000): 찍으면 기준 화면이 있다
        match ctl.0.hybrid_capture("T1", &session, &metrics(), 3000, 0, false, false,CAPTURE_DEADLINE).await {
            Some(Prepared::Ready(c)) => {
                assert_eq!(c.ref_full.as_ref().map(|f| f.1), Some(3000));
                // 시간이 넉넉하면 두 번째 기준 화면도 찍는다(바뀐 곳을 검증에서 빼려고)
                assert!(c.ref_view2.is_some() && c.ref_full2.is_some(), "second reference shots");
            }
            other => panic!("tall page: {}", reason(&other)),
        }
        // 긴 페이지인데 전체 화면 찍기가 실패했다
        page.fail_full_shot.store(true, Ordering::SeqCst);
        let got = ctl.0.hybrid_capture("T1", &session, &metrics(), 3000, 0, false, false,CAPTURE_DEADLINE).await;
        assert_eq!(reason(&got), "fullpage_reference_failed");
        // 뷰포트에 들어가는 페이지는 전체 화면을 찍지 않으므로 같은 실패 설정에서도 통과한다
        assert_eq!(reason(&ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await), "ready");
        ctl.stop();
    }

    /// 이미 불러온 자원 크기로 MHTML이 한도를 넘을 것 같으면 `Page.captureSnapshot`을 부르지 않는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_whose_loaded_resources_would_exceed_the_cap_never_asks_for_the_snapshot() {
        let page = Arc::new(Page::default());
        let (_fb, ctl, session) = start(page.clone()).await;
        page.estimate_bytes.store(40 * 1024 * 1024, Ordering::SeqCst);
        let got = ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await;
        assert_eq!(reason(&got), "mhtml_too_large");
        assert_eq!(page.snapshot_calls.load(Ordering::SeqCst), 0, "no giant transient allocation");
        // 작으면 평소처럼 진행한다
        page.estimate_bytes.store(5 * 1024 * 1024, Ordering::SeqCst);
        assert_eq!(reason(&ctl.0.hybrid_capture("T1", &session, &metrics(), 600, 0, false, false,CAPTURE_DEADLINE).await), "ready");
        assert_eq!(page.snapshot_calls.load(Ordering::SeqCst), 1);
        ctl.stop();
    }
}
