//! 설정 화면(`tabripple://settings/`)과 크롬 설정 화면에 더하는 탭리플 항목(`chrome_settings`)의 한국어 문구를 한곳에 모았다. 문구 검수는 이 파일만 보면 된다.
//! 변수가 들어가는 문구는 받침에 따라 달라지는 조사(을/를, 은/는 등)가 뒤따르지 않게 썼다.

pub const PAGE_TITLE: &str = "탭리플 설정";

// ---- 알림 줄 ----
pub const BAD_REQUEST: &str = "설정 화면에서 보낸 요청인지 확인할 수 없어 처리하지 않았어요. 설정 화면을 새로고침한 뒤 다시 시도해 주세요.";
pub const SAVE_FAILED: &str = "저장하지 못했어요. 잠시 후 다시 시도해 주세요.";
pub const SAVED_THIS_RUN_ONLY: &str = "저장했어요. 다만 키체인을 사용할 수 없어 이 설정은 앱을 종료하기 전까지만 유지돼요.";
pub const KEYCHAIN_DOWN: &str = "Mac 키체인을 사용할 수 없어요. 지금 변경한 설정은 앱을 종료하면 사라질 수 있어요.";
pub const KEYCHAIN_DOWN_AI: &str = "키체인을 사용할 수 없어 이전에 저장한 AI 접근 허용 내용을 확인하지 못했어요. 이번에는 기본 설정으로 시작했어요.";

pub const NEVER_INVALID: &str = "올바른 사이트 주소가 아니에요. example.com처럼 도메인을 입력해 주세요.";
pub const NEVER_FULL: &str = "재우지 않을 사이트는 최대 200개까지 추가할 수 있어요.";
pub fn never_added(host: &str) -> String {
    format!("재우지 않을 사이트에 추가했어요: {host}")
}
pub fn never_exists(host: &str) -> String {
    format!("이미 목록에 있는 사이트예요: {host}")
}
pub fn never_removed(host: &str) -> String {
    format!("재우지 않을 사이트에서 삭제했어요: {host}")
}
pub const NEVER_MISSING: &str = "목록에 없는 사이트예요.";

pub fn live_forgot(host: &str) -> String {
    format!("자동 감지 목록에서 제외했어요: {host}")
}
pub const LIVE_MISSING: &str = "목록에 없는 사이트예요.";
pub const LIVE_DETECT_SAVED: &str = "자동 감지 설정을 저장했어요.";

pub const MEMORY_SAVED: &str = "메모리 설정을 저장했어요.";
pub const CUSTOM: &str = "직접 입력";
pub const CUSTOM_EMPTY: &str = "값을 입력해 주세요.";
pub fn custom_range(min: u64, max: u64, unit: &str) -> String {
    let grouped = |n: u64| if n < 1000 { n.to_string() } else { format!("{},{:03}", n / 1000, n % 1000) };
    format!("{}~{}{unit} 사이의 값을 입력해 주세요.", grouped(min), grouped(max))
}

pub const AI_SAVED: &str = "AI 제어 설정을 저장했어요.";
pub const AI_INVALID: &str = "선택할 수 없는 값이 있어요. 목록에서 선택해 주세요.";
pub const AI_LIST_TOO_LONG: &str = "사이트 목록이 너무 길어요. 한 목록에 200개까지 입력할 수 있어요.";
pub fn client_revoked(name: &str) -> String {
    format!("허용을 취소했어요: {name}")
}
pub const CLIENT_MISSING: &str = "허용 목록에 없는 프로그램이에요.";

pub const WIPE_RUNNING: &str = "탭리플 데이터를 지우는 중이에요…";
pub const WIPE_DONE: &str = "탭리플 데이터를 지웠어요.";
// 동기화 설정의 기존 요청 실패 안내와 같은 문장. 인터넷 연결 안내는 로컬 삭제에 해당하지 않는다.
pub const WIPE_FAILED: &str = "요청을 처리하지 못했어요.";
pub const WIPE_NEEDS_CONFIRM: &str = "지우기 확인 절차를 거치지 않아 데이터를 지우지 않았어요.";
pub fn wipe_copies(n: usize) -> String {
    format!("탭 사본 {n}개")
}
pub fn wipe_archived(n: usize) -> String {
    format!("보관함 항목 {n}개")
}
pub fn wipe_placeholders(n: usize) -> String {
    format!("제목과 주소만 보이는 화면으로 바꾼 탭 {n}개")
}
pub fn wipe_live_apps(n: usize) -> String {
    format!("자동 감지한 사이트 {n}개")
}

