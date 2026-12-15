//! 탭별 메모리(브라우저 프로세스 쪽): 탭(CEF 브라우저)마다 그 프레임들이 사는 렌더러 pid를 모으고(`ipc.rs`),
//! 컨트롤러가 물으면 각 pid의 `phys_footprint`(활동 상태 보기의 "메모리", `proc_pid_rusage`)를 재 돌려준다.
//! 브라우저 ↔ CDP 대상 id는 `handler.rs`가 브라우저가 만들어질 때 알아낸 값을 쓴다.

use crate::ipc;
use cef::*;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tabripple_core::{FootprintSource, ProcSample};

/// 이 회차 수만큼 답이 없던 pid는 그 탭에서 뺀다(프레임이 다른 프로세스로 옮겨 갔거나 사라졌다).
const KEEP_ROUNDS: i64 = 2;
/// 렌더러들에게 다시 묻는 간격.
const QUERY_EVERY: Duration = Duration::from_secs(2);
/// 앱이 맨 앞이 아닐 때 다시 묻는 간격: 묻기는 모든 탭의 모든 프레임에 메시지를 보낸다. 새 프레임의 pid는 묻지 않아도 생길 때 알려 오고,
/// 메모리 값은 측정할 때마다 새로 읽으므로 늦어지는 것은 다른 프로세스로 옮겨 간 프레임의 옛 pid가 빠지는 때뿐이다.
/// 예산에 넉넉히 못 미칠 때만 쓴다(`query_every`).
const QUERY_EVERY_INACTIVE: Duration = Duration::from_secs(10);

/// 렌더러들에게 다시 묻는 간격. 앱이 뒤에 있어도 마지막 계획이 예산을 넘었거나(넘은 채 자리 잡기를 기다리는 중 포함) 예산의 `low_pct`%를 넘으면 평소대로 묻는다:
/// 옮겨 간 프레임의 옛 pid가 늦게 빠지면 그 프로세스의 메모리가 탭에 남아 예산을 넘은 것으로 잘못 동결할 수 있다. 재지 못했으면(`live` 없음) 평소대로 묻는다.
fn query_every(active: bool, over: bool, live: Option<u64>, budget: u64, low_pct: u64) -> Duration {
    let comfortable = !over && (budget == 0 || live.is_some_and(|l| l <= budget / 100 * low_pct.min(100)));
    if active || !comfortable { QUERY_EVERY } else { QUERY_EVERY_INACTIVE }
}

#[derive(Default)]
struct Procs {
    target: Option<String>,
    /// pid → 마지막으로 답한 회차.
    pids: HashMap<u32, i64>,
}

/// 브라우저별 렌더러 pid. 순수 자료구조라 시험할 수 있다.
#[derive(Default)]
pub struct Registry {
    browsers: HashMap<i32, Procs>,
    round: i64,
    last_query: Option<Instant>,
}

impl Registry {
    pub fn set_target(&mut self, browser: i32, target: &str) {
        self.browsers.entry(browser).or_default().target = Some(target.to_string());
    }

    pub fn forget(&mut self, browser: i32) {
        self.browsers.remove(&browser);
    }

    /// 렌더러가 pid를 알렸다. `round`가 음수면(문맥이 생길 때 먼저 알림) 지금 회차로 친다.
    pub fn on_reply(&mut self, browser: i32, pid: u32, round: i64) {
        let r = if round < 0 { self.round } else { round };
        let slot = self.browsers.entry(browser).or_default().pids.entry(pid).or_insert(r);
        *slot = (*slot).max(r);
    }

    /// 새 회차를 시작할 때가 됐으면(지난 회차에서 `every`가 지났으면) 그 번호.
    fn next_round(&mut self, now: Instant, every: Duration) -> Option<i64> {
        if self.last_query.is_some_and(|t| now.duration_since(t) < every) {
            return None;
        }
        self.last_query = Some(now);
        self.round += 1;
        Some(self.round)
    }

    /// 대상 id를 아는 탭마다 최근 회차에 답한 pid들.
    pub fn tab_pids(&self) -> HashMap<String, Vec<u32>> {
        let oldest = self.round - KEEP_ROUNDS;
        self.browsers
            .values()
            .filter_map(|p| {
                let pids: Vec<u32> = p.pids.iter().filter(|(_, r)| **r >= oldest).map(|(pid, _)| *pid).collect();
                Some((p.target.clone()?, pids)).filter(|(_, v)| !v.is_empty())
            })
            .collect()
    }
}

fn registry() -> &'static Mutex<Registry> {
    static R: OnceLock<Mutex<Registry>> = OnceLock::new();
    R.get_or_init(Mutex::default)
}

pub fn set_target(browser: i32, target: &str) {
    registry().lock().expect("footprint registry").set_target(browser, target);
}

/// CEF 브라우저(탭)의 CDP 대상 id. 아직 알려지지 않았으면 None.
pub fn target_of(browser: i32) -> Option<String> {
    registry().lock().ok()?.browsers.get(&browser)?.target.clone()
}

pub fn forget(browser: i32) {
    registry().lock().expect("footprint registry").forget(browser);
}

