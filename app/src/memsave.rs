//! 강한 메모리 절약 모드(설정 화면의 체크 상자, 기본 꺼짐). 평소 앱은 메모리에 관해 크로미움 기본을 그대로 쓰고, 이 모드를 켠 사람만 아래를 더 아낀다.
//!
//! - 렌더러 프로세스 상한 6(`testenv::renderer_limit`): 동결 화면들이 한 프로세스를 나눠 쓴다. 꺼 두면 동결 화면도 탭마다 렌더러(약 41MB)를 갖는다.
//! - 예비 렌더러·크롬 자체 WebUI 미리 띄우기 끄기(`memflags.rs`).
//! - 앱을 오래 떠나 있을 때 크로미움에 메모리 압박 신호를 보내고 malloc을 정리한다(`idle.rs`).
//!
//! 앞의 둘은 명령줄 스위치라 크로미움을 켜기 전에 정해야 한다. 그때는 키체인 금고를 아직 열지 못하므로, 설정을 저장할 때 코어가 데이터 폴더에 두는
//! 표지 파일(`tabripple_core::settings::STRONG_MEMORY_MARKER`)을 읽는다. 그래서 설정을 바꾼 뒤 앱을 다시 시작해야 적용된다. 셋째는 저장 즉시 적용된다.

//!
//! 크롬 자신의 메모리 절약 모드(크롬 설정 > 성능 > 메모리)는 늘 끈다: 켜 두면 크롬이 오래 안 본 탭을 따로 버려(discard) 탭리플의 재우기(사본으로 바꾸기)와
//! 같은 탭을 두고 다툰다. 크롬 설정 화면에서는 그 스위치를 감추고 탭리플 설정으로 가는 안내 줄을 둔다(`tabripple_agent::chrome_settings`).
//! 크로미움에서 이 값은 프로필이 아니라 로컬 상태(전역) 설정이다(`performance_manager/user_tuning/prefs.cc`의 `RegisterLocalStatePrefs`).

use crate::privacy::Pref;
// `wrap_task!`가 만드는 코드가 쓰는 이름(Task, ImplTask, WrapTask, rc …)
use cef::*;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// 크롬의 메모리 절약 모드를 끄는 전역 설정값(`MemorySaverModeState::kDisabled` = 0). 이름은 크롬 설정 화면에 더하는 스크립트와 같은 것을 쓴다.
pub const CHROME_MEMORY_SAVER_OFF: &[(&str, Pref)] = &[(tabripple_agent::chrome_settings::MEMORY_SAVER_PREF, Pref::Int(0))];

/// 크롬의 메모리 절약 모드를 끈다. 앱이 켜질 때마다(UI 스레드, 전역 설정을 건 뒤) 부른다: 예전 판이나 크롬에서 켜 둔 값이 남아 있어도 이번 실행에서는 꺼진다.
pub fn turn_off_chrome_memory_saver() {
    if let Some(global) = cef::preference_manager_get_global() {
        crate::privacy::set_all(&global, CHROME_MEMORY_SAVER_OFF, "local state");
    }
}

// ---- 크롬의 "항상 활성 상태로 유지할 사이트"를 탭리플의 "재우지 않을 사이트"로 옮기기 ----
//
// 크롬 설정 > 성능의 이 목록은 크롬 메모리 절약 모드의 예외다. 앱은 그 모드를 늘 끄므로 목록은 아무 일도 하지 않고, 탭리플은 그 목록을 읽지 않는다.
// 그래서 크롬 설정 화면에서는 그 목록을 감추고 탭리플의 목록으로 가는 줄을 둔다(`tabripple_agent::chrome_settings`). 사용자가 이미 넣어 둔 사이트를 잃지 않게,
// 프로필이 열릴 때 그 목록의 사이트를 탭리플 목록에 더하고(이미 있으면 그대로), 탭리플 설정이 디스크에 저장된 것을 확인한 뒤에만 크롬 목록에서 그 규칙을 뺀다.
// 그래서 한 번만 옮겨지고(다음 실행에 다시 더하지 않아, 탭리플 목록에서 지운 사이트가 되살아나지 않는다), 저장하지 못했으면(키체인이 없는 실행) 다음 실행에 다시 옮긴다.
// 사이트로 읽을 수 없는 규칙(`*` 같은 것)은 크롬 목록에 그대로 둔다. 관리자 정책으로 정한 목록(`…_managed`)은 건드리지 않는다.
// 그런 규칙이 남으면 크롬 설정 화면에 크롬의 목록이 그대로 보이므로, 그 목록이 바뀔 때마다(사용자가 거기에 사이트를 더했다) 다시 옮긴다(`watch_keep_active`).