// ---- 앱 밖에서 바뀐 설정 ----
pub fn tampered_settings(items: &str) -> String {
    format!("앱 외부에서 AI 설정 파일이 변경된 것을 확인했어요. AI의 접근 범위를 넓히거나 보안 수준을 낮추는 변경은 적용하지 않고, 마지막으로 저장한 값을 유지했어요. 적용하지 않은 항목: {items}")
}
pub const TAMPERED_FIX: &str = "현재 설정으로 다시 저장";
pub fn tampered_clients(n: usize) -> String {
    format!("앱에서 허용하지 않은 프로그램 {n}개가 허용 목록 파일에 추가되어 있어, 해당 항목은 적용하지 않았어요.")
}

// ---- 재우지 않을 사이트 ----
pub const NEVER_TITLE: &str = "재우지 않을 사이트";
/// 크롬 설정 성능 화면 안에 넣는 줄의 제목(누르면 탭리플 설정의 같은 목록). 크롬 자체 설정으로 읽히지 않게 탭리플 것임을 밝힌다(2026-11-28 제미나이 검수).
pub const CHROME_KEEP_TITLE: &str = "탭리플에서 재우지 않을 사이트";
pub const NEVER_DESC: &str = "이 목록의 사이트는 오랫동안 보지 않아도 탭을 사본으로 바꾸지 않고 그대로 유지해요. 하위 도메인도 포함돼요.";
pub const NEVER_TIP: &str = "지금 보고 있는 사이트는 페이지를 오른쪽 클릭하거나 메뉴 막대의 탭 메뉴에서 \"이 사이트 재우지 않기\"를 선택해 바로 추가할 수 있어요.";
pub const NEVER_EMPTY: &str = "재우지 않을 사이트가 없어요.";
pub const NEVER_PLACEHOLDER: &str = "예: mail.example.com";
pub const NEVER_ADD: &str = "추가";
pub const NEVER_REMOVE: &str = "삭제";

pub const LIVE_TITLE: &str = "계속 갱신되는 사이트(자동 감지)";
pub const LIVE_DESC: &str = "다른 탭을 보고 있는 동안에도 제목이 바뀌는 사이트와 알림을 허용한 사이트를 자동으로 감지해, 사본으로 바꾸지 않고 유지해요. 30일 동안 다시 감지되지 않으면 목록에서 자동으로 삭제돼요.";
pub const LIVE_EMPTY: &str = "자동으로 감지한 사이트가 없어요.";
pub const LIVE_FORGET: &str = "목록에서 제외하기";
pub const LIVE_NOTE: &str = "목록에서 제외한 사이트도 계속 갱신되는 것이 다시 확인되면 새로 감지될 수 있어요.";
pub const LIVE_REASON_TITLE: &str = "다른 탭을 보고 있는 동안에도 제목이 바뀌어요";
pub const LIVE_REASON_NOTIFICATIONS: &str = "알림을 허용한 사이트예요";
pub fn live_seen(ago: &str) -> String {
    format!("마지막 확인: {ago}")
}
pub const LIVE_DETECT_LABEL: &str = "계속 갱신되는 사이트 자동 감지";
pub const LIVE_DETECT_DESC: &str = "자동 감지를 끄면 메일이나 메신저처럼 계속 갱신되는 사이트의 탭도 다른 탭과 같은 기준으로 사본으로 바뀌어 새 메시지 알림을 받지 못할 수 있어요. 지금까지 감지한 사이트 목록은 그대로 남아요.";
pub const LIVE_DETECT_OFF_NOTE: &str = "자동 감지를 끈 동안에는 이 목록에 있는 사이트의 탭도 사본으로 바뀔 수 있어요.";

