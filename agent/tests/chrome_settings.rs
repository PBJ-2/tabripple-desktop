//! 크롬 설정 화면(`chrome://settings`) 안의 탭리플 칸 시험: 헤드리스 Chrome for Testing + 코어 컨트롤러(앱처럼 `Settings::page_scripts`·`page_bindings`로 심는다)
//! + 진짜 설정 응답기(`SettingsSite`)와 받는 쪽(`chrome_settings::serve`). 창을 띄우지 않는다. 실행: `cargo test --test chrome_settings`.
//!
//! 보는 것: 성능 화면의 안내 줄들(감춘 크롬 스위치·예외 목록), 왼쪽 메뉴를 누르면 그 자리에 탭리플 칸이 보이고 메뉴가 선택되는가(새 탭 없음), 보이는 값이 앱의 값과 같은가,
//! 진짜 누르기·입력으로 바꾼 값이 앱에 저장되고 새로 고침 뒤에도 그대로인가, 웹 페이지·다른 세계·iframe·사용자 활성화 없는 호출은 거절되는가, 크롬 설정 검색이
//! 탭리플 줄을 찾는가, 좁은 창의 서랍 메뉴, 뒤로/앞으로 가기, 지우기 확인 창, 크롬 색 변수, 크롬 화면 스크립트의 오류 없음.
#[path = "../../core/tests/support.rs"]
mod support;

use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, temp_dir};
use tabripple_agent::Agent;
use tabripple_agent::chrome_settings::{self, BINDING, CARD_ID, KEEP_ID, MENU_ID, SECTION_ID};
use tabripple_agent::settings_page::{Request as SettingsRequest, SettingsSite};
use tabripple_agent::settings_strings as t;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::transport::connect_ws;
use tabripple_core::{Controller, Settings};

/// 설정 화면의 상태를 한 번에 읽는다(페이지 세계에서 섀도 DOM을 따라간다).
const PROBE: &str = r#"(() => {
  const M = '__MENU__', K = '__CARD__', P = '__KEEP__', S = '__SECTION__';
  const ui = document.querySelector('settings-ui');
  const r = ui && ui.shadowRoot;
  if (!r) return { ready: false, href: location.href };
  const rect = (e) => { const b = e.getBoundingClientRect(); return { x: b.x + b.width / 2, y: b.y + b.height / 2, h: b.height, w: b.width }; };
  const vis = (e) => !!e && e.getBoundingClientRect().height > 0 && getComputedStyle(e).display !== 'none';
  const hits = (n) => { let c = 0; const walk = (x) => { if (x.classList && x.classList.contains('search-highlight-hit')) c++; for (const k of x.children || []) walk(k); if (x.shadowRoot) walk(x.shadowRoot); }; walk(n); return c; };
  const menus = [...r.querySelectorAll('settings-menu')].map((m) => {
    const s = m.shadowRoot;
    const a = s && s.getElementById(M);
    return {
      id: m.id,
      count: s ? s.querySelectorAll('#' + M).length : 0,
      href: a ? a.getAttribute('href') : null,
      target: a ? a.target : null,
      label: a ? a.textContent.trim() : null,
      prev: a && a.parentNode.previousElementSibling ? a.parentNode.previousElementSibling.id : null,
      selected: a ? a.hasAttribute('selected') && a.getAttribute('aria-current') === 'page' : null,
      chromeSelected: s ? [...s.querySelectorAll('#menu > a[selected]')].map((x) => x.id) : [],
      color: a ? getComputedStyle(a).color : null,
      bg: a ? getComputedStyle(a).backgroundColor : null,
      rect: a ? rect(a) : null,
    };
  });
  const main = r.querySelector('settings-main');
  const mr = main && main.shadowRoot;
  const sec = mr && mr.getElementById(S);
  const fields = {};
  const buttons = [];
  const cards = [];
  if (sec) {
    for (const e of sec.querySelectorAll('[data-tr-key]')) {
      const inner = e.shadowRoot && e.shadowRoot.querySelector('textarea, input');
      fields[e.dataset.trKey] = {
        tag: e.localName,
        on: e.localName === 'settings-toggle-button' ? e.hasAttribute('checked') : null,
        value: e.localName === 'select' ? e.value : inner ? inner.value : null,
        rect: rect(inner || e),
      };
    }
    for (const b of sec.querySelectorAll('cr-button')) buttons.push({ text: b.textContent.trim(), card: b.closest('settings-section').id, row: b.parentNode.textContent.trim().slice(0, 80), rect: rect(b), disabled: b.hasAttribute('disabled') });
    for (const c of sec.querySelectorAll('settings-section')) {
      const title = c.shadowRoot && c.shadowRoot.getElementById('title');
      const flash = c.querySelector('.tr-flash');
      cards.push({ id: c.id, title: c.getAttribute('page-title'), visible: vis(c), hits: hits(c), flash: flash ? flash.textContent : null, top: c.getBoundingClientRect().top, inert: c.hasAttribute('inert'),
        titleColor: title ? getComputedStyle(title).color : null, cardBg: c.shadowRoot && c.shadowRoot.getElementById('card') ? getComputedStyle(c.shadowRoot.getElementById('card')).backgroundColor : null });
    }
  }
  const label = sec && sec.querySelector('.tr-label');
  const sub = sec && sec.querySelector('.tr-sub');
  const tb = sec && sec.querySelector('settings-toggle-button');
  const perfIdx = mr && mr.querySelector('settings-performance-page-index');
  const pr = perfIdx && perfIdx.shadowRoot;
  const memRoot = pr && pr.querySelector('settings-memory-page') && pr.querySelector('settings-memory-page').shadowRoot;
  const perfRoot = pr && pr.querySelector('settings-performance-page') && pr.querySelector('settings-performance-page').shadowRoot;
  const card = memRoot && memRoot.getElementById(K);
  const keep = perfRoot && perfRoot.getElementById(P);
  const toggle = memRoot && memRoot.getElementById('toggleButton');
  const exceptions = perfRoot && perfRoot.querySelector('tab-discard-exception-list');
  const dialog = mr && mr.querySelector('#tabrippleWipeDialog');
  const nd = dialog && dialog.shadowRoot && dialog.shadowRoot.querySelector('dialog');
  const noResults = mr && mr.getElementById('noSearchResults');
  return {
    ready: true,
    path: location.pathname,
    search: location.search,
    narrow: !!(r.getElementById('left') && r.getElementById('left').hidden),
    drawerOpen: !!(r.getElementById('drawer') && r.getElementById('drawer').shadowRoot && r.getElementById('drawer').shadowRoot.querySelector('dialog') && r.getElementById('drawer').shadowRoot.querySelector('dialog').open),
    menus,
    section: !!sec && vis(sec),
    sectionCount: mr ? mr.querySelectorAll('#' + S).length : 0,
    switcherHidden: !!(mr && mr.getElementById('switcher') && getComputedStyle(mr.getElementById('switcher')).display === 'none'),
    noResults: !!noResults && vis(noResults),
    cards,
    fields,
    buttons,
    colors: label && tb && tb.shadowRoot && tb.shadowRoot.querySelector('.label') ? { label: getComputedStyle(label).color, chromeLabel: getComputedStyle(tb.shadowRoot.querySelector('.label')).color, sub: getComputedStyle(sub).color, chromeSub: getComputedStyle(tb.shadowRoot.querySelector('#sub-label')).color } : null,
    memory: !!toggle,
    toggleHidden: toggle ? getComputedStyle(toggle).display === 'none' && toggle.hasAttribute('no-search') : null,
    card: card ? { count: memRoot.querySelectorAll('#' + K).length, href: card.getAttribute('href'), target: card.target, next: card.nextElementSibling ? card.nextElementSibling.id : null, text: card.textContent, hit: !!card.querySelector('.search-highlight-hit'), rect: rect(card) } : null,
    keep: keep ? { count: perfRoot.querySelectorAll('#' + P).length, href: keep.getAttribute('href'), next: keep.nextElementSibling ? keep.nextElementSibling.localName : null, text: keep.textContent, rect: rect(keep) } : null,
    exceptionsHidden: exceptions ? getComputedStyle(exceptions).display === 'none' && exceptions.hasAttribute('no-search') : null,
    dialog: nd ? { open: nd.open, buttons: [...dialog.querySelectorAll('cr-button')].map((b) => ({ text: b.textContent.trim(), rect: rect(b) })) } : null,
    errors: window.__trErrors || null,
  };
})()"#;

