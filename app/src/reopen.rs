//! 닫은 탭 다시 열기(⌘⇧T, 크롬의 `IDC_RESTORE_TAB`).
//!
//! 크롬은 닫은 탭과 창을 크로미움의 닫은 항목 목록(`TabRestoreService`)에 두고, 창을 닫으면 그 창을 탭 순서·고정·그룹·활성 탭·위치·뒤로 가기 기록과 함께 한 번에 연다.
//! 이 일은 크로미움이 그대로 한다. 앱이 더하는 것은 목록에 없는 한 가지다: 앱을 다시 켠 직후(시작 설정이 새 탭 페이지·특정 페이지이거나 충돌 뒤라서)
//! 되살리지 않고 남겨 둔 지난 세션(`session-prev.json`)이다. 크롬은 지난 세션을 닫은 창 묶음으로 목록의 맨 아래에 두므로, 이번 실행에서 아무것도 닫지 않았다면
//! ⌘⇧T가 지난 세션의 모든 창을 한 번에 연다. 앱의 세션은 크로미움 목록과 따로 있어서 앱이 이 명령을 가운데서 받아 정한다(`Controller::reopen_plan`).
//!
//! - 메뉴 항목은 앱 델리게이트가 받는다(`menu::REOPEN_TAG`): 크롬은 닫은 항목이 없으면 이 명령을 꺼 두기 때문에, 응답 체인으로 보내면 지난 세션을 열 길이 없다.
//! - 크롬 명령 처리기(`frozen_cmd.rs`)에서도 가로챈다: 단축키가 크롬 쪽 가속기로 먼저 닿는 경우다.
//! - 이미 열려 있는 주소는 겹쳐 열지 않고(`Controller::restore_previous_session`의 일반 복원 기준), 한 번 열면 남겨 둔 파일이 지워져 다음 누름은 이번 실행의 닫은 탭·창으로 간다.
use crate::engine::controller;
use cef::*;
use tabripple_core::session::Reopen;

/// 크롬 명령 번호 `IDC_RESTORE_TAB`.
pub const COMMAND: i32 = crate::menu::idc::RESTORE_TAB as i32;

/// 크로미움이 가장 앞 일반 창에서 이 명령을 실행할 수 있는가(이번 실행에서 닫은 탭·창이 목록에 있다). 일반 창이 없으면 물을 창이 없어 None.
fn chromium_enabled() -> Option<bool> {
    crate::openurl::front_user_browser().and_then(|b| b.host()).map(|h| h.can_execute_chrome_command(COMMAND) != 0)
}

/// 키 창이 시크릿 창인가(그 탭의 요청 문맥이 메모리 프로필이다).
fn key_window_incognito() -> bool {
    crate::devtools::key_window_browser().and_then(|b| crate::profiles::off_the_record(&b)) == Some(true)
}

/// 지금 이 명령이 무엇을 여는가.
pub fn plan() -> Reopen {
    match controller() {
        Some(c) => decide(key_window_incognito(), c.previous_offer(), chromium_enabled(), c.closed_this_run()),
        None => Reopen::Nothing,
    }
}

/// 크롬처럼 시크릿 창에서는 이 명령을 끈다(시크릿 프로필에는 닫은 항목 목록이 없다): 일반 창에 지난 세션이나 닫은 탭을 열지 않는다.
/// 일반 창이 하나도 없으면(⌘⇧W로 마지막 창을 닫았다) 크로미움에 물을 창이 없다. 이번 실행에서 사용자가 크로미움이 목록에 넣는 탭이나 창을 닫았으면
/// (건드리지 않은 새 탭 페이지만 든 창은 넣지 않는다, `session::recorded_on_close`) 목록에 그 항목이 있으므로
/// 크로미움이 연다(창을 만든 뒤 실행한다, `windows::run_command`). 그 항목이 남겨 둔 지난 세션보다 새것이다.
fn decide(key_incognito: bool, offer: bool, chromium: Option<bool>, closed_this_run: bool) -> Reopen {
    if key_incognito {
        return Reopen::Nothing;
    }
    tabripple_core::session::reopen_plan(offer, chromium.unwrap_or(closed_this_run), closed_this_run)
}

/// 메뉴 항목을 켤 것인가.
pub fn enabled() -> bool {
    plan() != Reopen::Nothing
}

/// 메뉴·단축키로 불렸다(UI 스레드).
pub fn run() {
    match plan() {
        Reopen::PreviousSession => {
            tabripple_core::trace::log("reopen: restoring the previous session");
            crate::engine::restore_previous_session();
        }
        // 크로미움이 연다. 창이 하나도 없으면 새 창을 먼저 만들고 그 창에서 실행한다
        Reopen::Chromium => crate::windows::run_command(COMMAND),
        Reopen::Nothing => {}
    }
}

/// 크롬 명령 처리기가 이 명령을 받았다. 지난 세션을 여는 순서면 앱이 열고 true(크롬은 하지 않는다), 아니면 false(크로미움이 그대로 한다).
pub fn intercept() -> bool {
    if plan() != Reopen::PreviousSession {
        return false;
    }
    tabripple_core::trace::log("reopen: restoring the previous session (chrome command)");
    crate::engine::restore_previous_session();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 마지막 창을 닫은 뒤(물을 창이 없다)에도 이번 실행에서 닫은 것이 있으면 크로미움이 그 창을 되돌리고, 남겨 둔 지난 세션보다 앞선다.
    /// 시크릿 창이 키 창이면 크롬처럼 아무것도 열지 않는다(일반 창에 열지 않는다).
    #[test]
    fn reopen_follows_chrome_without_windows_and_in_incognito() {
        assert_eq!(decide(false, false, None, true), Reopen::Chromium, "the last window was closed this run");
        assert_eq!(decide(false, true, None, true), Reopen::Chromium, "the newest closure comes before the previous session");
        assert_eq!(decide(false, true, None, false), Reopen::PreviousSession);
        assert_eq!(decide(false, false, None, false), Reopen::Nothing);
        assert_eq!(decide(false, false, Some(true), true), Reopen::Chromium);
        for offer in [false, true] {
            assert_eq!(decide(true, offer, Some(true), true), Reopen::Nothing, "incognito key window");
        }
    }
}
