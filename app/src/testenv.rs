//! 자동 시험용 환경 변수. **cargo 기능 `test-switches`로 만든 빌드에만 있다.** 릴리스(`build.sh`)는 이 기능을 켜지 않으므로
//! 아래 이름들은 릴리스 실행 파일에 문자열로도 남지 않고(`build.sh`가 확인한다), 모든 함수가 평소 값을 돌려준다.
//! 시험 구동기(`tests/gui`)는 `build.sh --test-switches`로 만든 번들을 쓴다.
//!
//! - `TABRIPPLE_DATA_DIR`: 데이터 폴더(기본은 `~/Library/Application Support/TabRipple Desktop`).
//!   릴리스 앱은 이 변수를 읽지 않는다: 누군가 환경을 바꿔 프로필(쿠키·복사본)을 다른 사람도 읽을 수 있는 곳에 쓰게 할 수 있기 때문이다.
//!   에이전트 명령(`tabripple`)은 이 변수로 어느 앱의 소켓에 붙을지만 고르므로 그대로 읽는다(시험 빌드 앱의 소켓을 찾는 용도).
//! - `TABRIPPLE_TEST_PORT`: 127.0.0.1에 CDP 포트를 추가로 연다(시험 구동기가 실제 앱을 조종하려는 용도). 모의 키체인도 켠다.
//! - `TABRIPPLE_LOG`: 진단 로그 파일(탭 주소가 남는다).
//! - `TABRIPPLE_AUTO=0`: 자동 동결·보관 끄기.
//! - `TABRIPPLE_HIDDEN=1`: 창을 투명하게 하고 앱이 앞으로 나오지 못하게 한다(아직 실제 앱에서 확인하지 못했다).
//! - `TABRIPPLE_VIRTUAL_FOCUS=1`: (시험 포트가 있을 때만) 앱이 앞으로 나오는 길을 모두 막고(창은 평소처럼 보인다), 앞·뒤 상태를 구동기가 보내는 신호
//!   (SIGUSR1 = 앱에서 물러남, SIGUSR2 = 앱이 맨 앞에 옴)로 흉내 낸다. 가상 화면(Agent Screen)에서 사용자 화면·포커스를 건드리지 않고 시험하려는 용도(`focus_sim.rs`).
//! - `TABRIPPLE_TEST_DISPLAY=<CGDirectDisplayID>`: (시험 포트가 있을 때만) 앱의 창이 이 디스플레이(Agent Screen의 가상 디스플레이) 밖의 화면에 보이지 않게 한다.
//!   다른 화면에 걸치는 자리로 가는 창은 이 디스플레이 안으로 옮기고, 이 디스플레이가 없으면 가린다(`display_fence.rs`).
//! - `TABRIPPLE_NO_SANDBOX=1`: 크로미움 샌드박스 끄기(켜는 것이 기본이다. 끄면 경고를 남긴다).
//! - `TABRIPPLE_TEST_INCOGNITO=1`: (시험 포트가 있을 때만) 첫 창이 뜬 뒤 시크릿 창을 하나 연다.
//! - `TABRIPPLE_RENDERER_LIMIT`: 렌더러 프로세스 상한 바꾸기(릴리스는 강한 메모리 절약 모드에서만 `DEFAULT_RENDERER_LIMIT`, 평소에는 크로미움 기본).
//! - `TABRIPPLE_SETTINGS_JSON`: 코어 설정 일부를 바꾼다(예: 오래 보기 되살림을 끄거나 앱을 떠난 뒤 동결까지의 시간을 줄인다). 릴리스는 코어 기본값 그대로.
//! - `TABRIPPLE_LOG_VERBOSE=1`: 진단 로그에서 주소를 가리지 않는다.
//! - `TABRIPPLE_MEMFLAGS=0`: 메모리 바닥을 낮추는 기능 스위치(`memflags.rs`)를 더하지 않는다(대조 측정용). 이 스위치는 강한 메모리 절약 모드에서만 더해진다.
//! - `TABRIPPLE_TEST_VAULT_KEY`: (시험 포트가 있을 때만) 데이터 암호화 키(16진수 64자리). 구동기가 같은 키로 앱이 쓴 파일을 풀어 본다.
//! - `TABRIPPLE_TEST_GOOGLE_API_KEY`: (시험 포트가 있을 때만) 키체인 대신 쓸 구글 API 키(세이프 브라우징 시험용). 시험 포트가 있으면 앱은 실제 키체인의 키를 읽지 않는다.
//! - `TABRIPPLE_TEST_OPEN_FILE`·`TABRIPPLE_TEST_OPEN_ON_START=1`: (시험 포트가 있을 때만) 앱이 자기 자신에게 주소·문서 열기 Apple 이벤트를 보낸다(`selfopen.rs`). 다른 프로세스가 보내려면 자동화 동의 창이 필요해서 쓴다.
//!
//! 시험 빌드에서도 크로미움 명령줄은 그대로 받는다(구동기가 `--restore-last-session` 같은 스위치를 넘긴다). 릴리스는 받지 않는다(`accepts_command_line`).

