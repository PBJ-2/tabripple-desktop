//! 메뉴 막대에서 열 때마다 내용을 채우는 메뉴: 북마크 메뉴의 북마크 목록, 방문 기록 메뉴의 최근에 닫은 탭·최근 방문, 파일 ▸ 공유의 macOS 공유 항목.
//! 크롬의 `BookmarkMenuBridge`·`HistoryMenuBridge`·`ShareMenuController`가 하는 일이다(그것들은 크롬의 앱 델리게이트가 만드는데, CEF에서는 만들어지지 않는다).
//!
//! - 받는 곳: 이 파일의 `MenuFeeds` 객체가 세 메뉴의 델리게이트이고, 채운 항목의 받는 곳(target)이다. 앱 델리게이트를 거치지 않으므로
//!   크로미움의 `AppController`가 앱 델리게이트 자리를 차지해도 그대로 된다.
//! - 채운 항목은 모두 `menu::DYNAMIC_TAG` 태그를 달아, 다시 채울 때 그것만 지운다(정해진 항목은 그대로).
//! - 단축키 검사: AppKit은 단축키를 찾을 때도 델리게이트의 `menuNeedsUpdate:`를 부른다. ⌘·⌃ 키 누름 중에는 채우지 않는다(정해진 항목의 단축키는 그대로 찾힌다).
//! - 북마크: 프로필의 `Bookmarks` 파일을 읽는다(`menudata.rs`). 파일의 수정 시각·크기가 같으면 다시 만들지 않는다.
//!   누르면 크롬처럼 지금 탭에 열고, ⌘는 새 뒤쪽 탭, ⌘⇧는 새 앞쪽 탭, ⇧는 새 창에 연다. 북마클릿(`javascript:`)은 늘 지금 탭에서 돈다.
//!   새 탭은 키 창에서 크롬의 "새 탭" 명령으로, 새 창은 그 창 프로필의 "새 창"·"새 시크릿 창" 명령으로 만들어 그 창의 프로필에 열린다(시크릿 창에서 누르면 시크릿).
//!   키 창이 브라우저 창이 아닐 때만 일반 프로필로 연다.
//! - 방문 기록: 번들 확장에 묻는다(비동기). 메뉴를 열면 먼저 지난번 내용으로 채우고, 답이 오면 그 자리에서 고쳐 채운다(열려 있으면 열린 채로 바뀐다).
//!   최근에 닫은 항목을 누르면 크롬처럼 `chrome.sessions.restore`로 되살린다(창은 탭 순서·뒤로 가기 기록까지). 최근 방문은 북마크처럼 연다.
//!   둘 다 일반 프로필의 기록이라, 크롬처럼 시크릿 창이 키 창이면 넣지 않는다.
//! - 공유: 키 창의 활성 탭 주소(동결 탭이면 원래 주소)와 제목을 `NSSharingService`로 보낸다(AirDrop, 메시지, 메일, 메모 …). "링크 복사"는 주소를 클립보드에 둔다.
//!   웹 주소(http·https)가 아니거나 시크릿 탭이면 꺼진다.
use crate::handler::Handler;
use crate::menu::{self, DYNAMIC_TAG};
use crate::menudata::{self, Bookmark, Closed, ClosedTab, Disposition, HistoryMenu, OpenRoute, Placement};
use cef::*;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, class, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSEventModifierFlags, NSMenu, NSMenuDelegate, NSMenuItem, NSMenuItemValidation, NSSharingContentScope, NSSharingService,
    NSSharingServiceDelegate, NSWindow,
};
use objc2_foundation::{NSArray, NSString, NSURL};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};

/// 방문 기록 메뉴에 넣는 개수(크롬 `HistoryMenuBridge`와 같다).
const MAX_CLOSED: usize = 10;
const MAX_VISITED: usize = 15;

#[derive(Default)]
pub struct FeedsIvars {
    bookmarks: RefCell<Option<Retained<NSMenu>>>,
    history: RefCell<Option<Retained<NSMenu>>>,
    share: RefCell<Option<Retained<NSMenu>>>,
    /// 마지막으로 북마크 메뉴를 만든 `Bookmarks` 파일의 (경로, 수정 시각, 크기). 같으면 다시 만들지 않는다(키 창의 프로필이 바뀌면 경로가 다르다).
    bookmarks_stamp: RefCell<Option<(std::path::PathBuf, std::time::SystemTime, u64)>>,
    /// 확장이 마지막으로 알려 준 방문 기록 메뉴 내용.
    history_data: RefCell<Option<HistoryMenu>>,
    history_open: Cell<bool>,
    /// 방문 기록 메뉴를 연 때 키 창이 시크릿 창이었다: 최근에 닫은 탭·최근 방문을 넣지 않는다(`menudata::shows_recent_history`).
    history_hidden: Cell<bool>,
}

