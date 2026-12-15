//! 동결 안전 시험: 얼리는 일이 사용자가 하던 일을 끊거나 잃게 하지 않는지, 그리고 사용자가 쓰는 크롬과 똑같이 느껴지는지.
//! 헤드리스 Chrome for Testing(`--headless=new`, 임시 프로필)을 CDP로 다룬다. 창을 띄우지 않는다.
//! 실행: `cargo test --test safety [-- <이름 일부>]`. 한 시험이 하나의 항목을 지킨다(머리말의 번호).
//!
//! 1. 진행 중인 전송(업로드·스트림)이 있는 탭은 얼리지 않는다. 비콘·롱 폴링은 막지 않고, 크롬이 관리하는 내려받기는 탭이 얼어도 계속된다.
//! 2. 되살린 페이지의 스크롤 복원은 사용자가 스크롤하거나 이동하면 손을 뗀다.
//! 3. 위치를 되돌릴 수 없는 멈춘 미디어는 얼리지 않는다(한도 시간까지). 되돌릴 수 있는 것은 얼리고 위치를 돌려 놓는다.
//! 4. 실행 중인 AudioContext는 소리가 나는 것으로 보고(멈추거나 닫기 전까지) 계속 막는다. 소리·캡처를 확인하지 못한 채로는 한도 시간까지만 얼리지 않는다.
//! 5. 개발자 도구가 열린 탭, 앱 창의 탭은 얼리지 않는다.
//! 7. 탭이 없어진 복사본은 최근 복사본으로 남아 닫은 탭 다시 열기·뒤로 가기가 다시 보여 준다.
//! 8. `history.state`가 앱을 다시 켜도 돌아온다.
//! 9. 양식 전송(POST)의 결과도 얼리되 저절로 다시 전송하지 않는다.
//! 10. 라이브 앱 예외는 신호를 보인 탭에만 걸린다.
//! 11. 곧 지나가는 이유로 못 얼린 탭은 점점 길게 쉬지 않고, 동결 시간 제한은 자리를 얻은 뒤부터 센다.
//! 12. 입력 중 표시는 저장이 확인될 때만 풀린다(칸의 값을 모두 실은 같은 출처의 2xx 쓰기 요청). 분석 요청·다른 출처·일부 칸만 실은 요청·거절된 저장·저장 뒤 입력은 남는다.
//! 13. 보관 항목이 쥔 양식 결과 복사본은 복제한 탭이 되살아나도, 오래된 항목을 다시 열려고 빼는 틈에도 지워지지 않는다. 복사본이 없어졌어도 원래 주소를 GET으로 열지 않는다.
mod support;

use serde_json::{Value, json};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, temp_dir};
use tabripple_core::cdp::Cdp;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::transport::connect_ws;
use tabripple_core::{Controller, FreezeOutcome, Settings, Skip, TabView};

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

const AUTOPLAY: &str = "--autoplay-policy=no-user-gesture-required";

