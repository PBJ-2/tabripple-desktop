//! 탭의 창이 지금 화면에 보이는가(`tabripple_core::tabs::OnScreenSource`).
//!
//! 왜: 앱이 오래 뒤에 있으면 컨트롤러는 보이는 탭도 복사본으로 바꾼다(deep). 창이 화면에 보이면 페이지 전체를 찍는 동안 보기 크기가 바뀌는 것이
//! 사용자에게 보여서 지금 화면 그림 하나로만 얼린다. 그런데 앱은 가려진 창의 탭도 보이는 것으로 두므로(`disable-backgrounding-occluded-windows`)
//! 크로미움의 보이기 상태로는 창이 가려졌는지 알 수 없다. 그래서 컨트롤러가 얼리기 직전에 묻고, 앱이 그 탭이 든 `NSWindow`를 보고 답한다:
//! 보이는 창이고(`isVisible`), 내려 두지 않았고(`isMiniaturized`), 다른 창에 다 가려지지 않았고 지금 데스크톱(Space)에 있다(`occlusionState`의 Visible).
//! 숨긴 AI 작업공간 창(`hidden_ws`)은 사용자가 보는 창이 아니다. 얼리기 직전에 물으므로 창을 옮기거나 가린 것을 따로 따라가지 않아도 늘 지금 상태다.
//! 모르면(탭의 브라우저·창을 못 찾았다, UI 스레드가 늦다) None이고 컨트롤러는 보이는 것으로 본다(깜박임 쪽이 더 나쁘다).
use cef::*;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tabripple_core::tabs::OnScreenSource;

/// `NSWindowOcclusionStateVisible`: 창의 일부라도 화면에 보인다(다른 데스크톱에 있거나 다 가려졌으면 꺼진다).
const OCCLUSION_VISIBLE: usize = 1 << 1;

/// UI 스레드의 답을 기다려 주는 시간. 넘으면 모른다고 한다(컨트롤러도 따로 한도를 두고 기다린다).
const REPLY_WAIT: Duration = Duration::from_millis(1500);

/// 창의 상태로 그 창이 화면에 보이는가를 가린다(순수 계산: 시험한다).
fn shown(visible: bool, miniaturized: bool, occlusion: usize, hidden_workspace: bool) -> bool {
    visible && !miniaturized && occlusion & OCCLUSION_VISIBLE != 0 && !hidden_workspace
}

/// 탭의 창이 화면에 보이는가를 알려 준다(`OnScreenSource`).
pub struct WindowOnScreen;

/// UI 스레드 작업의 답을 기다리는 곳(작업 번호 → 답을 보낼 채널).
fn replies() -> &'static Mutex<HashMap<u64, std::sync::mpsc::Sender<Option<bool>>>> {
    static MAP: std::sync::OnceLock<Mutex<HashMap<u64, std::sync::mpsc::Sender<Option<bool>>>>> = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

impl OnScreenSource for WindowOnScreen {
    fn on_screen(&self, target: &str) -> Pin<Box<dyn Future<Output = Option<bool>> + Send>> {
        let target = target.to_string();
        Box::pin(async move {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let id = NEXT.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = std::sync::mpsc::channel();
            replies().lock().ok()?.insert(id, tx);
            post_task(ThreadId::UI, Some(&mut AskOnScreen::new(id, target)));
            // UI 스레드는 기다리지 않는다: 답은 별도 스레드가 기다린다
            let answer = tokio::task::spawn_blocking(move || rx.recv_timeout(REPLY_WAIT).ok()).await.ok().flatten();
            if let Ok(mut m) = replies().lock() {
                m.remove(&id);
            }
            answer.flatten()
        })
    }
}

wrap_task! {
    struct AskOnScreen {
        id: u64,
        target: String,
    }

    impl Task {
        fn execute(&self) {
            let answer = window_of_target_shown(&self.target);
            if let Some(tx) = replies().lock().ok().and_then(|mut m| m.remove(&self.id)) {
                let _ = tx.send(answer);
            }
        }
    }
}

/// 대상 id가 `target`인 탭이 든 창이 화면에 보이는가(UI 스레드). 그 탭의 브라우저나 창을 못 찾으면 None.
#[cfg(target_os = "macos")]
fn window_of_target_shown(target: &str) -> Option<bool> {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    let handler = crate::handler::Handler::instance()?;
    let browser = handler.lock().ok()?.browser_of_target(target)?;
    let host = browser.host()?;
    let handle = host.window_handle() as *mut AnyObject;
    // SAFETY: CEF가 준 `NSView`(또는 `NSWindow`)에 AppKit의 표준 조회 메시지만 보내고, UI 스레드에서 부른다.
    unsafe {
        let obj = handle.as_ref()?;
        let is_window: Bool = msg_send![obj, isKindOfClass: class!(NSWindow)];
        let window: *mut AnyObject = if is_window.as_bool() { handle } else { msg_send![obj, window] };
        let w = window.as_ref()?;
        let visible: Bool = msg_send![w, isVisible];
        let mini: Bool = msg_send![w, isMiniaturized];
        let occlusion: usize = msg_send![w, occlusionState];
        Some(shown(visible.as_bool(), mini.as_bool(), occlusion, crate::hidden_ws::is_hidden(window)))
    }
}

/// 맥 밖에는 창의 가림 상태를 읽지 않는다: 모른다.
#[cfg(not(target_os = "macos"))]
fn window_of_target_shown(_target: &str) -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 화면에 일부라도 보이는 창만 보이는 것이다: 다 가려졌거나 다른 데스크톱에 있으면(가림 상태의 Visible이 꺼진다), 내려 두었거나 숨겼으면,
    /// 숨긴 AI 작업공간 창이면 아니다.
    #[test]
    fn only_a_window_partly_on_screen_counts_as_shown() {
        assert!(shown(true, false, OCCLUSION_VISIBLE, false));
        assert!(shown(true, false, OCCLUSION_VISIBLE | 1 << 5, false), "other occlusion bits do not matter");
        assert!(!shown(true, false, 0, false), "fully covered or on another Space");
        assert!(!shown(true, true, OCCLUSION_VISIBLE, false), "minimized");
        assert!(!shown(false, false, OCCLUSION_VISIBLE, false), "ordered out or the app is hidden");
        assert!(!shown(true, false, OCCLUSION_VISIBLE, true), "a hidden AI workspace window");
    }
}
