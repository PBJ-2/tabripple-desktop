//! 복사본 눌림 동등성 벤치: 같은 자리를 진짜 페이지에서 누른 결과와 복사본(HTML·이미지)에서 누른 결과가 같은지 본다. 창을 띄우지 않는다(헤드리스).
//! 실행: `cargo test --test parity [-- <경우 이름 일부>]`. `PARITY_KIND=html|image`로 한 종류만, `PARITY_REAL=1`이면 공개 사이트 몇 곳도(따로 집계), `PARITY_REAL=only`면 그것만.
//! 경우마다: 진짜 페이지를 열어 누르고 결과(주소·`parity.js`가 적은 눌림과 상태·새로 열린 탭)를 적는다. 새 탭에서 같은 페이지를 열어
//! 같은 자리를 복사본으로 얼린 뒤 그 자리를 누르고, 되살아나 가라앉은 뒤의 결과를 견준다. 다르면 진단 로그(`trace`)에서 제품이 무엇을 했는지 이유로 적는다.
mod support;

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, temp_dir};
use tabripple_core::cdp::Cdp;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::transport::connect_ws;
use tabripple_core::{Controller, FreezeOutcome, Settings, Skip};

async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// 누를 자리를 돌려주는 식에 쓰는 도우미: `C(el, i)`는 요소(`i`번째 줄 상자)의 가운데(넓으면 왼쪽에서 60px까지), `V(sel)`은 보이는 첫 요소이되
/// 그 자리(`C`)를 누르면 정말 그 요소가 눌리는 것(덮개·쿠키 띠·접힌 메뉴 밑이 아니다: 실제 사이트에서 고른 자리가 빗나가지 않게).
const PRELUDE: &str = "const C = (el, i) => { const r = i ? el.getClientRects()[i] : el.getBoundingClientRect(); return { x: r.left + Math.min(r.width / 2, 60), y: r.top + r.height / 2 }; };\
const T = (p) => { const el = document.elementFromPoint(p.x, p.y); const a = el && el.closest('a[href], area[href]'); return a ? a.href : el ? el.tagName + '.' + (el.textContent || '').trim().slice(0, 30) : ''; };\
const V = (sel) => [...document.querySelectorAll(sel)].find((e) => { const r = e.getBoundingClientRect(); if (!(r.width > 4 && r.height > 4 && r.top >= 0 && r.top < innerHeight - 20 && r.left >= 0 && r.right < innerWidth && getComputedStyle(e).visibility !== 'hidden')) return false; const p = C(e); const h = document.elementFromPoint(p.x, p.y); return !!h && (e === h || e.contains(h)); });";

/// `PRELUDE`의 도우미로 `expr`를 잰다. 함수 안에 두어 페이지의 전역 이름(`V`·`C`·`T`를 쓰는 사이트)과 부딪히지 않게 한다.
fn prelude(expr: &str) -> String {
    format!("(() => {{ {PRELUDE} return ({expr}); }})()")
}

struct Case {
    name: &'static str,
    /// 픽스처는 `parity/<file>`, 실제 사이트는 주소 그대로
    url: &'static str,
    /// 뷰포트 좌표 `{x, y}`를 돌려주는 식(`PRELUDE`를 쓸 수 있다)
    pick: &'static str,
    /// 누르기(얼리기) 전에 진짜 페이지에서 돌리는 식(스크롤 등)
    prep: &'static str,
    /// 누른 뒤 곧바로 치는 키(`send_keys`). `pick`이 비면 누르지 않고 키만 친다
    keys: &'static str,
}

const fn case(name: &'static str, url: &'static str, pick: &'static str) -> Case {
    Case { name, url, pick, prep: "", keys: "" }
}

/// 누른 뒤 곧바로 키를 친다(사람이 빠르게 치는 빠르기: 15ms마다).
const fn typed(name: &'static str, url: &'static str, pick: &'static str, keys: &'static str) -> Case {
    Case { name, url, pick, prep: "", keys }
}

/// 실제 사이트에서 `sel`의 첫 것을 화면 가운데로 스크롤해 두고(첫 화면 밖에 있는 목록) 보이는 첫 것을 누른다.
fn scrolled(name: &'static str, url: &'static str, sel: &'static str) -> Case {
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    Case { name, url, pick: leak(format!("C(V('{sel}'))")), prep: leak(format!("document.querySelector('{sel}')?.scrollIntoView({{ block: 'center', behavior: 'instant' }})")), keys: "" }
}

