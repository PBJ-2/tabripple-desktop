//! 에이전트가 무엇을 볼 수 있고 어디로 보낼 수 있는지 가르는 순수 규칙. 기본은 개인정보를 지키는 쪽이다.
//!
//! - 사용자 탭 노출(`exposable_url`): http(s)·`about:blank`만, 그리고 민감 사이트(비밀번호 관리자, 은행·결제, 계정·신원 화면)는 빼낸다.
//!   기본 목록(`BUILTIN_SENSITIVE`)에 사용자가 `agent.json`의 `sensitive_sites`로 더한다. 계정 화면을 흔히 쓰는 첫 라벨(`accounts.`, `login.` 등)도 민감으로 본다.
//! - 로그인 허용 사이트(`login_sites`): 사용자가 허용한 사이트만 작업공간과 가벼운 읽기에 사용자의 로그인 쿠키를 쓴다(`covered`·`cookie_for_grants`).
//! - 데이터 유출 억제(`needs_consent`): 로그인한 내용을 읽은 뒤에는 허용하지 않은 사이트로 데이터를 실을 수 있는 동작(주소에 데이터가 실린 이동,
//!   양식 전송, 글자 입력, 스크립트 실행)에 사용자의 확인을 받는다. 판단만 여기서 하고, 묻는 일은 `egress`가 한다.
use url::{Host, Url};

/// 비밀번호 관리자, 계정·신원 화면, 은행·결제·증권·가상 자산, 정부 신원 서비스. `호스트`는 그 호스트와 하위 도메인, `호스트/경로`는 그 경로 아래만 뜻한다.
/// 최상위 도메인 하나(`bank`)는 그 최상위 도메인 전체다.
pub const BUILTIN_SENSITIVE: &[&str] = &[
    // 비밀번호 관리자
    "1password.com", "1password.ca", "1password.eu", "bitwarden.com", "bitwarden.eu", "lastpass.com", "dashlane.com", "keepersecurity.com",
    "keepersecurity.eu", "nordpass.com", "roboform.com", "proton.me", "passwords.google.com", "passwords.google",
    // 계정·신원
    "accounts.google.com", "myaccount.google.com", "myactivity.google.com", "takeout.google.com", "appleid.apple.com", "account.apple.com",
    "idmsa.apple.com", "iforgot.apple.com", "icloud.com", "login.microsoftonline.com", "login.live.com", "account.live.com", "account.microsoft.com",
    "mysignins.microsoft.com", "login.yahoo.com", "accounts.firefox.com", "id.atlassian.com", "okta.com", "auth0.com", "onelogin.com",
    "github.com/settings", "github.com/login", "github.com/sessions", "gitlab.com/-/profile", "facebook.com/settings", "accountscenter.facebook.com",
    "accountscenter.instagram.com", "x.com/settings", "twitter.com/settings", "nid.naver.com", "accounts.kakao.com", "auth.kakao.com",
    "logins.daum.net", "member.daum.net",
    // 결제·송금·가상 자산
    "paypal.com", "venmo.com", "wise.com", "revolut.com", "stripe.com", "squareup.com", "pay.google.com", "payments.google.com", "wallet.google.com",
    "coinbase.com", "binance.com", "kraken.com", "upbit.com", "bithumb.com", "korbit.co.kr", "toss.im", "tosspayments.com", "kakaopay.com",
    "pay.naver.com",
    // 은행·카드·증권
    "kbstar.com", "kbcard.com", "shinhan.com", "shinhancard.com", "wooribank.com", "wooricard.com", "hanabank.com", "kebhana.com", "hanacard.co.kr",
    "ibk.co.kr", "nonghyup.com", "kakaobank.com", "kbanknow.com", "citibank.co.kr", "standardchartered.co.kr", "busanbank.co.kr", "dgb.co.kr",
    "epostbank.go.kr", "samsungcard.com", "hyundaicard.com", "lottecard.co.kr", "bccard.com", "chase.com", "bankofamerica.com", "wellsfargo.com",
    "citi.com", "capitalone.com", "americanexpress.com", "discover.com", "usbank.com", "schwab.com", "fidelity.com", "vanguard.com", "robinhood.com",
    "etrade.com", "hsbc.com", "barclays.co.uk", "monzo.com", "n26.com", "bank", "insurance",
    // 정부 신원·세금·건강보험
    "gov.kr", "hometax.go.kr", "nhis.or.kr", "irs.gov", "login.gov", "id.me",
];

