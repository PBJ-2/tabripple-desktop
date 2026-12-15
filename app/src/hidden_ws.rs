//! AI 작업공간 창을 화면에 내놓지 않는 창별 정책(제품 코드).
//!
//! 시험 전용 `hidden.rs`는 앱 전체의 창을 투명하게 만든다. 여기서는 **창 하나하나**에 정책을 건다. 사용자 창에는 아무 일도 하지 않는다.
//!
//! 창은 세 상태다(`State`).
//! - `User`: 평소 창. 아무것도 바꾸지 않는다.
//! - `Hidden`: 작업공간 창. 첫 표시(order front) 전에 이 상태로 정하고, 투명도 0·마우스 무시·그림자 없음·창 메뉴·창 순환·Mission Control 제외·전체 화면 금지를 건다.
//!   key/main이 될 수 없고, 앱을 활성화하지 않는다. 창은 순서만 평소처럼 앞에 두므로 크로미움은 창이 보이는 것으로 알고 계속 그린다.
//! - `Shown`: 사용자가 표시기에서 고른 작업공간 창. 평소 창처럼 보이고 현재 Space에 나온다. 창을 닫는 모든 길(빨간 닫기 버튼 `performClose:`, 손쉬운 사용의 닫기 `close`,
//!   창 닫기 명령 Cmd+Shift+W)과 최소화는 창을 닫지 않고 다시 숨긴다. 앱을 끝낼 때와 탭이 하나도 남지 않은 창(작업공간을 끝냈다)은 그대로 닫힌다.
//!
//! - `Pending`: 첫 표시 때 창의 탭을 아직 읽지 못해 작업공간 창인지 정하지 못한 창. 정할 때까지(최대 0.5초) 투명하고 키 창이 되지 않는다(`defer_first_show`).
//! - `TakenOver`: 사용자가 조종권을 가져가 덮은 사용자 창 자리에 띄운 작업공간 창(`take_over_show`).
//! - `Popup`: 직접 조작 중에 그 작업공간의 탭이 연 창(로그인 팝업)과 그때 함께 보인 숨은 팝업. 평소 창처럼 보이고 닫으면 닫힌다. 조종권이 돌아가면 다시 숨는다.
//!
//! 어느 창이 작업공간 창인지는 창이 처음 표시되기 전에 정한다. 창을 잠깐 띄웠다가 숨기지 않는다.
//! - 에이전트가 새 창을 만들기 직전에 예약을 건다(`reserve`). 예약은 짐작할 수 없는 표지가 붙은 빈 주소를 주고, 에이전트는 그 주소로 창의 첫 탭을 만든다.
//!   첫 표시되는 최상위 창 가운데 그 주소의 탭이 든 창만 그 예약의 창이다(`claim`). 시각이나 크기로 짐작하지 않는다: 그 사이 사용자가 연 창(Cmd+N)은 표지가 없어 숨지 않는다.
//!   창이 어느 작업공간의 것인지는 창에 적어 둔다(`owner_of`). 예약은 창 만들기가 끝나면 거두고(`finish`), 창을 가져가지 못했으면 에이전트가 만든 탭을 닫는다.
//! - 부모 창이 `Hidden`인 창(시트, 말풍선, `<select>` 팝업 같은 자식 창)은 부모를 따른다.
//! - 작업공간의 탭이 `window.open`으로 연 팝업 창은 연 탭이 어느 작업공간의 탭인지 보고 정한다(`handler::workspace_of_new_window`).
//!   사용자 창에 연 에이전트 탭(작업공간 없음)이 연 팝업은 사용자에게 보인다. 사용자가 그 작업공간을 직접 조작하는 중이면 팝업도 보인다(`Popup`).
//!
//! 앱 활성화: 숨긴 창을 다루는 길에서 크로미움이 앱을 앞으로 가져오려 하면 잠깐(`SUPPRESS_MS`) 그 요청을 막는다. 사용자 창에서 온 요청은 그대로 지나간다.
//! 에이전트 명령이 실행 중이라는 것만으로는 막지 않고, 사용자가 답해야 하는 창(승인·종료 확인)의 활성화는 언제나 지나간다(`activate_app_for_user`).
//! 사용자가 앱에 직접 시킨 일(독 메뉴·메뉴의 새 창, 독 아이콘으로 다시 열기, 다른 앱이 보낸 주소 열기)의 활성화도 언제나 지나간다(`user_command`).

use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSPoint, NSRect};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn object_getClass(obj: *const AnyObject) -> *const AnyClass;
    fn class_getSuperclass(cls: *const AnyClass) -> *const AnyClass;
    fn class_getName(cls: *const AnyClass) -> *const std::ffi::c_char;
    fn class_getInstanceMethod(cls: *const AnyClass, name: Sel) -> *mut c_void;
    fn method_setImplementation(method: *mut c_void, imp: *const c_void) -> *const c_void;
    fn objc_setAssociatedObject(obj: *mut AnyObject, key: *const c_void, value: *mut AnyObject, policy: usize);
    fn objc_getAssociatedObject(obj: *const AnyObject, key: *const c_void) -> *mut AnyObject;
}

/// `NSWindowCollectionBehavior` 비트.
mod cb {
    pub const MOVE_TO_ACTIVE_SPACE: usize = 1 << 1;
    pub const MANAGED: usize = 1 << 2;
    pub const TRANSIENT: usize = 1 << 3;
    pub const PARTICIPATES_IN_CYCLE: usize = 1 << 5;
    pub const IGNORES_CYCLE: usize = 1 << 6;
    pub const FULL_SCREEN_NONE: usize = 1 << 9;
    /// 숨긴 창: Exposé·Mission Control에서 빠지고(transient), Cmd+`에서 빠지고, 전체 화면이 되지 못한다.
    pub const HIDDEN: usize = TRANSIENT | IGNORES_CYCLE | FULL_SCREEN_NONE;
    /// 보이는 작업공간 창: 보통 창처럼. 현재 Space로 오게 하는 비트는 보이는 순간에만 건다.
    pub const SHOWN: usize = MANAGED | PARTICIPATES_IN_CYCLE | FULL_SCREEN_NONE;
    pub const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
    /// 사용자가 직접 조작하려고 덮은 창 자리에 띄운 작업공간 창(`take_over_show`): Exposé·창 순환에서 빠지고, 덮은 창이 전체 화면이면 그 Space에도 나온다.
    pub const TAKEN_OVER: usize = TRANSIENT | IGNORES_CYCLE | FULL_SCREEN_AUXILIARY;
    /// 직접 조작 중에 보이는 작업공간의 팝업(`State::Popup`): 보통 창처럼 Exposé·창 순환에 들고, 덮은 창이 전체 화면이면 그 Space에도 나온다.
    /// 현재 Space로 오게 하는 비트는 보이는 순간에만 건다(`bring_popup_here`). 다시 숨기면 `HIDDEN`으로 돌아간다.
    pub const POPUP: usize = MANAGED | PARTICIPATES_IN_CYCLE | FULL_SCREEN_AUXILIARY;
}

/// 창 상태 `st`에서 `setCollectionBehavior:`에 실제로 넘길 값(`bits`는 부른 쪽이 바란 값). 작업공간 창은 상태에 맞는 값을 쓰고,
/// 현재 Space로 오게 하는 비트만 부른 쪽의 것을 따른다. 사용자 창·아직 정하지 않은 창은 바란 값 그대로.
fn behavior_for(st: State, bits: usize) -> usize {
    let here = bits & cb::MOVE_TO_ACTIVE_SPACE;
    match st {
        State::Hidden | State::Pending => cb::HIDDEN,
        State::Shown => cb::SHOWN | here,
        State::TakenOver => cb::TAKEN_OVER | here,
        State::Popup => cb::POPUP | here,
        State::User | State::Unclassified => bits,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Unclassified = 0,
    User = 1,
    Hidden = 2,
    Shown = 3,
    /// 첫 표시 때 창의 탭을 아직 읽지 못해 정하지 못했다(`defer_first_show`): 정할 때까지 숨김 창처럼 투명하고 키 창이 되지 않는다.
    Pending = 4,
    /// 사용자가 조종권을 가져가 덮은 사용자 창 자리에 그대로 띄운 작업공간 창(`take_over_show`). 보이고 마우스·키를 받으며 키 창이 될 수 있다.
    /// 닫기·최소화는 `Shown`처럼 창을 닫지 않고 다시 숨긴다. 돌려주면 `take_over_end`가 숨김 상태와 원래 자리로 되돌린다.
    TakenOver = 5,
    /// 사용자가 작업공간을 직접 조작하는 동안 그 작업공간의 탭이 연 창(로그인 팝업 같은 것)과, 직접 조작을 시작할 때 함께 보인 그 작업공간의 숨은 팝업 창.
    /// 평소 창처럼 보이고 키 창이 될 수 있으며, 닫기는 진짜로 닫는다(페이지가 `window.close()`로 닫는 로그인 창이 남지 않게). 주인(작업공간 id)은 그대로 적혀 있어
    /// 그 창이 연 팝업도 같은 작업공간을 따른다. 조종권이 돌아가면 `hide_popups_of`가 다시 숨긴다. 기록은 창에만 붙어 있어 창이 닫히면 함께 사라진다.
    Popup = 6,
}

static STATE_KEY: u8 = 0;

fn state_of(w: *mut AnyObject) -> State {
    if w.is_null() {
        return State::User;
    }
    // SAFETY: 연결된 값은 NSNumber 또는 nil이다.
    unsafe {
        let v = objc_getAssociatedObject(w, &STATE_KEY as *const u8 as *const c_void);
        if v.is_null() {
            return State::Unclassified;
        }
        let n: isize = msg_send![v, integerValue];
        match n {
            1 => State::User,
            2 => State::Hidden,
            3 => State::Shown,
            4 => State::Pending,
            5 => State::TakenOver,
            6 => State::Popup,
            _ => State::Unclassified,
        }
    }
}

fn set_state(w: *mut AnyObject, s: State) {
    // SAFETY: NSNumber를 만들어 창에 붙인다(RETAIN_NONATOMIC = 1). 창이 사라지면 함께 풀린다.
    unsafe {
        let n: *mut AnyObject = msg_send![class!(NSNumber), numberWithInteger: s as isize];
        objc_setAssociatedObject(w, &STATE_KEY as *const u8 as *const c_void, n, 1);
    }
}

static OWNER_KEY: u8 = 0;

/// 이 창이 어느 작업공간의 창으로 정해졌는지 창에 적어 둔다(예약을 가져간 창, 그 창의 자식 창, 작업공간 탭이 연 팝업 창).
/// 적는 값은 작업공간 이름이 아니라 작업공간 id다: 끝난 작업공간과 같은 이름으로 새로 만든 작업공간이 옛 창을 제 창으로 보이지 않게.
fn set_owner(w: *mut AnyObject, workspace: &str) {
    // SAFETY: NSString을 만들어 창에 붙인다(RETAIN_NONATOMIC = 1). 창이 사라지면 함께 풀린다.
    unsafe {
        let s = objc2_foundation::NSString::from_str(workspace);
        objc_setAssociatedObject(w, &OWNER_KEY as *const u8 as *const c_void, objc2::rc::Retained::as_ptr(&s) as *mut AnyObject, 1);
    }
}

/// 이 창을 가진 작업공간(작업공간 창으로 정해진 적이 없으면 None). 사용자 창은 그 안에 작업공간의 탭이 들어와도 None이다.
pub fn owner_of(w: *mut AnyObject) -> Option<String> {
    if w.is_null() {
        return None;
    }
    // SAFETY: 연결된 값은 `set_owner`가 붙인 NSString 또는 nil이다.
    unsafe {
        let v = objc_getAssociatedObject(w, &OWNER_KEY as *const u8 as *const c_void);
        if v.is_null() {
            return None;
        }
        let s: &objc2_foundation::NSString = &*(v as *const objc2_foundation::NSString);
        Some(s.to_string())
    }
}

/// 창을 작업공간 `workspace`의 숨김 창으로 정한다(첫 표시 전).
fn adopt(w: *mut AnyObject, workspace: &str) {
    set_state(w, State::Hidden);
    set_owner(w, workspace);
    apply_hidden(w);
}

fn class_name(w: *mut AnyObject) -> String {
    // SAFETY: 클래스 이름은 C 문자열이다.
    unsafe {
        let c = object_getClass(w);
        if c.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr(class_getName(c)).to_string_lossy().into_owned()
    }
}

// ---- 예약 ----

struct Ticket {
    token: u64,
    /// 작업공간 이름(기록에만 쓴다).
    workspace: String,
    /// 작업공간 id(`tabripple_agent::WorkspaceSummary::id`): 가져간 창의 주인으로 적는다.
    instance: String,
    /// 창의 첫 탭 주소(`tabripple_agent::hidden_window_url`). 이 주소의 탭이 든 창만 이 예약의 창이다.
    url: String,
    deadline: Instant,
    /// 이 예약을 가져간 창(NSWindow 포인터). 0이면 아직 없다.
    window: usize,
}

static TICKETS: Mutex<Vec<Ticket>> = Mutex::new(Vec::new());
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
/// 예약은 에이전트가 거둘 때까지(`finish`: 창 만들기가 성공했든 실패했든, 호출이 취소됐든 에이전트는 반드시 거둔다) 산다. 작업공간 프로필의 창은
/// 프로필이 준비되기를 기다려 늦게(에이전트가 20초 넘게 기다리기도 한다) 만들어질 수 있어, 시간으로 미리 끝내면 그 창이 사용자 창으로 보인다.
/// 이 시간은 거두지 않은 채 잊힌 예약(있어서는 안 된다)이 새 창의 첫 표시를 미루는 일을 끝없이 하지 않게 하는 상한일 뿐이다. 지난 예약의 창도 숨기고 닫는다(`late`).
const TICKET_LIFE: Duration = Duration::from_secs(120);
/// 창이 가져가지 못한 채 거둔(또는 상한이 지난) 예약의 표지: 그 뒤에 그 표지의 창이 나타나면(크로미움이 늦게 만들었다) 숨기고 닫는다. 표지마다 이만큼 기억한다.
const CANCEL_WATCH: Duration = Duration::from_secs(30 * 60);
/// 기억하는 거둔 표지 수의 상한(오래된 것부터 잊는다).
const MAX_CANCELLED: usize = 256;
static CANCELLED: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

fn cancelled_markers() -> std::sync::MutexGuard<'static, Vec<(String, Instant)>> {
    CANCELLED.lock().unwrap_or_else(|e| e.into_inner())
}

/// 거둔 예약의 표지를 적는다(그 표지의 창이 나중에 나타나면 숨기고 닫는다).
fn remember_cancelled(url: String) {
    let mut list = cancelled_markers();
    let now = Instant::now();
    list.retain(|(_, at)| now.duration_since(*at) < CANCEL_WATCH);
    list.push((url, now));
    let over = list.len().saturating_sub(MAX_CANCELLED);
    list.drain(..over);
}

/// 거둔 예약의 표지가 남아 있는가(그 창이 아직 나타나지 않았을 수 있다).
fn any_cancelled() -> bool {
    let now = Instant::now();
    cancelled_markers().iter().any(|(_, at)| now.duration_since(*at) < CANCEL_WATCH)
}

/// 창의 탭 주소(`urls`) 가운데 거둔 예약이나 상한이 지난 예약의 표지가 있는가: 에이전트가 그만둔 작업공간 창이 늦게 나타났다.
/// 표지는 짐작할 수 없는 값이라 다른 창이 우연히 같은 주소를 갖지 않는다.
fn late(urls: &[String]) -> bool {
    let now = Instant::now();
    let cancelled = cancelled_markers().iter().any(|(u, at)| now.duration_since(*at) < CANCEL_WATCH && urls.contains(u));
    cancelled || tickets().iter().any(|t| t.window == 0 && t.deadline <= now && urls.contains(&t.url))
}

/// 작업공간 창일 수 있는 창을 기다리는가: 살아 있는 예약이 있거나, 거둔 예약의 창이 아직 나타날 수 있다. 이때는 탭을 읽을 수 없는 창의 첫 표시를 잠시 미룬다.
fn expecting() -> bool {
    waiting() || any_cancelled()
}

fn tickets() -> std::sync::MutexGuard<'static, Vec<Ticket>> {
    TICKETS.lock().unwrap_or_else(|e| e.into_inner())
}

/// 예약 표지: 페이지가 같은 주소로 창을 열어 숨김 창이 되는 일이 없게 짐작할 수 없는 값을 섞는다.
fn nonce(token: u64) -> u64 {
    use std::hash::BuildHasher;
    std::collections::hash_map::RandomState::new().hash_one((token, std::time::SystemTime::now()))
}

/// 새 작업공간 창을 예약한다: (번호, 창의 첫 탭으로 열 주소). 어느 스레드에서든 부른다. `instance`는 작업공간 id다(창의 주인으로 적는다).
pub fn reserve(workspace: &str, instance: &str) -> (u64, String) {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::SeqCst);
    let url = tabripple_agent::hidden_window_url(nonce(token));
    let mut list = tickets();
    // 상한이 지나도록 거두지 않은 예약은 버리되 그 표지는 거둔 표지로 남긴다(그 창이 늦게 나타나면 숨기고 닫는다)
    let now = Instant::now();
    let (expired, live): (Vec<Ticket>, Vec<Ticket>) = std::mem::take(&mut *list).into_iter().partition(|t| t.deadline <= now && t.window == 0);
    *list = live;
    for t in expired {
        remember_cancelled(t.url);
    }
    list.push(Ticket { token, workspace: workspace.to_string(), instance: instance.to_string(), url: url.clone(), deadline: Instant::now() + TICKET_LIFE, window: 0 });
    (token, url)
}

/// 예약을 거둔다(창 만들기가 성공했든 실패했든). 그 창이 숨김 창으로 정해졌으면 true.
/// 창이 가져가지 못했으면 표지를 거둔 표지로 적어 둔다: 크로미움이 그 창을 늦게 만들면 나타나는 대로 숨기고 닫는다(`late`).
pub fn finish(token: u64) -> bool {
    let removed = {
        let mut list = tickets();
        let i = list.iter().position(|t| t.token == token);
        i.map(|i| list.remove(i))
    };
    match removed {
        Some(t) if t.window != 0 => true,
        Some(t) => {
            remember_cancelled(t.url);
            false
        }
        None => false,
    }
}

/// 살아 있는 예약의 표지 주소(거뒀으면 None).
pub fn marker_of(token: u64) -> Option<String> {
    tickets().iter().find(|t| t.token == token).map(|t| t.url.clone())
}

