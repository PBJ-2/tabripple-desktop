//! 에이전트 탭의 주소 정책을 지키는 층. 열기·이동 도구(`tabs.open`·`page.goto`)만 검사하면 페이지가 준 링크나 스크립트로 정책 밖에 닿을 수 있어서,
//! 에이전트의 탭마다 다음을 한다.
//! - 클릭·키·제출 전에 요소의 실제 이동 주소(`href`·`formAction`)를 검사한다(`javascript:` 링크 등).
//! - CDP 이벤트로 에이전트 탭의 주 프레임 주소 변화를 보고, 허용하지 않는 주소로 확정되면 이전 페이지(없으면 빈 페이지)로 되돌린 뒤
//!   다음 도구 호출의 응답에 알린다. 도구 호출이 끝날 때도 같은 검사를 해서 감시와 응답 사이의 틈을 닫는다.
//! - 에이전트의 탭이 연 탭(팝업, `target=_blank`)은 같은 작업공간의 에이전트 탭이 된다.
use crate::agent::Agent;
use crate::cdpx::{call, call_fn};
use crate::error::{Res, RpcError};
use serde_json::{Value, json};
use std::sync::{Arc, Weak};
use tokio::sync::broadcast::error::RecvError;

/// 요소가 누르면 이동할 주소들: 가장 가까운 링크의 주소, 제출 단추(안에 든 요소를 눌러도 그 단추)의 `formaction`(속성이 있을 때)이나 소속 폼의 `action`.
/// `form`이 참이면(입력칸에서 Enter를 누르는 암묵적 제출) 요소가 속한 폼의 기본 단추의 `formaction`과 폼의 `action`을 모두 낸다.
/// 기본 단추는 그 폼에 속한(`form=`으로 이어진 것 포함) 제출 단추 중 트리 순서로 첫 번째다. `form.elements`는 `input type=image`를 빼므로 쓰지 않는다.
/// `download` 링크는 이동이 아니라 내려받기이므로 뺀다. SVG 링크의 `href`는 문자열이 아니라 `baseVal`에 있다.
/// 폼의 `action`·`elements`는 `name="action"` 같은 입력칸이 가릴 수 있어 프로토타입의 getter로 읽는다.
/// 글자 노드(좌표로 찾은 노드일 수 있다)는 그 부모 요소로 본다.
/// 결과는 `{u: 주소, f: 양식 전송이면 true}`의 배열이다(데이터 유출 잠금이 양식 전송을 따로 본다).
const LINK_TARGETS: &str = "function(form){const out=[];const e=this&&this.nodeType===3?this.parentElement:this;if(!e||!e.closest)return out;\
const P=(proto,n,o)=>Object.getOwnPropertyDescriptor(proto,n).get.call(o);\
const isSub=(x)=>!!x&&((x.tagName==='BUTTON'&&x.type==='submit')||(x.tagName==='INPUT'&&(x.type==='submit'||x.type==='image')));\
const act=(f)=>{if(f)out.push({u:String(P(HTMLFormElement.prototype,'action',f)),f:true})};\
const fa=(b)=>b.hasAttribute('formaction')?String(P(b.tagName==='BUTTON'?HTMLButtonElement.prototype:HTMLInputElement.prototype,'formAction',b)):null;\
const a=e.closest('a[href],area[href]');if(a&&!a.hasAttribute('download')){const h=a.href;out.push({u:typeof h==='string'?h:String((h&&h.baseVal)||''),f:false})}\
const ob=e.closest('button');const b=isSub(e)?e:(isSub(ob)?ob:null);\
if(b){const u=fa(b);if(u!==null)out.push({u,f:true});else act(b.form)}\
else if(form&&e.form){const f=e.form;const own=(x)=>P(x.tagName==='BUTTON'?HTMLButtonElement.prototype:HTMLInputElement.prototype,'form',x)===f;\
const d=[...f.getRootNode().querySelectorAll('button,input')].find((x)=>isSub(x)&&own(x));if(d){const u=fa(d);if(u!==null)out.push({u,f:true})}act(f)}\
return out}";

