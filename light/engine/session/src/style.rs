//! `<link rel=stylesheet>`의 스타일시트: 가져와 문서의 시트 목록(`document.styleSheets`·`link.sheet`)에 올린다. 규칙은 보관만 하고 계단식에는 쓰지 않는다.
//!
//! 근거(확인일 2026-11-20): WHATWG HTML 4.2.4 link 요소("fetch and process the linked resource", load·error 이벤트), 4.6.7.18 "stylesheet" 링크 유형
//! (응답이 `text/css`가 아니면 실패), 4.12.1 "script-blocking style sheet"(파서가 넣은 시트가 오기 전에는 파서가 만난 스크립트를 실행하지 않는다),
//! CSSOM 6.1 CSSStyleSheet의 origin-clean 플래그(깨끗하지 않은 시트의 `cssRules`·`insertRule`·`deleteRule`은 SecurityError).
//!
//! 읽기 엔진의 비용 원칙(DESIGN 2.5·3.6): 문서와 같은 origin의 시트만 가져온다. 다른 origin의 시트는 브라우저에서도 페이지가 규칙을 읽을 수 없으므로
//! (origin-clean이 아니다) 바이트를 받지 않고 목록에만 올린다. 그래서 다른 origin 시트가 실제로는 없는 주소여도 이 엔진은 load를 보낸다(표준 이탈).
//! 같은 origin 시트도 한 문서에 `MAX_STYLESHEETS`개, 하나에 `MAX_STYLE_BYTES`바이트까지만 받고, 스크립트를 막는 시간은 `STYLE_BLOCK_US`까지다
//! (그 뒤에 온 시트는 그때 목록에 오른다). 요청은 다른 하위 요청과 같은 통로·동시 한도·읽기 기한을 쓴다. 시트 하나는 `STYLE_LOAD_LIMIT` 안에
//! 오지 않으면 실패(`error`)로 끝나 문서의 load를 더 미루지 않는다(브라우저에는 이 상한이 없다. 본문을 바꾸지 않는 자원이 읽기를 기한까지 붙잡지 않게 한다).
use crate::fetchcore::{mime_essence, Credentials, Dest, FetchCtx, FetchFail, FetchSpec, Mode, RedirectMode, Tainting};
use tabripple_read_model::dom::{Document, NodeKey};
use tabripple_read_model::extract::base_url;
use url::Url;

/// 한 문서에서 가져오는 같은 origin 스타일시트의 수. 넘는 것은 가져오지 않고 실패(`error`)로 둔다.
pub(crate) const MAX_STYLESHEETS: usize = 32;
/// 스타일시트 하나의 본문 상한.
pub(crate) const MAX_STYLE_BYTES: usize = 2 * 1024 * 1024;
/// 파서가 넣은 시트가 파서가 만난 스크립트를 막는 최대 시간(마이크로초). 넘으면 스크립트를 실행하고, 시트는 오는 대로 목록에 오른다.
/// 0.5초: 시트 연결의 TLS 맺기가 0.3~1초 걸리는 사이트(Hacker News)에서 1.5초로 두면 읽기가 25~76% 느려졌다. 스크립트가 시트를 읽는 페이지는 드물어
/// 늦은 시트를 끝까지 기다리기보다 읽기 시간을 지킨다.
pub(crate) const STYLE_BLOCK_US: u64 = 500_000;
/// 스타일시트 하나를 기다리는 최대 시간(요청이 차례를 기다린 시간 포함). 넘으면 그 시트는 실패로 끝나고 load를 더 미루지 않는다.
pub(crate) const STYLE_LOAD_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 링크 시트를 목록에 올리는 방식(JS `registerLinkSheet`의 두 번째 인자와 같은 번호).
#[derive(Debug)]
pub(crate) enum SheetBody {
    /// 같은 origin에서 받은 규칙 글자(origin-clean).
    Clean(String),
    /// 다른 origin의 시트: 목록에는 있지만 규칙은 읽을 수 없다.
    Opaque,
    /// 가져오지 못했다(요소에 `error`).
    Failed(String),
}

impl SheetBody {
    pub(crate) fn code(&self) -> f64 {
        match self {
            SheetBody::Clean(_) => 0.0,
            SheetBody::Opaque => 1.0,
            SheetBody::Failed(_) => 2.0,
        }
    }
}

