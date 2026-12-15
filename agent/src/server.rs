//! 제어 서버: 데이터 폴더의 유닉스 도메인 소켓(권한 0600, 소유자만. TCP 포트는 열지 않는다)에서 줄 단위 JSON-RPC 2.0을 받는다.
//! 앱 하나만 소켓을 갖는다: 이미 응답하는 서버가 있으면 시작하지 않고(그 서버의 실행 파일을 오류에 적는다), 죽은 서버가 남긴 소켓 파일만 치운다.
//! 연결마다 접속자의 uid를 확인해 소유자가 아니면 끊는다(소켓 권한에 더한 이중 방어). 가벼운 읽기 헬퍼(`tabripple-light`)의 접속도 끊는다.
//! 그다음 접속자를 코드 서명으로 가려(`pairing`) 사용자가 허용한 클라이언트만 받는다. 처음 보는 클라이언트에는 먼저
//! `{"method":"pairing.waiting"}` 알림을 보내고 앱의 확인 창에서 사용자의 대답을 기다린다. 거부되면 `id: null`인 오류 응답을 보내고 끊는다.
//! 접속자의 조상 중에 사용자가 허락한 프로그램이 지금 실행 중이면(예: Claude Code가 띄운 스크립트가 직접 붙었다) 묻지 않고 그 허락을 물려받는다(`pairing::find_inherited`, 설정 `inherit_clients`).
//! 허락은 요청마다 다시 확인한다(취소가 열린 연결에도 걸린다). 물려받은 연결은 물려준 허락, 사용자의 거부, 접속자가 아직 그 조상의 자손인지,
//! 그 조상이 같은 프로그램으로 실행 중인지(다른 프로그램을 `exec`하지 않았는지)를 본다(`pairing::inheritance_holds`).
//! 예외로 허락 목록을 보고 줄이기만 하는 사용자용 요청(`agent.clients`, `agent.clients.revoke`)은 프로그램 허락 없이 받는다(허락을 주는 요청은 없다).
//! 그래서 허락 확인 창과 알림은 첫 일반 요청이 올 때 뜬다.
pub(crate) mod compact;

use crate::agent::Agent;
use crate::error::{Kind, RpcError};
use crate::pairing::{Admission, ClientId, Inherited, Proc};
use serde_json::{Value, json};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;

/// 한 요청 줄의 최대 길이.
const MAX_LINE: u64 = 4 * 1024 * 1024;
/// 맥OS의 `sockaddr_un` 경로 한계(104)보다 조금 작게 잡는다.
const MAX_PATH: usize = 100;

/// 프로필(데이터) 폴더에서 소켓 경로. 서버와 클라이언트가 같은 규칙을 쓴다.
pub fn socket_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("tabripple").join("agent.sock")
}

pub struct Server {
    path: PathBuf,
    task: JoinHandle<()>,
}

impl Server {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 서버를 멈추고 소켓 파일을 지운다.
    pub fn stop(&self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

pub async fn serve(agent: Arc<Agent>, path: PathBuf) -> io::Result<Server> {
    if path.as_os_str().len() > MAX_PATH {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("socket path is longer than {MAX_PATH} bytes: {}", path.display())));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_socket() => {
            if let Ok(s) = std::os::unix::net::UnixStream::connect(&path) {
                // 누가 소켓을 갖고 있는지 적는다: 다른 프로그램이 이 자리를 차지했으면 사용자가 알아볼 수 있게
                let owner = peer_pid(&s).and_then(crate::pairing::inspect).map(|p| p.path).unwrap_or_else(|| "an unknown process".into());
                return Err(io::Error::new(io::ErrorKind::AddrInUse, format!("another process already owns the control socket: {owner}")));
            }
            std::fs::remove_file(&path)?;
        }
        Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} exists and is not a socket", path.display()))),
        Err(_) => {}
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            let agent = agent.clone();
            tokio::spawn(async move {
                // SAFETY: geteuid는 항상 성공한다.
                let me = unsafe { libc::geteuid() };
                let Ok(cred) = stream.peer_cred() else { return };
                if cred.uid() != me || is_light_helper(cred.pid()) {
                    return;
                }
                let Some(pid) = cred.pid() else { return };
                let token = peer_token(&stream);
                // 접속자와 그 조상을 읽어 클라이언트를 가린다. 그 사이 접속자가 끝나고 pid가 재사용되지 않았는지 감사 토큰으로 확인한다
                // 사슬은 허락을 물려줄 조상을 찾는 데도 쓴다(`pairing::find_inherited`)
                let found = tokio::task::spawn_blocking(move || {
                    let chain = crate::pairing::chain(pid);
                    let same = token.is_some_and(|t| crate::pairing::token_alive(&t, pid));
                    if same { crate::pairing::identify(&chain).map(|c| (c, chain)) } else { None }
                })
                .await
                .ok()
                .flatten();
                let Some((client, chain)) = found else { return };
                handle_chain(agent, stream, client, chain).await;
            });
        }
    });
    Ok(Server { path, task })
}

