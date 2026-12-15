//! 요청당 시간·메모리 상한. 별도 감시 스레드가 지키고, 넘으면 오류 응답 한 줄을 쓴 뒤 프로세스를 끝낸다.
//!
//! 동기로 도는 V8 스크립트는 tokio 타임아웃으로 끊을 수 없고, 페이지 스크립트가 메모리를 얼마든지 쓸 수 있어
//! 안쪽에서 취소하기보다 프로세스째 끝내는 쪽이 확실하다(헬퍼는 요청마다 새로 띄우는 것이 기본이다).
//! 부모(에이전트)도 같은 상한에 여유를 더해 바깥에서 한 번 더 지킨다.
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::protocol::{ErrKind, Response};

/// 종료 코드: 시간 초과.
pub const EXIT_TIMEOUT: i32 = 124;
/// 종료 코드: 메모리 상한 초과.
pub const EXIT_MEMORY: i32 = 137;

pub const DEFAULT_MAX_FOOTPRINT_MB: u64 = 768;

struct Armed {
    id: Value,
    deadline: Instant,
}

#[derive(Clone)]
pub struct Watchdog {
    armed: Arc<Mutex<Option<Armed>>>,
    peak_kb: Arc<std::sync::atomic::AtomicU64>,
}

impl Watchdog {
    /// 감시 스레드를 띄운다. `max_footprint_mb`는 이 프로세스의 물리 메모리 사용량(phys_footprint) 상한이다.
    pub fn start(max_footprint_mb: u64) -> Watchdog {
        let wd = Watchdog { armed: Arc::new(Mutex::new(None)), peak_kb: Arc::new(std::sync::atomic::AtomicU64::new(0)) };
        let me = wd.clone();
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(25));
                let id = me.armed.lock().ok().and_then(|a| a.as_ref().map(|a| a.id.clone()));
                let used = footprint_bytes();
                if let Some(bytes) = used {
                    me.peak_kb.fetch_max(bytes / 1024, std::sync::atomic::Ordering::Relaxed);
                    if bytes > max_footprint_mb * 1024 * 1024 {
                        die(id.unwrap_or(Value::Null), ErrKind::Memory, format!("memory limit of {max_footprint_mb} MB exceeded"), EXIT_MEMORY);
                    }
                }
                let over = me.armed.lock().ok().and_then(|a| a.as_ref().filter(|a| Instant::now() >= a.deadline).map(|a| a.id.clone()));
                if let Some(id) = over {
                    die(id, ErrKind::Timeout, "time limit exceeded".to_string(), EXIT_TIMEOUT);
                }
            })
            .expect("watchdog thread");
        wd
    }

    /// 요청 하나의 마감을 건다.
    pub fn arm(&self, id: Value, budget: Duration) {
        if let Ok(mut a) = self.armed.lock() {
            *a = Some(Armed { id, deadline: Instant::now() + budget });
        }
    }

    pub fn disarm(&self) {
        if let Ok(mut a) = self.armed.lock() {
            *a = None;
        }
    }

    /// 지금까지 본 최대 물리 메모리 사용량(MB).
    pub fn peak_mb(&self) -> f64 {
        if let Some(now) = footprint_bytes() {
            self.peak_kb.fetch_max(now / 1024, std::sync::atomic::Ordering::Relaxed);
        }
        self.peak_kb.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1024.0
    }
}

/// 오류 응답 한 줄을 파일 기술자 1에 직접 쓰고(다른 스레드가 표준 출력 잠금을 쥐고 있어도 막히지 않는다) 끝낸다.
fn die(id: Value, kind: ErrKind, message: String, code: i32) -> ! {
    let mut line = String::from("\n");
    line.push_str(&Response::err(id, kind, message).line());
    line.push('\n');
    let bytes = line.as_bytes();
    let mut off = 0;
    while off < bytes.len() {
        let n = unsafe { libc::write(1, bytes[off..].as_ptr() as *const libc::c_void, bytes.len() - off) };
        if n <= 0 {
            break;
        }
        off += n as usize;
    }
    unsafe { libc::_exit(code) }
}

/// 이 프로세스의 물리 메모리 사용량(바이트). 활동 모니터의 "메모리"와 같은 값(`ri_phys_footprint`)이다.
pub fn footprint_bytes() -> Option<u64> {
    footprint_of(std::process::id() as i32)
}

pub fn footprint_of(pid: i32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    unsafe {
        let mut info: libc::rusage_info_v2 = std::mem::zeroed();
        let r = libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, &mut info as *mut _ as *mut libc::rusage_info_t);
        if r == 0 {
            return Some(info.ri_phys_footprint);
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        None
    }
}
