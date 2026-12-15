//! Fetch 알고리즘의 Rust 쪽: 요청 한 건을 리다이렉트·CORS·credentials 규칙에 따라 여러 걸음으로 나눠 `Net`에 보내고 응답을 걸러 돌려준다.
//!
//! 근거(확인일 2026-11-17): WHATWG Fetch 4.2(main fetch의 response tainting), 4.4(HTTP-redirect fetch: 상한 20, 메서드·본문·헤더 처리,
//! 출처가 바뀌는 걸음의 `Authorization` 제거), 4.7(HTTP fetch의 preflight 필요 여부), 3.2.5(CORS check), 4.8(CORS-preflight fetch와 캐시),
//! 2.2(CORS-safelisted request/response header, forbidden request-header), 3.1.7(HTTP-network-or-cache fetch의 credentials 판단).
//!
//! 역할 나눔(설계 3.4): 이 모듈이 CORS·origin·credentials·응답 노출을 판단하고, 중개자는 연결 허용·쿠키 부착·크기를 판단한다.
//! `PortRequest::credentials`는 요청 종류와 origin을 따진 결과이며 JS가 정하는 자유 값이 아니다.
//! 페이지 쿠키 항아리의 `Cookie` 헤더는 credentials가 허용된 걸음에만 싣는다(중개자는 헬퍼가 보낸 Cookie 헤더를 credentials와 상관없이 전달하므로
//! 여기서 싣지 않는 것이 유일한 차단이다).
use crate::net::{Net, PortError, PortRequest, PortResponse};
use crate::script::is_javascript_mime;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tabripple_cookie_state::{same_site, Jar, SiteContext};
use url::Url;

