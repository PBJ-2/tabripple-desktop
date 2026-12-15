//! 메뉴 막대의 북마크·방문 기록·공유 메뉴에 넣을 내용(AppKit에 기대지 않는 부분). 메뉴를 만들고 누름을 받는 쪽은 `menufeeds.rs`.
//!
//! - 북마크: 크로미움이 프로필에 쓰는 `Bookmarks` 파일(JSON)을 읽기만 한다. 크로미움은 이 파일을 임시 파일에 쓰고 이름을 바꿔 통째로 갈아 끼우므로
//!   반쯤 쓴 파일을 읽을 일이 없다(`ImportantFileWriter`). 북마크를 바꾼 뒤 파일에 닿기까지는 크로미움의 저장 지연(약 2.5초)이 있다.
//! - 방문 기록: 번들 확장이 `chrome.sessions`·`chrome.history`로 읽어 준 JSON(`core/bridge-ext/bridge.js`의 `historyMenu`).
//!   크로미움이 잠가 쓰는 `History` SQLite 파일은 읽지 않는다.
use serde_json::Value;
use tabripple_core::doc::{CtxKind, TabPrivacy};

/// 메뉴 항목 이름의 최대 글자 수. 크롬처럼 너무 긴 제목은 줄임표로 줄인다.
pub const MAX_TITLE_CHARS: usize = 60;

/// 북마크 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bookmark {
    Url { title: String, url: String },
    Folder { title: String, children: Vec<Bookmark> },
}

/// 북마크의 세 뿌리 폴더: 북마크바, 기타 북마크, 모바일 북마크.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookmarkRoots {
    pub bar: Vec<Bookmark>,
    pub other: Vec<Bookmark>,
    pub mobile: Vec<Bookmark>,
}

fn node(v: &Value) -> Option<Bookmark> {
    let title = v.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    match v.get("type").and_then(Value::as_str)? {
        "url" => Some(Bookmark::Url { title, url: v.get("url").and_then(Value::as_str)?.to_string() }),
        "folder" => Some(Bookmark::Folder { title, children: children(v) }),
        _ => None,
    }
}

fn children(v: &Value) -> Vec<Bookmark> {
    v.get("children").and_then(Value::as_array).map(|c| c.iter().filter_map(node).collect()).unwrap_or_default()
}

/// 북마크 메뉴가 읽을 `Bookmarks` 파일: 키 창의 프로필 폴더(`profiles::profile_of_browser`, 기본 프로필이 아닌 사용자의 크롬 프로필)의 것, 아니면 기본 프로필의 것.
/// 크롬처럼 둘째 프로필의 창이 키 창이면 그 프로필의 북마크를 보인다.
pub fn bookmarks_file(root: &std::path::Path, profile: Option<&str>) -> std::path::PathBuf {
    root.join(profile.unwrap_or(tabripple_agent::profiles::DEFAULT_DIR)).join("Bookmarks")
}

/// 크로미움 `Bookmarks` 파일을 읽는다. 형식이 다르면 None.
pub fn parse_bookmarks(json: &str) -> Option<BookmarkRoots> {
    let v: Value = serde_json::from_str(json).ok()?;
    let roots = v.get("roots")?;
    Some(BookmarkRoots {
        bar: roots.get("bookmark_bar").map(children).unwrap_or_default(),
        other: roots.get("other").map(children).unwrap_or_default(),
        mobile: roots.get("synced").map(children).unwrap_or_default(),
    })
}

/// 닫은 탭 하나(또는 닫은 창 안의 탭 하나). `id`는 `chrome.sessions.restore`에 넘기는 번호.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTab {
    pub id: String,
    pub title: String,
    pub url: String,
}

/// 최근에 닫은 항목: 탭 하나 또는 창 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closed {
    Tab(ClosedTab),
    Window { id: String, tabs: Vec<ClosedTab> },
}

/// 방문 기록 메뉴의 내용(새것이 앞).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryMenu {
    pub closed: Vec<Closed>,
    /// (제목, 주소)
    pub visited: Vec<(String, String)>,
}

