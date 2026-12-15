//! 앱 종료(Cmd+Q·Apple 이벤트 종료·Dock의 "종료")를 크롬처럼: 닫기를 막는 이탈 확인 창을 먼저 하나씩 받고, 그 창이 사용자 눈에 보이게 한 다음에야 나머지를 닫는다.
//!
//! 왜: 앱이 모든 브라우저(탭)를 한꺼번에 닫으면(`Handler::close_all_browsers`) 확인 창이 뜨는 탭 하나만 남은 채 다른 창과 탭이 모두 사라지고(실제 보고: 창이 사라졌는데 앱이 안 끝났다),
//! 그 탭이 뒤쪽 탭이거나 창이 다른 창에 가려져 있으면 확인 창(앱 모달 알림)이 어디서 왜 떴는지 사용자가 알 수 없다. "머물기"를 눌러도 이미 닫힌 창은 돌아오지 않는다.
//! 크롬(`BrowserCloseManager`)은 창을 닫기 전에 모든 창의 beforeunload를 하나씩 먼저 돌려 확인을 받고, 하나라도 취소하면 아무것도 닫지 않는다.
//!
//! CEF에는 "이 탭이 확인 창을 띄우나"를 묻는 길이 없고, 크롬 스타일에서 닫기로 띄운 확인 창에 "나가기"로 답하면 그 탭은 곧바로 닫힌다(`DoClose`가 오지 않는다, CEF 이슈 3294).
//! 닫기로 물으면 첫 탭에 "나가기", 둘째 탭에 "머물기"로 답했을 때 끝내기는 취소되는데 첫 탭은 이미 닫혀 있었다. 그래서 크롬처럼 두 단계로 나눈다:
//! 1. 컨트롤러가 닫으려 하면 확인 창이 뜰 탭(사용자가 건드린 문서에 beforeunload 처리기가 있다)을 CDP로 미리 가려낸다(`Controller::unload_prompt_tabs`).
//!    탭을 하나라도 묻기 전에 사용자가 답할 질문(받는 중인 다운로드, 저장되지 않는 세션)을 먼저 받는다(`questions_answered`): 취소하면 아무 탭도 닫히지 않은 채 끝내기가 되돌아간다.
//! 2. 그 탭들을 만든 순서대로 하나씩, 닫지 않고 묻는다: 주 프레임을 앱의 묻기 주소(`PROBE_URL`)로 보내면 크로미움이 이동 전에 beforeunload를 돌려 닫기와 같은
//!    "사이트에서 나가시겠습니까?" 창을 띄운다. "나가기"면 이동이 요청 처리기에 닿고 앱이 그 이동을 멈춘다(`probe_reached`): 탭과 페이지는 그대로 남고, 그 탭을 "나가기"로 적은 뒤 다음 탭으로 간다.
//!    처리기가 창을 요청하지 않는 탭도 같은 길로 곧바로 다음 탭으로 가지만 "나가기"로 적지 않는다(사용자가 본 창이 없다, `Consent`).
//!    "머물기"면 크로미움이 이동을 멈추고 컨트롤러가 알아채 종료 상태를 되돌린다:
//!    앞서 "나가기"로 답한 탭까지 하나도 닫히지 않은 채 끝내기가 취소된다. 확인 창이 실제로 뜨면 그때 그 탭의 창을 걷어 앞으로 가져온다(앱 활성화, 창 앞으로, 최소화 풀기, 탭 고르기).
//!    가려낸 탭을 묻기 전에 앞으로 가져오지 않는 것은, 실제 사이트 대부분이 처리기만 걸고 확인 창은 요청하지 않아서다(가려내기는 처리기가 창을 요청할지 알 수 없다):
//!    예전처럼 미리 가져오면 그런 탭마다 창이 앞으로 오고 그 페이지가 잠깐 보였다가 사라졌다(실제 보고: 끝내기 직전에 탭이 차례로 번쩍였다).
//!    묻기 전에 창을 모두 덮어 두고(아래), 그 탭은 덮인 창 안에서 앞 탭으로만 고른다: 뒤쪽 탭에서 뜬 확인 창은 크로미움이 곧바로 "머물기"로 닫아 버리는 일이 있었다.
//!    확인 창이 뜨기 직전에 크로미움이 알려 주면(`LeavePrompt`) 그때 바로 그 탭의 창을 걷어 앞으로 가져온다: 확인 창이 덮인 창 위에 먼저 뜨지 않는다.
//!    그 알림을 놓쳐도(대상 id를 아직 모르는 탭) 지켜보기가 다음 번(`WATCH_MS` 안)에 CDP 알림으로 알아채 가져온다.
//! 3. 모두 "나가기"면 에이전트 탭을 닫고 나머지를 닫는다. 확인 창에 "나가기"로 답한 탭이 같은 문서로 확인 창을 또 요청하면 사용자 대신 "나가기"로 답한다(`LeavePrompt`, 크롬도
//!    이미 확인한 탭은 다시 묻지 않는다). 창 없이 지난 탭, 그 뒤 다른 문서로 바뀐 탭, 미리 가려내지 못한 탭이 그때 확인 창을 띄우면 사용자에게 보이고 그 탭을 앞으로 가져온다(계속 지켜본다).
//! 사용자가 조종권을 쥔 작업공간의 탭은 사용자 탭처럼 다룬다(`Controller::closes_quietly_on_quit`가 거짓): 가려내기와 하나씩 닫아 보기에 들고, 에이전트 탭과 함께
//! 확인 없이 닫히지 않는다. 그 작업공간 창이 숨어 있으면(사용자가 조종권을 돌려주지 않고 덮는 화면을 닫았다) 직접 조작 화면으로 띄운 뒤 닫아 본다(`reveal_held_workspace`).
//! 에이전트가 조작하거나 중지된 작업공간은 예전처럼 확인 없이 닫는다.
//! 종료 키를 다시 누르면 지금 떠 있는 확인 창의 탭을 다시 앞으로 가져온다.
//!
//! 탭을 닫기 시작하기 직전에 사용자 창을 모두 덮는다(투명하게, `veil.rs`): 크로미움은 브라우저(탭)를 하나씩 닫으므로 창마다 다음 탭을 골라 그리는 것이 차례로 보였다.
//! 크롬은 창이 한꺼번에 사라진다. 세션은 그 전에 마지막으로 저장했고 덮기는 투명도만 바꾸므로, 저장된 활성 탭·탭 순서·창 자리·최소화 상태는 그대로다.
//! 이탈 확인 창이 떠 있는 탭의 창은 덮지 않고, 덮인 뒤에 확인 창이 뜨면 그 창을 걷어 앞으로 가져온다. "나가기"로 그 탭이 닫히면 다시 덮는다.
//! 사용자가 답할 질문(받는 중인 다운로드, 저장되지 않는 세션)을 띄우기 전과 끝내기가 취소되면 모두 걷는다. 작업공간 창(숨김)과 최소화된 창은 건드리지 않는다.
//!
//! 끝남 보장(크롬처럼 종료는 언제나 프로세스를 끝낸다): 크로미움의 탭 닫기는 그 탭의 렌더러가 beforeunload에 답해야 끝난다.
//! 처리기가 오래 도는 무거운 사이트, 응답 없는 렌더러, 확인 창이 끝내 뜨지 않는 탭이 있으면 닫기가 영영 끝나지 않고, 앱은 창도 탭도 그대로인 채 멈춘다
//! (실제 보고 세 번: 탭 아홉 개가 살아 있는 채 Cmd+Q가 아무 일도 하지 않았고, 창이 모두 사라졌는데 프로세스가 남았다).
//! 그래서 사용자 눈에 보이는 확인 창이나 사용자가 답할 질문이 없는 동안 일이 나아가지 않으면 단계마다 정해진 만큼 기다린 뒤 밀고 나간다:
//! - 확인 창이 뜰 거라던 탭이 `STALL_MS` 동안 창을 띄우지도 묻기 이동에 닿지도 않으면(응답 없는 렌더러) "나가기"로 보고 다음 탭으로 간다. 그 탭은 닫기 단계에서 평소처럼 닫는다.
//! - 닫기를 시작한 뒤 `FORCE_MS` 동안 남은 브라우저가 줄지 않으면 남은 것을 강제로 닫는다(`close_browser(true)`: beforeunload 없이 닫는다).
//! - 그래도 `LOOP_MS` 동안 줄지 않으면 메시지 루프를 끝낸다. UI 스레드가 멈추면 `HEARTBEAT_LIMIT_MS` 뒤에 감시 스레드가 프로세스를 끝낸다.
//! - 메시지 루프를 끝내라고 해도 크롬 스타일 CEF에서는 루프가 바로 끝나지 않는다: `CefQuitMessageLoop`는 CEF가 쥔 keep-alive(`APP_CONTROLLER`) 하나만 놓고,
//!   루프는 크로미움의 `KeepAliveRegistry`가 비어야(`BrowserProcessImpl::Unpin`) 끝난다(CEF `main_runner.cc`의 `HandleMainMessageLoopQuit`).
//!   그 목록에는 우리 탭(`Handler`가 세는 브라우저) 말고도 크롬 창(`Browser`), 열린 메뉴·말풍선(`CHROME_VIEWS_DELEGATE`), DevTools 창 등이 든다.
//!   창이 모두 닫힌 뒤에도 남던 것은 크롬의 맥 앱 델리게이트(`AppController`)가 쥔 keep-alive였다: 크롬 창이 탭·창·북마크 메뉴 항목을 검사하다
//!   `AppController.sharedController`를 불러 만들어지고, CEF로는 그것을 놓는 때(`-applicationWillTerminate:`)가 오지 않는다.
//!   그래서 루프를 끝내라고 한 뒤 그것도 놓는다(`mac::release_chrome_app_controller`). 아래 시계와 감시 스레드는 다른 것이 붙들 때를 위한 안전망으로 남긴다.
//!   실제 보고(2026-11-20): 탭이 0개 남았는데 루프가 끝나지 않아 창 없이 프로세스만 1분 넘게 남았다. 지켜보기가 150ms마다 계속 돌아 UI 스레드가 살아 있었으므로,
//!   UI 스레드의 침묵만 세던 감시 스레드는 영영 끝내지 않았다. 그래서 루프를 끝내라고 한 뒤 따로 시간을 센다(`exit_clock_from`). 이 시계는 루프를 끝내라고 했고
//!   마지막 저장(세션, 닫은 탭 목록 복사, 작업공간)이 모두 끝난 뒤에야 돌기 시작하고, 사용자가 답할 것(이탈 확인 창, 질문)이 닫히거나 저장이 끝날 때마다 처음부터 다시 센다:
//!   마지막 탭이 닫혀 루프를 끝내라고 한 때가 다운로드 확인에 답하기 전이어도, 답한 뒤의 저장이 시작되기 전에 프로세스가 끝나지 않는다.
//!   루프를 끝내라는 요청 자체도 마지막 저장(세션, 닫은 탭 목록 복사, 작업공간)이 끝날 때까지 미룬다(`loop_end_must_wait`): 사용자가 마지막 창을 닫는 중에
//!   독의 "종료"를 고르면 끝내기가 세션에 적을 값을 읽는 사이 마지막 탭이 사라지는데, 그때 루프를 끝내면 마지막 저장 없이 끝나 다음 실행이 낡은 상태를 되살렸다.
//!   `LOOP_STUCK_MS` 뒤에도 루프가 돌면 남은 창과 탭을 흔적에 남기고, 컨트롤러가 아직 보는 탭을 CDP로 닫고, 쿠키를 디스크에 쓴다(`loop_not_ending`).
//!   `LOOP_RETURN_LIMIT_MS`가 지나도 루프가 끝나지 않으면 감시 스레드가 프로세스를 끝낸다. 이탈 확인 창이 떠 있는 동안은 둘 다 하지 않는다.
//!   끝내기 전에 쿠키를 지금 새로 쓰라고 하고 다 썼다는 답을 `COOKIE_FLUSH_WAIT_MS`까지 기다리며, 답이 없으면 실행 표지를 남긴다(다음 실행이 비정상 종료로 안다).
//!   루프가 끝나는 것과 감시 스레드가 끝내기로 하는 것은 한쪽만 이긴다(`LOOP_STATE`): 감시 스레드가 쿠키를 기다리는 동안의 결정은 잠정이라(`LOOP_CLAIMED`)
//!   그 사이 루프가 끝나면 메인 스레드가 이겨 평소의 마무리(`CefShutdown`)를 하고 감시 스레드는 물러서서 마무리를 `SHUTDOWN_LIMIT_MS`까지 기다린다.
//!   기다리는 동안과 `_exit` 바로 앞에서 이탈 확인 창이 떴거나 끝내기가 취소됐으면(머물기) 끝내지 않고 물러선다. 감시 스레드가 끝내기를 정한 뒤(`LOOP_EXITING`)에
//!   루프가 끝나면 메인 스레드는 감시 스레드가 끝내거나 물러설 때까지 마무리를 시작하지 않고 기다린다.
//!   닫기 직전의 저장(닫은 탭 목록 복사, 작업공간)이 실패했으면 어느 길로 끝나든 실행 표지를 남긴다.
//! 보이는 확인 창과 사용자가 답할 질문(키체인 경고, 다운로드 확인)은 절대 건너뛰지 않는다: 떠 있는 동안에는 모든 시계가 멈춘다. "머물기"는 그대로 전체 종료를 취소한다.
//! 마지막 저장(작업공간, 세션)이 도는 동안에는 감시 스레드가 프로세스를 끝내지 않는다(`SaveGuard`): 작업공간 저장은 UI 스레드에서 동기로 돌아 그 사이 지켜보기가 멈추는데,
//! 느린 디스크의 큰 작업공간이 8초를 넘기면 저장이 반쯤 쓰인 채 끊기고 실행 표지까지 지워져 지난 실행이 깨끗이 끝난 것처럼 보였다. 감시 스레드가 표지를 지우는 것도 세션 저장이 끝난 뒤뿐이다.
//! 닫기를 시작하기 직전에는 크로미움의 닫은 탭 목록을 복사해 둔다(`closedtabs.rs`): 앱이 끝내며 닫는 탭이 다음 실행의 닫은 탭 다시 열기에 겹쳐 열리지 않게, 사용자가 그 전에 닫은 것만 남긴다.
//! 단계와 걸린 시간은 `quitlog`가 `<프로필>/tabripple/quit.log`에 남긴다.

use crate::handler::Handler;
use cef::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 확인 창이 뜰 탭을 가려내는 데 기다리는 시간(밀리초). 탭 수십 개도 보통 수십 ms에 끝난다. 늦은 탭은 없다고 보고, 그 탭의 확인 창은 뜰 때 앞으로 가져온다.
const PROBE_MS: u64 = 700;
/// 마지막 저장 전에 세션에 적을 것(탭 줄 자리·창 위치·탭 그룹·기록)을 읽는 데 기다리는 시간(밀리초). 늦은 것은 주기 작업이 읽어 둔 값을 쓴다.
const REFRESH_MS: u64 = 2000;
/// 확인 창과 취소를 지켜보는 간격(밀리초).
const WATCH_MS: i64 = 150;

/// 확인 창이 뜰 거라던 탭이 창을 띄우지 않고도 이만큼(밀리초) 묻기 이동에 닿지 않으면 응답하지 않는 탭으로 보고 넘어간다.
/// 처리기가 느려서 이보다 늦게 창을 띄우는 탭은 묻기가 걸린 채로 남고, 그 창은 뜰 때 앞으로 가져온다(계속 지켜본다).
/// 닫기 단계가 그 탭을 닫으면 크로미움은 걸려 있던 묻기를 닫기의 것으로 바꾼다(`RenderFrameHostImpl::DispatchBeforeUnload`).
const STALL_MS: u64 = 3000;
/// 이탈 확인을 닫지 않고 받는 이동의 주소(`advance`). 앱의 스킴이라 밖으로 나가는 요청이 없고, 요청 처리기가 늘 멈춘다(`probe_reached`).
pub const PROBE_URL: &str = "tabripple://quit-probe/";
/// 확인 단계에서 계획(`Plan`)이 이만큼 오지 않으면 가려내기를 포기하고 나머지를 닫는다(정상이면 3초 안쪽).
const PLAN_MS: u64 = 6000;
/// 나머지를 닫기 시작한 뒤 남은 브라우저가 이만큼 줄지 않으면 강제로 닫는다.
const FORCE_MS: u64 = 4000;
/// 강제로 닫은 뒤 이만큼 더 줄지 않으면 메시지 루프를 끝낸다.
const LOOP_MS: u64 = 3000;
/// 종료 키를 다시 눌러 서두르면 위 시간을 이만큼으로 줄인다(보이는 확인 창이 없을 때만 듣는다).
const HURRY_STALL_MS: u64 = 600;
const HURRY_PLAN_MS: u64 = 2500;
const HURRY_FORCE_MS: u64 = 800;
const HURRY_LOOP_MS: u64 = 800;
/// UI 스레드가 이만큼(밀리초) 지켜보기를 돌지 못하면 감시 스레드가 프로세스를 끝낸다(사용자가 답할 질문이 떠 있는 동안은 제외).
const HEARTBEAT_LIMIT_MS: u64 = 8000;
/// 메시지 루프가 끝나고(`run_message_loop`가 돌아왔다) 마무리(`CefShutdown`: 캐시·쿠키를 디스크에 쓰고 헬퍼를 끝낸다)가 이만큼(밀리초) 안에 끝나지 않으면 감시 스레드가 끝낸다.
const SHUTDOWN_LIMIT_MS: u64 = 25000;
/// 메시지 루프를 끝내라고 한 뒤 이만큼(밀리초) 지나도 루프가 돌면 지켜보기가 무엇이 남았는지 남기고, 남은 탭을 닫고, 쿠키를 디스크에 쓴다(`loop_not_ending`).
/// 정상이면 마지막 탭이 닫히고 수십 ms 안에 루프가 끝난다.
const LOOP_STUCK_MS: u64 = 2000;
/// 메시지 루프를 끝내라고 한 뒤 이만큼(밀리초) 지나도 루프가 끝나지 않으면 감시 스레드가 프로세스를 끝낸다. 크로미움이 끝내기를 미루는 정상적인 경우 가운데
/// 가장 긴 것은 `keepalive` 요청(sendBeacon 등)을 기다리는 시간인데, 정책으로만 정할 수 있고 최대 5초다(`kFetchKeepaliveDurationOnShutdown`, 기본 0).
const LOOP_RETURN_LIMIT_MS: u64 = 6000;
/// 마지막 저장(작업공간, 세션)이 이만큼(밀리초) 걸려도 끝나지 않으면 디스크가 멈춘 것으로 보고 감시 스레드가 끝낸다. 저장이 도는 동안 UI 스레드가 지켜보기를 못 돌아도
/// 감시 스레드는 프로세스를 끝내지 않지만(느린 디스크의 큰 작업공간), 저장이 영영 끝나지 않는 경우까지 끝내기를 붙잡아 두지는 않는다. 이때는 실행 표지를 지우지 않는다.
const SAVE_LIMIT_MS: u64 = 60000;
/// 감시 스레드가 루프가 돌고 있는 프로세스를 끝내기 전에 쿠키를 디스크에 다 썼다는 답(`CookiesFlushed`)을 기다리는 시간(밀리초). 답이 없으면 실행 표지를 남긴다.
const COOKIE_FLUSH_WAIT_MS: u64 = 5000;

enum Stage {
    /// 확인 창이 뜰 탭을 가리는 중(컨트롤러가 CDP로 묻는다).
    Planning,
    /// 확인 창이 뜰 탭에 하나씩 묻는 중(닫지 않는다). `current`는 지금 확인 창에 답하기를 기다리는 브라우저(탭) 번호.
    Prompting { queue: VecDeque<i32>, current: Option<i32> },
    /// 확인을 모두 받았다: 나머지를 닫는 중.
    Closing,
}

struct Quit {
    /// 몇 번째 종료 시도인가. 취소(머물기) 뒤 곧바로 다시 종료하면 옛 시도의 지켜보기가 남아 있으므로, 지켜보기와 계획은 자기 시도일 때만 일한다.
    generation: u64,
    stage: Stage,
    /// 마지막으로 앞으로 가져온 확인 창의 탭(대상 id). 같은 확인 창을 계속 앞으로 가져오지 않으려는 것이다.
    surfaced: Option<String>,
    /// 확인 창이 떠서 덮었던 창을 걷어 준 탭(대상 id). 그 탭이 "나가기"로 닫히면 창을 다시 덮는다.
    revealed: Option<String>,
    /// 크로미움이 확인 창을 띄운다고 알려 왔는데(`LeavePrompt`) 아직 CDP 알림(`open_unload_prompts`)에는 없는 탭(대상 id). 창 덮기는 이 탭의 창도 건너뛴다:
    /// CDP가 따라오기 전에 다른 탭이 닫혀 다음으로 넘어가며 창을 덮으면, 확인 창이 덮인 창 위에 떠 있게 된다. CDP 알림에 오르거나 탭이 닫히면 잊는다.
    opening: Option<String>,
    /// 마지막으로 일이 나아간 때: 단계가 바뀌었다, 탭이 닫혔다, 사용자 눈에 보이는 확인 창이나 사용자가 답할 질문이 떠 있다.
    progress: Instant,
    /// `Closing`에서 마지막으로 본 남은 브라우저 수(줄었으면 나아간 것이다).
    left: Option<usize>,
    /// 밀고 나간 정도: 0 없음, 1 남은 브라우저를 강제로 닫았다, 2 메시지 루프를 끝냈다.
    forced: u8,
    /// 종료 키를 다시 눌러 서둘러 달라고 했다.
    hurry: bool,
    /// 메시지 루프를 끝내라고 했는데 끝나지 않아 남은 것을 남기고 닫기를 한 번 더 했다(`loop_not_ending`, 한 번만 한다).
    stuck: bool,
    /// 받는 중인 다운로드를 이번 시도에서 이미 물었다(`questions_answered`).
    downloads_asked: bool,
    /// 탭을 닫기 전의 질문(다운로드, 저장되지 않는 세션, 쓰지 못한 세션)이 떠 있다. 답이 올 때까지 `advance`는 아무 탭도 닫지 않는다:
    /// 확인 창에 "나가기"로 답한 탭이 사라지는 것처럼 지켜보기가 `advance`를 다시 불러도, 이미 물었다는 표시를 답으로 여기지 않는다.
    question_open: bool,
    /// 이번 시도에서 사용자가 본 확인 창에 "나가기"로 답한 탭(`Consent`). 닫기 단계에서 이 탭이 같은 문서로 확인 창을 다시 요청하면 사용자 대신 "나가기"로 답한다.
    consent: Consent,
}

/// 묻는 단계에서 사용자가 실제로 본 확인 창과 그 답(브라우저 번호). 묻기 이동이 요청 처리기에 닿은 것만으로는 동의가 아니다:
/// 처리기가 창을 요청하지 않은 탭은 그때 경고할 것이 없었을 뿐이고, 다른 탭의 확인 창이 떠 있는 사이 저장하지 않은 내용이 생길 수 있다.
/// 그런 탭이 닫기 단계에서 창을 요청하면 사용자에게 그대로 보인다. 동의는 그 탭의 문서에 묶인다: 주 프레임이 다른 문서로 바뀌면 잊는다(`main_document_changed`).
#[derive(Debug, Default, PartialEq)]
struct Consent {
    /// 묻는 단계에서 확인 창이 뜬 탭(아직 묻기 이동이 닿지 않았다).
    shown: Vec<i32>,
    /// 확인 창이 뜬 뒤 묻기 이동이 닿은 탭: 사용자가 "나가기"로 답했다.
    given: Vec<i32>,
}

impl Consent {
    /// 확인 창이 뜬다(`LeavePrompt`). 묻는 단계의 것만 적는다(닫기 단계의 창은 닫기가 띄운 것이다).
    fn dialog_shown(&mut self, prompting: bool, id: i32) {
        if prompting && !self.shown.contains(&id) {
            self.shown.push(id);
        }
    }

    /// 묻기 이동이 요청 처리기에 닿았다(`probe_reached`). 이 탭에 확인 창이 떠 있었으면 "나가기"로 답한 것이다(true). 아니면 창 없이 지났다.
    fn probe_passed(&mut self, id: i32) -> bool {
        let Some(at) = self.shown.iter().position(|s| *s == id) else { return false };
        self.shown.remove(at);
        if !self.given.contains(&id) {
            self.given.push(id);
        }
        true
    }

    /// 이 탭의 주 프레임이 다른 문서가 됐다: 앞 문서에 받은 답은 새 문서의 것이 아니다.
    fn document_changed(&mut self, id: i32) {
        self.shown.retain(|s| *s != id);
        self.given.retain(|s| *s != id);
    }

