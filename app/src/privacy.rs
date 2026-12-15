//! 밖으로 나가는 연결 정리: 보안 경계(악성 코드·적대적 페이지·다른 사람에게 새는 길)에 걸리는 것만 막고, 구글과 이야기하는 편의 기능은 크롬 기본대로 둔다.
//! 무엇이 네트워크로 나가는지와 그 까닭은 README의 "밖으로 나가는 연결" 절에 적는다. 근거는 크로미움 156.0.8078.88·CEF 8078 소스다.
//!
//! - 스위치는 브라우저 프로세스 명령줄에 더한다(`App::on_before_command_line_processing`). 릴리스는 받은 명령줄을 쓰지 않으므로
//!   (`Settings::command_line_args_disabled`) 사용자가 이 값을 명령줄로 되돌릴 수 없다.
//! - 설정값(prefs)은 두 갈래다.
//!   - 강제(`ENFORCED_PREFS`): 프로필이 만들어질 때마다(전역 프로필, 크롬 UI가 만드는 다른 프로필) 다시 건다. 통계·광고·계정 연동처럼 사용자가 바꿀 이유가 없거나 바꿔도 동작하지 않는 것만 둔다.
//!   - 처음 값(`SEEDED_PREFS`): 프로필마다 딱 한 번(`SEED_VERSION` 표지 파일) 걸고 그 뒤로는 건드리지 않는다. 사용자가 크롬 설정 화면에서 바꾼 값이 다음 실행에도 남는다.
//!     크롬 기본값과 같은 것(주소창 제안, 미리 연결, 비밀번호 유출 확인)은 걸 필요가 없고, 옛 판이 건 값이 남아 있으면 한 번만 기본으로 되돌린다.
//!     이 일은 표지 판마다 그 판에서 새로 생긴 일만 한다(`MIGRATIONS`): 판이 올라도 앞 판의 일을 다시 하지 않아, 그 사이 사용자가 한 선택이 남는다.
//!   번역(`translate.*`)은 크롬 기본(켬)을 그대로 두어 사용자의 선택이 남는다(대상 언어만 처음에 한국어로 채운다).
//! - `--disable-background-networking`은 쓰지 않는다: 확장 자동 업데이트도 멈춘다
//!   (`chrome/browser/extensions/chrome_extensions_browser_client.cc`의 `IsBackgroundUpdateAllowed`). 웹 스토어 설치·업데이트는 남겨야 한다.

use cef::*;

/// 명령줄에 더하는 스위치(값이 없으면 `None`).
pub const SWITCHES: &[(&str, Option<&str>)] = &[
    // 구글 도메인의 오류 보고(Domain Reliability) 업로드를 끈다
    ("disable-domain-reliability", None),
    // `<a ping>`(하이퍼링크 감사) 요청을 보내지 않는다
    ("no-pings", None),
    // 동기화 끄기(CEF 빌드에는 구글 API 키가 없어 어차피 되지 않지만 시도도 하지 않게)
    ("disable-sync", None),
    // 컴포넌트 업데이터의 설치·업데이트 결과 보고(event ping)를 보내지 않는다. 업데이트 확인 자체는 남는다(CRLSet 등 보안 데이터)
    ("component-updater", Some("disable-pings")),
];

/// 옛 판이 강제로 걸던 WebRTC IP 처리 방식(`webrtc.ip_handling_policy`). 지금은 크롬 기본을 쓴다: 크롬은 사설 IP를 mDNS 이름(`….local`) 뒤에 숨겨 내보내므로
/// 기본 정책도 사이트에 사설 주소를 더 보이지 않는다. 이 값은 같은 PC의 두 연결(데이터 채널 시험 등)도 막아 크롬과 달랐다(`RETIRED_SEEDS`가 한 번 되돌린다).
const OLD_WEBRTC_POLICY: &str = "default_public_interface_only";

/// 끄는 크로미움 기능(`--disable-features`). 이름은 `BASE_FEATURE(kName…)`에서 앞의 k를 뺀 것이다. 모르는 이름은 크로미움이 무시한다.
pub const DISABLED_FEATURES: &[&str] = &[
    // 새 탭 페이지: 로고·두들과 구글 바는 크롬 기본대로 둔다(편의 기능). 가운데 광고 칸(프로모션)만 끈다.
    // 캘린더·드라이브·아웃룩 모듈도 크롬 기본이다(구글 계정 로그인이 없어 실제로는 나오지 않는다). 마이크로소프트 계정 연결 모듈은 아웃룩 모듈 전용이라 끈 채로 둔다
    "NtpMiddleSlotPromo",
    "NtpMicrosoftAuthenticationModule",
    // 주소창 AI 모드 자격 확인(aim_eligibility_service: 시작할 때 구글에 묻는다)
    "AimEnabled",
    "AimServerEligibilityEnabled",
    // 최적화 가이드(방문 주소 힌트·언어 감지 모델·온디바이스 모델)는 크롬 기본대로 둔다. 모델 사용 기록을 구글에 올리는 품질 로그만 끈다
    "ModelQualityLogging",
    // 크롬캐스트·DIAL 기기 찾기(로컬 네트워크에 mDNS·SSDP를 뿌린다)
    "MediaRouter",
];

/// 끄는 Blink 기능(`--disable-blink-features`). `--remote-debugging-pipe`(컨트롤러의 CDP 연결)가 켜면 `navigator.webdriver`가 true가 되고
/// 구글 로그인이 "이 브라우저는 안전하지 않을 수 있습니다"로 막힌다. `AutomationControlled`를 끄면 false로 돌아온다.
/// 대가: 사이트가 자동화 중인지 알 수 없다(에이전트가 조종하는 탭도 마찬가지).
pub const DISABLED_BLINK_FEATURES: &[&str] = &["AutomationControlled"];

/// 설정값 하나.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pref {
    Bool(bool),
    Int(i32),
    Str(&'static str),
}

/// 강제 프로필 설정값(프로필이 만들어질 때마다 건다). 이름은 크로미움 156의 pref_names에서 확인했다.
/// 보안 경계와 통계·광고·계정 연동만 둔다. 사용자가 크롬 설정 화면에서 바꾸고 싶어 할 편의 기능은 `SEEDED_PREFS`에 둔다.
pub const ENFORCED_PREFS: &[(&str, Pref)] = &[
    ("enable_a_ping", Pref::Bool(false)),
    // 확장 보고(열어 본 페이지의 내용 일부를 구글로)는 늘 끈다. 표준 보호와 향상된 보호는 `plan_seeds`가 다룬다
    ("safebrowsing.scout_reporting_enabled", Pref::Bool(false)),
    // "검색 및 탐색 개선"(방문 주소를 구글로) 끄기
    ("url_keyed_anonymized_data_collection.enabled", Pref::Bool(false)),
    // 크롬 로그인(구글 계정)과 웹 로그인 연동 끄기: 동기화 서비스가 없어 켜 봐야 동작하지 않는다
    ("signin.allowed", Pref::Bool(false)),
    ("media_router.enable_media_router", Pref::Bool(false)),
    // 광고용 Privacy Sandbox API(관심 주제, 보호된 잠재고객, 광고 측정) 끄기
    ("privacy_sandbox.m1.topics_enabled", Pref::Bool(false)),
    ("privacy_sandbox.m1.fledge_enabled", Pref::Bool(false)),
    ("privacy_sandbox.m1.ad_measurement_enabled", Pref::Bool(false)),
];

