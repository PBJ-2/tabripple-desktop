//! 사용자가 창을 쓴 순서: 창(NSWindow)이 주 창(main window)이 된 차례를 적어 둔다(맨 앞이 가장 최근).
//! 다른 앱에서 연 주소를 열 창(`openurl::pick_front`), 독 클릭으로 펼 최소화된 창(`windows::user_window_order`), 북마크·방문 기록 메뉴가 새 탭을 열 창
//! (`menufeeds::front_user_window`)은 모두 이 차례에서 가장 앞의 사용자 창을 고른다.
//!
//! 예전에는 탭 사용 순서(탭이 보이게 된 차례, `tabripple_core::focus`)의 맨 앞 사용자 탭이 든 창을 골랐다. 탭 사용 순서는 탭이 보이거나 가려질 때만 바뀌므로
//! 창 두 개가 모두 화면에 보이면(나란히 두거나 다른 화면에 두면) 다른 창을 눌러 써도 순서가 바뀌지 않아, 다른 앱에서 연 링크가 늘 같은 창에 열렸다.
//!
//! 규칙:
//! - 앱이 켜진 뒤 주 창이 된 적이 있는 창이 그렇지 않은 창보다 앞이고, 그 안에서는 마지막으로 주 창이 된 때가 늦은 창이 앞이다.
//! - 다른 앱을 쓰는 중(이 앱이 뒤에 있다)이면 이 앱에서 마지막으로 주 창이었던 창이 맨 앞이다. 앱이 뒤로 가도 차례는 바뀌지 않는다.
//! - 주 창이 된 적이 없는 창끼리, 그리고 한 창 안의 탭끼리는 예전처럼 탭 사용 순서로 줄 세운다.
//! - 키 창이 아니라 주 창을 본다: 입력 소스 표시·작업공간 표시기 같은 앱의 보조 창(패널)은 키 창이 될 수 있지만 주 창은 되지 않는다.
//! - 개발자 도구·팝업·작업공간 창도 주 창이 되면 적지만 차례만 정할 뿐이다. 그런 창을 빼는 것은 고르는 쪽의 몫이다(작업공간·시크릿·팝업·개발자 도구 창 제외는 그대로다).
//! - 닫히는 창은 지운다: 같은 주소에 새 창이 만들어져도 옛 창의 차례를 물려받지 않는다.

use std::sync::Mutex;

/// 적어 두는 창의 수 한도. 넘친 오래된 창은 주 창이 된 적이 없는 창처럼 다룬다.
const LIMIT: usize = 64;

/// 주 창이 된 차례(창 포인터, 맨 앞이 가장 최근).
#[derive(Debug, Default)]
struct Recency(Vec<usize>);

impl Recency {
    const fn new() -> Recency {
        Recency(Vec::new())
    }

    fn became_main(&mut self, w: usize) {
        if w == 0 {
            return;
        }
        self.0.retain(|x| *x != w);
        self.0.insert(0, w);
        self.0.truncate(LIMIT);
    }

    fn closed(&mut self, w: usize) {
        self.0.retain(|x| *x != w);
    }
}

static RECENT: Mutex<Recency> = Mutex::new(Recency::new());

fn recency() -> std::sync::MutexGuard<'static, Recency> {
    RECENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// 창들을 마지막으로 주 창이 된 차례로(맨 앞이 가장 최근). 주 창이 된 적이 없는 창은 없다.
pub fn recent() -> Vec<usize> {
    recency().0.clone()
}

/// 창 `w`의 차례(작을수록 최근). 주 창이 된 적이 없거나 창을 모르면(0) 모두 같은 맨 뒤 차례다.
pub fn rank(recent: &[usize], w: usize) -> usize {
    recent.iter().position(|r| *r == w && w != 0).unwrap_or(recent.len())
}

/// 탭 사용 순서(`mru`, 맨 앞이 가장 최근)를 창을 쓴 순서로 다시 줄 세운다: 그 탭이 든 창(`window_of`, 모르면 0)의 차례가 앞인 탭이 앞이고,
/// 같은 차례끼리는 탭 사용 순서를 지킨다.
pub fn by_window<'a>(mru: &'a [String], window_of: impl Fn(&str) -> usize, recent: &[usize]) -> Vec<&'a String> {
    let mut order: Vec<&String> = mru.iter().collect();
    // 안정 정렬이라 같은 차례끼리는 탭 사용 순서가 남는다
    order.sort_by_cached_key(|id| rank(recent, window_of(id)));
    order
}

