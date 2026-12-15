//! TabRipple Light 세션(설계 문서 `DESIGN-own-engine.md` 3.2·3.3·3.5, 3·4단계).
//!
//! `tabripple-read-model`의 arena 문서를 deno_core 위의 JS 객체로 보여 주고, 렌더링 없는 이벤트 루프를 구동한다.
//!
//! - `ops`: JS에 여는 좁은 동기 op(노드 핸들은 `NodeKey::pack` 숫자, op마다 세대·종류 검증).
//! - `sched`: task 큐와 타이머(단조 시계 최소 힙, 취소 id, 중첩 수준에 따른 4ms 하한, 가상 시계).
//! - `session`: V8 realm, 감시 스레드, 한도, 이벤트 루프, 안전 지점의 회수(`collect`).
//! - `html`: HTML 조각 직렬화(innerHTML·outerHTML)와 이름 검사.
//! - `js/`: 표준에서 쓴 작은 JS 환경(IDL, 이벤트, 컬렉션, 노드 레지스트리, 노드, HTML 요소, MutationObserver, 저장소, 이동, 전역).
//!
//! - `net`·`fetchcore`·`script`·`modules`·`load`·`read`(4단계): 문서·스크립트·fetch가 모두 `FetchPort` 하나를 지나는 읽기 흐름.
//!
//! 이 크레이트에는 소켓 라이브러리가 없다. 통로의 구현(중개자와 말하는 fd 3·4 틀)은 helper의 `port.rs`에 있고 기본 `read`에는 연결되어 있지 않다.
pub mod fetchcore;
pub mod html;
mod load;
mod modules;
pub mod net;
mod ops;
mod preload;
pub mod read;
pub mod sched;
mod script;
mod session;
pub mod state;
mod style;

pub use net::{FetchPort, NetLimits, PortError, PortFuture, PortRequest, PortResponse};
pub use read::{read, Completion, Extracted, ExtractOptions, ReadConfig, ReadError, ReadJob, ReadOutput};
pub use session::{create_startup_snapshot, set_default_startup_snapshot, startup_snapshot_fingerprint, CollectStats, EvalError, JsStats, LoopEnd, LoopReport, Session, SessionConfig, StartupSnapshot};
pub use state::{ConsoleEntry, Limit, Limits, NavRequest, PostBody, ScriptError, StorageStore};
