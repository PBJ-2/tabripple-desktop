//! 페이지가 하는 네트워크 전송 추적: 얼리는 순간 끊기면 일이 사라지는 전송이 있는 탭은 끝날 때까지 얼리지 않는다.
//!
//! 탭 세션의 `Network` 이벤트(요청 시작·응답·데이터 도착·끝/실패)에서 `fetch`·`XMLHttpRequest` 요청만 모아 둔다. 문서·그림·스크립트 같은 불러오기는
//! 얼려도 잃는 것이 없다(되살리면 다시 받는다). 막는 것은 둘이다.
//! - 올리는 중: 본문을 실어 보내는 요청(POST·PUT·PATCH·DELETE)이 큰 본문(64KB 이상)이거나, 2초 넘게 응답이 없다. 얼리면 서버가 반쯤 받은 채 끊긴다.
//!   분석 비콘(`sendBeacon`은 `Ping`이고, 작은 본문의 `fetch`는 보통 1초 안에 끝난다)과 롱 폴링(30초 넘게 응답이 없는 요청)은 막지 않는다.
//! - 받는 중인 스트림: 응답이 시작됐고 4초 사이에 16KB 넘게 도착하고 있다(내려받기를 `fetch`로 모아 파일로 저장하는 페이지). 소식만 가끔 오는 스트림(SSE)은 막지 않는다.
//!
//! 크롬이 관리하는 내려받기(`Content-Disposition: attachment`·`<a download>`)는 여기 들어오지 않는다: 브라우저 프로세스가 이어 받으므로
//! 탭이 얼어도 계속된다(시험으로 확인한다).
//!
//! 여기서는 요청 본문 내용을 보지 않는다. 크기는 `Content-Length`로만 안다. (같은 출처로 간 쓰기의 작은 본문만 `writes`가 메모리에 잠시 쥔다.)
use crate::controller::{Inner, State};
use crate::util::now_ms;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

/// 큰 본문으로 치는 크기.
pub const BIG_BODY: u64 = 64 * 1024;
/// 본문을 실은 요청이 이만큼 지나도 끝나지 않으면 오래 걸리는 요청이다.
pub const SLOW_MS: u64 = 2_000;
/// 응답이 이만큼 오지 않으면 롱 폴링으로 보고 막지 않는다(본문이 큰 업로드는 예외).
pub const LONG_POLL_MS: u64 = 30_000;
/// 이만큼 지난 요청은 멈춘 것으로 보고 센 대로 막지 않는다(영영 막지 않게).
pub const STALE_MS: u64 = 10 * 60_000;
/// 받는 속도를 보는 창.
pub const STREAM_WINDOW_MS: u64 = 4_000;
/// 창 안에 이만큼 도착하면 받는 중이다.
pub const STREAM_BYTES: u64 = 16 * 1024;

/// 판단에 쓰는 한도. 시험이 줄여 쓸 수 있게 값으로 둔다.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub big_body: u64,
    pub slow_ms: u64,
    pub long_poll_ms: u64,
    pub stale_ms: u64,
    pub window_ms: u64,
    pub stream_bytes: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { big_body: BIG_BODY, slow_ms: SLOW_MS, long_poll_ms: LONG_POLL_MS, stale_ms: STALE_MS, window_ms: STREAM_WINDOW_MS, stream_bytes: STREAM_BYTES }
    }
}

#[derive(Debug, Clone)]
struct Req {
    start: u64,
    /// POST·PUT·PATCH·DELETE처럼 서버의 상태를 바꾸는 요청이고 본문을 싣는다.
    writes: bool,
    /// `Content-Length`로 안 본문 크기.
    body: Option<u64>,
    responded: bool,
    window_start: u64,
    window_bytes: u64,
    prev_bytes: u64,
    last_data: u64,
    /// 새 소식으로 세지 않는 요청: 페이지가 떠나도 끝까지 가는 `fetch(.., { keepalive: true })`(분석 비콘)나 컨트롤러가 그 탭에서 보낸 캐시 읽기(`OwnFetch`).
    quiet: bool,
}

