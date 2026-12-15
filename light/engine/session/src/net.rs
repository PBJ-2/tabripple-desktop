//! 세션의 네트워크 자리: 가져오기 통로(`FetchPort`)와 그 위의 한도.
//!
//! 이 크레이트에는 소켓이 없다. 문서·외부 스크립트·모듈·fetch·XHR·CORS preflight·리다이렉트의 모든 걸음이 `FetchPort` 하나를 지난다.
//! 통로의 구현(부모 중개자와 말하는 fd 3·4 틀)은 helper의 adapter가 맡고, 여기서는 요청 하나가 실패하는 경우와
//! 통로 자체가 깨지는 경우를 구분하며, 대기 요청 수·누적 바이트·요청 수에 한도를 둔다.
//!
//! 취소: wire에는 취소 틀이 없다. 요청 future를 버리면(drop) 기다림이 끝나고 늦게 오는 응답은 adapter가 버린다.
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

/// 한 걸음의 요청(헤더·본문은 이미 검사를 거친 것이다).
#[derive(Clone, Debug)]
pub struct PortRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// 엔진의 규칙으로 이 요청에 사용자·서버 쿠키를 실어도 되는가(실을 쿠키는 중개자가 고른다).
    pub credentials: bool,
    pub timeout: Duration,
    /// 이 응답 본문의 상한(풀린 바이트). 있으면 통로 건너편(중개자)이 이만큼에서 읽기를 멈추고 이 요청을 실패시켜, 큰 응답이 통로 상한까지
    /// 버퍼에 쌓이거나 읽기의 바이트 예산을 먹지 않게 한다. 없으면 통로의 기본 상한이다.
    pub max_bytes: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct PortResponse {
    pub status: u16,
    /// 이름은 소문자다.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortError {
    /// 이 요청만 실패했다(정책 거절·연결 실패·시간 초과·크기 초과). 읽기는 계속된다.
    Request(String),
    /// 통로가 깨졌다(프로토콜 위반·끊김). 읽기를 실패시킨다.
    Channel(String),
}

impl std::fmt::Display for PortError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PortError::Request(m) | PortError::Channel(m) => f.write_str(m),
        }
    }
}

pub type PortFuture = Pin<Box<dyn Future<Output = Result<PortResponse, PortError>>>>;

/// 단일 hop 비동기 요청. 리다이렉트를 따라가지 않고 그대로 돌려준다.
pub trait FetchPort {
    fn send(&self, req: PortRequest) -> PortFuture;

    /// 통로가 깨진 사유(없으면 멀쩡하다). 통로는 요청이 나가 있지 않을 때도 깨질 수 있다: 이미 끝난 요청에 같은 번호의 답이 또 오거나
    /// 취소된 요청에 엉뚱한 버전의 답이 오는 경우다. 세션은 이를 읽기가 끝나기 전에 확인해 읽기를 실패시킨다.
    /// 늦게 온 정상 답을 버리는 것은 위반이 아니므로 여기에 들지 않는다. 기본 구현은 항상 멀쩡하다고 답한다.
    fn broken(&self) -> Option<String> {
        None
    }