/// 유닉스 소켓 상대의 pid(`LOCAL_PEERPID`).
pub fn peer_pid(s: &impl std::os::fd::AsRawFd) -> Option<i32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: pid는 len 바이트다.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), 0 /* SOL_LOCAL */, libc::LOCAL_PEERPID, &mut pid as *mut _ as *mut libc::c_void, &mut len) };
    (r == 0 && pid > 0).then_some(pid)
}

/// 유닉스 소켓 상대의 감사 토큰(`LOCAL_PEERTOKEN`, 8개의 u32).
fn peer_token(s: &impl std::os::fd::AsRawFd) -> Option<[u32; 8]> {
    const LOCAL_PEERTOKEN: libc::c_int = 0x006;
    let mut t = [0u32; 8];
    let mut len = std::mem::size_of::<[u32; 8]>() as libc::socklen_t;
    // SAFETY: t는 len 바이트다.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), 0 /* SOL_LOCAL */, LOCAL_PEERTOKEN, t.as_mut_ptr() as *mut libc::c_void, &mut len) };
    (r == 0).then_some(t)
}

/// 접속한 프로세스가 가벼운 읽기 헬퍼(`tabripple-light`)인가. 헬퍼는 웹 페이지의 스크립트를 돌리므로 같은 사용자라도 이 소켓을 쓰게 두지 않는다.
/// 헬퍼의 샌드박스가 유닉스 소켓 연결을 막는 데 더한 이중 방어다. 헬퍼는 다른 프로그램을 실행할 수 없어(샌드박스) 실행 파일 이름을 바꿀 수 없다.
/// 실행 파일을 알 수 없으면(이미 끝난 프로세스) 막지 않는다: 그런 접속자는 요청을 보낼 수도 없다.
pub fn is_light_helper(pid: Option<libc::pid_t>) -> bool {
    let Some(pid) = pid.filter(|p| *p > 0) else { return false };
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: buf는 길이만큼 쓸 수 있는 버퍼다.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32) };
    if n <= 0 {
        return false;
    }
    let path = Path::new(std::ffi::OsStr::from_bytes(&buf[..n as usize]));
    path.file_name().is_some_and(|f| f == crate::light::HELPER_NAME)
}

fn error_reply(id: Value, code: i64, message: &str, kind: Kind) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message, "data": { "kind": kind.as_str() } } })
}

/// 요청 한 건을 처리해 응답 값을 만든다(소켓 없이도 시험할 수 있다).
pub async fn respond(agent: &Agent, line: &[u8]) -> Value {
    respond_as(agent, line, None).await
}

async fn respond_as(agent: &Agent, line: &[u8], client: Option<&ClientId>) -> Value {
    let Ok(req) = serde_json::from_slice::<Value>(line) else {
        return error_reply(Value::Null, -32700, "parse error", Kind::Invalid);
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = req.get("method").and_then(Value::as_str) else {
        return error_reply(id, -32600, "invalid request: method is required", Kind::Invalid);
    };
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    match agent.call_as(client.cloned(), method, params).await {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e.to_json() }),
    }
}

/// 사용자의 허락을 기다린다는 알림(클라이언트가 사람에게 보여 준다).
pub const PAIRING_WAITING: &str = "pairing.waiting";

