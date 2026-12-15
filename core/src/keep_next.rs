//! 다음에 열릴 탭의 복사본 렌더러를 살려 둔다.
//!
//! 버려진 동결 탭을 다시 보면 새 렌더러가 첫 화면을 그릴 때까지(130~190ms) 크로미움의 기본 흰색이 비친다. 복사본 문서나 배경색으로는 없앨 수 없고(시제품 실측),
//! 렌더러가 살아 있으면 없다(약 30MB). 크로미움에는 `tabripple://` 화면만 한 렌더러 프로세스를 나눠 쓰게 하는 길이 없다(CEF 156에 프로세스 모델 API가 없고,
//! 크로미움의 `--process-per-site`·`--renderer-process-limit`·`ProcessPerSiteUpToMainFrameThreshold`는 모든 사이트에 걸린다: 무거운 사이트 하나가 다른 탭을 막는다).
//! 그래서 창마다 활성 탭의 양옆 탭과 최근에 본 탭 둘은 버리지 않는다(`discard::discardable`).
//! 합계 한도(`Settings::keep_next_copies`)가 있고 메모리 예산을 넘으면 모두 풀어 평소처럼 버린다. 이미 버려진 탭이 후보가 되면 다시 불러와 살린다(`rewarm_next`).
use crate::controller::{Inner, State};
use crate::frozen_url;
use std::collections::HashSet;
use std::sync::Arc;

/// 이 탭 목록에서 다음에 열릴 가능성이 큰 순서: 창마다 보이는 탭의 오른쪽·왼쪽 탭, 이어서 최근에 본 탭 둘(보이는 탭 말고). 동결 복사본인 탭만, 합계 `cap`개까지.
/// 사용자의 세션이 아닌 탭(에이전트 작업공간의 탭과 그 탭이 연 탭, `session::kept_out`)은 세지 않는다: 에이전트가 쓰는 동안 앞으로 나와 보이는 탭이 되고
/// 최근에 본 탭이 되지만, 사용자가 다음에 열 탭이 아니다. 그 탭의 이웃도, 그 탭 자신도 후보가 아니고, 최근에 본 탭 둘은 그 탭을 건너뛰고 고른다.
fn likely_next(st: &State, base: &str, cap: usize) -> Vec<String> {
    let tabs: Vec<_> = st.tabs.list().into_iter().filter(|t| !crate::session::kept_out(st, t)).collect();
    let mut order: Vec<String> = Vec::new();
    for w in tabs.iter().filter(|t| t.visible) {
        let Some(i) = w.strip else { continue };
        for d in [1, -1] {
            if let Some(n) = tabs.iter().find(|t| t.window_id == w.window_id && t.strip == Some(i + d)) {
                order.push(n.id.clone());
            }
        }
    }
    order.extend(st.tabs.mru().iter().filter(|id| tabs.iter().any(|t| &t.id == *id && !t.visible)).take(2).cloned());
    let mut seen = HashSet::new();
    order
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .filter(|id| st.frozen.contains_key(id) && tabs.iter().any(|t| &t.id == id && !t.visible && frozen_url::is_frozen(base, &t.url)))
        .take(cap)
        .collect()
}

impl Inner {
    /// 다음에 열릴 가능성이 큰 동결 탭을 다시 꼽는다(탭을 보이게 할 때, 버릴 탭을 고르기 전, 버리라는 명령을 보내기 직전에 부른다). 잠금(`st`)을 쥔 채 부른다.
    /// 메모리 예산을 넘었으면 아무것도 꼽지 않는다(살려 두는 렌더러가 메모리를 더 쥐므로).
    pub(crate) fn refresh_keep_next(&self, st: &mut State) {
        let cap = self.settings().keep_next_copies;
        st.keep_next = if cap == 0 || st.last_plan.over { HashSet::new() } else { likely_next(st, self.base(), cap).into_iter().collect() };
    }

