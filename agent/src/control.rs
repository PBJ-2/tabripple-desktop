//! 조종권(control): 작업공간의 페이지를 지금 누가 조작하는가. ego-browser의 task space 소유 상태(`agent` / `agentDelegatedToUser`)를 따랐다.
//!
//! - 사용자는 조종권 막대에서 "직접 조작하기"(`Agent::user_take_over`), "AI에게 돌려주기"(`user_return_control`), "중지"(`user_stop`)를 누른다.
//!   권한 요청 창이 작업공간 탭에 뜨면 앱이 알린다(`permission_prompt_shown`). 에이전트는 `handoff` 도구로 스스로 넘긴다.
//! - 조종권이 사용자에게 있으면(`Control::User`) 그 작업공간(과 그 탭이 연 탭)을 다루는 페이지·탭 명령은 줄 세우지 않고 곧바로 거절한다(`user_in_control`).
//!   중지했으면(`Control::Stopped`) 작업공간이 닫힐 때까지 모두 거절한다(`stopped`). 실행 중이던 명령은 그 순간 취소된다(이미 보낸 CDP 호출 하나는 끝날 수 있지만 다음 단계는 없다).
//! - `wait_control`은 조종권이 돌아오기를 기다린다. 실행 중인 명령으로 세지 않고(표시기가 돌지 않는다), 기다리는 동안 그 작업공간의 탭을 얼리지 않는다.
//! - 조종권이 돌아온 뒤 그 작업공간에 대한 첫 응답에 "사용자가 돌려주었다, 페이지가 바뀌었을 수 있다"를 싣는다.
//! - 보이는 페이지 동작마다 `Activity`를 남긴다(덮개 화면의 커서와 말풍선).
//!
//! 상태는 작업공간 한 번의 삶(`Workspace::instance`)마다 따로다: 같은 이름으로 다시 만든 작업공간은 처음부터 에이전트가 조작한다.
use crate::agent::{Agent, DEFAULT_WORKSPACE, State, USER_WINDOW_KEY, current_session, n, s, validate_name};
use crate::error::{Kind, Res, RpcError};
use crate::ui::{Activity, ActivityKind, Control, HandoffReason, MAX_ENDED};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// 에이전트가 사용자에게 조종권을 넘기는 도구(`handoff`).
pub const HANDOFF: &str = "workspace.handoff";
/// 조종권이 돌아오기를 기다리는 도구(`wait_control`).
pub const WAIT_CONTROL: &str = "workspace.wait_control";

/// `wait_control`의 기본 대기 시간과 상한(초).
pub const WAIT_DEFAULT_SECS: u64 = 600;
pub const WAIT_MAX_SECS: u64 = 1800;

/// 조종권이 돌아온 뒤 첫 응답에 싣는 알림.
pub const RETURNED_NOTICE: &str = "The user returned control; the page may have changed.";

/// 말풍선 글(`label`)의 길이 상한(글자).
const MAX_LABEL_CHARS: usize = 60;
/// `handoff` 글의 길이 상한(글자).
const MAX_MESSAGE_CHARS: usize = 300;

/// 다음 `Activity::seq`.
static NEXT_ACTIVITY: AtomicU64 = AtomicU64::new(1);

impl State {
    /// 이 이름의 작업공간 id.
    pub(crate) fn instance_of(&self, name: &str) -> Option<String> {
        self.workspaces.get(name).map(|w| w.instance.clone())
    }

    /// 이 id의 작업공간 이름(끝났으면 None).
    pub(crate) fn name_of_instance(&self, instance: &str) -> Option<String> {
        self.workspaces.iter().find(|(_, w)| w.instance == instance).map(|(n, _)| n.clone())
    }

    pub(crate) fn control_of(&self, instance: &str) -> Control {
        self.control.get(instance).cloned().unwrap_or_default()
    }

