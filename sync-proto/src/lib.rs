//! TabRipple 동기화 2판 프로토콜(`docs/sync-v2-design.md`).
//!
//! 종단 간 암호(설계 4장)와 전송 형식(envelope, 요청·응답 타입, 상한, 종류·id 형식, 설계 2.5·5장).
//! 동기화 서버(`sync-server/`)와 데스크톱이 함께 쓴다.

pub mod crypto;
pub mod wire;
