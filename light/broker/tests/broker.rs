//! 중개자 시험: 헬퍼 자리에 적대적인 가짜 헬퍼를 두고 틀을 직접 보낸다. 페이지는 시험 안의 로컬 서버가 준다.
//! 사설망을 막은 채 "공개 주소"로 보내는 경우는 로컬 가짜 프록시를 거친다(프록시는 받은 대상을 기록하고 로컬에서 답한다).
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tabripple_light_broker::wire::{self, FetchReply, FetchRequest};
use tabripple_light_broker::{Broker, Config, Limits, LookupFn, ProxyChoice, Report, UserCookie};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use url::Url;

const MARKER: &str = "MARKER-COOKIE-7f3a9c";
const SET_MARKER: &str = "SETMARKER-4b21e8";
const PUBLIC: &str = "93.184.216.34";

// ---- 시험용 서버(원 서버이자 가짜 프록시) ----

#[derive(Default)]
struct Seen {
    /// 요청 줄의 대상(프록시로 오면 절대 주소)
    targets: Vec<String>,
    cookies: Vec<Option<String>>,
    headers: Vec<Vec<(String, String)>>,
}

struct Server {
    port: u16,
    seen: Arc<Mutex<Seen>>,
    max_concurrent: Arc<AtomicUsize>,
}

impl Server {
    fn start() -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (cur, max) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (s2, c2, m2) = (seen.clone(), cur.clone(), max.clone());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (seen, cur, max) = (s2.clone(), c2.clone(), m2.clone());
                std::thread::spawn(move || {
                    let n = cur.fetch_add(1, Ordering::SeqCst) + 1;
                    max.fetch_max(n, Ordering::SeqCst);
                    handle(s, seen, port);
                    cur.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Server { port, seen, max_concurrent: max }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn proxy(&self) -> ProxyChoice {
        ProxyChoice::Explicit(format!("http://127.0.0.1:{}", self.port))
    }

    fn targets(&self) -> Vec<String> {
        self.seen.lock().unwrap().targets.clone()
    }

    fn hits(&self, needle: &str) -> usize {
        self.targets().iter().filter(|t| t.contains(needle)).count()
    }

    fn cookie_of(&self, needle: &str) -> Option<String> {
        let g = self.seen.lock().unwrap();
        g.targets.iter().zip(g.cookies.iter()).filter(|(t, _)| t.contains(needle)).last().and_then(|(_, c)| c.clone())
    }
}

fn handle(mut s: TcpStream, seen: Arc<Mutex<Seen>>, port: u16) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut first = String::new();
    if r.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let target = first.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mut headers = Vec::new();
    let mut len = 0usize;
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).unwrap_or(0) == 0 || l.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = l.trim_end().split_once(':') {
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
            if k == "content-length" {
                len = v.parse().unwrap_or(0);
            }
            headers.push((k, v));
        }
    }
    let mut body_in = vec![0u8; len];
    let _ = r.read_exact(&mut body_in);
    {
        let mut g = seen.lock().unwrap();
        g.targets.push(target.clone());
        g.cookies.push(headers.iter().find(|(k, _)| k == "cookie").map(|(_, v)| v.clone()));
        g.headers.push(headers.clone());
    }
    let path = match target.strip_prefix("http://") {
        Some(rest) => rest.find('/').map_or("/".to_string(), |i| rest[i..].to_string()),
        None => target.clone(),
    };
    let (status, extra, body): (&str, String, Vec<u8>) = match path.split('?').next().unwrap() {
        "/set" => ("200 OK", format!("Set-Cookie: srv={SET_MARKER}; Path=/\r\nSet-Cookie2: x=1\r\n"), b"set".to_vec()),
        // 관련 없는 도메인으로의 Domain 지정, 경로가 좁은 쿠키, 이미 만료된 쿠키
        "/set-bad-domain" => ("200 OK", "Set-Cookie: evil=EVIL-DOMAIN; Domain=example.org; Path=/\r\n".into(), b"x".to_vec()),
        "/set-scoped" => ("200 OK", "Set-Cookie: scoped=SCOPED-PATH; Path=/only\r\nSet-Cookie: gone=1; Max-Age=0\r\n".into(), b"x".to_vec()),
        "/redir-meta" => ("302 Found", "Location: http://169.254.169.254/latest/meta-data/\r\n".into(), Vec::new()),
        "/redir-evil" => ("302 Found", "Location: http://evil.example.test/\r\n".into(), Vec::new()),
        "/redir-local" => ("302 Found", format!("Location: http://127.0.0.1:{port}/secret\r\n"), Vec::new()),
        "/big" => {
            let n: usize = path.split("n=").nth(1).and_then(|v| v.parse().ok()).unwrap_or(5_000);
            ("200 OK", String::new(), vec![b'x'; n])
        }
        "/slow" => {
            std::thread::sleep(Duration::from_millis(path.split("ms=").nth(1).and_then(|v| v.parse().ok()).unwrap_or(2_000)));
            ("200 OK", String::new(), b"slow".to_vec())
        }
        "/many-headers" => ("200 OK", (0..400).map(|i| format!("X-H{i}: {}\r\n", "v".repeat(400))).collect(), b"h".to_vec()),
        "/echo-method" => ("200 OK", String::new(), format!("{} {}", first.split_whitespace().next().unwrap_or(""), body_in.len()).into_bytes()),
        _ => ("200 OK", String::new(), b"<p>hello</p>".to_vec()),
    };
    let head = format!("HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n", body.len());
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(&body);
}

