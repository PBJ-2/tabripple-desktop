//! 받는 중인 파일(다운로드)을 센다. 앱을 끝낼 때 크롬처럼 "다운로드가 진행 중입니다"를 묻기 위한 것이다(`quit.rs`).
//!
//! 크롬의 다운로드 확인 창은 크롬 자신의 종료 절차(`BrowserCloseManager`)가 띄우는데, 이 앱은 `terminate:`에서 창을 직접 닫으므로 그 절차를 지나지 않는다.
//! 그래서 컨트롤러의 브라우저 수준 CDP 연결로 `Browser.downloadWillBegin`·`Browser.downloadProgress`를 받아 진행 중인 것의 수를 센다.
//!
//! 알림은 `Browser.setDownloadBehavior`의 `eventsEnabled`로 켠다. 이 호출은 알림과 별개로, 대상 브라우저 문맥의 다운로드 관리자 위임자를
//! 데브툴스의 것(`DevToolsDownloadManagerDelegate`)으로 영구히 바꿔 끼운다. 그 위임자는 받는 위치 정하기 같은 것만 크롬의 위임자에게 넘기고
//! `OpenDownload`·`ShowDownloadInShell`은 넘기지 않아(내용 없는 기본 구현), 그 문맥에서는 다운로드 말풍선의 "열기"와 chrome://downloads의 파일 이름,
//! "폴더에서 보기"가 아무 일도 하지 않는다(`opened` 표시만 바뀐다). 그래서 사용자 프로필(기본 문맥)에는 걸지 않고, 이 용도로만 만든 빈 문맥에 건다.
//! 알림 켜기는 문맥과 상관없이 이 CDP 연결 전체에 걸리므로(크로미움 `BrowserHandler::SetDownloadEventsEnabled`) 모든 문맥의 다운로드가 그대로 보인다.
//!
//! CDP 알림만으로는 모자란다: 크로미움은 중단된 다운로드를 `canceled`로 알리고 그 항목을 더 지켜보지 않으며(`BrowserHandler::OnDownloadUpdated`),
//! 사용자가 이어 받기를 눌러도 새 다운로드가 아니라서 `downloadWillBegin`이 다시 오지 않는다. 지난 실행에서 끊긴 것을 이어 받는 것도, 프레임 없이 시작한 것도 오지 않는다.
//! 그래서 끝낼 때는 크로미움이 독 아이콘에 그리려고 모든 프로필(시크릿 포함)의 다운로드 관리자에서 지금 센 진행 중인 수(`DownloadStatusUpdater::GetProgress`,
//! 독 타일 보기 `DockTileView.downloads`)도 함께 본다(`in_progress`).

use serde_json::json;
use std::collections::HashSet;
use std::sync::Mutex;
use tabripple_core::Controller;
use tabripple_core::cdp::Event;

/// 진행 중인 다운로드의 guid.
static ACTIVE: std::sync::LazyLock<Mutex<HashSet<String>>> = std::sync::LazyLock::new(Default::default);

fn active() -> std::sync::MutexGuard<'static, HashSet<String>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 지금 받는 중인 파일의 수(일시 정지한 것 포함). UI(메인) 스레드에서 부른다.
pub fn in_progress() -> usize {
    blocking_count(active().len(), dock_count())
}

/// CDP 알림으로 센 수와 크로미움이 독 아이콘에 그리려고 센 수(아직 다운로드가 없어 독 타일 보기가 없으면 None) 가운데 큰 것.
/// 이어 받는 다운로드는 CDP 쪽에 없고 독 쪽에만 있다.
fn blocking_count(tracked: usize, dock: Option<usize>) -> usize {
    tracked.max(dock.unwrap_or(0))
}