/// 지금 걸려 있는 처음 값(프로필마다 한 번만 건다). 사용자가 크롬 설정 화면에서 바꾸면 그 값이 남는다. `MIGRATIONS`에서 거둔 것을 뺀 결과와 같다(시험이 확인한다).
/// 주소창 제안(`search.suggest_enabled`), 미리 연결(`net.network_prediction_options`, 표준), 비밀번호 유출 확인(`profile.password_manager_leak_detection`)은
/// 크롬 기본이 켬이라 여기 없다(걸지 않는 것이 기본값이다).
pub const SEEDED_PREFS: &[(&str, Pref)] = &[
    // 입력한 글을 구글 맞춤법 서비스로 보내는 "향상된 맞춤법 검사"는 끈 채로 시작한다(macOS 맞춤법 검사는 시스템 것을 쓴다)
    ("spellcheck.use_spelling_service", Pref::Bool(false)),
];

/// 거두는 값을 누가 걸었나.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 표지 없이 시작 때마다 강제로 걸던 시절(`759510e`~)의 값. 사용자가 바꿔도 다음 시작이 덮어써 왔으므로 지금 그 값이면 우리가 건 것이다.
    Forced,
    /// 앞선 표지 판의 단계가 처음 값으로 걸고 표지에 적어 둔 값(`SeedState::seeded`). 적혀 있고 그 뒤 한 번도 바뀐 적이 없을 때만 거둔다.
    Recorded,
}

/// 표지 판 하나가 하는 일. 판을 올릴 때는 그 판에서 새로 생긴 일만 적는다: 앞 판의 일은 이미 끝났고 사용자가 그 뒤에 한 선택은 건드리지 않는다.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub version: u32,
    /// 옛 판이 건 값을 거둔다: 지금도 그 값 그대로일 때만(`Origin`에 따라 우리가 건 값임을 확인한 뒤) 크롬 기본으로 되돌린다.
    pub retire: &'static [(&'static str, Pref, Origin)],
    /// 이 판에서 새로 거는 처음 값.
    pub seed: &'static [(&'static str, Pref)],
}

/// 표지 판별 단계(판 번호 오름차순). 표지가 없는 프로필은 모든 단계를 차례로 거치고, 표지가 있는 프로필은 자기 판 뒤의 단계만 거친다.
/// - 1: 설정값이 처음 실제로 걸린 `759510e` 이후의 값을 거둔다(주소창 제안, 미리 연결, 비밀번호 유출 확인). 오류 화면 제안과 맞춤법 서비스를 끈 채로 시작시켰다.
/// - 2: 오류 화면 제안(판 1이 시작시킨 값)과 WebRTC IP 처리(판 1까지 강제 설정값이어서 프로필 파일에 값이 남아 있다)를 크롬 기본으로 돌렸다.
/// - 3: `759510e`가 강제로 끄던 번역(`translate.enabled`)을 크롬 기본(켬)으로 돌렸다. `364e4b8`이 강제를 없앴지만 이미 적힌 값이 프로필에 남아 번역이 계속 꺼져 있었다.
///   표지 판 1·2 프로필에도 같은 값이 남을 수 있어 새 판으로 올린다. 사용자가 판 1·2 시절에 직접 끈 것과 가려낼 길이 없어 지금 꺼져 있으면 한 번 켠다(그 뒤의 선택은 남는다).
/// - 4: 웹 언어 목록(`Accept-Language`, `navigator.languages`)이 UI 언어 하나(`ko`)로 줄어 있으면 크롬 기본 목록으로 한 번 되돌린다(`language_fix`). 값이 언어마다 달라
///   이 표에는 적지 않고 `apply_profile_prefs`가 따로 건다.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        retire: &[
            ("search.suggest_enabled", Pref::Bool(false), Origin::Forced),
            ("net.network_prediction_options", Pref::Int(2), Origin::Forced),
            ("profile.password_manager_leak_detection", Pref::Bool(false), Origin::Forced),
        ],
        seed: &[("alternate_error_pages.enabled", Pref::Bool(false)), ("spellcheck.use_spelling_service", Pref::Bool(false))],
    },
    Migration {
        version: 2,
        retire: &[("alternate_error_pages.enabled", Pref::Bool(false), Origin::Recorded), ("webrtc.ip_handling_policy", Pref::Str(OLD_WEBRTC_POLICY), Origin::Forced)],
        seed: &[],
    },
    Migration { version: 3, retire: &[("translate.enabled", Pref::Bool(false), Origin::Forced)], seed: &[] },
    Migration { version: LANGUAGE_FIX_VERSION, retire: &[], seed: &[] },
];

/// 처음 값을 걸었다는 표지의 판(`MIGRATIONS`의 마지막 판). 처음 값 목록이 바뀌어 다시 걸어야 하면 `MIGRATIONS`에 새 판을 더하고 올린다.
pub const SEED_VERSION: u32 = 4;

/// 웹 언어 목록을 한 번 바로잡는 표지 판(`language_fix`).
pub const LANGUAGE_FIX_VERSION: u32 = 4;
/// 크롬의 웹 언어 설정. `accept_languages`가 `Accept-Language` 머리글과 `navigator.languages`가 되고(CEF `browser_prefs::GetAcceptLanguageList`),
/// `selected_languages`는 설정 화면(chrome://settings/languages)의 목록이다. 크롬은 앞의 것을 뒤의 것으로 다시 만들므로 둘을 함께 맞춘다.
pub const ACCEPT_LANGUAGES_PREF: &str = "intl.accept_languages";
pub const SELECTED_LANGUAGES_PREF: &str = "intl.selected_languages";
/// 크로미움 번역 글 `IDS_ACCEPT_LANGUAGES`의 번호(CEF 156.0.26 `locale.pak`): UI 언어마다 크롬이 처음 쓰는 웹 언어 목록(한국어 "ko-KR,ko,en-US,en").
/// 판이 바뀌면 `accept_languages_resource_matches_the_cef_locale_files` 시험이 알려 준다.
pub const IDS_ACCEPT_LANGUAGES: i32 = 209;

/// 표지 판 4 전의 프로필에서 웹 언어 목록이 UI 언어 하나로 줄어 있으면 크롬 기본 목록(`default`, UI 언어의 `IDS_ACCEPT_LANGUAGES`)을 돌려준다.
/// 앱이 UI 언어를 macOS에 맞추기 전(`334aadf`, 그때는 늘 en-US로 켜졌다)에 만든 한국어 프로필은 두 설정이 "ko" 하나로 남아, 같은 판으로 새로 만든 프로필이나
/// 크롬("ko-KR,ko;q=0.9,en-US;q=0.8,en;q=0.7")과 달리 `Accept-Language: ko`를 보냈다. 판 4가 한 번만 고치므로 그 뒤 사용자가 설정 화면에서 고른 목록은 남는다.
/// 그 전에 사용자가 일부러 UI 언어 하나만 남긴 경우와 가려낼 길이 없어 그때도 한 번 되돌린다(판 3의 번역과 같은 방식).
pub fn language_fix(marker_version: u32, accept: &str, selected: &str, default: &str) -> Option<String> {
    let (accept, selected, default) = (accept.trim(), selected.trim(), default.trim());
    if marker_version >= LANGUAGE_FIX_VERSION || accept != selected || accept.is_empty() || accept.contains(',') || default == accept {
        return None;
    }
    // 기본 목록이 그 언어로 시작하고 더 많은 언어를 담고 있을 때만(다른 언어로 바꿔 둔 것은 사용자의 선택이다)
    let first = default.split(',').next().unwrap_or_default();
    let base = first.split('-').next().unwrap_or_default();
    let same_language = accept.eq_ignore_ascii_case(first) || accept.eq_ignore_ascii_case(base);
    (same_language && default.contains(',')).then(|| default.to_string())
}

/// 세이프 브라우징 표준 보호·향상된 보호 설정 이름.
pub const SAFE_BROWSING_ENABLED: &str = "safebrowsing.enabled";
pub const SAFE_BROWSING_ENHANCED: &str = "safebrowsing.enhanced";