// ---- 가짜 헬퍼 ----

struct Fake {
    io: DuplexStream,
    next: u32,
    task: tokio::task::JoinHandle<Report>,
    broker: Broker,
}

fn lookup_table(table: &[(&str, &[&str])]) -> LookupFn {
    let t: Vec<(String, Vec<IpAddr>)> = table.iter().map(|(h, ips)| (h.to_string(), ips.iter().map(|i| i.parse().unwrap()).collect())).collect();
    Arc::new(move |host: String, _port: u16| {
        let found = t.iter().find(|(h, _)| *h == host).map(|(_, ips)| ips.clone());
        Box::pin(async move { found.ok_or_else(|| format!("no such host {host}")) })
    })
}

fn config(top: &str, allow_private: bool) -> Config {
    let mut c = Config::new(Url::parse(top).unwrap(), allow_private, Vec::new());
    c.proxy = ProxyChoice::Direct;
    c.lookup = Some(lookup_table(&[]));
    c
}

impl Fake {
    fn start(cfg: Config) -> Fake {
        let broker = Broker::new(cfg).unwrap();
        let (mine, theirs) = tokio::io::duplex(64 * 1024 * 1024);
        let (r, w) = tokio::io::split(theirs);
        let task = tokio::spawn(broker.clone().serve(r, w));
        Fake { io: mine, next: 1, task, broker }
    }

    async fn send_raw(&mut self, bytes: &[u8]) {
        let _ = self.io.write_all(bytes).await;
    }

    async fn send(&mut self, req: &FetchRequest, body: &[u8]) {
        let head = serde_json::to_vec(req).unwrap();
        self.send_raw(&wire::encode_frame(&head, body)).await;
    }

