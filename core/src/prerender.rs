//! 미리 그리는 페이지(prerender, 추측 규칙 `speculationrules`·주소창 예측)와 그 활성화.
//!
//! 크로미움은 미리 그리는 페이지를 `type == "page"`인 대상으로 알린다(`subtype == "prerender"`). 탭이 아니므로 탭 표에 올리지 않는다:
//! 올리면 사용자도 에이전트도 모르는 탭이 생기고, 그 대상이 사라질 때 닫힌 탭으로 보인다.
//! 사용자가 그 주소로 가면 미리 그린 페이지가 탭이 된다(활성화): 그 대상의 `subtype`이 없어지고, 탭의 옛 대상은 사라진다.
//! 두 이벤트의 순서는 정해져 있지 않다. 어느 쪽이 먼저 와도 탭은 닫히지 않고 새 대상 id로 이어진다(`Inner::swap_target`, 렌더러 버리기와 같은 길).
//! - 옛 대상이 먼저 사라지면: 같은 브라우저 문맥에 미리 그리는 페이지가 있을 때만 닫힘 처리를 `SWAP_WAIT_MS` 동안 미룬다(`swap_wait`).
//! - 활성화가 먼저 오면: 새 대상을 탭 표에 올리지 않고 옛 대상이 사라지기를 같은 시간 기다린다(`activated`). 오지 않으면 새 탭으로 올린다.
use crate::controller::{Inner, State};
use crate::util::now_ms;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// 옛 대상과 활성화된 미리 그린 대상을 짝짓기를 기다리는 시간(ms).
pub const SWAP_WAIT_MS: u64 = 1500;

/// 탭이 아닌 페이지 대상의 `subtype`(미리 그리기, 예전의 portal, 펜스 프레임).
const NOT_TABS: &[&str] = &["prerender", "portal", "fenced_frame", "fencedframe", "fenced-frame"];

/// 대상 정보가 탭(사용자에게 보이는 페이지)인가: `type == "page"`이고 탭이 아닌 `subtype`(`prerender` 등)이 아니다.
pub fn is_tab_target(info: &Value) -> bool {
    info.get("type").and_then(Value::as_str) == Some("page") && !is_hidden_page(info)
}

/// 탭이 아닌 페이지 대상(미리 그리는 페이지 등)인가.
pub fn is_hidden_page(info: &Value) -> bool {
    info.get("type").and_then(Value::as_str) == Some("page") && info.get("subtype").and_then(Value::as_str).is_some_and(|s| NOT_TABS.contains(&s))
}

fn ctx_of(info: &Value) -> Option<String> {
    info.get("browserContextId").and_then(Value::as_str).map(String::from)
}

/// 알려진 미리 그리는 페이지.
#[derive(Clone, Debug, Default)]
pub struct Prerender {
    pub ctx: Option<String>,
    /// 그 페이지를 미리 그리게 한 탭(탭 세션의 자동 붙이기로 알았을 때만).
    pub tab: Option<String>,
}

/// 사라졌지만 닫힘 처리를 미룬 탭.
#[derive(Clone, Debug)]
pub struct SwapWait {
    pub ctx: Option<String>,
    pub at_ms: u64,
}

/// 탭이 된 미리 그린 페이지(옛 탭이 사라지기를 기다린다).
#[derive(Clone, Debug)]
pub struct Activated {
    pub info: Value,
    pub ctx: Option<String>,
    /// 그 페이지를 미리 그리게 한 탭(알면).
    pub tab: Option<String>,
    pub at_ms: u64,
}

/// 두 문맥이 같다고 볼 수 있는가(어느 쪽이든 모르면 같다고 본다).
fn same_ctx(a: &Option<String>, b: &Option<String>) -> bool {
    a.is_none() || b.is_none() || a == b
}

impl Inner {
    /// 탭 하나의 브라우저 문맥 id(대상 정보가 알려 준 값).
    fn tab_ctx_of(st: &State, id: &str) -> Option<String> {
        st.tab_ctx.get(id).cloned().flatten()
    }

