//! 키체인에서 데이터 암호화 키를 받지 못했을 때(허락 거부, 키체인 잠김): 앱은 그대로 쓸 수 있지만 이번 실행의 탭 복사본·세션·보관 목록은 디스크에 저장되지 않는다.
//! 예전에는 이 사실이 표준 오류의 경고 한 줄뿐이라 사용자는 다음 실행에 탭이 사라진 뒤에야 알았다. 지금은 세 가지를 한다.
//! - **보이는 표시**: 메뉴 막대에 "저장 안 됨" 항목(`NSStatusItem`)을 띄운다. CEF에는 크롬 정보 표시줄(infobar)을 만드는 길이 없고, 크롬 창의 제목은 크롬이 탭 제목으로 계속 덮어써서
//!   제목에 붙인 접미사가 남지 않는다. 메뉴 막대 항목은 어느 창이 앞에 있든 보이고, 눌러서 이유를 읽고 다시 시도할 수 있다.
//! - **다시 시도**: 키체인에서 키를 다시 받아 본다. 받으면 그동안 메모리에만 있던 것을 디스크의 옛 내용과 합쳐 쓰고, 지난 실행이 남긴 세션을 지금 탭과 합쳐 되살린다
//!   (`Controller::vault_unlocked`). 표시는 사라진다.
//! - **종료 전 경고**: 키가 없는 채로 끝내면 이번 세션이 저장되지 않는다고 한 번 묻는다(`quit.rs`가 `ask_before_quit`을 부른다).
use cef::*;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{ClassType, MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_foundation::NSString;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use tabripple_core::vault::{KeyBytes, KeyError, KeyProvider, Vault};

/// 키가 없는 채로 돌고 있다.
static DOWN: AtomicBool = AtomicBool::new(false);
/// 운영체제가 준 이유(사용자 데이터 없음).
static REASON: Mutex<String> = Mutex::new(String::new());
/// 지금 다시 시도하는 중이다(눌러서 두 번 시작하지 않는다).
static RETRYING: AtomicBool = AtomicBool::new(false);
/// 종료 전 경고에 "종료"로 답했다: 같은 종료 시도에서 다시 묻지 않는다.
static QUIT_AGREED: AtomicBool = AtomicBool::new(false);
static VAULT: OnceLock<Vault> = OnceLock::new();
/// 키는 받았는데 메모리에만 있는 복사본을 디스크로 옮기지 못해 지켜보는 중이다(한 번에 하나).
static COPIES_WATCH: AtomicBool = AtomicBool::new(false);
/// 복사본 옮기기를 다시 확인하는 간격(밀리초). 코어의 주기 작업도 같은 일을 다시 시도하고(`Controller::retry_copy_migration`), 여기서는 알림을 거둘 때를 본다.
const COPIES_POLL_MS: u64 = 3000;

/// 저장이 안 되고 있어 표시가 떠 있는가: 키를 못 받았거나, 키는 받았는데 복사본을 디스크로 옮기지 못했다.
pub fn unsaved() -> bool {
    DOWN.load(Ordering::SeqCst)
}

/// The key can already be readable while the final session merge is still pending.
pub fn retrying() -> bool {
    RETRYING.load(Ordering::SeqCst)
}

/// 키가 없어 세션이 디스크에 저장되지 않는가(종료 전 경고의 기준: 복사본만 옮기지 못한 경우에는 세션은 저장되므로 종료를 막지 않는다).
fn key_missing() -> bool {
    VAULT.get().is_some_and(|v| !v.persistent())
}

/// 키는 받았는데 복사본을 디스크로 옮기지 못한 채라면(디스크가 가득 찼다 등) 표시를 거두지 않고 띄운 채로 두며, 옮겨질 때까지 지켜본다. 아직 저장 안 됨이면 true.
fn hold_indicator_for_copies() -> bool {
    let Some(c) = crate::engine::controller() else { return false };
    let Some(why) = c.data_not_saved() else { return false };
    *REASON.lock().unwrap() = why.clone();
    if !DOWN.swap(true, Ordering::SeqCst) {
        tabripple_core::trace::log(format!("keychain: the key is available but copies are not on disk ({why}); the indicator is shown"));
    }
    post_ui(Show::new(()));
    watch_copies_until_saved();
    true
}

/// 컨트롤러가 준비된 뒤 한 번 부른다: 시작할 때 이미 복사본을 디스크에 남기지 못하는 상태(디스크의 복사본 색인을 읽지 못했다)면 표시를 띄운다.
pub fn watch_copies() {
    if VAULT.get().is_some_and(|v| v.persistent()) {
        hold_indicator_for_copies();
    }
}

/// 복사본이 모두 디스크에 남을 때까지 주기마다 옮겨 보고, 되면 표시를 거둔다.
fn watch_copies_until_saved() {
    if COPIES_WATCH.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::engine::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(COPIES_POLL_MS)).await;
            let Some(c) = crate::engine::controller().cloned() else { continue };
            let _ = c.retry_copy_migration().await;
            match c.data_not_saved() {
                None => {
                    DOWN.store(false, Ordering::SeqCst);
                    tabripple_core::trace::log("keychain: the copies are on disk now; the indicator is removed");
                    post_ui(Hide::new(()));
                    break;
                }
                Some(why) => *REASON.lock().unwrap() = why,
            }
        }
        COPIES_WATCH.store(false, Ordering::SeqCst);
    });
}