    /// 통로가 쥔 요청 자리: (쓰는 수, 상한). 취소됐지만 답이 아직 오지 않은 요청도 쓰는 수에 든다(그 요청은 통로 쪽에서 처리 중이다).
    /// 문서 이동으로 버려진 옛 문서의 요청이 자리를 쥐고 있는 동안 새 문서의 요청이 상한에 걸려 실패하지 않도록 세션이 이 값을 본다.
    /// 상한을 모르면 None(기본 구현)이고, 세션은 자기 한도(`NetLimits::max_pending`)만 따른다.
    fn outstanding(&self) -> Option<(usize, usize)> {
        None
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NetLimits {
    /// 통로에 동시에 내보내는 요청 수(설계 3.6, 중개자 상한 8을 넘지 않는다). 넘는 요청은 차례를 기다린다.
    /// 6인 이유: 요청이 150개쯤 되는 페이지(bbc)는 읽는 시간의 대부분이 이 대기열이어서 4개일 때 옛 엔진보다 느렸다. 8까지 올리면 더 빠르지만,
    /// 통로 쪽 처리 중 요청 상한(8)에는 취소됐지만 답이 안 온 요청도 들어가므로 그 몫으로 2개를 남긴다.
    pub max_pending: usize,
    /// 차례를 기다리는 요청 수의 상한. 넘는 요청은 보내지 않고 그 요청만 실패시킨다(대기열이 끝없이 자라지 않게 한다).
    pub max_queued: usize,
    /// 받은 응답 본문의 누적 바이트. 넘으면 그 뒤 요청은 실패한다.
    pub max_total_bytes: u64,
    /// 읽기 하나에서 보낼 수 있는 요청 수.
    pub max_requests: u32,
}

impl Default for NetLimits {
    fn default() -> Self {
        // 중개자의 요청 수(400)·응답 합계(128 MiB)에 맞춘다: 우리가 먼저 멈추므로 중개자가 통로를 닫게 하지 않는다
        NetLimits { max_pending: 6, max_queued: 256, max_total_bytes: 128 * 1024 * 1024, max_requests: 400 }
    }
}

/// 요청 하나의 취소 표지. 취소하면 기다리는 future를 버리고(`Cancelable`) 늦게 오는 응답은 통로 adapter가 버린다.
#[derive(Default)]
pub struct CancelCell {
    cancelled: Cell<bool>,
    waker: RefCell<Option<std::task::Waker>>,
}

impl CancelCell {
    pub fn cancel(&self) {
        self.cancelled.set(true);
        if let Some(w) = self.waker.borrow_mut().take() {
            w.wake();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }
}

/// `cell`이 취소되면 `fut`를 버리고 `None`으로 끝나는 future.
pub struct Cancelable<F> {
    pub fut: Pin<Box<F>>,
    pub cell: Rc<CancelCell>,
}

impl<F: Future> Future for Cancelable<F> {
    type Output = Option<F::Output>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        if self.cell.is_cancelled() {
            return std::task::Poll::Ready(None);
        }
        *self.cell.waker.borrow_mut() = Some(cx.waker().clone());
        self.fut.as_mut().poll(cx).map(Some)
    }
}

/// 앞서 가져오기 같은 추측 요청이 통로의 마지막 자리를 차지하지 못하게 남겨 두는 자리 수. 진짜 일(파서가 이른 스크립트·페이지 요청)은 늘 이만큼은 쓸 수 있다.
pub const RESERVED_FOR_REAL: usize = 2;

pub struct Net {
    port: Rc<dyn FetchPort>,
    limits: NetLimits,
    pending: Cell<usize>,
    /// 차례를 기다리는 요청의 깨우개(먼저 온 순서).
    waiters: RefCell<std::collections::VecDeque<(u64, std::task::Waker)>>,
    next_ticket: Cell<u64>,
    bytes: Cell<u64>,
    requests: Cell<u32>,
    /// 추측 요청(앞서 가져오기)의 몫: 나가 있는 것, 차례를 기다리는 것(번호), 지금까지 보낸 것. 읽기가 끝나기를 기다릴 일인지 가를 때 뺀다.
    spec_pending: Cell<usize>,
    spec_tickets: RefCell<std::collections::HashSet<u64>>,
    spec_requests: Cell<u32>,
    channel_error: RefCell<Option<String>>,
}

/// 통로에 내보낸 요청 하나의 자리. 놓으면(응답이 왔거나 취소돼 future가 버려지면) 기다리는 요청 하나를 깨운다.
struct Slot(Rc<Net>, bool);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.pending.set(self.0.pending.get().saturating_sub(1));
        if self.1 {
            self.0.spec_pending.set(self.0.spec_pending.get().saturating_sub(1));
        }
        // 맨 앞 대기자를 깨운다(대기열에서는 자기 차례에 자리를 얻을 때 스스로 빠진다)
        if let Some((_, w)) = self.0.waiters.borrow().front() {
            w.wake_by_ref();
        }
    }
}

