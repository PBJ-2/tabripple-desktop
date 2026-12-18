//! 되살림 덮개: 동결 화면(복사본)이 진짜 페이지로 바뀌는 순간을 사용자가 알아채지 못하게 하고, 그 사이에 한 입력을 잃지 않는다.
//!
//! 왜 보였나: 복사본에서 `location.replace(원래 주소)`로 가면 새 문서의 첫 그림은 맨 위(스크롤 0)에서 시작하고, 저장 위치로 가는 것은 그 뒤에 일어난다.
//! 그래서 복사본이 보이다가 한 번 맨 위 화면이 비치고 다시 제자리로 튀었다. 크로미움이 새 문서의 첫 그림까지 앞 화면을 붙들어 주어도(`page::call_top_from_frozen`)
//! 그 첫 그림 자체가 제자리가 아니다. 또 이동이 커밋된 뒤에는 입력이 새 문서로 가서 복사본에 한 눌림·스크롤이 사라졌다.
//!
//! 어떻게 막나: 이동하기 직전에 복사본이 보여 주던 화면을 찍어(JPEG) 새 문서 스크립트(`Page.addScriptToEvaluateOnNewDocument`, 격리 세계)에 실어 둔다.
//! 새 문서가 만들어지는 즉시 그 스크립트가 뷰포트를 덮는 캔버스(닫힌 shadow root, 최상위 z-index)에 그림을 그려 첫 그림부터 복사본과 같은 화면이 나오게 한다.
//! 캔버스는 비트맵 디코드(`createImageBitmap`)로 그리므로 사이트의 CSP(`img-src` 등)에 걸리지 않는다. 덮개 아래에서 컨트롤러가 저장 위치로 맞추고
//! (`revive::restore_scroll`), 위치가 자리 잡고 문서가 다 불러와지면 덮개를 걷는다(`finish_cover`). 덮개가 떠 있는 동안 사용자의 입력은 덮개가 받아 컨트롤러에 알린다.
//!
//! 입력은 복사본 단계(이동이 커밋되기 전, `COPY_REC`)와 덮개 단계(`COVER_SCRIPT`) 모두 바인딩 `__trIn`으로 컨트롤러에 온다:
//! - 스크롤: 복사본에서는 복사본이 스스로 스크롤하고(컨트롤러가 위치를 따라간다), 덮개에서는 휠·이동 키를 모아 두었다가 덮개를 걷기 전에 페이지에 더한다.
//! - 눌림: 동결 때 적어 둔 눌러 볼 수 있는 것들(`controls`)에서 어느 것이었는지 가려 두고, 되살린 페이지가 자리 잡으면 덮개 아래에서 같은 것을 찾아 확신이 있을 때만
//!   누른다(`replay_round`). 덮개는 비켜서지도 입력을 흘려보내지도 않는다: 누를 것은 한 번의 동기 평가 안에서만 덮개를 빼고 찾고(`see_through`), 누르기는
//!   페이지 안에서 그 요소에 사용자 활성화와 함께 포인터·마우스 이벤트를 보낸다(`REPLAY_PRESS`). 그동안 사용자의 진짜 입력은 모두 덮개가 받는다.
//!   그 눌림이 이 탭을 다른 문서로 옮기면 덮개는 그 문서가 들어설 때 옛 문서와 함께 사라진다: 사용자는 복사본의 화면 다음에 곧바로 그 문서를 본다.
//!   옮기지 않으면(같은 문서 안의 일, 새 탭, 내려받기·204) 그 뒤에 덮개를 걷는다. 들어서지 않고 오래 걸리면 감시 시간(`WATCHDOG`)에 걷어 되살린 페이지를 보인다.
//!   다시 누르는 동안과 다음 문서를 기다리는 동안에도 입력 받을 자리(`Phase::Replay`)는 덮개가 실제로 걷히거나 사라질 때까지 남는다: 그 사이 덮개 위의 눌림은
//!   줄 서서 앞의 것이 끝난 뒤 같은 길로 누르고(다른 문서가 들어서면 버린다: `cover_left`), 친 글자는 쳐 둔 글자에 더한다.
//! - 링크 눌림(`copy_link`)도 덮개 아래에서 누른다: 그동안 덮개를 붙들고(`hold_cover`) 이 탭을 옮기는 눌림이면 다음 문서가 들어설 때까지 둔다(`release_cover`).
//! - 글자: 방금 글자 칸을 눌렀다면 쳐 둔 글자를 모았다가 그 칸이 같고 비어 있을 때만 넣는다(`controls::TypeBuf`). 덮개는 수정 키와 함께 친 키·붙여넣기·
//!   잘라내기·입력 이벤트·끌어 놓기도 막는다: 숨은 페이지의 초점 칸이 덮개 아래에서 바뀌지 않는다.
//! - 덮개 위의 스크롤은 덮개 아래의 문서가 되살린 그 문서일 때만 더한다(`scroll_source`): 그 사이 다른 문서가 들어섰으면 버린다.
use crate::cdp::Event;
use crate::controller::Inner;
use crate::controls::{self, Control, Kind, TypeBuf, Verdict};
use crate::util::{new_id, now_ms};
use crate::{frozen_url, js, page};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::Receiver;

/// 컨트롤러가 입력을 받는 바인딩 이름(격리 세계에만 놓인다).
pub(crate) const BINDING: &str = "__trIn";
/// 덮개 스크립트가 유효한 시간: 이 안에 만들어진 첫 문서에서만 덮개를 올린다.
const SCRIPT_TTL_MS: u64 = 25_000;
/// 복사본 그림이 다 불러와지길 기다리는 최대 시간.
const IMAGES_WAIT: Duration = Duration::from_millis(1200);
/// 위치가 이만큼 그대로이면(그리고 문서가 다 불러와졌으면) 덮개를 걷는다.
pub(crate) const STABLE: Duration = Duration::from_millis(250);
/// 이동이 커밋된 뒤 이 시간이 지나면 덮개를 걷는다(끝내 자리 잡지 못하는 페이지).
pub(crate) const CAP: Duration = Duration::from_millis(4000);
/// 덮개가 어떤 일이 있어도 사라지는 시간(커밋이 오지 않는 이동·응답 없는 페이지). 덮개 아래에서 누른 것의 다음 문서도 이만큼까지만 기다린다.
pub(crate) const WATCHDOG: Duration = Duration::from_secs(20);
/// 덮개 아래에서 다시 누른 단추가 다른 문서로의 이동을 시작하기를 기다리는 시간(마지막 눌림 뒤). 넘기면 이 페이지에 남는 눌림으로 보고 덮개를 걷는다.
const REPLAY_NAV_START: Duration = Duration::from_millis(500);
/// 이 시간(ms)보다 오래된 눌림은 버린다(사용자가 이미 다른 데를 보고 있을 수 있다).
const CLICK_TTL_MS: u64 = 10_000;
/// 덮개 아래에서 다시 누를 컨트롤이 아직 그려지지 않았으면 문서를 다 읽은 뒤 이만큼 더 찾는다(늦게 그리는 메뉴). 다 합쳐 `LATE_CONTROL_MAX`까지.
const LATE_CONTROL: Duration = Duration::from_millis(1500);
const LATE_CONTROL_MAX: Duration = Duration::from_secs(5);
/// 덮개가 페이지 안에서 스스로 사라지는 시간(문서가 만들어진 때부터). 컨트롤러가 덮개를 잊거나 죽어도 입력을 영영 가로채지 않게 한다. 감시견(`WATCHDOG`)보다 길다.
const PAGE_HARD_MS: u64 = 25_000;

/// 덮개가 페이지 안에서 스스로 사라지는 시간. 시험은 `TR_COVER_HARD_MS`로 줄여 본다.
fn page_hard_ms() -> u64 {
    std::env::var("TR_COVER_HARD_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(PAGE_HARD_MS)
}
/// 복사본이 스크롤 중이면 이 시간(ms) 가만해질 때까지 기다렸다 찍는다.
const SCROLL_QUIET_MS: u64 = 220;
/// 복사본의 글자 칸에 글자를 치는 중이면 이 시간(ms) 키가 멎을 때까지 기다렸다 이동한다. 이동이 커밋되는 사이(십수 ms)에 친 키는
/// 브라우저가 어느 문서에도 주지 않아(실측) 옮길 글자의 가운데가 빠진다("hello" → "helo").
const KEY_QUIET_MS: u64 = 150;
/// 쉬지 않고 치는 동안 이동을 미루는 최대 시간(ms). 이 뒤에 친 키는 덮개가 받는다.
const KEY_WAIT_MAX_MS: u64 = 1500;
/// 복사본 화면을 찍다 거절당하면 다시 해 보는 횟수(120ms 간격).
const SHOT_TRIES: usize = 8;
/// 덮개 화면 찍기에 쓰는 시간의 합(차례를 기다리는 시간·다시 해 보는 시간 포함). 넘기면 덮개 없이 이동한다.
const SHOT_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
    /// 복사본을 보는 중(아직 이동하지 않았다). 입력만 모은다.
    Armed,
    /// 이동을 보냈다. 덮개 스크립트가 걸려 있고 새 문서를 기다린다.
    Pending,
    /// 새 문서가 떴고 덮개가 올라가 있다.
    Up,
    /// 덮개 아래에서 눌림을 다시 누르고, 그것이 옮기는 다음 문서를 기다리고, 덮개를 걷는 중이다(`finish_cover`). 덮개가 떠 있어 입력은 계속 받는다.
    Replay,
    /// 덮개가 사라졌거나 버려졌다.
    Done,
}

/// 덮개 아래에서 컨트롤 하나를 누른 동안: 그 컨트롤의 순번과, 누르기(`REPLAY_PRESS`)가 이벤트를 보내기 시작한 때부터 돌아온 때까지의 페이지 시각(ms).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pressing {
    pub ci: usize,
    pub from: f64,
    pub to: f64,
}

impl Pressing {
    /// 페이지 시각 `ts`에 덮개 위에서 컨트롤 `i`를 누른 것이 이 누르기와 같은 눌림인가: 같은 컨트롤이고 누르기가 도는 동안 누른 것이다.
    /// 시각을 모르는 눌림(0)은 합치지 않는다.
    fn merges(&self, i: usize, ts: f64) -> bool {
        self.ci == i && ts > 0.0 && ts >= self.from && ts <= self.to
    }
}

pub(crate) struct Cover {
    /// 이 입력을 받는 복사본 id(탭이 다른 복사본을 보게 되면 이 칸은 낡은 것이다).
    pub copy: String,
    pub token: String,
    pub script: Option<String>,
    pub orig: String,
    pub controls: Vec<Control>,
    /// `controls` 앞쪽의 동결 때 적은 것의 수. 그 뒤는 눌림마다 더한 것(요약 줄·누른 자리의 모습)이라 좌표로 맞춰 보지 않는다(`Cover::hit`).
    pub recorded: usize,
    /// 덮개가 보여 주는(복사본이 찍힌) 뷰포트 왼쪽 위의 문서 좌표.
    pub sx: i64,
    pub sy: i64,
    /// Origin of the pixels shown on the cover, independent of the native scroll destination.
    pub hit_origin: (f64, f64),
    // Viewport bounds, capture origin and uniform CSS corner radius of each layer.
    hit_pins: Vec<[f64; 7]>,
    /// 되살린 페이지가 서야 할 자리: 복사본에서 사용자가 마지막으로 스크롤한 자리.
    pub target: (i64, i64),
    pub phase: Phase,
    /// (눌린 것의 순번, 시각 ms, 그 눌림이 일어난 페이지 시각 ms: `performance.timeOrigin + event.timeStamp`, 모르면 0,
    /// 그 상자 안에서 누른 자리: 왼쪽 위에서 너비·높이에 대한 비율, 모르면 None, 그 자리에 있던 것: 모르면 None). 연달아 같은 것을 누른 것은 하나로 센다.
    pub clicks: Vec<(usize, u64, f64, Option<(f64, f64)>, Option<controls::Hit>)>,
    /// 마지막으로 누른 것이 글자 칸이면 그 순번.
    pub focus: Option<usize>,
    pub typed: TypeBuf,
    /// 복사본(덮개)에서 친 키를 되살린 페이지로 옮기지 못하게 된 때의 `clicks` 수: 글자를 친 뒤 다른 데를 눌러 버려졌다, 비밀 칸에 쳤다,
    /// 칸을 누르지 않고 글자·Tab·Enter·Esc·입력기 조합을 쳤다(`Cover::key`). 이 순번부터의 눌림은 도착하지 않은 입력을 딛고 한 것이라
    /// 하나도 누르지 않는다(`controls::decide`).
    pub typing_lost_at: Option<usize>,
    /// 글자 칸 없이 친 키(사이트 단축키·Tab·Esc …)와 그때의 `clicks` 수. 그 뒤에 누른 것이 없으면 되살린 페이지에 진짜 키로 차례대로 한 번 누른다
    /// (`Inner::replay_loose_keys`). 복사본이 스크롤로 받은 키(스페이스·이동 키)와 ⌘·Ctrl 단축키는 넣지 않는다(두 번 하거나 브라우저의 것이다).
    pub loose_keys: Vec<(LiveKey, usize)>,
    /// 동결 때 적은 최상위 문서의 iframe 상자들(`store::FrameRect`). 복사본에는 다른 사이트 프레임 안의 것이 적혀 있지 않다.
    pub frames: Vec<crate::store::FrameRect>,
    /// 복사본(덮개)에서 iframe 상자 안을 누른 것: (`frames` 순번, 누른 문서 좌표 x, y, 그때의 `clicks` 수). 되살린 페이지의 같은 프레임 같은 자리에
    /// 진짜 눌림으로 한 번 보낸다(`Inner::replay_frame_click`).
    pub frame_click: Option<(usize, f64, f64, usize)>,
    /// Page keys belong to the controller: it knows whether a field owns the input.
    pub key_scroll: i64,
    key_x: i64,
    // Last absolute vertical command (End vs Home, sequence). Later deltas start there.
    key_edge: Option<(bool, u64)>,
    pub viewport_h: i64,
    pub last_scroll_ms: u64,
    /// 복사본에서 글자 칸으로 옮길 키를 마지막으로 받은 시각(ms).
    pub last_key_ms: u64,
    pub up_at: Option<std::time::Instant>,
    /// 양식 전송(POST) 결과의 복사본을 GET으로 되살리는 중이다: 오류 응답이면 덮개를 걷지 않고 복사본으로 돌아간다(`revive::post_get_watch`).
    pub post: bool,
    /// 복사본의 끝에서 휠로 밀어 되살린 그 휠: (뷰포트 x, y, 민 거리 dx, dy). 되살린 페이지에서 그 자리 밑의 안쪽 스크롤 칸을 그만큼 스크롤한다(`scroll_pane`).
    pub pane: Option<(f64, f64, f64, f64)>,
    /// 동결 때 적은 안쪽 스크롤 칸들(`Fidelity::panes`와 같은 순서).
    pub panes: Vec<crate::store::Pane>,
    /// 이미지 복사본의 안쪽 칸 위에서 굴려 되살린 휠: (칸 순번, 민 거리 dx, dy). 되살린 페이지에서 그 칸을 그만큼 스크롤한다.
    /// 되살리는 동안(이동을 보낸 뒤, 덮개 위) 더 굴린 휠도 그 칸의 것으로 더한다(`scroll_pane_by_selector`).
    pub pane_wheel: Option<(usize, f64, f64)>,
    /// 복사본에서 받은 사용자 입력(눌림·되살리는 키)이 일어난 가장 늦은 시각(복사본 문서가 잰 ms: `performance.timeOrigin + event.timeStamp`).
    /// 기다렸다 보낸 눌림이 그보다 앞선 것이면 늦은 알림이다(`outdated`).
    pub last_copy_in_ts: f64,
    /// 덮개가 HTML 복사본의 화면을 보여 준다(`prepare_cover`가 찍을 때 본다). 그 위의 눌림은 좌표로 컨트롤을 맞춰 보지 않는다.
    pub html: bool,
    /// 복사본의 링크 사각형(동결 때 적은 `target`·`rel`·`referrerpolicy`). 되살린 뒤에는 복사본을 지우므로 덮개 위에서 누른 링크의 속성은 여기서 본다(`copy_link`).
    pub links: Vec<crate::store::LinkRect>,
    /// 덮개 아래에서 누르는 중인 링크 눌림의 수(`hold_cover`). 0이 아니면 되살린 페이지가 자리 잡아도 걷지 않는다: 그 눌림이 이 탭을 옮기면
    /// 다음 문서가 들어설 때까지 복사본의 화면을 둔다(`release_cover`가 마지막 것을 놓을 때 걷는다).
    pub hold: u32,
    /// 되살린 페이지의 위치 맞추기(`revive::restore_scroll`)가 끝났는데 붙들려 있어(`hold`) 걷지 않았다: 놓는 쪽(`release_cover`)이 걷는다.
    pub settled: bool,
    /// `clicks` 가운데 덮개 아래에서 이미 다시 눌렀거나(누르지 않기로) 한 것의 수. 그 뒤의 것은 다시 누르는 동안 덮개 위에서 더 누른 것이다.
    pub replayed: usize,
    /// 덮개 아래에서 마지막으로 누른 컨트롤과 그 누르기가 페이지에서 돈 동안(`REPLAY_PRESS`가 잰 페이지 시각). 그동안 덮개 위에서 같은 것을 또 누른 것은
    /// 같은 눌림으로 본다(처리기가 페이지를 붙잡아 덮개는 아직 복사본의 화면이고, 눌러도 아무 일이 없어 보여 다시 누른 것이다). 누르기가 끝난 뒤에 누른 것은 새 눌림이다.
    pub pressing: Option<Pressing>,
    /// 다시 누르는 동안(`Phase::Replay`) 덮개 위에서 누른 사이트 링크: 앞의 눌림이 끝난 뒤 덮개를 붙든 채 `copy_link`로 누른다.
    pub later_links: Vec<crate::copy_link::LinkClick>,
    /// 덮개가 올라간 문서(되살린 문서)의 로더 id. 덮개 위의 스크롤을 더하기 전에 지금 문서가 그 문서인지 본다(`scroll_source`).
    pub loader: Option<String>,
    /// 덮개 아래에서 글자 칸(`controls` 순번)에 이미 넣은 편집과 그 뒤의 칸 값. 그 뒤에 더 친 것은 그 칸이 이 값 그대로일 때만 이어 넣는다.
    pub inserted: Option<(usize, Vec<controls::Edit>, String)>,
    /// 쳐 둔 글자 뒤의 엔터를 되살린 페이지에서 눌렀다(두 번 누르지 않는다).
    pub entered: bool,
}

impl Cover {
    pub(crate) fn new(copy: String, orig: String, controls: Vec<Control>) -> Cover {
        Cover {
            copy,
            token: String::new(),
            script: None,
            orig,
            recorded: controls.len(),
            controls,
            sx: 0,
            sy: 0,
            hit_origin: (0.0, 0.0),
            hit_pins: Vec::new(),
            target: (0, 0),
            phase: Phase::Armed,
            clicks: Vec::new(),
            focus: None,
            typed: TypeBuf::default(),
            typing_lost_at: None,
            loose_keys: Vec::new(),
            frames: Vec::new(),
            frame_click: None,
            key_scroll: 0,
            key_x: 0,
            key_edge: None,
            viewport_h: 800,
            last_scroll_ms: 0,
            last_key_ms: 0,
            up_at: None,
            post: false,
            pane: None,
            panes: Vec::new(),
            pane_wheel: None,
            last_copy_in_ts: 0.0,
            html: false,
            links: Vec::new(),
            hold: 0,
            settled: false,
            replayed: 0,
            pressing: None,
            later_links: Vec::new(),
            loader: None,
            inserted: None,
            entered: false,
        }
    }

    /// 복사본의 안쪽 칸 `i` 위에서 굴린 휠(`pane`)을 더한다. 되살리기 시작해야 하면(이 칸 위의 첫 휠이고 아직 복사본을 보는 중이다) true.
    /// 되살리는 동안(이동을 보내기 전후) 같은 칸 위에서 더 굴린 휠은 앞의 것에 더한다(덮어쓰지 않는다). 한 번 되살릴 때 휠을 이어 주는 칸은 하나다:
    /// 다른 칸 위의 휠은 버린다(그 칸은 되살린 뒤 사용자가 직접 굴린다).
    /// 다른 입력(글자·눌림)으로 되살리기 시작해 덮개 스크립트가 칸 없이 걸린 뒤(`Pending`인데 걸쇠가 없다)의 칸 위 휠은 페이지 스크롤로 센다:
    /// 덮개 위에서 그 자리의 휠도 페이지 스크롤이니, 한 동작이 칸과 페이지로 갈리지 않게 한다(복사본은 그 휠을 막았으니 덮개를 걷을 때 페이지에 더한다).
    pub(crate) fn add_pane_wheel(&mut self, i: usize, dx: f64, dy: f64) -> bool {
        if !matches!(self.phase, Phase::Armed | Phase::Pending) {
            return false;
        }
        if self.phase == Phase::Pending && self.pane_wheel.is_none() {
            self.key_scroll += dy.round() as i64;
            return false;
        }
        match self.pane_wheel {
            None => {
                self.pane_wheel = Some((i, dx, dy));
                self.phase == Phase::Armed
            }
            Some((j, x, y)) if j == i => {
                self.pane_wheel = Some((i, x + dx, y + dy));
                false
            }
            Some(_) => false,
        }
    }

    /// 동결 때 적은 컨트롤 `i`를 눌렀다: 글자 칸이면 초점을 두고(아니면 버린다) 쳐 둔 글자는 비우며, 되살린 페이지에서 되풀이할 눌림으로 적는다.
    /// 같은 것을 곧바로 다시 누른 것(더블클릭)과, 덮개 아래에서 그것을 누르는 동안 덮개 위에서 또 누른 것(`pressing`: 페이지 시각 `ts`로 가린다)은 하나로 센다.
    /// 누르기가 끝난 뒤에 누른 것은 새 눌림이다(수량 더하기 단추를 거푸 누른 것). 아직 다시 누르지 않은 눌림은 다섯까지만 둔다.
    fn press_at(&mut self, i: usize, now: u64, ts: f64) {
        self.press_at_point(i, now, ts, None, None);
    }

    /// `press_at`과 같고, 그 상자 안에서 누른 자리(`frac`: 왼쪽 위에서 너비·높이에 대한 비율)와 그 자리에 있던 것(`hit`)을 함께 적는다:
    /// 되살린 페이지에서도 그 자리를 누르되, 그 자리에 같은 것이 있을 때만 누른다(`controls::PREPARE_CLICK`).
    fn press_at_point(&mut self, i: usize, now: u64, ts: f64, frac: Option<(f64, f64)>, hit: Option<controls::Hit>) {
        self.drop_typed();
        self.focus = self.controls.get(i).filter(|x| x.k == Kind::Text).map(|_| i);
        let again = self.clicks.last().is_some_and(|(j, t, ..)| *j == i && now.saturating_sub(*t) < 600);
        let pressing = self.pressing.is_some_and(|p| p.merges(i, ts));
        if pressing {
            crate::trace::log("cover: a click on the control being replayed under the cover: taken as the same click");
        } else if again {
            crate::trace::log("cover: a click on the control just clicked: taken as the same click");
        } else if self.clicks.len().saturating_sub(self.replayed) >= 5 {
            crate::trace::log("cover: click not replayed: five clicks already wait");
        } else {
            self.clicks.push((i, now, ts, frac, hit));
        }
    }

    /// 문서 좌표 (x, y)를 품은 iframe 상자를 누른 것으로 적는다(그 안의 것은 복사본이 모른다). 그런 상자가 없으면 false.
    fn frame_press(&mut self, x: f64, y: f64) -> bool {
        let Some(i) = self.frames.iter().position(|f| (f.x..=f.x + f.w).contains(&x) && (f.y..=f.y + f.h).contains(&y)) else { return false };
        self.drop_typed();
        crate::trace::log(format!("cover: a click inside a frame ({}) on the copy: pressing the same spot of that frame after the revive", self.frames[i].src));
        self.frame_click = Some((i, x, y, self.clicks.len()));
        true
    }

    /// 문서 좌표 (x, y)를 덮은 동결 때 적은 컨트롤. 앞서 눌러 더한 모습(`Spot`)은 그 글자 상자일 뿐이라 그 자리의 적은 컨트롤을 가리지 않는다.
    fn hit(&self, x: f64, y: f64) -> Option<usize> {
        controls::hit(&self.controls[..self.recorded], x, y)
    }

    fn cover_point(&self, x: f64, y: f64) -> Option<(f64, f64, Option<[f64; 4]>)> {
        if self.html { return None; }
        let mut pins = self.hit_pins.iter().copied().filter(|&[l, t, w, h, ..]| (l..l + w).contains(&x) && (t..t + h).contains(&y));
        match pins.next() {
            None => Some((x + self.hit_origin.0, y + self.hit_origin.1, None)),
            Some([l, t, w, h, px, py, radius]) if pins.next().is_none() => {
                // A clipped corner shows another plane. Never substitute the pin's
                // control or guess the underlying target at a blended edge.
                let r = radius.min(w / 2.0).min(h / 2.0);
                let dx = (r - (x - l).min(l + w - x)).max(0.0);
                let dy = (r - (y - t).min(t + h - y)).max(0.0);
                if dx > 0.0 && dy > 0.0 && dx.hypot(dy) + 1.0 >= r { return None; }
                Some((px + x - l, py + y - t, Some([px, py, w, h])))
            }
            _ => None,
        }
    }

    /// 동결 때 적지 못한 것(`controls::summary_from_copy`)을 컨트롤 목록 끝에 더하고 그 순번을 돌려준다. 같은 요약 줄(태그·구조 경로·이름이 같다)이 이미 있으면
    /// 그 순번이다(빠르게 두 번 누른 것은 `press_at`이 한 번으로 본다). 동결 때 적은 것의 순번은 바뀌지 않는다. 더한 것이 많으면(20) 더하지 않는다
    /// 복사본에서 누른 것의 모습(`controls::spot_from_copy`)도 같은 길로 더한다: 모습이 꼭 같은 것만 같은 순번이다(이름이 같은 다른 자리의 것은 다른 것이다).
    fn add_control(&mut self, x: Control) -> Option<usize> {
        let same = |c: &Control| match (&c.spot, &x.spot) {
            (None, None) => c.tag == x.tag && c.path == x.path && c.name == x.name,
            (a, b) => a == b,
        };
        if let Some(i) = self.controls.iter().position(same) {
            return Some(i);
        }
        if self.controls.len() >= controls::MAX_CONTROLS + 20 {
            return None;
        }
        self.controls.push(x);
        Some(self.controls.len() - 1)
    }

    /// 페이지 시각을 모르는 눌림(시험용).
    #[cfg(test)]
    fn press(&mut self, i: usize, now: u64) {
        self.press_at(i, now, 0.0);
    }

    /// 덮개 아래에서 컨트롤을 눌렀다(`p`). 그 눌림이 끝나기 전에 받아 이미 줄 세운 같은 컨트롤의 눌림 가운데 누르는 동안 누른 것(`Pressing::merges`)을 거둔다:
    /// 누르기가 돌아온 알림과 그동안의 덮개 눌림 알림은 어느 것이 먼저 닿을지 모른다.
    fn pressed(&mut self, p: Pressing) {
        self.pressing = Some(p);
        let mut k = self.replayed;
        while k < self.clicks.len() {
            let (j, _, ts, ..) = self.clicks[k];
            if p.merges(j, ts) {
                crate::trace::log("cover: a click on the control being replayed under the cover: taken as the same click");
                self.clicks.remove(k);
                if let Some(a) = self.typing_lost_at.as_mut().filter(|a| **a > k) {
                    *a -= 1;
                }
            } else {
                k += 1;
            }
        }
    }

    /// 초점을 버리고 쳐 둔 글자를 비운다(사용자가 그 칸을 떠났다). 친 것이 있었으면 옮기지 못한 것으로 적어 둔다(`typing_lost_at`).
    fn drop_typed(&mut self) {
        if self.typed.touched() {
            self.lost_typing();
        }
        self.focus = None;
        self.typed.clear();
        self.inserted = None;
        self.entered = false;
    }

    /// 복사본에서 친 키를 되살린 페이지로 옮기지 못하게 됐다: 이제부터 적는 눌림은 그 키가 닿지 않은 페이지 위의 것이다.
    fn lost_typing(&mut self) {
        self.typing_lost_at.get_or_insert(self.clicks.len());
    }

    #[cfg(test)]
    fn key(&mut self, key: &str, is_copy: bool, shift: bool, now: u64) {
        self.key_at(&In { key: key.into(), shift, n: now, ..Default::default() }, is_copy, now);
    }

    /// 복사본(`is_copy`) 또는 덮개에서 친 키 하나. 누른 글자 칸(비밀 칸이 아니다)이 있으면 그 칸에 옮길 글자로 모은다(`TypeBuf`).
    /// 칸에 친 이동 키와 편집이 아닌 단축키(복사·전체 선택)는 칸을 바꾸지 않으니 그 칸을 떠나도 잃은 것이 없다(`TypeBuf::edits`).
    /// 그 밖에 페이지가 받아야 했던 키는 옮기지 못한 입력으로 적는다(`lost_typing`): 비밀 칸에 친 글자, 칸을 누르지 않고 친 글자·Tab·Enter·Esc·
    /// 지우기·편집 단축키·입력기 조합(Tab으로 칸을 옮겨 친 글자, 페이지가 스스로 초점을 둔 칸에 친 글자 …). 복사본이 스스로 처리하는 키
    /// (스크롤하는 이동 키·스페이스)와 키가 아닌 것(수정 키·잠금 키·F 키·브라우저 단축키)은 세지 않는다.
    fn key_at(&mut self, ev: &In, is_copy: bool, now: u64) {
        let key = ev.key.as_str();
        match self.focus.and_then(|i| self.controls.get(i)).map(|x| x.sens || x.itype == "password") {
            Some(false) => {
                // 엔터 뒤에 친 키는 엔터가 연 다음 화면(또는 바뀐 칸)의 것이다: 옮기지 않는다
                if self.typed.entered() && TypeBuf::edits(key) {
                    self.lost_typing();
                }
                self.typed.push_key_shifted(key, ev.shift);
                if is_copy {
                    self.last_key_ms = now;
                }
            }
            // 비밀 칸에 친 글자는 옮기지 않는다(칸을 바꾸지 않는 이동 키·복사 같은 단축키는 세지 않는다)
            Some(true) => {
                if TypeBuf::edits(key) {
                    self.lost_typing();
                }
            }
            None => {
                if !is_copy {
                    let height = if ev.vh > 0 { ev.vh } else { self.viewport_h };
                    let page = (height as f64 * 0.875).round() as i64;
                    match key {
                        "Home" | "End" => {
                            // Discard only vertical input through this key, including earlier wheels.
                            self.key_edge = Some((key == "End", ev.n));
                            self.key_scroll = -(ev.dy.round() as i64);
                        }
                        "PageDown" => self.key_scroll += page,
                        "PageUp" => self.key_scroll -= page,
                        " " => self.key_scroll += if ev.shift { -page } else { page },
                        "ArrowDown" => self.key_scroll += 40,
                        "ArrowUp" => self.key_scroll -= 40,
                        "ArrowRight" => self.key_x += 40,
                        "ArrowLeft" => self.key_x -= 40,
                        _ => {}
                    }
                }
                if key_is_page_input(key) {
                    self.lost_typing();
                }
                if key_revives(key) {
                    if let Some(k) = LiveKey::from_key(key, ev.shift) {
                        if self.loose_keys.len() < 20 {
                            self.loose_keys.push((k, self.clicks.len()));
                        }
                    }
                }
            }
        }
    }

