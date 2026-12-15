//! Approved copy and presentation for the Chrome settings card and the devices page.
#[cfg(test)]
use super::Domain;
use super::{Command, Phase, RemoteOpen, State, SYNC};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::fmt::Write as _;
use tabripple_core::{session::{SavedGroup, SavedTab, SavedWindow}, site::{PAGE_CSP, Response, security_headers}};
use tabripple_sync::session::{Session, Window};
use url::Url;

pub const DEVICES: &str = "tabripple://devices/";
pub const DEVICES_TITLE: &str = "다른 기기의 탭";
pub const LOGIN_TAB: &str = "새 탭에서 로그인을 완료해 주세요.";
pub const LOGIN_FAILED: &str = "로그인에 실패했어요. 다시 시도해 주세요.";
pub const REAUTH_ACCOUNT: &str = "처음 로그인할 때 사용한 계정으로 다시 로그인해 주세요.";
pub const ACTIVATED: &str = "동기화를 시작했어요. 다른 기기의 자료를 가져오는 중이에요.";
pub const QR_EXPIRED: &str = "QR 코드가 만료되었어요. 새 QR 코드를 만들어 주세요.";
pub const KEY_MISMATCH: &str = "입력한 값이 복구 키와 다릅니다. 저장한 복구 키를 다시 확인해 주세요.";
pub const KEY_BAD: &str = "복구 키 형식이 올바르지 않습니다. 오타가 없는지 확인해 주세요.";
pub const EXPIRED: &str = "로그인이 만료되었습니다. 동기화를 계속하려면 다시 로그인해 주세요.";
pub const REMOVED: &str = "이 기기가 동기화에서 제거되었습니다";
const OFF_CONFIRM: &str = "이 기기에서 동기화를 끌까요? 이 기기의 동기화용 키가 삭제되므로 다시 켜려면 기기를 다시 추가해야 합니다. 이 기기의 탭과 북마크는 그대로 남습니다.";
pub const RESET_CANCELLED: &str = "초기화를 취소했습니다.";
pub const RESET_DONE: &str = "동기화가 초기화되었습니다. 동기화를 계속하려면 이 기기를 다시 추가해 주세요.";
pub const DELETED: &str = "계정이 삭제되었습니다.";
const RESET_CONFIRM: &str = "서버에 저장된 동기화 자료를 모두 삭제하고 새로 시작합니다. 각 기기에 있는 자료는 그대로 남지만, 모든 기기를 다시 추가해야 합니다. 이 작업은 되돌릴 수 없습니다.";
const KEY_TITLE: &str = "복구 키를 안전한 곳에 보관해 주세요";
const KEY_DESCR: &str = "모든 기기를 분실했을 때 이 복구 키가 있어야 동기화 자료를 복구할 수 있어요. 탭리플은 복구 키를 보관하지 않으며, 이 화면을 닫으면 다시 보여 드릴 수 없어요.";
const KEY_CONFIRM: &str = "복구 키의 마지막 4자를 입력해 주세요";
const RECOVER_DESCR: &str = "동기화를 처음 설정할 때 저장한 29자 복구 키를 입력해 주세요. 대소문자는 구분하지 않아요.";
const REPLACE_KEY: &str = "새 복구 키를 만들면 이전 복구 키는 더 이상 사용할 수 없습니다. 계속할까요?";
const PAIR_DESCR: &str = "새 기기의 탭리플에서 \"QR 코드 스캔\"을 누른 뒤 이 코드를 스캔해 주세요. 코드는 10분 동안 유효해요.";
const DELETE_CONFIRM: &str = "계정과 서버에 저장된 동기화 자료가 영구 삭제됩니다. 암호화된 백업에는 최대 30일 동안 보관될 수 있습니다. 계속하려면 다시 로그인해 주세요.";
pub const SYNC_FAILED: &str = "요청을 처리하지 못했어요. 인터넷 연결을 확인한 뒤 다시 시도해 주세요.";
pub const SCAN_FAILED: &str = "QR 코드를 읽지 못했어요. 다시 스캔해 주세요.";
const OPEN_FAILED: &str = "다른 기기의 탭을 열지 못했어요. 다시 시도해 주세요.";
const TYPE_DISABLED: &str = "이 기기에서는 아직 이 항목을 동기화할 수 없어요.";