/// 한 연결에서 동시에 처리하는 요청 수의 상한. 넘은 요청은 실행하지 않고 곧바로 오류로 답한다(읽는 쪽은 멈추지 않는다).
const MAX_IN_FLIGHT: usize = 16;

/// 응답 한 줄을 통째로 쓴다(여러 요청의 응답이 한 줄 안에서 섞이지 않게 쓰기를 잠근다).
async fn write_line(w: &tokio::sync::Mutex<tokio::net::unix::OwnedWriteHalf>, v: &Value) -> bool {
    w.lock().await.write_all(format!("{v}\n").as_bytes()).await.is_ok()
}

/// 연결 하나: 줄마다 요청을 받아 요청마다 따로 처리한다. 응답은 끝나는 차례로 나간다(JSON-RPC는 `id`로 짝짓는다).
/// 오래 걸리는 요청(`wait_control`은 30분까지)이 같은 연결의 다른 요청(상태 보기, 다른 작업공간의 명령)을 막지 않게 하려는 것이다.
/// 허락 받기와 허락 취소 확인은 지금처럼 읽는 차례대로 한다(허락이 나기 전에는 다음 줄을 읽지 않는다).
/// 입력이 끝나도(클라이언트가 쓰기를 닫았다) 처리 중인 요청의 응답은 마저 보낸다.
#[cfg(test)]
pub(crate) async fn handle(agent: Arc<Agent>, stream: UnixStream, client: ClientId) {
    handle_chain(agent, stream, client, Vec::new()).await
}

/// `handle`에 연결할 때 읽은 프로세스 사슬을 더한 것(사슬의 조상이 허락한 프로그램이면 그 허락을 물려받는다).
pub(crate) async fn handle_chain(agent: Arc<Agent>, stream: UnixStream, client: ClientId, chain: Vec<Proc>) {
    let (r, w) = stream.into_split();
    let w = Arc::new(tokio::sync::Mutex::new(w));
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT));
    let client = Arc::new(client);
    let waiting = json!({ "jsonrpc": "2.0", "method": PAIRING_WAITING, "params": {
        "message": format!("Waiting for approval in TabRipple Desktop: a dialog there asks the user to allow {} (client {}) to control the browser.", client.program.name, client.id),
        "client": client.id,
    } });
    let mut r = BufReader::new(r);
    // 프로그램 허락은 첫 요청이 올 때 받는다: 사용자만 쓰는 요청(허락 목록 보기·취소)은 허락 없이 받기 때문이다
    let mut admitted = false;
    // 물려받은 허락(있으면 요청마다 물려준 쪽을 다시 본다)과, 연결이 열려 있는 동안 `tabripple clients`에 보이게 하는 표
    let mut inherited: Option<Arc<Inherited>> = None;
    let mut _live = None;
    loop {
        let mut line = Vec::new();
        let n = match (&mut r).take(MAX_LINE + 1).read_until(b'\n', &mut line).await {
            Ok(n) => n,
            Err(_) => return,
        };
        if n == 0 {
            return;
        }
        if line.len() as u64 > MAX_LINE {
            let e = RpcError::invalid("request too large");
            write_line(&w, &error_reply(Value::Null, -32600, &e.message, Kind::Invalid)).await;
            return;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if let Ok(req) = serde_json::from_slice::<Value>(&line) {
            if req["method"] == compact::METHOD {
                if !admitted {
                    compact::handle(&agent, &mut r, &w, &client, &chain, &waiting, req).await;
                }
                return;
            }
        }
        // 사용자만 쓰는 요청: 허락 목록을 보고 줄이기만 하므로(허락을 주는 요청은 없다) 같은 사용자의 접속이면 프로그램 허락 없이 받는다.
        // 터미널에서 `tabripple clients revoke`를 쓰려고 터미널을 먼저 허용해야 하면 안 되기 때문이다. 짧은 요청이라 읽는 차례대로 처리한다
        let user_only = serde_json::from_slice::<Value>(&line).ok().and_then(|v| v.get("method").and_then(Value::as_str).map(crate::agent::is_user_method)).unwrap_or(false);
        if user_only {
            let reply = respond_as(&agent, &line, Some(&*client)).await;
            if !write_line(&w, &reply).await {
                return;
            }
            continue;
        }
        if !admitted {
            let waiting_notice = || {
                // 버퍼가 빈 새 연결이고 아직 처리 중인 요청이 없어(허락 전에는 요청을 띄우지 않는다) 짧은 한 줄은 바로 써진다
                if let Ok(w) = w.try_lock() {
                    let _ = w.try_write(format!("{waiting}\n").as_bytes());
                }
            };
            match agent.admit(&client, &chain, waiting_notice).await {
                Admission::Denied(why) => {
                    let msg = format!("TabRipple Desktop did not accept this client ({}, id {}): {why}", client.program.name, client.id);
                    write_line(&w, &error_reply(Value::Null, -32001, &msg, Kind::Denied)).await;
                    return;
                }
                Admission::Inherited(i) => {
                    _live = Some(agent.track_inherited(&client, &i));
                    inherited = Some(Arc::new(i));
                }
                Admission::Allowed => {}
            }
            admitted = true;
        }
        if !agent.still_admitted(&client, inherited.as_deref()) {
            write_line(&w, &revoked_reply(&line, &client, inherited.as_deref())).await;
            return;
        }
        // 자리가 없으면 기다리지 않고 곧바로 거절한다: 읽는 쪽이 자리를 기다리며 멈추면 허락 취소를 확인하지도, 사용자만 쓰는 요청에 답하지도 못한다.
        // 줄 세워 두지도 않는다: 줄 서 있던 요청이 그 사이 허락이 취소된 뒤에 실행되는 일이 없다
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            let id = serde_json::from_slice::<Value>(&line).ok().and_then(|v| v.get("id").cloned()).unwrap_or(Value::Null);
            let msg = format!("too many concurrent requests on this connection ({MAX_IN_FLIGHT} are already running, e.g. wait_control); this request was not run. Retry when an earlier request has answered");
            if !write_line(&w, &error_reply(id, Kind::Failed.code(), &msg, Kind::Failed)).await {
                return;
            }
            continue;
        };
        let (agent, w, client, inherited) = (agent.clone(), w.clone(), client.clone(), inherited.clone());
        tokio::spawn(async move {
            let reply = dispatch_approved(&agent, &line, &client, inherited.as_deref()).await;
            write_line(&w, &reply).await;
            drop(slot);
        });
    }
}

