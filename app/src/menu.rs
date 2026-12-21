//! 맥 메뉴 막대: 크롬의 메뉴 구성(앱, 파일, 수정, 보기, 방문 기록, 북마크, 프로필, 탭, 창, 도움말)과 단축키를 그대로 따르고, 그 사이에 "TabRipple" 메뉴를 끼운다.
//!
//! - **명령**: 크롬 명령이 있는 항목은 크롬처럼 `commandDispatch:`(받는 곳 없음 = 응답 체인)에 `IDC_*` 번호를 태그로 달아 보낸다. 키 창이 받아 크롬이 실행하고 켜짐/꺼짐도 크롬이 정한다.
//!   창이 하나도 없을 때 열 수 있는 몇 가지는 앱 델리게이트의 `commandDispatch:`가 받는다(`windows.rs`).
//!   실행 취소·오려두기·복사·붙여넣기·모두 선택 같은 평범한 편집은 크롬처럼 `NSResponder` 표준 셀렉터(`undo:`, `cut:`, `copy:`, `paste:` …)를 쓴다.
//!   그래야 웹 페이지와 크롬 창뿐 아니라 저장·파일 선택 창 같은 AppKit 창의 입력칸에서도 되고, 앱 델리게이트가 바뀌어도 상관없다.
//! - **글**: 항목 이름은 크로미움 자신의 번역(CEF가 싣고 있는 `locale.pak`, 크롬이 메뉴에 쓰는 `IDS_*_MAC` 문자열)에서 가져온다. 그래서 macOS 언어를 따르고,
//!   크롬이 한국어로 쓰는 말(방문 기록, 북마크, 탭 …)이 그대로 나온다. 번호는 이 CEF 판의 것이라 판이 바뀌면 `strings_match_the_cef_locale_files` 시험이 알려 준다.
//!   못 찾으면 영어 이름을 쓴다.
//! - 처음에 쓰던 템플릿 nib(`MainMenu.xib`)는 열기·저장·인쇄 같은 일반 Cocoa 셀렉터와 동작 없는 찾기 항목을 달고 있었다. 메뉴를 코드로 만들면서 없앴다.
//! - 북마크 메뉴의 북마크 목록, 방문 기록 메뉴의 최근에 닫은 탭·최근 방문, 파일 ▸ 공유의 macOS 공유 항목은 메뉴를 열 때 채운다(`menufeeds.rs`).
//! - "TabRipple" 메뉴의 항목(보관함, 직전 탭으로 전환, TabRipple 설정, 데이터 지우기)은 앱 델리게이트가 받는다.
//!   설정(⌘,)은 크롬 설정이고, TabRipple 설정은 이 메뉴에서 연다.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::NSString;
use tabripple_agent::settings_strings as text;

/// 메뉴 항목 구분용 태그(Chrome 명령 번호와 겹치지 않는 값).
pub const ARCHIVE_TAG: isize = 90_001;
pub const PREVIOUS_TAB_TAG: isize = 90_002;
pub const SETTINGS_TAG: isize = 90_003;
/// "TabRipple 설정…"의 단축키 ⌥⌘, (키, 수정 키 표기 `mods`). 크롬의 "설정…"은 ⌘,다.
pub const SETTINGS_KEY: (&str, &str) = (",", "co");
pub const WIPE_TAG: isize = 90_004;
/// 독 메뉴의 "새 창"·"새 시크릿 창"(`windows.rs`).
pub const DOCK_NEW_WINDOW_TAG: isize = 90_005;
pub const DOCK_NEW_INCOGNITO_TAG: isize = 90_006;
/// History 메뉴의 "이전 세션 복원"(`engine::restore_previous_session`).
pub const RESTORE_PREVIOUS_TAG: isize = 90_007;
/// File 메뉴의 "닫은 탭 다시 열기"(⌘⇧T): 크롬 명령(`IDC_RESTORE_TAB`)이지만 앱 델리게이트가 받는다(`reopen.rs`).
/// 크롬은 닫은 항목이 없으면 이 명령을 꺼 두는데, 앱을 다시 켠 직후에는 되살리지 않고 남겨 둔 지난 세션을 이 명령으로 열어야 하기 때문이다.
pub const REOPEN_TAG: isize = 90_008;
/// Tab 메뉴의 "이 탭 재우지 않기"(⌥⌘Z)·"이 사이트 재우지 않기"(⇧⌥⌘Z): 지금 보는 탭에 적용하고 켜져 있으면 체크 표시가 붙는다(`keepmenu.rs`).
pub const KEEP_TAB_TAG: isize = 90_009;
pub const KEEP_SITE_TAG: isize = 90_010;
/// 메뉴를 열 때 채우는 항목(북마크 목록, 최근에 닫은 탭·최근 방문, 공유 서비스. `menufeeds.rs`): 다시 채울 때 이 태그가 달린 것만 지운다.
pub const DYNAMIC_TAG: isize = 90_011;
pub const DEVICES_TAG: isize = 90_012;
/// File 메뉴의 "페이지를 다른 이름으로 저장…"(⌘S): 크롬 명령(`IDC_SAVE_PAGE`)이지만 앱 델리게이트가 받는다(`frozen_cmd::save_page_from_menu`).
/// 크롬은 저장할 수 있는 스킴(http·https·file …)의 페이지에서만 이 명령을 켜 두어 `tabripple://` 사본을 보이는 동결 탭에서는 꺼 두기 때문이다.
pub const SAVE_PAGE_TAG: isize = 90_013;
/// 앱 메뉴의 "TabRipple Desktop 정보": 크롬 명령(`IDC_ABOUT` → `chrome://help`, CEF에는 없는 화면)이 아니라 앱 델리게이트가 받아 설정 화면의 버전 칸을 연다(`engine::open_about`).
pub const ABOUT_TAG: isize = 90_014;

/// 제품 이름: `$1` 자리(크롬은 "Google Chrome")에 들어간다.
pub const PRODUCT: &str = "TabRipple Desktop";

