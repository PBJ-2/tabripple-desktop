//! App-owned compact request lifetime. A cancellation frame ends one request; EOF ends the session.
use super::*;
use crate::error::Res;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

const MAX_BUDGET: Duration = Duration::from_secs(60);

tokio::task_local! {
    static BUDGET: Budget;
    static WORKSPACE: Scope;
}

struct Scope {
    name: String,
    open_instance: Option<String>,
}

pub(crate) fn owns(name: &str) -> bool {
    WORKSPACE.try_with(|scope| scope.name == name).unwrap_or(false)
}

pub(crate) fn check_open_instance(current: Option<&str>) -> Res<()> {
    WORKSPACE.try_with(|scope| {
        if scope.open_instance.as_deref().is_some_and(|original| Some(original) != current) {
            return Err(RpcError::not_found("the workspace ended while this open was waiting"));
        }
        Ok(())
    }).unwrap_or(Ok(()))
}

struct Budget {
    end: watch::Sender<Option<Instant>>,
    committing: watch::Sender<bool>,
    interrupted: std::cell::Cell<bool>,
    original: Instant,
}

impl Budget {
    fn new(limit: Duration) -> Self {
        let original = Instant::now() + limit;
        Self { end: watch::channel(Some(original)).0, committing: watch::channel(false).0, interrupted: std::cell::Cell::new(false), original }
    }

    fn excluded(&self) -> Duration {
        self.end.borrow().expect("the request has left its approval wait").duration_since(self.original)
    }
}

pub(crate) struct ApprovalWait(Option<(Instant, Instant)>);

impl Drop for ApprovalWait {
    fn drop(&mut self) {
        if let Some((end, start)) = self.0 {
            let _ = BUDGET.try_with(|b| b.end.send_replace(Some(end + start.elapsed())));
        }
    }
}

/// Approval time includes waiting for the single dialog slot. A nested wait is already excluded.
pub(crate) fn pause_for_approval() -> ApprovalWait {
    ApprovalWait(BUDGET.try_with(|b| b.end.send_replace(None).map(|end| (end, Instant::now()))).ok().flatten())
}

pub(crate) struct Commit(Option<watch::Sender<bool>>);

impl Drop for Commit {
    fn drop(&mut self) {
        if let Some(active) = &self.0 {
            active.send_replace(false);
        }
    }
}

/// Once an input sequence enters Chromium it cannot be recalled. Drain that sequence before
/// reporting cancellation, but do not start one if the active-time deadline has already passed.
pub(crate) fn commit() -> Res<Commit> {
    BUDGET.try_with(|b| {
        if *b.committing.borrow() {
            return Ok(Commit(None));
        }
        if b.interrupted.get() {
            return Err(cancelled_error());
        }
        if b.end.borrow().is_some_and(|end| Instant::now() >= end) {
            return Err(timeout_error());
        }
        b.committing.send_replace(true);
        Ok(Commit(Some(b.committing.clone())))
    }).unwrap_or(Ok(Commit(None)))
}

async fn drain(mut committing: watch::Receiver<bool>) {
    let _ = committing.wait_for(|active| !*active).await;
}

fn timeout_error() -> RpcError {
    RpcError::new(Kind::Timeout, "script deadline reached; earlier actions may have completed, so check before retrying")
}

fn cancelled_error() -> RpcError {
    RpcError::failed("script request cancelled; earlier actions may have completed")
}

pub(crate) const METHOD: &str = "agent.script";
const CANCEL: &str = "agent.script.cancel";
type Reader = BufReader<tokio::net::unix::OwnedReadHalf>;
type Writer = tokio::sync::Mutex<tokio::net::unix::OwnedWriteHalf>;

#[cfg(any(feature = "script", test))]
pub(crate) fn cancel_request(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "method": CANCEL, "params": {"id": id}})
}