/// 탭 하나의 전송들.
#[derive(Debug, Default)]
pub struct Transfers {
    reqs: HashMap<String, Req>,
    /// 요청 시작(`requestWillBeSent`)보다 먼저 온 `Content-Length`(크로미움은 둘의 순서를 보장하지 않는다: 실측). 어떤 요청이든 오므로 몇 개만 들고 있는다.
    early_len: VecDeque<(String, u64)>,
    /// 열려 있는 실시간 연결(WebSocket·EventSource)의 요청 id → 연 세션(탭, 그 iframe 또는 전용 워커). 페이지 힙을 훑지 않고도 메신저가 소식을 기다리는 연결을
    /// 쥐고 있는지 안다. 연 세션이 닫힌다는 알림 없이 사라지면(워커가 끝남, iframe 렌더러가 죽음) 그 세션의 연결을 지운다(`drop_session`).
    realtime: HashMap<String, String>,
}

/// 먼저 온 `Content-Length`를 들고 있는 개수.
const EARLY_LEN_KEEP: usize = 32;

fn counts(ty: &str) -> bool {
    matches!(ty, "XHR" | "Fetch")
}

fn is_write(method: &str) -> bool {
    ["POST", "PUT", "PATCH", "DELETE"].iter().any(|m| method.eq_ignore_ascii_case(m))
}

/// 페이지가 새 소식을 묻는 요청을 보냈는가: 스크립트가 보낸 조회(`fetch`·XHR)나 EventSource 연결. 본문을 싣고 보내는 요청은 보낼 때는 세지 않고,
/// 응답 본문이 오면 센다(`Transfers::news_arrived`: GraphQL처럼 POST로 묻는 조회). `sendBeacon`(`Ping`)은 어느 쪽으로도 세지 않는다.
pub fn reads_news(ty: &str, method: &str, has_body: bool) -> bool {
    matches!(ty, "XHR" | "Fetch" | "EventSource") && !(has_body && is_write(method))
}

/// `Network.requestWillBeSent`가 `fetch(.., { keepalive: true })`의 것인가: 크로미움은 이 요청을 브라우저 프로세스가 맡아 보내며 요청 id를 로더 id로도 쓴다
/// (`NetworkHandler::FetchKeepAliveRequestWillBeSent`). 페이지의 다른 `fetch`는 로더 id가 문서의 것이라 요청 id와 다르다.
fn keepalive(ty: &str, p: &Value) -> bool {
    ty == "Fetch" && str_of(p, "/loaderId").is_some_and(|l| Some(l) == str_of(p, "/requestId"))
}

/// 요청을 보낸 스크립트가 주소 없는 스크립트(`Runtime.evaluate`로 평가한 식)인가. 페이지의 스크립트는 문서나 스크립트 파일의 주소를 가진다.
fn from_evaluated_script(p: &Value) -> bool {
    p.pointer("/initiator/stack/callFrames/0/url").and_then(Value::as_str) == Some("")
}

/// 컨트롤러가 탭 안에서 브라우저 캐시를 읽는(`fetch`의 `only-if-cached`, 네트워크로 나가지 않는다) 동안 다는 표지(`State::own_fetch`).
/// 그 요청은 페이지가 새 소식을 물은 것이 아니다: 세면 동결하려 할 때마다 그 탭이 숨겨진 채 일한 것으로 보여, 교체 직전 확인(`freeze::live_app_now`)이 동결을 막았다.
/// 요청 이벤트는 평가의 답보다 늦게 처리될 수 있어 끝난 뒤 `OWN_FETCH_LINGER_MS` 동안 남긴다(그동안도 주소 없는 스크립트가 보낸 요청만 뺀다).
pub(crate) struct OwnFetch<'a> {
    inner: &'a Inner,
    id: String,
}

/// 컨트롤러의 캐시 읽기가 끝난 뒤에도 표지를 남기는 시간.
const OWN_FETCH_LINGER_MS: u64 = 2_000;
/// 캐시 읽기 하나에 주는 가장 긴 시간(놓는 것을 놓쳐도 표지가 영영 남지 않게).
const OWN_FETCH_MAX_MS: u64 = 60_000;

impl Inner {
    pub(crate) fn own_fetch(&self, id: &str) -> OwnFetch<'_> {
        let until = now_ms() + OWN_FETCH_MAX_MS;
        let mut st = self.st.lock().unwrap();
        let e = st.own_fetch.entry(id.to_string()).or_default();
        *e = (*e).max(until);
        OwnFetch { inner: self, id: id.to_string() }
    }
}