// ---- 메모리 ----
pub const MEMORY_TITLE: &str = "메모리";
pub const BUDGET_LABEL: &str = "탭 메모리 한도";
// 아래 두 문구의 "10분"·"3개"는 core 기본값(`recent_hold_ms`·`live_recent`)이다: 기본값을 바꾸면 함께 고친다
pub const BUDGET_DESC: &str = "보고 있는 탭을 제외한 나머지 탭의 메모리 사용량 합계가 이 값을 넘으면, 메모리를 많이 쓰고 오래 보지 않은 탭부터 사본으로 바꿔요. 최근 10분 안에 본 탭 3개는 한도를 넘어도 사본으로 바꾸지 않아요.";
pub const BUDGET_DEFAULT_MARK: &str = " (기본)";
pub const BUDGET_OFF: &str = "사용 안 함 (보고 있는 탭과 최근 10분 안에 본 탭 3개만 유지)";
pub fn budget_option(mb: u64) -> String {
    format!("{mb}MB")
}
pub fn budget_current(mb: u64) -> String {
    format!("현재 값 {mb}MB")
}
pub const FREEZE_AFTER_LABEL: &str = "사용하지 않는 탭을 사본으로 바꾸기";
pub const FREEZE_AFTER_DESC: &str = "다른 탭을 보는 동안 설정한 시간이 지나면 사용하지 않는 탭을 사본으로 바꿔 메모리를 줄여요. 소리가 나거나 글을 입력 중인 탭, 메신저처럼 화면이 계속 바뀌는 탭은 사본으로 바꾸지 않아요.";
pub const FREEZE_AFTER_OFF: &str = "메모리 한도를 넘을 때만";
pub fn freeze_after_option(min: u64, is_default: bool) -> String {
    format!("{min}분 후{}", if is_default { " (기본)" } else { "" })
}
/// 목록에 없는 지금 값(시험이나 옛 설정)을 그대로 보여 줄 때
pub fn freeze_after_current(min: u64) -> String {
    format!("현재 값 {min}분 후")
}
pub const DEEP_LABEL: &str = "앱을 오래 쓰지 않으면 보던 탭도 재우기";
pub const DEEP_DESC: &str = "앱을 5분 넘게 사용하지 않으면 보고 있던 탭도 사본으로 바꿔 메모리를 줄여요. 화면이 계속 바뀌는 탭은 사본으로 바꾸지 않아요.";
pub const AUTO_ARCHIVE_LABEL: &str = "오래 사용하지 않은 탭 자동 보관";
pub const AUTO_ARCHIVE_DESC: &str = "열린 탭이 아래에서 정한 개수를 넘으면, 오래 사용하지 않아 사본으로 바뀐 탭을 보관함으로 옮기고 닫아요. 보관한 탭은 직접 다시 열거나 탭리플 데이터를 지우기 전까지 보관함에 남아요.";
pub const MAX_TABS_LABEL: &str = "자동 보관을 시작할 탭 수";
pub const MAX_TABS_DESC: &str = "자동 보관을 켰을 때만 적용돼요.";
pub fn max_tabs_option(n: usize, is_default: bool) -> String {
    format!("{n}개{}", if is_default { " (기본)" } else { "" })
}
pub fn max_tabs_current(n: usize) -> String {
    format!("현재 값 {n}개")
}
pub const STRONG_MEM_LABEL: &str = "메모리 강력 절약 모드";
pub const STRONG_MEM_DESC: &str = "웹 페이지를 처리하는 프로세스 수를 제한하고, 앱을 오래 사용하지 않으면 메모리를 더 자주 비워요. 메모리를 더 아끼는 대신 새 사이트를 처음 열 때 불러오는 속도가 조금 느려질 수 있어요. 앱을 다시 시작하면 적용돼요.";
pub const SAVE: &str = "저장";

// ---- AI 조종 ----
pub const AI_TITLE: &str = "AI 제어";
pub const AI_DESC: &str = "Claude Code 같은 AI 프로그램이 탭리플을 제어할 때 허용할 범위를 정해요. 이 화면에서 저장한 설정만 적용되며, 앱 외부에서 파일을 수정해 접근 범위를 넓힐 수는 없어요.";