    /// 대상 정보 이벤트를 미리 그리기 쪽에서 먼저 본다. 이 이벤트를 다 처리했으면(탭 표가 볼 일이 없으면) true.
    pub(crate) fn note_prerender(self: &Arc<Self>, info: &Value) -> bool {
        let Some(id) = info.get("targetId").and_then(Value::as_str) else { return false };
        let mut st = self.st.lock().unwrap();
        if is_hidden_page(info) {
            // 이미 탭인 대상이 미리 그리기로 바뀌지는 않는다: 탭이면 그대로 둔다
            if st.tabs.contains(id) {
                return false;
            }
            st.prerenders.entry(id.to_string()).or_default().ctx = ctx_of(info);
            return true;
        }
        if let Some(a) = st.activated.get_mut(id) {
            // 짝을 기다리는 동안 주소·제목이 바뀌었다: 마지막 정보를 쥔다
            a.info = info.clone();
            return true;
        }
        let Some(pr) = st.prerenders.remove(id) else { return false };
        // 미리 그린 페이지가 탭이 됐다. 옛 탭이 이미 사라져 기다리는 중이면 지금 이어 준다
        let ctx = ctx_of(info).or(pr.ctx.clone());
        let old = pick_waiting(&st, &ctx, pr.tab.as_deref());
        if let Some(old) = old {
            st.swap_wait.remove(&old);
            self.swap_target(&mut st, &old, id);
            drop(st);
            self.spawn_attach_swapped(id);
            return false;
        }
        st.activated.insert(id.to_string(), Activated { info: info.clone(), ctx, tab: pr.tab, at_ms: now_ms() });
        drop(st);
        crate::trace::log(format!("prerender {id}: activated; waiting for the tab it replaces"));
        let (me, id) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(SWAP_WAIT_MS)).await;
            let a = me.st.lock().unwrap().activated.remove(&id);
            // 이어받을 탭이 사라지지 않았다: 새 탭으로 올린다
            if let Some(a) = a {
                crate::trace::log(format!("prerender {id}: no tab went away; it is a new tab"));
                me.on_target_info(&a.info);
            }
        });
        true
    }

    /// 대상이 사라졌다는 이벤트를 미리 그리기 쪽에서 먼저 본다. 다 처리했으면 true(닫힌 탭으로 처리하지 않는다).
    pub(crate) fn prerender_gone(self: &Arc<Self>, id: &str) -> bool {
        let mut st = self.st.lock().unwrap();
        // 탭이 되지 못하고 버려진 미리 그리기
        if st.prerenders.remove(id).is_some() || st.activated.remove(id).is_some() {
            return true;
        }
        if !st.tabs.contains(id) {
            return false;
        }
        let ctx = Self::tab_ctx_of(&st, id);
        // 이 탭을 이어받을, 이미 탭이 된 미리 그린 페이지가 기다리고 있다
        let new = st
            .activated
            .iter()
            .filter(|(_, a)| a.tab.as_deref().is_none_or(|t| t == id) && same_ctx(&a.ctx, &ctx))
            .max_by_key(|(_, a)| (a.tab.is_some(), a.at_ms))
            .map(|(k, _)| k.clone());
        if let Some(new) = new {
            let a = st.activated.remove(&new).expect("picked above");
            self.swap_target(&mut st, id, &new);
            drop(st);
            // 새 대상의 주소·제목을 탭 표에 올리고(이미 같은 탭이다) 붙인다
            self.on_target_info(&a.info);
            self.spawn_attach_swapped(&new);
            return true;
        }
        // 같은 문맥에 미리 그리는 페이지가 있으면 그것이 곧 이 탭을 이어받을 수 있다: 닫힘 처리를 잠시 미룬다
        let candidate = st.prerenders.iter().any(|(_, p)| p.tab.as_deref().is_none_or(|t| t == id) && same_ctx(&p.ctx, &ctx));
        if !candidate {
            return false;
        }
        st.swap_wait.insert(id.to_string(), SwapWait { ctx, at_ms: now_ms() });
        drop(st);
        let (me, id) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(SWAP_WAIT_MS)).await;
            let still = me.st.lock().unwrap().swap_wait.remove(&id).is_some();
            if still {
                me.on_target_gone(&id);
            }
        });
        true
    }

    /// 탭 세션의 자동 붙이기로 온 미리 그리는 페이지: 어느 탭이 그리게 했는지 적어 둔다.
    pub(crate) fn note_prerender_owner(&self, info: &Value, tab: &str) {
        let Some(id) = info.get("targetId").and_then(Value::as_str) else { return };
        let mut st = self.st.lock().unwrap();
        if st.tabs.contains(id) {
            return;
        }
        let p = st.prerenders.entry(id.to_string()).or_default();
        p.tab = Some(tab.to_string());
        if p.ctx.is_none() {
            p.ctx = ctx_of(info);
        }
    }

    /// 탭의 대상이 `old`에서 활성화된 미리 그린 페이지 `new`로 바뀌었다: 렌더러 버리기와 같이 탭의 상태를 새 id로 옮긴다(`rekey`).
    /// 버리기와 달리 새 대상에는 렌더러가 있다: 버려진 탭으로 적지 않고 다시 붙인다(`spawn_attach_swapped`).
    pub(crate) fn swap_target(&self, st: &mut State, old: &str, new: &str) {
        crate::trace::log(format!("prerender: the tab {old} continues as {new}"));
        self.rekey(st, old, new);
        st.discarded.remove(new);
        st.attaching.remove(new);
    }

    fn spawn_attach_swapped(self: &Arc<Self>, id: &str) {
        let (me, id) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            let _ = me.attach(&id).await;
        });
    }
}