struct Env {
    chrome: Chrome,
    ctl: Controller,
    cdp: Cdp,
    fx: Arc<Fixtures>,
    data: PathBuf,
    sessions: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl Env {
    async fn new(fx: &Arc<Fixtures>, tweak: impl FnOnce(&mut Settings)) -> Env {
        Env::with_args(fx, &[], tweak).await
    }

    async fn with_args(fx: &Arc<Fixtures>, args: &[&str], tweak: impl FnOnce(&mut Settings)) -> Env {
        let chrome = Chrome::launch(args);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        Env::build_in(fx, chrome, link, temp_dir("data"), tweak).await
    }

    /// 이미 있는 데이터 폴더(이전 실행이 남긴 복사본·세션)로 새 크롬과 컨트롤러를 띄운다.
    async fn with_data(fx: &Arc<Fixtures>, data: PathBuf, tweak: impl FnOnce(&mut Settings)) -> Env {
        let chrome = Chrome::launch(&[]);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        Env::build_in(fx, chrome, link, data, tweak).await
    }

    async fn build_in(fx: &Arc<Fixtures>, chrome: Chrome, link: tabripple_core::transport::Link, data: PathBuf, tweak: impl FnOnce(&mut Settings)) -> Env {
        let mut s = Settings { data_dir: data.clone(), auto: false, grace_ms: 0, tick_ms: 300, dwell_revive_ms: 0, ..Settings::default() };
        tweak(&mut s);
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let cdp = ctl.cdp().clone();
        Env { chrome, ctl, cdp, fx: fx.clone(), data, sessions: Default::default() }
    }

    fn tab(&self, id: &str) -> Option<TabView> {
        self.ctl.list_tabs().into_iter().find(|t| t.id == id)
    }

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

    /// 약속을 기다리고 사용자 동작으로 평가한다(미디어 재생·자동 재생 정책).
    async fn eval_async(&self, id: &str, expr: &str) -> Value {
        let s = self.session(id).await;
        let r = self.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "awaitPromise": true, "returnByValue": true, "userGesture": true })).await.unwrap();
        r.pointer("/result/value").cloned().unwrap_or(Value::Null)
    }

    async fn open_url(&self, url: &str) -> String {
        let id = self.ctl.open(url, false).await.unwrap();
        self.ready(&id).await;
        id
    }

    async fn open(&self, path: &str) -> String {
        self.open_url(&self.fx.url(path)).await
    }

    async fn ready(&self, id: &str) {
        let ok = wait_for(20000, || async { self.tab(id).is_some_and(|t| t.attached) && self.eval(id, "document.readyState").await == json!("complete") }).await;
        assert!(ok, "tab {id} not ready");
        sleep(300).await;
    }

    async fn mouse(&self, id: &str, kind: &str, x: f64, y: f64, extra: Value) {
        let s = self.session(id).await;
        let mut p = json!({ "type": kind, "x": x, "y": y });
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.cdp.page(&s, "Input.dispatchMouseEvent", p).await.unwrap();
    }

    async fn click(&self, id: &str, x: f64, y: f64) {
        self.mouse(id, "mouseMoved", x, y, json!({})).await;
        self.mouse(id, "mousePressed", x, y, json!({ "button": "left", "clickCount": 1 })).await;
        self.mouse(id, "mouseReleased", x, y, json!({ "button": "left", "clickCount": 1 })).await;
    }

    async fn click_at(&self, id: &str, expr: &str) {
        let p = self.eval(id, expr).await;
        self.click(id, p["x"].as_f64().unwrap(), p["y"].as_f64().unwrap()).await;
    }

    async fn wheel(&self, id: &str, dy: f64) {
        self.mouse(id, "mouseWheel", 300.0, 300.0, json!({ "deltaX": 0, "deltaY": dy })).await;
    }

    async fn key(&self, id: &str, key: &str, code: u32) {
        let s = self.session(id).await;
        for t in ["keyDown", "keyUp"] {
            self.cdp.page(&s, "Input.dispatchKeyEvent", json!({ "type": t, "key": key, "code": key, "windowsVirtualKeyCode": code })).await.unwrap();
        }
    }

    async fn type_text(&self, id: &str, text: &str) {
        let s = self.session(id).await;
        self.cdp.page(&s, "Input.insertText", json!({ "text": text })).await.unwrap();
    }

    async fn url_of(&self, id: &str) -> String {
        let r = self.cdp.browser("Target.getTargetInfo", json!({ "targetId": id })).await.unwrap();
        r["targetInfo"]["url"].as_str().unwrap_or("").to_string()
    }

    async fn scroll_y(&self, id: &str) -> i64 {
        self.eval(id, "Math.round(scrollY)").await.as_i64().unwrap_or(-1)
    }

    fn orig(&self, path: &str) -> String {
        self.fx.url(path)
    }

    async fn is_orig(&self, id: &str, path: &str) -> bool {
        self.url_of(id).await == self.orig(path)
    }

    fn copy_exists(&self, copy: &str) -> bool {
        self.data.join("copies").join(copy).is_dir()
    }

    /// 열고 안정된 뒤 다른 탭을 앞으로 보내 이 탭을 뒤로 보낸 다음 동결한다.
    async fn freeze_after_hiding(&self, id: &str) -> FreezeOutcome {
        self.open("blank.html").await;
        self.ctl.freeze_now(id).await
    }

    /// 이미 숨겨진 탭을 잠시 뒤 다시 동결한다(앞선 동결이 막혀 남긴 이유가 다음 시도를 미루지 않게 바로 부른다).
    async fn freeze_now_after_settle(&self, id: &str) -> FreezeOutcome {
        sleep(300).await;
        self.ctl.freeze_now(id).await
    }

    /// 동결 화면 주소를 새 탭에서 연다(닫은 탭 다시 열기·뒤로 가기가 하는 일과 같다).
    async fn open_copy_of(&self, frozen_url: &str) -> String {
        let n = self.open_url("about:blank").await;
        let s = self.session(&n).await;
        self.cdp.page(&s, "Page.navigate", json!({ "url": frozen_url })).await.unwrap();
        let ok = wait_for(10000, || async { self.tab(&n).is_some_and(|t| t.frozen) }).await;
        assert!(ok, "the tab did not show the frozen page: {}", self.url_of(&n).await);
        sleep(500).await;
        n
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.ctl.stop();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn frozen_copy(o: &FreezeOutcome) -> Result<String, String> {
    match o {
        FreezeOutcome::Frozen { copy, replaced: true, .. } => Ok(copy.clone()),
        other => Err(format!("not frozen: {other:?}")),
    }
}

fn skipped(o: &FreezeOutcome, want: Skip, what: &str) -> Result<(), String> {
    ensure(*o == FreezeOutcome::Skipped(want), format!("{what}: {o:?}, want Skipped({want:?})"))
}

fn center_of(id: &str) -> String {
    format!("(() => {{ const r = document.getElementById('{id}').getBoundingClientRect(); return {{ x: r.left + Math.min(r.width / 2, 40), y: r.top + Math.min(r.height / 2, 20) }}; }})()")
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

// ---------------------------------------------------------------------------------------------
// 1. 진행 중인 전송

/// 큰 업로드는 서버가 답할 때까지 얼리지 않고, 끝나면 얼린다.
async fn upload_blocks_freezing_until_it_finishes(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("plain.html").await;
    e.eval(&a, "window.done = null; window.up = fetch('/slow-sink?ms=3500', { method: 'POST', body: new Uint8Array(512 * 1024) }).then((r) => { window.done = r.status; })").await;
    sleep(500).await;
    let first = e.freeze_after_hiding(&a).await;
    skipped(&first, Skip::Transfer, "a 512 KB upload in flight")?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "plain.html").await, "the tab was replaced under the upload")?;
    // 값싼 확인에서 막혔으니 복사본도 만들지 않았다
    ensure(e.ctl.copy_bytes() == 0, "a copy was made for a tab that cannot freeze")?;
    ensure(wait_for(8000, || async { e.eval(&a, "window.done").await == json!(200) }).await, "the upload did not finish")?;
    sleep(300).await;
    frozen_copy(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after the upload finished: {m}"))?;
    Ok("512 KB upload in flight: Skipped(Transfer), no copy made; frozen once the server answered".into())
}

/// 분석 비콘(`sendBeacon`)과 롱 폴링(오래 답하지 않는 요청)은 얼리는 것을 막지 않는다. 작은 본문이라도 오래 걸리는 저장은 롱 폴링으로 보기 전까지 막는다.
async fn beacons_and_long_polls_do_not_block(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    e.ctl.tune(|t| {
        t.transfer.slow_ms = 300;
        t.transfer.long_poll_ms = 1500;
    });
    // 비콘: 서버가 끝내 답하지 않아도 막지 않는다
    let beacon = e.open("plain.html?beacon").await;
    e.eval(&beacon, "navigator.sendBeacon('/hang', 'x')").await;
    sleep(900).await;
    frozen_copy(&e.freeze_after_hiding(&beacon).await).map_err(|m| format!("a pending beacon: {m}"))?;
    // 작은 본문의 쓰기 요청이 느리면 저장 중일 수 있다
    let poll = e.open("plain.html?poll").await;
    e.eval(&poll, "fetch('/hang', { method: 'POST', body: 'x' }).catch(() => {})").await;
    sleep(800).await;
    let slow = e.freeze_after_hiding(&poll).await;
    skipped(&slow, Skip::Transfer, "a small write that is taking long")?;
    // 응답이 오래 오지 않으면 롱 폴링이다
    sleep(1200).await;
    frozen_copy(&e.ctl.freeze_now(&poll).await).map_err(|m| format!("a long poll: {m}"))?;
    Ok("a pending sendBeacon never blocks; a small slow write blocks until it looks like a long poll, then the tab freezes".into())
}

/// 받는 중인 스트림은 얼리지 않고, 끝나면 얼린다. 속도가 낮은 스트림(소식이 가끔 오는 SSE 같은 것)은 막지 않는다.
async fn flowing_streams_block_but_trickles_do_not(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("plain.html").await;
    e.eval(&a, "window.dl = null; fetch('/stream.bin').then((r) => r.arrayBuffer()).then((b) => { window.dl = b.byteLength; })").await;
    sleep(900).await;
    let first = e.freeze_after_hiding(&a).await;
    skipped(&first, Skip::Transfer, "a stream delivering 128 KB per second")?;
    ensure(wait_for(10000, || async { e.eval(&a, "window.dl").await == json!(16 * 32 * 1024) }).await, "the stream did not finish")?;
    sleep(300).await;
    frozen_copy(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after the stream ended: {m}"))?;
    // 같은 스트림이라도 기준(4초 사이 16KB)을 넘지 않으면 막지 않는다
    let b = e.open("plain.html?trickle").await;
    e.ctl.tune(|t| t.transfer.stream_bytes = 10 * 1024 * 1024);
    e.eval(&b, "fetch('/stream.bin').then((r) => r.arrayBuffer())").await;
    sleep(900).await;
    frozen_copy(&e.freeze_after_hiding(&b).await).map_err(|m| format!("a stream below the rate that counts: {m}"))?;
    Ok("a flowing stream blocks until it ends; a stream below the rate threshold does not".into())
}

/// 크롬이 관리하는 내려받기는 탭이 얼어도 계속되어 끝까지 받는다.
async fn chrome_downloads_continue_when_the_tab_freezes(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let dir = temp_dir("downloads");
    e.cdp.browser("Browser.setDownloadBehavior", json!({ "behavior": "allow", "downloadPath": dir.to_string_lossy(), "eventsEnabled": true })).await.map_err(err)?;
    let a = e.open("plain.html").await;
    e.eval_async(&a, "(() => { const l = document.createElement('a'); l.href = '/slow.bin'; l.download = 'slow.bin'; document.body.append(l); l.click(); return true; })()").await;
    sleep(700).await;
    ensure(!dir.join("slow.bin").exists(), "the download should still be in progress")?;
    let out = e.freeze_after_hiding(&a).await;
    let copy = frozen_copy(&out).map_err(|m| format!("a tab whose Chrome download is in progress: {m}"))?;
    let want = 16 * 32 * 1024;
    let done = wait_for(20000, || async { std::fs::metadata(dir.join("slow.bin")).is_ok_and(|m| m.len() == want) }).await;
    ensure(done, format!("the download did not complete after the tab froze: {:?}", std::fs::read_dir(&dir).map(|d| d.flatten().map(|e| (e.file_name(), e.metadata().map(|m| m.len()).unwrap_or(0))).collect::<Vec<_>>())))?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(format!("frozen (copy {}) while slow.bin was downloading; the download finished with all {want} bytes", &copy[..6]))
}

// ---------------------------------------------------------------------------------------------
// 2. 스크롤 복원은 사용자와 다투지 않는다

/// 되살린 직후 사용자가 휠로 스크롤하면 복원이 손을 뗀다(저장 위치로 끌어당기지 않는다). 키 입력과 이동도 같다.
async fn scroll_restore_yields_to_the_user(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut notes = Vec::new();
    for how in ["wheel", "key", "navigate"] {
        let a = e.open("long.html").await;
        e.eval(&a, "scrollTo(0, 1200)").await;
        sleep(500).await;
        e.ctl.refresh_overlay(&a).await.map_err(err)?;
        frozen_copy(&e.freeze_after_hiding(&a).await)?;
        e.ctl.activate(&a).await.map_err(err)?;
        sleep(700).await;
        e.ctl.revive(&a).await.map_err(err)?;
        ensure(wait_for(10000, || async { e.is_orig(&a, "long.html").await }).await, format!("{how}: did not revive"))?;
        match how {
            "wheel" => e.wheel(&a, 500.0).await,
            "key" => e.key(&a, "End", 35).await,
            _ => {
                e.eval(&a, "location.href = '/tall.html'").await;
            }
        }
        // 되살림 덮개가 떠 있는 동안 한 입력은 덮개를 걷을 때 한 번 더해진다: 덮개가 걷힌 뒤부터 움직임이 멈춰야 한다
        let t_cover = Instant::now();
        ensure(wait_for(8000, || async { e.eval(&a, "!document.querySelector('[style*=\"2147483647\"]')").await == json!(true) }).await, format!("{how}: the cover never came off"))?;
        let cover_ms = t_cover.elapsed().as_millis();
        sleep(500).await;
        let y1 = e.scroll_y(&a).await;
        // 복원이 계속 붙들었다면 150ms마다 저장 위치(1200)로 끌어당겼을 시간
        sleep(2500).await;
        let y2 = e.scroll_y(&a).await;
        ensure((y1 - y2).abs() <= 2, format!("{how}: the page kept moving after the user took over: {y1} -> {y2}"))?;
        match how {
            "navigate" => ensure(y2 == 0 && e.is_orig(&a, "tall.html").await, format!("navigate: the next page was scrolled to {y2}"))?,
            _ => ensure((y2 - 1200).abs() > 40, format!("{how}: the page was pulled back to the saved position: {y2}"))?,
        }
        notes.push(format!("{how}: {y2} (cover off {cover_ms} ms after the input)"));
    }
    Ok(format!("after the user scrolled or navigated, the restore stopped ({})", notes.join(", ")))
}

// ---------------------------------------------------------------------------------------------
// 3. 멈춘 미디어

/// `blob:` 주소의 멈춘 영상은 위치를 되돌릴 수 없어 멈춘 지 한도 시간까지 얼리지 않는다. 한도가 지나면 얼린다.
/// 일반 HTTP 주소의 멈춘 오디오는 위치를 되돌릴 수 있어 바로 얼리고, 되살리면 그 위치로 돌아온다.
async fn paused_media_is_kept_unless_its_position_can_be_restored(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &[AUTOPLAY], |_| {}).await;
    let blob = e.open("paused-blob.html").await;
    let at = e.eval_async(&blob, "window.start(3)").await.as_f64().unwrap_or(0.0);
    ensure(at >= 3.0, format!("the video did not reach 3 s: {at}"))?;
    e.ctl.tune(|t| t.paused_hold_ms = 2000);
    let first = e.freeze_after_hiding(&blob).await;
    skipped(&first, Skip::PausedMedia, "a blob: video paused mid-way")?;
    ensure(e.ctl.copy_bytes() == 0, "a copy was made for a tab that cannot freeze")?;
    sleep(2300).await;
    frozen_copy(&e.ctl.freeze_now(&blob).await).map_err(|m| format!("after the hold time: {m}"))?;

    // 한 번도 재생하지 않은 영상은 잃을 위치가 없다
    let fresh = e.open("paused-blob.html?fresh").await;
    frozen_copy(&e.freeze_after_hiding(&fresh).await).map_err(|m| format!("a video never played: {m}"))?;

    // 일반 HTTP 주소의 오디오: 바로 얼고 위치가 돌아온다
    let audio = e.open("paused-audio.html").await;
    let at = e.eval_async(&audio, "window.start(3)").await.as_f64().unwrap_or(0.0);
    ensure(at >= 3.0, format!("the audio did not reach 3 s: {at}"))?;
    e.ctl.tune(|t| t.paused_hold_ms = 60 * 60_000);
    frozen_copy(&e.freeze_after_hiding(&audio).await).map_err(|m| format!("a paused audio with a plain http src: {m}"))?;
    e.ctl.revive(&audio).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.is_orig(&audio, "paused-audio.html").await }).await, "audio tab did not revive")?;
    let back = wait_for(10000, || async { e.eval(&audio, "Math.abs(document.getElementById('a').currentTime - 3) < 0.4").await == json!(true) }).await;
    ensure(back, format!("audio position after revive: {}", e.eval(&audio, "document.getElementById('a').currentTime").await))?;
    Ok("a paused blob: video holds the tab for the hold time then freezes; a never-played one freezes; a paused http audio freezes and resumes at 3 s".into())
}

