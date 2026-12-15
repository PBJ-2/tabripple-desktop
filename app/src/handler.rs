//! 브라우저 목록을 관리하고 마지막 창이 닫히면 메시지 루프를 끝내는 최소 핸들러.
//! CEF 공식 cefsimple 예제(tauri-apps/cef-rs examples/cefsimple)를 Chrome 스타일 전용으로 줄인 것이다.
//! Chrome UI로 새로 열리는 창·탭에도 같은 클라이언트가 쓰인다(`BrowserProcessHandler::default_client`).

use cef::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

static HANDLER_INSTANCE: OnceLock<Weak<Mutex<Handler>>> = OnceLock::new();

pub struct Handler {
    browser_list: Vec<Browser>,
    is_closing: bool,
    weak_self: Weak<Mutex<Self>>,
    /// CEF 브라우저 번호 → 그 탭의 CDP 대상 id(`Target.getTargetInfo`가 알려 준다). 에이전트가 가리킨 탭의 브라우저를 찾는 데 쓴다.
    targets: HashMap<i32, String>,
    /// 대상 id를 묻는 관찰자 등록: 브라우저가 닫힐 때까지 쥔다.
    probes: HashMap<i32, Registration>,
    /// "새 탭" 명령을 실행했고 그 탭의 브라우저가 만들어지기를 기다린다.
    waiting_create: Option<(Instant, Done)>,
    /// 만들어진 새 탭의 대상 id가 알려지기를 기다리는 요청(브라우저 번호별).
    awaiting_id: HashMap<i32, (Instant, Done)>,
    /// 브라우저(탭)마다 처음 본 창(NSWindow 포인터). 새 창에 든 탭이 그 창에서 태어난 탭(팝업)인지, 다른 창에서 옮겨 온 탭(탭 떼어 내기)인지 가린다
    /// (`workspace_of_new_window`). 작업공간이 있는 동안 탭 끌기 점검(`workspace_tabs_moved_to_user_windows`, 0.5초마다)과 새 창의 첫 표시 때 적는다.
    #[cfg(target_os = "macos")]
    home_window: HashMap<i32, usize>,
}

/// 새 탭 요청을 기다려 주는 시간. 넘기면 요청이 사라진 것으로 본다(다음 요청이 막히지 않게).
const NEW_TAB_PATIENCE: Duration = Duration::from_secs(8);
/// `Target.getTargetInfo`를 부를 때 쓰는 DevTools 메시지 번호(브라우저마다 따로 센다).
const PROBE_ID: i32 = 1;

impl Handler {
    pub fn instance() -> Option<Arc<Mutex<Self>>> {
        HANDLER_INSTANCE.get().and_then(|weak| weak.upgrade())
    }

    pub fn new() -> Arc<Mutex<Self>> {
        Arc::new_cyclic(|weak| {
            if let Err(instance) = HANDLER_INSTANCE.set(weak.clone()) {
                assert_eq!(instance.strong_count(), 0, "Replacing a viable instance");
            }
            Mutex::new(Self {
                browser_list: Vec::new(),
                is_closing: false,
                weak_self: weak.clone(),
                targets: HashMap::new(),
                probes: HashMap::new(),
                waiting_create: None,
                awaiting_id: HashMap::new(),
                #[cfg(target_os = "macos")]
                home_window: HashMap::new(),
            })
        })
    }

    /// 브라우저(탭 하나)가 만들어졌다(`AppFrameHandler`: 메인 프레임이 처음 생겼을 때). 이미 아는 브라우저면 false.
    fn browser_created(&mut self, browser: &Browser) -> bool {
        let id = browser.identifier();
        if self.browser_list.iter().any(|b| b.identifier() == id) {
            return false;
        }
        // 에이전트의 "새 탭" 명령이 만든 브라우저면 그 요청에 묶는다(대상 id는 곧 도착한다)
        if let Some((at, done)) = self.waiting_create.take() {
            if at.elapsed() < NEW_TAB_PATIENCE {
                self.awaiting_id.insert(id, (Instant::now(), done));
            } else {
                done(Err("timed out waiting for the new tab".into()));
            }
        }
        if self.browser_list.is_empty() && crate::testenv::incognito_on_start() {
            crate::testenv::open_incognito_later(browser);
        }
        self.browser_list.push(browser.clone());
        true
    }

    /// 브라우저가 없어졌다(`AppFrameHandler`: 메인 프레임이 마지막으로 떼어졌을 때). 앱을 끝내는 중에 마지막 브라우저가 없어졌으면 메시지 루프를 끝낸다.
    /// 사용자가 마지막 창을 닫은 것이면 크롬처럼 앱은 그대로 둔다(독 아이콘을 누르면 새 창이 열린다, `windows.rs`). 에이전트 소켓도 계속 열려 있다.
    fn browser_destroyed(&mut self, browser: &Browser) {
        tabripple_core::trace::log(format!("browser closing, {} open", self.browser_list.len()));
        let id = browser.identifier();
        if !self.browser_list.iter().any(|b| b.identifier() == id) {
            return;
        }
        if self.browser_list.len() == 1 && quit_requested() {
            self.is_closing = true;
        }
        self.targets.remove(&id);
        self.probes.remove(&id);
        #[cfg(target_os = "macos")]
        self.home_window.remove(&id);
        crate::footprint::forget(id);
        forget_capture_request(id);
        // 이 탭에 떠 있던 권한 요청 창도 함께 사라졌다
        #[cfg(target_os = "macos")]
        crate::agent_ui::permission_tab_closed(id);
        if let Some((_, done)) = self.awaiting_id.remove(&id) {
            done(Err("the new tab closed before it was identified".into()));
        }
        if let Some(index) = self.browser_list.iter().position(|elem| elem.identifier() == id) {
            self.browser_list.remove(index);
        }
        // 기본 프로필이 아닌 사용자 프로필의 탭이면 그 프로필의 지금 시작 설정을 적어 두고 "지난번 열린 프로필"을 다시 본다(핸들러를 잠그지 않고 다음 차례로 넘긴다, `profiles.rs`)
        crate::profiles::browser_closed(browser);
        // 사용자가 닫은 것이면 크로미움이 닫은 탭 목록을 파일에 쓸 때까지의 시간을 센다(끝내기가 목록을 복사하기 전에 기다린다, `closedtabs.rs`)
        if !quit_requested() {
            crate::closedtabs::user_closed();
        }
        // 끝내는 중이면 닫기가 나아갔다는 것을 끝내기 흔적에 남긴다
        #[cfg(target_os = "macos")]
        crate::quit::browser_gone(id, self.browser_list.len());
        if self.browser_list.is_empty() {
            if quit_requested() {
                // 끝내는 중이면 루프를 끝낸다. 끝내기가 아직 마지막 저장(`quit::start`의 `begin_quit`, 닫기 직전의 저장)을 하기 전이면
                // `end_message_loop`가 미뤘다가 저장을 마친 뒤 끝낸다.
                // 크롬 스타일에서는 크로미움이 다른 것(크롬 창, 열린 메뉴 등)에 붙들려 루프를 끝내지 않을 수 있다: 그때는 `quit.rs`의 지켜보기와 감시 스레드가 마무리한다
                #[cfg(target_os = "macos")]
                crate::quit::end_message_loop();
                #[cfg(not(target_os = "macos"))]
                quit_message_loop();
            } else {
                // 마지막 창이 닫혔다. 세션은 닫기 직전의 마지막 창으로 남는다(코어가 탭이 하나도 없는 상태로는 덮어쓰지 않는다): 나중에 끝내도 다음 실행이 되살린다
                tabripple_core::trace::log("last window closed: the app keeps running");
            }
        }
    }

    pub fn close_all_browsers(&mut self, force_close: bool) {
        if currently_on(ThreadId::UI) == 0 {
            let this = self.weak_self.upgrade().expect("Weak reference to Handler is None");
            let mut task = CloseAllBrowsers::new(this, force_close);
            post_task(ThreadId::UI, Some(&mut task));
            return;
        }
        // 창이 하나도 없는 채로 끝낸다(마지막 창을 닫은 뒤 Cmd+Q): 닫힐 브라우저가 없으니 `browser_destroyed`가 루프를 끝내줄 일도 없다
        if self.browser_list.is_empty() {
            self.is_closing = true;
            #[cfg(target_os = "macos")]
            crate::quit::end_message_loop();
            #[cfg(not(target_os = "macos"))]
            quit_message_loop();
            return;
        }
        // 이 종료 시도에서 밀어 둔 에이전트 탭(브라우저 번호). 정리는 이 탭들만, 이 종료 시도가 그대로일 때만 한다
        let epoch = quit_epoch();
        let mut agent_left: Vec<i32> = Vec::new();
        for browser in self.browser_list.iter() {
            // 에이전트 탭은 여기서 닫지 않는다: 컨트롤러가 CDP로 이탈 확인 없이 닫는다(`Controller::close_agent_tabs`, 종료는 `quit.rs`가 이끈다).
            // 여기서 닫으면 그 탭의 이탈 확인 창이 화면 밖 작업공간 창에 떠서 답할 사람이 없고, 그 창이 닫히지 않아 메시지 루프가 끝나지 않는다.
            // 사용자가 조종권을 쥔 작업공간의 탭은 사용자 탭처럼 여기서 닫는다(`engine::closes_quietly_on_quit`): 확인 창은 직접 조작 창에 떠 사용자가 답한다(`quit::surface`)
            if !force_close && self.is_agent_browser(browser) {
                agent_left.push(browser.identifier());
                continue;
            }
            browser.host().expect("BrowserHost is None").close_browser(force_close.into());
        }
        // CDP로 닫히지 않은 에이전트 탭이 남으면 크롬의 방식으로 닫는다(이탈 확인 창은 컨트롤러가 답한다). 앱이 끝나지 않고 남는 일이 없게 한다.
        if !agent_left.is_empty() {
            let this = self.weak_self.upgrade().expect("Weak reference to Handler is None");
            post_delayed_task(ThreadId::UI, Some(&mut CloseAgentLeftovers::new(this, epoch, agent_left)), AGENT_CLOSE_GRACE_MS);
        }
    }

    /// 앱을 끝낼 때 컨트롤러가 이탈 확인 없이 닫는 에이전트 탭의 브라우저인가(대상 id를 아직 모르는 브라우저는 아니라고 본다).
    /// 사용자가 조종권을 쥔 작업공간의 탭은 아니다(`engine::closes_quietly_on_quit`).
    fn is_agent_browser(&self, browser: &Browser) -> bool {
        self.targets.get(&browser.identifier()).is_some_and(|target| crate::engine::closes_quietly_on_quit(target))
    }

