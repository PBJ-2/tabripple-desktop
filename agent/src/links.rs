//! 에이전트 탭에서 누른 가운데·Cmd+클릭(새 탭에서 열기)을 앱이 가로채 만드는 길.
//!
//! 크로미움은 이렇게 연 탭에 `openerId`를 주지 않는다. 주소나 시각으로 새 탭의 출발 탭을 짐작하면 같은 주소를 거의 동시에 연 사용자의 탭을
//! 작업공간의 탭으로 오인하거나 그 반대가 되므로 짐작하지 않는다. 대신 앱이 출발 탭의 주인을 보고(`link_owner`), 에이전트 쪽 출발 탭이면
//! 크롬의 열기를 취소하고 `open_link`로 직접 만든다: 출발 탭과 같은 창에 새 탭을 만들어 그 순간 같은 주인의 탭으로 올리고(`own`), CDP로 이동시킨다.
//! 사용자 탭의 링크 열기는 이 길을 지나지 않는다(앱이 크롬에 그대로 맡긴다).
use crate::agent::{Agent, USER_WINDOW_KEY, until};
use crate::cdpx::call;
use crate::error::{Kind, Res, RpcError};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tabripple_core::TabView;

/// 페이지의 참조 주소 정책(`Referrer-Policy` 값)을 CDP `Page.navigate`의 `referrerPolicy` 이름으로 바꾼다. 빈 값은 크로미움의 기본 정책이다.
/// 모르는 값이면 None(그때는 참조 주소를 보내지 않는다).
pub(crate) fn cdp_referrer_policy(policy: &str) -> Option<&'static str> {
    Some(match policy.trim().to_ascii_lowercase().as_str() {
        "" => "strictOriginWhenCrossOrigin",
        "no-referrer" => "noReferrer",
        "no-referrer-when-downgrade" => "noReferrerWhenDowngrade",
        "origin" => "origin",
        "origin-when-cross-origin" => "originWhenCrossOrigin",
        "same-origin" => "sameOrigin",
        "strict-origin" => "strictOrigin",
        "strict-origin-when-cross-origin" => "strictOriginWhenCrossOrigin",
        "unsafe-url" => "unsafeUrl",
        _ => return None,
    })
}

/// 같은 주소를 가진 모든 링크의 참조 주소 정책을 모으는 식. 어느 링크가 눌렸는지는 이 콜백으로 알 수 없으므로 하나를 고르지 않고 전부 모은다.
/// 링크마다 `rel=noreferrer`이면 `no-referrer`, 아니면 자기 `referrerpolicy`, 그것도 없으면 문서의 정책이다. 맞는 링크가 없으면 문서의 정책 하나다.
fn policy_probe(url: &str) -> String {
    format!(
        "(()=>{{const u={};const doc=document.referrerPolicy;const out=[];for(const a of document.querySelectorAll('a[href],area[href]')){{if(String(a.href)!==u)continue;\
const rel=(a.getAttribute('rel')||'').toLowerCase().split(/\\s+/);out.push(rel.includes('noreferrer')?'no-referrer':(a.referrerPolicy||doc))}}return out.length?out:[doc]}})()",
        Value::String(url.to_string())
    )
}

/// 참조 주소 정책을 엄격한 순서로 늘어놓은 것(앞일수록 엄격하다). 빈 값은 크로미움의 기본 정책이다.
const POLICY_STRICTNESS: [&str; 8] = [
    "no-referrer",
    "same-origin",
    "strict-origin",
    "origin",
    "strict-origin-when-cross-origin",
    "origin-when-cross-origin",
    "no-referrer-when-downgrade",
    "unsafe-url",
];

fn policy_rank(policy: &str) -> usize {
    let p = policy.trim().to_ascii_lowercase();
    let p = if p.is_empty() { "strict-origin-when-cross-origin" } else { p.as_str() };
    // 모르는 값은 참조 주소를 보내지 않는 쪽(`cdp_referrer_policy`가 None)과 같이 가장 엄격하게 본다
    POLICY_STRICTNESS.iter().position(|s| *s == p).unwrap_or(0)
}

/// 모은 정책들 중 가장 엄격한 것. 비었으면 빈 값(기본 정책).
fn strictest_policy(policies: &[String]) -> String {
    policies.iter().min_by_key(|p| policy_rank(p)).cloned().unwrap_or_default()
}