    /// 닫기 단계에서 이 탭이 확인 창을 요청하면 사용자 대신 "나가기"로 답할까. 묻는 단계에서는 답하지 않는다(그때 뜨는 창은 사용자가 아직 답하지 않은 것이다).
    fn leaves_without_asking(&self, closing: bool, id: i32) -> bool {
        closing && self.given.contains(&id)
    }
}

/// 지켜보기가 단계마다 하는 일.
#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    /// 계획이 오지 않았다: 가려내기를 포기하고 나머지를 닫는다.
    EndPlanning,
    /// 확인 창이 뜰 거라던 탭이 창을 띄우지 않는다: 나간 것으로 보고 다음으로.
    SkipStalledTab,
    /// 남은 브라우저가 줄지 않는다: 강제로 닫는다.
    ForceClose,
    /// 그래도 줄지 않는다: 메시지 루프를 끝낸다.
    EndLoop,
    /// 메시지 루프를 끝내라고 했는데 크로미움이 루프를 끝내지 않는다: 남은 것을 남기고, 남은 탭을 닫고, 쿠키를 디스크에 쓴다.
    LoopStuck,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Planning,
    /// 확인 창을 기다리는 탭이 있다(`current`).
    WaitingForTab,
    /// 다음 탭을 고르는 사이(곧 지나간다). 탭을 닫기 전의 질문(`questions_answered`)에 답하기를 기다리는 동안도 이 단계다.
    Between,
    Closing,
}

/// 지켜보기 한 번에 무엇을 할지. `idle`은 마지막으로 일이 나아간 뒤 지난 시간, `visible`은 보이는 확인 창이나 사용자가 답할 질문이 있는지, `forced`는 `Quit::forced`.
fn decide(phase: Phase, idle: Duration, visible: bool, forced: u8, hurry: bool) -> Step {
    if visible {
        return Step::Wait;
    }
    let ms = |normal: u64, hurried: u64| Duration::from_millis(if hurry { hurried } else { normal });
    match phase {
        Phase::Planning if idle >= ms(PLAN_MS, HURRY_PLAN_MS) => Step::EndPlanning,
        Phase::WaitingForTab if idle >= ms(STALL_MS, HURRY_STALL_MS) => Step::SkipStalledTab,
        Phase::Closing if forced == 0 && idle >= ms(FORCE_MS, HURRY_FORCE_MS) => Step::ForceClose,
        Phase::Closing if forced == 1 && idle >= ms(LOOP_MS, HURRY_LOOP_MS) => Step::EndLoop,
        _ => Step::Wait,
    }
}

/// Sync may use only spare planning time; retain the final-save and probe budget.
fn sync_flush_budget(elapsed: Duration, hurry: bool) -> Duration {
    let limit = Duration::from_millis(if hurry { HURRY_PLAN_MS } else { PLAN_MS });
    let reserved = Duration::from_millis(REFRESH_MS + PROBE_MS + WATCH_MS as u64);
    limit.saturating_sub(elapsed.saturating_add(reserved))
}

/// 메시지 루프를 끝내라고 했고 마지막 저장도 끝난 뒤(`since`는 그 시계, `exit_clock_from`)의 지켜보기 한 번. 이때는 탭을 닫고 밀고 나가는 단계(`decide`)가 할 일이 없다:
/// 우리 탭은 다 닫혔거나 강제로 닫았고, 남은 것은 크로미움이 루프를 끝내는 일이다. 끝나지 않으면 한 번만(`handled`) 남은 것을 남기고 닫기를 한 번 더 한다.
/// 보이는 확인 창이나 사용자가 답할 질문이 있으면(`visible`) 아무것도 닫지 않는다. 프로세스를 끝내는 것은 감시 스레드다(`reaper_step`).
fn after_loop_end(since: Duration, handled: bool, visible: bool) -> Step {
    if !visible && !handled && since >= Duration::from_millis(LOOP_STUCK_MS) { Step::LoopStuck } else { Step::Wait }
}

/// 루프가 끝나지 않을 때의 시계(`LOOP_STUCK_MS`, `LOOP_RETURN_LIMIT_MS`)가 언제부터 도는가(프로세스가 켜진 뒤 밀리초, 돌지 않으면 None).
/// 루프를 끝내라고 했고(`loop_end_at`, 0이면 아직) 마지막 저장이 모두 끝나야(`saves_done`) 돈다. 사용자가 답할 것이 닫히거나 저장이 끝난 때(`restart_at`)가 더 늦으면 그때부터 센다.
fn exit_clock_from(loop_end_at: u64, restart_at: u64, saves_done: bool) -> Option<u64> {
    (loop_end_at != 0 && saves_done).then(|| loop_end_at.max(restart_at))
}

/// 메시지 루프를 끝내라는 요청(`end_message_loop`)을 미뤄야 하는가: 끝내기 시도가 이어지는 중(`quit_in_progress`)인데 마지막 저장(세션, 닫기 직전의 닫은 탭 목록 복사와
/// 작업공간)이 아직 끝나지 않았다(`final_saves_done`).
/// 미루는 까닭: 끝내기는 세션에 적을 값을 먼저 읽고(비동기) 저장하는데, 그 사이 마지막 탭이 사라지면(사용자가 마지막 창을 닫는 중에 독의 "종료"를 골랐다)
/// `Handler::browser_destroyed`가 루프를 끝내라고 한다. 그대로 끝내면 마지막 저장 없이 프로세스가 끝나 다음 실행이 낡은 상태를 되살린다.
/// 미룬 요청은 끝내기가 마지막 저장을 마친 뒤에 따른다(`close_after_settle`의 `resume_loop_end`).
fn loop_end_must_wait(quit_in_progress: bool, final_saves_done: bool) -> bool {
    quit_in_progress && !final_saves_done
}

/// CDP로 미뤄 둔 닫기(`loop_not_ending`)가 그 탭을 닫아도 되는가: 같은 끝내기 시도가 이어지고(머물기로 취소되지 않았다) 사용자가 답할 것이 떠 있지 않다.
fn queued_close_may_run(quit_requested: bool, shutting_down: bool, same_attempt: bool, user_deciding: bool) -> bool {
    quit_requested && shutting_down && same_attempt && !user_deciding
}

static STATE: Mutex<Option<Quit>> = Mutex::new(None);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// ---- 감시 스레드: UI 스레드가 멈춰도 프로세스는 끝난다 ----

static REAPER_ARMED: AtomicBool = AtomicBool::new(false);
static REAPER_STARTED: AtomicBool = AtomicBool::new(false);
/// 사용자가 답할 질문(키체인 경고, 다운로드 확인)이 떠 있다. 모달 알림은 중첩 루프를 돌려 지켜보기가 멈출 수 있으므로 이때는 감시하지 않는다.
/// 바꿀 때는 `set_user_pending`을 쓴다(닫히면 끝내기 시계를 다시 센다).
static USER_PENDING: AtomicBool = AtomicBool::new(false);
/// 이탈 확인 창이 떠 있다(크로미움이 알려 왔거나 CDP 알림에 올랐다, 지켜보기가 `WATCH_MS`마다 고친다). 떠 있는 동안 루프가 끝나지 않을 때의 닫기와 강제 종료를 하지 않는다.
/// 바꿀 때는 `set_leave_prompt`를 쓴다.
static LEAVE_PROMPT: AtomicBool = AtomicBool::new(false);
/// UI 스레드가 지켜보기를 마지막으로 돈 때(프로세스가 켜진 뒤 밀리초).
static HEARTBEAT_MS: AtomicU64 = AtomicU64::new(0);
/// 메시지 루프를 끝내라고 했다(마지막 브라우저가 사라졌거나 강제로 끝냈다). 크롬 스타일 CEF에서는 그래도 루프가 바로 끝난다는 보장이 없다(위 설명).
static LOOP_ENDED: AtomicBool = AtomicBool::new(false);
/// 이번 끝내기에서 메시지 루프를 처음 끝내라고 한 때(프로세스가 켜진 뒤 밀리초, 0이면 아직).
static LOOP_END_AT_MS: AtomicU64 = AtomicU64::new(0);
/// 끝내기 시계를 마지막으로 다시 센 때(밀리초, 0이면 없음): 사용자가 답할 것이 닫혔다, 저장이 끝났다(`exit_clock_from`).
static CLOCK_RESTART_MS: AtomicU64 = AtomicU64::new(0);
/// 닫기 직전의 마지막 저장(닫은 탭 목록 복사, 작업공간)이 끝났다(`close_after_settle`). 세션 저장(`SESSION_SAVED`)과 함께 끝내기 시계의 조건이다.
/// 끝난 것이지 잘된 것이 아니다: 잘됐는지는 `FINAL_SAVES_FAILED`.
static FINAL_SAVES_DONE: AtomicBool = AtomicBool::new(false);
/// 닫기 직전의 마지막 저장 가운데 실패한 것이 있다(닫은 탭 목록을 복사하지 못했다, 작업공간을 쓰지 못했다). 그러면 실행 표지를 지우지 않는다:
/// 감시 스레드의 `_exit`(`reaper_step`)도, 메인 스레드의 정상 마무리(`marker_may_be_cleared`)도. 다음 실행은 비정상 종료로 알고 닫은 탭 목록을 건드리지 않는다
/// (복사본 없이 깨끗한 시작으로 보면 사용자가 닫은 탭까지 목록을 모두 지운다, `closedtabs::settle_at_clean_start`).
static FINAL_SAVES_FAILED: AtomicBool = AtomicBool::new(false);
/// 끝내기 시도의 차례(`reset_exit_clock`마다 올라간다). 감시 스레드가 쿠키를 기다리는 사이 취소(머물기)되고 새 끝내기가 시작돼도 옛 결정으로 끝내지 않게 한다.
static ATTEMPT: AtomicU64 = AtomicU64::new(0);
/// 메시지 루프가 실제로 끝나 `main`의 마무리(`shutdown`)가 시작된 때(밀리초, 0이면 아직). 프로세스마다 한 번이다.
static LOOP_RETURNED_AT_MS: AtomicU64 = AtomicU64::new(0);

/// 메시지 루프가 아직 돈다.
const LOOP_RUNNING: u8 = 0;
/// 메시지 루프가 끝나 `main`이 마무리를 맡았다(`claim_return`).
const LOOP_RETURNED: u8 = 1;
/// 감시 스레드가 프로세스를 끝내기로 정했다(`confirm_exit`): 곧 `_exit`한다. 바로 앞에서 물러설 일이 생기면 `LOOP_RUNNING`으로 되돌린다(`release_claim`).
const LOOP_EXITING: u8 = 2;
/// 감시 스레드가 끝내기로 했지만 아직 잠정이다(`claim_exit`): 쿠키 쓰기를 기다린다. 그 사이 루프가 끝나면 메인 스레드가 가져가 평소의 마무리를 하고(`claim_return`),
/// 이탈 확인 창이 뜨거나 끝내기가 취소되면 감시 스레드가 `LOOP_RUNNING`으로 되돌린다.
const LOOP_CLAIMED: u8 = 3;
/// 메시지 루프의 끝을 누가 맡았는가. 메인 스레드와 감시 스레드 가운데 한쪽만 이긴다: 감시 스레드가 "아직 안 끝났다"고 본 직후
/// 루프가 끝나 마무리가 시작됐는데 감시 스레드가 그 마무리 도중에 `_exit`하는 일이 없다.
static LOOP_STATE: AtomicU8 = AtomicU8::new(LOOP_RUNNING);

/// 메인 스레드: 루프가 끝났으니 마무리를 맡는다. 감시 스레드가 잠정적으로 끝내기로 한 것(쿠키를 기다린다)은 가져온다: 메인 스레드가 이긴다.
/// 감시 스레드가 끝내기를 정했으면(`LOOP_EXITING`) 거짓: 감시 스레드가 곧 끝내거나 물러선다(`loop_returned`가 다시 해 본다).
fn claim_return(state: &AtomicU8) -> bool {
    [LOOP_RUNNING, LOOP_CLAIMED].into_iter().any(|from| state.compare_exchange(from, LOOP_RETURNED, Ordering::SeqCst, Ordering::SeqCst).is_ok())
}

/// 감시 스레드: 루프가 돌고 있는 프로세스를 잠정적으로 끝내기로 한다. 루프가 먼저 끝나 마무리가 시작됐으면 거짓(그때는 마무리 시계로 바꾼다).
fn claim_exit(state: &AtomicU8) -> bool {
    state.compare_exchange(LOOP_RUNNING, LOOP_CLAIMED, Ordering::SeqCst, Ordering::SeqCst).is_ok()
}

/// 감시 스레드: 잠정적인 결정을 확정한다. 그 사이 메인 스레드가 가져갔으면 거짓.
fn confirm_exit(state: &AtomicU8) -> bool {
    state.compare_exchange(LOOP_CLAIMED, LOOP_EXITING, Ordering::SeqCst, Ordering::SeqCst).is_ok()
}

/// 감시 스레드: 물러선다(`from`에서 `LOOP_RUNNING`으로). 메인 스레드가 이미 가져갔으면 거짓.
fn release_claim(state: &AtomicU8, from: u8) -> bool {
    state.compare_exchange(from, LOOP_RUNNING, Ordering::SeqCst, Ordering::SeqCst).is_ok()
}

/// 잠정적으로 끝내기로 한 것을 확정하는 결과(`confirm_exit_now`).
#[derive(Debug, PartialEq, Eq)]
enum Claim {
    /// 끝낸다(`LOOP_EXITING`).
    Exit,
    /// 물러섰다(`LOOP_RUNNING`): 이탈 확인 창이 떴거나 끝내기가 취소됐다.
    StoodDown,
    /// 메인 스레드가 루프에서 돌아와 마무리를 맡았다.
    MainTookOver,
}

/// 쿠키를 기다린 뒤 `_exit` 바로 앞: 물러설 일(`stand_down`)이 없으면 확정하고, 확정한 바로 뒤에 한 번 더 본다(확정과 보기 사이에 확인 창이 떴으면 되돌린다).
fn confirm_exit_now(state: &AtomicU8, stand_down: impl Fn() -> bool) -> Claim {
    if stand_down() {
        return if release_claim(state, LOOP_CLAIMED) { Claim::StoodDown } else { Claim::MainTookOver };
    }
    if !confirm_exit(state) {
        return Claim::MainTookOver;
    }
    if stand_down() {
        // `LOOP_EXITING`은 감시 스레드만 바꾼다: 메인 스레드는 그동안 기다린다(`loop_returned`)
        release_claim(state, LOOP_EXITING);
        return Claim::StoodDown;
    }
    Claim::Exit
}

/// 감시 스레드가 쿠키를 기다린 결과(`wait_while_claimed`).
#[derive(Debug, PartialEq, Eq)]
enum Waited {
    /// 답이 왔다: 다 썼는가(실패했으면 거짓).
    Answered(bool),
    /// 답이 `COOKIE_FLUSH_WAIT_MS` 안에 오지 않았다.
    TimedOut,
    /// 이탈 확인 창이 떴거나 끝내기가 취소됐다: 물러서야 한다.
    StandDown,
    /// 메인 스레드가 루프에서 돌아와 마무리를 맡았다.
    MainTookOver,
}

