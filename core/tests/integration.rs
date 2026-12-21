//! 통합 시험: 헤드리스 Chrome for Testing(`--headless=new`, 임시 프로필)을 CDP로 다룬다. 창을 띄우지 않는다.
//! 실행: `cargo test --test integration [-- <이름 일부>]`. 실제 사이트 시험은 `TR_REAL_SITES=1`.
mod support;

use serde_json::{Value, json};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, memory, temp_dir};
use tabripple_core::cdp::Cdp;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::transport::connect_ws;
use tabripple_core::{Controller, FootprintSource, FreezeOutcome, ProcSample, Settings, Skip, TabView};

type Res = Result<String, String>;

fn ensure(cond: bool, msg: impl Into<String>) -> Result<(), String> {
    if cond { Ok(()) } else { Err(msg.into()) }
}

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

async fn wait_for<F, Fut>(ms: u64, mut f: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if f().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

struct Env {
    chrome: Chrome,
    ctl: Controller,
    cdp: Cdp,
    fx: Arc<Fixtures>,
    data: PathBuf,
    sessions: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl Env {
    fn mru(&self) -> Vec<String> {
        self.ctl.mru()
    }

    async fn new(fx: &Arc<Fixtures>, tweak: impl FnOnce(&mut Settings)) -> Env {
        Env::with_args(fx, &[], tweak).await
    }

    async fn with_args(fx: &Arc<Fixtures>, args: &[&str], tweak: impl FnOnce(&mut Settings)) -> Env {
        let chrome = Chrome::launch(args);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        Env::build(fx, chrome, link, tweak).await
    }

    /// 이미 있는 데이터 폴더(이전 실행이 남긴 복사본·세션)로 새 크롬과 컨트롤러를 띄운다.
    async fn with_data(fx: &Arc<Fixtures>, data: PathBuf, tweak: impl FnOnce(&mut Settings)) -> Env {
        let chrome = Chrome::launch(&[]);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        Env::build_in(fx, chrome, link, data, tweak).await
    }

    async fn build(fx: &Arc<Fixtures>, chrome: Chrome, link: tabripple_core::transport::Link, tweak: impl FnOnce(&mut Settings)) -> Env {
        Env::build_in(fx, chrome, link, temp_dir("data"), tweak).await
    }

    async fn build_in(fx: &Arc<Fixtures>, chrome: Chrome, link: tabripple_core::transport::Link, data: PathBuf, tweak: impl FnOnce(&mut Settings)) -> Env {
        // 오래 보기 되살림은 그 시험(`dwell_revive`)에서만 켠다: 다른 시험은 동결 탭을 열어 둔 채 복사본을 살핀다
        let mut s = Settings { data_dir: data.clone(), auto: false, grace_ms: 0, tick_ms: 300, dwell_revive_ms: 0, ..Settings::default() };
        tweak(&mut s);
        // `REVIVE_COVER=0`: 되살림 덮개를 끄고(옛 동작) 시험을 돌려 "고치기 전"을 본다
        if std::env::var("REVIVE_COVER").is_ok_and(|v| v == "0") {
            s.revive_cover = false;
        }
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let cdp = ctl.cdp().clone();
        Env { chrome, ctl, cdp, fx: fx.clone(), data, sessions: Default::default() }
    }

    fn tab(&self, id: &str) -> Option<TabView> {
        self.ctl.list_tabs().into_iter().find(|t| t.id == id)
    }

    /// 시험이 직접 쓰는 세션(입력 이벤트·평가용).
    async fn session(&self, id: &str) -> String {
        if let Some(s) = self.sessions.lock().unwrap().get(id) {
            return s.clone();
        }
        let r = self.cdp.browser("Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await.unwrap();
        let s = r["sessionId"].as_str().unwrap().to_string();
        self.sessions.lock().unwrap().insert(id.to_string(), s.clone());
        s
    }

    async fn eval(&self, id: &str, expr: &str) -> Value {
        let s = self.session(id).await;
        let r = self.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await.unwrap();
        r.pointer("/result/value").cloned().unwrap_or(Value::Null)
    }

    /// 열고(앞으로) 로드가 끝나 컨트롤러가 붙을 때까지 기다린다.
    async fn open_url(&self, url: &str) -> String {
        let id = self.ctl.open(url, false).await.unwrap();
        self.ready(&id).await;
        id
    }

    async fn open(&self, path: &str) -> String {
        self.open_url(&self.fx.url(path)).await
    }

    async fn ready(&self, id: &str) {
        let ok = wait_for(20000, || async {
            self.tab(id).is_some_and(|t| t.attached) && self.eval(id, "document.readyState").await == json!("complete")
        })
        .await;
        assert!(ok, "tab {id} not ready");
        sleep(300).await;
    }

    async fn click(&self, id: &str, x: f64, y: f64) {
        let s = self.session(id).await;
        for (t, extra) in [("mouseMoved", json!({})), ("mousePressed", json!({"button":"left","clickCount":1})), ("mouseReleased", json!({"button":"left","clickCount":1}))] {
            let mut p = json!({ "type": t, "x": x, "y": y });
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            self.cdp.page(&s, "Input.dispatchMouseEvent", p).await.unwrap();
        }
    }

    /// 더블클릭(같은 자리를 두 번, 두 번째는 `clickCount` 2): 낱말 위면 그 낱말을 고른다.
    async fn double_click(&self, id: &str, x: f64, y: f64) {
        let s = self.session(id).await;
        self.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y })).await.unwrap();
        for n in [1, 2] {
            for t in ["mousePressed", "mouseReleased"] {
                self.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": t, "x": x, "y": y, "button": "left", "clickCount": n })).await.unwrap();
            }
        }
    }

    async fn type_text(&self, id: &str, text: &str) {
        let s = self.session(id).await;
        self.cdp.page(&s, "Input.insertText", json!({ "text": text })).await.unwrap();
    }

    /// Backspace 키(신뢰된 키 입력): 선택된 글자를 지운다.
    async fn backspace(&self, id: &str) {
        let s = self.session(id).await;
        for t in ["keyDown", "keyUp"] {
            let mut p = json!({ "type": t, "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8 });
            if t == "keyDown" {
                p["commands"] = json!(["deleteBackward"]);
            }
            self.cdp.page(&s, "Input.dispatchKeyEvent", p).await.unwrap();
        }
    }

    /// 마우스 휠(뷰포트 안 한 점에서 `dy`만큼 아래로).
    async fn wheel(&self, id: &str, dy: f64) {
        let s = self.session(id).await;
        self.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": 600.0, "y": 300.0, "deltaX": 0.0, "deltaY": dy })).await.unwrap();
    }

    /// 마우스 휠(뷰포트 좌표 `(x, y)`에서 `dy`만큼 아래로).
    async fn wheel_at(&self, id: &str, x: f64, y: f64, dy: f64) {
        let s = self.session(id).await;
        self.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": 0.0, "deltaY": dy })).await.unwrap();
    }

    /// 글자마다 신뢰된 키 이벤트(keyDown·keyUp)로 친다. `Input.insertText`와 달리 페이지의 `keydown`을 거친다.
    async fn press_keys(&self, id: &str, text: &str) {
        let s = self.session(id).await;
        for ch in text.chars() {
            let key = ch.to_string();
            let code = if ch.is_ascii_alphabetic() { format!("Key{}", ch.to_ascii_uppercase()) } else { String::new() };
            for kind in ["keyDown", "keyUp"] {
                let mut p = json!({ "type": kind, "key": key, "code": code });
                if kind == "keyDown" {
                    p["text"] = json!(key);
                }
                self.cdp.page(&s, "Input.dispatchKeyEvent", p).await.unwrap();
            }
            sleep(15).await;
        }
    }

    /// 글자가 아닌 키(Tab·Enter·화살표 …) 하나를 신뢰된 키 이벤트로 친다. `vk`: 가상 키 코드.
    async fn press_named_key(&self, id: &str, key: &str, vk: i64) {
        let s = self.session(id).await;
        for kind in ["rawKeyDown", "keyUp"] {
            self.cdp.page(&s, "Input.dispatchKeyEvent", json!({ "type": kind, "key": key, "code": key, "windowsVirtualKeyCode": vk })).await.unwrap();
        }
        sleep(15).await;
    }

    /// 동결 화면 주소를 새 탭에서 연다(탭 복제와 같다: 같은 동결 주소를 보는 탭이 하나 더 생긴다).
    async fn open_copy_of(&self, frozen_url: &str) -> String {
        let n = self.open_url("about:blank").await;
        let s = self.session(&n).await;
        self.cdp.page(&s, "Page.navigate", json!({ "url": frozen_url })).await.unwrap();
        let ok = wait_for(10000, || async { self.tab(&n).is_some_and(|t| t.frozen) }).await;
        assert!(ok, "duplicate tab did not show the frozen page: {}", self.url_of(&n).await);
        sleep(500).await;
        n
    }

    fn copy_exists(&self, copy: &str) -> bool {
        self.data.join("copies").join(copy).is_dir()
    }

    /// 식(`{x, y}` 반환)의 좌표를 누른다.
    async fn click_at(&self, id: &str, expr: &str) {
        let p = self.eval(id, expr).await;
        self.click(id, p["x"].as_f64().unwrap(), p["y"].as_f64().unwrap()).await;
    }

    async fn url_of(&self, id: &str) -> String {
        let r = self.cdp.browser("Target.getTargetInfo", json!({ "targetId": id })).await.unwrap();
        r["targetInfo"]["url"].as_str().unwrap_or("").to_string()
    }

    async fn history_len(&self, id: &str) -> usize {
        let s = self.session(id).await;
        let r = self.cdp.page(&s, "Page.getNavigationHistory", json!({})).await.unwrap();
        r["entries"].as_array().map(Vec::len).unwrap_or(0)
    }

    async fn scroll_y(&self, id: &str) -> i64 {
        self.eval(id, "Math.round(scrollY)").await.as_i64().unwrap_or(-1)
    }

    /// 열고 안정된 뒤 다른 탭을 앞으로 보내 이 탭을 뒤로 보낸 다음 동결한다.
    async fn freeze_after_hiding(&self, id: &str) -> FreezeOutcome {
        self.open("blank.html").await;
        self.ctl.freeze_now(id).await
    }

    fn orig(&self, path: &str) -> String {
        self.fx.url(path)
    }

    async fn is_orig(&self, id: &str, path: &str) -> bool {
        self.url_of(id).await == self.orig(path)
    }

    fn renderers(&self) -> usize {
        memory(self.chrome.pid).renderers
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.ctl.stop();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn frozen_info(o: &FreezeOutcome) -> Result<(String, bool, usize, usize, usize), String> {
    match o {
        FreezeOutcome::Frozen { copy, overlay, tiles, links, texts, replaced: true, .. } => Ok((copy.clone(), *overlay, *tiles, *links, *texts)),
        other => Err(format!("not frozen: {other:?}")),
    }
}

// ---------------------------------------------------------------------------------------------

/// 탭이 지금 보이는 동결 주소를 컨트롤러가 이동 직전에 기다리는 이동으로 적었는가(`frozen_url::expect_navigation`).
/// 앱의 요청 검사(`app/src/guard.rs`)는 웹 문서 안에서 시작된 `tabripple://` 이동 중 적힌 주소만 통과시키므로, 모든 동결 경로가 적어야 한다.
async fn nav_registered(e: &Env, id: &str) -> bool {
    tabripple_core::frozen_url::navigation_expected(FETCH_BASE, &e.url_of(id).await)
}

/// 동결 → 활성 화면 확인 → 링크 아닌 곳 클릭 → 원본·스크롤 복원, 기록 항목 1개, 렌더러 감소
async fn freeze_and_revive(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("long.html").await;
    e.eval(&a, "scrollTo(0, 1200)").await;
    sleep(500).await;
    e.ctl.refresh_overlay(&a).await.map_err(err)?;
    let r_before = {
        e.open("blank.html").await;
        sleep(1500).await;
        e.renderers()
    };
    let out = e.ctl.freeze_now(&a).await;
    let (copy, overlay, tiles, links, texts) = frozen_info(&out)?;
    ensure(overlay, "overlay missing")?;
    ensure(e.tab(&a).is_some_and(|t| t.frozen && t.url == e.orig("long.html")), "tab view should show original url as frozen")?;
    ensure(e.history_len(&a).await == 1, "history entry was not replaced")?;
    ensure(nav_registered(&e, &a).await, "the freeze navigation was not registered for the app's tabripple:// request filter")?;
    // Chrome은 쓰이지 않게 된 렌더러를 15~20초쯤 뒤에 끝낸다
    wait_for(45000, || async { e.renderers() < r_before }).await;
    let r_after = e.renderers();
    ensure(r_after < r_before, format!("renderer count did not drop: {r_before} -> {r_after}"))?;

    e.ctl.activate(&a).await.map_err(err)?;
    sleep(1000).await;
    let y = e.scroll_y(&a).await;
    ensure((y - 1200).abs() <= 2, format!("frozen view scroll {y} != 1200"))?;
    let anchors = e.eval(&a, "document.querySelectorAll('a.l').length").await.as_i64().unwrap_or(0);
    let spans = e.eval(&a, "document.querySelectorAll('span.t').length").await.as_i64().unwrap_or(0);
    let has_js = e.eval(&a, "[...document.querySelectorAll('a')].some(a => a.href.startsWith('javascript:'))").await == json!(true);
    let scripts = e.eval(&a, "document.scripts.length").await.as_i64().unwrap_or(-1);
    ensure(!has_js && scripts == 0, "frozen view must have no script and no javascript: links")?;
    // 찾기: 글자 레이어에서 문자열이 찾아진다(저장 위치 아래쪽 단어)
    let found = e.eval(&a, "window.find('needle-omega')").await == json!(true);
    ensure(found, "find text failed")?;
    // find가 스크롤을 옮겼으니 원위치
    e.eval(&a, "scrollTo(0, 1200)").await;

    // 링크가 아닌 곳을 눌러 되살린다. 사용자가 옮기지 않았으므로 저장 위치(1200)로 돌아와야 한다.
    e.click(&a, 900.0, 600.0).await;
    ensure(wait_for(10000, || async { e.is_orig(&a, "long.html").await }).await, "did not revive after click")?;
    ensure(wait_for(10000, || async { (e.scroll_y(&a).await - 1200).abs() <= 2 }).await, format!("revived scroll {}", e.scroll_y(&a).await))?;
    sleep(1800).await;
    ensure((e.scroll_y(&a).await - 1200).abs() <= 2, "scroll drifted after revive")?;
    ensure(e.history_len(&a).await == 1, "history grew on revive")?;
    ensure(e.ctl.copy_bytes() == 0, "copy not deleted after revive")?;
    Ok(format!("tiles={tiles} links={links} texts={texts} anchors={anchors} spans={spans} renderers {r_before}->{r_after} copy={}", &copy[..6]))
}

/// 복사본을 보기만 해서는 사이트에 아무 요청도 보내지 않는다(제품 기본 설정). 되살리면 문서와 그 페이지가 부르는 API를 한 번씩만 다시 받는다
/// (크롬이 버린 탭을 다시 불러올 때와 같다). 예전에는 복사본을 0.4초 넘게 보면 숨은 대상이 사용자의 쿠키로 페이지를 통째로 불러오고(데우기),
/// 되살리면 같은 문서를 또 받아 문서·API가 두 번씩 나갔다.
async fn viewing_a_copy_sends_nothing_to_the_site(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("api-page.html").await;
    ensure(wait_for(5000, || async { support::hits("api-ping") >= 1 }).await, "the page did not call its API")?;
    sleep(500).await;
    let (doc0, api0) = (support::hits("api-page.html"), support::hits("api-ping"));
    ensure((doc0, api0) == (1, 1), format!("opening the page: document {doc0}, API {api0} requests"))?;
    let out = e.freeze_after_hiding(&a).await;
    frozen_info(&out)?;
    // 복사본을 본다: 예전 데우기는 0.4초 뒤에 시작해 숨은 대상이 2초쯤 뒤에 불러왔다
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(4000).await;
    ensure(e.tab(&a).is_some_and(|t| t.frozen), "the copy revived by itself")?;
    let (doc1, api1) = (support::hits("api-page.html"), support::hits("api-ping"));
    ensure((doc1, api1) == (doc0, api0), format!("looking at the copy sent requests to the site: document {doc0}->{doc1}, API {api0}->{api1}"))?;
    let warm = e.ctl.prewarm_targets();
    ensure(warm.created == 0, format!("a hidden page was opened for the copy: {warm:?}"))?;
    // 링크가 아닌 곳을 눌러 되살린다
    e.click(&a, 900.0, 600.0).await;
    ensure(wait_for(10000, || async { e.is_orig(&a, "api-page.html").await }).await, "did not revive after a click")?;
    ensure(wait_for(5000, || async { support::hits("api-ping") > api1 }).await, "the revived page did not call its API")?;
    sleep(1500).await;
    let (doc2, api2) = (support::hits("api-page.html"), support::hits("api-ping"));
    ensure((doc2, api2) == (doc1 + 1, api1 + 1), format!("reviving loaded the page more than once: document {doc1}->{doc2}, API {api1}->{api2}"))?;
    Ok(format!("document {doc0}/{doc1}/{doc2}, API {api0}/{api1}/{api2} (opened / copy viewed 4 s / revived)"))
}

/// 동결 화면의 링크를 눌러 이동, mailto 포함
async fn frozen_link_click(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("long.html").await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(800).await;
    let hrefs = e.eval(&a, "[...document.querySelectorAll('a.l')].map(a => a.getAttribute('href'))").await;
    let list = hrefs.as_array().cloned().unwrap_or_default();
    ensure(list.iter().any(|h| h == &json!(e.orig("plain.html"))), format!("plain link missing: {list:?}"))?;
    ensure(list.iter().any(|h| h == &json!("mailto:a@b.c")), "mailto link missing")?;
    ensure(!list.iter().any(|h| h.as_str().is_some_and(|s| s.starts_with("javascript:"))), "javascript link leaked")?;
    e.click_at(&a, "(() => { const r = document.querySelector('a.l[href$=\"plain.html\"]').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()").await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "plain.html").await }).await, format!("link did not navigate: {}", e.url_of(&a).await))?;
    Ok(format!("{} link anchors", list.len()))
}

async fn typed_then_frozen(e: &Env, path: &str, click_expr: &str) -> Result<FreezeOutcome, String> {
    let a = e.open(path).await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, click_expr).await;
    e.type_text(&a, "hello").await;
    sleep(300).await;
    Ok(e.freeze_after_hiding(&a).await)
}

fn center(sel: &str, dy: i32) -> String {
    format!("(() => {{ const r = {sel}.getBoundingClientRect(); return {{ x: r.left + Math.min(r.width / 2, 40), y: r.top + Math.min(r.height / 2, 40) + {dy} }}; }})()")
}

/// 입력 중인 폼 가드: iframe·srcdoc·about:blank·shadow·두 폼, 그리고 입력 없는 대조군
async fn guards_forms(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    let cases: [(&str, &str, String); 8] = [
        ("control plain (no input)", "plain.html", String::new()),
        ("same-origin iframe textarea", "iframe-same.html", center("document.getElementById('f')", 0)),
        ("srcdoc iframe textarea", "iframe-srcdoc.html", center("document.getElementById('f')", 0)),
        ("about:blank document.write iframe", "iframe-blank.html", center("document.getElementById('f')", 0)),
        ("open shadow input", "shadow-open.html", center("document.getElementById('host')", 0)),
        ("closed shadow contenteditable", "shadow-closed.html", center("document.getElementById('host')", 0)),
        ("two forms: typed in A, submit B", "two-forms.html", center("document.getElementById('ia')", -30)),
        ("cross-site iframe (OOPIF) textarea", "iframe-cross.html", center("document.getElementById('f')", 0)),
    ];
    for (name, path, click) in cases {
        let e = Env::new(fx, |_| {}).await;
        if path == "plain.html" {
            let a = e.open(path).await;
            let out = e.freeze_after_hiding(&a).await;
            frozen_info(&out).map_err(|m| format!("{name}: {m}"))?;
            notes.push(format!("{name}: frozen"));
            continue;
        }
        if path == "iframe-cross.html" {
            sleep(1500).await; // 다른 프로세스 iframe 세션이 붙을 시간
        }
        let out = if path == "two-forms.html" {
            let a = e.open(path).await;
            e.ctl.activate(&a).await.map_err(err)?;
            sleep(300).await;
            e.click_at(&a, &center("document.getElementById('ia')", 0)).await;
            e.type_text(&a, "hello").await;
            // 폼 B의 전송 버튼을 누른다(preventDefault)
            e.click_at(&a, "(() => { const r = document.getElementById('sb').getBoundingClientRect(); return { x: r.left + 10, y: r.top + 10 }; })()").await;
            sleep(300).await;
            e.freeze_after_hiding(&a).await
        } else {
            typed_then_frozen(&e, path, &click).await?
        };
        ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("{name}: expected FormInput, got {out:?}"))?;
        notes.push(format!("{name}: kept"));
    }
    Ok(notes.join("; "))
}

/// 탭 속성 가드: 고정·소리·카메라·제외 도메인·http 아님·활성
async fn guards_flags(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.never_freeze = vec!["localhost".into()]).await;
    let a = e.open("plain.html").await;
    let b = e.open("blank.html").await; // b가 활성
    let mut notes = Vec::new();
    let mut expect = |name: &str, out: FreezeOutcome, sk: Skip| -> Result<(), String> {
        ensure(out == FreezeOutcome::Skipped(sk), format!("{name}: got {out:?}"))?;
        notes.push(name.to_string());
        Ok(())
    };
    e.ctl.set_pinned(&a, true);
    expect("pinned", e.ctl.freeze_now(&a).await, Skip::Pinned)?;
    e.ctl.set_pinned(&a, false);
    e.ctl.set_audible(&a, true);
    expect("audible", e.ctl.freeze_now(&a).await, Skip::Audible)?;
    e.ctl.set_audible(&a, false);
    e.ctl.set_capturing(&a, true);
    expect("capturing", e.ctl.freeze_now(&a).await, Skip::Capturing)?;
    e.ctl.set_capturing(&a, false);
    expect("active tab", e.ctl.freeze_now(&b).await, Skip::Active)?;
    let n = e.open_url(&e.fx.alt_url("plain.html")).await;
    e.open("blank.html").await;
    expect("never-freeze domain", e.ctl.freeze_now(&n).await, Skip::NeverDomain)?;
    let about = e.ctl.list_tabs().into_iter().find(|t| t.url == "about:blank").map(|t| t.id);
    if let Some(id) = about {
        expect("not http (about:blank)", e.ctl.freeze_now(&id).await, Skip::NotHttp)?;
    }
    Ok(notes.join(", "))
}

/// 핀 상태는 크로미움이 탭 대상(`embedderData.tabPinned`)으로 알려 주는 값을 따른다: 손으로 true를 넣어도 주기 작업이 실제 값으로 되돌린다
async fn pins_follow_tab_targets(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto = true;
        s.live_recent = 10;
    })
    .await;
    let a = e.open("plain.html").await;
    e.open("blank.html").await;
    e.ctl.set_pinned(&a, true);
    ensure(e.tab(&a).is_some_and(|t| t.pinned), "manual pin was not set")?;
    let synced = wait_for(8000, || async { e.tab(&a).is_some_and(|t| !t.pinned) }).await;
    ensure(synced, "pin was not synced from the tab target")?;
    Ok("tabPinned=false from the tab target cleared a manual pin (matched by url)".into())
}

/// 미리 그리는 페이지(speculation rules prerender)는 탭으로 보이지 않고, 그 주소로 가서 활성화되면 탭은 닫히지 않고 이어진다
/// (대상 id가 바뀌면 바뀐 id로 이어 주고 닫힘으로 적지 않는다). 이 Chrome이 미리 그리기를 시작하지 않으면 그 이유와 함께 건너뛴다:
/// 2026-11 헤드리스 Chrome for Testing은 컨트롤러가 붙은 탭에서 `PrerenderingDisabledByDevTools`로 미리 그리지 않았다(`Page.setPrerenderingAllowed`로도 풀리지 않음).
/// 짝짓기 규칙 자체는 가짜 브라우저 시험(`prerender::tests`)이 두 순서 모두 본다.
async fn prerender_targets_are_not_tabs_and_activation_keeps_the_tab(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut rx = e.cdp.subscribe();
    let a = e.open("prerender.html").await;
    let before = e.ctl.list_tabs().len();
    let s = e.session(&a).await;
    let _ = e.cdp.page(&s, "Preload.enable", json!({})).await;
    e.eval(&a, "location.reload()").await;
    let mut why = Vec::new();
    let end = std::time::Instant::now() + Duration::from_secs(3);
    while let Ok(Ok(ev)) = tokio::time::timeout(end.saturating_duration_since(std::time::Instant::now()), rx.recv()).await {
        if ev.method == "Preload.prerenderStatusUpdated" && ev.params["status"] == "Failure" {
            why.push(ev.params.get("prerenderStatus").map(|v| v.to_string()).unwrap_or_default());
        }
    }
    let prerender = || async {
        let r = e.cdp.browser("Target.getTargets", json!({})).await.ok()?;
        r["targetInfos"].as_array()?.iter().find(|t| t["subtype"] == "prerender").and_then(|t| t["targetId"].as_str().map(String::from))
    };
    let mut pr = None;
    for _ in 0..60 {
        pr = prerender().await;
        if pr.is_some() {
            break;
        }
        sleep(100).await;
    }
    let Some(pr) = pr else { return Ok(format!("this Chrome did not start a prerender ({}); skipped", why.join(", "))) };
    sleep(500).await;
    ensure(e.ctl.list_tabs().len() == before && e.tab(&pr).is_none(), format!("the prerendering page {pr} was listed as a tab"))?;
    e.eval(&a, "document.getElementById('go').click()").await;
    let ok = wait_for(8000, || async { e.ctl.list_tabs().iter().any(|t| t.url.ends_with("/plain.html") && t.attached) }).await;
    ensure(ok, format!("the tab did not continue on the prerendered page: {:?}", e.ctl.list_tabs().iter().map(|t| (t.id.clone(), t.url.clone())).collect::<Vec<_>>()))?;
    let (tabs, renamed) = e.ctl.list_tabs_synced();
    ensure(tabs.len() == before, format!("{} tabs after activation, {before} before", tabs.len()))?;
    let now = e.ctl.current_id(&a);
    ensure(tabs.iter().any(|t| t.id == now && t.url.ends_with("/plain.html")), format!("the old id {a} does not lead to the tab ({now})"))?;
    ensure(!e.ctl.was_closed(&a) || now == a, "the swapped tab was recorded as closed")?;
    Ok(format!("prerender {pr} hidden; after activation the tab continues as {now} (renamed {renamed:?})"))
}

/// 캡처하는 사이 사용자가 탭으로 돌아오면 깨끗이 포기한다(복사본 삭제, 탭은 그대로)
async fn abort_when_activated(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("tall.html").await;
    e.open("blank.html").await;
    let ctl = e.ctl.clone();
    let id = a.clone();
    let freezing = tokio::spawn(async move { ctl.freeze_now(&id).await });
    sleep(250).await;
    e.ctl.activate(&a).await.map_err(err)?;
    let out = freezing.await.map_err(err)?;
    ensure(out == FreezeOutcome::Skipped(Skip::BecameActive), format!("outcome {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "tall.html").await, "tab was replaced anyway")?;
    ensure(e.ctl.copy_bytes() == 0, "copy left behind")?;
    let left = std::fs::read_dir(e.data.join("copies")).map(|d| d.flatten().filter(|f| f.path().is_dir()).count()).unwrap_or(0);
    ensure(left == 0, format!("{left} copy folder(s) left on disk"))?;
    Ok("freeze aborted on activation; no copy left in the index or on disk".into())
}

/// 동결이 시작된 뒤(순서를 기다리는 사이나 캡처 중)에 에이전트가 탭을 잡으면 포기하고, 잡힌 동안은 계속 포기한다
async fn abort_when_busy_after_start(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("tall.html").await;
    e.open("blank.html").await;
    let ctl = e.ctl.clone();
    let id = a.clone();
    let freezing = tokio::spawn(async move { ctl.freeze_now(&id).await });
    sleep(250).await;
    e.ctl.mark_busy(&a, 60_000);
    let out = freezing.await.map_err(err)?;
    ensure(out == FreezeOutcome::Skipped(Skip::Busy), format!("outcome {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "tall.html").await, "tab was replaced anyway")?;
    ensure(e.ctl.copy_bytes() == 0, "copy left behind")?;
    let again = e.ctl.freeze_now(&a).await;
    ensure(again == FreezeOutcome::Skipped(Skip::Busy), format!("a queued freeze on a busy tab: {again:?}"))?;
    Ok("freeze that started before the busy lease gave up without leaving a copy; a new one is refused while busy".into())
}

/// 마지막 검사와 교체 사이(주입한 지연 동안)에 에이전트가 탭을 잡으면 교체하지 않는다. 잡은 시간이 이미 끝났어도 그 동결은 포기한다
async fn abort_when_leased_before_replace(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("plain.html").await;
    e.open("blank.html").await;
    e.ctl.inject_freeze_delay(2500);
    let ctl = e.ctl.clone();
    let id = a.clone();
    let freezing = tokio::spawn(async move { ctl.freeze_now(&id).await });
    // 캡처·저장이 끝나고 지연에 들어간 뒤
    sleep(1500).await;
    ensure(e.ctl.copy_bytes() > 0, "the freeze should have saved its copy before the delay")?;
    e.ctl.mark_busy(&a, 100);
    let out = freezing.await.map_err(err)?;
    ensure(out == FreezeOutcome::Skipped(Skip::Busy), format!("outcome {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "plain.html").await, "tab was replaced anyway")?;
    ensure(e.ctl.copy_bytes() == 0, "copy left behind")?;
    // 잡은 시간이 지나고 지연을 없애면 같은 탭이 동결된다(포기가 계속 남지 않는다)
    e.ctl.inject_freeze_delay(0);
    sleep(300).await;
    frozen_info(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after the lease ended: {m}"))?;
    Ok("a lease taken during the last wait before the replace (even a short one that ended) aborts that freeze; the next one succeeds".into())
}

/// `target=_blank` 링크로 연 새 탭(암묵적 `noopener`: 다른 프로세스에서 새로 뜬다)은 도구가 문서의 첫 스크립트보다 먼저 깔린 채로 곧바로 그려진다.
/// 예전에는 도구를 심는 명령의 답을 하나씩 기다렸는데, 이런 페이지는 출발하기 전에는 `Page.enable`에 답하지 않아 출발 한도(`RESUME_BOUND`, 1.2초)를 꼬박 멈춰 섰다
/// (첫 그림 약 1240ms, 크롬만으로는 약 60ms). 첫 스크립트가 격리 세계의 탐침에 도구(`TRACKER`, `VIS_HOOK`)가 이 문서에 깔렸는지 묻는다.
async fn a_target_blank_new_tab_has_its_hooks_before_its_first_script(fx: &Arc<Fixtures>) -> Res {
    let probe = "addEventListener('trprobe', (e) => { if (globalThis.__trBase && globalThis.__trDoc === document && globalThis.__trVisOn) e.preventDefault(); }, true);";
    let e = Env::new(fx, |s| s.page_scripts = vec![probe.into()]).await;
    let a = e.open("plain.html?opener").await;
    e.ctl.activate(&a).await.map_err(err)?;
    let epoch_ms = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
    let mut paints = Vec::new();
    for i in 0..3 {
        let url = e.fx.url(&format!("noopener-child.html?n={i}"));
        e.eval(&a, &format!("(() => {{ const l = document.createElement('a'); l.href = {url:?}; l.target = '_blank'; l.textContent = 'open'; l.style = 'position:fixed;left:0;top:0;width:300px;height:100px;display:block;z-index:9'; document.body.append(l); }})()")).await;
        let t0 = epoch_ms();
        e.click(&a, 50.0, 50.0).await;
        let find = || e.ctl.list_tabs().into_iter().find(|t| t.url == url).map(|t| t.id);
        ensure(wait_for(10_000, || async { find().is_some() }).await, format!("open {i}: the link opened no tab"))?;
        let child = find().unwrap_or_default();
        ensure(wait_for(10_000, || async { e.eval(&child, "!!window.__fcp").await == json!(true) }).await, format!("open {i}: the new tab never painted"))?;
        ensure(e.eval(&child, "window.__hooked").await == json!(true), format!("open {i}: the page's first script ran before the hooks were in place"))?;
        let fcp = e.eval(&child, "window.__fcp").await.as_f64().unwrap_or(f64::MAX);
        paints.push(fcp - t0);
        e.cdp.browser("Target.closeTarget", json!({ "targetId": child })).await.map_err(err)?;
        sleep(200).await;
    }
    // 출발 한도(1200ms)의 절반보다 훨씬 빨라야 한다
    ensure(paints.iter().all(|ms| *ms < 600.0), format!("first paint after the click took {paints:?} ms"))?;
    Ok(format!("hooks were in place before the first script in 3/3 new tabs; first paint {:?} ms after the click", paints.iter().map(|m| m.round()).collect::<Vec<_>>()))
}

/// 도구가 늦게 심긴 팝업(느린 붙이기 때문에 먼저 출발)은 동결하지 않고, 다음 이동부터는 도구가 처음부터 돌아 일반 규칙을 따른다.
/// 소리는 페이지 밖에서 보므로 늦게 붙어도 놓치지 않는다(입력 추적기만 늦는다).
async fn late_hook_popup_is_not_frozen(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &["--autoplay-policy=no-user-gesture-required"], |_| {}).await;
    e.ctl.inject_prepare_delay(2600);
    let a = e.ctl.open(&e.orig("audio-early.html"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    ensure(wait_for(10000, || async { e.eval(&a, "window.ctx ? ctx.state : ''").await == json!("running") }).await, "the popup's AudioContext never started")?;
    // 사용자가 도구가 붙기 전에 문서를 만졌다(도구는 2.6초 뒤에야 붙는다): 그 사이에 친 글을 알 수 없어 표시가 남는다
    e.ctl.activate(&a).await.map_err(err)?;
    e.click(&a, 200.0, 200.0).await;
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| t.attached) }).await, "the popup never got its hooks")?;
    ensure(e.ctl.hooks_late(&a), "a touched tab resumed before its hooks were confirmed must be marked")?;
    // 도구는 컨텍스트가 만들어진 뒤에 심겼지만, Web Audio는 페이지 밖에서 보므로 그래도 보인다
    let seen = tabripple_core::sense::audio_running(&e.cdp, &e.session(&a).await).await.map_err(err)?;
    ensure(seen, "the context made before the hooks is not seen from outside")?;
    e.open("blank.html").await;
    let first = e.ctl.freeze_now(&a).await;
    ensure(first == FreezeOutcome::Skipped(Skip::Media), format!("audible popup with late hooks: {first:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "audio-early.html").await, "popup was replaced")?;
    // 다음 주 프레임 이동: 도구가 처음부터 돌고 표시가 풀린다
    let s = e.session(&a).await;
    e.cdp.page(&s, "Page.navigate", json!({ "url": e.orig("audio-early.html") })).await.map_err(err)?;
    ensure(wait_for(10000, || async { !e.ctl.hooks_late(&a) }).await, "the mark stayed after a new document")?;
    ensure(wait_for(10000, || async { e.eval(&a, "document.readyState + (window.ctx ? ctx.state : '')").await == json!("completerunning") }).await, "the audio did not restart after navigation")?;
    e.open("blank.html").await;
    let second = e.ctl.freeze_now(&a).await;
    // 실행 중인 Web Audio는 소리가 나는 것으로 본다(`Skip::Media`)
    ensure(second == FreezeOutcome::Skipped(Skip::Media), format!("after navigation the hook sees the audio: {second:?}"))?;
    Ok("late-hook popup the user touched before the hooks, with running Web Audio: not frozen (Media from outside); after its next navigation the hook catches the audio (Media)".into())
}

/// 도구가 늦게 붙은 탭(`hooks_late`)이 영영 얼지 않던 것: 도구가 붙을 때까지 사용자가 문서를 만지지 않았으면 도구가 붙기 전에 친 글이 있을 수 없으므로
/// 표시가 곧바로 풀리고 보통 탭처럼 동결된다. 만졌다면 그 사이에 친 글을 알 수 없어 보이는 글 칸에 글이 있는 동안만 막는다(칸이 비어 있으면 동결된다).
async fn late_hooks_do_not_block_forever(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // 만지지 않았다: 도구가 붙으면 표시가 풀리고 동결된다
    let e = Env::new(fx, |_| {}).await;
    e.ctl.inject_prepare_delay(2600);
    let a = e.ctl.open(&e.orig("late-form.html"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| t.attached) }).await, "the tab never got its hooks")?;
    ensure(wait_for(5000, || async { !e.ctl.hooks_late(&a) }).await, "the mark stayed on a document nobody touched before its hooks")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("untouched late-hook tab: {m}"))?;
    notes.push("untouched late-hook tab: mark cleared, frozen");
    drop(e);

    // 도구가 붙기 전에 칸에 글을 썼다: 막는다
    let e = Env::new(fx, |_| {}).await;
    e.ctl.inject_prepare_delay(3200);
    let a = e.ctl.open(&e.orig("late-form.html"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    sleep(1800).await;
    e.ctl.activate(&a).await.map_err(err)?;
    e.click_at(&a, &center_of("t")).await;
    e.type_text(&a, "typed before the hooks").await;
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| t.attached) }).await, "the tab never got its hooks")?;
    ensure(e.ctl.hooks_late(&a), "a document the user typed in before its hooks must stay marked")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("text typed before the hooks: {out:?}"))?;
    ensure(e.eval(&a, "document.getElementById('t').value").await == json!("typed before the hooks"), "the typed text changed")?;
    notes.push("text typed before the hooks: kept");
    drop(e);

    // 도구가 붙기 전에 문서를 눌렀지만 칸은 비어 있다: 이전에는 영영 막혔다
    let e = Env::new(fx, |_| {}).await;
    e.ctl.inject_prepare_delay(3200);
    let a = e.ctl.open(&e.orig("late-form.html"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    sleep(1800).await;
    e.ctl.activate(&a).await.map_err(err)?;
    e.click(&a, 600.0, 300.0).await;
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| t.attached) }).await, "the tab never got its hooks")?;
    ensure(e.ctl.hooks_late(&a), "a touched document must stay marked")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("touched late-hook tab with an empty box: {m}"))?;
    notes.push("touched before the hooks, box empty: frozen");
    Ok(notes.join("; "))
}

/// 도구가 늦게 붙은 문서에서 사용자가 도구가 붙기 전에 쓴 글은 어떤 칸이든 지킨다: 서식 편집기(contenteditable)에 쓴 글도, 글 칸에 쓴 뒤 도구가 붙고 나서 그 칸을 다시 눌러
/// 그때 값이 처음 값으로 적힌 경우도(늦게 붙은 도구의 처음 값은 깨끗하다는 증거가 못 된다) 입력 중이다.
async fn late_documents_keep_user_text_the_hooks_never_saw(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // 도구가 붙기 전에 서식 편집기에 글을 썼다
    let e = Env::new(fx, |_| {}).await;
    e.ctl.inject_prepare_delay(3200);
    let a = e.ctl.open(&e.orig("late-editor.html"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    sleep(1800).await;
    e.ctl.activate(&a).await.map_err(err)?;
    e.click_at(&a, &center_of("ce")).await;
    e.type_text(&a, "written in the editor").await;
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| t.attached) }).await, "the tab never got its hooks")?;
    ensure(e.ctl.hooks_late(&a), "a document the user typed in before its hooks must stay marked")?;
    ensure(e.eval(&a, "document.getElementById('ce').textContent").await == json!("written in the editor"), "the editor text is not there")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("rich-text editor typed in before the hooks: {out:?}"))?;
    ensure(e.eval(&a, "document.getElementById('ce').textContent").await == json!("written in the editor"), "the editor text changed")?;
    notes.push("contenteditable typed in before the hooks: kept");
    drop(e);

    // 도구가 붙기 전에 글 칸에 글을 쓰고, 도구가 붙은 뒤 그 칸을 다시 눌렀다(그때 값이 처음 값으로 적힌다)
    let e = Env::new(fx, |_| {}).await;
    e.ctl.inject_prepare_delay(3200);
    let a = e.ctl.open(&e.orig("late-editor.html"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    sleep(1800).await;
    e.ctl.activate(&a).await.map_err(err)?;
    e.click_at(&a, &center_of("ta")).await;
    e.type_text(&a, "typed before the hooks").await;
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| t.attached) }).await, "the tab never got its hooks")?;
    ensure(e.ctl.hooks_late(&a), "a document the user typed in before its hooks must stay marked")?;
    sleep(300).await;
    e.click_at(&a, &center_of("ta")).await;
    sleep(200).await;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("text area typed in before the hooks, clicked again after: {out:?}"))?;
    ensure(e.eval(&a, "document.getElementById('ta').value").await == json!("typed before the hooks"), "the typed text changed")?;
    notes.push("text area typed in before the hooks, then clicked again: kept");
    drop(e);

    // 대조: 도구가 붙기 전에 문서를 눌렀을 뿐 어느 칸도 비어 있으면 동결된다
    let e = Env::new(fx, |_| {}).await;
    e.ctl.inject_prepare_delay(3200);
    let a = e.ctl.open(&e.orig("late-editor.html"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    sleep(1800).await;
    e.ctl.activate(&a).await.map_err(err)?;
    e.click(&a, 600.0, 400.0).await;
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| t.attached) }).await, "the tab never got its hooks")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("late editor with empty fields: {m}"))?;
    notes.push("empty editor and text area: frozen");
    Ok(notes.join("; "))
}

/// 도구가 늦게 붙은 문서에서 사용자가 도구가 붙기 전에 쓴 글을 도구가 붙은 뒤 모두 지웠다(글 칸을 다시 눌러 처음 값이 적힌 뒤 모두 선택하고 지움):
/// 비어 있다는 이유로 깨끗하게 보지 않고 입력 중으로 지킨다(지운 것도 사용자의 변경이다).
async fn late_documents_keep_a_cleared_field_as_a_change(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    e.ctl.inject_prepare_delay(3200);
    let a = e.ctl.open(&e.orig("late-editor.html"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    sleep(1800).await;
    e.ctl.activate(&a).await.map_err(err)?;
    e.click_at(&a, &center_of("ta")).await;
    e.type_text(&a, "typed before the hooks").await;
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| t.attached) }).await, "the tab never got its hooks")?;
    ensure(e.ctl.hooks_late(&a), "a document the user typed in before its hooks must stay marked")?;
    sleep(300).await;
    e.click_at(&a, &center_of("ta")).await;
    sleep(200).await;
    e.eval(&a, "document.getElementById('ta').select()").await;
    e.backspace(&a).await;
    ensure(e.eval(&a, "document.getElementById('ta').value").await == json!(""), "the text area was not cleared")?;
    sleep(200).await;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("text area cleared by the user after the hooks attached late: {out:?}"))?;
    Ok("late document: a populated text area the user cleared is kept as a change".into())
}

/// 페이지 밖에서 보는 미디어 요소: 도구 없이(붙기 전에) 재생을 시작한 문서 속 `<audio>`와 문서에 붙지 않은 `new Audio()`를 모두 알아보고,
/// 멈춘 것은 막지 않는다. 페이지 세계에는 아무것도 심지 않는다.
async fn media_seen_from_outside(fx: &Arc<Fixtures>) -> Res {
    let chrome = Chrome::launch(&["--autoplay-policy=no-user-gesture-required"]);
    let cdp = Cdp::start(connect_ws(&chrome.ws_url).await.map_err(err)?);
    let t = cdp.browser("Target.createTarget", json!({ "url": fx.url("plain.html") })).await.map_err(err)?;
    let tid = t["targetId"].as_str().ok_or("no target")?.to_string();
    let r = cdp.browser("Target.attachToTarget", json!({ "targetId": tid, "flatten": true })).await.map_err(err)?;
    let s = r["sessionId"].as_str().ok_or("no session")?.to_string();
    let ev = |expr: &str| {
        let (cdp, s, expr) = (cdp.clone(), s.clone(), expr.to_string());
        async move { cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true, "userGesture": true })).await.ok().and_then(|r| r.pointer("/result/value").cloned()) }
    };
    ensure(wait_for(10000, || async { ev("document.readyState").await == Some(json!("complete")) }).await, "page not loaded")?;
    // 도구 없이 두 소리를 시작한다: 문서에 붙은 <audio>와, 붙지 않은 new Audio()
    let wav = "data:audio/wav;base64,UklGRkQDAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YSADAACAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgA==";
    let started = ev(&format!("(async () => {{ const mk = () => {{ const a = new Audio('{wav}'); a.loop = true; return a; }}; const b = mk(); document.body.append(b); window.__b = b; window.__a = mk(); await b.play(); await window.__a.play(); return !b.paused && !window.__a.paused }})()")).await;
    ensure(started == Some(json!(true)), format!("the two sounds did not start: {started:?}"))?;
    let media = || async { tabripple_core::page::scan_session(&cdp, &s, false).await.ok().map(|g| g.media) };
    ensure(media().await == Some(true), "the two playing elements were not seen")?;
    ev("window.__b.pause()").await;
    ensure(media().await == Some(true), "the detached new Audio() that is still playing was not seen")?;
    ev("window.__a.pause()").await;
    ensure(media().await == Some(false), "paused media still blocks")?;
    ev("window.__b.play().then(() => true)").await;
    ensure(media().await == Some(true), "the attached element playing again was not seen")?;
    ev("window.__b.pause()").await;
    ensure(media().await == Some(false), "paused media still blocks")?;
    let _ = cdp.browser("Target.closeTarget", json!({ "targetId": tid })).await;
    Ok("media that started before any hook (attached and detached new Audio()) is seen from outside; paused media does not block".into())
}

/// 같은 프로세스 iframe 안에서 문서에 붙이지 않은 `new Audio()`가 재생 중이어도 동결하지 않고, 멈추면 동결한다.
async fn iframe_detached_audio_blocks(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &["--autoplay-policy=no-user-gesture-required"], |_| {}).await;
    let a = e.open("iframe-audio.html").await;
    let s = e.session(&a).await;
    let ev = |expr: &str| {
        let (cdp, s, expr) = (e.cdp.clone(), s.clone(), expr.to_string());
        async move { cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true, "userGesture": true })).await.ok().and_then(|r| r.pointer("/result/value").cloned()) }
    };
    ensure(wait_for(10000, || async { ev("document.getElementById('f').contentDocument?.readyState").await == Some(json!("complete")) }).await, "iframe not loaded")?;
    let started = ev("document.getElementById('f').contentWindow.start()").await;
    ensure(started == Some(json!(true)), format!("the embedded audio did not start: {started:?}"))?;
    let media = || async { tabripple_core::page::scan_session(&e.cdp, &s, true).await.ok().map(|g| g.media) };
    ensure(media().await == Some(true), "the detached new Audio() inside the iframe was not seen")?;
    e.open("blank.html").await;
    let first = e.ctl.freeze_now(&a).await;
    ensure(first == FreezeOutcome::Skipped(Skip::Media), format!("iframe audio: {first:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "iframe-audio.html").await, "tab was replaced")?;
    ev("document.getElementById('f').contentWindow.__a.pause()").await;
    ensure(media().await == Some(false), "paused iframe audio still blocks")?;
    frozen_info(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after pausing the iframe audio: {m}"))?;
    Ok("detached new Audio() inside a same-process iframe blocks freezing; paused does not".into())
}

/// 큰 힙과 같은 프로세스 iframe 스무 개가 있는 무거운 페이지: 힙을 훑는 검사가 프레임마다 돌지 않아야 가드가 제한 시간(4초) 안에 끝나고 탭이 동결된다.
async fn heavy_iframes_freeze(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("heavy-frames.html").await;
    let s = e.session(&a).await;
    let frames = || async { tabripple_core::page::frame_ids(&e.cdp, &s).await.map(|f| f.len()).unwrap_or(0) };
    ensure(wait_for(20000, || async { frames().await == 21 && e.eval(&a, "[...document.querySelectorAll('iframe')].every((f) => f.contentDocument?.readyState === 'complete')").await == json!(true) }).await, "iframes not loaded")?;
    e.open("blank.html").await;
    let t0 = Instant::now();
    let g = tabripple_core::page::scan_session(&e.cdp, &s, true).await.map_err(err)?;
    let guard_ms = t0.elapsed().as_millis();
    ensure(!g.media, "an empty page counts as playing")?;
    ensure(guard_ms < 3000, format!("the guard took {guard_ms} ms, too close to the 4 s deadline"))?;
    let t1 = Instant::now();
    let out = e.ctl.freeze_now(&a).await;
    let total_ms = t1.elapsed().as_millis();
    frozen_info(&out).map_err(|m| format!("heavy page: {m} (guard {guard_ms} ms)"))?;
    Ok(format!("guard {guard_ms} ms, whole freeze {total_ms} ms with 21 frames and a 1M-object heap"))
}

/// 모든 iframe이 소리를 낼 수 있는 문서(자동 재생이 열려 있다)인 무거운 페이지: 프레임마다 힙을 다 훑을 수 없으니 한도 안에서만 훑고,
/// 다 못 훑으면 알 수 없는 것으로 보아 동결하지 않는다(가드가 제한 시간을 넘겨 실패하지 않고 건너뜀으로 끝난다).
async fn heavy_iframes_unknown_blocks(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &["--autoplay-policy=no-user-gesture-required"], |_| {}).await;
    let a = e.open("heavy-frames.html").await;
    let s = e.session(&a).await;
    ensure(wait_for(20000, || async { e.eval(&a, "[...document.querySelectorAll('iframe')].every((f) => f.contentDocument?.readyState === 'complete')").await == json!(true) }).await, "iframes not loaded")?;
    e.open("blank.html").await;
    let t0 = Instant::now();
    let g = tabripple_core::page::scan_session(&e.cdp, &s, true).await.map_err(err)?;
    let guard_ms = t0.elapsed().as_millis();
    ensure(g.uncertain && !g.media, format!("frames that could not all be checked were treated as silent or as certainly loud: {g:?}"))?;
    ensure(guard_ms < 3800, format!("the guard took {guard_ms} ms, past its budget"))?;
    let out = e.ctl.freeze_now(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::Uncertain), format!("unchecked frames: {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "heavy-frames.html").await, "tab was replaced")?;
    Ok(format!("guard gave up after {guard_ms} ms (unknown blocks for a while), freeze skipped as Uncertain"))
}

/// 캡처 상태를 끝내 확인할 수 없는 탭(큰 문서 편집기에서 힙 훑기가 늘 한도를 넘는 것과 같다)은 한도 시간(`uncertain_ms`)이 지나면 동결된다.
/// 예전에는 캡처를 보지 않는 중간 확인(`changed_since`)이 "깨끗하다"며 세던 시간을 지웠고, 교체 직전 확인이 시간을 처음부터 다시 세며 복사본을 지워
/// 한도마다 캡처하고 지우기를 끝없이 되풀이했다(구글 시트 탭이 140분 넘게 얼지 않았다).
/// 한도는 캡처가 꺼져 있다는 것을 따로 알 때만 지난다: 엔진이 캡처 요청을 알려 주고(앱은 늘 알려 준다) 그 탭은 요청한 적이 없다.
/// 그런 탭은 이제 캡처를 훑지도 않고 곧바로 얼린다(훑기가 렌더러를 죽이는 페이지가 있다: `Inner::heap_scan`). 한도가 지나는 흐름은 `freeze_tests`가 본다.
/// 카메라·마이크를 요청한 적이 있는 탭(트랙만 쥐고 녹음하는 탭)은 한도가 지나도 얼리지 않는다.
async fn uncertain_capture_freezes_after_the_limit(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    e.ctl.tune(|t| t.uncertain_ms = 2_000);
    e.ctl.set_capture_signal(true);
    let rec = e.open("capture-trap.html?recorder").await;
    e.ctl.note_capture_request(&rec);
    // 사용자가 건드린 문서라야 캡처를 훑는다(`sense::FRAME_HINT`)
    e.click(&rec, 200.0, 200.0).await;
    let a = e.open("capture-trap.html").await;
    let s = e.session(&a).await;
    e.ctl.activate(&a).await.map_err(err)?;
    e.click(&a, 200.0, 200.0).await;
    sleep(200).await;
    let g = tabripple_core::page::scan_session(&e.cdp, &s, true).await.map_err(err)?;
    ensure(g.uncertain && !g.media && !g.dirty, format!("the fixture should leave capture unknown and nothing else: {g:?}"))?;
    // 엔진이 캡처 요청을 모두 알려 주고 이 탭은 요청한 적이 없다: 캡처 스트림이 있을 수 없으니 힙을 훑지 않고(훑기가 렌더러를 죽이는 페이지가 있다) 바로 얼린다
    let first = e.freeze_after_hiding(&a).await;
    frozen_info(&first).map_err(|m| format!("a tab that never asked for capture: {m}"))?;
    ensure(e.tab(&a).is_some_and(|t| t.frozen), "the tab is not frozen")?;
    let rec_first = e.ctl.freeze_now(&rec).await;
    ensure(rec_first == FreezeOutcome::Skipped(Skip::Uncertain), format!("recorder before the limit: {rec_first:?}"))?;
    sleep(2_500).await;
    let rec_out = e.ctl.freeze_now(&rec).await;
    ensure(rec_out == FreezeOutcome::Skipped(Skip::Uncertain), format!("a tab that asked for capture was not kept past the limit: {rec_out:?}"))?;
    ensure(e.tab(&rec).is_some_and(|t| !t.frozen), "the recorder tab was frozen")?;
    Ok("capture unknown: a tab that never asked for capture freezes without a heap scan; a tab that asked stays unfrozen (Uncertain) past the limit".into())
}

/// 기본 자동 재생 정책에서는 사용자가 iframe 안을 누르기 전까지 그 안의 `new Audio()`가 소리를 낼 수 없어 힙을 훑지 않고,
/// 누른 뒤 재생하면 붙지 않은 요소도 동결을 막는다.
async fn iframe_audio_after_click_blocks(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("iframe-audio.html").await;
    let s = e.session(&a).await;
    let ev = |expr: &str| {
        let (cdp, s, expr) = (e.cdp.clone(), s.clone(), expr.to_string());
        async move { cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true })).await.ok().and_then(|r| r.pointer("/result/value").cloned()) }
    };
    ensure(wait_for(10000, || async { ev("document.getElementById('f').contentDocument?.readyState").await == Some(json!("complete")) }).await, "iframe not loaded")?;
    let media = || async { tabripple_core::page::scan_session(&e.cdp, &s, true).await.ok().map(|g| g.media) };
    let early = ev("document.getElementById('f').contentWindow.start()").await;
    ensure(early != Some(json!(true)), "the embedded audio played without any user action")?;
    ensure(media().await == Some(false), "silent iframe counts as playing")?;
    e.click_at(&a, "(() => { const r = document.getElementById('f').getBoundingClientRect(); return { x: r.left + 20, y: r.top + 20 }; })()").await;
    let started = ev("document.getElementById('f').contentWindow.start()").await;
    ensure(started == Some(json!(true)), format!("the embedded audio did not start after the click: {started:?}"))?;
    ensure(media().await == Some(true), "the detached new Audio() played after a click was not seen")?;
    e.open("blank.html").await;
    let first = e.ctl.freeze_now(&a).await;
    ensure(first == FreezeOutcome::Skipped(Skip::Media), format!("iframe audio after a click: {first:?}"))?;
    Ok("default autoplay policy: silent until the iframe is clicked, then the detached new Audio() blocks freezing".into())
}

/// 탭 세션의 자동 붙이기는 워커도 멈춘 채 붙이므로, 컨트롤러가 놓아 주지 않으면 워커가 영영 시작하지 못한다(Apple ID 로그인이 워커의 SRP 계산에서 멈췄다).
/// 전용 워커, 워커 안의 워커, 공유 워커, 그리고 다른 사이트(OOPIF) iframe 안의 워커가 모두 첫 메시지를 보내야 한다.
async fn workers_start(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let tab = e.open("blank.html").await;
    let s = e.session(&tab).await;
    // 사용자가 주소를 쳐서 이동하는 것처럼 같은 탭에서 이동한다(새 탭의 첫 문서는 자동 붙이기가 켜지기 전에 시작할 수 있다)
    let goto = |url: String| {
        let (cdp, s) = (e.cdp.clone(), s.clone());
        async move { cdp.page(&s, "Page.navigate", json!({ "url": url })).await.map_err(err) }
    };
    let state = |expr: &'static str| e.eval(&tab, expr);
    goto(e.orig("worker.html")).await?;
    let main_ok = wait_for(8000, || async {
        let r: Value = serde_json::from_str(state("JSON.stringify(window.__r || {})").await.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
        r["dedicated"] == json!("dedicated") && r["nested"] == json!("nested") && r["shared"] == json!("shared")
    })
    .await;
    let r = state("JSON.stringify(window.__r)").await;
    ensure(main_ok, format!("workers in the tab did not all start: {r}"))?;
    goto(e.orig("worker-cross.html")).await?;
    let frame_ok = wait_for(8000, || async { state("window.__f && window.__f.includes('worker:frame-worker')").await == json!(true) }).await;
    let f = state("JSON.stringify(window.__f)").await;
    ensure(frame_ok, format!("the worker inside the cross-site iframe did not start: {f}"))?;
    // 이동을 거듭해도 새로 만든 워커는 시작한다
    goto(e.orig("worker.html?again")).await?;
    let again = wait_for(8000, || async { state("window.__r && window.__r.dedicated").await == json!("dedicated") }).await;
    let r = state("JSON.stringify([location.href, window.__r])").await;
    ensure(again, format!("a worker created after a second navigation did not start: {r}"))?;
    Ok("dedicated, nested and shared workers in the tab and a dedicated worker in a cross-site iframe all posted their first message".into())
}

/// 공유 워커는 쓰는 탭이 모두 닫히면 끝나고, 그 사이트를 다시 열면 같은 주소로 새로 시작된다. 예전에는 컨트롤러가 공유 워커에 직접 붙었는데,
/// 그 세션은 워커가 끝나도 남고 크로미움은 붙어 있는 공유 워커가 다시 시작되면 디버거를 기다리게 멈춰 세워(`shared_worker_devtools_manager.cc`의 `pause_on_start`)
/// 다시 연 사이트의 공유 워커가 영영 시작하지 못했다.
async fn a_reopened_sites_shared_worker_runs(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    e.open("blank.html").await;
    let first = |id: String| {
        let e = &e;
        async move { wait_for(8000, || async { e.eval(&id, "window.__s").await == json!("shared") }).await }
    };
    let a = e.open("shared-worker.html").await;
    ensure(first(a.clone()).await, format!("the shared worker did not start: {}", e.eval(&a, "window.__s").await))?;
    let shared = || async {
        let r = e.cdp.browser("Target.getTargets", json!({})).await.unwrap_or_default();
        r["targetInfos"].as_array().into_iter().flatten().filter(|t| t["type"] == json!("shared_worker")).count()
    };
    ensure(wait_for(8000, || async { shared().await > 0 }).await, "no shared worker target was listed")?;
    // 쓰는 탭이 닫히면 공유 워커도 끝난다
    e.cdp.browser("Target.closeTarget", json!({ "targetId": a })).await.map_err(err)?;
    ensure(wait_for(10_000, || async { shared().await == 0 }).await, "the shared worker did not end after its only tab closed")?;
    let b = e.open("shared-worker.html").await;
    ensure(first(b.clone()).await, format!("the reopened site's shared worker never started: {}", e.eval(&b, "window.__s").await))?;
    Ok("a shared worker started again when its site was reopened after its last tab closed".into())
}

/// 카메라 스트림이 살아 있으면 동결하지 않고, 끝내면 동결한다(가짜 카메라 장치)
async fn guard_media(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"], |_| {}).await;
    let a = e.open("plain.html").await;
    let s = e.session(&a).await;
    let r = e.cdp.page(&s, "Runtime.evaluate", json!({
        "expression": "navigator.mediaDevices.getUserMedia({ video: true }).then((st) => { window.__st = st; return st.getTracks().length; })",
        "awaitPromise": true, "returnByValue": true, "userGesture": true })).await.map_err(err)?;
    ensure(r.pointer("/result/value") == Some(&json!(1)), format!("getUserMedia failed: {r}"))?;
    e.open("blank.html").await;
    let first = e.ctl.freeze_now(&a).await;
    ensure(first == FreezeOutcome::Skipped(Skip::Media), format!("live camera: {first:?}"))?;
    e.eval(&a, "window.__st.getTracks().forEach((t) => t.stop())").await;
    sleep(300).await;
    frozen_info(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after stopping the camera: {m}"))?;
    Ok("live camera stream blocks freezing; stopped stream does not".into())
}

/// 동결이 시작된 뒤(저장을 마치고 교체를 기다리는 주입 지연 동안)에 카메라 스트림이 시작되면 교체하지 않는다.
/// 스트림은 `<video>`에 붙이지 않고 쥐고만 있다(WebRTC·MediaRecorder처럼): 교체 직전 확인이 힙에서 찾아야 한다.
async fn capture_started_during_freeze(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"], |_| {}).await;
    let a = e.open("plain.html").await;
    e.open("blank.html").await;
    e.ctl.inject_freeze_delay(2500);
    let ctl = e.ctl.clone();
    let id = a.clone();
    let freezing = tokio::spawn(async move { ctl.freeze_now(&id).await });
    // 첫 가드와 마지막 changed_since를 지나 지연에 들어간 뒤
    sleep(1500).await;
    ensure(e.ctl.copy_bytes() > 0, "the freeze should have saved its copy before the delay")?;
    let s = e.session(&a).await;
    let r = e.cdp.page(&s, "Runtime.evaluate", json!({
        "expression": "navigator.mediaDevices.getUserMedia({ video: true }).then((st) => { window.__st = st; return st.getTracks().length; })",
        "awaitPromise": true, "returnByValue": true, "userGesture": true })).await.map_err(err)?;
    ensure(r.pointer("/result/value") == Some(&json!(1)), format!("getUserMedia failed: {r}"))?;
    let out = freezing.await.map_err(err)?;
    ensure(out == FreezeOutcome::Skipped(Skip::Media), format!("capture started during the freeze: {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "plain.html").await, "tab was replaced anyway")?;
    ensure(e.ctl.copy_bytes() == 0, "copy left behind")?;
    ensure(e.eval(&a, "window.__st.getTracks().every((t) => t.readyState === 'live')").await == json!(true), "the stream was killed")?;
    // 끝내면 같은 탭이 동결된다
    e.eval(&a, "window.__st.getTracks().forEach((t) => t.stop())").await;
    e.ctl.inject_freeze_delay(0);
    sleep(300).await;
    frozen_info(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after stopping the camera: {m}"))?;
    Ok("a camera stream that starts while the freeze waits to replace the page aborts that freeze (Media); the next one succeeds after it stops".into())
}

fn center_of(id: &str) -> String {
    center(&format!("document.getElementById('{id}')"), 0)
}

fn button_of(id: &str) -> String {
    format!("(() => {{ const r = document.getElementById('{id}').getBoundingClientRect(); return {{ x: r.left + 10, y: r.top + 10 }}; }})()")
}

/// 리액트 같은 제어 입력(값이 바뀔 때 기본값도 따라 바뀐다)과 미리 채워진 칸을 지운 경우도 입력 중으로 본다
async fn guards_controlled_inputs(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // 사용자가 입력한 제어 입력
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("react-input.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("c")).await;
    e.type_text(&a, "hello").await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('c').defaultValue").await == json!("hello"), "fixture did not sync defaultValue to the value")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("controlled input with typed text: {out:?}"))?;
    notes.push("typed controlled input kept");
    drop(e);

    // 미리 채워진 칸을 지운다(제어 입력이라 기본값도 빈 값이 된다)
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("react-input.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("pre")).await;
    e.eval(&a, "document.getElementById('pre').select()").await;
    e.backspace(&a).await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('pre').value").await == json!(""), "prefilled field was not cleared")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("cleared prefilled field: {out:?}"))?;
    notes.push("cleared prefilled field kept");
    drop(e);

    // 건드리지 않은 같은 페이지는 동결된다
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("react-input.html").await;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("untouched controlled page: {m}"))?;
    notes.push("untouched page frozen");
    Ok(notes.join("; "))
}

/// 다른 문서로 갔다가 뒤로 가기로 돌아온다(새 문서로 다시 열려 크롬이 폼 값을 복원한다: bfcache를 끈 크롬에서만).
async fn go_back_to(e: &Env, id: &str, path: &str) -> Result<(), String> {
    let s = e.session(id).await;
    e.cdp.page(&s, "Page.navigate", json!({ "url": e.fx.url("blank.html") })).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(id, "blank.html").await && e.eval(id, "document.readyState").await == json!("complete") }).await, "did not leave the page")?;
    let h = e.cdp.page(&s, "Page.getNavigationHistory", json!({})).await.map_err(err)?;
    let i = h["currentIndex"].as_u64().unwrap_or(0) as usize;
    e.cdp.page(&s, "Page.navigateToHistoryEntry", json!({ "entryId": h["entries"][i.saturating_sub(1)]["id"] })).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(id, path).await && e.eval(id, "document.readyState").await == json!("complete") }).await, "did not go back")?;
    sleep(600).await; // 복원과 불러온 뒤 스크립트가 끝나고 도구가 붙을 때까지
    Ok(())
}

/// 사용자가 건드린 적 없는 필드: 페이지 스크립트가 맞춘 상태(라디오·선택 상자·숨은 칸)는 입력 중이 아니다.
/// 브라우저가 복원한 값(뒤로 가기)은 입력 중이고, 그런 문서에서도 스크립트가 맞춘 필드는 입력 중이 아니다.
async fn guards_untouched_fields(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // 새로 연 문서: 스크립트가 맞춘 라디오·선택 상자·숨은 칸·DOMContentLoaded 때 채운 칸이 있어도 동결된다
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("script-set-fields.html").await;
    sleep(400).await;
    ensure(
        e.eval(&a, "(() => [document.getElementById('r2').checked, document.getElementById('ver').value, document.getElementById('tok').value, document.getElementById('late').value, !!document.querySelector('select:last-of-type')].join())()").await
            == json!("true,3.15,token,filled by the page,true"),
        "fixture did not set its fields",
    )?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("script-set fields: {m}"))?;
    notes.push("fields set by the page's own script: frozen");
    drop(e);

    // 뒤로 가기로 다시 열린 문서(bfcache를 꺼서 새 문서로 열린다): 크롬이 복원한 글은 입력 중
    let e = Env::with_args(fx, &["--disable-features=BackForwardCache"], |_| {}).await;
    let a = e.open("restore-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("t")).await;
    e.type_text(&a, "hello").await;
    sleep(300).await;
    go_back_to(&e, &a, "restore-form.html").await?;
    ensure(e.eval(&a, "document.getElementById('t').value").await == json!("hello"), "Chrome did not restore the typed text")?;
    ensure(e.eval(&a, "performance.getEntriesByType('navigation')[0].type").await == json!("back_forward"), "not a back_forward document")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("restored typed text: {out:?}"))?;
    notes.push("text restored by going back: kept");
    drop(e);

    // 같은 뒤로 가기 문서에 사용자가 쓴 글이 없으면: 숨은 선택 상자와 불러온 뒤 끼워 넣은 선택 상자는 입력 중이 아니다
    let e = Env::with_args(fx, &["--disable-features=BackForwardCache"], |_| {}).await;
    let a = e.open("restore-form.html").await;
    sleep(400).await;
    go_back_to(&e, &a, "restore-form.html").await?;
    ensure(e.eval(&a, "document.getElementById('late').value + document.getElementById('hid').value + document.getElementById('hr').checked").await == json!("b1.00true"), "fixture selects were not set")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("back_forward document with script-set selects and a hidden radio without a label: {m}"))?;
    notes.push("script-set selects and a label-less hidden radio in a back_forward document: frozen");
    drop(e);

    // 사용자가 쓴 뒤 페이지가 필드를 새로 만들어 상태로 다시 채운 글(Vue `v-if`로 다음 단계에 갔다 돌아온 폼): 입력 중
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("recreated-field.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    // 사용자가 첫 칸에 글을 쓰고 다음 단계로 갔다가 돌아온다
    e.click_at(&a, &center_of("t")).await;
    e.type_text(&a, "typed earlier").await;
    sleep(200).await;
    e.click_at(&a, &center_of("b")).await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('t2').value").await == json!("typed earlier"), "fixture did not re-create the field")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("re-created field refilled after the user typed: {out:?}"))?;
    notes.push("re-created text field after the user typed: kept");
    drop(e);

    // 단추만 눌렀고 어느 칸에도 쓰지 않았다: 사용자 활성만으로는 끼워 넣은 칸의 글이 사용자가 쓴 것이라 할 수 없다
    // (본문이 늦게 오는 문서: 도구가 문서를 불러오는 동안 붙는다. 아주 작은 페이지는 도구가 불러온 뒤에 붙어 입력 중으로 본다: `stealth_tamper`)
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("slow/recreated-field.html?ms=900").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("b")).await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('t2').value").await == json!("typed earlier"), "fixture did not re-create the field (click only)")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("re-created field after a click without typing: {m}"))?;
    notes.push("re-created field after a click without typing: frozen");
    drop(e);

    // 같은 페이지에 사용자가 아무것도 하지 않았으면 끼워 넣은 글 칸은 동결을 막지 않는다
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("recreated-field.html").await;
    sleep(400).await;
    e.eval(&a, "document.getElementById('b').click()").await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('t2').value").await == json!("typed earlier"), "fixture did not re-create the field (script click)")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("re-created field without user activation: {m}"))?;
    notes.push("re-created field without user activation: frozen");
    drop(e);

    // 숨긴 라디오를 보이는 라벨로 고르고 뒤로 가기로 복원된 선택: 입력 중
    let e = Env::with_args(fx, &["--disable-features=BackForwardCache"], |_| {}).await;
    let a = e.open("hidden-radio-label.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("l2")).await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('r2').checked").await == json!(true), "label click did not pick the radio")?;
    go_back_to(&e, &a, "hidden-radio-label.html").await?;
    ensure(e.eval(&a, "document.getElementById('r2').checked").await == json!(true), "Chrome did not restore the radio")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("restored hidden radio with a visible label: {out:?}"))?;
    notes.push("hidden radio picked through its label, restored by going back: kept");
    Ok(notes.join("; "))
}

/// 사이트가 스크립트로 채운 칸(검색 결과 화면의 검색칸)은 사용자가 친 글이 아니다: 사용자가 페이지의 다른 곳을 눌러 사용자 활성이 생겨도 동결을 막지 않는다.
/// 그 칸에 사용자가 직접 글을 더하면 입력 중이고, 브라우저가 복원할 수 없는(autocomplete="off") 칸의 값은 뒤로 가기로 다시 열린 문서에서도 사이트가 채운 값이다.
async fn site_prefilled_fields_do_not_block(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // 사용자가 단추를 눌렀다(사용자 활성): 검색칸은 사이트가 채운 값이라 동결된다.
    // 문서는 본문이 늦게 와서(`slow/`) 도구가 문서를 불러오는 동안 붙는다: 실제 사이트처럼. 아주 작은 페이지는 크로미움이 도구를 다 불러온 뒤에야 넣어 주어
    // 도구가 문서 시작부터 지켜본 것이 아니게 되고, 그때는 값의 차이를 가리지 않고 입력 중으로 본다(`stealth_tamper`가 지키는 쪽).
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("slow/prefilled.html?ms=900&q=rain").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    ensure(e.eval(&a, "document.getElementById('q').value").await == json!("rain"), "fixture did not prefill the search box")?;
    e.click_at(&a, &center_of("b")).await;
    sleep(300).await;
    ensure(e.eval(&a, "navigator.userActivation.hasBeenActive").await == json!(true), "the click did not activate the page")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("site-prefilled search box after a click elsewhere: {m}"))?;
    notes.push("prefilled search box after a click elsewhere: frozen");
    drop(e);

    // 같은 칸에 사용자가 글을 더하면 입력 중
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("slow/prefilled.html?ms=900&q=rain").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("q")).await;
    e.type_text(&a, " tomorrow").await;
    sleep(300).await;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("text the user added to the prefilled box: {out:?}"))?;
    notes.push("user text added to the prefilled box: kept");
    drop(e);

    // 뒤로 가기로 다시 열린 문서의 autocomplete="off" 칸: 크롬이 복원할 수 없으니 값은 사이트가 채운 것이다
    let e = Env::with_args(fx, &["--disable-features=BackForwardCache"], |_| {}).await;
    let a = e.open("slow/prefilled.html?ms=900&q=rain").await;
    sleep(400).await;
    go_back_to(&e, &a, "slow/prefilled.html?ms=900&q=rain").await?;
    ensure(e.eval(&a, "performance.getEntriesByType('navigation')[0].type").await == json!("back_forward"), "not a back_forward document")?;
    ensure(e.eval(&a, "document.getElementById('q').value").await == json!("rain"), "the page did not prefill the box again")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("autocomplete=off prefilled box in a back_forward document: {m}"))?;
    notes.push("autocomplete=off box in a back_forward document: frozen");
    Ok(notes.join("; "))
}

/// 사이트가 미리 채운 비밀번호 칸(이름에는 비밀 낱말이 없다)을 "보기" 단추가 `type=text`로 바꿔도 동결 때 그 값을 복사본(layers)에 적지 않는다.
async fn a_revealed_prefilled_password_value_is_not_stored(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("slow/prefilled-reveal.html?ms=900").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("b")).await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('f1').type+':'+document.getElementById('f1').value").await == json!("text:Zq9-prefilled-pw"), "the fixture did not reveal the prefilled password")?;
    let (copy, ..) = frozen_info(&e.freeze_after_hiding(&a).await)?;
    let store = tabripple_core::store::Store::open(&e.data.join("copies"), e.ctl.vault()).map_err(err)?;
    let layers = store.layers(&copy).ok_or("no layers in the stored copy")?;
    let json = serde_json::to_string(&layers).map_err(err)?;
    ensure(json.contains("field1") && !json.contains("Zq9"), format!("layers: {json}"))?;
    Ok("the revealed password field is in the copy's layers without its value".into())
}

/// 사용자가 단추를 눌러(사용자 활성) 사이트가 비어 있던 칸에 글을 채우게 했다(상용구 답장): 칸에 직접 치지 않았어도 사용자가 고른 글이라 입력 중이다.
/// 사용자가 누르기 전에 사이트가 채운 값, 사용자 활성 없이 채운 값은 그대로 사이트의 것이다.
async fn a_reply_filled_after_a_click_is_user_text(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // 단추를 눌렀다 → 사이트가 칸을 채웠다(본문이 늦게 오는 문서: 도구가 문서를 불러오는 동안 붙는다)
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("slow/canned-reply.html?ms=900").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("b")).await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('ta').value").await != json!(""), "the click did not fill the reply box")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("reply filled by the site after a click: {out:?}"))?;
    notes.push("reply box filled after a click: kept");
    drop(e);

    // 대조: 사용자 활성 없이(스크립트가 누른 단추) 사이트가 채운 칸은 사이트의 값이다
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("slow/canned-reply.html?ms=900").await;
    sleep(400).await;
    e.eval(&a, "document.getElementById('b').click()").await;
    sleep(300).await;
    ensure(e.eval(&a, "document.getElementById('ta').value").await != json!(""), "the script click did not fill the box")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("box filled by the page without a user gesture: {m}"))?;
    notes.push("box filled without a user gesture: frozen");
    Ok(notes.join("; "))
}

/// 편집기 흉내 페이지(`sheets-like.html`)를 열고 칸을 눌러 칸 편집기를 연 뒤 글을 치고(`text`), 원하면 Enter로 확정한다.
async fn edit_sheet(e: Env, q: &str, text: &str, enter: bool) -> Result<(Env, String), String> {
    let a = e.open(&format!("sheets-like.html{q}")).await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("grid")).await;
    sleep(200).await;
    if !text.is_empty() {
        e.type_text(&a, text).await;
        sleep(150).await;
    }
    if enter {
        e.press_named_key(&a, "Enter", 13).await;
        sleep(900).await;
    }
    Ok((e, a))
}

/// 문서를 스스로 저장하는 편집기(구글 스프레드시트 같은 페이지, `Settings::autosave_apps`): 앱이 채운 제목 칸·수식 입력줄과 확정해서 저장된 편집은 동결을 막지 않는다.
/// 확정하지 않은 칸 편집, 저장 표시가 "저장 중"인 동안, 저장 표시가 없어도 떠날 때 이탈 확인 창이 뜨는 동안은 막는다.
async fn autosave_editor_freezes_when_saved(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    let env = || Env::new(fx, |s| s.autosave_apps = vec![format!("127.0.0.1:{}/sheets-like", fx.port)]);
    let edit = edit_sheet;

    // 아무것도 치지 않았다: 제목 칸·수식 입력줄은 앱이 채운 것
    let (e, a) = edit(env().await, "", "", false).await?;
    ensure(e.eval(&a, "document.getElementById('fbar').textContent").await == json!("hello"), "fixture formula bar")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("untouched editor: {m}"))?;
    notes.push("untouched editor (script-filled title and formula bar): frozen");
    drop(e);

    // 칸 편집기에 친 글을 확정하지 않았다: 저장 대상이 아니다
    let (e, a) = edit(env().await, "", "abc", false).await?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("uncommitted cell edit: {out:?}"))?;
    notes.push("uncommitted cell edit: kept");
    drop(e);

    // 확정하고 저장이 끝났다
    let (e, a) = edit(env().await, "", "abc", true).await?;
    ensure(e.eval(&a, "document.getElementById('docs-save-indicator-badge').textContent").await == json!("Saved to Drive"), "the fixture did not finish saving")?;
    ensure(e.eval(&a, "document.getElementById('fbar').textContent").await == json!("abc"), "the commit did not reach the formula bar")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("committed and saved edit: {m}"))?;
    notes.push("committed and saved edit: frozen");
    drop(e);

    // 확정했지만 저장이 끝나지 않았다(저장 표시가 "Saving…")
    let (e, a) = edit(env().await, "?hang", "abc", true).await?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("save pending (indicator): {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen), "the tab with a pending save was frozen")?;
    notes.push("save pending, indicator says Saving: kept");
    drop(e);

    // 저장 표시가 없는 편집기여도 저장이 남았으면 떠날 때 이탈 확인 창이 뜬다: 그 창이 뜨면 머문다
    let (e, a) = edit(env().await, "?hang&quiet", "abc", true).await?;
    ensure(e.eval(&a, "typeof window.onbeforeunload").await == json!("function"), "the fixture did not register its leave handler")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::BeforeUnload), format!("save pending (no indicator, leave prompt): {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "sheets-like.html?hang&quiet").await, "the page with unsaved changes was replaced")?;
    notes.push("save pending, no indicator: the leave prompt keeps it");
    Ok(notes.join("; "))
}

/// 문서를 스스로 저장하는 편집기에서 칸의 내용을 지웠다(편집 중인 칸을 비웠다): 확정하기 전에는 지운 것도 저장되지 않은 변경이라 지킨다.
/// 확정하고 저장이 끝나면 동결된다.
async fn clearing_a_cell_in_an_autosave_editor_is_kept_until_committed(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    let env = || Env::new(fx, |s| s.autosave_apps = vec![format!("127.0.0.1:{}/sheets-like", fx.port)]);
    let clear = |e: Env| async move {
        let a = e.open("sheets-like.html?prefill").await;
        e.ctl.activate(&a).await.map_err(err)?;
        sleep(400).await;
        e.click_at(&a, &center_of("grid")).await;
        sleep(200).await;
        ensure(e.eval(&a, "document.getElementById('cell').textContent").await == json!("hello"), "the cell editor did not open with the cell's content")?;
        e.eval(&a, "(() => { const r = document.createRange(); r.selectNodeContents(document.getElementById('cell')); const s = getSelection(); s.removeAllRanges(); s.addRange(r); })()").await;
        e.backspace(&a).await;
        sleep(300).await;
        ensure(e.eval(&a, "document.getElementById('cell').textContent").await == json!(""), "the cell content was not cleared")?;
        Ok::<(Env, String), String>((e, a))
    };

    // 지웠지만 확정하지 않았다: 지운 것은 아직 저장되지 않았다
    let (e, a) = clear(env().await).await?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("cleared cell content, not committed: {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen), "the tab with an uncommitted deletion was frozen")?;
    notes.push("cleared cell content, not committed: kept");
    drop(e);

    // 지우고 Enter로 확정했고 저장이 끝났다
    let (e, a) = clear(env().await).await?;
    e.press_named_key(&a, "Enter", 13).await;
    sleep(900).await;
    ensure(e.eval(&a, "document.getElementById('docs-save-indicator-badge').textContent").await == json!("Saved to Drive"), "the fixture did not finish saving")?;
    ensure(e.eval(&a, "document.getElementById('fbar').textContent").await == json!(""), "the deletion did not reach the formula bar")?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("committed and saved deletion: {m}"))?;
    notes.push("deletion committed and saved: frozen");
    Ok(notes.join("; "))
}

/// 문서를 스스로 저장하는 편집기의 면제는 편집기 자신의 문서(맨 위 프레임)에만 걸린다: 다른 사이트의 부가 기능 창(iframe)에 쓴 글은, 창이 칸을 접어 숨겨도 지킨다.
async fn an_add_on_frame_in_an_autosave_editor_is_not_exempt(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.autosave_apps = vec![format!("127.0.0.1:{}/sheets-like", fx.port)]).await;
    let a = e.open("sheets-like.html?addon").await;
    sleep(1500).await; // 다른 프로세스 iframe 세션이 붙을 시간
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &center_of("addon")).await;
    e.type_text(&a, "add-on draft").await;
    sleep(200).await;
    // 편집기의 칸을 누르면 부가 기능 창의 칸이 초점을 잃고 접혀 숨는다
    e.click_at(&a, &center_of("grid")).await;
    sleep(300).await;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("text in an add-on frame of an autosave editor: {out:?}"))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen), "the tab with add-on text was frozen")?;
    Ok("text typed in a cross-site add-on frame (field hidden afterwards) of an autosave editor: kept".into())
}

/// 화면 대부분이 캔버스인 편집기인지 가르는 식(`js::CANVAS_APP`)은 캔버스가 실제로 덮은 화면을 잰다. 화면을 다 덮는 캔버스는 편집기이고,
/// 창이 스크롤되면 아니다. 같은 자리에 겹쳐 쌓은 두 층(각각 뷰포트의 30%)은 편집기가 아니다: 예전에는 넓이를 더해 60%로 셈해 편집기로 보았다.
/// 가운데 놓인 70%×80% 캔버스(56%)는 편집기이고, 위 55%를 패널이 차지한 아래의 폭 전체 차트(45%)는 아니다: 6×6 점 세기는 둘을 거꾸로 셈했다.
async fn the_canvas_editor_probe_measures_covered_screen_not_summed_canvas_area(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut seen = Vec::new();
    for (mode, want) in [("editor", true), ("centred", true), ("stacked", false), ("under-panel", false), ("scroll", false)] {
        let a = e.open(&format!("canvas-app.html?mode={mode}")).await;
        let got = e.eval(&a, tabripple_core::js::CANVAS_APP).await;
        ensure(got == json!(want), format!("{mode}: the probe said {got}, expected {want}"))?;
        seen.push(format!("{mode}={got}"));
    }
    Ok(seen.join(", "))
}

/// 전송: AJAX가 실패해 입력이 남은 폼은 입력 중, 경로 전환(SPA 검색)으로 끝난 폼은 보낸 것
async fn guards_submit(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // 전송을 가로채 AJAX로 보냈는데 요청이 실패한다
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("ajax-submit.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("i")).await;
    e.type_text(&a, "draft").await;
    e.click_at(&a, &button_of("sb")).await;
    ensure(wait_for(5000, || async { e.eval(&a, "document.getElementById('s').textContent").await == json!("failed") }).await, "ajax did not fail as the fixture intends")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("failed ajax submit: {out:?}"))?;
    notes.push("failed ajax submit kept");
    drop(e);

    // SPA 검색: 전송하면 주소만 바뀌고 입력 칸은 그대로 남는다 → 보낸 것
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("spa-search.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("i")).await;
    e.type_text(&a, "rust").await;
    e.click_at(&a, &button_of("sb")).await;
    ensure(wait_for(5000, || async { e.eval(&a, "location.search").await == json!("?q=rust") }).await, "spa route did not change")?;
    sleep(300).await;
    // 전송만 하고 주소가 바뀌기 전에는 입력 중이다(실패했을 수 있다)는 규칙은 위의 AJAX 시험이 본다. 여기서는 바뀐 뒤.
    let out = e.freeze_after_hiding(&a).await;
    frozen_info(&out).map_err(|m| format!("spa search after the route changed: {m}"))?;
    notes.push("spa search after route change frozen");
    drop(e);

    // SPA 검색 뒤 새로 더 입력하면 다시 입력 중
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("spa-search.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&a, &center_of("i")).await;
    e.type_text(&a, "rust").await;
    e.click_at(&a, &button_of("sb")).await;
    ensure(wait_for(5000, || async { e.eval(&a, "location.search").await == json!("?q=rust") }).await, "spa route did not change")?;
    e.click_at(&a, &center_of("i")).await;
    e.type_text(&a, " more").await;
    sleep(300).await;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("typing after the spa submit: {out:?}"))?;
    notes.push("typing after spa submit kept");
    Ok(notes.join("; "))
}

/// 고른 파일이 있는 파일 입력은 입력 중
async fn guards_file_input(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("file-input.html").await;
    let file = temp_dir("upload").join("note.txt");
    std::fs::write(&file, "attached").map_err(err)?;
    let s = e.session(&a).await;
    let r = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "document.getElementById('f')" })).await.map_err(err)?;
    let object = r.pointer("/result/objectId").cloned().ok_or("no object id")?;
    e.cdp.page(&s, "DOM.setFileInputFiles", json!({ "files": [file.to_string_lossy()], "objectId": object })).await.map_err(err)?;
    ensure(e.eval(&a, "document.getElementById('f').files.length").await == json!(1), "file was not selected")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("selected file: {out:?}"))?;
    drop(e);
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("file-input.html").await;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("file input without a file: {m}"))?;
    Ok("selected file kept; empty file input frozen".into())
}

/// Web Audio만 쓰는 페이지(`<audio>`·`<video>` 없음): 실행 중인 AudioContext가 있으면 동결하지 않고, 닫으면 동결한다
async fn guard_web_audio(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &["--autoplay-policy=no-user-gesture-required"], |_| {}).await;
    let a = e.open("audio.html").await;
    let s = e.session(&a).await;
    let r = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "window.start()", "awaitPromise": true, "returnByValue": true, "userGesture": true })).await.map_err(err)?;
    ensure(r.pointer("/result/value") == Some(&json!("running")), format!("AudioContext is not running in this Chrome: {r}"))?;
    e.open("blank.html").await;
    let first = e.ctl.freeze_now(&a).await;
    // 실행 중이면 소리가 나는 것으로 본다(멈추거나 닫으면 막지 않는 것은 safety 시험이 함께 본다)
    ensure(first == FreezeOutcome::Skipped(Skip::Media), format!("running AudioContext: {first:?}"))?;
    e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "window.ctx.close()", "awaitPromise": true, "returnByValue": true })).await.map_err(err)?;
    sleep(300).await;
    frozen_info(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after closing the AudioContext: {m}"))?;
    Ok("running AudioContext holds freezing back; closed one does not".into())
}

/// `<head>`의 첫 스크립트가 만든 AudioContext(도구가 붙기 전에 만들어지던 경우): 자동 붙이기로 도구가 먼저 심겨 동결을 막고, 닫으면 동결한다.
/// 기본 자동재생 정책에서는 컨텍스트가 멈춘 채 만들어지고 나중에 `resume()`으로 소리가 나기 시작한다.
async fn guard_web_audio_early(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("audio-early.html").await;
    let s = e.session(&a).await;
    ensure(e.eval(&a, "ctx.state").await == json!("suspended"), "the context should start suspended without a user gesture")?;
    let r = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "later()", "awaitPromise": true, "returnByValue": true, "userGesture": true })).await.map_err(err)?;
    ensure(r.pointer("/result/value") == Some(&json!("running")), format!("resume failed: {r}"))?;
    e.open("blank.html").await;
    let first = e.ctl.freeze_now(&a).await;
    ensure(first == FreezeOutcome::Skipped(Skip::Media), format!("early AudioContext resumed later: {first:?}"))?;
    e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": "ctx.close()", "awaitPromise": true, "returnByValue": true })).await.map_err(err)?;
    sleep(300).await;
    frozen_info(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after closing: {m}"))?;
    Ok("AudioContext made by the first <head> script and resumed later blocks freezing; closed one does not".into())
}

/// 페이지 밖에서 보는 Web Audio(컨트롤러 없이 열린 탭에 나중에 붙는다): 붙기 전에 만들어진 컨텍스트도 곧바로 보이고,
/// 멈추거나(`suspend`) 닫으면 막지 않으며, 다시 `resume`하면 다시 보인다. OfflineAudioContext는 소리가 나지 않아 세지 않는다.
async fn web_audio_seen_from_outside(fx: &Arc<Fixtures>) -> Res {
    let chrome = Chrome::launch(&["--autoplay-policy=no-user-gesture-required"]);
    let cdp = Cdp::start(connect_ws(&chrome.ws_url).await.map_err(err)?);
    let t = cdp.browser("Target.createTarget", json!({ "url": fx.url("audio-early.html") })).await.map_err(err)?;
    let tid = t["targetId"].as_str().ok_or("no target")?.to_string();
    let r = cdp.browser("Target.attachToTarget", json!({ "targetId": tid, "flatten": true })).await.map_err(err)?;
    let s = r["sessionId"].as_str().ok_or("no session")?.to_string();
    let ev = |expr: &str| {
        let (cdp, s, expr) = (cdp.clone(), s.clone(), expr.to_string());
        async move { cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true })).await.ok().and_then(|r| r.pointer("/result/value").cloned()) }
    };
    let loaded = wait_for(10000, || async { ev("document.readyState + ':' + (window.ctx ? ctx.state : '')").await == Some(json!("complete:running")) }).await;
    ensure(loaded, "the early context is not running")?;
    let running = || async { tabripple_core::sense::audio_running(&cdp, &s).await.ok() };
    ensure(running().await == Some(true), "a context made before attaching was not seen")?;
    ev("ctx.suspend().then(() => ctx.state)").await;
    ensure(running().await == Some(false), "a suspended context still blocks")?;
    ev("window.off = new OfflineAudioContext(1, 441000, 44100); 1").await;
    ensure(running().await == Some(false), "an offline context blocks")?;
    ev("ctx.resume().then(() => ctx.state)").await;
    ensure(running().await == Some(true), "a resumed context was not seen")?;
    ev("ctx.close().then(() => ctx.state)").await;
    ensure(running().await == Some(false), "a closed context still blocks")?;
    let _ = cdp.browser("Target.closeTarget", json!({ "targetId": tid })).await;
    Ok("a context made before attaching is seen; suspended, closed and offline contexts are not; resume is seen again".into())
}

const STEALTH_ARGS: [&str; 3] = ["--autoplay-policy=no-user-gesture-required", "--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"];

/// 페이지 세계에서 함수를 부르고(약속이면 기다린다) 값을 돌려받는다. 시험이 페이지인 척 부르는 것이다.
async fn page_call(cdp: &Cdp, s: &str, expr: &str) -> Value {
    let r = cdp.page(s, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true, "userGesture": true })).await;
    r.ok().and_then(|r| r.pointer("/result/value").cloned()).unwrap_or(Value::Null)
}

/// `stealth.html`의 보고(`pg_report`)를 풀어 낸다.
fn stealth_report(v: &Value) -> Result<Value, String> {
    v.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()).ok_or_else(|| format!("no report: {v}"))
}

/// 두 지문(JSON 글)이 같은가. 다르면 다른 항목을 짚어 준다.
fn same_fingerprint(what: &str, got: &Value, want: &Value) -> Result<(), String> {
    let p = |v: &Value| v.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null);
    let (g, w) = (p(got), p(want));
    if g.is_null() || w.is_null() {
        return Err(format!("{what}: missing fingerprint"));
    }
    if g == w {
        return Ok(());
    }
    let mut diffs = Vec::new();
    for (k, wv) in w.as_object().into_iter().flatten() {
        let gv = &g[k];
        if gv == wv {
            continue;
        }
        match (gv.as_object(), wv.as_object()) {
            (Some(go), Some(wo)) => {
                for (kk, wvv) in wo {
                    if go.get(kk) != Some(wvv) {
                        diffs.push(format!("{k}.{kk}: {} vs clean {}", go.get(kk).unwrap_or(&Value::Null), wvv));
                    }
                }
            }
            _ => match (gv.as_array(), wv.as_array()) {
                (Some(ga), Some(wa)) => {
                    let extra: Vec<&Value> = ga.iter().filter(|x| !wa.contains(x)).collect();
                    let missing: Vec<&Value> = wa.iter().filter(|x| !ga.contains(x)).collect();
                    diffs.push(format!("{k}: extra {extra:?} missing {missing:?}"));
                }
                _ => diffs.push(format!("{k}: {gv} vs clean {wv}")),
            },
        }
    }
    Err(format!("{what} differs from a clean browser: {}", diffs.join("; ")))
}

/// 컨트롤러 없는 깨끗한 브라우저에서 같은 페이지의 보고.
async fn clean_report(fx: &Arc<Fixtures>, path: &str) -> Result<Value, String> {
    let chrome = Chrome::launch(&STEALTH_ARGS);
    let cdp = Cdp::start(connect_ws(&chrome.ws_url).await.map_err(err)?);
    let t = cdp.browser("Target.createTarget", json!({ "url": fx.url(path) })).await.map_err(err)?;
    let r = cdp.browser("Target.attachToTarget", json!({ "targetId": t["targetId"], "flatten": true })).await.map_err(err)?;
    let s = r["sessionId"].as_str().ok_or("no session")?.to_string();
    ensure(wait_for(10000, || async { page_call(&cdp, &s, "document.readyState").await == json!("complete") }).await, "clean page did not load")?;
    sleep(300).await;
    stealth_report(&page_call(&cdp, &s, "pg_report()").await)
}

/// 흔적 찾기: 컨트롤러가 붙은 페이지가 자기 첫 스크립트에서, 그리고 컨트롤러가 모든 가드(소리·Web Audio·카메라·입력·이탈 확인)를 돌린 뒤에,
/// 그리고 동결·되살림(`history.state` 복원 포함) 뒤의 새 문서에서 찾는 지문(창의 자기 속성, 네이티브 함수의 `toString`·설명자, 바인딩)이
/// 컨트롤러 없는 깨끗한 브라우저와 같고, 페이지 세계에 놓은 덫(게터·메서드·이벤트)이 한 번도 불리지 않는다.
/// 전역 인터페이스와 캡처 상태 게터에 덫이 있는 페이지는 판단을 못 해 얼리지 않되(막는 쪽), 덫은 불리지 않는다.
async fn stealth_detection(fx: &Arc<Fixtures>) -> Res {
    let clean = clean_report(fx, "stealth.html").await?;
    ensure(clean["hits"] == json!({}), format!("the fixture trips its own traps: {}", clean["hits"]))?;
    let e = Env::with_args(fx, &STEALTH_ARGS, |_| {}).await;
    let a = e.open("stealth.html").await;
    let s = e.session(&a).await;
    let call = |expr: &'static str| page_call(&e.cdp, &s, expr);
    let report = || async { stealth_report(&page_call(&e.cdp, &s, "pg_report()").await) };
    let check = |what: &str, r: &Value| -> Result<(), String> {
        ensure(r["hits"] == json!({}), format!("{what}: the page saw the controller: {}", r["hits"]))?;
        same_fingerprint(&format!("{what} (first script)"), &r["fp0"], &clean["fp0"])?;
        same_fingerprint(&format!("{what} (now)"), &r["fp"], &clean["fp"])
    };
    check("attached", &report().await?)?;
    let mut notes = Vec::new();
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    // 소리(문서에 붙지 않은 new Audio()와 Web Audio)
    ensure(call("pg_play()").await == json!("playing"), "the page could not play")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::Media), format!("playing: {out:?}"))?;
    ensure(call("pg_stopPlay()").await == json!("stopped"), "stop")?;
    notes.push("sound kept");
    // 카메라(페이지가 스트림만 쥐고 있다)
    ensure(call("pg_capture()").await == json!("capturing"), "getUserMedia failed")?;
    let out = e.ctl.freeze_now(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::Media), format!("capturing: {out:?}"))?;
    ensure(call("pg_stopCapture()").await == json!("stopped"), "stop capture")?;
    notes.push("camera kept");
    // 입력(신뢰된 클릭·입력). 지우면 다시 처음 값이라 입력 중이 아니다
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    let c = call("pg_center('i')").await;
    e.click(&a, c["x"].as_f64().unwrap_or(0.0), c["y"].as_f64().unwrap_or(0.0)).await;
    e.type_text(&a, "x").await;
    ensure(call("pg_value('i')").await == json!("x"), "typing failed")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("typed: {out:?}"))?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.backspace(&a).await;
    ensure(call("pg_value('i')").await == json!(""), "backspace failed")?;
    notes.push("typing kept");
    // 이탈 확인: 다른 가드(캡처 확인 포함)가 모두 통과한 뒤에 막힌다
    call("pg_leaveGuard(true)").await;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::BeforeUnload), format!("leave prompt (all other guards clear): {out:?}"))?;
    notes.push("leave prompt kept after the capture check");
    check("after every guard ran", &report().await?)?;
    // 동결·되살림(history.state 복원) 뒤의 새 문서
    call("pg_leaveGuard(false)").await;
    e.eval(&a, "history.pushState({ k: 7 }, '')").await;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("final freeze: {m}"))?;
    e.ctl.revive(&a).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(&a, "stealth.html").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "did not revive")?;
    sleep(2000).await; // 복원(스크롤·상태) 작업이 다 돌 때까지
    let r = report().await?;
    ensure(r["state0"] == json!("{\"k\":7}"), format!("history.state was not restored before the first script: {}", r["state0"]))?;
    check("revived document", &r)?;
    notes.push("frozen and revived with history.state");
    drop(e);
    // 전역 인터페이스·캡처 게터에 덫을 놓은 페이지
    let e = Env::with_args(fx, &STEALTH_ARGS, |_| {}).await;
    let a = e.open("stealth.html?globals=1").await;
    let s = e.session(&a).await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    ensure(page_call(&e.cdp, &s, "pg_capture()").await == json!("capturing"), "getUserMedia failed (globals)")?;
    let out = e.freeze_after_hiding(&a).await;
    // 덫 때문에 캡처인지 알 수 없다: 한도 시간까지만 막는다(`Skip::Uncertain`)
    ensure(out == FreezeOutcome::Skipped(Skip::Uncertain), format!("trapped globals while capturing: {out:?}"))?;
    let r = stealth_report(&page_call(&e.cdp, &s, "pg_report()").await)?;
    ensure(r["hits"] == json!({}), format!("trapped globals: the page saw the controller: {}", r["hits"]))?;
    notes.push("trapped interface globals: not frozen (cannot tell), traps never ran");
    Ok(format!("no trace vs a clean browser at first script, after all guards and after revive; {}", notes.join("; ")))
}

/// 속이기: 페이지가 페이지 세계의 상태를 "조용함"으로 꾸미고(`AudioContext.state`·미디어 요소·입력 값·보이기 상태 게터, 캡처 게터),
/// 입력·보이기 이벤트를 창의 캡처 단계에서 멈추고, 예전 도구의 전역을 흉내 내도 컨트롤러가 보는 값은 그대로다.
async fn stealth_tamper(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &STEALTH_ARGS, |_| {}).await;
    let mut notes = Vec::new();
    // 꾸민 "보임" 상태에도 숨겨진 탭으로 보고 얼린다(건드린 적 없는 탭, 캡처 권한 없음)
    let b = e.open("tamper.html?quiet").await;
    let out = e.freeze_after_hiding(&b).await;
    frozen_info(&out).map_err(|m| format!("untouched tampering page: {m}"))?;
    notes.push("faked visible: still frozen while hidden");
    let a = e.open("tamper.html").await;
    let s = e.session(&a).await;
    let call = |expr: &'static str| page_call(&e.cdp, &s, expr);
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    // 소리: 페이지 세계에서는 멈춘 것으로 보인다
    ensure(call("pg_play()").await == json!("playing"), "the page could not play")?;
    let looks = call("pg_looks()").await;
    ensure(looks.as_str().is_some_and(|l| l.contains("\"ctx\":\"suspended\"") && l.contains("\"audioPaused\":true")), format!("the fakes did not take: {looks}"))?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::Media), format!("faked silent audio: {out:?}"))?;
    ensure(call("pg_stopPlay()").await == json!("stopped"), "stop")?;
    notes.push("faked silent audio: kept");
    // 입력: 이벤트 전파를 멈추고 값 게터를 꾸며도
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    let c = call("pg_center('i')").await;
    e.click(&a, c["x"].as_f64().unwrap_or(0.0), c["y"].as_f64().unwrap_or(0.0)).await;
    e.type_text(&a, "secret draft").await;
    let real = tabripple_core::page::eval_top(&e.cdp, &s, &a, "document.getElementById('i').value").await.map_err(err)?;
    ensure(real == json!("secret draft") && call("document.getElementById('i').value").await == json!(""), format!("typing or the value fake failed: {real}"))?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::FormInput), format!("typed behind stopped events and a faked value: {out:?}"))?;
    notes.push("typing behind stopped events and a faked value getter: kept");
    // 지운다(처음 값으로 돌아간다): 이제 입력 중이 아니다
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.cdp.page(&s, "Input.dispatchKeyEvent", json!({ "type": "rawKeyDown", "key": "a", "code": "KeyA", "modifiers": 4, "windowsVirtualKeyCode": 65, "commands": ["selectAll"] })).await.map_err(err)?;
    e.cdp.page(&s, "Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": "a", "code": "KeyA", "modifiers": 4, "windowsVirtualKeyCode": 65 })).await.map_err(err)?;
    e.backspace(&a).await;
    let real = tabripple_core::page::eval_top(&e.cdp, &s, &a, "document.getElementById('i').value").await.map_err(err)?;
    ensure(real == json!(""), format!("clearing failed: {real}"))?;
    // 카메라: 캡처 게터를 꾸미면 진짜 값을 읽을 수 없으니 막는 쪽
    ensure(call("pg_capture()").await == json!("capturing"), "getUserMedia failed")?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(out == FreezeOutcome::Skipped(Skip::Uncertain), format!("capturing behind faked getters: {out:?}"))?;
    notes.push("capturing behind faked getters: kept for the uncertainty limit");
    // 예전 도구의 전역을 흉내 내도 격리 세계의 것과 섞이지 않는다
    let iso = tabripple_core::page::eval_top(&e.cdp, &s, &a, "[typeof globalThis.__trVisOn, globalThis.__trBase instanceof Map]").await.map_err(err)?;
    ensure(iso == json!(["boolean", true]), format!("isolated state: {iso}"))?;
    Ok(notes.join("; "))
}

/// 탭을 복제해 한 복사본을 여러 탭이 볼 때: 누른 탭이 되살아나고 다른 탭은 그대로이며, 복사본은 쓰는 탭이 남아 있는 동안 지워지지 않는다
async fn duplicate_frozen_tabs(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("long.html").await;
    let (copy, ..) = frozen_info(&e.freeze_after_hiding(&a).await)?;
    let furl = e.url_of(&a).await;
    let b = e.open_copy_of(&furl).await;
    ensure(e.tab(&a).is_some_and(|t| t.frozen) && e.tab(&b).is_some_and(|t| t.frozen), "both tabs should show the frozen page")?;

    // 복제한 탭(지금 보이는 탭)을 누르면 그 탭만 되살아난다. 여러 번 해 봐도 같다(어느 탭을 고를지 우연이 아니다).
    e.ctl.activate(&b).await.map_err(err)?;
    sleep(1000).await;
    e.click(&b, 900.0, 600.0).await;
    ensure(wait_for(10000, || async { e.is_orig(&b, "long.html").await }).await, "the clicked duplicate did not revive")?;
    sleep(1500).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await) && e.tab(&a).is_some_and(|t| t.frozen), "the other duplicate was revived instead")?;
    ensure(e.copy_exists(&copy), "shared copy deleted while another tab still shows it")?;

    // 남은 탭도 되살아나고, 이제 쓰는 탭이 없으니 복사본이 지워진다
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(1000).await;
    e.click(&a, 900.0, 600.0).await;
    ensure(wait_for(10000, || async { e.is_orig(&a, "long.html").await }).await, "the remaining duplicate did not revive")?;
    ensure(wait_for(5000, || async { !e.copy_exists(&copy) }).await, "copy left behind after the last tab revived")?;

    // 다시 동결해 복제하고, 한쪽이 링크로 떠나도 다른 쪽이 쓰는 동안은 남고, 그 탭을 닫으면 지워진다
    let (copy2, ..) = frozen_info(&e.ctl.freeze_now(&b).await)?;
    let furl2 = e.url_of(&b).await;
    let c = e.open_copy_of(&furl2).await;
    e.ctl.activate(&b).await.map_err(err)?;
    sleep(1000).await;
    e.click_at(&b, "(() => { const r = document.querySelector('a.l[href$=\"plain.html\"]').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()").await;
    ensure(wait_for(8000, || async { e.is_orig(&b, "plain.html").await }).await, "link did not navigate")?;
    sleep(1500).await;
    ensure(e.copy_exists(&copy2), "copy deleted while the duplicate still shows it")?;
    e.ctl.close(&c).await.map_err(err)?;
    // 닫은 탭의 복사본은 지우지 않고 최근 복사본으로 남는다(닫은 탭 다시 열기가 쓴다)
    ensure(wait_for(5000, || async { e.ctl.recent_copy_bytes() > 0 }).await, "the last tab closed but its copy was not kept as a recent copy")?;
    ensure(e.copy_exists(&copy2), "the recent copy is not on disk")?;
    Ok("click revived the visible duplicate only; copy kept while a tab showed it, then as a recent copy after the last tab closed".into())
}

/// 동결 화면에서 주소 입력으로 떠나면 복사본을 지우지 않고 최근 복사본으로 남긴다(뒤로 가기가 그 주소로 오면 다시 보여 준다).
/// 복사본의 링크를 누르면 크롬처럼 진짜 페이지에서 가려고 먼저 되살리므로(`copy_link`) 복사본은 되살림이 쓰고 지운다: 뒤로 가기는 크롬처럼 진짜 페이지다.
async fn navigate_away_keeps_a_recent_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("long.html").await;
    let (copy, ..) = frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(1000).await;
    e.click_at(&a, "(() => { const r = document.querySelector('a.l[href$=\"plain.html\"]').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()").await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "plain.html").await }).await, "link did not navigate")?;
    ensure(wait_for(5000, || async { !e.copy_exists(&copy) }).await, "the copy the link click revived was left behind")?;
    e.eval(&a, "history.back()").await;
    ensure(wait_for(10_000, || async { e.is_orig(&a, "long.html").await }).await, format!("back did not return to the live page: {}", e.url_of(&a).await))?;

    // 주소 입력(탐색)으로 떠나는 경우
    let b = e.open("long.html").await;
    let (copy_b, ..) = frozen_info(&e.freeze_after_hiding(&b).await)?;
    let s = e.session(&b).await;
    e.cdp.page(&s, "Page.navigate", json!({ "url": e.orig("blank.html") })).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.is_orig(&b, "blank.html").await }).await, "typed navigation did not happen")?;
    ensure(wait_for(5000, || async { e.ctl.recent_copy_bytes() > 0 && e.copy_exists(&copy_b) }).await, "copy not kept after a typed navigation")?;
    Ok("a link click revived the copy (back returns to the live page); a typed navigation kept the copy as a recent copy".into())
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// 앱을 껐다 켜도 탭이 이어진다: 활성 탭은 진짜 페이지(스크롤 포함), 복사본이 있는 탭은 그 복사본, 나머지는 자리표시 화면으로 열리고
/// 자리표시 화면은 탭을 열어 보는 순간 되살아난다. 복사본은 HTML 복사본으로 열리든 이미지 복사본으로 열리든 빈 곳을 눌러도 되살아나고,
/// HTML 복사본에서 낱말을 더블클릭해 고르거나 고른 글을 푸는 눌림은 되살리지 않는다. 이미 탭이 열려 있으면(크롬이 직접 복원한 경우) 겹쳐 열지 않는다.
async fn session_restore(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.auto = true;
        s.grace_ms = 600_000;
        s.live_recent = 10;
    };
    // 복사본을 남길 탭과 그 문단의 낱말 "nothing"의 가운데
    const B: &str = "plain.html?b";
    const WORD: &str = "(() => { const t = document.querySelector('p').firstChild, r = document.createRange(); r.setStart(t, 2); r.setEnd(t, 5); const b = r.getBoundingClientRect(); return { x: b.left + b.width / 2, y: b.top + b.height / 2 }; })()";
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let a = e.open("plain.html?a").await;
    let b = e.open(B).await;
    let c = e.open("long.html").await;
    e.eval(&c, "scrollTo(0, 700)").await;
    ensure(wait_for(8000, || async { e.tab(&c).is_some_and(|t| t.active) }).await, "c should be active")?;
    let (copy_b, ..) = frozen_info(&e.ctl.freeze_now(&b).await)?;
    // 끝나는 순간의 저장: 세 탭, 활성은 c, b는 복사본, c의 스크롤
    ensure(wait_for(8000, || async { e.ctl.list_tabs().iter().filter(|t| t.url.contains("plain.html?a") || t.url.contains("long.html")).count() == 2 }).await, "tabs not listed")?;
    sleep(2500).await; // 탭 줄 자리와 스크롤 값이 한 번 이상 갱신되게
    e.ctl.begin_shutdown();
    let saved = saved_session(&e.data);
    let tabs = saved["windows"][0]["tabs"].as_array().cloned().unwrap_or_default();
    ensure(tabs.len() == 3, format!("saved {} tabs: {saved}", tabs.len()))?;
    ensure(tabs[2]["active"] == json!(true) && tabs[1]["copy"] == json!(copy_b) && tabs[0]["copy"].is_null(), format!("saved session: {saved}"))?;
    ensure(tabs.iter().map(|t| t["url"].as_str().unwrap_or("")).collect::<Vec<_>>() == [e.orig("plain.html?a"), e.orig(B), e.orig("long.html")], format!("saved order: {saved}"))?;
    ensure(tabs[2]["scroll"] == json!([0, 700]), format!("saved scroll: {}", tabs[2]["scroll"]))?;
    // 종료: 탭이 닫혀도 복사본은 남는다
    e.ctl.close(&a).await.map_err(err)?;
    e.ctl.close(&b).await.map_err(err)?;
    sleep(1000).await;
    ensure(e.copy_exists(&copy_b), "copy deleted while shutting down")?;
    let kept = temp_dir("saved-data");
    copy_dir(&e.data, &kept).map_err(err)?;
    // 이미지 복사본으로 보는 실행이 쓸 같은 데이터(아래 실행이 복사본을 되살려 지운다)
    let kept_img = temp_dir("saved-data-img");
    copy_dir(&e.data, &kept_img).map_err(err)?;
    drop(e);

    // 다시 실행
    let e2 = Env::with_data(fx, kept.clone(), tweak).await;
    ensure(e2.copy_exists(&copy_b), "the session's copy was cleaned at startup")?;
    e2.ctl.restore_session().await;
    ensure(wait_for(10000, || async { e2.ctl.list_tabs().len() == 3 }).await, format!("tabs after restore: {:?}", e2.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;
    let find = |path: &str| e2.ctl.list_tabs().into_iter().find(|t| t.url == e2.orig(path));
    let (ra, rb, rc) = (find("plain.html?a").ok_or("a missing")?, find(B).ok_or("b missing")?, find("long.html").ok_or("c missing")?);
    ensure(e2.ctl.list_tabs().iter().all(|t| t.url != "about:blank"), "the empty start tab was not replaced")?;
    ensure(ra.frozen && rb.frozen && !rc.frozen, format!("frozen flags a={} b={} c={}", ra.frozen, rb.frozen, rc.frozen))?;
    let (ua, ub) = (e2.url_of(&ra.id).await, e2.url_of(&rb.id).await);
    ensure(ua.contains("lz=1"), format!("a should be a placeholder: {ua}"))?;
    ensure(ub.contains(&copy_b) && !ub.contains("lz=1"), format!("b should reuse its copy: {ub}"))?;
    ensure(wait_for(8000, || async { e2.tab(&rc.id).is_some_and(|t| t.active) }).await, "the saved active tab is not active")?;
    ensure(wait_for(10000, || async { (e2.scroll_y(&rc.id).await - 700).abs() <= 2 }).await, format!("restored scroll {}", e2.scroll_y(&rc.id).await))?;
    // 자리표시 탭은 열어 보는 순간 진짜 페이지가 된다
    e2.ctl.activate(&ra.id).await.map_err(err)?;
    ensure(wait_for(10000, || async { e2.is_orig(&ra.id, "plain.html?a").await }).await, format!("placeholder did not revive on activation: {}", e2.url_of(&ra.id).await))?;
    // 복사본이 있는 탭은 눌러서 되살린다. 동결 때 검증을 통과한 복사본이라 HTML 복사본(페이지와 같은 문서)으로 열린다.
    // 낱말을 더블클릭해 고르는 것과 고른 글을 푸는 눌림은 복사본에서 그대로 되는 읽는 동작이라 되살리지 않고, 그 밖의 눌림은 빈 곳이라도 되살린다
    e2.ctl.activate(&rb.id).await.map_err(err)?;
    let html_copy = "document.readyState === 'complete' && !!document.querySelector('base[href]')";
    ensure(wait_for(10000, || async { e2.eval(&rb.id, html_copy).await == json!(true) }).await, format!("the restored copy did not open as the html copy: {}", e2.url_of(&rb.id).await))?;
    sleep(1000).await;
    let still_copy = || async { e2.tab(&rb.id).is_some_and(|t| t.frozen) && e2.copy_exists(&copy_b) && !e2.is_orig(&rb.id, B).await };
    let w = e2.eval(&rb.id, WORD).await;
    e2.double_click(&rb.id, w["x"].as_f64().unwrap_or(0.0), w["y"].as_f64().unwrap_or(0.0)).await;
    sleep(1500).await;
    let picked = e2.eval(&rb.id, "getSelection().toString()").await;
    ensure(still_copy().await && picked == json!("nothing"), format!("double-clicking a word should select it and keep the copy: selected {picked}, {}", e2.url_of(&rb.id).await))?;
    e2.click(&rb.id, 900.0, 300.0).await;
    sleep(1500).await;
    let picked = e2.eval(&rb.id, "getSelection().toString()").await;
    ensure(still_copy().await && picked == json!(""), format!("the click that clears the selection should keep the copy: selected {picked}, {}", e2.url_of(&rb.id).await))?;
    e2.click(&rb.id, 900.0, 300.0).await;
    ensure(wait_for(10000, || async { e2.is_orig(&rb.id, B).await }).await, "html copy tab did not revive on a click on an empty spot")?;
    ensure(wait_for(5000, || async { !e2.copy_exists(&copy_b) }).await, "copy left behind after reviving")?;
    let n_after = e2.ctl.list_tabs().len();
    let kept2 = temp_dir("saved-data2");
    copy_dir(&e2.data, &kept2).map_err(err)?;
    drop(e2);

    // 같은 세션을 이미지 복사본으로 보는 설정(HTML 복사본을 끈 설정, 검증을 통과하지 못한 복사본과 같다)으로 다시 실행: 빈 곳을 눌러도 곧바로 되살린다
    let ei = Env::with_data(fx, kept_img.clone(), |s: &mut Settings| {
        tweak(s);
        s.hybrid_copy_display = false;
    })
    .await;
    ei.ctl.restore_session().await;
    ensure(wait_for(10000, || async { ei.ctl.list_tabs().len() == 3 }).await, "tabs after restore (image copy)")?;
    let rb = ei.ctl.list_tabs().into_iter().find(|t| t.url == ei.orig(B)).ok_or("b missing (image copy)")?;
    ensure(rb.frozen, "b should be a copy (image copy)")?;
    ei.ctl.activate(&rb.id).await.map_err(err)?;
    let image_copy = "document.readyState === 'complete' && !document.querySelector('base[href]')";
    ensure(wait_for(10000, || async { ei.tab(&rb.id).is_some_and(|t| t.frozen) && ei.eval(&rb.id, image_copy).await == json!(true) }).await, format!("the restored copy did not open as the image copy: {}", ei.url_of(&rb.id).await))?;
    sleep(1000).await;
    ei.click(&rb.id, 900.0, 300.0).await;
    ensure(wait_for(10000, || async { ei.is_orig(&rb.id, B).await }).await, "image copy tab did not revive on click")?;
    drop(ei);

    // 저장된 탭 하나와 같은 주소가 이미 열려 있으면(다른 앱이 보낸 주소, 크롬이 직접 복원한 탭) 그 탭은 겹쳐 열지 않고, 나머지 저장된 탭은 모두 되살린다.
    // 복원을 통째로 건너뛰면 나머지 탭이 세션에서 지워진다. 세션 파일에도 세 탭이 그대로 남아야 한다.
    let e3 = Env::with_data(fx, kept2.clone(), tweak).await;
    let extra = e3.open("plain.html?a").await;
    e3.ctl.restore_session().await;
    let want = [e3.orig("plain.html?a"), e3.orig(B), e3.orig("long.html")];
    let urls_of = |e: &Env| e.ctl.list_tabs().into_iter().map(|t| t.url).filter(|u| u != "about:blank").collect::<Vec<_>>();
    ensure(wait_for(10000, || async { want.iter().all(|w| urls_of(&e3).iter().any(|u| u == w)) }).await, format!("tabs after a restore with one saved address already open: {:?}", urls_of(&e3)))?;
    sleep(1000).await;
    let open = urls_of(&e3);
    ensure(open.len() == 3 && e3.tab(&extra).is_some(), format!("restore skipped tabs or opened duplicates: {open:?}"))?;
    let on_disk = saved_urls(&e3.data);
    ensure(want.iter().all(|w| on_disk.contains(w)) && on_disk.len() == 3, format!("the session file lost tabs: {on_disk:?}"))?;
    let _ = std::fs::remove_dir_all(&kept);
    let _ = std::fs::remove_dir_all(&kept_img);
    let _ = std::fs::remove_dir_all(&kept2);
    Ok(format!("3 tabs restored ({n_after} after revive): active live at scroll 700, copy reused, placeholder revives on activation; the html copy keeps a word double-click selection and the click that clears it, then revives on an empty-spot click, the image copy revives on any click; with one saved address already open the other two are restored and the session keeps all three"))
}

/// 시작 중에 사용자가 빈 탭을 하나 더 열어도(Cmd+T) 복원은 취소되지 않는다: 저장된 탭이 모두 되살아나고, 사용자가 연 빈 탭은 그대로 남으며, 세션 파일에도 저장된 탭이 그대로 있다.
async fn session_restore_survives_an_extra_blank_tab(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.auto = true;
        s.grace_ms = 600_000;
        s.live_recent = 10;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    e.open("plain.html?a").await;
    e.open("plain.html?b").await;
    e.open("long.html").await;
    let want = [e.orig("plain.html?a"), e.orig("plain.html?b"), e.orig("long.html")];
    ensure(wait_for(8000, || async { let s = saved_urls(&e.data); want.iter().all(|w| s.contains(w)) }).await, format!("saved: {:?}", saved_urls(&e.data)))?;
    sleep(1500).await;
    e.ctl.begin_shutdown();
    let kept = temp_dir("blank-data");
    copy_dir(&e.data, &kept).map_err(err)?;
    drop(e);

    let e2 = Env::with_data(fx, kept.clone(), tweak).await;
    let blank = e2.open_url("about:blank").await;
    e2.ctl.restore_session().await;
    let urls_of = |e: &Env| e.ctl.list_tabs().into_iter().map(|t| t.url).filter(|u| u != "about:blank").collect::<Vec<_>>();
    ensure(wait_for(10000, || async { want.iter().all(|w| urls_of(&e2).iter().any(|u| u == w)) }).await, format!("tabs after a restore with a blank tab already open: {:?}", urls_of(&e2)))?;
    sleep(1000).await;
    let open = urls_of(&e2);
    ensure(open.len() == 3 && want.iter().all(|w| open.iter().filter(|u| *u == w).count() == 1), format!("restore opened duplicates or skipped tabs: {open:?}"))?;
    ensure(e2.tab(&blank).is_some(), "the blank tab the user opened was closed by the restore")?;
    let on_disk = saved_urls(&e2.data);
    ensure(want.iter().all(|w| on_disk.contains(w)) && on_disk.len() == 3, format!("the session file lost tabs: {on_disk:?}"))?;
    let _ = std::fs::remove_dir_all(&kept);
    Ok("with a blank tab opened before the restore, all 3 saved tabs are restored once, the user's blank tab stays, and the session file keeps all three".into())
}

/// 복원하지 못해 세션에 이어 적던 탭(`carried`)은 그 탭을 따라간다: 복원이 기다리는 3초 안에 동결 화면이 되지 못한 탭이 (1) 그 사이 사용자가 닫으면 세션과 복사본에서 빠지고,
/// (2) 늦게 동결 화면이 되면 세션에 한 번만 적히며 복사본을 계속 쓰고, (3) 그 뒤 되살려도 한 번만 적힌다.
async fn carried_tabs_follow_their_tab(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.auto = true;
        s.grace_ms = 600_000;
        s.live_recent = 10;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let b = e.open("plain.html?b").await;
    let c = e.open("plain.html?c").await;
    e.open("plain.html?d").await;
    let (copy_b, ..) = frozen_info(&e.ctl.freeze_now(&b).await)?;
    let (copy_c, ..) = frozen_info(&e.ctl.freeze_now(&c).await)?;
    ensure(wait_for(8000, || async { saved_urls(&e.data).len() == 3 }).await, format!("saved: {:?}", saved_urls(&e.data)))?;
    sleep(1500).await;
    e.ctl.begin_shutdown();
    let kept = temp_dir("carried-data");
    copy_dir(&e.data, &kept).map_err(err)?;
    drop(e);

    // 다시 실행: 동결 화면으로 이동하기를 미뤄 b·c가 복원이 기다리는 3초 안에 화면이 되지 못하게 한다
    let e2 = Env::with_data(fx, kept.clone(), tweak).await;
    e2.ctl.inject_restore_nav_delay(9000);
    e2.ctl.restore_session().await;
    let (ub, uc, ud) = (e2.orig("plain.html?b"), e2.orig("plain.html?c"), e2.orig("plain.html?d"));
    let count = |urls: &[String], u: &str| urls.iter().filter(|x| x.as_str() == u).count();
    let urls = saved_urls(&e2.data);
    ensure(urls.len() == 3 && [&ub, &uc, &ud].iter().all(|u| count(&urls, u) == 1), format!("stuck tabs were not carried exactly once: {urls:?}"))?;
    ensure(e2.copy_exists(&copy_b) && e2.copy_exists(&copy_c), "the stuck tabs' copies were cleaned")?;
    let stuck: Vec<String> = e2.ctl.list_tabs().into_iter().filter(|t| !t.frozen && t.url == "about:blank").map(|t| t.id).collect();
    ensure(stuck.len() == 2, format!("expected two stuck blank tabs: {:?}", e2.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;

    // (1) 기다리는 동안 닫힌 탭은 세션에서 빠지고 복사본도 놓는다
    e2.ctl.close(&stuck[0]).await.map_err(err)?;
    ensure(wait_for(5000, || async { saved_urls(&e2.data).len() == 2 }).await, format!("closing a stuck tab left it in the session: {:?}", saved_urls(&e2.data)))?;
    let urls = saved_urls(&e2.data);
    let (gone, left, copy_gone, copy_left) = if count(&urls, &ub) == 0 { (&ub, &uc, &copy_b, &copy_c) } else { (&uc, &ub, &copy_c, &copy_b) };
    ensure(count(&urls, gone) == 0 && count(&urls, left) == 1, format!("session after close: {urls:?}"))?;
    // 닫은 탭의 복사본은 최근 복사본으로 넘어가고(닫은 탭 다시 열기가 쓴다), 세션이 쓰는 복사본은 그대로 남는다
    ensure(wait_for(5000, || async { e2.ctl.recent_copy_bytes() > 0 }).await && e2.copy_exists(copy_gone), "the closed tab's copy was not kept as a recent copy")?;
    ensure(e2.copy_exists(copy_left), "the other stuck tab's copy was deleted")?;

    // (2) 남은 탭이 늦게 동결 화면이 되면 이어 적던 항목이 빠져 세션에는 그 탭 하나만 적힌다
    ensure(wait_for(20000, || async { e2.tab(&stuck[1]).is_some_and(|t| t.frozen) }).await, "the late tab never became a frozen page")?;
    sleep(1200).await;
    let urls = saved_urls(&e2.data);
    ensure(urls.len() == 2 && count(&urls, left) == 1 && count(&urls, &ud) == 1, format!("late freeze saved the tab twice: {urls:?}"))?;
    ensure(e2.copy_exists(copy_left), "the copy was dropped when its tab landed")?;
    let saved = saved_session(&e2.data);
    let in_session = saved["windows"].as_array().into_iter().flatten().flat_map(|w| w["tabs"].as_array().cloned().unwrap_or_default()).find(|t| t["url"].as_str() == Some(left.as_str()));
    ensure(in_session.is_some_and(|t| t["copy"] == json!(copy_left)), format!("saved copy: {saved}"))?;

    // (3) 되살려도 한 번만 적히고, 복사본은 더는 쓰지 않으므로 지워진다
    e2.ctl.revive(&stuck[1]).await.map_err(err)?;
    ensure(wait_for(10000, || async { e2.url_of(&stuck[1]).await == *left }).await, format!("revive: {}", e2.url_of(&stuck[1]).await))?;
    sleep(1500).await;
    let urls = saved_urls(&e2.data);
    ensure(urls.len() == 2 && count(&urls, left) == 1, format!("revived tab saved twice: {urls:?}"))?;
    ensure(wait_for(5000, || async { !e2.copy_exists(copy_left) }).await, "the copy of the revived tab was kept")?;
    let _ = std::fs::remove_dir_all(&kept);
    Ok("a stuck tab closed during restore left the session and lost its copy; a late-landing tab was saved once with its copy, and once after reviving".into())
}

/// 세션 파일을 풀어 읽는다(시험의 컨트롤러는 기본 금고, 곧 이 프로세스의 키로 쓴다). 없거나 열리지 않으면 Null.
fn saved_session(data: &std::path::Path) -> Value {
    let vault = Settings::default().vault;
    tabripple_core::session::load(&vault, &data.join("session.json")).and_then(|s| serde_json::to_value(s).ok()).unwrap_or(Value::Null)
}

/// 세션 파일에 적힌 주소들(창 순서·탭 줄 순서).
fn saved_urls(data: &std::path::Path) -> Vec<String> {
    let saved = saved_session(data);
    saved["windows"].as_array().into_iter().flatten().flat_map(|w| w["tabs"].as_array().cloned().unwrap_or_default()).filter_map(|t| t["url"].as_str().map(String::from)).collect()
}

/// 주기 저장(`tick_ms`)이 한참 뒤인 설정에서, 탭을 닫으면 곧바로 세션에서 빠지고 모든 탭을 닫으면 빈 세션이 남아 다시 실행해도 옛 탭이 열리지 않는다
async fn close_all_saves_empty_session(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.tick_ms = 60_000;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let a = e.open("plain.html?a").await;
    let b = e.open("plain.html?b").await;
    e.open("blank.html").await;
    let c = e.ctl.list_tabs().into_iter().find(|t| t.url.contains("blank.html")).map(|t| t.id).ok_or("blank tab")?;
    e.ctl.close(&a).await.map_err(err)?;
    ensure(wait_for(5000, || async { saved_urls(&e.data) == [e.orig("plain.html?b"), e.orig("blank.html")] }).await, format!("closing a was not saved promptly: {:?}", saved_urls(&e.data)))?;
    e.ctl.close(&b).await.map_err(err)?;
    e.ctl.close(&c).await.map_err(err)?;
    ensure(wait_for(5000, || async { saved_urls(&e.data).is_empty() && e.data.join("session.json").exists() }).await, format!("empty session not saved: {:?}", saved_urls(&e.data)))?;
    // 마지막 창이 닫힌 뒤 앱이 끝나기 전의 마지막 저장: 이후에는 저장이 막힌다
    e.ctl.finish_when_windows_closed(1000).await;
    ensure(e.ctl.is_shutting_down() && saved_urls(&e.data).is_empty(), "final save after the last window closed")?;
    let kept = temp_dir("saved-empty");
    copy_dir(&e.data, &kept).map_err(err)?;
    drop(e);
    let e2 = Env::with_data(fx, kept.clone(), tweak).await;
    e2.ctl.restore_session().await;
    sleep(1500).await;
    let urls: Vec<String> = e2.ctl.list_tabs().into_iter().map(|t| t.url).collect();
    ensure(urls.iter().all(|u| u == "about:blank"), format!("old tabs came back: {urls:?}"))?;
    let _ = std::fs::remove_dir_all(&kept);
    Ok("tab close saved within the debounce (tick 60 s); closing everything left an empty session; relaunch opened only the start tab".into())
}

/// 에이전트 작업공간의 탭(`keep_out_of_session`)과 그 탭이 연 탭은 세션 파일에 들어가지 않는다: 다음 실행에 사용자 창으로 되살아나지 않는다
async fn agent_tabs_stay_out_of_the_session(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.tick_ms = 300;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    e.open("plain.html?user").await;
    let agent = e.open("plain.html?agent").await;
    e.ctl.keep_out_of_session(&agent);
    // 에이전트 탭이 연 탭(팝업): 아무도 따로 표시하지 않아도 연 탭을 따라 빠진다
    let s = e.session(&agent).await;
    let popup_url = e.fx.url("plain.html?popup");
    e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": format!("window.open('{popup_url}')"), "userGesture": true })).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.ctl.list_tabs().iter().any(|t| t.opener.as_deref() == Some(agent.as_str()) && t.url.contains("popup")) }).await, "popup not listed")?;
    e.open("plain.html?late").await;
    ensure(wait_for(5000, || async { saved_urls(&e.data).contains(&e.orig("plain.html?late")) }).await, format!("session not saved: {:?}", saved_urls(&e.data)))?;
    let urls = saved_urls(&e.data);
    ensure(urls.contains(&e.orig("plain.html?user")), format!("the user tab left the session: {urls:?}"))?;
    ensure(!urls.iter().any(|u| u.contains("agent") || u.contains("popup")), format!("agent tabs were saved: {urls:?}"))?;
    // 마지막 저장(종료)도 같다
    e.ctl.begin_shutdown();
    let urls = saved_urls(&e.data);
    ensure(urls.len() == 2 && !urls.iter().any(|u| u.contains("agent") || u.contains("popup")), format!("final save: {urls:?}"))?;
    Ok("workspace tab and the popup it opened stayed out of the periodic and the final save; user tabs kept".into())
}

/// 이탈 확인 창이 뜬 탭이 있을 때 종료를 시작했다가 창에서 취소하면: 저장이 다시 시작되고(이후 닫은 탭이 세션에서 빠진다), 다음 종료는 그때 상태를 저장한다
async fn cancelled_quit_resumes_saving(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.tick_ms = 400;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let g = e.open("beforeunload.html").await;
    let b = e.open("plain.html?b").await;
    e.ctl.activate(&g).await.map_err(err)?;
    e.click(&g, 100.0, 100.0).await; // 눌러 본 페이지만 이탈 확인 창을 띄운다
    let sg = e.session(&g).await;
    e.cdp.page(&sg, "Page.enable", json!({})).await.map_err(err)?;
    let both = [e.orig("beforeunload.html"), e.orig("plain.html?b")];
    ensure(wait_for(8000, || async { let u = saved_urls(&e.data); both.iter().all(|x| u.contains(x)) }).await, format!("saved: {:?}", saved_urls(&e.data)))?;

    // 종료 시작: 마지막 저장 뒤 저장이 막힌다. 탭을 하나 닫아도 세션에 그대로 남는다
    let mut rx = e.cdp.subscribe();
    e.ctl.begin_shutdown();
    ensure(e.ctl.is_shutting_down(), "shutdown flag")?;
    e.ctl.close(&b).await.map_err(err)?;
    sleep(1200).await;
    ensure(saved_urls(&e.data).contains(&e.orig("plain.html?b")), "a tab closed during shutdown left the session")?;
    // 창을 닫으려 하면 이탈 확인 창이 뜬다
    e.cdp.page(&sg, "Page.close", json!({})).await.map_err(err)?;
    let mut opened = false;
    let end = Instant::now() + Duration::from_secs(8);
    while !opened && Instant::now() < end {
        while let Ok(ev) = rx.try_recv() {
            opened |= ev.method == "Page.javascriptDialogOpening" && ev.params["type"] == json!("beforeunload");
        }
        sleep(100).await;
    }
    ensure(opened, "no beforeunload dialog (did the page get a user gesture?)")?;
    ensure(e.ctl.is_shutting_down(), "still shutting down while the dialog is open")?;
    e.cdp.page(&sg, "Page.handleJavaScriptDialog", json!({ "accept": false })).await.map_err(err)?;
    ensure(wait_for(5000, || async { !e.ctl.is_shutting_down() }).await, "shutdown flag stayed set after the dialog was cancelled")?;

    // 이어서 하는 탭 변화가 저장된다: 닫은 b는 빠진 채, 새 탭은 들어온다
    ensure(wait_for(5000, || async { saved_urls(&e.data) == [e.orig("beforeunload.html")] }).await, format!("after cancel: {:?}", saved_urls(&e.data)))?;
    let n = e.open("plain.html?n").await;
    ensure(wait_for(5000, || async { saved_urls(&e.data).contains(&e.orig("plain.html?n")) }).await, format!("new tab not saved after cancel: {:?}", saved_urls(&e.data)))?;
    e.ctl.close(&n).await.map_err(err)?;
    ensure(wait_for(5000, || async { !saved_urls(&e.data).contains(&e.orig("plain.html?n")) }).await, "closed tab stayed in the session after cancel")?;
    // 다음 진짜 종료는 지금 상태를 저장한다
    let m = e.open("plain.html?m").await;
    ensure(wait_for(3000, || async { e.tab(&m).is_some() }).await, "tab m")?;
    e.ctl.begin_shutdown();
    ensure(saved_urls(&e.data).contains(&e.orig("plain.html?m")), format!("final save after the cancelled quit: {:?}", saved_urls(&e.data)))?;
    Ok("cancelled beforeunload during shutdown resumed saving; later close/open saved; the next quit saved the current tabs".into())
}

/// 종료를 시작하면 에이전트 탭(`keep_out_of_session`)은 이탈 확인 창 없이 닫히고, 그래도 종료 중에 에이전트 탭이 이탈 확인 창을 띄우면 컨트롤러가 "떠나기"로 답한다
/// (화면 밖 작업공간 창의 확인 창은 답할 사람이 없어 앱이 끝나지 않았다). 사용자 탭의 확인 창은 그대로 남는다(사용자가 답한다). 종료 중이 아닐 때의 에이전트 탭 확인 창도 건드리지 않는다.
async fn quit_leaves_agent_tab_unload_prompt(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.tick_ms = 400;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let agent = e.open("beforeunload.html?agent").await;
    let user = e.open("beforeunload.html?user").await;
    e.ctl.keep_out_of_session(&agent);
    let (sa, su) = (e.session(&agent).await, e.session(&user).await);
    for (id, sess) in [(&agent, &sa), (&user, &su)] {
        e.cdp.page(sess, "Page.enable", json!({})).await.map_err(err)?;
        e.ctl.activate(id).await.map_err(err)?;
        e.click(id, 100.0, 100.0).await; // 눌러 본 페이지만 이탈 확인 창을 띄운다
    }
    // 종료 중이 아니면 에이전트 탭의 확인 창도 그대로 둔다
    let mut rx = e.cdp.subscribe();
    e.cdp.page(&sa, "Page.close", json!({})).await.map_err(err)?;
    let mut opened = false;
    let end = Instant::now() + Duration::from_secs(8);
    while !opened && Instant::now() < end {
        while let Ok(ev) = rx.try_recv() {
            opened |= ev.method == "Page.javascriptDialogOpening" && ev.session.as_deref() == Some(sa.as_str());
        }
        sleep(100).await;
    }
    ensure(opened, "no beforeunload dialog on the agent tab (did the page get a user gesture?)")?;
    sleep(1500).await;
    ensure(e.tab(&agent).is_some(), "the agent tab's prompt was answered although the app was not quitting")?;
    e.cdp.page(&sa, "Page.handleJavaScriptDialog", json!({ "accept": false })).await.map_err(err)?;
    sleep(300).await;

    // 종료 시작: 에이전트 탭은 이탈 확인 창 없이 닫히고 사용자 탭은 그대로다
    let b = e.open("beforeunload.html?agent-b").await;
    e.ctl.keep_out_of_session(&b);
    let sb = e.session(&b).await;
    e.cdp.page(&sb, "Page.enable", json!({})).await.map_err(err)?;
    e.ctl.activate(&b).await.map_err(err)?;
    e.click(&b, 100.0, 100.0).await;
    let mut rx = e.cdp.subscribe();
    e.ctl.begin_shutdown();
    ensure(wait_for(8000, || async { e.tab(&agent).is_none() && e.tab(&b).is_none() }).await, "the agent tabs stayed open after the shutdown began")?;
    let mut prompted = false;
    while let Ok(ev) = rx.try_recv() {
        prompted |= ev.method == "Page.javascriptDialogOpening";
    }
    ensure(!prompted, "closing the agent tabs at shutdown opened an unload prompt")?;
    ensure(e.tab(&user).is_some() && !e.ctl.is_kept_out_of_session(&user), "the user tab was closed or counted as an agent tab")?;

    // 보강: 종료 중에 늦게 생긴 에이전트 탭이 크롬의 방식으로 닫히며 이탈 확인 창을 띄우면 컨트롤러가 "떠나기"로 답한다
    let c = e.open("beforeunload.html?agent-c").await;
    e.ctl.keep_out_of_session(&c);
    let sc = e.session(&c).await;
    e.cdp.page(&sc, "Page.enable", json!({})).await.map_err(err)?;
    e.ctl.activate(&c).await.map_err(err)?;
    e.click(&c, 100.0, 100.0).await;
    e.cdp.page(&sc, "Page.close", json!({})).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.tab(&c).is_none() }).await, "a late agent tab stayed open during shutdown (its unload prompt was not answered)")?;

    // 사용자 탭의 확인 창은 사용자가 답한다
    let mut rx = e.cdp.subscribe();
    e.cdp.page(&su, "Page.close", json!({})).await.map_err(err)?;
    let mut user_opened = false;
    let end = Instant::now() + Duration::from_secs(8);
    while !user_opened && Instant::now() < end {
        while let Ok(ev) = rx.try_recv() {
            user_opened |= ev.method == "Page.javascriptDialogOpening" && ev.session.as_deref() == Some(su.as_str());
        }
        sleep(100).await;
    }
    ensure(user_opened, "no beforeunload dialog on the user tab")?;
    sleep(1500).await;
    ensure(e.tab(&user).is_some() && e.ctl.is_shutting_down(), "the user tab's prompt was answered for the user")?;
    e.cdp.page(&su, "Page.handleJavaScriptDialog", json!({ "accept": false })).await.map_err(err)?;
    Ok("shutdown closed the agent tabs without an unload prompt and kept the user tab; a late agent tab's prompt was answered; a user tab's prompt stayed for the user; outside shutdown nothing was answered".into())
}

/// 앱을 끝내려 할 때(`app/src/quit.rs`) 크롬처럼 확인을 먼저 받으려면 어느 탭이 이탈 확인 창을 띄울지 미리 알아야 한다.
/// - 사용자가 건드린 문서에 beforeunload 처리기가 있는 사용자 탭만 가려낸다(건드리지 않은 것, 처리기가 없는 것, 에이전트 탭은 아니다).
/// - `begin_quit`은 세션만 닫고 에이전트 탭은 건드리지 않는다(확인 창에서 취소될 수 있다). `close_agent_tabs`가 닫는다.
/// - 확인 창이 떠 있는 동안 `open_unload_prompts`가 그 탭을 알려 주고, 취소(머물기)로 닫히면 종료 상태가 되돌려진다.
async fn quit_finds_tabs_that_ask_to_leave(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.tick_ms = 400;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let touched = e.open("beforeunload.html?touched").await;
    let untouched = e.open("unload-guard.html?untouched").await;
    let plain = e.open("plain.html?plain").await;
    let agent = e.open("beforeunload.html?agent").await;
    e.ctl.keep_out_of_session(&agent);
    for id in [&touched, &plain, &agent] {
        e.ctl.activate(id).await.map_err(err)?;
        e.click(id, 100.0, 100.0).await; // 눌러 본 페이지만 이탈 확인 창을 띄운다
    }
    let _ = &untouched;
    let found = e.ctl.unload_prompt_tabs(3000).await;
    ensure(found == [touched.clone()], format!("tabs that will ask: {found:?}, want only the touched guard page {touched}"))?;
    ensure(e.ctl.open_unload_prompts().is_empty(), "a prompt is open before anything was closed")?;

    // 종료를 시작해도 에이전트 탭은 그대로다. 그 탭은 확인 뒤에 닫는다
    e.ctl.begin_quit();
    ensure(e.ctl.is_shutting_down(), "shutdown flag")?;
    sleep(1500).await;
    ensure(e.tab(&agent).is_some(), "begin_quit closed the agent tab")?;
    // 확인 창: 닫아 보면 뜨고, 떠 있는 동안 그 탭이 알려진다
    let st = e.session(&touched).await;
    e.cdp.page(&st, "Page.enable", json!({})).await.map_err(err)?;
    e.cdp.page(&st, "Page.close", json!({})).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.ctl.open_unload_prompts() == [touched.clone()] }).await, format!("open prompts: {:?}", e.ctl.open_unload_prompts()))?;
    ensure(e.ctl.is_shutting_down(), "still shutting down while the prompt is open")?;
    // 머물기: 종료 상태가 되돌려지고, 열린 확인 창 목록도 비워진다. 에이전트 탭도 아직 열려 있다
    e.cdp.page(&st, "Page.handleJavaScriptDialog", json!({ "accept": false })).await.map_err(err)?;
    ensure(wait_for(5000, || async { !e.ctl.is_shutting_down() && e.ctl.open_unload_prompts().is_empty() }).await, "the cancelled prompt did not end the shutdown")?;
    ensure(e.tab(&touched).is_some() && e.tab(&agent).is_some(), "a tab was lost although the user stayed")?;

    // 다시 종료해 확인을 마치면 에이전트 탭이 닫힌다
    e.ctl.begin_quit();
    e.ctl.close_agent_tabs();
    ensure(wait_for(8000, || async { e.tab(&agent).is_none() }).await, "close_agent_tabs left the agent tab open")?;
    ensure(e.tab(&touched).is_some(), "the user tab was closed with the agent tabs")?;
    Ok("only the touched user tab with a handler was reported; begin_quit left the agent tab; the open prompt was listed and a cancel ended the shutdown; close_agent_tabs closed the agent tab".into())
}

/// 앱에서 새 탭은 컨트롤러가 붙는 데 몇 초 걸릴 수 있다(그동안 페이지는 이미 떠서 사용자가 누르고 글을 친다). 그 사이 Cmd+Q를 누르면
/// 끝내기 전 가려내기가 그 탭을 놓쳐(붙음 표시만 보고 건너뛰었다) 확인 없이 다른 탭이 모두 닫히고, 그 탭의 확인 창은 닫는 중에야 떴다.
async fn quit_finds_a_prompting_tab_before_it_is_attached(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    e.ctl.inject_prepare_delay(6000);
    let tab = e.ctl.open(&e.fx.url("beforeunload.html?slow-attach"), false).await.map_err(err)?;
    e.ctl.inject_prepare_delay(0);
    ensure(wait_for(10_000, || async { e.eval(&tab, "document.readyState").await == json!("complete") }).await, "the page did not load")?;
    e.click(&tab, 100.0, 100.0).await;
    ensure(e.eval(&tab, "navigator.userActivation.hasBeenActive").await == json!(true), "the click did not activate the page")?;
    ensure(e.tab(&tab).is_some_and(|t| !t.attached), "the controller had already attached: the delay did not hold")?;
    let found = e.ctl.unload_prompt_tabs(700).await;
    ensure(e.tab(&tab).is_some_and(|t| !t.attached), "the controller attached during the probe")?;
    ensure(found == [tab.clone()], format!("tabs that will ask before the controller attached: {found:?}, want {tab}"))?;
    Ok("a loaded, clicked tab with a beforeunload handler was found while the controller was still attaching to it".into())
}

/// 동결 결과가 복사본 없는 자리표시 화면인가(동결되지 않았으면 오류).
fn placeholder_of(o: &FreezeOutcome) -> Result<bool, String> {
    match o {
        FreezeOutcome::Frozen { placeholder, replaced: true, .. } => Ok(*placeholder),
        other => Err(format!("not frozen: {other:?}")),
    }
}

/// 데이터 폴더(복사본·세션·보관 목록) 어디에든 이 글자가 적혀 있는 파일들.
fn files_containing(dir: &std::path::Path, needle: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if std::fs::read(&p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())) {
                hits.push(p.display().to_string());
            }
        }
    }
    hits
}

/// 저장소에 있는 복사본 폴더 수.
fn copy_dirs(data: &std::path::Path) -> usize {
    std::fs::read_dir(data.join("copies")).map(|r| r.flatten().filter(|e| e.path().is_dir()).count()).unwrap_or(0)
}

/// 세션 파일의 탭들.
fn saved_tabs(data: &std::path::Path) -> Vec<Value> {
    let saved = saved_session(data);
    saved["windows"].as_array().into_iter().flatten().flat_map(|w| w["tabs"].as_array().cloned().unwrap_or_default()).collect()
}

/// `Cache-Control: no-store` 문서도 보통 문서처럼 복사본을 만든다(자리표시 화면이 아니다). 복사본은 다른 복사본처럼 암호화돼 디스크에 있고 평문은 어디에도 없다.
/// 리다이렉트 끝 문서 기준, 같은 문서 안 이동(pushState)은 그대로, 같은 탭에서 다른 문서로 가면 그 문서 기준. 복사본이 보이고 눌러서 같은 위치로 되살아난다.
/// 복사본에는 no-store로 적혀 에이전트의 문서 종류 판단(`doc_kind_now`)은 그대로 no-store다.
async fn no_store_gets_an_encrypted_copy(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| s.restore_session = true;
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let mut notes = Vec::new();

    // 1) no-store 문서: 복사본(그림·글자·링크)이 디스크에 있고, 위치·제목 유지
    let a = e.open("secret.html?nostore").await;
    e.eval(&a, "scrollTo(0, 1200)").await;
    sleep(400).await;
    e.ctl.refresh_overlay(&a).await.map_err(err)?;
    let out = e.freeze_after_hiding(&a).await;
    ensure(!placeholder_of(&out)?, format!("no-store page was frozen as a placeholder: {out:?}"))?;
    ensure(copy_dirs(&e.data) == 1 && e.ctl.copy_bytes() > 0, "no copy was written for the no-store page")?;
    let furl = e.url_of(&a).await;
    ensure(!furl.contains("lz=1"), format!("a placeholder url: {furl}"))?;
    ensure(nav_registered(&e, &a).await, "the freeze navigation was not registered for the request filter")?;
    ensure(e.tab(&a).is_some_and(|t| t.frozen && t.url == e.orig("secret.html?nostore")), "tab view should list the original url as frozen")?;
    let imgs = e.eval(&a, "document.querySelectorAll('img').length").await.as_i64().unwrap_or(0);
    let shown = e.eval(&a, "document.body.innerText").await;
    let scripts = e.eval(&a, "document.scripts.length").await;
    ensure(imgs > 0 && shown.as_str().is_some_and(|t| t.contains("secret-balance")), format!("the frozen page does not show the copy: imgs={imgs} text={shown}"))?;
    ensure(scripts == json!(0), "the frozen page must have no script")?;
    ensure(e.ctl.doc_kind_now(&a).await.map_err(err)? == tabripple_core::doc::DocKind::NoStore, "the copy of a no-store page is not judged no-store")?;
    ensure(wait_for(5000, || async { saved_tabs(&e.data).iter().any(|t| t["url"] == json!(e.orig("secret.html?nostore")) && t["copy"].is_string()) }).await, format!("session: {:?}", saved_tabs(&e.data)))?;
    notes.push("no-store -> copy on disk, shown as the copy, listed in session with its copy");

    // 2) 리다이렉트 끝이 no-store든 아니든 복사본이 있다. 보통 문서의 복사본은 no-store로 적히지 않는다
    let b = e.open("redirect?to=secret.html%3Fnostore%26r").await;
    ensure(e.is_orig(&b, "secret.html?nostore&r").await, format!("redirect landed on {}", e.url_of(&b).await))?;
    ensure(!placeholder_of(&e.freeze_after_hiding(&b).await)?, "redirect to a no-store page got a placeholder")?;
    let c = e.open("redirect?nostore&to=long.html").await;
    ensure(e.is_orig(&c, "long.html").await, "redirect to long.html")?;
    ensure(!placeholder_of(&e.freeze_after_hiding(&c).await)?, "a cacheable final page after a no-store redirect hop should get a copy")?;
    ensure(e.ctl.doc_kind_now(&c).await.map_err(err)? == tabripple_core::doc::DocKind::Plain, "a cacheable page's copy is judged no-store")?;
    ensure(copy_dirs(&e.data) == 3, format!("copies {}", copy_dirs(&e.data)))?;
    notes.push("redirects: every final page gets a copy, only the no-store ones are marked");

    // 3) 같은 문서 안의 이동(pushState)도 복사본
    let d = e.open("spa-search.html?nostore").await;
    e.eval(&d, "history.pushState({}, '', '?q=moved')").await;
    sleep(300).await;
    ensure(!placeholder_of(&e.freeze_after_hiding(&d).await)?, "pushState route of a no-store document got a placeholder")?;
    notes.push("same-document navigation");

    // 4) 같은 탭에서 보통 문서 → no-store 문서로 가도 복사본
    let f = e.open("plain.html?f").await;
    let sf = e.session(&f).await;
    e.cdp.page(&sf, "Page.navigate", json!({ "url": e.orig("secret.html?nostore&f") })).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.is_orig(&f, "secret.html?nostore&f").await && e.eval(&f, "document.readyState").await == json!("complete") }).await, "navigate to no-store")?;
    sleep(300).await;
    ensure(!placeholder_of(&e.freeze_after_hiding(&f).await)?, "navigated no-store page got a placeholder")?;
    ensure(copy_dirs(&e.data) == 5, format!("copies {}", copy_dirs(&e.data)))?;
    notes.push("document changes in the same tab are followed");

    // 어디에도 no-store 문서의 본문이 평문으로 남지 않았다(복사본·세션·보관 목록)
    let leaks = files_containing(&e.data, "secret-balance");
    ensure(leaks.is_empty(), format!("no-store content on disk in plaintext: {leaks:?}"))?;

    // 복사본을 눌러 같은 위치로 되살린다
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(800).await;
    e.click(&a, 900.0, 600.0).await;
    ensure(wait_for(10000, || async { e.is_orig(&a, "secret.html?nostore").await }).await, format!("did not revive on click: {}", e.url_of(&a).await))?;
    ensure(wait_for(10000, || async { (e.scroll_y(&a).await - 1200).abs() <= 2 }).await, format!("revived at {}", e.scroll_y(&a).await))?;
    notes.push("click revived at scroll 1200");
    Ok(notes.join("; "))
}

/// 브라우저 대상 정보의 제목(탭 줄에 보이는 제목).
async fn target_title(e: &Env, id: &str) -> String {
    let r = e.cdp.browser("Target.getTargetInfo", json!({ "targetId": id })).await.unwrap();
    r["targetInfo"]["title"].as_str().unwrap_or("").to_string()
}

/// 동결 탭: 탭 줄 제목은 원래 제목 그대로이고(표지 없음) 아이콘은 받아 둔 사이트 아이콘으로 만든 `data:` 주소다. 탭 표·목록·세션·보관 목록에도 원래 제목이 들어간다.
/// 되살리면 제목과 아이콘이 곧바로 원래대로다.
async fn frozen_tab_mark_and_icon(fx: &Arc<Fixtures>) -> Res {
    let mark = tabripple_core::frozen_mark::MARK;
    let e = Env::new(fx, |s| {
        s.restore_session = true;
        s.tick_ms = 400;
    })
    .await;
    e.ctl.restore_session().await;
    let a = e.open("icon.html").await;
    ensure(target_title(&e, &a).await == "Mail 메일", "live tab title")?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    ensure(wait_for(8000, || async { tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await) }).await, format!("the tab is not on the frozen page: {}", e.url_of(&a).await))?;
    ensure(wait_for(8000, || async { target_title(&e, &a).await == "Mail 메일" }).await, format!("frozen title {:?}", target_title(&e, &a).await))?;
    let href = e.eval(&a, "document.querySelector('link[rel=icon]').href").await;
    ensure(href.as_str().is_some_and(|h| h.starts_with("data:image/svg+xml;base64,")), format!("icon href {href}"))?;
    let embedded = e.eval(&a, "atob(document.querySelector('link[rel=icon]').href.split(',')[1])").await;
    // 받아 둔 사이트 아이콘(/fav.svg)이 그림으로 들어 있다
    ensure(embedded.as_str().is_some_and(|s| s.contains("<image href=\"data:image/svg+xml;base64,") && s.contains("stroke-dasharray")), format!("composed icon {embedded}"))?;
    // 탭 표·목록에는 원래 제목
    ensure(wait_for(5000, || async { e.tab(&a).is_some_and(|t| t.frozen && t.title == "Mail 메일") }).await, format!("tab view title {:?}", e.tab(&a).map(|t| t.title)))?;
    // 세션에도 원래 제목
    let ok = wait_for(6000, || async {
        let tabs = saved_tabs(&e.data);
        tabs.iter().any(|t| t["url"] == json!(e.orig("icon.html")) && t["title"] == json!("Mail 메일")) && tabs.iter().all(|t| !t["title"].as_str().unwrap_or("").starts_with(mark))
    })
    .await;
    ensure(ok, format!("session titles {:?}", saved_tabs(&e.data).iter().map(|t| t["title"].clone()).collect::<Vec<_>>()))?;
    // 되살리면 곧바로 원래 제목과 아이콘
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(800).await;
    e.click(&a, 400.0, 400.0).await;
    ensure(wait_for(10000, || async { e.is_orig(&a, "icon.html").await }).await, "did not revive")?;
    ensure(wait_for(5000, || async { target_title(&e, &a).await == "Mail 메일" }).await, format!("revived title {:?}", target_title(&e, &a).await))?;
    ensure(e.eval(&a, "document.querySelector('link[rel=icon]').getAttribute('href')").await == json!("/fav.svg"), "revived page lost its own icon")?;
    ensure(wait_for(5000, || async { e.tab(&a).is_some_and(|t| !t.frozen && t.title == "Mail 메일") }).await, "revived tab view")?;
    drop(e);

    // 보관 목록에도 원래 제목
    let e = Env::new(fx, |s| {
        s.auto_archive = true;
        s.max_tabs = 2;
    })
    .await;
    let b = e.open("icon.html?b").await;
    frozen_info(&e.freeze_after_hiding(&b).await)?;
    ensure(wait_for(8000, || async { tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&b).await) }).await, "second tab is not on the frozen page")?;
    e.ctl.sweep().await;
    ensure(wait_for(8000, || async { e.tab(&b).is_none() }).await, "the frozen tab was not archived")?;
    let all = e.ctl.archive_search("");
    ensure(all.iter().any(|x| x.title == "Mail 메일") && all.iter().all(|x| !x.title.starts_with(mark)), format!("archive titles {:?}", all.iter().map(|x| x.title.clone()).collect::<Vec<_>>()))?;
    Ok("frozen tab: plain title and composed data: icon; tab view, session and archive hold the original title; revive restored title and icon".into())
}

/// 양식 전송(POST)의 결과 문서는 동결하지 않는다(되살리면 GET이 된다). POST 뒤 303으로 GET 화면에 온 경우(PRG)는 동결한다.
/// 다른 곳으로 이동하면 그 문서는 동결된다. 세션에는 POST 결과로 적혀, 다시 켜면 복사본이 보이고 그 뒤에서 주소를 GET으로 연다(양식은 다시 전송하지 않는다).
async fn post_result_is_frozen_and_reloads_by_get(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| s.restore_session = true;
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &button_of("go")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-result").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    let shown = e.eval(&a, "document.getElementById('m').textContent").await;
    ensure(shown == json!("method POST body [q=order-42]"), format!("post result shows {shown}"))?;
    sleep(300).await;
    // 양식 전송(POST)의 결과도 복사본으로 얼린다(다시 전송하지 않는다: 복사본은 정지 화면이다)
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("post result: {m}"))?;
    ensure(wait_for(5000, || async { saved_tabs(&e.data).iter().any(|t| t["url"] == json!(e.orig("post-result")) && t["post"] == json!(true)) }).await, format!("session: {:?}", saved_tabs(&e.data)))?;

    // PRG: 결과 화면은 GET 문서라 동결된다
    let b = e.open("post-form.html").await;
    e.ctl.activate(&b).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&b, &button_of("prg")).await;
    ensure(wait_for(8000, || async { e.is_orig(&b, "plain.html?prg").await && e.eval(&b, "document.readyState").await == json!("complete") }).await, "prg did not land")?;
    sleep(300).await;
    frozen_info(&e.freeze_after_hiding(&b).await).map_err(|m| format!("PRG result: {m}"))?;

    // POST 결과에서 링크로 떠나면 그 문서는 동결된다
    let c = e.open("post-form.html").await;
    e.ctl.activate(&c).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&c, &button_of("go")).await;
    ensure(wait_for(8000, || async { e.is_orig(&c, "post-result").await && e.eval(&c, "document.readyState").await == json!("complete") }).await, "second post")?;
    e.click_at(&c, &center_of("away")).await;
    ensure(wait_for(8000, || async { e.is_orig(&c, "plain.html?away").await && e.eval(&c, "document.readyState").await == json!("complete") }).await, "did not leave the post result")?;
    sleep(300).await;
    frozen_info(&e.freeze_after_hiding(&c).await).map_err(|m| format!("after leaving the post result: {m}"))?;

    // Verify the actual saved copy, including any requests made during startup.
    sleep(1500).await;
    e.ctl.begin_shutdown();
    let copy = saved_tabs(&e.data).into_iter().find(|t| t["url"] == json!(e.orig("post-result")) && t["post"] == json!(true))
        .and_then(|t| t["copy"].as_str().map(str::to_owned)).ok_or_else(|| "missing saved POST copy id".to_string())?;
    let posts = support::hits("POST post-result");
    let kept = temp_dir("post-data");
    copy_dir(&e.data, &kept).map_err(err)?;
    drop(e);
    let e2 = Env::with_data(fx, kept.clone(), tweak).await;
    e2.ctl.restore_session().await;
    let held = wait_for(10000, || async { e2.ctl.list_tabs().iter().any(|t| t.url == e2.orig("post-result")) }).await;
    ensure(held, format!("post tab missing after restart: {:?}", e2.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;
    let p = e2.ctl.list_tabs().into_iter().find(|t| t.url == e2.orig("post-result")).unwrap();
    let pu = e2.url_of(&p.id).await;
    // 복사본이 디스크에 남아 있으면 그 복사본(정지 화면)으로, 없으면 자리표시로 열린다
    ensure(p.frozen && pu.contains(&format!("/f/{copy}?")) && pu.contains("&p=1") && !pu.contains("lz=1"),
           format!("post tab should be restored from its saved copy: {pu}"))?;
    // 복사본 탭을 보면(오래 보기 설정, 앱 기본값) 곧바로 주소를 GET으로 불러온다: 양식 내용은 다시 보내지 않는다
    let mut s = e2.ctl.settings();
    s.dwell_revive_ms = 150;
    e2.ctl.set_settings(s);
    e2.ctl.activate(&p.id).await.map_err(err)?;
    ensure(wait_for(10000, || async { e2.is_orig(&p.id, "post-result").await }).await, "viewing the copy did not load the address")?;
    ensure(wait_for(5000, || async { e2.eval(&p.id, "document.getElementById('m') && document.getElementById('m').textContent").await == json!("method GET body []") }).await, "the re-opened page should be a plain GET")?;
    ensure(support::hits("POST post-result") == posts, "the form was sent again")?;
    drop(e2);
    let _ = std::fs::remove_dir_all(&kept);
    Ok("POST result frozen with a copy and saved as post; PRG result and the page after leaving were frozen; after restart the copy was shown and viewing it loaded the address as a GET without a second POST".into())
}

/// 살아 있는 채로 앱을 끝낸 POST 결과 탭(마지막으로 보던 탭)도 복사본이 있다: 주기마다 떠 둔 복사본을 세션이 쓰고, 다시 켜면 그 복사본이 보이다가 주소가 GET으로 열린다.
/// 복사본이 없어 자리표시 화면이 되던 것이 원인이었다. 양식은 다시 전송하지 않는다.
async fn live_post_result_keeps_a_copy_across_a_restart(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.auto = true;
        s.live_recent = 10;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &button_of("go")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-result").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    // 떠 두는 복사본이 세션에 적힐 때까지(문서가 자리 잡은 뒤 몇 초 걸린다)
    let saved = wait_for(20000, || async { saved_tabs(&e.data).iter().any(|t| t["url"] == json!(e.orig("post-result")) && t["post"] == json!(true) && t["copy"].is_string()) }).await;
    ensure(saved, format!("the live POST tab has no copy in the session: {:?}", saved_tabs(&e.data)))?;
    // 탭은 그대로 살아 있다(복사본을 뜨느라 이동하지 않는다)
    ensure(e.is_orig(&a, "post-result").await && e.tab(&a).is_some_and(|t| !t.frozen), "taking the copy touched the live tab")?;
    e.ctl.begin_shutdown();
    let kept = temp_dir("post-live-data");
    copy_dir(&e.data, &kept).map_err(err)?;
    drop(e);
    let posts = support::hits("POST post-result");
    let e2 = Env::with_data(fx, kept.clone(), |s| {
        s.restore_session = true;
        s.dwell_revive_ms = 150;
    })
    .await;
    e2.ctl.restore_session().await;
    let found = wait_for(10000, || async { e2.ctl.list_tabs().iter().any(|t| t.url == e2.orig("post-result")) }).await;
    ensure(found, "the POST tab is missing after the restart")?;
    let p = e2.ctl.list_tabs().into_iter().find(|t| t.url == e2.orig("post-result")).unwrap();
    // 안내 글만 있는 자리표시 화면(lz=1)이 아니라 복사본이다
    let pu = e2.url_of(&p.id).await;
    ensure(!pu.contains("lz=1"), format!("the restored tab is the text placeholder, not the copy: {pu}"))?;
    e2.ctl.activate(&p.id).await.map_err(err)?;
    ensure(wait_for(10000, || async { e2.is_orig(&p.id, "post-result").await && e2.eval(&p.id, "document.getElementById('m') && document.getElementById('m').textContent").await == json!("method GET body []") }).await, "viewing the copy did not load the address as a GET")?;
    ensure(support::hits("POST post-result") == posts, "the form was sent again")?;
    drop(e2);
    let _ = std::fs::remove_dir_all(&kept);
    Ok("a live POST result tab got a copy that the session used; after restart it showed the copy and then loaded the address by GET, no second POST".into())
}

/// 양식 전송 결과의 주소를 GET으로 열면 오류 응답인 경우: 복사본으로 돌아와 기존 안내를 보이고, 더는 저절로 되살리지 않는다. 눌러야 다시 시도한다.
async fn failed_get_of_a_post_result_returns_to_the_copy(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| s.restore_session = true;
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &button_of("gone")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-gone").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    sleep(300).await;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("post result: {m}"))?;
    let posts = support::hits("POST post-gone");
    let gets = support::hits("post-gone") - posts;
    // 복사본을 보면 주소를 GET으로 불러 본다(오류 응답) → 복사본으로 돌아온다
    let mut s = e.ctl.settings();
    s.dwell_revive_ms = 150;
    e.ctl.set_settings(s);
    e.ctl.activate(&a).await.map_err(err)?;
    ensure(wait_for(10000, || async { support::hits("post-gone") - support::hits("POST post-gone") > gets }).await, "the address was never tried")?;
    let back = wait_for(10000, || async { let u = e.url_of(&a).await; tabripple_core::frozen_url::is_frozen(FETCH_BASE, &u) && u.contains("n=1") }).await;
    ensure(back, format!("did not return to the copy: {}", e.url_of(&a).await))?;
    sleep(500).await;
    let text = e.eval(&a, "document.body.innerText").await;
    ensure(text.as_str().is_some_and(|t| t.contains("양식을 제출해서")), format!("the existing notice is missing: {text}"))?;
    // 더는 저절로 열지 않는다
    let tried = support::hits("post-gone");
    sleep(1500).await;
    ensure(support::hits("post-gone") == tried && tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), "kept retrying the address by itself")?;
    ensure(support::hits("POST post-gone") == posts, "the form was sent again")?;
    Ok("a failed GET of the form result returned to the copy with the existing notice, without retrying or re-posting".into())
}

/// 되살리면 `history.state`(라우터가 문서 첫 스크립트에서 읽는다), 안쪽 스크롤 상자의 위치, 멈춘 `<video>`의 재생 위치가 돌아온다.
/// JSON으로 그대로 오가지 않는 상태(Date)는 돌려 놓지 않는다. 동결 화면에는 여전히 스크립트가 없다.
async fn revive_restores_page_state(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("spa-state.html").await;
    let state = json!({ "route": "detail", "id": 7, "list": [1, "two", null], "nested": { "ok": true } });
    e.eval(&a, &format!("history.pushState({state}, '', '?item=7')")).await;
    e.eval(&a, "document.querySelector('.sc').scrollTop = 2500").await;
    ensure(wait_for(8000, || async { e.eval(&a, "document.getElementById('v').readyState").await.as_i64().unwrap_or(0) >= 1 }).await, "video metadata did not load")?;
    e.eval(&a, "document.getElementById('v').currentTime = 4.2").await;
    ensure(wait_for(5000, || async { e.eval(&a, "Math.abs(document.getElementById('v').currentTime - 4.2) < 0.05 && !document.getElementById('v').seeking").await == json!(true) }).await, "seek did not happen")?;
    sleep(300).await;
    let out = e.freeze_after_hiding(&a).await;
    ensure(!placeholder_of(&out)?, format!("cacheable page frozen as placeholder: {out:?}"))?;
    ensure(e.eval(&a, "document.scripts.length").await == json!(0), "frozen page has scripts")?;
    e.ctl.revive(&a).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(&a, "spa-state.html?item=7").await }).await, format!("did not revive: {}", e.url_of(&a).await))?;
    ensure(wait_for(10000, || async { e.eval(&a, "document.readyState").await == json!("complete") }).await, "revived page did not load")?;
    let seen = e.eval(&a, "window.seenAtStart").await;
    let now = e.eval(&a, "JSON.stringify(history.state)").await;
    let want = state.to_string();
    let same = |v: &Value| v.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) == Some(state.clone());
    ensure(same(&seen), format!("the first script saw {seen}, want {want}"))?;
    ensure(same(&now), format!("history.state is {now}"))?;
    ensure(wait_for(10000, || async { (e.eval(&a, "document.querySelector('.sc').scrollTop").await.as_i64().unwrap_or(-1) - 2500).abs() <= 2 }).await,
        format!("inner scroll {}", e.eval(&a, "document.querySelector('.sc').scrollTop").await))?;
    ensure(wait_for(10000, || async { e.eval(&a, "Math.abs(document.getElementById('v').currentTime - 4.2) < 0.3").await == json!(true) }).await,
        format!("video at {}", e.eval(&a, "document.getElementById('v').currentTime").await))?;
    // 복원이 끝나면 상태 스크립트는 지워진다: 새로고침해도(상태는 크롬이 지킨다) 그대로이고, 상태를 비운 뒤 다시 와도 덮지 않는다
    sleep(2500).await;
    e.eval(&a, "history.replaceState(null, ''); location.reload()").await;
    sleep(300).await;
    ensure(wait_for(8000, || async { e.eval(&a, "document.readyState").await == json!("complete") }).await, "reload")?;
    ensure(e.eval(&a, "window.seenAtStart").await == json!("null"), "the state script outlived the restore")?;

    // JSON으로 그대로 오가지 않는 상태는 돌려 놓지 않는다
    let b = e.open("spa-state.html").await;
    e.eval(&b, "history.pushState({ when: new Date(0) }, '', '?d=1')").await;
    sleep(200).await;
    frozen_info(&e.freeze_after_hiding(&b).await)?;
    e.ctl.revive(&b).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(&b, "spa-state.html?d=1").await && e.eval(&b, "document.readyState").await == json!("complete") }).await, "revive b")?;
    ensure(e.eval(&b, "window.seenAtStart").await == json!("null"), "a non-JSON state was restored")?;
    Ok(format!("state {want} seen by the first script; inner scroll 2500; video at 4.2 s; non-JSON state skipped"))
}

/// 스크롤한 탭을 얼려(탭을 숨긴 채) 되살린다: `click`이면 사용자가 복사본을 보고 눌러 되살리고(덮개), 아니면 숨은 채로 되살린다.
/// 되살린 페이지가 다 불러와진 뒤 `read`(위치를 읽는 식)가 `want`로 돌아와 그대로 머무는지 본다. 돌아온 값들을 돌려준다.
async fn scrolled_tab_revived(e: &Env, path: &str, scroll: &str, read: &str, want: i64, click: bool, wait_ms: u64) -> Result<(String, Vec<i64>), String> {
    let a = e.open(path).await;
    e.eval(&a, scroll).await;
    ensure(wait_for(3000, || async { e.eval(&a, read).await.as_i64() == Some(want) }).await, format!("the page did not scroll to {want}: {}", e.eval(&a, read).await))?;
    sleep(400).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    if click {
        e.ctl.activate(&a).await.map_err(err)?;
        sleep(1000).await;
        e.click(&a, 900.0, 600.0).await;
    } else {
        e.ctl.revive(&a).await.map_err(err)?;
    }
    ensure(wait_for(15_000, || async { e.is_orig(&a, path).await && e.eval(&a, "document.readyState").await == json!("complete") }).await, format!("did not revive: {}", e.url_of(&a).await))?;
    let reached = wait_for(wait_ms, || async { e.eval(&a, read).await.as_i64() == Some(want) }).await;
    let mut seen = vec![e.eval(&a, read).await.as_i64().unwrap_or(-1)];
    ensure(reached, format!("the revived page is at {seen:?} instead of {want}"))?;
    for _ in 0..4 {
        sleep(500).await;
        seen.push(e.eval(&a, read).await.as_i64().unwrap_or(-1));
    }
    ensure(seen.iter().all(|v| *v == want), format!("the position drifted after it was restored: {seen:?}"))?;
    Ok((a, seen))
}

/// 문서가 아니라 body 자신이 스크롤되는 앱 셸(`html { overflow: hidden } body { height: 100%; overflow: auto }`)의 위치도 되살린다.
/// 안쪽 칸을 찾는 식이 `body *`만 훑어 body를 빠뜨려서, 이런 페이지는 얼렸다 되살리면 늘 맨 위였다.
async fn a_page_whose_body_scrolls_is_restored_at_that_position(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (_, seen) = scrolled_tab_revived(&e, "scrollrest-shell.html?mode=body", "document.body.scrollTop = 3000", "Math.round(document.body.scrollTop)", 3000, true, 10_000).await?;
    Ok(format!("body scrollTop restored to {seen:?}"))
}

/// 앞 글자가 불러올 때마다 달라지는 안쪽 칸(새 글이 위에 붙는 대화·소식 목록, id 없는 구조 경로)도 같은 칸으로 찾아 위치를 되살린다.
/// 칸을 앞 글자의 해시로만 알아보아서, 글이 조금만 달라져도 칸을 못 찾고 맨 위로 돌아왔다.
async fn an_inner_pane_whose_first_text_changed_is_restored(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let path = "scrollrest-shell.html?mode=pane&vary=1";
    let first = "document.querySelector('main p').textContent";
    let a = e.open(path).await;
    let before = e.eval(&a, first).await;
    e.eval(&a, "document.querySelector('main').scrollTop = 3000").await;
    sleep(400).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.revive(&a).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.is_orig(&a, path).await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "did not revive")?;
    let after = e.eval(&a, first).await;
    ensure(before != after, format!("the fixture's first text did not change ({before})"))?;
    ensure(wait_for(10_000, || async { e.eval(&a, "Math.round(document.querySelector('main').scrollTop)").await == json!(3000) }).await, format!("the pane is at {}", e.eval(&a, "document.querySelector('main').scrollTop").await))?;
    sleep(1800).await;
    ensure(e.eval(&a, "Math.round(document.querySelector('main').scrollTop)").await == json!(3000), "the pane drifted")?;
    Ok(format!("the pane started with {before}, then {after}; restored at 3000"))
}

/// `scrollrest-panes.html`을 연 탭에서 `scroll`로 위치를 만든 뒤 얼려 되살리고, 되살린 문서가 다 불러와질 때까지 기다린다. 탭 id를 돌려준다.
async fn panes_fixture_revived(e: &Env, path: &str, scroll: &str) -> Result<String, String> {
    let a = e.open(path).await;
    e.eval(&a, scroll).await;
    sleep(400).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.revive(&a).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.is_orig(&a, path).await && e.eval(&a, "document.readyState").await == json!("complete") }).await, format!("did not revive: {}", e.url_of(&a).await))?;
    Ok(a)
}

/// 진짜 칸이 그려지기 전에 같은 자리에 다른 요소(활동 목록)가 먼저 뜨면, 표지가 달라진 칸을 대신 쓰더라도(문서를 다 불러온 뒤에야) 그것으로 찾기를 끝내지 않는다.
/// 진짜 받은편지함이 나중에 같은 자리에 나타나면 그 칸을 저장 위치로 맞춘다. 예전에는 대신 쓴 칸을 맞추면 그 칸을 목록에서 빼 진짜 칸은 맨 위에 남았다.
async fn a_replacement_pane_in_the_same_slot_does_not_end_the_search_for_the_real_pane(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = panes_fixture_revived(&e, "scrollrest-panes.html?mode=swap&real=4500", "document.querySelector('section').scrollTop = 1500").await?;
    let lead = "document.querySelector('section p').textContent.split(' ')[0]";
    let top = "Math.round(document.querySelector('section').scrollTop)";
    // 진짜 칸이 아직 없을 때는 같은 자리의 요소를 대신 쓴다(문서를 다 불러온 뒤): 이 단계는 참고용이다(칸이 아예 안 나타나는 경우는 `an_inner_pane_whose_first_text_changed_is_restored`가 본다)
    let early = wait_for(3500, || async { e.eval(&a, lead).await == json!("activity") && e.eval(&a, top).await == json!(1500) }).await;
    ensure(wait_for(9_000, || async { e.eval(&a, lead).await == json!("inbox") && e.eval(&a, top).await == json!(1500) }).await,
        format!("the real inbox that mounted later is at {} ({})", e.eval(&a, top).await, e.eval(&a, lead).await))?;
    sleep(800).await;
    ensure(e.eval(&a, top).await == json!(1500), "the real pane drifted")?;
    Ok(format!("the replacement pane was scrolled meanwhile: {early}; the real inbox that mounted later is restored at 1500"))
}

/// 되살린 SPA가 로드 0.8초 뒤 이미 맞춘 칸(#a)을 새 요소로 갈아 끼우고 로드 2초 뒤에 둘째 칸(#b)을 그려도 두 칸 모두 저장 위치로 돌아온다.
/// 예전에는 맞춘 칸을 목록에서 빼고 아직 없는 칸은 기다리지 않아, 로드 1.5초 뒤 자리 잡기가 끝나면 갈아 끼운 칸과 늦게 그린 칸이 맨 위에 남았다.
/// 사용자가 그 사이에 페이지를 만지면 늦게 그린 칸은 건드리지 않는다.
async fn inner_panes_that_mount_late_or_are_replaced_after_the_revive_are_restored(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let scroll = "document.getElementById('a').scrollTop = 1200; document.getElementById('b').scrollTop = 900";
    let tops = "[Math.round(document.getElementById('a')?.scrollTop ?? -1), Math.round(document.getElementById('b')?.scrollTop ?? -1), window.__swapped === true, window.__mounted === true]";
    let want = json!([1200, 900, true, true]);
    let a = panes_fixture_revived(&e, "scrollrest-panes.html?mode=late", scroll).await?;
    ensure(wait_for(8_000, || async { e.eval(&a, tops).await == want }).await, format!("[#a, #b, swapped, mounted] = {}", e.eval(&a, tops).await))?;
    sleep(800).await;
    ensure(e.eval(&a, tops).await == want, format!("the panes drifted: {}", e.eval(&a, tops).await))?;
    // 사용자가 로드 직후(#b가 그려지기 전에) 탭을 보고 빈 곳을 누른다: 위치 맞추기는 손을 뗀다(숨은 탭은 누름을 몇 초 뒤에야 받는다)
    let b = panes_fixture_revived(&e, "scrollrest-panes.html?mode=late&user=1", scroll).await?;
    e.ctl.activate(&b).await.map_err(err)?;
    e.click(&b, 900.0, 650.0).await;
    ensure(e.eval(&b, "window.__mounted === true").await == json!(false), "the late pane mounted before the click: the click came too late for this test to mean anything")?;
    ensure(wait_for(5_000, || async { e.eval(&b, "window.__mounted === true").await == json!(true) }).await, "the late pane did not mount")?;
    sleep(1000).await;
    let late = e.eval(&b, "Math.round(document.getElementById('b').scrollTop)").await;
    ensure(late == json!(0), format!("the restore kept going after the user clicked: the late pane is at {late}"))?;
    Ok("the replaced pane and the pane mounted 2 s after load are back at 1200 and 900; after a click the late pane was left at 0".into())
}

/// 주 스크롤 칸이 열린 shadow root 안에 있거나 같은 출처 iframe의 문서 자체가 스크롤되는 앱도 되살리면 그 자리로 돌아온다.
/// 예전에는 맨 위 문서의 요소만 훑어 이런 칸을 적지 못해 맨 위로 돌아왔다.
async fn scrollers_inside_an_open_shadow_root_and_a_same_origin_iframe_are_restored(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let shadow = "document.getElementById('host').shadowRoot.querySelector('main')";
    let frame = "document.querySelector('iframe').contentDocument.scrollingElement";
    let both = format!("[Math.round({shadow}.scrollTop), Math.round({frame}.scrollTop)]");
    let a = panes_fixture_revived(&e, "scrollrest-panes.html?mode=deep", &format!("{shadow}.scrollTop = 1500; {frame}.scrollTop = 700")).await?;
    ensure(wait_for(10_000, || async { e.eval(&a, &both).await == json!([1500, 700]) }).await, format!("[shadow, frame] = {}", e.eval(&a, &both).await))?;
    sleep(800).await;
    ensure(e.eval(&a, &both).await == json!([1500, 700]), format!("the scrollers drifted: {}", e.eval(&a, &both).await))?;
    Ok("the shadow root's main pane is back at 1500 and the iframe document at 700".into())
}

/// 되살린 같은 출처 iframe 문서를 다시 맞춰 보는 동안(로드 뒤 `PANE_LATE`) 사용자가 그 iframe 안을 휠로 굴리면 그 자리에 둔다.
/// 예전에는 칸을 먼저 맞춘 뒤에야 그 iframe 문서의 입력 표시를 읽어, 사용자가 처음 굴린 것을 한 번 저장 위치로 되돌리고 나서 그만두었다.
async fn a_user_scroll_inside_a_restored_iframe_is_not_undone(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let top = "Math.round(document.querySelector('iframe').contentDocument.scrollingElement.scrollTop)";
    let a = panes_fixture_revived(&e, "scrollrest-panes.html?mode=deep", "document.querySelector('iframe').contentDocument.scrollingElement.scrollTop = 700").await?;
    ensure(wait_for(5_000, || async { e.eval(&a, top).await == json!(700) }).await, format!("the iframe document was not restored: {}", e.eval(&a, top).await))?;
    e.ctl.activate(&a).await.map_err(err)?;
    // iframe은 shadow 칸(높이 300) 아래, (0, 300)–(500, 600)에 있다
    e.wheel_at(&a, 250.0, 450.0, 400.0).await;
    let moved = wait_for(3_000, || async { e.eval(&a, top).await.as_i64().is_some_and(|v| v >= 1000) }).await;
    let at = e.eval(&a, top).await;
    ensure(moved, format!("the wheel inside the iframe was undone: the iframe document is at {at}"))?;
    sleep(1500).await;
    let later = e.eval(&a, top).await;
    ensure(later == at, format!("the iframe document moved from {at} to {later} after the user's wheel"))?;
    Ok(format!("the user's wheel inside the restored iframe took it from 700 to {at} and it stayed there"))
}

/// 동결 때 `#content`라는 안쪽 칸이었던 것의 id가 되살린 문서에서 body로 옮겨 가도, 그 칸의 위치를 문서 전체(body)에 적용하지 않는다.
/// body 지름길은 동결 때 body로 적힌 칸에만 쓴다. 예전에는 body가 크기만 맞으면 받아들여 body를 그 칸의 위치로 굴렸다.
async fn a_pane_id_that_moved_to_body_does_not_scroll_the_whole_page(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = panes_fixture_revived(&e, "scrollrest-panes.html?mode=idmove", "document.getElementById('content').scrollTop = 3000").await?;
    ensure(e.eval(&a, "document.body.id === 'content' && document.body.scrollHeight > document.body.clientHeight && getComputedStyle(document.body).overflowY === 'auto'").await == json!(true),
        "the fixture's id did not move to a scrolling body")?;
    let mut seen = Vec::new();
    for _ in 0..8 {
        seen.push(e.eval(&a, "Math.round(document.body.scrollTop)").await.as_i64().unwrap_or(-1));
        sleep(300).await;
    }
    ensure(seen.iter().all(|v| *v == 0), format!("the pane's offset was applied to the body: {seen:?}"))?;
    Ok(format!("body scrollTop stayed at {seen:?}"))
}

/// 페이지 안 찾기(Cmd+F, 찾기 결과)는 신뢰된 입력 이벤트를 보내지 않으므로, 앱이 `note_find`로 알리면 되살리는 중인 위치 맞추기가 손을 뗀다.
/// 알리기 전에는 위치 맞추기가 페이지를 저장 위치로 도로 끌어 가는지(그래서 이 시험이 뜻이 있는지)도 본다.
async fn find_in_page_stops_the_pending_scroll_restore(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let path = "scrollrest-panes.html?mode=hang&ms=9000";
    let a = e.open(path).await;
    e.eval(&a, "scrollTo(0, 3000)").await;
    ensure(wait_for(3000, || async { e.scroll_y(&a).await == 3000 }).await, "the page did not scroll")?;
    sleep(400).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.revive(&a).await.map_err(err)?;
    // 되살린 문서는 그림 하나가 로드를 붙들어 한동안 다 불러와지지 않는다: 그동안 위치 맞추기가 계속 돈다
    ensure(wait_for(10_000, || async { e.is_orig(&a, path).await && e.scroll_y(&a).await == 3000 }).await, format!("the revived page is at {}", e.scroll_y(&a).await))?;
    ensure(e.eval(&a, "document.readyState").await != json!("complete"), "the revived page finished loading: the restore loop would not be running")?;
    // 대조: 찾기를 알리지 않으면 페이지를 다른 곳으로 옮겨도 위치 맞추기가 저장 위치로 도로 끌어 간다
    e.eval(&a, "scrollTo(0, 500)").await;
    ensure(wait_for(2500, || async { e.scroll_y(&a).await == 3000 }).await, format!("the restore did not pull the page back: {}", e.scroll_y(&a).await))?;
    // 사용자가 찾기를 열었다(찾기 결과가 페이지를 옮긴다): 위치 맞추기는 손을 뗀다
    e.ctl.note_find(&a);
    sleep(500).await;
    e.eval(&a, "scrollTo(0, 500)").await;
    sleep(1800).await;
    ensure(e.scroll_y(&a).await == 500, format!("the restore pulled the page away from the find result: {}", e.scroll_y(&a).await))?;
    ensure(e.eval(&a, "document.readyState").await != json!("complete"), "the page finished loading too early for this test to mean anything")?;
    Ok("the restore pulled the page back until the find was reported, then left it at 500".into())
}

/// 구조 경로로 적힌 칸의 앞 글자가 달라졌을 때, 내용이 없어 스크롤 범위가 없는 빈 `overflow: auto` 패널이 같은 종류·크기로 곁에 있어도 그것을 경쟁자로 세지 않는다.
/// 예전에는 빈 패널도 스크롤 상자로 세어 후보가 둘이 되어 두 칸 모두 건드리지 않았다.
async fn an_empty_scrolling_panel_does_not_block_the_pane_fallback(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = panes_fixture_revived(&e, "scrollrest-panes.html?mode=empty", "document.querySelector('section').scrollTop = 1500").await?;
    ensure(e.eval(&a, "document.querySelector('section p').textContent.startsWith('inbox')").await == json!(false), "the fixture's first text did not change")?;
    ensure(e.eval(&a, "(() => { const s = document.querySelectorAll('section')[1]; return !!s && s.scrollHeight <= s.clientHeight && getComputedStyle(s).overflowY === 'auto'; })()").await == json!(true), "the fixture's empty panel is not an empty auto panel")?;
    let top = "Math.round(document.querySelector('section').scrollTop)";
    ensure(wait_for(10_000, || async { e.eval(&a, top).await == json!(1500) }).await, format!("the pane is at {}", e.eval(&a, top).await))?;
    sleep(800).await;
    ensure(e.eval(&a, top).await == json!(1500), "the pane drifted")?;
    ensure(e.eval(&a, "Math.round(document.querySelectorAll('section')[1].scrollTop)").await == json!(0), "the empty panel was scrolled")?;
    Ok("the pane beside an empty auto panel was restored at 1500".into())
}

/// 사이트가 `scroll-behavior: smooth`를 걸어 두어도 되살린 페이지가 저장 위치에 선다. 부드러운 스크롤은 그림이 그려져야 나아가므로
/// 숨은 채 되살린 탭에서는 `scrollTo`가 끝내 닿지 못하고, 위치 맞추기가 끝난 뒤에 탭을 열면 맨 위였다.
async fn a_smooth_scrolling_page_revived_in_a_hidden_tab_lands_at_the_saved_position(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (a, seen) = scrolled_tab_revived(&e, "scrollrest-smooth.html", "scrollTo({ top: 3000, behavior: 'instant' })", "Math.round(scrollY)", 3000, false, 10_000).await?;
    ensure(e.eval(&a, "getComputedStyle(document.documentElement).scrollBehavior").await == json!("smooth"), "the fixture is not smooth")?;
    ensure(e.eval(&a, "document.visibilityState").await == json!("hidden"), "the revived tab was visible")?;
    Ok(format!("hidden tab revived at {seen:?} with scroll-behavior: smooth"))
}

/// 문서가 10초 넘게 불러와지는 느린 페이지도(본문이 늦게 와 그동안 페이지가 짧다) 본문이 도착하면 저장 위치로 간다.
/// 위치 맞추기는 되살린 지 10초가 지나면 포기해서, 뒤늦게 도착한 본문은 맨 위에 남았다.
async fn a_page_that_loads_for_over_ten_seconds_is_still_restored(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let t0 = Instant::now();
    let (_, seen) = scrolled_tab_revived(&e, "scrollrest-slowload.html?ms=12000", "scrollTo(0, 3000)", "Math.round(scrollY)", 3000, false, 15_000).await?;
    Ok(format!("restored at {seen:?}; the whole test took {}s", t0.elapsed().as_secs()))
}

/// 시크릿 문맥(기본 프로필이 아닌 브라우저 문맥)의 탭은 동결하지 않고(디스크에 아무것도), 세션 파일에도 남기지 않는다.
async fn private_tabs_stay_off_disk(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| s.restore_session = true;
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let ctx = e.cdp.browser("Target.createBrowserContext", json!({})).await.map_err(err)?;
    let ctx = ctx["browserContextId"].as_str().ok_or("no context")?.to_string();
    let mk = |path: &str| e.cdp.browser("Target.createTarget", json!({ "url": e.orig(path), "browserContextId": ctx }));
    let p = mk("secret.html?otr").await.map_err(err)?["targetId"].as_str().unwrap_or("").to_string();
    e.ready(&p).await;
    // 같은 시크릿 창에 탭을 하나 더 열어 첫 탭을 뒤로 보낸다
    let q = mk("plain.html?otr2").await.map_err(err)?["targetId"].as_str().unwrap_or("").to_string();
    e.ready(&q).await;
    let normal = e.open("plain.html?normal").await;
    ensure(wait_for(5000, || async { e.eval(&p, "document.visibilityState").await == json!("hidden") }).await, "private tab is still visible")?;
    let _ = e.ctl.refresh_overlay(&p).await;
    let out = e.ctl.freeze_now(&p).await;
    ensure(out == FreezeOutcome::Skipped(Skip::Private), format!("private tab: {out:?}"))?;
    let r = e.ctl.sweep().await;
    ensure(!r.frozen.contains(&p) && !r.frozen.contains(&q), format!("sweep froze a private tab: {:?}", r.frozen))?;
    ensure(wait_for(5000, || async { saved_tabs(&e.data).iter().any(|t| t["url"] == json!(e.orig("plain.html?normal"))) }).await, "normal tab not saved")?;
    let urls: Vec<String> = saved_tabs(&e.data).iter().filter_map(|t| t["url"].as_str().map(String::from)).collect();
    ensure(!urls.iter().any(|u| u.contains("otr")), format!("private tabs in the session: {urls:?}"))?;
    let leaks = files_containing(&e.data, "otr");
    ensure(leaks.is_empty() && copy_dirs(&e.data) == 0, format!("private tab data on disk: {leaks:?}"))?;
    ensure(e.tab(&p).is_some() && e.ctl.list_tabs().iter().any(|t| t.id == normal), "tabs should still be tracked")?;
    drop(e);

    // 진짜 시크릿 창(`--incognito`: 사용자의 "새 시크릿 창"과 같은 기본 시크릿 프로필). 이 문맥은 DevTools가 만든 문맥 목록에 없고
    // 기본 문맥 id와만 다르다(실측). 첫 탭이 시크릿 창의 탭이고, 그 탭이 연 탭도 같은 시크릿 프로필이다.
    let e = Env::with_args(fx, &["--incognito"], tweak).await;
    e.ctl.restore_session().await;
    let first = e.ctl.list_tabs().into_iter().next().map(|t| t.id).ok_or("no start tab")?;
    let sf = e.session(&first).await;
    e.cdp.page(&sf, "Page.navigate", json!({ "url": e.orig("secret.html?incog") })).await.map_err(err)?;
    e.ready(&first).await;
    for q in ["plain.html?incog2", "plain.html?incog3"] {
        e.cdp.page(&sf, "Runtime.evaluate", json!({ "expression": format!("window.open('{}')", e.orig(q)), "userGesture": true })).await.map_err(err)?;
    }
    ensure(wait_for(8000, || async { e.ctl.list_tabs().len() >= 3 }).await, "popups from the incognito tab did not open")?;
    for t in e.ctl.list_tabs() {
        e.ready(&t.id).await;
    }
    ensure(wait_for(5000, || async { e.eval(&first, "document.visibilityState").await == json!("hidden") }).await, "incognito start tab still visible")?;
    let out = e.ctl.freeze_now(&first).await;
    ensure(out == FreezeOutcome::Skipped(Skip::Private), format!("--incognito tab: {out:?}"))?;
    sleep(1500).await;
    let urls: Vec<String> = saved_tabs(&e.data).iter().filter_map(|t| t["url"].as_str().map(String::from)).collect();
    ensure(!urls.iter().any(|u| u.contains("incog")), format!("incognito tabs in the session: {urls:?}"))?;
    ensure(files_containing(&e.data, "incog").is_empty() && copy_dirs(&e.data) == 0, "incognito data on disk")?;
    Ok("DevTools context and --incognito profile: freeze skipped (Private), sweep left them live, not in session.json, nothing on disk".into())
}

/// 떠나면 이탈 확인 창이 뜨는 탭과 대화 상자가 떠 있는 탭은 동결하지 않고, 기다리지도 않는다(창이 뒤에서 뜨거나 30초씩 묶이던 문제).
/// - 건드리지 않은 문서의 처리기는 창을 띄우지 않으므로 동결한다(크롬은 사용자가 건드린 문서에서만 창을 띄운다).
///   건드린 문서는 사용자가 글을 쳤을 때만 처리기로 지킨다(`leave_listeners_block_only_after_the_user_typed`).
/// - 마지막 검사 뒤에 처리기가 생긴 문서가 교체 때 창을 띄우면 "머물기"로 닫고 탭을 그대로 둔다(복사본도 남기지 않는다).
/// - alert가 떠 있으면 바로 건너뛰고, 닫히면 동결한다.
async fn leave_prompt_and_dialog_tabs_are_skipped(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut notes = Vec::new();
    // 건드리지 않은 페이지의 처리기는 창을 띄우지 않으므로 동결한다
    let a = e.open("unload-guard.html").await;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("untouched unload page: {m}"))?;
    notes.push("untouched page frozen");

    // 마지막 검사와 교체 사이에 처리기가 생겼다: 교체가 띄운 창을 "머물기"로 닫고 탭과 페이지를 그대로 둔다(복사본도 지운다)
    let c = e.open("plain.html?late-unload").await;
    e.ctl.activate(&c).await.map_err(err)?;
    e.click(&c, 200.0, 300.0).await;
    sleep(200).await;
    e.open("blank.html").await;
    e.ctl.inject_freeze_delay(1500);
    let t0 = Instant::now();
    let (out, _) = tokio::join!(e.ctl.freeze_now(&c), async {
        // 복사본이 저장된 뒤가 마지막 검사와 교체 사이다(주입한 지연 동안). 시각이 아니라 이 상태를 기다린다: 느린 컴퓨터에서는 저장까지 오래 걸린다
        wait_for(20000, || async { copy_dirs(&e.data) == 2 }).await;
        e.eval(&c, "addEventListener('beforeunload', (ev) => { ev.preventDefault(); ev.returnValue = ''; }); 1").await
    });
    let took = t0.elapsed();
    e.ctl.inject_freeze_delay(0);
    ensure(out == FreezeOutcome::Skipped(Skip::BeforeUnload), format!("handler added just before the replace: {out:?}"))?;
    ensure(took < Duration::from_secs(10), format!("took {took:?}"))?;
    sleep(500).await;
    ensure(e.is_orig(&c, "plain.html?late-unload").await, format!("page left: {}", e.url_of(&c).await))?;
    ensure(e.eval(&c, "1 + 1").await == json!(2), "the page is still blocked by a dialog")?;
    ensure(copy_dirs(&e.data) == 1, format!("copies {}", copy_dirs(&e.data)))?;
    notes.push("late handler: the raised prompt was dismissed and the tab kept");

    // alert가 떠 있는 탭
    let d = e.open("plain.html?alert").await;
    let sd = e.session(&d).await;
    e.cdp.page(&sd, "Page.enable", json!({})).await.map_err(err)?;
    let mut events = e.cdp.subscribe();
    e.cdp.page(&sd, "Runtime.evaluate", json!({ "expression": "setTimeout(() => alert('session expires'), 50)" })).await.map_err(err)?;
    e.open("blank.html").await;
    // alert이 실제로 뜰 때까지 기다린다(예약한 타이머가 언제 도는지는 컴퓨터가 바쁜 정도에 달렸다)
    let shown = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match events.recv().await {
                Ok(ev) if ev.method == "Page.javascriptDialogOpening" && ev.session.as_deref() == Some(sd.as_str()) => return true,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return false,
            }
        }
    })
    .await;
    ensure(shown == Ok(true), "the alert never opened")?;
    // 컨트롤러가 같은 이벤트를 받아 적어 두기 전에 부르면 대화 상자를 모르고 검사하다 한도에 걸리므로, 알아볼 때까지 다시 부른다
    let (mut out, mut took) = (FreezeOutcome::Failed(String::new()), Duration::ZERO);
    for _ in 0..3 {
        let t0 = Instant::now();
        out = e.ctl.freeze_now(&d).await;
        took = t0.elapsed();
        if out == FreezeOutcome::Skipped(Skip::Dialog) {
            break;
        }
    }
    ensure(out == FreezeOutcome::Skipped(Skip::Dialog), format!("alert open: {out:?}"))?;
    ensure(took < Duration::from_secs(2), format!("took {took:?}"))?;
    e.cdp.page(&sd, "Page.handleJavaScriptDialog", json!({ "accept": true })).await.map_err(err)?;
    // 닫힘을 컨트롤러가 알아보고 페이지가 다시 답할 때까지(그 전에는 대화 상자 때문에 건너뛰거나 시간 한도에 걸린다) 동결을 다시 시도한다
    let mut out = FreezeOutcome::Failed(String::new());
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        out = e.ctl.freeze_now(&d).await;
        if !matches!(out, FreezeOutcome::Skipped(Skip::Dialog) | FreezeOutcome::Failed(_)) {
            break;
        }
        sleep(200).await;
    }
    frozen_info(&out).map_err(|m| format!("after the alert closed: {m}"))?;
    notes.push("alert: skipped at once, frozen after it closed");
    Ok(notes.join("; "))
}

/// beforeunload 처리기가 있어도 사용자가 그 문서에 글을 친 적이 없으면 동결한다(크롬 메모리 절약의 `kUserEdits`처럼). 처리기를 늘 걸어 두는 사이트
/// (분석 도구, 글을 쓸 때만 묻는 웹메일, GitHub·Play Console)를 사용자가 눌러 보기만 했으면 얼고, 입력란(contenteditable 포함)에 글을 친 문서는
/// 쓴 글을 보내 입력란이 비었어도 처리기가 있는 한 캡처하지 않고 곧바로 둔다(처리기를 부르지 않는다).
/// 글을 치지 않았는데도 늘 떠나기를 묻는 문서는 교체 때 뜬 확인 창을 "머물기"로 닫고 탭을 그대로 두며(복사본도 지운다), 그 문서를 기억해 다시 캡처하지 않는다.
async fn leave_listeners_block_only_after_the_user_typed(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut notes: Vec<String> = Vec::new();
    let touch = |id: String| {
        let e = &e;
        async move {
            e.ctl.activate(&id).await.map_err(err)?;
            sleep(200).await;
            e.click(&id, 200.0, 100.0).await;
            sleep(200).await;
            ensure(e.eval(&id, "navigator.userActivation.hasBeenActive").await == json!(true), "the click left no user activation")
        }
    };
    // 눌러 보기만 한 문서: 처리기가 있어도 동결한다
    let a = e.open("leave-listeners.html?clicked").await;
    touch(a.clone()).await?;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("a page the user only clicked: {m}"))?;
    notes.push("listeners, clicked only: frozen".into());

    // 같은 문서의 입력란(contenteditable)에 글을 치고 보냈다(입력란은 비었다): 처리기가 있으니 캡처하지 않고 둔다
    let b = e.open("leave-listeners.html?typed").await;
    touch(b.clone()).await?;
    e.click_at(&b, "(() => { const r = document.getElementById('ed').getBoundingClientRect(); return { x: r.x + 20, y: r.y + 20 }; })()").await;
    sleep(100).await;
    e.press_keys(&b, "hi").await;
    e.press_named_key(&b, "Enter", 13).await;
    sleep(200).await;
    ensure(e.eval(&b, "[__sent, document.getElementById('ed').textContent]").await == json!([1, ""]), "the message was not typed and sent")?;
    let (copies, runs) = (copy_dirs(&e.data), e.eval(&b, "__runs").await);
    e.open("blank.html").await;
    let t0 = Instant::now();
    let out = e.ctl.freeze_now(&b).await;
    let took = t0.elapsed();
    ensure(out == FreezeOutcome::Skipped(Skip::BeforeUnload), format!("listeners, typed into the page: {out:?}"))?;
    ensure(e.eval(&b, "__runs").await == runs && copy_dirs(&e.data) == copies, "the typed page was captured and its listeners were called")?;
    ensure(e.is_orig(&b, "leave-listeners.html?typed").await, format!("the typed page left: {}", e.url_of(&b).await))?;
    notes.push(format!("listeners, typed and sent: kept without capturing ({} ms)", took.as_millis()));

    // 글을 치지 않았는데도 늘 떠나기를 묻는 문서: 교체 때 뜬 확인 창을 "머물기"로 닫고 탭을 그대로 둔다
    let c = e.open("unload-guard.html?always").await;
    touch(c.clone()).await?;
    let copies = copy_dirs(&e.data);
    e.open("blank.html").await;
    let out = e.ctl.freeze_now(&c).await;
    ensure(out == FreezeOutcome::Skipped(Skip::BeforeUnload), format!("a page that always asks: {out:?}"))?;
    sleep(300).await;
    ensure(e.is_orig(&c, "unload-guard.html?always").await, format!("the asking page left: {}", e.url_of(&c).await))?;
    ensure(e.eval(&c, "1 + 1").await == json!(2), "the asking page is still blocked by a dialog")?;
    ensure(e.ctl.open_unload_prompts().is_empty(), format!("a leave prompt is still open: {:?}", e.ctl.open_unload_prompts()))?;
    ensure(copy_dirs(&e.data) == copies, format!("the copy was left behind: {} copies, {copies} before", copy_dirs(&e.data)))?;
    // 기억한 문서는 사용자가 그 문서를 다시 만지기 전에는 다시 캡처하지 않는다. 크로미움의 확인 창은 뜨면서 그 탭을 앞으로 가져오므로(헤드리스에서도),
    // 탭이 보였는지가 아니라 문서를 만졌는지로 가린다: 탭을 다시 숨겨도 묻지 않는다
    let raised = e.tab(&c).is_some_and(|t| t.active);
    if raised {
        e.open("blank.html").await;
    }
    let t0 = Instant::now();
    let again = e.ctl.freeze_now(&c).await;
    let took = t0.elapsed();
    ensure(again == FreezeOutcome::Skipped(Skip::BeforeUnload), format!("second try on the asking page: {again:?}"))?;
    ensure(took < Duration::from_millis(1500) && copy_dirs(&e.data) == copies, format!("the remembered page was captured again ({took:?})"))?;
    notes.push(format!(
        "always asks, never typed: prompt dismissed, tab kept{}, remembered (second try {} ms)",
        if raised { " (the dialog raised the tab)" } else { "" },
        took.as_millis()
    ));
    // 사용자가 그 문서를 다시 눌렀다: 다시 해 본다(여전히 물으므로 다시 머문다)
    touch(c.clone()).await?;
    e.open("blank.html").await;
    let t0 = Instant::now();
    let third = e.ctl.freeze_now(&c).await;
    ensure(third == FreezeOutcome::Skipped(Skip::BeforeUnload) && t0.elapsed() >= Duration::from_secs(3), format!("after the user touched it again: {third:?} in {:?}", t0.elapsed()))?;
    ensure(e.is_orig(&c, "unload-guard.html?always").await && copy_dirs(&e.data) == copies, "the asking page was replaced after it was touched again")?;
    notes.push("touched again: tried again and stayed again".into());
    Ok(notes.join("; "))
}

/// 되살렸는데 이동이 일어나지 않으면(원래 주소가 204·다운로드) 탭은 동결 화면에 남는다: 복사본·동결 상태·세션 항목이 그대로라 다시 누를 수 있다.
async fn failed_revive_keeps_the_copy(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| s.restore_session = true;
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let a = e.open("once?k=1").await;
    let (copy, ..) = frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(800).await;
    e.ctl.revive(&a).await.map_err(err)?;
    sleep(2500).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), format!("tab left the frozen page: {}", e.url_of(&a).await))?;
    ensure(e.copy_exists(&copy) && e.tab(&a).is_some_and(|t| t.frozen), "copy or frozen state lost after a revive that went nowhere")?;
    ensure(wait_for(5000, || async { saved_tabs(&e.data).iter().any(|t| t["copy"] == json!(copy)) }).await, format!("session dropped the tab: {:?}", saved_tabs(&e.data)))?;
    // 눌러도 같은 화면이 남는다(다시 시도할 수 있다)
    e.click(&a, 600.0, 400.0).await;
    sleep(1500).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await) && e.copy_exists(&copy), "click after the failed revive")?;
    Ok("204 on revive: tab stayed on its copy, frozen state and session entry kept".into())
}

/// 되살림 스크립트(`js::REVIVE`)는 컨트롤러가 정한 뒤 늦게 도착할 수 있다: 그 사이 탭이 진짜 페이지로 갔으면 그 페이지를 건드리지 않는다.
/// 같은 스크립트가 동결 화면에서는 그대로 옮긴다(되살림이 막히지 않는다).
async fn a_late_revive_script_leaves_the_page_the_tab_already_went_to(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let bases = json!(tabripple_core::frozen_url::all_bases(FETCH_BASE));
    // 동결한 탭이 다른 진짜 페이지로 갔다(사용자가 주소를 쳤거나 페이지가 옮겼다)
    let a = e.open("long.html").await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    let session = e.ctl.session_of(&a).map_err(err)?;
    e.cdp.page(&session, "Page.navigate", json!({ "url": e.orig("plain.html?late") })).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.url_of(&a).await == e.orig("plain.html?late") }).await, format!("the tab did not reach the real page: {}", e.url_of(&a).await))?;
    ensure(wait_for(10000, || async { e.eval(&a, "document.readyState").await == json!("complete") }).await, "the real page did not finish loading")?;
    let before = e.history_len(&a).await;
    let late = tabripple_core::page::call_top_from_frozen(&e.cdp, &session, &a, FETCH_BASE, tabripple_core::js::REVIVE, &[json!(e.orig("blank.html?stale")), bases.clone()]).await.map_err(err)?;
    ensure(late == json!("navigated"), format!("a late revive script on a real page answered {late}"))?;
    let late_at = tabripple_core::page::call_top(&e.cdp, &session, &a, tabripple_core::js::REVIVE_AT, &[json!(e.orig("blank.html?stale")), json!(e.orig("long.html"))]).await.map_err(err)?;
    ensure(late_at == json!("navigated"), format!("a late revive-at script on another page answered {late_at}"))?;
    sleep(1500).await;
    ensure(e.url_of(&a).await == e.orig("plain.html?late"), format!("the late revive replaced the page: {}", e.url_of(&a).await))?;
    ensure(e.history_len(&a).await == before, "the late revive changed the history")?;
    // 동결 화면에서는 그대로 옮긴다
    let b = e.open("long.html?b").await;
    frozen_info(&e.freeze_after_hiding(&b).await)?;
    let sb = e.ctl.session_of(&b).map_err(err)?;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&b).await), "the second tab did not freeze")?;
    let ok = tabripple_core::page::call_top_from_frozen(&e.cdp, &sb, &b, FETCH_BASE, tabripple_core::js::REVIVE, &[json!(e.orig("long.html?b")), bases]).await.map_err(err)?;
    ensure(ok == json!("ok"), format!("the revive script on a frozen page answered {ok}"))?;
    ensure(wait_for(10000, || async { e.url_of(&b).await == e.orig("long.html?b") }).await, format!("the frozen tab was not revived: {}", e.url_of(&b).await))?;
    Ok("a REVIVE that arrived after the tab went to a real page answered navigated and left the page and history alone; on a frozen page it still revived".into())
}

/// 탭이 스스로 `about:blank`로 가면 `blank-nav.log`에 한 줄이 남는다: 출처만(경로·쿼리 없이), 이유, 시작한 쪽, 직전에 컨트롤러가 보낸 스크립트 이름.
async fn a_page_that_blanks_itself_leaves_one_origin_only_log_line(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let log = || std::fs::read_to_string(e.data.join(tabripple_core::navlog::FILE)).unwrap_or_default();
    // 컨트롤러가 그 탭에 평가를 보낸 직후에 페이지가 스스로 비운다
    let a = e.open("plain.html?secret=1").await;
    let sa = e.ctl.session_of(&a).map_err(err)?;
    e.cdp.page(&sa, "Runtime.evaluate", json!({ "expression": tabripple_core::js::METRICS, "returnByValue": true })).await.map_err(err)?;
    e.eval(&a, "setTimeout(() => { location.href = 'about:blank'; }, 0); 0").await;
    // 컨트롤러가 아무것도 보내지 않은 탭
    let b = e.open("plain.html?other=2").await;
    sleep(800).await;
    e.eval(&b, "setTimeout(() => { location.href = 'about:blank'; }, 0); 0").await;
    ensure(wait_for(10000, || async { log().lines().count() >= 2 }).await, format!("blank-nav.log: {:?}", log()))?;
    let text = log();
    let origin = e.fx.url("").trim_end_matches('/').to_string();
    let find = |tab: &str| text.lines().find(|l| l.contains(&format!(" tab={tab} "))).map(str::to_owned);
    let (la, lb) = (find(&a).ok_or("no line for the first tab")?, find(&b).ok_or("no line for the second tab")?);
    ensure(la.contains("initiator=renderer") && la.contains(&format!("from={origin} ")), format!("first line: {la}"))?;
    ensure(la.contains("evaluate:metrics@-"), format!("the controller's script was not named: {la}"))?;
    ensure(lb.ends_with("controller_sent_in_500ms=none"), format!("second line: {lb}"))?;
    ensure(!text.contains("secret") && !text.contains("other=2") && !text.contains("plain.html"), format!("the log kept a path or query: {text}"))?;
    ensure(text.lines().filter(|l| l.contains(&format!(" tab={a} "))).count() == 1, format!("one navigation was logged more than once: {text}"))?;
    Ok(format!("{la} | {lb}"))
}

/// 파이프 전송로(`--remote-debugging-pipe`)로도 같은 컨트롤러가 동작한다(CEF 안에서 쓸 방식의 검증)
async fn pipe_transport(fx: &Arc<Fixtures>) -> Res {
    let (chrome, link) = Chrome::launch_pipe(&[]);
    let e = Env::build(fx, chrome, link, |_| {}).await;
    let a = e.open("long.html").await;
    e.eval(&a, "scrollTo(0, 900)").await;
    sleep(400).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(800).await;
    ensure((e.scroll_y(&a).await - 900).abs() <= 2, "frozen view position over pipe")?;
    e.ctl.revive(&a).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(&a, "long.html").await }).await, "revive over pipe")?;
    Ok("tracking, freeze, activation and revive all worked over the pipe transport".into())
}

/// 링크로 열린 탭의 opener 관계와 활성 시각
async fn opener_and_activity(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("plain.html").await;
    let s = e.session(&a).await;
    let child_url = e.orig("blank.html");
    e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": format!("window.open('{child_url}')"), "userGesture": true })).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.ctl.list_tabs().iter().any(|t| t.opener.as_deref() == Some(a.as_str())) }).await, "child tab with opener not listed")?;
    let child = e.ctl.list_tabs().into_iter().find(|t| t.opener.as_deref() == Some(a.as_str())).unwrap();
    let t0 = e.tab(&a).unwrap().last_active;
    sleep(50).await;
    e.ctl.activate(&child.id).await.map_err(err)?;
    e.ctl.activate(&a).await.map_err(err)?;
    ensure(e.tab(&a).unwrap().last_active > t0 && e.mru()[0] == a, "last_active/MRU not updated")?;
    e.ctl.close(&a).await.map_err(err)?;
    ensure(wait_for(5000, || async { e.tab(&child.id).is_some_and(|t| t.opener.is_none()) }).await, "opener not cleared after the opener closed")?;
    Ok("opener recorded, MRU/last_active updated, opener cleared on close".into())
}

/// 탭을 닫아도 복사본은 최근 복사본으로 남아 동결 주소를 새 탭에서 열면 복사본이 보이고, 복사본이 없는 동결 주소는 원본으로 간다
async fn reopen_after_close(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("plain.html").await;
    let (copy, ..) = frozen_info(&e.freeze_after_hiding(&a).await)?;
    let frozen_url = e.url_of(&a).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &frozen_url) && frozen_url.contains("u=http"), format!("frozen url lacks original: {frozen_url}"))?;
    e.ctl.close(&a).await.map_err(err)?;
    let dir = e.data.join("copies").join(&copy);
    ensure(wait_for(5000, || async { e.ctl.recent_copy_bytes() > 0 }).await && dir.exists(), "the closed tab's copy was not kept as a recent copy")?;
    // 새 탭이 붙은 뒤 동결 주소로 이동(제품에서는 스킴 핸들러라 이 순서가 필요 없다): 남겨 둔 복사본이 그대로 보인다
    let n = e.open_url("about:blank").await;
    let s = e.session(&n).await;
    e.cdp.page(&s, "Page.navigate", json!({ "url": frozen_url })).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.tab(&n).is_some_and(|t| t.frozen) }).await, format!("the recent copy was not shown: {}", e.url_of(&n).await))?;
    // 복사본이 없는 동결 주소(오래돼 지워졌다)는 원본으로 간다
    let gone = frozen_url.replace(&copy, &"0".repeat(copy.len()));
    ensure(gone != frozen_url, "the copy id is not part of the frozen url")?;
    let m = e.open_url("about:blank").await;
    let s = e.session(&m).await;
    e.cdp.page(&s, "Page.navigate", json!({ "url": gone })).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(&m, "plain.html").await }).await, format!("landed on {}", e.url_of(&m).await))?;
    ensure(e.history_len(&m).await <= 2, "unexpected history growth")?;
    Ok("copy kept as a recent copy on close and shown again; a frozen url without a copy -> original".into())
}

/// 40000px 페이지를 30000 위치에서 동결(오버레이 있음): 동결 화면 위치와 되살림 위치
async fn tall_at_30000(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("tall.html").await;
    e.eval(&a, "scrollTo(0, 30000)").await;
    sleep(600).await;
    e.ctl.refresh_overlay(&a).await.map_err(err)?;
    let out = e.freeze_after_hiding(&a).await;
    let (_, overlay, tiles, ..) = frozen_info(&out)?;
    ensure(overlay, "overlay missing for position beyond the cap")?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(1500).await;
    let y = e.scroll_y(&a).await;
    ensure((y - 30000).abs() <= 2, format!("frozen view at {y}, want 30000"))?;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), "revived by itself near the overlay")?;
    e.click(&a, 900.0, 300.0).await;
    ensure(wait_for(15000, || async { e.is_orig(&a, "tall.html").await }).await, "did not revive")?;
    ensure(wait_for(10000, || async { (e.scroll_y(&a).await - 30000).abs() <= 2 }).await, format!("revived at {}", e.scroll_y(&a).await))?;
    Ok(format!("tiles={tiles}, frozen at {y}, revived at {}", e.scroll_y(&a).await))
}

/// 잘린 아래쪽 빈 구간 가까이 스크롤하면 되살아난다. 저장 위치가 잘린 곳 가까이여서 복사본을 열자마자 그 구간이 보이거나,
/// 프로그램이 스크롤만 해서는(사용자의 입력이 없으면) 되살리지 않는다.
async fn gap_scroll_revives(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("tall.html").await;
    e.ctl.refresh_overlay(&a).await.map_err(err)?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(1500).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), "revived before scrolling")?;
    // 사용자의 입력 없이 잘린 곳 가까이로 옮겨진다(저장 위치가 그런 곳인 복사본을 연 것과 같다): 보기만 한 것이다
    e.eval(&a, "scrollTo(0, 19000)").await;
    sleep(2500).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), "a scroll without any user input revived the copy")?;
    // 사용자가 휠로 조금 더 내리면 되살아난다
    e.wheel(&a, 60.0).await;
    ensure(wait_for(10000, || async { e.is_orig(&a, "tall.html").await }).await, "scrolling toward the cut did not revive")?;
    ensure(wait_for(10000, || async { (e.scroll_y(&a).await - 19060).abs() <= 120 }).await, format!("revived at {}", e.scroll_y(&a).await))?;
    Ok("a scroll made without input kept the copy; a wheel toward the cut revived at the user's position".into())
}

async fn beyond_cap_preserves_pixels_and_live_destination(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = e.open("tall.html").await;
    let end = e.eval(&a, "document.scrollingElement.scrollHeight-innerHeight").await.as_i64().ok_or("no live height")?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(1500).await;
    let view = e.eval(&a, &format!("scrollTo(0,{}); [scrollY, [...document.querySelectorAll('#p > img')].some(i => {{ const r=i.getBoundingClientRect(); return i.naturalWidth>0 && r.top <= innerHeight-1 && r.bottom >= innerHeight; }})]", end-200)).await;
    ensure(view == json!([end-200,true]), format!("missing destination or last captured pixels: {view}"))?;
    e.wheel(&a, 130.0).await;
    ensure(wait_for(12_000, || async { e.is_orig(&a,"tall.html").await && (e.scroll_y(&a).await - (end-70)).abs() <= 2 }).await, format!("did not resume beyond the cap: {}", e.scroll_y(&a).await))?;
    Ok(format!("held last tile; live destination {}", end-70))
}

/// 사용자가 동결 화면을 옮기면(입력 이벤트 없이도) 옮긴 위치로 되살아난다
async fn moved_scroll_revive(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("long.html").await;
    e.eval(&a, "scrollTo(0, 300)").await;
    sleep(500).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(1200).await;
    ensure((e.scroll_y(&a).await - 300).abs() <= 2, "frozen view not at saved position")?;
    e.eval(&a, "scrollTo(0, 2000)").await;
    sleep(400).await;
    e.ctl.revive(&a).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(&a, "long.html").await }).await, "no revive")?;
    ensure(wait_for(10000, || async { (e.scroll_y(&a).await - 2000).abs() <= 2 }).await, format!("revived at {}", e.scroll_y(&a).await))?;
    Ok("saved 300, moved to 2000, revived at 2000".into())
}

/// 창 너비가 달라진 채 동결 탭을 활성화해도 보기만 해서는 되살리지 않는다(복사본이 그대로 보이고, 눌러야 되살아난다)
async fn viewport_change_revives(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("long.html").await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    let w = e.cdp.browser("Browser.getWindowForTarget", json!({ "targetId": a })).await.map_err(err)?;
    e.cdp.browser("Browser.setWindowBounds", json!({ "windowId": w["windowId"], "bounds": { "width": 900, "height": 700 } })).await.map_err(err)?;
    sleep(500).await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(2500).await;
    ensure(e.tab(&a).is_some_and(|t| t.frozen) && tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), format!("a different window width revived the copy by itself: {}", e.url_of(&a).await))?;
    e.click(&a, 300.0, 300.0).await;
    ensure(wait_for(10000, || async { e.is_orig(&a, "long.html").await }).await, format!("not revived by a click: {}", e.url_of(&a).await))?;
    Ok("width 1280 -> 900: the copy stayed on activation and a click revived it".into())
}

/// 직전 탭 전환(MRU)
async fn mru_toggle(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("plain.html?a").await;
    let b = e.open("plain.html?b").await;
    let c = e.open("plain.html?c").await;
    let active = |e: &Env| e.ctl.list_tabs().into_iter().find(|t| t.active).map(|t| t.id);
    ensure(wait_for(3000, || async { active(&e) == Some(c.clone()) }).await, "c should be active")?;
    ensure(e.ctl.toggle_previous().await.map_err(err)? == Some(b.clone()), "toggle 1 -> b")?;
    ensure(e.ctl.toggle_previous().await.map_err(err)? == Some(c.clone()), "toggle 2 -> c")?;
    ensure(e.ctl.toggle_previous().await.map_err(err)? == Some(b.clone()), "toggle 3 -> b")?;
    e.ctl.activate(&a).await.map_err(err)?;
    ensure(e.ctl.toggle_previous().await.map_err(err)? == Some(b.clone()), "after a: previous is b")?;
    let vis = e.eval(&b, "document.visibilityState").await;
    ensure(vis == json!("visible"), format!("b visibility {vis}"))?;
    let mru = e.ctl.mru();
    ensure(mru[0] == b && mru[1] == a, format!("mru {mru:?}"))?;
    Ok("toggle b,c,b; then a, previous b; visibility confirmed".into())
}

/// 탭 수 상한: 오래 안 쓴 고정 아닌 동결 탭을 보관 목록으로, 검색, 복원, 디스크 보존
async fn archive_cap(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto_archive = true;
        s.max_tabs = 4;
        s.live_recent = 0;
    })
    .await;
    let mut ids = Vec::new();
    for i in 0..6 {
        ids.push(e.open(&format!("plain.html?n={i}")).await);
    }
    e.ctl.set_pinned(&ids[0], true);
    let r = e.ctl.sweep().await;
    ensure(r.frozen.len() >= 4, format!("frozen {:?}", r.frozen))?;
    // about:blank 첫 탭이 있어 총 7개: 상한 4를 맞추려면 동결·고정 아닌 탭 중 오래된 것부터 넘친 만큼
    ensure(wait_for(5000, || async { e.ctl.list_tabs().len() <= 4 }).await, format!("tabs {}", e.ctl.list_tabs().len()))?;
    ensure(!e.ctl.list_tabs().iter().all(|t| t.id != ids[0]), "pinned tab was archived")?;
    let hits = e.ctl.archive_search("n=1");
    ensure(hits.len() == 1 && hits[0].url.ends_with("n=1"), format!("search n=1 -> {hits:?}"))?;
    let all = e.ctl.archive_search("");
    ensure(!all.is_empty(), "archive empty")?;
    ensure(e.data.join("archive.json").exists(), "archive.json missing")?;
    let before = e.ctl.list_tabs().len();
    let restored = e.ctl.archive_restore(&hits[0].id).await.map_err(err)?;
    ensure(wait_for(5000, || async { e.tab(&restored).is_some() }).await, "restored tab not listed")?;
    ensure(e.ctl.archive_search("n=1").is_empty(), "entry still in archive after restore")?;
    Ok(format!("archived {} of 7 tabs, cap 4; restored one ({} -> {} tabs)", all.len() + 1, before, e.ctl.list_tabs().len()))
}

/// 자동 보관은 기본이 꺼져 있다: 탭이 상한보다 많아도(상한 0이어도) 탭을 보관하거나 닫지 않는다. 켜면 같은 상황에서 보관한다.
async fn archive_is_off_by_default_and_a_real_off(fx: &Arc<Fixtures>) -> Res {
    ensure(!Settings::default().auto_archive, "archiving must be off by default")?;
    let e = Env::new(fx, |s| {
        s.max_tabs = 0;
        s.live_recent = 0;
    })
    .await;
    let mut ids = Vec::new();
    for i in 0..4 {
        ids.push(e.open(&format!("plain.html?n={i}")).await);
    }
    let open_before = e.ctl.list_tabs().len();
    let r = e.ctl.sweep().await;
    ensure(r.frozen.len() >= 3 && r.archived.is_empty(), format!("sweep: {r:?}"))?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    ensure(e.ctl.list_tabs().len() == open_before && e.ctl.archive_search("").is_empty(), format!("tabs {} -> {}, archive {:?}", open_before, e.ctl.list_tabs().len(), e.ctl.archive_search("")))?;
    ensure(!e.data.join("archive.json").exists(), "an archive file appeared although archiving is off")?;
    ensure(!e.ctl.prefs().auto_archive, "prefs say archiving is on")?;
    // 켜면(설정 화면의 저장과 같은 길) 같은 상황(탭이 상한보다 많다)에서 보관한다
    let mut prefs = e.ctl.prefs();
    prefs.auto_archive = true;
    e.ctl.set_prefs(&prefs).map_err(|x| x.to_string())?;
    ensure(e.ctl.settings().auto_archive && e.ctl.settings().max_tabs == tabripple_core::settings::MIN_ARCHIVE_TABS, "the prefs did not apply")?;
    Ok(format!("{open_before} tabs with cap 0 and archiving off: nothing archived or closed, no archive file; turning it on through the prefs applies"))
}

/// 자동 동결: 활성 + 최근 N개만 살리고 대기 시간 뒤 나머지를 동결
async fn budget_and_grace(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto = true;
        s.grace_ms = 1500;
        s.live_recent = 1;
    })
    .await;
    let mut ids = Vec::new();
    for i in 0..5 {
        ids.push(e.open(&format!("plain.html?n={i}")).await);
    }
    // 열자마자는 대기 시간 전이라 동결되지 않았다
    let frozen_now = e.ctl.list_tabs().iter().filter(|t| t.frozen).count();
    ensure(wait_for(15000, || async { e.ctl.list_tabs().iter().filter(|t| t.frozen).count() == 3 }).await, format!("frozen {} (want 3)", e.ctl.list_tabs().iter().filter(|t| t.frozen).count()))?;
    let tabs = e.ctl.list_tabs();
    let live: Vec<&str> = tabs.iter().filter(|t| !t.frozen && t.url.contains("plain")).map(|t| t.url.rsplit('=').next().unwrap_or("")).collect();
    ensure(live == ["3", "4"], format!("live tabs {live:?}"))?;
    // 다시 쓰면 살아 있는 자리에 들어오고, 가장 오래 쓰지 않은 것이 얼어 있다
    Ok(format!("5 tabs: live {live:?}, 3 frozen after grace (frozen right after opening: {frozen_now})"))
}

/// 가짜 메모리 측정: 시험이 탭마다 정한 크기(MB)를 탭마다 다른 프로세스로 알려 준다.
#[derive(Default)]
struct FakeMem(std::sync::Mutex<std::collections::HashMap<String, u64>>);

impl FakeMem {
    fn set(&self, id: &str, mb: u64) {
        self.0.lock().unwrap().insert(id.to_string(), mb * 1_048_576);
    }
}

impl FootprintSource for FakeMem {
    fn sample(&self) -> ProcSample {
        let m = self.0.lock().unwrap();
        let mut s = ProcSample::default();
        for (i, (tab, bytes)) in m.iter().enumerate() {
            s.tab_pids.insert(tab.clone(), vec![i as u32 + 1]);
            s.pid_bytes.insert(i as u32 + 1, *bytes);
        }
        s
    }
}

fn frozen_ids(e: &Env) -> Vec<String> {
    e.ctl.list_tabs().into_iter().filter(|t| t.frozen).map(|t| t.id).collect()
}

/// 메모리 예산: 합이 예산 안이면 바닥 밖의 탭도 살아 있고, 넘으면 크고 오래 쉰 탭부터 낮은 선까지 동결한다(메모리를 모르면 예전처럼 바닥만 산다)
async fn budget_freezes_big_tabs_first(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.live_recent = 1;
        s.budget_mb = 300;
        s.budget_settle_ms = 0;
    })
    .await;
    let p: Vec<String> = futures_join(&e, &["plain.html?0", "plain.html?1", "plain.html?2", "plain.html?3"]).await;
    e.open("blank.html").await;
    let mem = Arc::new(FakeMem::default());
    for (id, mb) in p.iter().zip([50, 400, 50, 50]) {
        mem.set(id, mb);
    }
    e.ctl.set_footprint_source(mem.clone());
    let r = e.ctl.sweep().await;
    ensure(r.frozen == [p[1].clone()], format!("first sweep froze {:?} (want only the 400 MB tab {})", r.frozen, p[1]))?;
    ensure(nav_registered(&e, &p[1]).await, "the budget freeze navigation was not registered for the request filter")?;
    let st = e.ctl.memory();
    ensure(st.measured && st.over && st.live_bytes == Some(550 * 1_048_576), format!("status {st:?}"))?;
    ensure(e.tab(&p[0]).is_some_and(|t| t.memory == Some(50 * 1_048_576)), "tab view memory")?;
    // 이제 150 MB: 예산 안이라 아무것도 얼지 않는다
    let r = e.ctl.sweep().await;
    ensure(r.frozen.is_empty() && !e.ctl.memory().over, format!("second sweep froze {:?}", r.frozen))?;
    // p0이 커지면(300 MB) 그것만
    mem.set(&p[0], 300);
    let r = e.ctl.sweep().await;
    ensure(r.frozen == [p[0].clone()], format!("third sweep froze {:?}", r.frozen))?;
    let live: Vec<String> = p.iter().filter(|id| !frozen_ids(&e).contains(id)).cloned().collect();
    ensure(live == [p[2].clone(), p[3].clone()], format!("live {live:?}"))?;
    Ok("550 MB > 300: froze the 400 MB tab only; 150 MB fits; growing tab frozen next; small tabs stay live".into())
}

/// 창이 여럿이면 창마다 활성 탭과 직전 탭(바닥)을 지키는데, 바닥은 쉰 지 `recent_hold_ms`가 안 된 탭만 지킨다:
/// 예산을 한참 넘어도 오래 안 쓴 창의 직전 탭들이 영영 살아 메모리를 쥐고 있던 것(이유 없이 살아 있는 탭)이 이제 예산 대상이 된다.
async fn budget_releases_the_floor_of_idle_windows(fx: &Arc<Fixtures>) -> Res {
    let hold = if std::env::var("RECENT_HOLD_OFF").is_ok() { 0 } else { 1500 };
    let e = Env::new(fx, |s| {
        s.auto = true;
        s.live_recent = 1;
        s.budget_mb = 500;
        s.budget_settle_ms = 0;
        s.recent_hold_ms = hold;
    })
    .await;
    let mem = Arc::new(FakeMem::default());
    e.ctl.set_footprint_source(mem.clone());
    // 창 둘, 창마다 탭 셋
    let mut ids = Vec::new();
    for i in 0..3 {
        ids.push(e.open(&format!("plain.html?w1-{i}")).await);
    }
    let r = e.cdp.browser("Target.createTarget", json!({ "url": e.orig("plain.html?w2-0"), "newWindow": true })).await.map_err(err)?;
    let first2 = r["targetId"].as_str().unwrap_or_default().to_string();
    e.ready(&first2).await;
    ids.push(first2);
    for i in 1..3 {
        ids.push(e.open(&format!("plain.html?w2-{i}")).await);
    }
    let windows: std::collections::BTreeSet<i64> = ids.iter().filter_map(|id| e.tab(id)).map(|t| t.window_id).collect();
    ensure(windows.len() == 2, format!("expected two windows, got {windows:?}"))?;
    // 탭마다 300MB: 창마다 활성 탭을 뺀 넷이 1200MB로 예산(500MB)을 한참 넘는다
    for id in &ids {
        mem.set(id, 300);
    }
    let frozen = |e: &Env| frozen_ids(e).len();
    // 바닥 유지 시간(1.5초)이 지난 뒤: 낮은 선(425MB) 아래가 되도록 넷 중 셋이 얼어야 한다
    let ok = wait_for(15_000, || async { frozen(&e) >= 3 }).await;
    let n = frozen(&e);
    let live: Vec<_> = ids.iter().filter(|id| e.tab(id).is_some_and(|t| !t.frozen)).map(|id| e.ctl.skip_reason(id).map(|s| format!("{s:?}")).unwrap_or_else(|| "no reason".into())).collect();
    ensure(ok, format!("only {n} of 6 tabs froze with 1200 MB counted against a 500 MB budget; the rest stay live: {live:?}"))?;
    ensure(!e.ctl.memory().over || n >= 3, "still over budget")?;
    Ok(format!("2 windows x 3 tabs, 300 MB each: {n} frozen (the old floor tabs of both windows were released after the hold); live tabs' reasons: {live:?}"))
}

async fn futures_join(e: &Env, paths: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for p in paths {
        out.push(e.open(p).await);
    }
    out
}

/// 오래 보기 되살림: 넘겨 보면 그대로, 머물면 되살아난다. 사용자가 되살린 탭은 정해진 동안 다시 얼지 않고, 에이전트가 쓰는 탭은 되살리지 않는다
async fn dwell_revive(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.dwell_revive_ms = 800;
        s.live_recent = 0;
        s.no_refreeze_ms = 60_000;
    })
    .await;
    let a = e.open("plain.html?a").await;
    let b = e.open("plain.html?b").await;
    let c = e.open("blank.html").await;
    frozen_info(&e.ctl.freeze_now(&a).await)?;
    frozen_info(&e.ctl.freeze_now(&b).await)?;
    // 넘겨 보기(각 0.2초)
    for id in [&a, &b, &c] {
        e.ctl.activate(id).await.map_err(err)?;
        sleep(200).await;
    }
    sleep(1500).await;
    ensure(e.tab(&a).is_some_and(|t| t.frozen) && e.tab(&b).is_some_and(|t| t.frozen), "flicking revived a tab")?;
    // 머물기
    let t0 = Instant::now();
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(400).await;
    ensure(e.tab(&a).is_some_and(|t| t.frozen), "revived before the dwell time")?;
    ensure(wait_for(8000, || async { e.is_orig(&a, "plain.html?a").await }).await, "dwelling did not revive")?;
    let took = t0.elapsed().as_millis();
    // 되살린 탭은 다시 숨겨도 정해진 동안(60초) 동결 대상이 아니다
    e.ctl.activate(&c).await.map_err(err)?;
    sleep(300).await;
    let r = e.ctl.sweep().await;
    ensure(!r.frozen.contains(&a), "a user-revived tab was frozen again right away")?;
    e.ctl.set_settings(Settings { no_refreeze_ms: 0, ..e.ctl.settings() });
    let r = e.ctl.sweep().await;
    ensure(r.frozen.contains(&a), format!("after the window the tab is a candidate again: {:?}", r.frozen))?;
    // 에이전트가 쓰는 탭은 머물러도 되살리지 않는다
    e.ctl.mark_busy(&b, 60_000);
    e.ctl.activate(&b).await.map_err(err)?;
    sleep(2000).await;
    ensure(e.tab(&b).is_some_and(|t| t.frozen), "a busy agent tab was revived by dwelling")?;
    Ok(format!("flicking kept copies; dwell revive reached the live page {took} ms after activation; no refreeze inside the window; busy tab untouched"))
}

/// 시험 환경의 0이 아니라 제품 기본 설정 그대로 연다: 보기만 해서는 되살리지 않는 것이 기본이다(옛 기본값 150ms이면 아래 시험들이 깨진다).
async fn product_default_env(fx: &Arc<Fixtures>) -> Env {
    let dwell = Settings::default().dwell_revive_ms;
    Env::new(fx, |s| {
        s.dwell_revive_ms = dwell;
        s.live_recent = 0;
    })
    .await
}

/// 복사본이 그대로다: 동결 탭이고, 주소가 복사본이고, 같은 문서(`origin`: 문서가 만들어진 시각)이며, 불러오는 중이 아니다.
async fn stays_a_copy(e: &Env, id: &str, origin: &Value, what: &str) -> Result<(), String> {
    let tab = e.tab(id);
    ensure(tab.as_ref().is_some_and(|t| t.frozen && !t.loading), format!("{what}: the tab is no longer a frozen copy: {tab:?}"))?;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(id).await), format!("{what}: the tab left the copy: {}", e.url_of(id).await))?;
    ensure(&e.eval(id, "performance.timeOrigin").await == origin, format!("{what}: the copy document was replaced (reloaded)"))?;
    Ok(())
}

/// 동결 탭은 보기만 해서는 되살리지 않는다(제품 기본 설정 그대로): 5초를 봐도 같은 문서가 그대로이며,
/// 복사본이 받아 줄 수 있는 스크롤·이동 키·수정 키만 누른 것·복사/찾기 단축키도 되살리지 않는다. 새로고침 명령이 부르는 되살림(`user_revive`)은 되살린다.
async fn viewing_a_frozen_tab_does_not_revive(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    let a = e.open("long.html").await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    ensure(wait_for(8000, || async { tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await) }).await, format!("the tab is not on the frozen page: {}", e.url_of(&a).await))?;
    e.ctl.activate(&a).await.map_err(err)?;
    let shown = "document.visibilityState==='visible'&&document.images.length>0&&[...document.images].every(i=>i.complete&&i.naturalWidth>0)";
    ensure(wait_for(8000, || async { e.eval(&a, shown).await == json!(true) }).await, "the copy did not show")?;
    let origin = e.eval(&a, "performance.timeOrigin").await;
    // 5초 동안 보기만 한다
    sleep(5000).await;
    stays_a_copy(&e, &a, &origin, "after 5 s of looking").await?;
    // 복사본 안에서 스크롤한다(휠): 복사본이 스스로 받아 준다
    e.wheel(&a, 400.0).await;
    sleep(1200).await;
    ensure(e.scroll_y(&a).await >= 300, format!("the copy did not scroll: {}", e.scroll_y(&a).await))?;
    stays_a_copy(&e, &a, &origin, "after a wheel scroll inside the copy").await?;
    // 이동 키(복사본이 스스로 처리한다)와 수정 키만 누른 것
    for (key, vk) in [("ArrowDown", 40), ("PageDown", 34), ("ArrowUp", 38), ("PageUp", 33), ("Home", 36), ("Shift", 16)] {
        e.press_named_key(&a, key, vk).await;
    }
    e.press_keys(&a, " ").await;
    // 복사(⌘C)·전체 선택(⌘A)·찾기(⌘F): 복사본의 글자 층이 받아 준다
    let s = e.session(&a).await;
    for (key, code, vk) in [("c", "KeyC", 67), ("a", "KeyA", 65), ("f", "KeyF", 70)] {
        for kind in ["rawKeyDown", "keyUp"] {
            e.cdp.page(&s, "Input.dispatchKeyEvent", json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": 4 })).await.map_err(err)?;
        }
    }
    sleep(2000).await;
    stays_a_copy(&e, &a, &origin, "after navigation keys, a lone Shift and Cmd+C/A/F").await?;
    // 새로고침 명령(앱이 가로채 부르는 `user_revive`)은 되살린다
    e.ctl.user_revive(&a).await.map_err(err)?;
    ensure(wait_for(10_000, || async { e.is_orig(&a, "long.html").await }).await, "the reload command did not revive")?;
    ensure(wait_for(5000, || async { target_title(&e, &a).await == "long page" }).await, format!("revived title {:?}", target_title(&e, &a).await))?;
    ensure(wait_for(5000, || async { e.tab(&a).is_some_and(|t| !t.frozen) }).await, "the revived tab is still listed as frozen")?;
    Ok("5 s of looking, a wheel scroll, navigation keys, a lone Shift and Cmd+C/A/F kept the same copy document and no loading; the reload command revived it".into())
}

/// 복사본의 끝을 넘어 스크롤하면 되살린다: 끝까지 내리는 것은 복사본 안이고, 거기서 더 밀어야 되살아나며 읽던 자리 그대로 선다.
async fn scrolling_past_the_copy_end_revives(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = product_default_env(fx).await;
    let a = e.open("long.html").await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let shown = "document.visibilityState==='visible'&&document.images.length>0&&[...document.images].every(i=>i.complete&&i.naturalWidth>0)";
    ensure(wait_for(8000, || async { e.eval(&a, shown).await == json!(true) }).await, "the copy did not show")?;
    let origin = e.eval(&a, "performance.timeOrigin").await;
    // 끝까지 한 번에 내린다: 아직 복사본 안이다
    e.wheel(&a, 100_000.0).await;
    let at_end = "scrollY + innerHeight >= document.documentElement.scrollHeight - 2";
    ensure(wait_for(5000, || async { e.eval(&a, at_end).await == json!(true) }).await, "the copy did not scroll to its end")?;
    sleep(1500).await;
    stays_a_copy(&e, &a, &origin, "after scrolling to the end of the copy").await.map_err(|m| format!("{m}; {}", trace_since(mark)))?;
    let end_y = e.scroll_y(&a).await;
    // 거기서 더 민다
    e.wheel(&a, 150.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, "long.html").await }).await, "pushing past the end of the copy did not revive")?;
    ensure(wait_for(10_000, || async { (e.scroll_y(&a).await - end_y).abs() <= 400 }).await, format!("revived at {}, the copy ended at {end_y}", e.scroll_y(&a).await))?;
    Ok(format!("a wheel to the end stayed on the copy (y={end_y}); one more push revived near the same place"))
}

/// HTML 복사본으로 연 동결 화면의 "이 탭 재우지 않기" 단추(실제 크로미움): CSP가 nonce로 허용한 스타일이 적용돼 평소 보이지 않고 눌림도 받지 않으며,
/// 마우스를 올려 누르면 그 탭을 재우지 않게 켜고 되살린다. 바로 앞의 빈 곳 눌림(더블클릭인지 보려고 0.5초 기다리는 되살림)과 단추 눌림이
/// 복사본의 눌림으로 기록돼 따로 되살리거나 되살린 페이지에서 다시 눌리지 않는다.
async fn the_html_copy_keep_button_keeps_and_revives_once(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = product_default_env(fx).await;
    // 원래 주소는 1.5초 뒤에 답한다: 되살림 이동이 커밋되기 전까지 복사본 문서가 남아, 빈 곳 눌림이 기다리던 되살림(0.5초)이 거둬지지 않으면 그 안에 나간다
    const PAGE: &str = "slow/plain.html?ms=0&wait=1500&k=keep";
    let a = e.open(PAGE).await;
    e.ready(&a).await;
    sleep(1000).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    // HTML 복사본의 검증은 동결 뒤에 끝난다: 끝나기 전에 연 화면은 이미지 복사본이므로 HTML 복사본이 될 때까지 다시 연다
    let html_copy = "document.readyState === 'complete' && !!document.querySelector('base[href]')";
    let mut html = false;
    for _ in 0..10 {
        if wait_for(2000, || async { e.eval(&a, html_copy).await == json!(true) }).await {
            html = true;
            break;
        }
        e.eval(&a, "location.reload()").await;
    }
    ensure(html, format!("the copy never opened as the html copy: {}", e.url_of(&a).await))?;
    let chip = "(() => { const k = document.getElementById('__tr_keep'); if (!k) return 'none'; const c = getComputedStyle(k), r = k.getBoundingClientRect(); return { s: [c.opacity, c.pointerEvents, c.position, k.textContent].join('|'), x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()";
    let c = e.eval(&a, chip).await;
    ensure(c["s"] == json!("0|none|fixed|이 탭 재우지 않기"), format!("the keep button on the html copy (style allowed by the nonce, hidden until hovered): {c}"))?;
    sleep(800).await;
    // 빈 곳을 누르고(되살림이 0.5초 기다린다) 곧바로 단추를 누른다: 단추가 되살리므로 기다리던 되살림은 거둔다
    e.click(&a, 900.0, 300.0).await;
    e.click(&a, c["x"].as_f64().unwrap_or(0.0), c["y"].as_f64().unwrap_or(0.0)).await;
    ensure(wait_for(10_000, || async { e.ctl.kept_tabs().contains(&a) }).await, format!("the button did not keep the tab: kept {:?}; {}", e.ctl.kept_tabs(), trace_since(mark)))?;
    ensure(wait_for(15_000, || async { e.is_orig(&a, PAGE).await }).await, format!("the button did not revive the tab: {}", e.url_of(&a).await))?;
    sleep(1500).await;
    let t = trace_since(mark);
    let recorded: Vec<&str> = t.lines().filter(|l| l.contains("a click on the copy: reviving") || l.contains("replayed a click")).collect();
    ensure(recorded.is_empty(), format!("the button press (or the click it cancelled) was also handled as a click on the copy: {recorded:?}"))?;
    Ok("the html copy shows the hover-only keep button; pressing it keeps and revives the tab, and neither it nor the pending empty-spot click is recorded as a copy click".into())
}

/// `path`를 열어 동결하고 그 탭을 HTML 복사본으로 연다(실제 크로미움). HTML 복사본의 검증은 동결 뒤에 끝나므로 HTML 복사본이 될 때까지 다시 연다.
/// 반환: (탭 id, 이 시험이 시작할 때의 로그 길이).
async fn html_copy_of(e: &Env, path: &str) -> Result<(String, usize), String> {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let a = e.open(path).await;
    e.ready(&a).await;
    sleep(1000).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let html_copy = "document.readyState === 'complete' && !!document.querySelector('base[href]')";
    for _ in 0..10 {
        if wait_for(2000, || async { e.eval(&a, html_copy).await == json!(true) }).await {
            sleep(800).await;
            return Ok((a, mark));
        }
        e.eval(&a, "location.reload()").await;
    }
    Err(format!("the copy never opened as the html copy: {}", e.url_of(&a).await))
}

/// 마우스를 (x, y)로 옮긴다(누르지 않는다): 신뢰된 마우스 이동이라 `:hover`가 바뀐다.
async fn hover(e: &Env, id: &str, x: f64, y: f64) {
    let s = e.session(id).await;
    e.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y })).await.unwrap();
}

async fn hover_el(e: &Env, id: &str, el: &str) {
    let p = e.eval(id, &center_of(el)).await;
    hover(e, id, p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0)).await;
}

/// HTML 복사본은 저장한 사이트 파일처럼 마우스에 반응한다(실제 크로미움, 진짜 마우스 이동): `:hover` 규칙과 그 전환이 살아 있는 페이지처럼 돌고(단추 색이 0.4초에 걸쳐 바뀐다),
/// CSS만으로 여는 메뉴가 열리며 그 등장 애니메이션도 돈다. 마우스를 올려야 도는 아이콘이 돌고, 흐르는 띠는 마우스를 올리면 멈추며, `::after` 밑줄이 자란다.
/// 동결 때 돌던 애니메이션은 그 순간부터 이어 돌고(끝없이 도는 점), 값을 쥐고 끝난 등장 애니메이션은 끝난 모습 그대로이며, 값을 쥐지 않고 끝난 것은 다시 돌지 않는다.
/// 그 값을 쥔 요소도 마우스를 올리면 바뀐다(예전에는 지금 값을 `!important`로 박고 모든 애니메이션·전환을 꺼서 마우스에 반응하는 것이 없었다).
/// 안쪽 스크롤 상자는 동결 때 자리에서 휠로 스크롤되고, `<details>`는 눌러 펼쳐진다. 이 모든 것은 복사본 안에서 되며 탭을 되살리지 않는다.
/// 복사본은 검증이 찍은 화면 그대로 열린다(`@starting-style` 전환이 다시 돌지 않는다)·본문의 `<style>`은 제자리에 남아 `:first-child`가 같게 맞는다·
/// 동결 때 다른 애니메이션이 돌던(끝난) 요소와 가상 요소도 마우스를 올려 새로 붙는 애니메이션은 처음부터 돈다.
async fn html_copy_reacts_to_the_mouse_like_the_live_page(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    let (a, _) = html_copy_of(&e, "interactive.html").await?;
    let origin = e.eval(&a, "performance.timeOrigin").await;
    let css = |el: &str, prop: &str| format!("getComputedStyle(document.getElementById('{el}')).{prop}");
    let mut seen: Vec<String> = Vec::new();
    let mut bad: Vec<String> = Vec::new();
    // 하나가 어긋나도 나머지를 다 본다(어긋난 것을 모두 알린다)
    macro_rules! check {
        ($c:expr, $m:expr) => {{
            if !$c {
                bad.push(String::from($m));
            }
            Ok::<(), String>(())
        }};
    }
    // 열자마자: 값을 쥐고 끝난 등장 애니메이션은 끝난 모습이고, 값을 쥐지 않고 끝난 알림은 다시 돌지 않으며, 끝없이 도는 점은 돌고 있다
    let card = e.eval(&a, &format!("[{}, {}]", css("card", "opacity"), css("card", "transform"))).await;
    // 끝 값을 쥔 애니메이션이 내는 변형은 단위 행렬로 읽힌다(`none`과 같은 모습)
    check!(card[0] == json!("1") && (card[1] == json!("none") || card[1] == json!("matrix(1, 0, 0, 1, 0, 0)")), format!("the card that had risen into place: {card}"))?;
    let toast = e.eval(&a, &format!("[{}, document.getElementById('toast').getAnimations().length]", css("toast", "opacity"))).await;
    check!(toast == json!(["1", 0]), format!("the toast that had popped in must not pop in again: {toast}"))?;
    let spin0 = e.eval(&a, &css("spinner", "transform")).await;
    sleep(250).await;
    let spin1 = e.eval(&a, &css("spinner", "transform")).await;
    check!(spin0 != spin1 && spin0 != json!("none"), format!("the spinner should keep turning: {spin0} then {spin1}"))?;
    // `@starting-style`로 나타난 배지는 복사본을 열 때 다시 흐려졌다 나타나지 않는다(5초 전환이 돌지 않는다): 검증이 찍은 화면과 같은 모습으로 열린다
    let badge = e.eval(&a, &format!("[{}, document.getElementById('badge').getAnimations().length]", css("badge", "opacity"))).await;
    check!(badge == json!(["1", 0]), format!("the badge must not fade in again: {badge}"))?;
    // 복사본은 자리를 잡는다(입력 기록이 표지를 거둔다)
    check!(wait_for(3000, || async { e.eval(&a, "document.documentElement.hasAttribute('data-tr-settle')").await == json!(false) }).await, "the copy never settled")?;
    // 자리를 잡은 뒤에도 끝난 애니메이션은 끝난 모습이다(표지를 거두며 중간 값이 남지 않는다)
    sleep(100).await;
    let shadow = "getComputedStyle(document.getElementById('xsh').shadowRoot.getElementById('sht')).opacity";
    let ends = e.eval(&a, &format!("[{}, {}, {}, {shadow}]", css("card", "opacity"), css("toast", "opacity"), css("card", "transform"))).await;
    check!(
        ends[0] == json!("1") && ends[1] == json!("1") && (ends[2] == json!("none") || ends[2] == json!("matrix(1, 0, 0, 1, 0, 0)")) && ends[3] == json!("1"),
        format!("after settling, finished animations moved (card, toast, card transform, shadow toast): {ends}")
    )?;
    // 서버에서 그린 `<style>`이 제자리에 남아 `:first-child`·형제 결합자가 살아 있는 페이지와 같게 맞는다
    let em = e.eval(&a, &format!("[{}, {}]", css("emp", "color"), css("emp", "fontWeight"))).await;
    check!(em == json!(["rgb(34, 34, 34)", "700"]), format!("the inline <style> next to its element moved: {em}"))?;
    // SVG 안의 `<style>`도 제자리에서 걸린다: 단추의 첫 자식은 여전히 아이콘이고(`.ib>svg:first-child`), SVG 안의 규칙도 맞는다
    let ib = e.eval(&a, &format!("[{}, {}]", css("ibsvg", "marginRight"), css("ibr", "fill"))).await;
    check!(ib == json!(["6px", "rgb(0, 170, 0)"]), format!("the svg icon is no longer the button's first child or its own style is lost: {ib}"))?;
    // 동결 때 돌던 애니메이션의 시작 시각은 어디에 있든 옮겨져, 자리를 잡은 뒤 애니메이션 객체가 쥔다(음수 지연 = 동결 때까지 돈 만큼):
    // 인라인 SVG의 도는 사각형, `<html>` 자신, 페이지가 `style`에 `!important`로 적은 도는 점. 덧붙였던 `style`은 원래 글로 돌아간다
    let pins = e.eval(&a, "[document.getElementById('ibr'), document.documentElement, document.getElementById('imp')].map(x => x.getAnimations().map(y => y.effect.getTiming().delay < 0).join())").await;
    check!(pins == json!(["true", "true", "true"]), format!("the frozen start time was lost (svg rect, html, inline !important): {pins}"))?;
    let imp = e.eval(&a, "[document.getElementById('imp').getAttribute('style'), document.getElementById('imp').hasAttribute('data-tr-st')]").await;
    check!(imp[0].as_str().is_some_and(|s| s.contains("spin !important") && !s.contains("animation-delay") && !s.contains("ms")) && imp[1] == json!(false), format!("the inline style was not restored after settling: {imp}"))?;
    // 안에 스크립트가 맡는 것이 없는 `<details>`는 복사본 안에서 펼쳐도 되는 것으로 적혔다
    check!(e.eval(&a, "document.getElementById('det').getAttribute('data-tr-dt')").await == json!("1"), "the plain details was not marked")?;
    seen.push("open: finished animations kept their end state, the spinner turns, the badge did not fade in, inline styles stayed in place".into());
    // 단추: 색이 전환으로 바뀐다(중간 색을 거친다)
    check!(e.eval(&a, &css("btn", "cursor")).await == json!("pointer"), "the button cursor")?;
    hover_el(&e, &a, "btn").await;
    sleep(150).await;
    let mid = e.eval(&a, &css("btn", "backgroundColor")).await;
    check!(mid != json!("rgb(0, 0, 200)") && mid != json!("rgb(200, 0, 0)"), format!("the hover colour should be on its way (transition): {mid}"))?;
    check!(wait_for(2000, || async { e.eval(&a, &css("btn", "backgroundColor")).await == json!("rgb(200, 0, 0)") }).await, format!("the button did not turn red on hover: {}", e.eval(&a, &css("btn", "backgroundColor")).await))?;
    seen.push(format!("button hover via a transition (mid {mid})"));
    // 메뉴: 마우스를 올리면 열리고 등장 애니메이션이 돈다
    check!(e.eval(&a, &css("drop", "display")).await == json!("none"), "the menu starts closed")?;
    hover_el(&e, &a, "menu").await;
    sleep(60).await;
    let drop = e.eval(&a, &format!("[{}, document.getElementById('drop').getAnimations().length]", css("drop", "display"))).await;
    check!(drop == json!(["block", 1]), format!("the hover menu should open with its entrance animation: {drop}"))?;
    check!(e.eval(&a, "document.getElementById('btn').matches(':hover')").await == json!(false), "the button lost the hover")?;
    seen.push("hover menu opened with its animation".into());
    // 값을 쥐고 끝난 등장 애니메이션의 카드도 마우스를 올리면 테두리 색이 바뀐다
    hover_el(&e, &a, "card").await;
    check!(wait_for(2000, || async { e.eval(&a, &css("card", "outlineColor")).await == json!("rgb(0, 128, 0)") }).await, format!("the risen card did not react to hover: {}", e.eval(&a, &css("card", "outlineColor")).await))?;
    // 끝없이 도는 점: 마우스를 올리면 색이 바뀐다
    hover_el(&e, &a, "spinner").await;
    check!(wait_for(1000, || async { e.eval(&a, &css("spinner", "backgroundColor")).await == json!("rgb(255, 165, 0)") }).await, format!("the spinning dot did not react to hover: {}", e.eval(&a, &css("spinner", "backgroundColor")).await))?;
    // 흐르는 띠: 마우스를 올리면 멈춘다
    hover_el(&e, &a, "marquee").await;
    check!(wait_for(1000, || async { e.eval(&a, "document.getElementById('mq').getAnimations().map(x => x.playState).join()").await == json!("paused") }).await, "the marquee did not pause on hover")?;
    // 마우스를 올려야 도는 아이콘
    check!(e.eval(&a, "document.getElementById('wiggle').getAnimations().length").await == json!(0), "the icon should be still before hover")?;
    hover_el(&e, &a, "wiggle").await;
    check!(wait_for(1000, || async { e.eval(&a, "document.getElementById('wiggle').getAnimations().map(x => x.playState).join()").await == json!("running") }).await, "the icon did not spin on hover")?;
    seen.push("card, spinner, marquee and icon react to hover".into());
    // 값을 쥐지 않고 끝난 흐려짐: 자리를 잡을 때 채움을 쥐지 않았으므로 채움만 바꾸는 마우스 올림 규칙이 걸려 끝 값을 쥔다(살아 있는 페이지와 같다)
    check!(e.eval(&a, &css("fillx", "opacity")).await == json!("1"), "the finished fade should show its unfilled look")?;
    hover_el(&e, &a, "fillx").await;
    check!(
        wait_for(1000, || async { e.eval(&a, &css("fillx", "opacity")).await == json!("0.3") }).await,
        format!("a hover rule changing only animation-fill-mode did not apply: {}", e.eval(&a, &css("fillx", "opacity")).await)
    )?;
    seen.push("a fill-mode-only hover rule applies".into());
    // 동결 때 다른 애니메이션이 돌던(또는 끝난) 요소도 마우스를 올려 새로 붙는 애니메이션은 처음부터 돈다: 동결 때의 시작 시각을 받지 않는다
    let fresh = |el: &str, name: &str| {
        format!("document.getElementById('{el}').getAnimations().filter(x => x.animationName === '{name}').map(x => x.playState === 'running' && x.currentTime < 400).join()")
    };
    hover_el(&e, &a, "bump").await;
    sleep(60).await;
    let bump = e.eval(&a, &fresh("bump", "bump")).await;
    check!(bump == json!("true"), format!("the hover animation of a glowing button started finished or late: {bump}"))?;
    hover_el(&e, &a, "shake").await;
    sleep(60).await;
    let shake = e.eval(&a, &fresh("shake", "shake")).await;
    check!(shake == json!("true"), format!("the hover animation of a popped-in button started finished or late: {shake}"))?;
    hover_el(&e, &a, "tip").await;
    sleep(60).await;
    let tip = e.eval(&a, "document.getElementById('tip').getAnimations({ subtree: true }).filter(x => x.effect.pseudoElement === '::after').map(x => x.playState === 'running' && x.currentTime < 400).join()").await;
    check!(tip == json!("true"), format!("the tooltip's entrance animation did not run: {tip}"))?;
    seen.push("hover-switched animations and the hover tooltip start fresh".into());
    // `::after` 밑줄이 전환으로 자란다
    hover_el(&e, &a, "under").await;
    let full = e.eval(&a, "getComputedStyle(document.getElementById('under')).width").await;
    check!(wait_for(2000, || async { e.eval(&a, "getComputedStyle(document.getElementById('under'), '::after').width").await == full }).await, format!("the underline did not grow to {full}"))?;
    // 마우스가 떠나면 단추는 원래 색으로 돌아간다
    hover(&e, &a, 900.0, 700.0).await;
    check!(wait_for(2000, || async { e.eval(&a, &css("btn", "backgroundColor")).await == json!("rgb(0, 0, 200)") }).await, "the button did not return to blue")?;
    seen.push("underline grew; leaving restores".into());
    // 안쪽 스크롤 상자: 동결 때 자리에서 휠로 스크롤되고 문서는 움직이지 않는다
    check!(e.eval(&a, "document.getElementById('scroller').scrollTop").await == json!(30), "the inner box was not at its frozen position")?;
    let y0 = e.scroll_y(&a).await;
    let p = e.eval(&a, &center_of("scroller")).await;
    e.wheel_at(&a, p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0), 60.0).await;
    check!(wait_for(2000, || async { e.eval(&a, "document.getElementById('scroller').scrollTop").await.as_f64().unwrap_or(0.0) > 30.0 }).await, "the inner box did not scroll")?;
    check!(e.scroll_y(&a).await == y0, "the page scrolled instead of the inner box")?;
    // `<details>`: 요약을 누르면 펼쳐지고 탭은 복사본 그대로다
    e.click_at(&a, &center_of("sum")).await;
    check!(wait_for(1000, || async { e.eval(&a, "document.getElementById('det').open").await == json!(true) }).await, "the details did not open")?;
    sleep(1500).await;
    if let Err(m) = stays_a_copy(&e, &a, &origin, "after hovering, scrolling a box and opening a details element").await {
        bad.push(m);
    }
    seen.push("inner box scrolled, details opened, still the copy".into());
    ensure(bad.is_empty(), format!("{} of the checks failed: {}", bad.len(), bad.join(" | ")))?;
    Ok(seen.join("; "))
}

/// HTML 복사본의 `<details>` 요약 줄은 안에 스크립트가 맡는 것이 없던 것만 복사본 안에서 펼친다. 요약 줄에 처리기가 있거나(되살려 그 요약 줄을 다시 누른다),
/// 닫혀 있어 동결 때 적지 못한 단추가 안에 있거나(되살려 펼친다: 사용자는 되살린 페이지에서 그 단추를 누른다), 요약 줄 안의 처리기가 있는 것을 누른 것(그것을 다시 누른다)은
/// 예전처럼 되살리고 눌림을 되풀이한다. 동결 때 적지 못한 요약 줄(안쪽 스크롤 칸에 가려 있었다)은 복사본에서 칸을 스크롤해 누르면 복사본은 펼치지 않고
/// (되살린 페이지와 다른 모습을 보이지 않는다) 되살린 페이지에서 그 요약 줄을 찾아 누른다. 경우마다 따로 동결한다.
async fn html_copy_summaries_with_scripted_parts_revive_and_replay(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    let mut seen = Vec::new();
    for (k, target, pre, live, want) in [
        ("h", "hsum", "", "[window.__hs || 0, document.getElementById('hdet').open]", json!([1, true])),
        ("c", "csum", "", "[document.getElementById('cdet').open, !!document.getElementById('copy').getClientRects().length]", json!([true, true])),
        ("s", "sx", "", "[window.__sx || 0, document.getElementById('sdet').open]", json!([1, false])),
        ("q", "qsum", "document.getElementById('pane').scrollTop = 200", "[document.getElementById('qdet').open, window.__q || 0]", json!([true, 0])),
    ] {
        let page = format!("interactive-details.html?k={k}");
        let (a, mark) = html_copy_of(&e, &page).await?;
        let marks = e.eval(&a, "['hdet', 'cdet', 'sdet', 'qdet', 'pdet'].map(i => document.getElementById(i).getAttribute('data-tr-dt'))").await;
        ensure(marks == json!([null, null, null, null, "1"]), format!("only the plain details may open in the copy: {marks}"))?;
        if !pre.is_empty() {
            e.eval(&a, pre).await;
            // 그 요약 줄은 동결 때 적지 못한 것이다(칸에 가려 있었다)
            ensure(e.eval(&a, &format!("document.getElementById('{target}').hasAttribute('data-tr-c')")).await == json!(false), format!("{target} was recorded at freeze"))?;
        }
        // 복사본에서 그 눌림이 펼침을 막았는지(되살린 페이지가 정한다) 복사본 문서의 처리기로 본다
        e.eval(&a, "window.__dp = 'unset'; addEventListener('click', (e) => { window.__dp = e.defaultPrevented; })").await;
        e.click_at(&a, &center_of(target)).await;
        let dp = e.eval(&a, "[window.__dp ?? null, ['hdet', 'cdet', 'sdet', 'qdet'].map(i => document.getElementById(i).open)]").await;
        // 되살린 문서로 이미 바뀌었으면(`__dp`가 없다) 복사본은 볼 수 없다
        let copy_seen = dp[0] != Value::Null;
        if copy_seen {
            ensure(dp == json!([true, [false, false, false, false]]), format!("{target}: the copy opened a non-plain details itself: {dp}"))?;
        }
        let url = e.orig(&page);
        let revived = || async { e.url_of(&a).await == url && e.eval(&a, "document.readyState==='complete'&&!document.querySelector('[style*=\"2147483647\"]')").await == json!(true) };
        ensure(wait_for(20_000, revived).await, format!("{target}: the click did not revive: {}", e.url_of(&a).await))?;
        let ok = wait_for(3000, || async { e.eval(&a, live).await == want }).await;
        let got = e.eval(&a, live).await;
        ensure(ok, format!("{target}: the click was not replayed on the live page: {got}, want {want}; {}", trace_since(mark)))?;
        seen.push(format!("{target} -> {got}{}", if copy_seen { " (the copy stayed closed)" } else { " (revived before the copy could be read)" }));
    }
    Ok(format!("revived and replayed: {}", seen.join(", ")))
}

/// 재료 모으기가 끝난 애니메이션을 다 찾지 못한 페이지(값을 쥐지 않고 끝난 등장 애니메이션이 2100개): 복사본은 자리 잡는 동안 모든 요소를 끝난 것으로 둔다.
/// 자리를 잡은 뒤에는 마우스를 올려야 보이는 메뉴(동결 때 그려지지 않았다)의 등장 애니메이션과 마우스를 올리면 바뀌는 애니메이션이 처음부터 돈다.
async fn html_copy_with_a_cut_animation_scan_still_animates_on_hover(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    let (a, _) = html_copy_of(&e, "interactive-cut.html").await?;
    let cut = e.eval(
        &a,
        "[...document.styleSheets].some(s => { try { return [...s.cssRules].some(r => r.cssRules && [...r.cssRules].some(x => x.selectorText === ':root[data-tr-settle] *' && /animation-delay/.test(x.cssText))); } catch (_) { return false; } })",
    )
    .await;
    ensure(cut == json!(true), "the copy was not made with the cut scan's rule (the fixture did not cut the scan)")?;
    let f = e.eval(&a, "[getComputedStyle(document.querySelector('.f')).opacity, document.querySelector('.f').getAnimations().length]").await;
    ensure(f == json!(["0.5", 0]), format!("a finished entrance animation ran again: {f}"))?;
    ensure(wait_for(3000, || async { e.eval(&a, "document.documentElement.hasAttribute('data-tr-settle')").await == json!(false) }).await, "the copy never settled")?;
    hover_el(&e, &a, "menu").await;
    sleep(60).await;
    let drop = e.eval(&a, "document.getElementById('drop').getAnimations().map(x => x.playState === 'running' && x.currentTime < 400).join()").await;
    ensure(drop == json!("true"), format!("the hover menu's entrance animation did not run: {drop}"))?;
    hover_el(&e, &a, "bump").await;
    sleep(60).await;
    let bump = e.eval(&a, "document.getElementById('bump').getAnimations().filter(x => x.animationName === 'bump').map(x => x.playState === 'running' && x.currentTime < 400).join()").await;
    ensure(bump == json!("true"), format!("the hover animation started finished: {bump}"))?;
    Ok(format!("cut scan: finished ones stay finished ({f}); hover menu {drop}, hover animation {bump}"))
}

/// `copy-clicks.html`의 글자 칸 가운데(뷰포트 좌표).
const COPY_CLICKS_Q: (f64, f64) = (610.0, 220.0);
/// `copy-clicks.html`에서 아무것도 없는 빈 곳.
const COPY_CLICKS_BLANK: (f64, f64) = (900.0, 600.0);
/// `copy-clicks.html`의 따로 떨어진 단추(Like) 가운데.
const COPY_CLICKS_B1: (f64, f64) = (610.0, 120.0);

/// HTML 복사본의 빈 곳 눌림은 되살리기만 하고 아무것도 누르지 않는다: 복사본에서 안쪽 스크롤 칸을 내려 동결 때 그 칸의 단추가 있던 자리가 빈 곳이 된 뒤
/// 그 자리를 눌러도, 되살린 페이지에서 그 단추를 누르지 않는다(동결 때 적은 컨트롤의 자리와 맞춰 보지 않는다).
async fn html_copy_blank_click_after_scrolling_a_pane_presses_nothing(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=0&wait=1500&k=pane";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    let p = e.eval(&a, "(() => { const r = document.getElementById('pb').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()").await;
    let (x, y) = (p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0));
    e.eval(&a, "document.getElementById('pane').scrollTop = 300").await;
    sleep(300).await;
    let under = e.eval(&a, &format!("(() => {{ const el = document.elementFromPoint({x}, {y}); return el ? el.id || el.tagName : null; }})()")).await;
    ensure(x > 0.0 && under != json!("pb"), format!("the pane of the copy did not scroll its button away from ({x}, {y}): {under}"))?;
    e.click(&a, x, y).await;
    let url = e.orig(PAGE);
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("a click on an empty spot of the html copy did not revive: {}", e.url_of(&a).await))?;
    sleep(1500).await;
    let r = counters(&e, &a).await;
    let t = trace_since(mark);
    ensure(r["pb"] == 0 && !t.contains("replayed a click"), format!("the empty-spot click pressed the pane button that was there when frozen: {r}; {t}"))?;
    Ok(format!("an empty-spot click where the scrolled-away pane button had been revived without pressing it: {r}"))
}

/// HTML 복사본에서 안쪽 스크롤 목록을 내려 줄 B의 단추가 동결 때 줄 A의 단추가 있던 자리에 오게 한 뒤 그 단추를 누르면, 되살린 페이지에서 줄 B의 단추를 누른다:
/// 눌림을 좌표가 아니라 누른 요소(동결 때 적은 컨트롤의 순번)로 알린다. 좌표로 맞춰 보면 동결 때 그 자리에 있던 줄 A의 단추를 누른다.
async fn html_copy_click_in_a_scrolled_list_presses_the_item_clicked(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=0&wait=1500&k=list";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    let p = e.eval(&a, "(() => { const r = document.querySelector('#ra button').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()").await;
    let (x, y) = (p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0));
    e.eval(&a, "document.getElementById('list').scrollTop = 100").await;
    sleep(300).await;
    let under = e.eval(&a, &format!("(() => {{ const el = document.elementFromPoint({x}, {y}); return el && el.closest('li') ? el.tagName + '@' + el.closest('li').id : null; }})()")).await;
    ensure(x > 0.0 && under == json!("BUTTON@rb"), format!("the list of the copy did not bring row B's button to ({x}, {y}): {under}"))?;
    e.click(&a, x, y).await;
    let url = e.orig(PAGE);
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("a click on a button of the html copy did not revive: {}", e.url_of(&a).await))?;
    sleep(1500).await;
    let r = counters(&e, &a).await;
    ensure(r["lb"] == 1 && r["la"] == 0, format!("the click on row B's button pressed {r} on the live page; {}", trace_since(mark)))?;
    Ok(format!("after scrolling the list of the copy, a click on row B's button pressed row B's button on the live page: {r}"))
}

/// HTML 복사본에서 목록을 내린 뒤 키로 되살리는 동안(본문이 2.5초 늦게 와 덮개가 떠 있다) 덮개 위에서 줄 B의 단추를 누르면,
/// 동결 때 그 자리에 있던 줄 A의 단추를 되살린 페이지에서 누르지 않는다: 덮개는 그 복사본의 화면이라 좌표로 컨트롤을 맞춰 보지 않는다.
async fn html_copy_click_on_the_cover_after_scrolling_a_list_presses_nothing(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=2500&wait=0&k=cover";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    let p = e.eval(&a, "(() => { const r = document.querySelector('#ra button').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()").await;
    let (x, y) = (p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0));
    e.eval(&a, "document.getElementById('list').scrollTop = 100").await;
    sleep(300).await;
    e.press_keys(&a, "x").await;
    let cover = "!!document.querySelector('[style*=\"2147483647\"]')";
    ensure(wait_for(10_000, || async { e.is_orig(&a, PAGE).await && e.eval(&a, cover).await == json!(true) }).await, format!("no cover over the loading page: {}; {}", e.url_of(&a).await, trace_since(mark)))?;
    e.click(&a, x, y).await;
    let url = e.orig(PAGE);
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("the cover never came down: {}", e.url_of(&a).await))?;
    sleep(1500).await;
    let r = counters(&e, &a).await;
    let t = trace_since(mark);
    ensure(r["la"] == 0 && !t.contains("replayed a click"), format!("the click on the cover pressed what was there when frozen: {r}; {t}"))?;
    Ok(format!("a click on the cover of an html copy with a scrolled list pressed nothing on the live page: {r}"))
}

/// 동결 때 처리기(`onclick`)로 눌러 볼 수 있던 상자(역할·손가락 커서 없음)를 HTML 복사본에서 누르면 되살린 페이지에서 그 상자를 누른다:
/// 복사본에서는 처리기가 정제돼 사라지지만, 동결 때 적은 컨트롤의 표지로 빈 곳이 아니라 그 컨트롤을 누른 것으로 알린다.
async fn html_copy_click_on_a_recorded_handler_box_is_replayed(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=0&wait=1500&k=od";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    let p = e.eval(&a, "(() => { const el = document.getElementById('od'), r = el.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2, h: el.hasAttribute('onclick') }; })()").await;
    ensure(p["h"] == json!(false), format!("the copy kept the handler: {p}"))?;
    e.click(&a, p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0)).await;
    let url = e.orig(PAGE);
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("a click on the box did not revive: {}", e.url_of(&a).await))?;
    sleep(1500).await;
    let r = counters(&e, &a).await;
    ensure(r["od"] == 1, format!("the box was not pressed on the live page: {r}; {}", trace_since(mark)))?;
    Ok(format!("a click on a box that had a click handler when frozen pressed it on the live page: {r}"))
}

/// HTML 복사본의 빈 곳을 누르고(더블클릭인지 보려고 되살림이 0.5초 기다린다) 곧바로 글자 칸을 눌러 친 글자는 되살린 페이지의 그 칸에 들어간다:
/// 기다리던 빈 곳 눌림이 뒤늦게 가서 그 칸의 초점과 쳐 둔 글자를 지우지 않는다. 원래 주소는 1.5초 늦게 답해 그동안 복사본 문서가 남는다.
async fn html_copy_blank_click_then_typing_keeps_the_text(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=0&wait=1500&k=type";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    e.click(&a, COPY_CLICKS_BLANK.0, COPY_CLICKS_BLANK.1).await;
    e.click(&a, COPY_CLICKS_Q.0, COPY_CLICKS_Q.1).await;
    e.press_keys(&a, "hello").await;
    let url = e.orig(PAGE);
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("never revived: {}", e.url_of(&a).await))?;
    sleep(1500).await;
    let v = e.eval(&a, "document.getElementById('q').value").await;
    ensure(v == json!("hello"), format!("the text typed after an empty-spot click was lost: {v}; {}", trace_since(mark)))?;
    Ok(format!("an empty-spot click, then a click on the field and typing: the live field has {v}"))
}

/// HTML 복사본에서 글자 칸을 누른 뒤 빈 곳을 눌러 그 칸을 떠났다면, 그 뒤에 친 글자는 되살린 페이지의 그 칸에 들어가지 않는다:
/// 빈 곳 눌림(`blank`)이 앞서 누른 칸의 초점과 쳐 둔 글자를 버린다. 원래 주소는 1.5초 늦게 답해 그동안 복사본 문서가 남는다.
async fn html_copy_click_away_from_a_field_drops_its_focus(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=0&wait=1500&k=away";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    e.click(&a, COPY_CLICKS_Q.0, COPY_CLICKS_Q.1).await;
    sleep(100).await;
    e.click(&a, COPY_CLICKS_BLANK.0, COPY_CLICKS_BLANK.1).await;
    // 빈 곳 눌림은 더블클릭인지 보려고 0.5초 기다렸다 간다: 그 뒤에 친다
    sleep(700).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), format!("the copy was gone before typing: {}", e.url_of(&a).await))?;
    e.press_keys(&a, "hello").await;
    let url = e.orig(PAGE);
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("never revived: {}", e.url_of(&a).await))?;
    sleep(1500).await;
    let v = e.eval(&a, "document.getElementById('q').value").await;
    let t = trace_since(mark);
    ensure(v == json!("") && !t.contains("typed text replayed"), format!("the text typed after clicking away from the field went into it: {v}; {t}"))?;
    Ok(format!("a click on the field, then on an empty spot, then typing: the live field stays empty ({v})"))
}

async fn copy_fast_click_away_does_not_type_in_the_previous_field(fx: &Arc<Fixtures>) -> Res {
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, "slow/copy-clicks.html?ms=0&wait=1500&k=fast-away".into()).await?;
        e.click(&a, COPY_CLICKS_Q.0, COPY_CLICKS_Q.1).await;
        sleep(100).await;
        e.click(&a, COPY_CLICKS_BLANK.0, COPY_CLICKS_BLANK.1).await;
        e.press_keys(&a, "hello").await;
        ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), "copy left before typing finished")?;
        k1_revived(&e, &a, &url, mark).await?;
        let v = e.eval(&a, "document.getElementById('q').value").await;
        ensure(v == json!("") && !trace_since(mark).contains("typed text replayed"), format!("{kind:?}: typed after leaving the field: {v}"))?;
    }
    Ok("typing during the double-click interval did not reach the previous field".into())
}

async fn copy_cover_navigation_keeps_key_order_and_horizontal_scroll(fx: &Arc<Fixtures>) -> Res {
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, "slow/copy-clicks.html?ms=1800&k=nav".into()).await?;
        e.ctl.user_revive(&a).await.map_err(err)?;
        let covered = "document.readyState==='loading' && !!document.querySelector('[style*=\"2147483647\"]')";
        ensure(wait_for(8000, || async { e.url_of(&a).await == url && e.eval(&a, covered).await == true }).await, "no loading cover")?;
        e.eval(&a, "document.documentElement.style.minWidth='2600px'").await;
        for (key, vk) in [("ArrowRight", 39), ("Home", 36), ("End", 35), ("ArrowUp", 38)] {
            e.press_named_key(&a, key, vk).await;
        }
        ensure(e.eval(&a, covered).await == true, "cover ended during key sequence")?;
        k1_revived(&e, &a, &url, mark).await?;
        let pos = e.eval(&a, "[scrollX, document.scrollingElement.scrollHeight - document.scrollingElement.clientHeight - scrollY]").await;
        ensure(pos == json!([40, 40]), format!("{kind:?}: [x, distance from bottom] = {pos}; {}", trace_since(mark)))?;
    }
    Ok("both covers kept rightward movement and the last vertical destination minus one arrow step".into())
}

async fn copy_cover_page_scroll_during_click_replay_stays_put(fx: &Arc<Fixtures>) -> Res {
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, "slow/copy-clicks.html?ms=500&k=late-scroll".into()).await?;
        e.click(&a, 610.0, 120.0).await;
        let replayed = "window.R?.b1===1 && !!document.querySelector('[style*=\"2147483647\"]')";
        ensure(wait_for(8000, || async { e.eval(&a, replayed).await == true }).await, format!("{kind:?}: no covered click replay"))?;
        e.press_named_key(&a, "ArrowDown", 40).await;
        ensure(e.eval(&a, replayed).await == true, "cover ended before key was received")?;
        let r = k1_revived(&e, &a, &url, mark).await?;
        let y = e.scroll_y(&a).await;
        ensure(r["b1"] == 1 && y == 40, format!("{kind:?}: clicks {r}, y={y}; {}", trace_since(mark)))?;
    }
    Ok("the page kept the arrow step and the button fired once".into())
}

/// 복사본 기록이 도는 격리 세계(같은 이름의 새 문맥, 입력 바인딩 `__trIn`이 놓인다)에서 식을 평가한다.
async fn eval_in_recorder_world(e: &Env, id: &str, expr: &str) -> Result<Value, String> {
    let s = e.session(id).await;
    let tree = e.cdp.page(&s, "Page.getFrameTree", json!({})).await.map_err(err)?;
    let frame = tree.pointer("/frameTree/frame/id").and_then(Value::as_str).ok_or("no frame")?.to_string();
    let w = e.cdp.page(&s, "Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": "tabripple" })).await.map_err(err)?;
    let ctx = w.get("executionContextId").cloned().ok_or("no world")?;
    let r = e.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "contextId": ctx, "returnByValue": true })).await.map_err(err)?;
    Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

/// HTML 복사본에서 글자 칸을 누른 알림이 늦게 닿아도(컨트롤러가 바빴다), 그보다 뒤에 일어난 빈 곳 눌림은 늦은 알림으로 버리지 않는다:
/// 차례는 복사본 문서가 잰 입력의 시각으로 가린다(컨트롤러가 받은 시각과 견주지 않는다). 시험은 복사본 기록이 보내는 알림을 그 격리 세계에서 그대로 보내
/// 닿는 때를 정한다: 글자 칸 눌림(0.3초 전에 일어났다)이 지금 닿고, 바로 이어 그 0.05초 뒤에 일어난 빈 곳 눌림이 닿는다. 그 뒤 친 글자는 그 칸에 들어가지 않는다.
async fn html_copy_input_order_follows_the_page_clock(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=0&wait=1500&k=order";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    let sent = eval_in_recorder_world(
        &e,
        &a,
        "(() => { if (typeof __trIn !== 'function') return 'no binding'; const q = document.getElementById('q'), now = performance.timeOrigin + performance.now(); \
         __trIn(JSON.stringify({ src: 'copy', k: 'ctl', c: +q.getAttribute('data-tr-c'), tag: 'input', m: 0, ts: now - 300 })); \
         __trIn(JSON.stringify({ src: 'copy', k: 'blank', age: 250, ts: now - 250 })); return 'sent'; })()",
    )
    .await?;
    ensure(sent == json!("sent"), format!("could not reach the recorder's binding: {sent}"))?;
    sleep(200).await;
    e.press_keys(&a, "hello").await;
    let url = e.orig(PAGE);
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("never revived: {}", e.url_of(&a).await))?;
    sleep(1500).await;
    let v = e.eval(&a, "document.getElementById('q').value").await;
    let t = trace_since(mark);
    ensure(v == json!("") && !t.contains("late empty-spot click"), format!("the later empty-spot click was taken as older than the field click: {v}; {t}"))?;
    Ok(format!("a field click delivered late and a later empty-spot click: the live field stays empty ({v})"))
}

/// HTML 복사본의 빈 곳을 누르고(되살림이 0.5초 기다린다) 그사이 윗글쇠만 눌렀다 떼도 되살린다: 스스로 되살리지 않는 키는 기다리던 되살림을 거두지 않는다.
async fn html_copy_blank_click_then_shift_still_revives(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=0&wait=0&k=shift";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    e.click(&a, COPY_CLICKS_BLANK.0, COPY_CLICKS_BLANK.1).await;
    sleep(100).await;
    let s = e.session(&a).await;
    for (t, m) in [("rawKeyDown", 8), ("keyUp", 0)] {
        e.cdp.page(&s, "Input.dispatchKeyEvent", json!({ "type": t, "key": "Shift", "code": "ShiftLeft", "windowsVirtualKeyCode": 16, "modifiers": m })).await.map_err(err)?;
    }
    let url = e.orig(PAGE);
    ensure(wait_for(10_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("a Shift press cancelled the empty-spot click: {}; {}", e.url_of(&a).await, trace_since(mark)))?;
    Ok("an empty-spot click followed by a lone Shift press revived".into())
}

/// HTML 복사본에서 낱말을 더블클릭해 골라 둔 채 따로 떨어진 단추를 누르면 되살리고 그 단추를 누른다(고른 글을 푸는 눌림으로 보고 버리지 않는다).
async fn html_copy_button_click_with_a_word_selected_revives(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    const PAGE: &str = "slow/copy-clicks.html?ms=0&wait=1500&k=sel";
    let (a, mark) = html_copy_of(&e, PAGE).await?;
    let w = e
        .eval(&a, "(() => { const t = document.getElementById('w').firstChild, r = document.createRange(); r.setStart(t, 0); r.setEnd(t, 4); const b = r.getBoundingClientRect(); return { x: b.left + b.width / 2, y: b.top + b.height / 2 }; })()")
        .await;
    e.double_click(&a, w["x"].as_f64().unwrap_or(0.0), w["y"].as_f64().unwrap_or(0.0)).await;
    sleep(1000).await;
    let picked = e.eval(&a, "getSelection().toString()").await;
    ensure(picked.as_str().is_some_and(|s| s.trim() == "pick") && tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), format!("double-clicking a word should select it on the copy: {picked}, {}", e.url_of(&a).await))?;
    e.click(&a, COPY_CLICKS_B1.0, COPY_CLICKS_B1.1).await;
    let url = e.orig(PAGE);
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("a button click with a word selected did not revive: {}; {}", e.url_of(&a).await, trace_since(mark)))?;
    sleep(1500).await;
    let r = counters(&e, &a).await;
    ensure(r["b1"] == 1, format!("the button was not pressed on the live page: {r}; {}", trace_since(mark)))?;
    Ok(format!("with a word selected, a click on a separate button revived and pressed it: {r}"))
}

// ---- 복사본의 첫 눌림(`copy-k1.html`): 예전 규칙으로는 동결 때 적지 못해 눌림이 되살리기만 하고 사라지던 받는 것들. 두 복사본 모두에서 본다 ----

const K1: &str = "slow/copy-k1.html?ms=0&wait=1500";

/// 복사본의 종류.
#[derive(Clone, Copy, Debug)]
enum CopyKind {
    Html,
    Image,
}

const BOTH_KINDS: [CopyKind; 2] = [CopyKind::Html, CopyKind::Image];

/// `copy-k1.html`(`qs`를 붙인다)을 `kind`의 복사본으로 열어 그 종류로 보이는지 확인한다. 이미지 복사본은 HTML 복사본을 끈 제품 기본 환경에서 연다.
/// 반환: (환경, 탭, 원래 주소, 이 시험이 시작할 때의 로그 길이).
async fn k1_copy(fx: &Arc<Fixtures>, kind: CopyKind, qs: &str) -> Result<(Env, String, String, usize), String> {
    copy_as(fx, kind, if qs.is_empty() { K1.to_string() } else { format!("{K1}&{qs}") }).await
}

/// 페이지 `page`를 `kind`의 복사본으로 열어 그 종류로 보이는지 확인한다(`k1_copy`와 같다).
async fn copy_as(fx: &Arc<Fixtures>, kind: CopyKind, page: String) -> Result<(Env, String, String, usize), String> {
    match kind {
        CopyKind::Html => {
            let e = product_default_env(fx).await;
            let (a, mark) = html_copy_of(&e, &page).await?;
            let url = e.orig(&page);
            Ok((e, a, url, mark))
        }
        CopyKind::Image => {
            let e = image_copy_env(fx, |_| {}).await;
            let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
            let a = e.open(&page).await;
            e.ready(&a).await;
            sleep(500).await;
            // 고정 층이 있으면 그 층을 따로 찍는 사이 보기 크기가 바뀌었는지 본다: 새 창의 첫 탭은 뒤의 탭을 연 직후 보기 높이가 한 번 바뀌어 이번 동결을 건너뛴다(다음 주기에 다시 한다)
            let mut o = e.freeze_after_hiding(&a).await;
            if matches!(o, FreezeOutcome::Skipped(Skip::Scrolled)) {
                sleep(500).await;
                o = e.ctl.freeze_now(&a).await;
            }
            frozen_info(&o)?;
            e.ctl.activate(&a).await.map_err(err)?;
            let shown = "document.visibilityState==='visible'&&!!document.querySelector('body > #p')&&!document.querySelector('base[href]')&&[...document.images].every(i=>i.complete&&i.naturalWidth>0)";
            ensure(wait_for(8000, || async { e.eval(&a, shown).await == json!(true) }).await, format!("the image copy did not show: {}", e.url_of(&a).await))?;
            sleep(300).await;
            let url = e.orig(&page);
            Ok((e, a, url, mark))
        }
    }
}

/// 되살린 페이지가 떠 덮개가 걷히기를 기다렸다가(그 뒤 1.5초) 카운터를 돌려준다.
async fn k1_revived(e: &Env, a: &str, url: &str, mark: usize) -> Result<Value, String> {
    ensure(wait_for(20_000, || async { revived_and_uncovered(e, a, url).await }).await, format!("never revived: {}; {}", e.url_of(a).await, trace_since(mark)))?;
    sleep(1500).await;
    Ok(counters(e, a).await)
}

/// 복사본에서 열린 그림자 루트 안의 단추를 처음 누르면 되살린 페이지에서 그 단추가 눌린다: 동결 때 그림자 루트 안까지 적고(HTML 복사본은 창이 받은 눌림의 대상이
/// 주인(host)으로 고쳐지므로 이벤트 경로의 첫 칸으로 가린다), 되살린 뒤 그림자 루트 안에서 찾아 누른다.
async fn a_first_click_on_a_shadow_dom_button_of_a_copy_presses_it(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=sh").await?;
        e.click(&a, 160.0, 40.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        ensure(r["sh"] == 1, format!("{kind:?} copy: the shadow button was not pressed once: {r}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: {r}"));
    }
    Ok(format!("a first click on a button inside an open shadow root pressed it once: {}", out.join(" / ")))
}

/// 역할도 처리기 속성도 없이 스크립트 처리기만 단 손가락 커서 상자(React의 `div onClick`)를 복사본에서 처음 누르면 되살린 페이지에서 그 상자가 눌린다.
async fn a_first_click_on_a_pointer_cursor_box_of_a_copy_presses_it(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=rd").await?;
        e.click(&a, 160.0, 110.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        ensure(r["rd"] == 1, format!("{kind:?} copy: the pointer-cursor box was not pressed once: {r}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: {r}"));
    }
    Ok(format!("a first click on a script-only box with a pointer cursor pressed it once: {}", out.join(" / ")))
}

/// 꾸민 상자 위에 투명하게(opacity 0) 얹은 펼침 목록을 복사본에서 처음 누르면 되살린 페이지에서 그 목록이 한 번 눌린다(투명해도 그 자리에서 눌림을 받는 것이다).
/// HTML 복사본에서는 그 목록이 복사본에서 열리거나 초점을 받지 않는다(복사본의 기본 동작을 막는다).
async fn a_first_click_on_a_transparent_select_of_a_copy_opens_it_once(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=cs").await?;
        e.click(&a, 160.0, 180.0).await;
        if let CopyKind::Html = kind {
            let focus = e.eval(&a, "!!document.querySelector('base[href]') && (document.activeElement ? document.activeElement.id || document.activeElement.tagName : '')").await;
            ensure(focus == json!("BODY"), format!("the select of the html copy took the click itself: {focus}"))?;
        }
        let r = k1_revived(&e, &a, &url, mark).await?;
        ensure(r["cs"] == 1, format!("{kind:?} copy: the transparent select was not pressed once: {r}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: {r}"));
    }
    Ok(format!("a first click on a transparent select over a styled box pressed it once on the live page: {}", out.join(" / ")))
}

/// 체크 상자를 품은 라벨의 글자를 복사본에서 처음 누르면 되살린 페이지에서 그 체크 상자가 꼭 한 번 바뀐다. HTML 복사본에서는 복사본의 체크 상자가 바뀌지 않는다
/// (복사본에서 바뀐 상태를 되살린 페이지가 이어받은 뒤 다시 누르면 두 번 바뀌어 꺼진다).
async fn a_first_click_on_a_checkbox_label_of_a_copy_toggles_it_once(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=cb").await?;
        e.click(&a, 120.0, 242.0).await;
        if let CopyKind::Html = kind {
            let v = e.eval(&a, "!!document.querySelector('base[href]') && document.getElementById('cb').checked").await;
            ensure(v == json!(false), format!("the checkbox of the html copy toggled on the copy: {v}"))?;
        }
        let r = k1_revived(&e, &a, &url, mark).await?;
        let on = e.eval(&a, "document.getElementById('cb').checked").await;
        ensure(r["cb"] == 1 && on == json!(true), format!("{kind:?} copy: the checkbox did not toggle exactly once: {r}, checked {on}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: {r}"));
    }
    Ok(format!("a first click on the text of a checkbox label toggled the box exactly once on the live page: {}", out.join(" / ")))
}

/// 복사본의 글자 칸을 누르고 곧바로 친 글자(스페이스 포함)는 되살린 페이지의 그 칸에 빠짐도 겹침도 없이 들어간다. 스페이스는 복사본을 스크롤하지 않는다.
async fn keys_typed_right_after_a_click_on_a_copy_field_land_once(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=nm").await?;
        e.click(&a, 160.0, 320.0).await;
        e.press_keys(&a, "hi there").await;
        k1_revived(&e, &a, &url, mark).await?;
        let v = e.eval(&a, "JSON.stringify({ v: document.getElementById('nm').value, f: document.activeElement && document.activeElement.id, y: Math.round(scrollY) })").await;
        ensure(v == json!("{\"v\":\"hi there\",\"f\":\"nm\",\"y\":0}"), format!("{kind:?} copy: {v}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: {v}"));
    }
    Ok(format!("text typed right after clicking a field of the copy landed once in the live field: {}", out.join(" / ")))
}

/// 복사본의 글자 칸을 누르고 곧바로 입력기로 친 한글(확정한 글자와 아직 조합 중인 마지막 글자)은 되살린 페이지의 그 칸에 한 번 들어간다.
/// HTML 복사본은 그 칸 자신이, 이미지 복사본은 그 자리에 둔 보이지 않는 입력 칸이 입력기의 글을 받는다.
async fn hangul_typed_with_an_ime_right_after_a_click_on_a_copy_field_lands_once(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=ime").await?;
        e.click(&a, 160.0, 320.0).await;
        // 입력기는 초점이 있는 글자 칸에서만 조합한다
        let focused = "(() => { const a = document.activeElement; return !!a && a.tagName === 'INPUT' && (!document.querySelector('base[href]') || a.id === 'nm'); })()";
        ensure(wait_for(3000, || async { e.eval(&a, focused).await == json!(true) }).await, format!("{kind:?} copy: no text field took the focus on the copy; {}", trace_since(mark)))?;
        let s = e.session(&a).await;
        for (comp, commit) in [(vec!["ㅇ", "아", "안"], Some("안")), (vec!["ㄴ", "녀", "녕"], Some("녕")), (vec!["ㅎ", "하"], None)] {
            for t in comp {
                e.cdp.page(&s, "Input.imeSetComposition", json!({ "text": t, "selectionStart": t.chars().count(), "selectionEnd": t.chars().count() })).await.map_err(err)?;
                sleep(20).await;
            }
            if let Some(t) = commit {
                e.cdp.page(&s, "Input.insertText", json!({ "text": t })).await.map_err(err)?;
            }
        }
        k1_revived(&e, &a, &url, mark).await?;
        let v = e.eval(&a, "JSON.stringify({ v: document.getElementById('nm').value, f: document.activeElement && document.activeElement.id })").await;
        ensure(v == json!("{\"v\":\"안녕하\",\"f\":\"nm\"}"), format!("{kind:?} copy: {v}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: {v}"));
    }
    Ok(format!("Hangul typed with an input method right after clicking a field of the copy landed once in the live field: {}", out.join(" / ")))
}

/// 동결 때 적지 못한 것을 수정 키(⌘)와 함께 누르면 되살린 페이지에서 수정 키 없는 눌림으로 누르지 않는다: 사용자가 뜻한 것(새 탭에서 열기 …)과 다르다. 까닭은 기록에 남는다.
async fn a_modified_click_on_an_unrecorded_box_of_a_copy_is_not_replayed_without_modifiers(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=mod").await?;
        let s = e.session(&a).await;
        for (t, n) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 1)] {
            e.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": t, "x": 500.0, "y": 40.0, "modifiers": 4, "button": if n > 0 { "left" } else { "none" }, "clickCount": n })).await.map_err(err)?;
        }
        let r = k1_revived(&e, &a, &url, mark).await?;
        let log = trace_since(mark);
        ensure(r["t1"] == 0, format!("{kind:?} copy: a Cmd-click pressed the tile without the modifier: {r}; {log}"))?;
        ensure(log.contains("not replayed: a click with modifier keys"), format!("{kind:?} copy: no reason for the dropped Cmd-click: {log}"))?;
        out.push(format!("{kind:?}: {r}"));
    }
    Ok(format!("a Cmd-click on an unrecorded box was not replayed as a plain click: {}", out.join(" / ")))
}

/// 초점을 받으면 같은 자리의 새 칸으로 바꿔 끼우는 검색 칸(위키백과)을 복사본에서 누르고 친 글은 되살린 페이지에서 바뀌어 끼운 새 칸에 한 번 들어간다:
/// 초점을 받는 그 순간에 바꾸든(`sync`), 글을 넣은 뒤에 바꾸든(`late`) 같다. 새 칸의 크기가 다르면(300px → 400px, `wide`) 다른 칸일 수 있어 넣지 않는다.
async fn text_typed_into_a_copy_field_that_the_page_swaps_on_focus_lands_once_in_the_new_field(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        for (swap, qs, typed) in [("sync", "swap=sync", "seoul"), ("late", "swap=late", "seoul"), ("wide", "swap=sync&w=400", "")] {
            let (e, a, url, mark) = copy_as(fx, kind, format!("slow/copy-swap.html?ms=0&wait=1500&k={swap}&{qs}")).await?;
            e.click(&a, 150.0, 58.0).await;
            e.press_keys(&a, "seoul").await;
            k1_revived(&e, &a, &url, mark).await?;
            // 늦게 바꾸는 칸은 되살린 뒤 0.4초에 바뀐다(`k1_revived`가 1.5초 기다렸다)
            let v = e.eval(&a, "JSON.stringify({ old: document.getElementById('q') ? document.getElementById('q').value : null, v: document.getElementById('q2') && document.getElementById('q2').value, f: document.activeElement && document.activeElement.id })").await;
            ensure(v == json!(format!("{{\"old\":null,\"v\":\"{typed}\",\"f\":\"q2\"}}")), format!("{kind:?} copy, swap {swap}: {v}; {}", trace_since(mark)))?;
            out.push(format!("{kind:?}/{swap}: {v}"));
        }
    }
    Ok(format!("text typed into a field the page swaps on focus landed once in the new field: {}", out.join(" / ")))
}

/// 복사본의 검색 칸에 친 글은 페이지가 바꿔 끼운 것이 아닌 다른 칸으로 옮겨 가지 않는다: 되살린 뒤 상담 창이 열려 검색 칸에 걸친 제 입력 칸에 초점을 가져가도
/// 글은 검색 칸에만 들어가고(`chat`), 페이지가 검색 칸을 숨기고 같은 자리에 textarea를 두어 초점을 주면(다른 종류의 칸) 어디에도 넣지 않는다(`hide`). 까닭은 기록에 남는다.
async fn text_typed_on_a_copy_field_does_not_follow_the_focus_to_another_field(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        for (swap, want, why) in [
            ("chat", "{\"q\":\"seoul\",\"o\":\"\",\"f\":\"ci\"}", "the field that was clicked is still there"),
            ("hide", "{\"q\":\"\",\"o\":\"\",\"f\":\"ta\"}", "the focused field is of another kind"),
        ] {
            let (e, a, url, mark) = copy_as(fx, kind, format!("slow/copy-swap.html?ms=0&wait=1500&k={swap}&swap={swap}")).await?;
            e.click(&a, 150.0, 58.0).await;
            e.press_keys(&a, "seoul").await;
            k1_revived(&e, &a, &url, mark).await?;
            let v = e.eval(&a, "JSON.stringify({ q: document.getElementById('q').value, o: (document.getElementById('ci') || document.getElementById('ta')).value, f: document.activeElement && document.activeElement.id })").await;
            let log = trace_since(mark);
            ensure(v == json!(want) && log.contains(why), format!("{kind:?} copy, {swap}: {v}; {log}"))?;
            out.push(format!("{kind:?}/{swap}: {v}"));
        }
    }
    Ok(format!("text typed on a copy field did not follow the focus to another field: {}", out.join(" / ")))
}

/// 글을 넣은 뒤 페이지가 그 칸을 같은 자리의 새 칸으로 바꿔 끼웠는데 새 칸의 라벨이 `aria-labelledby`로 가리킨 "Security code"면 넣은 글을 옮기지 않는다:
/// 처음 넣을 때와 같은 비밀 칸 판정을 따라가 넣는 길도 쓴다(`sec`). 누른 칸이 title로만 "Security code"라는 이름을 달았어도 옮기지 않는다(`title`).
async fn text_is_not_carried_into_a_field_named_as_a_security_code(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        for (lab, swap, field) in [("sec", "late", "q2"), ("title", "none", "q")] {
            let (e, a, url, mark) = copy_as(fx, kind, format!("slow/copy-swap.html?ms=0&wait=1500&k={lab}&swap={swap}&lab={lab}")).await?;
            e.click(&a, 150.0, 58.0).await;
            e.press_keys(&a, "seoul").await;
            k1_revived(&e, &a, &url, mark).await?;
            let v = e.eval(&a, &format!("JSON.stringify({{ v: document.getElementById('{field}') && document.getElementById('{field}').value, f: document.activeElement && document.activeElement.id }})")).await;
            ensure(v == json!(format!("{{\"v\":\"\",\"f\":\"{field}\"}}")), format!("{kind:?} copy, {lab}: {v}; {}", trace_since(mark)))?;
            out.push(format!("{kind:?}/{lab}: {v}"));
        }
    }
    Ok(format!("text was not carried into a field named as a security code: {}", out.join(" / ")))
}

/// 이미지 복사본에서 글자가 없고 동결 때 적지 못한 손가락 커서 상자(재생 표시가 가운데를 덮은 동영상 미리보기)를 누르면, 되살린 페이지의 같은 상자가 그 줄의 글자(제목)를
/// 그대로 품을 때 그 상자를 한 번 누른다. 되살린 문서에서 그 자리에 다른 동영상이 왔으면(제목이 바뀌었다) 누르지 않고 까닭을 남긴다.
/// 그 자리에 온 미리보기가 그 크기의 하나뿐인 상자여도(둘째 카드의 미리보기가 낮아졌다) 목록의 다른 카드로 옮겨 간 옛 제목으로 누르지 않는다(`swap` 2).
/// 같은 크기의 다른 미리보기의 카드 글도 같으면(두 카드의 제목이 같아졌다) 어느 것인지 몰라 누르지 않는다(`swap` 3).
async fn a_click_on_a_textless_pointer_box_of_an_image_copy_is_replayed_only_on_the_same_box(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for (swap, want) in [(0, json!({"a":1,"b":0})), (1, json!({"a":0,"b":0})), (2, json!({"a":0,"b":0})), (3, json!({"a":0,"b":0}))] {
        let qs = match swap { 2 => "swap=1&solo=1".to_string(), 3 => "swap=1&twin=1".to_string(), _ => format!("swap={swap}") };
        let why = if swap == 3 { "the same box shows elsewhere" } else { "another row there" };
        let (e, a, url, mark) = copy_as(fx, CopyKind::Image, format!("slow/copy-thumb.html?ms=0&wait=1500&k=t{swap}&{qs}")).await?;
        e.click(&a, 60.0, 60.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        let log = trace_since(mark);
        let got = json!({ "a": r["a"], "b": r["b"] });
        ensure(got == want, format!("swap {swap}: {got}; {log}"))?;
        let ends: Vec<&str> = log.lines().filter(|l| l.contains("replayed a click") || l.contains("not replayed")).collect();
        ensure(ends.len() == 1 && (swap == 0 || ends[0].contains(why)), format!("swap {swap}: the click did not end in exactly one expected line: {log}"))?;
        out.push(format!("swap {swap}: {got} ({})", ends[0].split(": ").last().unwrap_or("")));
    }
    Ok(format!("a click on a textless pointer box of an image copy was replayed only on the same box: {}", out.join(" / ")))
}

/// 이미지 복사본의 두 미리보기가 같은 크기에 같은 길이 표시("4:30")를 달고 있으면 그 표시로는 어느 동영상인지 모른다: 그 카드의 제목까지 견주어,
/// 되살린 페이지의 같은 자리에 다른 동영상이 왔으면(제목이 바뀌었다) 누르지 않고, 그대로면 한 번 누른다.
async fn a_click_on_a_thumbnail_whose_badge_repeats_is_replayed_only_on_the_same_video(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for (swap, want) in [(0, json!({"a":1,"b":0})), (1, json!({"a":0,"b":0}))] {
        let (e, a, url, mark) = copy_as(fx, CopyKind::Image, format!("slow/copy-thumb.html?ms=0&wait=1500&k=bd{swap}&swap={swap}&badge=1")).await?;
        e.click(&a, 60.0, 60.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        let log = trace_since(mark);
        let got = json!({ "a": r["a"], "b": r["b"] });
        ensure(got == want, format!("swap {swap}: {got}; {log}"))?;
        let ends: Vec<&str> = log.lines().filter(|l| l.contains("replayed a click") || l.contains("not replayed")).collect();
        ensure(ends.len() == 1 && (swap == 0 || ends[0].contains("another row there")), format!("swap {swap}: the click did not end in exactly one expected line: {log}"))?;
        out.push(format!("swap {swap}: {got} ({})", ends[0].split(": ").last().unwrap_or("")));
    }
    Ok(format!("a click on a thumbnail whose badge repeats was replayed only on the same video: {}", out.join(" / ")))
}

/// 아주 큰 문서에서도 동결 때 컨트롤 읽기(`CAPTURE_CONTROLS`)는 정한 시간 안에 끝나고(얼리기의 4초 한도에 걸려 하나도 남기지 못하지 않는다) 화면 안의 단추는 남긴다.
async fn controls_capture_on_a_huge_page_ends_in_time_and_keeps_what_is_on_screen(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("copy-heavy.html?n=4000&d=150&c=10").await;
    let js = format!(
        "(() => {{ const t = performance.now(); const l = ({})(100000); return JSON.stringify({{ ms: Math.round(performance.now() - t), n: l.length, target: l.some((c) => c.name === 'Target') }}); }})()",
        tabripple_core::controls::CAPTURE_CONTROLS
    );
    let v = e.eval(&a, &js).await;
    let r: Value = v.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
    let ms = r["ms"].as_u64().unwrap_or(u64::MAX);
    ensure(ms < 1500 && r["target"] == json!(true) && r["n"].as_u64().unwrap_or(0) > 0, format!("capture on a huge page: {v}"))?;
    Ok(format!("controls capture on a huge page: {v}"))
}

const PICK: &str = "slow/copy-pick.html?ms=0&wait=1500";

/// 복사본에서 누른 자리는 되살린 페이지에서도 그 자리다: 카드의 빈 귀퉁이를 누르면 카드만 눌리고(카드 가운데의 '담기' 단추는 눌리지 않는다),
/// 카드 안에서 손가락 커서가 다시 시작되는 '찜' 상자를 누르면 그 상자가 눌린다(카드나 '담기'가 아니다).
/// 아이콘과 이름을 단 단추는 아이콘(`icon`)과 이름(`label`)을 눌러도 한 번 눌린다. 넓은 "Settings" 단추의 글자 없는 오른쪽(`blank`)은 HTML 복사본에서는 눌리고,
/// 이미지 복사본에서는 그 자리의 요소(이름 블록)에 글이 있어 무엇을 눌렀는지 몰라 누르지 않는다.
async fn a_click_on_a_copy_card_is_replayed_at_the_point_the_user_pressed(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let blank = if matches!(kind, CopyKind::Image) { 0 } else { 1 };
        for (what, x, y, want) in [
            ("corner", 60.0, 60.0, json!({"card":1,"buy":0,"fav":0})),
            ("fav", 310.0, 65.0, json!({"card":0,"buy":0,"fav":1})),
            ("blank", 1180.0, 60.0, json!({"st":blank,"ic":0})),
            ("icon", 960.0, 140.0, json!({"st":0,"ic":1})),
            ("label", 995.0, 140.0, json!({"st":0,"ic":1})),
        ] {
            let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k={what}")).await?;
            e.click(&a, x, y).await;
            k1_revived(&e, &a, &url, mark).await?;
            let r = counters(&e, &a).await;
            let got: Value = want.as_object().map(|o| o.keys().map(|k| (k.clone(), r[k].clone())).collect()).unwrap_or_default();
            ensure(got == want, format!("{kind:?} copy, {what}: {got}; {}", trace_since(mark)))?;
            out.push(format!("{kind:?}/{what}: {got}"));
        }
    }
    Ok(format!("clicks on a copy card were replayed at the pressed point: {}", out.join(" / ")))
}

/// 카드 전체가 단추이고 그 안의 "Remove"는 카드의 한 처리기가 나눠 받는다(따로 받는 것으로 보이지 않는다). 복사본에서 누른 자리에 있던 것을 되살린 페이지의 그 자리에서 본다:
/// 제목을 눌렀는데 그 자리에 "Remove"가 왔으면 누르지 않고 옮겨 간 제목을 찾아 누르지도 않는다(두 복사본 모두), 카드의 빈 곳을 눌렀는데 그 자리에 "Remove"가 왔으면
/// HTML 복사본은 카드에 바로 보내고 이미지 복사본은(무엇을 눌렀는지 글로 모른다) 누르지 않는다.
async fn a_click_inside_a_copy_card_is_not_replayed_on_another_part_that_moved_to_the_point(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        for (lay, x, y) in [("title", 650.0, 425.0), ("corner", 862.0, 482.0)] {
            let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k=lay{lay}&lay={lay}")).await?;
            e.click(&a, x, y).await;
            k1_revived(&e, &a, &url, mark).await?;
            let r = counters(&e, &a).await;
            let log = trace_since(mark);
            let got = json!({ "rc": r["rc"], "rm": r["rm"] });
            let want = if lay == "corner" && matches!(kind, CopyKind::Html) { json!({"rc":1,"rm":0}) } else { json!({"rc":0,"rm":0}) };
            ensure(got == want, format!("{kind:?}/{lay}: {got}; {log}"))?;
            ensure(want["rc"] == 1 || log.contains("what the user clicked is not at that point any more"), format!("{kind:?}/{lay}: no reason logged: {log}"))?;
            out.push(format!("{kind:?}/{lay}: {got}"));
        }
    }
    Ok(format!("clicks inside a copy card went only to what the user pressed: {}", out.join(" / ")))
}

/// HTML 복사본에서 글자 칸의 라벨("Find")을 누르면 브라우저가 그 칸에 눌림을 한 번 더 보내지만, 되살린 페이지에서는 그 칸이 꼭 한 번 눌리고(누를 때마다 제안 목록을
/// 여닫는 칸이 열린 채로 남는다) 이어 친 글은 그 칸에 들어간다.
async fn a_click_on_the_label_of_an_html_copy_field_presses_the_field_once(fx: &Arc<Fixtures>) -> Res {
    let (e, a, url, mark) = copy_as(fx, CopyKind::Html, format!("{PICK}&k=lab")).await?;
    e.click(&a, 620.0, 312.0).await;
    e.press_keys(&a, "ab").await;
    k1_revived(&e, &a, &url, mark).await?;
    let r = counters(&e, &a).await;
    let v = e.eval(&a, "JSON.stringify({ v: document.getElementById('lq').value, f: document.activeElement && document.activeElement.id })").await;
    ensure(r["lq"] == 1 && v == json!("{\"v\":\"ab\",\"f\":\"lq\"}"), format!("field clicks {}, {v}; {}", r["lq"], trace_since(mark)))?;
    Ok(format!("a click on the label of an html copy field pressed the field once: {} click, {v}", r["lq"]))
}

/// 화면에 고정된 도구 단추 "Save"를 복사본에서 눌렀는데 되살린 페이지에서 같은 id·자리의 그 단추가 "Remove from saved"(눌린 상태)가 됐으면 누르지 않고 까닭을 남긴다.
/// 알림 수만 바뀐 단추("Notifications (3)" → "(4)", 같은 요소)는 같은 단추라 누른다(괄호 안의 수만 알림 수로 본다: "Delete 12 items"·"Seat 14"의 숫자는 이름이다).
async fn a_copy_click_on_a_button_whose_name_and_state_changed_is_not_replayed(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k=sv&saved=1")).await?;
        e.click(&a, 460.0, 218.0).await;
        k1_revived(&e, &a, &url, mark).await?;
        let r = counters(&e, &a).await;
        let log = trace_since(mark);
        ensure(r["sv"] == 0 && log.contains("not replayed: name changed"), format!("{kind:?} copy: {r}; {log}"))?;
        out.push(format!("{kind:?}: sv {}", r["sv"]));
        let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k=nt&nt=1")).await?;
        e.click(&a, 700.0, 218.0).await;
        k1_revived(&e, &a, &url, mark).await?;
        let r = counters(&e, &a).await;
        let now = e.eval(&a, "document.getElementById('nt').textContent").await;
        ensure(r["nt"] == 1 && now == json!("Notifications (4)"), format!("{kind:?} copy, counter: {r}, {now}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: nt {}", r["nt"]));
    }
    Ok(format!("a click on a button whose name and pressed state changed was not replayed: {}", out.join(" / ")))
}

/// 이름에 해가 든 단추 둘("Inbox 2025 (3)"·"Inbox 2026 (8)") 가운데 누른 "Inbox 2025 (3)"이 되살린 페이지에서 "Inbox 2025 (4)"가 됐으면 알림 수만 바뀐 같은 단추라 누른다
/// (이름 끝의 해를 수로 보고 빼면 둘이 같아져 같은 종류가 둘이라고 버렸다: 빼는 것은 괄호 안의 수와 배지 요소뿐이다).
async fn a_copy_click_on_a_button_with_a_year_in_its_name_is_replayed_when_only_its_count_changed(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k=ib&ib=1")).await?;
        e.click(&a, 675.0, 638.0).await;
        k1_revived(&e, &a, &url, mark).await?;
        let r = counters(&e, &a).await;
        let now = e.eval(&a, "document.querySelector('.ib').textContent").await;
        ensure(r["ib"] == 1 && now == json!("Inbox 2025 (4)"), format!("{kind:?} copy, counter: {r}, {now}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: ib {}", r["ib"]));
    }
    Ok(format!("a click on a button with a year in its name was replayed after only its count changed: {}", out.join(" / ")))
}

/// 번호가 이름에 든 단추 여럿("Seat (13)"·"Seat (14)"·"Seat (15)") 가운데 복사본에서 누른 "Seat (14)"가 되살린 페이지에서 같은 자리의 "Seat (41)"이 됐으면 알림 수가 아니라 다른 좌석이다:
/// 누르지 않고 까닭을 남긴다(수를 뺀 이름이 페이지에서 하나뿐인 "Notifications (3)"은 누른다: 위의 시험).
async fn a_copy_click_on_one_of_many_numbered_buttons_is_not_replayed_when_its_number_changed(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k=seat&seat=1")).await?;
        e.click(&a, 750.0, 538.0).await;
        k1_revived(&e, &a, &url, mark).await?;
        let r = counters(&e, &a).await;
        let log = trace_since(mark);
        ensure(r["seat"] == 0 && log.contains("not replayed: name changed"), format!("{kind:?} copy: {r}; {log}"))?;
        out.push(format!("{kind:?}: seat {}", r["seat"]));
    }
    Ok(format!("a numbered button among many was not replayed after its number changed: {}", out.join(" / ")))
}

/// 복사본의 목록 상자(`select multiple`)에서 누른 항목이 되살린 페이지에서 골라진다(그 자리의 항목, change 한 번).
/// 항목의 글이 적는 길이(80자)를 넘으면(`long`) 앞 80자가 같은 다른 항목과 가를 수 없어 고르지 않는다(되살리기만 한다).
async fn a_click_on_an_option_of_a_copy_listbox_picks_the_same_option(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        for (what, y, want, n) in [("lb", 251.0, "Charlie", 1), ("long", 268.0, "", 0)] {
            let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k={what}")).await?;
            e.click(&a, 100.0, y).await;
            k1_revived(&e, &a, &url, mark).await?;
            let r = counters(&e, &a).await;
            let got = json!({ "picked": r["picked"], "change": r["change"] });
            ensure(got == json!({"picked":want,"change":n}), format!("{kind:?} copy, {what}: {got}; {}", trace_since(mark)))?;
            out.push(format!("{kind:?}/{what}: {}", r["picked"].as_str().unwrap_or("").chars().take(20).collect::<String>()));
        }
    }
    Ok(format!("the pressed option of a copy listbox was picked: {}", out.join(" / ")))
}

/// 복사본의 목록 상자에서 누른 항목(Charlie)이 되살린 페이지에서는 차례가 바뀌어 상자 밖으로 밀리고 그 줄에 다른 항목(Foxtrot)이 왔다:
/// 그 줄의 항목(Foxtrot)을 고르지 않고, 옮겨 간 Charlie를 찾아 고르지도 않는다(되살리기만 한다). 까닭은 기록에 남는다.
async fn a_click_on_a_copy_listbox_option_picks_nothing_after_the_options_moved(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k=ord&ord=1")).await?;
        e.click(&a, 100.0, 511.0).await;
        k1_revived(&e, &a, &url, mark).await?;
        let r = counters(&e, &a).await;
        let log = trace_since(mark);
        ensure(r["picked2"] == "" && log.contains("what the user clicked is not at that point any more"), format!("{kind:?} copy: picked {}; {log}", r["picked2"]))?;
        out.push(format!("{kind:?}: {:?}", r["picked2"]));
    }
    Ok(format!("no option was picked after the options moved: {}", out.join(" / ")))
}

/// 복사본의 파일 고르기 칸을 누르면 되살린 페이지에서 파일 고르기 창이 꼭 한 번 열린다(`Page.fileChooserOpened`로 센다: 창은 실제로 뜨지 않는다).
async fn a_click_on_a_copy_file_input_opens_the_file_chooser_once(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, format!("{PICK}&k=fi")).await?;
        let s = e.session(&a).await;
        e.cdp.page(&s, "Page.enable", json!({})).await.map_err(err)?;
        e.cdp.page(&s, "Page.setInterceptFileChooserDialog", json!({ "enabled": true })).await.map_err(err)?;
        let mut rx = e.cdp.subscribe();
        e.click(&a, 100.0, 375.0).await;
        k1_revived(&e, &a, &url, mark).await?;
        sleep(1500).await;
        let mut opened = 0;
        while let Ok(ev) = rx.try_recv() {
            opened += (ev.method == "Page.fileChooserOpened" && ev.session.as_deref() == Some(s.as_str())) as u32;
        }
        let _ = e.cdp.page(&s, "Page.setInterceptFileChooserDialog", json!({ "enabled": false })).await;
        ensure(opened == 1, format!("{kind:?} copy: the file chooser opened {opened} time(s); {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: {opened}"));
    }
    Ok(format!("a click on a copy file input opened the chooser once: {}", out.join(" / ")))
}

const ROWS: &str = "slow/copy-rows.html?ms=0&wait=1500";

/// 동결 때 적지 못한 글자("Reply")를 눌렀는데 되살린 페이지에서 줄이 밀려 그 자리에 다른 줄의 같은 글자가 왔으면 누르지 않는다(되살리기만 한다).
/// 이미지 복사본은 그 줄 띠에 함께 보이던 글자로, HTML 복사본은 줄 글자로 가린다. 줄이 그대로면 그 줄의 것을 한 번 누른다.
async fn a_click_on_repeated_text_of_a_copy_presses_only_the_same_row(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, format!("{ROWS}&k=same")).await?;
        e.click(&a, 460.0, 90.0).await;
        let same = k1_revived(&e, &a, &url, mark).await?;
        ensure(same["b"] == 1 && same["a"] == 0 && same["c"] == 0, format!("{kind:?} copy: the Reply of the same row was not pressed once: {same}; {}", trace_since(mark)))?;
        let (e, a, url, mark) = copy_as(fx, kind, format!("{ROWS}&k=shift&shift=1")).await?;
        e.click(&a, 460.0, 90.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        let log = trace_since(mark);
        ensure(r["a"] == 0 && r["b"] == 0 && r["c"] == 0, format!("{kind:?} copy: a Reply of another row was pressed after the rows moved: {r}; {log}"))?;
        ensure(log.contains("not replayed"), format!("{kind:?} copy: no reason for the dropped click: {log}"))?;
        out.push(format!("{kind:?}: same row {same} / moved rows {r}"));
    }
    Ok(format!("a click on text repeated in every row pressed only the same row: {}", out.join(" / ")))
}

/// HTML 복사본은 `data-*` 속성을 지운 문서라 거기서 잰 줄에는 키가 없다: 되살린 페이지의 줄에 키가 있다고 다른 줄로 보지 않는다(줄 글자로 맞춘다).
async fn a_click_in_a_keyed_row_of_an_html_copy_is_matched_by_row_text(fx: &Arc<Fixtures>) -> Res {
    let (e, a, url, mark) = copy_as(fx, CopyKind::Html, format!("{ROWS}&k=key")).await?;
    let kept = e.eval(&a, "document.querySelectorAll('[data-id]').length").await;
    e.click(&a, 460.0, 140.0).await;
    let r = k1_revived(&e, &a, &url, mark).await?;
    ensure(r["c"] == 1 && r["a"] == 0 && r["b"] == 0, format!("the Reply of the keyed row was not pressed once: {r} (rows with data-id in the copy: {kept}); {}", trace_since(mark)))?;
    Ok(format!("a click in a keyed row of the html copy (data-id rows left in the copy: {kept}) pressed the same row: {r}"))
}

/// 그림자 루트 안의 단추가 놓인 줄은 그 주인(사용자 정의 요소)의 줄이다: 되살린 페이지에서 줄이 밀려도 그 줄의 단추를 찾아 한 번 누르고,
/// 그 자리에 온 앞 줄의 같은 단추는 누르지 않는다(줄을 몰랐을 때는 같은 단추가 여럿이라 아무것도 누르지 않았다).
async fn a_click_on_a_shadow_button_of_a_copy_row_does_not_press_another_row(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, format!("{ROWS}&k=sh&shift=1")).await?;
        e.click(&a, 450.0, 290.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        let log = trace_since(mark);
        ensure(r["r1"] == 0 && r["r3"] == 0 && r["r2"] == 1, format!("{kind:?} copy: the Remove of the same row was not pressed once after the rows moved: {r}; {log}"))?;
        let ends: Vec<&str> = log.lines().filter(|l| l.contains("replayed a click") || l.contains("not replayed")).collect();
        ensure(ends.len() == 1, format!("{kind:?} copy: the click did not end in exactly one line: {log}"))?;
        out.push(format!("{kind:?}: {r} ({})", ends[0].split(": ").last().unwrap_or("")));
    }
    Ok(format!("a click on a Remove button inside a shadow-root row did not press another row: {}", out.join(" / ")))
}

const PIN: &str = "slow/copy-pin.html?ms=0&wait=1500";

/// 화면에 고정된 목차(위키백과의 붙는 목차 같은 것) 안의 펼침 단추를 복사본에서 누르면 되살린 페이지에서 그 단추가 한 번 눌린다(이미지 복사본에서는 그 목차가 고정 층의 그림이다).
/// 고정 머리글의 빈 곳을 누르면 그 밑에 상자가 걸쳐 있는 링크를 누르지 않고, 누르지 않은 까닭이 기록에 남는다.
async fn a_click_on_a_pinned_table_of_contents_of_a_copy_is_replayed_and_a_blank_header_is_not(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = copy_as(fx, kind, format!("{PIN}&k=tg")).await?;
        e.click(&a, 40.0, 80.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        let x = e.eval(&a, "document.getElementById('tg').getAttribute('aria-expanded')").await;
        ensure(r["tg"] == 1 && x == json!("true"), format!("{kind:?} copy: the pinned toggle was not pressed once: {r} expanded={x}; {}", trace_since(mark)))?;
        // 숨은 탭에서 보이게 하는 전환이 멈춘 펼침 단추도 동결 때 적은 단추다(글자 모습으로 찾은 것이 아니다)
        ensure(trace_since(mark).contains("replayed a click on a Button control"), format!("{kind:?} copy: the toggle was not a recorded control: {}", trace_since(mark)))?;
        let (e, a, url, mark) = copy_as(fx, kind, format!("{PIN}&k=hd")).await?;
        e.click(&a, 450.0, 40.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        let log = trace_since(mark);
        ensure(r["lk"] == 0 && r["hb"] == 0, format!("{kind:?} copy: a click on the blank header pressed something: {r}; {log}"))?;
        // 그 눌림은 기록에 꼭 한 줄로 끝난다: 머리글 자체를 다시 눌렀거나(HTML 복사본은 누른 것이 머리글이다), 누르지 않은 까닭
        let ends: Vec<&str> = log.lines().filter(|l| l.contains("replayed a click") || l.contains("not replayed")).collect();
        ensure(ends.len() == 1, format!("{kind:?} copy: the header click did not end in exactly one line: {log}"))?;
        out.push(format!("{kind:?}: header -> {}", ends[0].split(": ").last().unwrap_or("")));
    }
    Ok(format!("a click on a pinned table-of-contents toggle was replayed once and a blank header click was not, with a reason: {}", out.join(" / ")))
}

/// I자 커서만 단 글자 상자(글자 칸이 아니다)를 누른 뒤의 스페이스는 복사본을 스크롤한다: 동결 때 적은 글자 칸을 누른 것이 아니다.
async fn space_after_a_click_on_a_text_cursor_box_that_is_no_field_scrolls_the_copy(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, _url, mark) = k1_copy(fx, kind, "k=ro").await?;
        e.click(&a, 160.0, 390.0).await;
        sleep(300).await;
        e.press_keys(&a, " ").await;
        let moved = wait_for(1500, || async { e.scroll_y(&a).await > 0 }).await;
        let y = e.scroll_y(&a).await;
        ensure(moved, format!("{kind:?} copy: Space did not scroll after clicking a text-cursor box (y={y}); {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: y={y}"));
    }
    Ok(format!("Space after clicking a text-cursor box that is not a field scrolled the copy: {}", out.join(" / ")))
}

/// 동결 때 적을 것이 없는 평범한 상자(처리기만 단 글자 상자, 화살표 커서)를 복사본에서 누르면, 되살린 페이지의 같은 자리에 같은 상자가 있으니 그것을 누른다.
async fn a_first_click_on_an_unrecorded_box_of_a_copy_presses_it_when_it_is_still_there(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=t2").await?;
        // 글자 위를 누른다: 이미지 복사본은 그 자리의 글자로 무엇인지 알아본다(글자 밖 빈 곳은 알아볼 수 없어 되살리기만 한다)
        e.click(&a, 440.0, 100.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        ensure(r["t2"] == 1 && r["t1"] == 0, format!("{kind:?} copy: the box was not pressed once: {r}; {}", trace_since(mark)))?;
        out.push(format!("{kind:?}: {r}"));
    }
    Ok(format!("a click on an unrecorded box of the copy pressed the same box on the live page: {}", out.join(" / ")))
}

/// 같은 평범한 상자를 눌렀는데 되살린 페이지에서는 위에 띠가 끼어 그 자리에 다른 상자가 왔다: 아무것도 누르지 않는다(사용자가 본 것과 다른 것을 누르지 않는다).
async fn a_click_on_an_unrecorded_box_whose_place_changed_after_the_revive_presses_nothing(fx: &Arc<Fixtures>) -> Res {
    let mut out = Vec::new();
    for kind in BOTH_KINDS {
        let (e, a, url, mark) = k1_copy(fx, kind, "k=mv&shift=1").await?;
        e.click(&a, 440.0, 100.0).await;
        let r = k1_revived(&e, &a, &url, mark).await?;
        let band = e.eval(&a, "!!document.getElementById('band')").await;
        let t = trace_since(mark);
        ensure(band == json!(true), format!("{kind:?} copy: the revived page did not change its layout: {r}"))?;
        ensure(r["t1"] == 0 && r["t2"] == 0 && t.contains("unrecorded spot not replayed"), format!("{kind:?} copy: something was pressed: {r}; {t}"))?;
        out.push(format!("{kind:?}: {r}"));
    }
    Ok(format!("a click on an unrecorded box whose place now holds another box pressed nothing: {}", out.join(" / ")))
}

/// body에 transform이 있는 사이트의 HTML 복사본에서도 "이 탭 재우지 않기" 단추는 뷰포트의 오른쪽 아래(16px 안쪽)에 있고, 마우스를 올리면 그 자리에서 눌린다.
/// 단추가 body 안에 있으면 body를 기준으로 놓여 긴 문서의 맨 아래로 간다.
async fn the_html_copy_keep_button_stays_in_the_viewport_over_a_transformed_body(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    let (a, _) = html_copy_of(&e, "transformed-body.html?k=tb").await?;
    let chip = "(() => { const k = document.getElementById('__tr_keep'); if (!k) return 'none'; const r = k.getBoundingClientRect(), d = document.documentElement; \
        return { bottom: d.clientHeight - r.bottom, right: d.clientWidth - r.right, x: r.left + r.width / 2, y: r.top + r.height / 2, body: getComputedStyle(document.body).transform }; })()";
    let c = e.eval(&a, chip).await;
    ensure(c["body"].as_str().is_some_and(|t| t != "none"), format!("the copy lost the transform on its body: {c}"))?;
    let near = |v: &Value| v.as_f64().is_some_and(|d| (d - 16.0).abs() <= 2.0);
    ensure(near(&c["bottom"]) && near(&c["right"]), format!("the keep button is not 16px inside the bottom right of the viewport: {c}"))?;
    let (x, y) = (c["x"].as_f64().unwrap_or(0.0), c["y"].as_f64().unwrap_or(0.0));
    let s = e.session(&a).await;
    e.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y })).await.map_err(err)?;
    sleep(400).await;
    let hit = e.eval(&a, &format!("(() => {{ const k = document.getElementById('__tr_keep'), c = getComputedStyle(k); return document.elementFromPoint({x}, {y}) === k && c.pointerEvents === 'auto' && +c.opacity > 0.5; }})()")).await;
    ensure(hit == json!(true), format!("the hovered keep button is not the thing under the pointer: {c}"))?;
    Ok(format!("the keep button sits at the bottom right of the viewport over a transformed body and takes the pointer when hovered: {c}"))
}

/// 복사본이 받아 줄 수 없는 키(글자)를 치면 되살린다. 어느 칸에 들어갈지 모르므로 친 글자는 어디에도 넣지 않고, 초점도 가져가지 않는다.
async fn typing_on_a_copy_revives_without_typing(fx: &Arc<Fixtures>) -> Res {
    let e = product_default_env(fx).await;
    let (id, url, mark) = controls_copy(&e, "k=keyonly", 500).await?;
    sleep(1500).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&id).await), "the copy was left before any key")?;
    e.press_keys(&id, "hello").await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, format!("a key on the copy did not revive; {}", trace_since(mark)))?;
    sleep(1200).await;
    let v = e.eval(&id, "JSON.stringify({q:document.getElementById('q').value,q2:document.getElementById('q2').value,focus:document.activeElement&&document.activeElement.tagName})").await;
    ensure(v == json!("{\"q\":\"\",\"q2\":\"\",\"focus\":\"BODY\"}"), format!("typed text or a focus came from nowhere: {v}"))?;
    ensure(counters(&e, &id).await.as_object().is_some_and(|o| o.values().all(|x| x.as_i64().is_none_or(|n| n == 0))), format!("something was pressed: {}", counters(&e, &id).await))?;
    Ok(format!("typing \"hello\" on the copy revived the page and typed nothing ({v})"))
}

/// 복사본의 끝에서 안쪽 스크롤 칸(채팅 목록) 위로 휠을 밀어 되살렸다면, 되살린 페이지에서 그 칸이 그 휠이 민 만큼 스크롤된다(복사본에는 그 칸이 스크롤되지 않고, 휠만 버려졌다).
async fn a_wheel_over_an_inner_pane_at_the_copy_end_scrolls_the_pane_after_the_revive(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = product_default_env(fx).await;
    let a = e.open("pane-end.html").await;
    e.eval(&a, "scrollTo(0, 1e7)").await;
    sleep(400).await;
    // 문서 끝까지 내렸을 때 칸이 뷰포트의 어디에 있는가
    let at = e.eval(&a, "(() => { const r = document.getElementById('pane').getBoundingClientRect(); return { x: r.left + 100, y: r.top + 100 }; })()").await;
    let (px, py) = (at["x"].as_f64().unwrap_or(0.0), at["y"].as_f64().unwrap_or(0.0));
    ensure(py > 0.0 && py < 700.0, format!("the pane is not inside the viewport at the page end: {at}"))?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let shown = "document.visibilityState==='visible'&&document.images.length>0&&[...document.images].every(i=>i.complete&&i.naturalWidth>0)";
    ensure(wait_for(8000, || async { e.eval(&a, shown).await == json!(true) }).await, "the copy did not show")?;
    let origin = e.eval(&a, "performance.timeOrigin").await;
    let at_end = "scrollY + innerHeight >= document.documentElement.scrollHeight - 2";
    ensure(wait_for(5000, || async { e.eval(&a, at_end).await == json!(true) }).await, "the copy is not at its end")?;
    sleep(1500).await;
    stays_a_copy(&e, &a, &origin, "before the wheel").await?;
    // 칸 위에서 휠을 민다: 복사본의 끝이라 더 내려갈 곳이 없어 되살아난다
    e.wheel_at(&a, px, py, 150.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, "pane-end.html").await }).await, format!("the wheel at the copy end did not revive; {}", trace_since(mark)))?;
    let moved = wait_for(10_000, || async { e.eval(&a, "document.getElementById('pane').scrollTop").await.as_f64().unwrap_or(0.0) >= 100.0 }).await;
    let top = e.eval(&a, "document.getElementById('pane').scrollTop").await;
    ensure(moved, format!("the pane did not scroll after the revive (scrollTop {top}); {}", trace_since(mark)))?;
    Ok(format!("a wheel of 150 px over the pane at the copy end revived the page and scrolled the pane to {top}"))
}

/// 관리자 화면 시험의 사이드바 메뉴(`admin.html`의 변형에 따라 id가 없을 수 있다).
const SIDE: &str = "(document.getElementById('side') || document.querySelector('.side'))";

/// 이미지 복사본만 쓰는(HTML 복사본을 끈) 제품 기본 환경. `tweak`로 설정을 더 바꾼다.
async fn image_copy_env(fx: &Arc<Fixtures>, tweak: impl FnOnce(&mut Settings)) -> Env {
    let dwell = Settings::default().dwell_revive_ms;
    Env::new(fx, |s| {
        s.dwell_revive_ms = dwell;
        s.live_recent = 0;
        s.hybrid_copy = false;
        tweak(s);
    })
    .await
}

/// 관리자 화면(`page`: `admin.html?…` 변형)을 메뉴 300·페이지 1500에서 얼려 이미지 복사본이 보이게 한다.
/// 사이드바 메뉴가 더 스크롤할 수 있는 칸으로 표시됐는지 확인한다. 반환: (탭, 이 시험이 시작할 때의 로그 길이, 복사본 문서의 `timeOrigin`).
async fn admin_copy(e: &Env, page: &str) -> Result<(String, usize, Value), String> {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let a = e.open(page).await;
    ensure(wait_for(8000, || async { e.eval(&a, &format!("!!{SIDE} && {SIDE}.scrollHeight > 3000 && document.readyState === 'complete'")).await == json!(true) }).await, "the admin page did not load")?;
    sleep(300).await;
    e.eval(&a, &format!("{SIDE}.scrollTop = 300; scrollTo(0, 1500)")).await;
    sleep(400).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let shown = "document.visibilityState==='visible'&&document.images.length>0&&[...document.images].every(i=>i.complete&&i.naturalWidth>0)";
    ensure(wait_for(8000, || async { e.eval(&a, shown).await == json!(true) }).await, "the copy did not show")?;
    let panes = e.eval(&a, "[...document.querySelectorAll('#p i.pn')].map(p => p.dataset.u + p.dataset.d).join()").await;
    ensure(panes.as_str().is_some_and(|p| p.contains("11")), format!("the copy marks no scrollable sidebar menu: {panes}"))?;
    let origin = e.eval(&a, "performance.timeOrigin").await;
    Ok((a, mark, origin))
}

/// 되살린 관리자 화면의 메뉴가 `want`(±2)가 될 때까지 기다린다. 아니면 그때 자리와 로그로 실패.
async fn side_reaches(e: &Env, a: &str, want: f64, mark: usize, what: &str) -> Result<f64, String> {
    let side = format!("{SIDE} ? {SIDE}.scrollTop : -1");
    let moved = wait_for(10_000, || async { (e.eval(a, &side).await.as_f64().unwrap_or(0.0) - want).abs() <= 2.0 }).await;
    let top = e.eval(a, &side).await.as_f64().unwrap_or(-1.0);
    ensure(moved, format!("{what}: the sidebar menu is at {top} after the revive, not {want}; {}", trace_since(mark)))?;
    Ok(top)
}

/// 관리자 화면(고정 사이드바의 안쪽 스크롤 메뉴, 넓은 표)의 이미지 복사본: 표 위의 휠은 복사본이 스스로 스크롤하고(되살리지 않는다),
/// 사이드바 메뉴 위의 휠은 복사본을 스크롤하지 않고 되살리며 되살린 페이지의 메뉴가 동결 때의 자리(300)에서 그 휠만큼 더 내려간다. 페이지는 복사본의 자리 그대로다.
/// 표 위에는 높이 60px인 상자에 잘린 700px 스크롤 상자가 걸쳐 있다(`clip`): 보이는 부분만 칸 자리가 되므로 그 아래의 휠을 가로채지 않는다.
async fn a_wheel_over_a_sidebar_menu_on_the_image_copy_revives_and_scrolls_that_menu(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "admin.html?clip=1";
    let (a, mark, origin) = admin_copy(&e, page).await?;
    let n = e.eval(&a, "document.querySelectorAll('#p i.pn').length").await;
    ensure(n == json!(1), format!("the clipped scroll box left a pane marker on the copy ({n} markers)"))?;
    sleep(1500).await;
    let y0 = e.scroll_y(&a).await;
    // 표 위의 휠(잘린 스크롤 상자가 걸친 자리): 복사본이 스크롤한다
    e.wheel_at(&a, 800.0, 400.0, 1000.0).await;
    ensure(wait_for(3000, || async { e.scroll_y(&a).await >= y0 + 990 }).await, format!("a wheel over the table did not scroll the copy (y {} from {y0})", e.scroll_y(&a).await))?;
    sleep(1200).await;
    stays_a_copy(&e, &a, &origin, "after a wheel over the table").await.map_err(|m| format!("{m}; {}", trace_since(mark)))?;
    let y1 = e.scroll_y(&a).await;
    // 사이드바 메뉴 위의 휠: 되살린다. 두 번에 나눠 굴린다(둘째는 되살리기를 준비하는 동안 온다: 앞의 것에 더해진다)
    e.wheel_at(&a, 130.0, 400.0, 120.0).await;
    sleep(30).await;
    e.wheel_at(&a, 130.0, 400.0, 80.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    let top = side_reaches(&e, &a, 500.0, mark, "300 + 200").await?;
    let y2 = e.scroll_y(&a).await;
    ensure((y2 - y1).abs() <= 4, format!("the page moved with the wheel over the menu: the copy was at {y1}, the revived page at {y2}"))?;
    Ok(format!("a wheel over the table (and a clipped scroll box) scrolled the copy ({y0} -> {y1}); a wheel of 200 over the menu revived the page at {y2} with the menu at {top}"))
}

/// 덮개가 걷혔고 문서를 다 불러왔다.
async fn uncovered(e: &Env, id: &str) -> bool {
    e.eval(id, "document.readyState==='complete'&&!document.querySelector('[style*=\"2147483647\"]')").await == json!(true)
}

/// 메뉴 위의 휠로 되살리는 동안(본문 끝이 늦게 와 덮개가 떠 있다) 덮개 위에서 한 입력은 저마다 제자리로 간다:
/// 덮개에서 메뉴가 그려진 자리 위의 휠만 메뉴에 더하고, 표 위의 휠과 PageDown은 예전처럼 페이지 스크롤이다.
async fn a_wheel_over_a_menu_then_other_scrolls_on_the_cover_go_where_they_were_made(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "slow/admin.html?ms=2500&k=route";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(10_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    ensure(e.eval(&a, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up while the page is still loading")?;
    e.wheel_at(&a, 800.0, 400.0, 300.0).await;
    e.wheel_at(&a, 130.0, 400.0, 100.0).await;
    e.press_named_key(&a, "PageDown", 34).await;
    ensure(wait_for(15_000, || async { uncovered(&e, &a).await }).await, format!("the cover never came down; {}", trace_since(mark)))?;
    let top = side_reaches(&e, &a, 600.0, mark, "300 + 200 on the copy + 100 on the cover").await?;
    let y = e.scroll_y(&a).await;
    // 덮개의 PageDown은 뷰포트 높이의 0.875배다
    let page_down = (e.eval(&a, "innerHeight").await.as_f64().unwrap_or(0.0) * 0.875).round() as i64;
    let want = 1500 + 300 + page_down;
    ensure((y - want).abs() <= 3, format!("the page is at {y}, not 1500 + 300 (wheel over the table) + {page_down} (PageDown); {}", trace_since(mark)))?;
    Ok(format!("on the cover a wheel over the table and PageDown scrolled the page to {y}; the wheel over the menu reached the menu ({top})"))
}

/// 메뉴 위의 큰 휠(600)로 되살리는 동안 덮개 위에서 메뉴 단추 하나를 눌렀다: 덮개는 메뉴가 동결 때의 자리(300)에 있는 화면이므로
/// 그 화면에서 그 자리에 있던 단추("menu 24", (300 + 400) / 29)가 눌리고, 그 뒤에 메뉴가 휠만큼 내려간다(900).
/// 휠을 먼저 굴리면 그 단추가 600px 밀려 "멀리 갔다"며 눌림을 버렸다.
async fn a_wheel_over_a_menu_then_a_click_on_the_cover_presses_what_was_seen(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "slow/admin.html?ms=2500&btn=1";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 600.0).await;
    ensure(wait_for(10_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    ensure(e.eval(&a, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up while the page is still loading")?;
    e.click(&a, 130.0, 400.0).await;
    ensure(wait_for(15_000, || async { uncovered(&e, &a).await }).await, format!("the cover never came down; {}", trace_since(mark)))?;
    // 되풀이한 눌림은 그 단추를 가운데로 옮기지만(`PREPARE_CLICK`) 메뉴는 사용자가 본 자리(300)에서 굴린 만큼으로 간다
    let top = side_reaches(&e, &a, 900.0, mark, "300 + 600 after the click").await?;
    sleep(500).await;
    let clicked = e.eval(&a, "JSON.stringify(window.clicked || [])").await;
    ensure(clicked == json!("[\"menu 24\"]"), format!("pressed {clicked} on the revived page, not the button the cover showed (menu 24); {}", trace_since(mark)))?;
    Ok(format!("the click on the cover pressed {clicked}, then the menu went to {top}"))
}

/// 메뉴 위의 휠(600)로 되살리는 동안 덮개 위에서 메뉴 단추를 눌렀고, 덮개 아래에서 그 눌림을 되풀이하는 사이(누른 단추의 처리기가 페이지를 1초 붙잡는다)
/// 사용자가 메뉴를 위로 굴렸다(-100). 덮개는 그 눌림이 이 탭을 옮기는지 볼 때까지 떠 있어 그 휠은 덮개가 받는다: 버리지도 덮어쓰지도 않고
/// 메뉴의 휠에 더한다(동결 때의 자리 300 + 600 - 100 = 800).
async fn a_wheel_the_user_makes_while_a_click_is_replayed_under_the_cover_is_kept(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "slow/admin.html?ms=2500&btn=1&busy=1000";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 600.0).await;
    ensure(wait_for(10_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    ensure(e.eval(&a, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up while the page is still loading")?;
    e.click(&a, 130.0, 400.0).await;
    // 되풀이한 눌림이 처리되는 대로(처리기가 끝나야 이 평가가 돌아온다) 사용자가 메뉴를 위로 굴린다(덮개는 아직 떠 있다)
    ensure(
        wait_for(15_000, || async { e.eval(&a, "JSON.stringify(window.clicked || [])").await == json!("[\"menu 24\"]") }).await,
        format!("the click on the cover was not replayed; {}", trace_since(mark)),
    )?;
    let covered = e.eval(&a, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true);
    e.wheel_at(&a, 130.0, 400.0, -100.0).await;
    let top = side_reaches(&e, &a, 800.0, mark, "300 + 600 - 100 made while the click was replayed").await?;
    Ok(format!("the user's wheel while the click was replayed (cover still up: {covered}) moved the menu to {top}"))
}

/// 새 글이 아래에 붙는 대화 목록(flex column-reverse: 맨 아래가 0이고 위로 올라가면 음수)을 -300까지 올려 둔 채 얼렸다:
/// 복사본에서 그 목록 위로 휠을 올리면(-200) 되살리고, 되살린 페이지의 목록이 -500으로 간다(0으로 잘리지 않는다).
async fn a_wheel_over_a_reversed_chat_pane_moves_it_from_its_negative_offset(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let a = e.open("chat.html").await;
    let chat = "document.getElementById('chat').scrollTop";
    e.eval(&a, &format!("{chat} = -300")).await;
    sleep(400).await;
    ensure(e.eval(&a, chat).await.as_f64().is_some_and(|v| (v + 300.0).abs() <= 1.0), format!("the chat pane did not go to -300: {}", e.eval(&a, chat).await))?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let shown = "document.visibilityState==='visible'&&document.images.length>0&&[...document.images].every(i=>i.complete&&i.naturalWidth>0)";
    ensure(wait_for(8000, || async { e.eval(&a, shown).await == json!(true) }).await, "the copy did not show")?;
    let marks = e.eval(&a, "[...document.querySelectorAll('#p i.pn')].map(p => p.dataset.u + p.dataset.d).join()").await;
    ensure(marks == json!("11"), format!("the copy does not mark the chat pane as scrollable both ways: {marks}"))?;
    sleep(1500).await;
    e.wheel_at(&a, 150.0, 400.0, -200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, "chat.html").await }).await, format!("a wheel up over the chat pane did not revive; {}", trace_since(mark)))?;
    let moved = wait_for(10_000, || async { e.eval(&a, chat).await.as_f64().is_some_and(|v| (v + 500.0).abs() <= 2.0) }).await;
    let top = e.eval(&a, chat).await;
    ensure(moved, format!("the chat pane is at {top} after the revive, not -300 - 200; {}", trace_since(mark)))?;
    Ok(format!("a wheel of -200 over the chat pane (frozen at -300) revived the page with the pane at {top}"))
}

/// 복사본에서 글자를 쳐 되살리기 시작한 뒤(덮개는 안쪽 칸 없이 걸렸다), 원래 주소가 답하기 전 아직 복사본이 보일 때 메뉴 위로 휠을 굴리고(200),
/// 덮개가 올라온 뒤 같은 자리에서 또 굴렸다(100): 한 동작이 메뉴와 페이지로 갈리지 않고, 덮개 위의 휠처럼 모두 페이지 스크롤이 된다(1500 + 300). 메뉴는 동결 때의 자리(300)다.
async fn a_wheel_over_a_menu_after_a_revive_started_otherwise_is_one_page_scroll(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "slow/admin.html?ms=2500&wait=2000&k=split";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.press_keys(&a, "a").await;
    // 덮개 스크립트를 걸었고 원래 주소는 아직 답하지 않았다
    sleep(800).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), "the copy was left before the server answered")?;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("the key on the copy did not revive; {}", trace_since(mark)))?;
    ensure(e.eval(&a, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up while the page is still loading")?;
    e.wheel_at(&a, 130.0, 400.0, 100.0).await;
    ensure(wait_for(15_000, || async { uncovered(&e, &a).await }).await, format!("the cover never came down; {}", trace_since(mark)))?;
    sleep(1000).await;
    let (y, top) = (e.scroll_y(&a).await, e.eval(&a, &format!("{SIDE}.scrollTop")).await.as_f64().unwrap_or(-1.0));
    ensure((y - 1800).abs() <= 3 && (top - 300.0).abs() <= 2.0, format!("the page is at {y} and the menu at {top}, not 1800 and 300: the gesture was split; {}", trace_since(mark)))?;
    Ok(format!("both wheels scrolled the page to {y}; the menu stayed at {top}"))
}

/// 되살린 페이지가 메뉴를 스스로 다루는 경우에도 메뉴는 동결 때의 자리(300) + 휠(200) = 500으로 간다:
/// 불러오기를 마치면 사이트가 메뉴를 "지금 항목"(1000)으로 옮기는 페이지(`active`), 문서를 다 불러오고 0.8초 뒤에야 메뉴를 그리는 페이지(`late`, 덮개를 두고 기다린다).
async fn a_wheel_over_a_menu_the_site_moves_or_draws_late_lands_at_the_saved_place_plus_the_wheel(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    for page in ["admin.html?active=1", "admin.html?late=800"] {
        let e = image_copy_env(fx, |_| {}).await;
        let (a, mark, _) = admin_copy(&e, page).await?;
        sleep(1500).await;
        e.wheel_at(&a, 130.0, 400.0, 200.0).await;
        ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("{page}: a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
        let top = side_reaches(&e, &a, 500.0, mark, page).await?;
        sleep(1000).await;
        let still = e.eval(&a, &format!("{SIDE}.scrollTop")).await.as_f64().unwrap_or(-1.0);
        ensure((still - 500.0).abs() <= 2.0, format!("{page}: the menu moved on to {still} after reaching 500; {}", trace_since(mark)))?;
        notes.push(format!("{page}: menu at {top}"));
    }
    Ok(notes.join("; "))
}

/// 되살린 메뉴의 뒷부분이 문서를 다 불러온 뒤에야 붙는 페이지(`more`: 그 전에는 360까지만 내릴 수 있다): 덮개는 메뉴가 휠이 간 자리(300 + 200)까지 갈 수 있게 될 때까지
/// (정해진 시간 안에서) 기다렸다 걷히고, 메뉴는 360에 잘리지 않고 500에 선다.
async fn a_wheel_over_a_menu_whose_tail_arrives_late_still_lands_at_the_saved_place_plus_the_wheel(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "admin.html?more=1200";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    ensure(wait_for(15_000, || async { uncovered(&e, &a).await }).await, format!("the cover never came down; {}", trace_since(mark)))?;
    sleep(1500).await;
    let top = e.eval(&a, &format!("{SIDE}.scrollTop")).await.as_f64().unwrap_or(-1.0);
    ensure((top - 500.0).abs() <= 2.0, format!("the menu is at {top}, not 300 + 200 (its tail came after the load); {}", trace_since(mark)))?;
    Ok(format!("the menu whose tail came 1.2 s after the load is at {top}"))
}

/// 되살림 덮개를 끈 설정에서도 메뉴 위의 휠은 되살리고, 되살린 페이지의 메뉴를 동결 때의 자리 + 그 휠로 맞춘다.
/// (덮개가 없으면 되살린 페이지가 바로 보여 그 뒤의 휠은 페이지가 직접 받는다: 그때는 사용자와 다투지 않고 손을 뗀다. 그래서 휠은 한 번만 굴린다)
async fn a_wheel_over_a_menu_without_the_cover_still_moves_the_menu(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |s| s.revive_cover = false).await;
    let page = "admin.html?k=nocover";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    let top = side_reaches(&e, &a, 500.0, mark, "300 + 200 without a cover").await?;
    Ok(format!("without the cover the menu went to {top}"))
}

/// 덮개를 끈 설정에서, 본문 끝이 1.5초 늦게 와 문서를 다 불러오기 전에 메뉴가 휠이 간 자리(500)에 닿았는데 사이트가 불러오기를 마치며 메뉴를 "지금 항목"(1000)으로 옮긴다(`active`):
/// 위치 지키기는 문서를 다 불러올 때까지 그 자리를 지켜, 메뉴는 500에 선다.
async fn a_wheel_over_a_menu_without_the_cover_holds_the_menu_until_the_page_has_loaded(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |s| s.revive_cover = false).await;
    let page = "slow/admin.html?ms=1500&active=1&k=nocover";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    ensure(wait_for(10_000, || async { e.eval(&a, "document.readyState").await == json!("complete") }).await, "the revived page did not finish loading")?;
    sleep(1500).await;
    let top = e.eval(&a, &format!("{SIDE}.scrollTop")).await.as_f64().unwrap_or(-1.0);
    ensure((top - 500.0).abs() <= 2.0, format!("the menu is at {top} after the page loaded, not 300 + 200; {}", trace_since(mark)))?;
    Ok(format!("without the cover the menu stayed at {top} through the site's own move on load"))
}

/// 화면의 1/4보다 넓은 메뉴(되살릴 때 맞추는 "안쪽 스크롤 요소" `inner`이기도 하다): 휠로 옮긴 자리(300 + 200)가 마지막이다.
/// 위치 지키기가 덮개를 걷은 뒤에도 잠시(1.5초) 이어지는데, 그동안 그 칸을 동결 때의 자리(300)로 되돌리지 않는다.
async fn a_wheel_over_a_wide_menu_pane_stays_where_the_wheel_left_it(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "admin.html?wide=1";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the wide menu did not revive; {}", trace_since(mark)))?;
    side_reaches(&e, &a, 500.0, mark, "300 + 200").await?;
    sleep(2500).await;
    let top = e.eval(&a, &format!("{SIDE}.scrollTop")).await.as_f64().unwrap_or(-1.0);
    ensure((top - 500.0).abs() <= 2.0, format!("the wide menu went back to {top} after the wheel moved it to 500; {}", trace_since(mark)))?;
    Ok(format!("the wide menu stayed at {top} 2.5 s after the wheel moved it"))
}

/// 메뉴에 id가 없어 구조 경로(`div:nth-of-type(1)`)로 적힌 칸: 되살린 페이지에서는 그 앞에 다른 스크롤 상자가 끼어 같은 경로가 그 상자를 가리킨다(`decoy`).
/// 표지(태그·앞 글자 해시·크기)가 맞지 않는 그 상자는 건드리지 않고, 표지가 맞는 메뉴(문서에 하나뿐)를 찾아 동결 때의 자리 + 휠로 맞춘다.
async fn a_wheel_over_a_pane_whose_path_points_elsewhere_after_the_revive_moves_only_that_pane(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "admin.html?noid=1&decoy=1";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    ensure(wait_for(5000, || async { e.eval(&a, "!!document.querySelector('.decoy')").await == json!(true) }).await, "the revived page has no box in front of the menu")?;
    let top = side_reaches(&e, &a, 500.0, mark, "the menu found by its fingerprint").await?;
    sleep(800).await;
    let decoy = e.eval(&a, "document.querySelector('.decoy').scrollTop").await;
    ensure(decoy == json!(0), format!("the box the old path now points to was scrolled to {decoy}; {}", trace_since(mark)))?;
    Ok(format!("the old path pointed at another scroll box (left at {decoy}); the menu was found by its fingerprint and is at {top}"))
}

/// 메뉴에 id가 없어 구조 경로로 적힌 칸: 되살린 페이지에서는 그 앞에 메뉴와 똑같은 패널(같은 글자·같은 크기)이 끼어 같은 경로가 그 패널을 가리킨다(`twin`).
/// 표지가 맞는 요소가 둘이라 어느 것이 그 칸인지 알 수 없다: 어느 쪽도 옮기지 않는다(엉뚱한 패널을 굴리지 않는다).
async fn a_wheel_over_a_pane_whose_path_now_finds_a_twin_moves_neither(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "admin.html?noid=1&twin=1";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    ensure(wait_for(15_000, || async { uncovered(&e, &a).await }).await, format!("the cover never came down; {}", trace_since(mark)))?;
    ensure(e.eval(&a, "document.querySelectorAll('.side').length === 2 && document.querySelector('.side').classList.contains('twin')").await == json!(true), "the revived page has no twin panel in front of the menu")?;
    sleep(1500).await;
    let tops = e.eval(&a, "[...document.querySelectorAll('.side')].map(s => s.scrollTop).join()").await;
    ensure(tops == json!("0,0"), format!("the twin panel and the menu are at {tops} (twin, menu): one of two look-alikes was moved; {}", trace_since(mark)))?;
    Ok(format!("with a look-alike panel in front of the menu neither was moved ({tops})"))
}

/// 화면의 1/4보다 넓은 메뉴(`inner`로도 적힌다)에 id가 없고, 되살린 페이지에서는 그 앞에 다른 스크롤 상자가 끼어 같은 구조 경로가 그 상자를 가리킨다(`decoy`).
/// 휠이 아닌 다시 불러오기로 되살려도 그 상자를 동결 때 메뉴의 자리(300)로 굴리지 않고, 표지가 맞는 메뉴를 300으로 돌려 놓는다.
async fn reviving_a_wide_pane_whose_path_points_elsewhere_restores_only_that_pane(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "admin.html?wide=1&noid=1&decoy=1";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1000).await;
    e.ctl.user_revive(&a).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("the reload command did not revive; {}", trace_since(mark)))?;
    ensure(wait_for(5000, || async { e.eval(&a, "!!document.querySelector('.decoy')").await == json!(true) }).await, "the revived page has no box in front of the menu")?;
    let top = side_reaches(&e, &a, 300.0, mark, "the wide menu found by its fingerprint").await?;
    sleep(1000).await;
    let decoy = e.eval(&a, "document.querySelector('.decoy').scrollTop").await;
    ensure(decoy == json!(0), format!("the box the old path now points to was scrolled to {decoy}; {}", trace_since(mark)))?;
    Ok(format!("the old path pointed at another scroll box (left at {decoy}); the wide menu was found by its fingerprint and is at {top}"))
}

/// 메뉴 위의 휠로 되살렸는데 원래 주소가 204(내용 없음)로 답해 이동이 일어나지 않았다(탭은 복사본에 그대로다): 그 뒤 메뉴 위의 휠은 버려지지 않고 다시 되살려 본다.
/// 덮개를 쓰는 설정과 끈 설정 모두.
async fn a_wheel_over_a_menu_tries_again_after_a_revive_that_went_nowhere(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    for cover in [true, false] {
        let e = image_copy_env(fx, |s| {
            s.revive_cover = cover;
            // 데우기가 원래 주소를 따로 불러 요청 수를 흐리지 않게
            s.prewarm_after_ms = 0;
        })
        .await;
        let page = format!("once/admin.html?k=nowhere-{cover}");
        let (a, mark, _) = admin_copy(&e, &page).await?;
        let n0 = support::hits("once/admin.html");
        sleep(1500).await;
        e.wheel_at(&a, 130.0, 400.0, 200.0).await;
        ensure(wait_for(10_000, || async { support::hits("once/admin.html") > n0 }).await, format!("cover {cover}: a wheel over the menu did not try to revive; {}", trace_since(mark)))?;
        sleep(2000).await;
        ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), format!("cover {cover}: the tab left the copy on a 204"))?;
        let n1 = support::hits("once/admin.html");
        e.wheel_at(&a, 130.0, 400.0, 100.0).await;
        ensure(
            wait_for(10_000, || async { support::hits("once/admin.html") > n1 }).await,
            format!("cover {cover}: a wheel over the menu after a revive that went nowhere did not try again; {}", trace_since(mark)),
        )?;
        notes.push(format!("cover {cover}: tried again ({} requests)", support::hits("once/admin.html") - n0));
    }
    Ok(notes.join("; "))
}

/// 고유한 id(`#side`)로 적힌 메뉴의 첫 글자가 되살린 페이지에서 달라졌다(맨 위에 새 항목이 붙었다, `newmsg`): 글자 해시는 맞지 않지만 id·크기·종류가 같으니
/// 같은 칸이다. 메뉴는 동결 때의 자리 + 휠(500)로 간다.
async fn a_wheel_over_a_menu_with_an_id_whose_first_text_changed_still_moves_that_menu(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let page = "admin.html?newmsg=1";
    let (a, mark, _) = admin_copy(&e, page).await?;
    sleep(1500).await;
    e.wheel_at(&a, 130.0, 400.0, 200.0).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, page).await }).await, format!("a wheel over the sidebar menu did not revive; {}", trace_since(mark)))?;
    ensure(wait_for(5000, || async { e.eval(&a, "document.getElementById('side').firstChild.textContent").await == json!("new message") }).await, "the revived menu has no new first item")?;
    let top = side_reaches(&e, &a, 500.0, mark, "the menu found by its id").await?;
    Ok(format!("the menu whose first text changed was found by its id and is at {top}"))
}

/// 복사본에서 붙여넣기·잘라내기·실행 취소·다시 실행·지우기 단축키를 누르면 되살린다(복사본은 그 입력을 받아 줄 수 없다). 그 키는 되풀이해 주지 않아 어느 칸에도 아무것도 일어나지 않는다.
/// 복사(⌘C)·전체 선택·찾기는 복사본이 받아 주므로 되살리지 않는다(`viewing_a_frozen_tab_does_not_revive`).
async fn edit_shortcuts_on_a_copy_revive_the_page(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // (이름, key, code, 가상 키 코드, 수정 키 비트: Ctrl=2 Meta=4 Shift=8)
    let combos: [(&str, &str, &str, u32, u32); 4] = [
        ("Cmd+V", "v", "KeyV", 86, 4),
        ("Shift+Cmd+Z", "Z", "KeyZ", 90, 12),
        ("Cmd+Backspace", "Backspace", "Backspace", 8, 4),
        ("Delete", "Delete", "Delete", 46, 0),
    ];
    for (name, key, code, vk, mods) in combos {
        let e = product_default_env(fx).await;
        let (id, url, mark) = controls_copy(&e, &format!("k=edit-{vk}-{mods}"), 500).await?;
        sleep(1200).await;
        ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&id).await), format!("{name}: the copy was left before any key"))?;
        let s = e.session(&id).await;
        for kind in ["rawKeyDown", "keyUp"] {
            e.cdp.page(&s, "Input.dispatchKeyEvent", json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": mods })).await.map_err(err)?;
        }
        ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, format!("{name} on the copy did not revive; {}", trace_since(mark)))?;
        sleep(800).await;
        let v = e.eval(&id, "JSON.stringify({q:document.getElementById('q').value,q2:document.getElementById('q2').value,focus:document.activeElement&&document.activeElement.tagName})").await;
        ensure(v == json!("{\"q\":\"\",\"q2\":\"\",\"focus\":\"BODY\"}"), format!("{name}: a value or a focus came from nowhere: {v}"))?;
        ensure(counters(&e, &id).await.as_object().is_some_and(|o| o.values().all(|x| x.as_i64().is_none_or(|n| n == 0))), format!("{name}: something was pressed: {}", counters(&e, &id).await))?;
        notes.push(format!("{name} revived the page and changed nothing"));
    }
    Ok(notes.join("; "))
}

/// 복사본에서 칸 없이 친 키(`/`, `x`)를 되살린 뒤 누를 때, 앞의 `/`가 사이트 단축키로 초점을 비밀번호 칸에 옮겼으면 그 뒤의 `x`는 누르지 않는다.
async fn replayed_shortcut_keys_stop_when_a_key_moved_the_focus_into_a_field(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (id, url, mark) = controls_copy(&e, "k=slashpw&slashpw=1", 500).await?;
    sleep(1200).await;
    e.press_keys(&id, "/x").await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, format!("never revived; {}", trace_since(mark)))?;
    sleep(1500).await;
    let v = e.eval(&id, "JSON.stringify({pw:document.getElementById('pw').value,focus:document.activeElement.id})").await;
    ensure(v == json!("{\"pw\":\"\",\"focus\":\"pw\"}"), format!("a key was typed after the focus moved into a field: {v}; {}", trace_since(mark)))?;
    Ok(format!("the shortcut moved the focus to the password field and the next key was not typed: {v}"))
}

/// 메모리: 무거운 동결 탭 3개를 차례로 열어 5초 보고 난 뒤의 렌더러 메모리. 제품 기본(보기만: 렌더러는 복사본 화면뿐)과 옛 동작(보자마자 되살림: 진짜 페이지의 렌더러)을 견준다.
async fn viewed_frozen_tabs_stay_light(fx: &Arc<Fixtures>) -> Res {
    async fn after_viewing(fx: &Arc<Fixtures>, dwell: u64) -> Result<(u64, usize, usize), String> {
        let e = Env::new(fx, |s| {
            s.dwell_revive_ms = dwell;
            s.live_recent = 0;
        })
        .await;
        let mut ids = Vec::new();
        for i in 0..3 {
            let id = e.open(&format!("heavy/{i}")).await;
            e.eval(&id, "scrollTo(0, 1500)").await;
            ids.push(id);
        }
        sleep(1500).await;
        e.open("blank.html").await;
        for id in &ids {
            frozen_info(&e.ctl.freeze_now(id).await)?;
        }
        // 차례로 열어 본다
        for id in &ids {
            e.ctl.activate(id).await.map_err(err)?;
            sleep(800).await;
        }
        sleep(5000).await;
        let live = e.ctl.list_tabs().iter().filter(|t| ids.contains(&t.id) && !t.frozen).count();
        let r = support::renderer_mbs(e.chrome.pid);
        Ok((r.values().sum(), r.len(), live))
    }
    let (looked, looked_n, looked_live) = after_viewing(fx, Settings::default().dwell_revive_ms).await?;
    let (dwelled, dwelled_n, dwelled_live) = after_viewing(fx, 150).await?;
    ensure(looked_live == 0, format!("{looked_live} of 3 viewed tabs were revived by just looking"))?;
    ensure(dwelled_live == 3, format!("the old behavior (dwell 150 ms) revived {dwelled_live} of 3"))?;
    // 가벼운 시험 페이지에 헤드리스 크롬(숨은 복사본의 렌더러를 버리지 않는다)이라 차이는 작다. 보기만 한 쪽이 더 무거워지지 않았는지만 본다.
    // 같은 설정의 반복 측정이 1111~1192 MB로 흔들리고 렌더러 수도 11~13으로 달라진다(예비 렌더러가 뜨는 때에 따라). 흔들림 안(15%)은 무게 차이로 보지 않는다.
    // 되살림 여부는 위의 살아난 탭 수(0과 3)가 정확하게 가린다. 실제 되살림이 생기면 여기서 수백 MB가 더해진다.
    ensure(looked <= dwelled + dwelled / 7,format!("viewing only: {looked} MB in {looked_n} renderers, dwell revive: {dwelled} MB in {dwelled_n}"))?;
    Ok(format!("3 heavy tabs viewed for 5 s: product default {looked} MB in {looked_n} renderers (0 revived); old dwell revive {dwelled} MB in {dwelled_n} renderers (3 revived)"))
}

/// 앱이 오래 뒤에 있으면 화면이 그대로인 보던 탭을 동결한다. 숨은 탭은 평소 기준을 따르고, 계속 바뀌는 보던 탭은 그대로 둔다.
/// 돌아와서 복사본을 보기만 하면 그대로 있고, 누르면 되살아난다.
async fn deep_freeze_when_away(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto = true;
        s.grace_ms = 600_000;
        s.live_recent = 5;
        s.deep_freeze_ms = 1500;
    })
    .await;
    let h = e.open("plain.html?hidden").await;
    let a = e.open("plain.html?visible").await;
    sleep(500).await;
    ensure(frozen_ids(&e).is_empty(), "nothing should freeze while the app is in front")?;
    e.ctl.set_app_active(false);
    ensure(wait_for(12_000, || async { e.tab(&a).is_some_and(|t| t.frozen) }).await, format!("away: the still visible tab did not freeze; frozen {:?}", frozen_ids(&e)))?;
    ensure(e.ctl.memory().deep, "status should say deep freeze")?;
    ensure(e.tab(&h).is_some_and(|t| !t.frozen), "deep freeze overrode the ordinary settings for the hidden tab")?;
    ensure(nav_registered(&e, &a).await, "the deep freeze navigation was not registered for the request filter")?;
    e.ctl.set_app_active(true);
    // 돌아와서 보는 것만으로는 되살리지 않는다: 복사본이 그대로 보인다
    sleep(2500).await;
    ensure(e.tab(&a).is_some_and(|t| t.frozen) && tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&a).await), format!("returning to the app revived the visible copy: {}", e.url_of(&a).await))?;
    // 눌러야 되살아난다
    let t0 = Instant::now();
    e.click(&a, 300.0, 300.0).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "plain.html?visible").await }).await, "the visible tab did not revive on a click")?;
    let back = t0.elapsed().as_millis();
    let t = e.open("ticker.html").await;
    e.ctl.set_app_active(false);
    // 화면 비교는 앱이 뒤에 있으면 5초 간격이다. 그대로인 화면이라면 두 번 찍고 동결할 수 있는 시간까지 본다.
    sleep(12_000).await;
    ensure(e.ctl.memory().deep, "deep freeze did not resume on the second away")?;
    ensure(e.tab(&t).is_some_and(|x| !x.frozen), "a visibly changing page was frozen while the user could be watching it")?;
    ensure([&h, &a].into_iter().all(|id| e.tab(id).is_some_and(|x| !x.frozen)), "a hidden tab froze before its ordinary timeout")?;
    e.ctl.set_app_active(true);
    Ok(format!("only the still visible tab froze while away; its copy stayed on return and was live {back} ms after a click; the ticking page stayed live"))
}

/// 알림을 허용한 사이트는 라이브 앱: 동결하지 않고, 목록이 파일에 남아 다시 켜도 이어진다
async fn notifications_mark_live_apps(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let origin = format!("http://127.0.0.1:{}", e.fx.port);
    e.cdp.browser("Browser.grantPermissions", json!({ "permissions": ["notifications"], "origin": origin })).await.map_err(err)?;
    let a = e.open("plain.html?n").await;
    let other = e.open_url(&e.fx.alt_url("plain.html?other")).await;
    e.open("blank.html").await;
    let r = e.ctl.sweep().await;
    ensure(!r.frozen.contains(&a) && r.frozen.contains(&other), format!("frozen {:?}", r.frozen))?;
    ensure(e.ctl.skip_reason(&a) == Some(Skip::LiveApp), format!("skip {:?}", e.ctl.skip_reason(&a)))?;
    // 다음 주기부터는 묻지 않아도 라이브 앱으로 표시된다
    e.ctl.sweep().await;
    ensure(e.tab(&a).is_some_and(|t| t.live_app && !t.frozen), "tab not flagged as live app")?;
    ensure(e.ctl.live_apps().iter().any(|(h, _)| h == "127.0.0.1"), format!("{:?}", e.ctl.live_apps()))?;
    // 다시 켠다(새 크롬, 같은 데이터): 권한을 주지 않아도 이어진다
    let kept = temp_dir("liveapps");
    copy_dir(&e.data, &kept).map_err(err)?;
    drop(e);
    let e2 = Env::with_data(fx, kept.clone(), |s| s.live_recent = 0).await;
    let b = e2.open("plain.html?again").await;
    e2.open("blank.html").await;
    let r = e2.ctl.sweep().await;
    ensure(!r.frozen.contains(&b) && e2.ctl.skip_reason(&b) == Some(Skip::LiveApp), format!("after restart frozen {:?}", r.frozen))?;
    ensure(e2.ctl.forget_live_app("127.0.0.1"), "forget")?;
    let r = e2.ctl.sweep().await;
    ensure(r.frozen.contains(&b), "forgotten host should be frozen again")?;
    drop(e2);
    let _ = std::fs::remove_dir_all(&kept);
    Ok("notification-granted site kept live (other host frozen); remembered across restart; forget re-enables freezing".into())
}

/// 숨겨진 채 제목(안 읽은 수)이 계속 바뀌는 탭은 불러온 지 30초가 지나면 라이브 앱으로 알아채 동결하지 않는다. 같은 때 연 조용한 탭은 알아채지 않는다
async fn title_changes_mark_live_apps(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 5).await;
    let live = e.open("titled.html").await;
    let quiet = e.open_url(&e.fx.alt_url("plain.html?quiet")).await;
    e.open("blank.html").await;
    let t0 = Instant::now();
    let ok = wait_for(60_000, || async { e.ctl.live_apps().iter().any(|(h, _)| h == "127.0.0.1") }).await;
    if !ok {
        let doc = e.eval(&live, "document.title + ' / ' + document.visibilityState").await;
        let info = e.cdp.browser("Target.getTargetInfo", json!({ "targetId": live })).await.map_err(err)?;
        return Err(format!("not recognized; tab table title {:?}, document {doc}, target title {}", e.tab(&live).map(|t| (t.title, t.active, t.loading)), info["targetInfo"]["title"]));
    }
    let after = t0.elapsed().as_secs();
    ensure(after >= 25, format!("recognized too early ({after} s): the 30 s settle rule did not hold"))?;
    ensure(!e.ctl.live_apps().iter().any(|(h, _)| h == "localhost"), "the quiet tab's host was listed")?;
    let mut s = e.ctl.settings();
    s.live_recent = 0;
    e.ctl.set_settings(s);
    let r = e.ctl.sweep().await;
    ensure(!r.frozen.contains(&live) && r.frozen.contains(&quiet), format!("frozen {:?}", r.frozen))?;
    ensure(e.data.join("live_apps.json").exists(), "live_apps.json not written")?;
    let raw = std::fs::read(e.data.join("live_apps.json")).map_err(err)?;
    ensure(raw.starts_with(b"TRV1") && !raw.windows(9).any(|w| w == b"127.0.0.1"), "live_apps.json holds a plaintext host")?;
    Ok(format!("hidden tab with a ticking unread count recognized after {after} s (30 s settle); kept live while the quiet tab froze"))
}

/// 알림 권한이 없는 메신저가 숨겨진 채 제목을 한 번 바꾼 것: 새 메시지를 알리는 글이거나 실시간 연결(WebSocket·EventSource·롱 폴링)이 열려 있으면 라이브 앱이다.
/// 연결도 없고 새 소식을 알리는 글도 아닌 한 번의 변화(불러오기가 끝나 제목을 정하는 SPA)는 아니다.
async fn a_single_hidden_title_change_marks_a_messenger_only_with_a_signal(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 9).await;
    e.ctl.tune(|t| {
        t.live_probation_ms = 0; // 같은 호스트의 다른 탭이 말미를 받아 라이브로 보이지 않게
        t.transfer.long_poll_ms = 3_000;
    });
    let message = e.open("title-once.html?t=New%20message%20from%20Alice").await;
    let plain = e.open("title-once.html?t=Orders%20-%20Console").await;
    let ws = e.open("title-once.html?ws=1").await;
    let sse = e.open("title-once.html?sse=1").await;
    let poll = e.open("title-once.html?poll=1").await;
    e.open("blank.html").await;
    let flagged = |id: &str| e.tab(id).is_some_and(|t| t.live_app);
    // 신호가 있는 넷은 제목이 바뀐 뒤 라이브 앱이 된다
    let ok = wait_for(70_000, || async { flagged(&message) && flagged(&ws) && flagged(&sse) && flagged(&poll) }).await;
    let state = || format!("message {}, ws {}, sse {}, poll {}, plain {}", flagged(&message), flagged(&ws), flagged(&sse), flagged(&poll), flagged(&plain));
    ensure(ok, format!("not every tab with a signal was recognized: {}", state()))?;
    // 신호가 없는 한 번의 변화는 아니다(같은 때 바뀌었다)
    sleep(1500).await;
    ensure(!flagged(&plain), format!("a single plain title change was taken for a live app: {}", state()))?;
    Ok(format!("one hidden title change: message-like text, an open WebSocket, an open EventSource and a long poll each marked the tab live; a plain retitle did not ({})", state()))
}

/// 알림을 허용한 사이트의 웹 푸시 구독 조회가 느려도(허용 읽기와 구독 조회가 합쳐 호출한 쪽의 옛 제한 시간 5초를 넘긴다) 허용한 메신저가 얼지 않는다.
/// 확인이 제한 시간 안에 끝나지 않아도 얼리지 않고, 그 답을 적어 두지 않아 다음에 다시 묻는다.
async fn a_slow_push_subscription_lookup_does_not_freeze_a_notifying_site(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let origin = format!("http://127.0.0.1:{}", e.fx.port);
    e.cdp.browser("Browser.grantPermissions", json!({ "permissions": ["notifications"], "origin": origin })).await.map_err(err)?;
    let a = e.open("plain.html?slow-push").await;
    e.open("blank.html").await;
    // 허용 읽기 3초 + 구독 조회가 3초 안에 끝나지 않는다: 합이 옛 제한 시간(5초)을 넘는다
    e.ctl.tune(|t| {
        t.live_probation_ms = 0; // 같은 사이트의 다른 탭이 알아 둔 사이트라는 말미로 라이브로 보이지 않게
        t.notify_delay_ms = 3_000;
        t.push_delay_ms = 5_000;
    });
    let r = e.ctl.sweep().await;
    ensure(!r.frozen.contains(&a), format!("a site with notifications granted froze while the push lookup was slow: {:?}", r.frozen))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen), format!("the tab froze: {:?}", e.tab(&a)))?;
    ensure(e.ctl.skip_reason(&a) == Some(Skip::LiveApp), format!("skip {:?}", e.ctl.skip_reason(&a)))?;
    // 구독 조회가 느렸을 뿐 구독이 없다고 확인된 것이 아니다: 사이트를 영구히 라이브 앱으로 남기지 않는다. 조회가 빨라지면 5초 뒤 다시 물어 그때 라이브 앱이 된다
    ensure(e.tab(&a).is_some_and(|t| !t.live_app), format!("a timed-out lookup marked the site live for good: {:?}", e.tab(&a)))?;
    e.ctl.tune(|t| {
        t.notify_delay_ms = 0;
        t.push_delay_ms = 0;
    });
    ensure(wait_for(20_000, || async { e.ctl.sweep().await.frozen.is_empty() && e.tab(&a).is_some_and(|t| !t.frozen && t.live_app) }).await, format!("the lookup was not asked again once it was fast: {:?}", e.tab(&a)))?;
    // 확인이 제한 시간(2초로 줄였다)을 넘겨 끊겼다: 라이브 앱이 아니라고 단정하지 않고 얼리지 않으며, 답을 적어 두지 않는다
    let b = e.open("plain.html?cancelled").await;
    e.open("blank.html").await;
    e.ctl.tune(|t| {
        t.notify_deadline_ms = 2_000;
        t.notify_delay_ms = 4_000;
        t.push_delay_ms = 0;
    });
    let r = e.ctl.sweep().await;
    ensure(!r.frozen.contains(&b), format!("a tab whose check was cut off was frozen: {:?}", r.frozen))?;
    // 확인이 느리지 않게 되면 같은 탭을 다시 물어 허용을 알아본다(끊긴 답을 10분 동안 적어 두지 않는다)
    e.ctl.tune(|t| {
        t.notify_deadline_ms = 10_000;
        t.notify_delay_ms = 0;
    });
    ensure(wait_for(20_000, || async { e.ctl.sweep().await.frozen.is_empty() && e.tab(&b).is_some_and(|t| !t.frozen) }).await, "the cut-off check was remembered: the tab froze")?;
    Ok("slow push lookup (3 s + 3 s): kept live as a notifying site; a check cut off at the deadline kept the tab live and was asked again later".into())
}

/// 숨겨진 탭의 제목이 한 번 바뀌었는데 실시간 연결 확인이 주기의 제한 시간(3초) 안에 끝나지 않아도 그 변화는 지나가 버리지 않는다:
/// 확인하지 못한 변화는 다음 주기에 다시 확인되어, 연결이 열려 있는 메신저가 라이브 앱이 된다. (이전에는 제목을 먼저 적어 확인 없이 소비됐다)
async fn a_title_change_whose_connection_probe_was_cut_off_is_probed_again(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 9).await;
    e.ctl.tune(|t| {
        t.live_probation_ms = 0;
        t.realtime_probe_delay_ms = 4_000; // 확인이 주기의 제한 시간(3초)을 넘긴다
    });
    let ws = e.open("title-once.html?ws=1&t=Orders%20-%20Console").await;
    e.open("blank.html").await;
    let flagged = || e.tab(&ws).is_some_and(|t| t.live_app);
    // 제목은 불러온 33초 뒤에 바뀐다: 그 뒤 몇 주기 동안 확인이 끊기며 지나간다
    sleep(42_000).await;
    ensure(!flagged(), "the probe cannot have finished in time")?;
    e.ctl.tune(|t| t.realtime_probe_delay_ms = 0);
    ensure(wait_for(15_000, || async { flagged() }).await, "the title change consumed by a cut-off probe was never probed again")?;
    Ok("the single hidden title change whose connection probe was cut off was probed again and marked the messenger live".into())
}

/// 알림 허용 읽기가 3초 안에 끝나지 않으면(바쁜 페이지) 허용 여부를 모르는 것이다: 허용한 메신저가 얼지 않고, 그 답을 적어 두지 않아
/// 5초 뒤 다시 물어 허용을 알아본다. (이전에는 읽지 못하면 "허용 안 함"으로 보고 바로 얼렸다)
async fn a_slow_notification_permission_read_keeps_the_tab_live_and_is_asked_again(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let origin = format!("http://127.0.0.1:{}", e.fx.port);
    e.cdp.browser("Browser.grantPermissions", json!({ "permissions": ["notifications"], "origin": origin })).await.map_err(err)?;
    let a = e.open("plain.html?slow-read").await;
    e.open("blank.html").await;
    e.ctl.tune(|t| {
        t.live_probation_ms = 0;
        t.notify_read_delay_ms = 4_000;
    });
    let r = e.ctl.sweep().await;
    ensure(!r.frozen.contains(&a), format!("a site whose permission read timed out froze: {:?}", r.frozen))?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.ctl.skip_reason(&a) == Some(Skip::LiveApp), format!("not kept live: {:?} skip {:?}", e.tab(&a), e.ctl.skip_reason(&a)))?;
    // 읽기가 빨라지면 5초 뒤 다시 물어 알림을 허용한 사이트로 알아본다(느렸던 답을 10분 동안 적어 두지 않는다)
    e.ctl.tune(|t| t.notify_read_delay_ms = 0);
    ensure(wait_for(20_000, || async { e.ctl.sweep().await.frozen.is_empty() && e.tab(&a).is_some_and(|t| !t.frozen && t.live_app) }).await, format!("the permission was not asked again: {:?}", e.tab(&a)))?;
    Ok("permission read timed out at 3 s: the tab stayed live and was asked again; it was then recognized as a notifying site".into())
}

/// 알림을 허용했고 웹 푸시 구독이 없는 사이트는 숨겨진 채 일하는 동안만 라이브 앱이다(지켜보는 시간 `notify_activity_ms` 안에 새 소식을 묻거나 받았다).
/// 아무 일도 하지 않는 탭(알림만 허용해 둔 제미나이 같은 사이트)은 지켜보는 시간이 지나면 동결되고, 새 소식을 계속 묻는 웹메일은 살아 있다가 묻기를 그만두면 동결된다.
async fn notification_sites_stay_live_only_while_active(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let origin = format!("http://127.0.0.1:{}", e.fx.port);
    e.cdp.browser("Browser.grantPermissions", json!({ "permissions": ["notifications"], "origin": origin })).await.map_err(err)?;
    e.ctl.tune(|t| {
        t.live_probation_ms = 0; // 알아 둔 사이트라는 말미로 같은 사이트의 탭이 라이브로 보이지 않게
        t.notify_activity_ms = 8_000;
    });
    let quiet = e.open("plain.html?idle-assistant").await;
    let mail = e.open("notify-poll.html?every=1000").await;
    e.open("blank.html").await;
    let t0 = Instant::now();
    // 지켜보는 시간 안에는 둘 다 살려 둔다(묻는 간격이 긴 메일도 놓치지 않게)
    let r = e.ctl.sweep().await;
    ensure(!r.frozen.contains(&quiet) && !r.frozen.contains(&mail), format!("frozen before the watch window was over: {:?}", r.frozen))?;
    ensure(e.ctl.skip_reason(&quiet) == Some(Skip::LiveApp), format!("quiet tab skip {:?}", e.ctl.skip_reason(&quiet)))?;
    // 지켜보는 시간이 지나면 조용한 탭은 동결되고 묻는 탭은 살아 있다
    let frozen = |id: &str| e.tab(id).is_some_and(|t| t.frozen);
    ensure(wait_for(30_000, || async { e.ctl.sweep().await; frozen(&quiet) }).await, format!("the idle notifying tab was never frozen: {:?} skip {:?}", e.tab(&quiet), e.ctl.skip_reason(&quiet)))?;
    let quiet_after = t0.elapsed().as_secs_f64();
    ensure(quiet_after >= 7.0, format!("the idle tab froze before the watch window was over ({quiet_after:.1} s)"))?;
    for _ in 0..3 {
        e.ctl.sweep().await;
        sleep(1_000).await;
    }
    ensure(!frozen(&mail) && e.tab(&mail).is_some_and(|t| t.live_app), format!("the polling mail tab lost its live mark: {:?}", e.tab(&mail)))?;
    ensure(e.eval(&mail, "__polls").await.as_u64().unwrap_or(0) >= 5, "the mail tab did not poll")?;
    // 묻기를 그만두면 지켜보는 시간 뒤에 동결된다
    ensure(e.eval(&mail, "stop()").await == json!(true), "stop polling")?;
    let t1 = Instant::now();
    ensure(wait_for(30_000, || async { e.ctl.sweep().await; frozen(&mail) }).await, format!("the mail tab stayed live after it stopped polling: {:?}", e.tab(&mail)))?;
    let mail_after = t1.elapsed().as_secs_f64();
    ensure(mail_after >= 6.0, format!("the mail tab froze too soon after it stopped polling ({mail_after:.1} s)"))?;
    Ok(format!("idle notifying tab frozen {quiet_after:.1} s after it was hidden; polling mail kept live, frozen {mail_after:.1} s after it stopped polling"))
}

/// 알림을 허용한 탭이 새 소식을 전용 워커에서 POST로 묻는(GraphQL 읽기처럼) 경우도 숨겨진 채 일하는 것이다: 그 요청은 탭 세션에 보이지 않아
/// 예전에는 지켜보는 시간이 지나자 동결됐다. 워커가 묻기를 그만두면 지켜보는 시간 뒤에 동결된다.
async fn notification_sites_polling_from_a_worker_stay_live(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let origin = format!("http://127.0.0.1:{}", e.fx.port);
    e.cdp.browser("Browser.grantPermissions", json!({ "permissions": ["notifications"], "origin": origin })).await.map_err(err)?;
    e.ctl.tune(|t| {
        t.live_probation_ms = 0;
        // 숨긴 뒤 5초(`liveapp::HIDDEN_FOR_MS`) 안의 일은 세지 않으므로 넉넉히 둔다(1초마다 묻는 요청이 그 뒤 지켜보는 시간 안에 여러 번 들도록)
        t.notify_activity_ms = 8_000;
    });
    let mail = e.open("notify-poll.html?every=1000&worker=1").await;
    e.open("blank.html").await;
    let frozen = |id: &str| e.tab(id).is_some_and(|t| t.frozen);
    // 지켜보는 시간이 두 번 지나도록 살아 있다
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(17) {
        e.ctl.sweep().await;
        ensure(!frozen(&mail), format!("the tab polling from its worker was frozen after {:.1} s: skip {:?}", t0.elapsed().as_secs_f64(), e.ctl.skip_reason(&mail)))?;
        sleep(1_000).await;
    }
    ensure(e.tab(&mail).is_some_and(|t| t.live_app), format!("no live mark: {:?}", e.tab(&mail)))?;
    let polls = e.eval(&mail, "__polls").await.as_u64().unwrap_or(0);
    ensure(polls >= 5, format!("the worker did not poll ({polls})"))?;
    ensure(e.eval(&mail, "stop()").await == json!(true), "stop polling")?;
    let t1 = Instant::now();
    ensure(wait_for(30_000, || async { e.ctl.sweep().await; frozen(&mail) }).await, format!("the tab stayed live after its worker stopped polling: {:?}", e.tab(&mail)))?;
    Ok(format!("a worker POST-polling every second kept the tab live for 17 s ({polls} polls); frozen {:.1} s after it stopped", t1.elapsed().as_secs_f64()))
}

/// 대화상자가 떠 멈춘 탭을 동결하느라 기다리는 동안에도 다른 탭의 동결과 세션 저장이 제때 돈다
async fn stuck_freeze_does_not_stall_the_tick(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto = true;
        s.restore_session = true;
        s.live_recent = 0;
    })
    .await;
    e.ctl.restore_session().await;
    if let Some(p) = std::env::var_os("TR_TRACE") {
        tabripple_core::trace::set_file(std::path::Path::new(&p));
    }
    let stuck = e.open("alert-on-hide.html").await;
    // 숨기는 순간 alert가 떠 그 탭의 페이지가 멈춘다
    let p = e.open("plain.html?p").await;
    e.open("blank.html").await;
    let t0 = Instant::now();
    ensure(wait_for(8000, || async { e.tab(&p).is_some_and(|t| t.frozen) }).await, "the other tab was not frozen while the stuck one waits")?;
    let frozen_after = t0.elapsed().as_millis();
    // 멈춘 탭(여기서 몇 초 더): 대화 상자가 떠 있는 탭은 동결을 시작하자마자 건너뛴다(`Skip::Dialog`). 동결 자리를 쥔 채 기다리지 않는다.
    // (대화 상자를 알기 전에 시작한 동결이라도 페이지에 묻는 호출이 4초 안에 끊겨 자리를 놓는다.)
    sleep(4000).await;
    let probe = tokio::time::timeout(Duration::from_secs(2), e.eval(&stuck, "1+1")).await.ok();
    ensure(
        e.tab(&stuck).is_some_and(|t| !t.frozen) && (e.ctl.is_freezing(&stuck) || e.ctl.skip_reason(&stuck) == Some(Skip::Dialog)),
        format!("the stuck tab should be skipped for its dialog: skip {:?}, eval {probe:?}, url {}", e.ctl.skip_reason(&stuck), e.url_of(&stuck).await),
    )?;
    // 세션 저장도 제때: 새 탭이 3초 안에 파일에 적힌다
    let q = e.open("plain.html?q").await;
    ensure(wait_for(3000, || async { saved_urls(&e.data).contains(&e.orig("plain.html?q")) }).await, format!("session not saved: {:?}", saved_urls(&e.data)))?;
    // 새로 숨긴 탭도 곧 동결된다(멈춘 탭이 동결 자리 하나를 쥐고 있어도)
    e.open("blank.html").await;
    ensure(wait_for(8000, || async { e.tab(&q).is_some_and(|t| t.frozen) }).await, "a later tab was not frozen while the stuck freeze waits")?;
    ensure(e.tab(&stuck).is_some_and(|t| !t.frozen), "the stuck tab cannot have been frozen")?;
    Ok(format!("other tab frozen after {frozen_after} ms; 4 s later the tab blocked by alert() was skipped ({:?}), the session still saved promptly and another tab froze", e.ctl.skip_reason(&stuck)))
}

/// 읽기·열기·활성·닫기·스크린샷 API
async fn agent_api(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("long.html").await;
    let live = e.ctl.read(&a).await.map_err(err)?;
    ensure(live.text.contains("needle-alpha") && live.text.contains("needle-omega"), "live text missing")?;
    ensure(live.links.iter().any(|l| l.href == e.orig("plain.html") && l.text == "go plain"), format!("links {:?}", live.links))?;
    let png = e.ctl.screenshot(&a).await.map_err(err)?;
    ensure(png.starts_with(&[0x89, b'P', b'N', b'G']) && png.len() > 1000, "bad png")?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    let frozen = e.ctl.read(&a).await.map_err(err)?;
    ensure(frozen.from_copy && frozen.text == live.text && frozen.url == e.orig("long.html"), "frozen read differs from the live read")?;
    ensure(e.tab(&a).is_some_and(|t| t.frozen), "reading revived the tab")?;
    let tabs_before = e.ctl.list_tabs().len();
    e.ctl.close(&a).await.map_err(err)?;
    ensure(wait_for(3000, || async { e.ctl.list_tabs().len() == tabs_before - 1 }).await, "close did not remove the tab")?;
    Ok(format!("live and frozen read equal ({} chars, {} links), png {} bytes", live.text.len(), live.links.len(), png.len()))
}

/// 화면에서 숨긴 1px 상자의 글(위키백과의 건너뛰기 링크 `.mw-jump-link`, sr-only)이 읽기에서 글자마다 줄이 바뀌지 않는다.
/// 고치기 전에는 "본\n문\n으\n로\n이\n동"으로 나왔다. 보이는 좁은 문단과 좁은 세로 칸의 줄바꿈은 그대로이고, 동결한 복사본에서 읽어도 같다.
/// 제목은 탭 표가 아직 맞춰지지 않았어도(주기를 길게 둔다) 페이지의 제목이다: 고치기 전에는 크로미움의 임시 제목(주소 모양)이 나왔다.
async fn read_keeps_visually_hidden_text_on_one_line(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.tick_ms = 600_000).await;
    let a = e.open("hidden-skip-links.html").await;
    let live = e.ctl.read(&a).await.map_err(err)?;
    ensure(live.title == "hidden skip links", format!("read title {:?} (tab table {:?})", live.title, e.tab(&a).map(|t| t.title)))?;
    let lines: Vec<&str> = live.text.lines().collect();
    // 숨김 상자는 절대 위치라 블록이다: innerText처럼 앞뒤에서 줄을 바꾼다
    // 보이는 좁은 세로 칸(폭 6px)의 `<br>` 줄바꿈은 그대로다(글자 높이의 절반보다 좁아도 숨긴 상자가 아니다)
    let want = ["본문으로 이동", "Jump to search", "Visible heading", "X", "숨은 설명 글", "alpha", "beta", "gamma", "가", "나", "다"];
    ensure(lines == want, format!("read text {:?}", live.text))?;
    let names: Vec<&str> = live.links.iter().map(|l| l.text.as_str()).collect();
    ensure(names == ["본문으로 이동", "Jump to search"], format!("link texts {names:?}"))?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    let frozen = e.ctl.read(&a).await.map_err(err)?;
    ensure(frozen.from_copy && frozen.text == live.text, format!("frozen read {:?}", frozen.text))?;
    Ok(format!("hidden skip links read as whole lines, narrow paragraph keeps its breaks: {:?}", live.text))
}

/// 디스크의 복사본·세션은 암호문뿐이다: 동결한 페이지의 글자·주소가 데이터 폴더 어느 파일에도 평문으로 없는데, 동결 화면과 복사본 읽기는 그대로 된다.
/// 폴더는 소유자 전용(0700), 파일은 0600이다.
async fn data_at_rest_is_encrypted(fx: &Arc<Fixtures>) -> Res {
    use std::os::unix::fs::PermissionsExt;
    let e = Env::new(fx, |s| s.restore_session = true).await;
    e.ctl.restore_session().await;
    let a = e.open("long.html").await;
    e.open("plain.html?x").await;
    let (copy, ..) = frozen_info(&e.freeze_after_hiding(&a).await)?;
    let read = e.ctl.read(&a).await.map_err(err)?;
    ensure(read.from_copy && read.text.contains("needle-omega"), "the frozen copy could not be read back")?;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(1000).await;
    ensure(e.eval(&a, "window.find('needle-omega')").await == json!(true), "the frozen view has no text layer")?;
    ensure(wait_for(5000, || async { saved_urls(&e.data).iter().any(|u| u.contains("long.html")) }).await, format!("session not saved: {:?}", saved_urls(&e.data)))?;
    for needle in ["needle-omega", "needle-alpha", "long.html", "plain.html"] {
        let hits = files_containing(&e.data, needle);
        ensure(hits.is_empty(), format!("plaintext {needle:?} on disk: {hits:?}"))?;
    }
    let mode = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.permissions().mode() & 0o777).unwrap_or(0);
    let copy_dir = e.data.join("copies").join(&copy);
    ensure(mode(&e.data) == 0o700 && mode(&e.data.join("copies")) == 0o700 && mode(&copy_dir) == 0o700, "data folders are not 0700")?;
    let mut files = vec![e.data.join("session.json"), e.data.join("copies/index.json")];
    files.extend(std::fs::read_dir(&copy_dir).map_err(err)?.flatten().map(|f| f.path()));
    let loose: Vec<String> = files.iter().filter(|f| mode(f) != 0o600).map(|f| f.display().to_string()).collect();
    ensure(loose.is_empty(), format!("files not 0600: {loose:?}"))?;
    Ok(format!("copy {copy} ({} files) and session.json hold no page text or url; 0700 folders, 0600 files", files.len() - 2))
}

/// 기록 모두 지우기: 복사본·보관 목록·세션 파일이 사라지고, 복사본을 보이던 동결 탭은 자리표시 화면이 되어 열어 보면 되살아난다.
async fn wipe_all_clears_copies_archive_and_session(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| {
        s.restore_session = true;
        s.auto_archive = true;
        s.max_tabs = 4;
        // 마지막 탭만 살려 두어야 먼저 연 탭들이 동결되어 보관 대상이 된다
        s.live_recent = 1;
    };
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    // 탭 6개(시작 탭 포함) 중 상한(4개)을 넘는 2개: 먼저 연(오래 안 쓴) 동결 탭들이 보관 목록으로 가고, 나중에 연 a는 동결된 채 남는다
    for i in 0..3 {
        e.open(&format!("plain.html?w={i}")).await;
    }
    let a = e.open("long.html").await;
    let (copy, ..) = frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.sweep().await;
    ensure(wait_for(5000, || async { e.ctl.list_tabs().len() <= 4 }).await, format!("tabs {}", e.ctl.list_tabs().len()))?;
    ensure(e.tab(&a).is_some_and(|t| t.frozen), "the frozen tab under test was archived")?;
    ensure(wait_for(5000, || async { !e.ctl.archive_search("").is_empty() }).await, "nothing archived")?;
    ensure(wait_for(5000, || async { e.data.join("session.json").exists() }).await, "no session file")?;
    // 열리지 않아 격리 폴더로 옮겨 둔 옛 세션·보관 목록 파일도 탭 주소와 제목이 든 기록이다
    let quarantine = e.data.join("quarantine");
    std::fs::create_dir_all(&quarantine).map_err(err)?;
    for name in ["session.json.1700000000000", "archive.json.1700000000001"] {
        std::fs::write(quarantine.join(name), b"TRV1 sealed bytes of an unreadable file").map_err(err)?;
    }
    let r = e.ctl.wipe_all().await;
    ensure(!quarantine.exists(), "the quarantine folder survived the wipe")?;
    ensure(r.copies >= 1 && r.archived >= 1, format!("wipe report {r:?}"))?;
    ensure(copy_dirs(&e.data) == 0 && !e.copy_exists(&copy) && e.ctl.copy_bytes() == 0, "copies left after wipe")?;
    ensure(e.ctl.archive_search("").is_empty() && !e.data.join("archive.json").exists(), "archive left after wipe")?;
    // 남아 있는 동결 탭은 자리표시 화면이 되고, 열어 보면 원래 페이지로 되살아난다
    ensure(wait_for(5000, || async { e.url_of(&a).await.contains("lz=1") }).await, format!("frozen tab not turned into a placeholder: {}", e.url_of(&a).await))?;
    ensure(e.tab(&a).is_some_and(|t| t.frozen), "the placeholder tab is not tracked as frozen")?;
    e.ctl.activate(&a).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(&a, "long.html").await }).await, "the placeholder did not revive")?;
    Ok(format!("{r:?}; no copy folders, archive empty, placeholder revived on activation"))
}

/// 메모리: 6개 로컬 무거운 페이지 동결 전후(+ 선택: 실제 사이트)
async fn memory_heavy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let base = memory(e.chrome.pid);
    let mut ids = Vec::new();
    for i in 0..6 {
        ids.push(e.open(&format!("heavy/{i}")).await);
        e.eval(ids.last().unwrap(), "scrollTo(0, 1500)").await;
    }
    sleep(3000).await;
    let before = memory(e.chrome.pid);
    let r = e.ctl.sweep().await;
    ensure(r.frozen.len() == 5, format!("frozen {:?}, skips {:?}", r.frozen, ids.iter().map(|i| e.ctl.skip_reason(i)).collect::<Vec<_>>()))?;
    // 쓰이지 않게 된 렌더러는 15~20초쯤 뒤에 끝난다
    sleep(30000).await;
    let after = memory(e.chrome.pid);
    ensure(after.mb < before.mb, format!("memory did not drop: {} -> {}", before.mb, after.mb))?;
    Ok(format!(
        "idle {} MB ({} procs, {} renderers); 6 heavy tabs {} MB ({}/{}); 5 frozen {} MB ({}/{}), copies {} KB",
        base.mb, base.procs, base.renderers, before.mb, before.procs, before.renderers, after.mb, after.procs, after.renderers, e.ctl.copy_bytes() / 1024
    ))
}

/// 실제 사이트(네트워크가 될 때만): naver.com, namu.wiki, apple.com/kr
async fn real_sites(fx: &Arc<Fixtures>) -> Res {
    if std::env::var("TR_REAL_SITES").is_err() {
        return Ok("skipped (set TR_REAL_SITES=1)".into());
    }
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let sites = ["https://www.naver.com/", "https://namu.wiki/", "https://www.apple.com/kr/"];
    let mut ids = Vec::new();
    for u in sites {
        let id = e.ctl.open(u, false).await.map_err(err)?;
        wait_for(30000, || async { e.tab(&id).is_some_and(|t| t.attached) && e.eval(&id, "document.readyState").await == json!("complete") }).await;
        sleep(3000).await;
        e.eval(&id, "scrollTo(0, 1500)").await;
        sleep(1500).await;
        ids.push(id);
    }
    let before = memory(e.chrome.pid);
    let r = e.ctl.sweep().await;
    sleep(30000).await;
    let after = memory(e.chrome.pid);
    let reasons: Vec<String> = ids.iter().map(|i| format!("{:?}", e.ctl.skip_reason(i))).collect();
    Ok(format!("real sites: {} frozen of 3 ({} before -> {} MB after; renderers {} -> {}; skips {reasons:?})", r.frozen.len(), before.mb, after.mb, before.renderers, after.renderers))
}

/// 탭 하나가 쓰는 렌더러 메모리(실제 사이트, 네트워크가 될 때만): 탭을 열 때 새로 생긴 렌더러들(주 프레임 + 다른 프로세스의 iframe)의 phys_footprint 합.
/// 메모리 예산 기본값을 고를 때 쓴 값이다.
async fn site_footprints(fx: &Arc<Fixtures>) -> Res {
    if std::env::var("TR_REAL_SITES").is_err() {
        return Ok("skipped (set TR_REAL_SITES=1)".into());
    }
    // 미리 띄워 두는 여분 렌더러를 끈다(새 탭이 그것을 쓰면 "새로 생긴 렌더러"로 잡히지 않는다)
    let e = Env::with_args(fx, &["--disable-features=SpareRendererForSitePerProcess"], |_| {}).await;
    let sites = [
        "https://www.naver.com/", "https://namu.wiki/w/%EB%8C%80%ED%95%9C%EB%AF%BC%EA%B5%AD", "https://www.apple.com/kr/",
        "https://en.wikipedia.org/wiki/Seoul", "https://github.com/rust-lang/rust", "https://news.ycombinator.com/",
        "https://www.youtube.com/", "https://www.coupang.com/",
    ];
    let mut rows = Vec::new();
    for u in sites {
        let before = support::renderer_mbs(e.chrome.pid);
        let Ok(id) = e.ctl.open(u, false).await else { continue };
        wait_for(30000, || async { e.tab(&id).is_some_and(|t| t.attached) && e.eval(&id, "document.readyState").await == json!("complete") }).await;
        sleep(6000).await;
        let after = support::renderer_mbs(e.chrome.pid);
        let mb: u64 = after.iter().filter(|(p, _)| !before.contains_key(p)).map(|(_, m)| m).sum();
        rows.push(format!("{}={mb}", u.split('/').nth(2).unwrap_or(u)));
    }
    Ok(format!("MB per tab (new renderers): {}", rows.join(" ")))
}

// ---- 되살림 덮개와 입력 이어주기(`cover`) ----

/// 진단 로그 파일(한 번만 정해진다): 덮개가 올라갔다 걷혔는지, 눌림을 되살린 페이지에서 눌렀는지 버렸는지를 본다.
fn revive_trace() -> PathBuf {
    static P: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let p = std::env::temp_dir().join(format!("trcore-revive-trace-{}.log", std::process::id()));
        tabripple_core::trace::set_file(&p);
        p
    })
    .clone()
}

/// `controls.html`(눌러 볼 수 있는 것들)을 열어 1400으로 스크롤해 두고 동결한 뒤 복사본이 보이게 한다. 본문이 `slow_ms` 늦게 오는 주소를 쓴다(되살릴 때 덮개가 떠 있는 시간).
/// 반환: (탭 id, 원래 주소, 이 시험이 시작할 때의 로그 길이).
async fn controls_copy(e: &Env, qs: &str, slow_ms: u64) -> Result<(String, String, usize), String> {
    page_copy(e, "controls.html", qs, slow_ms).await
}

/// `controls_copy`와 같되 시험 페이지(`controls.html`·`rows.html`)를 고른다.
async fn page_copy(e: &Env, page: &str, qs: &str, slow_ms: u64) -> Result<(String, String, usize), String> {
    let trace = revive_trace();
    let mark = std::fs::metadata(&trace).map(|m| m.len() as usize).unwrap_or(0);
    let url = e.fx.url(&format!("slow/{page}?ms={slow_ms}&{qs}"));
    let id = e.open_url(&url).await;
    ensure(wait_for(10_000, || async { e.eval(&id, "!!window.R").await == json!(true) }).await, "controls page did not load")?;
    e.eval(&id, "scrollTo(0,1400)").await;
    sleep(500).await;
    frozen_info(&e.freeze_after_hiding(&id).await)?;
    e.ctl.activate(&id).await.map_err(err)?;
    let shown = "document.visibilityState==='visible'&&document.images.length>0&&[...document.images].every(i=>i.complete&&i.naturalWidth>0)";
    ensure(wait_for(8000, || async { e.eval(&id, shown).await == json!(true) }).await, "the copy did not show")?;
    Ok((id, url, mark))
}

/// 되살린 진짜 페이지가 떴고 덮개가 걷혔는가.
async fn revived_and_uncovered(e: &Env, id: &str, url: &str) -> bool {
    e.url_of(id).await == url && e.eval(id, "!!window.R&&document.readyState==='complete'&&!document.querySelector('[style*=\"2147483647\"]')").await == json!(true)
}

async fn counters(e: &Env, id: &str) -> Value {
    let s = e.eval(id, "JSON.stringify(window.R)").await;
    s.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null)
}

fn trace_since(mark: usize) -> String {
    std::fs::read_to_string(revive_trace()).map(|t| t.get(mark..).unwrap_or("").to_string()).unwrap_or_default()
}

/// 뷰포트 좌표: 스크롤 1400에서 위쪽이 `top`인 컨트롤의 가운데.
fn at(top: i64) -> (f64, f64) {
    (150.0, (top - 1400) as f64 + 20.0)
}

/// 복사본을 스크롤하면 되살린 페이지가 그 자리에 선다. 덮개가 올라갔다 걷혔고, 걷힌 뒤에도 자리가 그대로다.
async fn revive_carries_the_copy_scroll(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 400).await;
    let (id, url, mark) = controls_copy(&e, "k=sc", 600).await?;
    e.wheel(&id, 300.0).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(1800).await;
    let y = e.scroll_y(&id).await;
    let t = trace_since(mark);
    ensure((y - 1700).abs() <= 3, format!("live scroll {y}, want 1700"))?;
    ensure(t.contains(": armed (") && t.contains(": revealed at"), format!("the cover did not go up and come down: {t}"))?;
    Ok(format!("scrolled the copy by 300 before the live page arrived: live page at {y}; cover armed and revealed"))
}

/// 덮개가 올라가 있는 동안(본문이 늦게 온다) 한 스크롤은 덮개를 걷기 전에 페이지에 더해진다.
async fn revive_carries_a_scroll_made_under_the_cover(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 150).await;
    let (id, url, _) = controls_copy(&e, "k=sc2", 2500).await?;
    // 이동이 커밋돼 덮개가 올라갈 때까지(복사본이 아니게 된다) 기다린다
    ensure(wait_for(10_000, || async { e.url_of(&id).await == url }).await, "the live page never committed")?;
    ensure(e.eval(&id, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up while the body is still loading")?;
    e.wheel(&id, 260.0).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(1800).await;
    let y = e.scroll_y(&id).await;
    ensure((y - 1660).abs() <= 3, format!("live scroll {y}, want 1660"))?;
    Ok(format!("a wheel of 260 under the cover moved the live page from 1400 to {y}"))
}

/// 눌러 볼 수 있는 것 하나를 복사본 위에서 눌러 되살린 뒤의 카운터를 돌려준다(덮개가 걷히고 1.2초 뒤).
async fn click_on_copy_then_counters(e: &Env, qs: &str, top: i64, k: &str) -> Result<(Value, String), String> {
    let (id, url, mark) = controls_copy(e, &format!("k={k}&{qs}"), 500).await?;
    let (x, y) = at(top);
    e.click(&id, x, y).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(e, &id, &url).await }).await, "never revived")?;
    sleep(1200).await;
    Ok((counters(e, &id).await, trace_since(mark)))
}

/// 같은 단추면(배치가 60px 밀렸어도) 복사본 위의 눌림이 되살린 페이지에서 한 번 눌린다.
async fn revive_forwards_a_confident_click(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (r, t) = click_on_copy_then_counters(&e, "shift=60", 1510, "c1").await?;
    ensure(r["b1"] == 1 && r["dup"] == 0 && r["del"] == 0 && r["js"] == 0, format!("counters {r}; {t}"))?;
    Ok(format!("one click on the Like button although the live page sits 60 px lower: {r}"))
}

/// 같은 이름의 단추가 하나 더 생겨 어느 것인지 가릴 수 없으면 누르지 않는다.
async fn revive_skips_an_ambiguous_click(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (r, t) = click_on_copy_then_counters(&e, "dupx=1", 1630, "c2").await?;
    ensure(r["dup"] == 0 && r["b1"] == 0, format!("an ambiguous click was replayed: {r}; {t}"))?;
    ensure(t.contains("not replayed"), format!("no reason logged: {t}"))?;
    Ok(format!("a fourth identical Add button appeared: nothing was clicked ({r})"))
}

/// 단추의 이름으로 누를지 따지지 않는다: 20px 움직인 'Delete account'도 같은 단추로 확신하면(id 없이 이름·경로) 한 번 누른다.
/// 100px 움직여 되살린 페이지에서 다른 것(Download 링크) 밑에 깔렸으면 그 자리를 누르면 다른 것이 눌리니 누르지 않는다.
async fn revive_replays_a_moved_delete_click(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (r, t) = click_on_copy_then_counters(&e, "delshift=20", 1870, "c3").await?;
    ensure(r["del"] == 1 && r["b1"] == 0, format!("the moved Delete button was not clicked once: {r}; {t}"))?;
    let (r2, t) = click_on_copy_then_counters(&e, "delshift=100", 1870, "c3b").await?;
    ensure(r2["del"] == 0 && r2["link"] == 0 && t.contains("covered or gone"), format!("the Delete button under the Download link: {r2}; {t}"))?;
    Ok(format!("moved 20 px: clicked once ({r}); moved 100 px under another control: nothing clicked ({r2})"))
}

/// 스크립트가 맡은 링크(`href=#`)는 복사본에서 앵커가 아니므로 눌림이 되살린 페이지의 같은 링크로 간다.
async fn revive_forwards_a_script_link_click(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (r, t) = click_on_copy_then_counters(&e, "", 1930, "c4").await?;
    ensure(r["js"] == 1, format!("counters {r}; {t}"))?;
    Ok(format!("script link clicked once on the live page: {r}"))
}

/// 글자 칸을 누르고 친 글자는 되살린 페이지의 같은 (비어 있는) 칸에 들어가고 초점이 그 칸에 있다.
async fn revive_types_into_the_clicked_field(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (id, url, mark) = controls_copy(&e, "k=c5", 500).await?;
    let (x, y) = at(1750);
    e.click(&id, x, y).await;
    e.press_keys(&id, "hello").await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(1200).await;
    let v = e.eval(&id, "JSON.stringify({q:document.getElementById('q').value,focus:document.activeElement&&document.activeElement.id})").await;
    ensure(v == json!("{\"q\":\"hello\",\"focus\":\"q\"}"), format!("{v}; {}", trace_since(mark)))?;
    Ok(format!("typed \"hello\" while the copy was shown: {v}"))
}

/// 비밀번호 칸으로 향한 글자는 어디에도 옮기지 않는다.
async fn revive_never_types_into_a_password_field(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (id, url, mark) = controls_copy(&e, "k=c6", 500).await?;
    let (x, y) = at(1810);
    e.click(&id, x, y).await;
    e.press_keys(&id, "s3cret").await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(1200).await;
    let v = e.eval(&id, "JSON.stringify({pw:document.getElementById('pw').value,q:document.getElementById('q').value})").await;
    ensure(v == json!("{\"pw\":\"\",\"q\":\"\"}"), format!("secret text was replayed: {v}; {}", trace_since(mark)))?;
    Ok(format!("nothing typed toward the password field was replayed: {v}"))
}

/// 문서를 처음 누른 뒤 열린 shadow root 안에 생긴 비밀번호 칸은, 그 칸이 한 번도 눌리거나 친 적 없이 "보기" 단추가 `type`을 `text`로 바꿔도 비밀번호 칸으로 남는다
/// (그 뒤에 친 글이 서명으로만 기록되고 그대로 적히지 않는다). 단추가 shadow root 안에 있든 밖에서 끼워졌든(slot) 그 누름의 경로에 칸의 shadow root가 있다. 변형 c는 다른 컴포넌트의 체크박스를 스페이스로 켠다.
/// 변형 d는 다 불러온 뒤 들어온 컴포넌트 안에 따로 넣은 칸을, 경로에 그 칸의 shadow root가 없는 문서의 단추로 그 문서의 첫 누름에 보인다(문서를 훑지 않고 지켜본 shadow root로 찾는다).
async fn a_late_shadow_password_field_stays_a_password_after_its_reveal_button(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("pw-late-shadow.html").await;
    let s = e.session(&a).await;
    e.ctl.activate(&a).await.map_err(err)?;
    // 문서의 첫 누름(`takeAct`가 그때 있는 모든 칸을 적는다)을 먼저 보낸 뒤에 칸을 만든다
    e.click(&a, 700.0, 300.0).await;
    e.eval(&a, "build()").await;
    ensure(e.eval(&a, "document.title").await == json!("built"), "the fixture did not build its fields")?;
    let mut seen = Vec::new();
    for (name, top) in [("a", 20.0), ("b", 120.0)] {
        // 누르는 것은 "보기" 단추뿐이다(칸은 누르지 않는다): 칸을 누르면 그 누름이 칸을 먼저 적어 버린다
        e.click(&a, 20.0 + 260.0, top + 15.0).await;
        let host = format!("document.getElementById('host-{name}').shadowRoot.querySelector('input')");
        ensure(e.eval(&a, &format!("{host}.type")).await == json!("text"), format!("variant {name}: the reveal button did not turn the field into text"))?;
        e.eval(&a, &format!("{host}.focus()")).await;
        e.type_text(&a, "hunter2xyz").await;
        ensure(e.eval(&a, &format!("{host}.value")).await == json!("hunter2xyz"), format!("variant {name}: the text did not reach the field"))?;
        let last = tabripple_core::page::eval_top(&e.cdp, &s, &a, &format!("String(globalThis.__trLast.get({host}))")).await.map_err(err)?;
        let last = last.as_str().unwrap_or_default().to_string();
        ensure(last.starts_with("pw:10:") && !last.contains("hunter2"), format!("variant {name}: the typed value was recorded as {last}"))?;
        seen.push(format!("{name}: {last}"));
    }
    // C: 직전에 누른 직후 다른 컴포넌트에 만든 칸을, 네이티브 체크박스를 스페이스(키보드)로 켜서 보인다: 그 키가 `type`을 바꾸기 전에 칸을 적어 둔다
    e.click(&a, 700.0, 300.0).await;
    e.eval(&a, "buildC()").await;
    ensure(e.eval(&a, "document.title").await == json!("built-c"), "the fixture did not build variant c")?;
    let host = "document.getElementById('host-c').shadowRoot.querySelector('input')";
    e.eval(&a, "document.getElementById('host-c-box').shadowRoot.querySelector('input').focus()").await;
    let s2 = e.session(&a).await;
    for kind in ["keyDown", "keyUp"] {
        let mut p = json!({ "type": kind, "key": " ", "code": "Space", "windowsVirtualKeyCode": 32 });
        if kind == "keyDown" {
            p["text"] = json!(" ");
        }
        e.cdp.page(&s2, "Input.dispatchKeyEvent", p).await.map_err(err)?;
    }
    ensure(wait_for(3000, || async { e.eval(&a, &format!("{host}.type")).await == json!("text") }).await, "variant c: Space on the checkbox did not turn the field into text")?;
    e.eval(&a, &format!("{host}.focus()")).await;
    e.type_text(&a, "hunter2xyz").await;
    ensure(e.eval(&a, &format!("{host}.value")).await == json!("hunter2xyz"), "variant c: the text did not reach the field")?;
    let last = tabripple_core::page::eval_top(&e.cdp, &s, &a, &format!("String(globalThis.__trLast.get({host}))")).await.map_err(err)?;
    let last = last.as_str().unwrap_or_default().to_string();
    ensure(last.starts_with("pw:10:") && !last.contains("hunter2"), format!("variant c: the typed value was recorded as {last}"))?;
    seen.push(format!("c: {last}"));
    // D: 새 문서(아직 아무도 누르지 않았다)에 다 불러온 뒤 컴포넌트를 넣고, 그 안에 따로 비밀번호 칸 컴포넌트를 넣는다. 문서의 첫 누름이 문서의 "보기" 단추다
    let d = e.open("pw-late-shadow.html?d").await;
    let sd = e.session(&d).await;
    e.ctl.activate(&d).await.map_err(err)?;
    e.eval(&d, "buildD()").await;
    e.eval(&d, "buildD2()").await;
    ensure(e.eval(&d, "document.title").await == json!("built-d2"), "the fixture did not build variant d")?;
    let host = "document.getElementById('host-d-outer').shadowRoot.querySelector('.inner').shadowRoot.querySelector('input')";
    e.click(&d, 300.0, 335.0).await;
    ensure(e.eval(&d, &format!("{host}.type")).await == json!("text"), "variant d: the reveal button did not turn the field into text")?;
    e.eval(&d, &format!("{host}.focus()")).await;
    e.type_text(&d, "hunter2xyz").await;
    ensure(e.eval(&d, &format!("{host}.value")).await == json!("hunter2xyz"), "variant d: the text did not reach the field")?;
    let last = tabripple_core::page::eval_top(&e.cdp, &sd, &d, &format!("String(globalThis.__trLast.get({host}))")).await.map_err(err)?;
    let last = last.as_str().unwrap_or_default().to_string();
    ensure(last.starts_with("pw:10:") && !last.contains("hunter2"), format!("variant d: the typed value was recorded as {last}"))?;
    seen.push(format!("d: {last}"));
    // E: 처음부터 있던 요소에 늦게 붙인 shadow root(노드 추가 기록이 없다)는 그 뒤 문서가 바뀌고 한동안(2초 안팎) 놀 때 훑어 찾는다
    let g = e.open("pw-late-shadow.html?e").await;
    let sg = e.session(&g).await;
    e.ctl.activate(&g).await.map_err(err)?;
    e.eval(&g, "buildE()").await;
    e.eval(&g, "buildE2()").await;
    ensure(e.eval(&g, "document.title").await == json!("built-e2"), "the fixture did not build variant e")?;
    sleep(3500).await;
    let host = "document.getElementById('host-e').shadowRoot.querySelector('input')";
    e.click(&g, 300.0, 395.0).await;
    ensure(e.eval(&g, &format!("{host}.type")).await == json!("text"), "variant e: the reveal button did not turn the field into text")?;
    e.eval(&g, &format!("{host}.focus()")).await;
    e.type_text(&g, "hunter2xyz").await;
    ensure(e.eval(&g, &format!("{host}.value")).await == json!("hunter2xyz"), "variant e: the text did not reach the field")?;
    let last = tabripple_core::page::eval_top(&e.cdp, &sg, &g, &format!("String(globalThis.__trLast.get({host}))")).await.map_err(err)?;
    let last = last.as_str().unwrap_or_default().to_string();
    ensure(last.starts_with("pw:10:") && !last.contains("hunter2"), format!("variant e: the typed value was recorded as {last}"))?;
    seen.push(format!("e: {last}"));
    Ok(format!("a revealed late shadow password field is still recorded as a signature only ({})", seen.join(", ")))
}

/// 덮개가 올라가 있는 동안(본문이 늦게 온다) 한 눌림과 글자도 이어진다.
async fn revive_keeps_input_made_under_the_cover(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 150).await;
    let (id, url, mark) = controls_copy(&e, "k=c7&shift=40", 2500).await?;
    ensure(wait_for(10_000, || async { e.url_of(&id).await == url }).await, "the live page never committed")?;
    ensure(e.eval(&id, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up")?;
    let (x, y) = at(1510);
    e.click(&id, x, y).await;
    let (x, y) = at(1750);
    e.click(&id, x, y).await;
    e.press_keys(&id, "abc").await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(1500).await;
    let r = counters(&e, &id).await;
    let v = e.eval(&id, "document.getElementById('q').value").await;
    ensure(r["b1"] == 1 && v == json!("abc"), format!("counters {r}, q {v}; {}", trace_since(mark)))?;
    Ok(format!("under the cover: Like clicked once ({r}) and \"abc\" typed into the search box"))
}

/// 복사본 위의 평범한 링크는 크롬처럼 진짜 페이지에서 간다(`copy_link`): 되살린 문서에 그 링크가 나타나는 대로 그 링크를 누르고, 그 문서를 Referer로 같은 사이트 요청이
/// 나간다. 링크 뒤의 자원까지 다 불러오기(덮개를 걷는 때)는 기다리지 않는다. 본문이 2.5초 늦게 오는 페이지라 링크도 그만큼 늦게 나타난다
/// (예전에는 복사본에서 바로 갔다: 다른 사이트에서 Referer 없이 온 요청이었다).
async fn revive_follows_a_plain_link_from_the_live_page(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (id, url, _) = controls_copy(&e, "k=c8", 2500).await?;
    let (x, y) = at(1450);
    let n0 = support::requests("plain.html").len();
    let t0 = Instant::now();
    e.click(&id, x, y).await;
    ensure(wait_for(8000, || async { e.url_of(&id).await == e.orig("plain.html?from-link") }).await, format!("the link did not open: {}", e.url_of(&id).await))?;
    let ms = t0.elapsed().as_millis();
    ensure(ms < 4500, format!("took {ms} ms"))?;
    let r = support::requests("plain.html").into_iter().skip(n0).find(|r| r.query == "from-link").unwrap_or_default();
    ensure(r.referer.as_deref() == Some(url.as_str()) && r.site.as_deref() == Some("same-origin"), format!("the link did not go from the live page: {r:?}"))?;
    Ok(format!("link followed from the live page in {ms} ms while the page body takes 2500 ms (Referer {:?}, {:?})", r.referer, r.site))
}

/// 프레임 안 링크를 누른 복사본: 되살린 문서에서 프레임 위에 띠가 끼어 프레임이 밀려도(같은 주소의 프레임 문서가 하나뿐이다) 그 프레임의 링크를 누른다.
/// 자리로만 가리면 밀린 프레임을 다른 프레임으로 보고 눌림을 버렸다(`copy_link`의 `inRecordedFrame`).
async fn revive_follows_a_frame_link_after_a_banner_pushed_the_frame_down(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (id, url, mark) = page_copy(&e, "frame-shift.html", "k=fs&ins=1", 500).await?;
    // 스크롤 1400에서 프레임(위 1440) 안의 링크(프레임 안 20px 아래, 왼쪽 20px)
    e.click(&id, 95.0, 73.0).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    let moved = wait_for(8000, || async { e.eval(&id, "frames[0].location.pathname+frames[0].location.search").await == json!("/plain.html?from-frame") }).await;
    let at = e.eval(&id, "frames[0].location.pathname+frames[0].location.search").await;
    ensure(moved && e.url_of(&id).await == url, format!("the frame is at {at}, the tab at {}; {}", e.url_of(&id).await, trace_since(mark)))?;
    Ok(format!("the frame link was followed in its frame ({at}) although a banner pushed the frame down on the live page"))
}

/// 다른 문서로 가지 않는 링크("More", 빈 주소)가 되살린 문서에서 3초 동안 동결 때 자리에서 100px 떨어져 있다가 제자리로 와도 눌린다
/// (자리를 잡는 중인 링크를 `LATE_RENDER`(1.5초)에서 버리지 않고 `SCRIPTED_WAIT`(6초)까지 본다). HTML 복사본의 링크 눌림이다.
async fn revive_waits_for_a_local_link_that_is_still_settling(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let url = e.fx.url("slow/link-settle.html?ms=0&k=ls&settle=1");
    let id = e.open_url(&url).await;
    ensure(wait_for(10_000, || async { e.eval(&id, "!!window.R").await == json!(true) }).await, "the page did not load")?;
    e.eval(&id, "scrollTo(0,1400)").await;
    sleep(500).await;
    frozen_info(&e.freeze_after_hiding(&id).await)?;
    e.ctl.activate(&id).await.map_err(err)?;
    let html_copy = "document.readyState === 'complete' && !!document.querySelector('base[href]')";
    let mut opened = false;
    for _ in 0..10 {
        if wait_for(2000, || async { e.eval(&id, html_copy).await == json!(true) }).await {
            opened = true;
            break;
        }
        e.eval(&id, "location.reload()").await;
    }
    ensure(opened, format!("the copy never opened as the html copy: {}", e.url_of(&id).await))?;
    sleep(800).await;
    e.click_at(&id, "(() => { const r = document.getElementById('more').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()").await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, format!("never revived: {}", trace_since(mark)))?;
    ensure(wait_for(9000, || async { counters(&e, &id).await["more"] == json!(1) }).await, format!("the link was not pressed: {}; {}", counters(&e, &id).await, trace_since(mark)))?;
    sleep(1500).await;
    let r = counters(&e, &id).await;
    ensure(r["more"] == json!(1), format!("counters {r}"))?;
    Ok(format!("the settling link was pressed once: {r}"))
}

/// HTML 복사본에서 초점을 둔 줄 바꿈 링크를 Enter로 누르면 그 링크를 누른 것이다: 그 링크의 상자 가운데는 줄 사이 빈틈이고 거기에 같은 주소의 새 탭 링크가 있어도
/// (상자 가운데를 보내면 그 링크로 맞춰 새 탭으로 열었다) 첫 줄 사각형의 가운데를 보내므로 같은 탭에서 간다.
async fn enter_on_a_wrapped_html_copy_link_follows_that_link_not_a_twin_in_its_gap(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (id, _) = html_copy_of(&e, "wrapped-twin.html").await?;
    let before = e.ctl.list_tabs().len();
    ensure(e.eval(&id, "document.getElementById('w').getClientRects().length").await == json!(2), "the link does not wrap over two lines")?;
    e.eval(&id, "document.getElementById('w').focus()").await;
    e.press_named_key(&id, "Enter", 13).await;
    let want = e.orig("plain.html?from-wrap");
    ensure(wait_for(10_000, || async { e.url_of(&id).await == want }).await, format!("the tab did not go to the link: {}; tabs {:?}", e.url_of(&id).await, e.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;
    sleep(800).await;
    ensure(e.ctl.list_tabs().len() == before, format!("another tab was opened: {:?}", e.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;
    Ok("Enter on the wrapped link went to its address in the same tab".into())
}

/// `rows.html`(줄마다 같은 이름의 Delete·Star 단추)의 복사본에서 맨 윗줄 A의 단추(`x`: Delete 150, Star 300)를 누르고 되살린 뒤의 카운터.
/// `qs`에 `ins=1`이면 되살린 문서의 맨 위에 새 줄 X가 끼어 모든 줄이 한 칸 밀린다.
async fn click_row_button(e: &Env, qs: &str, k: &str, x: f64) -> Result<(Value, String), String> {
    let (id, url, mark) = page_copy(e, "rows.html", &format!("k={k}&{qs}"), 500).await?;
    e.click(&id, x, 130.0).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(e, &id, &url).await }).await, "never revived")?;
    sleep(1200).await;
    Ok((counters(e, &id).await, trace_since(mark)))
}

/// 목록 맨 위에 새 줄이 끼어 줄이 밀려도 눌림은 같은 줄의 단추로 간다(경로·자리가 아니라 줄의 내용으로 가린다). 끼어든 줄의 단추는 눌리지 않는다.
async fn revive_clicks_the_same_row_after_the_list_was_reordered(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (r, t) = click_row_button(&e, "ins=1", "row1", 300.0).await?;
    ensure(r["star"] == json!(["A"]) && r["del"] == json!([]), format!("the click went to the wrong row: {r}; {t}"))?;
    // 줄이 그대로이면 그대로 그 줄의 단추다
    let (r, t) = click_row_button(&e, "", "row2", 300.0).await?;
    ensure(r["star"] == json!(["A"]), format!("the plain case was not replayed: {r}; {t}"))?;
    // 줄마다 자리 번호(`data-index`)가 붙은 목록: 번호가 같은 X를 A로 알면 안 된다
    let (r, t) = click_row_button(&e, "ins=1&idx=1", "row3", 300.0).await?;
    ensure(r["star"] == json!(["A"]), format!("the click did not go to row A (X took over A's position number): {r}; {t}"))?;
    // 글자가 똑같은 두 줄(A, B)에서 B의 Star를 눌렀는데 되살린 문서에서 B가 사라졌다: 남은 A를 누르지 않는다
    let (id, url, mark) = page_copy(&e, "rows.html", "k=row4&twin=1&gone=1", 500).await?;
    e.click(&id, 300.0, 190.0).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(1200).await;
    let r = counters(&e, &id).await;
    ensure(r["star"] == json!([]), format!("a twin row's click went to the remaining row: {r}; {}", trace_since(mark)))?;
    Ok(format!("a new row X was inserted above A: Star on A went to A, not X ({r})"))
}

/// 줄마다 있는 Delete도 사용자가 누른 그 줄의 것으로 확신하면 그 줄에서만 누른다(줄이 밀렸든 그대로든). 끼어든 줄의 Delete는 누르지 않는다.
async fn revive_replays_a_delete_click_on_the_same_row_only(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (r, t) = click_row_button(&e, "ins=1", "del1", 150.0).await?;
    ensure(r["del"] == json!(["A"]), format!("the Delete click on a reordered list did not go to row A only: {r}; {t}"))?;
    let (r, t) = click_row_button(&e, "", "del2", 150.0).await?;
    ensure(r["del"] == json!(["A"]), format!("the Delete click on an untouched list did not go to row A: {r}; {t}"))?;
    // 자리가 그대로인 'Delete account'
    let (r, t) = click_on_copy_then_counters(&e, "", 1870, "del3").await?;
    ensure(r["del"] == 1, format!("a Delete button that did not move was not clicked: {r}; {t}"))?;
    Ok(format!("Delete clicks went to the row the user clicked (reordered rows, plain rows) and the unmoved button: {r}"))
}

/// `dialog.html`(로그아웃 확인 상자)의 복사본에서 위쪽이 `top`인 단추를 누르고 되살린 뒤의 카운터.
async fn click_dialog_button(e: &Env, qs: &str, top: i64) -> Result<(Value, String), String> {
    let (id, url, mark) = page_copy(e, "dialog.html", qs, 500).await?;
    let (x, y) = at(top);
    e.click(&id, x, y).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(e, &id, &url).await }).await, "never revived")?;
    sleep(1200).await;
    Ok((counters(e, &id).await, trace_since(mark)))
}

/// 이름으로 누를지 따지지 않는다: 로그아웃 확인 상자의 "취소"·"신뢰 및 로그아웃"·"로그아웃"·"주문 취소", 상자 밖의 "Cancel",
/// 되살린 문서에서 상자 표지가 없어진 "취소"도 같은 단추로 확신하면 되살린 페이지에서 한 번 누른다.
/// (양식의 전송 단추가 된 "취소"는 종류가 바뀐 다른 단추다: `revive_does_not_click_a_button_whose_type_or_form_changed`)
async fn revive_replays_a_click_whatever_its_label(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let cases = [
        ("k=dc1", 1570, "cancel"),
        ("k=dc2", 1510, "trust"),
        ("k=dc3", 1630, "logout"),
        ("k=dc4", 1690, "order"),
        ("k=dc5", 1750, "out"),
        ("k=dc6&nodlg=1", 1570, "cancel"),
    ];
    for (qs, top, what) in cases {
        let (r, t) = click_dialog_button(&e, qs, top).await?;
        let others: i64 = ["cancel", "trust", "logout", "order", "out", "login"].iter().filter(|k| **k != what).map(|k| r[*k].as_i64().unwrap_or(0)).sum();
        ensure(r[what] == 1 && others == 0 && t.contains("replayed a click"), format!("{qs}: {what} was not clicked once: {r}; {t}"))?;
    }
    Ok("취소, 신뢰 및 로그아웃, 로그아웃, 주문 취소, an outside Cancel, and a 취소 that left the dialog were each clicked once on the live page".into())
}

/// 단추의 type이나 딸린 양식이 되살린 문서에서 바뀌었으면 다른 단추다(누르면 동결 때와 다른 일이 된다): 누르지 않는다.
/// 일반 단추였던 "취소"가 양식의 전송 단추가 됐다, 전송 단추였던 "로그인"이 일반 단추가 됐다, "로그인"이 다른 양식에 딸렸다. 그대로면 누른다.
async fn revive_does_not_click_a_button_whose_type_or_form_changed(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (r, t) = click_dialog_button(&e, "k=bt1", 1930).await?;
    ensure(r["lbtn"] == 1 && r["login"] == 1, format!("the unchanged 로그인 button was not clicked once: {r}; {t}"))?;
    for (qs, top, what) in [("k=bt2&sub=1", 1570, "cancel"), ("k=bt3&unsub=1", 1930, "lbtn"), ("k=bt4&otherform=1", 1930, "lbtn")] {
        let (r, t) = click_dialog_button(&e, qs, top).await?;
        ensure(r[what] == 0 && r["login"] == 0 && t.contains("button type or form changed"), format!("{qs}: {what} was clicked although its type or form changed: {r}; {t}"))?;
    }
    Ok("unchanged 로그인: clicked once; 취소 that became a submit button, 로그인 that became a plain button or moved to another form: not clicked".into())
}

/// 하나뿐인 단추도 동결 때 놓인 줄을 알았으면 같은 줄일 때만 누른다: 줄 A가 사라지고 그 자리에 줄 B만 남았으면(글자로 알아본 줄, 레코드 키로 알아본 줄)
/// B의 Delete를 누르지 않는다. 줄이 그대로면 누른다.
async fn revive_does_not_click_a_unique_control_on_another_row(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (r, t) = click_row_button(&e, "one=1", "u1", 150.0).await?;
    ensure(r["del"] == json!(["A"]), format!("the Delete on the only row was not clicked: {r}; {t}"))?;
    let (r, t) = click_row_button(&e, "one=1&key=1", "u2", 150.0).await?;
    ensure(r["del"] == json!(["A"]), format!("the Delete on the only keyed row was not clicked: {r}; {t}"))?;
    for (qs, k) in [("one=1&swap=1", "u3"), ("one=1&swap=1&key=1", "u4")] {
        let (r, t) = click_row_button(&e, qs, k, 150.0).await?;
        ensure(r["del"] == json!([]) && r["star"] == json!([]) && t.contains("another row"), format!("{qs}: a click went to row B that took A's place: {r}; {t}"))?;
    }
    Ok("the only row A: Delete clicked on A; A replaced by B in the same slot (by text, by data-id): nothing clicked".into())
}

/// 해시로 화면을 고르는 앱: 복사본은 `#/orders/A`의 화면인데 되살린 앱이 `#/orders/B`로 길을 바꿨으면 눌림을 버린다(같은 자리의 하나뿐인 단추라도).
/// 길이 그대로면 누른다.
async fn revive_drops_clicks_when_the_hash_route_changed(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let mut seen = Vec::new();
    for (k, next) in [("hr1", false), ("hr2", true)] {
        let qs = format!("k={k}{}#/orders/A", if next { "&next=1" } else { "" });
        let (id, url, mark) = page_copy(&e, "hash-route.html", &qs, 500).await?;
        let (x, y) = at(1510);
        e.click(&id, x, y).await;
        let want_url = if next { url.replace("#/orders/A", "#/orders/B") } else { url.clone() };
        ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &want_url).await }).await, format!("{k}: never revived at {want_url}: {}", e.url_of(&id).await))?;
        sleep(1200).await;
        let r = counters(&e, &id).await;
        let t = trace_since(mark);
        if next {
            ensure(r["cancel"] == json!([]) && t.contains("dropped (page differs"), format!("{k}: a click on order A went to order B: {r}; {t}"))?;
        } else {
            ensure(r["cancel"] == json!(["A"]), format!("{k}: the click on the same route was not replayed: {r}; {t}"))?;
        }
        seen.push(format!("{k}: {}", r["cancel"]));
    }
    Ok(format!("same route: Cancel order clicked on A; route changed to B: nothing clicked ({})", seen.join(", ")))
}

/// 복사본(덮개)에서 친 키를 옮기지 못했으면(칸을 누르지 않고 Tab·글자·Esc를 쳤다, 칸에 친 글자가 다른 것을 눌러 버려졌다) 그 뒤의 눌림은
/// 전송 단추가 아니어도 하나도 누르지 않는다. 키가 아닌 것(윗글쇠)만 쳤으면 누른다.
async fn revive_does_not_click_after_keys_that_could_not_be_carried(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 150).await;
    let mut seen = Vec::new();
    // (k, 할 일, 누를 단추의 위쪽, 그 단추의 카운터, 눌려야 하는가)
    for (k, act, top, what, pressed) in [
        ("kt1", "tab-type", 1930, "lbtn", false),
        ("kt2", "field-type", 1750, "out", false),
        ("kt3", "escape", 1750, "out", false),
        ("kt4", "type", 1750, "out", false),
        ("kt5", "shift", 1750, "out", true),
    ] {
        let (id, url, mark) = page_copy(&e, "dialog.html", &format!("k={k}"), 2500).await?;
        ensure(wait_for(10_000, || async { e.url_of(&id).await == url }).await, "the live page never committed")?;
        ensure(e.eval(&id, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up")?;
        match act {
            "tab-type" => {
                e.press_named_key(&id, "Tab", 9).await;
                e.press_keys(&id, "abc").await;
            }
            "field-type" => {
                let (x, y) = at(1810);
                e.click(&id, x, y).await;
                e.press_keys(&id, "abc").await;
            }
            "escape" => e.press_named_key(&id, "Escape", 27).await,
            "type" => e.press_keys(&id, "x").await,
            _ => e.press_named_key(&id, "Shift", 16).await,
        }
        let (x, y) = at(top);
        e.click(&id, x, y).await;
        ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
        sleep(1500).await;
        let r = counters(&e, &id).await;
        let t = trace_since(mark);
        let want = i64::from(pressed);
        ensure(r[what] == want && r["login"] == 0, format!("{k} ({act}): {what} clicked {} time(s), want {want}: {r}; {t}", r[what]))?;
        if !pressed {
            ensure(t.contains("keyboard input on the copy that could not be carried"), format!("{k}: no reason logged: {t}"))?;
        }
        seen.push(format!("{k} {act}: {what}={}", r[what]));
    }
    Ok(format!("clicks after Tab+typing, typing in a field, Escape, typing with no field: not replayed; after Shift only: replayed ({})", seen.join(", ")))
}

/// 복사본(덮개)에서 양식 칸에 친 글자를 옮기지 못한 채(다른 것을 눌러 버려졌다, 비밀번호 칸에 쳤다) 누른 전송 단추는 누르지 않는다:
/// 사용자가 채운 것이 아닌 양식을 보내게 된다. 아무것도 치지 않고 누른 전송 단추는 누른다.
async fn revive_does_not_submit_a_form_without_the_text_typed_on_the_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 150).await;
    let mut seen = Vec::new();
    for (k, field) in [("lg1", Some(1810)), ("lg2", Some(1870)), ("lg3", None)] {
        let (id, url, mark) = page_copy(&e, "dialog.html", &format!("k={k}"), 2500).await?;
        ensure(wait_for(10_000, || async { e.url_of(&id).await == url }).await, "the live page never committed")?;
        ensure(e.eval(&id, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up")?;
        if let Some(top) = field {
            let (x, y) = at(top);
            e.click(&id, x, y).await;
            e.press_keys(&id, "abc").await;
        }
        let (x, y) = at(1930);
        e.click(&id, x, y).await;
        ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
        sleep(1500).await;
        let r = counters(&e, &id).await;
        let t = trace_since(mark);
        let want = if field.is_some() { 0 } else { 1 };
        ensure(r["login"] == want, format!("{k}: login submitted {} time(s), want {want}: {r}; {t}", r["login"]))?;
        if field.is_some() {
            ensure(t.contains("keyboard input on the copy that could not be carried"), format!("{k}: no reason logged: {t}"))?;
        }
        seen.push(format!("{k}: {}", r["login"]));
    }
    Ok(format!("typed into the account or password field then pressed 로그인: not submitted; pressed 로그인 alone: submitted ({})", seen.join(", ")))
}

/// 되살린 문서에서 칸이 비밀번호 칸이나 인증번호 칸으로 바뀌었으면 복사본에서 친 글자를 넣지 않는다.
async fn revive_never_types_into_a_field_that_became_sensitive(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let mut seen = Vec::new();
    for (label, qs) in [("password", "qpw=1"), ("otp", "qac=1"), ("labelledby", "qlbl=1")] {
        let (id, url, mark) = controls_copy(&e, &format!("k=sens-{label}&{qs}"), 500).await?;
        let (x, y) = at(1750);
        e.click(&id, x, y).await;
        e.press_keys(&id, "hello").await;
        ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
        sleep(1200).await;
        let v = e.eval(&id, "JSON.stringify({q:document.getElementById('q').value,q2:document.getElementById('q2').value,pw:document.getElementById('pw').value})").await;
        ensure(v == json!("{\"q\":\"\",\"q2\":\"\",\"pw\":\"\"}"), format!("{label}: text reached a sensitive field: {v}; {}", trace_since(mark)))?;
        seen.push(format!("{label}: {v}"));
    }
    Ok(format!("search box turned into a password / one-time-code field: nothing was typed ({})", seen.join(", ")))
}

/// 클릭한 칸의 초점이 되살린 문서에서 곧 다른 칸으로 옮겨 가면(검증 뒤 이동처럼) 글자는 어디에도 넣지 않는다.
async fn revive_does_not_type_after_the_focus_moved(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 0).await;
    let (id, url, mark) = controls_copy(&e, "k=fmove&qmove=1", 500).await?;
    let (x, y) = at(1750);
    e.click(&id, x, y).await;
    e.press_keys(&id, "hello").await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(1200).await;
    let v = e.eval(&id, "JSON.stringify({q:document.getElementById('q').value,q2:document.getElementById('q2').value,focus:document.activeElement&&document.activeElement.id})").await;
    ensure(v == json!("{\"q\":\"\",\"q2\":\"\",\"focus\":\"q2\"}"), format!("text went to another field: {v}; {}", trace_since(mark)))?;
    Ok(format!("focus moved from the search box to another box after the click: nothing was typed ({v})"))
}

/// 덮개 위에서 Tab을 치면 앞뒤 글자를 한 칸에 붙여 넣지 않는다(Tab 앞은 이 칸, 뒤는 다른 칸이다).
async fn revive_drops_typed_text_when_tab_is_pressed_under_the_cover(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 150).await;
    let (id, url, mark) = controls_copy(&e, "k=tabkey", 2500).await?;
    ensure(wait_for(10_000, || async { e.url_of(&id).await == url }).await, "the live page never committed")?;
    ensure(e.eval(&id, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true), "the cover is not up")?;
    let (x, y) = at(1750);
    e.click(&id, x, y).await;
    e.press_keys(&id, "ab").await;
    e.press_named_key(&id, "Tab", 9).await;
    e.press_keys(&id, "cd").await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(1500).await;
    let v = e.eval(&id, "JSON.stringify({q:document.getElementById('q').value,q2:document.getElementById('q2').value})").await;
    ensure(v == json!("{\"q\":\"\",\"q2\":\"\"}"), format!("text typed around a Tab was merged: {v}; {}", trace_since(mark)))?;
    Ok(format!("\"ab\" Tab \"cd\" under the cover: nothing was typed ({v})"))
}

/// 덮개 위에서 내려받는 링크를 누르면(새 문서가 오지 않는다) 덮개가 걷히고 페이지가 다시 입력을 받는다.
async fn revive_removes_the_cover_after_a_download_link(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 150).await;
    e.cdp.browser("Browser.setDownloadBehavior", json!({ "behavior": "deny" })).await.map_err(err)?;
    let (id, url, mark) = controls_copy(&e, "k=dl", 2500).await?;
    ensure(wait_for(10_000, || async { e.url_of(&id).await == url }).await, "the live page never committed")?;
    let cover = "!!document.querySelector('[style*=\"2147483647\"]')";
    ensure(e.eval(&id, cover).await == json!(true), "the cover is not up")?;
    let (x, y) = at(1990);
    e.click(&id, x, y).await;
    ensure(wait_for(12_000, || async { e.eval(&id, cover).await == json!(false) }).await, format!("the cover is still up after the download link; {}", trace_since(mark)))?;
    ensure(e.url_of(&id).await == url, "the tab left the page")?;
    // 페이지가 입력을 다시 받는다
    ensure(wait_for(5000, || async { e.eval(&id, "document.readyState").await == json!("complete") }).await, "the page did not finish loading")?;
    let pos = e.eval(&id, "(() => { const r = document.getElementById('b1').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2, h: innerHeight }; })()").await;
    ensure(pos["y"].as_f64().is_some_and(|y| y > 0.0 && y < pos["h"].as_f64().unwrap_or(0.0)), format!("the Like button is off screen: {pos}"))?;
    e.click(&id, pos["x"].as_f64().unwrap_or(0.0), pos["y"].as_f64().unwrap_or(0.0)).await;
    sleep(500).await;
    let r = counters(&e, &id).await;
    ensure(r["b1"] == 1, format!("a click after the download link did not reach the page: {r}"))?;
    Ok(format!("the cover came down after a download link and the page took a click again ({r})"))
}

/// 덮개는 컨트롤러가 걷지 않아도 페이지 안에서 정해진 시간이 지나면 스스로 사라진다(시험에서는 1.5초로 줄인다). 컨트롤러의 걷는 때(문서가 다 불러와지거나 4초)보다 먼저다.
async fn revive_cover_expires_in_the_page_by_itself(fx: &Arc<Fixtures>) -> Res {
    // SAFETY: 시험은 한 번에 하나만 돌고, 이 값은 덮개를 올리는 `prepare_cover`가 읽는다
    unsafe { std::env::set_var("TR_COVER_HARD_MS", "1500") };
    let r = async {
        let e = Env::new(fx, |s| s.dwell_revive_ms = 150).await;
        let (id, url, _) = controls_copy(&e, "k=hard", 12_000).await?;
        ensure(wait_for(10_000, || async { e.url_of(&id).await == url }).await, "the live page never committed")?;
        let cover = "!!document.querySelector('[style*=\"2147483647\"]')";
        ensure(e.eval(&id, cover).await == json!(true), "the cover is not up")?;
        let t0 = Instant::now();
        ensure(wait_for(3000, || async { e.eval(&id, cover).await == json!(false) }).await, "the cover did not expire by itself")?;
        Ok(format!("the cover was up while the body was held back and went away by itself after {} ms", t0.elapsed().as_millis()))
    }
    .await;
    unsafe { std::env::remove_var("TR_COVER_HARD_MS") };
    r
}

/// 화면 비교용으로 줄인 회색조 그림(96x96).
fn gray_grid(png: &[u8]) -> Option<image::GrayImage> {
    let img = image::load_from_memory(png).ok()?;
    Some(image::imageops::resize(&img.to_luma8(), 96, 96, image::imageops::FilterType::Triangle))
}

/// 두 화면의 평균 밝기 차이(0~255). 같은 화면이면 0에 가깝다.
fn frame_diff(a: &[u8], b: &[u8]) -> f64 {
    match (gray_grid(a), gray_grid(b)) {
        (Some(a), Some(b)) => a.pixels().zip(b.pixels()).map(|(p, q)| u64::from(p.0[0].abs_diff(q.0[0]))).sum::<u64>() as f64 / (96.0 * 96.0),
        _ => 99.0,
    }
}

/// 첫 응답에 본문이 든 페이지(`controls.html`은 `<!--split-->` 앞에 제목과 색 블록이 있다)를 되살려도, 덮개 그림이 풀리기 전의 첫 그림(맨 위 화면)이 한 프레임도 비치지 않는다.
/// 크로미움이 화면에 내보낸 프레임을 모두 받아(`Page.startScreencast`) 자리 잡은 진짜 페이지와 견준다. 고치기 전에는 커밋 직후 맨 위 화면 한 프레임(차이 13.5)이 나왔다.
async fn revive_shows_no_frame_of_the_page_before_the_cover_is_drawn(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 150).await;
    let url = e.fx.url("slow/controls.html?ms=900&k=frames");
    let id = e.open_url(&url).await;
    ensure(wait_for(10_000, || async { e.eval(&id, "!!window.R").await == json!(true) }).await, "controls page did not load")?;
    e.eval(&id, "scrollTo(0,1400)").await;
    sleep(500).await;
    frozen_info(&e.freeze_after_hiding(&id).await)?;
    // 보이는 동안 화면에 나간 프레임(시각, PNG)
    let s = e.session(&id).await;
    let frames: Arc<std::sync::Mutex<Vec<(u128, Vec<u8>)>>> = Default::default();
    let t0 = Instant::now();
    let mut rx = e.cdp.subscribe();
    let (cdp, sess, fr) = (e.cdp.clone(), s.clone(), frames.clone());
    let cast = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) if ev.method == "Page.screencastFrame" && ev.session.as_deref() == Some(sess.as_str()) => {
                    if let Ok(b) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, ev.params["data"].as_str().unwrap_or("")) {
                        fr.lock().unwrap().push((t0.elapsed().as_millis(), b));
                    }
                    let _ = cdp.page(&sess, "Page.screencastFrameAck", json!({ "sessionId": ev.params["sessionId"] })).await;
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
    });
    e.cdp.page(&s, "Page.startScreencast", json!({ "format": "png", "everyNthFrame": 1 })).await.map_err(err)?;
    e.ctl.activate(&id).await.map_err(err)?;
    ensure(wait_for(15_000, || async { revived_and_uncovered(&e, &id, &url).await }).await, "never revived")?;
    sleep(2000).await;
    let fin = e.cdp.page(&s, "Page.captureScreenshot", json!({ "format": "png" })).await.map_err(err)?;
    let fin = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, fin["data"].as_str().unwrap_or("")).map_err(err)?;
    let _ = e.cdp.page(&s, "Page.stopScreencast", json!({})).await;
    cast.abort();
    let frames = frames.lock().unwrap().clone();
    ensure(e.scroll_y(&id).await == 1400, "the live page is not at the copy's place")?;
    // 복사본이 제자리에 처음 보인 프레임부터는 모두 자리 잡은 진짜 페이지와 같아야 한다(덮개는 복사본 화면이고 복사본은 그 페이지다)
    let diffs: Vec<(u128, f64)> = frames.iter().map(|(at, b)| (*at, frame_diff(b, &fin))).collect();
    let first = diffs.iter().position(|(_, d)| *d < 1.0).ok_or_else(|| format!("the copy never showed: {diffs:?}"))?;
    let worst = diffs[first..].iter().cloned().fold((0, 0.0f64), |a, b| if b.1 > a.1 { b } else { a });
    let shown: Vec<String> = diffs.iter().map(|(at, d)| format!("{at}:{d:.1}")).collect();
    ensure(worst.1 < 6.0, format!("a frame unlike the copy showed during the revive at {} ms (diff {:.1}); frames (ms:diff) {}", worst.0, worst.1, shown.join(" ")))?;
    Ok(format!("{} frames from the copy to the settled live page, worst diff {:.1}", diffs.len() - first, worst.1))
}

/// 탭이 화면에 내보낸 프레임을 모두 받는다(`Page.startScreencast`, 크로미움이 그린 프레임이다: 화면을 녹화하지 않는다). `stop`이 (ms, PNG) 목록을 돌려준다.
struct FrameLog {
    sess: String,
    frames: Arc<std::sync::Mutex<Vec<(u128, Vec<u8>)>>>,
    task: tokio::task::JoinHandle<()>,
}

impl FrameLog {
    async fn start(e: &Env, id: &str) -> Result<FrameLog, String> {
        let sess = e.session(id).await;
        let frames: Arc<std::sync::Mutex<Vec<(u128, Vec<u8>)>>> = Default::default();
        let t0 = Instant::now();
        let mut rx = e.cdp.subscribe();
        let (cdp, s, fr) = (e.cdp.clone(), sess.clone(), frames.clone());
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) if ev.method == "Page.screencastFrame" && ev.session.as_deref() == Some(s.as_str()) => {
                        if let Ok(b) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, ev.params["data"].as_str().unwrap_or("")) {
                            fr.lock().unwrap().push((t0.elapsed().as_millis(), b));
                        }
                        let _ = cdp.page(&s, "Page.screencastFrameAck", json!({ "sessionId": ev.params["sessionId"] })).await;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
        });
        e.cdp.page(&sess, "Page.startScreencast", json!({ "format": "png", "everyNthFrame": 1 })).await.map_err(err)?;
        Ok(FrameLog { sess, frames, task })
    }

    async fn stop(self, e: &Env) -> Vec<(u128, Vec<u8>)> {
        let _ = e.cdp.page(&self.sess, "Page.stopScreencast", json!({})).await;
        self.task.abort();
        self.frames.lock().unwrap().clone()
    }
}

async fn screenshot(e: &Env, id: &str) -> Result<Vec<u8>, String> {
    let s = e.session(id).await;
    let v = e.cdp.page(&s, "Page.captureScreenshot", json!({ "format": "png" })).await.map_err(err)?;
    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, v["data"].as_str().unwrap_or("")).map_err(err)
}

/// 화면이 거의 한 색(흰 화면·빈 문서)인가: 줄인 회색조 그림의 밝기 편차가 아주 작다.
fn is_blank(png: &[u8]) -> bool {
    let Some(g) = gray_grid(png) else { return false };
    let n = (96 * 96) as f64;
    let mean = g.pixels().map(|p| f64::from(p.0[0])).sum::<f64>() / n;
    let var = g.pixels().map(|p| (f64::from(p.0[0]) - mean).powi(2)).sum::<f64>() / n;
    var.sqrt() < 4.0
}

/// 바꾸는 동안 화면에 나간 프레임을 이름 붙여 센다. `fin`: 자리 잡은 복사본, `top`: 같은 페이지의 맨 위 화면.
/// 이름: `final`(자리 잡은 복사본과 같다), `blank`(한 색 화면), `top`(맨 위 화면), `other`(그 밖: 그림이 덜 그려졌거나 다른 자리).
/// 돌려주는 것: (프레임마다 (ms, 이름, 자리 잡은 화면과의 차이), 이름이 바뀐 차례를 줄인 것).
fn label_frames(frames: &[(u128, Vec<u8>)], fin: &[u8], top: &[u8]) -> (Vec<(u128, &'static str, f64)>, Vec<&'static str>) {
    let labeled: Vec<(u128, &'static str, f64)> = frames
        .iter()
        .map(|(at, b)| {
            let d = frame_diff(b, fin);
            let name = if d < 2.0 {
                "final"
            } else if is_blank(b) {
                "blank"
            } else if frame_diff(b, top) < 2.0 {
                "top"
            } else {
                "other"
            };
            (*at, name, d)
        })
        .collect();
    let mut seq: Vec<&'static str> = Vec::new();
    for (_, n, _) in &labeled {
        if seq.last() != Some(n) {
            seq.push(n);
        }
    }
    (labeled, seq)
}

/// `TR_FRAMES_DIR`가 있으면 프레임을 `<폴더>/<경우>/`에 이름과 함께 남긴다(눈으로 보려고).
fn save_frames(case: &str, frames: &[(u128, Vec<u8>)], labeled: &[(u128, &'static str, f64)], refs: &[(&str, &[u8])]) {
    let Ok(dir) = std::env::var("TR_FRAMES_DIR") else { return };
    let dir = PathBuf::from(dir).join(case);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    for (i, ((at, b), (_, name, d))) in frames.iter().zip(labeled).enumerate() {
        let _ = std::fs::write(dir.join(format!("{i:03}-{at:05}ms-{name}-{d:.1}.png")), b);
    }
    for (name, b) in refs {
        let _ = std::fs::write(dir.join(format!("ref-{name}.png")), b);
    }
}

/// 바꾸는 동안의 프레임 요약: 이름이 바뀐 차례와 프레임마다의 (ms:이름:차이).
fn frames_summary(labeled: &[(u128, &'static str, f64)], seq: &[&str]) -> String {
    let each: Vec<String> = labeled.iter().map(|(at, n, d)| format!("{at}:{n}:{d:.1}")).collect();
    format!("sequence [{}] over {} frames ({})", seq.join(" > "), labeled.len(), each.join(" "))
}

/// 보이는 탭이 진짜 페이지에서 복사본으로 바뀔 때(앱이 오래 뒤에 있는 동안의 동결) 화면에 나간 프레임에 흰 화면·맨 위 화면·덜 그려진 화면이 하나도 없다.
/// 사용자는 원래 페이지를 보다가 같은 자리의 복사본을 한 번에 본다. 크로미움이 화면에 내보낸 프레임을 모두 받아(`Page.startScreencast`) 자리 잡은 복사본과 견준다.
/// 고치기 전에는 커밋 뒤 흰 화면, 맨 위 화면이 차례로 비친 다음 저장 위치로 뛰었다.
/// 앱의 창 추적 대신 정해 둔 답을 주는 곳(`tabs::OnScreenSource`): 시험이 창이 화면에 보이는지를 정한다.
struct FixedOnScreen(Option<bool>);

impl tabripple_core::tabs::OnScreenSource for FixedOnScreen {
    fn on_screen(&self, _target: &str) -> std::pin::Pin<Box<dyn Future<Output = Option<bool>> + Send>> {
        let v = self.0;
        Box::pin(async move { v })
    }
}

/// 동결 화면 문서에 든 전체 페이지 타일 그림 수(`<id>/t<n>`).
const TILE_IMGS: &str = "[...document.images].filter((i) => /\\/t[0-9]+$/.test(i.getAttribute('src') || '')).length";

/// 앱이 뒤에 있는 동안 보이는 탭을 얼린다. `hybrid`: HTML 복사본 재료도 모으는 제품 기본 설정(재료 모으기도 살아 있는 탭을 찍는다).
/// `screen`: 앱의 창 추적이 주는 답(`None`이면 창 추적이 없다: 화면에 있는 것으로 본다).
/// 창이 화면에 보이면 바뀌는 동안의 프레임이 모두 복사본과 같고 복사본은 지금 화면 그림 하나다. 창이 가려졌으면(`Some(false)`) 숨은 탭처럼 페이지 전체를 찍는다.
async fn visible_freeze(fx: &Arc<Fixtures>, hybrid: bool, screen: Option<bool>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto = true;
        s.grace_ms = 600_000;
        s.live_recent = 5;
        s.deep_freeze_ms = 1500;
        s.hybrid_copy = hybrid;
    })
    .await;
    if screen.is_some() {
        e.ctl.set_on_screen_source(Arc::new(FixedOnScreen(screen)));
    }
    let covered = screen == Some(false);
    let a = e.open("swap.html").await;
    let top = screenshot(&e, &a).await?;
    e.eval(&a, "scrollTo(0, 2400)").await;
    sleep(600).await;
    let live = screenshot(&e, &a).await?;
    let log = FrameLog::start(&e, &a).await?;
    e.ctl.set_app_active(false);
    ensure(wait_for(15_000, || async { e.tab(&a).is_some_and(|t| t.frozen) }).await, "the visible tab was not frozen while the app was away")?;
    sleep(2500).await;
    let fin = screenshot(&e, &a).await?;
    let frames = log.stop(&e).await;
    e.ctl.set_app_active(true);
    ensure(e.scroll_y(&a).await == 2400, format!("the copy is not at the live page's place: {}", e.scroll_y(&a).await))?;
    ensure(frame_diff(&live, &fin) < 2.0, format!("the settled copy does not look like the live page (diff {:.1})", frame_diff(&live, &fin)))?;
    let tiles = e.eval(&a, TILE_IMGS).await.as_i64().unwrap_or(-1);
    // HTML 복사본 재료: 화면에 보이는 탭은 모으지 않고 판정만 남긴다
    let on_screen_verdict = || e.ctl.hybrid_outcomes().iter().any(|o| o.reason.as_deref().is_some_and(|r| r.starts_with("capture_on_screen")));
    if hybrid {
        ensure(wait_for(40_000, || async { !e.ctl.hybrid_outcomes().is_empty() }).await, "no html copy verdict")?;
        ensure(on_screen_verdict() != covered, format!("html copy verdicts for a {} window: {:?}", if covered { "covered" } else { "visible" }, e.ctl.hybrid_outcomes().iter().map(|o| o.reason.clone()).collect::<Vec<_>>()))?;
    }
    let (labeled, seq) = label_frames(&frames, &fin, &top);
    let case = match (hybrid, covered) {
        (_, true) => "visible-freeze-covered-window",
        (true, false) => "visible-freeze-hybrid-on",
        (false, false) => "visible-freeze-image",
    };
    save_frames(case, &frames, &labeled, &[("top", &top), ("live", &live), ("final", &fin)]);
    let summary = frames_summary(&labeled, &seq);
    if covered {
        // 가려진 창: 찍는 것이 보이지 않으므로 페이지 전체 타일을 찍는다(프레임은 보지 않는다: 사용자에게 보이지 않는 창이다)
        ensure(tiles > 1, format!("a covered window's tab got a view-only copy ({tiles} tiles)"))?;
        return Ok(format!("covered window: {tiles} full-page tiles; {summary}"));
    }
    ensure(tiles == 0, format!("an on-screen tab was captured beyond the viewport ({tiles} tiles)"))?;
    ensure(seq.iter().all(|n| *n == "final"), format!("frames unlike the copy showed while the page turned into the copy: {summary}"))?;
    Ok(summary)
}

async fn saved_viewport_fixture(fx: &Arc<Fixtures>, page: &str, y: i64) -> Result<(Env, String), String> {
    let e = Env::new(fx, |s| { s.auto=true; s.hybrid_copy=false; s.grace_ms=600_000; s.live_recent=5; s.deep_freeze_ms=1500; }).await;
    let id = e.open(page).await;
    e.eval(&id, &format!("scrollTo(0,{y})")).await;
    let saved=e.scroll_y(&id).await;
    e.ctl.set_app_active(false);
    ensure(wait_for(15_000, || async { e.tab(&id).is_some_and(|t| t.frozen) && e.scroll_y(&id).await==saved && e.eval(&id,"!!document.querySelector('#p[data-viewport]')").await==true }).await,"no saved viewport copy")?;
    e.ctl.set_app_active(true);
    Ok((e,id))
}

async fn dragging_the_scrollbar_wakes_a_viewport_copy(fx: &Arc<Fixtures>) -> Res {
    let page="viewport-cover.html";
    let (e,id)=saved_viewport_fixture(fx,page,2800).await?;
    let pos=e.eval(&id,"(() => {const s=document.createElement('style');s.textContent='::-webkit-scrollbar{width:18px}::-webkit-scrollbar-thumb{background:#777}';document.head.append(s);return [innerWidth-8,(scrollY+innerHeight/2)*innerHeight/document.scrollingElement.scrollHeight,innerWidth-document.documentElement.clientWidth,scrollY,innerHeight,document.scrollingElement.scrollHeight]})()").await;
    let (x,y)=(pos[0].as_f64().ok_or("no scrollbar x")?,pos[1].as_f64().ok_or("no scrollbar y")?);
    let session=e.session(&id).await;
    let _ = screenshot(&e,&id).await?;
    for (kind,at,buttons) in [("mouseMoved",y,0),("mousePressed",y,1),("mouseMoved",y+12.0,1),("mouseMoved",y+80.0,1),("mouseReleased",y+80.0,0)] {
        sleep(60).await;
        e.cdp.page(&session,"Input.dispatchMouseEvent",json!({"type":kind,"x":x,"y":at,"button":"left","buttons":buttons,"clickCount":1})).await.map_err(err)?;
    }
    ensure(wait_for(12_000,||async{e.is_orig(&id,page).await && e.scroll_y(&id).await>3000}).await,format!("native scrollbar drag from {pos} ended at {} on {}",e.scroll_y(&id).await,e.url_of(&id).await))?;
    Ok(format!("native scrollbar drag revived at {}",e.scroll_y(&id).await))
}

async fn resizing_a_viewport_copy_does_not_wake_the_page(fx: &Arc<Fixtures>) -> Res {
    let page="viewport-cover.html";
    let (e,id)=saved_viewport_fixture(fx,page,100_000).await?;
    let old=e.scroll_y(&id).await;
    let dims=e.eval(&id,"[innerWidth,innerHeight,devicePixelRatio]").await;
    let session=e.session(&id).await;
    e.cdp.page(&session,"Emulation.setDeviceMetricsOverride",json!({"width":dims[0],"height":dims[1].as_i64().ok_or("no viewport height")?+200,"deviceScaleFactor":dims[2],"mobile":false})).await.map_err(err)?;
    ensure(wait_for(3000, || async { e.scroll_y(&id).await < old-100 }).await,"resize did not clamp the scroll position")?;
    sleep(1800).await;
    ensure(e.eval(&id,"!!document.querySelector('#p[data-viewport]')").await==true,"resize revived the saved viewport without input")?;
    e.wheel(&id,-300.0).await;
    ensure(wait_for(12_000, || async { e.is_orig(&id,page).await }).await,"trusted wheel did not revive after resize")?;
    Ok("resize clamped without revival; subsequent trusted wheel revived".into())
}

async fn saved_viewport_cover_replays_the_displayed_button(fx: &Arc<Fixtures>) -> Res {
    let page="slow/viewport-cover.html?ms=2500";
    let (e,id)=saved_viewport_fixture(fx,page,2800).await?;
    e.wheel(&id,900.0).await;
    ensure(wait_for(10_000, || async { e.is_orig(&id,page).await && e.eval(&id,"!!document.querySelector('[style*=\"2147483647\"]')").await==true }).await,"revive cover did not open")?;
    e.click(&id,120.0,125.0).await;
    ensure(wait_for(15_000, || async { e.eval(&id,"document.body?.dataset.pressed").await=="shown" }).await, format!("cover pressed {:?}", e.eval(&id,"document.body?.dataset.pressed").await))?;
    Ok("pressed the displayed button at saved y=2925, not the destination button".into())
}

async fn scrolling_a_viewport_copy_keeps_the_picture_until_the_live_destination(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto = true;
        s.grace_ms = 600_000;
        s.live_recent = 5;
        s.deep_freeze_ms = 1500;
    }).await;
    let path = "long-fixed.html";
    let id = e.open(path).await;
    e.eval(&id, "scrollTo(0, 2800)").await;
    e.ctl.set_app_active(false);
    ensure(wait_for(15_000, || async { e.tab(&id).is_some_and(|t| t.frozen) && e.scroll_y(&id).await == 2800 }).await, "no viewport copy at the saved offset")?;
    e.ctl.set_app_active(true);
    // Observe the first scrolled frame before the controller replaces the document.
    let first = "new Promise(resolve => addEventListener('scroll', () => { const r = document.querySelector('img.o').getBoundingClientRect(); resolve([scrollY, r.top, r.bottom >= innerHeight - 1, document.elementFromPoint(30, 23)?.closest('a')?.href.endsWith('#top')]); }, {once:true}))";
    let session = e.session(&id).await;
    let (observed, _) = tokio::join!(e.cdp.page(&session, "Runtime.evaluate", json!({ "expression": first, "returnByValue": true, "awaitPromise": true })), async { sleep(100).await; e.wheel(&id, 900.0).await });
    let frame = observed.map_err(err)?.pointer("/result/value").cloned().unwrap_or(Value::Null);
    let dest = frame[0].as_i64().ok_or_else(|| format!("no scrolled frame: {frame}"))?;
    ensure(dest > 2800 && frame[1] == 0 && frame[2] == true && frame[3] == true, format!("picture or header link left its viewport: {frame}"))?;
    ensure(wait_for(12_000, || async { e.is_orig(&id, path).await && (e.scroll_y(&id).await - dest).abs() <= 2 }).await, format!("live page did not resume at {dest}: {}", e.scroll_y(&id).await))?;
    Ok(format!("picture and header link held at first scroll; live page resumed at {dest}"))
}

async fn visible_freeze_swaps_to_the_copy_in_one_step(fx: &Arc<Fixtures>) -> Res {
    visible_freeze(fx, false, Some(true)).await
}

async fn visible_freeze_with_html_copies_on_swaps_in_one_step(fx: &Arc<Fixtures>) -> Res {
    visible_freeze(fx, true, None).await
}

async fn visible_freeze_of_a_covered_window_captures_the_full_page(fx: &Arc<Fixtures>) -> Res {
    visible_freeze(fx, true, Some(false)).await
}

/// 새 복사본 문서에 거는 스크립트(`js::SWAP_IN`)는 덮은 그림을 걷을 때 창에 단 입력·로드 처리기와 타이머를 모두 거두고 그림 데이터를 놓는다.
/// 예전에는 처리기 넷(과 이미 지나간 로드 처리기)이 남아, 떼어 낸 그림과 그 base64 데이터를 동결 화면이 열려 있는 내내 붙들었다.
/// 걸리는 곳을 보려고 평범한 페이지의 기본 세계에서 같은 식을 부르고, 창의 `addEventListener`·`setTimeout`을 감싸 거둔 것을 센다.
async fn the_swap_cover_lets_go_of_its_listeners_and_picture(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("plain.html").await;
    let s = e.session(&a).await;
    let shot = e.cdp.page(&s, "Page.captureScreenshot", json!({ "format": "jpeg", "quality": 50 })).await.map_err(err)?;
    let b64 = shot["data"].as_str().unwrap_or("").to_string();
    ensure(!b64.is_empty(), "no picture to cover with")?;
    e.eval(
        &a,
        r#"(() => {
  const live = []; window.__live = live;
  const cap = (o) => typeof o === 'boolean' ? o : !!(o && o.capture);
  const add = window.addEventListener.bind(window), rem = window.removeEventListener.bind(window);
  window.addEventListener = (t, f, o) => { live.push([t, f, cap(o)]); return add(t, f, o); };
  window.removeEventListener = (t, f, o) => { const i = live.findIndex(([a, b, c]) => a === t && b === f && c === cap(o)); if (i >= 0) live.splice(i, 1); return rem(t, f, o); };
  const timers = new Set(); window.__timers = timers;
  const st = window.setTimeout.bind(window), ct = window.clearTimeout.bind(window);
  window.setTimeout = (f, ms) => { const id = st(() => { timers.delete(id); f(); }, ms); timers.add(id); return id; };
  window.clearTimeout = (id) => { timers.delete(id); ct(id); };
})()"#,
    )
    .await;
    let o = json!({ "page": e.fx.url("plain.html"), "x": 0, "y": 0, "until": 4_000_000_000_000u64, "img": b64, "w": 300, "h": 200 });
    e.eval(&a, &format!("window.__o = {o}; ({})(window.__o)", tabripple_core::js::SWAP_IN)).await;
    let covers = "document.querySelectorAll('img[src^=\"data:image/jpeg\"]').length";
    let before = e.eval(&a, &format!("[{covers}, window.__live.length, window.__timers.size]")).await;
    ensure(before == json!([1, 5, 1]), format!("the cover did not go up as expected: [covers, listeners, timers] = {before}"))?;
    // 사용자가 누른다(진짜 입력): 덮개를 걷는다
    e.click(&a, 40.0, 300.0).await;
    let after_expr = format!("[{covers}, window.__live.map((l) => l[0]), window.__timers.size, window.__o.img.length]");
    ensure(wait_for(2000, || async { e.eval(&a, &format!("{covers} === 0")).await == json!(true) }).await, "the cover stayed after a press")?;
    let after = e.eval(&a, &after_expr).await;
    ensure(after == json!([0, [], 0, 0]), format!("after the cover came off: [covers, listeners left, timers left, picture bytes held] = {after}"))?;
    Ok(format!("before {before}, after {after}"))
}

/// 화면에 보이는 탭을 지금 화면 그림 하나로 얼리는 사이(사이트 아이콘을 받는 동안) 페이지가 스크롤되면 그 회차는 얼리지 않는다(`Skip::Scrolled`).
/// 그림은 저장 위치에 놓이고 링크·입력칸 자리는 먼저 적어 두므로, 다른 자리를 찍은 그림을 쓰면 보이는 것과 누르는 것이 어긋난다.
/// 다음 회차는 새 자리에서 얼리고, 그 복사본은 그 자리의 살아 있는 화면과 같다.
async fn a_scroll_during_an_on_screen_freeze_skips_that_round(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto = true;
        s.grace_ms = 600_000;
        s.live_recent = 5;
        s.deep_freeze_ms = 1500;
        s.hybrid_copy = false;
    })
    .await;
    e.ctl.set_on_screen_source(Arc::new(FixedOnScreen(Some(true))));
    let a = e.open("swap.html").await;
    // 늦게 오는 사이트 아이콘(빈 204): 동결이 링크·입력칸 자리를 적은 뒤 화면을 찍기 전에 이만큼 기다린다
    e.eval(&a, "document.head.append(Object.assign(document.createElement('link'), { rel: 'icon', href: '/ref-beacon?slow=2500' }))").await;
    e.eval(&a, "scrollTo(0, 1200)").await;
    sleep(600).await;
    let moved = screenshot(&e, &a).await?;
    e.eval(&a, "scrollTo(0, 2400)").await;
    sleep(600).await;
    let icons = support::hits("ref-beacon");
    e.ctl.set_app_active(false);
    // 화면 비교는 앱이 뒤에 있으면 5초 간격이고, 동결을 고르려면 떠난 뒤 표본이 두 개 필요하다.
    ensure(wait_for(15_000, || async { support::hits("ref-beacon") > icons }).await, "the freeze never asked for the site icon")?;
    e.eval(&a, "scrollTo(0, 1200)").await;
    let skipped = wait_for(6000, || async { e.ctl.skip_reason(&a) == Some(Skip::Scrolled) }).await;
    let first = (e.ctl.skip_reason(&a), e.tab(&a).map(|t| t.frozen));
    ensure(wait_for(20_000, || async { e.tab(&a).is_some_and(|t| t.frozen) }).await, "the tab was not frozen on the next round")?;
    sleep(2500).await;
    let fin = screenshot(&e, &a).await?;
    let y = e.scroll_y(&a).await;
    e.ctl.set_app_active(true);
    ensure(skipped, format!("the round that saw the scroll was not skipped: {first:?}"))?;
    ensure(y == 1200, format!("the copy is not at the place the page was scrolled to: {y}"))?;
    let d = frame_diff(&moved, &fin);
    ensure(d < 2.0, format!("the copy does not look like the live page at its place (diff {d:.1})"))?;
    Ok(format!("skipped the round with the scroll, then froze at {y} (diff {d:.1})"))
}

/// 앱이 뒤에 있는 동안 사용자가 화면에서 보고 있는 양식 전송(POST) 결과는 얼리지 않는다: 그런 탭의 복사본은 지금 화면 그림 하나인데,
/// POST 결과는 스크롤해 되살릴 수 없어(GET을 거절하는 사이트) 화면 밖을 읽을 수 없게 된다. 창이 가려져 있으면 페이지 전체를 찍어 얼린다.
async fn an_on_screen_post_result_stays_live_while_the_app_is_away(fx: &Arc<Fixtures>) -> Res {
    let mut rows = Vec::new();
    for covered in [false, true] {
        let e = Env::new(fx, |s| {
            s.auto = true;
            s.grace_ms = 600_000;
            s.live_recent = 5;
            s.deep_freeze_ms = 1500;
            s.hybrid_copy = false;
        })
        .await;
        e.ctl.set_on_screen_source(Arc::new(FixedOnScreen(Some(!covered))));
        let a = e.open("post-form.html").await;
        e.ctl.activate(&a).await.map_err(err)?;
        sleep(300).await;
        e.click_at(&a, &button_of("go")).await;
        ensure(wait_for(8000, || async { e.is_orig(&a, "post-result").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
        sleep(300).await;
        e.ctl.set_app_active(false);
        if covered {
            ensure(wait_for(15_000, || async { e.tab(&a).is_some_and(|t| t.frozen) }).await, "the post result of a covered window was not frozen")?;
            let tiles = e.eval(&a, TILE_IMGS).await.as_i64().unwrap_or(-1);
            ensure(tiles >= 1, format!("a covered window's post result got a view-only copy ({tiles} tiles)"))?;
            rows.push(format!("covered window: frozen with {tiles} full-page tiles"));
        } else {
            ensure(
                wait_for(15_000, || async { e.ctl.skip_reason(&a) == Some(Skip::BecameActive) }).await,
                format!("no on-screen verdict for the on-screen tab: {:?}, frozen {:?}", e.ctl.skip_reason(&a), e.tab(&a).map(|t| t.frozen)),
            )?;
            sleep(2000).await;
            ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "post-result").await, "the on-screen post result was frozen")?;
            rows.push("on-screen window: kept live (BecameActive)".into());
        }
        e.ctl.set_app_active(true);
    }
    Ok(rows.join("; "))
}

/// 동결 화면을 보이는 탭에서 다시 불러올 때(렌더러를 버렸던 동결 탭을 다시 보거나 세션을 복원할 때와 같다) 흰 화면·맨 위 화면·덜 그려진 화면 없이
/// 저장 위치의 복사본이 한 번에 보인다. `html`이면 검증을 통과한 HTML 복사본, 아니면 이미지 복사본.
async fn reload_of_a_visible_copy(fx: &Arc<Fixtures>, html: bool) -> Res {
    let e = Env::new(fx, |s| {
        s.live_recent = 0;
        s.hybrid_copy = html;
    })
    .await;
    let a = e.open("swap.html").await;
    let top = screenshot(&e, &a).await?;
    e.eval(&a, "scrollTo(0, 2400)").await;
    sleep(1000).await;
    let live = screenshot(&e, &a).await?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let want = if html { "!!document.querySelector('base[href]')" } else { "!document.querySelector('base[href]')" };
    let ready = format!("document.readyState === 'complete' && {want}");
    let mut opened = false;
    for _ in 0..10 {
        if wait_for(2000, || async { e.eval(&a, &ready).await == json!(true) }).await {
            opened = true;
            break;
        }
        e.eval(&a, "location.reload()").await;
    }
    ensure(opened, format!("the copy never opened as the {} copy", if html { "html" } else { "image" }))?;
    sleep(1500).await;
    let log = FrameLog::start(&e, &a).await?;
    e.eval(&a, "location.reload()").await;
    ensure(wait_for(8000, || async { e.eval(&a, &ready).await == json!(true) && e.scroll_y(&a).await == 2400 }).await, "the reloaded copy did not settle at its place")?;
    sleep(2000).await;
    let fin = screenshot(&e, &a).await?;
    let frames = log.stop(&e).await;
    ensure(frame_diff(&live, &fin) < 4.0, format!("the settled copy does not look like the live page (diff {:.1})", frame_diff(&live, &fin)))?;
    let (labeled, seq) = label_frames(&frames, &fin, &top);
    save_frames(if html { "reload-html-copy" } else { "reload-image-copy" }, &frames, &labeled, &[("top", &top), ("live", &live), ("final", &fin)]);
    let summary = frames_summary(&labeled, &seq);
    ensure(seq.iter().all(|n| *n == "final"), format!("frames unlike the copy showed while the copy reloaded: {summary}"))?;
    Ok(summary)
}

async fn reloading_a_visible_image_copy_shows_it_in_one_step(fx: &Arc<Fixtures>) -> Res {
    reload_of_a_visible_copy(fx, false).await
}

async fn reloading_a_visible_html_copy_shows_it_in_one_step(fx: &Arc<Fixtures>) -> Res {
    reload_of_a_visible_copy(fx, true).await
}

/// 양식 전송 결과를 GET으로 불러오는 동안 사용자가 다른 곳으로 가면(그곳이 오류 응답이어도) 지켜보던 것이 그 이동을 가로채 복사본으로 되돌리지 않는다.
async fn post_get_watch_ignores_an_unrelated_navigation(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.restore_session = true).await;
    e.ctl.restore_session().await;
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &button_of("slow")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-slow").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    sleep(300).await;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("post result: {m}"))?;
    let gets = support::hits("post-slow") - support::hits("POST post-slow");
    let mut s = e.ctl.settings();
    s.dwell_revive_ms = 150;
    e.ctl.set_settings(s);
    e.ctl.activate(&a).await.map_err(err)?;
    // 주소를 GET으로 불러 보는 중(3초 뒤에 답한다)에 사용자가 오류 응답을 주는 다른 주소로 간다
    ensure(wait_for(10_000, || async { support::hits("post-slow") - support::hits("POST post-slow") > gets }).await, "the address was never tried")?;
    let elsewhere = e.orig("nowhere-404.html");
    let sess = e.session(&a).await;
    e.cdp.page(&sess, "Page.navigate", json!({ "url": elsewhere })).await.map_err(err)?;
    // (낡은 감시자는 이동이 닿자마자 복사본으로 되돌려 놓으므로 닿았는지는 기다려서 보지 않고 끝에서 본다)
    sleep(4500).await;
    let u = e.url_of(&a).await;
    ensure(u == elsewhere, format!("the watcher pulled the tab back from the user's own navigation: {u}"))?;
    Ok("the user left for another page while the form result was being fetched: the tab stayed there".into())
}

/// 링크 눌림 시험의 경우(`link-ref.html`): (목적지 표지 `c`, CDP 수정 키(4 = Cmd), 단추).
const LINK_CLICKS: [(&str, i64, &str); 7] = [
    ("plain", 0, "left"),
    ("blank", 0, "left"),
    ("cmd", 4, "left"),
    ("mid", 0, "middle"),
    ("nr", 0, "left"),
    ("op", 0, "left"),
    ("cross", 0, "left"),
];

/// 목적지에 닿은 모습: (Referer, Sec-Fetch-Site, Sec-Fetch-User, 목적지 페이지에 `window.opener`가 있는가, 누른 탭에서 열렸나 새 탭에서 열렸나). 없는 머리는 `-`.
type Arrival = (String, String, String, String, String);

/// 지금 열린 페이지 대상들: (대상 id, 주소).
async fn page_targets(e: &Env) -> Vec<(String, String)> {
    let r = e.cdp.browser("Target.getTargets", json!({})).await.unwrap_or(Value::Null);
    r["targetInfos"]
        .as_array()
        .map(|v| {
            v.iter()
                .filter(|t| t["type"] == json!("page"))
                .map(|t| (t["targetId"].as_str().unwrap_or("").to_string(), t["url"].as_str().unwrap_or("").to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// 탭 `id`에서 목적지 표지가 `c`인 링크(문서 차례로 첫 것)를 그 방법(CDP 수정 키: 1 Alt, 2 Ctrl, 4 Cmd, 8 Shift, 단추)으로 신뢰된 입력으로 누르기만 한다.
async fn send_link_press(e: &Env, id: &str, c: &str, modifiers: i64, button: &str) -> Result<(), String> {
    let find = format!(
        "(() => {{ const roots = [document], all = []; for (const r of roots) for (const n of r.querySelectorAll('*')) {{ if (n.shadowRoot) roots.push(n.shadowRoot); if (n.matches('a[href]')) all.push(n); }} \
const a = all.find((a) => a.href.endsWith('c={c}')); if (!a) return null; \
const r = a.getBoundingClientRect(); return {{ x: r.left + Math.min(r.width / 2, 30), y: r.top + r.height / 2 }}; }})()"
    );
    let p = e.eval(id, &find).await;
    let (Some(x), Some(y)) = (p["x"].as_f64(), p["y"].as_f64()) else {
        return Err(format!("{c}: no such link on {}", e.url_of(id).await));
    };
    let s = e.session(id).await;
    e.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y, "modifiers": modifiers })).await.map_err(err)?;
    let down = if button == "middle" { 4 } else { 1 };
    for t in ["mousePressed", "mouseReleased"] {
        let p = json!({ "type": t, "x": x, "y": y, "button": button, "buttons": if t == "mousePressed" { down } else { 0 }, "clickCount": 1, "modifiers": modifiers });
        e.cdp.page(&s, "Input.dispatchMouseEvent", p).await.map_err(err)?;
    }
    Ok(())
}

/// 탭 `id`에서 목적지 표지가 `c`인 링크를 그 방법(수정 키·단추)으로 신뢰된 입력으로 누르고, 목적지가 받은 문서 요청의 머리와 그 페이지의 연 쪽을 돌려준다.
async fn press_link(e: &Env, id: &str, c: &str, modifiers: i64, button: &str) -> Result<Arrival, String> {
    let (n0, b0) = (support::requests("ref-target").len(), support::requests("ref-beacon").len());
    let before: Vec<String> = page_targets(e).await.into_iter().map(|(t, _)| t).collect();
    send_link_press(e, id, c, modifiers, button).await?;
    let want = format!("c={c}");
    let arrived = || support::requests("ref-target").into_iter().skip(n0).find(|r| r.query == want);
    ensure(wait_for(15_000, || async { arrived().is_some() }).await, format!("{c}: the link never reached the site (tab at {})", e.url_of(id).await))?;
    let beacon_of = format!("c={c}&");
    let beacon = || support::requests("ref-beacon").into_iter().skip(b0).find(|r| r.query.starts_with(&beacon_of));
    ensure(wait_for(8_000, || async { beacon().is_some() }).await, format!("{c}: the target page did not report its opener"))?;
    let r = arrived().unwrap_or_default();
    let opener = beacon().is_some_and(|b| b.query.ends_with("o=1"));
    // 목적지 페이지가 어느 탭에 열렸나: 누른 탭이면 같은 탭, 누르기 전에 없던 대상이면 새 탭
    let page = format!("ref-target?{want}");
    let shown = page_targets(e).await.into_iter().find(|(t, u)| u.ends_with(&page) && (t == id || !before.contains(t)));
    let place = match shown {
        Some((t, _)) if t == id => "same tab",
        Some(_) => "new tab",
        None => "nowhere",
    };
    let v = |x: Option<String>| x.unwrap_or_else(|| "-".into());
    Ok((v(r.referer), v(r.site), v(r.user), if opener { "opener" } else { "-" }.into(), place.into()))
}

/// 복사본 위의 링크 눌림이 크롬이 진짜 페이지에서 같은 링크를 눌렀을 때와 같은 모습으로 사이트에 닿는다: 같은 탭 링크, target=_blank, Cmd·가운데 눌러 새 탭,
/// rel=noreferrer, target=_blank rel=opener, 다른 사이트로 가는 링크마다 Referer·Sec-Fetch-Site·Sec-Fetch-User와 목적지의 `window.opener`를 견준다.
/// `html`: HTML 복사본(사이트의 문서를 정제한 것)으로 연 복사본에서 누른다. 아니면 이미지 복사본(링크 앵커 `.l`)에서.
async fn link_clicks_like_live(fx: &Arc<Fixtures>, html: bool) -> Res {
    let e = Env::new(fx, |s| {
        if !html {
            s.hybrid_copy = false;
        }
    })
    .await;
    let (mut rows, mut differ) = (Vec::new(), Vec::new());
    for (c, modifiers, button) in LINK_CLICKS {
        let live = {
            let a = e.open("link-ref.html").await;
            e.ctl.activate(&a).await.map_err(err)?;
            sleep(300).await;
            press_link(&e, &a, c, modifiers, button).await?
        };
        let a = if html {
            html_copy_of(&e, "link-ref.html").await?.0
        } else {
            let a = e.open("link-ref.html").await;
            frozen_info(&e.freeze_after_hiding(&a).await)?;
            e.ctl.activate(&a).await.map_err(err)?;
            let image_copy = "document.readyState === 'complete' && !document.querySelector('base[href]') && !!document.querySelector('a.l')";
            ensure(wait_for(10_000, || async { e.eval(&a, image_copy).await == json!(true) }).await, format!("{c}: the copy did not open as the image copy"))?;
            sleep(800).await;
            a
        };
        let copy = press_link(&e, &a, c, modifiers, button).await.map_err(|m| format!("on the copy: {m}"))?;
        if copy != live {
            differ.push(c);
        }
        rows.push(format!("{c}: live {live:?} copy {copy:?}"));
    }
    ensure(differ.is_empty(), format!("link clicks on the copy reached the site unlike on the live page for {differ:?}: {}", rows.join("; ")))?;
    Ok(rows.join("; "))
}

async fn copy_link_clicks_reach_the_site_like_the_live_page(fx: &Arc<Fixtures>) -> Res {
    link_clicks_like_live(fx, false).await
}

async fn html_copy_link_clicks_reach_the_site_like_the_live_page(fx: &Arc<Fixtures>) -> Res {
    link_clicks_like_live(fx, true).await
}

/// 화면 프레임의 평균 색: `nav-frames.html`의 처음 페이지(복사본, 파랑), 다시 연 페이지(초록), 목적지(흰색), 그 밖.
fn frame_color(png: &[u8]) -> &'static str {
    let Ok(img) = image::load_from_memory(png) else { return "?" };
    let img = img.to_rgb8();
    let n = u64::from((img.width() * img.height()).max(1));
    let (r, g, b) = img.pixels().fold((0u64, 0u64, 0u64), |a, p| (a.0 + u64::from(p.0[0]), a.1 + u64::from(p.0[1]), a.2 + u64::from(p.0[2])));
    let (r, g, b) = ((r / n) as i64, (g / n) as i64, (b / n) as i64);
    if g > r + 40 && g > b + 40 {
        "green"
    } else if b > r + 40 && b > g + 40 {
        "blue"
    } else if r > 200 && g > 200 && b > 200 {
        "white"
    } else {
        "other"
    }
}

/// 복사본에서 누른 것이 이 탭을 다른 페이지로 옮기면 사용자는 복사본 다음에 곧바로 그 페이지를 본다: 덮개(복사본의 화면) 아래에서 원래 페이지를 되살려
/// 링크는 그 페이지에서 누르고 단추는 다시 누르며, 덮개는 목적지가 들어설 때까지 둔다. 다시 연 원래 페이지(초록)는 한 프레임도 비치지 않는다
/// (사이트는 원래 문서를 한 번 받는다). 이 탭을 옮기지 않는 단추(누른 것은 되살린 페이지에 적용된다)와 204로 답하는 링크는 덮개를 걷어 되살린 페이지를 보인다
/// (덮개의 감시 시간까지 기다리지 않는다). 크로미움이 화면에 내보낸 프레임을 모두 받아(`Page.startScreencast`) 색으로 가른다.
async fn copy_clicks_go_straight_to_the_next_page(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let mut rows = Vec::new();
    // (경우, 끝에 보일 것)
    for (kind, last) in [("link", "white"), ("button", "white"), ("stay", "green"), ("nocontent", "green")] {
        let path = format!("nav-frames.html?k={kind}");
        let a = image_copy(&e, &path).await?;
        let s = e.session(&a).await;
        let frames: Arc<std::sync::Mutex<Vec<(Instant, &'static str)>>> = Default::default();
        let mut rx = e.cdp.subscribe();
        let (cdp, sess, fr) = (e.cdp.clone(), s.clone(), frames.clone());
        let cast = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) if ev.method == "Page.screencastFrame" && ev.session.as_deref() == Some(sess.as_str()) => {
                        if let Ok(b) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, ev.params["data"].as_str().unwrap_or("")) {
                            fr.lock().unwrap().push((Instant::now(), frame_color(&b)));
                        }
                        let _ = cdp.page(&sess, "Page.screencastFrameAck", json!({ "sessionId": ev.params["sessionId"] })).await;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
        });
        e.cdp.page(&s, "Page.startScreencast", json!({ "format": "png", "everyNthFrame": 1 })).await.map_err(err)?;
        sleep(300).await;
        let n0 = support::request_count();
        let t0 = Instant::now();
        match kind {
            "link" => send_link_press(&e, &a, "flink", 0, "left").await?,
            "nocontent" => send_link_press(&e, &a, "f204", 0, "left").await?,
            "button" => e.click(&a, 250.0, 340.0).await,
            _ => e.click(&a, 250.0, 490.0).await,
        }
        let target = if kind == "link" { "ref-target?slow=1500&c=flink" } else { "ref-target?slow=1500&c=fbtn" };
        let came = match kind {
            "link" | "button" => wait_for(15_000, || async { e.is_orig(&a, target).await && e.eval(&a, "document.readyState").await == json!("complete") }).await,
            // 덮개가 걷혀 되살린 페이지(초록)가 보인다
            _ => wait_for(15_000, || async { frames.lock().unwrap().last().is_some_and(|f| f.1 == "green") }).await,
        };
        sleep(800).await;
        let _ = e.cdp.page(&s, "Page.stopScreencast", json!({})).await;
        cast.abort();
        ensure(came, format!("{kind}: the page never came (tab at {}); {}", e.url_of(&a).await, trace_since(mark)))?;
        let frames = frames.lock().unwrap().clone();
        let mut seq: Vec<&str> = Vec::new();
        for (_, c) in &frames {
            if seq.last() != Some(c) {
                seq.push(c);
            }
        }
        ensure(seq.first() == Some(&"blue") && seq.last() == Some(&last), format!("{kind}: frames went {seq:?}, want blue … {last}; {}", trace_since(mark)))?;
        let mut note = String::new();
        match kind {
            "link" | "button" => {
                ensure(!seq.contains(&"green"), format!("{kind}: the reloaded page showed before the next page: frames {seq:?}; {}", trace_since(mark)))?;
                // 덮개가 목적지가 들어설 때까지 있었다(링크는 되살린 페이지에서 누르는 동안 붙들었다)
                let t = trace_since(mark);
                let said = |what: &str| t.lines().any(|l| l.contains(&format!("cover {a}: ")) && l.contains(what));
                ensure(said("the cover stays until the next page comes") && said("the next page came in place of the cover") && !said("revealed"), format!("{kind}: the cover did not stay until the next page: {t}"))?;
            }
            "stay" => {
                let text = e.eval(&a, "document.getElementById('stay').textContent").await;
                ensure(text == json!("Done"), format!("stay: the click was not replayed on the live page ({text}); {}", trace_since(mark)))?;
            }
            _ => {
                let at = frames.iter().find(|f| f.1 == "green").map(|f| f.0.duration_since(t0)).unwrap_or_default();
                ensure(at < Duration::from_secs(8), format!("nocontent: the cover stayed {} ms (the watchdog, not the end of the navigation); {}", at.as_millis(), trace_since(mark)))?;
                ensure(support::requests("ref-beacon").iter().any(|r| r.query == "c=f204"), "nocontent: the link never reached the site")?;
                note = format!(", the live page after {} ms", at.as_millis());
            }
        }
        // 원래 문서는 되살릴 때 한 번 받는다(크롬에서 그 페이지를 열어 두었으면 이미 받은 것이다)
        let again = support::requests_since(n0).iter().filter(|r| r.path == "nav-frames.html").count();
        ensure(again == 1, format!("{kind}: the page was requested {again} time(s), want once"))?;
        rows.push(format!("{kind}: {} frames {seq:?}{note}", frames.len()));
    }
    Ok(rows.join("; "))
}

/// 되살림 덮개가 떠 있는가.
async fn cover_up(e: &Env, id: &str) -> bool {
    e.eval(id, "!!document.querySelector('[style*=\"2147483647\"]')").await == json!(true)
}

/// 시험 페이지(`cover-replay.html`)가 `ref-beacon?<q>`로 알린 수.
fn beacons(q: &str) -> usize {
    support::requests("ref-beacon").iter().filter(|r| r.query == q).count()
}

/// 신뢰된 마우스 눌림들을 차례로 보내는 일을 띄운다(기다리지 않는다): 페이지가 처리기에 붙잡혀 있는 동안 보낸 눌림은 페이지가 풀린 뒤에 처리된다.
/// 모든 이벤트에 지금(띄운 때)부터 몇 ms씩의 시각을 붙인다: 사용자가 그동안 누른 것처럼. CDP는 앞 이벤트를 페이지가 받을 때까지 다음 것을 보내지 않아,
/// 시각을 붙이지 않으면 둘째 이벤트부터는 페이지가 풀린 뒤에 누른 것이 된다(운영체제의 진짜 입력은 누른 때의 시각을 지닌다).
fn clicks_soon(e: &Env, session: &str, at: &[(f64, f64)]) -> tokio::task::JoinHandle<()> {
    let (cdp, s, at) = (e.cdp.clone(), session.to_string(), at.to_vec());
    let t0 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    tokio::spawn(async move {
        let mut n = 0;
        for (x, y) in at {
            for (t, extra) in [("mouseMoved", json!({})), ("mousePressed", json!({"button":"left","buttons":1,"clickCount":1})), ("mouseReleased", json!({"button":"left","clickCount":1}))] {
                n += 1;
                let mut p = json!({ "type": t, "x": x, "y": y, "timestamp": t0 + n as f64 * 0.005 });
                p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
                let _ = cdp.page(&s, "Input.dispatchMouseEvent", p).await;
            }
        }
    })
}

/// ⌘V(신뢰된 키, 붙여넣기 명령과 함께).
async fn cmd_v(e: &Env, session: &str) -> Result<(), String> {
    for t in ["keyDown", "keyUp"] {
        let mut p = json!({ "type": t, "key": "v", "code": "KeyV", "windowsVirtualKeyCode": 86, "modifiers": 4 });
        if t == "keyDown" {
            p["commands"] = json!(["paste"]);
        }
        e.cdp.page(session, "Input.dispatchKeyEvent", p).await.map_err(err)?;
    }
    Ok(())
}

/// 덮개 아래에서 다시 누른 단추의 처리기가 페이지를 1.5초 붙잡는 동안 사용자가 덮개 위에서 한 진짜 눌림은 숨은 페이지에 닿지 않는다(덮개는 비켜서지 않는다):
/// 같은 단추를 또 누른 것은 같은 눌림으로 보고(처리기는 한 번 돈다), 틀(iframe) 자리의 눌림은 틀에 가지 않는다. 다른 단추의 눌림은 버려지지 않고
/// 앞의 것이 끝난 뒤 덮개 아래에서 한 번 눌린다.
async fn a_real_click_while_a_click_is_replayed_never_reaches_the_hidden_page(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = image_copy(&e, "cover-replay.html?k=r1&busy=1500").await?;
    let s = e.session(&a).await;
    e.click(&a, 180.0, 135.0).await;
    ensure(wait_for(15_000, || async { beacons("c=busy-r1") > 0 }).await, format!("the click on the copy was not replayed; {}", trace_since(mark)))?;
    // 처리기가 페이지를 붙잡은 동안: 같은 단추, 틀, 다른 단추
    let _ = clicks_soon(&e, &s, &[(180.0, 135.0), (700.0, 250.0), (180.0, 235.0)]).await;
    ensure(wait_for(15_000, || async { uncovered(&e, &a).await }).await, format!("the cover never came down; {}", trace_since(mark)))?;
    sleep(1500).await;
    let n = e.eval(&a, "JSON.stringify(window.N)").await;
    let t = trace_since(mark);
    let (busy, frame, other) = (beacons("c=busy-r1"), beacons("c=frame-r1"), beacons("c=other-r1"));
    ensure(busy == 1 && frame == 0, format!("a click made during the replay reached the page: busy ran {busy} time(s), the frame got {frame} (N {n}); {t}"))?;
    ensure(t.contains("taken as the same click"), format!("the second click on the replayed button was not taken as the same click: {t}"))?;
    ensure(other == 1, format!("the click on the other button made during the replay ran {other} time(s), want once (N {n}); {t}"))?;
    Ok(format!("during the replay: the same button again ran nothing more, the frame got nothing, the other button was pressed once after it (N {n})"))
}

/// 덮개 아래에서 글자 칸을 다시 눌러 쳐 둔 글자("ab")를 넣은 뒤, 덮개가 떠 있는 동안(그 칸의 처리기가 이 탭을 옮기는지 본다) 덮개 위에서 친 ⌘V(클립보드에 글이 있다)와
/// 입력기 밖에서 들어온 글자(`Input.insertText`)는 숨은 칸을 바꾸지 않는다. ⌘V는 옮길 수 없는 편집이라 그 뒤에 들어온 글자도 칸에 잇지 않는다.
async fn keys_and_paste_on_the_cover_never_edit_the_hidden_field(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    // 클립보드에 글을 둔다(다른 탭의 칸에서 복사하고, 그 탭에서 ⌘V가 붙여 넣는지 본다)
    let b = e.open("cover-replay.html?k=clip").await;
    let sb = e.session(&b).await;
    let copy = "(() => { const t = document.getElementById('f'); t.value = 'PASTED'; t.focus(); t.select(); return document.execCommand('copy'); })()";
    e.cdp.page(&sb, "Runtime.evaluate", json!({ "expression": copy, "userGesture": true, "returnByValue": true })).await.map_err(err)?;
    e.eval(&b, "(() => { const t = document.getElementById('f'); t.value = ''; t.focus(); })()").await;
    cmd_v(&e, &sb).await?;
    let pasted = e.eval(&b, "document.getElementById('f').value").await;
    ensure(pasted == json!("PASTED"), format!("the clipboard does not work in this browser: {pasted}"))?;
    let a = image_copy(&e, "cover-replay.html?k=r2").await?;
    let s = e.session(&a).await;
    let field = "(document.getElementById('f') || {}).value";
    e.click(&a, 180.0, 335.0).await;
    e.press_keys(&a, "ab").await;
    ensure(wait_for(15_000, || async { e.eval(&a, field).await == json!("ab") }).await, format!("the text typed on the copy was not put in; {}", trace_since(mark)))?;
    let up = cover_up(&e, &a).await;
    cmd_v(&e, &s).await?;
    e.type_text(&a, "zz").await;
    let during = e.eval(&a, field).await;
    let still = cover_up(&e, &a).await;
    ensure(up && still, format!("the cover was not up while the keys were sent (before {up}, after {still}); {}", trace_since(mark)))?;
    ensure(during == json!("ab"), format!("keys on the cover edited the hidden field: {during}; {}", trace_since(mark)))?;
    ensure(wait_for(15_000, || async { uncovered(&e, &a).await }).await, format!("the cover never came down; {}", trace_since(mark)))?;
    sleep(1000).await;
    let after = e.eval(&a, field).await;
    ensure(after == json!("ab"), format!("after the cover: {after}; {}", trace_since(mark)))?;
    Ok(format!("⌘V and inserted text on the cover left the hidden field at {during}; after the cover it is {after}"))
}

/// 덮개 아래에서 다시 누른 단추가 늦게 오는 이동을 시작했고, 그 이동을 기다리는(덮개가 떠 있는) 동안 덮개 위에서 다른 단추를 눌렀다:
/// 다음 문서가 들어서면 그 눌림은 다른 페이지 위의 것이라 누르지 않고 버리며(로그에 남긴다), 이동이 문서 없이 끝나면(204) 그 눌림을 덮개 아래에서 한 번 누른다.
async fn a_click_made_while_a_replayed_click_navigates_is_replayed_or_dropped(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let mut rows = Vec::new();
    for (k, nav, lands) in [("r3", "%2Fref-target%3Fslow%3D2500%26c%3Dr3nav", true), ("r4", "%2Fref-beacon%3Fslow%3D2500%26c%3Dr4nav", false)] {
        let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
        let a = image_copy(&e, &format!("cover-replay.html?k={k}&nav={nav}")).await?;
        e.click(&a, 180.0, 135.0).await;
        let started = format!("cover {a}: the click started a navigation");
        ensure(wait_for(15_000, || async { trace_since(mark).contains(&started) }).await, format!("{k}: the replayed click did not navigate; {}", trace_since(mark)))?;
        // (이동이 걸려 있는 동안의 평가는 크롬이 다음 문서가 들어설 때까지 미룬다: 덮개가 떠 있는지는 로그로 본다)
        e.click(&a, 180.0, 235.0).await;
        let other = format!("c=other-{k}");
        if lands {
            let dest = e.orig("ref-target?slow=2500&c=r3nav");
            ensure(wait_for(15_000, || async { e.url_of(&a).await == dest && e.eval(&a, "document.readyState").await == json!("complete") }).await, format!("{k}: the next page never came"))?;
            sleep(1000).await;
            let t = trace_since(mark);
            ensure(!t.contains(&format!("cover {a}: revealed")), format!("{k}: the cover came down before the next page: {t}"))?;
            ensure(beacons(&other) == 0, format!("{k}: the click made while waiting was pressed on the page the tab left: {t}"))?;
            ensure(t.lines().any(|l| l.contains(&format!("cover {a}: left the covered page")) && l.contains(": 1 click(s)")), format!("{k}: the dropped click was not logged: {t}"))?;
            rows.push(format!("{k}: the next page came, the click made while waiting was dropped"));
        } else {
            ensure(wait_for(15_000, || async { beacons(&other) > 0 }).await, format!("{k}: the click made while waiting was lost; {}", trace_since(mark)))?;
            ensure(wait_for(15_000, || async { uncovered(&e, &a).await }).await, format!("{k}: the cover never came down; {}", trace_since(mark)))?;
            sleep(800).await;
            let n = e.eval(&a, "JSON.stringify(window.N)").await;
            ensure(beacons(&other) == 1 && beacons(&format!("c=busy-{k}")) == 1, format!("{k}: other ran {}, busy ran {} (N {n}); {}", beacons(&other), beacons(&format!("c=busy-{k}")), trace_since(mark)))?;
            rows.push(format!("{k}: the navigation answered 204, the click made while waiting was pressed once after it (N {n})"));
        }
    }
    Ok(rows.join("; "))
}

/// 덮개 아래에서 다시 누른 단추가 이 탭을 다음 문서로 옮긴 뒤 뒤로 가면, 뒤로-앞으로 캐시에서 돌아온 원래 페이지가 곧바로 보인다(옛 덮개가 남아 입력을 막지 않는다).
async fn back_after_a_replayed_click_navigated_shows_the_page_at_once(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "cover-replay.html?k=r5&nav=%2Fref-target%3Fslow%3D600%26c%3Dr5nav";
    let a = image_copy(&e, path).await?;
    e.click(&a, 180.0, 135.0).await;
    let dest = e.orig("ref-target?slow=600&c=r5nav");
    ensure(
        wait_for(15_000, || async { e.url_of(&a).await == dest && e.eval(&a, "document.readyState").await == json!("complete") }).await,
        format!("the replayed click did not reach the next page; {}", trace_since(mark)),
    )?;
    sleep(800).await;
    let mut rx = e.cdp.subscribe();
    e.eval(&a, "history.back()").await;
    let mut how = String::from("none");
    let end = Instant::now() + Duration::from_secs(5);
    while let Ok(Ok(ev)) = tokio::time::timeout_at(end.into(), rx.recv()).await {
        if ev.method == "Page.frameNavigated" && ev.params.pointer("/frame/parentId").is_none() && ev.params.pointer("/frame/id").and_then(Value::as_str) == Some(a.as_str()) {
            how = ev.params["type"].as_str().unwrap_or("?").to_string();
            break;
        }
    }
    ensure(wait_for(5000, || async { e.is_orig(&a, path).await }).await, format!("Back did not return to the page ({how})"))?;
    let t0 = Instant::now();
    let gone = wait_for(1500, || async { !cover_up(&e, &a).await }).await;
    ensure(gone, format!("an old cover stayed on the page restored by Back ({how}); {}", trace_since(mark)))?;
    ensure(how == "BackForwardCacheRestore", format!("the page did not come back from the back/forward cache ({how}): nothing was tested"))?;
    Ok(format!("Back restored the page from the back/forward cache and no cover was on it ({} ms)", t0.elapsed().as_millis()))
}

/// 동결 때 새 탭으로 여는 링크(`target=_blank`)였는데 페이지의 처리기가 이 탭을 옮긴다: 덮개는 그 다음 문서가 들어설 때까지 떠 있다(다시 연 원래 페이지가 비치지 않는다).
async fn a_new_tab_link_whose_handler_moves_the_tab_keeps_the_cover(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = image_copy(&e, "cover-replay.html?k=r6").await?;
    send_link_press(&e, &a, "blk", 0, "left").await?;
    let dest = e.orig("ref-target?slow=1500&c=blnav");
    ensure(wait_for(15_000, || async { e.url_of(&a).await == dest }).await, format!("the handler's navigation never came (tab at {}); {}", e.url_of(&a).await, trace_since(mark)))?;
    sleep(800).await;
    let t = trace_since(mark);
    let said = |what: &str| t.lines().any(|l| l.contains(&format!("cover {a}: ")) && l.contains(what));
    ensure(said("the cover stays until the next page comes") && said("the next page came in place of the cover") && !said("revealed"), format!("the cover did not stay until the next page: {t}"))?;
    Ok("the cover stayed until the page the handler opened in this tab came in".into())
}

/// 덮개 아래에서 누른 링크가 늦게 오는 긴 목적지로 가는 동안 덮개 위에서 친 스페이스는 목적지를 스크롤하지 않는다(그 스크롤은 덮개 아래의 원래 페이지 것이다).
async fn space_on_the_cover_while_a_link_loads_does_not_scroll_the_next_page(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = image_copy(&e, "cover-replay.html?k=r7").await?;
    let s = e.session(&a).await;
    send_link_press(&e, &a, "tall", 0, "left").await?;
    let started = format!("cover {a}: the click started a navigation");
    ensure(wait_for(15_000, || async { trace_since(mark).contains(&started) }).await, format!("the link was not pressed under the cover; {}", trace_since(mark)))?;
    // (이동이 걸려 있는 동안의 평가는 크롬이 다음 문서가 들어설 때까지 미룬다: 덮개가 떠 있었는지는 로그로 본다)
    for _ in 0..3 {
        for t in ["keyDown", "keyUp"] {
            let mut p = json!({ "type": t, "key": " ", "code": "Space", "windowsVirtualKeyCode": 32 });
            if t == "keyDown" {
                p["text"] = json!(" ");
            }
            e.cdp.page(&s, "Input.dispatchKeyEvent", p).await.map_err(err)?;
        }
        sleep(50).await;
    }
    let dest = e.orig("ref-target?slow=2500&tall=1&c=tall");
    ensure(wait_for(15_000, || async { e.url_of(&a).await == dest && e.eval(&a, "document.readyState").await == json!("complete") }).await, format!("the next page never came; {}", trace_since(mark)))?;
    sleep(1500).await;
    let y = e.scroll_y(&a).await;
    let t = trace_since(mark);
    ensure(!t.contains(&format!("cover {a}: revealed")), format!("the cover came down before the next page: {t}"))?;
    ensure(y == 0, format!("Space pressed on the cover scrolled the next page to {y}; {t}"))?;
    Ok(format!("three Spaces on the cover while the link loaded: the next page stays at {y}"))
}

/// 복사본에서 누른 링크를 되살린 페이지에서 누를 수 없을 때:
/// - 되살린 페이지에 그 링크가 없으면(처음 열 때만 그리는 링크) 동결 때 적은 `target=_blank rel=noreferrer`로 같은 링크를 만들어 누른다
///   (동결 때 같은 주소의 바닥글이 함께 있었어도 누른 자리로 그 링크를 가린다):
///   크롬이 그 링크를 눌렀을 때처럼 새 탭에서 Referer 없이 같은 사이트 요청으로 간다(Referer를 새로 보내지 않는다).
/// - 원래 주소가 이제 204로 답해 되살리지 못하면 예전처럼 복사본에서 그 링크로 간다(눌림을 잃지 않는다).
async fn copy_link_falls_back_when_the_live_link_or_page_is_missing(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let copy_of = |path: &'static str| {
        let e = &e;
        async move {
            let a = e.open(path).await;
            frozen_info(&e.freeze_after_hiding(&a).await)?;
            e.ctl.activate(&a).await.map_err(err)?;
            let image_copy = "document.readyState === 'complete' && !!document.querySelector('a.l')";
            ensure(wait_for(10_000, || async { e.eval(&a, image_copy).await == json!(true) }).await, format!("{path}: the copy did not open"))?;
            sleep(800).await;
            Ok::<String, String>(a)
        }
    };
    // 동결 때 같은 주소의 링크가 둘(누른 링크와 바닥글)이어도 누른 자리가 누른 링크를 가린다: 바닥글의 속성을 물려받지 않는다
    let want: Arrival = ("-".into(), "same-origin".into(), "?1".into(), "-".into(), "new tab".into());
    let twice = copy_of("link-gone.html").await?;
    let gone = press_link(&e, &twice, "gone", 0, "left").await?;
    ensure(gone == want, format!("a link captured next to a same-address footer: {gone:?}, want {want:?}; {}", trace_since(mark)))?;
    // 동결 때는 하나뿐이고 바닥글은 되살린 페이지에만 있다
    let a = copy_of("link-gone.html?unique").await?;
    let gone = press_link(&e, &a, "gone", 0, "left").await?;
    ensure(gone == want, format!("a link missing on the live page: {gone:?}, want {want:?}; {}", trace_since(mark)))?;
    ensure(trace_since(mark).contains("pressed on the live page") && trace_since(mark).contains(": made"), format!("the link was not made on the live page: {}", trace_since(mark)))?;
    // 되살린 페이지에는 같은 주소의 바닥글 링크(같은 탭, rel 없음)가 있다: 그것을 누르지 않았다(위의 도착 모습: 새 탭, Referer 없음)
    ensure(trace_since(mark).contains("only on links unlike the one pressed"), format!("the footer link with other attributes was not set aside: {}", trace_since(mark)))?;
    let b = copy_of("once/link-ref.html?k=fallback").await?;
    let old = press_link(&e, &b, "plain", 0, "left").await?;
    ensure(old.1 == "cross-site" && old.0 == "-" && old.4 == "same tab", format!("the page that no longer loads: {old:?}; {}", trace_since(mark)))?;
    ensure(trace_since(mark).lines().any(|line| line.ends_with("dispatched on the copy: live")), format!("not followed from the copy: {}", trace_since(mark)))?;
    Ok(format!("missing on the live page (a same-address footer link with other attributes was not pressed): {gone:?}; the page went nowhere: {old:?} (followed from the copy)"))
}

/// `path`를 열어 동결하고 이미지 복사본이 보이게 한다. 반환: 탭 id.
async fn image_copy(e: &Env, path: &str) -> Result<String, String> {
    let a = e.open(path).await;
    // 늦게 답하는 주소는 처음의 빈 문서가 다 읽힌 것으로 보일 수 있다: 그 주소의 문서가 다 읽히기를 기다린다
    let loaded = "document.readyState === 'complete' && !!document.querySelector('a[href]')";
    ensure(wait_for(10_000, || async { e.is_orig(&a, path).await && e.eval(&a, loaded).await == json!(true) }).await, format!("{path}: the page did not load"))?;
    sleep(300).await;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let image_copy = "document.readyState === 'complete' && !!document.querySelector('a.l')";
    ensure(wait_for(10_000, || async { e.eval(&a, image_copy).await == json!(true) }).await, format!("{path}: the copy did not open"))?;
    sleep(800).await;
    Ok(a)
}

/// 이미지 복사본에서 낱말을 더블클릭하면 그 낱말을 고르기만 하고 되살리지 않는다(크롬도 고르기만 한다).
async fn image_copy_double_click_on_a_word_selects_it(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = image_copy(&e, "copy-text.html").await?;
    let w = e
        .eval(&a, "(() => { const t = [...document.querySelectorAll('.t')].find((x) => x.textContent.includes('Hover')).firstChild, r = document.createRange(); r.setStart(t, 0); r.setEnd(t, 5); const b = r.getBoundingClientRect(); return { x: b.left + b.width / 2, y: b.top + b.height / 2 }; })()")
        .await;
    e.double_click(&a, w["x"].as_f64().unwrap_or(0.0), w["y"].as_f64().unwrap_or(0.0)).await;
    sleep(1500).await;
    let picked = e.eval(&a, "getSelection().toString()").await;
    ensure(picked.as_str().is_some_and(|s| s.trim() == "Hover") && e.tab(&a).is_some_and(|t| t.frozen), format!("double-clicking a word on the image copy: selected {picked}, frozen {:?}", e.tab(&a).map(|t| t.frozen)))?;
    Ok(format!("a double-clicked word stays selected ({picked}) on the image copy"))
}

/// 이미지 복사본의 글을 모두 골라 복사한 글은 크롬과 같은 줄바꿈이다(문단 사이 빈 줄, 목록 항목마다 줄, 표 칸 사이 탭).
async fn image_copy_selected_text_keeps_line_breaks_and_tabs(fx: &Arc<Fixtures>) -> Res {
    const ALL: &str = "(() => { const s = getSelection(); s.selectAllChildren(document.body); const t = s.toString(); s.removeAllRanges(); return t; })()";
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let live = e.open("copy-text.html").await;
    ensure(wait_for(10_000, || async { e.eval(&live, "document.readyState").await == json!("complete") }).await, "the page did not load")?;
    let want = e.eval(&live, ALL).await.as_str().unwrap_or("").trim().to_string();
    let a = image_copy(&e, "copy-text.html").await?;
    // 복사본에는 되살리기 표시 같은 글이 더 있다: 페이지의 글이 그대로 들어 있는지 본다
    let got = e.eval(&a, ALL).await.as_str().unwrap_or("").to_string();
    ensure(got.contains(&want), format!("the text selected on the image copy differs from chrome's:\n chrome: {want:?}\n copy:   {got:?}"))?;
    Ok(format!("the image copy's selected text {got:?} holds chrome's {want:?}"))
}

/// 링크와 글에 단 `title`은 이미지 복사본에서도 같은 풍선 도움말이다.
async fn image_copy_keeps_link_and_text_titles(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let live = e.open("copy-text.html").await;
    ensure(wait_for(10_000, || async { e.eval(&live, "document.readyState").await == json!("complete") }).await, "the page did not load")?;
    let want = e.eval(&live, "[document.getElementById('ln').title, document.getElementById('tip').title]").await;
    let a = image_copy(&e, "copy-text.html").await?;
    let got = e
        .eval(&a, "(() => { const l = [...document.querySelectorAll('a.l')].find((x) => x.href.endsWith('/blank.html')); const t = [...document.querySelectorAll('.t')].find((x) => x.textContent.includes('Hover')); return [l ? l.title : null, t ? t.title : null]; })()")
        .await;
    ensure(got == want, format!("titles on the image copy: {got} (chrome: {want})"))?;
    Ok(format!("the image copy shows the titles {got} like chrome"))
}

/// 복사본의 링크를 되살린 페이지에서 가운데 단추로 누르는 것은 크롬의 가운데 단추 눌림과 같다: 페이지는 `auxclick`만 받고 `click`은 받지 않으며
/// (페이지의 평범한 눌림 처리기가 돌지 않는다), 링크는 새 탭에서 같은 머리로 열린다. 페이지가 `auxclick`을 막으면 크롬처럼 열지 않는다.
async fn copy_link_middle_click_matches_chrome(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let counts = |id: String| {
        let e = &e;
        async move { e.eval(&id, "JSON.stringify(window.CL)").await.as_str().unwrap_or("").to_string() }
    };
    // 크롬: 진짜 페이지에서 가운데 단추로 누른다
    let live = e.open("link-mid.html").await;
    e.ctl.activate(&live).await.map_err(err)?;
    sleep(300).await;
    // 열린 새 탭이 뒤에 있는가(크롬의 가운데 단추 눌림은 뒤에 연다): 그 탭 문서의 `visibilityState`
    let opened_hidden = |before: Vec<String>| {
        let e = &e;
        async move {
            let Some((t, _)) = page_targets(e).await.into_iter().find(|(t, u)| !before.contains(t) && u.ends_with("ref-target?c=midopen")) else { return Value::Null };
            let v = e.eval(&t, "document.visibilityState").await;
            let _ = e.cdp.browser("Target.closeTarget", json!({ "targetId": t })).await;
            v
        }
    };
    let before: Vec<String> = page_targets(&e).await.into_iter().map(|(t, _)| t).collect();
    let live_open = press_link(&e, &live, "midopen", 0, "middle").await?;
    let live_bg = opened_hidden(before).await;
    ensure(live_bg == json!("hidden"), format!("chrome's own middle click did not open the tab in the background: {live_bg}"))?;
    let live_counts = counts(live.clone()).await;
    let n0 = support::requests("ref-target").len();
    send_link_press(&e, &live, "midblock", 0, "middle").await?;
    sleep(2500).await;
    let live_blocked = support::requests("ref-target").into_iter().skip(n0).any(|r| r.query == "c=midblock");
    let live_counts_blocked = counts(live.clone()).await;
    ensure(live_counts == r#"{"click":0,"aux":1}"#, format!("chrome's own middle click is not what this test assumes: {live_counts}"))?;
    // 복사본에서
    let a = image_copy(&e, "link-mid.html?k=open").await?;
    let before: Vec<String> = page_targets(&e).await.into_iter().map(|(t, _)| t).collect();
    let copy_open = press_link(&e, &a, "midopen", 0, "middle").await.map_err(|m| format!("on the copy: {m}"))?;
    let copy_bg = opened_hidden(before).await;
    ensure(copy_bg == live_bg, format!("the middle click from the copy opened the new tab {copy_bg} (chrome: {live_bg}); {}", trace_since(mark)))?;
    ensure(wait_for(5000, || async { e.is_orig(&a, "link-mid.html?k=open").await }).await, "the copy did not revive")?;
    let copy_counts = counts(a.clone()).await;
    // (Referer는 각자 제 페이지 주소다: 복사본 쪽 페이지는 질의가 다르다)
    let like = copy_open.0 == e.orig("link-mid.html?k=open") && live_open.0 == e.orig("link-mid.html") && (&copy_open.1, &copy_open.2, &copy_open.3, &copy_open.4) == (&live_open.1, &live_open.2, &live_open.3, &live_open.4);
    ensure(like, format!("the middle click from the copy reached the site as {copy_open:?}, chrome {live_open:?}"))?;
    ensure(copy_counts == live_counts, format!("the revived page saw {copy_counts} (chrome {live_counts}): {}", trace_since(mark)))?;
    let b = image_copy(&e, "link-mid.html?k=block").await?;
    let n0 = support::requests("ref-target").len();
    send_link_press(&e, &b, "midblock", 0, "middle").await?;
    let pressed = || {
        let t = trace_since(mark);
        t.lines().find(|l| l.contains(&format!("link {b}: ")) && l.contains("pressed on the live page")).map(String::from)
    };
    ensure(wait_for(8000, || async { pressed().is_some() }).await, format!("the blocked link was not pressed on the revived page: {}", trace_since(mark)))?;
    sleep(2500).await;
    let copy_blocked = support::requests("ref-target").into_iter().skip(n0).any(|r| r.query == "c=midblock");
    let copy_counts_blocked = counts(b.clone()).await;
    ensure(copy_blocked == live_blocked, format!("a link whose auxclick the page blocks: opened from the copy {copy_blocked}, by chrome {live_blocked}"))?;
    // 진짜 페이지는 두 번 눌렀다(열린 것, 막힌 것). 복사본은 막힌 것 한 번만
    ensure(live_counts_blocked == r#"{"click":0,"aux":2}"# && copy_counts_blocked == r#"{"click":0,"aux":1}"#, format!("blocked: live {live_counts_blocked}, copy {copy_counts_blocked}"))?;
    ensure(pressed().is_some_and(|l| l.ends_with(": live-prevented")), format!("the prevented auxclick was not noticed: {:?}", pressed()))?;
    Ok(format!("open: {copy_open:?} in a {copy_bg} tab with the page seeing {copy_counts} like chrome; blocked by the page: opened {copy_blocked} like chrome ({live_blocked})"))
}

/// Alt(Option)를 누른 채 복사본의 링크를 누르면(크롬은 내려받는다) 가로채지 않는다: 되살리지 않고 브라우저가 예전처럼 복사본에서 맡는다.
/// (시험에서는 내려받기가 실제로 일어나지 않게 페이지 쪽 마지막 처리기에서 막고, 우리 기록 스크립트가 막지 않았는지만 본다.)
async fn copy_link_alt_click_is_left_to_the_browser(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = image_copy(&e, "link-ref.html?k=alt").await?;
    e.eval(&a, "window.__alt = null; addEventListener('click', (e) => { window.__alt = e.defaultPrevented; e.preventDefault(); })").await;
    send_link_press(&e, &a, "plain", 1, "left").await?;
    ensure(wait_for(3000, || async { e.eval(&a, "window.__alt").await != Value::Null }).await, "the click never reached the copy")?;
    let prevented = e.eval(&a, "window.__alt").await;
    sleep(1500).await;
    ensure(prevented == json!(false), "the copy's recorder took over the Alt-click")?;
    ensure(!trace_since(mark).contains(&format!("link {a}:")), format!("the Alt-click was sent to the live page: {}", trace_since(mark)))?;
    let u = e.url_of(&a).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &u), format!("the Alt-click revived the copy: {u}"))?;
    Ok("an Alt-click on a copy's link was left to the browser (no revive, not prevented)".into())
}

/// 되살렸더니 원래 주소가 다른 곳(로그인·정식 주소)으로 리다이렉트했다: 그 문서에서 누르지 않고(그 문서의 Referer가 간다) 예전처럼 Referer 없이 그 링크로 간다.
/// 같은 탭 링크는 이 탭에서, 새 탭 링크는 새 탭에서. 눌림을 잃지 않는다.
async fn copy_link_follows_the_old_way_when_the_page_redirects(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = image_copy(&e, "moved/link-ref.html?k=r1").await?;
    let same = press_link(&e, &a, "plain", 0, "left").await.map_err(|m| format!("{m}; {}", trace_since(mark)))?;
    ensure(same.0 == "-" && same.4 == "same tab", format!("same-tab link after a redirect: {same:?}; {}", trace_since(mark)))?;
    ensure(trace_since(mark).contains("instead of the page the link was on") && trace_since(mark).contains("followed the old way in this tab"), format!("not followed the old way: {}", trace_since(mark)))?;
    let b = image_copy(&e, "moved/link-ref.html?k=r2").await?;
    let new_tab = press_link(&e, &b, "blank", 0, "left").await.map_err(|m| format!("{m}; {}", trace_since(mark)))?;
    ensure(new_tab.0 == "-" && new_tab.3 == "-" && new_tab.4 == "new tab", format!("new-tab link after a redirect: {new_tab:?}; {}", trace_since(mark)))?;
    ensure(trace_since(mark).contains("followed the old way in a new tab"), format!("not opened the old way: {}", trace_since(mark)))?;
    ensure(e.url_of(&b).await == e.orig("blank.html?moved"), "the tab that redirected was moved away by a new-tab link")?;
    Ok(format!("after a redirect: same-tab link {same:?}, new-tab link {new_tab:?}"))
}

/// 되살린 페이지가 링크를 계속 다시 그린다(찾은 뒤 누르기 전에 사라질 수 있다): 그래도 눌림은 한 번씩 사이트에 닿는다(그 링크를 누르거나 같은 링크를 만들어 누른다).
async fn copy_link_survives_a_link_that_flickers(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    for k in 0..3 {
        let path = format!("link-flicker.html?k={k}");
        let a = image_copy(&e, &path).await?;
        let n0 = support::requests("ref-target").into_iter().filter(|r| r.query == "c=flick").count();
        let got = press_link(&e, &a, "flick", 0, "left").await.map_err(|m| format!("{k}: {m}; {}", trace_since(mark)))?;
        ensure(got.0 == e.orig(&path) && got.4 == "new tab", format!("{k}: {got:?}"))?;
        sleep(1500).await;
        let n = support::requests("ref-target").into_iter().filter(|r| r.query == "c=flick").count() - n0;
        ensure(n == 1, format!("{k}: the link reached the site {n} times"))?;
    }
    let t = trace_since(mark);
    Ok(format!("3 presses each reached the site once in a new tab ({} live, {} made)", t.matches("after the commit: live").count(), t.matches("after the commit: made").count()))
}

/// 양식 전송 결과(그 주소를 GET으로 불러오면 오류 응답이다)의 복사본에서 링크를 누르면 결과 주소를 GET으로 불러 보지 않고 곧바로 그 링크로 간다:
/// 눌림을 잃지 않고 양식도 다시 보내지 않는다. 한 줄 링크와 두 줄로 감긴 링크.
async fn copy_link_on_a_form_result_follows_the_link_directly(fx: &Arc<Fixtures>) -> Res {
    follow_receipt_link(fx, false).await?;
    follow_receipt_link(fx, true).await?;
    Ok("single-line and wrapped receipt links opened once without loading the result by GET or resubmitting the form".into())
}

async fn follow_receipt_link(fx: &Arc<Fixtures>, wrapped: bool) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| {
        s.restore_session = true;
        s.dwell_revive_ms = 0;
    })
    .await;
    e.ctl.restore_session().await;
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &button_of("gone")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-gone").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    if wrapped {
        let wrap = "(() => { const a = document.getElementById('away'); a.parentElement.style.width = '1px'; return a.getClientRects().length; })()";
        ensure(e.eval(&a, wrap).await == json!(2), "the receipt link did not wrap")?;
    }
    sleep(300).await;
    frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("post result: {m}"))?;
    let posts = support::hits("POST post-gone");
    let gets = support::hits("post-gone") - posts;
    e.ctl.activate(&a).await.map_err(err)?;
    let link = "(() => { const a = Array.from(document.querySelectorAll('a.l[href$=\"plain.html?away\"]')).pop(); if (!a) return null; const r = a.getBoundingClientRect(); return { x: r.left + 10, y: r.top + r.height / 2 }; })()";
    ensure(wait_for(8000, || async { e.eval(&a, link).await != Value::Null }).await, format!("the copy has no link: {}", e.url_of(&a).await))?;
    sleep(500).await;
    let fragments = e.eval(&a, "document.querySelectorAll('a.l[href$=\"plain.html?away\"]').length").await;
    ensure(fragments == json!(if wrapped { 2 } else { 1 }), format!("wrong number of link fragments: {fragments}"))?;
    let arrivals = || support::requests("plain.html").iter().filter(|r| r.query == "away").count();
    let before = arrivals();
    e.click_at(&a, link).await;
    ensure(wait_for(15_000, || async { e.is_orig(&a, "plain.html?away").await }).await, format!("the link was lost: tab at {}; {}", e.url_of(&a).await, trace_since(mark)))?;
    ensure(arrivals() == before + 1, "the receipt link did not reach its destination exactly once")?;
    ensure(support::hits("post-gone") - support::hits("POST post-gone") == gets, "the form result was loaded by GET before following the link")?;
    ensure(support::hits("POST post-gone") == posts, "the form was sent again")?;
    let t = trace_since(mark);
    ensure(t.contains("following it directly") && t.contains("followed directly in this tab: sent"), format!("not followed directly: {t}"))?;
    Ok("the link was followed directly from the form result's copy".into())
}

/// 양식 전송 결과의 주소가 POST만 받는다(GET이면 405 오류 문서: 공공 민원 사이트의 상세 화면). 그 복사본의 메뉴 링크는 크롬에서 진짜 페이지의 링크를 누른 것처럼
/// 그 링크로 간다: 결과 주소를 GET으로 먼저 불러 보지 않고(오류 화면이 비치고 눌림을 잃었다) 양식도 다시 보내지 않는다.
/// 이미지 복사본과 HTML 복사본, GET이 이미 실패해 눌러야만 여는 복사본, 새 탭으로 여는 눌림(Cmd)을 모두 본다.
async fn post_only_copy_links_go_where_they_point(fx: &Arc<Fixtures>) -> Res {
    let mut rows = Vec::new();
    for html in [false, true] {
        rows.push(post_only_copy_link(fx, html).await?);
    }
    Ok(rows.join("; "))
}

async fn post_only_copy_link(fx: &Arc<Fixtures>, html: bool) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let kind = if html { "html" } else { "image" };
    let e = Env::new(fx, |s| {
        s.restore_session = true;
        s.hybrid_copy = html;
    })
    .await;
    e.ctl.restore_session().await;
    let gets = || support::hits("post-only") - support::hits("POST post-only");
    // POST 결과를 얼려 복사본이 보이게 한다
    let frozen = || {
        let e = &e;
        async move {
            let a = e.open("post-form.html").await;
            e.ctl.activate(&a).await.map_err(err)?;
            sleep(300).await;
            e.click_at(&a, &button_of("only")).await;
            ensure(wait_for(8000, || async { e.is_orig(&a, "post-only").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
            sleep(300).await;
            frozen_info(&e.freeze_after_hiding(&a).await).map_err(|m| format!("{kind}: post result: {m}"))?;
            e.ctl.activate(&a).await.map_err(err)?;
            // HTML 복사본의 검증은 동결 뒤에 끝난다: HTML 복사본이 될 때까지 다시 연다
            let want = if html { "!!document.querySelector('base[href]')" } else { "!!document.querySelector('a.l')" };
            let shown = format!("document.readyState === 'complete' && {want} && [...document.querySelectorAll('a[href]')].some((a) => a.href.endsWith('c=pnav'))");
            for _ in 0..10 {
                if wait_for(2000, || async { e.eval(&a, &shown).await == json!(true) }).await {
                    sleep(800).await;
                    return Ok::<String, String>(a);
                }
                e.eval(&a, "location.reload()").await;
            }
            Err(format!("{kind}: the copy did not open: {}", e.url_of(&a).await))
        }
    };
    let mut rows = Vec::new();
    // 1. 복사본의 메뉴 링크(같은 탭): 평범한 링크, 두 줄로 감긴 메뉴 링크(메뉴 표지 `aria-selected`가 있다)
    let posts = support::hits("POST post-only");
    for c in ["pnav", "pwrap"] {
        let a = frozen().await?;
        let g0 = gets();
        let t0 = trace_since(mark).len();
        let got = press_link(&e, &a, c, 0, "left").await.map_err(|m| format!("{kind}: {m}; {}", trace_since(mark)))?;
        ensure(got.4 == "same tab", format!("{kind}: {c} did not open in the tab: {got:?}; {}", trace_since(mark)))?;
        // 크롬처럼 결과 문서를 Referer로 싣고, 다른 사이트에서 온 요청(복사본의 출처)이 아니다
        ensure(got.0 == e.orig("post-only") && got.1 != "cross-site", format!("{kind}: {c} reached the site as {got:?} (chrome: Referer is the form result, same-origin)"))?;
        // 평범한 링크는 결과 주소를 GET으로 불러 보지 않고 곧바로 간다. 스크립트가 맡은 링크(`aria-selected`)는 되살려 보고(GET이 405여서) 복사본에서 못 누르는 두 줄 링크도 버리지 않는다
        if c == "pnav" {
            ensure(gets() == g0, format!("{kind}: {c}: the form result was tried by GET before following the link; {}", trace_since(mark)))?;
        } else {
            let t = trace_since(mark);
            ensure(gets() == g0 + 1 && !t[t0..].contains("following it directly") && !t[t0..].contains("dropped"), format!("{kind}: {c}: a scripted link must go the revive way and never be dropped (GETs {g0} -> {}); {}", gets(), &t[t0..]))?;
        }
        rows.push(format!("{c} {got:?}"));
    }
    // 2. 새 탭으로 여는 눌림(Cmd), `target=_blank` 링크: 이 탭은 복사본에 그대로
    let b = frozen().await?;
    let g0 = gets();
    let blank = press_link(&e, &b, "pnew", 0, "left").await.map_err(|m| format!("{kind}: _blank: {m}; {}", trace_since(mark)))?;
    ensure(blank.4 == "new tab", format!("{kind}: the _blank link did not open a new tab: {blank:?}"))?;
    rows.push(format!("_blank {blank:?}"));
    let got = press_link(&e, &b, "pnav2", 4, "left").await.map_err(|m| format!("{kind}: cmd: {m}; {}", trace_since(mark)))?;
    ensure(got.4 == "new tab", format!("{kind}: cmd-click did not open a new tab: {got:?}"))?;
    sleep(1000).await;
    ensure(tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&b).await) && (gets() == g0), format!("{kind}: the cmd-click moved the copy tab or tried the form result: {}", e.url_of(&b).await))?;
    rows.push(format!("cmd {got:?}"));
    // 3. 복사본을 보다가 결과 주소를 GET으로 불러 봤더니 405여서 복사본으로 돌아온 뒤(눌러야만 여는 복사본) 메뉴 링크를 누른다:
    // 평범한 메뉴 링크, 두 줄로 감긴 메뉴 링크(메뉴 표지 `aria-selected`가 있다)
    for c in ["pnav", "pwrap"] {
        let mut s = e.ctl.settings();
        s.dwell_revive_ms = 0;
        e.ctl.set_settings(s);
        let h = frozen().await?;
        let g0 = gets();
        let mut s = e.ctl.settings();
        s.dwell_revive_ms = 150;
        e.ctl.set_settings(s);
        e.ctl.activate(&e.open("blank.html").await).await.map_err(err)?;
        e.ctl.activate(&h).await.map_err(err)?;
        ensure(wait_for(10_000, || async { gets() > g0 }).await, format!("{kind}: viewing the copy never tried the address"))?;
        let back = wait_for(10_000, || async { let u = e.url_of(&h).await; tabripple_core::frozen_url::is_frozen(FETCH_BASE, &u) && u.contains("n=1") }).await;
        ensure(back, format!("{kind}: did not return to the copy after the 405: {}", e.url_of(&h).await))?;
        let shown = format!("document.readyState === 'complete' && [...document.querySelectorAll('a[href]')].some((a) => a.href.endsWith('c={c}'))");
        ensure(wait_for(10_000, || async { e.eval(&h, &shown).await == json!(true) }).await, format!("{kind}: the returned copy has no {c} link"))?;
        sleep(800).await;
        let g1 = gets();
        let got = press_link(&e, &h, c, 0, "left").await.map_err(|m| format!("{kind}: {c} after the 405: {m}; {}", trace_since(mark)))?;
        ensure(got.4 == "same tab" && gets() == g1, format!("{kind}: {c} after the 405: {got:?}, GETs {g1} -> {}; {}", gets(), trace_since(mark)))?;
        rows.push(format!("{c} after the 405 {got:?}"));
    }
    ensure(support::hits("POST post-only") == posts + 5, "the form was sent again")?;
    Ok(format!("{kind}: {}", rows.join(", ")))
}

/// 되살리는 동안(되살린 페이지의 링크들이 2.5초 늦게 온다) 링크를 둘 Cmd로 누르면(복사본에서 하나, 덮개 위에서 하나) 둘 다 누른 차례대로 한 번씩
/// 되살린 페이지에서 누른다(뒤의 것이 앞의 것을 지우지 않는다).
async fn copy_link_queues_clicks_during_a_slow_revive(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "slow/link-ref.html?ms=2500&k=q";
    let a = image_copy(&e, path).await?;
    // 덮개 위에서 누를 자리: 복사본에서 잰 `plain` 링크의 자리(덮개는 복사본의 그림이고 그 아래 되살린 문서에는 아직 링크가 없다)
    let at = e.eval(&a, "(() => { const r = [...document.querySelectorAll('a[href]')].find((a) => a.href.endsWith('c=plain')).getBoundingClientRect(); return { x: r.left + 20, y: r.top + r.height / 2 }; })()").await;
    let (Some(x), Some(y)) = (at["x"].as_f64(), at["y"].as_f64()) else { return Err(format!("no plain link on the copy: {at}")) };
    let n0 = support::requests("ref-target").len();
    send_link_press(&e, &a, "cmd", 4, "left").await?;
    ensure(wait_for(5000, || async { e.is_orig(&a, path).await }).await, "the copy did not revive")?;
    sleep(500).await;
    let s = e.session(&a).await;
    let p = e.eval(&a, "document.querySelectorAll('a[href]').length").await;
    ensure(p == json!(0), format!("the live links came too early for this test: {p}"))?;
    for t in ["mouseMoved", "mousePressed", "mouseReleased"] {
        let mut q = json!({ "type": t, "x": x, "y": y, "modifiers": 4 });
        if t != "mouseMoved" {
            q["button"] = json!("left");
            q["clickCount"] = json!(1);
            q["buttons"] = json!(if t == "mousePressed" { 1 } else { 0 });
        }
        e.cdp.page(&s, "Input.dispatchMouseEvent", q).await.map_err(err)?;
    }
    let got = || support::requests("ref-target").into_iter().skip(n0).filter(|r| r.query == "c=cmd" || r.query == "c=plain").collect::<Vec<_>>();
    ensure(wait_for(15_000, || async { got().len() >= 2 }).await, format!("not both links reached the site: {:?}; {}", got(), trace_since(mark)))?;
    sleep(2000).await;
    let got = got();
    let order: Vec<&str> = got.iter().map(|r| r.query.as_str()).collect();
    ensure(order == ["c=cmd", "c=plain"], format!("the links reached the site as {order:?}"))?;
    let page = e.orig(path);
    ensure(got.iter().all(|r| r.referer.as_deref() == Some(page.as_str()) && r.site.as_deref() == Some("same-origin")), format!("not from the live page: {got:?}"))?;
    ensure(trace_since(mark).contains("queued behind an earlier link click"), format!("the second click was not queued: {}", trace_since(mark)))?;
    // 덮개 위에서 누른 링크도 동결 때 적은 속성을 안다(되살린 뒤에는 복사본이 지워졌다)
    ensure(!trace_since(mark).contains("an unrecorded link"), format!("the link pressed on the cover lost its recorded attributes: {}", trace_since(mark)))?;
    Ok(format!("two Cmd-clicks during the revive reached the site once each in order {order:?}, both from the live page"))
}

/// 복사본에서 같은 탭 링크를 누르고(되살린 페이지의 링크는 4초 늦게 온다) 덮개 위에서 Cmd로 새 탭 링크를 누른 뒤, 그 링크들이 눌리기 전에 사용자가 그 탭에서
/// 스스로 이동한다(주소창에 친 주소, 새로고침, 뒤로 가기): 같은 탭 눌림은 버리고(사용자가 간 페이지를 옛 링크로 덮어쓰지 않는다) 새 탭 눌림은 그대로 연다.
async fn copy_link_drops_same_tab_clicks_when_the_user_navigates(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let mut rows = Vec::new();
    for how in ["typed", "reload", "back"] {
        let path = format!("slow/link-ref.html?ms=4000&k=user-{how}");
        let a = if how == "back" {
            // 뒤로 갈 곳이 있는 탭: 빈 페이지에서 그 페이지로 간 뒤 동결한다
            let a = e.open("blank.html?before").await;
            let s = e.session(&a).await;
            e.cdp.page(&s, "Page.navigate", json!({ "url": e.orig(&path) })).await.map_err(err)?;
            let loaded = "document.readyState === 'complete' && !!document.querySelector('a[href]')";
            ensure(wait_for(10_000, || async { e.is_orig(&a, &path).await && e.eval(&a, loaded).await == json!(true) }).await, "back: the page did not load")?;
            sleep(300).await;
            frozen_info(&e.freeze_after_hiding(&a).await)?;
            e.ctl.activate(&a).await.map_err(err)?;
            let image_copy = "document.readyState === 'complete' && !!document.querySelector('a.l')";
            ensure(wait_for(10_000, || async { e.eval(&a, image_copy).await == json!(true) }).await, "back: the copy did not open")?;
            sleep(800).await;
            a
        } else {
            image_copy(&e, &path).await?
        };
        // 덮개 위에서 누를 자리: 복사본에서 잰 `cmd` 링크의 자리
        let at = e.eval(&a, "(() => { const r = [...document.querySelectorAll('a[href]')].find((a) => a.href.endsWith('c=cmd')).getBoundingClientRect(); return { x: r.left + 20, y: r.top + r.height / 2 }; })()").await;
        let (Some(x), Some(y)) = (at["x"].as_f64(), at["y"].as_f64()) else { return Err(format!("{how}: no cmd link on the copy: {at}")) };
        let n0 = support::requests("ref-target").len();
        send_link_press(&e, &a, "plain", 0, "left").await?;
        ensure(wait_for(5000, || async { e.is_orig(&a, &path).await }).await, format!("{how}: the copy did not revive"))?;
        sleep(300).await;
        let s = e.session(&a).await;
        for t in ["mouseMoved", "mousePressed", "mouseReleased"] {
            let mut q = json!({ "type": t, "x": x, "y": y, "modifiers": 4 });
            if t != "mouseMoved" {
                q["button"] = json!("left");
                q["clickCount"] = json!(1);
                q["buttons"] = json!(if t == "mousePressed" { 1 } else { 0 });
            }
            e.cdp.page(&s, "Input.dispatchMouseEvent", q).await.map_err(err)?;
        }
        let queued = format!("link {a}: queued behind");
        ensure(wait_for(3000, || async { trace_since(mark).contains(&queued) }).await, format!("{how}: the Cmd-click was not queued: {}", trace_since(mark)))?;
        let p = e.eval(&a, "document.querySelectorAll('a[href]').length").await;
        ensure(p == json!(0), format!("{how}: the live links came too early for this test: {p}"))?;
        // 사용자가 스스로 이동한다
        let lands = match how {
            "typed" => {
                let to = e.orig("blank.html?typed");
                e.cdp.page(&s, "Page.navigate", json!({ "url": to, "transitionType": "typed" })).await.map_err(err)?;
                to
            }
            "reload" => {
                e.cdp.page(&s, "Page.reload", json!({})).await.map_err(err)?;
                e.orig(&path)
            }
            _ => {
                let h = e.cdp.page(&s, "Page.getNavigationHistory", json!({})).await.map_err(err)?;
                let i = h["currentIndex"].as_u64().unwrap_or(0) as usize;
                let back = h["entries"][i.saturating_sub(1)]["id"].clone();
                e.cdp.page(&s, "Page.navigateToHistoryEntry", json!({ "entryId": back })).await.map_err(err)?;
                e.orig("blank.html?before")
            }
        };
        let since = || support::requests("ref-target").into_iter().skip(n0).collect::<Vec<_>>();
        ensure(wait_for(15_000, || async { since().iter().any(|r| r.query == "c=cmd") }).await, format!("{how}: the new-tab click queued before the user's navigation did not open: {}", trace_since(mark)))?;
        // 되살린 페이지의 링크가 왔을(4초) 때를 넘겨 기다린다: 같은 탭 링크가 그때 눌리면 사이트에 닿는다
        sleep(5500).await;
        let plain = since().iter().filter(|r| r.query == "c=plain").count();
        ensure(plain == 0, format!("{how}: the same-tab link was still followed after the user's navigation: {}", trace_since(mark)))?;
        let u = e.url_of(&a).await;
        ensure(u == lands, format!("{how}: the tab is at {u}, not where the user went ({lands})"))?;
        let t = trace_since(mark);
        let dropped = t.lines().any(|l| l.contains(&format!("link {a}: ")) && l.contains("the same-tab click is dropped"));
        ensure(dropped, format!("{how}: the drop was not logged: {t}"))?;
        rows.push(format!("{how}: the same-tab click was dropped, the Cmd-click opened"));
    }
    Ok(rows.join("; "))
}

/// 해시 길로 화면을 고르는 앱(`#/orders/A`)의 복사본에서 링크를 눌렀는데 되살린 페이지가 다른 화면(`#/orders/B`)에 닿았다: 그 화면에서 누르지 않고
/// 다른 문서에 닿았을 때처럼 예전 방식(Referer 없이 이 탭에서)으로 간다. 같은 화면(`#/orders/A`)에 닿으면 그 페이지의 링크를 누른다.
async fn copy_link_does_not_press_on_another_hash_route(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = image_copy(&e, "link-route.html?k=move#/orders/A").await?;
    let moved = press_link(&e, &a, "route", 0, "left").await.map_err(|m| format!("moved: {m}; {}", trace_since(mark)))?;
    let t = trace_since(mark);
    let line = |tab: &str, what: &str| t.lines().any(|l| l.contains(&format!("link {tab}: ")) && l.contains(what));
    ensure(moved.0 == "-" && moved.4 == "same tab", format!("pressed on another hash route: {moved:?}; {t}"))?;
    ensure(line(&a, "instead of the page the link was on") && line(&a, "followed the old way in this tab"), format!("not followed the old way: {t}"))?;
    ensure(!line(&a, "pressed on the live page"), format!("pressed on the live page of another route: {t}"))?;
    let b = image_copy(&e, "link-route.html?k=stay#/orders/A").await?;
    let stay = press_link(&e, &b, "route", 0, "left").await.map_err(|m| format!("stay: {m}; {}", trace_since(mark)))?;
    let page = e.orig("link-route.html?k=stay");
    ensure(stay.0 == page && stay.1 == "same-origin" && stay.4 == "same tab", format!("the same route: {stay:?}"))?;
    let t = trace_since(mark);
    ensure(t.lines().any(|l| l.contains(&format!("link {b}: ")) && l.contains("pressed on the live page")), format!("not pressed on the same route: {t}"))?;
    Ok(format!("another hash route: {moved:?} (the old way); the same route: {stay:?} (pressed on the live page)"))
}

/// SPA 머리(App Store Connect)의 복사본에서 위 메뉴의 링크를 누르면, 되살린 페이지에 같은 주소의 링크가 접힌 모바일 메뉴(display:none)에 하나 더 있어도
/// 보이는 그 링크를 한 번 눌러 페이지의 라우터가 화면을 바꾼다. 그려지지 않은 링크는 사용자가 누른 링크일 수 없다.
async fn copy_link_presses_the_shown_link_when_a_hidden_menu_repeats_it(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let a = image_copy(&e, "spa-nav.html?k=n&v=app").await?;
    send_link_press(&e, &a, "trends-n", 0, "left").await?;
    let dest = e.orig("spa-nav.html?k=n&v=trends&c=trends-n");
    let routed = wait_for(15_000, || async { e.url_of(&a).await == dest && e.eval(&a, "document.getElementById('view').textContent").await == json!("trends") }).await;
    ensure(routed, format!("the click was lost: the tab is at {}; {}", e.url_of(&a).await, trace_since(mark)))?;
    ensure(wait_for(5000, || async { uncovered(&e, &a).await }).await, format!("the cover never came down; {}", trace_since(mark)))?;
    let t = trace_since(mark);
    let pressed = t.lines().filter(|l| l.contains(&format!("link {a}: ")) && l.contains("pressed on the live page")).collect::<Vec<_>>();
    ensure(pressed.len() == 1 && pressed[0].ends_with(": live"), format!("want one press of the page's own link: {pressed:?}"))?;
    Ok(format!("the router showed the trends view after one press of the shown link: {}", pressed[0].rsplit(": ").next().unwrap_or("")))
}

/// App Store Connect의 머리(`amp-nav`)처럼 위 메뉴가 열린 그림자 루트 안 `<slot>`의 대체 내용이어도, 복사본에서 그 링크를 누르면 되살린 페이지에서
/// 그 링크를 한 번 눌러 페이지의 라우터가 화면을 바꾼다. 이미지 복사본은 그림자 루트 안의 링크도 적어 그 앵커를 둔다. HTML 복사본의 메뉴 링크(role=menuitem:
/// 스크립트가 맡은 링크로 적혀 만들어 누르지 않는다)는 되살린 페이지가 load 뒤 0.9초에야 머리를 그려도 그 링크가 나타나기를 기다려 누른다.
/// 예전에는 load 뒤 0.6초(`LATE_RENDER`)에 아직 없는 링크를 누르려다 거절당해 말없이 되살리기만 하고 눌림을 잃었다.
async fn copy_link_presses_a_late_link_inside_an_open_shadow_root(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let mut rows = Vec::new();
    for (html, k, query) in [(false, "i", ""), (true, "h", "&menu=1&late=900")] {
        let e = Env::new(fx, |s| s.hybrid_copy = html).await;
        let path = format!("shadow-nav.html?k={k}&v=app{query}");
        let a = if html { html_copy_of(&e, &path).await?.0 } else { image_copy(&e, &path).await? };
        send_link_press(&e, &a, &format!("trends-{k}"), 0, "left").await?;
        let dest = e.orig(&format!("shadow-nav.html?k={k}&v=trends&c=trends-{k}"));
        let routed = wait_for(15_000, || async { e.url_of(&a).await == dest && e.eval(&a, "document.getElementById('view').textContent").await == json!("trends") }).await;
        ensure(routed, format!("html {html}: the click was lost: the tab is at {}; {}", e.url_of(&a).await, trace_since(mark)))?;
        let t = trace_since(mark);
        let pressed = t.lines().filter(|l| l.contains(&format!("link {a}: ")) && l.contains("pressed on the live page")).collect::<Vec<_>>();
        ensure(pressed.len() == 1 && pressed[0].ends_with(": live"), format!("html {html}: want one press of the page's own link: {pressed:?}"))?;
        rows.push(format!("{} copy: {}", if html { "html" } else { "image" }, pressed[0].rsplit_once(": a ").map_or("", |p| p.1)));
    }
    Ok(rows.join("; "))
}

/// 되살린 페이지에서 같은 주소의 링크를 고를 때 `target`이 정확히 같아야 그 링크다(빈 값과 `_self`는 같다): 동결 때 `target="win1"`이던 링크는
/// 되살린 페이지의 같은 탭 링크를 누르지 않고 적은 `target`으로 만들어 누르며(새 탭), `_self`였던 링크와 같은 이름의 창을 여는 링크는 되살린 페이지의 링크를 누른다.
async fn copy_link_matches_the_link_target_exactly(fx: &Arc<Fixtures>) -> Res {
    let mark = std::fs::metadata(revive_trace()).map(|m| m.len() as usize).unwrap_or(0);
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let mut rows = Vec::new();
    // (링크, 목적지가 열린 곳, 되살린 페이지에서 누른 것)
    for (c, place, pressed) in [("tnamed", "new tab", ": made"), ("tself", "same tab", ": live"), ("tsame", "new tab", ": live")] {
        let a = image_copy(&e, &format!("link-target.html?k={c}")).await?;
        let got = press_link(&e, &a, c, 0, "left").await.map_err(|m| format!("{c}: {m}; {}", trace_since(mark)))?;
        ensure(got.4 == place, format!("{c}: opened in {}, want {place}: {got:?}; {}", got.4, trace_since(mark)))?;
        let t = trace_since(mark);
        let line = t.lines().find(|l| l.contains(&format!("link {a}: ")) && l.contains("pressed on the live page")).unwrap_or("").to_string();
        ensure(line.ends_with(pressed), format!("{c}: want{pressed}, got {line:?}"))?;
        rows.push(format!("{c}: {} ({})", got.4, pressed.trim_start_matches(": ")));
    }
    Ok(rows.join("; "))
}

/// `copy-cursor.html`에서 시험할 자리(뷰포트 좌표, 스크롤 0): 살아 있는 페이지에서 잰다. 글자 자리는 그 글의 첫 낱말 가운데.
const CURSOR_POINTS: &str = "(() => {
  const $ = (s) => document.querySelector(s);
  const mid = (el) => { const r = el.getClientRects()[0] || el.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; };
  const word = (s, n) => { const t = $(s).firstChild, g = document.createRange(); g.setStart(t, 0); g.setEnd(t, n); const b = g.getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; };
  const st = $('#story').getBoundingClientRect();
  return { plain: [1100, 650], para: word('#para', 5), il: mid($('#il')), btn: mid($('#btn')), nat: mid($('#nat')), q: mid($('#q')), card: mid($('#card')),
    under: word('#under', 4), blk: mid($('#blk')), dark: word('#dark', 4), dl: mid($('#dl')), dbl: mid($('#dbl')), story: [st.right - 24, st.bottom - 14],
    acabs: mid($('#pabs a')), acfix: mid($('#pfix a')), acflow: mid($('#pflow a')) };
})()";

/// 찾을 말마다 `window.find`가 찾은 수와 찾은 자리들(문서 좌표 [x, y, 폭, 높이]). 말마다 맨 위에서 다시 찾는다.
const FIND_ALL: &str = "((qs) => { const s = getSelection(), out = {}; for (const q of qs) { scrollTo(0, 0); s.removeAllRanges(); const rs = [];
  while (rs.length < 10 && window.find(q, false, false, false)) { const r = s.getRangeAt(0).getBoundingClientRect(); rs.push([r.left + scrollX, r.top + scrollY, r.width, r.height]); }
  out[q] = rs; } s.removeAllRanges(); scrollTo(0, 0); return out; })";

/// 복사본의 글자 층에서 살아 있는 페이지의 글자 상자(`[글, x, y, 폭]`)와 같은 글의 `.t`를 찾아 x·y·폭의 차이를 잰다: 찾은 수, 가장 큰 차이, 1px를 넘은 상자(앞 5개).
/// 글자 층은 이모지 모양 선택자(U+FE0F)를 뺀 글을 둔다.
const GEO_BOXES: &str = "((boxes) => { const by = new Map(); for (const t of document.querySelectorAll('.t')) by.set(t.textContent, t);
  let n = 0, max = 0; const bad = []; for (const [s, x, y, w] of boxes) { const t = by.get(s.replace(/\\uFE0F/g, '')); if (!t) { bad.push([s, 'missing']); continue; } n++;
    const r = t.getBoundingClientRect(), d = Math.max(Math.abs(r.left + scrollX - x), Math.abs(r.top + scrollY - y), Math.abs(r.width - w)); max = Math.max(max, d);
    if (d > 1) bad.push([s, +(r.left + scrollX - x).toFixed(2), +(r.top + scrollY - y).toFixed(2), +(r.width - w).toFixed(2)]); }
  return { n, max: +max.toFixed(3), bad: bad.slice(0, 5), nbad: bad.length }; })";

/// 이미지 복사본에서 찾기(`window.find`, 크로미움의 찾기와 같은 이어 읽기)가 살아 있는 페이지와 같다: 같은 말을 같은 수만큼 찾고, 찾은 자리는 살아 있는 페이지에서 찾은 낱말 위다.
/// 인라인 요소로 나뉜 낱말(`s<b>pli</b>t`)과 링크에 걸친 구절, 글자 사이를 띄운 글, 좁은 칸에서 줄이 바뀐 구절과 줄 끝에서 끊긴 한글 낱말, 고정 머리글,
/// 화면에서 숨긴 건너뛰기 링크(1px 상자라 글자마다 줄이 바뀐다)를 찾는다. 찾기가 끊어 읽는 곳(`<br>`, inline-block)을 넘는 구절은 어느 쪽에서도 찾지 못한다.
/// 의사 요소의 글(`::before` 이름표)은 어느 쪽에서도 찾지 못하고, 링크 뒤의 절대 배치 표지(`::after`)가 있어도 링크에 걸친 구절을 찾는다.
/// 모두 골라도 고를 수 없던 글(`user-select: none`)은 어느 쪽에서도 고른 글에 들지 않는다.
/// 예전 복사본은 글자 상자마다 따로 둔 절대 배치 상자라 상자를 넘는 말을 하나도 찾지 못했다.
/// 한글·공백·라틴 글자·숫자가 섞인 한 줄에서 찾은 낱말의 칠은 살아 있는 페이지의 그 낱말에서 양 끝 모두 글자 크기의 0.6배 안에 있다(글자 폭이 모두 같으면 고르게 퍼져 벗어났다).
/// 글자 층의 사각형은 살아 있는 페이지의 글자 상자와 x·y·폭 모두 1px 안에서 같다: 아랍 문자(글자 사이를 띄우지 않는다)와 이모지 연쇄, 결합 부호, 인도계·타이 문자도,
/// 3000개의 상자가 이어진 문단의 끝까지도(반올림이 쌓여 23px 밀렸다). 아랍 문자 구절과 아랍·영어가 섞인 줄, 이모지가 든 구절을 찾는다.
/// 첫 글자(`::first-letter`)로 시작하는 낱말을 찾고, 띄운 첫 글자(드롭 캡)와 뒤의 글을 잇는 말은 어느 쪽에서도 찾지 못한다.
/// 찾기가 끊어 읽는 요소(인라인 그림, 숨긴 그림, 스크립트, 글이 든 SVG, 단추, 입력 칸, 빈 블록, `pre`의 줄바꿈, 표 칸, 플렉스 항목)를 넘는 말은 어느 쪽에서도 찾지 못하고,
/// 끊지 않는 요소(글 없는 SVG, 캔버스, 빈 inline-block, 빈 절대 배치 상자)를 넘는 말은 양쪽에서 찾는다.
async fn image_copy_find_matches_the_live_page(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    const QUERIES: [&str; 38] = [
        "Pinned Header Title", "본문 바로가기", "split", "word and linked", "linked phrase continues", "spaced letters here", "phrase across the narrow column",
        "줄바꿈됩니다", "좁은 칸에서", "한국어 문장이", "line second", "alpha beta", "beta gamma", "or just-in-time compiled", "Label", "tagged words", "needle", "needle two",
        "مرحبا بالعالم الجميل", "list قائمة الأسعار for", "Love ❤️ it",
        "Inline drop", "The quick", "quick fox",
        "picture", "photos", "script", "vector", "drax", "canvas", "spacer", "iconed", "submit", "input", "stopped", "one line", "cellmate", "flexbox",
    ];
    let a = e.open("copy-find.html").await;
    e.ready(&a).await;
    const MIX: [&str; 8] = ["12월", "날씨", "예보", "Illinois", "Weather", "Alerts", "발표", "www.example.test"];
    let qs = serde_json::to_string(&QUERIES[..]).map_err(err)?;
    let mix = serde_json::to_string(&MIX).map_err(err)?;
    let live = e.eval(&a, &format!("{FIND_ALL}({qs})")).await;
    let live_mix = e.eval(&a, &format!("{FIND_ALL}({mix})")).await;
    // `.geo` 안의 글자 상자들(문서 좌표 [글, x, y, 폭]): 상자마다 글이 다르다
    const LIVE_BOXES: &str = "[...document.querySelectorAll('.geo span')].map((s) => { const g = document.createRange(); g.selectNodeContents(s); const r = g.getBoundingClientRect(); return [s.textContent, r.left + scrollX, r.top + scrollY, r.width]; })";
    let live_geo = e.eval(&a, LIVE_BOXES).await;
    // 모두 골라 옮기는 글: 고를 수 없는 글(`user-select: none`)은 들지 않는다
    const PICK_ALL: &str = "(() => { const s = getSelection(); s.selectAllChildren(document.body); const t = s.toString(); s.removeAllRanges(); return ['before', 'locked', 'after'].filter((w) => t.includes(w)).join(); })()";
    let live_pick = e.eval(&a, PICK_ALL).await;
    ensure(live_pick == json!("before,after"), format!("select-all on the live page picks {live_pick}"))?;
    let n = |v: &Value, q: &str| v[q].as_array().map_or(0, Vec::len);
    let found: Vec<usize> = QUERIES.iter().map(|q| n(&live, q)).collect();
    let want = [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 1, 0, 1, 2, 1, 1, 1, 1, 1, 0, 1, 0, 0, 0, 1, 0, 1, 1, 1, 0, 0, 0, 0, 0, 0];
    ensure(found == want, format!("the live page finds {found:?}: the fixture is not what this test expects"))?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let shown = "document.readyState === 'complete' && !!document.getElementById('p') && document.fonts.status === 'loaded'";
    ensure(wait_for(10_000, || async { e.eval(&a, shown).await == json!(true) }).await, "the image copy did not open")?;
    let font = e.eval(&a, "[...document.fonts].map((f) => f.family + ':' + f.status).join()").await;
    ensure(font.as_str().is_none_or(|f| f.split(',').all(|f| f.is_empty() || f.ends_with(":loaded"))), format!("the text layer's fonts did not load: {font}"))?;
    sleep(300).await;
    let copy = e.eval(&a, &format!("{FIND_ALL}({qs})")).await;
    let copy_mix = e.eval(&a, &format!("{FIND_ALL}({mix})")).await;
    let over = |l: &Value, c: &Value| {
        let f = |v: &Value, i: usize| v[i].as_f64().unwrap_or(0.0);
        f(l, 0) < f(c, 0) + f(c, 2) + 1.0 && f(c, 0) < f(l, 0) + f(l, 2) + 1.0 && f(l, 1) < f(c, 1) + f(c, 3) + 1.0 && f(c, 1) < f(l, 1) + f(l, 3) + 1.0
    };
    let mut bad = Vec::new();
    for q in QUERIES {
        let (l, c) = (live[q].as_array().cloned().unwrap_or_default(), copy[q].as_array().cloned().unwrap_or_default());
        if l.len() != c.len() || !l.iter().all(|r| c.iter().any(|k| over(r, k))) {
            bad.push(format!("{q}: live {l:?} copy {c:?}"));
        }
    }
    ensure(bad.is_empty(), format!("find on the copy differs from the live page: {}", bad.join("; ")))?;
    let copy_pick = e.eval(&a, PICK_ALL).await;
    ensure(copy_pick == live_pick, format!("select-all on the copy picks {copy_pick}, the live page {live_pick}"))?;
    // 한글·공백·라틴 글자·숫자가 섞인 한 줄(`#mix`, 16px): 찾은 낱말의 칠이 살아 있는 페이지의 그 낱말에서 양 끝 모두 글자 크기의 0.6배 안에 있다
    let (mut worst, mut off) = (0.0f64, Vec::new());
    for q in MIX {
        let (l, c) = (live_mix[q].as_array().cloned().unwrap_or_default(), copy_mix[q].as_array().cloned().unwrap_or_default());
        let f = |v: &Value, i: usize| v[i].as_f64().unwrap_or(0.0);
        let err = |r: &Value, k: &Value| (f(r, 0) - f(k, 0)).abs().max((f(r, 0) + f(r, 2) - f(k, 0) - f(k, 2)).abs());
        for r in &l {
            let best = c.iter().filter(|k| (f(r, 1) - f(k, 1)).abs() < 8.0).map(|k| err(r, k)).fold(f64::INFINITY, f64::min);
            worst = worst.max(best);
            if best > 0.6 * 16.0 {
                off.push(format!("{q}: live {r:?} copy {c:?}"));
            }
        }
    }
    ensure(off.is_empty(), format!("find highlights on the mixed line miss the live words by more than 0.6 em: {}", off.join("; ")))?;
    // 글자 층의 사각형(`.t`)이 살아 있는 페이지의 그 글자 상자와 x·y·폭 모두 1px 안에서 같다(누른 자리의 글이 상자를 4px까지만 봐준다): 3000개의 상자가 이어진 문단의 뒤쪽까지
    let geo = e.eval(&a, &format!("({GEO_BOXES})({live_geo})")).await;
    ensure(geo["n"].as_u64() == live_geo.as_array().map(|v| v.len() as u64) && geo["bad"].as_array().is_some_and(|b| b.is_empty()), format!("text layer boxes drift from the live text boxes: {geo}"))?;
    Ok(format!(
        "{} queries: the copy finds what the live page finds, over the same words; select-all leaves out the same unselectable words; on the mixed line the highlights are within {worst:.1}px of the live words; {} text boxes within {}px",
        QUERIES.len(),
        geo["n"],
        geo["max"]
    ))
}

/// 이미지 복사본의 (x, y)에 있는 것과 그 커서: `커서|태그.클래스`.
async fn cursor_at(e: &Env, id: &str, x: f64, y: f64) -> String {
    let v = e.eval(id, &format!("(() => {{ const el = document.elementFromPoint({x}, {y}); return el ? getComputedStyle(el).cursor + '|' + el.tagName.toLowerCase() + '.' + el.className : 'none'; }})()")).await;
    v.as_str().unwrap_or("").to_string()
}

/// 이미지 복사본은 마우스 아래에서 살아 있는 페이지처럼 보인다(예전에는 화면 전체를 덮은 되살림 앵커 때문에 어디서나 손 모양이고 아무 반응이 없었다).
/// 바탕은 화살표, 글은 I자, 동결 때 손 모양이던 링크·단추·카드(카드 전체를 덮는 링크 포함)는 손 모양, 크로미움이 화살표로 두는 기본 단추는 화살표, 글자 칸은 I자다.
/// 접혀 보이지 않던 메뉴의 링크는 그 자리의 글 위에 손 모양을 내지 않는다. 링크·단추에 마우스를 올리면 반응하고(상자는 옅게 칠해지고 줄 안의 링크 글자는 밑줄이 그어진다)
/// 바탕에서는 아무것도 바뀌지 않는다. 바탕은 링크가 아니다(되살림 앵커가 주소를 떼어 브라우저가 내부 주소를 띄우지 않는다).
/// 글을 끌어 고르면 고른 글이 남고 되살리지 않는다. 단추를 누르면 예전처럼 되살리고 그 단추를 되살린 페이지에서 한 번 누르며, 바탕을 누르면 되살리기만 한다.
/// 배치되지 않은 overflow:hidden 헤더 밖으로 펼친 절대·고정 배치 메뉴의 링크는 헤더에 잘리지 않으므로(크로미움이 보이고 누른다) 복사본에서도 손 모양의 진짜 링크이고
/// 눌러 그 주소로 가며 Cmd로 누르면 새 탭에서 열린다. 헤더에 잘린 흐름 속 메뉴의 링크는 남기지 않는다.
/// `TR_COPY_SHOTS=<폴더>`이면 마우스를 올린 화면을 그 폴더에 PNG로 남긴다(눈으로 보려고).
async fn image_copy_cursor_and_hover_follow_the_live_page(fx: &Arc<Fixtures>) -> Res {
    let e = image_copy_env(fx, |_| {}).await;
    let url = e.orig("copy-cursor.html");
    let a = e.open("copy-cursor.html").await;
    let p = e.eval(&a, CURSOR_POINTS).await;
    let pt = |k: &str| (p[k][0].as_f64().unwrap_or(0.0), p[k][1].as_f64().unwrap_or(0.0));
    // 헤더 밖으로 펼친 계정 메뉴(절대·고정 배치)의 링크는 되풀이할 컨트롤로 적고, 헤더에 잘린 흐름 속 메뉴의 링크는 적지 않는다
    let ctl = e.eval(&a, &format!("({})(100000).map((c) => c.href).filter((h) => /c=acct/.test(h)).map((h) => h.split('c=')[1]).join()", tabripple_core::controls::CAPTURE_CONTROLS)).await;
    ensure(ctl == json!("acctabs,acctfix"), format!("controls recorded for the account menus: {ctl}, want acctabs,acctfix"))?;
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    let shown = "document.readyState==='complete'&&!!document.querySelector('a.l')&&[...document.images].filter(i=>!i.classList.contains('s')).every(i=>i.complete&&i.naturalWidth>0)";
    ensure(wait_for(10_000, || async { e.eval(&a, shown).await == json!(true) }).await, "the image copy did not open")?;
    sleep(500).await;
    let shots = std::env::var("TR_COPY_SHOTS").ok().map(PathBuf::from);
    let s = e.session(&a).await;
    let shoot = |name: &'static str| {
        let (shots, s, cdp) = (shots.clone(), s.clone(), e.cdp.clone());
        async move {
            let Some(dir) = shots else { return };
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(v) = cdp.page(&s, "Page.captureScreenshot", json!({ "format": "png" })).await {
                if let Ok(png) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, v["data"].as_str().unwrap_or("")) {
                    let _ = std::fs::write(dir.join(format!("{name}.png")), png);
                }
            }
        }
    };
    // 커서
    let want = [
        ("plain", "default"), ("para", "text"), ("il", "pointer"), ("btn", "pointer"), ("nat", "default"), ("q", "text"), ("card", "pointer"),
        ("under", "text"), ("blk", "pointer"), ("dark", "text"), ("dl", "pointer"), ("dbl", "pointer"), ("story", "pointer"),
        ("acabs", "pointer"), ("acfix", "pointer"), ("acflow", "default"),
    ];
    let mut seen = Vec::new();
    let mut bad = Vec::new();
    for (k, cur) in want {
        let (x, y) = pt(k);
        let got = cursor_at(&e, &a, x, y).await;
        if got.split('|').next() != Some(cur) {
            bad.push(format!("{k} at ({x:.0},{y:.0}): {got}, want {cur}"));
        }
        seen.push(format!("{k}={}", got.split('|').next().unwrap_or("")));
    }
    ensure(bad.is_empty(), format!("cursor differs from the live page: {}", bad.join("; ")))?;
    // 링크는 진짜 앵커라 브라우저가 그 주소를 보인다. 접힌 메뉴의 링크는 앵커가 없다
    let (ix, iy) = pt("il");
    ensure(cursor_at(&e, &a, ix, iy).await.contains("|a.l"), "the inline link is not a link anchor on the copy")?;
    let hidden = e.eval(&a, "[...document.querySelectorAll('a.l')].filter(l => /long\\.html$|blank\\.html$/.test(l.href) && l.getBoundingClientRect().top > 200 && l.getBoundingClientRect().top < 320 && l.getBoundingClientRect().left < 680).length").await;
    ensure(hidden == json!(0), format!("links of the folded menu became anchors: {hidden}"))?;
    // 배치되지 않은 overflow:hidden 헤더 밖으로 펼친 메뉴는 헤더에 잘리지 않는다: 진짜 주소의 링크 앵커가 있다. 헤더에 잘린 흐름 속 메뉴의 링크는 없다
    for k in ["acabs", "acfix"] {
        let (x, y) = pt(k);
        let got = cursor_at(&e, &a, x, y).await;
        ensure(got.contains("|a.l"), format!("the escaping menu link {k} is not a link anchor on the copy: {got}"))?;
    }
    let menus = e.eval(&a, "['acctabs', 'acctfix', 'acctflow'].map((c) => document.querySelectorAll('a.l[href$=\"c=' + c + '\"]').length).join()").await;
    ensure(menus == json!("1,1,0"), format!("account menu anchors (absolute, fixed, folded flow): {menus}, want 1,1,0"))?;
    // 마우스 반응: 복사본은 사이트에 없던 칠·밑줄을 지어내지 않는다(마우스 아래의 우리 요소 어느 것도 바탕색이나 ::after를 그리지 않는다)
    let hovered = "[...document.querySelectorAll('#p :hover')].filter((el) => getComputedStyle(el).backgroundColor !== 'rgba(0, 0, 0, 0)' || getComputedStyle(el, '::after').content !== 'none').map((el) => el.className).join() || 'none'";
    let mut cues = Vec::new();
    for k in ["plain", "para", "btn", "nat", "il", "blk", "dl", "dbl", "card", "acfix"] {
        let (x, y) = pt(k);
        hover(&e, &a, x, y).await;
        sleep(350).await;
        let got = e.eval(&a, hovered).await;
        let got = got.as_str().unwrap_or("").to_string();
        ensure(got == "none", format!("hovering {k} paints an invented hover cue: {got}"))?;
        shoot(match k {
            "plain" => "hover-plain", "btn" => "hover-button", "il" => "hover-inline-link", "blk" => "hover-block-link", "dl" => "hover-dark-link",
            "dbl" => "hover-dark-block-link", "card" => "hover-card", "nat" => "hover-native-button", "acfix" => "hover-escaping-menu-link", _ => "hover-text",
        })
        .await;
        cues.push(format!("{k}: {got}"));
    }
    ensure(e.eval(&a, "document.querySelector('#p > a.r').hasAttribute('href')").await == json!(false), "the revive anchor still has an address: the browser shows our internal address over plain areas")?;
    // 글을 끌어 고른다: 고른 글이 남고 되살리지 않는다
    let (px, py) = pt("para");
    for (t, x, b) in [("mouseMoved", px - 20.0, "none"), ("mousePressed", px - 20.0, "left"), ("mouseMoved", px + 120.0, "left"), ("mouseReleased", px + 120.0, "left")] {
        let mut ev = json!({ "type": t, "x": x, "y": py, "button": b });
        if t != "mouseMoved" {
            ev["clickCount"] = json!(1);
        }
        if t == "mouseMoved" && b == "left" {
            ev["buttons"] = json!(1);
        }
        e.cdp.page(&s, "Input.dispatchMouseEvent", ev).await.map_err(err)?;
    }
    sleep(1200).await;
    let picked = e.eval(&a, "getSelection().toString()").await;
    ensure(picked.as_str().is_some_and(|t| t.contains("words")) && e.tab(&a).is_some_and(|t| t.frozen), format!("dragging over the text: selected {picked}, frozen {:?}", e.tab(&a).map(|t| t.frozen)))?;
    shoot("selected-text").await;
    // 단추를 누르면 되살리고 그 단추를 한 번 누른다
    let (bx, by) = pt("btn");
    e.click(&a, bx, by).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("a click on the button did not revive: {}", e.url_of(&a).await))?;
    sleep(1200).await;
    let r = counters(&e, &a).await;
    ensure(r["btn"] == 1 && r["nat"] == 0 && r["card"] == 0, format!("the button was not pressed once on the live page: {r}"))?;
    // 다시 얼려 바탕을 누르면 되살리기만 한다
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    ensure(wait_for(10_000, || async { e.eval(&a, shown).await == json!(true) }).await, "the second image copy did not open")?;
    sleep(500).await;
    let (qx, qy) = pt("plain");
    e.click(&a, qx, qy).await;
    ensure(wait_for(20_000, || async { revived_and_uncovered(&e, &a, &url).await }).await, format!("a click on a plain area did not revive: {}", e.url_of(&a).await))?;
    sleep(1200).await;
    let r2 = counters(&e, &a).await;
    ensure(r2["btn"] == 0 && r2["nat"] == 0 && r2["card"] == 0, format!("a plain click pressed something: {r2}"))?;
    // 헤더 밖으로 펼친 메뉴의 링크는 복사본에서도 링크다: 누르면 이 탭에서 그 주소로 가고, Cmd로 누르면 새 탭에서 열린다(되살리기만 하지 않는다)
    frozen_info(&e.freeze_after_hiding(&a).await)?;
    e.ctl.activate(&a).await.map_err(err)?;
    ensure(wait_for(10_000, || async { e.eval(&a, shown).await == json!(true) }).await, "the third image copy did not open")?;
    sleep(800).await;
    let same = press_link(&e, &a, "acctabs", 0, "left").await.map_err(|m| format!("the absolute menu link on the copy: {m}"))?;
    ensure(same.4 == "same tab", format!("the absolute menu link opened in {}, want same tab", same.4))?;
    let b = image_copy(&e, "copy-cursor.html").await?;
    let cmd = press_link(&e, &b, "acctfix", 4, "left").await.map_err(|m| format!("the fixed menu link on the copy with Cmd: {m}"))?;
    ensure(cmd.4 == "new tab", format!("the fixed menu link with Cmd opened in {}, want new tab", cmd.4))?;
    Ok(format!(
        "cursors {}; hover {}; dragged selection {picked}; button click revived and pressed {r}; plain click revived only {r2}; account menus: controls {ctl}, anchors {menus}, click {}, Cmd-click {}",
        seen.join(" "),
        cues.join(", "),
        same.4,
        cmd.4
    ))
}


#[tokio::main]
async fn main() {
    let filter = std::env::args().skip(1).find(|a| !a.starts_with("--")).unwrap_or_default();
    let fx = Arc::new(Fixtures::start(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")));
    type Case = (&'static str, for<'a> fn(&'a Arc<Fixtures>) -> std::pin::Pin<Box<dyn Future<Output = Res> + Send + 'a>>);
    macro_rules! case {
        ($f:ident) => {
            (stringify!($f), |fx| Box::pin($f(fx)))
        };
    }
    let cases: Vec<Case> = vec![
        case!(freeze_and_revive),
        case!(viewing_a_copy_sends_nothing_to_the_site),
        case!(copy_link_clicks_reach_the_site_like_the_live_page),
        case!(copy_clicks_go_straight_to_the_next_page),
        case!(a_real_click_while_a_click_is_replayed_never_reaches_the_hidden_page),
        case!(keys_and_paste_on_the_cover_never_edit_the_hidden_field),
        case!(a_click_made_while_a_replayed_click_navigates_is_replayed_or_dropped),
        case!(back_after_a_replayed_click_navigated_shows_the_page_at_once),
        case!(a_new_tab_link_whose_handler_moves_the_tab_keeps_the_cover),
        case!(space_on_the_cover_while_a_link_loads_does_not_scroll_the_next_page),
        case!(html_copy_link_clicks_reach_the_site_like_the_live_page),
        case!(copy_link_falls_back_when_the_live_link_or_page_is_missing),
        case!(copy_link_middle_click_matches_chrome),
        case!(image_copy_keeps_link_and_text_titles),
        case!(image_copy_selected_text_keeps_line_breaks_and_tabs),
        case!(image_copy_double_click_on_a_word_selects_it),
        case!(copy_link_alt_click_is_left_to_the_browser),
        case!(copy_link_follows_the_old_way_when_the_page_redirects),
        case!(copy_link_survives_a_link_that_flickers),
        case!(copy_link_queues_clicks_during_a_slow_revive),
        case!(copy_link_drops_same_tab_clicks_when_the_user_navigates),
        case!(copy_link_does_not_press_on_another_hash_route),
        case!(copy_link_presses_the_shown_link_when_a_hidden_menu_repeats_it),
        case!(copy_link_presses_a_late_link_inside_an_open_shadow_root),
        case!(copy_link_matches_the_link_target_exactly),
        case!(image_copy_cursor_and_hover_follow_the_live_page),
        case!(image_copy_find_matches_the_live_page),
        case!(copy_link_on_a_form_result_follows_the_link_directly),
        case!(post_only_copy_links_go_where_they_point),
        case!(frozen_tab_mark_and_icon),
        case!(frozen_link_click),
        case!(guards_forms),
        case!(guards_flags),
        case!(pins_follow_tab_targets),
        case!(prerender_targets_are_not_tabs_and_activation_keeps_the_tab),
        case!(abort_when_activated),
        case!(abort_when_busy_after_start),
        case!(abort_when_leased_before_replace),
        case!(a_target_blank_new_tab_has_its_hooks_before_its_first_script),
        case!(late_hook_popup_is_not_frozen),
        case!(late_hooks_do_not_block_forever),
        case!(late_documents_keep_user_text_the_hooks_never_saw),
        case!(late_documents_keep_a_cleared_field_as_a_change),
        case!(media_seen_from_outside),
        case!(iframe_detached_audio_blocks),
        case!(heavy_iframes_freeze),
        case!(heavy_iframes_unknown_blocks),
        case!(uncertain_capture_freezes_after_the_limit),
        case!(iframe_audio_after_click_blocks),
        case!(workers_start),
        case!(a_reopened_sites_shared_worker_runs),
        case!(guard_media),
        case!(capture_started_during_freeze),
        case!(guards_controlled_inputs),
        case!(guards_untouched_fields),
        case!(site_prefilled_fields_do_not_block),
        case!(a_revealed_prefilled_password_value_is_not_stored),
        case!(a_reply_filled_after_a_click_is_user_text),
        case!(autosave_editor_freezes_when_saved),
        case!(clearing_a_cell_in_an_autosave_editor_is_kept_until_committed),
        case!(an_add_on_frame_in_an_autosave_editor_is_not_exempt),
        case!(the_canvas_editor_probe_measures_covered_screen_not_summed_canvas_area),
        case!(guards_submit),
        case!(guards_file_input),
        case!(guard_web_audio),
        case!(guard_web_audio_early),
        case!(web_audio_seen_from_outside),
        case!(stealth_detection),
        case!(stealth_tamper),
        case!(duplicate_frozen_tabs),
        case!(navigate_away_keeps_a_recent_copy),
        case!(session_restore),
        case!(session_restore_survives_an_extra_blank_tab),
        case!(carried_tabs_follow_their_tab),
        case!(close_all_saves_empty_session),
        case!(agent_tabs_stay_out_of_the_session),
        case!(cancelled_quit_resumes_saving),
        case!(quit_leaves_agent_tab_unload_prompt),
        case!(quit_finds_tabs_that_ask_to_leave),
        case!(quit_finds_a_prompting_tab_before_it_is_attached),
        case!(no_store_gets_an_encrypted_copy),
        case!(post_result_is_frozen_and_reloads_by_get),
        case!(live_post_result_keeps_a_copy_across_a_restart),
        case!(failed_get_of_a_post_result_returns_to_the_copy),
        case!(revive_restores_page_state),
        case!(a_page_whose_body_scrolls_is_restored_at_that_position),
        case!(an_inner_pane_whose_first_text_changed_is_restored),
        case!(a_replacement_pane_in_the_same_slot_does_not_end_the_search_for_the_real_pane),
        case!(inner_panes_that_mount_late_or_are_replaced_after_the_revive_are_restored),
        case!(scrollers_inside_an_open_shadow_root_and_a_same_origin_iframe_are_restored),
        case!(a_user_scroll_inside_a_restored_iframe_is_not_undone),
        case!(a_pane_id_that_moved_to_body_does_not_scroll_the_whole_page),
        case!(find_in_page_stops_the_pending_scroll_restore),
        case!(an_empty_scrolling_panel_does_not_block_the_pane_fallback),
        case!(a_smooth_scrolling_page_revived_in_a_hidden_tab_lands_at_the_saved_position),
        case!(a_page_that_loads_for_over_ten_seconds_is_still_restored),
        case!(private_tabs_stay_off_disk),
        case!(leave_prompt_and_dialog_tabs_are_skipped),
        case!(leave_listeners_block_only_after_the_user_typed),
        case!(failed_revive_keeps_the_copy),
        case!(a_late_revive_script_leaves_the_page_the_tab_already_went_to),
        case!(a_page_that_blanks_itself_leaves_one_origin_only_log_line),
        case!(pipe_transport),
        case!(opener_and_activity),
        case!(reopen_after_close),
        case!(tall_at_30000),
        case!(gap_scroll_revives),
        case!(beyond_cap_preserves_pixels_and_live_destination),
        case!(moved_scroll_revive),
        case!(viewport_change_revives),
        case!(mru_toggle),
        case!(archive_cap),
        case!(archive_is_off_by_default_and_a_real_off),
        case!(budget_and_grace),
        case!(budget_freezes_big_tabs_first),
        case!(budget_releases_the_floor_of_idle_windows),
        case!(dwell_revive),
        case!(viewing_a_frozen_tab_does_not_revive),
        case!(scrolling_past_the_copy_end_revives),
        case!(typing_on_a_copy_revives_without_typing),
        case!(the_html_copy_keep_button_keeps_and_revives_once),
        case!(html_copy_reacts_to_the_mouse_like_the_live_page),
        case!(html_copy_summaries_with_scripted_parts_revive_and_replay),
        case!(html_copy_with_a_cut_animation_scan_still_animates_on_hover),
        case!(html_copy_blank_click_after_scrolling_a_pane_presses_nothing),
        case!(html_copy_click_in_a_scrolled_list_presses_the_item_clicked),
        case!(html_copy_click_on_a_recorded_handler_box_is_replayed),
        case!(html_copy_click_on_the_cover_after_scrolling_a_list_presses_nothing),
        case!(html_copy_blank_click_then_typing_keeps_the_text),
        case!(html_copy_click_away_from_a_field_drops_its_focus),
        case!(copy_fast_click_away_does_not_type_in_the_previous_field),
        case!(copy_cover_navigation_keeps_key_order_and_horizontal_scroll),
        case!(copy_cover_page_scroll_during_click_replay_stays_put),
        case!(html_copy_blank_click_then_shift_still_revives),
        case!(html_copy_input_order_follows_the_page_clock),
        case!(html_copy_button_click_with_a_word_selected_revives),
        case!(a_first_click_on_a_shadow_dom_button_of_a_copy_presses_it),
        case!(a_first_click_on_a_pointer_cursor_box_of_a_copy_presses_it),
        case!(a_first_click_on_a_transparent_select_of_a_copy_opens_it_once),
        case!(a_first_click_on_a_checkbox_label_of_a_copy_toggles_it_once),
        case!(keys_typed_right_after_a_click_on_a_copy_field_land_once),
        case!(hangul_typed_with_an_ime_right_after_a_click_on_a_copy_field_lands_once),
        case!(space_after_a_click_on_a_text_cursor_box_that_is_no_field_scrolls_the_copy),
        case!(a_click_on_a_pinned_table_of_contents_of_a_copy_is_replayed_and_a_blank_header_is_not),
        case!(a_modified_click_on_an_unrecorded_box_of_a_copy_is_not_replayed_without_modifiers),
        case!(text_typed_into_a_copy_field_that_the_page_swaps_on_focus_lands_once_in_the_new_field),
        case!(text_is_not_carried_into_a_field_named_as_a_security_code),
        case!(text_typed_on_a_copy_field_does_not_follow_the_focus_to_another_field),
        case!(a_click_on_a_textless_pointer_box_of_an_image_copy_is_replayed_only_on_the_same_box),
        case!(a_click_on_a_thumbnail_whose_badge_repeats_is_replayed_only_on_the_same_video),
        case!(controls_capture_on_a_huge_page_ends_in_time_and_keeps_what_is_on_screen),
        case!(a_click_on_a_copy_card_is_replayed_at_the_point_the_user_pressed),
        case!(a_click_on_an_option_of_a_copy_listbox_picks_the_same_option),
        case!(a_click_on_a_copy_listbox_option_picks_nothing_after_the_options_moved),
        case!(a_copy_click_on_a_button_whose_name_and_state_changed_is_not_replayed),
        case!(a_copy_click_on_one_of_many_numbered_buttons_is_not_replayed_when_its_number_changed),
        case!(a_copy_click_on_a_button_with_a_year_in_its_name_is_replayed_when_only_its_count_changed),
        case!(a_click_on_the_label_of_an_html_copy_field_presses_the_field_once),
        case!(a_click_inside_a_copy_card_is_not_replayed_on_another_part_that_moved_to_the_point),
        case!(a_click_on_a_copy_file_input_opens_the_file_chooser_once),
        case!(a_click_on_repeated_text_of_a_copy_presses_only_the_same_row),
        case!(a_click_in_a_keyed_row_of_an_html_copy_is_matched_by_row_text),
        case!(a_click_on_a_shadow_button_of_a_copy_row_does_not_press_another_row),
        case!(a_first_click_on_an_unrecorded_box_of_a_copy_presses_it_when_it_is_still_there),
        case!(a_click_on_an_unrecorded_box_whose_place_changed_after_the_revive_presses_nothing),
        case!(the_html_copy_keep_button_stays_in_the_viewport_over_a_transformed_body),
        case!(edit_shortcuts_on_a_copy_revive_the_page),
        case!(replayed_shortcut_keys_stop_when_a_key_moved_the_focus_into_a_field),
        case!(a_wheel_over_an_inner_pane_at_the_copy_end_scrolls_the_pane_after_the_revive),
        case!(a_wheel_over_a_sidebar_menu_on_the_image_copy_revives_and_scrolls_that_menu),
        case!(a_wheel_over_a_pane_whose_path_points_elsewhere_after_the_revive_moves_only_that_pane),
        case!(a_wheel_over_a_menu_with_an_id_whose_first_text_changed_still_moves_that_menu),
        case!(a_wheel_over_a_pane_whose_path_now_finds_a_twin_moves_neither),
        case!(reviving_a_wide_pane_whose_path_points_elsewhere_restores_only_that_pane),
        case!(a_wheel_over_a_menu_tries_again_after_a_revive_that_went_nowhere),
        case!(a_wheel_over_a_menu_after_a_revive_started_otherwise_is_one_page_scroll),
        case!(a_wheel_over_a_wide_menu_pane_stays_where_the_wheel_left_it),
        case!(a_wheel_over_a_menu_then_other_scrolls_on_the_cover_go_where_they_were_made),
        case!(a_wheel_over_a_menu_then_a_click_on_the_cover_presses_what_was_seen),
        case!(a_wheel_the_user_makes_while_a_click_is_replayed_under_the_cover_is_kept),
        case!(a_wheel_over_a_reversed_chat_pane_moves_it_from_its_negative_offset),
        case!(a_wheel_over_a_menu_whose_tail_arrives_late_still_lands_at_the_saved_place_plus_the_wheel),
        case!(a_wheel_over_a_menu_the_site_moves_or_draws_late_lands_at_the_saved_place_plus_the_wheel),
        case!(a_wheel_over_a_menu_without_the_cover_still_moves_the_menu),
        case!(a_wheel_over_a_menu_without_the_cover_holds_the_menu_until_the_page_has_loaded),
        case!(viewed_frozen_tabs_stay_light),
        case!(revive_carries_the_copy_scroll),
        case!(revive_carries_a_scroll_made_under_the_cover),
        case!(revive_forwards_a_confident_click),
        case!(revive_skips_an_ambiguous_click),
        case!(revive_replays_a_moved_delete_click),
        case!(revive_forwards_a_script_link_click),
        case!(revive_types_into_the_clicked_field),
        case!(revive_never_types_into_a_password_field),
        case!(a_late_shadow_password_field_stays_a_password_after_its_reveal_button),
        case!(revive_keeps_input_made_under_the_cover),
        case!(revive_follows_a_plain_link_from_the_live_page),
        case!(revive_follows_a_frame_link_after_a_banner_pushed_the_frame_down),
        case!(revive_waits_for_a_local_link_that_is_still_settling),
        case!(enter_on_a_wrapped_html_copy_link_follows_that_link_not_a_twin_in_its_gap),
        case!(revive_clicks_the_same_row_after_the_list_was_reordered),
        case!(revive_replays_a_delete_click_on_the_same_row_only),
        case!(revive_replays_a_click_whatever_its_label),
        case!(revive_does_not_click_a_button_whose_type_or_form_changed),
        case!(revive_does_not_click_a_unique_control_on_another_row),
        case!(revive_drops_clicks_when_the_hash_route_changed),
        case!(revive_does_not_submit_a_form_without_the_text_typed_on_the_copy),
        case!(revive_does_not_click_after_keys_that_could_not_be_carried),
        case!(revive_never_types_into_a_field_that_became_sensitive),
        case!(revive_does_not_type_after_the_focus_moved),
        case!(revive_drops_typed_text_when_tab_is_pressed_under_the_cover),
        case!(revive_removes_the_cover_after_a_download_link),
        case!(revive_cover_expires_in_the_page_by_itself),
        case!(revive_shows_no_frame_of_the_page_before_the_cover_is_drawn),
        case!(dragging_the_scrollbar_wakes_a_viewport_copy),
        case!(resizing_a_viewport_copy_does_not_wake_the_page),
        case!(saved_viewport_cover_replays_the_displayed_button),
        case!(scrolling_a_viewport_copy_keeps_the_picture_until_the_live_destination),
        case!(visible_freeze_swaps_to_the_copy_in_one_step),
        case!(visible_freeze_with_html_copies_on_swaps_in_one_step),
        case!(visible_freeze_of_a_covered_window_captures_the_full_page),
        case!(an_on_screen_post_result_stays_live_while_the_app_is_away),
        case!(a_scroll_during_an_on_screen_freeze_skips_that_round),
        case!(the_swap_cover_lets_go_of_its_listeners_and_picture),
        case!(reloading_a_visible_image_copy_shows_it_in_one_step),
        case!(reloading_a_visible_html_copy_shows_it_in_one_step),
        case!(post_get_watch_ignores_an_unrelated_navigation),
        case!(deep_freeze_when_away),
        case!(notifications_mark_live_apps),
        case!(title_changes_mark_live_apps),
        case!(a_single_hidden_title_change_marks_a_messenger_only_with_a_signal),
        case!(a_title_change_whose_connection_probe_was_cut_off_is_probed_again),
        case!(a_slow_push_subscription_lookup_does_not_freeze_a_notifying_site),
        case!(a_slow_notification_permission_read_keeps_the_tab_live_and_is_asked_again),
        case!(notification_sites_stay_live_only_while_active),
        case!(notification_sites_polling_from_a_worker_stay_live),
        case!(stuck_freeze_does_not_stall_the_tick),
        case!(agent_api),
        case!(read_keeps_visually_hidden_text_on_one_line),
        case!(data_at_rest_is_encrypted),
        case!(wipe_all_clears_copies_archive_and_session),
        case!(memory_heavy),
        case!(real_sites),
        case!(site_footprints),
    ];
    let mut failed = 0;
    println!("| test | result | detail |\n|---|---|---|");
    for (name, f) in cases {
        if !filter.is_empty() && !name.contains(&filter) {
            continue;
        }
        let t0 = Instant::now();
        let r = match tokio::time::timeout(Duration::from_secs(150), f(&fx)).await {
            Ok(r) => r,
            Err(_) => Err("timeout (150 s)".into()),
        };
        let secs = t0.elapsed().as_secs();
        match r {
            Ok(d) => println!("| {name} | PASS ({secs}s) | {d} |"),
            Err(d) => {
                failed += 1;
                println!("| {name} | FAIL ({secs}s) | {d} |");
            }
        }
    }
    std::process::exit(if failed == 0 { 0 } else { 1 });
}
