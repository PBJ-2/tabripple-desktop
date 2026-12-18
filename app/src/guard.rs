//! `tabripple://` 요청 검사: 웹 페이지(http(s)·file·blob·data·확장 등 어느 출처든)가 동결 화면과 보관함에 닿지 못하게 한다.
//!
//! 동결 화면·보관함은 우리 컨트롤러(CDP: 브라우저가 시작한 이동)와, 그 화면 안에서 사용자가 하는 이동(같은 스킴이 시작한 요청)으로만 연다.
//! 판단은 순수 함수(`decide`, `browse`)이고, CEF 쪽 연결은 아래 처리기들이 맡는다.
//! - `GuardRequestHandler::resource_request_handler`(입출력 스레드): 모든 요청(이동·그림·fetch·미리 가져오기)을 시작한 출처로 가른다.
//!   막을 요청에는 `on_before_resource_load`가 취소하는 처리기를 돌려준다.
//! - `GuardRequestHandler::on_before_browse`(UI 스레드): 프레임 안으로의 이동과, 리다이렉트로 이 스킴에 들어오는 이동을 막는다.
//! - 같은 `resource_request_handler`가 사용자 탭이 다른 앱의 스킴으로 가는 이동을 macOS에 넘기는 처리기도 돌려준다(`launches_external_app`).
//! - `GuardContextHandler`: 크롬 UI가 만든 다른 프로필(시크릿 창 등)의 브라우저 없는 요청(서비스 워커 등)에도 같은 판단을 쓴다.
//!
//! 스킴 등록에서 CORS·Fetch를 빼(`scheme_reg.rs`) 렌더러도 웹의 fetch·XHR을 보내지 않고, 응답 머리글(`tabripple_core::site::security_headers`)이
//! 프레임에 넣기(frame-ancestors, XFO)와 다른 출처의 그림 쓰기(CORP)를 한 번 더 막는다. 이 파일은 그중 브라우저 프로세스의 관문이다.

use crate::engine::FROZEN_BASE;
use cef::*;
use tabripple_core::{app_nav, archive_page, frozen_url};

const SCHEME_PREFIX: &str = "tabripple://";

/// `ui::PageTransition`(= `cef_transition_type_t`)의 핵심 종류 마스크와 값.
const TT_SOURCE_MASK: u32 = 0xFF;
const TT_RELOAD: u32 = 8;
const TT_FORWARD_BACK_FLAG: u32 = 0x0100_0000;
const TT_CLIENT_REDIRECT_FLAG: u32 = 0x4000_0000;
const TT_SERVER_REDIRECT_FLAG: u32 = 0x8000_0000;
/// 핵심 종류 중 브라우저만 만드는 것: `Page.navigate`의 기본값 TYPED와 `Target.createTarget`의 AUTO_TOPLEVEL.
const TT_TYPED: u32 = 1;
const TT_AUTO_TOPLEVEL: u32 = 6;

/// 웹 콘텐츠가 만들 수 없는 이동 종류인가. 렌더러가 시작한 이동(링크, `location`, `window.open`, 양식, 새로 고침)은 크로미움이 LINK·FORM_SUBMIT·RELOAD(+CLIENT_REDIRECT)로 매기고,
/// TYPED·AUTO_TOPLEVEL은 브라우저 프로세스가 직접 여는 이동(주소창, CDP)만 갖는다. 뒤로·앞으로(기록 이동)와 리다이렉트는 앱이 연 이동이 아니다.
fn browser_only_transition(transition: u32) -> bool {
    if transition & (TT_FORWARD_BACK_FLAG | TT_CLIENT_REDIRECT_FLAG | TT_SERVER_REDIRECT_FLAG) != 0 {
        return false;
    }
    matches!(transition & TT_SOURCE_MASK, TT_TYPED | TT_AUTO_TOPLEVEL)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 탭(최상위 프레임) 이동.
    MainFrame,
    /// iframe·frame·object 안의 이동.
    SubFrame,
    /// 그림·스타일·fetch·XHR·미리 가져오기 등.
    Subresource,
}

#[derive(Debug, Clone, Copy)]
pub struct Req<'a> {
    pub url: &'a str,
    /// 요청을 시작한 문서의 출처(`https://a.com`, `tabripple://frozen`, 불투명 출처면 `null`). 브라우저가 시작한 요청(주소창, 크롬 UI)은 없다.
    /// 우리 컨트롤러의 CDP 이동(`Target.createTarget`)은 `null`로 오므로 `app_nav`에 적어 둔 주소만 들인다.
    pub initiator: Option<&'a str>,
    pub kind: Kind,
    /// 이동의 `TransitionType` 원시 값(이동이 아니면 아무 값이나).
    pub transition: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny(&'static str),
}

/// `tabripple://`(대소문자 무시) 주소인가.
pub fn is_ours(url: &str) -> bool {
    url.get(..SCHEME_PREFIX.len()).is_some_and(|p| p.eq_ignore_ascii_case(SCHEME_PREFIX))
}

/// `tabripple://<host>/…`의 출처 `tabripple://<host>`(소문자).
fn origin_of(url: &str) -> String {
    let rest = &url[SCHEME_PREFIX.len()..];
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    format!("{SCHEME_PREFIX}{}", host.to_ascii_lowercase())
}

