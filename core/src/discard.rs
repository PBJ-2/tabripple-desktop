//! 동결 화면 탭의 렌더러 버리기. 동결 화면은 스크립트가 없는 정적 페이지지만 탭마다 렌더러 프로세스가 하나씩 남는다(약 30MB).
//! 보이지 않는 동결 화면 탭은 크로미움의 탭 버리기(`chrome.tabs.discard`, 크롬 메모리 절약 모드가 쓰는 것과 같은 길)에 맡겨 렌더러를 없앤다:
//! 탭 줄에는 제목·아이콘·주소가 그대로 남고, 탭을 다시 보면 크로미움이 같은 복사본 화면을 곧바로 불러온다. 되살림은 그 뒤 평소처럼 돈다.
//!
//! - **길**: CDP에는 탭을 버리는 명령이 없고, 크롬 안에서 그 일을 여는 것은 확장 API 하나다. 앱 번들의 작은 확장(`bridge-ext`, `tabs`·`debugger` 권한)의
//!   서비스 워커에 CDP로 붙어 `chrome.tabs.discard`를 부른다(`bridge`와 같은 확장). 확장이 올라와 있지 않으면 아무것도 하지 않고 동결 화면 탭은 렌더러를 그대로 둔다.
//! - **대상 id가 바뀐다**: 버리면 크로미움이 탭의 화면(WebContents)을 새 것으로 바꿔 끼워 CDP 대상 id가 바뀌고 옛 대상은 사라진다(주소·제목·기록은 그대로).
//!   컨트롤러의 상태는 대상 id로 짝지어 있으므로, 새 대상이 나타나면 옛 id의 탭 상태를 새 id로 옮긴다(`take_over`). 옛 대상이 사라지는 이벤트가
//!   새 대상보다 먼저 와도 탭이 닫힌 것으로 처리하지 않는다(`defer_gone`).
//! - **탭의 것은 새 id로 따라간다**: 뒤로/앞으로 가기 기록·브라우저 문맥·탭 그룹·읽던 위치(`FrozenRt::resume`)도 새 id로 옮기고, 에이전트에게는 (옛 id, 새 id)를 알려
//!   작업공간 소속·주인·붙들기·지금 탭을 옮기게 한다(`Controller::list_tabs_synced`). 옛 id를 쥔 호출은 `follow_rekey`로 새 id에 이어진다.
//! - **버리지 않는 탭**: 보이는 탭, 되살리는 중이거나 동결하는 중인 탭, 에이전트가 쓰는 중인 탭, 개발자 도구가 열린 탭, 세션 복원 중인 앱. 버리지 못하면(크로미움이 거절) 잠시 뒤 다시 해 본다.
//! - **맡은 뒤에도 다시 확인한다**: 창 이름 확인·확장 서비스 워커 띄우기를 하는 사이 탭이 되살려지거나 에이전트가 쓰기 시작할 수 있다. 명령을 보내기 직전(`gate_discard`)에
//!   같은 동결 화면인지·아직 버려도 되는지 다시 보고, 확장도 탭의 주소가 맡은 때와 같을 때만 버린다. 되살림은 아직 보내지 않았으면 버리기를 거두고, 이미 보냈으면 결과를 기다려 새 id에서 이어 간다(`settle_discard`).
use crate::controller::{Inner, State};
use crate::frozen_url;
use crate::util::now_ms;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// 번들 확장의 id(`bridge::EXTENSION_ID`와 같다: 확장 `manifest.json`의 `key`에서 정해진다).
pub const EXTENSION_ID: &str = "kmfghkclmlfegabnijlfihjdicpgmffl";

/// 동결 화면 탭이 보이지 않게 된 지 이만큼은 지나야 버린다. 탭을 빠르게 넘겨 보는 동안 화면을 다시 불러오지 않게 하는 말미다.
const HIDDEN_FOR_MS: u64 = 2_000;
/// 버리지 못한 탭을 다시 해 보기까지.
const RETRY_MS: u64 = 5_000;
/// 확장 서비스 워커를 찾지 못했을 때 다시 찾아보기까지.
const EXTENSION_RETRY_MS: u64 = 30_000;
/// 버리라고 시킨 뒤 새 대상이 나타나기를 기다리는 최대 시간.
const NEW_TARGET_PATIENCE: Duration = Duration::from_secs(8);
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// 대상 id가 바뀐 탭을 이만큼까지 기억한다(`State::renamed`·`rekey_queue`).
const RENAMED_KEPT: usize = 256;
/// 닫힌 탭의 id를 이만큼까지 기억한다(`State::closed_tabs`). 탭은 id가 바뀌는 것보다 훨씬 자주 닫히므로 더 길게 둔다.
const CLOSED_KEPT: usize = 1024;
/// 버려진 탭을 되살리려 할 때 크로미움이 화면을 다시 불러오기를 기다리는 최대 시간.
const WAKE_PATIENCE: Duration = Duration::from_secs(10);

/// 확장 서비스 워커에서 돌리는 식: 아직 버려진 채로 있는 탭들의 대상 id.
/// 돌려주는 값: `still`은 아직 렌더러가 없는 탭, `active`는 그 가운데 탭 줄에서 활성인 탭, `idle`은 활성인 탭 가운데 크로미움이 아직 불러오기를 시작하지 않은 탭
/// (`status`가 `loading`이 아니다. 크로미움이 스스로 불러오는 중이면 다시 불러오라고 하지 않는다)이다.
const STILL_DISCARDED: &str = "(async () => { const [tabs, targets] = await Promise.all([chrome.tabs.query({ discarded: true }), chrome.debugger.getTargets()]); const gone = new Map(tabs.map((t) => [t.id, t])); const mine = targets.filter((t) => t.type === 'page' && gone.has(t.tabId)); const act = mine.filter((t) => gone.get(t.tabId).active); return JSON.stringify({ still: mine.map((t) => t.id), active: act.map((t) => t.id), idle: act.filter((t) => gone.get(t.tabId).status !== 'loading').map((t) => t.id) }); })()";
/// 활성인데도 이만큼 지나도록 불러와지지 않으면 직접 다시 불러오게 한다. 크로미움은 버려진 탭을 "창이 맨 앞에 있는 채로 활성이 될 때" 불러오는 것으로 보여,
/// 앱이 뒤에 있거나 사용자가 보지 않는 창(에이전트 작업공간)에서 활성이 된 탭은 스스로 불러오지 않는다(가상 디스플레이 시험에서 확인).
/// 창 이름(`window.name`)이 있는 탭을 다시 살펴보기까지: 이름은 렌더러와 함께 사라지는데 되돌릴 길이 없다.
const NAMED_RETRY_MS: u64 = 10 * 60_000;
const KICK_AFTER: Duration = Duration::from_millis(100);
/// 같은 탭을 다시 불러오게 한 뒤 다시 하기까지의 최소 간격.
const KICK_GAP_MS: u64 = 500;
/// 사용자가 버려진 탭을 눌렀는지 살피는 간격.
const WATCH_EVERY: Duration = Duration::from_millis(100);