define_class! {
    /// 북마크·방문 기록·공유 메뉴의 델리게이트이자, 채운 항목의 받는 곳.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = FeedsIvars]
    pub struct MenuFeeds;

    impl MenuFeeds {
        /// 북마크·최근 방문 항목: 눌렀을 때의 수식 키에 따라 지금 탭·새 탭·새 창에 연다.
        #[unsafe(method(openMenuURL:))]
        fn open_menu_url(&self, sender: Option<&NSMenuItem>) {
            let Some(url) = sender.and_then(represented_string) else { return };
            let (command, shift) = current_modifiers(self.mtm());
            open_url(url, menudata::disposition(command, shift));
        }

        /// 최근에 닫은 탭·창(또는 닫은 창의 탭 하나)을 되살린다.
        #[unsafe(method(restoreClosed:))]
        fn restore_closed(&self, sender: Option<&NSMenuItem>) {
            let Some(id) = sender.and_then(represented_string) else { return };
            let Some(controller) = crate::engine::controller().cloned() else { return };
            crate::engine::spawn(async move {
                if !controller.restore_closed(&id).await {
                    tabripple_core::trace::log("history menu: the closed entry could not be restored");
                }
            });
        }

        /// 공유 ▸ 링크 복사: 활성 탭의 주소를 클립보드에 둔다.
        #[unsafe(method(copyLink:))]
        fn copy_link(&self, _sender: Option<&NSMenuItem>) {
            if let Some((url, _)) = share_target() {
                copy_url_to_pasteboard(&url);
            }
        }

        /// 공유 ▸ (AirDrop, 메시지, 메일 …): 항목에 달아 둔 공유 서비스로 활성 탭의 주소를 보낸다. 제목은 메일 제목 등에 쓰인다.
        #[unsafe(method(shareWithService:))]
        fn share_with_service(&self, sender: Option<&NSMenuItem>) {
            let Some(service) = sender.and_then(|s| s.representedObject()).and_then(|o| o.downcast::<NSSharingService>().ok()) else { return };
            let Some((url, title)) = share_target() else { return };
            let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(&url)) else { return };
            service.setSubject(Some(&NSString::from_str(&title)));
            service.setDelegate(Some(ProtocolObject::from_ref(self)));
            let items = NSArray::from_retained_slice(&[Retained::into_super(Retained::into_super(ns_url))]);
            // SAFETY: 항목은 `NSPasteboardWriting`을 따르는 NSURL이다.
            unsafe { service.performWithItems(&items) };
        }
    }

    unsafe impl NSObjectProtocol for MenuFeeds {}

    unsafe impl NSMenuDelegate for MenuFeeds {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            // 단축키를 찾느라 부른 것이면 채우지 않는다(⌘·⌃ 키마다 파일을 읽고 확장에 묻지 않게)
            if finding_key_equivalent(self.mtm()) {
                return;
            }
            let is = |slot: &RefCell<Option<Retained<NSMenu>>>| slot.borrow().as_deref().is_some_and(|m| std::ptr::eq(m, menu));
            if is(&self.ivars().bookmarks) {
                self.fill_bookmarks(menu);
            } else if is(&self.ivars().history) {
                let hidden = !menudata::shows_recent_history(key_window_private());
                self.ivars().history_hidden.set(hidden);
                self.fill_history(menu);
                if !hidden {
                    request_history_refresh();
                }
            } else if is(&self.ivars().share) {
                self.fill_share(menu);
            }
        }

        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, menu: &NSMenu) {
            if self.ivars().history.borrow().as_deref().is_some_and(|m| std::ptr::eq(m, menu)) {
                self.ivars().history_open.set(true);
            }
        }

        #[unsafe(method(menuDidClose:))]
        fn menu_did_close(&self, menu: &NSMenu) {
            if self.ivars().history.borrow().as_deref().is_some_and(|m| std::ptr::eq(m, menu)) {
                self.ivars().history_open.set(false);
            }
        }
    }

    unsafe impl NSMenuItemValidation for MenuFeeds {
        /// 채운 항목이 켜져 있는가: 공유 항목은 공유할 탭이 있을 때만, 나머지는 늘.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> Bool {
            let action = item.action();
            if action == Some(sel!(copyLink:)) || action == Some(sel!(shareWithService:)) {
                return Bool::new(share_target().is_some());
            }
            Bool::YES
        }
    }

    unsafe impl NSSharingServiceDelegate for MenuFeeds {
        /// 공유 창(AirDrop 등)을 띄울 창: 키 창.
        #[unsafe(method_id(sharingService:sourceWindowForShareItems:sharingContentScope:))]
        unsafe fn source_window(&self, _service: &NSSharingService, _items: &NSArray, _scope: NonNull<NSSharingContentScope>) -> Option<Retained<NSWindow>> {
            NSApplication::sharedApplication(self.mtm()).keyWindow()
        }
    }
}

