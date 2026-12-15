//! 동결 주소: `<base><id>?u=<원래 주소>`. 탭을 닫았다가 "닫은 탭 다시 열기"를 해도 원래 주소를 되찾도록 주소에 싣는다.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 주소 조각. `rest`는 id 뒤 경로(`t0`, `ov`, `revive` …), 비어 있으면 동결 화면 자체.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub id: String,
    pub rest: String,
    pub orig: Option<String>,
    /// 복사본 없이 제목과 원래 주소만 보여 주는 자리표시 화면(`lz=1`). 앱을 다시 켤 때 탭을 지연 복원하는 데 쓴다.
    pub lazy: bool,
    /// 자리표시 화면이 보여 줄 제목(`t=`).
    pub title: Option<String>,
    /// 양식 전송(POST)으로 열렸던 문서의 화면(`p=1`): 탭을 열어 보는 것만으로는 되살리지 않고, 사용자가 눌러야 원래 주소를 연다.
    /// 복사본이 없는 자리표시 화면(`lz=1`)에도, 복사본을 보여 주는 화면(`build_post`)에도 붙는다. 복사본이 사라져도 원래 주소를 GET으로 열지 않고 자리표시 화면을 보이려는 표시다.
    pub post: bool,
    /// 양식 전송(POST) 결과의 복사본에 안내를 보인다(`n=1`): 주소를 GET으로 불러 봤더니 오류 응답이어서 복사본으로 돌아온 화면이다.
    pub note: bool,
    /// 이 주소가 확대 단계의 호스트(`zoom_base`)에 있으면 그 단계(퍼센트). 기본 호스트면 None.
    pub zoom: Option<u32>,
}

// ---- 확대한 사이트의 복사본: 확대 단계마다 호스트를 따로 둔다 ----
//
// 크롬의 확대(Cmd +/-)는 호스트별이다(`HostZoomMap`, 프로필 설정 `partition.per_host_zoom_levels`). 복사본이 모두 한 호스트(`tabripple://frozen`)에
// 있으면 110%로 보던 사이트의 복사본도 그 호스트의 배율(보통 100%)로 그려져 작아 보이고, HTML 복사본은 다른 CSS 너비로 다시 배치되어 늘 거절됐다.
// 탭 하나에만 배율을 거는 길(크롬의 탭별 배율 모드, 화면 흉내)은 CEF가 열어 주지 않거나 살아 있는 페이지로 새어 나갈 수 있어 쓰지 않는다.
// 그래서 확대 단계마다 호스트를 하나씩 두고(`tabripple://frozen-z110/` …) 앱이 그 호스트의 배율을 이름의 배율로 맞춘다(`app/src/copy_zoom.rs`).
// 110%로 보던 페이지의 복사본은 110% 호스트에 열려 살아 있던 탭과 같은 CSS 뷰포트·devicePixelRatio로 그려지고, 같은 호스트의 다른 복사본도 모두 110%다.
// 100%도 한 단계다(`frozen-z100`): 크롬 설정의 기본 배율을 110%로 바꿔 둔 사용자는 대부분의 사이트를 110%로 보고 100%는 따로 고른 사이트뿐이라,
// 100%를 기본 호스트(그 호스트는 항목이 없으면 기본 배율을 따른다)에 두면 어느 쪽이 맞는지 정할 수 없다.
// 기본 호스트에는 이 단계가 적히지 않은 복사본(`Meta::zoom`이 없는 예전 복사본, 단계가 아닌 배율)과 자리표시 화면이 열리고, 앱은 그 호스트를 크롬 기본 배율로
// 둔다(예전 버전에서 그 호스트에 남은 확대를 거둔다). 예전 복사본은 그 호스트가 기본 배율을 따를 때 찍혔고 대부분의 사이트도 기본 배율이므로 그 배율이 가장 맞을 법하다.
// 예전 복사본·세션·기록 항목의 주소는 그대로 맞는다.