/// 브라우저 프로세스가 받은 프로세스 메시지가 pid 답이면 기록하고 true.
pub fn on_message(browser: i32, message: &ProcessMessage) -> bool {
    if CefString::from(&message.name()).to_string() != ipc::PID_REPLY {
        return false;
    }
    let Some(args) = message.argument_list() else { return true };
    let pid = args.int(0);
    if pid > 0 {
        registry().lock().expect("footprint registry").on_reply(browser, pid as u32, args.int(1) as i64);
    }
    true
}

/// 프로세스의 `phys_footprint`(바이트). 끝난 프로세스면 None.
pub fn phys_footprint(pid: u32) -> Option<u64> {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: rusage_info_v4 크기의 버퍼를 넘기고 RUSAGE_INFO_V4를 요청한다.
    let r = unsafe { libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V4, &mut info as *mut _ as *mut libc::rusage_info_t) };
    (r == 0).then_some(info.ri_phys_footprint)
}

/// 컨트롤러에 넣는 측정기.
pub struct CefFootprint;

impl FootprintSource for CefFootprint {
    fn sample(&self) -> ProcSample {
        // 마지막 계획(컨트롤러는 재기 전에 잠금을 놓는다). 컨트롤러가 없으면 평소대로 묻는다
        let every = match crate::engine::controller() {
            Some(c) => {
                let m = c.memory();
                query_every(crate::engine::is_app_active(), m.over, m.live_bytes, m.budget_bytes, c.settings().budget_low_pct)
            }
            None => QUERY_EVERY,
        };
        let (tab_pids, round) = {
            let mut reg = registry().lock().expect("footprint registry");
            let round = reg.next_round(Instant::now(), every);
            (reg.tab_pids(), round)
        };
        // 다음 값이 맞도록 렌더러들에게 다시 묻는다(답은 UI 스레드로 온다)
        if let Some(round) = round {
            post_task(ThreadId::UI, Some(&mut QueryRenderers::new(round as i32)));
        }
        let pids: HashSet<u32> = tab_pids.values().flatten().copied().collect();
        let pid_bytes = pids.into_iter().filter_map(|p| phys_footprint(p).map(|b| (p, b))).collect();
        ProcSample { tab_pids, pid_bytes }
    }
}

wrap_task! {
    struct QueryRenderers {
        round: i32,
    }

    impl Task {
        fn execute(&self) {
            let browsers = crate::handler::Handler::instance().map(|h| h.lock().expect("Failed to lock inner").browsers()).unwrap_or_default();
            for browser in browsers {
                let mut ids = CefStringList::new();
                browser.frame_identifiers(Some(&mut ids));
                for id in ids {
                    let Some(frame) = browser.frame_by_identifier(Some(&CefString::from(id.as_str()))) else { continue };
                    let Some(mut message) = process_message_create(Some(&CefString::from(ipc::PID_QUERY))) else { continue };
                    if let Some(args) = message.argument_list() {
                        args.set_int(0, self.round);
                    }
                    frame.send_process_message(ProcessId::RENDERER, Some(&mut message));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pids_follow_the_latest_rounds_and_need_a_target() {
        let mut r = Registry::default();
        let t0 = Instant::now();
        assert_eq!(r.next_round(t0, QUERY_EVERY), Some(1));
        assert_eq!(r.next_round(t0 + Duration::from_millis(500), QUERY_EVERY), None, "too soon");
        r.on_reply(7, 100, 1);
        r.on_reply(7, 200, -1); // 문맥이 생길 때 먼저 알림: 지금 회차
        assert!(r.tab_pids().is_empty(), "no target id yet");
        r.set_target(7, "T7");
        let mut p = r.tab_pids()["T7"].clone();
        p.sort();
        assert_eq!(p, [100, 200]);
        // 프레임이 옮겨 가 200이 더는 답하지 않는다: 두 회차 뒤에 빠진다
        for k in 2..=4 {
            assert_eq!(r.next_round(t0 + Duration::from_secs(2 * k as u64), QUERY_EVERY), Some(k));
            r.on_reply(7, 100, k);
        }
        assert_eq!(r.tab_pids()["T7"], [100]);
        r.forget(7);
        assert!(r.tab_pids().is_empty());
    }

    /// 앱이 뒤에 있으면 덜 묻지만, 예산을 넘었거나 예산에 가까우면(또는 재지 못했으면) 평소대로 묻는다.
    #[test]
    fn renderers_are_asked_less_only_when_comfortably_under_budget() {
        let mb = 1 << 20;
        assert_eq!(query_every(true, false, Some(10 * mb), 300 * mb, 85), QUERY_EVERY);
        assert_eq!(query_every(false, false, Some(100 * mb), 300 * mb, 85), QUERY_EVERY_INACTIVE);
        assert_eq!(query_every(false, true, Some(310 * mb), 300 * mb, 85), QUERY_EVERY, "over (or settling)");
        assert_eq!(query_every(false, false, Some(290 * mb), 300 * mb, 85), QUERY_EVERY, "close to the budget");
        assert_eq!(query_every(false, false, None, 300 * mb, 85), QUERY_EVERY, "not measured");
        assert_eq!(query_every(false, false, None, 0, 85), QUERY_EVERY_INACTIVE, "no budget");
    }

    #[test]
    fn this_process_has_a_real_footprint() {
        let me = phys_footprint(std::process::id()).expect("own footprint");
        assert!(me > 1_000_000, "{me}");
        assert_eq!(phys_footprint(999_999), None);
    }
}
