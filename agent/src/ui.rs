//! 앱의 표시기(사용자 창 오른쪽 위)가 읽는 작업공간 상태와, 마우스를 올렸을 때 보여 주는 실시간 미리보기.
//!
//! 단일 원본은 `Agent`다. 이 모듈은 에이전트의 장부(작업공간·에이전트 탭)와 컨트롤러의 탭 표에서 `UiSnapshot`을 만들어 `tokio::sync::watch`로 내보낸다.
//! - 작업공간 수 `N`: 장부에 탭이 하나 이상 있는 작업공간 수. 만드는 중이거나 탭이 모두 닫힌 항목은 세지 않는다(탭의 대상 id가 바뀌는 동안은 센다).
//! - 끝난 작업공간(`UiSnapshot::ended`): 정말 끝난 것만. 앱은 이 목록을 보고 덮개 화면을 닫는다. 조종권·마지막 동작은 `control`.
//! - 실행 중인 명령 수: 요청 처리를 실제로 시작한 명령의 수(`RunGuard`). 끝나거나 실패하거나 취소(future가 버려짐)되면 줄어든다. 목록·상태 조회는 세지 않는다.
//!   탭을 쉬게 두는 시간(`busy_secs`)과는 별개의 값이다.
//! 화면이 아닌 이 층은 AppKit을 모른다. 앱(`app/src/agent_ui.rs`)이 구독해 그린다.
use crate::agent::{Agent, Workspace};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tabripple_core::TabView;
use tokio::sync::{Notify, mpsc, oneshot};

/// 표시기에 보여 줄 탭 하나.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabSummary {
    pub id: String,
    pub title: String,
    pub url: String,
    /// 그 창에서 지금 보이는(선택된) 탭.
    pub active: bool,
}

/// 누가 작업공간의 페이지를 조작하는가(조종권).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Control {
    #[default]
    Agent,
    /// 사용자가 조작한다. 이 작업공간의 페이지·탭을 다루는 에이전트 명령은 곧바로 거절된다(`user_in_control`).
    User { reason: HandoffReason, message: Option<String> },
    /// 사용자가 중지를 눌렀다. 이 작업공간의 에이전트 명령은 작업공간이 닫힐 때까지 모두 거절된다(`stopped`).
    Stopped,
}

impl Control {
    /// Stop ends automation, not the user's ability to edit or answer leave prompts.
    pub fn user_held(&self) -> bool {
        matches!(self, Self::User { .. } | Self::Stopped)
    }
}

/// 조종권이 사용자에게 넘어간 까닭.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffReason {
    /// 사용자가 조종권 막대에서 "직접 조작하기"를 눌렀다.
    UserTookOver,
    /// 에이전트가 `handoff` 도구를 불렀다(로그인, 보안 문자, 2단계 인증 등). `message`는 에이전트가 쓴 글이다(그대로 보인다).
    AgentAsked,
    /// 작업공간 탭에 브라우저 권한 요청 창이 떴다(종류: "notifications", "geolocation", "camera" 등).
    Permission(String),
}

/// 에이전트가 작업공간에서 마지막으로 한 보이는 페이지 동작(덮개 화면의 커서와 말풍선을 움직인다).
#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    /// 에이전트 전체에서 동작마다 하나씩 오른다(앱은 `seq`가 바뀔 때만 움직임을 그린다).
    pub seq: u64,
    /// 동작한 탭의 대상 id.
    pub tab: String,
    pub kind: ActivityKind,
    /// 말풍선 글: 도구 호출에 에이전트가 준 `label`, 없으면 `kind`의 기본 한국어 글(`workspace_strings::activity_label`).
    pub label: String,
    /// 그 탭의 레이아웃 뷰포트 기준 CSS px 좌표(0,0 = 보이는 페이지 왼쪽 위). 누르기·입력·선택·올리기는 요소의 한가운데, 스크롤은 뷰포트 한가운데.
    /// 이동·읽기·요소 없는 키는 None.
    pub point: Option<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityKind {
    Press,
    Type,
    Scroll,
    Key,
    Select,
    Navigate,
    Read,
    Upload,
}

/// 표시기에 보여 줄 작업공간 하나.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSummary {
    pub name: String,
    /// 작업공간 id(`Workspace::instance`): 앱이 숨김 창의 주인으로 적는 값. 같은 이름으로 다시 만든 작업공간은 다른 id다.
    pub id: String,
    /// 보이는 탭이 맨 앞, 그다음 최근에 쓴 순서.
    pub tabs: Vec<TabSummary>,
    /// 이 작업공간에서 지금 실행 중인 명령 수.
    pub running: u32,
    /// 조종권.
    pub control: Control,
    /// 에이전트의 마지막 보이는 페이지 동작.
    pub activity: Option<Activity>,
}

/// 표시기가 그리는 전체 상태. `revision`은 내용이 바뀔 때만 오른다.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UiSnapshot {
    pub revision: u64,
    pub workspaces: Vec<WorkspaceSummary>,
    /// 작업공간이 없는 명령(`web_read`, 사용자 창의 에이전트 탭)까지 합친, 실행 중인 명령 수.
    pub running_total: u32,
    /// 이 실행에서 정말 끝난 작업공간 id(`Workspace::instance`), 가장 최근 것이 끝(최대 `MAX_ENDED`개).
    /// `workspace_close`, 사용자의 종료 단추, 마지막 탭이 정말 닫힘(또는 사용자가 자기 창으로 가져감)으로 끝난 것만 든다.
    /// 탭의 대상 id가 바뀌는 동안(렌더러 버리기, 미리 그린 페이지의 활성화) `workspaces`에서 잠깐 빠지는 일은 끝난 것이 아니다.
    pub ended: Vec<String>,
}

/// `UiSnapshot::ended`에 남기는 수.
pub const MAX_ENDED: usize = 64;

impl UiSnapshot {
    /// revision을 뺀 내용이 같은가.
    fn same_content(&self, other: &UiSnapshot) -> bool {
        self.workspaces == other.workspaces && self.running_total == other.running_total && self.ended == other.ended
    }
}

/// `FrameMeta`: 미리보기 화면 한 장이 그린 페이지의 크기와 자리(`Page.screencastFrame`의 `metadata`). 앱이 `Activity::point`를 그린 화면 위로 옮길 때 쓴다.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameMeta {
    /// 그린 페이지 영역의 CSS px 너비·높이(`deviceWidth`·`deviceHeight`).
    pub css_w: f64,
    pub css_h: f64,
    /// 화면 위쪽에서 페이지가 시작하는 자리(CSS px, `offsetTop`).
    pub offset_top: f64,
    /// 페이지 확대 배율(`pageScaleFactor`).
    pub page_scale: f64,
}

impl FrameMeta {
    /// 화면 받기 이벤트의 `metadata`에서 읽는다. 크기가 없으면 None.
    pub(crate) fn from_metadata(m: &Value) -> Option<FrameMeta> {
        let f = |k: &str| m.get(k).and_then(Value::as_f64);
        Some(FrameMeta { css_w: f("deviceWidth")?, css_h: f("deviceHeight")?, offset_top: f("offsetTop").unwrap_or(0.0), page_scale: f("pageScaleFactor").unwrap_or(1.0) })
    }
}


/// 에이전트가 그 창 안에서 고르는 중인 작업공간 탭(대상 id)마다 고르는 중인 수와 마지막으로 끝난 시각(밀리초). 앱이 UI 스레드에서 직접 읽는다(`hidden_ws`):
/// 크로미움은 탭을 고르며 그 탭이 든 창을 앞으로 올리고 앱을 활성화하려 하는데, 그동안 앱은 그 창을 올리지 않고 앱도 활성화하지 않는다.
/// 막는 것은 그 탭이 든 창뿐이다: 같은 때 사용자가 다른 창(열어 둔 다른 작업공간 창 등)을 올리는 것은 막지 않는다.
struct Quiet {
    target: String,
    held: u32,
    ended_ms: u64,
}

static QUIET: Mutex<Vec<Quiet>> = Mutex::new(Vec::new());

fn quiet_list() -> std::sync::MutexGuard<'static, Vec<Quiet>> {
    QUIET.lock().unwrap_or_else(|e| e.into_inner())
}

