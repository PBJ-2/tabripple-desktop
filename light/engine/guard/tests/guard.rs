//! 보호막 시험: 로컬 서버(원 서버, 가짜 프록시, TLS 서버)를 두고 연결 대상·SNI·인증서·프록시 경로·본문 한도를 바깥에서 관찰한다.
//! 근거: RFC 9110·9112, RFC 6125, RFC 7617, RFC 6066(SNI) — 모듈 머리말과 같은 확인일(2026-11-17). 공개 주소 자리에는 `93.184.216.34`를 쓰되
//! 실제로는 어디에도 연결하지 않는다(프록시가 가로채거나 요청이 연결 전에 거절된다).
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tabripple_fetch_guard::route::base64;
use tabripple_fetch_guard::{ByteBudget, Guard, GuardConfig, GuardError, LookupFn, ProxyEndpoint, ProxyEnv, ProxyMode, Request};
use url::Url;

const PUBLIC: &str = "93.184.216.34";
const CA: &[u8] = include_bytes!("../../../testdata/tls/ca.pem");

// ---- 시험용 서버 ----

struct Head {
    line: String,
    headers: Vec<(String, String)>,
}

impl Head {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn target(&self) -> &str {
        self.line.split_whitespace().nth(1).unwrap_or("")
    }
}

fn read_head<R: Read>(r: &mut BufReader<R>) -> Option<Head> {
    let mut line = String::new();
    if r.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut headers = Vec::new();
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).ok()? == 0 || l.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = l.trim_end().split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Some(Head { line: line.trim_end().to_string(), headers })
}

type Handler = Arc<dyn Fn(&mut TcpStream, Head) + Send + Sync>;

/// 연결마다 스레드 하나. 처리한 요청 머리를 모두 `seen`에 쌓는다.
struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>,
}

impl Server {
    fn start(handler: impl Fn(&mut TcpStream, Head) + Send + Sync + 'static) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (h, s2): (Handler, _) = (Arc::new(handler), seen.clone());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (h, seen) = (h.clone(), s2.clone());
                std::thread::spawn(move || {
                    let mut s = s;
                    let Some(head) = read_head(&mut BufReader::new(s.try_clone().unwrap())) else { return };
                    seen.lock().unwrap().push((head.line.clone(), head.headers.clone()));
                    h(&mut s, head);
                });
            }
        });
        Server { port, seen }
    }

    fn hits(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn last(&self) -> (String, Vec<(String, String)>) {
        self.seen.lock().unwrap().last().cloned().expect("a request")
    }
}

fn ok_body(s: &mut TcpStream, body: &[u8], extra: &str) {
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n", body.len());
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

fn hello() -> Server {
    Server::start(|s, _| ok_body(s, b"<p>hello</p>", ""))
}

// ---- 도우미 ----

fn lookup_table(table: &[(&str, &[&str])]) -> (LookupFn, Arc<AtomicUsize>) {
    let t: Vec<(String, Vec<IpAddr>)> = table.iter().map(|(h, ips)| (h.to_string(), ips.iter().map(|i| i.parse().unwrap()).collect())).collect();
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    let f: LookupFn = Arc::new(move |host: String, _| {
        c2.fetch_add(1, Ordering::SeqCst);
        let found = t.iter().find(|(h, _)| *h == host).map(|(_, ips)| ips.clone());
        Box::pin(async move { found.ok_or_else(|| format!("no such host {host}")) })
    });
    (f, calls)
}

fn guard(allow_private: bool, proxy: ProxyMode, lookup: LookupFn, roots: &[u8]) -> Guard {
    Guard::new(GuardConfig { allow_private, proxy, extra_root_pem: roots.to_vec(), lookup }).unwrap()
}

fn req(url: &str) -> Request {
    Request { method: http::Method::GET, url: Url::parse(url).unwrap(), headers: http::HeaderMap::new(), body: Vec::new(), timeout: Duration::from_secs(5), max_body: 1 << 20, budget: None }
}

fn refused(r: Result<tabripple_fetch_guard::Response, GuardError>) -> String {
    match r {
        Err(GuardError::Refused(m)) => m,
        other => panic!("expected a refusal, got {:?}", other.map(|r| r.status)),
    }
}

fn failed(r: Result<tabripple_fetch_guard::Response, GuardError>) -> String {
    match r {
        Err(GuardError::Failed(m)) => m,
        other => panic!("expected a failure, got {:?}", other.map(|r| r.status)),
    }
}

// ---- TLS 서버 ----

struct TlsServer {
    port: u16,
    /// 클라이언트가 보낸 SNI 이름(없으면 None)
    sni: Arc<Mutex<Vec<Option<String>>>>,
}

fn tls_server(cert_pem: &'static [u8], key_pem: &'static [u8]) -> TlsServer {
    use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem).map(|c| c.unwrap()).collect();
    let key = PrivateKeyDer::from_pem_slice(key_pem).unwrap();
    let cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap(),
    );
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let sni: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let s2 = sni.clone();
    std::thread::spawn(move || {
        for tcp in l.incoming().flatten() {
            let (cfg, sni) = (cfg.clone(), s2.clone());
            std::thread::spawn(move || {
                let Ok(conn) = rustls::ServerConnection::new(cfg) else { return };
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                let mut reader = BufReader::new(&mut tls);
                let Some(_head) = read_head(&mut reader) else { return };
                drop(reader);
                sni.lock().unwrap().push(tls.conn.server_name().map(str::to_string));
                let body = b"<p>secure hello</p>";
                let _ = write!(tls, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = tls.write_all(body);
                let _ = tls.flush();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            });
        }
    });
    TlsServer { port, sni }
}

