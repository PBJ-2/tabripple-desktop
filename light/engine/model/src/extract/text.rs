//! 본문 추출.
//!
//! 근거: WHATWG HTML 3.2.7·15.3의 요소 분류(블록·인라인·표 셀), CSS Text 3의 공백 접기(`white-space: normal`/`pre`),
//! HTML의 `innerText` 알고리즘이 정한 줄바꿈 감각. 계약은 설계 문서 2.3: 문서 순서, 단어 경계 유지,
//! 보이지 않는 내용 제외, `total_chars`는 전체 결과의 Unicode scalar 수.
//!
//! 규칙(공백 경계):
//! - 인라인 요소 사이에는 공백을 넣지 않는다(`a<b>b</b>` → `ab`). 소스의 공백 문자 연속은 공백 하나로 접는다.
//!   NBSP(U+00A0)도 읽기 목적에서는 일반 공백처럼 접는다(정렬용 `&nbsp;` 나열이 단어를 붙이지도, 줄바꿈을 막지도 않게).
//! - 블록 경계는 줄바꿈(문단·제목·표·목록·인용 등은 빈 줄), 표 셀과 버튼·입력 같은 인라인 컨트롤 둘레는 공백, `<br>`은 줄바꿈.
//! - `pre`·`textarea`와 `white-space: pre*`는 공백과 줄바꿈을 그대로 둔다.
//! - 앞뒤 공백·줄바꿈은 결과에 넣지 않고, 구분 문자는 다음 글자가 나올 때만 낸다.
//! - 보관은 앞쪽 `limit`글자까지만 하고 세기는 끝까지 한다. 중간 문자열을 통째로 복제하지 않는다.
use super::walk::{Ev, Walker};
use crate::dom::Document;
use html5ever::ns;

/// 읽기 목적의 공백: HTML 공백 문자와 NBSP.
pub(crate) fn is_collapsible_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{0c}' | '\r' | '\u{a0}')
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Sep {
    None,
    Space,
    Line,
    Para,
}

/// 글자를 받아 공백 접기·구분 문자·길이 세기를 맡는 출력기.
pub(crate) struct Emitter {
    out: String,
    limit: usize,
    kept: usize,
    total: usize,
    pending: Sep,
    started: bool,
    br_run: bool,
    trailing_nl: u8,
    /// 줄바꿈 대신 공백만 쓴다(이름·라벨용).
    flat: bool,
    /// `limit`을 넘은 뒤에도 글자 수를 센다(본문). false면 `limit`에서 멈춰도 된다.
    count_total: bool,
    /// 켜 두면 다음에 내는 보이는 글자(구분 문자 아님)의 위치를 `mark`에 적는다.
    want_mark: bool,
    mark: Option<usize>,
}

impl Emitter {
    pub(crate) fn new(limit: usize, flat: bool, count_total: bool) -> Emitter {
        Emitter { out: String::new(), limit, kept: 0, total: 0, pending: Sep::None, started: false, br_run: false, trailing_nl: 0, flat, count_total, want_mark: false, mark: None }
    }

    /// 다음 보이는 글자의 위치를 적어 두라고 한다(`on`이 false면 그만둔다). 한 번 적으면 더 적지 않는다.
    pub(crate) fn mark_next(&mut self, on: bool) {
        self.want_mark = on && self.mark.is_none();
    }

    fn take_mark(&mut self) {
        if self.want_mark {
            self.mark = Some(self.total);
            self.want_mark = false;
        }
    }

    /// 더 받을 필요가 없다.
    pub(crate) fn full(&self) -> bool {
        !self.count_total && self.kept >= self.limit
    }

    pub(crate) fn sep(&mut self, s: Sep) {
        if !self.started {
            return;
        }
        let s = if self.flat && s > Sep::Space { Sep::Space } else { s };
        if s > self.pending {
            self.pending = s;
        }
    }

    fn push(&mut self, c: char) {
        self.total += 1;
        if c == '\n' {
            self.trailing_nl = (self.trailing_nl + 1).min(2);
        } else {
            self.trailing_nl = 0;
        }
        if self.kept < self.limit {
            self.out.push(c);
            self.kept += 1;
        }
    }

    fn flush_sep(&mut self) {
        let want_nl = match self.pending {
            Sep::None => 0,
            Sep::Space => 0,
            Sep::Line => 1,
            Sep::Para => 2,
        };
        if self.pending == Sep::Space {
            if self.trailing_nl == 0 {
                self.push(' ');
            }
        } else {
            for _ in self.trailing_nl..want_nl {
                self.push('\n');
            }
        }
        self.pending = Sep::None;
    }

