//! 헬퍼가 보낸 요청 한 걸음을 검사한다. 헬퍼는 적대적이라고 보고, 여기서 통과한 것만 바깥으로 나간다.
use http::header::{HeaderMap, HeaderName, HeaderValue};
use http::Method;
use url::Url;

use crate::wire::{MAX_HEADERS, MAX_HEADER_NAME_BYTES, MAX_HEADER_VALUE_BYTES, MAX_URL_BYTES};

/// 받는 메서드. TRACE(요청 헤더를 그대로 되돌려 쿠키가 보인다)와 CONNECT, 그 밖의 이름은 받지 않는다.
pub fn check_method(m: &str) -> Result<Method, String> {
    match m {
        "GET" => Ok(Method::GET),
        "HEAD" => Ok(Method::HEAD),
        "POST" => Ok(Method::POST),
        "PUT" => Ok(Method::PUT),
        "PATCH" => Ok(Method::PATCH),
        "DELETE" => Ok(Method::DELETE),
        "OPTIONS" => Ok(Method::OPTIONS),
        _ => Err(format!("method {:?} is not allowed", m.chars().take(32).collect::<String>())),
    }
}

/// 주소 검사: http·https만, 호스트 필수, 주소 안의 사용자 정보 금지. 사설망이 허용되지 않았으면
/// 사설·루프백·링크 로컬·메타데이터 IP 문자열과 로컬 이름(`localhost.`, `*.local`, 점 없는 이름 등)을 막는다.
/// 이름이 가리키는 주소는 보낼 때 이름 풀이에서 다시 검사한다(`server.rs`의 리졸버, 프록시면 `proxy_pin`).
pub fn check_url(raw: &str, allow_private: bool) -> Result<Url, String> {
    if raw.len() > MAX_URL_BYTES {
        return Err("url is too long".into());
    }
    let u = Url::parse(raw).map_err(|_| "not an absolute url".to_string())?;
    // 스킴·호스트·사용자 정보·주소 분류는 보호막(`tabripple-fetch-guard`)이 정한다(보낼 때도 같은 검사를 다시 한다)
    tabripple_fetch_guard::check_url_target(&u, allow_private)?;
    Ok(u)
}

/// 헬퍼가 정할 수 없는 헤더(연결·길이·프록시는 우리가 정한다). 조용히 뺀다(엔진이 넘겨도 페이지가 깨지지 않게).
fn is_managed(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authorization"
            | "proxy-authenticate"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "expect"
            | "cookie2"
            // 압축 해제는 중개자가 하므로 헬퍼가 고르지 않는다
            | "accept-encoding"
    ) || name.starts_with("proxy-")
}

/// 검사한 요청 헤더와, 따로 떼어 낸 헬퍼의 Cookie 헤더(페이지 스크립트가 만든 쿠키).
pub struct CleanHeaders {
    pub headers: HeaderMap,
    pub page_cookie: Option<String>,
}

pub fn clean_request_headers(headers: &[(String, String)]) -> Result<CleanHeaders, String> {
    if headers.len() > MAX_HEADERS {
        return Err(format!("too many request headers ({} > {MAX_HEADERS})", headers.len()));
    }
    let mut out = HeaderMap::new();
    let mut page_cookie: Option<String> = None;
    for (k, v) in headers {
        if k.len() > MAX_HEADER_NAME_BYTES || v.len() > MAX_HEADER_VALUE_BYTES {
            return Err("a request header is too long".into());
        }
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|_| "invalid request header name".to_string())?;
        let value = HeaderValue::from_str(v).map_err(|_| format!("invalid value for request header {name}"))?;
        if is_managed(name.as_str()) {
            continue;
        }
        if name == http::header::COOKIE {
            page_cookie = Some(match page_cookie {
                Some(prev) => format!("{prev}; {v}"),
                None => v.clone(),
            });
            continue;
        }
        out.append(name, value);
    }
    Ok(CleanHeaders { headers: out, page_cookie })
}

/// 응답 헤더 중 헬퍼에 넘기는 것. 쿠키 심기(Set-Cookie)는 중개자의 항아리에만 들어가고 넘기지 않는다.
/// 연결 단위 헤더와, 중개자가 본문을 풀었으므로 맞지 않게 된 길이·인코딩도 뺀다.
pub fn passes_to_helper(name: &str) -> bool {
    !matches!(
        name,
        "set-cookie"
            | "set-cookie2"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authenticate"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "content-encoding"
    )
}

/// Cookie 헤더의 `이름=값` 조각들.
pub fn cookie_pairs(header: &str) -> impl Iterator<Item = &str> {
    header.split(';').map(str::trim).filter(|p| !p.is_empty())
}

