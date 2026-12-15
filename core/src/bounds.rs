//! 창의 위치·크기·상태 저장과 복원. 크로미움은 `Browser.getWindowBounds`로 창 위치와 상태(`normal`·`maximized`·`fullscreen`·`minimized`)를 알려 주고
//! `Browser.setWindowBounds`로(새 창은 `Target.createTarget`의 `left`·`top`·`width`·`height`로) 맞출 수 있다.
//! 저장한 자리는 지금 연결된 화면 안으로 끌어들여 쓴다: 모니터를 뺀 뒤에 켜면 창이 화면 밖에 걸리지 않는다.
use crate::controller::Inner;
use crate::session::SavedBounds;
use serde_json::{Value, json};

/// 화면(또는 화면 작업 영역) 하나. 크롬 화면 좌표(왼쪽 위가 원점, 아래로 +).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i64,
    pub top: i64,
    pub width: i64,
    pub height: i64,
}

impl Rect {
    fn right(&self) -> i64 {
        self.left + self.width
    }
    fn bottom(&self) -> i64 {
        self.top + self.height
    }
    fn overlap(&self, o: &Rect) -> i64 {
        let w = (self.right().min(o.right()) - self.left.max(o.left)).max(0);
        let h = (self.bottom().min(o.bottom()) - self.top.max(o.top)).max(0);
        w * h
    }
}

/// 지금 연결된 화면들을 알려 주는 곳(제품 껍데기가 넣는다). 첫 화면이 주 화면이다. 모르면 빈 목록.
pub trait ScreenSource: Send + Sync {
    fn displays(&self) -> Vec<Rect>;
}

/// 화면 위쪽에서 창을 띄우지 않는 높이(메뉴 막대). 타이틀 막대가 메뉴 막대에 가리지 않게 한다.
const TOP_INSET: i64 = 25;
/// 이보다 작은 창은 저장도 복원도 하지 않는다(숨겨진 보조 창, 읽다 만 값).
const MIN_SIZE: i64 = 200;

/// 저장한 창 자리를 화면 안으로 끌어들인다. 가장 많이 겹치는 화면을 고르고(어느 화면과도 겹치지 않으면 주 화면), 그 화면보다 크면 줄이고,
/// 화면 밖으로 나간 만큼 밀어 넣는다. 화면 목록을 모르면 저장한 값을 그대로 쓴다.
pub fn fit(saved: Rect, displays: &[Rect]) -> Rect {
    let Some(best) = display_of(saved, displays) else { return saved };
    let width = saved.width.min(best.width).max(MIN_SIZE.min(best.width));
    let height = saved.height.min(best.height - TOP_INSET).max(MIN_SIZE.min(best.height - TOP_INSET));
    let left = saved.left.clamp(best.left, (best.right() - width).max(best.left));
    let top = saved.top.clamp(best.top + TOP_INSET, (best.bottom() - height).max(best.top + TOP_INSET));
    Rect { left, top, width, height }
}

/// 이 자리가 속한 화면: 가장 많이 겹치는 화면, 어느 화면과도 겹치지 않으면 주 화면. 화면 목록을 모르면 None.
fn display_of(r: Rect, displays: &[Rect]) -> Option<&Rect> {
    let primary = displays.first()?;
    Some(displays.iter().max_by_key(|d| d.overlap(&r)).filter(|d| d.overlap(&r) > 0).unwrap_or(primary))
}

/// 창이 이미 맞추려는 상태(최대화·전체 화면)로, 맞추려는 자리(`rect`, 보통 크기의 자리)가 있는 화면에 있는가. 그렇다면 보통 크기로 풀었다가 다시 들어갈 까닭이 없다.
/// 상태가 다르거나, 다른 화면에 있거나(다른 화면에서 전체 화면인 창을 가져다 쓴다), 보통 상태로 맞추거나, 지금 상태를 모르면 아니다(맞춘다).
/// 화면 목록을 모르면 지금 창(그 상태의 화면 전체)이 맞추려는 자리와 겹칠 때만 같은 화면으로 본다.
fn already_in(now: Option<&SavedBounds>, rect: Rect, state: Option<&str>, displays: &[Rect]) -> bool {
    let (Some(n), Some(s)) = (now, state) else { return false };
    if n.state != s {
        return false;
    }
    let current = Rect { left: n.left, top: n.top, width: n.width, height: n.height };
    match (display_of(current, displays), display_of(rect, displays)) {
        (Some(a), Some(b)) => a == b,
        _ => current.overlap(&rect) > 0,
    }
}

fn parse(v: &Value) -> Option<SavedBounds> {
    let b = v.get("bounds")?;
    let g = |k: &str| b.get(k).and_then(Value::as_i64);
    let state = b.get("windowState").and_then(Value::as_str).unwrap_or("normal").to_string();
    Some(SavedBounds { left: g("left")?, top: g("top")?, width: g("width")?, height: g("height")?, state })
}