/// 잠정적으로 끝내기로 한 채(`LOOP_CLAIMED`) 쿠키를 다 썼다는 답(`outcome`)을 `limit_ms`까지 기다린다. 기다리는 동안 메인 스레드가 가져가거나 물러설 일이 생기면 바로 그친다.
fn wait_while_claimed(state: &AtomicU8, limit_ms: u64, outcome: impl Fn() -> Option<bool>, stand_down: impl Fn() -> bool) -> Waited {
    let end = now_ms() + limit_ms;
    loop {
        if state.load(Ordering::SeqCst) != LOOP_CLAIMED {
            return Waited::MainTookOver;
        }
        if stand_down() {
            return Waited::StandDown;
        }
        if let Some(ok) = outcome() {
            return Waited::Answered(ok);
        }
        if now_ms() >= end {
            return Waited::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 감시 스레드가 물러설지 볼 때의 상태.
#[derive(Clone, Copy, Debug)]
struct Standing {
    /// 같은 끝내기 시도가 이어진다(감시가 켜져 있고 `ATTEMPT`가 같다).
    same_attempt: bool,
    quit_requested: bool,
    /// 사용자가 답할 질문이 떠 있다.
    user_pending: bool,
    /// 이탈 확인 창이 떠 있다.
    leave_prompt: bool,
}

/// 감시 스레드가 루프가 도는 프로세스를 끝내려다(정하기 전, 쿠키를 기다리는 동안, `_exit` 바로 앞) 물러서야 하는가: 끝내기가 취소됐거나(머물기, 새 시도),
/// 사용자가 답할 질문이 떴거나, 이탈 확인 창이 떠 있다. 다만 UI 스레드가 멈춰 끝내는 것(`UiSilent`, `SaveStuck`)은 끝내기로 할 때(`prompt_at_claim`) 이미 떠 있던
/// 확인 창은 기다리지 않는다(멈춘 UI 스레드는 답을 처리할 수 없다, `reaper_step`): 그 뒤에 새로 뜬 확인 창만 물러설 까닭이다(UI 스레드가 살아 있다는 뜻이다).
fn stands_down(cause: Cause, prompt_at_claim: bool, s: Standing) -> bool {
    !s.same_attempt || !s.quit_requested || s.user_pending || (s.leave_prompt && (cause == Cause::LoopNotEnding || !prompt_at_claim))
}

fn standing_now(attempt: u64) -> Standing {
    Standing {
        same_attempt: REAPER_ARMED.load(Ordering::SeqCst) && ATTEMPT.load(Ordering::SeqCst) == attempt,
        quit_requested: crate::handler::quit_requested(),
        user_pending: USER_PENDING.load(Ordering::SeqCst),
        leave_prompt: LEAVE_PROMPT.load(Ordering::SeqCst),
    }
}

/// 쿠키 저장소를 디스크에 쓰라고 한 상태(`COOKIE_FLUSH`의 아래 2비트).
const FLUSH_NONE: u64 = 0;
const FLUSH_ASKED: u64 = 1;
const FLUSH_DONE: u64 = 2;
const FLUSH_FAILED: u64 = 3;
/// 쿠키 쓰기 부탁의 차례(위 비트)와 상태(아래 2비트, `FLUSH_*`). 차례는 끝내기 시도마다(`reset_exit_clock`), 감시 스레드가 끝내기 직전에 새로 부탁할 때마다 올라간다:
/// 늦게 온 앞 부탁의 답이나 취소된 시도의 답이 뒤 부탁을 끝난 것으로 적지 않는다.
static COOKIE_FLUSH: AtomicU64 = AtomicU64::new(0);

fn flush_word(seq: u64, state: u64) -> u64 {
    (seq << 2) | state
}

/// (차례, 상태)
fn flush_parts(word: u64) -> (u64, u64) {
    (word >> 2, word & 3)
}

/// 새 차례를 연다(아직 부탁하지 않았다).
fn flush_new_round(w: &AtomicU64) {
    let _ = w.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(flush_word(flush_parts(v).0 + 1, FLUSH_NONE)));
}

/// 쓰기를 부탁할 차례를 받는다. `fresh`면 늘 새 차례로(앞서 부탁해 답까지 받았어도: 그 뒤에 바뀐 쿠키도 담기게), 아니면 이번 차례에 아직 부탁하지 않았을 때만.
fn flush_take(w: &AtomicU64, fresh: bool) -> Option<u64> {
    if fresh {
        let prev = w.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(flush_word(flush_parts(v).0 + 1, FLUSH_ASKED))).unwrap_or_else(|v| v);
        return Some(flush_parts(prev).0 + 1);
    }
    let cur = w.load(Ordering::SeqCst);
    let (seq, state) = flush_parts(cur);
    (state == FLUSH_NONE && w.compare_exchange(cur, flush_word(seq, FLUSH_ASKED), Ordering::SeqCst, Ordering::SeqCst).is_ok()).then_some(seq)
}

/// 차례 `seq`의 답을 적는다(그 차례가 아직 부탁한 상태일 때만). 적었으면 참.
fn flush_answer(w: &AtomicU64, seq: u64, ok: bool) -> bool {
    let to = flush_word(seq, if ok { FLUSH_DONE } else { FLUSH_FAILED });
    w.compare_exchange(flush_word(seq, FLUSH_ASKED), to, Ordering::SeqCst, Ordering::SeqCst).is_ok()
}

/// 차례 `seq`의 결과: 아직이면 None, 다 썼으면 참, 실패했거나 그 뒤에 새 차례가 열렸으면 거짓.
fn flush_outcome(w: &AtomicU64, seq: u64) -> Option<bool> {
    let (cur, state) = flush_parts(w.load(Ordering::SeqCst));
    if cur != seq {
        return Some(false);
    }
    match state {
        FLUSH_ASKED => None,
        FLUSH_DONE => Some(true),
        _ => Some(false),
    }
}

/// 끝내기 시계를 지금부터 다시 센다(UI 스레드의 침묵도).
fn restart_clock() {
    let now = now_ms().max(1);
    CLOCK_RESTART_MS.store(now, Ordering::SeqCst);
    HEARTBEAT_MS.store(now, Ordering::SeqCst);
}

/// 사용자가 답할 것(질문, 이탈 확인 창)의 표지를 바꾼다. 닫힐 때는 새 시계를 먼저 적고(`restart`) 그다음에 내린다: 감시 스레드는 표지를 먼저 읽고 시계를 읽으므로
/// (`reaper_tick`) 내려간 표지를 봤으면 새 시계도 본다. 예전에는 표지를 먼저 내려, 그 사이에 읽은 감시 스레드가 "확인 창 없음 + 지난 시계"로 프로세스를 끝낼 수 있었다.
/// 표지는 UI 스레드만 바꾼다.
fn set_flag(flag: &AtomicBool, on: bool, restart: impl FnOnce()) {
    if on {
        flag.store(true, Ordering::SeqCst);
    } else if flag.load(Ordering::SeqCst) {
        restart();
        flag.store(false, Ordering::SeqCst);
    }
}

/// 사용자가 답할 질문이 떠 있는가를 바꾼다. 닫히면 끝내기 시계를 다시 센다.
fn set_user_pending(pending: bool) {
    set_flag(&USER_PENDING, pending, restart_clock);
}

/// 이탈 확인 창이 떠 있는가를 바꾼다. 닫히면 끝내기 시계를 다시 센다.
fn set_leave_prompt(open: bool) {
    set_flag(&LEAVE_PROMPT, open, restart_clock);
}

/// 마지막 저장이 모두 끝났는가: 세션 저장, 닫기 직전의 저장(닫은 탭 목록, 작업공간), 도는 저장 없음.
fn saves_done() -> bool {
    SESSION_SAVED.load(Ordering::SeqCst) && FINAL_SAVES_DONE.load(Ordering::SeqCst) && SAVING.load(Ordering::SeqCst) == 0
}

/// 끝내기 시계가 돈 시간(밀리초, 돌지 않으면 None, `exit_clock_from`).
fn exit_clock(now: u64) -> Option<u64> {
    // 저장 표지를 시계보다 먼저 읽는다: 저장이 끝나는 쪽은 새 시계를 먼저 적고 표지를 바꾼다(`SaveGuard`, `close_after_settle`)
    let done = saves_done();
    exit_clock_from(LOOP_END_AT_MS.load(Ordering::SeqCst), CLOCK_RESTART_MS.load(Ordering::SeqCst), done).map(|from| now.saturating_sub(from))
}

/// 마지막 저장(작업공간, 세션)이 지금 몇 개 돌고 있는가. 0보다 크면 감시 스레드가 프로세스를 끝내지 않는다: 저장은 UI 스레드에서 동기로 돌 수도 있어(작업공간)
/// 그 사이 지켜보기가 돌지 못하는데, 이때 끝내 버리면 저장이 반쯤 쓰인 채 끊긴다.
static SAVING: AtomicUsize = AtomicUsize::new(0);
/// 저장이 0개에서 1개로 시작된 때(프로세스가 켜진 뒤 밀리초).
static SAVING_SINCE_MS: AtomicU64 = AtomicU64::new(0);
/// 끝내기에서 세션의 마지막 저장이 끝났다(`Controller::begin_quit`이 돌아왔다). 감시 스레드가 실행 표지를 지워도 되는 조건이다.
static SESSION_SAVED: AtomicBool = AtomicBool::new(false);

/// 마지막 저장이 도는 동안 쥐는 표지. 쥐고 있는 동안 감시 스레드는 UI 스레드의 침묵을 세지 않고, 놓는 순간 지켜보기를 마지막으로 돈 때와
/// 끝내기 시계를 지금으로 고친다(저장이 끝난 뒤부터 센다).
struct SaveGuard;

impl SaveGuard {
    fn new() -> Self {
        if SAVING.fetch_add(1, Ordering::SeqCst) == 0 {
            SAVING_SINCE_MS.store(now_ms(), Ordering::SeqCst);
        }
        SaveGuard
    }
}

impl Drop for SaveGuard {
    fn drop(&mut self) {
        restart_clock();
        SAVING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 감시 스레드가 프로세스를 끝내는 까닭(흔적에 남긴다).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// UI 스레드가 지켜보기를 돌지 못한다(멈췄다).
    UiSilent,
    /// 마지막 저장이 끝나지 않는다(멈춘 디스크).
    SaveStuck,
    /// 메시지 루프를 끝내라고 했는데 크로미움이 루프를 끝내지 않는다(우리 탭 밖의 무엇이 붙들고 있다).
    LoopNotEnding,
    /// 루프는 끝났는데 마무리(`CefShutdown`)가 끝나지 않는다.
    ShutdownStuck,
}

/// 감시 스레드가 한 번 깨어났을 때 할 일.
#[derive(Debug, PartialEq, Eq)]
enum Reaper {
    Wait,
    /// 프로세스를 끝낸다. `saved`면 마지막 저장(세션, 닫기 직전의 저장)이 모두 끝났다: 쿠키까지 다 썼으면 정상 종료로 친다(실행 표지를 지운다, `clears_marker`).
    /// 아니면 실행 표지를 남긴다(다음 실행이 비정상 종료로 알고 복원을 안내한다).
    Exit { saved: bool, cause: Cause },
}

/// 감시 스레드가 보는 시계. 시간은 모두 밀리초.
#[derive(Clone, Copy, Debug, Default)]
struct Clock {
    /// UI 스레드가 지켜보기를 돌지 못한 시간.
    silent: u64,
    /// 끝내기 시계가 돈 시간(`exit_clock_from`: 루프를 끝내라고 했고 마지막 저장이 끝난 뒤, 사용자가 답할 것이 닫힐 때마다 다시 센다). 돌지 않으면 None.
    since_loop_end: Option<u64>,
    /// 메시지 루프가 실제로 끝나 마무리가 시작된 뒤 지난 시간(아직 아니면 None).
    since_loop_return: Option<u64>,
    /// 마지막 저장이 도는 중이면 그것이 시작된 지 지난 시간.
    saving_for: Option<u64>,
    /// 세션의 마지막 저장이 끝났다.
    session_saved: bool,
    /// 닫기 직전의 마지막 저장(닫은 탭 목록 복사, 작업공간)이 끝났다.
    final_saved: bool,
    /// 닫기 직전의 마지막 저장 가운데 실패한 것이 있다(`FINAL_SAVES_FAILED`). 그러면 표지를 지우지 않는다.
    final_failed: bool,
    /// 이탈 확인 창이 떠 있다.
    leave_prompt: bool,
}

fn reaper_step(c: &Clock) -> Reaper {
    // 루프가 도는 동안 끝내면 마무리(`CefShutdown`)가 돌지 않는다: 우리 저장이 모두 끝났고 잘됐어야 정상 종료로 칠 수 있다
    let exit = |cause| Reaper::Exit { saved: c.session_saved && c.final_saved && !c.final_failed, cause };
    if let Some(saving) = c.saving_for {
        // 저장이 도는 동안은 무엇이든 끝내지 않는다. 저장이 멈춘 디스크에 걸려 끝나지 않을 때만 끝내는데, 저장이 끝나지 않았으니 표지는 남긴다
        if saving < SAVE_LIMIT_MS {
            return Reaper::Wait;
        }
        // 루프가 이미 끝나 마무리가 도는 중이면 마무리에도 제 시간(`SHUTDOWN_LIMIT_MS`)을 주고, 그것마저 넘기면 끝낸다. 예전에는 저장이 도는 동안 마무리 시계를 보지 않았고
        // 저장 멈춤으로 끝내는 것은 루프가 돌 때만 할 수 있어, 마무리와 저장이 함께 멈추면 프로세스가 영영 끝나지 않았다
        return match c.since_loop_return {
            Some(since) if since < SHUTDOWN_LIMIT_MS => Reaper::Wait,
            _ => Reaper::Exit { saved: false, cause: Cause::SaveStuck },
        };
    }
    // 루프가 끝난 뒤의 마무리(캐시·쿠키를 디스크에 쓰고 헬퍼를 끝낸다)는 오래 걸릴 수 있다. 끝난 때부터 센다
    if let Some(since) = c.since_loop_return {
        return if since >= SHUTDOWN_LIMIT_MS { Reaper::Exit { saved: c.session_saved && !c.final_failed, cause: Cause::ShutdownStuck } } else { Reaper::Wait };
    }
    // 루프를 끝내라고 했고 저장도 끝났다: UI 스레드가 살아 지켜보기를 계속 돌아도(크로미움이 루프를 붙들고 있다) 그때부터 세어 끝낸다.
    // 예전에는 UI 스레드의 침묵만 세어, 루프가 끝나지 않고 돌기만 하면 영영 끝내지 않았다. 이탈 확인 창이 떠 있으면 사용자의 답을 기다린다
    if !c.leave_prompt && c.since_loop_end.is_some_and(|since| since >= LOOP_RETURN_LIMIT_MS) {
        return exit(Cause::LoopNotEnding);
    }
    if c.silent >= HEARTBEAT_LIMIT_MS { exit(Cause::UiSilent) } else { Reaper::Wait }
}

/// 감시 스레드가 끝내며 실행 표지를 지워도 되는가. 루프가 끝난 뒤의 마무리가 멈춘 것이면 우리 저장은 끝났고 쿠키는 마무리가 쓰던 중이다(세션 저장만 본다).
/// 루프가 도는 채로 끝내면 마무리가 쿠키를 쓰지 않으므로, 쿠키를 다 썼다는 답까지 받아야 한다.
fn clears_marker(saved: bool, cause: Cause, cookies: bool) -> bool {
    saved && (cause == Cause::ShutdownStuck || cookies)
}

/// 프로세스를 끝내며 흔적에 남기는 말.
fn reaper_message(cause: Cause, c: &Clock, saved: bool, cookies: bool, cleared: bool) -> String {
    let head = match cause {
        Cause::UiSilent => format!("quit: the UI thread has not run the quit watch for {} ms (saving {:?})", c.silent, c.saving_for),
        Cause::SaveStuck => format!(
            "quit: a final save did not finish within {SAVE_LIMIT_MS} ms (saving {:?} ms, UI thread silent {} ms, message loop ended {:?} ms ago)",
            c.saving_for, c.silent, c.since_loop_return
        ),
        Cause::LoopNotEnding => format!(
            "quit: Chromium did not end the message loop within {LOOP_RETURN_LIMIT_MS} ms after it was asked to and the final saves finished (something outside the tabs keeps it running)"
        ),
        Cause::ShutdownStuck => format!("quit: Chromium's shutdown did not finish within {SHUTDOWN_LIMIT_MS} ms after the message loop ended"),
    };
    format!("{head}; ending the process, session saved {saved}, cookies written {cookies}, run marker cleared {cleared}")
}

/// 감시 스레드가 프로세스를 끝내기 직전에 부를 함수(정상으로 끝났다는 표지를 지우는 일 등). 사용자가 끝내려 한 것이고 세션도 저장됐을 때만 부른다(`reaper_step`).
static BEFORE_HARD_EXIT: OnceLock<fn()> = OnceLock::new();

/// 감시 스레드가 프로세스를 끝내기 직전에 부를 함수를 정한다(처음 한 번만 먹는다).
#[allow(dead_code)]
pub fn before_hard_exit(f: fn()) {
    let _ = BEFORE_HARD_EXIT.set(f);
}

/// 끝내는 중에 메시지 루프를 끝낸다고 알린다. 감시 스레드가 이때부터 루프가 끝나기를 기다리는 시간을 센다.
fn loop_ending() {
    HEARTBEAT_MS.store(now_ms(), Ordering::SeqCst);
    if !LOOP_ENDED.swap(true, Ordering::SeqCst) {
        // 0은 "아직"이라 1 이상으로 적는다
        LOOP_END_AT_MS.store(now_ms().max(1), Ordering::SeqCst);
    }
}

/// 끝내는 중에 메시지 루프를 끝낸다(`Handler`가 마지막 브라우저를 지킨 뒤, 지켜보기가 강제로 닫아도 남을 때 부른다).
/// 크롬 스타일 CEF에서 `quit_message_loop`는 CEF의 keep-alive만 놓는다: 크로미움이 다른 것에 붙들려 루프를 끝내지 않으면 지켜보기와 감시 스레드가 마무리한다.
pub fn end_message_loop() {
    // 끝내기가 아직 마지막 저장을 하기 전이면 미룬다(`loop_end_must_wait`): 저장을 마친 뒤 `close_after_settle`이 이어서 끝낸다
    if loop_end_must_wait(in_progress(), FINAL_SAVES_DONE.load(Ordering::SeqCst)) {
        if !LOOP_END_DEFERRED.swap(true, Ordering::SeqCst) {
            note("quit: the last tab closed before the final saves; the message loop ends after them");
        }
        return;
    }
    loop_ending();
    // 시험 전용: 크로미움이 우리 탭 밖의 무엇에 붙들려 루프를 끝내지 않는 경우를 흉내 낸다(CEF의 keep-alive를 놓지 않으면 같은 모양이 된다). 릴리스는 늘 거짓
    if crate::testenv::quit_holds_loop() {
        note("quit: test switch holds the message loop open");
        return;
    }
    // 크로미움의 `AppController`가 만들어졌는지 흔적에 남긴다(만들어졌으면 앱 델리게이트가 그것이다). 클래스 이름만 적는다
    note(format!("quit: asking Chromium to end the message loop (app delegate {})", crate::mac::app_delegate_class()));
    quit_message_loop();
    // 크로미움의 `AppController`가 메뉴 검사 중에 만들어졌으면 그것도 keep-alive를 쥐고 있다(`mac::release_chrome_app_controller`).
    // 핸들러를 잠근 채 불리므로(`browser_destroyed`) 놓는 것은 따로 미룬다: 놓으면 크로미움이 그 자리에서 종료 절차(`Unpin`)를 돌린다
    if !CHROME_HOLD_RELEASED.swap(true, Ordering::SeqCst) {
        post(ReleaseChromeHold::new(()));
    }
}

/// 끝내기가 마지막 저장을 하기 전에 루프를 끝내라는 요청이 와서 미뤘다(`end_message_loop`). 끝내기 시도마다 처음으로 돌린다(`reset_exit_clock`).
static LOOP_END_DEFERRED: AtomicBool = AtomicBool::new(false);

/// 미뤄 둔 루프 끝내기를 따른다(`close_after_settle`, 마지막 저장을 마친 뒤). 미룬 것은 마지막 탭이 사라질 때라 핸들러는 이미 닫는 중으로 표시돼 있고
/// `close_everything_now`는 아무것도 하지 않는다: 그 사이 새로 열린 탭이 있으면 그것을 닫고(마지막 탭이 사라질 때 루프가 끝난다), 없으면 지금 끝낸다.
fn resume_loop_end() {
    if !LOOP_END_DEFERRED.swap(false, Ordering::SeqCst) {
        return;
    }
    let Some(handler) = Handler::instance() else { return end_message_loop() };
    let mut h = handler.lock().expect("Failed to lock Handler");
    if h.browsers().is_empty() {
        drop(h);
        note("quit: the final saves are done; ending the message loop the last tab asked for");
        end_message_loop();
    } else {
        note(format!("quit: the final saves are done; {} tab(s) opened since the last tab closed, closing them", h.browsers().len()));
        h.close_all_browsers(false);
    }
}

/// 이 프로세스에서 크로미움 `AppController`의 keep-alive를 놓으라고 이미 했는가(로그를 한 번만 남긴다).
static CHROME_HOLD_RELEASED: AtomicBool = AtomicBool::new(false);

wrap_task! {
    struct ReleaseChromeHold {
        _marker: (),
    }

    impl Task {
        fn execute(&self) {
            note(crate::mac::release_chrome_app_controller());
        }
    }
}

/// 메시지 루프가 끝났다(`main`이 `run_message_loop` 바로 뒤에 부른다). 이제부터는 마무리(`shutdown`)가 돌고 지켜보기는 쉰다.
/// 감시 스레드가 쿠키 쓰기를 기다리며 잠정적으로 끝내기로 한 것이면(`LOOP_CLAIMED`) 메인 스레드가 가져와 평소의 마무리를 하고, 감시 스레드는 물러선다.
/// 감시 스레드가 끝내기를 정했다면(`LOOP_EXITING`, `_exit` 바로 앞) 마무리를 시작하지 않고 기다린다: 감시 스레드가 곧 끝내거나, 물러서면 그때 가져온다.
pub fn loop_returned() {
    LOOP_RETURNED_AT_MS.store(now_ms().max(1), Ordering::SeqCst);
    let mut told = false;
    while !claim_return(&LOOP_STATE) {
        if !told {
            crate::quitlog::line("quit: the message loop ended while the watchdog was ending the process; waiting before starting the shutdown");
            told = true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if told {
        crate::quitlog::line("quit: the watchdog stood down; starting the shutdown");
    }
    if crate::handler::quit_requested() {
        crate::quitlog::line("quit: the message loop ended; shutting Chromium down");
    }
}

fn now_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// `at`(밀리초, 0이면 아직)부터 `now`까지 지난 시간.
fn since(at: &AtomicU64, now: u64) -> Option<u64> {
    let at = at.load(Ordering::SeqCst);
    (at != 0).then(|| now.saturating_sub(at))
}

/// 끝내기가 시작됐다: 감시 스레드를 켠다(처음 한 번 만들고, 이후는 켜고 끄기만 한다).
fn arm_reaper() {
    HEARTBEAT_MS.store(now_ms(), Ordering::SeqCst);
    reset_exit_clock();
    REAPER_ARMED.store(true, Ordering::SeqCst);
    if REAPER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("quit-reaper".into()).spawn(|| {
        loop {
            std::thread::sleep(Duration::from_millis(500));
            reaper_tick();
        }
    });
    if spawned.is_err() {
        REAPER_STARTED.store(false, Ordering::SeqCst);
    }
}

/// 이번 끝내기의 끝내기 시계와 그 조건을 처음으로 돌린다(끝내기를 시작할 때, 취소될 때).
fn reset_exit_clock() {
    LOOP_ENDED.store(false, Ordering::SeqCst);
    LOOP_END_AT_MS.store(0, Ordering::SeqCst);
    CLOCK_RESTART_MS.store(0, Ordering::SeqCst);
    FINAL_SAVES_DONE.store(false, Ordering::SeqCst);
    FINAL_SAVES_FAILED.store(false, Ordering::SeqCst);
    LOOP_END_DEFERRED.store(false, Ordering::SeqCst);
    LEAVE_PROMPT.store(false, Ordering::SeqCst);
    ATTEMPT.fetch_add(1, Ordering::SeqCst);
    flush_new_round(&COOKIE_FLUSH);
}

/// 메인 스레드가 마무리(`CefShutdown`)를 마친 뒤 실행 표지를 지워도 되는가(`main`). 닫기 직전의 저장이 실패했으면 거짓이고 그 까닭을 남긴다.
pub fn marker_may_be_cleared() -> bool {
    if FINAL_SAVES_FAILED.load(Ordering::SeqCst) {
        crate::quitlog::line("quit: a final save before closing failed (closed-tab list copy or workspaces); the run marker stays");
        tabripple_core::trace::log("exit marker: kept because a final save before closing failed");
        return false;
    }
    true
}

/// 감시 스레드가 한 번 깨어났다(500ms마다).
fn reaper_tick() {
    if !REAPER_ARMED.load(Ordering::SeqCst) || USER_PENDING.load(Ordering::SeqCst) || !crate::handler::quit_requested() {
        return;
    }
    // 이번 끝내기의 번호를 시계보다 먼저 읽는다: 그 사이 취소되고 새 끝내기가 시작됐으면 아래의 같은 끝내기인가 확인(`standing_now`)이 걸러 낸다
    let attempt = ATTEMPT.load(Ordering::SeqCst);
    let now = now_ms();
    // 표지(이탈 확인 창, 저장)를 시계보다 먼저 읽는다: 표지를 내리는 쪽은 새 시계를 먼저 적고 내리므로(`set_flag`, `SaveGuard`, `close_after_settle`)
    // 내려간 표지를 봤으면 새 시계도 본다
    let leave_prompt = LEAVE_PROMPT.load(Ordering::SeqCst);
    let saving_for = (SAVING.load(Ordering::SeqCst) > 0).then(|| now.saturating_sub(SAVING_SINCE_MS.load(Ordering::SeqCst)));
    let final_saved = FINAL_SAVES_DONE.load(Ordering::SeqCst);
    let clock = Clock {
        silent: now.saturating_sub(HEARTBEAT_MS.load(Ordering::SeqCst)),
        since_loop_end: exit_clock(now),
        // 메인 스레드는 `LOOP_RETURNED_AT_MS`를 적은 뒤에 상태를 바꾼다
        since_loop_return: (LOOP_STATE.load(Ordering::SeqCst) == LOOP_RETURNED).then(|| since(&LOOP_RETURNED_AT_MS, now).unwrap_or(0)),
        saving_for,
        session_saved: SESSION_SAVED.load(Ordering::SeqCst),
        final_saved,
        // 실패 표지는 끝남 표지보다 먼저 적힌다(`close_after_settle`)
        final_failed: FINAL_SAVES_FAILED.load(Ordering::SeqCst),
        leave_prompt,
    };
    let Reaper::Exit { saved, cause } = reaper_step(&clock) else { return };
    // 루프가 이미 끝나 마무리가 도는데 끝나지 않는다(마무리가 멈췄거나 저장까지 멈췄다): 메인 스레드는 더 다투지 않으니 바로 끝낸다. 쿠키는 마무리가 쓰던 중이다
    if clock.since_loop_return.is_some() {
        let cookies = flush_parts(COOKIE_FLUSH.load(Ordering::SeqCst)).1 == FLUSH_DONE;
        hard_exit(cause, &clock, saved, cookies);
    }
    // 루프가 도는 채로 끝낸다. 시계를 읽는 사이와 쿠키를 기다리는 동안, `_exit` 바로 앞에서 사용자가 답할 것이 떴거나 끝내기가 취소됐으면 끝내지 않는다
    let stand_down = || stands_down(cause, clock.leave_prompt, standing_now(attempt));
    if stand_down() {
        return;
    }
    // 루프가 바로 지금 끝나 마무리가 시작됐으면 그쪽이 이긴다: 다음부터 마무리 시계(`SHUTDOWN_LIMIT_MS`)로 센다
    if !claim_exit(&LOOP_STATE) {
        note("quit: the message loop ended just as the watchdog was about to end the process; waiting for Chromium's shutdown instead");
        return;
    }
    // 루프가 도는 채로 끝내면 마무리가 쿠키를 쓰지 않는다: 지금 새로 쓰라고 하고(지켜보기가 앞서 부탁한 쓰기 뒤에 바뀐 쿠키도 담기게) 다 썼다는 답을 조금 더 기다린다.
    // 그동안 결정은 잠정이다: 루프가 끝나면 메인 스레드가 가져가고, 확인 창이 뜨거나 취소되면 물러선다
    let seq = flush_cookies_fresh();
    let cookies = match wait_while_claimed(&LOOP_STATE, COOKIE_FLUSH_WAIT_MS, || flush_outcome(&COOKIE_FLUSH, seq), stand_down) {
        Waited::Answered(ok) => ok,
        Waited::TimedOut => {
            note(format!("quit: the cookie store did not confirm the write within {COOKIE_FLUSH_WAIT_MS} ms; the run marker stays"));
            false
        }
        Waited::StandDown => {
            if release_claim(&LOOP_STATE, LOOP_CLAIMED) {
                note("quit: a leave prompt or question opened, or the quit was cancelled, while the watchdog waited for the cookie write; not ending the process");
            } else {
                note("quit: the message loop ended while the watchdog waited for the cookie write; Chromium's shutdown takes over");
            }
            return;
        }
        Waited::MainTookOver => {
            note("quit: the message loop ended while the watchdog waited for the cookie write; Chromium's shutdown takes over");
            return;
        }
    };
    match confirm_exit_now(&LOOP_STATE, stand_down) {
        Claim::Exit => hard_exit(cause, &clock, saved, cookies),
        Claim::StoodDown => note("quit: a leave prompt or question opened, or the quit was cancelled, just before the watchdog ended the process; not ending it"),
        Claim::MainTookOver => note("quit: the message loop ended just before the watchdog ended the process; Chromium's shutdown takes over"),
    }
}

/// 감시 스레드가 프로세스를 끝낸다. 저장(세션, 닫기 직전의 저장, 쿠키)이 모두 끝나고 잘된 뒤라야 정상 종료로 친다(실행 표지를 지운다).
/// 아니면 표지를 남겨 다음 실행이 복원을 안내하게 한다.
fn hard_exit(cause: Cause, clock: &Clock, saved: bool, cookies: bool) -> ! {
    let cleared = clears_marker(saved, cause, cookies);
    note(reaper_message(cause, clock, saved, cookies, cleared));
    if let (true, Some(hook)) = (cleared, BEFORE_HARD_EXIT.get()) {
        hook();
    }
    // 소멸자를 돌리지 않고 곧바로 끝낸다
    // SAFETY: `_exit`은 프로세스를 즉시 끝낸다. 그 뒤 실행되는 코드가 없다.
    unsafe { libc::_exit(0) }
}

/// 끝내기가 취소됐다(머물기): 감시를 끄고 끝내기 시계를 모두 내리고, 닫기 직전에 복사해 둔 닫은 탭 목록이 있으면 버린다
/// (오래된 복사본이 다음 끝내기에서 그 뒤에 사용자가 닫은 것을 지우면 안 된다). 지켜보기와 미뤄 둔 닫기는 끝내기 상태가 없어진 것을 보고 그만둔다.
fn disarm_reaper() {
    REAPER_ARMED.store(false, Ordering::SeqCst);
    USER_PENDING.store(false, Ordering::SeqCst);
    reset_exit_clock();
    if let Some(profile) = crate::exitmark::profile() {
        crate::closedtabs::discard_baseline(profile);
    }
}

/// 단계 기록: 시험 로그(`trace`)와 제품의 끝내기 흔적(`quitlog`) 둘 다에 남긴다. 주소·제목은 넣지 않는다.
fn note(msg: impl AsRef<str>) {
    let msg = msg.as_ref();
    tabripple_core::trace::log(msg);
    crate::quitlog::line(msg);
}

/// 탭이 닫혔다(`Handler::browser_destroyed`): 끝내는 중이면 흔적에 남기고 일이 나아갔다고 적는다.
pub fn browser_gone(id: i32, left: usize) {
    // 브라우저가 닫히면 쥐고 있던 이탈 확인 콜백도 놓는다(`Handler::on_before_close`, UI 스레드)
    release_suppressed_unload(id);
    let mut g = state();
    if let Some(q) = g.as_mut() {
        q.progress = Instant::now();
        drop(g);
        crate::quitlog::line(&format!("quit: browser {id} is gone, {left} left"));
    }
}

fn state() -> std::sync::MutexGuard<'static, Option<Quit>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 끝내기 시도가 이어지는 중인가(시작했고 취소되지 않았다).
pub fn in_progress() -> bool {
    state().is_some()
}

/// 사용자가 앱을 끝내려 한다(`terminate:`, 메인 스레드). 이미 끝내는 중이면 지금 떠 있는 확인 창을 다시 앞으로 가져온다.
pub fn start() {
    // 마지막 창이 닫혀도 앱을 끝내지 않는 것이 평소다. 끝내는 중일 때만 마지막 브라우저가 사라지면 루프를 끝낸다(`Handler::browser_destroyed`)
    crate::handler::set_quit_requested(true);
    // 기본 창을 막아 사용자에게 보인 적 없는 이탈 확인은 "머물기"로 답해 둔다: 끝내기가 보이지 않는 창의 답을 기다리지 않게(처음 누른 것도 다시 누른 것도 같다)
    cancel_suppressed_unloads_for_quit();
    let Some(controller) = crate::engine::controller().cloned() else {
        // 컨트롤러가 없는 앱은 평범한 크롬처럼 닫는다
        close_everything_now();
        return;
    };
    let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    {
        let mut g = state();
        // 끝내는 중으로 남았지만 컨트롤러가 이미 취소를 알아챘다면(사용자가 "머물기"를 눌렀다) 옛 시도다: 새로 시작한다
        if g.is_some() && controller.is_shutting_down() {
            // 종료 키를 다시 눌렀다: 보이는 확인 창이 있으면 그 탭을 다시 앞으로 가져오고, 없으면 기다리는 시간을 줄여 서둘러 끝낸다
            if let Some(q) = g.as_mut() {
                q.hurry = true;
            }
            drop(g);
            crate::quitlog::line("quit: pressed again while quitting");
            post(Resurface::new(()));
            return;
        }
        // 이 앞의 시도가 취소됐다면 감시를 새로 건다
        let now = Instant::now();
        *g = Some(Quit { generation, stage: Stage::Planning, surfaced: None, revealed: None, opening: None, progress: now, left: None, forced: 0, hurry: false, stuck: false, downloads_asked: false, question_open: false, consent: Consent::default() });
    }
    crate::quitlog::begin("terminate");
    crate::keychain::reset_unwritten_answer();
    note(format!("quit: requested, {} browser(s) open", Handler::instance().map_or(0, |h| h.lock().expect("Failed to lock Handler").browsers().len())));
    // 마지막 저장(작업공간, 세션)은 감시 스레드를 켜기 전에 저장 중으로 표시한다: 저장이 끝나기 전에는 감시 스레드가 프로세스를 끝내지 않는다(`SaveGuard`)
    let session_save = SaveGuard::new();
    SESSION_SAVED.store(false, Ordering::SeqCst);
    arm_reaper();
    post_delayed(Watch::new(generation), WATCH_MS);
    // 에이전트 작업공간을 마지막으로 저장한다(Cmd+Q도 시스템 종료와 같다: 에이전트 탭이 닫히면 작업공간이 비어 보인다)
    // 실패해도 닫기 직전에 다시 저장한다(`close_after_settle`): 실행 표지를 남길지는 그 저장이 정한다
    let _ = save_workspaces_for_quit(true, true);
    crate::engine::spawn(async move {
        // 세션에 적을 탭 줄 자리·창 위치·탭 그룹·뒤로/앞으로 가기 기록을 끝내기 직전 값으로 읽어 둔 다음에 마지막 저장을 한다
        controller.refresh_for_quit(REFRESH_MS).await;
        let sync_budget = state().as_ref().filter(|q| q.generation == generation)
            .map(|q| sync_flush_budget(q.progress.elapsed(), q.hurry));
        if let Some(budget) = sync_budget {
            crate::sync_app::flush_on_quit(budget).await;
        }
        // 그 사이 종료가 취소됐거나 새 시도로 바뀌었으면 이 시도는 그만둔다(저장 표지는 이 함수가 끝나며 놓인다)
        if !matches!(state().as_ref(), Some(q) if q.generation == generation) {
            return;
        }
        // 열린 탭을 세션에 마지막으로 저장하고, 이어서 닫히는 탭은 세션에 남긴다. 에이전트 탭은 확인을 다 받은 뒤에 닫는다(취소될 수 있으므로)
        controller.begin_quit();
        SESSION_SAVED.store(true, Ordering::SeqCst);
        drop(session_save);
        note("quit: asking which tabs will ask to leave the page");
        let tabs = controller.unload_prompt_tabs(PROBE_MS).await;
        note(format!("quit: {} tab(s) will ask to leave the page", tabs.len()));
        post(Plan::new(generation, tabs));
    });
}

/// 끝내기의 마지막 작업공간 저장(UI 스레드, 동기). 저장이 도는 동안은 감시 스레드가 프로세스를 끝내지 않는다. `slow_for_test`가 참인 첫 저장만
/// 시험 스위치(`TABRIPPLE_TEST_QUIT_SAVE_DELAY_MS`)만큼 느려진다: 느린 디스크의 큰 작업공간처럼 지켜보기가 8초 넘게 돌지 못하게 하려는 것이다(릴리스는 늘 0).
/// 이번 끝내기 시도가 이탈 확인 창을 받으려고 닫아 본 탭(대상 id, `advance`). 닫기 직전의 작업공간 저장은 이 탭들만 되넣는다:
/// 그 사이 사용자나 에이전트가 닫은 작업공간 탭은 일부러 닫은 것이다.
static QUIT_CLOSED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 쓰다가 실패했으면 거짓(흔적에 남긴다). `first`는 이번 끝내기 시도의 첫 저장이다: 뒤의 저장은 그 사이 이탈 확인 창의 "나가기"로 닫힌 작업공간 탭을 남긴다.
fn save_workspaces_for_quit(first: bool, slow_for_test: bool) -> bool {
    let _saving = SaveGuard::new();
    if slow_for_test {
        std::thread::sleep(Duration::from_millis(crate::testenv::quit_save_delay_ms()));
    }
    let closed = {
        let mut c = QUIT_CLOSED.lock().unwrap_or_else(|e| e.into_inner());
        // 새 끝내기 시도의 첫 저장: 앞 시도(취소됐다)에서 닫아 본 탭은 잊는다
        if first {
            c.clear();
        }
        c.clone()
    };
    match crate::engine::save_workspaces_for_quit(first, &closed) {
        Ok(()) => true,
        Err(e) => {
            note(format!("quit: could not save the agent workspaces ({e})"));
            false
        }
    }
}

fn post(mut task: Task) {
    post_task(ThreadId::UI, Some(&mut task));
}

fn post_delayed(mut task: Task, ms: i64) {
    post_delayed_task(ThreadId::UI, Some(&mut task), ms);
}

/// 끝내기가 취소됐다: 끝내는 중이라는 표시를 내린다. 취소의 모든 길이 이 함수 하나로 되돌린다: 크로미움의 취소(`cancelTerminate:`),
/// 컨트롤러가 CDP로 알아챈 이탈 확인 창의 "머물기"(`watch`), 저장되지 않는 세션·다운로드 질문의 취소(`abort_for_unsaved`, `abort_for_downloads`).
pub fn cancelled() {
    // 지켜보기(`watch`)보다 먼저 올 수 있으므로 끝내는 중이었으면 여기서 같은 기록을 남긴다
    if state().take().is_some() {
        note("quit: cancelled at a leave prompt, nothing else is closed");
    }
    // 루프를 끝내라고 이미 했는가(아래 `disarm_reaper`가 지운다). 했으면 크로미움이 끝내는 중이라 되돌리지 않는다
    let loop_asked = LOOP_ENDED.load(Ordering::SeqCst);
    uncover_windows();
    // "⌘Q를 길게 누르기" 패널이 이 시도를 받았으면 그 패널이 투명하게 한 창을 다시 보인다(루프를 끝내라고 했으면 크로미움이 끝내는 중이라 그대로 둔다)
    if !loop_asked {
        crate::mac::restore_after_quit_panel();
    }
    disarm_reaper();
    crate::keychain::reset_quit_answer();
    crate::handler::set_quit_requested(false);
    resume_running(loop_asked);
    if !loop_asked {
        crate::crashprompt::offer();
    }
}

/// 끝내기가 취소된 뒤 앱이 평소처럼 돌게 되돌린다(`cancelled`). 끝내는 중에 "나가기"로 마지막 탭이 닫혔으면 핸들러가 닫는 중으로 표시돼 있다(`browser_destroyed`):
/// 그대로 두면 다음 Cmd+Q가 닫는 중의 지름길(`terminate:`)로 빠져 아무것도 닫지 않고 세션 저장만 다시 멈춘다. 그 표시를 내리고, 사용자 창이 하나도 남지 않았으면
/// 새 창을 연다: 사용자는 끝내지 않기로 했는데 창 없이 남으면 앱이 반쯤 끝난 것처럼 보인다.
fn resume_running(loop_asked: bool) {
    // 루프를 끝내라고 이미 했으면 크로미움이 끝내는 중이다: 되돌리지 않는다
    if loop_asked {
        return;
    }
    let Some(handler) = Handler::instance() else { return };
    let was_closing = {
        let mut h = handler.lock().expect("Failed to lock Handler");
        let was = h.is_closing();
        h.resume_after_cancelled_quit();
        was
    };
    if was_closing {
        note("quit: the last tab had closed during the cancelled quit; the app runs normally again");
    }
    crate::windows::reopen_after_cancelled_quit();
}

fn close_everything_now() {
    if let Some(handler) = Handler::instance() {
        let mut handler = handler.lock().expect("Failed to lock Handler");
        if !handler.is_closing() {
            handler.close_all_browsers(false);
        }
    }
}

wrap_task! {
    struct Plan {
        generation: u64,
        targets: Vec<String>,
    }

    impl Task {
        fn execute(&self) {
            // 그 사이 취소됐거나(머물기) 새 종료 시도로 바뀌었으면 아무것도 하지 않는다
            if !matches!(state().as_ref(), Some(q) if q.generation == self.generation && matches!(q.stage, Stage::Planning)) {
                return;
            }
            let ids: VecDeque<i32> = match Handler::instance() {
                Some(h) => h.lock().expect("Failed to lock Handler").browsers_of_targets(&self.targets).iter().map(|b| b.identifier()).collect(),
                None => VecDeque::new(),
            };
            if let Some(q) = state().as_mut() {
                q.stage = Stage::Prompting { queue: ids, current: None };
                q.progress = Instant::now();
            }
            // 지켜보기는 종료를 시작할 때 이미 걸려 있다(`start`)
            advance();
        }
    }
}

wrap_task! {
    struct Watch {
        generation: u64,
    }

    impl Task {
        fn execute(&self) {
            watch(self.generation);
        }
    }
}

wrap_task! {
    struct Resurface {
        _marker: (),
    }

    impl Task {
        fn execute(&self) {
            // 종료 키를 다시 눌렀다: 확인 창이 떠 있으면 그 탭을 다시 앞으로 가져온다
            if let Some(c) = crate::engine::controller() {
                if let Some(target) = c.open_unload_prompts().first() {
                    surface_target(target);
                }
            }
        }
    }
}

/// 다음 탭에 묻는다(닫지 않는다, `PROBE_URL`). 답("나가기"는 `probe_reached`, "머물기"는 컨트롤러의 취소)을 기다리고, 큐가 비면 나머지를 닫는다.
/// 탭을 닫기 전에 사용자가 답할 질문을 먼저 받는다(`questions_answered`): 질문의 답이 "종료"면 이 함수가 다시 불린다.
fn advance() {
    // 질문이 떠 있는 동안에는 아무것도 닫지 않는다: 답이 오면 `question_answered`가 다시 부른다
    if !matches!(state().as_ref(), Some(Quit { stage: Stage::Prompting { .. }, question_open: false, .. })) {
        return;
    }
    if !questions_answered() {
        return;
    }
    loop {
        let next = match state().as_mut() {
            Some(Quit { stage: Stage::Prompting { queue, current }, .. }) => {
                *current = None;
                queue.pop_front()
            }
            _ => return,
        };
        if let Some(q) = state().as_mut() {
            // 다음 탭으로 넘어간다: 일이 나아갔다
            q.progress = Instant::now();
        }
        let Some(id) = next else { return close_now() };
        let Some(browser) = Handler::instance().and_then(|h| h.lock().expect("Failed to lock Handler").browser(id)) else { continue };
        let Some(frame) = browser.main_frame() else { continue };
        // 앞으로 가져오지 않는다(확인 창을 요청하지 않는 처리기가 대부분이다, 위 설명). 묻는 탭이 보이지 않게 창을 먼저 덮는다
        cover_windows();
        // 사용자가 조종권을 쥔 작업공간의 탭인데 그 창이 숨어 있으면(덮는 화면을 닫았다) 직접 조작 화면으로 띄워 둔다: 숨은 창에 뜬 확인 창은 사용자가 볼 수 없다.
        // 사용자 탭처럼 앱을 활성화하거나 창을 앞으로 가져오지는 않는다(확인 창이 실제로 뜨면 `surface`가 한다)
        reveal_held_workspace(&browser);
        let Some(host) = browser.host() else { continue };
        // 탭은 그 창의 앞 탭으로 고른다(창이 덮여 있어 보이지 않는다). 뒤쪽 탭에서 뜬 확인 창은 크로미움이 사용자 답 없이 곧바로 "머물기"로 닫아 버리는 일이 있었다
        // (시험 실측: 앞으로 가져오지 않고 닫았더니 네 번 중 두 번 끝내기가 저절로 취소됐다. 예전처럼 탭을 먼저 고르면 그런 일이 없다)
        host.set_focus(1);
        // 끝내기가 닫는 탭으로 적는다: 사용자가 "나가기"를 누르면 닫기 단계에서 닫히고, 닫기 직전의 작업공간 저장이 그 탭을 남긴다(`save_workspaces_for_quit`)
        if let Some(target) = Handler::instance().and_then(|h| h.lock().expect("Failed to lock Handler").target_of(id)) {
            QUIT_CLOSED.lock().unwrap_or_else(|e| e.into_inner()).push(target);
        }
        // 닫지 않고 묻는다: 이동 전에 크로미움이 beforeunload를 돌린다. 확인 창이 뜨면 지켜보기가 그 탭을 앞으로 가져온다(`watch`).
        // 처리기가 창을 요청하지 않으면 이동이 곧 요청 처리기에 닿아 다음 탭으로 간다(`probe_reached`)
        frame.load_url(Some(&CefString::from(PROBE_URL)));
        note(format!("quit: waiting for the answer of tab {id}"));
        if let Some(q) = state().as_mut() {
            q.progress = Instant::now();
            if let Stage::Prompting { current, .. } = &mut q.stage {
                *current = Some(id);
            }
        }
        return;
    }
}

/// 확인 창이 뜰 거라던 탭이 창을 띄우지 않고 묻기 이동에 닿지도 않는다: 처리기가 응답하지 않거나 창이 끝내 뜨지 않는 탭이다.
/// "나가기"로 보고 다음 탭으로 간다. 이 탭의 묻기는 걸린 채로 남고, 닫기 단계가 평소처럼 닫는다(닫히지 않으면 강제로 닫는다).
fn skip_stalled_tab() {
    let id = match state().as_ref() {
        Some(Quit { stage: Stage::Prompting { current: Some(id), .. }, .. }) => *id,
        _ => return,
    };
    note(format!("quit: tab {id} showed no leave prompt and did not answer in time; treating it as left"));
    advance();
}

/// 요청 처리기가 주 프레임 이동을 받았다(`guard::GuardRequestHandler::on_before_browse`, UI 스레드). 묻기 주소면 true: 부른 쪽이 이 이동을 멈춘다(탭과 페이지는 그대로다).
/// 그 탭은 beforeunload를 지났다("나가기"를 눌렀거나 처리기가 창을 요청하지 않았다): 다음 탭으로 간다. 확인 창이 떠 있었으면 사용자의 "나가기"로 적는다(`Consent`).
/// 이 콜백은 `load_url` 안에서 바로 올 수 있으므로 다음 탭으로 가는 일은 작업으로 미룬다.
pub fn probe_reached(browser_id: i32, url: &str) -> bool {
    if !url.starts_with(PROBE_URL) {
        return false;
    }
    let target = Handler::instance().and_then(|h| h.try_lock().ok().and_then(|h| h.target_of(browser_id)));
    let (generation, answered) = {
        let mut g = state();
        let Some(q) = g.as_mut() else { return true };
        let answered = q.consent.probe_passed(browser_id);
        // 이 탭의 확인 창은 닫혔다: 확인 창이 떠 있다는 표시를 내린다(탭이 닫히지 않으므로 지켜보기가 대신 지우지 못한다). 걷었던 창은 지켜보기가 다시 덮는다
        if target.is_some() && q.opening == target {
            q.opening = None;
        }
        q.progress = Instant::now();
        (q.generation, answered)
    };
    note(format!("quit: tab {browser_id} may leave the page ({})", if answered { "the user chose to leave" } else { "no leave prompt" }));
    post(ProbeAnswered::new(generation, browser_id));
    true
}

wrap_task! {
    struct ProbeAnswered {
        generation: u64,
        browser_id: i32,
    }

    impl Task {
        fn execute(&self) {
            // 그 사이 취소됐거나 다른 탭으로 넘어갔으면(시간이 지나 넘겼다) 하지 않는다
            if matches!(state().as_ref(), Some(Quit { generation, stage: Stage::Prompting { current: Some(id), .. }, .. }) if *generation == self.generation && *id == self.browser_id) {
                advance();
            }
        }
    }
}

/// 탭의 주 프레임이 다른 문서로 바뀌었다(`handler::PermissionNavigation::on_load_start`, UI 스레드, 같은 문서 안의 이동은 오지 않는다).
/// 끝내는 중이면 그 탭이 앞 문서에서 받은 "나가기"를 잊는다: 새 문서의 확인 창은 사용자에게 보인다.
pub fn main_document_changed(browser_id: i32) {
    if let Some(q) = state().as_mut() {
        q.consent.document_changed(browser_id);
    }
}

/// 탭을 하나라도 닫기 전에 사용자가 답할 질문: 받는 중인 다운로드(크롬처럼), 키체인 키가 없어 저장되지 않는 세션, 쓰지 못한 마지막 세션.
/// 물을 것이 없거나 모두 "종료"로 답했으면 true. 물었거나 세션을 다시 써 보는 중이면 false: "종료"로 답하면(다시 쓰기가 끝나면) `advance`가 다시 불리고,
/// 취소하면 끝내기를 되돌린다. 탭을 닫은 뒤에 물으면 "다운로드 계속"·"취소"를 골라도 확인 창을 받으려고 닫은 탭은 돌아오지 않는다.
fn questions_answered() -> bool {
    // 사용자가 답할 질문이 뜨면 답이 올 때까지 시계를 멈춘다(답하면 `advance`가 다시 불린다). 질문이 없으면 곧바로 내린다
    set_user_pending(true);
    let downloads = crate::downloads::in_progress();
    // 다운로드는 이번 시도에 한 번만 묻는다("종료"로 답한 뒤에는 다시 묻지 않는다)
    if downloads > 0 && state().as_mut().is_some_and(|q| !std::mem::replace(&mut q.downloads_asked, true)) {
        note(format!("quit: {downloads} download(s) in progress, asking before quitting"));
        // 질문은 창에 붙은 시트로 뜬다: 덮어 둔 창을 걷는다(답이 "종료"면 닫기 직전에 다시 덮는다)
        uncover_windows();
        ask(|| {
            confirm_downloads(downloads);
            true
        });
        return false;
    }
    // A menu retry can publish the key before the closed merge reports its write result.
    // Don't pass both quit checks in that gap, or start a second keychain request.
    if crate::keychain::retrying() {
        set_question_open(true);
        if let Some(q) = state().as_ref() {
            post_delayed(UnlockPoll::new(q.generation, now_ms()), RETRY_POLL_MS);
        }
        return false;
    }
    // 키체인 키가 없어 이번 세션이 저장되지 않는다면 끝내기 전에 한 번 묻는다(`keychain.rs`). 질문은 창에 붙은 시트로 뜨므로 덮어 둔 창을 먼저 걷는다
    if crate::keychain::asks_before_quit() {
        uncover_windows();
    }
    if ask(|| crate::keychain::ask_before_quit(question_answered, abort_for_unsaved)) {
        return false;
    }
    // 끝내기를 시작한 순간의 세션을 쓰기 오류(디스크가 가득 찼다 등)로 쓰지 못했다면 한 번 더 써 보고, 그래도 안 되면 끝내기 전에 묻는다.
    // 묻지 않고 끝내면 다음 실행이 지난번에 쓴 세션을 되살려 마지막 변경이 경고 없이 빠진다. "종료"로 답하면 실행 표지를 남긴다(`close_after_settle`)
    if ask_if_session_unwritten() {
        return false;
    }
    set_user_pending(false);
    true
}

/// 탭을 닫기 전의 질문을 띄운다(`show`가 띄웠으면 true). 떠 있다는 표시(`Quit::question_open`)는 띄우기 전에 올린다:
/// 붙을 창이 없어 앱 모달로 뜨면 답이 `show` 안에서 와서 `question_answered`가 표시를 내리고 닫기를 이어 간다.
fn ask(show: impl FnOnce() -> bool) -> bool {
    set_question_open(true);
    let shown = show();
    if !shown {
        set_question_open(false);
    }
    shown
}

fn set_question_open(open: bool) {
    if let Some(q) = state().as_mut() {
        q.question_open = open;
    }
}

/// 탭을 닫기 전의 질문에 "종료"(또는 "다시 시도")로 답했다: 질문을 내리고 끝내기를 이어 간다. "취소"는 끝내기를 되돌린다(`abort_for_*`).
fn question_answered() {
    set_question_open(false);
    advance();
}

/// 키체인 키가 없어 이번 세션이 저장되지 않는다는 경고에 "취소"로 답했다: 끝내기를 되돌린다(열린 창·탭 그대로, 세션 저장 재개).
fn abort_for_unsaved() {
    note("quit: cancelled at the unsaved-session question, nothing else is closed");
    *state() = None;
    cancelled();
    crate::engine::cancel_shutdown();
}

wrap_task! {
    struct UnlockPoll {
        generation: u64,
        started: u64,
    }

    impl Task {
        fn execute(&self) {
            if !matches!(state().as_ref(), Some(q) if q.generation == self.generation && q.question_open) {
                return;
            }
            if !crate::keychain::retrying() {
                question_answered();
            } else if now_ms().saturating_sub(self.started) >= SAVE_LIMIT_MS {
                note("quit: cancelled while waiting for keychain recovery");
                *state() = None;
                cancelled();
                std::thread::spawn(crate::engine::cancel_shutdown);
            } else {
                post_delayed(UnlockPoll::new(self.generation, self.started), RETRY_POLL_MS);
            }
        }
    }
}

/// 쓰지 못한 마지막 세션을 다시 써 보는 시간의 한도(밀리초). 넘기면 쓰기가 멈춘 디스크로 보고 사용자에게 묻는다(쓰기는 뒤에서 마저 돈다).
const SESSION_RETRY_MS: u64 = 3000;

/// 끝내기 시도(`Quit::generation`)마다 쓰지 못한 세션을 다시 써 본 결과.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retry {
    /// 뒤에서 쓰는 중이다(`advance`는 답이 올 때까지 기다린다).
    Running,
    /// 다시 써 봤지만 안 됐다(실패했거나 한도 안에 끝나지 않았다): 사용자에게 묻는다.
    Failed,
}

static SESSION_RETRY: Mutex<Option<(u64, Retry)>> = Mutex::new(None);

/// `advance`가 세션 때문에 할 일.
#[derive(Debug, PartialEq, Eq)]
enum SessionStep {
    /// 마지막 세션이 디스크에 있다(또는 사용자가 "종료"로 답했다): 닫기를 이어 간다.
    Proceed,
    /// 다시 써 본다(뒤에서, 한도 시간 안에). 답이 오면 `advance`가 다시 불린다.
    StartRetry,
    /// 다시 써 보는 중이다: 기다린다.
    Wait,
    /// 다시 써 봤는데 안 됐다: 묻는다.
    Ask,
}

/// 쓰기 오류(`failed`), 사용자의 앞선 답(`agreed`: "종료"), 이번 시도의 다시 쓰기 결과(`retry`)로 할 일을 정한다.
fn session_step(failed: bool, agreed: bool, retry: Option<Retry>) -> SessionStep {
    match (failed && !agreed, retry) {
        (false, _) => SessionStep::Proceed,
        (true, None) => SessionStep::StartRetry,
        (true, Some(Retry::Running)) => SessionStep::Wait,
        (true, Some(Retry::Failed)) => SessionStep::Ask,
    }
}

/// 마지막 세션이 쓰기 오류로 디스크에 없으면 다시 써 보고, 그래도 안 되면 사용자에게 묻는다(질문은 창에 붙은 시트라 덮어 둔 창을 걷는다).
/// 닫기를 멈췄으면 true: 다시 쓰기가 끝나면(`SessionRetried`) `advance`가 다시 불리고, 물었으면 답에 따라 `advance`(종료, 다시 시도)나
/// `abort_for_unwritten`(취소)가 불린다. 다시 쓰기는 UI 스레드가 아니라 뒤에서 한도 시간 안에 한다: 디스크가 멈추면 UI 스레드가 함께 멈추고,
/// 사용자가 답할 것이 떠 있는 동안(`USER_PENDING`)에는 감시 스레드도 프로세스를 끝내지 않는다.
fn ask_if_session_unwritten() -> bool {
    let Some(c) = crate::engine::controller().cloned() else { return false };
    let Some(generation) = state().as_ref().map(|q| q.generation) else { return false };
    let retry = SESSION_RETRY.lock().unwrap_or_else(|e| e.into_inner()).filter(|(g, _)| *g == generation).map(|(_, r)| r);
    match session_step(c.session_write_failed(), crate::keychain::unwritten_agreed(), retry) {
        SessionStep::Proceed => false,
        SessionStep::Wait => true,
        SessionStep::StartRetry => {
            *SESSION_RETRY.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, Retry::Running));
            // 다시 쓰기는 그것만 도는 스레드에서 하고, 한도 시간은 UI 스레드의 타이머(`SessionRetryPoll`)가 잰다. 코어의 런타임(일꾼 둘)에 맡기면
            // 멈춘 쓰기가 쥔 세션 창구의 잠금을 다른 저장이 기다리느라 일꾼이 모두 막혀 한도 시간도 끝나지 않았다
            let rx = retry_off_runtime(move || c.retry_session_write());
            *RETRY_RX.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, rx, Instant::now()));
            post_delayed(SessionRetryPoll::new(generation), RETRY_POLL_MS);
            true
        }
        SessionStep::Ask => {
            // 다음 "다시 시도"는 새로 써 본다
            *SESSION_RETRY.lock().unwrap_or_else(|e| e.into_inner()) = None;
            note("quit: the final session still cannot be written");
            uncover_windows();
            ask(|| crate::keychain::ask_unwritten_before_quit(question_answered, abort_for_unwritten))
        }
    }
}