/// 통로의 자리가 날 때까지 기다리는 future. 버려지면 대기열에서 빠진다.
struct Acquire {
    net: Rc<Net>,
    ticket: Option<u64>,
    speculative: bool,
    /// 통로가 가득 차서 기다릴 때 다시 보는 깨우개(통로 쪽에서 취소된 요청의 자리가 비는 것은 알려 주는 곳이 없어 짧게 쉬며 다시 본다).
    retry: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Future for Acquire {
    type Output = Slot;
    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Slot> {
        let net = self.net.clone();
        let first_in_line = match self.ticket {
            None => net.waiters.borrow().is_empty(),
            Some(t) => net.waiters.borrow().front().is_some_and(|(f, _)| *f == t),
        };
        let port_full = net.port_full();
        if net.pending.get() < net.limits.max_pending && first_in_line && !port_full {
            if let Some(t) = self.ticket.take() {
                net.waiters.borrow_mut().retain(|(w, _)| *w != t);
                net.spec_tickets.borrow_mut().remove(&t);
            }
            net.pending.set(net.pending.get() + 1);
            if self.speculative {
                net.spec_pending.set(net.spec_pending.get() + 1);
            }
            // 자리가 더 남았으면 다음 대기자도 깨운다(한 번에 여러 자리가 비었을 때 깨우기를 놓치지 않는다)
            if net.pending.get() < net.limits.max_pending {
                if let Some((_, w)) = net.waiters.borrow().front() {
                    w.wake_by_ref();
                }
            }
            return std::task::Poll::Ready(Slot(net, self.speculative));
        }
        let t = *self.ticket.get_or_insert_with(|| {
            let t = net.next_ticket.get();
            net.next_ticket.set(t + 1);
            t
        });
        if self.speculative {
            net.spec_tickets.borrow_mut().insert(t);
        }
        {
            let mut w = net.waiters.borrow_mut();
            match w.iter_mut().find(|(k, _)| *k == t) {
                Some(e) => e.1 = cx.waker().clone(),
                None => w.push_back((t, cx.waker().clone())),
            }
        }
        if port_full && net.pending.get() < net.limits.max_pending {
            // 자리가 없는 까닭이 통로(취소됐지만 답이 안 온 요청이 쥔 자리)면 짧게 쉬었다가 다시 본다
            let sleep = self.retry.get_or_insert_with(|| Box::pin(tokio::time::sleep(Duration::from_millis(5))));
            if sleep.as_mut().poll(cx).is_ready() {
                self.retry = None;
                cx.waker().wake_by_ref();
            }
        } else {
            self.retry = None;
        }
        std::task::Poll::Pending
    }
}

impl Drop for Acquire {
    fn drop(&mut self) {
        if let Some(t) = self.ticket.take() {
            self.net.spec_tickets.borrow_mut().remove(&t);
            let mut w = self.net.waiters.borrow_mut();
            let was_front = w.front().is_some_and(|(f, _)| *f == t);
            w.retain(|(k, _)| *k != t);
            // 맨 앞이 사라졌으면 다음 요청이 자리를 볼 수 있게 깨운다
            if was_front && self.net.pending.get() < self.net.limits.max_pending {
                if let Some((_, nxt)) = w.front() {
                    nxt.wake_by_ref();
                }
            }
        }
    }
}

impl Net {
    pub fn new(port: Rc<dyn FetchPort>, limits: NetLimits) -> Rc<Net> {
        Rc::new(Net {
            port,
            limits,
            pending: Cell::new(0),
            waiters: RefCell::new(std::collections::VecDeque::new()),
            next_ticket: Cell::new(0),
            bytes: Cell::new(0),
            requests: Cell::new(0),
            spec_pending: Cell::new(0),
            spec_tickets: RefCell::new(std::collections::HashSet::new()),
            spec_requests: Cell::new(0),
            channel_error: RefCell::new(None),
        })
    }