    /// 종료 중 CDP로 닫지 못하고 남은 에이전트 탭을 닫는다(UI 스레드). `planned`는 종료를 시작할 때 있던 에이전트 탭, `epoch`는 그때의 종료 시도 번호다.
    /// 그 사이 종료가 취소됐거나 다른 시도로 바뀌었으면 아무것도 닫지 않고, 그 뒤에 새로 만들어진 에이전트 탭도 건드리지 않는다.
    fn close_agent_leftovers(&mut self, epoch: u64, planned: &[i32]) {
        let open_agent: Vec<i32> = self.browser_list.iter().filter(|b| self.is_agent_browser(b)).map(|b| b.identifier()).collect();
        let to_close = leftovers_to_close(epoch, quit_epoch(), quit_requested(), planned, &open_agent);
        if to_close.is_empty() && open_agent.iter().any(|id| planned.contains(id)) {
            tabripple_core::trace::log("quit: the quit was cancelled or replaced, leaving the agent tabs alone");
        }
        for browser in self.browser_list.iter().filter(|b| to_close.contains(&b.identifier())) {
            tabripple_core::trace::log(format!("quit: agent tab {} was still open, closing it", browser.identifier()));
            browser.host().expect("BrowserHost is None").close_browser(0);
        }
    }

    pub fn is_closing(&self) -> bool {
        self.is_closing
    }

    /// 끝내기가 취소됐다(`quit::cancelled`): 끝내는 중에 마지막 탭이 닫혀 켠 닫는 중 표시를 내린다. 다음 Cmd+Q가 끝내기를 처음부터 다시 한다.
    pub fn resume_after_cancelled_quit(&mut self) {
        self.is_closing = false;
    }

    /// 이 브라우저(탭)의 CDP 대상 id. 아직 묻는 중이면 None.
    pub fn target_of(&self, browser_id: i32) -> Option<String> {
        self.targets.get(&browser_id).cloned()
    }

    /// 열린 브라우저들(탭마다 하나). UI 스레드에서만 쓴다.
    pub fn browsers(&self) -> Vec<Browser> {
        self.browser_list.clone()
    }

    /// 이 번호의 브라우저(탭)가 아직 열려 있으면 그것.
    pub fn browser(&self, id: i32) -> Option<Browser> {
        self.browser_list.iter().find(|b| b.identifier() == id).cloned()
    }

    /// 대상 id가 `targets`에 든 브라우저들(만들어진 순서). 종료 때 이탈 확인을 먼저 받을 탭을 고른다(`quit.rs`).
    pub fn browsers_of_targets(&self, targets: &[String]) -> Vec<Browser> {
        self.browser_list.iter().filter(|b| self.targets.get(&b.identifier()).is_some_and(|t| targets.contains(t))).cloned().collect()
    }

    /// 대상 id가 `target`인 브라우저(탭).
    pub fn browser_of_target(&self, target: &str) -> Option<Browser> {
        self.browser_list.iter().find(|b| self.targets.get(&b.identifier()).is_some_and(|t| t == target)).cloned()
    }

    /// 에이전트의 새 탭 요청이 하나도 진행 중이지 않은가.
    /// 바깥에서 온 주소를 새 탭으로 열 때(`openurl.rs`) 새로 만들어진 브라우저를 서로 가로채지 않게, 이 값이 참일 때만 탭을 만든다.
    pub fn tab_creation_idle(&self) -> bool {
        self.waiting_create.is_none() && self.awaiting_id.is_empty()
    }
}

wrap_client! {
    pub struct TabRippleClient {
        inner: Arc<Mutex<Handler>>,
    }

    impl Client {
        /// `LifeSpanHandler`는 일부러 돌려주지 않는다: 클라이언트에 이것이 있으면 CEF는 `OnBeforePopup`이 허용해도 "클라이언트가 창을 만든다"고 보고
        /// (`CefBrowserInfoManager::CanCreateWindow`의 `handled`) 모든 새 컨텍스트를 새 `Browser` 창에 담는다. 없으면 크롬이 탭(`opener`·POST·Referer·이름 있는 창 재사용 포함)을 직접 처리한다.
        /// 브라우저의 생성·소멸은 `FrameHandler::on_main_frame_changed`로 안다.
        fn frame_handler(&self) -> Option<FrameHandler> {
            Some(AppFrameHandler::new(self.inner.clone()))
        }

        /// 렌더러가 알려 주는 pid(탭별 메모리, `footprint.rs`).
        fn on_process_message_received(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> i32 {
            match (browser, message) {
                (Some(b), Some(m)) => i32::from(crate::footprint::on_message(b.identifier(), m)),
                _ => 0,
            }
        }

        // 웹이 `tabripple://`에 닿지 못하게 하는 요청 검사(`guard.rs`)
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(crate::guard::GuardRequestHandler::new())
        }

        // 동결 탭의 새로고침·북마크는 먼저 되살린 뒤에 한다(`frozen_cmd.rs`)
        fn command_handler(&self) -> Option<CommandHandler> {
            Some(crate::frozen_cmd::FrozenCommands::new())
        }

        // 찾기 결과가 페이지를 옮기면 되살리는 중인 위치 맞추기가 손을 뗀다(`frozen_cmd.rs`)
        fn find_handler(&self) -> Option<FindHandler> {
            Some(crate::frozen_cmd::FindResults::new())
        }

        // 페이지를 오른쪽 클릭한 메뉴 끝의 "이 탭 재우지 않기"·"이 사이트 재우지 않기"(`keepmenu.rs`)
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(crate::keepmenu::KeepContextMenu::new())
        }

        // 페이지 콘솔 출력을 로그에 남기지 않는다(`privacy.rs`)
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(crate::privacy::QuietConsole::new())
        }

        // 끝내는 중에 이탈 확인 창이 뜨면 그 창보다 먼저 탭의 창을 걷어 앞으로 가져온다(`quit.rs`). 창 자체는 크로미움 기본 창 그대로다
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(crate::quit::LeavePrompt::new())
        }

        // 권한 요청 창(알림·위치·카메라 등)이 AI 작업공간 탭에 뜨면 조종권을 사용자에게 넘긴다. 창 자체는 크로미움 기본 창 그대로다
        #[cfg(target_os = "macos")]
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(PermissionWatch::new(self.inner.clone()))
        }

        // 탭이 다른 문서로 이동하면 그 탭의 권한 요청 기록을 지운다(크로미움이 그 요청 창을 거둔다, `PermissionNavigation`)
        #[cfg(target_os = "macos")]
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(PermissionNavigation::new())
        }
    }
}

#[cfg(target_os = "macos")]
wrap_load_handler! {
    struct PermissionNavigation;

    impl LoadHandler {
        /// 메인 프레임의 이동이 확정됐다(UI 스레드, 같은 문서 안의 이동은 오지 않는다). 크로미움은 이때 그 탭에 떠 있던 권한 요청 창을 거두는데,
        /// 크로미움 기본 창을 쓰면 CEF가 그 닫힘을 알려 주지 않으므로(`PermissionWatch`) 여기서 그 탭의 기록을 지운다.
        /// 끝내는 중이면 그 탭이 앞 문서의 이탈 확인 창에 받은 "나가기"도 잊는다(`quit::main_document_changed`).
        fn on_load_start(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, _transition_type: TransitionType) {
            if let (Some(b), Some(f)) = (browser, frame) {
                if f.is_main() != 0 {
                    crate::quit::main_document_changed(b.identifier());
                    crate::agent_ui::permission_tab_closed(b.identifier());
                }
            }
        }
    }
}

/// 권한 요청 창의 종류(`cef_permission_request_types_t` 비트 묶음)를 에이전트에 넘기는 이름으로: 여럿이면 먼저 맞는 것, 모르면 "permission_prompt".
pub fn permission_kind(bits: u32) -> &'static str {
    const KINDS: &[(u32, &str)] = &[
        (32768, "notifications"),
        (256, "geolocation"),
        (4, "camera"),
        (4096, "microphone"),
        (2, "camera_pan_tilt_zoom"),
        (16, "clipboard"),
        (8192, "midi"),
        (128, "local_fonts"),
        (1048576, "storage_access"),
        (32, "storage_access"),
        (8388608, "window_management"),
        (2048, "idle_detection"),
        (16384, "multiple_downloads"),
        (65536, "keyboard_lock"),
        (131072, "pointer_lock"),
        (262144, "protected_media_identifier"),
        (524288, "protocol_handler"),
        (1024, "identity_provider"),
        (16777216, "file_system_access"),
        (67108864, "local_network_access"),
        (33554432, "local_network_access"),
        (134217728, "local_network_access"),
        (268435456, "sensors"),
        (1, "ar_session"),
        (2097152, "vr_session"),
        (512, "hand_tracking"),
        (8, "captured_surface_control"),
        (4194304, "web_app_installation"),
        (536870912, "ambient_login"),
    ];
    KINDS.iter().find(|(bit, _)| bits & bit != 0).map(|(_, name)| *name).unwrap_or("permission_prompt")
}

/// 대상 id나 컨트롤러를 아직 몰라 코어에 알리지 못한 카메라·마이크·화면 공유 요청의 브라우저 번호(`capture_requested`).
fn capture_pending() -> &'static Mutex<std::collections::HashSet<i32>> {
    static PENDING: OnceLock<Mutex<std::collections::HashSet<i32>>> = OnceLock::new();
    PENDING.get_or_init(Mutex::default)
}

/// 이 브라우저(탭)의 문서가 카메라·마이크·화면 공유를 요청했다(`getUserMedia`·`getDisplayMedia`, UI 스레드): 코어가 그 탭을 캡처를 확인하지 못한 채로는
/// 얼리지 않게 알린다(`Controller::note_capture_request`). 대상 id나 컨트롤러를 아직 모르면 들고 있다가 알게 되면 알린다(`flush_capture_requests`).
pub fn capture_requested(browser_id: i32) {
    capture_pending().lock().expect("capture pending").insert(browser_id);
    flush_capture_requests();
}

/// 들고 있던 캡처 요청 중 대상 id를 아는 것을 코어에 알리고, 남은 것이 없을 때만 코어가 캡처 신호를 믿게 한다(`Controller::set_capture_signal`):
/// 어느 탭의 요청인지 모르는 동안은 어느 탭의 캡처도 꺼져 있다고 보면 안 된다. 요청을 알려 주는 길(`PermissionWatch`)이 있는 macOS에서만 믿게 한다.
/// 컨트롤러가 생겼을 때, 탭의 대상 id를 알게 됐을 때, 탭이 닫혔을 때 부른다.
pub fn flush_capture_requests() {
    let Some(c) = crate::engine::controller() else { return };
    let mut pending = capture_pending().lock().expect("capture pending");
    pending.retain(|b| match crate::footprint::target_of(*b) {
        Some(t) => {
            c.note_capture_request(&t);
            false
        }
        None => true,
    });
    c.set_capture_signal(cfg!(target_os = "macos") && pending.is_empty());
}