/// 버리게 하는 중인 탭.
pub struct Discarding {
    /// 버리기 전 탭 주소(동결 화면 주소). 버려도 같다: 새 대상을 옛 탭의 자리로 알아보는 단서다.
    pub url: String,
    /// 확장이 알려 준 새 대상 id. 아직 모르면 None(이벤트가 먼저 오면 주소로 알아본다).
    pub new: Option<String>,
    /// 옛 대상이 사라졌다는 이벤트가 먼저 왔다.
    pub gone: bool,
    /// 사용자가 복사본을 저장 위치에서 옮겨 두었으면 그 자리(새 화면이 거기서 이어지도록 `FrozenRt::resume`으로 넘긴다).
    pub resume: Option<(i64, i64)>,
    /// 버리기 직전에 재 보니 사용자가 저장 위치에 있었다(`resume`이 None인 까닭이 "모른다"가 아니라 "옮기지 않았다"이다). 재지 못했거나 창 크기가 달라 잴 수 없었으면 거짓.
    pub at_home: bool,
    /// 맡은 때의 동결 화면의 복사본 id와 에이전트 사용 횟수(`State::lease_gen`). 보내기 직전에 같은 문서인지 가르는 기준이다.
    pub copy: String,
    pub lease: u64,
    /// 되살림이 끼어들어 그만두라고 했다.
    pub cancelled: bool,
    /// 버리라는 명령을 확장에 보냈다. 보낸 뒤에는 거둘 수 없어 되살림은 결과를 기다린다(`settle_discard`).
    pub sent: bool,
}

/// 확장 서비스 워커에서 돌리는 식. 대상 id로 크롬 탭 번호를 찾아 버리고, 새 탭 번호의 대상 id를 돌려준다.
/// 그 대상이 아직 `expected` 주소(맡은 때의 동결 화면)일 때만 버린다: 보내는 사이 되살림이 다른 문서로 옮겼으면 버리지 않는다.
fn discard_script(target: &str, expected: &str) -> String {
    format!(
        r#"(async () => {{
  const target = {target};
  const expected = {expected};
  const find = (list, pred) => list.find((t) => t.type === 'page' && t.tabId !== undefined && pred(t));
  const me = find(await chrome.debugger.getTargets(), (t) => t.id === target);
  if (!me) return JSON.stringify({{ ok: false, err: 'no tab for the target' }});
  if (me.url !== expected) return JSON.stringify({{ ok: false, err: 'the tab moved on from the frozen screen' }});
  try {{
    const tab = await chrome.tabs.discard(me.tabId);
    if (!tab || !tab.discarded) return JSON.stringify({{ ok: false, err: 'the browser did not discard the tab' }});
    const now = find(await chrome.debugger.getTargets(), (t) => t.tabId === tab.id);
    return JSON.stringify({{ ok: true, target: now ? now.id : null }});
  }} catch (e) {{
    return JSON.stringify({{ ok: false, err: String(e && e.message || e) }});
  }}
}})()"#,
        target = Value::String(target.to_string()),
        expected = Value::String(expected.to_string())
    )
}

fn mv<V>(map: &mut HashMap<String, V>, old: &str, new: &str) {
    if let Some(v) = map.remove(old) {
        map.insert(new.to_string(), v);
    }
}

fn rekey_pane_readings(cache: &mut HashMap<(String, String), crate::session::PaneReadings>, old: &str, new: &str) {
    // A tab may have readings for several copies in its history. Other tabs can share those copies.
    let moved: Vec<_> = cache.extract_if(|(id, _), _| id == old).collect();
    for ((_, copy), rows) in moved {
        cache.insert((new.to_owned(), copy), rows);
    }
}

impl Inner {
    /// 주기 작업: 버릴 때가 된 동결 화면 탭을 하나씩 버린다.
    pub(crate) async fn discard_tick(self: &Arc<Self>) {
        // 다시 불러와진 탭에 세션을 붙인다(설정을 끈 뒤에도 이미 버려진 탭은 깨워야 한다)
        self.wake_discarded().await;
        let s = self.settings();
        let ready = !s.restore_session || self.session_ready.load(std::sync::atomic::Ordering::SeqCst);
        if !s.discard_frozen || !ready || self.session.is_closed() {
            return;
        }
        // 다음에 열릴 가능성이 큰 탭이 이미 버려졌으면 렌더러를 다시 살려 둔다
        self.rewarm_next().await;
        // 한 번에 하나: 새 대상은 주소로 옛 탭을 알아보므로 같은 주소의 탭 둘을 함께 버리지 않는다
        for _ in 0..32 {
            let Some(id) = self.claim_discard() else { return };
            if !self.discard(&id).await {
                return;
            }
        }
    }

    /// 지금 버릴 동결 화면 탭 하나를 맡는다(진행 중인 버리기가 있으면 None).
    pub(crate) fn claim_discard(&self) -> Option<String> {
        let now = now_ms();
        let never = self.settings().never_freeze;
        let mut st = self.st.lock().unwrap();
        let st = &mut *st;
        if !st.discarding.is_empty() || st.discard_ext_retry > now {
            return None;
        }
        // 받는 중인 파일이 있으면 그 탭은 버리지 않는다. 어느 탭인지 모르는 내려받기는 어느 탭에서든 시작했을 수 있어 모두 미룬다.
        let known = |f: &Option<String>| f.as_deref().is_some_and(|f| st.tabs.contains(f));
        if st.downloads.values().any(|f| !known(f)) {
            return None;
        }
        let downloading: Vec<String> = st.downloads.values().flatten().cloned().collect();
        let carried = self.carried_tabs();
        self.refresh_keep_next(st);
        let mut seen = Vec::new();
        let mut pick = None;
        for t in st.tabs.list() {
            if !self.discardable(st, &t, &carried, &never) || downloading.contains(&t.id) {
                continue;
            }
            seen.push(t.id.clone());
            let since = *st.discard_since.entry(t.id.clone()).or_insert(now);
            let quiet = now.saturating_sub(since) >= HIDDEN_FOR_MS && now.saturating_sub(t.last_active) >= HIDDEN_FOR_MS;
            if quiet && pick.is_none() && st.discard_retry.get(&t.id).is_none_or(|r| *r <= now) {
                pick = Some((t.id.clone(), t.url.clone()));
            }
        }
        st.discard_since.retain(|id, _| seen.contains(id));
        let (id, url) = pick?;
        let copy = st.frozen.get(&id).map(|f| f.copy.clone()).unwrap_or_default();
        let lease = st.lease_gen.get(&id).copied().unwrap_or(0);
        st.discarding.insert(id.clone(), Discarding { url, new: None, gone: false, resume: None, at_home: false, copy, lease, cancelled: false, sent: false });
        Some(id)
    }

    /// 복원이 못 열어 세션에 이어 적는 탭들의 대상 id(탭 표(`st`)를 쥔 채 불러도 된다: `carried` 머리말의 잠금 순서).
    fn carried_tabs(&self) -> Vec<String> {
        self.carried.lock().unwrap().iter().filter_map(|c| c.tid.clone()).collect()
    }

