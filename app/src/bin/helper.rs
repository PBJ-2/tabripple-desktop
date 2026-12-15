//! CEF 헬퍼 프로세스(GPU·렌더러·플러그인·알림). 번들 안에서 "<앱 이름> Helper (…)"라는 이름으로 복사돼 쓰인다.

#[path = "../scheme_reg.rs"]
#[allow(dead_code)] // SCHEME 상수는 브라우저 프로세스(scheme.rs)만 쓴다
mod scheme_reg;

#[path = "../ipc.rs"]
mod ipc;

#[path = "../envscrub.rs"]
mod envscrub;

use cef::{args::Args, *};

wrap_app! {
    struct HelperApp;

    impl App {
        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            scheme_reg::register(registrar);
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(PidReporter::new())
        }
    }
}

// 렌더러: 브라우저가 탭별 메모리를 재도록 이 프레임이 사는 프로세스 번호를 알린다(`ipc.rs`).
wrap_render_process_handler! {
    struct PidReporter;

    impl RenderProcessHandler {
        fn on_context_created(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, _context: Option<&mut V8Context>) {
            if let Some(frame) = frame {
                send_pid(frame, -1);
            }
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> i32 {
            let Some(message) = message else { return 0 };
            if CefString::from(&message.name()).to_string() != ipc::PID_QUERY {
                return 0;
            }
            let round = message.argument_list().map(|a| a.int(0)).unwrap_or(0);
            if let Some(frame) = frame {
                send_pid(frame, round);
            }
            1
        }
    }
}

fn send_pid(frame: &mut Frame, round: i32) {
    let Some(mut message) = process_message_create(Some(&CefString::from(ipc::PID_REPLY))) else { return };
    if let Some(args) = message.argument_list() {
        args.set_int(0, std::process::id() as i32);
        args.set_int(1, round);
        args.set_bool(2, frame.is_main());
    }
    frame.send_process_message(ProcessId::BROWSER, Some(&mut message));
}

fn main() {
    // 구글 API 키는 브라우저 프로세스만 쓴다(세이프 브라우징 요청의 주소를 만드는 곳). 브라우저가 CEF를 켜기 전에 환경 변수로 두었고 크로미움은 그 환경을 모든 헬퍼에 물려주므로,
    // 렌더러(웹 페이지를 그리는 프로세스) 등 어느 헬퍼든 다른 일보다 먼저, 스레드가 생기기 전에 값을 지운다(`apikey.rs`).
    // SAFETY: 프로세스 시작 직후 단일 스레드다.
    unsafe { envscrub::scrub(c"GOOGLE_API_KEY") };

    let args = Args::new();

    // 크로미움 샌드박스(macOS 시트벨트): 프레임워크를 읽기 전에, 헬퍼마다 `libcef_sandbox.dylib`로 이 프로세스에 샌드박스를 건다.
    // 브라우저 프로세스가 `no_sandbox`로 띄운 때(시험 전용 `TABRIPPLE_NO_SANDBOX=1`)에만 크로미움이 헬퍼에 `--no-sandbox`를 넘기고, 그때는 건너뛴다.
    #[cfg(target_os = "macos")]
    let _sandbox = (!std::env::args().any(|a| a == "--no-sandbox")).then(|| {
        let mut sandbox = cef::sandbox::Sandbox::new();
        sandbox.initialize(args.as_main_args());
        sandbox
    });

    #[cfg(target_os = "macos")]
    let _loader = {
        let loader = library_loader::LibraryLoader::new(&std::env::current_exe().unwrap(), true);
        assert!(loader.load());
        loader
    };

    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    execute_process(Some(args.as_main_args()), Some(&mut HelperApp::new()), std::ptr::null_mut());
}
