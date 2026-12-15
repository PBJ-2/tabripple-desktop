//! 시험 전용: 이 앱이 자기 자신에게 "주소·문서를 열어 달라"는 Apple 이벤트를 보낸다(`TABRIPPLE_TEST_OPEN_FILE`, 시험 포트가 있을 때만).
//! **`test-switches` 기능으로 만든 빌드에만 있다.**
//!
//! 왜: 다른 프로세스가 Apple 이벤트를 보내려면 macOS 자동화(TCC) 동의가 필요해서(`AEDeterminePermissionToAutomateTarget`이 `errAEEventWouldRequireUserConsent`, -1744)
//! 사용자 화면에 동의 창이 뜰 수 있는 시험을 자동으로 돌릴 수 없다. 자기 프로세스에 보내는 이벤트는 동의가 필요 없고, 이벤트가 AppKit을 거쳐
//! `application:openURLs:`에 닿는 길(`mac.rs` → `openurl.rs`)은 밖에서 온 것과 같다(보내는 프로세스가 다를 뿐이다).
//!
//! 쓰는 법: 환경 변수 `TABRIPPLE_TEST_OPEN_FILE`이 가리키는 파일에 줄마다 `gurl <주소>`(주소 열기 이벤트), `odoc <경로> <경로>…`(문서 열기 이벤트 하나에 파일 목록),
//! `quit`(종료 이벤트: osascript `quit`와 같은 `aevt`/`quit`), `reopen`(독 아이콘 클릭이 보내는 `aevt`/`rapp`)를 적는다.
//! `chrome <번호>`는 Apple 이벤트가 아니라 크롬 명령(`IDC_*`)을 가장 앞의 일반 창에서 실행한다(예: 닫은 탭 다시 열기 `chrome 34028`).
//! `appcontroller`도 Apple 이벤트가 아니다: 크로미움이 메뉴 항목을 검사할 때처럼 `[AppController sharedController]`를 불러 앱 델리게이트 자리를 그것에 넘긴다(`delegate_relay.rs`).
//! - `TABRIPPLE_TEST_OPEN_ON_START=1`이면 메인 스레드의 실행 루프가 돌기 시작하자마자(앱 델리게이트가 걸린 직후, 첫 창이 뜨기 전·뜨는 중에) 파일의 줄을 모두 보낸다(켜지는 중에 온 주소).
//!   이벤트는 메인 스레드에서 보낸다: 다른 스레드에서 자기 프로세스로 보내면 AppKit의 처리기가 그 스레드에서 불려 `NSThread isMainThread` 단언으로 앱이 죽는다(실측).
//! - 그렇지 않으면 `SIGINFO`를 받을 때마다 파일을 읽어 보낸다(실행 중에 온 주소). 보낼 때마다 로그에 `test: sent apple event …`가 남는다.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static TRIGGER: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct AEDesc {
    descriptor_type: u32,
    data_handle: *mut c_void,
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn AECreateDesc(type_code: u32, data: *const c_void, size: isize, result: *mut AEDesc) -> i16;
    fn AECreateAppleEvent(class: u32, id: u32, target: *const AEDesc, return_id: i16, transaction_id: i32, result: *mut AEDesc) -> i16;
    fn AEPutParamPtr(event: *mut AEDesc, keyword: u32, type_code: u32, data: *const c_void, size: isize) -> i16;
    fn AEPutParamDesc(event: *mut AEDesc, keyword: u32, desc: *const AEDesc) -> i16;
    fn AECreateList(factoring: *const c_void, factored_size: isize, is_record: u8, result: *mut AEDesc) -> i16;
    fn AEPutPtr(list: *mut AEDesc, index: isize, type_code: u32, data: *const c_void, size: isize) -> i16;
    fn AESendMessage(event: *const AEDesc, reply: *mut AEDesc, send_mode: i32, timeout_ticks: isize) -> i32;
    fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
}