impl MenuFeeds {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(FeedsIvars::default());
        // SAFETY: NSObject의 기본 init.
        unsafe { msg_send![super(this), init] }
    }

    /// 채운 항목을 모두 지운다.
    fn clear(menu: &NSMenu) {
        for i in (0..menu.numberOfItems()).rev() {
            if menu.itemAtIndex(i).is_some_and(|item| item.tag() == DYNAMIC_TAG) {
                menu.removeItemAtIndex(i);
            }
        }
    }

    fn item(&self, title: &str, action: Option<Sel>, represented: Option<&str>, tip: Option<&str>) -> Retained<NSMenuItem> {
        let mtm = self.mtm();
        // SAFETY: `action`은 이 객체가 구현한 셀렉터이거나 없음(꺼진 머리글)이다.
        let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &NSString::from_str(title), action, &NSString::from_str("")) };
        item.setTag(DYNAMIC_TAG);
        if action.is_some() {
            let target: &AnyObject = self;
            // SAFETY: 받는 곳은 앱이 끝날 때까지 살아 있는 이 객체다(`FEEDS`).
            unsafe { item.setTarget(Some(target)) };
        }
        if let Some(r) = represented {
            let s = NSString::from_str(r);
            let obj: &AnyObject = &s;
            // SAFETY: 문자열 객체를 달아 둘 뿐이다.
            unsafe { item.setRepresentedObject(Some(obj)) };
        }
        if let Some(t) = tip {
            item.setToolTip(Some(&NSString::from_str(t)));
        }
        item
    }

    fn separator(&self) -> Retained<NSMenuItem> {
        let sep = NSMenuItem::separatorItem(self.mtm());
        sep.setTag(DYNAMIC_TAG);
        sep
    }

    fn submenu_item(&self, title: &str, items: Vec<Retained<NSMenuItem>>) -> Retained<NSMenuItem> {
        let mtm = self.mtm();
        let sub = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title));
        for i in &items {
            sub.addItem(i);
        }
        let item = self.item(title, None, None, None);
        item.setSubmenu(Some(&sub));
        item
    }

    // ---- 북마크 ----

    fn bookmark_items(&self, nodes: &[Bookmark]) -> Vec<Retained<NSMenuItem>> {
        if nodes.is_empty() {
            // 크롬처럼 빈 폴더에는 꺼진 "(비어 있음)" 항목 하나
            return vec![self.item(&menu::label(menu::s::EMPTY), None, None, None)];
        }
        nodes
            .iter()
            .map(|n| match n {
                Bookmark::Url { title, url } => self.item(&menudata::menu_title(title, url), Some(sel!(openMenuURL:)), Some(url), Some(url)),
                Bookmark::Folder { title, children } => self.submenu_item(&menudata::menu_title(title, ""), self.bookmark_items(children)),
            })
            .collect()
    }

    fn fill_bookmarks(&self, menu: &NSMenu) {
        let Some(root) = crate::exitmark::profile() else { return };
        // 키 창의 프로필의 북마크(시크릿 창·브라우저 창이 아니면 기본 프로필의 것)
        let profile = crate::devtools::key_window_browser().and_then(|b| crate::profiles::profile_of_browser(&b));
        let path = menudata::bookmarks_file(root, profile.as_deref());
        let stamp = std::fs::metadata(&path).ok().and_then(|m| Some((path.clone(), m.modified().ok()?, m.len())));
        if stamp.is_some() && *self.ivars().bookmarks_stamp.borrow() == stamp {
            return;
        }
        Self::clear(menu);
        *self.ivars().bookmarks_stamp.borrow_mut() = stamp;
        let Some(roots) = std::fs::read_to_string(&path).ok().and_then(|t| menudata::parse_bookmarks(&t)) else { return };
        let mut items = Vec::new();
        if !roots.bar.is_empty() {
            items.push(self.separator());
            items.extend(self.bookmark_items(&roots.bar));
        }
        let mut folders = Vec::new();
        if !roots.other.is_empty() {
            folders.push(self.submenu_item(&menu::label(menu::s::OTHER_BOOKMARKS), self.bookmark_items(&roots.other)));
        }
        if !roots.mobile.is_empty() {
            folders.push(self.submenu_item(&menu::label(menu::s::MOBILE_BOOKMARKS), self.bookmark_items(&roots.mobile)));
        }
        if !folders.is_empty() {
            items.push(self.separator());
            items.extend(folders);
        }
        for i in &items {
            menu.addItem(i);
        }
    }

    // ---- 방문 기록 ----

    fn closed_tab_item(&self, t: &ClosedTab) -> Retained<NSMenuItem> {
        self.item(&menudata::menu_title(&t.title, &t.url), Some(sel!(restoreClosed:)), Some(&t.id), Some(&t.url))
    }

    /// 방문 기록 메뉴의 채우는 부분: "방문 기록 전체 보기" 앞에 최근에 닫은 탭, 최근 방문을 머리글과 함께 넣는다(비었으면 그 부분은 없다).
    /// 시크릿 창이 키 창이면 둘 다 넣지 않는다(일반 프로필의 기록이다, 크롬과 같다).
    fn fill_history(&self, menu: &NSMenu) {
        Self::clear(menu);
        if self.ivars().history_hidden.get() {
            return;
        }
        let data = self.ivars().history_data.borrow();
        let Some(data) = data.as_ref() else { return };
        let mut items = Vec::new();
        if !data.closed.is_empty() {
            items.push(self.item(&menu::label(menu::s::RECENTLY_CLOSED), None, None, None));
            for c in &data.closed {
                items.push(match c {
                    Closed::Tab(t) => self.closed_tab_item(t),
                    Closed::Window { id, tabs } => {
                        let mut sub = vec![self.item(&menu::label(menu::s::RESTORE_WINDOW), Some(sel!(restoreClosed:)), Some(id), None), self.separator()];
                        sub.extend(tabs.iter().map(|t| self.closed_tab_item(t)));
                        self.submenu_item(&menudata::plural(&menu::label(menu::s::TABS_COUNT), tabs.len()), sub)
                    }
                });
            }
            items.push(self.separator());
        }
        if !data.visited.is_empty() {
            items.push(self.item(&menu::label(menu::s::RECENTLY_VISITED), None, None, None));
            for (title, url) in &data.visited {
                items.push(self.item(&menudata::menu_title(title, url), Some(sel!(openMenuURL:)), Some(url), Some(url)));
            }
            items.push(self.separator());
        }
        // "방문 기록 전체 보기" 바로 앞(없으면 끝)
        let anchor = menu.indexOfItemWithTag(menu::idc::SHOW_HISTORY);
        let mut at = if anchor < 0 { menu.numberOfItems() } else { anchor };
        for i in &items {
            menu.insertItem_atIndex(i, at);
            at += 1;
        }
    }

    /// 확장이 새 내용을 알려 왔다(UI 스레드): 기억하고 메뉴를 고쳐 채운다. 메뉴가 열려 있으면 열린 채로 바뀐다.
    fn apply_history(&self, data: HistoryMenu) {
        if self.ivars().history_data.borrow().as_ref() == Some(&data) {
            return;
        }
        *self.ivars().history_data.borrow_mut() = Some(data);
        let menu = self.ivars().history.borrow().clone();
        if let Some(menu) = menu {
            self.fill_history(&menu);
            if self.ivars().history_open.get() {
                menu.update();
            }
        }
    }

    // ---- 공유 ----

    fn fill_share(&self, menu: &NSMenu) {
        Self::clear(menu);
        let mut items = vec![self.item(&menu::label(menu::s::COPY_LINK), Some(sel!(copyLink:)), None, None), self.separator()];
        // 어떤 서비스가 있는지만 알면 되므로 크롬처럼 보기 주소로 묻는다(실제 주소는 누를 때 넣는다)
        let services = NSURL::URLWithString(&NSString::from_str("https://example.com/")).map(|u| {
            let probe = NSArray::from_retained_slice(&[Retained::into_super(Retained::into_super(u))]);
            // SAFETY: 항목은 NSURL이다. 이 API는 macOS 13에서 낡은 것으로 표시됐지만 크롬도 같은 방식으로 메뉴를 만든다.
            #[allow(deprecated)]
            unsafe {
                NSSharingService::sharingServicesForItems(&probe)
            }
        });
        // 사파리 읽기 목록은 크롬처럼 뺀다(다른 브라우저의 목록이다). 서비스는 이름을 내보이지 않아 같은 이름의 서비스와 제목으로 견준다
        // SAFETY: AppKit이 내보내는 상수 이름이다.
        let reading_list = NSSharingService::sharingServiceNamed(unsafe { objc2_app_kit::NSSharingServiceNameAddToSafariReadingList }).map(|s| s.title());
        for service in services.iter().flat_map(|s| s.iter()) {
            if reading_list.as_ref().is_some_and(|t| *service.title() == **t) {
                continue;
            }
            let item = self.item(&service.menuItemTitle().to_string(), Some(sel!(shareWithService:)), None, None);
            item.setImage(Some(&service.image()));
            let obj: &AnyObject = &service;
            // SAFETY: 누를 때 꺼내 쓸 서비스 객체를 달아 둔다.
            unsafe { item.setRepresentedObject(Some(obj)) };
            items.push(item);
        }
        for i in &items {
            menu.addItem(i);
        }
    }
}