    fn req(&mut self, method: &str, url: &str, headers: &[(&str, &str)], credentials: bool) -> FetchRequest {
        let id = self.next;
        self.next += 1;
        FetchRequest {
            v: wire::VERSION,
            id,
            method: method.into(),
            url: url.into(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            credentials,
            timeout_ms: 10_000,
            max_bytes: None,
        }
    }

    /// 답 하나. 통로가 닫혔으면 None.
    async fn recv(&mut self) -> Option<(FetchReply, Vec<u8>)> {
        let f = tokio::time::timeout(Duration::from_secs(20), wire::read_frame_async(&mut self.io, wire::MAX_REPLY_HEADER_BYTES, wire::MAX_REPLY_BODY_BYTES)).await.expect("broker answered in time");
        let (h, b) = f.ok()?;
        Some((serde_json::from_slice(&h).expect("reply schema"), b))
    }

    async fn fetch(&mut self, method: &str, url: &str, headers: &[(&str, &str)], credentials: bool) -> (FetchReply, Vec<u8>) {
        let req = self.req(method, url, headers, credentials);
        self.send(&req, &[]).await;
        let (rep, body) = self.recv().await.expect("a reply");
        assert_eq!(rep.id, req.id);
        (rep, body)
    }

    async fn get(&mut self, url: &str) -> (FetchReply, Vec<u8>) {
        self.fetch("GET", url, &[], true).await
    }

    /// 통로가 닫혔는지(위반 뒤) 확인하고 기록을 돌려준다.
    async fn closed(mut self) -> Report {
        let mut buf = [0u8; 1];
        let n = tokio::time::timeout(Duration::from_secs(5), self.io.read(&mut buf)).await.expect("closed in time").unwrap_or(0);
        assert_eq!(n, 0, "the broker must close the channel");
        tokio::time::timeout(Duration::from_secs(5), self.task).await.expect("serve ended").unwrap()
    }
}

fn refused(rep: &FetchReply) -> String {
    assert_eq!(rep.status, 0, "expected a refusal, got {rep:?}");
    rep.error.clone().expect("error text")
}

// ---- SSRF ----

#[tokio::test]
async fn private_addresses_and_local_names_are_refused_before_any_connection() {
    let srv = Server::start();
    let mut cfg = config(&format!("http://{PUBLIC}/"), false);
    cfg.proxy = srv.proxy();
    cfg.lookup = Some(lookup_table(&[("public.example.test", &[PUBLIC]), ("rebind-mixed.example.test", &[PUBLIC, "127.0.0.1"]), ("lan.example.test", &["10.0.0.7"]), ("v6.example.test", &["::1"])]));
    let mut f = Fake::start(cfg);
    for bad in [
        srv.url("/x"),
        format!("http://localhost:{}/x", srv.port),
        format!("http://localhost.:{}/x", srv.port),
        "http://169.254.169.254/latest/meta-data/".into(),
        "http://[::1]/".into(),
        "http://[::ffff:127.0.0.1]/".into(),
        "http://0x7f000001/".into(),
        "http://10.1.2.3/".into(),
        "http://192.168.0.1/".into(),
        "http://100.100.100.200/".into(),
        "http://[fd00::1]/".into(),
        "http://printer.local/".into(),
        "http://metadata.google.internal/".into(),
        "http://intranet/".into(),
        "http://rebind-mixed.example.test/".into(),
        "http://lan.example.test/".into(),
        "http://v6.example.test/".into(),
        "http://nx.example.test/".into(),
        "file:///etc/passwd".into(),
        "ftp://example.com/".into(),
    ] {
        let (rep, _) = f.get(&bad).await;
        refused(&rep);
    }
    assert!(srv.targets().is_empty(), "nothing may reach the network: {:?}", srv.targets());
    // 대조군: 공개 주소로 풀리는 이름은 프록시를 거쳐 나가고, 프록시에는 이름이 아니라 확인한 IP가 간다(고정)
    let (rep, body) = f.get("http://public.example.test/ok").await;
    assert_eq!(rep.status, 200, "{rep:?}");
    assert_eq!(body, b"<p>hello</p>");
    assert_eq!(srv.targets(), vec![format!("http://{PUBLIC}/ok")]);
}

#[tokio::test]
async fn dns_rebinding_cannot_swap_the_checked_address() {
    let srv = Server::start();
    // 첫 답은 공개 주소, 그다음부터는 루프백(재바인딩)
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    let lookup: LookupFn = Arc::new(move |_h: String, _p: u16| {
        let n = c2.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(vec![if n == 0 { PUBLIC } else { "127.0.0.1" }.parse().unwrap()]) })
    });
    // 프록시 경로: 이름 풀이 한 번, 그 IP로 고정
    let mut cfg = config(&format!("http://{PUBLIC}/"), false);
    cfg.proxy = srv.proxy();
    cfg.lookup = Some(lookup.clone());
    let mut f = Fake::start(cfg);
    let (rep, _) = f.get("http://rebind.example.test/a").await;
    assert_eq!(rep.status, 200, "{rep:?}");
    let (rep, _) = f.get("http://rebind.example.test/b").await;
    assert!(refused(&rep).contains("SSRF"), "{rep:?}");
    assert_eq!(srv.targets(), vec![format!("http://{PUBLIC}/a")], "the proxy only ever saw the validated IP");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one lookup per request, no second lookup behind the check");

    // 직접 경로: 연결에 쓰는 바로 그 답을 검사한다(이름이 루프백으로 풀리면 로컬 서버에 닿지 않는다)
    let srv2 = Server::start();
    let mut cfg = config(&format!("http://{PUBLIC}/"), false);
    cfg.lookup = Some(lookup_table(&[("evil.example.test", &["127.0.0.1"])]));
    let mut f = Fake::start(cfg);
    let (rep, _) = f.get(&format!("http://evil.example.test:{}/", srv2.port)).await;
    assert!(refused(&rep).contains("SSRF") || rep.error.as_deref().unwrap_or("").contains("forbidden"), "{rep:?}");
    assert!(srv2.targets().is_empty());
    // 대조군: 사설망 허용이면 같은 이름이 그 답(루프백)으로 이어진다 — reqwest가 시스템 이름 풀이가 아니라 이 답을 쓴다는 증거
    let mut cfg = config(&srv2.url("/"), true);
    cfg.lookup = Some(lookup_table(&[("evil.example.test", &["127.0.0.1"])]));
    let mut f = Fake::start(cfg);
    let (rep, _) = f.get(&format!("http://evil.example.test:{}/via-our-lookup", srv2.port)).await;
    assert_eq!(rep.status, 200, "{rep:?}");
    assert_eq!(srv2.hits("/via-our-lookup"), 1);
}