/// 켜고 끄는 AI 설정: (양식 칸 이름, 이름, 한 줄 설명).
/// "AI 작업 창 분리"는 `agent.json`의 `isolate_workspaces`와 `share_user_profile` 둘을 하나로 보여 준다(`AgentSettings::isolated`):
/// 켜면 `isolate_workspaces = true`, `share_user_profile = false`, 끄면 반대로 저장한다.
pub const AI_TOGGLES: [(&str, &str, &str); 8] = [
    ("read_user_tabs", "내 탭 읽기", "AI가 내가 열어 둔 탭의 제목, 주소, 내용을 읽을 수 있어요."),
    ("control_user_tabs", "내 탭 조작", "AI가 내가 열어 둔 탭에서 직접 클릭하거나 내용을 입력하고, 탭을 닫을 수도 있어요."),
    ("hide_sensitive_sites", "민감한 사이트 숨기기", "은행, 결제, 비밀번호 관리자, 로그인 화면처럼 민감한 사이트의 탭을 AI에게 보이지 않게 해요."),
    ("hide_user_tab_values", "내 탭의 입력값 가리기", "AI가 내 탭을 읽을 때 입력란에 적힌 값을 가려서 보여 줘요."),
    ("isolate_workspaces", "AI 작업 창 분리", "AI 작업 창을 별도 환경에서 열어 내 로그인 정보와 쿠키를 사용하지 않게 해요. 이 창의 탭은 사본으로 바꾸지 않으므로 메모리 사용량이 줄어들지 않아요."),
    ("allow_local_urls", "내 컴퓨터 파일과 브라우저 내부 화면 열기", "AI가 내 컴퓨터의 파일(file://)이나 브라우저 내부 화면으로 이동할 수 있어요."),
    ("allow_eval", "자바스크립트 직접 실행", "AI가 웹 페이지에서 자바스크립트를 직접 실행할 수 있어요. 이 경우 AI가 페이지의 내용을 자유롭게 읽고 바꿀 수 있어요."),
    (
        "inherit_clients",
        "허용한 AI 프로그램이 실행한 스크립트·도구도 허용",
        "Claude Code처럼 이미 허용한 프로그램이 실행한 스크립트나 도구는 다시 묻지 않고 연결을 허용해요. 허용한 프로그램이 종료되거나 허용이 취소되면 이 연결도 함께 끊어져요. 터미널 앱을 허용했더라도 터미널에서 실행한 프로그램은 자동으로 허용하지 않아요.",
    ),
];
pub const EGRESS_LABEL: &str = "데이터 전송 확인";
pub const EGRESS_DESC: &str = "AI가 로그인한 사이트의 내용을 읽은 뒤 설정한 시간 동안에는, 다른 사이트로 데이터를 보낼 수 있는 동작을 하기 전에 먼저 승인을 요청해요.";
pub const EGRESS_OFF: &str = "사용 안 함";
pub fn egress_option(minutes: u64) -> String {
    format!("{minutes}분")
}
pub fn egress_current(minutes: u64) -> String {
    format!("현재 값 {minutes}분")
}
pub const BUSY_LABEL: &str = "AI가 사용한 탭을 재우지 않는 시간";
pub const BUSY_DESC: &str = "AI가 탭을 마지막으로 사용한 뒤 설정한 시간 동안은 그 탭을 사본으로 바꾸지 않아요. 시간을 길게 설정하면 AI가 작업을 이어 갈 때 페이지를 다시 불러오는 일이 줄어들지만, 메모리 사용량이 늘어나요.";
pub fn busy_option(secs: u64, is_default: bool) -> String {
    format!("{}분{}", secs / 60, if is_default { " (기본)" } else { "" })
}
/// 목록에 없는 지금 값(시험이나 `agent.json`에 직접 적은 값)을 그대로 보여 줄 때. 분으로 나누어떨어지지 않으면 초로 적는다.
pub fn busy_current(secs: u64) -> String {
    if secs % 60 == 0 { format!("{}분 (현재 값)", secs / 60) } else { format!("{secs}초 (현재 값)") }
}
pub const SENSITIVE_LABEL: &str = "AI에게 숨길 사이트";
pub const SENSITIVE_DESC: &str = "한 줄에 하나씩 입력해 주세요. 내가 열어 둔 탭 중 이 목록의 사이트는 AI에게 보이지 않아요.";
pub const LOGIN_LABEL: &str = "내 로그인 상태를 사용할 수 있는 사이트";
pub const LOGIN_DESC: &str = "한 줄에 하나씩 입력해 주세요. AI 작업 창을 분리한 경우에도 이 목록의 사이트에서는 내 로그인 상태를 사용해요.";

