//! 중개자 본체: 읽기 한 번(헬퍼 프로세스 하나)을 맡아 헬퍼의 가져오기 요청을 검사하고 대신 보낸다.
//!
//! - 주소·메서드·헤더 검사(`policy.rs`), 이름 풀이와 주소 고정·프록시·TLS·본문 크기 제한은 `tabripple-fetch-guard`가 맡는다:
//!   이름을 한 번 풀어 검사한 바로 그 주소로 잇고, 프록시를 거칠 때도 검증한 IP만 넘긴다.
//!   리다이렉트는 따라가지 않는다(헬퍼가 다음 걸음을 새 요청으로 보내 같은 검사를 다시 받는다).
//! - 쿠키: 사용자 쿠키는 이 항아리에만 있다. 요청에 붙이는 것도, 응답의 Set-Cookie를 받는 것도 여기서 하고, 헬퍼에는 넘기지 않는다.
//!   항아리는 읽기 한 번이 끝나면 버린다(사용자 프로필에 되돌려 쓰지 않는다).
//! - 한도: 읽기 한 번의 요청 수, 동시 요청 수, 요청 하나의 시간·응답 크기, 응답 크기 합계, 세션 시간.
//! - 틀이 깨졌거나(길이·JSON·모르는 칸·버전·번호 중복) 하면 통로를 닫는다. 칸 하나가 틀린 요청은 그 요청만 거절한다.
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tabripple_cookie_state::{same_site, Jar, SameSite, Seed, SiteContext};
use tabripple_fetch_guard::{ByteBudget, Guard, GuardConfig, GuardError, ProxyEndpoint, ProxyEnv, ProxyMode, Request};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use url::Url;

use crate::policy;
use crate::wire::{self, FetchReply, FetchRequest, FrameError};

/// 이름 풀이 함수(시험에서 바꿔 끼운다)와 시스템 이름 풀이. 정의는 보호막에 있다.
pub use tabripple_fetch_guard::{system_lookup, LookupFn};

#[derive(Debug, Clone)]
pub struct Limits {
    /// 읽기 한 번에 보낼 수 있는 요청 수(리다이렉트 한 걸음, 하위 자원, 페이지의 fetch 하나하나가 각각 하나).
    pub max_fetches: u32,
    /// 동시에 처리하는 요청 수. 넘으면 다음 요청을 읽지 않고 기다린다.
    pub max_in_flight: usize,
    /// 요청 하나의 시간 상한(헬퍼가 더 길게 달라고 해도 이것까지만).
    pub max_fetch_timeout: Duration,
    /// 응답 본문 하나의 상한(풀어낸 뒤 바이트).
    pub max_response_bytes: usize,
    /// 응답 본문 합계 상한.
    pub max_total_response_bytes: u64,
    /// 세션 시간: 지나면 새 요청을 모두 거절한다.
    pub session_timeout: Option<Duration>,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_fetches: 400,
            max_in_flight: 8,
            max_fetch_timeout: Duration::from_secs(30),
            max_response_bytes: wire::MAX_REPLY_BODY_BYTES,
            max_total_response_bytes: 128 * 1024 * 1024,
            session_timeout: None,
        }
    }
}

/// 프록시 경로.
#[derive(Debug, Clone)]
pub enum ProxyChoice {
    /// 프록시 없이 직접.
    Direct,
    /// 이 프로세스 환경의 프록시(`HTTP_PROXY`·`HTTPS_PROXY`·`ALL_PROXY`, `NO_PROXY`). 에이전트가 쓴다.
    Env,
    /// 이 프록시(시험용).
    Explicit(String),
}

/// 브라우저에서 가져온 사용자 쿠키 한 개(CDP 모양). 값은 디버그 출력에 나오지 않는다.
#[derive(Clone, Deserialize)]
pub struct UserCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    #[serde(default = "slash")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default, rename = "httpOnly")]
    pub http_only: bool,
    #[serde(default, rename = "sameSite")]
    pub same_site: String,
    /// 초 단위 시각. 세션 쿠키는 없거나 0 이하다.
    #[serde(default)]
    pub expires: Option<f64>,
}