fn secure_server() -> TlsServer {
    tls_server(include_bytes!("../../../testdata/tls/secure.pem"), include_bytes!("../../../testdata/tls/secure.key"))
}

/// CONNECT를 받으면 200을 주고 `upstream`으로 이어 주는 가짜 프록시. 받은 줄을 기록한다.
fn connect_proxy(upstream: u16, require_auth: Option<String>) -> Server {
    Server::start(move |s, head| {
        if head.line.starts_with("CONNECT ") {
            if let Some(want) = &require_auth {
                if head.header("proxy-authorization") != Some(want.as_str()) {
                    let _ = s.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\n\r\n");
                    return;
                }
            }
            let Ok(up) = TcpStream::connect(("127.0.0.1", upstream)) else { return };
            let _ = s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n");
            let (mut up_r, mut up_w) = (up.try_clone().unwrap(), up);
            let mut s_r = s.try_clone().unwrap();
            let t = std::thread::spawn(move || {
                let _ = std::io::copy(&mut s_r, &mut up_w);
            });
            let _ = std::io::copy(&mut up_r, s);
            let _ = t.join();
        } else {
            ok_body(s, b"<p>via proxy</p>", "");
        }
    })
}

// ---- 연결 대상: 검사한 주소로만 ----

#[tokio::test]
async fn a_mixed_dns_answer_is_refused_before_any_connection() {
    let srv = hello();
    let (lookup, calls) = lookup_table(&[("mixed.example.test", &[PUBLIC, "127.0.0.1"]), ("v6.example.test", &["::ffff:127.0.0.1"])]);
    let g = guard(false, ProxyMode::Direct, lookup, b"");
    for host in ["mixed.example.test", "v6.example.test"] {
        let m = refused(g.send(req(&format!("http://{host}:{}/", srv.port))).await);
        assert!(m.contains("SSRF"), "{host}: {m}");
    }
    assert_eq!(srv.hits(), 0, "nothing may be connected to");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one lookup per request");
}

