//! 다른 앱이 열어 달라고 보낸 주소·문서(기본 브라우저로 온 링크, Finder에서 연 HTML·PDF·이미지 문서)를 탭으로 연다.
//! macOS는 `application:openURLs:`(`mac.rs`)로 알려 준다. 크로미움의 `AppController`가 앱 델리게이트 자리를 차지한 뒤에도 그것이 받은 것을 우리에게 넘긴다(`delegate_relay.rs`).
//! 규칙:
//!
//! - **거르기**: http(s)와 로컬 문서(`file:///…`)만 연다. `tabripple://`(동결 화면·보관함·설정)·`chrome://`·`javascript:` 같은 것은 거절한다(`guard::external_open`).
//!   브라우저가 직접 여는 이동은 요청 검사가 막지 않으므로 이 거르기가 유일한 관문이다. 거절한 일은 이유만 로그에 남기고 주소는 남기지 않는다.
//! - **켜지는 중에 온 주소**: 첫 창이 뜨기 전이든 뒤든 모두 세션 복원이 끝날 때(`ready`)까지 쥐고 있다가 연다. 첫 창의 주소로 쓰지 않는다: 저장된 탭과 같은 주소로 첫 창이
//!   시작되면 복원이 겹쳐 연 것으로 보고 나머지 탭을 되살리지 못했다. 복원은 이제 탭마다 이미 열린 것만 빼고 되살리므로(`tabripple_core::session`), 어느 때에 와도 안전하다.
//!   되살릴 세션이 없어 열린 탭이 빈 시작 탭 하나뿐이면 첫 주소는 새 탭을 더하지 않고 그 탭에 불러온다.
//! - **실행 중에 온 주소**: 가장 최근에 쓴 일반 사용자 창(에이전트 작업공간 창·시크릿 창이 아닌 창 가운데 마지막으로 주 창이 된 창, `window_order`)에 새 탭을 앞에 열어 주소를 불러온다.
//!   다른 앱을 쓰는 중이면 이 앱에서 마지막으로 주 창이었던 창이다. 켜진 뒤 주 창이 된 적이 없는 창끼리는 탭 사용 순서의 맨 앞 사용자 탭이 있는 창이 앞이다.
//!   작업공간 창은 그 안에 사용자 탭이 섞여 있어도 건너뛴다. 탭은 지금 든 창으로 묶고 작업공간 창인지는 창 자체에 적힌 상태로 정한다(`pick_front`, `hidden_ws`).
//!   사이트가 연 팝업 창(`handler::is_popup_window`)도 받지 않는다: 크로미움은 탭 줄이 없는 창에서 "새 탭"을 실행하면 그 프로필의 마지막으로 활성이던
//!   탭 창에 탭을 만드는데(`browser_commands.cc`의 `NewTab`, `ScopedTabbedBrowserDisplayer`), 그 창이 에이전트 작업공간 창일 수 있다.
//!   화면에 있는 사용자 창이 최소화된 창보다 앞이다: 최소화된 창은 화면에 있는 사용자 창이 없을 때만 고르고(그 가운데 가장 최근에 쓴 것), 그 창을 펼친 뒤 연다.
//!   새 탭이 든 창을 연 뒤에 다시 본다(`landing`): 사용자 창이 아니면(팝업을 가려내지 못해 탭이 다른 창으로 갔다) 그 탭을 닫고 그 창을 빼고 다음 창에 다시 연다.
//!   주소가 여럿이면 하나마다 탭 하나다. 일반 창이 없으면 새 창으로 연다.
//! - 새 탭은 에이전트가 쓰는 길(`TabHost::new_tab_beside`)로 만든다: 그 창의 탭에서 크롬의 "새 탭" 명령을 실행하면서 만들어진 브라우저를 그 요청에 묶고 대상 id를 돌려받아
//!   그 탭에만 `load_url`로 주소를 불러온다. 목록 차이로 새 브라우저를 짐작하지 않으므로 동시에 만들어진 시크릿 탭·팝업·에이전트 탭에 주소가 실리지 않는다.
//!   링크·에이전트가 새 탭을 만드는 중에는 기다린다(`Handler::tab_creation_idle`).
//! - **주소는 버려지지 않는다.** 기다림에는 모두 끝이 있고(답이 사라진 새 탭 요청은 `CREATE_PATIENCE` 뒤 다시 열고, 다른 요청이 끝나지 않으면 `IDLE_PATIENCE` 뒤 그냥 요청한다),
//!   고른 창이 새 탭을 만들지 못하면(`STRIKES`번 잇달아) 그 창은 빼고 사용 순서의 다음 창으로 넘어가며, 모두 막혔거나 너무 여러 번 실패했으면 새 창으로 연다.
//!   앞의 탭을 고르는 데 쓰는 브라우저 ↔ 대상 id 짝은 브라우저가 만들어질 때 한 번 알아낸다(`handler.rs`). 탭 버리기(`core/src/discard.rs`)는 탭의 브라우저를 없애고 새로 만들므로
//!   짝이 낡아지는 일은 없지만, 새 브라우저의 id를 알아내기 전에는 그 탭을 고르지 못한다(그동안은 사용 순서의 다음 탭으로 연다).

use crate::guard::{self, Verdict};
use crate::handler::Handler;
use cef::*;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 새 창을 요청한 뒤 그 창이 보이기를 기다려 주는 시간.
const WINDOW_PATIENCE: Duration = Duration::from_secs(10);
/// 새 탭을 못 만들고 다시 시도하는 횟수 한도(넘기면 새 창으로 연다. 주소를 버리지 않는다).
const MAX_FAILURES: u32 = 30;
/// 같은 브라우저(탭)에서 이만큼 잇달아 새 탭을 만들지 못하면 그 탭은 이번에는 고르지 않고 사용 순서의 다음 탭(다른 창)으로 넘어간다.
/// 200ms 간격으로 1초쯤이다: 탭이 막 다시 만들어지는 순간의 일시적인 실패(대상 id를 아직 모름)는 넘기지 않는다.
const STRIKES: u32 = 5;
/// 아직 대상 id를 모르는 브라우저 때문에 창을 못 고를 때 기다리는 횟수(100ms마다).
const MAX_UNIDENTIFIED_TRIES: u32 = 30;
/// 새 탭을 못 만든 브라우저를 고르지 않는 시간(그 뒤에는 다시 시도해 본다).
const STRIKE_MEMORY: Duration = Duration::from_secs(120);
/// 새 탭 요청의 답을 기다려 주는 시간. 앱의 새 탭 요청은 8초 안에 답하거나 스스로 실패로 끝나므로(`handler.rs`), 이보다 길면 답이 사라진 것이다.
const CREATE_PATIENCE: Duration = Duration::from_secs(12);
/// 다른 새 탭 요청(에이전트 등)이 끝나기를 기다려 주는 시간. 8초가 넘은 요청은 새 요청이 들어올 때 앱이 치우므로(`Handler::begin_new_tab`), 그 뒤에는 그냥 요청한다.
const IDLE_PATIENCE: Duration = Duration::from_secs(10);
/// 새 탭이 어느 창에 들었는지 알아낼 때까지 다시 보는 횟수(100ms마다). 넘기면 확인하지 못한 채 주소를 불러온다(주소를 버리지 않는다).
const LANDING_TRIES: u32 = 30;
/// 새 탭이 든 창을 확인하는 동안 다음 주소를 미루는 시간의 한도. 확인 작업이 사라져도 이 뒤에는 다음 주소로 간다.
const LANDING_PATIENCE: Duration = Duration::from_secs(5);

struct State {
    /// 지난 세션 복원이 끝났다(또는 하지 않는다).
    ready: bool,
    /// 첫 창을 만들기 시작했다(`initial_url`).
    first_window: bool,
    /// 켜지는 중이라 아직 열지 못하고 쥔 주소.
    held: Vec<String>,
    /// 지금 열 주소.
    queue: VecDeque<String>,
    window_requested: Option<Instant>,
    failures: u32,
    unidentified_tries: u32,
    /// 새 탭을 만들었고 그 탭의 대상 id가 오기를 기다리는 중(그동안 다음 주소를 열지 않는다).
    creating: bool,
    /// 그 요청을 한 때. 답이 `CREATE_PATIENCE` 안에 오지 않으면 사라진 것으로 보고 그 주소를 다시 연다(`pump`).
    creating_since: Option<Instant>,
    /// 답을 기다리는 주소, 그 탭을 만들려고 고른 브라우저 번호, 요청 번호.
    pending: Option<(String, i32, u64)>,
    /// 마지막으로 보낸 새 탭 요청의 번호.
    serial: u64,
    /// 다른 새 탭 요청이 끝나기를 기다리기 시작한 때(`IDLE_PATIENCE`).
    busy_since: Option<Instant>,
    /// 새 탭을 만들지 못한 브라우저(번호, 잇달아 실패한 횟수, 마지막 실패 시각). 성공하면 비운다.
    strikes: Vec<(i32, u32, Instant)>,
    /// 켜지는 중에 온 주소를 처음 여는 차례다: 열린 탭이 빈 탭 하나뿐이면 새 탭을 더하지 않고 그 탭에 불러온다(`pump`).
    reuse_blank: bool,
    /// 만든 새 탭이 사용자 창에 들었는지 확인하기 시작한 때(`LoadUrl`). 확인하는 동안에는 다음 주소를 열지 않는다: 다시 열 주소가 다음 주소보다 늦게 열리지 않게.
    landing_since: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State::new());