/// `tabripple://settings…` 주소면 (권한 부분 소문자, 경로)를 돌려준다. 주소에 `user@`나 `:포트`가 붙은 변형도 설정 화면으로 알아본다.
/// 호출하는 쪽이 `is_ours`를 먼저 확인한다.
fn settings_parts(url: &str) -> Option<(String, &str)> {
    let rest = &url[SCHEME_PREFIX.len()..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    host.eq_ignore_ascii_case("settings").then(|| (authority.to_ascii_lowercase(), tail.split(['?', '#']).next().unwrap_or("")))
}

/// 상태를 바꾸는 주소(눌러야만 일어나야 하는 일): 동결 화면의 되살림·빈 구간 알림, 보관함의 다시 열기, 설정 화면의 모든 저장·삭제·지우기(화면 자신 말고는 `/` 아래의 모든 경로).
/// 같은 화면이 시작한 요청으로만 받는다(주소창에 쳐 넣거나 기록에서 다시 불러도 일어나지 않는다).
fn is_action(url: &str) -> bool {
    if let Some((_, path)) = is_ours(url).then(|| settings_parts(url)).flatten() {
        return !path.is_empty() && path != "/";
    }
    let path = url.split(['?', '#']).next().unwrap_or("");
    // 동결 화면은 기본 호스트와 확대 단계마다의 호스트(`tabripple://frozen-z110/` …)에 있다
    if let Some(p) = frozen_url::parse(FROZEN_BASE, path) {
        return matches!(p.rest.as_str(), "revive" | "gap" | "keep");
    }
    path.eq_ignore_ascii_case("tabripple://devices/open") || path == format!("{}restore", archive_page::BASE)
}

/// 요청 하나를 들일지 정한다. `expected`는 컨트롤러가 기다리는 동결 이동인지 묻는다(`frozen_url::navigation_expected`).
/// `app_started`는 앱이 직접 시작한다고 적어 둔 이동인지 묻고, 맞으면 적힌 것을 지운다(`app_nav::admit`). 불투명 출처(`"null"`)가 시작한 탭 이동에서만 묻는다.
/// `moved`(시작한 출처, 주소)는 컨트롤러가 한 동결 화면 호스트에서 다른 동결 화면 호스트로 옮긴다고 적어 둔 이동인지 묻고, 맞으면 적힌 것을 지운다
/// (`frozen_url::admit_move`). 동결 화면이 시작한 동결 화면으로의 탭 이동에서만 묻는다.
pub fn decide(req: &Req, expected: impl FnOnce(&str) -> bool, app_started: impl FnOnce(&str) -> bool, moved: impl FnOnce(&str, &str) -> bool) -> Verdict {
    if !is_ours(req.url) {
        return Verdict::Allow;
    }
    // 우리 화면은 프레임에 들어가지 않는다(응답의 frame-ancestors·XFO와 같은 뜻을 요청 단계에서)
    if req.kind == Kind::SubFrame {
        return Verdict::Deny("tabripple pages never load in a frame");
    }
    // 설정 화면은 정식 주소(`tabripple://settings/…`)로만 연다: `user@`나 `:포트`가 붙은 변형은 시작한 출처 비교를 피하려는 것이다
    if settings_parts(req.url).is_some_and(|(authority, _)| authority != "settings") {
        return Verdict::Deny("settings url is not in its canonical form");
    }
    let target = origin_of(req.url);
    let initiator = req.initiator.map(|i| i.trim_end_matches('/').to_ascii_lowercase()).filter(|i| !i.is_empty());
    if is_action(req.url) {
        return match initiator {
            Some(i) if i == target => Verdict::Allow,
            _ => Verdict::Deny("actions only come from the same tabripple page"),
        };
    }
    let Some(initiator) = initiator else {
        // 브라우저가 시작한 요청: 사용자가 친 주소, 크롬 UI(닫은 탭 다시 열기 등). 우리 컨트롤러의 CDP 이동은 이 크로미움에서 `"null"`로 와서 아래에서 가른다
        return Verdict::Allow;
    };
    if initiator == target {
        return Verdict::Allow;
    }
    // 복원이 복사본 문서 안에서 만든 기록 항목을 그 항목의 제 주소로 옮기는 이동(`history::load_in_place_entry`): 복사본의 확대 단계 호스트(`tabripple://frozen-z110`)에서
    // 기본 호스트의 자리표시 화면으로 간다. 동결 화면끼리의 탭 이동이고 컨트롤러가 그 짝을 적어 둔 것만 한 번 들인다(바꾸는 주소는 위에서 이미 걸렀다)
    if req.kind == Kind::MainFrame
        && frozen_url::is_frozen(FROZEN_BASE, req.url)
        && frozen_url::is_frozen(FROZEN_BASE, &format!("{initiator}/"))
        && moved(&initiator, req.url)
    {
        return Verdict::Allow;
    }
    // 위에서 옮긴 기록 항목을 새로 고치거나 뒤로·앞으로 가며 다시 여는 것: 크로미움은 그 항목에 처음 시작한 출처(확대 단계 호스트)를 그대로 싣는다.
    // 이미 기록에 있는 동결 화면 항목이고(바꾸는 주소는 위에서 걸렀다) 웹 페이지는 다른 탭의 기록을 움직일 수 없다
    if req.kind == Kind::MainFrame
        && frozen_url::is_frozen(FROZEN_BASE, req.url)
        && frozen_url::is_frozen(FROZEN_BASE, &format!("{initiator}/"))
        && (req.transition & TT_FORWARD_BACK_FLAG != 0 || req.transition & TT_SOURCE_MASK == TT_RELOAD)
    {
        return Verdict::Allow;
    }
    if is_ours(&initiator) {
        return Verdict::Deny("one tabripple page cannot reach another");
    }
    // 앱이 `Target.createTarget`·`Page.navigate`로 직접 여는 탭(보관함·설정 화면·세션 복원)은 시작한 출처가 불투명 출처 `"null"`로 온다.
    // 샌드박스 iframe·`data:` 문서도 같은 `"null"`이라 값만으로는 통과시키지 않는다. 앱이 그 주소를 시작한다고 미리 적어 둔 주소이고, 이동 종류도 브라우저만 만드는 것일 때만 한 번 들인다.
    // 이동 종류를 먼저 보는 것이 중요하다: 웹이 같은 주소로 먼저 이동해 와도(LINK 등) 적어 둔 것을 쓰지 못하고, 앱의 진짜 이동이 그 등록을 쓴다.
    if req.kind == Kind::MainFrame && initiator == "null" && browser_only_transition(req.transition) && app_started(req.url) {
        return Verdict::Allow;
    }
    if req.kind != Kind::MainFrame {
        return Verdict::Deny("web content cannot load tabripple resources");
    }
    // 아래는 웹(또는 확장·파일 등)이 시작한 것으로 보이는 탭 이동 중에 우리 것인 경우다.
    // 크롬 자체 화면(chrome://history의 기록 항목, 새 탭 페이지의 자주 가는 사이트)을 누른 이동
    if initiator.starts_with("chrome://") {
        return Verdict::Allow;
    }
    // 뒤로·앞으로 가기, 새로 고침, 세션 복원·탭 복제(크로미움이 복원한 항목을 새로 고침으로 다시 연다): 이미 기록에 있는 항목이다.
    // 기록 항목은 처음 만들 때 이 검사를 지났고, 웹 페이지는 다른 탭의 기록을 움직일 수 없다.
    if req.transition & TT_FORWARD_BACK_FLAG != 0 || req.transition & TT_SOURCE_MASK == TT_RELOAD {
        return Verdict::Allow;
    }
    // 동결: 컨트롤러가 그 웹 페이지 안에서 `location.replace`로 보낸 이동(`frozen_url::expect_navigation`)
    if frozen_url::is_frozen(FROZEN_BASE, req.url) && expected(req.url) {
        return Verdict::Allow;
    }
    Verdict::Deny("web content cannot navigate to tabripple pages")
}

/// UI 스레드의 이동 검사(`on_before_browse`): 프레임 안으로의 이동과, 리다이렉트로 이 스킴에 들어오는 이동을 막는다.
/// 우리 응답은 같은 스킴 안에서도 서버 리다이렉트를 쓰지 않으므로(보관함 다시 열기는 문서 안 새로 고침) 이 스킴으로 끝나는 리다이렉트는 모두 바깥에서 온 것이다.
pub fn browse(url: &str, main_frame: bool, is_redirect: bool) -> Verdict {
    if !is_ours(url) {
        Verdict::Allow
    } else if !main_frame {
        Verdict::Deny("tabripple pages never load in a frame")
    } else if is_redirect {
        Verdict::Deny("redirects into tabripple:// are not allowed")
    } else {
        Verdict::Allow
    }
}

/// 핵심 종류 중 브라우저 쪽에서만 시작되는 탭 이동: 주소창(TYPED, GENERATED, KEYWORD), 북마크(AUTO_BOOKMARK), 앱·CDP(AUTO_TOPLEVEL), 새로 고침(RELOAD).
const TT_AUTO_BOOKMARK: u32 = 2;
const TT_GENERATED: u32 = 5;
const TT_KEYWORD: u32 = 9;

/// 예전 설정 화면(`tabripple://settings/`)으로 가는 탭 이동을 크롬 설정 화면의 탭리플 칸으로 돌릴 주소. 탭리플 설정은 이제 크롬 설정 화면 안에 그려진다
/// (`tabripple_agent::chrome_settings`): 북마크·주소창·세션 복원으로 예전 주소에 와도 같은 설정 칸을 보인다. `?confirm=wipe`는 지우기 확인 창이고,
/// 예전 화면의 칸 앵커(`#memory` 등)는 그 칸(`?tabripple=memory`)이다(`#wipe`는 확인 창을 띄우지 않고 지우기 칸으로 옮기기만 하는 `?tabripple=wipe-card`).
/// 돌리는 것은 사용자나 브라우저가 시작한 새 이동뿐이다(주소창, 북마크, 앱, 새로 고침). 웹이 시작했을 수 있는 이동(링크·양식·문서 안 새로 고침·리다이렉트)은
/// 돌리지 않고 원래대로 요청 검사(`decide`)가 가른다: 웹 페이지가 예전 주소를 거쳐 크롬 설정 화면을 열지 못하게. 바꾸는 주소(`…/memory` 등)는 돌리지 않는다.
/// 프레임 안의 이동, 정식 주소가 아닌 꼴(`user@`·`:포트`)도 돌리지 않는다(검사가 막는다).
///
/// 기록을 지키려고 돌리지 않는 것: 돌리는 방법은 이 이동을 멈추고 지금 항목 뒤에 새 이동을 거는 것뿐이다(CEF에는 기록 항목을 바꿔 끼우는 이동이 없고,
/// `tabripple://`에서 `chrome://`로의 리다이렉트는 크로미움이 막는다). 그래서
/// - 뒤로/앞으로 가기(`can_go_forward`와 상관없이)는 돌리지 않는다: 멈추고 새로 걸면 그 자리에 가지 못하고 지금 항목 뒤에 새 항목이 생겨 앞으로 갈 항목이 지워지고,
///   다시 뒤로 가면 같은 예전 항목에 걸려 그 앞으로 영영 가지 못했다. 예전 설정 화면이 그대로 열린다(같은 저장된 값, 같은 열쇠 검사로 바뀐다).
/// - 새로 고침은 앞으로 갈 항목이 없을 때만 돌린다(`can_go_forward`가 거짓): 있으면 새 이동이 그 항목들을 지운다. 그때는 예전 화면을 다시 불러온다.
pub fn settings_redirect(url: &str, main_frame: bool, transition: u32, can_go_forward: bool) -> Option<String> {
    if !main_frame || !is_ours(url) || transition & (TT_CLIENT_REDIRECT_FLAG | TT_SERVER_REDIRECT_FLAG | TT_FORWARD_BACK_FLAG) != 0 {
        return None;
    }
    let (authority, path) = settings_parts(url)?;
    if authority != "settings" || !(path.is_empty() || path == "/") {
        return None;
    }
    let core = transition & TT_SOURCE_MASK;
    let fresh = matches!(core, TT_TYPED | TT_AUTO_BOOKMARK | TT_GENERATED | TT_AUTO_TOPLEVEL | TT_KEYWORD) || (core == TT_RELOAD && !can_go_forward);
    if !fresh {
        return None;
    }
    let (rest, fragment) = url.split_once('#').unwrap_or((url, ""));
    let query = rest.split_once('?').map(|(_, q)| q).unwrap_or("");
    let card = if query.split('&').any(|kv| kv == "confirm=wipe") {
        Some("wipe")
    } else {
        // 예전 화면의 칸 앵커는 크롬 설정 화면 칸의 id와 같다. 지우기 칸은 그 id의 주소가 확인 창을 띄우므로 옮기기만 하는 주소로 간다
        tabripple_agent::chrome_settings::CARD_IDS
            .iter()
            .copied()
            .find(|id| fragment.eq_ignore_ascii_case(id))
            .map(|id| if id == "wipe" { tabripple_agent::chrome_settings::WIPE_CARD } else { id })
    };
    Some(tabripple_agent::chrome_settings::section_url(card))
}

/// 다른 앱이 "이 주소·문서를 열어 달라"고 보낸 것(Finder에서 연 문서, 메일의 링크, 기본 브라우저로 온 주소)을 탭으로 열어도 되는가.
/// 브라우저가 직접 여는 이동(`load_url`)은 시작한 출처가 없어 `decide`가 막지 않으므로, 바깥에서 온 주소는 여기서 먼저 거른다:
/// http(s)와 로컬 문서(`file:///…`)만 들이고, `tabripple://`(동결 화면·보관함·설정 화면)과 `chrome://`·`javascript:`·`data:` 같은 나머지는 모두 거절한다.
pub fn external_open(url: &str) -> Verdict {
    let url = url.trim();
    if url.is_empty() || url.len() > 32 * 1024 {
        return Verdict::Deny("empty or oversized address");
    }
    if url.bytes().any(|b| b.is_ascii_control()) {
        return Verdict::Deny("address has control characters");
    }
    if is_ours(url) {
        return Verdict::Deny("tabripple pages cannot be opened by other apps");
    }
    let lower = url.to_ascii_lowercase();
    let after = |prefix: &str| lower.strip_prefix(prefix).filter(|rest| !rest.is_empty() && !rest.starts_with('/'));
    if after("http://").is_some() || after("https://").is_some() {
        return Verdict::Allow;
    }
    // 로컬 문서: 호스트가 없거나 localhost인 파일 주소만(다른 호스트의 `file://서버/…`는 네트워크 공유를 부른다)
    if lower.starts_with("file:///") || lower.starts_with("file://localhost/") {
        return Verdict::Allow;
    }
    Verdict::Deny("only http, https and local file addresses can be opened by other apps")
}

/// 브라우저가 스스로 다루는 스킴과 우리 스킴: 이 주소로의 이동은 다른 앱을 부르지 않는다.
const BROWSER_SCHEMES: &[&str] = &[
    "http", "https", "ws", "wss", "file", "ftp", "data", "blob", "filesystem", "javascript", "about", "view-source",
    "chrome", "chrome-untrusted", "chrome-extension", "chrome-search", "devtools", "tabripple",
];
/// 이 출처·화면에서 시작한 이동은 다른 앱을 열지 않는다: 우리 화면(복사본·보관함·예전 설정 화면), 크롬 화면(설정 화면 등), 개발자 도구.
const INTERNAL_SCHEMES: &[&str] = &["tabripple", "chrome", "chrome-untrusted", "devtools"];

/// 주소의 스킴(소문자). 스킴 꼴(`[a-z][a-z0-9+.-]*:`)이 아니면 None.
fn scheme_of(url: &str) -> Option<String> {
    let (scheme, _) = url.split_once(':')?;
    let mut chars = scheme.chars();
    (chars.next()?.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))).then(|| scheme.to_ascii_lowercase())
}