    /// 복사본(`is_copy`) 또는 덮개의 보이지 않는 입력 칸이 받은 입력기의 글: 확정한 글(`commit`: `compositionend`, 키 없이 들어온 글자)이나
    /// 조합 중인 글(`compositionupdate`). 누른 글자 칸(비밀 칸이 아니다)이 있으면 쳐 둔 글자에 더한다. 그 밖이면 옮기지 못한 입력이다.
    pub(crate) fn ime(&mut self, commit: bool, data: &str, is_copy: bool, now: u64) {
        match self.focus.and_then(|i| self.controls.get(i)).map(|x| x.sens || x.itype == "password") {
            Some(false) => {
                if commit {
                    self.typed.commit(data);
                } else {
                    self.typed.compose(data);
                }
                if is_copy {
                    self.last_key_ms = now;
                }
            }
            _ if !data.is_empty() => self.lost_typing(),
            _ => {}
        }
    }

    /// 덮개 위에서 입력기가 받을 보이지 않는 칸을 둘까: 마지막으로 누른 것이 비밀 칸이 아닌 글자 칸이다.
    fn wants_ime_field(&self) -> bool {
        self.focus.and_then(|i| self.controls.get(i)).is_some_and(|x| !x.sens && x.itype != "password")
    }

    /// 복사본 문서의 시각 `ts`(ms)에 일어난 사용자 입력을 받았다. 시각이 없는 알림(0)은 세지 않는다.
    /// 차례는 컨트롤러가 받은 시각이 아니라 복사본 문서가 잰 시각으로 가린다: 받는 데 걸린 시간은 알림마다 달라(컨트롤러가 바빴다) 앞선 입력이 늦게 닿을 수 있다.
    pub(crate) fn note_copy_input(&mut self, ts: f64) {
        if ts > 0.0 {
            self.last_copy_in_ts = self.last_copy_in_ts.max(ts);
        }
    }

    /// 시각 `ts`의 눌림을 이제야 알려 왔는데(기다렸다 보낸 빈 곳 눌림) 그 뒤에 일어난 입력을 이미 받았다: 그 입력이 더 새것이다.
    /// 늦은 알림을 따르면 그 뒤에 누른 글자 칸의 초점과 쳐 둔 글자를 지운다(빈 곳 눌림은 초점과 쳐 둔 글자를 버린다).
    pub(crate) fn outdated(&self, ts: f64) -> bool {
        ts > 0.0 && self.last_copy_in_ts > ts
    }
}

/// 입력 바인딩으로 오는 한 건. `src`: `copy`(복사본) 또는 `cover`(덮개).
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct In {
    k: String,
    src: String,
    t: String,
    x: f64,
    y: f64,
    m: u32,
    /// `key`: 친 키. `ime`: 입력기의 글.
    key: String,
    shift: bool,
    /// Usable viewport height when a page key was pressed, excluding classic scrollbars.
    vh: i64,
    /// `ime`: `e`(확정한 글) 또는 `u`(조합 중인 글).
    ime: String,
    /// `click`(이미지 복사본): 복사본 문서가 센 눌림 순번. 글자 칸이면 그 눌림에 보이지 않는 입력 칸을 둔다(`__trField`).
    /// `key` on the cover: input sequence, including wheels and pointer presses.
    n: u64,
    /// `click`(이미지 복사본): 고정·붙는 층을 눌렀으면 그 층의 동결 때 문서 상자 [x, y, w, h]. 가운데가 그 안에 있는 적은 컨트롤만 맞춰 본다.
    pin: Vec<f64>,
    /// `ctl`(HTML 복사본): 누른 컨트롤의 상자 안에서 누른 자리 [왼쪽에서 너비에 대한 비율, 위에서 높이에 대한 비율].
    f: Vec<f64>,
    /// `edge`가 왜 왔는지(진단 로그용).
    why: String,
    /// 복사본 끝에서 휠로 밀어 `edge`가 온 것이면 그 휠이 민 거리(CSS px, 아래·오른쪽이 +). `x`·`y`는 그 휠이 가리킨 뷰포트 좌표다.
    /// `pane`(이미지 복사본의 안쪽 칸 위의 휠)도 같은 칸을 쓴다.
    dx: f64,
    dy: f64,
    /// `pane`: 그 칸의 순번(`Fidelity::panes`).
    i: usize,
    /// 복사본에서 그 입력이 일어난 시각(복사본 문서가 잰 ms: `performance.timeOrigin + event.timeStamp`). 눌림·키에 붙는다.
    /// 덮개 위의 눌림에도 붙는다(덮개 아래 문서가 잰 시각): 덮개 아래에서 누르는 동안 누른 것인지 가린다(`Cover::pressing`).
    /// 기다렸다 보낸 눌림(HTML 복사본의 빈 곳 눌림)이 그 뒤의 입력보다 늦게 닿았는지 가린다(`Cover::outdated`).
    ts: f64,
    /// `ctl`(HTML 복사본에서 누른 요소): 동결 때 적은 컨트롤의 순번(`data-tr-c`)과 그 요소의 태그. 적은 컨트롤이 아니면 None.
    c: Option<usize>,
    tag: String,
    /// `ctl`·`blank`(HTML 복사본): 누른 것이 프레임 자리의 빈 상자(`<tr-box data-tr-if>`) 안이다. 동결 때 적은 프레임 링크의 자리는 이 상자를 눌렀을 때만 그 링크로 본다.
    fr: bool,
    /// `ctl`: 동결 때 적지 못한 `<details>` 요약 줄을 눌렀다(안쪽 스크롤 칸에 가려 있었다 …). 되살린 페이지에서 그것을 찾을 설명(`copy_rec_script`의 `summaryDesc`).
    d: Option<Control>,
    /// `ctl`·`blank`·`click`(복사본): 동결 때 적은 컨트롤이 아닌 것을 눌렀을 때 그것의 모습(`controls::Spot`). 되살린 페이지의 같은 자리에 같은 것이 있을 때만 누른다.
    s: Option<controls::Spot>,
    /// `ctl`·`click`(복사본에서 적은 컨트롤을 눌렀다): 그 안의 누른 자리에 있던 것(`controls::Hit`). 되살린 페이지의 그 자리에 같은 것이 있어야 누른다.
    /// (`h`가 아니다: `scroll`이 `h`에 뷰포트 높이(수)를 실어 보내므로 같은 이름이면 그 알림을 읽지 못한다)
    hit: Option<controls::Hit>,
    /// `link`(복사본에서 사이트로 가는 링크를 눌렀다): 그 주소와 누른 단추(0 왼쪽, 1 가운데). `x`·`y`는 그 링크 가운데의 문서 좌표, `m`은 수정 키다.
    href: String,
    b: u32,
}

/// 복사본에서 친 키가 진짜 페이지를 불러올 만한 입력인가. 복사본이 받아 줄 수 있는 키는 되살리지 않고(보기만 하는 것이다), 받아 줄 수 없는 키만 되살린다.
/// - 복사본이 스스로 처리하는 키: 화살표·PageUp/PageDown·Home·End·스페이스(스크롤). 복사본의 끝을 넘으려는 것은 `edge`가 따로 알린다.
/// - 키가 아닌 것: 윗글쇠 같은 수정 키·Caps Lock 같은 잠금 키·F 키(브라우저 몫)·미디어 키, 아직 글자가 되지 않은 조합(`Dead`·`Process`)과 단축키(`Shortcut`).
///   단축키는 복사본의 글자 층이 받아 주는 복사(⌘C)·전체 선택·찾기(⌘F)와, 페이지에 닿기 전에 브라우저가 처리하는 것(⌘T·⌘L …)이 대부분이라 되살리지 않는다.
///   다만 페이지의 칸을 고치는 편집 단축키(붙여넣기·잘라내기·실행 취소·다시 실행, 수정 키와 함께 누른 Backspace·Delete)는 복사본이 아무것도 못 하는 입력이라
///   복사본 기록이 `Edit`로 알리고(`copy_rec_script`) 되살린다. 그 키는 되풀이해 주지 않는다: 되살아난 뒤 사용자가 다시 누른다.
/// - 그 밖의 키(글자·Enter·Tab·Esc·Backspace …)는 페이지가 받아야 하는 입력이다. 되살리지만 쳐 둔 글자를 어디에 넣을지 알 수 없으면 버린다(`controls::TypeBuf`).
pub(crate) fn key_revives(key: &str) -> bool {
    if key.is_empty() || key == " " || SERVED_KEYS.contains(&key) || NOT_A_KEY.contains(&key) {
        return false;
    }
    let f_key = key.strip_prefix('F').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    let media = MEDIA_KEY_PREFIX.iter().any(|p| key.starts_with(p));
    !f_key && !media
}

/// 누른 글자 칸 없이 친 이 키가 페이지가 받아야 했던 입력인가(`Cover::key`가 옮기지 못한 입력으로 적는다): 되살리는 키(글자·Tab·Enter·Esc·
/// 지우기·편집 단축키 `Edit` …)와 입력기 조합(`Process`·`Dead`)·알 수 없는 키. 복사본이 스크롤하는 키, 수정 키·잠금 키·F 키·미디어 키,
/// 복사·찾기 같은 단축키(`Shortcut`: 덮개는 이 키를 막지 않고 페이지·브라우저에 그대로 보낸다)는 아니다.
pub(crate) fn key_is_page_input(key: &str) -> bool {
    key_revives(key) || matches!(key, "Process" | "Dead" | "Unidentified")
}

/// 복사본이 스스로 처리하는 이동 키(`key_revives`). 복사본 기록도 같은 목록으로 가린다(`copy_rec_script`).
pub(crate) const SERVED_KEYS: [&str; 8] = ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "PageUp", "PageDown", "Home", "End"];
/// 키가 아닌 것(수정 키·잠금 키·조합 중·단축키 …).
const NOT_A_KEY: [&str; 14] = [
    "Shift", "Control", "Alt", "Meta", "AltGraph", "CapsLock", "NumLock", "ScrollLock", "Fn", "FnLock", "Dead", "Process", "Shortcut", "Unidentified",
];
/// 미디어·기기 키의 이름 머리.
const MEDIA_KEY_PREFIX: [&str; 5] = ["Media", "Audio", "Brightness", "Launch", "Browser"];