impl Drop for OwnFetch<'_> {
    fn drop(&mut self) {
        let mut st = self.inner.st.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(until) = st.own_fetch.get_mut(&self.id) {
            *until = now_ms() + OWN_FETCH_LINGER_MS;
        }
    }
}

impl Transfers {
    /// `Network.requestWillBeSent`. 리다이렉트로 같은 요청이 다시 오면 시작 시각은 그대로 두고 메서드만 다시 본다.
    pub fn will_be_sent(&mut self, id: &str, ty: &str, method: &str, has_body: bool, now: u64) {
        if !counts(ty) {
            return;
        }
        let writes = has_body && is_write(method);
        match self.reqs.get_mut(id) {
            Some(r) => r.writes = writes,
            None => {
                let body = self.early_len.iter().position(|(r, _)| r == id).and_then(|i| self.early_len.remove(i)).map(|(_, len)| len);
                self.reqs.insert(
                    id.to_string(),
                    Req { start: now, writes, body, responded: false, window_start: now, window_bytes: 0, prev_bytes: 0, last_data: 0, quiet: false },
                );
            }
        }
    }

    /// `Network.requestWillBeSentExtraInfo`의 `Content-Length`. 요청 시작보다 먼저 올 수 있어, 아직 모르는 요청의 것은 잠시 들고 있는다.
    pub fn body_len(&mut self, id: &str, len: u64) {
        match self.reqs.get_mut(id) {
            Some(r) => r.body = Some(len),
            None => {
                self.early_len.push_back((id.to_string(), len));
                while self.early_len.len() > EARLY_LEN_KEEP {
                    self.early_len.pop_front();
                }
            }
        }
    }

    /// `Network.responseReceived`. 전송 표는 응답 상태를 보지 않는다(입력 중 표시를 푸는 근거는 `writes`가 따로 쥔다).
    pub fn response(&mut self, id: &str, now: u64) {
        let Some(r) = self.reqs.get_mut(id) else { return };
        r.responded = true;
        r.last_data = now;
    }

    /// `Network.dataReceived`.
    pub fn data(&mut self, id: &str, len: u64, now: u64, window_ms: u64) {
        let Some(r) = self.reqs.get_mut(id) else { return };
        if now.saturating_sub(r.window_start) > window_ms {
            r.prev_bytes = if now.saturating_sub(r.window_start) < 2 * window_ms { r.window_bytes } else { 0 };
            r.window_bytes = len;
            r.window_start = now;
        } else {
            r.window_bytes += len;
        }
        r.last_data = now;
    }

    /// 이 요청은 새 소식으로 세지 않는다: 비콘(`keepalive`)이거나 컨트롤러 자신의 캐시 읽기다.
    pub fn mark_quiet(&mut self, id: &str) {
        if let Some(r) = self.reqs.get_mut(id) {
            r.quiet = true;
        }
    }

    /// 스크립트의 요청(`fetch`·XHR)에 응답 본문이 `len`바이트 왔다: 새 소식을 받은 것인가. POST로 묻는 조회(GraphQL 읽기)도 응답 본문이 오면 센다.
    /// 비콘(`keepalive`)·컨트롤러 자신의 요청과 빈 응답, 모르는 요청(문서·그림·`sendBeacon`)은 아니다.
    pub fn news_arrived(&self, id: &str, len: u64) -> bool {
        len > 0 && self.reqs.get(id).is_some_and(|r| !r.quiet)
    }

    /// `Network.loadingFinished`·`loadingFailed`.
    pub fn done(&mut self, id: &str) {
        self.reqs.remove(id);
        self.realtime.remove(id);
    }

    /// 세션 `session`이 실시간 연결을 열었다(`Network.webSocketCreated`, 종류가 `EventSource`인 `requestWillBeSent`).
    pub fn realtime_opened(&mut self, id: &str, session: &str) {
        self.realtime.insert(id.to_string(), session.to_string());
    }

    /// 실시간 연결이 닫혔다(`Network.webSocketClosed`. EventSource는 `done`).
    pub fn realtime_closed(&mut self, id: &str) {
        self.realtime.remove(id);
    }

    /// 세션이 사라졌다(떨어진 워커·iframe, 죽은 렌더러): 그 세션이 연 실시간 연결은 닫혔다. 끝난 전용 워커는 열어 둔 WebSocket의 닫힘을 알리지 않고 떨어질 수 있어,
    /// 지우지 않으면 그 탭이 연결을 영영 쥔 것으로 보여 라이브 앱으로 남았다.
    pub fn drop_session(&mut self, session: &str) {
        self.realtime.retain(|_, s| s != session);
    }

