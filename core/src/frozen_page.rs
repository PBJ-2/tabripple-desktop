//! 동결 화면 HTML 생성(스크립트 없음). 배치 계산(`plan`)과 문자열 만들기(`render`)를 나눈다.
//!
//! 겹침 순서(아래→위): 타일 < 오버레이 < 되살림 앵커(전체 크기. 그 안에 글자, 그 위에 커서 자리) < 링크 앵커.
//! - 링크가 아닌 곳을 누르면 전체 크기 앵커가 `<id>/revive`로 가고, 서버가 그 요청을 받아 되살린다(응답 204라 화면은 그대로).
//!   글자와 커서 자리는 그 앵커 안에 있어 그 위의 눌림도 앵커의 눌림이다.
//! - 마우스 커서는 살아 있는 페이지와 같게 보인다: 바탕은 화살표, 글자 위는 I자, 동결 때 손 모양이던 링크·단추·카드 자리는 손 모양(`Hot`).
//!   마우스를 올려도 칠하거나 밑줄을 긋지 않는다(살아 있는 사이트가 그렇게 반응하는지 모른다).
//! - 스크롤로 빈 구간에 가까워지면 `loading=lazy` 이미지가 `<id>/gap` 요청을 보내 서버가 알아챈다.
use crate::frozen_url::resource;
use crate::frozen_icon;
use crate::store::{Hot, Layers, Meta};
use std::collections::HashMap;
use std::fmt::Write;

/// 잘린 페이지 아래에 두는 빈 구간 높이(CSS px).
const GAP: i64 = 800;
/// 지연 로딩이 시작되는 거리(Chrome 기본 1250~3000px)보다 넉넉한 거리: 오버레이 가까이는 센티널을 두지 않는다.
const LAZY_SAFE: i64 = 3000;
const SENTINEL_STEP: i64 = 3000;

#[derive(Debug, PartialEq)]
pub struct Plan {
    pub total_h: i64,
    /// 오버레이가 차지하는 문서 구간(CSS px).
    pub overlay: Option<(i64, i64)>,
    /// 이미지가 없는 구간 (y, h).
    pub gaps: Vec<(i64, i64)>,
    /// 가까워지면 되살림을 알리는 지연 로딩 이미지의 y.
    pub sentinels: Vec<i64>,
}

pub fn plan(m: &Meta) -> Plan {
    let page_h = m.page_h as i64;
    let capped = m.full_h > m.page_h;
    let mut total_h = page_h + if capped { GAP } else { 0 };
    let overlay = m.overlay.as_ref().map(|o| {
        let h = (o.h as f64 * m.vw as f64 / o.w.max(1) as f64).round() as i64;
        (m.scroll_y, m.scroll_y + h)
    });
    if let Some((_, y1)) = overlay {
        total_h = total_h.max(y1);
    }
    // 저장 위치가 뷰포트 높이만큼 아래까지 닿을 수 있게: 위치가 잘리지 않게 한다
    total_h = total_h.max(m.scroll_y + m.vh);

    let mut gaps: Vec<(i64, i64)> = m.tiles.iter().filter(|t| !t.ok).map(|t| (t.y as i64, t.h as i64)).collect();
    let mut sentinels: Vec<i64> = Vec::new();
    if capped {
        // 오버레이가 덮은 부분은 뺀다
        let mut segs = vec![(page_h, total_h)];
        if let Some((o0, o1)) = overlay {
            segs = segs
                .into_iter()
                .flat_map(|(a, b)| {
                    let mut v = Vec::new();
                    if a < o0.min(b) { v.push((a, o0.min(b))); }
                    if o1.max(a) < b { v.push((o1.max(a), b)); }
                    v
                })
                .collect();
        }
        for (a, b) in segs {
            gaps.push((a, b - a));
            let mut y = a;
            while y < b {
                let near_overlay = overlay.is_some_and(|(o0, o1)| y > o0 - LAZY_SAFE && y < o1 + LAZY_SAFE);
                if !near_overlay {
                    sentinels.push(y);
                }
                y += SENTINEL_STEP;
            }
        }
    }
    // 실패한 타일 구간에도 센티널을 둔다(오버레이가 완전히 덮은 곳은 제외)
    for t in m.tiles.iter().filter(|t| !t.ok) {
        let (y0, y1) = (t.y as i64, (t.y + t.h) as i64);
        if !overlay.is_some_and(|(o0, o1)| y0 >= o0 && y1 <= o1) {
            sentinels.push(y0);
        }
    }
    Plan { total_h, overlay, gaps, sentinels }
}

pub(crate) fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

/// 동결 화면에서 눌러도 되는 링크 종류만 통과시킨다(javascript:·data: 등 제외).
pub fn link_allowed(href: &str) -> bool {
    let h = href.trim_start().to_ascii_lowercase();
    h.starts_with("http://") || h.starts_with("https://") || h.starts_with("mailto:") || h.starts_with("tel:")
}

/// 자리표시 화면이 보여 주는 제목: 받아 둔 제목, 없으면 원래 주소.
fn lazy_shown<'a>(title: Option<&'a str>, orig: &'a str) -> &'a str {
    title.filter(|t| !t.is_empty()).unwrap_or(orig)
}

/// 자리표시 화면 주소(`frozen_url::build_lazy`)의 문서가 탭 줄에 내는 제목(`render_lazy`의 `<title>`). 자리표시 화면이 아니면 None.
/// 되살린 기록 항목을 문서를 불러오지 않고 만들 때(`Inner::build_history`) 그 항목의 제목으로 쓴다: 뒤로 가기 목록에 불러온 것과 같은 제목이 보인다.
pub fn lazy_title(base: &str, url: &str) -> Option<String> {
    let p = crate::frozen_url::parse(base, url)?;
    let orig = p.orig.as_deref().filter(|_| p.lazy || p.post)?;
    Some(lazy_shown(p.title.as_deref(), orig).to_string())
}

/// 복사본 없이 되살린 탭의 자리표시 화면(스크립트 없음): 제목과 원래 주소만 보여 주고, 아무 데나 누르면 `<id>/revive?lz=1`로 가서 서버가 되살린다.
/// 탭을 열어 보는 것만으로도 컨트롤러가 되살리므로 이 화면은 눌러 보기 전까지의 모습이다.
/// 양식 전송(POST)의 결과였던 탭(`post`)은 열어 봐도 되살리지 않으므로, 누르면 무엇이 일어나는지 한 줄로 알린다.
/// 탭 줄의 제목은 그대로이고, 탭 아이콘은 `icon`(받아 둔 사이트 아이콘, 없으면 지구본)을 흐리게 점선 고리로 둘러 그린 것이다(`frozen_icon`).
pub fn render_lazy(base: &str, id: &str, title: Option<&str>, orig: &str, post: bool, icon: Option<&[u8]>) -> String {
    let shown = lazy_shown(title, orig);
    let note = if post { format!("<i>{}</i>", esc(POST_NOTE)) } else { String::new() };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><title>{tt}</title><link rel=\"icon\" href=\"{ic}\">\
<style>html,body{{margin:0;background:#fff}}a{{display:block;box-sizing:border-box;min-height:100vh;padding:32px;color:#555;\
font:14px/1.5 system-ui,sans-serif;text-decoration:none;word-break:break-all;cursor:pointer}}b{{display:block;margin-bottom:8px;color:#202124;font-size:20px}}\
i{{display:block;margin-top:16px;color:#202124;font-style:normal;word-break:keep-all}}</style>\
</head><body><a href=\"{href}?lz=1\"><b>{t}</b>{o}{note}</a></body></html>",
        t = esc(shown),
        tt = esc(shown),
        ic = frozen_icon::data_url(icon),
        href = esc(&resource(base, id, "revive")),
        o = esc(orig)
    )
}

/// 커서 자리의 CSS `cursor` 키워드로 쓸 수 있는 값(소문자와 `-`만). 저장된 값을 문서에 그대로 쓰지 않는다.
fn safe_cursor(c: &str) -> Option<&str> {
    (!c.is_empty() && c.len() <= 32 && c.chars().all(|ch| ch.is_ascii_lowercase() || ch == '-')).then_some(c)
}

/// 같은 자리인가를 견주는 열쇠(0.1px 단위: 스냅샷에서 읽은 자리는 모두 그렇게 반올림돼 있다).
fn rect_key(x: f64, y: f64, w: f64, h: f64) -> (i64, i64, i64, i64) {
    let k = |v: f64| (v * 10.0).round() as i64;
    (k(x), k(y), k(w), k(h))
}

/// 커서 자리를 적기 전의 옛 복사본: 동결 때 적은 눌러 볼 수 있는 것(`controls`)의 자리로 어림한다. 글자 칸은 I자, 그 밖(링크·단추·고르기 칸 …)은 손 모양과 반응.
fn hot_of_controls(controls: &[crate::controls::Control]) -> Vec<Hot> {
    use crate::controls::Kind;
    controls
        .iter()
        .map(|c| {
            let field = c.k == Kind::Text;
            Hot { x: c.x, y: c.y, w: c.w, h: c.h, cur: if field { "text" } else { "pointer" }.into(), cue: !field, line: None, round: 0.0, dark: false }
        })
        .collect()
}

