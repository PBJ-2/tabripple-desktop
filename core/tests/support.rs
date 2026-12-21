//! 테스트 도우미: 헤드리스 Chrome for Testing 실행, 로컬 fixture 서버, 프로세스 트리 메모리 측정.
#![allow(dead_code)]
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;

pub const CHROME: &str = "/Applications/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing";

pub fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("trcore-{tag}-{}-{}", std::process::id(), tabripple_core::util::new_id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// 시험은 탭을 일부러 숨겨 두고 다룬다. 맥에서는 숨은 탭의 렌더러가 낮은 우선순위로 내려가 CPU가 바쁠 때(다른 Chrome이 여럿 도는 중 등)
/// 몇 초씩 응답하지 않아서(예약한 `alert`가 늦게 뜨고, 호출이 4초 한도를 넘긴다) 시험이 가끔 깨졌다. 숨은 탭도 같은 우선순위로 돌려 이를 막는다.
const BACKGROUND_FLAGS: [&str; 2] = ["--disable-renderer-backgrounding", "--disable-background-timer-throttling"];

/// 맥의 스크롤 막대 모양은 시스템 설정("스크롤 막대 보기: 자동")에서 연결된 포인팅 장치를 따른다: 마우스가 붙어 있으면 늘 보이는 15px 막대가 자리를 차지해
/// 같은 시험이 장치에 따라 다르게 끝났다. 시험 Chrome에는 모양을 정해 준다(코코아 인자 영역 `-AppleShowScrollBars`): 기본은 겹치는 막대(`WhenScrolling`, 지금까지의
/// 기대값이 이 모양에서 만들어졌다), `TR_SCROLLBARS=classic`이면 늘 보이는 막대(`Always`)로 같은 시험을 돌린다.
/// 값은 따로 떨어진 인자라 크롬에는 열 주소로 보이고(헤드리스는 주소를 하나만 받아 `about:blank`를 함께 줄 수 없다), 시작 탭은 그 주소로 열린다. 그래서 띄운 뒤
/// 시작 탭을 빈 탭(`about:blank`)으로 바꿔 둔다(`blank_start_tab`). 한 토큰으로 주는 꼴(`-AppleShowScrollBars=Always` 등)은 코코아가 읽지 않는다(실측).
fn scrollbar_args() -> [&'static str; 2] {
    match std::env::var("TR_SCROLLBARS").as_deref() {
        Ok("classic") => ["-AppleShowScrollBars", "Always"],
        _ => ["-AppleShowScrollBars", "WhenScrolling"],
    }
}

/// 디버깅 포트의 HTTP 끝점에 요청하고 본문을 돌려준다.
fn devtools_http(port: &str, method: &str, path: &str) -> String {
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).expect("devtools http");
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    let mut r = BufReader::new(s);
    let (mut line, mut len) = (String::new(), 0usize);
    while r.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
        line.clear();
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

/// 스크롤 막대 인자가 연 시작 탭(`scrollbar_args`)을 그 자리에서 빈 탭(`about:blank`)으로 보내고 이동 기록을 지운다: 예전처럼 기록이 `about:blank` 하나인 첫 창의 탭이 된다.
/// 새 탭을 열어 바꾸면 안 된다: DevTools가 연 탭은 기본 프로필에 들어가 `--incognito`의 시작 탭(시크릿 프로필)과 문맥이 다르고,
/// 시크릿 프로필의 문맥 id로는 탭을 만들 수 없다(`Failed to find browser context`. 실측).
/// 스크롤 막대 값의 주소(`http://whenscrolling/`)로 열린 탭만 고른다: `--app` 창은 남는 인자로 탭을 열지 않으므로(실측) 첫 http 페이지가 앱 창일 수 있고, 그 창은 그대로 둔다.
fn blank_start_tab(port: &str) {
    use tokio_tungstenite::tungstenite::{Message, connect};
    let stray = format!("http://{}/", scrollbar_args()[1].to_ascii_lowercase());
    let pages = (0..100)
        .find_map(|_| {
            let list: serde_json::Value = serde_json::from_str(&devtools_http(port, "GET", "/json/list")).unwrap_or_default();
            let pages: Vec<serde_json::Value> = list.as_array().into_iter().flatten().filter(|t| t["type"] == "page").cloned().collect();
            if pages.iter().any(|t| t["url"].as_str().is_some_and(|u| u.starts_with("http"))) {
                return Some(pages);
            }
            thread::sleep(std::time::Duration::from_millis(50));
            None
        })
        .expect("start tab");
    let Some(ws) = pages.iter().find(|t| t["url"] == stray.as_str()).map(|t| t["webSocketDebuggerUrl"].as_str().unwrap().to_string()) else {
        return;
    };
    let (mut sock, _) = connect(ws).expect("start tab devtools");
    let mut call = |id: u64, method: &str, params: serde_json::Value| {
        sock.send(Message::text(serde_json::json!({ "id": id, "method": method, "params": params }).to_string())).unwrap();
        loop {
            let v: serde_json::Value = serde_json::from_str(sock.read().unwrap().to_text().unwrap_or("")).unwrap_or_default();
            if v["id"] == id {
                return v;
            }
        }
    };
    call(1, "Page.navigate", serde_json::json!({ "url": "about:blank" }));
    // 문서를 바꾸는 동안은 기록을 읽지 못한다(`Not attached to an active page`)
    let id = (2..200)
        .find(|&i| {
            let h = &call(i, "Page.getNavigationHistory", serde_json::json!({}))["result"];
            let done = h["entries"][h["currentIndex"].as_u64().unwrap_or(0) as usize]["url"] == "about:blank";
            if !done {
                thread::sleep(std::time::Duration::from_millis(50));
            }
            done
        })
        .expect("start tab did not go to about:blank");
    let r = call(id + 1, "Page.resetNavigationHistory", serde_json::json!({}));
    assert!(r["error"].is_null(), "resetNavigationHistory: {r}");
}

/// 창 없는(--headless=new) Chrome. 지워질 때 프로세스와 임시 프로필을 정리한다.
pub struct Chrome {
    child: Child,
    pub ws_url: String,
    pub pid: u32,
    profile: PathBuf,
}

impl Chrome {
    pub fn launch(extra: &[&str]) -> Chrome {
        let profile = temp_dir("profile");
        let mut child = Command::new(CHROME)
            .args(["--headless=new", "--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check", "--window-size=1280,800", "--mute-audio"])
            .args(BACKGROUND_FLAGS)
            .arg(format!("--user-data-dir={}", profile.display()))
            .args(extra)
            .args(scrollbar_args())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("launch chrome");
        let pid = child.id();
        let mut err = BufReader::new(child.stderr.take().unwrap());
        let mut ws_url = String::new();
        let mut line = String::new();
        while err.read_line(&mut line).unwrap_or(0) > 0 {
            if let Some(i) = line.find("ws://") {
                ws_url = line[i..].trim().to_string();
                break;
            }
            line.clear();
        }
        assert!(!ws_url.is_empty(), "no DevTools url");
        // 표준 오류 파이프가 막히지 않게 계속 비운다
        thread::spawn(move || {
            let mut sink = Vec::new();
            let _ = err.read_to_end(&mut sink);
        });
        let port = ws_url.trim_start_matches("ws://").split(['/', ':']).nth(1).expect("devtools port").to_string();
        blank_start_tab(&port);
        Chrome { child, ws_url, pid, profile }
    }
}

impl Chrome {
    /// 이 Chrome의 프로필 폴더(`--user-data-dir`). 시험이 크로미움이 쓴 파일(닫은 탭 목록 등)을 읽는다.
    pub fn profile(&self) -> &Path {
        &self.profile
    }

    /// `--remote-debugging-pipe`로 띄우고 파이프 전송로를 돌려준다(Chrome은 fd 3에서 읽고 fd 4로 쓴다).
    pub fn launch_pipe(extra: &[&str]) -> (Chrome, tabripple_core::transport::Link) {
        use std::os::fd::{FromRawFd, RawFd};
        use std::os::unix::process::CommandExt;
        let profile = temp_dir("profile");
        let mut to_chrome = [0 as RawFd; 2];
        let mut from_chrome = [0 as RawFd; 2];
        unsafe {
            assert_eq!(libc::pipe(to_chrome.as_mut_ptr()), 0);
            assert_eq!(libc::pipe(from_chrome.as_mut_ptr()), 0);
        }
        let (child_in, child_out) = (to_chrome[0], from_chrome[1]);
        let mut cmd = Command::new(CHROME);
        // 디버깅 포트는 시작 탭을 비우는 데만 쓴다(`blank_start_tab`)
        cmd.args(["--headless=new", "--remote-debugging-pipe", "--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check", "--window-size=1280,800", "--mute-audio"])
            .args(BACKGROUND_FLAGS)
            .arg(format!("--user-data-dir={}", profile.display()))
            .args(extra)
            .args(scrollbar_args())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(child_in, 3) < 0 || libc::dup2(child_out, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().expect("launch chrome");
        let pid = child.id();
        let (reader, writer) = unsafe {
            libc::close(child_in);
            libc::close(child_out);
            (std::fs::File::from_raw_fd(from_chrome[0]), std::fs::File::from_raw_fd(to_chrome[1]))
        };
        let port = (0..200)
            .find_map(|_| {
                let p = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok().and_then(|s| s.split_once('\n').map(|(p, _)| p.to_string()));
                if p.is_none() {
                    thread::sleep(std::time::Duration::from_millis(50));
                }
                p
            })
            .expect("DevToolsActivePort");
        blank_start_tab(&port);
        (Chrome { child, ws_url: String::new(), pid, profile }, tabripple_core::transport::pipe_link(reader, writer))
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// 127.0.0.1(과 `localhost`)에서 fixture 폴더와 몇 가지 생성 페이지를 내주는 작은 HTTP 서버.
pub struct Fixtures {
    pub port: u16,
}

fn fill_port(b: Vec<u8>, port: u16) -> Vec<u8> {
    match String::from_utf8(b) {
        Ok(s) => s.replace("__PORT__", &port.to_string()).into_bytes(),
        Err(e) => e.into_bytes(),
    }
}

impl Fixtures {
    pub fn start(dir: &Path) -> Fixtures {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let dir = Arc::new(dir.to_path_buf());
        thread::spawn(move || {
            for s in l.incoming().flatten() {
                let dir = dir.clone();
                thread::spawn(move || serve(s, &dir, port));
            }
        });
        Fixtures { port }
    }
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}/{path}", self.port)
    }
    /// 다른 사이트로 취급되는 주소(교차 사이트 iframe 시험).
    pub fn alt_url(&self, path: &str) -> String {
        format!("http://localhost:{}/{path}", self.port)
    }
}

/// 주소 조회 문자열의 `key=값`(퍼센트 인코딩을 푼다).
fn query_get(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|x| u8::from_str_radix(x, 16).ok());
                match h {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 10초짜리 무음 WAV(8kHz, 8비트, 모노). `<video>` 재생 위치 시험용(오디오만 있는 미디어도 `<video>`가 재생한다).
fn tone_wav() -> Vec<u8> {
    let n: u32 = 8000 * 10;
    let mut w = Vec::with_capacity(44 + n as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + n).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // 모노
    w.extend_from_slice(&8000u32.to_le_bytes());
    w.extend_from_slice(&8000u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&8u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&n.to_le_bytes());
    w.resize(44 + n as usize, 128);
    w
}

/// 경로별로 받은 요청 수.
static HITS: std::sync::Mutex<std::collections::BTreeMap<String, usize>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// 받은 요청 하나의 주소와 머리 몇 가지(링크 눌림이 크롬과 같은 모습으로 사이트에 닿는지 보는 시험이 쓴다).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Req {
    pub path: String,
    pub query: String,
    pub referer: Option<String>,
    /// `Sec-Fetch-Site`
    pub site: Option<String>,
    /// `Sec-Fetch-User`
    pub user: Option<String>,
}

/// 받은 요청 차례대로.
static REQS: std::sync::Mutex<Vec<Req>> = std::sync::Mutex::new(Vec::new());

/// 이 경로로 받은 요청들(받은 차례).
pub fn requests(path: &str) -> Vec<Req> {
    REQS.lock().unwrap().iter().filter(|r| r.path == path).cloned().collect()
}

/// 지금까지 받은 요청 수(모든 경로). `requests_since`의 기준점.
pub fn request_count() -> usize {
    REQS.lock().unwrap().len()
}

/// 기준점 `n` 뒤에 받은 요청들(받은 차례).
pub fn requests_since(n: usize) -> Vec<Req> {
    REQS.lock().unwrap().iter().skip(n).cloned().collect()
}

/// 짧은 응답 하나.
fn simple(s: &mut TcpStream, status: u16, ctype: &str, body: &[u8]) {
    let head = format!("HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n", body.len());
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

/// 경로별로 받은 요청 수(`__hits`와 같다).
pub fn hits(path: &str) -> usize {
    HITS.lock().unwrap().get(path).copied().unwrap_or(0)
}

/// 이 서버가 받은 요청 수의 합(`POST <경로>` 따로 센 항목은 빼서 요청이 두 번 세어지지 않게 한다). 바깥 사이트로 요청이 나갔는지 보는 시험이 앞뒤를 견준다.
pub fn total_hits() -> usize {
    HITS.lock().unwrap().iter().filter(|(k, _)| !k.starts_with("POST ") && k.as_str() != "__hits").map(|(_, n)| *n).sum()
}

/// 파일 확장자로 정하는 응답 종류. 스타일시트는 `text/css`가 아니면 크롬이 받아 주지 않는다.
fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "woff2" => "font/woff2",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// 요청 하나를 받아 답한다. 기본 응답은 `Cache-Control: no-cache`(저장해도 되는 문서)이고, 다음은 시험용 길이다:
/// - 조회 문자열에 `nostore`가 있으면 `Cache-Control: private, no-store`
/// - `redirect?to=<경로>`: 302로 그 경로에 보낸다(`nostore`가 있으면 리다이렉트 응답만 no-store)
/// - `post-result`: 받은 메서드와 본문을 보여 주는 결과 화면(POST 양식의 목적지), `prg`: POST를 받아 303으로 GET 결과 화면에 보낸다
/// - `tone.wav`: 생성한 WAV(Range 요청을 받는다)
fn serve(mut s: TcpStream, dir: &Path, port: u16) {
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut first = String::new();
    if r.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").trim_start_matches('/').to_string();
    let (path, query) = target.split_once('?').map(|(p, q)| (p.to_string(), q.to_string())).unwrap_or((target.clone(), String::new()));
    let (mut length, mut range) = (0usize, None::<(usize, Option<usize>)>);
    let mut seen = Req { path: path.clone(), query: query.clone(), ..Req::default() };
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        let lower = h.to_ascii_lowercase();
        // 링크 눌림이 사이트에 어떻게 닿았는지 보는 머리(값은 대소문자를 그대로 둔다)
        let value = || h.split_once(':').map(|(_, v)| v.trim().to_string());
        if lower.starts_with("referer:") {
            seen.referer = value();
        } else if lower.starts_with("sec-fetch-site:") {
            seen.site = value();
        } else if lower.starts_with("sec-fetch-user:") {
            seen.user = value();
        }
        if let Some(v) = lower.strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
        if let Some(v) = lower.strip_prefix("range:").and_then(|v| v.trim().strip_prefix("bytes=").map(String::from)) {
            if let Some((a, b)) = v.split_once('-') {
                range = a.trim().parse().ok().map(|a| (a, b.trim().parse().ok()));
            }
        }
    }
    // 본문을 다 읽어야 연결을 닫을 때 크롬이 응답을 버리지 않는다
    let mut body_in = vec![0u8; length];
    let _ = r.read_exact(&mut body_in);
    let no_store = query.split('&').any(|kv| kv == "nostore" || kv.starts_with("nostore="));
    // 경로별 요청 수(`__hits?p=<경로>`로 읽는다): 다시 전송이 일어나지 않았는지 보는 시험이 쓴다
    if path == "__hits" {
        let n = HITS.lock().unwrap().get(&query_get(&query, "p").unwrap_or_default()).copied().unwrap_or(0);
        simple(&mut s, 200, "text/plain", n.to_string().as_bytes());
        return;
    }
    *HITS.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
    REQS.lock().unwrap().push(seen);
    // 링크 눌림 시험의 목적지: 받은 머리는 위에서 적었고, 그 페이지가 연 쪽(`window.opener`)을 가졌는지를 `ref-beacon?c=…&o=0|1`로 알린다
    if path == "ref-target" {
        // `slow=<ms>`: 그만큼 늦게 답한다(목적지가 오기 전에 무엇이 보이는지 보는 시험)
        if let Some(ms) = query_get(&query, "slow").and_then(|v| v.parse::<u64>().ok()) {
            thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
        }
        let c = query_get(&query, "c").unwrap_or_default().replace(|ch: char| !ch.is_ascii_alphanumeric(), "");
        // `tall=1`: 스크롤할 수 있는 긴 목적지(덮개 위의 스크롤이 목적지에 더해지지 않는지 보는 시험)
        let tall = if query_get(&query, "tall").is_some() { "<div style=\"height:6000px\"></div>" } else { "" };
        let html = format!(
            "<!doctype html><meta charset=utf-8><title>ref {c}</title><body>target {c}{tall}<script>fetch('/ref-beacon?c={c}&o=' + (window.opener ? 1 : 0))</script>"
        );
        simple(&mut s, 200, "text/html; charset=utf-8", html.as_bytes());
        return;
    }
    if path == "ref-beacon" {
        // `slow=<ms>`: 그만큼 늦게 204로 답한다(이 탭을 옮기지 않는, 오래 걸리는 이동)
        if let Some(ms) = query_get(&query, "slow").and_then(|v| v.parse::<u64>().ok()) {
            thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
        }
        simple(&mut s, 204, "text/plain", b"");
        return;
    }
    // POST는 `POST <경로>`로도 센다: 양식이 다시 전송되지 않았는지 보는 시험이 쓴다
    if method == "POST" {
        *HITS.lock().unwrap().entry(format!("POST {path}")).or_insert(0) += 1;
    }
    // 양식 전송 결과를 GET으로 열면 `ms`(기본 3000) 뒤에 답하는 길
    if path == "post-slow" && method != "POST" {
        thread::sleep(std::time::Duration::from_millis(query_get(&query, "ms").and_then(|v| v.parse().ok()).unwrap_or(3000)));
    }
    // 전송 시험용 길: 큰 본문을 받은 뒤 한참 있다 답한다 / 끝내 답하지 않는다 / 천천히 흘려 보낸다 / 천천히 내려받는 첨부
    match path.as_str() {
        "slow-sink" => {
            thread::sleep(std::time::Duration::from_millis(query_get(&query, "ms").and_then(|v| v.parse().ok()).unwrap_or(4000)));
            simple(&mut s, 200, "text/plain", b"saved");
            return;
        }
        "hang" => {
            thread::sleep(std::time::Duration::from_secs(90));
            simple(&mut s, 200, "text/plain", b"late");
            return;
        }
        "stream.bin" | "slow.bin" => {
            let attach = path == "slow.bin";
            let (chunks, size, pause) = (16usize, 32 * 1024usize, 250u64);
            let head = if attach {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"slow.bin\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    chunks * size
                )
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_string()
            };
            let _ = s.write_all(head.as_bytes());
            for _ in 0..chunks {
                let block = vec![7u8; size];
                let ok = if attach { s.write_all(&block).is_ok() } else { s.write_all(format!("{:x}\r\n", size).as_bytes()).is_ok() && s.write_all(&block).is_ok() && s.write_all(b"\r\n").is_ok() };
                if !ok {
                    return;
                }
                let _ = s.flush();
                thread::sleep(std::time::Duration::from_millis(pause));
            }
            if !attach {
                let _ = s.write_all(b"0\r\n\r\n");
            }
            return;
        }
        _ => {}
    }
    // `slow/<파일>?ms=N`: 파일의 `<!--split-->` 앞까지를 먼저 보내고 나머지는 N ms 뒤에 보낸다(본문이 늦게 오는 실제 사이트처럼, 되살림 덮개가 올라가 있는 동안을 늘린다).
    // `wait=M`: 답하기 전에 M ms 기다린다(이동이 커밋되기 전, 덮개 스크립트를 걸고 복사본이 아직 보이는 동안을 늘린다)
    if let Some(file) = path.strip_prefix("slow/").filter(|f| !f.contains("..")) {
        if let Some(ms) = query_get(&query, "wait").and_then(|v| v.parse().ok()) {
            thread::sleep(std::time::Duration::from_millis(ms));
        }
        if let Ok(raw) = std::fs::read(dir.join(file)) {
            let b = fill_port(raw, port);
            let cut = b.windows(12).position(|w| w == b"<!--split-->").unwrap_or(b.len());
            let head = format!("HTTP/1.1 200 X\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n", b.len());
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&b[..cut]);
            let _ = s.flush();
            thread::sleep(std::time::Duration::from_millis(query_get(&query, "ms").and_then(|v| v.parse().ok()).unwrap_or(1500)));
            let _ = s.write_all(&b[cut..]);
            return;
        }
    }
    let mut extra = String::new();
    let (mut status, ctype, body) = if let Some(n) = path.strip_prefix("heavy/") {
        (200, "text/html; charset=utf-8", heavy_page(n).into_bytes())
    } else if path == "redirect" {
        extra = format!("Location: /{}\r\n", query_get(&query, "to").unwrap_or_default());
        (302, "text/plain", Vec::new())
    } else if path == "prg" {
        extra = "Location: /plain.html?prg\r\n".into();
        (303, "text/plain", Vec::new())
    } else if path == "post-gone" && method != "POST" {
        // 양식 전송의 결과 주소를 GET으로 열면 오류 응답이다
        (500, "text/html; charset=utf-8", b"<!doctype html><meta charset=utf-8><title>gone</title><h1 id=m>server error</h1>".to_vec())
    } else if path == "post-only" && method != "POST" {
        // POST만 받는 결과 주소(Spring·Tomcat): GET이면 405와 오류 문서
        extra = "Allow: POST\r\n".into();
        (405, "text/html;charset=utf-8", b"<!doctype html><html lang=en><head><title>HTTP Status 405 \xe2\x80\x93 Method Not Allowed</title></head><body><h1>HTTP Status 405 \xe2\x80\x93 Method Not Allowed</h1><p><b>Message</b> Request method 'GET' not supported</p></body></html>".to_vec())
    } else if path == "post-only" {
        // 결과 화면의 옆 메뉴: 다른 화면으로 가는 평범한 링크들(같은 탭, 새 탭)
        let html = "<!doctype html><meta charset=utf-8><title>post only</title><body style=\"margin:0\"><nav style=\"font-size:24px\">\
<p><a href=\"/ref-target?c=pnav\">menu one</a></p><p><a href=\"/ref-target?c=pnav2\">menu two</a></p><p><a href=\"/ref-target?c=pnew\" target=_blank>menu new</a></p>\
<p style=\"width:1px\"><a href=\"/ref-target?c=pwrap\" aria-selected=\"true\">menu wrapped</a></p></nav><h1 id=m>detail</h1>";
        (200, "text/html; charset=utf-8", html.as_bytes().to_vec())
    } else if path == "post-result" || path == "post-gone" || path == "post-slow" {
        let sent = String::from_utf8_lossy(&body_in).into_owned();
        let html = format!(
            "<!doctype html><meta charset=utf-8><title>post result</title><body style=\"margin:0\"><h1 id=m>method {method} body [{sent}]</h1>\
<p><a id=away href=\"/plain.html?away\" style=\"font-size:30px\">go away</a></p>"
        );
        (200, "text/html; charset=utf-8", html.into_bytes())
    } else if path == "tone.wav" {
        (200, "audio/wav", tone_wav())
    } else if let Some(file) = path.strip_prefix("once/").filter(|f| !f.contains("..")) {
        // `once/<파일>`: 주소(질의 포함)마다 첫 요청에만 그 파일을 주고 그 뒤로는 204: 되살렸는데 이동이 일어나지 않는 경우(그 파일의 모양으로)
        static SEEN_FILES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let key = format!("{file}?{query}");
        let mut seen = SEEN_FILES.lock().unwrap();
        if seen.contains(&key) {
            (204, "text/plain", Vec::new())
        } else {
            seen.push(key);
            match std::fs::read(dir.join(file)) {
                Ok(b) => (200, content_type(file), fill_port(b, port)),
                Err(_) => (404, "text/plain", b"not found".to_vec()),
            }
        }
    } else if let Some(file) = path.strip_prefix("moved/").filter(|f| !f.contains("..")) {
        // `moved/<파일>`: 주소(질의 포함)마다 첫 요청에만 그 파일을 주고 그 뒤로는 302로 `/blank.html?moved`에 보낸다: 되살렸더니 다른 곳(로그인·정식 주소)으로 간 경우
        static MOVED_FILES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let key = format!("{file}?{query}");
        let mut seen = MOVED_FILES.lock().unwrap();
        if seen.contains(&key) {
            extra = "Location: /blank.html?moved\r\n".into();
            (302, "text/plain", Vec::new())
        } else {
            seen.push(key);
            match std::fs::read(dir.join(file)) {
                Ok(b) => (200, content_type(file), fill_port(b, port)),
                Err(_) => (404, "text/plain", b"not found".to_vec()),
            }
        }
    } else if path == "once" {
        // 첫 요청에만 페이지를 주고 그 뒤로는 204(내용 없음): 되살렸는데 이동이 일어나지 않는 경우
        static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let mut seen = SEEN.lock().unwrap();
        if seen.contains(&query) {
            (204, "text/plain", Vec::new())
        } else {
            seen.push(query.clone());
            let html = "<!doctype html><meta charset=utf-8><title>once</title><body style=\"margin:0\"><h1>served once</h1><div style=\"height:3000px\"></div>";
            (200, "text/html; charset=utf-8", html.as_bytes().to_vec())
        }
    } else if path.contains("..") {
        (404, "text/plain", b"no".to_vec())
    } else {
        match std::fs::read(dir.join(&path)) {
            Ok(b) => (200, content_type(&path), fill_port(b, port)),
            Err(_) => (404, "text/plain", b"not found".to_vec()),
        }
    };
    let mut body = body;
    if path == "tone.wav" {
        extra.push_str("Accept-Ranges: bytes\r\n");
        if let Some((a, b)) = range {
            let total = body.len();
            let end = b.unwrap_or(total - 1).min(total - 1);
            if a <= end {
                extra.push_str(&format!("Content-Range: bytes {a}-{end}/{total}\r\n"));
                body = body[a..=end].to_vec();
                status = 206;
            }
        }
    }
    let cache = if no_store { "private, no-store" } else { "no-cache" };
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(&body);
}