/// 탭이 닫혔다: 그 탭의 알리지 못한 캡처 요청을 버린다.
fn forget_capture_request(browser_id: i32) {
    let had = capture_pending().lock().expect("capture pending").remove(&browser_id);
    if had {
        flush_capture_requests();
    }
}

#[cfg(target_os = "macos")]
wrap_permission_handler! {
    struct PermissionWatch {
        inner: Arc<Mutex<Handler>>,
    }

    impl PermissionHandler {
        /// 문서가 카메라·마이크·화면 공유를 요청했다(UI 스레드, 크롬 방식에서도 크로미움 기본 처리보다 먼저 온다). 0을 돌려 크로미움 기본 처리(권한 창,
        /// 저장된 허용)에 그대로 맡기고, 요청이 있었다는 것만 코어에 알린다(`capture_requested`). 캡처를 시작하는 길은 모두 이 요청을 거친다.
        fn on_request_media_access_permission(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _requesting_origin: Option<&CefString>,
            _requested_permissions: u32,
            _callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            if let Some(b) = browser {
                capture_requested(b.identifier());
            }
            0
        }

        /// 크롬 방식에서 크로미움이 권한 요청 창을 띄우기 직전(UI 스레드). 0을 돌려 크로미움 기본 창을 그대로 띄운다.
        /// 숨은 작업공간 창에 뜬 창은 사용자가 볼 수 없다: 에이전트에 알려 조종권을 사용자에게 넘기고(`engine::permission_prompt_shown`), 표시기·덮는 화면이 그 창을 보이게 한다.
        fn on_show_permission_prompt(
            &self,
            browser: Option<&mut Browser>,
            prompt_id: u64,
            _requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            _callback: Option<&mut PermissionPromptCallback>,
        ) -> i32 {
            let Some(browser) = browser else { return 0 };
            let target = match self.inner.try_lock() {
                Ok(h) => h.target_of(browser.identifier()),
                Err(_) => None,
            };
            let kind = permission_kind(requested_permissions);
            // 조종권이 넘어오면 덮는 화면이 이 탭의 창을 띄운다(보이던 탭의 창이 아니라 권한 요청 창이 뜬 창)
            crate::agent_ui::permission_prompt_on(browser.identifier(), prompt_id, target.clone());
            match target {
                Some(t) => crate::engine::permission_prompt_shown(t, kind),
                None => tabripple_core::trace::log(format!("agent-ui: a {kind} permission prompt appeared on a tab whose target id is not known yet")),
            }
            0
        }

        /// 권한 요청 창이 닫혔다(UI 스레드): 덮는 화면이 더 이상 그 탭의 창을 고르지 않는다.
        /// CEF 156(`cef_permission_handler.h`)은 `OnShowPermissionPrompt`가 거짓(0)을 돌려준 요청에는 이것을 부르지 않는다: 크로미움 기본 창을 쓰는 지금은
        /// 사용자가 답해도 오지 않는다. 그래서 기록은 다른 때에 지운다: 탭이 닫히거나 다른 문서로 이동했을 때(`PermissionNavigation`), 조종권이 돌아갔을 때,
        /// 그 기록으로 직접 조작 창을 한 번 띄웠을 때(`agent_ui::enter_take_over`). 언젠가 요청을 직접 맡게 되면 이 길이 쓰인다.
        fn on_dismiss_permission_prompt(&self, browser: Option<&mut Browser>, prompt_id: u64, _result: PermissionRequestResult) {
            if let Some(browser) = browser {
                crate::agent_ui::permission_prompt_dismissed(browser.identifier(), prompt_id);
            }
        }
    }
}

#[cfg(test)]
mod permission_tests {
    use super::permission_kind;

    #[test]
    fn permission_bits_map_to_the_kind_the_agent_reports() {
        assert_eq!(permission_kind(32768), "notifications");
        assert_eq!(permission_kind(256), "geolocation");
        assert_eq!(permission_kind(4 | 4096), "camera", "camera and microphone together name the camera first");
        assert_eq!(permission_kind(4096), "microphone");
        assert_eq!(permission_kind(0), "permission_prompt");
        assert_eq!(permission_kind(1 << 31), "permission_prompt", "an unknown bit still hands control over");
    }
}

wrap_frame_handler! {
    struct AppFrameHandler {
        inner: Arc<Mutex<Handler>>,
    }

    impl FrameHandler {
        /// 메인 프레임이 바뀌었다. 옛 프레임이 없고 새 프레임이 있으면 브라우저가 만들어진 것, 옛 프레임이 있고 새 프레임이 없으면 없어진 것이다.
        /// 둘 다 있으면 다른 출처로의 이동이나 렌더러 교체일 뿐 생애 사건이 아니다.
        fn on_main_frame_changed(&self, browser: Option<&mut Browser>, old_frame: Option<&mut Frame>, new_frame: Option<&mut Frame>) {
            let Some(browser) = browser else { return };
            match (old_frame.is_some(), new_frame.is_some()) {
                (false, true) => {
                    let fresh = self.inner.lock().expect("Failed to lock inner").browser_created(browser);
                    // 대상 id 묻기는 핸들러 잠금 밖에서, 이 콜백이 끝난 뒤에 한다(답이 같은 스레드에서 바로 오면 잠금이 겹친다).
                    // 만들어지는 도중에 새 브라우저의 DevTools 채널로 메서드를 부르면, 그 브라우저가 `window.open` 팝업일 때 연 쪽 렌더러가 창 만들기 답을 기다리는 채로 멈춘다
                    // (실측: 연 쪽 탭이 응답하지 않고 팝업은 빈 주소로 남는다. 로그인·결제 팝업이 이 경우다).
                    if fresh {
                        post_task(ThreadId::UI, Some(&mut ProbeTarget::new(browser.clone())));
                        // 창이 없어서 앱이 직접 만든 창이면 기다리던 명령을 실행한다(`windows.rs`)
                        #[cfg(target_os = "macos")]
                        crate::windows::browser_ready(browser);
                    }
                }
                (true, false) => self.inner.lock().expect("Failed to lock inner").browser_destroyed(browser),
                _ => {}
            }
        }
    }
}

/// 크롬이 링크를 새 탭·새 창으로 열려 한다(`RequestHandler::on_open_urlfrom_tab`: 가운데·Cmd+클릭, 컨텍스트 메뉴의 "새 탭에서 열기" 등).
/// 크로미움은 이렇게 연 탭에 `openerId`를 주지 않아 주인을 짐작할 수밖에 없으므로, 짐작하지 않는다.
/// - 출발 탭이 에이전트 쪽 탭(작업공간의 탭이나 그 탭이 연 탭)이면 열기를 취소(1)하고 에이전트가 같은 주인의 탭을 직접 만든다(`engine::open_agent_link`).
/// - 사용자 탭이면 0을 돌려 크롬이 그대로 연다. 사용자 탭은 에이전트 코드를 지나지 않는다.
/// 돌려주는 값은 `RequestHandler::on_open_urlfrom_tab`의 것이다(1이면 크롬은 열지 않는다).
pub fn route_link_open(browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>, disposition: WindowOpenDisposition) -> i32 {
    let Some(target) = link_target(disposition.get_raw()) else { return 0 };
    let (Some(browser), Some(url)) = (browser, url) else { return 0 };
    let Some(source) = Handler::instance().and_then(|h| h.lock().expect("Failed to lock inner").target_of(browser.identifier())) else { return 0 };
    let referrer = frame.map(|f| CefString::from(&f.url()).to_string()).unwrap_or_default();
    i32::from(crate::engine::open_agent_link(&source, &url.to_string(), &referrer, target))
}

/// 이 길이 가로채는 열기 방식과 에이전트가 만들 것. 새 탭 둘은 앞·뒤를 가르고, 새 창과 새 팝업 창은 새 창으로 만든다. 그 밖의 방식은 가로채지 않는다.
/// `window.open`의 팝업은 이 콜백을 지나지 않는다(연 쪽이 있는 팝업은 크롬이 그대로 연다).
fn link_target(raw: u32) -> Option<tabripple_agent::LinkTarget> {
    use tabripple_agent::LinkTarget;
    if raw == WindowOpenDisposition::NEW_FOREGROUND_TAB.get_raw() {
        Some(LinkTarget::ForegroundTab)
    } else if raw == WindowOpenDisposition::NEW_BACKGROUND_TAB.get_raw() {
        Some(LinkTarget::BackgroundTab)
    } else if raw == WindowOpenDisposition::NEW_WINDOW.get_raw() || raw == WindowOpenDisposition::NEW_POPUP.get_raw() {
        Some(LinkTarget::Window)
    } else {
        None
    }
}

#[cfg(test)]
mod link_target_tests {
    use super::*;
    use tabripple_agent::LinkTarget;

    #[test]
    fn dispositions_map_to_what_the_agent_creates() {
        let raw = |d: WindowOpenDisposition| d.get_raw();
        assert_eq!(link_target(raw(WindowOpenDisposition::NEW_FOREGROUND_TAB)), Some(LinkTarget::ForegroundTab));
        assert_eq!(link_target(raw(WindowOpenDisposition::NEW_BACKGROUND_TAB)), Some(LinkTarget::BackgroundTab));
        assert_eq!(link_target(raw(WindowOpenDisposition::NEW_WINDOW)), Some(LinkTarget::Window));
        assert_eq!(link_target(raw(WindowOpenDisposition::NEW_POPUP)), Some(LinkTarget::Window));
        assert_eq!(link_target(raw(WindowOpenDisposition::CURRENT_TAB)), None);
        assert_eq!(link_target(raw(WindowOpenDisposition::OFF_THE_RECORD)), None);
    }
}

/// 사용자가 앱을 끝내려 하는 중인가(Cmd+Q, Dock의 종료, 시스템 종료). 이때만 마지막 브라우저가 없어지면 메시지 루프를 끝낸다.
/// 마지막 창을 그냥 닫은 것은 앱을 끝내지 않는다. 이탈 확인 창에서 "머물기"나 다운로드 확인에서 취소하면 내려진다.
static QUIT_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn quit_requested() -> bool {
    QUIT_REQUESTED.load(std::sync::atomic::Ordering::SeqCst)
}

/// 종료 시도 번호: 종료 표시가 바뀔 때마다(시작, 취소) 올라간다. 이미 끝내는 중에 종료 키를 다시 눌러도 표시가 그대로라 올라가지 않는다.
/// 종료 중 미뤄 둔 일(`CloseAgentLeftovers`)이 자기 종료 시도가 아직 이어지는지 알아보는 데 쓴다.
static QUIT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn quit_epoch() -> u64 {
    QUIT_EPOCH.load(std::sync::atomic::Ordering::SeqCst)
}