/// 탭리플 목록의 최대 항목 수(설정 화면의 상한과 같다).
const KEEP_LIST_MAX: usize = 200;

/// 크롬 예외 규칙들을 (규칙, 탭리플 목록에 넣을 도메인)으로 읽는다. 크롬 규칙의 `[*.]`·`*.` 앞붙이와 스킴·경로·포트는 설정 화면의 입력처럼 정리한다
/// (경로가 있는 규칙은 그 사이트 전체가 된다: 재우지 않는 쪽으로 넓어질 뿐이다). 읽을 수 없으면 None.
pub fn keep_active_hosts(rules: &[String]) -> Vec<(String, Option<String>)> {
    rules
        .iter()
        .map(|r| {
            let s = r.trim();
            let s = s.strip_prefix("[*.]").unwrap_or(s);
            (r.clone(), tabripple_agent::settings_page::normalize_domain(s))
        })
        .collect()
}

/// 컨트롤러가 서기 전에 열린 프로필(옮길 차례를 기다린다). 컨트롤러가 선 뒤 열린 프로필은 바로 옮긴다.
static WAITING_PROFILES: std::sync::Mutex<Vec<cef::RequestContext>> = std::sync::Mutex::new(Vec::new());
static CONTROLLER_READY: AtomicBool = AtomicBool::new(false);
/// 이번 실행에서 옮기기를 맡은 프로필 폴더(요청 문맥의 `cache_path`). 같은 프로필의 문맥이 여러 길로 알려져도(전역 문맥, 작업공간 문맥, 크롬이 만든 문맥) 한 번만 옮긴다.
static SEEN_PROFILES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// 이 프로필 폴더의 목록을 이번에 옮길 차례인가(순수). 저장 폴더가 없는 문맥(시크릿 등 메모리 프로필, `privacy::seed_file`과 같은 판단)은 옮기지 않는다:
/// 시크릿 문맥은 일반 프로필의 목록을 물려받아 보여 주지만 지우기는 그 문맥에만 남아, 탭리플 목록에서 지운 사이트가 다음 시크릿 창에서 되살아난다.
/// 이미 맡은 폴더도 다시 옮기지 않는다(같은 폴더를 쓰는 다른 문맥도 같다).
pub fn should_migrate(cache_path: &str, seen: &mut Vec<String>) -> bool {
    let key = cache_path.trim_end_matches('/');
    if key.is_empty() || seen.iter().any(|s| s == key) {
        return false;
    }
    seen.push(key.to_string());
    true
}

/// 프로필(요청 문맥)이 열렸다(UI 스레드). 앱이 만들거나 알게 되는 모든 문맥에서 부른다: 시작할 때의 전역 문맥(`app.rs`), 작업공간이 연 사용자 프로필(`profiles.rs`),
/// 크롬 화면이 연 프로필(`GuardContextHandler`). 일반 프로필마다 한 번만 옮기고, 시크릿 문맥에서는 옮기지 않는다(`should_migrate`).
pub fn profile_opened(context: &cef::RequestContext) {
    use cef::ImplRequestContext;
    let path = cef::CefString::from(&context.cache_path()).to_string();
    if !should_migrate(&path, &mut SEEN_PROFILES.lock().unwrap_or_else(|e| e.into_inner())) {
        return;
    }
    watch_keep_active(context);
    let mut waiting = WAITING_PROFILES.lock().unwrap_or_else(|e| e.into_inner());
    if CONTROLLER_READY.load(Ordering::SeqCst) {
        drop(waiting);
        import_keep_active(context.clone());
    } else {
        waiting.push(context.clone());
    }
}

thread_local! {
    /// 프로필마다 크롬 "항상 활성" 목록을 지켜보는 등록(UI 스레드). 앱이 끝날 때까지 쥔다(놓으면 지켜보기가 끝난다).
    static KEEP_ACTIVE_WATCHES: std::cell::RefCell<Vec<cef::Registration>> = const { std::cell::RefCell::new(Vec::new()) };
}

cef::wrap_preference_observer! {
    struct KeepActiveWatch {
        context: cef::RequestContext,
    }

    impl PreferenceObserver {
        // 알림 안에서는 옮기지 않고 UI 스레드의 다음 차례로 넘긴다(같은 값을 알림 안에서 고치면 크로미움의 관찰자 목록이 다시 들어오기를 막아 앱이 멈춘다,
        // `profiles::LocalStateWatch`와 같다). 컨트롤러가 서기 전이면 서는 때의 옮기기가 맡는다
        fn on_preference_changed(&self, _name: Option<&cef::CefString>) {
            if CONTROLLER_READY.load(Ordering::SeqCst) {
                cef::post_task(cef::ThreadId::UI, Some(&mut ImportKeepActive::new(self.context.clone())));
            }
        }
    }
}