/// 장부에 있으면 그 주인, 없으면 `openerId`로 이은 출발 탭을 따라 올라가 장부의 탭을 만나면 그 주인(몇 겹이든, 고리에 갇히지 않게 16겹까지). 사용자 탭이면 None.
/// 사용자가 가져간 탭(`taken`)에서 끊는다: 그 탭과 그 탭이 연 탭은 처음에 작업공간 탭이 열었어도 사용자의 탭이다.
fn owner_through_openers(agent_tabs: &HashMap<String, Option<String>>, taken: &HashSet<String>, tabs: &[TabView], source: &str) -> Option<Option<String>> {
    let mut cur = source.to_string();
    for _ in 0..=16 {
        if let Some(owner) = agent_tabs.get(&cur) {
            return Some(owner.clone());
        }
        if taken.contains(&cur) {
            return None;
        }
        cur = tabs.iter().find(|t| t.id == cur).and_then(|t| t.opener.clone())?;
    }
    None
}

/// 크롬이 링크를 어디에 열려 했는가(`WindowOpenDisposition`의 이 길이 가로채는 것들).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// 앞에 나오는 새 탭
    ForegroundTab,
    /// 뒤에 두는 새 탭
    BackgroundTab,
    /// 새 창(Shift+클릭, 컨텍스트 메뉴의 "새 창에서 열기")
    Window,
}

impl LinkTarget {
    fn background(self) -> bool {
        self == LinkTarget::BackgroundTab
    }
}

impl Agent {
    /// 이 탭이 에이전트 쪽 탭이면 그 주인(작업공간 이름, 사용자 창에 연 에이전트 탭이면 None)을 `Some`으로 돌려준다. 사용자 탭이면 None.
    /// 장부에 없어도 `openerId`로 이은 출발 탭을 따라 올라가 에이전트 탭을 만나면 그 주인이다(팝업이 장부에 오르기 전의 틈).
    /// 창은 보지 않는다: 부모가 다른 창으로 옮겨졌어도 주인은 부모를 따른다. 사용자가 가져간 탭(`State::taken`)과 그 탭이 연 탭은 사용자 탭이다.
    pub fn link_owner(&self, source: &str) -> Option<Option<String>> {
        let st = self.state.lock().unwrap();
        owner_through_openers(&st.agent_tabs, &st.taken, &self.ctl.list_tabs(), source)
    }

    /// `source` 탭(주인 `owner`)이 `url`을 새 탭으로 열려 한다. 출발 탭과 같은 창에 새 탭을 만들어 곧바로 같은 주인의 에이전트 탭으로 올리고 `url`로 보낸다.
    /// `referrer`는 링크를 누른 문서의 주소다: 참조 주소 정책(링크의 `rel=noreferrer`·`referrerpolicy`, 없으면 문서의 정책)이 허락하는 만큼 Referer로 간다.
    /// `target`이 뒤 탭이면 새 탭을 뒤에 두고 출발 탭을 다시 앞으로 한다. 새 창이면 주인의 브라우저 문맥(없으면 기본 문맥)에 새 창을 만들어 그 창의 첫 탭으로 연다.
    /// 만든 탭의 id를 돌려준다. 실패하면 만든 탭을 닫는다.
    /// 실패하면(주소 정책이 막았거나 탭을 만들지 못했다) 출발 탭에 알림을 남긴다: 에이전트가 그 탭을 다루는 다음 호출의 응답(`notice`)에서 왜 새 탭이 없는지 알 수 있다.
    pub async fn open_link(&self, source: &str, owner: Option<String>, url: &str, referrer: &str, target: LinkTarget) -> Res<String> {
        let r = self.open_link_inner(source, owner, url, referrer, target).await;
        if let Err(e) = &r {
            self.note_refused_link(source, url, e);
        }
        r
    }

    /// 새 탭으로 열려던 링크가 열리지 않았다는 알림을 출발 탭에 남긴다(같은 글은 한 번만).
    fn note_refused_link(&self, source: &str, url: &str, e: &RpcError) {
        let shown: String = url.chars().take(60).collect();
        let cut = if url.chars().count() > 60 { "…" } else { "" };
        let what = if e.kind == Kind::Denied { "refused it" } else { "could not open it" };
        let note = format!("blocked: the page tried to open {shown}{cut} in a new tab, and TabRipple {what} ({}). No tab was opened and this tab stays as it was. Do not try to work around this.", e.message);
        let mut st = self.state.lock().unwrap();
        let list = st.notices.entry(source.to_string()).or_default();
        if !list.contains(&note) {
            list.push(note);
        }
    }