    /// 열려 있는 실시간 연결(WebSocket·EventSource)이 있는가: 연결을 연 뒤 닫혔다는 알림이 아직 없다(라이브 앱 확인, `Inner::realtime_open`).
    pub fn realtime_open(&self) -> bool {
        !self.realtime.is_empty()
    }

    /// 새 문서로 이동했다: 진행 중이던 요청은 모두 취소됐다.
    pub fn clear(&mut self) {
        self.reqs.clear();
        self.realtime.clear();
    }

    /// 지금 끊으면 일이 사라지는 전송이 있는가.
    pub fn busy(&self, now: u64, l: &Limits) -> bool {
        self.reqs.values().any(|r| {
            let age = now.saturating_sub(r.start);
            if age >= l.stale_ms {
                return false;
            }
            // 올리는 중
            if r.writes && !r.responded {
                if r.body.is_some_and(|b| b >= l.big_body) {
                    return true;
                }
                if age >= l.slow_ms && age < l.long_poll_ms {
                    return true;
                }
            }
            // 받는 중인 스트림
            r.responded && now.saturating_sub(r.last_data) <= l.window_ms && r.window_bytes + r.prev_bytes >= l.stream_bytes
        })
    }

    /// 응답이 `long_poll_ms` 넘게 오지 않는 조회 요청(롱 폴링)이 열려 있는가: 서버가 소식을 기다리며 쥐고 있는 연결이다(라이브 앱의 신호, `focus::watch_target`).
    /// 본문을 올리는 요청은 롱 폴링이 아니고, 멈춘 것으로 친 요청(`stale_ms`)은 세지 않는다.
    pub fn long_polling(&self, now: u64, l: &Limits) -> bool {
        self.reqs.values().any(|r| {
            let age = now.saturating_sub(r.start);
            !r.writes && !r.responded && age >= l.long_poll_ms && age < l.stale_ms
        })
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.reqs.len()
    }

    #[cfg(test)]
    pub(crate) fn realtime_len(&self) -> usize {
        self.realtime.len()
    }
}

fn str_of<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    v.pointer(path).and_then(Value::as_str)
}

/// `Network` 이벤트 하나를 전송 표 `t`에 반영한다. 새 소식을 묻거나 받는 일이었는가(숨겨진 채 일한 흔적, `focus::note_hidden_activity`):
/// 조회 요청(`fetch`·XHR·EventSource)을 보냈거나, 스크립트의 요청(POST로 묻는 조회 포함)에 응답 본문이 도착하고 있다.
/// 비콘(`sendBeacon`, `keepalive` `fetch`)과 본문을 올리기만 하고 응답 본문이 없는 요청은 세지 않는다.
/// `own`: 컨트롤러가 지금 이 탭에서 캐시 읽기(`fetch`)를 돌리는 중이다(`OwnFetch`): 평가한 스크립트(주소 없는 스크립트)가 보낸 요청은 그것이다.
/// `session`: 이벤트가 온 세션(탭, 그 iframe 또는 전용 워커). 실시간 연결을 연 세션으로 적는다.
fn apply(t: &mut Transfers, session: &str, request: &str, method: &str, p: &Value, now: u64, window: u64, own: bool) -> bool {
    match method {
        "Network.requestWillBeSent" => {
            let req_method = str_of(p, "/request/method").unwrap_or("GET");
            let has_body = p.pointer("/request/hasPostData").and_then(Value::as_bool) == Some(true);
            let ty = str_of(p, "/type").unwrap_or("");
            t.will_be_sent(request, ty, req_method, has_body, now);
            if ty == "EventSource" {
                t.realtime_opened(request, session);
            }
            let quiet = keepalive(ty, p) || (own && from_evaluated_script(p));
            if quiet {
                t.mark_quiet(request);
            }
            reads_news(ty, req_method, has_body) && !quiet
        }
        "Network.requestWillBeSentExtraInfo" => {
            let len = p.get("headers").and_then(Value::as_object).and_then(|h| {
                h.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.as_str()).and_then(|v| v.trim().parse::<u64>().ok())
            });
            if let Some(len) = len {
                t.body_len(request, len);
            }
            false
        }
        "Network.responseReceived" => {
            t.response(request, now);
            false
        }
        "Network.dataReceived" => {
            let len = p.get("dataLength").and_then(Value::as_u64).unwrap_or(0);
            let news = t.news_arrived(request, len);
            t.data(request, len, now, window);
            news
        }
        "Network.loadingFinished" | "Network.loadingFailed" => {
            t.done(request);
            false
        }
        "Network.webSocketCreated" => {
            t.realtime_opened(request, session);
            false
        }
        "Network.webSocketClosed" => {
            t.realtime_closed(request);
            false
        }
        _ => false,
    }
}

