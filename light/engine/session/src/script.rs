//! 스크립트 요소 준비("prepare the script element")와 실행 방식 분류.
//!
//! 근거(확인일 2026-11-17): WHATWG HTML 4.12.1.1~4.12.1.2 "prepare the script element"(already started·parser-inserted·non-blocking 표지,
//! 종류 판정, `src` 해석과 오류 이벤트, 실행 방식 분기), 4.12.1 "JavaScript MIME type", 2.5.4 CORS settings attributes.
//! 파서가 만든 스크립트와 동적으로 삽입된 스크립트가 같은 함수를 지난다. 어디서 언제 실행할지는 로더가 정하고, 여기서는 "무엇을 어떤 방식으로"까지만 정한다.
use crate::modules::AddError;
use crate::state::{Limit, ScriptError, State};
use tabripple_read_model::dom::{mark, NodeKey};
use tabripple_read_model::extract::base_url;
use url::Url;

/// 준비된 스크립트가 실행되는 때.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exec {
    /// 파서 차단: 가져오고 실행할 때까지 파서가 멈춘다.
    Blocking,
    /// 문서 파싱이 끝난 뒤 문서 순서대로.
    Defer,
    /// 준비되는 대로.
    Async,
    /// 준비되는 대로 하되 만든 순서를 지킨다(동적으로 삽입된, `async`가 꺼진 스크립트).
    InOrder,
}

#[derive(Clone, Debug)]
pub struct ScriptJob {
    pub key: NodeKey,
    pub module: bool,
    /// 외부 스크립트의 주소(없으면 인라인).
    pub src: Option<Url>,
    /// 인라인 모듈의 소스(고전 인라인은 `Prepared::Inline`으로 바로 돌려준다).
    pub text: String,
    pub exec: Exec,
    /// 요청의 CORS 설정: `None`은 속성 없음(고전은 no-cors, 모듈은 anonymous), `Some(true)`는 use-credentials, `Some(false)`는 anonymous.
    pub crossorigin: Option<bool>,
    pub parser_inserted: bool,
    /// 오류·load 이벤트를 요소에 보내는가(외부 스크립트만 보낸다).
    pub external: bool,
}

#[derive(Debug)]
pub enum Prepared {
    /// 실행하지 않는다(이미 시작함·연결되지 않음·알 수 없는 종류·빈 스크립트).
    Nothing,
    /// 요소에 `error` 이벤트를 보낸다(빈 `src`, 해석할 수 없는 주소).
    ErrorEvent,
    /// 고전 인라인: 지금 바로 실행한다.
    Inline(String),
    Job(ScriptJob),
}