#[tokio::test]
async fn redirects_are_returned_not_followed_and_each_hop_is_checked() {
    let srv = Server::start();
    let mut cfg = config(&format!("http://{PUBLIC}/"), false);
    cfg.proxy = srv.proxy();
    cfg.lookup = Some(lookup_table(&[("evil.example.test", &["10.9.8.7"])]));
    let mut f = Fake::start(cfg);
    for (path, next) in [("/redir-meta", "http://169.254.169.254/latest/meta-data/".to_string()), ("/redir-evil", "http://evil.example.test/".into()), ("/redir-local", srv.url("/secret"))] {
        let (rep, _) = f.get(&format!("http://{PUBLIC}{path}")).await;
        assert_eq!(rep.status, 302, "{rep:?}");
        let loc = rep.headers.iter().find(|(k, _)| k == "location").map(|(_, v)| v.clone()).unwrap();
        assert_eq!(loc, next);
        // 헬퍼가 다음 걸음을 요청하면 같은 검사에 걸린다
        let (rep, _) = f.get(&loc).await;
        refused(&rep);
    }
    assert_eq!(srv.targets().len(), 3, "only the first hops went out: {:?}", srv.targets());
    assert_eq!(srv.hits("/secret"), 0);
}

// ---- 쿠키 ----

fn user_cookies() -> Vec<UserCookie> {
    serde_json::from_value(json!([
        { "name": "sid", "value": MARKER, "domain": "127.0.0.1", "path": "/", "httpOnly": true },
        { "name": "other", "value": "OTHER-SITE-VALUE", "domain": ".example.org", "path": "/" },
        { "name": "deep", "value": "DEEP-PATH-VALUE", "domain": "127.0.0.1", "path": "/admin" }
    ]))
    .unwrap()
}