thread_local! {
    /// 메뉴의 델리게이트는 약한 참조라 앱이 끝날 때까지 여기서 쥔다(메인 스레드).
    static FEEDS: RefCell<Option<Retained<MenuFeeds>>> = const { RefCell::new(None) };
}

/// 메뉴 막대를 만들 때(메인 스레드) 세 메뉴를 넘긴다: 북마크, 방문 기록, 파일 ▸ 공유.
pub fn attach(mtm: MainThreadMarker, bookmarks: &NSMenu, history: &NSMenu, share: &NSMenu) {
    let feeds = MenuFeeds::new(mtm);
    for m in [bookmarks, history, share] {
        m.setDelegate(Some(ProtocolObject::from_ref(&*feeds)));
    }
    *feeds.ivars().bookmarks.borrow_mut() = Some(bookmarks.retain());
    *feeds.ivars().history.borrow_mut() = Some(history.retain());
    *feeds.ivars().share.borrow_mut() = Some(share.retain());
    FEEDS.with(|f| *f.borrow_mut() = Some(feeds));
}

fn represented_string(item: &NSMenuItem) -> Option<String> {
    item.representedObject()?.downcast::<NSString>().ok().map(|s| s.to_string())
}

/// 지금 처리 중인 이벤트의 ⌘·⇧ 키(메뉴 항목을 누른 그 순간).
fn current_modifiers(mtm: MainThreadMarker) -> (bool, bool) {
    let flags = NSApplication::sharedApplication(mtm).currentEvent().map(|e| e.modifierFlags()).unwrap_or(NSEventModifierFlags::empty());
    (flags.contains(NSEventModifierFlags::Command), flags.contains(NSEventModifierFlags::Shift))
}