// ---- 시험용 키체인 흉내 ----

/// 처음 몇 번의 키 요청을 거부하는 키체인(시험 번들에서 시험 포트가 열린 실행만, `TABRIPPLE_TEST_KEYCHAIN_FAILS=<횟수>`).
struct Flaky {
    fails: usize,
    asked: AtomicUsize,
    key: [u8; 32],
}

impl KeyProvider for Flaky {
    fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
        if self.asked.fetch_add(1, Ordering::SeqCst) < self.fails {
            return Err(KeyError::new("keychain access denied (simulated)"));
        }
        Ok(tabripple_core::vault::key_from(&self.key))
    }
}

/// 시험이 요청한 키체인 거부 흉내. 릴리스 빌드와 시험 포트가 없는 실행에서는 늘 None.
fn simulated() -> Option<&'static Flaky> {
    static SIM: OnceLock<Option<Flaky>> = OnceLock::new();
    SIM.get_or_init(|| {
        // 시험 환경 변수 이름은 릴리스 실행 파일에 들어가면 안 된다(`build.sh`가 검사한다)
        #[cfg(feature = "test-switches")]
        {
            crate::testenv::test_port()?;
            let fails: usize = std::env::var("TABRIPPLE_TEST_KEYCHAIN_FAILS").ok()?.parse().ok()?;
            let key = crate::testenv::test_vault_key()?;
            return Some(Flaky { fails, asked: AtomicUsize::new(0), key });
        }
        #[cfg(not(feature = "test-switches"))]
        None
    })
    .as_ref()
}

/// 금고를 연다(`engine::open_vault`가 시험 흉내가 있을 때 부른다). 흉내가 없으면 None.
pub fn open_simulated() -> Option<Vault> {
    simulated().map(|s| Vault::open(s))
}

/// 키를 다시 받는다. 받아도 쓰기는 막아 둔다(`Vault::retry_held`): 옛 데이터를 읽고 합치는 일(`Controller::vault_unlocked`)이 끝난 뒤에야 연다.
fn retry_vault(vault: &Vault) -> bool {
    if let Some(s) = simulated() {
        return vault.retry_held(s);
    }
    #[cfg(target_os = "macos")]
    return vault.retry_held(&tabripple_core::keychain::MacKeychain);
    #[cfg(not(target_os = "macos"))]
    false
}

// ---- 글 ----

struct Texts {
    status: &'static str,
    tip: &'static str,
    retry: &'static str,
    close: &'static str,
    title: &'static str,
    body: &'static str,
    failed: &'static str,
    quit_title: &'static str,
    quit: &'static str,
    cancel: &'static str,
    /// 키는 있는데 마지막 세션을 디스크에 쓰지 못했을 때(디스크가 가득 찼다 등) 끝내기 전에 묻는 글(`ask_unwritten_before_quit`).
    unwritten_title: &'static str,
    unwritten_body: &'static str,
}