fn closed_tab(v: &Value) -> Option<ClosedTab> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let id = s("id");
    (!id.is_empty()).then(|| ClosedTab { id, title: s("title"), url: s("url") })
}

/// 확장이 준 JSON을 읽는다. 형식이 다르면 None.
pub fn parse_history(json: &str) -> Option<HistoryMenu> {
    let v: Value = serde_json::from_str(json).ok()?;
    let closed = v
        .get("closed")?
        .as_array()?
        .iter()
        .filter_map(|e| match e.get("kind").and_then(Value::as_str)? {
            "tab" => closed_tab(e).map(Closed::Tab),
            "window" => {
                let id = e.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_string();
                let tabs: Vec<ClosedTab> = e.get("tabs").and_then(Value::as_array)?.iter().filter_map(closed_tab).collect();
                (!tabs.is_empty()).then_some(Closed::Window { id, tabs })
            }
            _ => None,
        })
        .collect();
    let visited = v
        .get("visited")?
        .as_array()?
        .iter()
        .filter_map(|e| {
            let url = e.get("url").and_then(Value::as_str).filter(|u| !u.is_empty())?.to_string();
            Some((e.get("title").and_then(Value::as_str).unwrap_or_default().to_string(), url))
        })
        .collect();
    Some(HistoryMenu { closed, visited })
}

/// 메뉴에 보일 이름: 제목이 비면 주소, 줄바꿈·연이은 공백은 하나로, 길면 줄임표로 줄인다.
pub fn menu_title(title: &str, url: &str) -> String {
    let source = if title.trim().is_empty() { url } else { title };
    let one_line = source.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = one_line.chars().collect();
    if chars.len() <= MAX_TITLE_CHARS {
        one_line
    } else {
        let mut s: String = chars[..MAX_TITLE_CHARS - 1].iter().collect();
        s.push('…');
        s
    }
}

/// 크로미움 번역 글의 ICU 복수형(`{NUM_TABS, plural, =1 {1 Tab} other {# Tabs}}`)에서 `n`에 맞는 글을 고르고 `#`를 `n`으로 바꾼다.
/// 복수형이 아니면 글을 그대로 돌려준다.
pub fn plural(template: &str, n: usize) -> String {
    let Some(start) = template.find("plural,") else { return template.to_string() };
    let mut rest = &template[start + "plural,".len()..];
    let mut other = None;
    loop {
        rest = rest.trim_start();
        let Some(open) = rest.find('{') else { break };
        let selector = rest[..open].trim();
        // 짝이 맞는 닫는 괄호까지가 이 경우의 글이다
        let body = &rest[open + 1..];
        let mut depth = 1;
        let mut end = None;
        for (i, c) in body.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        let text = &body[..end];
        if selector.strip_prefix('=').and_then(|k| k.parse::<usize>().ok()) == Some(n) {
            return text.replace('#', &n.to_string());
        }
        if selector == "other" {
            other = Some(text);
        }
        rest = &body[end + 1..];
    }
    other.map_or_else(|| n.to_string(), |t| t.replace('#', &n.to_string()))
}

/// 메뉴에서 연 주소를 어디에 열까(크롬 `ui::DispositionFromClick`과 같다): ⌘는 새 뒤쪽 탭, ⌘⇧는 새 앞쪽 탭, ⇧는 새 창, 그 밖은 지금 탭.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    CurrentTab,
    NewBackgroundTab,
    NewForegroundTab,
    NewWindow,
}

pub fn disposition(command: bool, shift: bool) -> Disposition {
    match (command, shift) {
        (true, true) => Disposition::NewForegroundTab,
        (true, false) => Disposition::NewBackgroundTab,
        (false, true) => Disposition::NewWindow,
        (false, false) => Disposition::CurrentTab,
    }
}

/// 메뉴를 누른 때의 키 창(없으면 주 창).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyWindow {
    /// 브라우저 창이다(그 창에 크롬 명령을 내릴 수 있다). 개발자 도구 창·팝업 창도 그렇다.
    pub window: bool,
    /// 그 창이 고른 탭에 주소를 불러올 수 있다(고른 탭을 알고, 개발자 도구 화면이 아니다).
    pub tab: bool,
}