/// 에이전트가 고르는 중이거나 `grace_ms` 안에 고르기를 끝낸 작업공간 탭들(대상 id).
pub fn quiet_targets(grace_ms: u64) -> Vec<String> {
    let now = tabripple_core::util::now_ms();
    quiet_list().iter().filter(|q| q.held > 0 || now.saturating_sub(q.ended_ms) < grace_ms).map(|q| q.target.clone()).collect()
}

/// 에이전트가 작업공간 탭을 고르는 중이거나 `grace_ms` 안에 끝났는가(어느 탭이든).
pub fn quiet_activation(grace_ms: u64) -> bool {
    !quiet_targets(grace_ms).is_empty()
}

/// 작업공간 탭 하나를 고르는 동안 쥐는 표(`quiet_targets`). 끝나거나 future가 버려져도 `Drop`이 푼다.
pub(crate) struct QuietActivation(String);

impl QuietActivation {
    pub(crate) fn begin(target: &str) -> QuietActivation {
        let mut list = quiet_list();
        match list.iter_mut().find(|q| q.target == target) {
            Some(q) => q.held += 1,
            None => list.push(Quiet { target: target.to_string(), held: 1, ended_ms: 0 }),
        }
        QuietActivation(target.to_string())
    }
}

impl Drop for QuietActivation {
    fn drop(&mut self) {
        let now = tabripple_core::util::now_ms();
        let mut list = quiet_list();
        if let Some(q) = list.iter_mut().find(|q| q.target == self.0) {
            q.held = q.held.saturating_sub(1);
            q.ended_ms = now;
        }
        // 오래전에 끝난 표는 지운다(남겨 둘 까닭이 없다)
        list.retain(|q| q.held > 0 || now.saturating_sub(q.ended_ms) < 60_000);
    }
}

/// 작업공간(없으면 None)별로 실행 중인 명령 수.
#[derive(Default)]
pub(crate) struct RunCounts {
    inner: Mutex<HashMap<Option<String>, u32>>,
    changed: Notify,
}

impl RunCounts {
    pub(crate) fn enter(self: &Arc<Self>, ws: Option<String>) -> RunGuard {
        *self.inner.lock().unwrap().entry(ws.clone()).or_insert(0) += 1;
        self.changed.notify_one();
        RunGuard { counts: self.clone(), ws }
    }

    pub(crate) fn snapshot(&self) -> HashMap<Option<String>, u32> {
        self.inner.lock().unwrap().clone()
    }

    pub(crate) async fn changed(&self) {
        self.changed.notified().await;
    }
}

/// 명령이 실행되는 동안 쥐는 표. 끝나거나 future가 버려져도 `Drop`이 수를 줄인다.
pub(crate) struct RunGuard {
    counts: Arc<RunCounts>,
    ws: Option<String>,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut m = self.counts.inner.lock().unwrap();
        if let Some(n) = m.get_mut(&self.ws) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.ws);
            }
        }
        drop(m);
        self.counts.changed.notify_one();
    }
}

/// 이 요청이 표시기에 "실행 중인 명령"으로 세어지는가. 목록·상태·활동 조회는 세지 않는다(표시기가 영원히 돌지 않게).
pub(crate) fn counts_as_command(method: &str) -> bool {
    matches!(method, "tabs.open" | "tabs.activate" | "tabs.close" | "tabs.hold" | "tabs.release" | "workspace.create" | "workspace.close" | "web.read") || method.starts_with("page.")
}

/// 장부와 탭 표에서 표시기 상태를 만든다(순수 함수). 조종권과 마지막 동작은 기본값이다(부른 쪽이 채운다).
/// 작업공간은 장부에 탭이 하나라도 있으면 든다: 탭이 탭 표에서 잠깐 빠져도(대상 id가 바뀌는 사이) 작업공간이 목록에서 사라지지 않는다.
/// 장부의 탭은 정말 닫혔거나 오래 보이지 않을 때만 지워진다(`Agent::prune`).
pub(crate) fn build(
    workspaces: &BTreeMap<String, Workspace>,
    agent_tabs: &HashMap<String, Option<String>>,
    tabs: &[TabView],
    running: &HashMap<Option<String>, u32>,
) -> (Vec<WorkspaceSummary>, u32) {
    let mut out = Vec::new();
    for (name, ws) in workspaces {
        if !agent_tabs.values().any(|w| w.as_deref() == Some(name.as_str())) {
            continue;
        }
        let mut mine: Vec<&TabView> = tabs.iter().filter(|t| agent_tabs.get(&t.id).is_some_and(|w| w.as_deref() == Some(name.as_str()))).collect();
        mine.sort_by(|a, b| b.active.cmp(&a.active).then(b.last_active.cmp(&a.last_active)).then(a.id.cmp(&b.id)));
        out.push(WorkspaceSummary {
            name: name.clone(),
            id: ws.instance.clone(),
            tabs: mine.iter().map(|t| TabSummary { id: t.id.clone(), title: t.title.clone(), url: t.url.clone(), active: t.active }).collect(),
            running: running.get(&Some(name.clone())).copied().unwrap_or(0),
            control: Control::Agent,
            activity: None,
        });
    }
    (out, running.values().sum())
}

/// 미리보기 화면 한 장(JPEG). `jpeg`가 비었으면 화면이 아니라 알림이다:
/// `tab`도 비었으면 보여 줄 탭이 없다(작업공간의 탭이 모두 닫혔거나 동결됐다, `is_nothing`), `tab`이 있으면 그 탭으로 옮겨 가 첫 화면을 기다린다(`is_switch`).
pub struct PreviewFrame {
    pub tab: String,
    pub jpeg: Vec<u8>,
    pub at: Instant,
    /// 이 화면이 그린 페이지의 크기·자리(화면일 때만. 알림이면 None).
    pub meta: Option<FrameMeta>,
}

impl PreviewFrame {
    fn notice(tab: Option<&str>) -> PreviewFrame {
        PreviewFrame { tab: tab.unwrap_or_default().to_string(), jpeg: Vec::new(), at: Instant::now(), meta: None }
    }

    /// 보여 줄 탭이 없다: 앞서 보이던 화면을 지우고 빈 상태를 보인다.
    pub fn is_nothing(&self) -> bool {
        self.jpeg.is_empty() && self.tab.is_empty()
    }

    /// 다른 탭으로 옮겨 갔다: 앞서 보이던(닫혔을 수 있는) 탭의 화면을 지우고 새 화면을 기다린다.
    pub fn is_switch(&self) -> bool {
        self.jpeg.is_empty() && !self.tab.is_empty()
    }
}

/// 미리보기 `token`이 지금 주인이 `owner`인 세션의 화면 받기를 가져도 되는가: 주인이 없거나 자기이거나 자기보다 앞선(번호가 작은) 미리보기일 때만.
fn may_take_screencast(owner: Option<u64>, token: u64) -> bool {
    owner.is_none_or(|o| o <= token)
}

/// 미리보기를 켜 둔 동안 쥔다. 버리면 화면 보내기가 멈춘다.
pub struct PreviewHandle {
    _stop: oneshot::Sender<()>,
    paused: tokio::sync::watch::Sender<bool>,
}

impl PreviewHandle {
    /// 화면 받기를 잠시 멈추거나(`true`) 다시 켠다. 그리는 곳이 보이지 않을 때(가려졌다, 최소화했다, 앱을 숨겼다) 멈춰
    /// 크로미움이 화면을 찍어 JPEG로 만드는 일을 하지 않게 한다. 다시 켜면 크로미움이 지금 화면을 한 장 바로 보낸다(멈춘 사이 바뀐 화면이 남지 않는다).
    pub fn set_paused(&self, paused: bool) {
        self.paused.send_if_modified(|p| std::mem::replace(p, paused) != paused);
    }
}