fn texts() -> Texts {
    if crate::mac::ui_locale().starts_with("ko") {
        Texts {
            status: "저장 안 됨",
            tip: "키체인에서 암호화 키를 가져오지 못해 탭과 세션이 저장되지 않습니다",
            retry: "다시 시도",
            close: "닫기",
            title: "탭과 세션이 저장되지 않습니다",
            body: "키체인에서 데이터 암호화 키를 가져오지 못해 이번 실행에서는 탭 사본, 세션, 보관함을 디스크에 저장하지 않습니다. 앱을 종료하면 지금 열린 탭은 다시 실행할 때 복원되지 않습니다.",
            failed: "키체인에서 암호화 키를 가져오지 못했습니다. 키체인 접근 허용 창이 뜨면 허용해 주세요.",
            quit_title: "이번 세션은 저장되지 않습니다",
            quit: "종료",
            cancel: "취소",
            unwritten_title: "세션을 저장하지 못했습니다",
            unwritten_body: "세션 파일을 디스크에 저장하지 못했습니다. 디스크 공간이 충분한지 확인한 뒤 다시 시도해 주세요. 지금 종료하면 최근에 변경된 탭이 다음에 실행할 때 복원되지 않을 수 있습니다.",
        }
    } else {
        Texts {
            status: "Not saving",
            tip: "The encryption key could not be read from the keychain, so tabs and the session are not saved",
            retry: "Try again",
            close: "Close",
            title: "Tabs and the session are not being saved",
            body: "The data encryption key could not be read from the keychain, so tab copies, the session and the archive are not written to disk during this run. If you quit now, the tabs that are open will not come back on the next launch.",
            failed: "The key could not be read from the keychain. If a keychain access prompt appears, allow it.",
            quit_title: "This session will not be saved",
            quit: "Quit",
            cancel: "Cancel",
            unwritten_title: "The session could not be saved",
            unwritten_body: "The session file could not be written to disk. Check that there is enough free disk space, then try again. If you quit now, recent changes to your tabs may not be restored on the next launch.",
        }
    }
}

// ---- 표시 ----

define_class! {
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct Target;

    impl Target {
        #[unsafe(method(keychainRetry:))]
        unsafe fn keychain_retry(&self, _sender: Option<&AnyObject>) {
            retry_now();
        }

        #[unsafe(method(keychainExplain:))]
        unsafe fn keychain_explain(&self, _sender: Option<&AnyObject>) {
            explain();
        }
    }

    unsafe impl NSObjectProtocol for Target {}
}

thread_local! {
    /// 메뉴 막대 항목과 그 목표 객체(메인 스레드에서만 만든다).
    static ITEM: std::cell::RefCell<Option<(Retained<AnyObject>, Retained<Target>)>> = const { std::cell::RefCell::new(None) };
}

/// 금고를 알린다: 키가 없으면 표시를 띄운다(어느 스레드에서 불러도 된다).
pub fn report(vault: &Vault) {
    let _ = VAULT.set(vault.clone());
    if vault.persistent() {
        return;
    }
    let reason = vault.unavailable().map(|e| e.to_string()).unwrap_or_default();
    *REASON.lock().unwrap() = reason.clone();
    DOWN.store(true, Ordering::SeqCst);
    tabripple_core::trace::log(format!("keychain: no data key ({reason}); the indicator is shown"));
    post_ui(Show::new(()));
    // 시험: 일정 시간 뒤 같은 다시 시도 경로를 자동으로 누른다(`TABRIPPLE_TEST_KEYCHAIN_RETRY_MS`)
    if let Some(ms) = test_retry_ms() {
        crate::engine::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            post_ui(RetryTask::new(()));
        });
    }
}

fn test_retry_ms() -> Option<u64> {
    #[cfg(feature = "test-switches")]
    {
        crate::testenv::test_port()?;
        return std::env::var("TABRIPPLE_TEST_KEYCHAIN_RETRY_MS").ok()?.parse().ok();
    }
    #[cfg(not(feature = "test-switches"))]
    None
}

fn post_ui(mut task: cef::Task) {
    cef::post_task(cef::ThreadId::UI, Some(&mut task));
}

cef::wrap_task! {
    struct Show {
        _m: (),
    }

    impl Task {
        fn execute(&self) {
            show();
        }
    }
}

cef::wrap_task! {
    struct Hide {
        _m: (),
    }

    impl Task {
        fn execute(&self) {
            hide();
        }
    }
}

