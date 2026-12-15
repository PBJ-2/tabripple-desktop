//! 읽기 세션(`tabripple-read-session`)의 가져오기 통로: 부모의 가져오기 중개자와 fd 4(요청)·fd 3(답)의 기존 틀로 말한다.
//! 틀(`tabripple-light-broker`의 `wire`)과 중개자의 공개 API는 바꾸지 않는다. 통로가 지켜야 할 규칙을 이 adapter가 직접 검사한다.
//!
//! - 요청 번호: 헬퍼가 정한다. 번호가 바닥나면(`u32`를 다 쓰면) 새 요청을 보내지 않고 통로를 깨진 것으로 본다.
//!   답이 오기 전에 같은 번호를 다시 쓰지 않는다(중개자는 이를 위반으로 닫는다).
//! - 답 검사: 버전이 다르거나, 보낸 적 없는 번호이거나, 이미 받은 번호를 또 주거나, 상태가 없는 답은 통로 위반이다.
//!   통로가 깨지면 기다리던 요청과 이후 요청이 모두 `PortError::Channel`로 끝난다(읽기를 실패시킨다).
//! - 취소: wire에는 취소 틀이 없다. 요청 future를 버리면 그 번호를 "취소됨"으로 기록해 두고, 중개자가 뒤늦게 주는 답은 버린다.
//!   취소된 번호도 답이 올 때까지는 중개자에게 처리 중인 요청이므로 한도에 센다.
//! - 한도: 처리 중인 요청 수(대기 중 + 취소됨)와 받은 본문의 누적 바이트. 넘는 요청은 보내지 않고 그 요청만 실패한다.
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tabripple_light_broker::wire::{self, FetchReply, FetchRequest};
use tabripple_read_session::{FetchPort, PortError, PortFuture, PortRequest, PortResponse};
use tokio::sync::oneshot;

type Reply = Result<PortResponse, PortError>;

#[derive(Clone, Copy, Debug)]
pub struct PortLimits {
    /// 중개자에게 처리 중인 요청 수(답을 기다리는 것 + 취소됐지만 답이 아직 안 온 것).
    pub max_outstanding: usize,
    /// 받은 응답 본문의 누적 바이트(중개자의 합계 상한과 같다).
    pub max_total_bytes: u64,
}

impl Default for PortLimits {
    fn default() -> Self {
        PortLimits { max_outstanding: 8, max_total_bytes: 128 * 1024 * 1024 }
    }
}

#[derive(Default)]
struct Shared {
    /// 답을 기다리는 요청.
    pending: HashMap<u32, oneshot::Sender<Reply>>,
    /// 취소됐지만 중개자의 답이 아직 안 온 번호.
    cancelled: HashSet<u32>,
    /// 다음에 쓸 번호. `None`이면 번호가 바닥났다.
    next: Option<u32>,
    /// 한 번이라도 쓴 번호의 상한(이 값 미만만 보낸 적이 있다).
    issued_below: u32,
    first: u32,
    bytes: u64,
    /// 통로가 깨진 사유.
    broken: Option<String>,
}

impl Shared {
    fn break_channel(&mut self, why: &str) {
        if self.broken.is_none() {
            self.broken = Some(why.to_string());
        }
        for (_, tx) in self.pending.drain() {
            let _ = tx.send(Err(PortError::Channel(why.to_string())));
        }
        self.cancelled.clear();
    }
}

pub struct BrokerPort {
    shared: Arc<Mutex<Shared>>,
    out: Mutex<mpsc::Sender<Vec<u8>>>,
    limits: PortLimits,
}

/// 요청 future를 버리면(취소) 번호를 취소됨으로 옮긴다.
struct Guard {
    shared: Arc<Mutex<Shared>>,
    id: u32,
    done: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Ok(mut s) = self.shared.lock() {
            if s.pending.remove(&self.id).is_some() && s.broken.is_none() {
                s.cancelled.insert(self.id);
            }
        }
    }
}