impl Inner {
    /// 세션에 적히는 탭이 있는 창들의 위치·크기를 읽어 둔다(주기 작업). 최소화한 창은 최소화 직전에 알던 자리를 그대로 둔다.
    pub(crate) async fn refresh_bounds(&self) {
        let windows: Vec<i64> = {
            let st = self.st.lock().unwrap();
            let mut w: Vec<i64> = st.tabs.list().iter().filter(|t| t.window_id != 0 && !st.private.contains(&t.id)).map(|t| t.window_id).collect();
            w.sort_unstable();
            w.dedup();
            w
        };
        for w in &windows {
            let Ok(r) = self.cdp.browser("Browser.getWindowBounds", json!({ "windowId": w })).await else { continue };
            let Some(b) = parse(&r) else { continue };
            if b.state == "minimized" || b.width < MIN_SIZE || b.height < MIN_SIZE {
                continue;
            }
            self.st.lock().unwrap().win_bounds.insert(*w, b);
        }
        self.st.lock().unwrap().win_bounds.retain(|w, _| windows.contains(w));
    }

    /// 새 창을 만들 때 쓸 자리(`Target.createTarget`의 매개변수). 보통 상태가 아니면(최대화·전체 화면) 크기는 정하지 않고 자리만 쓸 수 있는 값이 없다.
    pub(crate) fn create_params(&self, b: &SavedBounds) -> Option<(Rect, Option<&'static str>)> {
        if b.width < MIN_SIZE || b.height < MIN_SIZE {
            return None;
        }
        let displays = self.screens.read().unwrap().as_ref().map(|s| s.displays()).unwrap_or_default();
        let rect = fit(Rect { left: b.left, top: b.top, width: b.width, height: b.height }, &displays);
        let state = match b.state.as_str() {
            "maximized" => Some("maximized"),
            "fullscreen" => Some("fullscreen"),
            _ => None,
        };
        Some((rect, state))
    }

    /// 이미 열려 있는 창(시작 창)을 저장한 자리로 옮긴다.
    pub(crate) async fn place_window(&self, target: &str, b: &SavedBounds) {
        let Some((rect, state)) = self.create_params(b) else { return };
        let w = match self.cdp.browser("Browser.getWindowForTarget", json!({ "targetId": target })).await {
            Ok(w) => w,
            Err(e) => {
                crate::trace::log(format!("session restore: no window for tab {target} to place ({e})"));
                return;
            }
        };
        let Some(wid) = w.get("windowId").and_then(Value::as_i64) else { return };
        self.apply_bounds(wid, rect, state).await;
    }

