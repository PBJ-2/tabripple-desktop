//! 탭마다 CDP 화면 찍기(`Page.captureScreenshot`)를 한 번에 하나만 보내게 하는 자물쇠.
//!
//! 이유: 화면 찍기는 같은 탭의 보기 상태를 건드린다. 뷰포트 밖까지 찍는 타일(`captureBeyondViewport` + `clip`)은 찍는 동안 보기 크기를 바꿨다가 되돌리는데,
//! 같은 탭에 다른 찍기(앱을 떠난 동안의 화면 비교 `focus::still_tick`, 마지막 화면, 되살림 덮개)가 겹치면 그 되돌림이 어긋나 보기가 끝내 제대로 돌아오지 못한다.
//! 앱을 오래 떠나 보이는 탭을 동결하는 `deep` 경로에서 이렇게 겹쳤고(화면 비교는 주기마다 돌아 동결이 타일을 찍는 중에도 같은 탭을 찍는다),
//! 그 탭은 동결 화면으로도, 되살린 뒤에도, 탭을 바꿨다 돌아와도 하얗게 남았다(페이지는 보이고 글자도 읽히는데 화면만 하얗다).
//! 화면 비교는 자물쇠가 잡혀 있으면 이번 주기를 건너뛴다(`try_lock`), 나머지는 차례를 기다린다(`lock`).
//!
//! 차례는 보낸 명령이 **실제로 끝날 때까지** 쥔다(`screenshot_holding`): 부른 쪽이 한도에 걸려 기다리기를 그만둬도 크로미움은 이미 받은 찍기를 계속하므로,
//! 그때 차례를 놓으면 다음 찍기가 그 위에 겹친다. 그래서 명령은 차례를 쥔 따로 도는 작업이 보내고 기다리며, 부른 쪽은 한도에 걸리면 그 작업을 두고 떠난다.
//! 그렇게 버려진 명령이 차례를 쥔 탭은 `stuck`으로 알 수 있다: 기다려도 그 명령이 끝날 때(CDP 호출 자체의 한도)까지 차례가 오지 않으므로,
//! 덤으로 찍는 쪽(되살림 덮개)은 기다리지 않고 건너뛴다.
use crate::cdp::Cdp;
use crate::error::{Error, Result, other};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// 차례(`turn`)를 쥔 채 이 탭 세션에 `Page.captureScreenshot`를 보낸다. `limit` 안에 답이 없으면 `Error::Timeout`으로 돌아오지만, 차례는 명령이 끝날 때까지
/// (답이 오거나, CDP 호출 자체의 한도에 걸리거나, 연결이 끊길 때까지) 따로 도는 작업이 쥐고 있다가 놓는다. 부른 쪽의 미래가 중간에 버려져도 같다.
/// 한도에 걸려 떠날 때는 그 차례를 버려진 명령의 것으로 적는다(`CaptureLocks::stuck`).
pub(crate) async fn screenshot_holding(cdp: &Cdp, turn: CaptureGuard, session: &str, params: Value, limit: Duration) -> Result<Value> {
    let (cdp, session) = (cdp.clone(), session.to_string());
    let abandon = turn.abandoner();
    let mut task = tokio::spawn(async move {
        let r = cdp.page(&session, "Page.captureScreenshot", params).await;
        drop(turn);
        r
    });
    match tokio::time::timeout(limit, &mut task).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err(other("screenshot task ended without a result")),
        // 작업은 그대로 둔다(버린 `JoinHandle`은 작업을 멈추지 않는다): 명령이 끝나면 차례를 놓는다
        Err(_) => {
            abandon.mark();
            Err(Error::Timeout("Page.captureScreenshot".into()))
        }
    }
}

/// 한 탭의 찍기 차례. `holder`는 지금 차례를 쥔 표의 번호(쥔 표가 없으면 0), `abandoned`는 부른 쪽이 떠난 명령의 표 번호다.
#[derive(Default)]
struct Slot {
    turn: Arc<AsyncMutex<()>>,
    holder: AtomicU64,
    abandoned: AtomicU64,
}

#[derive(Default)]
pub struct CaptureLocks {
    map: Mutex<HashMap<String, Arc<Slot>>>,
    next: AtomicU64,
}

/// 찍는 동안 들고 있는 표. 사라지면 놓는다.
pub struct CaptureGuard {
    _turn: OwnedMutexGuard<()>,
    slot: Arc<Slot>,
    n: u64,
}