/// 커서 자리 하나의 스타일: 손 모양이 아닌 커서만 스타일에 적는다(손 모양은 `.h`·`.l`이 맡는다).
/// 마우스를 올렸을 때의 반응(옅은 칠·밑줄)은 그리지 않는다: 살아 있는 사이트가 그렇게 반응하는지 알 수 없어, 지어낸 반응은 사이트에 없던 회색 칠로 보였다.
fn hot_look(h: &Hot) -> String {
    safe_cursor(&h.cur).filter(|c| *c != "pointer").map(|c| format!(";cursor:{c}")).unwrap_or_default()
}

/// 사본 화면에서 마우스를 올리면 오른쪽 아래에 나타나는 작은 단추의 이름과 설명. 누르면 이 탭을 되살리고 앞으로 얼리지 않는다(`SiteEvent::Keep`).
/// 이름은 메뉴 막대·오른쪽 클릭 메뉴의 항목과 같다(`settings_strings::KEEP_TAB`).
pub const KEEP_CHIP: &str = "이 탭 재우지 않기";
pub const KEEP_CHIP_HINT: &str = "이 탭을 다시 불러오고, 앞으로 사본으로 바꾸지 않아요.";

/// HTML 복사본(`site::FrozenSite::hybrid_display`)에 얹는 같은 단추의 id. 문서가 사이트의 것이라 클래스(`.k`)는 사이트의 요소와 겹칠 수 있어 이 id로만 가린다
/// (입력 기록 `cover::copy_rec_script`가 이 단추의 눌림을 알리지 않는다).
pub const HTML_KEEP_ID: &str = "__tr_keep";

/// HTML 복사본의 단추 모양: 이미지 복사본의 `.k`와 같다(마우스를 올려야 보이고 눌린다). 사이트의 스타일시트가 바꾸지 못하게 id 선택자에 모두 `!important`로 건다.
const HTML_KEEP_CSS: &str = "#__tr_keep{all:initial!important;position:fixed!important;z-index:2147483647!important;right:16px!important;bottom:16px!important;\
box-sizing:border-box!important;padding:8px 14px!important;border-radius:999px!important;background:#202124!important;color:#fff!important;\
font:13px/1.4 system-ui,sans-serif!important;text-decoration:none!important;cursor:pointer!important;box-shadow:0 1px 6px rgba(0,0,0,.35)!important;\
opacity:0!important;pointer-events:none!important;transition:opacity .15s!important}html:hover #__tr_keep{opacity:.92!important;pointer-events:auto!important}";

/// HTML 복사본의 `</body>` 앞에 넣을 "이 탭 재우지 않기" 단추와 그 스타일. HTML 복사본의 CSP는 인라인 `<style>`을 막으므로 이 응답의 CSP가 허용하는 `nonce`를 붙인다.
/// 단추는 화면을 연 뒤 입력 기록(`cover::copy_rec_script`)이 `<html>`의 마지막 자식으로 옮긴다(사이트의 body에 transform이 있어도 `position:fixed`가 뷰포트를 기준으로 하게).
pub fn html_keep_chip(base: &str, id: &str, nonce: &str) -> String {
    format!(
        "<style nonce=\"{}\">{HTML_KEEP_CSS}</style><a id=\"{HTML_KEEP_ID}\" draggable=\"false\" href=\"{}\" title=\"{}\">{}</a>",
        esc(nonce),
        esc(&resource(base, id, "keep")),
        esc(KEEP_CHIP_HINT),
        esc(KEEP_CHIP)
    )
}

/// POST 결과였던 탭의 자리표시 화면 안내.
pub const POST_NOTE: &str = "양식을 제출해서 연 페이지라서 자동으로 불러오지 않았어요. 이 화면을 누르면 제출한 내용은 다시 전송하지 않고, 이 주소만 새로 불러와요.";

