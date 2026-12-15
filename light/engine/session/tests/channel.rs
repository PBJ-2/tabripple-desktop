//! 통로 무결성 시험: 요청이 나가 있지 않을 때 통로가 깨져도 읽기는 실패한다(설계 3.4: 중개자 통로 무결성 위반은 읽기를 실패시킨다).
mod common;
mod site;
use site::*;
use tabripple_read_session::{read, FetchPort, PortFuture, PortRequest, ReadError};

/// 첫 요청의 답을 준 뒤 통로가 깨졌다고 알리는 통로(이미 끝난 번호에 두 번째 답이 오는 경우를 흉내 낸다).
struct BreaksAfterFirstAnswer {
    inner: std::rc::Rc<Site>,
    broken: std::rc::Rc<std::cell::RefCell<Option<String>>>,
}

impl FetchPort for BreaksAfterFirstAnswer {
    fn send(&self, req: PortRequest) -> PortFuture {
        let fut = self.inner.send(req);
        let broken = self.broken.clone();
        Box::pin(async move {
            let r = fut.await;
            *broken.borrow_mut() = Some("the fetch broker answered request 1 twice".into());
            r
        })
    }

    fn broken(&self) -> Option<String> {
        self.broken.borrow().clone()
    }
}

#[test]
fn a_channel_that_breaks_while_no_request_is_in_flight_fails_the_read() {
    let site = Site::routes(vec![("/", Box::new(|| html("<!doctype html><title>t</title><p>static</p>")))]);
    let port: std::rc::Rc<dyn FetchPort> = std::rc::Rc::new(BreaksAfterFirstAnswer { inner: site.clone(), broken: Default::default() });
    let r = common::block_on(read(job("https://a.test/"), port, base_cfg()));
    assert!(matches!(&r, Err(ReadError::Channel(m)) if m.contains("twice")), "the read must not succeed on a broken channel: {:?}", r.err());
    // 멀쩡한 통로는 그대로 성공한다
    assert!(run_read(&site, "https://a.test/").is_ok());
}
