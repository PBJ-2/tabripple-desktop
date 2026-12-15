//! 렌더링 없는 이벤트 루프의 task 큐와 타이머.
//!
//! 근거: WHATWG HTML 8.1.7(타이머 초기화 단계: 중첩 수준 5 초과 시 4ms 하한, 같은 시각의 타이머는 만든 순서),
//! 8.1.7.3(이벤트 루프 처리 모델: task를 하나 고르고 실행한 뒤 microtask checkpoint). 렌더링 기회는 없다.
//!
//! JS 함수는 이 모듈이 모른다. JS 쪽 표(`id -> 콜백`)가 클로저를 쥐고, 여기서는 id와 시각만 관리한다.
//! 시계는 실제 시계와 가상 시계 둘이다. 가상 시계에서는 기다리는 대신 시각을 곧바로 건너뛰어 시험이 결정적이고 빠르다.
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::time::Instant;

pub enum Clock {
    Real { origin: Instant },
    Virtual { now_us: u64 },
}

impl Clock {
    pub fn real() -> Clock {
        Clock::Real { origin: Instant::now() }
    }

    pub fn virtual_time() -> Clock {
        Clock::Virtual { now_us: 0 }
    }

    pub fn now_us(&self) -> u64 {
        match self {
            Clock::Real { origin } => origin.elapsed().as_micros() as u64,
            Clock::Virtual { now_us } => *now_us,
        }
    }

    /// 가상 시계만 시각을 건너뛴다. 실제 시계는 호출자가 잠들어 기다린다.
    pub fn jump_to(&mut self, us: u64) {
        if let Clock::Virtual { now_us } = self {
            if us > *now_us {
                *now_us = us;
            }
        }
    }

    pub fn is_virtual(&self) -> bool {
        matches!(self, Clock::Virtual { .. })
    }
}

struct TimerRec {
    seq: u64,
    interval_us: Option<u64>,
    level: u32,
    /// 타이머 task 안에서 이어서 만든 타이머의 사슬 안 자리(고리): 타이머 task 밖에서 만들었으면 사슬의 처음이고, 타이머 task 안에서 만들었으면 그 task를 일으킨
    /// 타이머의 사슬을 잇는다.
    link: Link,
}

/// 스스로를 다시 거는 `setTimeout` 사슬에서 한 고리의 기록. 되풀이되는 사슬(상태 확인·재시도·애니메이션)인지는 이것으로 가른다.
#[derive(Clone, Copy, Debug)]
struct Link {
    /// 이 고리까지 간격이 앞 고리와 비슷한(±25%) 고리가 이어진 수(자신 포함, 처음 고리는 1).
    similar_run: u32,
    /// 이 고리의 지연(4ms 하한을 건 값, 마이크로초).
    delay_us: u64,
    /// 이 고리를 만든 때 사슬이 문서를 바꾸지 않고 1.5초를 넘게 이어졌는가: 그러면 지연이 들쭉날쭉해도 되풀이로 본다.
    long_quiet: bool,
    /// 이 타이머를 만든 task가 되풀이로 보는 타이머(`setInterval` 또는 되풀이로 보는 사슬의 고리)이고 문서를 바꾸기 전에 만들었는가: 상태 확인 타이머가
    /// 매 걸음 `setTimeout(...)`을 하나씩 거는 모양(npm의 100ms 간격 확인이 500ms 타이머를 거는 것)도 같은 되풀이다.
    inherited: bool,
    /// 사슬이 문서를 마지막으로 바꾼 것을 본 시각(사슬이 시작한 시각에서 출발한다)과 이 고리를 만들 때의 문서 변경 번호.
    quiet_from_us: u64,
    epoch: u64,
}