    async fn open_link_inner(&self, source: &str, owner: Option<String>, url: &str, referrer: &str, target: LinkTarget) -> Res<String> {
        let settings = self.settings();
        let url = crate::urlcheck::check(url, &settings).map_err(RpcError::denied)?;
        // 출발 탭의 작업공간 한 번의 삶(id)을 지금 적어 둔다: 만들기 잠금을 기다리는 사이 그 작업공간이 끝났으면(같은 이름으로 다시 만들어졌어도) 그 작업공간에 열지 않는다
        let instance = owner.as_ref().and_then(|name| self.state.lock().unwrap().workspaces.get(name).map(|w| w.instance.clone()));
        let mut _creating = self.lock_creation(owner.as_deref().unwrap_or(USER_WINDOW_KEY)).await;
        let (owner, target, users) = match owner {
            Some(name) if instance.is_some() && self.state.lock().unwrap().workspaces.get(&name).map(|w| &w.instance) == instance.as_ref() => (Some(name), target, false),
            Some(_) => {
                // 작업공간이 끝났다(끝내기가 이 링크보다 먼저 잠금을 잡았다): 작업공간을 다시 만들지 않고, 사용자가 누른 링크이므로 사용자의 탭·창으로 보이게 연다.
                // 출발 탭이 남아 있으면(사용자 창에 있어 닫히지 않았다) 그 옆에, 없으면 새 창에 연다
                tabripple_core::trace::log("agent link open: the source workspace ended meanwhile; opening the link as the user's own tab");
                drop(_creating);
                _creating = self.lock_creation(USER_WINDOW_KEY).await;
                let target = if self.view(source).is_some() { target } else { LinkTarget::Window };
                (None, target, true)
            }
            None => (None, target, false),
        };
        let background = target.background();
        let ctx = match &owner {
            Some(name) => {
                let ctx = self.state.lock().unwrap().contexts.get(name).map(|c| c.id.clone());
                if ctx.is_none() && settings.isolated() {
                    return Err(RpcError::denied(format!("workspace {name:?} was opened in the user's own profile, and workspaces are now isolated (isolate_workspaces in agent.json)")));
                }
                ctx
            }
            None => None,
        };
        let sibling = if target == LinkTarget::Window { None } else { self.open_sibling(source).await? };
        let id = match sibling {
            Some(id) => id,
            // 새 창: 작업공간의 창이면 작업공간 창을 만드는 길(`create_window_tab`)과 같다: 숨긴 채 만들고 주인의 문맥에 열렸는지도 거기서 확인한다.
            // 사용자 창에 연 에이전트 탭의 링크라면 사용자가 직접 Shift+클릭한 새 창이라 크롬의 평소처럼 앞에 나온다
            None if target == LinkTarget::Window => match &owner {
                Some(name) => {
                    let (id, ws) = self.create_window_tab(name, ctx.as_deref()).await?;
                    // 작업공간이 아직 장부에 없으면(그 사이 끝났다) 이 창의 id로 올린다. 있으면 그 작업공간의 창 기록은 그대로 둔다
                    self.state.lock().unwrap().workspaces.entry(name.clone()).or_insert(ws);
                    id
                }
                None => {
                    let r = self.ctl.cdp().browser("Target.createTarget", json!({ "url": "about:blank", "newWindow": true })).await?;
                    let id = r.get("targetId").and_then(Value::as_str).map(String::from).ok_or_else(|| RpcError::failed("the browser did not return a tab id"))?;
                    until(10_000, || self.view(&id).is_some_and(|v| v.attached)).await;
                    id
                }
            },
            // 같은 창에 열 길이 없다(출발 탭이 얼었거나 앱이 그 탭을 모른다): 크롬이 고르는 창에 연다
            None => {
                let mut params = json!({ "url": "about:blank" });
                if let Some(c) = &ctx {
                    params["browserContextId"] = json!(c);
                }
                let r = self.ctl.cdp().browser("Target.createTarget", params).await?;
                let id = r.get("targetId").and_then(Value::as_str).map(String::from).ok_or_else(|| RpcError::failed("the browser did not return a tab id"))?;
                until(10_000, || self.view(&id).is_some_and(|v| v.attached)).await;
                id
            }
        };
        if owner.is_some() {
            self.verify_context(&id, ctx.as_deref()).await?;
            self.confirm_workspace_tab(&id).await?;
        }
        // 작업공간이 끝난 뒤에 연 링크는 사용자의 탭이다(에이전트 탭으로 올리지 않는다).
        if !users {
            let mut st = self.state.lock().unwrap();
            if st.taken.contains(&id) {
                return Err(RpcError::failed("the user moved the new tab into their own window"));
            }
            self.own(&mut st, &id, owner.clone());
            st.inherit_owner(&id, source);
        }
        self.touch(&id);
        let opened = self.navigate_link(source, &id, &url, referrer, background).await;
        if let Err(e) = opened {
            if owner.is_none() || self.confirm_workspace_tab(&id).await.is_ok() {
                let _ = self.ctl.close_quietly(&id).await;
            }
            return Err(e);
        }
        Ok(id)
    }