/// 프로필 폴더의 표지 파일 이름. 처음 값을 걸었는지와 세이프 브라우징을 어떻게 두었는지를 적는다.
pub const SEED_FILE: &str = "tabripple-prefs.json";

/// 처음 값으로 걸어 둔 설정과 그때 건 값(설정 이름 → 값).
pub type SeededValues = std::collections::BTreeMap<String, serde_json::Value>;

/// 표지 파일에 적는 상태.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeedState {
    /// 처음 값을 건 판(0 = 아직 안 걸었다).
    pub version: u32,
    /// 키가 있어서 표준 보호를 켜 둔 적이 있는가(그 뒤로는 사용자가 끈 것을 존중한다).
    pub safe_browsing_on: bool,
    /// 처음 값으로 걸었고 그 뒤 한 번도 바뀌지 않은 설정과 그때 건 값. 시작할 때마다 지금 값과 견주어 달라진 것은 지운다(사용자가 바꿨다는 뜻).
    /// 나중 판이 그 처음 값을 거둘 때, 여기 적힌 값 그대로인 것만 되돌린다. `None`은 이 칸이 없던 옛 표지(`legacy_record`로 짐작한다).
    pub seeded: Option<SeededValues>,
}

impl SeedState {
    /// 표지 파일 내용. 읽을 수 없거나 모양이 다르면 처음(아직 안 건 상태)으로 본다.
    pub fn parse(text: &str) -> SeedState {
        let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
        SeedState {
            version: v["version"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
            safe_browsing_on: v["safe_browsing_on"].as_bool().unwrap_or(false),
            seeded: v["seeded"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
        }
    }

    pub fn render(&self) -> String {
        let mut v = serde_json::json!({ "version": self.version, "safe_browsing_on": self.safe_browsing_on });
        if let Some(seeded) = &self.seeded {
            v["seeded"] = serde_json::Value::Object(seeded.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
        }
        v.to_string()
    }
}

fn pref_json(pref: Pref) -> serde_json::Value {
    match pref {
        Pref::Bool(b) => serde_json::json!(b),
        Pref::Int(i) => serde_json::json!(i),
        Pref::Str(s) => serde_json::json!(s),
    }
}

/// 처음 값을 적어 두기 전의 표지(`seeded` 칸이 없다)가 판 `version`까지 걸어 둔 처음 값. 그 판들의 단계를 차례로 따라가 얻는다.
fn legacy_record(version: u32) -> SeededValues {
    let mut seeded = SeededValues::new();
    for m in MIGRATIONS.iter().filter(|m| m.version <= version) {
        for (name, ..) in m.retire {
            seeded.remove(*name);
        }
        for (name, value) in m.seed {
            seeded.insert((*name).to_string(), pref_json(*value));
        }
    }
    seeded
}

/// 표지에 적힌 값(`value`)에 해당하는 처음 값. 모르는 이름이나 값이면 None(미래 판이 적은 것이다: 그대로 둔다).
fn seed_pref(name: &str, value: &serde_json::Value) -> Option<Pref> {
    MIGRATIONS.iter().flat_map(|m| m.seed).find(|(n, p)| *n == name && &pref_json(*p) == value).map(|(_, p)| *p)
}

/// 걸 일 한 가지.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Set(&'static str, Pref),
    /// 크롬 기본값으로 되돌린다(설정값을 지운다).
    Reset(&'static str),
}

fn step_name(step: &Step) -> &'static str {
    match step {
        Step::Set(name, _) | Step::Reset(name) => name,
    }
}

/// 이번 시작에 걸 처음 값과 되돌릴 옛 값, 세이프 브라우징 설정, 그리고 새로 적을 표지 상태. `equals(이름, 값)`은 지금 그 설정이 그 값인지 알려 준다.
/// - 처음 값과 옛 값 거두기: 표지의 판(`state.version`)보다 새로운 단계(`MIGRATIONS`)만 판 순서대로 한 번씩 거친다. 앞 판의 일은 다시 하지 않으므로
///   사용자가 그 뒤에 한 선택(주소창 제안, 미리 연결, 맞춤법 서비스 등)은 판이 올라도 그대로 남는다. 표지가 없으면 모든 단계를 거친다.
///   거두기는 지금 값이 옛 값 그대로이고 그 값을 우리가 건 것이 확실할 때만 한다(`Origin`). 우리가 처음 값으로 건 것은 표지에 적어 두고(`SeedState::seeded`),
///   시작할 때마다 지금 값과 견주어 달라졌으면 적힌 것을 지운다. 그래서 사용자가 바꿨다가 우연히 같은 값이 된 경우를 빼면 우리가 건 값만 되돌린다.
/// - 세이프 브라우징: 키가 없으면 늘 끈다(위협 목록을 받지 못해 보호 없이 요청만 나간다. 향상된 보호도 같다). 키가 있으면 표준 보호를 한 번 켜고,
///   그 뒤로는 건드리지 않는다: 사용자가 끄거나 향상된 보호를 골라도 그대로 남는다.
pub fn plan_seeds(state: &SeedState, has_api_key: bool, equals: &dyn Fn(&str, Pref) -> bool) -> (Vec<Step>, SeedState) {
    let mut seeded = state.seeded.clone().unwrap_or_else(|| legacy_record(state.version));
    // 걸어 둔 뒤 달라진 값은 사용자의 것이다: 기록에서 뺀다
    seeded.retain(|name, value| seed_pref(name, value).is_none_or(|pref| equals(name, pref)));
    // 이번 계획이 이미 바꾼 설정의 값(None = 크롬 기본으로 돌렸다). 단계가 여럿이면 앞 단계의 결과를 뒤 단계가 이어서 본다
    let mut planned: std::collections::HashMap<&'static str, Option<Pref>> = std::collections::HashMap::new();
    let mut steps: Vec<Step> = Vec::new();
    for m in MIGRATIONS.iter().filter(|m| m.version > state.version) {
        for (name, old, origin) in m.retire {
            let ours = match origin {
                Origin::Forced => true,
                Origin::Recorded => seeded.get(*name) == Some(&pref_json(*old)),
            };
            seeded.remove(*name);
            let still = match planned.get(*name) {
                Some(value) => *value == Some(*old),
                None => equals(name, *old),
            };
            if ours && still {
                steps.push(Step::Reset(name));
                planned.insert(*name, None);
            }
        }
        for (name, value) in m.seed {
            steps.push(Step::Set(name, *value));
            planned.insert(*name, Some(*value));
            seeded.insert((*name).to_string(), pref_json(*value));
        }
    }
    // 같은 설정을 여러 단계가 만졌으면 마지막 결과만 남긴다
    let mut steps: Vec<Step> = steps.iter().enumerate().filter(|(i, s)| !steps[i + 1..].iter().any(|later| step_name(later) == step_name(s))).map(|(_, s)| *s).collect();
    let mut next = SeedState { version: state.version.max(SEED_VERSION), safe_browsing_on: state.safe_browsing_on, seeded: Some(seeded) };
    if has_api_key {
        if !state.safe_browsing_on {
            steps.push(Step::Set(SAFE_BROWSING_ENABLED, Pref::Bool(true)));
            next.safe_browsing_on = true;
        }
    } else {
        steps.push(Step::Set(SAFE_BROWSING_ENABLED, Pref::Bool(false)));
        steps.push(Step::Set(SAFE_BROWSING_ENHANCED, Pref::Bool(false)));
        next.safe_browsing_on = false;
    }
    (steps, next)
}

/// 브라우저 전역(local state) 설정값.
pub const LOCAL_STATE_PREFS: &[(&str, Pref)] = &[
    // 사용 통계(UMA)·비정상 종료 보고 동의. 브랜드 없는 빌드는 기본이 꺼짐이지만 확실히 끈다
    ("user_experience_metrics.reporting_enabled", Pref::Bool(false)),
];

/// 릴리스 브라우저 프로세스 명령줄에 있으면 지우는 스위치. 릴리스는 받은 명령줄을 아예 쓰지 않으므로(`testenv::accepts_command_line`)
/// 여기 걸리는 것은 CEF 자신이 설정에서 만든 값뿐이어야 한다. 그래도 원격 디버깅 포트처럼 밖에서 앱을 조종하게 하는 스위치는 한 번 더 지운다.
pub const DENIED_SWITCHES: &[&str] = &[
    "remote-debugging-port",
    "remote-debugging-address",
    "remote-debugging-io-pipes",
    "remote-debugging-targets",
    "remote-allow-origins",
    "enable-automation",
    "no-sandbox",
    "disable-web-security",
    "disable-site-isolation-trials",
    "allow-file-access-from-files",
    "load-extension",
    "proxy-server",
    "proxy-pac-url",
    "host-resolver-rules",
    "ignore-certificate-errors",
    "log-net-log",
    "variations-server-url",
    "use-mock-keychain",
];

/// `--disable-features` 값에 우리 목록을 더한다(이미 있는 이름은 한 번만).
pub fn merge_features(existing: &str, ours: &[&str]) -> String {
    let mut out: Vec<&str> = existing.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    for f in ours {
        if !out.contains(f) {
            out.push(f);
        }
    }
    out.join(",")
}

/// 명령줄에 우리 스위치와 끌 기능을 더한다(브라우저 프로세스에서만 부른다).
pub fn apply_switches(command_line: &mut CommandLine) {
    for (name, value) in SWITCHES {
        let name = CefString::from(*name);
        command_line.remove_switch(Some(&name));
        match value {
            Some(v) => command_line.append_switch_with_value(Some(&name), Some(&CefString::from(*v))),
            None => command_line.append_switch(Some(&name)),
        }
    }
    // CEF가 이미 몇 가지를 꺼 두었다(GlicActorUi, LensOverlay 등). 합쳐서 다시 건다
    let key = CefString::from("disable-features");
    let existing = CefString::from(&command_line.switch_value(Some(&key))).to_string();
    command_line.remove_switch(Some(&key));
    command_line.append_switch_with_value(Some(&key), Some(&CefString::from(merge_features(&existing, DISABLED_FEATURES).as_str())));
    // Blink 기능도 같은 방식으로 합친다
    let key = CefString::from("disable-blink-features");
    let existing = CefString::from(&command_line.switch_value(Some(&key))).to_string();
    command_line.remove_switch(Some(&key));
    command_line.append_switch_with_value(Some(&key), Some(&CefString::from(merge_features(&existing, DISABLED_BLINK_FEATURES).as_str())));
}

/// 릴리스: 막는 스위치를 지운다. 지운 이름을 돌려준다.
pub fn strip_denied(command_line: &mut CommandLine) -> Vec<&'static str> {
    let mut removed = Vec::new();
    for name in DENIED_SWITCHES {
        let key = CefString::from(*name);
        if command_line.has_switch(Some(&key)) == 1 {
            command_line.remove_switch(Some(&key));
            removed.push(*name);
        }
    }
    removed
}

fn to_value(pref: Pref) -> Option<Value> {
    let value = value_create()?;
    match pref {
        Pref::Bool(b) => value.set_bool(i32::from(b)),
        Pref::Int(i) => value.set_int(i),
        Pref::Str(s) => value.set_string(Some(&CefString::from(s))),
    };
    Some(value)
}

pub(crate) fn set_all(manager: &impl ImplPreferenceManager, prefs: &[(&str, Pref)], scope: &str) {
    for (name, pref) in prefs {
        let key = CefString::from(*name);
        if manager.has_preference(Some(&key)) != 1 {
            // 이 빌드에 없는 설정(기능이 빠졌거나 이름이 바뀜): 건너뛴다
            tabripple_core::trace::log(format!("privacy: {scope} pref {name} not registered"));
            continue;
        }
        let Some(mut value) = to_value(*pref) else { continue };
        // 오류 글을 받을 자리는 비어 있지 않은 글 객체여야 한다. `CefString::default()`는 널 포인터로 넘어가고, CEF는 널 `error`를 받으면
        // 설정하지 않고 오류 글도 없이 false만 돌려준다(그래서 이 함수가 만들어진 뒤로 어떤 설정값도 걸리지 않았다)
        let mut error = CefString::from("");
        if manager.set_preference(Some(&key), Some(&mut value), Some(&mut error)) != 1 {
            tabripple_core::trace::log(format!("privacy: {scope} pref {name} not set: {error}"));
        }
    }
}

/// 번역 대상 언어를 기억해 두는 크롬 설정. 크롬은 사용자가 번역한 언어를 여기에 적고, 비어 있으면 화면 언어(macOS 언어)로 정한다.
pub const TRANSLATE_TARGET_PREF: &str = "translate_recent_target";
/// 번역 대상 언어의 처음 값(한국어).
pub const TRANSLATE_TARGET_DEFAULT: &str = "ko";

/// 번역은 크롬의 기본 설정(`translate.enabled`=true)을 그대로 쓰므로 강제로 걸지 않는다: 사용자가 크롬 설정에서 끄거나 "항상 번역"·"번역하지 않음"을 고르면 다음 실행에도 남는다.
/// 다만 대상 언어는 한국어로 시작한다: 값이 비어 있을 때(처음 실행)만 채우고, 있으면(사용자가 다른 언어로 번역해 크롬이 기억해 둔 것) 건드리지 않는다.
fn seed_translate_target(manager: &impl ImplPreferenceManager) {
    let key = CefString::from(TRANSLATE_TARGET_PREF);
    if manager.has_preference(Some(&key)) != 1 {
        tabripple_core::trace::log(format!("privacy: pref {TRANSLATE_TARGET_PREF} not registered"));
        return;
    }
    let current = manager.preference(Some(&key)).map(|v| CefString::from(&v.string()).to_string()).unwrap_or_default();
    if current.is_empty() {
        set_all(manager, &[(TRANSLATE_TARGET_PREF, Pref::Str(TRANSLATE_TARGET_DEFAULT))], "profile");
    }
}

/// 설정 하나를 크롬 기본값으로 되돌린다(값을 비워 넘기면 CEF가 사용자 값을 지운다).
pub(crate) fn reset_pref(manager: &impl ImplPreferenceManager, name: &str, scope: &str) {
    let key = CefString::from(name);
    if manager.has_preference(Some(&key)) != 1 {
        tabripple_core::trace::log(format!("privacy: {scope} pref {name} not registered"));
        return;
    }
    let mut error = CefString::from("");
    if manager.set_preference(Some(&key), None, Some(&mut error)) != 1 {
        tabripple_core::trace::log(format!("privacy: {scope} pref {name} not reset: {error}"));
    }
}

/// 지금 그 설정이 `pref` 값인가(등록되지 않았거나 읽을 수 없으면 아니다).
fn pref_equals(manager: &impl ImplPreferenceManager, name: &str, pref: Pref) -> bool {
    let key = CefString::from(name);
    if manager.has_preference(Some(&key)) != 1 {
        return false;
    }
    let Some(value) = manager.preference(Some(&key)) else { return false };
    match pref {
        Pref::Bool(b) => value.bool() == i32::from(b),
        Pref::Int(i) => value.int() == i,
        Pref::Str(s) => CefString::from(&value.string()).to_string() == s,
    }
}

/// 이 프로필의 표지 파일. 저장 폴더가 없는 프로필(시크릿 등 메모리 프로필)은 None이고, 그런 프로필은 만들어질 때마다 처음으로 본다.
fn seed_file(context: &RequestContext) -> Option<std::path::PathBuf> {
    let path = CefString::from(&context.cache_path()).to_string();
    (!path.is_empty()).then(|| std::path::Path::new(&path).join(SEED_FILE))
}

/// 표지를 쓴다(임시 파일에 쓴 뒤 바꿔 끼워 반쯤 쓰인 파일이 남지 않게 한다). 실패하면 로그만 남기고 다음 시작에 다시 시도한다.
fn write_seed_file(path: &std::path::Path, state: &SeedState) {
    let tmp = path.with_extension("tmp");
    let written = std::fs::write(&tmp, state.render()).and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = written {
        tabripple_core::trace::log(format!("privacy: cannot write the seed marker: {e}"));
    }
}

/// The marker records a preference seed, not a working service. A failed first write must
/// be retried; an existing local marker still preserves the user's later opt-out.
fn confirmed_seed(previously_seeded: bool, has_key: bool, enabled: bool) -> bool {
    has_key && (previously_seeded || enabled)
}

/// 프로필(요청 문맥) 설정값을 건다. UI 스레드에서 부른다.
/// 강제 값은 매번, 처음 값과 세이프 브라우징 표준 보호는 `plan_seeds`가 정한 만큼만 건다.
pub fn apply_profile_prefs(context: &RequestContext) {
    set_all(context, ENFORCED_PREFS, "profile");
    let has_key = crate::apikey::present();
    let file = seed_file(context);
    let state = file.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| SeedState::parse(&t)).unwrap_or_default();
    apply_language_fix(context, state.version);
    if crate::apikey::DISTRIBUTION && !has_key {
        crate::apikey::distribution_error("missing provisioning");
    }
    let enabled = || pref_equals(context, SAFE_BROWSING_ENABLED, Pref::Bool(true));
    let (mut steps, mut next) = plan_seeds(&state, has_key, &|name, pref| pref_equals(context, name, pref));
    if crate::apikey::DISTRIBUTION && state.safe_browsing_on && !enabled() {
        steps.push(Step::Set(SAFE_BROWSING_ENABLED, Pref::Bool(true)));
    }
    for step in &steps {
        match *step {
            Step::Set(name, pref) => set_all(context, &[(name, pref)], "profile"),
            Step::Reset(name) => reset_pref(context, name, "profile"),
        }
    }
    let active = has_key && enabled();
    if crate::apikey::DISTRIBUTION && !active {
        crate::apikey::distribution_error("CEF did not enable the Safe Browsing preference");
    }
    next.safe_browsing_on = confirmed_seed(state.safe_browsing_on, has_key, active);
    if let Some(path) = &file {
        if next != state {
            write_seed_file(path, &next);
        }
    }
    if !has_key {
        tabripple_core::trace::log("privacy: safe browsing is unavailable: no Google API key in the keychain, so protection stays off (add the key to turn it on)");
    }
    seed_translate_target(context);
}