#[tokio::test]
async fn direct_connections_use_the_one_answer_that_was_looked_up_and_fall_back_across_its_addresses() {
    let srv = hello();
    // 첫 주소(::1)는 거부되고(서버는 IPv4에만 바인딩) 다음 주소로 잇는다. 이름은 한 번만 푼다
    let (lookup, calls) = lookup_table(&[("multi.example.test", &["::1", "127.0.0.1"])]);
    let g = guard(true, ProxyMode::Direct, lookup, b"");
    let r = g.send(req(&format!("http://multi.example.test:{}/p?q=1", srv.port))).await.unwrap();
    assert_eq!((r.status, r.body.as_slice()), (200, b"<p>hello</p>".as_slice()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (line, headers) = srv.last();
    assert_eq!(line, "GET /p?q=1 HTTP/1.1");
    let host = headers.iter().find(|(k, _)| k == "host").unwrap().1.clone();
    assert_eq!(host, format!("multi.example.test:{}", srv.port), "the original name stays in Host");
}

#[tokio::test]
async fn redirects_are_returned_not_followed_and_managed_headers_cannot_be_forged() {
    let srv = Server::start(|s, _| {
        let _ = s.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/x\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    });
    let (lookup, _) = lookup_table(&[]);
    let g = guard(true, ProxyMode::Direct, lookup, b"");
    let mut r = req(&format!("http://127.0.0.1:{}/r", srv.port));
    for (k, v) in [("host", "evil.test"), ("transfer-encoding", "chunked"), ("connection", "keep-alive"), ("accept-encoding", "zstd"), ("proxy-authorization", "x"), ("x-ok", "1")] {
        r.headers.insert(http::HeaderName::from_bytes(k.as_bytes()).unwrap(), http::HeaderValue::from_str(v).unwrap());
    }
    let resp = g.send(r).await.unwrap();
    assert_eq!(resp.status, 302);
    assert_eq!(srv.hits(), 1, "no second request");
    let cookies: Vec<&str> = resp.headers.iter().filter(|(k, _)| k == "set-cookie").map(|(_, v)| v.as_str()).collect();
    assert_eq!(cookies, ["a=1", "b=2"], "repeated headers survive");
    let (_, h) = srv.last();
    let get = |n: &str| h.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    assert!(get("host").unwrap().starts_with("127.0.0.1"), "{h:?}");
    assert_eq!(get("transfer-encoding"), None);
    assert_eq!(get("connection"), None, "the caller cannot set Connection; keep-alive is the HTTP/1.1 default");
    assert_eq!(get("accept-encoding").as_deref(), Some("gzip, br, deflate"));
    assert_eq!(get("proxy-authorization"), None, "no proxy credentials go to an origin");
    assert_eq!(get("x-ok").as_deref(), Some("1"));
}

// ---- TLS: 원래 이름으로 SNI와 인증서 검증 ----

#[tokio::test]
async fn tls_uses_the_original_name_for_sni_and_certificate_checks() {
    let tls = secure_server();
    let (lookup, _) = lookup_table(&[("secure.example.test", &["127.0.0.1"]), ("other.example.test", &["127.0.0.1"])]);
    let g = guard(true, ProxyMode::Direct, lookup.clone(), CA);
    let r = g.send(req(&format!("https://secure.example.test:{}/", tls.port))).await.unwrap();
    assert_eq!(r.body, b"<p>secure hello</p>");
    assert_eq!(tls.sni.lock().unwrap().as_slice(), [Some("secure.example.test".to_string())], "SNI carries the name, not the IP the guard connected to");
    // 같은 서버라도 인증서에 없는 이름으로 부르면 거부(원래 이름 검증)
    let m = failed(g.send(req(&format!("https://other.example.test:{}/", tls.port))).await);
    assert!(m.contains("TLS") || m.contains("certificate"), "{m}");
    // 시험 CA를 모르면 같은 서버를 믿지 않는다
    let g2 = guard(true, ProxyMode::Direct, lookup, b"");
    let m = failed(g2.send(req(&format!("https://secure.example.test:{}/", tls.port))).await);
    assert!(m.contains("certificate") || m.contains("TLS"), "{m}");
}

#[tokio::test]
async fn a_certificate_for_another_name_fails_authentication() {
    let wrong = tls_server(include_bytes!("../../../testdata/tls/wrongname.pem"), include_bytes!("../../../testdata/tls/wrongname.key"));
    let (lookup, _) = lookup_table(&[("secure.example.test", &["127.0.0.1"])]);
    let g = guard(true, ProxyMode::Direct, lookup, CA);
    let m = failed(g.send(req(&format!("https://secure.example.test:{}/", wrong.port))).await);
    assert!(m.contains("TLS handshake failed"), "{m}");
}

// ---- 프록시 ----

#[tokio::test]
async fn http_through_a_proxy_sends_the_validated_ip_in_absolute_form_with_the_original_host_and_proxy_credentials() {
    let proxy = connect_proxy(0, None);
    let (lookup, _) = lookup_table(&[("site.example.test", &[PUBLIC])]);
    let mode = ProxyMode::Explicit(ProxyEndpoint::parse(&format!("http://user:pw@127.0.0.1:{}", proxy.port)).unwrap());
    let g = guard(false, mode, lookup, b"");
    let r = g.send(req("http://site.example.test/ok?x=1")).await.unwrap();
    assert_eq!(r.body, b"<p>via proxy</p>");
    let (line, h) = proxy.last();
    assert_eq!(line, format!("GET http://{PUBLIC}/ok?x=1 HTTP/1.1"), "the proxy sees the checked IP, not the name");
    let get = |n: &str| h.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    assert_eq!(get("host").as_deref(), Some("site.example.test"));
    assert_eq!(get("proxy-authorization"), Some(format!("Basic {}", base64(b"user:pw"))));
}

#[tokio::test]
async fn https_through_a_proxy_connects_to_the_validated_ip_and_verifies_the_original_name() {
    let tls = secure_server();
    let proxy = connect_proxy(tls.port, Some(format!("Basic {}", base64(b"u:p"))));
    let (lookup, _) = lookup_table(&[("secure.example.test", &[PUBLIC])]);
    let mode = ProxyMode::Explicit(ProxyEndpoint::parse(&format!("http://u:p@127.0.0.1:{}", proxy.port)).unwrap());
    let g = guard(false, mode.clone(), lookup.clone(), CA);
    let r = g.send(req("https://secure.example.test/")).await.unwrap();
    assert_eq!(r.body, b"<p>secure hello</p>");
    assert_eq!(proxy.last().0, format!("CONNECT {PUBLIC}:443 HTTP/1.1"));
    assert_eq!(tls.sni.lock().unwrap().as_slice(), [Some("secure.example.test".to_string())]);
    // 프록시 인증이 틀리면(407) 실패하고, 직접 연결로 되돌아가지 않는다
    let bad = ProxyMode::Explicit(ProxyEndpoint::parse(&format!("http://u:wrong@127.0.0.1:{}", proxy.port)).unwrap());
    let g = guard(false, bad, lookup.clone(), CA);
    let m = failed(g.send(req("https://secure.example.test/")).await);
    assert!(m.contains("407"), "{m}");
    let none = ProxyMode::Explicit(ProxyEndpoint::parse(&format!("http://127.0.0.1:{}", proxy.port)).unwrap());
    let m = failed(guard(false, none, lookup, CA).send(req("https://secure.example.test/")).await);
    assert!(m.contains("authentication"), "{m}");
}

#[tokio::test]
async fn unsupported_proxy_kinds_are_refused_without_a_direct_fallback() {
    let origin = hello();
    let (lookup, _) = lookup_table(&[]);
    for proxy in ["socks5://127.0.0.1:1", "socks5h://127.0.0.1:1", "https://127.0.0.1:1"] {
        let mode = ProxyMode::Env(ProxyEnv::from_values(None, None, Some(proxy.into()), ""));
        let g = guard(true, mode, lookup.clone(), b"");
        let m = refused(g.send(req(&format!("http://127.0.0.1:{}/", origin.port))).await);
        assert!(m.contains("not falling back"), "{proxy}: {m}");
    }
    assert_eq!(origin.hits(), 0, "the origin must never be reached around a proxy we cannot use");
}

#[tokio::test]
async fn no_proxy_sends_matching_hosts_directly_and_the_rest_through_the_proxy() {
    let origin = hello();
    let proxy = connect_proxy(0, None);
    let (lookup, _) = lookup_table(&[("viaproxy.example.test", &[PUBLIC])]);
    let env = ProxyEnv::from_values(Some(format!("http://127.0.0.1:{}", proxy.port)), None, None, "127.0.0.1,.internal-only.test");
    let g = guard(true, ProxyMode::Env(env), lookup, b"");
    let r = g.send(req(&format!("http://127.0.0.1:{}/direct", origin.port))).await.unwrap();
    assert_eq!(r.body, b"<p>hello</p>");
    assert_eq!((origin.hits(), proxy.hits()), (1, 0), "NO_PROXY bypassed the proxy");
    // 사설망을 허용한 요청은 원래 이름을 프록시에 넘긴다(프록시의 몫)
    let r = g.send(req("http://viaproxy.example.test/p")).await.unwrap();
    assert_eq!(r.body, b"<p>via proxy</p>");
    assert_eq!(proxy.last().0, "GET http://viaproxy.example.test/p HTTP/1.1");
}

// ---- 연결 재사용(keep-alive 풀) ----

/// 한 연결에서 요청을 여러 번 받는 서버. `max_per_conn`번 답하면 알림 없이 연결을 닫는다. 연결 수·닫힌 연결 수·요청 줄을 센다.
struct Keep {
    port: u16,
    conns: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    lines: Arc<Mutex<Vec<String>>>,
}

fn keep_server(max_per_conn: usize, delay: Duration) -> Keep {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (conns, closed, lines) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
    let (c2, z2, l2) = (conns.clone(), closed.clone(), lines.clone());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (conns, closed, lines) = (c2.clone(), z2.clone(), l2.clone());
            conns.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut s = s;
                let mut reader = BufReader::new(s.try_clone().unwrap());
                for _ in 0..max_per_conn {
                    let Some(head) = read_head(&mut reader) else { break };
                    lines.lock().unwrap().push(head.line.clone());
                    std::thread::sleep(delay);
                    let body = b"<p>hello</p>";
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n", body.len());
                    let _ = s.write_all(body);
                    let _ = s.flush();
                }
                closed.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    Keep { port, conns, closed, lines }
}

impl Keep {
    fn conns(&self) -> usize {
        self.conns.load(Ordering::SeqCst)
    }

    fn requests(&self) -> usize {
        self.lines.lock().unwrap().len()
    }

    fn last_line(&self) -> String {
        self.lines.lock().unwrap().last().cloned().expect("a request")
    }
}

/// 이름 풀이 답을 시험 중에 바꿀 수 있는 풀이 함수.
fn dynamic_lookup(answer: Arc<Mutex<Vec<IpAddr>>>) -> (LookupFn, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    let f: LookupFn = Arc::new(move |_host: String, _| {
        c2.fetch_add(1, Ordering::SeqCst);
        let ips = answer.lock().unwrap().clone();
        Box::pin(async move { Ok(ips) })
    });
    (f, calls)
}

fn ips(list: &[&str]) -> Vec<IpAddr> {
    list.iter().map(|i| i.parse().unwrap()).collect()
}

async fn wait_until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// TLS 서버(재사용 시험용): 한 연결에서 요청을 계속 받는다. TCP 연결 수·핸드셰이크한 SNI·처리한 요청 수를 센다.
struct TlsKeep {
    port: u16,
    accepted: Arc<AtomicUsize>,
    sni: Arc<Mutex<Vec<Option<String>>>>,
    requests: Arc<AtomicUsize>,
}

fn tls_keep_server() -> TlsKeep {
    use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(include_bytes!("../../../testdata/tls/secure.pem")).map(|c| c.unwrap()).collect();
    let key = PrivateKeyDer::from_pem_slice(include_bytes!("../../../testdata/tls/secure.key")).unwrap();
    let cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap(),
    );
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (accepted, sni, requests) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
    let (a2, s2, r2) = (accepted.clone(), sni.clone(), requests.clone());
    std::thread::spawn(move || {
        for tcp in l.incoming().flatten() {
            let (cfg, accepted, sni, requests) = (cfg.clone(), a2.clone(), s2.clone(), r2.clone());
            accepted.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let Ok(conn) = rustls::ServerConnection::new(cfg) else { return };
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                loop {
                    let mut reader = BufReader::new(&mut tls);
                    if read_head(&mut reader).is_none() {
                        return;
                    }
                    drop(reader);
                    requests.fetch_add(1, Ordering::SeqCst);
                    sni.lock().unwrap().push(tls.conn.server_name().map(str::to_string));
                    let body = b"<p>secure hello</p>";
                    if write!(tls, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).is_err() || tls.write_all(body).is_err() || tls.flush().is_err() {
                        return;
                    }
                }
            });
        }
    });
    TlsKeep { port, accepted, sni, requests }
}

