//! 가벼운 읽기(`web.read`): 크로미움 탭을 열지 않고 별도 프로세스의 가벼운 엔진(`tabripple-light`, `../light`)으로 주소의 글·링크·압축 스냅샷을 읽는다.
//!
//! - 페이지의 스크립트는 샌드박스가 걸린 헬퍼 프로세스 안에서만 돈다. 앱·에이전트 프로세스에서는 돌지 않는다.
//! - 헬퍼에는 네트워크가 없다. 헬퍼의 모든 요청은 파이프로 이 프로세스의 가져오기 중개자(`tabripple-light-broker`)에게 오고,
//!   중개자가 주소(http·https, 사설망·메타데이터 차단, 이름 풀이 뒤 주소 고정)와 한도를 검사한 뒤 대신 보낸다.
//! - 주소 정책은 `open`과 같다(`urlcheck::check`). 헬퍼는 http·https만 읽는다.
//! - 로그인이 필요한 읽기: 브라우저(컨트롤러의 CDP `Storage.getCookies`)에서 이 주소에 보낼 사용자의 쿠키만 골라(`light_cookies`) 중개자에게 준다
//!   (기본, `cookies=false`면 주지 않음). 사용자의 쿠키는 늘 사용자 프로필(디스크의 `Default` 프로필)의 문맥을 밝혀 읽는다(`Agent::owner_context`:
//!   앱이 사용자 프로필에 있다고 확인한 탭의 문맥). CDP의 기본 문맥은 크롬의 "마지막으로 쓴 프로필"이라 작업공간 프로필일 수 있어 쓰지 않는다. 작업공간을 격리하는 설정(`isolate_workspaces`)이면 주소가 로그인 허용 사이트(`login_sites`)일 때만 준다.
//!   `workspace`를 준 읽기는 그 작업공간의 계정으로 읽는다: 그 작업공간이 이름 붙은 프로필(`profiles`)을 쓰면 사용자의 쿠키가 아니라 그 프로필의 쿠키를 준다
//!   (그 작업공간의 열린 탭에서 읽는다, `profile_cookies`). `workspace`를 주지 않은 읽기는 늘 사용자의 계정이다(`default` 작업공간이 프로필을 써도).
//!   계정은 호출마다 한 번 정하고(`web_read_account`, `read_account`: 열린 작업공간의 묶임과 그 프로필의 브라우저 문맥, 아직 되살아나지 않은 저장된 작업공간의 프로필)
//!   가벼운 엔진과 `fallback`의 탭이 같은 계정을 쓴다. 저장된 프로필 작업공간이 아직 되살아나지 않았거나 저장 파일을 아직 열 수 없으면 다른 쿠키로 물러서지 않고 거절한다.
//!   정한 계정은 요청할 때 다시 지킨다: 쿠키는 정한 그 문맥의 탭에서만 가져오고(사용자에게 묻는 동안 작업공간이 닫혀 다른 프로필로 다시 열렸으면 읽지 않고 실패한다),
//!   `fallback`은 빈 탭을 열어 그 탭의 문맥이 정한 계정의 것인지 본 뒤에야 그 주소로 보낸다(`Agent::check_read_account`).
//!   `workspace` 없는 읽기의 `fallback`은 `default` 작업공간에 탭을 연다. `default`가 프로필을 쓰면(또는 그 계정을 아직 알 수 없으면) 사용자 계정으로 열 곳이 없으므로
//!   탭을 열지 않고 거절한다(`invalid`: 사용자 계정의 작업공간을 `workspace`로 주거나 `open`을 쓴다). 숨은 작업공간을 따로 만들지 않는다: 사용자가 모르는 창이 생긴다.
//! - 읽는 작업공간의 조종권을 따른다: 사용자가 쥐었거나 중지한 작업공간이면 거절하고, 읽는 중에 떠나면 취소한다(`page.read`와 같다).
//!   쿠키 값은 헬퍼에 건너가지 않고(중개자가 요청에 붙인다), 이 읽기 하나가 끝나면 버린다. 기록·응답에도 나오지 않는다.
//!   쿠키를 실어 읽으면 데이터 유출 잠금(`egress`, 켰을 때)이 걸린다.
//! - 헬퍼가 실패하거나 페이지가 자바스크립트 앱 껍데기뿐이면 그렇다고 알리고 `open`을 권한다(조용히 탭을 열지 않는다).
//!   `fallback`을 켠 때만 에이전트 작업공간 탭으로 자동으로 바꿔 읽는다.
use crate::agent::{Agent, b, n, s};
use crate::error::{Kind, Res, RpcError};
use crate::privacy::site_of;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Semaphore;
use url::Url;

/// 헬퍼 실행 파일 위치를 알려 주는 환경 변수(시험·개발용). 없으면 이 실행 파일 옆의 `tabripple-light`.
/// `test-switches` 기능이 있을 때만 있다: 데스크톱 앱 릴리스는 이 기능 없이 이 크레이트를 받아, 번들 안의 헬퍼만 띄운다.
#[cfg(feature = "test-switches")]
pub const HELPER_ENV: &str = "TABRIPPLE_LIGHT_BIN";
pub(crate) const HELPER_NAME: &str = "tabripple-light";
/// 헬퍼 안쪽 메모리 상한(MB). 부모는 이보다 여유를 두고 바깥에서 한 번 더 지킨다.
const HELPER_MAX_MB: u64 = 768;
/// 동시에 띄우는 헬퍼 수.
const MAX_HELPERS: usize = 3;
/// 헬퍼 응답 한 줄의 최대 길이(바이트). 헬퍼 쪽 상한(3 MiB)보다 넉넉히 두고, 넘으면 헬퍼를 죽인다.
const MAX_HELPER_LINE_BYTES: usize = 4 * 1024 * 1024;
/// 로드 뒤 스크립트가 잠잠해지기를 헬퍼가 기다리는 최대 시간(ms, 헬퍼의 기본값과 같다).
const HELPER_SETTLE_MS: u64 = 1_500;
/// 글이 이보다 짧으면 사실상 빈 페이지로 본다.
const EMPTY_CHARS: u64 = 30;
/// 글이 이보다 짧고 `<noscript>`가 자바스크립트를 켜라고 하면 자바스크립트 앱 껍데기로 본다.
const SHELL_CHARS: u64 = 400;

pub(crate) struct LightGate {
    permits: Semaphore,
}

impl LightGate {
    pub fn new() -> LightGate {
        LightGate { permits: Semaphore::new(MAX_HELPERS) }
    }
}

/// 읽기 하나의 가져오기 중개자. 프록시는 이 프로세스 환경의 것을 중개자가 쓴다(헬퍼에는 프록시 설정·인증도 넘기지 않는다).
/// `cookies`는 `light_cookies`가 고른 이 주소의 쿠키다(고르는 규칙은 거기에만 있다).
fn light_broker(url: &Url, cookies: Vec<Value>, timeout_ms: u64) -> Result<tabripple_light_broker::Broker, RpcError> {
    use tabripple_light_broker::{Broker, Config, UserCookie};
    let cookies: Vec<UserCookie> = cookies.into_iter().filter_map(|c| serde_json::from_value(c).ok()).collect();
    let mut cfg = Config::new(url.clone(), is_local_host(url), cookies);
    // 세션 시간: 헬퍼의 안쪽 상한(탐색 + 가라앉기 + 정리 여유)과 같게. 그 뒤의 요청은 받지 않는다
    cfg.limits.session_timeout = Some(Duration::from_millis(timeout_ms + 10_000 + 3_000));
    Broker::new(cfg).map_err(|e| RpcError::new(Kind::Unavailable, format!("could not start the light engine's fetch broker: {e}")))
}

