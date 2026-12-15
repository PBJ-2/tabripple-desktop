//! 세션 상태: op가 `OpState`에서 꺼내 쓰는 단일 소유자.
//!
//! 한 스레드가 V8과 문서를 함께 소유한다. op는 `&mut OpState` 안에서 동기로 돌고 JS 콜백을 부르지 않으므로
//! "DOM을 빌린 채 JS를 부르는" 재진입은 구조상 생기지 않는다(설계 3.2).
use crate::fetchcore::FetchCtx;
use crate::net::CancelCell;
use crate::sched::Sched;
use crate::script::ScriptJob;
use deno_core::v8;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use tabripple_cookie_state::Jar;
use tabripple_read_model::dom::{Document, NodeKey};
use tabripple_read_model::parse::HtmlParser;
use tabripple_read_model::select::Selector;
use url::Url;

/// 읽기를 실패로 끝내야 하는 자원 한도.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// 문서 노드 수.
    Nodes,
    /// 대기 중인 타이머 수.
    Timers,
    /// 실행한 task 수.
    Tasks,
    /// V8 힙.
    Heap,
    /// 동기 실행 또는 전체 시간.
    Wall,
    /// MutationObserver 알림이 끝없이 이어짐.
    MutationLoop,
    /// 이벤트 디스패치 중첩 또는 리스너 수.
    Events,
    /// 문서가 쥔 글자·주석·속성 바이트(`Limits::max_native_bytes`). V8 힙 밖의 메모리라 힙 한도가 막아 주지 못한다.
    Memory,
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_nodes: usize,
    /// 문서의 글자·주석·속성(이름과 값) 바이트 합의 상한. 노드 수 한도는 노드 하나가 쥔 글자 크기를 막지 못한다
    /// (`'x'.repeat(1e8)`을 글자 노드 하나에 넣는 일). 넘으면 `Limit::Memory`로 끊는다. 분리된 노드는 회수(`collect`)될 때까지 센다.
    pub max_native_bytes: usize,
    pub max_timers: usize,
    pub max_tasks: u64,
    /// 노드 수·바이트로는 보이지 않는 선형 훑기(live range의 경계 보정처럼 변경마다 따르는 일)의 누적 작업량 상한. 한 걸음이 한 단위다.
    /// 넘으면 `Limit::Wall`로 끊는다. 시간 상한(`sync_wall`)은 느린 기계에서만 닿는 흔들리는 값이라 같은 입력에 같은 결과를 내는 장부를 따로 둔다.
    pub max_work: u64,
    /// 한 번의 microtask checkpoint 안에서 허용하는 MutationObserver 알림 횟수.
    pub max_observer_rounds: u32,
    pub max_console_bytes: usize,
    pub max_script_errors: usize,
    /// Web Storage 한 영역의 용량(UTF-16 코드 유닛 수, 키+값).
    pub max_storage_units: usize,
    /// `eval`·task 한 번의 동기 실행 상한. 넘으면 V8 실행을 끊는다(무한 루프·끝없는 Promise 연쇄).
    pub sync_wall: Option<Duration>,
    /// V8 힙 상한(바이트). 넘으면 `Limit::Heap`으로 끊는다.
    pub max_heap_bytes: Option<usize>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_nodes: 4_000_000,
            max_native_bytes: 256 * 1024 * 1024,
            max_timers: 10_000,
            max_tasks: 1_000_000,
            max_work: 200_000_000,
            max_observer_rounds: 100_000,
            max_console_bytes: 64 * 1024,
            max_script_errors: 50,
            max_storage_units: 5 * 1024 * 1024,
            sync_wall: Some(Duration::from_secs(10)),
            max_heap_bytes: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConsoleEntry {
    pub level: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct ScriptError {
    pub message: String,
    pub stack: String,
}

/// 문서를 떠나는 이동 요청. 실제 이동(새 문서 요청)은 4단계의 로더가 한다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavRequest {
    pub url: String,
    pub replace: bool,
    pub reload: bool,
    /// 세션 기록의 이 항목으로 이동한다(`history.go`가 다른 문서의 항목에 닿았다). 있으면 `url`은 그 항목의 주소이고 `replace`·`reload`는 꺼져 있다.
    pub traverse: Option<usize>,
    /// 폼 제출(method=post)이 싣는 본문. 있으면 새 문서를 POST로 요청한다(리다이렉트가 303 등으로 GET이 되는 규칙은 Fetch를 따른다).
    pub post: Option<PostBody>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostBody {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// 세션 기록의 한 항목. 문서 이동 사이에서 이어져야 하므로 JS 쪽이 아니라 읽기 하나의 수명을 가진 저장소(`HistoryStore`)에 둔다.
#[derive(Clone, Debug)]
pub struct HistEntry {
    pub url: String,
    /// `history.state`를 V8 직렬화한 바이트(없으면 null).
    pub state: Option<Vec<u8>>,
    /// 이 항목을 연 문서의 번호. 같은 번호의 항목끼리는 문서를 바꾸지 않고 오간다.
    pub doc: u64,
}

/// 문서를 시작하는 방식(HTML "navigate"의 history handling).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistKind {
    /// 읽기의 첫 문서.
    Initial,
    /// 새 항목을 만든다(앞으로 갈 항목은 버린다).
    Push,
    /// 현재 항목을 바꾼다(상태는 비운다).
    Replace,
    /// 같은 항목을 다시 읽는다(상태는 남는다).
    Reload,
    /// 기록의 다른 항목으로 간다(상태는 남는다).
    Traverse(usize),
}

/// 세션 기록(HTML "session history"): 읽기 하나의 수명 동안 문서 이동 사이에서 이어진다.
#[derive(Default)]
pub struct HistoryStore {
    pub entries: Vec<HistEntry>,
    pub index: usize,
    next_doc: u64,
}

impl HistoryStore {
    /// 새 문서(`url`은 리다이렉트를 따른 최종 주소)를 시작하며 기록을 `kind`에 맞게 바꾸고 그 문서의 번호를 돌려준다.
    pub fn begin(&mut self, kind: HistKind, url: &str) -> u64 {
        self.next_doc += 1;
        let doc = self.next_doc;
        let entry = |state: Option<Vec<u8>>| HistEntry { url: url.to_owned(), state, doc };
        let kind = match kind {
            // HTML "navigate": history handling이 auto이고 주소가 지금 문서의 주소와 같으면 replace다
            HistKind::Push if self.entries.get(self.index).is_some_and(|e| e.url == url) => HistKind::Replace,
            HistKind::Replace | HistKind::Reload | HistKind::Traverse(_) if self.entries.is_empty() => HistKind::Initial,
            k => k,
        };
        match kind {
            HistKind::Initial => {
                self.entries = vec![entry(None)];
                self.index = 0;
            }
            HistKind::Push => {
                self.entries.truncate(self.index + 1);
                self.entries.push(entry(None));
                self.index = self.entries.len() - 1;
            }
            HistKind::Replace => self.entries[self.index] = entry(None),
            HistKind::Reload => {
                let state = self.entries[self.index].state.take();
                let old = self.entries[self.index].doc;
                self.entries[self.index] = entry(state);
                self.adopt_siblings(old, doc, url);
            }
            HistKind::Traverse(i) => {
                let i = i.min(self.entries.len() - 1);
                let state = self.entries[i].state.take();
                let old = self.entries[i].doc;
                self.entries[i] = entry(state);
                self.index = i;
                self.adopt_siblings(old, doc, url);
            }
        }
        doc
    }

    /// 항목의 문서 `old`를 다시 불러 새 문서 `doc`(주소 `url`)이 됐다. 옛 문서를 나누던 다른 항목들도 새 문서를 가리키게 한다
    /// (HTML session history: 문서는 같은 문서가 연 항목들이 나누어 갖는다). 그래야 pushState로 만든 항목으로 뒤로 가도
    /// 문서를 다시 받지 않고 새 문서 안에서 오간다. 항목의 주소와 상태는 그대로 둔다.
    /// 같은 문서를 나누는 항목은 같은 origin이어야 한다(pushState의 주소는 문서의 origin을 벗어날 수 없다). 리다이렉트가 다른 origin의 문서를
    /// 가져왔으면 그 문서를 옛 origin의 항목들이 나눠 갖지 않는다: 그 항목들은 옛 번호를 그대로 두어, 되돌아갈 때 문서를 다시 받는다.
    fn adopt_siblings(&mut self, old: u64, doc: u64, url: &str) {
        for e in self.entries.iter_mut().filter(|e| e.doc == old && same_origin_urls(&e.url, url)) {
            e.doc = doc;
        }
    }
}

/// 두 주소가 같은 origin인가. origin이 불투명한 주소(data: 등)는 조각을 뺀 주소가 같을 때만 같은 문서의 주소로 본다.
pub(crate) fn same_origin_urls(a: &str, b: &str) -> bool {
    let (Ok(mut a), Ok(mut b)) = (Url::parse(a), Url::parse(b)) else { return false };
    let (oa, ob) = (a.origin(), b.origin());
    if oa.is_tuple() && ob.is_tuple() {
        return oa == ob;
    }
    a.set_fragment(None);
    b.set_fragment(None);
    a == b
}

/// 키와 값은 DOMString 그대로(UTF-16 코드 유닛)로 담는다: 짝 없는 서로게이트만 다른 두 키가 한 키로 겹치지 않는다.
/// 용량(`units`)은 키와 값의 코드 유닛 수의 합이다.
#[derive(Default)]
pub struct Area {
    pub items: Vec<(Vec<u16>, Vec<u16>)>,
    pub units: usize,
}

/// origin·종류별 Web Storage. 읽기 하나의 수명 동안 같은 문서 이동 사이에서 공유할 수 있도록 세션 밖에서 만들어 넘길 수 있다.
#[derive(Default)]
pub struct StorageStore {
    pub areas: HashMap<(String, bool), Area>,
}

pub struct State {
    pub doc: Document,
    pub url: Url,
    pub selectors: HashMap<String, Rc<Selector>>,
    pub sched: Sched,
    pub storage: Rc<RefCell<StorageStore>>,
    pub console: Vec<ConsoleEntry>,
    pub console_bytes: usize,
    pub errors: Vec<ScriptError>,
    pub navigation: Option<NavRequest>,
    /// 마지막 `regroup`/`live` 결과: JS가 아직 쥐고 있는 wrapper의 키(안전 지점에서 arena 회수의 루트가 된다).
    pub live: Vec<f64>,
    pub limits: Limits,
    pub tripped: Option<Limit>,
    pub isolate: Option<v8::IsolateHandle>,
    pub observer_rounds: u32,
    pub tasks_run: u64,
    /// 지금까지 쓴 작업량(`Limits::max_work`).
    pub work_used: u64,
    /// 네트워크 환경(문서 로더가 만든 세션에만 있다. 없으면 fetch·XHR은 실패한다).
    pub fetch: Option<Rc<FetchCtx>>,
    /// 페이지 쿠키 항아리(`document.cookie`).
    pub jar: Option<Rc<Jar>>,
    /// 파싱 중인 문서의 파서(`document.write`가 쓴다). 파서가 쥔 문서는 스크립트 실행 중에는 자리 표시 문서이므로 바꿔치기해서 쓴다.
    pub parser: Option<Rc<RefCell<HtmlParser>>>,
    /// 지금 실행 중인 스크립트에게 파서 삽입 지점이 있는가(`document.write`가 가능한가).
    pub write_ok: bool,
    /// 동적으로 삽입된 스크립트를 찾아 준비한다(문서 로더가 켠다).
    pub script_hook: bool,
    /// 문서에 연결된 시작 전 스크립트 요소(JS가 `prepare`를 부른다).
    pub script_queue: Vec<NodeKey>,
    /// 준비를 마친 외부·모듈 스크립트(로더가 가져와 실행한다).
    pub script_jobs: Vec<ScriptJob>,
    pub cancels: HashMap<u32, Rc<CancelCell>>,
    pub next_cancel: u32,
    /// 나가 있는, 문서와 같은 origin으로 가는 페이지 fetch·XHR의 시작 시각(세션 시계, 취소 id로 가른다). settle이 갓 시작한 요청의 응답을
    /// 기다릴지 판단한다. 다른 origin으로 가는 요청(분석·광고 신호 등)은 적지 않는다.
    pub page_flights: HashMap<u32, u64>,
    /// 세션 기록(읽기 하나의 수명 동안 문서 이동 사이에서 이어진다)과 이 문서의 번호.
    pub history: Rc<RefCell<HistoryStore>>,
    pub doc_id: u64,
    /// 이 문서의 import map(`<script type="importmap">`가 채우고 모듈 지정자 해석이 읽는다).
    pub import_map: Rc<RefCell<crate::modules::ImportMap>>,
}

impl State {
    pub fn new(doc: Document, url: Url, limits: Limits, sched: Sched, storage: Rc<RefCell<StorageStore>>) -> State {
        State {
            fetch: None,
            jar: None,
            parser: None,
            write_ok: false,
            script_hook: false,
            script_queue: Vec::new(),
            script_jobs: Vec::new(),
            cancels: HashMap::new(),
            next_cancel: 1,
            page_flights: HashMap::new(),
            history: Rc::new(RefCell::new(HistoryStore::default())),
            doc_id: 0,
            import_map: Rc::new(RefCell::new(crate::modules::ImportMap::default())),
            doc,
            url,
            selectors: HashMap::new(),
            sched,
            storage,
            console: Vec::new(),
            console_bytes: 0,
            errors: Vec::new(),
            navigation: None,
            live: Vec::new(),
            limits,
            tripped: None,
            isolate: None,
            observer_rounds: 0,
            tasks_run: 0,
            work_used: 0,
        }
    }

    /// JS가 넘긴 숫자 핸들을 이 문서의 살아 있는 노드 키로. 위조·낡은 값은 None.
    pub fn key(&self, h: f64) -> Option<NodeKey> {
        self.doc.key_from_packed(h)
    }

    /// V8 밖에서 쥔 메모리 장부: 문서의 글자·주석·속성 바이트에 import map이 쥔 정규화된 항목을 더한 값(`Limits::max_native_bytes`가 세는 값).
    /// import map의 몫은 문서(`Document::set_external_bytes`)가 쥐므로 스트리밍 파서와 조각 파싱의 예산도 같은 값을 본다.
    pub fn native_in_use(&self) -> usize {
        self.doc.native_bytes()
    }

    /// 엔진이 남기는 진단을 콘솔에 적는다. 페이지의 console와 같은 크기 한도(`max_console_bytes`)와 항목당 상한을 따른다.
    pub fn console_note(&mut self, level: &str, text: &str) {
        if self.console_bytes >= self.limits.max_console_bytes {
            return;
        }
        let room = self.limits.max_console_bytes - self.console_bytes;
        let t: String = text.chars().take(room.min(2000)).collect();
        self.console_bytes += t.len();
        self.console.push(ConsoleEntry { level: level.to_owned(), text: t });
    }

    /// 작업량 `units`를 장부에 올린다. 상한(`Limits::max_work`)을 넘으면 세션을 끊고 false.
    pub fn charge_work(&mut self, units: u64) -> bool {
        self.work_used = self.work_used.saturating_add(units);
        if self.work_used > self.limits.max_work {
            self.trip(Limit::Wall);
            return false;
        }
        true
    }

    /// 한도를 넘었음을 기록하고 지금 도는 JS 실행을 끊는다. 첫 사유만 남긴다.
    pub fn trip(&mut self, limit: Limit) {
        if self.tripped.is_none() {
            self.tripped = Some(limit);
        }
        if let Some(h) = &self.isolate {
            h.terminate_execution();
        }
    }

    pub fn selector(&mut self, text: &str) -> Result<Rc<Selector>, String> {
        if let Some(s) = self.selectors.get(text) {
            return Ok(s.clone());
        }
        let s = Rc::new(Selector::parse(text).map_err(|e| e.to_string())?);
        if self.selectors.len() >= 256 {
            self.selectors.clear();
        }
        self.selectors.insert(text.to_owned(), s.clone());
        Ok(s)
    }
}