// read_until is cancellation-safe with the same buffer. Keep partial input when the
// running operation replies before the remainder of a cancellation frame arrives.
async fn read_frame(r: &mut Reader, line: &mut Vec<u8>) -> Option<Value> {
    let bound = MAX_LINE + 1 - line.len() as u64;
    (&mut *r).take(bound).read_until(b'\n', line).await.ok()?;
    if line.len() as u64 > MAX_LINE || line.last() != Some(&b'\n') {
        return None;
    }
    let value = serde_json::from_slice(line).ok();
    line.clear();
    value
}

pub(crate) fn script_workspace(client: &ClientId, chain: &[Proc], inherited: Option<&Inherited>, session: &str, nonce: u64) -> Res<(String, bool)> {
    use crate::agent::SCRIPT_PREFIX;
    use crate::pairing::fnv;
    let program = inherited.map_or(client.key.as_str(), |i| i.parent_key.as_str());
    let (key, ephemeral) = match session {
        "mcp" | "one-shot" => (format!("ephemeral\0{program}\0{nonce}"), true),
        "cli" => {
            let owner = crate::pairing::script_invoker_key(chain).ok_or_else(|| RpcError::invalid("no persistent CLI caller; use a one-shot session"))?;
            (format!("cli\0{owner}"), false)
        }
        name if name.starts_with("named.") => {
            let name = &name[6..];
            if name.is_empty() || name.len() > 23 || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
                return Err(RpcError::invalid("invalid script session name"));
            }
            (format!("named\0{program}\0{name}"), false)
        }
        _ => return Err(RpcError::invalid("invalid script session scope")),
    };
    Ok((format!("{SCRIPT_PREFIX}{:016x}", fnv(&key)), ephemeral))
}