/// AppKit이 단축키를 찾느라 메뉴를 살피는 중인가: 지금 이벤트가 ⌘나 ⌃와 함께 누른 키다.
fn finding_key_equivalent(mtm: MainThreadMarker) -> bool {
    const KEY_DOWN: usize = 10;
    let Some(e) = NSApplication::sharedApplication(mtm).currentEvent() else { return false };
    let kind: usize = unsafe { msg_send![&*e, type] };
    kind == KEY_DOWN && e.modifierFlags().intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control)
}

// ---- 열기 ----

/// 대상 id가 `target`인 탭의 브라우저(UI 스레드). 핸들러 잠금은 이 함수 안에서 풀린다.
fn browser_of_target(target: &str) -> Option<Browser> {
    Handler::instance()?.lock().ok()?.browser_of_target(target)
}

/// 북마크·최근 방문을 크롬의 메뉴처럼 연다(UI 스레드): 키 창이 브라우저 창이면 그 창이 고른 탭에, 또는 그 창에서 크롬의 "새 탭" 명령으로 만든 탭에 연다.
/// 그래서 시크릿 창에서 누르면 시크릿으로 열리고(일반 프로필의 방문 기록에 남지 않는다), ⌘는 뒤쪽 탭, ⇧는 같은 프로필의 새 창이 된다.
/// 브라우저 전체의 탭 만들기(`Target.createTarget`)는 크로미움이 마지막에 쓴 일반 프로필에 늘 앞 탭으로 만들므로(`ChromeDevToolsManagerDelegate::CreateNewTarget`)
/// 키 창이 브라우저 창이 아닐 때만 쓴다(크롬도 창 없이 메뉴를 누르면 일반 프로필로 연다).
/// 키 창이 팝업·개발자 도구·에이전트 작업공간 창이면 그 창에서 "새 탭"을 실행하지 않는다: 크롬은 그때 같은 프로필의 탭 창을 보이는지 따지지 않고 찾아
/// 숨은 작업공간 창에 열 수 있다. 같은 프로필(같은 크롬 프로필)의 가장 앞의 사용자 창에, 없으면 같은 프로필의 새 창에 연다(`Placement::FrontWindow`).
fn open_url(url: String, disposition: Disposition) {
    use crate::devtools::{self, Selected};
    // (명령을 내릴 창의 브라우저, 지금 탭, 그 탭이 크롬이 알려 준 고른 탭인가, 개발자 도구 창인가)
    let (window, tab, sure, tools) = match devtools::key_window_selected() {
        Selected::Browser(b) => (Some(b.clone()), Some(b), true, false),
        // 고른 탭을 크롬에게 물을 수 없었다: 지금 탭에 불러오기는 예전처럼 `active` 표시로 고른 탭에 한다(뒤쪽 탭에서 그 탭을 다시 고르지는 않는다)
        Selected::Unknown => (devtools::key_window_browser(), devtools::key_window_tab_now().and_then(|t| browser_of_target(&t)), false, false),
        // 개발자 도구 창: 불러올 탭은 없지만 새 탭은 그 창의 프로필로 연다(같은 프로필의 사용자 창, `Placement::FrontWindow`)
        Selected::Tools => (devtools::key_window_browser(), None, false, true),
        Selected::NoWindow => (None, None, false, false),
    };
    let frame = tab.as_ref().and_then(|b| b.main_frame());
    let key = menudata::KeyWindow { window: window.is_some(), tab: frame.is_some() };
    match menudata::open_route(&url, disposition, key) {
        OpenRoute::Nothing => {}
        OpenRoute::CurrentTab => {
            if let Some(frame) = frame {
                frame.load_url(Some(&CefString::from(url.as_str())));
            }
        }
        OpenRoute::InWindow { new_window, reselect } => {
            let Some(window) = window else { return };
            let source = if reselect && sure { tab.map_or(0, |b| b.identifier()) } else { 0 };
            let normal = !tools && is_user_tab_window(&window);
            let profile = window_profile(&window);
            let placement = menudata::placement(new_window, normal, profile);
            if menudata::opens_behind_directly(reselect, placement, profile, crate::profiles::profile_of_browser(&window).is_some()) {
                // 키 창(가장 최근에 활성화된 기본 프로필 창)에 처음부터 뒤쪽 탭으로 만든다: 앞에 만들고 원래 탭을 다시 고르면 그 탭이 잠깐 초점을 잃는다
                return open_detached(url, false, true);
            }
            match placement {
                Placement::NewTab => create_in_window(window.identifier(), source, url, Make::Tab, 0),
                Placement::NewWindow { incognito } => create_in_window(window.identifier(), 0, url, Make::Window { incognito }, 0),
                Placement::FrontWindow { incognito } => match front_user_window(incognito, &window) {
                    Some(front) => {
                        // 뒤쪽 탭이면 그 창이 지금 고른 탭을 다시 고른다
                        let background = disposition == Disposition::NewBackgroundTab;
                        let source = if background { crate::devtools::selected_in_window_of(&front).map_or(0, |b| b.identifier()) } else { 0 };
                        create_in_window(front.identifier(), source, url, Make::Tab, 0);
                    }
                    // 같은 프로필의 사용자 창이 없다: 새 창으로 연다(키 창에서 실행해도 새 창 명령은 탭 창을 찾지 않는다)
                    None => create_in_window(window.identifier(), 0, url, Make::Window { incognito }, 0),
                },
                Placement::Nothing => tabripple_core::trace::log("menu: the key window is not a user tab window and its profile is not known yet; not opening"),
            }
        }
        OpenRoute::Detached { new_window, background } => open_detached(url, new_window, background),
    }
}