/// 이 예약을 벌써 창이 가져갔는가(예약은 그대로 둔다). 예약이 없으면(거뒀거나 지났다) 더 기다릴 것이 없으므로 true.
pub fn claimed(token: u64) -> bool {
    let now = Instant::now();
    tickets().iter().find(|t| t.token == token).is_none_or(|t| t.window != 0 || t.deadline <= now)
}

/// 아직 창을 가져가지 않은 살아 있는 예약이 있는가.
fn waiting() -> bool {
    let now = Instant::now();
    tickets().iter().any(|t| t.window == 0 && t.deadline > now)
}

/// 창 `window`에 든 탭의 주소들(`urls`) 가운데 살아 있는 예약의 표지 주소와 똑같은 것이 있으면 그 예약을 이 창이 가져간다: (작업공간 이름, 작업공간 id).
/// 표지가 없는 창은 예약이 몇 개 살아 있든, 언제 만들어졌든 가져가지 못한다.
fn claim(window: usize, urls: &[String]) -> Option<(String, String)> {
    let mut list = tickets();
    let now = Instant::now();
    let hit = list.iter_mut().find(|t| t.window == 0 && t.deadline > now && urls.iter().any(|u| *u == t.url))?;
    hit.window = window;
    Some((hit.workspace.clone(), hit.instance.clone()))
}

// ---- 후크 ----

static TABLE: OnceLock<Mutex<HashMap<(usize, usize), usize>>> = OnceLock::new();

fn table() -> std::sync::MutexGuard<'static, HashMap<(usize, usize), usize>> {
    TABLE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner())
}

fn sel_key(s: Sel) -> usize {
    // SAFETY: Sel은 포인터 하나다.
    unsafe { std::mem::transmute::<Sel, usize>(s) }
}

thread_local! {
    /// 같은 창·같은 메서드의 호출이 상위 클래스로 이어지는 중일 때(서브클래스의 구현이 `[super …]`를 부른다) 다음에 볼 클래스.
    static CURSOR: std::cell::RefCell<HashMap<(usize, usize), usize>> = std::cell::RefCell::new(HashMap::new());
}

/// 지금 부른 후크가 이어서 불러야 할 원래 구현. 후크가 걸린 클래스가 여럿(서브클래스가 상위 구현을 부르는 경우)이어도, 이미 지나온 클래스는 건너뛰고 한 단계씩 올라간다.
/// 돌려준 값이 버려지면(호출이 끝나면) 올라가던 자리를 되돌린다.
struct Next {
    imp: usize,
    key: (usize, usize),
    prev: Option<usize>,
}

impl Drop for Next {
    fn drop(&mut self) {
        CURSOR.with(|c| {
            let mut c = c.borrow_mut();
            match self.prev {
                Some(p) => c.insert(self.key, p),
                None => c.remove(&self.key),
            };
        });
    }
}

unsafe fn next_impl(this: *mut AnyObject, s: Sel) -> Next {
    let key = (this as usize, sel_key(s));
    let prev = CURSOR.with(|c| c.borrow().get(&key).copied());
    // 올라가던 자리 위에 후크한 클래스가 남아 있으면 상위 구현을 부른 것(`[super …]`)으로 보고 거기서 잇는다.
    // 남아 있지 않으면 원래 구현 안에서 같은 객체에 같은 메시지를 새로 보낸 것이다(재진입: 크로미움의 첫 응답자 콜백이 `makeFirstResponder:`를 다시 부른다).
    // 그때는 객체의 클래스부터 다시 찾는다. 예전에는 이 경우 빈 자리를 돌려줘 null 함수 포인터를 불렀다.
    let found = {
        let t = table();
        let from = |start: *const AnyClass| {
            let mut c = start;
            while !c.is_null() {
                let sup = unsafe { class_getSuperclass(c) };
                if let Some(i) = t.get(&(c as usize, key.1)) {
                    return Some((*i, sup));
                }
                c = sup;
            }
            None
        };
        prev.and_then(|p| from(p as *const AnyClass)).or_else(|| from(unsafe { object_getClass(this) }))
    };
    // 후크 안에서 부르므로 객체의 클래스 사슬 어딘가에 후크가 있다: 찾지 못하는 일은 없다
    let (imp, after) = found.unwrap_or((0, std::ptr::null()));
    CURSOR.with(|cur| cur.borrow_mut().insert(key, after as usize));
    Next { imp, key, prev }
}

/// `cls`에서 `s`를 바꿔 끼운다(이미 바꿨으면 아무것도 하지 않는다). 서브클래스가 상속한 구현은 정의한 클래스에서 바꾼다.
unsafe fn hook(cls: *const AnyClass, s: Sel, repl: *const c_void) {
    let m = unsafe { class_getInstanceMethod(cls, s) };
    if m.is_null() {
        return;
    }
    let mut def = cls;
    loop {
        let sup = unsafe { class_getSuperclass(def) };
        if sup.is_null() || unsafe { class_getInstanceMethod(sup, s) } != m {
            break;
        }
        def = sup;
    }
    let mut t = table();
    let key = (def as usize, sel_key(s));
    if t.contains_key(&key) {
        return;
    }
    let old = unsafe { method_setImplementation(m, repl) };
    t.insert(key, old as usize);
}

macro_rules! hooks {
    ($cls:expr) => {{
        let cls = $cls;
        unsafe {
            hook(cls, sel!(canBecomeKeyWindow), can_become_key as *const c_void);
            hook(cls, sel!(canBecomeMainWindow), can_become_key as *const c_void);
            hook(cls, sel!(makeKeyWindow), make_key as *const c_void);
            hook(cls, sel!(makeMainWindow), make_key as *const c_void);
            hook(cls, sel!(makeKeyAndOrderFront:), make_key_and_order_front as *const c_void);
            hook(cls, sel!(orderFront:), order_front as *const c_void);
            hook(cls, sel!(orderFrontRegardless), order_front_regardless as *const c_void);
            hook(cls, sel!(orderWindow:relativeTo:), order_window as *const c_void);
            hook(cls, sel!(setIsVisible:), set_is_visible as *const c_void);
            hook(cls, sel!(setAlphaValue:), set_alpha as *const c_void);
            hook(cls, sel!(setIgnoresMouseEvents:), set_ignores_mouse as *const c_void);
            hook(cls, sel!(setCollectionBehavior:), set_collection_behavior as *const c_void);
            hook(cls, sel!(performClose:), perform_close as *const c_void);
            hook(cls, sel!(close), window_close as *const c_void);
            hook(cls, sel!(performMiniaturize:), perform_close as *const c_void);
            hook(cls, sel!(miniaturize:), perform_close as *const c_void);
            hook(cls, sel!(toggleFullScreen:), toggle_full_screen as *const c_void);
            hook(cls, sel!(addChildWindow:ordered:), add_child as *const c_void);
        }
    }};
}

unsafe extern "C" fn window_init(this: *mut AnyObject, cmd: Sel, rect: NSRect, style: usize, backing: usize, defer: Bool, screen: *mut AnyObject) -> *mut AnyObject {
    // SAFETY: 원래 구현은 같은 서명이다.
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, NSRect, usize, usize, Bool, *mut AnyObject) -> *mut AnyObject = unsafe { std::mem::transmute(n.imp) };
    let window = unsafe { f(this, cmd, rect, style, backing, defer, screen) };
    if !window.is_null() {
        // 창이 만들어지는 순간 그 클래스를 후크한다: 첫 표시 전에 모든 창 클래스가 덮여 있다
        let cls = unsafe { object_getClass(window) };
        hooks!(cls);
    }
    window
}

/// 첫 표시 전 판정. 이미 정해진 창은 그대로.
fn classify(w: *mut AnyObject) -> State {
    let st = state_of(w);
    if st != State::Unclassified {
        return st;
    }
    // 이 창의 클래스(와 KVO 서브클래스가 상속한 정의 클래스)를 후크한다: 표시 전에 key/main 판정과 닫기 후크가 덮이게 한다
    let cls = unsafe { object_getClass(w) };
    hooks!(cls);
    // 델리게이트의 닫기 물음도 후크한다
    unsafe {
        let delegate: *mut AnyObject = msg_send![w, delegate];
        if !delegate.is_null() {
            hook(object_getClass(delegate), sel!(windowShouldClose:), window_should_close as *const c_void);
        }
    }
    // SAFETY: 모두 NSWindow의 표준 메시지, 메인 스레드.
    let (frame, parent, sheet_parent, is_panel, titled): (NSRect, *mut AnyObject, *mut AnyObject, bool, bool) = unsafe {
        let frame: NSRect = msg_send![w, frame];
        let parent: *mut AnyObject = msg_send![w, parentWindow];
        let sheet_parent: *mut AnyObject = msg_send![w, sheetParent];
        let is_panel: Bool = msg_send![w, isKindOfClass: class!(NSPanel)];
        let mask: usize = msg_send![w, styleMask];
        (frame, parent, sheet_parent, is_panel.as_bool(), mask & 1 != 0)
    };
    let name = class_name(w);
    // 부모 창을 따른다(시트, 말풍선, 팝업 메뉴 같은 자식 창)
    for p in [parent, sheet_parent] {
        if !p.is_null() && matches!(state_of(p), State::Hidden) {
            set_state(w, State::Hidden);
            if let Some(ws) = owner_of(p) {
                set_owner(w, &ws);
            }
            apply_hidden(w);
            tabripple_core::trace::log(format!("hidden-ws: child window of a hidden window follows it ({name})"));
            return State::Hidden;
        }
    }
    let mut seen: Option<Option<usize>> = None;
    if parent.is_null() && sheet_parent.is_null() && !is_panel && titled {
        // 예약의 창은 창에 든 탭의 주소가 예약의 표지 주소와 같은 창뿐이다. 표지가 없는 창은 숨기지 않는다.
        // 거둔 예약의 창이 아직 나타날 수 있는 동안도 탭 주소를 읽을 때까지 기다린다(그 창은 숨기고 닫는다, `late`)
        let reserved = expecting();
        let urls = crate::handler::urls_in_window(w as *mut c_void);
        if let Some(st) = decide_workspace_window(w, urls.as_deref(), reserved, None) {
            return st;
        }
        // 탭을 아직 읽지 못했다(핸들러를 잠글 수 없다, 크로미움이 탭을 아직 알려 주지 않았다): 작업공간 창일 수 있는 동안(예약이 기다리거나 작업공간 창이 있다)
        // 첫 표시를 잠시 미루고 정한다. 미루는 동안 창은 투명하고 키 창이 되지 않는다. 탭을 읽은 창(표지 없음)은 미루지 않고 바로 사용자 창이다
        if !readable(urls.as_deref(), reserved) && (reserved || any_workspace_window()) {
            defer_first_show(w, reserved);
            return State::Pending;
        }
        if reserved {
            seen = Some(urls.map(|u| u.len()));
        }
    }
    set_state(w, State::User);
    if parent.is_null() && sheet_parent.is_null() && !is_panel && titled {
        // 주소는 남기지 않고 표지가 있었는지만 남긴다(사용자 탭의 주소를 로그에 쓰지 않는다)
        let note = match seen {
            Some(Some(n)) => format!("{n} tab address(es), none carries a waiting reservation's marker"),
            Some(None) => "a reservation is waiting but the window's tabs could not be read".to_string(),
            None => "no reservation waiting".to_string(),
        };
        tabripple_core::trace::log(format!("hidden-ws: user window ({name}, {}x{}; {note})", frame.size.width, frame.size.height));
        // 세션 복원이 기다리던 창이면(시작 창, 복원이 만드는 새 창) 탭이 다 들어올 때까지 덮어 둔다(`restore.rs`)
        crate::restore::first_shown(w);
        // 앞서 "지난번 열린 프로필"에서 뺀 프로필에 사용자가 다시 창을 열었을 수 있다(`profiles::user_window_shown`, 다음 차례에 본다)
        crate::profiles::user_window_shown();
    }
    State::User
}

/// 최상위 창이 작업공간 창인지 정한다: 예약의 표지 주소가 든 창이면 그 예약의 창, 작업공간의 탭이 연 팝업이면 그 작업공간의 창(숨김). 아니면 None.
/// `deferred`는 첫 표시를 미뤘다가 정하는 경우 미룬 시간(기록용).
fn decide_workspace_window(w: *mut AnyObject, urls: Option<&[String]>, reserved: bool, deferred: Option<Duration>) -> Option<State> {
    // SAFETY: 표준 NSWindow 메시지, 메인 스레드.
    let frame: NSRect = unsafe { msg_send![w, frame] };
    let name = class_name(w);
    let after = deferred.map(|d| format!("; first show deferred {} ms", d.as_millis())).unwrap_or_default();
    // 에이전트가 그만둔 작업공간 창이 늦게 나타났다(거둔 예약의 표지): 보이기 전에 숨기고 닫는다. 아무 작업공간의 창도 아니다
    if urls.is_some_and(late) {
        adopt(w, "");
        close_late_window(w);
        tabripple_core::trace::log(format!("hidden-ws: a workspace window appeared after its creation was abandoned; hidden and closed ({name}{after})"));
        return Some(State::Hidden);
    }
    if reserved {
        if let Some((ws, instance)) = urls.and_then(|u| claim(w as usize, u)) {
            adopt(w, &instance);
            tabripple_core::trace::log(format!("hidden-ws: window claimed for workspace {ws:?} ({name}, {}x{}{after})", frame.size.width, frame.size.height));
            return Some(State::Hidden);
        }
    }
    // 작업공간의 탭이 연 팝업만 숨긴다. 사용자 창에 연 에이전트 탭의 팝업은 사용자가 보던 탭에서 나온 것이라 보인다
    if let Some(ws) = crate::handler::workspace_of_new_window(w as *mut c_void) {
        // 사용자가 이 작업공간을 직접 조작하는 중이다: 팝업(로그인 창 같은 것)은 사용자가 조작하다 연 것이라 사용자에게 보인다
        if let Some(host) = taken_over_window_of(&ws) {
            show_as_popup(w, &ws, host, false);
            tabripple_core::trace::log(format!("hidden-ws: popup of a workspace the user is controlling is shown (workspace {ws:?}, {name}{after})"));
            return Some(State::Popup);
        }
        adopt(w, &ws);
        tabripple_core::trace::log(format!("hidden-ws: popup of a workspace tab is hidden (workspace {ws:?}, {name}, {}x{}{after})", frame.size.width, frame.size.height));
        return Some(State::Hidden);
    }
    None
}

/// 창의 탭을 읽어 정할 수 있는가: 핸들러에서 이 창의 탭을 찾았다. 예약이 기다리는 동안에는 첫 탭의 주소까지 알아야 한다
/// (예약의 창은 첫 탭이 표지 주소로 열리기 전에 빈 주소일 수 있다. 사용자의 새 창은 새 탭 페이지 같은 주소가 바로 있다).
fn readable(urls: Option<&[String]>, reserved: bool) -> bool {
    match urls {
        None => false,
        Some(u) if reserved => u.iter().any(|x| !x.is_empty() && x != "about:blank"),
        Some(u) => !u.is_empty(),
    }
}

/// 보이거나 숨은 작업공간 창이 하나라도 있는가(그 창의 탭이 연 팝업일 수 있다).
fn any_workspace_window() -> bool {
    // SAFETY: 표준 NSApplication·NSArray 메시지, 메인 스레드.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        if windows.is_null() {
            return false;
        }
        let n: usize = msg_send![windows, count];
        (0..n).any(|i| {
            let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
            matches!(state_of(w), State::Hidden | State::Shown | State::TakenOver | State::Popup)
        })
    }
}

// ---- 첫 표시 미루기 ----
//
// 크로미움이 창을 처음 앞에 둘 때 그 창의 탭이 아직 핸들러에 없을 수 있다(창이 먼저, 탭의 브라우저가 뒤에 알려진다). 그때 사용자 창으로 정하면 작업공간 창이
// 화면에 나타났다가 만들기가 실패한다. 그래서 작업공간 창일 수 있는 동안은 창을 투명하게 둔 채(`State::Pending`) 25ms마다 탭을 다시 읽어 정한다(최대 0.5초).
// 크로미움이 그사이 바꾸려는 값(투명도·마우스·컬렉션 동작)과 키 창 요청은 적어 두었다가, 사용자 창으로 정해지면 그대로 돌려준다.

struct Deferred {
    since: Instant,
    alpha: f64,
    ignores: bool,
    shadow: bool,
    excluded: bool,
    behavior: usize,
    wants_key: bool,
    reserved: bool,
}

static DEFERRED: Mutex<Vec<(usize, Deferred)>> = Mutex::new(Vec::new());
static DEFER_COUNT: AtomicU64 = AtomicU64::new(0);
/// 첫 표시를 미루는 가장 긴 시간과, 그동안 탭을 다시 읽는 간격.
const DEFER_LIMIT: Duration = Duration::from_millis(500);
const DEFER_POLL_MS: i64 = 25;

fn deferred() -> std::sync::MutexGuard<'static, Vec<(usize, Deferred)>> {
    DEFERRED.lock().unwrap_or_else(|e| e.into_inner())
}

/// 미룬 창의 적어 둔 값을 고친다(미룬 창이 아니면 아무것도 하지 않는다).
fn note_deferred(w: *mut AnyObject, f: impl FnOnce(&mut Deferred)) {
    if let Some((_, d)) = deferred().iter_mut().find(|(p, _)| *p == w as usize) {
        f(d);
    }
}

fn defer_first_show(w: *mut AnyObject, reserved: bool) {
    // SAFETY: 표준 NSWindow 메시지, 메인 스레드. 창을 붙들어 두고(retain) 정한 뒤에 놓는다(`defer_poll`).
    let saved = unsafe {
        let alpha: f64 = msg_send![w, alphaValue];
        let ignores: Bool = msg_send![w, ignoresMouseEvents];
        let shadow: Bool = msg_send![w, hasShadow];
        let excluded: Bool = msg_send![w, isExcludedFromWindowsMenu];
        let behavior: usize = msg_send![w, collectionBehavior];
        let _: *mut AnyObject = msg_send![w, retain];
        Deferred { since: Instant::now(), alpha, ignores: ignores.as_bool(), shadow: shadow.as_bool(), excluded: excluded.as_bool(), behavior, wants_key: false, reserved }
    };
    set_state(w, State::Pending);
    // 표에 올리기 전에 건다: 교체한 설정 메서드가 이 값을 크로미움이 바란 값으로 적지 않게
    unsafe {
        let _: () = msg_send![w, setAlphaValue: 0.0f64];
        let _: () = msg_send![w, setIgnoresMouseEvents: true];
        let _: () = msg_send![w, setHasShadow: false];
        let _: () = msg_send![w, setExcludedFromWindowsMenu: true];
        let _: () = msg_send![w, setCollectionBehavior: cb::HIDDEN];
    }
    deferred().push((w as usize, saved));
    let n = DEFER_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
    tabripple_core::trace::log(format!(
        "hidden-ws: first show deferred #{n}: the window's tabs cannot be read yet ({}, {})",
        if reserved { "a reservation is waiting" } else { "workspace windows exist" },
        class_name(w)
    ));
    post_defer_poll(w as usize);
}

