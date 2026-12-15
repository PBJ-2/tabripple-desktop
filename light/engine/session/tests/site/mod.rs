//! 시험용 가짜 사이트: 중개자 대신 `FetchPort`가 되어 요청마다 정해 둔 응답(지연 포함)을 주고 받은 요청을 기록한다.
//! 실제 소켓을 열지 않는다(시험 서버는 이 프로세스 안의 함수다). 중개자·헬퍼 쪽 통로 시험은 helper 크레이트에 있다.
#![allow(dead_code)]
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use tabripple_read_session::{read, FetchPort, PortError, PortFuture, PortRequest, PortResponse, ReadConfig, ReadError, ReadJob, ReadOutput, SessionConfig};
use url::Url;

#[derive(Clone, Debug)]
pub struct Logged {
    /// 요청이 통로에 알린 본문 상한(`PortRequest::max_bytes`).
    pub max_bytes: Option<usize>,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub credentials: bool,
}

impl Logged {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn path(&self) -> String {
        let u = Url::parse(&self.url).unwrap();
        match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_owned(),
        }
    }
}

pub enum Reply {
    Ok(PortResponse, Duration),
    Fail(PortError, Duration),
}

pub fn html(body: &str) -> Reply {
    resp(200, &[("content-type", "text/html; charset=utf-8")], body)
}

pub fn js(body: &str) -> Reply {
    resp(200, &[("content-type", "text/javascript")], body)
}

pub fn text(body: &str) -> Reply {
    resp(200, &[("content-type", "text/plain")], body)
}

pub fn resp(status: u16, headers: &[(&str, &str)], body: &str) -> Reply {
    Reply::Ok(PortResponse { status, headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), body: body.as_bytes().to_vec() }, Duration::ZERO)
}

pub fn redirect(status: u16, to: &str) -> Reply {
    resp(status, &[("location", to)], "")
}

pub fn slow(r: Reply, ms: u64) -> Reply {
    let d = Duration::from_millis(ms);
    match r {
        Reply::Ok(p, _) => Reply::Ok(p, d),
        Reply::Fail(e, _) => Reply::Fail(e, d),
    }
}

pub fn blocked(why: &str) -> Reply {
    Reply::Fail(PortError::Request(why.into()), Duration::ZERO)
}

type Handler = Box<dyn Fn(&Logged) -> Reply>;

pub struct Site {
    handler: Handler,
    pub log: Rc<RefCell<Vec<Logged>>>,
    pub in_flight: Rc<Cell<usize>>,
    pub max_in_flight: Rc<Cell<usize>>,
    /// 응답을 주기 전에 버려진(취소된) 요청의 경로.
    pub dropped: Rc<RefCell<Vec<String>>>,
}

struct Flight {
    n: Rc<Cell<usize>>,
    dropped: Rc<RefCell<Vec<String>>>,
    path: String,
    done: bool,
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.n.set(self.n.get() - 1);
        if !self.done {
            self.dropped.borrow_mut().push(self.path.clone());
        }
    }
}

impl Site {
    pub fn new(handler: impl Fn(&Logged) -> Reply + 'static) -> Rc<Site> {
        Rc::new(Site { handler: Box::new(handler), log: Rc::default(), in_flight: Rc::default(), max_in_flight: Rc::default(), dropped: Rc::default() })
    }