pub fn cookie_name(pair: &str) -> &str {
    pair.split_once('=').map_or(pair, |(n, _)| n).trim()
}

/// RFC 6265 도메인 일치: 쿠키 도메인이 호스트와 같거나 호스트가 그 하위 도메인이다(IP는 정확히 같을 때만).
pub fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    let d = cookie_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    let h = host.to_ascii_lowercase();
    !d.is_empty() && (h == d || (h.len() > d.len() && h.ends_with(&d) && h.as_bytes()[h.len() - d.len() - 1] == b'.' && h.parse::<std::net::IpAddr>().is_err()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_http_urls_pass_by_default() {
        assert!(check_url("https://example.com/x", false).is_ok());
        assert!(check_url("http://93.184.216.34/", false).is_ok());
        for bad in [
            "file:///etc/passwd",
            "ftp://example.com/",
            "data:text/html,x",
            "javascript:1",
            "http://127.0.0.1/",
            "http://0x7f000001/",
            "http://2130706433/",
            "http://0177.0.0.1/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://169.254.169.254/latest",
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://100.100.100.200/",
            "http://[fd00::1]/",
            "http://0.0.0.0/",
            "http://localhost/",
            "http://localhost./",
            "http://a.localhost/",
            "http://printer.local/",
            "http://metadata.google.internal/",
            "http://intranet/",
            "https://user:pw@example.com/",
            "not a url",
        ] {
            assert!(check_url(bad, false).is_err(), "{bad}");
        }
        assert!(check_url(&format!("https://a.test/{}", "x".repeat(MAX_URL_BYTES)), false).is_err());
        // 사용자가 연 로컬 주소: 사설망 허용이면 통과(스킴·사용자 정보 검사는 그대로)
        assert!(check_url("http://127.0.0.1:8080/", true).is_ok());
        assert!(check_url("file:///etc/passwd", true).is_err());
        assert!(check_url("http://u:p@127.0.0.1/", true).is_err());
    }

    #[test]
    fn methods_are_an_allowlist() {
        for ok in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
            assert!(check_method(ok).is_ok(), "{ok}");
        }
        for bad in ["TRACE", "CONNECT", "get", "PROPFIND", "", "GET /x HTTP/1.1\r\nHost: a"] {
            assert!(check_method(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn managed_headers_are_dropped_and_page_cookies_are_split_off() {
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        let c = clean_request_headers(&[h("Host", "evil"), h("Accept", "*/*"), h("Cookie", "a=1"), h("cookie", "b=2"), h("Proxy-Authorization", "x"), h("Transfer-Encoding", "chunked"), h("X-Ok", "1")]).unwrap();
        assert!(c.headers.get("host").is_none() && c.headers.get("transfer-encoding").is_none() && c.headers.get("proxy-authorization").is_none());
        assert!(c.headers.get("cookie").is_none());
        assert_eq!(c.page_cookie.as_deref(), Some("a=1; b=2"));
        assert_eq!(c.headers.get("x-ok").unwrap(), "1");
        // 헤더 주입·너무 큰 값·너무 많은 헤더는 그 요청만 거절
        assert!(clean_request_headers(&[h("X-A", "1\r\nHost: evil")]).is_err());
        assert!(clean_request_headers(&[h("Bad Name", "1")]).is_err());
        assert!(clean_request_headers(&[h("X-Big", &"v".repeat(MAX_HEADER_VALUE_BYTES + 1))]).is_err());
        let many: Vec<_> = (0..=MAX_HEADERS).map(|i| h(&format!("x-{i}"), "1")).collect();
        assert!(clean_request_headers(&many).is_err());
    }

    #[test]
    fn set_cookie_never_passes_to_the_helper() {
        assert!(!passes_to_helper("set-cookie") && !passes_to_helper("set-cookie2"));
        assert!(passes_to_helper("content-type") && passes_to_helper("location") && passes_to_helper("access-control-allow-origin"));
    }

    #[test]
    fn cookie_domains_match_like_rfc6265() {
        assert!(domain_matches("www.naver.com", ".naver.com"));
        assert!(domain_matches("naver.com", "naver.com"));
        assert!(domain_matches("a.b.naver.com", "naver.com"));
        assert!(!domain_matches("evilnaver.com", "naver.com"));
        assert!(!domain_matches("naver.com", "www.naver.com"));
        assert!(!domain_matches("naver.com.evil.test", "naver.com"));
        assert!(!domain_matches("1.2.3.4", "3.4"));
        assert!(domain_matches("127.0.0.1", "127.0.0.1"));
    }
}
