//! 탭의 지금 문서가 어떤 문서인가: 디스크에 남기면 안 되는 문서(`Cache-Control: no-store`), 양식 전송(POST)의 결과 문서,
//! 시크릿(기록 남기지 않는) 창의 탭.
//!
//! - 문서 종류는 탭 세션의 `Network` 이벤트로 안다: 주 프레임의 `Document` 요청이 보낸 마지막 메서드(리다이렉트 뒤의 것)와
//!   마지막 응답의 `Cache-Control`을 그 문서의 로더 id별로 적어 둔다. 동결할 때 지금 주 프레임의 로더 id(`Page.getFrameTree`)로 찾는다.
//!   같은 문서 안의 이동(`pushState`·`#`)은 로더 id가 그대로라 처음 문서의 값을 그대로 쓴다.
//! - 못 찾으면(새 탭의 첫 문서는 요청이 컨트롤러가 붙기 전에 나간다) 기록 항목이 양식 전송(`form_submit`)으로 생겼으면 POST처럼,
//!   아니면 브라우저 HTTP 캐시에 그 주소의 응답이 저장돼 있는지 묻는다(`js::DOC_CACHE_PROBE`, 네트워크로 나가지 않는다).
//!   no-store 응답은 저장되지 않으므로 있으면 저장해도 되는 문서다. 그래도 모르면 no-store처럼 다룬다(디스크에 남기지 않는 쪽으로 틀린다).
//! - The session belongs to one disk profile, not Chromium's changing last-used profile.
use crate::controller::{Inner, State};
use crate::error::Result;
use serde_json::{Value, json};
use std::sync::OnceLock;

// The desktop process has one global CEF request context. Install its UI-thread check before
// discovery so that even the first observed target stays private until its profile is known.
// A standalone controller without a host uses the first CDP default for that controller only.
type ProfileCheck = fn(Vec<String>, Box<dyn FnOnce(Option<Vec<String>>) + Send>);
static PROFILE_CHECK: OnceLock<ProfileCheck> = OnceLock::new();

/// Given target IDs, return only those whose request context is the user's Default profile.
pub fn install_session_profile_check(check: ProfileCheck) {
    let _ = PROFILE_CHECK.set(check);
}

fn pin_session_profile(st: &mut State, context: Option<&str>) -> bool {
    if st.default_ctx.is_none() {
        if let Some(ctx) = context.filter(|c| !c.is_empty() && !st.cdp_ctxs.contains(*c)) {
            st.default_ctx = Some(ctx.to_owned());
            // Resolve all previously held tabs under the same lock as the identity change.
            for id in st.tab_ctx.keys().cloned().collect::<Vec<_>>() {
                Inner::set_ctx_kind(st, &id);
            }
        }
    }
    st.default_ctx.is_some()
}

fn confirm_profile_targets(st: &mut State, targets: &[String]) -> bool {
    // A stale or isolated target is not evidence for the session owner. If host matches
    // disagree, wait for a consistent mapping rather than picking one by hash-map order.
    let mut contexts = targets.iter().filter_map(|t| st.tab_ctx.get(t)?.as_deref()).filter(|c| !c.is_empty() && !st.cdp_ctxs.contains(*c));
    let Some(ctx) = contexts.next() else { return st.default_ctx.is_some() };
    if contexts.any(|other| other != ctx) {
        return false;
    }
    let ctx = ctx.to_owned();
    pin_session_profile(st, Some(&ctx))
}

fn session_target_params(st: &State, mut params: Value) -> Result<Value> {
    let ctx = st.default_ctx.as_deref().filter(|c| !c.is_empty()).ok_or_else(|| crate::error::other("session profile not confirmed"))?;
    params["browserContextId"] = json!(ctx);
    Ok(params)
}

/// 탭마다 기억해 두는 문서 수(뒤로 가기 캐시에서 돌아오는 문서도 같은 로더 id를 쓴다).
const DOCS_PER_TAB: usize = 16;

