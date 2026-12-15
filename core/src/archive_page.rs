//! 보관함 화면(`tabripple://archive/`): 스크립트 없는 HTML. 검색은 GET 폼(`?q=`), 다시 열기는 링크(`restore?id=`)다.
use crate::archive::Entry;
use crate::frozen_page::esc;
use crate::site::{ARCHIVE_CSP, Response, resp};
use std::fmt::Write;
use url::form_urlencoded::{byte_serialize, parse};

pub const BASE: &str = "tabripple://archive/";

#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    Page { query: String },
    Restore { id: String, query: String },
    NotFound,
}

pub fn route(url: &str) -> Route {
    let Some(rest) = url.strip_prefix(BASE) else { return Route::NotFound };
    let rest = rest.split('#').next().unwrap_or("");
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let get = |key: &str| parse(query.as_bytes()).find(|(k, _)| k == key).map(|(_, v)| v.into_owned()).unwrap_or_default();
    match path {
        "" => Route::Page { query: get("q") },
        "restore" => match get("id") {
            id if id.is_empty() => Route::NotFound,
            id => Route::Restore { id, query: get("q") },
        },
        _ => Route::NotFound,
    }
}

/// 검색어를 실은 보관함 주소(검색어가 없으면 기본 주소).
pub fn page_url(query: &str) -> String {
    if query.is_empty() { BASE.to_string() } else { format!("{BASE}?q={}", enc(query)) }
}

fn enc(s: &str) -> String {
    byte_serialize(s.as_bytes()).collect()
}

/// 주소 하나에 응답한다. `search`는 검색어에 맞는 항목, `restore`는 그 항목을 목록에서 빼고 탭으로 여는 일을 맡는다.
/// `auto_cap`은 자동 보관을 켰을 때 시작하는 열린 탭 수이고, 끈 상태면 None이다.
/// `reopening`은 다시 여는 중인 항목이 있는가다: 있으면 목록 화면이 1초 뒤 스스로 다시 그린다. 그 항목은 탭이 생길 때까지 목록에서 빠져 있는데,
/// 탭을 열지 못하면 다시 보여야 한다(예전에는 이미 그린 화면에서 그 줄이 사라진 채 남았다).
pub fn respond(url: &str, now: u64, auto_cap: Option<usize>, search: impl Fn(&str) -> Vec<Entry>, restore: impl Fn(&str), reopening: impl Fn() -> bool) -> Response {
    respond_labeled(url, now, auto_cap, search, restore, reopening, |_| None)
}

pub fn respond_labeled(url: &str, now: u64, auto_cap: Option<usize>, search: impl Fn(&str) -> Vec<Entry>, restore: impl Fn(&str), reopening: impl Fn() -> bool, label: impl Fn(&str) -> Option<String>) -> Response {
    match route(url) {
        Route::Page { query } => {
            let page = render_labeled(&search(&query), &query, now, auto_cap, label);
            // (스크립트 없이 같은 주소를 다시 불러온다: 목록을 새로 그리고, 다 열었으면 더는 붙지 않는다)
            html(if reopening() { page.replacen("<head>", "<head><meta http-equiv=\"refresh\" content=\"1\">", 1) } else { page })
        }
        // 복원한 뒤 목록 화면으로 돌려보내, 방금 연 항목이 목록에서 사라진 모습을 보여 준다.
        // 서버 리다이렉트(302)를 쓰지 않는다: 앱은 `tabripple://`로 끝나는 리다이렉트를 모두 막는다(웹 주소가 리다이렉트로 이 스킴에 들어오지 못하게).
        // 대신 문서 안의 새로 고침(`meta refresh`, 0초라 기록 항목을 바꾼다)으로 같은 스킴 안에서 이동한다. 스크립트는 쓰지 않는다.
        Route::Restore { id, query } => {
            restore(&id);
            html(back_to_list(&query))
        }
        Route::NotFound => resp(404, None, "no-store", Vec::new()),
    }
}

fn html(body: String) -> Response {
    let mut r = resp(200, Some("text/html; charset=utf-8"), "no-store", body.into_bytes());
    r.set_header("Content-Security-Policy", ARCHIVE_CSP);
    r
}