/// 끝내기를 시작하거나 취소할 때 부른다. 코어에도 같은 순간에 알린다(`Controller::quit_pending`): 코어가 세션을 닫는 것(`begin_quit`)은 마지막 저장 앞의
/// 새로 읽기 뒤라서, 그 사이에도 동결이 교체 명령을 보내거나 이탈 확인 창에 대신 답하지 않게 한다. 컨트롤러가 생기기 전이면 생길 때 알린다(`sync_quit_pending`).
pub fn set_quit_requested(requested: bool) {
    if QUIT_REQUESTED.swap(requested, std::sync::atomic::Ordering::SeqCst) != requested {
        QUIT_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    sync_quit_pending();
}

/// 코어에 지금의 끝내기 표시를 알린다(컨트롤러가 없으면 아무 일도 없다).
pub fn sync_quit_pending() {
    if let Some(c) = crate::engine::controller() {
        c.quit_pending(quit_requested());
    }
}

/// 시험 전용: 종료 표시(프로세스 전역)를 바꾸거나 그 값으로 확인하는 시험이 차례로 돌게 한다.
#[cfg(test)]
pub static QUIT_FLAG_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 종료 중 컨트롤러가 에이전트 탭을 CDP로 닫기를 기다려 주는 시간(밀리초). 넘기면 남은 에이전트 탭을 크롬의 방식으로 닫는다.
const AGENT_CLOSE_GRACE_MS: i64 = 2000;

/// 종료 중 남은 에이전트 탭 정리에서 닫을 브라우저 번호. 정리를 걸어 둔 종료 시도(`task_epoch`)가 지금(`now_epoch`)도 이어지고 있을 때만(취소·교체되지 않았고 아직 끝내는 중일 때),
/// 종료를 시작할 때 있던 에이전트 탭(`planned`) 가운데 지금도 열린 에이전트 탭(`open_agent`)을 닫는다. 그 뒤에 생긴 에이전트 탭은 목록에 없으므로 건드리지 않는다.
fn leftovers_to_close(task_epoch: u64, now_epoch: u64, quit_requested: bool, planned: &[i32], open_agent: &[i32]) -> Vec<i32> {
    if !quit_requested || task_epoch != now_epoch {
        return Vec::new();
    }
    open_agent.iter().copied().filter(|id| planned.contains(id)).collect()
}

wrap_task! {
    struct CloseAgentLeftovers {
        inner: Arc<Mutex<Handler>>,
        epoch: u64,
        planned: Vec<i32>,
    }

    impl Task {
        fn execute(&self) {
            self.inner.lock().expect("Failed to lock inner").close_agent_leftovers(self.epoch, &self.planned);
        }
    }
}

#[cfg(test)]
mod leftover_tests {
    use super::*;

    #[test]
    fn leftovers_close_only_the_planned_tabs_while_the_same_quit_goes_on() {
        // 같은 종료가 이어지는 중: 종료 때 있던 탭 가운데 아직 열린 것만 닫는다. 종료 뒤에 생긴 탭(9)은 건드리지 않는다
        assert_eq!(leftovers_to_close(3, 3, true, &[4, 5], &[4, 5, 9]), vec![4, 5]);
        // 그 사이 CDP로 닫힌 탭(4)은 목록에서 빠진다
        assert_eq!(leftovers_to_close(3, 3, true, &[4, 5], &[5]), vec![5]);
        assert_eq!(leftovers_to_close(3, 3, true, &[4], &[]), Vec::<i32>::new());
    }

    #[test]
    fn a_cancelled_or_replaced_quit_closes_nothing() {
        // 취소됐다: 끝내는 중 표시가 내려갔다
        assert!(leftovers_to_close(3, 3, false, &[4, 5], &[4, 5, 9]).is_empty());
        // 취소 뒤 다시 종료해 시도 번호가 올랐다: 옛 정리는 일하지 않는다(새 시도가 자기 정리를 건다)
        assert!(leftovers_to_close(3, 5, true, &[4, 5], &[4, 5, 9]).is_empty());
    }

    // 종료 표시는 프로세스 전역이라 이 시험 하나가 전부 차례로 확인한다. 이 값을 읽는 다른 시험과는 `QUIT_FLAG_TEST_LOCK`으로 차례를 나눈다
    #[test]
    fn the_quit_epoch_moves_only_when_the_flag_flips() {
        let _turn = QUIT_FLAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_quit_requested(false);
        let base = quit_epoch();
        set_quit_requested(false);
        assert_eq!(quit_epoch(), base, "no change, no new attempt");
        set_quit_requested(true);
        let started = quit_epoch();
        assert_eq!(started, base + 1);
        set_quit_requested(true);
        assert_eq!(quit_epoch(), started, "pressing quit again during a quit is the same attempt");
        // 취소했다가 다시 종료하면 다른 시도다: 취소 전에 걸어 둔 정리는 그대로 있어도 번호가 달라 일하지 않는다
        set_quit_requested(false);
        set_quit_requested(true);
        assert!(leftovers_to_close(started, quit_epoch(), quit_requested(), &[4], &[4]).is_empty());
        set_quit_requested(false);
    }
}

wrap_task! {
    struct CloseAllBrowsers {
        inner: Arc<Mutex<Handler>>,
        force_close: bool,
    }

    impl Task {
        fn execute(&self) {
            self.inner.lock().expect("Failed to lock inner").close_all_browsers(self.force_close);
        }
    }
}

// ---- 에이전트용 창 조작 ----
//
// 에이전트가 "이 탭이 있는 창에 새 탭을 열어 줘"라고 하면(탭은 CDP 대상 id로 가린다) 앱은 그 탭의 브라우저를 찾아 Chrome의 "새 탭" 명령을 실행하고,
// 그 순간 만들어진 브라우저가 알려 주는 대상 id를 돌려준다. 탭 주소를 바꾸거나 탭 목록을 비교해 짐작하는 일이 없다.
// 브라우저 ↔ 대상 id 대응은 브라우저가 만들어질 때 그 브라우저의 DevTools 채널로 `Target.getTargetInfo`를 불러 얻는다(페이지 채널에서는 자기 자신의 정보가 온다).

type Done = Box<dyn FnOnce(Result<String, String>) + Send>;

/// `begin_new_tab`의 결과: 명령을 실행할 브라우저, 또는 돌려받은 요청과 이유.
enum Begin {
    Run(Browser),
    Refused(Done, String),
}

impl Handler {
    /// 대상 id가 `opener`인 탭의 브라우저를 찾아 "새 탭" 요청을 걸어 둔다(UI 스레드에서만 부른다).
    fn begin_new_tab(&mut self, opener: &str, done: Done) -> Begin {
        let found = self.browser_list.iter().find(|b| self.targets.get(&b.identifier()).is_some_and(|t| t == opener)).cloned();
        self.begin_create(found, done, "that tab has not reported its target id yet")
    }

    /// 번호가 `browser_id`인 브라우저(탭)의 창에 "새 탭" 요청을 걸어 둔다(UI 스레드에서만 부른다). 대상 id를 아직 모르는 탭이어도 된다.
    fn begin_new_tab_in(&mut self, browser_id: i32, done: Done) -> Begin {
        let found = self.browser(browser_id);
        self.begin_create(found, done, "that tab is gone")
    }

    /// `found`(새 탭 명령을 실행할 브라우저)에 요청을 걸어 둔다. 앞의 요청이 끝나지 않았으면 거절한다.
    fn begin_create(&mut self, found: Option<Browser>, done: Done, missing: &str) -> Begin {
        let now = Instant::now();
        if self.waiting_create.as_ref().is_some_and(|(at, _)| now.duration_since(*at) >= NEW_TAB_PATIENCE) {
            if let Some((_, old)) = self.waiting_create.take() {
                old(Err("timed out waiting for the new tab".into()));
            }
        }
        let stale: Vec<i32> = self.awaiting_id.iter().filter(|(_, (at, _))| now.duration_since(*at) >= NEW_TAB_PATIENCE).map(|(id, _)| *id).collect();
        for id in stale {
            if let Some((_, old)) = self.awaiting_id.remove(&id) {
                old(Err("timed out waiting for the new tab to report its id".into()));
            }
        }
        let not_ready = |why: &str| format!("{}: {why}", tabripple_agent::HOST_NOT_READY);
        // 한 번에 하나만: 앞의 새 탭이 식별되기 전에 또 실행하면 어느 탭이 누구 것인지 가릴 수 없다
        if self.waiting_create.is_some() || !self.awaiting_id.is_empty() {
            return Begin::Refused(done, not_ready("another new tab is still being created"));
        }
        match found {
            Some(b) => {
                self.waiting_create = Some((now, done));
                Begin::Run(b)
            }
            None => Begin::Refused(done, not_ready(missing)),
        }
    }

    /// 아직 대상 id를 모르는 브라우저들(UI 스레드에서만 부른다).
    fn unidentified(&self) -> Vec<Browser> {
        self.browser_list.iter().filter(|b| !self.targets.contains_key(&b.identifier())).cloned().collect()
    }
}

/// 그 브라우저의 창에서 Chrome의 "새 탭"(또는 "새 창"·"새 시크릿 창") 명령을 실행한다. 새 탭이 만들어지면 `on_after_created`가 같은 스레드에서 핸들러 잠금을 잡으므로,
/// 이 함수는 핸들러 잠금을 쥔 채로 부르면 안 된다(교착).
fn run_create_command(browser: &Browser, command: i32) -> Result<(), String> {
    let host = browser.host().ok_or("browser has no host")?;
    if host.can_execute_chrome_command(command) == 0 {
        return Err(format!("command {command} (new tab or window) is not available in that window"));
    }
    host.execute_chrome_command(command, WindowOpenDisposition::CURRENT_TAB);
    Ok(())
}

/// 이 브라우저의 DevTools 채널로 자기 대상 정보를 묻는다(답은 `TargetProbe`가 받는다).
fn probe_target(browser: &Browser) {
    let Some(host) = browser.host() else { return };
    let mut observer = TargetProbe::new(());
    let registration = host.add_dev_tools_message_observer(Some(&mut observer));
    let started = host.execute_dev_tools_method(PROBE_ID, Some(&CefString::from("Target.getTargetInfo")), None) != 0;
    let id = browser.identifier();
    let failed = {
        let Some(h) = Handler::instance() else { return };
        let mut h = h.lock().expect("Failed to lock inner");
        if let Some(r) = registration {
            h.probes.insert(id, r);
        }
        if started { None } else { h.awaiting_id.remove(&id).map(|(_, d)| d) }
    };
    if let Some(done) = failed {
        done(Err("could not ask the new tab for its target id".into()));
    }
}

wrap_task! {
    struct ProbeTarget {
        browser: Browser,
    }

    impl Task {
        fn execute(&self) {
            crate::restore::browser_ready(&self.browser);
            probe_target(&self.browser);
        }
    }
}

/// `Target.getTargetInfo` 응답에서 `targetInfo.targetId`를 꺼낸다.
fn parse_target_id(result: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(result).ok()?;
    v.pointer("/targetInfo/targetId").and_then(|t| t.as_str()).filter(|id| !id.is_empty()).map(String::from)
}

wrap_dev_tools_message_observer! {
    struct TargetProbe {
        _marker: (),
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, browser: Option<&mut Browser>, message_id: i32, success: i32, result: Option<&[u8]>) {
            if message_id != PROBE_ID {
                return;
            }
            let Some(browser) = browser else { return };
            let id = browser.identifier();
            let target = if success != 0 { result.and_then(parse_target_id) } else { None };
            let done = {
                let Some(h) = Handler::instance() else { return };
                let mut h = h.lock().expect("Failed to lock inner");
                if let Some(t) = &target {
                    h.targets.insert(id, t.clone());
                    crate::footprint::set_target(id, t);
                }
                h.awaiting_id.remove(&id).map(|(_, d)| d)
            };
            // 대상 id를 몰라 들고 있던 이 탭의 캡처 요청을 알린다
            if target.is_some() {
                flush_capture_requests();
            }
            if let Some(done) = done {
                done(target.ok_or_else(|| "the new tab did not report its target id".to_string()));
            }
        }
    }
}