    async fn navigate_link(&self, source: &str, id: &str, url: &str, referrer: &str, background: bool) -> Res<()> {
        // 작업공간 탭은 그 창 안에서 고르기만 한다: 사용자가 열어 둔 작업공간 창이어도 앞으로 올리거나 앱을 활성화하지 않는다
        let pick = if background { source } else { id };
        if self.workspace_of_tab(pick).is_some() {
            let _ = self.select_workspace_tab(pick).await;
        } else if background {
            // 새 탭은 크롬이 앞으로 가져온다: 출발 탭을 다시 앞으로
            let _ = self.ctl.activate(source).await;
        } else {
            let _ = self.ctl.activate(id).await;
        }
        let policy = self.link_policy(source, url).await;
        let mut params = json!({ "url": url });
        if let (Some(policy), true) = (policy, referrer.starts_with("http://") || referrer.starts_with("https://")) {
            if policy != "noReferrer" {
                params["referrer"] = json!(referrer);
                params["referrerPolicy"] = json!(policy);
            }
        }
        until(6000, || self.ctl.session_of(id).is_ok()).await;
        let session = self.ctl.session_of(id)?;
        self.mark_before_navigation(id).await;
        if self.is_taken_tab(id) {
            return Err(RpcError::failed("the user moved the new tab into their own window"));
        }
        let r = call(self.ctl.cdp(), &session, "Page.navigate", params).await?;
        if let Some(e) = r.get("errorText").and_then(Value::as_str) {
            return Err(RpcError::failed(format!("opening the link failed: {e}")));
        }
        self.enforce_now(id).await;
        Ok(())
    }

    /// 눌린 링크의 참조 주소 정책(CDP 이름). 읽지 못하면 크로미움의 기본 정책이다.
    async fn link_policy(&self, source: &str, url: &str) -> Option<&'static str> {
        let default = cdp_referrer_policy("");
        let Ok(session) = self.ctl.session_of(source) else { return default };
        let params = json!({ "expression": policy_probe(url), "returnByValue": true, "silent": true });
        let r = tokio::time::timeout(Duration::from_secs(2), call(self.ctl.cdp(), &session, "Runtime.evaluate", params)).await;
        match r {
            Ok(Ok(v)) => match v.pointer("/result/value").and_then(Value::as_array) {
                Some(list) => cdp_referrer_policy(&strictest_policy(&list.iter().filter_map(|p| p.as_str().map(String::from)).collect::<Vec<_>>())),
                None => default,
            },
            _ => default,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: &str, opener: Option<&str>, window_id: i64) -> TabView {
        TabView {
            id: id.into(),
            url: String::new(),
            title: String::new(),
            pinned: false,
            active: false,
            frozen: false,
            loading: false,
            attached: true,
            opener: opener.map(String::from),
            window_id,
            last_active: 0,
            live_app: false,
            memory: None,
        }
    }

