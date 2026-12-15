//! 메모리 예산 정책(순수): 이번 주기에 어떤 탭을 동결할지.
//!
//! - 창마다 활성 탭(보이는 탭, 창이 가려져 숨겨졌으면 그 창에서 가장 최근에 쓴 탭)은 언제나 살린다.
//! - 그다음 최근 탭 `live_recent`개(창마다)도 크기와 상관없이 살린다(바닥).
//! - 나머지는 탭별 메모리를 알면 예산으로 정한다: 활성 탭을 뺀 살아 있는 탭의 합이 `budget_mb`를 `budget_settle_ms` 넘게 넘으면,
//!   쉰 시간 구간(2시간·30분·10분 넘게, 나머지)의 오래된 구간부터, 구간 안에서는 큰 탭부터 합이 예산의 `budget_low_pct`% 아래가 될 때까지 동결한다
//!   (경계에서 하나씩 계속 얼지 않게 하는 여유). 메모리를 아직 재지 못한 탭은 예산 동결 대상이 아니다(쓰지 않은 시간은 따른다).
//! - 메모리를 전혀 모르거나(엔진이 알려 주지 않음) 예산이 0이면 바닥 밖의 탭을 모두 동결한다(예전 방식).
//! - 사용자가 되살린 탭은 `no_refreeze_ms` 동안, 쉰 지 `grace_ms`가 안 된 탭은 그동안 동결하지 않는다.
//! - 활성이 아닌 탭을 쓰지 않은 지 `freeze_after_ms`가 지나면 예산 안이어도 동결한다(바닥도 이때는 풀린다). 위 건너뛰는 조건은 그대로 따른다.
//! - 앱이 `deep_freeze_ms` 넘게 뒤에 있으면 창마다 보던 탭도 대상이다. 다만 보이는 탭은 그동안 화면이 바뀌지 않은 것만(`still`)이고,
//!   보이는 채로 얼려도 되는 것은 그 탭뿐이다(`Plan::visible_ok`). 나머지 탭은 앱이 뒤에 있어도 위 규칙(예산, `freeze_after_ms`, 바닥)을 그대로 따르고 숨겨진 동안만 얼린다.
//! - 보던 자리를 앱이 쥐는 편집기(`policy::editor_skip`)는 어느 경로로도 자동으로 얼리지 않고 바닥 자리·예산 합도 차지하지 않는다.
use crate::footprint::MB;
use crate::frozen_url;
use crate::policy::{editor_skip, why_not};
use crate::settings::Settings;
use crate::tabs::Tab;
use std::collections::{HashMap, HashSet};

pub struct Inputs<'a> {
    pub tabs: &'a [Tab],
    pub now: u64,
    pub settings: &'a Settings,
    pub base: &'a str,
    /// 탭별 메모리(바이트). 엔진이 알려 주지 않으면 None.
    pub mem: Option<&'a HashMap<String, u64>>,
    /// 지금은 동결을 시도하지 않을 탭(에이전트 사용 중, 방금 실패해 잠시 쉬는 탭).
    pub held: &'a HashSet<String>,
    /// 지금 동결 중이거나 순서를 기다리는 탭. 끝나면 메모리가 풀리므로 이 합을 뺀 뒤에 더 내릴지 정한다(`held`에도 들어 있어 후보는 아니다).
    pub leaving: &'a HashSet<String>,
    /// 사용자가 되살린 시각.
    pub revived: &'a HashMap<String, u64>,
    /// 앱이 맨 앞에서 물러난 시각. 맨 앞이면 None.
    pub inactive_since: Option<u64>,
    /// 앱이 뒤에 있는 동안 화면이 바뀌지 않은 것을 확인한 보이는 탭.
    pub still: &'a HashSet<String>,
    /// 동결하려던 때 화면 대부분이 `<canvas>`인 편집기로 드러난 문서의 탭(`policy::editor_skip`).
    pub canvas: &'a HashSet<String>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Plan {
    /// 이번에 동결할 탭(먼저 할 것부터).
    pub freeze: Vec<String>,
    /// `freeze` 가운데 보이는 채로 얼려도 되는 탭: 앱이 오래 뒤에 있는 동안 화면이 그대로인 것을 이번에 떠난 동안 확인한 보던 탭.
    /// 나머지는 숨겨진 동안만 얼린다(그 사이 보이게 되면 그만둔다).
    pub visible_ok: HashSet<String>,
    /// `freeze`의 탭마다 고를 때 본 마지막 활성 시각(`Tab::last_active`). 차례를 기다리는 사이 사용자가 다녀갔으면 그 동결을 그만둔다.
    pub picked: HashMap<String, u64>,
    /// 앱이 오래 뒤에 있어 보이는 탭까지 동결하는 중이다.
    pub deep: bool,
    /// 예산에 드는 메모리 합(활성 탭을 뺀 살아 있는 탭). 메모리를 모르면 None.
    pub live_bytes: Option<u64>,
    pub budget_bytes: u64,
    /// 합이 예산을 넘었다.
    pub over: bool,
    /// 바닥(창마다 직전 탭)이었다가 쉰 지 `recent_hold_ms`가 지나 풀린 탭. 이 탭들은 멈춘 미디어를 시간 제한 없이 지킨다(`freeze::guard_opts_of`):
    /// 바닥은 예전에 영영 살아 있었으므로, 풀렸다고 해서 위치를 되돌릴 수 없는 멈춘 영상을 잃어서는 안 된다.
    pub released: HashSet<String>,
}

/// 예산 동결의 쉰 시간 구간(ms, 오래된 구간부터). 앞 구간의 탭을 모두 내리기 전에는 다음 구간을 건드리지 않는다.
const IDLE_BANDS: [u64; 3] = [2 * 3_600_000, 30 * 60_000, 10 * 60_000];