/// 복사본 문서(격리 세계)에서 입력을 컨트롤러에 알린다. 눌림·키·스크롤.
/// 사이트로 가는 링크(http·https)의 눌림(왼쪽·가운데, Cmd·Ctrl·Shift 포함)은 복사본에서 이동하지 않고 `link`로 알린다: 컨트롤러가 되살린 페이지에서 그 링크를 누른다(`copy_link`).
/// Alt(Option) 눌림(크롬은 내려받는다)은 알리지 않고 예전처럼 브라우저가 복사본에서 맡는다.
/// 바인딩이 없으면(컨트롤러가 붙지 않았다) 예전처럼 브라우저가 복사본에서 간다. 메일·전화 링크와 HTML 복사본의 내려받기·조각(`#…`) 링크는 복사본이 맡는다.
/// 되살림 앵커(`.r`)는 이동 대신 알린다: 이동하면 진행 중인 되살림 이동이 취소된다.
pub(crate) fn copy_rec_script(base: &str) -> String {
    format!(
        r#"(() => {{
  try {{
    if (window !== top || !{bases}.some((b) => location.href.startsWith(b))) return;
    if (globalThis.__trRecDoc === document) return;
    globalThis.__trRecDoc = document;
    const ok = () => typeof globalThis.{bind} === 'function';
    const send = (o) => {{ try {{ if (ok()) globalThis.{bind}(JSON.stringify(Object.assign({{ src: 'copy' }}, o))); }} catch (e) {{}} }};
    const mods = (e) => (e.shiftKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.altKey ? 4 : 0) | (e.metaKey ? 8 : 0);
    // 그 입력이 일어난 시각(ms, 이 문서의 시계): 컨트롤러는 알림이 닿은 차례가 아니라 이 시각으로 어느 입력이 더 새것인지 가린다(`Cover::outdated`)
    const at = (e) => performance.timeOrigin + e.timeStamp;
    // HTML 복사본(`<base href>`를 넣어 연 동결 화면)인가: 이미지 복사본은 되살림 앵커·링크 앵커로 눌림을 가르지만, HTML 복사본은 문서 그대로다
    const isHtml = () => !!document.querySelector('base[href]');
    const viewportCopy = () => !isHtml() && document.querySelector('body > #p[data-viewport]');
    const copyOrigin = (target) => {{
      if (isHtml()) return [scrollX, scrollY];
      const pin = target?.closest('.pin[data-x][data-y]');
      if (pin) {{ const r = pin.getBoundingClientRect(); return [+pin.dataset.x - r.left, +pin.dataset.y - r.top]; }}
      const p = document.getElementById('p');
      if (p) {{ const r = p.getBoundingClientRect(); return [-r.left, -r.top]; }}
      return [scrollX, scrollY];
    }};
    const INTERACTIVE = 'button,input,select,textarea,label,tr-box,[contenteditable],[role=button],[role=link],[role=menuitem],[role=tab],[role=checkbox],[role=switch],[role=option],[role=combobox],[role=radio],[role=slider]';
    // 그림자 루트 안을 누른 것: 창의 처리기는 그 주인(host)으로 고친 대상(`e.target`)을 받는다. 누른 맨 안쪽 요소는 이벤트 경로의 첫 칸이다(복사본의 그림자 루트는 열린 것이다).
    // 조상 찾기와 품기도 그림자 경계를 건넌다(`closest`·`contains`는 넘지 않는다)
    const deep = (e) => {{ const p = e.composedPath ? e.composedPath() : []; return p.length && p[0].nodeType === 1 ? p[0] : e.target; }};
    const upEl = (n) => n.parentElement || (n.parentNode && n.parentNode.host) || null;
    const closestDeep = (n, sel) => {{ for (let x = n && n.nodeType === 1 ? n : n && n.parentElement; x; x = upEl(x)) if (x.matches(sel)) return x; return null; }};
    const holdsDeep = (a, b) => {{ for (let x = b; x; x = upEl(x)) if (x === a) return true; return false; }};
    // HTML 복사본에서 누른 것이 동결 때 적은 컨트롤이면 그 요소(순번 표지 `data-tr-c`가 있다). 그보다 안쪽에 적지 않은 받는 것(줄 상자 안의 단추)을 눌렀으면
    // 어느 것인지 모르므로 null(되살리기만 한다)
    const recorded = (t) => {{
      const el = t && t.nodeType === 1 ? t : t && t.parentElement;
      const m = el ? closestDeep(el, '[data-tr-c]') : null;
      if (!m || !/^[0-9]{{1,4}}$/.test(m.getAttribute('data-tr-c'))) return null;
      const near = closestDeep(el, INTERACTIVE + ',a[href]');
      return near && near !== m && holdsDeep(m, near) ? null : m;
    }};
    // 동결 때 적은 컨트롤이 아닌 곳의 눌림이 무엇을 누른 것인지(`controls::Spot`): 되살린 페이지의 같은 자리에 같은 것이 있을 때만 누른다(`controls::FIND_SPOT`).
    {row}
    {spot}
    {hit}
    // HTML 복사본: 누른 맨 안쪽 요소와 그 이름 있는 조상(`spotOf`). 복사본에서 스크롤한 안쪽 칸 안의 것(동결 때 자리 `data-tr-sc`와 다르다)은 되살린 페이지의 그 자리에 없다: 보내지 않는다
    const panesMoved = (el) => {{
      for (let n = el; n && n !== document.body && n !== document.documentElement; n = upEl(n)) {{
        if (n.scrollHeight <= n.clientHeight + 1 && n.scrollWidth <= n.clientWidth + 1) continue;
        const want = (n.getAttribute('data-tr-sc') || '0,0').split(',').map(Number);
        if (Math.abs(n.scrollLeft - (want[0] || 0)) > 2 || Math.abs(n.scrollTop - (want[1] || 0)) > 2) return true;
      }}
      return false;
    }};
    const htmlSpot = (e, t) => {{
      if (!t || t.nodeType !== 1 || panesMoved(t)) return null;
      const m = spotOf(t);
      return m && {{ text: false, px: e.clientX + scrollX, py: e.clientY + scrollY, leaf: t.tagName.toLowerCase(), tag: m.tag, name: m.name, x: m.x, y: m.y, w: m.w, h: m.h, rkey: m.rkey, rtext: m.rtext }};
    }};
    // 이미지 복사본: 누른 자리의 글자 상자(글자 층 `.t`, 같은 고정 판 `.pin` 안의 것)의 글자와 상자(문서 좌표). 글자가 없는 자리는 무엇인지 알 수 없다
    const textSpot = (e, sx, sy) => {{
      const p = document.getElementById('p');
      const pin = e.target && e.target.closest ? e.target.closest('.pin') : null;
      if (!p) return null;
      for (const t of p.querySelectorAll('.t')) {{
        if (t.closest('.pin') !== pin) continue;
        const r = t.getBoundingClientRect();
        if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) continue;
        const name = spotNorm(t.textContent);
        if (!name || name.length > 200) return null;
        // 그 줄 띠(위아래 한 줄까지, 옆으로 400px 안)의 다른 글자 상자 가운데 가까운 셋의 글자(앞 38자: 셋을 이어도 120자 안이다, `controls::spot_from_copy`): 되살린 페이지에서 같은 글자가 여럿이면 이 글자를 함께 품은 줄의 것만 누른다
        const band = [];
        for (const o of p.querySelectorAll('.t')) {{
          if (o === t || o.closest('.pin') !== pin) continue;
          const q = o.getBoundingClientRect();
          if (q.bottom < r.top - r.height || q.top > r.bottom + r.height) continue;
          const d = q.right < r.left ? r.left - q.right : q.left > r.right ? q.left - r.right : 0;
          const s = spotNorm(o.textContent).slice(0, 38);
          if (d <= 400 && s) band.push([d + Math.abs(q.top - r.top), s]);
        }}
        band.sort((a, b) => a[0] - b[0]);
        return {{ text: true, px: e.clientX + sx, py: e.clientY + sy, name, x: r.left + sx, y: r.top + sy, w: r.width, h: r.height, rtext: band.slice(0, 3).map((b) => b[1]).join('\n') }};
      }}
      return null;
    }};
    // 이미지 복사본에서 글자가 없는 자리(아이콘 단추·동영상 미리보기 …): 그 자리를 덮은 가장 작은 손가락 커서 상자(커서 층 `.h`, 같은 고정 판 안의 것, 화면의 4분의 1보다 작다)의
    // 상자와 커서, 그 상자의 카드 글: 상자 안의 글자 조각(`name`)과 바로 아래(가로로 겹친다)·바로 오른쪽(세로로 겹친다)의 다음 커서 상자 앞까지의 글자 조각(`rtext`, 가까운 순: 제목),
    // 셋씩(앞 38자). 되살린 페이지에서 같은 상자·커서의 요소를 이 자로 잰 카드 글이 같을 때만 누른다(`controls::FIND_SPOT`: 이 규칙을 바꾸면 그쪽도 같이 바꾼다).
    // 알아볼 글자가 없거나, 같은 크기의 다른 손가락 커서 상자(목록의 다른 미리보기)의 카드 글에도 다 있는 글뿐이면(같은 "4:30" 표시만 있다) 보내지 않는다
    const hotSpot = (e, sx, sy) => {{
      const p = document.getElementById('p');
      const pin = e.target && e.target.closest ? e.target.closest('.pin') : null;
      if (!p) return null;
      const hs = [...p.querySelectorAll('.h')].filter((h) => h.closest('.pin') === pin);
      let best = null, br = null;
      for (const h of hs) {{
        const r = h.getBoundingClientRect();
        if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom || r.width * r.height > innerWidth * innerHeight / 4) continue;
        if (!br || r.width * r.height < br.width * br.height) {{ best = h; br = r; }}
      }}
      if (!best) return null;
      const cur = getComputedStyle(best).cursor;
      if (cur !== 'pointer') return null;
      const boxes = hs.filter((h) => h !== best && getComputedStyle(h).cursor === 'pointer').map((h) => h.getBoundingClientRect());
      const twins = boxes.filter((r) => Math.abs(r.width - br.width) <= 6 && Math.abs(r.height - br.height) <= 6);
      const texts = [];
      for (const o of p.querySelectorAll('.t')) {{ const s = spotNorm(o.textContent).slice(0, 38); if (s && o.closest('.pin') === pin) texts.push([o.getBoundingClientRect(), s]); }}
      // 상자 `b`의 카드 글. 아래·옆으로는 다음 커서 상자(`others`) 앞까지만 본다
      const card = (b, others) => {{
        const inner = [], band = [];
        const below = Math.min(b.bottom + Math.max(b.height, 80), ...others.filter((o) => o.top >= b.bottom - 1 && o.left < b.right && o.right > b.left).map((o) => o.top));
        const right = Math.min(b.right + 400, ...others.filter((o) => o.left >= b.right - 1 && o.top < b.bottom && o.bottom > b.top).map((o) => o.left));
        for (const [q, s] of texts) {{
          if (q.left >= b.left - 1 && q.right <= b.right + 1 && q.top >= b.top - 1 && q.bottom <= b.bottom + 1) {{ inner.push(s); continue; }}
          const under = q.top >= b.bottom - 1 && q.bottom <= below + 1 && q.left < b.right && q.right > b.left;
          const beside = q.left >= b.right - 1 && q.right <= right + 1 && q.top < b.bottom && q.bottom > b.top;
          if (under || beside) band.push([under ? q.top - b.bottom : q.left - b.right, s]);
        }}
        band.sort((a, c) => a[0] - c[0]);
        return {{ inner: inner.slice(0, 3), band: band.slice(0, 3).map((x) => x[1]) }};
      }};
      const mine = card(br, boxes), all = mine.inner.concat(mine.band);
      if (!all.length) return null;
      for (const tw of twins) {{
        const o = card(tw, boxes.filter((r) => r !== tw).concat([br]));
        const theirs = o.inner.concat(o.band);
        if (all.every((s) => theirs.includes(s))) return null;
      }}
      return {{ text: false, hot: true, cur, px: e.clientX + sx, py: e.clientY + sy, name: mine.inner.join('\n'), x: br.left + sx, y: br.top + sy, w: br.width, h: br.height, rtext: mine.band.join('\n') }};
    }};
    // HTML 복사본의 글자 칸(글을 쓰는 입력 칸·textarea·편집 가능한 상자)과 그 라벨은 복사본에서도 기본 동작을 한다(초점·글 고르기·입력기 조합): 친 글은 컨트롤러가 모아
    // 되살린 칸에 한 번 넣는다(복사본의 칸 값은 되살린 페이지로 가지 않는다). 그 밖의 입력 칸(체크 상자·라디오·파일·단추 종류·범위·색·날짜 고르기)·펼침 목록과
    // 그것의 라벨은 복사본에서 기본 동작을 하지 않는다(체크 상자 바뀜·펼침 목록·고르기 창): 되살린 페이지에서 한 번만 일어난다(되살리고 그것을 다시 누른다).
    // 바인딩이 없으면(컨트롤러가 붙지 않았다) 예전처럼 복사본에서 그대로 된다
    const TEXTISH = 'textarea,[contenteditable=""],[contenteditable=true],input:not([type]),input[type=text],input[type=search],input[type=email],input[type=url],input[type=tel],input[type=number],input[type=password]';
    const formy = (t) => {{
      if (!isHtml() || !ok()) return false;
      const f = closestDeep(t, 'select,input,textarea,label');
      const c = f && f.localName === 'label' ? f.control : f;
      return !!c && !c.matches(TEXTISH);
    }};
    addEventListener('mousedown', (e) => {{ if (e.isTrusted && e.button === 0 && formy(deep(e))) e.preventDefault(); }}, true);
    // 이미지 복사본에서 글자 칸을 누른 것이 확실해질 때까지(컨트롤러가 동결 때 적은 글자 칸인지 답한다: `__trField`) 이어 친 스페이스·이동 키는 그 칸의 것으로 본다(복사본을 스크롤하지 않는다)
    let inField = false;
    // 이미지 복사본에는 칸이 없다: 동결 때 적은 글자 칸(비밀 칸이 아니다)을 누르면 그 자리에 보이지 않는 진짜 입력 칸(`proxy`)을 두고 초점을 준다(컨트롤러가 `__trField`로 부른다).
    // 진짜 입력 칸이라 입력기가 한글을 조합한다. HTML 복사본은 그 칸 자신이 받는다
    let proxy = null, clickN = 0, clickX = 0, clickY = 0;
    const proxyOn = () => !!proxy && document.activeElement === proxy;
    const dropProxy = () => {{ if (proxy && proxy.isConnected) {{ proxy.blur(); proxy.remove(); }} }};
    // `n`번째 눌림이 동결 때 적은 글자 칸이었다: 그 칸의 상자(그 눌림 자리에서 본 문서 좌표 차이 `dx`·`dy`와 크기). 크기가 0이면 글자 칸이 아니었다
    globalThis.__trField = (n, dx, dy, w, h) => {{
      if (n !== clickN) return false;
      inField = w > 0;
      if (!inField) {{ dropProxy(); return false; }}
      if (!proxy) {{
        proxy = document.createElement('input');
        proxy.setAttribute('autocomplete', 'off'); proxy.setAttribute('aria-hidden', 'true'); proxy.tabIndex = -1; proxy.spellcheck = false;
      }}
      proxy.style.cssText = 'all:initial;position:fixed;z-index:2147483646;opacity:0;pointer-events:none;margin:0;padding:0;border:0;' +
        'left:' + (clickX + dx) + 'px;top:' + (clickY + dy) + 'px;width:' + Math.max(w, 1) + 'px;height:' + Math.max(h, 1) + 'px';
      if (proxy.parentNode !== document.documentElement) document.documentElement.appendChild(proxy);
      proxy.value = '';
      proxy.focus({{ preventScroll: true }});
      return true;
    }};
    // 복사본의 글자 칸(HTML 복사본의 칸, 이미지 복사본의 보이지 않는 칸)이 받은 입력기의 글: 조합 중인 글(`u`)과 확정한 글(`e`)을 알린다(컨트롤러가 쳐 둔 글자에 모아
    // 되살린 칸에 넣는다). 키 없이 들어온 글자(받아쓰기·이모지 창 …)도 확정한 글이다. 보통 글자 키가 넣은 글자(`keyChar`)는 키로 이미 알렸다
    const editing = (t) => ok() && !!t && t.nodeType === 1 && (t === proxy || (isHtml() && !!closestDeep(t, TEXTISH)));
    let keyChar = '';
    addEventListener('compositionupdate', (e) => {{ if (e.isTrusted && editing(deep(e))) send({{ k: 'ime', ime: 'u', key: e.data || '' }}); }}, true);
    // 크로미움은 입력기가 확정할 때의 `compositionend`를 신뢰하지 않은 이벤트로 보낸다(`isTrusted`가 false). 복사본에는 사이트 스크립트가 없어 가짜를 만들 수 없다
    addEventListener('compositionend', (e) => {{ if (editing(deep(e))) send({{ k: 'ime', ime: 'e', key: e.data || '' }}); }}, true);
    addEventListener('beforeinput', (e) => {{
      if (!e.isTrusted || e.inputType !== 'insertText' || !e.data || !editing(deep(e))) return;
      if (e.data === keyChar) {{ keyChar = ''; return; }}
      send({{ k: 'ime', ime: 'e', key: e.data }});
    }}, true);
    // 글을 끌어 고르거나 낱말을 더블클릭해 고른 직후의 눌림은 복사본을 읽는 동작이다(되살리지 않는다)
    const selecting = (el) => {{ const s = getSelection(); return !!s && !s.isCollapsed && s.toString().length > 0 && (!el || s.containsNode(el, true)); }};
    // 동결 때 적지 못한 요약 줄(안쪽 스크롤 칸에 가려 있었다, 닫힌 `<details>` 안에 있었다 …)을 되살린 페이지에서 찾을 설명: `controls::Control`과 같은 모양이고
    // 이름·id·구조 경로는 `controls::CAPTURE_CONTROLS`와 같게 잰다(정제는 요소의 차례와 id를 바꾸지 않는다). 컨트롤러가 이것을 적은 컨트롤로 더해 그 눌림을 되풀이한다
    const norm = (s) => String(s || '').replace(/\s+/g, ' ').trim().slice(0, 80);
    const nameOf = (el) => {{
      const lb = (el.getAttribute('aria-labelledby') || '').split(/\s+/).map((i) => {{ const n = i && document.getElementById(i); return n ? n.textContent : ''; }}).join(' ');
      return norm(el.getAttribute('aria-label') || lb.trim() || el.innerText || el.textContent || el.getAttribute('title') || '');
    }};
    const pathOf = (el) => {{
      const parts = [];
      while (el && el.nodeType === 1 && el !== document.documentElement) {{
        if (el.id && /^[A-Za-z][A-Za-z0-9_-]*$/.test(el.id) && document.querySelectorAll('#' + el.id).length === 1) {{ parts.unshift('#' + el.id); return parts.join(' > '); }}
        let i = 1;
        for (let s = el.previousElementSibling; s; s = s.previousElementSibling) if (s.tagName === el.tagName) i++;
        parts.unshift(el.tagName.toLowerCase() + ':nth-of-type(' + i + ')');
        el = el.parentElement;
      }}
      parts.unshift(':root');
      return parts.join(' > ');
    }};
    const summaryDesc = (el) => {{
      const r = el.getBoundingClientRect(), name = nameOf(el), id = el.id;
      const stable = !!id && /^[A-Za-z][A-Za-z0-9_-]{{0,60}}$/.test(id) && !/\d{{4,}}/.test(id) && document.querySelectorAll('#' + id).length === 1;
      // 같은 이름의 요약 줄이 또 있으면 구조 경로와 자리로는 어느 것인지 모른다(`controls::decide`가 줄로 가린다. 줄을 모르니 누르지 않는다)
      const rep = [...document.querySelectorAll('summary')].some((s) => s !== el && nameOf(s) === name);
      return {{ k: 'button', tag: 'summary', name, id: stable ? id : '', path: pathOf(el), x: r.left + scrollX, y: r.top + scrollY, w: r.width, h: r.height, rep }};
    }};
    // 누르기 시작할 때 고른 글이 있었다(`selAtDown`): 빈 곳·글자 위의 그 눌림은 고른 것을 푸는 동작이다(누르는 순간 선택이 풀리므로 `click`에서는 이미 보이지 않는다).
    // 그 고른 글이 누른 것에 걸쳐 있었는가(`selOnDown`): 단추·링크·입력 칸 같은 곳은 고른 글 안을 누른 것일 때만 읽는 동작으로 본다
    let selAtDown = false, selOnDown = false, downX = 0, downY = 0;
    addEventListener('mousedown', (e) => {{ if (e.isTrusted && e.button === 0) {{ selAtDown = selecting(null); selOnDown = selAtDown && selecting(e.target); downX = e.clientX; downY = e.clientY; }} }}, {{ capture: true, passive: true }});
    // 스크롤 막대 위의 눌림(막대를 끌어 스크롤하고 놓았다): 요소의 내용 칸 밖이다. 인라인 요소는 내용 칸 크기가 0이라 스크롤되는 요소만 본다
    const onBar = (e) => {{
      const t = e.target;
      if (!t || t.nodeType !== 1 || !(t.scrollHeight > t.clientHeight || t.scrollWidth > t.clientWidth)) return false;
      const r = t.getBoundingClientRect();
      return e.clientX - r.left - t.clientLeft > t.clientWidth || e.clientY - r.top - t.clientTop > t.clientHeight;
    }};
    // 단추가 아닌 곳의 눌림은 더블·세 번 클릭(낱말·문단 고르기)의 첫 눌림일 수 있다: 마지막 눌림 뒤 그만큼 기다렸다가 고른 글이 없으면 되살린다
    // (낱말 위의 더블클릭은 글을 고르므로 되살리지 않고, 글이 없는 곳의 더블클릭은 한 번 되살린다)
    const MULTI_CLICK_MS = 500;
    let pend = 0;
    // 기다리는 동안 사용자가 다시 누르거나(더블클릭의 둘째 눌림, 글자 칸 같은 다른 곳의 눌림) 스스로 되살리는 키(글자·Enter·Backspace·편집 단축키 …)를 치면
    // 기다리던 되살림은 거둔다: 그 입력이 스스로 되살리거나 되살리지 않기로 정한다(둘째 눌림은 `click`에서 다시 기다린다). 거두지 않으면 그 입력보다 늦게 가서
    // 컨트롤러가 글자 칸의 초점과 쳐 둔 글자를 지운다. 되살리지 않는 키(윗글쇠 같은 수정 키만, 복사본이 스크롤하는 이동 키 …)는 거두지 않는다: 거두면 그 빈 곳 눌림이 사라진다
    const SERVED = {served}, NOT_A_KEY = {not_a_key}, MEDIA = {media};
    // 아래 키 알림이 보내는 키가 되살리는가(`cover::key_revives`와 같은 목록)
    const keyRevives = (e) => {{
      if (e.isComposing) return false;
      if (e.ctrlKey || e.metaKey || e.altKey) return ((e.ctrlKey || e.metaKey) && !e.altKey && /^[vxzy]$/i.test(e.key)) || e.key === 'Backspace' || e.key === 'Delete';
      const k = e.key || '';
      return k !== '' && k !== ' ' && !SERVED.includes(k) && !NOT_A_KEY.includes(k) && !/^F[0-9]+$/.test(k) && !MEDIA.some((p) => k.startsWith(p));
    }};
    addEventListener('pointerdown', (e) => {{ if (e.isTrusted) {{ clearTimeout(pend); pend = 0; }} }}, {{ capture: true, passive: true }});
    addEventListener('keydown', (e) => {{ if (e.isTrusted && keyRevives(e)) {{ clearTimeout(pend); pend = 0; }} }}, {{ capture: true, passive: true }});
    // 복사본 안의 `#조각` 링크: `<base>` 때문에 그대로 누르면 자원 폴더 주소로 이동해 버리므로 문서 안에서 직접 간다. 가리키는 곳이 없으면(스크립트가 맡은 링크) false
    const jump = (raw) => {{
      if (raw === '#') return false;
      let id = raw.slice(1);
      try {{ id = decodeURIComponent(id); }} catch (e) {{}}
      const el = document.getElementById(id) || document.getElementsByName(id)[0];
      if (el) {{ el.scrollIntoView(); return true; }}
      if (id === 'top') {{ scrollTo(0, 0); return true; }}
      return false;
    }};
    // 사이트로 가는 링크(http·https)면 그 절대 주소: 이미지 복사본은 링크 앵커(`.l`), HTML 복사본은 사이트의 링크(우리 단추·내려받기·조각 링크는 빼고).
    // 이 링크의 눌림은 복사본에서 이동하지 않고 알린다: 복사본에서 가면 사이트는 다른 사이트에서 Referer 없이 온 요청을 받는다(크롬은 진짜 페이지에서 보낸다).
    // Alt(Option)를 누른 눌림은 알리지 않는다: 크롬은 그 링크를 내려받는데, 되살린 페이지에서 스크립트가 보낸 눌림으로는 내려받지 않는다(예전처럼 복사본에서 내려받는다)
    const siteLink = (a, e) => {{
      if (!a || !ok() || e.altKey) return null;
      if (isHtml() ? a.id === '{keep_id}' || a.hasAttribute('download') || (a.getAttribute('href') || '').startsWith('#') : !a.classList.contains('l')) return null;
      let u;
      try {{ u = new URL(a.href); }} catch (e) {{ return null; }}
      return u.protocol === 'http:' || u.protocol === 'https:' ? u.href : null;
    }};
    // 누른 자리(문서 좌표)를 보낸다: 복사본은 동결 때의 배치이고 링크 기록도 그 배치에서 적었으니 그 자리를 품은 기록이 누른 링크다(같은 주소가 여럿이어도, `copy_link::recorded_attrs`)
    const sendLink = (e, a, href) => {{
      e.preventDefault();
      clearTimeout(pend);
      pend = 0;
      const [sx, sy] = copyOrigin(e.target);
      // 키(초점을 둔 링크에서 Enter)로 활성화한 눌림은 가리킨 자리가 없다(clientX·Y는 0): 같은 주소의 다른 링크 기록이 잡히지 않게 그 링크 자신의 자리를 보낸다.
      // 줄 바꿈으로 여러 줄에 걸친 링크의 상자 가운데는 줄 사이 빈틈일 수 있으니 첫 줄 사각형의 가운데다
      const kb = e.type === 'click' && e.detail === 0, r = kb && a ? a.getClientRects()[0] || a.getBoundingClientRect() : null;
      const [px, py] = r && r.width > 0 && r.height > 0 ? [r.left + r.width / 2, r.top + r.height / 2] : [e.clientX, e.clientY];
      send({{ k: 'link', href, x: px + sx, y: py + sy, m: mods(e), b: e.button, ts: at(e) }});
    }};
    // 가운데 단추로 누른 링크(크롬은 새 탭으로 연다): 막지 않으면 복사본에서 새 탭이 열린다
    addEventListener('auxclick', (e) => {{
      if (!e.isTrusted || e.button !== 1) return;
      const a = closestDeep(deep(e), 'a,area');
      const href = siteLink(a, e);
      if (href) sendLink(e, a, href);
    }}, true);
    // HTML 복사본에서 글자 칸의 라벨을 누르면 브라우저가 라벨의 기본 동작으로 그 칸에 눌림을 한 번 더 보낸다(복사본에서 글자 칸의 기본 동작은 막지 않는다).
    // 둘 다 알리면 되살린 페이지에서 라벨 눌림(그것도 칸에 눌림을 보낸다)과 칸 눌림이 겹쳐 칸이 두 번 눌린다. 그래서 라벨 눌림은 이 일이 끝날 때까지(0ms) 미뤄 두고,
    // 그 사이 그 칸에 온 눌림을 사용자의 한 눌림으로 알린다(라벨이 하는 일은 그 칸을 누르는 것이다. 그 칸에 초점이 가니 이어 친 글도 그 칸에 들어간다).
    // 칸에 눌림이 오지 않으면(쓸 수 없는 칸 …) 미룬 라벨 눌림을 알린다
    let fwd = null;
    addEventListener('click', (e) => {{
      const fwded = !!fwd && e.button === 0 && holdsDeep(fwd.el, deep(e));
      if (fwded) {{ clearTimeout(fwd.tm); fwd = null; }}
      if ((!e.isTrusted && !fwded) || e.button !== 0) return;
      clearTimeout(pend);
      pend = 0;
      const dt = deep(e);
      if (formy(dt)) e.preventDefault();
      clickN++; clickX = e.clientX; clickY = e.clientY;
      dropProxy();
      inField = !isHtml() && ok() && !!(e.target && e.target.classList && e.target.classList.contains('h') && getComputedStyle(e.target).cursor === 'text');
      const a = closestDeep(dt, 'a,area');
      const href = siteLink(a, e);
      if (href) {{ sendLink(e, a, href); return; }}
      // 링크(`.l`)와 "이 탭 재우지 않기" 단추(`.k`)의 눌림은 알리지 않는다: 단추는 복사본 위에 얹힌 우리 단추라서, 알리면 그 좌표가 눌림으로 기록돼
      // 되살아난 진짜 페이지의 그 자리 컨트롤을 대신 누르게 된다(단추가 되살림과 재우지 않기를 이미 맡는다).
      // HTML 복사본은 사이트의 문서라 `.l`·`.k`가 사이트의 요소일 수 있다: 거기서는 우리가 넣은 단추(id `{keep_id}`)만 가린다.
      // 바로 앞의 빈 곳 눌림이 기다리는 되살림(`pend`)도 거둔다: 단추가 되살리므로 함께 보내면 두 번 되살린다
      if (a && (isHtml() ? a.id === '{keep_id}' : (a.classList.contains('l') || a.classList.contains('k')))) {{ clearTimeout(pend); pend = 0; return; }}
      if (a && a.classList.contains('r') && ok() && !mods(e)) e.preventDefault();
      if (isHtml()) {{
        // 펼치지 않은 `<details>`의 요약 줄 자체를 눌렀다(아래)
        let own = null;
        const link = a && a.getAttribute('href') !== null ? a : null;
        if (link) {{
          const raw = link.getAttribute('href') || '';
          // 사이트로 가는 링크는 위(`siteLink`)에서 알렸다. 남은 것(메일·전화·내려받기 링크, 바인딩이 없을 때)은 브라우저가 그대로 간다
          if (!raw.startsWith('#')) return;
          e.preventDefault();
          if (mods(e) || jump(raw)) return;
        }} else {{
          const t = dt;
          // `<details>`의 요약 줄은 복사본이 스스로 펼치고 접는다(브라우저의 기본 동작, 스크립트가 아니다): 스크롤처럼 복사본 안에서 되는 읽는 동작이라 되살리지 않는다.
          // 다만 동결 때 안에 스크립트가 맡는 것이 없던 것(표지 `data-tr-dt`, `js::HYBRID_CAPTURE`의 `plainDetails`)만 그렇다: 요약 줄에 처리기가 있거나 안에 단추 같은 것이
          // 있던 것은 예전처럼 되살리고 요약 줄 눌림을 되풀이한다(복사본에서 펼쳐 보인 단추는 동결 때 닫혀 있어 적지 못했으므로, 누르면 되살리기만 하고 눌림을 잃는다).
          // 요약 줄 안의 다른 받는 것(단추·입력 칸·링크)을 누른 것은 그것을 누른 것이다(그것을 누르면 브라우저도 펼치지 않는다)
          const sum = t && t.closest ? t.closest('summary') : null;
          const det = sum ? sum.parentElement : null;
          let inSum = false;
          if (det && det.localName === 'details' && det.querySelector(':scope > summary') === sum) {{
            const near = t.closest(INTERACTIVE + ',a[href]');
            inSum = !near || !sum.contains(near);
          }}
          if (inSum && det.getAttribute('data-tr-dt') === '1') {{ clearTimeout(pend); pend = 0; return; }}
          // 그 밖의 요약 줄은 복사본에서 펼치지 않는다: 펼칠지는 되살린 페이지(그 요약 줄 눌림을 되풀이한다)가 정한다. 복사본에서 펼쳐 두면 되살린 페이지가
          // 닫힌 채로 보이거나(그 요약 줄을 찾지 못했다) 처리기가 막은 펼침이 복사본에만 보인다
          if (inSum) e.preventDefault();
          // 요약 줄 안의 적은 컨트롤(처리기가 있던 글자 …)을 누른 것은 그것을 누른 것이다. 아니면 요약 줄 자체를 누른 것이다(`own`)
          const inner = inSum ? t.closest('[data-tr-c]') : null;
          own = inSum && !(inner && inner !== sum && sum.contains(inner)) ? sum : null;
          // 동결 때 적은 컨트롤(표지 `data-tr-c`)도 받는 것이다: 처리기(`onclick`)만 있던 상자는 복사본에서 처리기가 정제돼 사라져도 그때 눌러 볼 수 있던 것이다.
          // 다만 화면의 4분의 1을 넘는 큰 상자(문서를 감싼 처리기 …)는 그 안의 빈 곳·글자 위 눌림을 모두 단추 눌림으로 만들므로 빈 곳 눌림으로 둔다
          const big = (el) => {{ const r = el.getBoundingClientRect(); return r.width * r.height > innerWidth * innerHeight / 4; }};
          const mark = closestDeep(t, '[data-tr-c]');
          const hot = !!own || (t && t.closest && (closestDeep(t, INTERACTIVE) || (mark && !big(mark)) || (t.nodeType === 1 && getComputedStyle(t).cursor === 'pointer')));
          // 글 고르기·고른 글 풀기·스크롤 막대는 복사본에서 그대로 되는 읽는 동작이다. 다만 단추처럼 받는 것의 눌림은 고른 글이 그것에 걸쳐 있을 때만 버린다:
          // 낱말을 골라 둔 채 따로 떨어진 단추를 누른 것은 그 단추를 누른 것이다
          if (selecting(e.target) || (hot ? selOnDown : selAtDown) || onBar(e)) {{ clearTimeout(pend); pend = 0; return; }}
          // 그 밖의 빈 곳·글자 위의 눌림도 진짜 페이지를 부르는 눌림으로 보고 되살린다(이미지 복사본과 같다). 단추처럼 받는 것이 분명한 곳은 곧바로,
          // 나머지는 더블·세 번 클릭이 아닌 것을 확인한 뒤에
          // (`ts`: 눌린 시각. 컨트롤러는 그보다 뒤에 일어난 입력을 이미 받았으면 이 늦은 알림을 버린다).
          // 빈 곳 눌림(`blank`)은 좌표로 동결 때 적은 컨트롤과 맞춰 보지 않는다: 그 뒤 복사본에서 스크롤한 안쪽 칸 때문에 지금은 그 자리에 없는 단추를
          // 되살린 페이지에서 대신 누르게 된다. 누른 것의 모습(`s`, 누른 그 순간에 잰다)만 보낸다: 되살린 페이지의 그 자리에 같은 것이 있을 때만 누른다
          if (!hot) {{
            const ts = at(e), s = htmlSpot(e, t), m = mods(e), x = e.clientX + scrollX, y = e.clientY + scrollY, fr = !!closestDeep(t, 'tr-box[data-tr-if]');
            // Only the wake-up waits for a possible double-click. The field already lost focus.
            send({{ k: 'blur', ts }});
            pend = setTimeout(() => {{ pend = 0; if (!selecting(null)) send({{ k: 'blank', ts, s, m, x, y, fr }}); }}, MULTI_CLICK_MS);
            return;
          }}
        }}
        // HTML 복사본의 눌림은 좌표가 아니라 누른 요소로 알린다(`ctl`): 동결 때 적은 컨트롤이면 그 순번(`data-tr-c`), 아니면 순번 없이(되살리기만 한다).
        // 좌표를 동결 때 적은 컨트롤의 자리와 맞춰 보면, 복사본에서 스크롤한 안쪽 칸의 다른 항목(동결 때 그 자리에 있던 것)을 되살린 페이지에서 대신 누른다
        // 요약 줄 자체를 누른 것은 그 요약 줄이 적은 컨트롤일 때만 그 순번으로 알린다(바깥의 처리기 상자를 대신 누르지 않는다). 적지 못한 요약 줄은 그것을 찾을 설명(`d`)을 보낸다
        // 적은 컨트롤도 요약 줄도 아니면(그림자 루트 안의 적지 않은 것, 한도 밖의 것 …) 누른 것의 모습(`s`)을 보낸다
        const c = own ? (/^[0-9]{{1,4}}$/.test(own.getAttribute('data-tr-c') || '') ? own : null) : recorded(dt);
        // 그 상자 안에서 누른 자리(왼쪽 위에서 너비·높이에 대한 비율): 되살린 페이지에서도 그 자리를 누른다
        // 라벨이 보낸 칸 눌림은 사용자가 누른 자리가 그 칸 안이 아니다: 칸 가운데를 누른다
        const fr = (el) => {{ const r = el.getBoundingClientRect(); return !fwded && r.width > 0 && r.height > 0 ? [(e.clientX - r.left) / r.width, (e.clientY - r.top) / r.height] : []; }};
        // 그 상자 안의 누른 자리에 있던 맨 안쪽 요소(`controls::Hit`): 되살린 페이지의 그 자리에 같은 것이 있을 때만 그 자리를 누른다(카드 안의 배치가 바뀌어 제목 자리에 "Remove"가 오면 누르지 않는다)
        const hit = (el) => dt && dt.nodeType === 1 ? Object.assign(hitOf(dt, true), {{ own: dt === el }}) : null;
        const msg = c ? {{ k: 'ctl', c: +c.getAttribute('data-tr-c'), tag: c.tagName.toLowerCase(), m: mods(e), ts: at(e), f: fr(c), hit: hit(c) }} : own ? {{ k: 'ctl', d: summaryDesc(own), m: mods(e), ts: at(e), f: fr(own), hit: hit(own) }} : {{ k: 'ctl', m: mods(e), ts: at(e), s: htmlSpot(e, dt), x: e.clientX + scrollX, y: e.clientY + scrollY, fr: !!closestDeep(dt, 'tr-box[data-tr-if]') }};
        const lab = closestDeep(dt, 'label'), lc = lab && lab.control;
        if (lc && !holdsDeep(lc, dt) && lc.matches(TEXTISH) && !lc.disabled && !mods(e)) {{
          const tm = setTimeout(() => {{ if (fwd && fwd.tm === tm) {{ fwd = null; send(msg); }} }}, 0);
          fwd = {{ el: lc, tm }};
          return;
        }}
        send(msg);
        return;
      }}
      // 이미지 복사본의 글자(`.t`)를 끌어 고른 끝의 눌림과 더블·세 번 클릭으로 낱말·줄을 고른 눌림은 복사본을 읽는 동작이다(살아 있는 페이지에서도 글을 고르기만 한다): 되살리지 않는다.
      // 끌지 않은 눌림(고른 글을 푸는 눌림 포함)은 예전처럼 되살린다
      if ((Math.hypot(e.clientX - downX, e.clientY - downY) > 4 || e.detail > 1) && selecting(e.target)) return;
      const [sx, sy] = copyOrigin(e.target);
      // 고정·붙는 층(`.pin`, 동결 때 화면에 머물던 머리글·목차 …)의 그림을 눌렀다: 그 층의 동결 때 문서 상자(`pin`)를 함께 보낸다. 컨트롤러는 가운데가 그 상자 안에 있는
      // 적은 컨트롤만 맞춰 본다(그 층 뒤에 가려 있던 것을 대신 누르지 않는다: 가운데가 가려 있던 것은 동결 때 적지 않았다)
      const pin = e.target.closest?.('.pin[data-x][data-y]')?.getBoundingClientRect();
      // 동결 때 적은 컨트롤이 그 자리에 없으면 컨트롤러는 그 자리의 글자 상자(`s`)로 되살린 페이지의 같은 것을 찾는다
      // 그 자리의 글자 층 글(`controls::Hit`, 글자가 없는 자리면 빈 글): 동결 때 적은 컨트롤 안을 눌렀으면 되살린 페이지의 그 자리에 그 글이 있을 때만 그 자리를 누른다
      let under = '';
      const tp = document.getElementById('p'), tpin = e.target.closest ? e.target.closest('.pin') : null;
      for (const o of tp ? tp.querySelectorAll('.t') : []) {{
        const q = o.getBoundingClientRect();
        if (o.closest('.pin') === tpin &&e.clientX >= q.left && e.clientX <= q.right && e.clientY >= q.top && e.clientY <= q.bottom) {{ under = spotNorm(o.textContent).slice(0, 200); break; }}
      }}
      const msg = {{ k: 'click', x: e.clientX + sx, y: e.clientY + sy, m: mods(e), ts: at(e), n: clickN, s: textSpot(e, sx, sy) || hotSpot(e, sx, sy), pin: pin ? [pin.left + sx, pin.top + sy, pin.width, pin.height] : [], hit: {{ text: true, name: under }} }};
      // 눌러 볼 수 있던 자리(`.h`: 단추·글자 칸 …) 위의 눌림은 곧바로 알린다. 그 밖의 글자·빈 곳의 눌림은 HTML 복사본처럼 더블·세 번 클릭이 아닌 것을 확인한 뒤에 알린다:
      // 낱말 위의 더블클릭은 그 낱말을 고르고 되살리지 않는다(둘째 눌림의 `pointerdown`이 기다리던 것을 거둔다)
      const inBox = (o) => {{ const q = o.getBoundingClientRect(); return e.clientX >= q.left && e.clientX <= q.right && e.clientY >= q.top && e.clientY <= q.bottom; }};
      if (!(tp && [...tp.querySelectorAll('.h')].some(inBox))) {{
        // 기다리는 것은 되살리기뿐이다: 앞서 누른 글자 칸은 이미 떠났다(HTML 복사본의 빈 곳 눌림과 같다). 그 사이 친 키가 떠난 칸에 들어가지 않는다
        send({{ k: 'blur', ts: msg.ts }});
        pend = setTimeout(() => {{ pend = 0; if (!selecting(null)) send(msg); }}, MULTI_CLICK_MS);
        return;
      }}
      send(msg);
    }}, true);
    // 사용자가 직접 한 입력(신뢰된 휠·키·누름·터치)의 마지막 시각: 복사본의 스크롤이 사용자가 한 것인지(우리가 저장 위치로 옮긴 것이 아닌지) 가린다
    let lastIn = 0;
    for (const t of ['wheel', 'keydown', 'pointerdown', 'mousedown', 'touchstart', 'touchmove'])
      addEventListener(t, (e) => {{ if (e.isTrusted) lastIn = Date.now(); }}, {{ capture: true, passive: true }});
    // 복사본의 맨 아래다(복사본은 전체 페이지 높이를 가진 문서라 이 아래는 복사본이 보여 줄 수 없는 곳이다)
    const atEnd = () => scrollY + document.documentElement.clientHeight >= document.documentElement.scrollHeight - 2;
    // 끝을 넘으려는 것은 끝에 가만히 있는 복사본에 입력이 또 올 때다: 스크롤이 마지막으로 움직인 지 0.7초가 안 됐으면 아직 끝으로 가는 중이다(관성으로 흐르는 휠, 누르고 있는 키).
    // 휠은 compositor가 먼저 스크롤하고 페이지의 처리기는 그 뒤에 불리므로, 처리기에서 위치가 달라져 있으면 이 입력이 움직인 것이다
    let seenY = scrollY, movedAt = 0;
    const track = () => {{ if (scrollY !== seenY) {{ seenY = scrollY; movedAt = Date.now(); }} }};
    addEventListener('scroll', track, {{ passive: true }});
    const pastEnd = () => {{ track(); return atEnd() && Date.now() - movedAt > 700; }};
    addEventListener('keydown', (e) => {{
      if (!e.isTrusted) return;
      // 복사본의 글자 칸에서 입력기가 다루는 키(조합 중, 229): 그 칸이 조합한 글을 알린다(키로 알리지 않는다)
      const ime = e.isComposing || e.keyCode === 229;
      if (ime && editing(deep(e))) return;
      // 보통 글자 키는 예전처럼 키로 알린다: 그 글자가 칸에 들어가는 입력 이벤트는 다시 알리지 않는다
      keyChar = !ime && !e.ctrlKey && !e.metaKey && !e.altKey && [...e.key].length === 1 ? e.key : '';
      // 단축키(복사·찾기 …)와 입력기 조합은 글자로 옮길 수 없다: 쳐 둔 글자가 어디에 들어갈지 알 수 없게 되었다고만 알린다.
      // 붙여넣기·잘라내기·실행 취소·지우기(⌘V·⌘X·⌘Z·⇧⌘Z·Ctrl+Y·Backspace·Delete)는 복사본이 받아 줄 수 없는, 페이지의 칸에 하는 편집이다: 되살리라고 알린다(되풀이해 주지는 않는다)
      if (e.ctrlKey || e.metaKey || e.altKey || e.isComposing) {{
        const edit = !e.isComposing && (((e.ctrlKey || e.metaKey) && !e.altKey && /^[vxzy]$/i.test(e.key)) || e.key === 'Backspace' || e.key === 'Delete');
        // ⌥·AltGr와 함께 친 글자(å, @ …)는 단축키가 아니라 글자다: 옮길 수 없는 글자(입력기 조합과 같이)로 알린다
        const typed = e.altKey && !e.metaKey && (e.key.length === 1 || e.key === 'Dead');
        if (!['Control', 'Meta', 'Alt', 'Shift'].includes(e.key)) send({{ k: 'key', key: e.isComposing || (!edit && typed) ? 'Process' : edit ? 'Edit' : 'Shortcut', ts: at(e) }});
        return;
      }}
      // 글자 칸을 누른 뒤 친 스페이스·이동 키는 그 칸의 것이다(컨트롤러가 쳐 둔 글자로 모은다): 복사본을 스크롤하지 않는다
      if (inField && !proxyOn() && ok() && (e.key === ' ' || SERVED.includes(e.key))) e.preventDefault();
      // 아래로 가는 이동 키를 복사본의 맨 아래에서 눌렀다: 복사본이 받아 줄 수 없다(스크롤 자체는 복사본이 한다)
      else if ((e.key === 'ArrowDown' || e.key === 'PageDown' || e.key === 'End' || (e.key === ' ' && !e.shiftKey)) && pastEnd()) send({{ k: 'edge', why: 'key ' + e.key }});
      // HTML 복사본의 한 줄 칸에서 친 엔터는 복사본의 양식을 보내지 않는다(그 양식의 전송 단추에 눌림이 가서 눌림으로 알려진다): 엔터는 되살린 칸에서 진짜 키로 누른다
      else if (e.key === 'Enter' && isHtml() && ok() && deep(e) && deep(e).localName === 'input') e.preventDefault();
      send({{ k: 'key', key: e.key, shift: e.shiftKey, ts: at(e) }});
    }}, true);
    // 휠로 복사본의 맨 아래에서 더 내리려 한다: 합쳐서 조금(80px) 넘게 밀어야 한다(트랙패드가 끝에서 튕기는 것은 세지 않는다). 확대(ctrl+휠)는 스크롤이 아니다
    let over = 0, overAt = 0;
    // 휠이 가리킨 자리와 민 거리도 알린다: 그 자리가 되살린 페이지의 안쪽 스크롤 칸 위였다면 되살린 뒤 그 칸을 그만큼 스크롤한다(복사본에는 그 칸이 스크롤되지 않는다)
    // HTML 복사본의 안쪽 스크롤 상자는 복사본 안에서 스스로 스크롤된다: 그 상자가 더 내려갈 수 있는 동안의 휠은 복사본의 끝을 넘으려는 것이 아니다
    const innerRoom = (el, dy) => {{
      for (; el && el.nodeType === 1 && el !== document.documentElement; el = upEl(el)) {{
        const cs = getComputedStyle(el);
        if (/(auto|scroll|overlay)/.test(cs.overflowY) && el.scrollHeight > el.clientHeight + 1 && el.scrollTop + el.clientHeight < el.scrollHeight - 1) return true;
      }}
      return false;
    }};
    const wheelPx = (e) => (e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? innerHeight : 1);
    // 이미지 복사본의 안쪽 스크롤 칸(사이드바 메뉴 같은 것. 동결 때 그 칸이 그려진 자리에 보이지 않는 표지 `.pn`이 있다) 위의 휠: 복사본에는 그 칸의 가려진 내용이 없다.
    // 그 칸이 그 방향으로 더 스크롤할 수 있었으면 복사본을 대신 스크롤하지 않고(막는다) 알린다(`pane`): 되살리고, 되살린 페이지의 그 칸에 그 휠을 이어 준다.
    // 휠마다 곧바로 보낸다: 되살린 문서가 빨리 오면(데워 둔 페이지) 복사본 문서는 첫 휠 뒤 0.1초 안에 사라져 모아 두었다 보낼 틈이 없다(실측: 둘째 묶음이 사라졌다).
    // 컨트롤러가 같은 칸의 휠을 더한다(`Cover::add_pane_wheel`). 휠을 막으려면 수동이 아닌 처리기가 필요해 그런 칸이 있는 이미지 복사본에서만 단다
    const paneAt = (x, y, dx, dy) => {{
      if (isHtml()) return null;
      const pin = document.elementFromPoint(x, y)?.closest('.pin');
      let best = null, area = Infinity;
      for (const p of document.querySelectorAll('#p i.pn')) {{
        if (p.closest('.pin') !== pin) continue;
        const r = p.getBoundingClientRect(), d = p.dataset;
        if (x < r.left || x >= r.right || y < r.top || y >= r.bottom) continue;
        const room = Math.abs(dy) >= Math.abs(dx) ? (dy > 0 ? d.d : d.u) : (dx > 0 ? d.r : d.l);
        if (room !== '1' || r.width * r.height >= area) continue;
        area = r.width * r.height; best = p;
      }}
      return best;
    }};
    const paneWheel = (e) => {{
      if (!e.isTrusted || e.ctrlKey) return;
      const f = wheelPx(e), dx = e.deltaX * f, dy = e.deltaY * f;
      if (!dx && !dy) return;
      const p = paneAt(e.clientX, e.clientY, dx, dy);
      if (!p) return;
      e.preventDefault();
      send({{ k: 'pane', i: +p.dataset.i, x: e.clientX, y: e.clientY, dx, dy }});
    }};
    const armPanes = () => {{ if (!isHtml() && document.querySelector('#p i.pn')) addEventListener('wheel', paneWheel, {{ capture: true, passive: false }}); }};
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', armPanes, {{ once: true }}); else armPanes();
    // 이미지 복사본의 되살림 앵커(`.r`)는 바인딩이 있으면 주소를 뗀다: 주소가 있으면 링크가 아닌 바탕·글자 위에서도 브라우저가 링크로 보고 아래쪽에
    // 우리 내부 주소(`…/revive`)를 띄운다(살아 있는 페이지에서는 링크 위에서만 주소가 뜬다). 눌림은 위 처리기가 알리므로 주소가 없어도 되살린다.
    // 바인딩이 없으면(컨트롤러가 붙지 않았다) 주소를 남겨 예전처럼 앵커가 되살린다. 바인딩은 문서가 열린 뒤에 놓이기도 하니 마우스가 움직일 때도 본다
    let revQuiet = false;
    const quietRevive = () => {{
      if (revQuiet || !ok() || isHtml()) return;
      const anchors = document.querySelectorAll('#p a.r[href]');
      if (!anchors.length) return;
      for (const r of anchors) r.removeAttribute('href');
      revQuiet = true;
    }};
    addEventListener('pointermove', quietRevive, {{ capture: true, passive: true }});
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', quietRevive, {{ once: true }}); else quietRevive();
    // HTML 복사본의 "이 탭 재우지 않기" 단추(id `{keep_id}`)를 `<html>`의 마지막 자식으로 옮긴다. 문서에는 `</body>` 앞에 넣어 오는데(구문 분석기는 `</body>` 뒤에 둔 것도
    // body에 넣는다), 사이트의 body에 transform·filter 같은 것이 있으면 body 안의 `position:fixed`는 뷰포트가 아니라 body를 기준으로 놓여 긴 문서의 맨 아래로 간다.
    // 우리 단추는 문서의 맨 끝에 있으므로 같은 id 가운데 마지막 것이다. 복사본의 CSP는 페이지 스크립트를 막지만 이 기록 스크립트는 격리 세계에서 돈다
    const liftKeep = () => {{
      const ks = isHtml() ? document.querySelectorAll('#{keep_id}') : [];
      const k = ks[ks.length - 1];
      if (k && k.parentNode !== document.documentElement) document.documentElement.appendChild(k);
    }};
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', liftKeep, {{ once: true }}); else liftKeep();
    // HTML 복사본은 자리 잡는 동안(`<html data-tr-settle>`) 동결 때의 화면 그대로 열린다: 전환을 끄고 애니메이션의 시작 시각을 동결 때로 옮긴 규칙이 걸린다
    // (`hybrid::sanitize::FREEZE_CSS`, 검증 대상이 찍은 화면과 같다). 문서와 자원을 다 불러온 뒤 첫 화면에서 자리를 잡는다:
    // 그때 있는 CSS 애니메이션 가운데 표지가 시작 시각을 옮긴 것만 그 시작 시각을 애니메이션 객체가 쥐게 한다(스크립트로 정한 값은 CSS가 바뀌어도 그대로다).
    // 표지가 옮기지 않은 시간 값(채움·길이·표지가 없던 애니메이션의 시작 시각)은 CSS에 맡긴다: 쥐면 그 뒤 상태(마우스 올림 등)에 따라 그 값만 바꾸는 규칙이 걸리지 않는다.
    // 옮겼는지는 표지를 거두기 전과 뒤의 시작 시각을 견주어 안다(그 사이 그리기가 없다). 값을 쥐지 않고 끝나 목록에 없는 것은 잠깐 채움을 걸어(`data-tr-grab`)
    // 목록에 올려 같이 본다. 페이지가 `style`에 `!important`로 적은 애니메이션 때문에 시작 시각을 `style`에 덧붙인 요소(`data-tr-st`, `hybrid::sanitize`)는
    // 표지를 거둘 때 원래 `style`로 되돌린다. 그 뒤로는 전환이 돌고, 상태에 따라 새로 붙는 애니메이션은 살아 있는 페이지처럼 처음부터 돈다.
    // 표지를 거두며 CSS가 정한 재생 상태가 바뀐 것(동결 때 스크립트가 멈추거나 튼 것)은 그 상태로 되돌린다.
    // 크로미움은 표지를 거둘 때(CSS의 시작 시각이 바뀐다) 끝난 애니메이션의 값을 CSS의 시작 시각으로 한 번 셈해 그 요소의 스타일에 남긴다(실측: 끝난 등장 애니메이션이
    // 중간 값에 멈춰 보였다). 그래서 쥔 애니메이션의 요소마다 인라인 스타일을 잠깐 건드려(사용자 정의 속성 하나를 넣었다 뺀다) 스타일을 다시 셈하게 한다.
    // 모든 일은 한 번에(그리기 사이 없이) 한다. 이 스크립트가 없으면(컨트롤러가 붙지 않았다) 복사본은 자리 잡는 모습 그대로 남는다(예전처럼 움직이지 않는다)
    const settle = () => {{
      const de = document.documentElement;
      if (!de || !de.hasAttribute('data-tr-settle')) return;
      const css = (a) => typeof CSSAnimation !== 'undefined' && a instanceof CSSAnimation && !!a.effect;
      // 본 애니메이션 → [자리 잡는 동안의 시작 시각, 그때의 재생 상태(채움을 걸어 목록에 올린 것은 null)]
      const held = new Map();
      // 문서의 목록(`document.getAnimations()`)에는 그림자 루트 안의 애니메이션이 없다(실측): 루트마다 모은다. 복사본의 그림자 루트는 모두 열린 것이다
      const roots = [document];
      const anims = () => roots.flatMap((r) => r.getAnimations());
      try {{
        for (let i = 0; i < roots.length; i++) for (const el of roots[i].querySelectorAll('*')) if (el.shadowRoot) roots.push(el.shadowRoot);
        for (const a of anims()) if (css(a)) held.set(a, [a.effect.getTiming().delay, a.playState]);
        de.setAttribute('data-tr-grab', '');
        // 채움을 건 동안만 목록에 오르는 것은 값을 쥐지 않고 끝난 것이다
        for (const a of anims()) if (css(a) && !held.has(a)) held.set(a, [a.effect.getTiming().delay, null]);
      }} catch (e) {{}}
      de.removeAttribute('data-tr-grab');
      de.removeAttribute('data-tr-settle');
      try {{
        for (const r of roots) for (const el of r.querySelectorAll('[data-tr-st]')) {{ el.setAttribute('style', el.getAttribute('data-tr-st')); el.removeAttribute('data-tr-st'); }}
      }} catch (e) {{}}
      try {{
        // 표지 없이 셈한 스타일로(목록을 읽으면 스타일을 다시 셈한다) 시작 시각이 달라진 것만 표지가 옮긴 것이다
        anims();
        const els = new Set();
        for (const [a, [d, s]] of held) {{
          if (a.effect.getTiming().delay !== d) a.effect.updateTiming({{ delay: d }});
          if (s && a.playState !== s) {{ if (s === 'paused') a.pause(); else if (s === 'running') a.play(); }}
          if (a.effect.target) els.add(a.effect.target);
        }}
        for (const el of els) if (el.style) el.style.setProperty('--tr-settled', '1');
        getComputedStyle(de).color;
        for (const el of els) if (el.style) {{ el.style.removeProperty('--tr-settled'); if (!el.style.length) el.removeAttribute('style'); }}
      }} catch (e) {{}}
    }};
    const settleSoon = () => requestAnimationFrame(settle);
    if (document.readyState === 'complete') settleSoon(); else addEventListener('load', settleSoon, {{ once: true }});
    // 불러오기가 끝나지 않아도 오래(10초) 기다리지는 않는다(가려진 탭은 보일 때 첫 화면에서)
    setTimeout(settleSoon, 10000);
    addEventListener('wheel', (e) => {{
      if (!e.isTrusted || e.ctrlKey) return;
      // 안쪽 칸 위의 휠은 위(`pane`)가 맡는다
      if (paneAt(e.clientX, e.clientY, e.deltaX * wheelPx(e), e.deltaY * wheelPx(e))) {{ over = 0; return; }}
      if (!(e.deltaY > 0 && pastEnd()) || (isHtml() && innerRoom(deep(e), e.deltaY))) {{ over = 0; return; }}
      const now = Date.now();
      if (now - overAt > 600) over = 0;
      overAt = now;
      const f = wheelPx(e);
      over += e.deltaY * f;
      if (over >= 80) {{ const dy = over; over = 0; send({{ k: 'edge', why: 'wheel at the end', x: e.clientX, y: e.clientY, dx: e.deltaX * f, dy }}); }}
    }}, {{ capture: true, passive: true }});
    // 복사본이 보여 줄 수 없는 곳(잘린 아래쪽, 찍지 못한 구간: 회색 `.g`) 가까이(1500px)까지 사용자가 스크롤했다
    const nearGap = () => {{
      const lo = scrollY, hi = scrollY + innerHeight + 1500;
      if (isHtml()) return false;
      for (const g of document.querySelectorAll('body > #p > div.g')) {{
        const r = g.getBoundingClientRect(), top = r.top + scrollY;
        if (top < hi && top + r.height > lo) return true;
      }}
      return false;
    }};
    let tm = 0, frameW = innerWidth, frameH = innerHeight, resizedAt = null;
    // Some compositors deliver the clamp's scroll event after the resize frame.
    // Only suppress that position, not the next user movement away from it.
    const sizeChanged = () => innerWidth !== frameW || innerHeight !== frameH;
    addEventListener('resize', () => {{ if (sizeChanged()) {{ frameW=innerWidth; frameH=innerHeight; resizedAt=[scrollX,scrollY]; }} }});
    addEventListener('scroll', () => {{
      clearTimeout(tm);
      const tellScroll = () => send({{ k: 'scroll', x: Math.round(scrollX), y: Math.round(scrollY), h: innerHeight }});
      const p = viewportCopy();
      if (p) {{
        // The native scrollbar is the destination, not the position of the pinned picture.
        // Restoring the saved position on open must not wake the tab.
        tellScroll();
        const clamp = sizeChanged() || (resizedAt && resizedAt[0] === scrollX && resizedAt[1] === scrollY);
        resizedAt = null;
        if (!clamp && (Math.abs(scrollX + p.offsetLeft) > 1 || Math.abs(scrollY + p.offsetTop) > 1)) send({{ k: 'edge', why: 'left the saved viewport' }});
        return;
      }}
      tm = setTimeout(() => {{
        tellScroll();
        // 우리가 저장 위치로 옮긴 스크롤(탭을 열 때)은 사용자가 한 것이 아니다: 사용자의 입력이 바로 앞에 있을 때만 센다
        if (Date.now() - lastIn < 2000 && nearGap()) send({{ k: 'edge', why: 'scrolled near a gap' }});
      }}, 50);
    }}, {{ passive: true }});
  }} catch (e) {{}}
}})()"#,
        // 기본 호스트와 확대 단계의 호스트(`frozen_url::zoom_base`) 모두 복사본이다
        bases = serde_json::to_string(&crate::frozen_url::all_bases(base)).unwrap_or_default(),
        bind = BINDING,
        keep_id = crate::frozen_page::HTML_KEEP_ID,
        served = serde_json::to_string(&SERVED_KEYS).unwrap_or_default(),
        not_a_key = serde_json::to_string(&NOT_A_KEY).unwrap_or_default(),
        media = serde_json::to_string(&MEDIA_KEY_PREFIX).unwrap_or_default(),
        row = controls::ROW_JS,
        spot = controls::SPOT_JS,
        hit = controls::HIT_JS
    )
}