wrap_task! {
    struct NewTabBeside {
        // 이 대상 id의 탭이 든 창에 연다. `browser_id`가 0이 아니면 그 번호의 브라우저가 든 창에 연다
        opener: String,
        browser_id: i32,
        // 그 창에서 실행할 크롬 명령: "새 탭"(`IDC_NEW_TAB`), 또는 같은 프로필의 "새 창"·"새 시크릿 창"(그 창의 첫 탭이 만들어진 탭이다)
        command: i32,
        done: Arc<Mutex<Option<Done>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(done) = self.done.lock().expect("done lock").take() else { return };
            // 잠금은 이 문장에서 풀린다: 새 탭 명령은 잠금 밖에서 실행한다
            let begun = match Handler::instance() {
                Some(h) if self.browser_id != 0 => h.lock().expect("Failed to lock inner").begin_new_tab_in(self.browser_id, done),
                Some(h) => h.lock().expect("Failed to lock inner").begin_new_tab(&self.opener, done),
                None => Begin::Refused(done, "the app is shutting down".into()),
            };
            match begun {
                Begin::Run(browser) => {
                    // 작업공간 창에 새 탭을 열면 크로미움이 그 창을 올리며 먼저 앱 활성화를 요청한다: 미리 막아 둔다
                    #[cfg(target_os = "macos")]
                    crate::hidden_ws::expect_activity_in(window_of(&browser));
                    if let Err(why) = run_create_command(&browser, self.command) {
                        let pending = Handler::instance().and_then(|h| h.lock().expect("Failed to lock inner").waiting_create.take());
                        if let Some((_, done)) = pending {
                            done(Err(why));
                        }
                    }
                }
                Begin::Refused(done, why) => {
                    // 아직 모르는 브라우저가 있으면 대상 id를 다시 묻는다(처음 물었을 때 답이 없었을 수 있다). 에이전트가 잠시 뒤 다시 요청한다.
                    let unknown = Handler::instance().map(|h| h.lock().expect("Failed to lock inner").unidentified()).unwrap_or_default();
                    for b in unknown {
                        probe_target(&b);
                    }
                    done(Err(why));
                }
            }
        }
    }
}

/// 에이전트 서비스에 등록하는 창 조작: 요청을 UI 스레드로 넘긴다.
pub struct CefTabHost;

impl tabripple_agent::TabHost for CefTabHost {
    fn new_tab_beside(&self, opener: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
        let mut task = NewTabBeside::new(opener.to_string(), 0, sys::IDC_NEW_TAB, Arc::new(Mutex::new(Some(done))));
        post_task(ThreadId::UI, Some(&mut task));
    }

    fn reserve_hidden_window(&self, workspace: &str, instance: &str) -> Option<tabripple_agent::HiddenReservation> {
        #[cfg(target_os = "macos")]
        {
            let (token, url) = crate::hidden_ws::reserve(workspace, instance);
            Some(tabripple_agent::HiddenReservation { token, url })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (workspace, instance);
            None
        }
    }

    fn hidden_window_claimed(&self, token: u64) -> bool {
        #[cfg(target_os = "macos")]
        return crate::hidden_ws::claimed(token);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = token;
            true
        }
    }

    fn finish_hidden_window(&self, token: u64) -> bool {
        // 창이 예약을 가져가지 못한 채 거뒀다(에이전트가 만들기를 그만뒀다): 프로필이 준비되기를 기다리는 그 창 요청도 버린다.
        // 이미 만들기를 시작한 창이 늦게 나타나면 숨김 정책이 그 창을 숨기고 닫는다(`hidden_ws::finish`)
        #[cfg(target_os = "macos")]
        return {
            let marker = crate::hidden_ws::marker_of(token);
            let claimed = crate::hidden_ws::finish(token);
            if let (false, Some(url)) = (claimed, marker) {
                crate::profiles::post_cancel_open(&url);
            }
            claimed
        };
        #[cfg(not(target_os = "macos"))]
        {
            let _ = token;
            false
        }
    }

    #[cfg(target_os = "macos")]
    fn close_unused_sibling(&self, target: String, permit: ClosePermit) {
        let mut task = CloseUnusedSibling::new(target, Arc::new(Mutex::new(Some(permit))));
        post_task(ThreadId::UI, Some(&mut task));
    }

    fn tabs_in_user_windows(&self, targets: Vec<String>, done: Box<dyn FnOnce(Vec<String>) + Send>) {
        #[cfg(target_os = "macos")]
        {
            let mut task = InUserWindows::new(targets, Arc::new(Mutex::new(Some(done))));
            post_task(ThreadId::UI, Some(&mut task));
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = targets;
            done(Vec::new());
        }
    }

    // 에이전트가 사용자 계정의 브라우저 문맥을 정할 때 쓰는 탭: 요청 문맥의 폴더가 사용자 프로필인 탭(`profiles::in_users_profile`).
    // CDP의 기본 문맥은 크롬의 "마지막으로 쓴 프로필"이라 사용자의 다른 크롬 프로필일 수 있다
    fn tabs_in_users_profile(&self, targets: Vec<String>, done: Box<dyn FnOnce(Option<Vec<String>>) + Send>) {
        let mut task = InUsersProfile::new(targets, Arc::new(Mutex::new(Some(done))));
        post_task(ThreadId::UI, Some(&mut task));
    }

    // 사용자의 크롬 프로필(있는 폴더만, 만들지 않는다)에 숨김 작업공간 창을 만든다(`profiles.rs`)
    fn open_profile_window(&self, profile: &str, url: &str, bounds: (i64, i64, i64, i64), done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        crate::profiles::post_open_window(profile, url, bounds, done);
    }

    // 프로필 없는 작업공간 창도 앱이 전역 요청 문맥(사용자의 `Default` 프로필)에 만든다: CDP의 새 창은 크롬의 "마지막으로 쓴 프로필"에 열린다
    fn opens_default_profile_windows(&self) -> bool {
        true
    }

    // 브라우저가 지금 아는 사용자의 프로필 목록(`profile.info_cache`, `profiles::post_user_profiles`)
    fn user_profiles(&self, done: Box<dyn FnOnce(Option<Vec<tabripple_agent::profiles::UserProfile>>) + Send>) {
        crate::profiles::post_user_profiles(done);
    }

    // 요청 문맥의 폴더가 그 프로필 폴더인 탭(`profiles::post_tabs_in_profile`)
    fn tabs_in_profile(&self, targets: Vec<String>, profile: &str, done: Box<dyn FnOnce(Option<Vec<String>>) + Send>) {
        crate::profiles::post_tabs_in_profile(targets, profile, done);
    }
}

/// 대상 id가 `opener`인 탭의 창에서 크롬의 "새 탭" 명령을 실행하고 만든 탭의 대상 id를 `done`으로 알린다(에이전트의 `new_tab_beside`와 같은 길, 어느 스레드에서든).
/// 다른 새 탭이 만들어지는 중이면 `HOST_NOT_READY`로 시작하는 오류로 답한다.
pub fn new_tab_beside_target(opener: &str, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
    let mut task = NewTabBeside::new(opener.to_string(), 0, sys::IDC_NEW_TAB, Arc::new(Mutex::new(Some(done))));
    post_task(ThreadId::UI, Some(&mut task));
}

/// 앱·에이전트가 크롬의 새 탭·새 창 명령을 실행하는 중인가(`NewTabBeside`, UI 스레드): 그 명령이 크롬 명령 처리기를 다시 지나갈 때 가로채지 않게.
/// 핸들러를 지금 잠글 수 없으면 실행 중으로 본다(가로채지 않는다).
pub fn creating_tab() -> bool {
    let Some(h) = Handler::instance() else { return false };
    h.try_lock().map(|h| h.waiting_create.is_some()).unwrap_or(true)
}

/// 번호가 `browser_id`인 브라우저(탭)의 대상 id(UI 스레드). 모르거나 핸들러를 지금 잠글 수 없으면 None.
pub fn target_of_browser(browser_id: i32) -> Option<String> {
    Handler::instance()?.try_lock().ok()?.target_of(browser_id)
}

/// 앱이 사용자 대신 새 탭을 열 때(메뉴 막대의 북마크·방문 기록): 번호가 `browser_id`인 브라우저(탭)가 든 창에서 크롬의 "새 탭" 명령을 실행하고,
/// 그 명령이 만든 탭의 대상 id를 `done`으로 알린다. 새 탭은 그 창의 프로필(시크릿 창이면 시크릿)에 만들어진다(크롬 `NewTab`은 창의 프로필을 쓴다).
/// 에이전트의 새 탭과 같은 길이라 한 번에 하나만 만든다: 다른 요청이 진행 중이면 `HOST_NOT_READY`로 시작하는 오류로 거절하고, 부른 쪽이 다시 시도한다.
pub fn new_tab_in_window_of(browser_id: i32, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
    let mut task = NewTabBeside::new(String::new(), browser_id, sys::IDC_NEW_TAB, Arc::new(Mutex::new(Some(done))));
    post_task(ThreadId::UI, Some(&mut task));
}

/// 앱이 사용자 대신 새 창을 열 때(메뉴 막대의 북마크·방문 기록을 ⇧와 함께 눌렀다): 번호가 `browser_id`인 브라우저(탭)가 든 창에서 크롬의 "새 창"
/// (`incognito`이면 "새 시크릿 창") 명령을 실행하고, 새 창의 첫 탭(새 탭 페이지)의 대상 id를 `done`으로 알린다. 크롬의 "새 창"은 그 창 프로필의 원래 프로필(일반)에,
/// "새 시크릿 창"은 그 프로필의 시크릿 프로필에 연다: 부른 쪽이 창의 프로필에 맞춰 고른다. 진행 중인 요청이 있으면 `new_tab_in_window_of`처럼 거절한다.
pub fn new_window_from(browser_id: i32, incognito: bool, done: Box<dyn FnOnce(Result<String, String>) + Send>) {
    let command = if incognito { sys::IDC_NEW_INCOGNITO_WINDOW } else { sys::IDC_NEW_WINDOW };
    let mut task = NewTabBeside::new(String::new(), browser_id, command, Arc::new(Mutex::new(Some(done))));
    post_task(ThreadId::UI, Some(&mut task));
}