#[tokio::test]
async fn user_cookies_are_attached_by_the_broker_and_never_reach_the_helper() {
    let srv = Server::start();
    let tap: tabripple_light_broker::Tap = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = config(&srv.url("/"), true);
    cfg.cookies = user_cookies();
    cfg.tap = Some(tap.clone());
    let mut f = Fake::start(cfg);
    assert_eq!(f.broker.cookies_seeded(), 2, "only cookies for this host are kept");
    assert!(!format!("{:?}", user_cookies()).contains(MARKER), "cookie values stay out of debug output");

    // 쿠키를 실을 요청: 사용자 쿠키(경로가 맞는 것만)가 붙는다
    let (rep, _) = f.get(&srv.url("/page")).await;
    assert_eq!(rep.status, 200);
    let sent = srv.cookie_of("/page").expect("cookie header");
    assert!(sent.contains(&format!("sid={MARKER}")) && !sent.contains("OTHER-SITE") && !sent.contains("DEEP-PATH"), "{sent}");
    // 경로가 맞으면 그 쿠키도
    f.get(&srv.url("/admin/x")).await;
    assert!(srv.cookie_of("/admin/x").unwrap().contains("DEEP-PATH-VALUE"));
    // 엔진이 쿠키를 싣지 않는 요청(credentials=false): 붙이지 않는다
    f.fetch("GET", &srv.url("/anon"), &[], false).await;
    assert_eq!(srv.cookie_of("/anon"), None);
    // 다른 호스트(localhost는 127.0.0.1의 쿠키를 받지 않는다)
    f.get(&format!("http://localhost:{}/elsewhere", srv.port)).await;
    assert_eq!(srv.cookie_of("/elsewhere"), None);

    // 서버가 심은 쿠키: 중개자 항아리에 들어가 다음 요청에 붙고, 헬퍼에는 Set-Cookie가 건너가지 않는다
    let (rep, _) = f.get(&srv.url("/set")).await;
    assert!(rep.headers.iter().all(|(k, _)| !k.starts_with("set-cookie")), "{:?}", rep.headers);
    f.get(&srv.url("/after")).await;
    assert!(srv.cookie_of("/after").unwrap().contains(&format!("srv={SET_MARKER}")));

    // 페이지 스크립트가 만든 쿠키는 함께 가고, 사용자 쿠키와 이름이 겹치면 사용자 쿠키가 이긴다
    f.fetch("GET", &srv.url("/mixed"), &[("cookie", "page=1; sid=forged")], true).await;
    let mixed = srv.cookie_of("/mixed").unwrap();
    assert!(mixed.contains("page=1") && mixed.contains(&format!("sid={MARKER}")) && !mixed.contains("forged"), "{mixed}");

    // 헬퍼가 받은 모든 바이트에 쿠키 값이 없다
    let got = tap.lock().unwrap().clone();
    assert!(!got.is_empty());
    let got = String::from_utf8_lossy(&got);
    for secret in [MARKER, SET_MARKER, "DEEP-PATH-VALUE", "OTHER-SITE-VALUE"] {
        assert!(!got.contains(secret), "{secret} reached the helper");
    }
    let report = f.broker.report();
    assert!(!format!("{report:?}").contains(MARKER));
}

#[tokio::test]
async fn server_cookies_are_scoped_by_domain_path_and_expiry() {
    let srv = Server::start();
    let mut f = Fake::start(config(&srv.url("/"), true));
    // 관련 없는 Domain 지정은 거절되어 다음 요청에 붙지 않는다
    f.get(&srv.url("/set-bad-domain")).await;
    f.get(&srv.url("/after-bad")).await;
    assert_eq!(srv.cookie_of("/after-bad"), None);
    // 경로가 좁은 쿠키는 그 경로에만 붙는다
    f.get(&srv.url("/set-scoped")).await;
    f.get(&srv.url("/elsewhere-scoped")).await;
    assert_eq!(srv.cookie_of("/elsewhere-scoped"), None);
    f.get(&srv.url("/only/page")).await;
    assert_eq!(srv.cookie_of("/only/page").as_deref(), Some("scoped=SCOPED-PATH"));
    // credentials=false이면 응답의 Set-Cookie도 받지 않는다
    f.fetch("GET", &srv.url("/set"), &[], false).await;
    f.get(&srv.url("/after-anon-set")).await;
    assert_eq!(srv.cookie_of("/after-anon-set"), None);
}

