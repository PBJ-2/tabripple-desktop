//! 읽기 전용 추출기. 문서 모델만 읽고 바꾸지 않는다(스크립트·네트워크·렌더러 없음).
//!
//! 출력 계약은 설계 문서 2.3이다: 본문(`text`), 링크(`links`), 의미 구조 스냅샷(`snapshot`), 셸 힌트(`hints`).
//! 구현은 기존 helper의 추출 코드가 아니라 WHATWG HTML·ARIA in HTML·Accessible Name 1.2와 기존 시험이 확인하는 외부 출력에서 새로 썼다.
mod links;
mod name;
mod role;
mod snapshot;
mod text;
mod walk;

pub use links::{base_url, extract_links, Link, LinkLimits, LinkResult};
pub use snapshot::{extract_snapshot, extract_snapshot_live, Snapshot, SnapshotOptions};
pub use text::{extract_text, TextResult};

use crate::dom::{Document, NodeKey};
use html5ever::{local_name, ns};
use std::collections::{HashMap, HashSet};

/// 스크립트가 정한 폼 컨트롤의 지금 상태. HTML 4.10에서 `value`·`checked`·`selected` 속성은 기본값일 뿐이고, 페이지가 IDL 속성으로
/// 바꾼 값(dirty value·dirty checkedness·selectedness)은 속성에 남지 않는다. 문서 모델은 속성만 가지므로 이 표를 함께 주어야 스냅샷이
/// 페이지가 보는 상태를 낸다. 표에 없는 컨트롤은 속성(기본값)을 따른다.
#[derive(Clone, Debug, Default)]
pub struct LiveForms {
    /// input·textarea의 지금 값(스크립트가 값을 정한 것만).
    pub values: HashMap<NodeKey, String>,
    /// input의 지금 checkedness(스크립트가 정한 것만).
    pub checked: HashMap<NodeKey, bool>,
    /// 선택 상태를 계산해 둔 select. 이 select 안의 option은 속성 대신 `selected`를 따른다(없는 option은 선택되지 않은 것이다).
    pub selects: HashSet<NodeKey>,
    /// 위 select 안 option의 지금 selectedness.
    pub selected: HashMap<NodeKey, bool>,
}

impl LiveForms {
    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && self.checked.is_empty() && self.selects.is_empty()
    }

    /// option이 선택됐는가: 계산해 둔 select 안이면 그 값, 아니면 None(속성을 따른다).
    pub(crate) fn option_selected(&self, doc: &Document, option: NodeKey) -> Option<bool> {
        if let Some(&v) = self.selected.get(&option) {
            return Some(v);
        }
        if self.selects.is_empty() {
            return None;
        }
        // 계산한 뒤에 들어온 option처럼 표에 없는 것: 그 select가 계산된 것이면 선택되지 않은 것이다
        let mut p = doc.parent(option);
        while let Some(k) = p {
            if doc.is_html(k, &local_name!("select")) {
                return self.selects.contains(&k).then_some(false);
            }
            p = doc.parent(k);
        }
        None
    }
}

/// 문서 제목: 문서 순서로 처음 나오는 HTML `title` 요소의 글자(앞뒤를 자르고 공백을 접는다). 없으면 빈 문자열.
/// 근거: WHATWG HTML 3.1.4 document.title.
pub fn document_title(doc: &Document) -> String {
    for k in doc.descendants(doc.root()) {
        if doc.is_html(k, &local_name!("title")) {
            return name::collapse(&doc.text_content(k));
        }
    }
    String::new()
}

/// 스크립트 껍데기 여부를 가늠하는 단서(설계 2.3 "shell hints").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellHints {
    /// 문서에 있는 `script` 요소 수.
    pub scripts: usize,
    /// 처음으로 글자가 있는 `noscript` 요소의 안내문(공백 접음, 최대 `NOSCRIPT_HINT_CHARS`글자).
    pub noscript: String,
}

pub const NOSCRIPT_HINT_CHARS: usize = 300;

pub fn shell_hints(doc: &Document) -> ShellHints {
    let mut h = ShellHints::default();
    for k in doc.descendants(doc.root()) {
        let Some(e) = doc.element(k) else { continue };
        if e.ns != ns!(html) {
            continue;
        }
        if e.local == local_name!("script") {
            h.scripts += 1;
        } else if e.local == local_name!("noscript") && h.noscript.is_empty() {
            let t = name::collapse(&doc.text_content(k));
            if !t.is_empty() {
                h.noscript = t.chars().take(NOSCRIPT_HINT_CHARS).collect();
            }
        }
    }
    h
}