/// 크롬의 확대 단계(`zoom::kPresetZoomFactors`): (호스트 이름에 쓰는 퍼센트, 배율).
/// Cmd +/-와 크롬 설정의 기본 배율은 이 단계만 오간다. 그 밖의 배율(확장 프로그램이 건 임의 배율)은 기본 호스트에 둔다(예전처럼 이미지 복사본에 남는다).
pub const ZOOM_STEPS: [(u32, f64); 17] = [
    (25, 0.25), (33, 1.0 / 3.0), (50, 0.5), (67, 2.0 / 3.0), (75, 0.75), (80, 0.8), (90, 0.9), (100, 1.0), (110, 1.1),
    (125, 1.25), (150, 1.5), (175, 1.75), (200, 2.0), (250, 2.5), (300, 3.0), (400, 4.0), (500, 5.0),
];

/// 정확히 100%로 맞출 때 `CefBrowserHost::SetZoomLevel`에 주는 확대 수준. CEF 156은 0.0을 받으면 100%가 아니라 크롬 기본 배율로 되돌린다
/// (`CefBrowserHostBase::SetZoomLevel`: `if (zoomLevel == 0.0) zoomLevel = GetDefaultZoomLevel()`). 기본 배율이 110%면 100% 호스트가 110%가 된다.
/// 이 값은 0이 아니라 그 분기를 비켜 가고, 크로미움이 같은 배율로 보는 차이(`blink::ZoomValuesEqual`: 0.001)보다 훨씬 작아 100%로 그려진다
/// (배율 1.2^1e-12는 단정밀도로 정확히 1이다). 기본 배율이 100%면 기본값과 같은 수준이라 프로필에서 그 호스트의 항목이 지워진다.
pub const EXACT_100_LEVEL: f64 = 1e-12;

/// 앱이 확대 단계 호스트에 거는 확대 수준(`CefBrowserHost::SetZoomLevel`의 값). 100%는 `EXACT_100_LEVEL`. 단계가 아니면 None.
pub fn host_level(step: u32) -> Option<f64> {
    zoom_level(step).map(|l| if l == 0.0 { EXACT_100_LEVEL } else { l })
}

/// 살아 있던 탭의 확대 배율(`Page.getLayoutMetrics`의 `cssVisualViewport.zoom`)이 맞는 확대 단계(100%는 100). 단계가 아니면 None(기본 호스트).
/// 배율은 단정밀도로 오가므로(1.1이 1.100000023…) 0.5% 안이면 같은 단계로 본다.
pub fn zoom_step(zoom: f64) -> Option<u32> {
    if !zoom.is_finite() || zoom <= 0.0 {
        return None;
    }
    ZOOM_STEPS.iter().find(|(_, f)| ((zoom - f) / f).abs() < 0.005).map(|(p, _)| *p)
}

/// 확대 단계의 배율. 단계가 아니면 None.
pub fn zoom_factor(step: u32) -> Option<f64> {
    ZOOM_STEPS.iter().find(|(p, _)| *p == step).map(|(_, f)| *f)
}

/// 확대 단계를 크로미움의 확대 수준(`CefBrowserHost::SetZoomLevel`의 값: 배율 = 1.2^수준)으로. 단계가 아니면 None.
pub fn zoom_level(step: u32) -> Option<f64> {
    zoom_factor(step).map(|f| f.ln() / 1.2f64.ln())
}

/// 기본 접두사를 호스트 첫 이름표 앞뒤로 나눈다: `tabripple://frozen/` → (`tabripple://frozen`, `/`), `http://tabripple.invalid/f/` → (`http://tabripple`, `.invalid/f/`).
fn split_base(base: &str) -> Option<(&str, &str)> {
    let host_at = base.find("://")? + 3;
    let host_end = base[host_at..].find('/').map(|i| host_at + i)?;
    let label_end = base[host_at..host_end].find('.').map(|i| host_at + i).unwrap_or(host_end);
    Some((&base[..label_end], &base[label_end..]))
}