/// 첫 라벨이 이것이면 계정·로그인·결제 화면으로 본다(`accounts.example.com`, `login.bank.test` 등).
const SENSITIVE_LABELS: &[&str] = &["accounts", "account", "login", "signin", "auth", "sso", "id", "myaccount", "passport", "nid", "secure", "banking", "onlinebanking", "ebanking", "wallet", "pay", "billing", "checkout"];

/// 호스트의 사이트(등록 가능한 도메인). 공개 접미사 목록에 없거나 IP면 호스트 그대로다.
pub fn site_of(host: &str) -> String {
    let h = host.trim_matches(|c| c == '[' || c == ']').trim_end_matches('.').to_ascii_lowercase();
    if h.parse::<std::net::IpAddr>().is_ok() {
        return h;
    }
    match psl::domain_str(&h) {
        Some(d) => d.to_string(),
        None => h,
    }
}

/// `host`가 `pattern`과 같거나 그 하위 도메인인가(점 경계). IP 주소는 같을 때만.
pub fn host_matches(host: &str, pattern: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let p = pattern.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if p.is_empty() {
        return false;
    }
    if h == p {
        return true;
    }
    h.parse::<std::net::IpAddr>().is_err() && h.len() > p.len() && h.ends_with(&p) && h.as_bytes()[h.len() - p.len() - 1] == b'.'
}

/// 사용자가 적은 사이트 항목(`https://Mail.Example.com/inbox`, `example.com`, `example.com/settings`)을 (호스트, 경로 접두사)로 정리한다.
pub(crate) fn parse_pattern(raw: &str) -> Option<(String, String)> {
    let s = raw.trim();
    let s = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let (host, path) = match s.find('/') {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    };
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    // 포트는 버린다(대괄호 안 IPv6 주소의 콜론은 남긴다)
    let host = if host.starts_with('[') { host.split_once(']').map(|(h, _)| &h[1..]).unwrap_or(host) } else { host.split(':').next().unwrap_or(host) };
    let host = host.trim().trim_start_matches("*.").trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some((host, path.trim_end_matches('/').to_string()))
}

fn path_under(path: &str, prefix: &str) -> bool {
    prefix.is_empty() || path == prefix || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

/// 주소가 민감 사이트(기본 목록 + 사용자 목록 + 첫 라벨)인가. http(s)가 아니면 판단하지 않는다(false).
pub fn is_sensitive(u: &Url, extra: &[String]) -> bool {
    let Some(host) = u.host_str() else { return false };
    let host = host.trim_matches(|c| c == '[' || c == ']');
    let path = u.path();
    let listed = BUILTIN_SENSITIVE.iter().copied().map(str::to_string).chain(extra.iter().cloned()).filter_map(|p| parse_pattern(&p)).any(|(h, pre)| host_matches(host, &h) && path_under(path, &pre));
    if listed {
        return true;
    }
    // 등록 가능한 도메인 앞에 붙은 첫 라벨만 본다(`login.example.com`은 민감, `login.com` 자체는 사이트 이름이라 보지 않는다)
    let site = site_of(host);
    host.len() > site.len() && host.split('.').next().is_some_and(|first| SENSITIVE_LABELS.contains(&first.to_ascii_lowercase().as_str()))
}

/// 사용자가 `sensitive_sites`에 직접 적은 사이트의 주소인가(기본 목록과 첫 라벨은 보지 않는다).
pub fn listed_by_user(u: &Url, extra: &[String]) -> bool {
    let Some(host) = u.host_str() else { return false };
    let host = host.trim_matches(|c| c == '[' || c == ']');
    extra.iter().filter_map(|p| parse_pattern(p)).any(|(h, pre)| host_matches(host, &h) && path_under(u.path(), &pre))
}

/// 사용자 탭의 주소를 에이전트에게 보여도 되는가. 사용자가 적은 `sensitive_sites`는 언제나 뺀다.
/// `strict`(`hide_sensitive_sites`)면 `exposable_url`처럼 기본 민감 목록·첫 라벨·브라우저 내부 화면·파일·확장 화면도 뺀다.
pub fn user_tab_url_visible(raw: &str, extra: &[String], strict: bool) -> bool {
    if strict {
        return exposable_url(raw, extra);
    }
    Url::parse(raw).map_or(true, |u| !listed_by_user(&u, extra))
}

/// 사용자의 탭을 (설정이 허용할 때) 에이전트에게 보여도 되는 주소인가: http(s)이고 민감 사이트가 아니거나, 빈 탭.
/// 브라우저 내부 화면(설정·기록·비밀번호 관리자), 파일, 확장 화면, 보관함 같은 것은 보이지 않는다.
pub fn exposable_url(raw: &str, extra: &[String]) -> bool {
    if raw == "about:blank" {
        return true;
    }
    let Ok(u) = Url::parse(raw) else { return false };
    matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| !h.is_empty()) && !is_sensitive(&u, extra)
}

