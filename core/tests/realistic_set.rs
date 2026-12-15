//! 실제 사용을 흉내 낸 탭 열일곱 개의 메모리 측정. 헤드리스 Chrome for Testing에 창 셋, 탭 열일곱 개를 열어 두고 사용자가 한 일(검색 화면에서 단추 누르기,
//! 구글 스프레드시트 같은 편집기에서 편집하고 저장하기, 도구가 늦게 붙은 새 탭, 안 읽은 수가 바뀌는 메신저, 제목을 한 번 다듬는 조용한 SPA)을 거친 뒤
//! 동결 전과 후의 크롬 프로세스 트리 메모리(`phys_footprint` 합)와 동결된 탭 수를 잰다.
//!
//! 실행: `cargo test --test realistic_set` (약 3분). 동결 판단에 쓰는 탭별 메모리는 페이지가 실제로 잡는 크기(`?mb=`)에 렌더러 바닥 40MB를 더한 값으로
//! 시험이 알려 주고(진짜 탭별 측정은 제품 껍데기가 한다), 보고하는 합계는 크롬 프로세스 트리를 `footprint`로 잰 진짜 값이다.
//! 이 시험은 설정을 JSON으로 바꿔 넣으므로 새 필드가 없는 옛 코드에서도 컴파일되고, 같은 시험으로 고치기 전후를 견줄 수 있다.
mod support;

use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, memory, temp_dir};
use tabripple_core::cdp::Cdp;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::transport::connect_ws;
use tabripple_core::{Controller, FootprintSource, ProcSample, Settings};

#[derive(Default)]
struct FakeMem(std::sync::Mutex<std::collections::HashMap<String, u64>>);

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

async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

struct Rig {
    chrome: Chrome,
    ctl: Controller,
    cdp: Cdp,
    fx: Arc<Fixtures>,
    data: PathBuf,
    mem: Arc<FakeMem>,
}