/// `icon`: 동결할 때 받아 둔 사이트 아이콘 바이트(없으면 지구본). 탭 줄의 제목은 그대로이고, 아이콘은 흐리게 점선 고리와 함께 그려진다.
/// `note`: 양식 전송(POST) 결과의 복사본에 안내를 보인다. 복사본을 보면 곧바로 주소를 GET으로 불러오므로, 안내는 그 GET이 오류여서 복사본으로 돌아왔을 때만 붙는다.
pub fn render(base: &str, m: &Meta, layers: &Layers, plan: &Plan, icon: Option<&[u8]>, note: bool) -> String {
    let id = &m.id;
    let mut h = String::with_capacity(64 * 1024);
    let _ = write!(
        h,
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><title>{}</title><link rel=\"icon\" href=\"{}\">",
        esc(if m.title.is_empty() { &m.url } else { &m.title }),
        frozen_icon::data_url(icon)
    );
    let _ = write!(
        h,
        "<style>@font-face{{font-family:fit;src:url(data:font/ttf;base64,{FIT_FONT})}}@font-face{{font-family:fit0;src:url(data:font/ttf;base64,{FIT0_FONT})}}"
    );
    h.push_str(
        "html,body{margin:0;background:#fff}#p{position:relative;overflow:hidden}#p>*{position:absolute;display:block}\
img{left:0;user-select:none;-webkit-user-drag:none}.o{z-index:1}.r{z-index:2;left:0;top:0;width:100%;height:100%;cursor:default}.r>*,.zm>*{position:absolute;display:block}\
.t{color:transparent;white-space:pre;line-height:1;font-family:fit;cursor:text}.t.f{font-family:fit0}.t.a{pointer-events:none}.t.u{user-select:none}.h{cursor:pointer}\
.b{white-space:pre;font-size:0;line-height:0;pointer-events:none}.b>.t{position:relative;vertical-align:top;unicode-bidi:isolate}.b>.t:not(.a){pointer-events:auto}\
.j{font-size:0;line-height:0;white-space:pre;pointer-events:none}.l{z-index:4}.g{left:0;width:100%;background:#f2f2f2}.s{width:1px;height:1px}.pn{pointer-events:none}\
.k{position:fixed;z-index:10;right:16px;bottom:16px;box-sizing:border-box;padding:8px 14px;border-radius:999px;background:#202124;color:#fff;\
font:13px/1.4 system-ui,sans-serif;text-decoration:none;box-shadow:0 1px 6px rgba(0,0,0,.35);opacity:0;pointer-events:none;transition:opacity .15s}\
.k.n{bottom:72px}html:hover .k{opacity:.92;pointer-events:auto}",
    );
    // 이 문서의 스타일은 모두 `<head>`에 둔다: `#p` 안에 둔 `<style>`은 `#p>*{display:block}`에 걸려 그 CSS 글이 화면 맨 위에 글자로 그려졌다(사이트 메뉴 위에 영어 글자 목록)
    if !layers.pins.is_empty() {
        h.push_str("#p{overflow:clip}.track{pointer-events:none}.pin{display:block;overflow:hidden;pointer-events:auto}.pin[data-pass],.pin .sheet{pointer-events:none}.pin .l,.pin .h,.pin .t:not(.a){pointer-events:auto}.sheet,.sheet>*{position:absolute;display:block}");
    }
    // Keep both the pixels and their hit targets in the saved viewport while the real
    // scrollbar records the destination for revival. Full copies scroll their tiles normally.
    let viewport_only = plan.overlay.is_some() && !m.post && !m.tiles.iter().any(|t| t.ok);
    // Preserve the true scroll range. Once the last captured screen reaches the
    // viewport, hold its pixels and hit targets there until the live tab takes over.
    let capped = !viewport_only && !m.post && m.full_h > m.page_h && m.scroll_y + m.vh <= i64::from(m.page_h);
    if capped {
        let _ = write!(h, "body{{min-height:{}px}}#p[data-cap]{{position:sticky;top:min(0px,calc(100vh - {}px))}}", m.full_h, m.page_h);
    }
    h.push_str("</style></head><body>");
    // 양식 전송(POST)의 결과를 GET으로 불러 봤더니 오류였다: 눌러도 저절로 다시 전송하지 않는다는 것을 화면 아래에 알린다(자리표시 화면과 같은 문구). 눌림은 통과시킨다
    if m.post && note {
        let _ = write!(
            h,
            "<i style=\"position:fixed;z-index:9;left:0;right:0;bottom:0;box-sizing:border-box;padding:12px 16px;background:#fff;border-top:1px solid #dadce0;\
color:#202124;font:14px/1.5 system-ui,sans-serif;font-style:normal;word-break:keep-all;pointer-events:none\">{}</i>",
            esc(POST_NOTE)
        );
    }
    if viewport_only {
        let _ = write!(h, "<div aria-hidden=\"true\" style=\"width:{}px;height:{}px\"></div>", m.page_w, i64::from(m.full_h).max(plan.total_h));
        let _ = write!(h, "<div id=\"p\" data-viewport style=\"position:fixed;left:{}px;top:{}px;width:{}px;height:{}px\">", -m.scroll_x, -m.scroll_y, m.page_w, plan.total_h);
    } else if capped {
        let _ = write!(h, "<div id=\"p\" style=\"width:{}px;height:{}px\" data-cap=\"{}\">", m.page_w, m.page_h, m.page_h);
    } else {
        let _ = write!(h, "<div id=\"p\" style=\"width:{}px;height:{}px\">", m.page_w, plan.total_h);
    }
    for (i, t) in m.tiles.iter().enumerate().filter(|(_, t)| t.ok) {
        let _ = write!(
            h,
            "<img alt=\"\" draggable=\"false\" decoding=\"sync\" src=\"{}\" style=\"top:{}px;width:{}px;height:{}px\">",
            esc(&resource(base, id, &format!("t{i}"))), t.y, m.page_w, t.h
        );
    }
    // 안쪽 스크롤 칸(사이드바 메뉴 같은 것)이 그려진 자리와 그때 더 스크롤할 수 있던 방향. 보이지도 눌리지도 않는 표지다:
    // 복사본에는 그 칸의 가려진 내용이 없으므로 입력 기록(`cover::copy_rec_script`)이 그 위의 휠을 복사본 대신 되살린 페이지의 그 칸에 이어 준다.
    // 화면 높이의 40% 이상인 칸(사이드바·본문 칸·대화 목록 같은 배치의 칸)만: 글 속의 작은 스크롤 상자(코드 조각 …) 위를 지나며 페이지를 내리는 휠이 되살리지 않게.
    // 눌러야만 여는 복사본(양식 전송 결과를 GET으로 불러 봤더니 오류였다: 안내가 붙은 것)에는 두지 않는다: 휠로는 되살리지 않으니 그 위의 휠을 막으면 아무것도 움직이지 않는다(복사본이 스크롤한다)
    // 표지(`fp`)가 없는 칸(그것을 적기 전의 복사본)은 되살린 페이지에서 같은 칸인지 확인할 수 없어 휠을 이어 줄 수 없다: 두지 않는다(그 위의 휠은 복사본이 스크롤한다)
    let tall = m.vh as f64 * 0.4;
    let held = m.post && note;
    let mut pane_html = vec![String::new(); layers.pins.len() + 1];
    for (i, p) in m.fid.panes.iter().enumerate().filter(|(_, p)| !held && !p.fp.is_empty() && p.room.iter().any(|r| *r) && p.rect[3] >= tall) {
        let owner = layers.pins.iter().position(|pin| pin.panes.contains(&i)).map_or(0, |pin| pin + 1);
        let h = &mut pane_html[owner];
        let [u, d, l, r] = p.room.map(u8::from);
        let _ = write!(
            h,
            "<i class=\"pn\" data-i=\"{i}\" data-u=\"{u}\" data-d=\"{d}\" data-l=\"{l}\" data-r=\"{r}\" style=\"left:{}px;top:{}px;width:{}px;height:{}px\"></i>",
            p.rect[0], p.rect[1], p.rect[2], p.rect[3]
        );
    }
    for (y, gh) in &plan.gaps {
        let _ = write!(h, "<div class=\"g\" style=\"top:{y}px;height:{gh}px\"></div>");
    }
    if let Some((y0, y1)) = plan.overlay {
        let _ = write!(
            h,
            "<img class=\"o\" alt=\"\" draggable=\"false\" decoding=\"sync\" src=\"{}\" style=\"left:{}px;top:{y0}px;width:{}px;height:{}px\">",
            esc(&resource(base, id, "ov")), m.scroll_x, m.vw, y1 - y0
        );
    }
    for (i, y) in plan.sentinels.iter().enumerate() {
        let _ = write!(
            h,
            "<img class=\"s\" loading=\"lazy\" alt=\"\" src=\"{}\" style=\"top:{y}px\">",
            esc(&format!("{}?i={i}", resource(base, id, "gap")))
        );
    }
    // 되살림 앵커 안에 글자와 커서 자리를 둔다: 그 위의 눌림도 이 앵커의 눌림이라(기록이 없어도) 되살린다.
    // 글자는 I자 커서를 보이고 끌어 고를 수 있다(I자가 아니던 글자 `.a`는 마우스를 통과시킨다). 커서 자리(`.h`)는 글자 위에 놓인다:
    // 손 모양 링크·카드 속 글자와, 글자를 덮는 손 모양 덮개(카드 전체를 누르게 하는 링크)는 살아 있는 페이지에서도 손 모양이다
    let split = pin_layers(layers);
    let zoom = layer_zoom(m);
    let dsf = zoom.map_or(m.dpr, |(z, _)| m.dpr / z).round().max(1.0);
    for plane in 0..=layers.pins.len() {
        if let Some(pin) = plane.checked_sub(1).map(|i| &layers.pins[i]) {
            let [x,y,w,ph] = pin.rect;
            let (vx,vy) = (x-m.scroll_x as f64,y-m.scroll_y as f64);
            let position = if let Some([flow,top,end]) = pin.sticky {
                let _ = write!(h,"<div class=\"track\" style=\"left:{x}px;top:{flow}px;width:{w}px;height:{}px;z-index:5\">",(end-flow).max(ph));
                format!("position:sticky;top:{top}px")
            } else { format!("position:fixed;left:{vx}px;top:{vy}px;z-index:5") };
            let pass = if pin.pass { " data-pass" } else { "" };
            let (src,ix,iy,iw,ih) = match pin.crop {
                Some(i) => (format!("pin{i}"),x,y,w,ph),
                None => ("pins".to_owned(),m.scroll_x as f64,m.scroll_y as f64,m.vw as f64,m.vh as f64), // saved before per-pin crops
            };
            let _ = write!(h,"<div class=\"pin\"{pass} data-x=\"{x}\" data-y=\"{y}\" style=\"{position};width:{w}px;height:{ph}px;border-radius:{}px\"><div class=\"sheet\" style=\"left:{}px;top:{}px;width:{}px;height:{}px\"><img alt=\"\" draggable=\"false\" src=\"{}\" style=\"left:{}px;top:{}px;width:{}px;height:{}px\">",pin.radius,-x,-y,m.page_w,plan.total_h,esc(&resource(base,id,&src)),ix,iy,iw,ih);
            if pin.crop.is_none() && vy < 0.0 && pin.sticky.is_some() {
                let strip_y = layers.pins.iter().map(|p| p.rect[1]).fold(m.scroll_y as f64, f64::min).floor();
                let _ = write!(h,"<img alt=\"\" draggable=\"false\" src=\"{}\" style=\"left:{}px;top:{strip_y}px;width:{}px;height:{}px\">",esc(&resource(base,id,"pinstrip")),m.scroll_x,m.vw,m.scroll_y as f64-strip_y);
            }
        }
        h.push_str(&pane_html[plane]);
        let sticky = plane.checked_sub(1).is_some_and(|i| layers.pins[i].sticky.is_some());
        let layers = split.get(plane).unwrap_or(layers);
    let _ = write!(h, "<a class=\"r\" draggable=\"false\" href=\"{}\">", esc(&resource(base, id, "revive")));
    match zoom {
        Some((z, x)) => {
            let _ = write!(h, "<span class=\"zm\" style=\"zoom:{x}\">");
            text_layer(&mut h, &layers.texts, z, dsf);
            h.push_str("</span>");
        }
        None => text_layer(&mut h, &layers.texts, 1.0, dsf),
    }
    let fallback;
    let hot: &[Hot] = match &layers.hot {
        Some(v) => v,
        None => {
            fallback = hot_of_controls(&layers.controls);
            &fallback
        }
    };
    let links: Vec<_> = layers.links.iter().filter(|l| link_allowed(&l.href) && l.plain).collect();
    // 링크 앵커와 같은 자리의 커서 자리는 그 앵커가 맡는다(앵커가 위에 있어 그 자리에는 마우스가 닿지 않는다)
    let by_rect: HashMap<_, usize> = hot.iter().enumerate().map(|(i, x)| (rect_key(x.x, x.y, x.w, x.h), i)).collect();
    let mut taken = vec![false; hot.len()];
    let link_hot: Vec<Option<usize>> = links
        .iter()
        .map(|l| {
            let i = by_rect.get(&rect_key(l.x, l.y, l.w, l.h)).copied()?;
            taken[i] = true;
            Some(i)
        })
        .collect();
    for x in hot.iter().zip(&taken).filter(|(_, t)| !**t).map(|(x, _)| x) {
        let style = hot_look(x);
        let _ = write!(h, "<i class=\"h\" style=\"left:{}px;top:{}px;width:{}px;height:{}px{style}\"></i>", x.x, x.y, x.w, x.h);
    }
    h.push_str("</a>");
    for (l, li) in links.iter().zip(&link_hot) {
        // http(s) 링크의 눌림은 복사본 기록(`cover::copy_rec_script`)이 막고 되살린 페이지에서 그 링크를 누른다(`copy_link`). 이 앵커는 주소를 보여 주고,
        // 기록이 없거나 되살리지 못할 때 복사본에서 가는 길이다.
        // noreferrer: 동결 주소(`?u=` 원래 주소, 복사본 id)가 Referer로 링크 대상에 가지 않게 한다(새 탭이면 noopener도 함께 뜻한다)
        let target = if l.new_tab { " target=\"_blank\" rel=\"noopener noreferrer\"" } else { " rel=\"noreferrer\"" };
        // 링크 앵커는 손 모양이다. 같은 자리의 커서 자리가 다른 커서였으면 그 커서를 넘겨받는다
        let style = li.map(|i| hot_look(&hot[i])).unwrap_or_default();
        let title = if l.title.is_empty() { String::new() } else { format!(" title=\"{}\"", esc(&l.title)) };
        let _ = write!(
            h,
            "<a class=\"l\" href=\"{}\"{target}{title} style=\"left:{}px;top:{}px;width:{}px;height:{}px{style}\"></a>",
            esc(&l.href), l.x, l.y, l.w, l.h
        );
    }
        if plane > 0 { h.push_str("</div></div>"); }
        if sticky { h.push_str("</div>"); }
    }
    h.push_str("</div>");
    // 마우스를 올려야 보이는 단추: 평소에는 보이지 않고 눌림도 받지 않아 복사본의 모습과 눌러서 되살리는 동작은 그대로다. 안내가 아래에 깔리면 그 위로 올린다
    let _ = write!(
        h,
        "<a class=\"k{}\" draggable=\"false\" href=\"{}\" title=\"{}\">{}</a>",
        if m.post && note { " n" } else { "" },
        esc(&resource(base, id, "keep")),
        esc(KEEP_CHIP_HINT),
        esc(KEEP_CHIP)
    );
    h.push_str("</body></html>");
    h
}

