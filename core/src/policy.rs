//! 동결·보관 정책(순수): 어떤 탭을 얼릴지, 어떤 탭을 보관 목록으로 옮길지.
use crate::frozen_url;
use crate::settings::Settings;
use crate::tabs::Tab;
use crate::util::{host_in_list, is_http};

/// 동결하지 않은 이유.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    Active,
    Pinned,
    Audible,
    Capturing,
    NotHttp,
    Loading,
    NeverDomain,
    /// 사용자가 이 탭에 "재우지 않기"를 켰다(`keep`).
    KeepTab,
    AlreadyFrozen,
    NoSession,
    /// 카메라·마이크·화면 공유·재생 중인 미디어.
    Media,
    /// 입력하다 만 폼.
    FormInput,
    /// 캡처하는 사이 사용자가 이 탭으로 왔다.
    BecameActive,
    /// 캡처하는 사이 다른 주소로 이동했다.
    Navigated,
    /// 화면에 보이는 탭을 지금 화면 그림 하나로 얼리는 사이 페이지가 스크롤됐다: 그 그림과 먼저 적어 둔 링크·입력칸 자리가 어긋나므로 이번에는 얼리지 않는다.
    Scrolled,
    /// 에이전트가 방금까지 쓴 탭(`Controller::mark_busy`).
    Busy,
    /// 페이지 쪽 도구가 확인되기 전에 출발한 탭: 다음 이동까지는 그 사이의 입력을 알 수 없어 얼리지 않는다.
    HooksLate,
    /// 양식 전송(POST)의 결과 문서이고 그 뒤에 앞으로 가기 항목이 있다(또는 있는지 알 수 없다): POST 결과는 새 기록 항목으로 이동해 얼리는데
    /// 그 이동이 앞으로 가기 항목을 잘라 내므로, 뒤로 가기로 돌아온 결과 문서는 앞으로 가기 항목이 없어질 때까지 얼리지 않는다.
    /// 앱이 뒤에 있는 동안 사용자가 화면에서 보고 있는 POST 결과도 얼리지 않는다: 그런 탭의 복사본은 지금 화면 그림 하나인데,
    /// POST 결과의 복사본은 스크롤해도 되살아나지 않아(GET을 거절하는 사이트) 화면 밖을 읽을 수 없다(`freeze`의 `shown`).
    PostResult,
    /// 시크릿 창의 탭: 디스크에 아무것도 남기지 않도록 얼리지 않는다.
    Private,
    /// 떠나면 이탈 확인 창이 뜰 수 있는 문서: 사용자가 글을 친 문서에 beforeunload 처리기가 있다(눌러 보기만 한 문서의 처리기는 막지 않는다).
    /// 글을 치지 않았는데도 동결 화면으로 바꾸려 하자 떠나기를 물은 문서도 그렇다: 그 창은 "머물기"로 닫고, 그 문서는 사용자가 탭에 돌아오거나
    /// 다른 문서로 갈 때까지 다시 캡처하지 않는다.
    BeforeUnload,
    /// 자바스크립트 대화 상자(alert 등)가 떠 있다: 페이지가 멈춰 있다.
    Dialog,
    /// 숨겨져 있어도 계속 바뀌는 페이지(`liveapp`): 복사본으로 바꾸면 새 소식이 멈춘다.
    LiveApp,
    /// 개발자 도구가 이 탭을 보고 있다.
    DevTools,
    /// 앱·PWA 창(독립 창)의 탭: 자동으로 얼리지 않는다.
    AppWindow,
    /// 페이지가 보내는 중인 큰 업로드·오래 걸리는 요청, 받는 중인 스트림이 있다(`transfers`).
    Transfer,
    /// 중간까지 보고 멈춘 미디어가 있고, 되살릴 때 그 위치를 믿을 수 있게 되돌릴 수 없다(`blob:`·MSE 등): 멈춘 지 얼마 안 됐다.
    PausedMedia,
    /// 소리·캡처 상태를 확인하지 못했다: 확인할 수 있을 때까지(또는 한도 시간까지) 얼리지 않는다.
    Uncertain,
    /// 페이지가 숨겨진 채로도 스크립트를 한창 돌리고 있다(내보내기 파일 만들기 등).
    Working,
    /// 이 탭이 `window.open`으로 연 팝업(로그인·결제 창)이 아직 열려 있거나, 이 탭이 그런 팝업이다: 얼리면 팝업이 `postMessage`로 보내는 결과가 사라져 로그인이 끝나지 않는다.
    Popup,
    /// 동결을 시도했지만 실패했다(캡처·교체 중 오류나 시간 초과): 점점 길게 쉬며 다시 해 본다. 이유를 남기지 않으면 "이유 없이 살아 있는 탭"으로 보였다.
    FreezeFailed,
    /// 이 탭의 렌더러가 죽어 크롬의 오류 화면("앗, 이런!")이 떠 있다: 복사본을 만들 페이지가 없으니 사용자가 새로고침할 때까지 건드리지 않는다.
    Crashed,
    /// 보던 자리·선택을 앱이 스스로 쥐는 편집기(스프레드시트·문서·디자인 도구, 화면 대부분이 `<canvas>`인 앱)라서 자동으로 얼리지 않는다(`editor_skip`):
    /// 복사본에서 되살리면 주소만 다시 불러와 맨 위로 돌아간다. 사용자가 직접 재우는 것은 막지 않는다.
    Editor,
}

