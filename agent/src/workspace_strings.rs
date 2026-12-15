//! AI 작업공간 표시기(브라우저 창 오른쪽 위)의 한국어 문구를 한곳에 모았다. 문구 검수는 이 파일만 보면 된다.
//! 조종권 막대·말풍선 문구(검수표 2026-11-21의 1~28번)는 검수를 마쳤다. 변수는 숫자와 이름뿐이라 받침에 따라 달라지는 조사가 뒤따르지 않게 썼다.

/// 표시기 툴팁·접근성 이름: 작업공간만 있을 때.
pub fn indicator_idle(count: usize) -> String {
    format!("AI 작업공간 {count}개")
}

/// 표시기 툴팁·접근성 이름: 명령이 실행 중일 때.
pub fn indicator_running(count: usize, running: usize) -> String {
    format!("AI 작업공간 {count}개 · 명령 {running}개 실행 중")
}

/// 목록의 작업공간 행 보조 글: 명령이 실행 중일 때.
pub const ROW_RUNNING: &str = "실행 중";
/// 목록의 작업공간 행 보조 글: 실행 중인 명령이 없을 때.
pub const ROW_IDLE: &str = "대기 중";

/// 작업공간을 끝내는 단추.
pub const END_BUTTON: &str = "종료";
/// 단추의 설명(툴팁·접근성).
pub const END_BUTTON_HELP: &str = "이 작업공간의 탭을 모두 닫고 작업공간을 종료해요.";
/// 행이나 미리보기를 누르면 일어나는 일의 설명(툴팁·접근성).
pub const OPEN_HELP: &str = "누르면 이 창에서 작업공간 화면을 크게 볼 수 있어요.";

/// 창을 덮는 작업공간 화면의 상태 글: 명령이 실행 중일 때.
pub const OVERLAY_WORKING: &str = "AI가 작업하고 있어요";
/// 창을 덮는 작업공간 화면의 상태 글: 실행 중인 명령이 없을 때.
pub const OVERLAY_IDLE: &str = "AI가 다음 명령을 기다리고 있어요";
/// 창을 덮는 작업공간 화면을 닫는 단추.
pub const OVERLAY_CLOSE: &str = "닫기";
/// 닫기 단추의 설명(툴팁·접근성).
pub const OVERLAY_CLOSE_HELP: &str = "작업공간 화면을 닫아요. Esc 키로도 닫을 수 있어요.";
/// 창을 덮는 작업공간 화면 아래쪽의 안내(AI가 조작하는 동안, 보기만 할 수 있을 때). 검수표 12.
pub const OVERLAY_VIEW_ONLY: &str = "AI가 조작하는 동안에는 화면을 볼 수만 있어요. 직접 조작하려면 '직접 조작하기'를 눌러 주세요.";

// ---- 조종권 막대(화면 아래 가운데). 번호는 문구 검수표(2026-11-21)의 행 번호다 ----

/// 1. 상태 줄: AI가 조작하는 중.
pub const BAR_AGENT: &str = "AI가 조작하고 있어요";
/// 2. 상태 줄: 사용자가 직접 조작하는 중.
pub const BAR_USER: &str = "직접 조작하고 있어요";
/// 3. 상태 줄: AI가 도움을 요청함(아래 줄에 AI가 쓴 요청 글이 따로 보인다).
pub const BAR_AGENT_ASKED: &str = "AI가 도움을 요청했어요";
/// 4. 상태 줄: 권한 요청 창이 떠서 사용자에게 넘어옴.
pub const BAR_PERMISSION: &str = "권한 요청이 있어 AI가 잠시 멈췄어요. 직접 확인해 주세요.";
/// 5. 상태 줄: 사용자가 AI 작업을 중지한 뒤.
pub const BAR_STOPPED: &str = "AI 작업을 중지했어요";
/// 6. 단추: 직접 조작 시작.
pub const BAR_TAKE_OVER: &str = "직접 조작하기";
/// 7. 6번 단추 툴팁.
pub const BAR_TAKE_OVER_HELP: &str = "AI를 잠시 멈추고 이 페이지를 직접 조작할 수 있어요.";
/// 8. 단추: AI에게 다시 넘김.
pub const BAR_RETURN: &str = "AI에게 돌려주기";
/// 9. 8번 단추 툴팁.
pub const BAR_RETURN_HELP: &str = "AI가 현재 페이지에서 이어서 작업해요.";
/// 10. 단추: AI 작업 중지(빨간 글자).
pub const BAR_STOP: &str = "중지";
/// 11. 10번 단추 툴팁.
pub const BAR_STOP_HELP: &str = "AI 작업을 중지해요. 작업공간과 탭은 그대로 남아요.";