/// 크로미움의 독 타일 보기(`DockTileView`, 첫 다운로드가 진행될 때 `DockIcon`이 독 타일에 넣는다)가 지금 그리는 진행 중인 다운로드 수.
/// 크로미움은 다운로드 항목이 바뀔 때마다 이 값을 고친다(`UpdateAppDockIcon`). 그 보기가 아직 없으면 None. 메인 스레드에서 부른다.
fn dock_count() -> Option<usize> {
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{class, msg_send, sel};
    let view_class = AnyClass::get(c"DockTileView")?;
    // SAFETY: 메인 스레드에서 AppKit 공개 API로 독 타일의 보기를 읽고, 그것이 크로미움의 `DockTileView`이고 `downloads`(int 속성)를 받을 때만 그 값을 읽는다.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let tile: *mut AnyObject = msg_send![app, dockTile];
        let tile = tile.as_ref()?;
        let view: *mut AnyObject = msg_send![tile, contentView];
        let view = view.as_ref()?;
        let kind: Bool = msg_send![view, isKindOfClass: view_class];
        let readable: Bool = msg_send![view, respondsToSelector: sel!(downloads)];
        if !(kind.as_bool() && readable.as_bool()) {
            return None;
        }
        let n: std::os::raw::c_int = msg_send![view, downloads];
        Some(n.max(0) as usize)
    }
}

/// 이벤트 하나를 반영한다.
fn apply(event: &Event) {
    let Some(guid) = event.params["guid"].as_str() else { return };
    match event.method.as_str() {
        "Browser.downloadWillBegin" => {
            active().insert(guid.to_string());
        }
        "Browser.downloadProgress" => {
            if event.params["state"].as_str() == Some("inProgress") {
                active().insert(guid.to_string());
            } else {
                active().remove(guid);
            }
        }
        _ => {}
    }
}

/// `Target.createBrowserContext`의 답에서 만든 문맥의 id. 비었거나 없으면 None.
fn created_context(reply: &serde_json::Value) -> Option<String> {
    reply.get("browserContextId").and_then(serde_json::Value::as_str).map(str::trim).filter(|id| !id.is_empty()).map(String::from)
}

/// 알림을 켜는 `Browser.setDownloadBehavior`의 인자. 언제나 `context`(알림용으로 만든 빈 문맥)를 대상으로 한다.
/// 문맥 id를 빼면 크로미움은 기본 문맥(사용자 프로필)에 걸어 그 프로필의 다운로드 "열기"를 망가뜨리므로, id가 비었으면 None이다.
fn watch_request(context: &str) -> Option<serde_json::Value> {
    let context = context.trim();
    (!context.is_empty()).then(|| json!({ "behavior": "default", "browserContextId": context, "eventsEnabled": true }))
}