    #[test]
    fn the_owner_follows_the_source_tab_not_its_window() {
        let mut owned: HashMap<String, Option<String>> = HashMap::new();
        owned.insert("w1".into(), Some("research".into()));
        owned.insert("u-agent".into(), None);
        let tabs = vec![
            // w1은 작업공간 창이 아닌 다른 창으로 옮겨져 있다
            tab("w1", None, 99),
            tab("u-agent", None, 3),
            tab("popup", Some("w1"), 7),
            tab("popup-child", Some("popup"), 7),
            tab("user", None, 7),
            tab("user-popup", Some("user"), 7),
            tab("loop-a", Some("loop-b"), 7),
            tab("loop-b", Some("loop-a"), 7),
        ];
        let none = HashSet::new();
        let of = |id: &str| owner_through_openers(&owned, &none, &tabs, id);
        assert_eq!(of("w1"), Some(Some("research".into())));
        assert_eq!(of("u-agent"), Some(None), "an agent tab in the user's window has no workspace but is still the agent's");
        assert_eq!(of("popup"), Some(Some("research".into())), "an unregistered popup follows its opener");
        assert_eq!(of("popup-child"), Some(Some("research".into())));
        for user in ["user", "user-popup", "loop-a", "unknown"] {
            assert_eq!(of(user), None, "{user}");
        }
    }

    #[test]
    fn a_tab_the_user_took_and_what_it_opens_are_the_users() {
        let mut owned: HashMap<String, Option<String>> = HashMap::new();
        owned.insert("w1".into(), Some("research".into()));
        // 사용자가 가져간 팝업(장부에서 빠졌다)과 그 팝업이 연 탭들. 연 탭을 따라 올라가면 작업공간 탭(w1)에 닿지만 가져간 탭에서 끊긴다
        let tabs = vec![tab("w1", None, 7), tab("taken", Some("w1"), 3), tab("child", Some("taken"), 3), tab("grandchild", Some("child"), 3), tab("sibling", Some("w1"), 7)];
        let taken: HashSet<String> = ["taken".to_string()].into();
        let of = |id: &str| owner_through_openers(&owned, &taken, &tabs, id);
        for user in ["taken", "child", "grandchild"] {
            assert_eq!(of(user), None, "{user}");
        }
        assert_eq!(of("sibling"), Some(Some("research".into())), "other popups of the workspace tab stay the workspace's");
    }

    #[test]
    fn referrer_policy_names_map_to_the_cdp_enum() {
        assert_eq!(cdp_referrer_policy(""), Some("strictOriginWhenCrossOrigin"));
        assert_eq!(cdp_referrer_policy("no-referrer"), Some("noReferrer"));
        assert_eq!(cdp_referrer_policy("Same-Origin"), Some("sameOrigin"));
        assert_eq!(cdp_referrer_policy("unsafe-url"), Some("unsafeUrl"));
        assert_eq!(cdp_referrer_policy("made-up"), None);
    }

    #[test]
    fn the_strictest_policy_wins() {
        let pick = |v: &[&str]| strictest_policy(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        // 같은 주소의 링크 둘: 하나는 unsafe-url, 하나는 noreferrer(no-referrer)
        assert_eq!(pick(&["unsafe-url", "no-referrer"]), "no-referrer");
        assert_eq!(pick(&["no-referrer", "unsafe-url"]), "no-referrer");
        assert_eq!(pick(&["origin", "unsafe-url", "origin-when-cross-origin"]), "origin");
        // 빈 값은 기본 정책(strict-origin-when-cross-origin)으로 비교한다
        assert_eq!(pick(&["", "unsafe-url"]), "");
        assert_eq!(pick(&["", "origin"]), "origin");
        assert_eq!(pick(&["", "no-referrer-when-downgrade"]), "");
        assert_eq!(pick(&["Same-Origin", "strict-origin"]), "Same-Origin");
        // 모르는 값은 가장 엄격하다
        assert_eq!(pick(&["made-up", "same-origin"]), "made-up");
        assert_eq!(pick(&[]), "");
        // 엄격한 순서 표 전체가 앞에서 뒤로 느슨해진다
        for pair in POLICY_STRICTNESS.windows(2) {
            assert!(policy_rank(pair[0]) < policy_rank(pair[1]), "{pair:?}");
        }
    }

    #[test]
    fn the_probe_falls_back_to_the_document_policy_per_link() {
        let p = policy_probe("https://a.test/");
        assert!(p.contains("a.referrerPolicy||doc"), "a link without its own policy takes the document's");
        assert!(p.contains("out.length?out:[doc]"), "no matching link gives the document policy");
    }

    #[test]
    fn the_probe_embeds_the_url_as_a_json_string() {
        let p = policy_probe("https://a.test/x?q=\"1\"</script>");
        assert!(p.contains(r#""https://a.test/x?q=\"1\"</script>""#));
    }
}