/// 미리보기 화면 사이의 가장 짧은 간격(초당 30장). 크로미움은 화면이 바뀔 때마다(60장/초) 찍어 JPEG로 만들어 보내므로,
/// 계속 바뀌는 페이지(시세판 등)를 비추면 브라우저 프로세스가 코어 하나의 절반 넘게 쓴다. 화면 받기의 확인(`screencastFrameAck`)을 이 간격으로 늦춰 보내
/// 크로미움이 그만큼만 찍게 한다. 화면은 받는 즉시 그린다(늦어지는 것은 다음 화면을 찍는 때뿐이다).
pub(crate) const PREVIEW_FRAME_GAP: Duration = Duration::from_millis(33);
/// 마지막 화면 뒤로 이만큼 새 화면이 없으면 움직임이 멎은 것으로 본다.
pub(crate) const PREVIEW_SETTLE: Duration = Duration::from_millis(250);
/// 앞 화면에서 이 안에 온 화면은 잇달아 온 것이다.
const PREVIEW_MOTION_WINDOW: Duration = Duration::from_millis(150);
/// 잇달아 오는 화면이 이만큼 이어져야 움직이는 중으로 보고 낮은 화질로 다시 시작한다. 1초마다 0.3초씩 움직이는 시세판처럼
/// 짧게 움직이는 페이지가 바뀔 때마다 화질을 내렸다 올리며 화면 받기를 두 번씩 다시 시작하지 않게 한다.
pub(crate) const PREVIEW_MOTION_SUSTAIN: Duration = Duration::from_millis(700);
/// 멎은 화면을 받으려는 다시 시작은 이 간격에 한 번까지만 한다(그 사이 멎으면 간격이 찬 뒤에 받는다).
pub(crate) const PREVIEW_SETTLE_MIN_GAP: Duration = Duration::from_secs(2);

/// 화면 받기의 화질. 움직이는 동안은 낮춰 찍고, 멎으면 또렷한 화질로 다시 시작해 멎은 화면을 한 장 받는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CastQuality {
    Still,
    Motion,
}

impl CastQuality {
    pub(crate) fn jpeg(self) -> u8 {
        match self {
            CastQuality::Still => 75,
            CastQuality::Motion => 55,
        }
    }
}

/// 화면 받기 한 세션의 속도·화질을 정한다(시각을 받아 계산만 한다).
/// - 확인은 앞 확인에서 `PREVIEW_FRAME_GAP` 뒤에 보낸다(조용하다가 바뀐 화면은 바로 확인한다).
/// - 잇달아 오는 화면이 `PREVIEW_MOTION_SUSTAIN` 넘게 이어질 때만 낮은 화질로 다시 시작한다.
/// - 확인을 늦춘 사이 바뀐 화면은 크로미움이 버린다(보낼 수 있는 수가 차 있다): 그 뒤 화면이 더 바뀌지 않으면 마지막 모습이 오지 않는다.
///   그래서 확인을 늦춘 적이 있거나 움직이던 화면이 `PREVIEW_SETTLE` 동안 조용하면 또렷한 화질로 다시 시작한다(크로미움은 시작할 때 지금 화면을 한 장 보낸다).
///   이 다시 시작은 `PREVIEW_SETTLE_MIN_GAP`에 한 번까지만 한다: 짧게 자주 움직이는 페이지는 마지막 모습을 조금 늦게 받는 대신 화면 받기를 덜 다시 시작한다.
#[derive(Debug)]
pub(crate) struct CastPacer {
    last_ack: Option<Instant>,
    last_frame: Option<Instant>,
    /// 지금 잇달아 오는 화면(앞 화면에서 `PREVIEW_MOTION_WINDOW` 안)의 첫 화면이 온 때.
    run_start: Option<Instant>,
    quality: CastQuality,
    /// 이 시작 뒤로 확인을 늦춘 적이 있다.
    deferred: bool,
    /// 멎은 화면을 받으려고 마지막으로 다시 시작한 때.
    last_settle: Option<Instant>,
}

impl CastPacer {
    pub(crate) fn new() -> CastPacer {
        CastPacer { last_ack: None, last_frame: None, run_start: None, quality: CastQuality::Still, deferred: false, last_settle: None }
    }

    pub(crate) fn quality(&self) -> CastQuality {
        self.quality
    }

    /// 화면 한 장이 `now`에 왔다: 그 확인을 보낼 때와, 화질을 바꿔 다시 시작해야 하면 그 화질(그때는 앞선 확인이 필요 없다).
    pub(crate) fn on_frame(&mut self, now: Instant) -> (Instant, Option<CastQuality>) {
        let at = self.last_ack.map_or(now, |a| (a + PREVIEW_FRAME_GAP).max(now));
        if at > now {
            self.deferred = true;
        }
        self.last_ack = Some(at);
        let quick = self.last_frame.is_some_and(|f| now.saturating_duration_since(f) <= PREVIEW_MOTION_WINDOW);
        if !quick || self.run_start.is_none() {
            self.run_start = Some(now);
        }
        self.last_frame = Some(now);
        let sustained = self.run_start.is_some_and(|s| now.saturating_duration_since(s) >= PREVIEW_MOTION_SUSTAIN);
        if self.quality == CastQuality::Still && sustained {
            self.restart(CastQuality::Motion);
            return (at, Some(CastQuality::Motion));
        }
        (at, None)
    }

    /// 조용한지 볼 때(볼 일이 없으면 None): 움직이는 중이었거나 확인을 늦춘 적이 있으면 마지막 화면 뒤 `PREVIEW_SETTLE`,
    /// 다만 앞서 멎은 화면을 받으려고 다시 시작한 때에서 `PREVIEW_SETTLE_MIN_GAP`이 지난 뒤.
    pub(crate) fn settle_at(&self) -> Option<Instant> {
        if self.quality != CastQuality::Motion && !self.deferred {
            return None;
        }
        let quiet = self.last_frame? + PREVIEW_SETTLE;
        Some(self.last_settle.map_or(quiet, |s| quiet.max(s + PREVIEW_SETTLE_MIN_GAP)))
    }

    /// `now`에 조용한지 본다: 그렇다면 또렷한 화질로 다시 시작할 것(`Still`)을 돌려준다.
    pub(crate) fn on_quiet(&mut self, now: Instant) -> Option<CastQuality> {
        if !self.settle_at().is_some_and(|t| now >= t) {
            return None;
        }
        self.restart(CastQuality::Still);
        self.run_start = None;
        self.last_settle = Some(now);
        Some(CastQuality::Still)
    }

    /// 화면 받기를 이 화질로 다시 시작했다: 크로미움 쪽 세는 수가 처음부터다(앞선 확인은 버린다).
    pub(crate) fn restart(&mut self, q: CastQuality) {
        self.quality = q;
        self.deferred = false;
        self.last_ack = None;
    }
}

/// 미리보기 하나가 켠 화면 받기의 세대와, 늦춰 보낼 확인. 켜거나 다시 시작하거나 끌 때마다 세대가 바뀌고 앞 세대의 화면과 확인은 버린다:
/// 화질을 바꾸거나 멈추기 전에 와 쌓여 있던 화면을 다시 켠 뒤에 그리거나(옛 화면이 새 화면 위에 그려진다) 속도 계산에 세지 않고,
/// 다른 미리보기가 이 세션을 가져간 뒤 앞 화면 받기의 확인을 보내지 않는다.
/// 크로미움의 화면 번호(`sessionId`)는 `Page.startScreencast` 때마다 오른다. 앞 세대의 화면은 끄기의 답보다 먼저 오므로(CDP는 한 연결에서 차례대로 온다)
/// 새로 켜기 전에 받아 둔 화면을 비우며 번호를 기억해 두고(`saw`, `begin`), 그 번호 이하의 화면은 받지 않는다(끄기 뒤에 끝난 인코딩도 앞 번호로 온다).
/// 남는 틈: 끄기 전에 찍어 새로 켠 뒤에 인코딩이 끝난 화면은 크로미움이 새 번호를 붙여 보내므로 가려낼 수 없다.
#[derive(Debug, Default)]
pub(crate) struct CastGate {
    /// 세대(켜고 끌 때마다 오른다).
    epoch: u64,
    /// 이 번호 이하의 화면은 앞 세대의 것이다.
    floor: Option<i64>,
    /// 이 세션에서 본 가장 큰 화면 번호(받았든 버렸든).
    seen: Option<i64>,
    /// 이 세대에서 받은 가장 큰 화면 번호: 번호가 거꾸로 가는 화면은 앞 세대의 것이다.
    top: Option<i64>,
    /// 늦춰 보낼 확인: (보낼 때, 화면 번호, 세대)
    acks: std::collections::VecDeque<(Instant, i64, u64)>,
}

impl CastGate {
    /// 이 세션의 화면을 하나 봤다(받지 않고 버리는 화면도 센다).
    pub(crate) fn saw(&mut self, id: i64) {
        self.seen = Some(self.seen.map_or(id, |s| s.max(id)));
    }

