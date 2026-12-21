//! 탭 컨트롤러: 탭 추적, 동결·되살림, 보관, 직전 탭 전환, 에이전트용 읽기·캡처 API.
//! 전부 브라우저 수준 CDP(Target 도메인 + flatten 세션)로 한다.
use crate::archive::{Archive, Entry};
use crate::cdp::Cdp;
use crate::error::{Result, other};
use crate::footprint::FootprintSource;
use crate::frozen_url;
use crate::liveapp::LiveApps;
use crate::page_server::PageServer;
use crate::policy::{self, Skip};
use crate::settings::Settings;
use crate::site::{FrozenSite, SiteEvent};
use crate::store::{AiLink, Store};
use crate::tabs::TabTable;
use crate::transport::Link;
use crate::util::now_ms;
use base64::Engine;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::mpsc::unbounded_channel;
use tokio::task::JoinHandle;

/// 동결된 탭의 런타임 상태.
pub(crate) struct FrozenRt {
    /// 저장소의 복사본 id. 자리표시 탭(`lazy`)이면 복사본 없이 주소에 실린 id다.
    pub copy: String,
    /// 저장 위치로 스크롤해 실제로 닿은 자리와 그때의 뷰포트. 사용자가 옮겼는지 가르는 기준.
    pub home: Option<Home>,
    /// 복사본 없이 제목·주소만 보여 주는 자리표시 화면(세션 복원 때 만든다). 탭을 열어 보는 순간 되살린다.
    pub lazy: bool,
    /// 자리표시 탭이 되살릴 원래 주소.
    pub orig: Option<String>,
    /// 복사본 없이 동결한 탭(no-store 문서)이 되살릴 때 돌려 놓을 위치와 상태. 메모리에만 둔다.
    pub mem: Option<MemState>,
    /// 사용자가 복사본을 저장 위치에서 옮겨 읽다 렌더러가 버려진 탭(`discard`)의 읽던 위치. 새 화면은 위에서부터 그려지므로 저장 위치 대신 이 자리로 돌아가고,
    /// 사용자가 더 옮기지 않은 채 되살리면 이 자리에서 이어 간다. 세션 복원이 지난 실행의 읽던 위치로 연 복사본도 이것을 쓴다.
    pub resume: Option<(i64, i64)>,
    /// 보이는 동안 본, 사용자가 복사본을 저장 위치(`home`)에서 옮겨 읽던 자리(`Inner::reading_tick`). 저장 위치로 돌아왔으면 None.
    /// 세션은 이 자리를 저장한다: 복사본을 읽다 앱을 끝내면 다음 실행이 동결 때의 자리가 아니라 읽던 자리로 연다.
    pub seen: Option<(i64, i64)>,
}

/// 디스크에 남기지 않는 동결 탭의 되살림 정보.
#[derive(Clone, Default)]
pub(crate) struct MemState {
    pub x: i64,
    pub y: i64,
    pub fid: crate::store::Fidelity,
}

#[derive(Clone, Copy)]
pub(crate) struct Home {
    pub x: i64,
    pub y: i64,
    pub vw: i64,
    pub vh: i64,
}

/// 되살린 뒤 맞춰 줄 스크롤과 페이지 상태.
#[derive(Default)]
pub(crate) struct Restore {
    pub x: i64,
    pub y: i64,
    /// 안쪽 스크롤 요소와 멈춘 동영상 위치(`history.state`는 `script`가 문서 첫 스크립트 전에 돌려 놓는다).
    pub fid: crate::store::Fidelity,
    /// `history.state`를 돌려 놓는 새 문서 스크립트의 id. 복원이 끝나면 지운다.
    pub script: Option<String>,
    /// 덮개 없이 되살렸는데(덮개를 껐다, 복사본을 찍지 못했다) 복사본의 안쪽 칸 위에서 굴린 휠이 있다: (그 칸, 민 거리 dx, dy).
    /// 되살린 페이지에서 그 칸을 동결 때의 자리 + 휠로 맞춘다(`revive::restore_scroll`). 덮개가 있으면 덮개가 맡는다(`cover::finish_cover`).
    pub wheel: Option<(crate::store::Pane, f64, f64)>,
    /// 사용자가 찾기(Cmd+F)를 열었거나 찾기 결과가 페이지를 옮겼다(`Controller::note_find`): 찾기는 신뢰된 입력 이벤트를 보내지 않으므로 위치 맞추기가 따로 알아야 한다.
    pub user_found: bool,
    /// 시작 때 세션 복원이 맡긴 자리면 그 자리를 저장한 페이지의 주소. 이 탭의 첫 진짜 커밋이 맡긴 것을 쓴다: 그 문서가 이 페이지의 사이트면 맞추고
    /// 아니면 맞추지 않고 버린다(`Inner::claim_restore`). 되살림(`revive`)이 맡긴 자리는 None이다.
    pub page: Option<String>,
}

/// 양식 전송(POST) 결과를 살아 있는 채로 떠 둔 복사본(`freeze::post`).
pub(crate) struct PostCopy {
    pub copy: String,
    /// 이 복사본을 뜬 문서의 로더 id.
    pub loader: String,
    /// 보이는 탭의 뷰포트 그림 하나짜리 복사본인가(숨겨지면 전체로 다시 뜬다).
    pub light: bool,
    pub taken: u64,
    pub x: i64,
    pub y: i64,
}

/// 활성 탭의 마지막 화면(동결 때 맨 위에 덮는 오버레이).
pub(crate) struct LiveShot {
    pub url: String,
    pub x: i64,
    pub y: i64,
    pub vw: i64,
    pub w: u32,
    pub h: u32,
    pub jpeg: Vec<u8>,
    pub taken: u64,
    /// 찍을 때의 주 프레임 문서(로더 id). 같은 주소로 새로 불러오면 바뀐다: 그 뒤의 문서에는 이 그림을 쓰지 않는다.
    pub loader: String,
    /// 찍을 때 뷰포트 가장자리에 걸친 것의 배치(`freeze::EDGES`). 동결 때와 다르면 이 그림이 그 뒤에 찍은 타일과 가장자리에서 어긋나므로 쓰지 않는다.
    pub edges: Value,
}

/// 새 탭이 보관 항목의 복사본을 쥐었다: `Controller::archive_take`가 건 붙들기 하나를 푼다(가장 먼저 끝날 것부터).
pub(crate) fn release_handoff(st: &mut State, copy: &str) {
    if let Some(holds) = st.copy_holds.get_mut(copy) {
        if !holds.is_empty() {
            holds.remove(0);
        }
        if holds.is_empty() {
            st.copy_holds.remove(copy);
        }
    }
}

/// 자동 보관이 세고 고르는 탭인가: 세션에 적히는 사용자 탭만이다(`session::persists`). 시크릿 탭·에이전트 작업공간의 탭·개발자 도구는
/// 사용자의 탭 수에 들지 않고, 보관 목록(동기화된다)에 들어가서도 안 된다.
fn archive_counts(st: &State, t: &crate::tabs::Tab) -> bool {
    crate::session::persists(st, t) && !t.devtools
}

/// 에이전트가 쓰는 탭의 방문 표시가 이어지는 시간(ms)과, 같은 탭의 표시를 다시 알리는 간격(ms).
const AGENT_MARK_MS: u64 = 60_000;
const AGENT_MARK_RENEW_MS: u64 = 15_000;

/// 에이전트가 쓴 탭 하나의 사용 기록(`Controller::mark_busy`). 쉬는 시간은 여기 박지 않고 볼 때마다 지금 설정(`State::busy_idle_ms`)으로 센다:
/// 사용자가 쉬는 시간을 바꾸면 이미 쓴 탭에도 바로 새 값이 적용된다(늘리면 더 오래, 줄이면 더 짧게).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Lease {
    /// 마지막으로 쓴 시각(ms). 쉬는 시간은 여기서부터 센다.
    pub used: u64,
    /// 쉬는 시간과 상관없이 이 시각(ms)까지는 동결하지 않는다(붙들기, 진행 중인 호출).
    pub floor: u64,
}

impl Lease {
    /// `now`에 다시 썼다: 쉬는 시간은 `now`부터 센다. 기한은 지금부터 `ms` 뒤와 앞선 기록(`prev`)의 기한 중 늦은 쪽이다:
    /// 뒤에 온 짧은 하한(진행 중인 호출의 갱신, 조종권을 기다리는 동안의 10초)이 붙들기를 줄이지 못한다. 기한을 바꾸려면 `prev` 없이 부른다.
    pub(crate) fn renewed(prev: Option<Lease>, now: u64, ms: u64) -> Lease {
        let floor = now.saturating_add(ms);
        Lease { used: now, floor: prev.map_or(floor, |p| p.floor.max(floor)) }
    }
}

impl State {
    /// 떨어졌거나 닫힌 것의 표시를 거둔다: 지금 있는 iframe 세션·탭의 것만 남긴다. (iframe이 붙을 때와 탭이 닫힐 때 부른다)
    pub(crate) fn prune_child_marks(&mut self) {
        let State { child_hooks_late, child_sessions, frame_no_store, tabs, .. } = self;
        child_hooks_late.retain(|sess| child_sessions.contains_key(sess));
        frame_no_store.retain(|(tab, _), _| tabs.get(tab).is_some());
    }

    /// 에이전트가 이 탭을 쓰는 중인가: 마지막으로 쓴 지 쉬는 시간이 지나지 않았거나, 붙든 시각 전이다.
    pub(crate) fn busy_at(&self, id: &str, now: u64) -> bool {
        self.busy.get(id).is_some_and(|l| l.floor.max(l.used.saturating_add(self.busy_idle_ms)) > now)
    }

    /// 에이전트가 이 탭을 붙들었거나(`hold`) 이 탭에서 호출이 진행 중인가: 쉬는 시간과 상관없이 지키는 기한(`Lease::floor`) 전이다.
    pub(crate) fn held_at(&self, id: &str, now: u64) -> bool {
        self.flying.get(id).is_some_and(|n| n.load(std::sync::atomic::Ordering::SeqCst) > 0) || self.busy.get(id).is_some_and(|l| l.floor > now)
    }

    /// 쉬는 시간 `ms`를 번호 `ticket`(`Controller::busy_idle_ticket`)으로 알린다. 이미 더 늦은 번호로 알린 값이 있으면 버린다(돌려준 값이 거짓).
    pub(crate) fn apply_busy_idle(&mut self, ms: u64, ticket: u64) -> bool {
        if ticket <= self.busy_idle_applied {
            return false;
        }
        self.busy_idle_applied = ticket;
        self.busy_idle_ms = ms;
        true
    }
}

/// 양식 전송(POST) 결과를 GET으로 되살리는 이동 하나를 알아보는 표지. 되살림이 시작될 때 만들고, 주 프레임 문서 요청(`doc::note_network`)이 채운다.
#[derive(Default, Clone)]
pub(crate) struct NavWatch {
    /// 이 표지를 만든 되살림(다음 되살림이 표지를 갈아 끼우면 앞 감시자는 그만둔다).
    pub serial: String,
    /// 되살리는 주소: 이 주소를 GET으로 처음 요청한 문서가 되살림의 문서다.
    pub orig: String,
    /// 되살림이 시작될 때 탭이 보던 문서(복사본)의 로더 id.
    pub from_loader: Option<String>,
    /// 되살림의 문서 요청이 가진 로더 id(리다이렉트는 같은 로더 id를 가진다).
    pub loader: Option<String>,
    /// 다른 문서 요청이 시작됐다(사용자가 다른 곳으로 갔다): 이 되살림을 더 지켜보지 않는다.
    pub other: bool,
}

