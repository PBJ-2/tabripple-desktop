//! 보호막 본체: 요청 하나를 검사하고, 검증한 주소로만 연결해 한 걸음(hop)을 보내고, 한도 안에서 응답을 읽는다.
//!
//! - 이름은 요청마다 한 번만 풀고, 그 답을 검사한 뒤 바로 그 주소로 연결한다(검사한 주소와 연결하는 주소가 같다: 재바인딩 불가).
//! - 프록시를 거칠 때: HTTP는 절대 주소(목적지는 검증한 IP)와 원래 `Host`, HTTPS는 `CONNECT 검증한 IP:포트` 뒤 원래 이름으로 TLS.
//!   검증할 수 없는 프록시(SOCKS·HTTPS 프록시)로 원래 호스트를 넘기지 않는다. 사용자가 사설망을 허용한 요청만 검사 없이 원래 이름을 프록시에 넘긴다.
//! - 리다이렉트는 따라가지 않는다(호출자가 다음 걸음을 새 요청으로 보내 같은 검사를 다시 받는다).
//! - 연결 재사용(`pool.rs`): 요청마다 이름을 새로 풀어 모든 답을 검사한 뒤, 그 답에 들어 있는 IP로 고정된 유휴 연결만 꺼내 쓴다.
//!   열쇠가 다르면(스킴·원래 이름·포트·프록시 신원·고정 IP) 재사용하지 않는다. 풀은 `Guard`와 함께 사라진다.
//! 근거: RFC 9110·9112(HTTP 의미·메시지), RFC 6125(서버 이름 검증), WHATWG URL, `hyper` 1.x·`tokio-rustls` 공개 문서. 확인일 2026-11-17.
use bytes::Bytes;
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

use crate::addr::{check_resolved, is_forbidden_ip, special_name_reason};
use crate::body::{parse_encodings, BodyCollector, BodyError, ByteBudget};
use crate::conn::{authority, connect_any, establish_tunnel, Conn};
use crate::pool::{AbortOnDrop, Base, Key, Live, Pool};
use crate::route::{ProxyEndpoint, ProxyMode};
use crate::tls;

/// 이름 풀이 함수(시험에서 바꿔 끼운다). 포트는 참고용이다.
pub type LookupFn = Arc<dyn Fn(String, u16) -> Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, String>> + Send>> + Send + Sync>;

/// 시스템 이름 풀이.
pub fn system_lookup() -> LookupFn {
    Arc::new(|host: String, port: u16| {
        Box::pin(async move {
            // `lookup_host`는 소켓 주소를 돌려준다. 포트는 버리고 IP만 모은다(검사는 IP로 한다).
            let answers = tokio::net::lookup_host((host.as_str(), port)).await.map_err(|e| e.to_string())?;
            let mut ips = Vec::new();
            for answer in answers {
                ips.push(answer.ip());
            }
            Ok(ips)
        })
    })
}

pub struct GuardConfig {
    /// 사용자가 로컬 주소를 직접 열라고 한 경우에만 켠다.
    pub allow_private: bool,
    pub proxy: ProxyMode,
    /// 기본 웹 루트 인증서에 더할 PEM(시험용).
    pub extra_root_pem: Vec<u8>,
    pub lookup: LookupFn,
}

pub struct Guard {
    allow_private: bool,
    proxy: ProxyMode,
    lookup: LookupFn,
    tls: Arc<rustls::ClientConfig>,
    /// 이 `Guard`(중개자 세션 하나)의 유휴 연결. `Guard`가 사라지면 모두 닫힌다.
    pool: Arc<Pool>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // 백그라운드 연결 작업이 풀을 붙잡고 있으므로, 풀이 저절로 사라지기를 기다리지 않고 여기서 모두 닫는다
        self.pool.close_all();
    }
}

/// 새 연결 하나를 맺는 데 필요한 모든 것(백그라운드 작업으로 넘길 수 있게 소유한다).
struct Dial {
    tls: Arc<rustls::ClientConfig>,
    lookup: LookupFn,
    proxy: Option<ProxyEndpoint>,
    https: bool,
    host: String,
    port: u16,
    /// 직접 연결할 때 이 요청에서 검사한 주소들.
    ips: Vec<IpAddr>,
    /// 프록시에 알려 줄 목적지(검증한 IP, 사설망 허용이면 원래 이름).
    dest: Option<String>,
    url: Url,
}

/// 새 연결 하나에 쓸 수 있는 시간의 상한(요청 시간과 별개로 백그라운드 작업이 영원히 남지 않게 한다).
const DIAL_LIMIT: Duration = Duration::from_secs(30);