/// 확대 단계 `step`의 복사본이 쓰는 접두사: 호스트 첫 이름표 뒤에 `-z<퍼센트>`를 붙인다(`tabripple://frozen-z110/`). None이거나 단계가 아니면 기본 접두사다.
pub fn zoom_base(base: &str, step: Option<u32>) -> String {
    match (step.filter(|s| zoom_factor(*s).is_some()), split_base(base)) {
        (Some(s), Some((head, tail))) => format!("{head}-z{s}{tail}"),
        _ => base.to_string(),
    }
}

/// 기본 접두사와 모든 확대 단계의 접두사(동결 화면을 알아보는 페이지 안 스크립트·요청 가로채기가 쓴다).
pub fn all_bases(base: &str) -> Vec<String> {
    let mut all: Vec<String> = std::iter::once(base.to_string()).chain(ZOOM_STEPS.iter().map(|(s, _)| zoom_base(base, Some(*s)))).collect();
    all.dedup();
    all
}

/// `url`이 동결 화면 주소(기본 호스트나 확대 단계의 호스트)면 (접두사 뒤의 나머지, 확대 단계).
/// 확대 단계 호스트는 정해진 단계(`ZOOM_STEPS`)의 이름만 알아본다(`frozen-z111`·`frozen-zx`는 동결 화면이 아니다).
fn strip<'a>(base: &str, url: &'a str) -> Option<(&'a str, Option<u32>)> {
    if let Some(tail) = url.strip_prefix(base) {
        return Some((tail, None));
    }
    let (head, rest_of_base) = split_base(base)?;
    let after = url.strip_prefix(head)?.strip_prefix("-z")?;
    let digits = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
    let step: u32 = after[..digits].parse().ok().filter(|s| zoom_factor(*s).is_some() && after[..digits] == s.to_string())?;
    Some((after[digits..].strip_prefix(rest_of_base)?, Some(step)))
}

/// 이 동결 화면 주소의 접두사(기본 접두사 또는 그 확대 단계의 접두사). 동결 화면이 아니면 None.
pub fn base_of(base: &str, url: &str) -> Option<String> {
    strip(base, url).map(|(_, step)| zoom_base(base, step))
}

/// 동결 화면 주소를 확대 단계 `step`의 호스트로 옮긴다(나머지는 그대로). 동결 화면이 아니면 그대로 돌려준다.
pub fn at_zoom(base: &str, url: &str, step: Option<u32>) -> String {
    match strip(base, url) {
        Some((tail, _)) => format!("{}{tail}", zoom_base(base, step)),
        None => url.to_string(),
    }
}

/// 동결 화면 주소. 조각(#)은 붙이지 않는다: 복사본이 없어 원래 주소로 리다이렉트될 때 원래 주소에 딸려 가기 때문이다.
pub fn build(base: &str, id: &str, orig: &str) -> String {
    let enc: String = url::form_urlencoded::byte_serialize(orig.as_bytes()).collect();
    format!("{base}{id}?u={enc}")
}

/// 자리표시 화면 주소: 복사본이 없는 탭을 다시 켤 때 쓴다. 제목은 주소가 너무 길어지지 않게 자른다.
pub fn build_lazy(base: &str, id: &str, orig: &str, title: &str) -> String {
    let enc = |s: &str| -> String { url::form_urlencoded::byte_serialize(s.as_bytes()).collect() };
    let title: String = title.chars().take(120).collect();
    format!("{base}{id}?u={}&lz=1&t={}", enc(orig), enc(&title))
}

/// 양식 전송(POST)의 결과였던 탭의 자리표시 화면 주소: 저절로 되살리지 않는다(`Parsed::post`).
pub fn build_lazy_post(base: &str, id: &str, orig: &str, title: &str) -> String {
    format!("{}&p=1", build_lazy(base, id, orig, title))
}