type InUsersProfileDone = Box<dyn FnOnce(Option<Vec<String>>) + Send>;

wrap_task! {
    struct InUsersProfile {
        targets: Vec<String>,
        done: Arc<Mutex<Option<InUsersProfileDone>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(done) = self.done.lock().expect("done lock").take() else { return };
            let found = targets_in_users_profile(&self.targets);
            done(Some(found));
        }
    }
}

/// `targets` 가운데 사용자 프로필(디스크의 `Default` 프로필)에 든 탭(UI 스레드). 전역 문맥이나 핸들러를 아직 모르면 없다(에이전트는 확인한 탭이 없는 것으로 본다).
fn targets_in_users_profile(targets: &[String]) -> Vec<String> {
    let Some(global) = request_context_get_global_context() else { return Vec::new() };
    let global_path = CefString::from(&global.cache_path()).to_string();
    // 핸들러 잠금 안에서는 브라우저와 대상 id만 모으고, 브라우저의 요청 문맥은 잠금 밖에서 본다
    let Some(handler) = Handler::instance() else { return Vec::new() };
    let browsers: Vec<(Browser, String)> = {
        let Ok(h) = handler.lock() else { return Vec::new() };
        h.browser_list.iter().filter_map(|b| h.targets.get(&b.identifier()).filter(|t| targets.contains(t)).map(|t| (b.clone(), t.clone()))).collect()
    };
    let found: Vec<_> = browsers.into_iter().filter(|(b, _)| crate::profiles::in_users_profile(b, &global_path)).map(|(_, t)| t).collect();
    if found.is_empty() && !targets.is_empty() {
        // The first DevTools call can fail while the browser is being created. Its reply may
        // be synchronous, so retry outside the lock and let the next profile check use the ID.
        let unknown = handler.lock().map(|h| h.unidentified()).unwrap_or_default();
        for browser in unknown.into_iter().filter(|b| crate::profiles::in_users_profile(b, &global_path)) {
            probe_target(&browser);
        }
    }
    found
}

#[cfg(target_os = "macos")]
type ClosePermit = Box<dyn FnOnce(Option<&str>) -> bool + Send>;