impl State {
    const fn new() -> State {
        State {
            ready: false,
            first_window: false,
            held: Vec::new(),
            queue: VecDeque::new(),
            window_requested: None,
            failures: 0,
            unidentified_tries: 0,
            creating: false,
            creating_since: None,
            pending: None,
            serial: 0,
            busy_since: None,
            strikes: Vec::new(),
            reuse_blank: false,
            landing_since: None,
        }
    }

    /// 이 브라우저가 새 탭을 못 만든 것으로 센다.
    fn strike(&mut self, browser: i32) {
        match self.strikes.iter_mut().find(|(b, _, _)| *b == browser) {
            // 오래전 실패는 세지 않는다: 지금 막혀 있는지만 본다
            Some((_, n, at)) => {
                *n = if at.elapsed() < STRIKE_MEMORY { *n + 1 } else { 1 };
                *at = Instant::now();
            }
            None => self.strikes.push((browser, 1, Instant::now())),
        }
    }

    /// 이 브라우저는 새 탭을 제 창에 만들지 못한다(새 탭이 다른 창에 들었다): 잇단 실패를 기다리지 않고 바로 고르지 않는다(`STRIKE_MEMORY` 동안).
    fn rule_out(&mut self, browser: i32) {
        self.strikes.retain(|(b, _, _)| *b != browser);
        self.strikes.push((browser, STRIKES, Instant::now()));
    }

    /// 새 탭이 든 창을 확인하는 중인가(`LANDING_PATIENCE`를 넘긴 확인은 사라진 것으로 본다).
    fn landing(&self) -> bool {
        self.landing_since.is_some_and(|t| t.elapsed() < LANDING_PATIENCE)
    }

    /// 새 탭을 못 만들어 이번에는 고르지 않을 브라우저들.
    fn struck_out(&self) -> Vec<i32> {
        self.strikes.iter().filter(|(_, n, at)| *n >= STRIKES && at.elapsed() < STRIKE_MEMORY).map(|(b, _, _)| *b).collect()
    }

    /// 새 탭 요청을 보냈다: 답을 기다리는 중으로 두고 그 주소와 브라우저를 적어 둔다.
    fn begin_creating(&mut self, url: String, browser: i32) -> u64 {
        self.serial += 1;
        self.creating = true;
        self.creating_since = Some(Instant::now());
        self.pending = Some((url, browser, self.serial));
        self.serial
    }

    /// 새 탭 요청이 끝났다(답이 왔거나 사라진 것으로 보았다). 기다리던 (주소, 브라우저, 요청 번호).
    fn end_creating(&mut self) -> Option<(String, i32, u64)> {
        self.creating = false;
        self.creating_since = None;
        self.pending.take()
    }

    /// 답을 오래 기다렸는가.
    fn create_timed_out(&self) -> bool {
        self.creating && self.creating_since.is_some_and(|t| t.elapsed() >= CREATE_PATIENCE)
    }
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// 새 창을 만들 때 쓰는 클라이언트(UI 스레드).
    static CLIENT: RefCell<Option<Client>> = const { RefCell::new(None) };
}

/// 새 창에 쓸 클라이언트를 알린다(`on_context_initialized`, UI 스레드).
pub fn set_client(client: Client) {
    CLIENT.with(|c| *c.borrow_mut() = Some(client));
}

/// 새 창에 쓸 클라이언트(UI 스레드). 창이 하나도 없을 때 새 창을 만드는 곳이 쓴다(`windows.rs`).
pub fn client() -> Option<Client> {
    CLIENT.with(|c| c.borrow().clone())
}

/// 가장 앞의 일반 사용자 창(에이전트 작업공간·시크릿 창이 아닌 창)의 브라우저. 일반 창이 없으면 None.
/// 아직 대상 id를 모르는 브라우저만 있어 어느 창인지 가리지 못할 때는 그중 마지막 것을 돌려준다(창이 있는데 새 창을 또 만들지 않으려는 것이다).
pub fn front_user_browser() -> Option<Browser> {
    let browsers = Handler::instance()?.lock().ok()?.browsers();
    match frontmost_normal(&browsers, &[]) {
        Target::Found(b, _) => Some(b),
        Target::Unknown => browsers.last().cloned(),
        Target::NoWindow => None,
    }
}

/// 받은 주소 중 열어도 되는 것(순서와 중복 그대로: 주소 하나마다 탭 하나).
pub fn accepted(urls: &[String]) -> Vec<String> {
    urls.iter()
        .filter_map(|u| match guard::external_open(u) {
            Verdict::Allow => Some(u.trim().to_string()),
            Verdict::Deny(why) => {
                tabripple_core::trace::log(format!("open url: refused an address from another app ({why})"));
                None
            }
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Routed {
    /// 켜지는 중이라 쥐어 둔다.
    Held,
    /// 곧 연다.
    Queued,
}

fn route(st: &mut State, urls: Vec<String>) -> Routed {
    if st.ready {
        st.queue.extend(urls);
        Routed::Queued
    } else {
        st.held.extend(urls);
        Routed::Held
    }
}

/// 복원이 끝났다: 쥐고 있던 주소를 열 차례로 넘긴다. 열 주소가 있으면 true.
fn make_ready(st: &mut State) -> bool {
    st.ready = true;
    let held = std::mem::take(&mut st.held);
    st.reuse_blank = !held.is_empty();
    st.queue.extend(held);
    !st.queue.is_empty()
}

/// 창을 고를 때 보는 탭 하나: 그 탭의 브라우저 번호, 지금 든 창(브라우저에서 바로 읽은 창, 창이 없으면 0), 시크릿 탭인가, 에이전트 탭인가.
#[derive(Clone, Copy, Debug)]
struct TabView {
    browser: i32,
    window: usize,
    private: bool,
    agent: bool,
}

/// 창의 지금 모습. 창 자체에 적힌 작업공간 상태로 정한다(`hidden_ws`, 독 클릭의 `windows::user_window_order`와 같은 기준).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowKind {
    /// 화면에 있는 사용자 창(사용자 창으로 정해졌거나 정할 일이 없었던 창). 바깥에서 온 주소를 받는다.
    User,
    /// 최소화됐거나 화면에 나와 있지 않은 사용자 창. 화면에 있는 사용자 창이 하나도 없을 때만 받는다(그때는 그 창을 펼친다).
    Background,
    /// 사이트가 `window.open`으로 연 팝업 창(`handler::is_popup_window`). 받지 않는다: 탭 줄이 없는 창의 "새 탭"은 크로미움이
    /// 그 프로필의 마지막으로 활성이던 탭 창에 만들고(`browser_commands.cc`의 `NewTab`), 그 창이 에이전트 작업공간 창일 수 있다.
    Popup,
    /// 작업공간이 지금 가진 창(숨김·보임·직접 조작·그 팝업). 그 안에 사용자 탭이 섞여 있어도 받지 않는다.
    Workspace,
    /// 첫 표시를 미루는 중이라 작업공간 창인지 아직 모르는 창(투명하고 키 창이 되지 않는다). 받지 않고, 정해지기를 기다린다.
    Undecided,
}

/// `pick_front`의 답: 고른 탭(대상 id)과 탭 사용 순서에서 그보다 앞서 있었지만 건너뛴 탭들의 이유 / 일반 창이 없다 / 아직 알 수 없다.
#[derive(Debug, PartialEq, Eq)]
enum Pick<'a> {
    Found(&'a str, Vec<&'static str>),
    NoWindow,
    Unknown,
}

/// 바깥에서 온 주소를 옆에 열 탭을 고른다. 창을 쓴 순서(`recent`, 마지막으로 주 창이 된 창이 맨 앞, `window_order`)로 앞선 창의 탭을 먼저 보고,
/// 같은 창 안이나 주 창이 된 적이 없는 창끼리는 탭 사용 순서(`mru`, 맨 앞이 가장 최근)로 본다(`window_order::by_window`).
/// 탭 사용 순서만으로 고르면 창 두 개가 모두 보일 때 다른 창을 써도 순서가 바뀌지 않아 늘 같은 창에 열렸다.
/// 고를 수 있는 탭은 사용자 창에 든 사용자 탭이다:
/// 시크릿(`closed_to_links`)·에이전트 탭, 창이 없는 탭, 작업공간 창·팝업 창과 아직 정해지지 않은 창의 탭, 새 탭을 못 만든 브라우저(`excluded`)와 같은 창의 탭은 아니다.
/// 화면에 있는 사용자 창을 먼저 보고, 그런 창이 없을 때만 최소화됐거나 화면에 없는 사용자 창(`WindowKind::Background`)을 같은 차례로 본다:
/// 마지막으로 쓴 창을 최소화하고 다른 창을 보고 있으면 보고 있는 창에 연다.
///
/// 창은 탭이 지금 든 창(`TabView::window`)이고, 그 창이 작업공간 창인지는 창 자체로 정한다(`kind`). 컨트롤러가 탭마다 기억하는 창 번호로 정하지 않는다:
/// 그 번호는 CDP로 돌아가며 다시 물어 맞추므로(`pins.rs`의 `refresh_windows`) 사용자가 탭을 다른 창으로 끌어 옮긴 직후에는 옛 창을 가리킨다.
/// 그 번호로 정하면 아직 열린 작업공간에서 사용자 창으로 끌어 온 탭은 건너뛰어(그 탭뿐이면 새 창을 하나 더 열었다), 작업공간 창으로 끌어 넣은 사용자 탭 옆에는 주소를 열었다.
///
/// 아무 탭도 고르지 못했을 때, 대상 id를 아직 모르는 브라우저가 있거나(`unidentified`) 아직 정해지지 않은 창에 사용자 탭이 있으면 `Unknown`(조금 뒤 다시 본다), 아니면 `NoWindow`.
fn pick_front<'a>(mru: &'a [String], recent: &[usize], tabs: &HashMap<String, TabView>, unidentified: bool, excluded: &[i32], kind: impl Fn(usize) -> WindowKind) -> Pick<'a> {
    // 새 탭을 못 만든 브라우저가 든 창은 통째로 뺀다(창이 새 탭을 받지 못하는 것이므로)
    let struck_windows: Vec<usize> = tabs.values().filter(|t| excluded.contains(&t.browser) && t.window != 0).map(|t| t.window).collect();
    // 고르지 않는 이유. 고를 수 있으면 None. `background`: 최소화됐거나 화면에 없는 사용자 창도 받는가
    let reason = |id: &str, background: bool| -> Option<&'static str> {
        let Some(t) = tabs.get(id) else { return Some("no browser for the tab") };
        if excluded.contains(&t.browser) || struck_windows.contains(&t.window) {
            Some("a new tab could not be made in its window")
        } else if t.private {
            Some("incognito")
        } else if t.agent {
            Some("agent tab")
        } else if t.window == 0 {
            Some("unknown window")
        } else {
            match kind(t.window) {
                WindowKind::User => None,
                WindowKind::Background if background => None,
                WindowKind::Background => Some("minimized or off-screen window"),
                WindowKind::Popup => Some("popup window"),
                WindowKind::Workspace => Some("agent workspace window"),
                WindowKind::Undecided => Some("window not yet classified"),
            }
        }
    };
    let order = crate::window_order::by_window(mru, |id| tabs.get(id).map_or(0, |t| t.window), recent);
    // 화면에 있는 사용자 창부터. 없으면 최소화됐거나 화면에 없는 사용자 창 가운데 가장 최근에 쓴 것
    let found = [false, true].into_iter().find_map(|background| order.iter().position(|id| reason(id, background).is_none()).map(|i| (i, background)));
    match found {
        Some((i, background)) => Pick::Found(order[i].as_str(), order[..i].iter().filter_map(|m| reason(m.as_str(), background)).collect()),
        None if unidentified => Pick::Unknown,
        None if tabs.values().any(|t| !t.private && !t.agent && t.window != 0 && kind(t.window) == WindowKind::Undecided) => Pick::Unknown,
        None => Pick::NoWindow,
    }
}

