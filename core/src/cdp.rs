//! CDP 클라이언트: 요청-응답 짝짓기와 이벤트 방송. 브라우저 수준 연결에서 flatten 세션(sessionId)으로 탭마다 말한다.
use crate::error::{Error, Result};
use crate::transport::Link;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, oneshot};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct Event {
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

type Pending = Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>;

struct PendingCall {
    inner: Arc<Inner>,
    id: u64,
}

impl Drop for PendingCall {
    fn drop(&mut self) {
        // A shorter caller deadline may drop the wait before CDP sends any reply.
        self.inner.pending.lock().unwrap().remove(&self.id);
    }
}

struct Inner {
    transport: Arc<dyn crate::transport::Transport>,
    next_id: AtomicU64,
    pending: Pending,
    events: broadcast::Sender<Event>,
    /// `TabRippleSync.*` notifications. Only a `SyncCdp` can subscribe.
    sync_events: broadcast::Sender<Event>,
    /// 세션마다 최근에 보낸 `Runtime.evaluate`·이동 명령의 이름과 시각(`recent_sends`). 이름만 담고 식의 내용·주소는 담지 않는다.
    sent: Mutex<HashMap<String, Vec<Sent>>>,
}

/// 보낸 명령 하나의 흔적: 시각, 종류(`evaluate`·`navigate`·…), 스크립트 이름(`js::script_name`, 평가가 아니면 빈 글).
#[derive(Debug, Clone)]
pub struct Sent {
    pub at: Instant,
    pub kind: &'static str,
    pub name: &'static str,
}

/// 흔적을 남길 명령 종류. 탭을 옮기거나 옮길 수 있는 명령만이다.
fn sent_kind(method: &str) -> Option<&'static str> {
    match method {
        "Runtime.evaluate" => Some("evaluate"),
        "Runtime.callFunctionOn" => Some("call-function"),
        "Page.navigate" => Some("navigate"),
        "Page.navigateToHistoryEntry" => Some("navigate-history"),
        "Page.reload" => Some("reload"),
        _ => None,
    }
}

/// 세션마다 남기는 흔적 수와 보관 시간. 오래된 것은 새 명령이 올 때 버린다.
const SENT_KEEP: usize = 16;
const SENT_TTL: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Cdp(Arc<Inner>);

impl Cdp {
    /// 받기 작업을 띄운다(tokio 런타임 안에서 부른다).
    pub fn start(link: Link) -> Cdp {
        let (events, _) = broadcast::channel(16384);
        let inner = Arc::new(Inner {
            transport: link.transport,
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            events,
            sync_events: broadcast::channel(1024).0,
            sent: Mutex::new(HashMap::new()),
        });
        let me = inner.clone();
        let mut rx = link.incoming;
        tokio::spawn(async move {
            while let Some(text) = rx.recv().await {
                me.dispatch(&text);
            }
            // 전송로가 끝났다: 기다리는 호출을 모두 깨운다
            let waiting: Vec<_> = me.pending.lock().unwrap().drain().collect();
            for (_, tx) in waiting {
                let _ = tx.send(Err(Error::Closed));
            }
        });
        Cdp(inner)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.0.events.subscribe()
    }

    /// 브라우저 수준(session=None) 또는 탭 세션으로 명령을 보내고 결과를 기다린다.
    pub async fn call(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        // The general controller (including agent operations) has no sync capability.
        if method.starts_with(SYNC_PREFIX) {
            return Err(Error::Protocol { code: -32601, message: "Sync methods are unavailable on the general controller".into() });
        }
        self.0.call(session, method, params).await
    }

    /// The sync-only handle onto this same pipe connection: it can call and hear only the `TabRippleSync` domain.
    /// Hand it to the sync engine alone; the general `Cdp` (and with it the agent) never reaches that domain.
    pub fn sync_channel(&self) -> SyncCdp {
        SyncCdp(self.0.clone())
    }

    #[cfg(test)]
    pub(crate) fn dispatch_for_tests(&self, text: &str) {
        self.0.dispatch(text);
    }

    pub async fn browser(&self, method: &str, params: Value) -> Result<Value> {
        self.call(None, method, params).await
    }

    /// 이 세션에 `within` 안에 보낸 평가·이동 명령(오래된 것부터). 이름과 종류만 있다. 탭이 스스로 `about:blank`로 간 일을 설명하는 진단 로그가 쓴다(`navlog`).
    pub fn recent_sends(&self, session: &str, within: Duration) -> Vec<Sent> {
        let now = Instant::now();
        self.0.sent.lock().unwrap().get(session).map(|v| v.iter().filter(|s| now.duration_since(s.at) <= within).cloned().collect()).unwrap_or_default()
    }

    pub async fn page(&self, session: &str, method: &str, params: Value) -> Result<Value> {
        self.call(Some(session), method, params).await
    }

    /// 탭 세션으로 명령을 지금 보내고, 답을 기다리는 일만 돌려준다. 이렇게 잇달아 보낸 명령은 서로의 답을 기다리지 않고 보낸 차례대로 세션에 닿는다
    /// (붙이기 직후 도구를 심는 명령을 한 번에 보내고 곧바로 출발시킬 때, `events::setup_session`).
    pub fn page_now(&self, session: &str, method: &str, params: Value) -> impl Future<Output = Result<Value>> + Send + use<> {
        let sent = (!method.starts_with(SYNC_PREFIX)).then(|| self.0.send(Some(session), method, params));
        async move {
            match sent {
                Some(reply) => reply.await,
                None => Err(Error::Protocol { code: -32601, message: "Sync methods are unavailable on the general controller".into() }),
            }
        }
    }
}