/// `agent.json` 키의 이름(앱 밖에서 바뀐 항목을 알릴 때). 켜고 끄는 설정은 `AI_TOGGLES`의 이름을 쓴다.
/// `share_user_profile`은 화면에서 `isolate_workspaces`와 한 칸("AI 작업 창 분리")이라 같은 이름이다.
pub fn ai_item_name(key: &str) -> &str {
    match key {
        "egress_lock_minutes" => EGRESS_LABEL,
        "sensitive_sites" => SENSITIVE_LABEL,
        "login_sites" => LOGIN_LABEL,
        "share_user_profile" => ai_item_name("isolate_workspaces"),
        _ => AI_TOGGLES.iter().find(|(k, _, _)| *k == key).map(|(_, name, _)| *name).unwrap_or(key),
    }
}

// ---- 엄격한 AI 보안(AI 제어 칸의 한 줄) ----
pub const AI_STRICT_TITLE: &str = "엄격한 AI 보안 모드";
pub const AI_STRICT_DESC: &str = "AI 작업공간 프로필 격리, 민감 사이트·입력값 숨김, 사용자 탭 조작 차단, 데이터 반출 잠금(15분)을 한 번에 켭니다.";
pub const AI_STRICT_BUTTON: &str = "엄격한 보안 적용";
pub const AI_STRICT_ON: &str = "엄격한 AI 보안 설정이 적용되어 있습니다.";
pub const AI_STRICT_SAVED: &str = "엄격한 AI 보안 설정을 적용했습니다.";