/// 다른 앱의 스킴(`antigravity://`, `zoommtg://`, `mailto:` …)으로 가는 이동을 macOS에 넘길지 정한다. 넘기면 크로미움이 크롬과 같이 처리한다
/// (`ChromeContentBrowserClient::HandleExternalProtocol`: 크롬의 확인 창이나 바로 열기, 여는 앱이 없으면 아무것도 하지 않음).
/// 탭은 보던 화면에 남는다. 넘기지 않으면 오류 화면(`ERR_UNKNOWN_URL_SCHEME`)이 된다.
/// - 탭의 이동이든 프레임 안의 이동이든 넘긴다(크롬처럼 iframe이 연 `zoommtg:` 등도 연다). 사용자가 눌렀는지, 샌드박스 프레임인지, 연달아 여는지는
///   넘겨받은 크로미움이 크롬과 똑같이 따진다(`ExternalProtocolHandler`: 확인 창, 사용자 동작 없는 연이은 열기 막기, 샌드박스 플래그).
/// - 브라우저가 다루는 스킴(`file:`·`javascript:`·`data:`·`chrome:`·`tabripple:` 등)은 넘기지 않는다.
/// - 우리 화면·크롬 화면이 시작했거나(`initiator`) 그 화면을 보이던 탭(`page`: 탭의 최상위 문서 주소)의 이동은 넘기지 않는다. 복사본 안의 프레임도 넘기지 않는다.
/// - 사용자가 다루는 탭이어야 한다(`users_tab`, 맨 끝에 묻는다): 에이전트가 조작하는(숨은) 작업공간의 탭은 넘기지 않는다.
pub fn launches_external_app(url: &str, initiator: Option<&str>, page: &str, users_tab: impl FnOnce() -> bool) -> bool {
    let Some(scheme) = scheme_of(url) else { return false };
    if BROWSER_SCHEMES.contains(&scheme.as_str()) {
        return false;
    }
    let internal = |u: &str| scheme_of(u).is_some_and(|s| INTERNAL_SCHEMES.contains(&s.as_str()));
    if initiator.is_some_and(internal) || internal(page) {
        return false;
    }
    users_tab()
}

fn log_denied(url: &str, why: &str) {
    // 주소에는 원래 주소(`?u=`)가 실려 있으므로 출처·경로까지만 남긴다(진단 로그는 시험 빌드에서만 켜진다)
    let path = url.split(['?', '#']).next().unwrap_or("");
    tabripple_core::trace::log(format!("guard: denied {path}: {why}"));
}

/// CEF 요청에서 판단 재료를 꺼내 `decide`를 부른다. 막을 요청이면 취소 처리기를 돌려준다.
fn check(request: Option<&mut Request>, is_navigation: i32, request_initiator: Option<&CefString>) -> Option<ResourceRequestHandler> {
    let request = request?;
    let url = CefString::from(&request.url()).to_string();
    if !is_ours(&url) {
        return None;
    }
    let initiator = request_initiator.map(|s| s.to_string());
    let resource = request.resource_type().get_raw();
    let kind = if resource == ResourceType::MAIN_FRAME.get_raw() {
        Kind::MainFrame
    } else if resource == ResourceType::SUB_FRAME.get_raw() {
        Kind::SubFrame
    } else if is_navigation != 0 {
        // 이동인데 종류가 다른 경우(개체 등)는 프레임 안 이동처럼 다룬다
        Kind::SubFrame
    } else {
        Kind::Subresource
    };
    let req = Req { url: &url, initiator: initiator.as_deref(), kind, transition: request.transition_type().get_raw() };
    match decide(&req, |u| frozen_url::navigation_expected(FROZEN_BASE, u), app_nav::admit, |i, u| frozen_url::admit_move(FROZEN_BASE, i, u)) {
        // 들인 요청에는 아무것도 바꾸지 않는 처리기를 돌려준다: None이면 CEF가 같은 요청을 요청 컨텍스트 처리기로도 물어,
        // 앱이 적어 둔 이동(한 번만 통과한다)이 두 번째 검사에서 막힌다. 처리기가 있으면 컨텍스트 처리기는 불리지 않는다
        Verdict::Allow => Some(Passthrough::new()),
        Verdict::Deny(why) => {
            // 시작한 출처(웹 주소는 로그가 가린다)·종류·이동 종류도 남긴다: 앱이 연 이동이 막혔을 때 어디서 온 것인지 알아보는 단서다
            log_denied(&url, &format!("{why} (initiator={:?} kind={:?} transition={:#x})", req.initiator, req.kind, req.transition));
            Some(Blocker::new())
        }
    }
}

wrap_resource_request_handler! {
    struct Blocker;

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CANCEL
        }
    }
}

wrap_resource_request_handler! {
    struct Passthrough;

    impl ResourceRequestHandler {
        // 기본 구현은 0을 돌려주는데 CEF에서 0은 CANCEL이다: 요청을 그대로 계속하도록 적는다
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CONTINUE
        }
    }
}

