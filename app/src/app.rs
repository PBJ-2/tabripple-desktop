//! CEF 앱 객체: 파이프 디버깅 스위치와 사용자 지정 스킴을 등록하고, 브라우저 프로세스가 준비되면
//! 스킴 핸들러를 달고 Chrome 스타일 창(탭 줄·주소창·확장 메뉴는 Chrome이 그린다)을 연다.

use crate::{memflags, memsave, pipe, privacy, scheme, scheme_reg, testenv};
use cef::*;
use std::sync::atomic::Ordering;

pub const DEFAULT_URL: &str = "chrome://newtab/";

/// 명령줄의 첫 번째 비-스위치 인자 또는 --url= 값. 없으면 새 탭 페이지.
pub fn url_from_args() -> String {
    let mut url = None;
    for arg in std::env::args().skip(1) {
        if let Some(value) = arg.strip_prefix("--url=") {
            url = Some(value.to_string());
            break;
        }
        if !arg.starts_with('-') && url.is_none() {
            url = Some(arg);
        }
    }
    url.unwrap_or_else(|| DEFAULT_URL.to_string())
}

wrap_app! {
    pub struct TabRippleApp {
        client: Client,
    }

    impl App {
        fn on_before_command_line_processing(&self, process_type: Option<&CefString>, command_line: Option<&mut CommandLine>) {
            // 브라우저 프로세스(process_type이 비어 있다)에만 건다. 헬퍼 프로세스는 브라우저가 고른 스위치만 물려받는다.
            let is_browser = process_type.is_none_or(|t| t.to_string().is_empty());
            let (Some(command_line), true) = (command_line, is_browser) else { return };
            // 릴리스: 받은 명령줄은 이미 버렸다(`Settings::command_line_args_disabled`). CEF가 설정에서 만든 것 중에도
            // 원격 디버깅 포트처럼 밖에서 앱을 조종하게 하는 스위치가 있으면 한 번 더 지운다.
            if !testenv::ENABLED {
                for name in privacy::strip_denied(command_line) {
                    tabripple_core::trace::log(format!("command line: removed --{name}"));
                }
            }
            // CDP는 파이프(fd 3·4)로만: 파이프가 실제로 걸렸을 때만 켠다.
            if pipe::INSTALLED.load(Ordering::Relaxed) {
                command_line.append_switch(Some(&CefString::from("remote-debugging-pipe")));
            }
            // 집에 전화하기 줄이기(`privacy.rs`)
            privacy::apply_switches(command_line);
            // 핀 고정·탭 그룹을 되살리는 번들 확장(`restore.rs`)
            crate::restore::apply_bridge_switch(command_line);
            // 메모리 절약 스위치는 강한 메모리 절약 모드(설정 화면, 기본 꺼짐)에서만 더한다(`memsave.rs`). 평소에는 크로미움 기본 그대로다.
            let strong = memsave::active();
            // 메모리 바닥을 낮추는 기능 스위치(`memflags.rs`). 둘 다 `--disable-features`를 쓰므로 privacy가 정리한 목록에 이어 붙인다
            // (크로미움은 같은 스위치의 마지막 값만 읽는다)
            memflags::apply(command_line, strong);
            // 시험 빌드는 앱 번들 복제본 기능을 끈다(`clone_sweep.rs`)
            #[cfg(all(target_os = "macos", feature = "test-switches"))]
            crate::clone_sweep::apply_test_switch(command_line);
            // 렌더러 프로세스 상한: 동결 화면들이 한 프로세스를 나눠 쓰게 한다(`testenv::renderer_limit`). 명령줄에 이미 있으면 그 값을 따른다.
            let limit_switch = CefString::from("renderer-process-limit");
            if command_line.has_switch(Some(&limit_switch)) != 1 {
                if let Some(n) = testenv::renderer_limit(strong) {
                    tabripple_core::trace::log(format!("memsave: --renderer-process-limit={n}"));
                    command_line.append_switch_with_value(Some(&limit_switch), Some(&CefString::from(n.to_string().as_str())));
                }
            }
            #[cfg(feature = "test-switches")]
            add_test_switches(command_line);
        }

        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            scheme_reg::register(registrar);
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(AppBrowserProcessHandler::new(self.client.clone()))
        }
    }
}