const SYNC_PREFIX: &str = "TabRippleSync.";

/// Capability handle for the browser's `TabRippleSync` CDP domain (see `sync_cdp` for the typed calls).
#[derive(Clone)]
pub struct SyncCdp(Arc<Inner>);

impl SyncCdp {
    /// Browser-level call. Anything outside the `TabRippleSync` domain is refused here, so this handle cannot drive tabs.
    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Value> {
        if !method.starts_with(SYNC_PREFIX) {
            return Err(Error::Protocol { code: -32601, message: "Only sync methods may be called on the sync channel".into() });
        }
        self.0.call(None, method, params).await
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.0.sync_events.subscribe()
    }
}

impl Inner {
    async fn call(self: &Arc<Self>, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        self.send(session, method, params).await
    }

    /// 명령을 지금 보내고(부르는 즉시) 답을 기다리는 일을 돌려준다. 기다리는 일을 버리면 답 자리도 지운다.
    fn send(self: &Arc<Self>, session: Option<&str>, method: &str, params: Value) -> impl Future<Output = Result<Value>> + Send + use<> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let pending = PendingCall { inner: self.clone(), id };
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
            self.note_sent(s, method, &msg["params"]);
        }
        let sent = self.transport.send(msg.to_string());
        let started = std::time::Instant::now();
        let (method, session) = (method.to_string(), session.map(String::from));
        async move {
            let _pending = pending;
            sent?;
            let result = match tokio::time::timeout(CALL_TIMEOUT, rx).await {
                Ok(Ok(r)) => r,
                Ok(Err(_)) => Err(Error::Closed),
                Err(_) => Err(Error::Timeout(method.clone())),
            };
            // 진단 로그: 실패했거나 1초 넘게 걸린 호출만 남긴다. 요청 값은 남기지 않는다(동기화 호출에는 비밀번호가 실린다).
            if result.is_err() || started.elapsed().as_secs() >= 1 {
                let err = result.as_ref().err().map(|e| e.to_string()).unwrap_or_default();
                crate::trace::log(format!("cdp {method} session={session:?} took {}ms {err}", started.elapsed().as_millis()));
            }
            result
        }
    }

    fn note_sent(&self, session: &str, method: &str, params: &Value) {
        let Some(kind) = sent_kind(method) else { return };
        let name = if kind == "evaluate" { crate::js::script_name(params.get("expression").and_then(Value::as_str).unwrap_or("")) } else { "" };
        let now = Instant::now();
        let mut all = self.sent.lock().unwrap();
        let v = all.entry(session.to_string()).or_default();
        v.retain(|s| now.duration_since(s.at) <= SENT_TTL);
        if v.len() >= SENT_KEEP {
            v.remove(0);
        }
        v.push(Sent { at: now, kind, name });
        // 닫힌 세션의 흔적이 쌓이지 않게: 세션이 많이 쌓였을 때만 기한이 지난 것을 쓸어 낸다
        if all.len() > 256 {
            all.retain(|_, v| v.last().is_some_and(|s| now.duration_since(s.at) <= SENT_TTL));
        }
    }

    fn dispatch(&self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else { return };
        if let Some(id) = v.get("id").and_then(Value::as_u64) {
            let Some(tx) = self.pending.lock().unwrap().remove(&id) else { return };
            let res = match v.get("error") {
                Some(e) => Err(Error::Protocol {
                    code: e.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: e.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
                }),
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = tx.send(res);
        } else if let Some(method) = v.get("method").and_then(Value::as_str) {
            // Sync notifications belong to a dedicated consumer, never the public event bus.
            if method.starts_with(SYNC_PREFIX) {
                let _ = self.sync_events.send(Event { session: None, method: method.to_string(), params: v.get("params").cloned().unwrap_or(Value::Null) });
                return;
            }
            let _ = self.events.send(Event {
                session: v.get("sessionId").and_then(Value::as_str).map(String::from),
                method: method.to_string(),
                params: v.get("params").cloned().unwrap_or(Value::Null),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakebrowser::{FakeBrowser, Reply};

    #[tokio::test]
    async fn sync_traffic_is_not_shared_with_general_controller_clients() {
        let (browser, link) = FakeBrowser::new();
        let cdp = Cdp::start(link);
        let method = "TabRippleSync.getLogins";
        assert!(matches!(cdp.browser(method, json!({})).await, Err(Error::Protocol { code: -32601, .. })));
        assert!(browser.calls(method).is_empty());
        let mut events = cdp.subscribe();
        cdp.0.dispatch(r#"{"method":"TabRippleSync.loginsChanged","params":{}}"#);
        cdp.0.dispatch(r#"{"method":"Target.targetCreated","params":{}}"#);
        assert_eq!(events.try_recv().unwrap().method, "Target.targetCreated");
    }

    #[tokio::test]
    async fn dropping_a_cdp_wait_unregisters_the_request() {
        let (browser, link) = FakeBrowser::new();
        browser.set_hook(|r| (r.method == "Runtime.evaluate").then_some(Reply::Pending));
        let cdp = Cdp::start(link);
        {
            let mut waiting = std::pin::pin!(cdp.page("page", "Runtime.evaluate", json!({"awaitPromise": true})));
            std::future::poll_fn(|cx| {
                assert!(waiting.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            }).await;
            assert_eq!(cdp.0.pending.lock().unwrap().len(), 1);
        }
        assert!(cdp.0.pending.lock().unwrap().is_empty());
        assert!(cdp.browser("Target.getTargets", json!({})).await.is_ok());
    }
}