/// 쉰 시간의 구간 번호: 0이 가장 오래 쉰 구간(2시간 넘게), 마지막(3)이 10분이 안 된 탭.
fn band(idle_ms: u64) -> usize {
    IDLE_BANDS.iter().position(|b| idle_ms >= *b).unwrap_or(IDLE_BANDS.len())
}

impl Plan {
    /// 계획한 탭 하나의 동결(`freeze::Job`): 보이는 채로 얼려도 되는지와 고를 때의 마지막 활성 시각.
    pub(crate) fn job(&self, id: &str) -> crate::freeze::Job {
        crate::freeze::Job { deep: self.visible_ok.contains(id), picked: Some(self.picked.get(id).copied().unwrap_or(0)) }
    }
}

/// 자동으로 얼리지 않는 편집기 탭인가(`policy::editor_skip`). 이런 탭은 바닥 자리도, 예산 합도 차지하지 않는다: 얼려서 되찾을 수 없는 메모리가
/// 다른 탭을 모두 사본으로 밀어내지 않게(창마다 보던 탭을 예산에서 빼는 것과 같다).
fn editor(t: &Tab, i: &Inputs) -> bool {
    editor_skip(t, i.settings, i.now, i.canvas.contains(&t.id)).is_some()
}

/// 이번 주기의 동결 계획. `over_since`는 예산을 넘기 시작한 시각으로, 주기 사이에 이어진다.
pub fn plan(i: &Inputs, over_since: &mut Option<u64>) -> Plan {
    let s = i.settings;
    let mut p = plan_inactive(i, over_since);
    // 앱이 오래 뒤에 있으면 창마다 보던 탭까지 더한다. 나머지 탭은 예산과 `freeze_after_ms`를 그대로 따른다:
    // 앱을 잠깐 떠났다고 사용자가 정한 시간보다 먼저 모든 탭을 사본으로 바꾸지 않는다.
    // 보이는 채로 얼려도 되는 것은 화면이 그대로인 것을 확인한 보던 탭뿐이다(`visible_ok`): 창이 숨겨져 보이지 않는 보던 탭은 숨겨진 동안만 얼린다
    if s.deep_freeze_ms > 0 && i.inactive_since.is_some_and(|t| i.now.saturating_sub(t) >= s.deep_freeze_ms) {
        p.deep = true;
        for t in window_heads(i) {
            if !p.freeze.contains(&t.id) && !i.held.contains(&t.id) && why_not(t, s, i.base, true).is_none() && !editor(t, i) && (!t.visible || i.still.contains(&t.id)) {
                p.freeze.push(t.id.clone());
                if t.visible {
                    p.visible_ok.insert(t.id.clone());
                }
            }
        }
    }
    p.picked = i.tabs.iter().filter(|t| p.freeze.contains(&t.id)).map(|t| (t.id.clone(), t.last_active)).collect();
    p
}

/// 창마다 보던 탭(보이는 탭, 창이 숨겨졌으면 가장 최근에 쓴 탭)과 나머지 살아 있는 탭(최근에 쓴 순서).
/// 보던 탭은 사본이어도 그 자리를 지킨다(살아 있으면 Some): 보던 탭이 사본이 된 뒤 다음 탭이 보던 탭으로 올라가
/// 앱이 뒤에 있을 때 차례로 내려가거나, 보던 탭으로 여겨져 쓰지 않은 시간이 지나도 남지 않게. 보던 탭이 아닌 사본은 자리를 차지하지 않는다.
fn by_window<'a>(i: &Inputs<'a>) -> Vec<(Option<&'a Tab>, Vec<&'a Tab>)> {
    let mut by_win: HashMap<i64, Vec<&Tab>> = HashMap::new();
    for t in i.tabs {
        by_win.entry(t.window_id).or_default().push(t);
    }
    by_win
        .into_values()
        .map(|mut v| {
            v.sort_by_key(|t| std::cmp::Reverse(if t.visible { u64::MAX } else { t.last_active }));
            let head = v.remove(0);
            let live = |t: &&Tab| !frozen_url::is_frozen(i.base, &t.url);
            (Some(head).filter(live), v.into_iter().filter(live).collect())
        })
        .collect()
}

/// 창마다 보던 탭(살아 있는 것만).
fn window_heads<'a>(i: &Inputs<'a>) -> Vec<&'a Tab> {
    by_window(i).into_iter().filter_map(|(head, _)| head).collect()
}

