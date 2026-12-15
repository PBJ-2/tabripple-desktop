//! TabRipple Desktop: Rust + CEF(Chrome 스타일). 탭 줄·주소창·확장 메뉴는 Chrome 자체 창이고,
//! 탭 동결·보관·직전 탭 전환은 Rust 컨트롤러(`tabripple-core`)가 브라우저 수준 CDP(파이프)로 맡는다.

#[cfg(target_os = "macos")]
mod agent_ui;
mod apikey;
mod app;
#[cfg(target_os = "macos")]
mod clone_sweep;
mod closedtabs;
mod copy_zoom;
#[cfg(target_os = "macos")]
mod crashprompt;
#[cfg(target_os = "macos")]
mod delegate_relay;
mod engine;
mod devtools;
mod downloads;
mod envscrub;
mod exitmark;
mod fonttee;
mod footprint;
mod frozen_cmd;
mod guard;
mod handler;
#[cfg(target_os = "macos")]
mod hidden_ws;
mod ipc;
mod keepmenu;
#[cfg(target_os = "macos")]
mod keychain;
#[cfg(all(target_os = "macos", any(test, feature = "test-switches")))]
mod display_fence;
#[cfg(all(target_os = "macos", feature = "test-switches"))]
mod focus_sim;
#[cfg(all(target_os = "macos", feature = "test-switches"))]
mod hidden;
#[cfg(all(target_os = "macos", feature = "test-switches"))]
mod selfopen;
#[cfg(target_os = "macos")]
mod idle;
#[cfg(target_os = "macos")]
mod mac;
mod memflags;
mod memsave;
#[cfg(target_os = "macos")]
mod menu;
mod menudata;
#[cfg(target_os = "macos")]
mod menufeeds;
#[cfg(target_os = "macos")]
mod nativehosts;
mod onscreen;
mod openurl;
#[cfg(target_os = "macos")]
mod overlay_fx;
#[cfg(target_os = "macos")]
mod overlaylog;
mod pipe;
mod privacy;
mod profiles;
#[cfg(target_os = "macos")]
mod quit;
#[cfg(target_os = "macos")]
mod quitlog;
#[cfg(target_os = "macos")]
mod reopen;
mod reply;
mod restore;
mod scheme;
mod scheme_reg;
mod sync_app;
#[cfg(feature = "test-switches")]
mod sync_spike;
#[cfg(target_os = "macos")]
mod secure_input;
mod testenv;
#[cfg(target_os = "macos")]
mod veil;
mod window_order;
#[cfg(target_os = "macos")]
mod windows;

use cef::*;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

/// Chrome 프로필(쿠키·확장), 탭 복사본, 보관 목록이 사는 곳. 시험 빌드만 `TABRIPPLE_DATA_DIR`로 다른 곳을 쓴다.
pub(crate) fn profile_dir() -> PathBuf {
    testenv::data_dir_override().unwrap_or_else(|| {
        let home = std::env::var_os("HOME").expect("HOME is not set");
        PathBuf::from(home).join("Library/Application Support/TabRipple Desktop")
    })
}