cef::wrap_task! {
    struct RetryTask {
        _m: (),
    }

    impl Task {
        fn execute(&self) {
            retry_now();
        }
    }
}

/// 메뉴 막대에 "저장 안 됨" 항목을 만든다(메인 스레드).
fn show() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    if ITEM.with(|i| i.borrow().is_some()) || !unsaved() {
        return;
    }
    let t = texts();
    let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm), init] };
    // SAFETY: 모두 AppKit 공개 API이고 메인 스레드에서 부른다.
    unsafe {
        let bar: Retained<AnyObject> = msg_send![class!(NSStatusBar), systemStatusBar];
        let item: Retained<AnyObject> = msg_send![&bar, statusItemWithLength: -1.0f64];
        let button: Option<Retained<AnyObject>> = msg_send![&item, button];
        if let Some(button) = button {
            let _: () = msg_send![&button, setTitle: &*NSString::from_str(&format!("\u{26A0}\u{FE0E} {}", t.status))];
            let _: () = msg_send![&button, setToolTip: &*NSString::from_str(t.tip)];
        }
        let menu = objc2_app_kit::NSMenu::new(mtm);
        let add = |title: &str, action: objc2::runtime::Sel| {
            let mi = objc2_app_kit::NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &NSString::from_str(title), Some(action), &NSString::from_str(""));
            let _: () = msg_send![&mi, setTarget: &*target];
            menu.addItem(&mi);
        };
        add(t.title, sel!(keychainExplain:));
        add(t.retry, sel!(keychainRetry:));
        let _: () = msg_send![&item, setMenu: &*menu];
        ITEM.with(|i| *i.borrow_mut() = Some((item, target)));
    }
}

/// 표시를 없앤다(메인 스레드).
fn hide() {
    ITEM.with(|i| {
        if let Some((item, _)) = i.borrow_mut().take() {
            // SAFETY: 우리가 만든 상태 항목이다.
            unsafe {
                let bar: Retained<AnyObject> = msg_send![class!(NSStatusBar), systemStatusBar];
                let _: () = msg_send![&bar, removeStatusItem: &*item];
            }
        }
    });
}

/// 이유와 다시 시도를 알리는 창(메인 스레드).
fn explain() {
    let t = texts();
    let reason = REASON.lock().unwrap().clone();
    // SAFETY: AppKit 공개 API, 메인 스레드.
    unsafe {
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&alert, setMessageText: &*NSString::from_str(t.title)];
        let body = if reason.is_empty() { t.body.to_string() } else { format!("{}\n\n({reason})", t.body) };
        let _: () = msg_send![&alert, setInformativeText: &*NSString::from_str(&body)];
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(t.retry)];
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(t.close)];
        let response: isize = msg_send![&alert, runModal];
        if response == 1000 {
            retry_now();
        }
    }
}

/// 키체인에서 키를 다시 받아 본다. 받으면 합쳐 쓰고 표시를 없애고, 못 받으면 알린다.
fn retry_now() {
    let Some(vault) = VAULT.get().cloned() else { return };
    // Once quit owns the questions, only its own retry button may start an unlock.
    if crate::handler::quit_requested() || !unsaved() || RETRYING.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::engine::spawn(async move {
        if received(&vault).await {
            // 복사본을 디스크로 옮기지 못했다면 표시는 남는다(`hold_indicator_for_copies`)
            if !unsaved() {
                post_ui(Hide::new(()));
            }
        } else {
            tabripple_core::trace::log("keychain: retry failed; still not saving");
            if test_retry_ms().is_none() {
                post_ui(Failed::new(()));
            }
        }
        RETRYING.store(false, Ordering::SeqCst);
    });
}