impl Skip {
    /// 곧 지나가는 상태라서 점점 길게 쉬지 않고, 그 상태가 바뀌는 대로(다음 주기에) 다시 해 보는 이유.
    /// 입력 중인 폼·미디어처럼 사용자가 해소해야 하는 이유는 아니다.
    pub fn transient(self) -> bool {
        matches!(self, Skip::Busy | Skip::BecameActive | Skip::Navigated | Skip::Scrolled | Skip::Loading | Skip::Dialog | Skip::Transfer | Skip::Working | Skip::Popup)
    }
}

/// 이 주소가 목록의 앱인가: 문서를 앱이 스스로 저장하는 편집기(`Settings::autosave_apps`)나 자동으로 얼리지 않을 편집기(`Settings::editor_apps`).
/// 스킴을 뺀 `호스트[:포트]/경로`가 목록의 항목으로 시작하면 그렇다.
/// 구글 문서 계열의 공개용 주소(`…/d/e/…`)는 편집기가 아니다.
pub fn autosave_app(url: &str, apps: &[String]) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = u.host_str() else { return false };
    let hp = match u.port() {
        Some(p) => format!("{}:{p}", host.to_ascii_lowercase()),
        None => host.to_ascii_lowercase(),
    };
    let key = format!("{hp}{}", u.path());
    apps.iter().any(|a| key.starts_with(a.as_str()) && !key[a.len()..].starts_with("e/"))
}

/// 강한 메모리 절약 모드에서 편집기 탭을 자동으로 얼릴 수 있게 되기까지 숨겨진 채 쉰 시간(ms).
pub const EDITOR_STRONG_IDLE_MS: u64 = 30 * 60_000;

/// 자동 동결(예산·쓰지 않은 시간·앱을 오래 떠남)이 이 탭을 건너뛰는가: 보던 자리·선택을 앱이 쥐는 편집기다(`Skip::Editor`).
/// 주소가 알려진 편집기(`Settings::editor_apps`)이거나, 동결하려던 때 화면 대부분이 `<canvas>`인 문서로 드러났다(`canvas`, `js::CANVAS_APP`).
/// 기본은 언제나 건너뛴다. 강한 메모리 절약 모드(`strong_memory_saving`)에서는 숨겨진 채 `EDITOR_STRONG_IDLE_MS` 넘게 쉰 탭만 얼릴 수 있다:
/// 보이는 탭(앱을 오래 떠났을 때 보던 탭 포함)은 그때도 얼리지 않는다. 사용자가 직접 재우는 것(`freeze_now`)은 이 규칙을 보지 않는다.
pub fn editor_skip(tab: &Tab, s: &Settings, now: u64, canvas: bool) -> Option<Skip> {
    if !canvas && !autosave_app(&tab.url, &s.editor_apps) {
        return None;
    }
    let aged = s.strong_memory_saving && !tab.visible && now.saturating_sub(tab.last_active) >= EDITOR_STRONG_IDLE_MS;
    (!aged).then_some(Skip::Editor)
}

/// 탭 정보만으로 판단하는 부분.
pub fn quick_why_not(tab: &Tab, s: &Settings, base: &str) -> Option<Skip> {
    why_not(tab, s, base, false)
}

