//! 사용자 창을 잠깐 보이지 않게 덮어 두는 장막(제품 코드). 창을 닫거나 순서를 바꾸지 않고 투명도만 0으로 두며, 덮인 동안 마우스를 받지 않는다.
//! 크로미움에는 그대로 보이는 창이어서 계속 그리고, 키 창·마지막 활성 창도 될 수 있다(이어 만드는 탭이 그 창으로 간다). 걷으면 그려 둔 화면이 한 번에 나타난다.
//! 창을 화면에서 내리면(`orderOut:`) 크로미움이 창을 가려진 것으로 보고 그 창에 붙은 자식 창(대화 상자)도 함께 사라지지만, 투명도는 그 창 하나만 바꾼다.
//!
//! 두 곳이 쓴다. 한 창을 둘이 함께 덮을 수 있어 덮은 까닭을 따로 적고, 까닭이 모두 걷혀야 창이 보인다.
//! - 끝내기(`quit.rs`): 탭을 닫기 시작하기 직전에 사용자 창을 모두 덮는다. 탭이 하나씩 닫히며 창마다 다음 탭이 그려지는 것이 보이지 않게 한다(크롬은 창이 한꺼번에 사라진다).
//!   이탈 확인 창이 뜬 탭의 창은 걷어 앞으로 가져오고, 끝내기가 취소되면 모두 걷는다.
//! - 세션 복원(`restore.rs`): 되살리는 창을 처음 표시할 때 덮고, 그 창의 탭을 다 만든 뒤에 걷는다(탭 줄이 한 칸씩 늘어나는 것이 보이지 않게).
//!
//! 덮인 동안 크로미움이 바꾸려는 투명도·마우스 무시는 적어 두었다가 걷을 때 그 값으로 돌려준다(`hidden_ws`가 교체한 설정 메서드가 여기에 묻는다).
//! 덮는 동안 창을 붙들어 두고(retain), 창이 닫히면(`close`) 기록을 버린다: 걷는 일이 닫힌 창을 건드리거나 같은 주소에 새로 만들어진 창을 덮인 창으로 보지 않게.
//! 작업공간 창(숨김)·최소화된 창·자식 창은 덮지 않는다(부르는 쪽이 고른다). 모두 UI(메인) 스레드에서만 부른다.

use objc2::msg_send;
use objc2::runtime::{AnyObject, Bool};
use std::sync::Mutex;

/// 창을 덮은 까닭.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// 앱을 끝내며 탭을 닫는 중이다.
    Quit,
    /// 되살리는 창의 탭을 만드는 중이다(`restore.rs`의 표 번호).
    Restore(u64),
}

/// 덮은 까닭들. 모두 걷혀야 창이 보인다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reasons {
    quit: bool,
    restore: Option<u64>,
}

impl Reasons {
    fn add(&mut self, why: Why) {
        match why {
            Why::Quit => self.quit = true,
            Why::Restore(t) => self.restore = Some(t),
        }
    }

    /// 까닭 하나를 걷는다. 되살림은 같은 표의 것만 걷는다(다른 복원이 다시 잡은 창을 옛 표가 보이지 않게).
    fn clear(&mut self, why: Why) {
        match why {
            Why::Quit => self.quit = false,
            Why::Restore(t) if self.restore == Some(t) => self.restore = None,
            Why::Restore(_) => {}
        }
    }

    fn is_empty(&self) -> bool {
        !self.quit && self.restore.is_none()
    }
}

struct Veiled {
    window: usize,
    reasons: Reasons,
    /// 덮기 전의 값, 덮인 동안 크로미움이 새로 바란 값. 걷을 때 이 값으로 돌려준다.
    alpha: f64,
    ignores: bool,
    shadow: bool,
}

static VEILED: Mutex<Vec<Veiled>> = Mutex::new(Vec::new());

fn veiled() -> std::sync::MutexGuard<'static, Vec<Veiled>> {
    VEILED.lock().unwrap_or_else(|e| e.into_inner())
}