/// 페이지 세계의 오류(크롬 설정 화면의 스크립트가 던진 것)를 모은다. 문서마다 다시 건다.
const CATCH_ERRORS: &str = "(() => { if (!window.__trErrors) { window.__trErrors = []; addEventListener('error', (e) => window.__trErrors.push(String(e.message))); addEventListener('unhandledrejection', (e) => window.__trErrors.push('rejection: ' + String(e.reason))); } return true; })()";

struct T {
    _chrome: Chrome,
    ctl: Controller,
    tab: String,
}

impl T {
    fn session(&self) -> String {
        self.ctl.session_of(&self.tab).expect("session")
    }

    async fn eval_on(&self, session: &str, expr: &str, ctx: Option<i64>) -> Value {
        let mut p = json!({ "expression": expr, "returnByValue": true, "awaitPromise": true });
        if let Some(c) = ctx {
            p["contextId"] = json!(c);
        }
        let r = self.ctl.cdp().page(session, "Runtime.evaluate", p).await;
        r.ok().and_then(|v| v.pointer("/result/value").cloned()).unwrap_or(Value::Null)
    }

    async fn eval(&self, expr: &str) -> Value {
        self.eval_on(&self.session(), expr, None).await
    }

    /// 탭리플 격리 세계(`js::WORLD`, 이 칸의 스크립트가 도는 곳)의 문맥 id.
    async fn world(&self, session: &str, frame: &str, name: &str) -> i64 {
        let w = self.ctl.cdp().page(session, "Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": name })).await.expect("world");
        w["executionContextId"].as_i64().unwrap()
    }

    async fn iso(&self, expr: &str) -> Value {
        let ctx = self.world(&self.session(), &self.tab, tabripple_core::js::WORLD).await;
        self.eval_on(&self.session(), expr, Some(ctx)).await
    }

    async fn probe(&self) -> Value {
        self.eval(&PROBE.replace("__MENU__", MENU_ID).replace("__CARD__", CARD_ID).replace("__KEEP__", KEEP_ID).replace("__SECTION__", SECTION_ID)).await
    }

    /// `ok`가 참이 될 때까지 다시 읽는다(10초). 마지막으로 읽은 값을 돌려준다.
    async fn until(&self, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let v = self.probe().await;
            if ok(&v) {
                return v;
            }
            assert!(Instant::now() < end, "{what}: {v:#}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn cmd(&self, method: &str, params: Value) -> Value {
        self.ctl.cdp().page(&self.session(), method, params).await.unwrap_or_else(|e| panic!("{method}: {e}"))
    }

    /// 진짜(신뢰된) 마우스 클릭.
    async fn click(&self, x: f64, y: f64) {
        for kind in ["mousePressed", "mouseReleased"] {
            self.cmd("Input.dispatchMouseEvent", json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 })).await;
        }
    }

    async fn click_at(&self, rect: &Value) {
        self.click(rect["x"].as_f64().unwrap(), rect["y"].as_f64().unwrap()).await;
    }

    /// 탭리플 칸 안의 요소(`data-tr-key`)를 화면 가운데로 옮긴 뒤 위치를 읽는다.
    async fn scroll_to_field(&self, key: &str) -> Value {
        let k = serde_json::to_string(key).unwrap();
        self.eval(&format!("(() => {{ const s = document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}'); s.querySelector('[data-tr-key=' + JSON.stringify({k}) + ']').scrollIntoView({{ block: 'center' }}); return true; }})()")).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        self.probe().await["fields"][key].clone()
    }

    /// 탭리플 칸의 단추(글이 `text`이고 그 줄 글에 `row`가 든 것)를 화면 가운데로 옮겨 누른다.
    async fn press(&self, text: &str, row: &str) {
        let (t, r) = (serde_json::to_string(text).unwrap(), serde_json::to_string(row).unwrap());
        let found = self.eval(&format!("(() => {{ const s = document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}'); const b = [...s.querySelectorAll('cr-button')].find((b) => b.textContent.trim() === {t} && b.parentNode.textContent.includes({r})); if (!b) return false; b.scrollIntoView({{ block: 'center' }}); return true; }})()")).await;
        assert_eq!(found, true, "no button {text:?} in a row with {row:?}");
        tokio::time::sleep(Duration::from_millis(150)).await;
        let v = self.probe().await;
        let b = v["buttons"].as_array().unwrap().iter().find(|b| b["text"] == text && b["row"].as_str().unwrap_or("").contains(row)).cloned().unwrap();
        self.click_at(&b["rect"]).await;
    }

    async fn key(&self, key: &str, code: &str, vk: i64, text: &str) {
        for kind in ["keyDown", "keyUp"] {
            let mut p = json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk });
            if kind == "keyDown" && !text.is_empty() {
                p["text"] = json!(text);
            }
            self.cmd("Input.dispatchKeyEvent", p).await;
        }
    }

    /// 개발용: `SHOTDIR`이 있으면 지금 화면을 그 폴더에 PNG로 남긴다(헤드리스 크롬의 `Page.captureScreenshot`, 화면 녹화가 아니다).
    async fn shot(&self, name: &str) {
        let Ok(dir) = std::env::var("SHOTDIR") else { return };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let shot = self.cmd("Page.captureScreenshot", json!({ "format": "png" })).await;
        use base64::Engine;
        std::fs::write(format!("{dir}/{name}.png"), base64::engine::general_purpose::STANDARD.decode(shot["data"].as_str().unwrap()).unwrap()).unwrap();
    }

    async fn page_count(&self) -> usize {
        let r = self.ctl.cdp().browser("Target.getTargets", json!({})).await.expect("targets");
        r["targetInfos"].as_array().unwrap().iter().filter(|t| t["type"] == "page").count()
    }

    async fn navigate(&self, url: &str) {
        self.cmd("Page.navigate", json!({ "url": url })).await;
        let end = Instant::now() + Duration::from_secs(10);
        while self.eval("document.readyState").await != "complete" || self.eval("location.href").await.as_str().is_none_or(|h| !h.starts_with(url.split('?').next().unwrap())) {
            assert!(Instant::now() < end, "{url} did not load");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.eval(CATCH_ERRORS).await;
    }
}

fn one_entry_each(v: &Value) -> bool {
    v["ready"] == true && v["menus"].as_array().is_some_and(|m| !m.is_empty() && m.iter().all(|x| x["count"] == 1))
}

fn perf_ready(v: &Value) -> bool {
    one_entry_each(v) && v["card"]["count"] == 1 && v["toggleHidden"] == true && v["keep"]["count"] == 1 && v["exceptionsHidden"] == true
}

fn shown(v: &Value) -> bool {
    one_entry_each(v) && v["section"] == true && v["sectionCount"] == 1 && v["switcherHidden"] == true && v["cards"].as_array().is_some_and(|c| c.len() == chrome_settings::CARD_IDS.len() && c.iter().all(|c| c["visible"] == true))
}

fn field<'a>(v: &'a Value, key: &str) -> &'a Value {
    &v["fields"][key]
}

fn card<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["cards"].as_array().unwrap().iter().find(|c| c["id"] == format!("tabripple-{id}")).unwrap_or(&Value::Null)
}

const SB: &str = "tabripple://settings/";