    /// 통로에 나가 답을 기다리는 요청 수.
    pub fn pending(&self) -> usize {
        self.pending.get()
    }

    /// 통로의 자리를 기다리는 요청 수.
    pub fn queued(&self) -> usize {
        self.waiters.borrow().len()
    }

    /// 나가 있는 요청 가운데 추측 요청(앞서 가져오기)이 아닌 것의 수. 읽기가 기다릴 일을 가를 때 쓴다.
    pub fn pending_real(&self) -> usize {
        self.pending.get().saturating_sub(self.spec_pending.get())
    }

    /// 차례를 기다리는 요청 가운데 추측 요청이 아닌 것의 수.
    pub fn queued_real(&self) -> usize {
        let spec = self.spec_tickets.borrow();
        self.waiters.borrow().iter().filter(|(t, _)| !spec.contains(t)).count()
    }

    /// 지금까지 보낸 요청 가운데 추측 요청이 아닌 것의 수.
    pub fn requests_real(&self) -> u32 {
        self.requests.get().saturating_sub(self.spec_requests.get())
    }

    /// 통로가 쥔 요청 자리가 가득 찼는가(취소됐지만 답이 안 온 요청의 자리 포함).
    fn port_full(&self) -> bool {
        self.port.outstanding().is_some_and(|(used, cap)| used >= cap)
    }

    /// 추측 요청을 하나 더 내보내도 진짜 일의 자리를 남기는가: 세션의 동시 한도와 통로의 상한 모두에서 `RESERVED_FOR_REAL`개가 남아야 한다.
    /// 통로의 자리에는 문서 이동으로 버려진 옛 요청(답이 아직 안 온 것)도 든다.
    /// `started`는 호출한 쪽이 이미 내보냈다고 세는 추측 요청의 수다: 아직 한 번도 poll되지 않아 이 장부에 오르지 않은 것까지 합쳐 따진다.
    pub fn has_room_for_speculative(&self, started: usize) -> bool {
        let known_spec = self.spec_pending.get() + self.spec_tickets.borrow().len();
        let not_yet_counted = started.saturating_sub(known_spec);
        let used = self.pending.get() + self.waiters.borrow().len() + not_yet_counted;
        if used + RESERVED_FOR_REAL >= self.limits.max_pending {
            return false;
        }
        match self.port.outstanding() {
            Some((used, cap)) => used + not_yet_counted + RESERVED_FOR_REAL < cap,
            None => true,
        }
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.get()
    }

    pub fn requests(&self) -> u32 {
        self.requests.get()
    }

    /// 통로가 깨졌다면 그 사유(읽기를 실패시켜야 한다).
    pub fn channel_error(&self) -> Option<String> {
        if let Some(e) = self.channel_error.borrow().clone() {
            return Some(e);
        }
        // 통로 자체가 깨졌는지도 본다: 진행 중인 요청이 없어도 위반은 읽기를 실패시킨다
        let why = self.port.broken()?;
        self.fail_channel(&why);
        Some(why)
    }

    fn fail_channel(&self, why: &str) {
        let mut e = self.channel_error.borrow_mut();
        if e.is_none() {
            *e = Some(why.to_owned());
        }
    }

    /// 통로를 쓰지 않는 요청(`data:`)도 요청 수 한도에 센다: 끝없이 data: 주소를 가져오는 페이지가 한도 밖에서 CPU와 메모리를 쓰지 못하게 한다.
    /// 한도를 넘었으면 오류이고, 아니면 요청 하나를 센다. 본문 크기는 만든 뒤 `charge_local`로 센다.
    pub fn begin_local(&self) -> Result<(), PortError> {
        if let Some(why) = self.channel_error() {
            return Err(PortError::Channel(why));
        }
        if self.requests.get() >= self.limits.max_requests {
            return Err(PortError::Request(format!("request limit reached ({} requests per read)", self.limits.max_requests)));
        }
        if self.bytes.get() >= self.limits.max_total_bytes {
            return Err(PortError::Request("the response byte budget of this read is used up".into()));
        }
        self.requests.set(self.requests.get() + 1);
        Ok(())
    }