/// 창을 덮는다(이미 덮여 있으면 까닭만 더한다). 새로 덮었으면 true.
pub fn cover(w: *mut AnyObject, why: Why) -> bool {
    if w.is_null() {
        return false;
    }
    if let Some(v) = veiled().iter_mut().find(|v| v.window == w as usize) {
        v.reasons.add(why);
        return false;
    }
    // 표에 올리기 전에 건다: 교체한 설정 메서드가 이 값을 크로미움이 바란 값으로 적지 않게
    // SAFETY: 표준 NSWindow 메시지, 메인 스레드. 창은 걷거나 닫힐 때까지 붙들어 둔다(`uncover`·`forget`이 놓는다).
    let (alpha, ignores, shadow) = unsafe {
        let alpha: f64 = msg_send![w, alphaValue];
        let ignores: Bool = msg_send![w, ignoresMouseEvents];
        let shadow: Bool = msg_send![w, hasShadow];
        let _: *mut AnyObject = msg_send![w, retain];
        let _: () = msg_send![w, setAlphaValue: 0.0f64];
        let _: () = msg_send![w, setIgnoresMouseEvents: true];
        let _: () = msg_send![w, setHasShadow: false];
        (alpha, ignores.as_bool(), shadow.as_bool())
    };
    let mut reasons = Reasons::default();
    reasons.add(why);
    veiled().push(Veiled { window: w as usize, reasons, alpha, ignores, shadow });
    // SAFETY: 표준 NSWindow 조회. 창 번호는 시스템 창 목록(CGWindowID)과 같다: 시험이 덮인 창을 화면 목록에서 찾는다
    let (number, now): (isize, f64) = unsafe { (msg_send![w, windowNumber], msg_send![w, alphaValue]) };
    tabripple_core::trace::log(format!("veil: window #{number} covered ({why:?}, alpha {alpha} -> {now})"));
    true
}

/// 덮은 것을 지금 화면에 내보낸다. AppKit은 창의 투명도 바꾸기를 모아 두었다가 메시지 루프가 한 바퀴 돌 때 창 서버에 보내므로, 덮은 바로 뒤에 탭을 닫기 시작하면
/// 창 닫기(화면에서 내리기)가 먼저 닿아 덮지 못한 창이 하나씩 사라지는 것이 보였다(시험 실측: 덮은 창이 70ms 뒤에야 투명해졌고 그 사이 다른 창이 먼저 닫혔다).
pub fn commit() {
    let Some(cls) = objc2::runtime::AnyClass::get(c"CATransaction") else { return };
    // SAFETY: Core Animation의 공개 클래스 메서드, 메인 스레드.
    unsafe {
        let _: () = msg_send![cls, flush];
    }
}

/// 까닭 하나를 걷는다. 남은 까닭이 없으면 창을 보인다(덮기 전의 값, 그 사이 크로미움이 바란 값으로). 창이 보이게 됐으면 true.
pub fn uncover(w: *mut AnyObject, why: Why) -> bool {
    if w.is_null() {
        return false;
    }
    let shown = {
        let mut list = veiled();
        let Some(i) = list.iter().position(|v| v.window == w as usize) else { return false };
        list[i].reasons.clear(why);
        list[i].reasons.is_empty().then(|| list.remove(i))
    };
    match shown {
        Some(v) => {
            show(v);
            true
        }
        None => false,
    }
}

/// 끝내기가 덮은 창을 모두 걷는다(취소됐다, 사용자가 답할 질문을 띄운다). 보이게 된 창 수.
pub fn uncover_quit() -> usize {
    uncover_where(|r| r.quit, Why::Quit)
}

/// 표 `token`으로 잡아 둔 되살리는 창을 걷는다. 보이게 된 창 수.
pub fn uncover_restore(token: u64) -> usize {
    uncover_where(|r| r.restore == Some(token), Why::Restore(token))
}

/// 되살리느라 잡아 둔 창을 표와 관계없이 모두 걷는다. 보이게 된 창 수.
pub fn uncover_all_restore() -> usize {
    let tokens: Vec<u64> = veiled().iter().filter_map(|v| v.reasons.restore).collect();
    tokens.into_iter().map(uncover_restore).sum()
}