/// 끝날 때(어느 길로 나가든) 중개자 작업을 멈춘다.
struct AbortOnDrop(tokio::task::JoinHandle<tabripple_light_broker::Report>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 헬퍼 실행 파일을 찾는다.
pub fn helper_path() -> Option<PathBuf> {
    #[cfg(feature = "test-switches")]
    if let Some(p) = std::env::var_os(HELPER_ENV).map(PathBuf::from).filter(|p| !p.as_os_str().is_empty()) {
        return p.is_file().then_some(p);
    }
    let exe = std::env::current_exe().ok()?;
    let p = exe.parent()?.join(HELPER_NAME);
    p.is_file().then_some(p)
}

/// 호스트가 로컬·사설 주소인가(사용자가 로컬 주소를 직접 열라고 한 경우에만 헬퍼의 사설망 접근을 연다).
pub fn is_local_host(u: &Url) -> bool {
    use url::Host;
    match u.host() {
        Some(Host::Domain(d)) => {
            let d = d.to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified(),
        Some(Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified() || (ip.segments()[0] & 0xfe00) == 0xfc00 || (ip.segments()[0] & 0xffc0) == 0xfe80,
        None => false,
    }
}

fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    let d = cookie_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    let h = host.to_ascii_lowercase();
    !d.is_empty() && (h == d || (h.len() > d.len() && h.ends_with(&d) && h.as_bytes()[h.len() - d.len() - 1] == b'.' && h.parse::<std::net::IpAddr>().is_err()))
}

fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    let cp = if cookie_path.is_empty() { "/" } else { cookie_path };
    request_path == cp || (request_path.starts_with(cp) && (cp.ends_with('/') || request_path.as_bytes().get(cp.len()) == Some(&b'/')))
}

/// 분할(partitioned) 쿠키를 이 읽기에 보내도 되는가. 우리는 최상위 페이지로 읽으므로 분할 키의 최상위 사이트가
/// 요청 주소의 사이트와 같고(스킴 포함) 교차 사이트 조상이 없을 때만 보낸다. 분할 키가 없으면 분할되지 않은 쿠키라 상관없다.
/// 크롬은 키를 `{topLevelSite, hasCrossSiteAncestor}` 객체로(옛 버전은 사이트 문자열로) 준다. 알아볼 수 없는 모양은 버린다.
fn partition_allows(c: &Value, url: &Url) -> bool {
    let key = match c.get("partitionKey") {
        None | Some(Value::Null) => return true,
        Some(k) => k,
    };
    let (site, cross_ancestor) = match key {
        Value::String(s) => (s.as_str(), false),
        Value::Object(o) => (o.get("topLevelSite").and_then(Value::as_str).unwrap_or(""), o.get("hasCrossSiteAncestor").and_then(Value::as_bool).unwrap_or(false)),
        _ => return false,
    };
    if cross_ancestor {
        return false;
    }
    let Ok(top) = Url::parse(site) else { return false };
    match (top.host_str(), url.host_str()) {
        (Some(a), Some(b)) => top.scheme() == url.scheme() && site_of(a) == site_of(b),
        _ => false,
    }
}

/// 브라우저 쿠키 중 이 주소에 보낼 것만 고른다(RFC 6265: 도메인·경로·secure·만료, 그리고 분할 키). 값은 그대로 두고 필요한 칸만 남긴다.
/// 같은 이름·도메인·경로가 분할된 것과 아닌 것으로 둘 다 오면 헬퍼의 항아리에서 하나로 합쳐지므로, 이 사이트에 분할된 쪽만 남긴다.
pub fn cookies_for_url(all: &[Value], url: &Url, now_secs: f64) -> Vec<Value> {
    let host = url.host_str().unwrap_or("");
    let secure_ok = url.scheme() == "https" || host == "localhost" || host == "127.0.0.1" || host == "[::1]";
    let partitioned_ids: std::collections::HashSet<(&str, &str, &str)> = all
        .iter()
        .filter(|c| c.get("partitionKey").is_some_and(|k| !k.is_null()) && partition_allows(c, url))
        .map(|c| (c["name"].as_str().unwrap_or(""), c["domain"].as_str().unwrap_or(""), c["path"].as_str().unwrap_or("/")))
        .collect();
    all.iter()
        .filter(|c| {
            if !partition_allows(c, url) {
                return false;
            }
            let unpartitioned = c.get("partitionKey").is_none_or(Value::is_null);
            if unpartitioned && partitioned_ids.contains(&(c["name"].as_str().unwrap_or(""), c["domain"].as_str().unwrap_or(""), c["path"].as_str().unwrap_or("/"))) {
                return false;
            }
            let domain = c.get("domain").and_then(Value::as_str).unwrap_or("");
            let path = c.get("path").and_then(Value::as_str).unwrap_or("/");
            let secure = c.get("secure").and_then(Value::as_bool).unwrap_or(false);
            let session = c.get("session").and_then(Value::as_bool).unwrap_or(false);
            let expires = c.get("expires").and_then(Value::as_f64).unwrap_or(-1.0);
            c.get("name").and_then(Value::as_str).is_some()
                && domain_matches(host, domain)
                && path_matches(url.path(), path)
                && (!secure || secure_ok)
                && (session || expires <= 0.0 || expires > now_secs)
        })
        .map(|c| {
            json!({
                "name": c["name"], "value": c["value"], "domain": c["domain"], "path": c.get("path").cloned().unwrap_or(json!("/")),
                "secure": c.get("secure").cloned().unwrap_or(json!(false)), "httpOnly": c.get("httpOnly").cloned().unwrap_or(json!(false)),
                "sameSite": c.get("sameSite").cloned().unwrap_or(json!("")), "expires": c.get("expires").cloned().unwrap_or(json!(-1)),
            })
        })
        .collect()
}

/// 헬퍼가 알려 준 결과(성공 또는 오류 종류+메시지).
enum HelperOutcome {
    Ok(Value),
    Err { kind: String, message: String },
}

fn map_kind(kind: &str) -> Kind {
    match kind {
        "invalid" => Kind::Invalid,
        "policy" => Kind::Denied,
        "timeout" => Kind::Timeout,
        _ => Kind::Failed,
    }
}

const OPEN_HINT: &str = "the light engine could not read this page; read it with `open` (a full browser tab) instead";

/// 지금(유닉스 초). 쿠키의 만료를 가릴 때 쓴다.
fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// 계정을 정한 뒤 작업공간의 계정이 바뀌었을 때의 오류(쿠키를 가져오기 전, `fallback` 탭을 그 주소로 보내기 전).
fn account_changed(ws: &str) -> RpcError {
    RpcError::failed(format!(
        "workspace {ws:?} was closed or changed accounts (profile) while web_read was running, so the page was not read with other logins than the ones web_read started with. Retry web_read"
    ))
}

/// 헬퍼가 한 번에 담는 본문 글자 수의 한도(`tabripple-light`의 `protocol::MAX_CONTENT_CHARS`와 같은 값).
pub const LIGHT_MAX_CHARS: usize = 400_000;

/// 헬퍼가 앞에서부터 담아 준 글(`text`, 전체 길이 `total_chars`)을 `offset`부터로 자르고 이어 읽을 자리를 적는다(`read`와 같은 이름들).
/// 헬퍼의 한도 때문에 이어 읽을 수 없는 뒷부분이 남으면 `source_truncated`로 알린다.
pub(crate) fn page_text(r: &mut Value, offset: usize) {
    let total = r["total_chars"].as_u64().unwrap_or(0) as usize;
    let text: String = r["text"].as_str().unwrap_or("").chars().skip(offset).collect();
    let end = offset + text.chars().count();
    let more = end < total;
    r["text"] = json!(text);
    r["offset"] = json!(offset);
    r["truncated"] = json!(more);
    r["next_offset"] = json!((more && end < LIGHT_MAX_CHARS).then_some(end));
    r["source_truncated"] = json!(more && end >= LIGHT_MAX_CHARS);
}

/// `web_read`의 링크 기본 개수와 한 번에 돌려주는 상한(`read`와 같다). 헬퍼도 같은 상한을 지킨다(`MAX_LINKS_PER_RESPONSE`).
pub const LIGHT_DEFAULT_LINKS: usize = 150;
pub const LIGHT_MAX_LINKS_PER_CALL: usize = 2_000;
/// 헬퍼의 링크 수집 상한(`tabripple-light`의 `LinkLimits::max_links`): 거기에 닿았으면 더 있었을 수 있다.
const LIGHT_LINK_COLLECT_LIMIT: u64 = 5_000;

/// 헬퍼가 `link_offset`부터 담아 준 링크(`links`, 맞는 수 `links_total`)에 이어 읽을 자리를 적는다(`read`와 같은 이름들).
/// 헬퍼가 응답 크기 한도 때문에 링크를 덜 담았어도 실제로 담긴 개수에서 이어 간다.
pub(crate) fn page_links(r: &mut Value, link_offset: usize, link_limit: usize) {
    let got = r["links"].as_array().map_or(0, Vec::len);
    let total = r["links_total"].as_u64().unwrap_or(0) as usize;
    let end = link_offset + got;
    r["link_offset"] = json!(link_offset);
    r["link_limit"] = json!(link_limit);
    r["next_link_offset"] = json!((link_limit > 0 && got > 0 && end < total).then_some(end));
    if r.get("links_unfiltered_total").is_none() {
        r["links_unfiltered_total"] = json!(total);
    }
    r["links_source_truncated"] = json!(r["links_unfiltered_total"].as_u64().unwrap_or(0) >= LIGHT_LINK_COLLECT_LIMIT);
}

/// web_read 한 번이 쓰는 계정: 쿠키를 어느 프로필에서 가져오고, 가벼운 엔진이 못 읽어 탭으로 바꿔 읽을 때 어느 프로필의 탭을 여는가.
/// 한 호출에서 한 번만 정하고 두 엔진이 같은 값을 쓴다(`Agent::read_account`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReadAccount {
    /// 사용자 프로필(작업공간을 격리하는 설정이면 로그인 허용 사이트만).
    Owner,
    /// 이름 붙은 프로필 `name`. `context`는 정할 때 이 실행에서 그 프로필이 쓰던 브라우저 문맥(아직 그 프로필의 창이 없었으면 None).
    /// 프로필 하나는 한 실행에서 문맥 하나다(앱이 프로필마다 요청 문맥 하나를 끝까지 들고 있다).
    Profile { name: String, context: Option<String> },
}