/// 크롬 명령 번호(`cef_command_ids.h`)
pub mod idc {
    pub const BACK: isize = 33000;
    pub const FORWARD: isize = 33001;
    pub const RELOAD: isize = 33002;
    pub const HOME: isize = 33003;
    pub const STOP: isize = 33006;
    pub const RELOAD_BYPASSING_CACHE: isize = 33007;
    pub const NEW_WINDOW: isize = 34000;
    pub const NEW_INCOGNITO_WINDOW: isize = 34001;
    pub const CLOSE_WINDOW: isize = 34012;
    pub const NEW_TAB: isize = 34014;
    pub const CLOSE_TAB: isize = 34015;
    pub const SELECT_NEXT_TAB: isize = 34016;
    pub const SELECT_PREVIOUS_TAB: isize = 34017;
    pub const SELECT_TAB_0: isize = 34018;
    pub const SELECT_LAST_TAB: isize = 34026;
    pub const DUPLICATE_TAB: isize = 34027;
    pub const RESTORE_TAB: isize = 34028;
    pub const FULLSCREEN: isize = 34030;
    pub const NAME_WINDOW: isize = 34049;
    pub const MOVE_TAB_TO_NEW_WINDOW: isize = 34056;
    pub const BOOKMARK_THIS_TAB: isize = 35000;
    pub const BOOKMARK_ALL_TABS: isize = 35001;
    pub const VIEW_SOURCE: isize = 35002;
    pub const PRINT: isize = 35003;
    pub const EMAIL_PAGE_LOCATION: isize = 35006;
    pub const BASIC_PRINT: isize = 35007;
    pub const WINDOW_MUTE_SITE: isize = 35012;
    pub const WINDOW_PIN_TAB: isize = 35013;
    pub const WINDOW_GROUP_TAB: isize = 35014;
    pub const WINDOW_CLOSE_TABS_TO_RIGHT: isize = 35022;
    pub const WINDOW_CLOSE_OTHER_TABS: isize = 35023;
    pub const OPEN_GUEST_PROFILE: isize = 35356;
    pub const ADD_NEW_PROFILE: isize = 35357;
    pub const CUT: isize = 36000;
    pub const COPY: isize = 36001;
    pub const PASTE: isize = 36003;
    pub const FIND: isize = 37000;
    pub const FIND_NEXT: isize = 37001;
    pub const FIND_PREVIOUS: isize = 37002;
    pub const ZOOM_PLUS: isize = 38001;
    pub const ZOOM_NORMAL: isize = 38002;
    pub const ZOOM_MINUS: isize = 38003;
    pub const FOCUS_LOCATION: isize = 39001;
    pub const OPEN_FILE: isize = 40000;
    pub const DEV_TOOLS: isize = 40004;
    pub const DEV_TOOLS_CONSOLE: isize = 40005;
    pub const TASK_MANAGER: isize = 40006;
    pub const SHOW_BOOKMARK_BAR: isize = 40009;
    pub const SHOW_HISTORY: isize = 40010;
    pub const SHOW_BOOKMARK_MANAGER: isize = 40011;
    pub const SHOW_DOWNLOADS: isize = 40012;
    pub const CLEAR_BROWSING_DATA: isize = 40013;
    pub const IMPORT_SETTINGS: isize = 40014;
    pub const OPTIONS: isize = 40015;
    pub const HELP_PAGE_VIA_MENU: isize = 40020;
    pub const MANAGE_EXTENSIONS: isize = 40022;
    pub const DEV_TOOLS_INSPECT: isize = 40023;
    pub const TOGGLE_FULLSCREEN_TOOLBAR: isize = 40250;
    pub const TAB_SEARCH: isize = 52500;
}

/// 창이 하나도 없을 때도 앱 델리게이트가 받아 처리하는 크롬 명령(`windows::dispatch`). 크롬 앱 컨트롤러가 하는 것처럼 새 창을 먼저 연 뒤 실행한다.
pub const WORKS_WITHOUT_WINDOW: [isize; 14] = [
    idc::NEW_WINDOW,
    idc::NEW_INCOGNITO_WINDOW,
    idc::NEW_TAB,
    // 위치 열기(⌘L): 크롬처럼 새 창을 열고 주소창에 초점을 둔다
    idc::FOCUS_LOCATION,
    idc::OPTIONS,
    idc::CLEAR_BROWSING_DATA,
    idc::IMPORT_SETTINGS,
    idc::SHOW_HISTORY,
    idc::SHOW_DOWNLOADS,
    idc::SHOW_BOOKMARK_MANAGER,
    idc::MANAGE_EXTENSIONS,
    idc::HELP_PAGE_VIA_MENU,
    idc::TASK_MANAGER,
    idc::OPEN_FILE,
];

/// 메뉴 항목 이름: (크로미움 문자열 번호, 영어 이름). 번호는 CEF 156.0.26의 `locale.pak` 기준이다.
macro_rules! strings {
    ($($name:ident = $id:expr, $en:expr;)*) => {
        pub(crate) mod s {
            $(pub const $name: (i32, &str) = ($id, $en);)*
        }
        /// 시험이 `locale.pak`과 맞춰 보는 전체 목록.
        #[cfg(test)]
        const ALL_STRINGS: &[(i32, &str)] = &[$(($id, $en)),*];
    };
}

strings! {
    ABOUT = 104, "About $1";
    SETTINGS = 10479, "Settings…";
    IMPORT = 107, "Import Bookmarks and Settings…";
    CLEAR_DATA = 12611, "Delete Browsing Data…";
    SERVICES = 108, "Services";
    HIDE = 109, "Hide $1";
    HIDE_OTHERS = 110, "Hide Others";
    SHOW_ALL = 111, "Show All";
    QUIT = 113, "Quit $1";
    FILE = 114, "File";
    NEW_TAB = 115, "New Tab";
    NEW_WINDOW = 116, "New Window";
    NEW_INCOGNITO = 117, "New Incognito Window";
    REOPEN_TAB = 118, "Reopen Closed Tab";
    OPEN_FILE = 119, "Open File…";
    OPEN_LOCATION = 120, "Open Location…";
    CLOSE_WINDOW = 121, "Close Window";
    CLOSE_TAB = 122, "Close Tab";
    SAVE_PAGE = 123, "Save Page As…";
    SHARE = 12617, "Share";
    EMAIL_LINK = 12615, "Email Link";
    PRINT = 125, "&Print…";
    PRINT_SYSTEM = 126, "Print Using System Dialog…";
    EDIT = 127, "Edit";
    UNDO = 128, "Undo";
    REDO = 129, "Redo";
    CUT = 130, "Cut";
    COPY = 131, "Copy";
    PASTE = 132, "Paste";
    PASTE_MATCH = 133, "Paste and Match Style";
    DELETE = 134, "Delete";
    SELECT_ALL = 135, "Select All";
    FIND = 136, "Find";
    FIND_ITEM = 138, "Find…";
    FIND_NEXT = 139, "Find Next";
    FIND_PREVIOUS = 140, "Find Previous";
    USE_SELECTION = 141, "Use Selection for Find";
    JUMP_SELECTION = 142, "Jump to Selection";
    SPELLING = 143, "Spelling and Grammar";
    SHOW_SPELLING = 144, "Show Spelling and Grammar";
    CHECK_NOW = 145, "Check Document Now";
    CHECK_TYPING = 146, "Check Spelling While Typing";
    CHECK_GRAMMAR = 147, "Check Grammar With Spelling";
    SUBSTITUTIONS = 12618, "Substitutions";
    SHOW_SUBSTITUTIONS = 12619, "Show Substitutions";
    SMART_QUOTES = 12620, "Smart Quotes";
    SMART_DASHES = 12621, "Smart Dashes";
    TEXT_REPLACEMENT = 12622, "Text Replacement";
    TRANSFORMATIONS = 12623, "Transformations";
    UPPERCASE = 12624, "Make Uppercase";
    LOWERCASE = 12625, "Make Lowercase";
    CAPITALIZE = 12626, "Capitalize";
    SPEECH = 148, "Speech";
    START_SPEAKING = 149, "Start Speaking";
    STOP_SPEAKING = 150, "Stop Speaking";
    VIEW = 151, "View";
    SHOW_BOOKMARK_BAR = 152, "Always Show Bookmarks Bar";
    SHOW_TOOLBAR_FULLSCREEN = 153, "Always Show Toolbar in Full Screen";
    STOP = 154, "Stop";
    RELOAD = 155, "Reload This Page";
    FORCE_RELOAD = 156, "Force Reload This Page";
    ENTER_FULLSCREEN = 157, "Enter Full Screen";
    ACTUAL_SIZE = 158, "Actual Size";
    ZOOM_IN = 159, "Zoom In";
    ZOOM_OUT = 160, "Zoom Out";
    DEVELOPER = 162, "Developer";
    VIEW_SOURCE = 163, "View Source";
    DEV_TOOLS = 164, "Developer Tools";
    INSPECT_ELEMENTS = 12628, "Inspect Elements";
    JS_CONSOLE = 165, "JavaScript Console";
    HISTORY = 166, "History";
    HOME = 167, "Home";
    BACK = 168, "Back";
    FORWARD = 169, "Forward";
    SHOW_HISTORY = 172, "Show full history";
    // 방문 기록·북마크·공유 메뉴를 열 때 채우는 부분(`menufeeds.rs`)
    RECENTLY_CLOSED = 170, "Recently Closed";
    RECENTLY_VISITED = 171, "Recently Visited";
    RESTORE_WINDOW = 12630, "Restore Window";
    TABS_COUNT = 11567, "{NUM_TABS, plural, =1 {1 Tab} other {# Tabs}}";
    OTHER_BOOKMARKS = 240, "Other Bookmarks";
    MOBILE_BOOKMARKS = 241, "Mobile Bookmarks";
    EMPTY = 12080, "(empty)";
    COPY_LINK = 10582, "Copy Link";
    BOOKMARKS = 2051, "Bookmarks";
    BOOKMARK_MANAGER = 1993, "&Open Bookmark Manager";
    BOOKMARK_TAB = 2049, "Bookmark This Tab…";
    BOOKMARK_ALL = 2050, "Bookmark All Tabs…";
    PROFILES = 366, "Profiles";
    GUEST = 2459, "Guest";
    ADD_PROFILE = 367, "Add Profile…";
    TAB = 12610, "Tab";
    DUPLICATE_TAB = 12635, "Duplicate Tab";
    PIN_TAB = 12639, "Pin Tab";
    MUTE_SITE = 12637, "Mute Site";
    GROUP_TAB = 12641, "Group Tab";
    MOVE_TO_WINDOW = 9052, "Move Tab to New Window";
    CLOSE_OTHERS = 11787, "Close Other Tabs";
    CLOSE_RIGHT = 11788, "Close Tabs to the Right";
    NEXT_TAB = 180, "Select Next Tab";
    PREVIOUS_TAB = 181, "Select Previous Tab";
    SEARCH_TABS = 9053, "Search Tabs…";
    WINDOW = 177, "Window";
    MINIMIZE = 178, "Minimize";
    ZOOM = 179, "Zoom";
    NAME_WINDOW = 12612, "Name Window…";
    TASK_MANAGER = 185, "Task Manager";
    DOWNLOADS = 183, "Downloads";
    EXTENSIONS = 184, "Extensions";
    BRING_ALL = 186, "Bring All to Front";
    HELP = 187, "Help";
    PRODUCT_HELP = 189, "$1 Help";
    // 비정상 종료 뒤 복원 안내(`crashprompt.rs`): 크롬의 "페이지를 복원하시겠습니까?" 말풍선과 같은 글
    CRASHED_TITLE = 10385, "Restore pages?";
    CRASHED_MESSAGE = 34403, "Chromium didn't shut down correctly.";
    CRASHED_RESTORE = 39791, "Restore";
    CANCEL = 39753, "Cancel";
    // 사본 화면의 오른쪽 클릭 메뉴에 다시 세우는 페이지 항목(`frozen_cmd::copy_menu`): 크롬의 페이지 메뉴와 같은 글
    CONTEXT_BACK = 8910, "&Back";
    CONTEXT_FORWARD = 8911, "&Forward";
    CONTEXT_RELOAD = 8923, "&Reload";
    CONTEXT_SAVE_AS = 8912, "Save &As…";
    CONTEXT_PRINT = 8913, "&Print…";
    CONTEXT_VIEW_SOURCE = 8915, "&View Page Source";
}