/// 메뉴에서 연 주소를 실제로 어떻게 열까. 크롬의 메뉴처럼 키 창의 프로필(시크릿 창이면 시크릿)과 창에 연다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenRoute {
    /// 키 창이 고른 탭에 불러온다.
    CurrentTab,
    /// 키 창에서 크롬의 "새 탭" 명령으로 새 탭을 만들어 불러온다(그 창의 프로필). `new_window`이면 같은 프로필의 새 창을 만들어 그 첫 탭에 불러온다(`placement`).
    /// `reselect`이면 불러온 뒤 원래 고른 탭을 다시 고른다(뒤쪽 탭).
    InWindow { new_window: bool, reselect: bool },
    /// 키 창이 브라우저 창이 아니거나 창이 없다: 크롬이 창 없이 메뉴를 누를 때처럼 일반 프로필로 연다.
    Detached { new_window: bool, background: bool },
    /// 할 일이 없다(돌릴 탭이 없는 북마클릿).
    Nothing,
}

pub fn open_route(url: &str, disposition: Disposition, key: KeyWindow) -> OpenRoute {
    if is_bookmarklet(url) {
        return if key.tab { OpenRoute::CurrentTab } else { OpenRoute::Nothing };
    }
    let (new_window, background) = match disposition {
        Disposition::CurrentTab if key.tab => return OpenRoute::CurrentTab,
        // 불러올 탭이 없다(개발자 도구 창, 고른 탭을 모른다, 창이 없다): 크롬처럼 새 탭으로 연다
        Disposition::CurrentTab | Disposition::NewForegroundTab => (false, false),
        Disposition::NewBackgroundTab => (false, true),
        Disposition::NewWindow => (true, false),
    };
    if key.window {
        // 뒤쪽 탭은 다시 고를 탭을 알 때만 뒤에 둔다(모르면 새 탭이 앞에 남는다)
        OpenRoute::InWindow { new_window, reselect: background && key.tab }
    } else {
        OpenRoute::Detached { new_window, background }
    }
}

/// 키 창의 탭이 사는 프로필(`Controller::tab_context`의 문맥 종류와 그 탭의 요청 문맥으로 가른다).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowProfile {
    /// 디스크의 프로필: 기본 프로필이나 사용자의 다른 크롬 프로필.
    Regular,
    Incognito,
    /// 문맥을 아직 모르거나, 앱이 만드는 새 창 명령으로는 열 수 없는 문맥(에이전트 격리 문맥)이다.
    Unknown,
}

/// `ctx`: 컨트롤러가 CDP로 가른 문맥 종류. CDP는 기본 문맥 하나만 알아, 사용자의 다른 크롬 프로필도 기본 문맥이 아니라서 `Incognito`로 온다.
/// `off_the_record`: 그 탭의 요청 문맥이 메모리 프로필인가(`profiles::off_the_record`, 모르면 None). 디스크의 프로필이면(거짓) 일반 프로필이다:
/// 둘째 프로필의 창에서 ⇧로 연 북마크가 시크릿 창이 아니라 그 프로필의 새 창에 열린다.
pub fn window_profile(ctx: Option<CtxKind>, off_the_record: Option<bool>) -> WindowProfile {
    match (ctx, off_the_record) {
        (Some(CtxKind::AgentIsolated), _) => WindowProfile::Unknown,
        (_, Some(false)) | (Some(CtxKind::Regular), _) => WindowProfile::Regular,
        (Some(CtxKind::Incognito), _) => WindowProfile::Incognito,
        (Some(CtxKind::Unknown), _) | (None, _) => WindowProfile::Unknown,
    }
}

/// 키 창에서 새 탭·새 창을 어떻게 만들까(`OpenRoute::InWindow`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// 그 창에서 크롬의 "새 탭"(창의 프로필을 쓴다).
    NewTab,
    /// 같은 프로필의 새 창: 크롬의 "새 창"(일반), `incognito`이면 "새 시크릿 창". 새 창의 첫 탭에 불러온다.
    NewWindow { incognito: bool },
    /// 키 창이 탭을 받는 사용자 창이 아니다(팝업 창, 개발자 도구 창, 에이전트 작업공간 창): 같은 프로필의 가장 앞의 일반 사용자 창에 새 탭으로,
    /// 그런 창이 없으면 같은 프로필의 새 창으로 연다.
    FrontWindow { incognito: bool },
    /// 키 창의 프로필을 모르고 그 창은 탭을 받는 사용자 창도 아니다: 열 곳을 정할 수 없다.
    Nothing,
}

