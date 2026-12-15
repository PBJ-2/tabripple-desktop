//! 얼릴지 가르는 시간·크기 한도 모음. 제품은 기본값 그대로 쓰고, 시험만 `Controller::tune`으로 줄여 쓴다(분 단위 한도를 몇 초 안에 시험하려고).
use crate::transfers::Limits;

/// 멈춘 미디어를 이만큼 동안은 얼리지 않는다: 30분.
/// 영상·팟캐스트를 멈추고 자리를 비우는 일은 대부분 점심·회의·전화처럼 한 시간 안에 돌아오므로 그 안에 돌아와 이어 보는 경우를 지키고,
/// 그보다 오래 두고 잊은 탭은 메모리를 돌려받는 쪽이 낫다. 위치를 믿을 수 있게 되돌릴 수 있는 미디어(같은 주소의 일반 HTTP 파일)는 이 한도와 상관없이 얼린다.
pub const PAUSED_HOLD_MS: u64 = 30 * 60_000;

/// 바닥(창마다 직전 탭)이었다가 풀린 탭(`budget::Plan::released`)이 위치를 되돌릴 수 없는 멈춘 미디어를 지키는 시간: 사실상 끝이 없다(10년).
/// 바닥은 `recent_hold_ms`로 풀리기 전에는 영영 살아 있었으므로 `PAUSED_HOLD_MS`가 지나 얼려도 되는 것은 바닥이 아닌 탭뿐이다.
pub const FLOOR_PAUSED_HOLD_MS: u64 = 10 * 365 * 24 * 3_600_000;

/// 소리·캡처 상태를 확인하지 못한 채 이만큼 지나면 더는 그것만으로 막지 않는다: 5분.
/// 확인이 실패하는 까닭(힙을 훑는 한도 초과, 일시적인 CDP 오류)은 몇 번 다시 해 보면 대개 풀리고, 5분 넘게 풀리지 않으면 앞으로도 안 풀릴 것이다.
/// 확실히 소리가 나거나 캡처 중인 탭은 이 한도와 상관없이 계속 막는다.
pub const UNCERTAIN_MS: u64 = 5 * 60_000;

/// 크롬이 지금 소리가 나지 않는다고 하는 탭도, 이만큼 안에 소리가 난다고 한 적이 있으면 iframe의 붙지 않은 미디어를 힙에서 찾는다: 10분(`Inner::heap_scan`).
/// 재생 중인 플레이어도 조용한 구간(곡 사이, 낭독의 쉼)에서는 크롬이 소리가 난다고 하지 않는다. 그런 구간이 10분을 넘는 일은 없고, 그보다 오래 소리 없이 "재생 중"인
/// 플레이어는 끊겨도 잃을 소리가 없다. 이 안에 소리를 낸 증거가 없으면 훑지 않는다.
pub const AUDIBLE_QUIET_MS: u64 = 10 * 60_000;

/// 라이브 앱으로 알아 둔 사이트의 탭을, 아직 그 탭 자신이 라이브 신호를 보이지 않았어도 이만큼은 라이브로 본다: 3분.
/// 앱을 다시 켠 직후처럼 방금 연 탭이 신호를 보이기 전에 얼지 않게 하는 말미다. 이 시간 안에 신호가 없으면 그 탭은 일반 탭이다.
pub const LIVE_PROBATION_MS: u64 = 3 * 60_000;

/// 알림 허용과 웹 푸시 구독을 확인하는 데 주는 시간: 10초. 안에서 하는 두 번의 물음(허용 읽기·구독 조회)이 각각 3초씩 걸려도 끝나야 하므로 그 합(6초)보다 길다.
/// 시간 안에 끝나지 않으면 라이브 앱이 아니라고 단정하지 않고 그 탭을 이번에는 얼리지 않는다(`Inner::freeze_planned`).
pub const NOTIFY_DEADLINE_MS: u64 = 10_000;

/// 알림을 허용했고 웹 푸시 구독이 없는 사이트의 탭은 숨겨진 채 이만큼 안에 일한 흔적(새 소식을 묻거나 받은 요청, 롱 폴링, WebSocket·EventSource 메시지,
/// 숨겨진 채 바뀐 제목)이 있을 때만 라이브 앱으로 둔다: 10분. 숨긴 뒤(또는 문서를 불러온 뒤) 이만큼은 지켜보는 동안이라 흔적이 없어도 살려 둔다
/// (몇 분마다 묻는 웹메일을 첫 물음 전에 얼리지 않게). 알림만 허용해 두고 아무 일도 하지 않는 탭(제미나이 같은 사이트)은 그 뒤 동결된다.
pub const NOTIFY_ACTIVITY_MS: u64 = 10 * 60_000;