fn fixtures() -> Vec<Case> {
    vec![
        case("plain link", "plain.html", "C(document.querySelector('a'))"),
        case("relative link", "relative.html", "C(document.querySelector('a'))"),
        case("target=_blank", "newtab.html", "C(document.querySelector('a'))"),
        case("_blank rel=noopener noreferrer", "noopener.html", "C(document.querySelector('a'))"),
        case("SPA router link (pushState)", "spa.html", "C(document.querySelector('[data-p=about]'))"),
        case("hash-route link", "hashroute.html", "C(document.querySelector('[data-p=b]'))"),
        case("shadow root slot fallback nav", "shadow-nav.html", "C(document.querySelector('amp-nav').shadowRoot.querySelector('[data-p=sales]'))"),
        case("hidden drawer duplicate link", "hidden-drawer.html", "C(document.querySelector('[data-p=nav]'))"),
        case("repeated href, second row", "repeated-rows.html", "C(document.querySelector('[data-p=row2]'))"),
        case("nav rendered late (500ms)", "late-nav.html", "C(document.querySelector('[data-p=late2]'))"),
        case(
            "link in same-origin iframe",
            "iframe.html",
            "(() => { const f = document.getElementById('f').getBoundingClientRect(); const a = frames[0].document.querySelector('a').getBoundingClientRect(); return { x: f.left + 1 + a.left + Math.min(a.width / 2, 60), y: f.top + 1 + a.top + a.height / 2 }; })()",
        ),
        case(
            "frame link, same address as a top link, frame loaded late",
            "iframe-late.html",
            "(() => { const f = document.getElementById('f').getBoundingClientRect(); const a = frames[0].document.querySelector('a').getBoundingClientRect(); return { x: f.left + 1 + a.left + Math.min(a.width / 2, 60), y: f.top + 1 + a.top + a.height / 2 }; })()",
        ),
        case("div onclick navigation", "div-onclick.html", "C(document.querySelector('[data-p=card]'))"),
        case("button toggles state", "button-toggle.html", "C(document.querySelector('button'))"),
        case("button in shadow DOM", "shadow-button.html", "C(document.querySelector('x-like').shadowRoot.querySelector('button'))"),
        case("delegated handler on root", "delegated.html", "C(document.querySelector('[data-p=watch]'))"),
        case("tab switch", "tabs.html", "C(document.querySelector('[data-p=t2]'))"),
        case("accordion toggle", "accordion.html", "C(document.querySelector('[data-p=q2]'))"),
        case("checkbox label text", "checkbox.html", "(() => { const r = document.querySelector('label').getBoundingClientRect(); return { x: r.left + 120, y: r.top + r.height / 2 }; })()"),
        case("select dropdown", "select.html", "C(document.querySelector('select'))"),
        case("counter badge changes on revive", "badge.html", "C(document.querySelector('button'))"),
        case("numeric badge child changes on revive", "badge-child.html", "C(document.querySelector('button'))"),
        case("scripted menu link drawn after load", "late-scripted.html", "C(document.querySelector('[data-p=m2]'))"),
        case("link wrapped over two lines (2nd line)", "wrapped-link.html", "C(document.querySelector('a'), 1)"),
        case("image link", "image-link.html", "C(document.querySelector('img'))"),
        case("area/map link", "area-map.html", "(() => { const r = document.querySelector('img').getBoundingClientRect(); return { x: r.left + 225, y: r.top + 50 }; })()"),
        Case { name: "long page scrolled, then click", url: "scrolled.html", pick: "C(document.querySelector('[data-p=low2]'))", prep: "scrollTo(0, 2300)", keys: "" },
        // 좁은 화면에서 머리가 낮아지는 반응형 페이지(books.toscrape의 부트스트랩 격자): 뷰포트 밖까지 찍는 동안 스크롤 앵커링이 읽던 자리를 옮기지 않아야 한다
        Case { name: "responsive page scrolled, then click", url: "responsive-scrolled.html", pick: "C(document.querySelector('[data-p=b9]'))", prep: "scrollTo(0, 323)", keys: "" },
        // 글자 칸: 이미 글이 있는 칸의 끝을 누르고 빠르게 이어 치기·지우기, 빈 칸에 치고 곧바로 Enter
        typed("append to a prefilled field, typed fast", "form.html", "(() => { const r = document.querySelector('#q').getBoundingClientRect(); return { x: r.right - 12, y: r.top + r.height / 2 }; })()", " world"),
        typed("Backspace in a prefilled field, typed fast", "form.html", "(() => { const r = document.querySelector('#q').getBoundingClientRect(); return { x: r.right - 12, y: r.top + r.height / 2 }; })()", "{Backspace}{Backspace}p!"),
        typed("type then Enter at once", "form.html", "C(document.querySelector('#e'))", "abc{Enter}"),
        // 칸을 누르지 않고 친 키: 사이트 단축키와 첫 Tab
        typed("site shortcut key j, no field", "shortcuts.html", "", "j"),
        typed("site shortcut key /, no field", "shortcuts.html", "", "/"),
        typed("first Tab, no field", "shortcuts.html", "", "{Tab}"),
        // 다른 사이트의 iframe 안의 단추(유튜브 재생 단추 같은 것)
        case("button in a cross-site iframe", "xframe.html", "(() => { const f = document.getElementById('f').getBoundingClientRect(); return { x: f.left + 1 + 100, y: f.top + 1 + 50 }; })()"),
    ]
}