/// 13. 작업공간 목록 행 상태: 사용자의 확인이 필요함.
pub const ROW_NEEDS_YOU: &str = "확인이 필요해요";
/// 14. 작업공간 목록 행 상태: 사용자가 조작 중.
pub const ROW_USER: &str = "직접 조작 중";
/// 15. 작업공간 목록 행 상태: 중지됨.
pub const ROW_STOPPED: &str = "중지됨";

/// 16. 표시기 툴팁: 확인이 필요한 작업공간이 있을 때.
pub fn indicator_needs_you(count: usize) -> String {
    format!("AI 작업공간 {count}개 · 확인이 필요한 작업이 있어요")
}

/// 17~24. AI 커서 옆 말풍선의 기본 글(에이전트가 `label`을 주지 않았을 때).
pub fn activity_label(kind: crate::ui::ActivityKind) -> &'static str {
    use crate::ui::ActivityKind as K;
    match kind {
        K::Press => "누르는 중",
        K::Type => "입력하는 중",
        K::Scroll => "스크롤하는 중",
        K::Key => "키를 누르는 중",
        K::Select => "항목을 고르는 중",
        K::Navigate => "페이지를 여는 중",
        K::Read => "페이지를 읽는 중",
        K::Upload => "파일을 올리는 중",
    }
}

/// 25. 직접 조작 화면을 열지 못했을 때.
pub const TAKE_OVER_FAILED: &str = "직접 조작 화면을 열지 못했어요. 다시 시도해 주세요.";
/// 26. 중지 확인 창 제목.
pub const STOP_CONFIRM_TITLE: &str = "AI 작업을 중지할까요?";
/// 27. 중지 확인 창 본문.
pub const STOP_CONFIRM_BODY: &str = "실행 중인 명령이 멈추고, AI는 이 작업공간에서 더 이상 작업하지 않아요. 작업공간과 탭은 그대로 남아요.";
/// 28. 중지 확인 창 단추.
pub const STOP_CONFIRM_BUTTON: &str = "중지";

/// 미리보기 화면을 받기 전.
pub const PREVIEW_LOADING: &str = "화면을 불러오는 중이에요…";
/// 미리보기로 보여 줄 탭이 없을 때.
pub const PREVIEW_EMPTY: &str = "보여 줄 화면이 없어요.";

/// 작업공간 화면을 열지 못했을 때(그 사이 작업공간이 끝났거나 화면을 받을 수 없다).
pub const SHOW_FAILED: &str = "작업공간 화면을 열지 못했어요. 다시 시도해 주세요.";
/// 작업공간을 끝내는 중 닫히지 않은 탭이 남았을 때.
pub fn end_partial(remaining: usize) -> String {
    format!("탭 {remaining}개를 닫지 못했어요. 작업공간을 확인해 주세요.")
}
/// 작업공간을 끝내지 못했을 때(원인을 알 수 없을 때).
pub const END_FAILED: &str = "작업공간을 종료하지 못했어요. 다시 시도해 주세요.";

/// 행의 탭 수 글: `탭 3개`.
pub fn tab_count(n: usize) -> String {
    format!("탭 {n}개")
}

/// 열린 작업공간 창의 제목 앞에 붙이는 말.
pub const WINDOW_BADGE: &str = "AI 작업공간";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_carry_the_numbers_without_particles() {
        assert_eq!(indicator_idle(3), "AI 작업공간 3개");
        assert_eq!(indicator_running(3, 2), "AI 작업공간 3개 · 명령 2개 실행 중");
        assert_eq!(end_partial(2), "탭 2개를 닫지 못했어요. 작업공간을 확인해 주세요.");
        assert_eq!(tab_count(1), "탭 1개");
        assert_eq!(indicator_needs_you(2), "AI 작업공간 2개 · 확인이 필요한 작업이 있어요");
    }

    #[test]
    fn every_activity_kind_has_its_own_short_label() {
        use crate::ui::ActivityKind as K;
        let kinds = [K::Press, K::Type, K::Scroll, K::Key, K::Select, K::Navigate, K::Read, K::Upload];
        let labels: std::collections::HashSet<&str> = kinds.iter().map(|k| activity_label(*k)).collect();
        assert_eq!(labels.len(), kinds.len(), "two kinds share a label");
        assert!(labels.iter().all(|l| l.ends_with(" 중")), "speech-bubble labels are the short '~하는 중' form");
        assert_eq!(activity_label(K::Type), "입력하는 중");
    }
}
