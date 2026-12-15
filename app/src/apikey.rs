//! 구글 API 키(세이프 브라우징 전용으로 제한한 키): CEF 배포본에는 키가 없어(`dummytoken`) 위협 목록을 받지 못한다.
//! Local builds only: distribution must not depend on a developer's login keychain or a test variable.
//! 키는 개발자가 로그인 키체인에 넣어 둔 항목(`tabripple_core::keychain::read_google_api_key`)에서 읽어, CEF를 켜기 전에 이 프로세스의
//! 환경 변수 `GOOGLE_API_KEY`로 둔다. 크로미움의 `google_api_keys`가 그 변수를 읽는다.
//! 크로미움은 자식 프로세스에 환경을 그대로 물려주므로 키가 렌더러(웹 페이지를 그리는 프로세스)까지 갈 수 있다. 그래서 두 곳에서 지운다(값이 든 메모리를 0으로 덮고 변수를 뺀다: `envscrub.rs`):
//! 브라우저는 `initialize`가 끝난 직후(`main.rs`), 헬퍼는 시작하자마자(`bin/helper.rs`). 실험으로 확인했다(CEF 156): 키는 CEF를 켜는 동안 한 번 읽혀 크로미움 메모리에 남으므로
//! 환경 변수를 지워도 위협 목록 갱신과 phishing 경고 화면이 그대로 동작한다. 남는 위험: 브라우저 프로세스의 크로미움 메모리와 이 프로세스의 초기 힙·스택에 키 문자열이 남을 수 있고,
//! 지우기 전의 짧은 순간(`ps -E`로 읽을 수 있는 시작 직후)에는 헬퍼 환경에 들어 있었다. 크로미움이 키를 늦게 읽는 판으로 바뀌면 세이프 브라우징이 조용히 꺼지므로 GUI 시험(`safebrowsing`)이 이를 잡는다.
//!
//! 키 값은 로그·표준 출력·디스크·Info.plist·저장소 어디에도 쓰지 않는다. 항목이 없거나 읽지 못하면 이름표(`PLACEHOLDER`)를 둔다(세이프 브라우징은 꺼진 채, 번역은 켜진 채).
//! 시험 포트가 있는 시험 번들은 키체인을 읽지 않고(자동 시험은 키체인 허락 창을 띄울 수 없다) `TABRIPPLE_TEST_GOOGLE_API_KEY`만 본다(`testenv.rs`).

use std::sync::atomic::{AtomicBool, Ordering};

static PRESENT: AtomicBool = AtomicBool::new(false);

/// 이 실행에 구글 API 키가 있는가(세이프 브라우징 기본 설정이 따른다: `privacy::apply_profile_prefs`).
pub fn present() -> bool {
    PRESENT.load(Ordering::Relaxed)
}

/// 진짜 키가 없을 때 `GOOGLE_API_KEY`에 두는 이름표(비밀이 아니다). 크로미움은 키가 `dummytoken`(CEF 배포본의 기본값)이면 번역 기능을 통째로 끈다
/// (`TranslateManager::InitiateTranslation`의 키 확인: 번역 말풍선·주소창 번역 아이콘·메뉴가 모두 나오지 않는다). 실제로 번역하는 요청(`translate-pa.googleapis.com/v1/translateHtml`)은
/// 크로미움의 키가 아니라 번역 스크립트(`element.js`→`el_main`)가 구글이 웹사이트용으로 공개한 키를 헤더에 달아 보내므로(실측: 이 값으로도, 세이프 브라우징 전용 진짜 키로도 HTTP 200),
/// 값은 `dummytoken`만 아니면 된다. 안전한 연결 확인은 `present()`(진짜 키가 있는가)로 따로 정하므로 이 이름표는 위협 목록 조회에 쓰이지 않는다.
pub const PLACEHOLDER: &str = "tabripple-no-api-key";

/// Compile-time only. An end user's environment must never select or disable this policy.
pub const DISTRIBUTION: bool = option_env!("TR_DISTRIBUTION").is_some();

/// Compile-time only (`build.sh --public-alpha`). The public alpha ships without Safe Browsing: it never reads the user's keychain for a Google API key,
/// so `safebrowsing.enabled`/`enhanced` stay off while translation keeps working with `PLACEHOLDER`.
pub const PUBLIC_ALPHA: bool = option_env!("TR_PUBLIC_ALPHA").is_some();