/// 메모리를 꽤 쓰는 생성 페이지: 큰 DOM + 캔버스 + 많은 스타일 요소. 번호마다 내용이 다르다.
fn heavy_page(n: &str) -> String {
    let k: usize = n.parse().unwrap_or(0);
    let mut rows = String::new();
    for i in 0..4000 {
        rows.push_str(&format!(
            "<div class=r style=\"background:hsl({},60%,{}%)\"><b>heavy {k} row {i}</b> lorem ipsum dolor sit amet <a href=\"/plain.html?{i}\">link {i}</a></div>",
            (i * 7 + k * 40) % 360, 70 + (i % 20)
        ));
    }
    format!(
        "<!doctype html><meta charset=utf-8><title>heavy {k}</title><style>.r{{padding:6px;box-shadow:0 1px 3px #0003;margin:2px;border-radius:4px}}</style>\
<canvas id=c width=3000 height=2000 style=\"width:600px\"></canvas><div>{rows}</div>\
<script>const c=document.getElementById('c').getContext('2d');for(let i=0;i<400;i++){{c.fillStyle='hsl('+(i*9+{k}*30)%360+',70%,60%)';c.fillRect(i*7%3000,i*13%2000,300,200)}}\
window.big=new Array(300000).fill(0).map((_, i) => 'x' + i + '-{k}')</script>"
    )
}

