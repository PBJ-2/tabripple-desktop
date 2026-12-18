//! 핀 고정 상태. 크로미움은 페이지 대상이 아니라 탭 대상(`type: "tab"`)의 `embedderData.tabPinned`로 알려 준다.
//! 탭 대상과 페이지 대상은 id가 달라서, 주소가 같은 탭끼리 짝지어 맞춘다(제목은 두 대상이 서로 다르게 보고하는 때가 있어 쓰지 않는다).
use crate::controller::Inner;
use crate::tabs::TabTable;
use serde_json::{Value, json};

#[derive(Debug, PartialEq)]
pub(crate) struct Pin {
    pub url: String,
    pub pinned: bool,
    /// 탭 줄에서의 자리(`tabStripIndex`).
    pub index: Option<i64>,
}

/// `Target.getTargets` 결과에서 탭 대상만 뽑는다. `embedderData`가 없으면(탭 대상을 모르는 엔진) 빈 목록이다.
pub(crate) fn parse(infos: &[Value]) -> Vec<Pin> {
    infos
        .iter()
        .filter(|i| i.get("type").and_then(Value::as_str) == Some("tab"))
        .filter_map(|i| {
            let pinned = i.pointer("/embedderData/tabPinned")?.as_bool()?;
            let index = i.pointer("/embedderData/tabStripIndex").and_then(Value::as_i64);
            Some(Pin { url: i.get("url").and_then(Value::as_str).unwrap_or("").to_string(), pinned, index })
        })
        .collect()
}

/// 탭 줄 자리를 맞춘다. 주소가 같은 탭이 여럿이면 지금까지 알던 자리 순서(모르면 연 순서)대로 자리 번호를 나눠 준다.
/// 대상 수가 서로 어긋나면(이동 중) 그대로 둔다.
pub(crate) fn apply_strip(tabs: &mut TabTable, pins: &[Pin]) {
    let mut by_url: Vec<(String, Vec<String>)> = Vec::new();
    for t in tabs.list() {
        match by_url.iter_mut().find(|(u, _)| *u == t.url) {
            Some((_, ids)) => ids.push(t.id),
            None => by_url.push((t.url.clone(), vec![t.id])),
        }
    }
    for (url, mut ids) in by_url {
        let mut idx: Vec<i64> = pins.iter().filter(|p| p.url == url).filter_map(|p| p.index).collect();
        if idx.len() != ids.len() {
            continue;
        }
        idx.sort();
        ids.sort_by_key(|id| tabs.get(id).and_then(|t| t.strip).unwrap_or(i64::MAX));
        for (id, i) in ids.iter().zip(idx) {
            if let Some(t) = tabs.get_mut(id) {
                t.strip = Some(i);
            }
        }
    }
}

/// 짝이 있는 탭의 핀 상태를 맞춘다. 같은 주소의 탭이 여럿이고 하나라도 고정이면 모두 고정으로 본다
/// (동결을 덜 하는 쪽이 안전하다). 짝이 없는 탭(이동 중이라 주소가 엇갈리는 때 등)은 그대로 둔다.
pub(crate) fn apply(tabs: &mut TabTable, pins: &[Pin]) {
    for t in tabs.list() {
        let mut same = pins.iter().filter(|p| p.url == t.url).peekable();
        if same.peek().is_none() {
            continue;
        }
        let pinned = same.any(|p| p.pinned);
        if let Some(tab) = tabs.get_mut(&t.id) {
            tab.pinned = pinned;
        }
    }
}