#[tokio::test]
async fn parallel_responses_share_the_total_byte_cap() {
    let srv = Server::start();
    let mut cfg = config(&srv.url("/"), true);
    cfg.limits = Limits { max_total_response_bytes: 100_000, ..Limits::default() };
    let mut f = Fake::start(cfg);
    let n = 8;
    for _ in 0..n {
        let req = f.req("GET", &srv.url("/big?n=40000"), &[], false);
        f.send(&req, &[]).await;
    }
    let (mut delivered, mut limited) = (0usize, 0usize);
    for _ in 0..n {
        let (rep, body) = f.recv().await.unwrap();
        if rep.status == 200 {
            delivered += body.len();
        } else {
            assert!(rep.error.clone().unwrap_or_default().contains("limit"), "{rep:?}");
            limited += 1;
        }
    }
    assert!(delivered <= 100_000, "{delivered} bytes got through a 100000-byte cap");
    assert!(limited >= 6, "{limited}");
}

#[tokio::test]
async fn the_cookie_jar_is_per_read() {
    let srv = Server::start();
    let mut f = Fake::start(config(&srv.url("/"), true));
    f.get(&srv.url("/set")).await;
    f.get(&srv.url("/same-read")).await;
    assert!(srv.cookie_of("/same-read").is_some_and(|c| c.contains(SET_MARKER)));
    // 다음 읽기(새 중개자)에는 남지 않는다
    let mut g = Fake::start(config(&srv.url("/"), true));
    g.get(&srv.url("/next-read")).await;
    assert_eq!(srv.cookie_of("/next-read"), None);
}

// ---- 한도 ----

#[tokio::test]
async fn limits_are_enforced() {
    let srv = Server::start();
    let mut cfg = config(&srv.url("/"), true);
    cfg.limits = Limits { max_fetches: 4, max_response_bytes: 1_000, max_total_response_bytes: 1_500, ..Limits::default() };
    let mut f = Fake::start(cfg);
    let (rep, body) = f.get(&srv.url("/big?n=900")).await;
    assert_eq!((rep.status, body.len()), (200, 900));
    // 한 응답 상한
    let (rep, _) = f.get(&srv.url("/big?n=5000")).await;
    assert!(refused(&rep).contains("limit"), "{rep:?}");
    // 합계 상한: 남은 600바이트보다 큰 응답은 실패
    let (rep, _) = f.get(&srv.url("/big?n=900")).await;
    assert!(refused(&rep).contains("limit"), "{rep:?}");
    f.get(&srv.url("/small")).await;
    // 요청 수 상한(4): 다섯 번째부터 거절, 서버에 닿지 않는다
    let (rep, _) = f.get(&srv.url("/fifth")).await;
    assert!(refused(&rep).contains("fetch limit"), "{rep:?}");
    assert_eq!(srv.hits("/fifth"), 0);
    let r = f.broker.report();
    assert_eq!((r.requests, r.refused), (5, 1), "{r:?}");
}

/// 요청이 알린 본문 상한(`max_bytes`, 스타일시트의 2MiB 등)은 중개자 한도보다 작으면 그 자리에서 읽기를 멈춘다: 넘는 응답은 실패하고
/// 합계 예산에서 빠지지 않는다. 상한을 알리지 않은 같은 응답은 중개자 한도로 받는다.
#[tokio::test]
async fn a_per_request_body_cap_stops_the_read_and_spends_no_budget() {
    let srv = Server::start();
    let mut f = Fake::start(config(&srv.url("/"), true));
    let mut capped = f.req("GET", &srv.url("/big?n=1500"), &[], false);
    capped.max_bytes = Some(1_000);
    f.send(&capped, &[]).await;
    let (rep, body) = f.recv().await.unwrap();
    assert!(refused(&rep).contains("over the limit of 1000 bytes"), "{rep:?}");
    assert!(body.is_empty());
    let mut fits = f.req("GET", &srv.url("/big?n=900"), &[], false);
    fits.max_bytes = Some(1_000);
    f.send(&fits, &[]).await;
    let (rep, body) = f.recv().await.unwrap();
    assert_eq!((rep.status, body.len()), (200, 900));
    let (rep, body) = f.get(&srv.url("/big?n=1500")).await;
    assert_eq!((rep.status, body.len()), (200, 1_500));
    let r = f.broker.report();
    assert_eq!((r.sent, r.failed, r.response_bytes), (2, 1, 2_400), "{r:?}");
}