/// 정리한 로그인 허용 사이트 호스트들(잘못 적은 항목은 버린다).
pub fn grant_hosts(grants: &[String]) -> Vec<String> {
    let mut out: Vec<String> = grants.iter().filter_map(|g| parse_pattern(g)).map(|(h, _)| h).collect();
    out.sort();
    out.dedup();
    out
}

/// 이 호스트가 로그인 허용 사이트(또는 그 하위 도메인)인가. 돌려주는 값은 덮는 허용 항목.
pub fn covered<'a>(host: &str, grants: &'a [String]) -> Option<&'a str> {
    grants.iter().find(|g| host_matches(host, g)).map(String::as_str)
}

/// 쿠키 도메인(`.example.com`·`mail.example.com`)이 허용 사이트 `grant`에 필요한 쿠키인가: 그 사이트로 가는 쿠키(상위 도메인 쿠키 포함)이거나 그 하위 도메인의 쿠키.
/// 허용하지 않은 형제 하위 도메인(`grant = mail.example.com`일 때 `accounts.example.com`만의 쿠키)은 들지 않는다.
/// 호스트 전용 쿠키(점으로 시작하지 않는 도메인)는 상위 도메인에 있어도 하위 도메인으로 보내지 않으므로,
/// 그 호스트가 허용 사이트와 같거나 그 하위 도메인일 때만 든다(`example.com` 호스트 전용 쿠키는 `mail.example.com`에 필요 없다).
pub fn cookie_for_grant(cookie_domain: &str, grant: &str) -> bool {
    let raw = cookie_domain.trim();
    let domain_cookie = raw.starts_with('.');
    let d = raw.trim_start_matches('.').to_ascii_lowercase();
    if d.is_empty() {
        return false;
    }
    host_matches(&d, grant) || (domain_cookie && host_matches(grant, &d))
}

/// 데이터 유출을 막을 때 구분하는 동작.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// 탭 이동(열기·이동·링크 누르기·Enter).
    Navigate,
    /// 양식 전송(제출 단추, 입력칸에서 Enter).
    Form,
    /// 페이지에 글자 입력.
    Input,
    /// 페이지에서 자바스크립트 실행(`eval`).
    Script,
    /// 가벼운 엔진으로 주소 읽기(`web_read`).
    LightRead,
}

impl Act {
    pub fn as_str(self) -> &'static str {
        match self {
            Act::Navigate => "navigate",
            Act::Form => "form",
            Act::Input => "input",
            Act::Script => "script",
            Act::LightRead => "web_read",
        }
    }
}

/// 주소 자체에 데이터가 실려 있는가(무엇 때문인지). 쿼리, 길이 24자를 넘는 조각(`#…`), 64자를 넘는 경로,
/// 사이트 이름 앞의 하위 도메인이 24자를 넘는 경우(DNS로 새는 길). 짧은 경로·하위 도메인에 실린 몇 글자는 막지 못한다(남는 위험).
pub fn payload(u: &Url) -> Option<&'static str> {
    if u.query().is_some_and(|q| !q.is_empty()) {
        return Some("the address carries a query string");
    }
    if u.fragment().is_some_and(|f| f.chars().count() > 24) {
        return Some("the address carries a long fragment");
    }
    if u.path().chars().count() > 64 {
        return Some("the address carries a long path");
    }
    if let Some(Host::Domain(h)) = u.host() {
        let site = site_of(h);
        if h.len() > site.len() + 25 {
            return Some("the address carries a long subdomain");
        }
    }
    None
}

