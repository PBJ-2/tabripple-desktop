//! DOMSnapshot → 링크 사각형 + 글자 사각형 + 커서 자리(문서 좌표, CSS px) + AI용 본문/링크. 주 문서(documents[0])만 쓴다.
use crate::store::{AiLink, Hot, LinkRect, Layers, PageText, TextRect};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Snapshot {
    documents: Vec<Doc>,
    strings: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Doc {
    #[serde(rename = "baseURL")]
    base_url: i64,
    #[serde(rename = "documentURL")]
    document_url: i64,
    nodes: Nodes,
    layout: Layout,
    #[serde(rename = "textBoxes")]
    text_boxes: TextBoxes,
    /// 문서 내용의 크기(CSS px). 없으면 0.
    #[serde(rename = "contentWidth")]
    content_w: f64,
    #[serde(rename = "contentHeight")]
    content_h: f64,
    #[serde(rename = "scrollOffsetX")]
    scroll_x: f64,
    #[serde(rename = "scrollOffsetY")]
    scroll_y: f64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Nodes {
    #[serde(rename = "parentIndex")]
    parent: Vec<i64>,
    #[serde(rename = "nodeName")]
    name: Vec<i64>,
    attributes: Vec<Vec<i64>>,
    #[serde(rename = "backendNodeId")]
    backend_id: Vec<i64>,
    /// 그림자 루트 노드의 종류(`open`·`closed`, 문자열 표 번호). 스냅샷은 닫힌 루트의 안쪽 노드와 그 배치도 담는다.
    #[serde(rename = "shadowRootType")]
    shadow_root_type: Rare,
    /// iframe 노드가 담은 문서(`documents`의 번호). 같은 렌더러의 프레임만 스냅샷에 있다.
    #[serde(rename = "contentDocumentIndex")]
    content_doc: RareInt,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RareInt {
    index: Vec<usize>,
    value: Vec<i64>,
}

/// 몇몇 노드에만 있는 문자열 값(`RareStringData`): `index`의 노드가 `value`(문자열 표 번호)를 가진다.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Rare {
    index: Vec<usize>,
    value: Vec<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Layout {
    #[serde(rename = "nodeIndex")]
    node_index: Vec<usize>,
    styles: Vec<Vec<i64>>,
    #[serde(rename = "paintOrders")]
    paint_orders: Vec<usize>,
    bounds: Vec<Vec<f64>>,
    text: Vec<i64>,
    /// 요소 뒤에 겹쳐 그려진 바탕색들을 섞은 색(글자를 담은 요소에만 있다. 없으면 -1).
    #[serde(rename = "blendedBackgroundColors")]
    blended: Vec<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TextBoxes {
    #[serde(rename = "layoutIndex")]
    layout_index: Vec<usize>,
    bounds: Vec<Vec<f64>>,
    start: Vec<usize>,
    length: Vec<usize>,
}

pub struct Extracted {
    pub layers: Layers,
    pub text: PageText,
    pub favicon: Option<String>,
    /// 페이지 본문 전체의 글자 수: `text.text`가 한도(`Limits::text_bytes`)로 잘렸어도 끝까지 센 값.
    pub text_total_chars: usize,
    /// 한도에 걸려 본문 뒷부분을 담지 못했다.
    pub text_capped: bool,
    /// 중복을 뺀 링크 전체의 수(`text.links`가 한도로 잘렸어도 끝까지 센 값).
    pub links_total: usize,
    /// 닫힌 그림자 루트 안에 그려진 것이 있다. 재료 모으기(`js::HYBRID_CAPTURE`)는 닫힌 루트 안을 읽지 못해, HTML 복사본에는 그 내용이 빠지고
    /// 그 루트가 숨기던 바깥 자식(슬롯에 들지 않은 것)이 보인다. 그런 페이지는 HTML 복사본을 만들지 않는다.
    pub closed_shadow: bool,
    /// 안에 그려진 것이 없는 닫힌 그림자 루트의 주인(바깥 조상의 불투명도 0으로 숨지 않은 것)의 `backendNodeId`. 그런 주인에게 바깥 자식이 있으면 복사본에서만 보일 수 있다
    /// (슬롯에 들지 않았거나 루트의 `:host` 규칙이 주인을 숨겼다): 동결이 DOM으로 자식을 보고 있으면 HTML 복사본을 만들지 않는다(`Inner::closed_hosts_have_children`).
    pub closed_hosts: Vec<i64>,
}

const MAX_LINKS: usize = 8000;
const MAX_TEXTS: usize = 30000;
/// 커서 자리(`Hot`)의 최대 수. 문서 차례로 담는다.
const MAX_HOT: usize = 3000;

/// 스냅샷에 청하는 계산된 스타일(`DOMSnapshot.captureSnapshot`의 `computedStyles`). 차례가 곧 `layout.styles`의 칸 번호다.
/// 앞의 셋(표시·보이기·불투명도)은 링크·글자 레이어가, 그 뒤는 이미지 복사본의 커서와 마우스 반응(`Hot`, `TextRect::arrow`)이 쓴다.
/// `position`부터는 `overflow`가 어느 자손을 자르는지 가린다(`ClipKids`): 절대·고정 배치 요소는 담는 블록 밖의 조상에 잘리지 않는다.
/// 끝의 둘(띄움, 공백 다루기)은 글자 층의 찾기 흐름(`TextRect::join`)이 쓴다.
pub const SNAPSHOT_STYLES: [&str; 21] = [
    "display", "visibility", "opacity", "cursor", "user-select", "color", "text-decoration-line", "border-top-left-radius", "overflow-x", "overflow-y",
    "position", "transform", "filter", "perspective", "contain", "will-change", "translate", "scale", "rotate", "float", "white-space-collapse",
];
const ST_CURSOR: usize = 3;
const ST_USER_SELECT: usize = 4;
const ST_COLOR: usize = 5;
const ST_DECORATION: usize = 6;
const ST_RADIUS: usize = 7;
const ST_OVERFLOW_X: usize = 8;
const ST_OVERFLOW_Y: usize = 9;
const ST_POSITION: usize = 10;
const ST_TRANSFORM: usize = 11;
const ST_FILTER: usize = 12;
const ST_PERSPECTIVE: usize = 13;
const ST_CONTAIN: usize = 14;
const ST_WILL_CHANGE: usize = 15;
/// 개별 변형 속성(`translate`·`scale`·`rotate`): `transform`과 똑같이 고정 배치 자손의 담는 블록을 만든다(Tailwind v4 같은 도구가 이것으로 옮긴다).
const ST_INDIVIDUAL_TRANSFORMS: [usize; 3] = [16, 17, 18];
const ST_FLOAT: usize = 19;
const ST_WS_COLLAPSE: usize = 20;

/// 한 요소가 자손에게 넘기는 잘라 내기 상자(없으면 자르지 않는다): [흐름 속 자손(static·relative·sticky), 절대 배치 자손, 고정 배치 자손].
/// CSS에서 `overflow`는 그 상자 안에 담는 블록이 있는 자손만 자른다: 절대 배치는 가장 가까운 배치된 조상을, 고정 배치는 뷰포트(또는 변형된 조상)를
/// 담는 블록으로 삼으니 그 사이의 `overflow` 상자는 그것을 자르지 않는다(헤더 밖으로 펼친 계정 메뉴는 보이고 눌린다).
type ClipKids = [Option<[f64; 4]>; 3];

/// 고정 배치 자손의 담는 블록이 되는 요소인가(`transform`·`filter`·`perspective`가 있거나, `contain`이 layout·paint를 품거나, 그것들을 `will-change`로 예고했다).
/// 그런 요소는 절대 배치 자손의 담는 블록도 된다.
fn holds_fixed(transform: &str, filter: &str, perspective: &str, contain: &str, will_change: &str) -> bool {
    let set = |v: &str| !matches!(v, "" | "none");
    set(transform)
        || set(filter)
        || set(perspective)
        || contain.split_whitespace().any(|k| matches!(k, "layout" | "paint" | "strict" | "content"))
        || will_change.split(',').any(|k| matches!(k.trim(), "transform" | "perspective" | "filter" | "translate" | "scale" | "rotate"))
}

/// 줄 안에 놓여도(`display: inline`) 제 상자가 곧 자리인 요소: 그림·입력 칸 같은 대체 요소. 그 안의 글자 상자로 자리를 잴 수 없다.
const BOXY: [&str; 12] = ["IMG", "svg", "VIDEO", "CANVAS", "PICTURE", "IFRAME", "OBJECT", "EMBED", "INPUT", "TEXTAREA", "SELECT", "BUTTON"];

/// 계산된 `cursor` 값에서 보이는 커서의 키워드: `url(…) , pointer`처럼 그림 커서면 뒤의 대체 키워드. `auto`는 둘레(글자 위면 I자, 아니면 화살표)를 따르므로
/// 상자 자리로는 화살표(`default`)와 같다. 알 수 없으면 빈 글.
fn cursor_shown(v: &str) -> &str {
    let k = v.rsplit(',').next().unwrap_or("").trim();
    match k {
        "auto" => "default",
        k if !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '-') => k,
        _ => "",
    }
}

/// 계산된 `border-top-left-radius` 값(CSS px, 타원이면 앞 값, 백분율이면 짧은 변의 그만큼)을 상자 크기 안으로 줄인다.
fn radius_px(v: &str, w: f64, h: f64) -> f64 {
    let first = v.split_whitespace().next().unwrap_or("");
    let r = if let Some(p) = first.strip_suffix('%') {
        p.parse::<f64>().map(|p| p / 100.0 * w.min(h)).unwrap_or(0.0)
    } else {
        first.strip_suffix("px").and_then(|p| p.parse::<f64>().ok()).unwrap_or(0.0)
    };
    if r.is_finite() { r1(r.clamp(0.0, w.min(h) / 2.0)) } else { 0.0 }
}

/// 마우스를 올리면 반응을 보이는 입력 요소인가(손 모양이 아니어도): 단추·고르기 칸·체크 상자처럼 크로미움이 화살표로 두는 것.
fn cue_control(name: &str, itype: &str) -> bool {
    match name {
        "BUTTON" | "SELECT" | "SUMMARY" => true,
        "INPUT" => matches!(itype, "button" | "submit" | "reset" | "image" | "checkbox" | "radio" | "file" | "color" | "range"),
        _ => false,
    }
}
/// 글자를 담은 상자가 이 폭(CSS px) 이하면 화면에서 숨기려고 짜부라뜨린 상자(sr-only의 1px)로 보고 그 안의 억지 줄바꿈을 잇는다.
/// 화면 픽셀로 잰 스냅샷의 폭을 배율로 나눈 값과 견주니 레티나에서도 같다. 소수 반올림(1px 테두리·여백)을 조금 받아 준다.
const SQUEEZED_MAX_W: f64 = 2.05;

/// AI용 본문·링크를 담는 한도.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// 본문 바이트 수(이 값을 넘기 전의 글자 상자까지 담는다).
    pub text_bytes: usize,
    pub links: usize,
}

impl Limits {
    /// 동결할 때 복사본에 저장하는 본문·링크의 한도(디스크에 남으므로 작게).
    pub const SAVED: Limits = Limits { text_bytes: 200_000, links: 3000 };
    /// 에이전트가 지금 열린 탭을 읽을 때의 한도(저장하지 않고 이어 읽기로 돌려주므로 훨씬 크다). 이 한도에도 걸리면 걸렸다고 알린다.
    pub const READ: Limits = Limits { text_bytes: 6_000_000, links: 30_000 };
}

fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// 사각형 `[x, y, w, h]` 둘의 겹친 곳(겹치지 않으면 크기 0).
fn intersect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let (x0, y0) = (a[0].max(b[0]), a[1].max(b[1]));
    let (x1, y1) = ((a[0] + a[2]).min(b[0] + b[2]), (a[1] + a[3]).min(b[1] + b[3]));
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

/// `outer`가 `inner`를 품는가(소수 반올림 1px은 받아 준다).
fn contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    inner[0] >= outer[0] - 1.0 && inner[1] >= outer[1] - 1.0 && inner[0] + inner[2] <= outer[0] + outer[2] + 1.0 && inner[1] + inner[3] <= outer[1] + outer[3] + 1.0
}

fn rect4(b: &[f64]) -> [f64; 4] {
    [b[0], b[1], b[2], b[3]]
}

/// `dpr`: 스냅샷의 상자는 화면 픽셀 단위라 CSS 픽셀로 맞추려고 나눈다(레티나 2). 상자를 쓰지 않는 호출은 1.0을 준다.
pub fn extract(snap: &Snapshot, max_h: f64, fallback_base: &str, dpr: f64) -> Extracted {
    extract_with(snap, max_h, fallback_base, dpr, Limits::SAVED)
}

/// `extract`와 같되 AI용 본문·링크의 한도를 고른다.
pub fn extract_with(snap: &Snapshot, max_h: f64, fallback_base: &str, dpr: f64, limits: Limits) -> Extracted {
    extract_planes(snap, max_h, fallback_base, dpr, limits, "", Vec::new(), &[])
}

pub(crate) fn extract_planes(snap: &Snapshot, max_h: f64, fallback_base: &str, dpr: f64, limits: Limits, marker: &str, pins: Vec<crate::store::Pin>, failed: &[usize]) -> Extracted {
    let mut pins = std::cell::RefCell::new(pins);
    // 브라우저 쪽 확대(Cmd -)가 곱해지면 1보다 작을 수 있다(배율 1 화면에서 90%면 0.9): 그때도 그대로 나눈다
    let dpr = if dpr.is_finite() && dpr >= 0.1 { dpr } else { 1.0 };
    let css = |b: &[f64]| -> Vec<f64> { b.iter().map(|v| v / dpr).collect() };
    let Some(d) = snap.documents.first() else {
        return Extracted { layers: Layers::default(), text: PageText::default(), favicon: None, text_total_chars: 0, text_capped: false, links_total: 0, closed_shadow: false, closed_hosts: Vec::new() };
    };
    let s = |i: i64| -> &str { if i < 0 { "" } else { snap.strings.get(i as usize).map(String::as_str).unwrap_or("") } };
    let n = &d.nodes;
    let node_name = |i: usize| -> &str { n.name.get(i).map(|&k| s(k)).unwrap_or("") };
    let attr = |i: usize, name: &str| -> Option<&str> {
        let a = n.attributes.get(i)?;
        a.chunks(2).find(|c| c.len() == 2 && s(c[0]) == name).map(|c| s(c[1]))
    };
    let parent = |i: usize| -> Option<usize> { n.parent.get(i).and_then(|&p| usize::try_from(p).ok()) };
    // 닫힌 그림자 루트 안의 노드(스냅샷은 부모를 자식보다 앞에 둔다)에 보이게 그려진 상자가 있는가: 1px 넘는 크기, 보이기(`visibility`)가 visible,
    // 자신과 조상(그림자 루트를 지나 바깥 주인까지) 어느 것도 불투명도 0이 아니고, 문서 영역과 겹친다. 숨은 주인(예: 불투명도 0인 상자 안의 위젯)은 복사본에서도 보이지 않는다
    let mut closed_hosts = Vec::new();
    let closed_shadow = {
        let roots = &n.shadow_root_type;
        let closed: HashSet<usize> = roots.index.iter().zip(&roots.value).filter(|(_, v)| s(**v) == "closed").map(|(i, _)| *i).collect();
        !closed.is_empty() && {
            let mut inside = vec![false; n.name.len()];
            for i in 0..inside.len() {
                inside[i] = closed.contains(&i) || parent(i).is_some_and(|p| p < i && inside[p]);
            }
            let lay: HashMap<usize, usize> = d.layout.node_index.iter().enumerate().map(|(li, &ni)| (ni, li)).collect();
            let prop = |li: usize, k: usize| d.layout.styles.get(li).and_then(|v| v.get(k)).map(|&i| s(i)).unwrap_or("");
            let faded = |mut ni: usize| loop {
                if lay.get(&ni).is_some_and(|&li| prop(li, 2) == "0") {
                    return true;
                }
                match parent(ni) {
                    Some(p) if p < ni => ni = p,
                    _ => return false,
                }
            };
            let (cw, ch) = (d.content_w * dpr, d.content_h * dpr);
            let on_document = |b: &[f64]| b[0] + b[2] > 0.0 && b[1] + b[3] > 0.0 && (cw <= 0.0 || b[0] < cw) && (ch <= 0.0 || b[1] < ch);
            let painted = d.layout.node_index.iter().zip(&d.layout.bounds).enumerate().any(|(li, (&ni, b))| {
                inside.get(ni) == Some(&true) && b.len() == 4 && b[2] >= 1.0 && b[3] >= 1.0 && prop(li, 1) == "visible" && on_document(b) && !faded(ni)
            });
            // 그려진 것이 없어도 복사본에는 닫힌 루트가 없어 주인의 바깥 자식(요소·글)이 보통 자식처럼 그려진다. 살아 있는 페이지에서 그 자식은 슬롯에 들지 않았거나
            // 루트의 `:host` 규칙이 주인을 숨겨 보이지 않았을 수 있다. 스냅샷은 펼친 트리라 슬롯에 들지 않은 자식이 없으므로 주인을 적어 두고 DOM으로 본다(`closed_hosts`).
            // 주인이 바깥 조상의 불투명도 0으로 숨었으면 그 숨김은 복사본에도 있다(`closedhidden`)
            if !painted {
                closed_hosts = closed
                    .iter()
                    .filter_map(|&i| parent(i).filter(|p| !closed.contains(p)))
                    .collect::<HashSet<usize>>()
                    .into_iter()
                    .filter(|&h| !parent(h).is_some_and(|p| faded(p)))
                    .filter_map(|h| n.backend_id.get(h).copied())
                    .collect();
            }
            painted
        }
    };
    let mut owners = Vec::new();
    if !pins.get_mut().is_empty() {
        for ni in 0..n.name.len() {
            let own = attr(ni, marker).and_then(|v| v.parse::<usize>().ok()).filter(|&i| i < pins.get_mut().len());
            owners.push(own.or_else(|| parent(ni).and_then(|p| owners.get(p).copied().flatten())));
        }
    }
    let lay_of_node: HashMap<usize, usize> = d.layout.node_index.iter().enumerate().map(|(li, &ni)| (ni, li)).collect();
    let style = |li: usize| -> (&str, &str, &str) {
        let st = d.layout.styles.get(li);
        let g = |k: usize| st.and_then(|v| v.get(k)).map(|&i| s(i)).unwrap_or("");
        (g(0), g(1), g(2))
    };
    let hidden = |li: usize| {
        let (_, vis, op) = style(li);
        vis == "hidden" || op == "0"
    };
    let base = {
        let b = s(d.base_url);
        if b.is_empty() { fallback_base } else { b }
    };
    let abs = |h: &str| -> Option<String> {
        if h.is_empty() || h.trim_start().to_ascii_lowercase().starts_with("javascript:") {
            return None;
        }
        url::Url::parse(base).ok()?.join(h).ok().map(|u| u.to_string())
    };
    let nearest_anchor = |mut ni: usize| -> Option<usize> {
        loop {
            if node_name(ni) == "A" && attr(ni, "href").is_some() {
                return Some(ni);
            }
            ni = parent(ni)?;
        }
    };

    // 커서 자리(`Hot`): 이미지 복사본이 마우스 아래에서 살아 있는 페이지와 같은 커서를 보이고, 눌러 볼 수 있는 것이면 반응을 보이게 한다.
    // 커서는 물려받으므로 커서가 가장 가까운 레이아웃 조상과 달라지는 요소(뿌리)의 상자를 적는다: 손 모양 카드는 카드 하나, 그 안의 글자·그림은 따로 적지 않는다.
    // 줄 안에 흐르는 뿌리(`display: inline`의 링크 …)는 상자가 여러 줄을 감싸 엉뚱한 곳까지 덮으므로 아래 글자 상자 걸음이 줄마다 적는다.
    // 같은 커서의 자손이 뿌리 상자 밖으로 나가 그려지면(절대 위치 덮개, 줄 안 링크 속의 그림) 그것도 적는다.
    // `overflow`로 잘리는 조상(접힌 메뉴, 넘긴 슬라이드)이 있으면 그 상자 안으로 줄인다: 화면에 보이지 않는 메뉴 항목이 그 자리의 본문에 손 모양을 내지 않게.
    // 어느 조상이 자르는지는 CSS의 담는 블록을 따른다(`ClipKids`): 헤더 밖으로 펼친 절대·고정 배치 메뉴는 헤더의 `overflow`에 잘리지 않는다.
    // 화살표(`auto`·`default`)는 복사본의 바탕과 같으니 적지 않는다. 다만 단추처럼 반응을 보일 것, 손 모양 안에서 화살표로 돌아간 곳은 적는다.
    // 스타일이 없는 스냅샷(커서를 청하지 않았다)이면 적지 않는다(`hot` None: 옛 복사본처럼 어림한다).
    let sv = |li: usize, k: usize| -> &str { d.layout.styles.get(li).and_then(|v| v.get(k)).map(|&i| s(i)).unwrap_or("") };
    let cursor_known = d.layout.styles.iter().any(|v| v.len() > ST_CURSOR);
    let parent_lay = |ni: usize| -> Option<usize> {
        let mut p = parent(ni)?;
        loop {
            if let Some(&li) = lay_of_node.get(&p) {
                return Some(li);
            }
            p = parent(p)?;
        }
    };
    // 자리(`li`, 상자 `b`)의 바탕이 어두운가: 섞인 바탕색은 글자를 담은 요소에만 있어, 그 요소에 없으면 상자 안의 뒤따르는 요소(카드 속 제목 …), 그다음 조상에서 찾는다.
    // 못 찾으면 밝은 바탕으로 본다(반응으로 어둡게 칠한다)
    let blended = |li: usize| -> Option<&str> { d.layout.blended.get(li).map(|&i| s(i)).filter(|c| !c.is_empty()) };
    let dark_at = |li: usize, b: [f64; 4]| -> bool {
        let inside = (li + 1..d.layout.node_index.len().min(li + 40))
            .find(|&k| blended(k).is_some() && d.layout.bounds.get(k).filter(|x| x.len() >= 4).is_some_and(|x| contains(b, rect4(&css(x)))));
        let mut up = d.layout.node_index.get(li).and_then(|&n| parent_lay(n));
        let mut found = blended(li).or_else(|| inside.and_then(blended));
        for _ in 0..4 {
            if found.is_some() {
                break;
            }
            let Some(p) = up else { break };
            found = blended(p);
            up = d.layout.node_index.get(p).and_then(|&n| parent_lay(n));
        }
        found.and_then(|c| {
            let v: Vec<f64> = c.trim_start_matches(|ch: char| ch.is_ascii_alphabetic()).trim_matches(|ch| ch == '(' || ch == ')').split(',').filter_map(|p| p.trim().parse().ok()).collect();
            (v.len() >= 3).then(|| 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2] < 70.0)
        }) == Some(true)
    };
    let mut hot: Vec<Hot> = Vec::new();
    let push_hot = |hot: &mut Vec<Hot>, li: usize, r: [f64; 4], cur: &str, cue: bool, line: Option<String>, round: f64| {
        if hot.len() >= MAX_HOT || r[2] < 2.0 || r[3] < 2.0 || r[1] > max_h {
            return;
        }
        let dark = cue && line.is_none() && dark_at(li, r);
        if let Some(&Some(pin)) = d.layout.node_index.get(li).and_then(|ni| owners.get(*ni)) { pins.borrow_mut()[pin].hot.push(hot.len()); }
        hot.push(Hot { x: r1(r[0]), y: r1(r[1]), w: r1(r[2]), h: r1(r[3]), cur: cur.to_string(), cue, line, round, dark });
    };
    // 레이아웃 순번마다: (커서 뿌리의 레이아웃 순번, 같은 커서로 이미 적은 가장 가까운 상자, 이 요소를 잘라 내는 조상들의 겹친 상자(없으면 None))
    type Region = (usize, Option<[f64; 4]>, Option<[f64; 4]>);
    let mut region: Vec<Option<Region>> = vec![None; d.layout.node_index.len()];
    // 레이아웃 순번마다 그 요소가 자손에게 넘기는 잘라 내기 상자(`ClipKids`)
    let mut kids: Vec<ClipKids> = vec![[None; 3]; d.layout.node_index.len()];
    if cursor_known {
        for (li, &ni) in d.layout.node_index.iter().enumerate() {
            let name = node_name(ni);
            let pli = parent_lay(ni);
            // 레이아웃 순번은 문서 차례라 부모가 먼저 온다
            let up = pli.and_then(|p| region.get(p).copied().flatten());
            let pkids = match (pli, up) {
                (Some(p), Some(_)) => kids[p],
                _ => [None; 3],
            };
            // 글자 노드(스타일은 부모의 것)는 부모의 자리를 따른다: 아래 글자 상자 걸음이 쓴다. 부모의 `position`을 물려받은 값이라 흐름 속 자손으로 본다
            if name.starts_with('#') {
                region[li] = up.map(|(root, cover, _)| (root, cover, pkids[0]));
                continue;
            }
            // 절대 배치는 담는 블록(가장 가까운 배치된 조상) 위의 `overflow`에만, 고정 배치는 변형된 조상 위의 것에만(없으면 아무것에도) 잘린다
            let position = sv(li, ST_POSITION);
            let clip = match position {
                "absolute" => pkids[1],
                "fixed" => pkids[2],
                _ => pkids[0],
            };
            // 문서 뿌리의 `overflow`는 뷰포트의 것이다(스크롤을 막은 페이지): 자르는 상자로 보지 않는다
            let clips = !matches!(name, "HTML" | "BODY") && [ST_OVERFLOW_X, ST_OVERFLOW_Y].iter().any(|&k| !matches!(sv(li, k), "" | "visible"));
            let inner = match (clips, d.layout.bounds.get(li).filter(|b| b.len() >= 4).map(|b| rect4(&css(b)))) {
                (true, Some(b)) => Some(clip.map_or(b, |c| intersect(c, b))),
                _ => clip,
            };
            // `transform`이 없어도 개별 변형 속성 하나가 있으면 같은 담는 블록이다: 둘째 값으로 넘긴다
            let transform = [ST_TRANSFORM].into_iter().chain(ST_INDIVIDUAL_TRANSFORMS).map(|k| sv(li, k)).find(|v| !matches!(*v, "" | "none")).unwrap_or("");
            let fixed_cb = holds_fixed(transform, sv(li, ST_FILTER), sv(li, ST_PERSPECTIVE), sv(li, ST_CONTAIN), sv(li, ST_WILL_CHANGE));
            let abs_cb = fixed_cb || !matches!(position, "" | "static");
            kids[li] = [inner, if abs_cb { inner } else { pkids[1] }, if fixed_cb { inner } else { pkids[2] }];
            let raw = sv(li, ST_CURSOR);
            let editable = matches!(attr(ni, "contenteditable"), Some("" | "true" | "plaintext-only"));
            // 편집할 수 있는 상자의 `auto`는 그 안 어디서나 I자다
            let shown = match cursor_shown(raw) {
                "default" if editable && raw == "auto" => "text",
                "" => "default",
                c => c,
            };
            let pshown = pli.map(|p| cursor_shown(sv(p, ST_CURSOR))).filter(|c| !c.is_empty()).unwrap_or("default");
            let itype = attr(ni, "type").unwrap_or("").to_ascii_lowercase();
            let cue = shown == "pointer" || cue_control(name, &itype);
            let boxy = style(li).0 != "inline" || BOXY.contains(&name);
            let is_root = up.is_none() || shown != pshown;
            let mut cover = up.and_then(|u| u.1);
            let root = if is_root { li } else { up.map_or(li, |u| u.0) };
            if let Some(b) = d.layout.bounds.get(li).filter(|b| b.len() >= 4).map(|b| rect4(&css(b))) {
                let shown_rect = clip.map_or(b, |c| intersect(c, b));
                let visible = !hidden(li);
                let round = || radius_px(sv(li, ST_RADIUS), b[2], b[3]);
                if is_root {
                    cover = boxy.then_some(b);
                    if boxy && visible && (shown != "default" || cue || pshown != "default") {
                        push_hot(&mut hot, li, shown_rect, shown, cue, None, round());
                    }
                } else if boxy && shown != "default" && !cover.is_some_and(|c| contains(c, b)) {
                    if visible {
                        push_hot(&mut hot, li, shown_rect, shown, shown == "pointer", None, round());
                    }
                    cover = Some(b);
                } else if boxy && cue && shown == "default" && visible {
                    // 화살표 바탕 속의 기본 단추·고르기 칸: 커서는 바탕과 같지만 마우스를 올리면 반응한다
                    push_hot(&mut hot, li, shown_rect, shown, true, None, round());
                }
            }
            region[li] = Some((root, cover, clip));
        }
    }

    // 잘라 내는 조상(`overflow`) 밖이라 화면에 보이지 않는 상자인가(접힌 메뉴의 링크 …): 복사본에 링크 앵커를 두면 그 자리의 본문 위에서 손 모양이 되고 눌림이 숨은 링크로 간다
    let clipped_away = |li: usize, b: &[f64]| -> bool {
        b.len() >= 4
            && region.get(li).copied().flatten().and_then(|r| r.2).is_some_and(|c| {
                let i = intersect(c, rect4(b));
                i[2] < 1.0 || i[3] < 1.0
            })
    };
    let mut links: Vec<LinkRect> = Vec::new();
    let mut seen = HashSet::new();
    let mut recorded_anchors = HashSet::new();
    // 가장 가까운 조상(자신 포함)의 `title`: 크롬은 마우스 밑 요소에서 위로 올라가며 처음 만난 `title`을 풍선 도움말로 보인다. 빈 `title`은 거기서 멈춘다
    let title_of = |mut k: usize| -> String {
        loop {
            if let Some(t) = attr(k, "title") {
                return t.chars().take(512).collect();
            }
            match parent(k) {
                Some(p) if p < k => k = p,
                _ => return String::new(),
            }
        }
    };
    let mut add_link = |href: Option<String>, b: &[f64], anchor: usize, li: usize, links: &mut Vec<LinkRect>| {
        let Some(href) = href else { return };
        if b.len() < 4 || b[2] < 2.0 || b[3] < 2.0 || b[1] > max_h || clipped_away(li, b) {
            return;
        }
        // Deduplicate within one DOM node, never across two overlapping anchors.
        let bounds = rect4(b).map(|v| v.round() as i64);
        if !seen.insert((anchor, bounds)) {
            return;
        }
        // Keep every hit rectangle, but write a single attribute record per node.
        // Continuations keep target but omit the policy pair. Legacy rectangles
        // without policies also lacked target, so cannot be mistaken for these.
        let first = recorded_anchors.insert(anchor);
        let short = |name: &str| attr(anchor, name).unwrap_or("").chars().take(100).collect::<String>();
        if let Some(&Some(pin)) = owners.get(anchor) { pins.borrow_mut()[pin].links.push(links.len()); }
        links.push(LinkRect {
            x: r1(b[0]), y: r1(b[1]), w: r1(b[2]), h: r1(b[3]), href,
            new_tab: attr(anchor, "target") == Some("_blank"),
            plain: true,
            rel: first.then(|| short("rel")),
            rp: first.then(|| short("referrerpolicy")),
            target: Some(short("target")),
            frame: false,
            fu: String::new(),
            title: title_of(anchor),
        });
    };

    // 블록형 앵커는 자기 박스 전체
    for (li, &ni) in d.layout.node_index.iter().enumerate() {
        if node_name(ni) != "A" {
            continue;
        }
        let Some(h) = attr(ni, "href") else { continue };
        if style(li).0 == "inline" || hidden(li) {
            continue;
        }
        if let Some(b) = d.layout.bounds.get(li).map(|b| css(b)) {
            add_link(abs(h), &b, ni, li, &mut links);
        }
    }
    // 그림 지도의 영역(`<map name="m"><area href coords>`): 그 지도를 쓰는 그림(`usemap="#m"`)의 상자 위에 영역의 사각형(원·다각형은 그것을 품는 사각형)을 적는다.
    // 영역에는 레이아웃 상자가 없다. `coords`는 그림 상자의 왼쪽 위에서 잰 CSS 픽셀이다
    let mut maps: HashMap<&str, Vec<usize>> = HashMap::new();
    for (li, &ni) in d.layout.node_index.iter().enumerate() {
        if node_name(ni) == "IMG" && !hidden(li) {
            if let Some(m) = attr(ni, "usemap").and_then(|u| u.trim().strip_prefix('#')) {
                maps.entry(m).or_default().push(li);
            }
        }
    }
    if !maps.is_empty() {
        for ni in 0..n.name.len() {
            if node_name(ni) != "AREA" {
                continue;
            }
            let Some(h) = attr(ni, "href") else { continue };
            let mut m = parent(ni);
            while let Some(p) = m.filter(|&p| node_name(p) != "MAP") {
                m = parent(p);
            }
            let Some(m) = m else { continue };
            let Some(imgs) = attr(m, "name").filter(|v| !v.is_empty()).or_else(|| attr(m, "id")).and_then(|k| maps.get(k)) else { continue };
            let c: Vec<f64> = attr(ni, "coords").unwrap_or("").split(|ch: char| ch == ',' || ch.is_whitespace()).filter(|t| !t.is_empty()).filter_map(|t| t.parse().ok()).collect();
            for &li in imgs {
                let Some(b) = d.layout.bounds.get(li).filter(|b| b.len() >= 4).map(|b| css(b)) else { continue };
                let r = match attr(ni, "shape").unwrap_or("rect").to_ascii_lowercase().as_str() {
                    "default" => Some([0.0, 0.0, b[2], b[3]]),
                    "circle" | "circ" => (c.len() >= 3).then(|| [c[0] - c[2], c[1] - c[2], c[0] + c[2], c[1] + c[2]]),
                    "poly" | "polygon" if c.len() >= 6 => {
                        let (xs, ys) = (c.iter().step_by(2), c.iter().skip(1).step_by(2));
                        Some([xs.clone().copied().fold(f64::INFINITY, f64::min), ys.clone().copied().fold(f64::INFINITY, f64::min), xs.copied().fold(f64::NEG_INFINITY, f64::max), ys.copied().fold(f64::NEG_INFINITY, f64::max)])
                    }
                    "rect" | "rectangle" if c.len() >= 4 => Some([c[0], c[1], c[2], c[3]]),
                    _ => None,
                };
                let Some([x0, y0, x1, y1]) = r else { continue };
                let (x0, y0, x1, y1) = (x0.max(0.0), y0.max(0.0), x1.min(b[2]), y1.min(b[3]));
                if x1 > x0 && y1 > y0 {
                    add_link(abs(h), &[b[0] + x0, b[1] + y0, x1 - x0, y1 - y0], ni, li, &mut links);
                }
            }
        }
    }
    // 글자 상자 하나가 커서 자리로 무엇을 남기는가(아래 걸음이 부른다): 그 글자 위의 커서가 I자가 아닌가(`TextRect::arrow`).
    // 줄 안에 흐르는 뿌리의 글자면 그 줄을 자리로 적는다. 손 모양이고 밑줄이 없던 링크 글자는 반응으로 그 글자 색의 밑줄을 긋는다
    let text_hot = |hot: &mut Vec<Hot>, li: usize, b: [f64; 4]| -> bool {
        if !cursor_known {
            return false;
        }
        let Some((root, cover, clip)) = region.get(li).copied().flatten() else { return false };
        let raw = sv(li, ST_CURSOR);
        let shown = cursor_shown(raw);
        let seen = clip.map_or(b, |c| intersect(c, b));
        // 잘려 보이지 않는 글자(접힌 메뉴 …) 위에서는 I자를 보이지 않는다
        let arrow = !matches!(raw, "auto" | "text") || sv(li, ST_USER_SELECT) == "none" || seen[2] < 1.0 || seen[3] < 1.0;
        if !matches!(shown, "" | "default") && !cover.is_some_and(|c| contains(c, b)) {
            let mut underlined = false;
            let mut l = li;
            loop {
                underlined |= sv(l, ST_DECORATION).contains("underline");
                if l == root {
                    break;
                }
                match d.layout.node_index.get(l).and_then(|&n| parent_lay(n)) {
                    Some(p) => l = p,
                    None => break,
                }
            }
            let line = (shown == "pointer" && !underlined).then(|| sv(li, ST_COLOR).to_string()).filter(|c| !c.is_empty());
            push_hot(hot, li, seen, shown, shown == "pointer", line, 0.0);
        }
        arrow
    };

    // 글자 노드를 담는 가장 가까운 인라인이 아닌 상자: (노드, CSS 폭, 줄 안에 놓이는 상자(inline-block 등)인지). 글자 노드마다 한 번만 찾는다.
    let block_of = |mut ni: usize| -> Option<(usize, f64, bool)> {
        loop {
            ni = parent(ni)?;
            if let Some(&li) = lay_of_node.get(&ni) {
                let display = style(li).0;
                if display != "inline" {
                    let w = d.layout.bounds.get(li).and_then(|b| b.get(2)).map(|w| w / dpr)?;
                    return Some((ni, w, display.starts_with("inline")));
                }
            }
        }
    };
    let mut block_cache: HashMap<usize, Option<(usize, f64, bool)>> = HashMap::new();

    // 인라인 앵커는 글자 상자마다. 글자 레이어와 AI 본문도 같이 모은다.
    let mut texts: Vec<TextRect> = Vec::new();
    let mut plain = String::new();
    let (mut text_total_chars, mut text_capped) = (0usize, false);
    let mut last_box: Option<(f64, f64)> = None; // 앞 글자 상자의 (y, h): 줄이 바뀌었는지 보려고
    // 앞에 담은 글자 상자: (글자 노드의 레이아웃 번호, 그 노드 글자에서 끝난 자리, 공백으로 끝났는지, 담긴 좁은 상자(노드, 줄 안의 상자인지))
    let mut prev: Option<(usize, usize, bool, Option<(usize, bool)>)> = None;
    let mut ai_text_by_anchor: HashMap<usize, String> = HashMap::new();
    let mut anchor_order: Vec<usize> = Vec::new();
    // 글자 레이어의 찾기 흐름(`TextRect::join`): 크로미움의 찾기(Cmd+F·`window.find`)는 인라인이 아닌 상자(블록·inline-block·절대 배치 …)와 `<br>`까지를
    // 한 흐름으로 이어 읽어, 줄이 바뀌거나 링크·강조 같은 인라인 요소가 끼어도 낱말과 구절을 찾는다. 상자마다 따로 둔 글자 층에서는 그런 낱말이 찾아지지 않았다
    // (줄 끝에서 끊긴 한글 낱말, 링크와 이어진 구절, 글자마다 줄이 바뀌는 좁은 숨김 상자의 글). 같은 흐름의 앞 상자 다음에 오면 이어 적고,
    // 원문에서 둘 사이에 공백이 있었는지(같은 글자 노드면 두 상자 사이의 글자, 다른 노드면 그 사이 노드들의 글자)로 공백을 넣을지 고른다.
    // 두 글자 노드 사이에 `<br>`이나 인라인이 아닌 요소, 그림·양식 칸 같은 요소(`breaks_find`)가 있으면(찾기도 거기서 끊는다), 줄바꿈을 지키는 글(`pre`)의 줄바꿈 글자를
    // 건너면, 또는 담지 않은 글자 상자(숨긴 글자 …)를 건넜으면 새로 시작한다.
    // 앞에 담은 상자: (글자 노드의 레이아웃 번호, 노드 번호, 그 노드 글자에서 끝난 자리, 상자 글이 공백으로 끝나는지, 그 노드에서 상자 바로 뒤가 공백인지, 찾기 블록, 고정 판,
    // 줄바꿈을 지키는 글에서 (상자 글이 줄바꿈 글자로 끝나는지, 그 노드의 상자 뒤에 줄바꿈 글자가 있는지))
    type RunEnd = (usize, usize, usize, bool, bool, Option<usize>, Option<usize>, (bool, bool));
    let mut run: Option<RunEnd> = None;
    // 앞에 담은 상자 뒤로 건너뛴 것: 공백뿐인 상자, 담지 않은 글자 상자
    let (mut run_space, mut run_cut) = (false, false);
    // 두 글자 노드 사이(문서 차례로 `from` 뒤 `to` 앞)의 노드들: 찾기가 끊기면 None, 이어지면 그 사이 글자에 공백이 있는지. 의사 요소(::before …)의 글은 찾기가 읽지 않는다
    // 찾기는 줄바꿈을 지키는 공백 다루기(`pre`, `pre-wrap`, `pre-line`)의 줄바꿈 글자에서도 끊는다
    let keeps_breaks = |li: usize| matches!(sv(li, ST_WS_COLLAPSE), "preserve" | "preserve-breaks" | "break-spaces");
    // 찾기가 끊어 읽는 요소들(실측: 크로미움 155): 그림·미디어·프레임·스크립트·양식 칸. 인라인으로 놓여도, 그림·스크립트처럼 그려지지 않아도(부모가 그려지면) 끊는다.
    // 입력 칸(`INPUT`)은 그려질 때만 끊는다(`type=hidden`은 잇는다)
    let breaks_find = |k: usize, name: &str| match name {
        "IMG" | "PICTURE" | "AUDIO" | "VIDEO" | "IFRAME" | "OBJECT" | "EMBED" | "SCRIPT" | "STYLE" | "METER" | "TEXTAREA" | "SELECT" | "BUTTON" | "HR" => {
            lay_of_node.contains_key(&k) || parent(k).is_some_and(|p| lay_of_node.contains_key(&p))
        }
        "INPUT" => lay_of_node.contains_key(&k),
        _ => false,
    };
    // 두 글자 노드 사이에서 찾기를 끊지 않는 인라인이 아닌 요소: 줄 안에 놓이는 상자(inline-block …)와 흐름 밖의 상자(절대 배치, 띄움). 그 안에 글이 있으면
    // 그 글 노드에서 끊고, 빈 것(아이콘 자리 …)은 건너 이어 읽는다. 흐름 속의 블록은 비어도 끊는다
    let transparent_box = |li: usize| {
        style(li).0.starts_with("inline-") || matches!(sv(li, ST_POSITION), "absolute" | "fixed") || !matches!(sv(li, ST_FLOAT), "" | "none")
    };
    let between = |from: usize, to: usize| -> Option<bool> {
        if to <= from {
            return None;
        }
        let mut ws = false;
        for k in from + 1..to {
            let name = node_name(k);
            if name == "BR" || breaks_find(k, name) {
                return None;
            }
            let Some(&li) = lay_of_node.get(&k) else { continue };
            if name.starts_with('#') {
                let t = d.layout.text.get(li).map(|&i| s(i)).unwrap_or("");
                if !t.trim().is_empty() || t.contains('\n') && keeps_breaks(li) {
                    return None;
                }
                ws |= !t.is_empty();
            } else if !name.starts_with(':') && style(li).0 != "inline" && !transparent_box(li) {
                return None;
            }
        }
        Some(ws)
    };
    // 앞 글자 노드 `from`과 이 글자 노드 `to` 사이에서 크롬이 고른 글을 옮기며 넣는 것(`TextRect::sep`, 크로미움 `TextIterator`):
    // 그 사이에서 끝나거나 시작하는 흐름 속 블록(인라인이 아니고, 흐름 밖이 아니다)마다 줄바꿈 하나, 문단·제목이 끝나면 빈 줄,
    // 같은 표 줄의 칸만 바뀌면 탭, 블록 없이 `<br>`만 있으면 그 수만큼 줄바꿈. 줄바꿈은 겹쳐 쌓지 않는다(크롬도 블록 경계마다 하나다)
    let in_flow_block = |li: usize| {
        let disp = style(li).0;
        !disp.is_empty() && !disp.starts_with("inline") && disp != "contents" && disp != "none" && !matches!(sv(li, ST_POSITION), "absolute" | "fixed") && matches!(sv(li, ST_FLOAT), "" | "none")
    };
    let sep_between = |from: usize, to: usize| -> String {
        if to <= from {
            return String::new();
        }
        let ups = |mut k: usize| {
            let mut v = Vec::new();
            while let Some(p) = parent(k).filter(|&p| p < k) {
                v.push(p);
                k = p;
            }
            v
        };
        let to_ups: HashSet<usize> = ups(to).into_iter().collect();
        let (mut para, mut block, mut cell, mut row, mut brs) = (false, false, false, false, 0usize);
        let mut look = |k: usize, exit: bool| {
            let name = node_name(k);
            if name == "BR" {
                brs += 1;
                return;
            }
            let Some(&li) = lay_of_node.get(&k) else { return };
            if name.starts_with('#') || name.starts_with(':') || !in_flow_block(li) {
                return;
            }
            match name {
                "TD" | "TH" => cell = true,
                "TR" | "TABLE" | "THEAD" | "TBODY" | "TFOOT" | "CAPTION" => row = true,
                "P" | "H1" | "H2" | "H3" | "H4" | "H5" | "H6" if exit => para = true,
                _ => {}
            }
            if !matches!(name, "TD" | "TH") {
                block = true;
            }
        };
        // 앞 글에서 빠져나온 조상들(둘의 공통 조상 아래)
        for k in ups(from).into_iter().take_while(|k| !to_ups.contains(k)) {
            look(k, true);
        }
        // 둘 사이의 노드들: 이 글의 조상(들어가는 블록)과 통째로 지나는 것
        for k in from + 1..to {
            look(k, false);
        }
        match () {
            _ if para => "\n\n".into(),
            _ if cell && !row && !block => "\t".into(),
            _ if block || row || cell => "\n".into(),
            _ => "\n".repeat(brs.min(4)),
        }
    };
    let tb = &d.text_boxes;
    for k in 0..tb.layout_index.len() {
        let li = tb.layout_index[k];
        let Some(&ni) = d.layout.node_index.get(li) else { continue };
        let full = d.layout.text.get(li).map(|&i| s(i)).unwrap_or("");
        let (start, len) = (*tb.start.get(k).unwrap_or(&0), *tb.length.get(k).unwrap_or(&0));
        let txt: String = full.chars().skip(start).take(len).collect();
        let Some(b) = tb.bounds.get(k).filter(|b| b.len() >= 4).map(|b| css(b)) else { continue };
        // 의사 요소의 글(목록 표지, `::before`·`::after`의 content)은 살아 있는 페이지에서 고를 수도 찾을 수도 없다: 글자 층에 두지 않고 찾기 흐름에도 넣지 않는다(AI 본문은 그대로).
        // 두면 복사본에서만 찾히고, 링크 뒤의 절대 배치 표지(MDN 바깥 링크의 폭 0인 `::after`)처럼 글자 상자 차례에서 앞 글과 링크 글 사이에 끼어 찾기 흐름을 끊었다.
        // 첫 글자(`::first-letter`)는 문서의 글이라 찾고 고른다: 빼면 첫 낱말이 첫 글자 없이 남아 찾지 못했다(드롭 캡 문단의 첫 낱말)
        let first_letter = node_name(ni) == "::first-letter";
        let pseudo = node_name(ni).starts_with("::") && !first_letter;
        if let Some(pli) = parent(ni).and_then(|p| lay_of_node.get(&p)) {
            if hidden(*pli) {
                run_cut |= !pseudo && !txt.trim().is_empty();
                continue;
            }
        }
        if txt.trim().is_empty() || b[2] < 1.0 || b[3] < 1.0 || b[1] > max_h {
            if txt.trim().is_empty() {
                run_space |= !pseudo && !txt.is_empty();
            } else {
                run_cut |= !pseudo;
            }
            continue;
        }
        let flat = txt.replace('\n', " ");
        let arrow = text_hot(&mut hot, li, rect4(&b));
        let block = *block_cache.entry(li).or_insert_with(|| block_of(ni));
        // 띄운 첫 글자(`float`, 표시가 `block`이 된다)는 찾기가 뒤의 글과 끊어 읽는다: 그 자체가 찾기 블록이다
        let find_block = if first_letter && style(li).0 != "inline" { Some(ni) } else { block.map(|(bn, _, _)| bn) };
        let owner = owners.get(ni).copied().flatten();
        let join = match run {
            Some((pli, pni, pend, pws, pafter, pblock, powner, (pnl_box, pnl_tail))) if !run_cut && find_block.is_some() && pblock == find_block && powner == owner => {
                let nl = |t: &str| t.contains('\n') && keeps_breaks(li);
                let gap = if pli == li {
                    let g: String = full.chars().skip(pend).take(start.saturating_sub(pend)).collect();
                    (pend <= start && !pnl_box && !nl(&g)).then(|| g.chars().any(char::is_whitespace))
                } else {
                    let head: String = full.chars().take(start).collect();
                    between(pni, ni).filter(|_| !pnl_box && !pnl_tail && !nl(&head)).map(|ws| ws || pafter || head.ends_with(char::is_whitespace))
                };
                match gap {
                    None => 0,
                    Some(_) if pws || txt.starts_with(char::is_whitespace) => 1,
                    Some(ws) => 1 + u8::from(ws || run_space),
                }
            }
            _ => 0,
        };
        if !pseudo {
            let after_ws = full.chars().nth(start + len).is_some_and(char::is_whitespace);
            let nl = (keeps_breaks(li) && txt.ends_with('\n'), keeps_breaks(li) && full.chars().skip(start + len).any(|c| c == '\n'));
            let sep = match run {
                Some(r) if join == 0 => sep_between(r.1, ni),
                _ => String::new(),
            };
            run = Some((li, ni, start + len, txt.ends_with(char::is_whitespace), after_ws, find_block, owner, nl));
            (run_space, run_cut) = (false, false);
            if let Some(pin) = owner { pins.borrow_mut()[pin].texts.push(texts.len()); }
            let nosel = cursor_known && sv(li, ST_USER_SELECT) == "none";
            texts.push(TextRect { x: r1(b[0]), y: r1(b[1]), w: r1(b[2]), h: r1(b[3]), text: flat.clone(), arrow, join, nosel, sep, title: title_of(ni) });
        }
        // 폭이 2 CSS px 이하인 상자(화면에서 숨기는 1px 상자: 위키백과의 건너뛰기 링크, sr-only)에서는 줄바꿈이 레이아웃의 줄이 아니라
        // 글자(라틴 글자는 낱말)마다 억지로 생긴다. 그 상자 안의 글자 상자들은 줄을 바꾸지 않고 잇는다: 같은 글자 노드에서 바로 이어진 상자는
        // 사이 없이(원문에 공백이 없었다), 그 밖에는 공백 하나로. 상자의 위치도 쓰지 않는다(첫 상자만 원래 자리에 있다).
        // 보이는 글자는 그렇게 좁은 상자에 담기지 않는다: 좁게 보이는 세로 글 칸(한 자씩 `<br>`로 줄을 바꾼 한글 칸 …)은 몇 px라도 그보다 넓어
        // 줄바꿈을 그대로 둔다(글자 높이에 견주면 그런 칸까지 잇게 된다). 스냅샷에는 clip 같은 잘라 내기 값이 없어 폭만 본다.
        // 그 상자가 블록이면(숨김 상자는 대개 position: absolute라 블록이 된다) innerText처럼 앞뒤에서 줄을 바꾼다: 절대 위치 상자는 뒤의 글과
        // 같은 높이에 놓여 높이로는 줄을 가를 수 없다. inline-block처럼 줄 안에 놓이는 상자는 높이로 가른다(첫 상자는 그 줄에 있다).
        let squeezed = block_cache.entry(li).or_insert_with(|| block_of(ni)).filter(|&(_, w, _)| w <= SQUEEZED_MAX_W).map(|(bn, _, inl)| (bn, inl));
        let same_squeezed = squeezed.is_some() && prev.is_some_and(|p| p.3 == squeezed);
        let joined = same_squeezed
            && prev.is_some_and(|(pli, pend, pws, _)| pli == li && pend == start && !pws)
            && !txt.starts_with(char::is_whitespace);
        let block_edge = squeezed.is_some_and(|(_, inl)| !inl) || prev.is_some_and(|p| p.3.is_some_and(|(_, inl)| !inl));
        // 한도를 넘은 뒤에도 끝까지 센다(본문이 얼마나 더 있는지 알리려고)
        let sep = match last_box {
            _ if joined => None,
            _ if same_squeezed => Some(' '),
            Some(_) if block_edge => Some('\n'),
            Some((py, ph)) if (b[1] - py).abs() > ph * 0.5 => Some('\n'),
            Some(_) => Some(' '),
            None => None,
        };
        let piece = flat.trim();
        if plain.len() < limits.text_bytes {
            if let Some(c) = sep {
                plain.push(c);
            }
            plain.push_str(piece);
        } else {
            text_capped = true;
        }
        text_total_chars += usize::from(sep.is_some()) + piece.chars().count();
        // 좁은 상자 안에서 이어지는 상자는 위치를 남기지 않는다: 그 뒤의 글자는 좁은 상자가 놓인 줄(첫 상자)과 견준다
        if !same_squeezed {
            last_box = Some((b[1], b[3]));
        }
        prev = Some((li, start + len, txt.ends_with(char::is_whitespace), squeezed));
        if let Some(a) = nearest_anchor(ni) {
            let inline_or_unknown = lay_of_node.get(&a).map(|&ali| style(ali).0 == "inline").unwrap_or(true);
            if inline_or_unknown {
                add_link(abs(attr(a, "href").unwrap_or("")), &b, a, li, &mut links);
            }
            let e = ai_text_by_anchor.entry(a).or_insert_with(|| {
                anchor_order.push(a);
                String::new()
            });
            if !e.is_empty() && !joined {
                e.push(' ');
            }
            e.push_str(flat.trim());
        }
    }
    // 이미지 같은 대체 요소 안의 인라인 앵커
    for (li, &ni) in d.layout.node_index.iter().enumerate() {
        if !matches!(node_name(ni), "IMG" | "svg" | "VIDEO" | "CANVAS" | "PICTURE") || hidden(li) {
            continue;
        }
        let Some(a) = nearest_anchor(ni) else { continue };
        if lay_of_node.get(&a).map(|&ali| style(ali).0 != "inline").unwrap_or(false) {
            continue;
        }
        if let Some(b) = d.layout.bounds.get(li).map(|b| css(b)) {
            add_link(abs(attr(a, "href").unwrap_or("")), &b, a, li, &mut links);
        }
    }
    links.truncate(MAX_LINKS);
    texts.truncate(MAX_TEXTS);
    // 최상위 문서의 iframe 상자와 주소: 다른 사이트 프레임 안(재생 단추 …)의 눌림을 되살린 페이지의 같은 프레임에 보낸다
    let mut frames: Vec<crate::store::FrameRect> = Vec::new();
    for (li, &ni) in d.layout.node_index.iter().enumerate() {
        if node_name(ni) != "IFRAME" || hidden(li) || frames.len() >= 50 {
            continue;
        }
        let (Some(b), Some(src)) = (d.layout.bounds.get(li).filter(|b| b.len() >= 4).map(|b| css(b)), abs(attr(ni, "src").unwrap_or(""))) else { continue };
        if b[2] >= 4.0 && b[3] >= 4.0 {
            frames.push(crate::store::FrameRect { x: r1(b[0]), y: r1(b[1]), w: r1(b[2]), h: r1(b[3]), src });
        }
    }

    let mut ai_links: Vec<AiLink> = Vec::new();
    let mut seen_ai: HashSet<String> = HashSet::new();
    let mut links_total = 0usize;
    for a in anchor_order {
        if let Some(href) = abs(attr(a, "href").unwrap_or("")) {
            let text = ai_text_by_anchor.remove(&a).unwrap_or_default();
            if seen_ai.insert(format!("{href}|{text}")) {
                links_total += 1;
                // 한도를 넘은 링크는 담지 않지만 수는 끝까지 센다
                if ai_links.len() < limits.links {
                    ai_links.push(AiLink { href, text: text.chars().take(160).collect() });
                }
            }
        }
    }

    let favicon = (0..n.name.len()).find_map(|ni| {
        if node_name(ni) != "LINK" {
            return None;
        }
        let rel = attr(ni, "rel")?.to_ascii_lowercase();
        if !rel.split_whitespace().any(|t| t == "icon") {
            return None;
        }
        abs(attr(ni, "href")?)
    });
    frame_links(snap, dpr, max_h, &mut links);
    let pins = pins.into_inner();
    let mut ordered: Vec<_> = pins.into_iter().enumerate().collect();
    if ordered.len() > 1 && !d.layout.paint_orders.is_empty() {
        let mut order = vec![0; ordered.len()];
        for (&ni, &paint) in d.layout.node_index.iter().zip(&d.layout.paint_orders) {
            if let Some(i) = attr(ni, marker).and_then(|v| v.parse::<usize>().ok()).and_then(|i| order.get_mut(i)) { *i = paint; }
        }
        ordered.sort_by_key(|(i, _)| order[*i]);
    }
    Extracted { layers: Layers { pins: ordered.into_iter().filter(|(i, _)| !failed.contains(i)).map(|(_, pin)| pin).collect(), links, texts, controls: Vec::new(), hot: cursor_known.then_some(hot), frames }, text: PageText { text: plain, links: ai_links }, favicon, text_total_chars, text_capped, links_total, closed_shadow, closed_hosts }
}

