//! V8 세션: 문서 모델을 JS 객체로 보여 주는 하나의 realm과 그것을 구동하는 이벤트 루프.
//!
//! - 한 스레드가 V8과 문서를 함께 소유한다(`JsRuntime`은 `Send`가 아니다).
//! - 오래 도는 스크립트·끝없는 Promise 연쇄는 감시 스레드가 `terminate_execution`으로 끊는다. 이 감시는 helper의 프로세스 감시를
//!   대신하지 않는다: 프로세스 감시가 마지막 수단이고, 여기서는 세션이 "어떤 한도 때문에 멈췄는지"를 알 수 있게 한다.
//! - 이벤트 루프는 렌더링이 없다(HTML 8.1.7.3의 렌더링 단계 제외). task 하나를 고르고 실행한 뒤 microtask checkpoint를 한다.
use crate::fetchcore::FetchCtx;
use crate::ops::*;
use crate::sched::{Clock, Sched, Task};
use crate::state::{ConsoleEntry, HistKind, HistoryStore, Limit, Limits, NavRequest, ScriptError, State, StorageStore};
use deno_core::{extension, serde_v8, v8, JsRuntime, JsRuntimeForSnapshot, PollEventLoopOptions, RuntimeOptions};
use serde::Deserialize;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tabripple_cookie_state::Jar;
use tabripple_read_model::dom::{Document, NodeKey, PACK_SLOTS};
use tabripple_read_model::parse::{parse_html_with, HtmlParser, ParseOptions, StopReason};
use url::Url;

extension!(
    tl,
    ops = [
        op_tl_kind, op_tl_ns, op_tl_ns_uri, op_tl_random, op_tl_local, op_tl_top, op_tl_rel, op_tl_children, op_tl_ancestors,
        op_tl_is_connected, op_tl_contains, op_tl_charge_work, op_tl_within, op_tl_tops, op_tl_group_top, op_tl_replace_child, op_tl_replace_all, op_tl_cmp, op_tl_epoch, op_tl_doc_part, op_tl_template_content,
        op_tl_text_content, op_tl_data_get, op_tl_data_set, op_tl_set_text_content, op_tl_create_element, op_tl_create_data,
        op_tl_clone, op_tl_insert, op_tl_remove, op_tl_clear, op_tl_attr_get, op_tl_attr_set, op_tl_attr_remove, op_tl_attr_names,
        op_tl_query, op_tl_by_id, op_tl_collect, op_tl_html_get, op_tl_parse_fragment, op_tl_timer_add, op_tl_timer_clear,
        op_tl_task_post, op_tl_now, op_tl_observer_round, op_tl_trip, op_tl_console, op_tl_script_error, op_tl_url_parse,
        op_tl_url_set, op_tl_doc_url, op_tl_history_url, op_tl_set_url, op_tl_nav, op_tl_storage_available, op_tl_storage_len,
        op_tl_storage_key, op_tl_storage_get, op_tl_storage_set, op_tl_storage_remove, op_tl_storage_clear, op_tl_set_live,
        op_tl_cookie_get, op_tl_cookie_set, op_tl_doc_write, op_tl_doc_write_resume, op_tl_take_scripts, op_tl_script_prepare, op_tl_script_prepare_parsed,
        op_tl_script_force_async,
        op_tl_attach_shadow, op_tl_shadow_root, op_tl_shadow_info, op_tl_assigned_nodes, op_tl_assigned_slot, op_tl_slot_map, op_tl_slot_assign,
        op_tl_event_path, op_tl_top_composed,
        op_tl_fetch_new, op_tl_fetch_cancel, op_tl_fetch, op_tl_xhr_text, op_tl_nav_traverse, op_tl_hist_init, op_tl_hist_push, op_tl_hist_replace, op_tl_hist_go, op_tl_nav_post,
    ],
    esm_entry_point = "ext:tl/09_globals.js",
    options = { state: State },
    state = |s, o| { s.put(o.state); },
);

/// deno_core는 확장 JS를 7비트 ASCII로 요구한다(바이트 문자열로 V8에 넘긴다). 소스의 한국어 주석을 `\uXXXX`로 바꿔 넘긴다.
/// 주석·문자열 안의 이스케이프는 그대로 유효하고, 코드(식별자·연산자)에는 ASCII 밖 글자가 없다.
fn ascii_js(src: &str) -> Arc<str> {
    let mut out = String::with_capacity(src.len());
    for c in src.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04X}", u));
            }
        }
    }
    out.into()
}

macro_rules! js_sources {
    ($($file:literal),* $(,)?) => {
        vec![$(deno_core::ExtensionFileSource::new_computed(concat!("ext:tl/", $file), ascii_js(include_str!(concat!("../js/", $file))))),*]
    };
}

macro_rules! js_digest {
    ($($file:literal),* $(,)?) => {
        fnv1a(&[$(include_str!(concat!("../js/", $file))),*])
    };
}

/// 확장의 JS 파일 목록(평가 순서). 소스를 넘기는 `js_sources!`와 지문을 만드는 `js_digest!`가 같은 목록을 쓰게 한 곳에만 적는다.
macro_rules! with_js_files {
    ($m:ident) => {
        $m![
            "00_idl.js", "01_events.js", "02_collections.js", "03_registry.js", "04_nodes.js", "05_html.js", "06_observers.js", "07_storage.js",
            "08_navigation.js", "10_requests.js", "11_xhr.js", "12_scripts.js", "13_style.js", "14_custom.js", "15_forms.js", "16_misc.js", "17_blob.js",
            "18_shadow.js", "19_dom_ext.js", "20_streams.js", "09_globals.js",
        ]
    };
}

/// `with_js`가 거짓이면 JS 소스와 진입점을 싣지 않는다: 시작 스냅샷에서 되살린 런타임은 이미 평가된 환경을 가지고 있고, 확장은 op만 내놓는다.
fn extension(state: State, with_js: bool) -> deno_core::Extension {
    let mut ext = tl::init(state);
    if with_js {
        ext.esm_files = std::borrow::Cow::Owned(with_js_files!(js_sources));
    } else {
        ext.esm_files = std::borrow::Cow::Borrowed(&[]);
        ext.esm_entry_point = None;
    }
    ext
}