pub(super) async fn handle(agent: &Arc<Agent>, r: &mut Reader, w: &Writer, client: &ClientId, chain: &[Proc], waiting: &Value, first: Value) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let session = first.pointer("/script/session").and_then(Value::as_str).unwrap_or("").to_owned();
    let mut request = first;
    let mut admission = None;
    let mut live = None;
    let mut workspace = None;
    // 이 연결이 그 작업공간을 쓰는 동안: 주인 프로세스(감싸는 실행기일 수 있다)가 끝나도 작업공간을 닫지 않는다(`State::script_owner_gone`)
    let mut using = None;
    let mut line = Vec::new();
    'session: loop {
        let id = request["id"].clone();
        let limit = request.pointer("/script/budget_ns").and_then(Value::as_u64).map(Duration::from_nanos).unwrap_or_default().min(MAX_BUDGET);
        let clock = Budget::new(limit);
        let outcome = BUDGET.scope(clock, async {
            let run = async {
                if request.pointer("/script/session").and_then(Value::as_str) != Some(session.as_str()) {
                    return Err(RpcError::invalid("script session cannot change on an open socket"));
                }
                if request["method"] != METHOD {
                    return Err(RpcError::invalid("expected a compact request"));
                }
                let method = request.pointer("/script/operation").and_then(Value::as_str).ok_or_else(|| RpcError::invalid("operation is required"))?;
                if !matches!(method, "tabs.open" | "tabs.list" | "tabs.close" | "workspace.close" | "page.current" |
                    "page.goto" | "page.back" | "page.wait" | "page.snapshot" | "page.read" | "page.click" |
                    "page.type" | "page.press" | "page.select" | "page.scroll" | "page.eval" | "page.dialog" |
                    crate::control::HANDOFF | crate::control::WAIT_CONTROL)
                {
                    return Err(RpcError::invalid("method is not available in a compact workspace"));
                }
                if admission.is_none() {
                    let allowed = agent.admit(client, chain, || {
                        if let Ok(w) = w.try_lock() { let _ = w.try_write(format!("{waiting}\n").as_bytes()); }
                    }).await;
                    admission = Some(match allowed {
                        Admission::Denied(why) => return Err(RpcError::denied(why)),
                        Admission::Allowed => None,
                        Admission::Inherited(i) => {
                            live = Some(agent.track_inherited(client, &i));
                            Some(i)
                        }
                    });
                }
                let inherited = admission.as_ref().and_then(Option::as_ref);
                if !agent.still_admitted(client, inherited) {
                    return Err(RpcError::denied("this client's approval is no longer valid"));
                }
                let (name, _) = match &workspace {
                    Some(scope) => scope,
                    None => {
                        let scope = script_workspace(client, chain, inherited, &session, nonce)?;
                        // `cli` 작업공간은 연결이 끝나도 남아 같은 에이전트의 다음 실행이 이어 쓴다: 그 에이전트 프로세스가 끝나면 닫는다
                        using = Some(agent.script_connection(&scope.0));
                        if session == "cli" {
                            agent.note_script_owner(&scope.0, chain);
                        }
                        workspace.insert(scope)
                    }
                };
                let mut params = request["params"].clone();
                let obj = params.as_object_mut().ok_or_else(|| RpcError::invalid("params must be an object"))?;
                for key in ["workspace", "name", "user_window", "foreground"] { obj.remove(key); }
                obj.insert(if method == "workspace.close" { "name" } else { "workspace" }.into(), json!(name));
                let open_instance = if method == "tabs.open" { agent.state.lock().unwrap().instance_of(name) } else { None };
                let scope = Scope { name: name.clone(), open_instance };
                let mut reply = WORKSPACE.scope(scope, agent.call_as(Some(client.clone()), method, params)).await?;
                if method == crate::control::HANDOFF {
                    reply["next"] = json!(if session == "one-shot" {
                        "The workspace stays open for the user. This one-shot command cannot resume it; after the user returns control, the normal idle limit applies."
                    } else {
                        "Tell the user what to do, then call waitControl() in this same session. Observe the page again before acting."
                    });
                }
                Ok(reply)
            };
            let (clock, committing) = BUDGET.with(|b| (b.end.subscribe(), b.committing.subscribe()));
            let interruption = async {
                let cancel = loop {
                    let Some(frame) = read_frame(r, &mut line).await else { break false };
                    if frame["method"] != CANCEL { break false; } // Out-of-order operation.
                    if frame.pointer("/params/id") == Some(&id) { break true; }
                };
                BUDGET.with(|b| b.interrupted.set(true));
                drain(committing.clone()).await;
                cancel
            };
            let timeout = async {
                expire(clock).await;
                drain(committing.clone()).await;
            };
            let result = tokio::select! {
                biased;
                cancel = interruption => if cancel { Err(cancelled_error()) } else { return None },
                _ = timeout => Err(timeout_error()),
                result = run => result,
            };
            let excluded = BUDGET.with(Budget::excluded).as_nanos() as u64;
            Some((result, excluded))
        }).await;
        let Some((result, excluded)) = outcome else { break };
        let mut reply = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e.to_json()}),
        };
        reply["script_paused_ns"] = json!(excluded);
        if !write_line(w, &reply).await { break; }
        loop {
            let Some(next) = read_frame(r, &mut line).await else { break 'session };
            if next["method"] != CANCEL {
                request = next;
                break;
            }
        }
    }
    if let Some((name, true)) = workspace.filter(|(name, _)| agent.control_refusal_named(name).is_none()) {
        // Reclaim only this connection's workspace. A handed-off workspace stays with the user.
        let scope = Scope { name: name.clone(), open_instance: None };
        let _ = WORKSPACE.scope(scope, agent.call_as(Some(client.clone()), "workspace.close", json!({"name": name}))).await;
    }
    drop(live);
    drop(using);
}

async fn expire(mut rx: watch::Receiver<Option<Instant>>) {
    loop {
        let end = *rx.borrow_and_update();
        match end {
            Some(end) => tokio::select! {
                biased;
                _ = rx.changed() => {},
                _ = tokio::time::sleep_until(end) => return,
            },
            None => { let _ = rx.changed().await; }
        }
    }
}
