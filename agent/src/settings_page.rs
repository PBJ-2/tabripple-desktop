//! 설정 화면(`tabripple://settings/`): 재우지 않을 사이트, 메모리 예산, AI 조종 권한, 허용한 프로그램, 탭리플 데이터 지우기를 한곳에서 정한다.
//! 스크립트 없는 HTML 문서다. 보여 주는 값은 모두 저장된 실제 값이고, 저장하면 응답으로 화면을 다시 그려 반영된 값을 보여 준다(앱을 다시 켜도 이어진다).
//!
//! 설정을 바꾸는 길은 이 화면의 양식 전송(POST) 하나뿐이다. 웹 페이지가 바꾸지 못하게 겹겹이 막는다:
//! - 바꾸는 주소(`…/memory`, `…/ai`, `…/wipe` 등)는 POST만 받는다. GET은 405이고 아무것도 바뀌지 않는다(주소창에 쳐 넣거나 링크·이미지로 불러서는 일이 일어나지 않는다).
//! - 모든 전송에는 이 실행에서 처음 만든 무작위 열쇠(128비트)가 실려야 한다. 열쇠는 이 화면의 문서에만 있고, 웹 페이지는 이 화면을 불러오거나 읽지 못한다(앱의 `guard`가 막는다).
//!   열쇠가 없거나 다르면 403이고 아무것도 바뀌지 않는다.
//! - 브라우저 본체의 요청 검사(`app/src/guard.rs`)도 바꾸는 주소는 이 화면이 시작한 요청만 들인다.
//! - 에이전트는 이 화면으로 이동하지도(`urlcheck`), 이 화면이 떠 있는 탭을 보지도 못한다.
//! 요청을 받는 `respond`는 CEF를 모른다(제품: 스킴 핸들러가 부른다 / 시험: CDP `Fetch` 가로채기가 부른다).
use crate::agent::Agent;
use crate::lock::SettingsState;
use crate::pairing::Approved;
use crate::settings::AgentSettings;
use crate::settings_strings as t;
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use tabripple_core::liveapp::{Entry, Reason};
use tabripple_core::settings::UserPrefs;
use tabripple_core::site::{ARCHIVE_CSP, Response, security_headers};
use tabripple_core::util::{canon_host, new_id, now_ms};
use tabripple_core::wipe::WipeReport;

/// 제품의 설정 화면 주소.
pub const BASE: &str = "tabripple://settings/";
/// 요청 본문의 최대 크기.
const MAX_BODY: usize = 64 * 1024;
/// 목록 하나의 최대 항목 수.
const MAX_LIST: usize = 200;
/// 메모리 예산으로 고를 수 있는 값(MB). 0은 예산을 쓰지 않는다는 뜻이다.
const BUDGET_CHOICES: [u64; 4] = [300, 500, 800, 1200];
/// 쓰지 않은 탭을 사본으로 바꾸는 시간으로 고를 수 있는 값(분). 0은 끔(메모리 한도로만 바꾼다).
const FREEZE_AFTER_CHOICES: [u64; 5] = [1, 3, 5, 10, 30];
/// 자동 보관을 시작할 탭 수로 고를 수 있는 값(기본은 30).
const MAX_TABS_CHOICES: [usize; 5] = [20, 30, 50, 100, 200];
/// 데이터 전송 확인 시간으로 고를 수 있는 값(분). 0은 끔.
const EGRESS_CHOICES: [u64; 3] = [10, 30, 60];
/// AI가 사용한 탭을 재우지 않는 시간(`AgentSettings::busy_secs`)으로 고를 수 있는 값(초). 기본은 300(5분).
const BUSY_CHOICES: [u64; 4] = [60, 300, 900, 1800];

/// 요청 하나(스킴 핸들러가 CEF 요청에서 꺼낸다).
pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub body: &'a [u8],
}

/// 상태를 바꾸는 주소들.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    NeverAdd,
    NeverRemove,
    LiveForget,
    LiveDetect,
    Memory,
    Ai,
    AiReseal,
    /// 엄격한 AI 보안 설정을 한 번에 켠다(`strict_ai`). 다른 AI 설정 값은 그대로 둔다.
    AiStrict,
    ClientRevoke,
    Wipe,
}

impl Action {
    fn from_path(path: &str) -> Option<Action> {
        Some(match path {
            "never-add" => Action::NeverAdd,
            "never-remove" => Action::NeverRemove,
            "live-forget" => Action::LiveForget,
            "live-detect" => Action::LiveDetect,
            "memory" => Action::Memory,
            "ai" => Action::Ai,
            "ai-reseal" => Action::AiReseal,
            "ai-strict" => Action::AiStrict,
            "client-revoke" => Action::ClientRevoke,
            "wipe" => Action::Wipe,
            _ => return None,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    /// 화면(조회 문자열의 `confirm=wipe`면 지우기 확인).
    Page { confirm_wipe: bool },
    Action(Action),
    /// 있는 주소에 맞지 않는 메서드.
    MethodNotAllowed,
    NotFound,
}

/// 주소와 메서드로 무엇을 할지 가른다(순수).
pub fn route(base: &str, method: &str, url: &str) -> Route {
    let Some(rest) = url.strip_prefix(base) else { return Route::NotFound };
    let rest = rest.split('#').next().unwrap_or("");
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let post = method.eq_ignore_ascii_case("POST");
    if path.is_empty() {
        if !method.eq_ignore_ascii_case("GET") {
            return Route::MethodNotAllowed;
        }
        let confirm_wipe = url::form_urlencoded::parse(query.as_bytes()).any(|(k, v)| k == "confirm" && v == "wipe");
        return Route::Page { confirm_wipe };
    }
    match Action::from_path(path) {
        // 바꾸는 주소는 POST만. 조회 문자열이 붙어 있어도 본문의 열쇠로만 판단한다
        Some(a) if post => Route::Action(a),
        Some(_) => Route::MethodNotAllowed,
        None => Route::NotFound,
    }
}

/// 열쇠 비교(상수 시간). 비어 있는 열쇠는 맞지 않는다.
pub fn token_matches(given: Option<&str>, expected: &str) -> bool {
    let Some(given) = given else { return false };
    if expected.is_empty() || given.len() != expected.len() {
        return false;
    }
    given.bytes().zip(expected.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// 재우지 않을 사이트 입력을 도메인으로 정리한다(`https://Mail.Example.com/inbox`, `*.example.com`, `example.com:8080` → 호스트). 알아볼 수 없으면 None.
pub fn normalize_domain(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() || s.len() > 300 || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let s = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let s = s.trim_start_matches("*.").trim_start_matches('.');
    let u = url::Url::parse(&format!("https://{s}")).ok()?;
    let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    // 점이 없는 이름(`localhost` 제외)이나 주소 모양이 아닌 글은 받지 않는다
    if host.is_empty() || host.len() > 253 || !(host.contains('.') || host == "localhost") {
        return None;
    }
    Some(host)
}

type Form = Vec<(String, String)>;

fn field<'a>(form: &'a Form, key: &str) -> Option<&'a str> {
    form.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn checked(form: &Form, key: &str) -> bool {
    field(form, key) == Some("1")
}

#[derive(Clone, Copy)]
pub(crate) struct NumberField {
    pub name: &'static str,
    pub label: &'static str,
    pub desc: &'static str,
    pub unit: &'static str,
    pub min: u64,
    pub max: u64,
}

pub(crate) const BUDGET: NumberField = NumberField { name: "budget", label: t::BUDGET_LABEL, desc: t::BUDGET_DESC, unit: "MB", min: 200, max: 16_000 };
pub(crate) const FREEZE: NumberField = NumberField { name: "freeze_after", label: t::FREEZE_AFTER_LABEL, desc: t::FREEZE_AFTER_DESC, unit: "분", min: 1, max: 1440 };
pub(crate) const TABS: NumberField = NumberField { name: "max_tabs", label: t::MAX_TABS_LABEL, desc: t::MAX_TABS_DESC, unit: "개", min: tabripple_core::settings::MIN_ARCHIVE_TABS as u64, max: 500 };
pub(crate) const EGRESS: NumberField = NumberField { name: "egress", label: t::EGRESS_LABEL, desc: t::EGRESS_DESC, ..FREEZE };
pub(crate) const BUSY: NumberField = NumberField { name: "busy", label: t::BUSY_LABEL, desc: t::BUSY_DESC, ..FREEZE };

impl NumberField {
    pub fn range_error(self) -> String {
        t::custom_range(self.min, self.max, self.unit)
    }

    fn parse(self, form: &Form, current: u64) -> Result<u64, String> {
        let selected = field(form, self.name);
        let custom = selected == Some("custom");
        let raw = if custom { field(form, &format!("{}_custom", self.name)) } else { selected };
        let raw = raw.unwrap_or("").trim();
        if raw.is_empty() {
            return Err(t::CUSTOM_EMPTY.into());
        }
        let n = raw.parse::<u64>().map_err(|_| self.range_error())?;
        // Presets/current values use storage units. Only the custom busy editor uses minutes.
        let scale = if self.name == "busy" { 60 } else { 1 };
        if !custom {
            if n == current || (n == 0 && matches!(self.name, "budget" | "freeze_after" | "egress")) {
                return Ok(n);
            }
            if n % scale == 0 && (self.min..=self.max).contains(&(n / scale)) {
                return Ok(n);
            }
        } else if (self.min..=self.max).contains(&n) {
            return Ok(n * scale);
        }
        Err(self.range_error())
    }
}

fn memory_from_form(form: &Form, current: &UserPrefs) -> Result<UserPrefs, String> {
    let budget = BUDGET.parse(form, current.budget_mb)?;
    let freeze_after_min = if field(form, FREEZE.name).is_some() { FREEZE.parse(form, current.freeze_after_min)? } else { current.freeze_after_min };
    let max_tabs = if field(form, TABS.name).is_some() { TABS.parse(form, current.max_tabs as u64)? as usize } else { current.max_tabs };
    Ok(UserPrefs { budget_mb: budget, deep_sleep: checked(form, "deep"), freeze_after_min, auto_archive: checked(form, "archive"), max_tabs, strong_memory_saving: checked(form, "strong_mem"), ..current.clone() })
}

/// 한 줄에 하나씩 적은 사이트 목록. 빈 줄은 버리고, 같은 항목은 한 번만 둔다.
fn list_from_text(text: &str) -> Result<Vec<String>, &'static str> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.len() > 300 || line.chars().any(char::is_control) || crate::privacy::parse_pattern(line).is_none() {
            return Err(t::AI_INVALID);
        }
        if !out.iter().any(|x| x == line) {
            out.push(line.to_string());
        }
    }
    if out.len() > MAX_LIST {
        return Err(t::AI_LIST_TOO_LONG);
    }
    Ok(out)
}

/// AI 조종 양식을 설정 값으로. 양식에 없는 값(`snapshot_max_chars`, 양식에 없을 때의 `busy_secs`)은 지금 값을 그대로 둔다.
fn ai_from_form(form: &Form, current: &AgentSettings) -> Result<AgentSettings, String> {
    let egress = EGRESS.parse(form, current.egress_lock_minutes)?;
    let busy_secs = if field(form, BUSY.name).is_some() { BUSY.parse(form, current.busy_secs)? } else { current.busy_secs };
    // 화면에는 "AI 작업 창 분리" 한 칸이다: `agent.json`에는 두 값이 서로 반대로 남는다(예전 설정 파일이 읽는 `share_user_profile`도 맞춰 둔다)
    let isolated = checked(form, "isolate_workspaces");
    Ok(AgentSettings {
        read_user_tabs: checked(form, "read_user_tabs"),
        control_user_tabs: checked(form, "read_user_tabs") && checked(form, "control_user_tabs"),
        hide_sensitive_sites: checked(form, "hide_sensitive_sites"),
        hide_user_tab_values: checked(form, "hide_user_tab_values"),
        share_user_profile: !isolated,
        isolate_workspaces: isolated,
        allow_local_urls: checked(form, "allow_local_urls"),
        allow_eval: checked(form, "allow_eval"),
        inherit_clients: checked(form, "inherit_clients"),
        egress_lock_minutes: egress,
        busy_secs,
        sensitive_sites: list_from_text(field(form, "sensitive_sites").unwrap_or(""))?,
        login_sites: list_from_text(field(form, "login_sites").unwrap_or(""))?,
        ..current.clone()
    })
}

/// 엄격한 AI 보안 설정이 모두 켜져 있는가: 작업공간 격리, 민감 사이트·입력값 숨김, 내 탭 조작 차단, 데이터 전송 확인 15분 이상.
pub fn is_strict_ai(s: &AgentSettings) -> bool {
    s.isolate_workspaces && !s.share_user_profile && s.hide_sensitive_sites && s.hide_user_tab_values && !s.control_user_tabs && s.egress_lock_minutes >= 15
}

/// 지금 값에 엄격한 AI 보안 설정을 얹는다(순수). 사이트 목록, 읽기 허용, 로컬 주소, 자바스크립트 실행, 이어받기, 재우지 않는 시간 같은 나머지 값은 그대로 둔다.
pub fn strict_ai(current: &AgentSettings) -> AgentSettings {
    AgentSettings {
        isolate_workspaces: true,
        share_user_profile: false,
        hide_sensitive_sites: true,
        hide_user_tab_values: true,
        control_user_tabs: false,
        egress_lock_minutes: current.egress_lock_minutes.max(15),
        ..current.clone()
    }
}

/// 설정 화면의 "보안 및 프라이버시" 칸이 보여 주는 이 빌드와 실행의 상태(앱이 채운다). 기본값은 시험과 앱 없이 쓰는 에이전트용이다:
/// 세이프 브라우징 키 없음, 공개 실험판 아님, 기기 동기화 없음.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecurityStatus {
    pub app_version: String,
    /// 엔진(크로미움·CEF) 버전. 경로 같은 것은 넣지 않는다.
    pub engine_version: String,
    /// 이 실행에 세이프 브라우징용 구글 API 키가 있는가.
    pub safebrowsing_available: bool,
    /// 크롬 설정의 세이프 브라우징 켜짐(`safebrowsing.enabled`)을 지금 읽은 값. 읽을 수 없으면 None.
    pub safebrowsing_enabled: Option<bool>,
    /// 공개 실험판(자동 업데이트 없음, 세이프 브라우징 키 없음) 빌드인가.
    pub public_alpha: bool,
    /// 기기 간 동기화가 이 빌드에 들어 있는가.
    pub device_sync_compiled: bool,
}

