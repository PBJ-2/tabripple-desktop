//! 시험 공용 도구: 세션 만들기, 스크립트 실행, 이벤트 루프 구동.
#![allow(dead_code)]
use std::cell::RefCell;
use std::time::Duration;
use tabripple_read_session::{EvalError, LoopReport, Session, SessionConfig};

pub const PAGE: &str = "<!doctype html><html><head><title>t</title></head><body><div id=root><p id=a class='x y'>hello</p><p id=b>world</p></div></body></html>";

thread_local! {
    static RT: RefCell<Option<&'static tokio::runtime::Runtime>> = const { RefCell::new(None) };
}

/// 환경변수 `TABRIPPLE_TEST_SNAPSHOT`에 시작 스냅샷 파일(`snapshot.rs`의 `write_snapshot_file`이 만든다)의 경로가 있으면, 이 프로세스의 모든 세션이
/// 그 스냅샷으로 시작한다. 전체 시험을 스냅샷 모드로도 돌려 보는 용도다(없으면 JS 소스를 평가해 시작한다).
fn install_test_snapshot() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(path) = std::env::var_os("TABRIPPLE_TEST_SNAPSHOT") {
            let bytes: &'static [u8] = Box::leak(std::fs::read(path).expect("the snapshot file").into_boxed_slice());
            let set = tabripple_read_session::set_default_startup_snapshot(tabripple_read_session::StartupSnapshot { fingerprint: tabripple_read_session::startup_snapshot_fingerprint(), data: bytes });
            assert!(set, "the default snapshot was already set");
        }
    });
}

/// V8은 지연 task를 위해 tokio 런타임 안에서 만들어져야 한다. 시험 스레드마다 한 번 만들어 그 스레드에 들어간 채로 둔다.
fn rt() -> &'static tokio::runtime::Runtime {
    install_test_snapshot();
    RT.with(|r| {
        *r.borrow_mut().get_or_insert_with(|| {
            let rt: &'static tokio::runtime::Runtime = Box::leak(Box::new(tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")));
            std::mem::forget(rt.enter());
            rt
        })
    })
}

pub fn session(html: &str) -> Session {
    session_with(html, SessionConfig { virtual_time: true, ..Default::default() })
}

pub fn session_with(html: &str, cfg: SessionConfig) -> Session {
    rt();
    Session::from_html("https://example.test/dir/page.html?q=1", html, cfg).expect("session")
}

/// `session_with`처럼 만들되 실패를 오류로 돌려준다(파싱·초기 한도 시험용).
pub fn try_session(html: &str, cfg: SessionConfig) -> Result<Session, EvalError> {
    rt();
    Session::from_html("https://example.test/dir/page.html?q=1", html, cfg)
}

/// 스크립트를 실행하고 결과 문자열을 돌려준다(예외면 패닉).
pub fn run(s: &mut Session, src: &str) -> String {
    match s.eval("test.js", src) {
        Ok(v) => v,
        Err(e) => panic!("script failed: {e:?}\n--- source ---\n{src}"),
    }
}

pub fn run_err(s: &mut Session, src: &str) -> EvalError {
    s.eval("test.js", src).expect_err("script should fail")
}

pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    rt().block_on(f)
}

/// 가상 시계에서 `settle` 동안 이벤트 루프를 돌린다.
pub fn settle(s: &mut Session, ms: u64) -> LoopReport {
    block_on(s.run_loop(Duration::from_millis(ms)))
}