/// 주 프레임 문서 하나에 대해 네트워크에서 본 것.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DocInfo {
    /// 마지막 요청(리다이렉트 뒤)이 POST였다.
    pub post: bool,
    /// 마지막 응답의 `Cache-Control`에 `no-store`가 있다. 응답을 아직 못 봤으면 None.
    pub no_store: Option<bool>,
    /// 마지막 응답의 HTTP 상태 코드. 응답을 아직 못 봤으면 None.
    pub status: Option<u16>,
}

/// 동결 방식을 가르는 문서 종류.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    /// 복사본(그림·글자)을 디스크에 저장해도 되는 문서.
    Plain,
    /// `no-store` 문서: 복사본은 다른 문서와 똑같이 만든다(디스크의 복사본은 모두 암호화돼 있다). 복사본에 no-store로 적어 둬서 에이전트가 가린다.
    NoStore,
    /// 네트워크에서 본 적 없는 문서: no-store처럼 다룬다.
    Unknown,
    /// 양식 전송(POST)의 결과 문서: 되살리면 GET이 되므로 동결하지 않는다.
    Post,
}

/// `Cache-Control`(여러 줄이면 크로미움이 `\n`으로 잇는다)에 `no-store` 지시어가 있는가. 헤더 이름은 대소문자를 가리지 않는다.
pub fn has_no_store(headers: &Value) -> bool {
    let Some(map) = headers.as_object() else { return false };
    map.iter().filter(|(k, _)| k.eq_ignore_ascii_case("cache-control")).filter_map(|(_, v)| v.as_str()).any(|v| {
        v.split([',', '\n']).any(|d| d.split('=').next().unwrap_or("").trim().eq_ignore_ascii_case("no-store"))
    })
}

/// 문서 정보와 기록 항목의 전환 종류로 문서 종류를 정한다(순수).
pub(crate) fn classify(info: Option<DocInfo>, transition: Option<&str>) -> DocKind {
    match info {
        Some(DocInfo { post: true, .. }) => DocKind::Post,
        Some(DocInfo { no_store: Some(false), .. }) => DocKind::Plain,
        Some(DocInfo { no_store: Some(true), .. }) => DocKind::NoStore,
        // 요청은 봤지만 응답을 못 봤거나, 아무것도 못 봤다
        _ if transition == Some("form_submit") => DocKind::Post,
        _ => DocKind::Unknown,
    }
}