    /// 창 번호로 자리와 상태를 적용한다. 최대화·전체 화면은 먼저 보통 크기로 맞춰 두어, 창 상태를 풀면 저장해 둔 크기로 돌아오게 한다.
    pub(crate) async fn apply_bounds(&self, window: i64, rect: Rect, state: Option<&str>) {
        // 이미 저장한 화면에서 그 상태(최대화·전체 화면)인 창은 건드리지 않는다: 보통 크기로 풀었다가 다시 들어가는 것이 그대로 보인다.
        // 복원은 시작 창을 보이기 전에 한 번 맞추고, 끝에서 두 번 더 맞춘다. 보통 크기는 처음 맞출 때 상태보다 먼저 정해 두었다.
        // 다른 화면에서 그 상태인 창은 전처럼 보통 크기로 저장한 자리에 옮긴 뒤 상태를 맞춘다
        if state.is_some() {
            let now = self.cdp.browser("Browser.getWindowBounds", json!({ "windowId": window })).await.ok().and_then(|r| parse(&r));
            let displays = self.screens.read().unwrap().as_ref().map(|s| s.displays()).unwrap_or_default();
            if already_in(now.as_ref(), rect, state, &displays) {
                return;
            }
        }
        let bounds = json!({ "left": rect.left, "top": rect.top, "width": rect.width, "height": rect.height, "windowState": "normal" });
        // 막 열린 창은 크로미움이 처음 자리를 잡는 동안 값을 덮어쓸 수 있다: 읽어 보고 다르면 몇 번 다시 맞춘다
        for attempt in 0..4 {
            let _ = self.cdp.browser("Browser.setWindowBounds", json!({ "windowId": window, "bounds": bounds })).await;
            tokio::time::sleep(std::time::Duration::from_millis(if attempt == 0 { 150 } else { 300 })).await;
            let now = self.cdp.browser("Browser.getWindowBounds", json!({ "windowId": window })).await.ok().and_then(|r| parse(&r));
            if now.as_ref().is_none_or(|n| (n.left - rect.left).abs() <= 2 && (n.top - rect.top).abs() <= 2 && (n.width - rect.width).abs() <= 2 && (n.height - rect.height).abs() <= 2) {
                break;
            }
            crate::trace::log(format!("session restore: window {window} was not at its saved place yet (wanted {rect:?}, has {now:?}, try {attempt})"));
        }
        if let Some(s) = state {
            let _ = self.cdp.browser("Browser.setWindowBounds", json!({ "windowId": window, "bounds": { "windowState": s } })).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: Rect = Rect { left: 0, top: 0, width: 1600, height: 1000 };
    const SIDE: Rect = Rect { left: 1600, top: 0, width: 1200, height: 800 };

    fn r(left: i64, top: i64, width: i64, height: i64) -> Rect {
        Rect { left, top, width, height }
    }

    #[test]
    fn a_window_inside_a_screen_stays_where_it_was() {
        assert_eq!(fit(r(100, 120, 900, 600), &[MAIN]), r(100, 120, 900, 600));
        assert_eq!(fit(r(1700, 50, 800, 600), &[MAIN, SIDE]), r(1700, 50, 800, 600), "a window on the second screen stays there");
    }

    #[test]
    fn a_window_on_a_missing_screen_moves_to_the_main_screen() {
        // 두 번째 화면이 사라졌다: 그 화면에 있던 창이 주 화면 안으로 들어온다
        let got = fit(r(1700, 50, 800, 600), &[MAIN]);
        assert_eq!(got, r(800, 50, 800, 600));
        let got = fit(r(5000, 4000, 800, 600), &[MAIN]);
        assert_eq!(got, r(800, 400, 800, 600));
    }

    #[test]
    fn a_window_larger_than_the_screen_shrinks_and_never_hides_its_title_bar() {
        assert_eq!(fit(r(-300, -200, 2400, 1500), &[MAIN]), r(0, TOP_INSET, 1600, 1000 - TOP_INSET));
        // 위로 밀려 나간 창은 메뉴 막대 아래로 내려온다
        assert_eq!(fit(r(10, -50, 800, 600), &[MAIN]).top, TOP_INSET);
    }

    #[test]
    fn with_no_screen_list_the_saved_place_is_used() {
        assert_eq!(fit(r(10, 20, 800, 600), &[]), r(10, 20, 800, 600));
    }

    #[test]
    fn the_screen_with_the_most_overlap_wins() {
        // 두 화면에 걸친 창은 더 많이 걸친 화면으로 모은다
        let got = fit(r(1500, 100, 800, 500), &[MAIN, SIDE]);
        assert_eq!(got, r(1600, 100, 800, 500));
    }

    #[test]
    fn bounds_parse_from_the_devtools_answer() {
        let v = json!({ "bounds": { "left": 10, "top": 20, "width": 900, "height": 700, "windowState": "maximized" } });
        assert_eq!(parse(&v), Some(SavedBounds { left: 10, top: 20, width: 900, height: 700, state: "maximized".into() }));
        assert_eq!(parse(&json!({ "bounds": { "left": 1 } })), None);
    }

    #[test]
    fn a_window_already_in_the_wanted_state_is_not_taken_out_and_back_in() {
        // 주 화면 전체를 차지한 창(전체 화면·최대화)
        let b = |state: &str| SavedBounds { left: 0, top: 0, width: 1600, height: 1000, state: state.into() };
        let saved = r(100, 120, 900, 700);
        let screens = [MAIN, SIDE];
        // 시작 창을 보이기 전에 전체 화면으로 맞췄다: 복원 끝에서 다시 맞출 때 보통 크기로 풀었다가 다시 들어가지 않는다
        assert!(already_in(Some(&b("fullscreen")), saved, Some("fullscreen"), &screens));
        assert!(already_in(Some(&b("maximized")), saved, Some("maximized"), &screens));
        // 아직 그 상태가 아니거나, 지금 상태를 모르거나, 보통 상태로 맞추는 것이면 맞춘다
        assert!(!already_in(Some(&b("normal")), saved, Some("fullscreen"), &screens));
        assert!(!already_in(Some(&b("maximized")), saved, Some("fullscreen"), &screens));
        assert!(!already_in(None, saved, Some("fullscreen"), &screens));
        assert!(!already_in(Some(&b("normal")), saved, None, &screens));
    }

    #[test]
    fn a_window_in_the_wanted_state_on_another_screen_is_still_moved() {
        // 주 화면에서 전체 화면인 창을, 두 번째 화면에서 전체 화면으로 저장한 창으로 쓴다: 두 번째 화면으로 옮긴다
        let on_main = SavedBounds { left: 0, top: 0, width: 1600, height: 1000, state: "fullscreen".into() };
        let saved_on_side = r(1700, 50, 800, 600);
        assert!(!already_in(Some(&on_main), saved_on_side, Some("fullscreen"), &[MAIN, SIDE]));
        // 두 번째 화면에서 최대화된 창(메뉴 막대 아래 작업 영역)은 그 화면에 저장한 창으로 쓰면 건드리지 않는다
        let maxed_on_side = SavedBounds { left: 1600, top: TOP_INSET, width: 1200, height: 800 - TOP_INSET, state: "maximized".into() };
        assert!(already_in(Some(&maxed_on_side), saved_on_side, Some("maximized"), &[MAIN, SIDE]));
        assert!(!already_in(Some(&maxed_on_side), r(100, 120, 900, 700), Some("maximized"), &[MAIN, SIDE]));
        // 화면 목록을 모르면 지금 창이 저장한 자리와 겹칠 때만 같은 화면으로 본다
        assert!(!already_in(Some(&on_main), saved_on_side, Some("fullscreen"), &[]));
        assert!(already_in(Some(&on_main), r(100, 120, 900, 700), Some("fullscreen"), &[]));
    }
}