// ---- 보안 및 프라이버시(상태만 보여 주는 칸) ----
pub const SECURITY_TITLE: &str = "보안 및 프라이버시";
pub const SECURITY_DESC: &str = "이 브라우저의 암호화, 외부 통신, 세이프 브라우징, AI 제어 상태를 한눈에 확인할 수 있습니다.";
pub const SECURITY_VERSION_TITLE: &str = "앱 및 엔진 버전";
pub fn security_version(app: &str, engine: &str) -> String {
    format!("TabRipple Desktop v{app} · {engine}")
}
pub const SECURITY_VERSION_ALPHA: &str = "공개 실험판에는 자동 업데이트가 없습니다. 보안 패치를 위해 새 릴리스를 주기적으로 확인해 주세요.";
pub const SECURITY_VAULT_TITLE: &str = "로컬 데이터 암호화";
pub const SECURITY_VAULT_ON: &str = "사용 중 (XChaCha20-Poly1305 · macOS 키체인)";
pub const SECURITY_VAULT_DOWN: &str = "잠김 — 키체인에 접근할 수 없어 메모리 전용으로 동작 중";
pub const SECURITY_VAULT_SCOPE: &str = "동결 사본, 세션, 보관함, 라이브 앱 목록, AI 기록을 암호화합니다. 크로미움 프로필(쿠키·방문 기록)은 별도 저장됩니다.";
pub const SECURITY_NET_TITLE: &str = "외부 통신 및 텔레메트리";
pub const SECURITY_NET_NO_SYNC: &str = "제작자 서버 전송 없음 · 사용 통계 및 크래시 보고 꺼짐 · 기기 동기화 비활성화(컴파일 제외)";
pub const SECURITY_NET_SYNC: &str = "사용 통계 및 크래시 보고 꺼짐 · 크로미움 핑·광고 API 차단됨 · 기기 동기화는 사용자가 켤 때만 연결";
pub const SECURITY_NET_SCOPE: &str = "방문한 웹사이트와 크로미움 기본 기능(웹 스토어 확장, 보안 인증서 목록, 번역·검색)만 외부와 통신합니다.";
pub const SECURITY_NET_SCOPE_SYNC: &str = "그 밖에는 방문한 웹사이트와 크로미움 기본 기능(웹 스토어 확장, 보안 인증서 목록, 번역·검색)만 외부와 통신합니다.";
pub const SECURITY_SB_TITLE: &str = "세이프 브라우징 (피싱·악성 사이트 차단)";
pub const SECURITY_SB_ON: &str = "사용 중 (구글 세이프 브라우징 · 기본 프로필 기준)";
pub const SECURITY_SB_USER_OFF: &str = "꺼짐 (기본 프로필의 크롬 보안 설정에서 비활성화됨)";
pub const SECURITY_SB_CHECKING: &str = "확인 중 (구글 세이프 브라우징 키 있음)";
pub const SECURITY_SB_NO_KEY: &str = "꺼짐 — 공개 실험판에는 구글 세이프 브라우징 키가 포함되지 않습니다.";
pub const SECURITY_SB_ADVICE: &str = "금융·결제 등 민감한 계정은 주 브라우저를 이용하시고, 필요하면 Quad9 등 보안 DNS 사용을 권장합니다.";
pub const SECURITY_AI_TITLE: &str = "AI 제어 보안";
pub const SECURITY_AI_SOCKET: &str = "로컬 Unix 소켓(권한 0600, 네트워크 포트 없음) · 승인된 프로그램만 연결";
pub fn security_ai_summary(workspaces: &str, sensitive: &str, user_tabs: &str, egress: &str) -> String {
    format!("현재 설정: 작업공간 {workspaces}, 민감 사이트 {sensitive}, 사용자 탭 조작 {user_tabs}, 데이터 반출 잠금 {egress}")
}
pub const SECURITY_AI_ISOLATED: &str = "격리됨";
pub const SECURITY_AI_SHARED: &str = "기본 프로필 공유";
pub const SECURITY_AI_HIDDEN: &str = "숨김";
pub const SECURITY_AI_SHOWN: &str = "표시";
pub const SECURITY_AI_BLOCKED: &str = "차단";
pub const SECURITY_AI_ALLOWED: &str = "허용";
pub fn security_ai_egress(minutes: u64) -> String {
    format!("{minutes}분")
}
pub const SECURITY_AI_EGRESS_OFF: &str = "꺼짐";

// ---- 크롬 보안 화면(chrome://settings/security)의 세이프 브라우징 안내 줄 ----
pub const CHROME_SB_OFF_TITLE: &str = "이 빌드에서는 세이프 브라우징이 꺼져 있습니다";
pub const CHROME_SB_OFF_DESC: &str = "공개 실험판에는 구글 세이프 브라우징 키가 포함되어 있지 않아 보호 수준을 켜더라도 피싱·악성 사이트 차단이 동작하지 않습니다. 탭리플 보안 상태를 확인해 주세요.";

// ---- 허용한 프로그램 ----
pub const PAIR_TITLE: &str = "허용한 프로그램";
pub const PAIR_DESC: &str = "AI 제어를 허용한 프로그램이에요. 허용을 취소하면 해당 프로그램은 다음 요청부터 연결할 수 없어요.";
pub const PAIR_EMPTY: &str = "허용한 프로그램이 없어요.";
pub const PAIR_REVOKE: &str = "허용 취소";
pub fn pair_signer(signer: &str) -> String {
    format!("서명: {signer}")
}
pub fn pair_path(path: &str) -> String {
    format!("경로: {path}")
}
pub fn pair_when(ago: &str) -> String {
    format!("허용한 시점: {ago}")
}
pub fn signer_team(team: &str, ident: &str) -> String {
    format!("개발자 서명 (팀 {team}, {ident})")
}
pub fn signer_apple(ident: &str) -> String {
    format!("Apple 서명 ({ident})")
}
pub const SIGNER_NONE: &str = "개발자 서명 없음";