/// 소리 없이 재생 중인 영상(음소거·소리 트랙 없음·볼륨 0)은 재생 중인 미디어다. 탭이 숨으면 크롬이 이런 영상을 멈췄다가 탭이 다시 보이면 이어서 재생하므로
/// 숨은 탭에서는 멈춘 것처럼 보이지만 얼리지 않는다(강의 영상을 소리를 끄고 틀어 둔 탭이 얼었다). 보이는 탭에서 재생 중인 것도 재생 중이다.
/// 꾸밈 영상(반복 재생·아주 작은 것)과 사용자가 보이는 탭에서 멈춘 영상은 그대로 얼린다(위치를 되돌릴 수 있는 일반 주소의 영상).
async fn silently_playing_videos_are_never_frozen(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &[AUTOPLAY], |_| {}).await;
    let mut notes = Vec::new();
    for (what, src, opts) in [
        ("muted video with sound track", "clip.webm", "{ muted: true }"),
        ("video without a sound track", "clip-silent.webm", "{}"),
        ("video at volume 0", "clip.webm", "{ volume: 0 }"),
        // 페이지가 숨기 알림의 전파를 멈춰도 크롬이 멈춘 영상을 알아본다
        ("muted video on a page that stops the hide event at the document", "clip.webm", "{ muted: true, stopHide: 'document' }"),
        ("muted video on a page that stops the hide event in the capture phase", "clip.webm", "{ muted: true, stopHide: 'capture' }"),
    ] {
        let v = e.open(&format!("video.html?{}", notes.len())).await;
        let started = e.eval_async(&v, &format!("window.play('{src}', {opts})")).await;
        ensure(started == json!(true), format!("{what}: did not start playing: {started}"))?;
        // 보이는 탭에서 재생 중이다(앱이 오래 뒤에 있을 때 보이는 탭을 얼리는 길이 보는 상태)
        let s = e.session(&v).await;
        let g = tabripple_core::page::scan_session(&e.cdp, &s, false).await.map_err(err)?;
        ensure(g.media, format!("{what}: a visible playing video was not counted as media: {g:?}"))?;
        let first = e.freeze_after_hiding(&v).await;
        let hidden_paused = e.eval(&v, "document.getElementById('v').paused").await;
        skipped(&first, Skip::Media, what)?;
        ensure(e.tab(&v).is_some_and(|t| !t.frozen) && e.is_orig(&v, &format!("video.html?{}", notes.len())).await, format!("{what}: the tab was replaced"))?;
        notes.push(format!("{what} (paused by chrome while hidden: {hidden_paused})"));
    }
    ensure(e.ctl.copy_bytes() == 0, "a copy was made for a playing video")?;

    // 꾸밈 영상: 반복 재생하는 음소거 영상, 4px짜리 영상은 얼린다
    let looped = e.open("video.html?loop").await;
    ensure(e.eval_async(&looped, "window.play('clip.webm', { muted: true, loop: true })").await == json!(true), "the looping video did not start")?;
    frozen_copy(&e.freeze_after_hiding(&looped).await).map_err(|m| format!("a muted looping background video: {m}"))?;
    let small = e.open("video.html?small").await;
    ensure(e.eval_async(&small, "window.play('clip-silent.webm', { small: true })").await == json!(true), "the small video did not start")?;
    frozen_copy(&e.freeze_after_hiding(&small).await).map_err(|m| format!("a 4px video: {m}"))?;
    // 사용자가 보이는 탭에서 멈춘 영상: 위치를 되돌릴 수 있는 일반 주소라 얼린다
    let stopped = e.open("video.html?stopped").await;
    ensure(e.eval_async(&stopped, "window.play('clip.webm', { muted: true, pauseAfter: 800 })").await == json!(true), "the video did not stop")?;
    frozen_copy(&e.freeze_after_hiding(&stopped).await).map_err(|m| format!("a video the user paused: {m}"))?;
    Ok(format!("kept: {}; a looping, a 4px and a user-paused video froze", notes.join(", ")))
}

/// 탭이 숨을 때 페이지가 스스로 멈춘 영상(visibilitychange·blur 처리기의 `pause()`)은 크롬이 숨겨서 멈춘 영상이 아니다: 탭이 다시 보여도 이어서 재생되지 않으니
/// 멈춘 미디어로 다뤄 얼린다(위치를 되돌릴 수 있는 일반 주소의 영상). 예전에는 숨겨진 동안 멈춘 소리 없는 영상을 모두 크롬이 멈춘 것으로 적어 탭이 영영 재워지지 않았다.
/// 크롬이 멈춘 영상이라도 페이지가 소스를 바꾸면 그 재생은 끝났다: 표지를 지우고 얼린다.
async fn videos_a_page_pauses_when_hidden_are_not_taken_for_a_paused_playback(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &[AUTOPLAY], |_| {}).await;
    let mut notes = Vec::new();
    // 문서의 처리기에서 멈추고 알림의 전파도 멈추는 페이지: 창의 거품 단계 처리기가 돌지 않아도 알림의 끝을 본다
    for (how, stop) in [("document", ""), ("window", ""), ("blur", ""), ("document", "document")] {
        let v = e.open(&format!("video.html?pause-on-hide-{how}-{stop}")).await;
        let started = e.eval_async(&v, &format!("window.play('clip.webm', {{ muted: true, pauseOnHide: '{how}', stopHide: '{stop}' }})")).await;
        let how = if stop.is_empty() { how.to_string() } else { format!("{how} (stopping propagation)") };
        ensure(started == json!(true), format!("{how}: did not start playing: {started}"))?;
        let out = e.freeze_after_hiding(&v).await;
        frozen_copy(&out).map_err(|m| format!("a video the page paused in its {how} handler kept the tab awake: {m}"))?;
        notes.push(how);
    }
    // 크롬이 숨겨서 멈춘 영상은 지키다가, 페이지가 소스를 바꾸면 얼린다
    let r = e.open("video.html?src-reset").await;
    ensure(e.eval_async(&r, "window.play('clip.webm', { muted: true })").await == json!(true), "the video did not start")?;
    skipped(&e.freeze_after_hiding(&r).await, Skip::Media, "a muted video chrome paused while hidden")?;
    e.eval(&r, "document.getElementById('v').src = 'clip-silent.webm?other'").await;
    ensure(wait_for(5000, || async { e.eval(&r, "document.getElementById('v').readyState").await.as_i64().unwrap_or(0) >= 1 }).await, "the new source did not load")?;
    frozen_copy(&e.freeze_now_after_settle(&r).await).map_err(|m| format!("a video whose source the page replaced still held the tab: {m}"))?;
    Ok(format!("froze when the page paused its own video in a {} handler; a chrome-paused video was kept until its source changed", notes.join("/")))
}

/// 카메라·마이크·화면을 요청하지 않고 캔버스를 녹화하는 탭(`captureStream` + `MediaRecorder`)이 문서에 붙이지 않은 `<video>`로 그 스트림을 재생하면 얼리지 않는다.
/// 엔진은 장치 요청만 알려 주므로(그런 요청이 없는 탭은 힙에서 스트림을 찾지 않는다) 미디어 도메인이 알려 주는 플레이어의 살아 있는 스트림으로 안다.
async fn a_canvas_recording_with_a_detached_preview_is_not_frozen(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &[AUTOPLAY], |_| {}).await;
    // 앱처럼 엔진이 모든 탭의 장치 요청을 알려 준다: 이 탭은 요청한 적이 없다
    e.ctl.set_capture_signal(true);
    let r = e.open("canvas-record.html").await;
    let state = e.eval_async(&r, "window.record({ preview: 'detached' })").await;
    ensure(state == json!("recording"), format!("the recording did not start: {state}"))?;
    sleep(1200).await;
    skipped(&e.freeze_after_hiding(&r).await, Skip::Media, "a canvas recording with a detached preview")?;
    ensure(e.eval(&r, "window.rec.state").await == json!("recording"), "the recording stopped")?;
    // 녹화를 멈추고 스트림을 끊으면 얼린다
    e.eval(&r, "window.rec.stop(); window.preview.srcObject.getTracks().forEach((t) => t.stop())").await;
    sleep(300).await;
    frozen_copy(&e.ctl.freeze_now(&r).await).map_err(|m| format!("the tab was kept after the recording stopped: {m}"))?;
    Ok("a canvas recording previewed in a detached <video> was kept with the engine's capture signal on; it froze once the stream ended".into())
}

/// 창마다 지키는 직전 탭(바닥)이 쉰 지 `recent_hold_ms`가 지나 풀려도, 위치를 되돌릴 수 없는 멈춘 영상은 `paused_hold_ms`가 지난 뒤에도 얼리지 않는다
/// (바닥은 풀리기 전에는 영영 살아 있었다). 위치를 되돌릴 수 있는 멈춘 오디오는 풀린 바닥도 얼린다.
async fn a_released_floor_tab_still_holds_paused_media_it_cannot_restore(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &[AUTOPLAY], |s| {
        s.auto = true;
        s.live_recent = 1;
        s.recent_hold_ms = 1500;
    })
    .await;
    e.ctl.tune(|t| t.paused_hold_ms = 2000);
    let audio = e.open("paused-audio.html").await;
    let at = e.eval_async(&audio, "window.start(3)").await.as_f64().unwrap_or(0.0);
    ensure(at >= 3.0, format!("the audio did not reach 3 s: {at}"))?;
    e.open("blank.html").await;
    // 직전 탭(바닥)인 오디오 탭은 위치를 되돌릴 수 있으니 바닥이 풀리면 언다
    ensure(wait_for(12_000, || async { e.tab(&audio).is_some_and(|t| t.frozen) }).await, "the restorable paused audio never froze after its floor was released")?;
    drop(e);

    // 영상 탭이 직전 탭(바닥)일 때: 바닥이 풀리고 한도가 지나도 얼지 않는다
    let e = Env::with_args(fx, &[AUTOPLAY], |s| {
        s.auto = true;
        s.live_recent = 1;
        s.recent_hold_ms = 1500;
    })
    .await;
    e.ctl.tune(|t| t.paused_hold_ms = 2000);
    let blob = e.open("paused-blob.html").await;
    let at = e.eval_async(&blob, "window.start(3)").await.as_f64().unwrap_or(0.0);
    ensure(at >= 3.0, format!("the video did not reach 3 s: {at}"))?;
    e.open("blank.html").await;
    // 바닥 유지(1.5초)와 멈춘 미디어 유지(2초)가 모두 지날 때까지 충분히 기다린다
    sleep(7_000).await;
    ensure(e.tab(&blob).is_some_and(|t| !t.frozen), "a released floor tab with a paused video it cannot restore was frozen")?;
    ensure(e.ctl.skip_reason(&blob) == Some(Skip::PausedMedia), format!("skip reason: {:?}", e.ctl.skip_reason(&blob)))?;
    ensure(e.ctl.copy_bytes() == 0, "a copy was made for the paused video")?;
    Ok("a window's previous tab whose floor expired: a paused blob: video stays live past the hold time (PausedMedia); a paused http audio freezes".into())
}

// ---------------------------------------------------------------------------------------------
// 4. 확인하지 못한 소리·캡처

