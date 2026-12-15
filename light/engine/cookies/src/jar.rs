//! 메모리 쿠키 항아리. 근거: RFC 6265 5.3(저장 모델)·5.4(Cookie 헤더) 및 RFC 6265bis의 `Secure` 덮어쓰기 금지·접두사·`SameSite`·수명 상한.
//! 확인일 2026-11-17. 디스크에 쓰지 않고, 값은 `Debug` 출력에 나오지 않는다.
//!
//! 두 가지로 쓴다. 중개자 항아리는 사용자가 허용한 쿠키(`seed`)와 서버의 `Set-Cookie`(`store_set_cookie`)만 담고,
//! 페이지 항아리는 스크립트의 `document.cookie`(`script_set`)만 담는다. 둘은 서로 다른 인스턴스이다.
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

use crate::parse::{parse_set_cookie, Lifetime, Parsed};
use crate::site::{default_path, domain_match, is_public_suffix, path_match};

/// 쿠키 수명 상한(RFC 6265bis 5.5: 400일).
pub const MAX_LIFETIME_SECS: i64 = 400 * 86_400;
/// 도메인(호스트)당·전체 쿠키 수 상한. 넘으면 오래된 것부터 버린다.
pub const MAX_PER_DOMAIN: usize = 180;
pub const MAX_TOTAL: usize = 3_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    /// 속성이 없다. 브라우저 기본값을 따라 `Lax`처럼 다룬다.
    Unspecified,
    None,
    Lax,
    Strict,
}

/// 요청이 쿠키를 가진 사이트와 같은 사이트에서 시작했는지(요청을 시작한 최상위 주소 기준).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteContext {
    SameSite,
    CrossSite,
}

#[derive(Clone)]
struct Cookie {
    name: String,
    value: String,
    /// 소문자, 앞의 점 없음.
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
    expires: Option<i64>,
    seq: u64,
}

impl std::fmt::Debug for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cookie").field("name", &self.name).field("domain", &self.domain).field("value", &"<hidden>").finish()
    }
}

/// 사용자가 허용해 미리 넣는 쿠키 한 개(브라우저 프로필에서 온 것). 값은 `Debug`에 나오지 않는다.
#[derive(Clone)]
pub struct Seed {
    pub name: String,
    pub value: String,
    /// 앞에 점이 없으면 호스트 전용, 있으면 도메인 쿠키이다(브라우저가 내는 방식).
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    /// 유닉스 초. 세션 쿠키는 `None`.
    pub expires: Option<i64>,
}

impl std::fmt::Debug for Seed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seed").field("name", &self.name).field("domain", &self.domain).field("value", &"<hidden>").finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Stored,
    /// 만료 시각이 지났거나 `Max-Age`가 0 이하여서 있던 쿠키를 지웠다(없었어도).
    Removed,
    Rejected(&'static str),
}

#[derive(Default)]
struct State {
    cookies: Vec<Cookie>,
    seq: u64,
}

#[derive(Default)]
pub struct Jar {
    state: Mutex<State>,
}

impl std::fmt::Debug for Jar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jar").field("cookies", &self.len()).finish()
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn request_host(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.host_str().filter(|h| !h.is_empty()).map(|h| h.to_ascii_lowercase())
}

/// `Secure` 쿠키를 받고 보낼 수 있는 출처인가: `https`, 그리고 브라우저가 "신뢰할 만한 출처"로 다루는 루프백(`localhost`, `*.localhost`,
/// 127.0.0.0/8, `::1`)이다(W3C Secure Contexts 5.2). 로컬 개발 서버를 읽을 때 `Secure` 쿠키가 빠지지 않게 한다.
fn is_secure_scheme(url: &Url) -> bool {
    if url.scheme() == "https" {
        return true;
    }
    match url.host() {
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        None => false,
    }
}

fn bad_text(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, 0x00..=0x08 | 0x0A..=0x1F | 0x7F))
}

impl Jar {
    pub fn new() -> Jar {
        Jar::default()
    }