/// 비정상 종료 뒤 복원 안내에 쓰는 글: (제목, 설명, 복원 단추, 취소 단추). 크로미움 번역 글 그대로이고, 설명 글에 박힌 "Chromium"만 이 앱 이름으로 바꾼다
/// (영어는 "TabRipple Desktop didn't shut down correctly.", 한국어는 "TabRipple Desktop이 제대로 종료되지 않았습니다." 조사는 두 이름이 모두 받침으로 끝나 "이"로 같다).
pub fn crash_prompt_texts() -> (String, String, String, String) {
    (label(s::CRASHED_TITLE), label(s::CRASHED_MESSAGE).replace("Chromium", PRODUCT), label(s::CRASHED_RESTORE), label(s::CANCEL))
}

/// 크로미움의 번역 글에서 메뉴 이름을 가져온다. CEF가 켜진 뒤(UI 스레드)에만 부른다.
fn localized(id: i32) -> Option<String> {
    let bundle = cef::resource_bundle_get_global()?;
    let raw = cef::ImplResourceBundle::localized_string(&bundle, id);
    let text = cef::CefString::from(&raw).to_string();
    (!text.is_empty()).then_some(text)
}

/// 윈도우식 단축 글자 표시(`&P`, 한국어의 `(&P)`)를 지우고 `$1`을 제품 이름으로 바꾼다.
pub fn clean_label(raw: &str, product: &str) -> String {
    let raw = raw.replace("$1", product);
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < chars.len() {
        // "(&X)" 통째로
        if chars[i] == '(' && chars.get(i + 1) == Some(&'&') && chars.get(i + 3) == Some(&')') && chars.get(i + 2).is_some_and(|c| *c != '&') {
            i += 4;
            continue;
        }
        if chars[i] == '&' {
            // "&&"는 글자 '&' 하나
            if chars.get(i + 1) == Some(&'&') {
                out.push('&');
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_string()
}

/// 이 항목의 보이는 이름.
pub(crate) fn label((id, english): (i32, &str)) -> String {
    clean_label(&localized(id).unwrap_or_else(|| english.to_string()), PRODUCT)
}

/// 단축키 수식어: c 명령, s 시프트, o 옵션, k 컨트롤.
fn mods(spec: &str) -> NSEventModifierFlags {
    let mut m = NSEventModifierFlags::empty();
    for c in spec.chars() {
        m |= match c {
            'c' => NSEventModifierFlags::Command,
            's' => NSEventModifierFlags::Shift,
            'o' => NSEventModifierFlags::Option,
            'k' => NSEventModifierFlags::Control,
            _ => NSEventModifierFlags::empty(),
        };
    }
    m
}

/// ⌘1…⌘9 항목의 이름(`n`은 0부터, 8은 마지막 탭). 숨기지 않고 보이게 둔다: 숨긴 항목은 접근성 트리에 나오지 않아 점검(SYS-01)이 단축키를 볼 수 없다.
fn tab_number_title(n: isize, korean: bool) -> String {
    match (n, korean) {
        (8, true) => "마지막 탭".to_string(),
        (8, false) => "Last Tab".to_string(),
        (n, true) => format!("탭 {} 선택", n + 1),
        (n, false) => format!("Select Tab {}", n + 1),
    }
}

const LEFT_ARROW: &str = "\u{F702}";
const RIGHT_ARROW: &str = "\u{F703}";
/// ⌫ 키(`NSBackspaceCharacter`: 크롬과 애플 앱의 "⌘⌫"가 쓰는 글자. 메뉴에 ⌫로 보이고 지우기 키로 눌린다)
const BACKSPACE: &str = "\u{8}";

struct Builder<'a> {
    mtm: MainThreadMarker,
    /// 앱 델리게이트(TabRipple 항목의 받는 곳)
    delegate: &'a AnyObject,
}

impl Builder<'_> {
    fn raw(&self, title: &str, action: Option<Sel>, key: &str, spec: &str, tag: isize, target: Option<&AnyObject>) -> Retained<NSMenuItem> {
        // SAFETY: `action`은 응답 체인이나 `target`(앱 델리게이트)이 구현한 셀렉터다.
        let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(self.mtm.alloc(), &NSString::from_str(title), action, &NSString::from_str(key)) };
        item.setTag(tag);
        if !key.is_empty() {
            item.setKeyEquivalentModifierMask(mods(spec));
        }
        if let Some(target) = target {
            // SAFETY: 대상은 앱 델리게이트다.
            unsafe { item.setTarget(Some(target)) };
        }
        item
    }

    /// 크롬 명령 항목.
    fn chrome(&self, name: (i32, &str), key: &str, spec: &str, command: isize) -> Retained<NSMenuItem> {
        self.raw(&label(name), Some(sel!(commandDispatch:)), key, spec, command, None)
    }

    /// 응답 체인의 표준 셀렉터 항목.
    fn responder(&self, name: (i32, &str), action: Sel, key: &str, spec: &str) -> Retained<NSMenuItem> {
        self.raw(&label(name), Some(action), key, spec, 0, None)
    }

    /// 앱 델리게이트가 받는 항목.
    fn own(&self, title: &str, action: Sel, tag: isize) -> Retained<NSMenuItem> {
        self.raw(title, Some(action), "", "", tag, Some(self.delegate))
    }

    fn sep(&self) -> Retained<NSMenuItem> {
        NSMenuItem::separatorItem(self.mtm)
    }

    fn menu(&self, title: &str, items: Vec<Retained<NSMenuItem>>) -> Retained<NSMenu> {
        let menu = NSMenu::initWithTitle(self.mtm.alloc(), &NSString::from_str(title));
        for item in &items {
            menu.addItem(item);
        }
        menu
    }

    /// 하위 메뉴가 달린 항목.
    fn parent(&self, title: &str, items: Vec<Retained<NSMenuItem>>) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
        let menu = self.menu(title, items);
        let item = NSMenuItem::new(self.mtm);
        item.setTitle(&NSString::from_str(title));
        item.setSubmenu(Some(&menu));
        (item, menu)
    }
}