/// 로그인한 내용을 읽은 뒤(잠금 중) 이 동작에 사용자의 확인이 필요한가. 필요하면 이유를 돌려준다.
/// 허용 사이트(와 그 하위 도메인)로 가는 동작, http(s)가 아닌 주소(빈 페이지 등), 데이터가 실리지 않은 단순 이동은 묻지 않는다.
pub fn needs_consent(act: Act, u: &Url, grants: &[String]) -> Option<&'static str> {
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let host = u.host_str()?.trim_matches(|c| c == '[' || c == ']');
    if covered(host, grants).is_some() {
        return None;
    }
    match act {
        Act::Navigate | Act::LightRead => payload(u),
        Act::Form => Some("a form would be submitted to a site that is not a login site"),
        Act::Input => Some("text would be typed into a page of a site that is not a login site"),
        Act::Script => Some("a script would run in a page of a site that is not a login site"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn built_in_sensitive_sites_are_hidden() {
        let none: Vec<String> = vec![];
        for s in [
            "https://accounts.google.com/signin", "https://appleid.apple.com/account/manage", "https://my.1password.com/vaults", "https://vault.bitwarden.com/",
            "https://www.paypal.com/myaccount", "https://obank.kbstar.com/quics", "https://github.com/settings/tokens", "https://nid.naver.com/user2/help",
            "https://www.icloud.com/mail", "https://secure.chase.com/web/auth", "https://login.example.com/", "https://accounts.example.co.kr/x",
            "https://my.credit.bank/", "https://www.hometax.go.kr/",
        ] {
            assert!(is_sensitive(&u(s), &none), "{s}");
            assert!(!exposable_url(s, &none), "{s}");
        }
        for s in ["https://example.com/", "https://github.com/rust-lang/rust", "https://news.naver.com/main", "https://login.com/", "https://notbank.com/", "https://evilaccounts.google.com.attacker.test/"] {
            assert!(!is_sensitive(&u(s), &none), "{s}");
            assert!(exposable_url(s, &none), "{s}");
        }
    }

    #[test]
    fn the_user_can_extend_the_list() {
        let extra = vec!["intranet.corp.test".to_string(), "https://mail.example.com/".to_string(), "example.org/admin".to_string()];
        assert!(is_sensitive(&u("https://hr.intranet.corp.test/pay"), &extra));
        assert!(is_sensitive(&u("https://mail.example.com/inbox"), &extra));
        assert!(is_sensitive(&u("https://example.org/admin/users"), &extra));
        assert!(!is_sensitive(&u("https://example.org/administrator"), &extra));
        assert!(!is_sensitive(&u("https://example.org/blog"), &extra));
        assert!(!is_sensitive(&u("https://www.example.com/"), &extra));
    }

    /// 기본(엄격하지 않음): 사용자가 적은 사이트만 뺀다. 엄격(`hide_sensitive_sites`)이면 기본 목록·내부 화면도 뺀다.
    #[test]
    fn user_tab_urls_are_filtered_by_the_users_list_unless_strict() {
        let extra = vec!["intranet.corp.test".to_string()];
        for s in ["https://accounts.google.com/signin", "https://www.paypal.com/myaccount", "chrome://history", "https://example.com/"] {
            assert!(user_tab_url_visible(s, &extra, false), "{s}");
        }
        assert!(!user_tab_url_visible("https://hr.intranet.corp.test/pay", &extra, false));
        for s in ["https://accounts.google.com/signin", "https://www.paypal.com/myaccount", "chrome://history", "https://hr.intranet.corp.test/pay"] {
            assert!(!user_tab_url_visible(s, &extra, true), "{s}");
        }
        assert!(user_tab_url_visible("https://example.com/", &extra, true));
    }

    #[test]
    fn only_web_pages_and_blank_tabs_can_be_exposed() {
        let none: Vec<String> = vec![];
        assert!(exposable_url("about:blank", &none));
        for s in ["chrome://settings/passwords", "chrome://password-manager/", "chrome://history", "file:///Users/me/a.pdf", "tabripple://archive/", "chrome-extension://abc/popup.html", "view-source:https://a.com", "about:version", "data:text/html,x", "not a url", ""] {
            assert!(!exposable_url(s, &none), "{s}");
        }
    }

    #[test]
    fn grants_cover_hosts_and_pick_the_cookies_they_need() {
        let g = grant_hosts(&["https://Mail.Example.com/inbox".to_string(), "notion.so".to_string(), "".to_string(), "*.wiki.test".to_string()]);
        assert_eq!(g, vec!["mail.example.com", "notion.so", "wiki.test"]);
        assert_eq!(covered("mail.example.com", &g), Some("mail.example.com"));
        assert_eq!(covered("x.notion.so", &g), Some("notion.so"));
        assert_eq!(covered("example.com", &g), None);
        assert_eq!(covered("accounts.example.com", &g), None);
        assert_eq!(covered("evilnotion.so", &g), None);
        // 쿠키: 허용 호스트로 가는 상위 도메인 쿠키와 하위 도메인 쿠키만
        assert!(cookie_for_grant(".example.com", "mail.example.com"));
        assert!(cookie_for_grant("mail.example.com", "mail.example.com"));
        assert!(cookie_for_grant("a.mail.example.com", "mail.example.com"));
        assert!(!cookie_for_grant("accounts.example.com", "mail.example.com"));
        assert!(!cookie_for_grant(".com", "notion.so") && !cookie_for_grant("", "notion.so"));
        assert!(!cookie_for_grant("evilnotion.so", "notion.so"));
        assert!(cookie_for_grant("127.0.0.1", "127.0.0.1") && !cookie_for_grant("127.0.0.2", "127.0.0.1"));
    }

    #[test]
    fn host_only_parent_cookie_is_not_for_a_narrower_grant() {
        // 호스트 전용 쿠키(점 없음)는 하위 도메인으로 보내지지 않는다: example.com 쿠키는 mail.example.com 허용에 들지 않는다
        assert!(!cookie_for_grant("example.com", "mail.example.com"));
        assert!(cookie_for_grant(".example.com", "mail.example.com"));
        // 같은 호스트나 그 하위 도메인의 호스트 전용 쿠키는 든다
        assert!(cookie_for_grant("mail.example.com", "mail.example.com"));
        assert!(cookie_for_grant("a.mail.example.com", "mail.example.com"));
        assert!(!cookie_for_grant("accounts.example.com", "mail.example.com"));
    }

    #[test]
    fn payloads_in_addresses_are_recognised() {
        assert_eq!(payload(&u("https://evil.test/")), None);
        assert_eq!(payload(&u("https://evil.test/about/team")), None);
        assert_eq!(payload(&u("https://app.test/#/inbox")), None);
        assert!(payload(&u("https://evil.test/?d=secret")).is_some());
        assert!(payload(&u(&format!("https://evil.test/x#{}", "a".repeat(30)))).is_some());
        assert!(payload(&u(&format!("https://evil.test/{}", "p".repeat(70)))).is_some());
        assert!(payload(&u(&format!("https://{}.evil.test/", "s".repeat(30)))).is_some());
        assert_eq!(payload(&u("https://www.docs.rs/")), None);
    }

    #[test]
    fn consent_is_needed_only_for_data_leaving_to_other_sites() {
        let g = grant_hosts(&["mail.example.com".to_string()]);
        // 허용 사이트로는 무엇이든 묻지 않는다
        for a in [Act::Navigate, Act::Form, Act::Input, Act::Script, Act::LightRead] {
            assert_eq!(needs_consent(a, &u("https://mail.example.com/search?q=x"), &g), None);
        }
        // 다른 사이트: 단순 이동은 묻지 않고, 데이터가 실린 이동·양식·입력·스크립트는 묻는다
        assert_eq!(needs_consent(Act::Navigate, &u("https://docs.rs/serde"), &g), None);
        assert!(needs_consent(Act::Navigate, &u("https://evil.test/c?d=1"), &g).is_some());
        assert!(needs_consent(Act::LightRead, &u("https://evil.test/c?d=1"), &g).is_some());
        assert!(needs_consent(Act::Form, &u("https://evil.test/post"), &g).is_some());
        assert!(needs_consent(Act::Input, &u("https://www.google.com/"), &g).is_some());
        assert!(needs_consent(Act::Script, &u("https://evil.test/"), &g).is_some());
        // 형제 하위 도메인은 허용 사이트가 아니다
        assert!(needs_consent(Act::Form, &u("https://accounts.example.com/"), &g).is_some());
        assert_eq!(needs_consent(Act::Navigate, &u("about:blank"), &g), None);
    }

    #[test]
    fn sites_use_the_registrable_domain() {
        assert_eq!(site_of("news.naver.com"), "naver.com");
        assert_eq!(site_of("a.b.co.kr"), "b.co.kr");
        assert_eq!(site_of("alice.github.io"), "alice.github.io");
        assert_eq!(site_of("127.0.0.1"), "127.0.0.1");
        assert_eq!(site_of("[::1]"), "::1");
        assert_eq!(site_of("localhost"), "localhost");
    }
}