fn post_defer_poll(window: usize) {
    poll_task::post(window, DEFER_POLL_MS);
}

mod poll_task {
    use cef::*;

    wrap_task! {
        struct DeferPoll {
            window: usize,
        }

        impl Task {
            fn execute(&self) {
                super::defer_poll(self.window);
            }
        }
    }

    pub(super) fn post(window: usize, after_ms: i64) {
        let mut task = DeferPoll::new(window);
        post_delayed_task(ThreadId::UI, Some(&mut task), after_ms);
    }
}

static LATE_KEY: u8 = 0;
/// 늦은 창 닫기마다 다른 표(0은 쓰지 않는다).
static NEXT_LATE: AtomicU64 = AtomicU64::new(1);

/// 늦게 나타난 작업공간 창 `w`를 닫기 시작한다(UI 스레드). 창을 붙들어(retain) 닫기가 끝날 때까지 그 주소가 다른 창에 다시 쓰이지 않게 하고,
/// 창 번호와 이 닫기만의 표를 적어 두어 다시 해 볼 때마다 같은 창인지 본다(`close_late`).
fn close_late_window(w: *mut AnyObject) {
    let tag = NEXT_LATE.fetch_add(1, Ordering::SeqCst);
    // SAFETY: 표준 NSWindow·NSNumber 메시지, 메인 스레드. NSNumber를 창에 붙이고(RETAIN_NONATOMIC = 1) 창을 붙든다(닫기가 끝나면 `close_late`가 놓는다).
    let number: isize = unsafe {
        let n: *mut AnyObject = msg_send![class!(NSNumber), numberWithUnsignedLongLong: tag];
        objc_setAssociatedObject(w, &LATE_KEY as *const u8 as *const c_void, n, 1);
        let _: *mut AnyObject = msg_send![w, retain];
        msg_send![w, windowNumber]
    };
    close_late::post(w as usize, number, tag, 0);
}

/// 다시 닫아 볼 때 주소 `window`의 창이 처음 닫기로 한 그 창인가: 창 번호와 표가 그때와 같다(UI 스레드, 붙들어 둔 창이라 주소는 살아 있다).
fn still_late_window(window: usize, number: isize, tag: u64) -> bool {
    let w = window as *mut AnyObject;
    // SAFETY: `close_late_window`가 붙든 창이다. 표준 메시지, 메인 스레드.
    let (now_number, now_tag) = unsafe {
        let now_number: isize = msg_send![w, windowNumber];
        let v = objc_getAssociatedObject(w, &LATE_KEY as *const u8 as *const c_void);
        let now_tag: u64 = if v.is_null() { 0 } else { msg_send![v, unsignedLongLongValue] };
        (now_number, now_tag)
    };
    same_late_window(number, tag, now_number, now_tag)
}

/// 창 번호와 표가 처음과 같은가(표 0은 표가 없다는 뜻).
fn same_late_window(number: isize, tag: u64, now_number: isize, now_tag: u64) -> bool {
    tag != 0 && now_tag == tag && now_number == number
}

/// 붙들어 둔 늦은 창을 놓는다(UI 스레드).
fn release_late_window(window: usize) {
    // SAFETY: `close_late_window`가 한 번 붙든 창을 한 번 놓는다. 메인 스레드.
    unsafe {
        let _: () = msg_send![window as *mut AnyObject, release];
    }
}

/// 늦게 나타난 작업공간 창(`late`)을 닫는다. 창이 처음 표시될 때는 그 창의 탭이 아직 핸들러에 없을 수 있어 잠시 뒤 다시 본다(최대 5초).
/// 다시 볼 때마다 같은 창(창 번호·표)인지 먼저 보고, 아니면 그만둔다: 다른 창의 탭을 닫지 않는다. 끝나면(닫았다, 그만뒀다, 다 해 봤다) 붙든 창을 놓는다.
mod close_late {
    use cef::*;

    wrap_task! {
        struct CloseLateWindow {
            window: usize,
            number: isize,
            tag: u64,
            attempt: u32,
        }

        impl Task {
            fn execute(&self) {
                if !super::still_late_window(self.window, self.number, self.tag) {
                    tabripple_core::trace::log("hidden-ws: a late workspace window changed before it could be closed; nothing is closed");
                    super::release_late_window(self.window);
                    return;
                }
                let closed = super::close_window_browsers(self.window);
                if closed.is_none() && self.attempt < 50 {
                    post(self.window, self.number, self.tag, self.attempt + 1);
                } else {
                    super::release_late_window(self.window);
                }
            }
        }
    }

    pub(super) fn post(window: usize, number: isize, tag: u64, attempt: u32) {
        let mut task = CloseLateWindow::new(window, number, tag, attempt);
        if attempt == 0 {
            post_task(ThreadId::UI, Some(&mut task));
        } else {
            post_delayed_task(ThreadId::UI, Some(&mut task), 100);
        }
    }
}

/// 창 `window`에 든 브라우저(탭)들을 확인 없이 닫는다(UI 스레드). 닫은 수. 핸들러를 지금 잠글 수 없거나 그 창의 탭을 아직 모르면 None(다시 본다).
fn close_window_browsers(window: usize) -> Option<usize> {
    let browsers = crate::handler::Handler::instance()?.try_lock().ok()?.browsers();
    // 핸들러 잠금을 놓은 뒤에 닫는다(닫기 알림이 같은 잠금을 잡는다)
    let mine: Vec<cef::Browser> = browsers.into_iter().filter(|b| crate::handler::window_of(b) as usize == window).collect();
    if mine.is_empty() {
        return None;
    }
    for b in &mine {
        if let Some(host) = cef::ImplBrowser::host(b) {
            cef::ImplBrowserHost::close_browser(&host, 1);
        }
    }
    tabripple_core::trace::log(format!("hidden-ws: closed {} tab(s) of a workspace window whose creation was abandoned", mine.len()));
    Some(mine.len())
}

/// 첫 표시를 미룬 창을 다시 본다(UI 스레드): 탭을 읽을 수 있거나 시간이 다 됐으면 정하고, 아니면 다시 기다린다.
fn defer_poll(window: usize) {
    let w = window as *mut AnyObject;
    let Some((since, was_reserved)) = deferred().iter().find(|(p, _)| *p == window).map(|(_, d)| (d.since, d.reserved)) else {
        // 그사이 창이 닫혔다
        unsafe {
            let _: () = msg_send![w, release];
        }
        return;
    };
    let reserved = expecting();
    let urls = crate::handler::urls_in_window(w as *mut c_void);
    let elapsed = since.elapsed();
    if !readable(urls.as_deref(), reserved) && elapsed < DEFER_LIMIT && (reserved || any_workspace_window()) {
        post_defer_poll(window);
        return;
    }
    let saved = {
        let mut list = deferred();
        let i = list.iter().position(|(p, _)| *p == window);
        i.map(|i| list.remove(i).1)
    };
    let Some(saved) = saved else { return };
    // 숨김 창으로 정해지면 `adopt`가 숨김 정책을 건다(적어 둔 값은 버린다)
    set_state(w, State::Unclassified);
    let decided = decide_workspace_window(w, urls.as_deref(), reserved, Some(elapsed));
    // 직접 조작 중에 뜬 팝업도 사용자 창처럼 적어 둔 값을 돌려준다(보이고 키 창이 된다). 기록과 세션 복원은 사용자 창만이다
    if decided == Some(State::Popup) {
        // SAFETY: 표준 NSWindow 메시지, 메인 스레드. 팝업 상태에서 교체한 설정 메서드는 값을 그대로 넘긴다(Space 동작은 `behavior_for`)
        unsafe {
            let _: () = msg_send![w, setHasShadow: saved.shadow];
            let _: () = msg_send![w, setIgnoresMouseEvents: saved.ignores];
            let _: () = msg_send![w, setAlphaValue: saved.alpha];
        }
        // 정하기를 기다리는 동안(투명한 숨김 창으로) 이미 화면에 놓였다: 덮은 창이 전체 화면이면 다른 Space에 있을 수 있어 현재 Space로 옮겨 앞에 둔다
        bring_popup_here(w, saved.wants_key);
    }
    if decided.is_none() {
        set_state(w, State::User);
        // SAFETY: 표준 NSWindow 메시지, 메인 스레드. 사용자 창이 되었으니 교체한 설정 메서드는 값을 그대로 넘긴다
        unsafe {
            let _: () = msg_send![w, setCollectionBehavior: saved.behavior];
            let _: () = msg_send![w, setExcludedFromWindowsMenu: saved.excluded];
            let _: () = msg_send![w, setHasShadow: saved.shadow];
            let _: () = msg_send![w, setIgnoresMouseEvents: saved.ignores];
            let _: () = msg_send![w, setAlphaValue: saved.alpha];
            if saved.wants_key {
                let _: () = msg_send![w, makeKeyAndOrderFront: std::ptr::null_mut::<AnyObject>()];
            } else {
                let visible: Bool = msg_send![w, isVisible];
                if visible.as_bool() {
                    after_user_show(w);
                }
            }
        }
        // SAFETY: 표준 NSWindow 메시지.
        let frame: NSRect = unsafe { msg_send![w, frame] };
        let why = if readable(urls.as_deref(), reserved) { "tabs read, no marker" } else if was_reserved && !reserved { "the reservation ended" } else { "gave up waiting" };
        tabripple_core::trace::log(format!(
            "hidden-ws: user window ({}, {}x{}; first show deferred {} ms, {why})",
            class_name(w),
            frame.size.width,
            frame.size.height,
            elapsed.as_millis()
        ));
        // 세션 복원이 기다리던 창이면 탭이 다 들어올 때까지 덮어 둔다(`restore.rs`). 적어 둔 값을 돌려준 뒤에 덮는다: 덮기 전 값으로 투명한 값을 적지 않게
        crate::restore::first_shown(w);
        // 앞서 "지난번 열린 프로필"에서 뺀 프로필에 사용자가 다시 창을 열었을 수 있다(`profiles::user_window_shown`)
        crate::profiles::user_window_shown();
    }
    unsafe {
        let _: () = msg_send![w, release];
    }
}

/// 숨김 정책을 건다(창을 아직 표시하기 전에 부른다).
fn apply_hidden(w: *mut AnyObject) {
    // SAFETY: 표준 NSWindow 메시지. 교체한 `setAlphaValue:`·`setIgnoresMouseEvents:`·`setCollectionBehavior:`는 숨김 상태에서 이 값을 그대로 쓴다.
    unsafe {
        let _: () = msg_send![w, setAlphaValue: 0.0f64];
        let _: () = msg_send![w, setIgnoresMouseEvents: true];
        let _: () = msg_send![w, setHasShadow: false];
        let _: () = msg_send![w, setExcludedFromWindowsMenu: true];
        let _: () = msg_send![w, setCollectionBehavior: cb::HIDDEN];
        // 걸린 값을 다시 읽어 남긴다(시험이 확인한다)
        let alpha: f64 = msg_send![w, alphaValue];
        let ignores: Bool = msg_send![w, ignoresMouseEvents];
        let excluded: Bool = msg_send![w, isExcludedFromWindowsMenu];
        let behavior: usize = msg_send![w, collectionBehavior];
        let key: Bool = msg_send![w, canBecomeKeyWindow];
        let main: Bool = msg_send![w, canBecomeMainWindow];
        tabripple_core::trace::log(format!(
            "hidden-ws: policy applied alpha={alpha} ignoresMouse={} excludedFromWindowsMenu={} collectionBehavior=0x{behavior:x} canBecomeKey={} canBecomeMain={}",
            ignores.as_bool(),
            excluded.as_bool(),
            key.as_bool(),
            main.as_bool()
        ));
    }
}

fn note_hidden_activity() {
    SUPPRESS_UNTIL.store(now_ms() + SUPPRESS_MS, Ordering::SeqCst);
}

/// 숨은(또는 첫 표시를 미루는) 작업공간 창 `w`를 크롬이 다뤘다: 앱 활성화 막기(`note_hidden_activity`)와 함께, 사용자의 입력을 처리하는 중이 아니면
/// 그 창을 "에이전트가 방금 다룬 창"으로 적는다(`touch_window`, 사용자의 입력에서 나온 호출은 에이전트의 일이 아니다).
fn note_hidden_activity_on(w: *mut AnyObject) {
    note_hidden_activity();
    if !current_user_input().is_some_and(|(i, _)| i.in_send_event && USER_INPUT_KINDS.contains(&i.kind)) {
        touch_window(w);
    }
}

/// 창마다 "에이전트가 방금 다뤘다"가 끝나는 때(창 포인터, 밀리초). 숨은 창을 올리라는 요청이 사용자의 것인지 가를 때 창마다 본다(`agent_touched`):
/// 에이전트가 다른 작업공간 창을 다루는 중이라고 사용자가 고른 프로필의 창을 막지 않는다.
static TOUCHED: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());

fn touch_window(w: *mut AnyObject) {
    if w.is_null() {
        return;
    }
    let now = now_ms();
    let mut t = TOUCHED.lock().unwrap_or_else(|e| e.into_inner());
    t.retain(|(p, until)| *until > now && *p != w as usize);
    t.push((w as usize, now + SUPPRESS_MS));
}

/// 에이전트가 방금 이 창을 다뤘는가: 이 창에 든 탭을 고르는 중이거나(`quiet_targets`), 이 창에서 크롬 명령을 실행하려 하거나(`expect_activity_in`),
/// 사용자의 입력 밖에서 크롬이 이 숨은 창을 앞에 두거나 키 창으로 만들려 했다(`note_hidden_activity_on`). 다른 창을 다룬 것은 보지 않는다.
fn agent_touched(w: *mut AnyObject) -> bool {
    let now = now_ms();
    if TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(p, until)| *p == w as usize && *until > now) {
        return true;
    }
    let targets = tabripple_agent::quiet_targets(QUIET_GRACE_MS);
    // 창의 탭을 지금 읽을 수 없으면 에이전트가 다루는 것으로 본다(사용자 창을 잘못 열지 않는 쪽)
    !targets.is_empty() && crate::handler::window_holds_target(w as *mut c_void, &targets).unwrap_or(true)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// 숨긴 창을 다루는 호출 뒤 이 시간 동안은 앱 활성화 요청을 막는다.
const SUPPRESS_MS: u64 = 400;
static SUPPRESS_UNTIL: AtomicU64 = AtomicU64::new(0);
static SUPPRESSED: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn can_become_key(this: *mut AnyObject, cmd: Sel) -> Bool {
    if crate::testenv::hidden() || matches!(state_of(this), State::Hidden | State::Pending) {
        return Bool::NO;
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel) -> Bool = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd) }
}

/// 에이전트가 작업공간 탭을 고르는 중에 크로미움이 그 탭이 든 창을 올리려 한다: 그 창(사용자가 열어 둔 작업공간 창이든, 사용자가 탭을 옮겨 넣은 창이든)은
/// 올리지도 키 창으로 만들지도 않는다. 고르는 탭이 들지 않은 창(사용자가 창 메뉴로 올리는 다른 작업공간 창 등)과 사용자가 표시기에서 고른 보이기(`reveal`)는 막지 않는다.
/// 창의 탭을 지금 읽을 수 없으면(핸들러를 잠글 수 없다) 보이는 작업공간 창만 막는다.
fn agent_raise_blocked(w: *mut AnyObject) -> bool {
    if REVEALING.load(Ordering::SeqCst) || matches!(state_of(w), State::Hidden | State::Pending) {
        return false;
    }
    let targets = tabripple_agent::quiet_targets(QUIET_GRACE_MS);
    if targets.is_empty() {
        return false;
    }
    let holds = crate::handler::window_holds_target(w as *mut c_void, &targets).unwrap_or(matches!(state_of(w), State::Shown | State::TakenOver));
    if !holds {
        return false;
    }
    note_hidden_activity();
    tabripple_core::trace::log(format!("hidden-ws: an agent tab selection tried to raise the {} window that holds the tab; left it where it is", state_name(w)));
    true
}

/// 에이전트의 탭 고르기가 끝난 뒤에도 크로미움이 창을 올리거나 앱을 활성화하는 요청을 받아 주지 않는 여유.
const QUIET_GRACE_MS: u64 = 300;
/// `reveal`이 창을 보이는 중.
static REVEALING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "C" fn make_key(this: *mut AnyObject, cmd: Sel) {
    if crate::testenv::hidden() {
        return;
    }
    match classify(this) {
        State::Hidden => {
            note_hidden_activity_on(this);
            return;
        }
        // 정해지면(사용자 창) 키 창으로 만든다
        State::Pending => {
            note_deferred(this, |d| d.wants_key = true);
            return;
        }
        _ => {}
    }
    if agent_raise_blocked(this) {
        return;
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd) }
}

/// 사용자의 입력 이벤트 하나(`NSApp.currentEvent`): 숨은 창을 앞으로 올리라는 요청이 사용자가 한 일에서 왔는지 본다(`user_asks_for_window`).
#[derive(Clone, Copy, Debug)]
struct UserInput {
    /// `NSEventType`
    kind: usize,
    /// 이벤트가 일어난 뒤 지난 시간
    age_ms: f64,
    /// 앱이 지금 이 이벤트를 처리하는 중이다(`isHandlingSendEvent`): 요청이 이 이벤트 처리 안에서 바로 나왔다
    in_send_event: bool,
    /// 이벤트가 숨은(또는 첫 표시를 미루는) 작업공간 창의 것이다
    from_hidden_window: bool,
}

/// 사용자가 직접 낸 입력의 `NSEventType`: 왼쪽·오른쪽·다른 마우스 단추를 누르고 뗌, 키 누름.
const USER_INPUT_KINDS: [usize; 7] = [1, 2, 3, 4, 10, 25, 26];
/// 그 입력 처리 안에서 나온 요청으로 볼 만큼 최근인 입력(메뉴를 붙잡고 오래 있던 이벤트 등 지난 이벤트는 아니다).
const USER_INPUT_MAX_AGE_MS: f64 = 1000.0;