/// 실행 중인 `AudioContext`는 소리가 나는 것으로 보고 확인하지 못한 상태의 한도 시간(`uncertain_ms`)이 지나도 계속 막는다(소리가 나는지 알 길이 없고, 음악·통화가 끊기는 쪽이 더 나쁘다).
/// 멈추거나(`suspend`) 닫으면 막지 않는다. 확실히 소리 나는 미디어도 한도가 지나도 막는다.
async fn a_running_audio_context_keeps_blocking_until_suspended_or_closed(fx: &Arc<Fixtures>) -> Res {
    let e = Env::with_args(fx, &[AUTOPLAY], |_| {}).await;
    let a = e.open("audio.html").await;
    let state = e.eval_async(&a, "window.start()").await;
    ensure(state == json!("running"), format!("AudioContext is not running in this Chrome: {state}"))?;
    e.ctl.tune(|t| t.uncertain_ms = 1500);
    let first = e.freeze_after_hiding(&a).await;
    skipped(&first, Skip::Media, "a running AudioContext")?;
    sleep(1700).await;
    skipped(&e.ctl.freeze_now(&a).await, Skip::Media, "a running AudioContext after the uncertain time ran out")?;
    // 멈춘 컨텍스트는 소리가 나지 않는다
    let state = e.eval_async(&a, "window.ctx.suspend().then(() => window.ctx.state)").await;
    ensure(state == json!("suspended"), format!("the AudioContext did not suspend: {state}"))?;
    sleep(300).await;
    frozen_copy(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after the AudioContext was suspended: {m}"))?;
    // 닫은 컨텍스트도 막지 않는다
    let c = e.open("audio.html").await;
    let state = e.eval_async(&c, "window.start()").await;
    ensure(state == json!("running"), format!("the second AudioContext is not running: {state}"))?;
    skipped(&e.freeze_after_hiding(&c).await, Skip::Media, "a second running AudioContext")?;
    e.eval_async(&c, "window.ctx.close().then(() => window.ctx.state)").await;
    sleep(300).await;
    frozen_copy(&e.ctl.freeze_now(&c).await).map_err(|m| format!("after the AudioContext was closed: {m}"))?;

    // 소리 나게 재생 중인 미디어는 확실하다
    let m = e.open("paused-audio.html?loud").await;
    e.eval_async(&m, "(async () => { const a = document.getElementById('a'); a.muted = false; a.volume = 1; a.loop = true; await a.play(); return !a.paused; })()").await;
    ensure(wait_for(5000, || async { e.eval(&m, "document.getElementById('a').readyState > 2 && !document.getElementById('a').paused").await == json!(true) }).await, "audio is not playing")?;
    let first = e.freeze_after_hiding(&m).await;
    skipped(&first, Skip::Media, "an audibly playing <audio>")?;
    sleep(1700).await;
    skipped(&e.ctl.freeze_now(&m).await, Skip::Media, "an audibly playing <audio> after the uncertain time")?;
    Ok("a running AudioContext keeps blocking past the uncertain time and stops blocking once suspended or closed; an audibly playing <audio> keeps blocking".into())
}

// ---------------------------------------------------------------------------------------------
// 5. 개발자 도구와 앱 창

/// 개발자 도구가 열린 탭은 얼리지 않는다. 도구 화면이 어느 탭을 보는지 알려 주면 그 탭만, 모르면 도구가 나타났을 때 앞에 있던 탭만이다(모든 탭이 아니다). 도구를 닫으면 얼린다.
async fn tabs_with_devtools_open_are_never_frozen(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("plain.html?inspected").await;
    let other = e.open("plain.html?other").await;
    let host = e.chrome.ws_url.trim_start_matches("ws://").split('/').next().unwrap_or("").to_string();
    // 보는 탭을 알려 주는 도구 화면
    let r = e.cdp.browser("Target.createTarget", json!({ "url": format!("devtools://devtools/bundled/devtools_app.html?ws={host}/devtools/page/{a}") })).await.map_err(err)?;
    let dev = r["targetId"].as_str().ok_or("no devtools target")?.to_string();
    ensure(wait_for(8000, || async { e.ctl.list_tabs().iter().any(|t| t.url.starts_with("devtools://")) }).await, "the devtools window never appeared in the tab table")?;
    e.open("blank.html").await;
    let inspected = e.ctl.freeze_now(&a).await;
    skipped(&inspected, Skip::DevTools, "the inspected tab")?;
    frozen_copy(&e.ctl.freeze_now(&other).await).map_err(|m| format!("a tab devtools is not looking at: {m}"))?;
    // 도구를 닫으면 얼 수 있다
    e.cdp.browser("Target.closeTarget", json!({ "targetId": dev })).await.map_err(err)?;
    ensure(wait_for(8000, || async { !e.ctl.list_tabs().iter().any(|t| t.url.starts_with("devtools://")) }).await, "the devtools window did not go away")?;
    frozen_copy(&e.ctl.freeze_now(&a).await).map_err(|m| format!("after closing devtools: {m}"))?;

    // 보는 탭을 알려 주지 않는 도구 화면(크롬 안에서 여는 도구): 도구가 나타났을 때 앞에 있던 탭만 지킨다. 한 도구 화면이 모든 탭의 동결을 끄지 않는다
    let b = e.open("plain.html?b").await;
    let c = e.open("plain.html?c").await;
    e.ctl.activate(&c).await.map_err(err)?;
    ensure(wait_for(5000, || async { e.tab(&c).is_some_and(|t| t.active) }).await, "tab c never became the front tab")?;
    let r = e.cdp.browser("Target.createTarget", json!({ "url": "devtools://devtools/bundled/devtools_app.html?remoteBase=x&targetType=tab&can_dock=true" })).await.map_err(err)?;
    let dev2 = r["targetId"].as_str().ok_or("no devtools target")?.to_string();
    ensure(wait_for(8000, || async { e.ctl.list_tabs().iter().any(|t| t.url.starts_with("devtools://")) }).await, "the second devtools window never appeared")?;
    e.open("blank.html").await;
    skipped(&e.ctl.freeze_now(&c).await, Skip::DevTools, "devtools of the tab that was in front, tab c")?;
    frozen_copy(&e.ctl.freeze_now(&b).await).map_err(|m| format!("one unnamed devtools window must not protect every tab: {m}"))?;
    e.cdp.browser("Target.closeTarget", json!({ "targetId": dev2 })).await.map_err(err)?;
    ensure(wait_for(8000, || async { !e.ctl.list_tabs().iter().any(|t| t.url.starts_with("devtools://")) }).await, "the second devtools window did not go away")?;
    frozen_copy(&e.ctl.freeze_now(&c).await).map_err(|m| format!("after closing the second devtools: {m}"))?;
    Ok("the inspected tab was skipped (DevTools) while another froze; an unnamed devtools window protected only the tab that was in front, not every tab; closing devtools freed them".into())
}

/// 창이 둘이라 앞에 있다고 알던 탭(MRU)이 사용자가 도구를 연 탭이 아닐 수 있다: 이름 없는 도구 화면은 앱이 알려 준 탭을 본다(`devtools_opened_for`).
/// 앱이 모르면 앱의 창 추적이 알려 준 키 창의 활성 탭(`KeyTabSource`)으로 짐작을 바로잡는다. 어느 쪽이든 앞에 있던 탭이 아니라 그 탭만 지킨다.
async fn devtools_protects_the_tab_it_was_opened_for_not_the_most_recent_one(fx: &Arc<Fixtures>) -> Res {
    struct FixedKey(Option<String>);
    impl tabripple_core::tabs::KeyTabSource for FixedKey {
        fn key_tab(&self) -> std::pin::Pin<Box<dyn Future<Output = Option<String>> + Send>> {
            let v = self.0.clone();
            Box::pin(async move { v })
        }
    }
    const UNNAMED: &str = "devtools://devtools/bundled/devtools_app.html?remoteBase=x&targetType=tab&can_dock=true";
    let e = Env::new(fx, |_| {}).await;
    let mut notes = Vec::new();

    // 앱이 알린다: 도구를 연 명령은 b의 브라우저에 내려졌다. 앞에 있던 탭은 c다.
    let b = e.open("plain.html?hint-b").await;
    let c = e.open("plain.html?hint-c").await;
    e.ctl.activate(&c).await.map_err(err)?;
    ensure(wait_for(5000, || async { e.tab(&c).is_some_and(|t| t.active) }).await, "tab c never became the front tab")?;
    e.ctl.devtools_opened_for(&b);
    let dev = e.cdp.browser("Target.createTarget", json!({ "url": UNNAMED })).await.map_err(err)?["targetId"].as_str().ok_or("no devtools target")?.to_string();
    ensure(wait_for(8000, || async { e.ctl.list_tabs().iter().any(|t| t.url.starts_with("devtools://")) }).await, "the devtools window never appeared")?;
    e.open("blank.html").await;
    skipped(&e.ctl.freeze_now(&b).await, Skip::DevTools, "the tab the app said devtools was opened for")?;
    frozen_copy(&e.ctl.freeze_now(&c).await).map_err(|m| format!("the tab in front is not the one devtools looks at: {m}"))?;
    e.cdp.browser("Target.closeTarget", json!({ "targetId": dev })).await.map_err(err)?;
    ensure(wait_for(8000, || async { !e.ctl.list_tabs().iter().any(|t| t.url.starts_with("devtools://")) }).await, "the devtools window did not go away")?;
    frozen_copy(&e.ctl.freeze_now(&b).await).map_err(|m| format!("after closing devtools: {m}"))?;
    notes.push("the tab the app named was protected, not the most recent one");

    // 앱이 도구를 연 탭을 모른다: 앞에 있던 탭 c로 짐작했다가, 앱의 창 추적이 알려 준 키 창의 활성 탭 d로 바로잡는다
    let d = e.open("plain.html?key-d").await;
    let f = e.open("plain.html?key-f").await;
    e.ctl.activate(&f).await.map_err(err)?;
    ensure(wait_for(5000, || async { e.tab(&f).is_some_and(|t| t.active) }).await, "tab f never became the front tab")?;
    e.ctl.set_key_tab_source(Arc::new(FixedKey(Some(d.clone()))));
    let dev = e.cdp.browser("Target.createTarget", json!({ "url": UNNAMED })).await.map_err(err)?["targetId"].as_str().ok_or("no devtools target")?.to_string();
    ensure(wait_for(8000, || async { e.ctl.list_tabs().iter().any(|t| t.url.starts_with("devtools://")) }).await, "the second devtools window never appeared")?;
    e.open("blank.html").await;
    // 짐작(f)이 바로잡히기까지 잠깐 걸린다. 바로잡기 전에 f를 얼리면 안 되므로 먼저 d가 지켜지는 것을 기다린다
    ensure(wait_for(8000, || async { e.ctl.freeze_now(&d).await == FreezeOutcome::Skipped(Skip::DevTools) }).await, "the key window's tab was not protected")?;
    frozen_copy(&e.ctl.freeze_now(&f).await).map_err(|m| format!("the guessed tab stayed protected after the app named the key window's tab: {m}"))?;
    e.cdp.browser("Target.closeTarget", json!({ "targetId": dev })).await.map_err(err)?;
    notes.push("without a hint the key window's tab replaced the MRU guess");
    Ok(notes.join("; "))
}

/// 앱 창(`--app`, PWA)의 탭은 얼리지 않는다: 가드가 알아본다. 보통 탭은 아니다.
async fn app_windows_are_not_frozen(fx: &Arc<Fixtures>) -> Res {
    let app_url = fx.url("plain.html?app");
    let flag = format!("--app={app_url}");
    let e = Env::with_args(fx, &[flag.as_str()], |_| {}).await;
    ensure(wait_for(15000, || async { e.ctl.list_tabs().iter().any(|t| t.url == app_url && t.attached) }).await, format!("app window tab missing: {:?}", e.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;
    let app = e.ctl.list_tabs().into_iter().find(|t| t.url == app_url).unwrap().id;
    e.ready(&app).await;
    let normal = e.open("plain.html?normal").await;
    let s = e.session(&app).await;
    let g = tabripple_core::page::scan_session(&e.cdp, &s, false).await.map_err(err)?;
    ensure(g.app, "the app window was not recognized")?;
    let n = e.session(&normal).await;
    let g2 = tabripple_core::page::scan_session(&e.cdp, &n, false).await.map_err(err)?;
    ensure(!g2.app, "an ordinary tab was taken for an app window")?;
    // 숨겨진 앱 창도 동결 시도는 거절된다
    let out = e.ctl.freeze_now(&app).await;
    ensure(matches!(out, FreezeOutcome::Skipped(Skip::AppWindow) | FreezeOutcome::Skipped(Skip::Active)), format!("freezing the app window: {out:?}"))?;
    ensure(e.tab(&app).is_some_and(|t| !t.frozen), "the app window was frozen")?;
    Ok(format!("app window recognized (display-mode: standalone), ordinary tab not; freeze refused with {out:?}"))
}

// ---------------------------------------------------------------------------------------------
// 7. 최근 복사본

/// 탭을 닫아도, 다른 곳으로 이동해도 복사본은 최근 복사본으로 남는다. 닫은 탭 다시 열기(같은 주소)와 뒤로 가기가 그 복사본을 다시 보여 주고,
/// 모두 지우기(`wipe_all`)는 최근 복사본까지 지운다.
async fn recent_copies_survive_close_and_back(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    // 닫은 탭
    let a = e.open("long.html").await;
    let copy = frozen_copy(&e.freeze_after_hiding(&a).await)?;
    let frozen_url = e.url_of(&a).await;
    e.ctl.close(&a).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.tab(&a).is_none() }).await, "the tab did not close")?;
    sleep(800).await;
    ensure(e.copy_exists(&copy) && e.ctl.recent_copy_bytes() > 0, "the copy of the closed tab was deleted")?;
    let reopened = e.open_copy_of(&frozen_url).await;
    ensure(e.tab(&reopened).is_some_and(|t| t.frozen && t.url == e.orig("long.html")), "the reopened tab did not show the copy")?;
    ensure(e.ctl.recent_copy_bytes() == 0, "the copy is still counted as recent while a tab shows it")?;

    // 다른 곳으로 이동했다가 뒤로 가기. 주소 입력으로 떠난다: 복사본의 링크를 누르면 크롬처럼 진짜 페이지에서 가려고 먼저 되살리므로(`copy_link`) 복사본이 남지 않는다
    let b = e.open("long.html").await;
    let copy_b = frozen_copy(&e.freeze_after_hiding(&b).await)?;
    e.ctl.activate(&b).await.map_err(err)?;
    sleep(1000).await;
    let s = e.session(&b).await;
    e.cdp.page(&s, "Page.navigate", json!({ "url": e.orig("plain.html") })).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.is_orig(&b, "plain.html").await }).await, "typed navigation did not happen")?;
    ensure(wait_for(5000, || async { e.ctl.recent_copy_bytes() > 0 }).await, "the copy was not kept after navigating away")?;
    ensure(e.copy_exists(&copy_b), "the copy directory was deleted after navigating away")?;
    e.eval(&b, "history.back()").await;
    ensure(wait_for(10000, || async { e.tab(&b).is_some_and(|t| t.frozen) }).await, format!("back did not show the copy again: {}", e.url_of(&b).await))?;
    ensure(e.url_of(&b).await.contains(&copy_b), "back showed another copy")?;

    // 모두 지우기는 최근 복사본까지 지운다
    e.ctl.close(&b).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.tab(&b).is_none() }).await, "tab b did not close")?;
    sleep(800).await;
    ensure(e.ctl.recent_copy_bytes() > 0, "no recent copy before the wipe")?;
    e.ctl.wipe_all().await;
    ensure(e.ctl.copy_bytes() == 0 && !e.copy_exists(&copy_b) && !e.copy_exists(&copy), "wipe_all left copies")?;
    Ok("a closed tab's copy and a copy left by navigating away stayed; reopening and back showed them again; wipe_all removed them".into())
}