const fn code(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

const NO_REPLY: i32 = 1;
const AUTO_RETURN_ID: i16 = -1;
const ANY_TRANSACTION: i32 = 0;
const DEFAULT_TIMEOUT: isize = -1;

extern "C" fn on_signal(_sig: libc::c_int) {
    TRIGGER.store(true, Ordering::SeqCst);
}

/// 줄 하나가 뜻하는 이벤트: (이벤트 클래스, 이벤트 번호, 직접 객체로 넣을 항목들, 항목이 파일 주소인가).
fn parse(line: &str) -> Option<(u32, u32, Vec<String>, bool)> {
    let mut parts = line.trim().split_whitespace();
    match parts.next()? {
        "gurl" => Some((code(b"GURL"), code(b"GURL"), vec![parts.next()?.to_string()], false)),
        "odoc" => {
            let files: Vec<String> = parts.map(String::from).collect();
            (!files.is_empty()).then(|| (code(b"aevt"), code(b"odoc"), files, true))
        }
        // 종료 이벤트(osascript의 `tell application … to quit`와 같은 `aevt`/`quit`). 직접 객체가 없다
        "quit" => Some((code(b"aevt"), code(b"quit"), Vec::new(), false)),
        // 독 아이콘을 눌렀을 때 macOS가 보내는 "앱 다시 열기" 이벤트(`aevt`/`rapp`). 창이 없으면 새 창이 열려야 한다(`windows::reopen`)
        "reopen" => Some((code(b"aevt"), code(b"rapp"), Vec::new(), false)),
        _ => None,
    }
}

/// `chrome <번호>` 줄: 크롬 명령(`IDC_*`)을 가장 앞의 일반 창에서 실행한다. 앱이 뒤에 있어(가상 디스플레이 시험) 메뉴 항목이 꺼져 있어도 크롬 명령이 닿는지 보려는 것이다.
fn parse_chrome(line: &str) -> Option<i32> {
    let mut parts = line.split_whitespace();
    (parts.next()? == "chrome").then(|| parts.next()?.parse().ok()).flatten()
}

/// 이 프로세스에 이벤트 하나를 보낸다. 성공하면 Ok, 아니면 Apple 이벤트 오류 번호(이벤트를 만들지 못했으면 `i32::MIN`).
fn send_to_self(class: u32, id: u32, items: &[String], files: bool) -> Result<(), i32> {
    let pid = std::process::id() as i32;
    // SAFETY: 모든 AEDesc는 만든 뒤 해제한다. 넘기는 포인터는 호출 동안 살아 있다.
    unsafe {
        let mut target = AEDesc { descriptor_type: 0, data_handle: std::ptr::null_mut() };
        let e = AECreateDesc(code(b"kpid"), &pid as *const i32 as *const c_void, 4, &mut target);
        if e != 0 {
            return Err(i32::from(e));
        }
        let mut event = AEDesc { descriptor_type: 0, data_handle: std::ptr::null_mut() };
        let e = AECreateAppleEvent(class, id, &target, AUTO_RETURN_ID, ANY_TRANSACTION, &mut event);
        AEDisposeDesc(&mut target);
        if e != 0 {
            return Err(i32::from(e));
        }
        let ok = if files {
            let mut list = AEDesc { descriptor_type: 0, data_handle: std::ptr::null_mut() };
            let mut ok = AECreateList(std::ptr::null(), 0, 0, &mut list) == 0;
            if ok {
                for path in items {
                    let url = format!("file://{path}");
                    ok &= AEPutPtr(&mut list, 0, code(b"furl"), url.as_ptr() as *const c_void, url.len() as isize) == 0;
                }
                ok &= AEPutParamDesc(&mut event, code(b"----"), &list) == 0;
                AEDisposeDesc(&mut list);
            }
            ok
        } else if items.is_empty() {
            true
        } else {
            let url = &items[0];
            AEPutParamPtr(&mut event, code(b"----"), code(b"utf8"), url.as_ptr() as *const c_void, url.len() as isize) == 0
        };
        let result = if ok { AESendMessage(&event, std::ptr::null_mut(), NO_REPLY, DEFAULT_TIMEOUT) } else { i32::MIN };
        AEDisposeDesc(&mut event);
        if result == 0 { Ok(()) } else { Err(result) }
    }
}

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

/// 메인 스레드의 실행 루프에서 `f`를 돌린다(루프가 돌기 시작하면). Apple 이벤트는 메인 스레드에서 보내야 한다: 다른 스레드에서 자기 프로세스로 보내면
/// AppKit의 처리기가 그 스레드에서 불려 `NSThread isMainThread` 단언에 걸려 앱이 죽는다(실측). 메인 큐는 앱 델리게이트가 걸린 뒤에 돌기 시작하므로
/// 켜지는 즉시 보내도 `application:openURLs:`가 델리게이트에 닿는다.
fn on_main(f: Box<dyn FnOnce() + Send>) {
    extern "C" fn run(ctx: *mut c_void) {
        // SAFETY: `on_main`이 `Box::into_raw`로 넘긴 상자다. 한 번만 불린다.
        let f: Box<Box<dyn FnOnce() + Send>> = unsafe { Box::from_raw(ctx as *mut Box<dyn FnOnce() + Send>) };
        f();
    }
    let ctx = Box::into_raw(Box::new(f)) as *mut c_void;
    // SAFETY: 메인 큐는 프로세스 수명 동안 있고 `run`은 `ctx`를 한 번 받는다.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, ctx, run) };
}

/// 파일의 줄을 모두 보낸다(줄마다 메인 스레드에서 차례로).
fn send_file(path: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        tabripple_core::trace::log("test: open file unreadable");
        return;
    };
    for line in text.lines() {
        if line.trim() == "appcontroller" {
            on_main(Box::new(|| {
                let delegate = crate::delegate_relay::summon_chrome_app_controller();
                tabripple_core::trace::log(format!("test: summoned Chromium's AppController; the app delegate is now {delegate}"));
            }));
            continue;
        }
        if let Some(command) = parse_chrome(line) {
            on_main(Box::new(move || {
                tabripple_core::trace::log(format!("test: running chrome command {command}"));
                crate::windows::dispatch(command as isize);
            }));
            continue;
        }
        let Some((class, id, items, files)) = parse(line) else { continue };
        let kind = line.split_whitespace().next().unwrap_or("").to_string();
        on_main(Box::new(move || match send_to_self(class, id, &items, files) {
            // -1712(시간 초과)는 문서 열기(`odoc`) 이벤트에서 나온다: AppKit의 처리기가 끝나기 전에 돌아오지만 이벤트는 처리된다(주소가 탭으로 열리는 것으로 확인). 다시 보내지 않는다
            Ok(()) | Err(-1712) => {
                tabripple_core::trace::log(format!("test: sent apple event {kind} ({} item(s))", items.len()));
                eprintln!("tabripple test: sent apple event {kind} ({} item(s))", items.len());
            }
            Err(e) => {
                tabripple_core::trace::log(format!("test: apple event {kind} failed with error {e}"));
                eprintln!("tabripple test: apple event {kind} failed with error {e}");
            }
        }));
    }
}