fn fnv1a(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.bytes().chain(std::iter::once(0)) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// V8 시작 스냅샷(DESIGN 3.5): 고정 JS 환경(모듈 21개)을 한 번 평가해 V8 힙째 저장한 것. 읽기마다 이 소스를 파싱하고 평가하는 대신 이것을 되살린다.
/// 스냅샷에는 페이지의 데이터·쿠키·저장소가 없다: 빈 문서와 `about:blank`로 만들고, 문서에 닿는 초기화(`__tl_entry.init`)는 되살린 뒤에 한다.
#[derive(Clone, Copy)]
pub struct StartupSnapshot {
    /// `startup_snapshot_fingerprint()`와 같아야 쓴다.
    pub fingerprint: &'static str,
    pub data: &'static [u8],
}

/// 스냅샷을 이 프로세스에서 쓸 수 있는지 가리는 지문: V8 판, 기계(구조·포인터 폭), JS 소스. 다른 판·기계·소스에서 만든 스냅샷을 V8에 넘기면 V8이
/// 검사하다 프로세스를 끝내므로, 지문이 다르면 쓰지 않고 소스를 평가하는 길로 돌아간다.
pub fn startup_snapshot_fingerprint() -> &'static str {
    static FP: OnceLock<String> = OnceLock::new();
    FP.get_or_init(|| format!("tl-snapshot-1 v8={} arch={} ptr={} js={:016x}", v8::V8::get_version(), std::env::consts::ARCH, usize::BITS, with_js_files!(js_digest)))
}

/// 시작 스냅샷을 만든다. V8을 스냅샷 모드로 초기화하므로 읽기를 하는 프로세스에서 부르지 않는다(빌드 스크립트나 전용 프로세스에서 부른다).
pub fn create_startup_snapshot() -> Result<Box<[u8]>, String> {
    let parsed = parse_html_with("", &ParseOptions::default());
    let url = Url::parse("about:blank").map_err(|e| e.to_string())?;
    let state = State::new(parsed.document, url, Limits::default(), Sched::new(Clock::virtual_time()), Rc::new(RefCell::new(StorageStore::default())));
    let rt = JsRuntimeForSnapshot::try_new(RuntimeOptions { extensions: vec![extension(state, true)], ..Default::default() })
        .map_err(|e| format!("could not build the startup snapshot: {e}"))?;
    Ok(rt.snapshot())
}

static DEFAULT_SNAPSHOT: OnceLock<StartupSnapshot> = OnceLock::new();

/// 설정에 스냅샷을 따로 주지 않은 세션이 쓸 프로세스 기본 스냅샷을 정한다(한 번만). 이미 정했으면 false.
pub fn set_default_startup_snapshot(s: StartupSnapshot) -> bool {
    DEFAULT_SNAPSHOT.set(s).is_ok()
}

#[derive(Clone)]
pub struct SessionConfig {
    pub limits: Limits,
    /// 가상 시계: 기다리는 대신 시각을 건너뛴다(시험용). 아니면 실제 시계.
    pub virtual_time: bool,
    /// 시작 스냅샷. 없으면 프로세스 기본(`set_default_startup_snapshot`)을, 그것도 없으면 JS 소스를 평가해 시작한다.
    /// 지문이 이 프로세스와 맞지 않는 스냅샷은 쓰지 않는다.
    pub snapshot: Option<StartupSnapshot>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig { limits: Limits::default(), virtual_time: false, snapshot: None }
    }
}