    pub fn len(&self) -> usize {
        self.state.lock().map(|s| s.cookies.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 사용자 쿠키 하나를 넣는다. 이름이 비었거나 글자가 잘못됐거나 이미 만료됐으면 넣지 않고 `false`.
    pub fn seed(&self, s: Seed) -> bool {
        self.seed_at(s, now_unix())
    }

    pub fn seed_at(&self, s: Seed, now: i64) -> bool {
        let domain = s.domain.trim_start_matches('.').to_ascii_lowercase();
        if s.name.is_empty() || domain.is_empty() || bad_text(&s.name) || bad_text(&s.value) || s.name.len() + s.value.len() > crate::parse::MAX_NAME_VALUE_BYTES {
            return false;
        }
        if s.expires.is_some_and(|e| e <= now) {
            return false;
        }
        let cookie = Cookie {
            name: s.name,
            value: s.value,
            host_only: !s.domain.starts_with('.'),
            domain,
            path: if s.path.starts_with('/') { s.path } else { "/".into() },
            secure: s.secure,
            http_only: s.http_only,
            same_site: s.same_site,
            expires: s.expires.map(|e| e.min(now + MAX_LIFETIME_SECS)),
            seq: 0,
        };
        let Ok(mut st) = self.state.lock() else { return false };
        Self::insert(&mut st, cookie, now, true);
        true
    }

    /// 서버가 보낸 `Set-Cookie` 한 줄을 이 요청 주소의 응답으로 받아 저장한다.
    pub fn store_set_cookie(&self, header: &str, request_url: &Url) -> Outcome {
        self.store_set_cookie_at(header, request_url, now_unix())
    }

    pub fn store_set_cookie_at(&self, header: &str, request_url: &Url, now: i64) -> Outcome {
        match parse_set_cookie(header) {
            Ok(p) => self.store(p, request_url, false, now),
            Err(why) => Outcome::Rejected(why),
        }
    }

    /// 문서의 스크립트가 `document.cookie = 문자열`로 만드는 쿠키. `HttpOnly`는 만들 수 없다.
    pub fn script_set(&self, document_url: &Url, cookie_string: &str) -> Outcome {
        self.script_set_at(document_url, cookie_string, now_unix())
    }

    pub fn script_set_at(&self, document_url: &Url, cookie_string: &str, now: i64) -> Outcome {
        match parse_set_cookie(cookie_string) {
            Ok(p) if p.http_only => Outcome::Rejected("script cannot create an HttpOnly cookie"),
            Ok(p) => self.store(p, document_url, true, now),
            Err(why) => Outcome::Rejected(why),
        }
    }

    fn store(&self, p: Parsed, url: &Url, from_script: bool, now: i64) -> Outcome {
        let Some(host) = request_host(url) else { return Outcome::Rejected("not an http(s) url") };
        let secure_origin = is_secure_scheme(url);

        let (domain, host_only) = match p.domain.as_deref().map(|d| d.trim_start_matches('.').to_ascii_lowercase()).filter(|d| !d.is_empty()) {
            None => (host.clone(), true),
            Some(d) if is_public_suffix(&d) => {
                if d == host {
                    (host.clone(), true)
                } else {
                    return Outcome::Rejected("Domain is a public suffix");
                }
            }
            Some(d) if domain_match(&host, &d) => (d, false),
            Some(_) => return Outcome::Rejected("Domain does not match the host"),
        };
        let path = p.path.clone().unwrap_or_else(|| default_path(url.path()));
        if p.secure && !secure_origin {
            return Outcome::Rejected("a Secure cookie needs a secure origin");
        }
        if p.same_site == SameSite::None && !p.secure {
            return Outcome::Rejected("SameSite=None needs Secure");
        }
        let lname = p.name.to_ascii_lowercase();
        if lname.starts_with("__secure-") && !p.secure {
            return Outcome::Rejected("__Secure- prefix needs Secure");
        }
        // 경로는 속성으로 명시되어야 한다: 속성이 없을 때 기본 경로가 우연히 `/`인 것으로는 충분하지 않다(RFC 6265bis 4.1.3.2)
        if lname.starts_with("__host-") && !(p.secure && host_only && p.path.as_deref() == Some("/")) {
            return Outcome::Rejected("__Host- prefix needs Secure, no Domain and Path=/");
        }
        let expires = match p.lifetime {
            Lifetime::Session => None,
            Lifetime::MaxAge(n) if n <= 0 => Some(i64::MIN),
            Lifetime::MaxAge(n) => Some(now.saturating_add(n.min(MAX_LIFETIME_SECS))),
            Lifetime::Expires(t) => Some(t.min(now + MAX_LIFETIME_SECS)),
        };
        let expired = expires.is_some_and(|e| e <= now);

        let Ok(mut st) = self.state.lock() else { return Outcome::Rejected("jar is unavailable") };
        // 쿠키의 정체는 (이름, 도메인, 경로)이다(RFC 6265 5.3 11단계). 호스트 전용 여부는 정체가 아니라 새로 온 쿠키가 이어받는 속성이다
        let same_key = |c: &Cookie| c.name == p.name && c.domain == domain && c.path == path;
        if from_script && st.cookies.iter().any(|c| same_key(c) && c.http_only) {
            return Outcome::Rejected("script cannot overwrite an HttpOnly cookie");
        }
        // 안전하지 않은 출처는 같은 이름의 Secure 쿠키를 덮어쓰거나 지울 수 없다(RFC 6265bis 5.7)
        if !secure_origin
            && st.cookies.iter().any(|c| {
                c.secure && c.name == p.name && (domain_match(&domain, &c.domain) || domain_match(&c.domain, &domain)) && (path_match(&path, &c.path) || path_match(&c.path, &path))
            })
        {
            return Outcome::Rejected("an insecure origin cannot replace a Secure cookie");
        }
        if expired {
            st.cookies.retain(|c| !same_key(c));
            return Outcome::Removed;
        }
        let cookie = Cookie { name: p.name, value: p.value, domain, host_only, path, secure: p.secure, http_only: p.http_only, same_site: p.same_site, expires, seq: 0 };
        Self::insert(&mut st, cookie, now, false);
        Outcome::Stored
    }

    /// 쿠키를 넣는다. 정체는 (이름, 도메인, 경로)이고 새 쿠키가 `host_only`를 포함한 속성을 모두 이어받는다.
    /// `keep_host_only_apart`는 브라우저 프로필에서 온 씨앗용이다: 브라우저는 호스트 전용(`example.com`)과 도메인(`.example.com`)을
    /// 서로 다른 쿠키로 따로 두므로 둘 다 살린다.
    fn insert(st: &mut State, mut cookie: Cookie, now: i64, keep_host_only_apart: bool) {
        st.cookies.retain(|c| c.expires.is_none_or(|e| e > now));
        let (name, domain, path, host_only) = (cookie.name.clone(), cookie.domain.clone(), cookie.path.clone(), cookie.host_only);
        let same = |c: &Cookie| c.name == name && c.domain == domain && c.path == path && (!keep_host_only_apart || c.host_only == host_only);
        match st.cookies.iter().position(same) {
            Some(i) => {
                cookie.seq = st.cookies[i].seq;
                st.cookies[i] = cookie;
                // 같은 정체가 둘 이상 남아 있었다면(씨앗으로 따로 들어온 것) 하나만 남긴다
                let mut at = 0;
                st.cookies.retain(|c| {
                    at += 1;
                    at - 1 == i || !same(c)
                });
                return;
            }
            None => {
                st.seq += 1;
                cookie.seq = st.seq;
            }
        }
        let domain = cookie.domain.clone();
        st.cookies.push(cookie);
        // 호스트당 상한, 그다음 전체 상한: 오래된(seq가 작은) 것부터 버린다
        while st.cookies.iter().filter(|c| c.domain == domain).count() > MAX_PER_DOMAIN {
            if let Some(i) = st.cookies.iter().enumerate().filter(|(_, c)| c.domain == domain).min_by_key(|(_, c)| c.seq).map(|(i, _)| i) {
                st.cookies.remove(i);
            }
        }
        while st.cookies.len() > MAX_TOTAL {
            if let Some(i) = st.cookies.iter().enumerate().min_by_key(|(_, c)| c.seq).map(|(i, _)| i) {
                st.cookies.remove(i);
            }
        }
    }

    /// 이 주소로 보내는 요청의 `Cookie` 헤더 값. RFC 6265 5.4: 경로가 긴 것 먼저, 같으면 먼저 만든 것 먼저.
    /// `CrossSite`이면 `SameSite=None`(그리고 `Secure`)인 쿠키만 붙는다(`Strict`·`Lax`·속성 없음은 붙지 않는다).
    pub fn header_for(&self, url: &Url, ctx: SiteContext) -> Option<String> {
        self.header_for_at(url, ctx, now_unix())
    }

    pub fn header_for_at(&self, url: &Url, ctx: SiteContext, now: i64) -> Option<String> {
        let list = self.matching(url, now, false, ctx == SiteContext::SameSite);
        (!list.is_empty()).then(|| list.join("; "))
    }

    /// 문서 스크립트가 `document.cookie`로 읽는 문자열: `HttpOnly`는 보이지 않는다.
    pub fn script_visible(&self, document_url: &Url) -> String {
        self.script_visible_at(document_url, now_unix())
    }

    pub fn script_visible_at(&self, document_url: &Url, now: i64) -> String {
        self.matching(document_url, now, true, true).join("; ")
    }

    fn matching(&self, url: &Url, now: i64, hide_http_only: bool, same_site_ctx: bool) -> Vec<String> {
        let Some(host) = request_host(url) else { return Vec::new() };
        let secure_origin = is_secure_scheme(url);
        let Ok(mut st) = self.state.lock() else { return Vec::new() };
        st.cookies.retain(|c| c.expires.is_none_or(|e| e > now));
        let mut hits: Vec<&Cookie> = st
            .cookies
            .iter()
            .filter(|c| {
                (if c.host_only { host == c.domain } else { domain_match(&host, &c.domain) })
                    && path_match(url.path(), &c.path)
                    && (secure_origin || !c.secure)
                    && !(hide_http_only && c.http_only)
                    && (same_site_ctx || c.same_site == SameSite::None)
            })
            .collect();
        hits.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.seq.cmp(&b.seq)));
        hits.iter().map(|c| format!("{}={}", c.name, c.value)).collect()
    }
}
