//! `tabripple://` 주소 하나에 대한 응답 내용을 만든다(CEF를 모른다).
//! 동결 화면은 코어의 `FrozenSite`, 보관함은 코어의 `archive_page`, 설정 화면은 에이전트 크레이트의 `settings_page`가 만들고,
//! 여기서는 어느 쪽인지 가르고 컨트롤러와 잇기만 한다. 동결 화면과 보관함은 GET만 쓰고, 설정 화면만 양식 전송(POST)을 받는다.

use crate::engine::{self, FROZEN_BASE};
use tabripple_agent::settings_page;
use tabripple_core::site::{PAGE_CSP, Response, security_headers};
use tabripple_core::util::{new_id, now_ms};
use tabripple_core::{Controller, archive_page, frozen_url};

pub fn respond(url: &str, method: &str, body: &[u8]) -> Response {
    respond_from(url, method, body, None)
}

/// `respond`와 같되 `tab`(요청을 보낸 탭의 대상 id, 알면)을 함께 받는다: 같은 복사본을 여러 창이 보여 줄 때 단추를 누른 탭을 가리는 데 쓴다.
pub fn respond_from(url: &str, method: &str, body: &[u8], tab: Option<&str>) -> Response {
    let Some(controller) = engine::controller() else { return not_ready(url) };
    // 기본 호스트와 확대 단계마다의 호스트(`tabripple://frozen-z110/` …) 모두 동결 화면이다
    if frozen_url::is_frozen(FROZEN_BASE, url) {
        web_safe(controller.site().respond_from(url, tab))
    } else if url.starts_with(archive_page::BASE) {
        let s = controller.settings();
        let auto_cap = s.auto_archive.then_some(s.max_tabs);
        let sync = tab.is_some_and(|id| !controller.is_private_tab(id));
        archive_page::respond_labeled(url, now_ms(), auto_cap, |query| {
            let mut entries = controller.archive_search(query);
            if sync {
                entries.extend(crate::sync_app::archive_entries(query));
                entries.sort_by_key(|e| std::cmp::Reverse(e.archived_at));
            }
            entries
        }, |id| {
            if id.starts_with("ar.") {
                if sync { crate::sync_app::archive_open(id); }
            } else { restore(controller, id); }
        }, || controller.archive_reopening() || (sync && crate::sync_app::archive_opening()),
        |id| sync.then(|| crate::sync_app::archive_label(id)).flatten())
    } else if url.starts_with(crate::sync_app::DEVICES) {
        devices(controller, url, method, tab)
    } else if url.starts_with(settings_page::BASE) {
        // 설정 화면은 에이전트가 시작된 뒤에 선다(허락 목록과 AI 설정을 함께 다루므로)
        match engine::settings_site() {
            Some(site) => site.respond(&settings_page::Request { method, url, body }),
            None => plain(503, STARTING),
        }
    } else {
        plain(404, "")
    }
}

const STARTING: &str = tabripple_agent::settings_strings::STARTING;

/// 보관 항목을 새 탭으로 연다. 목록 화면에서 감추는 일은 바로 하므로 이어지는 화면 갱신에 반영된다. 항목은 새 탭이 생긴 뒤에 지운다:
/// 탭을 열지 못하면 목록에 다시 보이고, 그 사이 앱이 끝나도 파일에 남는다.
fn restore(controller: &Controller, id: &str) {
    if let Some(entry) = controller.archive_begin_reopen(id) {
        let controller = controller.clone();
        engine::spawn(async move {
            // POST 결과였던 항목은 주소를 GET으로 열지 않고 저장한 복사본을 보여 준다
            let opened = controller.open_archived(&entry).await.is_ok();
            controller.archive_end_reopen(&entry.id, opened);
        });
    }
}

/// 컨트롤러가 아직 안 떴을 때(앱을 막 켰는데 이전에 열어 둔 동결 주소가 먼저 요청되는 경우): 동결 주소는 원래 주소로 보내
/// 탭이 빈 화면으로 남지 않게 하고, 보관함은 잠시 뒤 다시 열도록 안내한다.
fn not_ready(url: &str) -> Response {
    match frozen_url::parse(FROZEN_BASE, url).and_then(|p| p.orig) {
        Some(orig) => web_page_redirect(&orig),
        None if url.starts_with(archive_page::BASE) || url.starts_with(settings_page::BASE) => plain(503, STARTING),
        None => plain(404, ""),
    }
}

/// 크로미움은 사용자 지정 스킴 응답이 http(s) 주소로 리다이렉트하는 것을 따르지 않아 탭이 빈 화면으로 남는다(실제 앱에서 확인).
/// 복사본이 없는 동결 주소(앱을 다시 켜 복원된 탭, 닫은 탭 다시 열기)를 원래 주소로 보내려면 이동을 문서 안에서 한다.
fn web_safe(r: Response) -> Response {
    let to_web = r.headers.iter().find(|(k, v)| k.eq_ignore_ascii_case("Location") && v.starts_with("http")).map(|(_, v)| v.clone());
    match to_web {
        Some(orig) if (300..400).contains(&r.status) => web_page_redirect(&orig),
        _ => r,
    }
}