    /// 이 동결 화면 탭을 지금 버려도 되는가(받는 중인 파일은 따로 본다). 맡을 때와 버리라는 명령을 보내기 직전에 같은 기준으로 본다.
    /// 에이전트가 쓰는 중인 탭(`mark_busy`)은 버리지 않는다: 에이전트의 호출이 곧 되살릴 탭이다.
    /// 재우지 않기(탭 하나에 켠 것, 원래 주소가 `never` 목록에 든 사이트)인 동결 화면은 버리지 않는다(`exempt_skip`).
    fn discardable(&self, st: &State, t: &crate::tabs::Tab, carried: &[String], never: &[String]) -> bool {
        frozen_url::is_frozen(self.base(), &t.url)
            && st.frozen.contains_key(&t.id)
            // 아무도 보지 않는 에이전트 작업공간의 보던 탭도 버린다: 동결 화면이 그 창에 보여도 사용자가 보는 화면이 아니다
            && (!t.visible || self.unattended(&t.id))
            && !t.devtools
            && self.exempt_skip(st, t, never).is_none()
            && !t.audible
            && !t.capturing
            && !st.discarded.contains(&t.id)
            && !st.freezing.contains(&t.id)
            && !st.reviving.contains(&t.id)
            && !st.reviving_to.contains(&t.id)
            && !st.restoring.contains(&t.id)
            && !st.private.contains(&t.id)
            && !st.busy_at(&t.id, now_ms())
            && !carried.contains(&t.id)
            // 다음에 열릴 가능성이 큰 탭은 렌더러를 살려 둔다(다시 볼 때 흰 화면이 비치지 않게: `warm`)
            && !st.keep_next.contains(&t.id)
    }

    /// 버리라는 명령을 보내기 직전의 마지막 확인. 맡은 뒤 비동기 일(창 이름 확인, 확장 서비스 워커 띄우기)이 끝나는 사이 탭이 되살려졌거나
    /// 에이전트가 쓰기 시작했거나 사용자가 보기 시작했을 수 있다. 같은 동결 화면이고 아직 버려도 되면, 되살림이 알아보도록 `sent`를 적고
    /// 확장이 대조할 주소를 돌려준다. 확인과 `sent`는 한 잠금 안에서 하므로 되살림은 이 둘 중 하나만 본다: 먼저면 여기서 그만두고, 나중이면 결과를 기다린다.
    fn gate_discard(&self, id: &str, reading: Option<Option<(i64, i64)>>) -> Option<String> {
        let carried = self.carried_tabs();
        let never = self.settings().never_freeze;
        let mut st = self.st.lock().unwrap();
        let st = &mut *st;
        self.refresh_keep_next(st);
        let d = st.discarding.get(id)?;
        let t = st.tabs.get(id)?;
        let known = |f: &Option<String>| f.as_deref().is_some_and(|f| st.tabs.contains(f));
        let same_screen = t.url == d.url && st.frozen.get(id).is_some_and(|f| f.copy == d.copy) && st.lease_gen.get(id).copied().unwrap_or(0) == d.lease;
        let downloading = st.downloads.values().any(|f| !known(f) || f.as_deref() == Some(id));
        if d.cancelled || !same_screen || downloading || !self.discardable(st, t, &carried, &never) {
            return None;
        }
        let d = st.discarding.get_mut(id)?;
        d.sent = true;
        d.resume = reading.flatten();
        d.at_home = reading == Some(None);
        Some(d.url.clone())
    }