/// 헤드리스 크롬에 `url`(크롬 설정 화면)을 먼저 열어 다 불러온 뒤 컨트롤러·에이전트·설정 응답기·받는 쪽을 붙인다(앱과 같은 순서의 심기).
async fn start(args: &[&str], url: &str) -> (T, Arc<Agent>, Arc<SettingsSite>, PathBuf) {
    // 헤드리스 크롬은 명령줄 주소를 하나만 받으므로 다른 연결로 탭을 먼저 열어 다 불러온 뒤 컨트롤러를 붙인다
    let chrome = Chrome::launch(args);
    let setup = tabripple_core::cdp::Cdp::start(connect_ws(&chrome.ws_url).await.expect("ws"));
    // 새 대상의 창은 따로 크기를 주지 않으면 800×600이라 왼쪽 메뉴 아래쪽이 화면 밖에 있다(진짜 클릭이 닿지 않는다)
    let created = setup.browser("Target.createTarget", json!({ "url": url, "newWindow": true, "width": 1280, "height": 900 })).await.expect("open settings");
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let r = setup.browser("Target.getTargetInfo", json!({ "targetId": created["targetId"] })).await.expect("target info");
        if r["targetInfo"]["title"].as_str().is_some_and(|t| !t.is_empty() && !t.starts_with("chrome://")) {
            break;
        }
        assert!(Instant::now() < end, "the settings page did not load: {r}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let link = connect_ws(&chrome.ws_url).await.expect("ws");
    let data = temp_dir("chrome-settings");
    let s = Settings { data_dir: data.clone(), auto: false, page_scripts: vec![chrome_settings::script()], page_bindings: vec![BINDING.to_string()], ..Settings::default() };
    let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("controller");
    let dir = data.join("agent");
    std::fs::create_dir_all(&dir).unwrap();
    let agent = Agent::new(ctl.clone(), &dir);
    agent.set_sealer(Arc::new(tabripple_core::seal::Sealer::open(Arc::new(tabripple_core::seal::MemLedger::default()), false)));
    let site = SettingsSite::new(SB, agent.clone());
    chrome_settings::serve(ctl.clone(), site.clone());
    let end = Instant::now() + Duration::from_secs(10);
    let tab = loop {
        if let Some(t) = ctl.list_tabs().into_iter().find(|t| t.attached && t.url.starts_with("chrome://settings")) {
            break t.id;
        }
        assert!(Instant::now() < end, "the settings tab did not attach: {:?}", ctl.list_tabs());
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let t = T { _chrome: chrome, ctl: ctl.clone(), tab };
    // 보이는 탭으로 둔다(숨은 탭은 서랍의 애니메이션이 돌지 않는다)
    t.cmd("Page.bringToFront", json!({})).await;
    t.eval(CATCH_ERRORS).await;
    (t, agent, site, data)
}

/// 탭리플 칸의 켜고 끄기(`data-tr-key`)를 페이지 세계에서 누르는 식. CDP `userGesture`와 함께 돌리면 에이전트의 `page.eval`과 같은 활성화가 생긴다.
fn click_toggle_expr(key: &str) -> String {
    format!("(() => {{ const s = document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}'); s.querySelector('settings-toggle-button[data-tr-key=\"{key}\"]').click(); return navigator.userActivation.isActive; }})()")
}

/// 에이전트의 동작이 만든 사용자 활성화는 사용자의 것으로 치지 않는다(중대 1).
/// - 잠금을 기다리던 동작: 사용자가 그 사이 탭을 크롬 설정 화면으로 옮기면 동작은 보내기 직전에 다시 보고 거절한다(아무것도 돌지 않는다).
/// - 에이전트가 그 탭에서 동작하는 중이거나 방금 끝냈으면(`Controller::agent_acting`), 사용자 활성화를 남기는 평가(`page.eval`과 같은 `userGesture`)로 칸을 눌러도
///   받는 쪽이 거절한다. 장부에 없는 활성화(이 시험에서는 사용자의 누르기)는 받는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_operations_never_count_as_the_users_gesture() {
    let fx = Fixtures::start(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"));
    let (t, agent, _site, data) = start(&["--lang=ko"], &chrome_settings::section_url(None)).await;
    let ctl = t.ctl.clone();
    t.until("the section", shown).await;

    // 1. 잠금을 기다리던 eval: 앞의 기다리기가 잠금을 쥔 동안 사용자가 같은 탭을 크롬 설정 화면으로 옮긴다
    let web = ctl.open(&fx.url("page2.html"), false).await.expect("open a web page");
    let end = Instant::now() + Duration::from_secs(10);
    let web_sess = loop {
        if let Ok(s) = ctl.session_of(&web) {
            if t.eval_on(&s, "document.readyState", None).await == "complete" {
                break s;
            }
        }
        assert!(Instant::now() < end, "the web page did not attach");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // 앞의 기다리기는 읽기만 하므로 장부에 적히지 않고, 탭이 설정 화면으로 옮겨 가는 순간 그만둔다(20초를 다 기다리지 않는다)
    let waiting = {
        let agent = agent.clone();
        let web = web.clone();
        tokio::spawn(async move { agent.call("page.wait", json!({ "tab": web, "for": "text", "value": "never on this page", "timeout_ms": 20000 })).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!ctl.agent_acted_within(&web, chrome_settings::AGENT_GRACE), "a read-only wait is not in the ledger");
    let queued = {
        let agent = agent.clone();
        let web = web.clone();
        tokio::spawn(async move { agent.call("page.eval", json!({ "tab": web, "expression": "window.__agentRan = location.href" })).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let moved = Instant::now();
    ctl.cdp().page(&web_sess, "Page.navigate", json!({ "url": chrome_settings::section_url(None) })).await.expect("the user opens chrome settings in that tab");
    let w = waiting.await.unwrap();
    assert!(w.is_err() && moved.elapsed() < Duration::from_secs(5), "the wait stopped when the tab moved to the settings page: {w:?} after {:?}", moved.elapsed());
    let r = queued.await.unwrap();
    assert!(r.is_err(), "the queued eval ran on the settings page: {r:?}");
    let sess = ctl.session_of(&web).expect("session");
    assert_eq!(t.eval_on(&sess, "location.origin", None).await, "chrome://settings");
    assert_eq!(t.eval_on(&sess, "typeof window.__agentRan", None).await, "undefined", "nothing of the queued eval ran");
    assert!(!ctl.agent_acted_within(&web, chrome_settings::AGENT_GRACE), "an eval refused before it ran is not in the ledger");
    // 그래서 사용자가 그 탭에서 곧바로 누른 변경은 받는다
    let before = ctl.prefs().deep_sleep;
    let end = Instant::now() + Duration::from_secs(10);
    let rect = loop {
        let r = t.eval_on(&sess, &format!("(() => {{ const s = document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}'); const e = s && s.querySelector('settings-toggle-button[data-tr-key=\"memory:deep\"]'); if (!e) return null; e.scrollIntoView({{ block: 'center' }}); const b = e.getBoundingClientRect(); return {{ x: b.x + b.width / 2, y: b.y + b.height / 2 }}; }})()"), None).await;
        if r.is_object() {
            break r;
        }
        assert!(Instant::now() < end, "the section did not show in that tab");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    for kind in ["mousePressed", "mouseReleased"] {
        ctl.cdp().page(&sess, "Input.dispatchMouseEvent", json!({ "type": kind, "x": rect["x"], "y": rect["y"], "button": "left", "clickCount": 1 })).await.unwrap();
    }
    let end = Instant::now() + Duration::from_secs(5);
    while ctl.prefs().deep_sleep == before {
        assert!(Instant::now() < end, "the user's click right after the stopped wait was refused");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = ctl.cdp().browser("Target.closeTarget", json!({ "targetId": web })).await;

    // 2. 에이전트가 이 탭에서 동작하는 중: `userGesture` 평가로 켜고 끄기를 눌러도 거절된다
    let before = ctl.prefs().deep_sleep;
    let acting = ctl.agent_acting(&t.tab);
    let r = t.cmd("Runtime.evaluate", json!({ "expression": click_toggle_expr("memory:deep"), "userGesture": true, "returnByValue": true })).await;
    assert_eq!(r["result"]["value"], true, "the evaluation left a user activation: {r}");
    t.until("refused while an agent acts on the tab", |v| card(v, "memory")["flash"] == t::BAD_REQUEST && field(v, "memory:deep")["on"] == before).await;
    assert_eq!(ctl.prefs().deep_sleep, before);

    // 3. 동작이 끝난 직전(`AGENT_GRACE` 안): 그 동작이 남긴 활성화가 아직 살아 있을 수 있으므로 여전히 거절한다
    drop(acting);
    let r = t.cmd("Runtime.evaluate", json!({ "expression": click_toggle_expr("memory:deep"), "userGesture": true, "returnByValue": true })).await;
    assert_eq!(r["result"]["value"], true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let v = t.probe().await;
    assert_eq!(field(&v, "memory:deep")["on"], before, "{v:#}");
    assert_eq!(ctl.prefs().deep_sleep, before, "refused right after an agent action");

    // 4. 장부가 비고 시간이 지나면 같은 활성화(이 시험에서는 사용자의 것)는 받는다: 위의 거절이 장부 때문이었다
    tokio::time::sleep(chrome_settings::AGENT_GRACE).await;
    let r = t.cmd("Runtime.evaluate", json!({ "expression": click_toggle_expr("memory:deep"), "userGesture": true, "returnByValue": true })).await;
    assert_eq!(r["result"]["value"], true);
    t.until("accepted once no agent acted on the tab", |v| card(v, "memory")["flash"] == t::MEMORY_SAVED && field(v, "memory:deep")["on"] == !before).await;
    assert_eq!(ctl.prefs().deep_sleep, !before);
    let _ = std::fs::remove_dir_all(&data);
}

/// 크롬의 "항상 활성 상태로 유지할 사이트" 목록은 비어 있을 때만 감춘다(중간 6): 옮기지 못하고 남은 규칙(탭리플 목록이 찼다, 사이트로 읽을 수 없다)이나
/// 관리자 정책의 항목이 있으면 목록이 그대로 보이고, 그 앞의 "재우지 않을 사이트" 줄도 그대로 있다. 항목이 다 빠지면 다시 감춘다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chromes_keep_active_list_is_hidden_only_while_it_is_empty() {
    let (t, _agent, _site, data) = start(&["--lang=ko"], "chrome://settings/performance").await;
    t.until("the empty list is hidden behind the TabRipple line", perf_ready).await;
    let set = |rules: Value| format!("(async () => {{ await chrome.settingsPrivate.setPref('{}', {rules}, ''); return true; }})()", chrome_settings::KEEP_ACTIVE_PREF);
    // 남은 규칙 둘(옮기지 못한 `*` 같은 것): 크롬의 목록이 보인다
    assert_eq!(t.eval(&set(json!({ "*": "13380000000000000", "[*.]left.test": "13380000000000000" }))).await, true);
    let v = t.until("a list with entries stays visible", |v| v["exceptionsHidden"] == false && v["keep"]["count"] == 1).await;
    assert_eq!(v["keep"]["next"], "tab-discard-exception-list", "the TabRipple line stays right before Chrome's list: {v:#}");
    let entries = t.eval("document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.querySelector('settings-performance-page-index').shadowRoot.querySelector('settings-performance-page').shadowRoot.querySelector('tab-discard-exception-list').shadowRoot.querySelectorAll('tab-discard-exception-entry').length").await;
    assert_eq!(entries, 2, "Chrome draws both remaining rules");
    // 다 빠지면 다시 감춘다
    assert_eq!(t.eval(&set(json!({}))).await, true);
    t.until("an emptied list is hidden again", |v| v["exceptionsHidden"] == true && v["keep"]["count"] == 1).await;
    let _ = std::fs::remove_dir_all(&data);
}

/// 켜고 끄기 하나를 바꾸면 그 칸만 저장된다(중간 4): 이 창이 열린 뒤 다른 창에서 바꾼 같은 칸의 다른 값(AI의 eval, 메모리의 한도)은
/// 이 창이 들고 있던 낡은 값으로 되돌아가지 않는다. 저장한 뒤 이 창도 새 값을 보인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_saves_only_that_field_not_stale_values_from_this_window() {
    let (t, agent, site, data) = start(&["--lang=ko"], &chrome_settings::section_url(None)).await;
    let ctl = t.ctl.clone();
    let v = t.until("the section", shown).await;
    assert_eq!(field(&v, "ai:allow_eval")["on"], true);
    assert_eq!(field(&v, "memory:budget")["value"], "500");
    // 다른 창(크롬 설정 화면의 다른 탭)에서 바꾼다: 이 창은 아직 옛 값을 보인다
    let other = site.chrome_act("ai", vec![], Some(vec!["allow_eval".into()]));
    assert_eq!(other["flash"]["text"], t::AI_SAVED, "{other}");
    let other = site.chrome_act("memory", vec![("budget".into(), "1200".into())], Some(vec!["budget".into()]));
    assert_eq!(other["flash"]["text"], t::MEMORY_SAVED, "{other}");
    assert!(!agent.settings().allow_eval && ctl.prefs().budget_mb == 1200);
    assert_eq!(field(&t.probe().await, "ai:allow_eval")["on"], true, "this window still shows the old value");

    // 이 창에서 같은 칸의 다른 켜고 끄기를 진짜로 누른다
    let hide_before = agent.settings().hide_user_tab_values;
    let f = t.scroll_to_field("ai:hide_user_tab_values").await;
    t.click_at(&f["rect"]).await;
    let v = t.until("the switch was saved", |v| card(v, "ai")["flash"] == t::AI_SAVED && field(v, "ai:hide_user_tab_values")["on"] == !hide_before).await;
    assert_eq!(agent.settings().hide_user_tab_values, !hide_before);
    assert!(!agent.settings().allow_eval, "the other window's change was not reverted by this window's stale value");
    assert_eq!(field(&v, "ai:allow_eval")["on"], false, "this window now shows the stored value");
    let deep_before = ctl.prefs().deep_sleep;
    let f = t.scroll_to_field("memory:deep").await;
    t.click_at(&f["rect"]).await;
    let v = t.until("the memory switch was saved", |v| card(v, "memory")["flash"] == t::MEMORY_SAVED && field(v, "memory:deep")["on"] == !deep_before).await;
    assert_eq!(ctl.prefs().budget_mb, 1200, "the other window's budget stays");
    assert_eq!(field(&v, "memory:budget")["value"], "1200");
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_freeze_minutes_apply_on_save_and_reappear_as_the_current_value() {
    let (t, _, _, data) = start(&["--lang=ko"], &chrome_settings::section_url(Some("memory"))).await;
    t.until("the section", shown).await;
    let select = format!("document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}').querySelector('select[data-tr-name=freeze_after]')");
    t.iso(&format!("{{ const s = {select}; s.value = 'custom'; s.dispatchEvent(new Event('change')); }}")).await;
    let f = t.scroll_to_field("memory:freeze_after_custom").await;
    t.click_at(&f["rect"]).await;
    t.cmd("Input.insertText", json!({ "text": "7" })).await;
    assert_eq!(t.ctl.prefs().freeze_after_min, 10);
    t.press(t::SAVE, "").await;
    t.until("saved custom minutes", |v| field(v, "memory:freeze_after")["value"] == "7").await;
    assert_eq!(t.ctl.settings().freeze_after_ms, 420_000);
    assert_eq!(tabripple_core::settings::UserPrefs::load(&t.ctl.vault(), &data).unwrap().freeze_after_min, 7);
    assert_eq!(t.eval(&format!("{select}.selectedOptions[0].textContent")).await, t::freeze_after_current(7));
    let _ = std::fs::remove_dir_all(data);
}

/// 지우기 결과는 한 번 읽었다고 사라지지 않는다(중간 5): 다른 탭이나 바로 뒤의 다시 읽기가 먼저 읽어도 지우기를 시작한 탭(과 다시 그린 칸)에 보인다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_wipe_result_stays_visible_after_other_views_read_it() {
    let (t, _agent, site, data) = start(&["--lang=ko"], &chrome_settings::section_url(None)).await;
    t.until("the section", shown).await;
    let started = site.chrome_act("wipe", vec![("confirm".into(), "yes".into())], None);
    assert_eq!(started["flash"], Value::Null, "{started}");
    let done = |v: &Value| v["cards"].as_array().into_iter().flatten().any(|c| c["id"] == "wipe" && c["rows"].as_array().into_iter().flatten().any(|r| r["kind"] == "done"));
    let end = Instant::now() + Duration::from_secs(20);
    while !done(&site.chrome_view()) {
        assert!(Instant::now() < end, "the wipe did not finish");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // 다른 탭들이 결과를 여러 번 읽는다
    for _ in 0..3 {
        assert!(done(&site.chrome_view()), "the result is still there for every view");
    }
    // 이 탭은 다시 읽으면(돌아와 보거나 새로 고침) 결과를 그대로 보인다
    t.cmd("Page.reload", json!({})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    t.until("the result in the reloaded section", |v| shown(v)).await;
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let text = t.eval(&format!("document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}').querySelector('#tabripple-wipe').textContent")).await;
        if text.as_str().is_some_and(|s| s.contains(t::WIPE_DONE) && s.contains(&t::wipe_copies(0))) {
            break;
        }
        assert!(Instant::now() < end, "the wipe result is shown after other views read it: {text}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = std::fs::remove_dir_all(&data);
}

/// 칸 하나를 저장하는 동안에는 모든 칸이 흐리게 막힌다(낮음 9): 다른 칸을 눌러도 바뀐 것처럼 보였다가 소리 없이 되돌아가지 않는다. 저장이 끝나면 다시 쓸 수 있다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn while_one_card_saves_every_card_is_visibly_disabled() {
    let (t, agent, _site, data) = start(&["--lang=ko"], &chrome_settings::section_url(None)).await;
    let ctl = t.ctl.clone();
    t.until("the section", shown).await;
    // 저장이 오래 걸리는 것을 흉내 낸다: 칸의 바꾸는 요청만 2.5초 늦게 앱에 보낸다(사용자 활성화는 5초 동안 남는다)
    let slow = format!("(() => {{ const orig = globalThis.{BINDING}; globalThis.{BINDING} = (p) => {{ if (JSON.parse(p).op === 'act') setTimeout(() => orig(p), 2500); else orig(p); }}; return true; }})()");
    assert_eq!(t.iso(&slow).await, true);
    let deep_before = ctl.prefs().deep_sleep;
    let hide_before = agent.settings().hide_user_tab_values;
    let f = t.scroll_to_field("memory:deep").await;
    t.click_at(&f["rect"]).await;
    let v = t.until("every card is disabled while one saves", |v| v["cards"].as_array().is_some_and(|c| c.len() == chrome_settings::CARD_IDS.len() && c.iter().all(|c| c["inert"] == true))).await;
    assert_eq!(card(&v, "memory")["flash"], Value::Null);
    // 다른 칸의 켜고 끄기를 눌러도 아무 일도 없다(바뀐 모양도 되돌아감도 없다)
    let f = t.scroll_to_field("ai:hide_user_tab_values").await;
    t.click_at(&f["rect"]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let v = t.probe().await;
    assert_eq!(field(&v, "ai:hide_user_tab_values")["on"], hide_before, "a disabled card does not change: {v:#}");
    let v = t.until("the first change was saved and the cards are usable again", |v| card(v, "memory")["flash"] == t::MEMORY_SAVED && v["cards"].as_array().unwrap().iter().all(|c| c["inert"] == false)).await;
    assert_eq!(ctl.prefs().deep_sleep, !deep_before);
    assert_eq!(field(&v, "ai:hide_user_tab_values")["on"], hide_before);
    assert_eq!(agent.settings().hide_user_tab_values, hide_before);
    let _ = std::fs::remove_dir_all(&data);
}

/// 칸 주소(`?tabripple=ai`)로 바로 열거나 새로 고침하면 자료가 늦게 와도 그 칸으로 옮긴다(낮음 8).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_address_scrolls_to_that_card_on_load_and_reload() {
    let (t, _agent, _site, data) = start(&["--lang=ko"], &chrome_settings::section_url(Some("memory"))).await;
    let at_top = |v: &Value, id: &str| card(v, id)["top"].as_f64().is_some_and(|y| (-5.0..200.0).contains(&y));
    let v = t.until("opened at the memory card", |v| shown(v) && at_top(v, "memory")).await;
    assert!(card(&v, "never")["top"].as_f64().unwrap() < 0.0, "the page really scrolled: {v:#}");
    t.cmd("Page.reload", json!({})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    t.until("still at the memory card after a reload", |v| shown(v) && at_top(v, "memory")).await;
    t.navigate(&chrome_settings::section_url(Some("ai"))).await;
    t.until("a typed card address", |v| shown(v) && at_top(v, "ai")).await;
    // 지우기 칸으로 옮기기만 하는 주소(예전 `#wipe` 앵커가 오는 곳): 확인 창 없이 지우기 칸이 화면 안에 보인다
    t.navigate(&chrome_settings::section_url(Some(chrome_settings::WIPE_CARD))).await;
    let v = t.until("the wipe card address scrolls to it", |v| shown(v) && card(v, "wipe")["top"].as_f64().is_some_and(|y| (-5.0..800.0).contains(&y)) && card(v, "never")["top"].as_f64().is_some_and(|y| y < 0.0)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(t.probe().await["dialog"].is_null(), "no confirmation dialog: {v:#}");
    let _ = std::fs::remove_dir_all(&data);
}

/// 에이전트 동작 장부에는 입력을 남기는 동작만 적히고(읽기·기다리기는 아니다), 사용자가 작업공간의 조종권을 가져가면 그 탭들의 장부가 지워진다(2차 중간 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_input_making_agent_actions_hold_the_ledger_and_taking_over_clears_it() {
    let fx = Fixtures::start(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"));
    let (t, agent, _site, data) = start(&["--lang=ko"], &chrome_settings::section_url(None)).await;
    let ctl = t.ctl.clone();
    let opened = agent.call("tabs.open", json!({ "url": fx.url("page2.html"), "workspace": "ledger" })).await.expect("open a workspace tab");
    let tab = opened["tab"].as_str().expect("tab id").to_string();
    for (method, params) in [("page.snapshot", json!({ "tab": tab })), ("page.read", json!({ "tab": tab })), ("page.wait", json!({ "tab": tab, "for": "load" }))] {
        agent.call(method, params).await.unwrap_or_else(|e| panic!("{method}: {e:?}"));
        assert!(!ctl.agent_acted_within(&tab, chrome_settings::AGENT_GRACE), "{method} is a read and stays out of the ledger");
    }
    agent.call("page.eval", json!({ "tab": tab, "expression": "1" })).await.expect("eval");
    assert!(ctl.agent_acted_within(&tab, chrome_settings::AGENT_GRACE), "an eval is in the ledger");
    let ws = agent.workspace_instance_of_tab(&tab).expect("workspace id");
    agent.user_take_over(&ws).expect("take over");
    assert!(!ctl.agent_acted_within(&tab, chrome_settings::AGENT_GRACE), "taking over clears the ledger of the workspace's tabs");
    let _ = std::fs::remove_dir_all(&data);
}

/// 여러 줄 목록 저장은 사용자가 고친 목록만 보낸다(2차 중간 2): 다른 창에서 지운 로그인 허용 사이트를 이 창이 들고 있던 옛 목록으로 다시 넣지 않는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saving_one_site_list_does_not_bring_back_the_other_from_this_window() {
    let (t, agent, site, data) = start(&["--lang=ko"], &chrome_settings::section_url(None)).await;
    let set = site.chrome_act("ai", vec![("login_sites".into(), "mail.example".into())], Some(vec!["login_sites".into()]));
    assert_eq!(set["flash"]["text"], t::AI_SAVED, "{set}");
    t.cmd("Page.reload", json!({})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    t.until("this window shows the login site", |v| shown(v) && field(v, "ai:login_sites")["value"] == "mail.example").await;
    // 다른 창에서 로그인 허용을 거둔다. 이 창은 아직 옛 목록을 보인다
    let revoke = site.chrome_act("ai", vec![("login_sites".into(), String::new())], Some(vec!["login_sites".into()]));
    assert_eq!(revoke["flash"]["text"], t::AI_SAVED, "{revoke}");
    assert!(agent.settings().login_sites.is_empty());
    // 이 창에서 다른 목록(숨길 사이트)만 고쳐 저장한다
    let f = t.scroll_to_field("ai:sensitive_sites").await;
    t.click_at(&f["rect"]).await;
    t.cmd("Input.insertText", json!({ "text": "bank.example" })).await;
    t.press(t::SAVE, "").await;
    t.until("the edited list was saved", |v| card(v, "ai")["flash"] == t::AI_SAVED && field(v, "ai:sensitive_sites")["value"] == "bank.example").await;
    assert_eq!(agent.settings().sensitive_sites, vec!["bank.example".to_string()]);
    assert!(agent.settings().login_sites.is_empty(), "the revoked login grant was not sealed again from this window's old list");
    let _ = std::fs::remove_dir_all(&data);
}

/// 열어 둔 칸도 지우기 결과 줄을 앱이 정한 때(`until`)가 지나면 거둔다(2차 낮음 5). 앱의 답을 고쳐 곧 끝나는 결과 줄을 넣어 본다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_section_drops_the_wipe_result_when_it_expires() {
    let (t, _agent, _site, data) = start(&["--lang=ko"], &chrome_settings::section_url(None)).await;
    t.until("the section", shown).await;
    let fake = "(() => { const U = Date.now() + 1500; const orig = globalThis.__trSettingsReply; globalThis.__trSettingsReply = (m) => { if (m && m.view) { const w = m.view.cards.find((c) => c.id === 'wipe'); w.rows.splice(1, 0, { kind: 'done', text: 'EXPIRING-RESULT', items: ['x'], until: U }); } orig(m); }; dispatchEvent(new Event('focus')); return true; })()";
    assert_eq!(t.iso(fake).await, true);
    let expr = format!("document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}').querySelector('#tabripple-wipe').textContent");
    let text = || t.eval(&expr);
    let end = Instant::now() + Duration::from_secs(5);
    while !text().await.as_str().is_some_and(|s| s.contains("EXPIRING-RESULT")) {
        assert!(Instant::now() < end, "the result row is shown");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let end = Instant::now() + Duration::from_secs(5);
    while text().await.as_str().is_some_and(|s| s.contains("EXPIRING-RESULT")) {
        assert!(Instant::now() < end, "the result row stayed past its time");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = std::fs::remove_dir_all(&data);
}

/// 다크 모드(크롬을 어두운 모양으로 켠 것): 탭리플 칸은 크롬의 색 변수를 쓰므로 크롬의 줄과 같은 어두운 바탕·밝은 글이다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_section_follows_chromes_dark_mode() {
    let (t, _agent, _site, data) = start(&["--lang=ko", "--force-dark-mode"], &chrome_settings::section_url(None)).await;
    let v = t.until("the section in dark mode", |v| shown(v) && v["colors"].is_object()).await;
    let c = &v["colors"];
    assert_eq!(c["label"], c["chromeLabel"], "{v:#}");
    assert_eq!(c["sub"], c["chromeSub"], "{v:#}");
    let luminance = |s: &str| -> f64 {
        let n: Vec<f64> = s.trim_start_matches("rgba(").trim_start_matches("rgb(").trim_end_matches(')').split(',').take(3).map(|x| x.trim().parse().unwrap()).collect();
        (0.2126 * n[0] + 0.7152 * n[1] + 0.0722 * n[2]) / 255.0
    };
    let bg = card(&v, "memory")["cardBg"].as_str().unwrap().to_string();
    assert!(luminance(&bg) < 0.3, "the card is dark: {bg}");
    assert!(luminance(c["label"].as_str().unwrap()) > 0.7, "the text is light: {v:#}");
    let select = t.eval(&format!("getComputedStyle(document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}').querySelector('select')).color")).await;
    assert!(luminance(select.as_str().unwrap()) > 0.7, "the select text is light: {select}");
    t.shot("dark").await;
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tabripple_settings_live_inside_chrome_settings() {
    let fx = Fixtures::start(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"));
    // 설정 화면(성능)은 컨트롤러가 붙기 전부터 열려 있다: 이미 열린 문서에도 돌아야 한다(`runImmediately`).
    let (t, agent, site, data) = start(&["--lang=ko"], "chrome://settings/performance").await;
    let ctl = t.ctl.clone();

    // 1. 이미 열려 있던 성능 화면: 메뉴 항목, 메모리 칸의 안내 줄(크롬 스위치 감춤), 일반 칸의 "재우지 않을 사이트" 줄(크롬 예외 목록 감춤)
    let v = t.until("entries on the already open performance page", perf_ready).await;
    let m = &v["menus"][0];
    assert_eq!((m["href"].as_str(), m["target"].as_str()), (Some("/?tabripple"), Some("")), "{v:#}");
    assert_eq!(m["label"], t::CHROME_MENU_LABEL);
    assert_eq!(m["prev"], "performance", "placed right after Chrome's Performance item: {v:#}");
    assert_eq!(m["selected"], false);
    assert_eq!(v["card"]["href"], "/?tabripple=memory");
    assert_eq!(v["card"]["next"], "toggleButton", "the card takes the place of Chrome's memory saver switch");
    assert!(v["card"]["text"].as_str().unwrap().contains(t::CHROME_PERF_LABEL));
    assert_eq!(v["keep"]["href"], "/?tabripple=never");
    assert_eq!(v["keep"]["next"], "tab-discard-exception-list", "the line takes the place of Chrome's always-active list");
    assert!(v["keep"]["text"].as_str().unwrap().contains(t::NEVER_TITLE) && v["keep"]["rect"]["h"].as_f64().unwrap() > 0.0);
    assert_eq!(v["section"], false, "the TabRipple section is not shown on Chrome's own pages");
    t.shot("performance").await;

    // 2. 성능 화면의 안내 줄을 진짜로 누르면 같은 탭에서 탭리플 칸의 메모리로 간다(새 탭 없음)
    let pages = t.page_count().await;
    t.click_at(&v["card"]["rect"]).await;
    let v = t.until("the memory line leads to the TabRipple section", |v| shown(v) && v["search"] == "?tabripple=memory").await;
    assert_eq!(t.page_count().await, pages, "no new tab");
    assert!(card(&v, "memory")["top"].as_f64().unwrap() < 200.0, "scrolled to the memory card: {v:#}");

    // 3. 왼쪽 메뉴를 진짜로 누르면 그 자리에: 메뉴는 선택된 모양이고 크롬의 다른 항목은 선택되지 않았다
    t.eval("history.back()").await;
    t.until("back to performance", |v| v["path"] == "/performance" && v["section"] == false).await;
    let v = t.probe().await;
    t.click_at(&v["menus"][0]["rect"]).await;
    let v = t.until("the menu entry shows the section in place", |v| shown(v) && v["search"] == "?tabripple" && v["path"] == "/").await;
    assert_eq!(t.page_count().await, pages, "no new tab");
    assert_eq!(v["menus"][0]["selected"], true, "{v:#}");
    assert_eq!(v["menus"][0]["chromeSelected"], json!([]), "Chrome's items are not selected");
    let titles: Vec<&str> = v["cards"].as_array().unwrap().iter().map(|c| c["title"].as_str().unwrap()).collect();
    assert_eq!(titles, [t::NEVER_TITLE, t::LIVE_TITLE, t::MEMORY_TITLE, t::AI_TITLE, t::PAIR_TITLE, t::SECURITY_TITLE, t::WIPE_TITLE]);

    // 4. 보이는 값이 앱의 값과 같다
    let prefs = ctl.prefs();
    let ai = agent.settings();
    assert_eq!(field(&v, "memory:deep")["on"], prefs.deep_sleep);
    assert_eq!(field(&v, "memory:archive")["on"], prefs.auto_archive);
    assert_eq!(field(&v, "memory:strong_mem")["on"], prefs.strong_memory_saving);
    assert_eq!(field(&v, "memory:budget")["value"], prefs.budget_mb.to_string());
    assert_eq!(field(&v, "memory:freeze_after")["value"], prefs.freeze_after_min.to_string());
    assert_eq!(field(&v, "memory:max_tabs")["value"], prefs.max_tabs.to_string());
    assert_eq!(field(&v, "live-detect:detect")["on"], prefs.detect_live_apps);
    assert_eq!(field(&v, "ai:read_user_tabs")["on"], ai.read_user_tabs);
    assert_eq!(field(&v, "ai:allow_eval")["on"], ai.allow_eval);
    assert_eq!(field(&v, "ai:busy")["value"], ai.busy_secs.to_string());
    assert_eq!(field(&v, "ai:sensitive_sites")["value"], ai.sensitive_sites.join("\n"));
    for d in &prefs.never_freeze {
        assert!(v["buttons"].as_array().unwrap().iter().any(|b| b["text"] == t::NEVER_REMOVE && b["row"].as_str().unwrap().contains(d.as_str())), "{d}");
    }
    // 색: 크롬 요소와 같은 색 변수를 쓴다(그래서 다크 모드도 크롬 화면과 함께 바뀐다). 이 크롬의 WebUI 색은 `prefers-color-scheme` 흉내로는 바뀌지 않아 옆의 크롬 요소와 견준다
    let c = &v["colors"];
    assert_eq!(c["label"], c["chromeLabel"], "{v:#}");
    assert_eq!(c["sub"], c["chromeSub"], "{v:#}");

    // 5. 켜고 끄기를 진짜로 누른다: 앱에 저장되고 그 칸에 저장했다는 알림이 보인다
    let before = ctl.prefs().deep_sleep;
    let f = t.scroll_to_field("memory:deep").await;
    t.click_at(&f["rect"]).await;
    let v = t.until("the deep sleep switch was saved", |v| field(v, "memory:deep")["on"] == !before && card(v, "memory")["flash"] == t::MEMORY_SAVED).await;
    assert_eq!(ctl.prefs().deep_sleep, !before, "{v:#}");

    // 6. 고르기: 진짜 누르기로 사용자 활성화를 남긴 뒤 칸의 값을 바꾼다(헤드리스에는 고르기 창이 없다)
    let f = t.scroll_to_field("memory:budget").await;
    t.click(f["rect"]["x"].as_f64().unwrap() - 300.0, f["rect"]["y"].as_f64().unwrap()).await;
    let changed = t.iso(&format!("(() => {{ const s = document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}').querySelector('select[data-tr-key=\"memory:budget\"]'); s.value = '800'; s.dispatchEvent(new Event('change', {{ bubbles: true }})); return navigator.userActivation.isActive; }})()")).await;
    assert_eq!(changed, true, "the click left a user activation");
    t.until("the budget was saved", |v| field(v, "memory:budget")["value"] == "800" && card(v, "memory")["flash"] == t::MEMORY_SAVED).await;
    assert_eq!(ctl.prefs().budget_mb, 800);
    assert_eq!(ctl.prefs().deep_sleep, !before, "the other memory values were sent as shown");

    // 7. 재우지 않을 사이트: 입력 칸에 치고 Enter로 추가, 삭제 단추로 삭제
    let f = t.scroll_to_field("never-add:d").await;
    t.click_at(&f["rect"]).await;
    t.cmd("Input.insertText", json!({ "text": "https://Example.org/path" })).await;
    t.key("Enter", "Enter", 13, "\r").await;
    let v = t.until("the site was added", |v| card(v, "never")["flash"] == t::never_added("example.org")).await;
    assert!(ctl.prefs().never_freeze.contains(&"example.org".to_string()));
    assert_eq!(field(&v, "never-add:d")["value"], "", "the input is cleared after adding");
    t.press(t::NEVER_REMOVE, "example.org").await;
    t.until("the site was removed", |v| card(v, "never")["flash"] == t::never_removed("example.org")).await;
    assert!(!ctl.prefs().never_freeze.contains(&"example.org".to_string()));

    // 8. 여러 줄 목록: 칸에 치고 저장 단추로 저장. 저장 전에 다른 칸을 바꿔도 친 글은 남는다
    let f = t.scroll_to_field("ai:sensitive_sites").await;
    t.click_at(&f["rect"]).await;
    t.cmd("Input.insertText", json!({ "text": "bank.example" })).await;
    let f = t.scroll_to_field("ai:hide_user_tab_values").await;
    let hide_before = agent.settings().hide_user_tab_values;
    t.click_at(&f["rect"]).await;
    let v = t.until("a switch in the AI card was saved", |v| field(v, "ai:hide_user_tab_values")["on"] == !hide_before && card(v, "ai")["flash"] == t::AI_SAVED).await;
    assert_eq!(agent.settings().hide_user_tab_values, !hide_before);
    assert!(agent.settings().sensitive_sites.is_empty(), "the unsaved list was not sent with the switch");
    assert_eq!(field(&v, "ai:sensitive_sites")["value"], "bank.example", "the typed text survives the redraw");
    t.press(t::SAVE, "").await;
    let end = Instant::now() + Duration::from_secs(10);
    while agent.settings().sensitive_sites != vec!["bank.example".to_string()] {
        assert!(Instant::now() < end, "the list was not saved: {:#}", t.probe().await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    t.until("the list is shown as saved", |v| card(v, "ai")["flash"] == t::AI_SAVED && field(v, "ai:sensitive_sites")["value"] == "bank.example").await;
    // 값이 틀리면 저장하지 않고 그 칸에 알린다
    let f = t.scroll_to_field("ai:login_sites").await;
    t.click_at(&f["rect"]).await;
    // 한 줄이 300자를 넘으면 목록으로 받지 않는다(`list_from_text`)
    t.cmd("Input.insertText", json!({ "text": "a".repeat(301) })).await;
    t.press(t::SAVE, "").await;
    t.until("an invalid list is refused with a notice", |v| card(v, "ai")["flash"] == t::AI_INVALID).await;
    assert!(agent.settings().login_sites.is_empty());

    // 9. 새로 고침: 같은 칸이 그대로 보이고 값은 저장된 값이다
    t.cmd("Page.reload", json!({})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let v = t.until("the section after a reload", |v| shown(v) && field(v, "memory:budget")["value"] == "800").await;
    t.eval(CATCH_ERRORS).await;
    assert_eq!(field(&v, "memory:deep")["on"], !before);
    assert_eq!(v["menus"][0]["selected"], true);

    // 10. 지키는 것: 사용자 활성화 없이 부른 변경(새 문서에는 아직 누른 것이 없다)은 거절되고, 페이지 세계에는 바인딩이 없다
    let record = format!("(() => {{ window.__got = []; const orig = globalThis.__trSettingsReply; globalThis.__trSettingsReply = (m) => {{ window.__got.push(m); orig(m); }}; globalThis.{BINDING}(JSON.stringify({{ id: 9001, op: 'act', action: 'memory', form: [['budget', '300']] }})); globalThis.{BINDING}(JSON.stringify({{ id: 9002, op: 'get' }})); return true; }})()");
    assert_eq!(t.iso(&record).await, true);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let got = t.iso("JSON.stringify(window.__got)").await;
    let got: Vec<Value> = serde_json::from_str(got.as_str().unwrap()).unwrap();
    assert!(got.iter().any(|m| m["id"] == 9001 && m["refused"] == true), "{got:?}");
    assert!(got.iter().any(|m| m["id"] == 9002 && m["view"]["cards"].is_array()), "reading needs no gesture: {got:?}");
    assert_eq!(ctl.prefs().budget_mb, 800, "a change without a user gesture changed nothing");
    assert_eq!(t.eval(&format!("typeof globalThis.{BINDING} + typeof globalThis.__trSettingsReply")).await, "undefinedundefined", "the page's own scripts cannot reach the channel");
    let other = t.world(&t.session(), &t.tab, "not-tabripple").await;
    assert_eq!(t.eval_on(&t.session(), &format!("typeof globalThis.{BINDING}"), Some(other)).await, "undefined", "only the TabRipple world has the binding");

    // 웹 페이지(와 그 iframe)의 탭리플 격리 세계에서 불러도 답하지 않고 아무것도 바꾸지 않는다(브라우저 쪽에서 주소·문맥을 본다)
    let web = ctl.open(&fx.url("frames.html"), true).await.expect("open a web page");
    let end = Instant::now() + Duration::from_secs(10);
    let web_sess = loop {
        if let Ok(s) = ctl.session_of(&web) {
            if t.eval_on(&s, "document.readyState", None).await == "complete" {
                break s;
            }
        }
        assert!(Instant::now() < end, "the web page did not attach");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    let frames = t.ctl.cdp().page(&web_sess, "Page.getFrameTree", json!({})).await.unwrap();
    let mut frame_ids = vec![frames["frameTree"]["frame"]["id"].as_str().unwrap().to_string()];
    frame_ids.extend(frames["frameTree"]["childFrames"].as_array().into_iter().flatten().filter_map(|f| f["frame"]["id"].as_str().map(String::from)));
    assert!(frame_ids.len() >= 2, "the page has a same-process frame: {frames}");
    let mut tried = 0;
    for (i, fid) in frame_ids.iter().enumerate() {
        let ctx = t.world(&web_sess, fid, tabripple_core::js::WORLD).await;
        if t.eval_on(&web_sess, &format!("typeof globalThis.{BINDING}"), Some(ctx)).await != "function" {
            continue;
        }
        tried += 1;
        let call = format!("(() => {{ window.__got = []; globalThis.__trSettingsReply = (m) => window.__got.push(m); globalThis.{BINDING}(JSON.stringify({{ id: {i}, op: 'get' }})); globalThis.{BINDING}(JSON.stringify({{ id: 100{i}, op: 'act', action: 'memory', form: [['budget', '300']] }})); return true; }})()");
        assert_eq!(t.eval_on(&web_sess, &call, Some(ctx)).await, true);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(t.eval_on(&web_sess, "window.__got.length", Some(ctx)).await, 0, "a web page frame got an answer");
    }
    assert!(tried >= 1, "the binding exists in web pages' TabRipple world too (it is the controller's world), so the check must be on the browser side");
    assert_eq!(t.eval_on(&web_sess, &format!("typeof globalThis.{BINDING}"), None).await, "undefined");
    assert_eq!(ctl.prefs().budget_mb, 800);
    let _ = ctl.cdp().browser("Target.closeTarget", json!({ "targetId": web })).await;

    // 11. 크롬 설정 검색: 탭리플 줄도 찾아 크롬 결과 아래에 맞는 칸만 보이고, 글자가 강조된다
    let search = |q: &str| format!("(() => {{ document.querySelector('settings-ui').shadowRoot.querySelector('cr-toolbar').getSearchField().setValue({}); return true; }})()", serde_json::to_string(q).unwrap());
    assert_eq!(t.eval(&search("재우지 않을")).await, true);
    let v = t.until("search finds the TabRipple rows", |v| v["section"] == true && card(v, "never")["visible"] == true && card(v, "never")["hits"].as_u64().unwrap_or(0) > 0).await;
    assert_eq!(v["switcherHidden"], false, "Chrome's own results stay");
    assert!(card(&v, "clients").is_null(), "cards without a match are not shown: {v:#}");
    t.shot("search").await;
    assert_eq!(v["menus"][0]["selected"], false);
    // 탭리플 칸에만 맞는 말: 크롬의 "결과 없음"이 보이지 않는다
    assert_eq!(t.eval(&search("허용한 프로그램")).await, true);
    let v = t.until("a word only TabRipple has", |v| v["section"] == true && v["noResults"] == false && card(v, "clients")["hits"].as_u64().unwrap_or(0) > 0).await;
    assert!(card(&v, "never").is_null());
    assert_eq!(t.eval(&search("zzqqxxyy")).await, true);
    t.until("no match anywhere", |v| v["section"] == false && v["noResults"] == true).await;
    // "탭리플"은 성능 화면의 안내 줄(크롬 검색)도 찾는다
    assert_eq!(t.eval(&search("탭리플")).await, true);
    t.until("search finds the performance card too", |v| v["card"]["hit"] == true && v["section"] == true).await;
    assert_eq!(t.eval(&search("")).await, true);
    t.until("search cleared", |v| v["section"] == false && v["search"] == "").await;

    // 12. 뒤로/앞으로 가기: 크롬의 다른 항목으로 갔다 돌아오면 탭리플 칸과 메뉴 선택이 되살아난다
    let menu_click = |id: &str| format!("(() => {{ document.querySelector('settings-ui').shadowRoot.getElementById('leftMenu').shadowRoot.getElementById('{id}').click(); return true; }})()");
    assert_eq!(t.eval(&menu_click(MENU_ID)).await, true);
    t.until("section via the menu", |v| shown(v) && v["menus"][0]["selected"] == true).await;
    assert_eq!(t.eval(&menu_click("privacy")).await, true);
    let v = t.until("Chrome's privacy page", |v| v["path"] == "/privacy" && v["section"] == false && v["switcherHidden"] == false).await;
    assert_eq!(v["menus"][0]["selected"], false);
    assert_eq!(v["menus"][0]["chromeSelected"], json!(["privacy"]));
    t.eval("history.back()").await;
    t.until("back to the TabRipple section", |v| shown(v) && v["menus"][0]["selected"] == true && v["menus"][0]["chromeSelected"] == json!([])).await;
    t.eval("history.forward()").await;
    t.until("forward to privacy", |v| v["path"] == "/privacy" && v["section"] == false).await;

    // 13. 좁은 창: 서랍 메뉴에도 하나 있고, 누르면 서랍이 닫히며 그 자리에 보인다
    t.cmd("Emulation.setDeviceMetricsOverride", json!({ "width": 700, "height": 800, "deviceScaleFactor": 1, "mobile": false })).await;
    t.until("narrow layout", |v| v["narrow"] == true).await;
    t.eval("(() => { document.querySelector('settings-ui').shadowRoot.getElementById('drawer').toggle(); return true; })()").await;
    let v = t.until("the drawer menu has the entry", |v| one_entry_each(v) && v["drawerOpen"] == true && v["menus"].as_array().unwrap().len() == 2 && v["menus"].as_array().unwrap().iter().any(|m| m["id"] != "leftMenu" && m["rect"]["h"].as_f64().unwrap_or(0.0) > 0.0 && m["rect"]["x"].as_f64().unwrap_or(-1.0) >= 0.0)).await;
    let drawer = v["menus"].as_array().unwrap().iter().find(|m| m["id"] != "leftMenu").cloned().unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let v = t.probe().await;
    let drawer = v["menus"].as_array().unwrap().iter().find(|m| m["id"] == drawer["id"]).cloned().unwrap();
    t.click_at(&drawer["rect"]).await;
    let v = t.until("the drawer entry shows the section and the drawer closes", |v| shown(v) && v["drawerOpen"] == false).await;
    t.shot("narrow").await;
    assert!(v["cards"][0]["visible"] == true);
    t.cmd("Emulation.clearDeviceMetricsOverride", json!({})).await;
    t.until("wide layout again", |v| v["narrow"] == false && shown(v)).await;

    // 14. 지우기: 주소로 연 확인 창은 취소하면 닫히고 주소에서 빠진다. 단추로 다시 열어 지우면 결과가 그 칸에 보인다
    t.navigate(&chrome_settings::section_url(Some("wipe"))).await;
    let v = t.until("the wipe dialog opens from its address", |v| shown(v) && v["dialog"]["open"] == true).await;
    t.shot("wipe-dialog").await;
    let no = v["dialog"]["buttons"].as_array().unwrap().iter().find(|b| b["text"] == t::WIPE_CONFIRM_NO).cloned().unwrap();
    t.click_at(&no["rect"]).await;
    t.until("cancel closes the dialog", |v| v["dialog"].is_null() && v["search"] == "?tabripple" && shown(v)).await;
    t.press(t::WIPE_BUTTON, "").await;
    let v = t.until("the wipe button opens the dialog", |v| v["dialog"]["open"] == true).await;
    let yes = v["dialog"]["buttons"].as_array().unwrap().iter().find(|b| b["text"] == t::WIPE_CONFIRM_YES).cloned().unwrap();
    t.click_at(&yes["rect"]).await;
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let v = t.probe().await;
        let wipe = card(&v, "wipe");
        let text = t.eval(&format!("document.querySelector('settings-ui').shadowRoot.querySelector('settings-main').shadowRoot.getElementById('{SECTION_ID}').querySelector('#tabripple-wipe').textContent")).await;
        if wipe["visible"] == true && text.as_str().is_some_and(|s| s.contains(t::WIPE_DONE) && s.contains(&t::wipe_copies(0))) {
            break;
        }
        assert!(Instant::now() < end, "the wipe result is shown: {v:#} {text}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // 15. 같은 탭에서 웹 페이지로 갔다가 돌아오기: 웹 페이지에는 아무것도 없고, 돌아온 설정 화면에는 다시 생긴다. 크롬 화면 스크립트는 오류를 내지 않았다
    let v = t.probe().await;
    assert_eq!(v["errors"], json!([]), "Chrome's settings scripts threw: {v:#}");
    t.navigate(&fx.url("page2.html")).await;
    let untouched = t.eval(&format!("!document.getElementById('{MENU_ID}') && !document.getElementById('{SECTION_ID}') && !document.getElementById('tabrippleStyle') && document.querySelectorAll('settings-section').length === 0")).await;
    assert_eq!(untouched, true, "the script did something on a web page");
    t.navigate("chrome://settings/performance").await;
    t.until("entries after coming back from a web page", perf_ready).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let v = t.probe().await;
    assert_eq!(v["errors"], json!([]), "Chrome's settings scripts threw: {v:#}");

    // 16. 예전 설정 화면(`tabripple://settings/`)의 양식 길도 그대로 같은 값을 바꾼다(열쇠 없이는 바꾸지 못한다)
    let page = String::from_utf8(site.respond(&SettingsRequest { method: "GET", url: SB, body: b"" }).body).unwrap();
    let token = page.split("name=\"t\" value=\"").nth(1).and_then(|r| r.split('"').next()).unwrap().to_string();
    let post = |path: &str, body: &str| site.respond(&SettingsRequest { method: "POST", url: &format!("{SB}{path}"), body: body.as_bytes() }).status;
    let on = ctl.prefs().detect_live_apps;
    assert_eq!(post("live-detect", ""), 403, "no token, no change");
    assert_eq!(ctl.prefs().detect_live_apps, on);
    assert_eq!(post("live-detect", &format!("t={token}{}", if on { "" } else { "&detect=1" })), 200);
    assert_eq!(ctl.prefs().detect_live_apps, !on);
    let _ = std::fs::remove_dir_all(&data);
}