/// `eval`이 실패하는 두 가지 방식.
#[derive(Debug, PartialEq, Eq)]
pub enum EvalError {
    /// 스크립트가 예외를 던졌다.
    Script(String),
    /// 자원 한도에 닿아 세션이 멈췄다(이후 호출도 같은 오류).
    Halted(Limit),
    /// 세션을 만들지 못했다(스크립트 환경 초기화 실패).
    Setup(String),
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum LoopEnd {
    /// 실행할 task가 더 없다(타이머도 없다).
    Idle,
    /// 기한 안에 도래하지 않는 타이머가 남았다(기한을 연장하지 않는다).
    Deadline,
    /// 기한 안에 도래할 타이머가 남았지만, 문서와 통신에 변화가 없는 시간이 조용한 창만큼 이어졌고 다음 타이머가 그보다 멀다.
    Quiet,
    /// 한도에 닿아 멈췄다.
    Halted(Limit),
}

#[derive(Debug)]
pub struct LoopReport {
    pub end: LoopEnd,
    pub tasks: u64,
    pub pending_timers: usize,
    /// 세션 시계로 쓴 시간(마이크로초).
    pub elapsed_us: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CollectStats {
    pub freed: usize,
    pub live_nodes: usize,
    /// JS가 쥐고 있는 분리 wrapper 수(연결된 wrapper는 문서 루트 집합이 쥔다).
    pub detached_roots: usize,
}

#[derive(Debug, Deserialize, Clone, Copy, Default)]
#[serde(rename_all = "camelCase")]
pub struct JsStats {
    pub cached: usize,
    pub live: usize,
    pub root_members: usize,
    pub groups: usize,
}

struct Entry {
    timer_fire: v8::Global<v8::Function>,
    task_run: v8::Global<v8::Function>,
    regroup: v8::Global<v8::Function>,
    live: v8::Global<v8::Function>,
    stats: v8::Global<v8::Function>,
    lifecycle: v8::Global<v8::Function>,
    exec_script: v8::Global<v8::Function>,
    report_message: v8::Global<v8::Function>,
    script_event: v8::Global<v8::Function>,
    form_state: v8::Global<v8::Function>,
    link_sheet: v8::Global<v8::Function>,
}

/// JS의 `liveFormState()`가 돌려주는 값(핸들은 `NodeKey::pack`).
#[derive(Deserialize, Default)]
struct RawForms {
    values: Vec<(f64, String)>,
    checked: Vec<(f64, bool)>,
    selects: Vec<f64>,
    selected: Vec<(f64, bool)>,
}

/// 추출이 폼 상태를 모으는 데 쓰는 시간 상한(페이지 코드는 돌지 않지만 컨트롤이 아주 많은 문서를 위해 둔다).
const FORM_STATE_WALL: Duration = Duration::from_millis(500);

enum Arg<'a> {
    Num(f64),
    Str(&'a str),
}

/// 문서 로더가 세션에 붙이는 것들(네트워크 환경·페이지 쿠키·파서·모듈 로더). 없는 세션(`from_html`)은 fetch가 실패하고 스크립트를 찾지 않는다.
pub(crate) struct LoadParts {
    pub fetch: Rc<FetchCtx>,
    pub jar: Rc<Jar>,
    pub parser: Rc<RefCell<HtmlParser>>,
    pub loader: Rc<dyn deno_core::ModuleLoader>,
    /// 읽기 하나의 세션 기록과, 이 문서를 시작하면서 받은 문서 번호.
    pub history: Rc<RefCell<HistoryStore>>,
    pub doc_id: u64,
}

// ---- 감시 스레드

struct WdState {
    deadline: Option<Instant>,
    fired: bool,
    quit: bool,
}

struct Watchdog {
    shared: Arc<(Mutex<WdState>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl Watchdog {
    fn spawn(handle: v8::IsolateHandle) -> Watchdog {
        let shared = Arc::new((Mutex::new(WdState { deadline: None, fired: false, quit: false }), Condvar::new()));
        let s2 = shared.clone();
        let join = std::thread::Builder::new()
            .name("tl-watchdog".into())
            .spawn(move || {
                let (m, c) = &*s2;
                let mut g = m.lock().expect("watchdog lock");
                loop {
                    if g.quit {
                        return;
                    }
                    match g.deadline {
                        None => g = c.wait(g).expect("watchdog wait"),
                        Some(d) => {
                            let now = Instant::now();
                            if now >= d {
                                g.fired = true;
                                g.deadline = None;
                                handle.terminate_execution();
                            } else {
                                g = c.wait_timeout(g, d - now).expect("watchdog wait").0;
                            }
                        }
                    }
                }
            })
            .expect("spawn watchdog");
        Watchdog { shared, join: Some(join) }
    }

    fn arm(&self, d: Duration) {
        let (m, c) = &*self.shared;
        let mut g = m.lock().expect("watchdog lock");
        g.deadline = Some(Instant::now() + d);
        g.fired = false;
        c.notify_all();
    }

    /// 감시를 풀고, 그 사이 시한이 지나 실행을 끊었는지 알려 준다.
    fn disarm(&self) -> bool {
        let (m, c) = &*self.shared;
        let mut g = m.lock().expect("watchdog lock");
        g.deadline = None;
        let fired = g.fired;
        g.fired = false;
        c.notify_all();
        fired
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        {
            let (m, c) = &*self.shared;
            m.lock().expect("watchdog lock").quit = true;
            c.notify_all();
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub struct Session {
    rt: JsRuntime,
    entry: Entry,
    handle: v8::IsolateHandle,
    watchdog: Watchdog,
    heap_hit: Arc<AtomicBool>,
    halted: Option<Limit>,
    gc_threshold: usize,
    /// 시작 스냅샷에서 되살려 시작했는가(아니면 JS 소스를 평가해 시작했다).
    from_snapshot: bool,
}

impl Session {
    /// 시작 스냅샷에서 시작한 세션인가.
    pub fn from_snapshot(&self) -> bool {
        self.from_snapshot
    }

    /// 파싱한 문서로 세션을 만든다. 문서는 세션이 소유한다.
    pub fn new(url: &str, doc: Document, cfg: SessionConfig) -> Result<Session, EvalError> {
        Session::with_storage(url, doc, cfg, Rc::new(RefCell::new(StorageStore::default())))
    }

    /// 읽기 하나의 수명 안에서 문서 이동 사이에 Web Storage를 공유해야 할 때 저장소를 밖에서 넘긴다.
    pub fn with_storage(url: &str, doc: Document, cfg: SessionConfig, storage: Rc<RefCell<StorageStore>>) -> Result<Session, EvalError> {
        Session::build(url, doc, cfg, storage, None)
    }

    pub(crate) fn build(url: &str, doc: Document, cfg: SessionConfig, storage: Rc<RefCell<StorageStore>>, load: Option<LoadParts>) -> Result<Session, EvalError> {
        let setup = |m: String| EvalError::Setup(m);
        let url = Url::parse(url).map_err(|e| setup(format!("bad url: {e}")))?;
        if doc.slot_capacity() as u64 >= PACK_SLOTS {
            return Err(setup("document too large for the JS bindings".into()));
        }
        // 이미 만들어진 문서가 세션 한도를 넘으면 만들지 않는다(넘긴 채 시작해 첫 변경에서야 알게 되지 않도록)
        if doc.live_nodes() > cfg.limits.max_nodes {
            return Err(EvalError::Halted(Limit::Nodes));
        }
        if doc.native_bytes() > cfg.limits.max_native_bytes {
            return Err(EvalError::Halted(Limit::Memory));
        }
        // 강제 GC 호출은 V8 플래그(--expose-gc)가 필요하다. V8 초기화 전에 한 번만 켠다(시험 빌드 전용).
        #[cfg(feature = "force-gc")]
        {
            static FLAGS: std::sync::Once = std::sync::Once::new();
            FLAGS.call_once(|| {
                deno_core::v8_set_flags(vec!["tl".into(), "--expose-gc".into()]);
            });
        }
        let clock = if cfg.virtual_time { Clock::virtual_time() } else { Clock::real() };
        let mut state = State::new(doc, url, cfg.limits.clone(), Sched::new(clock), storage);
        // 세션 기록: 로더가 만든 세션은 읽기 하나의 기록을 이어받고(문서 번호도 로더가 정했다), 그 밖은 이 문서 하나뿐인 새 기록이다
        match &load {
            Some(l) => {
                state.history = l.history.clone();
                state.doc_id = l.doc_id;
            }
            None => {
                let u = state.url.as_str().to_owned();
                state.doc_id = state.history.borrow_mut().begin(HistKind::Initial, &u);
            }
        }
        let mut params = v8::CreateParams::default();
        if let Some(max) = cfg.limits.max_heap_bytes {
            params = params.heap_limits(0, max);
        }
        let module_loader = load.as_ref().map(|l| l.loader.clone());
        // 시작 스냅샷: 설정이나 프로세스 기본으로 받은 것이 이 프로세스와 지문이 맞을 때만 쓴다
        let snapshot = cfg.snapshot.or_else(|| DEFAULT_SNAPSHOT.get().copied()).filter(|s| s.fingerprint == startup_snapshot_fingerprint());
        let mut rt = JsRuntime::new(RuntimeOptions {
            extensions: vec![extension(state, snapshot.is_none())],
            create_params: Some(params),
            module_loader,
            startup_snapshot: snapshot.map(|s| s.data),
            ..Default::default()
        });
        let handle = rt.v8_isolate().thread_safe_handle();
        {
            let os = rt.op_state();
            let mut os = os.borrow_mut();
            let s = os.borrow_mut::<State>();
            s.isolate = Some(handle.clone());
            if let Some(l) = load {
                s.fetch = Some(l.fetch);
                s.jar = Some(l.jar);
                s.parser = Some(l.parser);
                s.script_hook = true;
            }
        }
        let heap_hit = Arc::new(AtomicBool::new(false));
        {
            let (flag, h) = (heap_hit.clone(), handle.clone());
            // V8이 힙 한도에서 프로세스를 끝내지 않도록 한도를 조금 올려 주고, 실행을 끊는다
            rt.add_near_heap_limit_callback(move |current, _initial| {
                flag.store(true, Ordering::SeqCst);
                h.terminate_execution();
                current + 32 * 1024 * 1024
            });
        }
        let entry = Session::take_entry(&mut rt).map_err(setup)?;
        let watchdog = Watchdog::spawn(handle.clone());
        Ok(Session { rt, entry, handle, watchdog, heap_hit, halted: None, gc_threshold: 20_000, from_snapshot: snapshot.is_some() })
    }

    /// HTML 문자열을 파싱해 세션을 만든다(스크립트는 실행하지 않는다).
    /// 세션 한도를 파서에도 적용하고, 한도로 멈춘 파싱은 일부만 담긴 문서로 세션을 만들지 않고 오류로 알린다
    /// (노드·바이트 한도는 `EvalError::Halted`, 중첩·속성 한도는 `EvalError::Setup`).
    pub fn from_html(url: &str, html: &str, cfg: SessionConfig) -> Result<Session, EvalError> {
        let opts = ParseOptions { max_nodes: cfg.limits.max_nodes, max_native_bytes: cfg.limits.max_native_bytes, ..ParseOptions::default() };
        let parsed = parse_html_with(html, &opts);
        match parsed.stopped {
            None => {}
            Some(StopReason::TooManyNodes) => return Err(EvalError::Halted(Limit::Nodes)),
            Some(StopReason::TooMuchData) => return Err(EvalError::Halted(Limit::Memory)),
            Some(other) => return Err(EvalError::Setup(format!("document parsing stopped: {other:?}"))),
        }
        Session::new(url, parsed.document, cfg)
    }

    fn take_entry(rt: &mut JsRuntime) -> Result<Entry, String> {
        let obj = rt
            .execute_script("tl:entry", "(() => { const e = globalThis.__tl_entry; delete globalThis.__tl_entry; e.init(); return e; })()")
            .map_err(|e| format!("environment bootstrap failed: {e}"))?;
        deno_core::scope!(scope, rt);
        let local = v8::Local::new(scope, obj);
        let obj: v8::Local<v8::Object> = local.try_into().map_err(|_| "entry point missing".to_string())?;
        let get = |name: &str| -> Result<v8::Global<v8::Function>, String> {
            let key = v8::String::new(scope, name).ok_or("string")?;
            let v = obj.get(scope, key.into()).ok_or_else(|| format!("entry.{name} missing"))?;
            let f: v8::Local<v8::Function> = v.try_into().map_err(|_| format!("entry.{name} is not a function"))?;
            Ok(v8::Global::new(scope, f))
        };
        Ok(Entry {
            timer_fire: get("timerFire")?,
            task_run: get("taskRun")?,
            regroup: get("regroup")?,
            live: get("live")?,
            stats: get("stats")?,
            lifecycle: get("lifecycle")?,
            exec_script: get("execScript")?,
            report_message: get("reportMessage")?,
            script_event: get("scriptEvent")?,
            form_state: get("formState")?,
            link_sheet: get("linkSheet")?,
        })
    }

    // ---- 상태 조회

    pub(crate) fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let os = self.rt.op_state();
        let mut os = os.borrow_mut();
        f(os.borrow_mut::<State>())
    }

    /// 문서를 읽는다(시험·추출 연결용). JS 실행 중이 아닐 때만 부른다.
    pub fn with_doc<R>(&self, f: impl FnOnce(&Document) -> R) -> R {
        self.with_state(|s| f(&s.doc))
    }

    pub fn live_nodes(&self) -> usize {
        self.with_state(|s| s.doc.live_nodes())
    }

    pub fn url(&self) -> String {
        self.with_state(|s| s.url.as_str().to_owned())
    }

    pub fn console(&self) -> Vec<ConsoleEntry> {
        self.with_state(|s| s.console.clone())
    }

    pub fn script_errors(&self) -> Vec<ScriptError> {
        self.with_state(|s| s.errors.clone())
    }

    /// 문서를 떠나는 이동 요청을 꺼낸다(4단계의 로더가 처리한다).
    pub fn take_navigation(&mut self) -> Option<NavRequest> {
        self.with_state(|s| s.navigation.take())
    }

    pub fn pending_timers(&self) -> usize {
        self.with_state(|s| s.sched.pending_timers())
    }

    /// 타이머 힙에 든 항목 수(지운 타이머의 치우지 않은 항목 포함). 지운 타이머가 쌓이지 않는지 확인하는 용도다.
    pub fn timer_queue_len(&self) -> usize {
        self.with_state(|s| s.sched.queue_len())
    }

    /// 문서가 쥔 글자·주석·속성 바이트의 합(`Limits::max_native_bytes`가 세는 값).
    pub fn native_bytes(&self) -> usize {
        self.with_state(|s| s.doc.native_bytes())
    }

    /// 지금까지 쓴 작업량(`Limits::max_work`가 세는 값).
    pub fn work_used(&self) -> u64 {
        self.with_state(|s| s.work_used)
    }

    pub fn now_ms(&self) -> f64 {
        self.with_state(|s| s.sched.clock.now_us() as f64 / 1000.0)
    }

    /// V8 힙 사용량(바이트)과 힙 한도.
    pub fn heap_used(&mut self) -> usize {
        self.rt.v8_isolate().get_heap_statistics().used_heap_size()
    }

    /// V8이 OS에서 잡아 둔 힙 전체 크기(바이트). 사용량(`heap_used`)과의 차이가 회수되지 않은 여유분이다.
    pub fn heap_total(&mut self) -> usize {
        self.rt.v8_isolate().get_heap_statistics().total_heap_size()
    }

    pub fn halted(&self) -> Option<Limit> {
        self.halted
    }

    // ---- 한도·감시

    fn tripped(&self) -> Option<Limit> {
        if self.heap_hit.load(Ordering::SeqCst) {
            return Some(Limit::Heap);
        }
        self.with_state(|s| s.tripped)
    }

    /// V8 밖(파서가 스크립트를 준비하는 중)에서 한도에 닿았을 때 세션을 멈춘 상태로 표시한다.
    pub(crate) fn absorb_trip(&mut self) {
        self.settle_trip();
    }

    /// 한도에 닿았으면 끊긴 실행을 되돌리고 세션을 멈춘 상태로 표시한다.
    fn settle_trip(&mut self) -> Option<Limit> {
        if self.halted.is_none() {
            if let Some(l) = self.tripped() {
                self.halted = Some(l);
            }
        }
        if self.halted.is_some() {
            self.handle.cancel_terminate_execution();
        }
        self.halted
    }

    fn guarded<R>(&mut self, f: impl FnOnce(&mut Session) -> R) -> R {
        let wall = self.with_state(|s| s.limits.sync_wall);
        self.guarded_for(wall, f)
    }

    /// `guarded`에 이번 실행의 시간 상한을 직접 준다. 이벤트 루프는 동기 상한과 남은 settle 시간 중 작은 쪽을 준다.
    fn guarded_for<R>(&mut self, wall: Option<Duration>, f: impl FnOnce(&mut Session) -> R) -> R {
        // 관찰자 알림 횟수는 실행 하나(스크립트·task·checkpoint)마다 센다: eval이 여러 번이어도 쌓이지 않는다
        self.with_state(|s| s.observer_rounds = 0);
        if let Some(d) = wall {
            self.watchdog.arm(d);
        }
        let r = f(self);
        if wall.is_some() && self.watchdog.disarm() {
            self.with_state(|s| s.trip(Limit::Wall));
        }
        self.settle_trip();
        r
    }

    fn checkpoint(&mut self) {
        self.rt.v8_isolate().perform_microtask_checkpoint();
    }

    fn call(&mut self, f: &v8::Global<v8::Function>, args: &[Arg]) -> Option<f64> {
        let f = f.clone();
        deno_core::scope!(scope, &mut self.rt);
        let func = v8::Local::new(scope, f);
        let recv: v8::Local<v8::Value> = v8::undefined(scope).into();
        let argv: Vec<v8::Local<v8::Value>> = args
            .iter()
            .map(|a| match a {
                Arg::Num(n) => v8::Number::new(scope, *n).into(),
                Arg::Str(s) => v8::String::new(scope, s).expect("string").into(),
            })
            .collect();
        let r = func.call(scope, recv, &argv)?;
        r.number_value(scope)
    }

    // ---- 스크립트 실행

    /// 동기 실행 한 번(스크립트·task)의 시간 상한을 바꾼다. helper가 남은 읽기 시간으로 상한을 조여 갈 때 쓴다.
    pub fn set_sync_wall(&mut self, wall: Option<Duration>) {
        self.with_state(|s| s.limits.sync_wall = wall);
    }

    /// 시간 상한을 이번 호출에만 적용해 실행하는 시험·통합용 진입점이다. 오래 도는 스크립트와 끝없는 Promise 연쇄는
    /// `wall` 안에 `EvalError::Halted(Limit::Wall)`로 끝나고, 이후 세션은 멈춘 상태다(성공으로 위장하지 않는다).
    pub fn eval_with_wall(&mut self, name: &str, source: &str, wall: Duration) -> Result<String, EvalError> {
        let before = self.with_state(|s| s.limits.sync_wall.replace(wall));
        let r = self.eval(name, source);
        self.with_state(|s| s.limits.sync_wall = before);
        r
    }

    /// 고전 스크립트를 실행하고 결과를 문자열로 돌려준다. 끝난 뒤 microtask checkpoint까지 한다.
    pub fn eval(&mut self, name: &str, source: &str) -> Result<String, EvalError> {
        if let Some(l) = self.halted {
            return Err(EvalError::Halted(l));
        }
        let name: String = name.to_owned();
        let src = source.to_owned();
        let res = self.guarded(|s| {
            let r = s.rt.execute_script(name, src);
            let out = match r {
                Ok(g) => {
                    deno_core::scope!(scope, &mut s.rt);
                    let v = v8::Local::new(scope, g);
                    Ok(v.to_rust_string_lossy(scope))
                }
                Err(e) => Err(e.to_string()),
            };
            s.checkpoint();
            out
        });
        if let Some(l) = self.halted {
            return Err(EvalError::Halted(l));
        }
        res.map_err(EvalError::Script)
    }

    /// 문서 수명 주기 단계("interactive": DOMContentLoaded, "complete": load)를 알린다.
    pub fn lifecycle(&mut self, step: &str) -> Result<(), EvalError> {
        if let Some(l) = self.halted {
            return Err(EvalError::Halted(l));
        }
        let f = self.entry.lifecycle.clone();
        // 두 이벤트(readystatechange, 그다음 DOMContentLoaded 또는 load)를 따로 보낸다: 각각 끝나면 microtask checkpoint를 해서
        // 앞 이벤트의 리스너가 만든 Promise 작업이 다음 이벤트보다 먼저 돈다
        for phase in [0.0, 1.0] {
            if self.halted.is_some() {
                break;
            }
            self.guarded(|s| {
                s.call(&f, &[Arg::Str(step), Arg::Num(phase)]);
                s.checkpoint();
            });
        }
        self.halted.map_or(Ok(()), |l| Err(EvalError::Halted(l)))
    }

    /// microtask를 비운다(Promise 연쇄·MutationObserver 알림).
    pub fn run_microtasks(&mut self) -> Result<(), EvalError> {
        if let Some(l) = self.halted {
            return Err(EvalError::Halted(l));
        }
        self.guarded(|s| s.checkpoint());
        self.halted.map_or(Ok(()), |l| Err(EvalError::Halted(l)))
    }

    // ---- 이벤트 루프

    /// task 하나(또는 checkpoint)에 줄 시간 상한: 동기 상한과 settle 기한까지 남은 시간 중 작은 쪽.
    /// 가상 시계는 실행하는 동안 가지 않으므로 남은 시간이 실제 시간과 무관하다: 동기 상한만 쓴다.
    fn task_wall(&self, deadline: u64) -> Option<Duration> {
        let (sync, virt, now) = self.with_state(|s| (s.limits.sync_wall, s.sched.clock.is_virtual(), s.sched.clock.now_us()));
        if virt {
            return sync;
        }
        let left = Duration::from_micros(deadline.saturating_sub(now).max(1));
        Some(sync.map_or(left, |w| w.min(left)))
    }

    /// `settle`(세션 시계) 동안 task를 실행한다. 기한 안에 도래하지 않는 타이머는 기다리지 않고 남긴다.
    /// 끝없는 `setInterval`·해결되지 않는 Promise는 기한을 늘리지 못한다. 한도(task 수·노드·타이머·힙·동기 실행 시간)에 닿으면 멈춘다.
    pub async fn run_loop(&mut self, settle: Duration) -> LoopReport {
        let start = self.with_state(|s| s.sched.clock.now_us());
        let deadline = start + settle.as_micros() as u64;
        let mut tasks = 0u64;
        let end = loop {
            if let Some(l) = self.halted {
                break LoopEnd::Halted(l);
            }
            let wall = self.task_wall(deadline);
            self.guarded_for(wall, |s| s.checkpoint());
            if let Some(l) = self.halted {
                break LoopEnd::Halted(l);
            }
            let next = self.with_state(|s| s.sched.peek());
            let Some((at, task)) = next else { break LoopEnd::Idle };
            let now = self.with_state(|s| s.sched.clock.now_us());
            // 이미 도래한 task도 기한이 지났으면 시작하지 않는다(앞선 task가 기한을 넘겨 도는 동안 쌓인 것들)
            if at.max(now) > deadline {
                self.with_state(|s| s.sched.clock.jump_to(deadline));
                break LoopEnd::Deadline;
            }
            if at > now {
                if self.with_state(|s| s.sched.clock.is_virtual()) {
                    self.with_state(|s| s.sched.clock.jump_to(at));
                } else {
                    tokio::time::sleep(Duration::from_micros(at - now)).await;
                    // 늦게 깨어나 기한을 넘겼으면 이 타이머는 시작하지 않고 큐에 남긴다(남은 시간 1µs로 돌리면 감시자가 영구 실패로 만든다)
                    if self.with_state(|s| s.sched.clock.now_us()) > deadline {
                        break LoopEnd::Deadline;
                    }
                }
            }
            if !self.run_task(task, deadline) {
                break LoopEnd::Halted(Limit::Tasks);
            }
            tasks += 1;
        };
        let (pending, now) = self.with_state(|s| (s.sched.pending_timers(), s.sched.clock.now_us()));
        LoopReport { end, tasks, pending_timers: pending, elapsed_us: now - start }
    }

    /// `peek`로 본 task를 꺼내 실행한다(task 수 확인, 실행과 microtask checkpoint, 주기 타이머 재설정, 노드가 많이 늘었으면 회수).
    /// task 수 한도에 닿아 세션이 멈췄으면 false.
    fn run_task(&mut self, task: Task, deadline: u64) -> bool {
        let over = self.with_state(|s| {
            s.tasks_run += 1;
            s.tasks_run > s.limits.max_tasks
        });
        if over {
            self.with_state(|s| s.trip(Limit::Tasks));
            self.settle_trip();
            return false;
        }
        self.with_state(|s| {
            let epoch = s.doc.epoch();
            s.sched.take_at(task, epoch);
        });
        let (f, arg, rearm) = match task {
            Task::Timer { id } => (self.entry.timer_fire.clone(), id, Some(id)),
            Task::Posted { id } => (self.entry.task_run.clone(), id, None),
        };
        // 이 task의 시간 상한은 동기 상한과 남은 settle 시간 중 작은 쪽이다(sleep으로 흐른 시간은 이미 반영된 시계로 계산한다)
        let wall = self.task_wall(deadline);
        self.guarded_for(wall, |s| {
            s.call(&f, &[Arg::Num(arg as f64)]);
            s.checkpoint();
        });
        self.with_state(|s| {
            if let Some(id) = rearm {
                s.sched.rearm_interval(id);
            }
            s.sched.finish_task();
        });
        if self.live_nodes() > self.gc_threshold && self.halted.is_none() {
            let st = self.collect();
            self.gc_threshold = (st.live_nodes * 2).max(20_000);
        }
        true
    }

    // ---- 문서 로더가 쓰는 조각(같은 크레이트의 `load.rs`)

    /// 로더가 남기는 진단(스크립트 가져오기 실패 등)을 콘솔에 적는다. 페이지의 console와 같은 크기 한도를 쓴다.
    pub(crate) fn console_note(&self, level: &str, text: &str) {
        self.with_state(|s| s.console_note(level, text));
    }

    pub(crate) fn clock_now_us(&self) -> u64 {
        self.with_state(|s| s.sched.clock.now_us())
    }

    pub(crate) fn clock_is_virtual(&self) -> bool {
        self.with_state(|s| s.sched.clock.is_virtual())
    }

    pub(crate) fn clock_jump_to(&self, us: u64) {
        self.with_state(|s| s.sched.clock.jump_to(us));
    }

    /// 가장 먼저 실행할 task의 시각(마이크로초). 없으면 None.
    pub(crate) fn next_task_time(&self) -> Option<u64> {
        self.with_state(|s| s.sched.peek().map(|(at, _)| at))
    }

    /// 한 번만 도는 타이머 중 가장 이른 도래 시각(주기 타이머 제외).
    pub(crate) fn next_oneshot_time(&self) -> Option<u64> {
        self.with_state(|s| s.sched.next_oneshot_due())
    }

    /// 페이지 스크립트가 낸 fetch·XHR 가운데 `hold_us`보다 어린(시작한 지 그만큼이 안 된) 요청이 있으면, 가장 늦게까지 붙드는 시각(시작 + `hold_us`).
    /// 오래된 요청은 붙들지 않는다: 요청 하나가 느려도 settle을 `hold_us`보다 길게 늘리지 못한다.
    pub(crate) fn page_request_hold_until(&self, hold_us: u64) -> Option<u64> {
        self.with_state(|s| {
            let now = s.sched.clock.now_us();
            s.page_flights.values().map(|&start| start.saturating_add(hold_us)).filter(|&until| until > now).max()
        })
    }

    /// 나가 있는, 문서와 같은 origin으로 가는 페이지 fetch·XHR의 수.
    pub(crate) fn page_flight_count(&self) -> usize {
        self.with_state(|s| s.page_flights.len())
    }

    /// 지금 도래한 task 하나를 실행한다. 없으면 `Some(false)`, 실행했으면 `Some(true)`, task 수 한도로 멈췄으면 None.
    pub(crate) fn run_due_task(&mut self, deadline: u64) -> Option<bool> {
        let now = self.clock_now_us();
        let next = self.with_state(|s| s.sched.peek());
        match next {
            Some((at, task)) if at <= now => self.run_task(task, deadline).then_some(true),
            _ => Some(false),
        }
    }

    /// 드레인: JS가 만든(동적 삽입) 스크립트 준비 결과와 이동 요청의 유무.
    pub(crate) fn take_script_jobs(&mut self) -> Vec<crate::script::ScriptJob> {
        self.with_state(|s| std::mem::take(&mut s.script_jobs))
    }

    pub(crate) fn has_work_hint(&self) -> bool {
        self.with_state(|s| s.navigation.is_some() || !s.script_jobs.is_empty() || !s.script_queue.is_empty())
    }

    /// 파서 문서와 세션 문서를 맞바꾼다(파서를 부르는 동안만 진짜 문서가 파서에 있어야 한다).
    pub(crate) fn swap_parser_doc(&mut self) {
        self.with_state(|s| {
            if let Some(p) = s.parser.clone() {
                crate::ops::swap_parser_doc(s, &p);
            }
        });
    }

    pub(crate) fn doc_url(&self) -> Url {
        self.with_state(|s| s.url.clone())
    }

    pub(crate) fn set_write_ok(&self, v: bool) {
        self.with_state(|s| s.write_ok = v);
    }

    /// V8 이벤트 루프를 한 번 민다: 끝난 비동기 op(fetch·XHR)의 약속을 풀고, 동적 import·모듈 평가를 진행한다.
    /// 처리하지 못한 약속 거부 등의 오류는 `Ready(Err)`로 오며 세션을 망가뜨리지 않는다(호출자가 기록하고 계속한다).
    pub(crate) fn poll_events(&mut self, cx: &mut Context<'_>, deadline: u64) -> Poll<Result<(), String>> {
        if self.halted.is_some() {
            return Poll::Ready(Ok(()));
        }
        let wall = self.task_wall(deadline);
        let r = self.guarded_for(wall, |s| s.rt.poll_event_loop(cx, PollEventLoopOptions::default()));
        match r {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(e)) => Poll::Ready(Err(e.to_string())),
            Poll::Pending => Poll::Pending,
        }
    }

    /// 고전 스크립트를 실행한다(`<script>` 요소·로더가 가져온 스크립트). 오류는 창의 `error` 이벤트로 보고하고 읽기는 계속한다.
    /// `external`이면 끝난 뒤 요소에 `load` 이벤트를 보낸다. `write_ok`는 파서 삽입 지점이 열려 있는 동안만 참이다.
    pub(crate) fn exec_script(&mut self, key: Option<NodeKey>, text: &str, url: &str, external: bool, write_ok: bool, deadline: u64) {
        if self.halted.is_some() {
            return;
        }
        let f = self.entry.exec_script.clone();
        let h = key.map_or(-1.0, |k| k.pack());
        self.set_write_ok(write_ok);
        let wall = self.task_wall(deadline);
        self.guarded_for(wall, |s| {
            s.call(&f, &[Arg::Num(h), Arg::Str(text), Arg::Str(url), Arg::Num(if external { 1.0 } else { 0.0 })]);
            s.checkpoint();
        });
        self.set_write_ok(false);
    }

    /// 요소에 `load`·`error` 이벤트를 보낸다(스크립트 가져오기 결과).
    pub(crate) fn script_event(&mut self, key: NodeKey, ty: &str, deadline: u64) {
        if self.halted.is_some() {
            return;
        }
        let f = self.entry.script_event.clone();
        let wall = self.task_wall(deadline);
        self.guarded_for(wall, |s| {
            s.call(&f, &[Arg::Num(key.pack()), Arg::Str(ty)]);
            s.checkpoint();
        });
    }

    /// `<link rel=stylesheet>`의 결과를 문서의 시트 목록에 올리고 요소에 `load`·`error`를 보낸다(`code`는 `style::SheetBody::code`).
    pub(crate) fn link_sheet(&mut self, key: NodeKey, code: f64, rules: &str, href: &str, deadline: u64) {
        if self.halted.is_some() {
            return;
        }
        let f = self.entry.link_sheet.clone();
        let wall = self.task_wall(deadline);
        self.guarded_for(wall, |s| {
            s.call(&f, &[Arg::Num(key.pack()), Arg::Num(code), Arg::Str(rules), Arg::Str(href)]);
            s.checkpoint();
        });
    }

    /// 실행하지 못한 오류(모듈 로딩 실패 등)를 창의 `error` 이벤트로 보고한다.
    pub(crate) fn report_message(&mut self, msg: &str, deadline: u64) {
        if self.halted.is_some() {
            return;
        }
        let f = self.entry.report_message.clone();
        let wall = self.task_wall(deadline);
        self.guarded_for(wall, |s| {
            s.call(&f, &[Arg::Str(msg)]);
            s.checkpoint();
        });
    }

    pub(crate) fn checkpoint_guarded(&mut self, deadline: u64) {
        if self.halted.is_some() {
            return;
        }
        let wall = self.task_wall(deadline);
        self.guarded_for(wall, |s| s.checkpoint());
    }

    /// 수명 주기 한 단계의 이벤트 하나(0은 readystatechange, 1은 DOMContentLoaded 또는 load)를 보낸다.
    pub(crate) fn lifecycle_phase(&mut self, step: &str, phase: u8, deadline: u64) {
        if self.halted.is_some() {
            return;
        }
        let f = self.entry.lifecycle.clone();
        let wall = self.task_wall(deadline);
        self.guarded_for(wall, |s| {
            s.call(&f, &[Arg::Str(step), Arg::Num(phase as f64)]);
            s.checkpoint();
        });
    }

    /// 모듈 소스에서 정적 import 요청의 (specifier, `type` 속성) 목록을 읽는다(컴파일만 하고 연결·실행하지 않는다).
    /// `with { type: "json" }`의 `type` 값이 모듈 종류를 정하므로(HTML "module type from module request") 가져오기 전에 알아야 한다.
    pub(crate) fn module_requests(&mut self, specifier: &str, code: &str) -> Result<Vec<(String, Option<String>)>, String> {
        deno_core::scope!(scope, &mut self.rt);
        let src = v8::String::new(scope, code).ok_or_else(|| "the module source is too large".to_string())?;
        let name = v8::String::new(scope, specifier).ok_or_else(|| "bad module name".to_string())?;
        let origin = v8::ScriptOrigin::new(scope, name.into(), 0, 0, false, -1, None, false, false, true, None);
        let mut source = v8::script_compiler::Source::new(src, Some(&origin));
        v8::tc_scope!(let tc, scope);
        let Some(module) = v8::script_compiler::compile_module(tc, &mut source) else {
            let msg = tc.exception().map(|e| e.to_rust_string_lossy(tc)).unwrap_or_else(|| "syntax error".into());
            return Err(msg);
        };
        let reqs = module.get_module_requests();
        let mut out = Vec::new();
        for i in 0..reqs.length() {
            let Some(item) = reqs.get(tc, i) else { continue };
            let Ok(req) = v8::Local::<v8::ModuleRequest>::try_from(item) else { continue };
            // 가져오기 속성은 (키, 값, 소스 위치) 세 칸씩 들어 있다
            let attrs = req.get_import_attributes();
            let mut ty = None;
            for j in (0..attrs.length()).step_by(3) {
                let (Some(k), Some(v)) = (attrs.get(tc, j), attrs.get(tc, j + 1)) else { continue };
                let (Ok(k), Ok(v)) = (v8::Local::<v8::String>::try_from(k), v8::Local::<v8::String>::try_from(v)) else { continue };
                if k.to_rust_string_lossy(tc) == "type" {
                    ty = Some(v.to_rust_string_lossy(tc));
                }
            }
            out.push((req.get_specifier().to_rust_string_lossy(tc), ty));
        }
        Ok(out)
    }

    /// 모듈 그래프를 연결한다(`TlLoader`가 캐시에서 소스를 준다). 성공하면 모듈 id.
    pub(crate) fn load_module(&mut self, url: &Url) -> Result<deno_core::ModuleId, String> {
        use std::future::Future;
        let fut = self.rt.load_side_es_module(url);
        let mut fut = std::pin::pin!(fut);
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        for _ in 0..10_000 {
            if let Poll::Ready(r) = fut.as_mut().poll(&mut cx) {
                return r.map_err(|e| e.to_string());
            }
        }
        Err("the module graph did not finish loading".into())
    }

    /// 연결된 모듈을 평가한다. 돌려주는 future는 평가가 끝나면(최상위 await 포함) 풀린다.
    pub(crate) fn eval_module(&mut self, id: deno_core::ModuleId, deadline: u64) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), deno_core::error::CoreError>>>> {
        let wall = self.task_wall(deadline);
        let fut = self.guarded_for(wall, |s| {
            let f = s.rt.mod_evaluate(id);
            s.checkpoint();
            f
        });
        Box::pin(fut)
    }

    // ---- 안전 지점

    fn gc(&mut self) {
        let iso = self.rt.v8_isolate();
        iso.clear_kept_objects();
        #[cfg(feature = "force-gc")]
        iso.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
        #[cfg(not(feature = "force-gc"))]
        iso.low_memory_notification();
        iso.clear_kept_objects();
    }

    /// 안전 지점의 회수(설계 3.2 (f)): 그룹 재구성 -> V8 GC -> 살아 있는 분리 wrapper를 루트로 arena `sweep`.
    /// microtask나 task 사이에서만 부른다. GC 콜백 안에서는 DOM을 건드리지 않는다.
    pub fn collect(&mut self) -> CollectStats {
        if self.halted.is_some() {
            return CollectStats::default();
        }
        let (regroup, live) = (self.entry.regroup.clone(), self.entry.live.clone());
        self.guarded(|s| {
            s.call(&regroup, &[]);
        });
        self.gc();
        self.guarded(|s| {
            s.call(&live, &[]);
        });
        self.rt.v8_isolate().clear_kept_objects();
        self.with_state(|s| {
            let roots: Vec<_> = s.live.iter().filter_map(|&h| s.doc.key_from_packed(h)).collect();
            let st = s.doc.sweep(&roots);
            CollectStats { freed: st.freed, live_nodes: st.live, detached_roots: roots.len() }
        })
    }

    /// 강제 GC(시험 전용: `force-gc` 기능). WeakRef를 읽은 작업이 끝난 뒤에 불러야 대상이 치워진다.
    #[cfg(feature = "force-gc")]
    pub fn force_gc(&mut self) {
        self.gc();
    }

    /// 스크립트가 정한 폼 컨트롤 상태(값·checkedness·selectedness). 문서 모델에는 속성(기본값)만 있으므로 스냅샷이 이것을 함께 본다.
    /// 세션이 한도로 멈췄거나 모으는 데 실패하면 빈 표를 돌려준다(그때 스냅샷은 속성을 따른다).
    pub fn live_forms(&mut self) -> tabripple_read_model::extract::LiveForms {
        let mut out = tabripple_read_model::extract::LiveForms::default();
        if self.halted.is_some() {
            return out;
        }
        let f = self.entry.form_state.clone();
        let raw = self.guarded_for(Some(FORM_STATE_WALL), |s| {
            deno_core::scope!(scope, &mut s.rt);
            let func = v8::Local::new(scope, f);
            let recv: v8::Local<v8::Value> = v8::undefined(scope).into();
            func.call(scope, recv, &[]).and_then(|v| serde_v8::from_v8::<RawForms>(scope, v).ok())
        });
        let Some(raw) = raw else { return out };
        self.with_state(|s| {
            for (h, v) in raw.values {
                if let Some(k) = s.key(h) {
                    out.values.insert(k, v);
                }
            }
            for (h, v) in raw.checked {
                if let Some(k) = s.key(h) {
                    out.checked.insert(k, v);
                }
            }
            out.selects.extend(raw.selects.into_iter().filter_map(|h| s.key(h)));
            for (h, v) in raw.selected {
                if let Some(k) = s.key(h) {
                    out.selected.insert(k, v);
                }
            }
        });
        out
    }

    pub fn js_stats(&mut self) -> JsStats {
        let f = self.entry.stats.clone();
        deno_core::scope!(scope, &mut self.rt);
        let func = v8::Local::new(scope, f);
        let recv: v8::Local<v8::Value> = v8::undefined(scope).into();
        match func.call(scope, recv, &[]) {
            Some(v) => serde_v8::from_v8::<JsStats>(scope, v).unwrap_or_default(),
            None => JsStats::default(),
        }
    }
}