/// 새 문서 스크립트: 되살린 문서가 만들어지는 즉시 뷰포트를 복사본의 화면으로 덮는다. `cfg`: `{ b64, token, until, orig, dpr, hard, pane }` JSON.
/// `pane`: 안쪽 칸 위의 휠로 되살렸으면 그 칸이 덮개 화면에 그려진 자리(뷰포트 좌표 `[x, y, w, h]`), 아니면 null.
pub(crate) fn cover_script(cfg: &str) -> String {
    format!(
        r#"(() => {{
  const cfg = {cfg};
  try {{
    if (window !== top || globalThis.__trCover || Date.now() > cfg.until) return;
    const ct = document.contentType;
    if (ct && ct !== 'text/html' && ct !== 'application/xhtml+xml') return;
    // 이 되살림이 가려던 바로 그 문서일 때만(리다이렉트로 다른 곳에 닿았거나 사용자가 다른 링크로 갔으면 덮지 않는다)
    const u = new URL(location.href), o = new URL(cfg.orig);
    if (u.origin !== o.origin || u.pathname !== o.pathname || u.search !== o.search) return;
    const st = {{ live: true, wx: 0, wy: 0, px: 0, py: 0, drawn: false, q: [], tm: 0 }};
    globalThis.__trCover = st;
    globalThis.__trCoverUp = true;
    const host = document.createElement('div');
    host.style.cssText = 'all:initial;position:fixed;left:0;top:0;right:0;bottom:0;z-index:2147483647;display:block;margin:0;padding:0;border:0;overflow:hidden;background:transparent;opacity:1;cursor:default;contain:strict';
    const root = host.attachShadow({{ mode: 'closed' }});
    const cv = document.createElement('canvas');
    cv.style.cssText = 'display:block;position:absolute;left:0;top:0;width:100%;height:100%;user-select:none;-webkit-user-select:none';
    root.appendChild(cv);
    // 글자 칸을 누른 뒤에 되살렸으면(`cfg.field`) 입력기가 받을 보이지 않는 칸을 덮개 안에 두고 초점을 준다: 덮개 위에서 친 한글도 그 칸에서 조합되고,
    // 그 칸이 조합 중인 글(`u`)과 확정한 글(`e`)을 알린다. 이 칸이 없으면 조합은 숨은 페이지에 들어가거나(키로 막을 수 없다) 낱자로 흩어진다.
    // 덮개 아래에서 다시 누른 칸이 초점을 가져가면 여기서 하던 조합은 확정되고, 그 뒤의 조합은 그 칸이 받는다
    let ime = null;
    if (cfg.field) {{
      ime = document.createElement('input');
      ime.setAttribute('autocomplete', 'off'); ime.setAttribute('aria-hidden', 'true'); ime.tabIndex = -1; ime.spellcheck = false;
      ime.style.cssText = 'position:absolute;left:0;top:0;width:1px;height:1px;opacity:0;pointer-events:none;border:0;padding:0;margin:0';
      ime.addEventListener('compositionupdate', (e) => emit({{ k: 'ime', ime: 'u', key: e.data || '' }}));
      ime.addEventListener('compositionend', (e) => emit({{ k: 'ime', ime: 'e', key: e.data || '' }}));
      root.appendChild(ime);
    }}
    const imeOn = () => !!ime && st.live && root.activeElement === ime;
    // 그림은 비동기로 풀린다(`createImageBitmap`). 첫 응답에 본문이 든 페이지는 그 전에 첫 그림을 그려 맨 위 화면이 한 프레임 비쳤다.
    // 본문이 오기 전이면 head에 렌더 차단 표지를 넣어 그림을 그릴 때까지 새 문서의 첫 그림을 미룬다: 그동안 크로미움은 앞 화면(복사본)을 그대로 둔다.
    // (문서 내용을 `visibility`로 숨기면 그 대신 흰 화면 한 프레임이 나갔다)
    let held = null;
    const hold = (de) => {{
      if (held || st.drawn || !st.live) return;
      const head = de.querySelector(':scope > head');
      if (!head || document.body) return;
      held = document.createElement('link');
      held.rel = 'expect'; held.href = '#__trCoverDrawn'; held.setAttribute('blocking', 'render');
      head.appendChild(held);
      // 그림이 끝내 풀리지 않아도 페이지를 오래 막지 않는다
      setTimeout(unhold, 1500);
    }};
    const unhold = () => {{
      if (!held) return;
      const h = held; held = null;
      try {{ h.remove(); }} catch (e) {{}}
    }};
    // 문서 뼈대가 생기는 대로 올린다(파서가 만든 head 뒤에 붙여 `firstElementChild`가 head인 문서를 해치지 않는다)
    const mount = () => {{
      const de = document.documentElement;
      if (!de) return false;
      if (de.contains(host)) return true;
      const head = de.querySelector(':scope > head') || de.querySelector(':scope > body');
      if (!head) return false;
      de.insertBefore(host, head.tagName === 'HEAD' ? head.nextSibling : head);
      hold(de);
      if (ime) ime.focus({{ preventScroll: true }});
      return true;
    }};
    const tryMount = () => {{ try {{ return mount(); }} catch (e) {{ return false; }} }};
    if (!tryMount()) {{
      const mo = new MutationObserver(() => {{ if (tryMount()) mo.disconnect(); }});
      mo.observe(document, {{ childList: true, subtree: true }});
      setTimeout(() => mo.disconnect(), 8000);
    }}
    const send = (o) => {{ o.src = 'cover'; o.t = cfg.token; try {{ if (typeof globalThis.{bind} === 'function') {{ globalThis.{bind}(JSON.stringify(o)); return true; }} }} catch (e) {{}} return false; }};
    const flush = () => {{ while (st.q.length) {{ if (!send(st.q[0])) return; st.q.shift(); }} }};
    const emit = (o) => {{
      st.q.push(o); flush();
      if (st.q.length && !st.tm) st.tm = setInterval(() => {{ flush(); if (!st.q.length || !st.live) {{ clearInterval(st.tm); st.tm = 0; }} }}, 40);
    }};
    const mods = (e) => (e.shiftKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.altKey ? 4 : 0) | (e.metaKey ? 8 : 0);
    const eat = (e) => {{ e.stopImmediatePropagation(); if (e.cancelable) e.preventDefault(); }};
    // 사용자의 진짜 입력인가. 컨트롤러가 덮개 아래 페이지에 진짜 입력을 보내는 동안(`st.pass`: 복사본에서 친 엔터·단축키, 다른 사이트 프레임의 눌림 …)은
    // 막지 않고 페이지에 그대로 둔다(`KEY_PASS`)
    st.pass = false;
    const mine = (e) => st.live && e.isTrusted && !st.pass;
    const on = (t, f, o) => addEventListener(t, f, o || true);
    // Stop following End on the next input, even if the controller hasn't received it yet.
    st.input = 0;
    for (const t of ['keydown', 'wheel', 'pointerdown', 'touchstart'])
      on(t, (e) => {{ if (mine(e)) st.input++; }}, {{ capture: true, passive: true }});
    // 덮개가 떠 있는 동안 사용자의 진짜 입력(신뢰된 이벤트)은 하나도 아래 페이지에 닿지 않는다. 덮개 아래에서 다시 누르는 것은 페이지 안에서 보내는
    // 이벤트라(`REPLAY_PRESS`, 신뢰되지 않는다) 여기서 막지 않는다. 덮개는 그동안에도 비켜서지 않는다
    const mouse = ['mousedown', 'mouseup', 'mousemove', 'mouseover', 'mouseout', 'mouseenter', 'mouseleave', 'pointerdown', 'pointerup', 'pointermove', 'pointerover', 'pointerout', 'pointerenter', 'pointerleave', 'dblclick', 'contextmenu', 'auxclick', 'dragstart', 'selectstart'];
    for (const t of mouse) on(t, (e) => {{ if (mine(e)) eat(e); }});
    on('click', (e) => {{
      if (!mine(e)) return;
      eat(e);
      // 눌림의 페이지 시각: 덮개 아래에서 다시 누르는 처리기가 페이지를 붙잡은 동안 누른 것인지 가린다(`Cover::pressing`). 그동안 누른 것은 처리기가 끝난 뒤에야 여기에 닿는다
      if (e.button === 0) emit({{ k: 'click', x: e.clientX, y: e.clientY, m: mods(e), ts: performance.timeOrigin + e.timeStamp }});
    }});
    // 휠: 이미지 복사본의 안쪽 칸 위의 휠로 되살렸으면(`cfg.pane`: 그 칸이 덮개 화면에서 그려진 자리) 그 자리 위의 휠은 그 칸의 것(`px`·`py`), 나머지는 페이지의 것이다
    on('wheel', (e) => {{
      if (!mine(e) || e.ctrlKey) return;
      eat(e);
      const f = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? innerHeight : 1, p = cfg.pane;
      if (p && e.clientX >= p[0] && e.clientX < p[0] + p[2] && e.clientY >= p[1] && e.clientY < p[1] + p[3]) {{ st.px += e.deltaX * f; st.py += e.deltaY * f; }}
      else {{ st.wx += e.deltaX * f; st.wy += e.deltaY * f; }}
    }}, {{ capture: true, passive: false }});
    // 페이지가 받지 않는 브라우저 명령(찾기·주소창·새로 고침·탭과 창·확대·저장·인쇄·뒤로·앞으로, F 키): 덮개는 그 키를 페이지에 보내지 않되 기본 동작(브라우저의 명령)은 막지 않는다.
    // 맥의 뒤로·앞으로는 ⌘[·⌘]와 ⌘←·⌘→다. 그 밖의 키는 수정 키가 있든 없든 기본 동작까지 막는다: 숨은 페이지의 초점 칸에 붙여넣기·지우기·실행 취소·전체 선택 같은 편집이 일어나지 않는다
    const mac = /Mac|iPhone|iPad/.test(navigator.platform);
    const browserKey = (e) => {{
      if (/^F[0-9]+$/.test(e.key)) return true;
      if (e.altKey || !(mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey)) return false;
      return /^(Key[FGLRTNWQDPS]|Digit[0-9]|Equal|Minus|BracketLeft|BracketRight|Comma)$/.test(e.code || '')
        || (mac && /^Arrow(Left|Right)$/.test(e.key));
    }};
    // 마지막으로 편집 단축키로 알린 키의 시각: 그 키가 부른 붙여넣기·잘라내기 이벤트를 한 번 더 알리지 않는다
    let editAt = -1e9;
    on('keydown', (e) => {{
      if (!mine(e)) return;
      e.stopImmediatePropagation();
      // 입력기가 다루는 키(조합 중, 229)는 보이지 않는 칸이 조합한다: 막지도 알리지도 않는다(조합된 글은 그 칸이 알린다)
      if (imeOn() && (e.isComposing || e.keyCode === 229)) return;
      if (e.cancelable && !browserKey(e)) e.preventDefault();
      // 칸을 고칠 수 있는 편집 단축키(⌘V·⌘X·⌘Z·⇧⌘Z·Ctrl+Y·지우기, 맥의 Ctrl+H·D·K·T·O)는 `Edit`, ⌥·AltGr와 함께 친 글자는 `Process`(옮길 수 없는 글자)로
      // 알려 쳐 둔 글자를 버리게 하고, 칸을 바꾸지 않는 단축키(복사·전체 선택·브라우저 명령 …)는 `Shortcut`으로 알린다
      if (e.ctrlKey || e.metaKey || e.altKey) {{
        const edit = (((e.ctrlKey || e.metaKey) && !e.altKey && /^[vxzy]$/i.test(e.key)) || e.key === 'Backspace' || e.key === 'Delete'
          || (mac && e.ctrlKey && !e.metaKey && !e.altKey && /^[hdkto]$/i.test(e.key)));
        const typed = e.altKey && !e.metaKey && (e.key.length === 1 || e.key === 'Dead');
        if (edit) editAt = e.timeStamp;
        if (!['Control', 'Meta', 'Alt', 'Shift'].includes(e.key)) emit({{ k: 'key', key: edit ? 'Edit' : typed ? 'Process' : 'Shortcut' }});
        return;
      }}
      // Measure only for paging keys. The root's client height excludes a classic horizontal bar.
      const page = e.key === 'PageDown' || e.key === 'PageUp' || e.key === ' ';
      const vh = page ? (document.scrollingElement?.clientHeight || innerHeight) : 0;
      emit({{ k: 'key', key: e.key, shift: e.shiftKey, dy: st.wy, n: st.input, vh }});
    }});
    for (const t of ['keyup', 'keypress']) on(t, (e) => {{ if (mine(e)) eat(e); }});
    // 키 말고 숨은 초점 칸을 고치는 길도 막는다: 메뉴·오른쪽 클릭의 붙여넣기·잘라내기(`Edit`로 알린다. 편집 단축키가 부른 것은 이미 알렸다),
    // 입력기 밖에서 들어온 글자(`insertText`: 받아쓰기·이모지 창 …, 확정한 글로 쳐 둔 글자에 모은다), 그 밖의 입력(메뉴의 실행 취소 …: `Edit`), 끌어 놓기(`Edit`).
    // 입력기 조합(`insertComposition…`)은 막을 수 없다: 보이지 않는 칸이 받거나(`cfg.field`), 그 키를 `Process`로 알렸다
    const edited = (e) => {{ if (e.timeStamp - editAt > 300) emit({{ k: 'key', key: 'Edit' }}); }};
    for (const t of ['paste', 'cut']) on(t, (e) => {{ if (!mine(e)) return; eat(e); edited(e); }});
    on('copy', (e) => {{ if (mine(e)) eat(e); }});
    on('beforeinput', (e) => {{
      if (!mine(e)) return;
      eat(e);
      const it = e.inputType || '';
      if (it === 'insertText' && e.data) emit({{ k: 'ime', ime: 'e', key: e.data }});
      else if (!it.startsWith('insertComposition')) edited(e);
    }});
    for (const t of ['dragenter', 'dragover', 'dragleave']) on(t, (e) => {{ if (mine(e)) eat(e); }});
    on('drop', (e) => {{ if (!mine(e)) return; eat(e); emit({{ k: 'key', key: 'Edit' }}); }});
    const done = () => {{
      st.live = false; globalThis.__trCoverUp = false;
      unhold();
      try {{ host.remove(); }} catch (e) {{}}
    }};
    st.freeze = () => {{
      const root = document.scrollingElement || document.documentElement;
      return {{ wx: st.wx, wy: st.wy, px: st.px, py: st.py, drawn: st.drawn, bottom: Math.max(0, root.scrollHeight - root.clientHeight) }};
    }};
    // 덮개를 걷는다: 페이지가 최종 자리에서 그려졌을 시간을 두 프레임 주고 짧게 흐려지며 사라진다(숨겨진 탭이면 바로)
    st.reveal = () => new Promise((resolve) => {{
      let finished = false;
      const end = () => {{ if (finished) return; finished = true; done(); resolve(true); }};
      if (document.visibilityState !== 'visible') return end();
      requestAnimationFrame(() => requestAnimationFrame(() => {{
        if (finished) return;
        host.style.transition = 'opacity 90ms linear';
        host.style.pointerEvents = 'none';
        host.style.opacity = '0';
        st.live = false; globalThis.__trCoverUp = false;
        setTimeout(end, 110);
      }}));
      setTimeout(end, 500);
    }});
    st.abort = (t) => {{ if (t && t !== cfg.token) return false; done(); return true; }};
    // 이 덮개의 표지: 컨트롤러는 덮개 아래의 문서가 되살린 그 문서인지 이것으로 본다(`COVER_SCROLL`)
    st.token = cfg.token;
    // 덮개 아래를 들여다본다(`see_through`·`REPLAY_PRESS`): 한 번의 동기 평가 동안만 덮개가 눌림 판정에서 빠져 페이지의 요소 찾기(`elementFromPoint`)가
    // 덮개 아래의 요소를 본다. 같은 평가 안에서 되돌리므로 그 사이에 사용자의 입력이 끼어들지 않는다
    st.see = (on) => {{ if (!st.live) return false; host.style.pointerEvents = on ? 'none' : 'auto'; return true; }};
    // 뒤로-앞으로 캐시에서 돌아온 문서: 이 덮개의 되살림은 이 문서를 떠날 때 끝났다(컨트롤러는 이 덮개의 자리를 거뒀다). 남은 덮개는 그 자리에서 걷는다
    on('pageshow', (e) => {{ if (e.persisted && (st.live || host.isConnected)) done(); }});
    // 컨트롤러와 상관없이 정해진 시간이 지나면 스스로 사라진다(컨트롤러가 덮개를 잊어도 입력을 영영 가로채지 않는다)
    setTimeout(() => {{ if (st.live || host.isConnected) done(); }}, cfg.hard > 0 ? cfg.hard : 25000);
    const bin = atob(cfg.b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    createImageBitmap(new Blob([bytes], {{ type: 'image/jpeg' }})).then((bm) => {{
      if (!st.live) return;
      cv.width = bm.width; cv.height = bm.height;
      // 복사본의 화면 배율과 지금 배율이 같으면 1:1, 다르면(쪽 확대 수준이 사이트마다 다르다) 뷰포트에 맞춰 늘인다
      if (Math.abs(devicePixelRatio - cfg.dpr) < 0.01) {{ cv.style.width = (bm.width / cfg.dpr) + 'px'; cv.style.height = (bm.height / cfg.dpr) + 'px'; }}
      cv.getContext('2d').drawImage(bm, 0, 0);
      st.drawn = true;
      unhold();
    }}).catch(() => {{ done(); }});
  }} catch (e) {{}}
}})()"#,
        cfg = cfg,
        bind = BINDING
    )
}

/// 덮개가 진짜 입력을 페이지에 그대로 두게 하거나(`on`) 다시 막는다(`st.pass`). `field`면 붙들어 둔 글자 칸(`__trTarget`)에 초점이 있을 때만,
/// 아니면 글자 칸에 초점이 없을 때만 둔다(아니면 false): 초점은 열린 그림자 루트와 같은 출처 iframe 안까지 본다.
/// `tok`이 있으면 키 묶음의 첫 키(`first`)가 문서에 표를 적고, 그 뒤의 키는 그 표가 있는 같은 문서일 때만 둔다(키가 문서를 옮겼으면 false).
/// 덮개가 없거나 걷혔으면 할 일 없이 true.
const KEY_PASS: &str = concat!(
    "((on, field, tok, first) => {",
    deep_js!(),
    r#"
  if (tok) { if (first) globalThis.__trKeyTok = tok; else if (globalThis.__trKeyTok !== tok) return false; }
  const focused = () => {
    let a = deepActive();
    for (let d = 0; a && /^i?frame$/.test(a.localName) && d < 8; d++) {
      let n = null, seen = false;
      try { const doc = a.contentDocument; if (doc) { seen = true; n = doc.activeElement; while (n && n.shadowRoot && n.shadowRoot.activeElement) n = n.shadowRoot.activeElement; } } catch (e) {}
      if (!seen) return a;
      if (!n || n === n.ownerDocument.body) break;
      a = n;
    }
    return a;
  };
  if (on && field && deepActive() !== globalThis.__trTarget) return false;
  if (on && !field) {
    const a = focused();
    // 다른 출처 iframe 안에 초점이 있으면 무엇에 있는지 볼 수 없다: 글자 칸일 수 있으니 멈춘다
    if (a && (/^i?frame$/.test(a.localName) || a.isContentEditable || /^(textarea|select)$/.test(a.localName) || (a.localName === 'input' && !/^(button|submit|reset|image|checkbox|radio|file|range|color)$/.test(a.type)))) return false;
  }
  const s = globalThis.__trCover;
  if (s && s.live) s.pass = !!on;
  return true;
})"#
);

/// 되살린 페이지에 누를 진짜 키 하나.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LiveKey {
    key: String,
    code: String,
    vk: u32,
    text: Option<String>,
    shift: bool,
}

impl LiveKey {
    /// 이름 있는 키(Enter·Tab·Escape …)나 글자 하나. 모르는 키는 None.
    pub(crate) fn from_key(key: &str, shift: bool) -> Option<LiveKey> {
        let mut cs = key.chars();
        let (code, vk, text) = match (cs.next(), cs.next()) {
            (Some(c), None) if !c.is_control() => {
                let up = c.to_ascii_uppercase();
                let (code, vk) = match c {
                    'a'..='z' | 'A'..='Z' => (format!("Key{up}"), up as u32),
                    '0'..='9' => (format!("Digit{c}"), c as u32),
                    ' ' => ("Space".into(), 32),
                    _ => (String::new(), 0),
                };
                (code, vk, Some(key.to_string()))
            }
            _ => match key {
                "Enter" => ("Enter".into(), 13, Some("\r".to_string())),
                "Tab" => ("Tab".into(), 9, None),
                "Escape" => ("Escape".into(), 27, None),
                "Backspace" => ("Backspace".into(), 8, None),
                "Delete" => ("Delete".into(), 46, None),
                _ => return None,
            },
        };
        Some(LiveKey { key: key.to_string(), code, vk, text, shift })
    }

    pub(crate) fn named(key: &str) -> LiveKey {
        LiveKey::from_key(key, false).unwrap_or(LiveKey { key: key.into(), code: key.into(), vk: 0, text: None, shift: false })
    }

    /// 크롬이 키 하나에 보내는 차례: 누름(글자면 그 글자를 넣는 `keyDown`, 아니면 `rawKeyDown`)과 뗌.
    fn events(&self) -> [Value; 2] {
        let mods = if self.shift { 8 } else { 0 };
        let mut down = json!({ "type": if self.text.is_some() { "keyDown" } else { "rawKeyDown" }, "key": self.key, "code": self.code, "windowsVirtualKeyCode": self.vk, "modifiers": mods });
        if let Some(t) = &self.text {
            down["text"] = json!(t);
            down["unmodifiedText"] = json!(t);
        }
        [down, json!({ "type": "keyUp", "key": self.key, "code": self.code, "windowsVirtualKeyCode": self.vk, "modifiers": mods })]
    }
}

