//! TabRipple Light 헬퍼: 별도 프로세스에서 페이지를 읽는 가벼운 엔진(V8 스크립트, DOM, 가져오기)을 표준 입출력 JSON-RPC로 내놓는다.
//! 읽기 엔진은 `../engine`의 자체 크레이트(문서 모델·세션)이고, 이 크레이트는 프로토콜·샌드박스·한도·가져오기 통로와 결과 포장이다.
pub mod engine;
pub mod limits;
pub mod port;
pub mod protocol;
pub mod sandbox;
pub mod selfcheck;
pub mod server;

use std::sync::atomic::{AtomicBool, Ordering};

static SANDBOXED: AtomicBool = AtomicBool::new(false);

/// 샌드박스가 걸려 있는가.
pub fn sandbox_active() -> bool {
    SANDBOXED.load(Ordering::SeqCst)
}

pub fn set_sandboxed(v: bool) {
    SANDBOXED.store(v, Ordering::SeqCst);
}