/// 숨은 작업공간 창을 키 창으로 올리라는 요청이 사용자가 "그 프로필의 창"을 달라고 한 것인가.
/// 프로필 메뉴에서 다른 프로필을 고르면 크롬은 그 클릭을 처리하는 중에 바로 그 프로필의 창을 찾아(`profiles::SwitchToProfile` → `FindTabbedBrowser`)
/// 앞으로 올린다(`Activate` → `makeKeyAndOrderFront:`). 그 프로필에 숨은 작업공간 창만 있으면 크롬이 고른 창이 그 창이다.
/// 프로필 선택 화면(`ProfilePicker`, 웹 화면)에서 고르면 같은 일이 이벤트 처리 밖에서(렌더러의 메시지를 받아) 일어난다: 그때는 선택 화면이 아직 키 창이다(`picker_is_key`).
/// 에이전트가 방금 바로 이 창을 다뤘거나(`agent_touched`: 이 창의 탭 고르기, 이 창의 새 탭 등. 다른 작업공간 창을 다룬 것은 막지 않는다)
/// 사용자가 표시기에서 그 창을 보이는 중(`reveal`)이면 아니다. 웹 페이지나 에이전트가 낸 요청은 사용자의 입력 이벤트를 처리하는 중에 나오지 않고
/// (에이전트의 입력은 앱의 이벤트 처리를 거치지 않는다) 그때 선택 화면이 키 창이지도 않으므로 아니다.
fn user_asks_for_window(input: Option<UserInput>, picker_is_key: bool, agent_touched: bool, revealing: bool) -> bool {
    if agent_touched || revealing {
        return false;
    }
    match input {
        // 사용자의 입력을 처리하는 중에 나온 요청: 그 입력이 사용자가 낸 최근의 클릭·키이고 숨은 창의 것이 아니어야 한다
        Some(i) if i.in_send_event => !i.from_hidden_window && USER_INPUT_KINDS.contains(&i.kind) && i.age_ms <= USER_INPUT_MAX_AGE_MS,
        // 이벤트 처리 밖: 크롬이 따로 띄운 창(프로필 선택 화면)이 키 창일 때만
        _ => picker_is_key,
    }
}

/// 지금 키 창이 크롬이 따로 띄운 창인가(메인 스레드): 크로미움 views 창(`NativeWidgetMacNSWindow`)이되 브라우저 창(`BrowserNativeWidgetWindow`)이 아니고,
/// 다른 창에 붙은 말풍선(부모 창이 있다)도 아니며 숨긴 작업공간 창도 아니다. 프로필 선택 화면이 이런 창이다(앱이 만드는 창은 NSPanel·NSWindow라 아니다).
fn standalone_chrome_window_is_key() -> bool {
    let (Some(views), Some(browser)) = (AnyClass::get(c"NativeWidgetMacNSWindow"), AnyClass::get(c"BrowserNativeWidgetWindow")) else { return false };
    // SAFETY: 표준 NSApplication·NSWindow 메시지, 메인 스레드.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let key: *mut AnyObject = msg_send![app, keyWindow];
        if key.is_null() || matches!(state_of(key), State::Hidden | State::Pending) {
            return false;
        }
        let is_views: Bool = msg_send![key, isKindOfClass: views];
        let is_browser: Bool = msg_send![key, isKindOfClass: browser];
        let parent: *mut AnyObject = msg_send![key, parentWindow];
        is_views.as_bool() && !is_browser.as_bool() && parent.is_null()
    }
}

/// 지금 앱이 처리하는 이벤트(`NSApp.currentEvent`, 메인 스레드). 없으면 None.
fn current_user_input() -> Option<(UserInput, u64)> {
    // SAFETY: 표준 NSApplication·NSEvent·NSProcessInfo 메시지, 메인 스레드. `isHandlingSendEvent`는 앱 클래스가 답할 때만 묻는다.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let ev: *mut AnyObject = msg_send![app, currentEvent];
        if ev.is_null() {
            return None;
        }
        let kind: usize = msg_send![ev, type];
        let at: f64 = msg_send![ev, timestamp];
        let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
        let now: f64 = msg_send![info, systemUptime];
        let window: *mut AnyObject = msg_send![ev, window];
        let answers: Bool = msg_send![app, respondsToSelector: sel!(isHandlingSendEvent)];
        let in_send_event = answers.as_bool() && {
            let b: Bool = msg_send![app, isHandlingSendEvent];
            b.as_bool()
        };
        let from_hidden_window = !window.is_null() && matches!(state_of(window), State::Hidden | State::Pending);
        Some((UserInput { kind, age_ms: (now - at) * 1000.0, in_send_event, from_hidden_window }, at.to_bits()))
    }
}

/// 숨은 창으로 사용자에게 준 마지막 입력 이벤트(이벤트 시각의 비트): 한 입력에 창을 둘 열지 않는다.
static LAST_USER_ASK: AtomicU64 = AtomicU64::new(0);
/// 프로필 선택 화면에서 고른 것으로 사용자에게 창을 준 마지막 숨은 창과 그때(밀리초).
static LAST_PICKER_ASK: Mutex<(usize, u64)> = Mutex::new((0, 0));

/// 선택 화면에서 고른 요청이 같은 숨은 창 `w`에 `USER_INPUT_MAX_AGE_MS` 안에 또 왔는가(아니면 지금 요청을 적는다).
fn picker_repeat(w: *mut AnyObject) -> bool {
    let now = now_ms();
    let mut last = LAST_PICKER_ASK.lock().unwrap_or_else(|e| e.into_inner());
    if last.0 == w as usize && now.saturating_sub(last.1) < USER_INPUT_MAX_AGE_MS as u64 {
        return true;
    }
    *last = (w as usize, now);
    false
}

/// 숨은 작업공간 창 `w`를 키 창으로 올리라는 요청이 사용자가 그 프로필의 창을 달라고 한 것이면(`user_asks_for_window`) 그 창은 숨긴 채 두고,
/// 같은 프로필의 사용자 창을 준다(`profiles::post_users_window_for`: 있으면 그 창을 앞으로, 없으면 그 프로필의 새 창). 그렇게 했으면 true.
fn give_user_a_window_instead(w: *mut AnyObject) -> bool {
    let current = current_user_input();
    let input = current.map(|(i, _)| i);
    let in_event = input.is_some_and(|i| i.in_send_event);
    // 크롬이 프로필 고르기로 올리는 창은 그 프로필의 탭 창뿐이다(`FindTabbedBrowser`). 숨은 팝업 창(작업공간 탭이 연 로그인 창 등)을 올리라는 요청은
    // 그 페이지의 `window.focus()` 같은 것이라, 선택 화면이 키 창이어도 사용자의 고르기로 보지 않는다(탭을 읽지 못하면 고르기로 보지 않는다)
    let picker_is_key = !in_event && standalone_chrome_window_is_key() && crate::handler::window_is_lone_popup(w as *mut c_void) == Some(false);
    if !user_asks_for_window(input, picker_is_key, agent_touched(w), REVEALING.load(Ordering::SeqCst)) {
        return false;
    }
    // 같은 입력의 요청이 또 오면(창을 올리는 길이 여럿이다) 이미 연 것으로 삼킨다. 선택 화면의 요청은 이벤트가 없으므로 같은 숨은 창에 잠시 안에 다시 온 요청을 삼킨다
    let repeat = match current {
        Some((_, at)) if in_event => LAST_USER_ASK.swap(at, Ordering::SeqCst) == at,
        _ => picker_repeat(w),
    };
    if repeat {
        return true;
    }
    let Some(browser) = crate::handler::a_browser_in_window(w as *mut c_void) else {
        LAST_USER_ASK.store(0, Ordering::SeqCst);
        *LAST_PICKER_ASK.lock().unwrap_or_else(|e| e.into_inner()) = (0, 0);
        return false;
    };
    tabripple_core::trace::log("hidden-ws: a user action asked to raise a hidden workspace window as its profile's window; left it hidden and gave the user a window of that profile");
    user_command();
    // 크롬은 창을 올린 바로 뒤에 고른 페이지(선택 화면의 "수정": 프로필 관리 화면)를 그 창에 열 수 있다: 지금 가장 새 탭 번호를 적어 그 뒤에 생긴 탭을 가린다.
    // 번호를 읽지 못하면 어느 탭도 그 페이지로 보지 않는다
    let newest = crate::handler::newest_browser_id().unwrap_or(i32::MAX);
    crate::profiles::post_users_window_for(browser, newest, !in_event);
    true
}

unsafe extern "C" fn make_key_and_order_front(this: *mut AnyObject, cmd: Sel, sender: *mut AnyObject) {
    // 이미 숨겨 둔 창인가(이 호출이 처음 표시라서 지금 숨김으로 정하는 창은 사용자가 고른 프로필의 창일 수 없다)
    let was_hidden = state_of(this) == State::Hidden;
    match classify(this) {
        State::Hidden => {
            // 사용자가 그 프로필의 창을 달라고 했다(프로필 메뉴 등): 숨은 창은 그대로 두고 사용자 창을 준다
            if was_hidden && give_user_a_window_instead(this) {
                return;
            }
            // key는 되지 않고 순서만 앞에 둔다
            note_hidden_activity_on(this);
            let _: () = unsafe { msg_send![this, orderFront: sender] };
            return;
        }
        // 정하는 동안은 투명한 채 순서만 앞에 두고, 사용자 창으로 정해지면 키 창으로 만든다
        State::Pending => {
            note_deferred(this, |d| d.wants_key = true);
            let _: () = unsafe { msg_send![this, orderFront: sender] };
            return;
        }
        _ => {}
    }
    if crate::testenv::hidden() {
        let _: () = unsafe { msg_send![this, orderFront: sender] };
        return;
    }
    if agent_raise_blocked(this) {
        return;
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, sender) };
    after_user_show(this);
}

/// 이 표시 호출 뒤의 앱 활성화를 막을 창인가: 숨김 창, 또는 예약이 기다리는 동안 첫 표시를 미룬 창(작업공간 창일 수 있다).
fn quiet_show(st: State) -> bool {
    st == State::Hidden || (st == State::Pending && waiting())
}

unsafe extern "C" fn order_front(this: *mut AnyObject, cmd: Sel, sender: *mut AnyObject) {
    if quiet_show(classify(this)) {
        note_hidden_activity_on(this);
    }
    if agent_raise_blocked(this) {
        return;
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, sender) };
    after_user_show(this);
}

unsafe extern "C" fn order_front_regardless(this: *mut AnyObject, cmd: Sel) {
    if quiet_show(classify(this)) {
        note_hidden_activity_on(this);
    }
    if agent_raise_blocked(this) {
        return;
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd) };
    after_user_show(this);
}

unsafe extern "C" fn order_window(this: *mut AnyObject, cmd: Sel, mode: isize, other: isize) {
    // NSWindowOut(0)은 숨기는 호출이라 분류하지 않는다
    if mode != 0 && quiet_show(classify(this)) {
        note_hidden_activity_on(this);
    }
    // NSWindowAbove(1)로 올리는 호출만 막는다(뒤로 보내는 호출은 그대로)
    if mode == 1 && agent_raise_blocked(this) {
        return;
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, isize, isize) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, mode, other) };
    if mode != 0 {
        after_user_show(this);
    }
}

// ---- 보안 입력(`secure_input`): 키 창이 아닌 창의 웹 콘텐츠가 비밀번호 칸의 보안 입력을 쥐고 남지 않게 ----

// 이 세 후크는 NSWindow에만 한 번 건다(`install`). 원래 구현을 미리 찾아 둔 값(`ORIG_*`)으로 바로 부르고 `next_impl`의 올라가던 자리를 쓰지 않는다:
// `makeFirstResponder:`는 원래 구현 안에서 같은 창에 다시 불린다(크로미움의 첫 응답자 콜백이 저장해 둔 뷰를 되돌린다). 크로미움의 창 클래스는 셋 다 덮어쓰지 않고,
// 덮어쓰는 AppKit 클래스는 상위 구현을 부르므로 NSWindow의 후크에 닿는다.
static ORIG_RESIGN_KEY: OnceLock<usize> = OnceLock::new();
static ORIG_BECOME_KEY: OnceLock<usize> = OnceLock::new();
static ORIG_MAKE_FIRST_RESPONDER: OnceLock<usize> = OnceLock::new();

unsafe extern "C" fn resign_key(this: *mut AnyObject, cmd: Sel) {
    // 크로미움이 키 창에서 물러난 것을 알기 전에(알림은 원래 구현이 보낸다): 그 뒤에는 크로미움이 보안 입력을 끄지 않는다
    crate::secure_input::will_resign_key(this);
    let f: unsafe extern "C" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(*ORIG_RESIGN_KEY.get().unwrap_or(&0)) };
    if (f as usize) != 0 {
        unsafe { f(this, cmd) }
    }
}

unsafe extern "C" fn become_key(this: *mut AnyObject, cmd: Sel) {
    // 원래 구현이 키 창이 되었다고 알리기 전에 내려놓았던 웹 콘텐츠를 되돌린다: 알림을 받은 크로미움이 포커스와 보안 입력을 평소처럼 다시 정한다
    crate::secure_input::will_become_key(this);
    let f: unsafe extern "C" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(*ORIG_BECOME_KEY.get().unwrap_or(&0)) };
    if (f as usize) != 0 {
        unsafe { f(this, cmd) }
    }
}

unsafe extern "C" fn make_first_responder(this: *mut AnyObject, cmd: Sel, responder: *mut AnyObject) -> Bool {
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool = unsafe { std::mem::transmute(*ORIG_MAKE_FIRST_RESPONDER.get().unwrap_or(&0)) };
    if (f as usize) == 0 {
        return Bool::NO;
    }
    // 원래 구현 전의 첫 응답자(값만 비교한다): 첫 응답자가 정말 바뀌었는지 `secure_input`이 본다
    let before: *mut AnyObject = unsafe { msg_send![this, firstResponder] };
    // 원래 구현이 도는 동안(안에서 다시 불린 것까지) `secure_input`은 첫 응답자를 바꾸지 않고 미뤄 둔다
    let ok = crate::secure_input::changing_first_responder(|| unsafe { f(this, cmd, responder) });
    // 키 창이 될 수 없는 창(숨긴 작업공간 창): 크롬이 탭에 포커스를 돌려주며 보안 입력을 켰으면 끄게 한다(맨 바깥 호출이 끝난 뒤)
    crate::secure_input::first_responder_changed(this, before, || !responder.is_null() && matches!(state_of(this), State::Hidden | State::Pending));
    ok
}

// 웹 콘텐츠 뷰(`RenderWidgetHostViewCocoa`)의 `setTextInputType:`: 크로미움이 입력 상태를 바꿀 때마다 부른다. 뷰가 비밀번호 칸을 떠났는지 `secure_input`이 적는다.
// 크로미움의 클래스에 한 번 건다(`install`, CEF 프레임워크가 올라온 뒤라 클래스가 있다). 이 메서드를 덮어쓰는 하위 클래스는 없다.
static ORIG_SET_TEXT_INPUT_TYPE: OnceLock<usize> = OnceLock::new();

unsafe extern "C" fn set_text_input_type(this: *mut AnyObject, cmd: Sel, input_type: i32) {
    // `ui::TextInputType`은 범위 없는 C++ 열거형(`@encode`는 `i`)이다
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, i32) = unsafe { std::mem::transmute(*ORIG_SET_TEXT_INPUT_TYPE.get().unwrap_or(&0)) };
    crate::secure_input::text_input_type_changing(this, input_type, || {
        if (f as usize) != 0 {
            unsafe { f(this, cmd, input_type) }
        }
    });
}

unsafe extern "C" fn set_is_visible(this: *mut AnyObject, cmd: Sel, visible: Bool) {
    if visible.as_bool() && quiet_show(classify(this)) {
        note_hidden_activity_on(this);
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, Bool) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, visible) };
    if visible.as_bool() {
        after_user_show(this);
    }
}

unsafe extern "C" fn set_alpha(this: *mut AnyObject, cmd: Sel, alpha: f64) {
    // 장막이 덮은 사용자 창(끝내는 중, 되살리는 중)은 바란 값을 적어 두고 투명하게 둔다(`veil.rs`)
    let a = if crate::testenv::hidden() {
        0.0
    } else if let Some(a) = crate::veil::alpha_for(this, alpha) {
        a
    } else {
        match state_of(this) {
            State::Hidden => 0.0,
            State::Pending => {
                note_deferred(this, |d| d.alpha = alpha);
                0.0
            }
            _ => alpha,
        }
    };
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, f64) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, a) }
}

unsafe extern "C" fn set_ignores_mouse(this: *mut AnyObject, cmd: Sel, ignore: Bool) {
    let v = if crate::testenv::hidden() {
        Bool::YES
    } else if let Some(v) = crate::veil::ignores_for(this, ignore.as_bool()) {
        Bool::new(v)
    } else {
        match state_of(this) {
            State::Hidden => Bool::YES,
            State::Pending => {
                note_deferred(this, |d| d.ignores = ignore.as_bool());
                Bool::YES
            }
            _ => ignore,
        }
    };
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, Bool) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, v) }
}

unsafe extern "C" fn set_collection_behavior(this: *mut AnyObject, cmd: Sel, bits: usize) {
    let st = state_of(this);
    if st == State::Pending {
        note_deferred(this, |d| d.behavior = bits);
    }
    let v = behavior_for(st, bits);
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, usize) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, v) }
}

/// 빨간 닫기 버튼과 최소화는 작업공간 창을 닫지 않고 다시 숨긴다. 숨겨진 창에는 아무 일도 하지 않는다.
unsafe extern "C" fn perform_close(this: *mut AnyObject, cmd: Sel, sender: *mut AnyObject) {
    tabripple_core::trace::log(format!("hidden-ws: performClose/miniaturize called, window is {}", state_name(this)));
    match state_of(this) {
        State::Hidden => {}
        State::Shown | State::TakenOver => {
            tabripple_core::trace::log("hidden-ws: close button hides the workspace window again");
            conceal(this);
            crate::agent_ui::window_hidden(this);
        }
        _ => {
            let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) = unsafe { std::mem::transmute(n.imp) };
            unsafe { f(this, cmd, sender) }
        }
    }
}

/// 창의 델리게이트가 닫기를 물을 때(빨간 단추가 `performClose:`를 거쳐 오는 길): 보이는 작업공간 창이면 닫지 않고 다시 숨긴다.
unsafe extern "C" fn window_should_close(this: *mut AnyObject, cmd: Sel, sender: *mut AnyObject) -> Bool {
    tabripple_core::trace::log(format!("hidden-ws: windowShouldClose: asked for a {} window", state_name(sender)));
    if matches!(state_of(sender), State::Shown | State::TakenOver) {
        tabripple_core::trace::log("hidden-ws: close button hides the workspace window again");
        conceal(sender);
        crate::agent_ui::window_hidden(sender);
        return Bool::NO;
    }
    let n = unsafe { next_impl(this, cmd) };
    if n.imp == 0 {
        return Bool::YES;
    }
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, sender) }
}

