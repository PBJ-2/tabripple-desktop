//! 에이전트가 쓰던 탭을 사용자의 "최근에 닫은 탭" 목록(⌘⇧T, 크로미움 `TabRestoreService`, 프로필의 `Sessions/Tabs_*`)에 남기지 않고 닫는다.
//!
//! 에이전트 탭은 사용자의 프로필에 열리므로 `Target.closeTarget`으로 그냥 닫으면 크로미움이 사용자가 닫은 탭처럼 그 목록에 적는다
//! (DevTools의 닫기도 `Browser::CloseContents` → `CLOSE_CREATE_HISTORICAL_TAB`으로 간다). 사용자가 ⌘⇧T를 누르면 에이전트가 보던 페이지가 열렸다.
//! 크로미움은 기록이 새 탭 페이지 하나뿐인 탭을 목록에 넣지 않는다(`components/sessions/core/tab_restore_service_helper.cc`의
//! `IsTabInteresting`: 항목이 하나이고 그 주소가 `GetNewTabURL()`(chrome://newtab/)이며 고정 탭이 아니면 `FilterEntry`가 거른다).
//! 그래서 닫기 전에 탭을 새 탭 페이지로 보내고(`Page.navigate`), 새 탭 페이지가 지금 항목이 되면 다른 항목을 모두 지운 뒤
//! (`Page.resetNavigationHistory`: 지금 항목만 남는다) 닫는다.
//! - 이 이동이 띄우는 이탈 확인 창에는 컨트롤러가 곧바로 "떠나기"로 답한다(`State::quiet_closing`, `events.rs`): 숨은 작업공간 창에 떠서 답할 사람이 없다.
//!   이미 떠 있던 대화 상자는 먼저 닫는다(이탈 확인이면 떠나기, alert·confirm·prompt는 취소).
//! - 어느 단계든 실패하거나 `BUDGET` 안에 끝나지 않으면 그대로 닫는다: 닫기가 우선이다(그때는 목록에 남을 수 있다). 붙지 않은 탭(세션 없음)도 그대로 닫는다.
//! - 창을 앞으로 가져오거나 보이게 하지 않는다(탭 안의 이동뿐이다).
//! - 앱을 끝낼 때 닫는 에이전트 탭(`Inner::close_agent_tabs`)은 이 길을 쓰지 않는다: 앱이 끝내기 직전의 닫은 탭 목록을 복사해 두었다가 다음 시작 때
//!   되돌리므로(`app/src/exitmark.rs`) 끝내며 닫은 탭은 목록에 남지 않고, 끝내는 동안 CDP 호출을 늘리지 않는다.
use crate::controller::Inner;
use crate::error::Result;
use serde_json::{Value, json};
use std::time::Duration;

/// 기록을 지우는 데 쓰는 시간의 상한. 넘으면 그대로 닫는다.
const BUDGET: Duration = Duration::from_millis(3000);
/// 보낼 새 탭 페이지. 크로미움의 `GetNewTabURL()`과 같다(이 주소의 항목 하나뿐인 탭은 목록에 들지 않는다).
pub const NEW_TAB_URL: &str = "chrome://newtab/";

/// 새 탭 페이지의 주소인가(크로미움이 실제로 불러오는 주소들 포함).
fn is_new_tab(url: &str) -> bool {
    ["chrome://newtab", "chrome://new-tab-page", "chrome-untrusted://new-tab-page", "chrome-search://local-ntp"].iter().any(|p| url.starts_with(p))
}

/// 기록을 지우고 닫는 중이라는 표시(`State::quiet_closing`). 버려질 때 지운다(닫기가 끝났든 취소됐든).
struct QuietMark<'a> {
    inner: &'a Inner,
    sess: String,
}

impl<'a> QuietMark<'a> {
    fn set(inner: &'a Inner, sess: &str) -> QuietMark<'a> {
        inner.st.lock().unwrap().quiet_closing.insert(sess.to_string());
        QuietMark { inner, sess: sess.to_string() }
    }
}

impl Drop for QuietMark<'_> {
    fn drop(&mut self) {
        self.inner.st.lock().unwrap_or_else(|e| e.into_inner()).quiet_closing.remove(&self.sess);
    }
}

impl Inner {
    /// 탭을 최근에 닫은 탭 목록에 남기지 않고 닫는다(위 설명). 닫기 요청의 결과를 돌려준다.
    pub(crate) async fn quiet_close(&self, id: &str) -> Result<()> {
        let sess = self.session_of(id).ok();
        // 이탈 확인 창에 "떠나기"로 답하는 표시는 이 닫기가 끝나면 지운다. 닫기가 중간에 취소돼도(부른 쪽의 future가 버려졌다:
        // 사용자가 조종권을 가져갔다) 지운다: 남으면 그 뒤에 사용자가 보는 창에 뜬 확인 창까지 저절로 "떠나기"로 답해 입력이 사라진다
        let _mark = sess.as_ref().map(|s| QuietMark::set(self, s));
        if let Some(s) = &sess {
            let forgot = matches!(tokio::time::timeout(BUDGET, self.forget_history(id, s)).await, Ok(true));
            if !forgot {
                crate::trace::log(format!("closing tab {id} without clearing its history first; it may appear in recently closed tabs"));
            }
        }
        let r = self.cdp.browser("Target.closeTarget", json!({ "targetId": id })).await;
        r.map(|_| ())
    }