#[tokio::test]
async fn the_same_validated_destination_reuses_one_connection_and_still_looks_the_name_up_every_time() {
    let srv = keep_server(100, Duration::ZERO);
    let (lookup, calls) = lookup_table(&[("reuse.example.test", &["127.0.0.1"])]);
    let g = guard(true, ProxyMode::Direct, lookup, b"");
    for _ in 0..3 {
        let r = g.send(req(&format!("http://reuse.example.test:{}/", srv.port))).await.unwrap();
        assert_eq!(r.body, b"<p>hello</p>");
    }
    assert_eq!((srv.conns(), srv.requests()), (1, 3), "three requests, one connection");
    assert_eq!(calls.load(Ordering::SeqCst), 3, "the name is resolved and checked for every request, pool or not");
    assert_eq!(g.idle_connections(), 1);
    // 같은 이름이라도 포트가 다르면 다른 목적지다: 같은 서버의 다른 이름은 재사용하지 않는다(Host가 달라지므로 열쇠가 다르다)
    let (lookup2, _) = lookup_table(&[("reuse.example.test", &["127.0.0.1"]), ("second.example.test", &["127.0.0.1"])]);
    let g2 = guard(true, ProxyMode::Direct, lookup2, b"");
    g2.send(req(&format!("http://reuse.example.test:{}/", srv.port))).await.unwrap();
    g2.send(req(&format!("http://second.example.test:{}/", srv.port))).await.unwrap();
    assert_eq!(srv.conns(), 3, "a different original name opened its own connection (1 earlier + 2 now)");
    // 세션이 끝나면(close_idle 또는 Guard를 버리면) 열어 둔 연결도 닫힌다
    g.close_idle();
    assert_eq!(g.idle_connections(), 0);
    wait_until("close_idle to close the pooled connection", || srv.closed.load(Ordering::SeqCst) >= 1).await;
    drop(g2);
    wait_until("dropping the guard to close its pooled connections", || srv.closed.load(Ordering::SeqCst) >= 3).await;
}