impl Inner {
    /// 탭 세션의 `Network.requestWillBeSent`·`Network.responseReceived`: 주 프레임 문서 요청이면 적어 둔다.
    pub(crate) fn note_network(&self, session: Option<&str>, method: &str, p: &Value) {
        if p.get("type").and_then(Value::as_str) != Some("Document") {
            return;
        }
        let (Some(frame), Some(loader)) = (p.get("frameId").and_then(Value::as_str), p.get("loaderId").and_then(Value::as_str)) else { return };
        let mut st = self.st.lock().unwrap();
        // 프레임마다 그 문서의 `no-store`를 적는다(탭 세션과 다른 프로세스 iframe 세션 모두, 같은 프로세스 안의 iframe도): 쓰기 요청의 본문을 쥘지는 그것을 보낸 프레임의 문서가 가른다(`writes`)
        if method == "Network.responseReceived" {
            if let Some(tab) = session.and_then(|s| st.tab_of_session.get(s).or_else(|| st.child_sessions.get(s))).cloned() {
                let no_store = p.pointer("/response/headers").is_some_and(has_no_store);
                st.frame_no_store.insert((tab, frame.to_string()), no_store);
            }
        }
        let Some(tab) = session.and_then(|s| st.tab_of_session.get(s)).cloned() else { return };
        // 주 프레임만(주 프레임 id는 탭 대상 id와 같다)
        if frame != tab {
            return;
        }
        // 양식 전송(POST) 결과를 GET으로 되살리는 중이면: 이 주소를 처음 GET으로 요청한 문서가 되살림의 문서다. 그 밖의 문서 요청은 다른 이동이다
        if method == "Network.requestWillBeSent" {
            if let Some(w) = st.nav_watch.get_mut(&tab) {
                let redirected = p.get("redirectResponse").is_some_and(|v| !v.is_null());
                let url = p.pointer("/request/url").and_then(Value::as_str).unwrap_or("");
                let get = p.pointer("/request/method").and_then(Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("GET"));
                if w.loader.as_deref() == Some(loader) {
                    // 되살림의 문서(리다이렉트로 다시 온 요청도 같은 로더 id다)
                } else if w.loader.is_none() && !redirected && get && crate::controls::same_document(&w.orig, url) {
                    w.loader = Some(loader.to_string());
                } else {
                    w.other = true;
                }
            }
        }
        let docs = st.docs.entry(tab).or_default();
        let at = match docs.iter().position(|(l, _)| l == loader) {
            Some(i) => i,
            None => {
                if docs.len() >= DOCS_PER_TAB {
                    docs.remove(0);
                }
                docs.push((loader.to_string(), DocInfo::default()));
                docs.len() - 1
            }
        };
        let info = &mut docs[at].1;
        match method {
            // 리다이렉트마다 다시 온다: 마지막 메서드가 남는다(POST → 303 → GET이면 GET)
            "Network.requestWillBeSent" => {
                info.post = p.pointer("/request/method").and_then(Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("POST"));
                info.no_store = None;
                info.status = None;
            }
            "Network.responseReceived" => {
                info.no_store = Some(p.pointer("/response/headers").is_some_and(has_no_store));
                info.status = p.pointer("/response/status").and_then(Value::as_u64).and_then(|s| u16::try_from(s).ok());
            }
            _ => {}
        }
    }

    /// 지금 주 프레임 문서의 종류와 로더 id.
    pub(crate) async fn doc_kind(&self, id: &str, session: &str) -> Result<(DocKind, String)> {
        let tree = self.cdp.page(session, "Page.getFrameTree", json!({})).await?;
        let loader = tree.pointer("/frameTree/frame/loaderId").and_then(Value::as_str).unwrap_or("").to_string();
        let info = self.st.lock().unwrap().docs.get(id).and_then(|d| d.iter().find(|(l, _)| *l == loader).map(|(_, i)| *i));
        let transition = if info.is_some_and(|i| i.no_store.is_some()) {
            None
        } else {
            let h = self.cdp.page(session, "Page.getNavigationHistory", json!({})).await.ok();
            h.and_then(|h| {
                let i = h.get("currentIndex")?.as_u64()? as usize;
                h.pointer(&format!("/entries/{i}/transitionType"))?.as_str().map(String::from)
            })
        };
        let kind = classify(info, transition.as_deref());
        // 네트워크에서 못 본 문서: 새 탭의 첫 문서는 컨트롤러가 네트워크 이벤트를 켜기 전에 요청이 나간다(실측). 브라우저 HTTP 캐시에 물어
        // 저장된 응답이 있으면(no-store 응답은 저장되지 않는다) 저장해도 되는 문서로 본다. 문서는 GET이다(POST 응답은 GET 캐시 항목이 되지 않고,
        // 양식 전송으로 생긴 기록은 위에서 이미 POST로 갈랐다).
        if kind == DocKind::Unknown && info.is_none_or(|i| !i.post) {
            // 이 캐시 읽기는 페이지가 새 소식을 물은 것이 아니다(`transfers::OwnFetch`)
            let _own = self.own_fetch(id);
            let probe = crate::page::eval_top(&self.cdp, session, id, crate::js::DOC_CACHE_PROBE).await.ok();
            if probe.as_ref().and_then(Value::as_str) == Some("cached") {
                return Ok((DocKind::Plain, loader));
            }
        }
        Ok((kind, loader))
    }

