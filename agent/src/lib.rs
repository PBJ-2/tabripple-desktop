//! tabripple-agent: AI 에이전트(Claude Code, Codex 등)가 TabRipple Desktop을 조종하는 층.
//!
//! - 서버(앱 안): `server`가 데이터 폴더의 유닉스 소켓(0600, TCP 포트 없음)에서 JSON-RPC를 받고, `agent::Agent`가 컨트롤러로 처리한다.
//! - 도구: 탭(`tabs`·`open`·`activate`·`close`), 작업공간(`workspace_*`, 사용자의 크롬 프로필 고르기는 `profiles`), 페이지(`snapshot`·`click`·`type`·`press`·`select`·`scroll`·`wait`·`goto`·`back`·`read`·`screenshot`).
//!   표는 `tools`에 한 벌만 있고 CLI 인자와 MCP 스키마가 모두 거기서 나온다.
//! - 가벼운 읽기: `light`(`web_read`: 탭을 열지 않고 샌드박스 헬퍼 프로세스의 가벼운 엔진으로 읽는다. 헬퍼는 `../light`).
//! - 클라이언트: `client`(소켓), `cli`(`tabripple` 명령), `mcp`(`tabripple mcp` 표준 입출력 서버), `render`(결과를 글로).
//! - 순수 부분: `snapshot`(접근성 트리 → 압축 스냅샷), `refs`(요소 번호 장부), `keys`, `urlcheck`, `settings`, `actionlog`, `audit`(기록 요약).
//! - 개인정보: `privacy`(사용자 탭 노출·민감 사이트·로그인 허용 사이트·유출 판단 규칙), `logins`(허용 사이트 쿠키를 작업공간 문맥에 복사),
//!   `egress`(로그인한 내용을 읽은 뒤의 유출 잠금), `pairing`(처음 연결하는 클라이언트를 사용자가 허용), `consent`(앱의 확인 창).
//!
//! 설계는 ego-browser(MIT)의 에이전트 층에서 가져왔다. THIRD_PARTY_NOTICES.md 참고.
pub mod actionlog;
pub mod agent;
pub mod audit;
pub mod cdpx;
pub mod chrome_settings;
pub mod cli;
pub mod client;
pub mod consent;
pub mod control;
#[cfg(test)]
mod control_tests;
mod egress;
pub mod error;
mod guard;
pub mod keys;
mod links;
pub mod light;
pub mod lock;
pub mod logins;
pub mod mcp;
pub mod pageops;
pub mod pairing;
pub mod profiles;
#[cfg(test)]
mod profile_tests;
pub mod privacy;
pub mod refs;
#[cfg(test)]
mod keep_settings_tests;
#[cfg(test)]
mod rekey_tests;
pub mod render;
#[cfg(feature = "script")]
pub mod script;
pub mod server;
pub mod settings;
pub mod settings_page;
mod settings_view;
pub mod settings_strings;
pub mod snapshot;
pub mod tools;
pub mod ui;
pub mod workspace_strings;
pub mod urlcheck;
pub mod wspersist;

pub use agent::{Agent, HOST_NOT_READY, HiddenReservation, TabHost, hidden_window_url};
pub use ui::{quiet_activation, quiet_targets, Activity, ActivityKind, Control, FrameMeta, HandoffReason, PreviewFrame, PreviewHandle, TabSummary, UiSnapshot, WorkspaceSummary};
pub use consent::{Answer, Approver, Dialog, PromptTiming};
pub use links::LinkTarget;
pub use error::{Kind, RpcError};
pub use settings::AgentSettings;