/// 다른 앱의 스킴으로 가는 탭 이동이면(`launches_external_app`) 그 이동을 macOS에 넘기는 처리기를 돌려준다.
/// CEF는 처리기가 없거나 `allow_os_execution`을 켜지 않은 요청을 `ERR_UNKNOWN_URL_SCHEME`으로 끝내 오류 화면을 띄운다.
fn external_app(browser: Option<&Browser>, request: Option<&Request>, request_initiator: Option<&CefString>) -> Option<ResourceRequestHandler> {
    let (browser, request) = (browser?, request?);
    let url = CefString::from(&request.url()).to_string();
    // 거의 모든 요청은 브라우저가 다루는 스킴이다: 탭 문서 주소를 읽기 전에 거른다
    if scheme_of(&url).is_none_or(|s| BROWSER_SCHEMES.contains(&s.as_str())) {
        return None;
    }
    // 프레임 안의 이동이어도 탭이 보이는 문서(최상위 프레임)로 우리 화면인지 가린다
    let page = browser.main_frame().map(|f| CefString::from(&f.url()).to_string()).unwrap_or_default();
    let initiator = request_initiator.map(|s| s.to_string());
    launches_external_app(&url, initiator.as_deref(), &page, || is_users_browser(browser)).then(ExternalApp::new)
}

/// 이 브라우저(탭)가 사용자가 다루는 탭인가(`engine::is_users_tab`). `window.open('zoommtg:…')`·`target=_blank` 링크로 막 만들어진 탭은 첫 이동이
/// 컨트롤러가 그 탭을 알기 전에 오므로, 컨트롤러가 아직 모르는 탭이면 그 탭을 연 탭(`opener_identifier`)이 사용자 탭인지로 정한다.
/// 에이전트 작업공간의 탭이나 에이전트가 방금 조작한 사용자 탭이 연 탭은 아니다. 연 탭을 모르면(연 쪽 없이 만든 탭) 넘기지 않는다.
fn is_users_browser(browser: &Browser) -> bool {
    let own = crate::footprint::target_of(browser.identifier());
    if own.as_deref().is_some_and(crate::engine::is_users_tab) {
        return true;
    }
    let known = own.is_some_and(|t| crate::engine::controller().is_some_and(|c| c.list_tabs().iter().any(|x| x.id == t)));
    if known {
        return false;
    }
    let opener = browser.host().map(|h| h.opener_identifier()).unwrap_or(0);
    opener != 0 && crate::footprint::target_of(opener).is_some_and(|t| crate::engine::is_users_tab(&t))
}

wrap_resource_request_handler! {
    struct ExternalApp;

    impl ResourceRequestHandler {
        // 기본 구현의 0은 CANCEL이다(`Passthrough`): 취소하면 아래가 불리지 않는다
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CONTINUE
        }

        // 브라우저가 다루지 못한 요청(입출력 스레드): macOS에 넘기면 CEF가 요청을 오류 없이 거두고 크로미움의 바깥 앱 열기에 맡긴다
        fn on_protocol_execution(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            allow_os_execution: Option<&mut i32>,
        ) {
            if let Some(allow) = allow_os_execution {
                *allow = 1;
            }
        }
    }
}

wrap_task! {
    struct LoadInFrame {
        frame: Frame,
        url: String,
    }

    impl Task {
        fn execute(&self) {
            if self.frame.is_valid() == 1 {
                self.frame.load_url(Some(&CefString::from(self.url.as_str())));
            }
        }
    }
}

wrap_request_handler! {
    pub struct GuardRequestHandler;

    impl RequestHandler {
        fn on_before_browse(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: i32,
            is_redirect: i32,
        ) -> i32 {
            let Some(request) = request else { return 0 };
            let url = CefString::from(&request.url()).to_string();
            let main = frame.as_ref().is_some_and(|f| f.is_main() != 0);
            // 끝내기가 이탈 확인을 닫지 않고 받으려고 건 이동: beforeunload를 지났으니("나가기") 멈추고 끝내기에 알린다(`quit::probe_reached`)
            if main && browser.as_ref().is_some_and(|b| crate::quit::probe_reached(b.identifier(), &url)) {
                return 1;
            }
            if main && browser.as_ref().and_then(|b| crate::footprint::target_of(b.identifier())).is_some_and(|target| crate::sync_app::intercept(&target, &url)) {
                return 1;
            }
            // 예전 설정 화면 주소: 이 이동을 멈추고 같은 탭에 크롬 설정 화면의 탭리플 칸을 연다(이 처리기 안에서 바로 이동하지 않고 다음 작업으로)
            if is_redirect == 0 {
                // 이 이동 전의 기록: 앞으로 갈 항목이 있는가(새로 고침을 새 이동으로 바꾸면 그 항목들이 지워진다)
                let can_go_forward = browser.as_ref().is_some_and(|b| b.can_go_forward() != 0);
                if let (Some(to), Some(f)) = (settings_redirect(&url, main, request.transition_type().get_raw(), can_go_forward), frame.as_deref()) {
                    tabripple_core::trace::log("guard: the old settings address now opens the TabRipple section of chrome://settings");
                    post_task(ThreadId::UI, Some(&mut LoadInFrame::new(f.clone(), to)));
                    return 1;
                }
            }
            match browse(&url, main, is_redirect != 0) {
                Verdict::Allow => 0,
                Verdict::Deny(why) => {
                    log_denied(&url, why);
                    1
                }
            }
        }

        // 링크를 새 탭으로 여는 요청(가운데·Cmd+클릭 등): 에이전트 쪽 탭에서 온 것이면 취소하고 에이전트가 만들고, 사용자 탭이면 크롬이 그대로 연다(`handler::route_link_open`).
        fn on_open_urlfrom_tab(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
        ) -> i32 {
            crate::handler::route_link_open(browser, frame, target_url, target_disposition)
        }

        fn resource_request_handler(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            is_navigation: i32,
            _is_download: i32,
            request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            let mut request = request;
            // 우리 주소의 요청은 검사가 처리기를 정한다(통과·취소). 웹의 글꼴 요청에는 HTML 복사본이 쓸 바이트를 지나가는 길에서 모으는 처리기를 건다(`fonttee`)
            if let Some(h) = check(request.as_deref_mut(), is_navigation, request_initiator) {
                return Some(h);
            }
            // 사용자 탭이 다른 앱의 스킴으로 가는 이동은 크롬처럼 그 앱에 넘긴다
            if let Some(h) = external_app(browser.as_deref(), request.as_deref(), request_initiator) {
                return Some(h);
            }
            crate::fonttee::handler_for(browser, request)
        }
    }
}