/// 이 세션의 네트워크 일은 어느 탭의 것인가: 탭, 그 탭의 다른 프로세스 iframe, 그 둘이 띄운 전용 워커의 세션.
pub(crate) fn tab_of_any_session(st: &State, session: &str) -> Option<String> {
    st.tab_of_session.get(session).or_else(|| st.child_sessions.get(session)).or_else(|| st.worker_sessions.get(session)).cloned()
}

/// 탭의 iframe·전용 워커 세션이 떨어졌거나 그 렌더러가 죽었다(또는 탭 렌더러가 죽었다): 그 세션이 연 실시간 연결을 지운다(`Transfers::drop_session`).
/// 세션의 소속(`tab_of_any_session`)을 지우기 전에 부른다.
pub(crate) fn forget_session(st: &mut State, session: &str) {
    if let Some(t) = tab_of_any_session(st, session).and_then(|tab| st.transfers.get_mut(&tab)) {
        t.drop_session(session);
    }
}

impl Inner {
    /// 탭 세션(또는 그 iframe·전용 워커 세션)의 `Network` 이벤트 하나를 전송 표에 반영한다. 공유 워커에는 붙지 않으므로 그 일은 오지 않는다(`on_target_info`).
    pub(crate) fn note_transfer(&self, session: Option<&str>, method: &str, p: &Value) {
        let (Some(request), Some(session)) = (str_of(p, "/requestId"), session) else { return };
        let mut st = self.st.lock().unwrap();
        let Some(tab) = tab_of_any_session(&st, session) else { return };
        let window = st.tuning.transfer.window_ms;
        let now = now_ms();
        let own = st.own_fetch.get(&tab).is_some_and(|until| *until > now);
        if apply(st.transfers.entry(tab.clone()).or_default(), session, request, method, p, now, window, own) {
            crate::focus::note_hidden_activity(&mut st, &tab, now);
        }
    }

    /// 탭 세션(또는 그 iframe·전용 워커 세션)의 실시간 연결이 메시지를 받았다(`Network.webSocketFrameReceived`·`Network.eventSourceMessageReceived`): 숨겨진 채 일한 흔적이다.
    pub(crate) fn note_realtime_message(&self, session: Option<&str>) {
        let Some(session) = session else { return };
        let mut st = self.st.lock().unwrap();
        let Some(tab) = tab_of_any_session(&st, session) else { return };
        crate::focus::note_hidden_activity(&mut st, &tab, now_ms());
    }

    /// 이 탭에 끊으면 안 되는 전송이 있는가.
    pub(crate) fn transfers_busy(&self, id: &str) -> bool {
        let st = self.st.lock().unwrap();
        st.transfers.get(id).is_some_and(|t| t.busy(now_ms(), &st.tuning.transfer))
    }