/// Fetch의 리다이렉트 상한(4.4).
pub const MAX_REDIRECTS: u32 = 20;
pub const USER_AGENT: &str = "TabRippleLight/1.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Cors,
    NoCors,
    SameOrigin,
    /// 문서 탐색(CORS 대상이 아니다).
    Navigate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credentials {
    Omit,
    SameOrigin,
    Include,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectMode {
    Follow,
    Error,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dest {
    Document,
    /// 고전·모듈 스크립트(Fetch의 "script-like" 목적지). MIME 형식 차단과 nosniff 검사가 적용된다.
    Script,
    /// JSON 모듈(목적지 "json"은 script-like가 아니다).
    Json,
    /// `<link rel=stylesheet>`의 스타일시트(목적지 "style").
    Style,
    Fetch,
}

#[derive(Clone, Debug)]
pub struct FetchSpec {
    pub url: Url,
    pub method: String,
    /// 이름은 소문자.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub mode: Mode,
    pub credentials: Credentials,
    pub redirect: RedirectMode,
    pub dest: Dest,
    /// no-cors로 가져온 cross-origin 응답의 본문을 호출자(스크립트 엔진)에게 넘긴다. JS에 노출되는 요청(fetch·XHR)은 켜지 않는다(불투명 응답).
    pub expose_opaque_body: bool,
    /// Fetch의 use-CORS-preflight 플래그: 단순 요청이어도 preflight를 보낸다(XHR은 upload에 리스너가 있으면 켠다).
    pub use_preflight: bool,
    /// 추측 요청(앞서 가져오기): 통로의 마지막 자리를 차지하지 못하고, 읽기가 끝나기를 기다릴 일에 들지 않는다(`Net::send_with`).
    pub speculative: bool,
    /// 응답 본문 하나의 상한(풀린 바이트). 있으면 중개자가 이만큼에서 읽기를 멈추고 그 걸음을 실패시킨다(`PortRequest::max_bytes`).
    pub max_bytes: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tainting {
    Basic,
    Cors,
    Opaque,
}

#[derive(Debug)]
pub struct FetchOutput {
    /// 마지막 걸음의 주소.
    pub url: Url,
    pub status: u16,
    /// 응답 tainting에 따라 걸러진 헤더(이름은 소문자).
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub tainting: Tainting,
    pub redirected: bool,
    /// `redirect: "manual"`이 리다이렉트 응답을 그대로 돌려준 경우.
    pub opaque_redirect: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FetchFail {
    /// 이 요청만 실패(JS에는 TypeError). 사유는 진단용이다.
    Network(String),
    /// 통로가 깨졌다(읽기를 실패시킨다).
    Channel(String),
}

struct Preflight {
    origin: String,
    url: String,
    credentials: bool,
    methods: Vec<String>,
    headers: Vec<String>,
    any_method: bool,
    any_headers: bool,
    until: Instant,
}

/// Referrer Policy(W3C Referrer Policy 3). `Origin` 헤더를 실을지·`null`로 바꿀지 판단하는 데 쓴다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReferrerPolicy {
    NoReferrer,
    NoReferrerWhenDowngrade,
    SameOrigin,
    Origin,
    StrictOrigin,
    OriginWhenCrossOrigin,
    StrictOriginWhenCrossOrigin,
    UnsafeUrl,
}

impl ReferrerPolicy {
    /// 정책을 정하지 않은 문서의 기본값.
    pub const DEFAULT: ReferrerPolicy = ReferrerPolicy::StrictOriginWhenCrossOrigin;

    pub fn parse_token(t: &str) -> Option<ReferrerPolicy> {
        Some(match t.trim().to_ascii_lowercase().as_str() {
            "no-referrer" => ReferrerPolicy::NoReferrer,
            "no-referrer-when-downgrade" => ReferrerPolicy::NoReferrerWhenDowngrade,
            "same-origin" => ReferrerPolicy::SameOrigin,
            "origin" => ReferrerPolicy::Origin,
            "strict-origin" => ReferrerPolicy::StrictOrigin,
            "origin-when-cross-origin" => ReferrerPolicy::OriginWhenCrossOrigin,
            "strict-origin-when-cross-origin" => ReferrerPolicy::StrictOriginWhenCrossOrigin,
            "unsafe-url" => ReferrerPolicy::UnsafeUrl,
            _ => return None,
        })
    }

    /// `Referrer-Policy` 헤더 값("parse a referrer policy from a Referrer-Policy header"): 쉼표로 나눈 토큰 가운데 알아듣는 마지막 것이다.
    pub fn parse_list(v: &str) -> Option<ReferrerPolicy> {
        v.split(',').filter_map(ReferrerPolicy::parse_token).last()
    }
}

/// 이 문서가 시작되도록 한 쪽: 폼 제출처럼 다른 문서에서 출발한 탐색 요청의 request origin과 referrer policy는 출발한 문서의 것이다(HTML "navigate").
#[derive(Clone, Debug)]
pub struct Initiator {
    pub url: Url,
    pub policy: ReferrerPolicy,
}

/// 한 문서에 묶인 Fetch 환경.
pub struct FetchCtx {
    pub net: Rc<Net>,
    /// 문서 주소: 요청 origin과 SameSite 판단의 기준(문서 이동마다 새로 만든다).
    pub doc_url: Url,
    /// 문서 탐색 요청에서만 있다: 탐색을 시작한 문서. 있으면 `Origin` 헤더·tainted origin 판단의 request origin과 referrer policy는 이쪽이다.
    pub initiator: RefCell<Option<Initiator>>,
    /// 페이지 스크립트가 만든 쿠키(읽기 하나의 수명 동안 문서 이동 사이에서 이어진다).
    pub jar: Rc<Jar>,
    /// 요청 하나의 시간 상한과 읽기 전체의 마감.
    pub request_timeout: Duration,
    pub deadline: Cell<Option<Instant>>,
    preflights: RefCell<Vec<Preflight>>,
}

impl FetchCtx {
    pub fn new(net: Rc<Net>, doc_url: Url, jar: Rc<Jar>) -> Rc<FetchCtx> {
        Rc::new(FetchCtx { net, doc_url, initiator: RefCell::new(None), jar, request_timeout: Duration::from_secs(30), deadline: Cell::new(None), preflights: RefCell::new(Vec::new()) })
    }

    pub fn origin(&self) -> String {
        self.doc_url.origin().ascii_serialization()
    }

    /// 요청의 request origin이 되는 문서 주소와 referrer policy: 탐색 요청은 출발한 문서, 그 밖은 이 문서.
    fn request_origin_source(&self) -> (Url, ReferrerPolicy) {
        match &*self.initiator.borrow() {
            Some(i) => (i.url.clone(), i.policy),
            None => (self.doc_url.clone(), ReferrerPolicy::DEFAULT),
        }
    }

    fn hop_timeout(&self) -> Result<Duration, FetchFail> {
        match self.deadline.get() {
            None => Ok(self.request_timeout),
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(FetchFail::Network("the read's time is up".into()));
                }
                Ok(self.request_timeout.min(left))
            }
        }
    }
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn set_header(h: &mut Vec<(String, String)>, name: &str, value: String) {
    h.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    h.push((name.to_owned(), value));
}

/// 응답 상태 코드의 이유 문구(HTTP/1.1의 관례. wire는 문구를 전달하지 않는다).
pub fn status_text(code: u16) -> &'static str {
    match code {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        418 => "I'm a teapot",
        422 => "Unprocessable Entity",
        425 => "Too Early",
        429 => "Too Many Requests",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

// ---- 헤더 분류 (Fetch 2.2)

/// forbidden request-header 이름(소문자). JS는 이 헤더를 정할 수 없다. `proxy-`·`sec-`로 시작하는 이름도 같다.
pub fn is_forbidden_request_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
    ) || n.starts_with("proxy-")
        || n.starts_with("sec-")
}

fn is_forbidden_method(m: &str) -> bool {
    ["connect", "trace", "track"].iter().any(|f| m.eq_ignore_ascii_case(f))
}

/// 메서드 정규화(Fetch "normalize a method"): GET·HEAD·POST·PUT·DELETE·OPTIONS는 대문자로, 그 밖은 그대로.
pub fn normalize_method(m: &str) -> String {
    for k in ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"] {
        if m.eq_ignore_ascii_case(k) {
            return k.to_owned();
        }
    }
    m.to_owned()
}