/// 다시 쓰기의 답을 보는 간격(밀리초, UI 스레드의 타이머).
const RETRY_POLL_MS: i64 = 100;

/// 이번 끝내기 시도의 다시 쓰기: (시도, 답을 받을 곳, 시작한 때).
static RETRY_RX: Mutex<Option<(u64, std::sync::mpsc::Receiver<bool>, Instant)>> = Mutex::new(None);

/// `write`를 그것만 도는 스레드에서 돌리고 답을 받을 곳을 돌려준다. 런타임이나 UI 스레드에 기대지 않는다: 쓰기가 멈춰도 한도 시간은 받는 쪽이 잰다.
fn retry_off_runtime(write: impl FnOnce() -> bool + Send + 'static) -> std::sync::mpsc::Receiver<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("tabripple-session-retry".into()).spawn(move || {
        let _ = tx.send(write());
    });
    if spawned.is_err() {
        note("quit: could not start the session retry thread");
    }
    rx
}

/// 다시 쓰기의 답: 아직이면 None, 썼으면 Some(true), 실패했거나 한도 안에 끝나지 않았거나 스레드가 사라졌으면 Some(false).
fn retry_outcome(got: Result<bool, std::sync::mpsc::TryRecvError>, elapsed: Duration, limit: Duration) -> Option<bool> {
    match got {
        Ok(ok) => Some(ok),
        Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(false),
        Err(std::sync::mpsc::TryRecvError::Empty) => (elapsed >= limit).then_some(false),
    }
}