    /// 지금 주 프레임의 로더 id(문서가 바뀌었는지 볼 때).
    pub(crate) async fn loader_of(&self, session: &str) -> Result<String> {
        let tree = self.cdp.page(session, "Page.getFrameTree", json!({})).await?;
        Ok(tree.pointer("/frameTree/frame/loaderId").and_then(Value::as_str).unwrap_or("").to_string())
    }

    /// Refresh isolated contexts without following a profile switch. On desktop the Default
    /// profile is identified by CEF, not by CDP (even on the first query after a restart).
    pub(crate) async fn learn_contexts(&self) -> bool {
        if let Ok(r) = self.cdp.browser("Target.getBrowserContexts", json!({})).await {
            let mut st = self.st.lock().unwrap();
            if let Some(ids) = r.get("browserContextIds").and_then(Value::as_array) {
                st.cdp_ctxs = ids.iter().filter_map(Value::as_str).map(String::from).collect();
            }
            if PROFILE_CHECK.get().is_none() {
                return pin_session_profile(&mut st, r.get("defaultBrowserContextId").and_then(Value::as_str));
            }
        }
        self.confirm_session_profile().await
    }

    async fn confirm_session_profile(&self) -> bool {
        let targets = {
            let st = self.st.lock().unwrap();
            if st.default_ctx.is_some() {
                return true;
            }
            if st.tab_ctx.is_empty() {
                return false; // discovery has not reported the first window yet
            }
            st.tab_ctx.keys().cloned().collect()
        };
        let Some(check) = PROFILE_CHECK.get() else { return false };
        let (tx, rx) = tokio::sync::oneshot::channel();
        check(targets, Box::new(move |ids| { let _ = tx.send(ids); }));
        let Ok(Ok(Some(ids))) = tokio::time::timeout(std::time::Duration::from_secs(1), rx).await else { return false };
        confirm_profile_targets(&mut self.st.lock().unwrap(), &ids)
    }

    /// Both chosen startup URLs and restored windows (including their history) must use this
    /// path. Chromium can reject an inactive profile ID; never retry without it in another profile.
    pub(crate) async fn create_session_target(&self, params: Value) -> Result<Value> {
        let params = session_target_params(&self.st.lock().unwrap(), params)?;
        self.cdp.browser("Target.createTarget", params).await
    }

    /// 문맥 종류를 정한다. 기본 문맥이 아니면 `private`에 넣고(`Unknown` 포함), 기본 문맥이면 뺀다. 잠금을 쥔 채 부른다.
    pub(crate) fn set_ctx_kind(st: &mut crate::controller::State, id: &str) -> CtxKind {
        let ctx = st.tab_ctx.get(id).cloned().flatten();
        // 기본 프로필이 아닌 디스크 프로필(사용자가 프로필 메뉴로 연 크롬 프로필)의 탭은 시크릿 창의 탭처럼 `Incognito`다: 에이전트 작업공간이 그 프로필을 써도
        // 문맥을 따로 가르지 않는다. 그 문맥은 사용자의 창과 함께 쓰므로 문맥으로는 에이전트 탭을 가를 수 없고, 에이전트 탭은 탭마다 다룬다(`no_session`)
        let kind = classify_ctx(ctx.as_deref(), st.default_ctx.as_deref(), &st.cdp_ctxs);
        st.ctx_kind.insert(id.to_string(), kind);
        if kind == CtxKind::Regular {
            st.private.remove(id);
        } else {
            st.private.insert(id.to_string());
        }
        kind
    }

    /// 문맥을 모르는 탭의 문맥을 다시 알아본다(주기 작업). 알아내기 전까지 그 탭은 시크릿처럼 다룬다(동결·저장·에이전트 노출에서 빠진다).
    /// 영영 시크릿으로 남지 않도록 알아낼 때까지 2초마다 다시 묻는다.
    pub(crate) async fn retry_contexts(&self) {
        let pending = {
            let st = self.st.lock().unwrap();
            crate::util::now_ms().saturating_sub(st.ctx_retried) >= 2000 && st.ctx_kind.values().any(|k| *k == CtxKind::Unknown)
        };
        if !pending {
            return;
        }
        self.st.lock().unwrap().ctx_retried = crate::util::now_ms();
        self.learn_contexts().await;
        self.reclassify(|k| k == CtxKind::Unknown);
    }