wrap_request_context_handler! {
    pub struct GuardContextHandler;

    impl RequestContextHandler {
        // 새 프로필에도 집에 전화하기 줄이기 설정값을 건다(`privacy.rs`). 사용자가 프로필 메뉴로 연 다른 크롬 프로필도 같다
        fn on_request_context_initialized(&self, request_context: Option<&mut RequestContext>) {
            if let Some(context) = request_context {
                crate::privacy::apply_profile_prefs(context);
                // 크롬의 "항상 활성 상태로 유지할 사이트"를 탭리플 목록으로 한 번 옮긴다(`memsave`)
                crate::memsave::profile_opened(context);
            }
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            is_navigation: i32,
            _is_download: i32,
            request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            check(request, is_navigation, request_initiator)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: u32 = 0;
    const TYPED: u32 = 1;
    const CLIENT_REDIRECT: u32 = 0x4000_0000;

    #[test]
    fn other_apps_can_open_web_pages_and_local_documents_only() {
        for ok in ["https://a.test/x?y=1", "HTTP://A.test/", " https://a.test/ ", "file:///Users/me/doc.html", "file://localhost/tmp/a.pdf"] {
            assert_eq!(external_open(ok), Verdict::Allow, "{ok}");
        }
        for bad in [
            "tabripple://settings/",
            "TabRipple://frozen/abc/revive",
            " tabripple://archive/",
            "chrome://settings",
            "chrome://safe-browsing",
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
            "view-source:https://a.test/",
            "about:blank",
            "file://server/share/a.html",
            "https://",
            "http:///x",
            "",
            "https://a.te\nst/",
            "ftp://a.test/",
        ] {
            assert!(matches!(external_open(bad), Verdict::Deny(_)), "{bad:?}");
        }
    }

    /// 사용자 탭이 웹 페이지에서(프레임 안에서도) 다른 앱의 스킴으로 가면 macOS에 넘긴다. 에이전트 작업공간의 탭, 브라우저가 다루는 스킴,
    /// 우리 화면·크롬 화면에서 시작했거나 그 화면을 보이던 탭의 이동은 넘기지 않는다(오류 화면이다).
    #[test]
    fn only_user_tabs_hand_other_apps_schemes_to_macos() {
        let web = Some("https://accounts.google.com");
        let page = "https://accounts.google.com/signin";
        for url in ["antigravity://oauth-success", "vscode://file/a", "zoommtg://zoom.us/join?confno=1", "slack://open", "mailto:a@b.test", "tel:+821012345678", "itms-apps://apps.apple.com/app/id1", "Zoommtg://x"] {
            assert!(launches_external_app(url, web, page, || true), "{url}");
            // 브라우저가 연 이동(시작한 출처가 없다)과 불투명 출처(샌드박스 iframe이 연 탭 이동 등)도 웹 페이지와 같다
            assert!(launches_external_app(url, None, "about:blank", || true), "{url}");
            assert!(launches_external_app(url, Some("null"), page, || true), "{url}");
            // 에이전트가 조작하는 작업공간의 탭, 아직 모르는 탭
            assert!(!launches_external_app(url, web, page, || false), "{url}");
            // 복사본·보관함·설정 화면·크롬 화면·개발자 도구에서 시작했거나 그 화면을 보이던 탭
            for internal in ["tabripple://frozen", "TabRipple://archive", "tabripple://settings", "chrome://settings", "chrome-untrusted://print", "devtools://devtools"] {
                assert!(!launches_external_app(url, Some(internal), page, || true), "{internal} → {url}");
                assert!(!launches_external_app(url, None, &format!("{internal}/x"), || true), "{internal} page → {url}");
            }
        }
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,x",
            "chrome://settings",
            "devtools://devtools/bundled/inspector.html",
            "tabripple://frozen/abc",
            "https://a.test/",
            "about:blank",
            "blob:https://a.test/1",
            "view-source:https://a.test/",
            "no-scheme",
            "1abc://x",
            "a b://x",
            "",
        ] {
            assert!(!launches_external_app(url, web, page, || true), "{url}");
        }
        // 사용자 탭인지는 다른 조건을 다 지난 뒤에만 묻는다(입출력 스레드에서 컨트롤러를 잠그는 일을 줄인다)
        assert!(!launches_external_app("https://a.test/", web, page, || panic!("asked")));
    }

    fn frozen() -> String {
        frozen_url::build(FROZEN_BASE, "0123456789abcdef0123456789abcdef", "https://bank.com/acct?x=1")
    }

    fn req(url: &str, initiator: Option<&'static str>, kind: Kind, transition: u32) -> Verdict {
        let url = url.to_string();
        decide(&Req { url: &url, initiator, kind, transition }, |_| false, |_| false, |_, _| false)
    }

    const SETTINGS: &str = tabripple_agent::settings_page::BASE;

    const WEB: [&str; 9] = [
        "https://evil.com",
        "http://evil.com",
        "file://",
        "null",
        "chrome-extension://abcdefghijklmnopabcdefghijklmnop",
        "chrome-untrusted://print",
        "devtools://devtools",
        "https://bank.com",
        "blob:https://evil.com",
    ];

    #[test]
    fn other_schemes_are_not_our_business() {
        assert_eq!(req("https://a.com/", Some("https://evil.com"), Kind::SubFrame, LINK), Verdict::Allow);
        assert_eq!(browse("https://a.com/", false, true), Verdict::Allow);
        assert!(is_ours("TabRipple://archive/") && !is_ours("tabripple:archive") && !is_ours("https://tabripple://"));
    }

    #[test]
    fn web_origins_cannot_navigate_embed_or_fetch_tabripple_urls() {
        let targets = [
            frozen(),
            format!("{FROZEN_BASE}abc/t0"),
            archive_page::BASE.to_string(),
            format!("{}?q=bank", archive_page::BASE),
            SETTINGS.to_string(),
            format!("{SETTINGS}?confirm=wipe"),
            format!("{SETTINGS}memory"),
            format!("{SETTINGS}wipe"),
        ];
        for t in &targets {
            for w in WEB {
                for kind in [Kind::MainFrame, Kind::SubFrame, Kind::Subresource] {
                    for transition in [LINK, TYPED, LINK | CLIENT_REDIRECT] {
                        assert!(matches!(req(t, Some(w), kind, transition), Verdict::Deny(_)), "{w} → {t} {kind:?} {transition:#x}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_browser_and_our_own_pages_can_open_them() {
        // 주소창·컨트롤러(CDP)·크롬 UI: 시작한 출처가 없다
        assert_eq!(req(&frozen(), None, Kind::MainFrame, TYPED), Verdict::Allow);
        assert_eq!(req(archive_page::BASE, Some(""), Kind::MainFrame, LINK), Verdict::Allow);
        // 동결 화면이 자기 타일을 불러오고, 보관함이 자기 검색 양식을 보낸다
        assert_eq!(req(&format!("{FROZEN_BASE}abc/t0"), Some("tabripple://frozen"), Kind::Subresource, LINK), Verdict::Allow);
        assert_eq!(req(&format!("{}?q=x", archive_page::BASE), Some("tabripple://archive"), Kind::MainFrame, 7), Verdict::Allow);
        assert_eq!(req(&format!("{}?q=x", archive_page::BASE), Some("TABRIPPLE://ARCHIVE/"), Kind::MainFrame, 7), Verdict::Allow);
    }

    #[test]
    fn tabripple_pages_cannot_reach_each_other() {
        assert!(matches!(req(archive_page::BASE, Some("tabripple://frozen"), Kind::MainFrame, LINK), Verdict::Deny(_)));
        assert!(matches!(req(&frozen(), Some("tabripple://archive"), Kind::MainFrame, LINK), Verdict::Deny(_)));
        assert!(matches!(req(&frozen(), Some("tabripple://frozen"), Kind::SubFrame, LINK), Verdict::Deny(_)));
    }

    #[test]
    fn actions_need_the_same_page_as_initiator() {
        let restore = format!("{}restore?id=0123456789abcdef0123456789abcdef", archive_page::BASE);
        let revive = format!("{FROZEN_BASE}abc/revive?lz=1");
        let gap = format!("{FROZEN_BASE}abc/gap?i=0");
        let keep = format!("{FROZEN_BASE}abc/keep");
        assert_eq!(req(&restore, Some("tabripple://archive"), Kind::MainFrame, LINK), Verdict::Allow);
        assert_eq!(req(&revive, Some("tabripple://frozen"), Kind::MainFrame, LINK), Verdict::Allow);
        assert_eq!(req(&gap, Some("tabripple://frozen"), Kind::Subresource, LINK), Verdict::Allow);
        assert_eq!(req(&keep, Some("tabripple://frozen"), Kind::MainFrame, LINK), Verdict::Allow);
        for t in [&restore, &revive, &gap, &keep] {
            // CSRF: 웹·다른 우리 화면·브라우저(주소창, 기록) 어느 쪽도 일을 시키지 못한다
            for i in [None, Some("https://evil.com"), Some("tabripple://frozen"), Some("tabripple://archive"), Some("chrome://history")] {
                if i.is_some_and(|i| origin_of(t) == i) {
                    continue;
                }
                for transition in [LINK, TYPED, TT_RELOAD, LINK | TT_FORWARD_BACK_FLAG] {
                    assert!(matches!(req(t, i, Kind::MainFrame, transition), Verdict::Deny(_)), "{i:?} → {t} {transition:#x}");
                }
            }
        }
    }

    /// 설정 화면: 화면(GET)은 브라우저(주소창·메뉴)와 같은 화면만 열고, 바꾸는 주소는 설정 화면이 시작한 요청만 들인다.
    /// 웹 페이지(어느 출처든)·다른 우리 화면·브라우저(주소창, 기록, 새로 고침)는 바꾸는 주소로 일을 시키지 못한다(CSRF).
    #[test]
    fn only_the_settings_page_itself_can_change_settings() {
        let actions = ["never-add", "never-remove", "live-forget", "live-detect", "memory", "ai", "ai-reseal", "client-revoke", "wipe"].map(|a| format!("{SETTINGS}{a}"));
        for a in &actions {
            assert_eq!(req(a, Some("tabripple://settings"), Kind::MainFrame, 7), Verdict::Allow, "{a}");
            assert_eq!(req(a, Some("TabRipple://Settings/"), Kind::MainFrame, 7), Verdict::Allow, "{a}");
            for i in [None, Some("https://evil.com"), Some("null"), Some("tabripple://frozen"), Some("tabripple://archive"), Some("chrome://history"), Some("chrome-extension://abcdefghijklmnopabcdefghijklmnop")] {
                for kind in [Kind::MainFrame, Kind::SubFrame, Kind::Subresource] {
                    for transition in [LINK, TYPED, TT_RELOAD, 7, LINK | TT_FORWARD_BACK_FLAG, LINK | CLIENT_REDIRECT] {
                        assert!(matches!(req(a, i, kind, transition), Verdict::Deny(_)), "{i:?} → {a} {kind:?} {transition:#x}");
                    }
                }
            }
            // 조회 문자열로 값을 실은 형태도 같다
            assert!(matches!(req(&format!("{a}?t=0123"), Some("https://evil.com"), Kind::MainFrame, LINK), Verdict::Deny(_)));
        }
        // 화면 자체: 브라우저(주소창, 메뉴, 세션 복원)와 설정 화면 자신은 열고 웹은 못 연다
        for page in [SETTINGS.to_string(), format!("{SETTINGS}?confirm=wipe")] {
            assert_eq!(req(&page, None, Kind::MainFrame, TYPED), Verdict::Allow);
            assert_eq!(req(&page, Some("tabripple://settings"), Kind::MainFrame, 7), Verdict::Allow);
            for w in WEB {
                assert!(matches!(req(&page, Some(w), Kind::MainFrame, LINK), Verdict::Deny(_)), "{w}");
            }
            assert!(matches!(req(&page, Some("tabripple://frozen"), Kind::MainFrame, LINK), Verdict::Deny(_)));
            assert!(matches!(req(&page, None, Kind::SubFrame, LINK), Verdict::Deny(_)));
        }
        // 설정 화면이 다른 우리 화면을 열 수도 없다
        assert!(matches!(req(archive_page::BASE, Some("tabripple://settings"), Kind::MainFrame, LINK), Verdict::Deny(_)));
        assert!(matches!(req(&frozen(), Some("tabripple://settings"), Kind::MainFrame, LINK), Verdict::Deny(_)));
    }

    /// 예전 설정 화면 주소는 사용자·브라우저가 시작한 새 탭 이동이면 크롬 설정 화면의 탭리플 칸으로 돌린다(`?confirm=wipe`는 지우기 확인, 칸 앵커는 그 칸).
    /// 웹이 시작했을 수 있는 이동, 프레임, 리다이렉트, 바꾸는 주소, 정식이 아닌 꼴은 돌리지 않는다(검사가 원래대로 가른다).
    /// 기록을 지키려고 뒤로/앞으로 가기와 앞으로 갈 항목이 있는 새로 고침도 돌리지 않는다(예전 화면이 열린다).
    #[test]
    fn the_old_settings_address_opens_the_section_in_chrome_settings() {
        const AUTO_TOPLEVEL: u32 = 6;
        const RELOAD: u32 = 8;
        const BOOKMARK: u32 = 2;
        const BACK: u32 = 0x0100_0000;
        for (u, tt, want) in [
            ("tabripple://settings/", TYPED, "chrome://settings/?tabripple"),
            ("tabripple://settings", BOOKMARK, "chrome://settings/?tabripple"),
            ("TabRipple://Settings/#ai", AUTO_TOPLEVEL, "chrome://settings/?tabripple=ai"),
            ("tabripple://settings/#memory", TYPED, "chrome://settings/?tabripple=memory"),
            ("tabripple://settings#never", BOOKMARK, "chrome://settings/?tabripple=never"),
            ("tabripple://settings/#clients", TYPED, "chrome://settings/?tabripple=clients"),
            ("tabripple://settings/#live", RELOAD, "chrome://settings/?tabripple=live"),
            // 지우기 칸의 앵커는 확인 창 없이 그 칸으로 옮기기만 한다. 모르는 앵커는 칸 처음
            ("tabripple://settings/#wipe", TYPED, "chrome://settings/?tabripple=wipe-card"),
            ("tabripple://settings/#nope", TYPED, "chrome://settings/?tabripple"),
            ("tabripple://settings/?confirm=wipe", TYPED, "chrome://settings/?tabripple=wipe"),
            ("tabripple://settings/?confirm=wipe#ai", TYPED, "chrome://settings/?tabripple=wipe"),
            ("tabripple://settings/", RELOAD, "chrome://settings/?tabripple"),
        ] {
            assert_eq!(settings_redirect(u, true, tt, false).as_deref(), Some(want), "{u} {tt:#x}");
        }
        // 주소창·북마크는 앞으로 갈 항목이 있어도 새 이동이다(크롬도 그 항목들을 지운다)
        assert_eq!(settings_redirect("tabripple://settings/", true, TYPED, true).as_deref(), Some("chrome://settings/?tabripple"));
        for (u, main, tt, fwd) in [
            ("tabripple://settings/", true, LINK, false),
            ("tabripple://settings/", true, 7, false),
            ("tabripple://settings/", true, RELOAD | CLIENT_REDIRECT, false),
            ("tabripple://settings/", true, TYPED | 0x8000_0000, false),
            ("tabripple://settings/", false, TYPED, false),
            ("tabripple://settings/memory", true, TYPED, false),
            ("tabripple://settings/wipe", true, TYPED, false),
            ("tabripple://user@settings/", true, TYPED, false),
            ("tabripple://settings:1/", true, TYPED, false),
            ("tabripple://archive/", true, TYPED, false),
            ("chrome://settings/", true, TYPED, false),
            ("https://a.test/", true, TYPED, false),
            // 기록 지키기: 뒤로/앞으로 가기는 그 항목에 그대로 닿고, 앞으로 갈 항목이 있는 새로 고침은 그 항목들을 지우지 않는다
            ("tabripple://settings/", true, LINK | BACK, false),
            ("tabripple://settings/", true, TYPED | BACK, true),
            ("tabripple://settings/#memory", true, RELOAD | BACK, false),
            ("tabripple://settings/", true, RELOAD, true),
        ] {
            assert_eq!(settings_redirect(u, main, tt, fwd), None, "{u} {main} {tt:#x} {fwd}");
        }
    }

    /// 예전 크롬 설정 화면이 열던 예전 설정 화면 주소(크롬 화면이 시작한 새 탭 이동)는 그대로 들인다.
    /// 그 화면에서도 바꾸는 주소로는 일을 시키지 못한다(위 시험의 `chrome://history`와 같다).
    #[test]
    fn chrome_settings_links_open_the_settings_page_but_cannot_change_it() {
        for page in [SETTINGS.to_string(), format!("{SETTINGS}#memory")] {
            assert_eq!(req(&page, Some("chrome://settings"), Kind::MainFrame, LINK), Verdict::Allow, "{page}");
            assert!(matches!(req(&page, Some("chrome://settings"), Kind::SubFrame, LINK), Verdict::Deny(_)), "never in a frame");
        }
        for a in ["memory", "ai", "live-detect", "wipe"] {
            assert!(matches!(req(&format!("{SETTINGS}{a}"), Some("chrome://settings"), Kind::MainFrame, LINK), Verdict::Deny(_)), "{a}");
        }
    }

    /// `user@settings`·`settings:1` 같은 변형 주소는 시작한 출처 비교를 피하려는 것이라 설정 화면으로 알아보고 막는다(브라우저가 시작한 요청도).
    #[test]
    fn non_canonical_settings_urls_are_refused() {
        for u in ["tabripple://user@settings/memory", "tabripple://settings:80/memory", "TABRIPPLE://x:y@SETTINGS:1/wipe", "tabripple://a@settings/"] {
            for i in [None, Some("tabripple://settings"), Some("https://evil.com")] {
                assert!(matches!(req(u, i, Kind::MainFrame, LINK), Verdict::Deny(_)), "{i:?} → {u}");
            }
        }
        // `tabripple://settings@x/`의 호스트는 x다: 설정 화면이 아니라 알 수 없는 호스트(핸들러가 404)라 이 검사 대상이 아니다
        assert!(settings_parts("tabripple://settings@x/").is_none());
        assert!(settings_parts("tabripple://archive/").is_none());
        assert_eq!(settings_parts("tabripple://settings/memory?x=1").unwrap(), ("settings".to_string(), "/memory"));
        assert_eq!(settings_parts("tabripple://settings?confirm=wipe").unwrap(), ("settings".to_string(), ""));
        assert!(!is_action(SETTINGS) && !is_action(&format!("{SETTINGS}?confirm=wipe")) && is_action(&format!("{SETTINGS}wipe")) && is_action(&format!("{SETTINGS}x/y")));
    }

    #[test]
    fn history_reload_and_restore_of_existing_entries_still_work() {
        // 동결 이동은 웹 문서 안에서 시작돼 기록 항목의 시작 출처가 그 웹 출처로 남는다
        assert_eq!(req(&frozen(), Some("https://bank.com"), Kind::MainFrame, LINK | CLIENT_REDIRECT | TT_FORWARD_BACK_FLAG), Verdict::Allow);
        assert_eq!(req(&frozen(), Some("https://bank.com"), Kind::MainFrame, TT_RELOAD), Verdict::Allow);
        // 프레임 안에서는 기록 이동이라도 안 된다
        assert!(matches!(req(&frozen(), Some("https://bank.com"), Kind::SubFrame, TT_RELOAD), Verdict::Deny(_)));
        // 크롬의 기록 화면에서 누른 항목
        assert_eq!(req(&frozen(), Some("chrome://history"), Kind::MainFrame, LINK), Verdict::Allow);
        assert!(matches!(req(&frozen(), Some("chrome://history"), Kind::Subresource, LINK), Verdict::Deny(_)));
    }

    #[test]
    fn the_controllers_in_page_freeze_passes_only_for_the_expected_url() {
        let url = frozen();
        let ask = |expected: bool, kind: Kind, u: &str| decide(&Req { url: u, initiator: Some("https://bank.com"), kind, transition: LINK | CLIENT_REDIRECT }, |_| expected, |_| false, |_, _| false);
        assert_eq!(ask(true, Kind::MainFrame, &url), Verdict::Allow);
        assert!(matches!(ask(false, Kind::MainFrame, &url), Verdict::Deny(_)));
        assert!(matches!(ask(true, Kind::SubFrame, &url), Verdict::Deny(_)));
        assert!(matches!(ask(true, Kind::Subresource, &url), Verdict::Deny(_)));
        // 기다리는 이동 표는 동결 주소만 다룬다: 보관함은 표에 있어도 안 된다
        assert!(matches!(ask(true, Kind::MainFrame, archive_page::BASE), Verdict::Deny(_)));
        // 실제 표와 이어 본다
        frozen_url::expect_navigation(FROZEN_BASE, &url);
        assert_eq!(decide(&Req { url: &url, initiator: Some("https://bank.com"), kind: Kind::MainFrame, transition: LINK }, |u| frozen_url::navigation_expected(FROZEN_BASE, u), |_| false, |_, _| false), Verdict::Allow);
        let other = frozen_url::build(FROZEN_BASE, "ffffffffffffffffffffffffffffffff", "https://bank.com/acct?x=1");
        assert!(matches!(decide(&Req { url: &other, initiator: Some("https://bank.com"), kind: Kind::MainFrame, transition: LINK }, |u| frozen_url::navigation_expected(FROZEN_BASE, u), |_| false, |_, _| false), Verdict::Deny(_)));
    }

    /// 확대한 사이트의 복사본이 열리는 확대 단계 호스트(`tabripple://frozen-z110/`)도 동결 화면이다: 컨트롤러가 기다리는 동결 이동만 웹 페이지에서 들어오고,
    /// 되살림·빈 구간·재우지 않기는 같은 호스트의 화면이 보낸 것만 받으며(기본 호스트의 화면도 다른 화면이다), 자기 그림·자원은 불러온다.
    #[test]
    fn zoom_step_copy_hosts_follow_the_same_rules() {
        let z = frozen_url::zoom_base(FROZEN_BASE, Some(110));
        let url = frozen_url::build(&z, "0123456789abcdef0123456789abcdef", "https://bank.com/acct?x=1");
        let ask = |expected: bool, u: &str| decide(&Req { url: u, initiator: Some("https://bank.com"), kind: Kind::MainFrame, transition: LINK | CLIENT_REDIRECT }, |_| expected, |_| false, |_, _| false);
        assert_eq!(ask(true, &url), Verdict::Allow);
        assert!(matches!(ask(false, &url), Verdict::Deny(_)));
        for action in ["revive", "gap?i=0", "keep"] {
            let a = format!("{z}abc/{action}");
            assert_eq!(req(&a, Some("tabripple://frozen-z110"), Kind::MainFrame, LINK), Verdict::Allow, "{a}");
            for i in [None, Some("tabripple://frozen"), Some("tabripple://frozen-z125"), Some("https://evil.com")] {
                assert!(matches!(req(&a, i, Kind::MainFrame, LINK), Verdict::Deny(_)), "{i:?} → {a}");
            }
        }
        assert_eq!(req(&format!("{z}abc/t0"), Some("tabripple://frozen-z110"), Kind::Subresource, LINK), Verdict::Allow);
        assert!(matches!(req(&format!("{z}abc/t0"), Some("https://evil.com"), Kind::Subresource, LINK), Verdict::Deny(_)));
    }

    /// 복원이 복사본 문서 안에서 만든 기록 항목을 제 주소로 옮기는 이동: 복사본의 확대 단계 호스트가 시작해 기본 호스트의 자리표시 화면으로 간다.
    /// 컨트롤러가 적어 둔 (시작한 호스트, 주소) 짝만 한 번 들이고, 그 밖의 우리 화면끼리의 이동·프레임·하위 자원·바꾸는 주소는 그대로 막는다.
    #[test]
    fn a_registered_move_between_frozen_hosts_passes_once() {
        let id = "0123456789abcdef0123456789abcdef";
        let z = frozen_url::zoom_base(FROZEN_BASE, Some(110));
        let from = frozen_url::build_lazy_post(&z, id, "https://shop.example/pay", "결제 완료");
        let to = frozen_url::build_lazy_post(FROZEN_BASE, id, "https://shop.example/pay", "결제 완료");
        let ask = |u: &str, i: &'static str, kind: Kind, registered: bool| {
            decide(&Req { url: u, initiator: Some(i), kind, transition: LINK }, |_| false, |_| false, |_, _| registered)
        };
        assert_eq!(ask(&to, "tabripple://frozen-z110", Kind::MainFrame, true), Verdict::Allow);
        assert!(matches!(ask(&to, "tabripple://frozen-z110", Kind::MainFrame, false), Verdict::Deny(_)), "not registered");
        // 거꾸로(기본 호스트 → 확대 단계 호스트)도 적어 둔 것만
        assert_eq!(ask(&from, "tabripple://frozen", Kind::MainFrame, true), Verdict::Allow);
        assert!(matches!(ask(&from, "tabripple://frozen", Kind::MainFrame, false), Verdict::Deny(_)));
        for kind in [Kind::SubFrame, Kind::Subresource] {
            assert!(matches!(ask(&to, "tabripple://frozen-z110", kind, true), Verdict::Deny(_)), "{kind:?}");
        }
        // 동결 화면이 아닌 곳에서 시작했거나 동결 화면이 아닌 곳으로 가면 짝을 묻지도 않는다
        let asked = std::cell::Cell::new(0);
        let probe = |u: &str, i: &'static str, kind: Kind| {
            decide(&Req { url: u, initiator: Some(i), kind, transition: LINK }, |_| false, |_| false, |_, _| {
                asked.set(asked.get() + 1);
                true
            })
        };
        for (u, i) in [
            (to.as_str(), "tabripple://archive"),
            (to.as_str(), "tabripple://settings"),
            (to.as_str(), "tabripple://frozen-z111"),
            (archive_page::BASE, "tabripple://frozen-z110"),
            (SETTINGS, "tabripple://frozen-z110"),
        ] {
            assert!(matches!(probe(u, i, Kind::MainFrame), Verdict::Deny(_)), "{i} → {u}");
        }
        for i in ["https://evil.com", "null", "chrome-extension://abcdefghijklmnopabcdefghijklmnop"] {
            assert!(matches!(probe(&to, i, Kind::MainFrame), Verdict::Deny(_)), "{i} → {to}");
        }
        // 바꾸는 주소(되살림 등)는 같은 화면이 시작한 요청만
        for action in ["revive?lz=1", "gap?i=0", "keep"] {
            assert!(matches!(probe(&format!("{FROZEN_BASE}{id}/{action}"), "tabripple://frozen-z110", Kind::MainFrame), Verdict::Deny(_)), "{action}");
        }
        assert_eq!(asked.get(), 0);
        // 옮긴 항목을 새로 고치거나 뒤로·앞으로 다시 열 때: 크로미움은 처음 시작한 출처(확대 단계 호스트)를 싣고, 짝은 이미 쓰였다
        for transition in [TT_RELOAD, LINK | TT_FORWARD_BACK_FLAG] {
            let r = decide(&Req { url: &to, initiator: Some("tabripple://frozen-z110"), kind: Kind::MainFrame, transition }, |_| false, |_| false, |_, _| false);
            assert_eq!(r, Verdict::Allow, "transition {transition:#x}");
        }
        // 그래도 바꾸는 주소나 동결 화면이 아닌 곳은 여전히 막는다
        for u in [format!("{FROZEN_BASE}{id}/revive?lz=1"), archive_page::BASE.to_string(), SETTINGS.to_string()] {
            let r = decide(&Req { url: &u, initiator: Some("tabripple://frozen-z110"), kind: Kind::MainFrame, transition: TT_RELOAD }, |_| false, |_| false, |_, _| false);
            assert!(matches!(r, Verdict::Deny(_)), "{u}");
        }
    }

    /// 실제 표와 이어 본다: 컨트롤러가 적은 짝은 한 번만 통과하고, 웹 출처나 다른 호스트가 같은 주소로 먼저 와도 쓰지 못한다.
    #[test]
    fn the_real_move_registry_admits_the_registered_pair_once() {
        let id = "fedcba9876543210fedcba9876543210";
        let z = frozen_url::zoom_base(FROZEN_BASE, Some(125));
        let from = frozen_url::build_lazy_post(&z, id, "https://shop.example/guard-move", "t");
        let to = frozen_url::build_lazy_post(FROZEN_BASE, id, "https://shop.example/guard-move", "t");
        let ask = |i: &'static str| {
            decide(&Req { url: &to, initiator: Some(i), kind: Kind::MainFrame, transition: LINK | CLIENT_REDIRECT }, |_| false, |_| false, |i, u| frozen_url::admit_move(FROZEN_BASE, i, u))
        };
        assert!(matches!(ask("tabripple://frozen-z125"), Verdict::Deny(_)), "unregistered");
        assert!(frozen_url::expect_move(FROZEN_BASE, &from, &to));
        for i in ["https://evil.com", "null", "tabripple://frozen-z110", "tabripple://archive"] {
            assert!(matches!(ask(i), Verdict::Deny(_)), "{i}");
        }
        assert_eq!(ask("tabripple://frozen-z125"), Verdict::Allow);
        assert!(matches!(ask("tabripple://frozen-z125"), Verdict::Deny(_)), "consumed");
    }

    /// 앱이 `Target.createTarget`으로 여는 탭은 시작한 출처가 `"null"`로 온다. 앱이 미리 적어 둔 주소만 한 번 들이고, 적지 않은 주소는 같은 `"null"`이라도 막는다
    /// (샌드박스 iframe·`data:` 문서도 불투명 출처다).
    #[test]
    fn app_started_navigations_with_an_opaque_initiator_pass_only_when_registered() {
        let app_ask = |u: &str, i: Option<&'static str>, kind: Kind, transition: u32, registered: bool| {
            decide(&Req { url: u, initiator: i, kind, transition }, |_| false, |_| registered, |_, _| false)
        };
        let targets = [archive_page::BASE.to_string(), SETTINGS.to_string(), format!("{SETTINGS}?confirm=wipe"), frozen(), frozen_url::build_lazy(FROZEN_BASE, "0123456789abcdef0123456789abcdef", "https://a.com/", "제목")];
        for t in &targets {
            assert_eq!(app_ask(t, Some("null"), Kind::MainFrame, 0x6, true), Verdict::Allow, "{t}");
            // 적지 않았으면 같은 "null"이라도 막는다
            for transition in [LINK, TYPED, 0x6, LINK | CLIENT_REDIRECT] {
                assert!(matches!(app_ask(t, Some("null"), Kind::MainFrame, transition, false), Verdict::Deny(_)), "{t} {transition:#x}");
            }
            // 적어 뒀어도 프레임 안·하위 자원·웹 출처·다른 우리 화면이 시작한 요청은 통과시키지 않는다
            for kind in [Kind::SubFrame, Kind::Subresource] {
                assert!(matches!(app_ask(t, Some("null"), kind, 0x6, true), Verdict::Deny(_)), "{t} {kind:?}");
            }
            for w in WEB.iter().filter(|w| **w != "null") {
                assert!(matches!(app_ask(t, Some(w), Kind::MainFrame, 0x6, true), Verdict::Deny(_)), "{w} → {t}");
            }
            assert!(matches!(app_ask(t, Some("tabripple://settings"), Kind::MainFrame, 0x6, true), Verdict::Deny(_)) || origin_of(t) == "tabripple://settings");
        }
        // 바꾸는 주소는 적어 둬도 같은 화면이 시작한 요청이어야 한다
        assert!(matches!(app_ask(&format!("{SETTINGS}wipe"), Some("null"), Kind::MainFrame, 0x6, true), Verdict::Deny(_)));
        // 적어 둔 주소를 묻는 것은 "null"이 시작한 탭 이동뿐이다(그 밖에는 closure를 부르지 않는다)
        let asked = std::cell::Cell::new(0);
        for (i, kind) in [(Some("https://evil.com"), Kind::MainFrame), (Some("null"), Kind::SubFrame), (Some("null"), Kind::Subresource), (None, Kind::MainFrame)] {
            let _ = decide(&Req { url: archive_page::BASE, initiator: i, kind, transition: LINK }, |_| false, |_| { asked.set(asked.get() + 1); true }, |_, _| false);
        }
        assert_eq!(asked.get(), 0);
    }

    /// 실제 등록 표와 이어 본다: 적은 주소는 한 번만 통과하고, 적지 않은 주소와 한 번 쓴 뒤의 같은 주소는 막힌다.
    #[test]
    fn the_real_registry_admits_a_registered_url_once() {
        let url = format!("{}?q=guard-test-once", archive_page::BASE);
        let ask = |u: &str| decide(&Req { url: u, initiator: Some("null"), kind: Kind::MainFrame, transition: 0x6 }, |_| false, app_nav::admit, |_, _| false);
        assert!(matches!(ask(&url), Verdict::Deny(_)), "unregistered");
        app_nav::expect(&url);
        assert!(matches!(ask(&format!("{}?q=other", archive_page::BASE)), Verdict::Deny(_)), "another url");
        assert_eq!(ask(&url), Verdict::Allow);
        assert!(matches!(ask(&url), Verdict::Deny(_)), "consumed");
    }

    /// 웹 콘텐츠(샌드박스 iframe의 팝업·`data:` 문서)는 같은 `"null"` 출처로 적어 둔 주소에 먼저 이동해 올 수 있다. 이동 종류가 브라우저만 만드는 것이 아니면
    /// 적어 둔 주소여도 막고, 적힌 것을 쓰지도 않는다(그 뒤 앱의 진짜 이동이 통과한다).
    #[test]
    fn a_registered_url_is_not_taken_by_a_renderer_initiated_navigation() {
        const FORM_SUBMIT: u32 = 7;
        const SERVER_REDIRECT: u32 = 0x8000_0000;
        let url = format!("{}?q=guard-test-steal", archive_page::BASE);
        let ask = |transition: u32| decide(&Req { url: &url, initiator: Some("null"), kind: Kind::MainFrame, transition }, |_| false, app_nav::admit, |_, _| false);
        app_nav::expect(&url);
        // 웹이 만들 수 있는 이동 종류는 모두 막히고 등록은 그대로 남는다
        for transition in [LINK, FORM_SUBMIT, LINK | CLIENT_REDIRECT, LINK | SERVER_REDIRECT, TYPED | CLIENT_REDIRECT, 0x6 | SERVER_REDIRECT, 3, 4] {
            assert!(matches!(ask(transition), Verdict::Deny(_)), "{transition:#x}");
        }
        // 뒤로·앞으로·새로 고침은 이미 기록에 있는 항목을 여는 길(아래 `decide`의 기록 항목 규칙)이라 통과할 수 있지만, 앱이 적어 둔 등록을 쓰지는 않는다
        for transition in [TT_RELOAD, 0x6 | TT_FORWARD_BACK_FLAG, TYPED | TT_FORWARD_BACK_FLAG] {
            let probed = std::cell::Cell::new(false);
            let _ = decide(&Req { url: &url, initiator: Some("null"), kind: Kind::MainFrame, transition }, |_| false, |_| { probed.set(true); true }, |_, _| false);
            assert!(!probed.get(), "{transition:#x} asked the registry");
        }
        // 앱의 진짜 이동(CDP 탭 만들기, Page.navigate)이 그 등록을 쓰고, 한 번뿐이다
        assert_eq!(ask(0x6), Verdict::Allow);
        assert!(matches!(ask(0x6), Verdict::Deny(_)), "consumed");
        app_nav::expect(&url);
        assert_eq!(ask(TYPED), Verdict::Allow);
        assert!(matches!(ask(TYPED), Verdict::Deny(_)), "consumed");
    }

    #[test]
    fn only_browser_made_transitions_are_app_started() {
        assert!(browser_only_transition(TYPED));
        assert!(browser_only_transition(0x6));
        // 앱이 연 이동에 붙을 수 있는 다른 한정자(주소창에서·API에서)는 상관없다
        assert!(browser_only_transition(0x6 | 0x0800_0000 | 0x1000_0000 | 0x2000_0000));
        for t in [LINK, 2, 3, 4, 5, 7, TT_RELOAD, 9, 10, TT_FORWARD_BACK_FLAG, TYPED | TT_FORWARD_BACK_FLAG, 0x6 | CLIENT_REDIRECT, TYPED | 0x8000_0000] {
            assert!(!browser_only_transition(t), "{t:#x}");
        }
    }

    #[test]
    fn frames_and_redirects_into_the_scheme_are_refused_at_browse_time() {
        assert_eq!(browse(&frozen(), true, false), Verdict::Allow);
        assert!(matches!(browse(&frozen(), false, false), Verdict::Deny(_)));
        assert!(matches!(browse(archive_page::BASE, true, true), Verdict::Deny(_)));
        assert!(matches!(browse("TABRIPPLE://archive/restore?id=x", true, true), Verdict::Deny(_)));
    }
}