impl CaptureGuard {
    fn abandoner(&self) -> Abandon {
        Abandon { slot: self.slot.clone(), n: self.n }
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        // 차례를 놓기 전에(`_turn`은 이 뒤에 놓인다) 쥔 표가 없다고 적는다: 놓인 차례가 버려진 명령의 것으로 보이지 않게
        let _ = self.slot.holder.compare_exchange(self.n, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// 부른 쪽이 한도에 걸려 떠난 명령의 표를 적는다(표가 이미 놓였으면 아무 탭도 막히지 않았으므로 `stuck`이 보지 않는다).
struct Abandon {
    slot: Arc<Slot>,
    n: u64,
}

impl Abandon {
    fn mark(&self) {
        self.slot.abandoned.store(self.n, Ordering::SeqCst);
    }
}

impl CaptureLocks {
    fn entry(&self, id: &str) -> Arc<Slot> {
        self.map.lock().unwrap().entry(id.to_string()).or_default().clone()
    }

    fn guard(&self, slot: Arc<Slot>, turn: OwnedMutexGuard<()>) -> CaptureGuard {
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        slot.holder.store(n, Ordering::SeqCst);
        CaptureGuard { _turn: turn, slot, n }
    }

    /// 이 탭을 찍을 차례를 기다린다.
    pub async fn lock(&self, id: &str) -> CaptureGuard {
        let slot = self.entry(id);
        let turn = slot.turn.clone().lock_owned().await;
        self.guard(slot, turn)
    }

    /// 이 탭의 차례 자물쇠 자체: 따로 도는 작업이 지금 보낸 찍기 명령이 끝나기를 기다릴 때 쓴다(`freeze::quiet`의 놓기).
    pub(crate) fn turn(&self, id: &str) -> Arc<AsyncMutex<()>> {
        self.entry(id).turn.clone()
    }

    /// 다른 찍기가 하는 중이면 `None`.
    pub fn try_lock(&self, id: &str) -> Option<CaptureGuard> {
        let slot = self.entry(id);
        let turn = slot.turn.clone().try_lock_owned().ok()?;
        Some(self.guard(slot, turn))
    }

    /// 이 탭의 차례를 부른 쪽이 이미 떠난(한도에 걸린) 명령이 쥐고 있는가: 그 명령이 끝날 때까지(CDP 호출 자체의 한도) 차례가 오지 않는다.
    pub fn stuck(&self, id: &str) -> bool {
        let slot = self.entry(id);
        let a = slot.abandoned.load(Ordering::SeqCst);
        a != 0 && slot.holder.load(Ordering::SeqCst) == a && slot.turn.try_lock().is_err()
    }

    /// 닫힌 탭의 자물쇠를 버린다(들고 있는 표는 그대로 유효하다).
    pub fn forget(&self, id: &str) {
        self.map.lock().unwrap().remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_tab_is_captured_by_one_caller_at_a_time_and_other_tabs_are_independent() {
        let locks = CaptureLocks::default();
        let a = locks.try_lock("a").expect("free");
        assert!(locks.try_lock("a").is_none(), "second capture of the same tab must wait");
        assert!(locks.try_lock("b").is_some(), "another tab is not blocked");
        drop(a);
        assert!(locks.try_lock("a").is_some(), "released when the guard is dropped");
    }

    #[test]
    fn waiting_callers_go_one_after_another_and_forgetting_a_tab_keeps_held_guards_valid() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let locks = Arc::new(CaptureLocks::default());
            let order = Arc::new(Mutex::new(Vec::new()));
            let first = locks.lock("t").await;
            let mut tasks = Vec::new();
            for n in 0..3 {
                let (locks, order) = (locks.clone(), order.clone());
                tasks.push(tokio::spawn(async move {
                    let _g = locks.lock("t").await;
                    order.lock().unwrap().push(format!("start {n}"));
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    order.lock().unwrap().push(format!("end {n}"));
                }));
                tokio::task::yield_now().await;
            }
            // 탭이 닫혀 자물쇠 표에서 빠져도 들고 있는 표는 유효하고, 기다리던 쪽은 그대로 차례를 지킨다
            locks.forget("t");
            assert!(order.lock().unwrap().is_empty());
            drop(first);
            for t in tasks {
                t.await.unwrap();
            }
            let got = order.lock().unwrap().clone();
            // 시작과 끝이 겹치지 않는다(start n 바로 뒤에 end n)
            for pair in got.chunks(2) {
                assert_eq!(pair[0].replace("start", "end"), pair[1], "{got:?}");
            }
            assert_eq!(got.len(), 6);
        });
    }

    /// 부른 쪽이 떠난 명령이 쥔 차례만 `stuck`이다: 기다리는 중인 찍기, 놓인 차례, 버려진 명령이 끝난 뒤 다른 찍기가 새로 쥔 차례는 아니다.
    #[test]
    fn only_a_turn_held_by_an_abandoned_command_is_stuck() {
        let locks = CaptureLocks::default();
        let a = locks.try_lock("t").unwrap();
        assert!(!locks.stuck("t"), "a live capture is not stuck");
        let ab = a.abandoner();
        ab.mark();
        assert!(locks.stuck("t"), "the caller left while the command still holds the turn");
        assert!(!locks.stuck("u"), "other tabs are not affected");
        drop(a);
        assert!(!locks.stuck("t"), "released when the command finished");
        let b = locks.try_lock("t").unwrap();
        // 늦게 적힌 표시(이미 놓인 표의 번호)는 새로 쥔 차례를 막힌 것으로 보이게 하지 않는다
        ab.mark();
        assert!(!locks.stuck("t"), "a new holder is not the abandoned one");
        drop(b);
    }
}
