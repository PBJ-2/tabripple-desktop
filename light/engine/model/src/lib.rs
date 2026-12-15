//! TabRipple Light 문서 모델(설계 문서 `DESIGN-own-engine.md` 3.1·3.2, 2단계).
//!
//! - `dom`: 세대 키 arena 문서. 안정된 노드 정체성, 연결 여부, 분리 subtree 회수(`sweep`)의 바탕.
//! - `parse`: html5ever `TreeSink` 연결부와 스크립트에서 멈췄다 이어 가는 구동기(`document.write` 삽입 지점 포함).
//! - `select`: `selectors` 크레이트에 붙이는 선택자 어댑터(`query_selector*`·`matches`).
//! - `extract`: 문서에서 본문·링크·의미 구조 스냅샷·셸 힌트를 뽑는 읽기 전용 추출기.
//! - `decode`: 응답 바이트의 문자 인코딩 선택.
//!
//! V8·Tokio·네트워크를 모른다. 기본 `read` 경로에는 아직 연결하지 않는다.
pub mod decode;
pub mod dom;
pub mod extract;
pub mod parse;
pub mod select;

pub use dom::{Document, DomError, NodeKey, NodeKind};
pub use parse::{parse_html, HtmlParser, ParseStep};