#[tokio::test]
async fn names_that_share_an_ip_never_share_a_tls_connection() {
    let tls = tls_keep_server();
    let (lookup, calls) = lookup_table(&[("secure.example.test", &["127.0.0.1"]), ("other.example.test", &["127.0.0.1"])]);
    let g = guard(true, ProxyMode::Direct, lookup, CA);
    let url = |h: &str| format!("https://{h}:{}/", tls.port);
    // 같은 이름 둘: 핸드셰이크 한 번, 요청 둘
    for _ in 0..2 {
        assert_eq!(g.send(req(&url("secure.example.test"))).await.unwrap().body, b"<p>secure hello</p>");
    }
    assert_eq!((tls.accepted.load(Ordering::SeqCst), tls.requests.load(Ordering::SeqCst)), (1, 2), "one TLS connection served both");
    assert_eq!(tls.sni.lock().unwrap().iter().flatten().filter(|n| *n == "secure.example.test").count(), 2);
    // 같은 IP·포트인 다른 이름: 이미 열린 (secure.example.test용) 연결로 보내면 성공해 버린다. 새 핸드셰이크를 해서 인증서 이름 검사에 걸려야 한다
    let m = failed(g.send(req(&url("other.example.test"))).await);
    assert!(m.contains("TLS") || m.contains("certificate"), "{m}");
    assert_eq!(tls.accepted.load(Ordering::SeqCst), 2, "the other name made its own connection attempt");
    assert_eq!(tls.requests.load(Ordering::SeqCst), 2, "no request for the other name was ever sent over the first connection");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    // 원래 이름의 연결은 그대로 재사용된다
    g.send(req(&url("secure.example.test"))).await.unwrap();
    assert_eq!(tls.accepted.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_dns_change_to_a_forbidden_address_cannot_reach_a_pooled_connection() {
    // 공개 주소 자리의 요청은 가짜 프록시가 받는다. 프록시 연결이 풀에 남은 뒤 이름 풀이가 바뀌는 재바인딩을 흉내 낸다
    let proxy = keep_server(100, Duration::ZERO);
    let answer = Arc::new(Mutex::new(ips(&[PUBLIC])));
    let (lookup, calls) = dynamic_lookup(answer.clone());
    let mode = ProxyMode::Explicit(ProxyEndpoint::parse(&format!("http://127.0.0.1:{}", proxy.port)).unwrap());
    let g = guard(false, mode, lookup, b"");
    let send = || g.send(req("http://rebind.example.test/p"));
    send().await.unwrap();
    assert_eq!((proxy.conns(), proxy.requests(), g.idle_connections()), (1, 1, 1));
    assert_eq!(proxy.last_line(), format!("GET http://{PUBLIC}/p HTTP/1.1"));
    // 사설 주소 하나, 공개와 사설이 섞인 답, 매핑된 IPv6: 모두 풀을 보기 전에 거절된다. 연결도 요청도 늘지 않는다
    for bad in [&["127.0.0.1"][..], &[PUBLIC, "127.0.0.1"][..], &["::ffff:127.0.0.1"][..], &["169.254.169.254"][..]] {
        *answer.lock().unwrap() = ips(bad);
        let m = refused(send().await);
        assert!(m.contains("SSRF"), "{bad:?}: {m}");
        assert_eq!((proxy.conns(), proxy.requests()), (1, 1), "{bad:?}: nothing may be sent over the pooled connection");
    }
    // 원래 주소가 다시 답에 들어 있으면 재사용한다
    *answer.lock().unwrap() = ips(&[PUBLIC]);
    send().await.unwrap();
    assert_eq!((proxy.conns(), proxy.requests()), (1, 2));
    // 다른 공개 주소로 바뀌면(고정한 IP가 답에 없다) 재사용하지 않고, 낡은 연결을 닫는다
    *answer.lock().unwrap() = ips(&["93.184.216.35"]);
    send().await.unwrap();
    assert_eq!(proxy.last_line(), "GET http://93.184.216.35/p HTTP/1.1", "the new answer's address was used, not the old pin");
    assert_eq!(proxy.conns(), 2);
    wait_until("the connection pinned to the old address to be closed", || proxy.closed.load(Ordering::SeqCst) >= 1).await;
    assert_eq!(g.idle_connections(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 7, "every request resolved the name again");
}

#[tokio::test]
async fn a_connection_the_server_already_closed_is_replaced_not_reported() {
    // 서버가 한 번 답하고 알리지 않고 닫는다: 놀던 연결은 이미 죽어 있다
    let srv = keep_server(1, Duration::ZERO);
    let (lookup, _) = lookup_table(&[]);
    let g = guard(true, ProxyMode::Direct, lookup, b"");
    for i in 0..4 {
        let r = g.send(req(&format!("http://127.0.0.1:{}/{i}", srv.port))).await.unwrap();
        assert_eq!(r.body, b"<p>hello</p>", "request {i}");
    }
    assert_eq!(srv.requests(), 4);
    assert_eq!(srv.conns(), 4);
}

#[tokio::test]
async fn idle_connections_are_capped_and_a_closed_server_leaves_none_behind() {
    let srv = keep_server(100, Duration::from_millis(100));
    let (lookup, _) = lookup_table(&[]);
    let g = Arc::new(guard(true, ProxyMode::Direct, lookup, b""));
    let mut tasks = Vec::new();
    for _ in 0..12 {
        let (g, port) = (g.clone(), srv.port);
        tasks.push(tokio::spawn(async move { g.send(req(&format!("http://127.0.0.1:{port}/"))).await }));
    }
    for t in tasks {
        t.await.unwrap().unwrap();
    }
    assert_eq!(srv.conns(), 12, "parallel requests each needed a connection");
    assert!(g.idle_connections() <= 6, "at most 6 idle connections per destination, got {}", g.idle_connections());
    wait_until("the extra connections to be closed", || srv.closed.load(Ordering::SeqCst) >= 6).await;
}

// ---- 본문: 느린 서버·크기·압축 ----

#[tokio::test]
async fn a_slow_body_is_cut_off_by_the_overall_deadline() {
    let srv = Server::start(|s, _| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n");
        for _ in 0..200 {
            if s.write_all(&[b'x'; 10]).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let (lookup, _) = lookup_table(&[]);
    let g = guard(true, ProxyMode::Direct, lookup, b"");
    let mut r = req(&format!("http://127.0.0.1:{}/", srv.port));
    r.timeout = Duration::from_millis(500);
    let t = Instant::now();
    let m = failed(g.send(r).await);
    assert!(m.contains("timed out"), "{m}");
    assert!(t.elapsed() < Duration::from_millis(1_500), "{:?}", t.elapsed());
}

#[tokio::test]
async fn a_server_that_never_answers_is_cut_off_too() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let held: Vec<TcpStream> = l.incoming().flatten().take(1).collect();
        std::thread::sleep(Duration::from_secs(5));
        drop(held);
    });
    let (lookup, _) = lookup_table(&[]);
    let mut r = req(&format!("http://127.0.0.1:{port}/"));
    r.timeout = Duration::from_millis(400);
    let t = Instant::now();
    assert!(failed(guard(true, ProxyMode::Direct, lookup, b"").send(r).await).contains("timed out"));
    assert!(t.elapsed() < Duration::from_millis(1_500));
}

#[tokio::test]
async fn body_limits_hold_against_lying_lengths_endless_chunks_and_compression_bombs() {
    let srv = Server::start(|s, h| {
        let path = h.target().to_string();
        match path.as_str() {
            // 선언만 거대한 길이
            "/lie" => {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000000\r\nConnection: close\r\n\r\nshort");
            }
            // 끝없는 chunked
            "/endless" => {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
                let chunk = format!("{:x}\r\n{}\r\n", 8192, "y".repeat(8192));
                for _ in 0..100_000 {
                    if s.write_all(chunk.as_bytes()).is_err() {
                        return;
                    }
                }
            }
            "/bomb" => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
                e.write_all(&vec![0u8; 64 * 1024 * 1024]).unwrap();
                let z = e.finish().unwrap();
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", z.len());
                let _ = s.write_all(&z);
            }
            "/zstd" => {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Encoding: zstd\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc");
            }
            _ => ok_body(s, b"fine", ""),
        }
    });
    let (lookup, _) = lookup_table(&[]);
    let g = guard(true, ProxyMode::Direct, lookup, b"");
    for path in ["lie", "endless", "bomb"] {
        let mut r = req(&format!("http://127.0.0.1:{}/{path}", srv.port));
        r.max_body = 1 << 20;
        let t = Instant::now();
        let m = failed(g.send(r).await);
        assert!(m.contains("limit"), "{path}: {m}");
        assert!(t.elapsed() < Duration::from_secs(4), "{path} took {:?}", t.elapsed());
    }
    let m = failed(g.send(req(&format!("http://127.0.0.1:{}/zstd", srv.port))).await);
    assert!(m.contains("content-encoding"), "{m}");
    assert_eq!(g.send(req(&format!("http://127.0.0.1:{}/ok", srv.port))).await.unwrap().body, b"fine");
}

#[tokio::test]
async fn compressed_responses_arrive_decoded() {
    let text = "한글 본문과 English text. ".repeat(300);
    let t2 = text.clone();
    let srv = Server::start(move |s, h| {
        let (enc, body): (&str, Vec<u8>) = match h.target() {
            "/gzip" => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(t2.as_bytes()).unwrap();
                ("gzip", e.finish().unwrap())
            }
            "/br" => {
                let mut out = Vec::new();
                {
                    let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
                    w.write_all(t2.as_bytes()).unwrap();
                }
                ("br", out)
            }
            _ => {
                let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(t2.as_bytes()).unwrap();
                ("deflate", e.finish().unwrap())
            }
        };
        ok_body(s, &body, &format!("Content-Encoding: {enc}\r\n"));
    });
    let (lookup, _) = lookup_table(&[]);
    let g = guard(true, ProxyMode::Direct, lookup, b"");
    for p in ["gzip", "br", "deflate"] {
        let r = g.send(req(&format!("http://127.0.0.1:{}/{p}", srv.port))).await.unwrap();
        assert_eq!(String::from_utf8(r.body).unwrap(), text, "{p}");
    }
}

