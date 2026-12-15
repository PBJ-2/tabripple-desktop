//! 연결 풀: 같은 목적지로 가는 다음 요청이 이미 열려 있는 HTTP/1.1 연결(keep-alive)을 다시 쓰게 한다.
//!
//! 안전 규칙(재바인딩·신원 혼동이 생기지 않는 이유):
//! - 풀의 열쇠는 `(스킴, 원래 호스트 이름, 포트, 프록시 신원, 고정한 IP)`다. 연결을 꺼내 쓸 수 있는 요청은 이 다섯 가지가 모두 같은 요청뿐이다.
//!   호스트 이름이 다르면(같은 IP를 가리켜도) TLS 서버 이름·인증서 검증 결과가 다르므로 절대 공유하지 않는다.
//!   프록시 주소·인증 정보가 다르면 다른 터널·다른 신원이므로 공유하지 않는다.
//! - 풀에서 꺼내기 전에 호출자가 요청마다 이름을 새로 풀어 모든 답을 검사한다(금지 주소가 하나라도 있으면 풀을 보기 전에 거절).
//!   검사를 통과한 답에 열쇠의 IP가 들어 있을 때만 그 연결을 꺼낸다. 답에서 빠진 IP의 유휴 연결은 이 자리에서 닫는다.
//!   그러므로 재사용하는 연결의 상대는 "이번 요청에서 검사한 주소 중 하나"이고, DNS를 바꿔 이미 열린 연결로 금지 주소에 닿을 수는 없다.
//! - 풀은 `Guard`가 소유한다. 중개자 세션(읽기 한 번)이 끝나 `Guard`가 사라지거나 `close_idle`을 부르면 모든 연결을 닫는다.
//!   유휴 연결 수와 유휴 시간에 상한이 있다. 요청 시간·합계 바이트 상한·동시 요청 수는 풀과 무관하게 호출자가 그대로 지킨다.
//! - 새 연결을 맺는 동안 다른 요청이 쓰던 연결이 돌아오면 그 연결을 먼저 쓴다(브라우저 풀과 같은 방식). 이때만 맺던 연결을 버리지 않고 끝나면 풀에 넣는다.
//!   그 작업은 동시에 `MAX_DETACHED_DIALS`개까지다. 요청이 시간 초과·취소·오류로 끝나면 그 요청의 연결 작업은 바로 멈춘다(`DialHandle`).
//!   그래서 열려 있는(맺는 중인) 소켓 수는 동시 요청 수와 이 상한을 넘지 않는다. 연결 작업도 풀이 붙잡고 있어서 `close_all`·`Guard` 해제 때 함께 멈추고, 작업 하나의 시간에는 상한이 있다.
//! 근거: RFC 9112 9.3(지속 연결), RFC 6125(서버 이름 검증), `hyper` 1.x `client::conn::http1` 공개 문서. 확인일 2026-11-17.
use bytes::Bytes;
use http_body_util::Full;
use hyper::client::conn::http1::SendRequest;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 유휴 연결 전체 상한.
const MAX_IDLE_TOTAL: usize = 16;
/// 같은 열쇠로 둘 수 있는 유휴 연결 상한.
const MAX_IDLE_PER_KEY: usize = 6;
/// 이 시간 넘게 놀던 연결은 쓰지 않고 닫는다.
const IDLE_TTL: Duration = Duration::from_secs(20);

/// 연결 관리 작업을 연결과 함께 끝내는 손잡이(버려지면 작업을 멈추고 소켓을 닫는다).
pub struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 열려 있는 연결 하나.
pub struct Live {
    pub sender: SendRequest<Full<Bytes>>,
    _task: AbortOnDrop,
}

impl Live {
    pub fn new(sender: SendRequest<Full<Bytes>>, task: AbortOnDrop) -> Live {
        Live { sender, _task: task }
    }
}

/// 연결이 가는 곳과 신원(IP를 뺀 부분).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Base {
    pub https: bool,
    /// 원래 호스트 이름(TLS 서버 이름 검증의 대상). 대괄호 없음.
    pub host: String,
    pub port: u16,
    /// 프록시 신원: 호스트·포트·인증 정보. 직접 연결이면 없음. 인증 정보는 `Debug`로 나오지 않도록 이 타입에 `Debug`를 두지 않는다.
    pub proxy: Option<(String, u16, Option<String>)>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub base: Base,
    /// 연결이 고정된 곳: 검사한 IP 문자열(사설망을 허용하고 프록시에 이름을 넘기는 경우는 그 이름).
    pub pin: String,
}

struct Idle {
    conn: Live,
    since: Instant,
}

/// 요청이 떠난 뒤에도 풀에 넣으려고 계속 맺게 둘 수 있는 연결 작업의 동시 상한.
const MAX_DETACHED_DIALS: usize = 4;

/// 연결 작업의 상태: 요청이 기다리는 중 / 요청이 떠났지만 풀에 넣으려고 계속 / 끝남.
const DIAL_OWNED: u8 = 0;
const DIAL_DETACHED: u8 = 1;
const DIAL_DONE: u8 = 2;

/// 작업 안에 들어 있다가 작업이 끝나거나 멈출 때(버려질 때) 떠난 작업의 몫을 돌려 놓는다.
struct DetachedSlot {
    state: Arc<AtomicU8>,
    count: Arc<AtomicUsize>,
}