/// ⇧(새 창)는 같은 프로필의 새 창을 바로 만든다. 새 탭을 만들어 새 창으로 옮기지 않는다: 크롬의 "탭을 새 창으로 옮기기"는 창에서 고른 탭을 모두 옮겨서,
/// 사용자가 그 사이 탭을 여럿 골랐으면 그 탭들까지 새 창으로 옮겨진다. 창의 프로필을 모르면 어느 새 창 명령인지 고를 수 없어 그 창에 앞 탭으로 연다
/// (크롬의 "새 탭"은 창의 프로필을 쓰므로 시크릿 창의 주소가 일반 프로필에 열리지 않는다).
/// `normal`: 키 창이 보이는 사용자의 탭 창이다. 팝업·개발자 도구 창에서 크롬의 "새 탭"을 실행하면 크롬은 같은 프로필의 탭 창을 보이는지 따지지 않고 찾아
/// 숨은 에이전트 작업공간 창에 열 수 있으므로, 그때는 앱이 사용자 창을 골라 준다(`FrontWindow`).
pub fn placement(new_window: bool, normal: bool, profile: WindowProfile) -> Placement {
    let incognito = match profile {
        WindowProfile::Regular => false,
        WindowProfile::Incognito => true,
        WindowProfile::Unknown if normal => return Placement::NewTab,
        WindowProfile::Unknown => return Placement::Nothing,
    };
    if new_window {
        Placement::NewWindow { incognito }
    } else if normal {
        Placement::NewTab
    } else {
        Placement::FrontWindow { incognito }
    }
}

/// 뒤쪽 탭(⌘)을 크로미움이 처음부터 뒤쪽에 만들게 할까(`Controller::open`의 `Target.createTarget` background, 크로미움의 NEW_BACKGROUND_TAB).
/// 그 명령은 마지막으로 쓴 일반 프로필의 가장 최근에 활성화된 창에 탭을 넣으므로, 키 창이 그 창일 때만 쓴다: 사용자 탭 창(`NewTab`)이고
/// 사용자의 기본 프로필이다(`other_profile`: 기본 프로필이 아닌 크롬 프로필의 창, CDP 명령이 그 프로필을 고를 수 없다).
/// 그 밖(시크릿, 둘째 프로필, 프로필을 모르는 창)은 새 탭을 앞에 만들고 원래 탭을 다시 고른다.
pub fn opens_behind_directly(reselect: bool, placement: Placement, profile: WindowProfile, other_profile: bool) -> bool {
    reselect && placement == Placement::NewTab && profile == WindowProfile::Regular && !other_profile
}

/// 뒤쪽 탭(⌘)으로 연 뒤 원래 탭을 다시 고를까: 새로 만든 탭(`created`)이 아직 그 창의 고른 탭일 때만이다(`selected`: 지금 그 창이 고른 탭, 물을 수 없었으면 None).
/// 그 사이 사용자가 다른 탭을 골랐으면 그 탭에 둔다. 모르면 고르지 않는다(사용자가 고른 탭을 빼앗지 않는 쪽).
pub fn reselects_original(selected: Option<i32>, created: i32) -> bool {
    selected == Some(created)
}

/// 방문 기록 메뉴에 최근에 닫은 탭·최근 방문을 넣을까. 둘 다 일반 프로필의 기록이라 크롬처럼 시크릿 창이 키 창이면 넣지 않는다.
/// `private`: 키 창이 브라우저 창이 아니면(설정 창, 창이 없다) None, 브라우저 창이면 그 창의 탭이 기본 프로필이 아닌가(모르면 None: 시크릿으로 본다).
pub fn shows_recent_history(private: Option<Option<bool>>) -> bool {
    match private {
        None => true,
        Some(Some(private)) => !private,
        Some(None) => false,
    }
}