/// 양식 전송(POST) 결과의 복사본을 보여 주는 동결 화면 주소(보관 항목을 다시 열 때). `build`와 같되 POST 표시와 제목이 붙는다:
/// 그 사이 복사본이 없어져도 원래 주소를 GET으로 열지 않고 눌러야 여는 자리표시 화면을 보인다.
pub fn build_post(base: &str, id: &str, orig: &str, title: &str) -> String {
    let title: String = title.chars().take(120).collect();
    let enc: String = url::form_urlencoded::byte_serialize(title.as_bytes()).collect();
    format!("{}&p=1&t={enc}", build(base, id, orig))
}

/// `build_post`에 안내 표시가 붙은 주소: 양식 전송 결과의 주소를 GET으로 불러 봤더니 오류여서 복사본으로 돌아올 때 쓴다.
pub fn build_post_note(base: &str, id: &str, orig: &str, title: &str) -> String {
    format!("{}&n=1", build_post(base, id, orig, title))
}

pub fn resource(base: &str, id: &str, name: &str) -> String {
    format!("{base}{id}/{name}")
}

/// 동결 화면 주소인가(기본 호스트든 확대 단계의 호스트든).
pub fn is_frozen(base: &str, url: &str) -> bool {
    strip(base, url).is_some()
}

pub fn parse(base: &str, url: &str) -> Option<Parsed> {
    let (tail, zoom) = strip(base, url)?;
    let tail = tail.split('#').next().unwrap_or("");
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    let (id, rest) = path.split_once('/').unwrap_or((path, ""));
    if id.is_empty() {
        return None;
    }
    let get = |key: &str| url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
    let orig = get("u").filter(|u| crate::util::is_http(u));
    let lazy = get("lz").as_deref() == Some("1");
    let post = get("p").as_deref() == Some("1");
    let note = get("n").as_deref() == Some("1");
    Some(Parsed { id: id.to_string(), rest: rest.to_string(), orig, lazy, title: get("t").filter(|t| !t.is_empty()), post, note, zoom })
}

// ---- 컨트롤러가 기다리는 이동 ----
//
// 동결은 기록 항목을 바꾸려고 웹 페이지 안(격리 세계)에서 `location.replace(동결 주소)`를 부른다(CDP에는 항목을 바꾸는 이동 명령이 없다).
// 그래서 브라우저가 보기에 이 이동은 그 웹 페이지가 시작한 이동이다. 앱의 요청 검사는 웹이 시작한 `tabripple://` 이동을 모두 막으므로,
// 컨트롤러가 이동 직전에 "이 주소로 가는 이동을 기다린다"고 적어 두고 검사는 적힌 주소만 통과시킨다.
// 적힌 주소는 무작위 128비트 id를 담고 있어 다른 페이지가 미리 알 수 없다. 짧은 시간 뒤 저절로 지워진다.

/// 기다리는 이동이 유효한 시간. 교체 스크립트를 보내고 이동이 시작되기까지는 보통 수 밀리초다.
pub const EXPECT_TTL: Duration = Duration::from_secs(30);

static EXPECTED: Mutex<Vec<(String, Parsed, Instant)>> = Mutex::new(Vec::new());

/// 컨트롤러가 곧 `url`(동결 주소)로 이동시킨다고 적는다.
pub fn expect_navigation(base: &str, url: &str) {
    expect_navigation_at(base, url, Instant::now());
}

fn expect_navigation_at(base: &str, url: &str, now: Instant) {
    let Some(p) = parse(base, url) else { return };
    let mut list = EXPECTED.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|(_, _, at)| now.duration_since(*at) < EXPECT_TTL);
    list.push((base.to_string(), p, now));
}

/// `url`이 컨트롤러가 기다리는 동결 주소인가. 주소는 풀어서(퍼센트 인코딩을 푼 조각으로) 견주므로 크로미움이 주소를 정규화해도 맞는다.
/// 한 번 쓰고 지우지 않는다: 같은 이동에 검사가 두 번 불려도 막히지 않게 하고, 유효 시간이 지나면 지운다.
pub fn navigation_expected(base: &str, url: &str) -> bool {
    navigation_expected_at(base, url, Instant::now())
}