/// 사용자가 재우지 않기로 한 탭인가: 탭 하나에 켠 것(`Tab::keep`)이거나 사이트 목록(`Settings::never_freeze`)에 든 사이트다.
/// 동결을 시작할 때(`why_not`)와 캡처하는 사이·교체 직전(`freeze.rs`)에 같은 기준으로 본다: 캡처하는 사이에 켠 것도 얼리지 않는다.
pub fn kept(tab: &Tab, s: &Settings) -> Option<Skip> {
    kept_at(tab, &tab.url, &s.never_freeze)
}

/// `kept`와 같되 사이트 목록을 탭의 진짜 주소 `url`에 댄다. 동결 화면(복사본)인 탭의 `tab.url`은 앱 내부 주소라서 그대로 대면 호스트가 어긋난다:
/// 동결 화면에는 원래 주소를 넣어야 재우지 않을 사이트의 동결된 형제 탭이 버리기·자동 보관에서 빠진다.
/// 동결·버리기·보관의 모든 결정이 이 하나의 기준을 쓴다(`Inner::exempt_skip`).
pub fn kept_at(tab: &Tab, url: &str, never_freeze: &[String]) -> Option<Skip> {
    if tab.keep {
        return Some(Skip::KeepTab);
    }
    host_in_list(url, never_freeze).then_some(Skip::NeverDomain)
}

/// `quick_why_not`과 같되, `allow_visible`이면 보이는 탭도 막지 않는다(앱이 오래 뒤에 있을 때의 동결).
pub fn why_not(tab: &Tab, s: &Settings, base: &str, allow_visible: bool) -> Option<Skip> {
    if tab.visible && !allow_visible { return Some(Skip::Active); }
    if tab.crashed { return Some(Skip::Crashed); }
    if tab.pinned { return Some(Skip::Pinned); }
    if tab.keep { return Some(Skip::KeepTab); }
    if tab.audible { return Some(Skip::Audible); }
    if tab.capturing { return Some(Skip::Capturing); }
    if tab.devtools { return Some(Skip::DevTools); }
    if frozen_url::is_frozen(base, &tab.url) { return Some(Skip::AlreadyFrozen); }
    if !is_http(&tab.url) { return Some(Skip::NotHttp); }
    if !tab.attached { return Some(Skip::NoSession); }
    if tab.loading { return Some(Skip::Loading); }
    if let Some(sk) = kept(tab, s) { return Some(sk); }
    if tab.live_app { return Some(Skip::LiveApp); }
    None
}

/// 탭별 메모리를 모를 때의 동결 후보: 창마다 "활성 탭 + 최근 쓴 `live_recent`개"만 살리고, 나머지 중 `grace_ms`가 지난 것.
/// 이미 동결된 탭은 살아 있는 자리를 차지하지 않는다. 메모리 예산까지 보는 전체 규칙은 `budget::plan`.
pub fn freeze_candidates(tabs: &[Tab], now: u64, s: &Settings, base: &str) -> Vec<String> {
    let none = Default::default();
    let i = crate::budget::Inputs {
        tabs, now, settings: s, base, mem: None, held: &none, leaving: &none, revived: &Default::default(), inactive_since: None, still: &none, canvas: &none,
    };
    crate::budget::plan(&i, &mut None).freeze
}