impl BrokerPort {
    /// 부모가 물려준 통로(답을 읽는 fd, 요청을 쓰는 fd)로 시작한다. fd가 열려 있지 않으면 오류.
    pub fn from_fds(reply_fd: i32, request_fd: i32, limits: PortLimits) -> std::io::Result<BrokerPort> {
        for fd in [reply_fd, request_fd] {
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
                return Err(std::io::Error::other(format!("the fetch broker channel (fd {fd}) is not open")));
            }
            // 이 헬퍼가 무엇을 띄우더라도(샌드박스가 막지만) 통로는 물려주지 않는다
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        let reader = unsafe { File::from_raw_fd(reply_fd) };
        let writer = unsafe { File::from_raw_fd(request_fd) };
        BrokerPort::from_streams(reader, writer, limits, 1)
    }

    /// 읽기·쓰기 흐름 한 쌍으로 시작한다(시험은 소켓 쌍을 쓴다). `first_id`는 첫 요청 번호다.
    pub fn from_streams(
        mut reader: impl Read + Send + 'static,
        mut writer: impl Write + Send + 'static,
        limits: PortLimits,
        first_id: u32,
    ) -> std::io::Result<BrokerPort> {
        let shared = Arc::new(Mutex::new(Shared { next: Some(first_id), issued_below: first_id, first: first_id, ..Shared::default() }));
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let s = shared.clone();
        std::thread::Builder::new().name("port-write".into()).spawn(move || {
            for frame in rx {
                if writer.write_all(&frame).and_then(|_| writer.flush()).is_err() {
                    if let Ok(mut s) = s.lock() {
                        s.break_channel("the fetch broker channel is closed");
                    }
                    return;
                }
            }
        })?;
        let s = shared.clone();
        std::thread::Builder::new().name("port-read".into()).spawn(move || loop {
            let (head, body) = match wire::read_frame(&mut reader, wire::MAX_REPLY_HEADER_BYTES, wire::MAX_REPLY_BODY_BYTES) {
                Ok(f) => f,
                Err(e) => {
                    if let Ok(mut s) = s.lock() {
                        s.break_channel(&format!("the fetch broker channel is closed ({e})"));
                    }
                    return;
                }
            };
            let mut s = match s.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            if !deliver(&mut s, &head, body) {
                return;
            }
        })?;
        Ok(BrokerPort { shared, out: Mutex::new(tx), limits })
    }

    /// 지금 처리 중인 요청 수(대기 + 취소됐지만 답이 안 온 것).
    pub fn outstanding(&self) -> usize {
        self.shared.lock().map(|s| s.pending.len() + s.cancelled.len()).unwrap_or(0)
    }

    /// 중개자가 취소된 요청에 아직 답하지 않은 수.
    pub fn cancelled_outstanding(&self) -> usize {
        self.shared.lock().map(|s| s.cancelled.len()).unwrap_or(0)
    }

    pub fn received_bytes(&self) -> u64 {
        self.shared.lock().map(|s| s.bytes).unwrap_or(0)
    }

    /// 통로가 깨졌다면 그 사유.
    pub fn broken(&self) -> Option<String> {
        self.shared.lock().ok().and_then(|s| s.broken.clone())
    }

    fn encode(id: u32, req: &PortRequest) -> Result<Vec<u8>, PortError> {
        if req.body.len() > wire::MAX_REQUEST_BODY_BYTES {
            return Err(PortError::Request(format!("the request body is over the {} byte limit", wire::MAX_REQUEST_BODY_BYTES)));
        }
        let head = FetchRequest {
            v: wire::VERSION,
            id,
            method: req.method.clone(),
            url: req.url.clone(),
            headers: req.headers.clone(),
            credentials: req.credentials,
            timeout_ms: req.timeout.as_millis().min(u64::MAX as u128) as u64,
            max_bytes: req.max_bytes.map(|m| m as u64),
        };
        let head = serde_json::to_vec(&head).map_err(|e| PortError::Request(e.to_string()))?;
        if head.len() > wire::MAX_REQUEST_HEADER_BYTES {
            return Err(PortError::Request("the request headers are too large".into()));
        }
        Ok(wire::encode_frame(&head, &req.body))
    }
}

