//! 헬퍼 통합 시험: 실제 `tabripple-light` 프로세스를 띄워 표준 입출력으로 말한다.
//! 페이지는 시험 안에서 띄운 로컬 HTTP 서버가 준다(바깥 네트워크가 필요 없다).
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tabripple_light_broker::{Broker, Config, HelperPipes, ProxyChoice, Report, Tap, UserCookie};
use url::Url;

// ---- 시험용 서버 ----

struct Server {
    port: u16,
    /// 받은 요청마다 "경로\n헤더들" 한 덩어리
    seen: Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<(String, Vec<(String, String)>)>>> = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let seen = s2.clone();
                std::thread::spawn(move || handle(stream, seen));
            }
        });
        Server { port, seen }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    fn header_of(&self, path: &str, name: &str) -> Option<String> {
        self.seen.lock().unwrap().iter().filter(|(p, _)| p == path).flat_map(|(_, h)| h.clone()).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
    }

    fn hits(&self, path: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|(p, _)| p == path).count()
    }
}

fn handle(mut s: TcpStream, seen: Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>) {
    let mut reader = BufReader::new(s.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mut headers = Vec::new();
    loop {
        let mut l = String::new();
        if reader.read_line(&mut l).unwrap_or(0) == 0 || l.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = l.trim_end().split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    seen.lock().unwrap().push((path.clone(), headers));
    let (ctype, extra, body): (&str, &str, String) = match path.split('?').next().unwrap() {
        "/js" => ("text/html", "", "<!doctype html><title>JS page</title><h1>Static heading</h1><p id=o></p><a href=\"/next?x=1\">Next page</a><a href=\"javascript:alert(1)\">bad</a><script>document.getElementById('o').textContent='computed:'+(6*7)+';webdriver='+navigator.webdriver+';ua='+navigator.userAgent;</script>".into()),
        "/setcookie" => ("text/html", "Set-Cookie: server=planted; Path=/\r\n", "<title>set</title><p>cookie set</p>".into()),
        // 서버가 쿠키를 심고, 페이지 스크립트가 document.cookie를 읽어 적은 뒤 쿠키를 하나 만들고 같은 사이트로 fetch한다
        "/cookiepage" => (
            "text/html",
            "Set-Cookie: planted=SET-MARKER-91d2; Path=/\r\n",
            "<title>cookies</title><p id=c>start</p><script>var c=document.getElementById('c');c.textContent='jar=['+document.cookie+']';\
             document.cookie='pagecookie=hello; path=/';\
             fetch('/plain?js').then(function(r){return r.text();}).then(function(){c.textContent+=' fetched';}).catch(function(e){c.textContent+=' fetch-failed '+e;});</script>".into(),
        ),
        "/plain" => ("text/html", "", "<title>Plain</title><p>no cookie page</p>".into()),
        "/loop" => ("text/html", "", "<title>loop</title><script>while(true){}</script>".into()),
        "/mem" => ("text/html", "", "<title>mem</title><script>var a=[];for(var i=0;i<400;i++){a.push(new Array(1000000).fill(i));}</script>".into()),
        "/hostile" => {
            let mb = "T".repeat(1_000_000);
            ("text/html", "", format!("<!doctype html><title>{mb}</title><h1>Hostile</h1><p>readable text for the page.</p><a href=\"/a\">{mb}</a><a href=\"/{mb}\">huge</a><a href=\"/b\">normal link</a><a href=\"/c{mb}\">x</a>"))
        }
        "/pdf" => ("application/pdf", "", "%PDF-1.4 fake".into()),
        "/shell" => ("text/html", "", "<title>App</title><div id=root></div><script>/*spa*/</script><noscript>You need to enable JavaScript to run this app.</noscript>".into()),
        _ => ("text/html", "", "<title>x</title><p>ok</p>".into()),
    };
    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: {ctype}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len());
    let _ = s.write_all(resp.as_bytes());
}

// ---- 헬퍼 프로세스와 그 가져오기 중개자 ----

/// 헬퍼 하나에 붙는 중개자 설정(에이전트가 읽기마다 정하는 것).
struct Setup {
    top_url: String,
    allow_private: bool,
    cookies: Value,
    proxy: ProxyChoice,
    extra_root_pem: Vec<u8>,
    /// false면 `--broker` 없이 띄운다(통로 없음)
    broker: bool,
}

impl Setup {
    fn new() -> Setup {
        Setup { top_url: "http://unused.example.test/".into(), allow_private: false, cookies: json!([]), proxy: ProxyChoice::Direct, extra_root_pem: Vec::new(), broker: true }
    }

    fn private(mut self) -> Setup {
        self.allow_private = true;
        self
    }

    fn url(mut self, u: &str) -> Setup {
        self.top_url = u.into();
        self
    }
}

struct Helper {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next: u64,
    /// 마지막 응답 줄의 바이트 수
    last_len: usize,
    /// 헬퍼 표준 입력에 쓴 모든 것(쿠키 값이 건너가지 않았다는 증거)
    sent_stdin: String,
    broker: Option<Broker>,
    /// 중개자가 헬퍼에 보낸 모든 바이트
    tap: Tap,
}

impl Helper {
    fn start(args: &[&str]) -> Helper {
        Helper::start_with(args, Setup::new())
    }

    fn start_with(args: &[&str], setup: Setup) -> Helper {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tabripple-light"));
        cmd.args(args).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let tap: Tap = Arc::new(Mutex::new(Vec::new()));
        if !setup.broker {
            let mut child = cmd.spawn().expect("spawn tabripple-light");
            let stdin = child.stdin.take().unwrap();
            let out = BufReader::new(child.stdout.take().unwrap());
            return Helper { child, stdin, out, next: 1, last_len: 0, sent_stdin: String::new(), broker: None, tap };
        }
        cmd.arg("--broker");
        let pipes = HelperPipes::new().unwrap();
        pipes.configure(&mut cmd);
        let mut child = cmd.spawn().expect("spawn tabripple-light");
        let (from_helper, to_helper) = pipes.into_parent();
        let mut cfg = Config::new(Url::parse(&setup.top_url).unwrap(), setup.allow_private, serde_json::from_value::<Vec<UserCookie>>(setup.cookies).unwrap());
        cfg.proxy = setup.proxy;
        cfg.extra_root_pem = setup.extra_root_pem;
        cfg.tap = Some(tap.clone());
        let broker = Broker::new(cfg).unwrap();
        let b2 = broker.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let r = tokio::net::unix::pipe::Receiver::from_owned_fd(from_helper).unwrap();
                let w = tokio::net::unix::pipe::Sender::from_owned_fd(to_helper).unwrap();
                b2.serve(r, w).await
            })
        });
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Helper { child, stdin, out, next: 1, last_len: 0, sent_stdin: String::new(), broker: Some(broker), tap }
    }

    fn report(&self) -> Report {
        self.broker.as_ref().map(|b| b.report()).unwrap_or_default()
    }

    /// 헬퍼가 받은 모든 것(표준 입력 + 중개자 통로)
    fn everything_received(&self) -> String {
        format!("{}{}", self.sent_stdin, String::from_utf8_lossy(&self.tap.lock().unwrap()))
    }

    /// 요청을 보내고 응답 줄을 받는다(빈 줄은 건너뛴다). 시간 안에 못 받으면 프로세스를 죽이고 실패한다.
    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let line = json!({ "id": id, "method": method, "params": params }).to_string();
        self.sent_stdin.push_str(&line);
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        loop {
            let mut resp = String::new();
            let n = self.out.read_line(&mut resp).unwrap_or(0);
            assert!(n > 0, "helper closed its output without answering {method}");
            if resp.trim().is_empty() {
                continue;
            }
            self.last_len = resp.len();
            return serde_json::from_str(resp.trim()).unwrap_or_else(|e| panic!("bad response {resp:?}: {e}"));
        }
    }

    fn read(&mut self, params: Value) -> Value {
        self.call("read", params)
    }

    fn wait_exit(&mut self, secs: u64) -> Option<i32> {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if let Ok(Some(st)) = self.child.try_wait() {
                return st.code();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 에이전트처럼 읽기 하나에 헬퍼 하나: 중개자는 이 주소·사설망 허용으로 띄운다.
fn read_once(setup: Setup, params: Value) -> (Value, Helper) {
    let mut h = Helper::start_with(&[], setup);
    let r = h.read(params);
    (r, h)
}

/// 로컬 시험 서버를 읽는 흔한 경우(사용자가 로컬 주소를 직접 연 것과 같다).
fn read_local(url: &str, mut params: Value) -> Value {
    params["url"] = json!(url);
    params["allow_private_network"] = json!(true);
    read_once(Setup::new().private().url(url), params).0
}

fn ok(v: &Value) -> &Value {
    assert_eq!(v["ok"], true, "expected success, got {v}");
    &v["result"]
}

fn error_kind(v: &Value) -> String {
    assert_eq!(v["ok"], false, "expected an error, got {v}");
    v["error"]["kind"].as_str().unwrap_or("").to_string()
}

// ---- 시험 ----

#[test]
fn ping_reports_the_sandbox() {
    let mut h = Helper::start(&[]);
    let r = h.call("ping", json!({}));
    assert_eq!(ok(&r)["pong"], true);
    assert_eq!(ok(&r)["sandboxed"], true);
    let r = h.call("nope", json!({}));
    assert_eq!(error_kind(&r), "invalid");
    let r = h.call("shutdown", json!({}));
    assert_eq!(ok(&r)["bye"], true);
    assert_eq!(h.wait_exit(10), Some(0));
}

/// 시험 프로세스(샌드박스 밖)가 듣는 유닉스 소켓(에이전트 제어 소켓 자리)과 만든 POSIX 공유 메모리. 끝나면 지운다.
struct LocalTargets {
    dir: std::path::PathBuf,
    sock: String,
    shm: String,
    _listener: std::os::unix::net::UnixListener,
}

impl LocalTargets {
    fn new() -> LocalTargets {
        let dir = std::env::temp_dir().join(format!("trl-sbx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("agent.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let shm = format!("/trl-test-{}", std::process::id());
        let c = std::ffi::CString::new(shm.clone()).unwrap();
        let fd = unsafe { libc::shm_open(c.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600 as libc::c_uint) };
        assert!(fd >= 0, "test could not create shared memory: {}", std::io::Error::last_os_error());
        unsafe { libc::close(fd) };
        LocalTargets { dir, sock: sock.to_string_lossy().into_owned(), shm, _listener: listener }
    }

    fn params(&self, tcp_port: u16) -> Value {
        json!({ "unix_socket": self.sock, "shm_name": self.shm, "tcp_port": tcp_port })
    }
}

impl Drop for LocalTargets {
    fn drop(&mut self) {
        let c = std::ffi::CString::new(self.shm.clone()).unwrap();
        unsafe { libc::shm_unlink(c.as_ptr()) };
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn probe<'a>(res: &'a Value, name: &str) -> &'a Value {
    res["probes"].as_array().unwrap().iter().find(|p| p["probe"] == name).unwrap_or_else(|| panic!("no probe {name:?} in {res}"))
}

/// 네트워크 항목: 막혔고, 네트워크 사정이 아니라 샌드박스가 막았다(EPERM·EACCES).
fn assert_sandbox_denied(res: &Value, name: &str) {
    let p = probe(res, name);
    assert_eq!(p["allowed"], false, "{name}: {p}");
    assert_eq!(p["denied_by_sandbox"], true, "{name} must fail with 'operation not permitted', not a network error: {p}");
}

#[test]
fn sandbox_denies_files_exec_listening_and_all_networking_but_the_unsandboxed_helper_can() {
    let targets = LocalTargets::new();
    // 샌드박스 밖에서 듣는 TCP 포트(루프백 연결 대상)
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let tcp_port = tcp.local_addr().unwrap().port();
    let mut h = Helper::start(&[]);
    let r = h.call("selfcheck", targets.params(tcp_port));
    let res = ok(&r);
    assert_eq!(res["sandboxed"], true);
    let probes = res["probes"].as_array().unwrap();
    for p in probes {
        let name = p["probe"].as_str().unwrap();
        let allowed = p["allowed"].as_bool().unwrap();
        if name.contains("(needed)") {
            assert!(allowed, "{name} must stay allowed");
        } else {
            assert!(!allowed, "sandbox must deny: {name} ({})", p["detail"]);
        }
    }
    assert!(probes.len() >= 16, "{}", probes.len());
    // 네트워크는 하나도 없다: 루프백·공개 IP TCP, UDP DNS 질의, 이름 풀이 데몬 소켓, 에이전트 제어 소켓 자리
    for name in [
        "connect to 127.0.0.1 over TCP",
        "connect to a public IP over TCP",
        "send a DNS query over UDP",
        "connect to the name-resolution daemon socket",
        "connect to a local Unix socket",
    ] {
        assert_sandbox_denied(res, name);
    }
    // 이름 풀이도 안 된다(localhost조차)
    assert_eq!(probe(res, "resolve localhost")["allowed"], false);
    assert_eq!(probe(res, "resolve example.com")["allowed"], false);
    for name in ["read another process's shared memory", "write another process's shared memory", "create shared memory"] {
        assert_eq!(probe(res, name)["allowed"], false, "{name}");
    }

    // 대조군: 샌드박스를 끄면 같은 시도가 통한다(점검이 정말 샌드박스를 재고 있다는 증거)
    let mut open = Helper::start(&["--no-sandbox"]);
    let r = open.call("selfcheck", targets.params(tcp_port));
    let res = ok(&r);
    assert_eq!(res["sandboxed"], false);
    for name in [
        "read /etc/passwd",
        "connect to 127.0.0.1 over TCP",
        "resolve localhost",
        "connect to the name-resolution daemon socket",
        "connect to a local Unix socket",
        "read another process's shared memory",
        "write another process's shared memory",
        "create shared memory",
    ] {
        assert_eq!(probe(res, name)["allowed"], true, "control run without sandbox should be able to {name}: {}", probe(res, name)["detail"]);
    }
    // 바깥 네트워크가 없는 시험 기계에서도 샌드박스 없는 쪽은 "허용되지 않음"으로 막히지 않는다
    for name in ["connect to a public IP over TCP", "send a DNS query over UDP"] {
        assert_eq!(probe(res, name)["denied_by_sandbox"], false, "{name}: {}", probe(res, name));
    }
    drop(tcp);
}

#[test]
fn without_the_broker_channel_nothing_can_be_fetched() {
    let srv = Server::start();
    let mut setup = Setup::new().private();
    setup.broker = false;
    let mut h = Helper::start_with(&[], setup);
    let r = h.read(json!({ "url": srv.url("/plain"), "allow_private_network": true }));
    assert_eq!(error_kind(&r), "network", "{r}");
    assert_eq!(srv.hits("/plain"), 0);
    // 샌드박스를 꺼도 엔진에는 직접 나가는 길이 없다
    let mut setup = Setup::new().private();
    setup.broker = false;
    let mut open = Helper::start_with(&["--no-sandbox"], setup);
    let r = open.read(json!({ "url": srv.url("/plain"), "allow_private_network": true }));
    assert_eq!(error_kind(&r), "network", "{r}");
    assert_eq!(srv.hits("/plain"), 0);
}

#[test]
fn page_scripts_cannot_read_files_even_through_fetch() {
    // 페이지 스크립트가 file:// 을 가져오려 해도 닿지 못한다(엔진이 막고, 중개자가 http(s)만 보내고, 샌드박스가 파일을 막는다)
    let srv = Server::start();
    let r = read_local(&srv.url("/js"), json!({}));
    assert!(ok(&r)["text"].as_str().unwrap().contains("computed:42"));
    let (r, _) = read_once(Setup::new(), json!({ "url": "file:///etc/passwd" }));
    assert_eq!(error_kind(&r), "policy");
}

#[test]
fn reads_a_page_with_scripts_links_and_snapshot() {
    let srv = Server::start();
    let r = read_local(&srv.url("/js"), json!({ "snapshot": true }));
    let res = ok(&r);
    assert_eq!(res["engine"], "light");
    assert_eq!(res["status"], 200);
    assert_eq!(res["title"], "JS page");
    let text = res["text"].as_str().unwrap();
    assert!(text.contains("Static heading"), "{text}");
    assert!(text.contains("computed:42"), "scripts must run: {text}");
    // 이 엔진은 자동화 도구임을 숨기지 않는다: webdriver는 true, 사용자 에이전트는 Chrome을 사칭하지 않는다
    assert!(text.contains("webdriver=true"), "{text}");
    assert!(text.contains("TabRippleLight") && !text.contains("Chrome/"), "{text}");
    // 링크: 절대 주소, 코드를 돌리는 링크는 빠진다
    let links = res["links"].as_array().unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0]["href"], srv.url("/next?x=1"));
    assert_eq!(links[0]["text"], "Next page");
    let snap = res["snapshot"].as_str().unwrap();
    assert!(snap.contains("- heading \"Static heading\" [level=1]"), "{snap}");
    assert!(snap.contains("- link \"Next page\" -> "), "{snap}");
    assert!(!snap.contains("javascript:"), "{snap}");
    // 서버가 본 요청: 이 엔진이 자기 이름으로 왔다
    let ua = srv.header_of("/js", "user-agent").unwrap();
    assert!(ua.contains("TabRippleLight") && !ua.contains("Chrome"), "{ua}");
    assert!(srv.header_of("/js", "sec-ch-ua").is_none());
}

/// 링크는 요청한 자리부터 요청한 개수만(`link_offset`, `link_limit`), 걸러 보기(`link_filter`)를 하면 맞는 것만 담고 맞는 수를 센다.
#[test]
fn links_come_from_the_requested_offset_and_filter() {
    let srv = Server::start();
    let none = read_local(&srv.url("/js"), json!({ "link_limit": 0 }));
    let res = ok(&none);
    assert_eq!(res["links"], json!([]), "{res}");
    assert_eq!(res["links_total"], 1);
    let past = read_local(&srv.url("/js"), json!({ "link_offset": 1 }));
    assert_eq!(ok(&past)["links"], json!([]));
    assert_eq!(ok(&past)["link_offset"], 1);
    let hit = read_local(&srv.url("/js"), json!({ "link_filter": "NEXT" }));
    let res = ok(&hit);
    assert_eq!((res["links"].as_array().map(Vec::len), &res["links_total"], &res["links_filtered"]), (Some(1), &json!(1), &json!(true)), "{res}");
    let miss = read_local(&srv.url("/js"), json!({ "link_filter": "nothing like it" }));
    assert_eq!((&ok(&miss)["links_total"], &ok(&miss)["links_unfiltered_total"]), (&json!(0), &json!(1)));
}

#[test]
fn text_is_cut_at_max_chars_and_reports_the_total() {
    let srv = Server::start();
    let r = read_local(&srv.url("/js"), json!({ "max_chars": 10 }));
    let res = ok(&r);
    assert_eq!(res["text"].as_str().unwrap().chars().count(), 10);
    assert_eq!(res["truncated"], true);
    assert!(res["total_chars"].as_u64().unwrap() > 10);
}

const COOKIE_MARKER: &str = "USER-SESSION-MARKER-5e0c";

#[test]
fn user_cookies_go_out_through_the_broker_and_never_enter_the_helper() {
    let srv = Server::start();
    let cookies = json!([
        { "name": "sid", "value": COOKIE_MARKER, "domain": "127.0.0.1", "path": "/", "secure": false, "httpOnly": true },
        { "name": "js", "value": "JS-VISIBLE-MARKER-77aa", "domain": "127.0.0.1", "path": "/", "secure": false, "httpOnly": false },
        { "name": "other", "value": "OTHER-SITE-MARKER", "domain": ".example.org", "path": "/", "secure": false, "httpOnly": false },
        { "name": "sub", "value": "SUB-MARKER", "domain": "evil127.0.0.1", "path": "/", "secure": false, "httpOnly": false }
    ]);
    let url = srv.url("/cookiepage");
    let mut setup = Setup::new().private().url(&url);
    setup.cookies = cookies;
    let (r, h) = read_once(setup, json!({ "url": url, "allow_private_network": true }));
    let res = ok(&r);
    assert_eq!(h.report().cookies_seeded, 2, "only this site's cookies are kept");
    // 서버는 사용자 쿠키를 받았다: 문서 요청과 페이지 스크립트의 fetch 모두. 서버가 심은 쿠키와 페이지가 만든 쿠키도 같이 간다
    let doc = srv.header_of("/cookiepage", "cookie").expect("cookie header on the document");
    assert!(doc.contains(&format!("sid={COOKIE_MARKER}")) && doc.contains("js=JS-VISIBLE-MARKER-77aa"), "{doc}");
    assert!(!doc.contains("OTHER-SITE") && !doc.contains("SUB-MARKER"), "{doc}");
    let js = srv.header_of("/plain?js", "cookie").expect("cookie header on the page's fetch");
    assert!(js.contains(&format!("sid={COOKIE_MARKER}")) && js.contains("planted=SET-MARKER-91d2") && js.contains("pagecookie=hello"), "{js}");
    // 헬퍼(페이지 스크립트)는 사용자 쿠키도, 서버가 심은 쿠키도 보지 못한다
    let text = res["text"].as_str().unwrap();
    assert!(text.contains("jar=[]") && text.contains("fetched"), "{text}");
    // 헬퍼가 받은 모든 바이트(표준 입력의 요청 + 중개자 통로)에 쿠키 값이 없다
    let got = h.everything_received();
    assert!(got.contains("cookiepage"), "the record must include the traffic");
    for secret in [COOKIE_MARKER, "JS-VISIBLE-MARKER-77aa", "SET-MARKER-91d2", "OTHER-SITE-MARKER"] {
        assert!(!got.contains(secret), "{secret} reached the helper");
        assert!(!r.to_string().contains(secret), "{secret} came back in the answer");
    }
}

#[test]
fn the_helper_refuses_a_request_that_carries_cookies() {
    // 쿠키는 이제 헬퍼에 실을 칸이 없다: 실수로 보내면 요청을 받지 않는다
    let (r, _) = read_once(Setup::new(), json!({ "url": "https://a.example.test/", "cookies": [{ "name": "a", "value": "b", "domain": "a.example.test" }] }));
    assert_eq!(error_kind(&r), "invalid", "{r}");
}

#[test]
fn server_cookies_are_not_kept_between_reads() {
    let srv = Server::start();
    ok(&read_local(&srv.url("/setcookie"), json!({})));
    ok(&read_local(&srv.url("/plain?second"), json!({})));
    assert!(srv.header_of("/plain?second", "cookie").is_none(), "cookies must not persist between reads");
}

#[test]
fn public_pages_cannot_reach_the_private_network_by_default() {
    let srv = Server::start();
    let (r, _) = read_once(Setup::new().url(&srv.url("/plain")), json!({ "url": srv.url("/plain") }));
    assert_eq!(error_kind(&r), "network", "{r}");
    assert_eq!(srv.hits("/plain"), 0, "the request must not even reach the server");
    // 헬퍼가 사설망을 허용한다고 우겨도(조작된 헬퍼) 중개자가 막는다
    let (r, h) = read_once(Setup::new().url(&srv.url("/plain")), json!({ "url": srv.url("/plain"), "allow_private_network": true }));
    assert_eq!(error_kind(&r), "network", "{r}");
    assert_eq!(srv.hits("/plain"), 0, "the broker must refuse what the helper allows");
    assert!(h.report().refused >= 1, "{:?}", h.report());
    // 사용자가 로컬 주소를 직접 열면 읽힌다
    ok(&read_local(&srv.url("/plain"), json!({})));
}

#[test]
fn non_html_responses_are_refused_with_a_reason() {
    let srv = Server::start();
    let r = read_local(&srv.url("/pdf"), json!({}));
    assert_eq!(error_kind(&r), "invalid");
    assert!(r["error"]["message"].as_str().unwrap().contains("application/pdf"));
}

#[test]
fn a_script_shell_is_flagged_through_hints() {
    let srv = Server::start();
    let r = read_local(&srv.url("/shell"), json!({}));
    let res = ok(&r);
    assert!(res["total_chars"].as_u64().unwrap() < 50);
    assert!(res["hints"]["noscript"].as_str().unwrap().contains("enable JavaScript"));
}

#[test]
fn a_runaway_script_is_killed_at_the_time_limit() {
    let srv = Server::start();
    let t = Instant::now();
    let r = read_local(&srv.url("/loop"), json!({ "timeout_ms": 1000, "settle_ms": 0 }));
    // 엔진이 스스로 끊어 오류로 답하거나, 한도를 넘겨 감시 스레드가 프로세스를 끝낸다: 어느 쪽이든 제때 끝나고 오류다
    assert_eq!(r["ok"], false, "{r}");
    assert!(t.elapsed() < Duration::from_secs(15), "took {:?}", t.elapsed());
    let kind = error_kind(&r);
    assert!(kind == "timeout" || kind == "network", "{kind}");
}

#[test]
fn the_hard_limits_kill_the_process_and_say_why() {
    let srv = Server::start();
    // 시간: 감시 스레드 단독으로 확인하려고 아주 작은 상한을 직접 걸 수는 없으니, 무한 루프 + 이동 제한 1초 + 여유 3초 안에 끝난다
    let r = read_local(&srv.url("/loop"), json!({ "timeout_ms": 1000, "settle_ms": 0 }));
    assert_eq!(r["ok"], false);
    // 메모리: 상한 200MB인 헬퍼에서 400MB짜리 배열을 만드는 페이지
    let mut m = Helper::start_with(&["--max-mb", "200"], Setup::new().private());
    let r = m.read(json!({ "url": srv.url("/mem"), "allow_private_network": true, "timeout_ms": 20000 }));
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(error_kind(&r), "memory", "{r}");
    assert_eq!(m.wait_exit(10), Some(137), "the helper must exit by itself");
}

#[test]
fn bad_requests_do_not_crash_the_helper() {
    let mut h = Helper::start(&[]);
    writeln!(h.stdin, "this is not json").unwrap();
    let mut line = String::new();
    h.out.read_line(&mut line).unwrap();
    assert!(line.contains("\"kind\":\"invalid\""), "{line}");
    let r = h.read(json!({ "url": 5 }));
    assert_eq!(error_kind(&r), "invalid");
    let r = h.call("ping", json!({}));
    assert_eq!(ok(&r)["pong"], true);
}

#[test]
fn hostile_metadata_cannot_blow_up_the_answer() {
    let srv = Server::start();
    let mut h = Helper::start_with(&[], Setup::new().private());
    // 요청 쪽 max_chars가 터무니없이 커도 응답은 상한 안이다
    let r = h.read(json!({ "url": srv.url("/hostile"), "allow_private_network": true, "snapshot": true, "max_chars": 100_000_000, "snapshot_max_chars": 100_000_000 }));
    let res = ok(&r);
    assert!(h.last_len < 4 * 1024 * 1024, "answer was {} bytes", h.last_len);
    assert!(res["title"].as_str().unwrap().chars().count() <= 300);
    let links = res["links"].as_array().unwrap();
    assert!(links.iter().any(|l| l["text"] == "normal link"), "{}", links.len());
    for l in links {
        assert!(l["text"].as_str().unwrap().chars().count() <= 200);
        assert!(l["href"].as_str().unwrap().chars().count() <= 2000);
    }
    assert!(links.iter().all(|l| l["text"] != "huge" && l["text"] != "x"), "links with oversized URLs must be dropped");
    assert!(res["snapshot"].as_str().unwrap().len() < 100_000);
    // 주소가 터무니없이 길면 요청을 받지 않는다
    let r = h.read(json!({ "url": format!("http://a.test/{}", "p".repeat(20_000)) }));
    assert_eq!(error_kind(&r), "invalid");
    assert!(h.last_len < 1_000);
}

// ---- 프록시 ----

/// 받은 요청을 기록하고 정해 둔 답을 주는 가짜 HTTP 프록시(127.0.0.1). 프록시로 오는 요청의 대상은 절대 주소다.
struct Proxy {
    port: u16,
    targets: Arc<Mutex<Vec<String>>>,
}

/// CONNECT가 오면 200을 주고 이 주소(시험용 TLS 서버)로 이어 준다.
static CONNECT_UPSTREAM: Mutex<Option<std::net::SocketAddr>> = Mutex::new(None);

impl Proxy {
    fn start() -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let targets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let t2 = targets.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let t = t2.clone();
                std::thread::spawn(move || proxy_handle(stream, t));
            }
        });
        Proxy { port, targets }
    }

    fn env(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn seen(&self) -> Vec<String> {
        self.targets.lock().unwrap().clone()
    }
}