    /// 되살림이 시작됐다: 버리기가 아직 명령을 보내지 않았으면 그만두게 하고 돌아온다. 이미 보냈으면 크로미움이 탭의 화면을 바꿔 끼우기를 기다렸다가
    /// 그 탭이 이어진 새 대상 id를 돌려준다(옛 대상에서 일하면 곧 사라지는 화면을 되살리게 된다).
    pub(crate) async fn settle_discard(&self, id: &str) -> String {
        let pending = self.st.lock().unwrap().discarding.get_mut(id).map(|d| {
            d.cancelled = true;
            d.sent
        });
        if pending == Some(true) {
            let end = std::time::Instant::now() + NEW_TARGET_PATIENCE + CALL_TIMEOUT + Duration::from_secs(1);
            while std::time::Instant::now() < end && self.st.lock().unwrap().discarding.contains_key(id) {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        self.follow_rekey(id)
    }

    /// 대상 id가 바뀐 탭이면 지금 id. 아니면 그대로(`State::renamed`).
    pub(crate) fn follow_rekey(&self, id: &str) -> String {
        let st = self.st.lock().unwrap();
        let mut cur = id;
        for _ in 0..8 {
            if st.tabs.contains(cur) {
                break;
            }
            // (클라이언트는 id를 소문자로 줄 수도 있다)
            match st.renamed.iter().rev().find(|(old, _)| old.eq_ignore_ascii_case(cur)) {
                Some((_, new)) => cur = new,
                None => break,
            }
        }
        cur.to_string()
    }

    /// `follow_rekey`의 앞부분 판: 대상 id가 바뀐 탭 중 옛 id가 `prefix`로 시작하는 것이 하나뿐이면 그 탭의 지금 id.
    /// 명령줄은 탭 id를 앞 8자리로 보여 주고 앞부분으로 부르게 하므로, 그 앞부분도 바뀐 뒤의 탭으로 이어져야 한다.
    /// 앞부분이 다른 탭도 가리킬 수 있었으면 고르지 않는다(None): 지금 있는 탭(보이지 않는 탭도)의 id, 다른 탭의 옛 id, 닫힌 탭의 id 중 하나라도 겹치면.
    /// (바뀐 탭 B의 앞부분이 그 뒤 살아 있는 탭 A를 가리켰다가 A가 닫히면, 같은 앞부분이 B로 이어져 엉뚱한 탭을 다루게 된다.)
    pub(crate) fn follow_rekey_prefix(&self, prefix: &str) -> Option<String> {
        let q = prefix.to_ascii_lowercase();
        let hit = |id: &str| id.to_ascii_lowercase().starts_with(&q);
        let (old, live, closed) = {
            let st = self.st.lock().unwrap();
            let old: std::collections::HashSet<String> = st.renamed.iter().filter(|(o, _)| hit(o)).map(|(o, _)| o.clone()).collect();
            let live: std::collections::HashSet<String> = st.tabs.list().into_iter().map(|t| t.id).filter(|id| hit(id)).collect();
            (old, live, st.closed_tabs.iter().any(|id| hit(id)))
        };
        if old.is_empty() || closed {
            return None;
        }
        // 같은 탭이 여러 번 바뀌었으면 옛 id 여럿이 같은 지금 id로 이어진다: 그것은 한 탭이다
        let mut now: std::collections::HashSet<String> = old.iter().map(|o| self.follow_rekey(o)).collect();
        now.extend(live);
        match now.len() {
            1 => now.into_iter().next(),
            _ => None,
        }
    }

    /// 맡은 탭을 버린다. 크로미움이 버렸고 새 대상으로 이어졌으면 true. 확장이 없어 시도조차 못 했으면 false(이번 주기는 그만둔다).
    pub(crate) async fn discard(self: &Arc<Self>, id: &str) -> bool {
        let t0 = std::time::Instant::now();
        // 읽던 위치: 버리면 새 화면은 위에서부터 그려진다. 사용자가 복사본을 옮겨 읽었으면 그 자리를 적어 두었다가 되돌린다(보내기 직전에 `Discarding`에 적는다)
        let reading = self.reading_position(id).await;
        // 창 이름은 렌더러와 함께 사라진다(크롬의 메모리 절약도 그렇다). 이름을 쓰는 페이지(옛 방식의 창 간 통신)는 버리지 않고 복사본으로 둔다.
        if self.window_named(id).await {
            crate::trace::log(format!("discard {id}: not discarded (the page set window.name, which a discard would lose)"));
            self.st.lock().unwrap().discard_retry.insert(id.to_string(), now_ms() + NAMED_RETRY_MS);
            self.finish_discard(id, false);
            return true;
        }
        let result = self.discard_call(id, reading).await;
        let proceed = match result {
            Ok(new) => {
                if let Some(d) = self.st.lock().unwrap().discarding.get_mut(id) {
                    d.new = new;
                }
                // 새 대상이 나타나 상태가 옮겨지면(`take_over`) 이 표시가 빠진다
                let end = std::time::Instant::now() + NEW_TARGET_PATIENCE;
                while std::time::Instant::now() < end && self.st.lock().unwrap().discarding.contains_key(id) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                let left = self.st.lock().unwrap().discarding.contains_key(id);
                if left {
                    crate::trace::log(format!("discard {id}: the browser discarded the tab but no replacement target appeared"));
                    self.finish_discard(id, true);
                } else {
                    crate::trace::log(format!("discard {id}: done in {} ms", t0.elapsed().as_millis()));
                }
                true
            }
            Err(Failure::NoExtension) => {
                self.st.lock().unwrap().discard_ext_retry = now_ms() + EXTENSION_RETRY_MS;
                self.finish_discard(id, false);
                false
            }
            Err(Failure::Refused(why)) => {
                crate::trace::log(format!("discard {id}: not discarded ({why})"));
                self.st.lock().unwrap().discard_retry.insert(id.to_string(), now_ms() + RETRY_MS);
                self.finish_discard(id, false);
                true
            }
            // 맡은 뒤 탭이 달라졌다(되살려졌다, 에이전트가 쓴다, 사용자가 본다): 명령은 보내지 않았다. 탭은 그 사정이 끝나면 다시 맡는다
            Err(Failure::Changed) => {
                crate::trace::log(format!("discard {id}: not discarded (the tab changed after it was picked)"));
                self.finish_discard(id, false);
                true
            }
        };
        proceed
    }

    /// 버리기를 마친다(표시를 지운다). 새 대상이 끝내 나타나지 않았고 옛 대상이 사라졌다는 이벤트를 미뤄 뒀다면 이제 탭이 닫힌 것으로 처리한다.
    fn finish_discard(self: &Arc<Self>, id: &str, replaced: bool) {
        let gone = self.st.lock().unwrap().discarding.remove(id).is_some_and(|d| d.gone);
        if gone {
            self.on_target_gone(id);
        } else if replaced {
            // 이벤트가 오지 않았다: 옛 대상이 아직 있으면 다음 주기에 다시 살핀다
            self.st.lock().unwrap().discard_retry.insert(id.to_string(), now_ms() + RETRY_MS);
        }
    }

    /// 사용자가 복사본을 저장 위치에서 옮겨 읽은 자리: 옮겼으면 Some(Some(자리)), 저장 위치에 있으면 Some(None), 알 수 없으면 None
    /// (재지 못했다, 저장 위치를 아직 모른다, 뷰포트가 달라 위치가 잘렸을 수 있다). 되살림이 옮겼는지 가르는 기준과 같다(`do_revive`).
    /// 알 수 없는 것을 저장 위치로 치면 주기마다 본 마지막 읽던 자리(`FrozenRt::seen`)를 지운다(`rekey_state`).
    async fn reading_position(&self, id: &str) -> Option<Option<(i64, i64)>> {
        let (session, home) = {
            let st = self.st.lock().unwrap();
            (st.session_of_tab.get(id)?.clone(), st.frozen.get(id)?.home?)
        };
        let m = tokio::time::timeout(CALL_TIMEOUT, crate::page::metrics(&self.cdp, &session, id)).await.ok()?.ok()?;
        if m.vw != home.vw || m.vh != home.vh {
            return None;
        }
        let tol = crate::revive::POS_TOLERANCE;
        Some(((m.x - home.x).abs() > tol || (m.y - home.y).abs() > tol).then_some((m.x, m.y)))
    }

    /// 이 탭의 문서가 창 이름을 갖고 있는가. 알 수 없으면 없다고 본다.
    async fn window_named(&self, id: &str) -> bool {
        let Ok(sess) = self.session_of(id) else { return false };
        let r = tokio::time::timeout(CALL_TIMEOUT, crate::page::eval_top(&self.cdp, &sess, id, "window.name")).await;
        matches!(r, Ok(Ok(Value::String(ref s))) if !s.is_empty())
    }

    async fn discard_call(&self, id: &str, reading: Option<Option<(i64, i64)>>) -> Result<Option<String>, Failure> {
        let sess = self.discard_session().await.ok_or(Failure::NoExtension)?;
        // 여기까지 오는 사이(창 이름 확인, 확장 서비스 워커 띄우기) 탭이 달라졌을 수 있다: 보내기 직전에 다시 확인하고, 이 아래로는 기다림 없이 보낸다
        let expected = self.gate_discard(id, reading).ok_or(Failure::Changed)?;
        let params = json!({ "expression": discard_script(id, &expected), "awaitPromise": true, "returnByValue": true });
        let r = tokio::time::timeout(CALL_TIMEOUT, self.cdp.page(&sess, "Runtime.evaluate", params)).await;
        let value = match r {
            Ok(Ok(v)) if v.get("exceptionDetails").is_none() => v.pointer("/result/value").and_then(Value::as_str).map(String::from),
            Ok(Ok(v)) => {
                let why = v.pointer("/exceptionDetails/exception/description").and_then(Value::as_str).unwrap_or("script error");
                return Err(self.discard_failed(why).await);
            }
            Ok(Err(e)) => return Err(self.discard_failed(&e.to_string()).await),
            Err(_) => return Err(self.discard_failed("timed out").await),
        };
        let v: Value = value.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(v.get("target").and_then(Value::as_str).map(String::from))
        } else {
            Err(Failure::Refused(v.get("err").and_then(Value::as_str).unwrap_or("no answer").to_string()))
        }
    }

    /// 확장과의 통화가 실패했다: 세션을 떼고 잊어 다음에 다시 붙게 한다.
    async fn discard_failed(&self, why: &str) -> Failure {
        self.drop_discard_session().await;
        Failure::Refused(why.chars().take(160).collect())
    }

    /// 확장 서비스 워커에 붙은 세션을 떼고 잊는다. 잊기만 하면 DevTools 세션이 붙은 채 남고, 서비스 워커에 붙어 있으면 앱이 끝나는 것을 가로막을 수 있다.
    pub(crate) async fn drop_discard_session(&self) {
        let sess = self.st.lock().unwrap().discard_sess.take();
        if let Some(sess) = sess {
            let _ = self.cdp.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
        }
    }

    /// 번들 확장 서비스 워커의 CDP 세션. 없으면 대상을 찾아 붙는다. 확장이 올라와 있지 않으면 None.
    /// 붙는 일은 한 번에 하나만 한다(`discard_attach`): 겹쳐 붙으면 한쪽 세션이 어디에도 적히지 못해 떼어 내지 못한다.
    /// 앱이 끝나는 중에는 새로 붙지 않고, 붙는 사이 끝나기 시작했으면 곧바로 뗀다(`bridge_session`과 같다).
    pub(crate) async fn discard_session(&self) -> Option<String> {
        if let Some(s) = self.st.lock().unwrap().discard_sess.clone() {
            return Some(s);
        }
        let _one = self.discard_attach.lock().await;
        if let Some(s) = self.st.lock().unwrap().discard_sess.clone() {
            return Some(s);
        }
        if self.session.is_closed() {
            return None;
        }
        let prefix = format!("chrome-extension://{EXTENSION_ID}/");
        let find = || async {
            let r = self.cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "service_worker" }] })).await.ok()?;
            let id = r.get("targetInfos")?.as_array()?.iter().find(|i| i.get("url").and_then(Value::as_str).is_some_and(|u| u.starts_with(&prefix)))?.get("targetId")?.as_str()?.to_string();
            Some(id)
        };
        let worker = match find().await {
            Some(w) => w,
            None => {
                // 서비스 워커는 30초쯤 아무 일이 없으면 스스로 멈춘다: 아무 탭의 세션에서 다시 띄운다
                self.start_extension_worker().await?;
                find().await?
            }
        };
        let a = self.cdp.browser("Target.attachToTarget", json!({ "targetId": worker, "flatten": true })).await.ok()?;
        let sess = a.get("sessionId")?.as_str()?.to_string();
        self.st.lock().unwrap().discard_sess = Some(sess.clone());
        // 붙는 사이 앱이 끝나기 시작했다: 붙어 있지 않게 곧바로 뗀다
        if self.session.is_closed() {
            self.drop_discard_session().await;
            return None;
        }
        crate::trace::log("discard: attached to the bridge extension");
        Some(sess)
    }

    /// 멈춘 확장 서비스 워커를 다시 띄운다. CDP의 `ServiceWorker` 도메인은 붙어 있는 아무 탭의 세션에서나 부를 수 있다. 확장이 로드돼 있지 않으면 None.
    async fn start_extension_worker(&self) -> Option<()> {
        let sess = {
            let st = self.st.lock().unwrap();
            // 시크릿 탭은 다른 저장소를 쓰므로 고르지 않는다
            st.session_of_tab.iter().find(|(id, _)| st.tabs.contains(id) && !st.discarded.contains(*id) && !st.private.contains(*id)).map(|(_, s)| s.clone())?
        };
        let scope = json!({ "scopeURL": format!("chrome-extension://{EXTENSION_ID}/") });
        self.cdp.page(&sess, "ServiceWorker.enable", json!({})).await.ok()?;
        self.cdp.page(&sess, "ServiceWorker.startWorker", scope).await.ok()?;
        // 서비스 워커 대상이 나타나기를 잠시 기다린다
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let r = self.cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "service_worker" }] })).await.ok()?;
            let prefix = format!("chrome-extension://{EXTENSION_ID}/");
            if r.get("targetInfos").and_then(Value::as_array).is_some_and(|a| a.iter().any(|i| i.get("url").and_then(Value::as_str).is_some_and(|u| u.starts_with(&prefix)))) {
                return Some(());
            }
        }
        None
    }

    /// 옛 대상이 사라졌다는 이벤트가 왔다. 그 탭을 버리게 하는 중이면 닫힌 것으로 처리하지 않고 true(새 대상이 이어받는다).
    pub(crate) fn defer_gone(&self, id: &str) -> bool {
        match self.st.lock().unwrap().discarding.get_mut(id) {
            Some(d) => {
                d.gone = true;
                true
            }
            None => false,
        }
    }

    /// 새 대상(`new`)이 나타났다. 버리게 하는 중인 탭의 자리를 이어받는 것이면 그 탭의 상태를 새 대상으로 옮기고 true.
    /// 잠금(`st`)을 쥔 채 부른다.
    pub(crate) fn take_over(&self, st: &mut State, new: &str, url: &str) -> bool {
        if st.discarding.is_empty() || st.tabs.contains(new) {
            return false;
        }
        let Some(old) = st.discarding.iter().find(|(_, d)| d.new.as_deref() == Some(new) || (d.new.is_none() && d.url == url)).map(|(old, _)| old.clone()) else {
            return false;
        };
        crate::trace::log(format!("discard {old}: the tab continues as {new}"));
        self.rekey(st, &old, new);
        true
    }

    /// 탭의 상태를 옛 대상 id에서 새 대상 id로 옮긴다(`rekey_state`). 복사본의 주인과 복원이 못 연 탭 표시, 화면 찍기 잠금도 새 id로 따라간다.
    pub(crate) fn rekey(&self, st: &mut State, old: &str, new: &str) {
        rekey_state(st, old, new);
        // Same order as reading_tick and saved_tab: st first, then the pane cache.
        rekey_pane_readings(&mut self.session.pane_readings.lock().unwrap(), old, new);
        // 옛 id를 쥔 쪽이 새 id로 이어 가도록 남긴다(되살림은 `follow_rekey`, 에이전트는 `Controller::list_tabs_synced`)
        st.renamed.push_back((old.to_string(), new.to_string()));
        while st.renamed.len() > RENAMED_KEPT {
            st.renamed.pop_front();
        }
        st.rekey_queue.push((old.to_string(), new.to_string()));
        if st.rekey_queue.len() > RENAMED_KEPT {
            let extra = st.rekey_queue.len() - RENAMED_KEPT;
            st.rekey_queue.drain(..extra);
        }
        self.capture_locks.forget(old);
        self.store.retarget(old, new);
        for c in self.carried.lock().unwrap().iter_mut().filter(|c| c.tid.as_deref() == Some(old)) {
            c.tid = Some(new.to_string());
        }
    }


    /// 아직 버려진 채로 있는(렌더러가 없는) 탭들의 대상 id. 확장이 없거나 통화가 실패하면 None.
    async fn still_discarded(&self) -> Option<StillDiscarded> {
        let sess = self.discard_session().await?;
        let params = json!({ "expression": STILL_DISCARDED, "awaitPromise": true, "returnByValue": true });
        let r = tokio::time::timeout(CALL_TIMEOUT, self.cdp.page(&sess, "Runtime.evaluate", params)).await;
        let text = match r {
            Ok(Ok(v)) if v.get("exceptionDetails").is_none() => v.pointer("/result/value").and_then(Value::as_str).map(String::from),
            _ => {
                self.discard_failed("still_discarded").await;
                None
            }
        }?;
        let v: Value = serde_json::from_str(&text).ok()?;
        let set = |key: &str| v.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        Some(StillDiscarded { still: set("still"), active: set("active"), idle: set("idle") })
    }

    /// 크로미움에게 이 탭의 화면을 다시 불러오게 한다(`chrome.tabs.reload`: 버려진 탭도 다시 불러온다).
    pub(crate) async fn reload_tab(&self, id: &str) {
        let script = format!(
            "(async () => {{ const t = (await chrome.debugger.getTargets()).find((x) => x.id === {} && x.tabId !== undefined); if (t) await chrome.tabs.reload(t.tabId); return 'ok'; }})()",
            Value::String(id.to_string())
        );
        if let Some(sess) = self.discard_session().await {
            let params = json!({ "expression": script, "awaitPromise": true, "returnByValue": true });
            let _ = tokio::time::timeout(CALL_TIMEOUT, self.cdp.page(&sess, "Runtime.evaluate", params)).await;
        }
    }

    /// 버려진 탭 가운데 다시 불러와진(사용자가 다시 본) 탭에 세션을 붙인다. 주기 작업과 대상 정보가 바뀌는 이벤트에서 부른다.
    /// (붙이는 길이 되살림·보이기 처리와 서로 부르므로 상자에 담은 미래로 돌려준다.)
    pub(crate) fn wake_discarded(self: &Arc<Self>) -> BoxFuture<'static, ()> {
        let me = self.clone();
        Box::pin(async move {
            let ids: Vec<String> = {
                let st = me.st.lock().unwrap();
                st.discarded.iter().filter(|id| !st.waking.contains(*id) && !st.attaching.contains(*id)).cloned().collect()
            };
            if ids.is_empty() {
                return;
            }
            let Some(still) = me.still_discarded().await else {
                crate::trace::log("discard: could not ask the extension which tabs are still discarded");
                return;
            };
            // 활성인데 아직 렌더러가 없는 탭: 곧 불러와지는 중일 것이다. 잠시 뒤에도 그대로면 직접 불러오게 한다
            let stuck: Vec<String> = ids.iter().filter(|id| still.active.contains(*id)).cloned().collect();
            if !stuck.is_empty() {
                let fresh: Vec<String> = {
                    let mut st = me.st.lock().unwrap();
                    let now = now_ms();
                    let st = &mut *st;
                    stuck.into_iter().filter(|id| st.kick_at.get(id).is_none_or(|t| now.saturating_sub(*t) >= KICK_GAP_MS) && st.kicking.insert(id.clone())).collect()
                };
                {
                    let mut st = me.st.lock().unwrap();
                    let now = now_ms();
                    let State { kick_at, discarded, .. } = &mut *st;
                    for id in &fresh {
                        kick_at.insert(id.clone(), now);
                    }
                    kick_at.retain(|id, t| discarded.contains(id) || now.saturating_sub(*t) < KICK_GAP_MS);
                }
                if !fresh.is_empty() {
                    let me = me.clone();
                    // 곧바로: 크로미움이 불러오기를 시작하지 않은 채 활성이 된 탭은 기다릴 까닭이 없다(기다린 0.1초가 그대로 흰 화면이다). 이미 불러오는 중인 탭을 다시 불러오면
                    // 불러오기가 두 번이 되므로 `idle`인 탭만 한다. 나머지(불러오는 중이라 하는 탭, 곧바로를 끈 설정)는 잠시 뒤에도 그대로일 때 다시 불러온다
                    let at_once = me.settings().wake_at_once;
                    let (now, later): (Vec<String>, Vec<String>) = if at_once { fresh.into_iter().partition(|id| still.idle.contains(id)) } else { (Vec::new(), fresh) };
                    tokio::spawn(async move {
                        for id in &now {
                            crate::trace::log(format!("discard {id}: active without a renderer and not loading, reloading it at once"));
                            me.reload_tab(id).await;
                            me.st.lock().unwrap().kicking.remove(id);
                        }
                        if !later.is_empty() {
                            tokio::time::sleep(KICK_AFTER).await;
                            let again = me.still_discarded().await;
                            for id in &later {
                                if again.as_ref().is_some_and(|a| a.active.contains(id)) {
                                    crate::trace::log(format!("discard {id}: active but still without a renderer, reloading it"));
                                    me.reload_tab(id).await;
                                }
                                me.st.lock().unwrap().kicking.remove(id);
                            }
                        }
                        me.wake_discarded().await;
                    });
                }
            }
            for id in ids.into_iter().filter(|id| !still.still.contains(id)) {
                let me = me.clone();
                tokio::spawn(async move { me.attach_woken(&id).await });
            }
        })
    }

    /// 다시 불러와진 탭에 세션을 붙이고 버려진 탭 표시를 지운다. 붙이는 동안 같은 탭을 두 번 붙이지 않는다.
    async fn attach_woken(self: &Arc<Self>, id: &str) -> bool {
        {
            let mut st = self.st.lock().unwrap();
            if !st.discarded.contains(id) || st.attaching.contains(id) || !st.waking.insert(id.to_string()) {
                return false;
            }
        }
        let ok = self.attach(id).await.is_ok();
        let mut st = self.st.lock().unwrap();
        st.waking.remove(id);
        if ok {
            st.discarded.remove(id);
            st.discard_since.remove(id);
        } else {
            // 붙이지 못했다: 다음에 다시 해 볼 수 있게 붙는 중 표시를 푼다
            st.attaching.remove(id);
        }
        crate::trace::log(format!("discard {id}: woke up, attached {ok}"));
        ok
    }

    /// 버려진 탭이면 다시 불러와져 세션이 붙기를 기다린다. `load`이면 보이지 않는 탭도 크로미움이 불러오게 한다(에이전트·팝업이 되살리려 할 때).
    /// 버려진 탭이 아니거나 붙었으면 true.
    pub(crate) async fn ensure_live(self: &Arc<Self>, id: &str, load: bool) -> bool {
        if !self.st.lock().unwrap().discarded.contains(id) {
            return true;
        }
        if load {
            self.reload_tab(id).await;
        }
        let end = std::time::Instant::now() + WAKE_PATIENCE;
        while std::time::Instant::now() < end {
            {
                let st = self.st.lock().unwrap();
                if !st.discarded.contains(id) && st.session_of_tab.contains_key(id) {
                    return true;
                }
                if !st.tabs.contains(id) {
                    return false;
                }
            }
            // 버려진 채로 있지 않으면 붙는다(다른 곳에서 붙이는 중이면 끝나기를 기다린다)
            self.wake_discarded().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        !self.st.lock().unwrap().discarded.contains(id) && self.st.lock().unwrap().session_of_tab.contains_key(id)
    }

    /// 탭 줄에서 활성인 탭 가운데 버려진 탭이 있는가. 브라우저 쪽 탭 목록(`embedderData.tabActive`)만 보므로 확장을 부르지 않는다.
    async fn active_discarded(&self) -> bool {
        let urls: HashSet<String> = {
            let st = self.st.lock().unwrap();
            st.discarded.iter().filter_map(|id| st.tabs.get(id).map(|t| t.url.clone())).collect()
        };
        if urls.is_empty() {
            return false;
        }
        let Ok(r) = self.cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "tab" }] })).await else { return false };
        r.get("targetInfos").and_then(Value::as_array).is_some_and(|a| {
            a.iter().any(|i| i.pointer("/embedderData/tabActive").and_then(Value::as_bool) == Some(true) && i.get("url").and_then(Value::as_str).is_some_and(|u| urls.contains(u)))
        })
    }

    /// 사용자가 버려진 탭을 눌렀는지 0.25초마다 살핀다. 누르면 곧바로 크로미움이 화면을 불러오는지 보고(`wake_discarded`), 불러오지 않으면 불러오게 한다.
    /// 버려진 탭이 없으면 아무것도 하지 않는다.
    pub(crate) fn spawn_discard_watch(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(WATCH_EVERY).await;
                if !self.st.lock().unwrap().discarded.is_empty() && self.active_discarded().await {
                    self.wake_discarded().await;
                }
            }
        })
    }

    /// 자동 붙이기로 온 세션이 버려진 탭의 새 화면에 붙은 것이면 놓아 주고 true.
    pub(crate) async fn release_discarded(&self, id: &str, sess: &str) -> bool {
        {
            let mut st = self.st.lock().unwrap();
            if !st.discarded.contains(id) {
                return false;
            }
            st.attaching.remove(id);
        }
        let _ = self.cdp.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
        true
    }

    /// 탭이 닫혔다(`on_target_gone`): 버리기에 딸린 표시를 지운다.
    pub(crate) fn forget_discard(st: &mut State, id: &str) {
        st.discarded.remove(id);
        st.discard_since.remove(id);
        st.discard_retry.remove(id);
        st.keep_next.remove(id);
        st.rewarmed.remove(id);
        st.kick_at.remove(id);
    }
}

