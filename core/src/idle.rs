//! 앱을 오래 쓰지 않을 때(앱을 떠난 동안의 동결이 끝난 뒤) 크로미움이 쥐고 있는 캐시를 내놓게 한다.
//!
//! 브라우저 수준 CDP로 "메모리 압박" 신호를 한 번 짧게 보낸다(`pressure_pulse`).
//! - 크로미움 156의 `Memory.simulatePressureNotification`은 브라우저 프로세스의 압박 수준을 그 값으로 **바꿔 둔다**
//!   (`MemoryPressureListenerRegistry::SetMemoryPressureLevel`). 그대로 두면 실제 압박이 풀렸다는 신호가 오기 전까지
//!   브라우저가 계속 압박 상태로 지낸다. 그래서 알림 억제(`Memory.setPressureNotificationsSuppressed`)로 감싼다:
//!   억제 중의 모의 신호는 듣는 쪽에 그대로 전해지고, 억제를 풀면 원래 수준(보통 "없음")이 다시 전해진다.
//! - 브라우저는 이 신호를 GPU·네트워크 프로세스에 넘긴다(`BrowserChildProcessHostImpl::OnMemoryPressure`, macOS는 이 둘만).
//!   GPU는 Skia·Dawn 캐시를, 네트워크는 쉬는 소켓·캐시를 비운다. 렌더러에는 넘기지 않는다(macOS). 렌더러는 숨은 지 1~4분 뒤
//!   스스로 비운다(블링크 `MemoryPurgeManager`, 기본 켜짐).
//! - 수준은 `Moderate`를 기본으로 쓴다. `Critical`이면 크롬의 긴급 탭 버리기(`UrgentPageDiscardingPolicy`, 기본 켜짐)가
//!   탭을 하나 버린다. 어떤 탭을 남길지는 우리 컨트롤러가 정하므로 그 정책을 깨우지 않는다.
//!
//! 브라우저 프로세스의 malloc 정리(`malloc_zone_pressure_relief`)는 같은 프로세스에 있는 앱 쪽이 한다(`desktop/app/src/idle.rs`).
use crate::cdp::Cdp;
use crate::error::Result;
use serde_json::json;

/// 모의 압박 수준.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Moderate,
    Critical,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Moderate => "moderate",
            Level::Critical => "critical",
        }
    }
}

/// 압박 신호를 한 번 짧게 보낸다: 억제 → 모의 신호 → 억제 풀기. 모의 신호가 실패해도 억제는 반드시 푼다
/// (억제를 남기면 실제 압박 신호까지 막힌다). 셋 중 처음 난 오류를 돌려준다.
pub async fn pressure_pulse(cdp: &Cdp, level: Level) -> Result<()> {
    cdp.browser("Memory.setPressureNotificationsSuppressed", json!({ "suppressed": true })).await?;
    let simulated = cdp.browser("Memory.simulatePressureNotification", json!({ "level": level.as_str() })).await;
    let released = cdp.browser("Memory.setPressureNotificationsSuppressed", json!({ "suppressed": false })).await;
    crate::trace::log(format!(
        "idle: pressure pulse {} ({})",
        level.as_str(),
        match (&simulated, &released) {
            (Ok(_), Ok(_)) => "ok".to_string(),
            (Err(e), _) | (_, Err(e)) => e.to_string(),
        }
    ));
    simulated?;
    released?;
    Ok(())
}