    /// 작업공간이 정말 끝났다: 장부에서 빼고 끝난 목록(`UiSnapshot::ended`)에 적는다. 조종권·마지막 동작도 버린다. 끝난 작업공간의 id(이미 없었으면 None).
    pub(crate) fn end_workspace(&mut self, name: &str) -> Option<String> {
        let w = self.workspaces.remove(name)?;
        self.forget_finished_script(name);
        let id = w.instance;
        self.control.remove(&id);
        self.activity.remove(&id);
        self.returned.remove(&id);
        self.ended.retain(|e| *e != id);
        self.ended.push_back(id.clone());
        while self.ended.len() > MAX_ENDED {
            self.ended.pop_front();
        }
        Some(id)
    }
}

/// 사용자가 조종권을 쥔 까닭을 에이전트에게 알리는 글.
fn reason_text(reason: &HandoffReason, message: Option<&str>) -> String {
    match reason {
        HandoffReason::UserTookOver => "the user took over".into(),
        HandoffReason::AgentAsked => format!("you handed it over with handoff: {:?}", message.unwrap_or("")),
        HandoffReason::Permission(kind) => format!("a browser permission prompt ({kind}) appeared on one of its tabs and the user decides it"),
    }
}

/// 조종권이 에이전트에게 없을 때 명령을 거절하는 오류.
fn refusal(name: &str, control: &Control) -> Option<RpcError> {
    match control {
        Control::Agent => None,
        Control::User { reason, message } => Some(
            RpcError::new(
                Kind::UserInControl,
                format!(
                    "the user has control of workspace {name:?} ({}). Browser commands on this workspace are paused. Do not try another way (another tab, workspace, user_window, eval or web_read) to do the same thing. \
                     Tell the user what you need if you have not, then call wait_control (workspace={name}) to wait until the user returns control, or stop and tell the user",
                    reason_text(reason, message.as_deref())
                ),
            )
            .with_log("the user has control of the workspace"),
        ),
        Control::Stopped => Some(RpcError::new(
            Kind::Stopped,
            format!("the user stopped this task in workspace {name:?}. Every browser command on it is refused from now on. End the task and report to the user what was done and what was not; do not retry or continue elsewhere"),
        )),
    }
}