/// 정말 닫힌 탭의 id를 남긴다(`State::closed_tabs`, `CLOSED_KEPT`개까지). 잠금(`st`)을 쥔 채 부른다.
pub(crate) fn remember_closed(st: &mut State, id: &str) {
    st.closed_tabs.push_back(id.to_string());
    while st.closed_tabs.len() > CLOSED_KEPT {
        st.closed_tabs.pop_front();
    }
}

/// 탭의 상태를 옛 대상 id에서 새 대상 id로 옮긴다. 탭에 딸린 값(탭 표의 줄, 동결 상태, 쉬는 시간, 열린 팝업 같은 것)은 새 id로 따라가고,
/// 옛 화면에 붙었던 세션과 문서 기록은 옛 화면의 것이므로 옮기지 않는다(새 대상에 새로 붙는다). 새 대상은 버려진 탭으로 표시한다.
fn rekey_state(st: &mut State, old: &str, new: &str) {
    st.tabs.rename(old, new);
    mv(&mut st.busy, old, new);
    mv(&mut st.lease_gen, old, new);
    mv(&mut st.flying, old, new);
    mv(&mut st.shots, old, new);
    mv(&mut st.probes, old, new);
    mv(&mut st.skip, old, new);
    mv(&mut st.retry_after, old, new);
    mv(&mut st.revived_at, old, new);
    mv(&mut st.dwell_gen, old, new);
    mv(&mut st.nav_at, old, new);
    mv(&mut st.still, old, new);
    mv(&mut st.mem, old, new);
    mv(&mut st.notif_checked, old, new);
    mv(&mut st.notif_unknown, old, new);
    mv(&mut st.fails, old, new);
    mv(&mut st.live_tabs, old, new);
    mv(&mut st.live_reason, old, new);
    mv(&mut st.title_noise, old, new);
    mv(&mut st.unprobed, old, new);
    mv(&mut st.popups, old, new);
    // 복사본 단계에서 모은 입력은 옛 화면의 것이다(새 화면은 복사본을 다시 불러와 처음부터 받는다)
    st.cover.remove(old);
    // 뒤로/앞으로 가기 기록은 탭의 것이지 화면의 것이 아니다(크로미움이 버려도 탐색 기록은 그대로다): 읽어 둔 기록과 다시 읽을 표시를 따라 보낸다.
    // 버려진 탭은 세션이 없어 다시 읽지 못하므로, 옮기지 않으면 세션에 빈 기록이 저장된다
    mv(&mut st.history, old, new);
    // 브라우저 문맥과 탭 그룹도 탭의 것이다(새 대상은 이미 탭 표에 있어 새 탭으로 알려지지 않으므로 처음 알아낸 값을 다시 받지 못한다)
    mv(&mut st.ctx_kind, old, new);
    mv(&mut st.tab_ctx, old, new);
    mv(&mut st.tab_group, old, new);
    for opener in st.popups.values_mut().filter(|o| o.as_str() == old) {
        *opener = new.to_string();
    }
    for set in [&mut st.private, &mut st.no_session, &mut st.user_taken, &mut st.user_held, &mut st.window_check, &mut st.history_dirty, &mut st.history_built] {
        if set.remove(old) {
            set.insert(new.to_string());
        }
    }
    let (resume, at_home) = st.discarding.get(old).map(|d| (d.resume, d.at_home)).unwrap_or((None, false));
    if let Some(mut f) = st.frozen.remove(old) {
        // 새 화면은 위에서부터 보인다: 다시 불러오면 읽던 위치(없으면 저장 위치)로 다시 가야 한다.
        // 사용자가 옮기지 않은 채 다시 버려지는 탭은 지난번의 읽던 위치를 그대로 쥔다
        f.home = None;
        f.resume = resume.or(f.resume);
        // 버리기 직전에 잰 읽던 자리가 주기마다 본 자리(`seen`)보다 새롭다: 세션이 옛 자리를 적지 않게 그것으로 바꾸고, 저장 위치에 있었으면 지운다.
        // 재지 못했으면(창 크기가 달라졌다 등) 모르는 것이니 가장 새로 안 자리(`seen`)를 그대로 둔다
        if resume.is_some() {
            f.seen = resume;
        } else if at_home {
            f.seen = None;
        }
        st.frozen.insert(new.to_string(), f);
    }
    // 옛 화면에 붙은 세션과 문서 기록은 없어졌다
    if let Some(sess) = st.session_of_tab.remove(old) {
        st.tab_of_session.remove(&sess);
    }
    st.child_sessions.retain(|_, t| t != old);
    let State { child_sessions, child_frames, child_hooks_late, tab_of_session, unload_dialogs, ignore_next_unload_open, page_enabled, dialogs, .. } = &mut *st;
    child_frames.retain(|sess, _| child_sessions.contains_key(sess));
    child_hooks_late.retain(|sess| child_sessions.contains_key(sess));
    unload_dialogs.retain(|sess| tab_of_session.contains_key(sess));
    ignore_next_unload_open.retain(|sess| tab_of_session.contains_key(sess));
    page_enabled.retain(|sess| tab_of_session.contains_key(sess));
    dialogs.retain(|sess| tab_of_session.contains_key(sess));
    for id in [&mut st.attaching, &mut st.restoring, &mut st.waking, &mut st.kicking] {
        id.remove(old);
    }
    st.hooks_late.remove(old);
    st.docs.remove(old);
    st.cur_loader.remove(old);
    st.cur_url.remove(old);
    st.canvas_docs.remove(old);
    st.transfers.remove(old);
    st.writes.remove(old);
    st.frame_no_store.retain(|(t, _), _| t != old);
    st.uncertain.remove(old);
    // 버린 탭의 문서는 사라졌다: 그 문서의 캡처도 함께 끝났다
    st.capture_requests.remove(old);
    st.worker_sessions.retain(|_, tab| tab != old);
    st.unload_prompted.remove(old);
    st.hidden_activity.remove(old);
    st.restore.remove(old);
    st.discarding.remove(old);
    st.discard_since.remove(old);
    st.discard_retry.remove(old);
    st.discarded.insert(new.to_string());
}