    /// 이 탭이 `window.open`으로 연 팝업(로그인·결제 창)이 열려 있거나, 이 탭이 그런 팝업이고 연 탭이 있는가. 얼리면 팝업이 `postMessage`로 보내는 결과가 사라진다.
    /// 팝업이 보이는 동안은 항상, 숨겨졌으면 `Tuning::opener_hold_ms`까지만 지킨다(열어 두고 잊은 팝업이 영영 붙들지 않게).
    pub(crate) fn popup_pair(&self, id: &str) -> bool {
        let st = self.st.lock().unwrap();
        let (now, hold) = (now_ms(), st.tuning.opener_hold_ms);
        let in_use = |popup: &str| st.tabs.get(popup).is_some_and(|t| t.visible || now.saturating_sub(t.last_active) < hold);
        if st.popups.get(id).is_some_and(|opener| st.tabs.get(opener).is_some()) && in_use(id) {
            return true;
        }
        st.popups.iter().any(|(popup, opener)| opener == id && in_use(popup))
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const L: Limits = Limits { big_body: BIG_BODY, slow_ms: SLOW_MS, long_poll_ms: LONG_POLL_MS, stale_ms: STALE_MS, window_ms: STREAM_WINDOW_MS, stream_bytes: STREAM_BYTES };

    fn t_with(f: impl FnOnce(&mut Transfers)) -> Transfers {
        let mut t = Transfers::default();
        f(&mut t);
        t
    }

    #[test]
    fn only_fetch_and_xhr_are_tracked() {
        let t = t_with(|t| {
            t.will_be_sent("a", "Ping", "POST", true, 0);
            t.will_be_sent("b", "Image", "GET", false, 0);
            t.will_be_sent("c", "Document", "POST", true, 0);
            t.will_be_sent("d", "EventSource", "GET", false, 0);
        });
        assert_eq!(t.len(), 0);
    }

    /// 롱 폴링: 응답이 30초 넘게 안 오는 조회 요청만 소식을 기다리는 연결이다(막 시작한 요청·응답이 시작된 요청·올리는 요청·멈춘 요청은 아니다).
    #[test]
    fn only_a_get_without_a_response_for_a_long_time_is_long_polling() {
        let mut t = t_with(|t| {
            t.will_be_sent("poll", "Fetch", "GET", false, 1000);
            t.will_be_sent("up", "Fetch", "POST", true, 1000);
        });
        assert!(!t.long_polling(1000 + LONG_POLL_MS - 1, &L), "not yet 30 s");
        assert!(t.long_polling(1000 + LONG_POLL_MS, &L));
        t.done("poll");
        assert!(!t.long_polling(1000 + LONG_POLL_MS + 5000, &L), "the upload is not a long poll");
        t.will_be_sent("p2", "XHR", "GET", false, 0);
        t.response("p2", 10);
        assert!(!t.long_polling(LONG_POLL_MS + 5000, &L), "an answered request is not waiting");
        t.will_be_sent("old", "Fetch", "GET", false, 0);
        assert!(!t.long_polling(STALE_MS, &L), "a request stale for 10 minutes is dead, not polling");
    }

    /// 분석 비콘처럼 작은 본문이 금방 끝나는 요청은 막지 않는다. 같은 요청이 2초를 넘기면 오래 걸리는 쓰기다.
    #[test]
    fn small_quick_writes_do_not_block_but_slow_ones_do() {
        let mut t = t_with(|t| {
            t.will_be_sent("a", "Fetch", "POST", true, 1000);
            t.body_len("a", 300);
        });
        assert!(!t.busy(1500, &L), "a trivial beacon-like write");
        assert!(t.busy(3500, &L), "the same write after 2 s");
        t.done("a");
        assert!(!t.busy(3600, &L), "finished");
    }

    #[test]
    fn a_big_body_blocks_at_once_and_a_get_never_does() {
        let t = t_with(|t| {
            t.will_be_sent("up", "XHR", "PUT", true, 0);
            t.body_len("up", 5 * 1024 * 1024);
        });
        assert!(t.busy(10, &L), "an upload of 5 MB");
        // 오래 지난 큰 업로드도(롱 폴링이 아니다) 한도(10분) 전까지는 막는다
        assert!(t.busy(120_000, &L));
        assert!(!t.busy(STALE_MS + 1, &L), "a stuck request must not block forever");
        let g = t_with(|t| t.will_be_sent("g", "Fetch", "GET", false, 0));
        assert!(!g.busy(20_000, &L), "a plain GET is only a read");
    }

    #[test]
    fn a_long_poll_without_a_response_is_not_a_transfer() {
        let t = t_with(|t| t.will_be_sent("lp", "Fetch", "POST", true, 0));
        assert!(!t.busy(1_000, &L));
        assert!(t.busy(10_000, &L), "a slow write while it may still be saving");
        assert!(!t.busy(LONG_POLL_MS + 1, &L), "a request waiting for more than 30 s is a long poll");
    }

    #[test]
    fn a_stream_that_is_flowing_blocks_but_a_trickle_does_not() {
        let mut t = t_with(|t| t.will_be_sent("dl", "Fetch", "GET", false, 0));
        t.response("dl", 100);
        // 소식이 가끔 오는 스트림(SSE)
        t.data("dl", 200, 500, L.window_ms);
        t.data("dl", 200, 5_000, L.window_ms);
        assert!(!t.busy(5_100, &L), "a trickle of events");
        // 내려받기: 4초 사이에 16KB 넘게
        for i in 0..8 {
            t.data("dl", 4096, 6_000 + i * 100, L.window_ms);
        }
        assert!(t.busy(6_900, &L), "a flowing download");
        assert!(!t.busy(6_900 + L.window_ms + 1, &L), "the stream went quiet");
    }

    #[test]
    fn a_redirect_keeps_the_start_and_reconsiders_the_method() {
        let mut t = t_with(|t| {
            t.will_be_sent("r", "Fetch", "POST", true, 0);
        });
        // 303으로 GET이 됐다
        t.will_be_sent("r", "Fetch", "GET", false, 500);
        assert!(!t.busy(5_000, &L));
        let mut t = t_with(|t| t.will_be_sent("r", "Fetch", "POST", true, 0));
        t.will_be_sent("r", "Fetch", "POST", true, 500);
        assert!(t.busy(3_000, &L), "the start time is the first request's");
    }

    /// 크로미움은 `requestWillBeSentExtraInfo`를 `requestWillBeSent`보다 먼저 보내기도 한다(실측): 먼저 온 크기도 놓치지 않는다.
    #[test]
    fn a_content_length_that_arrives_first_is_kept() {
        let mut t = Transfers::default();
        t.body_len("up", 5 * 1024 * 1024);
        t.will_be_sent("up", "Fetch", "POST", true, 0);
        assert!(t.busy(10, &L), "the early size marks it as a big upload");
        // 관계 없는 요청의 크기가 많이 와도 메모리가 늘지 않는다
        for i in 0..200 {
            t.body_len(&format!("img{i}"), 1);
        }
        assert!(t.early_len.len() <= EARLY_LEN_KEEP);
    }

    /// 열려 있는 실시간 연결: WebSocket은 만들어진 때부터 닫혔다는 알림까지, EventSource는 요청을 보낸 때부터 끝나거나 실패할 때까지다. 새 문서로 가면 모두 닫혔다.
    #[test]
    fn websockets_and_event_sources_are_open_until_closed() {
        let mut t = Transfers::default();
        let ev = |t: &mut Transfers, id: &str, method: &str, p: Value| apply(t, "S", id, method, &p, 0, STREAM_WINDOW_MS, false);
        assert!(!t.realtime_open());
        ev(&mut t, "w", "Network.webSocketCreated", json!({ "requestId": "w", "url": "wss://chat.test/socket" }));
        assert!(t.realtime_open());
        ev(&mut t, "w", "Network.webSocketClosed", json!({ "requestId": "w", "timestamp": 1 }));
        assert!(!t.realtime_open());
        ev(&mut t, "s", "Network.requestWillBeSent", json!({ "requestId": "s", "type": "EventSource", "request": { "method": "GET" } }));
        assert!(t.realtime_open());
        ev(&mut t, "s", "Network.loadingFailed", json!({ "requestId": "s" }));
        assert!(!t.realtime_open());
        // 보통 조회는 실시간 연결이 아니다
        ev(&mut t, "f", "Network.requestWillBeSent", json!({ "requestId": "f", "type": "Fetch", "request": { "method": "GET" } }));
        assert!(!t.realtime_open());
        ev(&mut t, "w2", "Network.webSocketCreated", json!({ "requestId": "w2", "url": "wss://chat.test/socket" }));
        t.clear();
        assert!(!t.realtime_open());
    }

    /// 닫힘 알림 없이 사라진 세션(끝난 전용 워커, 죽은 iframe 렌더러)이 연 연결은 그 세션과 함께 지운다. 다른 세션이 연 연결은 남는다.
    #[test]
    fn a_gone_session_takes_its_connections_with_it() {
        let mut t = Transfers::default();
        let open = |t: &mut Transfers, session: &str, id: &str| apply(t, session, id, "Network.webSocketCreated", &json!({ "requestId": id }), 0, STREAM_WINDOW_MS, false);
        open(&mut t, "W", "w1");
        open(&mut t, "W", "w2");
        apply(&mut t, "S", "es", "Network.requestWillBeSent", &json!({ "requestId": "es", "type": "EventSource", "request": { "method": "GET" } }), 0, STREAM_WINDOW_MS, false);
        t.drop_session("W");
        assert!(t.realtime_open(), "the tab's own EventSource was dropped with the worker");
        t.drop_session("S");
        assert!(!t.realtime_open());
    }

    #[test]
    fn clear_forgets_everything_in_flight() {
        let mut t = t_with(|t| {
            t.will_be_sent("up", "XHR", "PUT", true, 0);
            t.body_len("up", BIG_BODY);
        });
        assert!(t.busy(1, &L));
        t.clear();
        assert!(!t.busy(1, &L));
    }

    /// 새 소식으로 세는 것: GET 조회를 보낸 것과, 스크립트의 요청에 응답 본문이 온 것(GraphQL처럼 POST로 묻는 조회 포함).
    /// 세지 않는 것: 본문을 올리기만 하고 응답 본문이 없는 요청, `sendBeacon`(`Ping`), `keepalive` `fetch`(요청 id를 로더 id로도 쓴다).
    #[test]
    fn post_reads_with_a_response_body_count_as_news_but_beacons_do_not() {
        let mut t = Transfers::default();
        let sent = |t: &mut Transfers, id: &str, ty: &str, method: &str, body: bool, loader: &str| {
            let p = json!({ "requestId": id, "loaderId": loader, "type": ty, "request": { "method": method, "hasPostData": body } });
            apply(t, "S", id, "Network.requestWillBeSent", &p, 0, STREAM_WINDOW_MS, false)
        };
        let data = |t: &mut Transfers, id: &str, len: u64| apply(t, "S", id, "Network.dataReceived", &json!({ "requestId": id, "dataLength": len }), 1, STREAM_WINDOW_MS, false);
        assert!(sent(&mut t, "g", "Fetch", "GET", false, "DOC"), "a GET read is news when sent");
        // GraphQL 읽기: 보낼 때는 모르지만 응답 본문이 오면 새 소식이다
        assert!(!sent(&mut t, "q", "Fetch", "POST", true, "DOC"));
        assert!(!data(&mut t, "q", 0), "an empty chunk is not news");
        assert!(data(&mut t, "q", 512), "a POST read that got a response body was not counted");
        assert!(!sent(&mut t, "x", "XHR", "POST", true, "DOC") && data(&mut t, "x", 40), "an XHR POST poll with a body");
        // 응답 본문이 없는 기록 전송은 끝까지 세지 않는다
        assert!(!sent(&mut t, "log", "Fetch", "POST", true, "DOC"));
        assert!(!apply(&mut t, "S", "log", "Network.loadingFinished", &json!({ "requestId": "log" }), 2, STREAM_WINDOW_MS, false));
        // `keepalive` 비콘: 응답 본문이 와도 세지 않는다(보낼 때도)
        assert!(!sent(&mut t, "k1", "Fetch", "POST", true, "k1") && !data(&mut t, "k1", 64), "a keepalive beacon counted as news");
        assert!(!sent(&mut t, "k2", "Fetch", "GET", false, "k2"), "a keepalive GET beacon counted as news");
        // `sendBeacon`은 전송 표에 들지도 않는다
        assert!(!sent(&mut t, "b", "Ping", "POST", true, "DOC") && !data(&mut t, "b", 64));
        // 컨트롤러가 캐시를 읽는 동안 주소 없는 스크립트(평가한 식)가 보낸 요청은 컨트롤러의 것이다. 페이지 스크립트의 요청은 그동안에도 센다
        let from = |url: &str, id: &str| json!({ "requestId": id, "loaderId": "DOC", "type": "Fetch", "request": { "method": "GET" }, "initiator": { "type": "script", "stack": { "callFrames": [{ "url": url }] } } });
        assert!(!apply(&mut t, "S", "own", "Network.requestWillBeSent", &from("", "own"), 3, STREAM_WINDOW_MS, true) && !data(&mut t, "own", 900), "the controller's own cache read counted as news");
        assert!(apply(&mut t, "S", "page", "Network.requestWillBeSent", &from("https://mail.test/app.js", "page"), 3, STREAM_WINDOW_MS, true));
        assert!(apply(&mut t, "S", "later", "Network.requestWillBeSent", &from("", "later"), 3, STREAM_WINDOW_MS, false), "a page eval outside the controller's read");
    }
}