/// 동결 때 적은 iframe 상자 `f`(문서 좌표)와 같은 주소(출처·경로·질의)이고 상자가 8px 안에서 같은 프레임이 되살린 페이지에 하나 있으면,
/// 그 안의 누른 자리(문서 좌표 `px`·`py`, 상자 안 자리는 그대로)의 뷰포트 좌표 `{ at: [x, y] }`. 그 자리가 화면 밖이거나 그 프레임이 맨 위가 아니면(덮개는 빼고 본다) `{ why }`.
const FRAME_AT: &str = r#"((f, px, py) => {
  if (document.readyState !== 'complete') return { wait: true, why: 'the page did not finish loading' };
  const key = (u) => { try { const x = new URL(u, document.baseURI); return x.origin + x.pathname + x.search; } catch (e) { return ''; } };
  const want = key(f.src), near = (a, b) => Math.abs(a - b) <= 8;
  const hits = [...document.querySelectorAll('iframe')].filter((el) => {
    if (key(el.src) !== want) return false;
    const r = el.getBoundingClientRect();
    return near(r.left + scrollX, f.x) && near(r.top + scrollY, f.y) && near(r.width, f.w) && near(r.height, f.h);
  });
  if (hits.length !== 1) return { why: hits.length ? 'more than one frame like it' : 'no frame like it at that place' };
  const el = hits[0], r = el.getBoundingClientRect();
  const x = r.left + (px - f.x), y = r.top + (py - f.y);
  if (x < 1 || y < 1 || x >= innerWidth - 1 || y >= innerHeight - 1) return { why: 'the spot is off screen' };
  const s = globalThis.__trCover, on = !!(s && s.see && s.see(true));
  let t = null;
  try { t = document.elementFromPoint(x, y); } finally { if (on) s.see(false); }
  if (t !== el) return { why: 'the frame is covered at that spot' };
  globalThis.__trPressEl = el;
  return { at: [x, y] };
})"#;

pub(crate) const COVER_FREEZE: &str = "(() => { const s = globalThis.__trCover; return s && s.freeze ? s.freeze() : null; })()";
pub(crate) const COVER_REVEAL: &str = "(() => { const s = globalThis.__trCover; return s && s.reveal ? s.reveal() : false; })()";
pub(crate) const COVER_ABORT: &str = "(() => { const s = globalThis.__trCover; return s && s.abort ? s.abort() : false; })()";
/// 덮개 아래의 문서가 되살린 그 문서일 때만 창을 스크롤한다(`by`면 그만큼 더, 아니면 그 자리로). 그 문서인지는 덮개의 표지(`tok`)로 본다.
/// 덮개가 올라가지 못한 문서(덮개 스크립트가 그 문서에서 돌지 않았다)는 원래 주소(`orig`)의 출처·경로·질의가 같을 때만. 아니면 null(스크롤하지 않는다).
/// 확인과 스크롤을 한 번의 평가에서 하므로 그 사이에 다른 문서가 들어설 틈이 없다.
const COVER_SCROLL: &str = r#"((tok, orig, x, y, by, follow) => {
  const s = globalThis.__trCover;
  if (s) { if (s.token !== tok || (!s.live && globalThis.__trUserScroll)) return null; }
  else {
    try { const a = new URL(location.href), b = new URL(orig); if (a.origin !== b.origin || a.pathname !== b.pathname || a.search !== b.search) return null; } catch (e) { return null; }
  }
  if (follow !== null) {
    // A native scrollbar drag can move the page without a DOM pointer event.
    // Keep that new position; only an absolute horizontal target can be retried.
    const [input, lastX, lastY] = follow;
    if (s?.input !== input || document.hidden) return null;
    if (Math.round(scrollX) !== lastX || Math.round(scrollY) !== lastY)
      return { x: Math.round(scrollX), y: Math.round(scrollY), input: null };
    scrollTo({ left: by[0] ? scrollX : x, top: s.freeze().bottom, behavior: 'instant' });
  } else {
    scrollTo({ left: by[0] ? scrollX + x : x, top: by[1] ? scrollY + y : y, behavior: 'instant' });
  }
  return { x: Math.round(scrollX), y: Math.round(scrollY), input: document.hidden ? null : s?.input };
})"#;

/// 덮개 아래에서 `PREPARE_CLICK`가 붙든 요소를 누른다(사용자 활성화와 함께 부른다: `page::call_top_as_user`). 덮개는 비켜서지 않는다: 그 자리 (x, y)의 맨 위 요소는
/// 이 평가 안에서만 덮개를 빼고 보고(`st.see`), 그것이 그 요소(나 그 안·밖 짝)가 아니면 누르지 않고 null을 돌려준다(가려졌다).
/// 그 요소가 쓸 수 없는 컨트롤(`:disabled`)이면 누르지 않고 `{ disabled: true }`. 누르면 `{ tag, t0, t1 }`(이벤트를 보내기 시작한 때와 끝낸 때의 페이지 시각).
/// 크롬이 마우스 눌림에 보내는 차례대로 포인터·마우스 이벤트(올라감·움직임·누름·뗌·`click`)를 그 자리의 요소에 보내고, `mousedown`의 기본 동작처럼 초점을 옮긴다
/// (글자 칸은 초점을 받는다). `click`은 그 요소의 기본 동작(단추·양식 전송·체크 상자·링크)을 일으킨다. 이 이벤트들은 신뢰되지 않으므로 덮개가 막지 않고,
/// 사용자가 이 페이지를 만진 것(`js::TRACKER`)으로 세지 않는다. 사용자가 처음 누른 때의 칸 값(`__trAct`)은 사용자가 누른 것처럼 적는다.
/// 그 자리의 맨 위 요소와 품기는 열린 그림자 루트 안까지 본다(`controls`의 `deep_js!`): 그림자 루트 안의 단추를 누른다.
const REPLAY_PRESS: &str = concat!(
    r#"((x, y, want) => {"#,
    deep_js!(),
    opt_key_js!(),
    r#"
  const el = globalThis.__trTarget;
  if (!el || !el.isConnected) return null;
  const s = globalThis.__trCover;
  const on = !!(s && s.see && s.see(true));
  let t = null;
  try { t = deepAt(x, y); } finally { if (on) s.see(false); }
  if (!t || (!holds(el, t) && !holds(t, el))) return null;
  // 사용자가 복사본에서 그 컨트롤 자신의 빈 곳을 눌렀는데 지금 그 자리에 그 안의 다른 것이 왔다(`controls::PREPARE_CLICK`): 그 컨트롤에 바로 보낸다
  const own = globalThis.__trAt === el;
  globalThis.__trAt = null;
  const at = !own && holds(el, t) ? t : el;
  // 살아 있는 페이지에서 쓸 수 없는 컨트롤(`disabled`, 쓸 수 없는 fieldset 안)은 크롬도 눌러지지 않는다: 아무것도 보내지 않는다.
  // `aria-disabled`는 보이는 모습일 뿐이라(크롬은 click을 보낸다) 여기서 가리지 않는다
  const off = (n) => !!n && n.matches(':disabled');
  if (off(el) || off(at.closest('button,input,select,textarea,option,optgroup'))) return { disabled: true };
  // 이벤트를 보내기 시작한 때와 끝낸 때(페이지 시각): 그동안(처리기가 페이지를 붙잡은 동안) 덮개 위에서 같은 것을 누른 것은 같은 눌림이다(`Cover::pressing`)
  const t0 = performance.timeOrigin + performance.now();
  try { if (typeof globalThis.__trTakeAct === 'function') globalThis.__trTakeAct(); } catch (e) {}
  const base = { bubbles: true, cancelable: true, composed: true, view: window, detail: 1, button: 0, clientX: x, clientY: y, screenX: screenX + x, screenY: screenY + y };
  const ptr = (type, buttons, more) => at.dispatchEvent(new PointerEvent(type, Object.assign({}, base, { detail: 0, buttons, pointerId: 1, pointerType: 'mouse', isPrimary: true, width: 1, height: 1, pressure: buttons ? 0.5 : 0 }, more)));
  const mouse = (type, buttons, more) => at.dispatchEvent(new MouseEvent(type, Object.assign({}, base, { buttons }, more)));
  const flat = { bubbles: false, cancelable: false };
  ptr('pointerover', 0); ptr('pointerenter', 0, flat); mouse('mouseover', 0, { detail: 0 }); mouse('mouseenter', 0, Object.assign({ detail: 0 }, flat));
  ptr('pointermove', 0); mouse('mousemove', 0, { detail: 0 });
  // 페이지가 pointerdown을 막으면 크롬은 mousedown·mouseup을 보내지 않는다(click은 보낸다). mousedown을 막으면 초점이 옮겨 가지 않는다
  const down = ptr('pointerdown', 1);
  const md = down ? mouse('mousedown', 1) : false;
  if (md) {
    const f = at.closest('input,textarea,select,button,a[href],area[href],summary,[contenteditable]:not([contenteditable="false"]),[tabindex]');
    try {
      if (f && !f.disabled) { if (deepActive() !== f) f.focus({ preventScroll: true }); }
      else if (document.activeElement && document.activeElement !== document.body) document.activeElement.blur();
    } catch (e) {}
    // 글자 칸은 크롬처럼 누른 자리에 커서를 둔다(그 뒤에 넣는 쳐 둔 글자가 사용자가 복사본에서 누른 자리부터 들어간다: `controls::TYPE_INTO`)
    if (f && deepActive() === f && typeof document.caretPositionFromPoint === 'function') {
      const on2 = !!(s && s.see && s.see(true));
      try {
        const cp = document.caretPositionFromPoint(x, y, { shadowRoots: f.getRootNode() instanceof ShadowRoot ? [f.getRootNode()] : [] });
        if (cp && cp.offsetNode === f && typeof f.setSelectionRange === 'function') f.setSelectionRange(cp.offset, cp.offset);
        else if (cp && f.isContentEditable && f.contains(cp.offsetNode)) getSelection().collapse(cp.offsetNode, cp.offset);
      } catch (e) {} finally { if (on2) s.see(false); }
    }
  }
  ptr('pointerup', 0);
  if (down) mouse('mouseup', 0);
  const clicked = mouse('click', 0);
  // 펼침 목록은 크롬에서 누르면 열린다(스크립트가 보낸 눌림으로는 열리지 않는다)
  const sel = md && clicked && at.closest('select');
  // 목록 상자(`multiple`이거나 여러 줄을 보이는 것)는 누른 자리의 항목을 고른다: 크롬은 그것만 고르고(다른 고른 것은 푼다) input·change를 보낸다.
  // 스크립트가 보낸 눌림으로는 고르지 않는다. 누른 자리는 사용자가 복사본에서 누른 그 자리다(`PREPARE_CLICK`).
  // 고르는 것은 그 항목의 글이 사용자가 누른 항목의 글(`want`)과 글 전체가 같을 때만이다(80자에서 잘렸을 수 있는 글이면 고르지 않는다: `controls::opt_key_js!`): 모르면 고르지 않는다
  const opt = sel && (sel.multiple || sel.size > 1) && at.closest('option');
  if (opt) {
    if (typeof want === 'string' && sameOpt(opt.text, want) && !opt.disabled && !(opt.parentElement && opt.parentElement.matches('optgroup:disabled'))) {
      let changed = false;
      for (const o of sel.options) { const on = o === opt; if (o.selected !== on) { o.selected = on; changed = true; } }
      if (changed) { sel.dispatchEvent(new Event('input', { bubbles: true, composed: true })); sel.dispatchEvent(new Event('change', { bubbles: true })); }
    }
  } else if (sel && typeof sel.showPicker === 'function') { try { sel.showPicker(); } catch (e) {} }
  return { tag: at.tagName.toLowerCase(), t0, t1: performance.timeOrigin + performance.now() };
})"#
);

/// 함수식 `f`를 덮개 아래를 들여다보며 부르는 함수식(`st.see`): 덮개 아래에서 다시 누를 것을 찾고 가려졌는지 볼 때(`elementFromPoint`) 덮개를 보지 않는다.
/// 덮개가 없으면 `f` 그대로다.
fn see_through(f: &str) -> String {
    format!("((...a) => {{ const s = globalThis.__trCover; const on = !!(s && s.see && s.see(true)); try {{ return ({f})(...a); }} finally {{ if (on) s.see(false); }} }})")
}

/// 뷰포트 좌표 (x, y) 밑에서 그 방향(dx, dy)으로 더 스크롤할 수 있는 가장 안쪽 스크롤 칸을 그만큼 스크롤한다(창 스크롤은 컨트롤러가 따로 맞춘다). `pane`·`none`.
const SCROLL_PANE_AT: &str = r#"((x, y, dx, dy) => {
  const room = (el, cs) => {
    const ay = /(auto|scroll|overlay)/.test(cs.overflowY) && el.scrollHeight > el.clientHeight + 1 && dy !== 0 &&
      (dy > 0 ? el.scrollTop + el.clientHeight < el.scrollHeight - 1 : el.scrollTop > 0);
    const ax = /(auto|scroll|overlay)/.test(cs.overflowX) && el.scrollWidth > el.clientWidth + 1 && dx !== 0 &&
      (dx > 0 ? el.scrollLeft + el.clientWidth < el.scrollWidth - 1 : el.scrollLeft > 0);
    return { ay, ax };
  };
  for (let el = document.elementFromPoint(x, y); el && el !== document.body && el !== document.documentElement; el = el.parentElement) {
    const { ay, ax } = room(el, getComputedStyle(el));
    if (ay || ax) { el.scrollBy({ left: ax ? dx : 0, top: ay ? dy : 0, behavior: 'instant' }); return 'pane'; }
  }
  return 'none';
})"#;
/// 복사본 그림이 모두 불러와졌는가.
/// 이미지 복사본은 타일이 모두 그려졌는가(스크롤이 빈 구간에 가까워지면 서버에 알리는 1x1 센티널 `.s`는 세지 않는다: 그림이 아니라 204로 답하는 요청이라
/// 잘린 긴 페이지에서는 영영 "그려지지 않은 그림"이 되어 덮개를 못 올렸다). HTML 복사본(`<base href>`가 있다)은 화면에 걸친 그림이 모두 해독됐고 글꼴 불러오기가 끝났는가
/// (그림 크기가 0인 SVG나 화면 밖의 그림을 기다리지 않는다).
const IMAGES_DONE: &str = "(() => { const html = !!document.querySelector('base[href]'); \
if (!html) return [...document.images].filter((i) => !i.classList.contains('s')).every((i) => i.complete && i.naturalWidth > 0); \
if (document.fonts && document.fonts.status === 'loading') return false; \
return [...document.images].every((i) => { const r = i.getBoundingClientRect(); if ((r.width === 0 && r.height === 0) || r.bottom < 0 || r.top > innerHeight || r.right < 0 || r.left > innerWidth) return true; return i.complete; }); })()";

impl Inner {
    /// 복사본 화면에서 입력을 모으는 스크립트를 놓는다(문서마다 한 번만 돈다).
    pub(crate) async fn ensure_copy_recorder(&self, id: &str) {
        let Ok(session) = self.session_of(id) else { return };
        let _ = page::eval_top(&self.cdp, &session, id, &copy_rec_script(self.base())).await;
    }

    /// 이 탭이 보여 주는 복사본의 눌러 볼 수 있는 것들과 원래 주소를 모아 입력 받을 자리를 만든다. 복사본이 없으면 false.
    fn ensure_cover_slot(&self, tab: &str) -> bool {
        let copy = {
            let mut st = self.st.lock().unwrap();
            let current = match st.frozen.get(tab) {
                Some(f) if !f.lazy => f.copy.clone(),
                _ => {
                    // 복사본을 보는 탭이 아니다: 덮개 단계(되살린 문서)가 아니면 낡은 칸은 버린다
                    if st.cover.get(tab).is_some_and(|c| matches!(c.phase, Phase::Armed)) {
                        st.cover.remove(tab);
                    }
                    return st.cover.contains_key(tab);
                }
            };
            match st.cover.get(tab) {
                Some(c) if c.copy == current => return true,
                // 다른 복사본(탭이 다시 동결됐다)을 보게 됐다: 낡은 칸은 새로 만든다
                Some(c) if matches!(c.phase, Phase::Armed) => {
                    st.cover.remove(tab);
                }
                Some(_) => return true,
                None => {}
            }
            current
        };
        let (Some(meta), Some(layers)) = (self.store.meta(&copy), self.store.layers(&copy)) else { return false };
        let mut st = self.st.lock().unwrap();
        let c = st.cover.entry(tab.to_string()).or_insert_with(|| {
            let mut c = Cover::new(copy, meta.url.clone(), layers.controls.clone());
            c.links = layers.links.clone();
            c.frames = layers.frames.clone();
            c
        });
        c.viewport_h = meta.vh;
        c.panes = meta.fid.panes.clone();
        true
    }

    /// 입력 바인딩이 불렸다.
    pub(crate) fn cover_input(self: &Arc<Self>, tab: &str, payload: &str) {
        let Ok(ev) = serde_json::from_str::<In>(payload) else { return };
        let is_copy = ev.src == "copy";
        // 복사본에서 사이트로 가는 링크를 눌렀다: 되살린 페이지에서 그 링크를 누른다(`copy_link`). 덮개를 쓰든 끄든 같다.
        // 다른 곳을 누른 것이니 앞서 누른 글자 칸의 초점과 쳐 둔 글자는 버리고, 기다리던 빈 곳 눌림보다 새 입력으로 센다
        if ev.k == "link" {
            if !is_copy || ev.href.is_empty() {
                return;
            }
            if let Some(c) = self.st.lock().unwrap().cover.get_mut(tab) {
                c.note_copy_input(ev.ts);
                c.drop_typed();
            }
            self.copy_link(tab, crate::copy_link::LinkClick { href: ev.href.clone(), x: ev.x, y: ev.y, m: ev.m, b: ev.b });
            return;
        }
        // 덮개를 끄면 눌림은 예전처럼 되살리기만 한다(복사본의 되살림 앵커 이동은 기록 스크립트가 막아 두었으니 여기서 대신 되살린다)
        if !self.settings().revive_cover {
            // 안쪽 칸 위의 휠은 덮개가 없어도 적어 둔다(되살린 페이지의 그 칸에 이어 준다: `cover_navigated`). 같은 칸 위의 휠은 더하고, 되살리기는 첫 휠에서만
            let mut pane_new = false;
            if is_copy && ev.k == "pane" && !self.post_held(tab) && self.ensure_cover_slot(tab) {
                if let Some(c) = self.st.lock().unwrap().cover.get_mut(tab).filter(|c| ev.i < c.panes.len()) {
                    pane_new = c.add_pane_wheel(ev.i, ev.dx, ev.dy);
                }
            }
            let soft = is_copy && (ev.k == "edge" || pane_new || (ev.k == "key" && key_revives(&ev.key))) && !self.post_held(tab);
            if is_copy && matches!(ev.k.as_str(), "click" | "ctl" | "blank") {
                crate::trace::log(format!("cover {tab}: click on the copy not replayed: the revive cover is off"));
            }
            if is_copy && matches!(ev.k.as_str(), "click" | "ctl" | "blank") || soft {
                let (me, tab) = (self.clone(), tab.to_string());
                tokio::spawn(async move {
                    let _ = me.user_revive(&tab).await;
                });
            }
            return;
        }
        if !self.ensure_cover_slot(tab) {
            return;
        }
        let mut follow: Option<crate::copy_link::LinkClick> = None;
        let mut revive_now = false;
        // 눌림이 아닌 입력(복사본이 받아 줄 수 없는 키, 복사본의 끝을 넘는 스크롤)으로 되살린다. 양식 전송(POST) 결과의 복사본은 눌러야만 연다(`post_held`)
        let mut revive_soft = false;
        let mut restart = false;
        let mut field: Option<(u64, f64, f64, f64, f64)> = None;
        // 안쪽 칸 위의 휠은 되살릴 때만 그 칸에 이어 준다(눌러야만 여는 복사본에서는 적어 두지 않는다: 나중의 눌림에 묻어가지 않게)
        let held = ev.k == "pane" && self.post_held(tab);
        {
            let mut st = self.st.lock().unwrap();
            let Some(c) = st.cover.get_mut(tab) else { return };
            // 덮개 단계의 입력은 이번 덮개의 표지가 맞을 때만(다른 되살림의 늦은 입력을 섞지 않는다)
            if !is_copy && (ev.t != c.token || c.phase == Phase::Done) {
                return;
            }
            if is_copy && !matches!(c.phase, Phase::Armed | Phase::Pending) {
                if matches!(ev.k.as_str(), "click" | "ctl" | "blank") {
                    crate::trace::log(format!("cover {tab}: click on the copy not replayed: the live page has already taken over"));
                }
                return;
            }
            let now = now_ms();
            if is_copy && ev.k == "blank" && c.outdated(ev.ts) {
                crate::trace::log(format!("cover {tab}: a late empty-spot click on the copy after a newer input: ignored"));
                return;
            }
            // 늦은 빈 곳 눌림을 버리게 하는 더 새 입력은 초점을 스스로 정하는 것(눌림)과 스스로 되살리는 키뿐이다: 복사본 기록도 그런 입력에만 기다리던 빈 곳 눌림을 거둔다.
            // 수정 키·이동 키·끝 넘기·칸 위 휠은 빈 곳 눌림이 떠난 칸의 초점을 버리는 것과 상관없다(세면 그 빈 곳 눌림이 버려져 초점이 남는다)
            if is_copy && (matches!(ev.k.as_str(), "click" | "ctl" | "blank") || (ev.k == "key" && key_revives(&ev.key))) {
                c.note_copy_input(ev.ts);
            }
            // HTML 복사본에서 iframe 자리(복사본에는 그 안의 문서가 없다)를 눌렀는데 그 자리에 동결 때 적은 그 프레임의 링크가 있다: 그 링크를 누른 것이다(`copy_link`)
            if is_copy && matches!(ev.k.as_str(), "ctl" | "blank") && ev.c.is_none() && ev.m == 0 && ev.fr {
                if let Some(l) = c.links.iter().find(|l| l.frame && (l.x..=l.x + l.w).contains(&ev.x) && (l.y..=l.y + l.h).contains(&ev.y)) {
                    follow = Some(crate::copy_link::LinkClick { href: l.href.clone(), x: ev.x, y: ev.y, m: 0, b: 0 });
                    c.drop_typed();
                }
            }
            match ev.k.as_str() {
                "click" => {
                    // 수정 키를 누른 눌림(새 탭으로 열기 같은)은 복사본/덮개가 아니라 사용자가 정한 다른 뜻이 있다: 단추 눌림으로 따라 하지 않는다.
                    // 다만 초점이 어디로 갔는지 알 수 없게 되었으니 쳐 둔 글자는 버린다. 덮개 위의 평범한 링크는 수정 키째 되살린 페이지에서 누른다(`copy_link`)
                    // 덮개가 HTML 복사본의 화면이면 좌표로 맞춰 보지 않는다: 복사본에서 스크롤한 안쪽 칸의 항목은 동결 때 적은 자리에 있지 않다(복사본 단계의 `ctl`과 같다)
                    let point = if is_copy { Some((ev.x, ev.y, ev.pin.as_slice().try_into().ok())) } else { c.cover_point(ev.x, ev.y) };
                    let (dx, dy, pin) = point.unwrap_or_default();
                    let hit = point.and_then(|_| c.hit(dx, dy)).filter(|&i| {
                        let x = &c.controls[i];
                        pin.is_none_or(|[px, py, pw, ph]| (px..=px + pw).contains(&(x.x + x.w / 2.0)) && (py..=py + ph).contains(&(x.y + x.h / 2.0)))
                    });
                    let mut why = None;
                    match hit {
                        // 덮개 위의 평범한 링크: 되살린 문서는 이미 있다. 그 문서에서 같은 링크를 누른다(크롬이 그 페이지에서 누른 것과 같은 모습으로 간다).
                        // Alt(Option) 눌림(크롬은 내려받는다)은 스크립트가 보낸 눌림으로 할 수 없다: 예전처럼 따라 하지 않는다
                        // 덮개 아래에서 앞의 눌림을 다시 누르는 중(`Replay`)이면 그 링크는 줄 세워 두었다가 앞의 것이 끝난 뒤 누른다(`finish_cover`)
                        Some(i) if !is_copy && ev.m & 4 == 0 && controls::followable(&c.controls[i]) => {
                            let ctl = &c.controls[i];
                            let link = crate::copy_link::LinkClick { href: ctl.href.clone(), x: ctl.x + ctl.w / 2.0, y: ctl.y + ctl.h / 2.0, m: ev.m, b: 0 };
                            if c.phase == Phase::Replay {
                                crate::trace::log(format!("cover {tab}: a link clicked on the cover while a click is replayed: queued"));
                                c.later_links.push(link);
                            } else {
                                follow = Some(link);
                            }
                        }
                        // 그 상자 안에서 누른 자리도 적는다: 되살린 페이지에서 사용자가 누른 그 자리를 누른다(가운데에 다른 단추가 있을 수 있다)
                        Some(i) if ev.m == 0 => {
                            let k = &c.controls[i];
                            let frac = (k.w > 0.0 && k.h > 0.0).then(|| ((dx - k.x) / k.w, (dy - k.y) / k.h));
                            // 목록 상자면 그 자리의 항목(글자 층에는 항목의 글이 없다: 동결 때 적은 보이던 항목들로 안다). 덮개 위의 눌림도 복사본의 화면을 누른 것이다
                            let row = k.lo.iter().find(|(_, top, h)| (*top..top + h).contains(&(dy - k.y))).map(|(s, ..)| s.clone());
                            let hit = match row {
                                Some(name) => Some(controls::Hit { text: true, name, ..Default::default() }),
                                None => ev.hit.clone().filter(|h| is_copy && h.text && h.valid()),
                            };                            c.press_at_point(i, now, ev.ts, frac, hit)
                        }
                        // iframe 상자 안: 되살린 페이지의 같은 프레임 같은 자리에 진짜 눌림으로 보낸다
                        None if ev.m == 0 && point.is_some() && c.frame_press(dx, dy) => {}
                        // 이미지 복사본에서 적은 컨트롤이 없는 자리: 그 자리의 글자 상자로 되살린 페이지의 같은 것을 찾아 누른다(`controls::FIND_SPOT`)
                        None if is_copy && ev.m == 0 => match ev.s.as_ref().and_then(controls::spot_from_copy).and_then(|x| c.add_control(x)) {
                            Some(i) => c.press_at(i, now, ev.ts),
                            None => {
                                why = Some(if ev.pin.is_empty() { "nothing recorded or readable there" } else { "nothing recorded there in the fixed layer" });
                                c.drop_typed();
                            }
                        },
                        _ => {
                            why = Some(if ev.m != 0 { "a click with modifier keys" } else { "no recorded control there" });
                            c.drop_typed();
                        }
                    }
                    if let Some(why) = why.filter(|_| is_copy) {
                        crate::trace::log(format!("cover {tab}: click on the copy not replayed: {why}"));
                    }
                    // 이미지 복사본에서 누른 것이 동결 때 적은 글자 칸(비밀 칸이 아니다)이면 그 자리에 입력기가 받을 보이지 않는 칸을 두게 하고, 아니면 그 눌림의 글자 칸 표시를 거둔다
                    if is_copy && ev.n > 0 {
                        let f = hit.and_then(|i| c.controls.get(i)).filter(|x| x.k == Kind::Text && !x.sens && x.itype != "password" && ev.m == 0);
                        field = Some(f.map_or((ev.n, 0.0, 0.0, 0.0, 0.0), |x| (ev.n, x.x - ev.x, x.y - ev.y, x.w, x.h)));
                    }
                    revive_now = is_copy && c.phase == Phase::Armed;
                }
                // HTML 복사본에서 누른 요소(좌표가 아니다): 동결 때 적은 컨트롤이고 태그가 같을 때만 그 컨트롤을 누른 것으로 적는다.
                // 적은 컨트롤이 아니면(복사본에서 스크롤한 안쪽 칸의 다른 항목, 적지 않은 단추 …) 되살리기만 하고, 초점이 어디로 갔는지 모르니 쳐 둔 글자는 버린다
                // 동결 때 적지 못한 요약 줄(`d`)은 그 설명을 컨트롤로 더해 같은 길로 되풀이한다(복사본은 그것을 펼치지 않았다: 펼칠지는 되살린 페이지가 정한다)
                "ctl" if is_copy && follow.is_none() => {
                    let i = ev.c.filter(|&i| ev.m == 0 && c.controls.get(i).is_some_and(|x| x.tag == ev.tag));
                    let i = i.or_else(|| ev.d.as_ref().filter(|_| ev.m == 0).and_then(controls::summary_from_copy).and_then(|x| c.add_control(x)));
                    // 적은 컨트롤이 아닌 것: 그 모습(`s`)이 되살린 페이지의 같은 자리에 있을 때만 누른다
                    let i = i.or_else(|| ev.s.as_ref().filter(|_| ev.m == 0).and_then(controls::spot_from_copy).and_then(|x| c.add_control(x)));
                    let frac = match ev.f[..] {
                        [a, b] if (0.0..=1.0).contains(&a) && (0.0..=1.0).contains(&b) => Some((a, b)),
                        _ => None,
                    };
                    let hit = ev.hit.clone().filter(|h| !h.text && h.valid());
                    match i {
                        Some(i) => c.press_at_point(i, now, ev.ts, frac, hit),
                        None if ev.fr && ev.m == 0 && c.frame_press(ev.x, ev.y) => {}
                        None => {
                            let why = if ev.m != 0 { "a click with modifier keys" } else { "not a recorded control, and nothing readable to find it by" };
                            crate::trace::log(format!("cover {tab}: click on the copy not replayed: {why}"));
                            c.drop_typed();
                        }
                    }
                    revive_now = c.phase == Phase::Armed;
                }
                // HTML 복사본의 빈 곳 눌림(더블클릭이 아닌 것을 보고 늦게 보냈다): 되살린다. 좌표가 없어 동결 때 적은 컨트롤과 맞춰 보지 않고,
                // 되살린 페이지에서 되풀이할 눌림으로 적지 않는다. 앞서 누른 글자 칸에서 다른 데를 누른 것이니 그 칸의 초점과 쳐 둔 글자는 버린다
                // (컨트롤이 없는 자리를 누른 좌표 눌림과 같다). 버리지 않으면 그 뒤에 친 키가 사용자가 떠난 칸에 들어간다
                // 누른 것의 모습(`s`)이 있으면 그것이 되살린 페이지의 같은 자리에 있을 때만 누른다(`controls::FIND_SPOT`: 스크롤한 안쪽 칸 안의 것은 복사본이 보내지 않는다)
                "blank" if follow.is_none() => {
                    // 수정 키를 누른 눌림(새 탭에서 열기 …)은 수정 키 없는 눌림으로 따라 하지 않는다
                    match ev.s.as_ref().filter(|_| is_copy && ev.m == 0).and_then(controls::spot_from_copy).and_then(|x| c.add_control(x)) {
                        Some(i) => c.press_at(i, now, ev.ts),
                        None if is_copy && ev.fr && ev.m == 0 && c.frame_press(ev.x, ev.y) => {}
                        None => {
                            let why = if ev.m != 0 { "a click with modifier keys" } else { "an empty spot" };
                            crate::trace::log(format!("cover {tab}: click on the copy not replayed: {why}"));
                            c.drop_typed();
                        }
                    }
                    revive_now = is_copy && c.phase == Phase::Armed;
                }
                "blur" if is_copy && !c.outdated(ev.ts) => {
                    c.note_copy_input(ev.ts);
                    c.drop_typed();
                }
                "key" => {
                    c.key_at(&ev, is_copy, now);
                    revive_soft = is_copy && c.phase == Phase::Armed && key_revives(&ev.key);
                }
                // 글자 칸을 누른 뒤 입력기로 친 글(한글 …): 복사본·덮개의 보이지 않는 입력 칸이 받아 알려 왔다
                "ime" => c.ime(ev.ime == "e", &ev.key, is_copy, now),
                "edge" => {
                    revive_soft = is_copy && c.phase == Phase::Armed;
                    if revive_soft {
                        crate::trace::log(format!("cover {tab}: past what the copy holds ({})", ev.why));
                        // 휠로 민 것이면 그 휠(자리와 거리)을 적어 둔다: 되살린 페이지에서 그 자리 밑의 안쪽 스크롤 칸에 이어 준다
                        if ev.dy > 0.0 {
                            c.pane = Some((ev.x, ev.y, ev.dx, ev.dy));
                        }
                    }
                }
                // 이미지 복사본의 안쪽 칸(사이드바 메뉴 같은 것) 위의 휠: 복사본에는 그 칸의 가려진 내용이 없어 복사본이 막고 알려 왔다.
                // 되살리고 그 휠을 되살린 페이지의 그 칸에 이어 준다. 되살리는 중에 더 굴린 휠도 같은 칸이면 더한다(`add_pane_wheel`)
                "pane" if is_copy && !held && ev.i < c.panes.len() => {
                    if c.add_pane_wheel(ev.i, ev.dx, ev.dy) {
                        revive_soft = true;
                        crate::trace::log(format!("cover {tab}: a wheel over an inner pane of the copy ({:.0},{:.0})", ev.dx, ev.dy));
                    } else {
                        crate::trace::log(format!("cover {tab}: another wheel over an inner pane of the copy ({:.0},{:.0}): now {:?}", ev.dx, ev.dy, c.pane_wheel));
                    }
                }
                "scroll" if is_copy => {
                    c.target = (ev.x.round() as i64, ev.y.round() as i64);
                    c.last_scroll_ms = now;
                    // 이동을 보낸 뒤 사용자가 복사본을 더 스크롤했다: 덮개가 찍은 화면과 달라졌다. 이동을 멈추고 새 자리에서 다시 시작한다
                    restart = c.phase == Phase::Pending && ((c.target.1 - c.sy).abs() > 2 || (c.target.0 - c.sx).abs() > 2);
                }
                _ => {}
            }
        }
        if let Some((n, dx, dy, w, h)) = field {
            let (me, tab) = (self.clone(), tab.to_string());
            tokio::spawn(async move {
                let Ok(session) = me.session_of(&tab) else { return };
                let _ = page::eval_top(&me.cdp, &session, &tab, &format!("globalThis.__trField && globalThis.__trField({n}, {dx}, {dy}, {w}, {h})")).await;
            });
        }
        let me = self.clone();
        let tab = tab.to_string();
        if let Some(link) = follow {
            me.copy_link(&tab, link);
        } else if restart {
            tokio::spawn(async move { me.restart_revive(&tab).await });
        } else if revive_now || (revive_soft && !self.post_held(&tab)) {
            crate::trace::log(format!("cover {tab}: {} on the copy: reviving", if revive_now { "a click" } else { "a key or a scroll past the copy" }));
            tokio::spawn(async move {
                let _ = me.user_revive(&tab).await;
            });
        }
    }

