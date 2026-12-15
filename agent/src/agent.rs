//! 에이전트 서비스: 탭·작업공간 도구와 요청 분배. 페이지 도구(`page.*`)는 `pageops`에 있다.
//!
//! 작업공간(ego-browser의 task space에 해당): 에이전트 탭만 모인 별도의 브라우저 창이다. 사용자 탭과 섞이지 않는다.
//! 기본으로 작업공간은 사용자의 프로필(로그인)을 쓴다. `isolate_workspaces`를 켜면 작업공간마다 별도 브라우저 문맥
//! (`Target.createBrowserContext`, 쿠키·저장소·캐시가 사용자 프로필과 따로)을 써서 사용자가 `login_sites`로 허용한 사이트의 쿠키만 복사해 넣는다(`logins`).
//! 사용자 탭은 기본으로 읽고 조작할 수 있다(시크릿 탭과 사용자가 숨긴 사이트의 탭은 빼고). 조작만 `control_user_tabs`를 꺼서 막을 수 있다(`cheap_visible`).
//! 이 서비스는 컨트롤러(`tabripple_core::Controller`) 위에서만 동작한다.
use crate::actionlog::ActionLog;
use crate::error::{Kind, Res, RpcError};
use crate::pairing::ClientId;
use crate::refs::Registry;
use crate::settings::AgentSettings;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tabripple_core::doc::DocKind;
use tabripple_core::{Controller, TabView};
use tokio::sync::Mutex as AsyncMutex;

pub const DEFAULT_WORKSPACE: &str = "default";
/// Reserved for transient workspaces used by the compact runner.
pub(crate) const SCRIPT_PREFIX: &str = "_tr_script.";
const SCRIPT_IDLE: Duration = Duration::from_secs(20 * 60);
/// 작업공간마다 살려 두는(동결하지 않은) 작업공간 탭 수의 상한(`make_room`).
const LIVE_PER_WORKSPACE: usize = 6;
/// 모든 작업공간을 합쳐 살려 두는 작업공간 탭 수의 상한.
const LIVE_TOTAL: usize = 12;
/// 스크립트 작업공간 정리를 돌아보는 간격(쓰던 에이전트 프로세스가 끝난 작업공간은 길어야 이만큼 뒤에 닫힌다).
const SCRIPT_REAP_EVERY: Duration = Duration::from_secs(15);
/// 주인 프로세스가 끝난 `cli` 작업공간도 이만큼 안에 쓴 적이 있으면 닫지 않는다(`State::script_owner_gone`).
const OWNER_GONE_QUIET: Duration = Duration::from_secs(15);
/// 활동 요약 요청(`tabripple activity`가 소켓으로 부른다. MCP 도구 목록에는 없다).
pub const ACTIVITY: &str = "agent.activity";
/// 허락한 프로그램 목록(앱이 기준으로 삼는 기록의 내용. `tabripple clients`가 소켓으로 부른다. MCP 도구 목록에는 없다).
pub const CLIENTS: &str = "agent.clients";
/// 허락 취소(`tabripple clients revoke`가 소켓으로 부탁한다. 허락을 새로 주는 요청은 없다: 취소는 범위를 좁히기만 한다).
pub const CLIENTS_REVOKE: &str = "agent.clients.revoke";
/// 사용자만 쓰는 요청. 소켓 서버는 같은 사용자의 접속이면 프로그램 허락 없이도 받는다(`server::handle`): 사용자가 터미널에서 취소하려고 터미널을 먼저 허용해야 하면 안 된다.
pub fn is_user_method(method: &str) -> bool {
    method == CLIENTS || method == CLIENTS_REVOKE
}

tokio::task_local! {
    /// 지금 처리 중인 요청을 보낸 클라이언트(소켓으로 온 요청만). 사용자에게 묻는 창과 기록에 쓴다.
    pub(crate) static CLIENT: Option<ClientId>;
}

/// 지금 요청을 보낸 클라이언트의 프로그램 이름.
pub(crate) fn current_program() -> Option<String> {
    CLIENT.try_with(|c| c.as_ref().map(|c| c.program.name.clone())).ok().flatten()
}

/// 지금 요청을 보낸 클라이언트의 세션 열쇠(`ClientId::session`). 앱 안에서 부른 요청이나 시험(클라이언트 없음)은 빈 글자 하나의 세션이다.
pub(crate) fn current_session() -> String {
    CLIENT.try_with(|c| c.as_ref().map(|c| c.session.clone())).ok().flatten().unwrap_or_default()
}

/// Agent requests must yield to takeover. Only a human End may close held tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseBy<'a> {
    Agent,
    User,
    Ui { instance: &'a str, revealed: Option<bool> },
}

/// 사용자가 끝낸 작업공간의 탭이 이탈 확인 창을 띄웠을 때 사용자의 답을 기다리는 시간의 상한.
const USER_LEAVE_WAIT: Duration = Duration::from_secs(120);
/// 사용자가 쥔 작업공간을 끝낼 때 어느 탭이 이탈 확인 창을 띄울지 가려내는 데 기다리는 시간(밀리초). 늦은 탭은 없다고 보고, 창을 띄우면 그때 그 탭을 고른다.
const LEAVE_PROBE_MS: u64 = 700;
/// 확인 창 없이 닫기를 시작한 탭이 이만큼 닫히지 않으면 다음 탭으로 간다(남으면 끝에서 남은 탭으로 센다).
const CLOSE_STALL: Duration = Duration::from_millis(4000);
/// 확인 창이 닫힌 뒤 탭이 이만큼 남아 있으면 사용자가 머물기를 고른 것이다(떠나기를 고르면 탭이 곧 닫힌다).
const STAY_GRACE: Duration = Duration::from_millis(1500);

/// 상한(`make_room`)을 맞추려고 재울 탭. `live`: 살아 있는 작업공간 탭(id, 작업공간). `going`: 그중 동결이 진행 중인 탭(곧 빠지므로 세지 않는다).
/// `candidates`: 재워도 되는 탭(id, 작업공간), 오래 안 쓴 것부터. `opening`: 탭을 하나 더 여는 작업공간.
/// 자기 상한을 넘은 작업공간은 그 작업공간의 탭으로만 맞출 수 있다. 전체 상한만 넘으면 여는 작업공간의 탭을 먼저 고르고(그것으로 두 상한이 다 맞는다:
/// 다른 에이전트의 탭을 재우지 않는다), 없으면 가장 오래 안 쓴 탭을 고른다.
fn pick_victims(live: &[(String, String)], going: &HashSet<String>, candidates: &[(String, String)], opening: Option<&str>) -> Vec<String> {
    let mut per_ws: HashMap<&str, usize> = HashMap::new();
    let mut total = 0;
    for (_, ws) in live.iter().filter(|(id, _)| !going.contains(id)) {
        *per_ws.entry(ws.as_str()).or_default() += 1;
        total += 1;
    }
    if let Some(ws) = opening {
        *per_ws.entry(ws).or_default() += 1;
        total += 1;
    }
    let mut left: Vec<&(String, String)> = candidates.iter().filter(|(id, _)| !going.contains(id)).collect();
    let mut out = Vec::new();
    loop {
        let over = |ws: &str| per_ws.get(ws).is_some_and(|n| *n > LIVE_PER_WORKSPACE);
        let pick = left.iter().position(|(_, ws)| over(ws)).or_else(|| {
            (total > LIVE_TOTAL).then(|| opening.and_then(|o| left.iter().position(|(_, ws)| ws == o)).unwrap_or(0)).filter(|_| !left.is_empty())
        });
        let Some(i) = pick else { break };
        let (id, ws) = left.remove(i);
        *per_ws.get_mut(ws.as_str()).expect("counted") -= 1;
        total -= 1;
        out.push(id.clone());
    }
    out
}

/// 작업공간마다 에이전트가 가장 최근에 쓴 탭(`(작업공간, 탭, 마지막으로 쓴 유닉스 ms)`에서). 그 작업공간을 `SCRIPT_IDLE` 안에 썼을 때만이다:
/// 에이전트가 생각하거나 사용자를 기다리는 동안 하나뿐인 작업 탭이 잠들면, 깨울 때 페이지를 다시 불러 양식 결과·펼친 화면 같은 그 탭의 상태가 사라진다.
/// 그만큼 쓰지 않은 작업공간은 스크립트 작업공간이면 닫히는 시간이고, 그 밖에는 다시 쓸 때 다시 불러도 되는 것으로 본다.
/// 모든 작업공간을 합쳐 가장 최근에 쓴 `LIVE_TOTAL`개만 지킨다: 지키는 탭만으로 전체 상한을 넘으면(작업공간 13개를 번갈아 씀) 상한이 끝내 맞지 않는다.
fn working_tabs(used: impl Iterator<Item = (String, String, u64)>, now: u64) -> HashSet<String> {
    let mut latest: HashMap<String, (u64, String)> = HashMap::new();
    for (ws, id, at) in used {
        match latest.get(&ws) {
            Some((best, _)) if *best >= at => {}
            _ => {
                latest.insert(ws, (at, id));
            }
        }
    }
    let window = SCRIPT_IDLE.as_millis() as u64;
    let mut recent: Vec<(u64, String)> = latest.into_values().filter(|(at, _)| now.saturating_sub(*at) < window).collect();
    recent.sort_unstable_by(|a, b| b.cmp(a));
    recent.into_iter().take(LIVE_TOTAL).map(|(_, id)| id).collect()
}

/// 사용자가 쥔 작업공간을 끝낼 때 탭을 닫는 차례: 이탈 확인 창을 띄울 탭(`prompting`)이 먼저(하나씩 그 탭을 골라 보이며 묻는다), 나머지는 뒤에, 각각 작업공간의 차례대로.
/// 크롬처럼 묻는 탭을 먼저 다 물어서, 사용자가 어느 탭에서 머물기를 고르면 아직 아무것도 닫히지 않은 채 작업공간이 남는다.
fn asking_order(tabs: &[String], prompting: &[String]) -> Vec<String> {
    let (first, rest): (Vec<String>, Vec<String>) = tabs.iter().cloned().partition(|t| prompting.contains(t));
    first.into_iter().chain(rest).collect()
}

/// 한 탭을 사용자가 닫듯 닫는 동안 할 일(`leave_step`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaveStep {
    Wait,
    /// 이 탭은 끝났다(닫혔다, 또는 확인 창 없이 닫히지 않는다): 다음 탭으로.
    Next,
    /// 사용자가 머물기를 골랐거나 답하지 않는다: 여기서 멈춘다(남은 탭은 닫지 않는다).
    Stayed,
}

/// 닫기를 시작한 탭이 닫혔는가(`gone`), 이탈 확인 창이 지금 떠 있는가(`open`), 닫기를 시작한 뒤 지난 시간, 확인 창이 처음 뜬 뒤 지난 시간,
/// 확인 창이 닫힌 뒤 지난 시간(아직 떠 있거나 뜬 적이 없으면 None)으로 정한다.
fn leave_step(gone: bool, open: bool, since_close: Duration, since_prompt: Option<Duration>, since_answer: Option<Duration>) -> LeaveStep {
    match (gone, open, since_prompt, since_answer) {
        (true, ..) => LeaveStep::Next,
        (false, true, Some(p), _) if p >= USER_LEAVE_WAIT => LeaveStep::Stayed,
        (false, true, ..) => LeaveStep::Wait,
        (false, false, Some(_), Some(a)) if a >= STAY_GRACE => LeaveStep::Stayed,
        (false, false, Some(_), _) => LeaveStep::Wait,
        (false, false, None, _) if since_close >= CLOSE_STALL => LeaveStep::Next,
        _ => LeaveStep::Wait,
    }
}

/// 세션이 한꺼번에 기억하는 수의 상한(오래 안 쓴 세션부터 잊는다).
const MAX_SESSIONS: usize = 64;

/// "지금 탭"을 세는 칸의 이름: 작업공간 이름, 사용자 창이나 사용자 탭이면 `USER_WINDOW_KEY`.
fn ws_key(ws: Option<&str>) -> String {
    ws.unwrap_or(USER_WINDOW_KEY).to_string()
}

/// 클라이언트 세션 하나가 기억하는 "지금 탭"(탭을 지정하지 않은 호출이 쓰는 탭). 세션마다, 작업공간마다 따로다:
/// 에이전트 둘(또는 한 에이전트의 세션 둘)이 같은 앱을 써도 서로의 탭을 지금 탭으로 집지 않는다.
pub(crate) struct Session {
    /// 가장 최근에 쓴 칸(`ws_key`). 작업공간을 지정하지 않은 호출은 이 칸의 지금 탭을 쓴다.
    pub ws: String,
    /// 칸마다 가장 최근에 쓴 탭.
    pub current: HashMap<String, String>,
    pub last_used: Instant,
}

/// 탭에 떠 있는 자바스크립트 대화 상자(`alert`·`confirm`·`prompt`·`beforeunload`). 답하기 전에는 그 탭의 페이지가 멈춰 있다.
#[derive(Clone, Debug)]
pub(crate) struct PendingDialog {
    /// 뜰 때마다 늘어나는 번호. 답한 대화 상자만 장부에서 지우려고 쓴다(그 사이 같은 탭에 새로 뜬 대화 상자를 지우지 않게).
    pub seq: u64,
    /// 대화 상자가 뜬 CDP 세션(최상위 문서이거나 다른 프로세스 iframe).
    pub session: String,
    pub kind: String,
    pub message: String,
    pub default_prompt: String,
    pub url: String,
    pub opened_ms: u64,
}

/// 다음에 뜨는 대화 상자에 붙일 번호(`PendingDialog::seq`).
static NEXT_DIALOG_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 마지막 `eval` 결과 전체(이어 읽기용): 식을 다시 돌리지 않고 이어 읽는다. 탭마다 하나.
pub(crate) struct EvalCache {
    pub text: String,
    /// 식을 돌려 받은 값 자체가 너무 커서 이 앞에서 잘렸는가.
    pub source_truncated: bool,
}

impl State {
    // Closing the last tab may still leave a context for the reaper to dispose of.
    // A connected CLI can start another task without registering its owner again.
    pub(crate) fn forget_finished_script(&mut self, name: &str) {
        if self.workspaces.contains_key(name) || self.contexts.contains_key(name) || self.bindings.contains_key(name) {
            return;
        }
        self.script_touched.remove(name);
        if !self.script_conns.contains_key(name) {
            self.script_owners.remove(name);
        }
    }

    /// `cli` 작업공간 `name`을 쓰던 에이전트 프로세스가 끝나서 닫아도 되는가. 그 프로세스가 끝났어도(감싸는 실행기만 끝났을 수 있다)
    /// 그 작업공간을 쓰는 연결이 열려 있거나 `OWNER_GONE_QUIET` 안에 썼으면 아직 쓰는 중이다.
    pub(crate) fn script_owner_gone(&self, name: &str) -> bool {
        self.script_owners.get(name).is_some_and(|(pid, start)| !crate::pairing::still_running(*pid, *start))
            && self.script_conns.get(name).is_none_or(|n| *n == 0)
            && self.script_touched.get(name).is_none_or(|t| t.elapsed() >= OWNER_GONE_QUIET)
    }

    /// 장부에서 이 탭의 대화 상자 `seq`를 지운다. 답하는 동안 같은 탭에 새 대화 상자가 떴으면 그것은 남긴다. 지웠으면 true.
    pub(crate) fn forget_dialog(&mut self, tab: &str, seq: u64) -> bool {
        if self.dialogs.get(tab).is_some_and(|d| d.seq == seq) {
            self.dialogs.remove(tab);
            return true;
        }
        false
    }

    /// 이 세션의 "지금 탭"을 정한다(`ws`: 탭이 속한 작업공간, 사용자 창이면 None).
    pub(crate) fn set_current(&mut self, session: &str, ws: Option<&str>, tab: &str) {
        if !self.sessions.contains_key(session) && self.sessions.len() >= MAX_SESSIONS {
            if let Some(oldest) = self.sessions.iter().min_by_key(|(_, s)| s.last_used).map(|(k, _)| k.clone()) {
                self.sessions.remove(&oldest);
            }
        }
        let key = ws_key(ws);
        let s = self.sessions.entry(session.to_string()).or_insert_with(|| Session { ws: key.clone(), current: HashMap::new(), last_used: Instant::now() });
        s.ws = key.clone();
        s.current.insert(key, tab.to_string());
        s.last_used = Instant::now();
    }

    /// 새 탭의 주인 세션을 정한다. 이미 주인이 있는 탭(다른 세션이 연 탭을 `workspace_create`로 받은 경우)은 바꾸지 않는다.
    pub(crate) fn set_owner(&mut self, tab: &str, session: &str) {
        self.owners.insert(tab.to_string(), session.to_string());
    }

    /// 탭 `from`이 연 탭 `id`(팝업·새 탭 링크)는 같은 세션의 탭이다.
    pub(crate) fn inherit_owner(&mut self, id: &str, from: &str) {
        if let Some(owner) = self.owners.get(from).cloned() {
            self.owners.entry(id.to_string()).or_insert(owner);
        }
    }

    /// 크로미움이 동결 탭의 렌더러를 버려 탭의 대상 id가 `old`에서 `new`로 바뀌었다(`tabripple_core`의 `discard`): 탭은 같은 탭이므로 장부를 새 id로 옮긴다.
    /// 옮기지 않으면 `prune`이 옛 id를 사라진 탭으로 보고 소유(작업공간 소속, 세션 주인)·붙들기·세션의 지금 탭을 지우고, 작업공간 목록·닫기·저장이 그 탭을 놓친다.
    /// 옛 렌더러의 것(요소 번호표, 대화 상자, 마지막 `eval` 결과)은 새 화면에서 뜻이 없으므로 옮기지 않는다(`prune`이 지운다).
    /// 새 id가 이미 장부에 올라 있어도(새 대상이 연 탭 표시로 먼저 올렸다) 옛 탭의 값이 이긴다.
    pub(crate) fn rekey(&mut self, old: &str, new: &str) {
        fn mv<V>(map: &mut HashMap<String, V>, old: &str, new: &str) {
            if let Some(v) = map.remove(old) {
                map.insert(new.to_string(), v);
            }
        }
        mv(&mut self.agent_tabs, old, new);
        mv(&mut self.owners, old, new);
        mv(&mut self.holds, old, new);
        mv(&mut self.notices, old, new);
        // 진행 중인 주소 검사는 옛 대상에만 명령을 보내고 끝날 때 그 id의 표시를 지운다. 새 대상으로 옮기지 않는다.
        if self.taken.remove(old) {
            self.taken.insert(new.to_string());
        }
        for s in self.sessions.values_mut() {
            for tab in s.current.values_mut().filter(|t| t.as_str() == old) {
                *tab = new.to_string();
            }
        }
    }
}

/// 작업공간의 격리된 브라우저 문맥(CDP로 만든 메모리 문맥, 또는 이름 붙은 프로필의 디스크 프로필).
pub(crate) struct WsContext {
    pub id: String,
    /// 복사해 넣은 로그인 허용 사이트 → 그때 쿠키의 지문과 식별자(사용자 쪽 쿠키가 바뀌었을 때만 다시 넣고, 사용자 쪽에서 사라진 것만 지운다).
    pub logins: HashMap<String, crate::logins::Copied>,
    /// 사용자의 크롬 프로필(`profiles`)의 문맥이면 그 폴더 이름. 이 문맥에는 사용자의 쿠키를 복사하지 않고(`logins`), 작업공간을 닫아도 버리지 않는다(사용자의 프로필이다).
    pub profile: Option<String>,
}

#[derive(Default)]
pub(crate) struct State {
    pub workspaces: BTreeMap<String, Workspace>,
    pub(crate) script_touched: HashMap<String, Instant>,
    /// `cli` 스크립트 작업공간 → 그 작업공간을 쓰는 에이전트 프로세스(pid, 시작 시각). 그 프로세스가 끝나면 작업공간을 닫는다(`spawn_script_reaper`).
    pub(crate) script_owners: HashMap<String, (i32, u64)>,
    /// 스크립트 작업공간 → 그 작업공간을 쓰는 열린 소켓 연결 수(`ScriptConn`). 연결이 남아 있으면 주인 프로세스가 끝나도 닫지 않는다.
    pub(crate) script_conns: HashMap<String, usize>,
    /// 에이전트가 연 탭 → 속한 작업공간(사용자 창에 연 탭은 None).
    pub agent_tabs: HashMap<String, Option<String>>,
    /// 클라이언트 세션(`ClientId::session`) → 그 세션이 탭을 지정하지 않은 호출에 쓰는 탭(작업공간마다 가장 최근에 쓴 탭).
    pub sessions: HashMap<String, Session>,
    /// 에이전트 탭 → 그 탭을 연 클라이언트 세션. 탭을 지정하지 않은 호출이 "이 세션이 연 유일한 탭"을 고를 때만 쓴다(남의 탭을 집지 않는다).
    pub owners: HashMap<String, String>,
    /// `hold`로 붙들어 둔 탭 → 붙든 기한. 이 기한까지는 쉬는 시간이 지나도 동결하지 않는다(`release`로 푼다).
    pub holds: HashMap<String, Instant>,
    /// 탭 → 지금 떠 있는 자바스크립트 대화 상자.
    pub dialogs: HashMap<String, PendingDialog>,
    /// 탭 → 마지막 `eval` 결과 전체.
    pub eval_cache: HashMap<String, EvalCache>,
    pub regs: HashMap<String, Registry>,
    /// 탭 → `read`가 지난번에 iframe 글을 이어 붙인 차례(같은 문서일 때 이어 읽기의 offset이 어긋나지 않게 그 차례를 지킨다).
    pub read_layouts: HashMap<String, crate::pageops::ReadLayout>,
    /// 탭 → 정책이 막은 일(허용하지 않는 주소로 이동했다가 되돌렸다 등). 그 탭을 다루는 다음 호출의 응답에 실어 알린다.
    pub notices: HashMap<String, Vec<String>>,
    /// 지금 되돌리는 중인 탭(같은 이동을 두 번 처리하지 않는다).
    pub enforcing: HashSet<String>,
    /// 작업공간 이름 → 격리된 브라우저 문맥. 창이 닫혀도 작업공간을 닫기 전까지 남는다(다시 연 창이 같은 문맥을 쓴다).
    pub contexts: HashMap<String, WsContext>,
    /// 작업공간 이름 → 그 작업공간이 쓰는 사용자의 크롬 프로필 폴더 이름(`profiles`, `Profile 1`). 작업공간을 만들 때 정하고 닫을 때까지 남는다(`contexts`처럼 창이 닫혀도 남는다).
    pub bindings: HashMap<String, String>,
    /// 프로필 폴더 이름 → 마지막으로 본 표시 이름(`Agent::user_profiles`). 응답과 오류 글에만 쓴다.
    pub profile_names: HashMap<String, String>,
    /// 사용자 프로필(디스크의 `Default` 프로필)의 브라우저 문맥 id: 마지막으로 확인한 것(`Agent::owner_context`).
    pub owner_context: Option<String>,
    /// 데이터 유출 잠금(`egress`).
    pub lock: crate::egress::Lock,
    /// 작업공간 탭이었는데 사용자가 자기 창으로 옮겨 사용자 탭이 된 탭(`Agent::user_moved_tab_out`). 연 탭을 따라 작업공간 탭으로 다시 올리지 않는다.
    pub taken: HashSet<String>,
    /// 작업공간 id(`Workspace::instance`) → 조종권(없으면 에이전트, `control`).
    pub control: HashMap<String, crate::ui::Control>,
    /// 작업공간 id → 에이전트의 마지막 보이는 페이지 동작.
    pub activity: HashMap<String, crate::ui::Activity>,
    /// 조종권이 막 돌아온 작업공간 id: 그 작업공간에 대한 다음 응답에 알린다(`control::RETURNED_NOTICE`).
    pub returned: HashSet<String>,
    /// 이 실행에서 정말 끝난 작업공간 id, 가장 최근 것이 끝(`ui::UiSnapshot::ended`).
    pub ended: std::collections::VecDeque<String>,
    /// 장부의 탭 중 탭 표에서 보이지 않게 된 탭 → 처음 안 보인 때. 정말 닫혔거나(`Controller::was_closed`) `MISSING_GRACE` 넘게 안 보이면 장부에서 뺀다(`prune`).
    pub missing: HashMap<String, Instant>,
}

