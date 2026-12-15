//! 복사본의 HTML 판(하이브리드 복사본): 동결할 때 이미지 복사본과 함께 **정제한 오프라인 HTML 복사본**을 만들고, 숨은 대상에서 열어 살아 있던 화면과 견줘 검증한 뒤 저장한다.
//!
//! 검증을 통과한 복사본은 동결 화면이 HTML 복사본을 읽기 전용으로 연다(`Settings::hybrid_copy_display`, 기본 켬: `site::FrozenSite::hybrid_display`).
//! 통과하지 못했거나 끈 복사본은 이미지 복사본이 그대로 쓰인다. 눌러야 하는 것(단추·입력 칸)을 누르면 되살린 뒤 같은 곳을 이어 주는 일은 이미지 복사본과 같은 길이다(`cover`).
//!
//! 흐름(동결 한 번):
//! 1. `capture`(동결 중, 탭이 살아 있는 동안): 격리 세계에서 살아 있는 DOM을 직렬화하고(그림자 루트·`adoptedStyleSheets`·캔버스·안쪽 스크롤·`currentSrc`를 함께 담는다),
//!    기준 화면(PNG)을 찍고, MHTML(하위 자원의 출처)과 캐시에 있는 글꼴·포스터를 받는다. 네트워크로 새로 받지 않는다.
//! 2. `verify`(동결 뒤, 비동기, 한 번에 하나): 정제(`sanitize`) → 숨은 대상에 정제본을 열어 같은 자리에서 화면을 찍어 비교(`compare`) → 통과하면 저장, 아니면 이유와 함께 이미지 복사본 그대로.
//!
//! 이미지 복사본의 동결·버리기는 한 번도 기다리지 않는다. 검증이 실패하거나 늦으면 이미지 복사본이 그대로 쓰인다.
pub mod compare;
pub mod css;
pub mod dom;
pub mod mhtml;
pub mod package;
pub mod patch;
pub mod sanitize;
pub mod store;

mod capture;
mod verify;

pub(crate) use capture::capture_skipped;
pub use verify::{Outcome, TargetCounts};
pub(crate) use verify::Verifier;

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// 저장하는 포장의 판. 읽는 쪽이 모르는 판이면 이미지 복사본으로 돌아간다.
pub const VERSION: u32 = 1;

/// 문서 트리의 노드 수 한도.
pub const MAX_NODES: usize = 50_000;
/// 그림·글꼴·스타일시트 바이트의 합 한도(24MiB).
pub const MAX_RESOURCE_BYTES: usize = 24 * 1024 * 1024;
/// 직렬화한 문서 글의 한도.
pub const MAX_HTML_BYTES: usize = 12 * 1024 * 1024;
/// MHTML 크기 한도. 크로미움이 만들어 보낸 뒤에 받아 보는 한도라(`transport`는 한 메시지를 끝까지 받는다) 메모리에 오른 뒤의 거절이지만, 이 이상은 풀지도 저장하지도 않는다.
pub const MAX_MHTML_BYTES: usize = 48 * 1024 * 1024;
/// 캔버스 하나에서 읽은 그림(data URL)의 한도.
pub const MAX_CANVAS_BYTES: usize = 3 * 1024 * 1024;
/// 한 문서의 캔버스 화소(가로x세로)의 합 한도. 캔버스를 읽는(인코딩) 일은 화소에 비례해 렌더러를 붙잡으므로, 이를 넘으면 읽지 않고 이미지 복사본에 맡긴다.
pub const MAX_CANVAS_PIXELS: u64 = 2_000_000;
/// 한 문서의 스타일 규칙 수 한도(`adoptedStyleSheets`를 글로 옮길 때).
pub const MAX_CSS_RULES: usize = 40_000;
/// `<style>`의 글을 다시 읽어 살아 있는 규칙과 견주는 글 크기의 합 한도(바이트). 다시 읽기는 글 크기에 비례해 렌더러를 붙잡는다. 넘는 `<style>`은 글을 그대로 쓴다(글이 빈 것은 따로 알아본다).
pub const MAX_CSSOM_CHECK: usize = 2 * 1024 * 1024;
/// 애니메이션 표지(시작 시각·지금 값)를 달 대상 요소 수의 한도.
pub const MAX_ANIMATED: usize = 2000;
/// 그려진 요소의 끝난 CSS 애니메이션을 찾는 일(요소마다 계산된 `animation-name`을 읽는다)에 쓰는 시간(밀리초). 넘으면 그만 보고 복사본의 모든 요소에
/// 끝난 것으로 두는 시작 시각을 건다(`sanitize::FREEZE_ALL_CSS`: 다시 돌지 않지만 상태에 따라 새로 붙는 애니메이션도 끝난 모습으로 보인다).
pub const MAX_ANIM_SCAN_MS: u64 = 120;
/// 재료 모으기 스크립트가 렌더러를 붙잡을 수 있는 시간(밀리초). 이를 넘으면 스스로 접는다.
pub const MAX_SCRIPT_MS: u64 = 600;
/// `attr()`가 읽는 속성 값이 실제로 쓰이는 요소를 가리는 일(`data-tr-ar`)에 쓰는 시간(밀리초)과 볼 요소 수. 넘으면 남은 요소는 적지 않는다
/// (그 요소의 값은 남지 않는다: 덜 담는 쪽으로 접고 복사본 전체는 포기하지 않는다).
pub const MAX_ATTR_MS: u64 = 80;
pub const MAX_ATTR_ELEMENTS: usize = 4000;
/// 전체 페이지 비교의 높이 한도(CSS px). 이 아래는 비교하지 않는다.
pub const FULL_CAP_H: u32 = 4000;
/// 검증이 포기하는 시간. 숨은 대상의 이동 하나가 2초 안팎 걸리므로(시제품 실측) 그 위에 여유를 둔 값이다.
pub const VERIFY_DEADLINE: Duration = Duration::from_secs(5);
/// 한 번에 대기시킬 검증 일감의 수(검증은 전역으로 하나씩이라 더 쌓지 않는다. 일감 하나가 PNG 둘과 MHTML을 메모리에 쥔다).
pub const MAX_QUEUE: usize = 2;
/// HTML 복사본 재료를 모으는 일 전체(살아 있는 DOM, 기준 화면, 자원 크기 어림, MHTML, 캐시 자원)의 마감. 넘으면 HTML 복사본만 포기하고(판정 `capture_deadline`) 이미지 복사본의 동결은 그대로 이어 간다.
pub const CAPTURE_DEADLINE: Duration = Duration::from_millis(1500);
/// 이미지 복사본의 동결에 제한 시간이 있을 때, HTML 재료 모으기가 끝난 뒤 저장·교체에 남겨 둘 시간. 이만큼이 남지 않으면 재료 모으기를 시작하지 않는다.
pub const FREEZE_RESERVE: Duration = Duration::from_millis(2500);