#[derive(Default)]
pub(crate) struct State {
    pub tabs: TabTable,
    pub tab_of_session: HashMap<String, String>,
    pub session_of_tab: HashMap<String, String>,
    /// 다른 프로세스에 있는 iframe 세션 → 소속 탭.
    pub child_sessions: HashMap<String, String>,
    /// 다른 프로세스에 있는 iframe 세션 → 그 iframe의 프레임 id(대상 id와 같다).
    pub child_frames: HashMap<String, String>,
    /// 탭(또는 그 iframe)의 전용 워커 세션 → 소속 탭. 워커가 하는 네트워크 일(새 소식을 묻는 요청, WebSocket 메시지, 업로드)을 그 탭의 것으로 센다(`transfers`).
    pub worker_sessions: HashMap<String, String>,
    /// 컨트롤러가 브라우저 캐시를 읽으려고 `fetch`를 돌리는 탭 → 표지의 끝 시각(ms, `transfers::OwnFetch`). 그 요청은 숨겨진 채 일한 흔적이 아니다.
    pub own_fetch: HashMap<String, u64>,
    /// 에이전트가 쓴 탭 → 사용 기록(`busy_at`으로 지금 쓰는 중인지 본다).
    pub busy: HashMap<String, Lease>,
    /// 에이전트가 마지막으로 쓴 탭을 동결하지 않는 시간(ms, 에이전트 설정의 `busy_secs`, `Controller::set_busy_idle_ms`). 에이전트가 없으면 0.
    pub busy_idle_ms: u64,
    /// 쉬는 시간을 알리려고 마지막으로 내준 번호(`Controller::busy_idle_ticket`).
    pub busy_idle_issued: u64,
    /// 지금 `busy_idle_ms`를 알린 번호. 이보다 이른 번호로 온 값은 그 사이 저장된 새 설정보다 먼저 읽은 낡은 값이다.
    pub busy_idle_applied: u64,
    /// 에이전트의 상한(`Controller::freeze_auto`)을 맞추려고 동결하는 중인 탭. 이 동결은 쉬는 시간 안에 썼다는 것만으로는 비키지 않는다(`Inner::agent_using`).
    /// 값은 상한이 그 탭을 고른 때의 `lease_gen`: 그 뒤 에이전트가 탭을 다시 썼으면 그만둔다.
    pub cap_freezes: HashMap<String, u64>,
    /// 탭마다 지금 진행 중인 에이전트 호출 수(`Controller::in_flight`).
    pub flying: HashMap<String, Arc<AtomicU32>>,
    /// 탭마다 에이전트가 쓰겠다고 알린(`mark_busy`) 횟수. 진행 중인 동결은 시작할 때의 값과 달라지면 그만둔다(이미 지나간 짧은 사용도 놓치지 않는다).
    pub lease_gen: HashMap<String, u64>,
    /// 격리 세계 도구(`TRACKER` 등)가 확인되기 전에 출발한 탭 → 도구를 다 심은 시점의 문서(로더 id, 심는 중이면 없음). 이 탭은 그 문서를 떠나는 다음 주 프레임 이동
    /// (새 문서는 `addScriptToEvaluateOnNewDocument`로 처음부터 도구가 돈다)까지 동결하지 않는다.
    pub hooks_late: HashMap<String, Option<String>>,
    /// 도구가 확인되기 전에 출발한(심는 일이 `RESUME_BOUND`를 넘겼거나 실패했다) 다른 프로세스 iframe 세션. 출발한 뒤 사용자가 iframe을 만졌어도 도구가 못 본 입력이 있을 수 있어
    /// 그 iframe은 보수적으로 확인한다(`js::GUARD`의 `late`). 도구가 다 깔린 뒤 만진 적이 없다고 확인되면(`js::FROM_START`) 풀고, 아니면 세션이 떨어질 때까지 둔다.
    /// iframe 세션은 `Page` 이벤트를 켜지 않아 문서 이동을 볼 수 없다: 이동으로는 풀리지 않는다(보수적으로 틀린다).
    pub child_hooks_late: HashSet<String>,
    /// (탭, 프레임 id) → 그 프레임의 문서가 `Cache-Control: no-store` 응답이었는가(`doc::note_network`가 `Document` 응답마다 적는다). 탭 최상위 문서만 보면
    /// 캐시되는 페이지 안의 no-store iframe 쓰기를 쥐고, no-store 페이지 안의 캐시되는 편집기 iframe의 저장 근거를 버린다(`writes`).
    pub frame_no_store: HashMap<(String, String), bool>,
    pub frozen: HashMap<String, FrozenRt>,
    pub shots: HashMap<String, LiveShot>,
    /// 오버레이 찍을 시점 판단용: 지난 주기의 (주소, x, y, 너비).
    pub probes: HashMap<String, (String, i64, i64, i64)>,
    pub restore: HashMap<String, Restore>,
    /// 복사본을 보는 탭이 한 입력과 되살림 덮개의 상태(`cover`).
    pub cover: HashMap<String, crate::cover::Cover>,
    /// 복사본(또는 그 위의 덮개)에서 누른 링크를 되살린 페이지에서 대신 누르는 탭 → 아직 누르지 않은 눌림들(누른 차례)과 그동안 그 탭의 이동(`copy_link`).
    /// 항목이 있는 동안 그 탭의 눌림을 하나씩 차례로 누르는 일이 돌고 있다. 탭이 닫히면 항목을 지워 그 일을 멈춘다.
    pub link_go: HashMap<String, crate::copy_link::Queue>,
    /// 탭 → 우리가 이 탭을 링크 주소로 보낸 때(`copy_link::link_ours`). 줄이 비어 `link_go` 항목이 사라진 뒤에도 그 이동이 들어서기 전에는 저절로 되살리지 않게 한다.
    pub link_sent: HashMap<String, std::time::Instant>,
    pub restoring: HashSet<String>,
    pub reviving: HashSet<String>,
    /// 되살리려고 기록 항목을 원래 주소로 바꾸는 중인 탭: 이 탭이 동결 화면을 떠나면 그 주소는 더 기록에 없으므로 복사본을 최근 복사본으로 남기지 않고 지운다.
    pub reviving_to: HashSet<String>,
    pub skip: HashMap<String, Skip>,
    pub retry_after: HashMap<String, u64>,
    /// 이탈 확인(beforeunload) 창이 떠 있는 탭 세션. 종료 중에 이 창이 취소되면 종료가 취소된 것이다.
    pub unload_dialogs: HashSet<String>,
    /// 앱이 기본 창을 막고 쥐고 있던 이탈 확인에 "머물기"로 직접 답한 탭 세션(`forget_suppressed_unload`): 그 답이 만드는 닫힘(`result: false`)보다
    /// 앞서 올 `Page.javascriptDialogOpening`이 아직 오지 않았을 때, 그 열림을 한 번 무시해 종료 확인 목록에 넣지 않는다.
    pub ignore_next_unload_open: HashSet<String>,
    /// `Page.enable`이 끝난 탭 세션(`setup_session`). `Tab::attached`가 참이 되기 전에도 대화 상자 이벤트가 올 수 있으므로, `forget_suppressed_unload`는 이 집합으로 판단한다.
    pub page_enabled: HashSet<String>,
    /// 자바스크립트 대화 상자(종류 무관)가 떠 있는 세션. 이 탭은 페이지가 멈춰 있어 동결하지 않는다.
    pub dialogs: HashSet<String>,
    /// 기록을 지우고 닫는 중인 탭의 세션(`quiet_close`): 이 탭이 띄우는 이탈 확인 창에는 "떠나기"로 답한다.
    pub quiet_closing: HashSet<String>,
    /// 세션을 붙이는 중이거나 붙인 탭(같은 탭에 두 번 붙이지 않는다).
    pub attaching: HashSet<String>,
    /// 붙이지 못한 탭 → (실패한 횟수, 다시 붙여 보는 시각 ms). 붙지 않은 탭은 동결 대상에서 조용히 빠지므로(창 번호도 0으로 남는다) 주기마다 다시 붙여 본다(`Inner::retry_attach`).
    pub attach_retry: HashMap<String, (u32, u64)>,
    /// 방금 닫힌 대상 id → 닫힘을 처리한 시각 ms. 대상 맞추기(`reconcile_targets`)가 목록을 읽은 뒤 닫힘 이벤트가 먼저 처리된 대상을 되살려 올리지 않게 한다.
    pub recently_gone: HashMap<String, u64>,
    /// 세션 복원이 동결 화면(복사본·자리표시)으로 연 탭이 돌아갈 스크롤 위치: (탭 id, 그 화면의 복사본·자리표시 id) → 위치.
    /// 그 화면의 동결 상태가 생길 때(`on_target_info`) 가져간다: 복사본이면 읽던 위치(`FrozenRt::resume`), 자리표시면 되살릴 위치(`FrozenRt::mem`).
    /// 화면 id까지 맞추는 것은 기록을 쌓는 탭이 앞 항목의 자리표시 화면을 먼저 지나가기 때문이다.
    pub reading_at: HashMap<(String, String), (i64, i64)>,
    /// 대상 맞추기가 올린 탭. 붙이다 "그런 대상이 없다"로 실패하면 닫힌 페이지를 올린 것이므로 표에서 뺀다(`Inner::attach`).
    pub reconciled: HashSet<String>,
    /// 탭 → 최근 주 프레임 문서들(로더 id, 네트워크에서 본 것). `doc` 참고.
    pub docs: HashMap<String, Vec<(String, crate::doc::DocInfo)>>,
    /// 탭 → 지금 주 프레임 문서의 로더 id(`Page.frameNavigated`로 안다).
    pub cur_loader: HashMap<String, String>,
    /// 탭 → 지금 주 프레임 문서의 주소(`Page.frameNavigated`로 안다. 그 전에 붙었으면 붙을 때 프레임 트리로 안다). 맡긴 위치 맞추기가 맞출 문서인지 본다(`Inner::claim_restore`).
    pub cur_url: HashMap<String, String>,
    /// 시크릿(기본 프로필이 아닌 브라우저 문맥) 탭이거나 문맥을 아직 모르는 탭: 동결·세션 저장에서 뺀다.
    pub private: HashSet<String>,
    /// 탭의 브라우저 문맥 종류(`doc::CtxKind`). `Unknown`은 `private`에 들어 있지만 계속 다시 알아본다(`retry_unknown_contexts`).
    pub ctx_kind: HashMap<String, crate::doc::CtxKind>,
    /// 탭 → 대상 정보가 알려 준 브라우저 문맥 id(알아보기를 다시 하려고 둔다).
    pub tab_ctx: HashMap<String, Option<String>>,
    /// 문맥을 모르는 탭을 마지막으로 다시 알아본 시각.
    pub ctx_retried: u64,
    /// 탭별 뒤로/앞으로 가기 기록(세션 저장용)과 다시 읽을 탭.
    pub history: HashMap<String, (Vec<crate::session::SavedNav>, usize)>,
    pub history_dirty: HashSet<String>,
    /// Target → exact temporary history page, its index and the intended tab.
    pub interrupted_history: HashMap<String, (String, usize, crate::session::SavedTab)>,
    /// 복원으로 기록을 쌓아 올린 탭: 이 탭이 뒤로 가기로 자리표시 화면에 닿으면 곧바로 진짜 페이지로 되살린다.
    pub history_built: HashSet<String>,
    /// 지금 기록을 쌓아 올리는 중인 탭(`Inner::build_history`): 쌓는 동안 지나가는 자리표시 화면은 보이는 탭이어도 되살리지 않는다(되살리면 그 항목이 진짜 주소로 바뀐다).
    pub history_rebuilding: HashSet<String>,
    /// 탭이 선 기록 항목이 그 항목의 문서를 보이는지 보는 중인 탭(`Inner::load_in_place_entry`) → 보는 동안 또 봐 달라는 요청이 왔다.
    pub in_place_check: HashMap<String, bool>,
    /// 탭 → 시작했지만 아직 커밋되지 않은 뒤로/앞으로 가기(`Page.frameStartedNavigating`의 history 이동)를 시작한 때.
    /// 이 이동이 끝나기 전에는 문서 안에서 만든 항목의 문서를 불러오지 않는다(불러오면 그 이동이 버려진다).
    pub history_traversal: HashMap<String, std::time::Instant>,
    /// 창 번호 → 마지막으로 읽은 위치·크기·상태.
    pub win_bounds: HashMap<i64, crate::session::SavedBounds>,
    /// 확장 다리가 알려 준 탭 그룹(확장 쪽 그룹 번호 → 정보), 탭 → 그룹 번호, 그룹 번호 → 창 안 차례, 확장 세션.
    pub groups: HashMap<i64, crate::bridge::BridgeGroup>,
    pub tab_group: HashMap<String, i64>,
    pub group_slot: HashMap<i64, usize>,
    pub bridge_sess: Option<String>,
    /// 확장 다리가 붙은 DevTools 세션 전부(쓰는 `bridge_sess`와, 겹쳐 붙었다 적히지 못한 것까지). 끝날 때 모두 뗀다(`Inner::detach_bridge`).
    pub bridge_owned: HashSet<String>,
    /// 확장에서 한 번이라도 상태를 받았다.
    pub bridge_seen: bool,
    /// 기본 프로필의 브라우저 문맥 id, DevTools가 만든 문맥 id들.
    pub default_ctx: Option<String>,
    pub cdp_ctxs: HashSet<String>,
    /// 세션 파일에 넣지 않는 탭(에이전트 작업공간의 탭). 이 탭이 연 탭도 빠진다(`session::kept_out`).
    pub no_session: HashSet<String>,
    /// 작업공간 탭이었다가 사용자가 자기 창으로 옮겨 사용자 탭이 된 탭(`Controller::return_to_session`). 연 탭을 따라 올라가는 `kept_out`도 여기서 멈춘다.
    pub user_taken: HashSet<String>,
    /// 사용자가 조종권을 쥔 작업공간의 탭(에이전트가 `Controller::set_user_held`로 맞춘다). 세션에는 여전히 넣지 않지만, 앱을 끝낼 때는 사용자 탭처럼
    /// 이탈 확인 창을 사용자에게 맡긴다(`session::asks_user`): 사용자가 그 창에서 입력하던 것이 말없이 사라지면 안 된다. 이 탭이 연 탭도 같다.
    pub user_held: HashSet<String>,
    /// 사용자가 되살린 시각: `no_refreeze_ms` 동안 다시 동결하지 않는다.
    pub revived_at: HashMap<String, u64>,
    /// 동결 탭이 보일 때마다 늘어나는 번호. 오래 보기 되살림(`dwell_revive_ms`)은 그사이 탭을 떠났다 오지 않았을 때만 한다.
    pub dwell_gen: HashMap<String, u64>,
    /// 살아 있는 탭의 메모리 합이 예산을 넘기 시작한 시각.
    pub over_since: Option<u64>,
    /// 탭 주소가 마지막으로 바뀐 시각(라이브 앱 신호에서 막 불러온 문서를 거른다).
    pub nav_at: HashMap<String, u64>,
    /// 탭마다 숨겨진 채 글자가 바뀐 제목 변화의 시각들(안 읽은 수가 아닌 변화는 되풀이될 때만 라이브 앱 신호로 센다, `liveapp::count_like`).
    pub title_noise: HashMap<String, Vec<u64>>,
    /// 숨겨진 채 글자만 한 번 바뀌었는데 실시간 연결 확인(`realtime_open`)이 아직 끝나지 않은 탭(탭 → 그때의 주소). 제목은 이미 적었으므로 다음 주기에 이 표로 확인을 다시 한다
    /// (확인하기 전에 주기의 제한 시간이 끝나도 그 변화가 소리 없이 지나가 버리지 않게). 확인을 마치거나 탭이 닫히거나 다른 주소로 가면 지운다.
    /// 멈춰서 답이 없는 탭이 다른 탭의 확인을 막지 않도록 시도 횟수·시각을 함께 적는다(`focus::Unprobed`).
    pub unprobed: HashMap<String, crate::focus::Unprobed>,
    /// 탭이 라이브 앱으로 표시된 까닭(`mark_live_app`). 탭 목록이 보여 준다.
    pub live_reason: HashMap<String, crate::liveapp::Reason>,
    /// 앱이 뒤에 있는 동안 보이는 탭의 화면을 비교한 기록(바뀌지 않은 탭만 동결한다).
    pub still: HashMap<String, crate::focus::Still>,
    /// 마지막으로 잰 탭별 메모리(바이트).
    pub mem: HashMap<String, u64>,
    /// 마지막 동결 계획(메모리 합·예산).
    pub last_plan: crate::budget::Plan,
    /// 알림 권한을 이미 확인한 문서(탭 → (주소, 확인한 시각)).
    pub notif_checked: HashMap<String, (String, u64)>,
    /// 탭마다 알림 허용 확인이 잇달아 `Unknown`이었던 횟수(`focus::hold_for_unknown_notify`). 확정된 답이 오거나 동결되면 지운다.
    pub notif_unknown: HashMap<String, u32>,
    /// 탭별 메모리를 마지막으로 로그에 남긴 시각.
    pub mem_logged: u64,
    /// 지금 동결하는 중인 탭.
    pub freezing: HashSet<String>,
    /// 동결이 교체 명령(`send_replace`의 평가)을 보낸 탭: 이 사이에 뜨는 이탈 확인 창만 동결이 일으킨 것이다. 동결이 자리를 기다리는 사이 사용자가 연 확인 창은 아니다.
    pub freeze_replacing: HashSet<String>,
    /// 자동 동결 중인 탭 → 고를 때 본 마지막 활성 시각(`freeze::Job::picked`, `Inner::revisited`). 동결 표가 사라질 때 지운다.
    pub picked: HashMap<String, u64>,
    /// 동결하려던 때 화면 대부분이 `<canvas>`인 편집기로 드러난 탭 → 그 문서의 로더 id(`Inner::canvas_doc`). 문서가 바뀌면 다시 본다.
    pub canvas_docs: HashMap<String, String>,
    /// 탭마다 잇달아 동결하지 못한 횟수(다시 해 보기까지 쉬는 시간이 늘어난다).
    pub fails: HashMap<String, u32>,
    /// 창 소속을 다시 물을 탭(탭 줄 자리가 바뀜).
    pub window_check: HashSet<String>,
    /// 창 소속을 돌아가며 물을 때의 다음 자리.
    pub window_cursor: usize,
    /// 탭마다 진행 중인 `fetch`·XHR 전송(`transfers`). 큰 업로드·받는 중인 스트림이 있으면 얼리지 않는다.
    pub transfers: HashMap<String, crate::transfers::Transfers>,
    /// 얼릴지 가르는 시간·크기 한도(`tuning`). 시험만 바꾼다.
    pub tuning: crate::tuning::Tuning,
    /// 소리·캡처 상태를 처음 확인하지 못한 시각(탭 → ms). 한도(`Tuning::uncertain_ms`)가 지나면 더는 그것만으로 막지 않는다
    /// (캡처가 꺼져 있다는 것을 따로 알 때만, `freeze::capture_known_off`).
    pub uncertain: HashMap<String, u64>,
    /// 엔진이 모든 탭의 카메라·마이크·화면 공유 요청을 알려 준다(`Controller::set_capture_signal`). 알려 주지 않으면 어느 탭의 캡처도 꺼져 있다고 알 수 없다.
    pub capture_signal: bool,
    /// 카메라·마이크·화면 공유를 요청한 적이 있는 탭(탭 → 요청한 횟수와 마지막 시각, `Controller::note_capture_request`). 탭이 닫힐 때까지 잊지 않는다.
    /// 동결은 시작한 뒤 새 요청이 있었으면 교체하지 않고, 방금 요청한 탭은 엔진이 캡처 중이라고 알리기 전이라도 캡처 중으로 본다(`freeze::MediaAsks`).
    pub capture_requests: HashMap<String, crate::freeze::MediaAsks>,
    /// 힙 훑기(`Runtime.queryObjects`)의 기록: 보낸 훑기와 훑기가 렌더러를 죽인 사이트(호스트, `HeapScans::killed`). 그 사이트는 앱이 도는 동안 다시 훑지 않는다.
    /// 훑는 쪽은 이것을 복제해 쥐고 훑기마다 보내기 직전에 본다(`sense::query_objects`, 같은 기록을 함께 쓴다).
    pub heap_scans: crate::sense::HeapScans,
    /// 크롬이 알려 준 탭 소리 상태의 기록(확장 다리, `bridge::AudibleLog`). 동결 가드가 iframe의 붙지 않은 미디어를 훑을지 가린다(`Inner::heap_scan`).
    pub audible_log: crate::bridge::AudibleLog,
    /// 동결이 교체하려 하자 실제로 떠나기를 물은 문서(탭 → (그 문서의 로더 id, 그때까지 사용자가 그 문서를 누르거나 키를 친 횟수 `js::INPUTS`)).
    /// 이 문서는 다시 캡처하지 않고 곧바로 건너뛴다. 다른 문서로 가거나(로더 id가 바뀐다) 사용자가 그 문서를 다시 만지면 잊고 다시 해 본다(`freeze::asked_to_stay`).
    pub unload_prompted: HashMap<String, (String, u64)>,
    /// 숨겨진 채 일한 흔적(새 소식을 묻는 요청, 메시지를 받은 실시간 연결, 바뀐 제목)을 마지막으로 본 시각(탭 → ms, `focus::note_hidden_activity`).
    /// 알림을 허용한 탭을 라이브 앱으로 둘지 가른다(`Tuning::notify_activity_ms`).
    pub hidden_activity: HashMap<String, u64>,
    /// 라이브 신호를 보인 탭(탭 → 그때의 호스트, 처음 본 시각). 라이브 앱 예외는 사이트 전체가 아니라 이 탭에만 건다(`liveapp`).
    pub live_tabs: HashMap<String, (String, u64)>,
    /// 살아 있는 채로 복사본을 떠 둔 POST 결과 탭 → 그 복사본(`freeze::post`). 세션이 이 복사본을 쓴다.
    pub post_copies: HashMap<String, PostCopy>,
    /// 주소를 GET으로 다시 불러 봤지만 오류 응답이었던 POST 복사본 id: 이 복사본은 저절로 되살리지 않고 안내를 보인다(눌러서 다시 해 볼 수 있다).
    pub post_failed: HashSet<String>,
    /// 탭 → 양식 전송(POST) 결과를 GET으로 되살리는 이동의 표지(`revive::post_get_watch`가 읽는다). 이 이동의 문서만 지켜보고, 다른 이동이 시작되면 그만둔다.
    pub nav_watch: HashMap<String, NavWatch>,
    /// `window.open`으로 열려 연 탭에 접근할 수 있는 팝업 → 연 탭(`Target.TargetInfo.canAccessOpener`). 연 탭이 얼면 팝업의 `postMessage`가 사라진다.
    pub popups: HashMap<String, String>,
    /// 최근 복사본의 나이 한도를 마지막으로 살핀 시각(주기마다가 아니라 1분에 한 번만 살핀다).
    pub trimmed_at: u64,
    /// 탭마다 같은 출처로 간 쓰기 요청의 본문과 응답 상태(`writes`). 같은 주소에서 하는 AJAX 저장이 입력 중인 칸을 저장했는지 가리는 데만 쓴다.
    pub writes: HashMap<String, crate::writes::Writes>,
    /// 보관 항목을 다시 열려고 뺀 뒤 새 탭이 쥘 때까지 붙들어 두는 복사본(복사본 → 붙들기가 끝나는 시각들). 새 탭이 쥐면 하나씩 풀린다(`release_handoff`).
    pub copy_holds: HashMap<String, Vec<u64>>,
    /// 크로미움에게 버리게 하는 중인 동결 화면 탭(`discard`). 새 대상이 나타나면 이 탭의 상태가 새 대상 id로 옮겨진다.
    pub discarding: HashMap<String, crate::discard::Discarding>,
    /// 렌더러를 버린 탭. 다시 보여 화면을 불러오면 빠진다.
    pub discarded: HashSet<String>,
    /// 버릴 만한 동결 화면 탭이 처음 눈에 띈 시각(탭이 보이지 않게 된 지 얼마나 됐는지 가르는 말미).
    pub discard_since: HashMap<String, u64>,
    /// 버리기를 못 한 탭을 다시 해 보기까지(탭 → ms).
    pub discard_retry: HashMap<String, u64>,
    /// 번들 확장 서비스 워커의 CDP 세션(탭을 버리게 시키는 길).
    pub discard_sess: Option<String>,
    /// 확장 서비스 워커를 찾지 못한 뒤 다시 찾아보기까지(ms).
    pub discard_ext_retry: u64,
    /// 버려졌다가 다시 불러와져 세션을 붙이는 중인 탭.
    pub waking: HashSet<String>,
    /// 활성인데 아직 렌더러가 없어 직접 다시 불러오게 할지 살피는 중인 버려진 탭.
    pub kicking: HashSet<String>,
    /// 버려진 탭을 마지막으로 다시 불러오게 한 시각(ms). 다시 불러와도 렌더러가 안 붙는 탭에 요청이 쏟아지지 않게 `KICK_GAP_MS` 안에는 다시 하지 않는다.
    pub kick_at: HashMap<String, u64>,
    /// 다음에 열릴 가능성이 큰 동결 화면 탭(`keep_next::refresh_keep_next`): 렌더러를 버리지 않고, 이미 버려졌으면 다시 불러와 살려 둔다.
    pub keep_next: HashSet<String>,
    /// 다시 살리려고 이미 다시 불러오게 한 버려진 탭(여전히 버려진 채인 동안만 기억한다).
    pub rewarmed: HashSet<String>,
    /// 받는 중인 내려받기(guid → 시작한 프레임). 탭을 버리면 그 탭에서 시작한 내려받기가 끊기므로 끝날 때까지 버리지 않는다.
    pub downloads: HashMap<String, Option<String>>,
    /// 대상 id가 바뀐 탭의 (옛 id, 새 id) 최근 기록. 옛 id를 쥔 호출(되살림, 클라이언트)이 새 id로 이어 가려고 본다(`Inner::follow_rekey`).
    pub renamed: std::collections::VecDeque<(String, String)>,
    /// 정말 닫힌 탭의 대상 id 최근 기록(id만 바뀐 탭은 넣지 않는다). 옛 id의 앞부분이 닫힌 다른 탭도 가리킬 수 있었으면 그 앞부분을 바뀐 탭으로 잇지 않는다(`Inner::follow_rekey_prefix`).
    pub closed_tabs: std::collections::VecDeque<String>,
    /// 대상 id가 바뀐 것을 아직 에이전트가 가져가지 않은 (옛 id, 새 id)(`Controller::list_tabs_synced`). 에이전트가 없으면 가장 오래된 것부터 버려진다.
    pub rekey_queue: Vec<(String, String)>,
    /// 미리 그리는(prerender) 페이지 대상: 탭이 아니다(`prerender`). 탭으로 올리지 않고, 활성화되면 그 탭의 새 대상으로 이어 준다.
    pub prerenders: HashMap<String, crate::prerender::Prerender>,
    /// 사라졌는데 미리 그린 페이지가 이어받을 수 있어 닫힌 것으로 처리하기를 잠시 미룬 탭(옛 대상 id).
    pub swap_wait: HashMap<String, crate::prerender::SwapWait>,
    /// 탭이 된(활성화된) 미리 그린 페이지인데 이어받을 옛 탭이 아직 사라지지 않은 대상(새 대상 id).
    pub activated: HashMap<String, crate::prerender::Activated>,
}

pub struct Inner {
    pub(crate) cdp: Cdp,
    pub(crate) settings: RwLock<Settings>,
    /// 탭마다 심는 앱의 추가 문서 스크립트(`Settings::page_scripts`, 시작할 때 옮겨 온다).
    pub(crate) page_scripts: Vec<String>,
    /// 탭마다 격리 세계에 놓는 앱의 바인딩 이름(`Settings::page_bindings`, 시작할 때 옮겨 온다).
    pub(crate) page_bindings: Vec<String>,
    /// 에이전트가 탭에서 하는 동작(입력·평가를 보낼 수 있는 것)의 장부: 탭 id → (진행 중인 수, 마지막으로 끝난 때). `Controller::agent_acting`.
    pub(crate) agent_acts: Mutex<AgentActs>,
    /// 탭이 스스로 `about:blank`로 바뀐 일의 흔적 파일(`navlog`).
    pub(crate) navlog: crate::navlog::NavLog,
    /// 사용자 설정(`UserPrefs`)을 고치는 모든 길(`Controller::update_prefs`)을 한 줄로 세우는 잠금: 읽기-고치기-쓰기가 서로 끼어들지 않는다.
    pub(crate) prefs_lock: Mutex<()>,
    /// 키가 없어(또는 쓰기가 막혀) 디스크에 쓰지 못한 설정 변경이 있었다면 그 첫 변경 직전의 설정. 키를 받아 저장된 설정을 되살릴 때(`vault_unlocked`)
    /// 저장된 값 위에 그동안의 변경만 다시 얹으려고 쥔다(기본값에서 시작한 변경이 되살린 설정을 덮어쓰지도, 되살리다 잃어버리지도 않게). `prefs_lock` 안에서만 만진다.
    pub(crate) prefs_keyless: Mutex<Option<crate::settings::UserPrefs>>,
    pub(crate) server: Arc<dyn PageServer>,
    pub(crate) site: Arc<FrozenSite>,
    pub(crate) store: Arc<Store>,
    pub(crate) st: Mutex<State>,
    pub(crate) archive: Mutex<Archive>,
    pub(crate) sync_edits: tokio::sync::Notify,
    /// 함께 돌 수 있는 동결 자리(`FREEZE_SLOTS`). 같은 탭은 `State::freezing`이 한 번에 하나로 막는다.
    pub(crate) freeze_slots: tokio::sync::Semaphore,
    /// 탭마다 화면 찍기를 한 번에 하나만 보낸다(`capture` 모듈 머리말).
    pub(crate) capture_locks: crate::capture::CaptureLocks,
    /// 탭마다 지금 걸려 있는, 뷰포트 밖까지 찍는 동안의 조용한 상태(`freeze::quiet`): 그런 찍기는 이것이 살아 있을 때만 보낸다.
    pub(crate) quiet_leases: crate::freeze::quiet::Leases,
    /// 시험용: 동결이 교체 직전 검사 전에 이만큼(ms) 더 머문다.
    pub(crate) freeze_delay_ms: AtomicU64,
    /// 시험용: 새 탭에 도구를 심기 전에 이만큼(ms) 머문다(느린 팝업 붙이기를 재현한다).
    pub(crate) prepare_delay_ms: AtomicU64,
    /// 시험용: 세션 복원이 동결 화면으로 이동하기를 이만큼(ms) 미룬다(3초 안에 화면이 되지 못하고 나중에 되는 탭을 재현한다).
    pub(crate) restore_nav_delay_ms: AtomicU64,
    /// 시험용: 키를 늦게 받은 뒤의 합치기(`vault_unlocked`)가 쓰기를 연 직후 이만큼(ms) 더 머문다(큰 복사본을 옮기느라 오래 걸리는 틈을 재현한다).
    pub(crate) unlock_delay_ms: AtomicU64,
    /// 시험용: 복원이 기록을 다 쌓은 뒤 "쌓는 중" 표시를 풀기 전에 이만큼(ms) 더 머문다(쌓기가 끝나 가는 동안 누른 뒤로 가기를 재현한다).
    pub(crate) rebuild_hold_ms: AtomicU64,
    /// 에이전트가 탭을 쓸 때마다 그 탭의 방문을 에이전트의 것으로 기록하게 브라우저에 알리는가(`Controller::set_agent_tab_marks`). 방문 기록 동기화가 켜져 있을 때만 켠다.
    pub(crate) agent_marks: AtomicBool,
    /// 탭 id → 브라우저에 마지막으로 표시를 알린 시각(ms). 같은 탭을 쓸 때마다 알리지 않고 `AGENT_MARK_RENEW_MS`마다 갱신한다.
    pub(crate) agent_marked: Mutex<HashMap<String, u64>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// 저장된 세션이 쓰는 복사본 id. 세션을 되살리는 동안 옛 탭이 없다고 지우지 않는다.
    pub(crate) pending: Mutex<HashSet<String>>,
    /// 이번 복원에서 열지 못한 탭. 사용자가 닫은 탭이 아니므로 세션에 계속 적고(`session::with_carried`), 쓰던 복사본도 지우지 않는다.
    /// 만든 탭이 있는 항목은 그 탭이 동결 화면이 되거나 진짜 페이지가 되거나 닫히면 빠진다(`settle_carried`).
    /// 잠금 순서: 탭 표(`st`)를 쥔 채 이 잠금을 잡을 수 있지만(`snapshot`), 이 잠금을 쥔 채 `st`를 잡지 않는다.
    pub(crate) carried: Mutex<Vec<crate::session::Carried>>,
    /// 확장 다리에 붙는 일을 한 번에 하나로 막는다(`bridge::bridge_session`).
    pub(crate) bridge_attach: tokio::sync::Mutex<()>,
    /// 버리기용 확장 세션에 붙는 일을 한 번에 하나로 막는다(`discard::discard_session`).
    pub(crate) discard_attach: tokio::sync::Mutex<()>,
    /// HTML 복사본 검증기(`hybrid`): 전역으로 하나씩 뒤에서 정제·검증하고 숨은 대상을 쓴다.
    pub(crate) hybrid: Arc<crate::hybrid::Verifier>,
    /// 복사본을 보는 동안 진짜 주소를 숨은 대상에서 미리 불러 두는 일(`prewarm`). 검증기와 숨은 대상 목록을 따로 쥔다(검증이 끝날 때 닫는 목록과 섞이지 않게).
    pub(crate) prewarm: Arc<crate::prewarm::Prewarm>,
    /// 세션 파일 쓰기 창구. 앱 종료가 시작되면 닫힌다: 이때부터 닫히는 탭은 사용자가 닫은 것이 아니므로 세션과 복사본을 그대로 둔다.
    /// 종료가 취소되면(이탈 확인 창에서 취소) 다시 열린다.
    pub(crate) session: crate::session::SessionSink,
    /// 앱이 끝내기를 시작했다(Cmd+Q·Dock의 종료, `Controller::quit_pending`). 앱은 끝내기를 시작하는 순간 알리지만 세션을 닫는 것(`begin_quit`)은
    /// 마지막 저장 앞의 새로 읽기(최대 2초) 뒤다: 그 사이에도 동결은 교체 명령을 보내지 않고 이탈 확인 창에 대신 답하지 않는다(`Inner::quitting`).
    pub(crate) quit_pending: AtomicBool,
    /// 탭이 닫힌 뒤 세션 저장이 예약돼 있다(디바운스).
    pub(crate) save_queued: AtomicBool,
    /// 브라우저 수준 자동 붙이기(`Target.setAutoAttach`)를 켰다: 새 탭은 첫 스크립트가 돌기 전에 멈춰 선 채 붙는다.
    pub(crate) auto_attach: AtomicBool,
    /// 세션 복원이 끝나 저장을 시작해도 된다(그 전에 저장하면 아직 안 열린 탭 때문에 옛 세션을 덮어쓴다).
    pub(crate) session_ready: AtomicBool,
    /// 이번 실행이 지난 세션을 되살리지 않고 `session-prev.json`에 새로 남겼다(`keep_previous`). 닫은 탭 다시 열기(⌘⇧T)가 이 세션을 먼저 여는 근거다(`reopen_plan`).
    pub(crate) prev_fresh: AtomicBool,
    /// 이번 실행에서 사용자가 크로미움이 닫은 탭 목록에 넣는 탭을 닫은 적이 있다(복원이 끝난 뒤, 끝내기 전의 일반 탭, 건드리지 않은 새 탭 페이지는 빼고).
    /// 크롬의 닫은 탭 목록에 이번 실행의 항목이 있는지 가리는 데 쓴다.
    pub(crate) closed_this_run: AtomicBool,
    /// 탭별 메모리를 재는 곳(제품 껍데기가 넣는다). 없으면 메모리 예산 없이 `live_recent`만 살린다.
    pub(crate) footprint: RwLock<Option<Arc<dyn FootprintSource>>>,
    /// 알아낸 라이브 앱 호스트(`<data_dir>/live_apps.json`).
    pub(crate) live_apps: Mutex<LiveApps>,
    /// 앱이 맨 앞에서 물러난 시각(유닉스 ms). 0이면 맨 앞이다(알려 주지 않는 엔진도 맨 앞으로 본다).
    pub(crate) inactive_since: AtomicU64,
    /// 아무도 보지 않는 에이전트 작업공간의 탭(`Controller::set_unattended`): 창의 보던 탭이어도, 최근 탭 바닥이어도 동결 대상이다(`unattended::plan`).
    /// 잠금 순서: 탭 표(`st`)를 쥔 채 읽을 수 있지만, 이 잠금을 쥔 채 `st`를 잡지 않는다.
    pub(crate) unattended: RwLock<HashSet<String>>,
    /// 그중 에이전트가 지금 일하는 탭(작업공간마다 가장 최근에 쓴 탭): 쉬는 시간·예산·상한으로 동결하지 않는다(`Controller::set_unattended`). 잠금 순서는 `unattended`와 같다.
    pub(crate) unattended_keep: RwLock<HashSet<String>>,
    /// 컨트롤러의 tokio 런타임. 런타임 밖(앱의 UI 스레드)에서 불린 API가 작업을 띄울 때 쓴다.
    pub(crate) rt: tokio::runtime::Handle,
    /// 시작할 때 무엇을 여는가(크롬의 시작 설정). 기본은 지난 세션 이어서(`Startup::Last`).
    pub(crate) startup: Mutex<crate::session::Startup>,
    /// 지금 연결된 화면들(창 복원이 화면 밖으로 나가지 않게 한다).
    pub(crate) screens: RwLock<Option<Arc<dyn crate::bounds::ScreenSource>>>,
    /// 키 창의 활성 탭을 아는 곳(앱의 창 추적). 개발자 도구가 어느 탭을 보는지 앱이 말해 주지 않을 때 앞에 있던 탭(MRU)으로 한 짐작을 바로잡는다.
    pub(crate) key_tabs: RwLock<Option<Arc<dyn crate::tabs::KeyTabSource>>>,
    /// 탭의 창이 지금 화면에 보이는가를 아는 곳(앱의 창 추적). 앱이 뒤에 있는 동안 보이는 탭을 얼릴 때 사용자가 그 화면을 볼 수 있는지 가린다(`freeze`).
    pub(crate) on_screen: RwLock<Option<Arc<dyn crate::tabs::OnScreenSource>>>,
    /// 되살리는 창을 탭이 다 들어올 때까지 보이지 않게 잡아 두는 곳(앱의 창 정책). 없으면 창은 바로 보인다.
    pub(crate) window_hold: RwLock<Option<Arc<dyn crate::session::WindowHold>>>,
}