wrap_task! {
    struct SessionRetryPoll {
        generation: u64,
    }

    impl Task {
        fn execute(&self) {
            let ok = {
                let mut slot = RETRY_RX.lock().unwrap_or_else(|e| e.into_inner());
                let Some((generation, rx, started)) = slot.as_ref() else { return };
                if *generation != self.generation {
                    return;
                }
                match retry_outcome(rx.try_recv(), started.elapsed(), Duration::from_millis(SESSION_RETRY_MS)) {
                    Some(ok) => {
                        // (한도를 넘긴 쓰기는 그 스레드에서 마저 돈다: 답은 버린다)
                        *slot = None;
                        ok
                    }
                    None => {
                        drop(slot);
                        post_delayed(SessionRetryPoll::new(self.generation), RETRY_POLL_MS);
                        return;
                    }
                }
            };
            session_retried(self.generation, ok);
        }
    }
}

/// 다시 쓰기가 끝났다(또는 한도 시간이 지났다): 결과를 적고 끝내기를 이어 간다(실패면 `advance`가 묻는다).
fn session_retried(generation: u64, ok: bool) {
    {
        let mut r = SESSION_RETRY.lock().unwrap_or_else(|e| e.into_inner());
        if *r != Some((generation, Retry::Running)) {
            return;
        }
        *r = if ok { None } else { Some((generation, Retry::Failed)) };
    }
    // 그 사이 취소됐거나(머물기) 새 시도로 바뀌었으면 이어 가지 않는다
    if !crate::handler::quit_requested() || !matches!(state().as_ref(), Some(q) if q.generation == generation) {
        return;
    }
    note(if ok { "quit: the final session was written on the second try" } else { "quit: writing the final session again failed or did not finish in time" });
    advance();
}

/// 세션을 쓰지 못했다는 경고에서 "취소": 끝내기를 되돌린다. 세션 저장을 다시 여는 일(`cancel_shutdown`, 세션 창구의 잠금을 잡는다)은 UI 스레드에서 하지 않는다:
/// 다시 쓰기가 멈춘 디스크에 걸려 그 잠금을 쥐고 있으면 UI 스레드가 함께 멈춘다.
fn abort_for_unwritten() {
    note("quit: cancelled at the unwritten-session question, nothing else is closed");
    *state() = None;
    cancelled();
    std::thread::spawn(crate::engine::cancel_shutdown);
}

/// 닫기를 시작한다(질문과 이탈 확인 창을 모두 받았다, `advance`). 끝내기 시계는 질문이 닫힐 때 다시 셌지만, 아래의 닫은 탭 목록 복사와
/// 작업공간 저장이 끝나기 전에는 돌지 않는다(`exit_clock_from`).
fn close_now() {
    note("quit: all leave prompts answered, closing the rest");
    // 사용자가 방금 닫은 탭·창이 크로미움의 닫은 탭 목록 파일에 닿기 전이면 닿을 때까지 기다린다(닫기를 시작하면 앱이 닫는 탭도 같은 파일에 적힌다)
    let wait = crate::closedtabs::settle_wait_ms();
    let generation = state().as_ref().map(|q| q.generation);
    if let (true, Some(generation)) = (wait > 0, generation) {
        note(format!("quit: the user closed a tab or window moments ago; waiting {wait} ms for the closed-tab list to reach the disk"));
        post_delayed(Settle::new(generation), wait as i64);
        return;
    }
    close_after_settle();
}

wrap_task! {
    struct Settle {
        generation: u64,
    }

    impl Task {
        fn execute(&self) {
            // 기다리는 사이 취소됐거나(머물기) 새 종료 시도로 바뀌었으면 아무것도 하지 않는다
            if !crate::handler::quit_requested() || !matches!(state().as_ref(), Some(q) if q.generation == self.generation) {
                return;
            }
            close_after_settle();
        }
    }
}

/// 닫기를 시작한다(다운로드 확인과 닫은 탭 목록 기다림까지 끝났다).
fn close_after_settle() {
    // 닫기 직전의 닫은 탭 목록을 복사해 둔다: 다음 실행이 깨끗한 시작이면 이 목록으로 되돌려 앱이 끝내며 닫은 탭은 닫은 탭으로 남지 않게 한다(`closedtabs.rs`)
    // 복사하지 못했으면 실행 표지를 남긴다: 다음 실행이 깨끗한 시작으로 보면 복사본이 없어 사용자가 닫은 탭까지 목록을 모두 지운다(`closedtabs::settle_at_clean_start`).
    // 비정상 종료로 보면 목록을 건드리지 않는다
    let copied = match crate::exitmark::profile() {
        Some(profile) => match crate::closedtabs::save_baseline(profile) {
            Ok(n) => {
                note(format!("quit: kept a copy of the closed-tab list ({n} file(s)) before closing"));
                true
            }
            Err(e) => {
                note(format!("quit: could not copy the closed-tab list ({e}); the run marker stays so the next start leaves the list alone"));
                false
            }
        },
        // 표지를 맡지 않은 실행이다(지울 표지도 없다)
        None => {
            note("quit: no profile marker; the closed-tab list is not copied");
            true
        }
    };
    if let Some(q) = state().as_mut() {
        q.stage = Stage::Closing;
        q.progress = Instant::now();
        q.left = None;
    }
    // 남은 탭이 하나씩 닫히며 창마다 다음 탭이 그려지는 것이 보이지 않게 사용자 창을 모두 덮는다(사용자 창에 연 에이전트 탭을 닫는 것도 그 전에)
    cover_windows();
    // 확인을 받는 사이 작업공간이 바뀌었을 수 있다: 에이전트 탭을 닫기 전에 다시 저장한다(키체인 키를 이 사이에 받았다면 여기서 마지막 작업공간이 쓰인다)
    let workspaces = save_workspaces_for_quit(false, false);
    // 세션의 마지막 저장이 쓰기 오류로 실패한 채라면(사용자가 경고에 "종료"로 답했다) 실행 표지를 남긴다. 여기서 다시 쓰지 않는다:
    // 다시 쓰기는 묻기 전에 뒤에서 했고(`ask_if_session_unwritten`), 멈춘 디스크에서 UI 스레드가 멈추면 안 된다
    let session = !crate::engine::controller().is_some_and(|c| c.session_write_failed());
    if !session {
        note("quit: the final session could not be written");
    }
    // 마지막 저장이 모두 끝났다: 이제부터 루프가 끝나지 않을 때의 시계가 돌 수 있다(마지막 탭이 닫혀 루프를 끝내라고 한 때가 더 이르더라도 지금부터 센다).
    // 끝난 것과 잘된 것은 따로 적는다: 실패했으면 어느 길로 끝나든 실행 표지를 남긴다. 실패 표지와 새 시계를 끝남 표지보다 먼저 적는다
    // (감시 스레드는 끝남 표지를 먼저 읽고 실패 표지와 시계를 읽는다)
    if !(copied && workspaces && session) {
        FINAL_SAVES_FAILED.store(true, Ordering::SeqCst);
        note("quit: a final save failed; the run marker stays");
    }
    restart_clock();
    FINAL_SAVES_DONE.store(true, Ordering::SeqCst);
    if let Some(c) = crate::engine::controller() {
        c.close_agent_tabs();
    }
    close_everything_now();
    // 마지막 탭이 저장보다 먼저 사라져 미뤄 둔 루프 끝내기가 있으면 이제 따른다
    resume_loop_end();
}

/// 150ms마다: 취소(머물기)를 알아채고, 떠 있는 확인 창의 탭을 앞으로 가져오고, 답을 받은 탭 다음으로 넘어가고,
/// 보이는 확인 창이 없는데 일이 나아가지 않으면 단계마다 정한 시간 뒤에 밀고 나간다(`decide`).
fn watch(generation: u64) {
    let Some(controller) = crate::engine::controller() else { return };
    match LOOP_STATE.load(Ordering::SeqCst) {
        // 메시지 루프가 끝나 마무리(`CefShutdown`)가 돈다: 더 지켜보지 않는다(마무리 중에 CDP·쿠키를 건드리지 않는다)
        LOOP_RETURNED => return,
        // 감시 스레드가 끝내기를 정했다(`_exit` 바로 앞): 이번에는 쉬고 다시 본다. 물러서면 이어서 지킨다
        LOOP_EXITING => {
            post_delayed(Watch::new(generation), WATCH_MS);
            return;
        }
        // 감시 스레드가 쿠키를 기다리며 잠정적으로 끝내기로 한 동안(`LOOP_CLAIMED`)에도 평소처럼 지킨다: 이탈 확인 창과 취소(머물기)를 알아채야
        // 감시 스레드가 물러선다(`LEAVE_PROMPT`, `cancelled`)
        _ => {}
    }
    // 이 지켜보기의 종료 시도가 아니면(끝났거나 새 시도가 시작됐다) 그만둔다
    let planning = match state().as_ref() {
        Some(q) if q.generation == generation => matches!(q.stage, Stage::Planning),
        _ => return,
    };
    HEARTBEAT_MS.store(now_ms(), Ordering::SeqCst);
    // 계획 단계에는 아직 세션을 닫지 않았으므로(`begin_quit` 전) 닫힌 상태가 아니다
    if !planning && !controller.is_shutting_down() {
        // 컨트롤러가 이탈 확인 창이 취소로 닫히는 것을 알아채 종료 상태를 되돌렸다(`Controller::cancel_shutdown`): 남은 것은 아무것도 닫지 않는다.
        // 다른 취소 길과 같은 `cancelled`로 되돌린다(작업공간 프로필의 세션 시작 설정도 "새 탭 페이지"로 돌린다)
        cancelled();
        return;
    }
    // 떠 있는 확인 창의 탭을 앞으로 가져온다(처음 한 번, 덮어 둔 창이면 걷는다). 이미 가져온 탭이라도 그 창이 다시 덮였으면 다시 걷어 가져온다.
    // 다 닫히면 다음 확인 창을 위해 잊는다
    let open = controller.open_unload_prompts();
    let open = clear_suppressed_from_open(open);
    let (need_surface, opening) = {
        let mut g = state();
        let Some(q) = g.as_mut() else { return };
        // 크로미움이 알려 온 확인 창이 CDP 알림에도 올랐다: 이제 창 덮기는 CDP 알림으로 그 창을 건너뛴다
        if q.opening.as_ref().is_some_and(|t| open.contains(t)) {
            q.opening = None;
        }
        let need = match open.first() {
            Some(t) if q.surfaced.as_deref() != Some(t.as_str()) => {
                q.surfaced = Some(t.clone());
                q.revealed = Some(t.clone());
                Some((t.clone(), true))
            }
            Some(t) => Some((t.clone(), false)),
            // 확인 창이 뜨기를 기다리는 중에는 방금 앞으로 가져온 탭을 잊지 않는다
            None => {
                if !matches!(q.stage, Stage::Prompting { current: Some(_), .. }) {
                    q.surfaced = None;
                }
                None
            }
        };
        (need, q.opening.clone())
    };
    match need_surface {
        Some((target, true)) => surface_target(&target),
        Some((target, false)) => keep_surfaced(&target),
        None => {}
    }
    // 크로미움이 알려 온 확인 창의 탭이 CDP 알림에 오르기 전에 닫혔다("나가기"): 잊는다
    if let Some(t) = opening {
        if Handler::instance().is_some_and(|h| h.lock().expect("Failed to lock Handler").browser_of_target(&t).is_none()) {
            if let Some(q) = state().as_mut().filter(|q| q.opening.as_deref() == Some(t.as_str())) {
                q.opening = None;
            }
        }
    }
    // 답을 기다리던 탭이 사라졌다("나가기"): 다음 탭으로
    let waiting_for = match state().as_ref() {
        Some(Quit { stage: Stage::Prompting { current: Some(id), .. }, .. }) => Some(*id),
        _ => None,
    };
    let remaining = Handler::instance().map(|h| h.lock().expect("Failed to lock Handler").browsers().len());
    let answered = match (waiting_for, Handler::instance()) {
        (Some(id), Some(h)) => h.lock().expect("Failed to lock Handler").browser(id).is_none(),
        _ => false,
    };
    if answered {
        advance();
    }
    // 확인 창 때문에 걷었던 창: 그 탭이 "나가기"로 답했고(묻는 단계, `Quit::consent`) 또는 닫혔고 끝내기가 이어지면 다시 덮는다(남은 탭이 하나씩 닫히는 것이 보이지 않게).
    // 확인 창만 닫히고 "나가기"가 아니면("머물기") 기다린다: 곧 취소를 알아채 모두 걷는다
    let revealed = match state().as_ref() {
        Some(q) if open.is_empty() && matches!(q.stage, Stage::Prompting { .. } | Stage::Closing) => q.revealed.clone().map(|t| (t, q.consent.given.clone())),
        _ => None,
    };
    if let Some((t, confirmed)) = revealed {
        let left = Handler::instance().is_some_and(|h| h.lock().expect("Failed to lock Handler").browser_of_target(&t).is_none_or(|b| confirmed.contains(&b.identifier())));
        if left {
            if let Some(q) = state().as_mut() {
                q.revealed = None;
            }
            cover_windows();
        }
    }
    // 보이는 확인 창이 없는데 일이 나아가지 않는다: 밀고 나간다
    let step = {
        let mut g = state();
        let Some(q) = g.as_mut().filter(|q| q.generation == generation) else { return };
        let now = Instant::now();
        // 이탈 확인 창: CDP 알림에 오른 것과, 크로미움이 알려 왔지만 CDP 알림이 아직 따라오지 않은 것. 감시 스레드도 이것을 보고 기다린다
        let prompt_open = !open.is_empty() || q.opening.is_some();
        set_leave_prompt(prompt_open);
        let visible = prompt_open || USER_PENDING.load(Ordering::SeqCst);
        if visible {
            q.progress = now;
        }
        if matches!(q.stage, Stage::Closing) {
            if q.left != remaining {
                q.progress = now;
                q.left = remaining;
            }
        }
        let phase = match &q.stage {
            Stage::Planning => Phase::Planning,
            Stage::Prompting { current: Some(_), .. } => Phase::WaitingForTab,
            Stage::Prompting { current: None, .. } => Phase::Between,
            Stage::Closing => Phase::Closing,
        };
        // 루프를 끝내라고 했고 마지막 저장도 끝난 뒤에는 탭을 밀고 나갈 일이 없다(남은 브라우저가 0인데 "강제로 닫기"·"루프 끝내기"를 되풀이하지 않는다): 루프가 끝나기를 지킨다.
        // 저장이 아직이면(마지막 탭이 닫혔는데 다운로드 확인에 답하기 전) 단계는 평소대로 간다
        match exit_clock(now_ms()) {
            Some(after) => after_loop_end(Duration::from_millis(after), q.stuck, visible),
            None => decide(phase, now.duration_since(q.progress), visible, q.forced, q.hurry),
        }
    };
    match step {
        Step::Wait => {}
        Step::EndPlanning => end_planning(&controller),
        Step::SkipStalledTab => skip_stalled_tab(),
        Step::ForceClose => force_close(),
        Step::EndLoop => end_loop(),
        Step::LoopStuck => loop_not_ending(controller, generation),
    }
    post_delayed(Watch::new(generation), WATCH_MS);
}

/// 어느 탭이 확인 창을 띄울지 가려내는 일이 끝나지 않는다(컨트롤러가 응답하지 않는다): 가려내기를 포기하고 나머지를 닫는다.
/// 세션은 지금 값으로 마지막 저장을 한다.
fn end_planning(controller: &tabripple_core::Controller) {
    {
        let mut g = state();
        let Some(q) = g.as_mut().filter(|q| matches!(q.stage, Stage::Planning)) else { return };
        q.stage = Stage::Prompting { queue: VecDeque::new(), current: None };
        q.progress = Instant::now();
    }
    note(format!("quit: planning took over {PLAN_MS} ms; skipping the leave-prompt check"));
    controller.begin_quit();
    SESSION_SAVED.store(true, Ordering::SeqCst);
    advance();
}

/// 닫기를 시작했는데 남은 브라우저가 줄지 않는다(응답 없는 렌더러, 끝내 뜨지 않는 확인 창): `close_browser(true)`로 beforeunload 없이 강제로 닫는다.
/// 에이전트 탭도 포함해 모두 닫는다. 이 시점에는 보이는 확인 창도 사용자가 답할 질문도 없다(`decide`).
fn force_close() {
    let ids: Vec<i32> = Handler::instance().map(|h| h.lock().expect("Failed to lock Handler").browsers().iter().map(|b| b.identifier()).collect()).unwrap_or_default();
    note(format!("quit: {} browser(s) did not close within {FORCE_MS} ms; closing them without waiting: {ids:?}", ids.len()));
    if let Some(q) = state().as_mut() {
        q.forced = 1;
        q.progress = Instant::now();
    }
    if let Some(handler) = Handler::instance() {
        handler.lock().expect("Failed to lock Handler").close_all_browsers(true);
    }
}

/// 강제로 닫아도 남은 브라우저가 있다: 메시지 루프를 끝낸다. 그 뒤에도 프로세스가 남으면 감시 스레드가 끝낸다(`arm_reaper`).
fn end_loop() {
    note("quit: browsers are still open after the forced close; ending the message loop");
    if let Some(q) = state().as_mut() {
        q.forced = 2;
        q.progress = Instant::now();
    }
    end_message_loop();
}

/// 메시지 루프를 끝내라고 했고 마지막 저장도 끝난 지 `LOOP_STUCK_MS`가 지났는데 크로미움이 루프를 끝내지 않는다(우리 탭 밖의 무엇이 keep-alive를 쥐고 있다).
/// 보이는 확인 창도 사용자가 답할 질문도 없을 때(`after_loop_end`) 한 번만 한다:
/// 1. 다음에 원인을 가릴 수 있게 남은 창(종류·보임·투명도·작업공간 상태, 제목은 넣지 않는다)과 컨트롤러가 아직 보는 탭 수를 흔적에 남긴다.
/// 2. 컨트롤러가 아직 보는 탭을 CDP로 닫는다(`Target.closeTarget`: 이탈 확인 없이). 핸들러가 세지 못한 탭이 크롬 창을 붙들고 있었다면 창이 닫혀 루프가 끝나고
///    평소의 마무리(`CefShutdown`)가 돈다. 세션은 이미 마지막으로 저장했고 이어서 닫히는 탭은 세션에 남는다(`begin_quit`).
///    닫기는 비동기로 미뤄지므로, 닫기 직전에 같은 끝내기 시도가 이어지는지(머물기로 취소되지 않았는지)와 이탈 확인 창·질문이 떠 있지 않은지를 다시 본다.
/// 3. 쿠키를 디스크에 쓰라고 한다: 그래도 끝나지 않으면 감시 스레드가 마무리 없이 프로세스를 끝내므로(`LOOP_RETURN_LIMIT_MS`) 로그인 상태를 잃지 않게 한다.
fn loop_not_ending(controller: &'static tabripple_core::Controller, generation: u64) {
    {
        let mut g = state();
        let Some(q) = g.as_mut() else { return };
        if q.stuck {
            return;
        }
        q.stuck = true;
    }
    let after = since(&LOOP_END_AT_MS, now_ms()).unwrap_or(0);
    let tabs = controller.list_tabs();
    let tracked = Handler::instance().map_or(0, |h| {
        let h = h.lock().expect("Failed to lock Handler");
        tabs.iter().filter(|t| h.browser_of_target(&t.id).is_some()).count()
    });
    let browsers = Handler::instance().map_or(0, |h| h.lock().expect("Failed to lock Handler").browsers().len());
    note(format!(
        "quit: Chromium has not ended the message loop {after} ms after it was asked to ({browsers} tracked browser(s) left); the controller still sees {} tab(s), {tracked} of them tracked; app delegate {}; windows: {}",
        tabs.len(),
        crate::mac::app_delegate_class(),
        describe_windows()
    ));
    for t in tabs {
        let c = controller.clone();
        crate::engine::spawn(async move {
            let same_attempt = matches!(state().as_ref(), Some(q) if q.generation == generation);
            let deciding = USER_PENDING.load(Ordering::SeqCst) || LEAVE_PROMPT.load(Ordering::SeqCst);
            if !queued_close_may_run(crate::handler::quit_requested(), c.is_shutting_down(), same_attempt, deciding) {
                crate::quitlog::line("quit: a queued tab close was dropped (the quit was cancelled or the user is answering a prompt)");
                return;
            }
            let _ = c.close(&t.id).await;
        });
    }
    flush_cookies();
    note(format!("quit: closing those tabs and writing cookies to disk; the process ends at {LOOP_RETURN_LIMIT_MS} ms if the loop still does not end"));
}

/// 앱의 창들을 흔적에 남길 모양으로(종류, 보임, 투명도, 작업공간 상태). 주소·제목은 넣지 않는다. 많으면 앞의 `MAX`개만.
fn describe_windows() -> String {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    const MAX: usize = 24;
    // SAFETY: 메인(UI) 스레드에서 AppKit 공개 API로 창 목록과 창의 속성만 읽는다.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        if windows.is_null() {
            return "[]".into();
        }
        let count: usize = msg_send![windows, count];
        let mut out = Vec::new();
        for i in 0..count.min(MAX) {
            let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
            if w.is_null() {
                continue;
            }
            let name: Retained<NSString> = msg_send![w, className];
            let visible: Bool = msg_send![w, isVisible];
            let alpha: f64 = msg_send![w, alphaValue];
            out.push(format!("{} visible={} alpha={alpha:.2} {}", name, visible.as_bool(), crate::hidden_ws::state_name(w)));
        }
        let more = if count > MAX { format!(" and {} more", count - MAX) } else { String::new() };
        format!("{count} [{}]{more}", out.join("; "))
    }
}

/// 크로미움의 쿠키 저장소를 디스크에 쓰게 한다(다 쓰면 `COOKIE_FLUSH`가 그 차례의 `FLUSH_DONE`). 이번 끝내기에서 이미 부탁했으면 다시 하지 않는다.
/// 평소에는 마무리(`CefShutdown`)가 쓴다. 루프가 끝나지 않을 때 지켜보기(UI 스레드)가 부른다.
fn flush_cookies() {
    if let Some(seq) = flush_take(&COOKIE_FLUSH, false) {
        request_flush(seq);
    }
}

/// 감시 스레드가 루프가 도는 프로세스를 끝내기 직전에: 앞서 부탁한 쓰기가 끝났더라도 새 차례로 다시 쓰라고 한다(그 뒤에 바뀐 쿠키도 담기게). 그 차례.
/// 감시 스레드에서 불러도 된다: CEF 쿠키 관리자는 어느 스레드에서나 부를 수 있다.
fn flush_cookies_fresh() -> u64 {
    let seq = flush_take(&COOKIE_FLUSH, true).unwrap_or(0);
    request_flush(seq);
    seq
}