/// 브라우저가 지금 든 창과 그 창의 모습(UI 스레드). 맥에서는 창(NSWindow)을 브라우저에서 바로 읽고 창에 적힌 작업공간 상태로 정한다.
#[cfg(target_os = "macos")]
fn live_window(browser: &Browser) -> usize {
    crate::handler::window_of(browser) as usize
}

/// 팝업인지는 그 창의 탭들로 정한다(`handler::is_popup_window`, 핸들러를 잠그므로 핸들러 잠금을 쥔 채 부르지 않는다). 핸들러를 지금 잠글 수 없어 모르면
/// 사용자 창으로 본다: 그 창을 골라 새 탭이 다른 창으로 가더라도 연 뒤의 확인(`landing`)이 잡는다.
#[cfg(target_os = "macos")]
fn window_kind(w: usize) -> WindowKind {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool};
    let ptr = w as *mut AnyObject;
    if crate::hidden_ws::is_hidden(ptr) || crate::hidden_ws::is_shown(ptr) {
        return WindowKind::Workspace;
    }
    if crate::hidden_ws::is_pending(ptr) {
        return WindowKind::Undecided;
    }
    if crate::handler::is_popup_window(ptr.cast()) == Some(true) {
        return WindowKind::Popup;
    }
    // SAFETY: 열린 브라우저의 창(NSWindow)과 앱에 보내는 표준 조회, 메인 스레드(UI 스레드)
    let on_screen = unsafe {
        let (visible, mini): (Bool, Bool) = (msg_send![ptr, isVisible], msg_send![ptr, isMiniaturized]);
        // 앱을 가리면(⌘H) 모든 창이 보이지 않게 된다: 그때는 최소화된 창만 뒤로 보낸다
        let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
        let app_hidden: Bool = msg_send![app, isHidden];
        !mini.as_bool() && (visible.as_bool() || app_hidden.as_bool())
    };
    if on_screen { WindowKind::User } else { WindowKind::Background }
}

