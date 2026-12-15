//! TabRipple Light 쿠키 상태(`tabripple-cookie-state`).
//!
//! 메모리 쿠키 항아리와 사이트 판정만 담는다. 네트워크·V8·디스크를 모르고, 쿠키 값은 `Debug` 출력에 나오지 않는다.
//! 중개자(부모 프로세스)와 읽기 세션이 각자 다른 `Jar` 인스턴스를 가진다.
//! 근거 표준과 확인일은 각 모듈 머리말에 적었다(RFC 6265, RFC 6265bis 초안의 일부, Public Suffix List).
mod date;
mod jar;
mod parse;
mod site;

pub use date::parse_cookie_date;
pub use jar::{now_unix, Jar, Outcome, SameSite, Seed, SiteContext, MAX_LIFETIME_SECS, MAX_PER_DOMAIN, MAX_TOTAL};
pub use parse::{MAX_ATTRIBUTE_BYTES, MAX_NAME_VALUE_BYTES};
pub use site::{default_path, domain_match, is_ip_host, is_public_suffix, path_match, registrable_site, same_site};