fn proxy_handle(mut s: TcpStream, targets: Arc<Mutex<Vec<String>>>) {
    let mut reader = BufReader::new(s.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let is_connect = first.starts_with("CONNECT ");
    let target = first.split_whitespace().nth(1).unwrap_or("").to_string();
    loop {
        let mut l = String::new();
        if reader.read_line(&mut l).unwrap_or(0) == 0 || l.trim().is_empty() {
            break;
        }
    }
    if is_connect {
        targets.lock().unwrap().push(format!("CONNECT {target}"));
        let Some(up) = *CONNECT_UPSTREAM.lock().unwrap() else { return };
        let Ok(up) = TcpStream::connect(up) else { return };
        let _ = s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n");
        let (mut up_r, mut up_w) = (up.try_clone().unwrap(), up);
        let mut s_r = s.try_clone().unwrap();
        let t = std::thread::spawn(move || {
            let _ = std::io::copy(&mut s_r, &mut up_w);
        });
        let _ = std::io::copy(&mut up_r, &mut s);
        let _ = t.join();
        return;
    }
    targets.lock().unwrap().push(target.clone());
    let (status, extra, body): (&str, String, String) = match target.as_str() {
        t if t.ends_with("/redir-meta") => ("302 Found", "Location: http://169.254.169.254/latest/meta-data/\r\n".into(), String::new()),
        t if t.ends_with("/redir-dot") => ("302 Found", "Location: http://localhost./secret\r\n".into(), String::new()),
        t if t.ends_with("/redir-lan") => ("302 Found", "Location: http://10.0.0.5/admin\r\n".into(), String::new()),
        t if t.ends_with("/redir-name") => ("302 Found", "Location: http://intranet/admin\r\n".into(), String::new()),
        t if t.ends_with("/redir-public") => ("302 Found", "Location: http://93.184.216.34/ok\r\n".into(), String::new()),
        t if t.ends_with("/page") => (
            "200 OK",
            String::new(),
            "<!doctype html><title>Page</title><p id=o>start</p><img src=\"http://localhost./pic.png\"><script src=\"http://localhost./sub.js\"></script>\
             <script src=\"http://169.254.169.254/sub2.js\"></script>\
             <script>var o=document.getElementById('o');\
             function note(s){o.textContent+=' '+s;}\
             fetch('http://localhost./secret').then(function(){note('dot-fetch-ok');}).catch(function(){note('dot-fetch-blocked');});\
             fetch('http://169.254.169.254/latest/meta-data/').then(function(){note('meta-fetch-ok');}).catch(function(){note('meta-fetch-blocked');});\
             fetch('http://printer.local/x').then(function(){note('local-fetch-ok');}).catch(function(){note('local-fetch-blocked');});\
             fetch('http://93.184.216.34/data').then(function(r){return r.text();}).then(function(t){note('public-fetch-'+t);}).catch(function(){note('public-fetch-failed');});\
             var x=new XMLHttpRequest();x.open('GET','http://localhost./xhr');x.onloadend=function(){note(x.status===0?'xhr-blocked':'xhr-ended');};x.onload=function(){note('xhr-ok');};x.send();\
             </script>".into(),
        ),
        t if t.ends_with("/data") => ("200 OK", String::new(), "public-data".into()),
        _ => ("200 OK", String::new(), "<!doctype html><title>Through the proxy</title><p>This page came through the proxy and has enough text.</p>".into()),
    };
    let ctype = if body.starts_with("public-data") { "text/plain" } else { "text/html" };
    let resp = format!("HTTP/1.1 {status}\r\nContent-Type: {ctype}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len());
    let _ = s.write_all(resp.as_bytes());
}

const PUBLIC: &str = "http://93.184.216.34";

/// 중개자가 이 프록시를 거쳐 보낸다(에이전트에서는 환경의 프록시. 헬퍼는 프록시 설정도 받지 않는다).
fn proxy_setup(p: &Proxy) -> Setup {
    let mut s = Setup::new();
    s.proxy = ProxyChoice::Explicit(p.env());
    s
}

fn proxied_helper(p: &Proxy) -> Helper {
    Helper::start_with(&[], proxy_setup(p))
}

#[test]
fn a_public_host_goes_through_the_proxy() {
    let p = Proxy::start();
    let mut h = proxied_helper(&p);
    let r = h.read(json!({ "url": format!("{PUBLIC}/ok") }));
    assert!(ok(&r)["text"].as_str().unwrap().contains("came through the proxy"), "{r}");
    assert_eq!(p.seen(), vec![format!("{PUBLIC}/ok")]);
}

#[test]
fn with_a_proxy_private_and_special_hosts_are_refused_before_the_proxy_sees_them() {
    let p = Proxy::start();
    let mut h = proxied_helper(&p);
    for url in [
        "http://localhost./x",
        "http://LOCALHOST./x",
        "http://127.0.0.1:1/x",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]/x",
        "http://[fd00::1]/x",
        "http://10.1.2.3/x",
        "http://192.168.0.1/x",
        "http://100.100.100.200/x",
        "http://printer.local/x",
        "http://app.localhost/x",
        "http://metadata.google.internal/x",
        "http://intranet/x",
    ] {
        let r = h.read(json!({ "url": url }));
        assert_eq!(error_kind(&r), "network", "{url}: {r}");
    }
    assert!(p.seen().is_empty(), "the proxy must not have seen any of them: {:?}", p.seen());
}

#[test]
fn with_a_proxy_every_redirect_hop_is_checked() {
    for hop in ["redir-meta", "redir-dot", "redir-lan", "redir-name"] {
        let p = Proxy::start();
        let mut h = proxied_helper(&p);
        let r = h.read(json!({ "url": format!("{PUBLIC}/{hop}") }));
        assert_eq!(error_kind(&r), "network", "{hop}: {r}");
        assert_eq!(p.seen(), vec![format!("{PUBLIC}/{hop}")], "{hop}: only the first hop may reach the proxy");
    }
    // 대조군: 공개 주소로의 리다이렉트는 따라간다
    let p = Proxy::start();
    let mut h = proxied_helper(&p);
    let r = h.read(json!({ "url": format!("{PUBLIC}/redir-public") }));
    assert!(ok(&r)["text"].as_str().unwrap().contains("came through the proxy"), "{r}");
    assert_eq!(p.seen().len(), 2);
}

#[test]
fn with_a_proxy_page_initiated_requests_are_checked_too() {
    let p = Proxy::start();
    let mut h = proxied_helper(&p);
    let r = h.read(json!({ "url": format!("{PUBLIC}/page") }));
    let text = ok(&r)["text"].as_str().unwrap().to_string();
    // 막힌 것은 막혔다고 스스로 알리고, 공개 주소로 가는 fetch는 프록시를 거쳐 통한다
    for blocked in ["dot-fetch-blocked", "meta-fetch-blocked", "local-fetch-blocked", "xhr-blocked", "public-fetch-public-data"] {
        assert!(text.contains(blocked), "{blocked} missing: {text}");
    }
    for bad in ["dot-fetch-ok", "meta-fetch-ok", "local-fetch-ok", "xhr-ok"] {
        assert!(!text.contains(bad), "{bad}: {text}");
    }
    let seen = p.seen();
    for t in &seen {
        assert!(t.starts_with(PUBLIC), "the proxy saw a non-public target {t}: {seen:?}");
    }
    assert!(seen.iter().any(|t| t.ends_with("/data")), "{seen:?}");
}

#[test]
fn a_local_url_the_user_asked_for_still_works_through_a_proxy() {
    // allow_private_network는 사용자가 직접 연 로컬 주소에만 켜진다. 이때는 검사를 건너뛰고 프록시의 몫이다
    let p = Proxy::start();
    let mut h = Helper::start_with(&[], proxy_setup(&p).private());
    let r = h.read(json!({ "url": "http://localhost./x", "allow_private_network": true }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(p.seen(), vec!["http://localhost./x".to_string()]);
}

/// 시험용 TLS 서버(시험 CA가 서명한 인증서, 주소 93.184.216.34용). 받은 요청 한 줄에 본문 한 줄로 답한다.
fn start_tls_origin() -> std::net::SocketAddr {
    use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(include_bytes!("../../testdata/tls/ip.pem")).map(|c| c.unwrap()).collect();
    let key = PrivateKeyDer::from_pem_slice(include_bytes!("../../testdata/tls/ip.key")).unwrap();
    let cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let cfg = cfg.clone();
            std::thread::spawn(move || {
                let Ok(conn) = rustls::ServerConnection::new(cfg) else { return };
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                let mut buf = [0u8; 4096];
                if tls.read(&mut buf).unwrap_or(0) == 0 {
                    return;
                }
                let body = "<!doctype html><title>Secure</title><p>This page came through the tunnel over TLS and has enough text.</p>";
                let _ = write!(tls, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = tls.flush();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            });
        }
    });
    addr
}

#[test]
fn https_goes_through_a_connect_tunnel_to_the_validated_address_with_certificate_checks() {
    let origin = start_tls_origin();
    *CONNECT_UPSTREAM.lock().unwrap() = Some(origin);
    let p = Proxy::start();
    let mut setup = proxy_setup(&p);
    setup.extra_root_pem = include_bytes!("../../testdata/tls/ca.pem").to_vec();
    let mut h = Helper::start_with(&[], setup);
    let r = h.read(json!({ "url": "https://93.184.216.34/secure" }));
    assert!(ok(&r)["text"].as_str().unwrap().contains("came through the tunnel over TLS"), "{r}");
    assert_eq!(p.seen(), vec!["CONNECT 93.184.216.34:443".to_string()]);
    // 시험 CA를 모르는 중개자는 같은 서버를 믿지 않는다
    let mut h2 = proxied_helper(&p);
    let r2 = h2.read(json!({ "url": "https://93.184.216.34/secure" }));
    assert_eq!(error_kind(&r2), "network", "{r2}");
}
