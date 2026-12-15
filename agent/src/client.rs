//! 소켓 클라이언트(블로킹): CLI와 MCP 서버가 쓴다. 요청마다 한 번 연결해도 되고, 한 연결로 여러 번 불러도 된다.
use crate::error::{Kind, RpcError};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 앱 기본 데이터 폴더(`TABRIPPLE_DATA_DIR`이 있으면 그것).
pub fn default_profile_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("TABRIPPLE_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/TabRipple Desktop")
}

/// 소켓 경로: `TABRIPPLE_SOCKET` > 기본 데이터 폴더.
pub fn default_socket() -> PathBuf {
    if let Some(s) = std::env::var_os("TABRIPPLE_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(s);
    }
    crate::server::socket_path(&default_profile_dir())
}

/// 답을 기다리는 시간: 가장 긴 도구(기다리기 최대 120초 + 이동·되살림)보다 넉넉히. `wait_control`은 따로 늘린다.
const READ_TIMEOUT: Duration = Duration::from_secs(300);

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
    path: PathBuf,
}

impl Client {
    /// 소켓에 붙고, 그 주인이 TabRipple Desktop 앱인지(코드 서명) 확인한다. 다른 프로그램이 소켓 자리를 차지했으면 입력한 글을 넘기지 않도록 거부한다.
    pub fn connect(path: &Path) -> Result<Client, RpcError> {
        let stream = UnixStream::connect(path).map_err(|e| {
            RpcError::new(
                Kind::Unavailable,
                format!("cannot reach TabRipple Desktop at {} ({e}). Start the app first; if it uses another data folder, set TABRIPPLE_DATA_DIR or TABRIPPLE_SOCKET", path.display()),
            )
        })?;
        let owner = crate::server::peer_pid(&stream).ok_or_else(|| RpcError::denied("could not tell which process owns the control socket, so nothing was sent"))?;
        crate::pairing::trusted_server(owner).map_err(|why| RpcError::denied(format!("{why}. Nothing was sent. Quit that program and start TabRipple Desktop")))?;
        stream.set_read_timeout(Some(READ_TIMEOUT)).ok();
        let writer = stream.try_clone().map_err(|e| RpcError::failed(e.to_string()))?;
        Ok(Client { reader: BufReader::new(stream), writer, next: 1, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.next;
        self.next += 1;
        // 조종권을 기다리는 호출(`wait_control`)은 30분까지 기다린다: 그 호출만 기다릴 시간을 늘린다
        let long = (method == crate::control::WAIT_CONTROL).then(|| {
            let secs = params.get("timeout_secs").and_then(Value::as_u64).unwrap_or(crate::control::WAIT_DEFAULT_SECS).min(crate::control::WAIT_MAX_SECS);
            Duration::from_secs(secs + 120)
        });
        if let Some(d) = long {
            self.reader.get_ref().set_read_timeout(Some(d.max(READ_TIMEOUT))).ok();
        }
        let r = self.exchange(id, method, params);
        if long.is_some() {
            self.reader.get_ref().set_read_timeout(Some(READ_TIMEOUT)).ok();
        }
        r
    }

    #[cfg(feature = "script")]
    pub(crate) fn send_script(&mut self, session: &str, method: &str, params: Value, limit: Duration) -> Result<u64, RpcError> {
        self.reader.get_ref().set_read_timeout(None).map_err(|e| RpcError::failed(e.to_string()))?;
        self.writer.set_write_timeout(Some(limit)).map_err(|e| RpcError::failed(e.to_string()))?;
        let id = self.next;
        self.next += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": crate::server::compact::METHOD, "params": params, "script": {"operation": method, "session": session, "budget_ns": limit.as_nanos() as u64}});
        self.send(req).map_err(script_outcome_unknown)?;
        Ok(id)
    }

    /// The app owns the active-time deadline and replies only after completing or cancelling the request.
    /// The outer error is a transport failure (the connection is no longer usable); the inner result is the app's reply,
    /// whose errors (any kind, `unavailable` included) leave the connection and its workspace intact.
    #[cfg(feature = "script")]
    pub(crate) fn script_reply(&mut self, id: u64, paused: &mut Duration) -> Result<Result<Value, RpcError>, RpcError> {
        let reply = self.receive(id).map_err(script_outcome_unknown)?;
        *paused = Duration::from_nanos(reply["script_paused_ns"].as_u64().ok_or_else(|| RpcError::new(Kind::Unavailable, "compact request protocol mismatch; action outcome unknown, do not replay without checking"))?);
        Ok(Self::decode(reply))
    }

    #[cfg(feature = "script")]
    pub(crate) fn cancel_handle(&self) -> std::io::Result<UnixStream> {
        self.writer.try_clone()
    }

    fn exchange(&mut self, id: u64, method: &str, params: Value) -> Result<Value, RpcError> {
        self.exchange_raw(id, json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).and_then(Self::decode)
    }

    fn exchange_raw(&mut self, id: u64, req: Value) -> Result<Value, RpcError> {
        self.send(req)?;
        self.receive(id)
    }

    fn send(&mut self, req: Value) -> Result<(), RpcError> {
        writeln!(self.writer, "{req}").map_err(|e| RpcError::new(Kind::Unavailable, format!("connection lost: {e}")))
    }

    fn receive(&mut self, id: u64) -> Result<Value, RpcError> {
        loop {
            let mut line = String::new();
            let n = self.reader.read_line(&mut line).map_err(|e| RpcError::new(Kind::Unavailable, format!("no reply: {e}")))?;
            if n == 0 {
                return Err(RpcError::new(Kind::Unavailable, "TabRipple Desktop closed the connection"));
            }
            let v: Value = serde_json::from_str(&line).map_err(|e| RpcError::failed(format!("bad reply: {e}")))?;
            // 알림(id 없음): 사용자의 허락을 기다린다는 안내 등. 사람이 볼 수 있게 표준 오류에 쓰고 응답을 계속 기다린다
            if v.get("id").is_none() && v.get("method").is_some() {
                if let Some(m) = v.pointer("/params/message").and_then(Value::as_str) {
                    eprintln!("tabripple: {m}");
                }
                continue;
            }
            // 이 요청의 답이 아니다(앞서 답을 기다리다 그만둔 요청의 늦은 답): 버리고 계속 기다린다. `id: null`인 답은 연결을 끊는 거부라 이 요청의 답으로 받는다
            if v.get("id").is_some_and(|x| !x.is_null() && x.as_u64() != Some(id)) {
                continue;
            }
            return Ok(v);
        }
    }

    fn decode(v: Value) -> Result<Value, RpcError> {
        if let Some(e) = v.get("error") {
            let kind = Kind::parse(e.pointer("/data/kind").and_then(Value::as_str).unwrap_or("failed"));
            return Err(RpcError::new(kind, e.get("message").and_then(Value::as_str).unwrap_or("error")));
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }
}

#[cfg(feature = "script")]
fn script_outcome_unknown(e: RpcError) -> RpcError {
    RpcError::new(e.kind, format!("{}; action outcome unknown, do not replay without checking", e.message))
}

#[cfg(all(test, feature = "script"))]
mod tests {
    use super::*;

    #[test]
    fn an_unavailable_reply_is_not_a_lost_connection() {
        let (stream, mut app) = UnixStream::pair().unwrap();
        let writer = stream.try_clone().unwrap();
        let mut c = Client { reader: BufReader::new(stream), writer, next: 1, path: PathBuf::new() };
        let mut paused = Duration::ZERO;
        let reply = json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "the browser connection is closed", "data": {"kind": "unavailable"}}, "script_paused_ns": 0});
        writeln!(app, "{reply}").unwrap();
        let inner = c.script_reply(1, &mut paused).expect("the transport is fine");
        assert_eq!(inner.unwrap_err().kind, Kind::Unavailable);
        drop(app);
        assert!(c.script_reply(2, &mut paused).is_err(), "a closed socket is a transport failure");
    }
}