/// 앱이 시작할 때 한 번(메인 스레드, 창이 하나라도 만들어지기 전에). 앱의 모든 창이 주 창이 되거나 닫히는 것을 지켜본다.
/// 창마다 메서드를 바꾸지 않고 알림만 받는다(`hidden_ws`의 창 후크와 겹치지 않는다).
#[cfg(target_os = "macos")]
pub fn install() {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::ns_string;
    // SAFETY: 표준 NSNotificationCenter 메시지. 알림은 메인 스레드에서 온다. 블록은 알림 센터가 복사해 앱이 끝날 때까지 쥔다(지켜보기를 풀지 않는다).
    unsafe {
        let center: *mut AnyObject = msg_send![class!(NSNotificationCenter), defaultCenter];
        let main = RcBlock::new(|note: *mut AnyObject| {
            let window: *mut AnyObject = msg_send![note, object];
            recency().became_main(window as usize);
        });
        let close = RcBlock::new(|note: *mut AnyObject| {
            let window: *mut AnyObject = msg_send![note, object];
            recency().closed(window as usize);
        });
        let none = std::ptr::null_mut::<AnyObject>();
        let _: *mut AnyObject = msg_send![center, addObserverForName: ns_string!("NSWindowDidBecomeMainNotification"), object: none, queue: none, usingBlock: &*main];
        let _: *mut AnyObject = msg_send![center, addObserverForName: ns_string!("NSWindowWillCloseNotification"), object: none, queue: none, usingBlock: &*close];
    }
    tabripple_core::trace::log("window order: watching which window becomes main");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn the_window_that_became_main_last_comes_first() {
        let mut r = Recency::new();
        r.became_main(0x10);
        r.became_main(0x20);
        assert_eq!(r.0, vec![0x20, 0x10]);
        // 앞서 쓴 창으로 돌아가면 그 창이 다시 맨 앞이다(같은 창이 두 번 적히지 않는다)
        r.became_main(0x10);
        assert_eq!(r.0, vec![0x10, 0x20]);
        // 창을 모르는 알림은 적지 않는다
        r.became_main(0);
        assert_eq!(r.0, vec![0x10, 0x20]);
        // 닫힌 창은 지운다: 같은 주소의 새 창이 옛 차례를 물려받지 않는다
        r.closed(0x10);
        assert_eq!(r.0, vec![0x20]);
        assert_eq!(rank(&r.0, 0x10), 1);
    }

    #[test]
    fn only_the_newest_windows_are_kept() {
        let mut r = Recency::new();
        for w in 1..=(LIMIT + 5) {
            r.became_main(w);
        }
        assert_eq!(r.0.len(), LIMIT);
        assert_eq!(r.0[0], LIMIT + 5);
        // 넘쳐 지워진 창은 주 창이 된 적이 없는 창과 같은 맨 뒤 차례다
        assert_eq!(rank(&r.0, 1), LIMIT);
    }

    /// 창 두 개가 모두 보이면 탭 사용 순서는 바뀌지 않는다(탭이 보이거나 가려질 때만 바뀐다). 마지막으로 쓴 창(주 창이 된 창)의 탭이 앞이어야 한다.
    #[test]
    fn tabs_follow_the_window_used_last_not_the_tab_seen_last() {
        let windows = |id: &str| match id {
            "a1" | "a2" => 0x10,
            "b1" => 0x20,
            _ => 0,
        };
        let mru = v(&["a1", "b1", "a2"]);
        // 창 B를 마지막으로 썼다: B의 탭이 앞이고, A의 탭끼리는 탭 사용 순서를 지킨다
        assert_eq!(by_window(&mru, windows, &[0x20, 0x10]), vec!["b1", "a1", "a2"]);
        // A를 다시 쓰면 A가 앞이다
        assert_eq!(by_window(&mru, windows, &[0x10, 0x20]), vec!["a1", "a2", "b1"]);
        // B만 주 창이 된 적이 있다(A는 켜진 뒤 한 번도 쓰지 않았다): B가 앞이다
        assert_eq!(by_window(&mru, windows, &[0x20]), vec!["b1", "a1", "a2"]);
        // 어느 창도 주 창이 된 적이 없으면 탭 사용 순서 그대로다
        assert_eq!(by_window(&mru, windows, &[]), vec!["a1", "b1", "a2"]);
        // 창을 모르는 탭은 주 창이 된 적이 없는 창의 탭과 같이 뒤로 간다
        let mru = v(&["x", "b1"]);
        assert_eq!(by_window(&mru, windows, &[0x20]), vec!["b1", "x"]);
    }
}