/// 다시 열기 뒤 목록으로 돌아가는 작은 문서.
fn back_to_list(query: &str) -> String {
    format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\">\
<meta http-equiv=\"refresh\" content=\"0;url={}\"><title>보관함</title></head><body></body></html>",
        esc(&page_url(query))
    )
}

/// "방금 전 / N분 전 / N시간 전 / N일 전".
fn ago(now: u64, then: u64) -> String {
    let s = now.saturating_sub(then) / 1000;
    match s {
        0..60 => "방금 전".to_string(),
        60..3600 => format!("{}분 전", s / 60),
        3600..86_400 => format!("{}시간 전", s / 3600),
        _ => format!("{}일 전", s / 86_400),
    }
}

const STYLE: &str = "body{margin:0;font:15px/1.5 -apple-system,system-ui,sans-serif;background:#fff;color:#1d1d1f}\
main{max-width:720px;margin:0 auto;padding:40px 20px}h1{font-size:24px;margin:0 0 20px}\
form{display:flex;gap:8px;margin-bottom:12px}input{flex:1;font:inherit;padding:8px 12px;border:1px solid #c7c7cc;border-radius:8px;background:inherit;color:inherit}\
button{font:inherit;padding:8px 16px;border:0;border-radius:8px;background:#0a64d6;color:#fff}\
.note{color:#6e6e73;margin:0 0 16px}ul{list-style:none;margin:0;padding:0}\
a.row{display:flex;align-items:center;gap:12px;padding:10px 12px;border-radius:8px;color:inherit;text-decoration:none}\
a.row:hover{background:#f2f2f7}.ph{width:16px;height:16px;flex:none;border-radius:3px;background:#e5e5ea}\
.t{flex:1;min-width:0}.t b,.t i{display:block;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-weight:500;font-style:normal}\
.t i{color:#6e6e73;font-size:13px;font-weight:400}.when{color:#6e6e73;font-size:13px;white-space:nowrap}.go{color:#0a64d6;white-space:nowrap}\
@media(prefers-color-scheme:dark){body{background:#1c1c1e;color:#f5f5f7}input{border-color:#48484a}a.row:hover{background:#2c2c2e}.ph{background:#3a3a3c}.note,.t i,.when{color:#98989d}}";

/// 보관함 화면. `auto_cap`은 자동 보관을 켰을 때 시작하는 열린 탭 수이고, 끈 상태면 None이다.
pub fn render(entries: &[Entry], query: &str, now: u64, auto_cap: Option<usize>) -> String {
    render_labeled(entries, query, now, auto_cap, |_| None)
}