/// HTML의 "JavaScript MIME type"(essence 일치).
pub fn is_javascript_mime(essence: &str) -> bool {
    matches!(
        essence,
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

pub(crate) enum Kind {
    Classic,
    Module,
    ImportMap,
    Other,
}

pub(crate) fn kind_of(type_attr: Option<&str>, language: Option<&str>) -> Kind {
    let t = type_attr.map(|t| t.trim().to_ascii_lowercase());
    match t.as_deref() {
        None | Some("") => match language {
            None => Kind::Classic,
            Some(l) if l.trim().is_empty() => Kind::Classic,
            Some(l) => {
                if is_javascript_mime(&format!("text/{}", l.trim().to_ascii_lowercase())) {
                    Kind::Classic
                } else {
                    Kind::Other
                }
            }
        },
        Some("module") => Kind::Module,
        Some("importmap") => Kind::ImportMap,
        Some(t) => {
            // MIME type 매개변수는 허용하지 않는다(essence와 정확히 같을 때만)
            if is_javascript_mime(t) {
                Kind::Classic
            } else {
                Kind::Other
            }
        }
    }
}

/// 스크립트 요소 `k`를 준비한다. 시작해야 하면 "already started"를 켜고 무엇을 할지 돌려준다.
pub fn prepare_script(s: &mut State, k: NodeKey, parser_inserted: bool) -> Prepared {
    let marks = s.doc.mark_bits(k);
    if marks & mark::SCRIPT_STARTED != 0 {
        return Prepared::Nothing;
    }
    // HTML 이름 공간의 script만 실행한다(SVG script는 실행하지 않는다)
    if s.doc.element(k).is_none_or(|e| e.ns != html5ever::ns!(html)) || !s.doc.is_connected(k) {
        return Prepared::Nothing;
    }
    let src_attr = s.doc.attr(k, "src").map(str::to_owned);
    let text = if src_attr.is_none() { s.doc.text_content(k) } else { String::new() };
    if src_attr.is_none() && text.is_empty() {
        return Prepared::Nothing;
    }
    let kind = kind_of(s.doc.attr(k, "type"), s.doc.attr(k, "language"));
    let module = match kind {
        Kind::Other => return Prepared::Nothing,
        Kind::Module => true,
        Kind::ImportMap => {
            // HTML 4.12.1.1: import map은 인라인뿐이다(`src`가 있으면 error 이벤트). 모듈 지정자를 이미 푼 뒤에는 받지 않는다.
            s.doc.set_mark(k, mark::SCRIPT_STARTED);
            if src_attr.is_some() {
                return Prepared::ErrorEvent;
            }
            let base = base_url(&s.doc, &s.url);
            let map = s.import_map.clone();
            let result = if map.borrow().frozen {
                Err("an import map is added after module resolution started, so it is ignored".to_owned())
            } else {
                // 정규화한 항목은 문서 밖의 메모리라 문서와 같은 장부(`max_native_bytes`)에서 남은 자리만큼만 받는다
                let room = s.limits.max_native_bytes.saturating_sub(s.doc.native_bytes());
                let added = map.borrow_mut().add(&text, &base, room).map_err(|e| match e {
                    AddError::Invalid(m) => m,
                    AddError::OverBudget => {
                        s.trip(Limit::Memory);
                        "the import map is over the memory budget of this read".to_owned()
                    }
                });
                // 지도가 쥔 몫을 문서 장부에 올린다: 뒤따르는 문서 파싱·조각 파싱·DOM 변경이 모두 이 몫을 뺀 나머지만 쓴다
                let held = map.borrow().bytes();
                s.doc.set_external_bytes(held);
                added
            };
            if let Err(message) = result {
                if s.errors.len() < s.limits.max_script_errors {
                    s.errors.push(ScriptError { message: message.clone(), stack: String::new() });
                }
                // 진단도 콘솔의 크기 한도를 따른다(import map을 끝없이 틀리게 써서 콘솔을 불리지 못하게 한다)
                s.console_note("warn", &message);
            }
            return Prepared::Nothing;
        }
        // 모듈을 지원하므로 nomodule 스크립트는 실행하지 않는다
        Kind::Classic => {
            if s.doc.has_attr(k, "nomodule") {
                return Prepared::Nothing;
            }
            false
        }
    };
    s.doc.set_mark(k, mark::SCRIPT_STARTED);
    // HTML 4.12.1.1: 모듈 스크립트를 준비하는 순간부터 새 import map은 받지 않는다("acquiring import maps"가 거짓이 된다)
    if module {
        s.import_map.borrow_mut().frozen = true;
    }
    // 파서가 만든 스크립트는 force async가 꺼진다(생성 때 켜지지 않는다), 이미 켜져 있던 표지는 파서 삽입이면 지운다
    if parser_inserted {
        s.doc.clear_mark(k, mark::FORCE_ASYNC);
    }
    let has_async = s.doc.has_attr(k, "async");
    let force_async = s.doc.mark_bits(k) & mark::FORCE_ASYNC != 0;
    let crossorigin = s.doc.attr(k, "crossorigin").map(|v| v.trim().eq_ignore_ascii_case("use-credentials"));

    let src = match src_attr {
        None => None,
        Some(v) => {
            let v = v.trim();
            if v.is_empty() {
                return Prepared::ErrorEvent;
            }
            let base = base_url(&s.doc, &s.url);
            match base.join(v) {
                Ok(u) if matches!(u.scheme(), "http" | "https" | "data") => Some(u),
                _ => return Prepared::ErrorEvent,
            }
        }
    };
    if src.is_none() && !module {
        return Prepared::Inline(text);
    }
    let exec = if module {
        // 모듈: async 또는 force async면 준비되는 대로, 아니면 파서가 만든 것은 파싱 뒤 순서대로, 동적인 것은 순서를 지켜 준비되는 대로
        if has_async || force_async {
            Exec::Async
        } else if parser_inserted {
            Exec::Defer
        } else {
            Exec::InOrder
        }
    } else if parser_inserted && s.doc.has_attr(k, "defer") && !has_async {
        Exec::Defer
    } else if parser_inserted && !has_async {
        Exec::Blocking
    } else if has_async || force_async {
        Exec::Async
    } else {
        Exec::InOrder
    };
    let external = src.is_some();
    Prepared::Job(ScriptJob { key: k, module, src, text, exec, crossorigin, parser_inserted, external })
}

/// 문서 안의 `meta http-equiv="refresh"`: (지연 초, 이동할 주소). 주소가 없으면 같은 문서를 다시 읽는다는 뜻으로 `None`.
/// 근거: WHATWG HTML 4.2.5.3 "shared declarative refresh steps"의 content 파싱(숫자, 구분자, `url=`).
pub fn meta_refresh(doc: &tabripple_read_model::dom::Document, base: &Url) -> Option<(f64, Option<Url>)> {
    for k in doc.descendants(doc.root()) {
        if !doc.is_html(k, &html5ever::local_name!("meta")) {
            continue;
        }
        let is_refresh = doc.attr(k, "http-equiv").is_some_and(|v| v.trim().eq_ignore_ascii_case("refresh"));
        if !is_refresh {
            continue;
        }
        let Some(content) = doc.attr(k, "content") else { continue };
        return parse_refresh(content, base);
    }
    None
}

/// `<meta name=referrer content=…>`의 정책(HTML "meta referrer": 알아듣는 값을 가진 것 가운데 마지막이 이긴다).
pub fn meta_referrer_policy(doc: &tabripple_read_model::dom::Document) -> Option<crate::fetchcore::ReferrerPolicy> {
    let mut found = None;
    for k in doc.descendants(doc.root()) {
        if !doc.is_html(k, &html5ever::local_name!("meta")) || !doc.attr(k, "name").is_some_and(|v| v.trim().eq_ignore_ascii_case("referrer")) {
            continue;
        }
        if let Some(p) = doc.attr(k, "content").and_then(crate::fetchcore::ReferrerPolicy::parse_token) {
            found = Some(p);
        }
    }
    found
}

fn parse_refresh(content: &str, base: &Url) -> Option<(f64, Option<Url>)> {
    let c = content.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
    let digits_end = c.find(|ch: char| !(ch.is_ascii_digit() || ch == '.')).unwrap_or(c.len());
    let (num, rest) = c.split_at(digits_end);
    if num.is_empty() || num.starts_with('.') && num.len() == 1 {
        return None;
    }
    let delay: f64 = num.parse().ok()?;
    let rest = rest.trim_start_matches([' ', '\t', '\n', '\x0c', '\r', ';', ',']);
    if rest.is_empty() {
        return Some((delay, None));
    }
    let lower = rest.to_ascii_lowercase();
    let mut url_part = rest;
    if lower.starts_with("url") {
        let after = rest[3..].trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
        if let Some(v) = after.strip_prefix('=') {
            url_part = v.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
        }
    }
    let url_part = url_part.trim();
    let url_part = if let Some(q) = url_part.chars().next().filter(|c| *c == '"' || *c == '\'') {
        let inner = &url_part[1..];
        inner.split(q).next().unwrap_or("")
    } else {
        url_part
    };
    if url_part.is_empty() {
        return Some((delay, None));
    }
    base.join(url_part).ok().map(|u| (delay, Some(u)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_content_forms() {
        let b = Url::parse("https://a.test/dir/").unwrap();
        assert_eq!(parse_refresh("0; url=/x", &b).map(|(d, u)| (d, u.map(|u| u.to_string()))), Some((0.0, Some("https://a.test/x".into()))));
        assert_eq!(parse_refresh("5", &b).map(|(d, u)| (d, u.is_none())), Some((5.0, true)));
        assert_eq!(parse_refresh("2;URL='y.html'", &b).and_then(|(_, u)| u).map(|u| u.to_string()), Some("https://a.test/dir/y.html".into()));
        assert_eq!(parse_refresh("1, /z", &b).and_then(|(_, u)| u).map(|u| u.to_string()), Some("https://a.test/z".into()));
        assert!(parse_refresh("soon", &b).is_none());
    }

    #[test]
    fn javascript_mime_types() {
        assert!(is_javascript_mime("text/javascript") && is_javascript_mime("application/x-javascript"));
        assert!(!is_javascript_mime("text/html") && !is_javascript_mime("application/json"));
    }
}