/// 앱이 만들어지고 CEF가 초기화되기 전에 한 번 부른다.
pub fn install(path: std::path::PathBuf, on_start: bool) {
    // SAFETY: 처리기는 원자 변수에 쓰기만 한다.
    unsafe { libc::signal(libc::SIGINFO, on_signal as *const () as libc::sighandler_t) };
    if on_start {
        send_file(&path);
    }
    std::thread::Builder::new()
        .name("self-open".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(20));
                if TRIGGER.swap(false, Ordering::SeqCst) {
                    send_file(&path);
                }
            }
        })
        .expect("self-open thread");
    tabripple_core::trace::log("test: self-open installed (SIGINFO sends the lines of the open file as Apple events)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_become_events() {
        assert_eq!(parse("gurl https://a.test/x"), Some((code(b"GURL"), code(b"GURL"), vec!["https://a.test/x".to_string()], false)));
        assert_eq!(parse("odoc /tmp/a.html /tmp/b.html"), Some((code(b"aevt"), code(b"odoc"), vec!["/tmp/a.html".to_string(), "/tmp/b.html".to_string()], true)));
        assert_eq!(parse("odoc"), None);
        assert_eq!(parse("quit"), Some((code(b"aevt"), code(b"quit"), Vec::new(), false)));
        assert_eq!(parse("reopen"), Some((code(b"aevt"), code(b"rapp"), Vec::new(), false)));
        assert_eq!(parse("nope x"), None);
        assert_eq!(parse_chrome("chrome 34028"), Some(34028));
        assert_eq!(parse_chrome("chrome"), None);
        assert_eq!(parse_chrome("quit"), None);
        assert_eq!(parse(""), None);
    }
}