fn request_flush(seq: u64) {
    let Some(manager) = cef::cookie_manager_get_global_manager(None) else {
        flush_answer(&COOKIE_FLUSH, seq, false);
        note("quit: no cookie manager; cookies are not flushed");
        return;
    };
    let mut done = CookiesFlushed::new(seq);
    if manager.flush_store(Some(&mut done)) == 0 {
        flush_answer(&COOKIE_FLUSH, seq, false);
        note("quit: the cookie store could not be asked to flush");
    }
}

wrap_completion_callback! {
    struct CookiesFlushed {
        seq: u64,
    }

    impl CompletionCallback {
        fn on_complete(&self) {
            // 부탁한 그 차례에서만 끝난 것으로 적는다(실패로 적은 뒤, 새 차례가 열린 뒤의 늦은 답은 버린다)
            if flush_answer(&COOKIE_FLUSH, self.seq, true) {
                crate::quitlog::line("quit: cookies written to disk");
            }
        }
    }
}

// ---- 받는 중인 다운로드 확인 ----

/// 확인 창에 쓰는 글. 제목과 단추는 크로미움의 번역(`locale.pak`)에서 가져와 크롬과 같은 말이고, 설명 글은 번역 파일에 없어 한국어와 영어만 직접 둔다.
struct Texts {
    title: String,
    body: String,
    stay: String,
    quit: String,
}

/// 설명 글. 크롬 설명과 같은 뜻이다: 지금 끝내면 받는 중인 다운로드가 취소된다.
fn body_text(count: usize, korean: bool) -> String {
    match (korean, count) {
        (true, 1) => "지금 종료하면 진행 중인 다운로드가 취소됩니다.".to_string(),
        (true, n) => format!("지금 종료하면 진행 중인 다운로드 {n}개가 취소됩니다."),
        (false, 1) => "If you quit now, the download in progress will be canceled.".to_string(),
        (false, n) => format!("If you quit now, the {n} downloads in progress will be canceled."),
    }
}

fn texts(count: usize) -> Texts {
    let localized = |id: i32, english: &str| {
        let text = cef::resource_bundle_get_global()
            .map(|b| cef::CefString::from(&cef::ImplResourceBundle::localized_string(&b, id)).to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| english.to_string());
        crate::menu::clean_label(&text, crate::menu::PRODUCT)
    };
    let korean = crate::mac::ui_locale().starts_with("ko");
    Texts {
        title: crate::downloads::plural(&localized(9307, "{NUM_DOWNLOAD, plural, =1 {Download is in progress} other {Downloads are in progress}}"), count),
        body: body_text(count, korean),
        stay: localized(9308, "Continue Downloading"),
        quit: localized(9311, "Quit"),
    }
}

/// `NSAlertFirstButtonReturn`: 첫 단추(계속 받기).
const STAY_RESPONSE: isize = 1000;

/// 받는 중인 다운로드가 있다: 앱 창에 붙은 시트로 묻는다(창이 없으면 앱 모달). "다운로드 계속"이 기본 단추다.
/// 답이 "종료"면 이어서 닫고, "다운로드 계속"이면 끝내기를 모두 되돌린다.
fn confirm_downloads(count: usize) {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    let t = texts(count);
    let finish = move |response: isize| {
        if response == STAY_RESPONSE {
            abort_for_downloads();
        } else {
            note("quit: quitting although downloads are in progress");
            question_answered();
        }
    };
    // SAFETY: CEF UI 스레드는 맥의 메인 스레드다. 아래 메시지는 모두 AppKit 공개 API다.
    unsafe {
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&alert, setMessageText: &*NSString::from_str(&t.title)];
        let _: () = msg_send![&alert, setInformativeText: &*NSString::from_str(&t.body)];
        let _: () = msg_send![&alert, setAlertStyle: 0usize];
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(&t.stay)];
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(&t.quit)];
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        crate::hidden_ws::activate_app_for_user(&app);
        match crate::engine::approve::host_window(&app) {
            Some(window) => {
                let keep = alert.clone();
                let block = block2::RcBlock::new(move |response: isize| {
                    let _ = &keep;
                    finish(response);
                });
                let _: () = msg_send![&alert, beginSheetModalForWindow: &*window, completionHandler: &*block];
            }
            None => {
                let response: isize = msg_send![&alert, runModal];
                finish(response);
            }
        }
    }
}

/// 다운로드를 계속하기로 했다: 끝내기를 되돌린다. 열린 창과 탭은 그대로이고 세션 저장이 다시 시작된다.
fn abort_for_downloads() {
    note("quit: cancelled at the downloads question, nothing else is closed");
    *state() = None;
    cancelled();
    crate::engine::cancel_shutdown();
}

fn surface_target(target: &str) {
    let browser = Handler::instance().and_then(|h| h.lock().expect("Failed to lock Handler").browser_of_target(target));
    if let Some(b) = browser {
        surface(&b);
    }
}

/// 이미 앞으로 가져온 확인 창의 탭(지켜보기가 `WATCH_MS`마다 부른다): 그 창이 다시 덮여 있으면 걷어 앞으로 가져오고, 덮여 있지 않으면 아무것도 하지 않는다.
/// 창 덮기는 확인 창이 뜬 탭의 창을 건너뛰지만, 덮기와 확인 창 알림이 어떤 차례로 오든 확인 창이 덮인 창 위에 남지 않게 한 번 더 지킨다.
fn keep_surfaced(target: &str) {
    let browser = Handler::instance().and_then(|h| h.lock().expect("Failed to lock Handler").browser_of_target(target));
    let Some(b) = browser else { return };
    if crate::veil::uncover(crate::handler::window_of(&b), crate::veil::Why::Quit) {
        note(format!("quit: the window of tab {} was covered while its leave prompt is open; uncovered it again", b.identifier()));
        surface(&b);
    }
}

/// 확인 창이 뜬 탭이 든 창을 사용자 앞에 가져온다: 덮어 둔 창이면 걷기, 탭 고르기, 창 최소화 풀기, 창 맨 앞으로(키 창), 앱 활성화(다른 앱 뒤에 있거나 숨겨져 있어도).
/// 사용자가 조종권을 쥔 작업공간의 숨은 창이면(덮는 화면을 닫아 직접 조작 창이 숨어 있다) 먼저 직접 조작 화면으로 띄운다(`reveal_held_workspace`).
fn surface(browser: &Browser) {
    let Some(host) = browser.host() else { return };
    reveal_held_workspace(browser);
    // 확인 창이 뜬 탭의 창은 사용자 눈에 보여야 한다
    let uncovered = crate::veil::uncover(crate::handler::window_of(browser), crate::veil::Why::Quit);
    // 크롬의 `SelectNumberedTab`: 뒤쪽 탭의 확인 창을 사용자가 눈으로 보려면 그 탭이 앞이어야 한다
    host.set_focus(1);
    let how = bring_window_front(host.window_handle() as *mut std::ffi::c_void);
    note(format!("quit: surfaced tab {} ({how}{})", browser.identifier(), if uncovered { ", window uncovered" } else { "" }));
}

/// 사용자가 조종권을 쥔 작업공간의 탭이 숨은 작업공간 창에 있으면 그 작업공간을 직접 조작 화면으로 띄운다(덮는 화면 자리에 진짜 창, `agent_ui`).
/// 사용자가 덮는 화면을 닫고 조종권은 돌려주지 않았으면 그 창은 숨어 있어, 거기 뜬 이탈 확인 창을 사용자가 볼 수 없다. 이미 보이는 창, 사용자 창,
/// 에이전트가 조작하는 작업공간의 탭에는 아무것도 하지 않는다. 앱을 활성화하거나 창을 키 창으로 만들지 않는다(확인 창이 실제로 뜰 때 `surface`가 한다).
fn reveal_held_workspace(browser: &Browser) {
    let w = crate::handler::window_of(browser) as *mut objc2::runtime::AnyObject;
    if w.is_null() || !crate::hidden_ws::is_hidden(w) {
        return;
    }
    let target = Handler::instance().and_then(|h| h.try_lock().ok().and_then(|h| h.target_of(browser.identifier())));
    let Some(target) = target else { return };
    if crate::engine::closes_quietly_on_quit(&target) {
        return;
    }
    let shown = crate::agent_ui::reveal_held_workspace_of(&target);
    note(format!("quit: tab {} is in a hidden window of a workspace the user holds; {}", browser.identifier(), if shown { "showed it in the take-over view" } else { "could not show it" }));
}

/// 이탈 확인 창이 곧 뜬다(`LeavePrompt`, UI 스레드, 크로미움이 창을 띄우기 직전). 끝내며 닫는 탭이면 그 탭의 창을 지금 걷어 앞으로 가져온다:
/// 지켜보기는 CDP 알림을 `WATCH_MS`마다 보므로, 기다리면 확인 창이 덮인(투명한) 창 위에 먼저 떠 있었다(예전에는 닫기 전에 창을 앞으로 가져왔다).
/// 새로고침의 확인 창, 계획 단계(아직 아무것도 닫지 않는다), 에이전트 탭(작업공간 창, 코어가 "떠나기"로 답한다), 대상 id를 아직 모르는 탭은 지켜보기에 맡긴다.
fn leave_prompt_opening(browser: &Browser, is_reload: bool) {
    if is_reload || !crate::handler::quit_requested() {
        return;
    }
    // 끝내는 중에 뜨는 확인 창은 무엇이든 사용자가 답할 것이다: 감시 스레드와 미뤄 둔 닫기가 바로 기다리게 한다(지켜보기가 `WATCH_MS`마다 실제 상태로 고친다)
    set_leave_prompt(true);
    // 다른 일이 핸들러를 쥔 채 이 콜백이 불렸으면 기다리지 않는다(지켜보기가 곧 가져온다)
    let target = Handler::instance().and_then(|h| h.try_lock().ok().and_then(|h| h.target_of(browser.identifier())));
    let Some(target) = target else { return };
    // 에이전트가 조작하는 작업공간의 탭은 코어가 "떠나기"로 답한다. 사용자가 조종권을 쥔 작업공간의 탭은 사용자 탭처럼 사용자에게 보인다
    if crate::engine::controller().is_none_or(|c| c.closes_quietly_on_quit(&target)) {
        return;
    }
    {
        let mut g = state();
        let Some(q) = g.as_mut().filter(|q| matches!(q.stage, Stage::Prompting { .. } | Stage::Closing)) else { return };
        // 지켜보기가 같은 확인 창을 또 가져오지 않게, "나가기"로 닫히면 다시 덮게, CDP 알림이 따라오기 전에 창 덮기가 이 창을 덮지 않게 적어 둔다
        q.surfaced = Some(target.clone());
        q.revealed = Some(target.clone());
        q.opening = Some(target);
        q.progress = Instant::now();
    }
    surface(browser);
}

/// 이탈 확인 창(`beforeunload`)을 어떻게 다룰지.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnloadAction {
    /// 크로미움 기본 창(사용자 탭, 또는 앱을 끝내는 중 사용자가 쥔 작업공간의 탭).
    Native,
    /// 곧바로 "나가기"로 답한다(`callback.cont(1, None)`): 시트도, 포커스 가로채기도 없다.
    LeaveNow,
    /// 기본 창과 포커스 가로채기를 막고(`1`을 돌려준다) 콜백은 CDP가 답하거나 창이 사용자에게 보일 때까지 쥔다.
    DeferToCdp,
}

/// 기본 창은 앱 모달 시트로 뜨며 앱을 활성화해(`activateIgnoringOtherApps`) 다른 앱에서 포커스를 빼앗는다.
/// 사용자에게 보이지 않는 창(숨은 작업공간)이나 사용자가 보고 있지 않은 탭(동결 중)의 확인 창은 그래서는 안 된다.
fn decide_unload_action(
    hidden: bool,
    quitting: bool,
    target_known: bool,
    agent_controlled: bool,
    quiet_closing: bool,
    shutting_down: bool,
    freezing: bool,
) -> UnloadAction {
    if hidden {
        if agent_controlled && (quiet_closing || shutting_down) {
            UnloadAction::LeaveNow
        } else if quitting && target_known && !agent_controlled {
            // 끝내는 중 사용자가 조종권을 쥔 작업공간의 탭: `leave_prompt_opening`이 창을 사용자에게 보인다
            UnloadAction::Native
        } else {
            UnloadAction::DeferToCdp
        }
    } else if !quitting && freezing {
        UnloadAction::DeferToCdp
    } else {
        UnloadAction::Native
    }
}

/// 기본 창을 막고 쥐고 있는 이탈 확인 하나: 콜백, 열렸을 때의 창 포인터(핸들러를 못 잠가도 창으로 찾을 수 있게), 대상 id.
struct SuppressedUnload {
    window: usize,
    target: Option<String>,
    callback: JsdialogCallback,
}

thread_local! {
    /// 기본 창을 막고 쥐고 있는 이탈 확인(브라우저 번호별, UI 스레드).
    static SUPPRESSED_UNLOADS: std::cell::RefCell<std::collections::HashMap<i32, SuppressedUnload>> = std::cell::RefCell::new(std::collections::HashMap::new());
    /// 놓을 콜백. CEF가 대화상자를 닫는 중에(`handler_`가 아직 있을 때) 콜백을 놓으면 `CancelNow`가 되돌아 들어오므로, 다음 UI 루프에서 놓는다(`DrainSuppressedDrops`).
    static DEFERRED_DROPS: std::cell::RefCell<Vec<JsdialogCallback>> = std::cell::RefCell::new(Vec::new());
}

wrap_task! {
    struct DrainSuppressedDrops {
        _marker: (),
    }

    impl Task {
        fn execute(&self) {
            // 빌림을 풀고 나서 놓는다: 놓는 중 `CancelNow`가 처리기를 다시 부를 수 있다
            let drained = DEFERRED_DROPS.with(|d| std::mem::take(&mut *d.borrow_mut()));
            drop(drained);
        }
    }
}

/// 쥐고 있던 콜백을 다음 UI 루프에서 놓도록 넘긴다(UI 스레드).
fn defer_drop(callback: JsdialogCallback) {
    DEFERRED_DROPS.with(|d| d.borrow_mut().push(callback));
    post_task(ThreadId::UI, Some(&mut DrainSuppressedDrops::new(())));
}

/// 번호가 `id`인 브라우저의 쥐고 있던 이탈 확인 콜백을 놓는다(대화상자가 닫혔거나 상태가 초기화됐거나 브라우저가 닫혔다).
fn release_suppressed_unload(id: i32) {
    if let Some(entry) = SUPPRESSED_UNLOADS.with(|m| m.borrow_mut().remove(&id)) {
        defer_drop(entry.callback);
    }
}

/// 이미 `SUPPRESSED_UNLOADS`에서 뺀 이탈 확인에 "머물기"로 답한다. 컨트롤러에 먼저 알려(`forget_suppressed_unload`) 그 답이 만드는 닫힘(`result: false`)이
/// 종료 취소로 읽히지 않게 하고, 쥐고 있던 콜백은 다음 UI 루프에서 놓는다. 핸들러를 쥔 채 부르지 않는다(`cont`가 처리기를 다시 부른다).
fn resolve_suppressed_unload(id: i32, entry: SuppressedUnload, fallback_target: Option<String>, why: &str) {
    let target = entry.target.or(fallback_target);
    if let Some(t) = target.as_deref() {
        crate::engine::forget_suppressed_unload(t);
    }
    tabripple_core::trace::log(format!("beforeunload: {why}, answered stay on suppressed dialog of tab {id}"));
    entry.callback.cont(0, None);
    defer_drop(entry.callback);
}

/// 브라우저 번호들의 대상 id를 핸들러에서 읽는다. 핸들러 잠금은 이 안에서 놓는다(부른 쪽이 콜백을 부르기 전에 놓여 있어야 한다).
fn targets_of(ids: &[i32]) -> std::collections::HashMap<i32, String> {
    if ids.is_empty() {
        return std::collections::HashMap::new();
    }
    let Some(handler) = Handler::instance() else { return std::collections::HashMap::new() };
    let h = handler.lock().expect("Failed to lock Handler");
    ids.iter().filter_map(|id| h.target_of(*id).map(|t| (*id, t))).collect()
}

/// 끝내기를 시작했다(`start`): 기본 창을 막고 쥐고 있던 이탈 확인은 사용자에게 보인 적이 없으니 모두 "머물기"로 답해 놓는다.
/// 그대로 두면 끝내기가 그 탭의 보이지 않는 확인 창을 사용자가 답하기를 기다린다(`quit::watch`). 닫기 단계가 탭을 닫으면 확인 창은 새로 뜬다.
fn cancel_suppressed_unloads_for_quit() {
    if SUPPRESSED_UNLOADS.with(|m| m.borrow().is_empty()) {
        return;
    }
    let drained = SUPPRESSED_UNLOADS.with(|m| std::mem::take(&mut *m.borrow_mut()));
    let missing: Vec<i32> = drained.iter().filter(|(_, e)| e.target.is_none()).map(|(id, _)| *id).collect();
    let looked_up = targets_of(&missing);
    for (id, entry) in drained {
        let fallback = looked_up.get(&id).cloned();
        resolve_suppressed_unload(id, entry, fallback, "quit started");
    }
}

/// 감시(`watch`)가 보는 "떠 있는 확인 창" 목록에서, 기본 창을 막아 사용자에게 보이지 않는 확인을 뺀다: 그 확인에는 "머물기"로 답한다.
/// 표시되지 않은 창이 답을 얻을 때까지 끝내기가 기다리거나 사용자에게 그 탭을 내보이지 않게 한다.
fn clear_suppressed_from_open(mut open: Vec<String>) -> Vec<String> {
    if open.is_empty() || SUPPRESSED_UNLOADS.with(|m| m.borrow().is_empty()) {
        return open;
    }
    let missing: Vec<i32> = SUPPRESSED_UNLOADS.with(|m| m.borrow().iter().filter(|(_, e)| e.target.is_none()).map(|(id, _)| *id).collect());
    let looked_up = targets_of(&missing);
    let hits: Vec<i32> = SUPPRESSED_UNLOADS.with(|m| {
        m.borrow().iter().filter(|(id, e)| e.target.as_ref().or(looked_up.get(id)).is_some_and(|t| open.contains(t))).map(|(id, _)| *id).collect()
    });
    for id in hits {
        let Some(entry) = SUPPRESSED_UNLOADS.with(|m| m.borrow_mut().remove(&id)) else { continue };
        let fallback = looked_up.get(&id).cloned();
        let target = entry.target.clone().or_else(|| fallback.clone());
        resolve_suppressed_unload(id, entry, fallback, "quit watcher");
        if let Some(t) = target {
            open.retain(|x| *x != t);
        }
    }
    open
}

/// 숨은 작업공간 창을 사용자가 보게 됐다(`hidden_ws::reveal`, `take_over_show`, `show_as_popup`, `release`): 그 창의 탭이 쥐고 있는 이탈 확인에 "머물기"로 답한다.
/// 쓰던 내용이 남고 동결된 페이지도 바로 풀린다. 사용자는 창을 보며 다시 시도할 수 있다.
pub fn cancel_suppressed_unloads_in(window: *mut objc2::runtime::AnyObject) {
    if window.is_null() || SUPPRESSED_UNLOADS.with(|m| m.borrow().is_empty()) {
        return;
    }
    let want = window as usize;
    // 핸들러를 쥔 채 콜백을 부르지 않는다: 핸들러를 잠글 수 있으면 지금 그 창에 있는 탭도 모으고,
    // 잠글 수 없어도 열렸을 때 적어 둔 창 포인터(`SuppressedUnload::window`)로 같은 창의 탭을 놓치지 않는다
    let mut ids: Vec<(i32, Option<String>)> = Handler::instance()
        .and_then(|h| {
            h.try_lock().ok().map(|h| {
                h.browsers()
                    .iter()
                    .filter(|b| crate::handler::window_of(b) == window)
                    .map(|b| (b.identifier(), h.target_of(b.identifier())))
                    .collect()
            })
        })
        .unwrap_or_default();
    SUPPRESSED_UNLOADS.with(|m| {
        for (id, entry) in m.borrow().iter() {
            if entry.window == want && !ids.iter().any(|(x, _)| x == id) {
                ids.push((*id, None));
            }
        }
    });
    for (id, target) in ids {
        // 먼저 빼 둔다: `cont`가 `on_dialog_closed`를 부르며 같은 칸을 다시 건드린다
        if let Some(entry) = SUPPRESSED_UNLOADS.with(|m| m.borrow_mut().remove(&id)) {
            resolve_suppressed_unload(id, entry, target, "window shown");
        }
    }
}

// 끝내는 중에 뜨는 이탈 확인 창보다 그 탭의 창이 먼저 보이게 한다(`leave_prompt_opening`). 창은 보통 크로미움 기본 창이다(0을 돌려준다).
// 닫기 단계에서 사용자가 이번 시도에 같은 문서의 확인 창에 이미 "나가기"로 답한 탭이 다시 요청한 창만은 띄우지 않고 "나가기"로 답한다(`Consent`).
// 묻는 단계에서 뜨는 창은 사용자가 본 것으로 적는다: 묻기 이동이 닿으면 그 답이 "나가기"다(`probe_reached`).
// 숨은 작업공간 창의 확인 창과 동결 중인 탭의 확인 창은 기본 창(앱 모달 시트, 앱 활성화)으로 띄우지 않는다(`decide_unload_action`).
wrap_jsdialog_handler! {
    pub struct LeavePrompt;

    impl JsdialogHandler {
        fn on_before_unload_dialog(
            &self,
            browser: Option<&mut Browser>,
            _message_text: Option<&CefString>,
            is_reload: ::std::os::raw::c_int,
            callback: Option<&mut JsdialogCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(b) = browser else { return 0 };
            let answered = state().as_mut().is_some_and(|q| {
                q.consent.dialog_shown(is_reload == 0 && matches!(q.stage, Stage::Prompting { .. }), b.identifier());
                q.consent.leaves_without_asking(matches!(q.stage, Stage::Closing), b.identifier())
            });
            let callback = match (answered, callback) {
                (true, Some(callback)) => {
                    crate::quitlog::line(&format!("quit: tab {} asked again while closing; it already chose to leave", b.identifier()));
                    callback.cont(1, None);
                    return 1;
                }
                (_, callback) => callback,
            };
            let w = crate::handler::window_of(b);
            let hidden = !w.is_null() && crate::hidden_ws::is_hidden(w);
            let quitting = crate::handler::quit_requested();
            // 핸들러를 다른 일이 쥐고 있으면 대상 id를 모른 것으로 본다(`leave_prompt_opening`과 같다)
            let target = Handler::instance().and_then(|h| h.try_lock().ok().and_then(|h| h.target_of(b.identifier())));
            let agent_controlled = target.as_deref().is_some_and(crate::engine::closes_quietly_on_quit);
            let quiet_closing = target.as_deref().is_some_and(crate::engine::is_quiet_closing);
            let shutting_down = crate::engine::controller().is_some_and(|c| c.is_shutting_down());
            // 동결이 교체 명령을 보낸 사이에 뜬 창만 동결의 것이다(자리를 기다리는 사이 사용자가 연 창은 아니다)
            let freezing = target.as_deref().is_some_and(crate::engine::is_freeze_replacing);
            match decide_unload_action(hidden, quitting, target.is_some(), agent_controlled, quiet_closing, shutting_down, freezing) {
                UnloadAction::LeaveNow => {
                    if let Some(callback) = callback {
                        tabripple_core::trace::log(format!("beforeunload: hidden agent tab {} left quietly without showing a dialog", b.identifier()));
                        callback.cont(1, None);
                        return 1;
                    }
                }
                UnloadAction::DeferToCdp => {
                    if let Some(callback) = callback {
                        tabripple_core::trace::log(format!(
                            "beforeunload: suppressed native dialog on tab {} (hidden={hidden}, freezing={freezing})",
                            b.identifier()
                        ));
                        // 같은 탭이 이미 하나 쥐고 있으면 그것은 놓는다(다음 UI 루프에서)
                        let entry = SuppressedUnload { window: w as usize, target: target.clone(), callback: callback.clone() };
                        if let Some(old) = SUPPRESSED_UNLOADS.with(|m| m.borrow_mut().insert(b.identifier(), entry)) {
                            defer_drop(old.callback);
                        }
                        return 1;
                    }
                }
                UnloadAction::Native => {}
            }
            leave_prompt_opening(b, is_reload != 0);
            0
        }

        fn on_reset_dialog_state(&self, browser: Option<&mut Browser>) {
            if let Some(b) = browser {
                release_suppressed_unload(b.identifier());
            }
        }

        fn on_dialog_closed(&self, browser: Option<&mut Browser>) {
            if let Some(b) = browser {
                release_suppressed_unload(b.identifier());
            }
        }
    }
}