/// 동결 때의 환경. 검증기가 같은 조건으로 다시 그리고, 나중에 쓰는 쪽(표시·되살림)이 어긋남을 알아본다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Env {
    pub vw: i64,
    pub vh: i64,
    pub dpr: f64,
    /// 손가락 모아 확대(visual viewport 배율).
    pub zoom: f64,
    /// 브라우저 쪽 확대 배율(Cmd +/-: `Page.getLayoutMetrics`의 `cssVisualViewport.zoom`). `vw`·`vh`·스크롤은 이 배율이 나뉜 CSS 픽셀이고 `dpr`에는 곱해져 있다.
    /// 확대는 사이트(호스트)별이라 복사본(다른 주소)이 같은 배율로 보인다는 보장이 없다: 검증은 복사본 주소의 배율이 이 값과 다르면 통과시키지 않는다. 이 값이 생기기 전의 기록은 1.
    #[serde(default = "one")]
    pub page_zoom: f64,
    /// `prefers-color-scheme: dark`였다.
    pub dark: bool,
    pub scroll_x: i64,
    pub scroll_y: i64,
}

fn one() -> f64 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub ssim_view: f64,
    pub mae_view: f64,
    pub worst_patch_view: f64,
    pub bad_patches_view: f64,
    /// 전체 페이지(높이 한도까지) 비교 결과. 비교하지 못했으면 없다.
    pub full: Option<FullMetrics>,
    /// 뷰포트 비교에서 뺀 면적의 비율(살아 있던 화면을 두 번 찍은 사이에 바뀐 곳, `compare::compare_masked`). 예전 기록에는 없어 0으로 읽는다.
    #[serde(default)]
    pub excluded_view: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FullMetrics {
    pub ssim: f64,
    pub mae: f64,
    pub worst_patch: f64,
    pub bad_patches: f64,
    /// 견준 높이(CSS px).
    pub h: u32,
    /// 뺀 면적의 비율(`Metrics::excluded_view`와 같다).
    #[serde(default)]
    pub excluded: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Timings {
    pub capture_ms: u64,
    pub sanitize_ms: u64,
    pub verify_ms: u64,
}

/// 포장 안 파일 하나의 목록 항목: 읽을 때 길이와 해시를 다시 확인한다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileRef {
    pub id: String,
    pub mime: String,
    pub len: u64,
    pub hash: String,
}

/// 정제 통계(개수뿐이다. 주소나 값은 적지 않는다).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    pub nodes: usize,
    pub dropped_elements: usize,
    pub dropped_attrs: usize,
    pub missing_resources: usize,
    pub canvases: usize,
    pub boxes: usize,
    pub shadow_roots: usize,
    pub scrubbed_values: usize,
    /// 기준 화면에서 오린 조각으로 바꾼 요소 수(`patch`). 이 값이 생기기 전의 기록은 0.
    #[serde(default)]
    pub patched: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub env: Env,
    /// 검증을 통과했고 파일이 모두 있다. 거짓이면 이미지 복사본만 쓴다.
    pub accepted: bool,
    /// 통과하지 못한 이유(짧은 코드). 통과했으면 없다.
    pub reason: Option<String>,
    pub metrics: Option<Metrics>,
    pub timings: Timings,
    /// 문서와 자원(`accepted`일 때만 있다).
    pub doc: Option<FileRef>,
    pub resources: Vec<FileRef>,
    /// 안쪽 스크롤 상자들의 위치(문서 순서).
    pub scrolls: Vec<(i64, i64)>,
    pub counts: Counts,
}

/// 통과하지 못했다는 판정: 짧은 이유 코드와 사람이 읽을 보충(주소·값 없이).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fallback {
    pub reason: &'static str,
    pub detail: Option<String>,
}

impl Fallback {
    pub fn new(reason: &'static str) -> Fallback {
        Fallback { reason, detail: None }
    }

    pub fn with(reason: &'static str, detail: impl Into<String>) -> Fallback {
        Fallback { reason, detail: Some(detail.into()) }
    }
}

/// 한 번의 동결이 끝난 뒤 그 복사본의 HTML 판 상태(색인에 적는다: `store::HybridMeta`).
pub fn state_of(m: &Manifest) -> crate::store::HybridMeta {
    crate::store::HybridMeta { accepted: m.accepted, reason: m.reason.clone(), version: m.version }
}
