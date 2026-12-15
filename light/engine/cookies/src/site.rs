//! 주소 일치 규칙과 사이트 판정. 근거: RFC 6265 5.1.3(도메인 일치), 5.1.4(경로 일치·기본 경로), Public Suffix List(`psl` 크레이트),
//! RFC 6265bis의 same-site 개념. 확인일 2026-11-17.
use std::net::IpAddr;
use url::Url;

/// 호스트가 IP 주소 문자열이면 참(`Url::host_str`은 IPv6를 대괄호로 감싸 준다).
pub fn is_ip_host(host: &str) -> bool {
    host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().is_ok()
}

/// RFC 6265 5.1.3: 두 문자열이 같거나, 호스트가 `.도메인`으로 끝나고 IP 주소가 아니다. 인자는 소문자여야 한다.
pub fn domain_match(host: &str, domain: &str) -> bool {
    if domain.is_empty() {
        return false;
    }
    if host == domain {
        return true;
    }
    host.len() > domain.len() && host.ends_with(domain) && host.as_bytes()[host.len() - domain.len() - 1] == b'.' && !is_ip_host(host)
}

/// RFC 6265 5.1.4: 요청 경로가 쿠키 경로와 같거나, 쿠키 경로가 그 접두사이면서 `/`로 끝나거나 다음 글자가 `/`이다.
pub fn path_match(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    request_path.starts_with(cookie_path) && (cookie_path.ends_with('/') || request_path.as_bytes().get(cookie_path.len()) == Some(&b'/'))
}

/// RFC 6265 5.1.4의 기본 경로: 요청 경로에서 마지막 `/` 앞까지(맨 앞이면 `/`).
pub fn default_path(request_path: &str) -> String {
    let bytes = request_path.as_bytes();
    if bytes.first() != Some(&b'/') {
        return "/".into();
    }
    // 첫 글자가 `/`이므로 마지막 `/`는 반드시 있다. 그것이 맨 앞이면(슬래시가 하나뿐) 기본 경로는 `/`이다.
    let last = bytes.iter().rposition(|b| *b == b'/').unwrap_or(0);
    if last == 0 {
        "/".into()
    } else {
        request_path[..last].to_owned()
    }
}

/// 공개 접미사(eTLD) 자체인지. PSL에 없는 최상위 이름도 공개 접미사로 본다(PSL의 기본 규칙 `*`).
pub fn is_public_suffix(host: &str) -> bool {
    if host.is_empty() || is_ip_host(host) {
        return false;
    }
    psl::suffix_str(host).is_some_and(|s| s == host)
}

/// 사이트 식별: 등록 가능한 도메인(eTLD+1). IP와 공개 접미사 자체(`localhost`)는 호스트 전체가 사이트이다.
pub fn registrable_site(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if is_ip_host(&host) {
        return host;
    }
    psl::domain_str(&host).map(str::to_string).unwrap_or(host)
}

/// 두 주소가 같은 사이트인가. 등록 가능한 도메인이 같고 스킴이 같아야 한다(schemeful same-site). 예외 없음:
/// `http`와 `https`는 항상 다른 사이트이다. (http 위쪽 주소에서 같은 호스트 `https`로의 최상위 GET 리다이렉트는 요청의 모양만으로
/// 가려낼 수 없으므로 여기서 다루지 않고, 리다이렉트를 직접 본 중개자가 따로 판단한다.)
pub fn same_site(top: &Url, url: &Url) -> bool {
    let (Some(a), Some(b)) = (top.host_str(), url.host_str()) else { return false };
    registrable_site(a) == registrable_site(b) && top.scheme() == url.scheme()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn domain_and_path_rules_of_rfc6265() {
        assert!(domain_match("a.b.example.com", "example.com") && domain_match("example.com", "example.com"));
        assert!(!domain_match("badexample.com", "example.com") && !domain_match("example.com", "www.example.com"));
        assert!(!domain_match("1.2.3.4", "3.4") && !domain_match("[::1]", "1"));
        assert!(path_match("/a/b", "/a") && path_match("/a/b", "/a/") && path_match("/a", "/a") && path_match("/x", "/"));
        assert!(!path_match("/ab", "/a") && !path_match("/", "/a"));
        assert_eq!(default_path("/a/b/c"), "/a/b");
        assert_eq!(default_path("/a"), "/");
        assert_eq!(default_path("/"), "/");
        assert_eq!(default_path(""), "/");
    }

    #[test]
    fn public_suffix_list_decides_the_registrable_domain() {
        assert!(is_public_suffix("com") && is_public_suffix("co.uk") && is_public_suffix("github.io") && is_public_suffix("test"));
        assert!(!is_public_suffix("example.com") && !is_public_suffix("127.0.0.1"));
        assert_eq!(registrable_site("www.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(registrable_site("a.b.user.github.io"), "user.github.io");
        assert_eq!(registrable_site("localhost"), "localhost");
        assert_eq!(registrable_site("127.0.0.1"), "127.0.0.1");
    }

    #[test]
    fn same_site_is_schemeful_without_exceptions() {
        assert!(same_site(&u("https://www.naver.com/"), &u("https://nid.naver.com/x")));
        assert!(!same_site(&u("https://a.github.io/"), &u("https://b.github.io/")), "github.io is a public suffix");
        assert!(!same_site(&u("https://example.com/"), &u("https://example.org/")));
        assert!(!same_site(&u("https://example.com/"), &u("http://example.com/")));
        assert!(!same_site(&u("http://example.com/"), &u("https://www.example.com/")), "no http to https exception");
        assert!(!same_site(&u("http://example.com/"), &u("https://example.com/")));
        assert!(same_site(&u("http://127.0.0.1:1/"), &u("http://127.0.0.1:2/")), "ports do not matter");
        assert!(!same_site(&u("http://127.0.0.1/"), &u("http://localhost/")));
    }
}