/// 동결 하나에 주는 시간: 60초. 동결 자리를 얻은 뒤부터 센다(다른 탭의 동결을 기다린 시간은 세지 않는다). 넘기면 그만두고 다음에 다시 해 본다.
pub const FREEZE_DEADLINE_MS: u64 = 60_000;

/// `window.open`으로 열린 팝업과 그 탭을 연 탭은, 팝업이 이만큼 안 쓰이게 되기 전까지는 얼리지 않는다: 30분.
/// 로그인·결제 팝업은 길어야 몇 분이다. 팝업이 보이는 동안(사용자가 거기서 로그인하는 중)은 이 한도와 상관없이 지킨다.
/// 사용자가 열어 두고 잊은 팝업이 연 탭까지 영영 붙들지 않게 하는 한도다.
pub const OPENER_HOLD_MS: u64 = 30 * 60_000;

/// 보관 항목을 다시 열려고 뺀 뒤 새 탭이 그 복사본을 쥘 때까지 복사본을 붙들어 두는 시간: 60초. 새 탭이 못 열렸을 때 영영 붙들지 않게 하는 한도다.
pub const HANDOFF_MS: u64 = 60_000;

/// 세션을 붙이지 못한 탭을 다시 붙여 보기까지의 첫 쉬는 시간: 2초. 실패할 때마다 두 배로(1분까지) 늘고, `ATTACH_TRIES`번 해 보고 그만둔다.
pub const ATTACH_RETRY_MS: u64 = 2_000;

#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// 최근 복사본을 남겨 두는 나이 한도(제품은 `store::RECENT_AGE_MS`, 7일). 시험이 줄여 쓴다.
    pub recent_age_ms: u64,
    pub handoff_ms: u64,
    pub opener_hold_ms: u64,
    pub transfer: Limits,
    pub paused_hold_ms: u64,
    pub uncertain_ms: u64,
    pub live_probation_ms: u64,
    pub freeze_deadline_ms: u64,
    pub attach_retry_ms: u64,
    /// 알림 허용·웹 푸시 구독 확인(`focus::notifications_granted`) 전체에 주는 시간(`NOTIFY_DEADLINE_MS`).
    pub notify_deadline_ms: u64,
    /// 알림을 허용한 탭을 숨겨진 채 일한 흔적으로 라이브 앱에 두는 시간(`NOTIFY_ACTIVITY_MS`).
    pub notify_activity_ms: u64,
    /// 시험용: 알림 허용 확인이 페이지에 묻기 전에 이만큼(ms) 머문다(느린 페이지를 재현한다). 제품은 0이다.
    pub notify_delay_ms: u64,
    /// 시험용: 웹 푸시 구독 확인이 페이지에 묻기 전에 이만큼(ms) 머문다(느린 구독 조회를 재현한다). 제품은 0이다.
    pub push_delay_ms: u64,
    /// 시험용: 알림 허용 읽기가 제한 시간(3초)을 재는 안에서 이만큼(ms) 더 머문다(읽기가 제한 시간을 넘기는 페이지를 재현한다). 제품은 0이다.
    pub notify_read_delay_ms: u64,
    /// 시험용: 실시간 연결 확인(`focus::realtime_open`)이 시작하기 전에 이만큼(ms) 머문다(주기의 제한 시간 안에 끝나지 않는 느린 확인을 재현한다). 제품은 0이다.
    pub realtime_probe_delay_ms: u64,
}

impl Default for Tuning {
    fn default() -> Tuning {
        Tuning {
            recent_age_ms: crate::store::RECENT_AGE_MS,
            handoff_ms: HANDOFF_MS,
            opener_hold_ms: OPENER_HOLD_MS,
            transfer: Limits::default(), paused_hold_ms: PAUSED_HOLD_MS, uncertain_ms: UNCERTAIN_MS, live_probation_ms: LIVE_PROBATION_MS,
            freeze_deadline_ms: FREEZE_DEADLINE_MS,
            attach_retry_ms: ATTACH_RETRY_MS,
            notify_deadline_ms: NOTIFY_DEADLINE_MS,
            notify_activity_ms: NOTIFY_ACTIVITY_MS,
            notify_delay_ms: 0,
            push_delay_ms: 0,
            notify_read_delay_ms: 0,
            realtime_probe_delay_ms: 0,
        }
    }
}