/// 세션에 남지 않는 탭(에이전트 작업공간, 시크릿 창)의 복사본은 최근 복사본으로 남지 않는다: 탭을 닫거나 다른 곳으로 이동하면 바로 지워진다.
/// 같은 일을 하는 보통 탭은 남긴다(위 시험).
async fn closed_agent_tabs_leave_no_recent_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    // 닫은 에이전트 탭
    let a = e.open("long.html").await;
    e.ctl.keep_out_of_session(&a);
    let copy_a = frozen_copy(&e.freeze_after_hiding(&a).await)?;
    e.ctl.close(&a).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.tab(&a).is_none() }).await, "the agent tab did not close")?;
    sleep(800).await;
    ensure(!e.copy_exists(&copy_a) && e.ctl.recent_copy_bytes() == 0, "the closed agent tab's copy went into the recent cache")?;

    // 에이전트 탭이 복사본에서 다른 곳으로 이동했다
    let b = e.open("long.html").await;
    e.ctl.keep_out_of_session(&b);
    let copy_b = frozen_copy(&e.freeze_after_hiding(&b).await)?;
    e.ctl.activate(&b).await.map_err(err)?;
    sleep(1000).await;
    e.click_at(&b, "(() => { const r = document.querySelector('a.l[href$=\"plain.html\"]').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()").await;
    ensure(wait_for(8000, || async { e.is_orig(&b, "plain.html").await }).await, "link did not navigate")?;
    ensure(wait_for(5000, || async { !e.copy_exists(&copy_b) }).await, "the copy an agent tab navigated away from stayed on disk")?;
    ensure(e.ctl.recent_copy_bytes() == 0, "the copy an agent tab left is counted as recent")?;

    // 대조: 같은 일을 하는 보통 탭은 최근 복사본을 남긴다
    let c = e.open("long.html").await;
    let copy_c = frozen_copy(&e.freeze_after_hiding(&c).await)?;
    e.ctl.close(&c).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.tab(&c).is_none() }).await, "tab c did not close")?;
    sleep(800).await;
    ensure(e.copy_exists(&copy_c) && e.ctl.recent_copy_bytes() > 0, "a normal tab's copy should stay as a recent copy")?;
    Ok("an agent tab's copy was deleted on close and on navigating away while a normal tab's copy stayed as a recent copy".into())
}

// ---------------------------------------------------------------------------------------------
// 8. history.state

/// 앱을 껐다 켜도 `history.state`가 돌아온다(복사본의 암호화한 상태 파일에서).
async fn history_state_survives_a_restart(fx: &Arc<Fixtures>) -> Res {
    let tweak = |s: &mut Settings| s.restore_session = true;
    let e = Env::new(fx, tweak).await;
    e.ctl.restore_session().await;
    let a = e.open("spa-state.html").await;
    let state = json!({ "route": "detail", "id": 7, "token": "zq-state-4417", "list": [1, "two", null] });
    e.eval(&a, &format!("history.pushState({state}, '', '?item=7')")).await;
    sleep(300).await;
    let copy = frozen_copy(&e.freeze_after_hiding(&a).await)?;
    sleep(2500).await;
    e.ctl.begin_shutdown();
    // 디스크의 어느 파일에도 상태가 평문으로 없다
    let plain = walk_files(&e.data).into_iter().filter(|p| std::fs::read(p).is_ok_and(|b| b.windows(13).any(|w| w == b"zq-state-4417"))).collect::<Vec<_>>();
    ensure(plain.is_empty(), format!("history.state in plain text: {plain:?}"))?;
    ensure(e.data.join("copies").join(&copy).join("state").is_file(), "no encrypted state file")?;
    let kept = temp_dir("state-data");
    copy_dir(&e.data, &kept).map_err(err)?;
    drop(e);

    let e2 = Env::with_data(fx, kept.clone(), tweak).await;
    e2.ctl.restore_session().await;
    ensure(wait_for(10000, || async { e2.ctl.list_tabs().iter().any(|t| t.url == e2.orig("spa-state.html?item=7")) }).await, format!("tabs after the restart: {:?}", e2.ctl.list_tabs().iter().map(|t| &t.url).collect::<Vec<_>>()))?;
    let t = e2.ctl.list_tabs().into_iter().find(|t| t.url == e2.orig("spa-state.html?item=7")).unwrap();
    ensure(t.frozen && e2.url_of(&t.id).await.contains(&copy), "the restored tab should reuse its copy")?;
    e2.ctl.revive(&t.id).await.map_err(err)?;
    ensure(wait_for(10000, || async { e2.is_orig(&t.id, "spa-state.html?item=7").await && e2.eval(&t.id, "document.readyState").await == json!("complete") }).await, "did not revive")?;
    let seen = e2.eval(&t.id, "window.seenAtStart").await;
    let same = seen.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) == Some(state.clone());
    ensure(same, format!("the first script saw {seen}, want {state}"))?;
    drop(e2);
    let _ = std::fs::remove_dir_all(&kept);
    Ok("history.state was written encrypted, survived a restart, and the first script of the revived page saw it".into())
}

fn walk_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// 9. POST 결과

/// 양식 전송(POST)의 결과 문서도 얼린다. 얼려도 다시 전송하지 않고, 복사본을 보면 양식 내용은 보내지 않은 채 주소만 GET으로 한 번 불러온다.
async fn post_results_freeze_and_load_by_get_without_resending(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.dwell_revive_ms = 600).await;
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    let h0 = support::hits("post-result");
    let posts = support::hits("POST post-result");
    e.click_at(&a, &center_of("go")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-result").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    ensure(e.eval(&a, "document.getElementById('m').textContent").await == json!("method POST body [q=order-42]"), "post result text")?;
    let sent = support::hits("post-result");
    ensure(sent == h0 + 1, format!("the form was sent {} times", sent - h0))?;
    sleep(300).await;
    let copy = frozen_copy(&e.freeze_after_hiding(&a).await).map_err(|m| format!("post result: {m}"))?;
    ensure(e.tab(&a).is_some_and(|t| t.frozen && t.url == e.orig("post-result")), "tab view should show the post result's address")?;
    ensure(support::hits("post-result") == sent, "freezing resent the form")?;
    // 복사본에는 스크립트도, 안내도 없다(안내는 주소를 GET으로 불러 봤더니 오류였을 때만 붙는다)
    ensure(e.tab(&a).is_some_and(|t| t.frozen), "the tab should be a copy before it is viewed")?;
    let history = |id: &str| {
        let id = id.to_string();
        let e = &e;
        async move {
            let s = e.session(&id).await;
            e.cdp.page(&s, "Page.getNavigationHistory", json!({})).await.map(|h| (h["currentIndex"].as_u64().unwrap_or(0), h["entries"].as_array().cloned().unwrap_or_default())).ok()
        }
    };
    let (_, before) = history(&a).await.ok_or("no history")?;
    // 보면(오래 보기 되살림): 양식은 다시 전송하지 않고 주소만 GET으로 불러온다. 기록 항목은 그 자리에서 바뀐다
    e.ctl.activate(&a).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "post-result").await && e.eval(&a, "document.getElementById('m') && document.getElementById('m').textContent").await == json!("method GET body []") }).await, "viewing the copy did not load the address by GET")?;
    sleep(800).await;
    ensure(support::hits("POST post-result") == posts + 1, format!("viewing resent the form ({} POST requests)", support::hits("POST post-result") - posts))?;
    ensure(support::hits("post-result") == sent + 1, format!("expected exactly one GET, saw {} requests", support::hits("post-result") - sent))?;
    let (cur, entries) = history(&a).await.ok_or("no history")?;
    ensure(entries.len() == before.len(), format!("history changed size: {} -> {}", before.len(), entries.len()))?;
    let at = entries.get(cur as usize).and_then(|x| x["url"].as_str()).unwrap_or("").to_string();
    ensure(at == e.orig("post-result"), format!("the current entry is {at}, not the form result's address"))?;
    // 쓰고 난 복사본은 남기지 않는다: 그 복사본을 가리키는 기록 항목이 없다
    ensure(wait_for(5000, || async { !e.copy_exists(&copy) }).await, "the spent copy was kept")?;
    Ok("POST result frozen (not resent); viewing it loaded the address by one GET without another POST, replacing its history entry".into())
}