/// 확장이 알려 주는 버려진 탭의 상태(대상 id 모음).
struct StillDiscarded {
    still: HashSet<String>,
    active: HashSet<String>,
    /// 활성이고 크로미움이 아직 불러오기를 시작하지 않은 탭.
    idle: HashSet<String>,
}

enum Failure {
    /// 번들 확장 서비스 워커가 없다.
    NoExtension,
    /// 크로미움이 버리지 않았다(활성 탭 등) 또는 통화가 실패했다.
    Refused(String),
    /// 맡은 뒤 탭이 달라져 명령을 보내지 않았다.
    Changed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_carries_the_target_as_a_json_string() {
        let s = discard_script(r#"A"B\C"#, "tabripple://frozen/x");
        assert!(s.contains(r#"const target = "A\"B\\C";"#), "{s}");
        assert!(s.contains(r#"const expected = "tabripple://frozen/x";"#) && s.contains("me.url !== expected"), "the script checks the document it was meant for: {s}");
        assert!(s.contains("chrome.tabs.discard"));
    }

    /// 버릴 때 사용자가 저장 위치에 있었으면(잰 읽던 자리가 없다) 주기마다 본 옛 자리(`seen`)는 지운다: 세션이 그 옛 자리를 적지 않는다.
    #[test]
    fn a_discard_at_the_saved_position_drops_an_older_reading_sample() {
        use crate::controller::FrozenRt;
        let mut st = State::default();
        st.tabs.upsert("old", "tabripple://frozen/c1?u=x", "t", None, 1);
        st.frozen.insert("old".into(), FrozenRt { copy: "c1".into(), home: None, lazy: false, orig: None, mem: None, resume: None, seen: Some((0, 300)) });
        st.discarding.insert("old".into(), Discarding { url: "u".into(), new: None, gone: true, resume: None, at_home: true, copy: "c1".into(), lease: 0, cancelled: false, sent: true });
        rekey_state(&mut st, "old", "new");
        let f = st.frozen.get("new").unwrap();
        assert_eq!((f.seen, f.resume), (None, None));
        // 재지 못했으면(창 크기가 달라 잴 수 없었다) 모르는 것이다: 가장 새로 안 자리를 지우지 않는다
        let mut st = State::default();
        st.tabs.upsert("old", "tabripple://frozen/c1?u=x", "t", None, 1);
        st.frozen.insert("old".into(), FrozenRt { copy: "c1".into(), home: None, lazy: false, orig: None, mem: None, resume: None, seen: Some((0, 300)) });
        st.discarding.insert("old".into(), Discarding { url: "u".into(), new: None, gone: true, resume: None, at_home: false, copy: "c1".into(), lease: 0, cancelled: false, sent: true });
        rekey_state(&mut st, "old", "new");
        assert_eq!(st.frozen.get("new").unwrap().seen, Some((0, 300)), "an unknown measurement kept the newest known reading position");
    }

    #[test]
    fn rekey_moves_the_tab_state_and_drops_what_belonged_to_the_old_screen() {
        use crate::controller::{FrozenRt, Home};
        let mut st = State::default();
        st.tabs.upsert("old", "tabripple://frozen/c1?u=x", "t", None, 1);
        st.tabs.upsert("pop", "https://p.com/", "p", Some("old"), 1);
        st.frozen.insert("old".into(), FrozenRt { copy: "c1".into(), home: Some(Home { x: 1, y: 2, vw: 3, vh: 4 }), lazy: false, orig: None, mem: None, resume: None, seen: Some((0, 300)) });
        st.revived_at.insert("old".into(), 5);
        st.skip.insert("old".into(), crate::policy::Skip::Busy);
        st.popups.insert("pop".into(), "old".into());
        st.session_of_tab.insert("old".into(), "S1".into());
        st.tab_of_session.insert("S1".into(), "old".into());
        st.docs.insert("old".into(), Vec::new());
        st.attaching.insert("old".into());
        st.discarding.insert("old".into(), Discarding { url: "u".into(), new: None, gone: true, resume: Some((0, 700)), at_home: false, copy: "c1".into(), lease: 0, cancelled: false, sent: true });
        st.discard_since.insert("old".into(), 9);
        st.history.insert("old".into(), (vec![crate::session::SavedNav { url: "u".into(), title: String::new(), post: false }; 2], 1));
        st.history_dirty.insert("old".into());
        st.history_built.insert("old".into());
        st.tab_ctx.insert("old".into(), Some("ctx".into()));
        st.ctx_kind.insert("old".into(), crate::doc::CtxKind::Regular);
        st.tab_group.insert("old".into(), 4);

        rekey_state(&mut st, "old", "new");

        assert_eq!(st.history.get("new").map(|h| (h.0.len(), h.1)), Some((2, 1)), "the back/forward history follows the tab");
        assert!(!st.history.contains_key("old") && st.history_dirty.contains("new") && st.history_built.contains("new"));
        assert!(st.tab_ctx.contains_key("new") && st.ctx_kind.contains_key("new") && st.tab_group.get("new") == Some(&4));

        assert!(st.tabs.contains("new") && !st.tabs.contains("old"));
        assert_eq!(st.tabs.get("pop").unwrap().opener.as_deref(), Some("new"));
        let f = st.frozen.get("new").expect("frozen state follows the tab");
        assert!(f.copy == "c1" && f.home.is_none(), "the new screen starts at the top again");
        assert_eq!(f.resume, Some((0, 700)), "and goes back to where the user stopped reading");
        assert_eq!(f.seen, Some((0, 700)), "the position measured at the discard replaces an older periodic sample (the session saves it)");
        assert!(!st.frozen.contains_key("old"));
        assert_eq!(st.revived_at.get("new"), Some(&5));
        assert!(st.skip.contains_key("new"));
        assert_eq!(st.popups.get("pop").map(String::as_str), Some("new"));
        assert!(st.session_of_tab.is_empty() && st.tab_of_session.is_empty(), "the old session is gone");
        assert!(st.docs.is_empty() && st.attaching.is_empty() && st.discarding.is_empty() && st.discard_since.is_empty());
        assert!(st.discarded.contains("new"));
    }

    #[test]
    fn discard_moves_pane_readings_for_this_tab_only() {
        let mut cache = HashMap::new();
        for (tab, copy, y) in [("old", "c1", 300), ("old", "c2", 600), ("other", "c1", 900)] {
            cache.insert((tab.to_owned(), copy.to_owned()), vec![("#pane".into(), 5, y)]);
        }
        rekey_pane_readings(&mut cache, "old", "new");
        assert_eq!(cache.len(), 3);
        for (tab, copy, y) in [("new", "c1", 300), ("new", "c2", 600), ("other", "c1", 900)] {
            assert_eq!(cache[&(tab.into(), copy.into())], [("#pane".into(), 5, y)]);
        }
    }

    #[test]
    fn mv_moves_a_value_to_the_new_key() {
        let mut m: HashMap<String, u32> = HashMap::new();
        m.insert("a".into(), 1);
        mv(&mut m, "a", "b");
        assert_eq!(m.get("b"), Some(&1));
        assert!(!m.contains_key("a"));
        mv(&mut m, "none", "c");
        assert!(!m.contains_key("c"));
    }
}