    /// 다음에 열릴 가능성이 큰데 이미 버려진 동결 탭은 다시 불러와 렌더러를 살린다(탭마다 한 번, 버려진 채로 있는 동안).
    pub(crate) async fn rewarm_next(self: &Arc<Self>) {
        let todo: Vec<String> = {
            let mut st = self.st.lock().unwrap();
            self.refresh_keep_next(&mut st);
            let st = &mut *st;
            st.rewarmed.retain(|id| st.discarded.contains(id));
            let mut picks: Vec<String> = st.keep_next.iter().filter(|id| st.discarded.contains(*id) && !st.waking.contains(*id) && !st.kicking.contains(*id) && !st.attaching.contains(*id)).cloned().collect();
            picks.retain(|id| st.rewarmed.insert(id.clone()));
            picks
        };
        for id in todo {
            crate::trace::log(format!("keep {id}: the tab is likely to be opened next; reloading it so a renderer is waiting"));
            self.reload_tab(&id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(st: &mut State, id: &str, window: i64, strip: i64, visible: bool) {
        st.tabs.upsert(id, "tabripple://frozen/x", id, None, 1);
        let t = st.tabs.get_mut(id).unwrap();
        t.window_id = window;
        t.strip = Some(strip);
        t.visible = visible;
        st.frozen.insert(id.into(), crate::controller::FrozenRt { copy: format!("c-{id}"), home: None, lazy: false, orig: None, mem: None, resume: None, seen: None });
    }

    const B: &str = "tabripple://frozen/";

    /// 활성 탭의 양옆과 최근에 본 탭 둘이 후보다. 활성 탭 자신과 다른 창의 이웃 아닌 탭은 아니다. 합계 한도가 있다.
    #[test]
    fn neighbours_and_the_last_viewed_are_the_likely_next_tabs() {
        let mut st = State::default();
        for i in 0..8 {
            tab(&mut st, &format!("t{i}"), 1, i, i == 4);
        }
        tab(&mut st, "w2", 2, 0, false);
        // 최근에 본 순서: t4(지금) → t0 → t7 → 나머지
        st.tabs.activate("t7", 10);
        st.tabs.activate("t0", 20);
        st.tabs.activate("t4", 30);
        let next = likely_next(&st, B, 10);
        assert_eq!(next, vec!["t5", "t3", "t0", "t7"], "the right and left tab, then the two viewed before");
        assert_eq!(likely_next(&st, B, 3), vec!["t5", "t3", "t0"], "capped");
        assert!(!next.contains(&"t4".to_string()) && !next.contains(&"w2".to_string()));
    }

    /// 에이전트 작업공간의 탭(`no_session`)과 그 탭이 연 탭은 보이는 탭이 되거나 최근에 본 탭이 돼도 후보를 차지하지 않는다:
    /// 그 탭의 이웃도, 그 탭 자신도 후보가 아니고, 최근에 본 탭 둘은 그 탭을 건너뛰고 사용자가 본 탭에서 고른다.
    #[test]
    fn agent_workspace_tabs_never_take_the_slots() {
        let mut st = State::default();
        // 사용자 창: u1(보임) u0 u2 u3 u4
        for i in 0..5 {
            tab(&mut st, &format!("u{i}"), 1, i, i == 1);
        }
        // 작업공간 창: w0 w1(에이전트가 쓰느라 보임) w2, 그리고 w1이 사용자 창 맨 끝에 연 팝업 p
        for i in 0..3 {
            tab(&mut st, &format!("w{i}"), 2, i, i == 1);
            st.no_session.insert(format!("w{i}"));
        }
        tab(&mut st, "p", 1, 5, false);
        st.tabs.get_mut("p").unwrap().opener = Some("w1".into());
        // 최근에 본 순서: w1(지금) → w2 → p → w0 → u4 → u3 → u1
        for (id, at) in [("u1", 5), ("u3", 10), ("u4", 20), ("w0", 30), ("p", 40), ("w2", 50), ("w1", 60)] {
            st.tabs.activate(id, at);
        }
        st.tabs.activate("u1", 70);
        st.tabs.activate("w1", 80);
        let next = likely_next(&st, B, 10);
        assert_eq!(next, vec!["u2", "u0", "u4", "u3"], "the user's neighbours, then the two tabs the user viewed last");
        for agent in ["w0", "w1", "w2", "p"] {
            assert!(!next.contains(&agent.to_string()), "{agent} is not the user's tab: {next:?}");
        }
        assert_eq!(likely_next(&st, B, 4), next, "with the default cap the agent tabs leave all four slots to the user");
    }

    /// 후보에서 복사본이 아닌 탭(살아 있는 페이지)과 닫힌 탭은 빠진다. 탭 줄 자리를 모르면 양옆은 없고 최근 탭만 남는다.
    #[test]
    fn only_frozen_copy_tabs_count_and_an_unknown_strip_position_leaves_the_viewed_ones() {
        let mut st = State::default();
        tab(&mut st, "a", 1, 0, false);
        tab(&mut st, "b", 1, 1, true);
        tab(&mut st, "c", 1, 2, false);
        st.tabs.upsert("live", "https://x.test/", "l", None, 1);
        let l = st.tabs.get_mut("live").unwrap();
        l.strip = Some(3);
        l.window_id = 1;
        assert_eq!(likely_next(&st, B, 4).len(), 2, "a and c; the live page next to c is not a copy");
        st.tabs.get_mut("b").unwrap().strip = None;
        st.tabs.activate("a", 5);
        st.tabs.activate("b", 6);
        let v = likely_next(&st, B, 4);
        assert!(v.contains(&"a".to_string()), "viewed tabs stay candidates without a strip position: {v:?}");
    }
}