/// 키 창이 브라우저 창이 아닐 때: 일반 프로필에 연다. 기본 프로필의 사용자 창에서 연 뒤쪽 탭도 이 길로 그 창에 만든다(`menudata::opens_behind_directly`).
fn open_detached(url: String, new_window: bool, background: bool) {
    let Some(controller) = crate::engine::controller().cloned() else {
        // 컨트롤러 없이 도는 앱: 바깥에서 온 주소처럼 연다(웹·파일 주소만)
        crate::openurl::on_open(vec![url]);
        return;
    };
    crate::engine::spawn(async move {
        let r = if new_window { controller.open_in_new_window(&url).await } else { controller.open(&url, background).await };
        if r.is_err() {
            tabripple_core::trace::log("menu: could not open the address in a new tab or window");
        }
    });
}

/// 다른 새 탭 요청(에이전트, 바깥에서 온 주소)이 끝나기를 기다리며 다시 해 보는 횟수(200ms마다, 5초).
const CREATE_TRIES: u32 = 25;
/// 만든 탭의 브라우저·주 프레임이 나타나기를 기다리는 횟수(100ms마다, 2초).
const FINISH_TRIES: u32 = 20;

/// 메뉴가 창에서 만들 것: 그 창의 새 탭, 또는 같은 프로필의 새 창(`incognito`이면 시크릿).
#[derive(Debug, Clone, Copy)]
enum Make {
    Tab,
    Window { incognito: bool },
}

/// 번호가 `window`인 브라우저가 든 창에서 새 탭(`make`가 새 창이면 같은 프로필의 새 창)을 만들고, 만들어지면 `url`을 불러온다(`FinishMenuOpen`).
/// 다른 새 탭 요청이 진행 중이면 잠시 뒤 다시 한다.
fn create_in_window(window: i32, source: i32, url: String, make: Make, tries: u32) {
    let done: Box<dyn FnOnce(Result<String, String>) + Send> = Box::new(move |result| match result {
        Ok(target) => {
            post_task(ThreadId::UI, Some(&mut FinishMenuOpen::new(target, url, source, 0)));
        }
        Err(why) if why.starts_with(tabripple_agent::HOST_NOT_READY) && tries < CREATE_TRIES => {
            post_delayed_task(ThreadId::UI, Some(&mut RetryMenuOpen::new(window, source, url, make, tries + 1)), 200);
        }
        Err(why) => tabripple_core::trace::log(format!("menu: could not open a new tab or window from the key window: {why}")),
    });
    match make {
        Make::Tab => crate::handler::new_tab_in_window_of(window, done),
        Make::Window { incognito } => crate::handler::new_window_from(window, incognito, done),
    }
}

wrap_task! {
    struct RetryMenuOpen {
        window: i32,
        source: i32,
        url: String,
        make: Make,
        tries: u32,
    }

    impl Task {
        fn execute(&self) {
            create_in_window(self.window, self.source, self.url.clone(), self.make, self.tries);
        }
    }
}