/// 메모리 양식의 칸들을 지금 값으로(`memory_from_form`이 읽는 모양). 칸 하나만 바꾸는 저장(`merge_only`)의 바탕이다.
fn memory_form_of(p: &UserPrefs) -> Form {
    let mut f: Form = vec![("budget".into(), p.budget_mb.to_string()), ("freeze_after".into(), p.freeze_after_min.to_string()), ("max_tabs".into(), p.max_tabs.to_string())];
    for (name, on) in [("deep", p.deep_sleep), ("archive", p.auto_archive), ("strong_mem", p.strong_memory_saving)] {
        if on {
            f.push((name.into(), "1".into()));
        }
    }
    f
}

/// AI 조종 양식의 칸들을 지금 값으로(`ai_from_form`이 읽는 모양, 화면의 칸과 같다).
fn ai_form_of(s: &AgentSettings) -> Form {
    let mut f: Form = t::AI_TOGGLES.iter().filter(|(key, _, _)| ai_toggle_on(s, key)).map(|(key, _, _)| (key.to_string(), "1".to_string())).collect();
    f.push(("egress".into(), s.egress_lock_minutes.to_string()));
    f.push(("busy".into(), s.busy_secs.to_string()));
    f.push(("sensitive_sites".into(), s.sensitive_sites.join("\n")));
    f.push(("login_sites".into(), s.login_sites.join("\n")));
    f
}

/// 양식의 칸 가운데 `only`에 든 이름만 보낸 값으로 바꾸고 나머지는 지금 값(`base`)으로 둔다. 켜고 끄는 칸은 꺼지면 양식에 실리지 않으므로
/// `only`에 들었는데 보낸 값에 없으면 끔이다. 크롬 설정 화면 칸은 바꾼 칸만 보낸다: 다른 창에서 그 사이 바꾼 칸을 이 창의 낡은 값으로 되돌리지 않는다.
fn merge_only(base: Form, sent: &Form, only: &[String]) -> Form {
    let mut out: Form = base.into_iter().filter(|(k, _)| !only.contains(k)).collect();
    out.extend(sent.iter().filter(|(k, _)| only.contains(k)).cloned());
    out
}

/// 허락 목록 항목의 서명 설명(열쇠 `team:<팀>/<식별자>`, `apple:<식별자>`, `path:<경로>`에서). 열쇠는 `연결한 프로그램 <- 요청한 프로그램` 모양이라 요청한 프로그램 쪽을 본다.
pub(crate) fn signer_text(key: &str) -> String {
    let prog = match key.split_once(" <- ") {
        Some((_, p)) if p != "(none)" => p,
        Some((c, _)) => c,
        None => key,
    };
    let prog = prog.split(" script:").next().unwrap_or(prog);
    if let Some(r) = prog.strip_prefix("team:") {
        let (team, ident) = r.split_once('/').unwrap_or((r, ""));
        return t::signer_team(team, ident);
    }
    if let Some(ident) = prog.strip_prefix("apple:") {
        return t::signer_apple(ident);
    }
    t::SIGNER_NONE.to_string()
}

// ---- 상태 ----

struct Flash {
    ok: bool,
    session_only: bool,
    text: String,
    items: Vec<String>,
}

impl Flash {
    fn ok(text: impl Into<String>) -> Flash {
        Flash { ok: true, session_only: false, text: text.into(), items: Vec::new() }
    }
    fn warn(text: impl Into<String>) -> Flash {
        Flash { ok: false, session_only: false, text: text.into(), items: Vec::new() }
    }
    /// 저장 결과: 디스크에 남았으면 `ok_text`, 키체인이 없어 이번 실행 동안만이면 그렇다고 알린다.
    fn saved(result: std::io::Result<bool>, ok_text: impl Into<String>) -> Flash {
        match result {
            Ok(true) => Flash::ok(ok_text),
            Ok(false) => Flash { session_only: true, ..Flash::warn(t::SAVED_THIS_RUN_ONLY) },
            Err(_) => Flash::warn(t::SAVE_FAILED),
        }
    }
}

enum Wipe {
    Idle,
    Running,
    /// 끝난 결과와 끝난 때. `WIPE_REPORT_KEEP` 동안 모든 설정 화면(예전 화면, 크롬 설정 화면의 칸 어느 탭이든)이 보인다:
    /// 한 번 읽으면 거두면 다른 탭이나 지우기 응답 직후의 다시 읽기가 먼저 가져가 지우기를 시작한 화면에는 결과가 보이지 않았다.
    Done(WipeReport, std::time::Instant),
}

/// 지우기 결과를 보여 주는 시간.
const WIPE_REPORT_KEEP: std::time::Duration = std::time::Duration::from_secs(10 * 60);

struct Shared {
    /// 직전 동작의 결과. 다음에 화면을 그릴 때 한 번 보여 준다.
    flash: Option<Flash>,
    wipe: Wipe,
}

pub struct SettingsSite {
    base: String,
    agent: Arc<Agent>,
    /// 이 실행에서 처음 만든 무작위 열쇠(128비트). 화면의 양식에만 실리고 디스크에 쓰지 않는다.
    token: String,
    shared: Arc<Mutex<Shared>>,
    runtime: tokio::runtime::Handle,
    /// "보안 및 프라이버시" 칸의 빌드·실행 상태.
    security: SecurityStatus,
    /// 세이프 브라우징 켜짐을 그릴 때마다 다시 읽는 함수(앱이 준다). 없으면 `security.safebrowsing_enabled` 그대로다.
    safebrowsing_probe: Option<fn() -> Option<bool>>,
}

impl SettingsSite {
    /// tokio 런타임 안에서 만든다(데이터 지우기를 그 런타임에서 돌린다). `base`는 `BASE`(제품)나 시험용 주소.
    pub fn new(base: &str, agent: Arc<Agent>) -> Arc<SettingsSite> {
        SettingsSite::with_security(base, agent, SecurityStatus::default(), None)
    }

