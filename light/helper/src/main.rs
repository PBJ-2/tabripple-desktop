//! `tabripple-light`: 에이전트가 띄우는 읽기 전용 헬퍼. 표준 입력으로 요청을, 표준 출력으로 응답을 주고받는다(`protocol.rs`).
//!
//! 시작 순서: 감시 스레드 → 가져오기 통로 → 샌드박스 → 요청 루프. 페이지의 스크립트는 샌드박스 안에서만 돈다.
//! 옵션: `--broker`(부모가 fd 3·4로 가져오기 중개자 통로를 물려줬다. 없으면 헬퍼는 아무것도 가져오지 못한다), `--max-mb N`,
//! `--no-sandbox`(샌드박스 끄기; 켜진 것과 대조하는 시험에서만 쓴다. 에이전트는 절대 넘기지 않는다).
//! 개발 진단(에이전트는 넘기지 않는다): `--debug`, `--eval JS`, `--eval2 JS`, `--wait-ms N`, `--no-snapshot`(`engine.rs` 참고).
use std::io::BufReader;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use tabripple_light::port::{BrokerPort, PortLimits};
use tabripple_light::{engine, limits, sandbox, server};
use tabripple_light_broker::wire::{HELPER_REPLY_FD, HELPER_REQUEST_FD};
use tabripple_read_session::{FetchPort, PortError, PortFuture, PortRequest};

/// 중개자 통로 없이 띄운 헬퍼의 네트워크: 모든 요청이 실패한다.
struct NoNetwork;

impl FetchPort for NoNetwork {
    fn send(&self, _req: PortRequest) -> PortFuture {
        Box::pin(async { Err(PortError::Request("this helper has no network (it was started without the fetch broker)".into())) })
    }
}

fn main() {
    let mut sandboxed = true;
    let mut broker = false;
    let mut max_mb = limits::DEFAULT_MAX_FOOTPRINT_MB;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--no-sandbox" => sandboxed = false,
            "--broker" => broker = true,
            "--max-mb" => max_mb = args.next().and_then(|v| v.parse().ok()).unwrap_or(max_mb),
            "--debug" => engine::DEBUG.store(true, Ordering::Relaxed),
            "--eval" => {
                if let Some(src) = args.next() {
                    let _ = engine::DEBUG_EVAL.set(src);
                }
            }
            "--eval2" => {
                if let Some(src) = args.next() {
                    let _ = engine::DEBUG_EVAL2.set(src);
                }
            }
            "--wait-ms" => {
                if let Some(ms) = args.next().and_then(|v| v.parse().ok()) {
                    engine::DEBUG_WAIT_MS.store(ms, Ordering::Relaxed);
                }
            }
            "--no-snapshot" => engine::USE_SNAPSHOT.store(false, Ordering::Relaxed),
            "--version" => {
                let snap = engine::startup_snapshot();
                println!(
                    "tabripple-light {} (startup snapshot {} bytes, {})",
                    env!("CARGO_PKG_VERSION"),
                    snap.data.len(),
                    if engine::snapshot_usable() { "usable" } else { "not usable here" }
                );
                return;
            }
            other => {
                eprintln!("tabripple-light: unknown option {other:?}");
                std::process::exit(2);
            }
        }
    }
    let wd = limits::Watchdog::start(max_mb);
    // 통로는 샌드박스를 걸기 전에 연다(fd 확인과 읽기·쓰기 스레드 시작). 스레드는 이미 열린 fd만 쓴다.
    // 세션의 모든 요청은 이 통로로 부모의 가져오기 중개자에게 간다. 이 프로세스에서 나가는 길은 없다(샌드박스도 네트워크를 막는다)
    let channel = if broker {
        match BrokerPort::from_fds(HELPER_REPLY_FD, HELPER_REQUEST_FD, PortLimits::default()) {
            Ok(p) => Some(p),
            Err(e) => {
                eprintln!("tabripple-light: {e}");
                std::process::exit(3);
            }
        }
    } else {
        None
    };
    if sandboxed {
        if let Err(e) = sandbox::apply() {
            eprintln!("tabripple-light: could not start the sandbox: {e}");
            std::process::exit(3);
        }
        tabripple_light::set_sandboxed(true);
    } else {
        eprintln!("tabripple-light: WARNING: running WITHOUT the sandbox (--no-sandbox)");
    }
    // 깊게 중첩된 문서를 걸을 때를 위해 큰 스택(가상 주소만 잡고 쓰는 만큼만 실제로 쓴다)
    let handle = std::thread::Builder::new()
        .name("light-main".into())
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            let port: Rc<dyn FetchPort> = match channel {
                Some(p) => Rc::new(p),
                None => Rc::new(NoNetwork),
            };
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
            let local = tokio::task::LocalSet::new();
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            local.block_on(
                &rt,
                server::serve(BufReader::new(stdin.lock()), stdout.lock(), wd, move |p, peak| {
                    let port = port.clone();
                    async move { engine::read(p, peak, port).await }
                }),
            );
        })
        .expect("main thread");
    let _ = handle.join();
}