/// 브라우저 창인 키 창의 탭이 시크릿인가(`shows_recent_history`의 안쪽 값): 시크릿이면 Some(true), 일반으로 정해졌으면 Some(false), 모르면 None.
/// 컨트롤러에 묻지 못했거나(대상 id를 모른다) 컨트롤러가 아직 모르는 탭은 모르는 것이다: 일반으로 보지 않는다.
pub fn private_of(privacy: Option<TabPrivacy>) -> Option<bool> {
    match privacy {
        Some(TabPrivacy::Private) => Some(true),
        Some(TabPrivacy::Regular) => Some(false),
        Some(TabPrivacy::Unknown) | None => None,
    }
}

/// 북마클릿(`javascript:`)은 크롬처럼 늘 지금 탭에서 돈다(새 탭에서는 할 일이 없다).
pub fn is_bookmarklet(url: &str) -> bool {
    url.get(..11).is_some_and(|p| p.eq_ignore_ascii_case("javascript:"))
}

/// 공유 메뉴로 내보낼 수 있는 주소인가: 웹 주소(http·https)만. 앱의 화면(`tabripple://`)·크롬 화면·로컬 파일은 다른 기기에서 열리지 않는다.
pub fn shareable(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOKMARKS: &str = r#"{
      "checksum": "x", "version": 1,
      "roots": {
        "bookmark_bar": { "type": "folder", "name": "Bookmarks bar", "children": [
          { "type": "url", "name": "Naver", "url": "https://www.naver.com/" },
          { "type": "folder", "name": "Work", "children": [
            { "type": "url", "name": "", "url": "https://example.com/a" },
            { "type": "folder", "name": "Empty", "children": [] }
          ] },
          { "type": "url", "name": "Clip", "url": "javascript:alert(1)" },
          { "type": "weird", "name": "skip me" }
        ] },
        "other": { "type": "folder", "name": "Other bookmarks", "children": [ { "type": "url", "name": "O", "url": "https://o.example/" } ] },
        "synced": { "type": "folder", "name": "Mobile bookmarks", "children": [] }
      }
    }"#;

    #[test]
    fn bookmarks_file_is_read_into_the_three_roots() {
        let r = parse_bookmarks(BOOKMARKS).unwrap();
        assert_eq!(r.bar.len(), 3, "unknown node types are skipped");
        assert_eq!(r.bar[0], Bookmark::Url { title: "Naver".into(), url: "https://www.naver.com/".into() });
        let Bookmark::Folder { title, children } = &r.bar[1] else { panic!("folder expected") };
        assert_eq!(title, "Work");
        assert_eq!(children[1], Bookmark::Folder { title: "Empty".into(), children: vec![] });
        assert_eq!(r.other.len(), 1);
        assert!(r.mobile.is_empty());
        assert!(parse_bookmarks("{}").is_none());
        assert!(parse_bookmarks("not json").is_none());
    }

    #[test]
    fn history_json_from_the_bridge_is_read_newest_first() {
        let json = r#"{
          "closed": [
            { "kind": "tab", "id": "7", "title": "Closed tab", "url": "https://a.example/" },
            { "kind": "window", "id": "9", "tabs": [ { "id": "10", "title": "T1", "url": "https://b.example/" }, { "id": "11", "title": "", "url": "https://c.example/" } ] },
            { "kind": "window", "id": "12", "tabs": [] },
            { "kind": "tab", "id": "", "title": "no id", "url": "https://x.example/" },
            { "kind": "group", "id": "13" }
          ],
          "visited": [ { "title": "Visited", "url": "https://v.example/" }, { "title": "no url" } ]
        }"#;
        let h = parse_history(json).unwrap();
        assert_eq!(h.closed.len(), 2, "empty windows, entries without an id and unknown kinds are skipped");
        assert_eq!(h.closed[0], Closed::Tab(ClosedTab { id: "7".into(), title: "Closed tab".into(), url: "https://a.example/".into() }));
        let Closed::Window { id, tabs } = &h.closed[1] else { panic!("window expected") };
        assert_eq!((id.as_str(), tabs.len()), ("9", 2));
        assert_eq!(h.visited, vec![("Visited".to_string(), "https://v.example/".to_string())]);
        assert!(parse_history("{}").is_none());
    }

    #[test]
    fn menu_titles_fall_back_to_the_address_and_are_shortened() {
        assert_eq!(menu_title("", "https://example.com/"), "https://example.com/");
        assert_eq!(menu_title("  ", "https://example.com/"), "https://example.com/");
        assert_eq!(menu_title("Two\n lines\t here", "u"), "Two lines here");
        let long = "가".repeat(100);
        let t = menu_title(&long, "u");
        assert_eq!(t.chars().count(), MAX_TITLE_CHARS);
        assert!(t.ends_with('…'));
        assert_eq!(menu_title(&"a".repeat(MAX_TITLE_CHARS), "u").chars().count(), MAX_TITLE_CHARS);
    }

    #[test]
    fn icu_plurals_from_both_locales_pick_the_right_case() {
        let en = "{NUM_TABS, plural, =1 {1 Tab} other {# Tabs}}";
        let ko = "{NUM_TABS,plural, =1{탭 1개}other{탭 #개}}";
        assert_eq!(plural(en, 1), "1 Tab");
        assert_eq!(plural(en, 3), "3 Tabs");
        assert_eq!(plural(ko, 1), "탭 1개");
        assert_eq!(plural(ko, 12), "탭 12개");
        assert_eq!(plural("Plain", 2), "Plain");
        assert_eq!(plural("{N, plural, =1 {one}}", 5), "5", "no other case: the number alone");
    }

    #[test]
    fn modifier_keys_choose_where_to_open_like_chrome() {
        assert_eq!(disposition(false, false), Disposition::CurrentTab);
        assert_eq!(disposition(true, false), Disposition::NewBackgroundTab);
        assert_eq!(disposition(true, true), Disposition::NewForegroundTab);
        assert_eq!(disposition(false, true), Disposition::NewWindow);
        assert!(is_bookmarklet("javascript:void(0)") && is_bookmarklet("JavaScript:x"));
        assert!(!is_bookmarklet("https://javascript.info/"));
    }

    /// 브라우저 창이 키 창이면 새 탭·새 창은 언제나 그 창에서 크롬 명령으로 만든다(그 창의 프로필: 시크릿 창이면 시크릿). 브라우저 전체의 탭 만들기
    /// (`Target.createTarget`: 마지막에 쓴 일반 프로필, 늘 앞 탭)는 창이 없을 때만 쓴다.
    #[test]
    fn new_tabs_and_windows_open_from_the_key_window() {
        let url = "https://a.test/";
        let both = KeyWindow { window: true, tab: true };
        assert_eq!(open_route(url, Disposition::CurrentTab, both), OpenRoute::CurrentTab);
        assert_eq!(open_route(url, Disposition::NewForegroundTab, both), OpenRoute::InWindow { new_window: false, reselect: false });
        assert_eq!(open_route(url, Disposition::NewBackgroundTab, both), OpenRoute::InWindow { new_window: false, reselect: true });
        assert_eq!(open_route(url, Disposition::NewWindow, both), OpenRoute::InWindow { new_window: true, reselect: false });
        // 개발자 도구 창이나 고른 탭을 모르는 창: 그 창(의 프로필)에서 새 탭으로 연다. 뒤쪽 탭은 다시 고를 탭을 몰라 앞에 남는다
        let tools = KeyWindow { window: true, tab: false };
        assert_eq!(open_route(url, Disposition::CurrentTab, tools), OpenRoute::InWindow { new_window: false, reselect: false });
        assert_eq!(open_route(url, Disposition::NewBackgroundTab, tools), OpenRoute::InWindow { new_window: false, reselect: false });
        assert_eq!(open_route(url, Disposition::NewWindow, tools), OpenRoute::InWindow { new_window: true, reselect: false });
        // 브라우저 창이 없다(설정 창, 창이 하나도 없다)
        let none = KeyWindow { window: false, tab: false };
        assert_eq!(open_route(url, Disposition::CurrentTab, none), OpenRoute::Detached { new_window: false, background: false });
        assert_eq!(open_route(url, Disposition::NewBackgroundTab, none), OpenRoute::Detached { new_window: false, background: true });
        assert_eq!(open_route(url, Disposition::NewWindow, none), OpenRoute::Detached { new_window: true, background: false });
    }

    /// 시크릿 창(기본 프로필이 아닌 창)이 키 창이면 일반 프로필의 최근에 닫은 탭·최근 방문을 보이지 않는다. 창의 프로필을 모르면 보이지 않는 쪽으로 둔다.
    #[test]
    fn recent_history_is_hidden_in_incognito_windows() {
        assert!(shows_recent_history(Some(Some(false))), "a regular window");
        assert!(!shows_recent_history(Some(Some(true))), "an incognito window");
        assert!(!shows_recent_history(Some(None)), "a browser window whose profile is not known yet");
        assert!(shows_recent_history(None), "no browser window (settings window, no window): Chrome shows the regular profile's history");
        // 키 창의 탭을 컨트롤러가 아직 모른다(새 시크릿 창의 첫 탭일 수 있다): 일반 창으로 보지 않는다
        assert!(!shows_recent_history(Some(private_of(Some(TabPrivacy::Unknown)))));
        assert!(!shows_recent_history(Some(private_of(None))), "the window's tab has no known target id");
        assert!(!shows_recent_history(Some(private_of(Some(TabPrivacy::Private)))));
        assert!(shows_recent_history(Some(private_of(Some(TabPrivacy::Regular)))));
    }

    /// ⇧는 같은 프로필의 새 창을 바로 만든다(고른 탭들을 옮기지 않는다). 프로필을 모르면 그 창에 앞 탭으로 연다.
    #[test]
    fn a_new_window_is_made_in_the_key_windows_profile() {
        let p = |ctx| window_profile(ctx, None);
        assert_eq!(placement(true, true, p(Some(CtxKind::Regular))), Placement::NewWindow { incognito: false });
        assert_eq!(placement(true, true, p(Some(CtxKind::Incognito))), Placement::NewWindow { incognito: true });
        for unsure in [None, Some(CtxKind::Unknown), Some(CtxKind::AgentIsolated)] {
            assert_eq!(placement(true, true, p(unsure)), Placement::NewTab, "{unsure:?}");
        }
        for ctx in [None, Some(CtxKind::Regular), Some(CtxKind::Incognito)] {
            assert_eq!(placement(false, true, p(ctx)), Placement::NewTab);
        }
    }

    /// 북마크 메뉴는 키 창의 프로필의 북마크를 읽는다: 둘째 프로필의 창이면 그 폴더의, 그 밖(기본 프로필·시크릿·창 없음)이면 `Default`의 파일.
    #[test]
    fn bookmarks_come_from_the_key_windows_profile() {
        let root = std::path::Path::new("/data");
        assert_eq!(bookmarks_file(root, Some("Profile 1")), std::path::Path::new("/data/Profile 1/Bookmarks"));
        assert_eq!(bookmarks_file(root, None), std::path::Path::new("/data/Default/Bookmarks"));
    }

    /// 사용자의 둘째 크롬 프로필은 CDP에 기본 문맥이 아니라서 시크릿처럼 온다. 그 탭의 요청 문맥이 디스크 프로필이면 일반 프로필로 보고, ⇧는 그 프로필의 새 일반 창을 연다.
    /// 시크릿 창(메모리 프로필)에서만 새 시크릿 창이다. 에이전트 격리 문맥은 요청 문맥과 상관없이 모르는 것으로 둔다.
    #[test]
    fn a_second_regular_profile_is_not_taken_for_incognito() {
        assert_eq!(window_profile(Some(CtxKind::Incognito), Some(false)), WindowProfile::Regular);
        assert_eq!(placement(true, true, window_profile(Some(CtxKind::Incognito), Some(false))), Placement::NewWindow { incognito: false });
        assert_eq!(window_profile(Some(CtxKind::Incognito), Some(true)), WindowProfile::Incognito);
        assert_eq!(window_profile(Some(CtxKind::Unknown), Some(false)), WindowProfile::Regular);
        assert_eq!(window_profile(Some(CtxKind::AgentIsolated), Some(true)), WindowProfile::Unknown);
        assert_eq!(window_profile(None, Some(true)), WindowProfile::Unknown);
    }

    /// 팝업·개발자 도구·작업공간 창이 키 창이면 그 창에서 크롬의 "새 탭"을 실행하지 않는다(숨은 작업공간 창에 열릴 수 있다):
    /// 같은 프로필의 가장 앞의 사용자 창에 연다. 새 창은 그 창에서도 같은 프로필의 새 창으로 바로 만든다. 프로필을 모르면 열 곳을 정하지 않는다.
    #[test]
    fn a_popup_key_window_opens_new_tabs_in_a_user_window_of_its_profile() {
        let p = |ctx| window_profile(ctx, None);
        assert_eq!(placement(false, false, p(Some(CtxKind::Regular))), Placement::FrontWindow { incognito: false });
        assert_eq!(placement(false, false, p(Some(CtxKind::Incognito))), Placement::FrontWindow { incognito: true });
        assert_eq!(placement(true, false, p(Some(CtxKind::Incognito))), Placement::NewWindow { incognito: true });
        for unsure in [None, Some(CtxKind::Unknown), Some(CtxKind::AgentIsolated)] {
            assert_eq!(placement(false, false, p(unsure)), Placement::Nothing, "{unsure:?}");
            assert_eq!(placement(true, false, p(unsure)), Placement::Nothing, "{unsure:?}");
        }
    }

    /// ⌘(뒤쪽 탭)는 기본 프로필의 사용자 창에서 처음부터 뒤쪽에 만든다(원래 탭이 초점을 잃지 않는다). 앞 탭, 시크릿, 둘째 프로필, 팝업 키 창은 예전 길이다.
    #[test]
    fn background_tabs_are_created_behind_only_in_the_users_default_profile_window() {
        let regular = WindowProfile::Regular;
        assert!(opens_behind_directly(true, Placement::NewTab, regular, false));
        assert!(!opens_behind_directly(false, Placement::NewTab, regular, false), "a foreground tab");
        assert!(!opens_behind_directly(true, Placement::NewTab, WindowProfile::Incognito, false));
        assert!(!opens_behind_directly(true, Placement::NewTab, WindowProfile::Unknown, false));
        assert!(!opens_behind_directly(true, Placement::NewTab, regular, true), "a second Chrome profile");
        assert!(!opens_behind_directly(true, Placement::FrontWindow { incognito: false }, regular, false), "a popup key window");
    }

    /// ⌘로 뒤쪽 탭을 연 뒤에는 새 탭이 아직 고른 탭일 때만 원래 탭으로 돌아간다. 그 사이 다른 탭을 골랐거나 고른 탭을 모르면 그대로 둔다.
    #[test]
    fn the_original_tab_is_reselected_only_while_the_new_tab_is_still_selected() {
        assert!(reselects_original(Some(7), 7));
        assert!(!reselects_original(Some(9), 7), "the user switched to another tab meanwhile");
        assert!(!reselects_original(None, 7), "the window's selected tab could not be asked");
    }

    /// 북마클릿은 수식 키와 상관없이 지금 탭에서만 돈다. 돌릴 탭이 없으면 아무것도 하지 않는다(새 탭·다른 프로필에서 돌리지 않는다).
    #[test]
    fn bookmarklets_only_run_in_the_selected_tab() {
        let js = "javascript:alert(1)";
        for d in [Disposition::CurrentTab, Disposition::NewBackgroundTab, Disposition::NewForegroundTab, Disposition::NewWindow] {
            assert_eq!(open_route(js, d, KeyWindow { window: true, tab: true }), OpenRoute::CurrentTab);
            assert_eq!(open_route(js, d, KeyWindow { window: true, tab: false }), OpenRoute::Nothing);
            assert_eq!(open_route(js, d, KeyWindow { window: false, tab: false }), OpenRoute::Nothing);
        }
    }

    #[test]
    fn only_web_addresses_are_shared() {
        assert!(shareable("https://example.com/") && shareable("HTTP://example.com"));
        for no in ["tabripple://frozen/x", "chrome://settings", "file:///tmp/a.html", "about:blank", ""] {
            assert!(!shareable(no), "{no}");
        }
    }
}
