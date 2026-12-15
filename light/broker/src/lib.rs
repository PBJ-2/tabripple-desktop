//! TabRipple Light 가져오기 중개자(fetch broker).
//!
//! 가벼운 읽기 헬퍼(`tabripple-light`)는 신뢰하지 않는 페이지 스크립트를 돌리므로 네트워크를 전혀 갖지 않는다(샌드박스가 막는다).
//! 엔진이 내는 모든 요청(문서, 리다이렉트 한 걸음, 하위 자원, 페이지의 fetch·XHR)은 파이프로 부모 프로세스의 중개자에게 오고,
//! 중개자가 검사(http·https, 사설망·메타데이터 차단, 이름 풀이 뒤 주소 고정, 한도)한 뒤 대신 보낸다. 사용자 쿠키는 중개자에만 있다.
//!
//! - `wire`: 헬퍼와 같이 쓰는 프로토콜(틀, 스키마, 상한). 헬퍼는 기본 기능을 끄고 이것만 쓴다.
//! - `server`: 중개자 본체(`Broker`), `policy`: 요청 검사, `spawn`: 헬퍼에 통로를 물려주기.
pub mod wire;

#[cfg(feature = "broker")]
pub mod policy;
#[cfg(feature = "broker")]
pub mod server;
#[cfg(feature = "broker")]
pub mod spawn;

#[cfg(feature = "broker")]
pub use server::{system_lookup, Broker, Config, Limits, LookupFn, ProxyChoice, Report, Tap, UserCookie};
#[cfg(feature = "broker")]
pub use spawn::HelperPipes;