#[derive(Clone)]
pub struct Controller(pub(crate) Arc<Inner>);

/// 탭 하나에서 에이전트 호출이 진행 중이라는 표시(`Controller::in_flight`). 사라지면 그 호출은 끝난 것이다.
/// 수는 탭의 대상 id가 아니라 이 표가 쥔다: 호출 중에 대상 id가 바뀌어도(`rekey_state`가 새 id로 옮긴다) 호출이 끝나면 준다.
pub struct Flying(Arc<AtomicU32>);

impl Drop for Flying {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 에이전트의 동작이 끝난 뒤에도 그 탭의 이동을 다른 앱에 넘기지 않는 시간(`Controller::is_users_tab`). 에이전트가 남긴 사용자 활성화(크로미움은 5초)와
/// 누른 뒤 페이지가 이동을 시작하기까지의 시간보다 길게 둔다(크롬 설정 화면의 `AGENT_GRACE`와 같은 값).
const EXTERNAL_APP_GRACE: std::time::Duration = std::time::Duration::from_secs(8);

/// 에이전트가 탭에서 동작하는 동안 쥐는 표(`Controller::agent_acting`). 떨어질 때 끝난 때를 적는다(동작 중에 대상 id가 바뀐 탭은 새 id에도).
/// 그 사이 장부가 지워졌으면(`Controller::agent_clear`: 사용자가 조종권을 가져갔다) 아무것도 적지 않는다.
pub struct AgentActing {
    ctl: Controller,
    tab: String,
    epoch: u64,
}

impl Drop for AgentActing {
    fn drop(&mut self) {
        let now = self.ctl.current_id(&self.tab);
        let mut acts = self.ctl.0.agent_acts.lock().unwrap_or_else(|e| e.into_inner());
        acts.end(&self.tab, self.epoch, (now != self.tab).then_some(now.as_str()), std::time::Instant::now());
    }
}

/// 에이전트의 동작 장부(순수): 탭 id → 진행 중인 수, 마지막으로 끝난 때, 장부 항목의 번호. 번호는 항목이 새로 생길 때마다 달라져,
/// 지운 뒤(`clear`) 끝난 옛 동작이 새 항목에 끝난 때를 적거나 진행 수를 줄이지 못하게 한다.
#[derive(Default)]
pub(crate) struct AgentActs {
    map: HashMap<String, AgentUse>,
    next: u64,
}

struct AgentUse {
    running: usize,
    last: Option<std::time::Instant>,
    epoch: u64,
}

impl AgentActs {
    fn entry(&mut self, tab: &str) -> &mut AgentUse {
        let next = &mut self.next;
        self.map.entry(tab.to_string()).or_insert_with(|| {
            *next += 1;
            AgentUse { running: 0, last: None, epoch: *next }
        })
    }

    /// 동작을 시작한다. 돌려준 번호를 끝낼 때 준다.
    pub(crate) fn begin(&mut self, tab: &str) -> u64 {
        let e = self.entry(tab);
        e.running += 1;
        e.epoch
    }

    /// 동작이 끝났다. 그 사이 항목이 지워졌으면(번호가 다르다) 아무것도 적지 않는다. `renamed`는 동작 중에 바뀐 탭의 새 id다.
    pub(crate) fn end(&mut self, tab: &str, epoch: u64, renamed: Option<&str>, now: std::time::Instant) {
        let Some(e) = self.map.get_mut(tab).filter(|e| e.epoch == epoch) else { return };
        e.running = e.running.saturating_sub(1);
        e.last = Some(now);
        if let Some(r) = renamed {
            self.entry(r).last = Some(now);
        }
    }

    /// 이 탭들의 항목을 지운다(진행 중인 동작이 끝나도 다시 적히지 않는다).
    pub(crate) fn clear(&mut self, tabs: &[String]) {
        for t in tabs {
            self.map.remove(t);
        }
    }

    /// 진행 중이거나 끝난 지 `within`이 지나지 않은 항목의 탭 id들. 10분 넘게 지난 항목은 버린다.
    pub(crate) fn recent(&mut self, now: std::time::Instant, within: std::time::Duration) -> Vec<String> {
        let fresh = |e: &AgentUse, d: std::time::Duration| e.running > 0 || e.last.is_some_and(|t| now.duration_since(t) < d);
        self.map.retain(|_, e| fresh(e, std::time::Duration::from_secs(600)));
        self.map.iter().filter(|(_, e)| fresh(e, within)).map(|(k, _)| k.clone()).collect()
    }