fn is_request_body_header(name: &str) -> bool {
    matches!(name, "content-encoding" | "content-language" | "content-location" | "content-type" | "content-length")
}

fn unsafe_header_bytes(v: &str) -> bool {
    v.bytes().any(|b| (b < 0x20 && b != 0x09) || matches!(b, b'"' | b'(' | b')' | b':' | b'<' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']' | b'{' | b'}' | 0x7f))
}

/// CORS-safelisted request-header인가(Fetch 2.2: 이름과 값 모두 따진다).
pub fn is_safelisted_request_header(name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    match name.to_ascii_lowercase().as_str() {
        "accept" => !value.bytes().any(|b| (b < 0x20 && b != 0x09) || b == 0x7f || matches!(b, b'"' | b'(' | b')' | b':' | b'<' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']' | b'{' | b'}')),
        "accept-language" | "content-language" => value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')),
        "content-type" => {
            if unsafe_header_bytes(value) {
                return false;
            }
            matches!(mime_essence(value).as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
        }
        "range" => {
            // "bytes=" 숫자 "-" [숫자]
            let Some(r) = value.strip_prefix("bytes=") else { return false };
            let Some((a, b)) = r.split_once('-') else { return false };
            !a.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit())
        }
        _ => false,
    }
}

/// no-CORS-safelisted request-header인가(Fetch 2.2): 이름이 accept·accept-language·content-language·content-type 중 하나이고 CORS-safelisted이기도 하다.
/// `range`는 CORS-safelisted지만 no-cors 요청에는 실리지 못한다.
pub fn is_no_cors_safelisted_request_header(name: &str, value: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "accept" | "accept-language" | "content-language" | "content-type") && is_safelisted_request_header(name, value)
}

/// request-no-cors guard를 거친 헤더 목록(Fetch 5.2 "append"): 같은 이름의 앞선 값과 ", "로 이은 값이 no-CORS-safelisted가 아니면 그 줄은 버린다.
/// 앞선 줄은 그대로 남는다. JS의 `Headers`가 이미 같은 규칙을 지키므로 이것은 두 번째 방어선이다.
fn no_cors_filtered(headers: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in headers {
        let earlier: Vec<&str> = out.iter().filter(|(n, _)| *n == k).map(|(_, x)| x.as_str()).collect();
        let combined = if earlier.is_empty() { v.clone() } else { format!("{}, {}", earlier.join(", "), v) };
        if is_no_cors_safelisted_request_header(&k, &combined) {
            out.push((k, v));
        }
    }
    out
}

/// CORS-unsafe request-header names(Fetch 2.2): safelist에 들지 않는 이름과, safelist에 든 값들의 바이트 합이 1024를 넘을 때는 safelist에 든 이름까지
/// 모두 더한 소문자 정렬·중복 제거 목록.
pub fn cors_unsafe_request_header_names(headers: &[(String, String)]) -> Vec<String> {
    let mut unsafe_names: Vec<String> = Vec::new();
    let mut potentially: Vec<String> = Vec::new();
    let mut safelisted_size = 0usize;
    for (k, v) in headers {
        if is_safelisted_request_header(k, v) {
            potentially.push(k.to_ascii_lowercase());
            safelisted_size += v.len();
        } else {
            unsafe_names.push(k.to_ascii_lowercase());
        }
    }
    if safelisted_size > 1024 {
        unsafe_names.append(&mut potentially);
    }
    unsafe_names.sort();
    unsafe_names.dedup();
    unsafe_names
}

/// Fetch "determine nosniff": `X-Content-Type-Options`를 쉼표로 나눈 첫 값이 `nosniff`인가(대소문자 무시).
pub fn has_nosniff(headers: &[(String, String)]) -> bool {
    header(headers, "x-content-type-options").and_then(|v| v.split(',').next()).is_some_and(|f| f.trim().eq_ignore_ascii_case("nosniff"))
}