/// 크로미움의 창 닫기 명령(Cmd+Shift+W)이 이 창에 왔다: 보이는 작업공간 창이면 닫지 않고 다시 숨기고 true(명령을 막는다). 앱을 끝내는 중이면 막지 않는다.
pub fn hide_instead_of_close(w: *mut AnyObject) -> bool {
    if w.is_null() || !matches!(state_of(w), State::Shown | State::TakenOver) || crate::handler::quit_requested() {
        return false;
    }
    tabripple_core::trace::log("hidden-ws: the close-window command on a shown workspace window hides it instead");
    tabripple_core::trace::log("hidden-ws: close button hides the workspace window again");
    conceal(w);
    crate::agent_ui::window_hidden(w);
    true
}

/// `close`: 손쉬운 사용의 닫기(닫기 단추의 AXPress)는 `performClose:`·`windowShouldClose:`를 거치지 않고 창을 바로 닫는다. 보이는 작업공간 창이면 닫지 않고 다시 숨긴다.
/// 진짜로 닫는 길은 그대로 둔다: 앱을 끝내는 중이거나, 창에 탭이 하나도 남지 않았을 때(작업공간을 끝냈거나 마지막 탭을 닫았거나 다른 창으로 옮겼다:
/// 크로미움은 탭 줄이 비면 그 창을 `close`로 닫는다). 창의 탭을 읽지 못하면 닫는다(크로미움이 닫으려는 창을 붙잡아 두지 않는다).
unsafe extern "C" fn window_close(this: *mut AnyObject, cmd: Sel) {
    // 첫 표시를 미루던 창이 닫힌다: 더 정하지 않는다(닫힌 창을 사용자 창으로 다시 앞에 두지 않게)
    if state_of(this) == State::Pending {
        deferred().retain(|(p, _)| *p != this as usize);
    }
    if matches!(state_of(this), State::Shown | State::TakenOver) && !crate::handler::quit_requested() && crate::handler::urls_in_window(this as *mut c_void).is_some_and(|u| !u.is_empty()) {
        tabripple_core::trace::log("hidden-ws: close (accessibility or direct) on a shown workspace window that still holds tabs: hiding it instead");
        tabripple_core::trace::log("hidden-ws: close button hides the workspace window again");
        conceal(this);
        crate::agent_ui::window_hidden(this);
        return;
    }
    // 장막이 덮어 둔 창이 닫힌다: 기록을 버린다(닫힌 창을 걷지 않고, 같은 주소에 새로 만들어진 창을 덮인 창으로 보지 않게)
    crate::veil::forget(this);
    // 직접 조작 중에 마지막 탭이 닫혀 창이 진짜로 닫힌다: 옛 자리 기록을 버리고 덮는 화면에 알린다(닫힌 창을 다시 숨기거나 옮기지 않게)
    if state_of(this) == State::TakenOver || taken_over_frames().iter().any(|(p, _)| *p == this as usize) {
        taken_over_frames().retain(|(p, _)| *p != this as usize);
        crate::agent_ui::taken_over_window_closed(this);
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd) }
}

unsafe extern "C" fn toggle_full_screen(this: *mut AnyObject, cmd: Sel, sender: *mut AnyObject) {
    if matches!(state_of(this), State::Hidden | State::Shown | State::TakenOver) {
        return;
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, sender) }
}

unsafe extern "C" fn add_child(this: *mut AnyObject, cmd: Sel, child: *mut AnyObject, ordered: isize) {
    if state_of(this) == State::Hidden && state_of(child) == State::Unclassified {
        set_state(child, State::Hidden);
        if let Some(ws) = owner_of(this) {
            set_owner(child, &ws);
        }
        apply_hidden(child);
    }
    let n = unsafe { next_impl(this, cmd) };
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, isize) = unsafe { std::mem::transmute(n.imp) };
    unsafe { f(this, cmd, child, ordered) }
}

/// 창이 표시된 뒤: 사용자 창이면 표시기를 붙인다(`agent_ui`). 팝업이면 현재 Space에 나왔으니 Space를 따라다니지 않게 옮겨 오는 비트를 거둔다.
fn after_user_show(w: *mut AnyObject) {
    match state_of(w) {
        State::User => crate::agent_ui::user_window_shown(w),
        State::Popup => {
            // SAFETY: 표준 NSWindow 메시지, 메인 스레드.
            unsafe {
                let b: usize = msg_send![w, collectionBehavior];
                if b & cb::MOVE_TO_ACTIVE_SPACE != 0 {
                    let _: () = msg_send![w, setCollectionBehavior: cb::POPUP];
                }
            }
        }
        _ => {}
    }
}

// ---- 앱 활성화 ----

static ORIG_ACTIVATE_IGNORING: OnceLock<usize> = OnceLock::new();
static ORIG_APP_ACTIVATE: OnceLock<usize> = OnceLock::new();
static ORIG_RUNNING_OPTIONS: OnceLock<usize> = OnceLock::new();
static ORIG_RUNNING_ACTIVATE: OnceLock<usize> = OnceLock::new();

/// 앱이 사용자에게 답을 받으려고 스스로 앞으로 나오는 중(확인 창·종료 확인). 이때의 활성화는 막지 않는다.
static USER_ACTIVATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 사용자가 답해야 하는 창(에이전트 승인·동의 확인, 종료 확인)을 띄우며 앱을 앞으로 가져온다(메인 스레드). 숨은 작업공간 창 때문에 막는 활성화 차단을 지나간다.
pub fn activate_app_for_user(app: &AnyObject) {
    USER_ACTIVATION.store(true, Ordering::SeqCst);
    // SAFETY: 표준 NSApplication 메시지, 메인 스레드.
    unsafe {
        let _: () = msg_send![app, activateIgnoringOtherApps: true];
    }
    USER_ACTIVATION.store(false, Ordering::SeqCst);
}

/// 사용자가 앱에 직접 시킨 일(독 메뉴·메뉴의 새 창, 창이 없을 때 독 아이콘으로 다시 열기, 다른 앱이 보낸 주소 열기)이 앱을 앞으로 가져오는 동안.
/// 이 사이의 활성화는 막지 않는다: 같은 때 숨은 작업공간 창 때문에 건 막기(`SUPPRESS_UNTIL`, 에이전트의 탭 고르기)가 사용자의 명령을 삼키지 않게.
static USER_COMMAND_UNTIL: AtomicU64 = AtomicU64::new(0);
/// 사용자의 명령이 새 창·새 탭을 만들고 크로미움이 앱 활성화를 요청할 때까지 넉넉히 기다리는 시간.
const USER_COMMAND_MS: u64 = 2000;

/// 사용자가 앱에 직접 시킨 일을 시작한다(메인 스레드): 지금부터 `USER_COMMAND_MS` 동안의 앱 활성화는 막지 않는다.
pub fn user_command() {
    USER_COMMAND_UNTIL.store(now_ms() + USER_COMMAND_MS, Ordering::SeqCst);
}

/// 앱이 작업공간 창을 만드는 동기 호출(`creating_workspace_window`) 안의 깊이. 0이면 아니다.
static CREATING: AtomicU64 = AtomicU64::new(0);

/// 앱이 에이전트의 작업공간 창을 만드는 동기 호출 `f`(`profiles::create_browser`의 `browser_host_create_browser_sync`)를 감싼다(UI 스레드).
/// 크롬 스타일 창은 만들기 호출 안에서 탭을 넣기 전에 먼저 보인다(CEF `ChromeBrowserHostImpl::CreateBrowser` → `BrowserView::Show`).
/// 그때 크로미움은 창을 앞에 두기 전에 앱부터 활성화한다(`NativeWidgetNSWindowBridge::SetVisibilityState`: `activateIgnoringOtherApps:` 다음에
/// `makeKeyAndOrderFront:`). 그 순간 창에는 아직 탭이 없어 예약의 창인지 알 수 없고(`upcoming_workspace_window`), 숨김 판정(`classify`)은 그 뒤의
/// `makeKeyAndOrderFront:`에서야 돈다. 그래서 이 호출 안에서 들어오는 앱 활성화는 모두 막는다: 이 길로 만드는 창은 언제나 에이전트의 숨은 작업공간 창이다.
/// 호출이 끝난 뒤에도 잠시(`SUPPRESS_MS`) 막는다(만든 직후 크로미움이 이어서 요청하는 활성화).
pub fn creating_workspace_window<R>(f: impl FnOnce() -> R) -> R {
    struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            CREATING.fetch_sub(1, Ordering::SeqCst);
            note_hidden_activity();
        }
    }
    CREATING.fetch_add(1, Ordering::SeqCst);
    let _scope = Scope;
    f()
}

fn suppressed() -> bool {
    // 사용자가 답해야 하는 창(승인·종료 확인)을 띄우는 활성화는 언제나 지나간다
    if USER_ACTIVATION.load(Ordering::SeqCst) {
        return false;
    }
    // 앱이 에이전트의 작업공간 창을 만드는 중: 그 창이 일으킨 활성화다. 사용자가 조금 전에 시킨 일(`user_command`)의 여유 안이어도 막는다
    if CREATING.load(Ordering::SeqCst) > 0 {
        let n = SUPPRESSED.fetch_add(1, Ordering::SeqCst) + 1;
        tabripple_core::trace::log(format!("hidden-ws: app activation while the app creates a workspace window was suppressed (#{n})"));
        return true;
    }
    // 막는 것은 숨은 작업공간 창이 일으킨 활성화뿐이다: 숨은 창을 앞에 두는 호출 바로 뒤에 들어온 요청.
    // 에이전트 명령이 실행 중이라는 것만으로는 막지 않는다: 그 명령이 기다리는 승인 창이 앞으로 나오지 못하게 된다.
    // 사용자가 앱에 직접 시킨 일(`user_command`)의 활성화는 같은 때 숨은 창의 막기가 걸려 있어도 지나간다
    if REVEALING.load(Ordering::SeqCst) || now_ms() < USER_COMMAND_UNTIL.load(Ordering::SeqCst) {
        return false;
    }
    // 에이전트가 작업공간 탭을 고르는 중(크로미움이 그 창과 앱을 앞으로 올리려 한다)이면 숨은 창이든 열어 둔 창이든 앱을 활성화하지 않는다
    if now_ms() < SUPPRESS_UNTIL.load(Ordering::SeqCst) || tabripple_agent::quiet_activation(QUIET_GRACE_MS) {
        let n = SUPPRESSED.fetch_add(1, Ordering::SeqCst) + 1;
        tabripple_core::trace::log(format!("hidden-ws: app activation caused by a workspace window was suppressed (#{n})"));
        return true;
    }
    // 크로미움은 새 창(작업공간 탭이 연 팝업 등)을 앞에 두기 전에 먼저 앱 활성화를 요청한다: 그 순간 아직 처음 표시되지 않은 창을 지금 정해 보고, 작업공간 창이면 막는다
    if upcoming_workspace_window() {
        note_hidden_activity();
        let n = SUPPRESSED.fetch_add(1, Ordering::SeqCst) + 1;
        tabripple_core::trace::log(format!("hidden-ws: app activation asked for a workspace window about to be shown was suppressed (#{n})"));
        return true;
    }
    false
}

/// 아직 처음 표시되지 않은 창 하나가 지금 들어온 앱 활성화 요청을 막게 하는가. 탭을 읽을 수 있으면 지금 정해 보고(`hidden_if_decided`) 숨김 창이면 막는다.
/// 탭을 아직 읽을 수 없으면 정하지 않고(첫 표시 때 정한다), 창을 기다리는 예약이 살아 있을 때(`waiting`)만 막는다: 크롬 스타일 창은 탭을 넣기 전에 먼저 보이며
/// 앱부터 활성화하므로 그 순간의 예약의 창은 탭이 없다. 예약이 없으면 그런 창은 사용자의 창이라 막지 않는다.
fn upcoming_blocks(readable: bool, waiting: bool, hidden_if_decided: impl FnOnce() -> bool) -> bool {
    if readable {
        hidden_if_decided()
    } else {
        waiting
    }
}

/// 아직 처음 표시되지 않은(정하지 않은) 최상위 창 가운데 탭을 읽을 수 있는 창을 지금 정한다(첫 표시 전 판정과 같다). 작업공간 창이 있었으면 true.
/// 탭을 아직 읽을 수 없는 창은 건드리지 않되, 창을 기다리는 예약이 살아 있으면 그 예약의 창일 수 있어 true(`upcoming_blocks`). 메인 스레드에서만 본다.
fn upcoming_workspace_window() -> bool {
    // SAFETY: 표준 NSThread·NSApplication·NSArray·NSWindow 메시지.
    unsafe {
        let main: Bool = msg_send![class!(NSThread), isMainThread];
        if !main.as_bool() {
            return false;
        }
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        if windows.is_null() {
            return false;
        }
        let n: usize = msg_send![windows, count];
        let mut found = false;
        for i in 0..n {
            let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
            if w.is_null() || state_of(w) != State::Unclassified {
                continue;
            }
            let visible: Bool = msg_send![w, isVisible];
            let parent: *mut AnyObject = msg_send![w, parentWindow];
            let panel: Bool = msg_send![w, isKindOfClass: class!(NSPanel)];
            let mask: usize = msg_send![w, styleMask];
            if visible.as_bool() || !parent.is_null() || panel.as_bool() || mask & 1 == 0 {
                continue;
            }
            let urls = crate::handler::urls_in_window(w as *mut c_void);
            if upcoming_blocks(readable(urls.as_deref(), expecting()), waiting(), || classify(w) == State::Hidden) {
                found = true;
            }
        }
        found
    }
}

/// 에이전트가 작업공간 창 안에서 크롬 명령(새 탭 등)을 실행하기 직전에 부른다: 크로미움은 그 창을 앞으로 올리며 먼저 앱 활성화를 요청하므로 미리 막아 둔다.
pub fn expect_activity_in(w: *mut AnyObject) {
    if !w.is_null() && matches!(state_of(w), State::Hidden | State::Shown | State::TakenOver | State::Popup) {
        note_hidden_activity();
        // 에이전트가 바로 이 창을 다룬다: 이 창을 올리라는 요청을 사용자의 프로필 고르기로 보지 않는다(`agent_touched`)
        touch_window(w);
    }
}

unsafe extern "C" fn app_activate_ignoring(this: *mut AnyObject, cmd: Sel, flag: Bool) {
    if suppressed() {
        return;
    }
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, Bool) = unsafe { std::mem::transmute(*ORIG_ACTIVATE_IGNORING.get().unwrap_or(&0)) };
    if (f as usize) != 0 {
        unsafe { f(this, cmd, flag) }
    }
}

unsafe extern "C" fn app_activate(this: *mut AnyObject, cmd: Sel) {
    if suppressed() {
        return;
    }
    let f: unsafe extern "C" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(*ORIG_APP_ACTIVATE.get().unwrap_or(&0)) };
    if (f as usize) != 0 {
        unsafe { f(this, cmd) }
    }
}

unsafe extern "C" fn running_activate_options(this: *mut AnyObject, cmd: Sel, options: usize) -> Bool {
    if suppressed() {
        return Bool::NO;
    }
    let f: unsafe extern "C" fn(*mut AnyObject, Sel, usize) -> Bool = unsafe { std::mem::transmute(*ORIG_RUNNING_OPTIONS.get().unwrap_or(&0)) };
    if (f as usize) == 0 {
        return Bool::NO;
    }
    unsafe { f(this, cmd, options) }
}

unsafe extern "C" fn running_activate(this: *mut AnyObject, cmd: Sel) {
    if suppressed() {
        return;
    }
    let f: unsafe extern "C" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(*ORIG_RUNNING_ACTIVATE.get().unwrap_or(&0)) };
    if (f as usize) != 0 {
        unsafe { f(this, cmd) }
    }
}

unsafe fn replace_app(cls: *const AnyClass, s: Sel, repl: *const c_void, slot: &OnceLock<usize>) {
    let m = unsafe { class_getInstanceMethod(cls, s) };
    if m.is_null() {
        return;
    }
    let old = unsafe { method_setImplementation(m, repl) };
    let _ = slot.set(old as usize);
}

/// 앱이 시작할 때 한 번(메인 스레드, CEF 초기화 전, 시험용 활성화 차단 뒤). 이후 만들어지는 모든 창 클래스가 후크된다.
pub fn install() {
    // SAFETY: 교체 함수는 각각 바꾸는 메서드와 같은 서명이다.
    unsafe {
        let window = class!(NSWindow) as *const AnyClass;
        let m = class_getInstanceMethod(window, sel!(initWithContentRect:styleMask:backing:defer:screen:));
        if !m.is_null() {
            let old = method_setImplementation(m, window_init as *const c_void);
            table().insert((window as usize, sel_key(sel!(initWithContentRect:styleMask:backing:defer:screen:))), old as usize);
        }
        // NSWindow 자신과 이미 있는 창의 클래스도 후크한다
        hooks!(window);
        // 보안 입력 후크는 NSWindow에만, 원래 구현을 한 번 찾아 둔다(`make_first_responder` 위의 설명)
        replace_app(window, sel!(resignKeyWindow), resign_key as *const c_void, &ORIG_RESIGN_KEY);
        replace_app(window, sel!(becomeKeyWindow), become_key as *const c_void, &ORIG_BECOME_KEY);
        replace_app(window, sel!(makeFirstResponder:), make_first_responder as *const c_void, &ORIG_MAKE_FIRST_RESPONDER);
        match AnyClass::get(c"RenderWidgetHostViewCocoa") {
            Some(web) => replace_app(web as *const AnyClass, sel!(setTextInputType:), set_text_input_type as *const c_void, &ORIG_SET_TEXT_INPUT_TYPE),
            // 없으면 비밀번호 칸을 떠난 뒤의 보안 입력은 놓친다(지금 비밀번호 칸인 것은 그대로 잡는다)
            None => tabripple_core::trace::log("hidden-ws: RenderWidgetHostViewCocoa not loaded; secure-input input-state hook not installed"),
        }
        replace_app(class!(NSApplication), sel!(activateIgnoringOtherApps:), app_activate_ignoring as *const c_void, &ORIG_ACTIVATE_IGNORING);
        replace_app(class!(NSApplication), sel!(activate), app_activate as *const c_void, &ORIG_APP_ACTIVATE);
        replace_app(class!(NSRunningApplication), sel!(activateWithOptions:), running_activate_options as *const c_void, &ORIG_RUNNING_OPTIONS);
        replace_app(class!(NSRunningApplication), sel!(activate), running_activate as *const c_void, &ORIG_RUNNING_ACTIVATE);
    }
    tabripple_core::trace::log("hidden-ws: per-window policy installed");
}

// ---- 보이기·숨기기 ----