fn slash() -> String {
    "/".into()
}

impl std::fmt::Debug for UserCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserCookie").field("name", &self.name).field("domain", &self.domain).field("value", &"<hidden>").finish()
    }
}

/// 헬퍼에 보낸 바이트를 모두 모으는 시험용 기록(쿠키 값이 헬퍼에 건너가지 않았다는 증거).
pub type Tap = Arc<Mutex<Vec<u8>>>;

pub struct Config {
    /// 사용자가 읽으라고 한 주소(쿠키의 범위와 SameSite 판정의 기준).
    pub top_url: Url,
    /// 사용자가 로컬 주소를 직접 열라고 한 경우에만 켠다.
    pub allow_private_network: bool,
    pub cookies: Vec<UserCookie>,
    pub limits: Limits,
    pub proxy: ProxyChoice,
    /// 기본 웹 루트 인증서에 더할 PEM(시험용).
    pub extra_root_pem: Vec<u8>,
    /// 이름 풀이(없으면 시스템).
    pub lookup: Option<LookupFn>,
    pub tap: Option<Tap>,
}

impl Config {
    pub fn new(top_url: Url, allow_private_network: bool, cookies: Vec<UserCookie>) -> Config {
        Config { top_url, allow_private_network, cookies, limits: Limits::default(), proxy: ProxyChoice::Env, extra_root_pem: Vec::new(), lookup: None, tap: None }
    }
}

/// 세션이 끝난 뒤의 기록. 쿠키 값은 담지 않는다.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// 받은 요청 수(거절 포함).
    pub requests: u32,
    /// 바깥으로 보내 답을 받은 수.
    pub sent: u32,
    /// 정책·한도로 거절한 수.
    pub refused: u32,
    /// 보냈지만 실패한 수(연결·시간·크기).
    pub failed: u32,
    pub response_bytes: u64,
    /// 통로를 닫게 한 프로토콜 위반.
    pub violation: Option<String>,
    /// 항아리에 넣은 사용자 쿠키 수(이 주소의 사이트에 해당하는 것).
    pub cookies_seeded: usize,
    /// 거절·실패 이유(앞의 몇 개만).
    pub notes: Vec<String>,
}

struct Inner {
    top_url: Url,
    allow_private: bool,
    limits: Limits,
    guard: Guard,
    /// 응답 본문 합계 상한을 동시에 오는 응답들이 함께 지키게 하는 예산(원자적).
    budget: Arc<ByteBudget>,
    jar: Jar,
    tap: Option<Tap>,
    started: Instant,
    fetches: AtomicU32,
    report: Mutex<Report>,
    /// 세션의 첫 요청(= 사용자가 연 최상위 문서 탐색)인 `http://X` GET이 같은 호스트의 `https://X`로 리다이렉트한 경우, 그 목적지 주소.
    /// 세션에서 단 한 번, 첫 요청에서만 걸리고 다시 걸리지 않는다. 헬퍼가 보내는 바로 다음 요청이 무엇이든 그 요청에서 소비되거나 사라진다.
    /// 그 요청이 `credentials=true`인 목적지 GET이면 같은 사이트로 다룬다(로그인 쿠키(Lax)가 http→https 승격에서 사라지지 않게).
    upgrade: Mutex<Option<String>>,
}

#[derive(Clone)]
pub struct Broker {
    inner: Arc<Inner>,
}

enum Outcome {
    Sent(u64),
    Refused(String),
    Failed(String),
}

enum Fail {
    /// 정책·한도로 보내지 않았다.
    Refused(String),
    /// 보냈지만 실패했다.
    Failed(String),
}