#[cfg(target_os = "macos")]
wrap_task! {
    struct CloseUnusedSibling {
        target: String,
        permit: Arc<Mutex<Option<ClosePermit>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(permit) = self.permit.lock().expect("permit lock").take() else { return };
            let Some(browser) = Handler::instance().and_then(|h| h.lock().ok()?.browser_of_target(&self.target)) else { return };
            let Some(host) = browser.host() else { return };
            let (Some(frame), Some(entry)) = (browser.main_frame(), host.visible_navigation_entry()) else { return };
            let window = window_of(&browser);
            if !window.is_null() && crate::hidden_ws::is_hidden(window)
                && browser.can_go_back() == 0 && browser.can_go_forward() == 0
                && unused_new_tab_url(&CefString::from(&frame.url()).to_string())
                && unused_new_tab_url(&CefString::from(&entry.url()).to_string())
                && permit(crate::hidden_ws::owner_of(window).as_deref()) {
                // Keep the window check and the non-forced close on the same UI turn.
                host.close_browser(0);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn unused_new_tab_url(url: &str) -> bool {
    matches!(url, "about:blank" | "chrome://newtab/" | "chrome://new-tab-page/")
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn late_tab_cleanup_requires_an_exact_unused_address() {
    assert!(unused_new_tab_url("about:blank") && unused_new_tab_url("chrome://newtab/"));
    for url in ["", "about:blank#draft", "chrome://newtab/?q=typed", "https://site.test/"] {
        assert!(!unused_new_tab_url(url));
    }
}

#[cfg(target_os = "macos")]
type InUserWindowsDone = Box<dyn FnOnce(Vec<String>) + Send>;

#[cfg(target_os = "macos")]
wrap_task! {
    struct InUserWindows {
        targets: Vec<String>,
        done: Arc<Mutex<Option<InUserWindowsDone>>>,
    }

    impl Task {
        fn execute(&self) {
            let Some(done) = self.done.lock().expect("done lock").take() else { return };
            // 잠금은 이 문장에서 풀린다: 답은 잠금 밖에서 한다
            // Dropping the callback reports an incomplete lookup, not an empty result.
            if let Some(found) = targets_in_user_windows(&self.targets) {
                done(found);
            }
        }
    }
}

/// `targets` 가운데 지금 사용자 창에 든 탭(UI 스레드).
#[cfg(target_os = "macos")]
fn targets_in_user_windows(targets: &[String]) -> Option<Vec<String>> {
    let h = Handler::instance()?;
    let h = h.lock().ok()?;
    let mut moved = Vec::new();
    for target in targets {
        let window = window_of(&h.browser_of_target(target)?);
        if window.is_null() || crate::hidden_ws::is_undecided(window) {
            return None;
        }
        if crate::hidden_ws::is_user_window(window) {
            moved.push(target.clone());
        }
    }
    Some(moved)
}

// ---- 작업공간 창의 숨김 정책과의 연결 (`hidden_ws.rs`, `agent_ui.rs`) ----

/// 브라우저가 든 창(NSWindow). 창 없는 브라우저면 null.
#[cfg(target_os = "macos")]
pub fn window_of(browser: &Browser) -> *mut objc2::runtime::AnyObject {
    use objc2::msg_send;
    let Some(host) = browser.host() else { return std::ptr::null_mut() };
    let view = host.window_handle() as *mut objc2::runtime::AnyObject;
    if view.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: 브라우저의 뷰(NSView)에 표준 메시지를 보낸다. UI 스레드.
    unsafe { msg_send![view, window] }
}

/// 이 창(NSWindow 포인터)에 든 브라우저들의 주소: 메인 프레임의 주소와, 아직 확정되지 않은 이동이면 그 주소(`visible_navigation_entry`). 창이 처음 표시되기 전에 부른다(UI 스레드).
/// 핸들러를 지금 잠글 수 없으면(같은 스레드가 쥐고 있다) None: 부른 쪽은 확인하지 못한 것으로 본다.
#[cfg(target_os = "macos")]
pub fn urls_in_window(window: *mut std::ffi::c_void) -> Option<Vec<String>> {
    let h = Handler::instance()?;
    let h = h.try_lock().ok()?;
    let window = window as *mut objc2::runtime::AnyObject;
    let mut out = Vec::new();
    for b in h.browser_list.iter().filter(|b| window_of(b) == window) {
        if let Some(f) = b.main_frame() {
            out.push(CefString::from(&f.url()).to_string());
        }
        if let Some(e) = b.host().and_then(|host| host.visible_navigation_entry()) {
            out.push(CefString::from(&e.url()).to_string());
        }
    }
    Some(out)
}

/// 이 창(NSWindow 포인터)이 작업공간의 탭이 연 팝업 창이면 그 작업공간 id. 창이 처음 표시되기 전에 부른다(UI 스레드).
/// 창에 든 탭이 이미 작업공간의 탭이거나, 그 탭을 열어 준 탭(`opener_identifier`)을 따라 올라가며(팝업이 연 팝업, 몇 겹이든) 만나는 첫 작업공간 탭의 작업공간이다.
/// 에이전트가 아직 장부에 올리지 못한 탭(대상 id를 모른다, 작업공간 탭이 연 탭이라 세션에서 빠졌지만 아직 작업공간에 들지 않았다)은 그 탭이 든 창의 주인
/// (작업공간 창으로 정해진 창)을 따른다. 사용자 탭은 작업공간 창 안에 있어도 창의 주인을 따르지 않는다(사용자가 끌어 넣은 탭의 팝업은 보인다).
/// 사용자 창에 연 에이전트 탭(작업공간 없음)이나 사용자 탭이 연 팝업은 None: 사용자에게 보인다.
/// 다른 창에서 이 창으로 옮겨 온 탭(사용자가 탭을 끌어 새 창으로 떼어 냈다)은 이 창의 팝업이 아니다: 그 탭도, 그 탭을 연 탭도 이 창을 정하지 않는다.
/// 사용자가 보이는 작업공간 창에서 떼어 낸 창은 사용자 창이 되고, 그 탭은 탭 끌기 점검이 사용자 탭으로 돌린다(`workspace_tabs_moved_to_user_windows`).
#[cfg(target_os = "macos")]
pub fn workspace_of_new_window(window: *mut std::ffi::c_void) -> Option<String> {
    let h = Handler::instance()?;
    let mut h = h.try_lock().ok()?;
    let window = window as *mut objc2::runtime::AnyObject;
    // 이 창에서 처음 본 탭(이 창에서 태어난 탭)만 남긴다
    let here: Vec<i32> = h.browser_list.iter().filter(|b| window_of(b) == window).map(|b| b.identifier()).collect();
    let born_here: Vec<i32> = here.into_iter().filter(|id| note_home(&mut h.home_window, *id, window as usize)).collect();
    // 탭 하나로 정할 수 있으면 그 작업공간
    let workspace_of = |b: &Browser| -> Option<String> {
        let target = h.targets.get(&b.identifier());
        if let Some(ws) = target.and_then(|t| crate::engine::workspace_instance_of_target(t)) {
            return Some(ws);
        }
        let not_registered = target.is_none_or(|t| crate::engine::is_agent_target(t));
        let w = window_of(b);
        if not_registered && w != window { crate::hidden_ws::owner_of(w) } else { None }
    };
    // 사용자가 자기 창으로 가져간 탭(`engine::is_taken_target`)에서 연 탭 줄을 끊는다: 그 탭과 그 탭이 연 팝업은 처음에 작업공간 탭이 열었어도 사용자의 것이다
    let taken = |b: &Browser| h.targets.get(&b.identifier()).is_some_and(|t| crate::engine::is_taken_target(t));
    for b in h.browser_list.iter().filter(|b| born_here.contains(&b.identifier())) {
        if let Some(ws) = h.targets.get(&b.identifier()).and_then(|t| crate::engine::workspace_instance_of_target(t)) {
            return Some(ws);
        }
        if taken(b) {
            continue;
        }
        let mut opener = b.host().map(|host| host.opener_identifier()).unwrap_or(0);
        for _ in 0..16 {
            if opener == 0 {
                break;
            }
            let Some(o) = h.browser_list.iter().find(|x| x.identifier() == opener) else { break };
            if taken(o) {
                break;
            }
            if let Some(ws) = workspace_of(o) {
                return Some(ws);
            }
            opener = o.host().map(|host| host.opener_identifier()).unwrap_or(0);
        }
    }
    None
}

/// 탭 `id`가 지금 창 `window`에 있다: 처음 본 창을 적고, 그 창이 지금 창이면 true(이 창에서 태어났다). 다른 창에서 처음 보았으면 false(옮겨 왔다).
#[cfg(target_os = "macos")]
fn note_home(homes: &mut HashMap<i32, usize>, id: i32, window: usize) -> bool {
    *homes.entry(id).or_insert(window) == window
}

/// 이 창(NSWindow 포인터)에 대상 id가 `targets` 가운데 하나인 탭이 있는가(UI 스레드). 핸들러를 지금 잠글 수 없으면 None.
#[cfg(target_os = "macos")]
pub fn window_holds_target(window: *mut std::ffi::c_void, targets: &[String]) -> Option<bool> {
    let h = Handler::instance()?;
    let h = h.try_lock().ok()?;
    let window = window as *mut objc2::runtime::AnyObject;
    Some(h.browser_list.iter().any(|b| h.targets.get(&b.identifier()).is_some_and(|t| targets.contains(t)) && window_of(b) == window))
}

/// 이 창(NSWindow 포인터)이 팝업 창인가(UI 스레드): 든 탭이 모두 다른 창의 탭이 `window.open`으로 연 것이다. 탭이 없거나 핸들러를 지금 잠글 수 없으면 None.
/// 같은 창 안에서 연 새 탭(`target=_blank`)은 그 창의 팝업이 아니다.
#[cfg(target_os = "macos")]
pub fn is_popup_window(window: *mut std::ffi::c_void) -> Option<bool> {
    let h = Handler::instance()?;
    let h = h.try_lock().ok()?;
    let window = window as *mut objc2::runtime::AnyObject;
    let here: Vec<&Browser> = h.browser_list.iter().filter(|b| window_of(b) == window).collect();
    if here.is_empty() {
        return None;
    }
    Some(here.iter().all(|b| {
        let opener = b.host().map(|host| host.opener_identifier()).unwrap_or(0);
        opener != 0 && h.browser_list.iter().find(|x| x.identifier() == opener).is_none_or(|o| window_of(o) != window)
    }))
}

/// 브라우저 번호가 `id`인 탭이 든 창(UI 스레드). 탭이 없거나 창이 없거나 핸들러를 지금 잠글 수 없으면 null.
#[cfg(target_os = "macos")]
pub fn window_of_browser(id: i32) -> *mut objc2::runtime::AnyObject {
    let Some(h) = Handler::instance() else { return std::ptr::null_mut() };
    let Ok(h) = h.try_lock() else { return std::ptr::null_mut() };
    h.browser_list.iter().find(|b| b.identifier() == id).map(window_of).unwrap_or(std::ptr::null_mut())
}

/// 지금 아는 브라우저(탭) 가운데 가장 새 번호(UI 스레드, CEF의 번호는 만들 때마다 커진다). 탭이 없으면 0, 핸들러를 지금 잠글 수 없으면 None.
#[cfg(target_os = "macos")]
pub fn newest_browser_id() -> Option<i32> {
    let h = Handler::instance()?;
    let h = h.try_lock().ok()?;
    Some(h.browser_list.iter().map(|b| b.identifier()).max().unwrap_or(0))
}

/// 이 창(NSWindow 포인터)이 다른 탭이 연 팝업 창인가(UI 스레드): 탭이 하나뿐이고 그 탭을 연 탭(`opener_identifier`)이 있다.
/// 작업공간의 탭 창은 앱이 만든 첫 탭(연 탭이 없다)으로 시작한다. 탭이 없거나 핸들러를 지금 잠글 수 없으면 None.
#[cfg(target_os = "macos")]
pub fn window_is_lone_popup(window: *mut std::ffi::c_void) -> Option<bool> {
    let h = Handler::instance()?;
    let h = h.try_lock().ok()?;
    let window = window as *mut objc2::runtime::AnyObject;
    let here: Vec<&Browser> = h.browser_list.iter().filter(|b| window_of(b) == window).collect();
    match here.as_slice() {
        [] => None,
        [only] => Some(only.host().is_some_and(|host| host.opener_identifier() != 0)),
        _ => Some(false),
    }
}

/// 이 창(NSWindow 포인터)에 든 브라우저(탭) 하나의 번호(UI 스레드). 탭이 없거나 핸들러를 지금 잠글 수 없으면 None.
#[cfg(target_os = "macos")]
pub fn a_browser_in_window(window: *mut std::ffi::c_void) -> Option<i32> {
    let h = Handler::instance()?;
    let h = h.try_lock().ok()?;
    let window = window as *mut objc2::runtime::AnyObject;
    h.browser_list.iter().find(|b| window_of(b) == window).map(|b| b.identifier())
}

/// 대상 id가 `target`인 탭이 든 창(UI 스레드). 탭을 모르거나 창이 없거나 핸들러를 지금 잠글 수 없으면 null.
#[cfg(target_os = "macos")]
pub fn window_of_target(target: &str) -> *mut objc2::runtime::AnyObject {
    let Some(h) = Handler::instance() else { return std::ptr::null_mut() };
    let Ok(h) = h.try_lock() else { return std::ptr::null_mut() };
    h.browser_of_target(target).map(|b| window_of(&b)).unwrap_or(std::ptr::null_mut())
}

/// 작업공간이 끝났을 때 그 작업공간의 창에 남은 탭 하나의 주인(`agent_ui::release_check`가 창을 어떻게 할지 정한다).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabOwner {
    /// 대상 id를 아직 모른다(막 만들어진 탭): 잠시 뒤 다시 본다.
    Unknown,
    /// 끝난 작업공간의 탭이 아직 닫히는 중이다(세션에서 빠진 에이전트 탭인데 속한 작업공간이 없다).
    Closing,
    /// 살아 있는 작업공간(id)의 탭.
    Workspace(String),
    /// 사용자의 탭(사용자가 끌어 넣은 자기 탭, 사용자 창에 연 에이전트 탭).
    User,
}

/// 작업공간 id가 `ids` 가운데 하나인 창들과 그 창에 남은 탭의 주인(UI 스레드). (창, 창의 주인 id, 탭마다의 주인).
#[cfg(target_os = "macos")]
pub fn windows_owned_by(ids: &[String]) -> Vec<(*mut objc2::runtime::AnyObject, String, Vec<TabOwner>)> {
    let Some(h) = Handler::instance() else { return Vec::new() };
    let Ok(h) = h.lock() else { return Vec::new() };
    let mut out: Vec<(*mut objc2::runtime::AnyObject, String, Vec<TabOwner>)> = Vec::new();
    for b in h.browser_list.iter() {
        let w = window_of(b);
        let Some(owner) = (!w.is_null()).then(|| crate::hidden_ws::owner_of(w)).flatten().filter(|o| ids.contains(o)) else { continue };
        let tab = match h.targets.get(&b.identifier()) {
            None => TabOwner::Unknown,
            Some(t) => match crate::engine::workspace_instance_of_target(t) {
                Some(id) => TabOwner::Workspace(id),
                None if crate::engine::is_agent_target(t) => TabOwner::Closing,
                None => TabOwner::User,
            },
        };
        match out.iter_mut().find(|(x, _, _)| *x == w) {
            Some((_, _, tabs)) => tabs.push(tab),
            None => out.push((w, owner, vec![tab])),
        }
    }
    out
}

/// 작업공간 `id`(`WorkspaceSummary::id`)의 창들(NSWindow 포인터, 겹치지 않게): 이 작업공간의 창으로 정해진 창(예약을 가져간 창과 작업공간 탭이 연 팝업 창)과,
/// 사용자가 이 작업공간의 탭을 옮겨 넣은 다른 작업공간의 창이다(UI 스레드: 표시기에 보이는 탭은 모두 열 수 있어야 한다).
/// 같은 이름의 끝난 작업공간이 남긴 창은 id가 달라 들지 않는다.
/// 사용자 창은 넣지 않는다: 사용자가 작업공간 탭을 자기 창으로 옮기면 그 탭은 사용자 탭이 된다(`workspace_tabs_moved_to_user_windows`).
/// 2026-11-20부터 표시기는 창을 보이지 않아(`hidden_ws::reveal`과 함께) 부르는 곳이 없다.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn workspace_windows(id: &str) -> Vec<*mut objc2::runtime::AnyObject> {
    let Some(h) = Handler::instance() else { return Vec::new() };
    let Ok(h) = h.lock() else { return Vec::new() };
    let mut out: Vec<*mut objc2::runtime::AnyObject> = Vec::new();
    for b in h.browser_list.iter() {
        let w = window_of(b);
        if w.is_null() || out.contains(&w) {
            continue;
        }
        let Some(owner) = crate::hidden_ws::owner_of(w) else { continue };
        if owner == id || h.targets.get(&b.identifier()).and_then(|t| crate::engine::workspace_instance_of_target(t)).as_deref() == Some(id) {
            out.push(w);
        }
    }
    out
}

/// 탭 끌기를 알아보려고 지난 점검(`workspace_tabs_moved_to_user_windows`) 때 적어 둔 것.
#[derive(Default)]
pub struct TabPlaces {
    /// 탭(브라우저 번호)마다 그때 들어 있던 창(NSWindow 포인터). 주인이 정해지기 전의 탭도 적는다.
    tab: std::collections::HashMap<i32, usize>,
    /// 창마다 그때 사용자 창이었는가.
    user: std::collections::HashMap<usize, bool>,
    /// 사용자가 다른 창에서 사용자 창으로 옮겼고 아직 그 사용자 창에 있는 탭. 옮길 때 아직 작업공간 탭이 아니었으면(에이전트가 장부에 올리기 전) 올라오는 대로 알린다.
    moved: std::collections::HashSet<i32>,
}

impl TabPlaces {
    /// 이번 점검에서 탭 `id`가 창 `at`(None이면 지금 창이 없다: 창 사이를 옮기는 중)에 있다. `is_user`는 그 창이 지금 사용자 창인가, `workspace`는 그 탭이 지금 작업공간 탭인가.
    /// 이번 자리를 `next`에 적고, 사용자가 사용자 창으로 옮긴 작업공간 탭으로 알릴 때면 true.
    /// 옮겼다는 것은 탭이 든 창이 바뀐 것으로만 안다: 지난 점검 때와 다른 창에 있고, 지금 창이 사용자 창이며 그 창이 지난 점검 때도 사용자 창이었거나 그 사이 새로 생긴 창이다.
    fn observe(&self, next: &mut TabPlaces, id: i32, at: Option<usize>, is_user: bool, workspace: bool) -> bool {
        let Some(at) = at else {
            // 지난 자리를 그대로 두고 다음 점검이 새 창을 본다
            if let Some(p) = self.tab.get(&id) {
                next.tab.insert(id, *p);
            }
            if self.moved.contains(&id) {
                next.moved.insert(id);
            }
            return false;
        };
        next.tab.insert(id, at);
        next.user.insert(at, is_user);
        if !is_user {
            return false;
        }
        let moved = self.moved.contains(&id) || (self.tab.get(&id).is_some_and(|p| *p != at) && self.user.get(&at).is_none_or(|was| *was));
        if !moved {
            return false;
        }
        if workspace {
            return true;
        }
        next.moved.insert(id);
        false
    }
}

/// 사용자가 자기 창(사용자 창)으로 옮긴 작업공간 탭들의 대상 id(UI 스레드). 탭을 옮겼다는 것은 탭이 든 창이 바뀐 것으로만 안다(`TabPlaces::observe`).
/// - 작업공간이 끝나 그 창이 사용자 창으로 돌아간 것(`hidden_ws::release`)은 탭이 움직이지 않았으므로 넣지 않는다: 그 창에 남은 다른 작업공간의 탭은 그 작업공간에 남는다.
/// - 처음 본 자리가 사용자 창인 탭(에이전트가 그 창에 연 탭)은 넣지 않는다.
/// - 탭의 자리는 주인이 정해지기 전(대상 id를 모른다, 에이전트가 아직 장부에 올리지 않았다)부터 적는다: 작업공간 창에서 장부에 오르기 전에 끌어낸 탭도 옮긴 것으로 알고,
///   장부에 오르는 대로 알린다.
/// - 아직 정하지 않은 창(첫 표시 전, 첫 표시를 미루는 중)에 든 탭은 옮기는 중으로 본다: 정해진 뒤에 사용자 창이면 옮긴 것으로 안다
///   (미루는 동안 사용자 창이 아닌 것으로 적어 두면, 정해진 뒤에는 탭이 그 창에서 움직이지 않아 끝내 알리지 못한다).
/// 탭마다 처음 본 창도 여기서 적는다(`workspace_of_new_window`가 새 창으로 떼어 낸 탭을 가린다).
#[cfg(target_os = "macos")]
pub fn workspace_tabs_moved_to_user_windows(seen: &mut TabPlaces) -> Vec<String> {
    let Some(h) = Handler::instance() else { return Vec::new() };
    let Ok(mut h) = h.try_lock() else { return Vec::new() };
    let h = &mut *h;
    let mut next = TabPlaces::default();
    let mut out = Vec::new();
    for b in h.browser_list.iter() {
        let w = window_of(b);
        if !w.is_null() {
            h.home_window.entry(b.identifier()).or_insert(w as usize);
        }
        let at = (!w.is_null() && !crate::hidden_ws::is_undecided(w)).then_some(w as usize);
        let target = h.targets.get(&b.identifier());
        let workspace = target.is_some_and(|t| crate::engine::workspace_instance_of_target(t).is_some());
        if seen.observe(&mut next, b.identifier(), at, at.is_some() && crate::hidden_ws::is_user_window(w), workspace) {
            out.extend(target.cloned());
        }
    }
    *seen = next;
    out
}

#[cfg(test)]
mod tab_places_tests {
    use super::TabPlaces;

    /// 한 번의 점검: (탭, 창, 사용자 창인가, 작업공간 탭인가)를 차례로 보고 알린 탭 번호를 돌려준다.
    fn sweep(seen: &mut TabPlaces, now: &[(i32, Option<usize>, bool, bool)]) -> Vec<i32> {
        let mut next = TabPlaces::default();
        let out = now.iter().filter(|(id, at, user, ws)| seen.observe(&mut next, *id, *at, *user, *ws)).map(|(id, ..)| *id).collect();
        *seen = next;
        out
    }

    const WS_WINDOW: usize = 0x10;
    const USER_WINDOW: usize = 0x20;

    #[test]
    fn a_tab_dragged_from_a_workspace_window_into_a_user_window_is_taken() {
        let mut s = TabPlaces::default();
        assert!(sweep(&mut s, &[(1, Some(WS_WINDOW), false, true), (9, Some(USER_WINDOW), true, false)]).is_empty());
        assert_eq!(sweep(&mut s, &[(1, Some(USER_WINDOW), true, true), (9, Some(USER_WINDOW), true, false)]), vec![1]);
        // 한 번만 알린다
        assert!(sweep(&mut s, &[(1, Some(USER_WINDOW), true, true)]).is_empty());
    }

    #[test]
    fn a_window_handed_back_to_the_user_when_its_workspace_ended_takes_no_tab() {
        let mut s = TabPlaces::default();
        // 작업공간 A의 창에 작업공간 B의 탭(2)이 있다. A가 끝나 그 창이 사용자 창이 되었다: 탭은 움직이지 않았다
        sweep(&mut s, &[(2, Some(WS_WINDOW), false, true)]);
        assert!(sweep(&mut s, &[(2, Some(WS_WINDOW), true, true)]).is_empty());
        assert!(sweep(&mut s, &[(2, Some(WS_WINDOW), true, true)]).is_empty());
        // 그 뒤 사용자가 그 탭을 다른 사용자 창으로 옮기면 가져간 것이다
        sweep(&mut s, &[(9, Some(USER_WINDOW), true, false), (2, Some(WS_WINDOW), true, true)]);
        assert_eq!(sweep(&mut s, &[(9, Some(USER_WINDOW), true, false), (2, Some(USER_WINDOW), true, true)]), vec![2]);
    }

    #[test]
    fn a_tab_moved_into_a_window_that_was_just_handed_back_is_not_taken() {
        let mut s = TabPlaces::default();
        // 탭(3)이 다른 작업공간 창에서 이 창으로 옮겨진 사이에 이 창이 사용자 창으로 돌아갔다: 지난 점검 때 이 창은 작업공간 창이었다
        sweep(&mut s, &[(3, Some(0x30), false, true), (4, Some(WS_WINDOW), false, true)]);
        assert!(sweep(&mut s, &[(3, Some(WS_WINDOW), true, true), (4, Some(WS_WINDOW), true, true)]).is_empty());
    }

    #[test]
    fn a_tab_the_agent_opened_in_a_user_window_stays_the_agents() {
        let mut s = TabPlaces::default();
        assert!(sweep(&mut s, &[(5, Some(USER_WINDOW), true, true)]).is_empty());
        assert!(sweep(&mut s, &[(5, Some(USER_WINDOW), true, true)]).is_empty());
    }

    #[test]
    fn a_tab_dragged_out_before_the_agent_registered_it_is_taken_once_it_is_registered() {
        let mut s = TabPlaces::default();
        // 작업공간 창에 막 열린 탭(6): 아직 장부에 없다(대상 id를 모르거나 에이전트가 올리기 전)
        sweep(&mut s, &[(6, Some(WS_WINDOW), false, false), (9, Some(USER_WINDOW), true, false)]);
        assert!(sweep(&mut s, &[(6, Some(USER_WINDOW), true, false), (9, Some(USER_WINDOW), true, false)]).is_empty());
        // 창에서 떼어 옮기는 사이(창 없음)에도 잊지 않는다
        assert!(sweep(&mut s, &[(6, None, false, false)]).is_empty());
        assert_eq!(sweep(&mut s, &[(6, Some(USER_WINDOW), true, true)]), vec![6]);
    }

    #[test]
    fn a_tab_moved_back_into_a_workspace_window_before_it_was_registered_is_not_taken() {
        let mut s = TabPlaces::default();
        sweep(&mut s, &[(7, Some(WS_WINDOW), false, false), (9, Some(USER_WINDOW), true, false)]);
        sweep(&mut s, &[(7, Some(USER_WINDOW), true, false), (9, Some(USER_WINDOW), true, false)]);
        sweep(&mut s, &[(7, Some(WS_WINDOW), false, false)]);
        assert!(sweep(&mut s, &[(7, Some(WS_WINDOW), false, true)]).is_empty());
    }

    #[test]
    fn a_tab_torn_off_into_a_new_user_window_is_taken() {
        let mut s = TabPlaces::default();
        sweep(&mut s, &[(8, Some(WS_WINDOW), false, true)]);
        assert_eq!(sweep(&mut s, &[(8, Some(0x40), true, true)]), vec![8]);
    }

    /// 떼어 낸 새 창이 아직 정해지지 않은 동안(첫 표시를 미루는 중) 본 탭은 옮기는 중이다(`None`): 그 창이 사용자 창으로 정해진 뒤에 옮긴 것으로 안다.
    #[test]
    fn a_tab_torn_off_into_a_window_still_being_decided_is_taken_once_it_is_a_user_window() {
        let mut s = TabPlaces::default();
        sweep(&mut s, &[(8, Some(WS_WINDOW), false, true)]);
        assert!(sweep(&mut s, &[(8, None, false, true)]).is_empty());
        assert_eq!(sweep(&mut s, &[(8, Some(0x40), true, true)]), vec![8]);
    }

    /// 새 창에 든 탭이 그 창에서 태어났는지(팝업) 다른 창에서 옮겨 왔는지(탭 떼어 내기)는 그 탭을 처음 본 창으로 가린다.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_tab_first_seen_in_another_window_was_not_born_in_the_new_window() {
        let mut homes = std::collections::HashMap::new();
        // 팝업: 처음부터 그 창에 있다(첫 표시를 미루며 여러 번 보아도 같다)
        assert!(super::note_home(&mut homes, 1, 0x50));
        assert!(super::note_home(&mut homes, 1, 0x50));
        // 작업공간 창에서 본 탭을 새 창에서 다시 본다: 옮겨 왔다
        assert!(super::note_home(&mut homes, 2, WS_WINDOW));
        assert!(!super::note_home(&mut homes, 2, 0x60));
        // 다시 처음 창으로 돌아와도 그 창의 탭이다
        assert!(super::note_home(&mut homes, 2, WS_WINDOW));
    }
}


#[cfg(test)]
mod cancel_tests {
    use super::*;

    /// 끝내는 동안 마지막 탭이 닫혀 켜진 닫는 중 표시는 끝내기를 취소하면 내려간다: 남아 있으면 다음 Cmd+Q가 닫는 중의 지름길로 빠져 아무것도 닫지 않았다.
    #[test]
    fn a_cancelled_quit_clears_the_closing_mark() {
        let mut h = Handler {
            browser_list: Vec::new(),
            is_closing: true,
            weak_self: Weak::new(),
            targets: HashMap::new(),
            probes: HashMap::new(),
            waiting_create: None,
            awaiting_id: HashMap::new(),
            #[cfg(target_os = "macos")]
            home_window: HashMap::new(),
        };
        h.resume_after_cancelled_quit();
        assert!(!h.is_closing());
    }
}