/// 키를 다시 받아 본다. 받았으면 합쳐 쓰고 true. 이미 키가 있는데 복사본을 디스크로 옮기지 못한 채 남은 경우에는 옮기기만 다시 한다.
/// 복사본을 옮기지 못했다면 표시는 거두지 않는다(저장이 되고 있다고 알리면 안 된다).
async fn received(vault: &Vault) -> bool {
    let had_key = vault.persistent();
    let v = vault.clone();
    // 키체인 호출은 허락 창을 기다릴 수 있어 막히는 스레드에서 부른다
    let ok = tokio::task::spawn_blocking(move || retry_vault(&v)).await.unwrap_or(false);
    if ok {
        match crate::engine::controller() {
            Some(c) if had_key => {
                c.retry_copy_migration().await;
            }
            Some(c) => {
                let session_written = c.vault_unlocked().await;
                // Startup may have checked before the recovered backup became available.
                crate::crashprompt::offer();
                // 세션을 디스크에 실제로 썼다: 크로미움의 세션 파일은 이 실행의 탭을 가진 유일한 기록이 아니다(`exitmark::note_session_unsaved`).
                // 쓰기에 실패했다면(디스크가 가득 찼다 등) 표지를 남겨 다음 실행이 크로미움 세션을 치우지 않게 한다
                if session_written {
                    if let Some(profile) = crate::exitmark::profile() {
                        crate::exitmark::note_session_saved(profile);
                    }
                }
            }
            // 컨트롤러가 아직 없다: 합칠 것이 없으니 막아 둔 쓰기를 연다
            None => {
                vault.release_writes();
            }
        }
        // 에이전트 작업공간도 같은 순서로: 디스크의 옛 작업공간을 읽어 합친 뒤에야 저장을 시작한다(종료 중이면 되살리지 않고 마지막 저장만 한다)
        if !had_key {
            crate::engine::workspaces_unlocked().await;
        }
        if hold_indicator_for_copies() {
            tabripple_core::trace::log("keychain: the data key is available, but the tab copies could not be saved to disk yet; the indicator stays");
        } else {
            DOWN.store(false, Ordering::SeqCst);
            tabripple_core::trace::log("keychain: the data key was received on retry; the indicator is removed and saving has resumed");
        }
    }
    ok
}

cef::wrap_task! {
    struct Failed {
        _m: (),
    }

    impl Task {
        fn execute(&self) {
            let t = texts();
            // SAFETY: AppKit 공개 API, 메인 스레드.
            unsafe {
                let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
                let _: () = msg_send![&alert, setMessageText: &*NSString::from_str(t.title)];
                let _: () = msg_send![&alert, setInformativeText: &*NSString::from_str(t.failed)];
                let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(t.close)];
                let _: isize = msg_send![&alert, runModal];
            }
        }
    }
}

// ---- 종료 전 경고 ----

/// 지금 끝내면 `ask_before_quit`이 묻는가. 키가 없을 때만 묻는다: 키는 받았는데 복사본만 디스크로 옮기지 못한 경우는 세션이 저장되므로 종료를 막지 않는다.
/// 끝내기는 묻기 전에 덮어 둔 창을 걷는다(질문은 창에 붙은 시트로 뜬다, `quit.rs`).
pub fn asks_before_quit() -> bool {
    unsaved() && key_missing() && !QUIT_AGREED.load(Ordering::SeqCst)
}

/// 종료하려는데 키가 없어 이번 세션이 저장되지 않는다면 한 번 묻는다. 물었으면 true(답에 따라 `on_quit`이나 `on_stay`가 불린다), 물을 일이 없으면 false.
/// "종료"로 답한 뒤 같은 종료 시도에서 `on_quit`이 다시 이 함수를 지나도 다시 묻지 않는다. 취소하면 다음 종료 때 다시 묻는다.
pub fn ask_before_quit(on_quit: fn(), on_stay: fn()) -> bool {
    if !asks_before_quit() {
        return false;
    }
    let t = texts();
    tabripple_core::trace::log("quit: the session is not being saved (no data key); asking before quitting");
    show_quit_alert(t.quit_title, t.body, move |response: isize| match response {
        1001 => {
            QUIT_AGREED.store(true, Ordering::SeqCst);
            on_quit();
        }
        // 다시 시도: 키를 받으면 종료를 이어 가고(이제 저장된다), 못 받으면 종료를 취소한다
        1002 => retry_then(on_quit, on_stay),
        _ => on_stay(),
    });
    true
}

/// 마지막 세션을 디스크에 쓰지 못했다는 경고에 "종료"로 답했다: 같은 종료 시도에서 다시 묻지 않는다.
static UNWRITTEN_AGREED: AtomicBool = AtomicBool::new(false);