/// 허락이 취소된 클라이언트에 보내는 오류 응답(그 요청의 `id`로). 물려받은 연결이면 무엇이 끝났는지(물려준 쪽)를 적는다.
fn revoked_reply(line: &[u8], client: &ClientId, inherited: Option<&Inherited>) -> Value {
    let id = serde_json::from_slice::<Value>(line).ok().and_then(|v| v.get("id").cloned()).unwrap_or(Value::Null);
    let msg = match inherited {
        None => format!("this client's approval (id {}) was revoked in TabRipple Desktop", client.id),
        Some(i) => format!(
            "this client (id {}) used the approval it inherited from {} (approval id {}, pid {}), and that is no longer valid: the approval was revoked in TabRipple Desktop, inheritance was turned off, the user declined this client, that program exited or started running other code, or this process is no longer started by it. Connect again to be asked",
            client.id, i.root.name, i.parent_id, i.root_pid
        ),
    };
    error_reply(id, -32001, &msg, Kind::Denied)
}

/// 허락을 실행 직전에 한 번 더 확인하고 요청을 처리한다: 줄을 읽은 뒤 실행이 시작되기 전에 허락이 취소됐으면 실행하지 않는다.
/// 물려받은 연결(`inherited`)은 물려준 허락과 조상 프로세스를 다시 본다.
pub(crate) async fn dispatch_approved(agent: &Agent, line: &[u8], client: &ClientId, inherited: Option<&Inherited>) -> Value {
    if !agent.still_admitted(client, inherited) {
        return revoked_reply(line, client, inherited);
    }
    respond_as(agent, line, Some(client)).await
}