fn main() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let _library = {
        let loader = library_loader::LibraryLoader::new(&std::env::current_exe().unwrap(), false);
        assert!(loader.load());
        loader
    };

    // 사용할 CEF API 버전을 고정한다.
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    #[cfg(target_os = "macos")]
    mac::setup_simple_application();

    let args = args::Args::new();
    let Some(cmd_line) = args.as_cmd_line() else {
        return Err("Failed to parse command line arguments".into());
    };

    let switch = CefString::from("type");
    let is_browser_process = cmd_line.has_switch(Some(&switch)) != 1;
    let ret = execute_process(Some(args.as_main_args()), None::<&mut App>, std::ptr::null_mut());
    if !is_browser_process {
        assert!(ret >= 0, "cannot execute non-browser process");
        return Ok(());
    }
    assert_eq!(ret, -1, "cannot execute browser process");

    // 동기화 스파이크는 진짜 프로필의 암호 저장소와 방문 기록을 건드리고(S3는 방문 기록을 모두 지운다) 지정한 임시 폴더에서만 돈다.
    // 키체인을 읽거나 폴더를 만들기 전에, 맨 처음에 막는다.
    #[cfg(feature = "test-switches")]
    if testenv::sync_spike_requested() {
        sync_spike::require_scratch_profile(&profile_dir()).map_err(|why| format!("sync spike refused: {why}"))?;
    }

    // 구글 API 키(키체인)를 `GOOGLE_API_KEY`로 둔다: CEF 초기화 전, 다른 스레드가 생기기 전에. 키 값은 어디에도 쓰지 않는다.
    let has_api_key = apikey::install();

    // 시험 전용: 창을 투명하게 하고 앞으로 나오지 못하게 한다(창이 하나라도 만들어지기 전에). 릴리스에는 이 코드가 없다.
    #[cfg(all(target_os = "macos", feature = "test-switches"))]
    if testenv::hidden() {
        hidden::install();
    }
    // 시험 전용: 가상 화면 시험은 앱이 앞으로 나오지 못하게 막고 앞·뒤 상태를 신호로 흉내 낸다. 릴리스에는 이 코드가 없다.
    #[cfg(all(target_os = "macos", feature = "test-switches"))]
    if testenv::virtual_focus() {
        hidden::block_activation();
        focus_sim::install();
    }
    // 시험 전용: 앱의 창이 시험용 가상 디스플레이 밖(사용자 화면)에 보이지 않게 한다(창이 하나라도 만들어지기 전에). 릴리스에는 이 코드가 없다.
    #[cfg(all(target_os = "macos", feature = "test-switches"))]
    if let Some(display) = testenv::test_display() {
        display_fence::install(display);
    }

    // 작업공간 창을 화면에 내놓지 않는 창별 정책(제품 코드). 시험용 활성화 차단 뒤에 걸어, 그 위에서 작업공간 창이 부르는 활성화만 먼저 막는다. 창이 하나라도 만들어지기 전에.
    #[cfg(target_os = "macos")]
    hidden_ws::install();
    // 사용자가 창을 쓴 순서(주 창이 된 차례)를 적기 시작한다: 다른 앱에서 연 주소·독 클릭·메뉴가 가장 최근에 쓴 창을 고른다. 창이 하나라도 만들어지기 전에
    #[cfg(target_os = "macos")]
    window_order::install();

    // 시험 전용: 이 앱이 자기 자신에게 주소·문서 열기 Apple 이벤트를 보낸다(`selfopen.rs`). 릴리스에는 이 코드가 없다.
    #[cfg(all(target_os = "macos", feature = "test-switches"))]
    if let Some(path) = testenv::open_file() {
        selfopen::install(path, testenv::open_on_start());
    }

    let dir = profile_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create profile dir: {e}"))?;
    let dir_str = dir.to_string_lossy().into_owned();
    // 크로미움 로그(`cef.log`): 기본 수준(INFO)에서는 페이지의 console.log(토큰·이메일이 섞일 수 있다)까지 0644 파일에 쌓였다.
    // 릴리스는 로그를 끄고(LOGSEVERITY_DISABLE: 파일에는 아무것도, 표준 오류에는 FATAL만) 예전 버전이 남긴 파일을 지운다.
    // 시험 빌드만 진단을 위해 파일에 쓴다(페이지 콘솔 출력은 어느 빌드든 `privacy::QuietConsole`이 버린다).
    let cef_log = dir.join("cef.log");
    let (log_file, log_severity) = if testenv::ENABLED {
        (cef_log.to_string_lossy().into_owned(), LogSeverity::DEFAULT)
    } else {
        let _ = std::fs::remove_file(&cef_log);
        (String::new(), LogSeverity::DISABLE)
    };

    // CDP 파이프는 CEF 초기화 전에 fd 3·4에 걸어 둔다. 실패하면 파이프 스위치를 켜지 않고(앱은 평범한 Chrome처럼 동작) 이유를 남긴다.
    // 로그 파일은 그 뒤에 연다(먼저 열면 fd 3을 받았다가 파이프에 덮여 닫힌다).
    let pipe_result = pipe::install();
    if let Some(path) = testenv::log_file() {
        tabripple_core::trace::set_file(&path);
        tabripple_core::trace::set_verbose(testenv::log_verbose());
    }
    tabripple_core::trace::log(format!("shell start: data dir {dir_str}"));
    tabripple_core::trace::log(format!("google api key present: {has_api_key}"));
    // 강한 메모리 절약 모드(설정 화면, 기본 꺼짐): 렌더러 상한 같은 명령줄 스위치를 정하려고 크로미움을 켜기 전에 표지를 읽는다
    memsave::load(&dir.join("tabripple"));
    // 지난 실행이 깨끗이 끝났는지 본다(실행 표지). 깨끗했다면 지난 실행이 앱을 끝내며 닫은 탭들의 목록도 비운다(`exitmark.rs`). 크로미움을 켜기 전에 한다
    exitmark::begin(&dir);
    // 끝내기가 멈춰 감시 스레드가 `_exit`로 마무리하는 경우도 정상 종료다: 그 직전에 표지를 지운다
    #[cfg(target_os = "macos")]
    quit::before_hard_exit(exitmark::end_registered);
    #[cfg(target_os = "macos")]
    quitlog::init(&dir.join("tabripple"));
    #[cfg(target_os = "macos")]
    overlaylog::init(&dir.join("tabripple"));
    // 키보드 보안·iCloud 암호 같은 확장이 쓰는 프로그램(네이티브 메시징 호스트)의 등록 파일을 크롬 폴더에서 가져온다(`nativehosts.rs`).
    // 크로미움이 확장을 올리기 전에 한다. 이미 떠 있는 앱이 있어 곧 끝나는 실행이 해도 같은 결과라 괜찮다(다시 돌려도 바뀌는 것이 없다)
    #[cfg(target_os = "macos")]
    nativehosts::sync(&dir);
    let pipe_ends = match pipe_result {
        Ok(ends) => {
            pipe::INSTALLED.store(true, Ordering::Relaxed);
            tabripple_core::trace::log("pipe installed on fd 3/4");
            Some(ends)
        }
        Err(e) => {
            tabripple_core::trace::log(format!("pipe install failed: {e}"));
            eprintln!("tabripple: CDP 파이프를 만들지 못해 탭 동결·보관 없이 실행합니다: {e}");
            None
        }
    };

    // 샌드박스는 늘 켠다(헬퍼가 `libcef_sandbox`로 시트벨트를 건다. `bin/helper.rs`). 시험 빌드만 환경 변수로 끌 수 있고, 경고가 남는다.
    let no_sandbox = testenv::no_sandbox();
    #[cfg(feature = "test-switches")]
    if no_sandbox {
        tabripple_core::trace::log("WARNING: chromium sandbox disabled by TABRIPPLE_NO_SANDBOX=1");
        eprintln!("tabripple: 경고: TABRIPPLE_NO_SANDBOX=1 이라 크로미움 샌드박스를 끄고 실행합니다.");
    }
    // UI 언어는 macOS 언어 설정을 따른다. CEF는 locale이 비면 번들 선언과 무관하게 en-US로 시작한다(번들 쪽 설명은 build.sh).
    #[cfg(target_os = "macos")]
    let ui_locale = mac::ui_locale();
    #[cfg(not(target_os = "macos"))]
    let ui_locale = String::new();
    tabripple_core::trace::log(format!("ui locale: {ui_locale:?}"));
    // ProfileCreated writes the cookie-persistence mode into the startup preference before
    // on_context_initialized. Keep session cookies enabled, but remember the user's choice first.
    restore::before_cef(&dir);
    let settings = Settings {
        locale: CefString::from(ui_locale.as_str()),
        no_sandbox: i32::from(no_sandbox),
        // 릴리스는 받은 크로미움 명령줄 스위치를 쓰지 않는다(`--remote-debugging-port`, `--proxy-server`, `--load-extension` 등). `testenv::accepts_command_line`
        command_line_args_disabled: i32::from(!testenv::accepts_command_line()),
        log_severity,
        persist_session_cookies: 1,
        // root_cache_path == cache_path 이면 Chrome 스타일의 "Default" 프로필이 이 폴더 아래에 영속 저장된다.
        root_cache_path: CefString::from(dir_str.as_str()),
        cache_path: CefString::from(dir_str.as_str()),
        log_file: CefString::from(log_file.as_str()),
        ..Default::default()
    };

    let client = handler::TabRippleClient::new(handler::Handler::new());
    let mut cef_app = app::TabRippleApp::new(client);
    // 같은 프로필을 쓰는 앱이 이미 떠 있으면 CEF가 그쪽에 요청을 넘기고 0을 돌려준다: 조용히 끝낸다.
    if initialize(Some(args.as_main_args()), Some(&settings), Some(&mut cef_app), std::ptr::null_mut()) != 1 {
        exitmark::end(&dir);
        return Ok(());
    }

    // 강제 종료·충돌로 끝난 실행이 남긴 앱 번들 복제본을 지운다(`clone_sweep.rs`). 별도 스레드라 시작을 늦추지 않는다
    #[cfg(target_os = "macos")]
    clone_sweep::start();

    // 크로미움은 구글 API 키를 CEF를 켜는 동안 한 번 읽어 자기 메모리에 둔다(`apikey.rs`). 그 뒤로는 환경 변수가 필요 없으므로 지금 값까지 지워,
    // 이후에 뜨는 헬퍼(렌더러)가 환경으로 물려받지 못하게 한다. 켜는 동안 이미 뜬 헬퍼(GPU·네트워크)는 `bin/helper.rs`가 스스로 지운다.
    if apikey::present() {
        // SAFETY: 크로미움이 키를 읽은 뒤이고, 이 변수를 읽는 스레드는 더 없다(앱의 다른 스레드는 환경을 쓰지 않는다).
        let removed = unsafe { envscrub::scrub(c"GOOGLE_API_KEY") };
        tabripple_core::trace::log(format!("google api key removed from the environment: {removed}"));
    }

    // 컨트롤러는 이 앱이 실제로 뜬 뒤에 시작한다(다른 인스턴스가 이미 떠 있으면 위에서 끝나 저장 폴더를 건드리지 않는다).
    #[cfg(feature = "test-switches")]
    let spike = testenv::sync_spike();
    if let Some(ends) = pipe_ends {
        #[cfg(feature = "test-switches")]
        if let Some((scenario, out)) = spike {
            sync_spike::start(ends, scenario, out);
        } else {
            engine::start(ends, dir.clone());
        }
        #[cfg(not(feature = "test-switches"))]
        engine::start(ends, dir.clone());
    } else {
        // 컨트롤러 없이 도는 앱은 되살릴 세션이 없다: 바깥에서 온 주소를 기다리게 하지 않는다
        openurl::ready();
    }

    #[cfg(target_os = "macos")]
    let _delegate = mac::setup_app_delegate();

    run_message_loop();
    // 끝내기의 지켜보기를 멈추고, 감시 스레드가 이제부터 마무리(`shutdown`)에 걸리는 시간을 센다.
    // 감시 스레드가 바로 앞에서 프로세스를 끝내기로 했다면 이 함수는 돌아오지 않는다(마무리 도중에 `_exit`되지 않게 한쪽만 이긴다)
    #[cfg(target_os = "macos")]
    quit::loop_returned();
    engine::stop();
    shutdown();
    // 여기까지 왔으면 정상으로 끝난 것이다: 실행 표지를 지운다. 이 앞에서 죽거나 멈춰 강제로 끝나면 표지가 남아 다음 실행이 비정상 종료로 안다.
    // 끝내기가 닫기 직전에 한 저장(닫은 탭 목록 복사, 작업공간)이 실패했어도 표지를 남긴다(`quit::marker_may_be_cleared`)
    #[cfg(target_os = "macos")]
    let clear_marker = quit::marker_may_be_cleared();
    #[cfg(not(target_os = "macos"))]
    let clear_marker = true;
    if clear_marker {
        exitmark::end(&dir);
    }
    Ok(())
}
