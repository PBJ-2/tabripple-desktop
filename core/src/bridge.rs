//! 핀 고정과 탭 그룹. 크로미움에는 탭을 고정하거나 그룹에 넣으라고 시키는 CDP 명령이 없고, 그룹의 이름·색·접힘을 알려 주는 CDP 값도 없다
//! (탭 대상의 `embedderData`에는 `tabPinned`·`tabGroupId`만 실린다). 크롬이 이를 열어 주는 길은 확장 API(`chrome.tabs`·`chrome.tabGroups`) 하나라서,
//! 앱 번들에 든 작은 확장(`core/bridge-ext/`, "TabRipple Session Bridge")을 명령줄(`--load-extension`)로 올리고 컨트롤러가 CDP 파이프로 그 서비스 워커에 붙어 부른다.
//! 확장은 네트워크도 페이지도 만지지 않는다. 확장이 없거나 붙지 못하면 핀은 `embedderData`로 읽고(되살리지는 못한다) 그룹은 저장하지 않는다.
use crate::controller::Inner;
use crate::session::SavedGroup;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// 번들 확장의 id. 확장 `manifest.json`의 `key`에서 정해져 어디에 올려도 같다.
pub const EXTENSION_ID: &str = "kmfghkclmlfegabnijlfihjdicpgmffl";

/// 번들 확장의 서비스 워커 스크립트. 앱이 워커에 붙을 때마다 그 워커에서 다시 돌린다(`attach_bridge`).
const BRIDGE_JS: &str = include_str!("../bridge-ext/bridge.js");