/// 문자열 설정값(등록되지 않았거나 읽을 수 없으면 빈 글).
fn pref_string(manager: &impl ImplPreferenceManager, name: &str) -> String {
    let key = CefString::from(name);
    if manager.has_preference(Some(&key)) != 1 {
        return String::new();
    }
    manager.preference(Some(&key)).map(|v| CefString::from(&v.string()).to_string()).unwrap_or_default()
}

/// 표지 판 4 전의 프로필에 남은 "UI 언어 하나"짜리 웹 언어 목록을 크롬 기본 목록으로 바꾼다(`language_fix`). 값을 지우지 않고 기본 목록을 적는다:
/// 크롬은 `selected_languages`가 바뀌면 `accept_languages`를 그것으로 다시 만들어, 지우는 순서에 따라 빈 목록이 적힐 수 있다.
fn apply_language_fix(context: &RequestContext, marker_version: u32) {
    if marker_version >= LANGUAGE_FIX_VERSION {
        return;
    }
    let Some(bundle) = resource_bundle_get_global() else { return };
    let default = CefString::from(&bundle.localized_string(IDS_ACCEPT_LANGUAGES)).to_string();
    let (accept, selected) = (pref_string(context, ACCEPT_LANGUAGES_PREF), pref_string(context, SELECTED_LANGUAGES_PREF));
    let Some(list) = language_fix(marker_version, &accept, &selected, &default) else { return };
    tabripple_core::trace::log(format!("privacy: web languages {accept:?} -> {list:?} (chrome default for the UI language)"));
    for name in [SELECTED_LANGUAGES_PREF, ACCEPT_LANGUAGES_PREF] {
        let Some(mut value) = value_create() else { return };
        value.set_string(Some(&CefString::from(list.as_str())));
        let mut error = CefString::from("");
        if context.set_preference(Some(&CefString::from(name)), Some(&mut value), Some(&mut error)) != 1 {
            tabripple_core::trace::log(format!("privacy: profile pref {name} not set: {error}"));
        }
    }
}