impl Broker {
    pub fn new(cfg: Config) -> Result<Broker, String> {
        let proxy = match cfg.proxy {
            ProxyChoice::Direct => ProxyMode::Direct,
            ProxyChoice::Env => ProxyMode::Env(ProxyEnv::from_env()),
            ProxyChoice::Explicit(p) => ProxyMode::Explicit(ProxyEndpoint::parse(&p).map_err(|e| format!("bad proxy: {e}"))?),
        };
        let guard = Guard::new(GuardConfig { allow_private: cfg.allow_private_network, proxy, extra_root_pem: cfg.extra_root_pem, lookup: cfg.lookup.unwrap_or_else(system_lookup) })?;

        // 사용자 쿠키: 이 주소의 호스트에 해당하는 것만 항아리에 넣는다(에이전트가 이미 골랐지만 한 번 더)
        let host = cfg.top_url.host_str().unwrap_or("").to_string();
        let jar = Jar::new();
        let scoped: Vec<&UserCookie> = cfg.cookies.iter().filter(|c| !c.name.is_empty() && policy::domain_matches(&host, &c.domain)).collect();
        for c in &scoped {
            // 도메인의 점 규칙(점 없음 = 호스트 전용, 점 있음 = 도메인 쿠키)은 항아리가 CDP 방식대로 읽는다
            jar.seed(Seed {
                name: c.name.clone(),
                value: c.value.clone(),
                domain: c.domain.clone(),
                path: c.path.clone(),
                secure: c.secure,
                http_only: c.http_only,
                same_site: match c.same_site.as_str() {
                    "Strict" => SameSite::Strict,
                    "Lax" => SameSite::Lax,
                    "None" => SameSite::None,
                    _ => SameSite::Unspecified,
                },
                expires: c.expires.filter(|e| *e > 0.0).map(|e| e as i64),
            });
        }
        let report = Report { cookies_seeded: scoped.len(), ..Report::default() };
        let budget = ByteBudget::new(cfg.limits.max_total_response_bytes);
        Ok(Broker {
            inner: Arc::new(Inner {
                top_url: cfg.top_url,
                allow_private: cfg.allow_private_network,
                limits: cfg.limits,
                guard,
                budget,
                jar,
                tap: cfg.tap,
                started: Instant::now(),
                fetches: AtomicU32::new(0),
                report: Mutex::new(report),
                upgrade: Mutex::new(None),
            }),
        })
    }

    pub fn cookies_seeded(&self) -> usize {
        self.report().cookies_seeded
    }

    pub fn report(&self) -> Report {
        self.inner.report.lock().map(|r| r.clone()).unwrap_or_default()
    }