/// 원래 주소로 바로 이동하는 작은 문서(기록 항목을 교체한다). 스크립트는 응답마다 새로 만든 nonce가 붙은 이 한 줄만 돈다(CSP).
/// Referer는 보내지 않는다(이 문서의 주소에 원래 주소와 복사본 id가 실려 있다).
fn web_page_redirect(orig: &str) -> Response {
    let attr = orig.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    let js = orig.replace('\\', "\\\\").replace('"', "\\\"").replace('<', "\\u003c").replace(['\n', '\r'], "");
    let nonce = new_id();
    let html = format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><meta http-equiv=\"refresh\" content=\"0;url={attr}\">\
<script nonce=\"{nonce}\">location.replace(\"{js}\")</script>"
    );
    let csp = format!("default-src 'none'; script-src 'nonce-{nonce}'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'");
    let mut headers = vec![("Content-Type".into(), "text/html; charset=utf-8".into()), ("Cache-Control".into(), "no-store".into())];
    headers.extend(security_headers(&csp));
    Response { status: 200, headers, body: html.into_bytes() }
}

fn plain(status: u16, text: &str) -> Response {
    let mut headers = vec![("Content-Type".into(), "text/plain; charset=utf-8".into()), ("Cache-Control".into(), "no-store".into())];
    headers.extend(security_headers(PAGE_CSP));
    Response { status, headers, body: text.as_bytes().to_vec() }
}

/// "다른 기기의 탭" 화면. 기기 동기화를 뺀 빌드(공개 알파)에는 이 주소가 없다.
#[cfg(feature = "device-sync")]
fn devices(controller: &Controller, url: &str, method: &str, tab: Option<&str>) -> Response {
    if tab.is_some_and(|id| !controller.is_private_tab(id)) {
        crate::sync_app::respond(url, method)
    } else {
        not_found()
    }
}

#[cfg(not(feature = "device-sync"))]
fn devices(_controller: &Controller, _url: &str, _method: &str, _tab: Option<&str>) -> Response {
    not_found()
}

/// 빈 404(탭이 없는 요청 등).
pub fn not_found() -> Response {
    plain(404, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn before_the_controller_starts_frozen_urls_go_back_to_the_original_page() {
        let url = frozen_url::build(FROZEN_BASE, "abc", "https://a.com/x?y=1");
        let r = respond(&url, "GET", &[]);
        assert_eq!(r.status, 200);
        let html = String::from_utf8(r.body.clone()).unwrap();
        assert!(html.contains("location.replace(\"https://a.com/x?y=1\")"));
        assert!(html.contains("content=\"0;url=https://a.com/x?y=1\""));
        // 스크립트는 이 응답의 nonce로만 돈다: 다른 스크립트는 CSP가 막는다
        let csp = r.header("Content-Security-Policy").unwrap().to_string();
        let nonce = csp.split("'nonce-").nth(1).and_then(|s| s.split('\'').next()).unwrap();
        assert_eq!(nonce.len(), 32);
        assert!(html.contains(&format!("<script nonce=\"{nonce}\">")));
        assert!(csp.starts_with("default-src 'none'") && csp.contains("frame-ancestors 'none'"));
        assert_eq!(r.header("Referrer-Policy"), Some("no-referrer"));
        assert_eq!(r.header("X-Frame-Options"), Some("DENY"));
        // nonce는 응답마다 다르다
        assert_ne!(respond(&url, "GET", &[]).header("Content-Security-Policy").map(str::to_string), Some(csp));
    }

    #[test]
    fn web_redirects_become_in_page_navigation_and_other_replies_pass_through() {
        let redirect = Response { status: 302, headers: vec![("Location".into(), "https://a.com/\"x</script>".into())], body: Vec::new() };
        let html = String::from_utf8(web_safe(redirect).body).unwrap();
        assert!(!html.contains("</script>\"") && html.contains("\\u003c/script>"));
        let same_scheme = Response { status: 302, headers: vec![("Location".into(), "tabripple://archive/".into())], body: Vec::new() };
        assert_eq!(web_safe(same_scheme.clone()), same_scheme);
    }

    #[test]
    fn before_the_controller_starts_the_archive_asks_to_retry_and_unknown_urls_are_missing() {
        assert_eq!(respond("tabripple://archive/", "GET", &[]).status, 503);
        assert_eq!(respond("tabripple://settings/", "GET", &[]).status, 503);
        assert_eq!(respond("tabripple://settings/memory", "POST", b"budget=0").status, 503);
        assert_eq!(respond("tabripple://frozen/abc/t0", "GET", &[]).status, 404);
        assert_eq!(respond("tabripple://other/", "GET", &[]).status, 404);
        for u in ["tabripple://archive/", "tabripple://settings/", "tabripple://other/"] {
            assert_eq!(respond(u, "GET", &[]).header("X-Frame-Options"), Some("DENY"), "{u}");
        }
    }
}