/// 초점이 있는 가장 안쪽 요소(객체)를 돌려주는 식: 같은 출처 iframe(`contentDocument`)과 열린 shadow root 안으로 내려간다.
/// 다른 출처 iframe에서는 그 iframe 요소에서 멈춘다.
const DEEPEST: &str = "(()=>{let e=document.activeElement;for(let i=0;i<16&&e;i++){if(e.shadowRoot&&e.shadowRoot.activeElement){e=e.shadowRoot.activeElement;continue}\
if(e.tagName==='IFRAME'||e.tagName==='FRAME'){let d=null;try{d=e.contentDocument}catch(x){}if(!d)break;e=d.activeElement;continue}break}return e})()";

/// iframe 요소면 `{frame:true}`, 아니면 `LINK_TARGETS`의 결과(`{links:[...]}`).
fn frame_or_links() -> String {
    format!("function(){{const f={LINK_TARGETS};if(this&&(this.tagName==='IFRAME'||this.tagName==='FRAME'))return {{frame:true}};return {{links:f.call(this,true)}}}}")
}

/// 조종권 변경이나 요청 취소로 되돌리기가 중단돼도 다음 주소 검사를 막지 않는다.
struct Enforcing<'a> {
    agent: &'a Agent,
    id: &'a str,
}

impl Drop for Enforcing<'_> {
    fn drop(&mut self) {
        self.agent.state.lock().unwrap().enforcing.remove(self.id);
    }
}

impl Agent {
    /// 감시 작업을 띄운다(tokio 런타임 안에서 부른다). 에이전트가 사라지면 끝난다.
    pub(crate) fn spawn_guard(self: &Arc<Self>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let mut rx = self.ctl.cdp().subscribe();
        let me: Weak<Agent> = Arc::downgrade(self);
        rt.spawn(async move {
            loop {
                let ev = match rx.recv().await {
                    Ok(ev) => ev,
                    // 이벤트를 놓쳤다: 다음 이벤트부터 이어 가고, 도구 호출이 끝날 때의 검사가 틈을 메운다
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                };
                let Some(agent) = me.upgrade() else { break };
                if ev.session.is_none() && matches!(ev.method.as_str(), "Target.targetCreated" | "Target.targetInfoChanged") {
                    if let Some(info) = ev.params.get("targetInfo") {
                        agent.on_target_info(info).await;
                    }
                }
                // 자바스크립트 대화 상자: 떠 있는 동안 그 탭의 호출은 모두 멈추므로 장부에 적어 두었다가 도구가 이유를 알려 준다
                match (ev.method.as_str(), ev.session.as_deref()) {
                    ("Page.javascriptDialogOpening", Some(s)) => agent.on_dialog_opening(s, &ev.params),
                    ("Page.javascriptDialogClosed", Some(s)) => agent.on_dialog_closed(s),
                    _ => {}
                }
            }
        });
    }

    async fn on_target_info(&self, info: &Value) {
        if info.get("type").and_then(Value::as_str) != Some("page") {
            return;
        }
        let Some(id) = info.get("targetId").and_then(Value::as_str) else { return };
        // 에이전트의 탭이 연 탭이면 같은 작업공간의 에이전트 탭으로 올린다(`openerId`). 창은 보지 않는다: 사용자가 끌어다 놓은 탭이나
        // 크롬 명령(복제·Cmd+T)이 만든 탭은 어느 창에 있든 사용자의 탭이다. 가운데·Cmd+클릭으로 연 탭은 크로미움이 `openerId`를 주지 않으므로
        // 짐작으로 잇지 않고, 앱이 에이전트 탭의 링크 열기를 가로채 처음부터 주인을 정해 만든다(`links.rs`).
        // 사용자가 자기 창으로 옮겨 가져간 탭은 이동할 때마다 오는 알림에 연 탭이 실려 와도 다시 올리지 않는다(`Agent::user_moved_tab_out`)
        if let Some(opener) = info.get("openerId").and_then(Value::as_str) {
            let mut st = self.state.lock().unwrap();
            if !st.agent_tabs.contains_key(id) && !st.taken.contains(id) {
                if let Some(ws) = st.agent_tabs.get(opener).cloned() {
                    self.own(&mut st, id, ws);
                    st.inherit_owner(id, opener);
                }
            }
        }
        if let Some(url) = info.get("url").and_then(Value::as_str) {
            self.enforce_url(id, url).await;
        }
    }