    /// `new`에 "보안 및 프라이버시" 칸의 상태를 더한다(앱). `safebrowsing_probe`는 세이프 브라우징 켜짐을 지금 읽는다(UI 스레드가 아니어도 부를 수 있어야 한다).
    pub fn with_security(base: &str, agent: Arc<Agent>, security: SecurityStatus, safebrowsing_probe: Option<fn() -> Option<bool>>) -> Arc<SettingsSite> {
        Arc::new(SettingsSite {
            base: base.to_string(),
            agent,
            token: new_id(),
            shared: Arc::new(Mutex::new(Shared { flash: None, wipe: Wipe::Idle })),
            runtime: tokio::runtime::Handle::current(),
            security,
            safebrowsing_probe,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn respond(&self, req: &Request) -> Response {
        match route(&self.base, req.method, req.url) {
            Route::Page { confirm_wipe } => self.page(confirm_wipe),
            Route::Action(a) => self.act(a, req.body),
            Route::MethodNotAllowed => {
                let mut r = self.plain(405, "");
                r.set_header("Allow", "GET, POST");
                r
            }
            Route::NotFound => self.plain(404, ""),
        }
    }

    // ---- 바꾸기 ----

    fn act(&self, action: Action, body: &[u8]) -> Response {
        if body.len() > MAX_BODY {
            return self.plain(413, "");
        }
        let form: Form = url::form_urlencoded::parse(body).into_owned().collect();
        if !token_matches(field(&form, "t"), &self.token) {
            // 웹 페이지가 보냈거나 옛 화면에서 보낸 요청: 아무것도 바꾸지 않는다(값과 주소는 남기지 않는다)
            tabripple_core::trace::log("settings: refused a request without a valid token");
            return self.bad_request();
        }
        let flash = self.apply(action, &form);
        if !flash.ok && !flash.session_only && matches!(action, Action::Ai | Action::Memory) && form.iter().any(|(_, v)| v == "custom") {
            let mut m = self.model_with(false);
            m.flash = Some(flash);
            return self.html(&render_draft(&m, Some((action, &form))));
        }
        // 지우기를 시작했다는 알림은 지우는 중 줄(`WipeView::Running`)이 대신 보여 준다(같은 줄이 둘 나오지 않게)
        let started_wipe = action == Action::Wipe && flash.ok;
        self.shared.lock().unwrap().flash = (!started_wipe).then_some(flash);
        self.back_to_page()
    }

    fn apply(&self, action: Action, form: &Form) -> Flash {
        self.apply_only(action, form, None)
    }

    /// `apply`. `only`가 있으면 양식이 있는 동작(메모리, AI 조종, 라이브 앱 감지)은 그 이름의 칸만 보낸 값으로 바꾸고, 나머지 칸은 잠금 안의 지금 값 그대로 둔다(`merge_only`).
    fn apply_only(&self, action: Action, form: &Form, only: Option<&[String]>) -> Flash {
        let controller = self.agent.controller();
        match action {
            Action::NeverAdd => {
                let Some(host) = field(form, "d").and_then(normalize_domain) else { return Flash::warn(t::NEVER_INVALID) };
                // 지금 목록을 읽어 고치고 쓰는 일을 다른 설정 변경(메뉴의 "이 사이트 재우지 않기" 등)과 한 줄로 세운다: 화면을 연 뒤에 다른 곳에서 바뀐 항목을 덮어쓰지 않는다
                let (edit, saved) = controller.update_prefs(|prefs| {
                    if prefs.never_freeze.iter().any(|d| canon_host(d) == host) {
                        return Err(Flash::warn(t::never_exists(&host)));
                    }
                    if prefs.never_freeze.len() >= MAX_LIST {
                        return Err(Flash::warn(t::NEVER_FULL));
                    }
                    prefs.never_freeze.push(host.clone());
                    Ok(())
                });
                match edit {
                    Err(flash) => flash,
                    Ok(()) => Flash::saved(saved, t::never_added(&host)),
                }
            }
            Action::NeverRemove => {
                let host = canon_host(field(form, "d").unwrap_or(""));
                let (edit, saved) = controller.update_prefs(|prefs| {
                    let before = prefs.never_freeze.len();
                    prefs.never_freeze.retain(|d| canon_host(d) != host);
                    if prefs.never_freeze.len() == before { Err(()) } else { Ok(()) }
                });
                match edit {
                    Err(()) => Flash::warn(t::NEVER_MISSING),
                    Ok(()) => Flash::saved(saved, t::never_removed(&host)),
                }
            }
            Action::LiveForget => {
                let host = field(form, "h").unwrap_or("").trim().to_ascii_lowercase();
                if controller.forget_live_app(&host) { Flash::ok(t::live_forgot(&host)) } else { Flash::warn(t::LIVE_MISSING) }
            }
            // 체크 상자 하나: 꺼진 상자는 양식에 실리지 않으므로 빠지면 끔이다. 다른 설정 값은 잠금 안의 지금 값 그대로 둔다
            Action::LiveDetect => {
                let on = checked(form, "detect");
                let keep = only.is_some_and(|o| !o.iter().any(|n| n == "detect"));
                match controller.update_prefs_saving(|prefs| {
                    if !keep {
                        prefs.detect_live_apps = on;
                    }
                    Ok::<(), &'static str>(())
                }) {
                    (Ok(()), saved) => Flash::saved(saved, t::LIVE_DETECT_SAVED),
                    (Err(why), _) => Flash::warn(why),
                }
            }
            // 양식의 값만 지금 값 위에 얹는다(검사도 잠금 안의 지금 값으로 한다): 화면을 연 뒤 다른 곳에서 바뀐 사이트 목록을 낡은 사본으로 덮지 않는다
            Action::Memory => match controller.update_prefs_saving(|prefs| {
                let merged = only.map(|o| merge_only(memory_form_of(prefs), form, o));
                memory_from_form(merged.as_ref().unwrap_or(form), prefs).map(|next| *prefs = next)
            }) {
                (Ok(()), saved) => Flash::saved(saved, t::MEMORY_SAVED),
                (Err(why), _) => Flash::warn(why),
            },
            // 현재 값을 읽어 고쳐 쓰는 일이라 읽기부터 저장까지 한 거래로 한다(겹친 저장이 서로를 덮지 않게). 봉인된 설정의 기록도 이 거래가 한다
            Action::Ai => match self.agent.update_settings(|current| {
                let merged = only.map(|o| merge_only(ai_form_of(current), form, o));
                ai_from_form(merged.as_ref().unwrap_or(form), current)
            }) {
                Ok(saved) => Flash::saved(saved, t::AI_SAVED),
                Err(why) => Flash::warn(why),
            },
            // 앱 밖에서 바뀐 파일을 지금 쓰는 값으로 되돌려 쓴다(기록은 이미 그 값이다)
            Action::AiReseal => match self.agent.update_settings(|current| Ok::<_, &'static str>(current.clone())) {
                Ok(saved) => Flash::saved(saved, t::AI_SAVED),
                Err(why) => Flash::warn(why),
            },
            // AI 조종 양식과 같은 거래(읽기부터 봉인된 기록까지)로, 지금 값 위에 엄격한 설정만 얹는다
            Action::AiStrict => match self.agent.update_settings(|current| Ok::<_, &'static str>(strict_ai(current))) {
                Ok(saved) => Flash::saved(saved, t::AI_STRICT_SAVED),
                Err(why) => Flash::warn(why),
            },
            Action::ClientRevoke => match self.agent.revoke_client(field(form, "id").unwrap_or("")) {
                Ok(gone) => Flash::ok(t::client_revoked(&gone.program)),
                Err(_) => Flash::warn(t::CLIENT_MISSING),
            },
            Action::Wipe => {
                if field(form, "confirm") != Some("yes") {
                    return Flash::warn(t::WIPE_NEEDS_CONFIRM);
                }
                {
                    let mut sh = self.shared.lock().unwrap();
                    if matches!(sh.wipe, Wipe::Running) {
                        return Flash::ok(t::WIPE_RUNNING);
                    }
                    sh.wipe = Wipe::Running;
                }
                let (shared, agent) = (self.shared.clone(), self.agent.clone());
                self.runtime.spawn(async move {
                    let report = agent.wipe_all().await;
                    shared.lock().unwrap().wipe = Wipe::Done(report, std::time::Instant::now());
                });
                Flash::ok(t::WIPE_RUNNING)
            }
        }
    }

    // ---- 보이기 ----

    fn page(&self, confirm_wipe: bool) -> Response {
        if confirm_wipe {
            return self.html(&render_wipe_confirm(&self.base, &self.token));
        }
        self.html(&render(&self.model()))
    }

    // ---- 크롬 설정 화면 칸(`chrome_settings`) ----

    /// 크롬 설정 화면의 탭리플 칸이 그릴 자료(JSON, `settings_view`). 이 화면(HTML)과 같은 저장된 실제 값이다.
    /// 지우기 결과는 끝난 뒤 `WIPE_REPORT_KEEP` 동안 함께 실린다. 직전 양식 전송의 알림(이 화면의 것)은 건드리지 않는다.
    pub fn chrome_view(&self) -> serde_json::Value {
        crate::settings_view::view(&self.model_with(false))
    }

    /// 크롬 설정 화면의 탭리플 칸에서 온 변경 하나를 이 화면의 양식 전송과 같은 길(`apply`)로 처리한다. `action`은 양식 주소의 마지막 부분(`memory`, `ai`, …),
    /// `form`은 그 양식의 칸들이다. 이 화면의 열쇠는 묻지 않는다: 부른 쪽(`chrome_settings::serve`)이 크롬 설정 화면의 격리 세계에서, 사용자가 방금 누른 뒤에
    /// 온 호출인지 확인한 뒤에만 부른다. 돌려주는 값: 결과 알림(`flash`, 그 칸의 id `card`)과 새 화면 자료(`view`).
    /// `only`는 바꾼 칸의 이름들이다(켜고 끄기·고르기는 그 칸 하나, 저장 단추는 그 양식의 여러 줄 목록들): 그 칸만 보낸 값으로 바꾸고 양식의 나머지 칸은
    /// 지금 저장된 값 그대로 둔다. 그래서 다른 창(크롬 설정 화면의 다른 탭, 예전 설정 화면)에서 그 사이 바꾼 값을 이 창이 들고 있던 낡은 값으로 되돌리지 않는다.
    pub fn chrome_act(&self, action: &str, form: Vec<(String, String)>, only: Option<Vec<String>>) -> serde_json::Value {
        let size: usize = form.iter().map(|(k, v)| k.len() + v.len() + 2).sum::<usize>() + only.iter().flatten().map(|n| n.len() + 2).sum::<usize>();
        let Some(action) = Action::from_path(action).filter(|_| size <= MAX_BODY && only.as_ref().is_none_or(|o| o.len() <= 64)) else {
            return serde_json::json!({ "flash": { "ok": false, "text": t::BAD_REQUEST, "items": [] }, "card": null, "view": self.chrome_view() });
        };
        let flash = self.apply_only(action, &form, only.as_deref());
        // 지우기를 시작했다는 알림은 지우는 중 줄이 대신 보여 준다(이 화면과 같다)
        let started_wipe = action == Action::Wipe && flash.ok;
        let flash = (!started_wipe).then(|| serde_json::json!({ "ok": flash.ok, "applied": flash.ok || flash.session_only, "text": flash.text, "items": flash.items }));
        serde_json::json!({ "flash": flash, "card": crate::settings_view::card_of(action), "view": self.chrome_view() })
    }

    /// 화면에 그릴 값. `take_flash`면 직전 양식 전송의 알림을 거둔다(이 화면만 그린다).
    fn model(&self) -> Model {
        self.model_with(true)
    }

    fn model_with(&self, take_flash: bool) -> Model {
        let controller = self.agent.controller();
        let now = now_ms();
        let (flash, wipe, wipe_until) = {
            let mut sh = self.shared.lock().unwrap();
            // 끝난 결과는 `WIPE_REPORT_KEEP` 동안 어느 화면이 몇 번 읽어도 보인다(한 번 읽었다고 거두지 않는다)
            if matches!(&sh.wipe, Wipe::Done(_, at) if at.elapsed() >= WIPE_REPORT_KEEP) {
                sh.wipe = Wipe::Idle;
            }
            let (wipe, until) = match &sh.wipe {
                Wipe::Idle => (WipeView::Idle, 0),
                Wipe::Running => (WipeView::Running, 0),
                Wipe::Done(r, at) => (WipeView::Done(r.clone()), now + WIPE_REPORT_KEEP.saturating_sub(at.elapsed()).as_millis() as u64),
            };
            (if take_flash { sh.flash.take() } else { None }, wipe, until)
        };
        let ai = self.agent.settings_state();
        let (clients, clients_ignored) = self.agent.approved_clients();
        let keychain_ai_down = ai.locked && !ai.sealed_on_disk;
        let mut security = self.security.clone();
        if let Some(probe) = self.safebrowsing_probe {
            security.safebrowsing_enabled = probe();
        }
        let vault_down = !controller.vault().persistent();
        Model {
            base: self.base.clone(),
            token: self.token.clone(),
            now,
            flash,
            wipe,
            wipe_until,
            keychain_down: vault_down || keychain_ai_down,
            keychain_ai_down,
            vault_down,
            security,
            prefs: controller.prefs(),
            live: controller.live_apps(),
            ai,
            clients,
            clients_ignored,
        }
    }

    fn csp(&self) -> String {
        if self.base.starts_with("tabripple:") {
            return ARCHIVE_CSP.to_string();
        }
        // 시험(헤드리스 크롬의 가로채기 주소): 양식은 같은 출처로만
        let origin = self.base.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
        ARCHIVE_CSP.replace("form-action tabripple:", &format!("form-action {origin}"))
    }

    fn doc(&self, status: u16, content_type: &str, body: Vec<u8>) -> Response {
        let mut headers = vec![("Cache-Control".to_string(), "no-store".to_string()), ("Content-Type".to_string(), content_type.to_string())];
        headers.extend(security_headers(&self.csp()));
        Response { status, headers, body }
    }

    fn html(&self, body: &str) -> Response {
        self.doc(200, "text/html; charset=utf-8", body.as_bytes().to_vec())
    }

    fn plain(&self, status: u16, text: &str) -> Response {
        self.doc(status, "text/plain; charset=utf-8", text.as_bytes().to_vec())
    }

    fn bad_request(&self) -> Response {
        let html = format!(
            "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><title>{}</title></head><body><p>{}</p></body></html>",
            esc(t::PAGE_TITLE),
            esc(t::BAD_REQUEST)
        );
        self.doc(403, "text/html; charset=utf-8", html.into_bytes())
    }

    /// 바꾼 뒤 화면으로 돌아가는 작은 문서. 서버 리다이렉트(302)는 앱이 `tabripple://`로 끝나는 것을 모두 막으므로 문서 안 새로 고침으로 같은 스킴 안에서 이동한다
    /// (그래서 새로 고침이 전송을 되풀이하지도 않는다).
    fn back_to_page(&self) -> Response {
        let html = format!(
            "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><meta http-equiv=\"refresh\" content=\"0;url={}\"><title>{}</title></head><body></body></html>",
            esc(&self.base),
            esc(t::PAGE_TITLE)
        );
        self.html(&html)
    }
}

// ---- 그리기 ----

pub(crate) enum WipeView {
    Idle,
    Running,
    Done(WipeReport),
}

pub(crate) struct Model {
    pub base: String,
    pub token: String,
    pub now: u64,
    flash: Option<Flash>,
    pub wipe: WipeView,
    /// 끝난 지우기 결과를 그만 보일 때(유닉스 ms, 결과가 없으면 0). 열어 둔 크롬 설정 화면 칸도 이때 결과 줄을 거둔다.
    pub wipe_until: u64,
    pub keychain_down: bool,
    pub keychain_ai_down: bool,
    /// 데이터 금고가 키체인 키 없이 메모리 전용으로 열렸다(`keychain_down`의 한 원인. AI 설정 기록만 못 읽은 경우는 들지 않는다).
    pub vault_down: bool,
    pub security: SecurityStatus,
    pub prefs: UserPrefs,
    pub live: Vec<(String, Entry)>,
    pub ai: SettingsState,
    pub clients: Vec<Approved>,
    pub clients_ignored: usize,
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

const STYLE: &str = "body{margin:0;font:15px/1.5 -apple-system,system-ui,sans-serif;background:#f5f5f7;color:#1d1d1f}\
main{max-width:760px;margin:0 auto;padding:40px 20px 80px}h1{font-size:26px;margin:0 0 20px}h2{font-size:18px;margin:0 0 6px}\
section{background:#fff;border-radius:12px;padding:20px;margin:0 0 16px}\
p{margin:0 0 12px}.note{color:#6e6e73;font-size:13px}.banner{border-radius:10px;padding:12px 16px;margin:0 0 16px;background:#e4f4e8;color:#14532d}\
.banner.warn{background:#fff3d6;color:#7a4b00}.banner ul{margin:6px 0 0;padding-left:20px}.banner form{margin:10px 0 0}\
ul.rows{list-style:none;margin:0 0 12px;padding:0}ul.rows li{display:flex;align-items:center;gap:12px;padding:8px 0;border-top:1px solid #e5e5ea}\
ul.rows li:first-child{border-top:0}.t{flex:1;min-width:0;overflow-wrap:anywhere}.t b{font-weight:500}.t i{display:block;color:#6e6e73;font-size:13px;font-style:normal}\
form.inline{display:flex;gap:8px;margin:0}input[type=text],textarea,select{font:inherit;padding:8px 12px;border:1px solid #c7c7cc;border-radius:8px;background:inherit;color:inherit;box-sizing:border-box}\
input[type=text]{flex:1}textarea{width:100%;resize:vertical}\
button{font:inherit;padding:8px 16px;border:0;border-radius:8px;background:#0a64d6;color:#fff;cursor:pointer}button.ghost{background:#e5e5ea;color:inherit}button.danger{background:#d70015}\
label.opt{display:flex;gap:10px;align-items:flex-start;padding:8px 0;border-top:1px solid #e5e5ea}label.opt:first-of-type{border-top:0}label.opt input{margin-top:4px}label.opt span{flex:1}label.opt b{display:block;font-weight:500}label.opt i{display:block;color:#6e6e73;font-size:13px;font-style:normal}\
.field{margin:0 0 14px}.field>b{display:block;font-weight:500;margin-bottom:2px}.field>i{display:block;color:#6e6e73;font-size:13px;font-style:normal;margin-bottom:6px}\
.custom{display:none}.field:has(option[value=custom]:checked) .custom{display:inline-block;vertical-align:top}.custom input{width:7em}.custom .error{display:block;color:#b3261e}.opt+.field{margin-top:14px}@media(prefers-color-scheme:dark){.custom .error{color:#ffb4ab}}\
a.button{display:inline-block;padding:8px 16px;border-radius:8px;background:#e5e5ea;color:inherit;text-decoration:none}\
@media(prefers-color-scheme:dark){body{background:#1c1c1e;color:#f5f5f7}section{background:#2c2c2e}.banner{background:#12361f;color:#c8f1d4}.banner.warn{background:#4a3500;color:#ffe3a3}\
ul.rows li,label.opt{border-color:#48484a}input[type=text],textarea,select{border-color:#48484a}button.ghost,a.button{background:#48484a}.note,.t i,label.opt i,.field>i{color:#98989d}}";

fn doc_start(title: &str) -> String {
    format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{}</title><style>{STYLE}</style></head><body><main>",
        esc(title)
    )
}

fn hidden(token: &str) -> String {
    format!("<input type=\"hidden\" name=\"t\" value=\"{}\">", esc(token))
}

/// 설정 값 하나를 바꾸는 작은 양식의 머리(POST와 열쇠).
fn form_open(base: &str, action: &str, token: &str, class: &str) -> String {
    format!("<form method=\"post\" action=\"{}{action}\"{}>{}", esc(base), if class.is_empty() { String::new() } else { format!(" class=\"{class}\"") }, hidden(token))
}

pub(crate) fn render(m: &Model) -> String {
    render_draft(m, None)
}

fn render_draft(m: &Model, draft: Option<(Action, &Form)>) -> String {
    let form_for = |action| draft.filter(|(a, _)| *a == action).map(|(_, f)| f);
    let mut h = doc_start(t::PAGE_TITLE);
    let _ = write!(h, "<h1>{}</h1>", esc(t::PAGE_TITLE));
    if let WipeView::Running = m.wipe {
        // 지우기가 끝나면 결과를 보여 주도록 1초 뒤 다시 불러온다
        h = h.replacen("<meta name=\"referrer\"", "<meta http-equiv=\"refresh\" content=\"1\"><meta name=\"referrer\"", 1);
        let _ = write!(h, "<div class=\"banner\">{}</div>", esc(t::WIPE_RUNNING));
    }
    if let WipeView::Done(r) = &m.wipe {
        if r.incomplete {
            let _ = write!(h, "<div class=\"banner warn\" role=\"alert\"><strong>{}</strong><br>{}</div>", esc(t::WIPE_TITLE), esc(t::WIPE_FAILED));
        } else {
            let _ = write!(
                h,
                "<div class=\"banner\">{}<ul><li>{}</li><li>{}</li><li>{}</li><li>{}</li></ul></div>",
                esc(t::WIPE_DONE),
                esc(&t::wipe_copies(r.copies)),
                esc(&t::wipe_archived(r.archived)),
                esc(&t::wipe_placeholders(r.placeholders)),
                esc(&t::wipe_live_apps(r.live_apps))
            );
        }
    }
    if let Some(f) = &m.flash {
        let items: String = f.items.iter().map(|i| format!("<li>{}</li>", esc(i))).collect();
        let _ = write!(h, "<div class=\"banner{}\">{}{}</div>", if f.ok { "" } else { " warn" }, esc(&f.text), if items.is_empty() { String::new() } else { format!("<ul>{items}</ul>") });
    }
    if m.keychain_down {
        let _ = write!(h, "<div class=\"banner warn\">{}{}</div>", esc(t::KEYCHAIN_DOWN), if m.keychain_ai_down { format!("<br>{}", esc(t::KEYCHAIN_DOWN_AI)) } else { String::new() });
    }
    render_never(&mut h, m);
    render_live(&mut h, m);
    render_memory(&mut h, m, form_for(Action::Memory));
    render_ai(&mut h, m, form_for(Action::Ai));
    render_clients(&mut h, m);
    render_security(&mut h, m);
    render_wipe(&mut h, m);
    h.push_str("</main></body></html>");
    h
}

/// "보안 및 프라이버시" 칸의 항목들: (제목, 줄들). 이 화면(HTML)과 크롬 설정 화면 칸(`settings_view`)이 같은 목록을 그린다. 값은 모두 실제 상태에서 나온다.
pub(crate) fn security_items(m: &Model) -> Vec<(&'static str, Vec<String>)> {
    let s = &m.security;
    let mut version = vec![t::security_version(&s.app_version, &s.engine_version)];
    if s.public_alpha {
        version.push(t::SECURITY_VERSION_ALPHA.to_string());
    }
    let vault = vec![(if m.vault_down { t::SECURITY_VAULT_DOWN } else { t::SECURITY_VAULT_ON }).to_string(), t::SECURITY_VAULT_SCOPE.to_string()];
    // 기기 동기화가 들어 있으면 첫 줄이 그 연결을 말하므로, 둘째 줄은 "그 밖에는"으로 이어 서로 어긋나지 않게 한다
    let net = if s.device_sync_compiled {
        vec![t::SECURITY_NET_SYNC.to_string(), t::SECURITY_NET_SCOPE_SYNC.to_string()]
    } else {
        vec![t::SECURITY_NET_NO_SYNC.to_string(), t::SECURITY_NET_SCOPE.to_string()]
    };
    // 켜짐 값은 기본 프로필(전역 CEF 컨텍스트) 기준이다. 아직 읽지 못했으면(None) 켜져 있다고 하지 않는다
    let sb = if !s.safebrowsing_available {
        vec![t::SECURITY_SB_NO_KEY.to_string(), t::SECURITY_SB_ADVICE.to_string()]
    } else {
        vec![(match s.safebrowsing_enabled {
            Some(true) => t::SECURITY_SB_ON,
            Some(false) => t::SECURITY_SB_USER_OFF,
            None => t::SECURITY_SB_CHECKING,
        })
        .to_string()]
    };
    let ai = &m.ai.effective;
    let summary = t::security_ai_summary(
        // 예전 설정 파일처럼 `share_user_profile`만 꺼 둔 것도 격리다(`AgentSettings::isolated`, 화면의 "AI 작업 창 분리" 칸과 같다)
        if ai.isolated() { t::SECURITY_AI_ISOLATED } else { t::SECURITY_AI_SHARED },
        if ai.hide_sensitive_sites { t::SECURITY_AI_HIDDEN } else { t::SECURITY_AI_SHOWN },
        if !ai.read_user_tabs || !ai.control_user_tabs { t::SECURITY_AI_BLOCKED } else { t::SECURITY_AI_ALLOWED },
        &if ai.egress_lock_minutes > 0 { t::security_ai_egress(ai.egress_lock_minutes) } else { t::SECURITY_AI_EGRESS_OFF.to_string() },
    );
    vec![
        (t::SECURITY_VERSION_TITLE, version),
        (t::SECURITY_VAULT_TITLE, vault),
        (t::SECURITY_NET_TITLE, net),
        (t::SECURITY_SB_TITLE, sb),
        (t::SECURITY_AI_TITLE, vec![t::SECURITY_AI_SOCKET.to_string(), summary]),
    ]
}

/// 상태만 보여 주는 칸(바꾸는 양식이 없다).
fn render_security(h: &mut String, m: &Model) {
    let _ = write!(h, "<section id=\"security\"><h2>{}</h2><p class=\"note\">{}</p><ul class=\"rows\">", esc(t::SECURITY_TITLE), esc(t::SECURITY_DESC));
    for (title, lines) in security_items(m) {
        let lines: String = lines.iter().map(|l| format!("<i>{}</i>", esc(l))).collect();
        let _ = write!(h, "<li><span class=\"t\"><b>{}</b>{lines}</span></li>", esc(title));
    }
    h.push_str("</ul></section>");
}

fn render_never(h: &mut String, m: &Model) {
    let _ = write!(
        h,
        "<section id=\"never\"><h2>{}</h2><p class=\"note\">{}</p><p class=\"note\">{}</p>",
        esc(t::NEVER_TITLE),
        esc(t::NEVER_DESC),
        esc(t::NEVER_TIP)
    );
    if m.prefs.never_freeze.is_empty() {
        let _ = write!(h, "<p class=\"note\">{}</p>", esc(t::NEVER_EMPTY));
    } else {
        h.push_str("<ul class=\"rows\">");
        for d in &m.prefs.never_freeze {
            let _ = write!(
                h,
                "<li><span class=\"t\">{}</span>{}<input type=\"hidden\" name=\"d\" value=\"{}\"><button class=\"ghost\" type=\"submit\">{}</button></form></li>",
                esc(d),
                form_open(&m.base, "never-remove", &m.token, "inline"),
                esc(d),
                esc(t::NEVER_REMOVE)
            );
        }
        h.push_str("</ul>");
    }
    let _ = write!(
        h,
        "{}<input type=\"text\" name=\"d\" placeholder=\"{}\" maxlength=\"300\" required><button type=\"submit\">{}</button></form></section>",
        form_open(&m.base, "never-add", &m.token, "inline"),
        esc(t::NEVER_PLACEHOLDER),
        esc(t::NEVER_ADD)
    );
}

fn render_live(h: &mut String, m: &Model) {
    let _ = write!(h, "<section id=\"live\"><h2>{}</h2><p class=\"note\">{}</p>", esc(t::LIVE_TITLE), esc(t::LIVE_DESC));
    // 자동 감지 켜고 끄기(기본은 켬). 끈 동안에는 목록이 남아 있어도 동결을 막지 않는다(`UserPrefs::detect_live_apps`)
    let _ = write!(
        h,
        "{}<label class=\"opt\"><input type=\"checkbox\" name=\"detect\" value=\"1\"{}><span><b>{}</b><i>{}</i></span></label><p><button type=\"submit\">{}</button></p></form>",
        form_open(&m.base, "live-detect", &m.token, ""),
        if m.prefs.detect_live_apps { " checked" } else { "" },
        esc(t::LIVE_DETECT_LABEL),
        esc(t::LIVE_DETECT_DESC),
        esc(t::SAVE)
    );
    if !m.prefs.detect_live_apps && !m.live.is_empty() {
        let _ = write!(h, "<p class=\"note\">{}</p>", esc(t::LIVE_DETECT_OFF_NOTE));
    }
    if m.live.is_empty() {
        let _ = write!(h, "<p class=\"note\">{}</p>", esc(t::LIVE_EMPTY));
    } else {
        h.push_str("<ul class=\"rows\">");
        for (host, e) in &m.live {
            let reason = match e.reason {
                Reason::TitleWhileHidden => t::LIVE_REASON_TITLE,
                Reason::Notifications => t::LIVE_REASON_NOTIFICATIONS,
            };
            let _ = write!(
                h,
                "<li><span class=\"t\"><b>{}</b><i>{} · {}</i></span>{}<input type=\"hidden\" name=\"h\" value=\"{}\"><button class=\"ghost\" type=\"submit\">{}</button></form></li>",
                esc(host),
                esc(reason),
                esc(&t::live_seen(&t::ago(m.now, e.seen))),
                form_open(&m.base, "live-forget", &m.token, "inline"),
                esc(host),
                esc(t::LIVE_FORGET)
            );
        }
        let _ = write!(h, "</ul><p class=\"note\">{}</p>", esc(t::LIVE_NOTE));
    }
    h.push_str("</section>");
}

/// 고를 수 있는 값과 그 이름(지금 값이 목록에 없으면 그 값도 끝에 둔다). 설정 화면의 HTML과 크롬 설정 화면 칸(`settings_view`)이 같은 목록을 쓴다.
pub(crate) type Choices = Vec<(u64, String)>;

/// 탭 메모리 한도(MB). 0은 쓰지 않음. 목록에 없는 값(시험이나 옛 설정)이 지금 값이면 그 값을 그대로 보여 준다.
pub(crate) fn budget_choices(cur: u64) -> Choices {
    let mut options: Choices = BUDGET_CHOICES.iter().map(|&mb| (mb, format!("{}{}", t::budget_option(mb), if mb == 500 { t::BUDGET_DEFAULT_MARK } else { "" }))).collect();
    options.push((0, t::BUDGET_OFF.to_string()));
    if cur != 0 && !BUDGET_CHOICES.contains(&cur) {
        options.push((cur, t::budget_current(cur)));
    }
    options
}

/// 쓰지 않은 탭을 사본으로 바꾸는 시간(분): 0은 끔(예산으로만). 목록에 없는 지금 값은 그대로 보여 준다.
pub(crate) fn freeze_after_choices(cur: u64) -> Choices {
    let mut options: Choices = FREEZE_AFTER_CHOICES.iter().map(|&min| (min, t::freeze_after_option(min, min == UserPrefs::default().freeze_after_min))).collect();
    options.push((0, t::FREEZE_AFTER_OFF.to_string()));
    if cur != 0 && !FREEZE_AFTER_CHOICES.contains(&cur) {
        options.push((cur, t::freeze_after_current(cur)));
    }
    options
}

/// 자동 보관을 시작할 탭 수.
pub(crate) fn max_tabs_choices(cur: usize) -> Choices {
    let mut options: Choices = MAX_TABS_CHOICES.iter().map(|&n| (n as u64, t::max_tabs_option(n, n == 30))).collect();
    if !MAX_TABS_CHOICES.contains(&cur) {
        options.push((cur as u64, t::max_tabs_current(cur)));
    }
    options
}

/// 데이터 전송 확인 시간(분). 0은 끔.
pub(crate) fn egress_choices(cur: u64) -> Choices {
    let mut options: Choices = vec![(0, t::EGRESS_OFF.to_string())];
    options.extend(EGRESS_CHOICES.iter().map(|&n| (n, t::egress_option(n))));
    if cur != 0 && !EGRESS_CHOICES.contains(&cur) {
        options.push((cur, t::egress_current(cur)));
    }
    options
}

/// AI가 사용한 탭을 재우지 않는 시간(초). 목록에 없는 지금 값(시험이나 직접 적은 값)은 그대로 보여 준다.
pub(crate) fn busy_choices(cur: u64) -> Choices {
    let mut options: Choices = BUSY_CHOICES.iter().map(|&n| (n, t::busy_option(n, n == crate::settings::DEFAULT_BUSY_SECS))).collect();
    if !BUSY_CHOICES.contains(&cur) {
        options.push((cur, t::busy_current(cur)));
    }
    options
}

fn number_select(h: &mut String, f: NumberField, options: Choices, cur: u64, draft: Option<&Form>) {
    let name = f.name;
    let custom_name = format!("{name}_custom");
    let selected = draft.and_then(|d| field(d, name));
    let custom = selected == Some("custom");
    let _ = write!(h, "<div class=\"field\"><b><label for=\"{name}\">{}</label></b><i>{}</i><select id=\"{name}\" name=\"{name}\">", f.label, f.desc);
    for (n, label) in options {
        let on = selected.map_or(n == cur, |s| s == n.to_string());
        let _ = write!(h, "<option value=\"{n}\"{}>{}</option>", if on { " selected" } else { "" }, esc(&label));
    }
    // Keep raw numeric text: a script-free number input would submit malformed numbers as empty.
    let raw = draft.and_then(|d| field(d, &custom_name)).unwrap_or("");
    let error = draft.filter(|_| custom).and_then(|d| f.parse(d, cur).err());
    let _ = write!(h, "<option value=\"custom\"{}>{}</option></select> <span class=\"custom\"><label><input type=\"text\" inputmode=\"numeric\" name=\"{custom_name}\" aria-label=\"{} ({})\" value=\"{}\"{}> {}</label>", if custom { " selected" } else { "" }, t::CUSTOM, f.label, f.unit, esc(raw), if error.is_some() { " aria-invalid=\"true\" autofocus" } else { "" }, f.unit);
    if let Some(msg) = error {
        let _ = write!(h, "<span class=\"error\" role=\"alert\">{msg}</span>");
    }
    h.push_str("</span></div>");
}

fn render_memory(h: &mut String, m: &Model, draft: Option<&Form>) {
    let on = |name, saved| draft.map_or(saved, |d| checked(d, name));
    let _ = write!(h, "<section id=\"memory\"><h2>{}</h2>{}", esc(t::MEMORY_TITLE), form_open(&m.base, "memory", &m.token, ""));
    number_select(h, BUDGET, budget_choices(m.prefs.budget_mb), m.prefs.budget_mb, draft);
    number_select(h, FREEZE, freeze_after_choices(m.prefs.freeze_after_min), m.prefs.freeze_after_min, draft);
    let _ = write!(
        h,
        "<label class=\"opt\"><input type=\"checkbox\" name=\"deep\" value=\"1\"{}><span><b>{}</b><i>{}</i></span></label>",
        if on("deep", m.prefs.deep_sleep) { " checked" } else { "" },
        esc(t::DEEP_LABEL),
        esc(t::DEEP_DESC),
    );
    // 오래 쓰지 않은 탭의 자동 보관: 기본은 끔.
    let _ = write!(
        h,
        "<label class=\"opt\"><input type=\"checkbox\" name=\"archive\" value=\"1\"{}><span><b>{}</b><i>{}</i></span></label>",
        if on("archive", m.prefs.auto_archive) { " checked" } else { "" },
        esc(t::AUTO_ARCHIVE_LABEL),
        esc(t::AUTO_ARCHIVE_DESC),
    );
    number_select(h, TABS, max_tabs_choices(m.prefs.max_tabs), m.prefs.max_tabs as u64, draft);
    // 메모리 강력 절약 모드: 기본은 끔. 렌더러 상한 같은 스위치는 앱을 다시 시작해야 적용된다(설명에 적는다)
    let _ = write!(
        h,
        "<label class=\"opt\"><input type=\"checkbox\" name=\"strong_mem\" value=\"1\"{}><span><b>{}</b><i>{}</i></span></label><p><button type=\"submit\">{}</button></p></form></section>",
        if on("strong_mem", m.prefs.strong_memory_saving) { " checked" } else { "" },
        esc(t::STRONG_MEM_LABEL),
        esc(t::STRONG_MEM_DESC),
        esc(t::SAVE)
    );
}

/// 앱 밖에서 바뀌어 적용하지 않은 AI 설정 항목의 이름들. 한 칸으로 보이는 두 키(`share_user_profile`, `isolate_workspaces`)가 함께 와도 이름은 한 번만 적는다.
pub(crate) fn ignored_names(ignored: &[&str]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for n in ignored.iter().map(|k| t::ai_item_name(k)) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names.join(", ")
}

/// AI 설정의 켜고 끄는 칸 하나의 지금 값(`t::AI_TOGGLES`의 칸 이름).
pub(crate) fn ai_toggle_on(s: &AgentSettings, key: &str) -> bool {
    match key {
        "read_user_tabs" => s.read_user_tabs,
        "control_user_tabs" => s.user_tabs_controllable(),
        "hide_sensitive_sites" => s.hide_sensitive_sites,
        "hide_user_tab_values" => s.hide_user_tab_values,
        // 격리는 `isolate_workspaces`를 켰거나 예전 설정처럼 `share_user_profile`을 끈 것이다(`AgentSettings::isolated`)
        "isolate_workspaces" => s.isolated(),
        "allow_local_urls" => s.allow_local_urls,
        "allow_eval" => s.allow_eval,
        "inherit_clients" => s.inherit_clients,
        _ => false,
    }
}

fn render_ai(h: &mut String, m: &Model, draft: Option<&Form>) {
    let s = &m.ai.effective;
    let _ = write!(h, "<section id=\"ai\"><h2>{}</h2><p class=\"note\">{}</p>", esc(t::AI_TITLE), esc(t::AI_DESC));
    if !m.ai.ignored.is_empty() {
        let items = ignored_names(&m.ai.ignored);
        let _ = write!(
            h,
            "<div class=\"banner warn\">{}{}<button type=\"submit\">{}</button></form></div>",
            esc(&t::tampered_settings(&items)),
            form_open(&m.base, "ai-reseal", &m.token, ""),
            esc(t::TAMPERED_FIX)
        );
    }
    if m.clients_ignored > 0 {
        let _ = write!(h, "<div class=\"banner warn\">{}</div>", esc(&t::tampered_clients(m.clients_ignored)));
    }
    // 엄격한 AI 보안: 아직 아니면 한 번에 켜는 단추(지금 값 위에 얹는다, `strict_ai`), 이미 그렇다면 알림만
    if is_strict_ai(s) {
        let _ = write!(h, "<ul class=\"rows\"><li><span class=\"t\"><b>{}</b><i>{}</i></span></li></ul>", esc(t::AI_STRICT_TITLE), esc(t::AI_STRICT_ON));
    } else {
        let _ = write!(
            h,
            "<ul class=\"rows\"><li><span class=\"t\"><b>{}</b><i>{}</i></span>{}<button type=\"submit\">{}</button></form></li></ul>",
            esc(t::AI_STRICT_TITLE),
            esc(t::AI_STRICT_DESC),
            form_open(&m.base, "ai-strict", &m.token, "inline"),
            esc(t::AI_STRICT_BUTTON)
        );
    }
    h.push_str(&form_open(&m.base, "ai", &m.token, ""));
    for (key, name, desc) in t::AI_TOGGLES {
        // This page has no scripts: enabling read and saving unlocks the action checkbox.
        let disabled = key == "control_user_tabs" && !draft.map_or(s.user_tabs_visible(), |d| checked(d, "read_user_tabs"));
        let on = draft.map_or_else(|| ai_toggle_on(s, key), |d| checked(d, key));
        let attr = if disabled { " disabled" } else if on { " checked" } else { "" };
        let _ = write!(h, "<label class=\"opt\"><input type=\"checkbox\" name=\"{key}\" value=\"1\"{attr}><span><b>{}</b><i>{}</i></span></label>", esc(name), esc(desc));
    }
    number_select(h, EGRESS, egress_choices(s.egress_lock_minutes), s.egress_lock_minutes, draft);
    number_select(h, BUSY, busy_choices(s.busy_secs), s.busy_secs, draft);
    for (name, label, desc, list) in [
        ("sensitive_sites", t::SENSITIVE_LABEL, t::SENSITIVE_DESC, &s.sensitive_sites),
        ("login_sites", t::LOGIN_LABEL, t::LOGIN_DESC, &s.login_sites),
    ] {
        let _ = write!(h, "<div class=\"field\"><b>{}</b><i>{}</i><textarea name=\"{name}\" rows=\"3\" spellcheck=\"false\">{}</textarea></div>", esc(label), esc(desc), esc(draft.and_then(|d| field(d, name)).unwrap_or(&list.join("\n"))));
    }
    let _ = write!(h, "<p><button type=\"submit\">{}</button></p></form></section>", esc(t::SAVE));
}

fn render_clients(h: &mut String, m: &Model) {
    let _ = write!(h, "<section id=\"clients\"><h2>{}</h2><p class=\"note\">{}</p>", esc(t::PAIR_TITLE), esc(t::PAIR_DESC));
    if m.clients.is_empty() {
        let _ = write!(h, "<p class=\"note\">{}</p>", esc(t::PAIR_EMPTY));
    } else {
        h.push_str("<ul class=\"rows\">");
        for c in &m.clients {
            let _ = write!(
                h,
                "<li><span class=\"t\"><b>{}</b><i>{}</i><i>{}</i><i>{}</i></span>{}<input type=\"hidden\" name=\"id\" value=\"{}\"><button class=\"ghost\" type=\"submit\">{}</button></form></li>",
                esc(&c.program),
                esc(&t::pair_signer(&signer_text(&c.key))),
                esc(&t::pair_path(&c.program_path)),
                esc(&t::pair_when(&t::ago(m.now, c.approved_at))),
                form_open(&m.base, "client-revoke", &m.token, "inline"),
                esc(&c.id),
                esc(t::PAIR_REVOKE)
            );
        }
        h.push_str("</ul>");
    }
    h.push_str("</section>");
}

fn render_wipe(h: &mut String, m: &Model) {
    let _ = write!(
        h,
        "<section id=\"wipe\"><h2>{}</h2><p class=\"note\">{}</p><p><a class=\"button\" href=\"{}?confirm=wipe\">{}</a></p></section>",
        esc(t::WIPE_TITLE),
        esc(t::WIPE_DESC),
        esc(&m.base),
        esc(t::WIPE_BUTTON)
    );
}

/// 지우기 확인 화면: 무엇이 지워지는지 알리고, 누르면 지우는 단추(열쇠가 실린 POST)와 취소 링크를 둔다.
fn render_wipe_confirm(base: &str, token: &str) -> String {
    let mut h = doc_start(t::WIPE_CONFIRM_TITLE);
    let items: String = t::WIPE_CONFIRM_ITEMS.iter().map(|i| format!("<li>{}</li>", esc(i))).collect();
    let _ = write!(
        h,
        "<h1>{}</h1><section><ul>{items}</ul><p class=\"note\">{}</p><div style=\"display:flex;gap:8px\">{}<input type=\"hidden\" name=\"confirm\" value=\"yes\"><button class=\"danger\" type=\"submit\">{}</button></form><a class=\"button\" href=\"{}\">{}</a></div></section></main></body></html>",
        esc(t::WIPE_CONFIRM_TITLE),
        esc(t::WIPE_CONFIRM_NOTE),
        form_open(base, "wipe", token, ""),
        esc(t::WIPE_CONFIRM_YES),
        esc(base),
        esc(t::WIPE_CONFIRM_NO)
    );
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "tabripple://settings/";
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn form(pairs: &[(&str, &str)]) -> Form {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn model() -> Model {
        Model {
            base: B.into(),
            token: TOKEN.into(),
            now: 10_000_000,
            flash: None,
            wipe: WipeView::Idle,
            wipe_until: 0,
            keychain_down: false,
            keychain_ai_down: false,
            vault_down: false,
            security: SecurityStatus { app_version: "0.1.0".into(), engine_version: "Chromium 156.0.8078.88".into(), ..SecurityStatus::default() },
            prefs: UserPrefs { never_freeze: vec!["mail.google.com".into(), "<b>x</b>.com".into()], budget_mb: 500, deep_sleep: true, ..UserPrefs::default() },
            live: vec![("chat.example.com".into(), Entry { reason: Reason::TitleWhileHidden, since: 0, seen: 9_000_000 })],
            ai: SettingsState { effective: AgentSettings::default(), ignored: vec![], locked: true, sealed_on_disk: true },
            clients: vec![Approved {
                id: "1a2b3c4d".into(),
                key: "team:ABCDE12345/com.anthropic.claude-code <- (none)".into(),
                program: "claude".into(),
                program_path: "/Users/me/.local/bin/claude".into(),
                connector: "tabripple".into(),
                approved_at: 6_400_000,
                root_script: None,
            }],
            clients_ignored: 0,
        }
    }

    #[test]
    fn only_post_changes_things_and_get_to_an_action_changes_nothing() {
        let all = ["never-add", "never-remove", "live-forget", "live-detect", "memory", "ai", "ai-reseal", "ai-strict", "client-revoke", "wipe"];
        for a in all {
            let url = format!("{B}{a}");
            assert!(matches!(route(B, "POST", &url), Route::Action(_)), "{a}");
            for m in ["GET", "HEAD", "PUT", "DELETE", "PATCH", "OPTIONS"] {
                assert_eq!(route(B, m, &url), Route::MethodNotAllowed, "{m} {a}");
            }
            // 조회 문자열로 값을 실어 보내도 GET은 그대로 거절한다
            assert_eq!(route(B, "GET", &format!("{url}?t={TOKEN}&confirm=yes")), Route::MethodNotAllowed);
        }
        assert_eq!(route(B, "GET", B), Route::Page { confirm_wipe: false });
        assert_eq!(route(B, "GET", &format!("{B}?confirm=wipe")), Route::Page { confirm_wipe: true });
        // 화면 자체에는 POST가 없다
        assert_eq!(route(B, "POST", B), Route::MethodNotAllowed);
        assert_eq!(route(B, "GET", &format!("{B}nope")), Route::NotFound);
        assert_eq!(route(B, "GET", "tabripple://archive/"), Route::NotFound);
        assert_eq!(route(B, "POST", "tabripple://frozen/x/revive"), Route::NotFound);
    }

    #[test]
    fn the_token_must_match_exactly() {
        assert!(token_matches(Some(TOKEN), TOKEN));
        assert!(!token_matches(None, TOKEN));
        assert!(!token_matches(Some(""), TOKEN));
        assert!(!token_matches(Some("0123456789abcdef0123456789abcdee"), TOKEN));
        assert!(!token_matches(Some(&TOKEN[..31]), TOKEN));
        assert!(!token_matches(Some(&format!("{TOKEN}0")), TOKEN));
        assert!(!token_matches(Some(TOKEN), ""));
        assert!(!token_matches(Some(""), ""));
    }

    #[test]
    fn domains_are_normalized_or_refused() {
        assert_eq!(normalize_domain("Mail.Example.COM").as_deref(), Some("mail.example.com"));
        assert_eq!(normalize_domain("https://Mail.Example.com/inbox?x=1").as_deref(), Some("mail.example.com"));
        assert_eq!(normalize_domain("*.example.com").as_deref(), Some("example.com"));
        assert_eq!(normalize_domain("  example.com:8080/x ").as_deref(), Some("example.com"));
        assert_eq!(normalize_domain("localhost").as_deref(), Some("localhost"));
        assert_eq!(normalize_domain("한국.kr").as_deref(), Some("xn--3e0b707e.kr"));
        for bad in ["", "   ", "example", "a b.com", "<script>.com", "exa\nmple.com", "http://", "https://:80", &"a".repeat(260)] {
            assert_eq!(normalize_domain(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn custom_count_below_the_archive_minimum_is_rejected_not_clamped() {
        let f = form(&[("budget", "500"), ("max_tabs", "custom"), ("max_tabs_custom", "4")]);
        assert_eq!(memory_from_form(&f, &UserPrefs::default()).unwrap_err(), "5~500개 사이의 값을 입력해 주세요.");
    }

    #[test]
    fn the_memory_form_reads_the_budget_and_switches() {
        let cur = UserPrefs { never_freeze: vec!["a.com".into()], budget_mb: 500, deep_sleep: true, ..UserPrefs::default() };
        let p = memory_from_form(&form(&[("budget", "800"), ("deep", "1")]), &cur).unwrap();
        assert_eq!((p.budget_mb, p.deep_sleep, p.never_freeze.clone()), (800, true, vec!["a.com".to_string()]));
        // 체크 상자를 끄면 양식에 빠진다
        assert!(!memory_from_form(&form(&[("budget", "0")]), &cur).unwrap().deep_sleep);
        assert_eq!(memory_from_form(&form(&[("budget", "0")]), &cur).unwrap().budget_mb, 0);
        for bad in ["", "abc", "-1", "199", "99999999999999999999"] {
            assert!(memory_from_form(&form(&[("budget", bad)]), &cur).is_err(), "{bad:?}");
        }
        assert!(memory_from_form(&form(&[]), &cur).is_err());
        // 목록에 없는 지금 값은 그대로 다시 저장할 수 있다
        let odd = UserPrefs { budget_mb: 700, ..cur.clone() };
        assert_eq!(memory_from_form(&form(&[("budget", "700")]), &odd).unwrap().budget_mb, 700);
    }

    #[test]
    fn the_memory_form_keeps_freeze_presets_and_off() {
        let cur = UserPrefs::default();
        assert_eq!(cur.freeze_after_min, 10);
        for ok in [1u64, 3, 5, 10, 30, 0] {
            let p = memory_from_form(&form(&[("budget", "500"), ("freeze_after", &ok.to_string())]), &cur).unwrap();
            assert_eq!(p.freeze_after_min, ok);
        }
        let kept = UserPrefs { freeze_after_min: 3, ..cur.clone() };
        assert_eq!(memory_from_form(&form(&[("budget", "500")]), &kept).unwrap().freeze_after_min, 3, "a missing field keeps the current value");
        for bad in ["", "abc", "-1", "1441", "99999999999999999999"] {
            assert!(memory_from_form(&form(&[("budget", "500"), ("freeze_after", bad)]), &cur).is_err(), "{bad:?}");
        }
        let odd = UserPrefs { freeze_after_min: 7, ..cur };
        assert_eq!(memory_from_form(&form(&[("budget", "500"), ("freeze_after", "7")]), &odd).unwrap().freeze_after_min, 7);
    }

    #[test]
    fn the_memory_form_turns_auto_archive_on_and_keeps_its_cap() {
        let cur = UserPrefs::default();
        assert!(!cur.auto_archive && cur.max_tabs == 30, "archiving is opt-in");
        let on = memory_from_form(&form(&[("budget", "500"), ("archive", "1"), ("max_tabs", "50")]), &cur).unwrap();
        assert!(on.auto_archive && on.max_tabs == 50);
        let off = memory_from_form(&form(&[("budget", "500"), ("max_tabs", "50")]), &on).unwrap();
        assert!(!off.auto_archive && off.max_tabs == 50, "the unchecked box is a real off; the cap is remembered");
        assert_eq!(memory_from_form(&form(&[("budget", "500"), ("archive", "1")]), &on).unwrap().max_tabs, 50, "a missing cap keeps the current one");
        for bad in ["", "abc", "0", "-5", "4", "501"] {
            assert!(memory_from_form(&form(&[("budget", "500"), ("max_tabs", bad)]), &cur).is_err(), "{bad:?}");
        }
        let odd = UserPrefs { max_tabs: 7, ..cur };
        assert_eq!(memory_from_form(&form(&[("budget", "500"), ("max_tabs", "7")]), &odd).unwrap().max_tabs, 7);
    }

    #[test]
    fn the_ai_form_maps_checkboxes_lists_and_keeps_unlisted_values() {
        let cur = AgentSettings { busy_secs: 12, snapshot_max_chars: 777, ..AgentSettings::default() };
        let f = form(&[
            ("read_user_tabs", "1"),
            ("allow_eval", "1"),
            ("egress", "30"),
            ("sensitive_sites", "a.com\n\n  b.com/admin \r\na.com\n"),
            ("login_sites", ""),
        ]);
        let s = ai_from_form(&f, &cur).unwrap();
        assert!(s.read_user_tabs && s.allow_eval);
        assert!(!s.control_user_tabs && !s.hide_sensitive_sites && !s.allow_local_urls);
        assert!(!s.isolated() && s.share_user_profile && !s.isolate_workspaces, "an unchecked isolation box means the user's profile is shared");
        assert_eq!(s.egress_lock_minutes, 30);
        assert_eq!(s.sensitive_sites, vec!["a.com", "b.com/admin"]);
        assert!(s.login_sites.is_empty());
        assert_eq!((s.busy_secs, s.snapshot_max_chars), (12, 777));
        // 체크 상자가 모두 빠지면 모두 꺼진 설정이다(꺼진 상자는 양식에 실리지 않는다)
        let none = ai_from_form(&form(&[("egress", "0")]), &cur).unwrap();
        assert!(!none.read_user_tabs && !none.allow_eval);
        assert_eq!(ai_from_form(&form(&[("egress", "5")]), &cur).unwrap().egress_lock_minutes, 5);
        assert!(ai_from_form(&form(&[]), &cur).is_err());
        assert!(ai_from_form(&form(&[("egress", "0"), ("login_sites", "bad\u{7}line")]), &cur).is_err());
        let many: String = (0..201).map(|i| format!("s{i}.com\n")).collect();
        assert!(ai_from_form(&form(&[("egress", "0"), ("login_sites", &many)]), &cur).is_err());
        // 지금 값이 목록에 없는 시간이면 그대로 둘 수 있다
        let odd = AgentSettings { egress_lock_minutes: 7, ..AgentSettings::default() };
        assert_eq!(ai_from_form(&form(&[("egress", "7")]), &odd).unwrap().egress_lock_minutes, 7);
    }

    #[test]
    fn revoking_read_revokes_action_in_both_forms_and_restoring_read_does_not_grant_action() {
        let mut m = model();
        let off = merge_only(ai_form_of(&m.ai.effective), &form(&[]), &["read_user_tabs".into()]);
        let saved = ai_from_form(&off, &m.ai.effective).unwrap();
        assert!(!saved.read_user_tabs && !saved.control_user_tabs);
        // Older files may still have the control bit set.
        m.ai.effective.read_user_tabs = false;
        assert!(render(&m).contains("name=\"control_user_tabs\" value=\"1\" disabled"));
        let view = crate::settings_view::view(&m);
        let row = view["cards"].as_array().unwrap().iter().flat_map(|c| c["rows"].as_array().unwrap()).find(|r| r["name"] == "control_user_tabs").unwrap();
        assert_eq!((&row["on"], &row["disabled"]), (&serde_json::Value::Bool(false), &serde_json::Value::Bool(true)));
        let on = merge_only(ai_form_of(&m.ai.effective), &form(&[("read_user_tabs", "1")]), &["read_user_tabs".into()]);
        let read_only = ai_from_form(&on, &m.ai.effective).unwrap();
        assert!(read_only.read_user_tabs && !read_only.control_user_tabs);
    }

    /// "AI 작업 창 분리" 한 칸이 두 값(`isolate_workspaces`, 예전 설정이 읽는 `share_user_profile`)을 함께 맞춰 저장하고, 화면은 `isolated()`를 보여 준다.
    #[test]
    fn one_isolation_box_sets_both_fields_and_shows_the_effective_value() {
        let cur = AgentSettings::default();
        let on = ai_from_form(&form(&[("isolate_workspaces", "1"), ("egress", "0")]), &cur).unwrap();
        assert!(on.isolate_workspaces && !on.share_user_profile && on.isolated());
        let off = ai_from_form(&form(&[("egress", "0")]), &on).unwrap();
        assert!(!off.isolate_workspaces && off.share_user_profile && !off.isolated());
        // 화면에는 칸이 하나뿐이다
        let html = render(&model());
        assert_eq!(html.matches("name=\"isolate_workspaces\"").count(), 1);
        assert!(!html.contains("name=\"share_user_profile\"") && !html.contains("내 로그인 상태 사용"));
        assert!(!html.contains("name=\"isolate_workspaces\" value=\"1\" checked"));
        // 어느 쪽으로 격리돼 있어도 켜진 칸으로 보인다: 새 설정(isolate_workspaces), 예전 설정 파일(share_user_profile: false)
        for iso in [AgentSettings { isolate_workspaces: true, ..AgentSettings::default() }, AgentSettings { share_user_profile: false, ..AgentSettings::default() }] {
            let mut m = model();
            m.ai.effective = iso;
            assert!(render(&m).contains("name=\"isolate_workspaces\" value=\"1\" checked"));
        }
        // 앱 밖에서 바뀐 항목 알림은 같은 칸의 이름을 한 번만 적는다
        let mut m = model();
        m.ai.ignored = vec!["share_user_profile", "isolate_workspaces"];
        let html = render(&m);
        assert_eq!(html.matches("AI 작업 창 분리").count(), 2, "the toggle label and one notice entry");
    }

    #[test]
    fn signers_are_read_from_the_client_key() {
        assert_eq!(signer_text("team:ABCDE12345/com.anthropic.claude-code <- (none)"), "개발자 서명 (팀 ABCDE12345, com.anthropic.claude-code)");
        assert_eq!(signer_text("path:/x/tabripple <- team:T1/com.openai.codex"), "개발자 서명 (팀 T1, com.openai.codex)");
        assert_eq!(signer_text("path:/x/tabripple <- apple:com.apple.Terminal"), "Apple 서명 (com.apple.Terminal)");
        assert_eq!(signer_text("path:/x/tabripple <- path:/usr/bin/node script:/a/b.js"), "개발자 서명 없음");
        assert_eq!(signer_text("path:/bin/x <- (none)"), "개발자 서명 없음");
    }

    #[test]
    fn the_page_has_no_script_posts_with_the_token_and_escapes_values() {
        let html = render(&model());
        assert!(!html.contains("<script") && !html.contains("onclick") && !html.contains("javascript:"));
        // 값은 모두 이스케이프한다
        assert!(html.contains("&lt;b&gt;x&lt;/b&gt;.com") && !html.contains("<b>x</b>.com"));
        // 바꾸는 양식은 모두 POST이고 열쇠가 실린다: 양식 수 = 열쇠 수
        let forms = html.matches("<form ").count();
        // 기본 AI 설정은 엄격하지 않아 "엄격한 보안 적용" 양식이 하나 더 있다
        assert_eq!(forms, 9);
        assert_eq!(html.matches("method=\"post\"").count(), forms);
        assert_eq!(html.matches(&format!("name=\"t\" value=\"{TOKEN}\"")).count(), forms);
        assert!(!html.contains("method=\"get\""));
        // 실제 값: 목록, 선택한 예산, 켜진 상자, 허용한 프로그램
        assert!(html.contains("mail.google.com") && html.contains("chat.example.com") && html.contains("16분 전"));
        assert!(html.contains("<option value=\"500\" selected>500MB (기본)</option>"));
        assert!(html.contains("name=\"deep\" value=\"1\" checked"));
        assert!(html.contains("name=\"read_user_tabs\" value=\"1\" checked") && !html.contains("name=\"hide_sensitive_sites\" value=\"1\" checked"));
        // 새 기본값: 내 탭 조작, 로컬 파일 열기, 자바스크립트 실행이 켜져 있다
        assert!(["control_user_tabs", "allow_local_urls", "allow_eval"].iter().all(|k| html.contains(&format!("name=\"{k}\" value=\"1\" checked"))));
        assert!(html.contains("claude") && html.contains("/Users/me/.local/bin/claude") && html.contains("개발자 서명 (팀 ABCDE12345") && html.contains("name=\"id\" value=\"1a2b3c4d\""));
        // 지우기 확인으로 가는 링크는 GET이지만 아무것도 지우지 않는다
        assert!(html.contains("href=\"tabripple://settings/?confirm=wipe\""));
    }

    #[test]
    fn the_page_shows_what_is_stored_not_defaults() {
        let mut m = model();
        m.prefs = UserPrefs { never_freeze: vec![], budget_mb: 0, deep_sleep: false, freeze_after_min: 3, auto_archive: true, max_tabs: 75, strong_memory_saving: true, detect_live_apps: false, ..UserPrefs::default() };
        m.live.clear();
        m.clients.clear();
        m.ai.effective = AgentSettings { allow_eval: false, hide_user_tab_values: true, read_user_tabs: false, egress_lock_minutes: 45, sensitive_sites: vec!["a.com".into(), "b.com".into()], ..AgentSettings::default() };
        let html = render(&m);
        assert!(html.contains(t::NEVER_EMPTY) && html.contains(t::LIVE_EMPTY) && html.contains(t::PAIR_EMPTY));
        assert!(html.contains("<option value=\"0\" selected>"));
        assert!(html.contains("<option value=\"3\" selected>3분 후</option>") && html.contains(t::FREEZE_AFTER_LABEL) && html.contains(t::FREEZE_AFTER_OFF));
        m.prefs.freeze_after_min = 0;
        assert!(render(&m).contains(&format!("<option value=\"0\" selected>{}</option>", t::FREEZE_AFTER_OFF)));
        m.prefs.freeze_after_min = 7;
        assert!(render(&m).contains("<option value=\"7\" selected>현재 값 7분 후</option>"));
        m.prefs.freeze_after_min = 3;
        assert!(!html.contains("name=\"deep\" value=\"1\" checked"));
        assert!(html.contains("name=\"hide_user_tab_values\" value=\"1\" checked") && !html.contains("name=\"allow_eval\" value=\"1\" checked") && !html.contains("name=\"read_user_tabs\" value=\"1\" checked"));
        assert!(html.contains("<option value=\"45\" selected>현재 값 45분</option>"));
        assert!(html.contains(">a.com\nb.com</textarea>"));
        // 목록에 없는 예산도 지금 값으로 보인다
        m.prefs.budget_mb = 700;
        assert!(render(&m).contains("<option value=\"700\" selected>현재 값 700MB</option>"));
        // 자동 보관: 켠 상태와 목록에 없는 탭 수가 그대로 보인다. 기본(끔)은 체크가 없고 30개가 고른 값이다
        assert!(html.contains("name=\"archive\" value=\"1\" checked") && html.contains("<option value=\"75\" selected>현재 값 75개</option>"));
        let d = render(&model());
        assert!(!d.contains("name=\"archive\" value=\"1\" checked") && d.contains("name=\"archive\"") && d.contains("<option value=\"30\" selected>30개 (기본)</option>"), "default view");
    }

    /// 메모리 강력 절약 모드는 기본이 꺼져 있고, 체크 상자를 켜면 켜진다(양식에 빠지면 끔). 저장된 값이 그대로 보인다.
    #[test]
    fn the_memory_form_turns_strong_memory_saving_on_and_the_page_shows_it() {
        let cur = UserPrefs::default();
        assert!(!cur.strong_memory_saving, "strong memory saving is opt-in");
        assert!(!render(&model()).contains("name=\"strong_mem\" value=\"1\" checked") && render(&model()).contains("name=\"strong_mem\""), "default view: unchecked box");
        let on = memory_from_form(&form(&[("budget", "500"), ("strong_mem", "1")]), &cur).unwrap();
        assert!(on.strong_memory_saving);
        let off = memory_from_form(&form(&[("budget", "500")]), &on).unwrap();
        assert!(!off.strong_memory_saving, "the unchecked box is a real off");
        // 다른 칸은 그대로 두고 이 칸만 바뀐다
        assert_eq!((on.budget_mb, on.never_freeze.clone()), (cur.budget_mb, cur.never_freeze.clone()));
        let mut m = model();
        m.prefs = on;
        let html = render(&m);
        assert!(html.contains("name=\"strong_mem\" value=\"1\" checked") && html.contains(t::STRONG_MEM_LABEL) && html.contains("앱을 다시 시작하면 적용돼요"));
    }

    #[test]
    fn notices_for_keychain_tampering_and_wipe_results() {
        let mut m = model();
        m.keychain_down = true;
        m.keychain_ai_down = true;
        m.ai.ignored = vec!["allow_eval", "login_sites"];
        m.clients_ignored = 2;
        m.flash = Some(Flash::warn("<저장 실패>"));
        m.wipe = WipeView::Done(WipeReport { copies: 3, archived: 4, placeholders: 5, live_apps: 6, incomplete: false });
        let html = render(&m);
        assert!(html.contains(t::KEYCHAIN_DOWN) && html.contains(t::KEYCHAIN_DOWN_AI));
        assert!(html.contains("자바스크립트 직접 실행, 내 로그인 상태를 사용할 수 있는 사이트"));
        assert!(html.contains(&format!("action=\"{B}ai-reseal\"")));
        assert!(html.contains("허용하지 않은 프로그램 2개"));
        assert!(html.contains("&lt;저장 실패&gt;") && html.contains("banner warn"));
        for want in ["탭 사본 3개", "보관함 항목 4개", "제목과 주소만 보이는 화면으로 바꾼 탭 5개", "자동 감지한 사이트 6개"] {
            assert!(html.contains(want), "{want}");
        }
        // 지우는 중에는 결과가 나올 때까지 다시 불러온다
        m.wipe = WipeView::Running;
        let html = render(&m);
        assert!(html.contains("<meta http-equiv=\"refresh\" content=\"1\">") && html.contains(t::WIPE_RUNNING));
        assert!(!render(&model()).contains("http-equiv"));
    }

    #[test]
    fn the_wipe_confirm_page_posts_the_token_and_the_confirmation() {
        let html = render_wipe_confirm(B, TOKEN);
        assert!(!html.contains("<script"));
        assert!(html.contains("method=\"post\"") && html.contains(&format!("action=\"{B}wipe\"")) && html.contains(&format!("name=\"t\" value=\"{TOKEN}\"")));
        assert!(html.contains("name=\"confirm\" value=\"yes\""));
        for item in t::WIPE_CONFIRM_ITEMS {
            assert!(html.contains(item));
        }
        assert!(html.contains("tabripple://settings/\">취소</a>"));
    }

    #[test]
    fn the_ai_form_keeps_busy_presets_and_the_page_shows_the_stored_one() {
        let cur = AgentSettings::default();
        assert_eq!(cur.busy_secs, 300);
        for ok in BUSY_CHOICES {
            assert_eq!(ai_from_form(&form(&[("egress", "0"), ("busy", &ok.to_string())]), &cur).unwrap().busy_secs, ok);
        }
        let kept = AgentSettings { busy_secs: 900, ..cur.clone() };
        assert_eq!(ai_from_form(&form(&[("egress", "0")]), &kept).unwrap().busy_secs, 900, "a missing field keeps the current value");
        for bad in ["", "abc", "-1", "0", "30", "301", "99999999999999999999"] {
            assert!(ai_from_form(&form(&[("egress", "0"), ("busy", bad)]), &cur).is_err(), "{bad:?}");
        }
        let odd = AgentSettings { busy_secs: 7, ..cur };
        assert_eq!(ai_from_form(&form(&[("egress", "0"), ("busy", "7")]), &odd).unwrap().busy_secs, 7);
        // 화면: 기본값, 목록의 다른 값, 목록에 없는 값(초·분)
        let html = render(&model());
        assert!(html.contains(t::BUSY_LABEL) && html.contains("<option value=\"300\" selected>5분 (기본)</option>") && html.contains("<option value=\"1800\">30분</option>"));
        let mut m = model();
        m.ai.effective.busy_secs = 900;
        assert!(render(&m).contains("<option value=\"900\" selected>15분</option>"));
        m.ai.effective.busy_secs = 7;
        assert!(render(&m).contains("<option value=\"7\" selected>7초 (현재 값)</option>"));
        m.ai.effective.busy_secs = 120;
        assert!(render(&m).contains("<option value=\"120\" selected>2분 (현재 값)</option>"));
    }

    /// 계속 갱신되는 사이트의 자동 감지는 체크 상자 하나로 켜고 끈다(기본 켬). 끈 동안 목록이 있으면 그 목록이 탭을 지키지 않는다고 알린다.
    #[test]
    fn live_detection_has_its_own_form_and_the_page_shows_the_stored_value() {
        let html = render(&model());
        assert!(html.contains(&format!("action=\"{B}live-detect\"")));
        assert!(html.contains("name=\"detect\" value=\"1\" checked") && !html.contains(t::LIVE_DETECT_OFF_NOTE), "default: on");
        let mut m = model();
        m.prefs.detect_live_apps = false;
        let html = render(&m);
        assert!(html.contains("name=\"detect\" value=\"1\"><span>") && html.contains(t::LIVE_DETECT_OFF_NOTE));
        // 목록이 비었으면 따로 알리지 않는다
        m.live.clear();
        assert!(!render(&m).contains(t::LIVE_DETECT_OFF_NOTE));
    }

    /// 사용자가 정하는 값(`prefs.json`의 `UserPrefs`, `agent.json`의 `AgentSettings`)은 모두 이 화면의 양식 칸이 있다. 새 값을 더하면 이 표에 칸을 적어야 하고,
    /// 화면에 두지 않는 값은 까닭과 함께 아래 목록에 적어야 한다(빠뜨린 채 지나가지 않게).
    #[test]
    fn every_user_setting_has_a_field_on_the_page() {
        // 화면에 두지 않는 값과 까닭
        const NOT_ON_PAGE: [(&str, &str); 3] = [
            ("never_freeze_clock", "sync metadata, not a user choice"),
            ("snapshot_max_chars", "AI programs pass their own max_chars per call; this is only the protocol default, not a user choice"),
            ("share_user_profile", "shown as the single isolate_workspaces box (one value is the inverse of the other)"),
        ];
        fn field_of(key: &str) -> Option<&str> {
            Some(match key {
                // prefs.json
                "never_freeze" => "d",
                "budget_mb" => "budget",
                "deep_sleep" => "deep",
                "freeze_after_min" => "freeze_after",
                "auto_archive" => "archive",
                "max_tabs" => "max_tabs",
                "strong_memory_saving" => "strong_mem",
                "detect_live_apps" => "detect",
                // agent.json
                "egress_lock_minutes" => "egress",
                "busy_secs" => "busy",
                "sensitive_sites" | "login_sites" => key,
                k if t::AI_TOGGLES.iter().any(|(name, _, _)| *name == k) => key,
                _ => return None,
            })
        }
        let html = render(&model());
        let keys = |v: serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        let mut all = keys(serde_json::to_value(UserPrefs::default()).unwrap());
        all.extend(keys(serde_json::to_value(AgentSettings::default()).unwrap()));
        for key in all {
            if NOT_ON_PAGE.iter().any(|(k, _)| *k == key) {
                continue;
            }
            let name = field_of(&key).unwrap_or_else(|| panic!("{key} is a user setting with no field on the settings page (add one, or list it in NOT_ON_PAGE with the reason)"));
            assert!(html.contains(&format!("name=\"{name}\"")), "{key}: the page has no field named {name}");
        }
    }

    /// 크롬 설정 화면의 탭리플 칸(`settings_view`)도 이 화면과 같은 칸 이름·같은 저장된 값·같은 목록을 그린다.
    #[test]
    fn the_chrome_view_has_every_field_with_the_stored_values() {
        let mut m = model();
        m.prefs.budget_mb = 800;
        m.prefs.max_tabs = 77;
        m.ai.effective.busy_secs = 7;
        m.ai.effective.sensitive_sites = vec!["bank.example".into(), "*.pay.example".into()];
        m.ai.ignored = vec!["allow_eval"];
        m.wipe = WipeView::Running;
        let v = crate::settings_view::view(&m);
        let rows: Vec<&serde_json::Value> = v["cards"].as_array().unwrap().iter().flat_map(|c| c["rows"].as_array().unwrap()).collect();
        let field = |name: &str| rows.iter().find(|r| r["name"] == name).copied();
        // 양식 칸은 이 화면의 HTML과 같은 이름이다(목록 항목·추가 칸은 단추의 칸으로)
        let html = render(&m);
        for r in &rows {
            if let Some(name) = r["name"].as_str() {
                assert!(html.contains(&format!("name=\"{name}\"")), "{name}");
            }
        }
        assert_eq!(field("deep").unwrap()["on"], true);
        assert_eq!(field("archive").unwrap()["on"], false);
        let selected = |name: &str| field(name).unwrap()["options"].as_array().unwrap().iter().filter(|o| o["selected"] == true).map(|o| (o["value"].as_str().unwrap().to_string(), o["label"].as_str().unwrap().to_string())).collect::<Vec<_>>();
        assert_eq!(selected("budget"), vec![("800".to_string(), "800MB".to_string())]);
        assert_eq!(selected("max_tabs"), vec![("77".to_string(), t::max_tabs_current(77))]);
        assert_eq!(selected("busy"), vec![("7".to_string(), "7초 (현재 값)".to_string())]);
        assert_eq!(field("sensitive_sites").unwrap()["value"], "bank.example\n*.pay.example");
        for (key, _, _) in t::AI_TOGGLES {
            assert_eq!(field(key).unwrap()["on"], ai_toggle_on(&m.ai.effective, key), "{key}");
        }
        // 목록 항목은 이 화면의 단추와 같은 주소·값을 보낸다
        let item = rows.iter().find(|r| r["kind"] == "item" && r["title"] == "mail.google.com").unwrap();
        assert_eq!(item["button"]["action"], "never-remove");
        assert_eq!(item["button"]["fields"]["d"], "mail.google.com");
        let client = rows.iter().find(|r| r["kind"] == "item" && r["title"] == "claude").unwrap();
        assert_eq!(client["button"]["fields"]["id"], "1a2b3c4d");
        // 앱 밖에서 바뀐 설정, 지우는 중
        assert!(rows.iter().any(|r| r["kind"] == "warn" && r["button"]["action"] == "ai-reseal"));
        assert!(rows.iter().any(|r| r["kind"] == "note" && r["text"] == t::WIPE_RUNNING));
        assert_eq!(rows.iter().find(|r| r["kind"] == "wipe").unwrap()["disabled"], true);
        // 모든 칸이 실제로 바꾸는 주소로 이어진다
        for r in &rows {
            if let Some(a) = r["button"]["action"].as_str() {
                assert!(Action::from_path(a).is_some(), "{a}");
            }
            if let Some(f) = r["form"].as_str() {
                assert!(Action::from_path(f).is_some(), "{f}");
            }
        }
    }

    #[test]
    fn every_korean_item_name_is_known() {
        for k in ["egress_lock_minutes", "sensitive_sites", "login_sites"] {
            assert_ne!(t::ai_item_name(k), k);
        }
        for (key, name, _) in t::AI_TOGGLES {
            assert_eq!(t::ai_item_name(key), name);
        }
        assert_eq!(t::ai_item_name("unknown_key"), "unknown_key");
    }

    /// 크롬 설정 화면 칸의 id(`?tabripple=<id>`, 앱이 예전 주소의 앵커를 옮길 때 쓰는 목록)는 그리는 칸과 예전 화면의 칸 앵커와 같다.
    #[test]
    fn card_ids_match_the_chrome_view_and_the_old_page_anchors() {
        let v = crate::settings_view::view(&model());
        let ids: Vec<&str> = v["cards"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, crate::chrome_settings::CARD_IDS);
        let page = render(&model());
        for id in crate::chrome_settings::CARD_IDS {
            assert!(page.contains(&format!("<section id=\"{id}\">")), "{id}");
        }
    }

    /// 칸 하나만 바꾸는 저장(크롬 설정 화면 칸, 중간 4): 나머지 칸은 저장된 값 그대로라, 다른 창에서 바꾼 값이 이 창의 낡은 화면 값으로 되돌아가지 않는다.
    #[test]
    fn saving_one_field_keeps_every_other_stored_value() {
        // 지금 값으로 만든 양식은 그대로 같은 값이 된다(바꾸지 않은 칸이 바뀌지 않는다)
        let ai = AgentSettings {
            read_user_tabs: false,
            control_user_tabs: false,
            allow_eval: false,
            isolate_workspaces: true,
            share_user_profile: false,
            egress_lock_minutes: 30,
            busy_secs: 900,
            sensitive_sites: vec!["bank.example".into(), "*.corp.test".into()],
            login_sites: vec!["mail.example".into()],
            ..AgentSettings::default()
        };
        assert_eq!(ai_from_form(&ai_form_of(&ai), &ai).unwrap(), ai);
        let prefs = UserPrefs { budget_mb: 1200, freeze_after_min: 10, deep_sleep: false, auto_archive: true, max_tabs: 50, strong_memory_saving: true, never_freeze: vec!["a.com".into()], ..UserPrefs::default() };
        assert_eq!(memory_from_form(&memory_form_of(&prefs), &prefs).unwrap(), prefs);

        // 켜고 끄기 하나: 끈 칸은 값을 싣지 않는다(양식처럼). 다른 칸(다른 창에서 끈 allow_eval 등)은 그대로
        let off = merge_only(ai_form_of(&ai), &form(&[]), &["hide_sensitive_sites".to_string()]);
        let on = merge_only(ai_form_of(&ai), &form(&[("hide_user_tab_values", "1")]), &["hide_user_tab_values".to_string()]);
        assert_eq!(ai_from_form(&off, &ai).unwrap(), ai, "turning an already-off switch off changes nothing else");
        assert_eq!(ai_from_form(&on, &ai).unwrap(), AgentSettings { hide_user_tab_values: true, ..ai.clone() });
        let read = merge_only(ai_form_of(&ai), &form(&[("read_user_tabs", "1"), ("allow_eval", "1")]), &["read_user_tabs".to_string()]);
        assert!(!ai_from_form(&read, &ai).unwrap().allow_eval, "a field not named in only is never taken from the sent form");
        // 고르기 하나, 목록 저장(여러 줄 목록만)
        let busy = merge_only(ai_form_of(&ai), &form(&[("busy", "60")]), &["busy".to_string()]);
        assert_eq!(ai_from_form(&busy, &ai).unwrap(), AgentSettings { busy_secs: 60, ..ai.clone() });
        let lists = merge_only(ai_form_of(&ai), &form(&[("sensitive_sites", "x.example"), ("login_sites", "")]), &["sensitive_sites".to_string(), "login_sites".to_string()]);
        assert_eq!(ai_from_form(&lists, &ai).unwrap(), AgentSettings { sensitive_sites: vec!["x.example".into()], login_sites: vec![], ..ai.clone() });
        // 메모리: 깊은 잠 하나만 켜면 다른 창에서 고른 예산은 그대로
        let deep = merge_only(memory_form_of(&prefs), &form(&[("deep", "1")]), &["deep".to_string()]);
        assert_eq!(memory_from_form(&deep, &prefs).unwrap(), UserPrefs { deep_sleep: true, ..prefs.clone() });
    }

    /// 엄격한 AI 보안은 다섯 값만 바꾸고(데이터 전송 확인은 15분보다 짧을 때만 늘린다) 사용자의 나머지 값은 그대로 둔다.
    #[test]
    fn the_strict_preset_changes_only_the_strict_fields() {
        let cur = AgentSettings {
            sensitive_sites: vec!["bank.example".into()],
            login_sites: vec!["mail.example".into()],
            busy_secs: 900,
            snapshot_max_chars: 777,
            allow_eval: true,
            allow_local_urls: true,
            inherit_clients: true,
            read_user_tabs: true,
            egress_lock_minutes: 0,
            ..AgentSettings::default()
        };
        assert!(!is_strict_ai(&cur));
        let s = strict_ai(&cur);
        assert!(is_strict_ai(&s) && s.isolated());
        assert_eq!(
            s,
            AgentSettings { isolate_workspaces: true, share_user_profile: false, hide_sensitive_sites: true, hide_user_tab_values: true, control_user_tabs: false, egress_lock_minutes: 15, ..cur.clone() }
        );
        // 이미 더 긴 전송 확인 시간은 줄이지 않는다
        assert_eq!(strict_ai(&AgentSettings { egress_lock_minutes: 60, ..cur.clone() }).egress_lock_minutes, 60);
        // 하나라도 빠지면 엄격하지 않다
        for weak in [
            AgentSettings { control_user_tabs: true, ..s.clone() },
            AgentSettings { egress_lock_minutes: 14, ..s.clone() },
            AgentSettings { share_user_profile: true, ..s.clone() },
            AgentSettings { hide_user_tab_values: false, ..s.clone() },
        ] {
            assert!(!is_strict_ai(&weak));
        }
        // 화면: 엄격하지 않으면 단추(양식), 엄격하면 알림만
        let html = render(&model());
        assert!(html.contains(&format!("action=\"{B}ai-strict\"")) && html.contains(t::AI_STRICT_BUTTON) && !html.contains(t::AI_STRICT_ON));
        let mut m = model();
        m.ai.effective = strict_ai(&m.ai.effective);
        let html = render(&m);
        assert!(!html.contains("ai-strict") && html.contains(t::AI_STRICT_ON));
        let v = crate::settings_view::view(&m);
        let ai = v["cards"].as_array().unwrap().iter().find(|c| c["id"] == "ai").unwrap();
        assert!(ai["rows"].as_array().unwrap().iter().all(|r| r["button"]["action"] != "ai-strict"));
        let v = crate::settings_view::view(&model());
        let ai = v["cards"].as_array().unwrap().iter().find(|c| c["id"] == "ai").unwrap();
        let row = ai["rows"].as_array().unwrap().iter().find(|r| r["button"]["action"] == "ai-strict").unwrap();
        assert_eq!((&row["kind"], &row["title"], &row["button"]["fields"]), (&serde_json::json!("item"), &serde_json::json!(t::AI_STRICT_TITLE), &serde_json::json!({})));
        assert_eq!(crate::settings_view::card_of(Action::AiStrict), "ai");
    }

    /// "보안 및 프라이버시" 칸은 실제 상태를 그대로 보여 준다(키 없는 공개 실험판, 꺼진 세이프 브라우징, 메모리 전용 금고, AI 설정 요약).
    #[test]
    fn the_security_card_reports_the_real_state() {
        let mut m = model();
        let text = |m: &Model| security_items(m).into_iter().flat_map(|(title, lines)| std::iter::once(title.to_string()).chain(lines)).collect::<Vec<_>>();
        let lines = text(&m);
        assert!(lines.contains(&"TabRipple Desktop v0.1.0 · Chromium 156.0.8078.88".to_string()));
        assert!(!lines.contains(&t::SECURITY_VERSION_ALPHA.to_string()));
        assert!(lines.contains(&t::SECURITY_VAULT_ON.to_string()) && lines.contains(&t::SECURITY_NET_NO_SYNC.to_string()));
        assert!(lines.contains(&t::SECURITY_SB_NO_KEY.to_string()) && lines.contains(&t::SECURITY_SB_ADVICE.to_string()));
        // 기본 AI 설정: 공유 프로필, 민감 사이트 표시, 내 탭 조작 허용, 전송 확인 꺼짐
        assert!(lines.contains(&"현재 설정: 작업공간 기본 프로필 공유, 민감 사이트 표시, 사용자 탭 조작 허용, 데이터 반출 잠금 꺼짐".to_string()), "{lines:?}");
        m.security = SecurityStatus { public_alpha: true, device_sync_compiled: true, safebrowsing_available: true, safebrowsing_enabled: Some(false), ..m.security.clone() };
        m.vault_down = true;
        m.ai.effective = strict_ai(&m.ai.effective);
        let lines = text(&m);
        assert!(lines.contains(&t::SECURITY_VERSION_ALPHA.to_string()) && lines.contains(&t::SECURITY_VAULT_DOWN.to_string()) && lines.contains(&t::SECURITY_NET_SYNC.to_string()));
        assert!(lines.contains(&t::SECURITY_SB_USER_OFF.to_string()) && !lines.contains(&t::SECURITY_SB_ADVICE.to_string()));
        assert!(lines.contains(&"현재 설정: 작업공간 격리됨, 민감 사이트 숨김, 사용자 탭 조작 차단, 데이터 반출 잠금 15분".to_string()), "{lines:?}");
        // 키가 있을 때: 읽은 값 그대로(읽지 못했으면 켜져 있다고 하지 않는다), 없을 때: 키 없음 두 줄
        let sb_lines = |m: &Model| security_items(m).into_iter().find(|(title, _)| *title == t::SECURITY_SB_TITLE).unwrap().1;
        for (enabled, want) in [(None, t::SECURITY_SB_CHECKING), (Some(true), t::SECURITY_SB_ON), (Some(false), t::SECURITY_SB_USER_OFF)] {
            m.security.safebrowsing_enabled = enabled;
            assert_eq!(sb_lines(&m), vec![want.to_string()], "{enabled:?}");
        }
        m.security.safebrowsing_available = false;
        for enabled in [None, Some(true), Some(false)] {
            m.security.safebrowsing_enabled = enabled;
            assert_eq!(sb_lines(&m), vec![t::SECURITY_SB_NO_KEY.to_string(), t::SECURITY_SB_ADVICE.to_string()], "{enabled:?}");
        }
        m.security.safebrowsing_available = true;
        m.security.safebrowsing_enabled = Some(true);
        // 기기 동기화 유무에 따라 외부 통신 둘째 줄이 첫 줄과 어긋나지 않는다
        let net_lines = |m: &Model| security_items(m).into_iter().find(|(title, _)| *title == t::SECURITY_NET_TITLE).unwrap().1;
        assert_eq!(net_lines(&m), vec![t::SECURITY_NET_SYNC.to_string(), t::SECURITY_NET_SCOPE_SYNC.to_string()]);
        m.security.device_sync_compiled = false;
        assert_eq!(net_lines(&m), vec![t::SECURITY_NET_NO_SYNC.to_string(), t::SECURITY_NET_SCOPE.to_string()]);
        m.security.device_sync_compiled = true;
        // 이 화면과 크롬 설정 화면 칸이 같은 줄을 그린다(상태 칸에는 단추가 없다)
        let html = render(&m);
        assert!(html.contains("<section id=\"security\">") && html.contains(&esc(t::SECURITY_SB_ON)));
        let v = crate::settings_view::view(&m);
        let card = v["cards"].as_array().unwrap().iter().find(|c| c["id"] == "security").unwrap();
        assert_eq!(card["title"], t::SECURITY_TITLE);
        let rows = card["rows"].as_array().unwrap();
        assert!(rows.iter().all(|r| r["button"].is_null() && matches!(r["kind"].as_str(), Some("note" | "item"))));
        assert_eq!(rows.iter().filter(|r| r["kind"] == "item").count(), 5);
        // 크롬 설정 화면 칸도 같은 외부 통신 줄(동기화가 들어 있는 판의 "그 밖에는")을 그린다
        let net = rows.iter().find(|r| r["title"] == t::SECURITY_NET_TITLE).unwrap();
        assert_eq!(net["lines"], serde_json::json!([t::SECURITY_NET_SYNC, t::SECURITY_NET_SCOPE_SYNC]));
    }
}