/// 공개 사이트(로그인 없음, 읽기 전용 이동만). 네이버는 쓰지 않는다. 다음(Daum) 첫 화면은 뺐다: 링크가 열 때마다 바뀌는 추적용 짧은 주소라 같은 자리를
/// 두 번 눌러도 다른 곳으로 가서(진짜 페이지끼리도) 견줄 수 없다. 동의 창이 페이지를 덮는 곳(가디언)과 재생 중인 미디어 때문에 얼리지 않는 곳(경향·연합)도 뺐다:
/// 동의는 누르지 않고, 얼리지 않는 페이지는 복사본이 없다.
fn real_sites() -> Vec<Case> {
    vec![
        case("wikipedia article link", "https://en.wikipedia.org/wiki/Web_browser", "C(V('#mw-content-text p a[href*=\"/wiki/\"]'))"),
        case("MDN sidebar link", "https://developer.mozilla.org/en-US/docs/Web/HTML/Element/a", "C(V('main a[href*=\"/docs/Web/HTML/\"], .sidebar a[href*=\"/docs/Web/HTML/\"], nav a[href*=\"/docs/Web/HTML/\"]'))"),
        case("GitHub repo tab link", "https://github.com/rust-lang/rust", "C(V('a[href=\"/rust-lang/rust/issues\"], a[href=\"/rust-lang/rust/pulls\"]'))"),
        case("react.dev SPA nav", "https://react.dev/", "C(V('a[href=\"/learn\"]'))"),
        case("rust-lang.org nav", "https://www.rust-lang.org/", "C(V('a[href=\"/learn\"], a[href=\"/tools/install\"]'))"),
        case("python docs toc", "https://docs.python.org/3/", "C(V('a[href*=\"tutorial\"]'))"),
        case("Hacker News story list", "https://news.ycombinator.com/", "C(V('.subline a[href^=\"item?id=\"]'))"),
        case("Rust docs std", "https://doc.rust-lang.org/std/", "C(V('a[href*=\"vec/\"]'))"),
        case("BBC news link", "https://www.bbc.com/news", "C(V('a[href*=\"/news/articles/\"], a[href*=\"/news/\"][href*=\"-\"]'))"),
        case("Vue docs SPA sidebar", "https://vuejs.org/guide/introduction.html", "C(V('a[href*=\"/guide/quick-start\"], a[href*=\"/guide/essentials/\"]'))"),
        case("Svelte docs SPA nav", "https://svelte.dev/docs/svelte/overview", "C(V('a[href*=\"/docs/svelte/getting-started\"], a[href*=\"/docs/svelte/\"]:not([href$=\"/overview\"])'))"),
        scrolled("e-commerce listing (books.toscrape)", "https://books.toscrape.com/", "article.product_pod h3 a"),
        scrolled("CNN lite news link", "https://lite.cnn.com/", "li a[href^=\"/20\"]"),
        scrolled("ko.wikipedia article link", "https://ko.wikipedia.org/wiki/%EC%9B%B9_%EB%B8%8C%EB%9D%BC%EC%9A%B0%EC%A0%80", "#mw-content-text p a[href*=\"/wiki/\"]"),
        scrolled("Hankyoreh news link (Korean)", "https://www.hani.co.kr/", "a[href*=\"/arti/\"][href$=\".html\"]"),
        scrolled("Donga news link (Korean)", "https://www.donga.com/", "a[href*=\"/article/all/20\"]"),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Html,
    Image,
}

struct Env {
    _chrome: Chrome,
    ctl: Controller,
    cdp: Cdp,
    data: PathBuf,
    sessions: std::sync::Mutex<BTreeMap<String, String>>,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.ctl.stop();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

impl Env {
    /// 제품 기본 설정(보기만 해서는 되살리지 않는다). 이미지 복사본은 HTML 복사본을 끈다.
    async fn new(kind: Kind) -> Env {
        let chrome = Chrome::launch(&[]);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        let data = temp_dir("parity");
        let s = Settings { data_dir: data.clone(), auto: false, grace_ms: 0, tick_ms: 300, live_recent: 0, hybrid_copy: kind == Kind::Html && Settings::default().hybrid_copy, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let cdp = ctl.cdp().clone();
        Env { _chrome: chrome, ctl, cdp, data, sessions: Default::default() }
    }

    async fn session(&self, id: &str) -> Result<String, String> {
        if let Some(s) = self.sessions.lock().unwrap().get(id) {
            return Ok(s.clone());
        }
        let r = self.cdp.browser("Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await.map_err(|e| e.to_string())?;
        let s = r["sessionId"].as_str().unwrap_or("").to_string();
        self.sessions.lock().unwrap().insert(id.to_string(), s.clone());
        Ok(s)
    }

    async fn eval(&self, id: &str, expr: &str) -> Value {
        let Ok(s) = self.session(id).await else { return Value::Null };
        match self.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await {
            Ok(r) => r.pointer("/result/value").cloned().unwrap_or(Value::Null),
            Err(_) => Value::Null,
        }
    }

    async fn url_of(&self, id: &str) -> String {
        let r = self.cdp.browser("Target.getTargetInfo", json!({ "targetId": id })).await.unwrap_or(Value::Null);
        r["targetInfo"]["url"].as_str().unwrap_or("").to_string()
    }

    async fn wait(&self, ms: u64, id: &str, expr: &str) -> bool {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            if self.eval(id, expr).await == json!(true) {
                return true;
            }
            sleep(100).await;
        }
        false
    }

    async fn open(&self, url: &str) -> Result<String, String> {
        let id = self.ctl.open(url, false).await.map_err(|e| e.to_string())?;
        let end = Instant::now() + Duration::from_secs(25);
        while Instant::now() < end {
            if self.ctl.list_tabs().iter().any(|t| t.id == id && t.attached) && self.eval(&id, "document.readyState").await == json!("complete") {
                sleep(300).await;
                return Ok(id);
            }
            sleep(100).await;
        }
        Err(format!("page not ready: {url}"))
    }

    async fn click(&self, id: &str, x: f64, y: f64) -> Result<(), String> {
        let s = self.session(id).await?;
        for (t, extra) in [("mouseMoved", json!({})), ("mousePressed", json!({"button":"left","buttons":1,"clickCount":1})), ("mouseReleased", json!({"button":"left","clickCount":1}))] {
            let mut p = json!({ "type": t, "x": x, "y": y });
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            self.cdp.page(&s, "Input.dispatchMouseEvent", p).await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// 키를 신뢰된 키 이벤트로 차례로 친다(15ms마다). `{Enter}`·`{Tab}`·`{Backspace}`는 그 키, 나머지는 글자 하나씩.
    async fn send_keys(&self, id: &str, keys: &str) -> Result<(), String> {
        let s = self.session(id).await?;
        let mut rest = keys;
        while let Some(ch) = rest.chars().next() {
            let (named, len) = match rest.strip_prefix('{').and_then(|r| r.split_once('}')) {
                Some((k, _)) if ch == '{' => (Some(k.to_string()), k.len() + 2),
                _ => (None, ch.len_utf8()),
            };
            rest = &rest[len..];
            let downs = match named.as_deref() {
                Some("Enter") => vec![json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "text": "\r" })],
                Some("Tab") => vec![json!({ "type": "rawKeyDown", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9 })],
                Some("Backspace") => vec![json!({ "type": "rawKeyDown", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8, "commands": ["deleteBackward"] })],
                Some(k) => return Err(format!("unknown key {k}")),
                None => {
                    let key = ch.to_string();
                    let code = if ch.is_ascii_alphabetic() { format!("Key{}", ch.to_ascii_uppercase()) } else if ch == ' ' { "Space".into() } else if ch == '/' { "Slash".into() } else { String::new() };
                    vec![json!({ "type": "keyDown", "key": key, "code": code, "text": key, "windowsVirtualKeyCode": ch.to_ascii_uppercase() as u32 })]
                }
            };
            for mut d in downs {
                self.cdp.page(&s, "Input.dispatchKeyEvent", d.clone()).await.map_err(|e| e.to_string())?;
                d["type"] = json!("keyUp");
                d.as_object_mut().unwrap().remove("text");
                d.as_object_mut().unwrap().remove("commands");
                self.cdp.page(&s, "Input.dispatchKeyEvent", d).await.map_err(|e| e.to_string())?;
            }
            sleep(15).await;
        }
        Ok(())
    }

    async fn pages(&self) -> Vec<(String, String)> {
        let r = self.cdp.browser("Target.getTargets", json!({})).await.unwrap_or(Value::Null);
        r["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "page")
            .map(|t| (t["targetId"].as_str().unwrap_or("").to_string(), t["url"].as_str().unwrap_or("").to_string()))
            .collect()
    }

    /// 탭의 결과: (주소, 페이지 상태). 아직 복사본이면 주소는 `(copy)`.
    async fn state(&self, id: &str, origin: &str) -> (String, Value) {
        let url = self.url_of(id).await;
        if tabripple_core::frozen_url::is_frozen(FETCH_BASE, &url) {
            return ("(copy)".into(), Value::Null);
        }
        let s = self.eval(id, "JSON.stringify(window.parityState ? parityState() : null)").await;
        let s = s.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
        (url.strip_prefix(origin).unwrap_or(&url).to_string(), s)
    }
}

/// 한 번 누른 결과.
#[derive(Debug, Clone, PartialEq)]
struct Outcome {
    url: String,
    state: Value,
    /// 새로 열린 탭(주소, 상태)
    tabs: Vec<(String, Value)>,
}

impl Outcome {
    fn show(&self) -> String {
        let mut s = self.url.clone();
        if !self.state.is_null() {
            s.push(' ');
            s.push_str(&self.state.to_string());
        }
        for (u, st) in &self.tabs {
            s.push_str(&format!(" +tab[{u} {st}]"));
        }
        s.replace('|', "\\|")
    }
}

/// `before`에 없던 탭 중 이 사이트(또는 실제 사이트면 웹 주소)의 것을 읽고 닫는다.
async fn new_tabs(e: &Env, before: &[String], origin: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (id, url) in e.pages().await {
        if before.contains(&id) || !(url.starts_with(origin) || (origin.is_empty() && url.starts_with("http"))) {
            continue;
        }
        out.push(e.state(&id, origin).await);
        let _ = e.cdp.browser("Target.closeTarget", json!({ "targetId": id })).await;
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn trace_file() -> PathBuf {
    static P: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let p = std::env::temp_dir().join(format!("trcore-parity-trace-{}.log", std::process::id()));
        tabripple_core::trace::set_file(&p);
        p
    })
    .clone()
}

fn trace_len() -> usize {
    std::fs::metadata(trace_file()).map(|m| m.len() as usize).unwrap_or(0)
}

/// 진단 로그에서 이 탭의 눌림이 어떻게 됐는지 한 마디로.
fn reason(mark: usize, tab: &str) -> String {
    let t = std::fs::read_to_string(trace_file()).map(|t| t.get(mark..).unwrap_or("").to_string()).unwrap_or_default();
    let lines: Vec<&str> = t.lines().filter(|l| l.contains(&format!("link {tab}:")) || l.contains(&format!("cover {tab}:")) || l.contains(&format!("revive {tab}:")) || l.contains(" cover: ")).collect();
    let after = |l: &str, k: &str| l.split_once(k).map(|(_, r)| r.trim().to_string());
    for l in &lines {
        if let Some(r) = after(l, "not replayed:") {
            return format!("dropped: {r}");
        }
    }
    for l in &lines {
        if l.contains(": not pressed") || l.contains("reviving only, the click is not pressed") {
            return format!("dropped: {}", l.split_once(": ").map(|x| x.1).unwrap_or(l).split_once(": ").map(|x| x.1).unwrap_or(""));
        }
    }
    for l in &lines {
        if l.contains("dropped") && !l.contains("scroll dropped") {
            return format!("dropped: {}", l.split_once(": ").map(|x| x.1).unwrap_or(l).split_once(": ").map(|x| x.1).unwrap_or(""));
        }
    }
    let has = |k: &str| lines.iter().any(|l| l.contains(k));
    let find = |k: &str| lines.iter().find(|l| l.contains(k)).map(|l| l.to_string());
    let opened = has("never appeared on the live page: opening its address");
    if let Some(l) = find("pressed on the live page") {
        let how = l.rsplit(": ").next().unwrap_or("");
        return if how == "made" && opened {
            "link: the scripted link never appeared live, opened its address (made)".into()
        } else if how == "made" {
            "link pressed live (made: detached anchor from recorded attrs, page handlers skipped)".into()
        } else {
            format!("link pressed live ({how})")
        };
    }
    if has("dispatched on the copy") {
        return "link followed from the copy".into();
    }
    if let Some(l) = find("followed the old way") {
        return format!("link fallback: {}", after(&l, "followed the old way").unwrap_or_default());
    }
    if let Some(l) = find("replayed a click on a") {
        return format!("replayed ({})", after(&l, "replayed a click on a").unwrap_or_default());
    }
    if has("reviving to press it") {
        return "link: revived, never pressed (ambiguous/probe gave up)".into();
    }
    if has("a click on the copy: reviving") || has("on the copy: reviving") {
        return "wake only (click recorded but not replayed, no reason logged)".into();
    }
    if has(": revive") || has(": armed") || has(": revealed") {
        return "wake only: the copy reported no click (no site link or control there; revive anchor)".into();
    }
    let strip = |l: &str| l.splitn(3, ' ').nth(2).unwrap_or(l).to_string();
    if lines.is_empty() { "no trace for this tab (click not seen by the copy)".into() } else { format!("other: {}", strip(lines.last().unwrap_or(&""))) }
}

/// 누를 자리(뷰포트 좌표). 누르지 않고 키만 치는 경우는 None.
async fn pick(e: &Env, a: &str, c: &Case, side: &str) -> Result<Option<(f64, f64)>, String> {
    if c.pick.is_empty() {
        return Ok(None);
    }
    let p = e.eval(a, &prelude(c.pick)).await;
    match (p["x"].as_f64(), p["y"].as_f64()) {
        (Some(x), Some(y)) => Ok(Some((x, y))),
        _ => Err(format!("{side}: nothing to click ({p})")),
    }
}

async fn target_at(e: &Env, a: &str, at: Option<(f64, f64)>) -> String {
    let Some((x, y)) = at else { return String::new() };
    e.eval(a, &prelude(&format!("T({{ x: {x}, y: {y} }})"))).await.as_str().unwrap_or("").to_string()
}

/// 진짜 페이지에서 누른 결과.
/// 반환: (결과, 누른 자리의 것: 링크 주소나 요소). 두 번 연 페이지의 내용이 바뀌었는지(실제 사이트의 바뀌는 기사) 견주는 데 쓴다.
async fn live_run(e: &Env, c: &Case, url: &str, origin: &str) -> Result<(Outcome, String), String> {
    let a = e.open(url).await?;
    e.ctl.activate(&a).await.map_err(|x| x.to_string())?;
    sleep(900).await;
    if !c.prep.is_empty() {
        // 그림이 다 오기 전에 스크롤하면 위의 그림이 자리를 밀어 누를 자리가 옮겨 간다
        let _ = e.wait(6000, &a, "[...document.images].every((i) => i.complete)").await;
        e.eval(&a, c.prep).await;
        sleep(400).await;
    }
    let at = pick(e, &a, c, "live").await?;
    let target = target_at(e, &a, at).await;
    let before: Vec<String> = e.pages().await.into_iter().map(|t| t.0).collect();
    let start = e.state(&a, origin).await;
    if let Some((x, y)) = at {
        e.click(&a, x, y).await?;
    }
    e.send_keys(&a, c.keys).await?;
    sleep(2500).await;
    let _ = e.wait(8000, &a, "document.readyState === 'complete'").await;
    let (u, s) = e.state(&a, origin).await;
    let tabs = new_tabs(e, &before, origin).await;
    let _ = e.cdp.browser("Target.closeTarget", json!({ "targetId": a })).await;
    // 실제 사이트에서 누른 것이 아무 일도 하지 않았으면(고른 자리가 빗나갔다) 견줄 것이 없다
    if origin.is_empty() && tabs.is_empty() && (u.as_str(), &s) == (start.0.as_str(), &start.1) {
        return Ok((Outcome { url: u, state: s, tabs }, NO_EFFECT.into()));
    }
    Ok((Outcome { url: u, state: s, tabs }, target))
}

/// 같은 페이지를 `kind`의 복사본으로 얼려 같은 자리를 누른 결과. 반환: (실제로 보인 복사본 종류, 결과, 이유).
async fn copy_run(e: &Env, kind: Kind, c: &Case, url: &str, origin: &str, blank: &str) -> Result<(String, Outcome, String, String), String> {
    let a = e.open(url).await?;
    e.ctl.activate(&a).await.map_err(|x| x.to_string())?;
    sleep(900).await;
    if !c.prep.is_empty() {
        // 그림이 다 오기 전에 스크롤하면 위의 그림이 자리를 밀어 누를 자리가 옮겨 간다
        let _ = e.wait(6000, &a, "[...document.images].every((i) => i.complete)").await;
        e.eval(&a, c.prep).await;
        sleep(400).await;
    }
    let at = pick(e, &a, c, "copy").await?;
    let target = target_at(e, &a, at).await;
    let sy = e.eval(&a, "Math.round(scrollY)").await;
    // 다른 탭을 앞으로 보내 뒤로 간 탭을 얼린다
    e.open(blank).await.ok();
    let mut o = e.ctl.freeze_now(&a).await;
    if matches!(o, FreezeOutcome::Skipped(Skip::Scrolled)) {
        sleep(500).await;
        o = e.ctl.freeze_now(&a).await;
    }
    if !matches!(o, FreezeOutcome::Frozen { replaced: true, .. }) {
        return Err(format!("not frozen: {o:?}"));
    }
    e.ctl.activate(&a).await.map_err(|x| x.to_string())?;
    let shown = "document.visibilityState === 'visible' && document.readyState === 'complete' && [...document.images].every(i => i.complete)";
    let html = "document.readyState === 'complete' && !!document.querySelector('base[href]')";
    if kind == Kind::Html {
        // HTML 복사본의 검증은 동결 뒤에 끝난다: 그 판이 될 때까지 다시 연다(`integration.rs`의 `html_copy_of`와 같다)
        let mut ok = false;
        for _ in 0..10 {
            if e.wait(2000, &a, html).await {
                ok = true;
                break;
            }
            e.eval(&a, "location.reload()").await;
        }
        let _ = ok;
    }
    // (실제 사이트의 HTML 복사본은 늦게 읽는 그림이 끝나지 않을 수 있다: 기다리기만 한다)
    if !e.wait(10_000, &a, shown).await && !e.wait(1000, &a, "document.visibilityState === 'visible' && document.readyState === 'complete'").await {
        return Err(format!("the copy did not show: {}", e.url_of(&a).await));
    }
    sleep(800).await;
    let seen = if e.eval(&a, "!!document.querySelector('base[href]')").await == json!(true) { "html" } else { "image" };
    let csy = e.eval(&a, "Math.round(scrollY)").await;
    let mark = trace_len();
    let before: Vec<String> = e.pages().await.into_iter().map(|t| t.0).collect();
    if let Some((x, y)) = at {
        e.click(&a, x, y).await?;
    }
    e.send_keys(&a, c.keys).await?;
    // 되살아나(또는 이동해) 덮개가 걷히기를 기다린 뒤 늦게 그리는 페이지와 다시 누르기를 위해 더 기다린다
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        let u = e.url_of(&a).await;
        if !u.is_empty()
            && !tabripple_core::frozen_url::is_frozen(FETCH_BASE, &u)
            && e.eval(&a, "document.readyState === 'complete' && !document.querySelector('[style*=\"2147483647\"]')").await == json!(true)
        {
            break;
        }
        sleep(150).await;
    }
    sleep(3000).await;
    let (u, s) = e.state(&a, origin).await;
    let tabs = new_tabs(e, &before, origin).await;
    let mut why = reason(mark, &a);
    if csy != sy {
        why = format!("{why}; copy scroll {csy} != live {sy}");
    }
    Ok((seen.to_string(), Outcome { url: u, state: s, tabs }, why, target))
}

struct Row {
    case: String,
    kind: String,
    live: String,
    copy: String,
    pass: bool,
    why: String,
    real: bool,
    /// 두 번 연 실제 사이트에서 누른 자리의 것이 달랐다(내용이 바뀌는 사이트): 점수에서 뺀다. 픽스처는 일부러 바꾸는 것(배지 수)이라 빼지 않는다
    skip: bool,
}

const SKIP: &str = "skip";
const NO_EFFECT: &str = "live click changed nothing (pick missed)";

async fn run_case(fx: &Fixtures, kind: Kind, c: &Case, real: bool) -> Row {
    let (url, origin) = if real { (c.url.to_string(), String::new()) } else { (fx.url(&format!("parity/{}", c.url)), format!("http://127.0.0.1:{}", fx.port)) };
    let mut row = Row { case: c.name.into(), kind: format!("{kind:?}").to_lowercase(), live: String::new(), copy: String::new(), pass: false, why: String::new(), real, skip: false };
    let e = Env::new(kind).await;
    let body = async {
        let (live, t1) = live_run(&e, c, &url, &origin).await?;
        let (seen, copy, why, t2) = copy_run(&e, kind, c, &url, &origin, &fx.url("blank.html")).await?;
        Ok::<_, String>((live, seen, copy, if t1 == NO_EFFECT { format!("{SKIP}: {NO_EFFECT}") } else if t1 == t2 || !real { why } else { format!("{SKIP}: content at the point changed between loads ({t1} vs {t2})") }))
    };
    match tokio::time::timeout(Duration::from_secs(100), body).await {
        Ok(Ok((live, seen, copy, why))) => {
            if seen != row.kind {
                row.kind = format!("{}→{seen}", row.kind);
            }
            row.pass = live == copy;
            row.skip = why.starts_with(SKIP);
            row.live = live.show();
            row.copy = copy.show();
            row.why = why;
        }
        Ok(Err(m)) => row.why = format!("harness: {m}"),
        Err(_) => row.why = "harness: timeout (100 s)".into(),
    }
    row
}

/// 실패 이유를 묶는 열쇠: 수치·좌표를 뺀 앞부분.
fn bucket(why: &str) -> String {
    let w = why.split("; copy scroll").next().unwrap_or(why);
    let w: String = w.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
    w.chars().take(110).collect()
}

fn summary(rows: &[Row], title: &str) {
    if rows.is_empty() {
        return;
    }
    let pass = rows.iter().filter(|r| r.pass).count();
    println!("\n### {title}: {pass}/{} pass ({:.0}%)", rows.len(), 100.0 * pass as f64 / rows.len() as f64);
    for k in ["html", "image"] {
        let of: Vec<&Row> = rows.iter().filter(|r| r.kind.starts_with(k)).collect();
        if !of.is_empty() {
            let p = of.iter().filter(|r| r.pass).count();
            println!("- {k} copy: {p}/{} ({:.0}%)", of.len(), 100.0 * p as f64 / of.len() as f64);
        }
    }
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in rows.iter().filter(|r| !r.pass) {
        by.entry(bucket(&r.why)).or_default().push(format!("{} ({})", r.case, r.kind));
    }
    let mut by: Vec<_> = by.into_iter().collect();
    by.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    println!("\n| failures | reason | cases |\n|---|---|---|");
    for (why, cases) in by {
        println!("| {} | {} | {} |", cases.len(), why.replace('|', "\\|"), cases.join(", "));
    }
}

#[tokio::main]
async fn main() {
    let filter = std::env::args().skip(1).find(|a| !a.starts_with("--")).unwrap_or_default();
    let kinds: Vec<Kind> = match std::env::var("PARITY_KIND").as_deref() {
        Ok("html") => vec![Kind::Html],
        Ok("image") => vec![Kind::Image],
        _ => vec![Kind::Html, Kind::Image],
    };
    trace_file();
    let fx = Fixtures::start(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"));
    let real = std::env::var("PARITY_REAL").unwrap_or_default();
    let mut cases: Vec<(Case, bool)> = if real == "only" { Vec::new() } else { fixtures().into_iter().map(|c| (c, false)).collect() };
    if real == "1" || real == "only" {
        cases.extend(real_sites().into_iter().map(|c| (c, true)));
    }
    let mut rows = Vec::new();
    println!("| case | copy kind | live outcome | copy outcome | result | reason |\n|---|---|---|---|---|---|");
    for (c, real) in &cases {
        if !filter.is_empty() && !c.name.contains(&filter) {
            continue;
        }
        for &k in &kinds {
            let t0 = Instant::now();
            let r = run_case(&fx, k, c, *real).await;
            println!(
                "| {}{} | {} | {} | {} | {} ({}s) | {} |",
                if r.real { "[real] " } else { "" },
                r.case,
                r.kind,
                r.live,
                r.copy,
                if r.skip { "SKIP" } else if r.pass { "PASS" } else { "FAIL" },
                t0.elapsed().as_secs(),
                r.why.replace('|', "\\|")
            );
            rows.push(r);
        }
    }
    let (real, fix): (Vec<Row>, Vec<Row>) = rows.into_iter().filter(|r| !r.skip).partition(|r| r.real);
    summary(&fix, "fixtures");
    summary(&real, "real sites (reported separately)");
}