/// 알림을 켜고 지켜본다(컨트롤러가 붙은 뒤 한 번).
pub fn start(controller: &Controller) {
    let cdp = controller.cdp().clone();
    crate::engine::spawn(async move {
        let mut events = cdp.subscribe();
        // 알림을 걸 빈 문맥. 만들지 못하면 사용자 프로필에 거는 대신 세지 않는다(끝낼 때 다운로드 확인을 묻지 못할 뿐, 다운로드 열기는 그대로 된다)
        let context = match cdp.browser("Target.createBrowserContext", json!({})).await {
            Ok(reply) => created_context(&reply),
            Err(e) => {
                tabripple_core::trace::log(format!("downloads: cannot create the context for download events: {e}"));
                return;
            }
        };
        let Some(request) = context.as_deref().and_then(watch_request) else {
            tabripple_core::trace::log("downloads: the browser returned no context id for download events");
            return;
        };
        if let Err(e) = cdp.browser("Browser.setDownloadBehavior", request).await {
            tabripple_core::trace::log(format!("downloads: cannot watch downloads: {e}"));
            return;
        }
        loop {
            match events.recv().await {
                Ok(event) => apply(&event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// 대화상자 제목 글(크로미움의 `{NUM_DOWNLOAD, plural, =1 {…} other {…}}`)에서 개수에 맞는 쪽을 꺼낸다. 형식이 아니면 그대로 돌려준다.
pub fn plural(raw: &str, count: usize) -> String {
    // 줄바꿈과 "=1 {"의 공백 차이를 없앤다
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ").replace("= 1", "=1").replace(" {", "{");
    let pick = |key: &str| -> Option<String> {
        let start = flat.find(&format!("{key}{{"))? + key.len() + 1;
        let rest = &flat[start..];
        let mut depth = 1;
        for (i, c) in rest.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(rest[..i].trim().to_string());
                    }
                }
                _ => {}
            }
        }
        None
    };
    let chosen = if count == 1 { pick("=1") } else { pick("other") };
    chosen.unwrap_or_else(|| raw.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(method: &str, params: serde_json::Value) -> Event {
        Event { session: None, method: method.into(), params }
    }

    #[test]
    fn downloads_are_counted_from_start_to_finish() {
        let tracked = || active().len();
        let before = tracked();
        apply(&event("Browser.downloadWillBegin", json!({ "guid": "t-1", "url": "https://a.example/" })));
        apply(&event("Browser.downloadWillBegin", json!({ "guid": "t-2" })));
        assert_eq!(tracked(), before + 2);
        apply(&event("Browser.downloadProgress", json!({ "guid": "t-1", "state": "inProgress", "receivedBytes": 5 })));
        assert_eq!(tracked(), before + 2);
        apply(&event("Browser.downloadProgress", json!({ "guid": "t-1", "state": "completed" })));
        apply(&event("Browser.downloadProgress", json!({ "guid": "t-2", "state": "canceled" })));
        assert_eq!(tracked(), before);
    }

    /// 중단된 다운로드는 CDP가 `canceled`로 알리고 목록에서 빠진다. 사용자가 이어 받아도 CDP는 다시 알리지 않으므로 끝낼 때의 확인은 크로미움이 지금 센 수로 묻는다.
    #[test]
    fn a_resumed_download_still_asks_before_quitting() {
        // CDP 목록은 비었지만(끊겨서 빠졌다) 크로미움은 이어 받는 중인 하나를 센다
        assert_eq!(blocking_count(0, Some(1)), 1);
        // 아직 다운로드가 없어 독 타일 보기가 없다: CDP로 센 수
        assert_eq!(blocking_count(2, None), 2);
        assert_eq!(blocking_count(0, None), 0);
        assert_eq!(blocking_count(1, Some(3)), 3);
    }

    #[test]
    fn download_events_are_never_turned_on_for_the_users_profile() {
        // 문맥 id가 있어야만 거는데, 그 id는 알림용으로 만든 문맥의 것이다
        let req = watch_request("CTX-1").unwrap();
        assert_eq!(req["browserContextId"], "CTX-1");
        assert_eq!(req["behavior"], "default");
        assert_eq!(req["eventsEnabled"], true);
        // id가 없으면 기본 문맥(사용자 프로필)으로 가므로 걸지 않는다
        for empty in ["", "  "] {
            assert!(watch_request(empty).is_none());
        }
        assert_eq!(created_context(&json!({ "browserContextId": "CTX-2" })).as_deref(), Some("CTX-2"));
        for bad in [json!({}), json!({ "browserContextId": "" }), json!({ "browserContextId": 3 })] {
            assert!(created_context(&bad).is_none());
        }
    }

    #[test]
    fn the_title_form_picks_the_count() {
        let en = "{NUM_DOWNLOAD, plural,\n        =1 {Download is in progress} other {Downloads are in progress}}";
        assert_eq!(plural(en, 1), "Download is in progress");
        assert_eq!(plural(en, 3), "Downloads are in progress");
        let ko = "{NUM_DOWNLOAD,plural, =1{다운로드 진행 중}other{다운로드 진행 중}}";
        assert_eq!(plural(ko, 2), "다운로드 진행 중");
        assert_eq!(plural("Plain title", 1), "Plain title");
    }
}