pub fn card(state: &State) -> Value {
    let mut rows = Vec::new();
    if state.notice == SYNC_FAILED {
        rows.push(json!({"kind":"warn","text":SYNC_FAILED,"button":{"label":"다시 시도","action":"sync:retry","fields":{}}}));
    } else if !state.notice.is_empty() { rows.push(note(state.notice)); }
    match state.phase {
        Phase::SignedOut | Phase::Expired | Phase::Removed | Phase::Login => {
            if state.phase == Phase::Removed {
                rows.push(note(REMOVED));
                if let Some(at) = state.keys_expire_at {
                    rows.push(json!({"kind":"sync-time","format":"이 기기에 저장된 자료는 그대로 남아 있어요. 동기화용 키는 {time}까지 보관된 뒤 자동으로 삭제됩니다. 다시 동기화하려면 이 기기를 다시 추가해 주세요.","at":at,"date":true}));
                }
            } else {
                rows.push(note("열린 탭, 북마크, 방문 기록, 비밀번호를 여러 기기 간에 동기화해요. 모든 자료는 기기에서 암호화된 뒤 전송되므로 탭리플도 내용을 볼 수 없어요."));
            }
            rows.extend([button("Apple로 로그인", "apple", "", None), button("Google로 로그인", "google", "", None)]);
        }
        Phase::Bootstrap => {}
        Phase::Pending => {
            rows.push(note("동기화 중인 기기에서 이 기기를 추가해 주세요"));
            rows.push(note("동기화 중인 기기에서 설정의 \"기기 추가\"를 누른 뒤 이 QR 코드를 스캔해 주세요."));
            if let Some(qr) = &state.qr { rows.push(json!({"kind":"sync-qr","path":qr})); }
            rows.push(pair_button(state));
            rows.push(scan());
            rows.push(input(RECOVER_DESCR, "복구 키로 추가하기", "recover"));
            rows.push(json!({"kind":"sync-disabled","label":"동기화 중인 기기와 복구 키를 모두 분실했어요"}));
        }
        Phase::Active => active(state, &mut rows),
    }
    if !matches!(state.phase, Phase::SignedOut | Phase::Login) {
        rows.push(button("이 기기에서 동기화 끄기", "off", "", Some(OFF_CONFIRM)));
    }
    if let Some(code) = &state.recovery {
        rows.extend([note(KEY_TITLE), note(KEY_DESCR), json!({"kind":"sync-key","value":code,"labels":["복사","파일로 저장","인쇄"]})]);
        if state.confirm_recovery {
            rows.push(input(KEY_CONFIRM, "저장했어요", "confirm-key"));
        } else {
            rows.push(button("저장했어요", "saved-key", "", None));
        }
    }
    json!({"id":"sync", "title":"기기 간 동기화", "rows":rows})
}