/// 양식 전송(POST)의 결과 문서는 새 기록 항목으로 이동해 얼리는데(`location.assign`), 그 문서 뒤에 앞으로 가기 항목이 있으면 이동이 그 항목들을 잘라 낸다.
/// 그래서 앞으로 가기 항목이 있는 POST 결과는 얼리지 않고, 기록은 그대로 남는다. 앞으로 갈 항목이 없는 POST 결과와 있는 일반 문서는 얼린다.
async fn a_post_result_with_forward_history_is_not_frozen(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &center_of("go")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-result").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    let s = e.session(&a).await;
    let history = || async { e.cdp.page(&s, "Page.getNavigationHistory", json!({})).await.map(|h| (h["currentIndex"].as_u64().unwrap_or(0), h["entries"].as_array().cloned().unwrap_or_default())).ok() };
    // 링크를 눌러 떠났다가 뒤로 가기로 결과 문서에 돌아온다: 뒤에 앞으로 가기 항목이 하나 생긴다
    e.cdp.page(&s, "Page.navigate", json!({ "url": e.fx.url("plain.html?away") })).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.is_orig(&a, "plain.html?away").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "did not leave the form result")?;
    let (cur, entries) = history().await.ok_or("no history")?;
    e.cdp.page(&s, "Page.navigateToHistoryEntry", json!({ "entryId": entries[cur as usize - 1]["id"] })).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-result").await && e.eval(&a, "document.getElementById('m') && document.readyState").await == json!("complete") }).await, "did not come back to the form result")?;
    sleep(600).await;
    let (cur, before) = history().await.ok_or("no history")?;
    ensure((cur as usize) + 1 < before.len(), format!("no forward entry after going back: {cur}/{}", before.len()))?;
    let out = e.freeze_after_hiding(&a).await;
    skipped(&out, Skip::PostResult, "a form result with an entry to go forward to")?;
    let (cur2, after) = history().await.ok_or("no history")?;
    ensure(
        cur2 == cur && after.len() == before.len() && after.iter().zip(&before).all(|(x, y)| x["url"] == y["url"]),
        format!("the history changed: {cur}/{} -> {cur2}/{}", before.len(), after.len()),
    )?;
    ensure(e.tab(&a).is_some_and(|t| !t.frozen) && e.is_orig(&a, "post-result").await, "the tab was replaced")?;
    Ok("a form result with a forward entry stayed live and its history kept the forward entry".into())
}

// ---------------------------------------------------------------------------------------------
// 10. 라이브 앱은 신호를 보인 탭만

/// 숨겨진 채 제목이 바뀐 탭만 라이브로 표시되고, 같은 사이트의 조용한 탭은 얼린다(알아 둔 사이트의 말미 `live_probation_ms`가 지난 뒤).
async fn live_app_exemption_is_per_tab(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 5).await;
    let live = e.open("titled.html").await;
    let quiet = e.open("plain.html?quiet").await;
    e.open("blank.html").await;
    let ok = wait_for(70_000, || async { e.ctl.live_apps().iter().any(|(h, _)| h == "127.0.0.1") }).await;
    ensure(ok, format!("the ticking tab was not recognized: {:?}", e.tab(&live).map(|t| (t.title, t.active, t.loading))))?;
    // 알아 둔 사이트의 새 탭은 말미 동안 라이브로 본다
    let other = e.open("plain.html?late").await;
    e.open("blank.html").await;
    e.ctl.sweep().await;
    ensure(e.tab(&other).is_some_and(|t| t.live_app), "a fresh tab of a known site should get the probation")?;
    // 말미를 없애면 신호를 보인 탭만 남는다
    e.ctl.tune(|t| t.live_probation_ms = 0);
    let mut s = e.ctl.settings();
    s.live_recent = 0;
    e.ctl.set_settings(s);
    let r = e.ctl.sweep().await;
    ensure(e.tab(&live).is_some_and(|t| t.live_app && !t.frozen), "the tab that showed the signal lost its mark")?;
    ensure(r.frozen.contains(&quiet) && r.frozen.contains(&other) && !r.frozen.contains(&live), format!("frozen {:?}: the quiet tabs of the same site should freeze, the ticking one not", r.frozen))?;
    // 사이트를 목록에서 빼면 그 탭도 일반 탭이다. 다만 신호가 다시 오면 다시 들어가고, 동결은 교체 직전에도 라이브 앱인지 다시 본다:
    // 2초마다 안 읽은 수를 바꾸는 이 페이지는 동결하는 사이 다시 신호를 보여 얼지 않는 것이 맞다. 그래서 숫자 세기를 멈추고, 마지막으로 바뀐 제목을 코어가 읽은 뒤에 뺀다
    e.eval(&live, "for (let i = 1; i < 1000; i++) clearInterval(i); document.title").await;
    let settled = wait_for(8000, || async {
        let doc = e.eval(&live, "document.title").await;
        e.tab(&live).is_some_and(|t| json!(t.title) == doc)
    })
    .await;
    ensure(settled, "the core did not read the last title")?;
    sleep(1000).await;
    ensure(e.ctl.forget_live_app("127.0.0.1"), "forget")?;
    let r = e.ctl.sweep().await;
    let hosts = e.ctl.live_apps().into_iter().map(|(h, _)| h).collect::<Vec<_>>();
    ensure(r.frozen.contains(&live), format!("after forgetting the site the tab that had ticked should freeze: {:?} (skip {:?}, live apps {hosts:?})", r.frozen, e.ctl.skip_reason(&live)))?;
    ensure(hosts.is_empty(), format!("the forgotten site came back without a new signal: {hosts:?}"))?;
    Ok("only the tab whose title kept changing was exempt; quiet tabs of the same host froze once the probation ended; forgetting the site released the tab once it stopped signalling".into())
}

/// 자동 보관이 얼린 POST 결과를 보관해도 결과를 잃지 않는다: 보관 항목이 복사본과 POST 표시를 쥐고, 다시 열면 그 복사본을 보여 준다(주소를 GET으로 열지도, 다시 전송하지도 않는다).
async fn an_archived_form_result_reopens_its_copy_without_resending(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto_archive = true;
        s.max_tabs = 3;
        s.live_recent = 0;
    })
    .await;
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &center_of("go")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-result").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    let sent = support::hits("post-result");
    sleep(300).await;
    let copy = frozen_copy(&e.freeze_after_hiding(&a).await).map_err(|m| format!("post result: {m}"))?;
    for i in 0..4 {
        e.open(&format!("plain.html?n={i}")).await;
    }
    e.ctl.sweep().await;
    ensure(wait_for(8000, || async { e.tab(&a).is_none() }).await, "the form result tab was not archived")?;
    let hits = e.ctl.archive_search("post result");
    ensure(hits.len() == 1, format!("archive: {hits:?}"))?;
    let entry = hits[0].clone();
    ensure(entry.post && entry.copy.as_deref() == Some(copy.as_str()), format!("the entry lost the form result: {entry:?}"))?;
    ensure(e.copy_exists(&copy), "the archived form result's copy was deleted when its tab closed")?;
    // 다시 열기: 복사본이 동결 화면으로 뜬다. 주소를 GET으로 열지 않는다(여기서는 동결 주소를 새 탭에서 연다: 시험 크롬은 새 탭의 첫 이동을 가로채지 못한다)
    let taken = e.ctl.archive_take(&entry.id).map_err(err)?.ok_or("the entry vanished")?;
    let url = e.ctl.archived_url(&taken);
    ensure(url.contains(&copy) && !url.contains("lz=1"), format!("the reopen address is not the saved copy: {url}"))?;
    let id = e.open_copy_of(&url).await;
    ensure(support::hits("post-result") == sent, format!("restoring resent or reloaded the form result ({} requests)", support::hits("post-result")))?;
    ensure(e.tab(&id).is_some_and(|t| t.frozen && t.url == e.orig("post-result")), "the restored tab should show the form result's address as a saved copy")?;
    // 복사본의 안내는 주소를 GET으로 불러 봤더니 오류였을 때만 붙는다(여기서는 아직 보지 않았다)
    let text = e.eval(&id, "document.body.innerText").await;
    ensure(text.as_str().is_some_and(|t| !t.contains("양식을 제출해서")) && e.eval(&id, "document.images.length").await.as_i64().unwrap_or(0) > 0, format!("the saved copy is not shown as a plain copy: {text}"))?;
    ensure(e.ctl.archive_search("post result").is_empty(), "the entry stayed in the archive after restoring")?;
    Ok("an archived form result kept its copy; reopening showed the saved copy without any request".into())
}

// ---------------------------------------------------------------------------------------------
// 11. 곧 지나가는 이유와 시간 제한

/// 에이전트가 쓰기 시작해서 그만둔 동결은 실패가 아니다: 점점 길게 쉬지 않고 쓰는 시간이 끝나는 대로 다시 해 본다.
async fn transient_skips_are_retried_without_backoff(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let a = e.open("tall.html").await;
    e.open("blank.html").await;
    e.ctl.inject_freeze_delay(1500);
    let ctl = e.ctl.clone();
    let sweeping = tokio::spawn(async move { ctl.sweep().await });
    sleep(500).await;
    e.ctl.mark_busy(&a, 300);
    let first = sweeping.await.map_err(err)?;
    ensure(first.frozen.is_empty() && e.ctl.skip_reason(&a) == Some(Skip::Busy), format!("the first sweep froze {:?}, skip {:?}", first.frozen, e.ctl.skip_reason(&a)))?;
    e.ctl.inject_freeze_delay(0);
    // 이전에는 실패 한 번에 5초를 쉬었다. 이제는 쓰는 시간이 끝난 뒤 곧바로 다시 해 본다
    sleep(1300).await;
    let again = e.ctl.sweep().await;
    ensure(again.frozen.contains(&a), format!("the second sweep (1.3 s later) froze {:?}; the tab was held back as if the failure were real", again.frozen))?;
    Ok("a freeze that gave way to the agent was retried about a second later instead of after a backoff".into())
}