impl Agent {
    /// `web_read` 한 번이 쓰는 계정. `workspace`를 주지 않았으면 늘 사용자의 계정이다: `default` 작업공간이 프로필에 묶여 있어도 그 프로필의 쿠키를 싣지 않는다
    /// (작업공간을 고르지 않은 읽기가 어느 프로필의 로그인으로 나갈지를 다른 호출이 정하지 않게). 주었으면 그 작업공간의 계정(`read_account`).
    pub(crate) fn web_read_account(&self, p: &Value) -> Res<ReadAccount> {
        match s(p, "workspace") {
            None => Ok(ReadAccount::Owner),
            Some(ws) => self.read_account(ws),
        }
    }

    /// 작업공간 `ws`를 읽는 계정. 열린(또는 묶인) 작업공간이면 그 묶임과 그 프로필의 문맥,
    /// 열려 있지 않으면 되살릴 작업공간의 저장된 프로필을 본다(복원 전·복원 중이어도: `saved_profile_of`). 저장된 프로필이 있는데 아직 되살아나지 않았으면,
    /// 또는 저장 파일을 아직 열 수 없으면 거절한다: 다른 계정(사용자의 쿠키)으로 물러서면 그 작업공간이 되살아난 뒤의 계정과 다르다.
    pub(crate) fn read_account(&self, ws: &str) -> Res<ReadAccount> {
        {
            let st = self.state.lock().unwrap();
            if let Some(p) = st.bindings.get(ws) {
                let of_profile = |c: &&crate::agent::WsContext| c.profile.as_deref() == Some(p.as_str());
                let context = st.contexts.get(ws).filter(of_profile).or_else(|| st.contexts.values().find(of_profile)).map(|c| c.id.clone());
                return Ok(ReadAccount::Profile { name: p.clone(), context });
            }
            if st.workspaces.contains_key(ws) || st.contexts.contains_key(ws) {
                return Ok(ReadAccount::Owner);
            }
        }
        match self.saved_profile_of(ws) {
            Ok(None) => Ok(ReadAccount::Owner),
            Ok(Some(p)) => Err(RpcError::new(
                Kind::Unavailable,
                format!(
                    "workspace {ws:?} was saved with profile {p:?} and has not been reopened yet, so web_read cannot use that profile's logins and does not fall back to other cookies. Wait a moment and retry, open the workspace with profile={p}, or pass cookies=false"
                ),
            )),
            Err(_) => Err(RpcError::new(
                Kind::Unavailable,
                format!(
                    "TabRipple cannot read its saved workspaces yet (its data key is not available), so it cannot tell which profile workspace {ws:?} uses; web_read does not guess. Retry shortly, or pass cookies=false"
                ),
            )),
        }
    }

    /// `web.read`. 읽는 작업공간(`workspace`, 주지 않았으면 기본 작업공간: 탭으로 바꿔 읽을 때 쓰는 곳이다)의 조종권을 따른다:
    /// 사용자가 쥐었거나 중지한 작업공간이면 곧바로 거절하고, 읽는 중에 떠나면 취소한다(`page.read`와 같다, `under_control`).
    /// 쿠키의 계정은 `web_read_account`가 정한다(작업공간을 주지 않았으면 사용자의 계정).
    pub(crate) async fn web_read(&self, p: &Value) -> Res<Value> {
        let gate = s(p, "workspace").unwrap_or(crate::agent::DEFAULT_WORKSPACE).to_string();
        Box::pin(self.under_control(&gate, self.web_read_in(p, &gate))).await
    }