    /// 통로를 쓰지 않고 만든 응답 본문 `len` 바이트를 누적 바이트에 센다(`send`와 같은 규칙: 넘기는 응답은 버리고 예산을 바닥낸다).
    pub fn charge_local(&self, len: usize) -> Result<(), PortError> {
        let total = self.bytes.get().saturating_add(len as u64);
        if total > self.limits.max_total_bytes {
            self.bytes.set(self.limits.max_total_bytes);
            return Err(PortError::Request("the response byte budget of this read is used up".into()));
        }
        self.bytes.set(total);
        Ok(())
    }

    /// 요청 하나를 보낸다. 한도를 넘으면 통로에 닿지 않고 그 요청만 실패한다. 반환한 future를 버리면 요청을 취소한 것이다.
    pub fn send(self: &Rc<Net>, req: PortRequest) -> Pin<Box<dyn Future<Output = Result<PortResponse, PortError>>>> {
        self.send_with(req, false)
    }

    /// `send`와 같되 `speculative`이면 추측 요청(앞서 가져오기)으로 센다: 읽기가 끝나기를 기다릴 일에 들지 않는다(`pending_real`·`queued_real`·`requests_real`).
    pub fn send_with(self: &Rc<Net>, req: PortRequest, speculative: bool) -> Pin<Box<dyn Future<Output = Result<PortResponse, PortError>>>> {
        let me = self.clone();
        Box::pin(async move {
            if let Some(why) = me.channel_error() {
                return Err(PortError::Channel(why));
            }
            if me.requests.get() >= me.limits.max_requests {
                return Err(PortError::Request(format!("request limit reached ({} requests per read)", me.limits.max_requests)));
            }
            if me.bytes.get() >= me.limits.max_total_bytes {
                return Err(PortError::Request("the response byte budget of this read is used up".into()));
            }
            if me.pending.get() >= me.limits.max_pending && me.waiters.borrow().len() >= me.limits.max_queued {
                return Err(PortError::Request(format!("too many pending requests ({} waiting)", me.limits.max_queued)));
            }
            let _slot = Acquire { net: me.clone(), ticket: None, speculative, retry: None }.await;
            // 기다리는 동안 통로가 깨졌거나 예산이 바닥났을 수 있다
            if let Some(why) = me.channel_error() {
                return Err(PortError::Channel(why));
            }
            if me.bytes.get() >= me.limits.max_total_bytes {
                return Err(PortError::Request("the response byte budget of this read is used up".into()));
            }
            if me.requests.get() >= me.limits.max_requests {
                return Err(PortError::Request(format!("request limit reached ({} requests per read)", me.limits.max_requests)));
            }
            me.requests.set(me.requests.get() + 1);
            if speculative {
                me.spec_requests.set(me.spec_requests.get() + 1);
            }
            let r = me.port.send(req).await;
            match r {
                Ok(resp) => {
                    // 누적 상한은 받은 뒤 센다: 상한을 넘기는 응답은 버리고 그 요청을 실패시킨다(다음 요청부터는 위 검사로 막힌다)
                    let total = me.bytes.get().saturating_add(resp.body.len() as u64);
                    if total > me.limits.max_total_bytes {
                        me.bytes.set(me.limits.max_total_bytes);
                        return Err(PortError::Request("the response byte budget of this read is used up".into()));
                    }
                    me.bytes.set(total);
                    Ok(resp)
                }
                Err(PortError::Channel(why)) => {
                    me.fail_channel(&why);
                    Err(PortError::Channel(why))
                }
                Err(e) => Err(e),
            }
        })
    }
}
