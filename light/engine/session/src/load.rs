//! 문서 로더: 파서와 스크립트 실행을 한 이벤트 루프에서 엮는다.
//!
//! 근거(확인일 2026-11-17): WHATWG HTML 13.2.6.4.? "script end tag" 처리(파서가 `</script>`에서 멈추고 스크립트를 실행한 뒤 재개), 4.12.1.2
//! "prepare the script element"의 실행 방식(파서 차단·defer 목록·async 집합·순서 있는 asap 목록), 4.12.1.3 "execute the script element",
//! 7.? 문서 준비 상태("loading" → "interactive" → "complete"), DOMContentLoaded와 load의 발생 조건(지연 스크립트가 끝난 뒤, 불러오는 자원이 없을 때),
//! 8.1.7.3 이벤트 루프(task 하나, 그다음 microtask checkpoint).
//!
//! 전체 문서를 먼저 파싱한 뒤 스크립트를 일괄 실행하지 않는다: `HtmlParser::run`은 `</script>`에서 멈추고, 이 로더가 그 스크립트를 실행(또는 가져오는 동안
//! 파서를 세워 둠)한 뒤 파서를 다시 민다. 파서가 멈춰 있는 동안 async 스크립트·타이머·fetch는 계속 돈다.
//!
//! 한 문서에 한 `Loader`가 있고(문서 이동마다 새로 만든다: 이전 문서의 task·모듈·wrapper 세대는 `Loader`째 버려진다), 한 스레드가 V8과 문서를 소유한다.
use crate::fetchcore::FetchCtx;
use crate::modules::{fetch_module, fetch_script_text, fetch_script_text_as, resolve_with_map, CachedModule, ImportMap, ModKey, ModuleCache, TlLoader, MAX_MODULES_PER_GRAPH};
use crate::read::{ReadConfig, ReadError};
use crate::script::{meta_refresh, prepare_script, Exec, Prepared, ScriptJob};
use crate::session::{LoadParts, LoopEnd, Session};
use crate::state::{HistoryStore, Limit, NavRequest, StorageStore};
use crate::style::{fetch_sheet, sheet_link, SheetBody, MAX_STYLESHEETS, STYLE_BLOCK_US, STYLE_LOAD_LIMIT};
use deno_core::error::CoreError;
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;
use tabripple_cookie_state::Jar;
use tabripple_read_model::dom::{Document, NodeKey};
use tabripple_read_model::extract::base_url;
use tabripple_read_model::parse::{HtmlParser, ParseOptions, ParseStep, StopReason};
use url::Url;

/// `Loader::drive`가 언제까지 도는가(세션 시계의 마이크로초).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Until {
    /// load 이벤트가 나갈 때까지(그 전에 기한이 되면 `LoadTimedOut`).
    Load(u64),
    /// 기한까지 task를 돌리다 더 할 일이 없으면 일찍 끝낸다.
    Settle(u64),
}

#[derive(Debug)]
pub(crate) enum DriveEnd {
    Loaded,
    LoadTimedOut,
    Settled(LoopEnd),
    Navigate(NavRequest),
}

enum Tag {
    /// 슬롯 id의 스크립트 본문.
    Script(usize),
    /// 모듈 의존성(요청 주소와 종류).
    Dep(ModKey),
    /// 파서가 아직 이르지 않은 고전 외부 스크립트를 앞서 가져온 것(`preload.rs`). 아직 슬롯이 없다.
    Preload(PreloadKey),
    /// `<link rel=stylesheet>`의 같은 origin 시트(`style.rs`).
    Sheet(SheetDone),
}

/// 가져오기가 끝나 목록에 올릴 링크 시트(요소, 주소, 파서가 넣어 스크립트를 막는 시트인가, 결과).
struct SheetDone {
    key: NodeKey,
    href: String,
    blocking: bool,
    body: Option<SheetBody>,
}

/// 앞서 가져온 스크립트를 가르는 값: 주소와 `crossorigin` 속성의 뜻. 슬롯이 같은 값을 가질 때만 그 결과를 쓴다(가져오기 방식이 같아야 같은 응답이다).
type PreloadKey = (String, Option<bool>);

/// 한 문서에서 앞서 가져올 외부 스크립트의 수. 요청 동시 한도(`NetLimits::max_pending`)를 넘는 것은 그 뒤에서 차례를 기다린다.
const MAX_PRELOADS: usize = 12;
/// 통로에 자리가 없어 내보내지 못한 앞서 가져오기를 다시 보는 간격(마이크로초).
const PRELOAD_RETRY_US: u64 = 10_000;

enum Got {
    /// 고전 스크립트의 글자.
    Script(String),
    /// 모듈(글자와 최종 주소 포함).
    Module(CachedModule),
    /// 링크 시트(결과는 `Tag::Sheet` 쪽에 담는다).
    Sheet,
}

type Fetched = (Tag, Result<Got, String>);

enum St {
    Fetching,
    /// 모듈: 정적 import 그래프를 가져오는 중.
    Graph,
    /// 실행할 수 있다(고전은 소스, 모듈은 캐시에 있으므로 빈 문자열).
    Ready(String),
    Failed(String),
    Done,
}