/// 크롬 성능 화면의 "항상 활성 상태로 유지할 사이트" 목록이 보이는 동안(옮기지 못하고 남은 항목이 있다) 사용자가 거기에 더한 사이트도 탭리플이 지키게,
/// 그 목록이 바뀔 때마다 다시 옮긴다(UI 스레드). 옮긴 사이트는 크롬 목록에서 빠지고 "재우지 않을 사이트"에 들어간다. 옮기면서 크롬 목록을 고친 알림은
/// 남은(옮길 수 없는) 규칙만 다시 볼 뿐이다.
fn watch_keep_active(context: &cef::RequestContext) {
    use cef::ImplPreferenceManager;
    let mut observer = KeepActiveWatch::new(context.clone());
    if let Some(reg) = context.add_preference_observer(Some(&cef::CefString::from(tabripple_agent::chrome_settings::KEEP_ACTIVE_PREF)), Some(&mut observer)) {
        KEEP_ACTIVE_WATCHES.with(|w| w.borrow_mut().push(reg));
    }
}

/// 컨트롤러가 섰다: 기다리던 프로필의 목록을 옮긴다(아무 스레드).
pub fn controller_ready() {
    let waiting = {
        let mut w = WAITING_PROFILES.lock().unwrap_or_else(|e| e.into_inner());
        CONTROLLER_READY.store(true, Ordering::SeqCst);
        std::mem::take(&mut *w)
    };
    for context in waiting {
        cef::post_task(cef::ThreadId::UI, Some(&mut ImportKeepActive::new(context)));
    }
}

cef::wrap_task! {
    struct ImportKeepActive {
        context: cef::RequestContext,
    }

    impl Task {
        fn execute(&self) {
            import_keep_active(self.context.clone());
        }
    }
}

/// 크롬 목록의 규칙들(UI 스레드). 설정이 없거나 비었으면 빈 목록.
fn keep_active_rules(context: &cef::RequestContext) -> Vec<String> {
    use cef::{ImplDictionaryValue, ImplPreferenceManager, ImplValue};
    let key = cef::CefString::from(tabripple_agent::chrome_settings::KEEP_ACTIVE_PREF);
    if context.has_preference(Some(&key)) != 1 {
        return Vec::new();
    }
    let Some(dict) = context.preference(Some(&key)).and_then(|v| v.dictionary()) else { return Vec::new() };
    let mut list = cef::CefStringList::new();
    dict.keys(Some(&mut list));
    list.into_iter().map(|s| s.to_string()).collect()
}

/// UI 스레드: 규칙을 읽어 탭리플 목록에 더하는 일을 막히는 스레드로 넘긴다.
fn import_keep_active(context: cef::RequestContext) {
    let rules = keep_active_rules(&context);
    if rules.is_empty() {
        return;
    }
    let Some(controller) = crate::engine::controller().cloned() else { return };
    let plan = keep_active_hosts(&rules);
    crate::engine::spawn(async move {
        let done = tokio::task::spawn_blocking(move || {
            let (moved, saved) = controller.update_prefs_saving(|prefs| {
                let mut moved = Vec::new();
                for (rule, host) in &plan {
                    let Some(host) = host else { continue };
                    let have = prefs.never_freeze.iter().any(|d| tabripple_core::util::canon_host(d) == *host);
                    if !have && prefs.never_freeze.len() < KEEP_LIST_MAX {
                        prefs.never_freeze.push(host.clone());
                    }
                    if have || prefs.never_freeze.iter().any(|d| d == host) {
                        moved.push(rule.clone());
                    }
                }
                Ok::<_, ()>(moved)
            });
            let moved = moved.unwrap_or_default();
            tabripple_core::trace::log(format!("chrome keep-active list: {} of {} rules moved to the never-sleep list (saved to disk: {})", moved.len(), plan.len(), matches!(saved, Ok(true))));
            // 디스크에 남았을 때만 크롬 목록에서 뺀다(아니면 다음 실행에 다시 옮긴다)
            matches!(saved, Ok(true)).then_some(moved)
        })
        .await;
        if let Ok(Some(moved)) = done {
            if !moved.is_empty() {
                cef::post_task(cef::ThreadId::UI, Some(&mut RemoveKeepActive::new(context, moved)));
            }
        }
    });
}