/// 주기마다 창 소속을 다시 물을 탭: 탭 줄 자리가 바뀐 탭 전부와, 나머지는 돌아가며 `per_tick`개(끌어서 다른 창으로 옮긴 탭은 자리가 그대로일 수 있다).
/// `cursor`는 주기 사이에 이어진다.
pub(crate) fn windows_to_check(ids: &[String], changed: &[String], cursor: &mut usize, per_tick: usize) -> Vec<String> {
    let mut out: Vec<String> = changed.iter().filter(|c| ids.contains(c)).cloned().collect();
    if ids.is_empty() {
        return out;
    }
    let n = per_tick.min(ids.len());
    for k in 0..n {
        let id = &ids[(*cursor + k) % ids.len()];
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    *cursor = (*cursor + n) % ids.len();
    out
}

/// 한 주기에 돌아가며 창 소속을 묻는 탭 수.
const WINDOW_CHECKS_PER_TICK: usize = 3;

/// 이번에 창 소속을 물을 탭(`per_tick`개까지 돌아가며, 탭 줄 자리가 바뀐 탭은 모두). 창은 브라우저가 아는 것이라 렌더러가 없는 탭에도 물을 수 있다:
/// 세션이 붙은 탭과 크로미움이 렌더러를 버린 탭(`discard`), 창 번호를 아직 모르는 탭이 대상이다. 그렇지 않은 탭(막 열려 아직 붙지 않았다)의 확인은 버리지 않고 남겨 둔다.
/// 버려진 탭을 빼면 그 탭을 다른 창으로 옮겨도 낡은 창에 남은 채 세션에 저장된다.
pub(crate) fn pick_window_checks(st: &mut crate::controller::State, per_tick: usize) -> Vec<String> {
    let all: Vec<String> = st.tabs.list().into_iter().filter(|t| t.attached || t.window_id == 0 || st.discarded.contains(&t.id)).map(|t| t.id).collect();
    let changed: Vec<String> = st.window_check.drain().collect();
    for id in changed.iter().filter(|c| st.tabs.contains(c) && !all.contains(c)) {
        st.window_check.insert(id.clone());
    }
    let mut cursor = st.window_cursor;
    let ids = windows_to_check(&all, &changed, &mut cursor, per_tick);
    st.window_cursor = cursor;
    ids
}

impl Inner {
    /// 탭 대상 목록을 읽어 핀 상태를 갱신한다. 주기 작업이 동결 판단 전에 부른다. 탭 줄 자리가 바뀐 탭은 창 소속을 다시 묻도록 적어 둔다.
    pub(crate) async fn refresh_pins(&self) {
        let Ok(result) = self.cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "tab" }] })).await else { return };
        self.apply_pins(result.get("targetInfos").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default());
    }

    /// `refresh_pins`의 맞추기: 이미 읽은 대상 목록(`infos`, 탭이 아닌 대상이 섞여 있어도 된다)으로 한다.
    pub(crate) fn apply_pins(&self, infos: &[Value]) {
        let pins = parse(infos);
        let mut st = self.st.lock().unwrap();
        let before = st.tabs.list();
        apply(&mut st.tabs, &pins);
        apply_strip(&mut st.tabs, &pins);
        let mut edited = false;
        for old in before {
            let tab = st.tabs.get(&old.id).expect("pin refresh does not remove tabs");
            let moved = tab.strip != old.strip;
            edited |= (moved || tab.pinned != old.pinned) && crate::session::persists(&st, tab);
            if moved {
                st.window_check.insert(old.id);
            }
        }
        if edited {
            self.sync_edits.notify_one();
        }
    }

    /// 창 소속을 다시 맞춘다: 탭 줄 자리가 바뀐 탭과 돌아가며 몇 개. 사용자가 탭을 다른 창으로 끌어 옮기면 크로미움은 알려 주지 않아서다.
    pub(crate) async fn refresh_windows(&self) {
        self.refresh_windows_of(WINDOW_CHECKS_PER_TICK).await;
    }

    /// 창 소속을 모든 탭에 대해 다시 맞춘다(앱을 끝내려 할 때, 마지막 저장 전). 돌아가며 몇 개만 보면 끌어서 다른 창으로 옮긴 탭이 낡은 창에 남은 채 저장된다.
    /// 탭 줄 자리가 바뀐 탭을 알리는 `refresh_pins`가 끝난 뒤에 불러야 한다.
    pub(crate) async fn refresh_windows_all(&self) {
        self.refresh_windows_of(usize::MAX).await;
    }

    async fn refresh_windows_of(&self, per_tick: usize) {
        let ids = pick_window_checks(&mut self.st.lock().unwrap(), per_tick);
        futures_util::future::join_all(ids.iter().map(|id| self.update_window(id))).await;
    }

    /// 이 탭이 든 창(크로미움 창 번호). 묻지 못하면 None. 탭 표는 바꾸지 않는다.
    pub(crate) async fn window_for_target(&self, id: &str) -> Option<i64> {
        let w = self.cdp.browser("Browser.getWindowForTarget", json!({ "targetId": id })).await.ok()?;
        w.get("windowId").and_then(Value::as_i64)
    }

    /// 이 탭이 어느 창에 있는지 크로미움에 물어 맞춘다.
    pub(crate) async fn update_window(&self, id: &str) {
        let Some(wid) = self.window_for_target(id).await else { return };
        let mut st = self.st.lock().unwrap();
        if let Some(t) = st.tabs.get_mut(id) {
            if t.window_id != wid {
                // 처음 알아낸 창 번호(0 = 모름)는 옮겨 간 것이 아니다
                if t.window_id != 0 {
                    crate::trace::log(format!("tab {id} moved from window {} to {wid}", t.window_id));
                }
                t.window_id = wid;
                // 옮겨 간 창의 탭 줄 자리는 다음 갱신에서 새로 받는다
                t.strip = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs_with(list: &[(&str, &str)]) -> TabTable {
        let mut t = TabTable::default();
        for (id, url) in list {
            t.upsert(id, url, "", None, 0);
        }
        t
    }

    fn pin(url: &str, pinned: bool) -> Pin {
        Pin { url: url.into(), pinned, index: None }
    }

    fn at(url: &str, index: i64) -> Pin {
        Pin { url: url.into(), pinned: false, index: Some(index) }
    }

    #[test]
    fn strip_positions_follow_the_tab_targets_even_for_duplicate_urls() {
        let mut t = tabs_with(&[("1", "https://a.com/"), ("2", "https://b.com/"), ("3", "https://a.com/")]);
        apply_strip(&mut t, &[at("https://b.com/", 0), at("https://a.com/", 1), at("https://a.com/", 2)]);
        assert_eq!((t.get("2").unwrap().strip, t.get("1").unwrap().strip, t.get("3").unwrap().strip), (Some(0), Some(1), Some(2)));
        // 사용자가 끌어서 순서를 바꿔 같은 주소 탭의 자리 번호가 서로 바뀌어도 알던 순서를 지킨다
        apply_strip(&mut t, &[at("https://a.com/", 0), at("https://a.com/", 2), at("https://b.com/", 1)]);
        assert_eq!((t.get("1").unwrap().strip, t.get("2").unwrap().strip, t.get("3").unwrap().strip), (Some(0), Some(1), Some(2)));
        // 대상 수가 어긋나면 그대로
        apply_strip(&mut t, &[at("https://a.com/", 9)]);
        assert_eq!(t.get("1").unwrap().strip, Some(0));
    }

    #[test]
    fn parses_tab_targets_with_embedder_data_only() {
        let v = json!({ "targetInfos": [
            { "type": "tab", "title": "A", "url": "https://a.com/", "embedderData": { "tabPinned": true, "tabActive": false, "tabStripIndex": 0 } },
            { "type": "tab", "title": "B", "url": "https://b.com/", "embedderData": { "tabPinned": false } },
            { "type": "tab", "title": "no data", "url": "https://c.com/" },
            { "type": "page", "title": "A", "url": "https://a.com/", "embedderData": { "tabPinned": true } },
        ] });
        assert_eq!(parse(v["targetInfos"].as_array().unwrap()), vec![Pin { index: Some(0), ..pin("https://a.com/", true) }, pin("https://b.com/", false)]);
        assert!(parse(&[]).is_empty());
    }

    #[test]
    fn apply_sets_and_clears_pins_and_leaves_unmatched_tabs_alone() {
        let mut t = tabs_with(&[("1", "https://a.com/"), ("2", "https://b.com/"), ("3", "https://c.com/")]);
        t.get_mut("2").unwrap().pinned = true;
        t.get_mut("3").unwrap().pinned = true;
        apply(&mut t, &[pin("https://a.com/", true), pin("https://b.com/", false)]);
        assert!(t.get("1").unwrap().pinned);
        assert!(!t.get("2").unwrap().pinned);
        // 짝이 없으면 이전 값을 지킨다
        assert!(t.get("3").unwrap().pinned);
    }

    #[test]
    fn window_membership_is_rechecked_for_moved_tabs_and_in_rotation() {
        let ids: Vec<String> = ["a", "b", "c", "d", "e"].iter().map(|s| s.to_string()).collect();
        let mut cur = 0;
        // 자리가 바뀐 탭(d)은 바로, 나머지는 3개씩 돌아가며
        assert_eq!(windows_to_check(&ids, &["d".into()], &mut cur, 3), ["d", "a", "b", "c"]);
        assert_eq!(windows_to_check(&ids, &[], &mut cur, 3), ["d", "e", "a"]);
        assert_eq!(windows_to_check(&ids, &["gone".into()], &mut cur, 3), ["b", "c", "d"]);
        // 끝내기 직전에는 모든 탭을 본다(상한이 없는 값이어도 넘치지 않는다)
        let mut c3 = 4;
        assert_eq!(windows_to_check(&ids, &[], &mut c3, usize::MAX).len(), ids.len());
        // 탭이 적으면 한 번에 다
        let two: Vec<String> = vec!["x".into(), "y".into()];
        let mut c2 = 0;
        assert_eq!(windows_to_check(&two, &[], &mut c2, 3), ["x", "y"]);
        assert!(windows_to_check(&[], &[], &mut c2, 3).is_empty());
    }

    #[test]
    fn duplicates_count_as_pinned_if_any_is() {
        let mut t = tabs_with(&[("1", "https://a.com/"), ("2", "https://a.com/")]);
        apply(&mut t, &[pin("https://a.com/", false), pin("https://a.com/", true)]);
        assert!(t.get("1").unwrap().pinned && t.get("2").unwrap().pinned);
    }
}