fn uncover_where(pick: impl Fn(&Reasons) -> bool, why: Why) -> usize {
    let shown: Vec<Veiled> = {
        let mut list = veiled();
        for v in list.iter_mut().filter(|v| pick(&v.reasons)) {
            v.reasons.clear(why);
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < list.len() {
            if list[i].reasons.is_empty() {
                out.push(list.remove(i));
            } else {
                i += 1;
            }
        }
        out
    };
    let n = shown.len();
    for v in shown {
        show(v);
    }
    n
}

/// 걷은 창에 덮기 전(또는 그 사이 크로미움이 바란) 값을 돌려주고 붙들어 둔 것을 놓는다. 표에서 뺀 뒤에 부른다(교체한 설정 메서드가 값을 그대로 넘기게).
fn show(v: Veiled) {
    let w = v.window as *mut AnyObject;
    // SAFETY: 덮을 때 붙들어 둔 창이다(닫혔어도 아직 살아 있다). 표준 NSWindow 메시지, 메인 스레드.
    unsafe {
        let _: () = msg_send![w, setHasShadow: v.shadow];
        let _: () = msg_send![w, setIgnoresMouseEvents: v.ignores];
        let _: () = msg_send![w, setAlphaValue: v.alpha];
        let number: isize = msg_send![w, windowNumber];
        tabripple_core::trace::log(format!("veil: window #{number} shown again (alpha {})", v.alpha));
        let _: () = msg_send![w, release];
    }
}

/// 창이 닫힌다(`hidden_ws`가 교체한 `close`): 걷지 않고 기록만 버린다.
pub fn forget(w: *mut AnyObject) {
    let gone = {
        let mut list = veiled();
        list.iter().position(|v| v.window == w as usize).map(|i| list.remove(i))
    };
    if gone.is_some() {
        // SAFETY: 덮을 때 붙들어 둔 것을 놓는다. 창이 닫히는 호출 안이므로 바로 놓지 않고 지금 자동 해제 풀이 비워질 때 놓는다.
        unsafe {
            let _: *mut AnyObject = msg_send![w, autorelease];
        }
    }
}

/// 이 창을 되살리느라 덮어 두었으면 그 표 번호(`Why::Restore`). 덮지 않았거나 다른 까닭으로만 덮었으면 None.
pub fn restore_token(w: *mut AnyObject) -> Option<u64> {
    if w.is_null() {
        return None;
    }
    veiled().iter().find(|v| v.window == w as usize).and_then(|v| v.reasons.restore)
}

/// `hidden_ws`가 교체한 `setAlphaValue:`가 묻는다: 덮인 창이면 크로미움이 바란 값을 적어 두고 0을 쓰게 한다. 덮인 창이 아니면 None.
pub fn alpha_for(w: *mut AnyObject, alpha: f64) -> Option<f64> {
    let mut list = veiled();
    let v = list.iter_mut().find(|v| v.window == w as usize)?;
    v.alpha = alpha;
    Some(0.0)
}

/// `hidden_ws`가 교체한 `setIgnoresMouseEvents:`가 묻는다: 덮인 창이면 바란 값을 적어 두고 마우스를 받지 않게 한다. 덮인 창이 아니면 None.
pub fn ignores_for(w: *mut AnyObject, ignore: bool) -> Option<bool> {
    let mut list = veiled();
    let v = list.iter_mut().find(|v| v.window == w as usize)?;
    v.ignores = ignore;
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_covered_for_two_reasons_shows_only_when_both_are_lifted() {
        let mut r = Reasons::default();
        r.add(Why::Restore(3));
        r.add(Why::Quit);
        r.clear(Why::Quit);
        assert!(!r.is_empty(), "the restore hold still covers it");
        r.clear(Why::Restore(3));
        assert!(r.is_empty());
    }

    #[test]
    fn an_old_restore_token_never_lifts_a_newer_hold() {
        let mut r = Reasons::default();
        r.add(Why::Restore(7));
        // 늦게 온 옛 표의 보이기(시간이 다 됐다)가 다른 표로 다시 잡힌 창을 보이지 않는다
        r.clear(Why::Restore(6));
        assert_eq!(r.restore, Some(7));
        // 끝내기가 걷는 것도 되살림의 까닭은 건드리지 않는다
        r.clear(Why::Quit);
        assert!(!r.is_empty());
    }
}