use std::path::PathBuf;

/// 이 빌드에 시험 스위치가 있는가.
pub const ENABLED: bool = cfg!(feature = "test-switches");

/// 크로미움 렌더러 프로세스 상한 기본값. 프로세스가 이만큼 되면 새 화면은 같은 사이트의 기존 프로세스를 쓴다(다른 사이트의 프로세스는 쓰지 못한다: 사이트 격리는 그대로).
/// 동결 화면(`tabripple://frozen/…`)은 모두 한 사이트라서 탭마다 렌더러를 따로 갖지 않고 한 프로세스를 나눠 쓴다.
/// 크로미움 기본 상한은 램 크기로 정해져 이 Mac(램 48GB)에서는 82쯤이라 평소에는 닿지 않는다. 크롬 자신도 램 1GB 기기에서는 6을 쓴다.
/// 이 값은 강한 메모리 절약 모드(설정 화면, 기본 꺼짐)에서만 쓴다(`renderer_limit`).
pub const DEFAULT_RENDERER_LIMIT: u32 = 6;

/// 앱을 띄울 때 받은 크로미움 명령줄 스위치를 크로미움에 넘기는가. 릴리스는 넘기지 않는다(`Settings::command_line_args_disabled`):
/// `open -a … --args --remote-debugging-port=9222`, `--proxy-server`, `--load-extension`, `--no-sandbox` 같은 스위치로
/// 앱의 동작을 밖에서 바꾸지 못하게 한다. 우리 스위치는 `App::on_before_command_line_processing`에서 따로 더한다.
pub fn accepts_command_line() -> bool {
    ENABLED
}

#[cfg(feature = "test-switches")]
mod env {
    pub const DATA_DIR: &str = "TABRIPPLE_DATA_DIR";
    pub const TEST_PORT: &str = "TABRIPPLE_TEST_PORT";
    pub const LOG: &str = "TABRIPPLE_LOG";
    pub const SYNC_SPIKE: &str = "TABRIPPLE_SYNC_SPIKE";
    pub const SYNC_SPIKE_OUT: &str = "TABRIPPLE_SYNC_SPIKE_OUT";
    pub const AUTO: &str = "TABRIPPLE_AUTO";
    pub const HIDDEN: &str = "TABRIPPLE_HIDDEN";
    pub const VIRTUAL_FOCUS: &str = "TABRIPPLE_VIRTUAL_FOCUS";
    pub const TEST_DISPLAY: &str = "TABRIPPLE_TEST_DISPLAY";
    pub const NO_RENDER_FLAGS: &str = "TABRIPPLE_NO_RENDER_FLAGS";
    pub const NO_SANDBOX: &str = "TABRIPPLE_NO_SANDBOX";
    pub const TEST_INCOGNITO: &str = "TABRIPPLE_TEST_INCOGNITO";
    pub const RENDERER_LIMIT: &str = "TABRIPPLE_RENDERER_LIMIT";
    pub const SETTINGS_JSON: &str = "TABRIPPLE_SETTINGS_JSON";
    pub const LOG_VERBOSE: &str = "TABRIPPLE_LOG_VERBOSE";
    pub const TEST_VAULT_KEY: &str = "TABRIPPLE_TEST_VAULT_KEY";
    pub const MEMFLAGS: &str = "TABRIPPLE_MEMFLAGS";
    pub const TEST_GOOGLE_API_KEY: &str = "TABRIPPLE_TEST_GOOGLE_API_KEY";
    pub const TEST_OPEN_FILE: &str = "TABRIPPLE_TEST_OPEN_FILE";
    pub const TEST_OPEN_ON_START: &str = "TABRIPPLE_TEST_OPEN_ON_START";
    pub const QUIT_SAVE_DELAY_MS: &str = "TABRIPPLE_TEST_QUIT_SAVE_DELAY_MS";
    pub const QUIT_HOLD_LOOP: &str = "TABRIPPLE_TEST_QUIT_HOLD_LOOP";