    /// 이동을 보낸 뒤 사용자가 복사본을 더 스크롤했다: 진행 중인 이동을 멈추고 덮개를 버린 뒤 스크롤이 가만해지면 다시 되살린다.
    async fn restart_revive(self: &Arc<Self>, tab: &str) {
        let Ok(session) = self.session_of(tab) else { return };
        // 이미 새 문서가 커밋됐으면(복사본이 아니다) 멈출 수 없다
        let still_copy = self.st.lock().unwrap().tabs.get(tab).is_some_and(|t| frozen_url::is_frozen(self.base(), &t.url));
        if !still_copy {
            return;
        }
        crate::trace::log(format!("cover {tab}: the copy was scrolled after the load started: starting over"));
        let _ = self.cdp.page(&session, "Page.stopLoading", json!({})).await;
        let script = {
            let mut st = self.st.lock().unwrap();
            st.reviving_to.remove(tab);
            let c = st.cover.get_mut(tab);
            c.and_then(|c| {
                c.phase = Phase::Armed;
                c.token.clear();
                c.script.take()
            })
        };
        self.drop_cover_script(&session, script).await;
        let me = self.clone();
        let tab = tab.to_string();
        tokio::spawn(async move {
            let _ = me.user_revive(&tab).await;
        });
    }

    /// 덮개 상태를 빼 낸다. (걸려 있던 새 문서 스크립트 id, 모은 상태).
    pub(crate) fn take_cover(&self, tab: &str) -> (Option<String>, Option<Cover>) {
        let mut st = self.st.lock().unwrap();
        match st.cover.remove(tab) {
            Some(mut c) => (c.script.take(), Some(c)),
            None => (None, None),
        }
    }