    /// 처음 보는 문맥의 새 탭: 에이전트가 방금 만든 격리 문맥일 수 있어 문맥 목록을 한 번 새로 읽고 종류를 다시 정한다.
    pub(crate) async fn verify_new_context(&self) {
        self.learn_contexts().await;
        self.reclassify(|k| matches!(k, CtxKind::Incognito | CtxKind::Unknown));
    }

    /// `pick`에 맞는 종류의 탭을 다시 분류한다.
    fn reclassify(&self, pick: impl Fn(CtxKind) -> bool) {
        let mut st = self.st.lock().unwrap();
        let ids: Vec<String> = st.ctx_kind.iter().filter(|(_, k)| pick(**k)).map(|(id, _)| id.clone()).collect();
        let mut resolved = 0;
        for id in ids {
            let before = st.ctx_kind.get(&id).copied();
            let after = Self::set_ctx_kind(&mut st, &id);
            if before == Some(CtxKind::Unknown) && after != CtxKind::Unknown {
                resolved += 1;
            }
        }
        if resolved > 0 {
            crate::trace::log(format!("browser context learned for {resolved} tabs that were held out"));
        }
    }

    /// 이 탭이 시크릿(기록을 남기지 않는) 문맥에 있는가.
    pub(crate) fn is_private(&self, id: &str) -> bool {
        self.st.lock().unwrap().private.contains(id)
    }
}

/// 탭이 기본 프로필(일반)인지에 대한 지금의 판단. 컨트롤러가 아직 모르는 대상 id(막 만들어진 탭)는 `Unknown`이다:
/// 일반 탭으로 보지 않는다(시크릿 창의 첫 탭일 수 있다).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabPrivacy {
    /// 시크릿 창이나 에이전트 격리 문맥의 탭.
    Private,
    /// 기본 프로필의 탭.
    Regular,
    /// 문맥을 아직 모르거나 컨트롤러가 아직 모르는 탭.
    Unknown,
}

/// 잠금을 쥔 채 부른다. 문맥 종류가 일반으로 정해진 탭만 `Regular`다.
pub(crate) fn privacy_of(st: &crate::controller::State, id: &str) -> TabPrivacy {
    match st.ctx_kind.get(id) {
        Some(CtxKind::Regular) if !st.private.contains(id) => TabPrivacy::Regular,
        Some(CtxKind::Incognito | CtxKind::AgentIsolated) => TabPrivacy::Private,
        Some(CtxKind::Regular) => TabPrivacy::Private,
        Some(CtxKind::Unknown) | None => TabPrivacy::Unknown,
    }
}

impl crate::controller::Controller {
    /// The host calls this after discovery, before matching or creating any restored tabs.
    pub async fn confirm_session_profile(&self) -> bool {
        self.0.confirm_session_profile().await
    }

    /// 이 탭이 기본 프로필이 아닌 브라우저 문맥(시크릿 창, DevTools가 만든 문맥)에 있는가. 에이전트가 사용자의 시크릿 탭을 가릴 때 쓴다.
    /// 문맥을 모르는 탭과 컨트롤러가 아직 모르는 탭도 시크릿으로 본다(`tab_privacy`가 `Regular`가 아니다).
    pub fn is_private_tab(&self, id: &str) -> bool {
        self.tab_privacy(id) != TabPrivacy::Regular
    }

    /// 이 탭이 시크릿인가, 일반인가, 아직 모르는가.
    pub fn tab_privacy(&self, id: &str) -> TabPrivacy {
        privacy_of(&self.0.st.lock().unwrap(), id)
    }

