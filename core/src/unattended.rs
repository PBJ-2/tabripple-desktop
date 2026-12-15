//! 아무도 보지 않는 에이전트 작업공간 탭의 동결 계획(순수).
//!
//! 에이전트 작업공간의 탭은 사용자가 보는 탭이 아니다. 창의 보던 탭과 최근 탭 바닥(`budget::plan`)은 사용자가 곧 돌아올 탭을 지키는 규칙이라
//! 이 탭들에는 맞지 않는다: 지키면 에이전트가 끝내지 않고 일하는 동안 작업공간 창마다 탭이 살아 남아 메모리가 줄지 않는다.
//! 에이전트가 쉬는 시간(`busy_secs`, 계획 밖의 `held`)이 지난 탭은 보통 탭과 같은 기준으로 동결한다:
//! - 에이전트가 마지막으로 쓴 지 `freeze_after_ms`가 지난 탭.
//! - 살아 있는 탭 전체(사용자 탭은 `budget::plan`이 센 합)가 예산을 넘으면, 오래 안 쓴 에이전트 탭부터 합이 예산의 `budget_low_pct`% 아래가 될 때까지.
//!   사용자 탭보다 먼저 내린다: 사용자 탭은 에이전트가 쓴 메모리 때문에 동결되지 않는다.
//! - 탭별 메모리를 모르면(예산 없음) 쉬는 시간이 지난 탭을 모두 동결한다(`budget::plan`이 바닥 밖 탭을 모두 동결하는 것과 같다).
//!
//! 사용자가 조종권을 쥔 작업공간과 사용자가 가져간 탭은 이 목록에 없다(에이전트가 `Controller::set_unattended`로 알린다).
use crate::footprint::MB;
use crate::frozen_url;
use crate::policy::why_not;
use crate::settings::Settings;
use crate::tabs::Tab;
use std::collections::{HashMap, HashSet};

pub struct Inputs<'a> {
    /// 아무도 보지 않는 에이전트 탭.
    pub tabs: &'a [Tab],
    pub now: u64,
    pub settings: &'a Settings,
    pub base: &'a str,
    /// 탭별 메모리(바이트). 모르면 None.
    pub mem: Option<&'a HashMap<String, u64>>,
    /// 사용자 탭 중 살아 있는 것의 메모리 합(`budget::Plan::live_bytes`).
    pub user_bytes: Option<u64>,
    /// 지금은 동결하지 않을 탭(에이전트가 쉬는 시간 안에 쓴 탭, 방금 실패해 쉬는 탭, 동결 중인 탭).
    pub held: &'a HashSet<String>,
    /// 동결이 이미 진행 중인 탭: 끝나면 풀릴 메모리라 합에서 뺀다(`budget::Inputs::leaving`과 같다).
    pub leaving: &'a HashSet<String>,
    /// 에이전트가 마지막으로 쓴 시각(ms). 없으면 탭의 마지막 활성 시각으로 본다.
    pub used: &'a HashMap<String, u64>,
    pub revived: &'a HashMap<String, u64>,
}