/// 간격이 이 만큼(앞 간격의 25%) 안으로 비슷하면 같은 간격이 되풀이된 것으로 본다.
const SIMILAR_PERCENT: u64 = 25;
/// 스스로를 다시 거는 `setTimeout` 사슬을 주기 타이머처럼 다루려면(`next_oneshot_due`가 세지 않으려면) 비슷한 간격의 고리가 이만큼 이어져야 한다.
/// 둘째 고리까지는 한 번짜리로 센다: 두 단계로 나눠 일하는 코드를 기다리고, 간격이 같은 세 번째 고리부터 되풀이되는 상태 확인으로 본다.
/// 간격이 한 걸음씩 늘거나 들쭉날쭉한 사슬(지연 로더, 백오프 재시도)은 길이와 상관없이 한 번짜리로 센다.
pub const REPEAT_SIMILAR_LINKS: u32 = 3;
/// 간격이 들쭉날쭉해도 문서를 바꾸지 않고 이만큼(마이크로초) 넘게 이어진 사슬은 되풀이로 본다.
pub const CHAIN_QUIET_PERIODIC_US: u64 = 1_500_000;

impl Link {
    /// 이 고리부터 사슬을 되풀이로 보는가.
    fn periodic(&self) -> bool {
        self.similar_run >= REPEAT_SIMILAR_LINKS || self.long_quiet || self.inherited
    }
}

/// `delay`가 앞 고리의 지연 `prev`와 ±25% 안인가.
fn similar(delay: u64, prev: u64) -> bool {
    delay.abs_diff(prev).saturating_mul(100) <= prev.saturating_mul(SIMILAR_PERCENT)
}

/// 다음에 실행할 task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Timer { id: u32 },
    /// JS가 `op_tl_task_post`로 넣은 task(popstate 같은 큐잉된 이벤트).
    Posted { id: u32 },
}

pub struct Sched {
    pub clock: Clock,
    heap: BinaryHeap<Reverse<(u64, u64, u32)>>,
    timers: HashMap<u32, TimerRec>,
    queue: VecDeque<(u64, u64, u32)>,
    next_id: u32,
    seq: u64,
    /// 지금 실행 중인 타이머 task의 중첩 수준(타이머가 아니면 0).
    pub level: u32,
    /// 지금 실행 중인 task가 타이머 task이면 그 타이머의 사슬 안 자리. 타이머 task 밖에서 만드는 타이머는 사슬을 새로 시작한다.
    running_chain: Option<Link>,
    /// 지금 실행 중인 타이머 task가 주기 타이머(`setInterval`)이거나 이미 되풀이로 보는 사슬의 고리인가.
    running_periodic: bool,
    /// 지금 실행 중인 task가 시작할 때의 문서 변경 번호.
    task_epoch: u64,
}

const NESTING_CLAMP_LEVEL: u32 = 5;
const NESTING_CLAMP_US: u64 = 4_000;

impl Sched {
    pub fn new(clock: Clock) -> Sched {
        Sched { clock, heap: BinaryHeap::new(), timers: HashMap::new(), queue: VecDeque::new(), next_id: 1, seq: 0, level: 0, running_chain: None, running_periodic: false, task_epoch: 0 }
    }

    pub fn pending_timers(&self) -> usize {
        self.timers.len()
    }

