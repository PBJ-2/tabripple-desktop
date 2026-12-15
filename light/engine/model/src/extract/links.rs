//! 링크 추출.
//!
//! 근거: WHATWG HTML 4.6(a·area의 href), 2.4.1·4.2.3(`base` 요소: 문서 순서로 처음 나오는 href 있는 base만 기준 주소),
//! WHATWG URL 표준(상대 주소 해석), 설계 문서 2.3·2.5의 계약.
//!
//! 계약: 기준 주소로 절대화한다. http·https·mailto·tel만 허용한다. 빈 주소, 같은 문서 안의 이동만 하는 링크(`#조각`),
//! 코드를 돌리는 주소(`javascript:` 등)는 뺀다. 라벨은 접근 가능한 이름(공백 접음). (주소, 라벨) 쌍으로 중복을 없앤다.
//! 문서 순서를 지키고 수집은 `max_links`에서 멈춘다. 주소가 `max_url_chars`를 넘는 링크는 버린다.
use super::name::Namer;
use super::walk::{Ev, Walker};
use crate::dom::{Document, NodeKey};
use html5ever::{local_name, ns};
use std::collections::HashSet;
use url::{Position, Url};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub href: String,
    pub text: String,
}

/// 응답 한도를 추출기에 알려 준다(기본값은 현재 helper 계약).
#[derive(Clone, Debug)]
pub struct LinkLimits {
    /// 수집하는 유효 고유 링크 수의 상한.
    pub max_links: usize,
    /// 라벨 글자 수 상한(넘치면 `…` 포함 이 길이로 줄인다).
    pub max_label_chars: usize,
    /// 주소 글자 수 상한(넘으면 링크를 버린다).
    pub max_url_chars: usize,
}

impl Default for LinkLimits {
    fn default() -> Self {
        LinkLimits { max_links: 5_000, max_label_chars: 200, max_url_chars: 2_000 }
    }
}

pub struct LinkResult {
    pub links: Vec<Link>,
    /// 수집 상한이 적용된 유효 고유 링크 수.
    pub total: usize,
}

/// 문서 순서로 처음 나오는 `href`가 있는 `base`로 정한 기준 주소(HTML의 "document base URL"). 없거나 해석할 수 없으면 문서 주소.
/// 기준 주소의 스킴은 걸러내지 않는다: `data:`·`mailto:` 같은 기준이면 상대 주소는 해석에 실패해 버려지고
/// (문서 주소로 몰래 바꿔 http 링크를 지어내지 않는다) 절대 주소만 남아 출력 스킴 규칙을 거친다.
pub fn base_url(doc: &Document, document_url: &Url) -> Url {
    for k in doc.descendants(doc.root()) {
        if doc.is_html(k, &local_name!("base")) {
            if let Some(h) = doc.attr(k, "href") {
                // 첫 번째 href 있는 base만 본다(해석에 실패하면 문서 주소를 쓴다)
                return document_url.join(h.trim()).unwrap_or_else(|_| document_url.clone());
            }
        }
    }
    document_url.clone()
}

/// 링크 주소를 계약대로 해석한다. 버려야 하면 None.
/// 기준 주소로 먼저 절대화한 뒤에 걸러낸다: `#조각`이라도 `<base>`가 다른 문서를 가리키면 그 문서의 링크다.
pub(crate) fn resolve_link(base: &Url, document_url: &Url, href: &str) -> Option<Url> {
    let href = href.trim_matches(|c: char| c.is_ascii_whitespace() || c.is_ascii_control());
    // 빈 주소는 계약대로 뺀다(링크가 아니라 자리 표시다)
    if href.is_empty() {
        return None;
    }
    let u = base.join(href).ok()?;
    match u.scheme() {
        "http" | "https" => {
            // 문서 자신 안에서 조각으로만 이동하는 링크(조각을 뺀 주소가 문서 주소와 같다)만 뺀다
            if u.fragment().is_some() && u[..Position::AfterQuery] == document_url[..Position::AfterQuery] {
                return None;
            }
            Some(u)
        }
        "mailto" | "tel" => Some(u),
        _ => None,
    }
}

/// `a[href]`·`area[href]`를 문서 순서로 모은다. 보이지 않는 곳의 링크는 뺀다.
pub fn extract_links(doc: &Document, document_url: &Url, limits: &LinkLimits) -> LinkResult {
    let base = base_url(doc, document_url);
    let namer = Namer::new(doc, limits.max_label_chars.saturating_sub(1).max(1));
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut links: Vec<Link> = Vec::new();
    let mut w = Walker::children_of(doc, doc.root(), false);
    while let Some(ev) = w.next() {
        let Ev::Enter { key, vis_hidden, .. } = ev else { continue };
        let Some(e) = doc.element(key) else { continue };
        if e.ns != ns!(html) || !matches!(&*e.local, "a" | "area") {
            continue;
        }
        let Some(href) = e.attr("href") else { continue };
        if vis_hidden {
            continue;
        }
        let Some(url) = resolve_link(&base, document_url, href) else { continue };
        if url.as_str().chars().count() > limits.max_url_chars {
            continue;
        }
        let text = link_label(&namer, key);
        if seen.insert((url.as_str().to_owned(), text.clone())) {
            links.push(Link { href: url.into(), text });
            if links.len() >= limits.max_links {
                break;
            }
        }
        // 링크 안의 링크는 없다. 내용은 이미 라벨로 읽었다.
        w.skip_children();
    }
    let total = links.len();
    LinkResult { links, total }
}

fn link_label(namer: &Namer<'_>, key: NodeKey) -> String {
    namer.name(key, true)
}
