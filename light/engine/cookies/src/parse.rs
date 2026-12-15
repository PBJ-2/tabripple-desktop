//! `Set-Cookie` 문자열 해석. 근거: RFC 6265 5.2(사용자 에이전트 구문 분석)와 RFC 6265bis의 크기 제한·`SameSite`·`Max-Age` 규칙.
//! 확인일 2026-11-17. 이 모듈은 문자열만 다루며 시각·주소·저장소를 모른다.
use crate::date::parse_cookie_date;
use crate::SameSite;

/// 이름+값의 최대 바이트 수(RFC 6265bis 5.5).
pub const MAX_NAME_VALUE_BYTES: usize = 4096;
/// 속성 값 하나의 최대 바이트 수. 넘으면 그 속성만 무시한다.
pub const MAX_ATTRIBUTE_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lifetime {
    Session,
    /// `Max-Age`(초). 0 이하는 즉시 만료.
    MaxAge(i64),
    /// `Expires`(유닉스 초).
    Expires(i64),
}

pub(crate) struct Parsed {
    pub name: String,
    pub value: String,
    pub domain: Option<String>,
    pub path: Option<String>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    pub lifetime: Lifetime,
}

fn has_forbidden_control(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, 0x00..=0x08 | 0x0A..=0x1F | 0x7F))
}

/// `Max-Age`의 값: `-`로 시작할 수 있는 십진수만 받는다(RFC 6265 5.2.2).
fn parse_max_age(v: &str) -> Option<i64> {
    let digits = v.strip_prefix('-').unwrap_or(v);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // 아주 큰 수는 넘침 대신 한도로 눌러 둔다
    Some(v.parse::<i64>().unwrap_or(if v.starts_with('-') { i64::MIN } else { i64::MAX }))
}

pub(crate) fn parse_set_cookie(header: &str) -> Result<Parsed, &'static str> {
    if has_forbidden_control(header) {
        return Err("control character in the cookie string");
    }
    let (pair, attrs) = header.split_once(';').unwrap_or((header, ""));
    let (name, value) = pair.split_once('=').ok_or("no '=' in the name-value pair")?;
    let (name, value) = (name.trim_matches([' ', '\t']), value.trim_matches([' ', '\t']));
    if name.is_empty() {
        return Err("empty cookie name");
    }
    if name.len() + value.len() > MAX_NAME_VALUE_BYTES {
        return Err("cookie name and value are too large");
    }
    let mut out = Parsed {
        name: name.to_string(),
        value: value.to_string(),
        domain: None,
        path: None,
        secure: false,
        http_only: false,
        same_site: SameSite::Unspecified,
        lifetime: Lifetime::Session,
    };
    let mut expires = None;
    let mut max_age = None;
    for av in attrs.split(';') {
        let (k, v) = av.split_once('=').unwrap_or((av, ""));
        let (k, v) = (k.trim_matches([' ', '\t']).to_ascii_lowercase(), v.trim_matches([' ', '\t']));
        if v.len() > MAX_ATTRIBUTE_BYTES {
            continue;
        }
        match k.as_str() {
            "expires" => expires = parse_cookie_date(v),
            "max-age" => max_age = parse_max_age(v).or(max_age),
            "domain" => out.domain = (!v.is_empty()).then(|| v.to_string()),
            "path" => out.path = v.starts_with('/').then(|| v.to_string()),
            "secure" => out.secure = true,
            "httponly" => out.http_only = true,
            "samesite" => {
                out.same_site = match v.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "lax" => SameSite::Lax,
                    "none" => SameSite::None,
                    _ => SameSite::Unspecified,
                }
            }
            _ => {}
        }
    }
    // Max-Age가 Expires보다 앞선다(RFC 6265 5.3 3단계)
    out.lifetime = match (max_age, expires) {
        (Some(n), _) => Lifetime::MaxAge(n),
        (None, Some(t)) => Lifetime::Expires(t),
        _ => Lifetime::Session,
    };
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_value_attributes_and_precedence() {
        let p = parse_set_cookie("  sid = abc=def ; Path=/a; Domain=.Example.com; Secure; HttpOnly; SameSite=Lax; Max-Age=60; Expires=Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        assert_eq!((p.name.as_str(), p.value.as_str()), ("sid", "abc=def"));
        assert_eq!((p.path.as_deref(), p.domain.as_deref()), (Some("/a"), Some(".Example.com")));
        assert!(p.secure && p.http_only && p.same_site == SameSite::Lax);
        assert_eq!(p.lifetime, Lifetime::MaxAge(60), "Max-Age wins over Expires");
        assert_eq!(parse_set_cookie("a=1; expires=Wed, 21 Oct 2015 07:28:00 GMT").unwrap().lifetime, Lifetime::Expires(1_445_412_480));
    }

    #[test]
    fn invalid_pairs_and_attributes() {
        for bad in ["", "novalue", "=v", " =v; Path=/", "a=b\u{1}c", "a=b\nc"] {
            assert!(parse_set_cookie(bad).is_err(), "{bad:?}");
        }
        let p = parse_set_cookie("a=; Path=relative; Max-Age=12x; Expires=nope; SameSite=weird; Domain=").unwrap();
        assert_eq!(p.value, "");
        assert!(p.path.is_none() && p.domain.is_none() && p.same_site == SameSite::Unspecified);
        assert_eq!(p.lifetime, Lifetime::Session);
        assert_eq!(parse_set_cookie("a=1; Max-Age=-5").unwrap().lifetime, Lifetime::MaxAge(-5));
        assert_eq!(parse_set_cookie("a=1; Max-Age=99999999999999999999999").unwrap().lifetime, Lifetime::MaxAge(i64::MAX));
    }

    #[test]
    fn size_limits() {
        assert!(parse_set_cookie(&format!("{}=1", "n".repeat(MAX_NAME_VALUE_BYTES))).is_err());
        assert!(parse_set_cookie(&format!("a={}", "v".repeat(MAX_NAME_VALUE_BYTES - 1))).is_ok());
        let p = parse_set_cookie(&format!("a=1; Path=/{}", "x".repeat(MAX_ATTRIBUTE_BYTES))).unwrap();
        assert!(p.path.is_none(), "an oversized attribute is ignored, not the cookie");
    }
}