/// 응답 머리(상태 줄과 헤더 전체)의 최대 바이트. 브라우저도 이 정도(수십~수백 KiB)에서 끊는다. 이보다 큰 머리는 연결 오류다.
const MAX_RESPONSE_HEAD_BYTES: usize = 128 * 1024;

impl Dial {
    /// 연결·터널·TLS·HTTP 핸드셰이크까지 마친 연결과, 그 연결이 고정된 곳(풀 열쇠의 IP)을 돌려준다.
    async fn connect(self) -> Result<(Live, String), GuardError> {
        let fail = |m: String| GuardError::Failed(format!("{}: {m}", self.url));
        let (tcp, pin) = match &self.proxy {
            None => {
                let tcp = connect_any(&self.ips, self.port).await.map_err(&fail)?;
                let pin = tcp.peer_addr().map(|a| a.ip().to_string()).unwrap_or_default();
                (tcp, pin)
            }
            Some(p) => {
                let dest = self.dest.clone().unwrap_or_default();
                let ips = match p.host.parse::<IpAddr>() {
                    Ok(ip) => vec![ip],
                    Err(_) => (self.lookup)(p.host.clone(), p.port).await.map_err(|e| GuardError::Failed(format!("could not resolve the proxy '{}': {e}", p.host)))?,
                };
                let mut stream = connect_any(&ips, p.port).await.map_err(|e| GuardError::Failed(format!("proxy: {e}")))?;
                if self.https {
                    establish_tunnel(&mut stream, &authority(&dest, self.port), p.authorization.as_deref()).await.map_err(&fail)?;
                }
                (stream, dest)
            }
        };
        let io = if self.https {
            let name = ServerName::try_from(self.host.clone()).map_err(|_| fail("the host is not a valid TLS server name".into()))?;
            let tls = tokio_rustls::TlsConnector::from(self.tls.clone()).connect(name, tcp).await.map_err(|e| fail(format!("TLS handshake failed (certificate or protocol error): {e}")))?;
            Conn::Tls(Box::new(tls))
        } else {
            Conn::Plain(tcp)
        };
        let (sender, connection) = http1::Builder::new()
            .max_buf_size(MAX_RESPONSE_HEAD_BYTES)
            .max_headers(512)
            .allow_obsolete_multiline_headers_in_responses(true)
            .handshake::<_, Full<Bytes>>(TokioIo::new(io))
            .await
            .map_err(|e| fail(format!("HTTP handshake failed: {e}")))?;
        let task = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        Ok((Live::new(sender, task), pin))
    }
}

/// 보낼 요청 한 걸음. 헤더는 호출자가 이미 검사했지만, 연결을 관리하는 헤더는 여기서도 다시 정한다.
pub struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// 연결부터 본문 끝까지 전체 시간.
    pub timeout: Duration,
    /// 풀어낸 응답 본문 하나의 최대 바이트.
    pub max_body: usize,
    /// 여러 응답이 나눠 쓰는 합계 예산(없으면 합계 상한 없음).
    pub budget: Option<Arc<ByteBudget>>,
}