/// 앱 메뉴(첫 메뉴).
fn app_menu(b: &Builder, app: &NSApplication) -> Retained<NSMenuItem> {
    let services = b.menu(&label(s::SERVICES), Vec::new());
    app.setServicesMenu(Some(&services));
    let services_item = NSMenuItem::new(b.mtm);
    services_item.setTitle(&NSString::from_str(&label(s::SERVICES)));
    services_item.setSubmenu(Some(&services));
    let items = vec![
        b.raw(&label(s::ABOUT), Some(sel!(openAbout:)), "", "", ABOUT_TAG, Some(b.delegate)),
        b.sep(),
        b.chrome(s::SETTINGS, ",", "c", idc::OPTIONS),
        b.chrome(s::CLEAR_DATA, BACKSPACE, "cs", idc::CLEAR_BROWSING_DATA),
        b.chrome(s::IMPORT, "", "", idc::IMPORT_SETTINGS),
        b.sep(),
        services_item,
        b.sep(),
        b.responder(s::HIDE, sel!(hide:), "h", "c"),
        b.responder(s::HIDE_OTHERS, sel!(hideOtherApplications:), "h", "co"),
        b.responder(s::SHOW_ALL, sel!(unhideAllApplications:), "", ""),
        b.sep(),
        b.responder(s::QUIT, sel!(terminate:), "q", "c"),
    ];
    b.parent(PRODUCT, items).0
}

/// 파일 메뉴와 그 안의 공유 메뉴(열 때 링크 복사·macOS 공유 항목을 채운다, `menufeeds.rs`).
fn file_menu(b: &Builder) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let (share, share_menu) = b.parent(&label(s::SHARE), vec![b.chrome(s::EMAIL_LINK, "", "", idc::EMAIL_PAGE_LOCATION)]);
    let mut print_title = label(s::PRINT);
    if !print_title.ends_with('…') {
        print_title.push('…');
    }
    let print = b.raw(&print_title, Some(sel!(commandDispatch:)), "p", "c", idc::PRINT, None);
    let items = vec![
        b.chrome(s::NEW_TAB, "t", "c", idc::NEW_TAB),
        b.chrome(s::NEW_WINDOW, "n", "c", idc::NEW_WINDOW),
        b.chrome(s::NEW_INCOGNITO, "n", "cs", idc::NEW_INCOGNITO_WINDOW),
        b.raw(&label(s::REOPEN_TAB), Some(sel!(reopenClosedTab:)), "t", "cs", REOPEN_TAG, Some(b.delegate)),
        b.chrome(s::OPEN_FILE, "o", "c", idc::OPEN_FILE),
        b.chrome(s::OPEN_LOCATION, "l", "c", idc::FOCUS_LOCATION),
        b.sep(),
        b.chrome(s::CLOSE_WINDOW, "w", "cs", idc::CLOSE_WINDOW),
        b.chrome(s::CLOSE_TAB, "w", "c", idc::CLOSE_TAB),
        b.raw(&label(s::SAVE_PAGE), Some(sel!(savePage:)), "s", "c", SAVE_PAGE_TAG, Some(b.delegate)),
        b.sep(),
        share,
        b.sep(),
        print,
        b.chrome(s::PRINT_SYSTEM, "p", "co", idc::BASIC_PRINT),
    ];
    (b.parent(&label(s::FILE), items).0, share_menu)
}

fn edit_menu(b: &Builder) -> Retained<NSMenuItem> {
    let find = b.parent(
        &label(s::FIND),
        vec![
            b.chrome(s::FIND_ITEM, "f", "c", idc::FIND),
            b.chrome(s::FIND_NEXT, "g", "c", idc::FIND_NEXT),
            b.chrome(s::FIND_PREVIOUS, "g", "cs", idc::FIND_PREVIOUS),
            b.responder(s::USE_SELECTION, sel!(copyToFindPboard:), "e", "c"),
            b.responder(s::JUMP_SELECTION, sel!(centerSelectionInVisibleArea:), "j", "c"),
        ],
    );
    let spelling = b.parent(
        &label(s::SPELLING),
        vec![
            b.responder(s::SHOW_SPELLING, sel!(showGuessPanel:), ":", "c"),
            b.responder(s::CHECK_NOW, sel!(checkSpelling:), ";", "c"),
            b.responder(s::CHECK_TYPING, sel!(toggleContinuousSpellChecking:), "", ""),
            b.responder(s::CHECK_GRAMMAR, sel!(toggleGrammarChecking:), "", ""),
        ],
    );
    let substitutions = b.parent(
        &label(s::SUBSTITUTIONS),
        vec![
            b.responder(s::SHOW_SUBSTITUTIONS, sel!(orderFrontSubstitutionsPanel:), "", ""),
            b.sep(),
            b.responder(s::SMART_QUOTES, sel!(toggleAutomaticQuoteSubstitution:), "", ""),
            b.responder(s::SMART_DASHES, sel!(toggleAutomaticDashSubstitution:), "", ""),
            b.responder(s::TEXT_REPLACEMENT, sel!(toggleAutomaticTextReplacement:), "", ""),
        ],
    );
    let transformations = b.parent(
        &label(s::TRANSFORMATIONS),
        vec![
            b.responder(s::UPPERCASE, sel!(uppercaseWord:), "", ""),
            b.responder(s::LOWERCASE, sel!(lowercaseWord:), "", ""),
            b.responder(s::CAPITALIZE, sel!(capitalizeWord:), "", ""),
        ],
    );
    let speech = b.parent(
        &label(s::SPEECH),
        vec![b.responder(s::START_SPEAKING, sel!(startSpeaking:), "", ""), b.responder(s::STOP_SPEAKING, sel!(stopSpeaking:), "", "")],
    );
    let items = vec![
        b.responder(s::UNDO, sel!(undo:), "z", "c"),
        b.responder(s::REDO, sel!(redo:), "z", "cs"),
        b.sep(),
        // 크롬(`main_menu_builder.mm`)처럼 표준 셀렉터에 크롬 명령 번호를 태그로 단다. `commandDispatch:`로 보내면 웹 페이지와 크롬 창만 받아,
        // 저장·파일 선택·인쇄 창 같은 AppKit 창의 입력칸에서는 앱 델리게이트를 거쳐야만 됐다. 표준 셀렉터는 그 입력칸(필드 편집기)이 바로 받고,
        // 웹 페이지(`RenderWidgetHostViewCocoa`)와 크롬 창의 입력칸(`BridgedContentView`)도 같은 셀렉터를 받는다. AppKit도 이 메뉴를 편집 메뉴로 알아본다
        b.raw(&label(s::CUT), Some(sel!(cut:)), "x", "c", idc::CUT, None),
        b.raw(&label(s::COPY), Some(sel!(copy:)), "c", "c", idc::COPY, None),
        b.raw(&label(s::PASTE), Some(sel!(paste:)), "v", "c", idc::PASTE, None),
        b.responder(s::PASTE_MATCH, sel!(pasteAndMatchStyle:), "v", "cso"),
        b.responder(s::DELETE, sel!(delete:), "", ""),
        b.responder(s::SELECT_ALL, sel!(selectAll:), "a", "c"),
        b.sep(),
        find.0,
        spelling.0,
        substitutions.0,
        transformations.0,
        speech.0,
    ];
    b.parent(&label(s::EDIT), items).0
}