fn active(state: &State, rows: &mut Vec<Value>) {
    rows.push(json!({"kind":"sync-link","label":DEVICES_TITLE,"url":DEVICES}));
    if let Some(at) = state.last_sync { rows.push(time("{time} 동기화됨", at)); }
    for (device, name) in &state.devices {
        let mut lines = Vec::new();
        if device.current { lines.push(json!("이 기기")); }
        if let Some(at) = device.last_seen { lines.push(time("마지막 접속 {time}", at)); }
        if let Some(at) = device.replaced_at { lines.push(time("새 기기로 교체됨 · {time}", at)); }
        let revoke = (!device.current && device.status == "active").then(|| {
            let particle = if has_batchim(name) { "을" } else { "를" };
            button("제거", "revoke", &device.id, Some(&format!("{name}{particle} 동기화에서 제거할까요? 제거한 기기에서는 더 이상 동기화할 수 없습니다.")))
        });
        rows.push(json!({"kind":"sync-device","title":name,"lines":lines,"revoke":revoke}));
    }
    // The password and search engine types need the patched browser bridge (the revision that has them): without it the toggle is off and
    // disabled like the types not built yet.
    let passwords = state.bridge.has(tabripple_core::sync_cdp::REVISION);
    let search = state.bridge.has(tabripple_core::sync_cdp::REVISION_SEARCH);
    let addresses = state.bridge.has(tabripple_core::sync_cdp::REVISION_ADDRESS);
    let history = state.bridge.has(tabripple_core::sync_cdp::REVISION_HISTORY);
    // Bookmarks go through the bundled extension and not the bridge: off and disabled the same way until the extension answers.
    let bookmarks = state.bookmarks == super::Ext::Ready;
    for (label, name, on, disabled) in [
        ("열린 탭", "tabs", state.options.tabs, false), ("북마크", "bookmark", state.options.bookmarks && bookmarks, !bookmarks),
        ("방문 기록", "history", state.options.history && history, !history), ("비밀번호", "password", state.options.passwords && passwords, !passwords),
        ("자동 완성 정보", "address", state.options.addresses && addresses, !addresses), ("설정", "settings", state.options.settings, false),
        ("검색 엔진", "search", state.options.search && search, !search), ("보관함", "archive", state.options.archive, false),
    ] {
        let desc = if disabled { Some(TYPE_DISABLED) } else { state.failed_types.contains(&name).then_some(SYNC_FAILED) };
        rows.push(json!({"kind":"toggle","label":label,"name":name,"form":"sync:toggle","on":on,"disabled":disabled,"desc":desc}));
    }
    rows.push(note("방문 기록은 최근 90일 동안의 기록만 동기화돼요. 보관함은 기기마다 최근 2,000개까지 동기화돼요."));
    if let Some(qr) = &state.qr { rows.extend([note(PAIR_DESCR), json!({"kind":"sync-qr","path":qr})]); }
    rows.push(pair_button(state));
    rows.push(scan());
    if let Some(platform) = state.scanned {
        let text = if platform.is_empty() { "새 기기를 동기화에 추가할까요?".to_owned() }
            else { format!("{platform} · 새 기기를 동기화에 추가할까요?") };
        rows.extend([note(&text), button("추가", "approve-pair", "", None), button("취소", "cancel-pair", "", None)]);
    }
    rows.push(button("복구 키 새로 만들기", "new-key", "", Some(REPLACE_KEY)));
    if state.reauth_committed {
        let label = match state.reauth {
            Some(super::Reauth::Delete) => "계정 삭제",
            _ => "동기화 데이터 초기화",
        };
        rows.push(json!({"kind":"sync-disabled","label":label}));
    } else if state.reauth.is_some() {
        rows.extend([button("Apple로 로그인", "apple", "", None), button("Google로 로그인", "google", "", None), button("취소", "cancel-reauth", "", None)]);
    } else {
        rows.push(button("동기화 데이터 초기화", "reset", "", Some(RESET_CONFIRM)));
        rows.push(button("계정 삭제", "delete", "", Some(DELETE_CONFIRM)));
    }
    if let Some(at) = state.reset_at {
        rows.push(note("동기화 데이터 초기화가 예약되었습니다"));
        rows.push(time("{time}에 서버의 동기화 자료가 모두 삭제됩니다. 직접 요청하지 않았다면 지금 취소해 주세요. 이 기기에 있는 자료는 삭제되지 않습니다.", at));
        rows.push(button("초기화 취소", "cancel-reset", "", None));
    }
}

fn pair_button(state: &State) -> Value {
    let label = if state.qr.is_some() || state.notice == QR_EXPIRED { "QR 코드 새로 만들기" } else { "기기 추가" };
    button(label, "pair", "", None)
}

fn scan() -> Value { json!({"kind":"sync-scan","label":"QR 코드 스캔","failure":SCAN_FAILED}) }
fn note(text: &str) -> Value { json!({"kind":"note","text":text}) }
fn time(format: &str, at: i64) -> Value { json!({"kind":"sync-time","format":format,"at":at}) }
fn button(label: &str, action: &str, value: &str, confirm: Option<&str>) -> Value {
    json!({"kind":"sync-button","label":label,"action":format!("sync:{action}"),"value":value,"confirm":confirm})
}
fn input(prompt: &str, label: &str, action: &str) -> Value {
    json!({"kind":"add","placeholder":prompt,"button":label,"action":format!("sync:{action}"),"name":"value"})
}

fn has_batchim(name: &str) -> bool {
    let mut ending = name.chars().rev();
    match ending.next().map(|c| c.to_ascii_lowercase()) {
        Some(c @ '가'..='힣') => (c as u32 - '가' as u32) % 28 != 0,
        Some('0' | '1' | '3' | '6' | '7' | '8' | 'b' | 'c' | 'k' | 'l' | 'm' | 'n' | 'p') => true,
        Some('g') => ending.next().is_some_and(|c| c.eq_ignore_ascii_case(&'n')),
        Some('e') => matches!(ending.next().map(|c| c.to_ascii_lowercase()), Some('l' | 'm' | 'n')),
        _ => false,
    }
}

pub fn qr(payload: &str) -> Result<String> {
    let code = qrcode::QrCode::new(payload)?;
    let mut path = String::new();
    for y in 0..code.width() {
        for x in 0..code.width() {
            if code[(x, y)] == qrcode::Color::Dark { write!(path, "M{} {}h1v1h-1z", x + 4, y + 4)?; }
        }
    }
    Ok(format!("{}|{path}", code.width() + 8))
}