    /// 공백을 접는 글자.
    pub(crate) fn text(&mut self, s: &str) {
        for c in s.chars() {
            if is_collapsible_ws(c) {
                self.sep(Sep::Space);
            } else {
                if self.pending != Sep::None {
                    self.flush_sep();
                }
                self.take_mark();
                self.push(c);
                self.started = true;
                self.br_run = false;
            }
            if self.full() {
                return;
            }
        }
    }

    /// 공백을 그대로 두는 글자(`pre`).
    pub(crate) fn preformatted(&mut self, s: &str) {
        for c in s.chars() {
            if c == '\r' {
                continue;
            }
            if !self.started && c.is_whitespace() {
                continue;
            }
            if self.pending != Sep::None {
                self.flush_sep();
            }
            if !c.is_whitespace() {
                self.take_mark();
            }
            self.push(c);
            self.started = true;
            self.br_run = false;
            if self.full() {
                return;
            }
        }
    }

    /// `<br>`: 줄바꿈 하나, 연달아 나오면 빈 줄.
    pub(crate) fn line_break(&mut self) {
        let s = if self.br_run { Sep::Para } else { Sep::Line };
        self.sep(s);
        self.br_run = true;
    }

    pub(crate) fn finish(self) -> (String, usize) {
        (self.out, self.total)
    }

    pub(crate) fn total(&self) -> usize {
        self.total
    }
}

/// 요소 둘레에 넣을 구분 문자.
pub(crate) fn boundary(doc: &Document, key: crate::dom::NodeKey) -> Sep {
    let Some(e) = doc.element(key) else { return Sep::None };
    if e.ns != ns!(html) {
        return Sep::None;
    }
    match &*e.local {
        "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "pre" | "ul" | "ol" | "dl" | "table" | "figure" | "hr" | "address" | "fieldset" | "menu" | "listing" | "xmp" | "plaintext" => Sep::Para,
        "div" | "section" | "article" | "aside" | "nav" | "header" | "footer" | "main" | "form" | "li" | "dt" | "dd" | "tr" | "caption" | "thead" | "tbody" | "tfoot" | "details" | "summary" | "dialog" | "figcaption" | "legend"
        | "option" | "optgroup" | "center" | "hgroup" | "search" | "body" | "html" => Sep::Line,
        "td" | "th" | "button" | "select" | "input" | "textarea" | "img" | "video" | "audio" | "canvas" | "object" | "embed" | "meter" | "progress" => Sep::Space,
        _ => Sep::None,
    }
}

/// 문서의 본문 글자. `max_chars`는 보관할 앞쪽 글자 수.
pub struct TextResult {
    pub text: String,
    /// 보관한 접두부가 아니라 전체 추출 결과의 Unicode scalar 수.
    pub total_chars: usize,
    /// 본문 영역(첫 `<main>` 또는 `role=main` 요소)의 첫 보이는 글자가 결과의 몇 번째 글자인가(0부터, `total_chars`와 같은 셈).
    /// 순서는 바꾸지 않는다: 앞의 사이트 메뉴를 건너뛰어 읽고 싶은 쪽이 이 자리부터 읽는다. 그런 요소가 없거나 보이는 글이 없으면 None.
    pub main_offset: Option<usize>,
}

/// 본문 영역 요소인가: `<main>` 또는 첫 role 토큰이 `main`.
fn is_main_region(doc: &Document, key: crate::dom::NodeKey) -> bool {
    doc.is_html(key, &html5ever::local_name!("main")) || doc.attr(key, "role").and_then(|r| r.split_ascii_whitespace().next()).is_some_and(|r| r.eq_ignore_ascii_case("main"))
}

pub fn extract_text(doc: &Document, max_chars: usize) -> TextResult {
    let mut em = Emitter::new(max_chars, false, true);
    // 위치를 찾는 중인 본문 영역 요소(나올 때까지 보이는 글자가 없으면 찾기를 그만두고 다음 본문 영역을 본다)
    let mut main: Option<crate::dom::NodeKey> = None;
    for ev in Walker::children_of(doc, doc.root(), false) {
        match ev {
            Ev::Enter { key, .. } => {
                if main.is_none() && em.mark.is_none() && is_main_region(doc, key) {
                    main = Some(key);
                    em.mark_next(true);
                }
                let b = boundary(doc, key);
                em.sep(b);
                if doc.is_html(key, &html5ever::local_name!("br")) {
                    em.line_break();
                }
            }
            Ev::Exit { key } => {
                if main == Some(key) {
                    em.mark_next(false);
                    main = None;
                }
                em.sep(boundary(doc, key))
            }
            Ev::Text { key, vis_hidden, pre } => {
                if vis_hidden {
                    continue;
                }
                let t = doc.text(key).unwrap_or("");
                if pre {
                    em.preformatted(t);
                } else {
                    em.text(t);
                }
            }
        }
    }
    let main_offset = em.mark;
    let (text, total_chars) = em.finish();
    TextResult { text, total_chars, main_offset }
}