/// Plane zero is the document. The rest follow their marked DOM ancestors.
fn pin_layers(source: &Layers) -> Vec<Layers> {
    if source.pins.is_empty() { return Vec::new(); }
    let mut planes = vec![Layers::default(); source.pins.len()+1];
    let distribute = |len: usize, field: fn(&crate::store::Pin) -> &[usize]| {
        let mut owner = vec![0; len];
        for (i, pin) in source.pins.iter().enumerate() {
            for &idx in field(pin) { if let Some(o) = owner.get_mut(idx) { *o = i+1; } }
        }
        owner
    };
    for (link,i) in source.links.iter().zip(distribute(source.links.len(), |p| &p.links)) { planes[i].links.push(link.clone()); }
    for (text,i) in source.texts.iter().zip(distribute(source.texts.len(), |p| &p.texts)) { planes[i].texts.push(text.clone()); }
    if let Some(hot) = &source.hot {
        for plane in &mut planes { plane.hot = Some(Vec::new()); }
        for (item,i) in hot.iter().zip(distribute(hot.len(), |p| &p.hot)) { planes[i].hot.as_mut().unwrap().push(item.clone()); }
    }
    planes
}

/// 글자 층의 글꼴(TrueType 2776바이트): 모든 글자(U+0000~U+10FFFF, cmap 형식 13)가 빈 글리프로 가고, 그 폭이 `ADV`의 폭(1/32em 단위)이며 위아래가 0.8em·0.2em이다.
/// 글자마다 폭을 알면 줄글의 폭이 정해져 `letter-spacing`으로 각 상자의 폭에 꼭 맞출 수 있다: 고른 글과 찾은 글의 칠이 스크린숏의 그 글자 상자 위에 놓인다.
/// 시스템 글꼴로는 글자 폭을 알 수 없어(스크립트 없는 문서) 상자 폭에 맞출 수 없었다. 글자는 투명하니 글리프가 없어도 된다.
/// 폭은 흔한 글꼴(Apple SD Gothic Neo·Helvetica·Georgia·system-ui·나눔고딕·Times)의 평균에 가깝다: 모든 글자의 폭이 같으면 한 상자 안의 글자가 고르게 퍼져,
/// 한글·공백·라틴 글자·숫자가 섞인 줄(또는 "Illinois"처럼 폭이 들쭉날쭉한 라틴 낱말)에서 찾은 글과 끌어 고른 글의 칠이 그 낱말에서 벗어났다.
/// fontTools `FontBuilder`(unitsPerEm 1024, 글리프 `.notdef`와 폭마다 빈 글리프 하나, 형식 13 묶음은 `ADV`의 칸마다, post 형식 3)로 만들었다.
const FIT_FONT: &str = concat!(
    "AAEAAAAKAIAAAwAgT1MvMkT4RJEAAAEoAAAAYGNtYXAAYj/vAAAB+AAACCxnbHlmAAAAAAAACmAAAAABaGVhZC2VU2AAAACsAAAANmhoZWEDNQNQAAAA5AAA",
    "ACRobXR4OiAAAAAAAYgAAABwbG9jYQAAAAAAAAokAAAAOm1heHAAHQACAAABCAAAACBuYW1l7C83fgAACmQAAABUcG9zdAADAAAAAAq4AAAAIAABAAAAAQAA",
    "bHBMxl8PPPUAAwQAAAAAAOc/iTQAAAAA5z+JNAAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMz/zMAAAQAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAcAAEAAAAc",
    "AAAAAAAAAAAAAgAAAAAAAAAAAAAAAAAAAAAAAwInAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwDA",
    "AAAAAAMz/zMAAAMzAM0AAAAAAAAAAAAAAAAAAAAgAAAAAAAAAGAAAACgAAAAwAAAAOAAAAEAAAABIAAAAUAAAAFgAAABgAAAAaAAAAHAAAAB4AAAAgAAAAIg",
    "AAACQAAAAmAAAAKAAAACoAAAAsAAAALgAAADAAAAA0AAAANgAAADgAAAA6AAAAPAAAAEAAAAAAAAAQADAAoAAAAMAA0AAAAACCAAAAAAAAAArAAAAAAAAAAf",
    "AAAAEAAAACAAAAAgAAAABQAAACEAAAAhAAAABwAAACIAAAAiAAAACQAAACMAAAAkAAAADwAAACUAAAAlAAAAGAAAACYAAAAmAAAAEwAAACcAAAAnAAAABAAA",
    "ACgAAAApAAAACAAAACoAAAAqAAAADAAAACsAAAArAAAAEAAAACwAAAAsAAAABQAAAC0AAAAtAAAACQAAAC4AAAAuAAAABQAAAC8AAAAvAAAACAAAADAAAAAw",
    "AAAAEAAAADEAAAAxAAAADAAAADIAAAA0AAAADwAAADUAAAA1AAAADgAAADYAAAA2AAAADwAAADcAAAA3AAAADgAAADgAAAA5AAAADwAAADoAAAA7AAAABgAA",
    "ADwAAAA+AAAAEAAAAD8AAAA/AAAADQAAAEAAAABAAAAAGQAAAEEAAABBAAAAEgAAAEIAAABCAAAAEQAAAEMAAABDAAAAEgAAAEQAAABEAAAAFAAAAEUAAABF",
    "AAAAEAAAAEYAAABGAAAADwAAAEcAAABIAAAAFAAAAEkAAABJAAAABgAAAEoAAABKAAAACwAAAEsAAABLAAAAEgAAAEwAAABMAAAADwAAAE0AAABNAAAAGAAA",
    "AE4AAABOAAAAFAAAAE8AAABPAAAAFQAAAFAAAABQAAAAEAAAAFEAAABRAAAAFQAAAFIAAABSAAAAEgAAAFMAAABTAAAADwAAAFQAAABUAAAAEAAAAFUAAABV",
    "AAAAFAAAAFYAAABWAAAAEgAAAFcAAABXAAAAGgAAAFgAAABYAAAAEgAAAFkAAABZAAAAEQAAAFoAAABaAAAAEAAAAFsAAABbAAAACAAAAFwAAABcAAAACwAA",
    "AF0AAABdAAAACAAAAF4AAABeAAAADwAAAF8AAABfAAAADgAAAGAAAABgAAAACgAAAGEAAABhAAAADQAAAGIAAABiAAAADwAAAGMAAABjAAAADAAAAGQAAABk",
    "AAAADwAAAGUAAABlAAAADQAAAGYAAABmAAAABwAAAGcAAABnAAAADgAAAGgAAABoAAAADwAAAGkAAABqAAAABQAAAGsAAABrAAAADQAAAGwAAABsAAAABQAA",
    "AG0AAABtAAAAFwAAAG4AAABuAAAADwAAAG8AAABvAAAADgAAAHAAAABxAAAADwAAAHIAAAByAAAACAAAAHMAAABzAAAACwAAAHQAAAB0AAAABwAAAHUAAAB1",
    "AAAADwAAAHYAAAB2AAAADQAAAHcAAAB3AAAAFQAAAHgAAAB5AAAADQAAAHoAAAB6AAAADAAAAHsAAAB7AAAACQAAAHwAAAB8AAAABQAAAH0AAAB9AAAACQAA",
    "AH4AAACfAAAAEAAAAKAAAACgAAAABQAAAKEAAAC2AAAADwAAALcAAAC3AAAABgAAALgAAAC/AAAADwAAAMAAAADWAAAAEwAAANcAAADXAAAAEAAAANgAAADe",
    "AAAAEwAAAN8AAADfAAAADwAAAOAAAAD2AAAADgAAAPcAAAD3AAAAEAAAAPgAAAD/AAAADgAAAQAAAAJPAAAAEAAAAlAAAAL/AAAADQAAAwAAABD/AAAAEAAA",
    "EQAAABH/AAAAGAAAEgAAAB//AAAAEAAAIAAAACAAAAAADQAAIAEAACABAAAAGwAAIAIAACACAAAADQAAIAMAACADAAAAGwAAIAQAACAEAAAACAAAIAUAACAF",
    "AAAABQAAIAYAACAGAAAAAgAAIAcAACAHAAAADwAAIAgAACAIAAAABQAAIAkAACAJAAAAAwAAIAoAACAKAAAAAQAAIAsAACAPAAAAEAAAIBAAACARAAAACQAA",
    "IBIAACASAAAADwAAIBMAACATAAAADQAAIBQAACAVAAAAGQAAIBYAACAWAAAACQAAIBcAACAXAAAADgAAIBgAACAbAAAABAAAIBwAACAfAAAACQAAICAAACAh",
    "AAAADwAAICIAACAjAAAACAAAICQAACAkAAAABQAAICUAACAlAAAADQAAICYAACAmAAAAGAAAICcAACAnAAAABQAAICgAACAvAAAAEAAAIDAAACAwAAAAGwAA",
    "IDEAACAxAAAAEAAAIDIAACAyAAAABAAAIDMAACAzAAAACQAAIDQAACA4AAAAEAAAIDkAACA6AAAABQAAIDsAACA7AAAAGAAAIDwAACCoAAAAEAAAIKkAACCp",
    "AAAAGAAAIKoAACCrAAAAEAAAIKwAACCsAAAAEgAAIK0AACGPAAAAEAAAIZAAACH/AAAAGAAAIgAAACRfAAAAEAAAJGAAACv/AAAAGAAALAAAAC5/AAAAEAAA",
    "LoAAADAAAAAAGAAAMAEAADABAAAAFAAAMAIAADACAAAAFgAAMAMAADALAAAAGAAAMAwAADAPAAAACAAAMBAAADD6AAAAGAAAMPsAADD7AAAABwAAMPwAAKTP",
    "AAAAGAAApNAAAKlfAAAAEAAAqWAAAKl/AAAAGAAAqYAAAKv/AAAAEAAArAAAANf/AAAAGAAA2AAAAPj/AAAAEAAA+QAAAPr/AAAAGAAA+wAAAP4PAAAAEAAA",
    "/hAAAP4fAAAAGAAA/iAAAP4vAAAAEAAA/jAAAP5PAAAAGAAA/lAAAP5vAAAADQAA/nAAAP8AAAAAEAAA/wEAAP9gAAAAGAAA/2EAAP/fAAAADQAA/+AAAP/n",
    "AAAAGAAA/+gAAP/uAAAADQAA/+8AAe//AAAAEAAB8AAAAfr/AAAAGwAB+wAAAf//AAAAEAACAAAAA///AAAAGAAEAAAAEP//AAAAEAAAAAAAAAAAAAAAAAAA",
    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEADYAAQAAAAAAAQADAAAAAQAAAAAAAgAHAAMAAwABBAkAAQAG",
    "AAoAAwABBAkAAgAOABBmaXRSZWd1bGFyAGYAaQB0AFIAZQBnAHUAbABhAHIAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
);

