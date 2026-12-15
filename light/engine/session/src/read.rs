//! 읽기 한 번의 수명: 문서 요청 → 스크립트를 실행하며 파싱 → 준비 완료 이벤트 → 제한된 settle → 추출 → 폐기.
//!
//! 공개 경계(설계 3.1): `read(ReadJob, FetchPort, ReadConfig) -> ReadOutput`. JSON 계약(`ReadParams`)과 오류 종류 변환은 helper에 남는다.
//! 읽기를 실패시키는 것은 주 문서 탐색 실패, 중개자 통로의 무결성 위반, 시간·메모리 한도, 이동 반복 한도, 파싱 한도뿐이다.
//! 차단된 하위 자원과 거절된 페이지 fetch·XHR은 그 요청만 실패하고 읽기는 계속된다(설계 3.3의 2026-11-17 정정).
//!
//! 문서 이동(`location`·meta refresh)은 이전 문서의 task·모듈·wrapper 세대를 `Loader`째 버리고 같은 읽기의 남은 시간으로 새 문서를 시작한다.
//! Web Storage와 페이지 쿠키 항아리는 이동 사이에서 이어지고(읽기 하나의 수명), 읽기가 끝나면 모두 버려진다.
use crate::fetchcore::{mime_essence, Credentials, Dest, FetchCtx, FetchFail, FetchSpec, Initiator, Mode, ReferrerPolicy, RedirectMode};
use crate::load::{DriveEnd, Loader, Until};
use crate::net::{FetchPort, Net, NetLimits};
use crate::session::{LoopEnd, Session, SessionConfig};
use crate::state::{ConsoleEntry, HistKind, HistoryStore, Limit, NavRequest, PostBody, ScriptError, StorageStore};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tabripple_cookie_state::Jar;
use tabripple_read_model::decode::decode_html;
use tabripple_read_model::extract::{document_title, extract_links, extract_snapshot_live, extract_text, shell_hints, LinkLimits, LinkResult, LiveForms, ShellHints, Snapshot, SnapshotOptions, TextResult};
use url::Url;

/// 스크립트·meta refresh에 의한 문서 이동의 상한(설계 3.3의 제안값. HTTP 리다이렉트의 20회와 별개다).
pub const MAX_CLIENT_NAVIGATIONS: u32 = 10;

#[derive(Clone, Debug)]
pub struct ReadJob {
    pub url: Url,
    /// 문서를 가져와 load 이벤트까지 걸리는 시간의 상한.
    pub timeout: Duration,
    /// load 뒤 스크립트가 잠잠해지기를 기다리는 최대 시간.
    pub settle: Duration,
}

#[derive(Clone)]
pub struct ReadConfig {
    pub session: SessionConfig,
    pub net: NetLimits,
    pub max_navigations: u32,
}