/// 탭을 닫기 시작하기 직전에 사용자 창을 모두 덮는다(`veil.rs`): 크로미움은 브라우저(탭)를 하나씩 닫아, 창마다 다음 탭을 골라 그리는 것이 차례로 보였다.
/// 이탈 확인 창이 떠 있는 탭의 창은 덮지 않는다. 작업공간 창(숨김), 정하지 않은 창, 화면에 없는 창, 최소화된 창은 그대로 둔다.
/// 세션은 이미 마지막으로 저장했다(`begin_quit`). 덮기는 투명도와 마우스만 바꾸므로 창 자리·상태와 활성 탭은 그대로다. 이미 덮인 창은 건너뛴다.
fn cover_windows() {
    use objc2::msg_send;
    use objc2::runtime::{AnyObject, Bool};
    // 사용자가 답할 질문(저장 안 됨 경고, 다운로드 확인)이 떠 있으면 덮지 않는다: 질문은 창에 붙은 시트라 그 창을 덮으면 보이지도 눌리지도 않아 끝내기가 영영 멈춘다.
    // (마지막 이탈 확인 창에 "나가기"로 답하면 지켜보기가 다음으로 넘어가 저장 안 됨 경고를 띄운 바로 뒤에, 같은 지켜보기가 확인 창 때문에 걷었던 창을 다시 덮으려 한다.)
    // 답이 "종료"면 닫기 직전에 덮는다(`close_after_settle`)
    if USER_PENDING.load(Ordering::SeqCst) {
        return;
    }
    // 확인 창이 떠 있는 탭: CDP 알림에 오른 것과, 크로미움이 알려 왔지만 CDP 알림이 아직 따라오지 않은 것(`Quit::opening`)
    let mut prompting = crate::engine::controller().map(|c| c.open_unload_prompts()).unwrap_or_default();
    if let Some(t) = state().as_ref().and_then(|q| q.opening.clone()) {
        prompting.push(t);
    }
    let tabs: Vec<(usize, Option<String>)> = {
        let Some(h) = Handler::instance() else { return };
        let h = h.lock().expect("Failed to lock Handler");
        h.browsers().iter().map(|b| (crate::handler::window_of(b) as usize, h.target_of(b.identifier()))).collect()
    };
    let mut covered = 0;
    for w in windows_to_cover(&tabs, &prompting) {
        let w = w as *mut AnyObject;
        if !(crate::hidden_ws::is_user_window(w) || crate::hidden_ws::is_shown(w)) {
            continue;
        }
        // SAFETY: 열린 브라우저의 창(NSWindow)에 보내는 표준 조회, 메인 스레드.
        let (visible, mini): (Bool, Bool) = unsafe { (msg_send![w, isVisible], msg_send![w, isMiniaturized]) };
        if visible.as_bool() && !mini.as_bool() && crate::veil::cover(w, crate::veil::Why::Quit) {
            covered += 1;
        }
    }
    if covered > 0 {
        // 탭을 닫기 전에 덮은 것이 창 서버에 닿게 한다(닫기가 먼저 닿으면 덮지 못한 창이 하나씩 사라진다)
        crate::veil::commit();
        note(format!("quit: covered {covered} window(s) before closing their tabs"));
    }
}

/// 덮을 창들: 탭(창, 대상 id)이 든 창 가운데, 확인 창이 떠 있는 탭(`prompting`)이 하나라도 든 창은 뺀다. 창 0(정하지 않은 창)도 뺀다. 처음 나온 차례대로, 한 번씩.
fn windows_to_cover(tabs: &[(usize, Option<String>)], prompting: &[String]) -> Vec<usize> {
    let keep: Vec<usize> = tabs.iter().filter(|(_, t)| t.as_ref().is_some_and(|t| prompting.contains(t))).map(|(w, _)| *w).collect();
    let mut out = Vec::new();
    for (w, _) in tabs {
        if *w != 0 && !keep.contains(w) && !out.contains(w) {
            out.push(*w);
        }
    }
    out
}

/// 끝내기가 덮은 창을 모두 걷는다: 끝내기가 취소됐거나 사용자가 답할 질문을 띄운다.
fn uncover_windows() {
    let n = crate::veil::uncover_quit();
    if n > 0 {
        note(format!("quit: uncovered {n} window(s)"));
    }
}