#[tokio::test]
async fn slow_servers_and_the_session_clock_are_cut_off() {
    let srv = Server::start();
    let mut cfg = config(&srv.url("/"), true);
    cfg.limits = Limits { max_fetch_timeout: Duration::from_millis(500), session_timeout: Some(Duration::from_millis(1_500)), ..Limits::default() };
    let mut f = Fake::start(cfg);
    let t = Instant::now();
    // 헬퍼가 1분을 달라고 해도 중개자 상한(0.5초)까지만
    let mut req = f.req("GET", &srv.url("/slow?ms=3000"), &[], false);
    req.timeout_ms = 60_000;
    f.send(&req, &[]).await;
    let (rep, _) = f.recv().await.unwrap();
    assert!(refused(&rep).contains("timed out") || rep.error.as_deref().unwrap_or("").contains("timeout"), "{rep:?}");
    assert!(t.elapsed() < Duration::from_millis(1_400), "{:?}", t.elapsed());
    // 세션 시간이 지나면 새 요청은 받지 않는다
    tokio::time::sleep(Duration::from_millis(1_600)).await;
    let (rep, _) = f.get(&srv.url("/late")).await;
    assert!(refused(&rep).contains("time is up"), "{rep:?}");
    assert_eq!(srv.hits("/late"), 0);
}

#[tokio::test]
async fn concurrency_is_capped() {
    let srv = Server::start();
    let mut cfg = config(&srv.url("/"), true);
    cfg.limits = Limits { max_in_flight: 3, ..Limits::default() };
    let mut f = Fake::start(cfg);
    let n = 12;
    for i in 0..n {
        let req = f.req("GET", &srv.url(&format!("/slow?ms=150&i={i}")), &[], false);
        f.send(&req, &[]).await;
    }
    let mut ids = Vec::new();
    for _ in 0..n {
        let (rep, _) = f.recv().await.unwrap();
        assert_eq!(rep.status, 200, "{rep:?}");
        ids.push(rep.id);
    }
    ids.sort();
    assert_eq!(ids, (1..=n as u32).collect::<Vec<_>>());
    assert!(srv.max_concurrent.load(Ordering::SeqCst) <= 3, "server saw {} at once", srv.max_concurrent.load(Ordering::SeqCst));
}

#[tokio::test]
async fn oversized_response_headers_fail_the_request() {
    let srv = Server::start();
    let mut f = Fake::start(config(&srv.url("/"), true));
    let (rep, _) = f.get(&srv.url("/many-headers")).await;
    assert!(refused(&rep).contains("headers"), "{rep:?}");
}

// ---- 적대적 헬퍼 ----