    /// 이 세대의 화면이면 받는다(true).
    pub(crate) fn take(&mut self, id: i64) -> bool {
        self.saw(id);
        if self.floor.is_some_and(|f| id <= f) || self.top.is_some_and(|t| id < t) {
            return false;
        }
        self.top = Some(id);
        true
    }

    /// 화면 받기를 껐다(멈췄다, 다른 탭으로 옮겼다, 다른 미리보기가 가져갔다): 늦춰 둔 확인을 버리고 세대를 넘긴다.
    pub(crate) fn end(&mut self) {
        self.epoch += 1;
        self.acks.clear();
        self.top = None;
    }

    /// 새 세대를 켜기 직전(앞 세대가 보낸 화면을 모두 `saw`한 뒤): 지금까지 본 번호 이하의 화면은 받지 않는다.
    pub(crate) fn begin(&mut self) {
        self.end();
        self.floor = self.seen;
    }

    /// 이 세대 화면 `id`의 확인을 `at`에 보낸다.
    pub(crate) fn defer_ack(&mut self, at: Instant, id: i64) {
        self.acks.push_back((at, id, self.epoch));
    }

    /// 가장 먼저 보낼 확인의 때.
    pub(crate) fn next_ack(&self) -> Option<Instant> {
        self.acks.front().map(|a| a.0)
    }

    /// `now`까지 보낼 확인(이 세대의 것만). `owned`가 아니면(이 미리보기가 세션의 화면 받기를 쥐고 있지 않다) 아무것도 보내지 않고 모두 버린다.
    pub(crate) fn due_acks(&mut self, now: Instant, owned: bool) -> Vec<i64> {
        if !owned {
            self.end();
            return Vec::new();
        }
        let mut out = Vec::new();
        while let Some(&(at, id, g)) = self.acks.front() {
            if at > now {
                break;
            }
            self.acks.pop_front();
            if g == self.epoch {
                out.push(id);
            }
        }
        out
    }
}