    pub fn pending_posted(&self) -> usize {
        self.queue.len()
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// 타이머를 만든다. 대기 타이머가 `max`에 이르렀으면 None(호출자가 한도 초과로 다룬다).
    /// 중첩 수준이 5를 넘으면 지연을 4ms 이상으로 올린다.
    pub fn add_timer(&mut self, delay_ms: f64, repeat: bool, max: usize) -> Option<u32> {
        self.add_timer_at(delay_ms, repeat, max, 0)
    }

    /// `add_timer`에 지금의 문서 변경 번호를 알려 준다: 사슬이 문서를 바꾸지 않고 얼마나 이어졌는지 따지는 데 쓴다.
    pub fn add_timer_at(&mut self, delay_ms: f64, repeat: bool, max: usize, doc_epoch: u64) -> Option<u32> {
        if self.timers.len() >= max {
            return None;
        }
        let level = self.level + 1;
        let mut us = if delay_ms.is_finite() && delay_ms > 0.0 { (delay_ms.min(2_147_483_647.0) * 1000.0) as u64 } else { 0 };
        // HTML 타이머 초기화 단계는 지금 실행 중인 task의 중첩 수준(올리기 전 값)이 5를 넘을 때 4ms 하한을 건다
        if self.level > NESTING_CLAMP_LEVEL && us < NESTING_CLAMP_US {
            us = NESTING_CLAMP_US;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let seq = self.next_seq();
        let now = self.clock.now_us();
        let due = now + us;
        // 사슬의 고리 기록: 타이머 task 안에서 만들었으면 그 task를 일으킨 타이머의 사슬을 잇는다
        let link = match self.running_chain {
            None => Link { similar_run: 1, delay_us: us, long_quiet: false, inherited: false, quiet_from_us: now, epoch: doc_epoch },
            Some(prev) => {
                // 사슬이 만든 것이든 아니든 그동안 문서가 바뀌었으면 "문서를 바꾸지 않은 시간"은 지금부터 다시 센다
                let quiet_from_us = if doc_epoch != prev.epoch { now } else { prev.quiet_from_us };
                Link {
                    similar_run: if similar(us, prev.delay_us) { prev.similar_run.saturating_add(1) } else { 1 },
                    delay_us: us,
                    long_quiet: now.saturating_sub(quiet_from_us) > CHAIN_QUIET_PERIODIC_US,
                    inherited: self.running_periodic && self.task_epoch == doc_epoch,
                    quiet_from_us,
                    epoch: doc_epoch,
                }
            }
        };
        self.timers.insert(id, TimerRec { seq, interval_us: repeat.then_some(us), level, link });
        self.heap.push(Reverse((due, seq, id)));
        Some(id)
    }

    pub fn clear_timer(&mut self, id: u32) {
        if self.timers.remove(&id).is_some() {
            self.compact_if_sparse();
        }
    }

    /// 지운 타이머의 힙 항목은 맨 앞에 올 때까지 남는다(느슨한 삭제). 먼 시각의 타이머를 만들었다 지우기를 되풀이하면
    /// 힙이 끝없이 자라므로, 죽은 항목이 산 항목보다 많아지면(작은 바탕값을 넘을 때만) 산 항목만 남기고 다시 짠다.
    /// 다시 짜는 값은 죽은 항목 수에 비례하므로 지우기 한 번당 이어서 따지면 상수 시간이다.
    fn compact_if_sparse(&mut self) {
        if self.heap.len() > self.timers.len() * 2 + 64 {
            let timers = &self.timers;
            let live: Vec<_> = self.heap.drain().filter(|&Reverse((_, seq, id))| timers.get(&id).is_some_and(|t| t.seq == seq)).collect();
            self.heap = BinaryHeap::from(live);
        }
    }

    /// 힙에 든 항목 수(산 것과 아직 치우지 않은 지운 것의 합). 지운 타이머가 쌓이지 않는지 시험이 확인한다.
    pub fn queue_len(&self) -> usize {
        self.heap.len()
    }

    pub fn post_task(&mut self, id: u32) {
        let seq = self.next_seq();
        let now = self.clock.now_us();
        self.queue.push_back((now, seq, id));
    }

    fn drop_dead_timers(&mut self) {
        while let Some(&Reverse((_, seq, id))) = self.heap.peek() {
            if self.timers.get(&id).is_some_and(|t| t.seq == seq) {
                return;
            }
            self.heap.pop();
        }
    }

    /// 가장 먼저 실행할 task와 그 시각(마이크로초). 아직 꺼내지 않는다.
    pub fn peek(&mut self) -> Option<(u64, Task)> {
        self.drop_dead_timers();
        let t = self.heap.peek().map(|&Reverse((due, seq, id))| (due, seq, Task::Timer { id }));
        let q = self.queue.front().map(|&(at, seq, id)| (at, seq, Task::Posted { id }));
        match (t, q) {
            (Some(a), Some(b)) => Some(if (a.0, a.1) <= (b.0, b.1) { (a.0, a.2) } else { (b.0, b.2) }),
            (Some(a), None) => Some((a.0, a.2)),
            (None, Some(b)) => Some((b.0, b.2)),
            (None, None) => None,
        }
    }

    /// 한 번만 도는 타이머(`setTimeout`) 가운데 가장 이른 도래 시각. 주기 타이머는 뺀다: 문서를 바꾸지 않는 상태 확인 타이머가 settle을 붙들지 않게 하는
    /// 조용한 창의 원칙(DESIGN 3.3)이다. 스스로를 다시 거는 `setTimeout` 사슬도 되풀이로 보이면 주기 타이머와 같으므로 뺀다
    /// (`setInterval` 대신 `setTimeout`으로 100ms마다 상태를 확인하는 코드가 읽기를 기한까지 늘리지 않게 한다). 되풀이로 보는 것은
    /// 비슷한 간격(±25%)의 고리가 `REPEAT_SIMILAR_LINKS`개 이어졌을 때와, 문서를 바꾸지 않고 `CHAIN_QUIET_PERIODIC_US`를 넘게 이어졌을 때다.
    /// 간격이 늘거나 들쭉날쭉한 짧은 사슬(지연 로더)은 한 번짜리로 세어 기다린다. 지운 타이머의 힙 항목은 세지 않는다.
    pub fn next_oneshot_due(&self) -> Option<u64> {
        self.heap
            .iter()
            .filter(|&&Reverse((_, seq, id))| self.timers.get(&id).is_some_and(|t| t.seq == seq && t.interval_us.is_none() && !t.link.periodic()))
            .map(|&Reverse((due, _, _))| due)
            .min()
    }

    /// `peek`로 본 task를 꺼내 실행 상태로 만든다. 한 번만 도는 타이머는 표에서 지우고, 주기 타이머는 남긴다.
    pub fn take(&mut self, task: Task) {
        self.take_at(task, 0);
    }

    /// `take`에 task가 시작할 때의 문서 변경 번호를 알려 준다: 이 task가 문서를 바꾸기 전에 만든 타이머인지 가르는 데 쓴다.
    pub fn take_at(&mut self, task: Task, doc_epoch: u64) {
        self.task_epoch = doc_epoch;
        match task {
            Task::Timer { id } => {
                self.heap.pop();
                let rec = self.timers.get(&id).expect("peeked timer is live");
                self.level = rec.level;
                self.running_chain = Some(rec.link);
                self.running_periodic = rec.interval_us.is_some() || rec.link.periodic();
                if rec.interval_us.is_none() {
                    self.timers.remove(&id);
                }
            }
            Task::Posted { .. } => {
                self.queue.pop_front();
                self.level = 0;
                self.running_chain = None;
                self.running_periodic = false;
            }
        }
    }

    /// 주기 타이머를 실행한 뒤 다시 건다(실행 중 `clearInterval`로 지워졌으면 아무 일도 없다).
    pub fn rearm_interval(&mut self, id: u32) {
        let seq = self.next_seq();
        let now = self.clock.now_us();
        let Some(rec) = self.timers.get_mut(&id) else { return };
        let Some(base) = rec.interval_us else { return };
        let us = if rec.level > NESTING_CLAMP_LEVEL { base.max(NESTING_CLAMP_US) } else { base };
        rec.level += 1;
        rec.seq = seq;
        self.heap.push(Reverse((now + us, seq, id)));
    }

    pub fn finish_task(&mut self) {
        self.level = 0;
        self.running_chain = None;
        self.running_periodic = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 도래한 타이머 하나를 실행하는 흉내: 꺼내고(`take`), 실행 중에 `during`이 새 타이머를 만들고, 끝낸다.
    fn run_next(s: &mut Sched, during: impl FnOnce(&mut Sched)) {
        let (at, task) = s.peek().expect("a pending task");
        s.clock.jump_to(at);
        s.take(task);
        during(s);
        s.finish_task();
    }

    #[test]
    fn a_timer_made_outside_a_timer_task_starts_a_new_chain() {
        let mut s = Sched::new(Clock::virtual_time());
        s.add_timer(100.0, false, 10).unwrap();
        s.add_timer(900.0, false, 10).unwrap();
        // 둘 다 사슬의 처음이라 한 번짜리 타이머로 센다
        assert_eq!(s.next_oneshot_due(), Some(100_000));
        run_next(&mut s, |_| {});
        assert_eq!(s.next_oneshot_due(), Some(900_000));
    }

    #[test]
    fn a_chain_of_similar_intervals_counts_its_first_two_links_and_stops_counting_from_the_third() {
        let mut s = Sched::new(Clock::virtual_time());
        s.add_timer(100.0, false, 10).unwrap();
        // 첫 고리 -> 실행하며 둘째를 만든다 -> 실행하며 셋째를 만든다
        run_next(&mut s, |s| {
            s.add_timer(100.0, false, 10).unwrap();
        });
        assert_eq!(s.next_oneshot_due(), Some(200_000), "the second link is still a one-shot timer");
        run_next(&mut s, |s| {
            s.add_timer(100.0, false, 10).unwrap();
        });
        assert_eq!(s.next_oneshot_due(), None, "the third link at the same interval is treated like an interval");
        // 사슬을 끊는 새 타이머(타이머 밖에서 만든다)는 다시 센다
        s.add_timer(50.0, false, 10).unwrap();
        assert_eq!(s.next_oneshot_due(), Some(250_000));
    }

    /// 50 -> 50 -> 300: 셋째 고리의 간격이 다르면 사슬은 되풀이가 아니다(지연 로더). 예전에는 길이 2부터 무조건 되풀이로 보았다.
    #[test]
    fn a_third_link_with_a_different_interval_is_still_a_one_shot_timer() {
        let mut s = Sched::new(Clock::virtual_time());
        s.add_timer(50.0, false, 10).unwrap();
        run_next(&mut s, |s| {
            s.add_timer(50.0, false, 10).unwrap();
        });
        run_next(&mut s, |s| {
            s.add_timer(300.0, false, 10).unwrap();
        });
        assert_eq!(s.next_oneshot_due(), Some(400_000), "300ms after two 50ms links is a new step, not a repeat");
    }

    /// 들쭉날쭉하거나 늘어나는 간격은 사슬이 길어도 한 번짜리로 센다. 간격의 ±25% 안이면 비슷한 것이다.
    #[test]
    fn growing_delays_stay_one_shot_and_the_similarity_band_is_25_percent_of_the_previous_interval() {
        let mut s = Sched::new(Clock::virtual_time());
        s.add_timer(10.0, false, 10).unwrap();
        for d in [20.0, 40.0, 80.0, 160.0] {
            run_next(&mut s, |s| {
                s.add_timer(d, false, 10).unwrap();
            });
            assert!(s.next_oneshot_due().is_some(), "delay {d} doubles the previous one, so the chain is not repeating");
        }
        // 비슷한 간격: 100 -> 125(+25%) -> 94(-25%)은 비슷하고, 100 -> 126(+26%)은 아니다
        for (ds, periodic) in [([100.0, 125.0, 94.0], true), ([100.0, 126.0, 160.0], false), ([100.0, 75.0, 57.0], true), ([100.0, 74.0, 74.0], false)] {
            let mut s = Sched::new(Clock::virtual_time());
            s.add_timer(ds[0], false, 10).unwrap();
            for d in &ds[1..] {
                run_next(&mut s, |s| {
                    s.add_timer(*d, false, 10).unwrap();
                });
            }
            assert_eq!(s.next_oneshot_due().is_none(), periodic, "{ds:?}");
        }
    }

    /// 상태 확인 타이머(`setInterval`)가 매 걸음 `setTimeout`을 하나씩 거는 모양(npm: 100ms 간격 확인이 500ms 타이머를 건다)은 그 타이머들도 되풀이다.
    /// 단 걸음이 문서를 바꾼 뒤에 건 타이머는 그 변화의 결과일 수 있어 한 번짜리로 센다.
    #[test]
    fn timers_made_by_an_unchanged_heartbeat_tick_count_as_periodic_but_not_after_the_tick_changed_the_document() {
        let tick = |epoch_at_start: u64, epoch_when_arming: u64| {
            let mut s = Sched::new(Clock::virtual_time());
            s.add_timer_at(100.0, true, 10, 5).unwrap();
            let (at, task) = s.peek().unwrap();
            s.clock.jump_to(at);
            s.take_at(task, epoch_at_start);
            s.add_timer_at(500.0, false, 10, epoch_when_arming).unwrap();
            s.finish_task();
            s.rearm_interval(1);
            s.next_oneshot_due()
        };
        assert_eq!(tick(5, 5), None, "a tick that changed nothing and armed a 500ms timer is a heartbeat");
        assert_eq!(tick(5, 6), Some(600_000), "a tick that changed the document before arming may be building content");
        // 되풀이가 아닌 부모가 만든 타이머는 물려받지 않는다
        let mut s = Sched::new(Clock::virtual_time());
        s.add_timer(100.0, false, 10).unwrap();
        run_next(&mut s, |s| {
            s.add_timer(500.0, false, 10).unwrap();
        });
        assert_eq!(s.next_oneshot_due(), Some(600_000));
    }

    /// 간격이 들쭉날쭉해도 문서를 바꾸지 않고 1.5초 넘게 이어진 사슬은 되풀이로 본다. 사슬이 문서를 바꾸면 그 시간은 다시 센다.
    #[test]
    fn a_chain_running_over_1500ms_without_changing_the_document_counts_as_periodic() {
        let backoff = |epochs: &[u64]| {
            let mut s = Sched::new(Clock::virtual_time());
            s.add_timer_at(100.0, false, 10, epochs[0]).unwrap();
            // 지연이 두 배씩 늘어난다: 100, 200, 400, 800, 1600
            for (i, d) in [200.0, 400.0, 800.0, 1600.0].into_iter().enumerate() {
                run_next(&mut s, |s| {
                    s.add_timer_at(d, false, 10, epochs[i + 1]).unwrap();
                });
            }
            s.next_oneshot_due().is_none()
        };
        // 100+200+400+800 = 1.5초가 지난 뒤 1600ms 고리를 만드는 시점: 1.5초를 "넘지" 않으므로 아직 한 번짜리이다
        assert!(!backoff(&[0, 0, 0, 0, 0]), "the loader has run exactly 1500ms, not over it");
        // 한 걸음 더 간 뒤에는 1.5초를 넘는다
        let mut s = Sched::new(Clock::virtual_time());
        s.add_timer_at(100.0, false, 10, 0).unwrap();
        for d in [200.0, 400.0, 800.0, 1600.0, 3200.0] {
            run_next(&mut s, |s| {
                s.add_timer_at(d, false, 10, 0).unwrap();
            });
        }
        assert_eq!(s.next_oneshot_due(), None, "over 1.5 s without touching the document");
        // 사슬이 중간에 문서를 바꾸면(번호가 달라진다) 다시 센다
        assert!(!backoff(&[0, 0, 0, 1, 1]), "a document change inside the chain restarts the quiet time");
    }

    #[test]
    fn a_posted_task_does_not_continue_a_chain() {
        let mut s = Sched::new(Clock::virtual_time());
        s.add_timer(10.0, false, 10).unwrap();
        run_next(&mut s, |s| {
            s.add_timer(10.0, false, 10).unwrap();
        });
        run_next(&mut s, |s| {
            s.add_timer(10.0, false, 10).unwrap();
        });
        assert_eq!(s.next_oneshot_due(), None);
        s.post_task(7);
        run_next(&mut s, |s| {
            // 게시된 task가 만든 타이머는 사슬의 처음이다
            s.add_timer(10.0, false, 10).unwrap();
        });
        assert!(s.next_oneshot_due().is_some());
    }
}