    /// 탭의 지금 문서 종류(에이전트가 사용자 탭을 보여도 되는지 가릴 때 쓴다). 동결 탭은 복사본이 있으면 그 문서의 종류
    /// (`Plain`, no-store·모르는 문서의 복사본은 `NoStore`), 복사본 없는 자리표시 화면(세션 복원 등)은 `Unknown`이다.
    /// 살아 있는 탭은 동결과 같은 판단(`doc_kind`: 네트워크에서 본 응답, 못 봤으면 브라우저 캐시에 묻기)을 쓴다.
    pub async fn doc_kind_now(&self, id: &str) -> Result<DocKind> {
        let frozen = self.0.st.lock().unwrap().frozen.get(id).map(|f| (f.lazy, f.mem.is_some()));
        match frozen {
            // 복사본이 있는 동결 탭: 복사본에 적어 둔 문서 종류(`Meta::no_store`). no-store 문서의 복사본도 디스크에 있다
            Some((false, _)) => {
                let no_store = self.0.st.lock().unwrap().frozen.get(id).and_then(|f| self.0.store.meta(&f.copy)).is_some_and(|m| m.no_store);
                Ok(if no_store { DocKind::NoStore } else { DocKind::Plain })
            }
            Some((true, true)) => Ok(DocKind::NoStore),
            Some((true, false)) => Ok(DocKind::Unknown),
            None => {
                let session = self.0.session_of(id)?;
                Ok(self.0.doc_kind(id, &session).await?.0)
            }
        }
    }
}

/// 탭의 지금 주 프레임 문서가 POST로 받은 문서인가(세션 저장용, 잠금 안에서 부른다).
pub(crate) fn is_post_now(st: &crate::controller::State, id: &str) -> bool {
    let Some(loader) = st.cur_loader.get(id) else { return false };
    st.docs.get(id).and_then(|d| d.iter().find(|(l, _)| l == loader)).is_some_and(|(_, i)| i.post)
}

/// 탭이 사는 브라우저 문맥의 종류.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtxKind {
    /// 기본 프로필(사용자의 일반 탭).
    Regular,
    /// 시크릿 창(크롬이 만든 기본 프로필이 아닌 문맥).
    Incognito,
    /// 에이전트가 CDP로 만든 격리 문맥(작업공간).
    AgentIsolated,
    /// 아직 모른다(기본 문맥을 알아내지 못했거나 대상 정보에 문맥이 없다). 일반 탭일 수 있으므로 계속 다시 알아본다.
    Unknown,
}

