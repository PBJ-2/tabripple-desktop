//! 적대적 네트워크 시험: 중개자가 있는 프로세스(에이전트)는 서버가 무엇을 보내든 살아남아야 하고, 끝난 요청이 소켓을 남기지 않아야 한다.
//! 프로세스가 죽는 경우(스택 넘침 등)를 시험하려고 위험한 부분은 하위 프로세스(이 시험 파일 자신)에서 돌린다.
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tabripple_light_broker::wire::{self, FetchReply, FetchRequest};
use tabripple_light_broker::{Broker, Config, LookupFn, ProxyChoice};
use tokio::io::AsyncWriteExt;
use url::Url;

fn lookup_table(table: &[(&str, &str)]) -> LookupFn {
    let t: Vec<(String, IpAddr)> = table.iter().map(|(h, ip)| (h.to_string(), ip.parse().unwrap())).collect();
    Arc::new(move |host: String, _port: u16| {
        let found = t.iter().find(|(h, _)| *h == host).map(|(_, ip)| vec![*ip]);
        Box::pin(async move { found.ok_or_else(|| format!("no such host {host}")) })
    })
}

/// 요청 하나를 중개자에 보내고 답을 받는다(가짜 헬퍼).
struct Fake {
    io: tokio::io::DuplexStream,
    next: u32,
}

impl Fake {
    fn start(cfg: Config) -> Fake {
        let broker = Broker::new(cfg).unwrap();
        let (mine, theirs) = tokio::io::duplex(8 * 1024 * 1024);
        let (r, w) = tokio::io::split(theirs);
        tokio::spawn(broker.serve(r, w));
        Fake { io: mine, next: 1 }
    }

    async fn get(&mut self, url: &str, timeout_ms: u64) -> FetchReply {
        let id = self.next;
        self.next += 1;
        let req = FetchRequest { v: wire::VERSION, id, method: "GET".into(), url: url.into(), headers: Vec::new(), credentials: false, timeout_ms, max_bytes: None };
        let head = serde_json::to_vec(&req).unwrap();
        self.io.write_all(&wire::encode_frame(&head, &[])).await.unwrap();
        let f = tokio::time::timeout(Duration::from_secs(20), wire::read_frame_async(&mut self.io, wire::MAX_REPLY_HEADER_BYTES, wire::MAX_REPLY_BODY_BYTES)).await.expect("the broker answered in time");
        let (h, _) = f.expect("a reply frame");
        serde_json::from_slice(&h).expect("reply schema")
    }
}

// ---- 1. 수천 겹 Content-Encoding ----

/// 응답마다 주어진 `Content-Encoding` 값을 단 작은 본문을 주는 서버.
fn encoding_server(values: Vec<String>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut n = 0;
        for mut s in l.incoming().flatten() {
            let value = values[n % values.len()].clone();
            n += 1;
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let body = b"not really compressed";
                let head = format!("HTTP/1.1 200 OK\r\nContent-Encoding: {value}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body);
            });
        }
    });
    port
}

/// 하위 프로세스에서만 돈다(`ENCODING_BOMB_CHILD`가 있을 때). 위험한 응답을 받고도 이 프로세스가 살아서 오류 답을 내야 한다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_survives_a_content_encoding_bomb() {
    if std::env::var_os("ENCODING_BOMB_CHILD").is_none() {
        return;
    }
    let port = encoding_server(vec!["deflate,".repeat(32768), "gzip,".repeat(3000), "gzip, br, deflate, gzip, br".into()]);
    let mut cfg = Config::new(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(), true, Vec::new());
    cfg.proxy = ProxyChoice::Direct;
    cfg.lookup = Some(lookup_table(&[]));
    let mut f = Fake::start(cfg);
    let url = format!("http://127.0.0.1:{port}/");
    // 머리 전체가 상한(128 KiB)을 넘는다
    let rep = f.get(&url, 10_000).await;
    assert_eq!(rep.status, 0, "{rep:?}");
    // 머리는 작지만 수천 겹이다
    let rep = f.get(&url, 10_000).await;
    assert_eq!(rep.status, 0, "{rep:?}");
    assert!(rep.error.as_deref().unwrap_or("").contains("too many content-encodings"), "{rep:?}");
    // 다섯 겹도 거절한다
    let rep = f.get(&url, 10_000).await;
    assert_eq!(rep.status, 0, "{rep:?}");
    assert!(rep.error.as_deref().unwrap_or("").contains("too many content-encodings"), "{rep:?}");
    println!("PARENT-SURVIVED");
}

#[test]
fn a_content_encoding_bomb_cannot_take_the_process_down() {
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .args(["child_survives_a_content_encoding_bomb", "--exact", "--nocapture", "--test-threads=1"])
        .env("ENCODING_BOMB_CHILD", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "the process died or failed ({:?}): {}\n{}", out.status, stdout, stderr.chars().take(2000).collect::<String>());
    assert!(stdout.contains("PARENT-SURVIVED"), "the child did not finish: {stdout}\n{stderr}");
}

// ---- 2. 시간 초과한 요청이 연결 시도를 남기지 않는다 ----

/// `CONNECT`를 받아 주고(200) 그 뒤로는 말이 없는 프록시. 지금 열려 있는 소켓 수를 센다.
fn silent_proxy() -> (u16, Arc<AtomicUsize>, Arc<Mutex<usize>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let open = Arc::new(AtomicUsize::new(0));
    let accepted = Arc::new(Mutex::new(0usize));
    let (o2, a2) = (open.clone(), accepted.clone());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (open, accepted) = (o2.clone(), a2.clone());
            open.fetch_add(1, Ordering::SeqCst);
            *accepted.lock().unwrap() += 1;
            std::thread::spawn(move || {
                hold_silently(s);
                open.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    (port, open, accepted)
}

/// CONNECT 머리를 읽고 200을 주고, 상대가 끊을 때까지 아무것도 보내지 않고 읽기만 한다.
fn hold_silently(mut s: TcpStream) {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).unwrap_or(0) == 0 {
            return;
        }
        head.push(b[0]);
    }
    let _ = s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n");
    let mut sink = [0u8; 4096];
    while s.read(&mut sink).unwrap_or(0) > 0 {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_out_requests_do_not_leave_connection_attempts_running() {
    let (port, open, accepted) = silent_proxy();
    let mut cfg = Config::new(Url::parse("https://example.com/").unwrap(), false, Vec::new());
    cfg.proxy = ProxyChoice::Explicit(format!("http://127.0.0.1:{port}"));
    cfg.lookup = Some(lookup_table(&[("example.com", "93.184.216.34")]));
    let mut f = Fake::start(cfg);
    for i in 0..24 {
        let rep = f.get(&format!("https://example.com/p{i}"), 150).await;
        assert_eq!(rep.status, 0, "{rep:?}");
        assert!(rep.error.as_deref().unwrap_or("").contains("timed out"), "{rep:?}");
    }
    assert!(*accepted.lock().unwrap() >= 20, "the requests really dialed through the proxy ({})", accepted.lock().unwrap());
    // 요청이 모두 끝났다: 상한(동시 요청 수 8)은 물론, 곧 0이어야 한다
    let mut left = usize::MAX;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        left = open.load(Ordering::SeqCst);
        if left == 0 {
            break;
        }
    }
    assert!(left <= 8, "{left} sockets are still open after 24 timed-out requests");
    assert_eq!(left, 0, "abandoned connection attempts must be cancelled");
}