/// 탭 표에서 보이지 않는 장부의 탭을 닫힌 것으로 보기까지 기다리는 시간(닫힘이 확인되면 기다리지 않는다).
/// 대상 id가 바뀌는 사이(렌더러 버리기, 미리 그린 페이지의 활성화) 탭이 잠깐 빠져도 작업공간이 끝난 것으로 보이지 않게 한다.
const MISSING_GRACE: Duration = Duration::from_secs(5);

pub(crate) struct Workspace {
    pub window: i64,
    /// 이 작업공간 한 번의 삶을 가리키는 id(`new_instance`). 같은 이름으로 다시 만든 작업공간은 다른 id를 받는다.
    /// 앱은 숨김 창의 주인을 이름이 아니라 이 id로 적는다: 끝난 작업공간의 창이 같은 이름의 새 작업공간 창으로 보이지 않게.
    pub instance: String,
}

static NEXT_INSTANCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 새 작업공간 id(이 실행 안에서 겹치지 않는다. 앱의 창은 실행마다 새로 만들어지므로 실행을 넘어 이어질 필요가 없다).
pub(crate) fn new_instance() -> String {
    format!("ws-{}", NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

pub struct Agent {
    weak: std::sync::Weak<Agent>,
    pub(crate) ctl: Controller,
    pub(crate) dir: PathBuf,
    pub(crate) state: Mutex<State>,
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    log: ActionLog,
    host: Mutex<Option<Arc<dyn TabHost>>>,
    pub(crate) light: crate::light::LightGate,
    pub(crate) approver: Mutex<Option<Arc<dyn crate::consent::Approver>>>,
    /// 확인 창은 한 번에 하나만.
    pub(crate) ask_lock: AsyncMutex<()>,
    /// 확인 창의 대기 시간과 재질문 간격(제품은 기본값, 시험이 줄인다).
    pub(crate) prompt_timing: Mutex<crate::consent::PromptTiming>,
    pub(crate) pairing: crate::pairing::Pairing,
    /// 설정 잠금(`lock`). 앱이 시작할 때 걸고, 걸지 않은 라이브러리·시험은 파일을 그대로 쓴다.
    pub(crate) sealer: std::sync::OnceLock<Arc<tabripple_core::seal::Sealer>>,
    /// 작업공간 저장·복원의 상태(`wspersist`).
    pub(crate) ws_store: crate::wspersist::Store,
    /// 실행 중인 명령 수(작업공간별). 앱의 표시기가 돌아가는지를 정한다(`ui`).
    pub(crate) running: Arc<crate::ui::RunCounts>,
    /// 앱의 표시기가 구독하는 상태(`ui`).
    pub(crate) ui_tx: tokio::sync::watch::Sender<crate::ui::UiSnapshot>,
    /// 포커스 에뮬레이션을 이미 켠 CDP 세션(`ui::Agent::ensure_focus_emulation`).
    pub(crate) emulated: Mutex<HashSet<String>>,
    /// CDP 세션마다 지금 화면 받기(`Page.startScreencast`)를 켠 미리보기의 번호(`ui::Agent::start_preview`). 켜고 끄는 일은 이 잠금 안에서 차례로 한다.
    pub(crate) screencasts: tokio::sync::Mutex<HashMap<String, u64>>,
    /// 조종권이 바뀔 때마다 오르는 수(`control`): 실행 중인 명령의 취소와 `wait_control`이 구독한다.
    pub(crate) control_tx: tokio::sync::watch::Sender<u64>,
    /// 상한(`make_room`)이 동결을 시작해 아직 끝나지 않은 탭.
    pub(crate) capping: Arc<Mutex<HashSet<String>>>,
}

pub(crate) fn s<'a>(p: &'a Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(Value::as_str)
}

pub(crate) fn b(p: &Value, k: &str) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(false)
}

/// `open`(`tabs.open`)이 탭을 열 작업공간: 준 이름, 주지 않으면 기본 작업공간. 사용자 창에 열면(`user_window`) None.
pub(crate) fn open_workspace(p: &Value) -> Option<String> {
    (!b(p, "user_window")).then(|| s(p, "workspace").unwrap_or(DEFAULT_WORKSPACE).to_string())
}

pub(crate) fn n(p: &Value, k: &str) -> Option<u64> {
    p.get(k).and_then(Value::as_u64)
}