struct Slot {
    job: ScriptJob,
    /// 오류 메시지·모듈 지정자에 쓰는 주소(외부는 `src`, 인라인 모듈은 문서 주소에 조각을 붙인 지정자).
    spec: String,
    state: St,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Parse {
    Running,
    /// 파서 차단 스크립트(슬롯)가 준비될 때까지 멈춤.
    Blocked(usize),
    /// 파서가 만난 스크립트(요소)를, 파서가 넣은 같은 origin 시트가 목록에 오를 때까지(최대 `STYLE_BLOCK_US`) 미뤄 둠
    /// (HTML "a style sheet that is blocking scripts").
    StyleWait(NodeKey),
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ready {
    Parsing,
    /// 파싱이 끝나 "interactive"가 됐고 defer 스크립트를 순서대로 실행하는 중.
    Deferred,
    /// DOMContentLoaded가 나갔고 불러오는 스크립트가 끝나기를 기다린다.
    WaitLoad,
    Complete,
}

pub(crate) struct Loader {
    sess: Session,
    import_map: Rc<RefCell<ImportMap>>,
    parser: Option<Rc<RefCell<HtmlParser>>>,
    ctx: Rc<FetchCtx>,
    cache: ModuleCache,
    module_deps: HashMap<ModKey, Vec<ModKey>>,
    module_errors: HashMap<ModKey, String>,
    module_inflight: HashSet<ModKey>,
    slots: Vec<Slot>,
    defer: VecDeque<usize>,
    inorder: VecDeque<usize>,
    inflight: FuturesUnordered<Pin<Box<dyn Future<Output = Fetched>>>>,
    /// 앞서 가져오는 중인 스크립트, 이미 온 결과(아직 슬롯이 쓰지 않았다), 그 결과를 기다리는 슬롯.
    preloading: HashSet<PreloadKey>,
    preloaded: HashMap<PreloadKey, Result<String, String>>,
    awaiting_preload: HashMap<PreloadKey, usize>,
    /// 아직 내보내지 않은 앞서 가져오기: 통로에 진짜 일의 자리가 남을 때만 하나씩 내보낸다(`pump_preloads`).
    preload_queue: VecDeque<crate::preload::Preload>,
    evals: Vec<Pin<Box<dyn Future<Output = Result<(), CoreError>>>>>,
    parse: Parse,
    ready: Ready,
    deno_idle: bool,
    refresh: Option<(u64, Url)>,
    inline_modules: u32,
    /// 이 문서의 JS 실행이 끝까지 허용되는 시각(세션 시계). 단계 기한(load·settle)과 별개다.
    hard_us: u64,
    /// 조용한 창 판정용: 마지막으로 문서·통신에 변화가 보인 시각과 그때의 문서 변경 번호·요청 수.
    last_activity_us: u64,
    seen_epoch: u64,
    seen_requests: u32,
    /// `wait`가 "진행이 있었다"를 알아보는 데 쓴다: 마지막으로 본 문서 변경 번호와 나가 있는 페이지 요청 수(`note_activity`가 갱신한다).
    waited_epoch: u64,
    waited_flights: usize,
    /// 늦게 오는 요청 규칙용: 문서가 바뀌었거나 새 요청이 나간 마지막 시각(진행 중인 요청은 변화로 치지 않는다).
    last_change_us: u64,
    /// 본문 글자 수 점검 결과의 캐시: (그때의 문서 변경 번호, 글자 수).
    text_check: Option<(u64, usize)>,
    /// 링크 시트: 이미 본 link 요소, 가져오기 시작한 같은 origin 시트 수, 아직 목록에 오르지 않은 스크립트를 막는 시트 수,
    /// 가져오는 중인 시트 수, 목록에 올릴 차례를 기다리는 결과, 스크립트가 시트를 기다리기 시작한 시각, 기다림이 한 번 시간을 넘겼는가.
    sheet_seen: HashSet<NodeKey>,
    sheets_started: usize,
    sheets_blocking: usize,
    sheets_inflight: usize,
    sheets_done: VecDeque<SheetDone>,
    style_wait_since: Option<u64>,
    style_block_spent: bool,
    /// load 기한에 닿았을 때 load를 미루던 것이 가져오는 중인 시트뿐이어서 시트를 더 기다리지 않기로 했다(`drive`).
    sheets_released: bool,
}

/// settle 중 문서와 통신에 아무 변화가 없는 시간이 이만큼 이어지면, 더 먼 타이머를 기다리지 않고 끝낸다(분석 도구가 거는 먼 타이머나
/// 주기 타이머가 읽기 시간을 기한까지 늘리지 않게 한다). 이보다 가까운 타이머는 기다린다(디바운스한 렌더링 등).
const QUIET_US: u64 = 150_000;
/// 변화 없는 시간이 이만큼 이어지면 가까운 타이머가 남아 있어도 끝낸다. 문서를 바꾸지 않고 100ms마다 도는 주기 타이머
/// (상태 확인·분석 도구)가 읽기를 기한까지 늘리지 않게 한다.
const QUIET_LONG_US: u64 = 400_000;
/// 늦게 오는 요청 규칙(DESIGN 3.3 정정 2): load 뒤에 문서가 바뀌지 않고 새 요청도 나가지 않은 시간이 이만큼 이어지고 본문이 이미
/// `STRAGGLER_MIN_CHARS`자 이상이면, 아직 오지 않은 요청이 있어도 settle을 끝낸다. 요청 하나가 응답을 느리게 주는 것만으로 읽기가 기한까지
/// 늘어나지 않게 한다. 본문이 거의 없는 껍데기 문서는 요청이 가져올 내용을 기다려야 하므로 이 규칙을 쓰지 않는다.
const STRAGGLER_QUIET_US: u64 = 350_000;
const STRAGGLER_MIN_CHARS: usize = 200;
/// 페이지가 낸, 문서와 같은 origin으로 가는 fetch·XHR을 이 시간까지는 기다린다(DESIGN 3.3 정정 3·4): 나간 지 이보다 덜 된 요청이 있으면 조용한 창이 차도
/// settle을 끝내지 않는다. 요청 하나가 느려도 settle은 그 요청의 시작에서 이만큼만 늘어나고, 그 뒤에는 조용한 창 규칙이 다시 적용된다.
const PAGE_REQUEST_HOLD_US: u64 = 1_500_000;
/// 조용한 창이 찼어도, 한 번만 도는 타이머가 (그 창 + 이 값) 안에 도래하면 settle을 끝내지 않는다. 타이머가 요청을 내거나 내용을 만들 수 있다.
const TIMER_GUARD_US: u64 = 300_000;
/// 요청이 남아 있어서 "늦게 오는 요청" 규칙으로 끝낼 때는 창이 찬 시각에서 이만큼(조용한 창 350ms + 100ms) 안의 타이머, 곧 마지막 문서 변경 뒤 약 0.8초 안에
/// 도래하는 타이머만 기다린다. 이보다 먼 타이머는 캐시 만료·재시도·지연 로딩처럼 본문과 상관없는 일이 대부분이었다
/// (github의 875ms 만료 타이머가 읽기를 기한까지 늘렸다). 요청이 없는 문서의 조용한 창은 위의 값(300ms)을 그대로 쓴다.
const STRAGGLER_TIMER_GUARD_US: u64 = 100_000;

fn stop_error(r: StopReason) -> ReadError {
    match r {
        StopReason::TooManyNodes => ReadError::Halted(Limit::Nodes),
        StopReason::TooMuchData => ReadError::Halted(Limit::Memory),
        other => ReadError::Parse(format!("document parsing stopped: {other:?}")),
    }
}

impl Loader {
    /// 가져온 문서(`html`)를 파서에 넣고 세션을 만든다. 스크립트는 아직 실행하지 않는다(`drive`가 파서를 밀면서 실행한다).
    pub(crate) fn new(
        url: &Url,
        html: String,
        ctx: Rc<FetchCtx>,
        jar: Rc<Jar>,
        storage: Rc<RefCell<StorageStore>>,
        history: (Rc<RefCell<HistoryStore>>, u64),
        cfg: &ReadConfig,
        hard_left: Duration,
    ) -> Result<Loader, ReadError> {
        let lim = &cfg.session.limits;
        let opts = ParseOptions { max_nodes: lim.max_nodes, max_native_bytes: lim.max_native_bytes, ..ParseOptions::default() };
        let mut parser = HtmlParser::new(&opts);
        let preloads = crate::preload::scan(&html, url, MAX_PRELOADS);
        parser.push_string(html);
        // 세션이 문서를 갖고, 파서는 자리 표시 문서를 쥔다(파서를 부르는 동안만 맞바꾼다)
        let doc = std::mem::replace(&mut *parser.document_mut(), Document::new());
        let parser = Rc::new(RefCell::new(parser));
        let cache = Rc::new(RefCell::new(HashMap::new()));
        let import_map = Rc::new(RefCell::new(ImportMap::default()));
        let loader = Rc::new(TlLoader::new(ctx.clone(), cache.clone(), import_map.clone()));
        let parts = LoadParts { fetch: ctx.clone(), jar, parser: parser.clone(), loader, history: history.0, doc_id: history.1 };
        let sess = Session::build(url.as_str(), doc, cfg.session.clone(), storage, Some(parts)).map_err(|e| match e {
            crate::session::EvalError::Halted(l) => ReadError::Halted(l),
            other => ReadError::Setup(format!("{other:?}")),
        })?;
        // 세션의 `State`가 같은 import map을 쓴다(script 준비가 채우고 로더가 읽는다)
        sess.with_state(|s| s.import_map = import_map.clone());
        let now = sess.clock_now_us();
        let hard_us = if sess.clock_is_virtual() { u64::MAX / 2 } else { now.saturating_add(hard_left.as_micros() as u64) };
        let mut loader = Loader {
            import_map,
            sess,
            parser: Some(parser),
            ctx,
            cache,
            module_deps: HashMap::new(),
            module_errors: HashMap::new(),
            module_inflight: HashSet::new(),
            slots: Vec::new(),
            defer: VecDeque::new(),
            inorder: VecDeque::new(),
            inflight: FuturesUnordered::new(),
            preloading: HashSet::new(),
            preloaded: HashMap::new(),
            awaiting_preload: HashMap::new(),
            preload_queue: VecDeque::new(),
            evals: Vec::new(),
            parse: Parse::Running,
            ready: Ready::Parsing,
            deno_idle: false,
            refresh: None,
            inline_modules: 0,
            hard_us,
            last_activity_us: now,
            seen_epoch: 0,
            seen_requests: 0,
            waited_epoch: 0,
            waited_flights: 0,
            last_change_us: now,
            text_check: None,
            sheet_seen: HashSet::new(),
            sheets_started: 0,
            sheets_blocking: 0,
            sheets_inflight: 0,
            sheets_done: VecDeque::new(),
            style_wait_since: None,
            style_block_spent: false,
            sheets_released: false,
        };
        loader.start_preloads(preloads);
        Ok(loader)
    }

    /// 파서가 아직 이르지 않은 외부 스크립트를 앞서 요청한다. 같은 요청을 파서가 그 요소에 이르렀을 때 `register_job`이 이어받는다.
    fn start_preloads(&mut self, list: Vec<crate::preload::Preload>) {
        self.preload_queue.extend(list);
        self.pump_preloads();
    }

    /// 대기 중인 앞서 가져오기를 통로에 진짜 일의 자리(`RESERVED_FOR_REAL`)가 남는 만큼만 내보낸다. 자리가 없으면 남겨 두었다가 다음에 다시 본다:
    /// 문서 이동으로 버려진 옛 문서의 요청이 통로의 자리를 쥐고 있는 동안 새 문서의 추측 요청이 그 자리를 더 먹어 진짜 요청을 굶기지 않게 한다.
    /// 파서가 끝났으면 남은 것은 쓰일 곳이 없으므로 내보내지 않고 버린다(그 뒤에 스크립트가 같은 주소를 가져오려 하면 그때 보통 요청으로 나간다).
    fn pump_preloads(&mut self) {
        if self.parse == Parse::Finished {
            self.preload_queue.clear();
            return;
        }
        while let Some(p) = self.preload_queue.front() {
            let key: PreloadKey = (p.url.as_str().to_owned(), p.crossorigin);
            if self.preloading.contains(&key) {
                self.preload_queue.pop_front();
                continue;
            }
            if !self.ctx.net.has_room_for_speculative(self.preloading.len()) {
                break;
            }
            let p = self.preload_queue.pop_front().expect("front was Some");
            self.preloading.insert(key.clone());
            let ctx = self.ctx.clone();
            self.inflight.push(Box::pin(async move {
                let r = fetch_script_text_as(&ctx, &p.url, false, p.crossorigin, true).await.map(|s| Got::Script(s.text));
                (Tag::Preload(key), r)
            }));
        }
    }

    /// 아직 어느 슬롯도 이어받지 않은 앞서 가져오기의 수: 파서가 그 요소에 이르러야 쓰이는 추측 일이다.
    fn speculative_inflight(&self) -> usize {
        self.preloading.iter().filter(|k| !self.awaiting_preload.contains_key(*k)).count()
    }

    /// 문서가 바뀌었거나 통신이 오갔으면 "활동"으로 쳐서 조용한 창을 다시 시작한다.
    fn note_activity(&mut self, now: u64) {
        let epoch = self.sess.with_doc(|d| d.epoch());
        // 추측 요청(앞서 가져오기)이 나가는 것은 문서나 통신의 변화로 치지 않는다: 쓰이지 않을 수도 있는 일이 조용한 창을 다시 시작하면 안 된다
        let requests = self.ctx.net.requests_real();
        let changed = epoch != self.seen_epoch || requests != self.seen_requests;
        self.waited_epoch = epoch;
        self.waited_flights = self.sess.page_flight_count();
        if changed {
            self.last_change_us = now;
        }
        if changed || self.io_pending() {
            self.seen_epoch = epoch;
            self.seen_requests = requests;
            self.last_activity_us = now;
        }
    }

    /// 한 번만 도는 타이머가 `now`부터 `span_us` 안에 도래하는가(주기 타이머는 세지 않는다).
    fn timer_within(&self, now: u64, span_us: u64) -> bool {
        self.sess.next_oneshot_time().is_some_and(|t| t <= now.saturating_add(span_us))
    }

    /// 문서의 본문 글자 수가 `STRAGGLER_MIN_CHARS` 이상인가(문서 변경 번호가 같으면 앞서 센 값을 쓴다).
    fn has_enough_text(&mut self) -> bool {
        let epoch = self.sess.with_doc(|d| d.epoch());
        if let Some((e, n)) = self.text_check {
            if e == epoch {
                return n >= STRAGGLER_MIN_CHARS;
            }
        }
        let n = self.sess.with_doc(|d| tabripple_read_model::extract::extract_text(d, 1).total_chars);
        self.text_check = Some((epoch, n));
        n >= STRAGGLER_MIN_CHARS
    }

    /// 이 문서의 meta referrer 정책(없으면 None).
    pub(crate) fn meta_referrer_policy(&self) -> Option<crate::fetchcore::ReferrerPolicy> {
        self.sess.with_doc(crate::script::meta_referrer_policy)
    }

    pub(crate) fn into_session(self) -> Session {
        self.sess
    }

    pub(crate) fn now_us(&self) -> u64 {
        self.sess.clock_now_us()
    }

    pub(crate) fn hard_us(&self) -> u64 {
        self.hard_us
    }

    /// 지금 이 문서의 meta refresh를 읽어 둔다: `deadline_us` 안에 도래하면 그때 이동한다(그 밖은 따르지 않는다).
    pub(crate) fn arm_refresh(&mut self, deadline_us: u64) {
        let doc_url = self.sess.doc_url();
        let found = self.sess.with_doc(|d| meta_refresh(d, &base_url(d, &doc_url)));
        if let Some((delay, target)) = found {
            let at = self.now_us().saturating_add((delay.max(0.0) * 1_000_000.0) as u64);
            if at <= deadline_us {
                self.refresh = Some((at, target.unwrap_or(doc_url)));
            }
        }
    }

    // ---- 스크립트 등록

    fn adopt_jobs(&mut self) {
        for job in self.sess.take_script_jobs() {
            self.register_job(job);
        }
    }

    fn register_job(&mut self, job: ScriptJob) {
        let id = self.slots.len();
        let (exec, parser_inserted) = (job.exec, job.parser_inserted);
        let mut slot = Slot { spec: String::new(), state: St::Fetching, job };
        match slot.job.src.clone() {
            Some(url) => {
                slot.spec = url.as_str().to_owned();
                let (ctx, module, cors) = (self.ctx.clone(), slot.job.module, slot.job.crossorigin);
                let key: PreloadKey = (url.as_str().to_owned(), cors);
                if !module && self.preloaded.contains_key(&key) {
                    // 앞서 가져온 결과가 이미 와 있다: 같은 요청이므로 그대로 쓴다
                    slot.state = match self.preloaded.remove(&key) {
                        Some(Ok(text)) => St::Ready(text),
                        Some(Err(why)) => St::Failed(why),
                        None => St::Fetching,
                    };
                } else if !module && self.preloading.contains(&key) && !self.awaiting_preload.contains_key(&key) {
                    // 같은 요청이 나가 있다: 그 응답이 오면 이 슬롯이 받는다(`on_fetched`)
                    self.awaiting_preload.insert(key, id);
                } else {
                    // 같은 주소를 앞서 가져오려고 줄 세워 둔 것이 있으면 이 슬롯이 직접 가져오므로 뺀다(같은 요청을 두 번 내지 않는다)
                    self.preload_queue.retain(|p| (p.url.as_str(), p.crossorigin) != (key.0.as_str(), key.1));
                    self.inflight.push(Box::pin(async move {
                        let r = if module {
                            fetch_module(&ctx, &ModKey::js(url.as_str()), cors == Some(true)).await.map(Got::Module)
                        } else {
                            fetch_script_text(&ctx, &url, false, cors).await.map(|s| Got::Script(s.text))
                        };
                        (Tag::Script(id), r)
                    }));
                }
                self.slots.push(slot);
            }
            None => {
                // 인라인 모듈: 소스는 이미 있다. 가져올 것은 import 그래프뿐이다
                self.inline_modules += 1;
                let mut name = self.sess.doc_url();
                name.set_fragment(Some(&format!("inline-module-{}", self.inline_modules)));
                slot.spec = name.as_str().to_owned();
                // 인라인 모듈의 base URL(상대 import의 기준, `import.meta.url`)은 문서 base URL이다. 이름은 모듈 맵에서 모듈을 가르는 지정자일 뿐이다.
                let doc_url = self.sess.doc_url();
                let base = self.sess.with_doc(|d| base_url(d, &doc_url));
                // 소스는 고치지 않는다(해시뱅·열 번호가 그대로이다). `import.meta.url`은 로더의 `import_meta_url`이 `base`로 돌려준다.
                let text = std::mem::take(&mut slot.job.text);
                let include = slot.job.crossorigin == Some(true);
                let key = ModKey::js(&slot.spec);
                self.cache.borrow_mut().insert(key.clone(), CachedModule { text: text.clone(), base, include });
                slot.state = St::Graph;
                self.slots.push(slot);
                self.discover(&key, &text);
                self.recheck_graphs();
            }
        }
        match exec {
            Exec::Blocking if parser_inserted => self.parse = Parse::Blocked(id),
            Exec::Defer => self.defer.push_back(id),
            Exec::InOrder => self.inorder.push_back(id),
            _ => {}
        }
    }

    // ---- 링크 시트

    /// link 요소들 가운데 처음 보는 스타일시트 링크를 처리한다: 같은 origin 시트는 가져오기를 시작하고(파서가 넣은 것이면 스크립트를 막는다),
    /// 다른 origin 시트는 규칙 없이 곧바로 목록에 올릴 차례에 넣는다. 문서에 붙지 않은 요소(template 내용 안 등)는 건너뛴다.
    fn take_sheet_links(&mut self, keys: Vec<NodeKey>, parser_inserted: bool) {
        if keys.is_empty() {
            return;
        }
        let doc_url = self.sess.doc_url();
        let links: Vec<_> = self.sess.with_doc(|d| keys.into_iter().filter_map(|k| sheet_link(d, &doc_url, k)).collect());
        for link in links {
            if !self.sheet_seen.insert(link.key) {
                continue;
            }
            let href = link.url.as_str().to_owned();
            if link.url.origin() != doc_url.origin() {
                self.sheets_done.push_back(SheetDone { key: link.key, href, blocking: false, body: Some(SheetBody::Opaque) });
                continue;
            }
            if self.sheets_started >= MAX_STYLESHEETS {
                let why = format!("{href}: more than {MAX_STYLESHEETS} style sheets in one document");
                self.sheets_done.push_back(SheetDone { key: link.key, href, blocking: false, body: Some(SheetBody::Failed(why)) });
                continue;
            }
            self.sheets_started += 1;
            self.sheets_inflight += 1;
            let blocking = parser_inserted && !self.style_block_spent;
            if blocking {
                self.sheets_blocking += 1;
            }
            let ctx = self.ctx.clone();
            self.inflight.push(Box::pin(async move {
                // 상한을 넘기면 요청을 버리고(취소) 실패로 끝낸다: 멈춘 시트가 load를 읽기 기한까지 붙잡지 않는다
                let body = match tokio::time::timeout(STYLE_LOAD_LIMIT, fetch_sheet(&ctx, &link)).await {
                    Ok(b) => b,
                    Err(_) => SheetBody::Failed(format!("{href}: the style sheet did not arrive within {} ms", STYLE_LOAD_LIMIT.as_millis())),
                };
                (Tag::Sheet(SheetDone { key: link.key, href, blocking, body: Some(body) }), Ok(Got::Sheet))
            }));
        }
    }

    /// 파서가 끝났을 때 문서 전체에서 아직 보지 못한 link 요소를 찾는다(입력 끝에서 만들어진 것, 스크립트가 넣은 것).
    fn scan_sheet_links(&mut self) {
        let keys: Vec<NodeKey> = self.sess.with_doc(|d| d.descendants(d.root()).filter(|&k| d.is_html(k, &html5ever::local_name!("link"))).collect());
        let fresh: Vec<NodeKey> = keys.into_iter().filter(|k| !self.sheet_seen.contains(k)).collect();
        self.take_sheet_links(fresh, false);
    }

    /// 파서가 만난 스크립트를 아직 목록에 오르지 않은 시트가 막고 있는가(기다림이 한 번 `STYLE_BLOCK_US`를 넘긴 뒤에는 막지 않는다).
    fn sheets_block_scripts(&self) -> bool {
        self.sheets_blocking > 0 && !self.style_block_spent
    }

    /// 목록에 올릴 차례를 기다리는 링크 시트 하나를 JS에 알린다(요소의 load·error 이벤트 task).
    fn register_next_sheet(&mut self) -> bool {
        let Some(mut done) = self.sheets_done.pop_front() else { return false };
        if done.blocking {
            self.sheets_blocking = self.sheets_blocking.saturating_sub(1);
        }
        let body = done.body.take().unwrap_or(SheetBody::Failed("no result".into()));
        let rules = match &body {
            SheetBody::Clean(t) => t.as_str(),
            SheetBody::Failed(why) => {
                self.sess.console_note("error", &format!("style sheet not loaded: {why}"));
                ""
            }
            SheetBody::Opaque => "",
        };
        self.sess.link_sheet(done.key, body.code(), rules, &done.href, self.hard_us);
        true
    }

    // ---- 모듈 그래프

    /// 모듈 소스의 정적 import를 읽어 의존 목록에 적는다. 풀 수 없는 지정자(bare specifier 등)는 오류로 적는다.
    fn discover(&mut self, key: &ModKey, text: &str) {
        // JSON 모듈은 소스가 JS가 아니고 의존도 없다
        if key.json {
            self.module_deps.insert(key.clone(), Vec::new());
            return;
        }
        // 상대 지정자는 이 모듈의 base URL(가져온 모듈은 응답의 최종 주소, 인라인 모듈은 문서 base URL)로 푼다
        let base = self.cache.borrow().get(key).map(|m| m.base.as_str().to_owned()).unwrap_or_else(|| key.url.clone());
        match self.sess.module_requests(&key.url, text) {
            Ok(reqs) => {
                let mut deps = Vec::new();
                for (spec, ty) in reqs {
                    // `with { type: "json" }`는 JSON 모듈이다. 다른 type 값은 지원하지 않는다(HTML "module type from module request")
                    let json = match ty.as_deref() {
                        None => false,
                        Some("json") => true,
                        Some(other) => {
                            self.module_errors.insert(key.clone(), format!("unsupported import attribute type {other:?}"));
                            continue;
                        }
                    };
                    let resolved = {
                        let mut map = self.import_map.borrow_mut();
                        map.frozen = true;
                        resolve_with_map(&map, &spec, &base)
                    };
                    match resolved {
                        Ok(u) => deps.push(ModKey { url: u.as_str().to_owned(), json }),
                        Err(m) => {
                            self.module_errors.insert(key.clone(), m);
                        }
                    }
                }
                self.module_deps.insert(key.clone(), deps);
            }
            Err(m) => {
                self.module_errors.insert(key.clone(), m);
                self.module_deps.insert(key.clone(), Vec::new());
            }
        }
    }

    /// 그래프를 기다리는 모듈 슬롯마다 닫힌 의존 집합을 훑어, 모두 가져왔으면 실행 가능으로, 빠진 것이 있으면 가져오기를 시작한다.
    fn recheck_graphs(&mut self) {
        for id in 0..self.slots.len() {
            if !matches!(self.slots[id].state, St::Graph) {
                continue;
            }
            let root = self.slots[id].spec.clone();
            // 자손 모듈은 뿌리의 가져오기 옵션(credentials)을 이어받는다
            let include = self.slots[id].job.crossorigin == Some(true);
            let mut stack = vec![ModKey::js(&root)];
            let mut seen: HashSet<ModKey> = HashSet::new();
            let mut need: Vec<ModKey> = Vec::new();
            let mut failed: Option<String> = None;
            while let Some(u) = stack.pop() {
                if !seen.insert(u.clone()) {
                    continue;
                }
                if seen.len() > MAX_MODULES_PER_GRAPH {
                    failed = Some(format!("{root}: the module graph has more than {MAX_MODULES_PER_GRAPH} modules"));
                    break;
                }
                if let Some(m) = self.module_errors.get(&u) {
                    failed = Some(format!("{}: {m}", u.url));
                    break;
                }
                if !self.module_deps.contains_key(&u) {
                    // 소스는 있는데 의존을 아직 읽지 않았다(동적 import가 가져온 모듈 등): 지금 읽는다
                    let cached = self.cache.borrow().get(&u).map(|m| m.text.clone());
                    match cached {
                        Some(text) => {
                            self.discover(&u, &text);
                            stack.push(u);
                        }
                        None => need.push(u),
                    }
                    continue;
                }
                for d in &self.module_deps[&u] {
                    stack.push(d.clone());
                }
            }
            if let Some(why) = failed {
                self.slots[id].state = St::Failed(why);
                continue;
            }
            if need.is_empty() {
                self.slots[id].state = St::Ready(String::new());
                continue;
            }
            for u in need {
                if self.module_inflight.insert(u.clone()) {
                    let ctx = self.ctx.clone();
                    self.inflight.push(Box::pin(async move {
                        let r = fetch_module(&ctx, &u, include).await.map(Got::Module);
                        (Tag::Dep(u), r)
                    }));
                }
            }
        }
    }

    fn on_fetched(&mut self, item: Fetched) {
        match item {
            (Tag::Sheet(done), _) => {
                self.sheets_inflight = self.sheets_inflight.saturating_sub(1);
                self.sheets_done.push_back(done);
            }
            (_, Ok(Got::Sheet)) => unreachable!("only a sheet fetch yields a sheet"),
            (Tag::Preload(key), r) => {
                self.preloading.remove(&key);
                let r = match r {
                    Ok(Got::Script(text)) => Ok(text),
                    Ok(Got::Module(_) | Got::Sheet) => unreachable!("a preloaded script is fetched as a classic script"),
                    Err(why) => Err(why),
                };
                match self.awaiting_preload.remove(&key) {
                    Some(id) => self.slots[id].state = r.map_or_else(St::Failed, St::Ready),
                    None => {
                        self.preloaded.insert(key, r);
                    }
                }
            }
            (Tag::Script(id), Err(why)) => {
                self.slots[id].state = St::Failed(why);
            }
            (Tag::Script(id), Ok(Got::Script(text))) => {
                self.slots[id].state = St::Ready(text);
            }
            (Tag::Script(id), Ok(Got::Module(m))) => {
                let key = ModKey::js(&self.slots[id].spec);
                let text = m.text.clone();
                self.cache.borrow_mut().insert(key.clone(), m);
                self.discover(&key, &text);
                self.slots[id].state = St::Graph;
                self.recheck_graphs();
            }
            (Tag::Dep(u), r) => {
                self.module_inflight.remove(&u);
                match r {
                    Ok(Got::Module(m)) => {
                        let text = m.text.clone();
                        self.cache.borrow_mut().insert(u.clone(), m);
                        self.discover(&u, &text);
                    }
                    Ok(Got::Script(_) | Got::Sheet) => unreachable!("a module dependency is fetched as a module"),
                    Err(why) => {
                        self.module_errors.insert(u.clone(), why);
                        self.module_deps.insert(u, Vec::new());
                    }
                }
                self.recheck_graphs();
            }
        }
    }

    // ---- 실행

    fn script_name(&self, id: usize) -> String {
        let s = &self.slots[id];
        if s.job.src.is_some() {
            s.spec.clone()
        } else {
            self.sess.doc_url().as_str().to_owned()
        }
    }

    fn take_ready(&mut self, id: usize) -> Option<String> {
        if let St::Ready(_) = self.slots[id].state {
            if let St::Ready(t) = std::mem::replace(&mut self.slots[id].state, St::Done) {
                return Some(t);
            }
        }
        None
    }

    fn execute(&mut self, id: usize, text: String) {
        let job = self.slots[id].job.clone();
        if job.module {
            let spec = self.slots[id].spec.clone();
            let loaded = match Url::parse(&spec) {
                Ok(url) => self.sess.load_module(&url),
                Err(e) => Err(e.to_string()),
            };
            match loaded {
                Ok(mid) => {
                    let fut = self.sess.eval_module(mid, self.hard_us);
                    self.evals.push(fut);
                    if job.external {
                        self.sess.script_event(job.key, "load", self.hard_us);
                    }
                }
                Err(why) => {
                    self.sess.console_note("error", &format!("module {spec}: {why}"));
                    self.sess.report_message(&format!("Failed to load module {spec}: {why}"), self.hard_us);
                    if job.external {
                        self.sess.script_event(job.key, "error", self.hard_us);
                    }
                }
            }
            return;
        }
        let name = self.script_name(id);
        let write_ok = job.parser_inserted && job.exec == Exec::Blocking;
        self.sess.exec_script(Some(job.key), &text, &name, job.external, write_ok, self.hard_us);
    }

    /// 가져오기에 실패한 슬롯의 마무리: 진단을 남기고 요소에 error 이벤트를 보낸다. 슬롯은 끝난 것으로 친다.
    fn settle_failed(&mut self) {
        for id in 0..self.slots.len() {
            if let St::Failed(_) = self.slots[id].state {
                let St::Failed(why) = std::mem::replace(&mut self.slots[id].state, St::Done) else { continue };
                let (key, external, module) = (self.slots[id].job.key, self.slots[id].job.external, self.slots[id].job.module);
                self.sess.console_note("error", &format!("script not loaded: {why}"));
                // 모듈은 가져오기·연결에 실패하면 인라인이어도 error 이벤트를 받고, 실패 원인(풀 수 없는 지정자 등)은 오류로 보고된다
                if module {
                    self.sess.report_message(&why, self.hard_us);
                }
                if external || module {
                    self.sess.script_event(key, "error", self.hard_us);
                }
            }
        }
    }

    fn slots_pending(&self) -> usize {
        self.slots.iter().filter(|s| !matches!(s.state, St::Done)).count()
    }

    // ---- 파서

    fn on_parser_script(&mut self, n: NodeKey) {
        let prepared = self.sess.with_state(|s| prepare_script(s, n, true));
        // 준비 중 메모리 장부를 넘었으면(import map) 세션을 멈춘 상태로 표시한다: V8 안이 아니라서 실행이 끊기며 알려지지 않는다
        self.sess.absorb_trip();
        match prepared {
            Prepared::Nothing => {}
            Prepared::ErrorEvent => self.sess.script_event(n, "error", self.hard_us),
            Prepared::Inline(text) => {
                let name = self.sess.doc_url().as_str().to_owned();
                self.sess.exec_script(Some(n), &text, &name, false, true, self.hard_us);
            }
            Prepared::Job(job) => self.register_job(job),
        }
    }

    /// 파서를 막던 스크립트가 실행되거나 실패해 pending parsing-blocking script가 없어졌다: 파서를 다시 밀고, 그동안 쌓인 `document.write` 글자를 파싱할 수 있게 한다.
    fn unblock_parser(&mut self) {
        self.parse = Parse::Running;
        if let Some(p) = &self.parser {
            p.borrow_mut().set_blocked(false);
        }
    }

    fn parse_step(&mut self) -> Result<(), ReadError> {
        let step = {
            let parser = self.parser.clone().expect("parser while parsing");
            self.sess.swap_parser_doc();
            let step = parser.borrow_mut().run();
            self.sess.swap_parser_doc();
            step
        };
        // 이번에 파서가 만든 link 요소의 시트를 스크립트를 실행하기 전에 요청한다
        let links = self.parser.as_ref().map(|p| p.borrow_mut().take_links()).unwrap_or_default();
        self.take_sheet_links(links, true);
        match step {
            ParseStep::Script(n) => {
                if self.sheets_block_scripts() {
                    // 파서가 넣은 시트가 오기 전에는 이 스크립트를 실행하지 않는다(`step`이 시트를 목록에 올린 뒤 이어 간다)
                    self.style_wait_since = Some(self.sess.clock_now_us());
                    self.parse = Parse::StyleWait(n);
                } else {
                    self.on_parser_script(n);
                }
                Ok(())
            }
            ParseStep::Stopped(r) => Err(stop_error(r)),
            ParseStep::NeedInput => self.finish_parse(),
        }
    }

    /// 남은 입력을 마저 파싱하고 파서를 거둔다: 문서는 세션으로 돌아간다.
    fn finish_parse(&mut self) -> Result<(), ReadError> {
        let parser = self.parser.take().expect("parser");
        self.sess.swap_parser_doc();
        self.sess.with_state(|s| s.parser = None);
        let parser = match Rc::try_unwrap(parser) {
            Ok(p) => p.into_inner(),
            Err(_) => return Err(ReadError::Setup("the parser is still shared".into())),
        };
        let parsed = parser.finish();
        let (doc, stopped) = (parsed.document, parsed.stopped);
        self.sess.with_state(|s| s.doc = doc);
        self.parse = Parse::Finished;
        match stopped {
            Some(r) => Err(stop_error(r)),
            None => {
                self.scan_sheet_links();
                Ok(())
            }
        }
    }

    // ---- 한 걸음

    /// 실행할 수 있는 일 하나(스크립트 실행·파서 구동·수명 주기 이벤트)를 한다. 했으면 true.
    fn step(&mut self) -> Result<bool, ReadError> {
        // 도착한 링크 시트를 목록에 올린다(그 요소의 load·error task): 기다리던 스크립트보다 먼저다
        if self.register_next_sheet() {
            return Ok(true);
        }
        // async 스크립트: 준비되는 대로
        for id in 0..self.slots.len() {
            if self.slots[id].job.exec == Exec::Async {
                if let Some(t) = self.take_ready(id) {
                    self.execute(id, t);
                    return Ok(true);
                }
            }
        }
        // 순서 있는 asap 목록: 맨 앞이 준비되면
        while let Some(&id) = self.inorder.front() {
            if matches!(self.slots[id].state, St::Done) {
                self.inorder.pop_front();
                continue;
            }
            if let Some(t) = self.take_ready(id) {
                self.inorder.pop_front();
                self.execute(id, t);
                return Ok(true);
            }
            break;
        }
        match self.parse {
            Parse::Running => {
                self.parse_step()?;
                return Ok(true);
            }
            Parse::Blocked(id) => {
                if let Some(t) = self.take_ready(id) {
                    self.unblock_parser();
                    self.execute(id, t);
                    return Ok(true);
                }
                if matches!(self.slots[id].state, St::Done) {
                    // 가져오기에 실패했다: 오류는 이미 알렸다. 파서를 다시 민다
                    self.unblock_parser();
                    return Ok(true);
                }
                return Ok(false);
            }
            Parse::StyleWait(n) => {
                let since = self.style_wait_since.unwrap_or(0);
                if self.sheets_block_scripts() && self.sess.clock_now_us() < since.saturating_add(STYLE_BLOCK_US) {
                    return Ok(false);
                }
                if self.sheets_block_scripts() {
                    // 시트가 너무 늦다: 이 문서에서는 더 이상 시트로 스크립트를 막지 않는다(시트는 오는 대로 목록에 오른다)
                    self.style_block_spent = true;
                    self.sess.console_note("warn", "style sheets were still loading after the wait limit; scripts run without them");
                }
                self.style_wait_since = None;
                self.parse = Parse::Running;
                self.on_parser_script(n);
                return Ok(true);
            }
            Parse::Finished => {}
        }
        match self.ready {
            Ready::Parsing => {
                self.sess.lifecycle_phase("interactive", 0, self.hard_us);
                self.ready = Ready::Deferred;
                Ok(true)
            }
            Ready::Deferred => {
                while let Some(&id) = self.defer.front() {
                    if matches!(self.slots[id].state, St::Done) {
                        self.defer.pop_front();
                        continue;
                    }
                    if let Some(t) = self.take_ready(id) {
                        self.defer.pop_front();
                        self.execute(id, t);
                        return Ok(true);
                    }
                    return Ok(false);
                }
                self.sess.lifecycle_phase("interactive", 1, self.hard_us);
                self.ready = Ready::WaitLoad;
                Ok(true)
            }
            Ready::WaitLoad => {
                // load는 스크립트와 링크 시트가 모두 끝난 뒤다(HTML: 문서의 load를 미루는 자원). 기한에 닿아 시트를 놓아주었으면 시트는 기다리지 않는다
                if self.slots_pending() == 0 && (self.sheets_released || (self.sheets_inflight == 0 && self.sheets_done.is_empty())) {
                    self.sess.lifecycle_phase("complete", 0, self.hard_us);
                    self.sess.lifecycle_phase("complete", 1, self.hard_us);
                    self.ready = Ready::Complete;
                    return Ok(true);
                }
                Ok(false)
            }
            Ready::Complete => Ok(false),
        }
    }

    // ---- 비동기 진행

    fn note_event_error(&mut self, msg: &str) {
        self.sess.console_note("error", &format!("event loop: {msg}"));
    }

    /// 기다리지 않고 진행 가능한 비동기 일을 모두 민다(noop waker): 가져오기 완료, V8 이벤트 루프(끝난 fetch·XHR의 약속), 모듈 평가.
    fn poll_ready(&mut self) {
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        while let Poll::Ready(Some(item)) = self.inflight.poll_next_unpin(&mut cx) {
            self.on_fetched(item);
        }
        match self.sess.poll_events(&mut cx, self.hard_us) {
            Poll::Ready(Ok(())) => self.deno_idle = true,
            Poll::Ready(Err(e)) => {
                self.deno_idle = false;
                self.note_event_error(&e);
            }
            Poll::Pending => self.deno_idle = false,
        }
        let mut errs = Vec::new();
        self.evals.retain_mut(|f| match f.as_mut().poll(&mut cx) {
            Poll::Pending => true,
            Poll::Ready(r) => {
                if let Err(e) = r {
                    errs.push(e.to_string());
                }
                false
            }
        });
        for e in errs {
            self.note_event_error(&e);
        }
    }

    /// 지금 더 할 비동기 일이 없는가(진행 중 fetch·XHR·모듈·스크립트가 없다).
    fn idle(&self) -> bool {
        !self.io_pending() && !self.sess.has_work_hint() && self.slots_pending() == 0 && self.sheets_done.is_empty() && self.parse == Parse::Finished
    }

    /// 통로에 진행 중인 일이 있는가(가져오는 중인 스크립트·모듈, 나가 있거나 차례를 기다리는 요청). 해결되지 않는 Promise나 시간을 기다리는
    /// 최상위 await는 여기에 들지 않는다: 그것들은 기한을 연장하지 못하고, 타이머가 있으면 타이머로 따진다.
    /// 앞서 가져오기 가운데 아직 파서가 이르지 않은 것(추측 요청)은 뺀다: 실행되지 않을 수도 있는 스크립트를 기다리느라 settle이 늘어나면 안 된다.
    /// 파서가 이른 스크립트의 요청(슬롯이 이어받은 앞서 가져오기 포함)만 센다.
    fn io_pending(&self) -> bool {
        self.inflight.len() > self.speculative_inflight() || self.ctx.net.pending_real() > 0 || self.ctx.net.queued_real() > 0
    }

    /// 다음에 할 일이 생길 때까지(가져오기 완료·V8 이벤트·타이머 도래·기한) 기다린다.
    async fn wait(&mut self, limit_us: u64) {
        let now = self.sess.clock_now_us();
        let mut target = self.wake_target(limit_us);
        let virt = self.sess.clock_is_virtual();
        if virt && !self.io_pending() {
            // 가상 시계: 기다리는 대신 시각을 건너뛴다
            self.sess.clock_jump_to(target);
            return;
        }
        let mut sleep: Option<Pin<Box<tokio::time::Sleep>>> = if virt { None } else { Some(Box::pin(tokio::time::sleep(Duration::from_micros(target.saturating_sub(now))))) };
        let hard = self.hard_us;
        std::future::poll_fn(|cx| {
            // 통로에 자리가 나면 줄 세워 둔 앞서 가져오기를 내보낸다
            self.pump_preloads();
            let was_idle = self.deno_idle;
            let before = self.evals.len();
            let mut progressed = false;
            while let Poll::Ready(Some(item)) = self.inflight.poll_next_unpin(cx) {
                self.on_fetched(item);
                progressed = true;
            }
            match self.sess.poll_events(cx, hard) {
                Poll::Ready(Ok(())) => self.deno_idle = true,
                Poll::Ready(Err(e)) => {
                    self.deno_idle = false;
                    self.note_event_error(&e);
                    progressed = true;
                }
                Poll::Pending => self.deno_idle = false,
            }
            let mut errs = Vec::new();
            self.evals.retain_mut(|f| match f.as_mut().poll(cx) {
                Poll::Pending => true,
                Poll::Ready(r) => {
                    if let Err(e) = r {
                        errs.push(e.to_string());
                    }
                    false
                }
            });
            for e in errs {
                self.note_event_error(&e);
            }
            if self.evals.len() != before || (!was_idle && self.deno_idle) {
                progressed = true;
            }
            // 다른 비동기 일이 하나 남아 있으면(응답이 오지 않는 요청) V8 이벤트 루프는 끝난 일이 있어도 계속 Pending이다.
            // 문서가 바뀌었거나 나가 있던 페이지 요청이 끝났으면 진행이 있었던 것이므로 깨어나 settle 규칙을 다시 따진다.
            if !progressed && (self.sess.with_doc(|d| d.epoch()) != self.waited_epoch || self.sess.page_flight_count() != self.waited_flights) {
                progressed = true;
            }
            if progressed || self.sess.has_work_hint() || self.sess.next_task_time().is_some_and(|t| t <= self.sess.clock_now_us()) {
                return Poll::Ready(());
            }
            // 깨어 있는 동안 일어난 일(다른 origin의 응답이 약속을 풀어 새 타이머를 거는 것 등)이 더 이른 깨어날 시각을 만들었으면 잠을 다시 맞춘다.
            // 처음 한 번만 정한 시각으로 자면 그 타이머가 원래 시각이 올 때까지 밀린다.
            if let Some(s) = sleep.as_mut() {
                let next = self.wake_target(limit_us);
                if next < target {
                    target = next;
                    let at = self.sess.clock_now_us();
                    s.as_mut().reset(tokio::time::Instant::now() + Duration::from_micros(next.saturating_sub(at)));
                }
                if s.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(());
                }
            }
            Poll::Pending
        })
        .await;
    }

    /// `wait`가 깨어나야 할 가장 이른 시각: 다음 task·새로고침·호출자의 한도, 그리고 줄 세워 둔 앞서 가져오기를 다시 볼 시각.
    fn wake_target(&self, limit_us: u64) -> u64 {
        let now = self.sess.clock_now_us();
        // 통로 쪽에서 취소된 요청의 자리가 비는 것은 알려 주는 곳이 없으므로, 내보내지 못한 앞서 가져오기가 남아 있으면 짧게 쉬며 다시 본다
        let retry = (!self.preload_queue.is_empty() && !self.sess.clock_is_virtual()).then(|| now.saturating_add(PRELOAD_RETRY_US));
        // 시트를 기다리는 스크립트는 기다림의 상한에 깨어나 실행한다
        let style_wait = match self.parse {
            Parse::StyleWait(_) => self.style_wait_since.map(|t| t.saturating_add(STYLE_BLOCK_US)),
            _ => None,
        };
        [self.sess.next_task_time(), self.refresh.as_ref().map(|r| r.0), Some(limit_us), retry, style_wait].into_iter().flatten().min().unwrap_or(limit_us)
    }

    fn check_limits(&self) -> Result<(), ReadError> {
        if let Some(l) = self.sess.halted() {
            return Err(ReadError::Halted(l));
        }
        if let Some(c) = self.ctx.net.channel_error() {
            return Err(ReadError::Channel(c));
        }
        Ok(())
    }

    /// 이동 요청을 받아들일 수 있는가: http·https만 따른다(`javascript:`·`mailto:` 등은 이 읽기에서 열 수 없으므로 문서를 그대로 둔다).
    fn accept_nav(&self, nav: NavRequest) -> Option<NavRequest> {
        match Url::parse(&nav.url) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => Some(nav),
            _ => {
                self.sess.console_note("warn", &format!("navigation to {:?} ignored: only http and https can be opened", nav.url.chars().take(200).collect::<String>()));
                None
            }
        }
    }