fn settings(data: &PathBuf, extra: Value) -> Settings {
    let base = Settings { data_dir: data.clone(), auto: false, tick_ms: 500, dwell_revive_ms: 0, ..Settings::default() };
    let mut v = serde_json::to_value(&base).unwrap();
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

impl Rig {
    async fn new(fx: &Arc<Fixtures>, extra: Value) -> Rig {
        let chrome = Chrome::launch(&[]);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        let data = temp_dir("rset");
        let ctl = Controller::start(link, settings(&data, extra), FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let cdp = ctl.cdp().clone();
        let mem = Arc::new(FakeMem::default());
        ctl.set_footprint_source(mem.clone());
        Rig { chrome, ctl, cdp, fx: fx.clone(), data, mem }
    }

    async fn session(&self, id: &str) -> String {
        let r = self.cdp.browser("Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await.unwrap();
        r["sessionId"].as_str().unwrap().to_string()
    }

    async fn eval(&self, id: &str, expr: &str) -> Value {
        let s = self.session(id).await;
        let r = self.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await.unwrap();
        let _ = self.cdp.browser("Target.detachFromTarget", json!({ "sessionId": s })).await;
        r.pointer("/result/value").cloned().unwrap_or(Value::Null)
    }

    async fn ready(&self, id: &str) {
        let end = Instant::now() + Duration::from_secs(25);
        while Instant::now() < end {
            if self.ctl.list_tabs().iter().any(|t| t.id == id && t.attached) && self.eval(id, "document.readyState").await == json!("complete") {
                sleep(300).await;
                return;
            }
            sleep(100).await;
        }
        panic!("tab {id} not ready");
    }

    /// 탭마다 다른 사이트 주소(`s<번호>.localhost`, 크롬은 `*.localhost`를 내 컴퓨터로 푼다). 실제 사용처럼 사이트마다 주소가 달라,
    /// 한 사이트가 라이브 앱으로 알려져도(주소 단위로 기억한다) 다른 탭이 같이 묶이지 않는다.
    fn site(&self, path: &str) -> String {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        format!("http://s{n}.localhost:{}/{path}", self.fx.port)
    }

    /// 새 탭을 연다(`new_window`면 새 창에). 탭마다 동결 판단에 쓰는 메모리 추정치(MB)를 알려 준다.
    async fn open(&self, path: &str, new_window: bool, est_mb: u64) -> String {
        let url = self.site(path);
        let id = if new_window {
            let r = self.cdp.browser("Target.createTarget", json!({ "url": url, "newWindow": true })).await.unwrap();
            r["targetId"].as_str().unwrap().to_string()
        } else {
            self.ctl.open(&url, false).await.unwrap()
        };
        self.ready(&id).await;
        self.mem.0.lock().unwrap().insert(id.clone(), est_mb * 1_048_576);
        id
    }

    async fn mouse(&self, id: &str, x: f64, y: f64) {
        let s = self.session(id).await;
        for (t, extra) in [("mouseMoved", json!({})), ("mousePressed", json!({"button":"left","clickCount":1})), ("mouseReleased", json!({"button":"left","clickCount":1}))] {
            let mut p = json!({ "type": t, "x": x, "y": y });
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            self.cdp.page(&s, "Input.dispatchMouseEvent", p).await.unwrap();
        }
    }

    async fn click_el(&self, id: &str, el: &str) {
        let p = self.eval(id, &format!("(() => {{ const r = document.getElementById('{el}').getBoundingClientRect(); return {{ x: r.left + Math.min(r.width / 2, 40), y: r.top + Math.min(r.height / 2, 40) }}; }})()")).await;
        self.mouse(id, p["x"].as_f64().unwrap(), p["y"].as_f64().unwrap()).await;
    }

    async fn type_text(&self, id: &str, text: &str) {
        let s = self.session(id).await;
        self.cdp.page(&s, "Input.insertText", json!({ "text": text })).await.unwrap();
    }

    async fn enter(&self, id: &str) {
        let s = self.session(id).await;
        for kind in ["rawKeyDown", "keyUp"] {
            self.cdp.page(&s, "Input.dispatchKeyEvent", json!({ "type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 })).await.unwrap();
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.ctl.stop();
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

#[tokio::main]
async fn main() {
    if let Some(p) = std::env::var_os("TR_TRACE") {
        tabripple_core::trace::set_file(std::path::Path::new(&p));
    }
    let fx = Arc::new(Fixtures::start(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")));
    // 편집기 주소는 탭마다 다르므로(`Rig::site`) 번호마다 올려 둔다
    let autosave: Vec<String> = (0..40).map(|n| format!("s{n}.localhost:{}/sheets-like", fx.port)).collect();
    // 쉰 지 20초가 지난 직전 탭(바닥)은 예산 대상이 된다(기본 10분을 줄였다. 옛 코드에는 이 설정이 없고 바닥이 영영 지켜진다)
    let rig = Rig::new(&fx, json!({ "recent_hold_ms": 20_000, "autosave_apps": autosave, "live_recent": 1, "budget_mb": 500 })).await;
    let mut tabs: Vec<(String, String)> = Vec::new();
    let mut add = |what: &str, id: String| tabs.push((what.to_string(), id));

    // 창 1: 가장 오래 쓴 창. 메신저, 편집기 둘, 검색 화면, 도구가 늦게 붙은 새 탭, 조용한 SPA
    let w1_first = rig.open("titled-heavy.html?mb=60", false, 100).await;
    add("chat (unread count)", w1_first.clone());
    let sheet_a = rig.open("sheets-like.html?mb=120", false, 160).await;
    add("spreadsheet, untouched", sheet_a);
    let sheet_b = rig.open("sheets-like.html?mb=120", false, 160).await;
    rig.ctl.activate(&sheet_b).await.unwrap();
    sleep(300).await;
    rig.click_el(&sheet_b, "grid").await;
    rig.type_text(&sheet_b, "42").await;
    rig.enter(&sheet_b).await;
    sleep(900).await;
    add("spreadsheet, edit committed and saved", sheet_b);
    let search = rig.open("slow/prefilled.html?ms=700&q=rain&mb=80", false, 120).await;
    rig.ctl.activate(&search).await.unwrap();
    sleep(300).await;
    rig.click_el(&search, "b").await;
    add("search page (prefilled box, button clicked)", search);
    rig.ctl.inject_prepare_delay(2600);
    let late = rig.ctl.open(&rig.site("late-form.html?mb=80"), false).await.unwrap();
    rig.ctl.inject_prepare_delay(0);
    rig.ready(&late).await;
    rig.mem.0.lock().unwrap().insert(late.clone(), 120 * 1_048_576);
    add("new tab, hooks installed late", late);
    for i in 0..2 {
        let id = rig.open(&format!("spa-title.html?mb=50&n={i}"), false, 90).await;
        add("quiet SPA (title tidied once)", id);
    }
    let w1_active = rig.open("heavy/1", false, 110).await;
    add("window 1 active page", w1_active.clone());

    // 창 2: 한동안 안 쓴 창
    let w2_first = rig.open("heavy/2", true, 110).await;
    add("window 2 page", w2_first);
    for i in 3..6 {
        let id = rig.open(&format!("heavy/{i}"), false, 110).await;
        add("window 2 page", id);
    }
    let sheet_c = rig.open("sheets-like.html?mb=120&c=1", false, 160).await;
    add("spreadsheet, window 2", sheet_c);
    let w2_active = rig.open("heavy/6", false, 110).await;
    add("window 2 active page", w2_active);

    // 창 3
    let w3_first = rig.open("slow/prefilled.html?ms=700&q=snow&mb=80", true, 120).await;
    add("search page (window 3)", w3_first);
    rig.ctl.inject_prepare_delay(2600);
    let late2 = rig.ctl.open(&rig.site("late-form.html?mb=80&b=1"), false).await.unwrap();
    rig.ctl.inject_prepare_delay(0);
    rig.ready(&late2).await;
    rig.mem.0.lock().unwrap().insert(late2.clone(), 120 * 1_048_576);
    add("new tab, hooks installed late (window 3)", late2);
    let w3_active = rig.open("heavy/7", false, 110).await;
    add("window 3 active page", w3_active);

    let n = tabs.len();
    sleep(3000).await;
    let before = memory(rig.chrome.pid);
    println!("{n} tabs open in 3 windows; before any freezing: {} MB ({} processes, {} renderers)", before.mb, before.procs, before.renderers);

    // 메신저는 숨겨진 채 제목이 바뀐 지 30초가 지나야 라이브 앱으로 알려진다. 실제 사용에서는 동결이 시작되기 한참 전에 알려져 있으므로 기다린다
    let chat_host = "s0.localhost".to_string();
    for _ in 0..50 {
        if rig.ctl.live_apps().iter().any(|(h, _)| *h == chat_host) {
            break;
        }
        sleep(1000).await;
    }
    println!("chat recognized as a live app before freezing starts: {}", rig.ctl.live_apps().iter().any(|(h, _)| *h == chat_host));

    // 동결을 켠다. 쉰 지 10초, 예산 초과가 5초 이어진 뒤부터 동결이 시작된다. 창 안의 조용한 SPA의 제목은 40초에 한 번 바뀐다.
    let mut s = rig.ctl.settings();
    s.auto = true;
    rig.ctl.set_settings(s);
    let t0 = Instant::now();
    let mut last = (0usize, Instant::now());
    loop {
        sleep(2000).await;
        let frozen = rig.ctl.list_tabs().iter().filter(|t| t.frozen).count();
        if frozen != last.0 {
            last = (frozen, Instant::now());
        }
        // 마지막 동결이 끝나고 25초가 지나고, 제목을 다듬는 SPA가 신호를 낼 시간(70초)이 지났으면 끝낸다
        if t0.elapsed() > Duration::from_secs(70) && last.1.elapsed() > Duration::from_secs(25) {
            break;
        }
        if t0.elapsed() > Duration::from_secs(150) {
            break;
        }
    }
    let after = memory(rig.chrome.pid);
    let list = rig.ctl.list_tabs();
    println!("| tab | state | why live |\n|---|---|---|");
    for (what, id) in &tabs {
        let t = list.iter().find(|t| &t.id == id);
        let state = match t {
            Some(t) if t.frozen => "frozen".to_string(),
            Some(t) if t.active => "live (visible)".to_string(),
            Some(_) => "live".to_string(),
            None => "gone".to_string(),
        };
        let why = if state == "live" { rig.ctl.skip_reason(id).map(|s| format!("{s:?}")).unwrap_or_else(|| "no reason".into()) } else { String::new() };
        println!("| {what} | {state} | {why} |");
    }
    let frozen = list.iter().filter(|t| t.frozen).count();
    println!(
        "RESULT tabs={n} frozen={frozen} memory_before_mb={} memory_after_mb={} renderers_before={} renderers_after={} budget_status={:?}",
        before.mb, after.mb, before.renderers, after.renderers, rig.ctl.memory()
    );
}