/// 바깥 주소를 열려고 고른 창을 앞으로 가져온다(UI 스레드): 최소화돼 있으면 펼치고(화면에 있는 사용자 창이 없을 때만 그런 창을 고른다, `pick_front`),
/// 앱의 다른 창(시크릿 창, 팝업, 따로 뜬 개발자 도구 등)보다 앞에 올려 키 창으로 만든다. 크롬도 링크를 연 창을 앞에 보인다(`Navigate`의 `SHOW_WINDOW`).
/// 올리지 않으면 링크가 맨 앞의 시크릿 창 뒤에 열려 사용자가 보지 못한다.
#[cfg(target_os = "macos")]
fn raise_window_of(browser: &Browser) {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool};
    let w = crate::handler::window_of(browser);
    if w.is_null() {
        return;
    }
    // SAFETY: 열린 브라우저의 창(NSWindow)에 보내는 표준 메시지, 메인 스레드
    unsafe {
        let mini: Bool = msg_send![w, isMiniaturized];
        if mini.as_bool() {
            tabripple_core::trace::log("open url: every user window is minimized; restoring the one used last");
            let _: () = msg_send![w, deminiaturize: std::ptr::null_mut::<AnyObject>()];
        }
        let _: () = msg_send![w, makeKeyAndOrderFront: std::ptr::null_mut::<AnyObject>()];
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_window_of(_: &Browser) {}

/// 새 탭이 든 창을 보고 정한 것(`landing_in`).
#[derive(Debug, PartialEq, Eq)]
enum Landing {
    /// 사용자 창이다: 주소를 불러온다.
    Right,
    /// 아직 어느 창인지 모른다(창에 아직 붙지 않았다, 창이 작업공간 창인지 정하는 중이다): 조금 뒤 다시 본다.
    Wait,
    /// 사용자 창이 아니다(그 이유): 탭을 닫고 다른 창에 다시 연다.
    Wrong(&'static str),
}

/// 새 탭이 든 창의 모습(`None`: 창이 없다)으로 정한다. 사용자 창이면 최소화돼 있어도 받는다(크로미움이 그 창을 보이게 한다).
fn landing_in(kind: Option<WindowKind>) -> Landing {
    match kind {
        None | Some(WindowKind::Undecided) => Landing::Wait,
        Some(WindowKind::User | WindowKind::Background) => Landing::Right,
        Some(WindowKind::Workspace) => Landing::Wrong("an agent workspace window"),
        Some(WindowKind::Popup) => Landing::Wrong("a popup window"),
    }
}

/// 새 탭 `tab`이 든 창을 보고 정한다(UI 스레드).
#[cfg(target_os = "macos")]
fn landing(tab: &Browser) -> Landing {
    let w = live_window(tab);
    landing_in((w != 0).then(|| window_kind(w)))
}

/// 맥 밖에는 창에 적힌 작업공간 상태가 없다: 확인하지 않는다.
#[cfg(not(target_os = "macos"))]
fn landing(_: &Browser) -> Landing {
    Landing::Right
}

/// 맥 밖에는 창에 적힌 작업공간 상태가 없다: 전처럼 컨트롤러가 기억하는 창 번호와 에이전트가 아는 작업공간 창 번호로 정한다.
#[cfg(not(target_os = "macos"))]
fn live_window(browser: &Browser) -> usize {
    let Some(t) = crate::footprint::target_of(browser.identifier()) else { return 0 };
    crate::engine::controller().and_then(|c| c.list_tabs().into_iter().find(|x| x.id == t)).map_or(0, |x| x.window_id as usize)
}

#[cfg(not(target_os = "macos"))]
fn window_kind(w: usize) -> WindowKind {
    if crate::engine::agent_workspace_windows().contains(&(w as i64)) { WindowKind::Workspace } else { WindowKind::User }
}

/// Handoff로 받는 활동의 종류: 웹 페이지 보기(`NSUserActivityTypeBrowsingWeb`, 그 상수의 값)만 받는다.
pub fn handoff_accepts(activity_type: &str) -> bool {
    activity_type == "NSUserActivityTypeBrowsingWeb"
}

/// Handoff로 온 활동에서 열 주소. 웹 페이지 보기이고 주소가 있을 때만(어떤 주소를 열지는 `on_open`이 다른 앱이 보낸 주소와 똑같이 거른다).
pub fn handoff_url(activity_type: &str, webpage_url: Option<&str>) -> Option<String> {
    handoff_accepts(activity_type).then(|| webpage_url.map(str::to_string)).flatten().filter(|u| !u.trim().is_empty())
}

/// `application:openURLs:`가 부른다(UI 스레드).
pub fn on_open(urls: Vec<String>) {
    let urls = accepted(&urls);
    if urls.is_empty() {
        return;
    }
    tabripple_core::trace::log(format!("open url: {} address(es) from another app", urls.len()));
    if crate::testenv::log_verbose() {
        tabripple_core::trace::log(format!("open url (verbose): {urls:?}"));
    }
    let routed = route(&mut state(), urls);
    if routed == Routed::Queued {
        post_task(ThreadId::UI, Some(&mut PumpOpen::new(())));
    }
}

/// 첫 창을 만들기 직전(UI 스레드)에 부른다. 켜지는 중에 온 주소는 첫 창의 주소로 쓰지 않는다: 첫 탭이 저장된 탭과 같은 주소면 세션 복원이
/// 겹쳐 연 것으로 보아 나머지 탭을 되살리지 못했다. 그 주소는 복원이 끝난 뒤(`ready`)에 연다.
pub fn first_window_starting() {
    state().first_window = true;
}

/// 지난 세션 복원이 끝났다(어느 스레드에서든 부른다). 쥐고 있던 주소를 연다.
pub fn ready() {
    let pending = make_ready(&mut state());
    if pending {
        post_task(ThreadId::UI, Some(&mut PumpOpen::new(())));
    }
}

/// 바깥 주소를 받지 않는 사적 탭인가: 컨트롤러가 사적으로 다루는 탭(`private`: 기본 프로필이 아닌 문맥이거나 아직 모른다) 가운데 시크릿 탭이다.
/// 사용자의 다른 크롬 프로필(`other_profile`: 기본 프로필이 아닌 디스크 프로필)의 탭은 컨트롤러가 동결·세션 저장에서 빼려고 사적으로 다룰 뿐이다:
/// 크롬은 다른 앱이 보낸 링크를 마지막으로 쓴 프로필의 창에 열므로 그 창도 받는다.
fn closed_to_links(private: bool, other_profile: bool) -> bool {
    private && !other_profile
}

/// 가장 앞의 일반 창에 있는 브라우저(탭)의 대상: 찾았다 / 일반 창이 없다 / 아직 알 수 없다(대상 id를 모르는 브라우저가 있다).
enum Target {
    /// 찾은 브라우저와, 탭 사용 순서에서 그보다 앞서 있었지만 건너뛴 탭들의 이유.
    Found(Browser, Vec<&'static str>),
    NoWindow,
    Unknown,
}

/// `excluded`: 새 탭을 만들지 못해 이번에는 고르지 않을 브라우저 번호들(`State::struck_out`). 그 창의 다른 탭도 같은 이유로 못 만드는 것이 보통이므로,
/// 사용 순서에서 다음으로 가까운 탭(다른 창)으로 넘어간다. 모두 빠지면 일반 창이 없는 것과 같이 다룬다(새 창으로 연다).
fn frontmost_normal(browsers: &[Browser], excluded: &[i32]) -> Target {
    let Some(ctl) = crate::engine::controller() else {
        return browsers.last().cloned().map_or(Target::NoWindow, |b| Target::Found(b, Vec::new()));
    };
    // 탭마다 지금 든 창(브라우저에서 바로 읽는다). 작업공간 창인지는 그 창 자체로 정한다(`pick_front`)
    let mut unidentified = false;
    let mut tabs: HashMap<String, TabView> = HashMap::new();
    for b in browsers {
        match crate::footprint::target_of(b.identifier()) {
            Some(t) => {
                let private = closed_to_links(ctl.is_private_tab(&t), crate::profiles::profile_of_browser(b).is_some());
                let view = TabView { browser: b.identifier(), window: live_window(b), private, agent: crate::engine::is_agent_tab(&t) };
                tabs.insert(t, view);
            }
            None => unidentified = true,
        }
    }
    // 창마다 한 번만 본다(팝업인지 보려면 그 창의 탭을 모두 훑는다)
    let mut kinds: HashMap<usize, WindowKind> = HashMap::new();
    for t in tabs.values().filter(|t| t.window != 0) {
        kinds.entry(t.window).or_insert_with(|| window_kind(t.window));
    }
    let kind = |w: usize| kinds.get(&w).copied().unwrap_or_else(|| window_kind(w));
    let mru = ctl.mru();
    match pick_front(&mru, &crate::window_order::recent(), &tabs, unidentified, excluded, kind) {
        // 창을 쓴 순서·탭 사용 순서에서 앞선 탭을 건너뛴 이유는 어느 창에 열릴지가 달라지므로 원인을 가릴 때 로그에 남긴다(`pump`)
        Pick::Found(id, skipped) => match browsers.iter().find(|b| b.identifier() == tabs[id].browser) {
            Some(b) => Target::Found(b.clone(), skipped),
            None => Target::Unknown,
        },
        Pick::Unknown => Target::Unknown,
        Pick::NoWindow => Target::NoWindow,
    }
}

/// 일반 창을 가리지 못했을 때 로그에 남기는 상황(브라우저 수, 대상 id를 아는 브라우저 수, 탭 사용 순서의 길이, 그중 브라우저와 짝이 있는 탭 수). 주소는 담지 않는다.
fn describe(browsers: &[Browser]) -> String {
    let Some(ctl) = crate::engine::controller() else { return format!("{} browser(s), no controller", browsers.len()) };
    let known: Vec<String> = browsers.iter().filter_map(|b| crate::footprint::target_of(b.identifier())).collect();
    let mru = ctl.mru();
    let matched = mru.iter().filter(|id| known.contains(id)).count();
    format!("{} browser(s), {} with a target id, tab order has {}, {} of them match a browser", browsers.len(), known.len(), mru.len(), matched)
}

/// 한 단계: 다음 주소 하나를 연다. 더 할 일이 남았으면 다시 부를 때까지의 ms.
fn pump() -> Option<i64> {
    let excluded = {
        let mut st = state();
        // 새 탭 요청의 답이 오지 않고 사라졌다: 영영 기다리면 이 뒤의 모든 주소가 멈춘다. 그 주소를 다시 열 차례로 돌리고 그 탭은 못 만든 것으로 센다
        if st.create_timed_out() {
            if let Some((url, browser, _)) = st.end_creating() {
                tabripple_core::trace::log("open url: the new-tab request was never answered, trying again");
                st.strike(browser);
                st.queue.push_front(url);
                st.failures += 1;
            }
        }
        // 새 탭 요청의 답을 기다리는 중이거나, 만든 새 탭이 사용자 창에 들었는지 확인하는 중이다(아니면 그 주소를 맨 앞에 되돌려 다시 연다)
        if st.creating || st.landing() {
            return Some(50);
        }
        if st.queue.is_empty() {
            return None;
        }
        if !st.first_window {
            return Some(100);
        }
        st.struck_out()
    };
    let handler = Handler::instance()?;
    let (browsers, idle) = {
        let h = handler.lock().expect("Failed to lock inner");
        (h.browsers(), h.tab_creation_idle())
    };
    match frontmost_normal(&browsers, &excluded) {
        Target::Unknown => {
            let mut st = state();
            st.unidentified_tries += 1;
            if st.unidentified_tries <= MAX_UNIDENTIFIED_TRIES {
                return Some(100);
            }
            // 오래 기다려도 모르면 새 창으로 연다
            drop(st);
            tabripple_core::trace::log(format!("open url: could not tell which window is in front ({})", describe(&browsers)));
            open_in_new_window()
        }
        Target::NoWindow => {
            tabripple_core::trace::log(format!("open url: no normal window found ({})", describe(&browsers)));
            open_in_new_window()
        }
        Target::Found(target, skipped) => {
            {
                let mut st = state();
                st.window_requested = None;
                st.unidentified_tries = 0;
            }
            if !skipped.is_empty() {
                tabripple_core::trace::log(format!("open url: skipped {} more recent tab(s) ({})", skipped.len(), skipped.join(", ")));
            }
            // 여러 번 시도해도 새 탭이 만들어지지 않으면 주소를 버리지 않고 새 창으로 연다
            if state().failures > MAX_FAILURES {
                state().failures = 0;
                tabripple_core::trace::log("open url: too many failed attempts at making a new tab, opening a new window");
                return open_in_new_window();
            }
            if !idle {
                // 다른 새 탭 요청(에이전트 등)이 끝나기를 기다린다. 답이 사라져 영영 안 끝나는 요청이 우리를 막지 못하게, 오래 기다렸으면 그냥 요청한다
                // (요청을 받는 쪽이 8초 넘은 요청을 치운다, `Handler::begin_new_tab`)
                let mut st = state();
                let since = *st.busy_since.get_or_insert_with(Instant::now);
                if since.elapsed() < IDLE_PATIENCE {
                    return Some(50);
                }
                if st.busy_since.is_some() {
                    tabripple_core::trace::log("open url: another new-tab request is still pending after a long wait, going ahead");
                }
            }
            state().busy_since = None;
            // 고른 창을 앞으로 가져온다(최소화된 창을 골랐으면 펼친다)
            raise_window_of(&target);
            let reuse = std::mem::take(&mut state().reuse_blank);
            if reuse && browsers.len() == 1 {
                // 켜지는 중에 받은 첫 주소이고 열린 탭이 빈 탭 하나뿐이면(되살릴 세션이 없었다) 새 탭을 더하지 않고 그 탭에 불러온다
                let blank = crate::footprint::target_of(target.identifier()).filter(|tid| {
                    crate::engine::controller().is_some_and(|ctl| ctl.list_tabs().iter().any(|t| &t.id == tid && tabripple_core::session::is_pristine(&t.url)))
                });
                if let Some(tid) = blank {
                    let url = state().queue.pop_front()?;
                    tabripple_core::trace::log("open url: opened in the blank start tab");
                    post_task(ThreadId::UI, Some(&mut LoadUrl::new(tid, url, 0, 0)));
                    return (!state().queue.is_empty()).then_some(50);
                }
            }
            let url = state().queue.pop_front()?;
            if crate::testenv::log_verbose() {
                tabripple_core::trace::log(format!("open url (verbose): opening {url} beside browser {}", target.identifier()));
            }
            match open_tab_beside(&target, &url) {
                // 요청을 보냈다. 만들어졌는지는 답(`created`)이 알려 준다
                Ok(()) => tabripple_core::trace::log("open url: asked for a new tab"),
                Err(why) => {
                    tabripple_core::trace::log(format!("open url: new tab failed: {why}"));
                    let mut st = state();
                    st.strike(target.identifier());
                    st.queue.push_front(url);
                    st.failures += 1;
                    return Some(200);
                }
            }
            // 요청의 답을 기다리는 동안에도 가끔 살핀다: 답이 사라졌으면 그 주소를 다시 연다(맨 위)
            let more = {
                let st = state();
                !st.queue.is_empty() || st.creating
            };
            more.then_some(if state().creating { 250 } else { 50 })
        }
    }
}

/// 일반 창이 없을 때: 새 창을 한 번 요청하고 그 창이 나타나기를 기다린다. 창이 뜨면 다음 단계가 그 창에 나머지를 탭으로 연다.
fn open_in_new_window() -> Option<i64> {
    let url = {
        let mut st = state();
        if st.window_requested.is_some_and(|t| t.elapsed() < WINDOW_PATIENCE) {
            return Some(200);
        }
        let url = st.queue.pop_front()?;
        st.window_requested = Some(Instant::now());
        url
    };
    let Some(mut client) = CLIENT.with(|c| c.borrow().clone()) else {
        tabripple_core::trace::log("open url: no client to open a window with");
        return None;
    };
    tabripple_core::trace::log("open url: no normal window, opening a new one");
    let window_info = WindowInfo { runtime_style: RuntimeStyle::CHROME, ..Default::default() };
    browser_host_create_browser(Some(&window_info), Some(&mut client), Some(&CefString::from(url.as_str())), Some(&BrowserSettings::default()), None, None);
    Some(200)
}

/// `target`의 창에 새 탭을 열고 그 탭에 주소를 불러온다. 새 탭은 에이전트가 쓰는 길(`TabHost::new_tab_beside`)로 만든다:
/// 앱이 "새 탭" 명령을 실행하는 순간 그 요청에 만들어진 브라우저를 묶고, 그 브라우저의 대상 id를 돌려준다(`handler.rs`). 목록을 견주어 새 브라우저를 짐작하지 않으므로,
/// 같은 때에 만들어진 시크릿 탭·로그인 팝업·에이전트 탭에 주소가 실리는 일이 없다. 대상 id가 오기 전에는 다음 주소를 열지 않는다(`State::creating`).
fn open_tab_beside(target: &Browser, url: &str) -> Result<(), String> {
    let opener = crate::footprint::target_of(target.identifier()).ok_or("the target tab has not reported its target id yet")?;
    let serial = state().begin_creating(url.to_string(), target.identifier());
    #[cfg(feature = "test-switches")]
    match fault::check(target) {
        // 새 탭 요청의 답이 오지 않는 일: 아무것도 요청하지 않고 기다리는 중으로만 둔다
        Some(fault::Injected::Lost) => return Ok(()),
        // 그 창이 새 탭을 만들 수 없다고 답하는 일
        Some(fault::Injected::Refuse(why)) => {
            created(serial, target.identifier(), url.to_string(), Err(why));
            return Ok(());
        }
        None => {}
    }
    let url = url.to_string();
    let beside = target.identifier();
    tabripple_agent::TabHost::new_tab_beside(&crate::handler::CefTabHost, &opener, Box::new(move |result| created(serial, beside, url, result)));
    Ok(())
}

/// 시험 전용 고장 흉내(`TABRIPPLE_TEST_OPENURL_FAULT`, `test-switches` 빌드에만 있다). 실제로 일어나면 주소가 사라지거나 이후 모든 주소가 멈추는 두 경우를 일부러 만든다:
/// - `lose_request`: 첫 새 탭 요청의 답이 영영 오지 않는다.
/// - `refuse_front_window`: 처음 고른 창이 새 탭을 만들 수 없다고 답한다(그 창의 어느 탭에서든).
#[cfg(feature = "test-switches")]
mod fault {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    static LOST: AtomicBool = AtomicBool::new(false);
    static REFUSED_WINDOW: Mutex<Option<i64>> = Mutex::new(None);

    pub enum Injected {
        Lost,
        Refuse(String),
    }

    pub fn check(target: &Browser) -> Option<Injected> {
        let mode = std::env::var("TABRIPPLE_TEST_OPENURL_FAULT").ok()?;
        match mode.as_str() {
            "lose_request" => (!LOST.swap(true, Ordering::SeqCst)).then_some(Injected::Lost),
            "refuse_front_window" => {
                let tid = crate::footprint::target_of(target.identifier())?;
                let win = crate::engine::controller()?.list_tabs().into_iter().find(|t| t.id == tid)?.window_id;
                let refused = *REFUSED_WINDOW.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(win);
                (refused == win).then(|| Injected::Refuse(format!("injected: window {win} cannot take a new tab")))
            }
            _ => None,
        }
    }
}

/// 새 탭 요청의 답(어느 스레드에서든 온다). 만들어졌으면 그 탭에 주소를 불러오고, 아니면 그 주소를 다시 열 차례로 돌려놓는다.
/// `serial`은 요청의 번호다. 답이 사라진 것으로 보고 같은 주소를 다시 연 뒤에 늦게 온 답은 `late`로 다룬다.
/// `beside`는 새 탭을 옆에 만들라고 한 브라우저다: 새 탭이 사용자 창에 들지 않았으면 그 브라우저의 창을 빼고 다시 연다(`LoadUrl`).
fn created(serial: u64, beside: i32, url: String, result: Result<String, String>) {
    let late = state().pending.as_ref().is_none_or(|p| p.2 != serial);
    match result {
        Ok(tab) => {
            let owns = {
                let mut st = state();
                // 늦게 온 답: 다시 열려고 되돌려 둔 같은 주소가 아직 줄에 있을 때만 그 탭이 주소를 맡는다(그 주소를 줄에서 빼서 탭이 둘이 되지 않게).
                // 줄에 없으면 다시 연 탭이 이미 가져갔다: 주소를 또 싣지 않는다
                let owns = if late { claim_late(&mut st.queue, &url) } else { st.end_creating().is_some() };
                st.failures = 0;
                st.strikes.clear();
                if owns {
                    // 새 탭이 든 창을 확인할 때까지 다음 주소를 열지 않는다(`LoadUrl`)
                    st.landing_since = Some(Instant::now());
                }
                owns
            };
            if !owns {
                // 만들어졌지만 쓰이지 않는 탭: 닫지 않고 그대로 둔다. 새 탭 페이지에서 사용자가 주소를 치는 중일 수 있고(주소창 입력은 페이지 주소에 나타나지 않는다),
                // 닫으면 그 입력을 잃는다. 주소는 이미 다른 탭이 열었으므로 이 탭에는 싣지 않는다
                tabripple_core::trace::log("open url: the answer was late and the address was already opened elsewhere; the unused new tab is left as it is");
                return;
            }
            tabripple_core::trace::log(if late { "open url: opened as a new tab (the answer was late)" } else { "open url: opened as a new tab" });
            if crate::testenv::log_verbose() {
                tabripple_core::trace::log(format!("open url (verbose): new tab {tab} gets {url}"));
            }
            // 주소 불러오기는 UI 스레드에서, 새 브라우저가 만들어지는 콜백이 끝난 뒤에 한다(만드는 중에 이동을 걸지 않는다).
            // 그 전에 새 탭이 사용자 창에 들었는지 본다
            post_task(ThreadId::UI, Some(&mut LoadUrl::new(tab, url, 0, beside)));
        }
        Err(why) => {
            if late {
                tabripple_core::trace::log(format!("open url: a late answer says the new tab was not created: {why}"));
                return;
            }
            tabripple_core::trace::log(format!("open url: the new tab was not created: {why}"));
            {
                let mut st = state();
                if let Some((_, browser, _)) = st.end_creating() {
                    // 다른 새 탭 요청이 아직 끝나지 않은 것은 그 탭의 잘못이 아니다
                    if !why.contains("is still being created") {
                        st.strike(browser);
                    }
                }
                st.queue.push_front(url);
                st.failures += 1;
            }
            post_delayed_task(ThreadId::UI, Some(&mut PumpOpen::new(())), 200);
        }
    }
}

/// 늦게 온 새 탭 답이 `url`을 맡는가: 다시 열려고 되돌려 둔 같은 주소가 줄에 있으면 하나를 빼고 true. 없으면 이미 다른 탭이 열었다(false).
fn claim_late(queue: &mut VecDeque<String>, url: &str) -> bool {
    match queue.iter().position(|q| q == url) {
        Some(i) => {
            queue.remove(i);
            true
        }
        None => false,
    }
}

/// 대상 id가 `target`인 탭의 브라우저(UI 스레드).
fn browser_of_target(target: &str) -> Option<Browser> {
    let browsers = Handler::instance()?.lock().expect("Failed to lock inner").browsers();
    browsers.into_iter().find(|b| crate::footprint::target_of(b.identifier()).as_deref() == Some(target))
}

wrap_task! {
    struct PumpOpen {
        _marker: (),
    }

    impl Task {
        fn execute(&self) {
            if let Some(ms) = pump() {
                post_delayed_task(ThreadId::UI, Some(&mut PumpOpen::new(())), ms);
            }
        }
    }
}

/// 새 탭이 사용자 창에 들지 않았다(`why`): 주소를 다시 열 차례의 맨 앞에 되돌리고, 새 탭을 옆에 만들라고 한 브라우저(`beside`)의 창은 이번에는 고르지 않고,
/// 그 탭을 닫는다(아무것도 불러오지 않은 새 탭이라 떠나기 물음이 없다). 다음 단계가 다음 창이나 새 창에 연다.
fn misplaced(tab: &Browser, beside: i32, url: &str, why: &str) {
    tabripple_core::trace::log(format!("open url: the new tab went to {why}, not a user window; closing it and opening the address elsewhere"));
    {
        let mut st = state();
        st.landing_since = None;
        st.rule_out(beside);
        st.queue.push_front(url.to_string());
        st.failures += 1;
    }
    if let Some(host) = tab.host() {
        host.close_browser(1);
    }
    post_delayed_task(ThreadId::UI, Some(&mut PumpOpen::new(())), 50);
}

// 새 탭(`target`)에 주소를 불러온다. `beside`가 0이 아니면(그 브라우저 옆에 새로 만든 탭이다) 먼저 그 탭이 사용자 창에 들었는지 본다(`landing`).
wrap_task! {
    struct LoadUrl {
        target: String,
        url: String,
        tries: u32,
        beside: i32,
    }

    impl Task {
        fn execute(&self) {
            if self.beside != 0 {
                let browser = browser_of_target(&self.target);
                match browser.as_ref().map_or(Landing::Wait, landing) {
                    Landing::Wait if self.tries < LANDING_TRIES => {
                        post_delayed_task(ThreadId::UI, Some(&mut LoadUrl::new(self.target.clone(), self.url.clone(), self.tries + 1, self.beside)), 100);
                        return;
                    }
                    Landing::Wrong(why) => {
                        if let Some(b) = browser.as_ref() {
                            misplaced(b, self.beside, &self.url, why);
                        }
                        return;
                    }
                    // 오래 보아도 어느 창인지 모르면 주소를 버리지 않고 그 탭에 불러온다
                    Landing::Wait => tabripple_core::trace::log("open url: could not tell which window the new tab is in; loading the address anyway"),
                    Landing::Right => {}
                }
                state().landing_since = None;
            }
            // 확인을 마쳤으면 아래 불러오기는 횟수를 처음부터 센다
            let tries = if self.beside != 0 { 0 } else { self.tries };
            match browser_of_target(&self.target).and_then(|b| b.main_frame()) {
                // `load_url`은 브라우저 프로세스가 이동한다(`load_request`는 새 탭의 렌더러가 바깥 주소를 시작해 잘못된 IPC가 된다: `handler.rs` 참고)
                Some(frame) => {
                    frame.load_url(Some(&CefString::from(self.url.as_str())));
                    forget_new_tab_page(&self.target);
                }
                None if tries < 20 => {
                    post_delayed_task(ThreadId::UI, Some(&mut LoadUrl::new(self.target.clone(), self.url.clone(), tries + 1, 0)), 100);
                }
                None => tabripple_core::trace::log("open url: the new tab has no main frame"),
            }
        }
    }
}

/// 새 탭 명령으로 만든 탭(또는 켜질 때의 빈 시작 탭)에 주소를 불러왔다: 크롬은 다른 앱이 보낸 링크를 처음부터 그 주소의 탭으로 열어 뒤로 갈 곳이 없다.
/// 주소가 들어서면 앞에 남은 새 탭 페이지 항목을 지운다(`Controller::forget_new_tab_page_history`).
pub(crate) fn forget_new_tab_page(target: &str) {
    let Some(controller) = crate::engine::controller().cloned() else { return };
    let target = target.to_string();
    crate::engine::spawn(async move {
        controller.forget_new_tab_page_history(&target).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st() -> State {
        State::new()
    }

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn tabripple_and_internal_addresses_are_refused_and_the_rest_keep_their_order() {
        let got = accepted(&v(&["https://a.test/1", "tabripple://settings/", "https://a.test/1", "chrome://settings", "file:///tmp/a.pdf", "javascript:1"]));
        assert_eq!(got, v(&["https://a.test/1", "https://a.test/1", "file:///tmp/a.pdf"]));
    }

    /// Handoff는 웹 페이지 보기만 받고, 그 주소도 다른 앱이 보낸 주소처럼 거른다(`tabripple://` 등은 `accepted`에서 빠진다).
    #[test]
    fn handoff_takes_only_web_pages() {
        assert!(handoff_accepts("NSUserActivityTypeBrowsingWeb"));
        assert!(!handoff_accepts("com.apple.notes.activity"));
        assert_eq!(handoff_url("NSUserActivityTypeBrowsingWeb", Some("https://a.test/x")), Some("https://a.test/x".to_string()));
        assert_eq!(handoff_url("NSUserActivityTypeBrowsingWeb", None), None);
        assert_eq!(handoff_url("NSUserActivityTypeBrowsingWeb", Some("  ")), None);
        assert_eq!(handoff_url("com.apple.notes.activity", Some("https://a.test/x")), None);
        let from_handoff = handoff_url("NSUserActivityTypeBrowsingWeb", Some("tabripple://settings/")).unwrap();
        assert!(accepted(&[from_handoff]).is_empty(), "internal pages are refused like any other address from outside");
    }

    #[test]
    fn during_startup_every_address_waits_for_the_session_restore() {
        let mut s = st();
        assert_eq!(route(&mut s, v(&["https://a.test/1", "https://a.test/2"])), Routed::Held);
        // 켜지는 중의 주소는 첫 창의 주소가 되지 않고(복원이 끝날 때까지 모두 쥔다) 아직 열 차례로 가지 않는다
        assert_eq!(s.held, v(&["https://a.test/1", "https://a.test/2"]));
        assert!(s.queue.is_empty());
        // 복원이 끝나면 모두 열 차례로 넘어가고, 첫 주소는 빈 시작 탭을 재사용해도 된다
        assert!(make_ready(&mut s));
        assert_eq!(s.queue.iter().cloned().collect::<Vec<_>>(), v(&["https://a.test/1", "https://a.test/2"]));
        assert!(s.reuse_blank);
        // 그 뒤에 온 주소는 바로 열 차례로 간다(여럿이면 각각)
        assert_eq!(route(&mut s, v(&["https://a.test/3", "https://a.test/4"])), Routed::Queued);
        assert_eq!(s.queue.len(), 4);
    }

    #[test]
    fn nothing_held_means_nothing_to_open_when_ready() {
        let mut s = st();
        assert!(!make_ready(&mut s));
        assert!(!s.reuse_blank);
    }

    const USER: usize = 0x10;
    const WORKSPACE: usize = 0x20;
    const PENDING: usize = 0x30;
    const POPUP: usize = 0x80;
    const MINIMIZED: usize = 0x90;
    const MINIMIZED_2: usize = 0xA0;

    fn kind(w: usize) -> WindowKind {
        match w {
            WORKSPACE => WindowKind::Workspace,
            PENDING => WindowKind::Undecided,
            POPUP => WindowKind::Popup,
            MINIMIZED | MINIMIZED_2 => WindowKind::Background,
            _ => WindowKind::User,
        }
    }

    fn tabs(list: &[(&str, i32, usize, bool, bool)]) -> HashMap<String, TabView> {
        list.iter().map(|&(id, browser, window, private, agent)| (id.to_string(), TabView { browser, window, private, agent })).collect()
    }

    /// 사용자가 탭을 다른 창으로 끌어 옮긴 직후에는 컨트롤러가 그 탭의 창 번호를 아직 옛 창으로 안다(`pins.rs`의 `refresh_windows`가 돌아가며 맞춘다).
    /// 고를 탭은 탭이 지금 든 창으로 정해야 한다: 예전처럼 그 기억값으로 정하면 아직 열린 작업공간에서 사용자 창으로 끌어 온 탭은 건너뛰어
    /// (그 탭뿐이면 일반 창이 없다고 보고 새 창을 하나 더 열었다), 작업공간 창으로 끌어 넣은 사용자 탭 옆에는 주소를 열었다.
    #[test]
    fn a_tab_just_dragged_between_windows_is_judged_by_the_window_it_is_in_now() {
        // 작업공간에서 끌어 내 새 사용자 창에 놓은 탭(가장 최근): 그 창이 받는다. 작업공간 창에는 에이전트 탭이 남았다
        let t = tabs(&[("dragged", 1, USER, false, false), ("agent", 2, WORKSPACE, false, true)]);
        assert_eq!(pick_front(&v(&["dragged", "agent"]), &[], &t, false, &[], kind), Pick::Found("dragged", Vec::new()));
        // 사용자 탭을 작업공간 창으로 끌어 넣었다(가장 최근): 그 창은 받지 않고, 사용 순서의 다음 사용자 창이 받는다
        let t = tabs(&[("pushed", 3, WORKSPACE, false, false), ("old", 4, USER, false, false)]);
        assert_eq!(pick_front(&v(&["pushed", "old"]), &[], &t, false, &[], kind), Pick::Found("old", vec!["agent workspace window"]));
        // 작업공간 창에 남은 것이 끌어 넣은 사용자 탭뿐이면 일반 창이 없다(새 창으로 연다)
        let t = tabs(&[("pushed", 3, WORKSPACE, false, false)]);
        assert_eq!(pick_front(&v(&["pushed"]), &[], &t, false, &[], kind), Pick::NoWindow);
    }

    /// 에이전트 작업공간 창은 그 안에 사용자 탭(앱이 연 설정 화면 등)이 있어도 바깥에서 온 주소를 받지 않는다. 시크릿·에이전트 탭과 창이 없는 탭도 아니다.
    #[test]
    fn workspace_and_incognito_windows_never_get_external_addresses() {
        let t = tabs(&[("ws-user", 1, WORKSPACE, false, false), ("private", 2, USER, true, false), ("agent", 3, USER, false, true), ("windowless", 4, 0, false, false), ("user", 5, USER, false, false)]);
        let mru = v(&["ws-user", "private", "agent", "windowless", "user"]);
        assert_eq!(pick_front(&mru, &[], &t, false, &[], kind), Pick::Found("user", vec!["agent workspace window", "incognito", "agent tab", "unknown window"]));
        // 다른 크롬 프로필의 탭은 시크릿 탭이 아니다: 바깥 주소를 받는다
        assert!(closed_to_links(true, false), "incognito");
        assert!(!closed_to_links(true, true) && !closed_to_links(false, false), "another user profile, the default profile");
        let only_ineligible = tabs(&[("ws-user", 1, WORKSPACE, false, false), ("private", 2, USER, true, false)]);
        assert_eq!(pick_front(&v(&["ws-user", "private"]), &[], &only_ineligible, false, &[], kind), Pick::NoWindow);
    }

    /// 아직 작업공간 창인지 정하지 않은 창(첫 표시를 미루는 중)에는 열지 않고, 고를 창이 없으면 새 창을 만들지 않고 정해지기를 기다린다.
    /// 대상 id를 아직 모르는 브라우저가 있을 때도 기다린다.
    #[test]
    fn an_unclassified_window_or_an_unidentified_browser_means_wait() {
        let t = tabs(&[("deciding", 1, PENDING, false, false)]);
        assert_eq!(pick_front(&v(&["deciding"]), &[], &t, false, &[], kind), Pick::Unknown);
        let t = tabs(&[("deciding", 1, PENDING, false, false), ("user", 2, USER, false, false)]);
        assert_eq!(pick_front(&v(&["deciding", "user"]), &[], &t, false, &[], kind), Pick::Found("user", vec!["window not yet classified"]));
        // 정하는 중인 창에 든 것이 에이전트 탭뿐이면 기다릴 까닭이 없다
        let t = tabs(&[("agent", 1, PENDING, false, true)]);
        assert_eq!(pick_front(&v(&["agent"]), &[], &t, false, &[], kind), Pick::NoWindow);
        assert_eq!(pick_front(&v(&["agent"]), &[], &t, true, &[], kind), Pick::Unknown);
    }

    /// 새 탭을 못 만든 브라우저가 든 창은 다른 탭이 있어도 통째로 건너뛴다(그 창이 새 탭을 받지 못하는 것이므로).
    #[test]
    fn a_window_that_could_not_take_a_new_tab_is_skipped_whole() {
        const OTHER: usize = 0x40;
        let t = tabs(&[("a", 1, USER, false, false), ("b", 2, USER, false, false), ("c", 3, OTHER, false, false)]);
        let mru = v(&["b", "a", "c"]);
        assert_eq!(pick_front(&mru, &[], &t, false, &[1], kind), Pick::Found("c", vec!["a new tab could not be made in its window"; 2]));
        assert_eq!(pick_front(&mru, &[], &t, false, &[1, 3], kind), Pick::NoWindow);
    }

    /// 사용자 창 두 개가 모두 화면에 보이면(나란히, 다른 화면에) 다른 창을 눌러 써도 탭 사용 순서는 바뀌지 않는다.
    /// 다른 앱에서 연 주소는 탭 사용 순서가 아니라 마지막으로 쓴 창(마지막으로 주 창이 된 창)에 열려야 한다.
    #[test]
    fn an_address_from_another_app_goes_to_the_window_used_last() {
        const A: usize = 0x40;
        const B: usize = 0x50;
        let t = tabs(&[("a", 1, A, false, false), ("b", 2, B, false, false), ("ws", 3, WORKSPACE, false, false)]);
        // 탭 사용 순서로는 A의 탭이 앞이지만 B를 마지막으로 썼다
        let mru = v(&["a", "b"]);
        assert_eq!(pick_front(&mru, &[B, A], &t, false, &[], kind), Pick::Found("b", Vec::new()));
        // A로 돌아가 쓰면 A다
        assert_eq!(pick_front(&mru, &[A, B], &t, false, &[], kind), Pick::Found("a", Vec::new()));
        // 켜진 뒤 B만 써 봤다: B가 앞이다
        assert_eq!(pick_front(&mru, &[B], &t, false, &[], kind), Pick::Found("b", Vec::new()));
        // 마지막으로 쓴 창이 작업공간 창(직접 조작)이면 건너뛰고 그 앞에 쓴 사용자 창이다
        let mru = v(&["ws", "a", "b"]);
        assert_eq!(pick_front(&mru, &[WORKSPACE, B, A], &t, false, &[], kind), Pick::Found("b", vec!["agent workspace window"]));
        // 마지막으로 쓴 창이 새 탭을 받지 못하면 그다음에 쓴 창이다
        assert_eq!(pick_front(&mru, &[B, A], &t, false, &[2], kind), Pick::Found("a", vec!["a new tab could not be made in its window"]));
        // 마지막으로 쓴 창이 시크릿 창이면 건너뛴다
        let t = tabs(&[("a", 1, A, false, false), ("p", 2, B, true, false)]);
        assert_eq!(pick_front(&v(&["a", "p"]), &[B, A], &t, false, &[], kind), Pick::Found("a", vec!["incognito"]));
    }

    /// 사이트가 연 팝업 창은 마지막으로 주 창이 됐어도 받지 않는다: 탭 줄이 없는 창에서 "새 탭"을 실행하면 크로미움이 그 프로필의
    /// 마지막으로 활성이던 탭 창(에이전트 작업공간 창일 수 있다)에 탭을 만든다. 팝업 창밖에 없으면 새 창으로 연다.
    #[test]
    fn a_site_popup_never_takes_an_address_from_another_app() {
        const A: usize = 0x40;
        let t = tabs(&[("popup", 1, POPUP, false, false), ("a", 2, A, false, false)]);
        let mru = v(&["popup", "a"]);
        assert_eq!(pick_front(&mru, &[POPUP, A], &t, false, &[], kind), Pick::Found("a", vec!["popup window"]));
        let only_popup = tabs(&[("popup", 1, POPUP, false, false)]);
        assert_eq!(pick_front(&v(&["popup"]), &[POPUP], &only_popup, false, &[], kind), Pick::NoWindow);
    }

    /// 마지막으로 쓴 창을 최소화하고 다른 창을 보고 있으면 보고 있는 창에 연다. 화면에 있는 사용자 창이 없을 때만 최소화된 창 가운데 가장 최근에 쓴 것이다.
    #[test]
    fn a_visible_user_window_beats_a_minimized_one() {
        const A: usize = 0x40;
        let t = tabs(&[("min", 1, MINIMIZED, false, false), ("a", 2, A, false, false), ("min2", 3, MINIMIZED_2, false, false)]);
        let mru = v(&["min", "min2", "a"]);
        // 최소화된 창을 마지막으로 썼어도 화면에 있는 A다
        assert_eq!(pick_front(&mru, &[MINIMIZED, MINIMIZED_2, A], &t, false, &[], kind), Pick::Found("a", vec!["minimized or off-screen window"; 2]));
        // 화면에 있는 사용자 창이 없으면 최소화된 창 가운데 가장 최근에 쓴 것이다
        let t = tabs(&[("min", 1, MINIMIZED, false, false), ("min2", 3, MINIMIZED_2, false, false), ("ws", 4, WORKSPACE, false, false)]);
        let mru = v(&["ws", "min", "min2"]);
        assert_eq!(pick_front(&mru, &[WORKSPACE, MINIMIZED_2, MINIMIZED], &t, false, &[], kind), Pick::Found("min2", vec!["agent workspace window"]));
        assert_eq!(pick_front(&mru, &[MINIMIZED], &t, false, &[], kind), Pick::Found("min", Vec::new()));
        // 최소화된 창이라도 새 탭을 받지 못하면 빠진다
        assert_eq!(pick_front(&mru, &[MINIMIZED_2, MINIMIZED], &t, false, &[3], kind), Pick::Found("min", vec!["a new tab could not be made in its window"]));
    }

    /// 새 탭을 만든 뒤 그 탭이 든 창을 본다: 사용자 창이면(최소화돼 있어도) 주소를 불러오고, 작업공간 창·팝업 창이면 닫고 다시 열며, 아직 모르면 기다린다.
    #[test]
    fn a_new_tab_outside_a_user_window_is_reopened_elsewhere() {
        assert_eq!(landing_in(Some(WindowKind::User)), Landing::Right);
        assert_eq!(landing_in(Some(WindowKind::Background)), Landing::Right);
        assert!(matches!(landing_in(Some(WindowKind::Workspace)), Landing::Wrong(_)));
        assert!(matches!(landing_in(Some(WindowKind::Popup)), Landing::Wrong(_)));
        assert_eq!(landing_in(Some(WindowKind::Undecided)), Landing::Wait);
        assert_eq!(landing_in(None), Landing::Wait);
    }

    /// 새 탭이 다른 창으로 간 브라우저는 잇단 실패를 기다리지 않고 바로 빼서, 다음 단계가 그 창을 고르지 않는다.
    /// 새 탭이 든 창을 확인하는 동안에는 다음 주소를 열지 않지만, 확인이 사라져도 오래 멈추지 않는다.
    #[test]
    fn a_window_whose_new_tab_went_elsewhere_is_ruled_out_at_once() {
        let mut s = st();
        s.strike(7);
        s.rule_out(7);
        assert_eq!(s.struck_out(), vec![7]);
        assert_eq!(s.strikes.len(), 1, "one entry per browser");
        let t = tabs(&[("a", 7, 0x40, false, false), ("b", 8, 0x50, false, false)]);
        assert_eq!(pick_front(&v(&["a", "b"]), &[0x40, 0x50], &t, false, &s.struck_out(), kind), Pick::Found("b", vec!["a new tab could not be made in its window"]));
        assert!(!s.landing());
        s.landing_since = Some(Instant::now());
        assert!(s.landing());
        s.landing_since = Instant::now().checked_sub(LANDING_PATIENCE + Duration::from_secs(1));
        assert!(!s.landing());
    }

    /// 같은 브라우저에서 새 탭을 잇달아 만들지 못해야 그 브라우저를 빼고(한두 번의 일시적 실패로는 빼지 않는다), 성공하면 모두 풀린다.
    #[test]
    fn a_browser_is_skipped_only_after_repeated_failures() {
        let mut s = st();
        for _ in 0..STRIKES - 1 {
            s.strike(7);
        }
        assert!(s.struck_out().is_empty(), "a few transient failures do not drop the window");
        s.strike(7);
        s.strike(9);
        assert_eq!(s.struck_out(), vec![7]);
        s.strikes.clear();
        assert!(s.struck_out().is_empty());
    }

    /// 새 탭 요청은 요청 번호로 가린다: 답이 사라져 같은 주소를 다시 요청한 뒤에 늦게 온 앞 요청의 답은 지금 요청이 아니다.
    #[test]
    fn a_new_tab_request_waits_for_its_own_answer_only() {
        let mut s = st();
        assert!(!s.create_timed_out());
        let first = s.begin_creating("https://a.test/1".into(), 3);
        assert!(s.creating && s.pending.as_ref().map(|p| p.2) == Some(first));
        // 답이 사라졌다고 보고 끝낸 뒤 같은 주소를 다시 요청하면 번호가 다르다
        assert_eq!(s.end_creating().map(|p| p.1), Some(3));
        assert!(!s.creating && s.pending.is_none());
        let second = s.begin_creating("https://a.test/1".into(), 4);
        assert_ne!(first, second);
        assert!(s.pending.as_ref().is_some_and(|p| p.2 != first), "the first answer is now late");
    }

    /// 답이 사라졌다고 보고 같은 주소를 다시 연 뒤에 늦게 온 답은, 주소가 줄에 남아 있을 때만 그 탭에 싣는다. 다시 연 탭이 가져간 뒤라면 주소를 또 싣지 않고(링크가 두 번 열린다) 그 탭은 닫는다.
    #[test]
    fn a_late_answer_only_takes_an_address_nobody_else_opened() {
        let mut q: VecDeque<String> = v(&["https://a.test/1", "https://a.test/2"]).into();
        assert!(claim_late(&mut q, "https://a.test/2"), "the retry has not run yet: the late tab takes it");
        assert_eq!(q.iter().cloned().collect::<Vec<_>>(), v(&["https://a.test/1"]));
        assert!(!claim_late(&mut q, "https://a.test/2"), "the retry already opened it in another tab");
        assert_eq!(q.len(), 1, "an unrelated address stays");
        // 같은 주소가 두 번 들어 있으면 하나씩만 맡는다
        let mut q: VecDeque<String> = v(&["https://a.test/1", "https://a.test/1"]).into();
        assert!(claim_late(&mut q, "https://a.test/1") && claim_late(&mut q, "https://a.test/1") && !claim_late(&mut q, "https://a.test/1"));
    }

    /// 답이 오래 오지 않으면(`CREATE_PATIENCE`) 사라진 것으로 본다. 기다리는 중이 아니면 보지 않는다.
    #[test]
    fn a_request_that_is_never_answered_times_out() {
        let mut s = st();
        s.begin_creating("https://a.test/1".into(), 3);
        assert!(!s.create_timed_out());
        s.creating_since = Instant::now().checked_sub(CREATE_PATIENCE + Duration::from_secs(1));
        assert!(s.create_timed_out());
        s.end_creating();
        assert!(!s.create_timed_out());
    }

    /// 오래전 실패는 세지 않는다.
    #[test]
    fn old_failures_are_forgotten() {
        let mut s = st();
        for _ in 0..STRIKES {
            s.strike(7);
        }
        assert_eq!(s.struck_out(), vec![7]);
        s.strikes[0].2 = Instant::now().checked_sub(STRIKE_MEMORY + Duration::from_secs(1)).unwrap();
        assert!(s.struck_out().is_empty());
        s.strike(7);
        assert_eq!(s.strikes[0].1, 1, "the count starts over");
    }
}