/// `FIT_FONT`의 글자 폭(1/32em 단위): (첫 코드 포인트, 폭). 각 칸은 다음 칸의 첫 코드 포인트 앞까지다. 글꼴의 cmap 묶음과 하나하나 같다.
/// 아스키는 글자마다 흔한 글꼴의 평균, 한글·한자·가나·전각 글자는 0.875em, 그 밖은 몇 무리로 어림한다.
const ADV: &[(u32, u8)] = &[
    (0x0, 19), (0x20, 8), (0x21, 10), (0x22, 12), (0x23, 18), (0x25, 28), (0x26, 22), (0x27, 7), (0x28, 11), (0x2A, 15), (0x2B, 19), (0x2C, 8),
    (0x2D, 12), (0x2E, 8), (0x2F, 11), (0x30, 19), (0x31, 15), (0x32, 18), (0x35, 17), (0x36, 18), (0x37, 17), (0x38, 18), (0x3A, 9), (0x3C, 19),
    (0x3F, 16), (0x40, 29), (0x41, 21), (0x42, 20), (0x43, 21), (0x44, 23), (0x45, 19), (0x46, 18), (0x47, 23), (0x49, 9), (0x4A, 14), (0x4B, 21),
    (0x4C, 18), (0x4D, 28), (0x4E, 23), (0x4F, 24), (0x50, 19), (0x51, 24), (0x52, 21), (0x53, 18), (0x54, 19), (0x55, 23), (0x56, 21), (0x57, 30),
    (0x58, 21), (0x59, 20), (0x5A, 19), (0x5B, 11), (0x5C, 14), (0x5D, 11), (0x5E, 18), (0x5F, 17), (0x60, 13), (0x61, 16), (0x62, 18), (0x63, 15),
    (0x64, 18), (0x65, 16), (0x66, 10), (0x67, 17), (0x68, 18), (0x69, 8), (0x6B, 16), (0x6C, 8), (0x6D, 27), (0x6E, 18), (0x6F, 17), (0x70, 18),
    (0x72, 11), (0x73, 14), (0x74, 10), (0x75, 18), (0x76, 16), (0x77, 24), (0x78, 16), (0x7A, 15), (0x7B, 12), (0x7C, 8), (0x7D, 12), (0x7E, 19),
    (0xA0, 8), (0xA1, 18), (0xB7, 9), (0xB8, 18), (0xC0, 22), (0xD7, 19), (0xD8, 22), (0xDF, 18), (0xE0, 17), (0xF7, 19), (0xF8, 17), (0x100, 19),
    (0x250, 16), (0x300, 19), (0x1100, 28), (0x1200, 19), (0x2000, 16), (0x2001, 32), (0x2002, 16), (0x2003, 32), (0x2004, 11), (0x2005, 8),
    (0x2006, 5), (0x2007, 18), (0x2008, 8), (0x2009, 6), (0x200A, 3), (0x200B, 19), (0x2010, 12), (0x2012, 18), (0x2013, 16), (0x2014, 29),
    (0x2016, 12), (0x2017, 17), (0x2018, 7), (0x201C, 12), (0x2020, 18), (0x2022, 11), (0x2024, 8), (0x2025, 16), (0x2026, 28), (0x2027, 8),
    (0x2028, 19), (0x2030, 32), (0x2031, 19), (0x2032, 7), (0x2033, 12), (0x2034, 19), (0x2039, 8), (0x203B, 28), (0x203C, 19), (0x20A9, 28),
    (0x20AA, 19), (0x20AC, 21), (0x20AD, 19), (0x2190, 28), (0x2200, 19), (0x2460, 28), (0x2C00, 19), (0x2E80, 28), (0x3001, 23), (0x3002, 26),
    (0x3003, 28), (0x300C, 11), (0x3010, 28), (0x30FB, 10), (0x30FC, 28), (0xA4D0, 19), (0xA960, 28), (0xA980, 19), (0xAC00, 28), (0xD800, 19),
    (0xF900, 28), (0xFB00, 19), (0xFE10, 28), (0xFE20, 19), (0xFE30, 28), (0xFE50, 16), (0xFE70, 19), (0xFF01, 28), (0xFF61, 16), (0xFFE0, 28),
    (0xFFE8, 16), (0xFFEF, 19), (0x1F000, 32), (0x1FB00, 19), (0x20000, 28), (0x40000, 19),
];

/// 글자 `c`의 `FIT_FONT` 폭(1/32em 단위).
fn adv32(c: char) -> u32 {
    let i = ADV.partition_point(|&(start, _)| start <= c as u32);
    u32::from(ADV[i.saturating_sub(1)].1)
}

/// 글자 층의 폭 없는 글꼴(TrueType 572바이트): 모든 글자가 폭 0인 빈 글리프 하나로 간다(위아래는 `FIT_FONT`와 같다). `ADV`로 폭을 셀 수 없는 글자 상자(`countable`이 아닌 것)가
/// 이 글꼴로 폭 0의 글을 그리고 상자 폭만큼 오른쪽 안쪽 여백을 둔다: 글꼴의 폭과 `letter-spacing`이 어떻게 들어갈지 셀 수 없는 글(크로미움이 글자 사이를 띄우지 않는
/// 아랍·시리아 문자처럼 이어 쓰는 글, 글자를 모아 그리는 인도계·타이 문자, 한 덩이로 그리는 이모지 연쇄 …)도 그 사각형이 스크린숏의 상자와 같다.
const FIT0_FONT: &str = concat!(
    "AAEAAAAKAIAAAwAgT1MvMkT4QmoAAAEoAAAAYGNtYXAAIQA0AAABkAAAAChnbHlmAAAAAAAAAcAAAAABaGVhZC2VU2AAAACsAAAANmhoZWEDNP81AAAA5AAA",
    "ACRobXR4AAAAAAAAAYgAAAAGbG9jYQAAAAAAAAG4AAAABm1heHAAAwACAAABCAAAACBuYW1lIgiebgAAAcQAAABXcG9zdAADAAAAAAIcAAAAIAABAAAAAQAA",
    "dbQ2L18PPPUAAwQAAAAAAOc/iTQAAAAA5z+JNAAAAAAAAAAAAAAAAwACAAAAAAAAAAEAAAMz/zMAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAEAAAAC",
    "AAAAAAAAAAAAAgAAAAAAAAAAAAAAAAAAAAAAAwAAAZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwDA",
    "AAAAAAMz/zMAAAMzAM0AAAAAAAAAAAAAAAAAAAAgAAAAAAAAAAAAAAAAAAEAAwAKAAAADAANAAAAAAAcAAAAAAAAAAEAAAAAABD//wAAAAEAAAAAAAAAAAAA",
    "AAAAAAAEADYAAQAAAAAAAQAEAAAAAQAAAAAAAgAHAAQAAwABBAkAAQAIAAsAAwABBAkAAgAOABNmaXQwUmVndWxhcgBmAGkAdAAwAFIAZQBnAHUAbABhAHIA",
    "AAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
);