impl Drop for DetachedSlot {
    fn drop(&mut self) {
        if self.state.swap(DIAL_DONE, Ordering::SeqCst) == DIAL_DETACHED {
            self.count.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// 연결 작업을 기다리는 쪽이 쥐는 손잡이. 버려지면 작업을 멈춘다(`keep`한 경우는 예외).
pub struct DialHandle {
    abort: Option<tokio::task::AbortHandle>,
    state: Arc<AtomicU8>,
    count: Arc<AtomicUsize>,
}

impl DialHandle {
    /// 이 연결이 아직 안 끝났어도 풀에 넣을 때까지 맺게 둔다. 떠난 작업이 이미 상한만큼이면 멈춘다.
    pub fn keep(mut self) {
        if self.count.fetch_add(1, Ordering::SeqCst) < MAX_DETACHED_DIALS
            && self.state.compare_exchange(DIAL_OWNED, DIAL_DETACHED, Ordering::SeqCst, Ordering::SeqCst).is_ok()
        {
            self.abort = None;
            return;
        }
        // 상한이거나 이미 끝났다: 자리를 돌려주고(끝났으면 할 일 없음) 아직 돌면 멈춘다
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for DialHandle {
    fn drop(&mut self) {
        if let Some(a) = self.abort.take() {
            a.abort();
        }
    }
}

#[derive(Default)]
pub struct Pool {
    idle: Mutex<HashMap<Key, Vec<Idle>>>,
    /// 연결이 풀에 돌아올 때마다 기다리는 요청을 깨운다.
    returned: tokio::sync::Notify,
    /// 아직 도는 백그라운드 연결 작업(풀이 끝나면 함께 멈춘다).
    dialing: Mutex<Vec<tokio::task::AbortHandle>>,
    /// 요청이 떠난 뒤에도 도는 연결 작업 수.
    detached: Arc<AtomicUsize>,
}

fn usable(i: &Idle) -> bool {
    i.since.elapsed() < IDLE_TTL && !i.conn.sender.is_closed()
}

impl Pool {
    /// 이 열쇠의 유휴 연결 하나(가장 최근 것). 닫혔거나 오래된 것은 버린다.
    pub fn take(&self, key: &Key) -> Option<Live> {
        let mut map = self.idle.lock().ok()?;
        let list = map.get_mut(key)?;
        let mut found = None;
        while let Some(i) = list.pop() {
            if usable(&i) {
                found = Some(i.conn);
                break;
            }
        }
        if list.is_empty() {
            map.remove(key);
        }
        found
    }

    /// 같은 목적지(이름·포트·프록시)인데 이번에 검사한 답(`keep`)에 없는 IP로 고정된 유휴 연결을 닫는다.
    pub fn evict_unlisted(&self, base: &Base, keep: &[String]) {
        if let Ok(mut map) = self.idle.lock() {
            map.retain(|k, _| &k.base != base || keep.contains(&k.pin));
        }
    }

    /// 쓴 연결을 돌려 놓는다. 상한을 넘으면 이 연결을 닫는다.
    pub fn put(&self, key: Key, conn: Live) {
        let Ok(mut map) = self.idle.lock() else { return };
        map.retain(|_, list| {
            list.retain(usable);
            !list.is_empty()
        });
        let total: usize = map.values().map(Vec::len).sum();
        let same_key = map.get(&key).map_or(0, Vec::len);
        if total < MAX_IDLE_TOTAL && same_key < MAX_IDLE_PER_KEY {
            map.entry(key).or_default().push(Idle { conn, since: Instant::now() });
            drop(map);
            self.returned.notify_waiters();
        }
    }

    /// 돌아오는 연결을 기다리는 쪽이 쓰는 알림. 반드시 `enable()`한 뒤에 `take`로 확인하고 기다린다(놓치지 않도록).
    pub fn returned(&self) -> tokio::sync::futures::Notified<'_> {
        self.returned.notified()
    }

    /// 연결 작업을 띄운다. 돌려받은 손잡이가 버려지면(요청이 시간 초과·취소·실패로 끝나 아무도 이 연결을 기다리지 않으면) 작업도 멈춰 소켓을 닫는다.
    /// 요청이 다른 연결을 받아 끝났을 때만 `DialHandle::keep`으로 풀에 넣을 연결을 계속 맺게 할 수 있고, 그 수에는 `MAX_DETACHED_DIALS` 상한이 있다.
    /// 풀이 닫히면 작업도 멈춘다.
    pub fn spawn_dial(&self, task: impl std::future::Future<Output = ()> + Send + 'static) -> DialHandle {
        let state = Arc::new(AtomicU8::new(DIAL_OWNED));
        let slot = DetachedSlot { state: state.clone(), count: self.detached.clone() };
        let handle = tokio::spawn(async move {
            let _slot = slot;
            task.await;
        });
        let abort = handle.abort_handle();
        if let Ok(mut d) = self.dialing.lock() {
            d.retain(|h| !h.is_finished());
            d.push(abort.clone());
        } else {
            abort.abort();
        }
        DialHandle { abort: Some(abort), state, count: self.detached.clone() }
    }

    /// 유휴 연결과 백그라운드 연결 작업을 모두 닫는다.
    pub fn close_all(&self) {
        if let Ok(mut map) = self.idle.lock() {
            map.clear();
        }
        if let Ok(mut d) = self.dialing.lock() {
            for h in d.drain(..) {
                h.abort();
            }
        }
    }

    /// 지금 유휴로 열려 있는 연결 수.
    pub fn idle_count(&self) -> usize {
        self.idle.lock().map(|m| m.values().map(|l| l.iter().filter(|i| usable(i)).count()).sum()).unwrap_or(0)
    }
}
