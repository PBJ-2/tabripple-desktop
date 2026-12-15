//! `tabripple://` 스킴 등록. 브라우저·헬퍼(렌더러 등) 프로세스가 모두 같은 등록을 해야 해서
//! 두 실행 파일이 이 파일을 함께 쓴다.

use cef::*;

pub const SCHEME: &str = "tabripple";

/// 등록 선택지: 표준(호스트 `frozen`·`archive`와 경로를 가지며 양식 GET을 받는다) + 보안(https처럼 다룬다: 혼합 콘텐츠 없음).
///
/// 일부러 켜지 않는 것:
/// - `CORS_ENABLED`·`FETCH_ENABLED`: 우리 화면에는 스크립트가 없어 fetch·XHR을 쓰지 않는다. 끄면 웹 페이지·서비스 워커의 fetch·XHR이
///   렌더러에서부터 이 스킴으로 나가지 못한다.
/// - `CSP_BYPASSING`: 응답의 CSP(`default-src 'none'` …)가 그대로 적용돼야 한다.
/// - `LOCAL`·`DISPLAY_ISOLATED`: 웹 페이지가 링크·프레임으로 이 스킴을 쓰지 못하게 하는 렌더러 쪽 검사인데, 동결은 컨트롤러가 그 웹 페이지
///   안에서 `location.replace(tabripple://frozen/…)`를 불러 기록 항목을 바꾸는 방식이라(CDP에는 항목을 바꾸는 이동 명령이 없다)
///   렌더러가 그 이동을 막아 동결이 깨진다. 같은 막기를 브라우저 프로세스에서(렌더러가 뚫려도 우회되지 않게) `guard.rs`가 하고,
///   컨트롤러의 이동만 기다리는 이동 표로 통과시킨다.
pub fn options() -> i32 {
    (SchemeOptions::STANDARD.get_raw() | SchemeOptions::SECURE.get_raw()) as i32
}

pub fn register(registrar: Option<&mut SchemeRegistrar>) {
    let Some(registrar) = registrar else { return };
    registrar.add_custom_scheme(Some(&CefString::from(SCHEME)), options());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scheme_is_standard_and_secure_but_not_fetchable_or_csp_exempt() {
        let o = options() as u32;
        assert_ne!(o & SchemeOptions::STANDARD.get_raw(), 0);
        assert_ne!(o & SchemeOptions::SECURE.get_raw(), 0);
        for off in [SchemeOptions::CORS_ENABLED, SchemeOptions::FETCH_ENABLED, SchemeOptions::CSP_BYPASSING] {
            assert_eq!(o & off.get_raw(), 0);
        }
    }
}