/// 같은 렌더러의 iframe 문서(스냅샷의 `documents[1..]`) 안의 링크: 그 iframe 상자에 잘린 사각형을 최상위 문서 좌표로 적는다(`frame`).
/// 스냅샷은 하위 문서의 상자를 그 문서 자신의 좌표로 준다(실측): iframe 내용 상자의 자리를 더하고 그 문서의 스크롤을 뺀다. 테두리 굵기는 스냅샷에 없어
/// iframe 상자와 그 문서 폭의 차이를 양쪽 테두리로 나눈다. 링크는 앵커마다 그 상자 하나로 적는다(줄마다 나누지 않는다). 다른 출처의 프레임(따로 떨어진 렌더러)은 스냅샷에 없다.
fn frame_links(snap: &Snapshot, dpr: f64, max_h: f64, links: &mut Vec<LinkRect>) {
    let s = |i: i64| -> &str { if i < 0 { "" } else { snap.strings.get(i as usize).map(String::as_str).unwrap_or("") } };
    let docs = &snap.documents;
    // 문서 번호 → (그 문서의 원점, 보이는 상자): 최상위 문서 좌표
    let mut place: HashMap<usize, ([f64; 2], [f64; 4])> = HashMap::new();
    place.insert(0, ([0.0, 0.0], [f64::MIN / 4.0, f64::MIN / 4.0, f64::MAX / 2.0, f64::MAX / 2.0]));
    for (di, d) in docs.iter().enumerate() {
        let Some(&(o, c)) = place.get(&di) else { continue };
        let lay: HashMap<usize, usize> = d.layout.node_index.iter().enumerate().map(|(li, &ni)| (ni, li)).collect();
        for (&ni, &k) in d.nodes.content_doc.index.iter().zip(&d.nodes.content_doc.value) {
            let (Some(b), Ok(k)) = (lay.get(&ni).and_then(|&li| d.layout.bounds.get(li)).filter(|b| b.len() >= 4), usize::try_from(k)) else { continue };
            let Some(child) = docs.get(k) else { continue };
            let b = [b[0] / dpr + o[0], b[1] / dpr + o[1], b[2] / dpr, b[3] / dpr];
            let edge = if child.content_w > 0.0 && child.content_w <= b[2] { ((b[2] - child.content_w) / 2.0).min(20.0) } else { 0.0 };
            let inner = [b[0] + edge, b[1] + edge, b[2] - 2.0 * edge, b[3] - 2.0 * edge];
            place.insert(k, ([inner[0] - child.scroll_x, inner[1] - child.scroll_y], intersect(c, inner)));
        }
    }
    for (di, d) in docs.iter().enumerate().skip(1) {
        let Some(&(o, c)) = place.get(&di) else { continue };
        let n = &d.nodes;
        let attr = |i: usize, name: &str| -> Option<&str> { n.attributes.get(i)?.chunks(2).find(|c| c.len() == 2 && s(c[0]) == name).map(|c| s(c[1])) };
        let base = url::Url::parse(s(d.base_url)).ok();
        for (li, &ni) in d.layout.node_index.iter().enumerate() {
            if n.name.get(ni).map(|&k| s(k)) != Some("A") {
                continue;
            }
            let Some(h) = attr(ni, "href").filter(|h| !h.trim_start().to_ascii_lowercase().starts_with("javascript:")) else { continue };
            let Some(href) = base.as_ref().and_then(|b| b.join(h).ok()).map(|u| u.to_string()) else { continue };
            let Some(b) = d.layout.bounds.get(li).filter(|b| b.len() >= 4) else { continue };
            let st = d.layout.styles.get(li);
            let g = |k: usize| st.and_then(|v| v.get(k)).map(|&i| s(i)).unwrap_or("");
            if g(1) == "hidden" || g(2) == "0" {
                continue;
            }
            let r = intersect(c, [b[0] / dpr + o[0], b[1] / dpr + o[1], b[2] / dpr, b[3] / dpr]);
            if r[2] < 2.0 || r[3] < 2.0 || r[1] > max_h {
                continue;
            }
            let short = |name: &str| attr(ni, name).unwrap_or("").chars().take(100).collect::<String>();
            links.push(LinkRect {
                x: r1(r[0]), y: r1(r[1]), w: r1(r[2]), h: r1(r[3]), href,
                new_tab: attr(ni, "target") == Some("_blank"),
                plain: true,
                rel: Some(short("rel")),
                rp: Some(short("referrerpolicy")),
                target: Some(short("target")),
                frame: true,
                fu: s(d.document_url).to_string(),
                title: attr(ni, "title").unwrap_or("").chars().take(512).collect(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 문자열 표: 0 html,1 BODY,2 A,3 href,4 /x,5 #text,6 inline,7 block,8 visible,9 1,10 hello,11 _blank,12 target
    fn snap() -> Snapshot {
        serde_json::from_value(json!({
            "strings": ["HTML","BODY","A","href","/x","#text","inline","block","visible","1","hello world","_blank","target","","LINK","rel","icon","/fav.png"],
            "documents": [{
                "baseURL": 13,
                "nodes": {
                    "parentIndex": [-1, 0, 1, 2, 0],
                    "nodeName": [0, 1, 2, 5, 14],
                    "attributes": [[], [], [3, 4, 12, 11], [], [15, 16, 3, 17]]
                },
                "layout": {
                    "nodeIndex": [1, 2, 3],
                    "styles": [[7, 8, 9], [6, 8, 9], [6, 8, 9]],
                    "bounds": [[0.0, 0.0, 100.0, 50.0], [10.0, 10.0, 50.0, 12.0], [10.0, 10.0, 50.0, 12.0]],
                    "text": [-1, -1, 10]
                },
                "textBoxes": { "layoutIndex": [2], "bounds": [[10.04, 10.0, 50.0, 12.0]], "start": [0], "length": [11] }
            }]
        })).unwrap()
    }

    #[test]
    fn extracts_link_text_and_favicon() {
        let e = extract(&snap(), 20000.0, "https://a.com/dir/", 1.0);
        assert_eq!(e.layers.texts.len(), 1);
        assert_eq!(e.layers.texts[0].text, "hello world");
        assert_eq!(e.layers.texts[0].x, 10.0);
        assert_eq!(e.layers.links.len(), 1);
        assert_eq!(e.layers.links[0].href, "https://a.com/x");
        assert!(e.layers.links[0].new_tab);
        assert_eq!(e.text.text, "hello world");
        assert_eq!(e.text.links, vec![AiLink { href: "https://a.com/x".into(), text: "hello world".into() }]);
        assert_eq!(e.favicon.as_deref(), Some("https://a.com/fav.png"));
    }

    #[test]
    fn retina_boxes_are_converted_to_css_pixels() {
        // 상자가 화면 픽셀(2배)로 오므로 글자 상자는 절반이 된다. 높이 상한도 CSS 픽셀 기준이다.
        let e = extract(&snap(), 20000.0, "https://a.com/dir/", 2.0);
        assert_eq!((e.layers.texts[0].x, e.layers.texts[0].w, e.layers.texts[0].h), (5.0, 25.0, 6.0));
        assert_eq!((e.layers.links[0].x, e.layers.links[0].w), (5.0, 25.0));
        assert_eq!(extract(&snap(), 4.9, "https://a.com/dir/", 2.0).layers.texts.len(), 0);
    }

    #[test]
    fn zoomed_out_boxes_below_one_device_pixel_ratio_are_converted_too() {
        // 배율 1 화면에서 브라우저 쪽 확대 50%: devicePixelRatio 0.5, 상자는 CSS 픽셀의 절반으로 온다
        let e = extract(&snap(), 20000.0, "https://a.com/dir/", 0.5);
        assert_eq!((e.layers.texts[0].x, e.layers.texts[0].w, e.layers.texts[0].h), (20.1, 100.0, 24.0));
        assert_eq!((e.layers.links[0].x, e.layers.links[0].w), (20.1, 100.0));
        // 읽지 못한 값은 1로 본다
        for bad in [0.0, -1.0, f64::NAN] {
            assert_eq!(extract(&snap(), 20000.0, "https://a.com/dir/", bad).layers.texts[0].x, 10.0);
        }
    }

    #[test]
    fn drops_boxes_below_the_cap() {
        let e = extract(&snap(), 5.0, "https://a.com/", 1.0);
        assert!(e.layers.texts.is_empty() && e.layers.links.is_empty());
    }

    /// 한도에 걸려 본문·링크를 다 담지 못해도 전체 글자 수와 링크 수는 끝까지 센다(에이전트가 "더 있음"을 정확히 알린다).
    #[test]
    fn totals_are_counted_past_the_limits() {
        let tiny = Limits { text_bytes: 0, links: 0 };
        let e = extract_with(&snap(), 20000.0, "https://a.com/dir/", 1.0, tiny);
        assert!(e.text.text.is_empty() && e.text.links.is_empty(), "nothing fits under a zero limit");
        assert!(e.text_capped);
        assert_eq!(e.text_total_chars, "hello world".chars().count());
        assert_eq!(e.links_total, 1);
        // 한도 안이면 잘리지 않았다고 알린다
        let roomy = extract_with(&snap(), 20000.0, "https://a.com/dir/", 1.0, Limits::READ);
        assert!(!roomy.text_capped && roomy.text.text == "hello world" && roomy.text_total_chars == 11 && roomy.links_total == 1);
        // 저장용 한도는 예전 값 그대로다
        assert_eq!(Limits::SAVED, Limits { text_bytes: 200_000, links: 3000 });
    }

    /// 화면에서 숨긴 1px 상자(위키백과의 건너뛰기 링크)에서는 글자마다(라틴 글자는 낱말마다) 줄이 바뀐다: 본문에서는 한 줄로 잇는다.
    /// 보이는 글의 줄바꿈(좁은 문단)은 그대로 줄을 바꾼다.
    fn squeezed_snap() -> Snapshot {
        // 문자열 표: 0 HTML,1 BODY,2 A,3 href,4 #c,5 #text,6 inline,7 block,8 visible,9 1,10 본문으로 이동,11 "",12 P,13 Jump to search,14 alpha beta,15 #s
        serde_json::from_value(json!({
            "strings": ["HTML","BODY","A","href","#c","#text","inline","block","visible","1","본문으로 이동","","P","Jump to search","alpha beta","#s"],
            "documents": [{
                "baseURL": 11,
                "nodes": {
                    "parentIndex": [-1, 0, 1, 2, 1, 4, 1, 6],
                    "nodeName": [0, 1, 2, 5, 2, 5, 12, 5],
                    "attributes": [[], [], [3, 4], [], [3, 15], [], [], []]
                },
                "layout": {
                    "nodeIndex": [1, 2, 3, 4, 5, 6, 7],
                    "styles": [[7, 8, 9], [7, 8, 9], [6, 8, 9], [7, 8, 9], [6, 8, 9], [7, 8, 9], [6, 8, 9]],
                    "bounds": [[0.0, 0.0, 800.0, 600.0], [8.0, 7.0, 1.0, 1.0], [8.0, 7.0, 16.0, 120.0], [8.0, 7.0, 1.0, 1.0], [8.0, 7.0, 50.0, 60.0], [8.0, 40.0, 40.0, 40.0], [8.0, 40.0, 40.0, 40.0]],
                    "text": [-1, -1, 10, -1, 13, -1, 14]
                },
                "textBoxes": {
                    // 본 / 문 / 으 / "로 "(끝의 공백까지) / 이 / 동, Jump␠ / to␠ / search, alpha / beta(사이 공백은 상자 밖)
                    "layoutIndex": [2, 2, 2, 2, 2, 2, 4, 4, 4, 6, 6],
                    "bounds": [
                        [8.0, 7.0, 16.0, 18.0], [8.0, 27.0, 16.0, 18.0], [8.0, 47.0, 16.0, 18.0], [8.0, 67.0, 20.0, 18.0], [8.0, 87.0, 16.0, 18.0], [8.0, 107.0, 16.0, 18.0],
                        [8.0, 7.0, 40.0, 18.0], [8.0, 27.0, 18.0, 18.0], [8.0, 47.0, 50.0, 18.0],
                        [8.0, 40.0, 38.0, 18.0], [8.0, 60.0, 32.0, 18.0]
                    ],
                    "start": [0, 1, 2, 3, 5, 6, 0, 5, 8, 0, 6],
                    "length": [1, 1, 1, 2, 1, 1, 5, 3, 6, 5, 4]
                }
            }]
        })).unwrap()
    }

    #[test]
    fn text_squeezed_into_a_one_pixel_box_stays_on_one_line() {
        for dpr in [1.0, 2.0] {
            let e = extract_with(&squeezed_snap(), f64::MAX, "https://a.com/", dpr, Limits::READ);
            assert_eq!(e.text.text, "본문으로 이동\nJump to search\nalpha\nbeta", "dpr {dpr}");
            assert_eq!(e.text_total_chars, e.text.text.chars().count());
            let names: Vec<&str> = e.text.links.iter().map(|l| l.text.as_str()).collect();
            assert_eq!(names, ["본문으로 이동", "Jump to search"]);
            // 글자 레이어(동결 화면의 찾기·선택)는 상자마다 그대로다
            assert_eq!(e.layers.texts.len(), 11);
        }
    }

    /// 한 자씩 `<br>`로 줄을 바꾼 좁은 세로 칸(폭 `w` CSS px, 글자 높이 20): 가 / 나 / 다.
    fn column_snap(w: f64) -> Snapshot {
        // 문자열 표: 0 HTML,1 BODY,2 DIV,3 #text,4 BR,5 inline,6 block,7 visible,8 1,9 가,10 나,11 다,12 ""
        serde_json::from_value(json!({
            "strings": ["HTML","BODY","DIV","#text","BR","inline","block","visible","1","가","나","다",""],
            "documents": [{
                "baseURL": 12,
                "nodes": {
                    "parentIndex": [-1, 0, 1, 2, 2, 2, 2, 2],
                    "nodeName": [0, 1, 2, 3, 4, 3, 4, 3],
                    "attributes": [[], [], [], [], [], [], [], []]
                },
                "layout": {
                    "nodeIndex": [1, 2, 3, 5, 7],
                    "styles": [[6, 7, 8], [6, 7, 8], [5, 7, 8], [5, 7, 8], [5, 7, 8]],
                    "bounds": [[0.0, 0.0, 800.0, 600.0], [8.0, 8.0, w, 60.0], [8.0, 8.0, 16.0, 20.0], [8.0, 28.0, 16.0, 20.0], [8.0, 48.0, 16.0, 20.0]],
                    "text": [-1, -1, 9, 10, 11]
                },
                "textBoxes": {
                    "layoutIndex": [2, 3, 4],
                    "bounds": [[8.0, 8.0, 16.0, 20.0], [8.0, 28.0, 16.0, 20.0], [8.0, 48.0, 16.0, 20.0]],
                    "start": [0, 0, 0],
                    "length": [1, 1, 1]
                }
            }]
        })).unwrap()
    }

    /// 보이는 좁은 칸(글자보다 좁아 글자가 칸 밖으로 넘친다)의 진짜 줄바꿈은 그대로다. 글자 높이의 절반(10px)보다 좁아도 2px보다 넓으면 숨긴 상자가 아니다.
    /// 2px 이하로 짜부라뜨린 상자만 잇는다.
    #[test]
    fn a_narrow_visible_column_keeps_its_line_breaks() {
        for w in [3.0, 6.0, 9.0, 16.0] {
            let e = extract_with(&column_snap(w), f64::MAX, "https://a.com/", 1.0, Limits::READ);
            assert_eq!(e.text.text, "가\n나\n다", "width {w}");
        }
        // 레티나: 화면 픽셀 6은 CSS 3px다(숨긴 상자가 아니다). 화면 픽셀 4는 CSS 2px다(숨긴 상자다)
        assert_eq!(extract_with(&column_snap(6.0), f64::MAX, "https://a.com/", 2.0, Limits::READ).text.text, "가\n나\n다");
        assert_eq!(extract_with(&column_snap(4.0), f64::MAX, "https://a.com/", 2.0, Limits::READ).text.text, "가 나 다");
        // 레티나에서 150%로 본 페이지(devicePixelRatio 3): 화면 픽셀 3·6은 CSS 1·2px다(숨긴 상자다), 화면 픽셀 9는 CSS 3px다
        // (지금 열린 탭을 읽을 때도 이 배율로 나눈다: 1로 나누면 CSS 1px 상자가 3px로 보여 잇지 못한다)
        for w in [3.0, 6.0] {
            assert_eq!(extract_with(&column_snap(w), f64::MAX, "https://a.com/", 3.0, Limits::READ).text.text, "가 나 다", "width {w} at dpr 3");
            assert_eq!(extract_with(&column_snap(w), f64::MAX, "https://a.com/", 1.0, Limits::READ).text.text, "가\n나\n다", "width {w} at dpr 1");
        }
        assert_eq!(extract_with(&column_snap(9.0), f64::MAX, "https://a.com/", 3.0, Limits::READ).text.text, "가\n나\n다");
        for w in [0.0, 1.0, 2.0] {
            assert_eq!(extract_with(&column_snap(w), f64::MAX, "https://a.com/", 1.0, Limits::READ).text.text, "가 나 다", "width {w}");
        }
    }

    /// 커서를 담은 스냅샷: 손 모양 카드(둥근 8px) 속 글, 줄 안의 링크(밑줄 없음), 높이 0으로 접힌 메뉴 속 블록 링크, 어두운 바탕의 기본 단추,
    /// 고를 수 없는 글(`user-select: none`), 본문의 평범한 글.
    fn cursor_snap() -> Snapshot {
        // 스타일 칸: display, visibility, opacity, cursor, user-select, color, text-decoration-line, border-top-left-radius, overflow-x, overflow-y
        serde_json::from_value(json!({
            "strings": ["HTML","BODY","DIV","#text","A","href","/x","block","inline","visible","1","auto","pointer","default","none",
                "rgb(0, 0, 238)","rgb(0, 0, 0)","8px","0px","hidden","card","link","hidden item","BUTTON","b","P","nosel","","/m","inline-block","rgb(32, 33, 36)","plain words"],
            "documents": [{
                "baseURL": 27,
                "nodes": {
                    "parentIndex": [-1, 0, 1, 2, 1, 4, 1, 6, 7, 1, 9, 1, 11, 1],
                    "nodeName": [0, 1, 2, 3, 4, 3, 2, 4, 3, 23, 3, 25, 3, 3],
                    "attributes": [[], [], [], [], [5, 6], [], [], [5, 28], [], [], [], [], [], []]
                },
                "layout": {
                    "nodeIndex": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13],
                    "styles": [
                        [7, 9, 10, 11, 11, 16, 14, 18, 9, 9], [7, 9, 10, 11, 11, 16, 14, 18, 9, 9],
                        [7, 9, 10, 12, 11, 16, 14, 17, 9, 9], [7, 9, 10, 12, 11, 16, 14, 17, 9, 9],
                        [8, 9, 10, 12, 11, 15, 14, 18, 9, 9], [8, 9, 10, 12, 11, 15, 14, 18, 9, 9],
                        [7, 9, 10, 11, 11, 16, 14, 18, 19, 19],
                        [7, 9, 10, 12, 11, 15, 14, 18, 9, 9], [7, 9, 10, 12, 11, 15, 14, 18, 9, 9],
                        [29, 9, 10, 13, 11, 16, 14, 18, 9, 9], [29, 9, 10, 13, 11, 16, 14, 18, 9, 9],
                        [7, 9, 10, 11, 14, 16, 14, 18, 9, 9], [7, 9, 10, 11, 14, 16, 14, 18, 9, 9],
                        [7, 9, 10, 11, 11, 16, 14, 18, 9, 9]
                    ],
                    "bounds": [
                        [0.0, 0.0, 800.0, 600.0], [0.0, 0.0, 800.0, 600.0], [10.0, 10.0, 200.0, 100.0], [20.0, 20.0, 40.0, 18.0],
                        [10.0, 150.0, 30.0, 18.0], [10.0, 150.0, 30.0, 18.0], [300.0, 10.0, 200.0, 0.0], [300.0, 10.0, 200.0, 40.0], [300.0, 20.0, 80.0, 18.0],
                        [10.0, 200.0, 60.0, 30.0], [15.0, 205.0, 20.0, 18.0], [10.0, 300.0, 300.0, 20.0], [10.0, 300.0, 50.0, 18.0], [400.0, 300.0, 80.0, 18.0]
                    ],
                    "text": [-1, -1, -1, 20, -1, 21, -1, -1, 22, -1, 24, -1, 26, 31],
                    "blendedBackgroundColors": [-1, -1, -1, -1, -1, -1, -1, -1, -1, 30, -1, -1, -1, -1]
                },
                "textBoxes": {
                    "layoutIndex": [3, 5, 8, 10, 12, 13],
                    "bounds": [[20.0, 20.0, 40.0, 18.0], [10.0, 150.0, 30.0, 18.0], [300.0, 20.0, 80.0, 18.0], [15.0, 205.0, 20.0, 18.0], [10.0, 300.0, 50.0, 18.0], [400.0, 300.0, 80.0, 18.0]],
                    "start": [0, 0, 0, 0, 0, 0],
                    "length": [4, 4, 11, 1, 5, 11]
                }
            }]
        })).unwrap()
    }

    /// 커서가 둘레와 달라지는 자리만 적는다: 손 모양 카드는 카드 하나(그 안의 글은 따로 적지 않는다), 줄 안의 링크는 글줄마다(밑줄 색과 함께),
    /// 어두운 바탕의 기본 단추는 화살표로 반응만(밝게 칠한다). 높이 0으로 접힌 메뉴의 링크는 자리도 링크 앵커도 남기지 않는다.
    /// 글은 커서가 `auto`이고 고를 수 있을 때만 I자다.
    #[test]
    fn cursor_places_follow_the_live_cursor() {
        let e = extract(&cursor_snap(), 20000.0, "https://a.com/", 1.0);
        let hot = e.layers.hot.expect("the snapshot carries cursors");
        let brief: Vec<(f64, f64, &str, bool, Option<&str>, f64, bool)> =
            hot.iter().map(|h| (h.x, h.y, h.cur.as_str(), h.cue, h.line.as_deref(), h.round, h.dark)).collect();
        assert_eq!(
            brief,
            vec![
                (10.0, 10.0, "pointer", true, None, 8.0, false),
                (10.0, 200.0, "default", true, None, 0.0, true),
                (10.0, 150.0, "pointer", true, Some("rgb(0, 0, 238)"), 0.0, false),
            ]
        );
        let hrefs: Vec<&str> = e.layers.links.iter().map(|l| l.href.as_str()).collect();
        assert_eq!(hrefs, ["https://a.com/x"], "the folded menu's link is not a link anchor");
        let arrows: Vec<(&str, bool)> = e.layers.texts.iter().map(|t| (t.text.as_str(), t.arrow)).collect();
        assert_eq!(arrows, [("card", true), ("link", true), ("hidden item", true), ("b", true), ("nosel", true), ("plain words", false)]);
        // 커서를 청하지 않은 스냅샷(스타일 셋)이면 자리를 적지 않고(옛 복사본처럼 어림한다) 글은 모두 I자다
        let old = extract(&snap(), 20000.0, "https://a.com/dir/", 1.0);
        assert!(old.layers.hot.is_none() && old.layers.texts.iter().all(|t| !t.arrow));
        assert_eq!((cursor_shown("url(\"a.png\") 4 4, pointer"), cursor_shown("auto"), cursor_shown("url(a.png)")), ("pointer", "default", ""));
        assert_eq!((radius_px("50%", 40.0, 20.0), radius_px("9999px", 40.0, 20.0), radius_px("6px 3px", 40.0, 20.0)), (10.0, 10.0, 6.0));
    }

    /// `overflow: hidden` 헤더 밖으로 펼친 메뉴들의 스냅샷. 노드마다 (부모, 이름, 링크, display, cursor, overflow, position, transform, 상자, 글).
    /// 1) 배치되지 않은 헤더 속 절대 배치 메뉴, 2) 같은 헤더 속 고정 배치 메뉴, 3) 같은 헤더 속 흐름 속 메뉴, 4) 배치된(relative) 헤더 속 절대 배치 메뉴,
    /// 5) 변형된(transform) 헤더 속 고정 배치 메뉴. 메뉴는 모두 헤더 아래(헤더 상자 밖)에 놓인다.
    fn escaping_menus_snap() -> Snapshot {
        type N = (i64, &'static str, &'static str, &'static str, &'static str, &'static str, &'static str, &'static str, [f64; 4], &'static str);
        let header = |y: f64| [0.0, y, 800.0, 40.0];
        let panel = |x: f64, y: f64| [x, y + 40.0, 200.0, 100.0];
        let item = |x: f64, y: f64| [x, y + 40.0, 200.0, 30.0];
        let words = |x: f64, y: f64| [x, y + 45.0, 80.0, 18.0];
        let nodes: Vec<N> = vec![
            (-1, "HTML", "", "block", "auto", "visible", "static", "none", [0.0, 0.0, 800.0, 600.0], ""),
            (0, "BODY", "", "block", "auto", "visible", "static", "none", [0.0, 0.0, 800.0, 600.0], ""),
            (1, "DIV", "", "block", "auto", "hidden", "static", "none", header(0.0), ""),
            (2, "DIV", "", "block", "auto", "visible", "absolute", "none", panel(0.0, 0.0), ""),
            (3, "A", "/abs", "block", "pointer", "visible", "static", "none", item(0.0, 0.0), ""),
            (4, "#text", "", "block", "pointer", "visible", "static", "none", words(0.0, 0.0), "abs item"),
            (2, "DIV", "", "block", "auto", "visible", "fixed", "none", panel(300.0, 0.0), ""),
            (6, "A", "/fixed", "block", "pointer", "visible", "static", "none", item(300.0, 0.0), ""),
            (7, "#text", "", "block", "pointer", "visible", "static", "none", words(300.0, 0.0), "fixed item"),
            (2, "DIV", "", "block", "auto", "visible", "static", "none", panel(600.0, 0.0), ""),
            (9, "A", "/flow", "block", "pointer", "visible", "static", "none", item(600.0, 0.0), ""),
            (10, "#text", "", "block", "pointer", "visible", "static", "none", words(600.0, 0.0), "flow item"),
            (1, "DIV", "", "block", "auto", "hidden", "relative", "none", header(200.0), ""),
            (12, "DIV", "", "block", "auto", "visible", "absolute", "none", panel(0.0, 200.0), ""),
            (13, "A", "/abs-in-positioned", "block", "pointer", "visible", "static", "none", item(0.0, 200.0), ""),
            (14, "#text", "", "block", "pointer", "visible", "static", "none", words(0.0, 200.0), "abs hidden"),
            (1, "DIV", "", "block", "auto", "hidden", "static", "matrix(1, 0, 0, 1, 0, 0)", header(400.0), ""),
            (16, "DIV", "", "block", "auto", "visible", "fixed", "none", panel(0.0, 400.0), ""),
            (17, "A", "/fixed-in-transformed", "block", "pointer", "visible", "static", "none", item(0.0, 400.0), ""),
            (18, "#text", "", "block", "pointer", "visible", "static", "none", words(0.0, 400.0), "fixed hidden"),
        ];
        let mut strings: Vec<String> = Vec::new();
        let mut id = |v: &str| -> i64 {
            if let Some(i) = strings.iter().position(|x| x == v) {
                return i as i64;
            }
            strings.push(v.to_string());
            (strings.len() - 1) as i64
        };
        let base = id("");
        let (mut parent, mut name, mut attrs, mut styles, mut bounds, mut text) = (vec![], vec![], vec![], vec![], vec![], vec![]);
        let (mut tb_li, mut tb_b, mut tb_len) = (vec![], vec![], vec![]);
        for (li, &(p, n, href, display, cursor, overflow, position, transform, b, t)) in nodes.iter().enumerate() {
            parent.push(p);
            name.push(id(n));
            attrs.push(if href.is_empty() { vec![] } else { vec![id("href"), id(href)] });
            let st = [display, "visible", "1", cursor, "auto", "rgb(0, 0, 0)", "none", "0px", overflow, overflow, position, transform, "none", "none", "none", "auto"];
            styles.push(st.iter().map(|v| id(v)).collect::<Vec<_>>());
            bounds.push(b.to_vec());
            text.push(if t.is_empty() { -1 } else { id(t) });
            if !t.is_empty() {
                tb_li.push(li);
                tb_b.push(b.to_vec());
                tb_len.push(t.chars().count());
            }
        }
        let n = nodes.len();
        serde_json::from_value(json!({
            "strings": strings,
            "documents": [{
                "baseURL": base,
                "nodes": { "parentIndex": parent, "nodeName": name, "attributes": attrs },
                "layout": { "nodeIndex": (0..n).collect::<Vec<_>>(), "styles": styles, "bounds": bounds, "text": text, "blendedBackgroundColors": vec![-1; n] },
                "textBoxes": { "layoutIndex": tb_li, "bounds": tb_b, "start": vec![0; tb_len.len()], "length": tb_len }
            }]
        }))
        .unwrap()
    }

    /// `overflow`는 담는 블록이 그 상자 안에 있는 자손만 자른다: 배치되지 않은 헤더 밖으로 펼친 절대·고정 배치 메뉴의 링크는 링크 앵커와 손 모양 자리를 남긴다.
    /// 흐름 속 메뉴, 배치된 헤더 속 절대 배치 메뉴, 변형된 헤더 속 고정 배치 메뉴는 헤더에 잘려 아무것도 남기지 않는다.
    #[test]
    fn fixed_and_absolute_menus_escape_an_unpositioned_overflow_box() {
        let e = extract(&escaping_menus_snap(), 20000.0, "https://a.com/", 1.0);
        let hrefs: Vec<&str> = e.layers.links.iter().map(|l| l.href.as_str()).collect();
        assert_eq!(hrefs, ["https://a.com/abs", "https://a.com/fixed"]);
        let hot = e.layers.hot.expect("cursors");
        let hot: Vec<(f64, f64, f64, f64, &str)> = hot.iter().map(|h| (h.x, h.y, h.w, h.h, h.cur.as_str())).collect();
        assert_eq!(hot, [(0.0, 40.0, 200.0, 30.0, "pointer"), (300.0, 40.0, 200.0, 30.0, "pointer")]);
        assert!(holds_fixed("none", "none", "none", "layout paint", "auto") && holds_fixed("none", "none", "none", "none", "opacity, transform"));
        assert!(!holds_fixed("none", "none", "none", "size", "scroll-position") && !holds_fixed("", "", "", "", ""));
        assert!(holds_fixed("none", "none", "none", "none", "translate") && !holds_fixed("none", "none", "none", "none", "--menu-transform"));
    }

    #[test]
    fn empty_snapshot_is_safe() {
        let e = extract(&Snapshot::default(), 100.0, "https://a.com/", 1.0);
        assert!(e.layers.links.is_empty() && e.text.text.is_empty());
    }
}