/// Whether `install` may look for a Google API key in the keychain. A public alpha build never does.
const fn should_lookup_key(public_alpha: bool) -> bool {
    !public_alpha
}

/// Called before CEF starts and also from CEF callbacks (do not unwind across FFI).
pub fn distribution_error(reason: &'static str) -> ! {
    eprintln!("Safe Browsing initialization failed: {reason}");
    std::process::exit(78);
}

fn usable(value: &str) -> bool {
    !matches!(value, "" | PLACEHOLDER | "dummytoken") && !value.contains(char::is_whitespace) && !value.contains('\0')
}

/// Returns key presence, not service readiness. Local translation can still use PLACEHOLDER.
pub fn install() -> bool {
    if DISTRIBUTION {
        // No approved end-user provisioning implementation yet. Keep distribution.py in sync.
        // Never fall through to lookup(), including when invoked outside build.sh.
        distribution_error("no distribution provider configured");
    }
    let key = if should_lookup_key(PUBLIC_ALPHA) { lookup().filter(|key| usable(key.as_str())) } else { None };
    let found = key.is_some();
    // SAFETY: 프로세스 시작 직후 단일 스레드에서 부른다(CEF·컨트롤러·타이머 스레드는 아직 없다).
    unsafe { std::env::set_var("GOOGLE_API_KEY", key.as_ref().map_or(PLACEHOLDER, zeroize_str::Secret::as_str)) };
    PRESENT.store(found, Ordering::Relaxed);
    found
}

#[cfg(target_os = "macos")]
fn lookup() -> Option<zeroize_str::Secret> {
    if crate::testenv::mock_keychain() {
        return crate::testenv::test_google_api_key().map(zeroize_str::Secret::from);
    }
    tabripple_core::keychain::read_google_api_key().map(|k| zeroize_str::Secret::from(k.to_string()))
}

#[cfg(not(target_os = "macos"))]
fn lookup() -> Option<zeroize_str::Secret> {
    None
}

/// 키 문자열을 쓰고 나면 메모리를 지우는 작은 껍데기(`zeroize` 크레이트를 앱에 더하지 않으려고 직접 쓴다).
mod zeroize_str {
    pub struct Secret(String);

    impl From<String> for Secret {
        fn from(s: String) -> Secret {
            Secret(s)
        }
    }

    impl Secret {
        pub fn as_str(&self) -> &str {
            &self.0
        }
    }

    impl Drop for Secret {
        fn drop(&mut self) {
            // SAFETY: 0 바이트는 유효한 UTF-8이다.
            for b in unsafe { self.0.as_bytes_mut() } {
                // SAFETY: 컴파일러가 지우기를 없애지 못하게 volatile로 쓴다.
                unsafe { std::ptr::write_volatile(b, 0) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_is_not_printable() {
        // 키 껍데기는 Debug·Display를 구현하지 않아 로그 매크로에 실수로 넘길 수 없다(컴파일 시점 보장). 길이만 다룬다.
        let s = zeroize_str::Secret::from("abc".to_string());
        assert!(usable(s.as_str()) && s.as_str() == "abc");
        for invalid in ["", " ", "abc\n", "abc\0", PLACEHOLDER, "dummytoken"] {
            assert!(!usable(invalid));
        }
    }

    #[test]
    fn placeholder_is_not_the_chromium_dummy_so_translation_stays_on() {
        // 크로미움은 키가 `dummytoken`일 때만 "키가 없다"고 보고 번역을 끈다. 이름표는 진짜 키처럼 보이지 않아도 되지만 그 값이어서는 안 된다
        assert_ne!(PLACEHOLDER, "dummytoken");
        assert!(!PLACEHOLDER.is_empty() && !PLACEHOLDER.starts_with("AIza"));
    }

    #[test]
    fn public_alpha_never_looks_up_the_keychain() {
        assert!(!should_lookup_key(true));
        assert!(should_lookup_key(false));
    }

    #[test]
    fn no_key_means_nothing_is_set() {
        // 시험 번들이 아닌 단위 시험에서는 실제 키체인을 읽지 않도록 `install`을 부르지 않는다. 아직 설치 전이면 키가 없는 것으로 본다.
        assert!(!present());
    }
}
