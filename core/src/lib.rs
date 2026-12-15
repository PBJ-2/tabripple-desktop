//! tabripple-core: 크로미움 브라우저를 CDP만으로 다루는 탭 컨트롤러(엔진 독립).
//!
//! - 전송로: `transport`(WebSocket·파이프·콜백) 위의 `cdp` 클라이언트가 브라우저 수준 연결에서 flatten 세션으로 탭마다 말한다.
//! - 순수 규칙: `tabs`(MRU·opener), `policy`(동결·보관 대상), `archive`, `frozen_url`, `layers`(스냅샷 → 링크·글자), `frozen_page`(HTML).
//! - 동작: `controller`(공개 API) · `events`(탭 추적·전환) · `pins`(핀 상태) · `doc`(no-store·POST 문서, 시크릿 탭) · `freeze` · `revive`, 저장은 `store`, 동결 화면 응답은 `site` + `page_server`,
//!   보관함 화면(`tabripple://archive/`) 응답은 `archive_page`, 앱을 껐다 켜도 이어지는 탭 목록의 저장·복원은 `session`.
//! - 디스크에 쓰는 사용자 데이터는 모두 `vault`(인증 암호화, 키는 `keychain`)를 거친다.
//! - 페이지 쪽 스크립트는 `js`에만 있다(이유는 그 파일 머리말).
pub mod app_nav;
#[cfg(test)]
mod attach_tests;
pub mod archive;
pub mod archive_page;
pub mod bounds;
pub mod bridge;
pub mod budget;
pub mod capture;
pub mod cdp;
pub mod controller;
// 페이지 쪽 읽기의 조각(`deep_js!` …)을 뒤의 모듈(`cover`)이 함께 쓴다
#[macro_use]
pub mod controls;
mod copy_link;
mod cover;
mod discard;
#[cfg(test)]
mod discard_tests;
pub mod doc;
pub mod events;
pub mod error;
#[cfg(any(test, feature = "testkit"))]
pub mod fakebrowser;
mod focus;
pub mod footprint;
pub mod freeze;
#[cfg(test)]
mod freeze_tests;
pub mod frozen_icon;
pub mod frozen_mark;
pub mod frozen_page;
pub mod frozen_url;
mod history;
pub mod hybrid;
pub mod idle;
pub mod js;
pub mod keep;
mod keep_next;
#[cfg(test)]
mod keep_tests;
#[cfg(target_os = "macos")]
pub mod keychain;
pub mod layers;
pub mod liveapp;
pub mod navlog;
pub mod page;
pub mod page_server;
mod pins;
pub mod policy;
pub mod prerender;
mod prewarm;
pub mod quiet_close;
pub mod revive;
pub mod seal;
pub mod sense;
pub mod session;
pub mod settings;
pub mod site;
pub mod store;
pub mod sync_cdp;
pub mod tabs;
pub mod trace;
pub mod transfers;
pub mod transport;
pub mod tuning;
pub mod unattended;
pub mod util;
pub mod vault;
pub mod wipe;
pub mod writes;

pub use controller::{AgentActing, Content, Controller, Flying, MemoryStatus, SweepReport, TabView};
pub use footprint::{FootprintSource, ProcSample};
pub use freeze::FreezeOutcome;
pub use policy::Skip;
pub use settings::Settings;