// 메뉴가 만든 새 탭(새 창이면 그 창의 첫 탭, `target`)에 주소를 불러온다. `source`가 0이 아니면 불러온 뒤 그 탭을 다시 고른다(뒤쪽 탭).
wrap_task! {
    struct FinishMenuOpen {
        target: String,
        url: String,
        source: i32,
        tries: u32,
    }

    impl Task {
        fn execute(&self) {
            let tab = browser_of_target(&self.target);
            let Some((tab, frame)) = tab.and_then(|b| b.main_frame().map(|f| (b, f))) else {
                if self.tries < FINISH_TRIES {
                    let mut again = FinishMenuOpen::new(self.target.clone(), self.url.clone(), self.source, self.tries + 1);
                    post_delayed_task(ThreadId::UI, Some(&mut again), 100);
                } else {
                    tabripple_core::trace::log("menu: the new tab has no main frame");
                }
                return;
            };
            // `load_url`은 브라우저 프로세스가 이동한다(`openurl.rs`의 새 탭과 같다). 크롬처럼 새 탭 페이지로 뒤로 갈 곳은 남기지 않는다
            frame.load_url(Some(&CefString::from(self.url.as_str())));
            crate::openurl::forget_new_tab_page(&self.target);
            if self.source != 0 {
                // 크롬은 새 탭을 앞에 고른다: 원래 탭을 다시 고른다(CEF의 `SetFocus`는 크롬 스타일에서 그 탭을 창의 고른 탭으로 만든다).
                // 그 사이 사용자가 다른 탭을 골랐으면(새 탭이 더는 그 창의 고른 탭이 아니다) 그대로 둔다: 원래 탭으로 끌어오지 않는다
                let selected = crate::devtools::selected_in_window_of(&tab).map(|b| b.identifier());
                if !menudata::reselects_original(selected, tab.identifier()) {
                    tabripple_core::trace::log("menu: another tab was selected meanwhile; not reselecting the original tab");
                    return;
                }
                let source = Handler::instance().and_then(|h| h.lock().ok()?.browser(self.source));
                if let Some(host) = source.and_then(|b| b.host()) {
                    host.set_focus(1);
                }
            }
        }
    }
}

/// 브라우저 `b`가 든 창이 사용자의 탭 창인가(UI 스레드): 에이전트 작업공간 창(숨김·보임, `hidden_ws` 상태와 에이전트가 아는 작업공간 창 번호)이 아니고
/// 팝업 창도 아니다. 핸들러 잠금을 쥔 채 부르지 않는다(`is_popup_window`가 잠근다).
fn is_user_tab_window(b: &Browser) -> bool {
    let w = crate::handler::window_of(b);
    if !crate::hidden_ws::is_not_workspace(w) || crate::handler::is_popup_window(w.cast()) != Some(false) {
        return false;
    }
    let target = Handler::instance().and_then(|h| h.lock().ok()?.target_of(b.identifier()));
    let window_id = target.and_then(|t| crate::engine::controller()?.list_tabs().into_iter().find(|x| x.id == t).map(|x| x.window_id));
    !window_id.is_some_and(|w| crate::engine::agent_workspace_windows().contains(&w))
}

/// 브라우저 `like`와 같은 프로필(`incognito`)의 가장 최근에 쓴 사용자 탭 창에 든 브라우저(UI 스레드): 마지막으로 주 창이 된 창부터(`window_order`), 같은 창 안이나
/// 주 창이 된 적이 없는 창끼리는 탭 사용 순서로 보아 맨 앞의, 그 프로필의 사용자 탭이 든 창
/// (`openurl.rs`가 바깥 주소를 열 창을 고르는 것과 같은 기준에 프로필을 맞춘다). 에이전트 작업공간 창·팝업 창·어느 창인지 모르는 탭은 건너뛴다. 없으면 None.
/// 프로필은 일반·시크릿만이 아니라 크롬 프로필까지 같아야 한다(요청 문맥이 같은 브라우저 문맥이다): 둘째 프로필의 팝업에서 누른 북마크가 기본 프로필 창에 열리지 않는다.
fn front_user_window(incognito: bool, like: &Browser) -> Option<Browser> {
    let ctl = crate::engine::controller()?;
    let wanted = if incognito { menudata::WindowProfile::Incognito } else { menudata::WindowProfile::Regular };
    let context = like.host()?.request_context()?;
    let same_profile = |b: &Browser| b.host().and_then(|h| h.request_context()).is_some_and(|c| c.is_same(Some(&mut context.clone())) != 0);
    let browsers: Vec<(String, Browser)> = {
        let h = Handler::instance()?;
        let h = h.lock().ok()?;
        h.browsers().into_iter().filter_map(|b| Some((h.target_of(b.identifier())?, b))).collect()
    };
    let window_of: std::collections::HashMap<String, i64> = ctl.list_tabs().into_iter().map(|t| (t.id, t.window_id)).collect();
    let workspace = crate::engine::agent_workspace_windows();
    let browser = |id: &str| browsers.iter().find(|(t, _)| t == id).map(|(_, b)| b);
    let mru = ctl.mru();
    let order = crate::window_order::by_window(&mru, |id| browser(id).map_or(0, |b| crate::handler::window_of(b) as usize), &crate::window_order::recent());
    let id = order.into_iter().find(|id| {
        window_of.get(id.as_str()).is_some_and(|w| *w != 0 && !workspace.contains(w))
            && !crate::engine::is_agent_tab(id)
            && menudata::window_profile(ctl.tab_context(id), browser(id).and_then(crate::profiles::off_the_record)) == wanted
            && browser(id).is_some_and(|b| same_profile(b) && is_user_tab_window(b))
    })?;
    browser(id).cloned()
}