/// 자동 보관을 켰고(`auto_archive`) 열린 탭이 `max_tabs`를 넘으면, 오래 안 쓴 고정 아닌 동결 탭부터 넘친 만큼 보관 대상으로 돌려준다.
/// 끄면 `max_tabs`가 얼마든(0이어도) 아무것도 돌려주지 않는다: 끈 것은 상한이 0인 것이 아니다.
/// `exempt`는 재우지 않기 대상인 탭(탭 하나에 켠 것과, 동결 화면의 원래 주소가 사이트 목록에 든 것)을 가려내는 하나의 기준이다.
pub fn archive_victims(tabs: &[Tab], auto_archive: bool, max_tabs: usize, base: &str, exempt: &dyn Fn(&Tab) -> bool) -> Vec<String> {
    if !auto_archive {
        return Vec::new();
    }
    let over = tabs.len().saturating_sub(max_tabs);
    if over == 0 {
        return Vec::new();
    }
    let mut v: Vec<&Tab> = tabs.iter().filter(|t| frozen_url::is_frozen(base, &t.url) && !t.pinned && !t.visible && !exempt(t)).collect();
    v.sort_by_key(|t| t.last_active);
    v.into_iter().take(over).map(|t| t.id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "http://tabripple.invalid/f/";

    fn tab(id: &str, url: &str, last: u64) -> Tab {
        Tab {
            id: id.into(), url: url.into(), title: id.into(), opener: None, window_id: 0, pinned: false, audible: false,
            capturing: false, visible: false, loading: false, attached: true, last_active: last, strip: None, live_app: false, devtools: false, keep: false, crashed: false, visited: true,
        }
    }

    /// 탭에 켠 재우지 않기만 보는 기준(사이트 목록은 컨트롤러 쪽 기준이 본다).
    fn flag(t: &Tab) -> bool {
        t.keep
    }

    #[test]
    fn kept_at_checks_the_site_list_against_the_given_real_address() {
        let list = vec!["frozen.test".to_string()];
        let copy = tab("c", &format!("{B}abc?u=x"), 0);
        // 동결 화면의 주소(앱 내부 주소)로는 사이트 목록에 걸리지 않는다. 원래 주소로 대면 걸린다
        assert_eq!(kept_at(&copy, &copy.url, &list), None);
        assert_eq!(kept_at(&copy, "https://m.frozen.test/p", &list), Some(Skip::NeverDomain));
        let mut k = copy.clone();
        k.keep = true;
        assert_eq!(kept_at(&k, "https://other.test/", &list), Some(Skip::KeepTab));
    }

    fn settings() -> Settings {
        Settings { live_recent: 2, grace_ms: 10_000, ..Settings::default() }
    }

    #[test]
    fn keeps_active_plus_recent_and_freezes_the_rest_after_grace() {
        let mut tabs: Vec<Tab> = (0..6).map(|i| tab(&format!("t{i}"), &format!("https://s{i}.com/"), 1000 + i as u64 * 1000)).collect();
        tabs[5].visible = true;
        // 최근순: t5(활성) t4 t3 | t2 t1 t0
        let c = freeze_candidates(&tabs, 100_000, &settings(), B);
        let mut c2 = c.clone();
        c2.sort();
        assert_eq!(c2, vec!["t0", "t1", "t2"]);
        // grace가 안 지났으면 후보가 아니다
        assert!(freeze_candidates(&tabs, 10_000,&settings(), B).is_empty());
    }

    #[test]
    fn guards_protect_tabs() {
        let s = settings();
        let mut p = tab("p", "https://a.com/", 0);
        p.pinned = true;
        let mut au = tab("au", "https://a.com/", 0);
        au.audible = true;
        let mut cap = tab("cap", "https://a.com/", 0);
        cap.capturing = true;
        let mut ld = tab("ld", "https://a.com/", 0);
        ld.loading = true;
        let mut na = tab("na", "https://a.com/", 0);
        na.attached = false;
        assert_eq!(quick_why_not(&p, &s, B), Some(Skip::Pinned));
        assert_eq!(quick_why_not(&au, &s, B), Some(Skip::Audible));
        assert_eq!(quick_why_not(&cap, &s, B), Some(Skip::Capturing));
        assert_eq!(quick_why_not(&ld, &s, B), Some(Skip::Loading));
        assert_eq!(quick_why_not(&na, &s, B), Some(Skip::NoSession));
        assert_eq!(quick_why_not(&tab("x", "chrome://version/", 0), &s, B), Some(Skip::NotHttp));
        assert_eq!(quick_why_not(&tab("m", "https://mail.google.com/mail", 0), &s, B), Some(Skip::NeverDomain));
        assert_eq!(quick_why_not(&tab("f", &format!("{B}abc?u=x"), 0), &s, B), Some(Skip::AlreadyFrozen));
        assert_eq!(quick_why_not(&tab("ok", "https://a.com/", 0), &s, B), None);
        let mut live = tab("l", "https://chat.example/", 0);
        live.live_app = true;
        assert_eq!(quick_why_not(&live, &s, B), Some(Skip::LiveApp));
        // 앱이 오래 뒤에 있을 때는 보이는 탭도 대상이지만 다른 조건은 그대로다
        let mut vis = tab("v", "https://a.com/", 0);
        vis.visible = true;
        assert_eq!(quick_why_not(&vis, &s, B), Some(Skip::Active));
        assert_eq!(why_not(&vis, &s, B, true), None);
        vis.pinned = true;
        assert_eq!(why_not(&vis, &s, B, true), Some(Skip::Pinned));
    }

    /// "이 탭 재우지 않기"를 켠 탭은 보이는 탭을 얼리는 경로(앱이 오래 뒤에 있을 때)에서도, 한눈에 보는 확인(`quick_why_not`)에서도 얼리지 않는다.
    /// 사이트 목록과 탭 하나에 켠 것은 이유가 다르다. 둘 다 `kept`가 같은 기준으로 알려 주므로 캡처하는 사이에 켠 것도 같은 이유로 잡힌다.
    #[test]
    fn a_kept_tab_is_skipped_on_every_check_and_the_reason_says_which_kind() {
        let s = settings();
        let mut k = tab("k", "https://a.com/", 0);
        assert_eq!(kept(&k, &s), None);
        k.keep = true;
        assert_eq!(kept(&k, &s), Some(Skip::KeepTab));
        assert_eq!(quick_why_not(&k, &s, B), Some(Skip::KeepTab));
        k.visible = true;
        assert_eq!(why_not(&k, &s, B, true), Some(Skip::KeepTab), "the app-away route may take visible tabs, but not this one");
        // 탭에 켠 것이 사이트 목록보다 먼저 보인다
        let mut both = tab("m", "https://mail.google.com/", 0);
        assert_eq!(kept(&both, &s), Some(Skip::NeverDomain));
        both.keep = true;
        assert_eq!(kept(&both, &s), Some(Skip::KeepTab));
        // 끄면 다시 대상이다
        k.keep = false;
        assert_eq!(why_not(&k, &s, B, true), None);
        // 후보 계산(메모리를 모를 때의 바닥 규칙)에서도 빠진다
        let mut tabs: Vec<Tab> = (0..4).map(|i| tab(&format!("t{i}"), &format!("https://s{i}.com/"), 1000 + i as u64)).collect();
        tabs[0].keep = true;
        let mut c = freeze_candidates(&tabs, 100_000, &Settings { live_recent: 0, ..settings() }, B);
        c.sort();
        assert_eq!(c, vec!["t1", "t2"]);
    }

    #[test]
    fn frozen_tabs_do_not_take_live_slots() {
        let mut tabs = vec![tab("f1", &format!("{B}x?u=https%3A%2F%2Fa.com%2F"), 5000), tab("f2", &format!("{B}y?u=https%3A%2F%2Fb.com%2F"), 5000)];
        tabs.extend((0..4).map(|i| tab(&format!("t{i}"), "https://s.com/", 1000 + i as u64)));
        tabs[2 + 3].visible = true;
        let c = freeze_candidates(&tabs, 100_000, &settings(), B);
        assert_eq!(c, vec!["t0"]);
    }

    #[test]
    fn windows_are_budgeted_separately() {
        let mut tabs: Vec<Tab> = (0..8).map(|i| tab(&format!("t{i}"), "https://s.com/", 1000 + i as u64)).collect();
        for t in tabs.iter_mut().skip(4) {
            t.window_id = 9;
        }
        let s = Settings { live_recent: 0, ..settings() };
        let mut c = freeze_candidates(&tabs, 100_000, &s, B);
        c.sort();
        assert_eq!(c, vec!["t0", "t1", "t2", "t4", "t5", "t6"]);
    }

    #[test]
    fn archive_takes_lru_unpinned_frozen_tabs_down_to_the_cap() {
        let mut tabs = vec![
            tab("live", "https://a.com/", 1),
            tab("f_old", &format!("{B}1?u=x"), 10),
            tab("f_pin", &format!("{B}2?u=x"), 5),
            tab("f_new", &format!("{B}3?u=x"), 50),
            tab("f_mid", &format!("{B}4?u=x"), 20),
        ];
        tabs[2].pinned = true;
        assert!(archive_victims(&tabs, true, 5, B, &flag).is_empty());
        assert_eq!(archive_victims(&tabs, true, 3, B, &flag), vec!["f_old", "f_mid"]);
        // 후보가 모자라면 있는 만큼만
        assert_eq!(archive_victims(&tabs, true, 0, B, &flag), vec!["f_old", "f_mid", "f_new"]);
        // "재우지 않기"를 켠 탭은 동결 화면이어도(되살리는 중) 보관함으로 옮겨 닫지 않는다
        tabs[1].keep = true;
        assert_eq!(archive_victims(&tabs, true, 0, B, &flag), vec!["f_mid", "f_new"]);
    }

    /// 개발자 도구가 열린 탭은 얼리지 않는다. 곧 지나가는 이유만 점점 길게 쉬지 않고 다시 해 본다.
    #[test]
    fn devtools_tabs_are_never_frozen_and_only_passing_reasons_are_transient() {
        let mut d = tab("d", "https://a.com/", 0);
        d.devtools = true;
        assert_eq!(quick_why_not(&d, &settings(), B), Some(Skip::DevTools));
        // 고정된 탭의 이유가 개발자 도구보다 먼저다(이유는 하나만 남긴다)
        d.pinned = true;
        assert_eq!(quick_why_not(&d, &settings(), B), Some(Skip::Pinned));
        for sk in [Skip::Busy, Skip::BecameActive, Skip::Navigated, Skip::Scrolled, Skip::Loading, Skip::Dialog, Skip::Transfer, Skip::Working, Skip::Popup] {
            assert!(sk.transient(), "{sk:?}");
        }
        for sk in [Skip::FormInput, Skip::Media, Skip::BeforeUnload, Skip::PausedMedia, Skip::Uncertain, Skip::LiveApp, Skip::DevTools, Skip::AppWindow, Skip::FreezeFailed, Skip::Crashed] {
            assert!(!sk.transient(), "{sk:?}");
        }
    }

    /// 렌더러가 죽은 탭(크롬 오류 화면)은 얼리지 않는다. 사용자가 보고 있지 않아도, 앱이 오래 뒤에 있어 보이는 탭까지 얼릴 때도 그렇다.
    #[test]
    fn crashed_tabs_are_left_alone() {
        let mut c = tab("c", "https://map.naver.com/p/train", 0);
        assert_eq!(quick_why_not(&c, &settings(), B), None);
        c.crashed = true;
        assert_eq!(quick_why_not(&c, &settings(), B), Some(Skip::Crashed));
        c.visible = true;
        assert_eq!(why_not(&c, &settings(), B, true), Some(Skip::Crashed));
    }

    /// 문서를 앱이 스스로 저장하는 편집기는 주소로 가린다: 구글 문서·스프레드시트·프레젠테이션·그림의 편집 주소만이고, 공개용(`/d/e/`)과 설문 응답 화면은 아니다.
    #[test]
    fn autosave_editors_are_told_apart_by_address() {
        let apps = Settings::default().autosave_apps;
        for u in [
            "https://docs.google.com/spreadsheets/d/1yZ263Ei8E/edit?gid=0#gid=0",
            "https://docs.google.com/document/d/abc/edit",
            "https://docs.google.com/presentation/d/abc/edit#slide=id.p",
            "https://docs.google.com/drawings/d/abc/edit",
            "https://DOCS.google.com/document/d/abc/edit",
        ] {
            assert!(autosave_app(u, &apps), "{u}");
        }
        for u in [
            "https://docs.google.com/forms/d/e/1FAIpQ/viewform",
            "https://docs.google.com/document/d/e/2PACX/pub",
            "https://docs.google.com/spreadsheets/u/0/",
            "https://docs.google.com.evil.example/spreadsheets/d/abc/edit",
            "https://evil.example/docs.google.com/spreadsheets/d/abc/edit",
            "https://www.google.com/",
            "tabripple://frozen/x",
        ] {
            assert!(!autosave_app(u, &apps), "{u}");
        }
        assert!(autosave_app("http://127.0.0.1:8080/sheets-like.html?hang", &["127.0.0.1:8080/sheets-like".to_string()]));
        assert!(!autosave_app("http://127.0.0.1:8081/sheets-like.html", &["127.0.0.1:8080/sheets-like".to_string()]));
        assert!(!autosave_app("https://docs.google.com/spreadsheets/d/abc/edit", &[]));
    }

    /// 끄면 진짜로 꺼진다: 상한이 얼마든(0이나 탭 수보다 작아도) 보관 대상이 없다.
    #[test]
    fn archive_off_is_off_not_a_zero_cap() {
        let tabs = vec![tab("live", "https://a.com/", 1), tab("f_old", &format!("{B}1?u=x"), 10), tab("f_new", &format!("{B}3?u=x"), 50)];
        for cap in [0, 1, 2, 30] {
            assert!(archive_victims(&tabs, false, cap, B, &flag).is_empty(), "cap {cap}");
        }
        assert_eq!(archive_victims(&tabs, true, 0, B, &flag), vec!["f_old", "f_new"]);
        // 기본 설정은 꺼져 있다
        assert!(!Settings::default().auto_archive);
    }
}