/// 작업공간 창을 사용자에게 보인다(메인 스레드). `near`는 사용자가 누른 사용자 창(표시기가 있는 창): 그 창이 있는 화면, 현재 Space에 놓는다.
/// 2026-11-20부터 표시기는 이것을 부르지 않는다(누르면 사용자 창을 덮는 작업공간 화면을 연다, `agent_ui::open_overlay`). 창을 보이는 길이 다시 필요할 때를 위해 남긴다.
#[allow(dead_code)]
pub fn reveal(w: *mut AnyObject, near: *mut AnyObject) {
    // 작업공간 창으로 정해진 창만 작업공간 창으로 보인다. 사용자 창은 어떤 경우에도 이 상태가 되지 않는다(닫기 버튼이 그 창을 숨기게 된다)
    if owner_of(w).is_none() || !matches!(state_of(w), State::Hidden | State::Shown) {
        tabripple_core::trace::log(format!("hidden-ws: refused to reveal a window that is not a workspace window ({})", state_name(w)));
        return;
    }
    set_state(w, State::Shown);
    // SAFETY: 표준 NSWindow 메시지, 메인 스레드.
    unsafe {
        let mini: Bool = msg_send![w, isMiniaturized];
        if mini.as_bool() {
            let _: () = msg_send![w, deminiaturize: std::ptr::null_mut::<AnyObject>()];
        }
        let _: () = msg_send![w, setCollectionBehavior: cb::SHOWN | cb::MOVE_TO_ACTIVE_SPACE];
        let _: () = msg_send![w, setExcludedFromWindowsMenu: false];
        let _: () = msg_send![w, setIgnoresMouseEvents: false];
        let _: () = msg_send![w, setHasShadow: true];
        // 사용자 창이 있는 화면의 보이는 영역 안으로 놓는다
        if !near.is_null() {
            let nf: NSRect = msg_send![near, frame];
            let screen: *mut AnyObject = msg_send![near, screen];
            let mut f: NSRect = msg_send![w, frame];
            let vf: NSRect = if screen.is_null() { nf } else { msg_send![screen, visibleFrame] };
            f.size.width = f.size.width.min(vf.size.width - 20.0).max(400.0);
            f.size.height = f.size.height.min(vf.size.height - 20.0).max(300.0);
            let mut x = nf.origin.x + 30.0;
            let mut y = nf.origin.y + nf.size.height - f.size.height - 30.0;
            x = x.min(vf.origin.x + vf.size.width - f.size.width).max(vf.origin.x);
            y = y.min(vf.origin.y + vf.size.height - f.size.height).max(vf.origin.y);
            f.origin = NSPoint { x, y };
            let _: () = msg_send![w, setFrame: f, display: true];
        }
        let _: () = msg_send![w, setAlphaValue: 1.0f64];
        // 사용자가 고른 보이기: 에이전트가 같은 때 탭을 고르는 중이어도 막지 않는다
        REVEALING.store(true, Ordering::SeqCst);
        let _: () = msg_send![w, makeKeyAndOrderFront: std::ptr::null_mut::<AnyObject>()];
        REVEALING.store(false, Ordering::SeqCst);
        let _: () = msg_send![w, setCollectionBehavior: cb::SHOWN];
    }
    unsafe {
        let f: NSRect = msg_send![w, frame];
        let b: usize = msg_send![w, collectionBehavior];
        tabripple_core::trace::log(format!("hidden-ws: shown window frame ({:.0}, {:.0}) {:.0}x{:.0}, collectionBehavior=0x{b:x}", f.origin.x, f.origin.y, f.size.width, f.size.height));
    }
    // 창 번호는 시스템 창 목록(CGWindowID)과 같다: 시험이 사용자 창이 여기에 끼지 않았는지 본다
    let number: isize = unsafe { msg_send![w, windowNumber] };
    tabripple_core::trace::log(format!("hidden-ws: workspace window shown ({}, window #{number})", class_name(w)));
    // 숨어 있는 동안 막아 둔 이탈 확인(`beforeunload`)은 사용자가 보게 됐으니 "머물기"로 답한다
    crate::quit::cancel_suppressed_unloads_in(w);
}

/// 작업공간 창을 다시 숨긴다(메인 스레드). 창은 닫지 않는다: 페이지와 실행 상태가 그대로 남는다.
pub fn conceal(w: *mut AnyObject) {
    set_state(w, State::Hidden);
    apply_hidden(w);
    // SAFETY: 표준 NSWindow 메시지.
    unsafe {
        let key: Bool = msg_send![w, isKeyWindow];
        if key.as_bool() {
            // 키 창이었다면 사용자 창에 키를 돌려준다
            let _: () = msg_send![w, resignKeyWindow];
        }
    }
    tabripple_core::trace::log(format!("hidden-ws: workspace window hidden again ({})", class_name(w)));
}

// ---- 직접 조작(조종권을 사용자가 가졌다) ----
//
// 사용자가 조종권 막대에서 '직접 조작하기'를 누르거나, 에이전트가 넘겨주거나, 권한 요청 창이 뜨면 사용자는 작업공간의 진짜 페이지를 조작해야 한다
// (한글 입력기, 선택 목록, 파일 고르기, 권한 말풍선, 보안 문자 끌기). 화면 받기로는 할 수 없으므로 숨은 창 자체를 덮은 사용자 창 자리에 그대로 띄운다.
// 창은 그 자리·크기로 옮기고 그 창 바로 위에 두며, 현재 Space로 가져온다(Space를 바꾸지 않는다). 사용자가 직접 고른 때(또는 덮는 화면을 보고 있을 때)
// 앱이 앞에 있으면 키 창으로 만든다. 숨어 있던 자식 창(권한 말풍선 같은 것)과 그 작업공간의 팝업 창도 함께 보이고, 돌려줄 때 다시 숨긴다.
// 직접 조작 중에 새로 뜬 그 작업공간의 팝업은 처음부터 보인다(`Popup`). 원래 자리는 적어 두었다가 돌려줄 때 되돌린다.

static TAKEN_OVER_FRAMES: Mutex<Vec<(usize, NSRect)>> = Mutex::new(Vec::new());

fn taken_over_frames() -> std::sync::MutexGuard<'static, Vec<(usize, NSRect)>> {
    TAKEN_OVER_FRAMES.lock().unwrap_or_else(|e| e.into_inner())
}

/// 창 `w`의 자식 창들(시트 포함).
unsafe fn children_of(w: *mut AnyObject) -> Vec<*mut AnyObject> {
    let mut out = Vec::new();
    unsafe {
        let list: *mut AnyObject = msg_send![w, childWindows];
        if !list.is_null() {
            let n: usize = msg_send![list, count];
            for i in 0..n {
                out.push(msg_send![list, objectAtIndex: i]);
            }
        }
        let sheet: *mut AnyObject = msg_send![w, attachedSheet];
        if !sheet.is_null() && !out.contains(&sheet) {
            out.push(sheet);
        }
    }
    out
}

/// 작업공간 창 `w`를 사용자 창 `cover`의 자리에 그대로 띄운다(메인 스레드). 숨은 작업공간 창만 띄운다: 사용자 창, 아직 정하지 않은 창은 띄우지 않는다.
/// 이미 띄운 창이면 자리만 다시 맞춘다. 띄우지 못하면 이유를 돌려주고 창은 숨긴 채 둔다.
/// `make_key`일 때만(사용자가 '직접 조작하기'를 눌렀거나 덮는 화면을 보고 있다, `agent_ui::take_over_makes_key`) 앱이 앞에 있으면 키 창으로 만든다. 앱은 활성화하지 않는다.
/// 같은 작업공간의 숨은 팝업 창(로그인 창 같은 것)도 함께 보인다(`reveal_popups_of`).
pub fn take_over_show(w: *mut AnyObject, cover: *mut AnyObject, make_key: bool) -> Result<(), &'static str> {
    if w.is_null() || cover.is_null() || w == cover {
        return Err("no window");
    }
    if owner_of(w).is_none() || !matches!(state_of(w), State::Hidden | State::TakenOver) {
        tabripple_core::trace::log(format!("hidden-ws: refused to take over a window that is not a hidden workspace window ({})", state_name(w)));
        return Err("not a hidden workspace window");
    }
    // SAFETY: 표준 NSWindow·NSApplication 메시지, 메인 스레드.
    unsafe {
        let target: NSRect = msg_send![cover, frame];
        let first = state_of(w) == State::Hidden;
        if first {
            let old: NSRect = msg_send![w, frame];
            let mut saved = taken_over_frames();
            if !saved.iter().any(|(p, _)| *p == w as usize) {
                saved.push((w as usize, old));
            }
        }
        set_state(w, State::TakenOver);
        let _: () = msg_send![w, setCollectionBehavior: cb::TAKEN_OVER | cb::MOVE_TO_ACTIVE_SPACE];
        let _: () = msg_send![w, setIgnoresMouseEvents: false];
        // 덮은 사용자 창이 이미 그림자를 그린다: 겹친 그림자로 테두리가 진해 보이지 않게
        let _: () = msg_send![w, setHasShadow: false];
        let _: () = msg_send![w, setFrame: target, display: true];
        for c in children_of(w) {
            if state_of(c) == State::Hidden {
                set_state(c, State::User);
                let _: () = msg_send![c, setIgnoresMouseEvents: false];
                let _: () = msg_send![c, setAlphaValue: 1.0f64];
            }
        }
        let _: () = msg_send![w, setAlphaValue: 1.0f64];
        let n: isize = msg_send![cover, windowNumber];
        REVEALING.store(true, Ordering::SeqCst);
        // NSWindowAbove: 덮은 창 바로 위. 앱을 활성화하지 않는다(앱이 뒤에 있으면 사용자가 누를 때 앞으로 온다)
        let _: () = msg_send![w, orderWindow: 1isize, relativeTo: n];
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let active: Bool = msg_send![app, isActive];
        let keyed = make_key && active.as_bool();
        if keyed {
            let _: () = msg_send![w, makeKeyWindow];
        }
        REVEALING.store(false, Ordering::SeqCst);
        let _: () = msg_send![w, setCollectionBehavior: cb::TAKEN_OVER];
        let visible: Bool = msg_send![w, isVisible];
        let here: Bool = msg_send![w, isOnActiveSpace];
        let number: isize = msg_send![w, windowNumber];
        tabripple_core::trace::log(format!(
            "hidden-ws: workspace window taken over in place of a user window (window #{number}, visible {}, on the active space {}, key {keyed})",
            visible.as_bool(),
            here.as_bool(),
        ));
        if !visible.as_bool() {
            take_over_end(w);
            return Err("the window did not appear");
        }
    }
    if let Some(ws) = owner_of(w) {
        reveal_popups_of(&ws, w);
    }
    // 숨어 있는 동안 막아 둔 이탈 확인(`beforeunload`)은 사용자가 보게 됐으니 "머물기"로 답한다
    crate::quit::cancel_suppressed_unloads_in(w);
    Ok(())
}

/// 작업공간 `ws`의 창 가운데 지금 직접 조작 중인 창(`TakenOver`).
fn taken_over_window_of(ws: &str) -> Option<*mut AnyObject> {
    app_windows().into_iter().find(|w| state_of(*w) == State::TakenOver && owner_of(*w).as_deref() == Some(ws))
}

/// 앱의 모든 창(메인 스레드).
fn app_windows() -> Vec<*mut AnyObject> {
    // SAFETY: 표준 NSApplication·NSArray 메시지, 메인 스레드.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        if windows.is_null() {
            return Vec::new();
        }
        let n: usize = msg_send![windows, count];
        (0..n).map(|i| msg_send![windows, objectAtIndex: i]).filter(|w: &*mut AnyObject| !w.is_null()).collect()
    }
}

/// 직접 조작 중에 보이는 팝업 창의 자리: 크로미움이 고른 자리가 직접 조작 창과 겹치고 화면의 보이는 영역 안에 다 들면 그대로 둔다.
/// 아니면(다른 화면, 화면 밖, 숨은 창의 옛 자리 근처) 직접 조작 창 가운데에 놓는다. 크기는 보이는 영역보다 크지 않게 줄이고, 언제나 보이는 영역 안에 둔다.
fn popup_frame(popup: NSRect, host: NSRect, visible: NSRect) -> NSRect {
    let w = popup.size.width.min(visible.size.width).max(1.0);
    let h = popup.size.height.min(visible.size.height).max(1.0);
    let inside = popup.origin.x >= visible.origin.x
        && popup.origin.y >= visible.origin.y
        && popup.origin.x + popup.size.width <= visible.origin.x + visible.size.width
        && popup.origin.y + popup.size.height <= visible.origin.y + visible.size.height;
    let overlaps = popup.origin.x < host.origin.x + host.size.width
        && host.origin.x < popup.origin.x + popup.size.width
        && popup.origin.y < host.origin.y + host.size.height
        && host.origin.y < popup.origin.y + popup.size.height;
    if inside && overlaps && w == popup.size.width && h == popup.size.height {
        return popup;
    }
    let x = host.origin.x + (host.size.width - w) / 2.0;
    let y = host.origin.y + (host.size.height - h) / 2.0;
    let x = x.min(visible.origin.x + visible.size.width - w).max(visible.origin.x);
    let y = y.min(visible.origin.y + visible.size.height - h).max(visible.origin.y);
    NSRect { origin: NSPoint { x: x.round(), y: y.round() }, size: objc2_foundation::NSSize { width: w, height: h } }
}

/// 창 `w`를 작업공간 `ws`의 팝업으로 사용자에게 보인다(메인 스레드): 직접 조작 창 `host` 위·근처에 평소 창처럼. `order`면 지금 `host` 바로 위에 둔다
/// (이미 있던 숨은 팝업). 새 창은 크로미움이 곧 앞에 두므로 순서는 건드리지 않는다. 키 창으로 만들지 않는다: 새 팝업은 크로미움이, 있던 팝업은 사용자가 누를 때 된다.
/// 덮은 사용자 창이 전체 화면이면 직접 조작 창은 그 Space에 있다: 팝업도 그 Space에 나오도록 전체 화면 보조 창으로 두고(`cb::POPUP`),
/// 보이는 순간에는 현재 Space로 옮겨 오게 한다(사용자의 Space는 바꾸지 않는다). 옮겨 오는 비트는 보인 뒤에 거둔다(`after_user_show`).
fn show_as_popup(w: *mut AnyObject, ws: &str, host: *mut AnyObject, order: bool) {
    set_state(w, State::Popup);
    set_owner(w, ws);
    // SAFETY: 표준 NSWindow·NSScreen 메시지, 메인 스레드. 팝업 상태에서 교체한 설정 메서드는 상태에 맞는 값을 쓴다(`behavior_for`).
    unsafe {
        let _: () = msg_send![w, setCollectionBehavior: cb::POPUP | cb::MOVE_TO_ACTIVE_SPACE];
        let _: () = msg_send![w, setExcludedFromWindowsMenu: false];
        let _: () = msg_send![w, setIgnoresMouseEvents: false];
        let _: () = msg_send![w, setHasShadow: true];
        let _: () = msg_send![w, setAlphaValue: 1.0f64];
        let hf: NSRect = msg_send![host, frame];
        let screen: *mut AnyObject = msg_send![host, screen];
        let vf: NSRect = if screen.is_null() { hf } else { msg_send![screen, visibleFrame] };
        let pf: NSRect = msg_send![w, frame];
        let f = popup_frame(pf, hf, vf);
        if f != pf {
            let _: () = msg_send![w, setFrame: f, display: false];
        }
        if order {
            let n: isize = msg_send![host, windowNumber];
            REVEALING.store(true, Ordering::SeqCst);
            // NSWindowAbove: 직접 조작 창 바로 위
            let _: () = msg_send![w, orderWindow: 1isize, relativeTo: n];
            REVEALING.store(false, Ordering::SeqCst);
            let _: () = msg_send![w, setCollectionBehavior: cb::POPUP];
        }
    }
    for c in unsafe { children_of(w) } {
        if state_of(c) == State::Hidden {
            set_state(c, State::User);
            // SAFETY: 표준 NSWindow 메시지.
            unsafe {
                let _: () = msg_send![c, setIgnoresMouseEvents: false];
                let _: () = msg_send![c, setAlphaValue: 1.0f64];
            }
        }
    }
    // 숨어 있는 동안 막아 둔 이탈 확인(`beforeunload`)은 사용자가 보게 됐으니 "머물기"로 답한다
    crate::quit::cancel_suppressed_unloads_in(w);
}

/// 이미 화면에 놓인 팝업 창 `w`를 현재 Space로 옮겨 앞에 둔다(`make_key`면 키 창으로). 사용자의 Space는 바꾸지 않고, 옮겨 오는 비트는 바로 거둔다.
fn bring_popup_here(w: *mut AnyObject, make_key: bool) {
    // SAFETY: 표준 NSWindow 메시지, 메인 스레드.
    unsafe {
        let _: () = msg_send![w, setCollectionBehavior: cb::POPUP | cb::MOVE_TO_ACTIVE_SPACE];
        if make_key {
            let _: () = msg_send![w, makeKeyAndOrderFront: std::ptr::null_mut::<AnyObject>()];
        } else {
            let _: () = msg_send![w, orderFront: std::ptr::null_mut::<AnyObject>()];
        }
        let _: () = msg_send![w, setCollectionBehavior: cb::POPUP];
    }
}

/// 직접 조작을 시작하며 작업공간 `ws`의 숨은 팝업 창(직접 조작 창 `host`가 아닌 최상위 창 가운데 팝업으로 열린 것)도 보인다:
/// 에이전트가 연 로그인 창에서 도움을 요청했거나, 사용자가 덮는 화면을 닫았다가 다시 열었을 때 그 창을 다룰 수 있게.
fn reveal_popups_of(ws: &str, host: *mut AnyObject) {
    for w in app_windows() {
        if w == host || state_of(w) != State::Hidden || owner_of(w).as_deref() != Some(ws) {
            continue;
        }
        // SAFETY: 표준 NSWindow 메시지.
        let (parent, sheet_parent, titled): (*mut AnyObject, *mut AnyObject, bool) = unsafe {
            let mask: usize = msg_send![w, styleMask];
            (msg_send![w, parentWindow], msg_send![w, sheetParent], mask & 1 != 0)
        };
        if !parent.is_null() || !sheet_parent.is_null() || !titled || crate::handler::is_popup_window(w as *mut c_void) != Some(true) {
            continue;
        }
        show_as_popup(w, ws, host, true);
        let number: isize = unsafe { msg_send![w, windowNumber] };
        tabripple_core::trace::log(format!("hidden-ws: a hidden popup of the workspace the user now controls is shown too (window #{number})"));
    }
}

/// 조종권이 에이전트에게 돌아갔다: 작업공간 `ws`의 팝업 창(직접 조작 중에 보인 것)을 다시 숨긴다(메인 스레드). 그 사이 닫힌 팝업은 이미 없다.
pub fn hide_popups_of(ws: &str) {
    for w in app_windows() {
        if state_of(w) != State::Popup || owner_of(w).as_deref() != Some(ws) {
            continue;
        }
        conceal(w);
        // SAFETY: 메인 스레드.
        unsafe { hide_children(w, Some(ws)) };
        let number: isize = unsafe { msg_send![w, windowNumber] };
        tabripple_core::trace::log(format!("hidden-ws: a popup shown while the user held control is hidden again (window #{number})"));
    }
}

