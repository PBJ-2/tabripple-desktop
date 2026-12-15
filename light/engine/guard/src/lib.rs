//! TabRipple Light 가져오기 보호막(`tabripple-fetch-guard`).
//!
//! 부모 프로세스(중개자)만 쓴다. 주소 분류, 검증한 주소로만 연결, 프록시 경로(HTTP 프록시·CONNECT·`NO_PROXY`), TLS 검증, 풀어낸 크기 제한과
//! 합계 예산을 맡는다. DOM·V8·헬퍼를 모르고, 쿠키도 모른다(쿠키는 `tabripple-cookie-state`와 중개자가 맡는다).
//! 근거 표준과 확인일은 각 모듈 머리말에 적었다.
pub mod addr;
pub mod body;
mod client;
mod conn;
mod pool;
pub mod route;
mod tls;

pub use addr::{check_resolved, forbidden_reason, is_forbidden_ip, special_name_reason};
pub use body::{BodyCollector, BodyError, ByteBudget};
pub use client::{check_url_target, system_lookup, Guard, GuardConfig, GuardError, LookupFn, Request, Response};
pub use route::{ProxyEndpoint, ProxyEnv, ProxyMode};