/// 사라져 기다리는 탭 가운데 이 미리 그린 페이지가 이어받을 탭: 그리게 한 탭을 알면 그 탭만, 모르면 같은 문맥에서 가장 최근에 사라진 탭.
fn pick_waiting(st: &State, ctx: &Option<String>, tab: Option<&str>) -> Option<String> {
    if let Some(t) = tab {
        return st.swap_wait.contains_key(t).then(|| t.to_string());
    }
    st.swap_wait.iter().filter(|(_, w)| same_ctx(&w.ctx, ctx)).max_by_key(|(_, w)| w.at_ms).map(|(k, _)| k.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prerender_targets_are_not_tabs() {
        assert!(is_tab_target(&json!({ "type": "page", "targetId": "A" })));
        assert!(is_tab_target(&json!({ "type": "page", "subtype": "", "targetId": "A" })));
        assert!(!is_tab_target(&json!({ "type": "page", "subtype": "prerender", "targetId": "A" })));
        assert!(!is_tab_target(&json!({ "type": "page", "subtype": "portal", "targetId": "A" })));
        assert!(!is_tab_target(&json!({ "type": "iframe", "targetId": "A" })));
        assert!(is_hidden_page(&json!({ "type": "page", "subtype": "prerender" })));
        assert!(!is_hidden_page(&json!({ "type": "iframe", "subtype": "prerender" })));
    }

    use crate::controller::Controller;
    use crate::fakebrowser::FakeBrowser;
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;
    use std::time::Instant;

    /// 붙은 탭 `T1`(일반 페이지) 하나가 있는 가짜 브라우저와 컨트롤러.
    async fn rig() -> (FakeBrowser, Controller) {
        let (fb, link) = FakeBrowser::new();
        fb.add_page("T1", "https://site.test/a", "A");
        let data = std::env::temp_dir().join(format!("trcore-prerender-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = Settings { data_dir: data, auto: false, grace_ms: 0, tick_ms: 600_000, prewarm_after_ms: 0, keep_next_copies: 0, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "T1" && t.attached)).await, "T1 attached");
        (fb, ctl)
    }

    async fn until(f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        f()
    }

    fn ids(ctl: &Controller) -> Vec<String> {
        let mut v: Vec<String> = ctl.list_tabs().into_iter().map(|t| t.id).collect();
        v.sort();
        v
    }

    /// 옛 대상이 먼저 사라지고 미리 그린 페이지가 뒤에 탭이 된다: 탭은 닫히지 않고 새 id로 이어진다(에이전트가 가져갈 바뀐 id도 남는다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_activated_prerender_continues_the_tab_when_the_old_target_goes_first() {
        let (fb, ctl) = rig().await;
        fb.prerender("P1", "https://site.test/b");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(ids(&ctl), ["T1"], "a prerendering page is not a tab");
        fb.destroyed("T1");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(ids(&ctl), ["T1"], "the tab is not closed while a prerender may take it over");
        fb.activate("P1", "B");
        assert!(until(|| ids(&ctl) == ["P1"]).await, "the tab continues as P1: {:?}", ids(&ctl));
        let (tabs, renamed) = ctl.list_tabs_synced();
        assert_eq!(renamed, [("T1".to_string(), "P1".to_string())]);
        assert_eq!(tabs[0].url, "https://site.test/b");
        assert!(!ctl.was_closed("T1"), "an id swap is not a close");
        assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "P1" && t.attached)).await, "the new target is attached");
        assert_eq!(ctl.current_id("T1"), "P1");
    }

    /// 활성화가 먼저 오고 옛 대상이 뒤에 사라진다: 그 사이 새 대상은 따로 탭으로 보이지 않고, 옛 탭이 새 id로 이어진다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_activated_prerender_continues_the_tab_when_activation_comes_first() {
        let (fb, ctl) = rig().await;
        fb.prerender("P2", "https://site.test/c");
        tokio::time::sleep(Duration::from_millis(100)).await;
        fb.activate("P2", "C");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(ids(&ctl), ["T1"], "no second tab appears while the swap is pending");
        fb.destroyed("T1");
        assert!(until(|| ids(&ctl) == ["P2"]).await, "{:?}", ids(&ctl));
        assert_eq!(ctl.list_tabs_synced().1, [("T1".to_string(), "P2".to_string())]);
        assert!(!ctl.was_closed("T1"));
        assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "P2" && t.attached && t.title == "C")).await);
    }

    /// 버려진 미리 그리기는 아무 탭에도 영향이 없고, 미리 그리는 페이지가 있을 때 닫힌 탭은 잠시 뒤 정말 닫힌다.
    /// 짝이 없이 탭이 된 미리 그린 페이지는 잠시 뒤 새 탭이 된다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_prerenders_and_real_closes_are_left_alone() {
        let (fb, ctl) = rig().await;
        fb.prerender("P3", "https://site.test/d");
        fb.destroyed("P3");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(ids(&ctl), ["T1"]);
        assert!(ctl.list_tabs_synced().1.is_empty());
        // 미리 그리는 페이지가 있는 채 탭이 정말 닫혔다
        fb.created("T2", "https://site.test/e", "E");
        assert!(until(|| ids(&ctl) == ["T1", "T2"]).await);
        fb.prerender("P4", "https://site.test/f");
        tokio::time::sleep(Duration::from_millis(100)).await;
        fb.destroyed("T2");
        tokio::time::sleep(Duration::from_millis(SWAP_WAIT_MS + 400)).await;
        assert_eq!(ids(&ctl), ["T1"], "the closed tab is gone after the wait");
        assert!(ctl.was_closed("T2"));
        // 이어받을 탭 없이 활성화된 미리 그리기: 새 탭이 된다
        fb.activate("P4", "F");
        tokio::time::sleep(Duration::from_millis(SWAP_WAIT_MS + 400)).await;
        assert_eq!(ids(&ctl), ["P4", "T1"]);
        assert!(ctl.list_tabs_synced().1.is_empty(), "nothing was renamed");
    }
}