/// 크로미움이 `FIT_FONT`로 한 코드 포인트를 글리프 하나(폭 `adv32`)로 그리고 그 뒤에 `letter-spacing`을 한 번 넣는 글자(양 끝을 넣은 범위).
/// 결합 부호(앞 글자와 합친 글자 하나로 그린다: e+◌́ → é), 폭 없는 글자(ZWJ·이음 표지·방향 표지·변이 선택자 …), 이어 쓰는 문자(아랍·시리아·응코·몽골 문자:
/// 글자 사이를 띄우지 않는다), 글자를 모아 그리는 문자(인도계·타이 문자, 옛한글 자모), 피부색·국기 같은 이모지 연쇄는 들지 않는다(실측: 크로미움 155).
const PLAIN: &[(u32, u32)] = &[
    (0x20, 0x7E), (0xA0, 0xAC), (0xAE, 0x2FF), (0x370, 0x482), (0x48A, 0x52F), (0x5D0, 0x5EA), (0x5F0, 0x5F4), (0x1E00, 0x1FFF), (0x2000, 0x200A),
    (0x2010, 0x2027), (0x202F, 0x205F), (0x2070, 0x20CF), (0x2100, 0x2BFF), (0x2E80, 0x2FDF), (0x3000, 0x3029), (0x3030, 0x303F), (0x3041, 0x3096),
    (0x309B, 0x30FF), (0x3105, 0x312F), (0x3131, 0x318E), (0x3190, 0x9FFF), (0xA000, 0xA48C), (0xAC00, 0xD7A3), (0xF900, 0xFAFF), (0xFE30, 0xFE6B),
    (0xFF01, 0xFFEE), (0x1F000, 0x1F1E5), (0x1F200, 0x1F3FA), (0x1F400, 0x1FAFF), (0x20000, 0x3134F),
];

/// `fit`이 폭을 셀 수 있는 글: 모든 글자가 `PLAIN`이다.
fn countable(text: &str) -> bool {
    text.chars().all(|c| {
        let i = PLAIN.partition_point(|&(first, _)| first <= c as u32);
        i > 0 && c as u32 <= PLAIN[i - 1].1
    })
}

/// 글자 층에 둘 글: 글자 층 글꼴로 그리지 못하는 글자를 바꾼다. 탭·줄 나눔(`\r`, U+2028·2029)은 공백(탭 자리로 건너뛰거나 줄을 바꾸지 않게),
/// 이모지 모양 선택자(U+FE0F)는 뺀다: 그 앞의 글자를 크로미움이 색 이모지 글꼴로 그려 폭을 셀 수 없었다(폭 없는 글꼴로도).
fn layer_text(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(['\t', '\r', '\u{2028}', '\u{2029}', '\u{FE0F}']) {
        return text.into();
    }
    text.chars()
        .filter(|&c| c != '\u{FE0F}')
        .map(|c| if matches!(c, '\t' | '\r' | '\u{2028}' | '\u{2029}') { ' ' } else { c })
        .collect::<String>()
        .into()
}

/// 글자 상자 하나를 글자 층 글꼴로 꼭 맞추는 값: 글자 크기(상자 높이), 글자 사이 간격(글자의 폭 `adv32`를 뺀 나머지를 고루 나눈다), 오른쪽 안쪽 여백, 흐름에서 차지하는 폭.
struct Fit {
    fs: f64,
    ls: Option<f64>,
    pad: f64,
    adv: f64,
}

/// 크로미움은 글 조각의 폭(글리프 폭과 간격의 float 합)을 1/64 화면 픽셀 단위로 올림하고 글꼴 크기는 0.01px로 내려 쓴다(실측). 그 반올림이 상자마다 쌓여,
/// 한 덩이로 이어진 긴 줄글(문법 색칠한 긴 코드 …)의 뒤쪽 상자가 흐름 속 자리(앞 상자들의 폭의 어림 합)에서 10px 넘게 밀렸다(누른 자리의 글은 4px까지만 봐준다).
/// 글자 크기는 화면 픽셀 단위(`dsf`: 화면 배율 1·2), 간격과 여백은 1/64px 단위로 골라 모든 값과 그 합이 정확히 나타나게 한다: 반올림이 없어 흐름 속 자리가 앞 폭들의 정확한 합이다.
/// 글자 크기가 화면 픽셀로 떨어지지 않으면 크로미움이 반올림한 글꼴의 위아래 높이가 줄 높이와 달라 사각형이 1px 위로 올라갔다(확대 단계의 복사본).
/// 간격을 내림해 남은 폭이 0.5px를 넘으면 그만큼 여백을 둔다(사각형은 상자 폭과 1/64px 안에서 같다).
/// 셀 수 없는 글(`countable`이 아닌 것)은 `ls`가 없다: 폭 없는 글꼴(`FIT0_FONT`)로 그리고 상자 폭을 모두 여백으로 둔다.
fn fit(w: f64, h: f64, text: &str, dsf: f64) -> Fit {
    let q64 = |v: f64| (v * 64.0).floor() / 64.0 + 0.0;
    let fs = (h * dsf).round().max(1.0) / dsf;
    if !countable(text) {
        let pad = ((w * 64.0).round() / 64.0).max(0.0);
        return Fit { fs, ls: None, pad, adv: pad };
    }
    let n = text.chars().count().max(1) as f64;
    let base = fs * f64::from(text.chars().map(adv32).sum::<u32>()) / 32.0;
    let ls = q64((w - base) / n);
    let drawn = base + n * ls;
    let pad = if w - drawn > 0.5 { q64(w - drawn) } else { 0.0 };
    Fit { fs, ls: Some(ls), pad, adv: drawn + pad }
}

/// 확대 단계(`Meta::zoom`, 100%가 아닌 것)의 복사본에서 글자 층을 담는 상자의 CSS `zoom`: 그 안의 배율이 화면 배율(1·2)과 float로 꼭 같아 `fit`의 값이 정확히 나타난다.
/// 크로미움은 확대 배율을 화면 배율에 곱한 float(1.1×2 …)로 그리므로 그대로 두면 모든 값이 1/64px로 떨어지지 않아 긴 줄글에서 반올림이 다시 쌓였다.
/// 반환: (확대 배율, `zoom` 값). 상자 안의 길이는 문서 CSS px에 확대 배율을 곱해 적는다.
fn layer_zoom(m: &Meta) -> Option<(f64, f32)> {
    let z = m.zoom.and_then(crate::frozen_url::zoom_factor).filter(|z| (z - 1.0).abs() > 1e-6)?;
    let dsf = (m.dpr / z).round().max(1.0);
    let (page, want) = ((z * dsf) as f32, dsf as f32);
    let mut x = (1.0 / z) as f32;
    for _ in 0..16 {
        let p = page * x;
        if p == want {
            break;
        }
        x = f32::from_bits(if p > want { x.to_bits() - 1 } else { x.to_bits() + 1 });
    }
    Some((z, x))
}

/// 0.01px로 반올림한다(-0은 0으로 적는다).
fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0 + 0.0
}