/// 전역 설정값을 건다. UI 스레드에서 부른다.
pub fn apply_local_state_prefs() {
    // on_context_initialized otherwise skips profile setup when the global context is absent.
    if crate::apikey::DISTRIBUTION && request_context_get_global_context().is_none() {
        crate::apikey::distribution_error("no default CEF profile");
    }
    if let Some(global) = preference_manager_get_global() {
        set_all(&global, LOCAL_STATE_PREFS, "local state");
    }
}

// 페이지의 `console.log` 같은 콘솔 출력을 어디에도 남기지 않는다(토큰·이메일 같은 값이 로그 파일에 쓰이던 길).
// 릴리스는 크로미움 로그 자체도 끈다(`main.rs`의 `log_severity`).
wrap_display_handler! {
    pub struct QuietConsole;

    impl DisplayHandler {
        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            _level: LogSeverity,
            _message: Option<&CefString>,
            _source: Option<&CefString>,
            _line: i32,
        ) -> i32 {
            1
        }

        // 확대한 사이트의 복사본이 열린 확대 단계 호스트의 배율을 맞춘다(`copy_zoom.rs`). 이 처리기가 클라이언트의 하나뿐인 표시 처리기라 여기서 넘긴다
        fn on_address_change(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            crate::copy_zoom::on_address_change(browser, frame, url);
        }

        // 탭의 카메라·마이크·화면 공유가 켜지거나 꺼졌다(UI 스레드): 캡처 중인 탭은 얼리지 않는다(`Controller::set_capturing`). 대상 id를 아직 모르면 요청으로만 알린다.
        // CEF는 권한 요청을 클라이언트가 맡았을 때만 이것을 부른다: 크로미움 기본 처리에 맡기는 지금은 요청 알림(`handler::capture_requested`)이 쓰인다
        fn on_media_access_change(&self, browser: Option<&mut Browser>, has_video_access: i32, has_audio_access: i32) {
            let Some(b) = browser else { return };
            let on = has_video_access != 0 || has_audio_access != 0;
            match (crate::engine::controller(), crate::footprint::target_of(b.identifier())) {
                (Some(c), Some(t)) => c.set_capturing(&t, on),
                _ if on => crate::handler::capture_requested(b.identifier()),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_feature_list_is_merged_with_cefs_without_duplicates() {
        assert_eq!(merge_features("", &["A", "B"]), "A,B");
        assert_eq!(merge_features("GlicActorUi,LensOverlay", &["LensOverlay", "MediaRouter"]), "GlicActorUi,LensOverlay,MediaRouter");
        assert_eq!(merge_features(" X , ,Y", &["Y"]), "X,Y");
    }

    #[test]
    fn automation_flag_is_hidden_and_merged_with_existing_blink_features() {
        assert_eq!(DISABLED_BLINK_FEATURES, &["AutomationControlled"]);
        assert_eq!(merge_features("", DISABLED_BLINK_FEATURES), "AutomationControlled");
        assert_eq!(merge_features("Foo,Bar", DISABLED_BLINK_FEATURES), "Foo,Bar,AutomationControlled");
        assert_eq!(merge_features("AutomationControlled,Foo", DISABLED_BLINK_FEATURES), "AutomationControlled,Foo");
    }

    #[test]
    fn privacy_defaults_cover_the_audited_channels() {
        let pref = |n: &str| ENFORCED_PREFS.iter().find(|(k, _)| *k == n).map(|(_, v)| *v);
        // 편의 기능(구글과 이야기하는 것)은 강제 목록에 없다: 사용자가 바꾼 값이 다음 실행에도 남는다
        for convenience in [
            "search.suggest_enabled",
            "net.network_prediction_options",
            "profile.password_manager_leak_detection",
            "alternate_error_pages.enabled",
            "spellcheck.use_spelling_service",
            "safebrowsing.enabled",
            "safebrowsing.enhanced",
        ] {
            assert_eq!(pref(convenience), None, "{convenience} must not be enforced at every start");
        }
        // 보안 경계는 그대로 강제한다
        // WebRTC IP 처리는 크롬 기본이다(사설 IP는 크롬이 mDNS 이름 뒤에 숨긴다): 강제하지 않고, 옛 강제 값은 한 번 되돌린다
        assert_eq!(pref("webrtc.ip_handling_policy"), None);
        let retired = |n: &str, p: Pref| MIGRATIONS.iter().flat_map(|m| m.retire).any(|(k, v, _)| *k == n && *v == p);
        assert!(retired("webrtc.ip_handling_policy", Pref::Str("default_public_interface_only")));
        assert!(retired("alternate_error_pages.enabled", Pref::Bool(false)));
        assert!(retired("translate.enabled", Pref::Bool(false)), "the forced translate-off of 759510e is undone once");
        assert_eq!(pref("enable_a_ping"), Some(Pref::Bool(false)));
        assert_eq!(pref("signin.allowed"), Some(Pref::Bool(false)));
        assert_eq!(pref("safebrowsing.scout_reporting_enabled"), Some(Pref::Bool(false)));
        assert_eq!(pref("url_keyed_anonymized_data_collection.enabled"), Some(Pref::Bool(false)));
        assert_eq!(pref("media_router.enable_media_router"), Some(Pref::Bool(false)));
        // 처음 값은 꺼 둔 채 시작하는 하나뿐이다
        assert_eq!(SEEDED_PREFS, &[("spellcheck.use_spelling_service", Pref::Bool(false))]);
        // 번역은 크롬 기본(켬)을 그대로 두어 사용자의 선택이 다음 실행에도 남는다: 거는 목록에 `translate.*`가 없다
        assert!(ENFORCED_PREFS.iter().chain(SEEDED_PREFS).all(|(k, _)| !k.starts_with("translate")), "translate prefs are not forced");
        assert_eq!((TRANSLATE_TARGET_PREF, TRANSLATE_TARGET_DEFAULT), ("translate_recent_target", "ko"));
        let switch = |n: &str| SWITCHES.iter().find(|(k, _)| *k == n).map(|(_, v)| *v);
        assert_eq!(switch("disable-domain-reliability"), Some(None));
        assert_eq!(switch("no-pings"), Some(None));
        assert_eq!(switch("force-webrtc-ip-handling-policy"), None, "WebRTC uses the Chrome default");
        // 확장 업데이트를 멈추는 스위치는 쓰지 않는다
        assert!(SWITCHES.iter().all(|(k, _)| *k != "disable-background-networking" && *k != "disable-component-update"));
        for f in ["NtpMiddleSlotPromo", "AimEnabled", "ModelQualityLogging", "MediaRouter"] {
            assert!(DISABLED_FEATURES.contains(&f), "{f}");
        }
        // 편의 기능은 끄지 않는다: 새 탭 페이지의 구글 바·로고, 최적화 가이드(언어 감지 모델 포함), 자동 완성 서버, 네트워크 시계
        for f in [
            "NtpOneGoogleBar",
            "NtpLogo",
            "NtpAnimatedDoodles",
            "NtpCalendarModule",
            "NtpDriveModule",
            "NtpOutlookCalendarModule",
            "OptimizationHints",
            "OptimizationTargetPrediction",
            "OptimizationGuideModelExecution",
            "OnDeviceModelBackgroundDownload",
            "AutofillServerCommunication",
            "NetworkTimeServiceQuerying",
        ] {
            assert!(!DISABLED_FEATURES.contains(&f), "{f} stays at the Chromium default");
        }
        // 원격 디버깅 포트는 어떤 경로로도 릴리스 명령줄에 남지 않는다
        for s in ["remote-debugging-port", "remote-debugging-address", "remote-allow-origins", "no-sandbox"] {
            assert!(DENIED_SWITCHES.contains(&s), "{s}");
        }
        assert!(!DENIED_SWITCHES.contains(&"remote-debugging-pipe"), "our own CDP pipe must stay");
        // 우리 스위치가 막는 목록과 겹치지 않는다
        assert!(SWITCHES.iter().all(|(k, _)| !DENIED_SWITCHES.contains(k)));
    }

    /// 지금 값을 모르는 것으로 둔다(옛 값이 남아 있지 않다).
    fn nothing_matches(_: &str, _: Pref) -> bool {
        false
    }

    // ---- 표지 판 단계 ----

    use std::collections::HashMap;

    /// 크롬 프로필의 설정 값 몇 개를 흉내 낸다(없는 것은 크롬 기본값).
    type Store = HashMap<&'static str, Pref>;

    /// 앱을 한 번 시작한다: 표지를 읽어 계획을 세우고, 계획을 설정에 적용하고, 새 표지를 글로 돌려받아 다시 읽는다(실제 파일 왕복과 같다).
    fn start(store: &mut Store, marker: &SeedState, has_key: bool) -> (Vec<Step>, SeedState) {
        let (steps, next) = plan_seeds(marker, has_key, &|name, pref| store.get(name) == Some(&pref));
        for step in &steps {
            match *step {
                Step::Set(name, pref) => {
                    store.insert(name, pref);
                }
                Step::Reset(name) => {
                    store.remove(name);
                }
            }
        }
        (steps, SeedState::parse(&next.render()))
    }

    fn marker(text: &str) -> SeedState {
        SeedState::parse(text)
    }

    const SUGGEST: &str = "search.suggest_enabled";
    const PREDICT: &str = "net.network_prediction_options";
    const LEAK: &str = "profile.password_manager_leak_detection";
    const ERROR_PAGES: &str = "alternate_error_pages.enabled";
    const SPELLING: &str = "spellcheck.use_spelling_service";
    const WEBRTC: &str = "webrtc.ip_handling_policy";
    const TRANSLATE: &str = "translate.enabled";

    fn touched(steps: &[Step], name: &str) -> bool {
        steps.iter().any(|s| step_name(s) == name)
    }

    #[test]
    fn the_migration_table_is_consistent() {
        // 판은 1부터 빠짐없이 올라가고 마지막이 표지의 현재 판이다
        let versions: Vec<u32> = MIGRATIONS.iter().map(|m| m.version).collect();
        assert_eq!(versions, (1..=SEED_VERSION).collect::<Vec<_>>());
        // 단계를 모두 따라가 남는 처음 값이 지금 거는 처음 값이다
        let net = legacy_record(SEED_VERSION);
        let expected: SeededValues = SEEDED_PREFS.iter().map(|(n, p)| ((*n).to_string(), pref_json(*p))).collect();
        assert_eq!(net, expected);
        // 표지에 적힌 값으로 거두는 것은 앞선 판이 같은 값으로 처음 값을 걸었던 것이다
        for m in MIGRATIONS {
            for (name, old, origin) in m.retire {
                if *origin == Origin::Recorded {
                    let seeded_before = MIGRATIONS.iter().filter(|e| e.version < m.version).flat_map(|e| e.seed).any(|(n, p)| n == name && p == old);
                    assert!(seeded_before, "{name} is retired by version {} as recorded but no earlier version seeded it", m.version);
                }
            }
        }
    }

    #[test]
    fn a_fresh_profile_gets_the_start_values_once_and_a_marker() {
        let mut store = Store::new();
        let (steps, first) = start(&mut store, &SeedState::default(), false);
        assert_eq!(first.version, SEED_VERSION);
        assert_eq!(store.get(SPELLING), Some(&Pref::Bool(false)));
        // 판 1이 걸었다가 판 2가 거두는 오류 화면 제안은 새 프로필에서 아무 값도 남기지 않는다
        assert_eq!(store.get(ERROR_PAGES), None);
        assert!(!steps.iter().any(|s| matches!(s, Step::Set(n, _) if *n == ERROR_PAGES)), "{steps:?}");
        for retired in [SUGGEST, PREDICT, LEAK, WEBRTC, TRANSLATE] {
            assert!(!touched(&steps, retired), "{retired} was never set on a fresh profile");
        }
        // 걸어 둔 처음 값은 표지에 값과 함께 적힌다
        assert_eq!(first.seeded.as_ref().unwrap().get(SPELLING), Some(&serde_json::json!(false)));
        // 두 번째 시작: 표지가 있으니 처음 값을 다시 걸지 않는다(사용자가 바꾼 값이 남는다)
        store.insert(SPELLING, Pref::Bool(true));
        let (steps, again) = start(&mut store, &first, true);
        assert!(!touched(&steps, SPELLING), "{steps:?}");
        assert_eq!(store.get(SPELLING), Some(&Pref::Bool(true)));
        assert_eq!(again.version, SEED_VERSION);
        // 바뀐 값은 더 이상 우리가 건 값이 아니므로 표지에서 빠진다
        assert!(again.seeded.as_ref().unwrap().is_empty(), "{again:?}");
    }

    #[test]
    fn a_profile_from_the_first_forced_build_is_cleaned_up_once() {
        // 표지가 없는 프로필: `759510e` 이후 시작 때마다 강제로 걸린 값이 남아 있다
        let mut store = Store::from([
            (SUGGEST, Pref::Bool(false)),
            (PREDICT, Pref::Int(2)),
            (LEAK, Pref::Bool(false)),
            (ERROR_PAGES, Pref::Bool(false)),
            (WEBRTC, Pref::Str(OLD_WEBRTC_POLICY)),
            (TRANSLATE, Pref::Bool(false)),
        ]);
        let (_, next) = start(&mut store, &SeedState::default(), true);
        for gone in [SUGGEST, PREDICT, LEAK, ERROR_PAGES, WEBRTC, TRANSLATE] {
            assert_eq!(store.get(gone), None, "{gone} goes back to the Chrome default");
        }
        assert_eq!(store.get(SPELLING), Some(&Pref::Bool(false)));
        // 한 번 되돌린 뒤 사용자가 같은 값을 직접 골라도 그대로 둔다
        store.insert(SUGGEST, Pref::Bool(false));
        store.insert(TRANSLATE, Pref::Bool(false));
        let (steps, _) = start(&mut store, &next, true);
        assert!(steps.is_empty(), "{steps:?}");
        assert_eq!(store.get(SUGGEST), Some(&Pref::Bool(false)));
        assert_eq!(store.get(TRANSLATE), Some(&Pref::Bool(false)));
    }

    #[test]
    fn upgrading_from_version_1_keeps_what_the_owner_chose_after_it() {
        // 판 1 표지(`seeded` 칸이 없던 때)가 있는 프로필. 판 1 이후 사용자가 직접 고른 값이 있다:
        // 주소창 제안 끔, 미리 연결 끔, 향상된 맞춤법 검사 켬
        let mut store = Store::from([
            (SUGGEST, Pref::Bool(false)),
            (PREDICT, Pref::Int(2)),
            (SPELLING, Pref::Bool(true)),
            // 판 1이 시작시킨 값과 강제로 걸던 값은 판 2가 거둔다
            (ERROR_PAGES, Pref::Bool(false)),
            (WEBRTC, Pref::Str(OLD_WEBRTC_POLICY)),
            // `759510e`가 남긴 번역 끔은 판 3이 거둔다
            (TRANSLATE, Pref::Bool(false)),
        ]);
        let v1 = marker(r#"{"version":1,"safe_browsing_on":true}"#);
        assert_eq!(v1.seeded, None);
        let (steps, next) = start(&mut store, &v1, true);
        // 판 1의 일(거두기와 처음 값)을 다시 하지 않는다
        for chosen in [SUGGEST, PREDICT, LEAK, SPELLING] {
            assert!(!touched(&steps, chosen), "{chosen} must not be touched again: {steps:?}");
        }
        assert_eq!(store.get(SUGGEST), Some(&Pref::Bool(false)));
        assert_eq!(store.get(PREDICT), Some(&Pref::Int(2)));
        assert_eq!(store.get(SPELLING), Some(&Pref::Bool(true)));
        // 이 판에서 새로 생긴 일만 한다
        assert_eq!(store.get(ERROR_PAGES), None);
        assert_eq!(store.get(WEBRTC), None);
        assert_eq!(store.get(TRANSLATE), None);
        assert_eq!(next.version, SEED_VERSION);
        // 맞춤법 서비스는 사용자가 바꿨으므로 우리가 건 값 기록에서 빠진다
        assert_eq!(next.seeded, Some(SeededValues::new()));
        // 한 번 더 시작해도 아무것도 바뀌지 않는다
        let (steps, _) = start(&mut store, &next, true);
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[test]
    fn upgrading_from_version_1_keeps_error_page_suggestions_the_owner_turned_back_on() {
        let mut store = Store::from([(ERROR_PAGES, Pref::Bool(true))]);
        let (steps, _) = start(&mut store, &marker(r#"{"version":1,"safe_browsing_on":true}"#), true);
        assert!(!touched(&steps, ERROR_PAGES));
        assert_eq!(store.get(ERROR_PAGES), Some(&Pref::Bool(true)));
    }

    #[test]
    fn a_recorded_seed_is_reset_only_while_the_marker_says_it_was_never_changed() {
        // 표지가 값을 적어 둔 경우: 적힌 그대로면 거둔다
        let mut store = Store::from([(ERROR_PAGES, Pref::Bool(false))]);
        let kept = marker(r#"{"version":1,"safe_browsing_on":true,"seeded":{"alternate_error_pages.enabled":false,"spellcheck.use_spelling_service":false}}"#);
        let (steps, _) = start(&mut store, &kept, true);
        assert!(touched(&steps, ERROR_PAGES));
        assert_eq!(store.get(ERROR_PAGES), None);
        // 표지에 없으면(사용자가 바꾼 뒤라 이미 지워졌다) 지금 값이 우연히 옛 값과 같아도 건드리지 않는다
        let mut store = Store::from([(ERROR_PAGES, Pref::Bool(false))]);
        let changed_once = marker(r#"{"version":1,"safe_browsing_on":true,"seeded":{"spellcheck.use_spelling_service":false}}"#);
        let (steps, _) = start(&mut store, &changed_once, true);
        assert!(!touched(&steps, ERROR_PAGES), "{steps:?}");
        assert_eq!(store.get(ERROR_PAGES), Some(&Pref::Bool(false)));
    }

    #[test]
    fn a_start_notices_that_the_owner_changed_a_seeded_value_and_stops_claiming_it() {
        let mut store = Store::from([(SPELLING, Pref::Bool(false))]);
        let fresh = marker(r#"{"version":3,"safe_browsing_on":true,"seeded":{"spellcheck.use_spelling_service":false}}"#);
        let (_, same) = start(&mut store, &fresh, true);
        assert_eq!(same.seeded, fresh.seeded, "unchanged value stays recorded");
        store.insert(SPELLING, Pref::Bool(true));
        let (_, changed) = start(&mut store, &same, true);
        assert_eq!(changed.seeded, Some(SeededValues::new()));
        // 사용자가 도로 껐어도 이미 기록에서 빠졌으므로 우리가 건 값으로 보지 않는다
        store.insert(SPELLING, Pref::Bool(false));
        let (_, still) = start(&mut store, &changed, true);
        assert_eq!(still.seeded, Some(SeededValues::new()));
    }

    #[test]
    fn translate_stays_off_only_until_the_one_time_reset_of_the_old_forced_value() {
        // 판 2 표지(오류 화면 제안과 WebRTC를 거둔 판)가 있는데 `759510e`가 남긴 번역 끔이 그대로다: 판 3이 한 번 켠다
        let mut store = Store::from([(TRANSLATE, Pref::Bool(false)), (SPELLING, Pref::Bool(false))]);
        let v2 = marker(r#"{"version":2,"safe_browsing_on":true}"#);
        let (steps, v3) = start(&mut store, &v2, true);
        assert_eq!(steps, vec![Step::Reset(TRANSLATE)]);
        assert_eq!(store.get(TRANSLATE), None);
        assert_eq!(v3.version, SEED_VERSION);
        // 그 뒤 사용자가 번역을 끄면 다음 시작이 그대로 둔다
        store.insert(TRANSLATE, Pref::Bool(false));
        let (steps, _) = start(&mut store, &v3, true);
        assert!(steps.is_empty(), "{steps:?}");
        assert_eq!(store.get(TRANSLATE), Some(&Pref::Bool(false)));
        // 번역이 켜져 있거나 크롬 기본이면 판 3은 아무것도 하지 않는다
        for value in [Some(Pref::Bool(true)), None] {
            let mut store = Store::new();
            if let Some(v) = value {
                store.insert(TRANSLATE, v);
            }
            let (steps, _) = start(&mut store, &v2, true);
            assert!(!touched(&steps, TRANSLATE), "{value:?}: {steps:?}");
        }
    }

    #[test]
    fn a_version_from_a_newer_build_is_not_lowered_or_redone() {
        let mut store = Store::from([(SUGGEST, Pref::Bool(false))]);
        let newer = marker(r#"{"version":9,"safe_browsing_on":true,"seeded":{"future.pref":1}}"#);
        let (steps, next) = start(&mut store, &newer, true);
        assert!(steps.is_empty(), "{steps:?}");
        assert_eq!(next.version, 9);
        assert_eq!(next.seeded.as_ref().unwrap().get("future.pref"), Some(&serde_json::json!(1)), "entries this build does not know are kept");
    }

    #[test]
    fn safe_browsing_is_off_without_a_key_and_standard_with_one_but_never_forced_after() {
        let enabled_on = Step::Set(SAFE_BROWSING_ENABLED, Pref::Bool(true));
        let enabled_off = Step::Set(SAFE_BROWSING_ENABLED, Pref::Bool(false));
        let enhanced_off = Step::Set(SAFE_BROWSING_ENHANCED, Pref::Bool(false));
        let done = SeedState { version: SEED_VERSION, safe_browsing_on: false, seeded: Some(SeededValues::new()) };
        // 키가 없으면 매번 끈다(향상된 보호도: 위협 목록 없이 주소만 보내게 되므로)
        let (steps, next) = plan_seeds(&done, false, &nothing_matches);
        assert_eq!(steps, vec![enabled_off, enhanced_off]);
        assert!(!next.safe_browsing_on);
        // 키가 생기면 표준 보호를 한 번 켠다
        let (steps, on) = plan_seeds(&next, true, &nothing_matches);
        assert_eq!(steps, vec![enabled_on]);
        assert!(on.safe_browsing_on);
        // 그 뒤 사용자가 끄거나 향상된 보호를 골라도 다음 시작이 되돌리지 않는다
        let (steps, still) = plan_seeds(&on, true, &nothing_matches);
        assert!(steps.is_empty(), "{steps:?}");
        assert_eq!(still, on);
        // 키를 다시 빼면 끈다. 그 뒤 키를 넣으면 다시 한 번 켠다
        let (steps, off) = plan_seeds(&on, false, &nothing_matches);
        assert_eq!(steps, vec![enabled_off, enhanced_off]);
        assert_eq!(plan_seeds(&off, true, &nothing_matches).0, vec![enabled_on]);
    }

    #[test]
    fn failed_first_enable_retries_but_a_local_opt_out_keeps_its_marker() {
        assert!(!confirmed_seed(false, true, false));
        assert!(confirmed_seed(false, true, true));
        assert!(confirmed_seed(true, true, false));
        assert!(!confirmed_seed(true, false, true));
    }

    #[test]
    fn the_marker_file_round_trips_and_a_broken_one_means_not_seeded_yet() {
        let s = SeedState { version: 3, safe_browsing_on: true, seeded: Some(SeededValues::from([("spellcheck.use_spelling_service".to_string(), serde_json::json!(false))])) };
        assert_eq!(SeedState::parse(&s.render()), s);
        // `seeded` 칸이 없던 옛 표지는 그대로 읽고(None) 다시 쓸 때도 칸을 만들지 않는다
        let old = SeedState { version: 1, safe_browsing_on: true, seeded: None };
        assert_eq!(SeedState::parse(&old.render()), old);
        assert_eq!(SeedState::parse(r#"{"version":2,"safe_browsing_on":false}"#).seeded, None);
        for broken in ["", "nope", "[]", "{\"version\":\"x\"}", "{\"version\":-1}"] {
            assert_eq!(SeedState::parse(broken), SeedState::default(), "{broken:?}");
        }
    }

    #[test]
    fn a_web_language_list_cut_down_to_the_ui_language_gets_chromes_default_once() {
        let ko = "ko-KR,ko,en-US,en";
        // 주인 프로필의 모양(표지 판 3, 두 설정 모두 "ko"): 크롬이 한국어 UI에서 처음 쓰는 목록으로
        assert_eq!(language_fix(3, "ko", "ko", ko).as_deref(), Some(ko));
        assert_eq!(language_fix(0, "ko", "ko", ko).as_deref(), Some(ko), "a profile without a marker is checked too");
        assert_eq!(language_fix(3, " ko ", "ko", ko).as_deref(), Some(ko));
        assert_eq!(language_fix(3, "ja", "ja", "ja,en-US,en").as_deref(), Some("ja,en-US,en"));
        assert_eq!(language_fix(3, "de-DE", "de-DE", "de-DE,de,en-US,en").as_deref(), Some("de-DE,de,en-US,en"));
        // 판 4를 지난 프로필은 사용자가 고른 것이다
        assert_eq!(language_fix(LANGUAGE_FIX_VERSION, "ko", "ko", ko), None);
        assert_eq!(language_fix(9, "ko", "ko", ko), None);
        // 이미 크롬 기본이거나, 여러 언어이거나, 다른 언어를 골랐거나, 두 설정이 다르거나, 기본 목록을 모르면 두지 않는다
        assert_eq!(language_fix(3, ko, ko, ko), None);
        assert_eq!(language_fix(3, "ko,en", "ko,en", ko), None);
        assert_eq!(language_fix(3, "en", "en", ko), None);
        assert_eq!(language_fix(3, "ko", "ko,en", ko), None);
        assert_eq!(language_fix(3, "ko", "ko", ""), None);
        assert_eq!(language_fix(3, "", "", ko), None);
        // 기본 목록이 언어 하나뿐이면 바꿀 것이 없다
        assert_eq!(language_fix(3, "en", "en", "en-US"), None);
        assert_eq!(MIGRATIONS.last().map(|m| m.version), Some(LANGUAGE_FIX_VERSION));
    }
}