fn navigation_expected_at(base: &str, url: &str, now: Instant) -> bool {
    let Some(p) = parse(base, url) else { return false };
    let mut list = EXPECTED.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|(_, _, at)| now.duration_since(*at) < EXPECT_TTL);
    list.iter().any(|(b, q, _)| b == base && *q == p)
}

// ---- 동결 화면 호스트 사이의 옮기기 ----
//
// 복원이 복사본 문서 안에서 만든 기록 항목(`history::make_in_place`)은 그 복사본의 호스트(확대 단계 호스트일 수 있다)에 있다. 그 항목에 가면
// 컨트롤러가 그 문서 안에서 `location.replace`로 항목의 제 주소(자리표시 화면은 기본 호스트)를 부른다. 이 이동은 한 동결 화면 호스트가 다른 동결 화면 호스트로
// 가는 것이라 앱의 요청 검사가 "우리 화면끼리는 닿지 못한다"로 막는다. 그래서 컨트롤러가 부르기 직전에 (시작하는 호스트, 갈 주소)를 적고,
// 검사는 적힌 짝과 맞는 이동만 한 번 들인다(`admit_move`). 갈 주소는 무작위 128비트 id를 담고 있어 다른 페이지가 미리 알 수 없다.

/// 적어 둔 옮기기가 유효한 시간.
pub const MOVE_TTL: Duration = Duration::from_secs(10);

/// (시작하는 호스트의 출처, 갈 주소의 기본 접두사, 갈 주소, 적은 때).
static MOVES: Mutex<Vec<(String, String, Parsed, Instant)>> = Mutex::new(Vec::new());

/// 주소의 출처(`스킴://호스트`, 소문자). 주소가 아니면 None.
fn origin_of(url: &str) -> Option<String> {
    let at = url.find("://")? + 3;
    let end = url[at..].find(['/', '?', '#']).map(|i| at + i).unwrap_or(url.len());
    (end > at).then(|| url[..end].to_ascii_lowercase())
}

/// 컨트롤러가 동결 화면 `from`(그 문서 안)에서 다른 호스트의 동결 화면 `to`로 옮긴다고 적는다. 둘 다 동결 화면이고 출처가 다를 때만 적는다
/// (같은 출처면 요청 검사가 이미 들인다). 적었으면 true.
pub fn expect_move(base: &str, from: &str, to: &str) -> bool {
    expect_move_at(base, from, to, Instant::now())
}

fn expect_move_at(base: &str, from: &str, to: &str, now: Instant) -> bool {
    let (Some(_), Some(p)) = (parse(base, from), parse(base, to)) else { return false };
    let (Some(from_origin), Some(to_origin)) = (origin_of(from), origin_of(to)) else { return false };
    if from_origin == to_origin {
        return false;
    }
    let mut list = MOVES.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|(_, _, _, at)| now.duration_since(*at) < MOVE_TTL);
    list.push((from_origin, base.to_string(), p, now));
    true
}

/// 동결 화면 출처 `initiator`(`tabripple://frozen-z110`)가 시작한 `url`로의 이동이 컨트롤러가 적어 둔 옮기기인가. 맞으면 그 적힌 것을 지운다(한 번만 들인다).
/// 주소는 풀어서 견주므로 크로미움이 주소를 정규화해도 맞는다. 시작한 쪽이 동결 화면 호스트가 아니면 묻지도 않는다.
pub fn admit_move(base: &str, initiator: &str, url: &str) -> bool {
    admit_move_at(base, initiator, url, Instant::now())
}

