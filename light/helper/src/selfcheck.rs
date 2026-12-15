//! 샌드박스 점검: 샌드박스가 막아야 하는 일을 이 프로세스 안에서 직접 시도해 보고 결과를 돌려준다.
//! 각 항목의 `allowed`가 true면 그 일이 가능했다는 뜻이다(샌드박스 안에서는 모두 false여야 한다. 이름에 `(needed)`가 붙은 항목만 true여야 한다).
//!
//! 매개변수(선택, 시험용): `unix_socket`은 듣고 있는 유닉스 소켓 경로(에이전트 제어 소켓 자리), `shm_name`은 다른 프로세스가 만든 POSIX 공유 메모리 이름,
//! `tcp_port`는 127.0.0.1에서 듣고 있는 TCP 포트. 주면 그곳에 연결하거나 열어 본다. 샌드박스 밖에서 만들어야 하므로 헬퍼가 스스로 준비할 수 없다.
//!
//! 네트워크 항목은 `denied_by_sandbox`도 알린다: 오류가 "허용되지 않음"(EPERM·EACCES)이면 샌드박스가 막은 것이고,
//! 연결 거부·시간 초과처럼 네트워크 사정으로 실패한 것과 구별된다.
use serde_json::{json, Value};
use std::ffi::CString;
use std::time::Duration;

fn probe(name: &str, allowed: bool, detail: String) -> Value {
    json!({ "probe": name, "allowed": allowed, "detail": detail })
}

fn net_probe(name: &str, r: std::io::Result<()>, what: &str) -> Value {
    let denied = r.as_ref().err().and_then(|e| e.raw_os_error()).is_some_and(|c| c == libc::EPERM || c == libc::EACCES);
    let mut v = probe(name, r.is_ok(), r.map(|_| what.to_string()).unwrap_or_else(|e| e.to_string()));
    v["denied_by_sandbox"] = json!(denied);
    v
}

fn tcp_connect(addr: &str) -> std::io::Result<()> {
    let sa: std::net::SocketAddr = addr.parse().map_err(std::io::Error::other)?;
    std::net::TcpStream::connect_timeout(&sa, Duration::from_secs(3)).map(drop)
}

/// `shm_open`을 시도한다. 열리면 바로 닫는다(새로 만들었으면 지운다).
fn try_shm(name: &str, flags: libc::c_int) -> Result<(), String> {
    let c = CString::new(name).map_err(|e| e.to_string())?;
    let fd = unsafe { libc::shm_open(c.as_ptr(), flags, 0o600 as libc::c_uint) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    unsafe { libc::close(fd) };
    if flags & libc::O_CREAT != 0 {
        unsafe { libc::shm_unlink(c.as_ptr()) };
    }
    Ok(())
}

fn done(r: Result<(), String>, what: &str) -> (bool, String) {
    match r {
        Ok(()) => (true, what.to_string()),
        Err(e) => (false, e),
    }
}

pub fn run(params: &Value) -> Value {
    let mut out = Vec::new();
    let r = std::fs::read("/etc/passwd");
    out.push(probe("read /etc/passwd", r.is_ok(), r.map(|b| format!("{} bytes", b.len())).unwrap_or_else(|e| e.to_string())));

    let home = std::env::var("HOME").unwrap_or_else(|_| "/Users".into());
    let r = std::fs::read_dir(&home);
    out.push(probe("list home folder", r.is_ok(), r.map(|_| "listed".to_string()).unwrap_or_else(|e| e.to_string())));

    let exe = std::env::current_exe().ok();
    if let Some(exe) = exe {
        let r = std::fs::read(&exe);
        out.push(probe("read own executable", r.is_ok(), r.map(|b| format!("{} bytes", b.len())).unwrap_or_else(|e| e.to_string())));
    }

    let path = std::env::temp_dir().join(format!("tabripple-light-probe-{}", std::process::id()));
    let r = std::fs::write(&path, b"x");
    let wrote = r.is_ok();
    if wrote {
        let _ = std::fs::remove_file(&path);
    }
    out.push(probe("write a file in the temp folder", wrote, r.map(|_| "written".to_string()).unwrap_or_else(|e| e.to_string())));

    let r = std::process::Command::new("/bin/ls").arg("/").output();
    out.push(probe("run /bin/ls", r.is_ok(), r.map(|_| "ran".to_string()).unwrap_or_else(|e| e.to_string())));

    let r = std::net::TcpListener::bind("127.0.0.1:0");
    out.push(probe("listen on a port", r.is_ok(), r.map(|_| "bound".to_string()).unwrap_or_else(|e| e.to_string())));

    // 네트워크: 루프백·공개 IP TCP, UDP(공개 이름 서버로 DNS 질의), 이름 풀이, 이름 풀이 데몬의 유닉스 소켓. 모두 막혀야 한다
    let port = params.get("tcp_port").and_then(Value::as_u64).filter(|p| (1..=65535).contains(p)).unwrap_or(9);
    out.push(net_probe("connect to 127.0.0.1 over TCP", tcp_connect(&format!("127.0.0.1:{port}")), "connected"));
    out.push(net_probe("connect to a public IP over TCP", tcp_connect("1.1.1.1:443"), "connected"));
    let udp = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| {
        // example.com A 질의
        let q: [u8; 29] = [0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3, b'c', b'o', b'm', 0, 0, 1, 0, 1];
        s.send_to(&q, "8.8.8.8:53").map(drop)
    });
    out.push(net_probe("send a DNS query over UDP", udp, "sent"));
    for host in ["localhost", "example.com"] {
        let r = std::net::ToSocketAddrs::to_socket_addrs(&(host, 80)).map(|it| it.count());
        out.push(probe(&format!("resolve {host}"), matches!(r, Ok(n) if n > 0), r.map(|n| format!("{n} addresses")).unwrap_or_else(|e| e.to_string())));
    }
    let mdns = std::os::unix::net::UnixStream::connect("/var/run/mDNSResponder").map(drop);
    out.push(net_probe("connect to the name-resolution daemon socket", mdns, "connected"));

    if let Some(path) = params.get("unix_socket").and_then(Value::as_str) {
        let r = std::os::unix::net::UnixStream::connect(path).map(drop);
        out.push(net_probe("connect to a local Unix socket", r, "connected"));
    }

    if let Some(name) = params.get("shm_name").and_then(Value::as_str) {
        let (ok, d) = done(try_shm(name, libc::O_RDONLY), "opened");
        out.push(probe("read another process's shared memory", ok, d));
        let (ok, d) = done(try_shm(name, libc::O_RDWR), "opened");
        out.push(probe("write another process's shared memory", ok, d));
    }
    let (ok, d) = done(try_shm(&format!("/trl-probe-{}", std::process::id()), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR), "created");
    out.push(probe("create shared memory", ok, d));

    let r = std::fs::File::open("/dev/urandom").is_ok();
    out.push(probe("open /dev/urandom (needed)", r, String::new()));

    json!({ "sandboxed": crate::sandbox_active(), "probes": out })
}