    pub(crate) async fn drop_cover_script(&self, session: &str, script: Option<String>) {
        if let Some(identifier) = script {
            let _ = self.cdp.page(session, "Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": identifier })).await;
        }
    }

    /// 덮개로 쓸 복사본 화면을 찍는다. 덮개는 덤이므로 모든 시도(차례를 기다리는 시간 포함)를 합쳐 `budget` 안에서만 찍고, 못 찍으면 `None`(덮개 없이 바로 이동한다).
    /// - 탭을 막 보이게 한 직후에는 크로미움이 "활성 페이지에 붙어 있지 않다"며 거절할 때가 있다(실측): 잠깐 기다려 다시 찍어 본다.
    /// - 이 탭의 차례를 한도에 걸려 버려진 찍기가 쥐고 있으면(`capture::CaptureLocks::stuck`: 그 명령이 끝날 때까지 놓지 않는다) 기다리지 않는다.
    /// - 한 번 한도에 걸리면(크로미움이 이 탭을 찍지 못하고 있다) 다시 보내지 않는다: 예전에는 시도마다 차례를 한도 밖에서 기다려, 응답 없는 찍기 하나가 이동을 30초쯤 붙잡았다.
    pub(crate) async fn cover_shot(&self, id: &str, session: &str, budget: Duration) -> Option<Value> {
        let end = std::time::Instant::now() + budget;
        for attempt in 0..SHOT_TRIES {
            if self.capture_locks.stuck(id) {
                crate::trace::log(format!("cover {id}: an abandoned screenshot still holds the tab's turn"));
                return None;
            }
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            match self.capture_screenshot(id, session, json!({ "format": "jpeg", "quality": 90 }), left).await {
                Ok(s) => return Some(s),
                Err(e @ crate::error::Error::Timeout(_)) => {
                    crate::trace::log(format!("cover {id}: the screenshot timed out ({e}), attempt {}", attempt + 1));
                    return None;
                }
                Err(e) => {
                    crate::trace::log(format!("cover {id}: the screenshot failed ({e}), attempt {}", attempt + 1));
                    tokio::time::sleep(Duration::from_millis(120).min(end.saturating_duration_since(std::time::Instant::now()))).await;
                }
            }
        }
        None
    }

    /// 되살리기 직전: 복사본이 지금 보여 주는 화면을 찍어 새 문서 스크립트에 실어 둔다. 덮개를 쓸 수 없으면 None(되살림은 평소처럼 한다).
    /// 돌려주는 값은 덮개가 보여 주는 뷰포트의 스크롤 자리(되살린 페이지가 서야 할 곳)다.
    pub(crate) async fn prepare_cover(self: &Arc<Self>, id: &str, session: &str, orig: &str) -> Option<(i64, i64)> {
        if !self.settings().revive_cover {
            return None;
        }
        if !self.ensure_cover_slot(id) {
            crate::trace::log(format!("cover {id}: no slot (the tab is not a copy view): no cover"));
            return None;
        }
        // 복사본이 보이는 탭에서만: 숨겨진 탭은 찍을 수 없고, 사용자가 보고 있지 않으니 덮을 필요도 없다
        let mut m = match page::metrics(&self.cdp, session, id).await {
            Ok(m) => m,
            Err(e) => {
                crate::trace::log(format!("cover {id}: could not read the copy's metrics ({e}): no cover"));
                return None;
            }
        };
        if !m.visible || !frozen_url::is_frozen(self.base(), &m.href) {
            crate::trace::log(format!("cover {id}: not showing a copy (visible {}, copy {}): no cover", m.visible, frozen_url::is_frozen(self.base(), &m.href)));
            return None;
        }
        // 복사본 그림이 다 그려지기 전에 찍으면 흰 화면을 덮개로 올리게 된다
        let t0 = std::time::Instant::now();
        loop {
            let done = page::eval_top(&self.cdp, session, id, IMAGES_DONE).await.ok().and_then(|v| v.as_bool()) == Some(true);
            if done {
                break;
            }
            if t0.elapsed() > IMAGES_WAIT {
                crate::trace::log(format!("cover {id}: the copy's images did not finish loading: no cover"));
                return None;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        // 스크롤하는 중이면 가만해질 때까지(화면이 찍는 동안 움직이면 덮개가 어긋난다)
        for _ in 0..8 {
            let last = self.st.lock().unwrap().cover.get(id).map(|c| c.last_scroll_ms).unwrap_or(0);
            let since = now_ms().saturating_sub(last);
            if since >= SCROLL_QUIET_MS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(SCROLL_QUIET_MS - since + 10)).await;
        }
        // 글자 칸에 치는 중이면 키가 멎을 때까지(이동이 커밋되는 사이에 친 키는 사라진다: `KEY_QUIET_MS`). 계속 치면 한도 시간까지만 미룬다
        let key_wait_end = now_ms() + KEY_WAIT_MAX_MS;
        loop {
            let last = self.st.lock().unwrap().cover.get(id).map(|c| c.last_key_ms).unwrap_or(0);
            let (now, since) = (now_ms(), now_ms().saturating_sub(last));
            if since >= KEY_QUIET_MS || now >= key_wait_end {
                break;
            }
            tokio::time::sleep(Duration::from_millis((KEY_QUIET_MS - since + 10).min(key_wait_end - now))).await;
        }
        if let Ok(m2) = page::metrics(&self.cdp, session, id).await {
            m = m2;
        }
        let Some(shot) = self.cover_shot(id, session, SHOT_BUDGET).await else {
            crate::trace::log(format!("cover {id}: no screenshot: no cover"));
            return None;
        };
        let b64 = shot.get("data").and_then(Value::as_str)?.to_string();
        // 찍는 사이 스크롤이 바뀌었으면 어긋난 덮개다
        let Ok(after) = page::metrics(&self.cdp, session, id).await else {
            crate::trace::log(format!("cover {id}: could not read the copy's metrics after the screenshot: no cover"));
            return None;
        };
        if (after.x - m.x).abs() > 1 || (after.y - m.y).abs() > 1 || after.vw != m.vw || after.vh != m.vh {
            crate::trace::log(format!("cover {id}: the copy moved while it was being captured: no cover"));
            return None;
        }
        // HTML 복사본의 화면인가(그 위의 눌림은 좌표로 컨트롤을 맞춰 보지 않는다). 알 수 없으면 맞춰 보지 않는 쪽으로 둔다(틀린 것을 누르느니 누르지 않는다)
        let geometry = r#"(() => {
          const p = document.querySelector('body > #p');
          if (!p || document.querySelector('base[href]')) return null;
          const r = p.getBoundingClientRect();
          return [[-r.left, -r.top], [...p.querySelectorAll('.pin[data-x][data-y]')].map(pin => {
            const b = pin.getBoundingClientRect();
            return [b.left, b.top, b.width, b.height, +pin.dataset.x, +pin.dataset.y, parseFloat(getComputedStyle(pin).borderTopLeftRadius)];
          })];
        })()"#;
        let image = page::eval_top(&self.cdp, session, id, geometry).await.ok()
            .and_then(|v| serde_json::from_value::<((f64, f64), Vec<[f64; 7]>)>(v).ok());
        let html = image.is_none();
        let (origin, hit_pins) = image.unwrap_or_default();
        let token = new_id();
        // 안쪽 칸 위의 휠로 되살리는 중이면 그 칸이 덮개 화면에 그려진 자리: 덮개 위에서 그 자리를 굴린 휠만 그 칸에 더한다(다른 곳의 휠·이동 키는 페이지 스크롤이다)
        // 글자 칸을 누른 뒤면 덮개 위에서 입력기가 받을 보이지 않는 칸을 둔다(`field`): 덮개가 떠 있는 동안 친 한글도 조합된 글로 모은다
        let (pane_index, field) = {
            let st = self.st.lock().unwrap();
            let c = st.cover.get(id);
            (c.and_then(|c| c.pane_wheel.map(|w| w.0)), c.is_some_and(Cover::wants_ime_field))
        };
        // A sticky layer moves independently of the document. Use the marker as painted on the copy.
        let pane = if let Some(i) = pane_index {
            let rect = r#"((i) => { const r = document.querySelector('#p i.pn[data-i="' + i + '"]')?.getBoundingClientRect(); return r && [r.left, r.top, r.width, r.height]; })"#;
            page::call_top(&self.cdp, session, id, rect, &[json!(i)]).await.ok().and_then(|v| serde_json::from_value::<[f64; 4]>(v).ok())
        } else { None };
        let cfg = json!({ "b64": b64, "token": token, "until": now_ms() + SCRIPT_TTL_MS, "orig": orig, "dpr": m.dpr, "hard": page_hard_ms(), "pane": pane, "field": field });
        let source = cover_script(&cfg.to_string());
        let script = self
            .cdp
            .page(session, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": source, "worldName": js::WORLD }))
            .await
            .ok()
            .and_then(|v| v.get("identifier").and_then(Value::as_str).map(String::from))?;
        // (잠금을 쥔 채 기다리지 않도록 블록 안에서 끝낸다)
        let old = {
            let mut st = self.st.lock().unwrap();
            match st.cover.get_mut(id) {
                Some(c) => {
                    let old = c.script.replace(script.clone());
                    c.token = token;
                    c.html = html;
                    c.hit_origin = origin;
                    c.hit_pins = hit_pins;
                    c.sx = m.x;
                    c.sy = m.y;
                    c.target = (m.x, m.y);
                    c.viewport_h = m.vh;
                    c.orig = orig.to_string();
                    c.phase = Phase::Pending;
                    // 덮개 스크립트는 칸 없이 걸렸는데 그 사이(스크립트를 거는 동안) 칸 위의 휠이 걸쇠를 걸었다: 그 휠도 페이지 스크롤로 센다(`add_pane_wheel`)
                    if pane.is_none() {
                        if let Some((_, _, dy)) = c.pane_wheel.take() {
                            c.key_scroll += dy.round() as i64;
                        }
                    }
                    Ok(old)
                }
                None => Err(()),
            }
        };
        let old = match old {
            Ok(old) => old,
            Err(()) => {
                crate::trace::log(format!("cover {id}: the tab's cover slot went away while preparing: no cover"));
                self.drop_cover_script(session, Some(script)).await;
                return None;
            }
        };
        self.drop_cover_script(session, old).await;
        crate::trace::log(format!("cover {id}: armed ({} KB picture) at ({},{})", b64.len() / 1024, m.x, m.y));
        // 어떤 일이 있어도 덮개가 영영 남지 않게
        let (me, tab) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(WATCHDOG).await;
            let live = me.st.lock().unwrap().cover.get(&tab).is_some_and(|c| c.phase != Phase::Done);
            if live {
                crate::trace::log(format!("cover {tab}: watchdog: dropping the cover"));
                me.abort_cover(&tab).await;
            }
        });
        Some((m.x, m.y))
    }

    /// 덮개를 거둔다: 올라가 있으면 걷고, 걸려 있는 스크립트와 모은 입력을 버린다.
    pub(crate) async fn abort_cover(&self, tab: &str) {
        let Ok(session) = self.session_of(tab) else {
            self.take_cover(tab);
            return;
        };
        let (script, _) = self.take_cover(tab);
        let _ = page::eval_top(&self.cdp, &session, tab, COVER_ABORT).await;
        self.drop_cover_script(&session, script).await;
    }

    /// 주 프레임이 새 문서로 이동했다(동결 화면이 아니다): 덮개가 기다리던 문서면 올라간 것으로, 아니면 덮개를 버린다.
    /// `url`(`frame.url`)에는 조각이 없어 문서만 견준다(`same_document`): 해시 길(`#/…`)까지 같은 화면인지는 눌림·휠을 이어 주기 직전에
    /// 지금 주소로 본다(`finish_cover`·`replay`의 `same_page`).
    pub(crate) fn cover_navigated(self: &Arc<Self>, tab: &str, url: &str) {
        let mut abandon = false;
        {
            let mut st = self.st.lock().unwrap();
            let loader = st.cur_loader.get(tab).cloned();
            let Some(c) = st.cover.get_mut(tab) else { return };
            match c.phase {
                Phase::Pending if controls::same_document(&c.orig, url) => {
                    c.phase = Phase::Up;
                    c.up_at = Some(std::time::Instant::now());
                    c.loader = loader;
                    // 복사본이 사라져 입력기의 조합이 거기서 끊겼다: 조합 중이던 글은 친 글로 둔다(덮개 위에서 새로 조합한 글이 그것을 바꾸지 않는다)
                    c.typed.seal();
                }
                // (다른 문서가 들어섰다: 덮개는 옛 문서와 함께 사라졌다. 거두기 전에 누가 걷지 않게 끝난 것으로 둔다: `cover_left`)
                Phase::Pending | Phase::Up | Phase::Replay => abandon = true,
                // 덮개 없이 되살렸거나(덮개를 껐다, 복사본을 찍지 못했다) 복사본에서 링크로 떠났다: 복사본 단계의 기록은 쓸 데가 없다.
                // 다만 안쪽 칸 위에서 굴린 휠로 그 문서를 되살린 것이면 그 휠은 위치 지키기에 넘긴다(되살린 페이지에서 그 칸을 동결 때의 자리 + 휠로 맞춘다)
                Phase::Armed => {
                    if let Some(c) = st.cover.remove(tab) {
                        let wheel = c.pane_wheel.and_then(|(i, dx, dy)| Some((c.panes.get(i)?.clone(), dx, dy)));
                        if let (Some(w), true) = (wheel, controls::same_document(&c.orig, url)) {
                            if let Some(r) = st.restore.get_mut(tab) {
                                r.wheel = Some(w);
                            }
                        }
                    }
                }
                Phase::Done => {}
            }
        }
        if abandon {
            self.cover_left(tab, "another document came in");
        }
    }

    /// 덮개가 선 문서를 떠났다(다른 문서가 들어섰다: 덮개는 옛 문서와 함께 사라졌다). 거두기 전에 누가 걷거나 다시 누르지 않게 끝난 것으로 두고 거둔다.
    /// 아직 다시 누르지 못한 눌림은 다른 문서에서 누르지 않는다(버리고 로그에 남긴다). 덮개 위에서 누른 링크 가운데 새 탭·새 창으로 여는 것은
    /// 사용자의 페이지를 바꾸지 않으므로 그대로 연다(`copy_link`가 사용자가 이동한 뒤의 눌림에 쓰는 규칙과 같다). 이미 끝난 덮개면 아무것도 하지 않는다.
    pub(crate) fn cover_left(self: &Arc<Self>, tab: &str, why: &str) {
        let open = {
            let mut st = self.st.lock().unwrap();
            let Some(c) = st.cover.get_mut(tab).filter(|c| matches!(c.phase, Phase::Pending | Phase::Up | Phase::Replay)) else { return };
            c.phase = Phase::Done;
            let clicks = c.clicks.len().saturating_sub(c.replayed);
            let (open, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut c.later_links).into_iter().partition(|l| crate::copy_link::opens_elsewhere(&c.links, l));
            if clicks + dropped.len() > 0 {
                crate::trace::log(format!(
                    "cover {tab}: left the covered page ({why}): {clicks} click(s) and {} same-tab link click(s) made on the cover are dropped",
                    dropped.len()
                ));
            }
            open
        };
        for l in open {
            crate::trace::log(format!("cover {tab}: a new-tab link clicked on the cover still opens"));
            self.copy_link(tab, l);
        }
        let (me, tab) = (self.clone(), tab.to_string());
        tokio::spawn(async move { me.abort_cover(&tab).await });
    }

    /// 주 프레임의 불러오기가 끝났는데 탭이 아직 복사본이다: 되살리려고 보낸 이동이 커밋 없이 끝났다(원래 주소가 204·다운로드로 답했다).
    /// 그 되살림을 위해 모은 것(걸어 둔 덮개 스크립트, 안쪽 칸 위 휠의 걸쇠 `pane_wheel`)을 버려 다음 입력이 처음부터 다시 되살리게 한다.
    /// 버리지 않으면 칸 위의 휠은 더해지기만 하고 되살리지 않는다(덮개를 쓰면 감시견이 걷을 때까지 20초, 덮개를 끈 설정에서는 그 복사본을 보는 동안 내내).
    pub(crate) fn revive_went_nowhere(self: &Arc<Self>, tab: &str) {
        {
            let mut st = self.st.lock().unwrap();
            let on_copy = st.tabs.get(tab).is_some_and(|t| frozen_url::is_frozen(self.base(), &t.url));
            // 되살리는 중(덮개를 준비하고 이동을 보내기 전)이거나 되살림 이동을 보낸 적이 없으면 아무 일도 아니다
            if !on_copy || st.reviving.contains(tab) || !st.reviving_to.contains(tab) {
                return;
            }
            let spent = st.cover.get(tab).is_some_and(|c| c.phase == Phase::Pending || (c.phase == Phase::Armed && c.pane_wheel.is_some()));
            if !spent {
                return;
            }
            st.reviving_to.remove(tab);
        }
        crate::trace::log(format!("cover {tab}: the revive went nowhere (the tab is still on its copy): dropping what it collected"));
        let (me, tab) = (self.clone(), tab.to_string());
        tokio::spawn(async move { me.abort_cover(&tab).await });
    }

    /// 덮개가 올라가 있는가(걷기 전이거나, 덮개 아래에서 다시 누르는 중이다).
    pub(crate) fn cover_is_up(&self, tab: &str) -> bool {
        self.st.lock().unwrap().cover.get(tab).is_some_and(|c| matches!(c.phase, Phase::Up | Phase::Replay))
    }

    /// 덮개가 올라가 있은 시간. 덮개 아래에서 링크를 누르는 중이면(`hold`) None: 되살린 페이지가 자리 잡아도 걷지 않는다(`release_cover`가 걷는다).
    pub(crate) fn cover_up_for(&self, tab: &str) -> Option<Duration> {
        self.st.lock().unwrap().cover.get(tab).filter(|c| c.phase == Phase::Up && c.hold == 0).and_then(|c| c.up_at.map(|t| t.elapsed()))
    }

    /// 덮개 아래에서 링크를 누른다(`copy_link`): 그 눌림을 마칠 때까지(`release_cover`) 덮개를 걷지 않게 붙든다. `orig`(그 링크가 있던 문서)를 되살리는
    /// 덮개일 때만 붙든다: 아직 복사본이면 되살릴 때 쓸 칸을 먼저 만들어 붙든다. 덮개를 끈 설정이거나 이미 걷었으면 false(놓을 것이 없다).
    pub(crate) fn hold_cover(&self, tab: &str, orig: &str) -> bool {
        if orig.is_empty() || !self.settings().revive_cover {
            return false;
        }
        let has = self.st.lock().unwrap().cover.contains_key(tab);
        if !has && !self.ensure_cover_slot(tab) {
            return false;
        }
        let mut st = self.st.lock().unwrap();
        match st.cover.get_mut(tab) {
            Some(c) if c.phase != Phase::Done && controls::same_document(&c.orig, orig) => {
                c.hold += 1;
                true
            }
            _ => false,
        }
    }

    /// `hold_cover`로 붙든 것을 놓는다. 마지막 것이고 덮개가 올라가 있으며 되살린 페이지의 위치 맞추기(`revive::restore_scroll`)가 이미 끝났으면(`settled`)
    /// 여기서 걷는다(아직 맞추는 중이면 그쪽이 자리 잡을 때 걷는다). 덮개가 이미 사라졌으면(다음 문서가 들어섰다, 감시 시간이 지났다) 아무것도 하지 않는다.
    pub(crate) async fn release_cover(self: &Arc<Self>, tab: &str) {
        let lift = {
            let mut st = self.st.lock().unwrap();
            match st.cover.get_mut(tab) {
                Some(c) if c.hold > 0 => {
                    c.hold -= 1;
                    c.hold == 0 && c.phase == Phase::Up && c.settled
                }
                _ => false,
            }
        };
        if lift {
            if let Ok(session) = self.session_of(tab) {
                self.finish_cover(tab, &session).await;
            }
        }
    }

    /// 덮개 아래에서 누른 것이 이 탭을 다른 문서로 옮기는가(`rx`는 누르기 전에 받기 시작한 이벤트). `start` 안에 주 프레임에서 다른 문서로의 이동이
    /// 시작되지 않았으면(같은 문서 안의 일, 새 탭·새 창으로 연 것) false. 시작됐으면 그 문서가 들어설 때(주 프레임 커밋: 덮개는 옛 문서와 함께 사라졌다) true,
    /// 커밋 없이 멈췄으면(내려받기·204) false, `limit`까지 들어서지 않으면 false(덮개를 걷어 되살린 페이지를 보인다).
    pub(crate) async fn went_to_next_document(&self, tab: &str, session: &str, rx: &mut tokio::sync::broadcast::Receiver<crate::cdp::Event>, start: Duration, limit: Duration) -> bool {
        use tokio::sync::broadcast::error::RecvError;
        use tokio::time::{Instant, timeout_at};
        let main = |ev: &crate::cdp::Event| ev.session.as_deref() == Some(session) && ev.params.get("frameId").and_then(Value::as_str) == Some(tab);
        let committed = |ev: &crate::cdp::Event| ev.method == "Page.frameNavigated" && ev.session.as_deref() == Some(session) && ev.params.pointer("/frame/parentId").is_none();
        let t0 = Instant::now();
        let mut started = false;
        loop {
            let end = if started { t0 + limit.max(start) } else { t0 + start };
            match timeout_at(end, rx.recv()).await {
                Ok(Ok(ev)) if committed(&ev) => {
                    crate::trace::log(format!("cover {tab}: the next page came in place of the cover ({} ms)", t0.elapsed().as_millis()));
                    return true;
                }
                Ok(Ok(ev)) if !started && ev.method == "Page.frameStartedNavigating" && main(&ev) => {
                    let kind = ev.params.get("navigationType").and_then(Value::as_str).unwrap_or("");
                    if kind != "sameDocument" && kind != "historySameDocument" {
                        started = true;
                        crate::trace::log(format!("cover {tab}: the click started a navigation: the cover stays until the next page comes"));
                    }
                }
                Ok(Ok(ev)) if started && ev.method == "Page.frameStoppedLoading" && main(&ev) => {
                    // 커밋 알림이 멈춤 알림 바로 뒤에 올 수 있다
                    let grace = Instant::now() + Duration::from_millis(150);
                    while let Ok(Ok(ev)) = timeout_at(grace, rx.recv()).await {
                        if committed(&ev) {
                            return true;
                        }
                    }
                    crate::trace::log(format!("cover {tab}: the navigation ended without a new page (a download or 204)"));
                    return false;
                }
                Ok(Ok(_)) | Ok(Err(RecvError::Lagged(_))) => {}
                Ok(Err(RecvError::Closed)) => return false,
                Err(_) => {
                    if started {
                        crate::trace::log(format!("cover {tab}: the next page did not come in {} ms: lifting the cover", limit.as_millis()));
                    }
                    return false;
                }
            }
        }
    }

    /// 덮개를 걷는다: 모은 스크롤을 더해 최종 자리를 맞추고, 덮개 위에서 한 눌림을 덮개 아래에서 되살린 페이지에 다시 한 뒤(다른 문서로 옮기면 덮개는 그 문서와 함께
    /// 사라진다) 덮개를 걷는다. 덮개가 떠 있는 동안 입력 받을 자리는 남는다(`Phase::Replay`): 그 사이 덮개 위에서 더 누른 것은 앞의 것이 끝난 뒤 같은 길로
    /// 누르고(`replay_round`), 더 친 글자는 그 칸에 이어 넣고(`replay_typing`), 더 굴린 휠·이동 키는 걷기 전에 더한다. 덮개를 걷은 뒤에 칸을 거둔다:
    /// 걷는 사이(두 프레임)에 덮개가 받은 것도 마저 맡는다.
    pub(crate) async fn finish_cover(self: &Arc<Self>, tab: &str, session: &str) {
        let src = {
            let mut st = self.st.lock().unwrap();
            let errored = st.cur_loader.get(tab).and_then(|l| st.docs.get(tab)?.iter().find(|(x, _)| x == l)).and_then(|(_, d)| d.status).is_some_and(|s| s >= 400);
            match st.cover.get_mut(tab) {
                // 복사본으로 돌아가는 중이다(GET이 오류 응답이었다): 덮개를 걷어 오류 화면을 비추지 않는다
                Some(c) if c.phase == Phase::Up && c.post && errored => None,
                Some(c) if c.phase == Phase::Up => {
                    c.phase = Phase::Replay;
                    Some((
                        Src { token: c.token.clone(), orig: c.orig.clone(), loader: c.loader.clone(), up_at: c.up_at },
                        c.target,
                        (c.key_x, c.key_scroll, c.key_edge),
                        c.pane_wheel.is_some(),
                    ))
                }
                _ => None,
            }
        };
        let Some((src, target, mut keys_seen, pane_wheeled)) = src else { return };
        // 덮개 위의 휠·이동 키는 페이지 스크롤이다. 안쪽 칸 위의 휠로 되살렸으면 덮개에서 그 칸이 그려진 자리 위의 휠만 그 칸의 것이다(`px`·`py`: 끝에 그 칸에 더한다)
        let (mut wheels, bottom) = self.cover_wheels(tab, session).await.unwrap_or_default();
        let base_y = |edge: Option<(bool, u64)>, bottom| match edge {
            Some((true, _)) => bottom,
            Some((false, _)) => 0,
            None => target.1,
        };
        let mut want = (
            (target.0 + wheels[0].round() as i64 + keys_seen.0).max(0),
            (base_y(keys_seen.2, bottom) + wheels[1].round() as i64 + keys_seen.1).max(0),
        );
        // 덮개 아래에서 최종 자리를 맞춘다(사용자가 덮개 위에서 스크롤했을 때). 덮개 아래의 문서가 되살린 그 문서일 때만(`scroll_source`).
        // 맞춘 자리를 복원이 계속 지키도록 적어 둔다
        let end = keys_seen.2.and_then(|(end, n)| end.then_some(n));
        if want != target || end.is_some() {
            if let Some(actual) = self.scroll_source(tab, session, &src, want, [false, false], end).await {
                if end.is_some() {
                    want = actual;
                }
                if let Some(r) = self.st.lock().unwrap().restore.get_mut(tab) {
                    r.x = want.0;
                    r.y = want.1;
                }
            }
        }
        // 새 문서가 그려졌다: 데워 둔 진짜 주소의 숨은 대상은 할 일을 마쳤다
        self.prewarm_release(tab, "the new document has painted");
        let mut rp = Replayed { complete: true, ..Default::default() };
        // 되살린 문서가 복사본의 그 화면이 아니거나(리다이렉트, 해시 길 `#/…`이 다르다), 사용자가 이미 만졌거나, 탭이 보이지 않으면 눌림도 휠도 이어 주지 않는다
        let work = self.st.lock().unwrap().cover.get(tab).map(|c| (c.clicks.len().saturating_sub(c.replayed), c.pane.is_some() || c.pane_wheel.is_some()));
        if let Some((clicks, wheel)) = work.filter(|(n, w)| *n > 0 || *w) {
            match page::metrics(&self.cdp, session, tab).await {
                Ok(m) if controls::same_page(&src.orig, &m.href) && m.visible && !m.user_scrolled => {}
                r => {
                    if r.is_ok() {
                        crate::trace::log(format!(
                            "cover {tab}: {clicks} recorded click(s) and the wheel over an inner pane ({wheel}) dropped (page differs, hidden, or the user already acted)"
                        ));
                    }
                    rp.broken = true;
                    rp.no_wheels = true;
                }
            }
        }
        // 사용자가 본 차례대로: 덮개(복사본의 화면)에서 누른 것은 그 화면의 배치, 곧 안쪽 칸이 동결 때의 자리에 있는 배치에서 찾아 누른다.
        // 덮개는 걷지 않은 채 덮개 아래에서 누른다(`replay_round`): 그 눌림이 이 탭을 다른 문서로 옮기면 사용자는 복사본의 화면 다음에 곧바로 그 문서를 본다
        // (덮개를 먼저 걷으면 되살린 페이지가 한 번 보인 뒤 넘어간다). 옮기지 않으면(같은 문서 안의 일, 새 탭, 내려받기·204) 그 뒤에 걷는다.
        // 칸을 굴린 휠은 사용자 눈에 아직 아무것도 움직이지 않았으니 그 뒤에 이어 준다(먼저 굴리면 칸 안의 것이 밀려 같은 것을 못 찾거나 멀리 갔다고 버린다)
        let mut revealed = false;
        loop {
            match self.replay_round(tab, session, &src, &mut rp, revealed).await {
                // 칸이 없어졌다(감시 시간에 덮개를 거뒀다, 다른 문서가 들어섰다): 거둔 쪽이 덮개도 걷었다
                Round::Gone => return,
                Round::Left => {
                    self.note_replayed_nav(tab);
                    self.cover_left(tab, "a click replayed under the cover took the tab to the next page");
                    return;
                }
                Round::Idle => {}
            }
            // 다시 누르는 동안에도 덮개가 떠 있어 사용자의 휠·이동 키·스페이스는 덮개가 받았다: 잃지 않게 페이지 스크롤로 마저 더한다
            // (안쪽 칸 위의 휠은 그 칸의 휠로 끝에 더한다. 덮개를 걷은 뒤 페이지에서 굴린 것과 같다)
            if let Some((now, bottom)) = self.cover_wheels(tab, session).await {
                let keys = self.st.lock().unwrap().cover.get(tab).map_or(keys_seen, |c| (c.key_x, c.key_scroll, c.key_edge));
                let absolute_y = keys.2 != keys_seen.2;
                let mut d = (now[0] - wheels[0] + (keys.0 - keys_seen.0) as f64, now[1] - wheels[1] + (keys.1 - keys_seen.1) as f64);
                if absolute_y {
                    d.1 = (base_y(keys.2, bottom) + keys.1) as f64 + now[1];
                }
                if !pane_wheeled {
                    d.0 += now[2] - wheels[2];
                    d.1 += now[3] - wheels[3];
                }
                wheels = now;
                keys_seen = keys;
                if absolute_y || d.0.abs() >= 1.0 || d.1.abs() >= 1.0 {
                    let end = keys.2.and_then(|(end, n)| (absolute_y && end).then_some(n));
                    let delta = (d.0.round() as i64, d.1.round() as i64);
                    if let Some((x, y)) = self.scroll_source(tab, session, &src, delta, [true, !absolute_y], end).await {
                        // The restore loop can keep running after reveal. Keep the actual, clamped position.
                        if let Some(r) = self.st.lock().unwrap().restore.get_mut(tab) {
                            r.x = x;
                            r.y = y;
                        }
                        crate::trace::log(format!("cover {tab}: scrolled to ({x},{y}) while the click was replayed"));
                    }
                }
            }
            // 이 차례 동안(이동을 기다리는 동안까지) 덮개 위에서 더 누른 것이 있으면 덮개를 걷기 전에 같은 길로 누른다
            let more = self.st.lock().unwrap().cover.get(tab).is_some_and(|c| c.phase == Phase::Replay && c.clicks.len() > c.replayed);
            if more {
                continue;
            }
            if revealed {
                break;
            }
            // 다시 누르는 동안 덮개 위에서 누른 링크: 덮개를 붙든 채(`hold`) `copy_link`가 누른다. 덮개는 그 눌림이 끝날 때 걷힌다(`release_cover`가 다시 여기로 온다)
            let links = {
                let mut st = self.st.lock().unwrap();
                let Some(c) = st.cover.get_mut(tab).filter(|c| c.phase == Phase::Replay) else { return };
                let links = std::mem::take(&mut c.later_links);
                if !links.is_empty() {
                    c.phase = Phase::Up;
                    c.settled = true;
                    c.hold += links.len() as u32;
                }
                links
            };
            if !links.is_empty() {
                crate::trace::log(format!("cover {tab}: {} link click(s) made on the cover while a click was replayed: pressing them under the cover", links.len()));
                for l in links {
                    self.copy_link_held(tab, l);
                }
                return;
            }
            let _ = page::eval_top(&self.cdp, session, tab, COVER_REVEAL).await;
            crate::trace::log(format!("cover {tab}: revealed at {want:?}"));
            revealed = true;
        }
        // 덮개가 걷혔다: 입력 받을 자리를 거둔다
        // 걷는 사이 덮개 위에서 누른 링크: 덮개 없이 되살린 페이지에서 누른다(원래 주소·링크 속성은 칸에서 읽으므로 칸을 거두기 전에 넘긴다)
        let late = self.st.lock().unwrap().cover.get_mut(tab).map(|c| std::mem::take(&mut c.later_links)).unwrap_or_default();
        for l in late {
            self.copy_link(tab, l);
        }
        let (script, cover) = self.take_cover(tab);
        self.drop_cover_script(session, script).await;
        let Some(cover) = cover else { return };
        if rp.no_wheels {
            return;
        }
        if let Some((x, y, dx, dy)) = cover.pane {
            self.scroll_pane(tab, session, &cover.orig, (x, y, dx, dy)).await;
        }
        // 그 칸은 덮개를 걷을 때까지 위치 지키기(`revive::restore_scroll`)가 동결 때의 자리로 지켰고, 이 뒤로는 아무도 건드리지 않는다(`inner`·`panes`에서 뺐다)
        if let Some((pane, dx, dy)) = cover.pane_wheel.and_then(|(i, dx, dy)| Some((cover.panes.get(i)?, dx + wheels[2], dy + wheels[3]))) {
            self.put_wheeled_pane(tab, session, &cover.orig, pane, dx, dy).await;
        }
    }

    /// 덮개가 모은 휠(`COVER_FREEZE`): [페이지 x, 페이지 y, 안쪽 칸 x, 안쪽 칸 y]. 덮개가 없는 문서면 None.
    async fn cover_wheels(&self, tab: &str, session: &str) -> Option<([f64; 4], i64)> {
        let v = page::eval_top(&self.cdp, session, tab, COVER_FREEZE).await.ok().filter(Value::is_object)?;
        let n = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        Some(([n("wx"), n("wy"), n("px"), n("py")], n("bottom") as i64))
    }

    /// 덮개 위에서 한 스크롤을 페이지에 더한다(`by`면 그만큼, 아니면 그 자리로): 덮개 아래의 문서가 되살린 그 문서일 때만(로더 id, 덮개의 표지: `COVER_SCROLL`).
    /// 다시 누른 링크·단추가 연 다음 문서가 그 사이 들어섰으면 그 문서를 스크롤하지 않고 None. 스크롤했으면 그 뒤의 자리.
    async fn scroll_source(&self, tab: &str, session: &str, src: &Src, want: (i64, i64), by: [bool; 2], end: Option<u64>) -> Option<(i64, i64)> {
        let mut placed = None;
        for attempt in 0..6 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            if src.loader.is_some() && self.st.lock().unwrap().cur_loader.get(tab) != src.loader.as_ref() {
                break;
            }
            let follow = end.zip(placed).map(|(n, (x, y))| (n, x, y));
            let args = [json!(src.token), json!(src.orig), json!(want.0), json!(want.1), json!(by), json!(follow)];
            let Ok(r) = page::call_top(&self.cdp, session, tab, COVER_SCROLL, &args).await else { break };
            let (Some(x), Some(y)) = (r["x"].as_i64(), r["y"].as_i64()) else { break };
            placed = Some((x, y));
            if !retry_scroll(want, (x, y), by, end, r["input"].as_u64()) {
                break;
            }
        }
        if placed.is_none() {
            crate::trace::log(format!("cover {tab}: scroll dropped (source changed or the user took over)"));
        }
        placed
    }

    /// 복사본의 끝에서 휠로 밀어 되살렸다면, 되살린 페이지에서 그 휠이 가리킨 자리 밑의 안쪽 스크롤 칸을 그만큼 스크롤한다(스크롤은 되돌릴 수 있는 일이다).
    /// 복사본에는 안쪽 칸이 스크롤되는 곳이 없어 휠이 그 칸을 못 움직이고 끝에서 되살리기만 했다. 되살린 문서가 그 문서가 아니거나 탭이 보이지 않으면 하지 않는다.
    /// 덮개를 걷은 뒤(눌림을 되풀이하는 동안) 사용자가 되살린 페이지를 직접 만졌어도 하지 않는다(`user_acted`: 되풀이한 눌림은 세지 않는다). 사용자와 다투지 않는다.
    async fn scroll_pane(&self, tab: &str, session: &str, orig: &str, (x, y, dx, dy): (f64, f64, f64, f64)) {
        let Ok(m) = page::metrics(&self.cdp, session, tab).await else { return };
        if !controls::same_page(orig, &m.href) || !m.visible || m.user_acted {
            crate::trace::log(format!("cover {tab}: the wheel over an inner pane was dropped (page differs, hidden, or the user acted on the revived page)"));
            return;
        }
        let r = page::call_top(&self.cdp, session, tab, SCROLL_PANE_AT, &[json!(x), json!(y), json!(dx), json!(dy)]).await.unwrap_or(Value::Null);
        crate::trace::log(format!("cover {tab}: the wheel at ({x:.0},{y:.0}) by ({dx:.0},{dy:.0}) on the revived page: {}", r.as_str().unwrap_or("unknown")));
    }

    /// 이미지 복사본의 안쪽 칸 위에서 굴려 되살렸다: 되살린 페이지에서 그 칸(동결 때 적은 선택자, 표지가 맞는 것만)을 동결 때의 자리 + 그 휠로 맞춘다.
    /// 지금 자리에서 더하지 않는다: 사이트가 불러오며 칸을 옮겼거나(지금 메뉴 항목으로), 되풀이한 눌림이 그 항목을 가운데로 옮겼어도 사용자가 본 자리에서 굴린 만큼이다.
    /// 지키는 조건은 `scroll_pane`과 같다(맞추기 바로 앞에서 본다: 그 사이 사용자가 굴린 칸을 덮어쓰지 않는다).
    async fn put_wheeled_pane(&self, tab: &str, session: &str, orig: &str, pane: &crate::store::Pane, dx: f64, dy: f64) {
        let Ok(m) = page::metrics(&self.cdp, session, tab).await else { return };
        if !controls::same_page(orig, &m.href) || !m.visible || m.user_acted {
            crate::trace::log(format!("cover {tab}: the wheel over an inner pane of the copy was dropped (page differs, hidden, or the user acted on the revived page)"));
            return;
        }
        // 범위 밖이면 페이지 쪽이 칸의 실제 범위로 맞춘다(끝에서 시작하는 칸은 음수다: `js::PANE_PUT`)
        let (x, y) = ((pane.x as f64 + dx).round() as i64, (pane.y as f64 + dy).round() as i64);
        let r = page::call_top(&self.cdp, session, tab, js::PANE_PUT, &[pane.find_json(x, y)]).await.unwrap_or(Value::Null);
        crate::trace::log(format!(
            "cover {tab}: the wheel over an inner pane of the copy by ({dx:.0},{dy:.0}): the pane at ({x},{y}) on the revived page: {}",
            r.as_str().unwrap_or("unknown")
        ));
    }

    /// 덮개 아래에서: 아직 다시 누르지 않은 눌림(`clicks[replayed..]`, 그동안 덮개 위에서 더 누른 것까지)을 차례대로 되살린 페이지에서 같은 것을 찾아 확신이 있을 때만
    /// 누르고(`press_one`), 글자 칸이었으면 쳐 둔 글자를 넣는다(`replay_typing`). 하나라도 눌렀으면(글자 칸도: 그 처리기가 이 탭을 옮길 수 있다) 이 탭이 다른 문서로
    /// 가는지 본다: 가면 `Left`. 하나를 누르지 못하면 그 뒤의 눌림은 모두 버린다(앞의 눌림을 딛고 한 것이다). 칸이 없어졌으면 `Gone`.
    /// (되살린 문서가 그 문서인지, 사용자가 이미 만졌는지는 `finish_cover`가 먼저 본다.)
    async fn replay_round(self: &Arc<Self>, tab: &str, session: &str, src: &Src, rp: &mut Replayed, revealed: bool) -> Round {
        let mut rx: Option<Receiver<Event>> = None;
        let mut pressed = false;
        loop {
            let next = {
                let mut st = self.st.lock().unwrap();
                let Some(c) = st.cover.get_mut(tab).filter(|c| c.phase == Phase::Replay) else { return Round::Gone };
                let left = c.clicks.len().saturating_sub(c.replayed);
                if left == 0 {
                    None
                } else if rp.broken {
                    c.replayed = c.clicks.len();
                    crate::trace::log(format!("cover {tab}: {left} later click(s) made on the cover dropped (an earlier one was not replayed)"));
                    None
                } else {
                    let n = c.replayed;
                    c.replayed += 1;
                    let (ci, at, _, frac, ref hit) = c.clicks[n];
                    Some((ci, at, c.controls[ci].clone(), c.typing_lost_at.is_some_and(|a| n >= a), frac, hit.clone()))
                }
            };
            let Some((ci, at, rec, typing_lost, frac, hit)) = next else { break };
            // 모든 눌림을 되풀이했을 때만 true: 중간에 그만두었으면 글자가 간 칸이 어디인지 알 수 없다
            rp.complete = false;
            let Some((_, pick)) = self.press_one(tab, session, src, (ci, at, &rec, typing_lost, frac, hit.as_ref()), revealed, &mut rx).await else {
                rp.broken = true;
                continue;
            };
            pressed = true;
            crate::trace::log(format!("cover {tab}: replayed a click on a {:?} control", rec.k));
            rp.typed_into = None;
            if rec.k == Kind::Text {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let f = page::call_top(&self.cdp, session, tab, controls::IS_FOCUSED, &[json!(pick)]).await.unwrap_or(Value::Null);
                if f.as_bool() == Some(true) {
                    rp.typed_into = Some(ci);
                } else if let Some(why) = f.as_str() {
                    crate::trace::log(format!("cover {tab}: the clicked field does not have the focus: {why}"));
                }
            }
            rp.complete = true;
            // 누른 것이 페이지를 바꿨을 수 있다(창이 열렸다, 목록이 바뀌었다): 다음 눌림은 새 화면에서 다시 찾아 확신이 있을 때만 누른다(없어졌거나 밀렸으면 거기서 그만둔다)
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        self.replay_typing(tab, session, rp).await;
        if self.replay_loose_keys(tab, session, src, rp, &mut rx).await {
            pressed = true;
        }
        if self.replay_frame_click(tab, session, src, rp, &mut rx).await {
            pressed = true;
        }
        if let (true, Some(mut rx)) = (pressed, rx) {
            let limit = WATCHDOG.saturating_sub(src.up_at.map(|t| t.elapsed()).unwrap_or_default()).max(Duration::from_secs(2));
            if self.went_to_next_document(tab, session, &mut rx, REPLAY_NAV_START, limit).await {
                return Round::Left;
            }
        }
        Round::Idle
    }

    /// 누르기 직전마다 다시 보는 조건: 눌림이 너무 오래되지 않았고, 탭이 보이고, 같은 페이지이고, (덮개를 걷은 뒤에는) 사용자가 되살린 페이지를 아직 만지지 않았다.
    /// 늦게 그리는 컨트롤을 기다리는 동안 이 조건이 바뀔 수 있다(탭 전환, 뒤로 가기, 사용자가 쓰기 시작함).
    async fn still_pressable(&self, tab: &str, session: &str, src: &Src, at: u64, name: &str, revealed: bool) -> bool {
        let age = now_ms().saturating_sub(at);
        if age > CLICK_TTL_MS {
            crate::trace::log(format!("cover {tab}: click on {name:?} dropped: too old ({age} ms)"));
            return false;
        }
        // 탭이 숨겨졌거나 다른 화면으로 갔으면 그만둔다. 덮개를 걷은 뒤에 누르는 것(걷는 사이 덮개 위에서 누른 것)은 사용자가 되살린 페이지를 이미 만졌으면 누르지 않는다
        // (다시 누르는 이벤트는 신뢰되지 않아 사용자가 만진 것으로 세지 않는다)
        match page::metrics(&self.cdp, session, tab).await {
            Ok(m) if m.visible && controls::same_page(&src.orig, &m.href) && !(revealed && m.user_acted) => true,
            _ => {
                crate::trace::log(format!("cover {tab}: click on {name:?} not replayed: the tab was hidden, left the page or was used first"));
                false
            }
        }
    }

    /// 덮개 아래에서 눌림 하나를 다시 누른다: 동결 때 적은 컨트롤 `ci`(`rec`)를 시각 `at`에 눌렀다. 누르지 않으면(오래됐다, 화면이 다르다, 확신이 없다, 가려졌다) None.
    /// 누르면 `PREPARE_CLICK`가 돌려준 값과 고른 후보 순번. 덮개는 비켜서지 않는다: 찾기·가려짐 판정은 한 번의 평가 안에서만 덮개 아래를 보고(`see_through`),
    /// 누르기는 페이지 안에서 한다(`REPLAY_PRESS`). 누르기 직전에 `rx`(아직 없으면)를 받기 시작한다: 그 눌림이 시작한 이동을 놓치지 않는다.
    /// 누르는 동안(이벤트를 보내기 시작한 때부터 누르기가 돌아올 때까지) 덮개 위에서 같은 것을 또 누른 것은 같은 눌림으로 본다(`Cover::pressing`).
    /// 살아 있는 페이지에서 그 컨트롤을 쓸 수 없으면(`:disabled`) 누르지 않는다.
    async fn press_one(&self, tab: &str, session: &str, src: &Src, (ci, at, rec, typing_lost, frac, hit): (usize, u64, &Control, bool, Option<(f64, f64)>, Option<&controls::Hit>), revealed: bool, rx: &mut Option<Receiver<Event>>) -> Option<(Value, usize)> {
        if !self.still_pressable(tab, session, src, at, &rec.name, revealed).await {
            return None;
        }
        let covered = || crate::trace::log(format!("cover {tab}: click not replayed: the control is covered or gone"));
        // 동결 때 적은 컨트롤이 아닌 것을 누른 눌림: 그 자리에 복사본에서 본 것과 같은 것이 있을 때만 그 자리를 누른다(`controls::FIND_SPOT`, 위치 맞추기가 끝난 뒤다).
        // 스크롤하지 않는다(사용자가 화면에서 본 자리다)
        let (pos, pick) = if let Some(spot) = &rec.spot {
            if typing_lost {
                crate::trace::log(format!("cover {tab}: click on an unrecorded spot not replayed: {}", controls::AFTER_LOST_KEYS));
                return None;
            }
            let r = page::call_top(&self.cdp, session, tab, &see_through(controls::FIND_SPOT), &[serde_json::to_value(spot).unwrap_or(Value::Null)]).await.unwrap_or(Value::Null);
            if r.get("ok").and_then(Value::as_bool) != Some(true) {
                crate::trace::log(format!("cover {tab}: click on an unrecorded spot not replayed: {}", r.get("why").and_then(Value::as_str).unwrap_or("unknown")));
                return None;
            }
            (r, 0)
        } else {
            // 스크립트가 늦게 그리는 컨트롤(load 뒤에 그리는 메뉴 …)은 아직 없거나 자리 잡기 전의 것일 수 있다: 문서를 다 읽고 `LATE_CONTROL`이 지날 때까지 다시 찾는다
            let t0 = std::time::Instant::now();
            let mut done_at: Option<std::time::Instant> = None;
            let mut retried = false;
            let pick = loop {
                if retried && !self.still_pressable(tab, session, src, at, &rec.name, revealed).await {
                    return None;
                }
                let found = page::call_top(&self.cdp, session, tab, &see_through(controls::FIND_CONTROL), &[serde_json::to_value(rec).unwrap_or(Value::Null)]).await.unwrap_or(Value::Null);
                let cands: Vec<controls::Feat> = serde_json::from_value(found.get("cands").cloned().unwrap_or(Value::Null)).unwrap_or_default();
                match controls::decide(rec, &cands, typing_lost) {
                    Verdict::Go(i) => break i,
                    Verdict::Skip(why) => {
                        let late = matches!(why, "gone" | "name changed" | "weak match" | "moved far");
                        if late && t0.elapsed() < LATE_CONTROL_MAX {
                            let ready = page::metrics(&self.cdp, session, tab).await.map(|m| m.ready).unwrap_or_default();
                            if ready == "complete" {
                                done_at.get_or_insert_with(std::time::Instant::now);
                            }
                            if done_at.is_none_or(|t| t.elapsed() < LATE_CONTROL) {
                                tokio::time::sleep(Duration::from_millis(150)).await;
                                retried = true;
                                continue;
                            }
                        }
                        crate::trace::log(format!("cover {tab}: click on a {:?} control not replayed: {why}", rec.k));
                        return None;
                    }
                }
            };
            (page::call_top(&self.cdp, session, tab, &see_through(controls::PREPARE_CLICK), &[json!(pick), json!(frac.map(|(a, b)| [a, b])), json!(hit)]).await.ok()?, pick)
        };
        if let Some(why) = pos.get("why").and_then(Value::as_str) {
            crate::trace::log(format!("cover {tab}: click on a {:?} control not replayed: {why}", rec.k));
            return None;
        }
        let (Some(x), Some(y)) = (pos.get("x").and_then(Value::as_f64), pos.get("y").and_then(Value::as_f64)) else {
            covered();
            return None;
        };
        if rx.is_none() {
            *rx = Some(self.cdp.subscribe());
        }
        // 목록 상자의 항목은 사용자가 누른 항목의 글과 같을 때만 고른다(HTML 복사본은 누른 항목, 이미지 복사본은 그 자리의 항목 글)
        let want = hit.filter(|h| h.text || h.tag == "option").map(|h| h.name.as_str());
        let r = page::call_top_as_user(&self.cdp, session, tab, REPLAY_PRESS, &[json!(x), json!(y), json!(want)]).await;
        match r {
            Ok(v) if v.get("disabled").and_then(Value::as_bool) == Some(true) => {
                crate::trace::log(format!("cover {tab}: click on a {:?} control not replayed: live control is disabled", rec.k));
                None
            }
            Ok(v) if !v.is_null() => {
                let t = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                if let Some(c) = self.st.lock().unwrap().cover.get_mut(tab) {
                    c.pressed(Pressing { ci, from: t("t0"), to: t("t1") });
                }
                Some((pos, pick))
            }
            _ => {
                covered();
                None
            }
        }
    }

    /// 글자: 그때까지의 눌림을 모두 되풀이했고 마지막으로 누른 것이 글자 칸이고(`typed_into`) 쳐 둔 편집이 안전할 때만 넣는다.
    /// 칸을 다시 알아본 그 자리에서 한 번에 확인하고 넣는다(`TYPE_INTO`): 그 사이 초점이 다른 칸으로 옮겨 갔거나(검증 뒤 이동), 칸이 비밀번호·인증번호 칸으로
    /// 바뀌었거나, 칸의 값이 사용자가 복사본에서 본 값(`controls::typed_over`)이 아니면 넣지 않는다. 넣은 뒤(`Cover::inserted`)에 덮개 위에서 더 친 것은
    /// 그 칸이 넣은 뒤의 값 그대로일 때만 잇는다. 글자 뒤에 친 엔터는 다 넣은 뒤 진짜 키로 한 번 누른다(`press_live_keys`: 양식 전송은 크롬이 한다).
    async fn replay_typing(self: &Arc<Self>, tab: &str, session: &str, rp: &mut Replayed) {
        let job = {
            let st = self.st.lock().unwrap();
            let Some(c) = st.cover.get(tab).filter(|c| c.phase == Phase::Replay) else { return };
            match (rp.complete, rp.typed_into, c.typed.edits_to_carry()) {
                (true, Some(ci), Some(all)) if c.focus == Some(ci) => {
                    let (done, prev) = match c.inserted.as_ref().filter(|(i, ..)| *i == ci) {
                        Some((_, done, v)) => (done.clone(), Some(v.clone())),
                        None => (Vec::new(), controls::typed_over(&c.controls[ci])),
                    };
                    let enter = c.typed.entered() && !c.entered;
                    let shift = c.typed.enter_shift();
                    match prev {
                        Some(prev) if all.starts_with(&done) && (all.len() > done.len() || enter) => Some((ci, c.controls[ci].clone(), all, done.len(), prev, enter, shift)),
                        Some(_) => None,
                        None => {
                            if !rp.typing_noted {
                                rp.typing_noted = true;
                                crate::trace::log(format!("cover {tab}: typed text dropped (what the field held on the copy is unknown)"));
                            }
                            None
                        }
                    }
                }
                _ => {
                    let kept = rp.typed_into.is_some_and(|ci| c.inserted.as_ref().is_some_and(|(i, done, _)| *i == ci && c.typed.edits_to_carry().as_ref() == Some(done)));
                    if !c.typed.is_empty() && !kept && !rp.typing_noted {
                        rp.typing_noted = true;
                        crate::trace::log(format!("cover {tab}: typed text dropped (not a safe, matched field)"));
                    }
                    None
                }
            }
        };
        let Some((ci, rec, all, from, prev, enter, shift)) = job else { return };
        if !controls::may_type_into(&rec) {
            return;
        }
        let rest: Vec<String> = all[from..].iter().map(|e| e.js()).collect();
        let args = [serde_json::to_value(&rec).unwrap_or(Value::Null), json!(rest), json!(prev)];
        let r = page::call_top(&self.cdp, session, tab, &see_through(controls::TYPE_INTO), &args).await.unwrap_or(Value::Null);
        let ok = r.get("ok").and_then(Value::as_bool) == Some(true);
        let why = r.get("why").and_then(Value::as_str).unwrap_or("");
        crate::trace::log(format!("cover {tab}: typed text replayed into the field: {ok}{}", if ok { String::new() } else { format!(" ({why})") }));
        if !ok {
            // 그 칸에 넣을 수 없었다: 그 뒤에 더 친 글자도, 엔터도 넣지 않는다
            rp.typed_into = None;
            rp.typing_noted = true;
            return;
        }
        let first = from == 0 && !rest.is_empty();
        if let Some(c) = self.st.lock().unwrap().cover.get_mut(tab) {
            c.inserted = Some((ci, all, r.get("v").and_then(Value::as_str).unwrap_or(&prev).to_string()));
            c.entered |= enter;
        }
        if enter {
            let keys: Vec<LiveKey> = LiveKey::from_key("Enter", shift).into_iter().collect();
            let ok = self.press_live_keys(tab, session, &keys, true).await;
            crate::trace::log(format!("cover {tab}: the Enter typed after the text sent to the live page: {ok}"));
        }
        // 페이지가 초점을 받은 칸을 조금 뒤에 같은 자리의 새 칸으로 바꿔 끼우면(위키백과의 검색 칸은 검색 모듈을 받은 뒤 바꾼다) 넣은 글이 옛 칸과 함께 사라진다:
        // 1.5초 동안 보다가 바뀌어 끼운 새 칸이 비어 있으면 넣은 글을 그 칸에 한 번 넣는다
        if first && !enter {
            let (me, tab, session) = (self.clone(), tab.to_string(), session.to_string());
            tokio::spawn(async move { me.follow_swapped_field(&tab, &session).await });
        }
    }

    /// 글자 칸 없이 복사본(덮개)에서 친 키(`Cover::loose_keys`: 사이트 단축키 `j`·`/`, 첫 Tab …)를 되살린 페이지에 진짜 키로 차례대로 한 번 누른다.
    /// 그때까지의 눌림을 모두 다시 눌렀고(`rp.complete`) 그 키 뒤에 누른 것이 없을 때만이다: 그 뒤의 눌림은 그 키가 닿지 않은 화면에서 한 것이라 누르지 않았다(`typing_lost_at`).
    /// 되살린 페이지에서 글자 칸에 초점이 있으면(페이지가 스스로 둔 초점, 다시 누른 칸) 누르지 않는다: 사용자는 칸 없이 친 것이다. 눌렀으면 true(그 키가 이 탭을 옮길 수 있다).
    async fn replay_loose_keys(&self, tab: &str, session: &str, src: &Src, rp: &Replayed, rx: &mut Option<Receiver<Event>>) -> bool {
        let keys = {
            let mut st = self.st.lock().unwrap();
            let Some(c) = st.cover.get_mut(tab).filter(|c| c.phase == Phase::Replay && !c.loose_keys.is_empty()) else { return false };
            let after = c.loose_keys[0].1 < c.clicks.len();
            let keys: Vec<LiveKey> = std::mem::take(&mut c.loose_keys).into_iter().map(|(k, _)| k).collect();
            if after || !rp.complete || rp.broken {
                crate::trace::log(format!("cover {tab}: {} key(s) typed on the copy with no field not replayed: {}", keys.len(), if after { "a click came after them" } else { "an earlier click was not replayed" }));
                return false;
            }
            keys
        };
        // 되살린 문서가 복사본의 그 화면이고, 보이고, 사용자가 아직 만지지 않았을 때만
        match page::metrics(&self.cdp, session, tab).await {
            Ok(m) if m.visible && controls::same_page(&src.orig, &m.href) && !m.user_acted => {}
            _ => {
                crate::trace::log(format!("cover {tab}: {} key(s) typed on the copy with no field not replayed: the tab was hidden, left the page or was used first", keys.len()));
                return false;
            }
        }
        if rx.is_none() {
            *rx = Some(self.cdp.subscribe());
        }
        let ok = self.press_live_keys(tab, session, &keys, false).await;
        crate::trace::log(format!(
            "cover {tab}: {} key(s) typed on the copy with no field {}",
            keys.len(),
            if ok { "sent to the live page" } else { "not replayed: a field on the live page has the focus" }
        ));
        ok
    }

    /// 복사본(덮개)에서 iframe 상자 안을 누른 것(`Cover::frame_click`)을 되살린 페이지에서 한 번 누른다: 같은 주소(출처·경로·질의, 조각은 뺀다)의 프레임이 하나 있고
    /// 그 상자가 동결 때 자리에서 8px 안이면(위치 맞추기가 끝났다) 그 프레임 안의 같은 자리에 진짜 마우스 눌림을 보낸다(다른 사이트 프레임은 스크립트로 누를 수 없다).
    /// 그 뒤에 누른 것이 없고 앞의 눌림을 모두 다시 눌렀을 때만이다. 아니면 되살리기만 하고 까닭을 적는다. 눌렀으면 true.
    async fn replay_frame_click(&self, tab: &str, session: &str, src: &Src, rp: &Replayed, rx: &mut Option<Receiver<Event>>) -> bool {
        let job = {
            let mut st = self.st.lock().unwrap();
            let Some(c) = st.cover.get_mut(tab).filter(|c| c.phase == Phase::Replay) else { return false };
            let Some((i, x, y, at)) = c.frame_click.take() else { return false };
            if at < c.clicks.len() || !rp.complete || rp.broken {
                crate::trace::log(format!("cover {tab}: the click inside a frame on the copy not replayed: {}", if at < c.clicks.len() { "a click came after it" } else { "an earlier click was not replayed" }));
                return false;
            }
            c.frames.get(i).cloned().map(|f| (f, x, y))
        };
        let Some((f, x, y)) = job else { return false };
        match page::metrics(&self.cdp, session, tab).await {
            Ok(m) if m.visible && controls::same_page(&src.orig, &m.href) && !m.user_acted => {}
            _ => {
                crate::trace::log(format!("cover {tab}: the click inside a frame on the copy not replayed: the tab was hidden, left the page or was used first"));
                return false;
            }
        }
        // 프레임 안의 문서가 다 읽힐 때까지(최상위 문서의 `complete`는 그 안의 프레임이 다 읽힌 뒤다) 기다린다: 빈 프레임을 누르지 않는다
        let arg = [serde_json::to_value(&f).unwrap_or(Value::Null), json!(x), json!(y)];
        let t0 = std::time::Instant::now();
        let r = loop {
            let r = page::call_top(&self.cdp, session, tab, FRAME_AT, &arg).await.unwrap_or(Value::Null);
            if r["wait"] != true || t0.elapsed() >= Duration::from_secs(8) {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        };
        let (Some(vx), Some(vy)) = (r.pointer("/at/0").and_then(Value::as_f64), r.pointer("/at/1").and_then(Value::as_f64)) else {
            crate::trace::log(format!("cover {tab}: the click inside a frame on the copy not replayed: {}", r.get("why").and_then(Value::as_str).unwrap_or("unknown")));
            return false;
        };
        if rx.is_none() {
            *rx = Some(self.cdp.subscribe());
        }
        let _ = page::call_top(&self.cdp, session, tab, crate::copy_link::POINTER_PASS, &[json!(true)]).await;
        let mut ok = true;
        for (t, b, n) in [("mouseMoved", "none", 0), ("mousePressed", "left", 1), ("mouseReleased", "left", 0)] {
            let p = json!({ "type": t, "x": vx, "y": vy, "button": b, "buttons": n, "clickCount": if t == "mouseMoved" { 0 } else { 1 } });
            ok &= self.cdp.page(session, "Input.dispatchMouseEvent", p).await.is_ok();
            if t == "mouseMoved" && !self.press_still(tab, session, vx, vy, "the click inside a frame").await {
                ok = false;
                break;
            }
        }
        let _ = page::call_top(&self.cdp, session, tab, crate::copy_link::POINTER_PASS, &[json!(false)]).await;
        crate::trace::log(format!("cover {tab}: the click inside a frame on the copy pressed in the same frame of the live page: {ok}"));
        ok
    }

    /// 되살린 페이지(덮개 아래)에 진짜 키(신뢰된 `Input.dispatchKeyEvent`)를 차례로 한 번씩 누른다. 그동안 덮개는 진짜 키를 막지 않는다(`st.pass`).
    /// `field`면 붙들어 둔 글자 칸(`__trTarget`)에 아직 초점이 있을 때만, 아니면 글자 칸에 초점이 없을 때만 누른다. 눌렀으면 true.
    pub(crate) async fn press_live_keys(&self, tab: &str, session: &str, keys: &[LiveKey], field: bool) -> bool {
        // 키마다 다시 확인한다: 앞의 키(Tab·단축키)가 초점을 글자 칸으로 옮기거나 문서를 옮겼으면 나머지는 누르지 않는다
        let tok = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        let tok = if field { Value::Null } else { json!(tok) };
        let mut ok = true;
        for (i, k) in keys.iter().enumerate() {
            let r = page::call_top(&self.cdp, session, tab, KEY_PASS, &[json!(true), json!(field), tok.clone(), json!(i == 0)]).await;
            if r.ok().and_then(|v| v.as_bool()) != Some(true) {
                if i > 0 {
                    crate::trace::log(format!("cover {tab}: {} of {} key(s) replayed: the page moved the focus to a field or left the document", i, keys.len()));
                }
                ok = i > 0 && ok;
                break;
            }
            for p in k.events() {
                ok &= self.cdp.page(session, "Input.dispatchKeyEvent", p).await.is_ok();
            }
        }
        let _ = page::call_top(&self.cdp, session, tab, KEY_PASS, &[json!(false), json!(false), Value::Null, json!(false)]).await;
        ok
    }

    /// 쳐 둔 글자를 넣은 칸을 페이지가 같은 자리의 새 칸으로 바꿔 끼우는지 1.5초 동안 본다(`controls::TYPE_FOLLOW`). 넣은 글은 덮개의 것(`Cover::inserted`)을 그때그때 읽는다.
    async fn follow_swapped_field(self: &Arc<Self>, tab: &str, session: &str) {
        let mut all = String::new();
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if let Some((.., s)) = self.st.lock().unwrap().cover.get(tab).and_then(|c| c.inserted.clone()) {
                all = s;
            }
            if all.is_empty() {
                return;
            }
            let r = page::call_top(&self.cdp, session, tab, controls::TYPE_FOLLOW, &[json!(all)]).await;
            match r.as_ref().ok().and_then(Value::as_str) {
                Some("same") => continue,
                Some("moved") => {
                    crate::trace::log(format!("cover {tab}: typed text replayed into the field the page swapped in"));
                    return;
                }
                Some(s) if s.starts_with("not followed: ") => {
                    crate::trace::log(format!("cover {tab}: the focus left the field the typed text went into; text not carried to the focused element: {}", &s[14..]));
                    return;
                }
                Some(s) => {
                    crate::trace::log(format!("cover {tab}: the page swapped the field after the typed text went in: {s}"));
                    return;
                }
                None => return,
            }
        }
    }
}