/// 받아 두고 아직 읽지 않은 이벤트를 비운다: 세션 `session`의 화면이면 번호를 `gate`에 남긴다. 이 미리보기는 화면 말고 다른 이벤트를 보지 않는다.
fn drain_frames(events: &mut tokio::sync::broadcast::Receiver<tabripple_core::cdp::Event>, session: &str, gate: &mut CastGate) {
    use tokio::sync::broadcast::error::TryRecvError;
    loop {
        match events.try_recv() {
            Ok(ev) => {
                if ev.method == "Page.screencastFrame" && ev.session.as_deref() == Some(session) {
                    if let Some(id) = ev.params.get("sessionId").and_then(Value::as_i64) {
                        gate.saw(id);
                    }
                }
            }
            Err(TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
}

fn cast_params(max_w: u32, max_h: u32, q: CastQuality) -> Value {
    json!({ "format": "jpeg", "quality": q.jpeg(), "maxWidth": max_w, "maxHeight": max_h, "everyNthFrame": 1 })
}

impl Agent {
    /// 표시기 상태의 구독 채널. 새로 구독하면 최신 상태를 바로 받는다.
    pub fn subscribe_ui(&self) -> tokio::sync::watch::Receiver<UiSnapshot> {
        self.ui_tx.subscribe()
    }

    /// 지금의 표시기 상태(구독 없이 한 번).
    pub fn ui_snapshot(&self) -> UiSnapshot {
        self.ui_tx.borrow().clone()
    }

    fn compute_ui(&self) -> (Vec<WorkspaceSummary>, u32, Vec<String>) {
        // 크로미움이 동결 탭의 렌더러를 버려 탭 id가 바뀌었으면 장부를 새 id로 옮긴 뒤 센다(옮기지 않으면 작업공간이 비어 보인다)
        let mut st = self.state.lock().unwrap();
        let tabs = self.tabs_synced(&mut st);
        let (mut list, total) = build(&st.workspaces, &st.agent_tabs, &tabs, &self.running.snapshot());
        for w in &mut list {
            w.control = st.control.get(&w.id).cloned().unwrap_or_default();
            w.activity = st.activity.get(&w.id).cloned();
        }
        // 사용자가 조종권을 쥔 작업공간의 탭을 컨트롤러에 알린다: 앱을 끝낼 때 그 탭은 사용자 탭처럼 이탈 확인 창을 사용자에게 맡긴다(`Controller::set_user_held`)
        let held: Vec<String> = list.iter().filter(|w| w.control.user_held()).flat_map(|w| w.tabs.iter().map(|t| t.id.clone())).collect();
        self.ctl.set_user_held(&held);
        (list, total, st.ended.iter().cloned().collect())
    }

    /// 상태를 다시 계산해 바뀌었을 때만 내보낸다.
    pub(crate) fn publish_ui(&self) {
        // 조종권·작업공간 탭이 바뀌는 곳은 모두 여기를 지난다(주기 작업도 400ms마다 부른다): 동결 정책에 아무도 보지 않는 탭을 알린다
        self.sync_unattended();
        let (workspaces, running_total, ended) = self.compute_ui();
        self.ui_tx.send_if_modified(|cur| {
            let next = UiSnapshot { revision: cur.revision + 1, workspaces, running_total, ended };
            if cur.same_content(&next) {
                return false;
            }
            *cur = next;
            true
        });
    }

    /// 상태 내보내기와 작업공간 탭의 포커스 에뮬레이션을 돌리는 작업(tokio 런타임 안에서 부른다). 에이전트가 사라지면 끝난다.
    pub(crate) fn spawn_ui(self: &Arc<Self>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let me = Arc::downgrade(self);
        let counts = self.running.clone();
        rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = counts.changed() => {}
                    _ = tokio::time::sleep(Duration::from_millis(400)) => {}
                }
                let Some(agent) = me.upgrade() else { break };
                // 정말 닫힌 탭을 장부에서 빼야 마지막 탭이 닫힌 작업공간이 끝난 것으로 알려진다(명령이 오지 않아도)
                agent.prune();
                agent.publish_ui();
                agent.ensure_focus_emulation().await;
            }
        });
    }

    /// 에이전트가 쓰는 작업공간 탭에 CDP 포커스 에뮬레이션을 켠다(`Emulation.setFocusEmulationEnabled`).
    /// 숨긴 창의 뒤쪽 탭은 크로미움이 보이지 않는 탭으로 보고 그리기와 타이머를 늦추는데, 일하는 탭은 정상 속도로 돌아야 한다.
    /// 페이지의 `visibilityState`를 자바스크립트로 속이지 않고 브라우저의 공식 에뮬레이션을 쓴다. 사용자 탭에는 켜지 않는다.
    /// 쉬는 시간(`busy_secs`)이 지난 탭은 도로 끈다: 켜 둔 탭은 보이는 탭으로 보여 동결 대상에서 영원히 빠지기 때문이다.
    /// 세션마다 상태가 바뀔 때만 보내고(새 세션은 다음 주기에 켠다), 실패하면 다음 주기에 다시 한다.
    async fn ensure_focus_emulation(&self) {
        let todo: Vec<(String, String, bool)> = {
            let st = self.state.lock().unwrap();
            let mut emulated = self.emulated.lock().unwrap();
            let live: Vec<(String, String, bool)> = st
                .agent_tabs
                .iter()
                .filter(|(_, ws)| ws.is_some())
                .filter_map(|(id, _)| self.ctl.session_of(id).ok().map(|s| (id.clone(), s, self.ctl.is_busy(id))))
                .collect();
            let sessions: HashSet<&String> = live.iter().map(|(_, s, _)| s).collect();
            emulated.retain(|s| sessions.contains(s));
            live.into_iter()
                .filter(|(_, s, want)| if *want { emulated.insert(s.clone()) } else { emulated.remove(s) })
                .collect()
        };
        for (id, session, enabled) in todo {
            let r = self.ctl.cdp().page(&session, "Emulation.setFocusEmulationEnabled", json!({ "enabled": enabled })).await;
            if let Err(e) = r {
                let mut emulated = self.emulated.lock().unwrap();
                if enabled {
                    emulated.remove(&session);
                } else {
                    emulated.insert(session.clone());
                }
                tabripple_core::trace::log(format!("agent: focus emulation failed for {}: {e}", &id[..id.len().min(8)]));
            }
        }
    }

    /// 이 작업공간에서 미리보기로 보여 줄 탭: 창에서 보이는 탭, 없으면 가장 최근에 쓴 탭.
    fn preview_tab(&self, ws: &str) -> Option<String> {
        let st = self.state.lock().unwrap();
        let tabs = self.ctl.list_tabs();
        let mut mine: Vec<&TabView> = tabs.iter().filter(|t| t.attached && !t.frozen && st.agent_tabs.get(&t.id).is_some_and(|w| w.as_deref() == Some(ws))).collect();
        mine.sort_by(|a, b| b.active.cmp(&a.active).then(b.last_active.cmp(&a.last_active)));
        mine.first().map(|t| t.id.clone())
    }

    /// 세션 `session`의 화면 받기를 미리보기 `token`이 켠다. 같은 세션의 앞선 미리보기가 나중에 끄더라도 이 화면 받기는 꺼지지 않는다(`screencast_stop`).
    /// 미리보기 번호는 켤 때마다 오른다: 더 새로운 미리보기가 이 세션을 쥐고 있으면 앞선 미리보기(늦게 도착한 켜기)는 그 자리를 빼앗지 않고 false.
    /// 크로미움은 한 세션에 화면 받기를 하나만 켠다(켜져 있으면 "Screencast is already active"로 거절한다): 앞선 미리보기가 켜 둔 것
    /// (아직 끄지 않았거나 주인 없이 남은 것)을 먼저 끄고 켠다. `between`은 그 끄기의 답이 온 뒤, 켜기 전에 부른다(`screencast_restart`와 같다).
    async fn screencast_start(&self, session: &str, token: u64, params: Value, between: impl FnOnce()) -> bool {
        let mut owners = self.screencasts.lock().await;
        if !may_take_screencast(owners.get(session).copied(), token) {
            return false;
        }
        owners.insert(session.to_string(), token);
        let _ = self.ctl.cdp().page(session, "Page.stopScreencast", json!({})).await;
        between();
        let ok = self.ctl.cdp().page(session, "Page.startScreencast", params).await.is_ok();
        if !ok && owners.get(session) == Some(&token) {
            owners.remove(session);
        }
        ok
    }

    /// 미리보기 `token`이 쥔 화면 받기를 새 값(`params`, 화질)으로 다시 시작한다. 쥐고 있지 않으면 false.
    /// `between`은 끄기의 답이 온 뒤, 다시 켜기 전에 부른다(앞 세대의 화면이 모두 와 있다).
    async fn screencast_restart(&self, session: &str, token: u64, params: Value, between: impl FnOnce()) -> bool {
        let mut owners = self.screencasts.lock().await;
        if owners.get(session) != Some(&token) {
            return false;
        }
        let _ = self.ctl.cdp().page(session, "Page.stopScreencast", json!({})).await;
        between();
        let ok = self.ctl.cdp().page(session, "Page.startScreencast", params).await.is_ok();
        if !ok {
            owners.remove(session);
        }
        ok
    }

    /// 미리보기 `token`이 켠 화면 받기를 끈다. 그 뒤 다른 미리보기가 같은 세션에 켰으면 아무것도 하지 않는다: 남이 켠 화면 받기를 끄지 않는다.
    async fn screencast_stop(&self, session: &str, token: u64) {
        let mut owners = self.screencasts.lock().await;
        if owners.get(session) != Some(&token) {
            return;
        }
        owners.remove(session);
        let _ = self.ctl.cdp().page(session, "Page.stopScreencast", json!({})).await;
    }

    /// 작업공간의 화면을 실시간으로 받는다(`Page.startScreencast`). 창을 보이거나 포커스를 옮기지 않는다: 렌더러가 그린 화면을 JPEG로 받을 뿐이다.
    /// 작업공간에서 보이는 탭이 바뀌면(보던 탭이 닫혔으면 다음으로 살아 있는 탭으로) 옮겨 가며 옮겼다고 알리고, 보여 줄 탭이 없으면(닫혔거나 모두 동결) 그렇다고 한 번 알린다(`PreviewFrame`).
    /// 돌려준 `PreviewHandle`을 버리면 멈춘다. 미리보기마다 번호가 있어, 같은 탭을 보던 앞선 미리보기가 늦게 멈춰도 새 미리보기의 화면 받기를 끄지 않는다.
    /// 화면은 초당 30장까지만 받고, 움직이는 동안은 화질을 낮췄다가 멎으면 또렷한 한 장을 받는다(`CastPacer`). `PreviewHandle::set_paused`로 멈춘 동안은 받지 않는다.
    pub fn start_preview(self: &Arc<Self>, ws: &str, max_w: u32, max_h: u32) -> Option<(PreviewHandle, mpsc::UnboundedReceiver<PreviewFrame>)> {
        self.start_preview_with(ws, max_w, max_h, false)
    }

    /// `start_preview`와 같되 `paused`이면 멈춘 채로 시작한다: `PreviewHandle::set_paused(false)`까지 화면 받기를 켜지 않는다.
    /// 그리는 곳이 보이지 않는 동안 화면 받기를 새로 만들 때(크기가 바뀌었다) 쓴다. 만든 뒤에 멈추면 그사이 잠깐 켰다 끈다.
    pub fn start_preview_with(self: &Arc<Self>, ws: &str, max_w: u32, max_h: u32, paused: bool) -> Option<(PreviewHandle, mpsc::UnboundedReceiver<PreviewFrame>)> {
        static NEXT_PREVIEW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let token = NEXT_PREVIEW.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let rt = tokio::runtime::Handle::try_current().ok()?;
        let (frames_tx, frames_rx) = mpsc::unbounded_channel();
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let (paused_tx, mut paused_rx) = tokio::sync::watch::channel(paused);
        let me = Arc::downgrade(self);
        let ws = ws.to_string();
        let mut events = self.ctl.cdp().subscribe();
        rt.spawn(async move {
            let mut current: Option<(String, String)> = None; // (탭, 세션)
            // `current`의 화면 받기를 이 미리보기가 켜 두었는가(멈춘 동안은 탭만 따라가고 켜지 않는다)
            let mut live = false;
            let mut pacer = CastPacer::new();
            // 화면 받기의 세대와 늦춰 보낼 확인
            let mut gate = CastGate::default();
            // 보여 줄 탭이 없다고 이미 알렸는가(처음에는 알린 적이 없다: 탭이 없으면 첫 차례에 알린다)
            let mut told_nothing = false;
            let mut check = tokio::time::interval(Duration::from_millis(700));
            let far = || Instant::now() + Duration::from_secs(3600);
            loop {
                let next_ack = gate.next_ack();
                let settle = if live { pacer.settle_at() } else { None };
                tokio::select! {
                    _ = &mut stop_rx => break,
                    changed = paused_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let Some(agent) = me.upgrade() else { break };
                        let paused = *paused_rx.borrow_and_update();
                        match (&current, paused, live) {
                            (Some((_, s)), true, true) => {
                                agent.screencast_stop(s, token).await;
                                live = false;
                                gate.end();
                            }
                            (Some((_, s)), false, false) => {
                                // 다시 켠다: 크로미움은 시작하며 지금 화면을 한 장 보낸다. 멈추기 전에 와 쌓인 화면은 새 세대가 아니다
                                pacer = CastPacer::new();
                                // 켜지 못하면 다음 차례(`check`)에 다시 켠다
                                live = agent
                                    .screencast_start(s, token, cast_params(max_w, max_h, pacer.quality()), || {
                                        drain_frames(&mut events, s, &mut gate);
                                        gate.begin();
                                    })
                                    .await;
                            }
                            _ => {}
                        }
                    }
                    _ = tokio::time::sleep_until(next_ack.unwrap_or_else(far).into()), if next_ack.is_some() => {
                        let Some(agent) = me.upgrade() else { break };
                        let (Some((_, s)), true) = (&current, live) else {
                            gate.end();
                            continue;
                        };
                        // 화면을 받을 때처럼 이 미리보기가 세션의 화면 받기를 쥐고 있을 때만 확인한다(보내는 동안 잠가 둔다:
                        // 그사이 덮는 화면 같은 더 새로운 미리보기가 가져가 새로 켠 화면 받기에 앞 화면 받기의 확인이 섞이지 않는다)
                        let owners = agent.screencasts.lock().await;
                        let owned = owners.get(s.as_str()) == Some(&token);
                        for n in gate.due_acks(Instant::now(), owned) {
                            let _ = agent.ctl.cdp().page(s, "Page.screencastFrameAck", json!({ "sessionId": n })).await;
                        }
                        drop(owners);
                        if !owned {
                            // 더 새로운 미리보기가 같은 세션을 가져갔다: 그 화면 받기는 이제 이 미리보기의 것이 아니다
                            current = None;
                            live = false;
                        }
                    }
                    _ = tokio::time::sleep_until(settle.unwrap_or_else(far).into()), if settle.is_some() => {
                        let Some(agent) = me.upgrade() else { break };
                        if let (Some((_, s)), Some(q)) = (&current, pacer.on_quiet(Instant::now())) {
                            live = agent
                                .screencast_restart(s, token, cast_params(max_w, max_h, q), || {
                                    drain_frames(&mut events, s, &mut gate);
                                    gate.begin();
                                })
                                .await;
                            if !live {
                                gate.end();
                            }
                        }
                    }
                    _ = check.tick() => {
                        // 이미 꺼진 미리보기는 아무 세션의 화면 받기도 새로 켜지 않는다
                        if !matches!(stop_rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
                            break;
                        }
                        let Some(agent) = me.upgrade() else { break };
                        // 더 새로운 미리보기가 같은 세션을 가져갔다: 그 화면 받기는 이제 이 미리보기의 것이 아니다(끄지도, 화면을 받지도 않는다)
                        if let (Some((_, s)), true) = (&current, live) {
                            if agent.screencasts.lock().await.get(s) != Some(&token) {
                                current = None;
                                live = false;
                                gate.end();
                            }
                        }
                        let paused = *paused_rx.borrow();
                        let want = agent.preview_tab(&ws).and_then(|t| agent.ctl.session_of(&t).ok().map(|s| (t, s)));
                        if want != current {
                            if let (Some((_, old)), true) = (&current, live) {
                                agent.screencast_stop(old, token).await;
                            }
                            current = None;
                            live = false;
                            // 다른 세션의 화면 번호는 따로 센다
                            gate = CastGate::default();
                            if let Some((tab, s)) = &want {
                                // 다른 탭으로 옮긴다: 앞서 보이던 탭(닫혔을 수 있다)의 화면을 지우게 알린다
                                let _ = frames_tx.send(PreviewFrame::notice(Some(tab)));
                                told_nothing = false;
                                pacer = CastPacer::new();
                                // 멈춘 동안은 탭만 따라가고, 다시 켤 때 그 탭의 화면 받기를 켠다
                                if !paused {
                                    let started = agent
                                        .screencast_start(s, token, cast_params(max_w, max_h, pacer.quality()), || {
                                            drain_frames(&mut events, s, &mut gate);
                                            gate.begin();
                                        })
                                        .await;
                                    if !started {
                                        continue;
                                    }
                                    live = true;
                                }
                                current = want.clone();
                            }
                        }
                        // 같은 탭인데 화면 받기가 꺼져 있다(다시 켜거나 화질을 바꾸다 실패했다): 다시 켠다
                        if let (Some((_, s)), false, false) = (&current, live, paused) {
                            pacer = CastPacer::new();
                            live = agent
                                .screencast_start(s, token, cast_params(max_w, max_h, pacer.quality()), || {
                                    drain_frames(&mut events, s, &mut gate);
                                    gate.begin();
                                })
                                .await;
                        }
                        // 살아 있는 탭이 없다(모두 닫혔거나 동결됐다): 빈 상태를 한 번 알리고, 탭이 다시 생기면 그 탭으로 옮긴다
                        if current.is_none() && want.is_none() && !told_nothing {
                            let _ = frames_tx.send(PreviewFrame::notice(None));
                            told_nothing = true;
                        }
                    }
                    ev = events.recv() => {
                        let ev = match ev {
                            Ok(ev) => ev,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(_) => break,
                        };
                        if ev.method != "Page.screencastFrame" {
                            continue;
                        }
                        let Some((tab, session)) = &current else { continue };
                        if ev.session.as_deref() != Some(session.as_str()) {
                            continue;
                        }
                        let Some(n) = ev.params.get("sessionId").and_then(Value::as_i64) else { continue };
                        if !live {
                            gate.saw(n);
                            continue;
                        }
                        // 앞 세대(화질을 바꾸거나 멈추기 전에 켠 화면 받기)의 화면은 그리지도, 속도 계산에 세지도, 확인하지도 않는다
                        if !gate.take(n) {
                            continue;
                        }
                        let Some(agent) = me.upgrade() else { break };
                        // 이 세션의 화면 받기를 더 새로운 미리보기가 가져갔으면 그 화면은 그 미리보기의 것이다
                        if agent.screencasts.lock().await.get(session.as_str()) != Some(&token) {
                            current = None;
                            live = false;
                            gate.end();
                            continue;
                        }
                        // 화면은 바로 그리게 보내고, 확인은 간격을 지켜 보낸다(확인해야 크로미움이 다음 화면을 찍는다)
                        if let Some(data) = ev.params.get("data").and_then(Value::as_str) {
                            use base64::Engine as _;
                            if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(data) {
                                let meta = ev.params.get("metadata").and_then(FrameMeta::from_metadata);
                                let _ = frames_tx.send(PreviewFrame { tab: tab.clone(), jpeg, at: Instant::now(), meta });
                            }
                        }
                        let now = Instant::now();
                        let (ack_at, restart) = pacer.on_frame(now);
                        if let Some(q) = restart {
                            // 움직이기 시작했다: 낮은 화질로 다시 시작한다(앞선 화면 받기의 확인은 필요 없다)
                            live = agent
                                .screencast_restart(session, token, cast_params(max_w, max_h, q), || {
                                    drain_frames(&mut events, session, &mut gate);
                                    gate.begin();
                                })
                                .await;
                            if !live {
                                gate.end();
                            }
                            continue;
                        }
                        if ack_at <= now {
                            let _ = agent.ctl.cdp().page(session, "Page.screencastFrameAck", json!({ "sessionId": n })).await;
                        } else {
                            gate.defer_ack(ack_at, n);
                        }
                    }
                }
            }
            if let (Some(agent), Some((_, s))) = (me.upgrade(), current) {
                agent.screencast_stop(&s, token).await;
            }
        });
        Some((PreviewHandle { _stop: stop_tx, paused: paused_tx }, frames_rx))
    }

    /// 이 요청이 속한 작업공간. 세지 않는 요청이면 None, 작업공간이 없는 요청(`web_read`, 사용자 창)이면 `Some(None)`.
    /// 요청을 처리하기 전에 요청 값만으로 어림한다.
    pub(crate) fn command_scope(&self, method: &str, p: &Value) -> Option<(Option<String>, Option<String>)> {
        if !counts_as_command(method) {
            return None;
        }
        use crate::agent::{DEFAULT_WORKSPACE, s};
        if method == "tabs.open" {
            return Some((crate::agent::open_workspace(p), None));
        }
        if method.starts_with("workspace.") {
            return Some((Some(s(p, "name").unwrap_or(DEFAULT_WORKSPACE).to_string()), None));
        }
        if method == "web.read" {
            return Some((None, None));
        }
        // 탭을 다루는 요청: 탭이 속한 작업공간을 안다
        match self.resolve_tab(p) {
            Ok(tab) => {
                let ws = self.state.lock().unwrap().agent_tabs.get(&tab).cloned().flatten();
                Some((ws, Some(tab)))
            }
            Err(_) => Some((None, None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tv(id: &str, title: &str, active: bool, last_active: u64) -> TabView {
        TabView {
            id: id.into(),
            url: format!("https://{id}.example/"),
            title: title.into(),
            pinned: false,
            active,
            frozen: false,
            loading: false,
            attached: true,
            opener: None,
            window_id: 1,
            last_active,
            live_app: false,
            memory: None,
        }
    }

    fn ws_map(names: &[&str]) -> BTreeMap<String, Workspace> {
        names.iter().map(|n| (n.to_string(), Workspace { window: 1, instance: format!("id-{n}") })).collect()
    }

    #[test]
    fn no_workspaces_means_an_empty_indicator() {
        let (list, running) = build(&BTreeMap::new(), &HashMap::new(), &[tv("u1", "user tab", true, 1)], &HashMap::new());
        assert!(list.is_empty());
        assert_eq!(running, 0);
    }

    #[test]
    fn a_workspace_counts_while_its_ledger_has_a_tab_even_if_the_tab_is_briefly_missing() {
        let ws = ws_map(&["research", "swapping", "empty"]);
        let mut owned = HashMap::new();
        owned.insert("a".to_string(), Some("research".to_string()));
        // "moving"은 탭 표에 잠깐 없다(대상 id가 바뀌는 사이): 작업공간은 목록에 남는다(장부에서 지우는 것은 `prune`이 정말 닫혔을 때만 한다)
        owned.insert("moving".to_string(), Some("swapping".to_string()));
        // "empty"는 장부에 탭이 없다: 세지 않는다. 사용자 탭 u는 어느 작업공간에도 속하지 않는다
        let (list, _) = build(&ws, &owned, &[tv("a", "A", true, 5), tv("u", "user", true, 9)], &HashMap::new());
        let names: Vec<&str> = list.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["research", "swapping"]);
        assert_eq!(list[0].tabs.len(), 1);
        assert!(list[1].tabs.is_empty());
        assert_eq!(list[0].control, Control::Agent);
    }

    #[test]
    fn frame_metadata_is_read_from_the_screencast_event() {
        let m = FrameMeta::from_metadata(&serde_json::json!({ "deviceWidth": 1200.0, "deviceHeight": 800, "offsetTop": 0, "pageScaleFactor": 1.5, "scrollOffsetX": 0 })).unwrap();
        assert_eq!(m, FrameMeta { css_w: 1200.0, css_h: 800.0, offset_top: 0.0, page_scale: 1.5 });
        assert!(FrameMeta::from_metadata(&serde_json::json!({ "offsetTop": 3 })).is_none());
    }

    #[test]
    fn a_workspace_recreated_under_the_same_name_carries_a_new_id() {
        let mut owned = HashMap::new();
        owned.insert("a".to_string(), Some("research".to_string()));
        let tabs = [tv("a", "A", true, 5)];
        let first: BTreeMap<String, Workspace> = [("research".to_string(), Workspace { window: 1, instance: crate::agent::new_instance() })].into();
        let again: BTreeMap<String, Workspace> = [("research".to_string(), Workspace { window: 1, instance: crate::agent::new_instance() })].into();
        let (a, _) = build(&first, &owned, &tabs, &HashMap::new());
        let (b, _) = build(&again, &owned, &tabs, &HashMap::new());
        assert_eq!((a[0].name.as_str(), b[0].name.as_str()), ("research", "research"));
        assert_ne!(a[0].id, b[0].id, "the app owns hidden windows by id: the old window must not pass for the new workspace's");
    }

    #[test]
    fn tabs_are_ordered_visible_first_then_most_recent_and_popups_are_included() {
        let ws = ws_map(&["w"]);
        let mut owned = HashMap::new();
        for id in ["old", "recent", "shown", "popup"] {
            owned.insert(id.to_string(), Some("w".to_string()));
        }
        let tabs = vec![tv("old", "o", false, 1), tv("recent", "r", false, 9), tv("shown", "s", true, 3), tv("popup", "p", false, 5)];
        let (list, _) = build(&ws, &owned, &tabs, &HashMap::new());
        let order: Vec<&str> = list[0].tabs.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(order, ["shown", "recent", "popup", "old"]);
        assert!(list[0].tabs[0].active && !list[0].tabs[1].active);
    }

    #[test]
    fn running_counts_follow_enter_and_drop_even_when_the_future_is_cancelled() {
        let counts = Arc::new(RunCounts::default());
        let a = counts.enter(Some("w".into()));
        let b = counts.enter(Some("w".into()));
        let c = counts.enter(None);
        let (ws, total) = build(&ws_map(&["w"]), &[("t".to_string(), Some("w".to_string()))].into(), &[tv("t", "t", true, 1)], &counts.snapshot());
        assert_eq!((ws[0].running, total), (2, 3));
        // 하나가 먼저 끝나도 다른 하나가 남아 있는 동안 계속 센다
        drop(a);
        assert_eq!(counts.snapshot().get(&Some("w".to_string())), Some(&1));
        drop(b);
        drop(c);
        assert!(counts.snapshot().is_empty(), "after every command ended nothing is running");
    }

    #[test]
    fn a_dropped_guard_decrements_exactly_once_and_never_underflows() {
        let counts = Arc::new(RunCounts::default());
        let g = counts.enter(Some("x".into()));
        drop(g);
        let g2 = counts.enter(Some("x".into()));
        assert_eq!(counts.snapshot().get(&Some("x".to_string())), Some(&1));
        drop(g2);
        assert!(counts.snapshot().is_empty());
    }

    #[test]
    fn a_quiet_activation_lasts_while_held_and_for_the_grace_after_it_and_names_only_its_tab() {
        let g = QuietActivation::begin("quiet-tab-a");
        let g2 = QuietActivation::begin("quiet-tab-a");
        assert!(quiet_targets(0).contains(&"quiet-tab-a".to_string()), "held: the app must not raise the window that holds this tab");
        assert!(!quiet_targets(60_000).contains(&"quiet-tab-b".to_string()), "another tab's window is not held back");
        drop(g);
        assert!(quiet_targets(0).contains(&"quiet-tab-a".to_string()), "still held by the second selection");
        drop(g2);
        assert!(!quiet_targets(0).contains(&"quiet-tab-a".to_string()));
        assert!(quiet_targets(60_000).contains(&"quiet-tab-a".to_string()), "just ended: still inside the grace");
    }

    #[test]
    fn a_late_start_of_an_older_preview_never_takes_a_newer_preview_s_screencast() {
        assert!(may_take_screencast(None, 3));
        assert!(may_take_screencast(Some(3), 3), "the owner may restart its own screencast");
        assert!(may_take_screencast(Some(2), 3), "a newer preview takes over");
        assert!(!may_take_screencast(Some(4), 3), "X switched away from this tab after Y took it: X must not overwrite Y's ownership");
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_lone_change_is_acked_at_once_and_needs_no_settle_frame() {
        let t0 = Instant::now();
        let mut p = CastPacer::new();
        assert_eq!(p.on_frame(t0), (t0, None));
        assert_eq!(p.settle_at(), None, "nothing was held back: no extra frame");
        // the next change a second later is again acked at once
        assert_eq!(p.on_frame(t0 + ms(1000)), (t0 + ms(1000), None));
        assert_eq!(p.on_quiet(t0 + ms(5000)), None);
        assert_eq!(p.quality(), CastQuality::Still);
    }

    #[test]
    fn a_page_that_keeps_changing_is_paced_to_30_fps_at_motion_quality() {
        let t0 = Instant::now();
        let mut p = CastPacer::new();
        assert_eq!(p.on_frame(t0).0, t0);
        // a second frame 16 ms later (60 Hz) waits for its ack until the gap is over
        assert_eq!(p.on_frame(t0 + ms(16)), (t0 + PREVIEW_FRAME_GAP, None));
        // quick frames keep the sharp quality until the motion has lasted `PREVIEW_MOTION_SUSTAIN`, then restart at the lower quality
        let mut t = t0 + ms(32);
        let started = loop {
            if p.on_frame(t).1 == Some(CastQuality::Motion) {
                break t;
            }
            assert!(t < t0 + PREVIEW_MOTION_SUSTAIN, "still sharp while the motion is short");
            t += ms(16);
        };
        assert!(started >= t0 + PREVIEW_MOTION_SUSTAIN && started < t0 + PREVIEW_MOTION_SUSTAIN + ms(16), "motion after {:?}", started - t0);
        assert_eq!(p.quality(), CastQuality::Motion);
        // after the restart the first ack goes at once, then one per gap however fast frames come
        let mut t = started + ms(8);
        let mut acks = Vec::new();
        for _ in 0..30 {
            let (at, restart) = p.on_frame(t);
            assert_eq!(restart, None, "no restart while in motion");
            acks.push(at);
            t += ms(16);
        }
        assert_eq!(acks[0], started + ms(8));
        for w in acks.windows(2) {
            assert_eq!(w[1] - w[0], PREVIEW_FRAME_GAP, "at most one frame per gap");
        }
        assert_eq!(p.quality(), CastQuality::Motion);
        assert!(CastQuality::Motion.jpeg() < CastQuality::Still.jpeg());
    }

    #[test]
    fn when_motion_stops_a_sharp_frame_of_the_settled_page_is_asked_for() {
        let t0 = Instant::now();
        let mut p = CastPacer::new();
        // one second of 60 Hz changes
        for i in 0..63 {
            p.on_frame(t0 + ms(16 * i));
        }
        assert_eq!(p.quality(), CastQuality::Motion);
        let last = t0 + ms(16 * 62);
        assert_eq!(p.settle_at(), Some(last + PREVIEW_SETTLE));
        assert_eq!(p.on_quiet(last + ms(100)), None, "not quiet long enough yet");
        assert_eq!(p.on_quiet(last + PREVIEW_SETTLE), Some(CastQuality::Still));
        assert_eq!(p.quality(), CastQuality::Still);
        assert_eq!(p.settle_at(), None, "one settle frame, then nothing until the page changes again");
        // the fresh frame chromium sends on restart is acked at once and does not count as motion
        let fresh = last + PREVIEW_SETTLE + ms(20);
        assert_eq!(p.on_frame(fresh), (fresh, None));
    }

    #[test]
    fn a_held_back_ack_without_motion_still_ends_with_a_fresh_frame() {
        // two quick changes, then nothing: the change between them may have been dropped by chromium while the ack waited
        let t0 = Instant::now();
        let mut p = CastPacer::new();
        p.on_frame(t0);
        let (at, restart) = p.on_frame(t0 + ms(10));
        assert!(at > t0 + ms(10) && restart.is_none());
        assert_eq!(p.quality(), CastQuality::Still);
        assert_eq!(p.on_quiet(t0 + ms(10) + PREVIEW_SETTLE), Some(CastQuality::Still), "restart to get the last picture");
    }

    /// Feeds `frames` (sorted arrival times) to `p` the way the stream loop does: a due settle check runs before the next frame,
    /// and after the last frame every settle check runs until none is left. Returns (motion restarts, settle restarts, time of the last settle restart).
    fn drive(p: &mut CastPacer, frames: &[Instant]) -> (u32, u32, Option<Instant>) {
        let (mut motion, mut settles, mut last) = (0, 0, None);
        let mut settle_due = |p: &mut CastPacer, before: Option<Instant>| {
            while let Some(t) = p.settle_at().filter(|t| before.is_none_or(|b| *t < b)) {
                if p.on_quiet(t).is_some() {
                    settles += 1;
                    last = Some(t);
                }
            }
        };
        for &f in frames {
            settle_due(p, Some(f));
            if p.on_frame(f).1 == Some(CastQuality::Motion) {
                motion += 1;
            }
        }
        settle_due(p, None);
        (motion, settles, last)
    }

    #[test]
    fn a_page_animating_briefly_once_a_second_does_not_restart_on_every_update() {
        // a 1 Hz dashboard whose every update animates for 300 ms at 60 Hz, for 10 seconds
        let t0 = Instant::now();
        let frames: Vec<Instant> = (0..10u64).flat_map(|s| (0..19u64).map(move |i| t0 + ms(1000 * s + 16 * i))).collect();
        let mut p = CastPacer::new();
        let (motion, settles, last) = drive(&mut p, &frames);
        assert_eq!(motion, 0, "a 300 ms burst is not sustained motion: no low-quality restart");
        assert!(settles <= 6, "{settles} settle restarts in 10 s: at most one per {PREVIEW_SETTLE_MIN_GAP:?}");
        let end = *frames.last().unwrap();
        assert!(last.is_some_and(|l| l >= end + PREVIEW_SETTLE), "the last burst still ends with a fresh frame of the settled page");
        assert_eq!(p.quality(), CastQuality::Still);
    }

    #[test]
    fn a_settle_restart_soon_after_another_waits_for_the_gap_instead_of_being_skipped() {
        let t0 = Instant::now();
        let mut p = CastPacer::new();
        // a held-back ack, then quiet: the first settle restart goes as soon as the page is quiet
        p.on_frame(t0);
        p.on_frame(t0 + ms(10));
        let first = t0 + ms(10) + PREVIEW_SETTLE;
        assert_eq!(p.on_quiet(first), Some(CastQuality::Still));
        // another short burst half a second later: its settle frame waits until the gap after the first is over
        let b = first + ms(500);
        p.on_frame(b);
        p.on_frame(b + ms(10));
        assert_eq!(p.settle_at(), Some(first + PREVIEW_SETTLE_MIN_GAP));
        assert_eq!(p.on_quiet(b + ms(10) + PREVIEW_SETTLE), None, "too soon after the last settle restart");
        assert_eq!(p.on_quiet(first + PREVIEW_SETTLE_MIN_GAP), Some(CastQuality::Still), "but it still comes");
    }

    #[test]
    fn a_held_back_ack_is_not_sent_once_another_preview_owns_the_screencast() {
        // the hover preview held back an ack; then the overlay (a newer preview) took the tab's screencast
        let t0 = Instant::now();
        let mut g = CastGate::default();
        assert!(g.take(7));
        g.defer_ack(t0 + ms(33), 7);
        assert_eq!(g.next_ack(), Some(t0 + ms(33)));
        assert_eq!(g.due_acks(t0 + ms(40), false), Vec::<i64>::new(), "not the owner: no ack");
        assert_eq!(g.next_ack(), None, "the held-back acks are dropped, not kept for later");
        assert_eq!(g.due_acks(t0 + ms(80), true), Vec::<i64>::new());
    }

    #[test]
    fn held_back_acks_of_an_earlier_cast_are_dropped_on_stop_or_restart() {
        let t0 = Instant::now();
        let mut g = CastGate::default();
        assert!(g.take(3));
        g.defer_ack(t0 + ms(33), 3);
        g.defer_ack(t0 + ms(66), 3);
        assert_eq!(g.due_acks(t0 + ms(40), true), vec![3], "only what is due");
        g.begin();
        assert_eq!(g.next_ack(), None);
        assert!(g.take(4));
        g.defer_ack(t0 + ms(70), 4);
        g.end();
        assert_eq!(g.due_acks(t0 + ms(100), true), Vec::<i64>::new(), "paused: nothing of the stopped cast is acked");
    }

    #[test]
    fn frames_of_a_cast_before_a_restart_or_pause_are_not_taken_after_it() {
        let mut g = CastGate::default();
        // the first cast on a session: no earlier number known, any frame is this cast's
        assert!(g.take(5));
        // restart (quality change): frames still queued from cast 5 are seen while draining, then the new cast begins
        g.saw(5);
        g.begin();
        assert!(!g.take(5), "an old-quality frame of cast 5 arriving after the restart is dropped");
        assert!(g.take(6), "the new cast's frames are taken");
        assert!(!g.take(5), "numbers never go back within a cast");
        // pause: frames arriving while paused are only seen; on resume none of them is taken
        g.end();
        g.saw(6);
        g.begin();
        assert!(!g.take(6), "a frame from before the pause is not painted after resuming");
        assert!(g.take(7));
    }

    #[test]
    fn slow_changes_never_enter_motion() {
        let t0 = Instant::now();
        let mut p = CastPacer::new();
        for i in 0..20 {
            let t = t0 + ms(200 * i);
            assert_eq!(p.on_frame(t), (t, None), "5 changes a second are each acked at once");
        }
        assert_eq!(p.quality(), CastQuality::Still);
        assert_eq!(p.settle_at(), None);
    }

    #[test]
    fn only_real_commands_are_counted_not_listings() {
        for m in ["tabs.open", "tabs.activate", "tabs.close", "tabs.hold", "tabs.release", "workspace.create", "workspace.close", "web.read", "page.click", "page.wait", "page.screenshot"] {
            assert!(counts_as_command(m), "{m}");
        }
        for m in ["status", "tabs.list", "workspace.list", "agent.activity", "workspace.wait_control", "agent.clients"] {
            assert!(!counts_as_command(m), "{m}");
        }
    }

    #[test]
    fn the_revision_moves_only_when_the_content_changes() {
        let a = UiSnapshot { revision: 3, ..Default::default() };
        let b = UiSnapshot { revision: 9, ..Default::default() };
        let c = UiSnapshot { revision: 9, running_total: 1, ..Default::default() };
        let d = UiSnapshot { revision: 9, ended: vec!["ws-1".into()], ..Default::default() };
        assert!(a.same_content(&b));
        assert!(!a.same_content(&c));
        assert!(!a.same_content(&d), "a workspace that ended is news for the app");
    }
}