    /// `web_read`의 본체. `ws`는 읽는 작업공간.
    async fn web_read_in(&self, p: &Value, ws: &str) -> Res<Value> {
        let settings = self.settings();
        let raw = s(p, "url").ok_or_else(|| RpcError::invalid("url is required"))?;
        let checked = crate::urlcheck::check(raw, &settings).map_err(RpcError::denied)?;
        let url = Url::parse(&checked).map_err(|_| RpcError::invalid("not an absolute url"))?;
        let fallback = b(p, "fallback");
        let want_cookies = p.get("cookies").and_then(Value::as_bool).unwrap_or(true);
        let timeout_ms = n(p, "timeout_ms").unwrap_or(20_000).clamp(1_000, 60_000);
        // 계정은 여기서 한 번 정한다: 가벼운 엔진의 쿠키와 탭으로 바꿔 읽는 탭의 프로필이 같은 계정이다. 쿠키도 탭도 쓰지 않는 읽기는 계정을 몰라도 된다
        let account = match self.web_read_account(p) {
            Ok(a) => a,
            Err(e) if want_cookies || fallback => return Err(e),
            Err(_) => ReadAccount::Owner,
        };
        if !matches!(url.scheme(), "http" | "https") {
            let msg = format!("the light engine reads http(s) pages only; use `open` for {}: urls", url.scheme());
            let end = Instant::now() + Duration::from_millis(timeout_ms);
            return if fallback { self.light_fallback(p, &checked, &msg, end, &account).await } else { Err(RpcError::invalid(msg)) };
        }
        let max_chars = n(p, "max_chars").map(|v| v as usize).unwrap_or(settings.snapshot_max_chars);
        // 이어 읽기: 헬퍼는 글을 앞에서부터만 담으므로 `offset + max_chars`까지 받아 뒤쪽을 잘라 돌려준다(헬퍼가 담는 한도는 `LIGHT_MAX_CHARS`)
        let offset = n(p, "offset").unwrap_or(0) as usize;
        // 링크는 `read`처럼 `link_offset`부터 `link_limit`개씩(걸러 보려면 `link_filter`)
        let link_limit = n(p, "link_limit").map(|v| v as usize).unwrap_or(LIGHT_DEFAULT_LINKS).min(LIGHT_MAX_LINKS_PER_CALL);
        let link_offset = n(p, "link_offset").unwrap_or(0) as usize;
        if offset >= LIGHT_MAX_CHARS {
            return Err(RpcError::invalid(format!(
                "web_read can page through the first {LIGHT_MAX_CHARS} characters of a page; for text beyond that, open the page in a tab and use read with offset"
            )));
        }
        // 로그인한 내용을 읽은 뒤라면 다른 사이트로 데이터를 실은 읽기는 사용자에게 묻는다
        self.check_egress(crate::privacy::Act::LightRead, &checked).await?;
        // `timeout_ms`는 이 읽기 전체의 기한이다: 가벼운 엔진, 그리고 fallback의 탭 열기·기다리기·읽기가 모두 이 안에서 끝나야 한다.
        // 사용자에게 묻는 시간(위의 데이터 유출 잠금)은 읽는 일이 아니므로 세지 않는다
        let end = Instant::now() + Duration::from_millis(timeout_ms);

        // 사용자의 쿠키 중 이 주소에 갈 것을 싣는다(기본). 작업공간을 격리하는 설정(`isolate_workspaces`)이면 로그인 허용 사이트(`login_sites`)의 주소에만 싣는다
        // 읽는 작업공간이 이름 붙은 프로필을 쓰면(`account`) 사용자의 쿠키 대신 그 프로필의 쿠키를 싣는다(`profile_cookies`: 정한 그 문맥에서만)
        let grants = settings.grants();
        let granted = !settings.isolated() || url.host_str().is_some_and(|h| crate::privacy::covered(h.trim_matches(|c| c == '[' || c == ']'), &grants).is_some());
        let (cookies, cookie_note) = match (want_cookies, &account, granted) {
            (false, ..) => (Vec::new(), None),
            (true, ReadAccount::Profile { name, context }, _) => self.profile_cookies(ws, &url, name, context.as_deref()).await?,
            (true, ReadAccount::Owner, true) => self.light_cookies(&url).await,
            (true, ReadAccount::Owner, false) => (Vec::new(), Some("read without the user's logins: workspaces are isolated and this site is not in login_sites in agent.json".to_string())),
        };
        if !cookies.is_empty() {
            self.taint("web_read sent the user's cookies");
        }

        let broker = light_broker(&url, cookies, timeout_ms)?;
        let cookies_used = broker.cookies_seeded();
        // 헬퍼의 로드 기한은 가라앉기(`settle_ms`)와 답을 보낼 여유만큼 짧게 준다: 헬퍼가 스스로 답(글 또는 시간 초과)을 보낸 뒤에 바깥 기한이 닿게
        let left = end.saturating_duration_since(Instant::now()).as_millis() as u64;
        let helper_ms = left.saturating_sub(HELPER_SETTLE_MS + 500).max(1_000);
        let request = json!({
            "url": checked, "allow_private_network": is_local_host(&url), "timeout_ms": helper_ms, "settle_ms": HELPER_SETTLE_MS,
            "max_chars": offset.saturating_add(max_chars).min(LIGHT_MAX_CHARS), "snapshot": b(p, "snapshot"), "snapshot_max_chars": max_chars,
            "link_offset": link_offset, "link_limit": link_limit, "link_filter": s(p, "link_filter"),
        });
        // 기한에 닿으면 헬퍼를 버린다(퓨처를 버리면 헬퍼 프로세스는 `kill_on_drop`으로, 중개자는 `AbortOnDrop`으로 멈춘다)
        let helped = match tokio::time::timeout_at(end.into(), self.run_helper(request, broker, helper_ms)).await {
            Ok(r) => r,
            Err(_) => Err(RpcError::new(Kind::Timeout, format!("the light engine did not finish within timeout_ms ({timeout_ms} ms)"))),
        };
        match helped {
            Err(e) => {
                if fallback {
                    return self.light_fallback(p, &checked, &e.message, end, &account).await;
                }
                Err(RpcError { message: format!("{}; {OPEN_HINT}", e.message), ..e })
            }
            Ok(HelperOutcome::Err { kind, message }) => {
                if fallback {
                    return self.light_fallback(p, &checked, &message, end, &account).await;
                }
                Err(RpcError::new(map_kind(&kind), format!("{message}; {OPEN_HINT}")))
            }
            Ok(HelperOutcome::Ok(mut r)) => {
                r["cookies_used"] = json!(cookies_used);
                let chars = r["total_chars"].as_u64().unwrap_or(0);
                let noscript = r["hints"]["noscript"].as_str().unwrap_or("");
                let needs_tab = chars < EMPTY_CHARS || (chars < SHELL_CHARS && noscript.to_ascii_lowercase().contains("javascript"));
                if needs_tab {
                    let why = if chars < EMPTY_CHARS { "the page has almost no readable text" } else { "the page looks like a JavaScript app shell" };
                    if fallback {
                        return self.light_fallback(p, &checked, why, end, &account).await;
                    }
                    r["needs_tab"] = json!(true);
                    r["suggestion"] = json!(format!("{why}; it probably needs a real browser: read it with `open` instead"));
                }
                page_text(&mut r, offset);
                page_links(&mut r, link_offset, link_limit);
                if let Some(note) = cookie_note {
                    r["notice"] = json!([note]);
                }
                if let Some(o) = r.as_object_mut() {
                    o.remove("hints");
                }
                Ok(r)
            }
        }
    }

    /// 사용자 프로필(디스크의 `Default` 프로필)의 쿠키 중 이 주소에 보낼 것. 문맥을 늘 밝혀 읽는다(`owner_context`): 문맥을 주지 않은 `Storage.getCookies`는
    /// 크롬의 "마지막으로 쓴 프로필"(작업공간 프로필이나 크롬의 다른 프로필일 수 있다)의 쿠키를 준다.
    /// 먼저 그 문맥을 밝힌 `Storage.getCookies`로 읽고(크로미움이 그 문맥을 찾지 못하면 실패한다: 다른 문맥의 쿠키를 주지 않는다),
    /// 안 되면 그 문맥의 열린 탭에 묻는다(`Network.getCookies`). 사용자 프로필을 확인하지 못했거나 읽지 못하면 쿠키 없이 읽고 그 사실을 알린다.
    pub(crate) async fn light_cookies(&self, url: &Url) -> (Vec<Value>, Option<String>) {
        let unread = || (Vec::new(), Some("the browser's cookies could not be read, so this page was read without logins".to_string()));
        let Some(owner) = self.owner_context().await else {
            return (Vec::new(), Some("read without logins: TabRipple could not confirm which browser profile is the user's (open a window of the user's own profile, then retry)".to_string()));
        };
        if let Ok(r) = self.ctl.cdp().browser("Storage.getCookies", json!({ "browserContextId": owner })).await {
            let all = r.get("cookies").and_then(Value::as_array).cloned().unwrap_or_default();
            return (cookies_for_url(&all, url, now_secs()), None);
        }
        let live: Vec<String> = self.ctl.list_tabs().into_iter().filter(|t| t.attached && !t.frozen).map(|t| t.id).collect();
        match self.tab_cookies(live, &owner, url).await {
            Some(Ok(c)) => (c, None),
            _ => unread(),
        }
    }

    /// `tabs` 가운데 브라우저 문맥이 `context`인 첫 탭에 이 주소에 보낼 쿠키를 묻는다(`Network.getCookies`: 그 탭의 프로필의 쿠키).
    /// 그런 탭이 없으면 None, 그 탭에 묻지 못했으면 `Some(Err)`. 탭의 문맥은 탭이 사는 동안 바뀌지 않는다.
    async fn tab_cookies(&self, tabs: Vec<String>, context: &str, url: &Url) -> Option<Result<Vec<Value>, ()>> {
        let session = self.session_in_context(tabs, context).await?;
        Some(match self.ctl.cdp().page(&session, "Network.getCookies", json!({ "urls": [url.as_str()] })).await {
            Ok(r) => {
                let all = r.get("cookies").and_then(Value::as_array).cloned().unwrap_or_default();
                Ok(cookies_for_url(&all, url, now_secs()))
            }
            Err(_) => Err(()),
        })
    }

