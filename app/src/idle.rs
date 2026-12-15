//! 앱을 오래 떠나 있을 때 메모리를 더 내놓는 일. 탭 동결(코어의 "앱을 떠난 동안의 동결")이 끝난 뒤에 한 번, 계속 떠나 있으면 가끔 다시 한다.
//! **강한 메모리 절약 모드(설정 화면, 기본 꺼짐)에서만 한다.** 평소에는 가짜 메모리 압박 신호를 보내지 않는다: 진짜 압박이면 크로미움이 운영체제 신호로 스스로 비운다.
//!
//! 하는 일(`shed_now`):
//! 1. 크로미움에 짧은 메모리 압박 신호(`tabripple_core::idle::pressure_pulse`, moderate): 브라우저·GPU·네트워크 프로세스가 캐시를 비운다.
//! 2. 이 프로세스(= 크로미움 브라우저 프로세스)의 malloc 영역에 쓰지 않는 페이지를 돌려주라고 한다(`malloc_zone_pressure_relief`).
//!    크로미움의 PartitionAlloc 영역은 이 요청을 받지 않으므로(그쪽은 `MemoryReclaimer`가 몇 초마다 스스로 한다)
//!    시스템 영역에 남은 몫만 줄어든다. 돌려준 바이트 수를 로그에 남겨 실제 효과를 잴 수 있다.
//!
//! 언제(`app_activity_changed`, `engine::app_active`가 부른다): 앱이 맨 앞에서 물러난 뒤 앱을 떠난 동안의 동결 시간(`Settings::deep_freeze_ms`, 기본 5분)
//! + `SHED_MARGIN_MS` 동안 돌아오지 않으면 한 번, 그 뒤 떠나 있는 동안 `SHED_REPEAT_MS`마다. 그 동결을 껐으면(0) `SHED_AFTER_MS`를 기다린다.
//! 앱이 맨 앞으로 오면 기다리던 정리를 버린다.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tabripple_core::idle::{Level, pressure_pulse};

/// 앱을 떠난 동안의 동결(5분) + 동결 화면을 찍고 옛 렌더러가 끝날 여유.
pub const SHED_MARGIN_MS: u64 = 60_000;
pub const SHED_AFTER_MS: u64 = 300_000 + SHED_MARGIN_MS;
/// 계속 떠나 있을 때 다시 하는 간격. 그사이 뒤에서 도는 페이지(라이브 앱)가 쌓은 캐시를 다시 비운다.
pub const SHED_REPEAT_MS: u64 = 30 * 60_000;

/// 앱 활성 상태가 바뀔 때마다 늘린다. 기다리던 정리는 자기 세대가 아니면 그만둔다.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// 정리가 겹치지 않게 한다.
static SHEDDING: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    /// `<malloc/malloc.h>`: zone이 NULL이면 모든 영역. goal 0이면 할 수 있는 만큼. 돌려준 바이트 수.
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
}

/// 이 프로세스의 malloc 영역에서 쓰지 않는 페이지를 운영체제에 돌려준다. 돌려준 바이트 수.
pub fn trim_browser_heap() -> usize {
    // SAFETY: libSystem 함수. 어느 스레드에서 불러도 되고 포인터를 넘기지 않는다(NULL = 모든 영역).
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) }
}

/// 지금 한 번 정리한다(컨트롤러가 없으면 malloc 정리만). 이미 정리 중이면 건너뛴다.
pub async fn shed_now() {
    if SHEDDING.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(controller) = crate::engine::controller() {
        if let Err(e) = pressure_pulse(controller.cdp(), Level::Moderate).await {
            tabripple_core::trace::log(format!("idle: pressure pulse failed: {e}"));
        }
    }
    let freed = trim_browser_heap();
    tabripple_core::trace::log(format!("idle: malloc pressure relief freed {} KB", freed / 1024));
    SHEDDING.store(false, Ordering::SeqCst);
}