cef::wrap_task! {
    struct RemoveKeepActive {
        context: cef::RequestContext,
        rules: Vec<String>,
    }

    impl Task {
        fn execute(&self) {
            use cef::{ImplDictionaryValue, ImplPreferenceManager, ImplValue};
            let key = cef::CefString::from(tabripple_agent::chrome_settings::KEEP_ACTIVE_PREF);
            let Some(dict) = self.context.preference(Some(&key)).and_then(|v| v.dictionary()).and_then(|d| d.copy(0)) else { return };
            for rule in &self.rules {
                dict.remove(Some(&cef::CefString::from(rule.as_str())));
            }
            let Some(value) = cef::value_create() else { return };
            let mut dict = dict;
            value.set_dictionary(Some(&mut dict));
            let mut value = value;
            let mut error = cef::CefString::from("");
            if self.context.set_preference(Some(&key), Some(&mut value), Some(&mut error)) != 1 {
                tabripple_core::trace::log(format!("chrome keep-active list: not updated: {error}"));
            }
        }
    }
}

/// 이 실행이 켤 때 읽은 값. 스위치는 이 값으로 정해졌다.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// 데이터 폴더(`<프로필>/tabripple`)의 표지를 읽어 이 실행의 모드를 정한다. 크로미움을 켜기 전에 한 번 부른다.
pub fn load(data_dir: &Path) -> bool {
    let on = tabripple_core::settings::strong_memory_marked(data_dir);
    ACTIVE.store(on, Ordering::SeqCst);
    tabripple_core::trace::log(format!("strong memory saving (launch flags): {}", if on { "on" } else { "off" }));
    on
}

/// 이 실행의 명령줄이 강한 메모리 절약 모드로 만들어졌는가.
pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 끄는 값은 크로미움 156의 메모리 절약 상태 설정(`performance_tuning.high_efficiency_mode.state`)의 "꺼짐"(0)이고,
    /// 크롬 설정 화면에서 감추는 스위치가 가리키는 설정과 같은 이름이다.
    #[test]
    fn chromes_memory_saver_is_turned_off_through_its_state_pref() {
        assert_eq!(CHROME_MEMORY_SAVER_OFF, &[("performance_tuning.high_efficiency_mode.state", Pref::Int(0))]);
        assert!(tabripple_agent::chrome_settings::script().contains(CHROME_MEMORY_SAVER_OFF[0].0));
    }

    /// 크롬 "항상 활성" 규칙은 설정 화면에 사이트를 적을 때와 같이 도메인으로 정리하고, 읽을 수 없는 규칙은 옮기지 않는다(크롬 목록에 남는다).
    #[test]
    fn chrome_keep_active_rules_become_never_sleep_domains() {
        let rules: Vec<String> = ["www.w3schools.com", "[*.]Example.com", "*.mail.test", "https://a.test:8080/path", "*", "", "not a site"].iter().map(|s| s.to_string()).collect();
        let got = keep_active_hosts(&rules);
        let hosts: Vec<Option<&str>> = got.iter().map(|(_, h)| h.as_deref()).collect();
        assert_eq!(hosts, vec![Some("www.w3schools.com"), Some("example.com"), Some("mail.test"), Some("a.test"), None, None, None]);
        assert_eq!(got[1].0, "[*.]Example.com", "the original rule is kept to remove it from Chrome's list later");
        assert_eq!(tabripple_agent::chrome_settings::KEEP_ACTIVE_PREF, "performance_tuning.tab_discarding.exceptions_with_time");
    }

    /// 옮기기는 저장 폴더가 있는 일반 프로필마다 한 번만: 같은 폴더의 문맥이 다시 알려져도(끝 슬래시만 달라도) 옮기지 않고, 시크릿(저장 폴더 없음)은 옮기지 않는다.
    #[test]
    fn the_keep_active_list_moves_once_per_regular_profile_and_never_from_incognito() {
        let mut seen = Vec::new();
        assert!(!should_migrate("", &mut seen), "an off-the-record context has no folder");
        assert!(should_migrate("/data/Default", &mut seen));
        assert!(!should_migrate("/data/Default", &mut seen), "the same profile seen again (global context and a context Chrome made)");
        assert!(!should_migrate("/data/Default/", &mut seen));
        assert!(should_migrate("/data/Profile 1", &mut seen), "another regular profile (a workspace's profile)");
        assert!(!should_migrate("", &mut seen));
        assert_eq!(seen, vec!["/data/Default".to_string(), "/data/Profile 1".to_string()]);
    }
}