    /// 헬퍼의 요청 통로(`from_helper`)가 닫히거나 프로토콜 위반이 나올 때까지 요청을 받아 처리한다.
    pub async fn serve<R, W>(self, mut from_helper: R, to_helper: W) -> Report
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let writer = Arc::new(tokio::sync::Mutex::new(Some(to_helper)));
        let permits = Arc::new(tokio::sync::Semaphore::new(self.inner.limits.max_in_flight.max(1)));
        let in_flight: Arc<Mutex<HashSet<u32>>> = Arc::new(Mutex::new(HashSet::new()));
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            // 동시 처리 상한: 자리가 날 때까지 다음 요청을 읽지 않는다(헬퍼가 쌓아 둘 수 있는 메모리도 이만큼이다)
            let Ok(permit) = permits.clone().acquire_owned().await else { break };
            while tasks.try_join_next().is_some() {}
            let (head, body) = match wire::read_frame_async(&mut from_helper, wire::MAX_REQUEST_HEADER_BYTES, wire::MAX_REQUEST_BODY_BYTES).await {
                Ok(f) => f,
                Err(FrameError::Eof) => break,
                Err(e) => {
                    self.violation(format!("bad frame: {e}"));
                    break;
                }
            };
            let req: FetchRequest = match serde_json::from_slice(&head) {
                Ok(r) => r,
                Err(e) => {
                    self.violation(format!("bad request header: {e}"));
                    break;
                }
            };
            if req.v != wire::VERSION {
                self.violation(format!("unsupported protocol version {}", req.v));
                break;
            }
            if !in_flight.lock().map(|mut s| s.insert(req.id)).unwrap_or(false) {
                self.violation(format!("request id {} is already in flight", req.id));
                break;
            }
            let me = self.clone();
            let (writer, in_flight) = (writer.clone(), in_flight.clone());
            tasks.spawn(async move {
                let id = req.id;
                let (reply, mut reply_body) = me.handle(req, body).await;
                let mut head = serde_json::to_vec(&reply).unwrap_or_default();
                // 직렬화한 뒤에도 헬퍼의 상한 안이어야 한다(바이트가 JSON 이스케이프·대체 문자로 불어날 수 있다)
                if head.len() > wire::MAX_REPLY_HEADER_BYTES {
                    head = serde_json::to_vec(&FetchReply::failed(id, "response headers are too large")).unwrap_or_default();
                    reply_body.clear();
                }
                let frame = wire::encode_frame(&head, &reply_body);
                if let Some(tap) = &me.inner.tap {
                    if let Ok(mut t) = tap.lock() {
                        t.extend_from_slice(&frame);
                    }
                }
                let mut w = writer.lock().await;
                if let Some(w) = w.as_mut() {
                    let _ = w.write_all(&frame).await;
                    let _ = w.flush().await;
                }
                drop(w);
                if let Ok(mut s) = in_flight.lock() {
                    s.remove(&id);
                }
                drop(permit);
            });
        }
        // 위반이거나 헬퍼가 통로를 닫았다: 남은 요청은 버리고 답 통로를 닫는다(헬퍼의 남은 가져오기는 실패한다)
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        // 읽기가 끝났다: 재사용하려고 열어 둔 연결도 모두 닫는다(풀은 세션보다 오래 살지 않는다)
        self.inner.guard.close_idle();
        if let Some(mut w) = writer.lock().await.take() {
            let _ = w.shutdown().await;
        }
        self.report()
    }

    fn violation(&self, why: String) {
        if let Ok(mut r) = self.inner.report.lock() {
            r.violation.get_or_insert(why);
        }
    }

    fn note(&self, outcome: &Outcome) {
        if let Ok(mut r) = self.inner.report.lock() {
            r.requests += 1;
            match outcome {
                Outcome::Sent(n) => {
                    r.sent += 1;
                    r.response_bytes += n;
                }
                Outcome::Refused(m) => {
                    r.refused += 1;
                    if r.notes.len() < 20 {
                        r.notes.push(format!("refused: {m}"));
                    }
                }
                Outcome::Failed(m) => {
                    r.failed += 1;
                    if r.notes.len() < 20 {
                        r.notes.push(format!("failed: {m}"));
                    }
                }
            }
        }
    }

    async fn handle(&self, req: FetchRequest, body: Vec<u8>) -> (FetchReply, Vec<u8>) {
        let id = req.id;
        let (outcome, reply, reply_body) = match self.fetch(req, body).await {
            Ok((status, headers, body)) => (Outcome::Sent(body.len() as u64), FetchReply { v: wire::VERSION, id, status, headers, error: None }, body),
            Err(Fail::Refused(m)) => (Outcome::Refused(m.clone()), FetchReply::failed(id, m), Vec::new()),
            Err(Fail::Failed(m)) => (Outcome::Failed(m.clone()), FetchReply::failed(id, m), Vec::new()),
        };
        self.note(&outcome);
        (reply, reply_body)
    }

    fn session_left(&self) -> Option<Duration> {
        self.inner.limits.session_timeout.map(|t| t.saturating_sub(self.inner.started.elapsed()))
    }

    async fn fetch(&self, req: FetchRequest, body: Vec<u8>) -> Result<(u16, Vec<(String, String)>, Vec<u8>), Fail> {
        let inner = &self.inner;
        let n = inner.fetches.fetch_add(1, Ordering::SeqCst) + 1;
        if n > inner.limits.max_fetches {
            return Err(Fail::Refused(format!("fetch limit reached ({} requests per read)", inner.limits.max_fetches)));
        }
        let left = self.session_left();
        if left.is_some_and(|l| l.is_zero()) {
            return Err(Fail::Refused("the read's time is up".into()));
        }
        let method = policy::check_method(&req.method).map_err(Fail::Refused)?;
        let url = policy::check_url(&req.url, inner.allow_private).map_err(Fail::Refused)?;
        if !body.is_empty() && matches!(method, http::Method::GET | http::Method::HEAD) {
            return Err(Fail::Refused(format!("a {method} request cannot have a body")));
        }
        let clean = policy::clean_request_headers(&req.headers).map_err(Fail::Refused)?;
        let mut headers = clean.headers;
        if let Some(cookie) = self.cookie_header(&url, &method, req.credentials, clean.page_cookie.as_deref()) {
            let v = http::HeaderValue::from_str(&cookie).map_err(|_| Fail::Refused("invalid cookie header".into()))?;
            headers.insert(http::header::COOKIE, v);
        }

        let mut timeout = Duration::from_millis(req.timeout_ms.max(1)).min(inner.limits.max_fetch_timeout);
        if let Some(l) = left {
            timeout = timeout.min(l);
        }
        let request = Request {
            method: method.clone(),
            url: url.clone(),
            headers,
            body,
            timeout,
            // 요청이 더 작은 상한을 알렸으면 거기서 멈춘다(그 바이트만 예산에서 빠지고, 넘는 응답은 실패로 예산을 되돌린다)
            max_body: inner.limits.max_response_bytes.min(wire::MAX_REPLY_BODY_BYTES).min(req.max_bytes.map_or(usize::MAX, |m| usize::try_from(m).unwrap_or(usize::MAX))),
            budget: Some(inner.budget.clone()),
        };
        let resp = inner.guard.send(request).await.map_err(|e| match e {
            GuardError::Refused(m) => Fail::Refused(m),
            GuardError::Failed(m) => Fail::Failed(m),
        })?;
        // 쿠키 심기는 이 항아리에만(엔진이 쿠키를 실을 요청이라고 한 경우만)
        if req.credentials {
            for (k, v) in &resp.headers {
                if k == "set-cookie" {
                    inner.jar.store_set_cookie(v, &url);
                }
            }
        }
        self.note_upgrade_redirect(n == 1, &method, &url, resp.status, &resp.headers);
        let mut out_headers = Vec::new();
        let mut header_bytes = 0usize;
        for (k, v) in resp.headers {
            if !policy::passes_to_helper(&k) {
                continue;
            }
            header_bytes += k.len() + v.len() + 8;
            if header_bytes > wire::MAX_REPLY_HEADER_BYTES / 2 || out_headers.len() >= 256 {
                return Err(Fail::Failed(format!("{url}: response headers are too large")));
            }
            out_headers.push((k, v));
        }
        Ok((resp.status, out_headers, resp.body))
    }

    /// 사용자가 연 주소(`http://X`)를 GET한 응답이 같은 호스트의 `https://X`로 보내는 리다이렉트이면 그 목적지를 기억한다.
    /// 브라우저는 최상위 탐색의 리다이렉트 한 걸음을 같은 사이트로 보므로, 그 한 걸음에만 쿠키(Lax 포함)를 싣는다.
    /// `first`는 이 요청이 세션의 첫 요청인지 여부다. 첫 요청(최상위 문서 탐색)에서만 걸고, 같은 주소를 다시 읽어도 다시 걸지 않는다.
    fn note_upgrade_redirect(&self, first: bool, method: &http::Method, url: &Url, status: u16, headers: &[(String, String)]) {
        if !first {
            return;
        }
        let top = &self.inner.top_url;
        let is_top = url.scheme() == "http" && top.scheme() == "http" && url.as_str().split('#').next() == top.as_str().split('#').next();
        if !is_top || *method != http::Method::GET || !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return;
        }
        let Some(target) = headers.iter().find(|(k, _)| k == "location").and_then(|(_, v)| url.join(v).ok()) else { return };
        let same_host = target.host_str().is_some_and(|h| url.host_str().is_some_and(|u| h.eq_ignore_ascii_case(u)));
        if target.scheme() == "https" && same_host {
            if let Ok(mut u) = self.inner.upgrade.lock() {
                *u = Some(target.to_string());
            }
        }
    }

    /// 이 요청에 실을 Cookie 헤더: 엔진이 쿠키를 실을 요청이라고 했으면 항아리에서 고른 것, 그리고 페이지 스크립트가 만든 쿠키
    /// (헬퍼가 보낸 것, 이름이 겹치면 사용자 쿠키가 이긴다).
    fn cookie_header(&self, url: &Url, method: &http::Method, credentials: bool, page_cookie: Option<&str>) -> Option<String> {
        let mut pairs: Vec<String> = Vec::new();
        let mut names: HashSet<String> = HashSet::new();
        // 승격 허용은 이 요청이 무엇이든(credentials 여부·메서드·주소와 상관없이) 여기서 꺼낸다: 맞으면 쓰고, 아니면 사라진다
        let allowed = self.inner.upgrade.lock().ok().and_then(|mut u| u.take());
        if credentials {
            let upgraded = *method == http::Method::GET && allowed.as_deref() == Some(url.as_str());
            let ctx = if upgraded || same_site(&self.inner.top_url, url) { SiteContext::SameSite } else { SiteContext::CrossSite };
            let h = self.inner.jar.header_for(url, ctx).unwrap_or_default();
            for p in policy::cookie_pairs(&h) {
                names.insert(policy::cookie_name(p).to_string());
                pairs.push(p.to_string());
            }
        }
        if let Some(pc) = page_cookie {
            for p in policy::cookie_pairs(pc) {
                if names.insert(policy::cookie_name(p).to_string()) {
                    pairs.push(p.to_string());
                }
            }
        }
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broker(top: &str) -> Broker {
        let cookie = |name: &str, same_site: &str| UserCookie {
            name: name.into(),
            value: "v".into(),
            domain: "example.com".into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: same_site.into(),
            expires: None,
        };
        let mut cfg = Config::new(Url::parse(top).unwrap(), false, vec![cookie("lax", "Lax"), cookie("strict", "Strict")]);
        cfg.proxy = ProxyChoice::Direct;
        Broker::new(cfg).unwrap()
    }

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn redirect(to: &str) -> Vec<(String, String)> {
        vec![("location".into(), to.into())]
    }

    #[test]
    fn an_http_page_does_not_make_https_requests_same_site_except_the_one_redirect_hop() {
        use http::Method;
        let b = broker("http://example.com/");
        let https = u("https://example.com/");
        // 예외 없음: 위쪽 주소가 http이면 https 요청은 다른 사이트다(POST도, 그냥 GET도)
        assert_eq!(b.cookie_header(&https, &Method::POST, true, None), None, "a POST must not carry Lax/Strict cookies");
        assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None, "a plain https GET is cross-site");
        // 같은 스킴이면 같은 사이트다
        assert!(b.cookie_header(&u("http://example.com/x"), &Method::POST, true, None).is_some());

        // 사용자가 연 주소가 같은 호스트의 https로 리다이렉트하면 그 한 걸음(GET)만 쿠키를 싣는다
        b.note_upgrade_redirect(true, &Method::GET, &u("http://example.com/"), 301, &redirect("https://example.com/"));
        assert_eq!(b.cookie_header(&https, &Method::GET, true, None).unwrap(), "lax=v; strict=v");
        assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None, "the exception is used up after one hop");

        // POST는 허용을 쓰지 못하고, 그 요청에서 허용은 사라진다
        let b = broker("http://example.com/");
        b.note_upgrade_redirect(true, &Method::GET, &u("http://example.com/"), 301, &redirect("https://example.com/"));
        assert_eq!(b.cookie_header(&https, &Method::POST, true, None), None, "a POST to the upgrade target does not");
        assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None, "and it killed the exception");
    }

    #[test]
    fn replaying_the_http_url_does_not_rearm_the_upgrade() {
        use http::Method;
        let b = broker("http://example.com/");
        let https = u("https://example.com/");
        let top = u("http://example.com/");
        b.note_upgrade_redirect(true, &Method::GET, &top, 301, &redirect("https://example.com/"));
        assert!(b.cookie_header(&https, &Method::GET, true, None).is_some());
        // 같은 주소를 다시 읽는다(credentials=false 포함): 첫 요청이 아니므로 다시 걸리지 않는다
        for _ in 0..3 {
            b.note_upgrade_redirect(false, &Method::GET, &top, 301, &redirect("https://example.com/"));
            assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None, "a replay must not re-arm");
        }
        // 첫 요청이 아니면 걸리지 않는다
        let b = broker("http://example.com/");
        b.note_upgrade_redirect(false, &Method::GET, &top, 301, &redirect("https://example.com/"));
        assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None);
    }

    #[test]
    fn an_intervening_request_kills_the_upgrade() {
        use http::Method;
        let https = u("https://example.com/");
        let b = broker("http://example.com/");
        b.note_upgrade_redirect(true, &Method::GET, &u("http://example.com/"), 302, &redirect("https://example.com/"));
        // 사이에 낀 다른 요청(credentials=false 포함)이 허용을 없앤다
        let _ = b.cookie_header(&u("https://example.com/other"), &Method::GET, false, None);
        assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None, "an unrelated request in between kills it");

        // 낀 요청이 credentials=true인 하위 자원이어도 마찬가지
        let b = broker("http://example.com/");
        b.note_upgrade_redirect(true, &Method::GET, &u("http://example.com/"), 302, &redirect("https://example.com/"));
        let _ = b.cookie_header(&u("http://example.com/img.png"), &Method::GET, true, None);
        assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None);

        // credentials=false인 목적지 GET도 허용을 소비하므로 그 뒤의 credentials=true GET은 쓰지 못한다
        let b = broker("http://example.com/");
        b.note_upgrade_redirect(true, &Method::GET, &u("http://example.com/"), 302, &redirect("https://example.com/"));
        assert_eq!(b.cookie_header(&https, &Method::GET, false, None), None);
        assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None);
    }

    #[test]
    fn only_a_top_level_get_redirect_to_the_same_host_counts_as_an_upgrade() {
        use http::Method;
        let https = u("https://example.com/");
        for (what, method, from, status, to) in [
            ("a POST redirect", Method::POST, "http://example.com/", 307, "https://example.com/"),
            ("not the page the user opened", Method::GET, "http://example.com/img.png", 301, "https://example.com/img.png"),
            ("another host", Method::GET, "http://example.com/", 301, "https://www.example.com/"),
            ("a downgrade or same scheme", Method::GET, "http://example.com/", 301, "http://example.com/other"),
            ("not a redirect status", Method::GET, "http://example.com/", 200, "https://example.com/"),
        ] {
            let b = broker("http://example.com/");
            b.note_upgrade_redirect(true, &method, &u(from), status, &redirect(to));
            assert_eq!(b.cookie_header(&https, &Method::GET, true, None), None, "{what}");
            assert_eq!(b.cookie_header(&u("https://example.com/img.png"), &Method::GET, true, None), None, "{what}");
            assert_eq!(b.cookie_header(&u("https://www.example.com/"), &Method::GET, true, None), None, "{what}");
        }
    }
}