/// 시험 빌드 전용: 환경 변수가 있을 때만 CDP 포트를 연다(127.0.0.1). 키체인 승인 창을 띄울 수 없는 자동 시험에서는
/// 키체인 접근이 응답하지 않아 쿠키 저장소를 기다리는 http 요청이 모두 멈추므로 모의 키체인을 쓴다. 릴리스에는 이 코드가 없다.
#[cfg(feature = "test-switches")]
fn add_test_switches(command_line: &mut CommandLine) {
    let Some(port) = testenv::test_port() else { return };
    // 시험이 소리를 내지 않게 한다(`mute-audio`는 AudioContext의 running 상태를 바꾸지 않는다). 화면이 잠겨 있거나 창이 가려져도 탭이 보이는 상태로 남게 한다(그렇지 않으면 탭이 모두 숨김으로 보인다).
    let mut switches = vec!["use-mock-keychain", "mute-audio"];
    // 제품에는 없는 전역 스위치: 탭이 가려져도 그리게 한다. 끄고 돌리면 작업공간 탭이 이것 없이 정상 속도인지 볼 수 있다(`testenv::no_render_flags`)
    if !testenv::no_render_flags() {
        switches.extend(["disable-backgrounding-occluded-windows", "disable-renderer-backgrounding"]);
    }
    for switch in switches {
        command_line.append_switch(Some(&CefString::from(switch)));
    }
    command_line.append_switch_with_value(Some(&CefString::from("remote-debugging-port")), Some(&CefString::from(port.to_string().as_str())));
    command_line.append_switch_with_value(Some(&CefString::from("remote-allow-origins")), Some(&CefString::from("*")));
}

wrap_browser_process_handler! {
    struct AppBrowserProcessHandler {
        client: Client,
    }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            scheme::register_factories();
            // 집에 전화하기 줄이기: 전역 설정과 기본 프로필 설정값(`privacy.rs`)
            privacy::apply_local_state_prefs();
            // 숨김 작업공간 창만 있는 프로필(`profiles.rs`)이 크롬의 "마지막으로 쓴 프로필"·"지난번 열린 프로필"이 되지 않게 한다(사용자가 자기 창으로 쓰는 프로필은 그대로)
            crate::profiles::guard_local_state();
            // 크롬의 메모리 절약 모드는 끈다: 탭리플의 탭 재우기와 같은 탭을 두고 다투지 않게(`memsave.rs`)
            memsave::turn_off_chrome_memory_saver();
            if let Some(context) = request_context_get_global_context() {
                privacy::apply_profile_prefs(&context);
                // 사용자 프로필의 크롬 "항상 활성 상태로 유지할 사이트"를 탭리플 목록으로 한 번 옮긴다(`memsave`): 이 문맥은 `GuardContextHandler`를 거치지 않는다
                memsave::profile_opened(&context);
                // 크롬의 시작 설정(이어서 열기·새 탭 페이지·특정 페이지)을 읽어 둔다(`restore.rs`)
                crate::restore::decide_startup(&context);
            }

            // 동기화 스파이크 시험(`sync_spike.rs`)은 창을 만들지 않는다
            #[cfg(feature = "test-switches")]
            if testenv::sync_spike().is_some() {
                return;
            }

            // Views(CefBrowserView) 없이 네이티브 창으로 만들어야 Chrome 탭 스트립·주소창이 붙는다(cef-spike 조사 결과).
            let window_info = WindowInfo { runtime_style: RuntimeStyle::CHROME, ..Default::default() };
            // 켜지는 중에 다른 앱이 보낸 주소(기본 브라우저로 온 링크, 더블클릭한 문서)는 첫 창의 주소로 쓰지 않고 세션 복원이 끝난 뒤에 연다(`openurl.rs`):
            // 저장된 탭과 같은 주소로 시작하면 복원이 나머지 탭을 되살리지 못했다.
            crate::openurl::first_window_starting();
            // 지난 세션을 이어서 열 것이면 첫 창(시작 창)을 되살린 탭이 들어올 때까지 덮어 둔다: 새 탭 하나로 떴다가 탭이 하나씩 붙는 것이 보이지 않게(`restore.rs`)
            #[cfg(target_os = "macos")]
            crate::restore::hold_start_window();
            let url = CefString::from(url_from_args().as_str());
            crate::openurl::set_client(self.client.clone());
            let mut client = self.client.clone();
            browser_host_create_browser(Some(&window_info), Some(&mut client), Some(&url), Some(&BrowserSettings::default()), None, None);
        }

        // Chrome UI(새 탭 버튼, Cmd+N 등)로 열리는 창·탭도 이 클라이언트로 관리한다.
        fn default_client(&self) -> Option<Client> {
            Some(self.client.clone())
        }

        // 크롬 UI가 새로 만드는 프로필(시크릿 창 등)의 브라우저 없는 요청(서비스 워커 등)에도 같은 `tabripple://` 검사를 건다.
        fn default_request_context_handler(&self) -> Option<RequestContextHandler> {
            Some(crate::guard::GuardContextHandler::new())
        }
    }
}