pub fn decode_qr(input: &str) -> Result<super::PairCode> {
    let (width, rest) = input.split_once(':').context("missing QR dimensions")?;
    let (height, data) = rest.split_once(':').context("missing QR image")?;
    let (width, height): (usize, usize) = (width.parse()?, height.parse()?);
    ensure!((1..=256).contains(&width) && (1..=256).contains(&height), "invalid QR dimensions");
    let data = STANDARD.decode(data)?;
    ensure!(data.len() == width * height, "invalid QR pixel count");
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| data[y * width + x]);
    image.detect_grids().into_iter().filter_map(|grid| grid.decode().ok())
        .find_map(|(_, payload)| super::PairCode::parse(&payload).ok()).context("image has no pairing QR code")
}

pub fn saved_window(window: &Window, tab: Option<usize>) -> Option<SavedWindow> {
    let convert = |(i, t): (usize, &tabripple_sync::session::Tab)| SavedTab {
        url: t.url.clone(), title: t.title.clone(), active: tab.is_some() || i == window.active,
        pinned: t.pinned, group: t.group.as_ref().and_then(|id| window.groups.iter().position(|g| &g.id == id)),
        ..SavedTab::default()
    };
    let tabs = match tab {
        Some(i) => vec![convert((i, window.tabs.get(i)?))],
        None => window.tabs.iter().enumerate().map(convert).collect(),
    };
    let groups = window.groups.iter().map(|g| SavedGroup { title: g.title.clone(), color: g.color.clone(), collapsed: g.collapsed }).collect();
    Some(SavedWindow { tabs, groups, ..SavedWindow::default() })
}

/// A tab as the devices page showed it, to find it again in a newer session version.
#[derive(Debug, Clone, PartialEq)]
pub struct ShownTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub group: Option<String>,
}

impl ShownTab {
    fn of(t: &tabripple_sync::session::Tab) -> Self {
        Self { url: t.url.clone(), title: t.title.clone(), pinned: t.pinned, group: t.group.clone() }
    }
}

/// What to open for a click on the devices page. The page names a window and tab by position in the session version it showed (`version`).
/// If that device has synced a newer version since, positions may point elsewhere: a tab whose address is the only one of its kind is opened
/// (pin or group may have changed since). When several tabs share the address, the one with the same pin, group and title is opened: group
/// names are renumbered between versions, so a same-address tab must not be taken on pin and group alone. If it is still not exactly one tab,
/// nothing is opened. A whole window, which has no identity across versions, is not opened.
pub fn remote_window(session: &Session, version: &str, window: usize, tab: Option<usize>, shown: Option<&ShownTab>) -> Option<SavedWindow> {
    if session.t == version {
        return saved_window(session.windows.get(window)?, tab);
    }
    let (shown, _) = shown.zip(tab)?;
    let mut found: Vec<(&Window, usize, &tabripple_sync::session::Tab)> = session
        .windows
        .iter()
        .flat_map(|w| w.tabs.iter().enumerate().filter(|(_, t)| t.url == shown.url).map(move |(i, t)| (w, i, t)))
        .collect();
    if found.len() > 1 {
        found.retain(|(_, _, t)| t.pinned == shown.pinned && t.group == shown.group && t.title == shown.title);
    }
    match found.as_slice() {
        [(w, i, _)] => saved_window(w, Some(*i)),
        _ => None,
    }
}