    /// 이 문서를 `until`까지 구동한다.
    pub(crate) async fn drive(&mut self, until: Until) -> Result<DriveEnd, ReadError> {
        let phase_us = match until {
            Until::Load(d) | Until::Settle(d) => d,
        };
        loop {
            self.check_limits()?;
            if let Some(nav) = self.sess.take_navigation() {
                if let Some(n) = self.accept_nav(nav) {
                    return Ok(DriveEnd::Navigate(n));
                }
            }
            self.adopt_jobs();
            self.pump_preloads();
            self.poll_ready();
            self.check_limits()?;
            self.sess.checkpoint_guarded(self.hard_us);
            self.check_limits()?;
            self.settle_failed();
            if self.step()? {
                continue;
            }
            match self.sess.run_due_task(self.hard_us) {
                None => return Err(ReadError::Halted(Limit::Tasks)),
                Some(true) => continue,
                Some(false) => {}
            }
            let now = self.sess.clock_now_us();
            self.note_activity(now);
            let mut wait_limit = phase_us;
            if let Some((at, url)) = &self.refresh {
                if now >= *at {
                    return Ok(DriveEnd::Navigate(NavRequest { url: url.as_str().to_owned(), replace: true, reload: false, traverse: None, post: None }));
                }
            }
            match until {
                Until::Load(_) => {
                    if self.ready == Ready::Complete {
                        return Ok(DriveEnd::Loaded);
                    }
                    if now >= phase_us {
                        // load를 미루는 것이 가져오는 중인 링크 시트뿐이면(파싱·defer·불러오는 스크립트는 끝났다) 시트를 더 기다리지 않고 load를 보낸다:
                        // 시트는 본문을 바꾸지 않으므로, 다 읽은 문서를 탐색 실패로 버리지 않는다. 늦게 끝난 시트는 settle 동안 목록에 오르거나 error를 받는다
                        if self.ready == Ready::WaitLoad && self.slots_pending() == 0 && self.sheets_inflight > 0 && !self.sheets_released {
                            self.sheets_released = true;
                            continue;
                        }
                        return Ok(DriveEnd::LoadTimedOut);
                    }
                }
                Until::Settle(_) => {
                    if now >= phase_us {
                        return Ok(DriveEnd::Settled(LoopEnd::Deadline));
                    }
                    // 늦게 오는 요청 규칙: 할 일은 요청이 오기를 기다리는 것뿐이고 문서가 잠잠하면 그 요청을 기다리지 않는다.
                    // 단 페이지가 문서와 같은 origin으로 막 낸 fetch·XHR(나간 지 PAGE_REQUEST_HOLD_US가 안 됐다)은 기다리고, 조용한 창 + STRAGGLER_TIMER_GUARD_US 안에
                    // 도래할 한 번짜리 타이머가 있으면 끝내지 않는다(그 타이머가 요청을 내거나 내용을 만들 수 있다). 읽기는 먼저 온전해야 하고 그다음에 빨라야 한다.
                    if !self.idle() && self.parse == Parse::Finished && !self.sess.has_work_hint() && self.refresh.is_none() {
                        let at = self.last_change_us.saturating_add(STRAGGLER_QUIET_US);
                        if now >= at {
                            let hold = self.sess.page_request_hold_until(PAGE_REQUEST_HOLD_US);
                            let timer_near = self.timer_within(now, STRAGGLER_QUIET_US + STRAGGLER_TIMER_GUARD_US);
                            if let Some(until) = hold {
                                wait_limit = wait_limit.min(until);
                            } else if !timer_near && self.has_enough_text() {
                                return Ok(DriveEnd::Settled(LoopEnd::Quiet));
                            }
                        } else {
                            wait_limit = wait_limit.min(at);
                        }
                    }
                    if self.idle() {
                        // 기한 안에 도래할 타이머·새로고침이 없으면 기다리지 않고 끝낸다(기한을 연장하지 않는다)
                        let next = [self.sess.next_task_time(), self.refresh.as_ref().map(|r| r.0)].into_iter().flatten().min();
                        match next {
                            None => return Ok(DriveEnd::Settled(LoopEnd::Idle)),
                            Some(at) if at > phase_us => {
                                self.sess.clock_jump_to(phase_us);
                                return Ok(DriveEnd::Settled(LoopEnd::Deadline));
                            }
                            Some(at) => {
                                // 조용한 창: 마지막 활동 뒤 QUIET_US 동안 변화가 없고 다음 타이머가 그보다 멀면 끝낸다.
                                // 아직 창이 차지 않았으면 창이 차는 시각에 한 번 깨어나 다시 판단한다.
                                let quiet_at = self.last_activity_us.saturating_add(QUIET_US);
                                if now >= quiet_at {
                                    // 한 번짜리 타이머가 창 + TIMER_GUARD_US 안에 도래하면 끝내지 않는다(요청을 내거나 내용을 만들 수 있다). 주기 타이머는 세지 않는다
                                    let far = at.saturating_sub(now) > QUIET_US && !self.timer_within(now, QUIET_US + TIMER_GUARD_US);
                                    let long = now >= self.last_activity_us.saturating_add(QUIET_LONG_US) && !self.timer_within(now, QUIET_LONG_US + TIMER_GUARD_US);
                                    if self.refresh.is_none() && (far || long) {
                                        return Ok(DriveEnd::Settled(LoopEnd::Quiet));
                                    }
                                } else {
                                    wait_limit = quiet_at.min(phase_us);
                                }
                            }
                        }
                    }
                }
            }
            self.wait(wait_limit).await;
        }
    }
}