/// 보기 메뉴의 실제 크기·확대·축소 항목: (이름, ⌘와 함께 누르는 키, 크롬 명령, 메뉴에 보이는가).
///
/// 크롬은 ⌘ 키를 메뉴 항목에 맞출 때(`-[NSMenuItem cr_firesForKeyEquivalentEvent:]`) 이벤트의 `charactersIgnoringModifiers`를 항목의 키와
/// 글자 그대로 비교한다(인쇄 가능한 글자의 시프트는 지우고, 숫자 패드 표시는 수정 키에서 뺀다). 크롬의 확대 항목은 ⌘+(`accelerators_cocoa.mm`의
/// ⇧⌘`VKEY_OEM_PLUS`)라서 숫자 패드 +(글자 "+")와 ⇧⌘=가 그 항목에 맞는다. 이 메뉴는 보이는 항목을 ⌘=로 달아서(SYS-01 점검도 ⌘=를 본다)
/// "+"를 내는 키가 맞을 항목이 없었고, 그 키는 웹 페이지로 가 버려 확대되지 않았다. 그래서 "+"를 숨긴 항목으로 더 단다.
/// 숫자 패드 -(글자 "-")와 숫자 패드 0(글자 "0"), 숫자 패드 =(글자 "=")는 보이는 항목에 그대로 맞는다.
/// 복사본 탭에서도 같은 크롬 명령(`IDC_ZOOM_*`)으로 오므로 `frozen_cmd.rs`가 똑같이 받는다.
const ZOOM_KEYS: [((i32, &str), &str, isize, bool); 4] = [
    (s::ACTUAL_SIZE, "0", idc::ZOOM_NORMAL, true),
    // 크롬의 ⌘+는 시프트 없이 누르는 ⌘=로도 된다. 메뉴에는 쉬운 쪽(=)을 보이게 단다
    (s::ZOOM_IN, "=", idc::ZOOM_PLUS, true),
    (s::ZOOM_OUT, "-", idc::ZOOM_MINUS, true),
    // 숫자 패드 +와 ⇧⌘=(둘 다 글자 "+"). 크롬 메뉴의 확대 항목과 같은 키다
    (s::ZOOM_IN, "+", idc::ZOOM_PLUS, false),
];

/// ⌘만 누른 키가 낸 글자(`charactersIgnoringModifiers`)에 맞는 확대 명령. 크롬의 맞추기 규칙에서 이 항목들에 해당하는 부분(글자 그대로 비교)이다.
#[cfg(test)]
fn zoom_command_for(chars_ignoring_modifiers: &str) -> Option<isize> {
    ZOOM_KEYS.iter().find(|(_, key, _, _)| *key == chars_ignoring_modifiers).map(|(_, _, command, _)| *command)
}

fn view_menu(b: &Builder) -> Retained<NSMenuItem> {
    let developer = b.parent(
        &label(s::DEVELOPER),
        vec![
            b.chrome(s::VIEW_SOURCE, "u", "co", idc::VIEW_SOURCE),
            b.chrome(s::DEV_TOOLS, "i", "co", idc::DEV_TOOLS),
            b.chrome(s::INSPECT_ELEMENTS, "c", "co", idc::DEV_TOOLS_INSPECT),
            b.chrome(s::JS_CONSOLE, "j", "co", idc::DEV_TOOLS_CONSOLE),
        ],
    );
    let mut items = vec![
        b.chrome(s::SHOW_BOOKMARK_BAR, "b", "cs", idc::SHOW_BOOKMARK_BAR),
        b.chrome(s::SHOW_TOOLBAR_FULLSCREEN, "f", "cs", idc::TOGGLE_FULLSCREEN_TOOLBAR),
        b.sep(),
        b.chrome(s::STOP, ".", "c", idc::STOP),
        b.chrome(s::RELOAD, "r", "c", idc::RELOAD),
        b.chrome(s::FORCE_RELOAD, "r", "cs", idc::RELOAD_BYPASSING_CACHE),
        b.sep(),
        b.chrome(s::ENTER_FULLSCREEN, "f", "kc", idc::FULLSCREEN),
        b.sep(),
    ];
    // 실제 크기·확대·축소(`ZOOM_KEYS`). 같은 명령의 다른 키(숫자 패드 +, ⇧⌘=)는 숨긴 항목으로 단다.
    // 확대는 크롬이 예약한 명령이 아니라서 웹 페이지가 먼저 받고, 페이지가 쓰지 않으면 크롬이 AppKit 메뉴(`-[NSMenu performKeyEquivalent:]`)로 넘긴다
    // (`chrome_command_dispatcher_delegate.mm`의 `kPassToMainMenu`). AppKit은 숨긴 항목의 단축키를 기본으로 무시하므로 숨겨도 단축키는 받게 한다
    for (name, key, command, visible) in ZOOM_KEYS {
        let item = b.chrome(name, key, "c", command);
        if !visible {
            item.setHidden(true);
            item.setAllowsKeyEquivalentWhenHidden(true);
        }
        items.push(item);
    }
    items.push(b.sep());
    items.push(developer.0);
    b.parent(&label(s::VIEW), items).0
}

/// "이전 세션 복원"의 이름. 크로미움 번역 파일에는 같은 뜻의 메뉴 글이 없어서(안드로이드 크롬에만 있다) 한국어와 영어만 직접 둔다.
pub fn restore_previous_title(korean: bool) -> &'static str {
    if korean { "이전 세션 복원" } else { "Restore Previous Session" }
}

/// 방문 기록 메뉴. 열 때 "방문 기록 전체 보기" 앞에 최근에 닫은 탭과 최근 방문을 채운다(크롬과 같은 자리, `menufeeds.rs`).
fn history_menu(b: &Builder) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let mut items = vec![
        b.chrome(s::HOME, "h", "cs", idc::HOME),
        b.chrome(s::BACK, "[", "c", idc::BACK),
        b.chrome(s::FORWARD, "]", "c", idc::FORWARD),
        b.sep(),
        // 채우는 부분은 이 항목 앞에 들어간다: 태그(크롬 명령 번호 `IDC_SHOW_HISTORY`)로 자리를 찾는다
        b.chrome(s::SHOW_HISTORY, "y", "c", idc::SHOW_HISTORY),
    ];
    // 기기 동기화를 뺀 빌드(공개 알파)에는 "다른 기기의 탭" 항목이 없다
    #[cfg(feature = "device-sync")]
    items.push(b.own(crate::sync_app::DEVICES_TITLE, sel!(openDevices:), DEVICES_TAG));
    items.extend([
        b.sep(),
        // 시작 설정을 "이어서 열기"에서 바꿔 되살리지 않고 남겨 둔 지난 세션을 연다. 남겨 둔 세션이 없으면 꺼진다(`mac::menu_item_enabled`)
        b.own(restore_previous_title(crate::mac::ui_locale().starts_with("ko")), sel!(restorePreviousSession:), RESTORE_PREVIOUS_TAG),
    ]);
    b.parent(&label(s::HISTORY), items)
}