impl Default for ReadConfig {
    fn default() -> Self {
        ReadConfig { session: SessionConfig::default(), net: NetLimits::default(), max_navigations: MAX_CLIENT_NAVIGATIONS }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadError {
    /// 주 문서를 가져오지 못했다(주소 검사·연결·시간 초과·CORS 아닌 탐색 실패).
    Navigation(String),
    /// 중개자 통로가 깨졌다(프로토콜 위반·끊김).
    Channel(String),
    /// HTML·텍스트가 아닌 응답.
    NotReadable { content_type: String },
    /// 세션 한도에 닿아 멈췄다(시간·메모리·노드·task 등).
    Halted(Limit),
    /// 문서 파싱을 한도로 끊었다(중첩·속성 등).
    Parse(String),
    /// 스크립트·meta refresh에 의한 이동이 상한을 넘었다.
    TooManyNavigations(u32),
    Setup(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Navigation(m) | ReadError::Channel(m) | ReadError::Parse(m) | ReadError::Setup(m) => f.write_str(m),
            ReadError::NotReadable { content_type } => write!(f, "not a readable page: content type {content_type}"),
            ReadError::Halted(l) => write!(f, "the page stopped at a resource limit ({l:?})"),
            ReadError::TooManyNavigations(n) => write!(f, "the page navigated more than {n} times"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Completion {
    /// load 이벤트가 나갔는가. 기한 안에 load에 이르지 못한 문서는 `ReadError::Navigation`으로 끝나므로 성공한 읽기에서는 늘 true다.
    pub load_fired: bool,
    /// settle이 끝난 이유.
    pub settle_end: Option<LoopEnd>,
    /// 스크립트·meta refresh로 이동한 횟수.
    pub navigations: u32,
    /// 중개자에 보낸 요청 수와 받은 본문 바이트.
    pub requests: u32,
    pub response_bytes: u64,
    /// 읽기가 끝났을 때 아직 돌아오지 않았거나 차례를 기다리던 요청 수.
    pub pending_requests: u32,
    /// 읽기를 시작해 마지막 문서의 load 단계가 끝날 때까지 걸린 시간(ms). 나머지는 settle이다.
    pub load_done_ms: u64,
}

/// 읽기가 끝난 문서. 추출은 문서가 살아 있는 동안 `extract`로 한다. 버리면 V8과 문서가 폐기된다.
pub struct ReadOutput {
    pub requested_url: Url,
    /// 마지막 문서의 현재 주소(`history.pushState`로 바뀐 주소 포함).
    pub url: Url,
    /// 마지막 주 문서 응답의 상태 코드.
    pub status: u16,
    pub content_type: String,
    pub completion: Completion,
    session: Session,
}

#[derive(Clone, Debug)]
pub struct ExtractOptions {
    pub max_chars: usize,
    pub snapshot: bool,
    pub snapshot_max_bytes: usize,
}

pub struct Extracted {
    pub title: String,
    pub text: TextResult,
    pub links: LinkResult,
    pub snapshot: Option<Snapshot>,
    pub hints: ShellHints,
}

impl ReadOutput {
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// 읽기가 끝난 문서에서 스크립트를 더 실행해 볼 때(시험·진단) 쓴다.
    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    pub fn console(&self) -> Vec<ConsoleEntry> {
        self.session.console()
    }

    pub fn script_errors(&self) -> Vec<ScriptError> {
        self.session.script_errors()
    }

    /// 추출한다. 스냅샷은 문서 속성이 아니라 스크립트가 정한 폼 상태(입력 값·체크·선택)를 따르므로, 그 상태를 세션에서 먼저 모은다.
    pub fn extract(&mut self, opts: &ExtractOptions) -> Extracted {
        let url = self.url.clone();
        let live = if opts.snapshot { self.session.live_forms() } else { LiveForms::default() };
        self.session.with_doc(|d| Extracted {
            title: document_title(d),
            text: extract_text(d, opts.max_chars),
            links: extract_links(d, &url, &LinkLimits::default()),
            snapshot: opts.snapshot.then(|| extract_snapshot_live(d, &url, &SnapshotOptions { max_bytes: opts.snapshot_max_bytes, ..SnapshotOptions::default() }, &live)),
            hints: shell_hints(d),
        })
    }
}

struct DocResponse {
    url: Url,
    status: u16,
    content_type: String,
    html: String,
    /// `Referrer-Policy` 응답 헤더가 정한 정책(이 문서에서 출발하는 탐색 요청의 정책).
    referrer_policy: Option<ReferrerPolicy>,
}

/// 읽을 수 있는 응답인가: 형식이 없거나 html·xml·text/*.
fn readable(content_type: &str) -> bool {
    content_type.is_empty() || content_type.contains("html") || content_type.contains("xml") || content_type.starts_with("text/")
}

/// 주 문서를 가져온다(리다이렉트는 `fetchcore`가 따른다). 응답 상태 코드와 상관없이 본문을 문서로 읽는다.
async fn fetch_document(ctx: &FetchCtx, url: &Url, post: Option<&PostBody>) -> Result<DocResponse, ReadError> {
    let spec = FetchSpec {
        url: url.clone(),
        method: if post.is_some() { "POST" } else { "GET" }.into(),
        headers: post.map(|p| vec![("content-type".to_owned(), p.content_type.clone())]).unwrap_or_default(),
        body: post.map(|p| p.body.clone()),
        mode: Mode::Navigate,
        credentials: Credentials::Include,
        redirect: RedirectMode::Follow,
        dest: Dest::Document,
        expose_opaque_body: false,
        use_preflight: false,
        speculative: false,
        max_bytes: None,
    };
    let out = ctx.fetch(spec).await.map_err(|e| match e {
        FetchFail::Network(m) => ReadError::Navigation(m),
        FetchFail::Channel(m) => ReadError::Channel(m),
    })?;
    // 본문이 없는 오류 상태(속도 제한·방화벽의 빈 429·403·503)는 문서가 아니다. 빈 문서로 읽으면 차단이 빈 사이트처럼 보이므로
    // 브라우저처럼(Chromium의 net::ERR_HTTP_RESPONSE_CODE_FAILURE) 탐색 실패로 알린다. 본문이 있는 오류 상태(404 페이지)는 문서로 읽는다.
    if out.status >= 400 && out.body.is_empty() {
        return Err(ReadError::Navigation(format!("net::ERR_HTTP_RESPONSE_CODE_FAILURE: the server answered HTTP {} with an empty body for {}", out.status, out.url)));
    }
    let ct = out.headers.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.clone()).unwrap_or_default();
    let essence = mime_essence(&ct);
    if !readable(&essence) {
        return Err(ReadError::NotReadable { content_type: ct });
    }
    let decoded = decode_html(&out.body, if ct.is_empty() { None } else { Some(&ct) });
    // HTML도 XML도 아닌 텍스트(text/plain 등)는 안전한 텍스트 문서로 읽는다(HTML 13.? "plain text documents": pre 하나)
    let is_markup = essence.is_empty() || essence.contains("html") || essence.contains("xml");
    let html = if is_markup {
        decoded.text
    } else {
        // <pre> 바로 뒤의 첫 줄바꿈은 파서가 버리므로 하나를 더 둔다
        let mut escaped = String::with_capacity(decoded.text.len() + 16);
        crate::html::escape_text(&decoded.text, &mut escaped);
        format!("<!DOCTYPE html><html><head></head><body><pre>\n{escaped}</pre></body></html>")
    };
    let referrer_policy = out.headers.iter().rev().find(|(k, _)| k == "referrer-policy").and_then(|(_, v)| ReferrerPolicy::parse_list(v));
    Ok(DocResponse { url: out.url, status: out.status, content_type: essence, html, referrer_policy })
}

/// 이동 요청이 세션 기록을 바꾸는 방식(HTML "navigate"의 history handling): 기록 이동, 새로고침, replace, 그 밖은 push다.
fn hist_kind(n: &NavRequest) -> HistKind {
    match (n.traverse, n.reload, n.replace) {
        (Some(i), _, _) => HistKind::Traverse(i),
        (None, true, _) => HistKind::Reload,
        (None, false, true) => HistKind::Replace,
        (None, false, false) => HistKind::Push,
    }
}

/// 읽기 한 번을 한다. `port`가 부모 중개자로 가는 유일한 길이다.
pub async fn read(job: ReadJob, port: Rc<dyn FetchPort>, cfg: ReadConfig) -> Result<ReadOutput, ReadError> {
    let started = Instant::now();
    let load_end_abs = started + job.timeout;
    let hard_end = started + job.timeout + job.settle;
    let net = Net::new(port, cfg.net);
    let jar = Rc::new(Jar::new());
    let storage = Rc::new(RefCell::new(StorageStore::default()));
    // 세션 기록은 문서 이동 사이에서 이어진다(`history.length`·`back()`). 새 문서마다 이동 방식에 맞게 바꾼다
    let history = Rc::new(RefCell::new(HistoryStore::default()));
    let mut kind = HistKind::Initial;
    let mut navigations = 0u32;
    let mut target = job.url.clone();
    // 폼 제출로 이동했으면 그 요청의 본문. 한 번 쓰이면 비워진다(다음 이동은 다시 GET)
    let mut post: Option<PostBody> = None;
    // 탐색을 시작한 문서(첫 문서에는 없다): 문서 요청의 `Origin`은 도착할 문서가 아니라 이 문서의 origin과 referrer policy를 따른다
    let mut initiator: Option<Initiator> = None;
    loop {
        // 문서 요청: 이전 문서에서 이동했으면 같은 읽기의 남은 시간으로 이어 간다
        let now = Instant::now();
        let load_end = if now < load_end_abs { load_end_abs } else { hard_end };
        let nav_ctx = FetchCtx::new(net.clone(), target.clone(), jar.clone());
        nav_ctx.deadline.set(Some(load_end));
        *nav_ctx.initiator.borrow_mut() = initiator.take();
        let doc = fetch_document(&nav_ctx, &target, post.take().as_ref()).await?;

        // 문서의 하위 요청은 최종 주소의 origin 기준이다
        let ctx = FetchCtx::new(net.clone(), doc.url.clone(), jar.clone());
        ctx.deadline.set(Some(load_end));
        let now = Instant::now();
        let doc_id = history.borrow_mut().begin(kind, doc.url.as_str());
        let mut ldr = Loader::new(&doc.url, doc.html, ctx.clone(), jar.clone(), storage.clone(), (history.clone(), doc_id), &cfg, hard_end.saturating_duration_since(now))?;
        let start_us = ldr.now_us();
        let load_us = start_us + load_end.saturating_duration_since(now).as_micros() as u64;

        // 기한 안에 load에 이르지 못한 문서는 성공한 읽기가 아니다: 덜 불러온 본문을 성공으로 내면 호출자(에이전트)가 브라우저 탭으로 다시 읽을 수 없다.
        // 읽기 결과에는 "덜 불러왔다"는 칸이 없으므로 탐색 실패로 알린다(DESIGN 3.6: 부분 결과는 외부 필드를 더하기 전에는 기존 오류 계약을 쓴다).
        let loaded = match ldr.drive(Until::Load(load_us)).await? {
            DriveEnd::Loaded => true,
            DriveEnd::LoadTimedOut => {
                return Err(ReadError::Navigation(format!("the page did not finish loading within the {} ms navigation deadline", job.timeout.as_millis())));
            }
            DriveEnd::Navigate(n) => {
                navigations += 1;
                if navigations > cfg.max_navigations {
                    return Err(ReadError::TooManyNavigations(cfg.max_navigations));
                }
                target = Url::parse(&n.url).map_err(|e| ReadError::Navigation(e.to_string()))?;
                kind = hist_kind(&n);
                post = n.post;
                initiator = Some(Initiator { url: doc.url.clone(), policy: ldr.meta_referrer_policy().or(doc.referrer_policy).unwrap_or(ReferrerPolicy::DEFAULT) });
                continue;
            }
            DriveEnd::Settled(_) => unreachable!("load phase never settles"),
        };

        // settle: load 뒤 남은 시간 안에서 스크립트가 잠잠해지기를 기다린다
        let load_done_ms = started.elapsed().as_millis() as u64;
        let now_us = ldr.now_us();
        let settle_left = job.settle.min(hard_end.saturating_duration_since(Instant::now()));
        let settle_us = now_us.saturating_add(settle_left.as_micros() as u64).min(ldr.hard_us());
        ctx.deadline.set(Some(hard_end));
        if loaded {
            ldr.arm_refresh(settle_us);
        }
        match ldr.drive(Until::Settle(settle_us)).await? {
            DriveEnd::Navigate(n) => {
                navigations += 1;
                if navigations > cfg.max_navigations {
                    return Err(ReadError::TooManyNavigations(cfg.max_navigations));
                }
                target = Url::parse(&n.url).map_err(|e| ReadError::Navigation(e.to_string()))?;
                kind = hist_kind(&n);
                post = n.post;
                initiator = Some(Initiator { url: doc.url.clone(), policy: ldr.meta_referrer_policy().or(doc.referrer_policy).unwrap_or(ReferrerPolicy::DEFAULT) });
                continue;
            }
            DriveEnd::Settled(end) => {
                // 마지막으로 통로를 확인한다: 요청이 나가 있지 않을 때 온 위반도 읽기를 성공으로 끝내지 않는다
                if let Some(c) = net.channel_error() {
                    return Err(ReadError::Channel(c));
                }
                let completion = Completion { load_fired: loaded, settle_end: Some(end), navigations, requests: net.requests(), response_bytes: net.bytes(), pending_requests: (net.pending_real() + net.queued_real()) as u32, load_done_ms };
                let session = ldr.into_session();
                let url = Url::parse(&session.url()).unwrap_or(doc.url.clone());
                return Ok(ReadOutput { requested_url: job.url.clone(), url, status: doc.status, content_type: doc.content_type, completion, session });
            }
            DriveEnd::Loaded | DriveEnd::LoadTimedOut => unreachable!("settle phase ends with Settled or Navigate"),
        }
    }
}