    pub fn is_one(name: &str) -> bool {
        std::env::var(name).is_ok_and(|v| v == "1")
    }
}

/// 시험 전용 "보이지 않는 모드"(`TABRIPPLE_HIDDEN=1`): 창이 투명하고 앱이 앞으로 나오지 못한다(`hidden.rs`).
pub fn hidden() -> bool {
    #[cfg(feature = "test-switches")]
    return env::is_one(env::HIDDEN);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// 시험 전용 "가상 포커스"(`TABRIPPLE_VIRTUAL_FOCUS=1`, 시험 포트가 있을 때만): 앱을 앞으로 가져오는 호출은 모두 막고, 앞·뒤 상태는 신호로 흉내 낸다(`focus_sim.rs`).
pub fn virtual_focus() -> bool {
    #[cfg(feature = "test-switches")]
    return test_port().is_some() && env::is_one(env::VIRTUAL_FOCUS);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// 시험 전용 화면 울타리(`TABRIPPLE_TEST_DISPLAY`, 시험 포트가 있을 때만): 앱의 창을 보여도 되는 디스플레이 번호(`display_fence.rs`). 0이나 숫자가 아니면 없는 것으로 본다.
pub fn test_display() -> Option<u32> {
    #[cfg(feature = "test-switches")]
    {
        test_port()?;
        return std::env::var(env::TEST_DISPLAY).ok()?.trim().parse().ok().filter(|d| *d != 0);
    }
    #[cfg(not(feature = "test-switches"))]
    None
}

/// 시험 전용(`TABRIPPLE_NO_RENDER_FLAGS=1`): 시험 포트가 평소 함께 넣는 전역 렌더링 스위치(`disable-backgrounding-occluded-windows`, `disable-renderer-backgrounding`)를 넣지 않는다.
/// 제품은 이 스위치 없이 돌므로, 작업공간 탭이 이것 없이도 정상 속도로 그려지는지(탭별 포커스 에뮬레이션) 가르는 데 쓴다.
pub fn no_render_flags() -> bool {
    #[cfg(feature = "test-switches")]
    return env::is_one(env::NO_RENDER_FLAGS);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// 샌드박스를 끄는 명시적 스위치(`TABRIPPLE_NO_SANDBOX=1`). 평소에는 켜져 있고, 끄면 로그와 표준 오류에 경고를 남긴다. 릴리스는 늘 켠다.
pub fn no_sandbox() -> bool {
    #[cfg(feature = "test-switches")]
    return env::is_one(env::NO_SANDBOX);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// In a hidden test run, allow a relative Unix socket path when the data directory exceeds sun_path.
pub fn agent_socket() -> Option<PathBuf> {
    #[cfg(feature = "test-switches")]
    if hidden() && data_dir_override().is_some() {
        return std::env::var_os("TABRIPPLE_TEST_AGENT_SOCKET").filter(|v| !v.is_empty()).map(PathBuf::from);
    }
    None
}

/// 시험 포트. 숫자가 아니거나 0이면 없는 것으로 본다. 릴리스는 늘 없다(CDP는 fd 3·4 파이프로만).
pub fn test_port() -> Option<u16> {
    #[cfg(feature = "test-switches")]
    return std::env::var(env::TEST_PORT).ok()?.parse().ok().filter(|p| *p != 0);
    #[cfg(not(feature = "test-switches"))]
    None
}

/// `TABRIPPLE_AUTO=0`이면 자동 동결·보관을 끈다(동결 켠 것과 끈 것의 메모리를 같은 탭으로 비교하려는 용도).
pub fn auto_enabled() -> bool {
    #[cfg(feature = "test-switches")]
    return std::env::var(env::AUTO).map(|v| v != "0").unwrap_or(true);
    #[cfg(not(feature = "test-switches"))]
    true
}

/// 쓸 렌더러 프로세스 상한. 강한 메모리 절약 모드(`strong`, 설정 화면의 체크 상자)일 때만 `DEFAULT_RENDERER_LIMIT`이고, 평소에는 크로미움 기본값(램 기준)을 그대로 둔다(None).
/// 시험 빌드에서 `TABRIPPLE_RENDERER_LIMIT`가 있으면 모드와 상관없이 그 값을 따른다: `0`이면 크로미움 기본값, 숫자가 아니면 `DEFAULT_RENDERER_LIMIT`.
pub fn renderer_limit(strong: bool) -> Option<u32> {
    #[cfg(feature = "test-switches")]
    if let Ok(v) = std::env::var(env::RENDERER_LIMIT) {
        return match v.trim().parse::<u32>() {
            Ok(0) => None,
            Ok(n) => Some(n),
            Err(_) => Some(DEFAULT_RENDERER_LIMIT),
        };
    }
    strong.then_some(DEFAULT_RENDERER_LIMIT)
}

/// 시험 전용: 시험 포트가 열린 실행에서 `TABRIPPLE_TEST_INCOGNITO=1`이면 첫 창이 뜬 뒤 Chrome 자신의 "새 시크릿 창" 명령(`IDC_NEW_INCOGNITO_WINDOW`,
/// 툴바 메뉴의 그 항목)을 실행한다. 사용자가 여는 것과 같은 시크릿 창을 구동기가 CDP로 다루기 위한 것이다(CDP로는 그 명령을 부를 수 없다).
pub fn incognito_on_start() -> bool {
    #[cfg(feature = "test-switches")]
    return test_port().is_some() && env::is_one(env::TEST_INCOGNITO);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// `incognito_on_start`일 때 첫 브라우저가 만들어지면 부른다: 잠시 뒤 UI 스레드에서 명령을 실행한다
/// (`on_after_created` 안에서 바로 실행하면 새 창의 `on_after_created`가 핸들러 잠금을 다시 잡아 멈춘다). 릴리스에서는 아무것도 하지 않는다.
pub fn open_incognito_later(_browser: &cef::Browser) {
    #[cfg(feature = "test-switches")]
    incognito::open_later(_browser);
}

#[cfg(feature = "test-switches")]
mod incognito {
    use cef::*;

    pub fn open_later(browser: &Browser) {
        let mut task = OpenIncognito::new(browser.clone());
        post_delayed_task(ThreadId::UI, Some(&mut task), 1500);
    }

    wrap_task! {
        struct OpenIncognito {
            browser: Browser,
        }

        impl Task {
            fn execute(&self) {
                let Some(host) = self.browser.host() else { return };
                let enabled = host.can_execute_chrome_command(sys::IDC_NEW_INCOGNITO_WINDOW) != 0;
                tabripple_core::trace::log(format!("test: new incognito window command enabled={enabled}"));
                if enabled {
                    host.execute_chrome_command(sys::IDC_NEW_INCOGNITO_WINDOW, WindowOpenDisposition::NEW_WINDOW);
                }
            }
        }
    }
}

/// 시험 전용: 코어 설정 일부를 JSON 객체로 바꾼다(`TABRIPPLE_SETTINGS_JSON`, 예: `{"dwell_revive_ms":0,"budget_mb":0}`).
/// 알 수 없는 키나 잘못된 JSON은 무시하고 로그에 남긴다. 릴리스는 받은 설정을 그대로 돌려준다.
pub fn settings_override(base: tabripple_core::Settings) -> tabripple_core::Settings {
    #[cfg(feature = "test-switches")]
    if let Ok(raw) = std::env::var(env::SETTINGS_JSON) {
        return apply_settings_json(base, &raw);
    }
    base
}

#[cfg(feature = "test-switches")]
fn apply_settings_json(base: tabripple_core::Settings, raw: &str) -> tabripple_core::Settings {
    use env::SETTINGS_JSON;
    let patch: serde_json::Value = match serde_json::from_str(raw) {
        Ok(v @ serde_json::Value::Object(_)) => v,
        _ => {
            tabripple_core::trace::log(format!("{SETTINGS_JSON} ignored: not a JSON object"));
            return base;
        }
    };
    let mut v = serde_json::to_value(&base).unwrap_or_default();
    if let (Some(dst), Some(src)) = (v.as_object_mut(), patch.as_object()) {
        for (k, val) in src {
            // 데이터 폴더는 `TABRIPPLE_DATA_DIR`로만 바꾼다
            if dst.contains_key(k) && k != "data_dir" {
                dst.insert(k.clone(), val.clone());
            }
        }
    }
    match serde_json::from_value::<tabripple_core::Settings>(v) {
        Ok(mut s) => {
            // 금고는 JSON에 실리지 않는다(`serde(skip)`): 되읽은 값은 새 무작위 키라 원래 금고를 돌려 놓는다
            s.vault = base.vault.clone();
            tabripple_core::trace::log(format!("{SETTINGS_JSON} applied: {raw}"));
            s
        }
        Err(e) => {
            tabripple_core::trace::log(format!("{SETTINGS_JSON} ignored: {e}"));
            base
        }
    }
}

/// 시험 전용: 끝내기의 마지막 작업공간 저장이 느린 디스크처럼 이만큼(밀리초) 걸리게 한다(`TABRIPPLE_TEST_QUIT_SAVE_DELAY_MS`, 시험 포트가 있을 때만).
/// 느린 저장 중에 끝내기 감시 스레드가 프로세스를 끝내 버리지 않는지 보려는 용도다. 릴리스는 늘 0.
pub fn quit_save_delay_ms() -> u64 {
    #[cfg(feature = "test-switches")]
    return test_port().and_then(|_| std::env::var(env::QUIT_SAVE_DELAY_MS).ok()).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    #[cfg(not(feature = "test-switches"))]
    0
}

/// 시험 전용: 끝내기가 메시지 루프를 끝내라고 할 때 CEF에 알리지 않는다(`TABRIPPLE_TEST_QUIT_HOLD_LOOP=1`, 시험 포트가 있을 때만).
/// 크로미움이 우리 탭 밖의 무엇(크롬 창, 열린 메뉴 등의 keep-alive)에 붙들려 마지막 탭이 닫혀도 루프를 끝내지 않는 경우를 흉내 낸다. 릴리스는 늘 거짓.
pub fn quit_holds_loop() -> bool {
    #[cfg(feature = "test-switches")]
    return test_port().is_some() && env::is_one(env::QUIT_HOLD_LOOP);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// 메모리 기능 스위치(`memflags`)를 더하는가. 시험 빌드에서 `TABRIPPLE_MEMFLAGS=0`이면 더하지 않는다. 배포용은 늘 더한다.
pub fn memflags_enabled() -> bool {
    #[cfg(feature = "test-switches")]
    return std::env::var(env::MEMFLAGS).map(|v| v.trim() != "0").unwrap_or(true);
    #[cfg(not(feature = "test-switches"))]
    true
}

/// 시험 빌드에서 `TABRIPPLE_LOG_VERBOSE=1`이면 진단 로그에 주소를 그대로 쓴다. 릴리스는 진단 로그 자체가 없다.
pub fn log_verbose() -> bool {
    #[cfg(feature = "test-switches")]
    return env::is_one(env::LOG_VERBOSE);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// 시험 빌드에서 시험 포트가 열린 실행이 쓸 데이터 키(`TABRIPPLE_TEST_VAULT_KEY`, 16진수 64자리). 형식이 틀리면 없는 것으로 본다.
/// 릴리스는 늘 없다(키는 키체인에서만 온다).
pub fn test_vault_key() -> Option<[u8; tabripple_core::vault::KEY_LEN]> {
    #[cfg(feature = "test-switches")]
    return std::env::var(env::TEST_VAULT_KEY).ok().filter(|_| test_port().is_some()).and_then(|v| parse_hex_key(&v));
    #[cfg(not(feature = "test-switches"))]
    None
}

#[cfg(feature = "test-switches")]
fn parse_hex_key(s: &str) -> Option<[u8; tabripple_core::vault::KEY_LEN]> {
    let s = s.trim();
    if s.len() != tabripple_core::vault::KEY_LEN * 2 {
        return None;
    }
    let mut k = [0u8; tabripple_core::vault::KEY_LEN];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(k)
}

/// 시험 포트가 열린 시험 빌드는 실제 키체인을 읽지 않는다(허락 창을 띄울 수 없는 자동 시험이 멈추지 않게, 크로미움도 모의 키체인을 쓴다). 릴리스는 늘 false.
pub fn mock_keychain() -> bool {
    #[cfg(feature = "test-switches")]
    return test_port().is_some();
    #[cfg(not(feature = "test-switches"))]
    false
}

/// 시험 빌드에서 시험 포트가 열린 실행이 키체인 대신 쓸 구글 API 키(`TABRIPPLE_TEST_GOOGLE_API_KEY`). 읽고 나면 환경에서 지운다. 릴리스는 늘 없다.
pub fn test_google_api_key() -> Option<String> {
    #[cfg(feature = "test-switches")]
    {
        let v = std::env::var(env::TEST_GOOGLE_API_KEY).ok();
        // SAFETY: 프로세스 시작 직후 단일 스레드에서 부른다(`apikey::install`).
        unsafe { std::env::remove_var(env::TEST_GOOGLE_API_KEY) };
        return v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    }
    #[cfg(not(feature = "test-switches"))]
    None
}

/// 시험 빌드에서 시험 포트가 열린 실행이 자기 자신에게 주소 열기 Apple 이벤트를 보낼 때 읽는 파일(`TABRIPPLE_TEST_OPEN_FILE`, `selfopen.rs`). 릴리스는 늘 없다.
pub fn open_file() -> Option<PathBuf> {
    #[cfg(feature = "test-switches")]
    return std::env::var_os(env::TEST_OPEN_FILE).filter(|v| !v.is_empty() && test_port().is_some()).map(PathBuf::from);
    #[cfg(not(feature = "test-switches"))]
    None
}

/// `TABRIPPLE_TEST_OPEN_ON_START=1`: 켜지는 즉시 그 파일의 이벤트를 보낸다(켜지는 중에 온 주소). 릴리스는 늘 false.
pub fn open_on_start() -> bool {
    #[cfg(feature = "test-switches")]
    return open_file().is_some() && env::is_one(env::TEST_OPEN_ON_START);
    #[cfg(not(feature = "test-switches"))]
    false
}

/// 시험 빌드에서 `TABRIPPLE_DATA_DIR`로 정한 데이터 폴더. 릴리스는 늘 없다(기본 폴더만 쓴다).
pub fn data_dir_override() -> Option<PathBuf> {
    #[cfg(feature = "test-switches")]
    return std::env::var_os(env::DATA_DIR).filter(|v| !v.is_empty()).map(PathBuf::from);
    #[cfg(not(feature = "test-switches"))]
    None
}

/// Test builds only: `TABRIPPLE_SYNC_SPIKE=<scenario>` with `TABRIPPLE_SYNC_SPIKE_OUT=<file>` runs a window-free sync spike scenario
/// (`sync_spike.rs`) instead of opening a browser. Release builds never have it.
#[cfg(feature = "test-switches")]
pub fn sync_spike() -> Option<(String, PathBuf)> {
    let scenario = std::env::var(env::SYNC_SPIKE).ok().filter(|v| !v.is_empty())?;
    let out = std::env::var_os(env::SYNC_SPIKE_OUT).filter(|v| !v.is_empty())?;
    Some((scenario, PathBuf::from(out)))
}

/// Test builds only: whether a sync spike was asked for at all (even without an output file). The app then refuses any profile folder
/// that is not a named scratch folder (`sync_spike::require_scratch_profile`), whatever else is missing.
#[cfg(feature = "test-switches")]
pub fn sync_spike_requested() -> bool {
    std::env::var(env::SYNC_SPIKE).is_ok_and(|v| !v.is_empty())
}

/// 시험 빌드의 진단 로그 파일(`TABRIPPLE_LOG`). 로그에는 탭 주소가 남으므로 릴리스는 늘 없다.
pub fn log_file() -> Option<PathBuf> {
    #[cfg(feature = "test-switches")]
    return std::env::var_os(env::LOG).filter(|v| !v.is_empty()).map(PathBuf::from);
    #[cfg(not(feature = "test-switches"))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 시험 스위치가 있는 빌드와 없는 빌드 모두에서 돈다. 릴리스 기능 조합(`cargo test`)에서는 변수를 넣어도 아무것도 달라지지 않는다.
    #[test]
    fn switches_only_exist_in_test_builds() {
        let all = [
            ("TABRIPPLE_DATA_DIR", "/tmp/x"),
            ("TABRIPPLE_TEST_PORT", "9333"),
            ("TABRIPPLE_LOG", "/tmp/x.log"),
            ("TABRIPPLE_AUTO", "0"),
            ("TABRIPPLE_HIDDEN", "1"),
            ("TABRIPPLE_VIRTUAL_FOCUS", "1"),
            ("TABRIPPLE_NO_SANDBOX", "1"),
            ("TABRIPPLE_TEST_INCOGNITO", "1"),
            ("TABRIPPLE_RENDERER_LIMIT", "0"),
            ("TABRIPPLE_SETTINGS_JSON", r#"{"budget_mb":1}"#),
            ("TABRIPPLE_LOG_VERBOSE", "1"),
            ("TABRIPPLE_TEST_VAULT_KEY", "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a"),
            ("TABRIPPLE_MEMFLAGS", "0"),
            ("TABRIPPLE_TEST_GOOGLE_API_KEY", "abc-DEF_123"),
            ("TABRIPPLE_TEST_OPEN_FILE", "/tmp/x-open.txt"),
            ("TABRIPPLE_TEST_OPEN_ON_START", "1"),
            ("TABRIPPLE_TEST_DISPLAY", "249"),
        ];
        // SAFETY: 이 파일의 시험만 이 변수들을 만진다(시험들은 같은 잠금 안에서 돈다).
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            for (k, v) in all {
                std::env::set_var(k, v);
            }
        }
        let base = tabripple_core::Settings::default();
        let extra = (settings_override(base.clone()).budget_mb != base.budget_mb, log_verbose(), test_vault_key() == Some([0x0a; 32]), !memflags_enabled());
        let got = (
            data_dir_override().is_some(),
            test_port().is_some(),
            log_file().is_some(),
            !auto_enabled(),
            hidden(),
            no_sandbox(),
            incognito_on_start(),
            renderer_limit(true).is_none(),
            accepts_command_line(),
            virtual_focus(),
        );
        let api_key = (mock_keychain(), test_google_api_key().is_some());
        let open = (open_file().is_some(), open_on_start());
        let display = test_display();
        unsafe {
            for (k, _) in all {
                std::env::remove_var(k);
            }
        }
        let on = ENABLED;
        assert_eq!(api_key, (on, on));
        assert_eq!(open, (on, on));
        assert_eq!(display, on.then_some(249));
        assert_eq!(got, (on, on, on, on, on, on, on, on, on, on));
        assert_eq!(extra, (on, on, on, on));
        // 변수가 없으면 어느 빌드든 평소 값
        assert_eq!((data_dir_override(), test_port(), log_file(), auto_enabled(), hidden(), no_sandbox(), virtual_focus()), (None, None, None, true, false, false, false));
        assert_eq!(test_display(), None);
        // 평소에는 상한이 없고(크로미움 기본), 강한 메모리 절약 모드에서만 6이다
        assert_eq!((renderer_limit(false), renderer_limit(true)), (None, Some(DEFAULT_RENDERER_LIMIT)));
        assert_eq!((settings_override(base.clone()).budget_mb, log_verbose(), test_vault_key(), memflags_enabled()), (base.budget_mb, false, None, true));
    }

    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(feature = "test-switches")]
    #[test]
    fn test_build_switch_values_are_parsed_strictly() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: 이 파일의 시험만 이 변수를 만진다.
        unsafe {
            for v in ["", "0", "true", "yes"] {
                std::env::set_var(env::NO_SANDBOX, v);
                assert!(!no_sandbox(), "{v:?} must not disable the sandbox");
                std::env::set_var(env::HIDDEN, v);
                assert!(!hidden(), "{v:?} must not turn hidden mode on");
            }
            std::env::remove_var(env::NO_SANDBOX);
            std::env::remove_var(env::HIDDEN);
            std::env::set_var(env::RENDERER_LIMIT, "12");
            assert_eq!((renderer_limit(false), renderer_limit(true)), (Some(12), Some(12)));
            std::env::set_var(env::RENDERER_LIMIT, "abc");
            assert_eq!((renderer_limit(false), renderer_limit(true)), (Some(DEFAULT_RENDERER_LIMIT), Some(DEFAULT_RENDERER_LIMIT)));
            std::env::remove_var(env::RENDERER_LIMIT);
            for (v, want) in [("9333", Some(9333)), ("0", None), ("abc", None)] {
                std::env::set_var(env::TEST_PORT, v);
                assert_eq!(test_port(), want);
            }
            std::env::remove_var(env::TEST_PORT);
        }
    }

    #[cfg(feature = "test-switches")]
    #[test]
    fn test_vault_key_must_be_64_hex_digits() {
        let k = parse_hex_key(&"0a".repeat(32)).unwrap();
        assert_eq!(k, [0x0a; 32]);
        assert!(parse_hex_key(&"0a".repeat(31)).is_none());
        assert!(parse_hex_key(&"zz".repeat(32)).is_none());
        assert!(parse_hex_key(&"가".repeat(22)).is_none());
    }

    #[cfg(feature = "test-switches")]
    #[test]
    fn settings_json_changes_only_known_fields() {
        let vault = tabripple_core::vault::Vault::with_key(&[3; tabripple_core::vault::KEY_LEN]);
        let base = tabripple_core::Settings { data_dir: "/d".into(), vault: vault.clone(), ..Default::default() };
        let s = apply_settings_json(base.clone(), r#"{"dwell_revive_ms":0,"budget_mb":120,"data_dir":"/elsewhere","nope":1}"#);
        assert_eq!((s.dwell_revive_ms, s.budget_mb), (0, 120));
        assert_eq!(s.data_dir, std::path::PathBuf::from("/d"));
        // 금고(시험 키)는 그대로다: 바뀌면 구동기가 앱이 쓴 세션을 풀지 못한다
        let sealed = vault.seal("x", b"secret").unwrap();
        assert!(matches!(s.vault.unseal("x", &sealed), tabripple_core::vault::Loaded::Opened(_)));
        // 잘못된 값이면 그대로
        assert_eq!(apply_settings_json(base.clone(), "[1]").budget_mb, base.budget_mb);
        assert_eq!(apply_settings_json(base.clone(), r#"{"budget_mb":"x"}"#).budget_mb, base.budget_mb);
    }
}