/// 스타일시트 링크 하나: 요소, 가져올 주소, `crossorigin` 속성의 뜻(없으면 None, `use-credentials`면 Some(true)).
pub(crate) struct SheetLink {
    pub key: NodeKey,
    pub url: Url,
    pub crossorigin: Option<bool>,
}

/// `rel` 값의 토큰(ASCII 공백으로 나눈, 대소문자 무시)에 `stylesheet`가 있는가.
fn rel_has_stylesheet(rel: &str) -> bool {
    rel.split(|c: char| c.is_ascii_whitespace()).any(|t| t.eq_ignore_ascii_case("stylesheet"))
}

/// 문서에 붙은 HTML `link`가 스타일시트 링크이면 그 주소(문서 base URL로 푼다). `href`가 없거나 비었거나 http(s)가 아니면 None.
pub(crate) fn sheet_link(doc: &Document, doc_url: &Url, key: NodeKey) -> Option<SheetLink> {
    if !doc.is_connected(key) {
        return None;
    }
    let el = doc.element(key)?;
    if !rel_has_stylesheet(el.attr("rel")?) {
        return None;
    }
    let href = el.attr("href")?.trim();
    if href.is_empty() {
        return None;
    }
    let url = base_url(doc, doc_url).join(href).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let crossorigin = el.attr("crossorigin").map(|v| v.trim().eq_ignore_ascii_case("use-credentials"));
    Some(SheetLink { key, url, crossorigin })
}

/// 같은 origin 스타일시트를 가져온다. 리다이렉트로 다른 origin에 닿아 응답이 opaque가 되면 `Opaque`다.
pub(crate) async fn fetch_sheet(ctx: &FetchCtx, link: &SheetLink) -> SheetBody {
    let (mode, credentials) = match link.crossorigin {
        None => (Mode::NoCors, Credentials::Include),
        Some(true) => (Mode::Cors, Credentials::Include),
        Some(false) => (Mode::Cors, Credentials::SameOrigin),
    };
    let spec = FetchSpec {
        url: link.url.clone(),
        method: "GET".into(),
        headers: Vec::new(),
        body: None,
        mode,
        credentials,
        redirect: RedirectMode::Follow,
        dest: Dest::Style,
        expose_opaque_body: false,
        use_preflight: false,
        speculative: false,
        // 상한은 요청과 함께 보낸다: 중개자가 2MiB에서 읽기를 멈추므로 큰 응답이 통로 상한(32MiB)까지 쌓이거나 바이트 예산을 먹지 않는다
        max_bytes: Some(MAX_STYLE_BYTES),
    };
    let out = match ctx.fetch(spec).await {
        Ok(o) => o,
        Err(FetchFail::Network(m) | FetchFail::Channel(m)) => return SheetBody::Failed(m),
    };
    if out.tainting == Tainting::Opaque {
        return SheetBody::Opaque;
    }
    let url = &link.url;
    if !(200..=299).contains(&out.status) {
        return SheetBody::Failed(format!("{url}: HTTP status {}", out.status));
    }
    if out.body.len() > MAX_STYLE_BYTES {
        return SheetBody::Failed(format!("{url}: the style sheet is over the {MAX_STYLE_BYTES} byte limit"));
    }
    let ct = out.headers.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.as_str());
    let essence = ct.map(mime_essence).unwrap_or_default();
    // 형식이 적혀 있으면 text/css여야 한다(HTML "stylesheet" 링크 유형). 형식이 없는 응답은 받는다
    if !essence.is_empty() && essence != "text/css" {
        return SheetBody::Failed(format!("{url}: expected text/css but the server responded with {essence:?}"));
    }
    // 본문을 그대로 글자로 넘긴다(UTF-8이면 복사하지 않는다). 다른 문자 집합(@charset)은 해석하지 않고 UTF-8로 읽는다
    let mut body = out.body;
    if body.starts_with(&[0xef, 0xbb, 0xbf]) {
        body.drain(..3);
    }
    SheetBody::Clean(String::from_utf8(body).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stylesheet_keyword_is_one_of_the_rel_tokens_in_any_case() {
        assert!(rel_has_stylesheet("stylesheet"));
        assert!(rel_has_stylesheet(" Alternate\tSTYLESHEET "));
        assert!(!rel_has_stylesheet("preload"));
        assert!(!rel_has_stylesheet("stylesheets"));
        assert!(!rel_has_stylesheet(""));
    }
}