/// 답 하나를 검사해 기다리는 요청에 전한다. 통로 위반이면 통로를 깨고 `false`.
fn deliver(s: &mut Shared, head: &[u8], body: Vec<u8>) -> bool {
    let reply: FetchReply = match serde_json::from_slice(head) {
        Ok(r) => r,
        Err(_) => {
            s.break_channel("the fetch broker sent an unreadable reply");
            return false;
        }
    };
    if reply.v != wire::VERSION {
        s.break_channel(&format!("the fetch broker sent protocol version {}", reply.v));
        return false;
    }
    let id = reply.id;
    // 보낸 적 없는 번호(첫 번호보다 앞이거나 아직 안 쓴 번호)
    let issued = id >= s.first && (id < s.issued_below || s.next.is_none());
    if !issued {
        s.break_channel(&format!("the fetch broker answered request {id} which was never sent"));
        return false;
    }
    s.bytes = s.bytes.saturating_add(body.len() as u64);
    if s.cancelled.remove(&id) {
        // 취소된 요청의 늦은 답: 버린다(받은 바이트는 중개자의 합계에 이미 들어갔으므로 센다)
        return true;
    }
    let Some(tx) = s.pending.remove(&id) else {
        s.break_channel(&format!("the fetch broker answered request {id} twice"));
        return false;
    };
    let result = match reply.error {
        Some(e) => Err(PortError::Request(e)),
        None if reply.status == 0 => {
            s.break_channel("the fetch broker gave no status");
            return false;
        }
        None => Ok(PortResponse { status: reply.status, headers: reply.headers.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect(), body }),
    };
    let _ = tx.send(result);
    true
}

impl FetchPort for BrokerPort {
    fn broken(&self) -> Option<String> {
        // 요청이 하나도 나가 있지 않을 때 온 위반(이미 끝난 번호의 두 번째 답, 취소된 요청에 온 다른 버전의 답)도 여기서 알린다
        BrokerPort::broken(self)
    }

    fn outstanding(&self) -> Option<(usize, usize)> {
        // 취소됐지만 답이 아직 오지 않은 요청도 통로의 자리를 쥔다(`send`가 같은 합으로 상한을 따진다)
        let s = self.shared.lock().ok()?;
        Some((s.pending.len() + s.cancelled.len(), self.limits.max_outstanding))
    }