/// 대상 정보의 브라우저 문맥 종류. 기본 문맥 id와 같으면 일반, CDP로 만든 문맥이면 에이전트 격리 문맥, 그 밖의 문맥이면 시크릿이다.
/// 기본 문맥 id를 모르거나 대상 정보에 문맥이 없으면 `Unknown`이다: 시크릿으로 확정하지 않는다.
pub(crate) fn classify_ctx(ctx: Option<&str>, default_ctx: Option<&str>, cdp_ctxs: &std::collections::HashSet<String>) -> CtxKind {
    match (ctx.filter(|c| !c.is_empty()), default_ctx) {
        (Some(c), Some(d)) if c == d => CtxKind::Regular,
        (Some(c), Some(_)) if cdp_ctxs.contains(c) => CtxKind::AgentIsolated,
        (Some(_), Some(_)) => CtxKind::Incognito,
        _ => CtxKind::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn finds_no_store_in_any_cache_control_form() {
        assert!(has_no_store(&json!({ "Cache-Control": "no-store" })));
        assert!(has_no_store(&json!({ "cache-control": "private, max-age=0, NO-STORE" })));
        assert!(has_no_store(&json!({ "Cache-Control": "max-age=0\nno-store" })));
        assert!(!has_no_store(&json!({ "Cache-Control": "no-cache, must-revalidate" })));
        assert!(!has_no_store(&json!({ "X-Cache-Control": "no-store" })));
        assert!(!has_no_store(&json!({ "Cache-Control": "private, x-no-store-ish" })));
        assert!(!has_no_store(&json!({})));
    }

    #[test]
    fn classifies_documents_conservatively() {
        let d = |post, no_store| Some(DocInfo { post, no_store, status: None });
        assert_eq!(classify(d(false, Some(false)), None), DocKind::Plain);
        assert_eq!(classify(d(false, Some(true)), None), DocKind::NoStore);
        assert_eq!(classify(d(true, Some(false)), None), DocKind::Post);
        assert_eq!(classify(d(true, None), Some("link")), DocKind::Post);
        // 응답을 못 본 문서와 못 본 문서는 no-store처럼, 양식 전송으로 생긴 기록이면 POST처럼
        assert_eq!(classify(d(false, None), Some("link")), DocKind::Unknown);
        assert_eq!(classify(None, Some("typed")), DocKind::Unknown);
        assert_eq!(classify(None, Some("form_submit")), DocKind::Post);
        assert_eq!(classify(None, None), DocKind::Unknown);
    }

    /// 일반·시크릿·에이전트 격리·모름을 가른다. 모르는 것은 시크릿으로 확정하지 않는다.
    #[test]
    fn contexts_are_told_apart_and_unknown_is_not_incognito() {
        let none = HashSet::new();
        let made: HashSet<String> = ["X".to_string()].into();
        assert_eq!(classify_ctx(Some("D"), Some("D"), &none), CtxKind::Regular);
        assert_eq!(classify_ctx(Some("Y"), Some("D"), &made), CtxKind::Incognito);
        assert_eq!(classify_ctx(Some("X"), Some("D"), &made), CtxKind::AgentIsolated);
        // 탭의 문맥이 비었거나, 기본 문맥 id를 알아내지 못했다(`Target.getBrowserContexts` 실패): 모른다
        assert_eq!(classify_ctx(None, Some("D"), &none), CtxKind::Unknown);
        assert_eq!(classify_ctx(Some(""), Some("D"), &none), CtxKind::Unknown);
        assert_eq!(classify_ctx(Some("X"), None, &made), CtxKind::Unknown);
        assert_eq!(classify_ctx(Some("D"), None, &none), CtxKind::Unknown);
    }

    /// 문맥을 늦게 알아내면 모르던 탭은 일반 탭이 되어 시크릿 표시에서 풀리고, 시크릿 탭은 시크릿으로 남는다.
    #[test]
    fn a_tab_held_out_as_unknown_returns_to_regular_once_the_context_is_learned() {
        let mut st = crate::controller::State::default();
        st.tab_ctx.insert("a".into(), Some("D".into()));
        st.tab_ctx.insert("b".into(), Some("P".into()));
        assert_eq!(Inner::set_ctx_kind(&mut st, "a"), CtxKind::Unknown);
        Inner::set_ctx_kind(&mut st, "b");
        assert!(st.private.contains("a") && st.private.contains("b"), "unknown tabs are held out while unsure");
        st.default_ctx = Some("D".into());
        assert_eq!(Inner::set_ctx_kind(&mut st, "a"), CtxKind::Regular);
        assert_eq!(Inner::set_ctx_kind(&mut st, "b"), CtxKind::Incognito);
        assert!(!st.private.contains("a") && st.private.contains("b"));
    }

    /// 사용자의 다른 크롬 프로필(기본 프로필이 아닌 디스크 프로필)의 탭은 사용자 탭이든 그 프로필을 쓰는 에이전트 작업공간의 탭이든 같은 문맥이라 같은 종류다:
    /// 기본 프로필이 아니므로 일반 탭이 아니고(동결하지 않는다), 에이전트 격리 문맥으로 바뀌지도 않는다. 기본 문맥의 탭은 일반 탭이다.
    #[test]
    fn tabs_of_another_user_profile_are_classified_by_context_alone() {
        let mut st = crate::controller::State::default();
        st.default_ctx = Some("D".into());
        st.tab_ctx.insert("users-own".into(), Some("PROFILE-1".into()));
        st.tab_ctx.insert("agents".into(), Some("PROFILE-1".into()));
        st.tab_ctx.insert("u".into(), Some("D".into()));
        st.no_session.insert("agents".into());
        assert_eq!(Inner::set_ctx_kind(&mut st, "users-own"), CtxKind::Incognito);
        assert_eq!(Inner::set_ctx_kind(&mut st, "agents"), CtxKind::Incognito);
        assert_eq!(Inner::set_ctx_kind(&mut st, "u"), CtxKind::Regular, "the default context stays regular");
        assert_eq!(privacy_of(&st, "users-own"), TabPrivacy::Private);
    }

    #[test]
    fn session_profile_survives_switches_and_is_relearned_on_restart() {
        use crate::session::{SavedNav, persists};
        for (owner, other) in [("D1", "P1"), ("D2", "P2")] {
            let mut st = State::default();
            let url = "https://common.example/";
            for (id, ctx, back) in [("other", other, "https://other.example/"), ("user", owner, "https://user.example/")] {
                st.tabs.upsert(id, url, "", None, 1);
                st.tab_ctx.insert(id.into(), Some(ctx.into()));
                let nav = |s: &str| SavedNav { url: s.into(), ..Default::default() };
                st.history.insert(id.into(), (vec![nav(back), nav(url)], 1));
                assert_eq!(Inner::set_ctx_kind(&mut st, id), CtxKind::Unknown);
            }
            assert!(!confirm_profile_targets(&mut st, &["closed".into()]));
            assert!(!confirm_profile_targets(&mut st, &["user".into(), "other".into()]));
            st.cdp_ctxs.insert("isolated".into());
            st.tab_ctx.insert("agent".into(), Some("isolated".into()));
            assert!(!confirm_profile_targets(&mut st, &["agent".into()]));
            assert!(session_target_params(&st, json!({"url": url})).is_err());
            assert!(st.tabs.list().iter().all(|t| !persists(&st, t)));
            assert!(confirm_profile_targets(&mut st, &["user".into()]));
            // Switching windows can change the default reported by CDP, not the session owner.
            assert!(pin_session_profile(&mut st, Some(other)));
            st.tab_ctx.insert("new-other".into(), Some(other.into()));
            assert_eq!(Inner::set_ctx_kind(&mut st, "new-other"), CtxKind::Incognito);
            let saved: Vec<_> = st.tabs.list().into_iter().filter(|t| persists(&st, t)).collect();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].id, "user");
            assert_eq!(st.history[&saved[0].id].0[0].url, "https://user.example/");
            let params = session_target_params(&st, json!({"url": url, "newWindow": true})).unwrap();
            assert_eq!(params, json!({"url": url, "newWindow": true, "browserContextId": owner}));
        }
    }

    /// 일반 탭은 문맥이 일반으로 정해진 탭뿐이다. 컨트롤러가 아직 모르는 대상 id(시크릿 창에 막 만들어진 탭일 수 있다)와 문맥을 모르는 탭은 일반이 아니다.
    #[test]
    fn only_a_tab_known_to_be_regular_is_regular() {
        let mut st = crate::controller::State::default();
        st.default_ctx = Some("D".into());
        st.tab_ctx.insert("a".into(), Some("D".into()));
        st.tab_ctx.insert("b".into(), Some("P".into()));
        st.tab_ctx.insert("c".into(), None);
        for id in ["a", "b", "c"] {
            Inner::set_ctx_kind(&mut st, id);
        }
        assert_eq!(privacy_of(&st, "a"), TabPrivacy::Regular);
        assert_eq!(privacy_of(&st, "b"), TabPrivacy::Private);
        assert_eq!(privacy_of(&st, "c"), TabPrivacy::Unknown);
        assert_eq!(privacy_of(&st, "never-seen"), TabPrivacy::Unknown, "a target id the controller has not registered yet");
    }
}