pub fn respond(url: &str, method: &str) -> Response {
    let Some(app) = SYNC.get() else { return page(503, String::new()) };
    match (method, url.split('?').next()) {
        ("GET", Some(DEVICES)) => {
            let mut state = app.state.lock().unwrap();
            let html = list(&state);
            // The failure notice is shown once; the next load starts clean.
            if state.remote_open == RemoteOpen::Failed {
                state.remote_open = RemoteOpen::Idle;
            }
            page(200, html)
        }
        ("POST", Some("tabripple://devices/open")) => {
            let Ok(url) = Url::parse(url) else { return page(404, String::new()) };
            let args: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
            let command = (|| Some(Command::Open {
                device: args.get("device")?.to_string(), version: args.get("version")?.to_string(),
                window: args.get("window")?.parse().ok()?, tab: args.get("tab").map(|n| n.parse()).transpose().ok()?,
                shown: args.get("url").map(|u| ShownTab {
                    url: u.to_string(),
                    title: args.get("title").map(|t| t.to_string()).unwrap_or_default(),
                    pinned: args.get("pinned").is_some_and(|p| p == "1"),
                    group: args.get("group").map(|g| g.to_string()),
                }),
            }))();
            let mut state = app.state.lock().unwrap();
            if state.remote_open != RemoteOpen::Working {
                state.remote_open = if command.is_some_and(|c| app.tx.try_send(c).is_ok()) { RemoteOpen::Working } else { RemoteOpen::Failed };
            }
            page(200, format!("<meta http-equiv=refresh content=\"0;url={DEVICES}\">"))
        }
        _ => page(404, String::new()),
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn list(state: &State) -> String {
    let mut out = String::new();
    for session in state.sessions.iter().filter(|s| !s.windows.is_empty()) {
        let name = if session.name.is_empty() { &session.platform } else { &session.name };
        let _ = write!(out, "<section><h2>{}</h2>", escape(name));
        let mut windows: Vec<_> = session.windows.iter().enumerate().collect();
        windows.sort_by_key(|(_, w)| std::cmp::Reverse(w.focused_at));
        for (number, (index, window)) in windows.into_iter().enumerate() {
            let _ = write!(out, "<article><h3>창 {} · 탭 {}</h3>", number + 1, window.tabs.len());
            let action = |tab: Option<usize>, label: &str| {
                let mut url = Url::parse("tabripple://devices/open").expect("internal URL");
                url.query_pairs_mut().append_pair("device", &session.device).append_pair("version", &session.t).append_pair("window", &index.to_string());
                if let Some(i) = tab {
                    let shown = ShownTab::of(&window.tabs[i]);
                    let mut q = url.query_pairs_mut();
                    q.append_pair("tab", &i.to_string()).append_pair("url", &shown.url).append_pair("title", &shown.title);
                    if shown.pinned { q.append_pair("pinned", "1"); }
                    if let Some(g) = &shown.group { q.append_pair("group", g); }
                }
                format!("<form method=post action=\"{}\"><button>{label}</button></form>", escape(url.as_str()))
            };
            out.push_str(&action(None, "창 전체 열기"));
            let tab = |out: &mut String, i: usize, t: &tabripple_sync::session::Tab| {
                let title = if t.title.is_empty() { &t.url } else { &t.title };
                let _ = write!(out, "<li><span title=\"{}\">{}</span>{}</li>", escape(&t.url), escape(title), action(Some(i), "이 기기에서 열기"));
            };
            out.push_str("<ul>");
            for pinned in [true, false] {
                for (i, t) in window.tabs.iter().enumerate().filter(|(_, t)| t.pinned == pinned && (t.pinned || t.group.is_none())) { tab(&mut out, i, t); }
            }
            out.push_str("</ul>");
            for group in &window.groups {
                let _ = write!(out, "<h4 class=\"{}\">{}</h4><ul>", escape(&group.color), escape(&group.title));
                for (i, t) in window.tabs.iter().enumerate().filter(|(_, t)| !t.pinned && t.group.as_deref() == Some(&group.id)) { tab(&mut out, i, t); }
                out.push_str("</ul>");
            }
            out.push_str("</article>");
        }
        out.push_str("</section>");
    }
    if out.is_empty() { out.push_str("<p>다른 기기에 열린 탭이 없어요.</p>"); }
    match state.remote_open {
        RemoteOpen::Working => out.insert_str(0, "<meta http-equiv=refresh content=\"1\"><progress></progress>"),
        RemoteOpen::Failed => out.insert_str(0, &format!("<p role=alert>{OPEN_FAILED}</p>")),
        RemoteOpen::Idle => {}
    }
    out
}

fn page(status: u16, content: String) -> Response {
    let mut headers = vec![("Content-Type".into(), "text/html; charset=utf-8".into()), ("Cache-Control".into(), "no-store".into())];
    headers.extend(security_headers(&PAGE_CSP.replace("form-action 'none'", "form-action tabripple://devices")));
    let body = format!("<!doctype html><html lang=ko><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>{DEVICES_TITLE}</title><style>html{{color-scheme:light dark;font:15px system-ui}}body{{max-width:56rem;margin:2rem auto;padding:0 1rem}}article{{border:1px solid GrayText;border-radius:.75rem;padding:.75rem 1rem;margin-bottom:1rem}}li{{display:flex;justify-content:space-between;align-items:center;gap:.75rem;padding:.35rem 0}}span{{overflow-wrap:anywhere}}button{{white-space:nowrap;cursor:pointer}}h4:before{{content:'●';margin-right:.5rem}}.blue:before{{color:#4285f4}}.red:before{{color:#ea4335}}.yellow:before{{color:#fbbc04}}.green:before{{color:#34a853}}.pink:before{{color:#ff63a8}}.purple:before{{color:#a142f4}}.cyan:before{{color:#24c1e0}}.orange:before{{color:#fa903e}}</style><h1>{DEVICES_TITLE}</h1>{content}</html>").into_bytes();
    Response { status, headers, body }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabripple_sync::session::{Group, Tab};

    #[test]
    fn the_password_toggle_starts_off_works_and_follows_the_option() {
        fn toggle(v: &Value) -> Option<Value> {
            match v {
                Value::Object(o) if o.get("kind") == Some(&json!("toggle")) && o.get("name") == Some(&json!("password")) => Some(v.clone()),
                Value::Object(o) => o.values().find_map(toggle),
                Value::Array(a) => a.iter().find_map(toggle),
                _ => None,
            }
        }
        let mut state = State { phase: Phase::Active, bridge: Domain::Ready(tabripple_core::sync_cdp::REVISION), ..Default::default() };
        let off = toggle(&card(&state)).expect("the password toggle is listed");
        assert_eq!((off["on"].as_bool(), off["disabled"].as_bool()), (Some(false), Some(false)));
        state.options.passwords = true;
        assert_eq!(toggle(&card(&state)).unwrap()["on"].as_bool(), Some(true));
    }

    #[test]
    fn the_password_toggle_is_off_and_disabled_without_the_browser_bridge() {
        fn toggle(v: &Value) -> Option<Value> {
            match v {
                Value::Object(o) if o.get("kind") == Some(&json!("toggle")) && o.get("name") == Some(&json!("password")) => Some(v.clone()),
                Value::Object(o) => o.values().find_map(toggle),
                Value::Array(a) => a.iter().find_map(toggle),
                _ => None,
            }
        }
        // Stock CEF, an old dist, or a bridge not asked yet: the saved "on" is not shown and the toggle cannot be used. The text is the
        // one the types that are not built yet already show.
        for domain in [Domain::Missing, Domain::Unknown] {
            let mut state = State { phase: Phase::Active, bridge: domain, ..Default::default() };
            state.options.passwords = true;
            let shown = toggle(&card(&state)).unwrap();
            assert_eq!((shown["on"].as_bool(), shown["disabled"].as_bool(), shown["desc"].as_str()), (Some(false), Some(true), Some(TYPE_DISABLED)));
        }
    }

    #[test]
    fn the_search_toggle_needs_the_bridge_revision_that_has_it_and_starts_off() {
        fn toggle(v: &Value, name: &str) -> Option<Value> {
            match v {
                Value::Object(o) if o.get("kind") == Some(&json!("toggle")) && o.get("name") == Some(&json!(name)) => Some(v.clone()),
                Value::Object(o) => o.values().find_map(|v| toggle(v, name)),
                Value::Array(a) => a.iter().find_map(|v| toggle(v, name)),
                _ => None,
            }
        }
        use tabripple_core::sync_cdp::{REVISION, REVISION_SEARCH};
        // A dist that has the password bridge but not the search calls: passwords work, the search toggle is off and disabled with the same text.
        let mut state = State { phase: Phase::Active, bridge: Domain::Ready(REVISION), ..Default::default() };
        state.options.search = true;
        let search = toggle(&card(&state), "search").unwrap();
        assert_eq!((search["on"].as_bool(), search["disabled"].as_bool(), search["desc"].as_str()), (Some(false), Some(true), Some(TYPE_DISABLED)));
        assert_eq!(toggle(&card(&state), "password").unwrap()["disabled"].as_bool(), Some(false));
        state.bridge = Domain::Ready(REVISION_SEARCH);
        let search = toggle(&card(&state), "search").unwrap();
        assert_eq!((search["on"].as_bool(), search["disabled"].as_bool()), (Some(true), Some(false)));
        state.options.search = false;
        assert_eq!(toggle(&card(&state), "search").unwrap()["on"].as_bool(), Some(false));
        assert!(!State::default().options.search, "changing Chrome's default engine needs the user's choice");
    }

    #[test]
    fn the_bookmark_toggle_needs_the_extension_and_starts_off() {
        fn toggle(v: &Value) -> Option<Value> {
            match v {
                Value::Object(o) if o.get("kind") == Some(&json!("toggle")) && o.get("name") == Some(&json!("bookmark")) => Some(v.clone()),
                Value::Object(o) => o.values().find_map(toggle),
                Value::Array(a) => a.iter().find_map(toggle),
                _ => None,
            }
        }
        // The extension did not answer (or was not asked): the saved "on" is not shown and the toggle cannot be used, with the same text as the
        // types that are not available.
        for ext in [super::super::Ext::Unknown, super::super::Ext::Missing] {
            let mut state = State { phase: Phase::Active, bookmarks: ext, ..Default::default() };
            state.options.bookmarks = true;
            let shown = toggle(&card(&state)).expect("the bookmark toggle is listed");
            assert_eq!((shown["on"].as_bool(), shown["disabled"].as_bool(), shown["desc"].as_str()), (Some(false), Some(true), Some(TYPE_DISABLED)));
        }
        let mut state = State { phase: Phase::Active, bookmarks: super::super::Ext::Ready, ..Default::default() };
        let off = toggle(&card(&state)).unwrap();
        assert_eq!((off["on"].as_bool(), off["disabled"].as_bool()), (Some(false), Some(false)), "off until the user turns it on");
        state.options.bookmarks = true;
        assert_eq!(toggle(&card(&state)).unwrap()["on"].as_bool(), Some(true));
        assert!(!State::default().options.bookmarks, "changing Chrome's bookmarks needs the user's choice");
    }

    #[test]
    fn the_address_toggle_needs_the_bridge_revision_that_has_it_and_starts_off() {
        fn toggle(v: &Value, name: &str) -> Option<Value> {
            match v {
                Value::Object(o) if o.get("kind") == Some(&json!("toggle")) && o.get("name") == Some(&json!(name)) => Some(v.clone()),
                Value::Object(o) => o.values().find_map(|v| toggle(v, name)),
                Value::Array(a) => a.iter().find_map(|v| toggle(v, name)),
                _ => None,
            }
        }
        use tabripple_core::sync_cdp::{REVISION_ADDRESS, REVISION_SEARCH};
        let mut state = State { phase: Phase::Active, bridge: Domain::Ready(REVISION_SEARCH), ..Default::default() };
        state.options.addresses = true;
        let shown = toggle(&card(&state), "address").unwrap();
        assert_eq!((shown["on"].as_bool(), shown["disabled"].as_bool(), shown["desc"].as_str()), (Some(false), Some(true), Some(TYPE_DISABLED)));
        assert_eq!(toggle(&card(&state), "search").unwrap()["disabled"].as_bool(), Some(false));
        state.bridge = Domain::Ready(REVISION_ADDRESS);
        let shown = toggle(&card(&state), "address").unwrap();
        assert_eq!((shown["on"].as_bool(), shown["disabled"].as_bool()), (Some(true), Some(false)));
        assert!(!State::default().options.addresses, "moving Chrome's saved addresses needs the user's choice");
    }

    #[test]
    fn the_history_toggle_needs_the_bridge_revision_that_has_it_starts_off_and_keeps_its_label() {
        fn toggle(v: &Value) -> Option<Value> {
            match v {
                Value::Object(o) if o.get("kind") == Some(&json!("toggle")) && o.get("name") == Some(&json!("history")) => Some(v.clone()),
                Value::Object(o) => o.values().find_map(toggle),
                Value::Array(a) => a.iter().find_map(toggle),
                _ => None,
            }
        }
        use tabripple_core::sync_cdp::{REVISION_ADDRESS, REVISION_HISTORY};
        // A dist built before the history calls: off and disabled with the text every unavailable type shows, whatever was saved.
        let mut state = State { phase: Phase::Active, bridge: Domain::Ready(REVISION_ADDRESS), ..Default::default() };
        state.options.history = true;
        let shown = toggle(&card(&state)).expect("the history toggle is listed");
        assert_eq!((shown["label"].as_str(), shown["on"].as_bool(), shown["disabled"].as_bool(), shown["desc"].as_str()), (Some("방문 기록"), Some(false), Some(true), Some(TYPE_DISABLED)));
        state.bridge = Domain::Ready(REVISION_HISTORY);
        let shown = toggle(&card(&state)).unwrap();
        assert_eq!((shown["on"].as_bool(), shown["disabled"].as_bool()), (Some(true), Some(false)));
        state.options.history = false;
        assert_eq!(toggle(&card(&state)).unwrap()["on"].as_bool(), Some(false));
        assert!(!State::default().options.history, "putting other devices' visits into Chrome and deleting what they cleared needs the user's choice");
        // A browser with no bridge at all.
        state.bridge = Domain::Missing;
        assert_eq!(toggle(&card(&state)).unwrap()["disabled"].as_bool(), Some(true));
    }

    #[test]
    fn device_name_particles_follow_the_pronounced_ending() {
        for name in ["맥", "Mac", "MacBook", "iPhone", "Chrome", "Galaxy Tab", "Samsung", "Pixel 8"] {
            assert!(has_batchim(name), "{name}");
        }
        for name in ["기기", "MacBook Pro", "iPad", "Pixel Fold", "Galaxy S25", "Android", "Pixel 9"] {
            assert!(!has_batchim(name), "{name}");
        }
    }

    #[test]
    fn pairing_qr_from_a_local_image_decodes_the_engine_payload() -> Result<()> {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let payload = format!("tabripple-pair:2:{}:{}", uuid::Uuid::new_v4(), URL_SAFE_NO_PAD.encode([7;32]));
        let code = qrcode::QrCode::new(payload.as_bytes())?;
        let width = (code.width() + 8) * 4;
        let mut pixels = vec![255; width * width];
        for y in 0..code.width() * 4 {
            for x in 0..code.width() * 4 {
                if code[(x / 4, y / 4)] == qrcode::Color::Dark { pixels[(y + 16) * width + x + 16] = 0; }
            }
        }
        assert_eq!(decode_qr(&format!("{width}:{width}:{}", STANDARD.encode(pixels)))?.payload(), payload);
        Ok(())
    }

    #[test]
    fn remote_window_preserves_duplicate_urls_pins_and_groups() {
        let window = Window {
            focused_at: 0, active: 1,
            groups: vec![Group { id: "g".into(), title: "G".into(), color: "blue".into(), collapsed: true }],
            tabs: vec![Tab { url: "https://a.test/".into(), title: "A".into(), last_active_at: 0, pinned: true, group: None },
                       Tab { url: "https://a.test/".into(), title: "B".into(), last_active_at: 0, pinned: false, group: Some("g".into()) }],
        };
        let saved = saved_window(&window, None).unwrap();
        assert_eq!(saved.tabs[0].url, saved.tabs[1].url);
        assert!(saved.tabs[0].pinned && !saved.tabs[0].active);
        assert!(saved.tabs[1].active && saved.groups[saved.tabs[1].group.unwrap()].collapsed);
        assert!(saved_window(&window, Some(2)).is_none());
    }

    #[test]
    fn a_tab_is_found_by_its_address_after_the_device_synced_a_newer_version() {
        let tab = |url: &str| Tab { url: url.into(), title: url.into(), last_active_at: 0, pinned: false, group: None };
        let window = |urls: &[&str]| Window { focused_at: 0, active: 0, groups: vec![], tabs: urls.iter().map(|u| tab(u)).collect() };
        let session = Session { device: "d".into(), name: String::new(), kind: String::new(), platform: String::new(), updated_at: 0,
            windows: vec![window(&["https://new.test/"]), window(&["https://x.test/", "https://b.test/"])], t: "v2".into() };
        let url = |w: Option<SavedWindow>| w.map(|w| w.tabs.iter().map(|t| t.url.clone()).collect::<Vec<_>>());
        let shown = |u: &str| ShownTab::of(&tab(u));
        // The same version: positions as shown
        assert_eq!(url(remote_window(&session, "v2", 1, Some(0), Some(&shown("https://x.test/")))), Some(vec!["https://x.test/".to_string()]));
        // A newer version moved the tab (the page showed it as window 0, tab 1): it is found by its address, not by the old position
        assert_eq!(url(remote_window(&session, "v1", 0, Some(1), Some(&shown("https://b.test/")))), Some(vec!["https://b.test/".to_string()]));
        assert!(remote_window(&session, "v1", 0, Some(1), Some(&shown("https://gone.test/"))).is_none());
        // A whole window has no identity across versions
        assert!(remote_window(&session, "v1", 0, None, None).is_none());
    }

    #[test]
    fn a_duplicate_address_is_told_apart_by_pin_and_title_or_not_opened() {
        let tab = |title: &str, pinned: bool| Tab { url: "https://mail.test/".into(), title: title.into(), last_active_at: 0, pinned, group: None };
        let session = |tabs: Vec<Tab>| Session { device: "d".into(), name: String::new(), kind: String::new(), platform: String::new(), updated_at: 0,
            windows: vec![Window { focused_at: 0, active: 0, groups: vec![], tabs }], t: "v2".into() };
        let opened = |s: &Session, shown: &Tab| remote_window(s, "v1", 0, Some(0), Some(&ShownTab::of(shown))).map(|w| (w.tabs[0].pinned, w.tabs[0].title.clone()));
        // The pinned copy and the unpinned copy of the same page: the click on the unpinned one opens that one
        let s = session(vec![tab("Mail", true), tab("Mail", false)]);
        assert_eq!(opened(&s, &tab("Mail", false)), Some((false, "Mail".into())));
        // The only tab with that address is opened even if it was pinned since
        assert_eq!(opened(&session(vec![tab("Mail", true)]), &tab("Mail", false)), Some((true, "Mail".into())));
        // Two unpinned copies: the title tells them apart, otherwise nothing is opened
        let s = session(vec![tab("Inbox", false), tab("Sent", false)]);
        assert_eq!(opened(&s, &tab("Sent", false)), Some((false, "Sent".into())));
        assert_eq!(opened(&s, &tab("Drafts", false)), None, "a same-address tab with another title is not taken");
        assert_eq!(opened(&session(vec![tab("Mail", false), tab("Mail", false)]), &tab("Mail", false)), None);
    }
}