    fn send(&self, req: PortRequest) -> PortFuture {
        let fail = |e: PortError| -> PortFuture { Box::pin(async move { Err(e) }) };
        let (id, rx) = {
            let Ok(mut s) = self.shared.lock() else { return fail(PortError::Channel("the fetch broker channel state is poisoned".into())) };
            if let Some(why) = &s.broken {
                return fail(PortError::Channel(why.clone()));
            }
            if s.bytes >= self.limits.max_total_bytes {
                return fail(PortError::Request("the response byte budget of this read is used up".into()));
            }
            if s.pending.len() + s.cancelled.len() >= self.limits.max_outstanding {
                return fail(PortError::Request(format!("too many outstanding requests ({})", self.limits.max_outstanding)));
            }
            let Some(id) = s.next else {
                s.break_channel("the request id space is used up");
                return fail(PortError::Channel("the request id space is used up".into()));
            };
            // 같은 번호가 아직 처리 중이면 쓰지 않는다(번호가 한 바퀴 돌아도 겹치지 않게)
            if s.pending.contains_key(&id) || s.cancelled.contains(&id) {
                s.break_channel(&format!("request id {id} is still in flight"));
                return fail(PortError::Channel(format!("request id {id} is still in flight")));
            }
            let frame = match BrokerPort::encode(id, &req) {
                Ok(f) => f,
                Err(e) => return fail(e),
            };
            let (tx, rx) = oneshot::channel();
            s.next = id.checked_add(1);
            s.issued_below = s.issued_below.max(id.saturating_add(1));
            s.pending.insert(id, tx);
            let sent = self.out.lock().map(|o| o.send(frame).is_ok()).unwrap_or(false);
            if !sent {
                s.break_channel("the fetch broker channel is closed");
                return fail(PortError::Channel("the fetch broker channel is closed".into()));
            }
            (id, rx)
        };
        let guard = Guard { shared: self.shared.clone(), id, done: false };
        // 중개자가 시간 상한을 지키지만, 답이 끝내 오지 않아도 엔진이 묶이지 않게 여기서도 기다림을 끊는다
        let wait = req.timeout + Duration::from_secs(5);
        let shared = self.shared.clone();
        Box::pin(async move {
            // 구조체 전체를 옮겨 담는다(필드만 캡처되면 Guard가 future가 만들어지자마자 버려져 곧바로 취소로 기록된다)
            let mut guard = guard;
            match tokio::time::timeout(wait, rx).await {
                Ok(Ok(r)) => {
                    guard.done = true;
                    r
                }
                Ok(Err(_)) => {
                    guard.done = true;
                    let why = shared.lock().ok().and_then(|s| s.broken.clone()).unwrap_or_else(|| "the fetch broker channel is closed".into());
                    Err(PortError::Channel(why))
                }
                // 답이 안 왔다: 이 요청만 실패시키고 번호는 취소됨으로 둔다(늦게 오면 버린다)
                Err(_) => Err(PortError::Request("the fetch broker did not answer in time".into())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::rc::Rc;

    fn frame_for(reply: &FetchReply, body: &[u8]) -> Vec<u8> {
        wire::encode_frame(&serde_json::to_vec(reply).unwrap(), body)
    }

    fn ok_reply(id: u32) -> FetchReply {
        FetchReply { v: wire::VERSION, id, status: 200, headers: vec![("Content-Type".into(), "text/plain".into())], error: None }
    }

    /// 헬퍼 쪽 `BrokerPort`와, 중개자 역할을 하는 시험 쪽 끝(요청을 읽고 답을 쓴다).
    struct Rig {
        port: Rc<BrokerPort>,
        from_port: UnixStream,
        to_port: UnixStream,
    }

    fn rig(limits: PortLimits, first_id: u32) -> Rig {
        let (req_a, req_b) = UnixStream::pair().unwrap();
        let (rep_a, rep_b) = UnixStream::pair().unwrap();
        let port = Rc::new(BrokerPort::from_streams(rep_b, req_a, limits, first_id).unwrap());
        Rig { port, from_port: req_b, to_port: rep_a }
    }

    fn req(path: &str) -> PortRequest {
        PortRequest { method: "GET".into(), url: format!("https://a.test{path}"), headers: vec![], body: vec![], credentials: true, timeout: Duration::from_secs(5), max_bytes: None }
    }

    fn read_request(s: &mut UnixStream) -> FetchRequest {
        let (head, _) = wire::read_frame(s, wire::MAX_REQUEST_HEADER_BYTES, wire::MAX_REQUEST_BODY_BYTES).unwrap();
        serde_json::from_slice(&head).unwrap()
    }

    fn run<T>(f: impl std::future::Future<Output = T>) -> T {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio::task::LocalSet::new().block_on(&rt, f)
    }

    #[test]
    fn a_request_gets_its_own_answer_and_the_broker_sees_the_wire_request() {
        let mut r = rig(PortLimits::default(), 1);
        let fut = r.port.send(req("/x"));
        let q = read_request(&mut r.from_port);
        assert_eq!((q.id, q.method.as_str(), q.url.as_str(), q.credentials, q.v), (1, "GET", "https://a.test/x", true, wire::VERSION));
        r.to_port.write_all(&frame_for(&ok_reply(1), b"hello")).unwrap();
        let resp = run(fut).unwrap();
        assert_eq!((resp.status, resp.body.as_slice()), (200, b"hello".as_slice()));
        assert_eq!(resp.headers, vec![("content-type".to_string(), "text/plain".to_string())], "header names are lowercased");
        assert_eq!(r.port.outstanding(), 0);
        assert_eq!(r.port.received_bytes(), 5);
        // 요청이 정한 본문 상한은 중개자에게 그대로 간다(없으면 칸이 없다)
        assert_eq!(q.max_bytes, None);
        let fut = r.port.send(PortRequest { max_bytes: Some(2_097_152), ..req("/sheet.css") });
        let q = read_request(&mut r.from_port);
        assert_eq!(q.max_bytes, Some(2_097_152));
        r.to_port.write_all(&frame_for(&ok_reply(q.id), b"")).unwrap();
        assert!(run(fut).is_ok());
    }

    #[test]
    fn a_refused_request_fails_only_that_request() {
        let mut r = rig(PortLimits::default(), 1);
        let fut = r.port.send(req("/blocked"));
        let q = read_request(&mut r.from_port);
        r.to_port.write_all(&frame_for(&FetchReply::failed(q.id, "blocked by policy"), b"")).unwrap();
        assert_eq!(run(fut).err(), Some(PortError::Request("blocked by policy".into())));
        // 통로는 멀쩡하다
        let fut = r.port.send(req("/ok"));
        let q = read_request(&mut r.from_port);
        r.to_port.write_all(&frame_for(&ok_reply(q.id), b"")).unwrap();
        assert!(run(fut).is_ok());
        assert!(r.port.broken().is_none());
    }

    #[test]
    fn a_cancelled_request_keeps_its_id_busy_and_its_late_answer_is_dropped() {
        let mut r = rig(PortLimits::default(), 1);
        let fut = r.port.send(req("/slow"));
        let q = read_request(&mut r.from_port);
        drop(fut);
        assert_eq!((r.port.outstanding(), r.port.cancelled_outstanding()), (1, 1), "the broker still works on it");
        // 다음 요청은 다른 번호를 쓴다
        let next = r.port.send(req("/next"));
        let q2 = read_request(&mut r.from_port);
        assert_ne!(q.id, q2.id);
        // 늦은 답은 버려지고 통로는 멀쩡하며, 다음 요청의 답은 제 주인에게 간다
        r.to_port.write_all(&frame_for(&ok_reply(q.id), b"late")).unwrap();
        r.to_port.write_all(&frame_for(&ok_reply(q2.id), b"fresh")).unwrap();
        let resp = run(next).unwrap();
        assert_eq!(resp.body, b"fresh");
        assert!(r.port.broken().is_none());
        assert_eq!(r.port.cancelled_outstanding(), 0);
        // 같은 번호의 답이 또 오면 위반이다
        r.to_port.write_all(&frame_for(&ok_reply(q.id), b"again")).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(r.port.broken().unwrap().contains("twice"));
    }

    #[test]
    fn the_outstanding_request_cap_counts_cancelled_requests_too() {
        let mut r = rig(PortLimits { max_outstanding: 2, ..PortLimits::default() }, 1);
        let a = r.port.send(req("/a"));
        let b = r.port.send(req("/b"));
        read_request(&mut r.from_port);
        read_request(&mut r.from_port);
        // 한도에 닿으면 보내지 않고 그 요청만 실패한다
        assert!(matches!(run(r.port.send(req("/c"))), Err(PortError::Request(m)) if m.contains("outstanding")));
        // 취소해도 중개자의 답이 오기 전까지는 자리가 비지 않는다
        drop(a);
        assert!(matches!(run(r.port.send(req("/d"))), Err(PortError::Request(_))));
        assert!(r.port.broken().is_none());
        drop(b);
    }

    #[test]
    fn the_cumulative_byte_budget_stops_further_requests() {
        let mut r = rig(PortLimits { max_total_bytes: 10, ..PortLimits::default() }, 1);
        let fut = r.port.send(req("/big"));
        let q = read_request(&mut r.from_port);
        r.to_port.write_all(&frame_for(&ok_reply(q.id), &[b'x'; 12])).unwrap();
        assert!(run(fut).is_ok(), "the answer that crosses the budget is still delivered");
        assert!(matches!(run(r.port.send(req("/next"))), Err(PortError::Request(m)) if m.contains("byte budget")));
        assert!(r.port.broken().is_none());
    }

    #[test]
    fn a_wrong_version_an_unknown_id_or_a_garbled_reply_breaks_the_channel() {
        for case in 0..4 {
            let mut r = rig(PortLimits::default(), 1);
            let fut = r.port.send(req("/x"));
            let q = read_request(&mut r.from_port);
            let bytes = match case {
                0 => frame_for(&FetchReply { v: wire::VERSION + 1, ..ok_reply(q.id) }, b""),
                1 => frame_for(&ok_reply(q.id + 40), b""),
                2 => wire::encode_frame(b"not json", b""),
                _ => frame_for(&FetchReply { status: 0, ..ok_reply(q.id) }, b""),
            };
            r.to_port.write_all(&bytes).unwrap();
            assert!(matches!(run(fut), Err(PortError::Channel(_))), "case {case}");
            assert!(matches!(run(r.port.send(req("/y"))), Err(PortError::Channel(_))), "case {case}: later requests fail too");
        }
    }

    #[test]
    fn a_closed_channel_fails_waiting_and_later_requests() {
        let mut r = rig(PortLimits::default(), 1);
        let fut = r.port.send(req("/x"));
        read_request(&mut r.from_port);
        drop(r.to_port);
        assert!(matches!(run(fut), Err(PortError::Channel(_))));
        assert!(matches!(run(r.port.send(req("/y"))), Err(PortError::Channel(_))));
    }

    #[test]
    fn the_request_id_space_runs_out_instead_of_wrapping() {
        let mut r = rig(PortLimits::default(), u32::MAX);
        let fut = r.port.send(req("/last"));
        let q = read_request(&mut r.from_port);
        assert_eq!(q.id, u32::MAX);
        r.to_port.write_all(&frame_for(&ok_reply(q.id), b"")).unwrap();
        assert!(run(fut).is_ok(), "the last id still works");
        assert!(matches!(run(r.port.send(req("/over"))), Err(PortError::Channel(m)) if m.contains("id space")));
    }

    /// 통로 위반이 요청이 나가 있지 않을 때 와도 읽기 전체가 실패해야 한다(중개자가 문서 답을 준 직후에 두 번째 답이나 엉뚱한 버전의 답을 보낸다).
    #[test]
    fn a_wire_violation_after_the_last_answer_fails_the_whole_read() {
        use tabripple_read_session::{read, ReadConfig, ReadError, ReadJob, SessionConfig};
        for case in 0..2 {
            let r = rig(PortLimits::default(), 1);
            let mut to_port = r.to_port.try_clone().unwrap();
            let mut from_port = r.from_port.try_clone().unwrap();
            let broker = std::thread::spawn(move || {
                let q = read_request(&mut from_port);
                let doc = FetchReply { headers: vec![("Content-Type".into(), "text/html".into())], ..ok_reply(q.id) };
                let mut bytes = frame_for(&doc, b"<!doctype html><title>t</title><p>hi</p>");
                // 같은 번호의 두 번째 답(case 0) 또는 다른 버전의 답(case 1)이 정상 답 바로 뒤에 붙는다
                let bad = if case == 0 { ok_reply(q.id) } else { FetchReply { v: wire::VERSION + 1, ..ok_reply(q.id) } };
                bytes.extend(frame_for(&bad, b""));
                to_port.write_all(&bytes).unwrap();
            });
            let job = ReadJob { url: url::Url::parse("https://a.test/").unwrap(), timeout: Duration::from_secs(5), settle: Duration::from_millis(200) };
            let cfg = ReadConfig { session: SessionConfig { virtual_time: true, ..Default::default() }, ..ReadConfig::default() };
            let port: Rc<dyn FetchPort> = r.port.clone();
            let out = run(read(job, port, cfg));
            broker.join().unwrap();
            assert!(matches!(&out, Err(ReadError::Channel(_))), "case {case}: {:?}", out.err());
            assert!(r.port.broken().is_some(), "case {case}");
        }
    }

    #[test]
    fn oversized_request_bodies_are_refused_without_touching_the_channel() {
        let r = rig(PortLimits::default(), 1);
        let mut big = req("/post");
        big.method = "POST".into();
        big.body = vec![0; wire::MAX_REQUEST_BODY_BYTES + 1];
        assert!(matches!(run(r.port.send(big)), Err(PortError::Request(_))));
        assert!(r.port.broken().is_none());
        assert_eq!(r.port.outstanding(), 0);
    }
}