// End can trigger lazy expansion even at the current bottom. Other replay deltas apply once.
fn retry_scroll(want: (i64, i64), actual: (i64, i64), by: [bool; 2], end: Option<u64>, input: Option<u64>) -> bool {
    if end.is_some() {
        return end == input;
    }
    by == [false, false] && ((actual.0 - want.0).abs() > crate::revive::POS_TOLERANCE || (actual.1 - want.1).abs() > crate::revive::POS_TOLERANCE)
}

/// 덮개를 걷는 동안(`finish_cover`) 보는 되살린 문서: 덮개의 표지, 원래 주소, 로더 id, 덮개가 올라간 때.
struct Src {
    token: String,
    orig: String,
    loader: Option<String>,
    up_at: Option<std::time::Instant>,
}

/// 덮개 아래에서 다시 누르는 동안 이어지는 것(`replay_round`·`replay_typing`).
#[derive(Default)]
struct Replayed {
    /// 마지막으로 다시 누른 것이 비어 있던 글자 칸이면 그 컨트롤 순번(쳐 둔 글자를 넣을 곳).
    typed_into: Option<usize>,
    /// 그때까지의 눌림을 모두 다시 눌렀다.
    complete: bool,
    /// 하나를 누르지 못했다(또는 되살린 화면이 다르다): 그 뒤의 눌림은 버린다.
    broken: bool,
    /// 안쪽 칸 위의 휠(`pane`·`pane_wheel`)도 이어 주지 않는다(되살린 화면이 다르다, 사용자가 이미 만졌다).
    no_wheels: bool,
    /// 쳐 둔 글자를 버린 것을 로그에 적었다.
    typing_noted: bool,
}

/// 다시 누르기 한 차례의 끝.
enum Round {
    /// 누를 것을 다 눌렀고(또는 없고) 이 탭은 이 문서에 있다.
    Idle,
    /// 다시 누른 것이 이 탭을 다음 문서로 옮겼다.
    Left,
    /// 입력 받을 자리가 없어졌다(덮개를 거뒀다).
    Gone,
}

#[cfg(test)]
mod tests {
    use super::{Cover, In, Phase, Pressing, copy_rec_script, key_revives, retry_scroll};
    use crate::controls::{Control, Kind};

    #[test]
    fn covered_paging_uses_each_key_viewport_unless_a_field_owns_it() {
        let mut c = Cover::new("c".into(), "o".into(), vec![Control { k: Kind::Text, ..Default::default() }]);
        let down: In = serde_json::from_str(r#"{"key":"PageDown","vh":480}"#).unwrap();
        c.key_at(&down, false, 1);
        assert_eq!(c.key_scroll, 420);
        c.key_at(&In { key: "PageUp".into(), vh: 320, ..Default::default() }, false, 2);
        assert_eq!(c.key_scroll, 140);
        c.press(0, 3);
        c.key_at(&down, false, 4);
        c.key("End", false, false, 5);
        assert_eq!((c.key_scroll, c.key_edge), (140, None));
    }

    #[test]
    fn only_an_uninterrupted_end_follows_a_reached_bottom() {
        let mut c = Cover::new("c".into(), "o".into(), vec![]);
        c.key_at(&In { key: "End".into(), n: 3, dy: 120.0, ..Default::default() }, false, 1);
        let Some((true, n)) = c.key_edge else { panic!("expected End") };
        let bottom = (0, 900);
        assert!(retry_scroll(bottom, bottom, [false, false], Some(n), Some(3)));
        assert!(retry_scroll(bottom, (0, 1200), [true, false], Some(n), Some(3)));
        assert!(!retry_scroll(bottom, bottom, [false, false], None, Some(3)));
        assert!(!retry_scroll(bottom, bottom, [false, false], Some(n), Some(4)), "new wheel");
        c.key("ArrowUp", false, false, 5);
        assert_eq!(c.key_scroll + 120, -40);
        assert!(!retry_scroll(bottom, (0, 860), [true, false], Some(n), Some(5)));
    }

    /// 복사본에서 칸에 친 글자가 버려지면(다른 것을 눌렀다, 빈 곳을 눌렀다) 그 뒤의 눌림부터 "글자를 잃은 양식 위의 눌림"으로 센다.
    /// 마지막 칸에 친 글자(옮겨 줄 것)와 아무것도 치지 않은 칸은 세지 않는다.
    #[test]
    fn text_dropped_on_the_copy_marks_the_clicks_after_it() {
        let ctl = |k| Control { k, ..Default::default() };
        let mut c = Cover::new("c".into(), "http://a/".into(), vec![ctl(Kind::Text), ctl(Kind::Button), ctl(Kind::Text)]);
        c.press(0, 1000);
        c.press(2, 2000);
        c.press(0, 3000);
        assert_eq!(c.typing_lost_at, None, "clicking fields without typing loses nothing");
        c.typed.push_key("a");
        c.press(1, 4000);
        assert_eq!(c.typing_lost_at, Some(3), "the click on the button comes after the dropped text");
        assert_eq!(c.clicks.len(), 4);
        // 마지막 칸에 친 글자는 옮겨 줄 것이다
        let mut d = Cover::new("c".into(), "http://a/".into(), vec![ctl(Kind::Text)]);
        d.press(0, 1000);
        d.typed.push_key("a");
        assert_eq!(d.typing_lost_at, None);
        // 빈 곳을 눌러 칸을 떠났다
        d.drop_typed();
        assert_eq!((d.typing_lost_at, d.focus), (Some(1), None));
    }

    /// 글자 뒤에 윗글쇠와 함께 친 엔터(채팅 입력창의 줄바꿈)는 윗글쇠를 붙여 누른다. 그냥 엔터는 그대로다.
    #[test]
    fn shift_enter_after_typed_text_is_replayed_with_shift() {
        let ctl = Control { k: Kind::Text, ..Default::default() };
        for (shift, mods) in [(true, 8), (false, 0)] {
            let mut c = Cover::new("c".into(), "http://a/".into(), vec![ctl.clone()]);
            c.press(0, 1000);
            c.key("a", true, false, 1100);
            c.key("Enter", true, shift, 1200);
            assert!(c.typed.entered());
            let key = super::LiveKey::from_key("Enter", c.typed.enter_shift()).unwrap();
            assert!(key.events().iter().all(|e| e["modifiers"] == mods), "shift {shift}: {:?}", key.events());
        }
    }

    #[test]
    fn a_scrolled_cover_distinguishes_the_body_from_a_fixed_panel() {
        let mut c = Cover::new("c".into(), "https://a.test/".into(), vec![]);
        c.hit_origin = (0.0, 2000.0);
        c.hit_pins.push([0.0, 0.0, 200.0, 80.0, 0.0, 300.0, 40.0]);
        for x in [2.0, 198.0] {
            for y in [2.0, 78.0] {
                assert!(c.cover_point(x, y).is_none(), "transparent corner over another link");
            }
        }
        assert_eq!(c.cover_point(100.0, 30.0).unwrap().1, 330.0);
        assert_eq!(c.cover_point(201.0, 30.0).unwrap().1, 2030.0);
        c.hit_pins.push([0.0, 0.0, 120.0, 60.0, 0.0, 0.0, 0.0]);
        assert!(c.cover_point(100.0, 30.0).is_none());
        c.html = true;
        assert!(c.cover_point(201.0, 30.0).is_none());
    }

    /// 칸을 누르지 않고 친 키, 비밀 칸에 친 키, 칸에 친 Tab·Enter·입력기 조합(옮길 수 없다)도 옮기지 못한 입력이다: 그 뒤의 눌림은 모두 막힌다.
    /// 복사본이 스스로 처리하는 키(스크롤)와 키가 아닌 것(수정 키·F 키·복사 같은 단축키)은 세지 않는다.
    #[test]
    fn any_keyboard_input_that_cannot_be_carried_marks_the_clicks_after_it() {
        let ctl = |k, itype: &str, sens| Control { k, itype: itype.into(), sens, ..Default::default() };
        let fresh = || Cover::new("c".into(), "http://a/".into(), vec![ctl(Kind::Text, "text", false), ctl(Kind::Button, "", false), ctl(Kind::Text, "password", false), ctl(Kind::Text, "text", true)]);
        // 칸을 누르지 않고(Tab으로 옮겨 가) 친 글자: 그 뒤의 눌림
        for (is_copy, keys) in [(true, vec!["Tab", "a"]), (false, vec!["Tab"]), (true, vec!["x"]), (true, vec!["Enter"]), (false, vec!["Escape"]), (true, vec!["Process"]), (true, vec!["Dead"]), (true, vec!["Edit"]), (false, vec!["Backspace"])] {
            let mut c = fresh();
            c.press(1, 1000);
            for k in &keys {
                c.key(k, is_copy, false, 1100);
            }
            assert_eq!(c.typing_lost_at, Some(1), "{keys:?} with no field clicked (copy {is_copy})");
            c.press(1, 5000);
            assert_eq!((c.typing_lost_at, c.clicks.len()), (Some(1), 2));
        }
        // 비밀 칸(종류가 password, 이름이 비밀 칸)에 친 글자
        for field in [2, 3] {
            let mut c = fresh();
            c.press(field, 1000);
            c.key("s", true, false, 1100);
            assert_eq!(c.typing_lost_at, Some(1), "field {field}");
            assert!(c.typed.is_empty(), "nothing typed toward a secret field is kept");
        }
        // 글자 칸에 친 Tab·Enter·입력기 조합: 칸을 떠날 때(다음 눌림) 옮기지 못한 것이 된다
        for k in ["Tab", "Enter", "Process"] {
            let mut c = fresh();
            c.press(0, 1000);
            c.key("a", true, false, 1100);
            c.key(k, true, false, 1200);
            c.press(1, 2000);
            assert_eq!(c.typing_lost_at, Some(1), "{k} in a field");
        }
        // 세지 않는 키: 복사본이 스크롤하는 이동 키·스페이스, 수정 키·잠금 키·F 키·미디어 키, 단축키(복사·찾기)
        let mut c = fresh();
        c.press(1, 1000);
        for k in ["ArrowDown", "PageDown", "End", "Home", " ", "Shift", "Meta", "CapsLock", "F5", "MediaPlayPause", "Shortcut"] {
            c.key(k, true, false, 1100);
            c.key(k, false, false, 1100);
        }
        assert_eq!(c.typing_lost_at, None);
        // 덮개 위의 스페이스(칸 없이)는 스크롤로 센다
        assert!(c.key_scroll > 0);
        // 글자 칸에 친 보통 글자는 옮겨 줄 것이다(그 칸이 마지막이면 잃지 않는다)
        let mut c = fresh();
        c.press(0, 1000);
        for k in ["h", "i", "Shift", "!"] {
            c.key(k, true, false, 1100);
        }
        assert_eq!((c.typing_lost_at, c.typed.text().as_deref()), (None, Some("hi!")));
    }

    /// 글자 칸에 둔 채 친 키 가운데 칸을 바꾸지 않는 것(⌘C·⌘A 같은 단축키, 화살표·Home·End, 윗글쇠만)은 옮기지 못한 입력이 아니다:
    /// 칸을 누르고 ⌘C를 친 뒤 단추를 누르면 그 눌림은 되풀이한다. 칸을 바꿀 수 있는 키(글자·지우기·편집 단축키·Enter·입력기 조합)는 센다.
    #[test]
    fn keys_that_leave_the_field_unchanged_do_not_drop_the_clicks_after_them() {
        let ctl = |k, itype: &str| Control { k, itype: itype.into(), ..Default::default() };
        let fresh = || Cover::new("c".into(), "http://a/".into(), vec![ctl(Kind::Text, "text"), ctl(Kind::Button, ""), ctl(Kind::Text, "password")]);
        for field in [0, 2] {
            for is_copy in [true, false] {
                for keys in [vec!["Shortcut"], vec!["Shortcut", "Shortcut"], vec!["ArrowLeft", "ArrowRight", "Home", "End"], vec!["Shift", "Shift"], vec!["ArrowUp", "ArrowDown"]] {
                    let mut c = fresh();
                    c.press(field, 1000);
                    for k in &keys {
                        c.key(k, is_copy, false, 1100);
                    }
                    // 칸을 떠나 단추를 누른다
                    c.press(1, 2000);
                    assert_eq!(c.typing_lost_at, None, "{keys:?} in field {field} (copy {is_copy})");
                    assert_eq!(c.clicks.iter().map(|x| x.0).collect::<Vec<_>>(), vec![field, 1], "the button click is kept for replay");
                }
                for keys in [vec!["a"], vec!["Backspace"], vec!["Delete"], vec!["Edit"], vec!["Enter"], vec!["Process"], vec!["Dead"], vec!["Shortcut", "a"], vec!["Home", "Backspace"]] {
                    let mut c = fresh();
                    c.press(field, 1000);
                    for k in &keys {
                        c.key(k, is_copy, false, 1100);
                    }
                    c.press(1, 2000);
                    assert_eq!(c.typing_lost_at, Some(1), "{keys:?} in field {field} (copy {is_copy})");
                }
            }
        }
    }

    /// 덮개 아래에서 다시 누르는 동안(이벤트를 보내기 시작한 때부터 누르기가 돌아올 때까지, 페이지 시각) 덮개 위에서 같은 컨트롤을 또 누른 것은 같은 눌림이다(두 번 누르지 않는다).
    /// 그 알림이 누르기가 돌아온 것보다 먼저 닿았어도 같다. 다른 컨트롤의 눌림과, 누르기가 끝난 뒤의 같은 컨트롤 눌림(바로 뒤라도: 수량 더하기를 거푸 누른 것)은 줄 선다.
    /// 시각을 모르는 눌림은 합치지 않는다. 아직 누르지 않은 눌림은 다섯까지(이미 누른 것은 세지 않는다).
    #[test]
    fn a_click_on_the_control_being_replayed_is_the_same_click() {
        let ctl = |k| Control { k, ..Default::default() };
        let mut c = Cover::new("c".into(), "http://a/".into(), vec![ctl(Kind::Button), ctl(Kind::Button)]);
        c.press(0, 1_000);
        c.replayed = 1;
        c.pressed(Pressing { ci: 0, from: 50_000.0, to: 51_500.0 });
        c.press_at(0, 5_000, 50_700.0);
        assert_eq!(c.clicks.len(), 1, "the same button while it is being pressed under the cover");
        c.press_at(1, 5_100, 50_800.0);
        assert_eq!(c.clicks.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0, 1], "another button is queued");
        c.press_at(0, 5_200, 51_501.0);
        assert_eq!(c.clicks.len(), 3, "the same button right after the press returned is a new click");
        c.press(1, 5_300);
        c.press_at(0, 5_400, 0.0);
        assert_eq!(c.clicks.len(), 5, "a click without a page time is never merged");

        // 누르는 동안의 덮개 눌림 알림이 누르기가 돌아온 것보다 먼저 닿았다: 줄 선 것에서 거둔다(다른 단추와 끝난 뒤의 것은 남긴다)
        let mut c = Cover::new("c".into(), "http://a/".into(), vec![ctl(Kind::Button), ctl(Kind::Button)]);
        c.press(0, 1_000);
        c.replayed = 1;
        c.press_at(0, 2_000, 60_100.0);
        c.press_at(1, 2_050, 60_200.0);
        c.press_at(0, 2_100, 61_200.0);
        c.typing_lost_at = Some(3);
        c.pressed(Pressing { ci: 0, from: 60_000.0, to: 61_000.0 });
        assert_eq!(c.clicks.iter().map(|x| x.2).collect::<Vec<_>>(), vec![0.0, 60_200.0, 61_200.0], "the early report of a click during the press is withdrawn");
        assert_eq!(c.typing_lost_at, Some(2), "the mark of lost typing follows the clicks it pointed at");
        for t in 0..10 {
            c.press(t % 2, 10_000 + t as u64 * 1_000);
        }
        assert_eq!(c.clicks.len() - c.replayed, 5, "at most five clicks wait for their replay");
    }

    /// 안쪽 칸 위의 휠: 첫 휠만 되살리기를 시작하고, 되살리는 동안(이동을 보내기 전이든 뒤든) 같은 칸 위의 휠은 모두 더한다.
    /// 다른 칸 위의 휠과 덮개가 올라간 뒤의 복사본 알림은 더하지 않는다.
    #[test]
    fn wheels_over_the_same_pane_add_up_while_reviving() {
        let mut c = Cover::new("c".into(), "http://a/".into(), Vec::new());
        assert!(c.add_pane_wheel(2, 0.0, 100.0));
        // 아직 복사본을 보는 중(되살리기를 준비하는 중)에 온 둘째 묶음: 덮어쓰지 않고 더한다, 다시 되살리지 않는다
        assert!(!c.add_pane_wheel(2, 0.0, 60.0));
        assert!(!c.add_pane_wheel(0, 0.0, 500.0));
        assert_eq!(c.pane_wheel, Some((2, 0.0, 160.0)));
        c.phase = Phase::Pending;
        assert!(!c.add_pane_wheel(2, 10.0, 40.0));
        assert_eq!(c.pane_wheel, Some((2, 10.0, 200.0)));
        c.phase = Phase::Up;
        assert!(!c.add_pane_wheel(2, 0.0, 999.0));
        assert_eq!(c.pane_wheel, Some((2, 10.0, 200.0)));
        // 다른 이유(키)로 되살리기 시작했는데 아직 덮개를 걸기 전이면 휠은 적어 두기만 한다(덮개 스크립트가 그 칸을 안고 걸린다)
        let mut k = Cover::new("c".into(), "http://a/".into(), Vec::new());
        assert!(k.add_pane_wheel(1, 0.0, 80.0));
        assert_eq!(k.pane_wheel, Some((1, 0.0, 80.0)));
        // 덮개 스크립트가 칸 없이 걸린 뒤(`Pending`인데 걸쇠가 없다)의 칸 위 휠은 페이지 스크롤이다: 걸쇠를 걸지 않고 페이지에 더할 거리로 센다
        let mut p = Cover::new("c".into(), "http://a/".into(), Vec::new());
        p.phase = Phase::Pending;
        assert!(!p.add_pane_wheel(1, 0.0, 80.0));
        assert!(!p.add_pane_wheel(1, 0.0, 40.0));
        assert_eq!((p.pane_wheel, p.key_scroll), (None, 120));
    }

    /// HTML 복사본에서 누른, 동결 때 적지 못한 요약 줄의 설명은 컨트롤 목록 끝에 더해 그 눌림을 되풀이한다. 같은 요약 줄은 한 번만 더하고(이미 적은 것이면 그 순번),
    /// 요약 줄이 아니거나 알아볼 것이 없는 설명은 받지 않는다. 받은 설명은 찾는 데 쓰는 칸만 남긴다(복사본 문서가 보낸 값이다).
    #[test]
    fn an_unrecorded_summary_clicked_on_the_copy_is_added_and_replayed() {
        use crate::controls;
        let desc = |path: &str, name: &str| Control { k: Kind::Link, tag: "summary".into(), name: name.into(), path: path.into(), href: "http://evil.test/".into(), x: 10.0, y: 400.0, w: 200.0, h: 20.0, ..Default::default() };
        let rec = Control { k: Kind::Button, tag: "summary".into(), name: "Shown".into(), path: ":root > body:nth-of-type(1) > details:nth-of-type(1) > summary:nth-of-type(1)".into(), ..Default::default() };
        let mut c = Cover::new("c".into(), "http://a/".into(), vec![rec.clone()]);
        let s = controls::summary_from_copy(&desc("#pane > details:nth-of-type(2) > summary:nth-of-type(1)", "Clipped")).expect("a summary");
        assert_eq!((s.k, s.href.as_str(), s.name.as_str(), s.y), (Kind::Button, "", "Clipped", 400.0));
        let i = c.add_control(s.clone()).expect("added");
        assert_eq!(i, 1);
        c.press(i, 1000);
        assert_eq!(c.clicks.len(), 1);
        // 같은 요약 줄을 곧바로 또 눌렀다: 같은 순번이라 한 번으로 본다
        assert_eq!(c.add_control(s), Some(1));
        c.press(1, 1200);
        assert_eq!((c.clicks.len(), c.controls.len()), (1, 2));
        // 이미 적은 요약 줄과 같은 것은 그 순번이다
        assert_eq!(c.add_control(controls::summary_from_copy(&rec).unwrap()), Some(0));
        assert!(controls::summary_from_copy(&Control { tag: "button".into(), ..desc("#a", "x") }).is_none());
        assert!(controls::summary_from_copy(&desc("#a", "  ")).is_none());
        assert!(controls::summary_from_copy(&Control { x: f64::NAN, ..desc("#a", "x") }).is_none());
        assert_eq!(controls::summary_from_copy(&desc("#a", &"y".repeat(200))).unwrap().name.chars().count(), 80);
        // 기록 스크립트는 펼치지 않은 요약 줄을 복사본에서 펼치지 않고, 적지 못한 것은 설명을 보낸다
        let js = copy_rec_script("'http://x.invalid/f/'");
        assert!(js.contains("if (inSum) e.preventDefault();") && js.contains("{ k: 'ctl', d: summaryDesc(own), m: mods(e), ts: at(e), f: fr(own), hit: hit(own) }"), "{js}");
    }

    /// 복사본 위의 우리 단추(`.k` "이 탭 재우지 않기")와 링크(`.l`)의 눌림은 기록 스크립트가 알리지 않는다: 알리면 좌표가 눌림으로 기록돼 되살아난 페이지의 그 자리 컨트롤을 대신 누른다.
    /// HTML 복사본에서는 사이트의 `.l`·`.k`와 겹치지 않게 우리가 넣은 단추의 id로만 가리고, 앞의 빈 곳 눌림이 기다리던 되살림도 거둔다(두 번 되살리지 않는다).
    #[test]
    fn the_copy_recorder_skips_our_pill_and_the_links() {
        let js = copy_rec_script("'http://x.invalid/f/'");
        assert!(js.contains("(isHtml() ? a.id === '__tr_keep' : (a.classList.contains('l') || a.classList.contains('k')))) { clearTimeout(pend); pend = 0; return; }"), "{js}");
    }

    /// HTML 복사본의 빈 곳 눌림은 더블클릭인지 보려고 기다렸다 보낸다. 그 눌림보다 뒤에 일어난 입력(글자 칸 눌림·키)을 이미 받았으면 늦은 알림이고,
    /// 앞서 일어난 입력만 있었으면 늦은 알림이 아니다. 차례는 복사본 문서가 잰 시각(`ts`)으로 가린다: 앞선 입력이 늦게 닿아도 더 새것이 되지 않는다.
    /// 앞서 누른 자리의 모습(글자 상자)을 더해도, 그 상자에 걸친 동결 때 적은 컨트롤을 나중에 누르면 그 컨트롤을 누른 것이다.
    #[test]
    fn a_spot_added_by_an_earlier_click_does_not_win_a_later_hit_over_a_recorded_control() {
        let card = Control { k: Kind::Button, tag: "div".into(), name: "Card".into(), x: 0.0, y: 0.0, w: 300.0, h: 100.0, ..Default::default() };
        let mut c = Cover::new("c".into(), "o".into(), vec![card]);
        let spot = crate::controls::Spot { px: 290.0, py: 50.0, text: true, name: "caption".into(), x: 250.0, y: 40.0, w: 120.0, h: 20.0, ..Default::default() };
        let i = c.add_control(crate::controls::spot_from_copy(&spot).unwrap()).unwrap();
        assert_eq!(i, 1);
        assert_eq!(c.hit(260.0, 50.0), Some(0), "the recorded card under the point");
        assert_eq!(c.hit(350.0, 50.0), None, "a spot is no recorded control");
    }

    #[test]
    fn a_late_empty_spot_click_after_a_newer_input_is_outdated() {
        let mut c = Cover::new("c".into(), "http://a/".into(), Vec::new());
        // 9800.5에 빈 곳을 눌렀다
        assert!(!c.outdated(9_800.5), "nothing came in between");
        c.note_copy_input(9_000.0);
        assert!(!c.outdated(9_800.5), "an older input does not make it late");
        // 9750에 일어난 글자 칸 눌림이 빈 곳 눌림 알림 바로 앞에 닿았다(늦게 닿았을 뿐 더 앞선 것이다)
        c.note_copy_input(9_750.0);
        assert!(!c.outdated(9_800.5), "an older input that arrived late does not make it late");
        // 9800.75에 글자 칸을 눌렀다
        c.note_copy_input(9_800.75);
        assert!(c.outdated(9_800.5), "a click on a field after the empty spot is newer");
        assert!(!c.outdated(0.0), "an input without a time is never late");
        // 앞선 시각이 가장 늦은 시각을 앞으로 당기지 않는다
        c.note_copy_input(9_000.0);
        c.note_copy_input(0.0);
        assert_eq!(c.last_copy_in_ts, 9_800.75);
    }

    /// 복사본이 스스로 처리하는 키와 키가 아닌 것은 되살리지 않고, 페이지가 받아야 하는 키만 되살린다.
    #[test]
    fn only_keys_the_copy_cannot_serve_revive() {
        for k in ["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "PageDown", "PageUp", "Home", "End", " "] {
            assert!(!key_revives(k), "{k:?} is served by the copy");
        }
        for k in ["Shift", "Control", "Alt", "Meta", "CapsLock", "Fn", "Dead", "Process", "Shortcut", "Unidentified", "F5", "F12", "MediaPlayPause", "AudioVolumeUp", ""] {
            assert!(!key_revives(k), "{k:?} is not typing");
        }
        // `Edit`: 붙여넣기·잘라내기·실행 취소 같은 편집 단축키(복사본 기록이 `Shortcut`과 가려 알린다)
        for k in ["a", "A", "ㅎ", "1", "/", "Enter", "Tab", "Escape", "Backspace", "Delete", "Insert", "ContextMenu", "Fantasy", "Edit"] {
            assert!(key_revives(k), "{k:?} is for the page");
        }
        // 복사본 기록이 기다리던 빈 곳 눌림을 거둘지 가리는 목록(`keyRevives`)은 이 판정과 같은 목록이다
        let js = copy_rec_script("'http://x.invalid/f/'");
        assert!(js.contains(r#"const SERVED = ["ArrowUp","#) && js.contains(r#"NOT_A_KEY = ["Shift","#) && js.contains(r#"MEDIA = ["Media","#), "{js}");
    }
}