/// 강한 메모리 절약 모드(설정 화면, 기본 꺼짐)가 켜져 있는가. 컨트롤러의 지금 설정을 읽으므로 저장하는 즉시 바뀐다(스위치와 달리 다시 시작하지 않아도 된다).
/// 컨트롤러가 아직 없으면 꺼진 것으로 본다. 평소에는 이 정리를 하지 않는다: 진짜 메모리 부족은 크로미움이 운영체제 신호를 받아 스스로 캐시를 비운다.
fn strong_memory_saving() -> bool {
    crate::engine::controller().is_some_and(|c| c.settings().strong_memory_saving)
}

/// 앱이 맨 앞에 왔다(`true`)/물러났다(`false`). 강한 메모리 절약 모드가 아니면 아무것도 예약하지 않는다.
pub fn app_activity_changed(active: bool) {
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    if active || !strong_memory_saving() {
        return;
    }
    let deep_freeze_ms = crate::engine::controller().map(|c| c.settings().deep_freeze_ms);
    let after = shed_after(deep_freeze_ms);
    crate::engine::spawn(async move {
        // 기다리는 동안 모드를 껐으면 건너뛴다
        run_while_away(generation, after, SHED_REPEAT_MS, || async {
            if strong_memory_saving() {
                shed_now().await;
            }
        })
        .await;
    });
}

/// 첫 정리까지 기다릴 시간: 앱을 떠난 동안의 동결이 끝난 뒤(그 시간 + 여유). 그 동결이 꺼졌거나 컨트롤러가 아직 없으면 `SHED_AFTER_MS`.
fn shed_after(deep_freeze_ms: Option<u64>) -> u64 {
    deep_freeze_ms.filter(|ms| *ms > 0).map_or(SHED_AFTER_MS, |ms| ms + SHED_MARGIN_MS)
}

/// `after_ms` 뒤에 한 번, 그 뒤 `repeat_ms`마다 `shed`를 부른다. 세대가 바뀌면(앱이 돌아오거나 다시 물러남) 그만둔다.
async fn run_while_away<F, Fut>(generation: u64, after_ms: u64, repeat_ms: u64, mut shed: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut wait = after_ms;
    loop {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        shed().await;
        wait = repeat_ms;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap()
    }

    #[test]
    fn sheds_after_the_wait_then_repeats_until_the_app_returns() {
        runtime().block_on(async {
            let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
            let count = Arc::new(AtomicUsize::new(0));
            let c = count.clone();
            let task = tokio::spawn(run_while_away(generation, 1_000, 500, move || {
                let c = c.clone();
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            }));
            tokio::time::sleep(Duration::from_millis(999)).await;
            assert_eq!(count.load(Ordering::SeqCst), 0, "not before the wait");
            tokio::time::sleep(Duration::from_millis(2)).await;
            assert_eq!(count.load(Ordering::SeqCst), 1);
            tokio::time::sleep(Duration::from_millis(1_000)).await;
            assert_eq!(count.load(Ordering::SeqCst), 3, "repeats while away");
            // 앱이 돌아왔다
            GENERATION.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5_000)).await;
            assert_eq!(count.load(Ordering::SeqCst), 3, "stops once the app is back");
            assert!(task.is_finished());
        });
    }

    #[test]
    fn the_first_shed_waits_for_the_away_freeze() {
        assert_eq!(shed_after(Some(120_000)), 120_000 + SHED_MARGIN_MS);
        assert_eq!(shed_after(Some(0)), SHED_AFTER_MS);
        assert_eq!(shed_after(None), SHED_AFTER_MS);
        assert_eq!(SHED_AFTER_MS, tabripple_core::Settings::default().deep_freeze_ms + SHED_MARGIN_MS);
    }

    #[test]
    fn trimming_the_heap_is_safe_to_call() {
        // 효과(돌려준 바이트)는 그때그때 다르다. 부를 수 있고 멈추지 않는지만 본다.
        let _ = trim_browser_heap();
        let _ = trim_browser_heap();
    }
}