    /// 도구 호출이 끝난 뒤 이 탭의 지금 주소를 확인해 정책 밖이면 되돌린다.
    pub(crate) async fn enforce_now(&self, id: &str) {
        if !self.state.lock().unwrap().agent_tabs.contains_key(id) {
            return;
        }
        let Ok(r) = self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": id })).await else { return };
        if let Some(url) = r.pointer("/targetInfo/url").and_then(Value::as_str) {
            self.enforce_url(id, url).await;
        }
    }

    /// `url`이 에이전트 탭이 있어도 되는 주소인지 보고, 아니면 이전 페이지로 되돌려 다음 호출에 알린다.
    pub(crate) async fn enforce_url(&self, id: &str, url: &str) {
        if self.ctl.is_frozen_url(url) || !self.state.lock().unwrap().agent_tabs.contains_key(id) {
            return;
        }
        // 에이전트 탭이 로그인 허용 사이트의 페이지를 열었다(사용자의 로그인으로 그린 페이지): 데이터 유출 잠금을 건다
        if crate::logins::is_login_site(url, &self.settings().grants()) {
            self.taint("an agent tab opened a login site");
        }
        let Err(why) = crate::urlcheck::check_committed(url, &self.settings()) else { return };
        {
            let mut st = self.state.lock().unwrap();
            if !st.agent_tabs.contains_key(id) || !st.enforcing.insert(id.to_string()) {
                return;
            }
        }
        let _enforcing = Enforcing { agent: self, id };
        let outcome = self.send_back(id).await;
        let mut st = self.state.lock().unwrap();
        // 다른 검사가 이미 되돌렸거나 사용자가 탭을 가져갔으면 이 요청의 알림을 남기지 않는다.
        let Some(outcome) = outcome.filter(|_| st.agent_tabs.contains_key(id)) else { return };
        let shown: String = url.chars().take(60).collect();
        let note = format!("blocked: this tab navigated to {shown}{} and the policy refuses it ({why}). {outcome} Do not try to work around this.", if url.chars().count() > 60 { "…" } else { "" });
        let list = st.notices.entry(id.to_string()).or_default();
        if !list.contains(&note) {
            list.push(note);
        }
    }