    /// `tabs` 가운데 브라우저 문맥이 `context`인 첫 탭의 세션(그 탭에 보낸 쿠키 읽기는 그 탭의 프로필의 쿠키를 준다). 그런 탭이 없으면 None.
    /// 탭의 문맥은 탭이 사는 동안 바뀌지 않는다.
    pub(crate) async fn session_in_context(&self, tabs: Vec<String>, context: &str) -> Option<String> {
        for tab in tabs {
            let info = self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": tab })).await;
            if info.ok().and_then(|r| r.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from)).as_deref() != Some(context) {
                continue;
            }
            if let Ok(session) = self.ctl.session_of(&tab) {
                return Some(session);
            }
        }
        None
    }

    /// 사용자 계정(디스크의 `Default` 프로필)의 브라우저 문맥 id. CDP의 기본 문맥(크롬의 "마지막으로 쓴 프로필")에 기대지 않는다:
    /// 앱이 사용자 프로필에 있다고 확인한 탭(`TabHost::tabs_in_users_profile`)의 문맥을 쓰고 적어 둔다. 지금 그런 탭이 없으면 이 실행에서 마지막으로 확인한 문맥을 쓴다
    /// (프로필의 문맥 id는 그 프로필이 올라와 있는 동안 바뀌지 않고 다른 프로필에 다시 쓰이지 않는다. 사용자 프로필은 앱의 전역 문맥이 끝까지 들고 있다).
    /// 확인한 적이 없으면 None: 부른 쪽은 사용자의 로그인을 쓰지 않는다.
    /// 앱이 없거나 앱이 프로필을 가리지 않는 환경(`tabs_in_users_profile`이 None)에는 이름 붙은 프로필이 없으므로 CDP의 기본 문맥이 사용자 계정이다.
    pub(crate) async fn owner_context(&self) -> Option<String> {
        let tabs: Vec<String> = self.ctl.list_tabs().into_iter().map(|t| t.id).collect();
        let Some(confirmed) = self.tabs_in_users_profile(tabs).await else {
            let r = self.ctl.cdp().browser("Target.getBrowserContexts", json!({})).await.ok()?;
            return r.get("defaultBrowserContextId").and_then(Value::as_str).map(String::from);
        };
        for tab in confirmed {
            let Ok(info) = self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": tab })).await else { continue };
            if let Some(ctx) = info.pointer("/targetInfo/browserContextId").and_then(Value::as_str).filter(|c| !c.is_empty()) {
                self.state.lock().unwrap().owner_context = Some(ctx.to_string());
                return Some(ctx.to_string());
            }
        }
        self.state.lock().unwrap().owner_context.clone()
    }

    /// `tabs` 가운데 앱이 사용자 프로필에 있다고 확인한 탭(`TabHost::tabs_in_users_profile`). 앱이 없거나 프로필을 가리지 않으면 None.
    /// 앱이 제때 답하지 않으면(끝내는 중) 확인한 탭이 없는 것으로 본다.
    pub(crate) async fn tabs_in_users_profile(&self, tabs: Vec<String>) -> Option<Vec<String>> {
        let host = self.host()?;
        let asked = tabs.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        host.tabs_in_users_profile(
            asked,
            Box::new(move |v| {
                let _ = tx.send(v);
            }),
        );
        match tokio::time::timeout(Duration::from_secs(3), rx).await {
            Ok(Ok(None)) => None,
            Ok(Ok(Some(v))) => Some(v.into_iter().filter(|t| tabs.contains(t)).collect()),
            _ => Some(Vec::new()),
        }
    }

    /// 이름 붙은 프로필 `profile`(이 읽기의 계정, 그 문맥 `context`)을 쓰는 작업공간 `ws`의 쿠키 중 이 주소에 갈 것. 디스크 프로필의 쿠키는 CDP의 `Storage.getCookies`로 읽을 수 없어
    /// (기본 프로필과 CDP가 만든 문맥만 찾는다) 그 작업공간의 열린 탭에 묻는다(`Network.getCookies`: 그 탭의 프로필에서 이 주소에 보낼 쿠키).
    /// 계정을 정한 뒤(사용자에게 묻는 동안) 그 작업공간이 닫혔거나 다른 계정으로 다시 열렸으면 읽지 않고 실패한다(`Err`). 묻는 탭은 정한 문맥의 탭이어야 한다
    /// (탭의 문맥은 탭이 사는 동안 바뀌지 않는다). 그런 탭이 없으면 쿠키 없이 읽고 그렇다고 알린다. 사용자 프로필의 쿠키로 물러서지 않는다.
    pub(crate) async fn profile_cookies(&self, ws: &str, url: &Url, profile: &str, context: Option<&str>) -> Res<(Vec<Value>, Option<String>)> {
        let none = |why: &str| Ok((Vec::new(), Some(format!("read without logins: {why}"))));
        let no_tab = format!("workspace {ws:?} uses a browser profile and has no open tab to take that profile's cookies from (open a page in it first, or use open)");
        self.account_still(ws, profile, context)?;
        let Some(context) = context else { return none(&no_tab) };
        let live: Vec<String> = self.workspace_tabs(ws).into_iter().filter(|t| self.view(t).is_some_and(|v| v.attached && !v.frozen)).collect();
        match self.tab_cookies(live, context, url).await {
            Some(Ok(c)) => Ok((c, None)),
            Some(Err(())) => none(&format!("the cookies of workspace {ws:?}'s profile could not be read")),
            None => none(&no_tab),
        }
    }

    /// 계정을 정한 뒤에도 작업공간 `ws`가 같은 프로필 `profile`(정할 때 알던 문맥 `context`)을 쓰는가. 아니면(닫혔다, 다른 프로필·사용자 계정으로 다시 열렸다,
    /// 문맥이 바뀌었다) 이 읽기를 그만둔다: 정한 계정과 다른 로그인으로 읽지 않는다.
    fn account_still(&self, ws: &str, profile: &str, context: Option<&str>) -> Res<()> {
        let st = self.state.lock().unwrap();
        let bound = st.bindings.get(ws).is_some_and(|p| p == profile);
        let ctx_ok = match context {
            None => true,
            Some(c) => st.contexts.get(ws).is_none_or(|w| w.id == c && w.profile.as_deref() == Some(profile)),
        };
        if bound && ctx_ok {
            return Ok(());
        }
        Err(account_changed(ws))
    }

    /// `fallback` 탭(`tab`, 아직 빈 탭)이 이 읽기의 계정(`want`)에 있는가. `bound`는 그 탭을 만든 잠금 안에서 정해진 작업공간 `ws`의 프로필이다.
    /// - 프로필 계정: 작업공간이 같은 프로필에 묶였고, 탭의 문맥이 정할 때 알던 그 프로필의 문맥이다(그때 아직 창이 없었으면 작업공간이 지금 아는 그 프로필의 문맥).
    /// - 사용자 계정: 작업공간이 프로필에 묶이지 않았고, 탭의 문맥이 사용자 프로필의 문맥(`owner_context`: CDP의 기본 문맥, 곧 "마지막으로 쓴 프로필"이 아니다)이거나
    ///   그 작업공간의 격리 문맥(`isolate_workspaces`)이다.
    ///
    /// 아니면 Err: 부른 쪽은 그 주소로 보내지 않는다.
    pub(crate) async fn check_read_account(&self, tab: &str, ws: &str, bound: Option<&str>, want: &ReadAccount) -> Res<()> {
        let changed = || account_changed(ws);
        let info = self.ctl.cdp().browser("Target.getTargetInfo", json!({ "targetId": tab })).await.map_err(|_| changed())?;
        let got = info.pointer("/targetInfo/browserContextId").and_then(Value::as_str).map(String::from).ok_or_else(changed)?;
        match want {
            ReadAccount::Profile { name, context } => {
                if bound != Some(name.as_str()) {
                    return Err(changed());
                }
                let want_ctx = match context {
                    Some(c) => Some(c.clone()),
                    None => self.state.lock().unwrap().contexts.get(ws).filter(|c| c.profile.as_deref() == Some(name.as_str())).map(|c| c.id.clone()),
                };
                if want_ctx.as_deref() == Some(got.as_str()) { Ok(()) } else { Err(changed()) }
            }
            ReadAccount::Owner => {
                if bound.is_some() {
                    return Err(changed());
                }
                let isolated = self.state.lock().unwrap().contexts.get(ws).is_some_and(|c| c.profile.is_none() && c.id == got);
                if isolated {
                    return Ok(());
                }
                let owner = self.owner_context().await.ok_or_else(changed)?;
                if owner == got { Ok(()) } else { Err(changed()) }
            }
        }
    }

    /// 가벼운 엔진이 못 읽었을 때만(`fallback`) 작업공간 탭으로 읽는다.
    /// 탭을 여는 길이 `call_as`를 거치지 않으므로 조종권을 여기서 따른다: 쓸 작업공간(주지 않으면 `open`처럼 기본 작업공간)의 조종권이 사용자에게 있거나
    /// 중지됐으면 탭을 열지 않고 거절하고, 여는 중에 떠나면 취소한다.
    /// 탭 열기·기다리기·읽기는 web_read 전체의 기한(`end`, 호출이 시작될 때부터 `timeout_ms`) 안에서 한다: 가벼운 엔진이 쓴 시간을 새로 받지 않는다.
    /// 기한 안에 문서가 다 오지 않으면 `timeout`으로 알리고(연 탭이 있으면 그 탭을 알린다, 탭은 남는다), 아직 빈 탭(about:blank)이거나 반쯤 온 문서의 글을
    /// 성공으로 돌려주지 않는다. 기한이 벌써 지났으면 탭을 열지 않는다.
    /// 불러오는 중에 자바스크립트 대화 상자가 페이지를 막으면 기다리지 않고 `blocked`로 그 대화 상자와 탭을 알린다(`dialog`로 답한다).
    /// 탭은 가벼운 엔진과 같은 계정(`account`)에 연다: 프로필 계정이면 그 프로필을 달라고 열고(작업공간이 그 사이 다른 프로필로 다시 열렸으면 거절된다),
    /// 빈 탭을 고른 뒤 그 주소로 보내기 전에 탭의 문맥이 그 계정의 것인지 본다(`check_read_account`). 아니면 새로 연 탭은 닫고 실패한다: 다른 로그인으로 그 주소를 열지 않는다.
    /// `workspace`를 주지 않은 읽기(사용자 계정)는 `default` 작업공간에 연다. `default`가 프로필을 쓰거나 그 계정을 아직 알 수 없으면 탭을 열지 않고 거절한다.
    async fn light_fallback(&self, p: &Value, url: &str, reason: &str, end: Instant, account: &ReadAccount) -> Res<Value> {
        let timeout_ms = n(p, "timeout_ms").unwrap_or(20_000).clamp(1_000, 60_000);
        let left_ms = || end.saturating_duration_since(Instant::now()).as_millis() as u64;
        if s(p, "workspace").is_none() {
            self.owner_fallback_allowed(reason)?;
        }
        if left_ms() == 0 {
            return Err(RpcError::new(
                Kind::Timeout,
                format!("web_read ran out of timeout_ms ({timeout_ms} ms) before the fallback tab could be opened (the light engine: {reason}); no tab was opened: retry with a larger timeout_ms, or use `open`"),
            ));
        }
        let mut open = json!({ "url": url, "timeout_ms": left_ms() });
        if let Some(w) = s(p, "workspace") {
            open["workspace"] = json!(w);
        }
        if let ReadAccount::Profile { name, .. } = account {
            open["profile"] = json!(name);
        }
        let name = crate::agent::open_workspace(&open).unwrap_or_default();
        let late = |tab: &str| {
            RpcError::new(
                Kind::Timeout,
                format!(
                    "the page did not finish loading and reading in the fallback tab within timeout_ms ({timeout_ms} ms, counted from the start of web_read); it is still in tab {tab}: wait for it (wait load) and read that tab, or retry with a larger timeout_ms"
                ),
            )
        };
        // 탭 열기와 읽기를 품은 큰 퓨처라 힙에 둔다(`dispatch`의 퓨처가 커져 스택이 넘치지 않게)
        Box::pin(self.under_control(&name, async {
            // 탭을 고른 뒤로는 대화 상자와 기한을 살핀다: 불러오는 중의 대화 상자는 이동 기다리기와 페이지에 묻는 평가를 막아, 그대로 두면 탭 열기가 기한을 한참 넘긴다.
            // 탭을 고르기 전(작업공간 창 만들기)은 끊지 않는다
            let picked = std::sync::OnceLock::new();
            let opening = self.tabs_open_noting(&open, Some(&picked), Some(account));
            tokio::pin!(opening);
            let opened = loop {
                if let Some(tab) = picked.get() {
                    if let Some(d) = self.dialog_of(tab) {
                        return Err(d.blocked_error(tab, Some("web_read")));
                    }
                    if left_ms() == 0 {
                        return Err(late(tab));
                    }
                }
                tokio::select! {
                    r = &mut opening => break r?,
                    _ = tokio::time::sleep(Duration::from_millis(80)) => {}
                }
            };
            let tab = opened["tab"].as_str().unwrap_or("").to_string();
            // 탭의 계정은 이동하기 전에 `tabs_open_noting`이 봤다(`check_read_account`)
            // 이동이 기한 안에 끝나지 않았으면(느린 서버) 탭에는 아직 빈 문서나 반쯤 온 문서가 있다: 남은 기한 안에서 문서가 다 오기를 기다린다
            if opened["loaded"] != true && !self.unless_blocked(&tab, "web_read", async { Ok(self.wait_real_document(&tab, end).await) }).await? {
                return Err(late(&tab));
            }
            let mut read = json!({ "tab": tab });
            if let Some(m) = n(p, "max_chars") {
                read["max_chars"] = json!(m);
            }
            if let Some(o) = n(p, "offset") {
                read["offset"] = json!(o);
            }
            for k in ["link_limit", "link_offset", "link_filter"] {
                if let Some(v) = p.get(k).filter(|v| !v.is_null()) {
                    read[k] = v.clone();
                }
            }
            let mut r = match tokio::time::timeout_at(end.into(), self.page_op("page.read", &read)).await {
                Ok(r) => r?,
                Err(_) => return Err(late(&tab)),
            };
            // 그 사이 다시 빈 탭으로 돌아갔으면(이동이 취소됐다) 읽은 것은 그 페이지가 아니다
            if r["url"].as_str().is_none_or(crate::agent::is_blank) {
                return Err(late(&tab));
            }
            r["engine"] = json!("chromium-tab");
            r["fallback_reason"] = json!(reason);
            Ok(r)
        }))
        .await
    }

    /// `workspace` 없는 읽기(사용자 계정)의 `fallback`이 탭을 열 `default` 작업공간이 사용자 계정인가. 프로필을 쓰거나(묶였다, 그 프로필로 저장돼 아직 되살아나지 않았다)
    /// 그 계정을 아직 알 수 없으면 거절한다: 사용자 계정으로 읽기로 한 페이지를 프로필의 로그인으로 열지 않는다.
    fn owner_fallback_allowed(&self, reason: &str) -> Res<()> {
        let ws = crate::agent::DEFAULT_WORKSPACE;
        match self.read_account(ws) {
            Ok(ReadAccount::Owner) => Ok(()),
            Ok(ReadAccount::Profile { name, .. }) => Err(RpcError::invalid(format!(
                "the light engine could not read this page ({reason}). web_read without workspace reads with the user's own logins, but its fallback tab would open in workspace {ws:?}, which uses profile {name:?}, so no tab was opened. Pass workspace=<a workspace without a profile> for a tab with the user's logins (or workspace={ws} for profile {name:?}), or read the page with open"
            ))),
            Err(e) => Err(RpcError {
                message: format!("the light engine could not read this page ({reason}); its fallback tab would open in workspace {ws:?}, and {}. No tab was opened", e.message),
                ..e
            }),
        }
    }

    /// 탭에 빈 탭(about:blank)이 아닌 문서가 들어와 다 불러와질 때까지 `end`까지 기다린다. 기한 안에 그렇게 되면 true.
    /// 페이지에 묻는 평가는 이동 중에 새 문서가 올 때까지 묶일 수 있으므로 기다리는 일 전체를 기한으로 묶는다.
    async fn wait_real_document(&self, tab: &str, end: Instant) -> bool {
        let wait = async {
            loop {
                let committed = self.view(tab).is_some_and(|v| !crate::agent::is_blank(&v.url));
                if committed {
                    if let Ok(top) = self.ctl.session_of(tab) {
                        let left = end.saturating_duration_since(Instant::now()).as_millis() as u64;
                        if self.wait_complete(tab, &top, left).await {
                            return true;
                        }
                    }
                }
                if Instant::now() >= end {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout_at(end.into(), wait).await.unwrap_or(false)
    }

    /// 헬퍼를 띄워 요청 하나를 처리하게 한다. 끝나면 프로세스를 정리한다(요청마다 새로 띄운다).
    /// 헬퍼의 가져오기는 `broker`가 맡는다(fd 3·4의 파이프, 헬퍼가 끝나거나 이 함수가 끝나면 멈춘다).
    async fn run_helper(&self, request: Value, broker: tabripple_light_broker::Broker, timeout_ms: u64) -> Result<HelperOutcome, RpcError> {
        let Some(bin) = helper_path() else {
            return Err(RpcError::new(Kind::Unavailable, format!("the light engine is not installed (looked for {HELPER_NAME} next to the app)")));
        };
        let _permit = self.light.permits.acquire().await.map_err(|_| RpcError::failed("the light engine is shutting down"))?;
        let pipes = tabripple_light_broker::HelperPipes::new().map_err(|e| RpcError::failed(format!("could not start the light engine: {e}")))?;
        let mut cmd = Command::new(&bin);
        cmd.env_clear()
            .current_dir("/")
            .args(["--max-mb", &HELPER_MAX_MB.to_string(), "--broker"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        pipes.configure(cmd.as_std_mut());
        let mut child = cmd.spawn().map_err(|e| RpcError::new(Kind::Unavailable, format!("could not start the light engine: {e}")))?;
        let (from_helper, to_helper) = pipes.into_parent_async().map_err(|e| RpcError::failed(format!("light engine: {e}")))?;
        let _broker = AbortOnDrop(tokio::spawn(broker.serve(from_helper, to_helper)));
        let pid = child.id().map(|p| p as i32);
        let mut stdin = child.stdin.take().ok_or_else(|| RpcError::failed("light engine: no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| RpcError::failed("light engine: no stdout"))?;
        let line = json!({ "id": 1, "method": "read", "params": request }).to_string();
        stdin.write_all(format!("{line}\n").as_bytes()).await.map_err(|e| RpcError::failed(format!("light engine: {e}")))?;
        let _ = stdin.flush().await;

        // 바깥에서 지키는 시간: 헬퍼 안쪽 상한(탐색 + 가라앉기 + 정리 여유)보다 넉넉히
        let deadline = Instant::now() + Duration::from_millis(timeout_ms + 10_000 + 3_000 + 4_000);
        let mut reader = BufReader::new(stdout);
        let mut line_buf: Vec<u8> = Vec::new();
        let outcome = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let _ = child.kill().await;
                return Err(RpcError::new(Kind::Timeout, "the light engine did not answer in time and was stopped"));
            }
            // 메모리를 짧은 간격으로 확인한다(헬퍼의 자기 감시가 먼저 걸리지만 바깥에서도 한 번 더)
            let tick = left.min(Duration::from_millis(250));
            match tokio::time::timeout(tick, read_bounded_line(&mut reader, &mut line_buf, MAX_HELPER_LINE_BYTES)).await {
                Err(_) => {
                    if let Some(mb) = pid.and_then(footprint_mb) {
                        if mb > HELPER_MAX_MB + HELPER_MAX_MB / 2 {
                            let _ = child.kill().await;
                            return Err(RpcError::failed("the light engine used too much memory and was stopped"));
                        }
                    }
                }
                Ok(Ok(Line::TooLong)) => {
                    let _ = child.kill().await;
                    return Err(RpcError::failed("the light engine sent an oversized answer and was stopped"));
                }
                Ok(Ok(Line::Done)) => {
                    let l = String::from_utf8_lossy(&line_buf).into_owned();
                    line_buf.clear();
                    if l.trim().is_empty() {
                        continue;
                    }
                    let v: Value = serde_json::from_str(&l).map_err(|_| RpcError::failed("the light engine sent an unreadable answer"))?;
                    if v["ok"] == true && !v["result"].is_object() {
                        return Err(RpcError::failed("the light engine sent an unreadable answer"));
                    }
                    break if v["ok"] == true {
                        HelperOutcome::Ok(v["result"].clone())
                    } else {
                        HelperOutcome::Err {
                            kind: v["error"]["kind"].as_str().unwrap_or("internal").to_string(),
                            message: match v["error"]["kind"].as_str() {
                                Some("timeout") => "the light engine ran out of time".to_string(),
                                Some("memory") => "the page needed more memory than the light engine allows".to_string(),
                                _ => v["error"]["message"].as_str().unwrap_or("unknown error").to_string(),
                            },
                        }
                    };
                }
                Ok(Ok(Line::Eof)) | Ok(Err(_)) => {
                    let status = tokio::time::timeout(Duration::from_secs(2), child.wait()).await.ok().and_then(Result::ok);
                    let why = match status.and_then(|s| s.code()) {
                        Some(124) => "the light engine ran out of time".to_string(),
                        Some(137) => "the page needed more memory than the light engine allows".to_string(),
                        Some(code) => format!("the light engine stopped unexpectedly (exit code {code})"),
                        None => "the light engine crashed".to_string(),
                    };
                    return Err(RpcError::failed(why));
                }
            }
        };
        // 끝: 종료를 요청하고 잠깐 기다린 뒤 남아 있으면 죽인다(kill_on_drop이 마지막 안전망)
        let _ = stdin.write_all(b"{\"id\":2,\"method\":\"shutdown\"}\n").await;
        drop(stdin);
        if tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
        Ok(outcome)
    }
}

enum Line {
    /// 줄 하나를 `buf`에 읽었다(개행 제외).
    Done,
    /// 입력이 끝났다.
    Eof,
    /// 개행 없이 상한을 넘었다.
    TooLong,
}

/// 한 줄을 상한 안에서 읽어 `buf`에 모은다. 취소돼도(시간 초과로 다시 호출) 읽은 만큼은 `buf`에 남아 이어 읽는다
/// (기다리는 곳은 `fill_buf` 하나뿐이고, 그 앞뒤는 동기라서 중간 상태가 없다).
async fn read_bounded_line<R: AsyncBufRead + Unpin>(r: &mut R, buf: &mut Vec<u8>, limit: usize) -> std::io::Result<Line> {
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(Line::Eof);
        }
        match chunk.iter().position(|b| *b == b'\n') {
            Some(pos) => {
                if buf.len() + pos > limit {
                    return Ok(Line::TooLong);
                }
                buf.extend_from_slice(&chunk[..pos]);
                r.consume(pos + 1);
                return Ok(Line::Done);
            }
            None => {
                let n = chunk.len();
                if buf.len() + n > limit {
                    return Ok(Line::TooLong);
                }
                buf.extend_from_slice(chunk);
                r.consume(n);
            }
        }
    }
}

/// 다른 프로세스의 물리 메모리 사용량(MB).
fn footprint_mb(pid: i32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    unsafe {
        let mut info: libc::rusage_info_v2 = std::mem::zeroed();
        if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, &mut info as *mut _ as *mut libc::rusage_info_t) == 0 {
            return Some(info.ri_phys_footprint / 1024 / 1024);
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(domain: &str, path: &str, secure: bool, expires: f64) -> Value {
        json!({ "name": "n", "value": "v", "domain": domain, "path": path, "secure": secure, "httpOnly": true, "expires": expires, "session": expires < 0.0 })
    }

    #[test]
    fn only_cookies_for_the_requested_site_are_passed() {
        let all = vec![
            cookie(".naver.com", "/", false, -1.0),
            cookie("news.naver.com", "/", false, -1.0),
            cookie("naver.com", "/", false, -1.0),
            cookie(".google.com", "/", false, -1.0),
            cookie("evilnaver.com", "/", false, -1.0),
            cookie("www.naver.com", "/", false, -1.0),
        ];
        let u = Url::parse("https://news.naver.com/main/read").unwrap();
        let got: Vec<String> = cookies_for_url(&all, &u, 1.0e9).iter().map(|c| c["domain"].as_str().unwrap().to_string()).collect();
        assert_eq!(got, vec![".naver.com", "news.naver.com", "naver.com"]);
    }

    #[test]
    fn path_secure_and_expiry_follow_rfc6265() {
        let u = Url::parse("http://a.test/app/page").unwrap();
        let all = vec![
            cookie("a.test", "/app", false, -1.0),
            cookie("a.test", "/ap", false, -1.0),
            cookie("a.test", "/other", false, -1.0),
            cookie("a.test", "/", true, -1.0),
            cookie("a.test", "/", false, 100.0),
            cookie("a.test", "/", false, 2.0e9),
        ];
        let got = cookies_for_url(&all, &u, 1.0e9);
        assert_eq!(got.len(), 2, "{got:?}");
        // https에서는 secure도 간다
        let https = Url::parse("https://a.test/app/page").unwrap();
        assert_eq!(cookies_for_url(&all, &https, 1.0e9).len(), 3);
    }

    fn partitioned(domain: &str, key: Value, value: &str) -> Value {
        json!({ "name": "n", "value": value, "domain": domain, "path": "/", "secure": true, "httpOnly": true, "expires": -1.0, "session": true, "partitionKey": key })
    }

    #[test]
    fn partitioned_cookies_need_the_requested_sites_partition() {
        let u = Url::parse("https://news.naver.com/main").unwrap();
        let obj = |site: &str, cross: bool| json!({ "topLevelSite": site, "hasCrossSiteAncestor": cross });
        let all = vec![
            partitioned(".naver.com", obj("https://naver.com", false), "same-site"),
            partitioned(".naver.com", obj("https://www.naver.com", false), "same-site-subdomain"),
            partitioned(".naver.com", obj("https://evil.test", false), "other-top-level"),
            partitioned(".naver.com", obj("https://naver.com", true), "embedded"),
            partitioned(".naver.com", obj("http://naver.com", false), "other-scheme"),
            partitioned(".naver.com", json!("https://naver.com"), "old-string-form"),
            partitioned(".naver.com", json!("https://evil.test"), "old-string-other"),
            partitioned(".naver.com", json!(""), "empty-key"),
            partitioned(".naver.com", json!(42), "garbage-key"),
            partitioned(".naver.com", json!({ "hasCrossSiteAncestor": false }), "no-site"),
            json!({ "name": "plain", "value": "unpartitioned", "domain": ".naver.com", "path": "/", "secure": true, "session": true }),
            json!({ "name": "plain2", "value": "null-key", "domain": ".naver.com", "path": "/", "secure": true, "session": true, "partitionKey": null }),
        ];
        let mut got: Vec<String> = cookies_for_url(&all, &u, 1.0e9).iter().map(|c| c["value"].as_str().unwrap().to_string()).collect();
        got.sort();
        // 같은 이름·도메인·경로("n")가 여러 분할로 오면 이 사이트의 분할 키를 가진 것만 남고 서로 섞이지 않는다
        let mut want = vec!["same-site", "same-site-subdomain", "old-string-form", "unpartitioned", "null-key"];
        want.sort();
        assert_eq!(got, want);
        // 분할 키는 헬퍼에 넘기지 않는다
        assert!(cookies_for_url(&all, &u, 1.0e9).iter().all(|c| c.get("partitionKey").is_none()));
    }

    #[test]
    fn a_partitioned_cookie_replaces_the_unpartitioned_one_with_the_same_identity() {
        let u = Url::parse("https://a.test/").unwrap();
        let plain = json!({ "name": "sid", "value": "plain", "domain": "a.test", "path": "/", "secure": true, "session": true });
        let part = |site: &str, v: &str| json!({ "name": "sid", "value": v, "domain": "a.test", "path": "/", "secure": true, "session": true, "partitionKey": { "topLevelSite": site, "hasCrossSiteAncestor": false } });
        let got = cookies_for_url(&[plain.clone(), part("https://a.test", "mine"), part("https://b.test", "theirs")], &u, 1.0e9);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0]["value"], "mine");
        // 이 사이트 분할이 없으면 분할되지 않은 쿠키는 그대로 간다
        let got = cookies_for_url(&[plain, part("https://b.test", "theirs")], &u, 1.0e9);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["value"], "plain");
    }

    #[tokio::test]
    async fn helper_lines_are_read_with_a_hard_byte_limit() {
        let mut buf = Vec::new();
        let mut ok: &[u8] = b"{\"a\":1}\nnext\n";
        assert!(matches!(read_bounded_line(&mut ok, &mut buf, 100).await.unwrap(), Line::Done));
        assert_eq!(buf, b"{\"a\":1}");
        buf.clear();
        assert!(matches!(read_bounded_line(&mut ok, &mut buf, 100).await.unwrap(), Line::Done));
        assert_eq!(buf, b"next");
        buf.clear();
        assert!(matches!(read_bounded_line(&mut ok, &mut buf, 100).await.unwrap(), Line::Eof));
        // 개행 없이 상한을 넘으면 읽기를 멈춘다(끝까지 삼키지 않는다)
        let huge = vec![b'x'; 10_000_000];
        let mut r: &[u8] = &huge;
        assert!(matches!(read_bounded_line(&mut r, &mut buf, 1_000).await.unwrap(), Line::TooLong));
        assert!(buf.len() <= 1_000 && r.len() > 9_000_000, "buf {} left {}", buf.len(), r.len());
        // 개행이 있어도 줄이 상한보다 길면 마찬가지다
        buf.clear();
        let mut long = vec![b'y'; 5_000];
        long.push(b'\n');
        let mut r2: &[u8] = &long;
        assert!(matches!(read_bounded_line(&mut r2, &mut buf, 1_000).await.unwrap(), Line::TooLong));
    }

    #[test]
    fn web_read_text_pages_from_an_offset() {
        // 헬퍼가 offset + max_chars까지 담아 준 글에서 offset 뒤만 돌려주고 이어 읽을 자리를 적는다
        let mut r = json!({ "text": "0123456789", "total_chars": 30, "truncated": true });
        page_text(&mut r, 4);
        assert_eq!((r["text"].as_str(), r["offset"].as_u64(), r["next_offset"].as_u64(), r["truncated"].as_bool()), (Some("456789"), Some(4), Some(10), Some(true)));
        // 끝까지 읽었다
        let mut end = json!({ "text": "0123456789", "total_chars": 10 });
        page_text(&mut end, 8);
        assert_eq!((end["text"].as_str(), end["next_offset"].is_null(), end["truncated"].as_bool()), (Some("89"), true, Some(false)));
        // 헬퍼의 한도에 닿아 더 이어 읽을 수 없으면 그렇다고 알린다(next_offset 없음)
        let mut capped = json!({ "text": "x".repeat(LIGHT_MAX_CHARS), "total_chars": LIGHT_MAX_CHARS + 50 });
        page_text(&mut capped, LIGHT_MAX_CHARS - 10);
        assert_eq!((capped["next_offset"].is_null(), capped["source_truncated"].as_bool(), capped["truncated"].as_bool()), (true, Some(true), Some(true)));
    }

    #[test]
    fn local_hosts_are_recognised() {
        for yes in ["http://localhost:3000/", "http://127.0.0.1/", "http://192.168.0.5/", "http://10.1.2.3/", "http://[::1]:80/", "http://app.localhost/", "http://169.254.1.1/"] {
            assert!(is_local_host(&Url::parse(yes).unwrap()), "{yes}");
        }
        for no in ["https://example.com/", "http://8.8.8.8/", "http://localhost.evil.com/"] {
            assert!(!is_local_host(&Url::parse(no).unwrap()), "{no}");
        }
    }

    #[test]
    fn helper_errors_map_to_agent_error_kinds() {
        assert_eq!(map_kind("policy"), Kind::Denied);
        assert_eq!(map_kind("timeout"), Kind::Timeout);
        assert_eq!(map_kind("invalid"), Kind::Invalid);
        assert_eq!(map_kind("memory"), Kind::Failed);
        assert_eq!(map_kind("network"), Kind::Failed);
    }
}