fn ps_table() -> Vec<(u32, u32, String)> {
    let out = Command::new("ps").args(["-axo", "pid=,ppid=,command="]).output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, rest) = l.split_once(' ')?;
            let (ppid, cmd) = rest.trim_start().split_once(' ')?;
            Some((pid.parse().ok()?, ppid.parse().ok()?, cmd.to_string()))
        })
        .collect()
}

pub struct Mem {
    pub mb: u64,
    pub procs: usize,
    pub renderers: usize,
}

/// 루트 pid 아래 렌더러 프로세스마다 phys_footprint(MB).
pub fn renderer_mbs(root: u32) -> std::collections::HashMap<u32, u64> {
    let t = ps_table();
    let mut pids = vec![root];
    let mut i = 0;
    while i < pids.len() {
        let p = pids[i];
        pids.extend(t.iter().filter(|(_, pp, _)| *pp == p).map(|(c, _, _)| *c));
        i += 1;
    }
    let mut out = std::collections::HashMap::new();
    for (p, _, c) in t.iter().filter(|(p, _, c)| pids.contains(p) && c.contains("--type=renderer")) {
        let _ = c;
        let Ok(o) = Command::new("footprint").args(["-f", "bytes", "--noCategories", "-p", &p.to_string()]).output() else { continue };
        if let Some(v) = String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.trim().strip_prefix("phys_footprint:").map(String::from)) {
            out.insert(*p, v.split_whitespace().next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0) / 1_048_576);
        }
    }
    out
}

/// 루트 pid 아래 모든 프로세스의 phys_footprint 합계(MB)와 렌더러 수.
pub fn memory(root: u32) -> Mem {
    let t = ps_table();
    let mut pids = vec![root];
    let mut i = 0;
    while i < pids.len() {
        let p = pids[i];
        pids.extend(t.iter().filter(|(_, pp, _)| *pp == p).map(|(c, _, _)| *c));
        i += 1;
    }
    let renderers = t.iter().filter(|(p, _, c)| pids.contains(p) && c.contains("--type=renderer")).count();
    let mut total = 0u64;
    for p in &pids {
        let o = Command::new("footprint").args(["-f", "bytes", "--noCategories", "-p", &p.to_string()]).output();
        if let Ok(o) = o {
            for l in String::from_utf8_lossy(&o.stdout).lines() {
                if let Some(v) = l.trim().strip_prefix("phys_footprint:") {
                    total += v.trim().split_whitespace().next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
                    break;
                }
            }
        }
    }
    Mem { mb: total / 1_048_576, procs: pids.len(), renderers }
}