// ---- 탭리플 데이터 지우기 ----
pub const WIPE_TITLE: &str = "탭리플 데이터 지우기";
pub const WIPE_DESC: &str = "탭 사본, 보관함, 저장된 탭 목록, 자동 감지한 사이트 목록, AI 작업 기록을 지워요. 크롬의 방문 기록, 쿠키, 확장 프로그램은 지우지 않아요.";
pub const WIPE_BUTTON: &str = "탭리플 데이터 지우기…";
pub const WIPE_CONFIRM_TITLE: &str = "탭리플 데이터를 지울까요?";
pub const WIPE_CONFIRM_ITEMS: [&str; 5] = [
    "탭 사본(사본으로 바뀐 탭의 화면)",
    "보관함에 있는 탭",
    "저장된 탭 목록(앱을 다시 실행할 때 탭을 복원하는 목록)",
    "자동 감지한 사이트 목록",
    "AI 작업 기록",
];
pub const WIPE_CONFIRM_NOTE: &str = "지운 데이터는 복구할 수 없어요. 사본으로 바뀐 탭은 제목과 주소만 보이는 화면으로 바뀌며, 해당 탭을 열면 원래 페이지를 새로 불러와요. 크롬의 방문 기록, 쿠키, 확장 프로그램과 설정 화면에서 저장한 값은 삭제되지 않아요.";
pub const WIPE_CONFIRM_YES: &str = "지우기";
pub const WIPE_CONFIRM_NO: &str = "취소";

/// "방금 전 / N분 전 / N시간 전 / N일 전".
pub fn ago(now: u64, then: u64) -> String {
    let s = now.saturating_sub(then) / 1000;
    match s {
        0..60 => "방금 전".to_string(),
        60..3600 => format!("{}분 전", s / 60),
        3600..86_400 => format!("{}시간 전", s / 3600),
        _ => format!("{}일 전", s / 86_400),
    }
}

// ---- 메뉴(앱 메뉴 막대) ----
/// "TabRipple" 메뉴의 설정 항목(⌥⌘,). 크롬의 "설정…"(⌘,)과 구별한다.
pub const MENU_SETTINGS: &str = "TabRipple 설정…";
pub const MENU_WIPE: &str = "탭리플 데이터 지우기…";

// ---- 크롬 설정 화면(chrome://settings) 안의 탭리플 칸(`chrome_settings`) ----
/// 왼쪽 메뉴의 항목 이름. 누르면 크롬의 다른 항목처럼 그 자리에 탭리플 설정이 보인다.
pub const CHROME_MENU_LABEL: &str = "탭리플";
/// 앱이 아직 설정 값을 줄 수 없을 때(막 켜는 중) 탭리플 칸에 보이는 글. `tabripple://` 화면의 같은 경우(`app/src/reply.rs`)와 같은 문구다.
pub const STARTING: &str = "앱을 시작하는 중이에요. 잠시 후 다시 시도해 주세요.";
/// 성능 화면의 "메모리" 칸에서 크롬의 메모리 절약 모드 자리에 보이는 안내 줄의 제목.
pub const CHROME_PERF_LABEL: &str = "탭리플이 탭 메모리를 관리해요";
/// 같은 안내 줄의 설명. 크롬 설정 검색에서 "메모리 절약"을 찾으면 이 줄이 나오도록 그 말을 넣는다.
pub const CHROME_PERF_DESC: &str = "오래 사용하지 않은 탭은 탭리플이 사본으로 바꿔 메모리 사용량을 줄여요. 두 기능이 같은 탭을 서로 다르게 처리하지 않도록 크롬의 메모리 절약 모드는 꺼져 있어요. 재우는 시간과 재우지 않을 사이트는 탭리플 설정에서 변경할 수 있어요.";

// ---- 재우지 않기(메뉴 막대의 "탭" 메뉴, 페이지를 오른쪽 클릭한 메뉴, 사본 화면의 단추) ----
/// 켜 두면 이 탭을 사본으로 바꾸지 않는다. 켜진 동안 항목에 체크 표시가 붙고, 다시 누르면 꺼진다. 사본 화면의 단추도 같은 이름이다(`frozen_page::KEEP_CHIP`).
pub const KEEP_TAB: &str = "이 탭 재우지 않기";
/// 켜 두면 이 사이트의 탭을 사본으로 바꾸지 않는다. 설정 화면의 "재우지 않을 사이트"에 사이트가 더해지고, 꺼면 그 목록에서 빠진다.
pub const KEEP_SITE: &str = "이 사이트 재우지 않기";