/// 동결 시간 제한은 동결 자리를 얻은 뒤부터 센다: 자리를 기다리는 동안 제한이 흐르지 않는다.
async fn freeze_deadline_starts_after_a_slot_is_free(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.live_recent = 0).await;
    let tabs = [e.open("plain.html?1").await, e.open("plain.html?2").await, e.open("plain.html?3").await];
    e.open("blank.html").await;
    // 한 동결이 지연 때문에 2.2초 걸린다. 자리는 둘이라 셋째는 앞의 하나가 끝나기를 기다린다. 제한은 3초
    e.ctl.inject_freeze_delay(2200);
    e.ctl.tune(|t| t.freeze_deadline_ms = 4500);
    let report = e.ctl.sweep().await;
    let frozen = tabs.iter().filter(|t| report.frozen.contains(*t)).count();
    // 제한을 요청 때부터 셌다면 자리를 기다린 셋째는 4.5초 안에 끝나지 못한다(기다림 약 3초 + 동결 약 3초)
    ensure(frozen == 3, format!("{frozen} of 3 tabs froze ({:?}); the third one gave up while waiting for a slot", report.frozen))?;
    Ok("three freezes through two slots all finished; the deadline did not run while the third waited".into())
}

/// 양식 전송(POST) 결과 탭을 만들어 얼린다. 돌려주는 것: (탭, 복사본).
async fn frozen_form_result(e: &Env) -> Result<(String, String), String> {
    let a = e.open("post-form.html").await;
    e.ctl.activate(&a).await.map_err(err)?;
    sleep(300).await;
    e.click_at(&a, &center_of("go")).await;
    ensure(wait_for(8000, || async { e.is_orig(&a, "post-result").await && e.eval(&a, "document.readyState").await == json!("complete") }).await, "form did not post")?;
    sleep(300).await;
    let copy = frozen_copy(&e.freeze_after_hiding(&a).await).map_err(|m| format!("post result: {m}"))?;
    Ok((a, copy))
}

/// 탭을 복제해 한 복사본을 두 탭이 보고 있을 때, 한 탭이 보관되고 다른 탭이 되살아나도(되살린 탭의 "다 쓴 복사본" 정리) 보관 항목이 쥔 복사본은 지워지지 않는다.
async fn reviving_a_duplicate_keeps_the_copy_an_archive_entry_holds(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto_archive = true;
        s.max_tabs = 100;
        s.live_recent = 0;
    })
    .await;
    let (a, copy) = frozen_form_result(&e).await?;
    // 복제: 같은 동결 주소를 새 탭에서 연다(두 탭이 한 복사본을 본다)
    let dup = e.open_copy_of(&tabripple_core::frozen_url::build(FETCH_BASE, &copy, &e.orig("post-result"))).await;
    ensure(e.tab(&dup).is_some_and(|t| t.frozen), "the duplicate does not show the saved copy")?;
    // 원래 탭만 보관한다
    let mut s = e.ctl.settings();
    s.max_tabs = e.ctl.list_tabs().len() - 1;
    e.ctl.set_settings(s);
    e.ctl.sweep().await;
    ensure(wait_for(8000, || async { e.tab(&a).is_none() }).await, "the original form result tab was not archived")?;
    let entry = e.ctl.archive_search("post result").into_iter().next().ok_or("nothing was archived")?;
    ensure(entry.post && entry.copy.as_deref() == Some(copy.as_str()), format!("the entry lost the copy: {entry:?}"))?;
    ensure(e.copy_exists(&copy), "the copy was deleted when the original tab was archived while the duplicate still showed it")?;
    // 복제한 탭을 되살린다: 그 탭이 놓은 복사본을 "다 썼다"고 지우는 정리가 보관 항목의 복사본까지 지우면 안 된다
    e.ctl.user_revive(&dup).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.tab(&dup).is_some_and(|t| !t.frozen) }).await, "the duplicate did not revive")?;
    sleep(1500).await;
    ensure(e.copy_exists(&copy), "reviving the duplicate deleted the copy the archive entry still holds")?;
    let taken = e.ctl.archive_take(&entry.id).map_err(err)?.ok_or("the entry vanished")?;
    let url = e.ctl.archived_url(&taken);
    ensure(url.contains(&copy) && !url.contains("lz=1"), format!("the reopen address is not the saved copy: {url}"))?;
    let sent = support::hits("post-result");
    let id = e.open_copy_of(&url).await;
    ensure(support::hits("post-result") == sent, "reopening resent or reloaded the form result")?;
    ensure(e.tab(&id).is_some_and(|t| t.frozen), "the reopened tab does not show the saved copy")?;
    Ok("a duplicate's revive left the archived copy alone, and the entry still reopened the saved copy".into())
}

/// 보관한 지 오래된(최근 복사본의 나이 한도를 넘은) 양식 결과를 다시 열 때, 항목을 뺀 뒤 새 탭이 복사본을 쥐기 전에 도는 복사본 정리가 복사본을 지우지 못한다.
/// 그래도 복사본이 없어졌으면 원래 주소를 GET으로 열지 않고 눌러야 여는 자리표시 화면을 보인다.
async fn an_old_archived_form_result_survives_the_handoff_to_its_new_tab(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.auto_archive = true;
        s.max_tabs = 3;
        s.live_recent = 0;
    })
    .await;
    // 나이 한도를 거의 0으로: 보관한 지 7일이 넘은 것과 같다
    e.ctl.tune(|t| t.recent_age_ms = 1);
    let (a, copy) = frozen_form_result(&e).await?;
    for i in 0..4 {
        e.open(&format!("plain.html?n={i}")).await;
    }
    e.ctl.sweep().await;
    ensure(wait_for(8000, || async { e.tab(&a).is_none() }).await, "the form result tab was not archived")?;
    let entry = e.ctl.archive_search("post result").into_iter().next().ok_or("nothing was archived")?;
    ensure(entry.copy.as_deref() == Some(copy.as_str()) && e.copy_exists(&copy), "the archive entry does not hold the copy")?;
    sleep(80).await;
    // 항목을 뺀다(보관함 화면이 하는 일). 새 탭이 열리기 전에 다른 탭의 복사본 정리가 끼어든다: 탭 하나를 얼렸다 닫으면 최근 복사본 정리가 돈다
    let taken = e.ctl.archive_take(&entry.id).map_err(err)?.ok_or("the entry vanished")?;
    let other = e.open("plain.html?n=9").await;
    let _ = frozen_copy(&e.freeze_after_hiding(&other).await)?;
    e.ctl.close(&other).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.tab(&other).is_none() }).await, "the other tab did not close")?;
    sleep(600).await;
    ensure(e.copy_exists(&copy), "the cleanup between taking the entry and opening its tab deleted the copy")?;
    let url = e.ctl.archived_url(&taken);
    ensure(url.contains(&copy) && !url.contains("lz=1"), format!("the reopen address is not the saved copy: {url}"))?;
    let sent = support::hits("post-result");
    let id = e.open_copy_of(&url).await;
    ensure(support::hits("post-result") == sent, "reopening resent or reloaded the form result")?;
    let text = e.eval(&id, "document.body.innerText").await;
    ensure(e.tab(&id).is_some_and(|t| t.frozen) && text.as_str().is_some_and(|t| !t.contains("양식을 제출해서")) && e.eval(&id, "document.images.length").await.as_i64().unwrap_or(0) > 0, format!("the reopened tab does not show the saved copy: {text}"))?;

    // 복사본이 그래도 없어졌으면(여기서는 데이터를 지운 것처럼): 원래 주소를 GET으로 열지 않고 자리표시 화면을 보인다
    let gone = tabripple_core::frozen_url::build_post(FETCH_BASE, "no-such-copy", &e.orig("post-result"), "post result");
    let sent = support::hits("post-result");
    let held = e.open_url("about:blank").await;
    let s = e.session(&held).await;
    e.cdp.page(&s, "Page.navigate", json!({ "url": gone })).await.map_err(err)?;
    ensure(wait_for(10000, || async { e.tab(&held).is_some_and(|t| t.frozen) }).await, "the missing copy did not show a placeholder")?;
    sleep(500).await;
    ensure(support::hits("post-result") == sent, "a missing form-result copy opened the original address")?;
    ensure(e.tab(&held).is_some_and(|t| t.frozen) && tabripple_core::frozen_url::is_frozen(FETCH_BASE, &e.url_of(&held).await), "the tab left the placeholder for the original address")?;
    let text = e.eval(&held, "document.body.innerText").await;
    ensure(text.as_str().is_some_and(|t| t.contains("양식을 제출해서")), format!("the placeholder does not say it is a form result: {text}"))?;
    Ok("the cleanup between taking an old archive entry and opening its tab left the copy alone; a missing copy shows the held placeholder, never a GET".into())
}

// ---------------------------------------------------------------------------------------------
// 13. 로그인 팝업과 연 탭