/// 북마크 메뉴. 열 때 끝에 북마크바의 북마크와 폴더, 기타·모바일 북마크 폴더를 채운다(`menufeeds.rs`).
fn bookmarks_menu(b: &Builder) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let items = vec![
        b.chrome(s::BOOKMARK_MANAGER, "b", "co", idc::SHOW_BOOKMARK_MANAGER),
        b.sep(),
        b.chrome(s::BOOKMARK_TAB, "d", "c", idc::BOOKMARK_THIS_TAB),
        b.chrome(s::BOOKMARK_ALL, "d", "cs", idc::BOOKMARK_ALL_TABS),
    ];
    b.parent(&label(s::BOOKMARKS), items)
}

fn profiles_menu(b: &Builder) -> Retained<NSMenuItem> {
    let items = vec![b.chrome(s::GUEST, "", "", idc::OPEN_GUEST_PROFILE), b.sep(), b.chrome(s::ADD_PROFILE, "", "", idc::ADD_NEW_PROFILE)];
    b.parent(&label(s::PROFILES), items).0
}

fn tab_menu(b: &Builder) -> Retained<NSMenuItem> {
    let mut items = vec![
        b.chrome(s::DUPLICATE_TAB, "", "", idc::DUPLICATE_TAB),
        b.chrome(s::PIN_TAB, "", "", idc::WINDOW_PIN_TAB),
        b.chrome(s::MUTE_SITE, "", "", idc::WINDOW_MUTE_SITE),
        b.chrome(s::GROUP_TAB, "", "", idc::WINDOW_GROUP_TAB),
        b.sep(),
        // 탭을 사본으로 바꾸지 않게 정하는 항목: 앱 델리게이트가 받고, 메뉴를 열 때마다 체크 표시와 켜짐·꺼짐을 맞춘다(`mac.rs`의 `validateUserInterfaceItem:`)
        b.raw(text::KEEP_TAB, Some(sel!(toggleKeepTab:)), "z", "co", KEEP_TAB_TAG, Some(b.delegate)),
        b.raw(text::KEEP_SITE, Some(sel!(toggleKeepSite:)), "z", "cso", KEEP_SITE_TAG, Some(b.delegate)),
        b.sep(),
        b.chrome(s::MOVE_TO_WINDOW, "", "", idc::MOVE_TAB_TO_NEW_WINDOW),
        b.chrome(s::CLOSE_OTHERS, "", "", idc::WINDOW_CLOSE_OTHER_TABS),
        b.chrome(s::CLOSE_RIGHT, "", "", idc::WINDOW_CLOSE_TABS_TO_RIGHT),
        b.sep(),
        b.chrome(s::NEXT_TAB, RIGHT_ARROW, "co", idc::SELECT_NEXT_TAB),
        b.chrome(s::PREVIOUS_TAB, LEFT_ARROW, "co", idc::SELECT_PREVIOUS_TAB),
        b.chrome(s::SEARCH_TABS, "a", "cs", idc::TAB_SEARCH),
    ];
    // 같은 명령의 다른 단축키(크롬 맥의 다음·이전 탭: ⌃⇥, ⌃⇧⇥, ⇧⌘], ⇧⌘[). 숨겨 둔 항목이다
    for (name, key, spec, command) in [
        (s::NEXT_TAB, "\t", "k", idc::SELECT_NEXT_TAB),
        (s::PREVIOUS_TAB, "\t", "ks", idc::SELECT_PREVIOUS_TAB),
        (s::NEXT_TAB, "]", "cs", idc::SELECT_NEXT_TAB),
        (s::PREVIOUS_TAB, "[", "cs", idc::SELECT_PREVIOUS_TAB),
    ] {
        let item = b.chrome(name, key, spec, command);
        item.setHidden(true);
        items.push(item);
    }
    // ⌘1…⌘8은 그 번째 탭, ⌘9는 마지막 탭. 크로미움 번역에는 이 항목의 이름이 없다: 한국어와 영어만 직접 둔다
    items.push(b.sep());
    let korean = crate::mac::ui_locale().starts_with("ko");
    for n in 0..9isize {
        let command = if n < 8 { idc::SELECT_TAB_0 + n } else { idc::SELECT_LAST_TAB };
        let item = b.raw(&tab_number_title(n, korean), Some(sel!(commandDispatch:)), &(n + 1).to_string(), "c", command, None);
        items.push(item);
    }
    b.parent(&label(s::TAB), items).0
}

/// TabRipple 메뉴 항목의 이름(보관함, 직전 탭으로 전환, 설정, 데이터 지우기). 앱 언어가 한국어가 아니면 영어로 보인다(다른 앱 항목과 같다).
fn tabripple_titles(korean: bool) -> [&'static str; 4] {
    if korean {
        ["보관함", "직전 탭으로 전환", text::MENU_SETTINGS, text::MENU_WIPE]
    } else {
        ["Archive", "Switch to Previous Tab", "TabRipple Settings…", "Clear TabRipple Data…"]
    }
}

/// TabRipple 항목은 앱 델리게이트가 받는다.
fn tabripple_menu(b: &Builder) -> Retained<NSMenuItem> {
    let [archive, previous, settings, wipe] = tabripple_titles(crate::mac::ui_locale().starts_with("ko"));
    let items = vec![
        b.own(archive, sel!(openArchive:), ARCHIVE_TAG),
        b.own(previous, sel!(togglePrevious:), PREVIOUS_TAB_TAG),
        b.sep(),
        // ⌥⌘,: 크롬의 "설정…"(⌘,) 옆에 둔다. 크롬은 이 조합을 쓰지 않는다(`accelerators_cocoa.mm`)
        b.raw(settings, Some(sel!(openSettings:)), SETTINGS_KEY.0, SETTINGS_KEY.1, SETTINGS_TAG, Some(b.delegate)),
        b.own(wipe, sel!(openWipeConfirm:), WIPE_TAG),
    ];
    b.parent("TabRipple", items).0
}

fn window_menu(b: &Builder, app: &NSApplication) -> Retained<NSMenuItem> {
    let items = vec![
        b.responder(s::MINIMIZE, sel!(performMiniaturize:), "m", "c"),
        b.responder(s::ZOOM, sel!(performZoom:), "", ""),
        b.chrome(s::NAME_WINDOW, "", "", idc::NAME_WINDOW),
        b.sep(),
        b.chrome(s::TASK_MANAGER, "", "", idc::TASK_MANAGER),
        b.chrome(s::DOWNLOADS, "j", "cs", idc::SHOW_DOWNLOADS),
        b.chrome(s::EXTENSIONS, "", "", idc::MANAGE_EXTENSIONS),
        b.sep(),
        b.responder(s::BRING_ALL, sel!(arrangeInFront:), "", ""),
    ];
    let (item, menu) = b.parent(&label(s::WINDOW), items);
    app.setWindowsMenu(Some(&menu));
    item
}

fn help_menu(b: &Builder, app: &NSApplication) -> Retained<NSMenuItem> {
    let (item, menu) = b.parent(&label(s::HELP), vec![b.chrome(s::PRODUCT_HELP, "?", "c", idc::HELP_PAGE_VIA_MENU)]);
    app.setHelpMenu(Some(&menu));
    item
}

