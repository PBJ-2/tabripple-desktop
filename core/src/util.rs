//! 작은 도우미: 시각, id, http 판별, 도메인 목록 비교.
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// 무작위 비트 수. id는 `tabripple://` 주소(복사본, 보관 항목 다시 열기)에 실리므로 주소를 모르는 쪽이 맞혀 볼 수 없어야 한다.
pub const ID_BITS: usize = 128;

/// 복사본·보관 항목 id: 운영체제 난수(CSPRNG) 128비트를 16진수 32자로. 시각이나 순번은 넣지 않는다(추측의 실마리가 된다).
pub fn new_id() -> String {
    let mut bytes = [0u8; ID_BITS / 8];
    // 운영체제 난수를 얻지 못하면 추측할 수 있는 id를 만들기보다 멈춘다(macOS의 getentropy는 실패하지 않는다).
    getrandom::fill(&mut bytes).expect("OS random number generator unavailable");
    hex(&bytes)
}

/// 바이트를 소문자 16진수로.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

pub fn is_http(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    u.starts_with("http://") || u.starts_with("https://")
}

/// 호스트(또는 목록의 항목)를 한 모양으로 맞춘다: 맨 앞의 `*`·`.`을 떼고, 소문자로 바꾸고, 끝의 점(`example.com.`)을 떼고, 한글 같은 국제 도메인은 URL이 쓰는 punycode로 바꾼다
/// (설정 화면이 저장하는 모양과 같다). 목록 쪽(규칙)과 주소 쪽(비교 대상)이 반드시 같은 이 함수를 거쳐야 같은 사이트가 서로 짝이 된다.
pub fn canon_host(raw: &str) -> String {
    let s = raw.trim().trim_start_matches('*').trim_start_matches('.');
    let host = if s.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        url::Url::parse(&format!("https://{s}")).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| s.to_lowercase())
    };
    host.trim_end_matches('.').to_string()
}

/// 목록의 항목 `rule`이 호스트 `host`(`canon_host`를 거친 것)를 덮는가: 같은 도메인이거나 하위 도메인이다.
/// `www.`를 특별히 다루지 않는다: `www.example.com` 항목은 `example.com`을 덮지 않는다(공개 접미사 목록 없이는 `www.` 뒤가 한 사이트의 맨 위 도메인인지 알 수 없고,
/// 이미 있는 사용자의 항목이 덮는 범위를 넓히면 안 된다).
pub fn rule_covers(rule: &str, host: &str) -> bool {
    let d = canon_host(rule);
    if d.is_empty() || host.is_empty() {
        return false;
    }
    host == d || host.strip_suffix(d.as_str()).is_some_and(|rest| rest.ends_with('.'))
}

/// 주소의 호스트(`canon_host`를 거친 것). 호스트가 없는 주소는 None. 웹 주소인지는 따지지 않는다.
pub fn host_of_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    Some(canon_host(parsed.host_str()?)).filter(|h| !h.is_empty())
}

/// url의 호스트가 목록의 도메인이거나 그 하위 도메인인가(`rule_covers`).
pub fn host_in_list(url: &str, list: &[String]) -> bool {
    let Some(host) = host_of_url(url) else { return false };
    list.iter().any(|d| rule_covers(d, &host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_and_domain_rules() {
        assert!(is_http("https://a.com/x"));
        assert!(!is_http("chrome://version"));
        assert!(!is_http("about:blank"));
        let l = vec!["mail.google.com".to_string(), "*.bank.kr".to_string()];
        assert!(host_in_list("https://mail.google.com/mail/u/0", &l));
        assert!(host_in_list("https://x.bank.kr/", &l));
        assert!(host_in_list("https://bank.kr/", &l));
        assert!(!host_in_list("https://google.com/", &l));
        assert!(!host_in_list("https://notbank.kr/", &l));
    }

    /// 목록의 항목과 주소의 호스트는 같은 정규화를 거친다: 끝의 점(`example.com.`), 대소문자, 맨 앞의 `*.`·`.`, 국제 도메인(punycode)이 어느 쪽에 있어도 같은 사이트로 짝이 된다.
    #[test]
    fn rules_and_hosts_are_normalized_the_same_way() {
        assert_eq!(canon_host(" *.Example.COM. "), "example.com");
        assert_eq!(canon_host(".example.com"), "example.com");
        assert_eq!(canon_host("한글.kr"), "xn--bj0bj06e.kr");
        assert_eq!(canon_host("xn--bj0bj06e.kr."), "xn--bj0bj06e.kr");
        assert_eq!(host_of_url("https://Example.com./path").as_deref(), Some("example.com"));
        assert_eq!(host_of_url("https://한글.kr/").as_deref(), Some("xn--bj0bj06e.kr"));
        assert_eq!(host_of_url("about:blank"), None);
        // 규칙 쪽의 끝점·대문자·국제 도메인 표기도, 주소 쪽의 끝점도 같은 사이트로 본다
        for (rule, url) in [
            ("example.com.", "https://example.com/"),
            ("Example.com", "https://example.com./x"),
            ("example.com", "https://sub.example.com./x"),
            ("한글.kr", "https://xn--bj0bj06e.kr/"),
            ("xn--bj0bj06e.kr", "https://한글.kr/"),
            ("*.bank.kr.", "https://x.bank.kr/"),
        ] {
            assert!(host_in_list(url, &[rule.to_string()]), "{rule} should cover {url}");
        }
        for (rule, url) in [("example.com.", "https://notexample.com/"), ("example.com", "https://example.com.evil.test/"), ("", "https://example.com/")] {
            assert!(!host_in_list(url, &[rule.to_string()]), "{rule:?} must not cover {url}");
        }
    }

    #[test]
    fn ids_are_unique() {
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn ids_carry_128_random_bits_as_lowercase_hex() {
        let ids: Vec<String> = (0..256).map(|_| new_id()).collect();
        for id in &ids {
            assert_eq!(id.len(), ID_BITS / 4, "{id}");
            assert!(id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{id}");
        }
        let distinct: std::collections::HashSet<&String> = ids.iter().collect();
        assert_eq!(distinct.len(), ids.len());
        // 시각이 앞에 붙던 옛 형식과 달리 같은 순간에 만든 id끼리도 앞자리가 겹치지 않는다(무작위라면 32비트 앞자리가 겹칠 확률은 무시할 만하다)
        let prefixes: std::collections::HashSet<&str> = ids.iter().map(|id| &id[..8]).collect();
        assert!(prefixes.len() > 250, "ids share prefixes: not random");
        // 비트가 고르게 섞였는지 대충 본다: 256개 × 128비트 중 1의 비율은 0.5 근처
        let ones: u32 = ids.iter().flat_map(|id| id.chars()).map(|c| c.to_digit(16).unwrap().count_ones()).sum();
        let ratio = ones as f64 / (256.0 * 128.0);
        assert!((0.47..0.53).contains(&ratio), "bit ratio {ratio}");
    }

    #[test]
    fn hex_is_lowercase_and_padded() {
        assert_eq!(hex(&[0, 0x0a, 0xff]), "000aff");
    }
}