impl Agent {
    /// 조종권이 바뀌었다고 알린다(실행 중인 명령의 취소, `wait_control`을 깨운다).
    fn bump_control(&self) {
        self.control_tx.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// 앱이 부른 조종권 바꾸기의 공통 부분. `f`가 지금 조종권을 보고 새 조종권(바꾸지 않으면 None)이나 오류를 낸다.
    fn change_control(&self, ws_id: &str, f: impl FnOnce(&Control) -> Result<Option<Control>, String>) -> Result<(), String> {
        let changed = {
            let mut st = self.state.lock().unwrap();
            let name = st.name_of_instance(ws_id).ok_or_else(|| format!("no workspace with id {ws_id:?}"))?;
            let cur = st.control_of(ws_id);
            match f(&cur)? {
                Some(next) if next != cur => {
                    let back = matches!(cur, Control::User { .. }) && next == Control::Agent;
                    if back {
                        // A handoff can outlast SCRIPT_IDLE without a pending wait_control call.
                        if let Some(touched) = st.script_touched.get_mut(&name) {
                            *touched = std::time::Instant::now();
                        }
                        st.returned.insert(ws_id.to_string());
                    } else {
                        st.returned.remove(ws_id);
                    }
                    if next == Control::Agent {
                        st.control.remove(ws_id);
                    } else {
                        st.control.insert(ws_id.to_string(), next);
                    }
                    // 앱이 그 창을 사용자에게 보이기 전에, 진행 중인 동결이 사용자가 볼 수 있게 된 것을 알게 한다(`Controller::set_unattended`)
                    self.publish_unattended(&st);
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.bump_control();
            if self.control_refusal(ws_id).is_some() {
                self.forget_agent_input(ws_id);
            }
            self.publish_ui();
        }
        Ok(())
    }

    /// 조종권이 사용자에게 갔다(가져감, 권한 요청 창, 중지): 그 작업공간 탭들의 에이전트 동작 장부를 지운다(`Controller::agent_clear`).
    /// 이제 그 탭의 누르기는 사용자의 것이므로 크롬 설정 화면의 탭리플 칸이 기다리게 하지 않는다. 진행 중이던 명령은 취소되며, 늦게 끝나도 다시 적히지 않는다.
    fn forget_agent_input(&self, ws_id: &str) {
        let tabs: Vec<String> = {
            let st = self.state.lock().unwrap();
            let Some(name) = st.name_of_instance(ws_id) else { return };
            st.agent_tabs.iter().filter(|(_, w)| w.as_deref() == Some(name.as_str())).map(|(t, _)| t.clone()).collect()
        };
        self.ctl.agent_clear(&tabs);
    }

    /// 조종권 막대의 "직접 조작하기". 그 작업공간에서 실행 중인 에이전트 명령은 취소된다(`user_in_control`). 이미 사용자에게 있으면 그대로 둔다.
    pub fn user_take_over(&self, ws_id: &str) -> Result<(), String> {
        let r = self.change_control(ws_id, |cur| match cur {
            Control::Agent => Ok(Some(Control::User { reason: HandoffReason::UserTookOver, message: None })),
            Control::User { .. } => Ok(None),
            Control::Stopped => Err("the task in this workspace was stopped".into()),
        });
        if r.is_ok() {
            tabripple_core::trace::log(format!("agent: the user took control of workspace {ws_id}"));
        }
        r
    }

    /// 조종권 막대의 "AI에게 돌려주기". `wait_control`로 기다리는 쪽을 깨운다. 이미 에이전트에게 있으면 그대로 둔다.
    pub fn user_return_control(&self, ws_id: &str) -> Result<(), String> {
        let r = self.change_control(ws_id, |cur| match cur {
            Control::User { .. } => Ok(Some(Control::Agent)),
            Control::Agent => Ok(None),
            Control::Stopped => Err("the task in this workspace was stopped".into()),
        });
        if r.is_ok() {
            tabripple_core::trace::log(format!("agent: the user returned control of workspace {ws_id}"));
        }
        r
    }

    /// 조종권 막대의 "중지"(앱의 확인 창 뒤). 실행 중인 명령은 취소되고, 이 작업공간의 에이전트 명령은 작업공간이 닫힐 때까지 모두 거절된다.
    pub fn user_stop(&self, ws_id: &str) -> Result<(), String> {
        let r = self.change_control(ws_id, |_| Ok(Some(Control::Stopped)));
        if r.is_ok() {
            tabripple_core::trace::log(format!("agent: the user stopped the task in workspace {ws_id}"));
        }
        r
    }

    /// 앱이 대상 `target_id`의 탭에 권한 요청 창(종류 `kind`)이 뜬 것을 보았다. 그 탭이 조종권이 에이전트에게 있는 작업공간의 탭이면
    /// 사용자에게 넘기고(`HandoffReason::Permission`) 그 작업공간 id를 돌려준다. 사용자 탭이나 이미 사용자에게 있는 작업공간이면 아무것도 하지 않는다.
    pub fn permission_prompt_shown(&self, target_id: &str, kind: &str) -> Option<String> {
        // 그 탭을 연 탭을 따라 작업공간 탭으로 올리는 일을 먼저 한다(팝업에 뜬 권한 요청)
        self.prune();
        let id = self.ctl.current_id(target_id);
        let ws_id = {
            let mut st = self.state.lock().unwrap();
            let name = st.agent_tabs.get(&id).cloned().flatten().or_else(|| st.agent_tabs.get(target_id).cloned().flatten())?;
            let ws_id = st.instance_of(&name)?;
            if st.control_of(&ws_id) != Control::Agent {
                return None;
            }
            st.control.insert(ws_id.clone(), Control::User { reason: HandoffReason::Permission(kind.to_string()), message: None });
            st.returned.remove(&ws_id);
            self.publish_unattended(&st);
            ws_id
        };
        tabripple_core::trace::log(format!("agent: a {kind} permission prompt handed workspace {ws_id} to the user"));
        self.bump_control();
        self.forget_agent_input(&ws_id);
        self.publish_ui();
        Some(ws_id)
    }

    /// 이 요청이 조종권을 따르는 명령이면 그 작업공간의 이름. 탭을 열거나 조작하는 명령과 페이지 명령은 모두 조종권을 따른다.
    /// `command_scope`가 어림한 작업공간을 쓴다(탭을 주면 그 탭이 속한 작업공간, 작업공간 탭이 연 팝업도 같은 작업공간이다).
    /// 이름을 돌려주는 까닭: 작업공간을 처음 만드는 `open`은 이 순간 작업공간 id가 아직 없다. 명령이 작업공간을 만든 뒤에도 그 조종권을 따라야 한다(`cancellable`).
    /// 에이전트의 작업공간 닫기도 따른다: 사용자가 조작하는 창의 페이지를 닫으면 입력하던 내용이 사라진다(닫기는 이탈 확인 창에 떠나기로 답한다).
    /// 사용자의 '종료' 단추는 이 길을 지나지 않는다(`Agent::user_end_workspace`, 앱 안에서 부른 `workspace.close`).
    pub(crate) fn gate_of(&self, method: &str, scope: Option<&(Option<String>, Option<String>)>) -> Option<String> {
        if !crate::ui::counts_as_command(method) {
            return None;
        }
        scope?.0.clone()
    }

    /// 지금 이 작업공간에서 에이전트 명령을 거절해야 하면 그 오류.
    pub(crate) fn control_refusal(&self, ws_id: &str) -> Option<RpcError> {
        let st = self.state.lock().unwrap();
        let name = st.name_of_instance(ws_id)?;
        refusal(&name, &st.control_of(ws_id))
    }

    /// 이 이름의 작업공간에서 지금 에이전트 명령을 거절해야 하면 그 오류(작업공간이 아직 없으면 None).
    pub(crate) fn control_refusal_named(&self, name: &str) -> Option<RpcError> {
        let st = self.state.lock().unwrap();
        let id = st.instance_of(name)?;
        refusal(name, &st.control_of(&id))
    }

    /// 조종권이 에이전트를 떠나는 순간 그 오류로 끝난다(실행 중인 명령을 취소하는 데 쓴다).
    /// 작업공간 `name`이 아직 없으면(이 명령이 만드는 중) 생기는 대로 그 작업공간을 따른다. 한 번 정한 작업공간(id)은 바꾸지 않는다.
    async fn until_refused(&self, name: &str) -> RpcError {
        let mut rx = self.control_tx.subscribe();
        let mut id = self.state.lock().unwrap().instance_of(name);
        loop {
            if id.is_none() {
                id = self.state.lock().unwrap().instance_of(name);
            }
            if let Some(e) = id.as_deref().and_then(|i| self.control_refusal(i)) {
                return e;
            }
            if rx.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    }

    /// 조종권이 돌아온 뒤 이 작업공간에 대한 첫 응답인가(그렇다고 한 번만 답한다).
    pub(crate) fn take_returned(&self, name: &str) -> bool {
        let mut st = self.state.lock().unwrap();
        match st.instance_of(name) {
            Some(id) => st.returned.remove(&id),
            None => false,
        }
    }

    /// 조종권을 따르는 명령을 실행한다(`call_as`가 아닌 길로 작업공간의 탭을 열거나 다루는 명령: `web_read`의 탭 읽기). 바깥 명령과 똑같이,
    /// 조종권이 사용자에게 있거나 중지된 작업공간이면 곧바로 거절하고, 실행 중에 떠나면 취소하며, 돌려받은 뒤 첫 응답에 알림을 싣는다.
    pub(crate) async fn under_control(&self, name: &str, fut: impl std::future::Future<Output = Res<Value>>) -> Res<Value> {
        if let Some(e) = self.control_refusal_named(name) {
            return Err(e);
        }
        let mut r = self.cancellable(Some(name), fut).await;
        if self.take_returned(name) {
            attach_returned(&mut r);
        }
        r
    }

    /// 조종권 도구의 작업공간 이름: 준 이름, 없으면 이 세션이 마지막으로 쓴 작업공간, 그것도 없으면 `default`.
    fn control_workspace(&self, p: &Value) -> Res<String> {
        if let Some(w) = s(p, "workspace").map(str::trim).filter(|w| !w.is_empty()) {
            validate_name(w)?;
            return Ok(w.to_string());
        }
        let st = self.state.lock().unwrap();
        Ok(st.sessions.get(&current_session()).map(|s| s.ws.clone()).filter(|w| w != USER_WINDOW_KEY).unwrap_or_else(|| DEFAULT_WORKSPACE.to_string()))
    }

    /// `handoff`: 조종권을 사용자에게 넘긴다(에이전트가 할 수 없는 단계). 곧바로 돌아온다.
    pub(crate) fn op_handoff(&self, p: &Value) -> Res<Value> {
        let name = self.control_workspace(p)?;
        let message: String = s(p, "message").map(str::trim).filter(|m| !m.is_empty()).ok_or_else(|| RpcError::invalid("message is required: what the user should do, shown to them as is"))?.chars().take(MAX_MESSAGE_CHARS).collect();
        {
            let mut st = self.state.lock().unwrap();
            let ws_id = st.instance_of(&name).ok_or_else(|| RpcError::not_found(format!("no workspace named {name:?}; open a page in it first")))?;
            if st.control_of(&ws_id) == Control::Stopped {
                return Err(refusal(&name, &Control::Stopped).expect("stopped refuses"));
            }
            st.control.insert(ws_id.clone(), Control::User { reason: HandoffReason::AgentAsked, message: Some(message.clone()) });
            st.returned.remove(&ws_id);
            self.publish_unattended(&st);
        }
        self.bump_control();
        self.publish_ui();
        Ok(json!({
            "workspace": name, "control": "user", "message": message,
            "next": format!("Tell the user what to do (the control bar over the workspace shows your message), then call wait_control (workspace={name}). Browser commands on this workspace fail with user_in_control until the user returns control."),
        }))
    }

    /// `wait_control`: 조종권이 에이전트에게 돌아오기를 기다린다. 기다리는 동안 그 작업공간의 탭을 얼리지 않는다.
    pub(crate) async fn op_wait_control(&self, p: &Value) -> Res<Value> {
        let name = self.control_workspace(p)?;
        let secs = n(p, "timeout_secs").unwrap_or(WAIT_DEFAULT_SECS);
        if secs == 0 || secs > WAIT_MAX_SECS {
            return Err(RpcError::invalid(format!("timeout_secs must be between 1 and {WAIT_MAX_SECS}")));
        }
        let ws_id = self.state.lock().unwrap().instance_of(&name).ok_or_else(|| RpcError::not_found(format!("no workspace named {name:?}")))?;
        let _pause = crate::server::compact::pause_for_approval();
        let mut rx = self.control_tx.subscribe();
        let end = tokio::time::Instant::now() + Duration::from_secs(secs);
        let mut keep = tokio::time::interval(Duration::from_secs(2));
        loop {
            let control = {
                let st = self.state.lock().unwrap();
                if st.instance_of(&name).as_deref() != Some(ws_id.as_str()) {
                    return Err(RpcError::not_found(format!("workspace {name:?} ended while waiting for control")));
                }
                st.control_of(&ws_id)
            };
            match control {
                Control::Agent => break,
                Control::Stopped => return Err(refusal(&name, &control).expect("stopped refuses")),
                Control::User { .. } => {}
            }
            tokio::select! {
                r = rx.changed() => {
                    if r.is_err() {
                        return Err(RpcError::new(Kind::Unavailable, "the app is shutting down"));
                    }
                }
                _ = keep.tick() => self.keep_workspace_awake(&name),
                _ = tokio::time::sleep_until(end) => {
                    return Err(RpcError::new(Kind::Timeout, format!(
                        "the user still has control of workspace {name:?} after {secs} s. Control stays with the user: ask the user, or call wait_control again"
                    )));
                }
            }
        }
        self.state.lock().unwrap().returned.remove(&ws_id);
        let tab = self.workspace_current_tab(&name);
        let view = tab.as_deref().and_then(|t| self.view(t));
        if let Some(t) = &tab {
            self.note_used(t);
            self.touch(t);
        }
        Ok(json!({
            "control": "agent", "workspace": name, "tab": tab, "url": view.as_ref().map(|v| v.url.clone()), "title": view.map(|v| v.title),
            "note": "The user returned control. They may have navigated, signed in or changed the page: take a new snapshot before acting, and do not repeat steps that are already done.",
        }))
    }

    /// 기다리는 동안 그 작업공간의 탭을 얼리지 않는다(쉬는 시간만큼 사용 중으로 둔다. 기다림이 끝나면 쉬는 시간이 다시 센다).
    fn keep_workspace_awake(&self, name: &str) {
        // 쉬는 시간은 컨트롤러가 지금 설정으로 센다. 쉬는 시간이 아주 짧게 설정돼 있어도 다음 주기까지는 붙들어 둔다(10초)
        self.sync_busy_idle();
        for t in self.workspace_tabs(name) {
            self.ctl.mark_busy(&t, 10_000);
        }
    }

    /// 작업공간에서 지금 보이는 탭(창에서 선택된 탭, 없으면 가장 최근에 쓴 탭). 사용자가 조작하는 동안 다른 탭으로 옮겼을 수 있다.
    fn workspace_current_tab(&self, name: &str) -> Option<String> {
        let st = self.state.lock().unwrap();
        let mut mine: Vec<tabripple_core::TabView> = self.ctl.list_tabs().into_iter().filter(|t| st.agent_tabs.get(&t.id).is_some_and(|w| w.as_deref() == Some(name))).collect();
        mine.sort_by(|a, b| b.active.cmp(&a.active).then(b.last_active.cmp(&a.last_active)));
        mine.first().map(|t| t.id.clone())
    }

    /// 보이는 페이지 동작을 남긴다(작업공간 탭일 때만). `label`이 있으면 그 글, 없으면 기본 글.
    pub(crate) fn note_activity(&self, tab: &str, kind: ActivityKind, p: &Value, point: Option<(f64, f64)>) {
        let label = s(p, "label").map(str::trim).filter(|l| !l.is_empty()).map(|l| l.chars().take(MAX_LABEL_CHARS).collect::<String>());
        {
            let mut st = self.state.lock().unwrap();
            let Some(name) = st.agent_tabs.get(tab).cloned().flatten() else { return };
            let Some(ws_id) = st.instance_of(&name) else { return };
            let a = Activity {
                seq: NEXT_ACTIVITY.fetch_add(1, Ordering::Relaxed),
                tab: tab.to_string(),
                kind,
                label: label.unwrap_or_else(|| crate::workspace_strings::activity_label(kind).to_string()),
                point,
            };
            st.activity.insert(ws_id, a);
        }
        self.publish_ui();
    }

    /// 이 탭이 작업공간의 탭인가(동작 좌표를 구할 가치가 있는가).
    pub(crate) fn in_workspace(&self, tab: &str) -> bool {
        self.state.lock().unwrap().agent_tabs.get(tab).is_some_and(Option::is_some)
    }

    /// 실행 중인 명령이 끝나기 전에 작업공간 `name`의 조종권이 떠나면 그 오류로 끝낸다(작업공간을 처음 만드는 명령은 만든 뒤부터 따른다).
    pub(crate) async fn cancellable<T>(&self, name: Option<&str>, fut: impl std::future::Future<Output = Res<T>>) -> Res<T> {
        let Some(name) = name else { return fut.await };
        tokio::select! {
            r = fut => r,
            e = self.until_refused(name) => {
                tabripple_core::trace::log(format!("agent: a command on workspace {name:?} was cancelled because the user has control"));
                Err(e)
            }
        }
    }
}

/// 조종권이 돌아온 알림을 응답에 싣는다(성공이면 `notice` 목록 끝에, 실패면 메시지 끝에).
pub(crate) fn attach_returned(r: &mut Res<Value>) {
    match r {
        Ok(v) if v.is_object() => match v.get_mut("notice").and_then(Value::as_array_mut) {
            Some(list) => list.push(json!(RETURNED_NOTICE)),
            None => v["notice"] = json!([RETURNED_NOTICE]),
        },
        Ok(_) => {}
        Err(e) => e.message = format!("{} [{RETURNED_NOTICE}]", e.message),
    }
}