/// 메인 메뉴를 만들어 단다. 메인 스레드에서 CEF가 켜진 뒤(번역 글을 읽으려면)에 한 번 부른다.
pub fn install(mtm: MainThreadMarker, delegate: &AnyObject) {
    let app = NSApplication::sharedApplication(mtm);
    let b = Builder { mtm, delegate };
    let main = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("MainMenu"));
    main.addItem(&app_menu(&b, &app));
    let (file, share) = file_menu(&b);
    main.addItem(&file);
    main.addItem(&edit_menu(&b));
    main.addItem(&view_menu(&b));
    let (history_item, history) = history_menu(&b);
    main.addItem(&history_item);
    let (bookmarks_item, bookmarks) = bookmarks_menu(&b);
    main.addItem(&bookmarks_item);
    // 열 때마다 내용을 채우는 메뉴: 북마크 목록, 최근에 닫은 탭·최근 방문, 공유 항목(`menufeeds.rs`). 앱 델리게이트를 거치지 않는다
    crate::menufeeds::attach(mtm, &bookmarks, &history, &share);
    main.addItem(&profiles_menu(&b));
    main.addItem(&tab_menu(&b));
    main.addItem(&tabripple_menu(&b));
    main.addItem(&window_menu(&b, &app));
    main.addItem(&help_menu(&b, &app));
    app.setMainMenu(Some(&main));
}

/// 키 창이 없을 때 오는 ⌃⇥·⌃⇧⇥를 다음·이전 탭으로 보낸다. 메뉴 막대는 ⌘ 없는 키를 키 창이 있을 때만 받으므로(키 창이 없으면 AppKit이 버린다),
/// 앱이 뒤에 있거나 창이 키 창이 아닐 때는 이 감시자가 받는다. 키 창이 있으면 손대지 않아 평소처럼 메뉴가 처리한다.
pub fn install_tab_key_fallback(mtm: MainThreadMarker) {
    use block2::RcBlock;
    use objc2_app_kit::{NSEvent, NSEventMask};
    use std::ptr::{NonNull, null_mut};
    const KEY_CODE_TAB: u16 = 48;
    const SHIFT: usize = 1 << 17;
    const CONTROL: usize = 1 << 18;
    const OPTION: usize = 1 << 19;
    const COMMAND: usize = 1 << 20;
    let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit이 넘기는 살아 있는 이벤트다.
        let e = unsafe { event.as_ref() };
        if e.keyCode() != KEY_CODE_TAB || NSApplication::sharedApplication(mtm).keyWindow().is_some() {
            return event.as_ptr();
        }
        let command = match e.modifierFlags().0 & (SHIFT | CONTROL | OPTION | COMMAND) {
            m if m == CONTROL => idc::SELECT_NEXT_TAB,
            m if m == CONTROL | SHIFT => idc::SELECT_PREVIOUS_TAB,
            _ => return event.as_ptr(),
        };
        crate::windows::dispatch(command);
        null_mut()
    });
    // SAFETY: 핸들러가 돌려주는 값은 받은 이벤트이거나 null이다.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler) };
    // 감시자는 앱이 끝날 때까지 둔다.
    std::mem::forget(monitor);
}