    pub(crate) fn keys(&self) -> Vec<String> {
        self.map.keys().cloned().collect()
    }
}

/// 탭 목록의 한 줄.
#[derive(Debug, Clone, PartialEq)]
pub struct TabView {
    pub id: String,
    /// 동결 탭이면 원래 주소.
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub active: bool,
    pub frozen: bool,
    pub loading: bool,
    /// 이 컨트롤러가 탭에 세션을 붙여 다룰 수 있다.
    pub attached: bool,
    pub opener: Option<String>,
    pub window_id: i64,
    pub last_active: u64,
    /// 숨겨져 있어도 계속 바뀌는 사이트라 동결하지 않는 탭.
    pub live_app: bool,
    /// 마지막으로 잰 렌더러 메모리(바이트, 여러 탭이 나눠 쓰는 프로세스는 나눈 값). 재지 못했으면 None.
    pub memory: Option<u64>,
}

/// 메모리 예산 상태(`Controller::memory`). 숫자는 모두 마지막 주기에 잰 값이다.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryStatus {
    /// 탭별 메모리를 재고 있다(엔진이 알려 준다).
    pub measured: bool,
    pub budget_bytes: u64,
    /// 예산에 드는 합: 창마다 활성 탭을 뺀 살아 있는 탭. 재지 못했으면 None.
    pub live_bytes: Option<u64>,
    pub over: bool,
    /// 앱이 오래 뒤에 있어 보이는 탭까지 동결하는 중이다.
    pub deep: bool,
    pub app_active: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Content {
    pub url: String,
    pub title: String,
    pub text: String,
    pub links: Vec<AiLink>,
    /// 저장된 복사본에서 읽었다(탭을 되살리지 않았다).
    pub from_copy: bool,
    /// 페이지 본문 전체의 글자 수(`text_capped`면 `text`보다 크다).
    pub total_chars: usize,
    /// 읽는 한도(`layers::Limits`)에 걸려 본문 뒷부분을 담지 못했다.
    pub text_capped: bool,
    /// 중복을 뺀 링크 전체의 수(`links`가 한도로 잘렸으면 `links.len()`보다 크다).
    pub links_total: usize,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct SweepReport {
    pub frozen: Vec<String>,
    pub archived: Vec<String>,
}

impl Controller {
    /// 연결하고 열린 탭을 모두 붙잡는다. `base`는 동결 화면 주소 접두사(`/`로 끝남),
    /// `make_server`는 그 화면을 내주는 방식(`FetchServer`·`SchemeServer`)을 만든다.
    pub async fn start<F>(link: Link, mut settings: Settings, base: &str, make_server: F) -> Result<Controller>
    where
        F: FnOnce(Arc<FrozenSite>) -> Arc<dyn PageServer>,
    {
        // 추가 문서 스크립트는 따로 쥔다: 설정은 주기마다 복사되므로 큰 글을 함께 들고 다니지 않는다
        let page_scripts = std::mem::take(&mut settings.page_scripts);
        let page_bindings = std::mem::take(&mut settings.page_bindings);
        let cdp = Cdp::start(link);
        let rx = cdp.subscribe();
        // 데이터 폴더: 소유자 전용, 쓰다 끊긴 임시 파일 정리. 사용자 데이터는 모두 금고(`settings.vault`)로 암호화해 쓰므로 Time Machine 백업에 들어간다
        // (옛 판이 단 백업 제외는 한 번 푼다)
        crate::vault::prepare_dir(&settings.data_dir)?;
        crate::vault::restore_backup_inclusion(&settings.data_dir);
        let store = Arc::new(Store::open(&settings.data_dir.join("copies"), settings.vault.clone())?);
        let (site_tx, site_rx) = unbounded_channel::<SiteEvent>();
        let site = Arc::new(FrozenSite::new(base, store.clone(), site_tx));
        site.set_display(settings.hybrid_copy_display);
        crate::hybrid::store::configure_from(&settings);
        let server = make_server(site.clone());
        let session = crate::session::SessionSink::open(&settings.data_dir);
        let pending: HashSet<String> = if settings.restore_session {
            // 삭제를 요청한 파일은 제외하고 일반 세션과 지난 세션의 사본을 보존한다.
            session.startup_copies(&settings.vault, &settings.data_dir)
        } else {
            HashSet::new()
        };
        let live_apps = Mutex::new(LiveApps::open(settings.data_dir.join(crate::liveapp::FILE), settings.vault.clone(), now_ms()));
        let navlog = crate::navlog::NavLog::new(&settings.data_dir);
        let inner = Arc::new(Inner {
            cdp,
            navlog,
            footprint: RwLock::new(None),
            live_apps,
            inactive_since: AtomicU64::new(0),
            unattended: RwLock::new(HashSet::new()),
            unattended_keep: RwLock::new(HashSet::new()),
            rt: tokio::runtime::Handle::current(),
            archive: Mutex::new(Archive::open(settings.data_dir.join("archive.json"), settings.vault.clone())),
            settings: RwLock::new(settings),
            page_scripts,
            page_bindings,
            agent_acts: Mutex::new(AgentActs::default()),
            prefs_lock: Mutex::new(()),
            prefs_keyless: Mutex::new(None),
            sync_edits: tokio::sync::Notify::new(),
            server,
            site,
            store,
            st: Mutex::new(State::default()),
            freeze_slots: tokio::sync::Semaphore::new(FREEZE_SLOTS),
            capture_locks: Default::default(),
            quiet_leases: Default::default(),
            freeze_delay_ms: AtomicU64::new(0),
            prepare_delay_ms: AtomicU64::new(0),
            restore_nav_delay_ms: AtomicU64::new(0),
            unlock_delay_ms: AtomicU64::new(0),
            rebuild_hold_ms: AtomicU64::new(0),
            agent_marks: AtomicBool::new(false),
            agent_marked: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
            pending: Mutex::new(pending),
            carried: Mutex::new(Vec::new()),
            bridge_attach: tokio::sync::Mutex::new(()),
            discard_attach: tokio::sync::Mutex::new(()),
            hybrid: Default::default(),
            prewarm: Default::default(),
            session,
            quit_pending: AtomicBool::new(false),
            save_queued: AtomicBool::new(false),
            auto_attach: AtomicBool::new(false),
            session_ready: AtomicBool::new(false),
            prev_fresh: AtomicBool::new(false),
            closed_this_run: AtomicBool::new(false),
            startup: Mutex::new(crate::session::Startup::Last),
            screens: RwLock::new(None),
            key_tabs: RwLock::new(None),
            on_screen: RwLock::new(None),
            window_hold: RwLock::new(None),
        });
        // 사본 화면의 "재우지 않기" 단추 요청이 어느 탭의 것인지 모를 때, 요청이 온 그 순간에 그 복사본을 보는 탭이 하나뿐이었는지 가린다
        let weak = Arc::downgrade(&inner);
        inner.site.set_sole_holder(move |copy| {
            let me = weak.upgrade()?;
            let st = me.st.lock().ok()?;
            crate::events::pick_keep_holder(&st.tabs, &st.frozen, copy, None)
        });
        inner.bootstrap().await?;
        crate::trace::log(format!("controller attached: {} tabs", inner.st.lock().unwrap().tabs.list().len()));
        let mut tasks = vec![inner.clone().spawn_events(rx), inner.clone().spawn_site_events(site_rx)];
        tasks.extend(inner.clone().spawn_ticks());
        tasks.push(inner.clone().spawn_discard_watch());
        tasks.push(inner.clone().spawn_hybrid());
        *inner.tasks.lock().unwrap() = tasks;
        Ok(Controller(inner))
    }

    /// 저장된 세션(`Settings::restore_session`)을 되살리고 그 뒤부터 열린 탭을 계속 저장한다. 제품은 컨트롤러를 공개한 직후에 부른다
    /// (그 전에 동결 화면 주소가 요청되면 복사본을 못 찾아 원래 주소로 가 버리기 때문이다). 세션 복원을 끈 설정이면 아무것도 하지 않는다.
    pub async fn restore_session(&self) {
        self.0.restore_session().await;
    }

    /// 시작할 때 무엇을 여는지 정한다(크롬의 시작 설정). `restore_session` 전에 부른다. 정하지 않으면 지난 세션을 이어서 연다.
    pub fn set_startup(&self, startup: crate::session::Startup) {
        *self.0.startup.lock().unwrap() = startup;
    }

    /// 지금 연결된 화면들을 알려 주는 곳을 넣는다(없으면 저장한 창 자리를 그대로 쓴다).
    pub fn set_screen_source(&self, src: Arc<dyn crate::bounds::ScreenSource>) {
        *self.0.screens.write().unwrap() = Some(src);
    }

    /// 키 창의 활성 탭을 아는 곳(앱의 창 추적)을 넣는다. 없으면 도구가 보는 탭을 앞에 있던 탭(MRU)으로 짐작한다.
    pub fn set_key_tab_source(&self, src: Arc<dyn crate::tabs::KeyTabSource>) {
        *self.0.key_tabs.write().unwrap() = Some(src);
    }

    /// 탭의 창이 지금 화면에 보이는가를 아는 곳(앱의 창 추적)을 넣는다. 없으면 앱이 뒤에 있는 동안 보이는 탭은 모두 화면에 있는 것으로 본다
    /// (그 탭은 지금 화면 그림 하나로 얼린다: 페이지 전체를 찍으면 보던 화면이 깜박인다).
    pub fn set_on_screen_source(&self, src: Arc<dyn crate::tabs::OnScreenSource>) {
        *self.0.on_screen.write().unwrap() = Some(src);
    }

    /// 되살리는 창을 탭이 다 들어올 때까지 보이지 않게 잡아 두는 곳을 넣는다(`restore_session` 전에). 없으면 창은 만들어지는 대로 보인다.
    pub fn set_window_hold(&self, hold: Arc<dyn crate::session::WindowHold>) {
        *self.0.window_hold.write().unwrap() = Some(hold);
    }

    /// 앱이 안다: 개발자 도구를 `tab`(크롬 명령이 내려진 브라우저)에서 연다. 곧 나타나는 도구 화면이 이 탭을 본다.
    /// 도구는 앞에 있는 탭이 아니라 명령을 받은 탭에서 열리므로(창이 둘이고 창을 옮긴 일이 탭 보임 신호로 오지 않았을 때도 맞는다) 이 알림이 짐작보다 앞선다.
    pub fn devtools_opened_for(&self, tab: &str) {
        let mut st = self.0.st.lock().unwrap();
        st.tabs.hint_inspected(tab, now_ms());
        // 도구 화면이 이미 나타나 있었다면(명령보다 화면 알림이 먼저 왔다) 바로 맞춘다
        st.tabs.mark_devtools();
    }

    /// 시작 설정이 "새 탭 페이지"나 "특정 페이지"여서 되살리지 않고 남겨 둔 지난 세션(창·탭 수). 없으면 None.
    pub fn previous_session(&self) -> Option<(usize, usize)> {
        let prev = self.0.load_previous()?;
        Some((prev.windows.len(), prev.windows.iter().map(|w| w.tabs.len()).sum()))
    }

    /// 번들 확장(핀·탭 그룹을 읽고 되살리는 다리)이 올라와 응답하는가. 쉬는 중이면 깨워서 붙는다. 시험이 확장 연결을 확인하는 데 쓴다.
    #[doc(hidden)]
    pub async fn session_bridge_ready(&self) -> bool {
        self.0.bridge_ready().await
    }

    /// 복원할 지난 세션 파일이 있다(메뉴 활성화용). 키가 없어도 파일 존재 여부는 확인하되 삭제 요청한 파일은 제외한다.
    pub fn has_previous_session(&self) -> bool {
        !self.0.session.discard_previous.load(std::sync::atomic::Ordering::SeqCst) && self.0.prev_session_path().is_file()
    }

    /// 이번 실행이 지난 세션을 되살리지 않고 남겨 두었고 아직 열지 않았다: 닫은 탭 다시 열기(⌘⇧T)와 비정상 종료 뒤 복원 안내가 이 세션을 연다.
    /// 시작 설정이 이어서 열기여서 되살렸거나 옛날에 남겨 둔 파일만 있는 경우는 아니다.
    pub fn previous_offer(&self) -> bool {
        self.0.prev_fresh.load(std::sync::atomic::Ordering::SeqCst) && self.has_previous_session()
    }

    /// 이번 실행에서 사용자가 탭을 닫은 적이 있다.
    pub fn closed_this_run(&self) -> bool {
        self.0.closed_this_run.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 닫은 탭 다시 열기(⌘⇧T)가 무엇을 열 것인가. `chromium_enabled`는 크로미움이 그 명령을 지금 실행할 수 있는가(`reopen_plan`).
    pub fn reopen_plan(&self, chromium_enabled: bool) -> crate::session::Reopen {
        crate::session::reopen_plan(self.previous_offer(), chromium_enabled, self.closed_this_run())
    }

    /// 남겨 둔 지난 세션(`previous_session`)을 지금 되살린다. 열린 탭은 그대로 두고 저장된 창을 새 창으로 연다. 다시 되살리지 않도록 남겨 둔 파일은 지운다.
    pub async fn restore_previous_session(&self) -> usize {
        self.0.restore_previous_session().await
    }

    /// 이번 실행의 탭 복사본·세션·보관 목록을 디스크에 저장하지 않고 있는가. 그렇다면 그 이유(운영체제가 준 말).
    /// 데이터 암호화 키를 받지 못했거나, 키는 받았는데 메모리에만 있던 복사본을 디스크로 옮기지 못해(디스크가 가득 찼다 등) 아직 메모리에만 있는 경우다.
    pub fn data_not_saved(&self) -> Option<String> {
        let vault = self.0.store.vault();
        if !vault.persistent() {
            return Some(vault.unavailable().map(|e| e.to_string()).unwrap_or_else(|| "no key".to_string()));
        }
        self.0.store.unsaved_reason().map(|why| format!("tab copies could not be moved to disk: {why}"))
    }

    /// 키를 다시 받았다(`Vault::retry_held`가 true): 그동안 메모리에만 있던 것을 디스크의 옛 내용과 합친다. 순서가 중요하다:
    /// 1. 옛 데이터를 모두 먼저 읽고 합친다(저장해 둔 설정, 지난 실행의 세션, 보관 목록, 라이브 앱 목록). 이때 쓰기는 아직 막혀 있어(`Vault::writes_held`)
    ///    자동 저장이 디스크의 옛 세션을 덮어쓰거나 보관 항목이 옛 보관 목록을 바꾸지 못한다.
    /// 2. 쓰기를 열고(`Vault::release_writes`) 합친 보관 목록·라이브 앱 목록을 쓰고, 메모리에만 두던 복사본을 디스크로 옮긴다(`Store::unlock`).
    /// 3. 지난 실행의 세션을 지금 열린 탭과 합쳐 되살리고 저장을 이어 간다. 앱이 끝나는 중이면 되살리지 않고 마지막 세션만 쓴다(`late_restore`).
    /// 키를 `Vault::retry`로 받아 쓰기가 막히지 않았어도 순서만 같다.
    /// 합친 뒤 세션 파일에 지금 탭이 적혔으면 true. 쓰지 못했으면(디스크가 가득 찼다 등) false: 호출한 쪽은 크로미움 세션을 지켜야 한다.
    pub async fn vault_unlocked(&self) -> bool {
        let inner = &self.0;
        let _turn = inner.session.restore_turn.lock().await;
        let (vault, dir) = {
            let s = inner.settings.read().unwrap();
            (s.vault.clone(), s.data_dir.clone())
        };
        // 합치는 동안 세션 저장을 쉰다: 쓰기를 열고 나서 옛 세션을 합쳐 되살리기까지(큰 메모리 복사본을 옮기는 동안 포함) 자동 저장이 돌면
        // 지금 열린 탭만 담은 세션이 디스크의 옛 세션을 덮어쓴다. 쉬는 것을 푸는 것은 합치기가 모두 끝난 뒤 `late_restore`다
        // (끝내기가 이 사이에 시작되어도 마지막 저장이 "합치는 중"임을 알고 끝내기 시작 순간의 세션을 쥔다: `SessionSink::begin_merge`)
        let was_ready = inner.session.begin_merge(&inner.session_ready);
        let old_session = {
            // 설정을 고치는 길(`update_prefs`)과 같은 잠금 안에서 되살린다: 고치는 도중에 저장된 설정을 끼워 넣으면 기본값에서 시작한 변경이 되살린 설정을 덮어쓴다.
            // 키가 없는 동안 바꾼 것(`prefs_keyless`)은 저장된 값 위에 다시 얹어 둘 다 살리고, 얹은 것이 있으면 쓰기가 열린 뒤 디스크에도 쓴다
            let _turn = inner.prefs_lock.lock().unwrap_or_else(|e| e.into_inner());
            let keyless = inner.prefs_keyless.lock().unwrap_or_else(|e| e.into_inner()).take();
            let mut merged_with_edits = None;
            match (crate::settings::UserPrefs::load(&vault, &dir), &keyless) {
                (Some(saved), Some(base)) => {
                    let merged = saved.rebased(base, &self.prefs());
                    merged.apply(&mut inner.settings.write().unwrap());
                    if merged != saved {
                        merged_with_edits = Some(merged);
                    }
                }
                (Some(saved), None) => saved.apply(&mut inner.settings.write().unwrap()),
                // 저장된 설정이 없거나 열리지 않으면 지금 값을 그대로 둔다(열리지 않는 파일일 수 있어 덮어쓰지 않는다)
                (None, _) => {}
            }
            let old_session = inner.load_old_session();
            inner.archive.lock().unwrap().merge_from_disk();
            inner.live_apps.lock().unwrap().merge_from_disk(now_ms());
            vault.release_writes();
            if let Some(merged) = merged_with_edits {
                if let Err(e) = merged.save(&vault, &dir) {
                    crate::trace::log(format!("prefs: could not write the settings merged after the key arrived: {e}"));
                }
            }
            old_session
        };
        inner.archive.lock().unwrap().flush();
        inner.live_apps.lock().unwrap().flush();
        inner.retry_copy_migration().await;
        let delay = inner.unlock_delay_ms.load(std::sync::atomic::Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        inner.late_restore(old_session, was_ready).await
    }

    /// 키는 받았는데 메모리에만 있는 복사본을 디스크로 옮기지 못한 채 남았다면 다시 옮겨 본다(주기 작업이 부르고, 앱의 "다시 시도"도 부른다). 지금 모두 디스크에 있으면 true.
    pub async fn retry_copy_migration(&self) -> bool {
        self.0.retry_copy_migration().await
    }

    /// 동결 탭 `id`의 복사본이 기록해 둔 마지막 화면(JPEG)과 그 이미지의 픽셀 너비·높이. 되살리지도 네트워크를 쓰지도 않는다.
    /// 동결 탭이 아니거나 복사본에 화면이 없으면 None(AI 작업공간 미리보기가 멈춘 탭을 보여 줄 때 쓴다).
    pub fn frozen_screen(&self, id: &str) -> Option<(Vec<u8>, u32, u32)> {
        let copy = self.frozen_copy(id)?;
        self.copy_screen(&copy)
    }

    /// 동결 탭 `id`가 지금 보여 주는 복사본의 id(동결 탭이 아니면 None). 탭이 깨어났다가 다시 동결되면 새 복사본을 보여 주므로 바뀐다:
    /// 탭마다 읽어 둔 저장된 화면은 이 id로 맞는지 본다.
    pub fn frozen_copy(&self, id: &str) -> Option<String> {
        self.0.st.lock().unwrap().frozen.get(id).map(|f| f.copy.clone())
    }

    /// 복사본 `copy`가 기록해 둔 마지막 화면(JPEG)과 그 이미지의 픽셀 너비·높이. 화면이 없으면 None.
    pub fn copy_screen(&self, copy: &str) -> Option<(Vec<u8>, u32, u32)> {
        let ov = self.0.store.meta(copy)?.overlay?;
        Some((self.0.store.file(copy, "ov")?, ov.w, ov.h))
    }

    /// 이 탭의 브라우저 문맥 종류.
    pub fn tab_context(&self, id: &str) -> Option<crate::doc::CtxKind> {
        self.0.st.lock().unwrap().ctx_kind.get(id).copied()
    }

    /// 탭들의 세션 항목(주소·제목·뒤로/앞으로 가기 기록·스크롤·복사본·고정)을 주어진 순서대로 만든다. 세션에 넣지 않는 탭도 만든다
    /// (에이전트 작업공간이 자기 탭을 저장하는 데 쓴다). 탭 표에 없는 id는 건너뛴다.
    pub fn capture_tabs(&self, ids: &[String]) -> Vec<crate::session::SavedTab> {
        self.0.capture_tabs(ids)
    }

    /// 이미 열려 있는 (빈) 탭을 `capture_tabs`가 만든 항목의 모습으로 되살린다: 복사본이나 자리표시 화면으로 열고 뒤로/앞으로 가기 기록을 쌓는다.
    /// 쌓은 항목 수를 돌려준다(0이면 이동하지 못했다). 에이전트 작업공간의 복원이 쓴다.
    pub async fn restore_tab(&self, tab: &str, saved: &crate::session::SavedTab) -> usize {
        self.0.restore_tab(tab, saved).await
    }

    /// 앱을 끝내려 할 때 `begin_quit` 전에 부른다: 세션에 적을 탭 줄 자리·창 위치·탭 그룹·뒤로/앞으로 가기 기록을 지금 값으로 읽어 둔다(최대 `wait_ms`).
    /// 마지막 저장이 주기 작업이 읽은 1초 전 값이 아니라 끝내기 직전의 모습을 담게 하려는 것이다. 이미 끝나는 중이면 아무것도 하지 않는다.
    pub async fn refresh_for_quit(&self, wait_ms: u64) {
        self.0.refresh_for_quit(wait_ms).await;
    }

    /// 앱 종료가 시작됐다고 알린다(Cmd+Q·시스템 종료). 지금 열린 탭을 세션에 마지막으로 저장하고, 이어서 탭이 닫혀도 세션과 복사본을 지우지 않는다.
    /// 창을 닫아서 탭이 닫히는 것은 사용자가 탭을 닫는 것이므로 이 호출 없이 그대로 반영된다.
    /// 종료가 끝까지 가지 못하면(이탈 확인 창에서 취소) 컨트롤러가 CDP 이벤트로 알아채 되돌린다. 알 길이 없는 엔진은 `cancel_shutdown`을 부른다.
    pub fn begin_shutdown(&self) {
        self.begin_quit();
        self.close_agent_tabs();
    }

    /// `begin_shutdown`에서 에이전트 탭 닫기만 뺀 것: 사용자가 Cmd+Q로 끝내려 할 때, 이탈 확인 창에서 취소될 수 있는 동안은 에이전트 작업공간을 건드리지 않으려는 것이다.
    /// 앱이 확인을 모두 마친 뒤에 `close_agent_tabs`를 부른다. 취소되면 `cancel_shutdown`(컨트롤러가 CDP 이벤트로 알아챈다)이 세션 저장을 되돌린다.
    pub fn begin_quit(&self) {
        self.0.finish_session();
        // 다시 열어 탭이 생겼는데 보관 목록 파일에서 지우지 못한 항목이 남았으면 지금 다시 써 본다(남으면 다음 실행이 같은 탭을 두 번 열 수 있다)
        if !self.0.archive.lock().unwrap().retry_removals() {
            crate::trace::log("shutdown begins: reopened archive entries are still in the archive file");
        }
        if self.0.session.write_failed() {
            crate::trace::log("shutdown begins: the final session could not be written; it is held in memory to be written again");
        } else {
            crate::trace::log("shutdown begins: session kept");
        }
    }

    /// 앱이 끝나는 중인데 마지막 세션(끝내기를 시작한 순간의 탭)이 쓰기 오류(디스크가 가득 찼다 등)로 아직 디스크에 없다.
    /// 키가 없어 쓰지 않은 것은 여기에 들지 않는다(키체인 경고가 따로 묻는다). 앱은 끝내기 전에 `retry_session_write`로 다시 써 보고, 그래도 안 되면 사용자에게 묻는다.
    pub fn session_write_failed(&self) -> bool {
        self.0.session.write_failed()
    }

    /// 쓰지 못한 마지막 세션을 다시 써 본다(`session_write_failed`). 이제 디스크에 있으면(또는 쓸 것이 없으면) true.
    pub fn retry_session_write(&self) -> bool {
        self.0.retry_final_session()
    }

    /// 에이전트 탭(세션에 넣지 않는 탭)을 이탈 확인 없이 닫는다(`Target.closeTarget`). 종료 중에만 부른다.
    pub fn close_agent_tabs(&self) {
        self.0.close_agent_tabs();
    }

    /// 앱을 끝내려 할 때 닫으려 하면 이탈 확인 창이 뜰 사용자 탭(대상 id, 탭을 연 순서)을 미리 가려낸다(최대 `wait_ms`). 크롬처럼 확인을 먼저 모두 받고 닫으려는 앱이 쓴다.
    pub async fn unload_prompt_tabs(&self, wait_ms: u64) -> Vec<String> {
        self.0.unload_prompt_tabs(wait_ms).await
    }

    /// 지금 이탈 확인 창이 떠 있는 사용자 탭(대상 id).
    pub fn open_unload_prompts(&self) -> Vec<String> {
        self.0.open_unload_prompts()
    }

    /// 이 탭이 에이전트 탭(세션에 넣지 않는 탭, `keep_out_of_session`이나 그 탭이 연 탭)인가.
    pub fn is_kept_out_of_session(&self, id: &str) -> bool {
        let st = self.0.st.lock().unwrap();
        st.tabs.get(id).is_some_and(|t| crate::session::kept_out(&st, t))
    }

    /// 사용자가 조종권을 쥔 작업공간의 탭들을 알린다(에이전트가 상태를 내보낼 때마다, 앞의 목록을 바꾼다). 이 탭(과 이 탭이 연 탭)은 세션에 넣지 않는 채로,
    /// 앱을 끝낼 때 사용자 탭처럼 이탈 확인 창을 사용자에게 맡긴다: 가려내기(`unload_prompt_tabs`)·떠 있는 확인 창(`open_unload_prompts`)에 들고,
    /// `close_agent_tabs`가 확인 없이 닫지 않으며, 확인 창에 대신 답하지 않는다.
    pub fn set_user_held(&self, ids: &[String]) {
        let mut st = self.0.st.lock().unwrap();
        if st.user_held.len() != ids.len() || ids.iter().any(|id| !st.user_held.contains(id)) {
            st.user_held = ids.iter().cloned().collect();
        }
    }

    /// 앱을 끝낼 때 이 탭을 확인 없이 닫는가: 에이전트가 조작하는(숨은) 작업공간의 탭이다. 사용자 탭과 사용자가 조종권을 쥔 작업공간의 탭은 아니다.
    pub fn closes_quietly_on_quit(&self, id: &str) -> bool {
        let st = self.0.st.lock().unwrap();
        st.tabs.get(id).is_some_and(|t| !crate::session::asks_user(&st, t))
    }

    /// 에이전트 탭을 기록에서 지우고 조용히 닫는 중인가(`quiet_close`).
    pub fn is_quiet_closing(&self, id: &str) -> bool {
        let st = self.0.st.lock().unwrap();
        st.session_of_tab.get(id).is_some_and(|s| st.quiet_closing.contains(s))
    }

    /// 사용자가 다루는 탭인가: 탭 표에 있고, 사용자 탭이거나 사용자가 조종권을 쥔 작업공간의 탭이다(`session::asks_user`).
    /// 에이전트가 조작하는(숨은) 작업공간의 탭과 아직 표에 없는 탭은 아니다. 다른 앱을 여는 이동을 들일지 정한다(앱의 `guard::launches_external_app`).
    /// 사용자 탭이어도 에이전트가 그 탭에서 동작하는 중이거나 방금 끝냈으면(`EXTERNAL_APP_GRACE`) 아니다: 에이전트가 누른 단추가 일으킨 이동으로 다른 앱을 열지 않는다
    /// (에이전트는 사용자 탭도 조작할 수 있다. 누른 단추에는 주소가 없어 에이전트 쪽 링크 검사에 걸리지 않는다).
    pub fn is_users_tab(&self, id: &str) -> bool {
        let users = {
            let st = self.0.st.lock().unwrap();
            st.tabs.get(id).is_some_and(|t| crate::session::asks_user(&st, t))
        };
        users && !self.agent_acted_within(id, EXTERNAL_APP_GRACE)
    }

    /// `ids` 가운데 닫으려 하면 이탈 확인 창을 띄울 것 같은 탭(`ids`의 차례대로, 최대 `wait_ms`). 사용자가 쥔 작업공간을 끝낼 때 그 탭을 하나씩 보이며 닫으려고 쓴다.
    pub async fn leave_prompt_tabs(&self, ids: &[String], wait_ms: u64) -> Vec<String> {
        self.0.leave_prompt_tabs(ids, wait_ms).await
    }

    /// 시작했던 종료가 취소됐다: 세션 저장과 복사본 정리를 다시 시작한다. 종료 중이 아니면 아무 일도 없다.
    pub fn cancel_shutdown(&self) {
        self.0.cancel_shutdown();
    }

    /// 앱이 끝내기를 시작했다(`true`, Cmd+Q·Dock의 종료를 받은 순간) / 끝내기가 취소됐다(`false`). 세션을 닫는 `begin_quit`보다 먼저 온다:
    /// 앱은 마지막 저장 앞에 탭 줄 자리·창 위치를 새로 읽느라(최대 2초) 그 뒤에야 `begin_quit`을 부르는데, 그 사이에도 동결이 교체 명령을 보내거나
    /// 이탈 확인 창에 "머물기"로 대신 답하면 안 된다(그 창은 끝내기가 사용자에게 보이고 센다).
    pub fn quit_pending(&self, on: bool) {
        self.0.quit_pending.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// 앱이 끝나는 중인가(`begin_shutdown` 뒤, 취소되지 않았다).
    pub fn is_shutting_down(&self) -> bool {
        self.0.session.is_closed()
    }

    /// 마지막 창이 닫혀 앱이 끝나려 한다: 닫힌 탭이 탭 표에서 빠지기를 잠시 기다렸다가(최대 `wait_ms`) 세션을 마지막으로 저장한다.
    /// 사용자가 모든 창을 닫았다면 빈 세션이 남아 다음 실행이 옛 탭을 되살리지 않는다. 이미 종료 중(Cmd+Q)이면 아무것도 하지 않는다.
    pub async fn finish_when_windows_closed(&self, wait_ms: u64) {
        if self.is_shutting_down() {
            return;
        }
        let end = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        while std::time::Instant::now() < end && !self.0.st.lock().unwrap().tabs.list().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        self.0.finish_session();
        crate::trace::log("last window closed: session saved");
    }

    /// 백그라운드 작업을 멈춘다.
    pub fn stop(&self) {
        // 열어 둔 HTML 복사본 검증 대상(숨은 대상)을 먼저 닫게 한다
        self.0.hybrid_shutdown();
        self.0.prewarm_shutdown();
        for t in self.0.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }

    /// 지금까지 끝난 HTML 복사본 판정들(최근 순서대로 쌓인다). 진단·시험용이다.
    pub fn hybrid_outcomes(&self) -> Vec<crate::hybrid::Outcome> {
        self.0.hybrid.outcomes()
    }

    /// 이 복사본의 HTML 판 판정(색인에 적힌 것). 아직 판정 전이거나 옛 복사본이면 None.
    pub fn hybrid_state(&self, copy: &str) -> Option<crate::store::HybridMeta> {
        self.0.store.meta(copy)?.hybrid
    }

    /// 이 복사본의 HTML 판 목록(환경·수치·시간·파일). 없거나 열리지 않으면 None.
    pub fn hybrid_manifest(&self, copy: &str) -> Option<crate::hybrid::Manifest> {
        crate::hybrid::package::manifest(&self.0.store, copy)
    }

    /// HTML 복사본 검증기가 쉬고 있다(대기열이 비었고 하는 일이 없다).
    pub fn hybrid_idle(&self) -> bool {
        self.0.hybrid.idle()
    }

    /// 검증이 만들고 닫은 숨은 대상의 수(시험이 정리됐는지 본다).
    pub fn hybrid_targets(&self) -> crate::hybrid::TargetCounts {
        self.0.hybrid.targets()
    }

    /// 미리 불러오기가 만들고 닫은 숨은 대상의 수(시험이 정리됐는지 본다).
    pub fn prewarm_targets(&self) -> crate::hybrid::TargetCounts {
        self.0.prewarm.targets()
    }

    pub fn cdp(&self) -> &Cdp {
        &self.0.cdp
    }

    /// 제품의 스킴 핸들러가 부를 응답기.
    pub fn site(&self) -> Arc<FrozenSite> {
        self.0.site.clone()
    }

    pub fn settings(&self) -> Settings {
        self.0.settings()
    }

    pub fn set_settings(&self, s: Settings) {
        self.0.site.set_display(s.hybrid_copy_display);
        crate::hybrid::store::configure_from(&s);
        *self.0.settings.write().unwrap() = s;
    }

    /// 지금 적용 중인 사용자 설정 값(설정 화면이 보여 준다).
    pub fn prefs(&self) -> crate::settings::UserPrefs {
        crate::settings::UserPrefs::of(&self.settings())
    }

    /// 사용자 설정(설정 화면의 저장)을 바로 적용하고 디스크에도 남긴다. 다음 주기부터 새 값으로 계획한다.
    /// 디스크에 썼으면 true, 키가 없어 이번 실행 동안만 적용되면 false.
    /// 설정 전체를 `prefs`로 바꾼다. 일부만 고치는 곳은 낡은 사본을 덮어쓰지 않도록 `update_prefs`를 쓴다(이 함수도 같은 줄을 지난다).
    pub fn set_prefs(&self, prefs: &crate::settings::UserPrefs) -> std::io::Result<bool> {
        self.update_prefs_inner(|cur| *cur = prefs.clone(), |_| true, true).1
    }

    /// 사용자 설정을 지금 값에서 고친다: 잠금을 쥔 채 지금 값을 읽어 `edit`로 고치고, 바뀌었으면 바로 적용하고 디스크에 쓴다. 설정 화면의 저장과 메뉴의 "이 사이트 재우지 않기"처럼
    /// 설정을 고치는 모든 길이 이 함수를 지나므로 서로 끼어들지 못한다(낡은 사본으로 덮어써 다른 쪽의 변경을 잃는 일이 없다). `edit`가 아무것도 바꾸지 않으면 쓰지 않는다.
    /// 돌려주는 것은 (`edit`의 결과, 저장 결과). 저장 결과는 디스크에 썼으면 `Ok(true)`, 키가 없어 이번 실행 동안만 적용되면 `Ok(false)`다(`UserPrefs::save`).
    pub fn update_prefs<R>(&self, edit: impl FnOnce(&mut crate::settings::UserPrefs) -> R) -> (R, std::io::Result<bool>) {
        self.update_prefs_inner(edit, |_| false, true)
    }

    /// Apply already-clocked sync values without making them look like local edits.
    pub fn apply_synced_prefs<R>(&self, edit: impl FnOnce(&mut crate::settings::UserPrefs) -> R) -> (R, std::io::Result<bool>) {
        self.update_prefs_inner(edit, |_| false, false)
    }

    /// `update_prefs`와 같되 `edit`가 `Ok`로 끝나면 바뀐 것이 없어도 쓴다(설정 화면의 "저장"처럼 사용자가 저장을 누른 길: 키가 없는 실행이면 그렇다고 알려야 한다).
    /// `Err`로 끝나면(양식 검사에서 거절) 아무것도 바꾸거나 쓰지 않는다.
    pub fn update_prefs_saving<T, E>(&self, edit: impl FnOnce(&mut crate::settings::UserPrefs) -> std::result::Result<T, E>) -> (std::result::Result<T, E>, std::io::Result<bool>) {
        self.update_prefs_inner(edit, |r| r.is_ok(), true)
    }

    fn update_prefs_inner<R>(&self, edit: impl FnOnce(&mut crate::settings::UserPrefs) -> R, force: impl FnOnce(&R) -> bool, local: bool) -> (R, std::io::Result<bool>) {
        let _turn = self.0.prefs_lock.lock().unwrap_or_else(|e| e.into_inner());
        let before = self.prefs();
        let mut next = before.clone();
        let result = edit(&mut next);
        if local {
            next.stamp_never_freeze_edits(&before, crate::util::now_ms());
        }
        if next == before && !force(&result) {
            return (result, Ok(true));
        }
        let (vault, dir, undo) = {
            let mut s = self.0.settings.write().unwrap();
            let undo = (s.never_freeze.clone(), s.never_freeze_edits.clone(), s.never_freeze_clock, s.budget_mb, s.freeze_after_ms, s.auto_archive, s.max_tabs, s.strong_memory_saving, s.deep_freeze_ms, s.detect_live_apps);
            next.apply(&mut s);
            (s.vault.clone(), s.data_dir.clone(), undo)
        };
        let saved = next.save(&vault, &dir);
        if let Err(e) = &saved {
            // 디스크에 남지 않은 변경을 켜 둔 채로 두지 않는다: 메뉴의 체크 표시나 설정 화면이 보여 주는 상태는 실제로 저장된 것과 같아야 한다.
            // 호출한 쪽은 오류를 받아 알린다. 되돌리는 것은 이 함수가 바꾼 필드뿐이다(잠금 안이라 그 사이에 이 길로 바뀐 것은 없다)
            let mut s = self.0.settings.write().unwrap();
            (s.never_freeze, s.never_freeze_edits, s.never_freeze_clock, s.budget_mb, s.freeze_after_ms, s.auto_archive, s.max_tabs, s.strong_memory_saving, s.deep_freeze_ms, s.detect_live_apps) = undo;
            crate::trace::log(format!("prefs: saving to disk failed, the change was rolled back and is not in effect: {e}"));
        } else if matches!(saved, Ok(false)) {
            // 이번 실행 동안만 적용된 변경: 키를 받아 저장된 설정을 되살릴 때 그 위에 다시 얹을 수 있게 첫 변경 직전의 값을 쥔다
            self.0.prefs_keyless.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(before.clone());
        }
        if local && saved.is_ok() && next.never_freeze != before.never_freeze {
            self.0.sync_edits.notify_one();
        }
        // 라이브 앱 감지를 켜거나 껐으면 탭마다의 표시를 바로 맞춘다(다음 주기를 기다리지 않는다)
        if self.prefs().detect_live_apps != before.detect_live_apps {
            self.0.refresh_live_flags();
        }
        (result, saved)
    }

    // ---- 메모리 예산·앱 상태 ----

    /// 세션 파일(`session.json`)을 디스크에 실제로 쓸 때마다(평소 저장·마지막 저장·키를 늦게 받은 뒤의 저장) `f`를 부른다.
    /// 앱이 "세션 저장 안 됨" 표지(`exitmark::note_session_unsaved`)를 지우는 데 쓴다. 쓰지 못한 저장(키 없음·쓰기 막힘·실패)은 부르지 않는다.
    pub fn on_session_written(&self, f: impl Fn() + Send + Sync + 'static) {
        self.0.session.set_written_hook(Arc::new(f));
    }

    /// 탭별 메모리를 재는 곳을 넣는다. 넣기 전(과 넣지 않는 엔진)에는 메모리 예산 없이 `Settings::live_recent`만 살린다.
    pub fn set_footprint_source(&self, src: Arc<dyn FootprintSource>) {
        *self.0.footprint.write().unwrap() = Some(src);
    }

    /// 앱이 맨 앞에 왔다(`true`)/물러났다(`false`). 오래 물러나 있으면 보이는 탭까지 동결하고(`Settings::deep_freeze_ms`),
    /// 돌아오면 창마다 보이는 동결 탭을 곧바로 되살린다. 알려 주지 않으면 늘 맨 앞으로 본다.
    pub fn set_app_active(&self, active: bool) {
        self.0.set_app_active(active);
    }

    pub fn app_active(&self) -> bool {
        self.0.app_active()
    }

    /// 메모리 예산 상태(마지막 주기의 값).
    pub fn memory(&self) -> MemoryStatus {
        let st = self.0.st.lock().unwrap();
        let p = &st.last_plan;
        MemoryStatus {
            measured: self.0.footprint.read().unwrap().is_some() && p.live_bytes.is_some(),
            budget_bytes: p.budget_bytes, live_bytes: p.live_bytes, over: p.over, deep: p.deep, app_active: self.0.app_active(),
        }
    }

    /// 알아낸 라이브 앱 호스트(설정 화면이 보여 주고 뺄 수 있게).
    pub fn live_apps(&self) -> Vec<(String, crate::liveapp::Entry)> {
        self.0.live_apps.lock().unwrap().list()
    }

    /// 라이브 앱 목록에서 호스트를 뺀다(그 사이트 탭은 다시 동결 대상이 된다. 신호가 다시 오면 다시 들어간다). 있었으면 true.
    /// 그 사이트의 탭에 달린 라이브 표지(`live_tabs`)도 함께 뗀다.
    pub fn forget_live_app(&self, host: &str) -> bool {
        let had = self.0.live_apps.lock().unwrap().forget(host);
        let host = host.trim().to_ascii_lowercase();
        let unmarked = {
            let mut st = self.0.st.lock().unwrap();
            let before = st.live_tabs.len();
            st.live_tabs.retain(|_, (h, _)| *h != host);
            let State { live_tabs, live_reason, .. } = &mut *st;
            live_reason.retain(|id, _| live_tabs.contains_key(id));
            before != st.live_tabs.len()
        };
        if had || unmarked {
            self.0.refresh_live_flags();
        }
        had
    }

    // ---- 엔진이 알려 주는 탭 속성 ----

    /// 크로미움 기반은 주기 작업이 탭 대상의 `embedderData`로 직접 맞추므로(`pins`) 따로 부르지 않아도 된다.
    pub fn set_pinned(&self, id: &str, v: bool) {
        if let Some(t) = self.0.st.lock().unwrap().tabs.get_mut(id) {
            t.pinned = v;
        }
    }

    pub fn set_audible(&self, id: &str, v: bool) {
        if let Some(t) = self.0.st.lock().unwrap().tabs.get_mut(id) {
            t.audible = v;
        }
    }

    /// 엔진이 알려 주는 이 탭의 카메라·마이크·화면 공유 상태(CEF `OnMediaAccessChange`). 캡처 중인 탭은 얼리지 않는다(`Skip::Capturing`).
    /// 캡처한 적이 있는 탭이므로 요청한 탭으로도 적는다(`note_capture_request`).
    /// 앱은 렌더러를 버려 바뀐 대상 id를 따라가지 않으므로 옛 id로 알려 올 수 있다: 지금 id로 이어 간다(`follow_rekey`).
    pub fn set_capturing(&self, id: &str, v: bool) {
        let id = self.0.follow_rekey(id);
        let mut st = self.0.st.lock().unwrap();
        if v {
            crate::freeze::note_media_ask(&mut st, &id, now_ms());
        }
        if let Some(t) = st.tabs.get_mut(&id) {
            t.capturing = v;
        }
    }

    /// 엔진이 모든 탭의 카메라·마이크·화면 공유 요청을 알려 주는가(`note_capture_request`). 켜 두면 요청한 적이 없는 탭은 캡처가 꺼져 있다고 알아,
    /// 캡처를 확인하지 못해도 한도 시간(`Tuning::uncertain_ms`)이 지나면 얼린다. 꺼져 있으면(기본, 또는 엔진이 어느 탭의 요청인지 아직 모를 때)
    /// 캡처를 확인하지 못한 탭은 얼리지 않는다: 녹음·화면 녹화가 끊기는 것이 메모리를 조금 더 쓰는 것보다 나쁘다.
    pub fn set_capture_signal(&self, on: bool) {
        self.0.st.lock().unwrap().capture_signal = on;
    }

    /// 이 탭의 문서가 카메라·마이크·화면 공유를 요청했다(`getUserMedia`·`getDisplayMedia`, 허용 여부와 상관없이). 이 탭은 닫힐 때까지
    /// 캡처를 확인하지 못하면 얼리지 않는다(확인돼 꺼져 있으면 얼린다). 이 탭의 동결이 진행 중이면 교체하지 않는다: 저장된 허용이 있으면 스트림이
    /// 곧바로 시작되는데, 교체 직전의 마지막 확인(`freeze::capture_live`)이 이미 지나간 프레임에서 시작됐을 수 있다.
    /// 옛 대상 id로 알려 와도 지금 id로 이어 간다(`set_capturing`).
    pub fn note_capture_request(&self, id: &str) {
        let id = self.0.follow_rekey(id);
        crate::freeze::note_media_ask(&mut self.0.st.lock().unwrap(), &id, now_ms());
    }

    /// 사용자가 이 탭에서 페이지 안 찾기(Cmd+F, 다음·이전 찾기)를 열었거나 찾기 결과가 페이지를 움직였다. 되살리는 중이면 위치 맞추기는 거기서 손을 뗀다:
    /// 찾기는 신뢰된 휠·키 이벤트를 페이지에 보내지 않아 `Metrics::user_scrolled`로는 알 수 없고, 계속 맞추면 찾은 글자가 있는 곳에서 저장 위치로 도로 끌어 간다.
    /// 되살리는 중이 아니면 하는 일이 없다.
    pub fn note_find(&self, id: &str) {
        let id = self.0.follow_rekey(id);
        if let Some(r) = self.0.st.lock().unwrap().restore.get_mut(&id) {
            r.user_found = true;
        }
    }

    // ---- 조회 ----

    pub fn list_tabs(&self) -> Vec<TabView> {
        let st = self.0.st.lock().unwrap();
        self.tab_views(&st)
    }

    /// `list_tabs`와, 지난 호출 뒤 대상 id가 바뀐 탭의 (옛 id, 새 id)(크로미움이 동결 탭의 렌더러를 버리면 id가 바뀐다, `discard`).
    /// 탭 목록과 바뀐 id는 한 잠금에서 가져온다: 목록에는 새 id만 있고 호출한 쪽이 옛 id로 쥔 상태(소유, 붙들기, 작업공간)는 따로 옮겨야 하는데,
    /// 둘을 따로 가져오면 그 틈에 바뀐 탭이 옛 id로는 없고 새 id로는 모르는 탭이 된다. 바뀐 id는 이 호출이 가져가고 비운다: 한 곳(에이전트)만 부른다.
    pub fn list_tabs_synced(&self) -> (Vec<TabView>, Vec<(String, String)>) {
        let mut st = self.0.st.lock().unwrap();
        let renamed = std::mem::take(&mut st.rekey_queue);
        (self.tab_views(&st), renamed)
    }

    /// 옛 대상 id를 쥔 쪽(클라이언트가 전에 받은 탭 id)이 그 탭의 지금 id로 이어 간다. 탭이 그대로 있거나 모르는 id면 그대로 돌려준다.
    pub fn current_id(&self, id: &str) -> String {
        self.0.follow_rekey(id)
    }

    /// `current_id`의 앞부분 판: 옛 id의 앞부분(`tabs`가 보여 준 8자리 등)으로 그 탭의 지금 id를 찾는다. 바뀐 탭 중 그 앞부분이 하나뿐일 때만.
    pub fn current_id_for_prefix(&self, prefix: &str) -> Option<String> {
        self.0.follow_rekey_prefix(prefix)
    }

    /// 이 대상이 정말 닫혔는가(최근 1분 안에 닫힘을 처리했다). 렌더러 버리기·미리 그린 페이지의 활성화로 id만 바뀐 탭은 닫힌 것이 아니다.
    pub fn was_closed(&self, id: &str) -> bool {
        self.0.st.lock().unwrap().recently_gone.contains_key(id)
    }

    fn tab_views(&self, st: &State) -> Vec<TabView> {
        let base = self.0.server.base();
        st.tabs
            .list()
            .into_iter()
            .map(|t| {
                let frozen = frozen_url::is_frozen(base, &t.url);
                let url = if frozen { self.0.orig_url_locked(st, &t.id, &t.url) } else { t.url.clone() };
                TabView {
                    memory: st.mem.get(&t.id).copied(),
                    id: t.id, url, title: t.title, pinned: t.pinned, active: t.visible, frozen, loading: t.loading, attached: t.attached,
                    opener: t.opener, window_id: t.window_id, last_active: t.last_active, live_app: t.live_app,
                }
            })
            .collect()
    }

    /// 이 주소가 동결 화면(또는 세션 복원의 자리표시 화면) 주소인가.
    pub fn is_frozen_url(&self, url: &str) -> bool {
        frozen_url::is_frozen(self.0.server.base(), url)
    }

    /// 최근 사용 순서(맨 앞이 활성 탭).
    pub fn mru(&self) -> Vec<String> {
        self.0.st.lock().unwrap().tabs.mru().to_vec()
    }

    /// 이 탭을 동결하지 않은 마지막 이유.
    pub fn skip_reason(&self, id: &str) -> Option<Skip> {
        self.0.st.lock().unwrap().skip.get(id).copied()
    }

    /// 이 탭이 라이브 앱으로 표시된 까닭(`title_while_hidden`·`notifications`). 라이브 앱이 아니면 None.
    pub fn live_reason(&self, id: &str) -> Option<&'static str> {
        let st = self.0.st.lock().unwrap();
        st.tabs.get(id).filter(|t| t.live_app)?;
        st.live_reason.get(id).map(|r| match r {
            crate::liveapp::Reason::TitleWhileHidden => "title_while_hidden",
            crate::liveapp::Reason::Notifications => "notifications",
        })
    }

    /// 탭 표에 오른 탭에 지금 바로 붙는다(이미 붙었거나 붙는 중이면 아무것도 하지 않는다).
    /// 브라우저 수준 자동 붙이기는 앱이 "새 탭" 명령으로 만든 탭에는 오지 않아, 기다리면 발견 뒤 3초가 지나서야 직접 붙는다(`start_attach`).
    /// 새로 만든 빈 탭은 스크립트를 멈춰 세울 필요가 없으므로(이동은 붙은 뒤에 한다) 기다리지 않고 붙는 쪽이 낫다.
    pub async fn attach_now(&self, id: &str) -> Result<()> {
        self.0.attach(id).await
    }

    /// 이 탭의 CDP 세션(붙어 있지 않으면 오류). 에이전트 도구가 탭을 직접 다룰 때 쓴다.
    pub fn session_of(&self, id: &str) -> Result<String> {
        self.0.session_of(id)
    }

    /// 탭(최상위 문서)의 CDP 세션이면 그 탭의 대상 id. 다른 프로세스의 iframe 세션이나 모르는 세션은 None.
    /// 앱의 바인딩(`Settings::page_bindings`)을 받는 쪽이 부른 세션이 어느 탭인지 확인할 때 쓴다.
    pub fn tab_of_session(&self, session: &str) -> Option<String> {
        self.0.st.lock().unwrap().tab_of_session.get(session).cloned()
    }

    /// 에이전트가 탭 `tab`에서 페이지에 입력이나 사용자 활성화를 남길 수 있는 동작을 시작한다(돌려준 표가 사라지면 끝난다).
    /// 에이전트의 입력(`Input.*`), 사용자 활성화를 남기는 평가(`userGesture`), 페이지에 이벤트를 보내는 동작은 모두 이 표를 쥔 동안에만 보낸다(읽기·기다리기는 쥐지 않는다).
    /// 앱의 바인딩을 받는 쪽(크롬 설정 화면의 탭리플 칸)은 이 장부로 "방금 누른 것"이 사용자의 것인지 가린다(`agent_acted_within`):
    /// 브라우저의 사용자 활성화만으로는 진짜 입력과 에이전트가 CDP로 만든 활성화를 구별할 수 없다.
    pub fn agent_acting(&self, tab: &str) -> AgentActing {
        let epoch = self.0.agent_acts.lock().unwrap().begin(tab);
        AgentActing { ctl: self.clone(), tab: tab.to_string(), epoch }
    }

    /// 에이전트가 이 탭에서 동작하는 중이거나, 끝난 지 `within`이 지나지 않았는가. 동작 중에 크로미움이 렌더러를 버려 탭의 대상 id가 바뀌었어도
    /// (`current_id`) 같은 탭으로 본다.
    pub fn agent_acted_within(&self, tab: &str, within: std::time::Duration) -> bool {
        let keys = self.0.agent_acts.lock().unwrap().recent(std::time::Instant::now(), within);
        // 잠금 순서: 장부를 놓은 뒤에 탭 표(`current_id`)를 본다
        keys.iter().any(|k| k == tab || self.current_id(k) == tab)
    }

    /// 이 탭들의 장부를 지운다: 사용자가 조종권을 가져갔거나 탭을 자기 창으로 가져갔다. 그 뒤의 누르기는 사용자의 것이므로 기다리게 하지 않는다.
    /// 진행 중이던 동작(취소되는 중)이 나중에 끝나도 다시 적히지 않는다. 대상 id가 바뀐 탭의 옛 id 항목도 지운다.
    pub fn agent_clear(&self, tabs: &[String]) {
        let keys = self.0.agent_acts.lock().unwrap().keys();
        let gone: Vec<String> = keys.into_iter().filter(|k| tabs.contains(k) || tabs.contains(&self.current_id(k))).collect();
        self.0.agent_acts.lock().unwrap().clear(&gone);
    }

    /// 이 탭 안의, 다른 프로세스에 있는 iframe들의 (세션, 프레임 id).
    pub fn child_frames(&self, id: &str) -> Vec<(String, String)> {
        let st = self.0.st.lock().unwrap();
        st.child_sessions
            .iter()
            .filter(|(_, tab)| tab.as_str() == id)
            .filter_map(|(sess, _)| st.child_frames.get(sess).map(|f| (sess.clone(), f.clone())))
            .collect()
    }

    /// 에이전트가 이 탭을 지금 썼다: 쉬는 시간(`set_busy_idle_ms`)이 지날 때까지, 그리고 적어도 지금부터 `ms` 동안은 동결하지 않는다(둘 중 늦은 때까지).
    /// 쓸 때마다 다시 부르면 마지막으로 쓴 때부터 다시 센다. `ms`는 하한이라 앞서 정한 더 늦은 기한(붙들기 등)을 앞당기지 않는다.
    /// 붙들기를 정하거나 풀어 기한을 바꾸려면 `hold_busy`.
    pub fn mark_busy(&self, id: &str, ms: u64) {
        self.lease(id, ms, false);
    }

    /// 붙들기(`hold`)를 정하거나 푼다: 이 탭을 지금 썼다고 알리고, 쉬는 시간과 상관없이 지키는 기한을 지금부터 `ms` 뒤로 **바꾼다**(앞당길 수도 있다).
    /// 풀 때는 0을 준다: 그 뒤로는 쉬는 시간만 센다.
    pub fn hold_busy(&self, id: &str, ms: u64) {
        self.lease(id, ms, true);
    }

    fn lease(&self, id: &str, ms: u64, replace: bool) {
        let mut st = self.0.st.lock().unwrap();
        if st.tabs.get(id).is_some() {
            let now = now_ms();
            let prev = st.busy.get(id).copied().filter(|_| !replace);
            st.busy.insert(id.to_string(), Lease::renewed(prev, now, ms));
            // 이 탭을 동결하는 중이면 그 동결이 알아채고 그만두게 한다
            *st.lease_gen.entry(id.to_string()).or_default() += 1;
            drop(st);
            self.mark_agent_tab(id, now);
        }
    }

    /// 방문 기록 동기화가 켜져 있으면, 에이전트가 쓰는 탭의 방문이 사용자의 방문 기록으로 올라가지 않게 브라우저에 알린다(어느 창의 탭이든):
    /// 이 탭이 `AGENT_MARK_MS` 동안 하는 탐색은 에이전트의 방문(`SOURCE_ACTOR`)으로 기록된다. 쓸 때마다 다시 부르면 표시가 이어진다.
    /// 알림은 기다리지 않고 보낸다(탐색이 시작되기 전에 브라우저가 알게 되도록, 탭을 쓰기 시작하는 첫 호출은 바로 보낸다).
    fn mark_agent_tab(&self, id: &str, now: u64) {
        if !self.0.agent_marks.load(std::sync::atomic::Ordering::Relaxed) { return }
        {
            let mut marked = self.0.agent_marked.lock().unwrap();
            if marked.get(id).is_some_and(|at| now.saturating_sub(*at) < AGENT_MARK_RENEW_MS) { return }
            if marked.len() >= 256 { marked.retain(|_, at| now.saturating_sub(*at) < AGENT_MARK_MS); }
            marked.insert(id.to_string(), now);
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let (sync, id) = (self.0.cdp.sync_channel(), id.to_string());
        handle.spawn(async move { let _ = sync.mark_agent_tab(&id, AGENT_MARK_MS as u32).await; });
    }

    /// 에이전트가 이 탭을 이동시키기 직전에 부른다: 방문 기록 동기화가 켜져 있으면 브라우저가 표시를 받았다고 답할 때까지 기다린다.
    /// `mark_agent_tab`은 알림을 기다리지 않고 보내므로, 탭을 처음 쓰는 이동이 표시보다 먼저 커밋되어 그 방문이 사용자의 방문으로 기록될 수 있다.
    /// 최근에 알렸어도 다시 알린다(앞선 알림이 아직 가는 중일 수 있다). 표시를 못 해도 이동은 막지 않는다. 꺼져 있거나 모르는 탭이면 아무것도 하지 않는다.
    pub async fn mark_agent_tab_now(&self, id: &str) {
        if !self.0.agent_marks.load(std::sync::atomic::Ordering::Relaxed) || self.0.st.lock().unwrap().tabs.get(id).is_none() { return }
        self.0.agent_marked.lock().unwrap().insert(id.to_string(), now_ms());
        let _ = self.0.cdp.sync_channel().mark_agent_tab(id, AGENT_MARK_MS as u32).await;
    }

    /// 방문 기록 동기화가 켜졌는가에 맞춰, 에이전트가 쓰는 탭의 방문 표시(`mark_agent_tab`)를 켜거나 끈다.
    pub fn set_agent_tab_marks(&self, on: bool) {
        self.0.agent_marks.store(on, std::sync::atomic::Ordering::Relaxed);
        if !on { self.0.agent_marked.lock().unwrap().clear(); }
    }

    /// 시험용: 이 탭의 동결이 교체 직전 검사 전에 `ms`만큼 더 머물게 한다(검사와 교체 사이의 틈을 재현한다).
    #[doc(hidden)]
    pub fn inject_freeze_delay(&self, ms: u64) {
        self.0.freeze_delay_ms.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// 시험용: 이후 새로 붙는 탭에 도구를 심는 일이 `ms`만큼 늦어지게 한다(0이면 끈다).
    #[doc(hidden)]
    pub fn inject_prepare_delay(&self, ms: u64) {
        self.0.prepare_delay_ms.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// 시험용: 탭 표에서 이 탭을 빼, 컨트롤러가 놓친 페이지(대상 발견 이벤트가 유실된 탭)를 흉내 낸다. 주기 작업의 대상 맞추기(`reconcile_targets`)가 다시 올려야 한다.
    #[doc(hidden)]
    pub fn inject_forget_tab(&self, id: &str) {
        let mut st = self.0.st.lock().unwrap();
        st.tabs.remove(id);
        st.attaching.remove(id);
    }

    /// 시험용: 이후 세션 복원이 동결 화면으로 이동하기를 `ms`만큼 미룬다(0이면 끈다). 복원이 기다리는 3초를 넘기면 그 탭은 "복원하지 못한 탭"이 된다.
    #[doc(hidden)]
    pub fn inject_restore_nav_delay(&self, ms: u64) {
        self.0.restore_nav_delay_ms.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// 시험용: 이후 키를 늦게 받은 뒤의 합치기(`vault_unlocked`)가 쓰기를 연 직후 `ms`만큼 더 머물게 한다(0이면 끈다).
    #[doc(hidden)]
    pub fn inject_unlock_delay(&self, ms: u64) {
        self.0.unlock_delay_ms.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// 시험용: 이후 복원이 탭의 기록을 다 쌓은 뒤 "쌓는 중" 표시를 풀기 전에 `ms`만큼 더 머물게 한다(0이면 끈다).
    #[doc(hidden)]
    pub fn inject_rebuild_hold(&self, ms: u64) {
        self.0.rebuild_hold_ms.store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// 시험용: 얼릴지 가르는 시간·크기 한도(`tuning`)를 바꾼다(분 단위 한도를 몇 초 안에 시험하려고).
    #[doc(hidden)]
    pub fn tune(&self, f: impl FnOnce(&mut crate::tuning::Tuning)) {
        f(&mut self.0.st.lock().unwrap().tuning);
    }

    /// 이 탭이 도구가 확인되기 전에 출발해 동결이 막혀 있는가.
    pub fn hooks_late(&self, id: &str) -> bool {
        self.0.st.lock().unwrap().hooks_late.contains_key(id)
    }

    pub fn is_busy(&self, id: &str) -> bool {
        self.0.is_busy(id)
    }

    /// 에이전트가 이 탭을 붙들었거나 이 탭에서 호출이 진행 중인가(`State::held_at`). 쉬는 시간 안에 썼을 뿐인 탭은 아니다.
    pub fn is_held(&self, id: &str) -> bool {
        self.0.st.lock().unwrap().held_at(id, now_ms())
    }

    /// 이 탭에서 에이전트 호출이 진행 중이라고 적는다. 돌려준 표가 사라질 때까지다.
    pub fn in_flight(&self, id: &str) -> Flying {
        let n = self.0.st.lock().unwrap().flying.entry(id.to_string()).or_default().clone();
        n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Flying(n)
    }

    /// 아무도 보지 않는 에이전트 작업공간의 탭을 통째로 알린다(에이전트가 조종권·탭이 바뀔 때마다 부른다). 이 탭들은 창의 보던 탭이어도
    /// 쉬는 시간이 지나면 동결 대상이고(`unattended::plan`), 보이는 탭이어도 동결한다. 목록에서 빠진 탭(사용자가 조종권을 쥠)은 진행 중인 동결도 그만둔다.
    /// `keep`은 그중 에이전트가 지금 일하는 탭이다(작업공간마다 가장 최근에 쓴 탭): 쉬는 시간이 지나도 계획에 넣지 않는다.
    /// 에이전트가 생각하는 동안 하나뿐인 작업 탭을 재우면 깨울 때 페이지를 다시 불러 그 탭에서 하던 일(양식 결과, 펼친 화면)이 사라진다.
    pub fn set_unattended(&self, ids: HashSet<String>, keep: HashSet<String>) {
        *self.0.unattended_keep.write().unwrap() = keep;
        *self.0.unattended.write().unwrap() = ids;
    }

    /// 에이전트의 상한(`make_room`)이 이 탭을 재워도 되는가: 자동 동결이 건너뛸 탭은 고르지 않는다. 동결 중인 탭, 방금 실패해 쉬는 탭,
    /// 되살린 지 얼마 안 된 탭, 정책상 얼리지 않는 탭(`policy::why_not`)과 편집기, 에이전트가 지금 일하는 탭(`set_unattended`의 `keep`),
    /// 그리고 다시 열면 같은 페이지가 아닌 탭(양식 전송(POST)의 결과 문서: 깨우면 GET으로 열려 결과가 사라진다)이 빠진다.
    pub fn agent_may_freeze(&self, id: &str) -> bool {
        let s = self.0.settings();
        let now = now_ms();
        if self.0.agent_holds(id) {
            return false;
        }
        let st = self.0.st.lock().unwrap();
        let Some(t) = st.tabs.get(id) else { return false };
        let canvas = st.canvas_docs.get(id).is_some_and(|l| st.cur_loader.get(id) == Some(l));
        !st.freezing.contains(id)
            && st.retry_after.get(id).is_none_or(|at| *at <= now)
            && st.revived_at.get(id).is_none_or(|r| now.saturating_sub(*r) >= s.no_refreeze_ms)
            && crate::policy::why_not(t, &s, self.0.base(), true).is_none()
            && crate::policy::editor_skip(t, &s, now, canvas).is_none()
    }

    /// 이 동결 탭은 보이기만 해도(앞으로 가져옴) 진짜 페이지로 다시 불리는가: 그릴 복사본이 없는 자리표시 화면(세션 복원 등)이다(`activate_frozen`).
    /// 양식 전송(POST) 결과의 자리표시는 화면을 눌러야 다시 연다.
    pub fn wakes_when_shown(&self, id: &str) -> bool {
        let lazy = self.0.st.lock().unwrap().frozen.get(id).is_some_and(|f| f.lazy);
        lazy && !self.0.post_held(id)
    }

    /// 에이전트가 이 탭을 마지막으로 쓴 시각(유닉스 ms, `mark_busy`). 쓴 적이 없으면 None.
    pub fn last_used(&self, id: &str) -> Option<u64> {
        self.0.st.lock().unwrap().busy.get(id).map(|l| l.used)
    }

    /// 쉬는 시간을 알릴 번호를 받는다(`set_busy_idle_ms`). 설정을 읽기 **전에** 받는다: 그러면 가장 늦게 받은 번호의 값은
    /// 그 번호보다 앞서 저장된 설정을 모두 본 값이라, 저장 전에 읽은 낡은 값이 늦게 도착해도 새 값을 덮지 못한다.
    pub fn busy_idle_ticket(&self) -> u64 {
        let mut st = self.0.st.lock().unwrap();
        st.busy_idle_issued += 1;
        st.busy_idle_issued
    }

    /// 에이전트가 마지막으로 쓴 탭을 동결하지 않는 시간(에이전트 설정의 `busy_secs`). 볼 때마다 이 값으로 세므로, 바꾸면 이미 쓴 탭에도 바로 적용된다.
    /// `ticket`은 설정을 읽기 전에 받은 번호(`busy_idle_ticket`)다. 더 늦은 번호로 이미 알린 값이 있으면 이 값은 버린다.
    pub fn set_busy_idle_ms(&self, ms: u64, ticket: u64) {
        self.0.st.lock().unwrap().apply_busy_idle(ms, ticket);
    }

    /// 이 탭(과 이 탭이 연 탭)을 세션 파일에 넣지 않는다. 에이전트 작업공간의 탭은 다음 실행에 사용자 창으로 되살아나면 안 된다.
    /// 탭이 아직 탭 표에 없어도 표시해 두고, 탭이 닫히면 지운다.
    pub fn keep_out_of_session(&self, id: &str) {
        let mut st = self.0.st.lock().unwrap();
        st.user_taken.remove(id);
        st.no_session.insert(id.to_string());
    }

    /// `keep_out_of_session`으로 뺀 탭(이나 그런 탭이 연 탭)을 다시 세션에 넣는다: 사용자가 작업공간 탭을 자기 창으로 옮겨 사용자 탭이 되었다.
    /// 연 탭이 아직 세션에서 빠진 탭이어도 이 탭은 세션에 든다.
    pub fn return_to_session(&self, id: &str) {
        let mut st = self.0.st.lock().unwrap();
        st.no_session.remove(id);
        st.user_taken.insert(id.to_string());
    }

    /// 지금 이 탭을 동결하는 중인가.
    pub fn is_freezing(&self, id: &str) -> bool {
        self.0.st.lock().unwrap().freezing.contains(id)
    }

    /// 동결이 이 탭에 교체 명령을 보내 평가하는 중인가(`State::freeze_replacing`). 이 사이에 뜨는 이탈 확인 창은 동결이 일으킨 것이라 기본 창으로 띄우지 않는다.
    pub fn is_freeze_replacing(&self, id: &str) -> bool {
        self.0.st.lock().unwrap().freeze_replacing.contains(id)
    }

    /// 앱이 기본 창을 막고 쥐고 있던 이탈 확인(`quit::SUPPRESSED_UNLOADS`)에 "머물기"로 직접 답한다: 그 답이 만드는 `Page.javascriptDialogClosed { result: false }`를
    /// 종료 취소로 오해하지 않게 종료 확인 목록(`unload_dialogs`)에서 뺀다. 열림 알림이 아직 오지 않았으면(`ignore_next_unload_open`) 그 열림을 한 번 무시하게 적어 둔다.
    pub fn forget_suppressed_unload(&self, target: &str) {
        let mut st = self.0.st.lock().unwrap();
        let Some(sess) = st.session_of_tab.get(target).cloned() else { return };
        if st.unload_dialogs.remove(&sess) || st.dialogs.contains(&sess) {
            return;
        }
        // `Page.enable`이 이미 끝난 세션(아직 `Tab::attached`가 거짓인 구간 포함)만 열림 알림이 오는 중일 수 있다
        if st.page_enabled.contains(&sess) || st.tabs.get(target).is_some_and(|t| t.attached) {
            st.ignore_next_unload_open.insert(sess);
        }
    }

    /// 저장소에 있는 복사본의 총 크기(탭이 보여 주는 것과 최근 복사본 모두).
    pub fn copy_bytes(&self) -> u64 {
        self.0.store.total_bytes()
    }

    /// 탭이 없어졌지만 남겨 둔 최근 복사본의 총 크기(한도 `store::RECENT_BYTES`).
    pub fn recent_copy_bytes(&self) -> u64 {
        self.0.store.recent_bytes()
    }

    /// 데이터를 디스크에 쓸 때 쓰는 암호화 금고(에이전트 기록도 이것으로 쓴다).
    pub fn vault(&self) -> crate::vault::Vault {
        self.0.store.vault().clone()
    }

    /// The same default-profile view used for the encrypted session file.
    pub fn sync_archive_snapshot(&self) -> (Vec<Entry>, HashSet<String>) {
        let archive = self.0.archive.lock().unwrap();
        (archive.all().to_vec(), archive.user_deleted().clone())
    }

    pub fn set_archive_sync_enabled(&self, enabled: bool) {
        self.0.archive.lock().unwrap().set_sync_enabled(enabled);
    }

    pub fn acknowledge_archive_deletions(&self, ids: &HashSet<String>) -> Result<()> {
        self.0.archive.lock().unwrap().acknowledge_user_deletions(ids)
    }

    pub fn remove_synced_archive(&self, id: &str) -> Result<()> {
        let deleted = self.0.archive.lock().unwrap().take(id)?;
        if let Some(copy) = deleted.and_then(|e| e.copy) {
            self.0.release_copy(&copy);
        }
        Ok(())
    }

    /// One consumer; edits coalesce while the sync worker is busy.
    pub fn sync_edits(&self) -> &tokio::sync::Notify {
        &self.0.sync_edits
    }

    pub fn sync_session_snapshot(&self) -> crate::session::SavedSession {
        self.0.snapshot()
    }

    pub async fn open_synced_window(&self, window: crate::session::SavedWindow) -> Result<usize> {
        self.0.open_synced_window(window).await
    }

    // ---- 조작 ----

    pub async fn open(&self, url: &str, background: bool) -> Result<String> {
        // 앱이 시작하는 `tabripple://` 이동은 요청 검사가 알아보도록 먼저 적어 둔다(`app_nav`): 이 크로미움은 탭 만들기의 시작 출처를 `"null"`로 보낸다
        crate::app_nav::expect(url);
        let r = match self.0.cdp.browser("Target.createTarget", json!({ "url": url, "background": background })).await {
            Ok(r) => r,
            Err(e) => {
                crate::app_nav::forget(url);
                return Err(e);
            }
        };
        r.get("targetId").and_then(Value::as_str).map(String::from).ok_or_else(|| other("no targetId"))
    }

    /// 주소를 새 창으로 연다(메뉴 막대의 북마크·방문 기록을 시프트와 함께 눌렀을 때, 크롬처럼). 새 탭의 대상 id.
    pub async fn open_in_new_window(&self, url: &str) -> Result<String> {
        let r = self.0.cdp.browser("Target.createTarget", json!({ "url": url, "newWindow": true })).await?;
        r.get("targetId").and_then(Value::as_str).map(String::from).ok_or_else(|| other("no targetId"))
    }

    /// 메뉴 막대의 방문 기록 메뉴 내용: 번들 확장이 `chrome.sessions`·`chrome.history`에서 읽은 최근에 닫은 탭·창과 최근 방문(JSON, 앱의 `menudata`가 읽는다).
    /// 확장이 없거나 답하지 않으면 None.
    pub async fn history_menu(&self, max_closed: usize, max_visited: usize) -> Option<String> {
        self.0.bridge_history_menu(max_closed, max_visited).await
    }

    /// 북마크 동기화용: 번들 확장이 `chrome.bookmarks`에서 읽은 모든 북마크·폴더(JSON, `desktop/core/bridge-ext/bridge.js`의 `bookmarkTree`).
    /// 확장이 없거나 답하지 않으면 None.
    pub async fn bookmark_tree(&self) -> Option<String> {
        self.0.bridge_bookmark_tree().await
    }

    /// 북마크가 바뀐 횟수(확장이 지켜본 이벤트 수). 지난번 값과 다르면 북마크가 바뀐 것이다. 확장이 없거나 답하지 않으면 None.
    pub async fn bookmark_seq(&self) -> Option<String> {
        self.0.bridge_bookmark_seq().await
    }

    /// 북마크 고치기 목록(JSON)을 번들 확장이 차례로 적용하고, 고치기마다 한 줄의 결과(JSON)를 돌려준다. 확장이 없거나 답하지 않으면 None.
    pub async fn bookmark_apply(&self, edits: &str) -> Option<String> {
        self.0.bridge_bookmark_apply(edits).await
    }

    /// 최근에 닫은 탭·창을 되살린다(크롬 방문 기록 메뉴의 항목처럼 탭 순서·뒤로 가기 기록까지). 되살렸으면 true.
    /// 크롬의 확장 API는 일반 프로필의 창이 하나도 없으면(창이 없거나 시크릿 창뿐이다) 되살리지 않는다(`sessions_api.cc`의 `kNoBrowserToRestoreSession`).
    /// 크롬의 방문 기록 메뉴는 그때도 새 창에 되살리므로, 일반 프로필에 새 탭 페이지 창을 먼저 열고 되살린 뒤 그 새 탭 페이지가 그대로면 닫는다
    /// (닫은 탭은 그 창에 되살아나 그 탭만 남고, 닫은 창은 자기 창으로 되살아나 도우미 창은 없어진다). 새 탭 페이지 하나뿐인 탭은 최근에 닫은 목록에 남지 않는다.
    /// 도우미 창은 앞에 열리므로 사용자가 그 사이 그 창을 쓰기 시작했을 수 있다: 손대지 않은 새 탭 페이지일 때만 닫는다(`helper_untouched`). 모르면 남긴다.
    pub async fn restore_closed(&self, session_id: &str) -> bool {
        let helper = if self.has_regular_tab() { None } else { self.open_helper_window().await.map(|id| (id, std::time::Instant::now())) };
        let restored = self.0.bridge_restore_closed(session_id).await;
        if let Some((id, opened)) = helper {
            match self.helper_state(&id, opened.elapsed()).await {
                Some(true) => {
                    // 기록이 새 탭 페이지 하나뿐이라 기록을 지우는 닫기(`quiet_close`)는 필요 없다: 그대로 닫는다
                    if self.close(&id).await.is_err() {
                        crate::trace::log("restore closed: the helper window could not be closed");
                    }
                }
                Some(false) => crate::trace::log("restore closed: the helper window may be in use; leaving it open"),
                None => {}
            }
        }
        restored
    }

    /// 되살리려고 연 도우미 탭을 닫아도 되는가: 닫을 탭이 없으면 None, 손대지 않은 새 탭 페이지면 Some(true), 아니면(모르는 것 포함) Some(false).
    async fn helper_state(&self, id: &str, elapsed: std::time::Duration) -> Option<bool> {
        let tab = self.list_tabs().into_iter().find(|t| t.id == id)?;
        let entries = match self.0.session_of(id) {
            Ok(sess) => self.0.cdp.page(&sess, "Page.getNavigationHistory", json!({})).await.ok().and_then(|h| h.get("entries").and_then(Value::as_array).map(Vec::len)),
            Err(_) => None,
        };
        Some(helper_untouched(elapsed, entries, &tab.url))
    }

    /// 앱이 크롬의 "새 탭" 명령으로 만든 탭에 주소를 불러온 뒤(다른 앱이 보낸 링크, 메뉴 막대의 북마크·방문 기록) 부른다: 그 주소가 들어서면
    /// 앞에 남은 새 탭 페이지 항목을 뒤로 가기 기록에서 지운다(`Page.resetNavigationHistory`: 지금 항목만 남긴다). 크롬은 이런 탭을 처음부터 그 주소로 만들어
    /// 뒤로 갈 곳이 없다. 앞 항목이 새 탭 페이지·빈 페이지뿐일 때만 지우고, 그 사이 사용자가 다른 곳으로 갔으면(앞에 다른 주소가 있다) 건드리지 않는다.
    /// 주소가 들어서기를 `NEW_TAB_HISTORY_PATIENCE`까지 기다린다. 기록을 지웠으면 true.
    pub async fn forget_new_tab_page_history(&self, id: &str) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < NEW_TAB_HISTORY_PATIENCE {
            if let Ok(sess) = self.0.session_of(id) {
                if let Ok(h) = self.0.cdp.page(&sess, "Page.getNavigationHistory", json!({})).await {
                    match new_tab_page_history(&h) {
                        NewTabHistory::Drop => {
                            // 지우기 바로 앞에 다시 읽는다: 읽은 뒤 이동이 들어섰으면 그 항목까지 지우게 된다. 같은 모양(같은 주소가 마지막 항목)일 때만 지운다
                            let again = self.0.cdp.page(&sess, "Page.getNavigationHistory", json!({})).await;
                            if !again.as_ref().is_ok_and(|a| new_tab_page_history(a) == NewTabHistory::Drop && current_history_url(a) == current_history_url(&h)) {
                                crate::trace::log(format!("new tab history: the history of {id} changed before it was dropped: left alone"));
                                return false;
                            }
                            let dropped = self.0.cdp.page(&sess, "Page.resetNavigationHistory", json!({})).await.is_ok();
                            crate::trace::log(format!("new tab history: {} the new tab page entry of {id}", if dropped { "dropped" } else { "could not drop" }));
                            return dropped;
                        }
                        NewTabHistory::Keep => return false,
                        NewTabHistory::Wait => {}
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        false
    }

    /// 기본 프로필의 탭이 하나라도 있는가(문맥을 아직 모르는 탭은 세지 않는다).
    fn has_regular_tab(&self) -> bool {
        self.list_tabs().iter().any(|t| !self.is_private_tab(&t.id))
    }

    /// 일반 프로필에 새 탭 페이지 창을 연다(브라우저 전체의 탭 만들기는 마지막에 쓴 일반 프로필에 만든다). 그 탭의 대상 id.
    async fn open_helper_window(&self) -> Option<String> {
        crate::trace::log("restore closed: no regular window is open, opening one to restore into");
        let r = self.0.cdp.browser("Target.createTarget", json!({ "url": crate::quiet_close::NEW_TAB_URL, "newWindow": true })).await.ok()?;
        r.get("targetId").and_then(Value::as_str).map(String::from)
    }

    pub async fn activate(&self, id: &str) -> Result<()> {
        self.0.cdp.browser("Target.activateTarget", json!({ "targetId": id })).await?;
        self.0.on_visible(id).await;
        Ok(())
    }

    pub async fn close(&self, id: &str) -> Result<()> {
        self.0.cdp.browser("Target.closeTarget", json!({ "targetId": id })).await?;
        Ok(())
    }

    /// 에이전트가 쓰던 탭을 닫는다: 사용자의 "최근에 닫은 탭"(⌘⇧T) 목록에 남지 않게 기록을 새 탭 페이지 하나로 줄인 뒤 닫는다(`quiet_close`).
    /// 이탈 확인 창은 띄우지 않고(뜨면 떠나기로 답한다), 기록을 지우지 못해도 닫는다. 사용자 탭에는 `close`를 쓴다.
    pub async fn close_quietly(&self, id: &str) -> Result<()> {
        self.0.quiet_close(id).await
    }

    /// 사용자가 탭을 닫듯 닫는다: 페이지의 이탈 확인(`beforeunload`)을 거친다(`Page.close`. `Target.closeTarget`은 거치지 않는다).
    /// 저장하지 않은 입력이 있으면 크로미움이 그 탭이 있는 창에 확인 창을 띄우고, 사용자가 "머물기"를 고르면 탭은 그대로 남는다.
    /// 확인 창에 대신 답하지 않는다. 붙지 않은 탭(세션 없음: 동결·폐기된 탭)은 살아 있는 페이지가 없으므로 그대로 닫는다.
    pub async fn close_asking(&self, id: &str) -> Result<()> {
        match self.0.session_of(id) {
            Ok(sess) => self.0.cdp.page(&sess, "Page.close", json!({})).await.map(|_| ()),
            Err(_) => self.close(id).await,
        }
    }

    /// 직전에 쓰던 탭으로 간다(단축키용). 돌아갈 탭이 없으면 None.
    pub async fn toggle_previous(&self) -> Result<Option<String>> {
        let prev = {
            let st = self.0.st.lock().unwrap();
            let from = st.tabs.mru().first().cloned();
            from.and_then(|f| st.tabs.previous(&f))
        };
        crate::trace::log(format!("toggle previous: mru {:?} -> {prev:?}", self.mru()));
        match prev {
            Some(p) => {
                self.activate(&p).await?;
                Ok(Some(p))
            }
            None => Ok(None),
        }
    }

    /// 본문과 링크. 동결 탭이면 저장된 복사본에서 읽는다(되살리지 않는다).
    pub async fn read(&self, id: &str) -> Result<Content> {
        self.0.read(id).await
    }

    /// 지금 보이는 화면의 PNG.
    pub async fn screenshot(&self, id: &str) -> Result<Vec<u8>> {
        let session = self.0.session_of(id)?;
        let r = self.0.capture_screenshot(id, &session, json!({ "format": "png" }), std::time::Duration::from_secs(20)).await?;
        let b64 = r.get("data").and_then(Value::as_str).ok_or_else(|| other("no screenshot data"))?;
        base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| other(e.to_string()))
    }

    // ---- 보관 ----

    pub fn archive_search(&self, query: &str) -> Vec<Entry> {
        self.0.archive.lock().unwrap().search(query)
    }

    /// 보관 항목을 목록에서 빼서 돌려준다(없으면 None). 탭은 열지 않는다: 보관함 화면이 바로 새 목록을 그리려고 쓴다.
    /// 항목이 쥐던 복사본(POST 결과)은 새 탭이 쥘 때까지 붙들어 둔다(`Inner::hold_copy`): 항목이 놓는 순간부터 새 탭이 쥘 때까지 틈이 없어,
    /// 그 사이에 도는 최근 복사본 정리나 다른 탭의 복사본 정리가 복사본을 지우지 못한다. 새 탭이 못 열리면 `HANDOFF_MS` 뒤 풀린다.
    pub fn archive_take(&self, id: &str) -> Result<Option<Entry>> {
        let mut archive = self.0.archive.lock().unwrap();
        // 붙들기가 먼저, 항목에서 빼는 것이 나중이다: 어느 순간에도 누군가는 복사본을 쥐고 있다
        if let Some(copy) = archive.all().iter().find(|e| e.id == id).and_then(|e| e.copy.clone()) {
            self.0.hold_copy(&copy);
        }
        let entry = archive.take_by_user(id)?;
        if entry.is_some() { self.0.sync_edits.notify_one(); }
        Ok(entry)
    }

    /// 보관한 탭을 다시 연다. 목록에서는 빠진다(새 탭이 생긴 뒤에 지운다: 열지 못하면 항목이 목록에 남는다).
    pub async fn archive_restore(&self, id: &str) -> Result<String> {
        let e = self.archive_begin_reopen(id).ok_or_else(|| other("no such archive entry"))?;
        let r = self.open_archived(&e).await;
        self.archive_end_reopen(&e.id, r.is_ok());
        r
    }

    /// 보관 항목 다시 열기를 시작한다: 항목을 목록 화면에서 바로 감추고 돌려준다(보관함 화면이 바로 새 목록을 그린다). 파일에서는 아직 지우지 않는다:
    /// 탭을 연 뒤 `archive_end_reopen`이 지운다. 탭을 열지 못하거나 그 사이 앱이 끝나도 항목은 남는다. 없거나 이미 다시 여는 중이면 None.
    /// 항목이 쥐던 복사본(POST 결과)은 `archive_take`처럼 새 탭이 쥘 때까지 붙들어 둔다.
    pub fn archive_begin_reopen(&self, id: &str) -> Option<Entry> {
        let mut archive = self.0.archive.lock().unwrap();
        let e = archive.begin_reopen(id)?;
        if let Some(copy) = &e.copy {
            self.0.hold_copy(copy);
        }
        Some(e)
    }

    /// 보관 항목 다시 열기가 끝났다(`archive_begin_reopen`). 탭을 열었으면 항목을 지우고, 못 열었으면 목록에 다시 보인다.
    /// 탭은 열었는데 파일을 다시 쓰지 못했으면 항목은 지울 것으로 남아 목록에 보이지 않고, 다음에 보관 목록을 쓸 때(앱을 끝낼 때도) 함께 지운다.
    pub fn archive_end_reopen(&self, id: &str, opened: bool) {
        if let Err(e) = self.0.archive.lock().unwrap().end_reopen(id, opened) {
            crate::trace::log(format!("archive: the reopened entry could not be removed from the file yet ({e}); it is removed at the next archive write"));
        }
        if opened {
            self.0.sync_edits.notify_one();
        } else {
            crate::trace::log("archive: the entry could not be reopened in a tab; it stays in the archive");
        }
    }

    /// 다시 여는 중인 보관 항목이 있다(보관함 화면이 끝날 때까지 스스로 다시 그린다, `archive_page::respond`).
    pub fn archive_reopening(&self) -> bool {
        self.0.archive.lock().unwrap().is_reopening()
    }

    /// `archive_take`로 뺀 보관 항목을 새 탭으로 연다. 양식 전송(POST)의 결과였던 항목은 주소를 GET으로 열지 않고,
    /// 저장해 둔 복사본을 보여 준다(복사본이 없어졌으면 눌러야 여는 자리표시 화면): 어느 쪽도 저절로 다시 전송하거나 다른 화면을 열지 않는다.
    pub async fn open_archived(&self, e: &Entry) -> Result<String> {
        let inner = &self.0;
        if inner.archive_interrupted() {
            return Err(other("archive: shutdown in progress"));
        }
        // Until unlock publishes the disk index, a missing lookup is inconclusive.
        if e.post && e.copy.is_some() && !inner.store.persistent() {
            return Err(other("archive: receipt index not available yet"));
        }
        let url = self.archived_url(e);
        let saved = crate::session::SavedTab { url: e.url.clone(), history: e.history.clone(), index: e.index, ..Default::default() };
        let (seq, current) = crate::session::restore_sequence(self.0.base(), &saved, &url);
        let tab = if seq.len() == 1 {
            self.open(&url, false).await?
        } else {
            let tab = self.open("about:blank", false).await?;
            let session = inner.history_session(&tab).await?;
            let built = inner.navigate_and_build_history(&tab, &session, &seq, current).await?;
            if built != seq.len() {
                return Err(other(format!("archive: restored {built} of {} history entries", seq.len())));
            }
            tab
        };
        // Both local and synced reopen callers treat success as permission to delete.
        inner.commit_archive_reopen(&tab, &url, e, seq.len() > 1).await?;
        Ok(tab)
    }

    /// 보관 항목을 다시 열 때 탭이 가는 주소(`open_archived`가 여는 주소).
    pub fn archived_url(&self, e: &Entry) -> String {
        self.0.archived_url(e)
    }

    /// 동결·보관을 한 번 돌린다(주기 작업이 부르는 것과 같다).
    pub async fn sweep(&self) -> SweepReport {
        self.0.sweep().await
    }

    pub async fn freeze_now(&self, id: &str) -> crate::freeze::FreezeOutcome {
        self.0.freeze_now(id).await
    }

    /// 사용자가 직접 재우는 것이 아니라 자동 동결로 재운다(에이전트의 상한, `make_room`): 고른 지금의 마지막 활성 시각을 적어(`Job::picked`)
    /// 그 뒤 다녀간 탭과 편집기는 건드리지 않고, 되살릴 때 돌려 놓을 상태를 읽지 못하면 얼리지 않으며, 실패하면 점점 길게 쉬었다가 다시 해 본다
    /// (`freeze_planned`). 이미 동결 중이거나 모르는 탭이면 None.
    /// 쉬는 시간(`busy_secs`) 안에 쓴 탭도 얼린다: 에이전트가 일하는 동안에는 연 탭이 모두 쉬는 시간 안이라, 그것을 지키면 상한이 일하는 내내 맞지 않는다
    /// (실제 앱에서 에이전트 셋이 탭 45개를 살려 둔 채 16GB까지 갔다). 붙든 탭과 호출이 진행 중인 탭은 그대로 지키고, 동결 중에 에이전트가 다시 쓰면 그만둔다.
    pub async fn freeze_auto(&self, id: &str) -> Option<crate::freeze::FreezeOutcome> {
        let at = self.0.st.lock().unwrap().tabs.get(id).map(|t| t.last_active)?;
        {
            let mut st = self.0.st.lock().unwrap();
            let picked_gen = st.lease_gen.get(id).copied().unwrap_or(0);
            st.cap_freezes.insert(id.to_string(), picked_gen);
        }
        let r = self.0.clone().freeze_planned(id.to_string(), crate::freeze::Job { deep: false, picked: Some(at) }).await;
        self.0.st.lock().unwrap().cap_freezes.remove(id);
        r
    }

    pub async fn revive(&self, id: &str) -> Result<()> {
        self.0.revive(id).await
    }

    /// 사용자가 한 일(새로고침·북마크 등)로 동결 탭을 되살린다: 잠시 다시 얼리지 않는 말미(`no_refreeze_ms`)가 붙는다.
    pub async fn user_revive(&self, id: &str) -> Result<()> {
        self.0.user_revive(id).await
    }

    /// 마지막 활성 화면을 지금 다시 찍는다(보통은 주기 작업이 알아서 한다).
    pub async fn refresh_overlay(&self, id: &str) -> Result<()> {
        self.0.capture_overlay(id).await
    }
}

impl Inner {
    pub(crate) fn settings(&self) -> Settings {
        self.settings.read().unwrap().clone()
    }

    /// 아무도 보지 않는 에이전트 작업공간의 탭인가(`Controller::set_unattended`). 탭 표(`st`)를 쥔 채 불러도 된다.
    pub(crate) fn unattended(&self, id: &str) -> bool {
        self.unattended.read().unwrap().contains(id)
    }

    /// 에이전트가 지금 일하는 탭(`Controller::set_unattended`의 `keep`)이거나 지금 문서가 양식 전송(POST)의 결과인가: 아무도 보지 않는 에이전트 탭이어도 자동으로 얼리지 않는다.
    /// 탭 표(`st`)를 쥔 채 부르지 않는다.
    pub(crate) fn agent_holds(&self, id: &str) -> bool {
        if self.unattended_keep.read().unwrap().contains(id) {
            return true;
        }
        let st = self.st.lock().unwrap();
        crate::doc::is_post_now(&st, id)
    }

    /// 보이는 탭을 동결하는 중(`deep`)에 사용자가 이 탭을 볼 수 있게 됐는가: 앱이 맨 앞으로 왔다. 아무도 보지 않는 에이전트 탭은 앱이 맨 앞이어도
    /// 사용자가 보는 탭이 아니다. 사용자가 그 작업공간의 조종권을 쥐면 목록에서 빠지므로 그때 그만둔다. 탭 표(`st`)를 쥔 채 불러도 된다.
    pub(crate) fn user_may_see(&self, id: &str) -> bool {
        if self.unattended(id) { false } else { self.app_active() }
    }

    pub(crate) fn base(&self) -> &str {
        self.server.base()
    }

    pub(crate) fn session_of(&self, id: &str) -> Result<String> {
        self.st.lock().unwrap().session_of_tab.get(id).cloned().ok_or_else(|| other(format!("tab {id} is not attached")))
    }

    /// 이름 없는 개발자 도구 화면을 앞에 있던 탭(MRU)으로 짐작해 짝지었다: 앱의 창 추적이 키 창의 활성 탭을 알면 그 탭으로 짝을 바로잡는다.
    /// 앱이 창 추적을 넣지 않았거나 모르면 짐작을 그대로 둔다. 도구 화면을 짝지은 직후(알림 처리 중)가 아니라 따로 띄운 작업에서 묻는다(앱 UI 스레드를 기다릴 수 있다).
    pub(crate) fn check_devtools_guess(self: &Arc<Self>, screens: Vec<String>) {
        let Some(src) = self.key_tabs.read().unwrap().clone() else { return };
        let me = self.clone();
        self.rt.spawn(async move {
            let Some(tab) = src.key_tab().await else { return };
            let mut st = me.st.lock().unwrap();
            for s in &screens {
                st.tabs.repair_devtools(s, &tab, now_ms());
            }
        });
    }

    /// 탭이 복사본을 놓았다(탭이 닫혔거나 다른 곳으로 이동했다). 복사본은 지우지 않고 최근 복사본으로 남겨 둔다: 닫은 탭 다시 열기나
    /// 뒤로/앞으로 가기가 그 복사본의 주소로 오면 다시 보여 준다. 크기·나이 한도(`store::RECENT_BYTES`·`RECENT_AGE_MS`)를 넘으면 오래된 것부터 지운다.
    /// 열린 탭 어딘가가 아직 보고 있거나(탭 복제로 한 복사본을 여러 탭이 쓴다), 저장된 세션이 쓰려고 두었거나, 앱이 끝나는 중이면 그대로 둔다.
    pub(crate) fn release_copy(&self, copy: &str) {
        self.release(copy, true);
    }

    /// 되살려서 기록 항목이 원래 주소로 바뀐 뒤의 복사본: 그 복사본의 주소를 가리키는 기록 항목이 없으므로 남길 까닭이 없어 지운다(다른 탭이 쓰면 그대로 둔다).
    pub(crate) fn release_spent_copy(&self, copy: &str) {
        self.release(copy, false);
    }

    /// 세션에 남지 않는 탭(시크릿 창·에이전트 작업공간)이 만든 복사본은 최근 복사본으로 남기지 않는다: 그 탭이 없어졌거나 떠난 뒤에는 다시 보여 줄 탭도 없고,
    /// 닫은 탭 다시 열기·뒤로 가기로 사용자 창에서 다시 보이면 안 되는 내용이 디스크에 7일 남는다. 바로 지운다(다른 탭이 아직 보고 있으면 그대로 둔다).
    pub(crate) fn drop_excluded_copy(&self, copy: &str) {
        if self.st.lock().unwrap().frozen.values().any(|f| f.copy == copy) || self.copy_kept_elsewhere(copy) {
            return;
        }
        self.store.delete(copy);
    }

    /// 복사본을 쥔 곳은 셋이다: 열린 탭(`st.frozen`), 보관 항목(`Archive::kept_copies`), 보관 항목을 다시 열려고 뺀 뒤 새 탭이 쥘 때까지의 붙들기(`hold_copy`).
    /// 최근 복사본(`retired`)은 아무도 안 쥔 복사본을 나이·크기 한도 안에서 남겨 두는 것이라 쥔 곳이 아니다. 여기서는 열린 탭을 뺀 둘을 본다.
    /// 쥔 곳이 하나라도 있으면 복사본을 지우지 않는다. 보관 항목을 먼저, 붙들기를 나중에 읽는다: `archive_take`가 붙들기를 먼저 걸고 항목에서 빼므로 어느 순서로 겹쳐도 놓치지 않는다.
    pub(crate) fn copy_kept_elsewhere(&self, copy: &str) -> bool {
        self.archive.lock().unwrap().kept_copies().contains(copy) || self.held_copies().contains(copy)
    }

    /// 새 탭이 복사본을 쥘 때까지 붙들어 둔다(`Controller::archive_take`).
    pub(crate) fn hold_copy(&self, copy: &str) {
        let mut st = self.st.lock().unwrap();
        let until = now_ms() + st.tuning.handoff_ms;
        st.copy_holds.entry(copy.to_string()).or_default().push(until);
    }

    /// 지금 붙들어 둔 복사본들(끝난 붙들기는 걷어 낸다).
    pub(crate) fn held_copies(&self) -> HashSet<String> {
        let mut st = self.st.lock().unwrap();
        let now = now_ms();
        st.copy_holds.retain(|_, until| {
            until.retain(|t| *t > now);
            !until.is_empty()
        });
        st.copy_holds.keys().cloned().collect()
    }

    /// 이 복사본을 만든 탭이 세션에 남지 않는 탭인가(아직 열려 있는 탭만 가린다. 없어진 탭은 없어질 때 `on_target_gone`이 가린다).
    fn made_by_excluded_tab(&self, copy: &str) -> bool {
        let Some(owner) = self.store.meta(copy).map(|m| m.target_id) else { return false };
        let st = self.st.lock().unwrap();
        st.private.contains(&owner) || st.no_session.contains(&owner) || st.tabs.get(&owner).is_some_and(|t| crate::session::kept_out(&st, t))
    }

    fn release(&self, copy: &str, keep: bool) {
        if keep && self.made_by_excluded_tab(copy) {
            self.drop_excluded_copy(copy);
            return;
        }
        if self.session.is_closed() || self.pending.lock().unwrap().contains(copy) {
            return;
        }
        {
            let st = self.st.lock().unwrap();
            if st.frozen.values().any(|f| f.copy == copy) {
                return;
            }
        }
        // 보관 항목이나 다시 열려는 새 탭이 아직 쥐고 있으면 지우지 않는다(복제한 탭 하나를 보관하고 다른 하나를 되살려도 보관 항목의 복사본이 남는다).
        // 최근 복사본으로 두면 쥔 곳이 놓은 뒤 나이·크기 한도로 정리된다
        if keep || self.copy_kept_elsewhere(copy) {
            self.store.retire(copy, now_ms());
            self.trim_recent();
        } else {
            self.store.delete(copy);
        }
    }

    /// 주기 작업에서: 1분에 한 번만 최근 복사본의 나이 한도를 살핀다.
    pub(crate) fn trim_recent_tick(&self) {
        {
            let mut st = self.st.lock().unwrap();
            if now_ms().saturating_sub(st.trimmed_at) < 60_000 {
                return;
            }
            st.trimmed_at = now_ms();
        }
        self.trim_recent();
    }

    /// 최근 복사본 중 한도(크기·나이)를 넘은 것을 오래된 것부터 지운다.
    pub(crate) fn trim_recent(&self) {
        // 보관 항목이 다시 열 때 보여 주려고 쥔 복사본(POST 결과)과 다시 열려고 빼서 새 탭이 쥘 때까지 붙들어 둔 복사본은 나이·크기로 지우지 않는다
        // (보관 항목을 먼저, 붙들기를 나중에 읽는다: `copy_kept_elsewhere`)
        let mut keep = self.archive.lock().unwrap().kept_copies();
        keep.extend(self.held_copies());
        let age = self.st.lock().unwrap().tuning.recent_age_ms;
        let n = self.store.trim(now_ms(), crate::store::RECENT_BYTES, age, &keep);
        if n > 0 {
            crate::trace::log(format!("recent copies: {n} evicted"));
        }
    }

    /// 시작할 때 옛 탭의 복사본을 정리한다: 만든 탭이 이미 사라졌고, 지금 열린 탭도 세션도 쓰지 않는 복사본은 최근 복사본으로 넘기고(`release_copy`),
    /// 한도를 넘은 최근 복사본을 지운다.
    pub(crate) fn gc_copies(&self) {
        if self.session.is_closed() {
            return;
        }
        let pending = self.pending.lock().unwrap().clone();
        {
            let st = self.st.lock().unwrap();
            for m in self.store.list() {
                let used = st.frozen.values().any(|f| f.copy == m.id);
                if st.tabs.get(&m.target_id).is_none() && !used && !pending.contains(&m.id) {
                    self.store.retire(&m.id, now_ms());
                }
            }
        }
        self.trim_recent();
    }

    /// 동결 탭의 원래 주소: 저장된 복사본 > 주소에 실린 값.
    pub(crate) fn orig_url_locked(&self, st: &State, id: &str, url: &str) -> String {
        let from_copy = st.frozen.get(id).and_then(|f| self.store.meta(&f.copy)).map(|m| m.url);
        from_copy.or_else(|| frozen_url::parse(self.base(), url).and_then(|p| p.orig)).unwrap_or_else(|| url.to_string())
    }

    pub(crate) async fn read(&self, id: &str) -> Result<Content> {
        let (tab, copy) = {
            let st = self.st.lock().unwrap();
            let tab = st.tabs.get(id).cloned().ok_or_else(|| other("no such tab"))?;
            (tab, st.frozen.get(id).map(|f| f.copy.clone()))
        };
        if let Some(copy) = copy {
            if let (Some(m), Some(t)) = (self.store.meta(&copy), self.store.text(&copy)) {
                // 복사본은 저장할 때의 한도(`Limits::SAVED`)로 잘려 있다: 한도에 닿았으면 더 있었을 수 있다고 알린다
                let lim = crate::layers::Limits::SAVED;
                let (total_chars, links_total) = (t.text.chars().count(), t.links.len());
                return Ok(Content { url: m.url, title: m.title, text_capped: t.text.len() >= lim.text_bytes, total_chars, links_total, text: t.text, links: t.links, from_copy: true });
            }
        }
        let session = self.session_of(id)?;
        // 스냅샷의 상자는 화면 픽셀이다: 동결할 때처럼 devicePixelRatio(화면 배율 × 페이지 확대)로 나눠 CSS 픽셀로 본다(좁은 상자의 글자를 잇는 기준이 CSS 픽셀이다).
        // 읽지 못하면 1로 둔다
        let dpr = tokio::time::timeout(std::time::Duration::from_secs(2), crate::page::metrics(&self.cdp, &session, id))
            .await
            .ok()
            .and_then(|m| m.ok())
            .map_or(1.0, |m| m.dpr);
        let snap = self.capture_snapshot(&session).await?;
        let x = crate::layers::extract_with(&snap, f64::MAX, &tab.url, dpr, crate::layers::Limits::READ);
        // 탭 표의 제목은 주기(`tick_ms`)마다 맞춰진다(크로미움은 제목만 바뀔 때 알리지 않는다): 막 이동한 탭은 아직 크로미움의 임시 제목(주소 모양)일 수 있어
        // 지금 제목을 묻는다. 주소가 탭 표와 다르면(이동이 엇갈렸다) 또는 묻지 못하면 탭 표의 제목을 쓴다.
        let info = tokio::time::timeout(std::time::Duration::from_secs(2), self.cdp.browser("Target.getTargetInfo", json!({ "targetId": id }))).await;
        let title = match info {
            Ok(Ok(i)) if i.pointer("/targetInfo/url").and_then(Value::as_str) == Some(tab.url.as_str()) => {
                i.pointer("/targetInfo/title").and_then(Value::as_str).map(|t| crate::frozen_mark::tab_title(self.base(), &tab.url, t).to_string())
            }
            _ => None,
        }
        .unwrap_or(tab.title);
        Ok(Content { url: tab.url, title, text: x.text.text, links: x.text.links, from_copy: false, total_chars: x.text_total_chars, text_capped: x.text_capped, links_total: x.links_total })
    }

    pub(crate) async fn capture_snapshot(&self, session: &str) -> Result<crate::layers::Snapshot> {
        self.capture_ordered_snapshot(session, false).await
    }

    pub(crate) async fn capture_ordered_snapshot(&self, session: &str, order: bool) -> Result<crate::layers::Snapshot> {
        // 섞인 바탕색: 이미지 복사본이 마우스를 올린 자리를 어둡게 할지 밝게 할지 고른다(`store::Hot::dark`)
        let p = json!({ "computedStyles": crate::layers::SNAPSHOT_STYLES, "includeBlendedBackgroundColors": true, "includePaintOrder": order });
        let v = tokio::time::timeout(std::time::Duration::from_secs(20), self.cdp.page(session, "DOMSnapshot.captureSnapshot", p))
            .await
            .map_err(|_| crate::error::Error::Timeout("DOMSnapshot.captureSnapshot".into()))??;
        Ok(serde_json::from_value(v)?)
    }

    /// 보관 항목을 다시 열 주소. POST 결과는 남아 있는 복사본의 동결 주소, 복사본이 없으면 눌러야 여는 자리표시 주소(`session::open_url`과 같은 규칙).
    pub(crate) fn archived_url(&self, e: &Entry) -> String {
        let meta = e.copy.as_ref().and_then(|c| self.store.meta(c));
        let url = crate::archive::reopen_url(self.base(), e, meta.is_some(), &crate::util::new_id());
        // 남아 있는 복사본으로 열면 그 복사본이 그려진 확대 단계의 호스트로(`frozen_url::zoom_base`)
        crate::frozen_url::at_zoom(self.base(), &url, meta.and_then(|m| m.zoom))
    }

    /// 자동 보관을 켰고(`Settings::auto_archive`) 열린 탭이 상한을 넘으면 오래 안 쓴 동결 탭을 보관 목록으로 옮기고 닫는다. 끄면 아무것도 하지 않는다.
    pub(crate) async fn archive_pass(&self) -> Vec<String> {
        let s = self.settings();
        if !s.auto_archive {
            return Vec::new();
        }
        let (victims, entries) = {
            let st = self.st.lock().unwrap();
            let tabs: Vec<_> = st.tabs.list().into_iter().filter(|t| archive_counts(&st, t)).collect();
            let ids = policy::archive_victims(&tabs, s.auto_archive, s.max_tabs, self.base(), &|t| self.exempt_skip(&st, t, &s.never_freeze).is_some());
            let entries: Vec<(String, Entry)> = ids
                .iter()
                .filter_map(|id| {
                    let t = st.tabs.get(id)?;
                    let meta = st.frozen.get(id).and_then(|f| self.store.meta(&f.copy));
                    let url = meta.as_ref().map(|m| m.url.clone()).or_else(|| frozen_url::parse(self.base(), &t.url)?.orig)?;
                    // 동결 탭의 탭 표 제목은 갱신이 늦으면 아직 주소일 수 있다: 복사본에 적어 둔 원래 제목을 우선한다(세션 저장과 같다)
                    let title = meta.as_ref().map(|m| m.title.clone()).filter(|x| !x.is_empty()).unwrap_or_else(|| t.title.clone());
                    // 양식 전송(POST)의 결과는 주소를 GET으로 다시 열면 결과가 아니다: 저장한 복사본을 쥐고 있다가 다시 열 때 보여 준다(`archived_url`)
                    // (복사본 없이 눌러야 여는 POST 자리표시 화면(`p=1`)이었다면 복사본 없이 POST 표시만 남긴다)
                    let (post, copy) = match meta.as_ref() {
                        Some(m) if m.post => (true, Some(m.id.clone())),
                        _ => (frozen_url::parse(self.base(), &t.url).is_some_and(|p| p.post), None),
                    };
                    let favicon = meta.map(|m| m.favicon).unwrap_or_default();
                    Some((id.clone(), Entry { id: crate::util::new_id(), url, title, favicon, archived_at: now_ms(), post, copy, history: Vec::new(), index: 0 }))
                })
                .collect();
            (ids, entries)
        };
        let mut done = Vec::new();
        for (id, mut entry) in entries {
            // 앞의 탭을 닫는 사이 상한 아래로 내려왔거나 자동 보관을 껐으면 더 닫지 않는다
            if !self.archive_still_needed(&done) {
                break;
            }
            if !victims.contains(&id) || !self.archivable_now(&id) {
                continue;
            }
            self.fill_archive_history(&id, &mut entry).await;
            if !self.archive_still_needed(&done) {
                break;
            }
            if !self.archivable_now(&id) {
                continue;
            }
            let url = entry.url.clone();
            let entry_id = entry.id.clone();
            if entry.copy.is_some() && !self.store.persistent() {
                continue;
            }
            if !matches!(self.archive.lock().unwrap().add_durable(entry), Ok(true)) {
                continue;
            }
            // 보관 항목을 쓰는 사이에도 사용자가 이 탭으로 왔거나 재우지 않기를 켰을 수 있다: 닫기 직전에 한 번 더 보고, 아니면 방금 더한 항목을 되돌린다
            if !self.archivable_now(&id) {
                let _ = self.archive.lock().unwrap().take(&entry_id);
                continue;
            }
            self.sync_edits.notify_one();
            if self.cdp.browser("Target.closeTarget", json!({ "targetId": id })).await.is_ok() {
                crate::trace::log(format!("archived {id}: {url}"));
                done.push(id);
            }
        }
        done
    }

    /// 닫기 직전에 기록을 읽는다. 렌더러가 버려졌거나 응답하지 않으면 마지막으로 읽은 기록을 쓴다.
    async fn fill_archive_history(&self, id: &str, entry: &mut Entry) {
        let mut history = None;
        if let Ok(session) = self.session_of(id) {
            match tokio::time::timeout(std::time::Duration::from_secs(1), self.read_history(&session)).await {
                Ok(Ok(fresh)) => history = fresh,
                Ok(Err(err)) => crate::trace::log(format!("archive: could not read tab history for {id}: {err}")),
                Err(_) => crate::trace::log(format!("archive: reading tab history for {id} timed out")),
            }
        }
        let history = history.or_else(|| self.st.lock().unwrap().history.get(id).cloned());
        if let Some((history, index)) = history {
            let (history, index) = crate::session::reconcile_history(&history, index, &entry.url, &entry.title, entry.post);
            if history.len() > 1 {
                entry.history = history;
                entry.index = index;
            }
        }
    }

    /// 지금도 자동 보관이 필요한가: 자동 보관이 켜져 있고, 이미 닫은 탭(`done`)을 뺀 열린 탭 수가 상한을 넘을 때만 참.
    fn archive_still_needed(&self, done: &[String]) -> bool {
        let s = self.settings();
        let st = self.st.lock().unwrap();
        s.auto_archive && st.tabs.list().iter().filter(|t| archive_counts(&st, t) && !done.contains(&t.id)).count() > s.max_tabs
    }

    /// 보관 대상으로 정해진 뒤 닫기 직전의 마지막 확인: 대상 목록은 닫는 동안 낡는다(앞의 탭을 닫고 저장하는 사이 사용자가 이 탭으로 왔거나, 고정했거나,
    /// 재우지 않기를 켰거나, 되살렸을 수 있다). 지금도 보이지 않고 고정되지 않은 동결 화면이며 재우지 않기 대상이 아닐 때만 닫는다.
    fn archivable_now(&self, id: &str) -> bool {
        let never = self.settings().never_freeze;
        let st = self.st.lock().unwrap();
        let ok = st
            .tabs
            .get(id)
            .is_some_and(|t| frozen_url::is_frozen(self.base(), &t.url) && !t.visible && !t.pinned && self.exempt_skip(&st, t, &never).is_none());
        if !ok {
            crate::trace::log(format!("archive {id}: skipped, the tab changed while archiving (shown, pinned, kept awake, revived or gone)"));
        }
        ok
    }

    /// 동결·보관을 한 번 돌리고 끝날 때까지 기다린다(`Controller::sweep`). 동결은 탭끼리 함께 돈다.
    pub(crate) async fn sweep(self: &Arc<Self>) -> SweepReport {
        let plan = self.plan_freezes();
        let runs = plan.freeze.iter().map(|id| self.clone().freeze_planned(id.clone(), plan.job(id)));
        let outcomes = futures_util::future::join_all(runs).await;
        let mut report = SweepReport::default();
        report.frozen = plan.freeze.into_iter().zip(outcomes).filter(|(_, o)| matches!(o, Some(crate::freeze::FreezeOutcome::Frozen { .. }))).map(|(id, _)| id).collect();
        report.archived = self.archive_pass().await;
        report
    }

    /// 주기 작업의 동결: 계획한 동결을 따로 띄우고 기다리지 않는다. 오래 걸리는 탭(멈춘 페이지·대화상자)이 있어도
    /// 다음 주기의 계획·세션 저장·다른 탭의 동결이 제때 돈다. 이미 동결 중인 탭은 계획에서 빠진다.
    pub(crate) async fn sweep_tick(self: &Arc<Self>) {
        let plan = self.plan_freezes();
        for id in &plan.freeze {
            let (me, id, job) = (self.clone(), id.clone(), plan.job(id));
            tokio::spawn(async move {
                me.freeze_planned(id, job).await;
            });
        }
        // 동결 화면이 된 지 얼마 된 보이지 않는 탭은 렌더러를 버린다. 한 번에 하나씩 하는 일이라 따로 띄운다
        let me = self.clone();
        tokio::spawn(async move { me.discard_tick().await });
        // 복사본을 떠난 탭의 미리 불러 둔 숨은 대상을 닫는다
        let me = self.clone();
        tokio::spawn(async move { me.prewarm_tick().await });
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), self.archive_pass()).await;
    }

    /// 계획한 동결 하나: 알림을 허용한 사이트인지 보고, 제한 시간 안에 동결한다. 실패하면 점점 길게 쉬었다가 다시 해 본다.
    pub(crate) async fn freeze_planned(self: Arc<Self>, id: String, job: crate::freeze::Job) -> Option<crate::freeze::FreezeOutcome> {
        use crate::freeze::FreezeOutcome;
        // 이미 동결 중이면 그쪽에 맡긴다(멈춘 탭에 주기마다 동결을 쌓지 않는다)
        let _claim = self.try_claim_freeze(&id)?;
        // 대화 상자(alert·confirm 등)가 떠 있으면 페이지가 멈춰 알림 허용 읽기도 답하지 않는다. 읽어 봐야 모르는 답이 되어
        // 라이브 앱으로 잘못 적히고 모르는 답 횟수만 늘므로, 묻기 전에 대화 상자로 건너뛰고 닫히는 대로 다음 주기에 다시 해 본다
        if self.dialog_open(&id) {
            let mut st = self.st.lock().unwrap();
            st.skip.insert(id.clone(), Skip::Dialog);
            st.retry_after.insert(id, now_ms() + TRANSIENT_RETRY_MS);
            return Some(crate::freeze::FreezeOutcome::Skipped(Skip::Dialog));
        }
        // 알림을 허용한 사이트는 페이지가 살아 있어야 알림을 띄울 수 있다
        let notify_deadline = std::time::Duration::from_millis(self.st.lock().unwrap().tuning.notify_deadline_ms);
        let granted = tokio::time::timeout(notify_deadline, self.notifications_granted(&id)).await;
        let hold = crate::focus::hold_for_unknown_notify(&mut self.st.lock().unwrap(), &id, granted.as_ref().ok().copied());
        if granted == Ok(crate::focus::NotifyCheck::Live) {
            self.st.lock().unwrap().skip.insert(id.clone(), Skip::LiveApp);
            return None;
        }
        // 제때 확인하지 못했다(허용 읽기나 웹 푸시 구독 조회가 느리거나 실패했다): 허용한 메신저일 수 있으니 이번에는 얼리지 않고 잠시 뒤 다시 묻는다.
        // 다만 잇달아 모르는 답이 `NOTIFY_UNKNOWN_CAP`번을 넘으면 더 미루지 않고 보통의 동결 경로로 간다(읽기가 계속 막히는 탭이 영영 안 얼지 않게)
        if hold {
            let mut st = self.st.lock().unwrap();
            st.skip.insert(id.clone(), Skip::LiveApp);
            st.retry_after.insert(id, now_ms() + TRANSIENT_RETRY_MS * 5);
            return None;
        }
        // 제한 시간은 동결 자리를 얻은 뒤부터 센다: 자리를 기다린 시간이 이 탭의 동결 시간을 깎지 않는다
        let deadline = std::time::Duration::from_millis(self.st.lock().unwrap().tuning.freeze_deadline_ms);
        let outcome = self.freeze_claimed_within(&id, job, Some(deadline)).await;
        crate::trace::log(format!("freeze {id}: {outcome:?}"));
        let mut st = self.st.lock().unwrap();
        match &outcome {
            FreezeOutcome::Frozen { .. } => {
                st.fails.remove(&id);
                st.notif_unknown.remove(&id);
            }
            // 곧 지나가는 이유(에이전트가 쓰는 중, 이동 중, 전송 중 등)는 실패가 아니다: 점점 길게 쉬지 않고, 상태가 바뀌는 대로 다음 주기에 다시 해 본다
            FreezeOutcome::Skipped(sk) if sk.transient() => {
                st.skip.insert(id.clone(), *sk);
                st.retry_after.insert(id, now_ms() + TRANSIENT_RETRY_MS);
            }
            other => {
                match other {
                    FreezeOutcome::Skipped(sk) => {
                        st.skip.insert(id.clone(), *sk);
                    }
                    // 실패도 이유로 남긴다(탭 목록의 `kept_alive_by`가 비어 "이유 없이 살아 있는" 탭으로 보이지 않게)
                    // 동결하는 사이 렌더러가 죽어 실패했으면 그 이유를 남긴다(`events::on_target_crashed`)
                    FreezeOutcome::Failed(_) => {
                        let crashed = st.tabs.get(&id).is_some_and(|t| t.crashed);
                        st.skip.insert(id.clone(), if crashed { Skip::Crashed } else { Skip::FreezeFailed });
                    }
                    FreezeOutcome::Frozen { .. } => {}
                }
                let n = st.fails.entry(id.clone()).or_default();
                *n += 1;
                let wait = retry_wait(*n);
                st.retry_after.insert(id, now_ms() + wait);
            }
        }
        Some(outcome)
    }

    /// 같은 탭의 동결은 한 번에 하나: 이미 동결 중이면 끝날 때까지 기다렸다가 맡는다. 돌려준 표가 사라질 때 놓는다.
    pub(crate) async fn claim_freeze(&self, id: &str) -> FreezeClaim<'_> {
        loop {
            if let Some(c) = self.try_claim_freeze(id) {
                return c;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// 이 탭을 동결하는 중이 아니면 맡는다.
    pub(crate) fn try_claim_freeze(&self, id: &str) -> Option<FreezeClaim<'_>> {
        self.st.lock().unwrap().freezing.insert(id.to_string()).then(|| FreezeClaim { inner: self, id: id.to_string() })
    }

    /// 이번 주기에 동결할 탭(메모리를 재고 라이브 앱 표시를 맞춘 뒤 `budget::plan`). 기다리는 일이 없다.
    pub(crate) fn plan_freezes(self: &Arc<Self>) -> crate::budget::Plan {
        let s = self.settings();
        let now = now_ms();
        let mem = self.sample_memory();
        self.refresh_live_flags();
        let inactive_since = self.inactive_since();
        {
            let mut st = self.st.lock().unwrap();
            let tabs = st.tabs.list();
            // 에이전트가 쓰는 중인 탭은 쉬는 시간이 지날 때까지, 방금 동결하지 못한 탭은 잠시 얼리지 않는다
            let busy: Vec<String> = st.busy.keys().filter(|id| st.busy_at(id, now)).cloned().collect();
            let mut held: HashSet<String> = st.retry_after.iter().filter(|(_, t)| **t > now).map(|(id, _)| id.clone()).collect();
            held.extend(st.freezing.iter().cloned());
            let leaving = st.freezing.clone();
            // 라이브 앱은 계획에서 빠지므로 이유를 여기서 남긴다(에이전트의 탭 목록이 보여 준다)
            for t in tabs.iter().filter(|t| t.live_app && !t.visible && !frozen_url::is_frozen(self.base(), &t.url)) {
                st.skip.insert(t.id.clone(), Skip::LiveApp);
            }
            for id in &busy {
                if tabs.iter().any(|t| &t.id == id && !t.visible && !frozen_url::is_frozen(self.base(), &t.url)) {
                    st.skip.insert(id.clone(), Skip::Busy);
                }
                held.insert(id.clone());
            }
            let still = crate::focus::still_tabs(&st.still, now, &s, inactive_since);
            let canvas: HashSet<String> = st.canvas_docs.iter().filter(|(id, l)| st.cur_loader.get(*id) == Some(*l)).map(|(id, _)| id.clone()).collect();
            // 아무도 보지 않는 에이전트 탭은 창의 보던 탭·바닥으로 지키지 않고 따로 계획한다(`unattended::plan`)
            let (agent_tabs, tabs): (Vec<_>, Vec<_>) = {
                let unattended = self.unattended.read().unwrap();
                tabs.into_iter().partition(|t| unattended.contains(&t.id))
            };
            // 편집기도 계획에서 빠지므로 이유를 여기서 남긴다
            for t in tabs.iter().filter(|t| !t.visible && !frozen_url::is_frozen(self.base(), &t.url)) {
                if let Some(sk) = crate::policy::editor_skip(t, &s, now, canvas.contains(&t.id)) {
                    st.skip.insert(t.id.clone(), sk);
                }
            }
            let i = crate::budget::Inputs {
                tabs: &tabs, now, settings: &s, base: self.base(), mem: mem.as_ref(), held: &held, leaving: &leaving, revived: &st.revived_at,
                inactive_since, still: &still, canvas: &canvas,
            };
            let mut over = st.over_since;
            let mut plan = crate::budget::plan(&i, &mut over);
            st.over_since = over;
            let used: HashMap<String, u64> = agent_tabs.iter().filter_map(|t| st.busy.get(&t.id).map(|l| (t.id.clone(), l.used))).collect();
            // 에이전트가 지금 일하는 탭과, 깨우면 같은 페이지로 돌아오지 않는 양식 전송(POST) 결과는 아무도 보지 않아도 얼리지 않는다
            let mut agent_held = held.clone();
            agent_held.extend(self.unattended_keep.read().unwrap().iter().cloned());
            agent_held.extend(agent_tabs.iter().filter(|t| crate::doc::is_post_now(&st, &t.id)).map(|t| t.id.clone()));
            let a = crate::unattended::Inputs {
                tabs: &agent_tabs, now, settings: &s, base: self.base(), mem: mem.as_ref(), user_bytes: plan.live_bytes, held: &agent_held, leaving: &leaving, used: &used,
                revived: &st.revived_at,
            };
            for id in crate::unattended::plan(&a) {
                // 자동 동결이므로 고를 때 본 마지막 활성 시각을 함께 적는다(`Plan::job`): 없으면 다녀간 탭으로 보여 얼리지 못한다
                if let Some(t) = agent_tabs.iter().find(|t| t.id == id) {
                    plan.picked.insert(id.clone(), t.last_active);
                }
                plan.freeze.push(id);
            }
            // 동결할 탭이 있거나 예산을 넘음·앱 떠남 상태가 바뀔 때만 남긴다(1초마다 쌓이지 않게)
            let changed = plan.over != st.last_plan.over || plan.deep != st.last_plan.deep;
            if changed || !plan.freeze.is_empty() {
                let mb = |b: u64| b / crate::footprint::MB;
                crate::trace::log(format!(
                    "budget: live {} MB of {} MB{}{}; freeze {:?}",
                    plan.live_bytes.map(|b| mb(b).to_string()).unwrap_or_else(|| "?".into()), mb(plan.budget_bytes),
                    if plan.over { " (over)" } else { "" }, if plan.deep { " (app away: deep freeze)" } else { "" },
                    plan.freeze.iter().map(|id| format!("{id}={}MB", st.mem.get(id).map(|b| mb(*b).to_string()).unwrap_or_else(|| "?".into()))).collect::<Vec<_>>()
                ));
            }
            st.last_plan = plan.clone();
            plan
        }
    }
}

/// 함께 돌 수 있는 동결 수.
pub(crate) const FREEZE_SLOTS: usize = 2;

/// 곧 지나가는 이유(`Skip::transient`)로 못 얼린 탭을 다시 해 보기까지: 늘 이만큼이다(점점 길어지지 않는다).
/// 값싼 확인에서 막힌 탭은 이 시간이 지나면 곧바로 다시 확인하고, 캡처까지 하고 나서 이동·활성이 드러난 탭이 한 주기에 몇 번씩 캡처하지 않게 하는 말미다.
pub(crate) const TRANSIENT_RETRY_MS: u64 = 1_000;

/// 동결하지 못한 탭을 다시 해 보기까지: 5초에서 실패할 때마다 두 배, 5분까지.
pub(crate) fn retry_wait(fails: u32) -> u64 {
    5_000u64.saturating_mul(1 << fails.saturating_sub(1).min(6)).min(300_000)
}

/// 동결 중인 탭 표(`Inner::claim_freeze`). 사라지면(끝남·시간 초과로 버려짐) 탭을 놓는다.
pub(crate) struct FreezeClaim<'a> {
    inner: &'a Inner,
    id: String,
}

impl Drop for FreezeClaim<'_> {
    fn drop(&mut self) {
        if let Ok(mut st) = self.inner.st.lock() {
            st.freezing.remove(&self.id);
            st.picked.remove(&self.id);
        }
    }
}

/// 되살리기가 이만큼 안에 끝났을 때만 도우미 창을 닫는다. 도우미 창은 앞에 열리므로 오래 걸렸으면 사용자가 그 창의 주소창에 무언가를 적고 있을 수 있다
/// (주소창에 적는 중인지는 알 수 없다). 되살리기는 보통 1초 안에 끝난다.
const HELPER_GRACE: std::time::Duration = std::time::Duration::from_secs(4);

/// 새 탭 페이지로 만든 탭에 불러온 주소가 들어서기를 기다리는 시간(`Controller::forget_new_tab_page_history`). 느린 사이트도 이 안에 첫 응답이 온다.
const NEW_TAB_HISTORY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// 새 탭 페이지로 만든 탭의 뒤로 가기 기록(`Page.getNavigationHistory`의 답)을 보고 정한다.
#[derive(Debug, PartialEq, Eq)]
enum NewTabHistory {
    /// 불러온 주소가 마지막 항목으로 들어섰고 앞 항목은 새 탭 페이지·빈 페이지뿐이다: 앞 항목을 지운다.
    Drop,
    /// 아직 새 탭 페이지다(주소를 불러오는 중): 다시 본다.
    Wait,
    /// 지울 것이 없거나(주소가 새 탭 페이지 없이 바로 들어섰다) 사용자가 다른 곳을 거쳤다: 그대로 둔다.
    Keep,
}

/// 뒤로 가기 기록(`Page.getNavigationHistory`의 답)에서 지금 항목의 주소.
fn current_history_url(h: &Value) -> Option<&str> {
    let i = h.get("currentIndex").and_then(Value::as_u64)? as usize;
    h.get("entries")?.as_array()?.get(i)?.get("url")?.as_str()
}

fn new_tab_page_history(h: &Value) -> NewTabHistory {
    let urls: Vec<&str> = h.get("entries").and_then(Value::as_array).map(|e| e.iter().map(|x| x.get("url").and_then(Value::as_str).unwrap_or("")).collect()).unwrap_or_default();
    let Some(current) = h.get("currentIndex").and_then(Value::as_u64).map(|i| i as usize).filter(|i| *i < urls.len()) else { return NewTabHistory::Wait };
    if crate::session::is_pristine(urls[current]) {
        return if urls.len() == 1 { NewTabHistory::Wait } else { NewTabHistory::Keep };
    }
    if current > 0 && current + 1 == urls.len() && urls[..current].iter().all(|u| crate::session::is_pristine(u)) { NewTabHistory::Drop } else { NewTabHistory::Keep }
}

/// 도우미 탭이 연 그대로인가: 되살리기가 곧 끝났고(`HELPER_GRACE`), 기록이 한 항목뿐이며(`entries`: 읽지 못했으면 None), 지금 주소가 새 탭 페이지다.
/// 하나라도 아니거나 모르면 사용자가 쓰기 시작한 것으로 보고 닫지 않는다(사용자가 하던 일을 닫는 것보다 빈 창이 남는 쪽이 낫다).
fn helper_untouched(elapsed: std::time::Duration, entries: Option<usize>, url: &str) -> bool {
    elapsed <= HELPER_GRACE && entries == Some(1) && crate::session::is_pristine(url) && url != "about:blank"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 새 탭 명령으로 만든 탭에 불러온 주소가 들어서면 앞의 새 탭 페이지 항목만 지운다. 아직 새 탭 페이지면 기다리고, 새 탭 페이지가 기록에 들지 않았거나
    /// 사용자가 다른 주소를 거쳤거나 뒤로 돌아갔으면 건드리지 않는다.
    #[test]
    fn only_a_new_tab_page_left_behind_the_opened_address_is_dropped() {
        let h = |current: u64, urls: &[&str]| json!({ "currentIndex": current, "entries": urls.iter().enumerate().map(|(i, u)| json!({ "id": i, "url": u })).collect::<Vec<_>>() });
        let ntp = "chrome://newtab/";
        assert_eq!(new_tab_page_history(&h(1, &[ntp, "https://a.test/"])), NewTabHistory::Drop);
        assert_eq!(new_tab_page_history(&h(2, &["about:blank", ntp, "https://a.test/"])), NewTabHistory::Drop);
        assert_eq!(new_tab_page_history(&h(0, &[ntp])), NewTabHistory::Wait, "still loading");
        assert_eq!(new_tab_page_history(&json!({})), NewTabHistory::Wait, "no answer yet");
        assert_eq!(new_tab_page_history(&h(0, &["https://a.test/"])), NewTabHistory::Keep, "the address replaced the new tab page before it committed");
        assert_eq!(new_tab_page_history(&h(2, &[ntp, "https://typed.test/", "https://a.test/"])), NewTabHistory::Keep, "the user went somewhere first");
        assert_eq!(new_tab_page_history(&h(0, &[ntp, "https://a.test/"])), NewTabHistory::Keep, "the user went back to the new tab page");
        assert_eq!(new_tab_page_history(&h(1, &[ntp, "https://a.test/", "https://b.test/"])), NewTabHistory::Keep, "there is forward history");
    }

    /// 되살리려고 연 도우미 창은 연 그대로인 새 탭 페이지일 때만 닫는다. 이동했거나, 기록이 늘었거나, 기록을 읽지 못했거나, 되살리기가 오래 걸렸으면 남긴다.
    #[test]
    fn the_restore_helper_is_closed_only_while_it_is_an_untouched_new_tab_page() {
        let ntp = crate::quiet_close::NEW_TAB_URL;
        assert!(helper_untouched(Duration::from_millis(600), Some(1), ntp));
        assert!(!helper_untouched(Duration::from_millis(600), Some(1), "https://example.com/"), "the user navigated somewhere");
        assert!(!helper_untouched(Duration::from_millis(600), Some(2), ntp), "the user went somewhere and came back");
        assert!(!helper_untouched(Duration::from_millis(600), None, ntp), "the history could not be read");
        assert!(!helper_untouched(Duration::from_secs(30), Some(1), ntp), "the restore took long; the user may be typing in the window");
    }

    /// 에이전트 동작 장부: 진행 중이거나 끝난 지 정한 시간 안이면 보이고, 지우면(조종권을 가져감) 취소되던 동작이 나중에 끝나도 다시 적히지 않는다.
    #[test]
    fn the_agent_ledger_counts_running_and_recent_actions_and_clearing_wins_over_late_ends() {
        let t0 = std::time::Instant::now();
        let grace = Duration::from_secs(8);
        let mut a = AgentActs::default();
        let e1 = a.begin("t");
        assert_eq!(a.recent(t0, grace), vec!["t".to_string()], "running");
        a.end("t", e1, None, t0);
        assert_eq!(a.recent(t0 + Duration::from_secs(7), grace), vec!["t".to_string()], "just ended");
        assert!(a.recent(t0 + Duration::from_secs(9), grace).is_empty(), "grace over");
        // 진행 중에 지우면 늦게 끝나도 적히지 않는다. 지운 뒤 새로 시작한 동작은 따로 센다
        let old = a.begin("t");
        a.clear(&["t".to_string()]);
        assert!(a.recent(t0, grace).is_empty());
        let new = a.begin("t");
        a.end("t", old, Some("t2"), t0);
        assert_eq!(a.recent(t0, grace), vec!["t".to_string()], "the old end neither stamps nor ends the new action");
        a.end("t", new, Some("t2"), t0);
        let mut r = a.recent(t0, grace);
        r.sort();
        assert_eq!(r, vec!["t".to_string(), "t2".to_string()], "the renamed tab is stamped too");
        // 오래된 항목은 버린다
        assert!(a.recent(t0 + Duration::from_secs(700), grace).is_empty() && a.keys().is_empty());
    }

    #[test]
    fn retries_back_off_up_to_five_minutes() {
        assert_eq!((retry_wait(1), retry_wait(2), retry_wait(3)), (5_000, 10_000, 20_000));
        assert_eq!(retry_wait(7), 300_000);
        assert_eq!(retry_wait(60), 300_000);
    }

    /// 쉬는 시간은 마지막으로 쓴 때부터 지금 설정으로 센다: 바꾸면 이미 쓴 탭에도 바로 적용되고, 붙든 기한은 따로 지킨다.
    #[test]
    fn the_idle_time_is_counted_from_the_last_use_with_the_current_setting() {
        let mut st = State { busy_idle_ms: 300_000, ..State::default() };
        st.busy.insert("T".into(), Lease { used: 1_000, floor: 1_000 });
        assert!(st.busy_at("T", 1_000 + 299_999) && !st.busy_at("T", 1_000 + 300_000));
        st.busy_idle_ms = 1_800_000;
        assert!(st.busy_at("T", 1_000 + 1_000_000), "lengthening applies to a tab already used");
        st.busy_idle_ms = 60_000;
        assert!(!st.busy_at("T", 1_000 + 60_000), "shortening applies to a tab already used");
        st.busy.insert("T".into(), Lease { used: 1_000, floor: 1_000 + 600_000 });
        assert!(st.busy_at("T", 1_000 + 599_999) && !st.busy_at("T", 1_000 + 600_000), "a hold outlasts the idle time");
        assert!(!st.busy_at("other", 0));
    }

    /// 다시 쓸 때 준 짧은 하한은 앞서 정한 더 늦은 기한(붙들기)을 앞당기지 않는다. 앞선 기록 없이 부르면(붙들기를 바꾸거나 풀 때) 기한이 바뀐다.
    #[test]
    fn a_shorter_minimum_does_not_cut_an_earlier_longer_hold_short() {
        let mut st = State { busy_idle_ms: 1_000, ..State::default() };
        let hold = Lease::renewed(None, 1_000, 300_000);
        st.busy.insert("T".into(), hold);
        // 조종권을 기다리는 동안의 10초
        st.busy.insert("T".into(), Lease::renewed(Some(hold), 2_000, 10_000));
        assert!(st.busy_at("T", 2_000 + 60_000), "a later 10 s minimum shortened a 5-minute hold");
        assert_eq!(st.busy["T"].used, 2_000, "the idle time counts from the last use");
        // 더 늦은 하한은 기한을 미룬다
        let later = Lease::renewed(Some(st.busy["T"]), 3_000, 600_000);
        assert_eq!(later.floor, 603_000);
        // 풀기: 앞선 기록 없이 0 → 쉬는 시간만 남는다
        st.busy.insert("T".into(), Lease::renewed(None, 4_000, 0));
        assert!(st.busy_at("T", 4_999) && !st.busy_at("T", 5_000));
    }

    /// 설정을 저장하기 전에 읽은 쉬는 시간(낡은 값)이 저장 뒤에 알린 값보다 늦게 도착해도 새 값을 덮지 못한다.
    #[test]
    fn a_stale_idle_time_read_before_a_save_does_not_overwrite_the_saved_one() {
        let mut st = State::default();
        // 에이전트 호출이 번호 1을 받고 60초를 읽는다 → 그 사이 설정 화면이 300초를 저장하고 번호 2로 알린다 → 호출이 늦게 60초를 알린다
        assert!(st.apply_busy_idle(300_000, 2));
        assert!(!st.apply_busy_idle(60_000, 1), "a value read before the save was applied");
        assert_eq!(st.busy_idle_ms, 300_000);
        assert!(!st.apply_busy_idle(60_000, 2), "the same ticket twice");
        assert!(st.apply_busy_idle(60_000, 3) && st.busy_idle_ms == 60_000, "a later ticket applies");
    }
}