/// 창 핸들(`NSView`)이 든 `NSWindow`의 최소화를 풀고, 앱을 활성화하고, 창을 키 창으로 맨 앞에 올린다. 결과를 글로 돌려준다(로그용).
#[cfg(target_os = "macos")]
fn bring_window_front(handle: *mut std::ffi::c_void) -> String {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    if handle.is_null() {
        return "no window handle".into();
    }
    // SAFETY: CEF가 준 `NSView`(또는 `NSWindow`)와 AppKit의 표준 메시지만 쓴다. 메인 스레드에서 부른다.
    unsafe {
        let obj = &*(handle as *mut AnyObject);
        let is_window: Bool = msg_send![obj, isKindOfClass: class!(NSWindow)];
        let window: *mut AnyObject = if is_window.as_bool() { handle as *mut AnyObject } else { msg_send![obj, window] };
        let Some(window) = window.as_ref() else { return "no window".into() };
        let nil = std::ptr::null::<AnyObject>();
        let was_mini: Bool = msg_send![window, isMiniaturized];
        if was_mini.as_bool() {
            let _: () = msg_send![window, deminiaturize: nil];
        }
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, activateIgnoringOtherApps: Bool::YES];
        let _: () = msg_send![window, makeKeyAndOrderFront: nil];
        let key: Bool = msg_send![window, isKeyWindow];
        let visible: Bool = msg_send![window, isVisible];
        format!("activate app requested, window ordered front (was minimized {}, visible {}, key {})", was_mini.as_bool(), visible.as_bool(), key.as_bool())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// 끝내기 시계(`CLOCK_RESTART_MS`·`HEARTBEAT_MS`)를 적고 그 값을 그대로 견주는 시험은 한 번에 하나만 돈다:
    /// 저장 표지를 놓는 시험이 시계를 다시 세면 시계 시험의 "그대로다"가 깨진다(부하가 있으면 다섯 번에 한 번꼴)
    static CLOCK_TURN: Mutex<()> = Mutex::new(());

    /// 숨은 작업공간 창과 동결 중인 탭의 이탈 확인 창은 기본 시트로 뜨지 않고(포커스 가로채기), 사용자가 보는 탭과 끝내는 중 사용자가 쥔 작업공간의 탭만 기본 창으로 뜬다.
    #[test]
    fn native_unload_dialog_is_kept_for_what_the_user_sees() {
        use UnloadAction::*;
        // (hidden, quitting, target_known, agent_controlled, quiet_closing, shutting_down, freezing)
        let d = decide_unload_action;
        assert_eq!(d(true, false, true, true, true, false, false), LeaveNow, "hidden agent tab closing quietly");
        assert_eq!(d(true, false, true, true, false, true, false), LeaveNow, "hidden agent tab while the app shuts down");
        assert_eq!(d(true, false, true, true, false, false, false), DeferToCdp, "hidden agent tab navigating");
        assert_eq!(d(true, false, false, false, false, false, false), DeferToCdp, "hidden window, unknown target");
        assert_eq!(d(true, true, true, false, false, false, false), Native, "hidden user-held workspace while quitting");
        assert_eq!(d(false, false, true, false, false, false, true), DeferToCdp, "visible tab being frozen");
        assert_eq!(d(false, true, true, false, false, false, true), Native, "visible tab being frozen while quitting");
        assert_eq!(d(false, false, true, false, false, false, false), Native, "ordinary user tab");
    }

    /// 첫 탭에 "나가기", 둘째 탭에 "머물기"면 아무것도 닫히지 않아야 한다: 묻는 단계는 탭을 닫지 않고 "나가기"만 적는다.
    /// 모두 "나가기"로 답한 뒤 닫기 단계에서 그 탭이 확인 창을 다시 요청하면 사용자에게 두 번 묻지 않고 대신 답한다. 답하지 않은 탭과 묻는 단계의 창은 사용자에게 보인다.
    #[test]
    fn only_a_leave_the_user_gave_to_the_same_document_is_answered_while_closing() {
        let mut c = Consent::default();
        // 7: 확인 창이 떴고 "나가기"로 답했다. 8: 처리기는 있지만 창 없이 지났다. 9: 확인 창에 답한 뒤 다른 문서로 바뀌었다
        c.dialog_shown(true, 7);
        assert!(c.probe_passed(7));
        assert!(!c.probe_passed(8), "passing the probe without a prompt is not the user's answer");
        c.dialog_shown(true, 9);
        assert!(c.probe_passed(9));
        c.document_changed(9);
        // 닫기 단계의 창(닫기가 띄운 것)은 사용자가 본 묻기의 창이 아니다
        c.dialog_shown(false, 8);
        assert!(c.leaves_without_asking(true, 7));
        assert!(!c.leaves_without_asking(false, 7), "while asking, the prompt belongs to the user");
        assert!(!c.leaves_without_asking(true, 8), "a tab that showed no prompt is asked when it prompts while closing");
        assert!(!c.leaves_without_asking(true, 9), "the answer belonged to the document the tab has left");
        // 창이 뜬 뒤 묻기가 닿기 전에 문서가 바뀌었다: 새 문서의 묻기는 창 없이 지난 것이다
        c.dialog_shown(true, 10);
        c.document_changed(10);
        assert!(!c.probe_passed(10));
        assert!(PROBE_URL.starts_with(crate::scheme_reg::SCHEME), "the probe stays on the app's own scheme and never reaches the network");
    }

    #[test]
    fn sync_flush_leaves_time_for_the_final_save_and_leave_prompt_probe() {
        let elapsed = ms(2_500);
        let budget = sync_flush_budget(elapsed, false);
        assert_eq!(budget, ms(650));
        assert!(elapsed + budget + ms(REFRESH_MS + PROBE_MS) < ms(PLAN_MS));
        assert_eq!(sync_flush_budget(ms(4_000), false), Duration::ZERO);
        assert_eq!(sync_flush_budget(ms(2_000), true), Duration::ZERO);
    }

    /// 쓰지 못한 마지막 세션은 UI 스레드가 아니라 뒤에서 다시 써 보고(`StartRetry`), 그동안 닫기는 기다리며(`Wait`), 안 됐거나 한도 안에 끝나지 않으면 묻는다(`Ask`).
    /// "종료"로 답했거나 디스크에 있으면 이어 간다. 예전에는 UI 스레드에서 동기로 다시 써서 멈춘 디스크가 앱을 멈췄다(감시 스레드도 질문 중에는 끝내지 않는다).
    #[test]
    fn an_unwritten_session_is_retried_off_the_ui_thread_before_asking() {
        assert_eq!(session_step(false, false, None), SessionStep::Proceed);
        assert_eq!(session_step(true, true, None), SessionStep::Proceed, "the user chose to quit anyway");
        assert_eq!(session_step(true, false, None), SessionStep::StartRetry);
        assert_eq!(session_step(true, false, Some(Retry::Running)), SessionStep::Wait);
        assert_eq!(session_step(true, false, Some(Retry::Failed)), SessionStep::Ask);
        assert_eq!(session_step(false, false, Some(Retry::Failed)), SessionStep::Proceed, "written in the meantime");
    }

    /// 다시 쓰기가 멈춰도(잠금에 걸렸다) 한도 시간이 지나면 실패로 답이 나와 경고가 뜬다: 쓰기는 그것만 도는 스레드에서 하고, 한도는 받는 쪽이 잰다.
    /// 예전에는 쓰기와 한도 시간이 같은 런타임에 있어, 멈춘 쓰기를 기다리는 다른 저장이 일꾼을 모두 막으면 한도 시간이 끝나지 않았다.
    #[test]
    fn a_stalled_session_retry_cannot_hold_back_the_warning() {
        let gate = std::sync::Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let g = gate.clone();
        let rx = retry_off_runtime(move || {
            let _wait = g.lock().unwrap();
            true
        });
        let limit = Duration::from_millis(SESSION_RETRY_MS);
        assert_eq!(retry_outcome(rx.try_recv(), Duration::from_millis(500), limit), None, "still waiting within the limit");
        assert_eq!(retry_outcome(rx.try_recv(), limit, limit), Some(false), "past the limit the stalled write counts as failed");
        drop(held);
        let done = retry_off_runtime(|| true);
        let got = done.recv_timeout(Duration::from_secs(2)).map_err(|_| std::sync::mpsc::TryRecvError::Empty);
        assert_eq!(retry_outcome(got, Duration::ZERO, limit), Some(true));
        let gone = retry_off_runtime(|| panic!("the retry thread died"));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(retry_outcome(gone.try_recv(), Duration::ZERO, limit), Some(false), "a vanished thread is a failure");
    }

    /// 끝내기 취소(`cancelled`: 크로미움의 취소, 컨트롤러가 알아챈 "머물기", 질문의 취소가 모두 이것을 부른다)는 끝내는 중 표시를 내린다.
    #[test]
    fn every_quit_cancel_clears_the_quit_state() {
        let _turn = crate::handler::QUIT_FLAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::handler::set_quit_requested(true);
        cancelled();
        assert!(!crate::handler::quit_requested() && state().is_none());
    }

    /// 사용자가 마지막 창을 닫는 중에 독의 "종료"를 고르면, 끝내기가 세션을 마지막으로 저장하기 전(값 읽기를 기다리는 중)에 마지막 탭이 사라져 루프를 끝내라는 요청이 온다.
    /// 그 요청을 따르면 마지막 저장 없이 프로세스가 끝나 다음 실행이 낡은 상태를 되살린다. 끝내기가 마지막 저장을 마칠 때까지 미룬다(`close_after_settle`이 이어서 끝낸다).
    #[test]
    fn the_last_tab_closing_before_the_final_saves_does_not_end_the_loop() {
        assert!(loop_end_must_wait(true, false), "a quit is still reading and saving: ending the loop now would skip the final save");
        assert!(!loop_end_must_wait(true, true), "the final saves are done: the loop may end");
        // 끝내기 시도가 없다(컨트롤러 없이 도는 앱, 루프를 끝내는 다른 길): 그대로 끝낸다
        assert!(!loop_end_must_wait(false, false));
    }

    #[test]
    fn a_visible_prompt_or_question_never_lets_the_quit_push_on() {
        // 보이는 확인 창이나 사용자가 답할 질문이 있으면 시계가 아무리 흘러도 건너뛰지 않는다
        for phase in [Phase::Planning, Phase::WaitingForTab, Phase::Between, Phase::Closing] {
            for forced in 0..3 {
                assert_eq!(decide(phase, ms(10 * 60 * 1000), true, forced, false), Step::Wait, "{phase:?}");
                assert_eq!(decide(phase, ms(10 * 60 * 1000), true, forced, true), Step::Wait, "{phase:?} hurried");
            }
        }
    }

    #[test]
    fn a_tab_that_never_asks_is_skipped_after_the_stall_time() {
        assert_eq!(decide(Phase::WaitingForTab, ms(STALL_MS - 1), false, 0, false), Step::Wait);
        assert_eq!(decide(Phase::WaitingForTab, ms(STALL_MS), false, 0, false), Step::SkipStalledTab);
        // 서두르면 더 일찍
        assert_eq!(decide(Phase::WaitingForTab, ms(HURRY_STALL_MS), false, 0, true), Step::SkipStalledTab);
        assert_eq!(decide(Phase::WaitingForTab, ms(HURRY_STALL_MS), false, 0, false), Step::Wait);
    }

    #[test]
    fn closing_escalates_to_a_forced_close_then_the_end_of_the_loop() {
        assert_eq!(decide(Phase::Closing, ms(FORCE_MS - 1), false, 0, false), Step::Wait);
        assert_eq!(decide(Phase::Closing, ms(FORCE_MS), false, 0, false), Step::ForceClose);
        // 강제로 닫은 뒤에는 같은 단계를 되풀이하지 않고 루프를 끝낸다
        assert_eq!(decide(Phase::Closing, ms(LOOP_MS - 1), false, 1, false), Step::Wait);
        assert_eq!(decide(Phase::Closing, ms(LOOP_MS), false, 1, false), Step::EndLoop);
        assert_eq!(decide(Phase::Closing, ms(60_000), false, 2, false), Step::Wait);
    }

    #[test]
    fn planning_is_given_up_but_the_waits_that_belong_to_the_user_are_not() {
        assert_eq!(decide(Phase::Planning, ms(PLAN_MS - 1), false, 0, false), Step::Wait);
        assert_eq!(decide(Phase::Planning, ms(PLAN_MS), false, 0, false), Step::EndPlanning);
        // 다음 탭을 고르는 사이(탭을 닫기 전의 질문에 답하기를 기다리는 동안 포함)는 밀고 나가지 않는다
        assert_eq!(decide(Phase::Between, ms(60_000), false, 0, false), Step::Wait);
    }

    /// 세션과 닫기 직전의 저장이 같이 끝난(`session_saved`) 시계, 이탈 확인 창 없음.
    fn clock(silent: u64, since_loop_end: Option<u64>, since_loop_return: Option<u64>, saving_for: Option<u64>, session_saved: bool) -> Clock {
        Clock { silent, since_loop_end, since_loop_return, saving_for, session_saved, final_saved: session_saved, final_failed: false, leave_prompt: false }
    }

    fn exit(saved: bool, cause: Cause) -> Reaper {
        Reaper::Exit { saved, cause }
    }

    #[test]
    fn the_reaper_never_ends_the_process_while_the_final_saves_run() {
        // 저장이 도는 동안은 UI 스레드가 얼마나 조용하든, 루프가 얼마나 끝나지 않든 끝내지 않는다(느린 디스크의 큰 작업공간)
        let long = Some(SHUTDOWN_LIMIT_MS * 10);
        for session_saved in [false, true] {
            for (end, ret) in [(None, None), (long, None), (long, long)] {
                let c = clock(HEARTBEAT_LIMIT_MS * 10, end, ret, Some(HEARTBEAT_LIMIT_MS * 3), session_saved);
                assert_eq!(reaper_step(&c), Reaper::Wait, "{c:?}");
            }
        }
        // 그래도 저장이 영영 끝나지 않으면 끝낸다. 저장이 끝나지 않았으므로 표지는 남긴다(세션 저장이 끝났다고 적혀 있어도 도는 저장은 작업공간일 수 있다)
        assert_eq!(reaper_step(&clock(0, None, None, Some(SAVE_LIMIT_MS - 1), true)), Reaper::Wait);
        assert_eq!(reaper_step(&clock(0, None, None, Some(SAVE_LIMIT_MS), true)), exit(false, Cause::SaveStuck));
    }

    #[test]
    fn the_reaper_clears_the_run_marker_only_after_the_session_is_saved() {
        assert_eq!(reaper_step(&clock(HEARTBEAT_LIMIT_MS - 1, None, None, None, true)), Reaper::Wait);
        assert_eq!(reaper_step(&clock(HEARTBEAT_LIMIT_MS, None, None, None, true)), exit(true, Cause::UiSilent));
        // 세션 저장이 끝나지 않은 채 UI 스레드가 멈췄다: 끝내되 실행 표지는 지우지 않는다
        assert_eq!(reaper_step(&clock(HEARTBEAT_LIMIT_MS, None, None, None, false)), exit(false, Cause::UiSilent));
        // 루프가 끝난 뒤의 마무리(`CefShutdown`)에는 더 오래 기다린다: 그동안 지켜보기는 돌지 않아 UI 스레드는 조용하다
        assert_eq!(reaper_step(&clock(HEARTBEAT_LIMIT_MS, Some(HEARTBEAT_LIMIT_MS), Some(HEARTBEAT_LIMIT_MS), None, true)), Reaper::Wait);
        assert_eq!(reaper_step(&clock(SHUTDOWN_LIMIT_MS, Some(SHUTDOWN_LIMIT_MS), Some(SHUTDOWN_LIMIT_MS), None, true)), exit(true, Cause::ShutdownStuck));
        assert_eq!(reaper_step(&clock(SHUTDOWN_LIMIT_MS, Some(SHUTDOWN_LIMIT_MS), Some(SHUTDOWN_LIMIT_MS), None, false)), exit(false, Cause::ShutdownStuck));
    }

    /// 실제 보고(2026-11-20): 탭이 0개 남아 루프를 끝내라고 했는데 크로미움이 루프를 끝내지 않았다. 지켜보기가 150ms마다 돌아 UI 스레드는 조용하지 않았고,
    /// 감시 스레드는 침묵만 세어 1분이 넘도록 끝내지 않았다. 이제는 끝내라고 한 때부터 센다.
    #[test]
    fn a_message_loop_that_never_ends_is_cut_although_the_ui_thread_keeps_running() {
        // UI 스레드는 늘 살아 있다(지켜보기가 방금 돌았다)
        assert_eq!(reaper_step(&clock(0, Some(LOOP_RETURN_LIMIT_MS - 1), None, None, true)), Reaper::Wait);
        assert_eq!(reaper_step(&clock(0, Some(LOOP_RETURN_LIMIT_MS), None, None, true)), exit(true, Cause::LoopNotEnding));
        assert_eq!(reaper_step(&clock(0, Some(60_000), None, None, true)), exit(true, Cause::LoopNotEnding));
        // 세션이 저장되지 않았으면(있을 수 없는 차례지만) 표지를 남긴다
        assert_eq!(reaper_step(&clock(0, Some(LOOP_RETURN_LIMIT_MS), None, None, false)), exit(false, Cause::LoopNotEnding));
        // 루프가 끝나 마무리가 돌면 그 시계로 바뀐다: 끝내라고 한 지 오래됐어도 마무리에는 `SHUTDOWN_LIMIT_MS`를 준다
        assert_eq!(reaper_step(&clock(0, Some(LOOP_RETURN_LIMIT_MS * 2), Some(1000), None, true)), Reaper::Wait);
        // 루프를 끝내라고 하기 전에는 UI 스레드가 살아 있는 한 끝내지 않는다(사용자의 확인 창을 기다릴 수 있다)
        assert_eq!(reaper_step(&clock(0, None, None, None, true)), Reaper::Wait);
        // 강제 종료가 정상 종료보다 늦게 끝나는 일은 없다: 루프가 끝나지 않는 쪽이 UI 멈춤보다 먼저 끝낸다
        assert!(LOOP_RETURN_LIMIT_MS < HEARTBEAT_LIMIT_MS && LOOP_STUCK_MS < LOOP_RETURN_LIMIT_MS);
    }

    #[test]
    fn after_the_loop_was_asked_to_end_the_watch_acts_once_and_never_pushes_the_tabs_again() {
        assert_eq!(after_loop_end(ms(LOOP_STUCK_MS - 1), false, false), Step::Wait);
        assert_eq!(after_loop_end(ms(LOOP_STUCK_MS), false, false), Step::LoopStuck);
        // 한 번 했으면 다시 하지 않는다(남은 것을 한 번만 남기고 탭을 한 번만 닫는다)
        assert_eq!(after_loop_end(ms(LOOP_STUCK_MS * 10), true, false), Step::Wait);
    }

    /// 레드팀(2026-11-20, 2): 루프를 끝내라고 한 뒤 뜬 이탈 확인 창을 2초 뒤의 닫기가 무시하고 탭을 CDP로 닫았다.
    #[test]
    fn a_leave_prompt_or_question_stops_the_close_after_the_loop_end_request() {
        for since in [LOOP_STUCK_MS, LOOP_STUCK_MS * 10, 10 * 60 * 1000] {
            assert_eq!(after_loop_end(ms(since), false, true), Step::Wait, "{since}");
        }
    }

    /// 레드팀(2026-11-20, 2): 6초 감시가 이탈 확인 창을 사용자가 답할 것으로 보지 않았다.
    #[test]
    fn the_reaper_never_cuts_a_running_loop_while_a_leave_prompt_is_open() {
        let mut c = clock(0, Some(10 * 60 * 1000), None, None, true);
        c.leave_prompt = true;
        assert_eq!(reaper_step(&c), Reaper::Wait);
        // 확인 창이 닫히면 시계를 다시 센다(`exit_clock_from`): 닫힌 때부터 `LOOP_RETURN_LIMIT_MS`
        assert_eq!(exit_clock_from(1_000, 50_000, true), Some(50_000));
        c.leave_prompt = false;
        c.since_loop_end = Some(LOOP_RETURN_LIMIT_MS - 1);
        assert_eq!(reaper_step(&c), Reaper::Wait);
        c.since_loop_end = Some(LOOP_RETURN_LIMIT_MS);
        assert_eq!(reaper_step(&c), exit(true, Cause::LoopNotEnding));
        // 응답 없는 UI 스레드(아무도 답할 수 없다)는 예전처럼 끝낸다
        let mut c = clock(HEARTBEAT_LIMIT_MS, None, None, None, true);
        c.leave_prompt = true;
        assert_eq!(reaper_step(&c), exit(true, Cause::UiSilent));
    }

    /// 레드팀(2026-11-20, 2): 미뤄 둔 CDP 닫기가 "머물기"로 취소된 뒤에도 탭을 닫았다.
    #[test]
    fn a_queued_close_runs_only_while_the_same_quit_goes_on_and_nobody_is_answering() {
        assert!(queued_close_may_run(true, true, true, false));
        // 머물기: 컨트롤러가 종료를 되돌렸거나, 끝내는 중이라는 표시가 내려갔거나, 새 시도로 바뀌었다
        assert!(!queued_close_may_run(true, false, true, false));
        assert!(!queued_close_may_run(false, true, true, false));
        assert!(!queued_close_may_run(true, true, false, false));
        // 이탈 확인 창이나 질문이 떠 있다
        assert!(!queued_close_may_run(true, true, true, true));
    }

    /// 레드팀(2026-11-20, 3): 마지막 탭이 닫혀 루프를 끝내라고 한 때부터 6초를 세어, 늦게 답한 다운로드 확인 뒤의 저장이 시작되기 전에 끝낼 수 있었다.
    #[test]
    fn the_exit_clock_starts_only_after_the_final_saves() {
        // 루프를 끝내라고 했어도 저장이 아직이면 시계가 돌지 않는다(다운로드 확인에 답하기 전, 닫은 탭 목록 복사·작업공간 저장 전)
        assert_eq!(exit_clock_from(1_000, 0, false), None);
        assert_eq!(exit_clock_from(1_000, 90_000, false), None);
        // 루프를 끝내라고 하기 전에는 저장이 끝나도 돌지 않는다
        assert_eq!(exit_clock_from(0, 90_000, true), None);
        // 저장이 끝난 때(늦게 답한 뒤)부터 센다: 마지막 탭이 닫힌 때(1초)가 아니다
        assert_eq!(exit_clock_from(1_000, 90_000, true), Some(90_000));
        // 저장이 먼저 끝나고 그 뒤에 루프를 끝내라고 했으면 그때부터
        assert_eq!(exit_clock_from(5_000, 4_000, true), Some(5_000));
        // 저장이 끝나지 않은 감시 스레드의 시계(`since_loop_end` 없음)는 UI 스레드가 살아 있는 한 끝내지 않는다
        assert_eq!(reaper_step(&clock(0, None, None, None, true)), Reaper::Wait);
        // 저장 중(`SaveGuard`)이면 무엇보다 먼저 기다린다
        assert_eq!(reaper_step(&clock(0, Some(60_000), None, Some(1), true)), Reaper::Wait);
    }

    /// 사용자가 답할 것이 닫히는 순간 끝내기 시계를 다시 센다. 뜨는 것은 시계를 건드리지 않는다(떠 있는 동안은 기다린다).
    #[test]
    fn closing_a_prompt_or_question_restarts_the_exit_clock() {
        let _turn = CLOCK_TURN.lock().unwrap_or_else(|e| e.into_inner());
        let _ = now_ms();
        // 다른 시험이 읽는 UI 스레드의 침묵 값(`HEARTBEAT_MS`)보다 작은 값을 적지 않게 조금 기다린다
        std::thread::sleep(ms(40));
        CLOCK_RESTART_MS.store(0, Ordering::SeqCst);
        set_leave_prompt(true);
        assert_eq!(CLOCK_RESTART_MS.load(Ordering::SeqCst), 0);
        set_leave_prompt(false);
        let after_prompt = CLOCK_RESTART_MS.load(Ordering::SeqCst);
        assert!(after_prompt > 0);
        // 닫힌 채로 다시 알려도 시계는 그대로다(지켜보기가 150ms마다 알린다)
        std::thread::sleep(ms(5));
        set_leave_prompt(false);
        assert_eq!(CLOCK_RESTART_MS.load(Ordering::SeqCst), after_prompt);
        set_user_pending(true);
        assert_eq!(CLOCK_RESTART_MS.load(Ordering::SeqCst), after_prompt);
        set_user_pending(false);
        assert!(CLOCK_RESTART_MS.load(Ordering::SeqCst) > after_prompt);
    }

    /// 레드팀(2026-11-20, 1): 쿠키를 다 썼다는 답 없이 끝내며 실행 표지를 지웠다.
    #[test]
    fn the_run_marker_is_cleared_only_when_every_save_and_the_cookie_write_finished() {
        // 루프가 도는 채로 끝낸다: 세션과 닫기 직전의 저장, 쿠키까지 끝났어야 지운다
        for cause in [Cause::LoopNotEnding, Cause::UiSilent] {
            assert!(clears_marker(true, cause, true), "{cause:?}");
            assert!(!clears_marker(true, cause, false), "{cause:?} without the cookie write");
            assert!(!clears_marker(false, cause, true), "{cause:?} without the saves");
        }
        assert!(!clears_marker(false, Cause::SaveStuck, true));
        // 루프가 끝난 뒤의 마무리가 멈췄다: 쿠키는 마무리가 쓰던 중이라 세션 저장만 본다(예전과 같다)
        assert!(clears_marker(true, Cause::ShutdownStuck, false));
        assert!(!clears_marker(false, Cause::ShutdownStuck, true));
        // 닫기 직전의 저장이 끝나지 않았으면 세션이 저장됐어도 저장이 끝난 것으로 치지 않는다
        let mut c = clock(0, Some(LOOP_RETURN_LIMIT_MS), None, None, true);
        c.final_saved = false;
        assert_eq!(reaper_step(&c), exit(false, Cause::LoopNotEnding));
        c.since_loop_end = None;
        c.silent = HEARTBEAT_LIMIT_MS;
        assert_eq!(reaper_step(&c), exit(false, Cause::UiSilent));
    }

    /// 레드팀(2026-11-20, 4): 감시 스레드가 루프가 아직이라고 읽은 직후 루프가 끝나 마무리가 시작되면 그 마무리 도중에 `_exit`할 수 있었다.
    #[test]
    fn only_one_side_ends_the_message_loop() {
        // 메인 스레드가 이기면 감시 스레드는 끝내지 못하고 마무리 시계로 바꾼다
        let s = AtomicU8::new(LOOP_RUNNING);
        assert!(claim_return(&s));
        assert!(!claim_exit(&s));
        assert_eq!(s.load(Ordering::SeqCst), LOOP_RETURNED);
        // 감시 스레드가 끝내기를 정하면 메인 스레드는 마무리를 시작하지 않는다
        let s = AtomicU8::new(LOOP_RUNNING);
        assert!(claim_exit(&s));
        assert!(confirm_exit(&s));
        assert!(!claim_return(&s));
        assert!(!claim_exit(&s), "the watchdog claims once");
        assert_eq!(s.load(Ordering::SeqCst), LOOP_EXITING);
        // 동시에 다투어도 늘 정확히 한쪽만 이긴다(감시 스레드는 잠정 결정과 확정을 함께 해야 이긴다)
        for _ in 0..200 {
            let s = std::sync::Arc::new(AtomicU8::new(LOOP_RUNNING));
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let (s2, b2) = (s.clone(), barrier.clone());
            let main = std::thread::spawn(move || {
                b2.wait();
                claim_return(&s2)
            });
            barrier.wait();
            let reaper = claim_exit(&s) && confirm_exit(&s);
            let main = main.join().unwrap();
            assert!(main ^ reaper, "main {main}, reaper {reaper}");
        }
        // 루프가 끝난 뒤에는 저장된 시계가 무엇이든 마무리 시계만 본다
        assert_eq!(reaper_step(&clock(0, Some(LOOP_RETURN_LIMIT_MS * 3), Some(0), None, true)), Reaper::Wait);
    }

    fn standing(same_attempt: bool, quit_requested: bool, user_pending: bool, leave_prompt: bool) -> Standing {
        Standing { same_attempt, quit_requested, user_pending, leave_prompt }
    }

    /// 레드팀(2026-11-20, 2차 1): 감시 스레드가 끝내기로 한 뒤 쿠키를 5초 기다리고는 다시 보지 않고 `_exit`했다. 그 사이 이탈 확인 창이 뜨거나 머물기로 취소돼도 끝냈다.
    #[test]
    fn the_watchdog_stands_down_when_a_prompt_opens_or_the_quit_is_cancelled_while_it_waits() {
        let calm = standing(true, true, false, false);
        for cause in [Cause::LoopNotEnding, Cause::UiSilent, Cause::SaveStuck] {
            assert!(!stands_down(cause, false, calm), "{cause:?}");
            // 머물기(끝내기 표시가 내려갔다, 감시가 꺼졌다), 취소 뒤 새 끝내기(차례가 바뀌었다), 질문
            assert!(stands_down(cause, false, standing(true, false, false, false)), "{cause:?}");
            assert!(stands_down(cause, false, standing(false, true, false, false)), "{cause:?}");
            assert!(stands_down(cause, false, standing(true, true, true, false)), "{cause:?}");
            // 기다리는 사이 새로 뜬 이탈 확인 창
            assert!(stands_down(cause, false, standing(true, true, false, true)), "{cause:?}");
        }
        // 루프가 끝나지 않는 것은 이탈 확인 창이 떠 있으면 언제나 기다린다
        assert!(stands_down(Cause::LoopNotEnding, true, standing(true, true, false, true)));
        // UI 스레드가 멈춰 끝내는 것은 끝내기로 할 때 이미 떠 있던 확인 창은 기다리지 않는다(멈춘 UI 스레드는 답을 처리하지 못한다, 예전과 같다)
        assert!(!stands_down(Cause::UiSilent, true, standing(true, true, false, true)));

        // 쿠키를 기다리는 동안 확인 창이 뜨면 기다림을 그치고, 잠정 결정을 되돌린다: 루프는 계속 돈다
        let s = AtomicU8::new(LOOP_RUNNING);
        assert!(claim_exit(&s));
        let t0 = std::time::Instant::now();
        let opens = || t0.elapsed() >= ms(60);
        assert_eq!(wait_while_claimed(&s, 5_000, || None, opens), Waited::StandDown);
        assert!(t0.elapsed() < ms(2_000), "stood down promptly");
        assert_eq!(confirm_exit_now(&s, opens), Claim::StoodDown);
        assert_eq!(s.load(Ordering::SeqCst), LOOP_RUNNING);

        // 쿠키 답이 온 뒤 `_exit` 바로 앞에서 확정한 그 순간에 확인 창이 떴다: 확정을 되돌리고 메인 스레드가 나중에 마무리를 맡을 수 있다
        let s = AtomicU8::new(LOOP_RUNNING);
        assert!(claim_exit(&s));
        assert_eq!(wait_while_claimed(&s, 5_000, || Some(true), || false), Waited::Answered(true));
        let calls = std::cell::Cell::new(0);
        let late = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        assert_eq!(confirm_exit_now(&s, late), Claim::StoodDown);
        assert_eq!(s.load(Ordering::SeqCst), LOOP_RUNNING);
        assert!(claim_return(&s));

        // 아무 일도 없으면 확정한다
        let s = AtomicU8::new(LOOP_RUNNING);
        assert!(claim_exit(&s));
        assert_eq!(confirm_exit_now(&s, || false), Claim::Exit);
        assert_eq!(s.load(Ordering::SeqCst), LOOP_EXITING);
        // 답이 오지 않으면 정한 만큼만 기다린다
        let s = AtomicU8::new(LOOP_RUNNING);
        assert!(claim_exit(&s));
        assert_eq!(wait_while_claimed(&s, 50, || None, || false), Waited::TimedOut);
    }

    /// 레드팀(2026-11-20, 2차 3): 확인 창이 닫힐 때 표지를 먼저 내리고 시계를 나중에 다시 세어, 그 사이 감시 스레드가 "확인 창 없음 + 지난 시계"를 볼 수 있었다.
    #[test]
    fn a_closing_prompt_publishes_the_new_clock_before_the_flag_drops() {
        let flag = AtomicBool::new(false);
        let restarted = std::cell::Cell::new(0);
        // 뜨는 것은 시계를 건드리지 않는다
        set_flag(&flag, true, || restarted.set(restarted.get() + 1));
        assert!(flag.load(Ordering::SeqCst));
        assert_eq!(restarted.get(), 0);
        // 닫힐 때 새 시계를 적는 그 순간 표지는 아직 올라 있다
        set_flag(&flag, false, || {
            assert!(flag.load(Ordering::SeqCst), "the flag must still be up while the new clock is written");
            restarted.set(restarted.get() + 1);
        });
        assert!(!flag.load(Ordering::SeqCst));
        assert_eq!(restarted.get(), 1);
        // 닫힌 채로 다시 알려도 시계는 그대로다
        set_flag(&flag, false, || restarted.set(restarted.get() + 1));
        assert_eq!(restarted.get(), 1);
    }

    /// 레드팀(2026-11-20, 2차 4): 닫은 탭 목록 복사나 작업공간 저장이 실패해도 "끝났다"만 보고 정상 종료로 쳐 실행 표지를 지웠다.
    #[test]
    fn a_failed_final_save_keeps_the_run_marker() {
        let mut c = clock(0, Some(LOOP_RETURN_LIMIT_MS), None, None, true);
        c.final_failed = true;
        assert_eq!(reaper_step(&c), exit(false, Cause::LoopNotEnding));
        c.since_loop_end = None;
        c.silent = HEARTBEAT_LIMIT_MS;
        assert_eq!(reaper_step(&c), exit(false, Cause::UiSilent));
        // 루프가 끝난 뒤의 마무리가 멈춘 것도 실패한 저장이 있으면 표지를 남긴다
        let mut c = clock(0, None, Some(SHUTDOWN_LIMIT_MS), None, true);
        c.final_failed = true;
        assert_eq!(reaper_step(&c), exit(false, Cause::ShutdownStuck));
        assert!(!clears_marker(false, Cause::ShutdownStuck, true));
        // 실패하지 않았으면 예전과 같다
        c.final_failed = false;
        assert_eq!(reaper_step(&c), exit(true, Cause::ShutdownStuck));
    }

    /// 레드팀(2026-11-20, 2차 4): 감시 스레드가 `_exit` 앞에서 2초 때 부탁한 쿠키 쓰기의 답을 그대로 썼다. 이제 새로 부탁하고 그 답만 센다.
    #[test]
    fn the_watchdog_asks_for_a_fresh_cookie_write_and_counts_only_its_answer() {
        let w = AtomicU64::new(0);
        flush_new_round(&w);
        // 지켜보기의 부탁은 한 차례에 한 번
        let first = flush_take(&w, false).expect("first ask");
        assert_eq!(flush_take(&w, false), None);
        assert!(flush_answer(&w, first, true));
        assert_eq!(flush_outcome(&w, first), Some(true));
        // 감시 스레드는 답을 받은 뒤에도 새 차례로 다시 부탁한다: 아직 답이 없다
        let fresh = flush_take(&w, true).expect("fresh ask");
        assert_ne!(fresh, first);
        assert_eq!(flush_outcome(&w, fresh), None);
        // 앞 차례의 늦은 답은 새 차례를 끝난 것으로 적지 못한다
        assert!(!flush_answer(&w, first, true));
        assert_eq!(flush_outcome(&w, fresh), None);
        assert!(flush_answer(&w, fresh, true));
        assert_eq!(flush_outcome(&w, fresh), Some(true));
        // 실패로 적힌 차례는 실패다
        let failed = flush_take(&w, true).unwrap();
        assert!(flush_answer(&w, failed, false));
        assert_eq!(flush_outcome(&w, failed), Some(false));
        assert!(!flush_answer(&w, failed, true), "a late success after a failure is dropped");
        // 끝내기가 취소돼 새 시도가 열리면 옛 차례의 답은 버려지고, 기다리던 쪽은 끝난 것으로 보지 않는다
        let pending = flush_take(&w, true).unwrap();
        flush_new_round(&w);
        assert_eq!(flush_outcome(&w, pending), Some(false));
        assert!(!flush_answer(&w, pending, true));
        assert!(flush_take(&w, false).is_some(), "the new attempt may ask again");
    }

    /// 레드팀(2026-11-20, 2차 5): 감시 스레드가 끝내기로 하고 쿠키만 기다리는 사이 루프가 끝나면 메인 스레드가 멈춰 섰다(마무리 없이 `_exit`을 기다렸다).
    #[test]
    fn the_main_thread_takes_over_while_the_watchdog_only_waits_for_cookies() {
        let s = std::sync::Arc::new(AtomicU8::new(LOOP_RUNNING));
        assert!(claim_exit(&s));
        let s2 = s.clone();
        let main = std::thread::spawn(move || {
            std::thread::sleep(ms(40));
            claim_return(&s2)
        });
        let t0 = std::time::Instant::now();
        assert_eq!(wait_while_claimed(&s, 5_000, || None, || false), Waited::MainTookOver);
        assert!(t0.elapsed() < ms(2_000), "the watchdog stood down promptly");
        assert!(main.join().unwrap(), "the main thread won and runs the normal shutdown");
        assert_eq!(s.load(Ordering::SeqCst), LOOP_RETURNED);
        // 감시 스레드는 확정하지도 되돌리지도 못한다
        assert_eq!(confirm_exit_now(&s, || false), Claim::MainTookOver);
        assert_eq!(confirm_exit_now(&s, || true), Claim::MainTookOver);
        assert_eq!(s.load(Ordering::SeqCst), LOOP_RETURNED);
        // 감시 스레드가 끝내기를 정한 뒤에만 메인 스레드가 기다리고, 물러서면 그때 가져온다
        let s = AtomicU8::new(LOOP_RUNNING);
        assert!(claim_exit(&s) && confirm_exit(&s));
        assert!(!claim_return(&s));
        assert!(release_claim(&s, LOOP_EXITING));
        assert!(claim_return(&s));
    }

    /// 레드팀(2026-11-20, 2차 6): 루프가 끝난 뒤 마무리와 저장이 함께 멈추면, 저장 멈춤의 끝내기는 루프가 돌 때만 할 수 있어 프로세스가 영영 끝나지 않았다.
    #[test]
    fn a_stuck_save_and_a_stuck_shutdown_still_end_the_process() {
        // 저장이 제 한도를 넘었고 마무리도 제 한도를 넘었다: 끝낸다(표지는 남긴다)
        let c = clock(0, None, Some(SHUTDOWN_LIMIT_MS), Some(SAVE_LIMIT_MS), true);
        assert_eq!(reaper_step(&c), exit(false, Cause::SaveStuck));
        let c = clock(0, None, Some(SHUTDOWN_LIMIT_MS * 4), Some(SAVE_LIMIT_MS * 4), true);
        assert_eq!(reaper_step(&c), exit(false, Cause::SaveStuck));
        // 저장은 멈췄지만 마무리는 방금 시작했다: 마무리에 제 시간을 준다
        let c = clock(0, None, Some(SHUTDOWN_LIMIT_MS - 1), Some(SAVE_LIMIT_MS * 4), true);
        assert_eq!(reaper_step(&c), Reaper::Wait);
        // 저장이 아직 제 한도 안이면 마무리가 오래돼도 저장을 끊지 않는다
        let c = clock(0, None, Some(SHUTDOWN_LIMIT_MS * 4), Some(SAVE_LIMIT_MS - 1), true);
        assert_eq!(reaper_step(&c), Reaper::Wait);
        // 루프가 도는 채 저장이 멈춘 것은 예전처럼 저장 한도에서 끝낸다
        assert_eq!(reaper_step(&clock(0, None, None, Some(SAVE_LIMIT_MS), true)), exit(false, Cause::SaveStuck));
        let line = reaper_message(Cause::SaveStuck, &clock(0, None, Some(SHUTDOWN_LIMIT_MS), Some(SAVE_LIMIT_MS), true), false, false, false);
        assert!(line.contains("final save did not finish") && line.contains("ending the process"), "{line}");
    }

    #[test]
    fn the_exit_line_says_why_the_process_was_ended() {
        let c = clock(0, Some(LOOP_RETURN_LIMIT_MS), None, None, true);
        let line = reaper_message(Cause::LoopNotEnding, &c, true, true, true);
        assert!(
            line.contains("did not end the message loop") && line.contains("session saved true") && line.contains("cookies written true") && line.contains("run marker cleared true"),
            "{line}"
        );
        let line = reaper_message(Cause::ShutdownStuck, &c, false, false, false);
        assert!(line.contains("shutdown did not finish") && line.contains("session saved false") && line.contains("run marker cleared false"), "{line}");
        // 감시 스레드가 끝냈다는 흔적은 모두 "ending the process"를 담는다(GUI 흐름이 이 말로 가린다)
        for cause in [Cause::UiSilent, Cause::SaveStuck, Cause::LoopNotEnding, Cause::ShutdownStuck] {
            assert!(reaper_message(cause, &c, true, false, false).contains("ending the process"), "{cause:?}");
        }
    }

    /// 저장 표지는 쥐고 있는 동안만 저장 중으로 세고, 놓는 순간 UI 스레드의 침묵을 새로 센다.
    #[test]
    fn the_save_guard_counts_only_while_held_and_restarts_the_silence_when_released() {
        let _turn = CLOCK_TURN.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(SAVING.load(Ordering::SeqCst), 0);
        let _ = now_ms();
        std::thread::sleep(ms(30));
        HEARTBEAT_MS.store(0, Ordering::SeqCst);
        let a = SaveGuard::new();
        let b = SaveGuard::new();
        assert_eq!(SAVING.load(Ordering::SeqCst), 2);
        drop(a);
        assert_eq!(SAVING.load(Ordering::SeqCst), 1);
        drop(b);
        assert_eq!(SAVING.load(Ordering::SeqCst), 0);
        // 놓은 뒤에는 침묵을 놓은 때부터 센다(저장에 걸린 시간은 세지 않는다)
        assert!(HEARTBEAT_MS.load(Ordering::SeqCst) >= 30, "the heartbeat was refreshed on release");
    }

    #[test]
    fn a_window_with_an_open_leave_prompt_is_never_covered() {
        let t = |s: &str| Some(s.to_string());
        // 창 1에 탭 A·B, 창 2에 탭 C, 창 0(정하지 않은 창)에 탭 D, 창 3에 대상 id를 아직 모르는 탭
        let tabs = vec![(1, t("A")), (1, t("B")), (2, t("C")), (0, t("D")), (3, None)];
        assert_eq!(windows_to_cover(&tabs, &[]), vec![1, 2, 3]);
        // 앞 탭이 아닌 B에 확인 창이 떠 있어도 B가 든 창은 덮지 않는다
        assert_eq!(windows_to_cover(&tabs, &["B".to_string()]), vec![2, 3]);
        // 크로미움이 알려 온 확인 창(CDP 알림은 아직)과 CDP 알림에 오른 확인 창을 함께 건너뛴다
        assert_eq!(windows_to_cover(&tabs, &["C".to_string(), "A".to_string()]), vec![3]);
        // 이미 닫힌 탭의 확인 창은 아무 창도 붙들지 않는다
        assert_eq!(windows_to_cover(&tabs, &["Z".to_string()]), vec![1, 2, 3]);
    }

    /// 확인 창에 답하는 사이 다운로드가 시작돼 다운로드 질문이 떴다. 답하기 전에 지켜보기가 "나가기"로 사라진 탭을 보고 `advance`를 다시 불러도
    /// 이미 물었다는 표시를 답으로 여겨 남은 탭을 닫지 않는다. 답("종료")이 오면 그때 이어 간다.
    #[test]
    fn nothing_closes_while_a_quit_question_is_open() {
        let _turn = crate::handler::QUIT_FLAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        *state() = Some(Quit {
            generation: 1,
            stage: Stage::Prompting { queue: VecDeque::from([7, 8]), current: Some(6) },
            surfaced: None,
            revealed: None,
            opening: None,
            progress: now,
            left: None,
            forced: 0,
            hurry: false,
            stuck: false,
            downloads_asked: true,
            question_open: true,
            consent: Consent::default(),
        });
        advance();
        let untouched = matches!(state().as_ref(), Some(Quit { stage: Stage::Prompting { queue, current: Some(6) }, .. }) if queue.len() == 2);
        *state() = None;
        assert!(untouched, "an open question must hold the quit where it is");
    }

    #[test]
    fn the_download_question_names_the_count_in_both_languages() {
        assert_eq!(body_text(1, true), "지금 종료하면 진행 중인 다운로드가 취소됩니다.");
        assert_eq!(body_text(3, true), "지금 종료하면 진행 중인 다운로드 3개가 취소됩니다.");
        assert_eq!(body_text(1, false), "If you quit now, the download in progress will be canceled.");
        assert_eq!(body_text(2, false), "If you quit now, the 2 downloads in progress will be canceled.");
    }
}