/// 글자 층(되살림 앵커 안): 투명한 글자를 스크린숏의 글자 상자 자리에 둔다(고르기·찾기·누른 자리의 글 `cover::copy_rec_script`).
/// 같은 찾기 흐름으로 이어지는 상자들(`TextRect::join`)은 절대 배치 상자(`.b`) 하나 안의 줄글로 둔다: 찾기는 절대 배치·inline-block 상자마다 끊어 읽으므로
/// 상자마다 따로 두면 줄이나 요소 경계를 넘는 낱말을 찾지 못한다. 그 안의 상자(`.t`)는 인라인이라 이어 읽히고, 한 줄에 흐르게(`white-space: pre`) 두어
/// 제자리는 흐름 속 자리(앞 상자들의 폭의 합)에서 `position: relative`로 옮긴다. 상자 사이의 공백은 크기 0의 글자로 넣어 자리를 바꾸지 않는다.
/// `.t`는 상자마다 하나라 그 사각형과 글은 예전과 같다(누른 자리의 글자 상자를 그대로 찾는다). `z`: 길이에 곱할 배율(`layer_zoom`, 그 밖에는 1).
fn text_layer(h: &mut String, texts: &[crate::store::TextRect], z: f64, dsf: f64) {
    let mut i = 0;
    while i < texts.len() {
        let end = (i + 1..texts.len()).find(|&k| texts[k].join == 0).unwrap_or(texts.len());
        let run = &texts[i..end];
        let (x0, y0) = (r2(run[0].x * z), r2(run[0].y * z));
        // 앞 흐름과의 사이(줄바꿈·탭): 크기 없는 글로 두어 상자 자리는 그대로이고 고른 글에만 든다. 글자 상자들은 흐름 밖(절대 배치)이라 크롬이 그 사이에 아무것도 넣지 않는다
        if !run[0].sep.is_empty() {
            let _ = write!(h, "<i class=\"j\">{}</i>", esc(&run[0].sep));
        }
        if run.len() > 1 {
            let _ = write!(h, "<span class=\"b\" style=\"left:{x0}px;top:{y0}px\">");
        }
        let mut flow = 0.0;
        for (k, t) in run.iter().enumerate() {
            let text = layer_text(&t.text);
            let Fit { fs, ls, pad, adv } = fit(t.w * z, t.h * z, &text, dsf);
            if k > 0 && t.join == 2 {
                h.push(' ');
            }
            let (x, y) = if run.len() == 1 { (x0, y0) } else { (r2(t.x * z - x0 - flow), r2(t.y * z - y0)) };
            let at = if run.len() == 1 || k > 0 { format!("left:{x}px;top:{y}px;") } else { String::new() };
            let cls = match (t.arrow, t.nosel) {
                (true, true) => " a u",
                (true, false) => " a",
                (false, true) => " u",
                (false, false) => "",
            };
            let (f, ls) = match ls {
                Some(ls) => ("", format!(";letter-spacing:{ls}px")),
                None => (" f", String::new()),
            };
            let pad = if pad > 0.0 { format!(";padding-right:{pad}px") } else { String::new() };
            let title = if t.title.is_empty() { String::new() } else { format!(" title=\"{}\"", esc(&t.title)) };
            let _ = write!(h, "<span class=\"t{cls}{f}\"{title} style=\"{at}font-size:{fs}px{ls}{pad}\">{}</span>", esc(&text));
            flow += adv;
        }
        if run.len() > 1 {
            h.push_str("</span>");
        }
        i = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{LinkRect, Overlay, TextRect, Tile};

    fn meta(full_h: u32, page_h: u32, scroll_y: i64, overlay: bool) -> Meta {
        Meta {
            id: "id1".into(), target_id: "T".into(), url: "https://a.com/".into(), title: "<제목>".into(), favicon: String::new(),
            ts: 0, scroll_x: 0, scroll_y, vw: 1000, vh: 800, dpr: 1.0, page_w: 1000, page_h, full_h,
            tiles: vec![Tile { y: 0, h: page_h, ok: true }], overlay: overlay.then_some(Overlay { w: 1000, h: 800 }), bytes: 0,
            fid: Default::default(), no_store: false, post: false, retired: None, hybrid: None, zoom: None,
        }
    }

    #[test]
    fn short_page_has_no_gap() {
        let p = plan(&meta(3000, 3000, 100, false));
        assert_eq!((p.total_h, p.gaps.len(), p.sentinels.len()), (3000, 0, 0));
    }

    #[test]
    fn capped_page_without_overlay_gets_gap_and_sentinels_from_the_cap() {
        let p = plan(&meta(40000, 20000, 0, false));
        assert_eq!(p.gaps, vec![(20000, 800)]);
        assert_eq!(p.sentinels, vec![20000]);
    }

    #[test]
    fn overlay_beyond_the_cap_keeps_sentinels_away_from_it() {
        let p = plan(&meta(40000, 20000, 30000, true));
        assert_eq!(p.overlay, Some((30000, 30800)));
        assert_eq!(p.total_h, 30800);
        assert_eq!(p.gaps, vec![(20000, 10000)]);
        assert_eq!(p.sentinels, vec![20000, 23000, 26000]);
        assert!(p.sentinels.iter().all(|&y| y <= 27000));
    }

    #[test]
    fn saved_position_stays_reachable_without_overlay() {
        let p = plan(&meta(40000, 20000, 30000, false));
        assert_eq!(p.total_h, 30800);
    }

    /// 양식 전송(POST) 결과의 복사본은 GET이 오류여서 돌아왔을 때(`note`)만 자리표시 화면과 같은 안내 문구를 보여 준다(새 문구를 만들지 않는다).
    /// 보통 복사본에는 어떤 경우에도 붙지 않는다. 안내는 눌림을 막지 않는다.
    #[test]
    fn a_post_copy_carries_the_existing_note_only_after_a_failed_get() {
        let mut m = meta(3000, 3000, 0, false);
        let plain = render("http://x.invalid/f/", &m, &Layers::default(), &plan(&m), None, true);
        assert!(!plain.contains(POST_NOTE));
        m.post = true;
        let quiet = render("http://x.invalid/f/", &m, &Layers::default(), &plan(&m), None, false);
        assert!(!quiet.contains(POST_NOTE), "the copy is only a bridge while the GET is under way");
        let post = render("http://x.invalid/f/", &m, &Layers::default(), &plan(&m), None, true);
        assert!(post.contains(&esc(POST_NOTE)) && post.contains("pointer-events:none") && !post.contains("<script"));
    }

    #[test]
    fn render_escapes_and_filters_links() {
        let m = meta(3000, 3000, 0, true);
        let layers = Layers {
            pins: Vec::new(),
            links: vec![
                LinkRect { x: 1.0, y: 2.0, w: 3.0, h: 4.0, href: "https://ok.com/?a=1&b=2".into(), new_tab: true, plain: true, rel: None, rp: None, target: None, frame: false, fu: String::new(), title: String::new() },
                LinkRect { x: 1.0, y: 2.0, w: 3.0, h: 4.0, href: "javascript:alert(1)".into(), new_tab: false, plain: true, rel: None, rp: None, target: None, frame: false, fu: String::new(), title: String::new() },
                LinkRect { x: 1.0, y: 2.0, w: 3.0, h: 4.0, href: "mailto:a@b.c".into(), new_tab: false, plain: true, rel: None, rp: None, target: None, frame: false, fu: String::new(), title: String::new() },
                LinkRect { x: 9.0, y: 2.0, w: 3.0, h: 4.0, href: "https://js.example/menu".into(), new_tab: false, plain: false, rel: None, rp: None, target: None, frame: false, fu: String::new(), title: String::new() },
            ],
            texts: vec![TextRect { x: 0.0, y: 0.0, w: 10.0, h: 10.0, text: "a<b>".into(), arrow: false, join: 0, nosel: false, sep: String::new(), title: String::new() }],
            controls: Vec::new(),
            hot: None,
            frames: Vec::new(),
        };
        let html = render("http://x.invalid/f/", &m, &layers, &plan(&m), None, false);
        assert!(html.contains(&format!("<title>{}</title>", esc("<제목>"))));
        assert!(html.contains("<link rel=\"icon\" href=\"data:image/svg+xml;base64,"));
        assert!(html.contains("href=\"https://ok.com/?a=1&amp;b=2\" target=\"_blank\" rel=\"noopener noreferrer\""));
        assert!(html.contains("href=\"mailto:a@b.c\" rel=\"noreferrer\""));
        assert!(html.contains("<meta name=\"referrer\" content=\"no-referrer\">"));
        assert!(!html.contains("javascript:"));
        // 스크립트가 맡은 링크는 앵커로 두지 않는다: 눌림은 되살림 앵커가 받아 되살린 페이지의 같은 것에 넘긴다
        assert!(!html.contains("js.example"));
        assert!(html.contains(">a&lt;b&gt;</span>"));
        assert!(html.contains("/id1/revive"));
        assert!(!html.contains("<script"));
    }

    /// 글자와 커서 자리는 되살림 앵커 안에 있다(그 위의 눌림도 되살린다). 바탕은 화살표, 글은 I자(I자가 아니던 글은 `.a`로 마우스를 통과시킨다).
    /// 링크 앵커와 같은 자리의 커서 자리는 앵커가 맡고 따로 그리지 않는다. 손 모양이 아닌 커서는 스타일로. 저장된 커서가 키워드 꼴이 아니면 쓰지 않는다.
    /// 마우스를 올렸을 때의 반응(옅은 칠·밑줄)은 어디에도 없다: 살아 있는 사이트에 없던 회색 칠로 보였다.
    /// 커서 자리가 없는 옛 복사본은 동결 때 적은 컨트롤로 어림한다(글자 칸은 I자, 그 밖은 손 모양).
    #[test]
    fn cursor_places_render_inside_the_revive_anchor() {
        use crate::controls::{Control, Kind};
        let m = meta(3000, 3000, 0, false);
        let link = LinkRect { x: 10.0, y: 150.0, w: 30.0, h: 18.0, href: "https://ok.com/".into(), new_tab: false, plain: true, rel: None, rp: None, target: None, frame: false, fu: String::new(), title: String::new() };
        let hot = |x: f64, cur: &str, cue: bool, line: Option<&str>, dark: bool| Hot { x, y: 150.0, w: 30.0, h: 18.0, cur: cur.into(), cue, line: line.map(String::from), round: 4.0, dark };
        let layers = Layers {
            pins: Vec::new(),
            links: vec![link],
            texts: vec![
                TextRect { x: 0.0, y: 0.0, w: 10.0, h: 10.0, text: "read".into(), arrow: false, join: 0, nosel: false, sep: String::new(), title: String::new() },
                TextRect { x: 0.0, y: 20.0, w: 10.0, h: 10.0, text: "btn".into(), arrow: true, join: 0, nosel: false, sep: String::new(), title: String::new() },
            ],
            controls: Vec::new(),
            hot: Some(vec![
                hot(10.0, "pointer", true, Some("rgb(0, 0, 238)"), false),
                hot(100.0, "default", true, None, true),
                hot(200.0, "text", false, None, false),
                hot(300.0, "x;}body{color:red", true, Some("red;}x{"), false),
                Hot { x: 0.0, y: 400.0, w: 1000.0, h: 600.0, cur: "pointer".into(), cue: true, ..Hot::default() },
            ]),
            frames: Vec::new(),
        };
        let html = render("http://x.invalid/f/", &m, &layers, &plan(&m), None, false);
        let anchor = html.find("<a class=\"r\"").unwrap();
        let close = html[anchor..].find("</a>").unwrap() + anchor;
        let inside = &html[anchor..close];
        assert!(inside.contains("<span class=\"t\" ") && inside.contains("<span class=\"t a\" "));
        assert!(html.contains(".r{z-index:2;left:0;top:0;width:100%;height:100%;cursor:default}") && html.contains(".t.a{pointer-events:none}"));
        assert!(html.contains("<a class=\"l\" href=\"https://ok.com/\" rel=\"noreferrer\" style=\"left:10px;top:150px;width:30px;height:18px\"></a>"));
        assert!(!inside.contains("left:10px;top:150px"), "the link anchor takes over the place at its rect");
        assert!(inside.contains("<i class=\"h\" style=\"left:100px;top:150px;width:30px;height:18px;cursor:default\"></i>"));
        assert!(inside.contains("<i class=\"h\" style=\"left:200px;top:150px;width:30px;height:18px;cursor:text\"></i>"));
        assert!(inside.contains("<i class=\"h\" style=\"left:300px;top:150px;width:30px;height:18px\"></i>"), "an odd cursor is dropped");
        assert!(inside.contains("<i class=\"h\" style=\"left:0px;top:400px;width:1000px;height:600px\"></i>"));
        assert!(!html.contains(":hover{background") && !html.contains("::after") && !html.contains("--u:"), "no invented hover tint or underline");
        assert!(!html.contains("color:red") && !html.contains("<script"));
        // 옛 복사본: 컨트롤로 어림한다
        let old = Layers {
            controls: vec![
                Control { k: Kind::Button, x: 5.0, y: 6.0, w: 70.0, h: 30.0, ..Control::default() },
                Control { k: Kind::Text, x: 5.0, y: 60.0, w: 200.0, h: 30.0, ..Control::default() },
            ],
            ..Layers::default()
        };
        let html = render("http://x.invalid/f/", &m, &old, &plan(&m), None, false);
        assert!(html.contains("<i class=\"h\" style=\"left:5px;top:6px;width:70px;height:30px\"></i>"));
        assert!(html.contains("<i class=\"h\" style=\"left:5px;top:60px;width:200px;height:30px;cursor:text\"></i>"));
    }

    /// 더 스크롤할 수 있던 화면 높이 40% 이상의 안쪽 칸만 그 자리에 보이지 않는 표지(`.pn`, 순번은 `Fidelity::panes`의 순번)를 남긴다.
    /// 표지(`fp`)가 없는 칸(그것을 적기 전의 복사본)은 되살린 페이지에서 그 칸을 확인할 수 없어 휠을 이어 줄 수 없다: 표지를 남기지 않는다(그 위의 휠은 복사본이 스크롤한다).
    #[test]
    fn scrollable_inner_panes_leave_invisible_markers_at_their_place() {
        use crate::store::Pane;
        let mut m = meta(3000, 3000, 1500, true);
        m.fid.panes = vec![
            Pane { sel: "#done".into(), rect: [0.0, 0.0, 50.0, 400.0], fp: "0badf00d".into(), ..Pane::default() },
            Pane { sel: "#code".into(), rect: [300.0, 2000.0, 600.0, 300.0], room: [false, true, false, false], fp: "0badf00d".into(), ..Pane::default() },
            Pane { sel: "#side".into(), y: 300, rect: [0.0, 1500.0, 270.0, 800.0], room: [true, true, false, false], fp: "0badf00d".into(), ..Pane::default() },
            Pane { sel: "#old".into(), y: 300, rect: [1000.0, 1500.0, 270.0, 800.0], room: [true, true, false, false], ..Pane::default() },
        ];
        let html = render("http://x.invalid/f/", &m, &Layers::default(), &plan(&m), None, false);
        assert_eq!(html.matches("class=\"pn\"").count(), 1);
        assert!(html.contains("<i class=\"pn\" data-i=\"2\" data-u=\"1\" data-d=\"1\" data-l=\"0\" data-r=\"0\" style=\"left:0px;top:1500px;width:270px;height:800px\"></i>"));
        assert!(html.contains(".pn{pointer-events:none}") && !html.contains("#side"));
        // 눌러야만 여는 복사본(POST 결과의 GET이 오류였다)에는 표지가 없다: 그 위의 휠은 복사본이 스크롤한다
        m.post = true;
        let held = render("http://x.invalid/f/", &m, &Layers::default(), &plan(&m), None, true);
        assert_eq!(held.matches("class=\"pn\"").count(), 0);
        // 안내가 없는 POST 결과 복사본은 보는 즉시 GET으로 되살리므로 표지가 그대로 있다
        let fresh = render("http://x.invalid/f/", &m, &Layers::default(), &plan(&m), None, false);
        assert_eq!(fresh.matches("class=\"pn\"").count(), 1);
    }

    /// 글자 층 글꼴의 cmap 묶음과 글리프 폭이 `ADV`와 하나하나 같다: 다르면 글자 층의 글이 상자 밖으로 흘러 누른 자리의 글과 찾은 글의 칠이 어긋난다.
    #[test]
    fn the_fit_font_draws_the_advances_the_layer_counts() {
        use base64::Engine;
        let f = base64::engine::general_purpose::STANDARD.decode(FIT_FONT).unwrap();
        let (u16_at, u32_at) = (|o: usize| u32::from(u16::from_be_bytes([f[o], f[o + 1]])), |o: usize| u32::from_be_bytes([f[o], f[o + 1], f[o + 2], f[o + 3]]));
        let table = |tag: &[u8]| (0..u16_at(4) as usize).map(|i| 12 + 16 * i).find(|&o| &f[o..o + 4] == tag).map(|o| u32_at(o + 8) as usize).unwrap();
        let (cmap, hmtx, upem) = (table(b"cmap"), table(b"hmtx"), u16_at(table(b"head") + 18));
        let sub = cmap + u32_at(cmap + 8) as usize;
        assert_eq!((u16_at(cmap + 2), u16_at(sub), upem), (1, 13, 1024), "one format 13 subtable, 1024 units per em");
        let groups: Vec<(u32, u32)> = (0..u32_at(sub + 12) as usize)
            .map(|g| sub + 16 + 12 * g)
            .map(|o| (u32_at(o), u16_at(hmtx + 4 * u32_at(o + 8) as usize) * 32 / upem))
            .collect();
        let want: Vec<(u32, u32)> = ADV.iter().map(|&(s, a)| (s, u32::from(a))).collect();
        assert_eq!(groups, want);
        assert_eq!((adv32('가'), adv32(' '), adv32('i'), adv32('W'), adv32('\u{10FFFF}')), (28, 8, 8, 30, 19));
    }

    /// 확대 단계마다 글자 층 상자의 `zoom`이 크로미움의 float 배율(확대 배율 × 화면 배율)을 화면 배율로 꼭 되돌린다: 그래야 1/64px 단위의 폭이 반올림 없이 쌓인다.
    #[test]
    fn the_zoomed_text_layer_draws_at_the_screen_scale() {
        for (step, z) in crate::frozen_url::ZOOM_STEPS {
            for dsf in [1.0, 2.0] {
                let mut m = meta(1000, 800, 0, false);
                (m.zoom, m.dpr) = (Some(step), z * dsf);
                match layer_zoom(&m) {
                    Some((zz, x)) => assert_eq!(((zz * dsf) as f32 * x, zz), (dsf as f32, z), "step {step} dsf {dsf}"),
                    None => assert_eq!(step, 100),
                }
            }
        }
    }

    /// 고정·sticky 조각(pin)이 있는 복사본의 스타일도 `<head>`에 있다: `#p` 안에 두면 `#p>*{display:block}`에 걸려 CSS 글이 화면 맨 위에 그려졌다.
    /// 잘린 긴 페이지의 스크롤 범위 스타일도 같다. 문서 본문(`<body>` 뒤)에는 `<style>`이 하나도 없다.
    #[test]
    fn copy_styles_live_in_the_head_even_with_pins() {
        use crate::store::Pin;
        let m = meta(40000, 20000, 0, false);
        let layers = Layers { pins: vec![Pin { rect: [0.0, 0.0, 1000.0, 60.0], radius: 0.0, ..Pin::default() }], ..Layers::default() };
        let html = render("http://x.invalid/f/", &m, &layers, &plan(&m), None, false);
        let body = &html[html.find("<body>").expect("body")..];
        assert!(html.contains("class=\"pin\"") && html.contains("data-cap="), "a pinned, capped copy: {html}");
        assert!(!body.contains("<style") && !body.contains("#p{"), "a style element inside the copy body: {body}");
        assert!(html[..html.find("<body>").unwrap()].contains(".pin{display:block"));
    }
}