/// 다시 숨긴 작업공간 창의 자식 창(시트, 선택 목록 같은 것)도 숨긴다. 앱이 직접 붙인 창(조종권 막대 등)은 숨기지 않는다.
unsafe fn hide_children(w: *mut AnyObject, owner: Option<&str>) {
    for c in unsafe { children_of(w) } {
        if is_app_window(c) {
            continue;
        }
        if matches!(state_of(c), State::User | State::Unclassified) {
            set_state(c, State::Hidden);
            if let Some(ws) = owner {
                set_owner(c, ws);
            }
            apply_hidden(c);
        }
    }
}

/// 직접 조작을 끝낸다(메인 스레드): 창과 그 자식 창을 다시 숨기고 원래 자리로 되돌린다. 이미 숨겼으면(닫기 단추가 숨겼다) 자리만 되돌린다. 여러 번 불러도 된다.
pub fn take_over_end(w: *mut AnyObject) {
    if w.is_null() {
        return;
    }
    let saved = {
        let mut list = taken_over_frames();
        let i = list.iter().position(|(p, _)| *p == w as usize);
        i.map(|i| list.remove(i).1)
    };
    let st = state_of(w);
    let owner = owner_of(w);
    // 직접 조작 중에 보인 그 작업공간의 팝업도 다시 숨긴다(창이 이미 숨었거나 닫히는 중이어도)
    if let Some(ws) = &owner {
        hide_popups_of(ws);
    }
    if st != State::TakenOver && saved.is_none() {
        return;
    }
    if st == State::TakenOver {
        conceal(w);
    }
    // SAFETY: 표준 NSWindow 메시지, 메인 스레드.
    unsafe {
        hide_children(w, owner.as_deref());
        if let Some(f) = saved {
            // 투명해진 뒤에 옮긴다: 사용자 눈에 창이 움직이는 것이 보이지 않게
            let _: () = msg_send![w, setFrame: f, display: false];
        }
        let number: isize = msg_send![w, windowNumber];
        tabripple_core::trace::log(format!("hidden-ws: the taken-over workspace window is hidden again (window #{number})"));
    }
}

/// 작업공간이 끝났는데 그 작업공간의 창이 아직 탭을 담고 있다(사용자가 끌어 넣은 자기 탭, 여러 작업공간의 탭): 사용자 창으로 돌려 보인다(메인 스레드).
/// 숨긴 채 두면 표시기에서도 사라져 그 탭을 다시 볼 길이 없다. 다른 작업공간 하나의 탭만 남은 창은 이 길이 아니라 `reown`으로 간다.
pub fn release(w: *mut AnyObject) {
    let was_shown = match state_of(w) {
        State::Shown | State::TakenOver | State::Popup => true,
        State::Hidden => false,
        _ => return,
    };
    taken_over_frames().retain(|(p, _)| *p != w as usize);
    set_state(w, State::User);
    // SAFETY: 표준 NSWindow·NSApplication 메시지와 연결 값 지우기, 메인 스레드.
    let placed = unsafe {
        objc_setAssociatedObject(w, &OWNER_KEY as *const u8 as *const c_void, std::ptr::null_mut(), 1);
        let _: () = msg_send![w, setCollectionBehavior: cb::MANAGED | cb::PARTICIPATES_IN_CYCLE];
        let _: () = msg_send![w, setExcludedFromWindowsMenu: false];
        let _: () = msg_send![w, setIgnoresMouseEvents: false];
        let _: () = msg_send![w, setHasShadow: true];
        let _: () = msg_send![w, setAlphaValue: 1.0f64];
        if was_shown {
            // 이미 보이던 창(사용자가 열어 둔 작업공간 창)은 순서를 바꾸지 않는다: 앞으로 올리면 사용자가 보던 창을 가린다
            "kept in place"
        } else {
            // 숨어 있던 창은 사용자가 지금 보는 창 바로 뒤에 둔다: 보이고 창 메뉴에도 있지만 보던 창을 가리지 않는다.
            // 앱이 뒤에 있으면(사용자가 다른 앱을 쓰는 중, 에이전트가 일할 때의 보통 상황) 키 창·주 창이 없다: 그때는 앱의 창 차례에서 가장 앞의 사용자 창 뒤에 둔다.
            // 숨은 창은 투명한 채 창 차례에 들어 있으므로 제자리에서 보이게 하면 사용자 창 위에 나올 수 있다. 앞으로 올리지 않으므로 앱이 활성이 되거나 다른 앱의 창 앞에 나오지 않는다.
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let key: *mut AnyObject = msg_send![app, keyWindow];
            let main: *mut AnyObject = msg_send![app, mainWindow];
            let front = window_to_stay_behind(w as usize, key as usize, main as usize, || front_user_window(w) as usize) as *mut AnyObject;
            if !front.is_null() {
                let n: isize = msg_send![front, windowNumber];
                // NSWindowBelow
                let _: () = msg_send![w, orderWindow: -1isize, relativeTo: n];
                "placed behind the front window"
            } else {
                let visible: Bool = msg_send![w, isVisible];
                if !visible.as_bool() {
                    let _: () = msg_send![w, orderBack: std::ptr::null_mut::<AnyObject>()];
                }
                "left where it was"
            }
        }
    };
    // 사용자 창이 되었으니 표시기를 붙인다(이미 보이던 창은 표시 후크를 다시 지나지 않는다)
    crate::agent_ui::user_window_shown(w);
    let number: isize = unsafe { msg_send![w, windowNumber] };
    tabripple_core::trace::log(format!("hidden-ws: the workspace ended but its window still holds tabs; it is a user window again (window #{number}, {placed})"));
    // 숨어 있던 창이 사용자 창이 되었다: 그동안 막아 둔 이탈 확인은 "머물기"로 답한다
    if !was_shown {
        crate::quit::cancel_suppressed_unloads_in(w);
    }
}

/// 사용자 창이 된 창 `w`를 바로 뒤에 둘 창: 키 창, 없으면 주 창, 둘 다 없으면(앱이 뒤에 있다) 앱의 창 차례에서 가장 앞의 사용자 창(`front_user`). `w` 자신은 아니다. 없으면 0.
fn window_to_stay_behind(w: usize, key: usize, main: usize, front_user: impl FnOnce() -> usize) -> usize {
    [key, main].into_iter().find(|x| *x != 0 && *x != w).unwrap_or_else(|| Some(front_user()).filter(|x| *x != w).unwrap_or(0))
}

/// 앱의 창 차례(`orderedWindows`, 앞에서 뒤)에서 가장 앞의, 보이는 일반 사용자 창(`except`가 아닌 창). 작업공간 창, 앱이 붙인 창, 패널, 자식 창·시트,
/// 제목 막대가 없는 창은 아니다. 없으면 null.
///
/// # Safety
/// 메인 스레드에서만 부른다.
unsafe fn front_user_window(except: *mut AnyObject) -> *mut AnyObject {
    // SAFETY: 표준 NSApplication·NSArray·NSWindow 메시지, 메인 스레드.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, orderedWindows];
        if windows.is_null() {
            return std::ptr::null_mut();
        }
        let n: usize = msg_send![windows, count];
        for i in 0..n {
            let c: *mut AnyObject = msg_send![windows, objectAtIndex: i];
            if c.is_null() || c == except || !is_not_workspace(c) || is_app_window(c) {
                continue;
            }
            let visible: Bool = msg_send![c, isVisible];
            let panel: Bool = msg_send![c, isKindOfClass: class!(NSPanel)];
            let parent: *mut AnyObject = msg_send![c, parentWindow];
            let sheet_parent: *mut AnyObject = msg_send![c, sheetParent];
            let mask: usize = msg_send![c, styleMask];
            if visible.as_bool() && !panel.as_bool() && parent.is_null() && sheet_parent.is_null() && mask & 1 != 0 {
                return c;
            }
        }
        std::ptr::null_mut()
    }
}

/// 끝난 작업공간의 창에 다른 작업공간(`instance`) 하나의 탭만 남았다: 그 작업공간의 창으로 넘긴다(메인 스레드). 숨김·보임 상태는 그대로다:
/// 숨은 창이면 그 작업공간을 표시기에서 열 때 함께 보이고, 사용자가 열어 둔 창이면 그대로 보인다.
pub fn reown(w: *mut AnyObject, instance: &str) {
    if !matches!(state_of(w), State::Hidden | State::Shown | State::TakenOver | State::Popup) {
        return;
    }
    set_owner(w, instance);
    let number: isize = unsafe { msg_send![w, windowNumber] };
    tabripple_core::trace::log(format!("hidden-ws: the workspace ended; its window now belongs to workspace {instance} whose tabs it holds (window #{number}, {})", state_name(w)));
}

/// 사용자에게 보이는 작업공간 창인가(표시기에서 연 창, 직접 조작 중인 창과 그때 보인 팝업 창).
pub fn is_shown(w: *mut AnyObject) -> bool {
    matches!(state_of(w), State::Shown | State::TakenOver | State::Popup)
}

/// 사용자 창으로 정해진 창인가(아직 정하지 않은 창, 작업공간 창은 아니다).
pub fn is_user_window(w: *mut AnyObject) -> bool {
    !w.is_null() && state_of(w) == State::User
}

/// 작업공간의 창이 아닌가: 사용자 창으로 정해졌거나 정할 일이 없었던 창(작업공간 표지 없이 아직 첫 표시 판정을 거치지 않았다).
/// 작업공간 창(숨김·보임·조종권·팝업)과 첫 표시를 미루는 중인 창은 아니다.
pub fn is_not_workspace(w: *mut AnyObject) -> bool {
    !w.is_null() && matches!(state_of(w), State::User | State::Unclassified)
}

pub fn is_hidden(w: *mut AnyObject) -> bool {
    state_of(w) == State::Hidden
}

/// 아직 사용자 창인지 작업공간 창인지 정하지 않은 창인가(첫 표시 전, 첫 표시를 미루는 중).
pub fn is_undecided(w: *mut AnyObject) -> bool {
    matches!(state_of(w), State::Unclassified | State::Pending)
}

/// 첫 표시를 미루는 중인 창인가(작업공간 창인지 정하는 중, 투명하고 키 창이 되지 않는다).
pub fn is_pending(w: *mut AnyObject) -> bool {
    !w.is_null() && state_of(w) == State::Pending
}

pub fn suppressed_count() -> u64 {
    SUPPRESSED.load(Ordering::SeqCst)
}

/// 시험·진단용: 창의 현재 상태 이름.
pub fn state_name(w: *mut AnyObject) -> &'static str {
    match state_of(w) {
        State::Unclassified => "unclassified",
        State::User => "user",
        State::Hidden => "hidden",
        State::Shown => "shown",
        State::Pending => "pending",
        State::TakenOver => "taken-over",
        State::Popup => "take-over popup",
    }
}

/// 앱이 직접 만든 창(표시기 패널 같은 것)을 사용자 창으로 정해 둔다: 첫 표시 때 작업공간 창으로 잘못 알아보지 않게.
pub fn mark_user(w: *mut AnyObject) {
    set_state(w, State::User);
}

static APP_KEY: u8 = 0;

/// 앱이 직접 만들어 다른 창에 붙이는 창(조종권 막대, 직접 조작 중의 테두리)을 사용자 창으로 정하고 표시한다: 직접 조작을 끝내며 작업공간 창의 자식 창을 숨길 때 빠진다.
pub fn mark_app_window(w: *mut AnyObject) {
    set_state(w, State::User);
    // SAFETY: NSNumber를 창에 붙인다(RETAIN_NONATOMIC). 창이 사라지면 함께 풀린다.
    unsafe {
        let n: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: true];
        objc_setAssociatedObject(w, &APP_KEY as *const u8 as *const c_void, n, 1);
    }
}

fn is_app_window(w: *mut AnyObject) -> bool {
    // SAFETY: 연결된 값은 `mark_app_window`가 붙인 NSNumber 또는 nil이다.
    !w.is_null() && unsafe { !objc_getAssociatedObject(w, &APP_KEY as *const u8 as *const c_void).is_null() }
}