/// 창마다 보던 탭을 뺀 나머지의 동결 계획(예산과 쓰지 않은 시간).
fn plan_inactive(i: &Inputs, over_since: &mut Option<u64>) -> Plan {
    let s = i.settings;
    let now = i.now;
    let budget_bytes = s.budget_mb.saturating_mul(MB);

    // 창마다: 활성 탭, 바닥, 나머지
    let mut counted: Vec<&Tab> = Vec::new();
    let mut pool: Vec<&Tab> = Vec::new();
    let mut released: HashSet<String> = HashSet::new();
    // 쓰지 않은 지 `freeze_after_ms`가 지난 활성이 아닌 탭: 예산을 넘지 않아도 동결 대상이다
    let mut timed: Vec<&Tab> = Vec::new();
    for (_, rest) in by_window(i) {
        for (n, t) in (1..).zip(rest.into_iter().filter(|t| !editor(t, i))) {
            counted.push(t);
            let due = s.freeze_after_ms > 0 && now.saturating_sub(t.last_active) >= s.freeze_after_ms;
            if due {
                timed.push(t);
            }
            // 바닥은 최근에 쓴 탭만 지킨다(`recent_hold_ms`): 오래 안 쓴 창의 직전 탭이 영영 살아 있지 않게. `freeze_after_ms`가 지난 탭은 바닥도 아니다
            let floor = n <= s.live_recent && !due && (s.recent_hold_ms == 0 || now.saturating_sub(t.last_active) < s.recent_hold_ms);
            if !floor {
                pool.push(t);
                if n <= s.live_recent {
                    released.insert(t.id.clone());
                }
            }
        }
    }
    let eligible = |t: &Tab| {
        now.saturating_sub(t.last_active) >= s.grace_ms
            && !i.held.contains(&t.id)
            && i.revived.get(&t.id).is_none_or(|r| now.saturating_sub(*r) >= s.no_refreeze_ms)
            && why_not(t, s, i.base, false).is_none()
    };
    // 시간 기준 동결을 덧붙인다: 예산이 이미 고른 탭 말고, 다른 조건(`eligible`)을 모두 통과한 탭만
    let with_timed = |mut p: Plan| {
        for t in &timed {
            if eligible(t) && !p.freeze.contains(&t.id) {
                p.freeze.push(t.id.clone());
            }
        }
        p
    };

    let mem = i.mem.filter(|_| budget_bytes > 0);
    let Some(mem) = mem else {
        *over_since = None;
        let freeze = pool.iter().filter(|t| eligible(t)).map(|t| t.id.clone()).collect();
        return with_timed(Plan { freeze, deep: false, live_bytes: None, budget_bytes, over: false, released, ..Plan::default() });
    };

    // 메모리를 아직 재지 못한 탭(방금 연 탭, 재기가 실패한 주기)은 그것만으로 예산 동결 대상이 아니다: 잰 탭이 예산 안인데 사본이 되지 않게.
    // 다음 주기에 재면 예산을 따르고, 쓰지 않은 시간(`freeze_after_ms`)은 그대로 따른다
    let mut freeze: Vec<String> = Vec::new();
    let mut total: u64 = counted.iter().filter_map(|t| mem.get(&t.id)).sum();
    let live_bytes = Some(total);
    let over = total > budget_bytes;
    if !over {
        *over_since = None;
        return with_timed(Plan { freeze, deep: false, live_bytes, budget_bytes, over, released, ..Plan::default() });
    }
    let since = *over_since.get_or_insert(now);
    if now.saturating_sub(since) < s.budget_settle_ms {
        return with_timed(Plan { freeze, deep: false, live_bytes, budget_bytes, over, released, ..Plan::default() });
    }
    // 이미 동결 중인 탭이 끝나면 풀릴 메모리는 빼고 본다: 동결이 한 주기보다 오래 걸려도 같은 초과분을 다시 내리지 않는다
    let leaving: u64 = counted.iter().filter(|t| i.leaving.contains(&t.id)).filter_map(|t| mem.get(&t.id)).sum();
    total = total.saturating_sub(leaving);
    if total <= budget_bytes {
        return with_timed(Plan { freeze, deep: false, live_bytes, budget_bytes, over, released, ..Plan::default() });
    }
    let low = budget_bytes / 100 * s.budget_low_pct.min(100);
    let mut victims: Vec<(&Tab, u64)> = pool.iter().filter(|t| eligible(t)).filter_map(|t| mem.get(&t.id).map(|b| (*t, *b))).collect();
    // 오래 쉰 구간부터, 구간 안에서는 큰 탭부터(같으면 오래 쉰 쪽): 방금 바닥에서 풀린 큰 탭이 몇 시간 안 쓴 탭보다 먼저 사본이 되지 않게
    victims.sort_by_key(|(t, b)| (band(now.saturating_sub(t.last_active)), std::cmp::Reverse(*b), t.last_active));
    for (t, bytes) in victims {
        if total <= low {
            break;
        }
        freeze.push(t.id.clone());
        total = total.saturating_sub(bytes);
    }
    with_timed(Plan { freeze, deep: false, live_bytes, budget_bytes, over, released, ..Plan::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "http://tabripple.invalid/f/";
    const NOW: u64 = 100_000_000;

    fn tab(id: &str, idle_s: u64) -> Tab {
        Tab {
            id: id.into(), url: format!("https://{id}.com/"), title: id.into(), opener: None, window_id: 0, pinned: false, audible: false,
            capturing: false, visible: false, loading: false, attached: true, last_active: NOW - idle_s * 1000, strip: None, live_app: false, devtools: false, keep: false, crashed: false, visited: true,
        }
    }

    fn settings() -> Settings {
        Settings { budget_mb: 300, budget_settle_ms: 0, budget_low_pct: 85, grace_ms: 10_000, live_recent: 1, ..Settings::default() }
    }

    struct Case {
        tabs: Vec<Tab>,
        mem: Option<HashMap<String, u64>>,
        held: HashSet<String>,
        leaving: HashSet<String>,
        revived: HashMap<String, u64>,
        inactive_since: Option<u64>,
        still: HashSet<String>,
        canvas: HashSet<String>,
        s: Settings,
    }

    impl Case {
        fn new(tabs: Vec<Tab>) -> Case {
            Case { tabs, mem: None, held: HashSet::new(), leaving: HashSet::new(), revived: HashMap::new(), inactive_since: None, still: HashSet::new(), canvas: HashSet::new(), s: settings() }
        }
        fn mb(mut self, sizes: &[(&str, u64)]) -> Case {
            self.mem = Some(sizes.iter().map(|(t, m)| (t.to_string(), m * MB)).collect());
            self
        }
        fn run_at(&self, now: u64, over: &mut Option<u64>) -> Plan {
            let i = Inputs {
                tabs: &self.tabs, now, settings: &self.s, base: B, mem: self.mem.as_ref(), held: &self.held, leaving: &self.leaving, revived: &self.revived,
                inactive_since: self.inactive_since, still: &self.still, canvas: &self.canvas,
            };
            plan(&i, over)
        }
        fn run(&self) -> Plan {
            self.run_at(NOW, &mut None)
        }
    }

    /// 활성 a(보임), 그다음 최근순 b c d e.
    fn five() -> Vec<Tab> {
        let mut v = vec![tab("a", 0), tab("b", 20), tab("c", 40), tab("d", 60), tab("e", 80)];
        v[0].visible = true;
        v
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    #[test]
    fn without_memory_numbers_only_the_floor_stays_live() {
        let p = Case::new(five()).run();
        assert_eq!(sorted(p.freeze), ["c", "d", "e"]);
        assert_eq!(p.live_bytes, None);
        // 예산 0도 같다
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
        c.s.budget_mb = 0;
        assert_eq!(sorted(c.run().freeze), ["c", "d", "e"]);
    }

    #[test]
    fn tabs_stay_live_while_the_total_fits_the_budget() {
        // 활성 탭(a 500MB)은 예산에 들지 않는다
        let p = Case::new(five()).mb(&[("a", 500), ("b", 60), ("c", 60), ("d", 60), ("e", 60)]).run();
        assert!(p.freeze.is_empty(), "{p:?}");
        assert_eq!((p.live_bytes, p.over), (Some(240 * MB), false));
    }

    #[test]
    fn over_budget_evicts_big_and_old_first_down_to_the_low_mark() {
        // 합 60+400+60+60 = 580 > 300. 낮은 선 255까지: c(400MB, 40초)가 먼저, 그래도 180 <= 255라 거기서 멈춘다
        let p = Case::new(five()).mb(&[("b", 60), ("c", 400), ("d", 60), ("e", 60)]).run();
        assert_eq!(p.freeze, ["c"]);
        assert!(p.over);
        // 400MB 탭이 방금 쓴 바닥 탭(b)이면 크기와 상관없이 살고, 나머지를 오래된 순으로 내린다
        let p = Case::new(five()).mb(&[("b", 400), ("c", 60), ("d", 60), ("e", 60)]).run();
        assert_eq!(p.freeze, ["e", "d", "c"]);
    }

    #[test]
    fn size_beats_recency_but_recency_breaks_close_calls() {
        // c: 60MB 쉰 40초 → 60×100=6000. d: 200MB 쉰 60초 → 200×120=24000. e: 60MB 쉰 80초 → 60×140=8400
        let p = Case::new(five()).mb(&[("b", 100), ("c", 60), ("d", 200), ("e", 60)]).run();
        assert_eq!(p.freeze, ["d"]);
        // 크기가 같으면 오래 쉰 쪽: 합 310에서 e 하나로 230이 된다
        let p = Case::new(five()).mb(&[("b", 70), ("c", 80), ("d", 80), ("e", 80)]).run();
        assert_eq!(p.freeze, ["e"]);
    }

    #[test]
    fn tabs_already_being_frozen_are_not_evicted_for_again_on_the_next_tick() {
        // 합 10+200+100+100 = 410 > 300. 첫 주기: c(200MB)가 가장 크고 오래 쉬어 먼저 나간다
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 200), ("d", 100), ("e", 100)]);
        assert_eq!(c.run().freeze, ["c"]);
        // 둘째 주기: c의 동결이 아직 끝나지 않았다(held·leaving). c가 끝나면 210MB라 예산 안이니 더 내리지 않는다
        c.held.insert("c".into());
        c.leaving.insert("c".into());
        let p = c.run();
        assert!(p.freeze.is_empty(), "{p:?}");
        // 보고용 합은 아직 살아 있는 c까지 센다
        assert_eq!((p.live_bytes, p.over), (Some(410 * MB), true));
        // c가 끝나도 모자라면(동결 중인 c 200MB를 빼도 400 > 300) 모자란 만큼만 더 내린다: e(100×140)가 d(100×120)보다 먼저
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 200), ("d", 200), ("e", 200)]);
        c.held.insert("c".into());
        c.leaving.insert("c".into());
        assert_eq!(c.run().freeze, ["e"]);
        // 동결 중이 아니라 쉬는 중(held만)인 탭은 계속 남아 있으므로 빼지 않는다
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 200), ("d", 100), ("e", 100)]);
        c.held.insert("c".into());
        assert_eq!(sorted(c.run().freeze), ["d", "e"]);
    }

    #[test]
    fn the_overage_must_last_before_anything_is_frozen() {
        let mut c = Case::new(five()).mb(&[("b", 100), ("c", 400), ("d", 10), ("e", 10)]);
        c.s.budget_settle_ms = 5_000;
        let mut over = None;
        assert!(c.run_at(NOW, &mut over).freeze.is_empty());
        assert_eq!(over, Some(NOW));
        assert!(c.run_at(NOW + 4_000, &mut over).freeze.is_empty());
        assert_eq!(c.run_at(NOW + 5_000, &mut over).freeze, ["c"]);
        // 예산 아래로 내려오면 다시 처음부터 센다
        let fits = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
        fits.run_at(NOW + 6_000, &mut over);
        assert_eq!(over, None);
    }

    #[test]
    fn grace_held_revived_and_guarded_tabs_are_skipped_but_still_counted() {
        let mut c = Case::new(five()).mb(&[("b", 100), ("c", 300), ("d", 300), ("e", 300)]);
        c.s.grace_ms = 45_000; // c: 쉰 지 40초(유예 안). d·e는 지났다
        c.held.insert("d".into());
        c.revived.insert("e".into(), NOW - 60_000); // 1분 전에 되살림(창 5분)
        let p = c.run();
        assert!(p.freeze.is_empty(), "{p:?}");
        assert_eq!(p.live_bytes, Some(1000 * MB));
        // 되살림 창이 지나면 대상이 된다
        c.revived.insert("e".into(), NOW - 400_000);
        assert_eq!(c.run().freeze, ["e"]);
        // 고정·알아낸 라이브 앱은 동결하지 않는다
        c.tabs[4].pinned = true;
        assert!(c.run().freeze.is_empty());
        c.tabs[4].pinned = false;
        c.tabs[4].live_app = true;
        assert!(c.run().freeze.is_empty());
    }

    /// 메모리를 아직 재지 못한 탭은 그것만으로 사본이 되지 않는다: 잰 탭들이 예산 안이면 바닥 밖이어도 산다(예전에는 e가 곧바로 사본이 됐다).
    /// 쓰지 않은 시간은 그대로 따른다.
    #[test]
    fn a_missing_memory_sample_alone_does_not_freeze_a_tab() {
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10)]);
        assert!(c.run().freeze.is_empty(), "{:?}", c.run());
        c.s.freeze_after_ms = 70_000;
        assert_eq!(c.run().freeze, ["e"]);
    }

    /// 예산 동결은 오래 쉰 구간부터 가져간다: 방금 바닥에서 풀린 큰 탭(12분)보다 2시간 넘게 쉰 작은 탭들이 먼저이고, 그 탭들로 모자랄 때만 다음 구간으로 간다.
    /// 구간 안에서는 큰 탭부터다.
    #[test]
    fn budget_victims_come_from_the_oldest_idle_band_first_and_the_largest_within_it() {
        let mut v = five();
        (v[1].last_active, v[2].last_active, v[3].last_active, v[4].last_active) = (NOW - 20_000, NOW - 12 * 60_000, NOW - 3 * 3_600_000, NOW - 5 * 3_600_000);
        // 합 50+400+100+80 = 630 > 300. 낮은 선 255: 2시간 넘은 구간(d 100, e 80)을 큰 것부터 내려도 450이라, 그다음 구간의 c까지 간다
        let mut c = Case::new(v.clone()).mb(&[("b", 50), ("c", 400), ("d", 100), ("e", 80)]);
        c.s.freeze_after_ms = 0; // 쓰지 않은 시간 동결은 빼고 예산만 본다
        assert_eq!(c.run().freeze, ["d", "e", "c"]);
        // 오래된 구간만으로 낮은 선 아래가 되면 큰 c(12분)는 살아 있다: 합 50+200+100+80 = 430 → d, e를 내려 250
        let mut c = Case::new(v).mb(&[("b", 50), ("c", 200), ("d", 100), ("e", 80)]);
        c.s.freeze_after_ms = 0;
        assert_eq!(c.run().freeze, ["d", "e"]);
    }

    #[test]
    fn windows_keep_their_own_active_tab_and_floor_but_share_the_budget() {
        let mut v = five();
        let mut w: Vec<Tab> = vec![tab("x", 5), tab("y", 30), tab("z", 90)];
        for t in &mut w {
            t.window_id = 7;
        }
        // 창 7은 가려져 보이는 탭이 없다: 가장 최근에 쓴 x가 그 창의 활성 탭이다
        v.extend(w);
        let p = Case::new(v.clone()).run();
        assert_eq!(sorted(p.freeze), ["c", "d", "e", "z"]);
        let p = Case::new(v).mb(&[("b", 50), ("c", 50), ("d", 50), ("e", 50), ("x", 900), ("y", 50), ("z", 200)]).run();
        // 합(x 제외) 450 > 300: z(200MB, 90초)부터, 250 <= 255에서 멈춘다
        assert_eq!(p.freeze, ["z"]);
    }

    #[test]
    fn deep_freeze_adds_the_viewed_tab_once_the_app_was_away_long_enough() {
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
        c.s.deep_freeze_ms = 300_000;
        c.s.freeze_after_ms = 30 * 60_000;
        c.inactive_since = Some(NOW - 100_000);
        assert!(c.run().freeze.is_empty(), "too early");
        c.inactive_since = Some(NOW - 300_000);
        c.still.insert("a".into());
        let p = c.run();
        assert!(p.deep);
        // 예산 안이고 쓰지 않은 시간(30분)이 안 된 b~e는 앱이 뒤에 있어도 두고, 화면이 그대로인 보이는 a만 내린다
        assert_eq!(p.freeze, ["a"]);
        // a가 사본이 된 뒤에도 b가 보던 탭으로 올라가 내려가지 않는다
        let mut after = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
        after.tabs[0].url = format!("{B}x?u=https%3A%2F%2Fa.com%2F");
        (after.s.deep_freeze_ms, after.s.freeze_after_ms, after.inactive_since) = (300_000, 30 * 60_000, Some(NOW - 300_000));
        assert!(after.run().freeze.is_empty(), "{:?}", after.run());
        // 그 뒤로도 b는 보던 탭이 아니다: 쓰지 않은 시간이 지나면 내려간다
        after.s.freeze_after_ms = 15_000;
        assert_eq!(sorted(after.run().freeze), ["b", "c", "d", "e"]);
        c.still.clear();
        assert!(c.run().freeze.is_empty(), "a visible tab that may have changed stays");
        // 쓰지 않은 시간이 지난 탭은 앱이 뒤에 있어도 같은 규칙으로 내려간다
        c.s.freeze_after_ms = 40_000;
        assert_eq!(sorted(c.run().freeze), ["c", "d", "e"]);
        // 끄면 없다
        c.s.deep_freeze_ms = 0;
        assert!(!c.run().deep);
    }

    /// 바닥은 쉰 지 `recent_hold_ms`가 안 된 탭만 지킨다: 창이 여럿이면 오래 안 쓴 창의 직전 탭들이 크기와 상관없이 영영 살아 있었다.
    #[test]
    fn the_floor_only_protects_recently_used_tabs() {
        // b는 20초 전에 쉬었다. 유지 시간을 10초로 줄이면 b가 바닥에서 풀린다. 합 400+60+60+60 = 580 > 300
        let mut c = Case::new(five()).mb(&[("b", 400), ("c", 60), ("d", 60), ("e", 60)]);
        c.s.recent_hold_ms = 600_000;
        // 유지 시간 안(20초 < 10분)이면 400MB 탭이라도 바닥이라 살고 나머지가 내려간다(위 시험과 같다)
        assert_eq!(c.run().freeze, ["e", "d", "c"]);
        // 유지 시간이 지난 b는 바닥이 아니다: 예산을 넘으니 크고 오래 쉰 b부터 내려간다
        c.s.recent_hold_ms = 10_000;
        let p = c.run();
        assert_eq!(p.freeze, ["b"], "{p:?}");
        // 예산 안이면 유지 시간이 지났어도 아무것도 얼리지 않는다
        let mut fits = Case::new(five()).mb(&[("b", 50), ("c", 50), ("d", 50), ("e", 50)]);
        fits.s.recent_hold_ms = 10_000;
        assert!(fits.run().freeze.is_empty());
        // 0이면 시간 제한이 없다(옛 동작)
        c.s.recent_hold_ms = 0;
        assert_eq!(c.run().freeze, ["e", "d", "c"]);
        // 메모리를 모를 때도 같다: 유지 시간이 지난 b는 바닥 밖이다(활성 a만 지킨다)
        let mut unknown = Case::new(five());
        unknown.s.recent_hold_ms = 10_000;
        assert_eq!(sorted(unknown.run().freeze), ["b", "c", "d", "e"]);
    }

    /// 바닥이었다가 `recent_hold_ms`로 풀린 탭만 `released`에 든다(멈춘 미디어를 시간 제한 없이 지키는 탭): 바닥이 아닌 탭과 아직 바닥인 탭은 들지 않는다.
    #[test]
    fn only_a_floor_tab_released_by_the_hold_time_is_listed() {
        let mut c = Case::new(five());
        c.s.recent_hold_ms = 600_000;
        assert!(c.run().released.is_empty(), "b is still inside the hold time");
        c.s.recent_hold_ms = 10_000;
        let p = c.run();
        assert_eq!(sorted(p.released.iter().cloned().collect()), ["b"], "{p:?}");
        // 바닥이 아닌 탭(c·d·e)은 넣지 않는다: 그 탭들은 처음부터 한도 시간 규칙을 따른다
        c.s.live_recent = 0;
        assert!(c.run().released.is_empty());
    }

    /// 예산 안(합 40MB <= 300MB)이어도 쉰 지 `freeze_after_ms`가 지난 활성이 아닌 탭은 동결하고, 안 된 탭은 두며, 끄면(0) 예산으로만 동결한다.
    #[test]
    fn tabs_idle_past_freeze_after_are_frozen_even_when_the_budget_fits() {
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
        c.s.freeze_after_ms = 50_000; // c는 40초, d는 60초, e는 80초 쉬었다
        let p = c.run();
        assert_eq!(sorted(p.freeze.clone()), ["d", "e"], "{p:?}");
        assert!(!p.over);
        // 정확히 그 시간이 되면 대상이다
        c.s.freeze_after_ms = 40_000;
        assert_eq!(sorted(c.run().freeze), ["c", "d", "e"]);
        // 아직 아무도 그 시간에 못 미치면 없다
        c.s.freeze_after_ms = 100_000;
        assert!(c.run().freeze.is_empty());
        // 끄면 예산(여기서는 안)으로만 정한다
        c.s.freeze_after_ms = 0;
        assert!(c.run().freeze.is_empty());
        // 메모리를 몰라도, 예산이 0이어도 같다
        let mut unknown = Case::new(five());
        unknown.s.freeze_after_ms = 50_000;
        unknown.s.live_recent = 4;
        unknown.s.recent_hold_ms = 0;
        assert_eq!(sorted(unknown.run().freeze), ["d", "e"]);
        // 보이는 활성 탭은 아무리 오래 그대로여도 이 규칙으로는 얼리지 않는다
        let mut only = Case::new(vec![{
            let mut a = tab("a", 900);
            a.visible = true;
            a
        }]);
        only.s.freeze_after_ms = 1_000;
        assert!(only.run().freeze.is_empty());
    }

    /// 예산이 넘쳐 동결하는 중에도 시간 기준은 겹치지 않게 함께 동작한다: 한 탭이 두 번 들지 않는다.
    #[test]
    fn budget_and_time_freezes_work_in_parallel_without_duplicates() {
        // 합 60+400+60+60 = 580 > 300: 예산이 c를 고른다. 시간 기준(50초)은 d·e를 더한다
        let mut c = Case::new(five()).mb(&[("b", 60), ("c", 400), ("d", 60), ("e", 60)]);
        c.s.freeze_after_ms = 50_000;
        let p = c.run();
        assert_eq!(p.freeze, ["c", "d", "e"]);
        // 예산이 고른 c(40초)도 시간 기준에 닿으면 한 번만 든다
        c.s.freeze_after_ms = 40_000;
        let p = c.run();
        assert_eq!(p.freeze, ["c", "d", "e"], "{p:?}");
    }

    /// 바닥(직전 탭)은 `recent_hold_ms` 안이어도 `freeze_after_ms`가 지나면 풀린다. 그러지 않으면 바닥이 영영 살아 있다.
    #[test]
    fn the_floor_is_released_once_freeze_after_has_passed() {
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
        c.s.recent_hold_ms = 600_000;
        c.s.live_recent = 1;
        c.s.freeze_after_ms = 600_000;
        // b는 20초만 쉬었다: 바닥으로 산다
        assert!(c.run().freeze.is_empty());
        c.s.freeze_after_ms = 15_000;
        let p = c.run();
        assert_eq!(sorted(p.freeze.clone()), ["b", "c", "d", "e"], "{p:?}");
        // 바닥이었다가 풀린 탭이라 멈춘 미디어를 시간 제한 없이 지킨다
        assert_eq!(sorted(p.released.iter().cloned().collect()), ["b"]);
        // 바닥이 시간 제한 없음(`recent_hold_ms = 0`)이어도 마찬가지다
        c.s.recent_hold_ms = 0;
        assert_eq!(sorted(c.run().freeze), ["b", "c", "d", "e"]);
        // 끄면 바닥은 다시 지켜진다
        c.s.freeze_after_ms = 0;
        assert!(c.run().freeze.is_empty());
    }

    /// 시간 기준 동결도 기존 건너뛰기 조건을 모두 따른다: 소리·고정·라이브 앱·재우지 않을 도메인·에이전트 사용 중·되살림 직후·유예.
    /// (입력하다 만 폼·미디어 같은 캡처 시점의 가드는 동결 흐름이 계획과 상관없이 그대로 적용한다.)
    #[test]
    fn freeze_after_still_obeys_every_skip_rule() {
        let make = || {
            let mut c = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
            c.s.freeze_after_ms = 15_000; // b(20초)도 지났다
            c.s.recent_hold_ms = 600_000;
            c
        };
        assert_eq!(sorted(make().run().freeze), ["b", "c", "d", "e"], "baseline");
        // 소리 나는 탭
        let mut c = make();
        c.tabs[1].audible = true;
        assert_eq!(sorted(c.run().freeze), ["c", "d", "e"]);
        // 카메라·마이크·화면 공유
        let mut c = make();
        c.tabs[2].capturing = true;
        assert_eq!(sorted(c.run().freeze), ["b", "d", "e"]);
        // 고정 탭
        let mut c = make();
        c.tabs[3].pinned = true;
        assert_eq!(sorted(c.run().freeze), ["b", "c", "e"]);
        // 알아낸 라이브 앱·메신저
        let mut c = make();
        c.tabs[4].live_app = true;
        assert_eq!(sorted(c.run().freeze), ["b", "c", "d"]);
        // 재우지 않을 도메인
        let mut c = make();
        c.s.never_freeze = vec!["c.com".into()];
        assert_eq!(sorted(c.run().freeze), ["b", "d", "e"]);
        // 에이전트 사용 중이거나 방금 실패해 쉬는 탭(held)
        let mut c = make();
        c.held.insert("d".into());
        assert_eq!(sorted(c.run().freeze), ["b", "c", "e"]);
        // 방금 되살린 탭(no_refreeze_ms)
        let mut c = make();
        c.revived.insert("b".into(), NOW - 60_000);
        assert_eq!(sorted(c.run().freeze), ["c", "d", "e"]);
        c.revived.insert("b".into(), NOW - 400_000);
        assert_eq!(sorted(c.run().freeze), ["b", "c", "d", "e"]);
        // 유예(grace)가 안 지난 탭은 시간 기준이 지났어도 둔다
        let mut c = make();
        c.s.freeze_after_ms = 5_000;
        c.s.grace_ms = 45_000;
        assert_eq!(sorted(c.run().freeze), ["d", "e"]);
        // 로딩 중·붙지 않은 탭·주소가 http가 아닌 탭
        let mut c = make();
        c.tabs[1].loading = true;
        c.tabs[2].attached = false;
        c.tabs[3].url = "chrome://version/".into();
        assert_eq!(sorted(c.run().freeze), ["e"]);
    }

    /// "이 탭 재우지 않기"를 켠 탭(`keep`)은 어떤 동결 경로로도 계획에 들지 않는다: 예산을 넘어 크고 오래 쉬었어도(예산), 쉰 시간이 지났어도(시간),
    /// 메모리를 몰라도(바닥 밖), 앱이 오래 뒤에 있어 보이는 탭까지 얼릴 때(deep)도. 같은 조건의 다른 탭은 그대로 계획에 든다.
    #[test]
    fn a_kept_tab_is_never_planned_by_any_freeze_route() {
        // 예산: 합 60+400+60+60 = 580 > 300에서 c(400MB)가 먼저 나갈 차례다
        let mut c = Case::new(five()).mb(&[("b", 60), ("c", 400), ("d", 60), ("e", 60)]);
        assert_eq!(c.run().freeze, ["c"], "baseline");
        c.tabs[2].keep = true;
        let p = c.run();
        assert!(!p.freeze.contains(&"c".to_string()), "budget route: {p:?}");
        assert!(p.over, "the kept tab still counts toward the budget: {p:?}");
        // 시간: 쉰 지 50초가 지난 d(60초)·e(80초)가 나갈 차례인데, d가 keep이면 e만 나간다
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
        c.s.freeze_after_ms = 50_000;
        assert_eq!(sorted(c.run().freeze), ["d", "e"], "baseline");
        c.tabs[3].keep = true;
        assert_eq!(sorted(c.run().freeze), ["e"], "timer route");
        // 메모리를 모를 때: 바닥 밖의 c·d·e 가운데 keep인 탭만 빠진다
        let mut c = Case::new(five());
        assert_eq!(sorted(c.run().freeze), ["c", "d", "e"], "baseline");
        c.tabs[4].keep = true;
        assert_eq!(sorted(c.run().freeze), ["c", "d"], "no-measure route");
        // 앱이 오래 뒤에 있을 때: 보이는 탭(a)이 keep이면 화면이 그대로여도 얼리지 않고, 바닥·되살림 창도 keep을 풀지 못한다
        let mut c = Case::new(five()).mb(&[("b", 10), ("c", 10), ("d", 10), ("e", 10)]);
        c.s.freeze_after_ms = 10_000;
        c.s.deep_freeze_ms = 300_000;
        c.inactive_since = Some(NOW - 300_000);
        c.still.insert("a".into());
        assert_eq!(sorted(c.run().freeze), ["a", "b", "c", "d", "e"], "baseline");
        c.tabs[0].keep = true;
        c.tabs[1].keep = true;
        let p = c.run();
        assert!(p.deep);
        assert_eq!(sorted(p.freeze), ["c", "d", "e"], "deep route");
    }

    /// 사이트 목록(`never_freeze`)에 든 사이트의 탭도 같은 모든 경로에서 빠진다. "이 사이트 재우지 않기"가 목록에 더하는 것이 바로 이 규칙이다.
    #[test]
    fn a_site_on_the_never_list_is_never_planned_by_any_freeze_route() {
        let mut c = Case::new(five()).mb(&[("b", 60), ("c", 400), ("d", 60), ("e", 60)]);
        c.s.never_freeze = vec!["c.com".into()];
        assert!(!c.run().freeze.contains(&"c".to_string()), "budget route");
        c.s.freeze_after_ms = 50_000;
        assert!(!c.run().freeze.contains(&"c".to_string()), "timer route");
        c.s.freeze_after_ms = 10_000;
        c.s.deep_freeze_ms = 300_000;
        c.inactive_since = Some(NOW - 300_000);
        c.s.never_freeze = vec!["c.com".into(), "a.com".into()];
        c.still.insert("a".into());
        let p = c.run();
        assert!(p.deep);
        assert_eq!(sorted(p.freeze), ["b", "d", "e"], "deep route");
    }

    /// 편집기(알려진 편집기 주소의 b, 화면 대부분이 캔버스로 드러난 c)는 예산·쓰지 않은 시간·앱을 오래 떠남의 어느 경로로도 계획에 들지 않고,
    /// 예산 합에도 들지 않는다. 옆의 보통 탭은 그대로 사본이 된다. 강한 메모리 절약 모드에서는 숨겨진 채 30분 넘게 쉰 편집기만 얼릴 수 있고,
    /// 앱을 떠난 동안 보던 편집기는 그때도 얼리지 않는다.
    #[test]
    fn editors_are_left_out_of_every_automatic_route_and_of_the_budget_sum() {
        let mut v = five();
        v[1].url = "https://docs.google.com/spreadsheets/d/1abc/edit#gid=0".into();
        let mk = |v: Vec<Tab>| {
            let mut c = Case::new(v).mb(&[("b", 400), ("c", 400), ("d", 300), ("e", 10)]);
            c.canvas.insert("c".into());
            c.s.live_recent = 0;
            c
        };
        // 예산: 편집기의 800MB는 합에 들지 않는다. 합 310 > 300이라 보통 탭 d만 내려간다
        let mut c = mk(v.clone());
        let p = c.run();
        assert_eq!((p.freeze, p.live_bytes), (vec!["d".to_string()], Some(310 * MB)));
        // 쓰지 않은 시간: 넷 다 지났어도 보통 탭만
        c.s.freeze_after_ms = 15_000;
        assert_eq!(sorted(c.run().freeze), ["d", "e"]);
        // 앱을 오래 떠남: 화면이 그대로인 보던 탭 a가 편집기면 얼리지 않는다. 다른 창의 보통 보던 탭 x는 보이는 채로 얼린다
        let mut w = v.clone();
        w[0].url = "https://www.figma.com/design/abc/File".into();
        let mut x = tab("x", 0);
        (x.visible, x.window_id) = (true, 7);
        w.push(x);
        let mut c = mk(w);
        (c.s.deep_freeze_ms, c.inactive_since) = (300_000, Some(NOW - 300_000));
        c.still.extend(["a".to_string(), "x".to_string()]);
        let p = c.run();
        assert!(p.deep && !p.freeze.contains(&"a".to_string()) && p.visible_ok.contains("x"), "{p:?}");
        // 강한 메모리 절약 모드: 숨겨진 채 31분 쉰 편집기 b는 얼릴 수 있고 이제 합에도 든다. 40초 쉰 c와 보던 편집기 a는 그대로 둔다
        c.s.strong_memory_saving = true;
        c.tabs[1].last_active = NOW - 31 * 60_000;
        let p = c.run();
        assert!(p.freeze.contains(&"b".to_string()) && !p.freeze.contains(&"c".to_string()) && !p.freeze.contains(&"a".to_string()), "{p:?}");
        assert_eq!(p.live_bytes, Some(710 * MB));
    }

    /// 기본 바닥은 창마다 최근 탭 셋이다: 보던 a에서 b·c·d를 오간 뒤에도 셋은 크기·예산과 상관없이 살아 있고, 그 앞의 e만 바닥 밖이다.
    #[test]
    fn the_default_floor_keeps_the_last_three_tabs_of_a_window() {
        let mut c = Case::new(five()).mb(&[("b", 400), ("c", 400), ("d", 400), ("e", 10)]);
        c.s = Settings { budget_settle_ms: 0, ..Settings::default() };
        assert_eq!(c.run().freeze, ["e"]);
    }

    #[test]
    fn frozen_tabs_neither_count_nor_take_slots() {
        let mut v = five();
        v[1].url = format!("{B}x?u=https%3A%2F%2Fb.com%2F");
        let p = Case::new(v).mb(&[("b", 900), ("c", 100), ("d", 100), ("e", 100)]).run();
        // b는 이미 동결: c가 바닥, d·e 합 200 <= 300
        assert!(p.freeze.is_empty(), "{p:?}");
        assert_eq!(p.live_bytes, Some(300 * MB));
    }
}