/// 독 아이콘 메뉴: 새 창, 새 시크릿 창. 열린 창 목록은 macOS가 알아서 붙인다.
pub fn dock_menu(mtm: MainThreadMarker, delegate: &AnyObject) -> Retained<NSMenu> {
    let b = Builder { mtm, delegate };
    let new_window = b.raw(&label(s::NEW_WINDOW), Some(sel!(dockNewWindow:)), "", "", DOCK_NEW_WINDOW_TAG, Some(delegate));
    let new_incognito = b.raw(&label(s::NEW_INCOGNITO), Some(sel!(dockNewIncognitoWindow:)), "", "", DOCK_NEW_INCOGNITO_TAG, Some(delegate));
    b.menu("Dock", vec![new_window, new_incognito])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_style_accelerators_are_removed_and_the_product_name_fills_in() {
        assert_eq!(clean_label("&Print…", "X"), "Print…");
        assert_eq!(clean_label("인쇄(&P)", "X"), "인쇄");
        assert_eq!(clean_label("북마크 관리자 열기(&O)", "X"), "북마크 관리자 열기");
        assert_eq!(clean_label("Hide $1", "TabRipple Desktop"), "Hide TabRipple Desktop");
        assert_eq!(clean_label("$1 정보", "TabRipple Desktop"), "TabRipple Desktop 정보");
        assert_eq!(clean_label("Q&&A", "X"), "Q&A");
        assert_eq!(clean_label("Plain", "X"), "Plain");
    }

    /// 크로미움 `locale.pak`(v5) 읽기: 번호 → 글. 별칭 표도 따른다.
    fn read_pak(path: &std::path::Path) -> Option<std::collections::HashMap<u16, String>> {
        let d = std::fs::read(path).ok()?;
        let u16_at = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
        if u32_at(0) != 5 {
            return None;
        }
        let (count, aliases) = (u16_at(8) as usize, u16_at(10) as usize);
        let entry = |i: usize| (u16_at(12 + i * 6), u32_at(14 + i * 6) as usize);
        let mut out = std::collections::HashMap::new();
        for i in 0..count {
            let ((id, from), (_, to)) = (entry(i), entry(i + 1));
            out.insert(id, String::from_utf8_lossy(&d[from..to]).into_owned());
        }
        let table = 12 + (count + 1) * 6;
        for i in 0..aliases {
            let (id, index) = (u16_at(table + i * 4), u16_at(table + i * 4 + 2) as usize);
            if let Some(text) = out.get(&entry(index).0).cloned() {
                out.insert(id, text);
            }
        }
        Some(out)
    }

    fn locale_pak(lang: &str) -> Option<std::path::PathBuf> {
        let base = std::env::var_os("CEF_PATH").map(std::path::PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join("Library/Caches/tabripple-cef")))?;
        let p = base.join(format!("156.0.26/cef_macos_aarch64/Release/Chromium Embedded Framework.framework/Resources/{lang}.lproj/locale.pak"));
        p.exists().then_some(p)
    }

    /// 번호가 이 CEF 판의 영어 번역 글과 같은 글을 가리키는지, 한국어에도 있는지 확인한다. CEF 배포본이 없으면 건너뛴다.
    #[test]
    fn strings_match_the_cef_locale_files() {
        let (Some(en), Some(ko)) = (locale_pak("en").and_then(|p| read_pak(&p)), locale_pak("ko").and_then(|p| read_pak(&p))) else {
            eprintln!("skipped: no CEF locale files under CEF_PATH");
            return;
        };
        let mut bad = Vec::new();
        for (id, english) in ALL_STRINGS {
            let id = *id as u16;
            if en.get(&id).map(String::as_str) != Some(*english) {
                bad.push(format!("{id}: en {:?} != {english:?}", en.get(&id)));
            }
            if !ko.contains_key(&id) {
                bad.push(format!("{id}: no Korean text"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// 웹 언어 목록을 바로잡을 때 읽는 크롬 기본 목록(`privacy::IDS_ACCEPT_LANGUAGES`)이 이 CEF 판의 번호와 맞는지 본다. CEF 배포본이 없으면 건너뛴다.
    #[test]
    fn accept_languages_resource_matches_the_cef_locale_files() {
        let (Some(en), Some(ko)) = (locale_pak("en").and_then(|p| read_pak(&p)), locale_pak("ko").and_then(|p| read_pak(&p))) else {
            eprintln!("skipped: no CEF locale files under CEF_PATH");
            return;
        };
        let id = crate::privacy::IDS_ACCEPT_LANGUAGES as u16;
        assert_eq!(en.get(&id).map(String::as_str), Some("en-US,en"));
        assert_eq!(ko.get(&id).map(String::as_str), Some("ko-KR,ko,en-US,en"));
    }

    /// 크로미움 번역 파일에는 "이전 세션 복원"에 해당하는 데스크톱 메뉴 글이 없다(안드로이드 전용 글뿐): 그래서 이름을 직접 두었다는 점이 사실로 남는다.
    #[test]
    fn restore_previous_session_has_no_chrome_menu_string_and_is_named_by_us() {
        assert_eq!(restore_previous_title(true), "이전 세션 복원");
        assert_eq!(restore_previous_title(false), "Restore Previous Session");
        let (Some(en), Some(ko)) = (locale_pak("en").and_then(|p| read_pak(&p)), locale_pak("ko").and_then(|p| read_pak(&p))) else {
            eprintln!("skipped: no CEF locale files under CEF_PATH");
            return;
        };
        let norm = |s: &str| s.replace('&', "").to_lowercase();
        for (lang, pak, needle) in [("en", &en, "restore previous session"), ("en", &en, "restore last session"), ("ko", &ko, "이전 세션 복원")] {
            let hit = pak.iter().find(|(_, text)| norm(text) == needle);
            assert!(hit.is_none(), "{lang}: Chrome now has a menu string for it: {hit:?}");
        }
    }

    #[test]
    fn tab_number_items_are_named_in_both_languages() {
        assert_eq!(tab_number_title(0, true), "탭 1 선택");
        assert_eq!(tab_number_title(7, false), "Select Tab 8");
        assert_eq!(tab_number_title(8, true), "마지막 탭");
        assert_eq!(tab_number_title(8, false), "Last Tab");
    }

    /// 크롬처럼 본 키보드와 숫자 패드의 확대·축소·실제 크기 키가 모두 같은 명령에 맞는다. 글자는 미국·한국어 배열에서 ⌘와 함께 눌렀을 때의
    /// `charactersIgnoringModifiers`다(시프트는 글자에 들어가고, 숫자 패드 표시는 크롬이 수정 키에서 뺀다).
    #[test]
    fn every_zoom_key_including_the_keypad_reaches_its_chrome_command() {
        const KVK_ANSI_EQUAL: u16 = 0x18;
        const KVK_ANSI_MINUS: u16 = 0x1B;
        const KVK_ANSI_0: u16 = 0x1D;
        const KVK_ANSI_KEYPAD_PLUS: u16 = 0x45;
        const KVK_ANSI_KEYPAD_MINUS: u16 = 0x4E;
        const KVK_ANSI_KEYPAD_EQUALS: u16 = 0x51;
        const KVK_ANSI_KEYPAD_0: u16 = 0x52;
        for (what, key_code, chars, command) in [
            ("⌘=", KVK_ANSI_EQUAL, "=", idc::ZOOM_PLUS),
            ("⇧⌘= (⌘+)", KVK_ANSI_EQUAL, "+", idc::ZOOM_PLUS),
            ("⌘ keypad +", KVK_ANSI_KEYPAD_PLUS, "+", idc::ZOOM_PLUS),
            ("⌘ keypad =", KVK_ANSI_KEYPAD_EQUALS, "=", idc::ZOOM_PLUS),
            ("⌘-", KVK_ANSI_MINUS, "-", idc::ZOOM_MINUS),
            ("⌘ keypad -", KVK_ANSI_KEYPAD_MINUS, "-", idc::ZOOM_MINUS),
            ("⌘0", KVK_ANSI_0, "0", idc::ZOOM_NORMAL),
            ("⌘ keypad 0", KVK_ANSI_KEYPAD_0, "0", idc::ZOOM_NORMAL),
        ] {
            assert_eq!(zoom_command_for(chars), Some(command), "{what} (key code {key_code:#04x}, {chars:?})");
        }
    }

    /// 메뉴에 보이는 확대 단축키는 그대로(SYS-01 점검이 ⌘0·⌘=·⌘-를 본다), 숨긴 항목은 보이는 항목과 같은 명령의 다른 키일 뿐이고 키가 겹치지 않는다.
    #[test]
    fn zoom_alternates_are_hidden_aliases_of_visible_items() {
        let visible: Vec<(&str, isize)> = ZOOM_KEYS.iter().filter(|k| k.3).map(|k| (k.1, k.2)).collect();
        assert_eq!(visible, vec![("0", idc::ZOOM_NORMAL), ("=", idc::ZOOM_PLUS), ("-", idc::ZOOM_MINUS)]);
        for (name, key, command, shown) in ZOOM_KEYS {
            if !shown {
                assert!(ZOOM_KEYS.iter().any(|k| k.3 && k.2 == command && k.0 == name), "hidden {key:?} has no visible item for the same command");
            }
        }
        let keys: std::collections::HashSet<&str> = ZOOM_KEYS.iter().map(|k| k.1).collect();
        assert_eq!(keys.len(), ZOOM_KEYS.len(), "a key must not appear twice");
    }

    /// "TabRipple 설정…"은 ⌥⌘,: 크롬의 "설정…"(⌘,)과 수정 키가 달라 겹치지 않는다.
    #[test]
    fn tabripple_settings_has_option_command_comma() {
        assert_eq!(SETTINGS_KEY.0, ",");
        assert_eq!(mods(SETTINGS_KEY.1), NSEventModifierFlags::Command | NSEventModifierFlags::Option);
        assert_ne!(mods(SETTINGS_KEY.1), mods("c"), "must differ from Chrome's ⌘,");
    }

    #[test]
    fn dispatch_tags_do_not_collide_with_chrome_commands() {
        let tags = [
            ARCHIVE_TAG,
            PREVIOUS_TAB_TAG,
            SETTINGS_TAG,
            WIPE_TAG,
            DOCK_NEW_WINDOW_TAG,
            DOCK_NEW_INCOGNITO_TAG,
            RESTORE_PREVIOUS_TAG,
            REOPEN_TAG,
            KEEP_TAB_TAG,
            KEEP_SITE_TAG,
            DYNAMIC_TAG,
            DEVICES_TAG,
            SAVE_PAGE_TAG,
            ABOUT_TAG,
        ];
        for own in tags {
            assert!(own > 60_000, "{own}");
        }
        assert_eq!(tags.iter().collect::<std::collections::HashSet<_>>().len(), tags.len(), "own tags must be unique");
        assert!(WORKS_WITHOUT_WINDOW.contains(&idc::NEW_WINDOW));
    }

    /// 앱 언어가 영어면 TabRipple 메뉴 항목도 영어다(크롬 항목만 영어이고 보관함·직전 탭 항목이 한국어로 남던 것). 한국어면 지금 이름 그대로다.
    #[test]
    fn tabripple_menu_items_follow_the_app_language() {
        assert_eq!(tabripple_titles(false), ["Archive", "Switch to Previous Tab", "TabRipple Settings…", "Clear TabRipple Data…"]);
        assert_eq!(tabripple_titles(true), ["보관함", "직전 탭으로 전환", "TabRipple 설정…", "탭리플 데이터 지우기…"]);
    }

    /// 창이 하나도 없을 때도 크롬의 앱 컨트롤러가 새 창을 열어 실행하는 명령 가운데 메뉴에 있는 것은 모두 켜져 있다(`windows::can_run`).
    /// ⌘L(위치 열기)이 빠져 창이 없으면 아무것도 하지 않았다.
    #[test]
    fn menu_commands_chrome_runs_without_a_window_are_kept_enabled() {
        for idc in [
            idc::NEW_TAB,
            idc::NEW_WINDOW,
            idc::NEW_INCOGNITO_WINDOW,
            idc::FOCUS_LOCATION,
            idc::OPEN_FILE,
            idc::SHOW_HISTORY,
            idc::SHOW_DOWNLOADS,
            idc::SHOW_BOOKMARK_MANAGER,
            idc::OPTIONS,
            idc::CLEAR_BROWSING_DATA,
            idc::IMPORT_SETTINGS,
            idc::MANAGE_EXTENSIONS,
            idc::HELP_PAGE_VIA_MENU,
        ] {
            assert!(WORKS_WITHOUT_WINDOW.contains(&idc), "{idc}");
        }
    }
}