#[tokio::test]
async fn parallel_responses_share_one_total_byte_cap() {
    let srv = Server::start(|s, _| {
        std::thread::sleep(Duration::from_millis(50));
        ok_body(s, &vec![b'z'; 40_000], "");
    });
    let (lookup, _) = lookup_table(&[]);
    let g = Arc::new(guard(true, ProxyMode::Direct, lookup, b""));
    let budget = ByteBudget::new(100_000);
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (g, b, port) = (g.clone(), budget.clone(), srv.port);
        tasks.push(tokio::spawn(async move {
            let mut r = req(&format!("http://127.0.0.1:{port}/"));
            r.budget = Some(b);
            g.send(r).await
        }));
    }
    let mut delivered = 0usize;
    let mut limited = 0usize;
    for t in tasks {
        match t.await.unwrap() {
            Ok(r) => delivered += r.body.len(),
            Err(e) => {
                assert!(e.message().contains("limit"), "{e}");
                limited += 1;
            }
        }
    }
    assert!(delivered <= 100_000, "delivered {delivered} bytes through a 100000-byte cap");
    // 동시에 읽다 모자라진 응답은 실패하고 가져간 몫을 돌려준다: 성공한 응답만 예산을 쓴다(몇 개가 성공하는지는 끼어드는 순서에 달렸다)
    assert_eq!(delivered % 40_000, 0);
    assert!(limited >= 6, "at most two of eight can fit: {limited} limited");
    assert_eq!(budget.remaining(), 100_000 - delivered as u64, "failed responses gave their share back");
}

#[tokio::test]
async fn every_request_is_policy_checked_again_inside_the_guard() {
    let srv = hello();
    let (lookup, _) = lookup_table(&[("lan.example.test", &["10.0.0.7"])]);
    let g = guard(false, ProxyMode::Direct, lookup, b"");
    for bad in [
        format!("http://127.0.0.1:{}/", srv.port),
        format!("http://localhost:{}/", srv.port),
        "http://169.254.169.254/".into(),
        "http://[::1]/".into(),
        "http://lan.example.test/".into(),
        "file:///etc/passwd".into(),
        "ftp://example.com/".into(),
        "http://user:pw@example.com/".into(),
    ] {
        refused(g.send(req(&bad)).await);
    }
    assert_eq!(srv.hits(), 0);
}