fn render_labeled(entries: &[Entry], query: &str, now: u64, auto_cap: Option<usize>, label: impl Fn(&str) -> Option<String>) -> String {
    let mut h = String::new();
    let _ = write!(
        h,
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>보관함</title><style>{STYLE}</style></head><body><main><h1>보관함</h1>\
<form action=\"{BASE}\" method=\"get\"><input type=\"search\" name=\"q\" value=\"{}\" placeholder=\"제목이나 주소로 검색\" autofocus><button type=\"submit\">검색</button></form>",
        esc(query)
    );
    if entries.is_empty() {
        let msg = if query.is_empty() { "보관된 탭이 없어요." } else { "검색 결과가 없어요." };
        let _ = write!(h, "<p class=\"note\">{msg}</p>");
    } else {
        let label = if query.is_empty() { "보관된 탭" } else { "검색 결과" };
        let _ = write!(h, "<p class=\"note\">{label} {}개</p>", entries.len());
    }
    if query.is_empty() {
        match auto_cap {
            Some(max_tabs) => {
                let _ = write!(h, "<p class=\"note\">열린 탭이 {max_tabs}개를 넘으면 오랫동안 사용하지 않은 탭이 이곳에 자동으로 보관돼요.</p>");
            }
            None => h.push_str("<p class=\"note\">자동 보관이 꺼져 있어요. 탭리플 설정에서 켤 수 있어요.</p>"),
        }
    }
    h.push_str("<ul>");
    for e in entries {
        let title = if e.title.trim().is_empty() { &e.url } else { &e.title };
        // 원래 사이트의 아이콘은 불러오지 않는다: 보관함을 열 때마다 보관한 사이트들에 요청이 가고(보관 목록이 드러난다), 검색 결과마다 다른 요청이 생긴다
        let icon = "<span class=\"ph\"></span>";
        let device = label(&e.id).map_or_else(String::new, |name| format!("<i>{}</i>", esc(&name)));
        let _ = write!(
            h,
            "<li><a class=\"row\" href=\"{BASE}restore?id={}&amp;q={}\">{icon}<span class=\"t\"><b>{}</b><i>{}</i>{device}</span><span class=\"when\">{} 보관됨</span><span class=\"go\">다시 열기</span></a></li>",
            enc(&e.id),
            enc(query),
            esc(title),
            esc(&e.url),
            ago(now, e.archived_at)
        );
    }
    h.push_str("</ul></main></body></html>");
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn entry(id: &str, url: &str, title: &str, at: u64) -> Entry {
        Entry { id: id.into(), url: url.into(), title: title.into(), favicon: String::new(), archived_at: at, post: false, copy: None, history: Vec::new(), index: 0 }
    }

    #[test]
    fn routes_pages_and_restores() {
        assert_eq!(route("tabripple://archive/"), Route::Page { query: String::new() });
        assert_eq!(route("tabripple://archive/?q=%EB%82%98%EB%AC%B4+wiki"), Route::Page { query: "나무 wiki".into() });
        assert_eq!(route("tabripple://archive/restore?id=a1&q=x"), Route::Restore { id: "a1".into(), query: "x".into() });
        assert_eq!(route("tabripple://archive/restore"), Route::NotFound);
        assert_eq!(route("tabripple://archive/other"), Route::NotFound);
        assert_eq!(route("tabripple://frozen/abc"), Route::NotFound);
    }

    #[test]
    fn page_url_round_trips_the_query() {
        assert_eq!(page_url(""), BASE);
        assert_eq!(route(&page_url("한글 & a=b")), Route::Page { query: "한글 & a=b".into() });
    }

    #[test]
    fn renders_entries_with_escaping_and_no_script() {
        let list = vec![entry("1", "https://a.com/?x=1&y=2", "<b>제목</b>", 1_000), entry("2", "https://b.com/", "  ", 0)];
        let html = render(&list, "\"q\"", 120_000, Some(30));
        assert!(!html.contains("<script"));
        assert!(html.contains("&lt;b&gt;제목&lt;/b&gt;"));
        assert!(html.contains("value=\"&quot;q&quot;\""));
        assert!(html.contains("href=\"tabripple://archive/restore?id=1&amp;q=%22q%22\""));
        assert!(html.contains("2분 전 보관됨"));
        // 제목이 비면 주소를 제목 자리에 쓴다
        assert!(html.contains("<b>https://b.com/</b>"));
        assert!(html.contains("검색 결과 2개"));
    }

    #[test]
    fn empty_states_differ_by_query() {
        assert!(render(&[], "", 0, Some(30)).contains("보관된 탭이 없어요."));
        assert!(render(&[], "", 0, Some(30)).contains("30개를 넘으면"));
        let found = render(&[], "없는말", 0, Some(30));
        assert!(found.contains("검색 결과가 없어요."));
        assert!(!found.contains("30개를 넘으면"));
        // 자동 보관이 꺼져 있으면 개수 안내 대신 꺼져 있다고 알리고, 보관된 탭 목록은 그대로 보인다
        let off = render(&[], "", 0, None);
        assert!(off.contains("자동 보관이 꺼져 있어요.") && !off.contains("개를 넘으면") && off.contains("보관된 탭이 없어요."));
        let kept = render(&[entry("1", "https://a.com/", "A", 0)], "", 0, None);
        assert!(kept.contains("자동 보관이 꺼져 있어요.") && kept.contains("보관된 탭 1개") && kept.contains("다시 열기"));
    }

    #[test]
    fn ago_buckets() {
        assert_eq!(ago(10_000, 9_000), "방금 전");
        assert_eq!(ago(3_600_000, 0), "1시간 전");
        assert_eq!(ago(3 * 86_400_000, 0), "3일 전");
        assert_eq!(ago(0, 5), "방금 전");
    }

    #[test]
    fn respond_serves_searches_and_restores_without_a_server_redirect() {
        let all = vec![entry("1", "https://a.com/", "A", 0)];
        let asked = RefCell::new(Vec::new());
        let taken = RefCell::new(Vec::new());
        let search = |q: &str| {
            asked.borrow_mut().push(q.to_string());
            all.clone()
        };
        let restore = |id: &str| taken.borrow_mut().push(id.to_string());
        let page = respond("tabripple://archive/?q=a", 0, Some(30), &search, &restore, || false);
        assert_eq!(page.status, 200);
        assert_eq!(*asked.borrow(), vec!["a"]);
        let r = respond("tabripple://archive/restore?id=1&q=a", 0, Some(30), &search, &restore, || false);
        assert_eq!(r.status, 200);
        assert_eq!(r.header("Location"), None);
        let body = String::from_utf8(r.body.clone()).unwrap();
        assert!(body.contains("<meta http-equiv=\"refresh\" content=\"0;url=tabripple://archive/?q=a\">"), "{body}");
        assert!(!body.contains("<script"));
        assert_eq!(*taken.borrow(), vec!["1"]);
        // 검색어에 따옴표·꺾쇠가 있어도 속성을 깨지 못한다
        let r = respond("tabripple://archive/restore?id=1&q=%22%3E%3Cx", 0, Some(30), &search, &restore, || false);
        let body = String::from_utf8(r.body).unwrap();
        assert!(body.contains("url=tabripple://archive/?q=%22%3E%3Cx\"") && !body.contains("\"><x"), "{body}");
        assert_eq!(respond("tabripple://archive/nope", 0, Some(30), &search, &restore, || false).status, 404);
        assert_eq!(*taken.borrow(), vec!["1", "1"]);
    }

    /// 다시 여는 중인 항목이 있으면 목록 화면이 1초 뒤 스스로 다시 그린다(탭을 열지 못하면 그 줄이 다시 보인다). 없으면 다시 그리지 않는다.
    #[test]
    fn the_list_redraws_itself_while_an_entry_is_being_reopened() {
        let all = vec![entry("1", "https://a.com/", "A", 0)];
        let body = |busy: bool| String::from_utf8(respond("tabripple://archive/", 0, Some(30), |_: &str| all.clone(), |_| {}, || busy).body).unwrap();
        assert!(body(true).contains("<head><meta http-equiv=\"refresh\" content=\"1\">"));
        assert!(!body(false).contains("http-equiv=\"refresh\""));
        assert!(!body(true).contains("<script"));
    }

    /// 보관함 화면: 스크립트 없음, 프레임 금지, 양식은 같은 스킴으로만, 원래 사이트 아이콘을 불러오지 않는다.
    #[test]
    fn archive_pages_are_framing_proof_and_load_nothing_from_the_web() {
        let mut e = entry("1", "https://a.com/", "A", 0);
        e.favicon = "https://a.com/favicon.ico".into();
        let all = vec![e];
        let search = |_: &str| all.clone();
        for url in ["tabripple://archive/", "tabripple://archive/?q=a", "tabripple://archive/restore?id=1"] {
            let r = respond(url, 0, Some(30), search, |_| {}, || false);
            assert_eq!(r.header("Content-Security-Policy"), Some(ARCHIVE_CSP), "{url}");
            assert_eq!(r.header("X-Frame-Options"), Some("DENY"), "{url}");
            assert_eq!(r.header("Referrer-Policy"), Some("no-referrer"), "{url}");
            let body = String::from_utf8(r.body).unwrap();
            assert!(!body.contains("<img") && !body.contains("https://a.com/favicon.ico") && !body.contains("<script"), "{url}");
        }
        assert!(ARCHIVE_CSP.contains("frame-ancestors 'none'") && ARCHIVE_CSP.contains("form-action tabripple:") && !ARCHIVE_CSP.contains("img-src"));
        // 검색 양식은 GET으로 같은 스킴에 보낸다(양식 대상이 CSP form-action에 맞는다)
        assert!(render(&[], "", 0, Some(30)).contains(&format!("<form action=\"{BASE}\" method=\"get\">")));
    }
}