/// 소문자 MIME essence(`type/subtype`, 매개변수 제외).
pub fn mime_essence(v: &str) -> String {
    v.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

// ---- data: URL (Fetch "data: URL processor", RFC 2397 + WHATWG Fetch 3.? scheme fetch)

/// 소문자 ASCII 공백 집합(Infra "ASCII whitespace").
fn is_ascii_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

/// URL 표준의 percent-decode: `%XX`가 올바르면 그 바이트, 아니면 글자 그대로.
fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Infra "forgiving-base64 decode": 공백을 지우고, 길이가 4의 배수면 끝의 `=`를 최대 둘 떼며, 알파벳 밖의 글자나 나머지 1은 실패다.
fn forgiving_base64(input: &[u8]) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = input.iter().copied().filter(|c| !is_ascii_ws(*c)).collect();
    if data.len() % 4 == 0 {
        for _ in 0..2 {
            if data.last() == Some(&b'=') {
                data.pop();
            }
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in &data {
        acc = (acc << 6) | u32::from(val(c)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// `data:` 주소를 (MIME 형식 문자열, 본문)으로 푼다. 형식이 없거나 잘못되면 `text/plain;charset=US-ASCII`다.
pub fn parse_data_url(url: &Url) -> Result<(String, Vec<u8>), String> {
    let mut u = url.clone();
    u.set_fragment(None);
    let rest = u.as_str().strip_prefix("data:").ok_or("not a data: URL")?;
    let (meta, payload) = rest.split_once(',').ok_or("a data: URL needs a comma before its data")?;
    let mut body = percent_decode_bytes(payload);
    let mut mime = meta.trim_matches(|c: char| c.is_ascii() && is_ascii_ws(c as u8)).to_owned();
    // 끝이 `;` + 공백 0개 이상 + `base64`(대소문자 무시)면 본문은 base64다
    let lower = mime.to_ascii_lowercase();
    if let Some(head) = lower.strip_suffix("base64") {
        let head = head.trim_end_matches(' ');
        if let Some(cut) = head.strip_suffix(';') {
            mime.truncate(cut.len());
            body = forgiving_base64(&body).ok_or("the base64 data of the data: URL is invalid")?;
        }
    }
    if mime.starts_with(';') {
        mime.insert_str(0, "text/plain");
    }
    let essence = mime_essence(&mime);
    let well_formed = essence.split_once('/').is_some_and(|(t, s)| !t.is_empty() && !s.is_empty() && !essence.contains(char::is_whitespace));
    if !well_formed {
        mime = "text/plain;charset=US-ASCII".to_owned();
    }
    Ok((mime, body))
}

/// Fetch "scheme fetch"의 data: 갈래. 네트워크도 CORS도 거치지 않고 GET만 받으며 응답은 basic이다.
fn data_scheme_fetch(spec: &FetchSpec, hop: &Hop) -> Result<FetchOutput, FetchFail> {
    if hop.method != "GET" {
        return Err(FetchFail::Network(format!("method {} is not allowed for a data: URL", hop.method)));
    }
    let (mime, body) = parse_data_url(&hop.url).map_err(FetchFail::Network)?;
    if spec.dest == Dest::Script {
        let e = mime_essence(&mime);
        if e.starts_with("audio/") || e.starts_with("image/") || e.starts_with("video/") || e == "text/csv" {
            return Err(FetchFail::Network(format!("the MIME type {e:?} is blocked for scripts")));
        }
    }
    Ok(FetchOutput { url: hop.url.clone(), status: 200, headers: vec![("content-type".into(), mime)], body, tainting: Tainting::Basic, redirected: false, opaque_redirect: false })
}

const SAFELISTED_RESPONSE_HEADERS: [&str; 7] = ["cache-control", "content-language", "content-length", "content-type", "expires", "last-modified", "pragma"];

fn list_values(v: &str) -> Vec<String> {
    v.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()
}

// ---- 한 걸음

struct Hop {
    method: String,
    url: Url,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.origin() == b.origin()
}

fn is_redirect_status(s: u16) -> bool {
    matches!(s, 301 | 302 | 303 | 307 | 308)
}

impl FetchCtx {
    async fn send_hop(&self, hop: &Hop, credentials: bool, extra: Vec<(String, String)>, speculative: bool, max_bytes: Option<usize>) -> Result<PortResponse, FetchFail> {
        let timeout = self.hop_timeout()?;
        let mut headers = hop.headers.clone();
        for (k, v) in extra {
            set_header(&mut headers, &k, v);
        }
        if header(&headers, "user-agent").is_none() {
            headers.push(("user-agent".into(), USER_AGENT.into()));
        }
        // 페이지 쿠키: credentials가 허용된 걸음에만(Cookie는 forbidden 헤더이므로 JS가 정한 것은 이미 걸러졌다)
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("cookie"));
        if credentials {
            let ctx = if same_site(&self.doc_url, &hop.url) { SiteContext::SameSite } else { SiteContext::CrossSite };
            if let Some(c) = self.jar.header_for(&hop.url, ctx) {
                headers.push(("cookie".into(), c));
            }
        }
        let req = PortRequest { method: hop.method.clone(), url: hop.url.as_str().to_owned(), headers, body: hop.body.clone().unwrap_or_default(), credentials, timeout, max_bytes };
        self.net.send_with(req, speculative).await.map_err(|e| match e {
            PortError::Request(m) => FetchFail::Network(m),
            PortError::Channel(m) => FetchFail::Channel(m),
        })
    }

    /// CORS check(Fetch 3.2.5). 실패 사유를 돌려준다.
    fn cors_check(&self, resp: &PortResponse, credentials: bool, origin_value: &str) -> Result<(), String> {
        let acao: Vec<&str> = resp.headers.iter().filter(|(k, _)| k == "access-control-allow-origin").map(|(_, v)| v.as_str()).collect();
        let Some(&v) = acao.first() else { return Err("no Access-Control-Allow-Origin header".into()) };
        if acao.len() != 1 || v.contains(',') {
            return Err("Access-Control-Allow-Origin must have exactly one value".into());
        }
        if !credentials && v == "*" {
            return Ok(());
        }
        if v != origin_value {
            return Err(format!("Access-Control-Allow-Origin is {v:?}, not the origin {origin_value:?}"));
        }
        if !credentials {
            return Ok(());
        }
        match header(&resp.headers, "access-control-allow-credentials") {
            Some("true") => Ok(()),
            _ => Err("credentials were included but Access-Control-Allow-Credentials is not \"true\"".into()),
        }
    }

    async fn preflight(&self, hop: &Hop, credentials: bool, origin_value: &str, unsafe_names: &[String], speculative: bool) -> Result<(), FetchFail> {
        let url_s = hop.url.as_str().to_owned();
        let now = Instant::now();
        {
            let mut cache = self.preflights.borrow_mut();
            cache.retain(|p| p.until > now);
            let hit = cache.iter().any(|p| {
                p.origin == origin_value
                    && p.url == url_s
                    && p.credentials == credentials
                    && (p.any_method || ["GET", "HEAD", "POST"].contains(&hop.method.as_str()) || p.methods.iter().any(|m| *m == hop.method))
                    && unsafe_names.iter().all(|n| p.headers.iter().any(|h| h == n) || (p.any_headers && n != "authorization"))
            });
            if hit {
                return Ok(());
            }
        }
        let mut extra = vec![
            ("accept".to_owned(), "*/*".to_owned()),
            ("access-control-request-method".to_owned(), hop.method.clone()),
            ("origin".to_owned(), origin_value.to_owned()),
        ];
        if !unsafe_names.is_empty() {
            extra.push(("access-control-request-headers".into(), unsafe_names.join(",")));
        }
        let pf = Hop { method: "OPTIONS".into(), url: hop.url.clone(), headers: Vec::new(), body: None };
        // preflight에는 사용자 자격 증명을 싣지 않는다(Fetch 4.8: credentials mode가 same-origin이고 요청은 cross-origin이다)
        let resp = self.send_hop(&pf, false, extra, speculative, None).await?;
        if !(200..=299).contains(&resp.status) {
            return Err(FetchFail::Network(format!("preflight response has HTTP status {}", resp.status)));
        }
        self.cors_check(&resp, credentials, origin_value).map_err(|m| FetchFail::Network(format!("preflight: {m}")))?;
        let allow_methods = header(&resp.headers, "access-control-allow-methods").map(list_values).unwrap_or_default();
        let allow_headers: Vec<String> = header(&resp.headers, "access-control-allow-headers").map(list_values).unwrap_or_default().into_iter().map(|h| h.to_ascii_lowercase()).collect();
        let any_method = !credentials && allow_methods.iter().any(|m| m == "*");
        let any_headers = !credentials && allow_headers.iter().any(|h| h == "*");
        if !(["GET", "HEAD", "POST"].contains(&hop.method.as_str()) || any_method || allow_methods.iter().any(|m| *m == hop.method)) {
            return Err(FetchFail::Network(format!("method {} is not in Access-Control-Allow-Methods", hop.method)));
        }
        for n in unsafe_names {
            let listed = allow_headers.iter().any(|h| h == n);
            // `*`는 Authorization을 덮지 못한다(Fetch 4.8)
            if !(listed || (any_headers && n != "authorization")) {
                return Err(FetchFail::Network(format!("request header {n} is not in Access-Control-Allow-Headers")));
            }
        }
        let max_age = header(&resp.headers, "access-control-max-age").and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(5).min(7200);
        if max_age > 0 {
            let mut cache = self.preflights.borrow_mut();
            if cache.len() >= 64 {
                cache.remove(0);
            }
            cache.push(Preflight {
                origin: origin_value.to_owned(),
                url: url_s,
                credentials,
                methods: allow_methods,
                headers: allow_headers,
                any_method,
                any_headers,
                until: now + Duration::from_secs(max_age),
            });
        }
        Ok(())
    }

    /// Fetch "append a request Origin header": response tainting이 cors이면 항상 싣고, 아니면 GET·HEAD가 아닌 요청에 싣는다.
    /// mode가 cors가 아닌 요청(no-cors·same-origin·탐색)은 request의 referrer policy에 따라 헤더를 빼거나 `null`로 바꾼다. `origin_url`은
    /// request origin을 낳은 문서 주소다: 폼 제출 같은 탐색은 제출한 문서(`initiator`)이고 도착할 문서가 아니다. 이 엔진은 `referrerPolicy` 옵션을
    /// 다루지 않으므로 문서 하위 요청은 기본값(strict-origin-when-cross-origin)을 쓰고, 탐색 요청은 출발한 문서의 정책을 쓴다.
    fn request_origin_header(&self, spec: &FetchSpec, tainting: Tainting, hop: &Hop, serialized: &str, origin_url: &Url, policy: ReferrerPolicy) -> Option<String> {
        if tainting == Tainting::Cors {
            return Some(serialized.to_owned());
        }
        if ["GET", "HEAD"].contains(&hop.method.as_str()) {
            return None;
        }
        let mut o = serialized.to_owned();
        if spec.mode != Mode::Cors {
            let downgrade = origin_url.origin().is_tuple() && origin_url.scheme() == "https" && hop.url.scheme() != "https";
            match policy {
                // Fetch: "no-referrer"는 헤더를 빼는 것이 아니라 serializedOrigin을 `null`로 바꾼 뒤 그대로 붙인다
                ReferrerPolicy::NoReferrer => o = "null".to_owned(),
                ReferrerPolicy::NoReferrerWhenDowngrade | ReferrerPolicy::StrictOrigin | ReferrerPolicy::StrictOriginWhenCrossOrigin if downgrade => o = "null".to_owned(),
                ReferrerPolicy::SameOrigin if !same_origin(origin_url, &hop.url) => o = "null".to_owned(),
                _ => {}
            }
        }
        Some(o)
    }

    /// 요청 하나를 끝까지 가져온다(리다이렉트·preflight 포함).
    pub async fn fetch(&self, spec: FetchSpec) -> Result<FetchOutput, FetchFail> {
        let method = normalize_method(&spec.method);
        if is_forbidden_method(&method) {
            return Err(FetchFail::Network(format!("method {method} is forbidden")));
        }
        // 문서·스크립트 요청이 아닌 것은 JS가 정한 헤더에서 forbidden 이름을 한 번 더 걸러 낸다(JS의 검사에 기대지 않는다)
        let mut headers: Vec<(String, String)> = spec.headers.iter().filter(|(k, _)| spec.dest == Dest::Document || !is_forbidden_request_header(k)).map(|(k, v)| (k.to_ascii_lowercase(), v.clone())).collect();
        if spec.mode == Mode::NoCors {
            if !["GET", "HEAD", "POST"].contains(&method.as_str()) {
                return Err(FetchFail::Network(format!("method {method} is not allowed in no-cors mode")));
            }
            headers = no_cors_filtered(headers);
        }
        let mut hop = Hop { method, url: spec.url.clone(), headers, body: spec.body.clone() };
        if hop.url.scheme() == "data" {
            // 네트워크도 CORS도 거치지 않지만 요청 수와 누적 바이트의 한도는 그대로 센다
            let port_fail = |e: PortError| match e {
                PortError::Channel(m) => FetchFail::Channel(m),
                PortError::Request(m) => FetchFail::Network(m),
            };
            self.net.begin_local().map_err(port_fail)?;
            let out = data_scheme_fetch(&spec, &hop)?;
            self.net.charge_local(out.body.len()).map_err(port_fail)?;
            return Ok(out);
        }
        if !matches!(hop.url.scheme(), "http" | "https") {
            return Err(FetchFail::Network(format!("unsupported url scheme {:?}", hop.url.scheme())));
        }
        // request origin: 탐색 요청은 탐색을 시작한 문서의 origin이다(도착할 문서가 아니다)
        let (origin_doc, policy) = self.request_origin_source();
        let doc = &origin_doc;
        let mut redirected = false;
        let mut hops = 0u32;
        let mut tainted_origin = false;
        let mut tainting = Tainting::Basic;
        loop {
            // main fetch의 response tainting: 아직 basic인 요청이 다른 출처를 만났을 때만 바뀐다. 한 번 cors·opaque가 되면 요청이
            // 출처가 같은 주소로 되돌아와도(리다이렉트) 그대로이다.
            let cross = !same_origin(doc, &hop.url);
            match spec.mode {
                Mode::SameOrigin if cross => return Err(FetchFail::Network("cross-origin request in same-origin mode".into())),
                Mode::Cors if cross && tainting == Tainting::Basic => tainting = Tainting::Cors,
                Mode::NoCors if cross && tainting == Tainting::Basic => tainting = Tainting::Opaque,
                _ => {}
            }
            let origin_value = if tainted_origin { "null".to_owned() } else { doc.origin().ascii_serialization() };
            // HTTP-network-or-cache fetch의 includeCredentials: credentials mode가 include이거나, same-origin이고 response tainting이 basic일 때
            let credentials = match spec.credentials {
                Credentials::Include => true,
                Credentials::SameOrigin => tainting == Tainting::Basic,
                Credentials::Omit => false,
            };
            let mut extra: Vec<(String, String)> = Vec::new();
            if header(&hop.headers, "accept").is_none() {
                let accept = match spec.dest {
                    Dest::Document => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                    Dest::Style => "text/css,*/*;q=0.1",
                    _ => "*/*",
                };
                extra.push(("accept".into(), accept.into()));
            }
            if spec.dest == Dest::Document && header(&hop.headers, "accept-language").is_none() {
                extra.push(("accept-language".into(), "en-US,en;q=0.9".into()));
            }
            if tainting == Tainting::Cors {
                // 단순 요청이 아니거나 use-CORS-preflight 플래그가 켜져 있으면 preflight (Fetch 4.7). tainting이 cors인 걸음은 출처가 같은 주소로
                // 되돌아온 리다이렉트 걸음도 같다.
                let unsafe_names = cors_unsafe_request_header_names(&hop.headers);
                if !["GET", "HEAD", "POST"].contains(&hop.method.as_str()) || !unsafe_names.is_empty() || spec.use_preflight {
                    self.preflight(&hop, credentials, &origin_value, &unsafe_names, spec.speculative).await?;
                }
            }
            if let Some(o) = self.request_origin_header(&spec, tainting, &hop, &origin_value, doc, policy) {
                extra.push(("origin".into(), o));
            }
            let resp = self.send_hop(&hop, credentials, extra, spec.speculative, spec.max_bytes).await?;
            // 요청의 response tainting이 cors이면 CORS check를 한다(출처가 같은 주소로 돌아온 걸음도 포함)
            if tainting == Tainting::Cors {
                self.cors_check(&resp, credentials, &origin_value).map_err(|m| FetchFail::Network(format!("CORS: {m}")))?;
            }
            if is_redirect_status(resp.status) {
                if let Some(loc) = header(&resp.headers, "location").map(str::to_owned) {
                    match spec.redirect {
                        RedirectMode::Error => return Err(FetchFail::Network("a redirect was received with redirect: \"error\"".into())),
                        RedirectMode::Manual => {
                            return Ok(FetchOutput { url: hop.url, status: 0, headers: Vec::new(), body: Vec::new(), tainting, redirected, opaque_redirect: true });
                        }
                        RedirectMode::Follow => {}
                    }
                    let next = hop.url.join(&loc).map_err(|_| FetchFail::Network("the redirect location is not a valid URL".into()))?;
                    if !matches!(next.scheme(), "http" | "https") {
                        return Err(FetchFail::Network(format!("redirect to the unsupported scheme {:?}", next.scheme())));
                    }
                    hops += 1;
                    if hops > MAX_REDIRECTS {
                        return Err(FetchFail::Network(format!("more than {MAX_REDIRECTS} redirects")));
                    }
                    let next_cross = !same_origin(doc, &next);
                    if spec.mode == Mode::Cors && (!next.username().is_empty() || next.password().is_some()) && next_cross {
                        return Err(FetchFail::Network("redirect to a URL with credentials in cors mode".into()));
                    }
                    // 출처가 바뀌는 걸음: 요청 출처가 이미 다른 곳을 거쳤으면 Origin은 "null"이 되고, 민감한 헤더를 지운다
                    if !same_origin(&hop.url, &next) {
                        if cross {
                            tainted_origin = true;
                        }
                        hop.headers.retain(|(k, _)| !matches!(k.as_str(), "authorization" | "proxy-authorization" | "cookie" | "cookie2"));
                    }
                    let to_get = (matches!(resp.status, 301 | 302) && hop.method == "POST") || (resp.status == 303 && !["GET", "HEAD"].contains(&hop.method.as_str()));
                    if to_get {
                        hop.method = "GET".into();
                        hop.body = None;
                        hop.headers.retain(|(k, _)| !is_request_body_header(k));
                    }
                    hop.url = next;
                    redirected = true;
                    continue;
                }
            }
            // main fetch: 응답 걸러내기 전의 내부 응답(`resp`)으로 MIME 형식 차단과 nosniff 차단을 판단한다(Fetch "should internalResponse to request be
            // blocked due to its MIME type·nosniff"). CORS 응답 필터는 `x-content-type-options`를 지우므로 걸러진 헤더로는 nosniff를 알 수 없다.
            if spec.dest == Dest::Script {
                let essence = header(&resp.headers, "content-type").map(mime_essence).filter(|e| e.contains('/'));
                if let Some(e) = essence.as_deref() {
                    if e.starts_with("audio/") || e.starts_with("image/") || e.starts_with("video/") || e == "text/csv" {
                        return Err(FetchFail::Network(format!("the MIME type {e:?} is blocked for scripts")));
                    }
                }
                if has_nosniff(&resp.headers) && !essence.as_deref().is_some_and(is_javascript_mime) {
                    return Err(FetchFail::Network(format!("nosniff: expected a JavaScript MIME type but the server responded with {:?}", essence.as_deref().unwrap_or("no Content-Type"))));
                }
            }
            let out_headers = match tainting {
                Tainting::Basic => resp.headers.iter().filter(|(k, _)| k != "set-cookie" && k != "set-cookie2").cloned().collect::<Vec<_>>(),
                Tainting::Cors => {
                    let exposed: Vec<String> = header(&resp.headers, "access-control-expose-headers").map(list_values).unwrap_or_default().into_iter().map(|h| h.to_ascii_lowercase()).collect();
                    let all = !credentials && exposed.iter().any(|h| h == "*");
                    resp.headers
                        .iter()
                        .filter(|(k, _)| k != "set-cookie" && k != "set-cookie2")
                        .filter(|(k, _)| SAFELISTED_RESPONSE_HEADERS.contains(&k.as_str()) || all || exposed.iter().any(|e| e == k))
                        .cloned()
                        .collect()
                }
                Tainting::Opaque => Vec::new(),
            };
            if tainting == Tainting::Opaque {
                if spec.expose_opaque_body {
                    return Ok(FetchOutput { url: hop.url, status: resp.status, headers: resp.headers, body: resp.body, tainting, redirected, opaque_redirect: false });
                }
                // 불투명 응답의 URL 목록은 비어 있다: 주소는 비고 `redirected`는 거짓이다(호출자는 `Tainting::Opaque`이면 주소를 빈 문자열로 노출한다)
                return Ok(FetchOutput { url: hop.url, status: 0, headers: Vec::new(), body: Vec::new(), tainting, redirected: false, opaque_redirect: false });
            }
            return Ok(FetchOutput { url: hop.url, status: resp.status, headers: out_headers, body: resp.body, tainting, redirected, opaque_redirect: false });
        }
    }
}

/// `Content-Type`에서 charset을 읽는 도우미(스크립트·XHR 본문 디코딩용).
pub fn header_value<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    header(h, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> (String, String) {
        let (m, b) = parse_data_url(&Url::parse(s).unwrap()).unwrap();
        (m, String::from_utf8_lossy(&b).into_owned())
    }

    #[test]
    fn data_urls_follow_the_fetch_data_url_processor() {
        assert_eq!(parse("data:text/javascript,export default 1"), ("text/javascript".into(), "export default 1".into()));
        assert_eq!(parse("data:text/javascript;charset=utf-8,a%20b%2Cc"), ("text/javascript;charset=utf-8".into(), "a b,c".into()));
        // 형식을 비우면 text/plain;charset=US-ASCII, 매개변수만 있으면 text/plain이 앞에 붙는다
        assert_eq!(parse("data:,hello"), ("text/plain;charset=US-ASCII".into(), "hello".into()));
        assert_eq!(parse("data:;charset=utf-8,hi"), ("text/plain;charset=utf-8".into(), "hi".into()));
        assert_eq!(parse("data:nonsense,x").0, "text/plain;charset=US-ASCII");
        // base64: 대소문자 무시, `;` 앞뒤 공백, 모자란 `=`, 줄바꿈 허용
        assert_eq!(parse("data:text/javascript;base64,ZXhwb3J0IGRlZmF1bHQgMQ==").1, "export default 1");
        assert_eq!(parse("data:text/javascript;BASE64,ZXhwb3J0IGRlZmF1bHQgMQ").1, "export default 1");
        assert_eq!(parse("data:text/javascript; base64,ZXhw%0Ab3J0").1, "export");
        // 조각은 본문이 아니다
        assert_eq!(parse("data:text/plain,abc#frag").1, "abc");
        // 잘못된 base64와 쉼표 없는 주소는 실패
        assert!(parse_data_url(&Url::parse("data:text/plain;base64,a").unwrap()).is_err());
        assert!(parse_data_url(&Url::parse("data:text/plain;base64,a$bc").unwrap()).is_err());
        assert!(parse_data_url(&Url::parse("data:text/plain").unwrap()).is_err());
        // 잘못된 %XX는 그대로 둔다
        assert_eq!(parse("data:text/plain,100%zz%4").1, "100%zz%4");
    }
}