/// 키는 있는데 끝내기를 시작한 순간의 세션을 디스크에 쓰지 못했다(디스크가 가득 찼다 등, `Controller::session_write_failed`): 끝내기 전에 한 번 묻는다.
/// 부르는 쪽(`quit.rs`)이 먼저 한 번 다시 써 보고, 그래도 안 될 때만 부른다. 물었으면 true(답에 따라 `on_quit`이나 `on_stay`가 불린다), 물을 일이 없으면 false.
/// "다시 시도"는 `on_quit`을 다시 부른다: 끝내기가 다시 써 보고, 이번에도 안 되면 또 묻는다. "종료"로 답한 뒤 같은 종료 시도에서는 다시 묻지 않는다.
/// 다음 실행은 지난번에 디스크에 쓴 세션을 되살린다(이번 실행의 마지막 변경이 빠진다).
pub fn ask_unwritten_before_quit(on_quit: fn(), on_stay: fn()) -> bool {
    if UNWRITTEN_AGREED.load(Ordering::SeqCst) {
        return false;
    }
    let t = texts();
    tabripple_core::trace::log("quit: the final session could not be written to disk; asking before quitting");
    show_quit_alert(t.unwritten_title, t.unwritten_body, move |response: isize| match response {
        1001 => {
            UNWRITTEN_AGREED.store(true, Ordering::SeqCst);
            on_quit();
        }
        1002 => on_quit(),
        _ => on_stay(),
    });
    true
}

/// 끝내기 전 경고(취소·종료·다시 시도). 창에 붙은 시트로 띄우고, 붙을 창이 없으면 앱 모달로 띄운다. 답(`NSAlertFirstButtonReturn`부터 1000·1001·1002)을 `finish`에 넘긴다.
fn show_quit_alert(title: &str, body: &str, finish: impl Fn(isize) + 'static) {
    let t = texts();
    // SAFETY: CEF UI 스레드는 맥의 메인 스레드다. AppKit 공개 API만 쓴다.
    unsafe {
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&alert, setMessageText: &*NSString::from_str(title)];
        let _: () = msg_send![&alert, setInformativeText: &*NSString::from_str(body)];
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(t.cancel)];
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(t.quit)];
        let _: Option<Retained<AnyObject>> = msg_send![&alert, addButtonWithTitle: &*NSString::from_str(t.retry)];
        let app: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
        crate::hidden_ws::activate_app_for_user(&app);
        match crate::engine::approve::host_window(&app) {
            Some(window) => {
                let keep = alert.clone();
                let block = block2::RcBlock::new(move |response: isize| {
                    let _ = &keep;
                    finish(response);
                });
                let _: () = msg_send![&alert, beginSheetModalForWindow: &*window, completionHandler: &*block];
            }
            None => {
                let response: isize = msg_send![&alert, runModal];
                finish(response);
            }
        }
    }
}

/// 종료 경고에서 "다시 시도": 키를 받으면 `on_quit`(이번에는 저장된 채로 끝난다), 못 받으면 `on_stay`.
fn retry_then(on_quit: fn(), on_stay: fn()) {
    let Some(vault) = VAULT.get().cloned() else { return on_stay() };
    crate::engine::spawn(async move {
        if received(&vault).await {
            if !unsaved() {
                post_ui(Hide::new(()));
            }
            post_ui(Call::new(on_quit));
        } else {
            post_ui(Call::new(on_stay));
        }
    });
}

cef::wrap_task! {
    struct Call {
        f: fn(),
    }

    impl Task {
        fn execute(&self) {
            (self.f)();
        }
    }
}

/// 종료 시도가 취소됐다: 다음 종료 때 다시 묻는다.
pub fn reset_quit_answer() {
    QUIT_AGREED.store(false, Ordering::SeqCst);
    UNWRITTEN_AGREED.store(false, Ordering::SeqCst);
}

/// 세션을 쓰지 못했다는 경고에 이번 끝내기 시도에서 "종료"로 답했다.
pub fn unwritten_agreed() -> bool {
    UNWRITTEN_AGREED.load(Ordering::SeqCst)
}

/// 새 끝내기 시도가 시작됐다(`quit::start`): 세션을 쓰지 못했다는 경고에 앞서 한 답은 이번 시도에 쓰지 않는다(앞 시도가 취소된 뒤 다시 쓰지 못하면 다시 묻는다).
pub fn reset_unwritten_answer() {
    UNWRITTEN_AGREED.store(false, Ordering::SeqCst);
}