/// 확장 폴더에서 앱이 올릴 파일이 모두 있는가.
pub fn extension_dir_ok(dir: &std::path::Path) -> bool {
    dir.join("manifest.json").is_file() && dir.join("bridge.js").is_file()
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct BridgeTab {
    pub target: String,
    pub window: i64,
    pub index: i64,
    pub pinned: bool,
    pub group: i64,
    /// 크롬이 이 탭을 소리 나는 탭으로 본다(`chrome.tabs`의 `audible`). 이 필드가 없던 판의 확장 스크립트가 돌면 None이다(소리 상태를 읽은 것으로 치지 않는다).
    #[serde(default)]
    pub audible: Option<bool>,
}

/// 크롬이 알려 준 탭 소리 상태(`chrome.tabs`의 `audible`)의 기록(`State::audible_log`). 확장 다리를 읽을 때마다(`refresh_bridge`·`poll_audible`·`chrome_audible`) 적는다.
/// 크롬의 `audible`은 지금(지난 몇 초) 소리가 나는가일 뿐이라, 재생 중인 플레이어가 조용한 구간을 지나는 동안은 거짓이다.
/// 그래서 동결 가드는 크롬이 지금 소리가 나지 않는다고 해도, 이 기록에서 그 탭이 최근(`tuning::AUDIBLE_QUIET_MS` 안에) 소리를 냈으면 iframe의 붙지 않은 미디어 찾기
/// (힙 훑기)를 한다(`Inner::heap_scan`): 소리를 내던 플레이어가 조용한 구간을 지나는 중일 수 있다. 소리가 났다는 증거가 없으면(기록이 없거나 읽기가 끊긴 사이도)
/// 크롬의 말대로 소리가 나지 않는 탭으로 보고 훑지 않는다: 훑기는 렌더러를 죽일 수 있어 증거가 있을 때만 한다.
#[derive(Debug, Default)]
pub(crate) struct AudibleLog {
    /// 탭 → 마지막으로 소리가 난다고 본 시각(ms).
    at: HashMap<String, u64>,
}

impl AudibleLog {
    /// 한 번 읽은 결과: `audible`이 지금 소리가 나는 탭들이다(크롬이 아는 모든 탭을 읽었다).
    pub(crate) fn note<'a>(&mut self, audible: impl IntoIterator<Item = &'a str>, now: u64) {
        for id in audible {
            let t = self.at.entry(id.to_string()).or_insert(now);
            *t = (*t).max(now);
        }
    }

    /// 이 탭이 지난 `window` 안에 소리를 낸 것을 본 적이 있는가. 기록이 없으면 false다(소리가 났다는 증거가 없다).
    pub(crate) fn sounded_within(&self, id: &str, now: u64, window: u64) -> bool {
        self.at.get(id).is_some_and(|t| now.saturating_sub(*t) < window)
    }

    pub(crate) fn forget(&mut self, id: &str) {
        self.at.remove(id);
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct BridgeGroup {
    pub id: i64,
    pub window: i64,
    pub title: String,
    pub color: String,
    pub collapsed: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct BridgeState {
    pub tabs: Vec<BridgeTab>,
    pub groups: Vec<BridgeGroup>,
}

/// 복원 계획: 제 창으로 되돌릴 탭, 고정할 탭(대상 id)과 만들 그룹. 확장은 옮기기를 먼저 한다(그룹은 한 창의 탭끼리만 된다).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub(crate) struct Plan {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<PlanMove>,
    pub pins: Vec<String>,
    pub groups: Vec<PlanGroup>,
}

/// 탭 묶음을 한 창의 끝으로 이 차례대로 옮긴다(`session::stray_moves`).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub(crate) struct PlanMove {
    /// 옮겨 갈 창. 계획할 때 정한 제 창의 `Browser.getWindowForTarget` `windowId`이고 확장의 `windowId`와 같은 값이다(크로미움은 둘 다 그 창의 SessionID로 준다).
    /// 확장은 이 창으로만 옮긴다: 기준 탭이 지금 든 창으로 옮기지 않는다(사용자가 기준 탭을 다른 창으로 끌어 갔으면 그 창으로 다 끌려간다).
    pub window: i64,
    /// 방금 이 창에 든 것을 본 탭(대상 id). 확장은 남아 있는 기준 탭이 모두 `window`에 들어 있을 때만 옮긴다(하나도 없거나, 하나라도 다른 창에 있으면 건너뛴다):
    /// 그 사이 사용자가 끌어 갔거나 두 창 번호가 다르면 짐작해 옮기지 않는다.
    pub anchors: Vec<String>,
    pub targets: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub(crate) struct PlanGroup {
    pub title: String,
    pub color: String,
    pub collapsed: bool,
    pub targets: Vec<String>,
}

impl PlanGroup {
    pub fn of(g: &SavedGroup, targets: Vec<String>) -> PlanGroup {
        PlanGroup { title: g.title.clone(), color: g.color.clone(), collapsed: g.collapsed, targets }
    }
}

/// 확장이 알려 준 그룹 번호(확장 쪽 `groupId`, 그룹이 없으면 -1)를 창 안의 차례 번호로 바꾼다. 같은 창의 그룹은 탭 줄에서 처음 나온 차례대로 센다.
pub(crate) fn group_slots(state: &BridgeState) -> HashMap<i64, usize> {
    let mut first: Vec<(i64, i64, i64)> = Vec::new(); // (창, 탭 줄 자리, 그룹)
    for t in state.tabs.iter().filter(|t| t.group >= 0) {
        match first.iter_mut().find(|(_, _, g)| *g == t.group) {
            Some(e) => e.1 = e.1.min(t.index),
            None => first.push((t.window, t.index, t.group)),
        }
    }
    first.sort();
    let mut next: HashMap<i64, usize> = HashMap::new();
    let mut out = HashMap::new();
    for (w, _, g) in first {
        let n = next.entry(w).or_default();
        out.insert(g, *n);
        *n += 1;
    }
    out
}

/// 직전 확장 호출이 실패했는가(실패가 이어질 때 로그를 한 번만 남기려는 표시).
static BRIDGE_FAILING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Inner {
    /// 쉬고 있지 않은(떠 있는) 확장 서비스 워커의 대상 id.
    async fn bridge_target(&self) -> Option<String> {
        let r = self.cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "service_worker" }] })).await.ok()?;
        let prefix = format!("chrome-extension://{EXTENSION_ID}/");
        r.get("targetInfos")?.as_array()?.iter().find(|i| i.get("url").and_then(Value::as_str).is_some_and(|u| u.starts_with(&prefix)))?.get("targetId")?.as_str().map(String::from)
    }

    /// 쉬는 중이라 사라진 확장 서비스 워커를 깨운다. MV3 서비스 워커는 이벤트가 없으면 30초쯤 뒤 스스로 끝나고, 끝난 워커는 `Target.getTargets`에 나오지 않아
    /// 붙을 수 없다. 이벤트를 흉내 내지 않고 DevTools의 `ServiceWorker.startWorker`로 확장의 등록(범위 `chrome-extension://<id>/`)을 직접 시작한다.
    /// 그 명령은 페이지 대상의 세션에서만 받으므로 붙어 있는 탭 하나를 빌린다(그 탭에는 아무것도 바꾸지 않는다). 시작을 시켰으면 true.
    async fn wake_bridge_worker(&self) -> bool {
        let Some(sess) = self.st.lock().unwrap().session_of_tab.values().next().cloned() else { return false };
        let scope = format!("chrome-extension://{EXTENSION_ID}/");
        // 등록 목록을 받아야 시작 명령이 그 범위를 안다
        let _ = self.cdp.page(&sess, "ServiceWorker.enable", json!({})).await;
        let started = self.cdp.page(&sess, "ServiceWorker.startWorker", json!({ "scopeURL": scope })).await.is_ok();
        let _ = self.cdp.page(&sess, "ServiceWorker.disable", json!({})).await;
        started
    }

    /// 확장 서비스 워커의 CDP 세션. 없으면 대상을 찾아(쉬고 있으면 깨워서) 붙는다. 확장이 올라와 있지 않으면 None.
    /// 붙는 일은 한 번에 하나만 한다(`bridge_attach`): 겹쳐 붙으면 한쪽 세션이 어디에도 적히지 않아 끝날 때 떼어 내지 못한다.
    /// 기다린 뒤에는 늘 앱이 끝나는 중인지 다시 본다. 끝나는 중이면 붙은 세션을 곧바로 뗀다(붙은 채 창이 닫히면 앱이 끝나지 않는 일이 있었다).
    /// 붙는 일(`attach_bridge`)은 부른 쪽과 따로 끝까지 돌리는 작업이다: 부른 쪽이 기다리다 취소돼도(끝내기 직전 읽기가 시간 안에 끝나지 않아 버려졌다)
    /// 이미 보낸 붙이기 요청이 나중에 성공해 세션 번호가 어디에도 적히지 못하고 붙은 채 남는 일이 없다. 붙은 세션은 그 작업이 적고,
    /// 그 사이 끝나기 시작했으면 곧바로 뗀다.
    async fn bridge_session(self: &Arc<Self>) -> Option<String> {
        if let Some(s) = self.st.lock().unwrap().bridge_sess.clone() {
            return Some(s);
        }
        // 끝나는 중에는 새로 붙지 않는다
        if self.session.is_closed() {
            return None;
        }
        let me = self.clone();
        self.rt.spawn(async move { me.attach_bridge().await }).await.ok().flatten()
    }

    async fn attach_bridge(&self) -> Option<String> {
        let _one = self.bridge_attach.lock().await;
        if let Some(s) = self.st.lock().unwrap().bridge_sess.clone() {
            return Some(s);
        }
        if self.session.is_closed() {
            return None;
        }
        let mut id = self.bridge_target().await;
        if id.is_none() && self.wake_bridge_worker().await {
            for _ in 0..16 {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                id = self.bridge_target().await;
                if id.is_some() || self.session.is_closed() {
                    break;
                }
            }
            if id.is_some() {
                crate::trace::log("bridge: the idle session bridge extension was woken");
            }
        }
        let id = id?;
        let a = self.cdp.browser("Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await.ok()?;
        let sess = a.get("sessionId")?.as_str()?.to_string();
        self.st.lock().unwrap().bridge_owned.insert(sess.clone());
        if self.session.is_closed() {
            self.detach_bridge().await;
            return None;
        }
        // 크롬은 한 번 등록한 확장 서비스 워커의 스크립트를 프로필에 저장해 두고, 앱을 새 판으로 바꿔 번들의 `bridge.js`가 바뀌어도(매니페스트 `version`을 올려도)
        // 다시 등록하지 않아 저장해 둔 예전 스크립트를 돌린다(2026-11-25: 사용자 프로필의 워커는 11-18 판이라 `historyMenu`·`moveHome`이 없었고, 예전 `apply`는
        // 복원의 `moves`를 말없이 건너뛰어 다른 창에 열린 탭이 제 창으로 돌아가지 않았다). 붙을 때마다 앱과 함께 온 스크립트를 워커에서 다시 돌려 `self.trBridge`를
        // 이 판의 것으로 바꾼다(워커가 쉬었다가 다시 뜨면 예전 스크립트로 돌아가지만, 그때는 세션이 끊겨 다시 붙으므로 또 바꾼다)
        let load = json!({ "expression": BRIDGE_JS, "returnByValue": true });
        match tokio::time::timeout(std::time::Duration::from_secs(5), self.cdp.page(&sess, "Runtime.evaluate", load)).await {
            Ok(Ok(v)) if v.get("exceptionDetails").is_none() => {}
            _ => crate::trace::log("bridge: could not load this version's bridge functions into the extension; using what it runs"),
        }
        // 스크립트를 돌리는 사이 워커가 떨어졌으면(`Target.detachedFromTarget`가 `bridge_owned`에서 뺐다) 끊긴 세션을 적어 두지 않는다: 다음 요청이 새로 붙는다
        {
            let mut st = self.st.lock().unwrap();
            if !st.bridge_owned.contains(&sess) {
                crate::trace::log("bridge: the extension worker went away while loading the bridge functions");
                return None;
            }
            st.bridge_sess = Some(sess.clone());
        }
        crate::trace::log("bridge: attached to the session bridge extension");
        Some(sess)
    }

    /// 확장 다리가 쥔 DevTools 세션을 모두 뗀다(쓰던 세션과, 겹쳐 붙었다가 어디에도 적히지 못한 세션까지). 뗄 것이 없으면 아무 일도 없다.
    pub(crate) async fn detach_bridge(&self) {
        let owned: Vec<String> = {
            let mut st = self.st.lock().unwrap();
            st.bridge_sess = None;
            st.bridge_owned.drain().collect()
        };
        for sess in owned {
            let _ = self.cdp.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
        }
    }

    /// `detach_bridge`를 기다리지 않고 런타임에 띄운다(런타임 밖 스레드나 동기 함수에서). 같은 확장 서비스 워커에 붙은 버리기용 세션(`discard`)도 함께 뗀다.
    pub(crate) fn detach_bridge_in_background(self: &Arc<Self>) {
        let me = self.clone();
        self.rt.spawn(async move {
            me.detach_bridge().await;
            me.drop_discard_session().await;
        });
    }

    /// 확장의 `self.trBridge.<call>`을 부르고 문자열 결과를 돌려준다. 실패하면 세션을 떼고 잊어 다음 호출이 다시 붙게 한다.
    async fn bridge_call(self: &Arc<Self>, call: &str) -> Option<String> {
        let sess = self.bridge_session().await?;
        let params = json!({ "expression": call, "awaitPromise": true, "returnByValue": true });
        let r = tokio::time::timeout(std::time::Duration::from_secs(5), self.cdp.page(&sess, "Runtime.evaluate", params)).await;
        // 호출이 끝나는 사이 앱이 끝나기 시작했다: 붙어 있지 않게 곧바로 뗀다
        let out = match r {
            Ok(Ok(v)) if v.get("exceptionDetails").is_none() => {
                BRIDGE_FAILING.store(false, std::sync::atomic::Ordering::Relaxed);
                v.pointer("/result/value").and_then(Value::as_str).map(String::from)
            }
            other => {
                // 같은 실패가 이어지면 처음 한 번만 적는다
                if !BRIDGE_FAILING.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    let why = match &other {
                        Ok(Ok(v)) => v.pointer("/exceptionDetails/exception/description").and_then(Value::as_str).unwrap_or("script error").chars().take(160).collect::<String>(),
                        Ok(Err(e)) => e.to_string(),
                        Err(_) => "timed out".into(),
                    };
                    crate::trace::log(format!("bridge: the call failed ({why})"));
                }
                // 세션만 잊으면 붙은 채 남는다: 떼고 잊는다
                self.detach_bridge().await;
                None
            }
        };
        if self.session.is_closed() {
            self.detach_bridge().await;
        }
        out
    }

    /// 크롬이 이 탭을 소리 나는 탭으로 보는가(`chrome.tabs`의 `audible`: 지난 몇 초 사이 어느 프레임에서든 소리를 냈다. 사용자가 음소거한 탭도 참이다).
    /// 동결 가드가 부르므로 확장 다리에 이미 붙어 있을 때만 묻고(붙기를 기다리지 않는다) 실패해도 세션을 떼지 않는다(주기 작업이 다시 붙는다).
    /// 확장이 없거나 답하지 않거나 크롬이 이 탭을 모르면 None.
    /// 읽은 소리 상태는 기록에 적는다(`AudibleLog`).
    pub(crate) async fn chrome_audible(&self, id: &str) -> Option<bool> {
        let (known, audible) = self.read_audible().await?;
        known.iter().any(|t| t == id).then(|| audible.iter().any(|t| t == id))
    }

    /// 확장 다리에 이미 붙어 있으면 모든 탭의 소리 상태를 읽어(크롬이 아는 탭, 그중 소리가 나는 탭) 기록에 적는다(`AudibleLog`). 붙기를 기다리지 않는다.
    async fn read_audible(&self) -> Option<(Vec<String>, Vec<String>)> {
        #[derive(Deserialize)]
        struct Audible {
            known: Vec<String>,
            audible: Vec<String>,
        }
        let sess = self.st.lock().unwrap().bridge_sess.clone()?;
        let expr = "self.trBridge && self.trBridge.audible ? self.trBridge.audible() : null";
        let params = json!({ "expression": expr, "awaitPromise": true, "returnByValue": true });
        let r = tokio::time::timeout(std::time::Duration::from_secs(2), self.cdp.page(&sess, "Runtime.evaluate", params)).await.ok()?.ok()?;
        if r.get("exceptionDetails").is_some() {
            return None;
        }
        let a: Audible = serde_json::from_str(r.pointer("/result/value")?.as_str()?).ok()?;
        self.st.lock().unwrap().audible_log.note(a.audible.iter().map(String::as_str), crate::util::now_ms());
        Some((a.known, a.audible))
    }

    /// 주기 작업: 확장 다리에 붙어 있으면 탭 소리 상태를 읽어 기록에 적는다(`AudibleLog`). 핀·그룹을 읽는 주기 작업(`refresh_bridge`)이 돌면 그것이 함께 적는다.
    pub(crate) async fn poll_audible(&self) {
        let _ = self.read_audible().await;
    }

    /// 확장이 올라와 응답하는가.
    pub(crate) async fn bridge_ready(self: &Arc<Self>) -> bool {
        self.bridge_call("String(self.trBridge && self.trBridge.marker)").await.as_deref() == Some("1")
    }

    /// 메뉴 막대의 방문 기록 메뉴에 넣을 것: 최근에 닫은 탭·창(`chrome.sessions`)과 최근 방문(`chrome.history`)의 JSON. 확장이 없거나 답하지 않으면 None.
    pub(crate) async fn bridge_history_menu(self: &Arc<Self>, max_closed: usize, max_visited: usize) -> Option<String> {
        self.bridge_call(&format!("self.trBridge.historyMenu({max_closed}, {max_visited})")).await
    }

    /// 북마크 동기화: 모든 북마크·폴더의 JSON(`bookmarkTree`). 확장이 없거나 답하지 않으면 None.
    pub(crate) async fn bridge_bookmark_tree(self: &Arc<Self>) -> Option<String> {
        self.bridge_call("self.trBridge.bookmarkTree ? self.trBridge.bookmarkTree() : null").await
    }

    /// 북마크가 바뀐 횟수(`bookmarkSeq`): 지난번과 다르면 북마크가 바뀐 것이다. 확장이 없거나 답하지 않으면 None.
    pub(crate) async fn bridge_bookmark_seq(self: &Arc<Self>) -> Option<String> {
        self.bridge_call("self.trBridge.bookmarkSeq ? self.trBridge.bookmarkSeq() : null").await
    }

    /// 북마크 고치기 목록을 차례로 적용하고 고치기마다 한 줄의 결과(JSON)를 받는다(`bookmarkApply`). 확장이 없거나 답하지 않으면 None.
    pub(crate) async fn bridge_bookmark_apply(self: &Arc<Self>, edits: &str) -> Option<String> {
        let call = format!("self.trBridge.bookmarkApply ? self.trBridge.bookmarkApply({}) : null", Value::String(edits.to_string()));
        self.bridge_call(&call).await
    }

    /// 최근에 닫은 탭·창(또는 닫은 창의 탭 하나)을 크롬의 방문 기록 메뉴처럼 되살린다(`chrome.sessions.restore`). 되살렸으면 true.
    pub(crate) async fn bridge_restore_closed(self: &Arc<Self>, session_id: &str) -> bool {
        let call = format!("self.trBridge.restoreClosed({})", Value::String(session_id.to_string()));
        self.bridge_call(&call).await.as_deref() == Some("ok")
    }

    /// 핀·그룹 상태를 읽어 탭 표에 맞춘다(주기 작업). 확장이 없으면 아무것도 하지 않는다. 함께 온 탭 소리 상태는 기록에 적는다(`AudibleLog`).
    pub(crate) async fn refresh_bridge(self: &Arc<Self>) {
        let Some(text) = self.bridge_call("self.trBridge.state()").await else { return };
        let Ok(state) = serde_json::from_str::<BridgeState>(&text) else { return };
        let slots = group_slots(&state);
        let mut st = self.st.lock().unwrap();
        if state.tabs.iter().all(|t| t.audible.is_some()) {
            let audible = state.tabs.iter().filter(|t| t.audible == Some(true)).map(|t| t.target.as_str());
            st.audible_log.note(audible, crate::util::now_ms());
        }
        st.groups.clear();
        for g in &state.groups {
            st.groups.insert(g.id, g.clone());
        }
        st.tab_group.clear();
        for t in &state.tabs {
            if let Some(tab) = st.tabs.get_mut(&t.target) {
                tab.pinned = t.pinned;
            }
            if t.group >= 0 {
                st.tab_group.insert(t.target.clone(), t.group);
            }
        }
        st.group_slot = slots;
        st.bridge_seen = true;
    }

    /// 복원 계획을 적용한다. 적용하지 못한 항목의 수를 돌려준다(확장이 없으면 전부).
    pub(crate) async fn bridge_apply(self: &Arc<Self>, plan: &Plan) -> usize {
        if plan.moves.is_empty() && plan.pins.is_empty() && plan.groups.is_empty() {
            return 0;
        }
        let left = plan.moves.len() + plan.pins.len() + plan.groups.len();
        let json = serde_json::to_string(plan).unwrap_or_default();
        let call = format!("self.trBridge.apply({})", Value::String(json));
        // 확장 서비스 워커가 아직 올라오는 중일 수 있다: 잠시 기다리며 다시 해 본다
        for _ in 0..20 {
            if let Some(out) = self.bridge_call(&call).await {
                let failed = serde_json::from_str::<Vec<Value>>(&out).map(|v| v.len()).unwrap_or(0);
                if failed > 0 {
                    crate::trace::log(format!("bridge: {failed} moves, pins or groups could not be restored: {out}"));
                }
                return failed;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        crate::trace::log("bridge: the session bridge extension is not available; tab moves, pins and groups were not restored");
        left
    }

    /// 지금 창의 그룹을 저장 모양(그룹 목록, 탭 → 그룹 번호)으로. 잠금을 쥔 채 부른다.
    pub(crate) fn groups_of_window(st: &crate::controller::State, tabs: &[&crate::tabs::Tab]) -> (Vec<SavedGroup>, Vec<Option<usize>>) {
        let mut ids: Vec<(usize, i64)> = Vec::new();
        for t in tabs {
            if let Some(g) = st.tab_group.get(&t.id) {
                if let Some(slot) = st.group_slot.get(g) {
                    if !ids.iter().any(|(_, x)| x == g) {
                        ids.push((*slot, *g));
                    }
                }
            }
        }
        ids.sort();
        let groups: Vec<SavedGroup> = ids
            .iter()
            .map(|(_, g)| st.groups.get(g).map(|b| SavedGroup { title: b.title.clone(), color: b.color.clone(), collapsed: b.collapsed }).unwrap_or_default())
            .collect();
        let per_tab = tabs.iter().map(|t| st.tab_group.get(&t.id).and_then(|g| ids.iter().position(|(_, x)| x == g))).collect();
        (groups, per_tab)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(target: &str, window: i64, index: i64, group: i64) -> BridgeTab {
        BridgeTab { target: target.into(), window, index, pinned: false, group, audible: Some(false) }
    }

    const MIN: u64 = 60_000;

    /// 기록은 탭이 최근 소리를 낸 증거만 답한다: 소리를 본 적이 없거나(읽기를 막 시작했거나 읽기가 끊긴 사이 포함) 오래전이면 증거가 없다.
    #[test]
    fn a_tab_sounded_recently_only_with_positive_evidence() {
        let t0 = 1_000 * MIN;
        let mut log = AudibleLog::default();
        assert!(!log.sounded_within("a", t0, 10 * MIN), "nothing read yet is no evidence of sound");
        log.note(Vec::<&str>::new(), t0);
        assert!(!log.sounded_within("a", t0, 10 * MIN), "a silent reading is no evidence of sound");
        log.note(["b"], t0 + 3 * MIN);
        assert!(log.sounded_within("b", t0 + 11 * MIN, 10 * MIN), "b made sound 8 minutes ago");
        assert!(!log.sounded_within("b", t0 + 13 * MIN, 10 * MIN), "b's sound is 10 minutes old");
        assert!(!log.sounded_within("a", t0 + 11 * MIN, 10 * MIN));
        // 늦게 도착한 옛 읽기가 더 새 증거를 지우지 않는다
        log.note(["b"], t0 + MIN);
        assert!(log.sounded_within("b", t0 + 12 * MIN, 10 * MIN));
        log.forget("b");
        assert!(!log.sounded_within("b", t0 + 4 * MIN, 10 * MIN));
    }

    /// 핀·그룹을 읽는 확장 답에 실린 소리 상태: 이 필드가 없던 판의 스크립트 답은 소리 상태를 읽은 것으로 치지 않는다.
    #[test]
    fn the_state_answer_carries_audible_only_from_this_version_of_the_script() {
        let new: BridgeState = serde_json::from_str(r#"{"tabs":[{"target":"T","window":1,"index":0,"pinned":false,"group":-1,"audible":true}],"groups":[]}"#).unwrap();
        assert_eq!(new.tabs[0].audible, Some(true));
        let old: BridgeState = serde_json::from_str(r#"{"tabs":[{"target":"T","window":1,"index":0,"pinned":false,"group":-1}],"groups":[]}"#).unwrap();
        assert_eq!(old.tabs[0].audible, None);
    }

    #[test]
    fn group_slots_count_per_window_in_strip_order() {
        let s = BridgeState { tabs: vec![tab("a", 1, 3, 20), tab("b", 1, 0, 10), tab("c", 1, 1, 10), tab("d", 2, 0, 30), tab("e", 1, 2, -1)], groups: vec![] };
        let slots = group_slots(&s);
        assert_eq!(slots.get(&10), Some(&0));
        assert_eq!(slots.get(&20), Some(&1));
        assert_eq!(slots.get(&30), Some(&0), "another window counts from zero");
        assert_eq!(slots.get(&-1), None);
    }

    #[test]
    fn the_bundled_extension_is_complete() {
        // 확장 id는 manifest의 `key`(공개 키)의 SHA-256 앞 16바이트를 a-p로 옮긴 것이다: 통합 시험이 실제로 올라온 서비스 워커 주소의 id와 `EXTENSION_ID`를 견준다.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("bridge-ext");
        assert!(extension_dir_ok(&dir));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(v["manifest_version"], 3);
        assert!(v["key"].as_str().is_some_and(|k| k.len() > 300));
        let perms: Vec<&str> = v["permissions"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        // sessions·history: 메뉴 막대의 방문 기록 메뉴(최근에 닫은 탭·최근 방문)를 채운다(`history_menu`)
        // bookmarks: 북마크 동기화(`bookmark_tree`·`bookmark_apply`는 사용자가 그 종류를 켤 때만 불린다. `bookmark_seq`는 켜기 전에도 확장이 답하는지 보려고 불리고, 변경 횟수만 읽는다)
        assert_eq!(perms, ["tabs", "tabGroups", "debugger", "sessions", "history", "bookmarks"], "the extension asks for nothing else");
    }
}