pub(crate) async fn until<F: FnMut() -> bool>(ms: u64, mut f: F) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Agent {
    /// `dir`은 설정·기록·스크린샷을 두는 폴더(`<데이터 폴더>/tabripple`).
    pub fn new(ctl: Controller, dir: &Path) -> Arc<Agent> {
        let _ = std::fs::create_dir_all(dir);
        // 예전 판이 디스크에 남긴 에이전트 스크린샷을 지운다(지금은 응답에만 싣는다)
        let _ = std::fs::remove_dir_all(dir.join("agent-shots"));
        let log = ActionLog::new(dir.join("agent.log"), ctl.vault());
        let agent = Arc::new_cyclic(|weak| Agent {
            weak: weak.clone(),
            ctl,
            dir: dir.to_path_buf(),
            state: Mutex::new(State::default()),
            locks: Mutex::new(HashMap::new()),
            log,
            host: Mutex::new(None),
            light: crate::light::LightGate::new(),
            approver: Mutex::new(None),
            ask_lock: AsyncMutex::new(()),
            prompt_timing: Mutex::new(Default::default()),
            pairing: crate::pairing::Pairing::new(dir),
            sealer: std::sync::OnceLock::new(),
            ws_store: Default::default(),
            running: Default::default(),
            ui_tx: tokio::sync::watch::channel(Default::default()).0,
            emulated: Mutex::new(HashSet::new()),
            screencasts: tokio::sync::Mutex::new(HashMap::new()),
            control_tx: tokio::sync::watch::channel(0).0,
            capping: Default::default(),
        });
        agent.sync_busy_idle();
        agent.spawn_guard();
        agent.spawn_script_reaper();
        agent.spawn_cap_keeper();
        agent.spawn_ui();
        agent
    }

    /// 살아 있는 작업공간 탭을 상한 안으로 맞추는 작업(`make_room`): 작업공간 탭이 연 팝업, 쉬는 시간이 끝난 탭이 상한을 넘기면 오래 안 쓴 탭을 재운다.
    fn spawn_cap_keeper(self: &Arc<Self>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let agent = Arc::downgrade(self);
        rt.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(agent) = agent.upgrade() else { break };
                agent.make_room(None);
            }
        });
    }

    /// `cli` 스크립트 작업공간 `name`을 쓰는 에이전트 프로세스를 적는다(`pairing::script_invoker`, 작업공간 이름의 열쇠와 같은 프로세스).
    pub(crate) fn note_script_owner(&self, name: &str, chain: &[crate::pairing::Proc]) {
        if let Some(p) = crate::pairing::script_invoker(chain) {
            self.state.lock().unwrap().script_owners.insert(name.to_string(), (p.pid, p.start));
        }
    }

    /// 스크립트 작업공간 `name`을 쓰는 연결이 열렸다. 돌려준 표가 사라지면(연결이 끝나면) 놓는다.
    pub(crate) fn script_connection(self: &Arc<Self>, name: &str) -> ScriptConn {
        *self.state.lock().unwrap().script_conns.entry(name.to_string()).or_default() += 1;
        ScriptConn { agent: self.clone(), name: name.to_string() }
    }

    fn spawn_script_reaper(self: &Arc<Self>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let agent = Arc::downgrade(self);
        rt.spawn(async move {
            loop {
                tokio::time::sleep(SCRIPT_REAP_EVERY).await;
                let Some(agent) = agent.upgrade() else { break };
                // 쓰지 않은 지 오래된 작업공간과, 쓰던 에이전트 프로세스가 끝난 `cli` 작업공간(그 프로세스는 다시 이어 쓸 수 없다)
                let reapable = |st: &State, name: &str| st.script_touched.get(name).is_some_and(|t| t.elapsed() >= SCRIPT_IDLE) || st.script_owner_gone(name);
                let names: Vec<String> = {
                    let st = agent.state.lock().unwrap();
                    st.script_touched.keys().chain(st.script_owners.keys()).filter(|n| reapable(&st, n)).cloned().collect::<HashSet<_>>().into_iter().collect()
                };
                for name in names {
                    let _guard = agent.lock_tab(&format!("script-use:{name}")).await;
                    if !reapable(&agent.state.lock().unwrap(), &name) {
                        continue;
                    }
                    match agent.under_control(&name, agent.workspace_close(&name, CloseBy::Agent)).await {
                        Ok(_) | Err(RpcError { kind: Kind::NotFound, .. }) => {
                            agent.state.lock().unwrap().forget_finished_script(&name);
                        }
                        Err(e) if matches!(e.kind, Kind::UserInControl | Kind::Stopped) => (),
                        Err(e) => tabripple_core::trace::log(format!("agent: idle script workspace cleanup failed ({})", e.kind.as_str())),
                    }
                }
            }
        });
    }

    /// 창 조작을 맡는 앱 쪽 구현을 등록한다(CEF 앱). 없으면 `window.open`으로 새 탭을 연다.
    pub fn set_tab_host(&self, host: Arc<dyn TabHost>) {
        *self.host.lock().unwrap() = Some(host);
    }

    /// 등록된 창 조작(앱이 없으면 None).
    pub(crate) fn host(&self) -> Option<Arc<dyn TabHost>> {
        self.host.lock().unwrap().clone()
    }

    /// 지금 쓰는 에이전트 설정(`agent.json`을 설정 잠금과 견준 값, `lock`).
    pub fn settings(&self) -> AgentSettings {
        self.settings_state().effective
    }

    pub fn log_path(&self) -> &Path {
        self.log.path()
    }

    /// 동작 기록을 풀어 읽는다(파일은 줄마다 암호화되어 있다). 줄마다 JSON 하나.
    pub fn read_log(&self) -> Vec<String> {
        self.log.read_lines()
    }

    pub fn controller(&self) -> &Controller {
        &self.ctl
    }

    /// 탭마다 쥔 장부의 크기(측정·시험용): 에이전트 탭 수, 요소 번호 수, 마지막 `eval` 결과의 글자 수, 기억하는 세션 수.
    #[doc(hidden)]
    pub fn debug_counts(&self) -> Value {
        let st = self.state.lock().unwrap();
        json!({
            "agent_tabs": st.agent_tabs.len(),
            "workspaces": st.workspaces.len(),
            "refs": st.regs.values().map(Registry::len).sum::<usize>(),
            "ref_tabs": st.regs.len(),
            "eval_cache_chars": st.eval_cache.values().map(|c| c.text.len()).sum::<usize>(),
            "sessions": st.sessions.len(),
        })
    }

    /// 요청 하나를 처리하고 기록을 남긴다(앱 안에서 부르는 경우: 클라이언트 없음).
    /// 클라이언트 없는 `workspace.close`는 앱의 '종료' 단추다: 사용자가 끝내는 길(`user_end_workspace`)로 간다(조종권을 따르지 않는다).
    pub async fn call(&self, method: &str, params: Value) -> Res<Value> {
        self.call_as(None, method, params).await
    }

    /// 클라이언트가 보낸 요청 하나를 처리하고 기록을 남긴다. 기록에는 클라이언트 id와 작업공간이 함께 남는다.
    pub async fn call_as(&self, client: Option<ClientId>, method: &str, params: Value) -> Res<Value> {
        if is_user_method(method) {
            return self.call_user(client, method, &params);
        }
        // 앱 안에서 부른 작업공간 닫기(클라이언트 없음)는 사용자의 '종료' 단추다. 소켓으로 온 에이전트의 닫기는 아래에서 조종권을 따른다
        if client.is_none() && method == "workspace.close" {
            let name = s(&params, "name").unwrap_or(DEFAULT_WORKSPACE).to_string();
            return self.user_end(&name, CloseBy::User).await;
        }
        let t0 = Instant::now();
        let cid = client.as_ref().map(|c| c.id.clone());
        // 기록과 알림을 붙이는 데서도 "지금 탭"을 세션 기준으로 찾으므로 클라이언트 범위 안에서 끝까지 처리한다
        CLIENT
            .scope(client, async {
                let scope_key = if matches!(method, "workspace.create" | "workspace.close") { "name" } else { "workspace" };
                let script_space = s(&params, scope_key).map(str::trim).filter(|name| name.starts_with(SCRIPT_PREFIX));
                if CLIENT.with(Option::is_some) && script_space.is_some_and(|name| !crate::server::compact::owns(name)) {
                    // `workspace list`는 남의 실행이 만든 작업공간도 보여 주므로 "없다"고만 하면 목록과 어긋나 보인다: 왜 못 건드리는지 말한다
                    return Err(RpcError::not_found(
                        "not this run's workspace: a script workspace is used only inside the run that made it and closes when that run finishes, its process exits, or after 20 minutes idle",
                    ));
                }
                let _script_use = match script_space {
                    Some(name) => Some(self.lock_tab(&format!("script-use:{name}")).await),
                    None => None,
                };
                // 사라진 탭을 장부에서 빼고 에이전트 탭이 연 탭을 같은 작업공간으로 올린 뒤에 이 요청이 어느 작업공간의 것인지 어림한다
                self.prune();
                // 탭을 다루는 명령은 여기서 탭을 한 번만 찾고, 조종권 확인·취소 감시·동결 유예·실제 동작이 모두 그 탭을 쓴다(찾은 탭 id를 요청 값에 박는다).
                // 탭을 주지 않은 호출은 이 세션의 "지금 탭"을 쓰는데, 동시에 온 다른 호출이 그 사이 지금 탭을 다른 작업공간(사용자가 조작하는 곳)으로 바꿀 수 있다:
                // 다시 찾으면 확인은 작업공간 A로 하고 동작은 B에서 하게 된다
                // 인자 형식이 도구 표와 다르면(`"max_chars":"16"`) 기본값으로 조용히 실행하지 않고 거절한다(MCP도 같은 검사를 먼저 한다)
                let bad_types = crate::tools::by_rpc(method).and_then(|t| crate::tools::check_types(t, &params).err()).map(RpcError::invalid);
                let (pinned, early) = match bad_types {
                    Some(e) => (params.clone(), Some(e)),
                    None => match self.pin_tab(method, params.clone()) {
                        Ok(p) => (p, None),
                        Err(e) => (params.clone(), Some(e)),
                    },
                };
                let scope = self.command_scope(method, &pinned);
                // 조종권이 사용자에게 있는(또는 중지된) 작업공간의 페이지·탭 명령은 곧바로 거절한다. 실행 중에 조종권이 떠나면 취소한다(`control`).
                // 작업공간을 처음 만드는 `open`도 만든 작업공간의 조종권을 따른다(`gate`는 작업공간 이름이다)
                let gate = self.gate_of(method, scope.as_ref());
                let mut r = match early.or_else(|| gate.as_deref().and_then(|g| self.control_refusal_named(g))) {
                    Some(e) => Err(e),
                    None => {
                        // 실제로 일하는 명령은 끝날 때까지 센다(표시기의 도는 표시). 끝나거나 실패하거나 취소돼도 표가 줄어든다.
                        // 작업공간 탭을 다루는 명령은 그 탭을 쉬는 시간과 상관없이 동결·폐기에서 빼 둔다(호출이 끝나면 풀린다).
                        let _running = scope.as_ref().map(|(ws, _)| self.running.enter(ws.clone()));
                        let _lease = scope.as_ref().and_then(|(ws, tab)| tab.as_ref().filter(|_| ws.is_some()).map(|t| self.in_flight(t)));
                        self.cancellable(gate.as_deref(), self.dispatch(method, &pinned)).await
                    }
                };
                let outcome = match &r {
                    Ok(_) => "ok".to_string(),
                    // 호출한 쪽은 전체 메시지를 받지만, 기록에는 요청한 값이 든 자리를 가린 메시지만 남긴다
                    Err(e) => format!("{}: {}", e.kind.as_str(), crate::actionlog::scrub(e.log_message(), &params)),
                };
                let ws = self.log_scope(method, &pinned, &r);
                self.log.record(method, &params, &outcome, t0.elapsed().as_millis(), json!({ "client": cid, "ws": ws }));
                self.attach_notices(method, &pinned, &mut r);
                // 조종권이 돌아온 뒤 그 작업공간에 대한 첫 응답: 사용자가 페이지를 바꿨을 수 있다고 알린다
                if gate.as_deref().is_some_and(|g| self.take_returned(g)) {
                    crate::control::attach_returned(&mut r);
                }
                if let Some(name) = script_space {
                    let mut st = self.state.lock().unwrap();
                    if st.workspaces.contains_key(name) || st.contexts.contains_key(name) || st.bindings.contains_key(name) {
                        st.script_touched.insert(name.to_owned(), Instant::now());
                    } else {
                        st.script_touched.remove(name);
                    }
                }
                r
            })
            .await
    }

    /// 탭을 다루는 명령(`page.*`, 탭 고르기·닫기)이면 탭을 찾아 그 id를 요청 값의 `tab`에 넣어 돌려준다(`call_as`가 탭을 한 번만 찾게). 찾지 못하면 그 오류.
    /// 다른 명령은 요청 값을 그대로 돌려준다.
    pub(crate) fn pin_tab(&self, method: &str, mut p: Value) -> Res<Value> {
        if !(method.starts_with("page.") || matches!(method, "tabs.activate" | "tabs.close" | "tabs.hold" | "tabs.release")) {
            return Ok(p);
        }
        if p.is_null() {
            p = json!({});
        }
        if !p.is_object() {
            return Err(RpcError::invalid("params must be an object"));
        }
        let tab = self.resolve_tab(&p)?;
        p["tab"] = json!(tab);
        Ok(p)
    }

    /// 사용자만 쓰는 요청(`is_user_method`)을 처리한다. 프로그램 허락 없이 받는 요청이라, 이 길은 허락 목록 조회·취소 말고는 아무것도 하지 않는다:
    /// 탭을 찾거나 정리하지 않고, 막은 일 알림(`notices`: 에이전트 탭의 주소 조각이 든다)을 싣지도 가져가지도 않는다. 동작 기록만 남긴다(작업공간 칸 없이).
    fn call_user(&self, client: Option<ClientId>, method: &str, p: &Value) -> Res<Value> {
        let t0 = Instant::now();
        let cid = client.as_ref().map(|c| c.id.clone());
        let r = match method {
            CLIENTS => {
                let (clients, ignored) = self.approved_clients();
                Ok(json!({ "clients": clients, "ignored": ignored, "inherited": self.inherited_clients(), "inherit_enabled": self.settings().inherit_clients }))
            }
            CLIENTS_REVOKE => {
                let which = s(p, "which").unwrap_or("");
                self.revoke_clients(which).map(|gone| json!({ "revoked": gone })).map_err(|e| {
                    // 물려받은 연결의 id를 준 경우: 그 연결은 저장된 허락이 아니라서 물려준 쪽을 취소해야 끊긴다
                    let q = which.trim().to_ascii_lowercase();
                    match self.inherited_clients().into_iter().find(|l| !q.is_empty() && l.id.starts_with(&q)) {
                        Some(l) => RpcError::invalid(format!(
                            "{} is not a saved approval: it inherited the approval of {} (id {}). Revoke {} to cut it off, or turn off inheritance in the app's settings",
                            l.id, l.parent_program, l.inherited_from, l.inherited_from
                        )),
                        None => RpcError::invalid(e),
                    }
                })
            }
            _ => Err(RpcError::invalid(format!("unknown method {method:?}"))),
        };
        let outcome = match &r {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("{}: {}", e.kind.as_str(), crate::actionlog::scrub(e.log_message(), p)),
        };
        self.log.record(method, p, &outcome, t0.elapsed().as_millis(), json!({ "client": cid }));
        r
    }

    /// 요청이 아닌 일(허락 물려받기, `pairing`)을 동작 기록에 남긴다. 요청 값은 없고, `extra`에는 주소·비밀 값을 넣지 않는다.
    pub(crate) fn record_event(&self, method: &str, extra: Value) {
        self.log.record(method, &json!({}), "ok", 0, extra);
    }

    /// 기록에 남길 동작의 자리: 작업공간 이름, `(user window)`(사용자 창에 연 에이전트 탭), `(user tabs)`, `(web_read)`.
    fn log_scope(&self, method: &str, p: &Value, r: &Res<Value>) -> Option<String> {
        if method == crate::control::HANDOFF || method == crate::control::WAIT_CONTROL {
            return Some(s(p, "workspace").unwrap_or("(current)").to_string());
        }
        if method.starts_with("workspace.") {
            return Some(s(p, "name").unwrap_or(DEFAULT_WORKSPACE).to_string());
        }
        if method.starts_with("profile.") {
            return Some("(profiles)".into());
        }
        if method == "web.read" && !r.as_ref().is_ok_and(|v| v["engine"] == "chromium-tab") {
            return Some("(web_read)".into());
        }
        if method == "tabs.open" || method == "web.read" {
            if let Ok(v) = r {
                if let Some(w) = v.get("workspace").and_then(Value::as_str) {
                    return Some(w.to_string());
                }
            }
            return Some(if b(p, "user_window") { "(user window)".into() } else { s(p, "workspace").unwrap_or(DEFAULT_WORKSPACE).to_string() });
        }
        if method == "tabs.list" || method == "status" || method == ACTIVITY {
            return s(p, "workspace").map(String::from);
        }
        let tab = r.as_ref().ok().and_then(|v| v.get("tab").and_then(Value::as_str).map(String::from)).or_else(|| self.resolve_tab(p).ok())?;
        let st = self.state.lock().unwrap();
        Some(match st.agent_tabs.get(&tab) {
            Some(Some(w)) => w.clone(),
            Some(None) => "(user window)".into(),
            None => "(user tabs)".into(),
        })
    }

    pub(crate) async fn dispatch(&self, method: &str, p: &Value) -> Res<Value> {
        match method {
            crate::control::HANDOFF => self.op_handoff(p),
            crate::control::WAIT_CONTROL => self.op_wait_control(p).await,
            "status" => Ok(self.status()),
            "tabs.list" => Ok(self.tabs_list(p).await),
            "page.current" => Ok(json!({"tab": self.resolve_tab(p)?})),
            "tabs.open" => self.tabs_open(p).await,
            "tabs.activate" => self.tabs_activate(p).await,
            "tabs.close" => self.tabs_close(p).await,
            "tabs.hold" => self.tabs_hold(p, true).await,
            "tabs.release" => self.tabs_hold(p, false).await,
            "workspace.create" => self.workspace_create(p).await,
            "workspace.list" => Ok(self.workspace_list()),
            // 에이전트가 닫는다(조종권이 에이전트에게 있을 때만 여기 온다: `gate_of`)
            "workspace.close" => self.workspace_close(s(p, "name").unwrap_or(DEFAULT_WORKSPACE), CloseBy::Agent).await,
            "profile.list" => self.profile_list().await,
            "web.read" => self.web_read(p).await,
            ACTIVITY => Ok(self.activity(p)),
            m if m.starts_with("page.") => self.page_op(m, p).await,
            _ => Err(RpcError::invalid(format!("unknown method {method:?}"))),
        }
    }

    /// 작업공간별 활동 요약(`tabripple activity`). 기록은 앱의 키로 줄마다 암호화되어 있어 앱이 풀어 요약해 준다:
    /// 명령줄은 키를 받지 않는다(키체인 키를 두 번째 실행 파일, 그것도 에이전트가 늘 부르는 명령에 열어 주지 않는다).
    /// 허락받은 클라이언트만 소켓에 닿으므로 요약도 그들만 받는다. 요약에는 값과 주소가 없다(사이트 이름, 동작, 결과, 클라이언트 id).
    fn activity(&self, p: &Value) -> Value {
        let text = self.log.read_all_lines().join("\n");
        let sum = crate::audit::summarize(&text, s(p, "workspace"));
        json!({ "workspaces": crate::audit::to_json(&sum), "text": crate::audit::render(&sum) })
    }

    // ---- 조회 ----

    pub(crate) fn view(&self, id: &str) -> Option<TabView> {
        self.ctl.list_tabs().into_iter().find(|t| t.id == id)
    }

    /// 탭 목록을 가져오면서, 그사이 대상 id가 바뀐 탭(크로미움이 동결 탭의 렌더러를 버렸다)의 장부를 새 id로 옮긴다(`State::rekey`).
    /// 목록과 바뀐 id를 한 번에 받고 장부를 쥔 채 옮기므로, 목록에 새 id만 있는 탭이 옛 id로 쥔 소속·주인·붙들기·지금 탭을 잃는 틈이 없다.
    /// 장부(`state`)를 쥔 채 부른다.
    pub(crate) fn tabs_synced(&self, st: &mut State) -> Vec<TabView> {
        let (tabs, renamed) = self.ctl.list_tabs_synced();
        for (old, new) in renamed {
            st.rekey(&old, &new);
            // 옛 id로 일하는 호출이 있으면 새 id의 호출이 그 뒤에 서도록 잠금도 따라간다
            let mut locks = self.locks.lock().unwrap();
            if let Some(l) = locks.remove(&old) {
                locks.insert(new, l);
            }
        }
        tabs
    }

    /// 사라진 탭을 장부에서 빼고, 에이전트의 탭이 연 탭(팝업·`target=_blank`)을 같은 작업공간의 에이전트 탭으로 올린다.
    /// (가운데·Cmd+클릭 탭은 `links.rs`가 만든 순간부터 장부에 있다.)
    /// 탭 표에서 잠깐 안 보이는 탭은 지우지 않는다: 정말 닫혔거나(`Controller::was_closed`) `MISSING_GRACE` 넘게 안 보일 때만 지운다.
    /// 대상 id가 바뀐 탭은 그 전에 새 id로 옮겨진다(`tabs_synced`). 마지막 탭이 지워진 작업공간은 끝난 것이다(`State::end_workspace`).
    pub(crate) fn prune(&self) {
        let ended = {
            let mut st = self.state.lock().unwrap();
            let tabs = self.tabs_synced(&mut st);
            let alive: HashSet<&str> = tabs.iter().map(|t| t.id.as_str()).collect();
            let now = Instant::now();
            // 장부가 가리키는 탭 중 탭 표에 없는 것
            let mut referenced: HashSet<String> = HashSet::new();
            referenced.extend(st.agent_tabs.keys().cloned());
            referenced.extend(st.regs.keys().cloned());
            referenced.extend(st.notices.keys().cloned());
            referenced.extend(st.owners.keys().cloned());
            referenced.extend(st.holds.keys().cloned());
            referenced.extend(st.dialogs.keys().cloned());
            referenced.extend(st.eval_cache.keys().cloned());
            referenced.extend(st.taken.iter().cloned());
            referenced.extend(st.sessions.values().flat_map(|s| s.current.values().cloned()));
            referenced.retain(|id| !alive.contains(id.as_str()));
            let mut gone: HashSet<String> = HashSet::new();
            for id in &referenced {
                let since = *st.missing.entry(id.clone()).or_insert(now);
                if self.ctl.was_closed(id) || now.duration_since(since) >= MISSING_GRACE {
                    gone.insert(id.clone());
                }
            }
            st.missing.retain(|id, _| referenced.contains(id) && !gone.contains(id));
            let lost: HashSet<String> = st.agent_tabs.iter().filter(|(id, _)| gone.contains(*id)).filter_map(|(_, ws)| ws.clone()).collect();
            let keep = |id: &String| !gone.contains(id);
            st.agent_tabs.retain(|id, _| keep(id));
            st.regs.retain(|id, _| keep(id));
            st.read_layouts.retain(|id, _| keep(id));
            st.notices.retain(|id, _| keep(id));
            st.owners.retain(|id, _| keep(id));
            st.holds.retain(|id, until| keep(id) && *until > now);
            st.dialogs.retain(|id, _| keep(id));
            st.eval_cache.retain(|id, _| keep(id));
            // 잠든 탭의 요소 번호는 되살아난 페이지(새 문서)에서 쓸 수 없다: 장부를 비운다(번호 차례는 남아 옛 번호는 `stale`로 답한다)
            for t in tabs.iter().filter(|t| t.frozen) {
                if let Some(r) = st.regs.get_mut(&t.id) {
                    r.forget_all();
                }
            }
            st.taken.retain(|id| keep(id));
            for s in st.sessions.values_mut() {
                s.current.retain(|_, tab| keep(tab));
            }
            for (id, ws) in adopt_openees(&mut st, &tabs) {
                self.own(&mut st, &id, ws);
                // 연 탭의 주인 세션이 같은 세션이다
                if let Some(opener) = tabs.iter().find(|t| t.id == id).and_then(|t| t.opener.clone()) {
                    st.inherit_owner(&id, &opener);
                }
            }
            // 마지막 탭이 정말 닫힌 작업공간은 끝났다(만드는 중인 작업공간은 장부에 탭이 올라간 적이 없어 여기 오지 않는다)
            let mut ended = Vec::new();
            for name in lost {
                if !st.agent_tabs.values().any(|w| w.as_deref() == Some(name.as_str())) {
                    if let Some(id) = st.end_workspace(&name) {
                        ended.push((name, id));
                    }
                }
            }
            ended
        };
        for (name, id) in &ended {
            tabripple_core::trace::log(format!("agent: workspace {name:?} ({id}) ended: its last tab closed"));
        }
        if !ended.is_empty() {
            self.ended_changed();
        }
    }

    /// 아무도 보지 않는 작업공간 탭(조종권이 에이전트에게 있는 작업공간의 탭). 사용자가 조종권을 쥐었거나 중지한 작업공간의 탭, 사용자가 가져간 탭은 빠진다.
    fn unattended_tabs(st: &State) -> HashSet<String> {
        st.agent_tabs
            .iter()
            .filter(|(_, ws)| ws.as_deref().and_then(|w| st.instance_of(w)).is_some_and(|i| st.control_of(&i) == crate::ui::Control::Agent))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// 컨트롤러에 아무도 보지 않는 작업공간 탭을 알린다: 창의 보던 탭이어도 쉬는 시간이 지나면 동결 대상이다(`Controller::set_unattended`).
    /// 그중 작업공간마다 에이전트가 지금 일하는 탭(`working_tabs`)은 쉬는 시간·예산·상한으로 재우지 않게 함께 알린다.
    pub(crate) fn sync_unattended(&self) {
        self.publish_unattended(&self.state.lock().unwrap());
    }

    /// `sync_unattended`의 본체. 장부(`state`)를 쥔 채 부른다: 장부를 읽은 그 잠금 안에서 알리므로, 먼저 읽은 낡은 목록이
    /// 그 뒤의 조종권 변화(사용자가 가져감)를 알린 새 목록을 덮지 못한다. 조종권을 바꾸는 곳은 바꾼 그 잠금 안에서 부른다.
    pub(crate) fn publish_unattended(&self, st: &State) {
        let ids = Self::unattended_tabs(st);
        let tabs = self.ctl.list_tabs();
        let used = tabs.iter().filter(|t| ids.contains(&t.id)).filter_map(|t| {
            let ws = st.agent_tabs.get(&t.id).cloned().flatten()?;
            // 에이전트가 쓴 때(`touch`). 에이전트가 아직 쓰지 않은 탭(방금 뜬 팝업)은 열린 때로 본다
            Some((ws, t.id.clone(), self.ctl.last_used(&t.id).unwrap_or(t.last_active)))
        });
        let keep = working_tabs(used, tabripple_core::util::now_ms());
        self.ctl.set_unattended(ids, keep);
    }

    /// 살아 있는 작업공간 탭을 상한(작업공간마다 `LIVE_PER_WORKSPACE`, 모두 합쳐 `LIVE_TOTAL`) 안으로 맞춘다. `opening`이면 그 작업공간에 탭을 하나 더 연다고 보고 센다.
    /// 넘는 만큼 재울 탭을 고르고(`pick_victims`) 그 동결을 뒤에서 시작할 뿐 기다리지 않는다: 탭을 여는 호출은 동결을 기다리지 않고 곧바로 연다.
    /// 그래서 상한은 진행 중인 동결 수만큼 잠깐 넘을 수 있고, 진행 중인 동결은 곧 빠질 탭이라 세지 않으며, 1초마다 도는 작업(`spawn_cap_keeper`)이 다시 맞춘다.
    /// 고를 탭은 아무도 보지 않는 탭 가운데 붙들지 않았고 호출이 진행 중이 아니며 자동 동결이 건너뛰지 않을 탭이다(`Controller::agent_may_freeze`).
    /// 쉬는 시간(`busy_secs`) 안에 쓴 탭도 고른다: 일하는 동안에는 연 탭이 모두 쉬는 시간 안이라 그것을 빼면 상한이 맞지 않는다. 고를 탭이 없으면 그대로 둔다.
    /// 탭을 닫지 않는다: 에이전트가 다시 쓰면 되살아난다.
    pub(crate) fn make_room(&self, opening: Option<&str>) {
        let victims = {
            let st = self.state.lock().unwrap();
            // 고르기와 시작 표시를 한 잠금 안에서 한다: 탭을 여는 호출과 1초마다 도는 작업이 같은 초과분으로 탭을 둘씩 재우지 않게
            let mut capping = self.capping.lock().unwrap();
            let unattended = Self::unattended_tabs(&st);
            let live: Vec<(String, String)> = self
                .ctl
                .list_tabs()
                .into_iter()
                .filter(|t| t.attached && !t.frozen)
                .filter_map(|t| st.agent_tabs.get(&t.id).cloned().flatten().map(|ws| (t.id, ws)))
                .collect();
            let going: HashSet<String> = live.iter().map(|(id, _)| id).filter(|id| capping.contains(*id) || self.ctl.is_freezing(id)).cloned().collect();
            let mut candidates: Vec<(u64, String, String)> = live
                .iter()
                .filter(|(id, _)| unattended.contains(id) && !going.contains(id) && !self.ctl.is_held(id) && !self.ctl.is_private_tab(id) && self.ctl.agent_may_freeze(id))
                .map(|(id, ws)| (self.ctl.last_used(id).unwrap_or(0), id.clone(), ws.clone()))
                .collect();
            candidates.sort();
            let candidates: Vec<(String, String)> = candidates.into_iter().map(|(_, id, ws)| (id, ws)).collect();
            let victims = pick_victims(&live, &going, &candidates, opening);
            capping.extend(victims.iter().cloned());
            victims
        };
        for id in victims {
            let (ctl, capping) = (self.ctl.clone(), self.capping.clone());
            tokio::spawn(async move {
                let r = ctl.freeze_auto(&id).await;
                if !matches!(r, Some(tabripple_core::freeze::FreezeOutcome::Frozen { .. })) {
                    tabripple_core::trace::log(format!("agent: could not put workspace tab {} to sleep for the live tab cap: {r:?}", &id[..id.len().min(8)]));
                }
                capping.lock().unwrap().remove(&id);
            });
        }
    }

    /// 작업공간이 끝났다: `wait_control`로 기다리던 쪽을 깨우고 표시기에 알린다.
    fn ended_changed(&self) {
        self.control_tx.send_modify(|v| *v = v.wrapping_add(1));
        self.publish_ui();
    }

    fn status(&self) -> Value {
        let mut settings = self.settings();
        settings.control_user_tabs = settings.user_tabs_controllable();
        let st = self.state.lock().unwrap();
        // 보이지 않는 사용자 탭은 수에도 넣지 않는다
        let tabs: Vec<TabView> = self.ctl.list_tabs().into_iter().filter(|t| self.cheap_visible(t, &st, &settings)).collect();
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "tabs": tabs.len(),
            "frozen_tabs": tabs.iter().filter(|t| t.frozen).count(),
            "agent_tabs": st.agent_tabs.len(),
            "workspaces": st.workspaces.keys().collect::<Vec<_>>(),
            "user_tabs": if settings.user_tabs_visible() { "visible" } else { "hidden" },
            "egress_locked": st.lock.active(tabripple_core::util::now_ms()),
            "settings": settings,
            "settings_file": self.dir.join("agent.json"),
            "clients_file": self.pairing.store_path(),
            "log": self.log.path(),
            "light_engine": crate::light::helper_path(),
        })
    }

    // ---- 사용자 탭을 보여도 되는가 ----

    /// 빠른 검사: 에이전트 탭이거나, 설정이 사용자 탭을 보이게 했고 시크릿이 아니며 주소가 숨길 사이트가 아니다
    /// (사용자가 적은 `sensitive_sites`, `hide_sensitive_sites`면 기본 민감 목록·내부 화면까지). 문서 종류(no-store)는 `doc_visible`이 본다.
    pub(crate) fn cheap_visible(&self, t: &TabView, st: &State, s: &AgentSettings) -> bool {
        if let Some(workspace) = st.agent_tabs.get(&t.id) {
            return workspace.as_deref().filter(|w| w.starts_with(SCRIPT_PREFIX)).is_none_or(|name| {
                !CLIENT.try_with(Option::is_some).unwrap_or(false) || crate::server::compact::owns(name)
            });
        }
        s.user_tabs_visible()
                && !self.ctl.is_private_tab(&t.id)
                // 탭리플 설정 화면은 설정과 상관없이 언제나 숨긴다(화면의 열쇠를 읽거나 눌러서 설정을 바꾸지 못하게)
                && !crate::urlcheck::is_settings_url(&t.url)
                && crate::privacy::user_tab_url_visible(&t.url, &s.sensitive_sites, s.hide_sensitive_sites)
    }

    /// 사용자 탭의 지금 문서를 보여도 되는가. `hide_sensitive_sites`를 켰을 때만 디스크에 남겨도 되는 문서(또는 양식 결과)로 좁힌다:
    /// 그때는 no-store·알 수 없는 문서(은행·메일·계정 화면)가 보이지 않는다.
    async fn doc_visible(&self, t: &TabView) -> bool {
        if t.url == "about:blank" || !self.settings().hide_sensitive_sites {
            return true;
        }
        matches!(tokio::time::timeout(Duration::from_secs(3), self.ctl.doc_kind_now(&t.id)).await, Ok(Ok(DocKind::Plain | DocKind::Post)))
    }

    /// 이 탭을 지금 에이전트에게 보여도 되는가(목록·읽기·조작 모두 이 검사를 거친다). 보이지 않으면 없는 탭과 같은 오류를 낸다.
    pub(crate) async fn check_visible(&self, id: &str) -> Res<()> {
        let hidden = || RpcError::not_found(format!("no tab with id {:?}; list them with tabs", &id[..id.len().min(8)]));
        let settings = self.settings();
        let t = self.view(id).ok_or_else(hidden)?;
        let (agent, cheap) = {
            let st = self.state.lock().unwrap();
            (st.agent_tabs.contains_key(id), self.cheap_visible(&t, &st, &settings))
        };
        if cheap && (agent || self.doc_visible(&t).await) {
            return Ok(());
        }
        Err(hidden())
    }

    /// 에이전트가 연 탭인가(작업공간 창의 탭, 사용자 창에 연 에이전트 탭). 앱이 바깥에서 온 주소를 열 창을 고를 때 쓴다.
    pub fn is_agent_tab(&self, id: &str) -> bool {
        let mut st = self.state.lock().unwrap();
        self.tabs_synced(&mut st);
        st.agent_tabs.contains_key(id)
    }

    /// 이 탭이 속한 작업공간 이름(작업공간의 탭이 아니면 None).
    pub fn workspace_of_tab(&self, id: &str) -> Option<String> {
        self.state.lock().unwrap().agent_tabs.get(id).cloned().flatten()
    }

    /// 이 탭이 속한 작업공간의 id(`Workspace::instance`). 작업공간의 탭이 아니거나 그 작업공간이 이미 끝났으면 None.
    pub fn workspace_instance_of_tab(&self, id: &str) -> Option<String> {
        let st = self.state.lock().unwrap();
        let name = st.agent_tabs.get(id).cloned().flatten()?;
        st.workspaces.get(&name).map(|w| w.instance.clone())
    }

    /// 사용자가 작업공간 탭 `id`를 자기 창(사용자 창)으로 옮겼다: 그 탭은 이제 사용자의 탭이다. 사용자가 탭을 가져간 것과 같다.
    /// 작업공간에서 빠지고(표시기·미리보기·작업공간 목록에서 사라진다), 세션 파일에 다시 들고, 붙들기·포커스 에뮬레이션·세션의 지금 탭에서도 빠진다.
    /// 에이전트는 이 탭을 다른 사용자 탭처럼만 다룬다(`control_user_tabs`). 작업공간 탭이 아니었으면 false.
    pub fn user_moved_tab_out(&self, id: &str) -> bool {
        let ws = {
            let mut st = self.state.lock().unwrap();
            let Some(ws) = st.agent_tabs.get(id).cloned().flatten() else { return false };
            st.agent_tabs.remove(id);
            st.owners.remove(id);
            st.holds.remove(id);
            st.taken.insert(id.to_string());
            for s in st.sessions.values_mut() {
                s.current.retain(|_, t| t != id);
            }
            // 작업공간의 마지막 탭이었다: 사용자가 가져가 작업공간에 남은 탭이 없으니 작업공간은 끝났다
            if !st.agent_tabs.values().any(|w| w.as_deref() == Some(ws.as_str())) {
                st.end_workspace(&ws);
            }
            // 사용자의 창에 든 탭이다: 진행 중인 동결이 곧바로 알게 한다
            self.publish_unattended(&st);
            ws
        };
        self.control_tx.send_modify(|v| *v = v.wrapping_add(1));
        // 이제 사용자의 탭이다: 에이전트 동작 장부를 지운다(그 탭의 누르기는 사용자의 것, `Controller::agent_clear`)
        self.ctl.agent_clear(&[id.to_string()]);
        self.ctl.return_to_session(id);
        // 포커스 에뮬레이션을 끈다(켜 두었는지와 상관없이: 주기 작업이 그 사이 기록을 지웠을 수 있다). 켠 채 두면 보이는 탭으로 보여 영영 동결되지 않는다
        if let Ok(session) = self.ctl.session_of(id) {
            self.emulated.lock().unwrap().remove(&session);
            let ctl = self.ctl.clone();
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    let _ = ctl.cdp().page(&session, "Emulation.setFocusEmulationEnabled", json!({ "enabled": false })).await;
                });
            }
        }
        tabripple_core::trace::log(format!("agent: the user moved tab {} of workspace {ws:?} into their own window; it is a user tab now", &id[..id.len().min(8)]));
        self.publish_ui();
        true
    }

    /// 사용자가 작업공간 탭 `beside`의 창에서 새 탭(Cmd+T)을 열었고 앱이 그 탭 `id`를 그 창에 만들었다(이름 붙은 프로필의 작업공간 창을 직접 조작하는 중).
    /// 그 탭은 작업공간 프로필에 열리므로 사용자 탭으로 두지 않고 `beside`와 같은 작업공간·같은 주인 세션의 탭으로 올린다(작업공간 목록·닫기·저장이 그 탭을 안다).
    /// `beside`가 작업공간 탭이 아니면(그 사이 사용자가 가져갔다, 작업공간이 끝났다) false.
    pub fn user_opened_tab_beside(&self, id: &str, beside: &str) -> bool {
        let ws = {
            let mut st = self.state.lock().unwrap();
            let Some(ws) = st.agent_tabs.get(beside).cloned().flatten() else { return false };
            if !st.workspaces.contains_key(&ws) {
                return false;
            }
            self.own(&mut st, id, Some(ws.clone()));
            st.inherit_owner(id, beside);
            ws
        };
        tabripple_core::trace::log(format!("agent: the user opened a new tab in a window of workspace {ws:?}; it is a tab of that workspace"));
        self.publish_ui();
        true
    }

    /// 사용자가 자기 창으로 가져간 탭인가(`user_moved_tab_out`). 그 탭이 연 탭(팝업)은 처음에 작업공간 탭이 열었어도 사용자의 탭이다.
    pub fn is_taken_tab(&self, id: &str) -> bool {
        self.state.lock().unwrap().taken.contains(id)
    }

    /// 이 이름의 작업공간 id: 장부에 있으면 그것, 없으면 새 id(창을 만든 뒤 부른 쪽이 `Workspace`로 장부에 올린다).
    /// 같은 이름의 창 만들기는 `lock_creation`이 차례로 하므로 새 id가 둘 생기지 않는다.
    pub(crate) fn instance_for(&self, name: &str) -> String {
        self.state.lock().unwrap().workspaces.get(name).map(|w| w.instance.clone()).unwrap_or_else(new_instance)
    }

    /// 에이전트 작업공간 창들의 창 id. 그 창에 사용자 탭(앱이 연 설정 화면 등)이 섞여 있어도 사용자 창이 아니다(앱이 바깥에서 온 주소를 열 창을 고를 때 쓴다).
    pub fn workspace_windows(&self) -> Vec<i64> {
        self.state.lock().unwrap().workspaces.values().map(|w| w.window).collect()
    }

    /// 사용자 탭인가(에이전트가 열지 않은 탭).
    pub(crate) fn is_user_tab(&self, id: &str) -> bool {
        !self.state.lock().unwrap().agent_tabs.contains_key(id)
    }

    fn tab_json(&self, t: &TabView, st: &State) -> Value {
        let ws = st.agent_tabs.get(&t.id).cloned().flatten();
        let mut v = json!({
            "id": t.id, "url": t.url, "title": t.title, "active": t.active, "frozen": t.frozen, "loading": t.loading, "pinned": t.pinned,
            "agent": st.agent_tabs.contains_key(&t.id), "workspace": ws, "window": t.window_id, "busy": self.ctl.is_busy(&t.id),
        });
        if !t.frozen {
            if let Some(why) = self.ctl.skip_reason(&t.id) {
                v["kept_alive_by"] = json!(format!("{why:?}"));
            }
            // 라이브 앱이면 어떤 신호 때문인지(숨겨진 채 바뀐 제목 / 알림 허용)
            if let Some(why) = self.ctl.live_reason(&t.id) {
                v["live_reason"] = json!(why);
            }
        }
        // 대화 상자가 떠 있는 탭: 에이전트가 왜 막혔는지 알 수 있게 목록에 싣는다
        if let Some(d) = st.dialogs.get(&t.id) {
            v["dialog"] = d.to_json();
        }
        if let Some(until) = st.holds.get(&t.id) {
            v["held_secs"] = json!(until.saturating_duration_since(Instant::now()).as_secs());
        }
        // 이 세션이 탭을 지정하지 않을 때 쓰는 탭인가(다른 세션의 지금 탭은 알리지 않는다)
        if self.is_current_for_session(st, &t.id) {
            v["current"] = json!(true);
        }
        v
    }

    /// 이 탭이 지금 요청을 보낸 세션의 "지금 탭"인가.
    fn is_current_for_session(&self, st: &State, id: &str) -> bool {
        st.sessions.get(&current_session()).is_some_and(|s| s.current.values().any(|c| c == id))
    }

    async fn tabs_list(&self, p: &Value) -> Value {
        let want_ws = s(p, "workspace");
        let settings = self.settings();
        let candidates: Vec<(TabView, bool)> = {
            let mut st = self.state.lock().unwrap();
            let all = self.tabs_synced(&mut st);
            all.into_iter()
                .filter(|t| want_ws.is_none_or(|w| st.agent_tabs.get(&t.id).cloned().flatten().as_deref() == Some(w)))
                .filter(|t| self.cheap_visible(t, &st, &settings))
                .map(|t| {
                    let agent = st.agent_tabs.contains_key(&t.id);
                    (t, agent)
                })
                .collect()
        };
        let mut shown = Vec::new();
        for (t, agent) in candidates {
            if agent || self.doc_visible(&t).await {
                shown.push(t);
            }
        }
        let st = self.state.lock().unwrap();
        let tabs: Vec<Value> = shown.iter().map(|t| self.tab_json(t, &st)).collect();
        json!({ "tabs": tabs, "user_tabs": if settings.user_tabs_visible() { "visible" } else { "hidden" } })
    }

    /// 탭 id(앞부분만 줘도 된다)를 찾는다. 지정하지 않으면 이 클라이언트 세션이 가장 최근에 쓴 탭을 쓴다(`workspace`를 주면 그 작업공간에서 쓴 탭).
    /// "지금 탭"은 세션마다, 작업공간마다 따로 기억한다: 다른 에이전트나 다른 세션이 쓴 탭은 `tab`으로 직접 지정하지 않는 한 집지 않는다.
    /// 에이전트에게 보이지 않는 사용자 탭은 후보에 넣지 않는다(id 앞부분이 겹친다는 오류로도 있다는 사실이 드러나지 않게).
    pub(crate) fn resolve_tab(&self, p: &Value) -> Res<String> {
        let settings = self.settings();
        let script_space = s(p, "workspace").filter(|name| name.starts_with(SCRIPT_PREFIX));
        let tabs: Vec<TabView> = {
            let mut st = self.state.lock().unwrap();
            let all = self.tabs_synced(&mut st);
            all.into_iter()
                .filter(|t| script_space.is_none_or(|name| st.agent_tabs.get(&t.id).and_then(Option::as_deref) == Some(name)))
                .filter(|t| self.cheap_visible(t, &st, &settings)).collect()
        };
        if let Some(q) = s(p, "tab").map(str::trim).filter(|q| !q.is_empty()) {
            let q = q.to_ascii_lowercase();
            if let Some(t) = tabs.iter().find(|t| t.id.to_ascii_lowercase() == q) {
                return Ok(t.id.clone());
            }
            let hits: Vec<&TabView> = tabs.iter().filter(|t| t.id.to_ascii_lowercase().starts_with(&q)).collect();
            return match hits.len() {
                1 => Ok(hits[0].id.clone()),
                // 크로미움이 렌더러를 버려 대상 id가 바뀐 탭: 전에 받은 id(또는 그 앞부분)로 부르면 그 탭의 지금 id로 이어 준다(보이는 탭일 때만)
                0 => {
                    let exact = self.ctl.current_id(&q);
                    let now = if exact.eq_ignore_ascii_case(&q) { self.ctl.current_id_for_prefix(&q).unwrap_or(exact) } else { exact };
                    match tabs.iter().find(|t| t.id == now && !now.eq_ignore_ascii_case(&q)) {
                        Some(t) => Ok(t.id.clone()),
                        None => Err(RpcError::not_found(format!("no tab with id {q:?}; list them with tabs"))),
                    }
                }
                k => Err(RpcError::invalid(format!("{k} tabs start with {q:?}; give more characters"))),
            };
        }
        let sid = current_session();
        let want_ws = s(p, "workspace").map(str::trim).filter(|w| !w.is_empty());
        let st = self.state.lock().unwrap();
        let alive = |id: &str| tabs.iter().any(|t| t.id == id);
        let in_ws = |id: &str, name: &str| st.agent_tabs.get(id).cloned().flatten().as_deref() == Some(name);
        let sess = st.sessions.get(&sid);
        // 지금 탭: 작업공간을 줬으면 그 작업공간에서, 아니면 이 세션이 마지막으로 쓴 작업공간에서
        let current = match want_ws {
            Some(name) => sess.and_then(|s| s.current.get(name)).filter(|c| alive(c) && in_ws(c, name)),
            None => sess.and_then(|s| s.current.get(&s.ws)).filter(|c| alive(c)),
        };
        if let Some(c) = current {
            return Ok(c.clone());
        }
        // A named script session can be resumed from another CLI process. Its explicitly scoped tabs are the only candidates.
        if script_space.is_some() {
            if let Some(t) = tabs.iter().find(|t| t.active).or_else(|| (tabs.len() == 1).then(|| &tabs[0])) {
                return Ok(t.id.clone());
            }
        }
        // 지금 탭이 없다(닫혔거나 아직 쓴 적 없다): 이 세션이 연 에이전트 탭이 하나뿐이면 그것. 클라이언트가 없는 호출(앱 안, 시험)은 모든 에이전트 탭을 본다
        let mut mine: Vec<&String> = st
            .agent_tabs
            .keys()
            .filter(|id| alive(id))
            .filter(|id| want_ws.is_none_or(|name| in_ws(id, name)))
            .filter(|id| sid.is_empty() || st.owners.get(*id).is_some_and(|o| *o == sid))
            .collect();
        mine.sort();
        match mine.as_slice() {
            [only] => Ok((*only).clone()),
            [] if !sid.is_empty() && !st.agent_tabs.is_empty() => Err(RpcError::invalid(
                "no tab given and this client session has no current tab. Agent tabs exist, but other sessions or clients opened them: pass tab=<id> (see tabs) to use one, or open your own page first",
            )),
            [] => Err(RpcError::invalid("no tab given and no current agent tab; pass tab=<id> (see tabs) or open a page first")),
            many => Err(RpcError::invalid(format!(
                "no tab given and this client session has no current tab among its {} agent tabs; pass tab=<id> (see tabs)",
                many.len()
            ))),
        }
    }

    /// 이 세션이 `tab`을 쓴다: 그 탭이 속한 작업공간의 지금 탭이 되고, 작업공간을 지정하지 않은 다음 호출도 그리로 간다.
    pub(crate) fn note_used(&self, tab: &str) {
        let mut st = self.state.lock().unwrap();
        let ws = st.agent_tabs.get(tab).cloned().flatten();
        st.set_current(&current_session(), ws.as_deref(), tab);
    }

    /// 조작(클릭·입력·이동·닫기 등)은 에이전트가 연 탭과, `control_user_tabs`가 켜져 있으면(기본) 보이는 사용자 탭에 허용한다.
    /// 시크릿 탭·숨긴 사이트의 탭·설정 화면은 보이지 않으므로(`check_visible`) 설정과 상관없이 조작할 수 없다.
    pub(crate) fn check_control(&self, id: &str) -> Res<()> {
        if self.state.lock().unwrap().agent_tabs.contains_key(id) || self.settings().user_tabs_controllable() {
            return Ok(());
        }
        Err(RpcError::denied(format!(
            "tab {} was not opened by an agent, so it is read-only (snapshot, read, screenshot, wait). Open your own tab with open; the user turned off control_user_tabs in the TabRipple settings page, and only the user can turn it back on",
            &id[..id.len().min(8)]
        )))
    }

    /// 에이전트 탭이 사용자 프로필(모든 로그인)에서 열린 것이면, 격리를 켠 뒤에는 쓰지 못하게 한다(격리된 작업공간의 탭만 쓴다).
    pub(crate) fn check_isolation(&self, id: &str) -> Res<()> {
        if !self.settings().isolated() {
            return Ok(());
        }
        let st = self.state.lock().unwrap();
        match st.agent_tabs.get(id) {
            None => Ok(()),
            Some(Some(ws)) if st.contexts.contains_key(ws) => Ok(()),
            Some(_) => Err(RpcError::denied(
                "this agent tab was opened in the user's own profile, and workspaces are now isolated (isolate_workspaces in agent.json). Close it (close or workspace_close) and open the page again in an isolated workspace",
            )),
        }
    }

    pub(crate) async fn lock_tab(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let m = self.locks.lock().unwrap().entry(id.to_string()).or_default().clone();
        m.lock_owned().await
    }

    /// 작업공간(또는 사용자 창, `USER_WINDOW_KEY`)에 탭을 만드는 일을 한 번에 하나씩 하게 하는 잠금.
    /// 만드는 동안 호출 둘이 같은 탭을 집거나 서로의 새 탭을 가로채지 않는다.
    pub(crate) async fn lock_creation(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.lock_tab(&format!("creating:{key}")).await
    }

    /// 쉬는 시간(`busy_secs`, ms). 컨트롤러에는 알리지 않는다(`sync_busy_idle`).
    pub(crate) fn busy_ms(&self) -> u64 {
        self.settings().busy_secs * 1000
    }

    /// 지금 설정의 쉬는 시간을 컨트롤러에 알린다. 컨트롤러는 탭마다 마지막으로 쓴 시각만 두고 이 값으로 세므로,
    /// 설정 화면에서 쉬는 시간을 바꾸면 AI가 이미 쓴 탭에도 바로 새 값이 적용된다. 설정을 저장하거나 잠금을 건 뒤, 그리고 탭을 쓸 때마다 부른다.
    /// 설정을 읽기 전에 번호를 받는다(`busy_idle_ticket`): 탭을 쓰던 호출이 저장 전에 읽은 낡은 값을 저장 뒤에 알려도 컨트롤러가 버린다.
    pub(crate) fn sync_busy_idle(&self) {
        let ticket = self.ctl.busy_idle_ticket();
        self.ctl.set_busy_idle_ms(self.busy_ms(), ticket);
    }

    /// 에이전트가 이 탭을 썼다: 쉬는 시간(`busy_secs`)이 지날 때까지, `hold`로 붙들었으면 그 기한까지 동결하지 않는다.
    /// 쓸 때마다 다시 부르므로 쉬는 시간은 마지막으로 쓴 때부터 센다(쉬는 시간은 컨트롤러가 지금 설정으로 센다).
    pub(crate) fn touch(&self, id: &str) {
        self.sync_busy_idle();
        self.ctl.mark_busy(id, self.held_ms(id));
    }

    /// `hold`로 붙든 탭이면 그 기한까지 남은 시간(ms), 아니면 0. 쉬는 시간과 상관없이 이만큼은 동결하지 않는다.
    fn held_ms(&self, id: &str) -> u64 {
        self.state.lock().unwrap().holds.get(id).map(|until| until.saturating_duration_since(Instant::now()).as_millis() as u64).unwrap_or(0)
    }

    /// 호출이 진행되는 내내 이 탭을 동결하지 않게 붙들어 둔다(돌려준 표가 사라지면 갱신이 멈춘다. 그 뒤에는 `touch`로 쉬는 시간을 센다).
    /// 쉬는 시간이 짧게 설정돼 있어도(기본 5분, 사용자가 줄일 수 있다) 오래 걸리는 기다리기·이동 중에 탭이 얼지 않는다.
    /// 쉬는 시간의 3분의 1마다(0.5~5초) 갱신해, 한두 번 놓쳐도 기한이 지나지 않는다.
    pub(crate) fn in_flight(&self, id: &str) -> InFlight {
        self.touch(id);
        let (ctl, tab, busy) = (self.ctl.clone(), id.to_string(), self.busy_ms());
        let beat = (busy / 3).clamp(500, 5_000);
        // 호출이 진행 중이라고 컨트롤러에도 알린다: 상한을 맞추려는 동결(`make_room`)은 쉬는 시간이 아니라 붙든 기한과 이 표시만 보고 비킨다
        let flying = self.ctl.in_flight(id);
        InFlight(
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(beat)).await;
                    ctl.mark_busy(&tab, beat * 3);
                }
            }),
            flying,
        )
    }

    fn register(&self, id: &str, ws: Option<&str>) -> Res<()> {
        let mut st = self.state.lock().unwrap();
        if ws.is_some() && st.taken.contains(id) {
            return Err(RpcError::failed("the user moved the new tab into their own window"));
        }
        self.own(&mut st, id, ws.map(String::from));
        // Pruning the last old tab during creation can clear the pre-open timestamp.
        if let Some(name) = ws.filter(|name| crate::server::compact::owns(name)) {
            st.script_touched.insert(name.to_owned(), Instant::now());
        }
        let sid = current_session();
        st.set_current(&sid, ws, id);
        st.set_owner(id, &sid);
        Ok(())
    }

    /// 탭을 에이전트 탭으로 장부에 올린다. 작업공간의 탭은 세션 파일에서 빼게 컨트롤러에 알린다:
    /// 앱을 다시 켰을 때 작업공간 창이 아무도 갖지 않은 사용자 창으로 되살아나지 않게(사용자 창에 연 탭은 사용자 창에 남는다).
    pub(crate) fn own(&self, st: &mut State, id: &str, ws: Option<String>) {
        if ws.is_some() {
            self.ctl.keep_out_of_session(id);
        }
        st.agent_tabs.insert(id.to_string(), ws);
    }

    // ---- 탭 ----

    pub(crate) async fn tabs_open(&self, p: &Value) -> Res<Value> {
        self.tabs_open_noting(p, None, None).await
    }

    /// `tabs_open`. 이동을 시작하기 전에 고른 탭의 id를 `picked`에 적는다: 부른 쪽이 이동을 기다리는 동안 그 탭의 대화 상자·기한을 살필 수 있다
    /// (탭을 고른 뒤에는 이 퓨처를 버려도 된다. 그 전에 버리면 작업공간 창 만들기가 중간에 끊길 수 있다).
    /// `account`를 주면(`web_read`의 `fallback`) 고른 빈 탭이 그 계정의 문맥에 있는지 이동하기 전에 본다(`check_read_account`): 아니면 그 주소로 보내지 않고
    /// (새로 만든 탭이면 닫고) 실패한다.
    pub(crate) async fn tabs_open_noting(&self, p: &Value, picked: Option<&std::sync::OnceLock<String>>, account: Option<&crate::light::ReadAccount>) -> Res<Value> {
        let settings = self.settings();
        let url = crate::urlcheck::check(s(p, "url").ok_or_else(|| RpcError::invalid("url is required"))?, &settings).map_err(RpcError::denied)?;
        let user_window = b(p, "user_window");
        if user_window && s(p, "workspace").is_some() {
            return Err(RpcError::invalid("give either workspace or user_window, not both"));
        }
        if user_window && settings.isolated() {
            return Err(RpcError::denied(
                "user_window would open the page in the user's own profile with all of their logins; it is off while the user keeps workspaces isolated (isolate_workspaces in agent.json). Open it in a workspace instead",
            ));
        }
        if user_window && s(p, "profile").is_some() {
            return Err(RpcError::invalid("profile is for agent workspaces; user_window opens the page in the user's own profile"));
        }
        let ws = open_workspace(p);
        // 사용자의 크롬 프로필을 쓰는 작업공간(`profile`, 표시 이름이나 폴더 이름): 있는 프로필을 고를 뿐 만들지 않는다(`profiles`)
        let requested = if ws.is_some() { self.requested_profile(p, ws.as_deref()).await? } else { None };
        if let Some(name) = &ws {
            validate_name(name)?;
            // 처음 여는 작업공간이면 그 프로필에 묶고, 이미 묶인 작업공간은 그 프로필을 그대로 쓴다.
            // 여기서는 거절할 요청인지만 본다. 묶기는 탭을 만드는 잠금 안에서 한다(`new_workspace_tab`)
            self.check_profile_request(name, requested.as_deref())?;
        }
        // 로그인한 내용을 읽은 뒤라면 다른 사이트로 데이터를 실은 이동은 사용자에게 묻는다
        self.check_egress(crate::privacy::Act::Navigate, &url).await?;
        // 비어 있는 탭을 다시 쓰는 경우, 동시에 온 다른 호출이 같은 탭을 먼저 잡고 이동시켰을 수 있다: 잠근 뒤에도 비어 있는지 확인하고 아니면 다시 고른다
        let foreground = b(p, "foreground");
        let mut attempts = 0;
        // 탭을 만든 그 잠금 안에서 정해진 프로필(응답에 싣는다: 잠금을 푼 뒤 작업공간이 닫혀 묶임이 풀려도 이 탭의 프로필은 그대로다)
        let mut profile: Option<String> = None;
        let (id, reused, _g) = loop {
            let (id, reused) = match &ws {
                Some(name) => {
                    let (id, reused, bound) = self.new_workspace_tab(name, foreground, requested.as_deref()).await?;
                    profile = bound;
                    (id, reused)
                }
                None => (self.new_user_window_tab(foreground).await?, false),
            };
            self.register(&id, ws.as_deref())?;
            self.touch(&id);
            let g = self.lock_tab(&id).await;
            if !reused || self.view(&id).is_some_and(|v| is_blank(&v.url)) {
                break (id, reused, g);
            }
            attempts += 1;
            if attempts >= 5 {
                return Err(RpcError::failed("could not get an empty tab to open the page in"));
            }
        };
        if let Some(picked) = picked {
            let _ = picked.set(id.clone());
        }
        self.check_isolation(&id)?;
        if let (Some(want), Some(name)) = (account, &ws) {
            if let Err(e) = self.check_read_account(&id, name, profile.as_deref(), want).await {
                if !reused && self.confirm_workspace_tab(&id).await.is_ok() {
                    let _ = self.ctl.close_quietly(&id).await;
                }
                return Err(e);
            }
        }
        if let Some(name) = &ws {
            let note = self.sync_logins(name, Some(&url)).await;
            self.confirm_workspace_tab(&id).await?;
            self.note_logins(&id, note);
        }
        self.note_activity(&id, crate::ui::ActivityKind::Navigate, p, None);
        let hb = self.in_flight(&id);
        let ready = self.navigate(&id, &url, n(p, "timeout_ms").unwrap_or(15_000)).await?;
        drop(hb);
        self.touch(&id);
        self.enforce_now(&id).await;
        // 사용자에게 보여 달라고 했을 때만 탭을 앞으로 가져온다(기본은 뒤에서 열고 사용자의 창·탭·포커스를 그대로 둔다)
        // 작업공간 탭은 사용자가 고를 때만 화면에 나온다(표시기에서 보기). 에이전트의 foreground는 사용자 창에 연 탭에만 뜻이 있다
        let shown = if foreground && ws.is_none() { self.ctl.activate(&id).await.is_ok() } else { false };
        let top = self.ctl.session_of(&id)?;
        let now = self.state_json(&id, &top).await;
        let (profile_name, profile_dir) = self.profile_fields(profile.as_deref());
        Ok(json!({ "tab": id, "workspace": ws, "profile": profile_name, "profile_dir": profile_dir, "url": now["url"], "title": now["title"], "loaded": ready == crate::pageops::Ready::Complete, "ready_state": ready.as_str(), "foreground": shown }))
    }

    /// 탭을 앞으로 가져온다: 그 창에서 이 탭을 고르고 창을 앞으로 올린다. 사용자에게 보여 주려는 때만 쓴다(다른 도구는 탭을 앞으로 가져오지 않는다).
    async fn tabs_activate(&self, p: &Value) -> Res<Value> {
        let id = self.resolve_tab(p)?;
        self.check_visible(&id).await?;
        self.check_control(&id)?;
        // 복사본이 없는 자리표시 화면(세션 복원으로 연 탭)은 앞으로 가져오면 진짜 페이지로 다시 불린다: 페이지 명령이 깨운 것처럼 응답에 알린다
        let wakes = self.ctl.wakes_when_shown(&id);
        let done = |r: Value| if wakes { crate::pageops::mark_woken(Ok(r)) } else { Ok(r) };
        // 작업공간 탭: 숨은 창 안에서 이 탭을 선택할 뿐이다. 창을 보이게 하거나 앱을 앞으로 가져오지 않고, 사용자의 최근 탭 기록도 건드리지 않는다
        let in_workspace = self.state.lock().unwrap().agent_tabs.get(&id).is_some_and(Option::is_some);
        if in_workspace {
            self.select_workspace_tab(&id).await?;
            self.note_used(&id);
            return done(json!({ "tab": id, "activated": true, "shown_to_user": false }));
        }
        self.ctl.activate(&id).await?;
        self.note_used(&id);
        done(json!({ "tab": id, "activated": true }))
    }

    /// 작업공간 탭을 그 창 안에서 고른다. 사용자가 열어 둔(보이는) 작업공간 창이어도, 사용자가 그 탭을 자기 창으로 옮겼어도 그 창을 앞으로 올리지 않고 앱을 활성화하지 않는다:
    /// 크로미움의 탭 고르기는 그 탭이 든 창을 올리고 앱을 활성화하려 하는데, 그동안 앱이 그 창의 요청을 받지 않는다(`ui::quiet_targets`, 앱의 `hidden_ws`).
    pub(crate) async fn select_workspace_tab(&self, id: &str) -> Res<()> {
        let _quiet = crate::ui::QuietActivation::begin(id);
        self.ctl.cdp().browser("Target.activateTarget", json!({ "targetId": id })).await?;
        Ok(())
    }

    /// 탭을 붙든다(`hold`) 또는 푼다(`release`). 붙든 탭은 쉬는 시간이 지나도 `minutes`(기본 30분, 최대 24시간) 동안 동결하지 않는다.
    /// 에이전트가 오래 생각하거나 사용자의 답을 기다리는 동안 탭이 얼지 않게 하려는 것이다. 푼 탭은 곧 쉬는 시간(`busy_secs`)만 더 지나면 동결 대상이 된다.
    async fn tabs_hold(&self, p: &Value, hold: bool) -> Res<Value> {
        let id = self.resolve_tab(p)?;
        self.check_visible(&id).await?;
        self.check_isolation(&id)?;
        self.check_control(&id)?;
        if hold {
            let minutes = n(p, "minutes").unwrap_or(30);
            if minutes == 0 || minutes > 24 * 60 {
                return Err(RpcError::invalid("minutes must be between 1 and 1440"));
            }
            self.state.lock().unwrap().holds.insert(id.clone(), Instant::now() + Duration::from_secs(minutes * 60));
            // 붙들기 기한을 이 값으로 바꾼다(다시 붙들어 줄이면 줄어든다). 다른 일이 주는 짧은 하한(`mark_busy`)은 이 기한을 앞당기지 못한다
            self.sync_busy_idle();
            self.ctl.hold_busy(&id, minutes * 60_000);
            self.note_used(&id);
            return Ok(json!({ "tab": id, "held": true, "minutes": minutes }));
        }
        let was = self.state.lock().unwrap().holds.remove(&id).is_some();
        // 붙들기가 풀렸다: 기한을 지우고 지금부터 쉬는 시간만 센다(`mark_busy`로는 앞선 기한이 남는다)
        self.sync_busy_idle();
        self.ctl.hold_busy(&id, 0);
        Ok(json!({ "tab": id, "held": false, "was_held": was, "idle_secs_before_freezing": self.settings().busy_secs }))
    }

    async fn tabs_close(&self, p: &Value) -> Res<Value> {
        let id = self.resolve_tab(p)?;
        let workspace = self.workspace_of_tab(&id);
        self.check_visible(&id).await?;
        self.check_control(&id)?;
        self.keep_browser_alive(std::slice::from_ref(&id)).await;
        // 작업공간에서 시작한 닫기 요청을 사용자 탭 닫기로 바꾸지 않는다. 처음부터 사용자 창에 연 탭은 예외다.
        if let Some(name) = &workspace {
            if self.moved_during_end(&id).await? || self.workspace_of_tab(&id).as_ref() != Some(name) {
                return Err(RpcError::failed("the tab left the workspace; it was not closed"));
            }
            if let Some(refusal) = self.control_refusal_named(name) {
                return Err(refusal);
            }
        }
        // 에이전트 탭은 사용자의 최근에 닫은 탭 목록(⌘⇧T)에 남기지 않는다. 사용자 탭은 사용자가 되살릴 수 있게 보통으로 닫는다
        if workspace.is_some() || self.is_agent_tab(&id) {
            self.ctl.close_quietly(&id).await?;
        } else {
            self.ctl.close(&id).await?;
        }
        // 탭이 정말 사라졌을 때만 닫았다고 답한다: 남은 탭을 닫힌 것으로 알면 에이전트가 그 탭을 잊고 탭이 주인 없이 남는다
        let closed = until(3000, || self.view(&id).is_none()).await;
        self.prune();
        if !closed {
            return Err(RpcError::failed(format!("tab {} did not close; it is still open", &id[..id.len().min(8)])));
        }
        Ok(json!({ "closed": id }))
    }

    // ---- 작업공간 ----

    async fn workspace_create(&self, p: &Value) -> Res<Value> {
        let name = s(p, "name").unwrap_or(DEFAULT_WORKSPACE);
        validate_name(name)?;
        let requested = self.requested_profile(p, Some(name)).await?;
        self.check_profile_request(name, requested.as_deref())?;
        // 묶기와 첫 탭 만들기는 한 잠금 안에서 한다(`bind_profile`)
        let _creating = self.lock_creation(name).await;
        let profile = self.bind_profile(name, requested.as_deref())?;
        let existed = self.workspace_tabs(name).first().is_some();
        let foreground = b(p, "foreground");
        let id = self.first_tab_of(name, foreground).await?;
        // 이미 있던 탭은 닫지 않는다(그 탭은 이 호출이 만든 것이 아니다)
        self.check_bound_context(&id, name, profile.as_deref(), !existed).await?;
        let window = self.state.lock().unwrap().workspaces.get(name).map(|w| w.window);
        // 이 작업공간에서 이 세션이 다음에 쓸 탭
        self.state.lock().unwrap().set_current(&current_session(), Some(name), &id);
        // 작업공간 창은 에이전트가 보이게 하지 못한다: 사용자가 표시기에서 고를 때만 나온다. foreground는 받되 무시한다
        let _ = foreground;
        let (profile_name, profile_dir) = self.profile_fields(profile.as_deref());
        Ok(json!({ "workspace": name, "profile": profile_name, "profile_dir": profile_dir, "created": !existed, "tab": id, "window": window, "foreground": false }))
    }

    fn workspace_list(&self) -> Value {
        let mut st = self.state.lock().unwrap();
        self.tabs_synced(&mut st);
        let list: Vec<Value> = st
            .workspaces
            .iter()
            .map(|(name, w)| {
                let tabs: Vec<String> = st.agent_tabs.iter().filter(|(_, v)| v.as_deref() == Some(name)).map(|(k, _)| k.clone()).collect();
                let ctx = st.contexts.get(name);
                let mut logins: Vec<&String> = ctx.map(|c| c.logins.keys().collect()).unwrap_or_default();
                logins.sort();
                let profile = st.bindings.get(name);
                let profile_name = profile.map(|d| st.profile_names.get(d).unwrap_or(d));
                json!({ "name": name, "window": w.window, "tabs": tabs, "isolated": ctx.is_some() || profile.is_some(), "profile": profile_name, "profile_dir": profile, "login_sites": logins })
            })
            .collect();
        json!({ "workspaces": list })
    }

    /// Carry the UI's reveal decision across the engine's asynchronous string dispatch.
    pub fn ui_end_target(instance: &str, revealed: bool) -> String {
        format!("{}:{instance}", if revealed { "visible" } else { "hidden" })
    }

    /// End an exact instance, never a workspace whose name happens to equal a stale id.
    pub async fn user_end_workspace(&self, target: &str) -> Res<Value> {
        let (instance, revealed) = match target.split_once(':') {
            Some(("visible", id)) => (id, Some(true)),
            Some(("hidden", id)) => (id, Some(false)),
            _ => (target, None),
        };
        let name = self.state.lock().unwrap().name_of_instance(instance)
            .ok_or_else(|| RpcError::not_found(format!("no workspace with id {instance:?}")))?;
        self.user_end(&name, CloseBy::Ui { instance, revealed }).await
    }

    /// `user_end_workspace`의 본체(이름으로). 동작 기록에는 클라이언트 없이 `by: user`로 남는다.
    async fn user_end(&self, name: &str, by: CloseBy<'_>) -> Res<Value> {
        let t0 = Instant::now();
        let r = {
            let _running = self.running.enter(Some(name.to_string()));
            self.workspace_close(name, by).await
        };
        let p = json!({ "name": name });
        let outcome = match &r {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("{}: {}", e.kind.as_str(), crate::actionlog::scrub(e.log_message(), &p)),
        };
        self.log.record("workspace.close", &p, &outcome, t0.elapsed().as_millis(), json!({ "client": null, "ws": name, "by": "user" }));
        r
    }

    async fn workspace_close(&self, name: &str, by: CloseBy<'_>) -> Res<Value> {
        let (instance, asking) = {
            let st = self.state.lock().unwrap();
            if !st.workspaces.contains_key(name) && !st.contexts.contains_key(name) && !st.bindings.contains_key(name) {
                return Err(RpcError::not_found(format!("no workspace named {name:?}")));
            }
            let instance = st.instance_of(name);
            let held = instance.as_deref().is_some_and(|id| st.control_of(id).user_held());
            if let CloseBy::Ui { instance: expected, revealed } = by {
                if instance.as_deref() != Some(expected) {
                    return Err(RpcError::not_found("the workspace ended before End started"));
                }
                if revealed.is_some_and(|visible| visible != held) {
                    return Err(RpcError::failed("workspace control changed before End started"));
                }
            }
            (instance, by != CloseBy::Agent && held)
        };
        // 새 탭을 만드는 호출이 끝나기를 기다린 뒤, 에이전트의 탭이 연 팝업까지 장부에 올리고 모두 닫는다
        let _creating = self.lock_creation(name).await;
        if self.state.lock().unwrap().instance_of(name) != instance {
            return Err(RpcError::not_found(format!("workspace {name:?} changed while waiting to close")));
        }
        self.prune();
        // 닫는 동안 그 탭들이 연 팝업도 닫는다: 탭을 모은 뒤에 생긴 팝업은 작업공간 탭으로 올라갔어도(`guard`의 대상 알림) 처음 목록에 없다.
        // 연 탭이 닫힌 뒤에는 탭 표가 팝업의 연 탭을 지우므로(`TabTable::remove`) 다른 길로 올릴 수 없어, 여기서 닫지 않으면 주인 없는 탭으로 남는다.
        // 늦게 온 탭도 처음 탭과 같은 규칙으로 닫는다(사용자 창에 든 탭은 남기고, 사용자가 쥔 작업공간이면 확인 창을 사용자에게 맡긴다).
        // 사용자가 어느 탭에서 머물기를 고르면 거기서 멈추고 더는 아무것도 닫지 않는다
        let (mut tabs, mut kept): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        let mut done: HashSet<String> = HashSet::new();
        let stopped_at_prompt = loop {
            let batch: Vec<String> = self.workspace_tabs(name).into_iter().filter(|t| !done.contains(t)).collect();
            if batch.is_empty() {
                break false;
            }
            done.extend(batch.iter().cloned());
            // 사용자 창에 든 탭은 닫지 않고 사용자 탭으로 돌린다: 사용자가 자기 창으로 가져간 탭이다(앱이 탭 끌기를 알아채기 전에 끝냈어도 사용자는 탭을 잃지 않는다)
            let mut moved = self.tabs_in_user_windows(&batch).await?;
            // A drag may have finished while the UI thread was answering the lookup.
            for id in &batch {
                if self.is_taken_tab(id) && !moved.contains(id) {
                    moved.push(id.clone());
                }
            }
            for t in &moved {
                self.user_moved_tab_out(t);
            }
            let closing: Vec<String> = batch.into_iter().filter(|t| !moved.contains(t)).collect();
            kept.extend(moved);
            self.keep_browser_alive(&closing).await;
            // Never downgrade a protected End or start a prompt on an unrevealed window.
            let went_on = if asking {
                self.close_asking_in_turn(instance.as_deref().expect("held instance"), &closing).await?
            } else {
                if let Some(refusal) = self.control_refusal_named(name) {
                    return Err(refusal);
                }
                self.cancellable(Some(name), async {
                    self.close_quietly_all(&closing).await;
                    Ok(())
                }).await?;
                true
            };
            // 이탈 확인을 기다리는 동안 사용자가 가져간 탭은 닫은 탭이나 닫기 실패로 세지 않는다.
            for id in closing {
                if self.is_taken_tab(&id) {
                    kept.push(id);
                } else {
                    tabs.push(id);
                }
            }
            if !went_on {
                break true;
            }
        };
        // 머물기를 선택하면 다음 차례로 넘어가지 않는다. 그사이 열린 팝업도 닫지 않고 남은 수에만 포함한다.
        let late = if stopped_at_prompt {
            self.workspace_tabs(name).iter().filter(|id| !done.contains(*id)).count()
        } else {
            0
        };
        let remaining = tabs.iter().filter(|t| self.view(t).is_some()).count() + late;
        if remaining > 0 {
            self.prune();
            let why = if stopped_at_prompt { " (a page asked to confirm leaving and the user stayed or has not answered)" } else { "" };
            return Err(RpcError::failed(format!("{remaining} of {} tabs in workspace {name:?} did not close; the workspace stays open{why}", tabs.len() + late)));
        }
        let (ctx, profile) = {
            let mut st = self.state.lock().unwrap();
            // 끝난 작업공간으로 적는다(앱이 그 작업공간의 덮개 화면을 닫는다). 마지막 탭이 닫혀 이미 끝났으면 그대로다
            let resources = (st.contexts.remove(name), st.bindings.remove(name));
            if st.end_workspace(name).is_none() {
                st.forget_finished_script(name);
            }
            resources
        };
        // 일부러 끝낸 작업공간: 끝내기의 마지막 저장이 끝내기가 닫은 그 작업공간의 탭을 되넣지 않는다(`save_workspaces_for_quit`)
        let persisted = self.note_workspace_closed(name, profile.as_deref());
        self.ended_changed();
        // 격리된 문맥을 버린다: 그 안의 쿠키·저장소·캐시(복사해 넣은 로그인과 에이전트가 만든 로그인)가 모두 사라진다.
        // 사용자가 가져간 탭(사용자 창에 있어 닫지 않은 탭, 전에 끌어 옮긴 탭)이 그 문맥에 남아 있으면 버리지 않는다: 버리면 그 탭이 닫힌다.
        // 사용자의 크롬 프로필의 문맥은 버리지 않는다: 사용자의 프로필이다(사용자의 창이 같은 문맥을 쓸 수 있고, 로그인은 디스크에 남는다)
        let disposed = match ctx.filter(|c| c.profile.is_none()) {
            Some(c) => {
                let (cdp, name, closed) = (self.ctl.cdp().clone(), name.to_owned(), tabs.clone());
                // The registry no longer owns this context. A dropped finish request must not
                // drop its disposal attempt, including the check for tabs the user kept.
                tokio::spawn(async move {
                    if !Self::context_confirmed_empty(&cdp, &c.id, &closed).await {
                        tabripple_core::trace::log(format!("agent: workspace {name:?} ended but its isolated context still has pages or could not be confirmed empty; keeping it"));
                        return false;
                    }
                    match cdp.browser("Target.disposeBrowserContext", json!({ "browserContextId": c.id })).await {
                        Ok(_) => true,
                        Err(e) => {
                            tabripple_core::trace::log(format!("agent: could not dispose the isolated context of workspace {name:?}: {e}"));
                            false
                        }
                    }
                }).await.map_err(|e| RpcError::failed(format!("workspace context cleanup did not complete: {e}")))?
            }
            None => false,
        };
        self.prune();
        persisted.map_err(|e| RpcError::failed(format!("workspace closed, but its saved state could not be updated: {e}")))?;
        let (profile_name, profile_dir) = self.profile_fields(profile.as_deref());
        Ok(json!({ "workspace": name, "profile": profile_name, "profile_dir": profile_dir, "closed_tabs": tabs.len(), "kept_user_tabs": kept.len(), "context_disposed": disposed }))
    }

    /// 에이전트가 조작하는(숨은) 작업공간의 탭을 한꺼번에 조용히 닫는다: 최근에 닫은 탭 목록에 남기지 않고(탭마다 새 탭 페이지로 보낸 뒤 닫는다)
    /// 이탈 확인 창에는 떠나기로 답한다. 이 집합이 버려지면(명령이 취소됐다) 닫던 일도 멈추고, 떠나기로 답하는 표시도 지워진다(`quiet_close`).
    /// 닫히기를 잠깐(`CLOSE_STALL`) 기다린다. 닫히지 않은 탭은 부른 쪽이 센다.
    async fn close_quietly_all(&self, tabs: &[String]) {
        let mut closing = tokio::task::JoinSet::new();
        for t in tabs {
            let (ctl, t) = (self.ctl.clone(), t.clone());
            closing.spawn(async move {
                let _ = ctl.close_quietly(&t).await;
            });
        }
        while closing.join_next().await.is_some() {}
        let start = Instant::now();
        while tabs.iter().any(|t| self.view(t).is_some()) && start.elapsed() < CLOSE_STALL {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// 앞 탭의 이탈 확인이나 탭 선택을 기다리는 동안 처음 확인한 창 소속이 달라질 수 있다.
    async fn moved_during_end(&self, id: &str) -> Res<bool> {
        if self.is_taken_tab(id) {
            return Ok(true);
        }
        if !self.tabs_in_user_windows(&[id.to_owned()]).await?.is_empty() {
            self.user_moved_tab_out(id);
            return Ok(true);
        }
        Ok(self.is_taken_tab(id))
    }

    /// 사용자가 조종권을 쥔 작업공간의 탭을 사용자가 닫듯 하나씩 닫는다(`Controller::close_asking`): 이탈 확인 창에 대신 답하지 않는다.
    /// 한꺼번에 닫으면 뒤쪽 탭의 확인 창은 사용자 눈에 보이지 않는다(창에는 앞 탭만 보이고, 크로미움이 뒤쪽 탭의 확인 창을 바로 머물기로 닫기도 한다).
    /// 그래서 확인 창을 띄울 탭을 미리 가려내 먼저(`asking_order`), 한 번에 하나씩 그 탭을 창 안에서 골라 보이게 한 뒤 닫는다. 가려내지 못한 탭이 창을 띄우면 그때 고른다.
    /// 사용자가 어느 탭에서 머물기를 고르거나 `USER_LEAVE_WAIT` 동안 답하지 않으면 거기서 멈춘다: 남은 탭은 닫지 않고(false), 부른 쪽이 남은 수를 알린다.
    async fn close_asking_in_turn(&self, instance: &str, tabs: &[String]) -> Res<bool> {
        let check_held = || {
            if self.state.lock().unwrap().control_of(instance).user_held() {
                Ok(())
            } else {
                Err(RpcError::failed("workspace control returned while waiting to end"))
            }
        };
        if !tabs.is_empty() {
            check_held()?;
        }
        let prompting = self.ctl.leave_prompt_tabs(tabs, LEAVE_PROBE_MS).await;
        // 이 집합이 버려지면(명령이 취소됐다) 닫던 일도 멈춘다
        let mut closing = tokio::task::JoinSet::new();
        for t in asking_order(tabs, &prompting) {
            if self.view(&t).is_none() || self.moved_during_end(&t).await? {
                continue;
            }
            let mut selected = prompting.contains(&t);
            if selected {
                check_held()?;
                self.select_workspace_tab(&t).await?;
                if self.moved_during_end(&t).await? {
                    continue;
                }
            }
            check_held()?;
            {
                let (ctl, t) = (self.ctl.clone(), t.clone());
                closing.spawn(async move {
                    let _ = ctl.close_asking(&t).await;
                });
            }
            let started = Instant::now();
            let (mut prompt_at, mut answered_at): (Option<Instant>, Option<Instant>) = (None, None);
            loop {
                let gone = self.view(&t).is_none();
                let open = !gone && self.dialog_of(&t).is_some_and(|d| d.kind == "beforeunload");
                if open {
                    prompt_at.get_or_insert_with(Instant::now);
                    answered_at = None;
                    // 가려내지 못한 탭이 확인 창을 띄웠다: 사용자가 볼 수 있게 그 탭을 고른다
                    if !selected {
                        selected = true;
                        let _ = self.select_workspace_tab(&t).await;
                    }
                } else if prompt_at.is_some() {
                    answered_at.get_or_insert_with(Instant::now);
                }
                match leave_step(gone, open, started.elapsed(), prompt_at.map(|p| p.elapsed()), answered_at.map(|a| a.elapsed())) {
                    LeaveStep::Wait => tokio::time::sleep(Duration::from_millis(50)).await,
                    LeaveStep::Next => break,
                    LeaveStep::Stayed => {
                        tabripple_core::trace::log("agent: the user stayed on a page of the workspace being ended (or did not answer); the rest is left open");
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    /// 목록 조회 실패는 빈 목록이 아니다. 문맥을 버리면 사용자가 가져간 탭까지 닫힌다.
    async fn context_confirmed_empty(cdp: &tabripple_core::cdp::Cdp, ctx: &str, closed: &[String]) -> bool {
        let Ok(r) = cdp.browser("Target.getTargets", json!({})).await else { return false };
        r["targetInfos"].as_array().is_some_and(|targets| {
            targets.iter().all(|t| {
                t["type"] != "page" || t["browserContextId"] != ctx
                    || t["targetId"].as_str().is_some_and(|id| closed.iter().any(|c| c == id))
            })
        })
    }

    /// 앱이 없는 환경과 앱이 탭의 소속을 확인하지 못한 경우를 구분한다.
    async fn tabs_in_user_windows(&self, tabs: &[String]) -> Res<Vec<String>> {
        let Some(host) = self.host() else { return Ok(Vec::new()) };
        if tabs.is_empty() {
            return Ok(Vec::new());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        host.tabs_in_user_windows(
            tabs.to_vec(),
            Box::new(move |v| {
                let _ = tx.send(v);
            }),
        );
        match tokio::time::timeout(Duration::from_secs(3), rx).await {
            Ok(Ok(v)) => Ok(v.into_iter().filter(|t| tabs.contains(t)).collect()),
            _ => Err(RpcError::failed("could not confirm which tabs are in user windows; workspace cleanup stopped")),
        }
    }

    /// 작업공간에서 새로 연 탭은 등록 전에도 사용자가 자기 창으로 옮길 수 있다.
    /// 소속은 연 탭을 따르되, 앱이 확인한 사용자 창 이동은 뒤늦은 팝업 등록보다 우선한다.
    pub(crate) async fn confirm_workspace_tab(&self, id: &str) -> Res<()> {
        let moved = self.tabs_in_user_windows(&[id.to_owned()]).await
            .map_err(|_| RpcError::failed("could not confirm the new tab's window; stopped opening the page"))?;
        if !moved.is_empty() {
            self.state.lock().unwrap().taken.insert(id.to_owned());
            self.user_moved_tab_out(id);
        }
        if self.is_taken_tab(id) {
            return Err(RpcError::failed("the user moved the new tab into their own window"));
        }
        Ok(())
    }

    /// 이 작업공간의 살아 있는 탭 id들(열린 순서).
    pub(crate) fn workspace_tabs(&self, name: &str) -> Vec<String> {
        let mut st = self.state.lock().unwrap();
        let tabs = self.tabs_synced(&mut st);
        tabs.into_iter().filter(|t| st.agent_tabs.get(&t.id).cloned().flatten().as_deref() == Some(name)).map(|t| t.id).collect()
    }

    /// 이 탭들을 닫아도 사용자 창을 새로 열지 않는다. 마지막 창이 닫혀도 앱은 끝나지 않으므로(`Handler::browser_destroyed`) 빈 창으로 앱을 붙잡아 둘 필요가 없고,
    /// 사용자가 열지 않은 창이 자동 작업 때문에 화면에 나타나서도 안 된다. 호출 자리는 닫기 전에 부르는 순서를 그대로 둔다.
    async fn keep_browser_alive(&self, _closing: &[String]) {}

    /// 작업공간의 브라우저 문맥: 이미 있으면 그것, 없으면 새로 만들고 로그인 허용 사이트의 쿠키를 넣는다. 격리하지 않는 설정(기본)이면 None(사용자 프로필).
    /// 격리를 켰는데 만들 수 없으면 사용자 프로필로 물러서지 않고 실패한다.
    /// 이름 붙은 프로필을 쓰는 작업공간(`bindings`)은 CDP 문맥을 만들지 않는다: 그 프로필의 문맥은 앱이 첫 창을 만들 때 생기고(`create_profile_window_tab`),
    /// 그 전에는 None이다(부른 쪽이 창을 만든 뒤 `contexts`에서 다시 읽는다).
    pub(crate) async fn workspace_context(&self, name: &str) -> Res<Option<String>> {
        {
            let st = self.state.lock().unwrap();
            if let Some(c) = st.contexts.get(name) {
                return Ok(Some(c.id.clone()));
            }
            if st.bindings.contains_key(name) {
                return Ok(None);
            }
        }
        if !self.settings().isolated() {
            return Ok(None);
        }
        let r = self.ctl.cdp().browser("Target.createBrowserContext", json!({})).await.map_err(|e| {
            RpcError::failed(format!(
                "could not create an isolated browser context for the workspace ({e}). Isolated workspaces do not fall back to the user's profile; the user can turn isolate_workspaces off in agent.json"
            ))
        })?;
        let id = r.get("browserContextId").and_then(Value::as_str).map(String::from).ok_or_else(|| RpcError::failed("the browser did not return a browser context id"))?;
        self.state.lock().unwrap().contexts.insert(name.to_string(), WsContext { id: id.clone(), logins: HashMap::new(), profile: None });
        self.sync_logins(name, None).await;
        Ok(Some(id))
    }

    /// 작업공간의 새 탭을 등록한다. 문맥 조회를 기다리는 사이에도 사용자가 탭을 옮길 수 있다.
    pub(crate) async fn claim_workspace_sibling(&self, id: &str, opener: &str, name: &str, ctx: Option<&str>) -> Res<()> {
        self.verify_context(id, ctx).await?;
        self.confirm_workspace_tab(id).await?;
        let mut st = self.state.lock().unwrap();
        if st.taken.contains(id) || st.agent_tabs.get(opener).and_then(Option::as_deref) != Some(name) || !st.workspaces.contains_key(name) {
            return Err(RpcError::failed("the tab or its opener is no longer in the workspace"));
        }
        self.own(&mut st, id, Some(name.to_owned()));
        Ok(())
    }

    /// 탭이 그 작업공간의 문맥에 열렸는지 확인한다. 아니면(엔진이 다른 문맥에 열었다) 사용자 창으로 옮기지 않은 탭만 닫고 실패한다.
    pub(crate) async fn verify_context(&self, id: &str, want: Option<&str>) -> Res<()> {
        let Some(want) = want else { return Ok(()) };
        let r = self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": id })).await;
        let got = r.as_ref().ok().and_then(|r| r.pointer("/targetInfo/browserContextId").and_then(Value::as_str));
        if got == Some(want) {
            return Ok(());
        }
        self.confirm_workspace_tab(id).await?;
        let _ = self.ctl.close_quietly(id).await;
        tabripple_core::trace::log(format!("agent: new workspace tab {id} landed outside its isolated context ({got:?}); closed"));
        Err(RpcError::failed("the new workspace tab did not open inside the workspace's isolated browser context, so it was closed"))
    }

    /// 작업공간 `name`의 탭 `id`가 그 작업공간에 묶인 프로필(`bound`, 만들기 잠금 안에서 정한 값)의 문맥에 있는지 응답하기 전에 확인한다.
    /// 프로필이 묶였으면 그 작업공간이 알게 된 그 프로필의 문맥이어야 하고, 묶이지 않았으면 어떤 이름 붙은 프로필의 문맥도 아니어야 한다.
    /// 아니면 실패한다(`close`면 그 탭을 닫는다): 사용자 프로필의 탭을 프로필 탭으로, 프로필의 탭을 사용자 프로필의 탭으로 알리지 않는다.
    /// 이름 붙은 프로필 문맥이 하나도 없고 묶이지도 않았으면 볼 것이 없다(브라우저에 묻지 않는다).
    pub(crate) async fn check_bound_context(&self, id: &str, name: &str, bound: Option<&str>, close: bool) -> Res<()> {
        let (want, profile_ctxs): (Option<String>, Vec<String>) = {
            let st = self.state.lock().unwrap();
            let want = st.contexts.get(name).filter(|c| c.profile.is_some() && c.profile.as_deref() == bound).map(|c| c.id.clone());
            (want, st.contexts.values().filter(|c| c.profile.is_some()).map(|c| c.id.clone()).collect())
        };
        if bound.is_none() && profile_ctxs.is_empty() {
            return Ok(());
        }
        let r = self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": id })).await;
        let got = r.as_ref().ok().and_then(|r| r.pointer("/targetInfo/browserContextId").and_then(Value::as_str)).map(String::from);
        let ok = match (bound, &want, &got) {
            (Some(_), Some(w), Some(g)) => w == g,
            (Some(_), ..) => false,
            (None, _, Some(g)) => !profile_ctxs.contains(g),
            (None, _, None) => false,
        };
        if ok {
            return Ok(());
        }
        if close {
            self.confirm_workspace_tab(id).await?;
            let _ = self.ctl.close_quietly(id).await;
        }
        tabripple_core::trace::log(format!("agent: workspace tab {} is not in the profile its workspace is bound to; {}", &id[..id.len().min(8)], if close { "closed" } else { "left open" }));
        Err(RpcError::failed(match bound {
            Some(p) => format!("the tab did not open inside profile {p:?} that workspace {name:?} uses{}", if close { ", so it was closed" } else { "" }),
            None => format!("the tab of workspace {name:?} opened inside a browser profile although the workspace uses none{}", if close { ", so it was closed" } else { "" }),
        }))
    }

    /// 새 창(작업공간 `name`의 첫 탭)을 연다(`ctx`가 있으면 그 브라우저 문맥에). 창 번호가 정해지고 컨트롤러가 붙을 때까지 기다린다.
    /// 작업공간 창은 어떤 경우에도 스스로 화면에 나타나지 않는다. 창이 만들어지기 전에 앱에 숨김을 예약하고(`TabHost::reserve_hidden_window`),
    /// 예약이 알려 준 표지 주소로 첫 탭을 만든다: 앱은 첫 표시 전에 그 주소의 탭이 든 창만 숨김 창으로 정한다(시각·크기로 짐작하지 않는다).
    /// 만든 뒤 앱이 그 창에 숨김 정책을 걸었는지 확인한다. 걸지 못했으면 탭을 닫고 실패한다: 보였을 수 있는 창을 성공으로 돌려주지 않는다.
    /// 앱이 없는 환경(헤드리스 시험)에서는 예약 없이 평소처럼 만든다.
    /// 돌려주는 것: 첫 탭의 id와, 장부에 올릴 작업공간 항목(새 창, 작업공간 id: 이미 있는 작업공간이면 그 id, 없으면 새 id).
    pub(crate) async fn create_window_tab(&self, name: &str, ctx: Option<&str>) -> Res<(String, Workspace)> {
        // 이름 붙은 프로필을 쓰는 작업공간: 창은 앱이 그 프로필의 디스크 프로필에 만든다(CDP로는 디스크 프로필에 탭을 만들 수 없다)
        let profile = self.state.lock().unwrap().bindings.get(name).cloned();
        if let Some(profile) = profile {
            return self.create_profile_window_tab(name, &profile, ctx).await;
        }
        // 사용자의 기본 프로필을 쓰는 작업공간(격리 문맥 없음): 앱이 있으면 앱이 전역 요청 문맥(디스크의 `Default` 프로필)에 창을 만든다.
        // CDP의 `Target.createTarget`은 문맥을 주지 않으면 크롬의 "마지막으로 쓴 프로필"에 연다: 사용자가 마지막으로 다른 크롬 프로필의 창을 썼으면
        // 작업공간이 그 프로필(다른 계정)에 열린다
        if ctx.is_none() {
            if let Some(h) = self.host().filter(|h| h.opens_default_profile_windows()) {
                return self.create_default_window_tab(name, h).await;
            }
        }
        let instance = self.instance_for(name);
        let mut params = json!({ "url": "about:blank", "newWindow": true, "background": true });
        if let Some(c) = ctx {
            params["browserContextId"] = json!(c);
        }
        let host = self.host.lock().unwrap().clone();
        // 크기는 기존 창과 비슷하게(나중에 사용자가 보기를 고르면 쓸 크기)
        let (mut width, mut height) = (1100, 760);
        if let Some((left, top, w, h)) = self.reference_bounds().await {
            params["left"] = json!(left + 30);
            params["top"] = json!(top + 30);
            (width, height) = (w, h);
        } else {
            params["left"] = json!(60);
            params["top"] = json!(60);
        }
        params["width"] = json!(width);
        params["height"] = json!(height);
        let reservation = match &host {
            Some(h) => Some(h.reserve_hidden_window(name, &instance).ok_or_else(|| RpcError::failed("the app could not prepare a hidden window for the workspace"))?),
            None => None,
        };
        if let Some(r) = &reservation {
            params["url"] = json!(r.url);
        }
        // 어떤 길로 실패하든(오류, 시간 초과, 호출이 취소되어 future가 버려짐) 예약을 거두고 만든 탭을 닫는다: 숨은 창이 아무도 모르는 채 남지 않게
        let mut cleanup = CreationCleanup {
            ctl: self.ctl.clone(),
            host: host.clone(),
            token: reservation.as_ref().map(|r| r.token),
            marker: reservation.as_ref().map(|r| r.url.clone()),
            tab: None,
        };
        let created = self.ctl.cdp().browser("Target.createTarget", params).await;
        // 앱은 창의 탭을 아직 읽지 못하면 그 창의 첫 표시를 잠시 미루고 정한다(`hidden_ws`). 그동안 예약을 거두면 그 창이 사용자 창으로 정해져 화면에 나타나므로,
        // 창이 예약을 가져가기를 잠시 기다린 뒤에 거둔다. 보통은 만들기 호출의 답보다 먼저 가져가 기다리지 않는다
        if let (true, Some(h), Some(token)) = (created.is_ok(), host.as_ref(), cleanup.token) {
            until(CLAIM_PATIENCE_MS, || h.hidden_window_claimed(token)).await;
        }
        let claimed = cleanup.finish();
        let r = created?;
        let id = r.get("targetId").and_then(Value::as_str).map(String::from).ok_or_else(|| RpcError::failed("the browser did not return a tab id"))?;
        cleanup.tab = Some(id.clone());
        if claimed == Some(false) {
            tabripple_core::trace::log("agent: the new workspace window was not claimed by the hidden-window policy; closing it");
            return Err(RpcError::failed("the new workspace window could not be hidden, so it was closed"));
        }
        self.verify_context(&id, ctx).await?;
        let ok = until(10_000, || self.view(&id).is_some_and(|v| v.attached && v.window_id != 0)).await;
        if !ok {
            tabripple_core::trace::log("agent: the new workspace window did not become ready; closing it");
            return Err(RpcError::new(Kind::Timeout, "the new window did not become ready, so it was closed"));
        }
        let window = self.view(&id).map(|v| v.window_id).unwrap_or(0);
        cleanup.disarm();
        Ok((id, Workspace { window, instance }))
    }

    /// 사용자의 크롬 프로필(폴더 이름 `profile`)을 쓰는 작업공간 `name`의 새 창(첫 탭). `create_window_tab`과 같은 숨김 예약·뒷정리를 쓰되, 창은 앱이 그 프로필에
    /// 만든다(`TabHost::open_profile_window`: 프로필을 만들지 않는다). 앱은 만든 탭의 id를 알려 주지 않으므로 예약의 표지 주소로 찾는다(그 주소는 이 예약에만 쓰인다).
    /// 첫 탭이 그 프로필의 문맥에 열렸는지 확인한다(`check_profile_context`). 아니면 그 탭을 닫고 실패한다.
    /// `ctx`는 이 작업공간이 이미 쓰던 문맥(창이 닫혔다가 다시 여는 경우).
    async fn create_profile_window_tab(&self, name: &str, profile: &str, ctx: Option<&str>) -> Res<(String, Workspace)> {
        if !crate::profiles::valid_dir_name(profile) || profile == crate::profiles::DEFAULT_DIR {
            return Err(RpcError::invalid(format!("{profile:?} is not a profile folder name")));
        }
        // 사용자가 그 프로필을 브라우저에서 지웠을 수 있다(묶인 뒤에도): 창을 만들 때마다 지금 목록에 있는지 본다. 없으면 묶임을 풀고 거절한다
        if !self.profile_exists(profile).await? {
            return Err(self.profile_gone(name, profile));
        }
        let host = self.host.lock().unwrap().clone().ok_or_else(|| RpcError::failed("browser profiles need the TabRipple app (this agent has no window host)"))?;
        let (id, instance, cleanup) = match self.app_window_tab(name, profile, &host).await {
            Err(AppWindowError::ProfileGone) => return Err(self.profile_gone(name, profile)),
            Err(AppWindowError::Other(e)) => return Err(e),
            Ok(v) => v,
        };
        let info = self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": id })).await?;
        let got = info.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from).ok_or_else(|| RpcError::failed("the browser did not say which profile the new tab is in"))?;
        self.check_profile_context(profile, &id, &got, ctx).await?;
        // 코어에 문맥을 따로 알리지 않는다: 이 문맥은 사용자의 프로필이라 사용자의 창도 같은 문맥을 쓴다. 에이전트의 탭은 탭마다 작업공간 탭으로 다뤄지고
        // (세션 저장에서 빠진다), 기본 프로필이 아닌 문맥의 탭은 사용자 탭이든 작업공간 탭이든 지금처럼 동결하지 않는다(코어의 `CtxKind`)
        let ok = until(10_000, || self.view(&id).is_some_and(|v| v.attached && v.window_id != 0)).await;
        if !ok {
            tabripple_core::trace::log("agent: the new profile workspace window did not become ready; closing it");
            return Err(RpcError::new(Kind::Timeout, "the new window did not become ready, so it was closed"));
        }
        self.state.lock().unwrap().contexts.entry(name.to_string()).or_insert_with(|| WsContext { id: got, logins: HashMap::new(), profile: Some(profile.to_string()) });
        let window = self.view(&id).map(|v| v.window_id).unwrap_or(0);
        cleanup.disarm();
        Ok((id, Workspace { window, instance }))
    }

    /// 작업공간 `name`이 묶인 프로필 `profile`이 사용자의 프로필 목록에서 없어졌다(사용자가 브라우저에서 지웠다): 그 작업공간에 남은 탭이 없으면 묶임(과 그 프로필 문맥)을 풀고,
    /// 돌려줄 오류를 만든다. 탭이 남았으면(크롬은 프로필을 지울 때 그 창을 모두 닫으므로 보통은 없다) 묶임을 그대로 둔다: 그 탭이 다른 계정의 작업공간 탭으로 섞이지 않게.
    fn profile_gone(&self, name: &str, profile: &str) -> RpcError {
        let open = !self.workspace_tabs(name).is_empty();
        let label = {
            let mut st = self.state.lock().unwrap();
            let label = Self::profile_label(&st, profile);
            if !open && st.bindings.get(name).map(String::as_str) == Some(profile) {
                st.bindings.remove(name);
                if st.contexts.get(name).is_some_and(|c| c.profile.as_deref() == Some(profile)) {
                    st.contexts.remove(name);
                }
            }
            label
        };
        tabripple_core::trace::log(format!("agent: workspace {name:?} is bound to a browser profile that no longer exists; {}", if open { "kept the binding (tabs remain)" } else { "dropped the binding" }));
        RpcError::new(
            Kind::NotFound,
            format!(
                "browser profile {label} of workspace {name:?} no longer exists (the user removed it in the browser). TabRipple does not create profiles; open the workspace again with another profile (--profile), or without one for the user's default profile"
            ),
        )
    }

    /// 앱에 숨김 작업공간 창을 부탁해(`TabHost::open_profile_window`: 사용자의 프로필 폴더 `profile`, `DEFAULT_DIR`이면 앱의 전역 요청 문맥) 그 첫 탭을 찾는다.
    /// 숨김 예약·뒷정리는 `create_window_tab`과 같다. 앱은 만든 탭의 id를 알려 주지 않으므로 예약의 표지 주소로 찾는다(그 주소는 이 예약에만 쓰인다).
    /// 돌려주는 것: 첫 탭의 id, 작업공간 id, 아직 무장한 뒷정리(부른 쪽이 확인을 마치면 `disarm`한다. 실패로 돌아가면 탭을 닫는다).
    async fn app_window_tab(&self, name: &str, profile: &str, host: &Arc<dyn TabHost>) -> Result<(String, String, CreationCleanup), AppWindowError> {
        let instance = self.instance_for(name);
        let bounds = match self.reference_bounds().await {
            Some((left, top, w, h)) => (left + 30, top + 30, w, h),
            None => (60, 60, 1100, 760),
        };
        let r = host.reserve_hidden_window(name, &instance).ok_or_else(|| RpcError::failed("the app could not prepare a hidden window for the workspace"))?;
        // 어떤 길로 실패하든 예약을 거두고, 표지 주소로 열린 탭(만들어졌다면)을 닫는다
        let mut cleanup = CreationCleanup { ctl: self.ctl.clone(), host: Some(host.clone()), token: Some(r.token), marker: Some(r.url.clone()), tab: None };
        let (tx, rx) = tokio::sync::oneshot::channel();
        host.open_profile_window(
            profile,
            &r.url,
            bounds,
            Box::new(move |res| {
                let _ = tx.send(res);
            }),
        );
        let which = if profile == crate::profiles::DEFAULT_DIR { "the user's default profile".to_string() } else { format!("profile {profile:?}") };
        match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) if e.starts_with(crate::profiles::PROFILE_GONE) => return Err(AppWindowError::ProfileGone),
            Ok(Ok(Err(e))) => return Err(RpcError::failed(format!("the app could not open a window in {which}: {e}")).into()),
            _ => return Err(RpcError::new(Kind::Timeout, format!("the app did not open a window in {which}")).into()),
        }
        let mut found: Option<String> = None;
        until(10_000, || {
            found = self.ctl.list_tabs().into_iter().find(|t| t.url == r.url).map(|t| t.id);
            found.is_some()
        })
        .await;
        let id = found.ok_or_else(|| RpcError::new(Kind::Timeout, "the new workspace window did not appear, so its creation was abandoned"))?;
        until(CLAIM_PATIENCE_MS, || host.hidden_window_claimed(r.token)).await;
        let claimed = cleanup.finish();
        cleanup.tab = Some(id.clone());
        if claimed == Some(false) {
            tabripple_core::trace::log("agent: the new workspace window the app opened was not claimed by the hidden-window policy; closing it");
            return Err(RpcError::failed("the new workspace window could not be hidden, so it was closed").into());
        }
        self.place_window_of(&id, bounds).await;
        Ok((id, instance, cleanup))
    }

    /// 앱이 만든 작업공간 창을 `bounds`(left, top, width, height)에 놓는다(숨긴 채, CDP `Browser.setWindowBounds`). CEF는 크롬 스타일 최상위 창을 만들 때
    /// `WindowInfo.bounds`를 버리므로(`CefBrowserCreateParams::MaybeSetWindowInfo`) 크롬이 정한 자리에 열린다: CDP로 만들던 창처럼 사용자의 창 근처, 같은 크기에 둔다.
    /// 놓지 못해도 창은 쓴다(자리만 다르다).
    async fn place_window_of(&self, target: &str, bounds: (i64, i64, i64, i64)) {
        let (left, top, width, height) = bounds;
        let cdp = self.ctl.cdp();
        let placed = async {
            let r = cdp.browser("Browser.getWindowForTarget", json!({ "targetId": target })).await.ok()?;
            let window = r.get("windowId").and_then(Value::as_i64)?;
            let b = json!({ "left": left, "top": top, "width": width, "height": height, "windowState": "normal" });
            cdp.browser("Browser.setWindowBounds", json!({ "windowId": window, "bounds": b })).await.ok()
        };
        if !matches!(tokio::time::timeout(Duration::from_secs(3), placed).await, Ok(Some(_))) {
            tabripple_core::trace::log("agent: could not place the new workspace window next to the user's window; it stays where the browser put it");
        }
    }

    /// 사용자의 기본 프로필(디스크의 `Default`, 앱의 전역 요청 문맥)을 쓰는 작업공간 `name`의 새 창(첫 탭): 앱이 만든다(`app_window_tab`).
    /// 첫 탭이 사용자의 기본 프로필에 열렸는지 앱에 확인한다(`TabHost::tabs_in_users_profile`, 앱이 새 탭의 대상 id를 조금 늦게 알 수 있어 잠시 다시 묻는다).
    /// 앱이 끝내 확인하지 못하면 에이전트가 아는 사용자 계정의 문맥(`owner_context`)과 견준다. 다른 프로필에 열렸으면 그 탭을 닫고 실패한다.
    async fn create_default_window_tab(&self, name: &str, host: Arc<dyn TabHost>) -> Res<(String, Workspace)> {
        let (id, instance, cleanup) = match self.app_window_tab(name, crate::profiles::DEFAULT_DIR, &host).await {
            Ok(v) => v,
            Err(AppWindowError::Other(e)) => return Err(e),
            // 사용자가 브라우저에서 기본 프로필을 지웠다(다른 프로필이 있을 때 할 수 있다, 지우기는 앱을 끝낼 때 마친다): 앱은 거기에 창을 만들지 않는다
            Err(AppWindowError::ProfileGone) => {
                return Err(RpcError::new(
                    Kind::NotFound,
                    "the user's default browser profile was removed in the browser (it is deleted when TabRipple quits), so no workspace window can open in it; open the workspace with one of the user's other profiles (--profile)",
                ));
            }
        };
        let end = Instant::now() + Duration::from_secs(3);
        let confirmed = loop {
            match self.tabs_in_users_profile(vec![id.clone()]).await {
                None => break true,
                Some(found) if found.contains(&id) => break true,
                Some(_) if Instant::now() < end => tokio::time::sleep(Duration::from_millis(150)).await,
                Some(_) => break false,
            }
        };
        if !confirmed {
            let got = self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": id })).await.ok().and_then(|i| i.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from));
            let owner = self.state.lock().unwrap().owner_context.clone();
            if owner.is_none() || got.is_none() || owner != got {
                tabripple_core::trace::log("agent: the new workspace window the app opened is not confirmed to be in the user's default profile; closing it");
                return Err(RpcError::failed("the new workspace window did not open inside the user's default profile, so it was closed"));
            }
        }
        let ok = until(10_000, || self.view(&id).is_some_and(|v| v.attached && v.window_id != 0)).await;
        if !ok {
            tabripple_core::trace::log("agent: the new workspace window did not become ready; closing it");
            return Err(RpcError::new(Kind::Timeout, "the new window did not become ready, so it was closed"));
        }
        let window = self.view(&id).map(|v| v.window_id).unwrap_or(0);
        cleanup.disarm();
        Ok((id, Workspace { window, instance }))
    }

    /// 새 프로필 창의 첫 탭 `tab`(든 문맥 `got`)이 프로필 폴더 `profile`의 것인지 본다. 이 작업공간이나 같은 프로필을 쓰는 다른 작업공간이 이미 알려 준 문맥이 있으면 그것과 같아야 한다.
    /// 앱이 있으면 앱이 그 탭의 요청 문맥 폴더가 그 프로필 폴더인지 확인해 준다(`TabHost::tabs_in_profile`): 사용자가 그 프로필을 쓰고 있어 그 문맥이 크롬의
    /// "마지막으로 쓴 프로필"(CDP의 기본 문맥)이어도 통과하고, 엉뚱한 프로필에 열린 창은 통과하지 못한다.
    /// 앱이 가려 주지 못하면(앱 없는 시험 환경) 처음 보는 문맥은 사용자의 프로필(디스크의 `Default` 프로필, `owner_context`)도, CDP의 기본 문맥도,
    /// 다른 작업공간(다른 프로필, `isolate_workspaces`의 격리 문맥)의 문맥도 아니어야 한다.
    /// 아니면 그 탭을 에이전트에게 주지 않는다(부른 쪽이 탭을 닫는다).
    async fn check_profile_context(&self, profile: &str, tab: &str, got: &str, ctx: Option<&str>) -> Res<()> {
        let wrong = || RpcError::failed(format!("the new window did not open inside profile {profile:?}, so it was closed"));
        let (same, taken) = {
            let st = self.state.lock().unwrap();
            let same = st.contexts.values().find(|c| c.profile.as_deref() == Some(profile)).map(|c| c.id.clone());
            let taken = st.contexts.values().any(|c| c.id == got && c.profile.as_deref() != Some(profile));
            (same, taken)
        };
        if taken {
            return Err(wrong());
        }
        // 앱은 새 브라우저의 대상 id를 조금 늦게 알 수 있다: 그 탭이 없다는 답이면 잠시 다시 묻는다
        let ask = |h: Arc<dyn TabHost>| async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            h.tabs_in_profile(
                vec![tab.to_string()],
                profile,
                Box::new(move |r| {
                    let _ = tx.send(r);
                }),
            );
            tokio::time::timeout(Duration::from_secs(5), rx).await.ok().and_then(Result::ok).flatten().map(|found| found.iter().any(|t| t == tab))
        };
        let mut confirmed = None;
        if let Some(h) = self.host() {
            let end = Instant::now() + Duration::from_secs(3);
            loop {
                confirmed = ask(h.clone()).await;
                if confirmed != Some(false) || Instant::now() >= end {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        if confirmed == Some(false) {
            return Err(wrong());
        }
        if let Some(want) = ctx.map(String::from).or(same) {
            return if want == got { Ok(()) } else { Err(wrong()) };
        }
        if confirmed.is_some() {
            return Ok(());
        }
        if self.owner_context().await.as_deref() == Some(got) {
            return Err(wrong());
        }
        let r = self.ctl.cdp().browser("Target.getBrowserContexts", json!({})).await.map_err(|_| wrong())?;
        let default = r.get("defaultBrowserContextId").and_then(Value::as_str);
        if default.is_none() || default == Some(got) {
            return Err(wrong());
        }
        Ok(())
    }

    /// 새 창을 놓을 때 본보기로 삼을 기존 창의 (left, top, width, height): 작업공간 창이 있으면 그 창, 없으면 아무 창. 보통 상태의 창만(최대화·전체 화면·최소화한 창은 자리를 따라 하지 않는다).
    async fn reference_bounds(&self) -> Option<(i64, i64, i64, i64)> {
        let windows = self.workspace_windows();
        let tabs = self.ctl.list_tabs();
        let pick = tabs.iter().find(|t| t.attached && windows.contains(&t.window_id)).or_else(|| tabs.iter().find(|t| t.attached && t.window_id != 0))?;
        let r = self.ctl.cdp().browser("Browser.getWindowForTarget", json!({ "targetId": pick.id })).await.ok()?;
        let b = r.get("bounds")?;
        if b.get("windowState").and_then(Value::as_str).is_some_and(|s| s != "normal") {
            return None;
        }
        let g = |k: &str| b.get(k).and_then(Value::as_i64);
        let (left, top, width, height) = (g("left")?, g("top")?, g("width")?, g("height")?);
        (width > 100 && height > 100).then_some((left, top, width, height))
    }

    /// 작업공간의 탭 하나: 없으면 창과 함께 만든다. 이미 있으면 가장 최근에 쓴 탭을 돌려준다.
    async fn first_tab_of(&self, name: &str, _foreground: bool) -> Res<String> {
        let tabs = self.workspace_tabs(name);
        // 이 세션이 그 작업공간에서 마지막으로 쓴 탭(다른 세션이 쓰던 탭이 아니라)
        let mine = self.state.lock().unwrap().sessions.get(&current_session()).and_then(|s| s.current.get(name).cloned()).filter(|c| tabs.contains(c));
        if let Some(cur) = mine {
            return Ok(cur);
        }
        if let Some(t) = tabs.first() {
            return Ok(t.clone());
        }
        // 새 작업공간의 첫 탭도 모든 작업공간을 합친 상한에 든다
        self.make_room(Some(name));
        let ctx = self.workspace_context(name).await?;
        let (id, ws) = self.create_window_tab(name, ctx.as_deref()).await?;
        self.state.lock().unwrap().workspaces.insert(name.to_string(), ws);
        self.register(&id, Some(name))?;
        Ok(id)
    }

    /// 작업공간에서 쓸 새 탭: 아직 비어 있는(about:blank) 탭이 있으면 그것을, 없으면 같은 창에 새 탭을 연다. 창이 없으면 창을 만든다.
    /// 새로 만든 탭은 잠금을 풀기 전에 장부에 올린다(기다리던 다음 호출이 이 탭을 에이전트의 탭으로 본다). 돌려주는 bool은 비어 있던 탭을 다시 쓴다는 뜻이다.
    /// 프로필 `profile`을 달라고 했으면 이 잠금 안에서 작업공간에 묶고(`bind_profile`), 돌려주는 탭이 묶인 프로필의 문맥에 있는지 확인한다(`check_bound_context`).
    /// 세 번째 값은 그 묶인 프로필이다(없으면 None).
    async fn new_workspace_tab(&self, name: &str, foreground: bool, profile: Option<&str>) -> Res<(String, bool, Option<String>)> {
        let creating = Arc::new(self.lock_creation(name).await);
        let _commit = crate::server::compact::commit()?;
        if crate::server::compact::owns(name) {
            let mut st = self.state.lock().unwrap();
            crate::server::compact::check_open_instance(st.workspaces.get(name).map(|w| w.instance.as_str()))?;
            // From here on the browser may have created resources even if navigation never replies.
            st.script_touched.insert(name.to_owned(), Instant::now());
        }
        let bound = self.bind_profile(name, profile)?;
        let (id, reused) = self.new_workspace_tab_locked(name, foreground, &creating).await?;
        self.check_bound_context(&id, name, bound.as_deref(), true).await?;
        Ok((id, reused, bound))
    }

    /// `new_workspace_tab`의 본체(그 작업공간의 만들기 잠금을 쥐고 부른다).
    async fn new_workspace_tab_locked(&self, name: &str, foreground: bool, creating: &Arc<tokio::sync::OwnedMutexGuard<()>>) -> Res<(String, bool)> {
        let tabs = self.workspace_tabs(name);
        if tabs.is_empty() {
            return Ok((self.first_tab_of(name, foreground).await?, false));
        }
        let ctx = self.state.lock().unwrap().contexts.get(name).map(|c| c.id.clone());
        if ctx.is_none() && self.settings().isolated() {
            return Err(RpcError::denied(format!(
                "workspace {name:?} was opened in the user's own profile, and workspaces are now isolated (isolate_workspaces in agent.json). Close it with workspace_close and open it again"
            )));
        }
        if let Some(blank) = tabs.iter().find(|t| self.view(t).is_some_and(|v| is_blank(&v.url) && !v.frozen)) {
            return Ok((blank.clone(), true));
        }
        // 상한을 넘으면 오래 안 쓴 작업공간 탭을 재우기 시작한다(기다리지 않는다)
        self.make_room(Some(name));
        let window = self.state.lock().unwrap().workspaces.get(name).map(|w| w.window).unwrap_or(0);
        // 같은 창에서 열린 탭 중 얼지 않은 것을 연 탭으로 쓴다. 모두 잠들었으면(쉬는 작업공간은 보던 탭도 잠든다) 붙어 있는 동결 화면 탭 옆에 연다
        let in_window = |frozen: bool| tabs.iter().rev().find(|t| self.view(t).is_some_and(|v| v.frozen == frozen && v.attached && v.window_id == window)).cloned();
        let opener = in_window(false).or_else(|| in_window(true));
        if let Some(op) = opener {
            let mut pending = PendingSibling::default();
            if let Some(instance) = self.workspace_instance_of_tab(&op) {
                pending.claim = Some((self.weak.clone(), instance, op.clone(), creating.clone()));
            }
            if let Some(id) = self.open_sibling_tracked(&op, &mut pending).await? {
                let claimed = self.claim_workspace_sibling(&id, &op, name, ctx.as_deref()).await;
                pending.claim = None;
                claimed?;
                return Ok((id, false));
            }
        }
        // 같은 창에 열 길이 없다(모두 얼었거나 팝업이 막힘): 새 창으로
        let (id, ws) = self.create_window_tab(name, ctx.as_deref()).await?;
        self.state.lock().unwrap().workspaces.insert(name.to_string(), ws);
        self.register(&id, Some(name))?;
        Ok((id, false))
    }

    /// 사용자의 창에 새 탭을 연다(사용자의 가장 최근 탭을 열어 준 탭으로 삼는다). 사용자 탭이 없으면 크롬이 고르는 창에 연다.
    /// 기본은 뒤에서 연다: 사용자가 보던 탭이 바뀌지 않는다. `foreground`면 크롬의 "새 탭"처럼 앞에 나온다.
    async fn new_user_window_tab(&self, foreground: bool) -> Res<String> {
        let _creating = self.lock_creation(USER_WINDOW_KEY).await;
        let id = self.new_user_window_tab_locked(foreground).await?;
        self.register(&id, None)?;
        Ok(id)
    }

    async fn new_user_window_tab_locked(&self, foreground: bool) -> Res<String> {
        if !foreground {
            if let Some(id) = self.background_user_tab().await {
                return Ok(id);
            }
        }
        let (user_tabs, ws_windows): (Vec<TabView>, Vec<i64>) = {
            let st = self.state.lock().unwrap();
            (
                self.ctl.list_tabs().into_iter().filter(|t| t.attached && st.agent_tabs.get(&t.id).cloned().flatten().is_none()).collect(),
                st.workspaces.values().map(|w| w.window).collect(),
            )
        };
        // 열어 준 탭은 사용자 프로필(기본 문맥)의 탭이어야 한다: 사용자가 직접 조작하던 작업공간 프로필 창에서 끌어낸 탭·그 창에서 연 창,
        // 사용자가 크롬의 프로필 메뉴로 연 작업공간 프로필 창의 탭 옆에 열면 "사용자 창" 탭이 그 프로필(다른 로그인)에 열린다
        let opener = user_tabs
            .iter()
            .filter(|t| !ws_windows.contains(&t.window_id) && self.ctl.tab_context(&t.id) == Some(tabripple_core::doc::CtxKind::Regular))
            .max_by_key(|t| (t.active, t.last_active));
        if let Some(op) = opener {
            if let Some(id) = self.open_sibling(&op.id).await? {
                return Ok(id);
            }
        }
        let r = self.ctl.cdp().browser("Target.createTarget", json!({ "url": "about:blank" })).await?;
        let id = r.get("targetId").and_then(Value::as_str).map(String::from).ok_or_else(|| RpcError::failed("the browser did not return a tab id"))?;
        until(10_000, || self.view(&id).is_some_and(|v| v.attached)).await;
        Ok(id)
    }

    /// 사용자의 창에 뒤 탭을 만든다(`Target.createTarget`의 `background`): 사용자가 보던 탭과 포커스가 바뀌지 않는다.
    /// 크롬은 가장 최근에 쓴 창에 여는데, 그 창이 작업공간 창이면(`workspace_windows`) 만든 탭을 닫고 None을 돌려준다: 그때는 사용자 탭 옆에 새 탭을 여는 길로 간다.
    async fn background_user_tab(&self) -> Option<String> {
        let r = self.ctl.cdp().browser("Target.createTarget", json!({ "url": "about:blank", "background": true })).await.ok()?;
        let id = r.get("targetId").and_then(Value::as_str).map(String::from)?;
        until(10_000, || self.view(&id).is_some_and(|v| v.attached && v.window_id != 0)).await;
        let window = self.view(&id).map(|v| v.window_id).unwrap_or(0);
        if window == 0 || self.workspace_windows().contains(&window) {
            let _ = self.ctl.close_quietly(&id).await;
            return None;
        }
        Some(id)
    }

    /// `opener`와 같은 창에 빈 탭을 하나 더 열고, 그 탭의 id를 정확히 돌려준다. 호출하는 쪽이 작업공간(또는 사용자 창) 잠금을 쥐고 있다.
    /// 탭 목록을 비교해 새 탭을 짐작하지 않고, 열린 탭의 주소도 건드리지 않는다. 길은 둘이다.
    /// - 앱이 `TabHost`를 등록했으면(CEF): 앱이 연 탭의 브라우저에서 "새 탭" 명령을 실행하고 그 순간 만들어진 브라우저의 대상 id를 직접 알려 준다.
    ///   (`Target.createTarget`에는 창을 고르는 매개변수가 없고 마지막으로 활성이던 창에 열린다. CEF의 `window.open`은 새 창을 만든다.)
    /// - 아니면(헤드리스 Chrome 등) 연 탭에서 `window.open`으로 주소 조각에 이번에만 쓰는 표식을 단 빈 페이지를 연다. 표식은 새 탭의 주소에만 있고
    ///   우리가 만든 값이므로, 그 주소를 가진 대상이 바로 이 탭이다.
    /// 열 수 없으면 None.
    pub(crate) async fn open_sibling(&self, opener: &str) -> Res<Option<String>> {
        self.open_sibling_tracked(opener, &mut PendingSibling::default()).await
    }

    async fn open_sibling_tracked(&self, opener: &str, pending: &mut PendingSibling) -> Res<Option<String>> {
        let id = match self.host() {
            Some(h) => self.sibling_via_host(h, opener, pending).await,
            None => self.sibling_via_window_open(opener).await,
        };
        let Some(id) = id else { return Ok(None) };
        pending.id = Some(id.clone());
        // 앱이 "새 탭" 명령으로 만든 탭에는 브라우저의 자동 붙이기가 오지 않아, 가만히 기다리면 컨트롤러가 3초 뒤에야 직접 붙는다: 탭이 표에 오르면 바로 붙는다
        if until(2000, || self.view(&id).is_some()).await {
            let _ = self.ctl.attach_now(&id).await;
        }
        // 컨트롤러가 붙을 때까지 기다린다(못 붙어도 id는 정확하다: 이후 호출이 붙기를 기다린다)
        until(6000,|| self.view(&id).is_some_and(|v| v.attached)).await;
        Ok(Some(id))
    }

    async fn sibling_via_host(&self, host: Arc<dyn TabHost>, opener: &str, pending: &mut PendingSibling) -> Option<String> {
        /// 응답을 기다리지 않게 된 뒤에도 늦게 오는 탭을 확인하는 시간.
        const LATE_TAB_WATCH: Duration = Duration::from_secs(30);
        let instance = self.workspace_instance_of_tab(opener);
        // 앱이 아직 그 탭을 알지 못한다고 답하면(명령을 실행하지 않았다는 뜻) 조금 뒤에 다시 묻는다
        for _ in 0..15 {
            let (tx, rx) = tokio::sync::oneshot::channel();
            host.new_tab_beside(opener, Box::new(move |r| {
                let _ = tx.send(r);
            }));
            let result = tokio::time::timeout(Duration::from_secs(6), pending.reply.insert(rx)).await;
            let rx = pending.reply.take().unwrap();
            match result {
                Ok(Ok(Ok(id))) => return Some(id),
                Ok(Ok(Err(e))) if e.starts_with(HOST_NOT_READY) => tokio::time::sleep(Duration::from_millis(200)).await,
                Err(_) => {
                    // 사용자 창에서 요청한 탭은 건드리지 않는다. 작업 탭도 앱이 닫는 순간에 다시 확인한다.
                    let instance = instance?;
                    let (weak, opener) = (self.weak.clone(), opener.to_owned());
                    tokio::spawn(async move {
                        let Ok(Ok(Ok(id))) = tokio::time::timeout(LATE_TAB_WATCH, rx).await else { return };
                        host.close_unused_sibling(id.clone(), Box::new(move |hidden_owner| {
                            if hidden_owner != Some(instance.as_str()) { return false }
                            let Some(agent) = weak.upgrade() else { return false };
                            // UI 스레드에서 작업 상태 잠금을 기다리지 않는다.
                            let Ok(st) = agent.state.try_lock() else { return false };
                            st.name_of_instance(&instance).is_some_and(|name| st.agent_tabs.get(&opener).and_then(Option::as_ref) == Some(&name))
                                && st.control_of(&instance) == crate::ui::Control::Agent
                                && !st.taken.contains(&id) && !st.agent_tabs.contains_key(&id)
                        }));
                    });
                    return None;
                }
                _ => return None,
            }
        }
        None
    }

    async fn sibling_via_window_open(&self, opener: &str) -> Option<String> {
        let session = self.ctl.session_of(opener).ok()?;
        let token = format!("{BLANK_MARK}{}", tabripple_core::util::new_id());
        let expr = format!("void window.open({}, '_blank', 'noopener')", Value::String(format!("about:blank#{token}")));
        let params = json!({ "expression": expr, "userGesture": true, "silent": true });
        // 사용자 활성화를 남기는 평가: 에이전트의 동작으로 적는다(크롬 설정 화면의 탭리플 칸이 사용자의 것으로 치지 않게, `Controller::agent_acting`)
        let acting = self.ctl.agent_acting(opener);
        self.ctl.cdp().page(&session, "Runtime.evaluate", params).await.ok()?;
        drop(acting);
        let mut found = None;
        until(6000, || {
            found = self.ctl.list_tabs().into_iter().find(|t| t.url.ends_with(&token)).map(|t| t.id);
            found.is_some()
        })
        .await;
        found
    }
}

// CEF has already accepted the request when takeover cancels tabs.open. Keep the
// creation lock through the reply so a simultaneous End sees the tab too. Never
// continue the cancelled navigation, retry creation, or close a user-held tab.
#[derive(Default)]
struct PendingSibling {
    claim: Option<(std::sync::Weak<Agent>, String, String, Arc<tokio::sync::OwnedMutexGuard<()>>)>,
    reply: Option<tokio::sync::oneshot::Receiver<Result<String, String>>>,
    id: Option<String>,
}

impl Drop for PendingSibling {
    fn drop(&mut self) {
        let Some((weak, instance, opener, creating)) = self.claim.take() else { return };
        let (id, reply) = (self.id.take(), self.reply.take());
        if id.is_none() && reply.is_none() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn(async move {
            let _creating = creating;
            let Some(agent) = weak.upgrade() else { return };
            let id = match (id, reply) {
                (Some(id), _) => id,
                (_, Some(rx)) => {
                    let Ok(Ok(Ok(id))) = tokio::time::timeout(Duration::from_secs(6), rx).await else { return };
                    id
                }
                _ => return,
            };
            let (name, ctx, bound) = {
                let st = agent.state.lock().unwrap();
                let Some(name) = st.name_of_instance(&instance) else { return };
                let ctx = st.contexts.get(&name).map(|c| c.id.clone());
                let bound = st.bindings.get(&name).cloned();
                (name, ctx, bound)
            };
            if !until(2000, || agent.view(&id).is_some()).await
                || !agent.tabs_in_user_windows(std::slice::from_ref(&id)).await.is_ok_and(|moved| moved.is_empty())
            {
                return;
            }
            if let Some(want) = ctx {
                let Ok(info) = agent.ctl.cdp().browser("Target.getTargetInfo", json!({"targetId": id})).await else { return };
                if info.pointer("/targetInfo/browserContextId").and_then(Value::as_str) != Some(want.as_str()) {
                    return;
                }
            }
            if agent.check_bound_context(&id, &name, bound.as_deref(), false).await.is_err() {
                return;
            }
            let mut st = agent.state.lock().unwrap();
            if st.instance_of(&name).as_deref() != Some(&instance) || st.agent_tabs.get(&opener).and_then(Option::as_ref) != Some(&name)
                || st.taken.contains(&id) || st.agent_tabs.contains_key(&id) || agent.ctl.was_closed(&id) {
                return;
            }
            agent.own(&mut st, &id, Some(name));
            st.inherit_owner(&id, &opener);
        });
    }
}

/// 스크립트 작업공간을 쓰는 열린 연결 하나(`Agent::script_connection`).
pub(crate) struct ScriptConn {
    agent: Arc<Agent>,
    name: String,
}

impl Drop for ScriptConn {
    fn drop(&mut self) {
        let mut st = self.agent.state.lock().unwrap();
        if let Some(n) = st.script_conns.get_mut(&self.name) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.script_conns.remove(&self.name);
                if !st.script_touched.contains_key(&self.name) {
                    st.forget_finished_script(&self.name);
                }
            }
        }
    }
}

/// 호출이 진행되는 동안 탭의 사용 기한을 계속 늘리는 작업(`Agent::in_flight`). 사라지면 멈춘다.
pub(crate) struct InFlight(tokio::task::JoinHandle<()>, #[allow(dead_code)] tabripple_core::Flying);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl PendingDialog {
    pub(crate) fn to_json(&self) -> Value {
        let mut v = json!({ "type": self.kind, "message": self.message, "opened_ms_ago": tabripple_core::util::now_ms().saturating_sub(self.opened_ms) });
        if self.kind == "prompt" {
            v["default_prompt"] = json!(self.default_prompt);
        }
        v
    }

    /// 에이전트가 이 대화 상자 때문에 막혔다는 오류 글. 페이지가 정한 글(`message`)은 기록에 남기지 않는다.
    pub(crate) fn blocked_error(&self, tab: &str, during: Option<&str>) -> RpcError {
        let shown: String = self.message.chars().take(300).collect();
        let more = if self.message.chars().count() > 300 { "…" } else { "" };
        let answer = match self.kind.as_str() {
            "prompt" => "dialog accept (optionally with text=<answer>; the default is the page's own default text) or dialog dismiss",
            "beforeunload" => "dialog accept (leave the page) or dialog dismiss (stay)",
            _ => "dialog accept or dialog dismiss",
        };
        let when = during.map(|m| format!(" while {m} was running")).unwrap_or_default();
        RpcError::new(
            Kind::Blocked,
            format!(
                "tab {} is blocked by a JavaScript {} dialog{when}: {shown:?}{more}. The page is frozen until it is answered; nothing else can work on this tab. Use {answer} (dialog list shows it again). It is never answered automatically",
                &tab[..tab.len().min(8)],
                self.kind
            ),
        )
        .with_log("the tab is blocked by a JavaScript dialog")
    }
}

impl Agent {
    /// 이 탭에 떠 있는 대화 상자.
    pub(crate) fn dialog_of(&self, tab: &str) -> Option<PendingDialog> {
        self.state.lock().unwrap().dialogs.get(tab).cloned()
    }

    /// 이 CDP 세션이 어느 탭의 것인가(최상위 문서 세션, 또는 그 탭의 다른 프로세스 iframe 세션).
    fn tab_of_session(&self, session: &str) -> Option<String> {
        self.ctl.list_tabs().into_iter().map(|t| t.id).find(|id| self.ctl.session_of(id).is_ok_and(|s| s == session) || self.ctl.child_frames(id).iter().any(|(s, _)| s == session))
    }

    /// 대화 상자가 떴다(`Page.javascriptDialogOpening`): 장부에 적는다. 답하기 전에는 그 페이지의 모든 CDP 호출이 멈춘다.
    pub(crate) fn on_dialog_opening(&self, session: &str, params: &Value) {
        let Some(tab) = self.tab_of_session(session) else { return };
        let g = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let d = PendingDialog { seq: NEXT_DIALOG_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed), session: session.to_string(), kind: g("type"), message: g("message"), default_prompt: g("defaultPrompt"), url: g("url"), opened_ms: tabripple_core::util::now_ms() };
        self.state.lock().unwrap().dialogs.insert(tab, d);
    }

    /// 대화 상자가 닫혔다(에이전트가 답했거나, 사용자가 답했거나, 페이지가 닫혔다).
    pub(crate) fn on_dialog_closed(&self, session: &str) {
        let Some(tab) = self.tab_of_session(session) else { return };
        let mut st = self.state.lock().unwrap();
        if st.dialogs.get(&tab).is_some_and(|d| d.session == session) {
            st.dialogs.remove(&tab);
        }
    }

    /// `fut`(이 탭에 대한 호출)를 하되, 그 사이에 대화 상자가 뜨면 기다리지 않고 막혔다고 알린다.
    /// 대화 상자가 뜨면 렌더러가 멈춰 호출이 끝나지 않는다. 대화 상자를 알려 주는 CDP 이벤트로 알아챈다.
    pub(crate) async fn unless_blocked<T>(&self, tab: &str, what: &str, fut: impl std::future::Future<Output = Res<T>>) -> Res<T> {
        tokio::pin!(fut);
        loop {
            if let Some(d) = self.dialog_of(tab) {
                return Err(d.blocked_error(tab, Some(what)));
            }
            tokio::select! {
                r = &mut fut => return r,
                _ = tokio::time::sleep(Duration::from_millis(80)) => {}
            }
        }
    }
}

/// 앱이 맡는 창 조작.
pub trait TabHost: Send + Sync + 'static {
    /// 대상 id가 `opener`인 탭이 있는 창에 새 탭을 열고, 그 새 탭의 대상 id(`Target.getTargets`의 `targetId`)로 `done`을 부른다(어느 스레드에서든).
    /// 앱이 그 탭을 아직 모르면 `HOST_NOT_READY`로 시작하는 오류로 부른다: 아무 탭도 열지 않았다는 뜻이고 부른 쪽이 다시 시도한다. 다른 오류는 열지 못했다는 뜻이다.
    fn new_tab_beside(&self, opener: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>);

    /// 시간 초과 뒤 도착한 탭이다. 앱은 원래 작업공간의 숨긴 창에 그대로 있는 미사용 탭만,
    /// UI 스레드에서 닫기 직전에 `permit`이 허용한 경우에만 닫는다. 확인할 수 없으면 그대로 둔다.
    fn close_unused_sibling(&self, _target: String, _permit: Box<dyn FnOnce(Option<&str>) -> bool + Send>) {}

    /// 작업공간 `workspace`의 새 창을 만들기 직전에 부른다. 부른 쪽은 돌려받은 `url`(이 예약에만 쓰는 표지가 붙은 빈 주소)로 창의 첫 탭을 만든다:
    /// 앱은 첫 표시 전에 그 주소의 탭이 든 창만 이 작업공간의 숨김 창으로 정한다. 표지가 없는 창은 언제 만들어졌든 숨기지 않는다. 숨길 수 없으면 None(작업공간 창을 만들지 않는다).
    /// `instance`는 작업공간 id(`Workspace::instance`): 앱은 창의 주인을 이 id로 적는다(이름은 기록에만 쓴다).
    /// 앱이 없는 환경은 이 메서드를 쓰지 않는다(`Agent::set_tab_host`를 부르지 않는다).
    fn reserve_hidden_window(&self, workspace: &str, instance: &str) -> Option<HiddenReservation>;

    /// 창 만들기가 끝났다(성공이든 실패든 한 번 부른다): 예약한 창이 숨김 창으로 정해졌으면 true. false면 보였을 수 있는 창이므로 부른 쪽이 그 창을 닫는다.
    fn finish_hidden_window(&self, token: u64) -> bool;

    /// 예약한 창이 벌써 숨김 창으로 정해졌는가(예약은 그대로 둔다). 부른 쪽은 만들기 호출이 끝난 뒤 이 값이 참이 될 때까지 잠시 기다린 뒤 `finish_hidden_window`를 부른다:
    /// 앱이 창의 첫 표시를 미루고 정하는 중에 예약을 거두면 그 창이 사용자 창으로 정해진다.
    fn hidden_window_claimed(&self, _token: u64) -> bool {
        true
    }

    /// `targets` 가운데 지금 사용자 창(작업공간 창이 아닌 사용자의 창)에 든 탭으로 `done`을 부른다(어느 스레드에서든). 작업공간을 끝낼 때 이 탭은 닫지 않는다:
    /// 사용자가 자기 창으로 가져간 탭이다(앱이 탭 끌기를 알아채기 전에 끝냈어도). 확인할 수 없으면 `done`을 호출하지 않고 버린다.
    fn tabs_in_user_windows(&self, targets: Vec<String>, done: Box<dyn FnOnce(Vec<String>) + Send>) {
        let _ = targets;
        done(Vec::new());
    }

    /// `targets` 가운데 사용자 프로필(디스크의 `Default` 프로필: 앱의 전역 요청 문맥이 쓰는 프로필)에 든 탭으로 `done`을 부른다(어느 스레드에서든).
    /// 에이전트는 이 탭의 브라우저 문맥을 사용자 계정의 문맥으로 삼는다(`Agent::owner_context`): CDP의 기본 문맥은 크롬의 "마지막으로 쓴 프로필"이라
    /// 작업공간 프로필이나 크롬의 다른 프로필일 수 있다. 앱이 지금 가릴 수 없으면 빈 목록으로 답한다(에이전트는 확인한 탭이 없는 것으로 본다).
    /// 기본 구현(이름 붙은 프로필을 만들지 않는 환경)은 None: 그런 환경에서는 브라우저 스스로의 기본 프로필이 사용자의 것이다.
    fn tabs_in_users_profile(&self, targets: Vec<String>, done: Box<dyn FnOnce(Option<Vec<String>>) + Send>) {
        let _ = targets;
        done(None);
    }

    /// 사용자의 크롬 프로필(폴더 이름 `profile`, `profiles::valid_dir_name`. 사용자가 프로필 메뉴로 만든 `<크로미움 데이터 폴더>/<profile>`)에
    /// 새 창을 만들고 그 첫 탭을 `url`(숨김 예약의 표지 주소, `reserve_hidden_window`)로 연다. `bounds`는 (left, top, width, height).
    /// 프로필을 만들지 않는다: 그 폴더가 없으면 까닭과 함께 Err로 답한다. 크로미움이 그 폴더의 디스크 프로필을 올리지 못했을 때도 Err다(`done`, 어느 스레드에서든).
    /// 그 프로필이 사용자의 목록(`profile.info_cache`)에 없거나 지우는 중이면 `profiles::PROFILE_GONE`으로 시작하는 Err로 답한다(부른 쪽이 묶임을 푼다).
    /// `profile`이 `profiles::DEFAULT_DIR`이면 사용자의 기본 프로필(앱의 전역 요청 문맥)에 만든다(`opens_default_profile_windows`가 참인 앱만 이렇게 부른다).
    /// 만든 탭의 id는 알려 주지 않는다: 부른 쪽이 `url`로 찾는다. 기본 구현(앱이 없는 환경)은 지원하지 않는다고 답한다.
    fn open_profile_window(&self, profile: &str, url: &str, bounds: (i64, i64, i64, i64), done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        let _ = (profile, url, bounds);
        done(Err("browser profiles need the TabRipple app".into()));
    }

    /// 프로필 없는(격리 문맥도 없는) 작업공간 창을 `open_profile_window(DEFAULT_DIR, …)`로 사용자의 기본 프로필에 만들 수 있는가.
    /// 참이면 에이전트는 그 창을 CDP(`Target.createTarget`: 문맥을 주지 않으면 크롬의 "마지막으로 쓴 프로필")로 만들지 않는다. 기본 구현은 거짓(CDP로 만든다).
    fn opens_default_profile_windows(&self) -> bool {
        false
    }

    /// 사용자의 크롬 프로필 목록(브라우저가 지금 아는 `profile.info_cache`, 사용자가 방금 추가한 프로필도)으로 `done`을 부른다(어느 스레드에서든).
    /// 앱이 지금 읽을 수 없으면 None: 에이전트는 `Local State` 파일을 읽는다. 기본 구현(앱이 없는 환경)은 None.
    fn user_profiles(&self, done: Box<dyn FnOnce(Option<Vec<crate::profiles::UserProfile>>) + Send>) {
        done(None);
    }

    /// `targets` 가운데 프로필 폴더 `profile`(요청 문맥의 폴더가 `<크로미움 데이터 폴더>/<profile>`)에 든 탭으로 `done`을 부른다(어느 스레드에서든).
    /// 에이전트는 이것으로 프로필 창의 첫 탭이 그 프로필에 열렸는지 확인한다. 앱이 가릴 수 없으면 None. 기본 구현(앱이 없는 환경)은 None.
    fn tabs_in_profile(&self, targets: Vec<String>, profile: &str, done: Box<dyn FnOnce(Option<Vec<String>>) + Send>) {
        let _ = (targets, profile);
        done(None);
    }
}

/// `Agent::app_window_tab`의 실패: 그 프로필이 사용자의 목록에서 없어졌다(앱의 답이 `profiles::PROFILE_GONE`으로 시작한다), 또는 그 밖의 실패.
enum AppWindowError {
    ProfileGone,
    Other(RpcError),
}

impl From<RpcError> for AppWindowError {
    fn from(e: RpcError) -> Self {
        AppWindowError::Other(e)
    }
}

/// 만들기 호출이 끝난 뒤 창이 예약을 가져가기를 기다려 주는 시간(밀리초). 앱이 첫 표시를 미루는 시간(0.5초)보다 길다.
const CLAIM_PATIENCE_MS: u64 = 1500;

/// 작업공간 창 만들기(`Agent::create_window_tab`)가 성공하지 못하고 끝날 때의 뒷정리. 성공하면 `disarm`한다.
/// 버려지면 예약을 거두고(`TabHost::finish_hidden_window`, 아직 거두지 않았으면), 만든 탭을 닫는다. 탭 id를 받지 못했으면(만들기 호출이 실패·취소됐다)
/// 잠시 뒤 예약의 표지 주소로 열린 탭을 찾아 닫는다: 그 주소는 이 예약에만 쓰인다.
struct CreationCleanup {
    ctl: Controller,
    host: Option<Arc<dyn TabHost>>,
    token: Option<u64>,
    marker: Option<String>,
    tab: Option<String>,
}

impl CreationCleanup {
    /// 예약을 거둔다: 그 창이 숨김 창으로 정해졌으면 Some(true). 예약이 없으면(앱이 없는 환경) None.
    fn finish(&mut self) -> Option<bool> {
        let token = self.token.take()?;
        self.host.as_ref().map(|h| h.finish_hidden_window(token))
    }

    fn disarm(mut self) {
        self.tab = None;
        self.marker = None;
    }
}

impl Drop for CreationCleanup {
    fn drop(&mut self) {
        let _ = self.finish();
        let (tab, marker) = (self.tab.take(), self.marker.take());
        if tab.is_none() && marker.is_none() {
            return;
        }
        let ctl = self.ctl.clone();
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn(async move {
            if let Some(id) = tab {
                let _ = ctl.close_quietly(&id).await;
                return;
            }
            let Some(marker) = marker else { return };
            tokio::time::sleep(Duration::from_millis(1500)).await;
            for t in ctl.list_tabs().into_iter().filter(|t| t.url == marker) {
                tabripple_core::trace::log("agent: closing a workspace window whose creation failed");
                let _ = ctl.close_quietly(&t.id).await;
            }
        });
    }
}

/// `TabHost::reserve_hidden_window`의 답.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenReservation {
    pub token: u64,
    /// 창의 첫 탭으로 열 주소(`hidden_window_url`). 빈 탭 주소라 에이전트는 이 탭을 아직 쓰지 않은 빈 탭으로 본다.
    pub url: String,
}

/// 숨길 작업공간 창의 첫 탭 주소: 예약마다 다른 표지(`nonce`)가 붙은 빈 주소. 앱은 창의 탭 주소가 이 값과 똑같을 때만 그 창을 예약의 창으로 본다.
pub fn hidden_window_url(nonce: u64) -> String {
    format!("about:blank#{BLANK_MARK}-ws-{nonce:016x}")
}

/// `TabHost::new_tab_beside`가 "아직 그 탭을 모른다"를 알릴 때 오류 글의 머리말.
pub const HOST_NOT_READY: &str = "not ready";

/// `window.open`으로 연 빈 탭의 주소 조각 접두사(`about:blank#trnew…`). 아직 쓰이지 않은 빈 탭으로 본다.
const BLANK_MARK: &str = "trnew";

/// 사용자의 창에 탭을 만드는 일의 잠금 이름(작업공간 이름은 이 글자를 쓸 수 없다).
pub(crate) const USER_WINDOW_KEY: &str = "*user-window*";

/// 아직 쓰이지 않은 빈 탭의 주소인가.
pub(crate) fn is_blank(url: &str) -> bool {
    url == "about:blank" || url.starts_with(&format!("about:blank#{BLANK_MARK}"))
}

/// 에이전트의 탭이 연 탭(팝업·`target=_blank`)을 연 탭과 같은 작업공간의 에이전트 탭으로 올린다(연 탭을 따라 몇 겹이든).
/// 연 탭은 탭 표의 `opener`(크로미움의 `openerId`)다. 창은 보지 않는다. 이벤트로 바로 올리는 길(`guard.rs`)을 놓쳤을 때를 메우는 길이다.
/// 가운데·Cmd+클릭 탭은 `openerId`가 없어 여기로 오지 않는다: 앱이 가로채 처음부터 주인을 정해 만든다(`links.rs`).
/// 새로 올린 탭과 그 작업공간을 돌려준다(부른 쪽이 `Agent::own`으로 컨트롤러에도 알린다).
pub(crate) fn adopt_openees(st: &mut State, tabs: &[TabView]) -> Vec<(String, Option<String>)> {
    adopt(&mut st.agent_tabs, &st.taken, tabs)
}

/// 사용자가 가져간 탭(`taken`)은 연 탭이 에이전트 탭이어도 다시 올리지 않는다.
fn adopt(agent_tabs: &mut HashMap<String, Option<String>>, taken: &HashSet<String>, tabs: &[TabView]) -> Vec<(String, Option<String>)> {
    let mut adopted = Vec::new();
    loop {
        let mut changed = false;
        for t in tabs {
            if agent_tabs.contains_key(&t.id) || taken.contains(&t.id) {
                continue;
            }
            if let Some(ws) = t.opener.as_ref().and_then(|op| agent_tabs.get(op)).cloned() {
                agent_tabs.insert(t.id.clone(), ws.clone());
                adopted.push((t.id.clone(), ws));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    adopted
}

pub(crate) fn validate_name(name: &str) -> Res<()> {
    if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
        return Err(RpcError::invalid("workspace names are 1-40 characters: letters, digits, - _ ."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: &str, opener: Option<&str>, window_id: i64) -> TabView {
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

    fn dialog(seq: u64, message: &str) -> PendingDialog {
        PendingDialog { seq, session: "s".into(), kind: "alert".into(), message: message.into(), default_prompt: String::new(), url: String::new(), opened_ms: 0 }
    }

    /// 숨김 창 예약의 표지 주소는 예약마다 다르고, 에이전트는 그 탭을 아직 쓰지 않은 빈 탭으로 본다(첫 명령이 그 탭에 연다).
    #[test]
    fn the_hidden_window_marker_is_a_unique_blank_url() {
        let (a, b) = (hidden_window_url(1), hidden_window_url(2));
        assert_ne!(a, b);
        assert!(is_blank(&a) && is_blank(&b), "{a}");
        assert!(a.starts_with("about:blank#"));
    }

    /// 첫 대화 상자에 답한 뒤 장부를 지울 때, 그 사이 같은 탭에 뜬 두 번째 대화 상자는 남는다.
    #[test]
    fn forgetting_an_answered_dialog_keeps_a_newer_one() {
        let mut st = State::default();
        st.dialogs.insert("t".into(), dialog(1, "one"));
        // 답하는 사이 두 번째 대화 상자가 같은 칸을 차지했다
        st.dialogs.insert("t".into(), dialog(2, "two"));
        assert!(!st.forget_dialog("t", 1), "dialog 1 is no longer the recorded one");
        assert_eq!(st.dialogs.get("t").map(|d| d.message.as_str()), Some("two"));
        // 두 번째에 답하면 지워진다. 다른 탭이나 이미 없는 번호는 아무것도 지우지 않는다
        st.dialogs.insert("u".into(), dialog(3, "other tab"));
        assert!(!st.forget_dialog("t", 3) && st.dialogs.contains_key("u"));
        assert!(st.forget_dialog("t", 2) && !st.dialogs.contains_key("t"));
        assert!(!st.forget_dialog("t", 2));
    }

    #[test]
    fn only_tabs_opened_by_agent_tabs_are_adopted_whatever_window_they_sit_in() {
        let mut owned: HashMap<String, Option<String>> = HashMap::new();
        owned.insert("w1".into(), Some("research".into()));
        owned.insert("u1".into(), None);
        let tabs = vec![
            view("w1", None, 7),
            view("u1", None, 3),
            view("by-opener", Some("w1"), 9),
            // 가운데·Cmd+클릭 탭: 앱이 적어 둔 출발 탭이 opener로 실려 온다. 출발 탭이 다른 창으로 옮겨 가도 같다
            view("middle-click", Some("w1"), 12),
            view("grandchild", Some("by-opener"), 9),
            // 작업공간 창에 끌어다 놓은 탭·복제한 설정 화면·Cmd+T: 연 탭이 없으니 창이 같아도 사용자의 탭이다
            view("dragged-in", None, 7),
            view("duplicated-settings", None, 7),
            view("unknown-window", None, 0),
            view("by-user-agent-tab", Some("u1"), 3),
            view("by-user-tab", Some("user-parent"), 7),
        ];
        let adopted = adopt(&mut owned, &HashSet::new(), &tabs);
        let ws = |id: &str| owned.get(id).cloned();
        assert_eq!(ws("by-opener"), Some(Some("research".into())));
        assert_eq!(ws("middle-click"), Some(Some("research".into())));
        assert_eq!(ws("grandchild"), Some(Some("research".into())));
        for user in ["dragged-in", "duplicated-settings", "unknown-window", "by-user-tab"] {
            assert_eq!(ws(user), None, "{user}");
        }
        // 사용자 창에 연 에이전트 탭이 연 탭도 같은 쪽(작업공간 없음)으로 올라온다
        assert_eq!(ws("by-user-agent-tab"), Some(None));
        assert_eq!(adopted.len(), 4);
    }

    #[test]
    fn a_popup_the_user_took_into_their_window_is_not_adopted_again() {
        let mut owned: HashMap<String, Option<String>> = HashMap::new();
        owned.insert("w1".into(), Some("research".into()));
        let tabs = vec![view("w1", None, 7), view("popup", Some("w1"), 3), view("its-child", Some("popup"), 3)];
        let taken: HashSet<String> = ["popup".to_string()].into();
        let adopted = adopt(&mut owned, &taken, &tabs);
        assert!(adopted.is_empty(), "{adopted:?}");
        assert_eq!(owned.get("popup"), None, "the user's tab now");
        assert_eq!(owned.get("its-child"), None, "opened by the user's tab");
    }

    /// 작업공간마다 가장 최근에 쓴 탭 하나를 지킨다. 그 작업공간을 20분 넘게 쓰지 않았으면 지키지 않는다.
    #[test]
    fn the_tab_an_agent_last_used_is_kept_while_its_workspace_is_in_use() {
        let now = 100_000_000;
        let min = 60_000;
        let used = [("a", "a1", now - 30 * min), ("a", "a2", now - 2 * min), ("a", "a3", now - 9 * min), ("old", "o1", now - 21 * min), ("old", "o2", now - 25 * min)];
        let kept = working_tabs(used.iter().map(|(w, id, at)| (w.to_string(), id.to_string(), *at)), now);
        assert_eq!(kept, ["a2".to_string()].into());
    }

    /// 하나뿐인 탭을 번갈아 쓰는 작업공간 13개: 가장 최근에 쓴 12개의 탭만 지키고, 가장 오래 안 쓴 작업공간의 탭은 상한이 재울 수 있다.
    /// 결함이던 경우: 13개 탭이 모두 지켜져 고를 탭이 없어 전체 상한(12)이 끝내 맞지 않았다.
    #[test]
    fn working_tabs_beyond_the_total_cap_lose_their_protection() {
        let now = 100_000_000;
        let used: Vec<(String, String, u64)> = (0..13u64).map(|i| (format!("w{i}"), format!("t{i}"), now - (13 - i) * 60_000)).collect();
        let kept = working_tabs(used.iter().cloned(), now);
        assert_eq!(kept.len(), LIVE_TOTAL);
        assert!(!kept.contains("t0"), "the least recently used workspace's tab is still kept");
        let live: Vec<(String, String)> = used.iter().map(|(ws, id, _)| (id.clone(), ws.clone())).collect();
        let candidates: Vec<(String, String)> = live.iter().filter(|(id, _)| !kept.contains(id)).cloned().collect();
        assert_eq!(pick_victims(&live, &HashSet::new(), &candidates, None), ["t0"]);
    }

    /// 전체 상한만 넘으면 여는 작업공간의 탭을 먼저 재운다(다른 에이전트의 탭은 그대로). 동결이 진행 중인 탭은 세지 않아 같은 초과분으로 또 고르지 않는다.
    /// 자기 상한을 넘은 작업공간은 그 작업공간의 탭으로 맞춘다. 고를 탭이 없으면 아무것도 재우지 않는다(여는 것은 막지 않는다).
    #[test]
    fn the_cap_prefers_the_openers_own_tabs_and_counts_freezes_in_flight() {
        let tabs = |ws: &str, n: usize| (0..n).map(|i| (format!("{ws}{i}"), ws.to_string())).collect::<Vec<_>>();
        let none = HashSet::new();
        // a 4개, b 6개, c 2개 = 12. b의 탭이 가장 오래됐지만 a에 하나 더 열면 a의 가장 오래된 탭을 재운다
        let live: Vec<(String, String)> = [tabs("a", 4), tabs("b", 6), tabs("c", 2)].concat();
        let oldest_first: Vec<(String, String)> = [tabs("b", 6), tabs("a", 4), tabs("c", 2)].concat();
        assert_eq!(pick_victims(&live, &none, &oldest_first, Some("a")), ["a0"]);
        // a0의 동결이 아직 진행 중인데 a4가 열려 13개다: a0은 곧 빠지므로 12개로 세어 더 재우지 않는다
        let going: HashSet<String> = ["a0".to_string()].into();
        let live13: Vec<(String, String)> = [live.clone(), vec![("a4".to_string(), "a".to_string())]].concat();
        assert_eq!(pick_victims(&live13, &going, &oldest_first, None), Vec::<String>::new(), "a freeze in flight was counted as live");
        // 1초 작업: 전체만 넘고 여는 작업공간이 없으면 가장 오래 안 쓴 탭
        let live13b: Vec<(String, String)> = [live.clone(), vec![("c2".to_string(), "c".to_string())]].concat();
        assert_eq!(pick_victims(&live13b, &none, &oldest_first, None), ["b0"]);
        // 팝업으로 b가 7개: b의 탭으로 맞춘다
        let live_b7: Vec<(String, String)> = [tabs("b", 7)].concat();
        assert_eq!(pick_victims(&live_b7, &none, &[("c0".into(), "c".into()), ("b3".into(), "b".into())], None), ["b3"]);
        // 고를 탭이 없다
        assert!(pick_victims(&live, &none, &[], Some("a")).is_empty());
    }

    #[test]
    fn workspace_names_are_simple() {
        assert!(validate_name("research-1").is_ok());
        for bad in ["", "a b", "x/y", &"z".repeat(41), "한글"] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ending_a_held_workspace_asks_the_prompting_tabs_first_in_workspace_order() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(asking_order(&ids(&["a", "b", "c", "d"]), &ids(&["d", "b"])), ids(&["b", "d", "a", "c"]));
        assert_eq!(asking_order(&ids(&["a", "b"]), &[]), ids(&["a", "b"]));
        assert_eq!(asking_order(&[], &ids(&["x"])), Vec::<String>::new(), "a tab outside the workspace is never closed");
    }

    #[test]
    fn one_tab_at_a_time_waits_for_the_answer_and_stops_when_the_user_stays() {
        let ms = Duration::from_millis;
        // 닫혔다: 다음 탭으로
        assert_eq!(leave_step(true, false, ms(10), None, None), LeaveStep::Next);
        assert_eq!(leave_step(true, false, ms(10), Some(ms(900)), Some(ms(100))), LeaveStep::Next);
        // 확인 창이 떠 있는 동안은 기다린다(닫기를 시작한 지 오래여도)
        assert_eq!(leave_step(false, true, ms(60_000), Some(ms(60_000)), None), LeaveStep::Wait);
        // 답하지 않은 채 상한이 지났다: 멈춘다
        assert_eq!(leave_step(false, true, USER_LEAVE_WAIT, Some(USER_LEAVE_WAIT), None), LeaveStep::Stayed);
        // 확인 창이 닫혔는데 탭이 남았다: 떠나기면 곧 닫히므로 잠깐 기다리고, 그래도 남으면 머물기다
        assert_eq!(leave_step(false, false, ms(5_000), Some(ms(3_000)), Some(STAY_GRACE - ms(1))), LeaveStep::Wait);
        assert_eq!(leave_step(false, false, ms(5_000), Some(ms(3_000)), Some(STAY_GRACE)), LeaveStep::Stayed);
        // 확인 창 없이 닫히지 않는 탭: 잠깐 기다린 뒤 다음 탭으로(남은 탭으로 센다)
        assert_eq!(leave_step(false, false, CLOSE_STALL - ms(1), None, None), LeaveStep::Wait);
        assert_eq!(leave_step(false, false, CLOSE_STALL, None, None), LeaveStep::Next);
    }
}