    /// 경로(쿼리 포함)로 응답을 고르는 표. 없는 경로는 404.
    pub fn routes(table: Vec<(&'static str, Box<dyn Fn() -> Reply>)>) -> Rc<Site> {
        let map: HashMap<&'static str, Box<dyn Fn() -> Reply>> = table.into_iter().collect();
        Site::new(move |req| match map.get(req.path().as_str()) {
            Some(f) => f(),
            None => resp(404, &[("content-type", "text/plain")], "not found"),
        })
    }

    pub fn requests(&self) -> Vec<Logged> {
        self.log.borrow().clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.log.borrow().iter().map(|l| format!("{} {}", l.method, l.path())).collect()
    }

    pub fn find(&self, method: &str, path: &str) -> Vec<Logged> {
        self.log.borrow().iter().filter(|l| l.method == method && l.path() == path).cloned().collect()
    }
}

impl FetchPort for Site {
    fn send(&self, req: PortRequest) -> PortFuture {
        let logged = Logged { max_bytes: req.max_bytes, method: req.method, url: req.url, headers: req.headers, body: req.body, credentials: req.credentials };
        self.log.borrow_mut().push(logged.clone());
        let reply = (self.handler)(&logged);
        let n = self.in_flight.clone();
        n.set(n.get() + 1);
        self.max_in_flight.set(self.max_in_flight.get().max(n.get()));
        let flight = Flight { n, dropped: self.dropped.clone(), path: logged.path(), done: false };
        Box::pin(async move {
            // 구조체 전체를 옮겨 담는다(필드만 캡처하면 Flight가 곧바로 버려져 겹침이 세어지지 않는다)
            let mut flight = flight;
            let (delay, out) = match reply {
                Reply::Ok(p, d) => (d, Ok(p)),
                Reply::Fail(e, d) => (d, Err(e)),
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            flight.done = true;
            out
        })
    }
}

/// `Rc<Site>`를 `Rc<dyn FetchPort>`로.
pub fn port(site: &Rc<Site>) -> Rc<dyn FetchPort> {
    site.clone()
}

/// 중개자 통로(helper의 `BrokerPort`)처럼 처리 중 요청 수에 상한이 있는 통로: 취소됐지만 답이 오지 않은 요청도 `hold`가 지날 때까지 자리를 쥐고,
/// 상한을 넘는 요청은 보내지 않고 실패시킨다.
pub struct CappedPort {
    pub site: Rc<Site>,
    pub held: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub cap: usize,
    /// 취소된 요청이 자리를 쥐는 시간(중개자가 그 요청의 응답을 보내 올 때까지).
    pub hold: Duration,
    /// 상한 때문에 거절된 요청 수.
    pub refused: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl CappedPort {
    pub fn new(site: &Rc<Site>, cap: usize, hold: Duration) -> Rc<CappedPort> {
        Rc::new(CappedPort { site: site.clone(), held: Default::default(), cap, hold, refused: Default::default() })
    }
}

struct Held {
    held: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    done: bool,
    hold: Duration,
}

impl Drop for Held {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        if self.done {
            self.held.fetch_sub(1, Ordering::SeqCst);
        } else {
            // 취소: 중개자의 답이 올 때까지 자리를 쥔다
            let (held, hold) = (self.held.clone(), self.hold);
            tokio::spawn(async move {
                tokio::time::sleep(hold).await;
                held.fetch_sub(1, Ordering::SeqCst);
            });
        }
    }
}

impl FetchPort for CappedPort {
    fn outstanding(&self) -> Option<(usize, usize)> {
        Some((self.held.load(std::sync::atomic::Ordering::SeqCst), self.cap))
    }

    fn send(&self, req: PortRequest) -> PortFuture {
        use std::sync::atomic::Ordering;
        if self.held.load(Ordering::SeqCst) >= self.cap {
            self.refused.fetch_add(1, Ordering::SeqCst);
            return Box::pin(async move { Err(PortError::Request("too many outstanding requests".into())) });
        }
        self.held.fetch_add(1, Ordering::SeqCst);
        let guard = Held { held: self.held.clone(), done: false, hold: self.hold };
        let inner = self.site.send(req);
        Box::pin(async move {
            let mut guard = guard;
            let r = inner.await;
            guard.done = true;
            r
        })
    }
}

pub fn job(url: &str) -> ReadJob {
    ReadJob { url: Url::parse(url).unwrap(), timeout: Duration::from_secs(20), settle: Duration::from_millis(1_500) }
}

pub fn base_cfg() -> ReadConfig {
    ReadConfig { session: SessionConfig { virtual_time: true, ..Default::default() }, ..ReadConfig::default() }
}

/// 실제 시계(타이머가 정말로 흐르고, 가짜 사이트의 지연과 같은 시간선에서 경쟁한다).
pub fn real_cfg() -> ReadConfig {
    ReadConfig { session: SessionConfig { virtual_time: false, ..Default::default() }, ..ReadConfig::default() }
}

/// 가상 시계로 읽는다(타이머는 기다리지 않고 건너뛰고, 가짜 사이트의 지연만 실제로 흐른다).
pub fn run_read(site: &Rc<Site>, url: &str) -> Result<ReadOutput, ReadError> {
    super::common::block_on(read(job(url), port(site), base_cfg()))
}

pub fn run_read_with(site: &Rc<Site>, url: &str, cfg: ReadConfig) -> Result<ReadOutput, ReadError> {
    super::common::block_on(read(job(url), port(site), cfg))
}

pub fn ok(r: Result<ReadOutput, ReadError>) -> ReadOutput {
    match r {
        Ok(o) => o,
        Err(e) => panic!("the read failed: {e:?}"),
    }
}

/// 읽기가 끝난 문서에서 식을 계산한다.
pub fn eval(out: &mut ReadOutput, src: &str) -> String {
    match out.session_mut().eval("test.js", src) {
        Ok(v) => v,
        Err(e) => panic!("script failed: {e:?}\n{src}"),
    }
}