fn admit_move_at(base: &str, initiator: &str, url: &str, now: Instant) -> bool {
    let initiator = initiator.trim_end_matches('/').to_ascii_lowercase();
    // 시작한 출처도 동결 화면 호스트여야 한다(기본 호스트나 확대 단계 호스트): 그 출처 뒤에 기본 접두사의 경로를 붙여 알아본다
    let Some(base_origin) = origin_of(base) else { return false };
    if !is_frozen(base, &format!("{initiator}{}", &base[base_origin.len()..])) {
        return false;
    }
    let Some(p) = parse(base, url) else { return false };
    let mut list = MOVES.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|(_, _, _, at)| now.duration_since(*at) < MOVE_TTL);
    match list.iter().position(|(from, b, q, _)| *from == initiator && b == base && *q == p) {
        Some(i) => {
            list.remove(i);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const B: &str = "http://tabripple.invalid/f/";

    #[test]
    fn only_the_expected_frozen_url_passes_and_only_for_a_while() {
        let id = crate::util::new_id();
        let url = build(B, &id, "https://a.com/x?y=1 2&z=한글");
        let t0 = Instant::now();
        assert!(!navigation_expected_at(B, &url, t0));
        expect_navigation_at(B, &url, t0);
        assert!(navigation_expected_at(B, &url, t0));
        // 같은 이동에 두 번 물어도 된다
        assert!(navigation_expected_at(B, &url, t0 + Duration::from_secs(1)));
        // 크로미움식 정규화(공백·한글의 퍼센트 인코딩 차이)는 같은 주소로 본다
        let canon = url.replace('+', "%20");
        assert!(navigation_expected_at(B, &canon, t0));
        // 다른 id, 다른 원래 주소, 자리표시로 바꾼 주소, 하위 경로는 통과하지 못한다
        assert!(!navigation_expected_at(B, &build(B, &crate::util::new_id(), "https://a.com/x?y=1 2&z=한글"), t0));
        assert!(!navigation_expected_at(B, &build(B, &id, "https://evil.com/"), t0));
        assert!(!navigation_expected_at(B, &build_lazy(B, &id, "https://a.com/x?y=1 2&z=한글", "t"), t0));
        assert!(!navigation_expected_at(B, &resource(B, &id, "revive"), t0));
        assert!(!navigation_expected_at("tabripple://frozen/", &url.replace(B, "tabripple://frozen/"), t0));
        // 유효 시간이 지나면 지워진다
        assert!(!navigation_expected_at(B, &url, t0 + EXPECT_TTL + Duration::from_secs(1)));
        assert!(!navigation_expected_at(B, &url, t0));
    }

    /// 동결 화면 호스트 사이의 옮기기는 적어 둔 (시작한 호스트, 갈 주소) 짝만 한 번 들인다. 같은 출처이거나 동결 화면이 아니면 적지도 않는다.
    #[test]
    fn a_move_between_frozen_hosts_passes_once_for_the_registered_pair() {
        for base in [B, "tabripple://frozen/"] {
            let id = crate::util::new_id();
            let z = zoom_base(base, Some(110));
            let from = build_lazy_post(&z, &id, "https://a.com/pay?x=1 2", "결제");
            let to = build_lazy_post(base, &id, "https://a.com/pay?x=1 2", "결제");
            let zo = origin_of(&z).unwrap();
            let t0 = Instant::now();
            assert!(!admit_move_at(base, &zo, &to, t0), "not registered");
            assert!(expect_move_at(base, &from, &to, t0));
            // 다른 시작 호스트(기본 호스트·다른 단계·웹·불투명 출처)나 다른 주소로는 쓰지 못하고, 적힌 것도 남는다
            for other in [origin_of(base).unwrap(), origin_of(&zoom_base(base, Some(125))).unwrap(), "https://a.com".into(), "null".into()] {
                assert!(!admit_move_at(base, &other, &to, t0), "{other}");
            }
            assert!(!admit_move_at(base, &zo, &build_lazy_post(base, &crate::util::new_id(), "https://a.com/pay?x=1 2", "결제"), t0));
            assert!(!admit_move_at(base, &zo, &resource(base, &id, "revive"), t0));
            // 맞는 짝은 한 번만(대소문자·끝의 / 와 주소 정규화는 같게 본다)
            assert!(admit_move_at(base, &format!("{}/", zo.to_uppercase()), &to.replace('+', "%20"), t0 + Duration::from_secs(1)));
            assert!(!admit_move_at(base, &zo, &to, t0), "consumed");
            // 유효 시간이 지나면 들이지 않는다
            assert!(expect_move_at(base, &from, &to, t0));
            assert!(!admit_move_at(base, &zo, &to, t0 + MOVE_TTL + Duration::from_secs(1)));
            // 같은 출처나 동결 화면이 아닌 주소는 적지 않는다
            assert!(!expect_move_at(base, &to, &build(base, &id, "https://a.com/"), t0));
            assert!(!expect_move_at(base, "https://a.com/", &to, t0));
            assert!(!expect_move_at(base, &from, "https://a.com/", t0));
        }
    }

    #[test]
    fn round_trip_keeps_original_url() {
        let o = "https://a.com/p?q=1&r=한글#frag";
        let u = build(B, "abc", o);
        let p = parse(B, &u).unwrap();
        assert_eq!(p, Parsed { id: "abc".into(), rest: "".into(), orig: Some(o.into()), lazy: false, title: None, post: false, note: false, zoom: None });
        assert!(is_frozen(B, &u));
    }

    /// 확대 단계마다 호스트가 하나씩 있다: 110%로 보던 페이지의 복사본은 `-z110` 호스트에 열리고, 그 주소도 동결 화면으로 알아보며 원래 주소·단계를 되찾는다.
    /// 단계가 아닌 이름(`-z111`, `-z0110`, 글자)과 다른 접미사는 동결 화면이 아니다. 100%도 단계다(`-z100`). 단계가 아닌 배율과 단계를 모르는 예전 복사본은 기본 호스트다.
    #[test]
    fn zoom_steps_have_their_own_hosts_and_are_recognized_as_frozen() {
        const F: &str = "tabripple://frozen/";
        assert_eq!(zoom_base(F, Some(110)), "tabripple://frozen-z110/");
        assert_eq!(zoom_base(F, Some(100)), "tabripple://frozen-z100/");
        assert_eq!(zoom_base(B, Some(125)), "http://tabripple-z125.invalid/f/");
        assert_eq!(zoom_base(F, None), F);
        assert_eq!(zoom_base(F, Some(111)), F, "not a chrome zoom step");
        for (zoom, step) in [(1.100000023841858, Some(110)), (1.25, Some(125)), (0.8999999761581421, Some(90)), (1.0 / 3.0, Some(33)), (1.0, Some(100)), (1.0000001, Some(100)), (1.44, None), (0.0, None), (f64::NAN, None)] {
            assert_eq!(zoom_step(zoom), step, "{zoom}");
        }
        assert!((zoom_level(110).unwrap() - 0.5227586).abs() < 1e-6 && (zoom_level(125).unwrap() - 1.2239010).abs() < 1e-6);
        // 앱이 거는 수준: 100%는 0이 아닌 아주 작은 값(CEF는 0.0을 "기본 배율로 되돌리기"로 읽는다), 다른 단계는 그 단계의 수준
        assert_eq!(zoom_level(100), Some(0.0));
        assert_eq!(host_level(100), Some(EXACT_100_LEVEL));
        assert!(EXACT_100_LEVEL != 0.0 && EXACT_100_LEVEL < 0.001 && 1.2f64.powf(EXACT_100_LEVEL) as f32 == 1.0f32);
        assert_eq!(host_level(110), zoom_level(110));
        assert_eq!(host_level(111), None);
        for base in [F, B] {
            let z = zoom_base(base, Some(110));
            let u = build(&z, "abc", "https://a.com/p?q=1");
            assert!(is_frozen(base, &u), "{u}");
            let p = parse(base, &u).unwrap();
            assert_eq!((p.id.as_str(), p.orig.as_deref(), p.zoom), ("abc", Some("https://a.com/p?q=1"), Some(110)));
            assert_eq!(base_of(base, &u).as_deref(), Some(z.as_str()));
            assert_eq!(parse(base, &resource(&z, "abc", "t0")).unwrap().rest, "t0");
            assert_eq!(at_zoom(base, &build(base, "abc", "https://a.com/"), Some(125)), build(&zoom_base(base, Some(125)), "abc", "https://a.com/"));
            assert_eq!(at_zoom(base, &u, None), build(base, "abc", "https://a.com/p?q=1"));
            assert_eq!(parse(base, &build(base, "abc", "https://a.com/")).unwrap().zoom, None);
            assert!(all_bases(base).contains(&z) && all_bases(base).len() == 18);
        }
        for bad in ["tabripple://frozen-z111/abc?u=https%3A%2F%2Fa.com", "tabripple://frozen-z0110/abc", "tabripple://frozen-zx/abc", "tabripple://frozen-z110x/abc", "tabripple://frozen-z/abc", "tabripple://frozenz110/abc", "tabripple://frozen-z110.evil/abc", "https://frozen-z110/abc"] {
            assert!(!is_frozen(F, bad) && parse(F, bad).is_none(), "{bad}");
        }
        // 기다리는 이동은 호스트까지 같아야 통과한다(같은 복사본이라도 다른 단계의 주소는 아니다)
        let id = crate::util::new_id();
        let url = build(&zoom_base(B, Some(110)), &id, "https://a.com/");
        let t0 = Instant::now();
        expect_navigation_at(B, &url, t0);
        assert!(navigation_expected_at(B, &url, t0));
        assert!(!navigation_expected_at(B, &build(B, &id, "https://a.com/"), t0));
        assert!(!navigation_expected_at(B, &build(&zoom_base(B, Some(125)), &id, "https://a.com/"), t0));
    }

    #[test]
    fn parses_resource_paths_and_rejects_foreign_urls() {
        let p = parse(B, &format!("{B}abc/t3")).unwrap();
        assert_eq!((p.id.as_str(), p.rest.as_str(), p.orig), ("abc", "t3", None));
        assert!(parse(B, "https://a.com/").is_none());
        assert!(parse(B, B).is_none());
    }

    #[test]
    fn lazy_urls_carry_title_and_a_capped_title() {
        let u = build_lazy(B, "p1", "https://a.com/?q=1&r=2", "한글 제목 & <b>");
        let p = parse(B, &u).unwrap();
        assert!(p.lazy && p.rest.is_empty());
        assert_eq!((p.orig.as_deref(), p.title.as_deref()), (Some("https://a.com/?q=1&r=2"), Some("한글 제목 & <b>")));
        let long = build_lazy(B, "p2", "https://a.com/", &"가".repeat(500));
        assert_eq!(parse(B, &long).unwrap().title.unwrap().chars().count(), 120);
        assert!(!parse(B, &build(B, "x", "https://a.com/")).unwrap().lazy);
        assert!(!p.post);
        let held = parse(B, &build_lazy_post(B, "p3", "https://a.com/pay", "결과")).unwrap();
        assert!(held.lazy && held.post && held.orig.as_deref() == Some("https://a.com/pay"));
        // 복사본으로 돌아온 화면에만 안내 표시가 붙는다
        let back = parse(B, &build_post_note(B, "p4", "https://a.com/pay", "결과")).unwrap();
        assert!(back.post && back.note && !back.lazy && back.title.as_deref() == Some("결과"));
        assert!(!parse(B, &build_post(B, "p4", "https://a.com/pay", "결과")).unwrap().note);
    }

    #[test]
    fn a_form_result_copy_address_carries_the_post_mark_and_title() {
        let u = build_post(B, "c1", "https://a.com/pay?o=1", "결제 결과");
        let p = parse(B, &u).unwrap();
        assert_eq!((p.id.as_str(), p.lazy, p.post, p.orig.as_deref(), p.title.as_deref()), ("c1", false, true, Some("https://a.com/pay?o=1"), Some("결제 결과")));
        assert!(!parse(B, &build(B, "c1", "https://a.com/pay?o=1")).unwrap().post, "an ordinary copy address has no POST mark");
    }

    #[test]
    fn non_http_original_is_dropped() {
        let u = build(B, "x", "javascript:alert(1)");
        assert_eq!(parse(B, &u).unwrap().orig, None);
    }
}