/// 브라우저 `window`가 든 창의 프로필(UI 스레드): 그 탭의 문맥 종류와 요청 문맥(디스크 프로필인가). 둘 다 모르면 `Unknown`. 한 창의 탭은 모두 같은 프로필이다.
fn window_profile(window: &Browser) -> menudata::WindowProfile {
    let target = Handler::instance().and_then(|h| h.lock().ok()?.target_of(window.identifier()));
    menudata::window_profile(target.and_then(|t| crate::engine::controller()?.tab_context(&t)), crate::profiles::off_the_record(window))
}

/// 키 창의 프로필이 기본 프로필이 아닌가(UI 스레드, `menudata::shows_recent_history`의 값): 브라우저 창이 아니면 None,
/// 그 창의 탭이 시크릿(기본 프로필이 아닌 문맥)이면 Some(Some(true)), 일반이면 Some(Some(false)), 모르면 Some(None). 한 창의 탭은 모두 같은 프로필이다.
/// 모르는 것: 그 탭의 대상 id를 아직 모른다, 컨트롤러가 아직 그 탭을 모른다(새 시크릿 창의 첫 탭일 수 있다), 그 탭의 문맥을 아직 모른다.
fn key_window_private() -> Option<Option<bool>> {
    let browser = crate::devtools::key_window_browser()?;
    let target = Handler::instance().and_then(|h| h.lock().ok()?.target_of(browser.identifier()));
    let privacy = target.and_then(|t| crate::engine::controller().map(|c| c.tab_privacy(&t)));
    Some(menudata::private_of(privacy))
}

// ---- 방문 기록 새로 묻기 ----

static HISTORY_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

wrap_task! {
    struct ApplyHistory {
        json: String,
    }

    impl Task {
        fn execute(&self) {
            let Some(data) = menudata::parse_history(&self.json) else { return };
            FEEDS.with(|f| {
                if let Some(feeds) = f.borrow().as_ref() {
                    feeds.apply_history(data);
                }
            });
        }
    }
}

/// 확장에 방문 기록 메뉴 내용을 묻는다(한 번에 하나). 답은 UI 스레드에서 메뉴에 넣는다.
fn request_history_refresh() {
    let Some(controller) = crate::engine::controller().cloned() else { return };
    if HISTORY_IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::engine::spawn(async move {
        let json = controller.history_menu(MAX_CLOSED, MAX_VISITED).await;
        HISTORY_IN_FLIGHT.store(false, Ordering::SeqCst);
        match json {
            Some(json) => {
                post_task(ThreadId::UI, Some(&mut ApplyHistory::new(json)));
            }
            None => tabripple_core::trace::log("history menu: the session bridge did not answer"),
        }
    });
}

// ---- 공유 ----

/// 공유할 탭: 키 창의 활성 탭의 (주소, 제목). 동결 탭이면 원래 주소. 웹 주소가 아니거나 시크릿 탭이면 None.
fn share_target() -> Option<(String, String)> {
    let target = crate::devtools::key_window_tab_now()?;
    let controller = crate::engine::controller()?;
    if controller.is_private_tab(&target) {
        return None;
    }
    let tab = controller.list_tabs().into_iter().find(|t| t.id == target)?;
    menudata::shareable(&tab.url).then_some((tab.url, tab.title))
}

/// 주소를 클립보드에 둔다(주소 형식과 글 형식 둘 다: 주소를 받는 앱과 글만 받는 앱 모두 붙여 넣을 수 있게).
pub(crate) fn copy_url_to_pasteboard(url: &str) {
    let text = NSString::from_str(url);
    // SAFETY: AppKit 클립보드의 표준 메시지만 메인 스레드에서 보낸다.
    unsafe {
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        let Some(pb) = pb.as_ref() else { return };
        let _: isize = msg_send![pb, clearContents];
        let item: Retained<AnyObject> = msg_send![class!(NSPasteboardItem), new];
        for kind in ["public.url", "public.utf8-plain-text"] {
            let _: Bool = msg_send![&*item, setString: &*text, forType: &*NSString::from_str(kind)];
        }
        let items = NSArray::from_retained_slice(&[item]);
        let _: Bool = msg_send![pb, writeObjects: &*items];
    }
}