/// `window.open`으로 연 로그인 팝업이 열려 있는 동안 연 탭도 팝업도 얼리지 않는다. 팝업이 `postMessage`로 알리면 연 탭이 받는다.
/// 팝업이 닫히면 연 탭은 다시 얼 수 있다. 팝업이 오래 안 쓰이면(한도 시간) 연 탭을 붙들지 않는다.
async fn login_popups_keep_their_opener_alive(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let opener = e.open("popup-opener.html").await;
    e.ctl.activate(&opener).await.map_err(err)?;
    sleep(300).await;
    ensure(e.eval_async(&opener, "window.openLogin()").await == json!(true), "window.open was blocked")?;
    let found = wait_for(10000, || async { e.ctl.list_tabs().iter().any(|t| t.url.contains("popup-child") && t.attached) }).await;
    ensure(found, "the popup tab never appeared")?;
    let popup = e.ctl.list_tabs().into_iter().find(|t| t.url.contains("popup-child")).unwrap().id;
    e.ready(&popup).await;
    ensure(e.ctl.list_tabs().iter().find(|t| t.id == popup).is_some_and(|t| t.opener.as_deref() == Some(opener.as_str())), "the popup does not know its opener")?;
    // 다른 탭이 앞으로 온다: 연 탭도 팝업도 숨겨졌다
    e.open("blank.html").await;
    sleep(500).await;
    let first = e.ctl.freeze_now(&opener).await;
    ensure(first == FreezeOutcome::Skipped(Skip::Popup), format!("the opener of an open popup: {first:?}"))?;
    let second = e.ctl.freeze_now(&popup).await;
    // 팝업은 자기 창에서 보이는 탭이라 보통은 `Active`로 먼저 거절된다. 숨겨졌더라도 `Popup`이다
    ensure(matches!(second, FreezeOutcome::Skipped(Skip::Popup) | FreezeOutcome::Skipped(Skip::Active)), format!("a popup whose opener is waiting: {second:?}"))?;
    // 팝업이 알리면 연 탭이 받는다
    let sent = e.eval(&popup, "window.finish()").await;
    ensure(wait_for(5000, || async { e.eval(&opener, "JSON.stringify(window.msgs)").await.as_str().is_some_and(|m| m.contains("login-ok")) }).await, format!("the opener never received the login message (popup said {sent})"))?;
    ensure(e.tab(&opener).is_some_and(|t| !t.frozen), "the opener froze")?;
    // 팝업이 오래 안 쓰이면 연 탭을 붙들지 않는다
    // (팝업 창을 최소화해 숨긴다: 보이는 팝업은 한도와 상관없이 지킨다)
    let w = e.cdp.browser("Browser.getWindowForTarget", json!({ "targetId": popup })).await.map_err(err)?;
    e.cdp.browser("Browser.setWindowBounds", json!({ "windowId": w["windowId"], "bounds": { "windowState": "minimized" } })).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.tab(&popup).is_some_and(|t| !t.active) }).await, "the minimized popup is still visible")?;
    e.ctl.tune(|t| t.opener_hold_ms = 1500);
    sleep(2200).await;
    let stale = e.ctl.freeze_now(&opener).await;
    frozen_copy(&stale).map_err(|m| format!("an abandoned popup should not hold its opener: {m}"))?;
    e.ctl.revive(&opener).await.map_err(err)?;
    // 팝업이 닫히면 연 탭은 보통대로 얼 수 있다(한도를 되돌려 닫힘이 이유임을 가린다)
    e.ctl.tune(|t| t.opener_hold_ms = 30 * 60_000);
    ensure(wait_for(10000, || async { e.is_orig(&opener, "popup-opener.html").await }).await, "the opener did not revive")?;
    let held = wait_for(3000, || async { e.ctl.freeze_now(&opener).await == FreezeOutcome::Skipped(Skip::Popup) }).await;
    ensure(held, "the open popup stopped protecting its opener")?;
    e.ctl.close(&popup).await.map_err(err)?;
    ensure(wait_for(8000, || async { e.tab(&popup).is_none() }).await, "the popup did not close")?;
    sleep(500).await;
    frozen_copy(&e.ctl.freeze_now(&opener).await).map_err(|m| format!("after the popup closed: {m}"))?;
    Ok("an open login popup kept its opener and itself live, its message reached the opener, an abandoned popup stopped holding after the limit, and the opener froze once the popup closed".into())
}

// ---------------------------------------------------------------------------------------------
// 12. 입력 중 표시

/// 같은 주소에서 하는 AJAX 저장은 저장이 확인될 때만 입력 중 표시를 푼다. 확인은 같은 프레임·같은 출처에서 마지막 편집 뒤에 나간 2xx 쓰기 요청의 본문
/// (글·폼 인코딩·multipart·JSON)에 지금 입력 중인 칸의 값이 모두 실려 있을 때다. 분석 요청·다른 출처·일부 칸만 실은 요청·거절된 저장·저장 뒤의 입력은 풀지 못한다.
async fn an_ajax_save_clears_the_in_progress_mark_only_when_proven(fx: &Arc<Fixtures>) -> Res {
    let mut notes = Vec::new();
    // 칸의 글을 싣고 2xx로 끝난 저장은 입력 중 표시를 푼다: 본문이 글·JSON·폼 인코딩·multipart 어느 모양이어도
    let e = Env::new(fx, |_| {}).await;
    for (query, what) in [("", "text/plain"), ("?fmt=json", "JSON"), ("?fmt=form", "form-encoded"), ("?fmt=multipart", "multipart")] {
        let a = e.open(&format!("autosave.html{query}")).await;
        e.ctl.activate(&a).await.map_err(err)?;
        sleep(400).await;
        e.click_at(&a, &center_of("i")).await;
        e.type_text(&a, "draft one").await;
        let before = support::hits("post-result");
        e.click_at(&a, &center_of("sb")).await;
        ensure(wait_for(5000, || async { e.eval(&a, "document.getElementById('s').textContent").await == json!("saved") }).await, format!("the {what} save did not succeed"))?;
        ensure(support::hits("post-result") == before + 1, "the form was not sent exactly once")?;
        sleep(300).await;
        frozen_copy(&e.freeze_after_hiding(&a).await).map_err(|m| format!("a {what} save that carried the typed text: {m}"))?;
    }
    notes.push("a save that carried the text cleared the mark (text, JSON, form-encoded, multipart)");

    // 같은 칸을 저장 뒤에 더 고치면 다시 입력 중이다. 200으로 검증 오류를 알린 서버의 저장도 고친 뒤에는 입력 중이다
    for (query, what) in [("", "typing after the save"), ("?invalid", "typing after a 200 validation error")] {
        let b = e.open(&format!("autosave.html{query}")).await;
        e.ctl.activate(&b).await.map_err(err)?;
        sleep(400).await;
        e.click_at(&b, &center_of("i")).await;
        e.type_text(&b, "draft two").await;
        e.click_at(&b, &center_of("sb")).await;
        ensure(wait_for(5000, || async { e.eval(&b, "document.getElementById('s').textContent").await != json!("saving") }).await, "the save did not finish")?;
        e.click_at(&b, &center_of("i")).await;
        e.type_text(&b, " and more").await;
        sleep(300).await;
        skipped(&e.freeze_after_hiding(&b).await, Skip::FormInput, what)?;
    }
    notes.push("typing after a save kept (also after a 200 validation error)");

    // 폼을 저장하지 않고 분석 요청만 2xx로 끝났다
    let p = e.open("autosave.html?analytics").await;
    e.ctl.activate(&p).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&p, &center_of("i")).await;
    e.type_text(&p, "never saved").await;
    e.click_at(&p, &center_of("sb")).await;
    ensure(wait_for(5000, || async { e.eval(&p, "document.getElementById('s').textContent").await == json!("pinged") }).await, "the analytics request did not finish")?;
    sleep(300).await;
    skipped(&e.freeze_after_hiding(&p).await, Skip::FormInput, "an unrelated analytics post")?;
    notes.push("unrelated analytics post kept");

    // 글을 그대로 실어 같은 출처에 보내고 200을 받았지만 미리 보기 요청이다: 저장하지 않은 글이므로 입력 중으로 남는다
    let v = e.open("autosave.html?preview").await;
    e.ctl.activate(&v).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&v, &center_of("i")).await;
    e.type_text(&v, "only previewed").await;
    e.click_at(&v, &center_of("sb")).await;
    ensure(wait_for(5000, || async { e.eval(&v, "document.getElementById('s').textContent").await == json!("previewed") }).await, "the preview request did not finish")?;
    sleep(300).await;
    skipped(&e.freeze_after_hiding(&v).await, Skip::FormInput, "a preview request that carried the typed text")?;
    notes.push("a preview request carrying the text kept");

    // 글을 그대로 실었지만 다른 출처로 보낸 요청은 이 폼의 저장이 아니다
    let x = e.open("autosave.html?crossorigin").await;
    e.ctl.activate(&x).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&x, &center_of("i")).await;
    e.type_text(&x, "sent elsewhere").await;
    e.click_at(&x, &center_of("sb")).await;
    ensure(wait_for(5000, || async { e.eval(&x, "document.getElementById('s').textContent").await == json!("saved") }).await, "the cross-origin post did not finish")?;
    sleep(300).await;
    skipped(&e.freeze_after_hiding(&x).await, Skip::FormInput, "a post of the text to another origin")?;
    notes.push("cross-origin post kept");

    // 입력 중인 칸이 둘인데 요청에는 하나만 실렸다
    let h = e.open("autosave.html?fmt=json&partial").await;
    e.ctl.activate(&h).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&h, &center_of("i")).await;
    e.type_text(&h, "first field").await;
    e.click_at(&h, &center_of("j")).await;
    e.type_text(&h, "second field").await;
    e.click_at(&h, &center_of("sb")).await;
    ensure(wait_for(5000, || async { e.eval(&h, "document.getElementById('s').textContent").await == json!("saved") }).await, "the partial save did not finish")?;
    sleep(300).await;
    skipped(&e.freeze_after_hiding(&h).await, Skip::FormInput, "a save that carried only one of two typed fields")?;
    notes.push("a request missing one typed field kept");

    // 저장하지 않은 글
    let c = e.open("autosave.html?unsaved").await;
    e.ctl.activate(&c).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&c, &center_of("i")).await;
    e.type_text(&c, "never saved").await;
    sleep(300).await;
    skipped(&e.freeze_after_hiding(&c).await, Skip::FormInput, "text that was never saved")?;
    notes.push("unsaved text kept");
    drop(e);

    // 서버가 거절했다 → 입력 중으로 남는다
    let e = Env::new(fx, |_| {}).await;
    let d = e.open("autosave.html?bad").await;
    e.ctl.activate(&d).await.map_err(err)?;
    sleep(400).await;
    e.click_at(&d, &center_of("i")).await;
    e.type_text(&d, "rejected").await;
    e.click_at(&d, &center_of("sb")).await;
    ensure(wait_for(5000, || async { e.eval(&d, "document.getElementById('s').textContent").await == json!("rejected 404") }).await, "the server did not reject the save")?;
    sleep(300).await;
    skipped(&e.freeze_after_hiding(&d).await, Skip::FormInput, "a save the server rejected")?;
    notes.push("rejected save kept");
    Ok(notes.join("; "))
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
        case!(upload_blocks_freezing_until_it_finishes),
        case!(beacons_and_long_polls_do_not_block),
        case!(flowing_streams_block_but_trickles_do_not),
        case!(chrome_downloads_continue_when_the_tab_freezes),
        case!(scroll_restore_yields_to_the_user),
        case!(paused_media_is_kept_unless_its_position_can_be_restored),
        case!(silently_playing_videos_are_never_frozen),
        case!(videos_a_page_pauses_when_hidden_are_not_taken_for_a_paused_playback),
        case!(a_canvas_recording_with_a_detached_preview_is_not_frozen),
        case!(a_released_floor_tab_still_holds_paused_media_it_cannot_restore),
        case!(a_running_audio_context_keeps_blocking_until_suspended_or_closed),
        case!(tabs_with_devtools_open_are_never_frozen),
        case!(devtools_protects_the_tab_it_was_opened_for_not_the_most_recent_one),
        case!(app_windows_are_not_frozen),
        case!(recent_copies_survive_close_and_back),
        case!(closed_agent_tabs_leave_no_recent_copy),
        case!(history_state_survives_a_restart),
        case!(post_results_freeze_and_load_by_get_without_resending),
        case!(a_post_result_with_forward_history_is_not_frozen),
        case!(live_app_exemption_is_per_tab),
        case!(an_archived_form_result_reopens_its_copy_without_resending),
        case!(reviving_a_duplicate_keeps_the_copy_an_archive_entry_holds),
        case!(an_old_archived_form_result_survives_the_handoff_to_its_new_tab),
        case!(transient_skips_are_retried_without_backoff),
        case!(freeze_deadline_starts_after_a_slot_is_free),
        case!(an_ajax_save_clears_the_in_progress_mark_only_when_proven),
        case!(login_popups_keep_their_opener_alive),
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