/// 진단: 보이는 작업공간 창(`Shown`)의 지금 자리를 남긴다. 앱 활성 상태가 바뀔 때 창이 움직였는지 보려는 것이다.
pub fn log_shown_frames(why: &str) {
    let Some(h) = crate::handler::Handler::instance() else { return };
    let Ok(h) = h.try_lock() else { return };
    for b in h.browsers() {
        let w = crate::handler::window_of(&b);
        if !w.is_null() && state_of(w) == State::Shown {
            // SAFETY: 표준 NSWindow 조회, 메인 스레드.
            let (f, behavior): (NSRect, usize) = unsafe { (msg_send![w, frame], msg_send![w, collectionBehavior]) };
            tabripple_core::trace::log(format!("hidden-ws: {why}: shown window frame ({:.0}, {:.0}) {:.0}x{:.0}, collectionBehavior=0x{behavior:x}", f.origin.x, f.origin.y, f.size.width, f.size.height));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 예약 목록은 프로세스 전역이다: 이 목록을 만지는 시험은 차례로 돈다
    static SERIAL: Mutex<()> = Mutex::new(());

    /// 늦은 창 닫기는 다시 해 볼 때마다 같은 창(창 번호와 그 닫기의 표가 그대로)일 때만 닫는다.
    #[test]
    fn a_late_window_close_retries_only_on_the_same_window() {
        assert!(same_late_window(42, 7, 42, 7));
        assert!(!same_late_window(42, 7, 43, 7), "another window number at that address");
        assert!(!same_late_window(42, 7, 42, 8), "another late close's window");
        assert!(!same_late_window(42, 7, 42, 0), "a window without the mark");
        assert!(!same_late_window(42, 0, 42, 0), "no mark was ever set");
    }

    fn urls(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn take_over_windows_and_their_popups_can_join_a_full_screen_space_and_go_back_to_hidden() {
        let chromium = cb::MANAGED | cb::PARTICIPATES_IN_CYCLE | (1 << 7);
        // 결함이던 경우: 팝업은 `FULL_SCREEN_NONE`(보통 창)이라 덮은 창이 전체 화면이면 그 Space에 나오지 못하고 다른 Space에 남았다
        for st in [State::TakenOver, State::Popup] {
            let b = behavior_for(st, chromium);
            assert_ne!(b & cb::FULL_SCREEN_AUXILIARY, 0, "{st:?}: may appear on the covered window's full-screen Space");
            assert_eq!(b & cb::FULL_SCREEN_NONE, 0, "{st:?}");
            assert_eq!(b & cb::MOVE_TO_ACTIVE_SPACE, 0, "{st:?}: does not follow the user around Spaces once shown");
            assert_ne!(behavior_for(st, chromium | cb::MOVE_TO_ACTIVE_SPACE) & cb::MOVE_TO_ACTIVE_SPACE, 0, "{st:?}: comes to the active Space while it is being shown");
        }
        // 팝업은 보통 창처럼 창 순환·Exposé에 든다
        assert_eq!(behavior_for(State::Popup, 0) & (cb::TRANSIENT | cb::IGNORES_CYCLE), 0);
        // 다시 숨기면 숨김 값으로 돌아간다(Space를 따라오는 비트도 남지 않는다)
        assert_eq!(behavior_for(State::Hidden, cb::POPUP | cb::MOVE_TO_ACTIVE_SPACE), cb::HIDDEN);
        assert_eq!(behavior_for(State::Pending, chromium), cb::HIDDEN);
        // 사용자 창은 바란 값 그대로
        assert_eq!(behavior_for(State::User, chromium), chromium);
        assert_eq!(behavior_for(State::Unclassified, chromium), chromium);
    }

    #[test]
    fn a_reservation_is_claimed_once_by_the_window_that_carries_its_marker_and_released_by_finish() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        tickets().clear();
        let (t1, u1) = reserve("one", "ws-1");
        let (t2, u2) = reserve("two", "ws-2");
        assert_ne!(u1, u2, "every reservation has its own marker");
        assert!(waiting());
        // 표지가 맞는 예약만 가져간다(예약한 순서와 상관없이). 창의 주인은 작업공간 id다
        assert_eq!(claim(0x20, &urls(&["about:blank", &u2])), Some(("two".to_string(), "ws-2".to_string())));
        // 같은 예약은 두 번 가져가지 못한다
        assert_eq!(claim(0x30, &urls(&[&u2])), None);
        assert_eq!(claim(0x10, &urls(&[&u1])), Some(("one".to_string(), "ws-1".to_string())));
        assert!(!waiting());
        assert!(finish(t2), "the window of this reservation was claimed");
        assert!(finish(t1));
        assert!(!finish(t1), "finishing twice is harmless");
        assert!(tickets().is_empty());
    }

    #[test]
    fn a_window_without_the_marker_is_never_claimed_even_right_after_a_reservation() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        tickets().clear();
        let (t, u) = reserve("busy", "ws-3");
        // 그 순간 사용자가 연 창(Cmd+N: 새 탭 페이지, 빈 창, 같은 크기의 창이어도): 표지가 없다
        assert_eq!(claim(0x40, &urls(&["chrome://newtab/", "about:blank", "about:blank#trnew"])), None);
        assert_eq!(claim(0x40, &[]), None, "a window whose tabs are not known yet stays the user's");
        // 비슷하지만 다른 표지(다른 예약의 것, 잘린 것)도 아니다
        assert_eq!(claim(0x40, &urls(&[&u[..u.len() - 1]])), None);
        assert!(!finish(t), "nothing claimed: the agent closes the tab it created");
    }

    #[test]
    fn a_window_is_decided_only_once_its_tabs_can_be_read() {
        // 핸들러를 잠글 수 없었다, 탭이 아직 없다: 정하지 않고 첫 표시를 미룬다
        assert!(!readable(None, true));
        assert!(!readable(Some(&[]), true));
        assert!(!readable(Some(&[]), false));
        // 예약이 기다리는 동안 빈 주소뿐인 첫 탭은 아직 표지 주소로 가는 중일 수 있다
        assert!(!readable(Some(&urls(&["", "about:blank"])), true));
        // 사용자의 새 창(Cmd+N)은 새 탭 페이지 주소가 바로 있어 미루지 않는다
        assert!(readable(Some(&urls(&["chrome://newtab/"])), true));
        assert!(readable(Some(&urls(&["about:blank#trnew-ws-00000000000000aa"])), true));
        // 예약이 없으면 탭이 있기만 하면 된다(팝업은 연 탭으로 정한다)
        assert!(readable(Some(&urls(&["about:blank"])), false));
    }

    #[test]
    fn claimed_answers_whether_the_reservation_found_its_window_yet() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        tickets().clear();
        let (t, u) = reserve("wait", "ws-5");
        assert!(!claimed(t), "the window has not taken the reservation yet: the agent keeps it a little longer");
        claim(0x60, &urls(&[&u]));
        assert!(claimed(t));
        assert!(finish(t));
        assert!(claimed(t), "a finished reservation needs no more waiting");
    }

    /// 에이전트가 그만둔(창이 가져가지 못한 채 거둔) 예약의 창이 늦게 나타나면 숨기고 닫을 창이다. 가져간 예약을 거둔 것은 아니다.
    /// 상한이 지나도록 거두지 않은 예약의 창도 같다. 표지가 없는 창은 어느 쪽도 아니다.
    #[test]
    fn a_window_that_appears_after_its_reservation_was_abandoned_is_late() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        tickets().clear();
        cancelled_markers().clear();
        let (given_up, u1) = reserve("slow", "ws-6");
        let (done, u2) = reserve("fine", "ws-7");
        assert_eq!(marker_of(given_up).as_deref(), Some(u1.as_str()));
        assert!(!late(&urls(&[&u1])), "a live reservation's window is claimed, not late");
        claim(0x70, &urls(&[&u2]));
        assert!(finish(done));
        assert!(!finish(given_up), "the window never came");
        assert_eq!(marker_of(given_up), None);
        assert!(late(&urls(&["about:blank", &u1])), "the abandoned window may still appear and must be closed");
        assert!(!late(&urls(&[&u2])), "a claimed reservation is not abandoned");
        assert!(!late(&urls(&["chrome://newtab/"])));
        assert!(expecting() && !waiting(), "new windows with unreadable tabs wait to be read while an abandoned window may appear");
        // 거둔 예약은 다시 가져가지 못한다
        assert_eq!(claim(0x71, &urls(&[&u1])), None);
        // 상한이 지난 예약도 늦은 창이다. 새 예약을 걸 때 지난 예약은 버리되 그 표지는 남는다
        let (_, u3) = reserve("leaked", "ws-8");
        tickets().iter_mut().for_each(|t| t.deadline = Instant::now() - Duration::from_secs(1));
        assert!(late(&urls(&[&u3])));
        let _ = reserve("next", "ws-9");
        assert!(tickets().iter().all(|t| t.url != u3) && late(&urls(&[&u3])));
        tickets().clear();
        cancelled_markers().clear();
    }

    #[test]
    fn an_expired_reservation_claims_nothing() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        tickets().clear();
        let (_, u) = reserve("late", "ws-4");
        tickets().iter_mut().for_each(|t| t.deadline = Instant::now() - Duration::from_secs(1));
        assert!(!waiting());
        assert_eq!(claim(0x50, &urls(&[&u])), None, "a window opened long after the request must never be hidden");
        tickets().clear();
    }

    #[test]
    fn a_users_own_command_activates_the_app_even_while_hidden_window_activity_is_suppressed() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        USER_COMMAND_UNTIL.store(0, Ordering::SeqCst);
        // 에이전트가 숨은 작업공간 창에 새 탭을 여는 중(`expect_activity_in`): 크로미움이 일으킨 활성화는 막는다
        note_hidden_activity();
        assert!(suppressed(), "an activation right after hidden-window activity is held back");
        // 그 사이 사용자가 독 메뉴로 새 창을 연다: 그 명령의 활성화는 지나간다
        user_command();
        assert!(!suppressed(), "the user's explicit command must activate the app");
        USER_COMMAND_UNTIL.store(0, Ordering::SeqCst);
        SUPPRESS_UNTIL.store(0, Ordering::SeqCst);
        assert!(!suppressed());
    }

    /// 2026-11-28 결함: 앱이 만드는 작업공간 창(크롬 스타일, 동기 생성)은 탭을 넣기 전에 먼저 보이며 `activateIgnoringOtherApps:`를 `makeKeyAndOrderFront:`보다
    /// 먼저 부른다. 그때는 숨김 판정도 숨은 창의 막기도 없어 앱이 앞으로 나와 사용자가 쓰던 앱의 포커스를 빼앗았다(`tabripple open … --workspace <새 이름>`).
    /// 만들기 호출 안의 활성화는 사용자의 명령 여유 안이어도 막고, 사용자가 답해야 하는 창의 활성화만 지나간다. 호출이 끝난 뒤에도 잠시 막는다.
    #[test]
    fn activation_inside_workspace_window_creation_is_suppressed() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        SUPPRESS_UNTIL.store(0, Ordering::SeqCst);
        USER_COMMAND_UNTIL.store(0, Ordering::SeqCst);
        assert!(!suppressed(), "nothing is going on");
        let inside = creating_workspace_window(|| {
            let plain = suppressed();
            // 사용자가 조금 전에 독 메뉴로 새 창을 열었어도(`user_command`의 여유) 작업공간 창이 일으킨 활성화다
            user_command();
            let after_user_command = suppressed();
            // 겹쳐 불러도 바깥 호출이 끝날 때까지 막는다
            let nested = creating_workspace_window(suppressed);
            let still = suppressed();
            USER_ACTIVATION.store(true, Ordering::SeqCst);
            let approval = suppressed();
            USER_ACTIVATION.store(false, Ordering::SeqCst);
            (plain, after_user_command, nested, still, approval)
        });
        assert_eq!(inside, (true, true, true, true, false), "(plain, after a user command, nested, after the nested call, an approval prompt)");
        assert_eq!(CREATING.load(Ordering::SeqCst), 0, "the scope ends with the call");
        USER_COMMAND_UNTIL.store(0, Ordering::SeqCst);
        assert!(suppressed(), "a follow-up activation right after the creation is held back too");
        SUPPRESS_UNTIL.store(0, Ordering::SeqCst);
        assert!(!suppressed(), "the grace period ends");
    }

    /// 아직 보이지 않은 창의 탭을 읽을 수 없을 때(크롬 스타일 창이 탭을 넣기 전에 앱부터 활성화한다): 창을 기다리는 예약이 살아 있으면 그 예약의 창일 수 있어 막고,
    /// 없으면 사용자의 창이라 막지 않는다. 탭을 읽을 수 있으면 지금 정해 숨김 창일 때만 막는다(읽지 못한 창은 정하지 않는다).
    #[test]
    fn an_unshown_window_with_unreadable_tabs_blocks_activation_only_while_a_reservation_waits() {
        assert!(upcoming_blocks(false, true, || panic!("an unreadable window is not decided now")));
        assert!(!upcoming_blocks(false, false, || panic!("an unreadable window is not decided now")));
        assert!(upcoming_blocks(true, false, || true), "a popup of a workspace tab");
        assert!(upcoming_blocks(true, true, || true), "the reservation's window, marker already readable");
        assert!(!upcoming_blocks(true, true, || false), "a user's window whose tabs carry no marker");
    }

    fn r(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect { origin: NSPoint { x, y }, size: objc2_foundation::NSSize { width: w, height: h } }
    }

    #[test]
    fn a_popup_shown_during_take_over_stays_where_chromium_put_it_only_if_that_is_over_the_window_and_on_screen() {
        let screen = r(0.0, 0.0, 1440.0, 875.0);
        let host = r(100.0, 100.0, 1000.0, 700.0);
        // 크로미움이 직접 조작 창 위에 놓은 로그인 창: 그대로
        let over = r(400.0, 200.0, 500.0, 600.0);
        assert_eq!(popup_frame(over, host, screen), over);
        // 위쪽이 화면 밖으로 나간 자리: 직접 조작 창 가운데로
        assert_eq!(popup_frame(r(400.0, 300.0, 500.0, 600.0), host, screen), r(350.0, 150.0, 500.0, 600.0));
        // 숨은 창의 옛 자리(다른 곳)나 화면 밖에 놓았다: 직접 조작 창 가운데로
        let away = r(1300.0, -400.0, 500.0, 600.0);
        assert_eq!(popup_frame(away, host, screen), r(350.0, 150.0, 500.0, 600.0));
        let elsewhere = r(1200.0, 100.0, 200.0, 200.0);
        assert_eq!(popup_frame(elsewhere, host, screen), r(500.0, 350.0, 200.0, 200.0), "on screen but nowhere near the window the user is using");
        // 화면보다 큰 창은 줄이고, 언제나 화면 안
        let huge = r(0.0, 0.0, 3000.0, 2000.0);
        let f = popup_frame(huge, host, screen);
        assert_eq!((f.size.width, f.size.height), (1440.0, 875.0));
        assert!(f.origin.x >= 0.0 && f.origin.y >= 0.0 && f.origin.x + f.size.width <= 1440.0 && f.origin.y + f.size.height <= 875.0);
        // 직접 조작 창이 화면 가장자리에 걸쳐 있어도 팝업은 화면 안
        let edge_host = r(1200.0, 600.0, 1000.0, 700.0);
        let f = popup_frame(away, edge_host, screen);
        assert!(f.origin.x + f.size.width <= 1440.0 && f.origin.y + f.size.height <= 875.0 && f.origin.x >= 0.0 && f.origin.y >= 0.0, "{f:?}");
    }

    // ---- 후크 디스패치(`next_impl`): 같은 객체에 같은 메시지를 원래 구현 안에서 다시 보내도(재진입) 원래 구현을 찾는다 ----

    thread_local! {
        static POKES: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn poked(what: &'static str) {
        POKES.with(|p| p.borrow_mut().push(what));
    }

    /// 원래 구현(상위 클래스): 깊이가 남았으면 자기 자신에게 같은 메시지를 새로 보낸다(크로미움의 첫 응답자 콜백이 `makeFirstResponder:`를 다시 부르는 꼴).
    extern "C" fn base_poke(this: *mut AnyObject, _cmd: Sel, depth: isize) {
        poked("base");
        if depth > 0 {
            let _: () = unsafe { msg_send![this, trPoke: depth - 1] };
        }
    }

    /// 원래 구현(서브클래스): 상위 구현을 부른다(`[super trPoke:]`).
    extern "C" fn sub_poke(this: *mut AnyObject, _cmd: Sel, depth: isize) {
        poked("sub");
        let _: () = unsafe { msg_send![super(this, poke_classes().0), trPoke: depth] };
    }

    unsafe extern "C" fn poke_hook(this: *mut AnyObject, cmd: Sel, depth: isize) {
        poked("hook");
        let n = unsafe { next_impl(this, cmd) };
        if n.imp == 0 {
            // 고치기 전: 여기서 null 함수 포인터를 불러 앱이 죽었다
            poked("no original");
            return;
        }
        let f: unsafe extern "C" fn(*mut AnyObject, Sel, isize) = unsafe { std::mem::transmute(n.imp) };
        unsafe { f(this, cmd, depth) }
    }

    /// (상위, 서브) 시험 클래스. 둘 다 `trPoke:`를 정의하고 둘 다 후크한다.
    fn poke_classes() -> (&'static AnyClass, &'static AnyClass) {
        static CLASSES: OnceLock<(usize, usize)> = OnceLock::new();
        let (b, s) = *CLASSES.get_or_init(|| {
            let mut base = objc2::runtime::ClassBuilder::new(c"TRHookDispatchBase", class!(NSObject)).expect("test class is new");
            unsafe { base.add_method(sel!(trPoke:), base_poke as extern "C" fn(*mut AnyObject, Sel, isize)) };
            let base = base.register();
            let mut sub = objc2::runtime::ClassBuilder::new(c"TRHookDispatchSub", base).expect("test class is new");
            unsafe { sub.add_method(sel!(trPoke:), sub_poke as extern "C" fn(*mut AnyObject, Sel, isize)) };
            let sub = sub.register();
            unsafe {
                hook(base, sel!(trPoke:), poke_hook as *const c_void);
                hook(sub, sel!(trPoke:), poke_hook as *const c_void);
            }
            (base as *const AnyClass as usize, sub as *const AnyClass as usize)
        });
        unsafe { (&*(b as *const AnyClass), &*(s as *const AnyClass)) }
    }

    fn poke(cls: &AnyClass, depth: isize) -> Vec<&'static str> {
        POKES.with(|p| p.borrow_mut().clear());
        let obj: objc2::rc::Retained<AnyObject> = unsafe { msg_send![cls, new] };
        let _: () = unsafe { msg_send![&*obj, trPoke: depth] };
        let key = (objc2::rc::Retained::as_ptr(&obj) as usize, sel_key(sel!(trPoke:)));
        assert!(CURSOR.with(|c| !c.borrow().contains_key(&key)), "the dispatch position is cleared once the outermost call returns");
        POKES.with(|p| p.borrow().clone())
    }

    #[test]
    fn a_hooked_message_sent_again_from_inside_its_original_finds_the_original_again() {
        let (base, sub) = poke_classes();
        // 후크가 한 클래스에만 걸린 경우(`makeFirstResponder:`는 NSWindow에만 있다): 원래 구현 안에서 다시 보낸 메시지도 원래 구현에 닿는다
        assert_eq!(poke(base, 2), ["hook", "base", "hook", "base", "hook", "base"]);
        // 서브클래스가 상위 구현을 부르는 사슬 안에서 새로 보낸 메시지는 맨 아래 클래스부터 다시 시작한다
        assert_eq!(poke(sub, 1), ["hook", "sub", "hook", "base", "hook", "sub", "hook", "base"]);
        // 상위 구현으로 이어 가는 사슬 자체는 그대로
        assert_eq!(poke(sub, 0), ["hook", "sub", "hook", "base"]);
    }

    #[test]
    fn the_collection_behavior_bits_take_the_window_out_of_exposé_cycling_and_full_screen() {
        assert_eq!(cb::HIDDEN, 0x248);
        // 보이는 작업공간 창은 보통 창이다(Exposé에 들고 순환에 낀다)
        assert!(cb::SHOWN & cb::MANAGED != 0 && cb::SHOWN & cb::PARTICIPATES_IN_CYCLE != 0);
        assert!(cb::HIDDEN & cb::MANAGED == 0 && cb::HIDDEN & cb::TRANSIENT != 0 && cb::HIDDEN & cb::IGNORES_CYCLE != 0);
    }

    /// 숨은 작업공간 창을 올리라는 요청은 사용자가 지금 처리 중인 자기 입력(프로필 메뉴 클릭·키)에서 바로 나왔을 때만 "그 프로필의 창을 달라"는 것이다.
    /// 에이전트의 탭 고르기·숨은 창 작업 중, 표시기의 보이기 중, 이벤트 처리 밖(웹 페이지·에이전트가 낸 요청), 숨은 창의 이벤트, 지난 이벤트, 입력이 아닌 이벤트는 아니다.
    #[test]
    fn only_the_users_own_input_turns_a_hidden_window_raise_into_a_user_window() {
        let click = UserInput { kind: 2, age_ms: 12.0, in_send_event: true, from_hidden_window: false };
        assert!(user_asks_for_window(Some(click), false, false, false), "a profile menu click asks for that profile's window");
        let key = UserInput { kind: 10, ..click };
        assert!(user_asks_for_window(Some(key), false, false, false), "choosing the profile with the keyboard too");
        assert!(!user_asks_for_window(None, false, false, false), "no event");
        assert!(!user_asks_for_window(Some(click), false, true, false), "the agent is selecting a tab in, or working in, this very window");
        assert!(!user_asks_for_window(Some(click), false, false, true), "the user is revealing the window from the indicator");
        assert!(!user_asks_for_window(Some(UserInput { in_send_event: false, ..click }), false, false, false), "a page or the agent asked, not the user's event");
        assert!(!user_asks_for_window(Some(UserInput { from_hidden_window: true, ..click }), false, false, false), "an event of the hidden window itself");
        assert!(!user_asks_for_window(Some(UserInput { age_ms: USER_INPUT_MAX_AGE_MS + 1.0, ..click }), false, false, false), "a stale event");
        for kind in [5, 6, 13, 15, 22] {
            assert!(!user_asks_for_window(Some(UserInput { kind, ..click }), false, false, false), "not user input: NSEventType {kind}");
        }
        // 프로필 선택 화면에서 고른 것: 이벤트 처리 밖에서 오지만 선택 화면이 키 창이다
        let after_event = UserInput { in_send_event: false, kind: 5, ..click };
        assert!(user_asks_for_window(Some(after_event), true, false, false), "a profile chosen in the Profile Picker");
        assert!(user_asks_for_window(None, true, false, false), "a profile chosen in the Profile Picker, no current event");
        assert!(!user_asks_for_window(Some(after_event), true, true, false), "the agent works in this very window");
        assert!(!user_asks_for_window(Some(after_event), true, false, true), "the user is revealing it");
        // 사용자의 입력을 처리하는 중이면 선택 화면 길을 타지 않는다(그 입력이 사용자의 클릭·키여야 한다)
        assert!(!user_asks_for_window(Some(UserInput { kind: 5, ..click }), true, false, false), "a non-input event being handled is not the picker's choice");
    }

    /// 에이전트가 다룬 창은 창마다 적는다: 다른 작업공간 창을 다룬 것은 이 창을 올리라는 사용자의 요청을 막지 않는다.
    #[test]
    fn the_agents_recent_work_vetoes_only_the_window_it_touched() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (a, b) = (0x7100 as *mut AnyObject, 0x7200 as *mut AnyObject);
        TOUCHED.lock().unwrap().clear();
        touch_window(a);
        assert!(agent_touched(a), "the agent just worked in window a");
        assert!(!agent_touched(b), "window b was not touched: the user's profile choice there stands");
        touch_window(b);
        assert!(agent_touched(a) && agent_touched(b));
        // 끝난 표는 지난다
        TOUCHED.lock().unwrap().iter_mut().for_each(|(_, until)| *until = 0);
        assert!(!agent_touched(a) && !agent_touched(b));
        TOUCHED.lock().unwrap().clear();
    }

    /// 사용자 창이 된 창은 키 창, 주 창 뒤에 놓고, 앱이 뒤에 있어 둘 다 없으면 가장 앞의 사용자 창 뒤에 놓는다(그 창 위에 나오지 않는다).
    #[test]
    fn a_released_window_stays_behind_the_front_user_window_even_when_the_app_is_in_the_background() {
        let (w, key, main, front) = (0x10, 0x20, 0x30, 0x40);
        assert_eq!(window_to_stay_behind(w, key, main, || front), key);
        assert_eq!(window_to_stay_behind(w, w, main, || front), main, "the released window itself is not the window to stay behind");
        assert_eq!(window_to_stay_behind(w, 0, 0, || front), front, "the app is in the background: no key or main window");
        assert_eq!(window_to_stay_behind(w, 0, 0, || 0), 0, "no other user window: the window is left where it was");
    }
}