pub struct Response {
    pub status: u16,
    /// 소문자 이름과 값. 같은 이름이 여러 번 올 수 있다(`set-cookie` 등). 값은 UTF-8로 읽을 수 없는 바이트를 대체 문자로 바꾼다.
    pub headers: Vec<(String, String)>,
    /// 압축을 푼 본문.
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardError {
    /// 정책으로 보내지 않았다(연결하지 않았다).
    Refused(String),
    /// 보냈거나 보내려다 실패했다(연결·시간·크기·형식).
    Failed(String),
}

impl GuardError {
    pub fn message(&self) -> &str {
        match self {
            GuardError::Refused(m) | GuardError::Failed(m) => m,
        }
    }
}

impl std::fmt::Display for GuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// 주소 검사: http·https만, 호스트 필수, 주소 안의 사용자 정보 금지. 사설망이 허용되지 않았으면 사설·루프백·링크 로컬·메타데이터 IP 문자열과
/// 로컬 이름을 막는다. 이름이 가리키는 주소는 보낼 때 풀이 결과로 다시 검사한다.
pub fn check_url_target(u: &Url, allow_private: bool) -> Result<(), String> {
    if !matches!(u.scheme(), "http" | "https") {
        return Err(format!("{}: urls cannot be fetched (http and https only)", u.scheme()));
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err("url has no host".into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("urls with credentials are not fetched".into());
    }
    if allow_private {
        return Ok(());
    }
    match u.host() {
        Some(url::Host::Ipv4(ip)) if is_forbidden_ip(ip.into()) => Err(format!("SSRF blocked: {ip} is not a public address")),
        Some(url::Host::Ipv6(ip)) if is_forbidden_ip(ip.into()) => Err(format!("SSRF blocked: {ip} is not a public address")),
        Some(url::Host::Domain(d)) => match special_name_reason(d) {
            Some(why) => Err(format!("SSRF blocked: {why}")),
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

/// 연결을 관리하는 헤더: 호출자가 정할 수 없다.
fn is_managed(name: &str) -> bool {
    matches!(name, "host" | "connection" | "keep-alive" | "te" | "trailer" | "transfer-encoding" | "upgrade" | "content-length" | "expect" | "accept-encoding") || name.starts_with("proxy-")
}

fn path_and_query(u: &Url) -> String {
    match u.query() {
        Some(q) => format!("{}?{q}", u.path()),
        None => u.path().to_string(),
    }
}

/// 연결에 쓰는 이름 풀이 결과.
fn plain_host(u: &Url) -> String {
    u.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']').to_string()
}

/// 재사용한 연결이 서버 쪽에서 이미 닫혀 있었다면(요청이 나가기 전에 끊김) 새 연결로 한 번 다시 보내도 되는가.
/// 요청이 아직 쓰이지 않았다고 hyper가 알려 주는 경우(`is_canceled`)와, 되풀이해도 부작용이 없는 메서드만 허용한다.
fn stale_retry(e: &hyper::Error, method: &Method) -> bool {
    e.is_canceled() || (matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) && (e.is_closed() || e.is_incomplete_message()))
}

/// 응답 뒤에도 이 연결을 쓸 수 있는가(HTTP/1.1이고 `Connection: close`가 아님).
fn keeps_alive(parts: &http::response::Parts) -> bool {
    parts.version == http::Version::HTTP_11
        && !parts.headers.get_all(http::header::CONNECTION).iter().any(|v| v.to_str().is_ok_and(|s| s.split(',').any(|t| t.trim().eq_ignore_ascii_case("close"))))
}

impl Guard {
    pub fn new(cfg: GuardConfig) -> Result<Guard, String> {
        Ok(Guard { allow_private: cfg.allow_private, proxy: cfg.proxy, lookup: cfg.lookup, tls: tls::client_config(&cfg.extra_root_pem)?, pool: Arc::new(Pool::default()) })
    }

    /// 유휴 연결을 모두 닫는다(세션이 끝날 때 부른다. `Guard`를 버려도 같다).
    pub fn close_idle(&self) {
        self.pool.close_all();
    }

    /// 지금 유휴로 열려 있는 연결 수(시험·진단용).
    pub fn idle_connections(&self) -> usize {
        self.pool.idle_count()
    }

    pub async fn send(&self, req: Request) -> Result<Response, GuardError> {
        check_url_target(&req.url, self.allow_private).map_err(GuardError::Refused)?;
        let proxy = self.proxy.proxy_for(&req.url).map_err(|e| GuardError::Refused(format!("{}: {e}; not falling back to a direct connection", req.url)))?;
        let (url, timeout) = (req.url.clone(), req.timeout);
        match tokio::time::timeout(timeout, self.exchange(req, proxy)).await {
            Ok(r) => r,
            Err(_) => Err(GuardError::Failed(format!("{url}: request timed out"))),
        }
    }

    /// 이름을 한 번 풀어 검사한다(IP 문자열이면 풀지 않는다). 사설망 허용이면 검사만 건너뛴다.
    async fn resolve_checked(&self, url: &Url, port: u16) -> Result<Vec<IpAddr>, GuardError> {
        let host = plain_host(url);
        let ips = match host.parse::<IpAddr>() {
            Ok(ip) => vec![ip],
            Err(_) => (self.lookup)(host.clone(), port).await.map_err(|e| GuardError::Failed(format!("could not resolve '{host}': {e}")))?,
        };
        if !self.allow_private {
            check_resolved(&host, &ips).map_err(GuardError::Refused)?;
        }
        Ok(ips)
    }

    /// 풀에서 열쇠가 모두 같은(스킴·원래 이름·포트·프록시 신원·검사한 IP) 유휴 연결 하나를 꺼내 쓸 수 있는지 확인한다.
    async fn take_idle(&self, base: &Base, pins: &[String]) -> Option<(Live, String)> {
        for pin in pins {
            let key = Key { base: base.clone(), pin: pin.clone() };
            while let Some(mut live) = self.pool.take(&key) {
                if live.sender.ready().await.is_ok() {
                    return Some((live, pin.clone()));
                }
            }
        }
        None
    }

    /// 요청을 보낼 연결을 얻는다(마지막 값은 풀에서 재사용한 연결인지). 유휴 연결이 있으면 그것을 쓰고, 없으면 새 연결을 맺는다.
    /// 새 연결을 맺는 동안 다른 요청이 쓰던 연결이 풀에 돌아오면 그 연결을 먼저 쓴다. 맺던 연결은 버리지 않고 끝나면 풀에 넣는다.
    async fn acquire(&self, base: &Base, pins: &[String], allow_idle: bool, dial: Dial) -> Result<(Live, String, bool), GuardError> {
        if allow_idle {
            if let Some((live, pin)) = self.take_idle(base, pins).await {
                return Ok((live, pin, true));
            }
        }
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let (pool, base2) = (self.pool.clone(), base.clone());
        // 이 손잡이가 버려지면(시간 초과로 이 요청이 취소되거나 오류로 나가면) 연결 작업도 멈춘다: 요청이 끝난 뒤에 소켓이 남지 않는다
        let dialing = self.pool.spawn_dial(async move {
            let res = tokio::time::timeout(DIAL_LIMIT, dial.connect()).await.unwrap_or_else(|_| Err(GuardError::Failed("connecting timed out".into())));
            // 받는 쪽이 이미 다른 연결로 갔으면 이 연결은 풀로 간다
            if let Err(Ok((live, pin))) = tx.send(res) {
                if !pin.is_empty() {
                    pool.put(Key { base: base2, pin }, live);
                }
            }
        });
        let done = |r: Result<Result<(Live, String), GuardError>, _>| match r {
            Ok(Ok((live, pin))) => Ok((live, pin, false)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(GuardError::Failed("the connection attempt was stopped".into())),
        };
        if !allow_idle {
            return done((&mut rx).await);
        }
        loop {
            let returned = self.pool.returned();
            tokio::pin!(returned);
            returned.as_mut().enable();
            if let Some((live, pin)) = self.take_idle(base, pins).await {
                // 맺던 연결은 풀에 넣으려고 계속 맺게 둔다(동시에 떠나 있는 작업 수에 상한이 있다)
                dialing.keep();
                return Ok((live, pin, true));
            }
            tokio::select! {
                r = &mut rx => return done(r),
                _ = &mut returned => {}
            }
        }
    }

    async fn exchange(&self, req: Request, proxy: Option<ProxyEndpoint>) -> Result<Response, GuardError> {
        let url = req.url.clone();
        let https = url.scheme() == "https";
        let port = url.port_or_known_default().unwrap_or(if https { 443 } else { 80 });
        let host = plain_host(&url);
        let fail = |m: String| GuardError::Failed(format!("{url}: {m}"));

        // 이 요청의 목적지: 이름을 새로 풀어 모든 답을 검사한다(풀에 연결이 있어도 항상 먼저 한다).
        // 프록시를 거치면 프록시에 알려 줄 목적지(검증한 IP, 사설망 허용이면 원래 이름)도 여기서 정한다.
        let (ips, dest): (Vec<IpAddr>, Option<String>) = match &proxy {
            None => (self.resolve_checked(&url, port).await?, None),
            Some(_) if self.allow_private => (Vec::new(), Some(host.clone())),
            Some(_) => {
                let ips = self.resolve_checked(&url, port).await?;
                // 프록시는 보통 IPv4만 이으므로 IPv4가 있으면 그것을 고른다
                (Vec::new(), Some(ips.iter().find(|i| i.is_ipv4()).or(ips.first()).map(|i| i.to_string()).unwrap_or_default()))
            }
        };
        // 이 요청이 연결을 재사용해도 되는 고정 대상: 직접 연결이면 방금 검사한 답의 주소 전부, 프록시면 고른 목적지 하나
        let pins: Vec<String> = match &dest {
            Some(d) => vec![d.clone()],
            None => ips.iter().map(|i| i.to_string()).collect(),
        };
        let base = Base { https, host: host.clone(), port, proxy: proxy.as_ref().map(|p| (p.host.clone(), p.port, p.authorization.clone())) };
        // 방금 검사한 답에 없는 IP로 고정된 유휴 연결은 쓰지 않고 닫는다(DNS가 바뀐 경우)
        self.pool.evict_unlisted(&base, &pins);

        // 요청 대상: 평문 HTTP 프록시는 절대 주소(목적지는 고정한 IP), 그 밖에는 경로만
        let target = match (&dest, https) {
            (Some(d), false) => {
                let bracketed = if d.contains(':') { format!("[{d}]") } else { d.clone() };
                let auth = if port == 80 { bracketed } else { format!("{bracketed}:{port}") };
                format!("http://{auth}{}", path_and_query(&url))
            }
            _ => path_and_query(&url),
        };
        let uri: http::Uri = target.parse().map_err(|_| GuardError::Refused(format!("{url}: bad request target")))?;
        let host_header = match url.port() {
            Some(p) => authority(&host, p),
            None if host.contains(':') => format!("[{host}]"),
            None => host.clone(),
        };
        let host_header = HeaderValue::from_str(&host_header).map_err(|_| GuardError::Refused(format!("{url}: bad host")))?;
        let proxy_auth = match (&proxy, https) {
            (Some(ProxyEndpoint { authorization: Some(a), .. }), false) => {
                let mut v = HeaderValue::from_str(a).map_err(|_| GuardError::Refused("bad proxy credentials".into()))?;
                v.set_sensitive(true);
                Some(v)
            }
            _ => None,
        };
        let body_bytes = Bytes::from(req.body);
        let method = req.method;
        let make = || -> Result<http::Request<Full<Bytes>>, GuardError> {
            let mut builder = http::Request::builder().method(method.clone()).uri(uri.clone());
            let headers = builder.headers_mut().ok_or_else(|| GuardError::Refused("bad request".into()))?;
            for (k, v) in req.headers.iter() {
                if !is_managed(k.as_str()) {
                    headers.append(k.clone(), v.clone());
                }
            }
            // 연결 유지(keep-alive)는 HTTP/1.1의 기본이다. `Connection`은 우리가 정하지 않는다
            headers.insert(http::header::HOST, host_header.clone());
            headers.insert(http::header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, br, deflate"));
            if let Some(v) = &proxy_auth {
                headers.insert(HeaderName::from_static("proxy-authorization"), v.clone());
            }
            builder.body(Full::new(body_bytes.clone())).map_err(|e| GuardError::Refused(format!("{url}: bad request: {e}")))
        };

        let dial = || Dial { tls: self.tls.clone(), lookup: self.lookup.clone(), proxy: proxy.clone(), https, host: host.clone(), port, ips: ips.clone(), dest: dest.clone(), url: url.clone() };
        let mut allow_idle = true;
        let (resp, mut conn, pin) = loop {
            let (mut conn, pin, was_reused) = self.acquire(&base, &pins, allow_idle, dial()).await?;
            match conn.sender.send_request(make()?).await {
                Ok(resp) => break (resp, conn, pin),
                // 서버가 놀던 연결을 먼저 닫았다: 새 연결로 한 번 더(같은 검사를 받은 같은 주소 목록으로)
                Err(e) if was_reused && stale_retry(&e, &method) => allow_idle = false,
                Err(e) => return Err(fail(format!("request failed: {e}"))),
            }
        };
        let (parts, mut body) = resp.into_parts();

        let encodings = parts.headers.get_all(http::header::CONTENT_ENCODING).iter().map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).collect::<Vec<_>>().join(",");
        let encodings = parse_encodings(&encodings).map_err(&fail)?;
        let over = |_| fail(format!("response body is over the limit of {} bytes", req.max_body));
        // 선언된 길이는 빨리 포기하는 데만 쓴다(믿고 통과시키지 않는다). 압축된 본문은 풀린 크기를 모르므로 풀기 전 상한만 본다
        if let Some(n) = parts.headers.get(http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok()) {
            let cap = if encodings.is_empty() { req.max_body as u64 } else { req.max_body as u64 + 1024 * 1024 };
            if n > cap {
                return Err(over(()));
            }
        }
        let mut collector = BodyCollector::new(&encodings, req.max_body, req.budget.clone());
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|e| fail(format!("could not read the response body: {e}")))?;
            if let Ok(data) = frame.into_data() {
                collector.push(&data).map_err(|e| match e {
                    BodyError::TooLarge => over(()),
                    BodyError::Decode => fail("could not decode the response body".into()),
                })?;
            }
        }
        let body = collector.finish().map_err(|e| match e {
            BodyError::TooLarge => over(()),
            BodyError::Decode => fail("could not decode the response body".into()),
        })?;

        // 본문을 끝까지 정상으로 읽었고 연결이 아직 쓸 만하면 풀에 돌려 놓는다(실패·시간 초과·상한 초과는 위에서 이미 연결을 닫았다)
        if !pin.is_empty() && keeps_alive(&parts) && matches!(tokio::time::timeout(Duration::from_millis(100), conn.sender.ready()).await, Ok(Ok(()))) {
            self.pool.put(Key { base, pin }, conn);
        }
        let headers = parts.headers.iter().map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned())).collect();
        Ok(Response { status: parts.status.as_u16(), headers, body })
    }
}