/// 이번 주기에 동결할 에이전트 탭(먼저 할 것부터: 오래 안 쓴 것부터).
pub fn plan(i: &Inputs) -> Vec<String> {
    let s = i.settings;
    let used = |t: &Tab| i.used.get(&t.id).copied().unwrap_or(0).max(t.last_active);
    let mut live: Vec<&Tab> = i.tabs.iter().filter(|t| !frozen_url::is_frozen(i.base, &t.url)).collect();
    live.sort_by_key(|t| used(t));
    let eligible = |t: &Tab| {
        i.now.saturating_sub(used(t)) >= s.grace_ms
            && !i.held.contains(&t.id)
            && i.revived.get(&t.id).is_none_or(|r| i.now.saturating_sub(*r) >= s.no_refreeze_ms)
            && why_not(t, s, i.base, true).is_none()
    };
    let budget = s.budget_mb.saturating_mul(MB);
    let Some(mem) = i.mem.filter(|_| budget > 0) else {
        return live.into_iter().filter(|t| eligible(t)).map(|t| t.id.clone()).collect();
    };
    // 이미 동결 중인 탭이 끝나면 풀릴 메모리는 빼고 본다: 동결이 한 주기보다 오래 걸려도 같은 초과분을 다른 탭으로 또 내리지 않는다
    let mut total = i.user_bytes.unwrap_or(0) + live.iter().filter(|t| !i.leaving.contains(&t.id)).filter_map(|t| mem.get(&t.id)).sum::<u64>();
    let low = budget / 100 * s.budget_low_pct.min(100);
    let over = total > budget;
    let mut out = Vec::new();
    for t in live {
        if !eligible(t) {
            continue;
        }
        let due = s.freeze_after_ms > 0 && i.now.saturating_sub(used(t)) >= s.freeze_after_ms;
        if due || (over && total > low) {
            out.push(t.id.clone());
            total = total.saturating_sub(mem.get(&t.id).copied().unwrap_or(0));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "http://tabripple.invalid/f/";
    const NOW: u64 = 10_000_000;

    fn tab(id: &str, used_s_ago: u64, visible: bool) -> Tab {
        Tab {
            id: id.into(), url: format!("https://{id}.com/"), title: id.into(), opener: None, window_id: 7, pinned: false, audible: false,
            capturing: false, visible, loading: false, attached: true, last_active: NOW - used_s_ago * 1000, strip: None, live_app: false, devtools: false, keep: false, crashed: false, visited: true,
        }
    }

    /// 에이전트 창의 보던 탭과 바닥 탭도 대상이다: 쉬는 시간이 지났고 예산을 넘으면 오래 안 쓴 것부터, 예산 아래로 내려갈 때까지만 동결한다.
    #[test]
    fn heads_and_floor_are_candidates_and_the_oldest_go_first() {
        let s = Settings { budget_mb: 100, budget_low_pct: 85, live_recent: 3, freeze_after_ms: 0, ..Settings::default() };
        // 보던 탭(가장 오래 안 쓴 탭), 바닥에 들 탭 셋, 지금 쓰는 탭
        let tabs = vec![tab("head", 300, true), tab("a", 200, false), tab("b", 100, false), tab("c", 50, false), tab("busy", 1, false)];
        let mem: HashMap<String, u64> = tabs.iter().map(|t| (t.id.clone(), 30 * MB)).collect();
        let held: HashSet<String> = ["busy".to_string()].into();
        let none = HashMap::new();
        let leaving = HashSet::new();
        let i = Inputs { tabs: &tabs, now: NOW, settings: &s, base: B, mem: Some(&mem), user_bytes: Some(10 * MB), held: &held, leaving: &leaving, used: &none, revived: &none };
        // 합 160MB → 85MB 아래로: head, a, b를 내리면 70MB. 지금 쓰는 탭은 남는다
        assert_eq!(plan(&i), ["head", "a", "b"]);
    }

    /// 동결이 이미 진행 중인 탭의 메모리는 곧 풀린다: 다음 주기가 그 몫까지 다른 탭으로 또 내리지 않는다.
    /// 결함이던 경우: 진행 중인 동결의 메모리를 그대로 세어, 동결이 한 주기보다 오래 걸리면 주기마다 탭을 더 얼렸다.
    #[test]
    fn memory_of_tabs_already_being_frozen_is_not_reclaimed_twice() {
        let s = Settings { budget_mb: 100, budget_low_pct: 85, freeze_after_ms: 0, ..Settings::default() };
        let tabs = vec![tab("head", 300, true), tab("a", 200, false), tab("b", 100, false), tab("c", 50, false)];
        let mem: HashMap<String, u64> = tabs.iter().map(|t| (t.id.clone(), 30 * MB)).collect();
        // 지난 주기에 head와 a의 동결을 시작했다(아직 끝나지 않아 held이자 leaving이다)
        let going: HashSet<String> = ["head".to_string(), "a".to_string()].into();
        let none = HashMap::new();
        let i = Inputs { tabs: &tabs, now: NOW, settings: &s, base: B, mem: Some(&mem), user_bytes: Some(10 * MB), held: &going, leaving: &going, used: &none, revived: &none };
        // 남는 합 10 + 30 + 30 = 70MB: 예산 안이라 더 얼리지 않는다
        assert!(plan(&i).is_empty(), "{:?}", plan(&i));
    }
}