    /// 이전 기록·빈 페이지로 이동하거나 연결할 수 없는 탭의 닫기를 요청한다. 응답만으로 이동·닫기 완료를 단정하지 않는다.
    /// 기록의 현재 항목이 이미 정책 안이면(다른 검사가 먼저 되돌렸다) 아무것도 하지 않고 `None`을 돌려준다:
    /// 낡은 주소를 보고 한 번 더 되돌리면 이미 돌아온 페이지에서 더 앞의 항목(빈 페이지)으로 가 버린다.
    async fn send_back(&self, id: &str) -> Option<&'static str> {
        // 응답을 기다리는 사이 사용자가 가져간 탭에는 다음 명령을 보내지 않는다.
        // 처음부터 사용자 창에 연 에이전트 탭도 정책 대상이므로 작업공간 이름이 아닌 등록 여부를 본다.
        let still_owned = || self.state.lock().unwrap().agent_tabs.contains_key(id).then_some(());
        let Ok(session) = self.ctl.session_of(id) else {
            still_owned()?;
            return Some(match self.ctl.close_quietly(id).await {
                Ok(()) => "The tab could not be controlled. A close was requested.",
                Err(_) => "The close request failed. The tab may still be open.",
            });
        };
        let cdp = self.ctl.cdp();
        still_owned()?;
        let _ = call(cdp, &session, "Page.stopLoading", json!({})).await;
        still_owned()?;
        let settings = self.settings();
        if let Ok(h) = call(cdp, &session, "Page.getNavigationHistory", json!({})).await {
            let idx = h.get("currentIndex").and_then(Value::as_i64).unwrap_or(0);
            let entries = h.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
            let allowed = |u: &str| self.ctl.is_frozen_url(u) || crate::urlcheck::check_committed(u, &settings).is_ok();
            if entries.get(idx.max(0) as usize).and_then(|e| e.get("url")).and_then(Value::as_str).is_some_and(allowed) {
                return None;
            }
            // 가까운 이전 항목부터, 정책 안의 것을 찾는다
            for i in (0..idx.max(0) as usize).rev() {
                let Some(e) = entries.get(i) else { continue };
                let (Some(eid), Some(eurl)) = (e.get("id"), e.get("url").and_then(Value::as_str)) else { continue };
                if self.ctl.is_frozen_url(eurl) || crate::urlcheck::check_committed(eurl, &settings).is_err() {
                    continue;
                }
                still_owned()?;
                if call(cdp, &session, "Page.navigateToHistoryEntry", json!({ "entryId": eid })).await.is_ok() {
                    return Some("The browser was asked to return to an allowed history entry.");
                }
            }
        }
        still_owned()?;
        Some(match call(cdp, &session, "Page.navigate", json!({ "url": "about:blank" })).await {
            Ok(r) if r["errorText"].as_str().is_none_or(str::is_empty) && r["isDownload"] != true => "The browser was asked to open about:blank.",
            _ => "Navigation to about:blank failed. The tab may still be at the refused address.",
        })
    }

    fn take_notices(&self, id: &str) -> Vec<String> {
        self.state.lock().unwrap().notices.remove(id).unwrap_or_default()
    }

    /// 다음 호출의 응답에 막은 일을 싣는다(그 탭의 것만, 한 번만). 목록 호출이면 탭마다 싣는다.
    pub(crate) fn attach_notices(&self, method: &str, p: &Value, r: &mut Res<Value>) {
        if self.state.lock().unwrap().notices.is_empty() {
            return;
        }
        if method == "tabs.list" {
            if let Ok(v) = r {
                for t in v.get_mut("tabs").and_then(Value::as_array_mut).into_iter().flatten() {
                    let notes = t.get("id").and_then(Value::as_str).map(|id| self.take_notices(id)).unwrap_or_default();
                    if !notes.is_empty() {
                        t["notice"] = json!(notes);
                    }
                }
            }
            return;
        }
        let id = match r {
            Ok(v) => v.get("tab").and_then(Value::as_str).map(String::from),
            Err(_) => None,
        }
        .or_else(|| self.resolve_tab(p).ok());
        let Some(id) = id else { return };
        let mut notes = self.take_notices(&id);
        // 명령이 잠든 탭을 깨우는 동안 크로미움이 탭 id를 바꿨으면 그 뒤의 알림은 지금 id에 있다
        let now = self.ctl.current_id(&id);
        if now != id {
            notes.extend(self.take_notices(&now));
        }
        if notes.is_empty() {
            return;
        }
        match r {
            Ok(v) if v.is_object() => v["notice"] = json!(notes),
            Ok(_) => {}
            Err(e) => e.message = format!("{} [{}]", e.message, notes.join(" ")),
        }
    }

    /// 요소를 누르거나 Enter로 활성화해도 정책 안의 주소로만 가는지 본다. `form`이면 요소가 속한 폼의 제출 주소도 본다.
    pub(crate) async fn guard_element(&self, session: &str, object_id: &str, form: bool) -> Res<()> {
        let v = call_fn(self.ctl.cdp(), session, object_id, LINK_TARGETS, &[json!(form)]).await?;
        self.vet_links(&v).await
    }

    /// 지금 초점이 있는 요소(Enter가 활성화할 요소)에 대한 같은 검사. 초점은 iframe 안(같은 출처는 `contentDocument`, 다른 출처는 그 프레임의 세션이나 실행 문맥)의
    /// 가장 안쪽 요소까지 따라가 본다. 따라갈 수 없으면 활성화하지 않는다.
    pub(crate) async fn guard_focused(&self, tab: &str, top: &str) -> Res<()> {
        let cdp = self.ctl.cdp();
        let unresolved = || RpcError::denied("could not tell which element has focus inside a frame, so the key was not sent. Click the element instead").with_log("focused element inside a frame could not be resolved");
        let (mut session, mut ctx) = (top.to_string(), None::<i64>);
        for depth in 0..8 {
            let mut params = crate::cdpx::grouped(&session, json!({ "expression": DEEPEST, "silent": true }));
            if let Some(c) = ctx {
                params["contextId"] = json!(c);
            }
            let r = match call(cdp, &session, "Runtime.evaluate", params).await {
                Ok(r) => r,
                // 최상위 문서를 못 읽으면(이동 중) 예전처럼 넘어가고, 프레임 안을 못 읽으면 막는다
                Err(_) if depth == 0 => return Ok(()),
                Err(_) => return Err(unresolved()),
            };
            let Some(oid) = r.pointer("/result/objectId").and_then(Value::as_str) else { return Ok(()) };
            let v = call_fn(cdp, &session, oid, &frame_or_links(), &[]).await?;
            if let Some(links) = v.get("links") {
                return self.vet_links(links).await;
            }
            // 초점이 iframe 요소에서 멈췄다: 그 프레임 안으로 들어간다
            let d = call(cdp, &session, "DOM.describeNode", json!({ "objectId": oid })).await.map_err(|_| unresolved())?;
            let fid = d.pointer("/node/frameId").and_then(Value::as_str).ok_or_else(unresolved)?.to_string();
            if let Some((child, _)) = self.ctl.child_frames(tab).into_iter().find(|(_, f)| *f == fid) {
                (session, ctx) = (child, None);
            } else {
                let w = call(cdp, &session, "Page.createIsolatedWorld", json!({ "frameId": fid, "worldName": "tabripple-guard" })).await.map_err(|_| unresolved())?;
                ctx = Some(w.get("executionContextId").and_then(Value::as_i64).ok_or_else(unresolved)?);
            }
        }
        Err(unresolved())
    }

    /// 요소가 보낼 주소들(`LINK_TARGETS`의 결과)을 주소 정책과 데이터 유출 잠금으로 검사한다.
    async fn vet_links(&self, targets: &Value) -> Res<()> {
        let settings = self.settings();
        let list: Vec<(String, bool)> = targets
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| match t {
                Value::String(u) => Some((u.clone(), false)),
                Value::Object(o) => Some((o.get("u")?.as_str()?.to_string(), o.get("f").and_then(Value::as_bool).unwrap_or(false))),
                _ => None,
            })
            .collect();
        for (u, _) in &list {
            if let Err(why) = crate::urlcheck::check_link(u, &settings) {
                // 호출한 쪽에는 주소 앞부분을 보여 주고, 기록에는 링크의 종류만 남긴다(주소에 비밀이 섞일 수 있다)
                let shown: String = u.chars().take(60).collect();
                return Err(RpcError::denied(format!("the element leads to {shown}, which the policy refuses ({why}). Page-supplied links are held to the same rules as open and goto. Do not try to work around this")).with_log(crate::urlcheck::link_class(u)));
            }
        }
        for (u, form) in &list {
            self.check_egress(if *form { crate::privacy::Act::Form } else { crate::privacy::Act::Navigate }, u).await?;
        }
        Ok(())
    }
}