    /// 탭의 기록을 새 탭 페이지 하나만 남게 한다. 다 되면 true.
    async fn forget_history(&self, id: &str, sess: &str) -> bool {
        if self.dialog_open(id) {
            let leave = self.st.lock().unwrap().unload_dialogs.remove(sess);
            let _ = self.cdp.page(sess, "Page.handleJavaScriptDialog", json!({ "accept": leave })).await;
        }
        if self.cdp.page(sess, "Page.navigate", json!({ "url": NEW_TAB_URL })).await.is_err() {
            return false;
        }
        // 새 탭 페이지가 지금 항목이 될 때까지(지우기는 지금 항목을 남긴다). 다른 프로세스로 옮겨 가는 동안에는 기록을 읽지 못한다("Not attached to an active page"):
        // 조금 뒤 다시 읽는다(전체 시간은 `BUDGET`이 묶는다). 기록을 주지 않는 엔진(시험용 가짜 브라우저)이면 기다리지 않는다
        loop {
            let h = match self.cdp.page(sess, "Page.getNavigationHistory", json!({})).await {
                Ok(h) => h,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let Some(entries) = h.get("entries").and_then(Value::as_array).filter(|e| !e.is_empty()) else { break };
            let i = h.get("currentIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
            if entries.get(i).and_then(|e| e.get("url")).and_then(Value::as_str).is_some_and(is_new_tab) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.cdp.page(sess, "Page.resetNavigationHistory", json!({})).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_tab_pages_are_recognised() {
        for u in ["chrome://newtab/", "chrome://new-tab-page/", "chrome-untrusted://new-tab-page/x", "chrome-search://local-ntp/local-ntp.html"] {
            assert!(is_new_tab(u), "{u}");
        }
        for u in ["about:blank", "https://www.youtube.com/", "chrome://settings/"] {
            assert!(!is_new_tab(u), "{u}");
        }
    }

    /// 닫기가 도중에 취소되면(부른 쪽이 future를 버렸다: 사용자가 조종권을 가져갔다) "떠나기로 답한다" 표시도 지워진다.
    /// 그 뒤에 같은 탭에 뜬 이탈 확인 창은 저절로 답하지 않고 사용자에게 남긴다. 표시가 있는 동안에는 "떠나기"로 답한다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_leave_mark_is_cleared_when_the_close_is_cancelled() {
        use crate::controller::Controller;
        use crate::fakebrowser::{FakeBrowser, Reply};
        use crate::page_server::{FETCH_BASE, FetchServer};
        use crate::settings::Settings;
        use std::sync::Arc;
        use std::time::Instant;
        async fn until(f: impl Fn() -> bool) -> bool {
            let end = Instant::now() + Duration::from_secs(5);
            while Instant::now() < end {
                if f() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            f()
        }
        let (fb, link) = FakeBrowser::new();
        fb.add_page("T1", "https://a.example/", "A");
        // 새 탭 페이지로 보내는 이동이 끝나지 않는다(이탈 확인 창이 떠 있는 동안처럼)
        fb.set_hook(|r| (r.method == "Page.navigate").then_some(Reply::Pending));
        let data = std::env::temp_dir().join(format!("trcore-quiet-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = Settings { data_dir: data, auto: false, tick_ms: 600_000, grace_ms: 3_600_000, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "T1" && t.attached)).await, "attached");
        let sess = ctl.session_of("T1").unwrap();
        let c = ctl.clone();
        let closing = tokio::spawn(async move { c.close_quietly("T1").await });
        assert!(until(|| ctl.0.st.lock().unwrap().quiet_closing.contains(&sess)).await, "marked while closing");
        let unload = json!({ "type": "beforeunload", "message": "", "url": "https://a.example/" });
        fb.emit(Some(&sess), "Page.javascriptDialogOpening", unload.clone());
        assert!(until(|| fb.calls("Page.handleJavaScriptDialog").iter().any(|r| r.params["accept"] == true)).await, "left while the agent closes");
        fb.emit(Some(&sess), "Page.javascriptDialogClosed", json!({ "result": true }));
        // 취소: 표시가 지워진다
        closing.abort();
        let _ = closing.await;
        assert!(!ctl.0.st.lock().unwrap().quiet_closing.contains(&sess), "the mark outlived the cancelled close");
        let answered = fb.calls("Page.handleJavaScriptDialog").len();
        fb.emit(Some(&sess), "Page.javascriptDialogOpening", unload);
        assert!(until(|| ctl.0.st.lock().unwrap().unload_dialogs.contains(&sess)).await, "the prompt is left to the user");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fb.calls("Page.handleJavaScriptDialog").len(), answered, "a later prompt was answered on the user's behalf");
    }
}