#[tokio::test]
async fn malformed_requests_are_refused_one_by_one() {
    let srv = Server::start();
    let mut f = Fake::start(config(&srv.url("/"), true));
    let u = srv.url("/x");
    for (method, headers) in [
        ("TRACE", vec![]),
        ("CONNECT", vec![]),
        ("get", vec![]),
        ("GET\r\nX: y", vec![]),
        ("GET", vec![("X-Inject", "a\r\nHost: evil")]),
        ("GET", vec![("Bad Name", "1")]),
        ("GET", vec![("X-Long", &*"v".repeat(wire::MAX_HEADER_VALUE_BYTES + 1).leak())]),
    ] {
        let (rep, _) = f.fetch(method, &u, &headers, true).await;
        refused(&rep);
    }
    let many: Vec<(String, String)> = (0..=wire::MAX_HEADERS).map(|i| (format!("x-{i}"), "1".to_string())).collect();
    let mut req = f.req("GET", &u, &[], true);
    req.headers = many;
    f.send(&req, &[]).await;
    refused(&f.recv().await.unwrap().0);
    // 본문이 있는 GET, 사용자 정보가 든 주소, 아주 긴 주소
    let req = f.req("GET", &u, &[], true);
    f.send(&req, b"body").await;
    refused(&f.recv().await.unwrap().0);
    let (rep, _) = f.get(&format!("http://u:p@127.0.0.1:{}/", srv.port)).await;
    refused(&rep);
    let (rep, _) = f.get(&format!("{u}?{}", "q".repeat(wire::MAX_URL_BYTES))).await;
    refused(&rep);
    assert!(srv.targets().is_empty(), "{:?}", srv.targets());
    // 통로는 그대로라서 바른 요청은 통한다(호스트·길이 같은 관리 헤더는 조용히 뺀다)
    let (rep, body) = f.fetch("POST", &srv.url("/echo-method"), &[("host", "evil.test"), ("content-length", "999"), ("transfer-encoding", "chunked")], false).await;
    assert_eq!(rep.status, 200);
    assert_eq!(body, b"POST 0");
    let h = srv.seen.lock().unwrap().headers.last().unwrap().clone();
    assert!(h.iter().any(|(k, v)| k == "host" && v.starts_with("127.0.0.1")), "{h:?}");
    assert!(f.broker.report().violation.is_none());
}

async fn expect_violation(bytes: Vec<u8>, what: &str) {
    let srv = Server::start();
    let mut f = Fake::start(config(&srv.url("/"), true));
    f.send_raw(&bytes).await;
    // 헬퍼가 쓰기를 끝낸다(잘린 틀이 영원히 기다리지 않게)
    let _ = f.io.shutdown().await;
    let report = f.closed().await;
    assert!(report.violation.is_some(), "{what}: {report:?}");
    assert!(srv.targets().is_empty(), "{what}");
}

fn frame_json(v: serde_json::Value) -> Vec<u8> {
    wire::encode_frame(v.to_string().as_bytes(), b"")
}

#[tokio::test]
async fn protocol_violations_close_the_channel() {
    let good = json!({ "v": 1, "id": 1, "method": "GET", "url": "http://127.0.0.1:9/", "headers": [], "credentials": false, "timeout_ms": 1000 });
    // 길이 앞머리가 터무니없다(메모리를 잡기 전에 거절)
    let mut huge = u32::MAX.to_be_bytes().to_vec();
    huge.extend_from_slice(&0u32.to_be_bytes());
    expect_violation(huge, "huge header length").await;
    let mut huge_body = 10u32.to_be_bytes().to_vec();
    huge_body.extend_from_slice(&((wire::MAX_REQUEST_BODY_BYTES + 1) as u32).to_be_bytes());
    expect_violation(huge_body, "huge body length").await;
    expect_violation(wire::encode_frame(b"not json", b""), "garbage").await;
    let mut extra = good.clone();
    extra["cookies"] = json!("give me");
    expect_violation(frame_json(extra), "unknown field").await;
    let mut v2 = good.clone();
    v2["v"] = json!(2);
    expect_violation(frame_json(v2), "version").await;
    let mut neg = good.clone();
    neg["id"] = json!(-1);
    expect_violation(frame_json(neg), "bad id").await;
    // 잘린 틀
    let mut cut = frame_json(good.clone());
    cut.truncate(cut.len() - 3);
    expect_violation(cut, "truncated").await;
}

#[tokio::test]
async fn a_duplicate_request_id_closes_the_channel() {
    let srv = Server::start();
    let mut f = Fake::start(config(&srv.url("/"), true));
    let req = f.req("GET", &srv.url("/slow?ms=500"), &[], false);
    f.send(&req, &[]).await;
    f.send(&req, &[]).await;
    let report = f.closed().await;
    assert!(report.violation.unwrap().contains("already in flight"));
}
