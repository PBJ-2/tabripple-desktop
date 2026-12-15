//! 설정. 파일로 저장하지는 않고(저장은 제품 껍데기 몫) serde로 읽고 쓸 수 있게만 둔다.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 복사본·보관 목록을 두는 폴더.
    pub data_dir: PathBuf,
    /// 자동 동결·보관(주기 작업)을 켠다. 끄면 `sweep()`을 직접 불러야 한다.
    pub auto: bool,
    /// 메모리 예산과 상관없이 언제나 살려 둘 최근 탭 수(창마다, 활성 탭 말고). 기본 3이면 방금 오간 탭 셋(A→B→C에서 A·B와 그 앞 하나)이
    /// `recent_hold_ms` 동안 크기와 상관없이 살아 있어 몇 개를 오가며 일해도 다시 불러오지 않는다(크롬은 최근 10분 안에 보인 탭을 모두 지킨다).
    /// 탭별 메모리를 모르는 엔진(`Controller::set_footprint_source`를 부르지 않은 경우)이나 `budget_mb = 0`이면 살아 있는 탭은 활성 탭 + 이 수만큼이다.
    pub live_recent: usize,
    /// 바닥(`live_recent`)으로 지키는 탭은 쉰 지 이 시간(ms)이 안 된 것뿐이다. 그보다 오래 쉰 탭은 다른 탭처럼 예산 대상이 된다(예산을 넘을 때만 동결된다).
    /// 창마다 바닥이 있어서, 창이 여럿이면 몇 시간씩 안 쓴 창의 직전 탭들이 크기와 상관없이 영영 살아 메모리를 쥐고 있었다. Ctrl+Tab으로 오가는 일은 몇 분 안에 일어난다. 0이면 시간 제한 없이 지킨다.
    pub recent_hold_ms: u64,
    /// 살아 있는 탭의 메모리 예산(MB). 창마다 활성 탭을 뺀, 동결하지 않은 탭들의 렌더러 메모리(`phys_footprint`, 활동 상태 보기의 "메모리") 합이
    /// 이 값을 넘으면 크고 오래 안 쓴 탭부터 동결한다. 0이면 예산을 쓰지 않는다(`live_recent`만 살린다).
    pub budget_mb: u64,
    /// 예산을 넘은 상태가 이 시간(ms) 이어져야 동결을 시작한다. 페이지를 불러오는 동안 잠깐 치솟는 메모리에는 반응하지 않는다.
    pub budget_settle_ms: u64,
    /// 예산을 넘어 동결할 때는 합이 예산의 이 비율(%) 아래로 내려갈 때까지 동결한다. 경계에서 탭이 하나씩 계속 얼지 않게 하는 여유다.
    pub budget_low_pct: u64,
    /// 비활성이 된 뒤 동결까지 기다리는 시간(ms).
    pub grace_ms: u64,
    /// 사용자가 되살린 탭(복사본을 누름·글자 키·끝을 넘는 스크롤, 자리표시 탭 열기)은 이 시간(ms) 동안 다시 동결하지 않는다.
    /// 다시 동결하면 돌아올 때마다 새로 불러오고 또 찍게 되기 때문이다. 앱을 오래 뒤에 둔 때의 동결(`deep_freeze_ms`)은 이 시간을 기다리지 않는다.
    pub no_refreeze_ms: u64,
    /// 동결 탭을 열어 이 시간(ms) 넘게 계속 보고 있으면, 복사본을 보여 주는 채로 뒤에서 진짜 페이지를 불러온다. 0이면 끈다(제품 기본값).
    /// 기본은 보기만 해서는 되살리지 않는다: 복사본은 누르거나, 복사본이 받아 줄 수 없는 입력(글자 키, 복사본의 끝을 넘는 스크롤)을 할 때 되살린다(`cover::key_revives`).
    /// 이 값은 설정 화면에 없는 시험·진단용 스위치다. 옛 판의 기본값(1000, 150)은 어디에도 저장되지 않으므로(`UserPrefs`에 없다) 옮길 것이 없다.
    pub dwell_revive_ms: u64,
    /// 되살릴 때 복사본이 보여 주던 화면으로 새 문서를 덮고, 위치가 자리 잡은 뒤에 걷는다. 그 사이의 눌림·스크롤·글자를 되살린 페이지에 이어 준다(`cover`). 끄면 복사본에서 바로 이동한다.
    pub revive_cover: bool,
    /// 숨겨져 있어도 계속 바뀌는 페이지(안 읽은 수가 제목에 바뀌는 메일·메신저, 알림을 허용한 사이트)를 알아내 동결하지 않는다.
    /// 알아낸 사이트는 `<data_dir>/live_apps.json`에 남아 다시 켜도 이어진다. 이런 탭도 메모리 예산에는 그대로 들어간다.
    pub detect_live_apps: bool,
    /// 앱이 이 시간(ms) 동안 맨 앞에 오지 않으면 창마다 보이는 탭까지 동결한다(소리·입력·고정·에이전트 사용 중 등 다른 조건은 그대로).
    /// 보이는 탭은 그동안 화면이 바뀌지 않았을 때만 동결한다. 앱으로 돌아오면 그 탭을 곧바로 되살린다. 0이면 끈다.
    pub deep_freeze_ms: u64,
    /// 창에서 활성 탭이 아닌 탭을 쓰지 않은 지 이 시간(ms)이 지나면, 메모리 예산을 넘지 않았어도 동결한다(`budget::plan`).
    /// 바닥(`live_recent`·`recent_hold_ms`)도 이 시간이 지나면 풀린다. 소리·입력 중·라이브 앱·재우지 않을 도메인·에이전트 사용 중·되살림 직후·동결 실패 뒤 쉬는 중 같은 조건은 그대로 따른다.
    /// 0이면 끈다(메모리 예산으로만 동결한다). 예산 기반 동결은 이 값과 상관없이 따로 동작한다.
    pub freeze_after_ms: u64,
    /// 동결하지 않을 도메인(하위 도메인 포함).
    pub never_freeze: Vec<String>,
    /// Durable edit-time clock for each locally changed list entry.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub never_freeze_edits: BTreeMap<String, u64>,
    /// Durable high-water mark for the never-freeze hybrid clock.
    pub never_freeze_clock: u64,
    /// 문서를 앱이 스스로 계속 저장하는 편집기의 주소(스킴을 뺀 `호스트[:포트]/경로` 앞부분, 구글 문서·스프레드시트·프레젠테이션·그림).
    /// 이런 페이지의 칸(수식 입력줄·제목 칸·칸 편집기)은 문서 내용이라 저장되므로, 사용자가 친 글이 아직 저장 대상이 아닌 칸만 입력 중으로 본다(`js::GUARD`의 `autosave`).
    /// 저장이 남은 것은 앱의 저장 표시와 떠날 때 뜨는 이탈 확인 창으로 가린다.
    pub autosave_apps: Vec<String>,
    /// 보던 자리·선택을 앱이 스스로 쥐는 편집기의 주소(`autosave_apps`와 같은 `호스트[:포트]/경로` 앞부분, 편집 화면의 경로만이고 그 호스트의 다른 페이지는 아니다).
    /// 이런 탭은 자동으로 얼리지 않고 메모리 예산 합에도 넣지 않는다(`policy::editor_skip`): 복사본에서 되살리면 주소만 다시 불러와 맨 위로 돌아간다.
    /// 목록에 없는 앱도 동결하려던 때 화면 대부분이 `<canvas>`면 같은 대상이 된다. 설정 화면에 없는 값이다.
    pub editor_apps: Vec<String>,
    /// 자동 보관을 켠다(기본은 끔). 켜면 열린 탭이 `max_tabs`를 넘을 때 오래 안 쓴 동결 탭을 보관 목록으로 옮기고 닫는다.
    /// 끄면 `max_tabs`와 상관없이 탭을 보관하거나 닫지 않는다(상한 0이 아니다).
    pub auto_archive: bool,
    /// 자동 보관을 켰을 때, 열린 탭이 이 수를 넘으면 오래 안 쓴 동결 탭을 보관 목록으로 옮긴다.
    pub max_tabs: usize,
    /// 이미지 픽셀/CSS 픽셀 상한(레티나 2).
    pub tile_scale: f64,
    /// 이 높이(CSS px)보다 아래는 찍지 않는다.
    pub max_page_h: u32,
    /// 타일 한 장의 높이(CSS px).
    pub tile_h: u32,
    /// 주기 작업 간격(ms).
    pub tick_ms: u64,
    /// 열린 탭을 `<data_dir>/session.json`에 계속 저장하고, `Controller::restore_session`이 다음 실행 때 되살린다.
    /// 저장된 세션이 쓰는 복사본은 옛 탭이 사라졌어도 지우지 않는다.
    pub restore_session: bool,
    /// 강한 메모리 절약 모드(기본 끔). 켜면 제품이 크로미움의 메모리 기본값 대신 더 아끼는 쪽을 쓴다: 렌더러 프로세스 수 제한, 예비 렌더러·크롬 화면 미리 띄우기 끄기
    /// (이 셋은 앱을 켤 때 정해져 다시 시작해야 바뀐다), 앱을 오래 떠나 있을 때 캐시를 비우는 신호(`idle`). 끄면 제품은 크로미움 기본 그대로다.
    pub strong_memory_saving: bool,
    /// 동결 화면이 된 뒤 보이지 않는 탭은 크로미움에게 버리게 한다(`discard`): 탭 줄에는 제목·아이콘·주소가 그대로 남지만 렌더러 프로세스는 없다.
    /// 다시 보면 같은 복사본 화면을 곧바로 불러온다. 끄면 동결 화면 탭마다 렌더러 하나(약 30MB)가 남는다.
    pub discard_frozen: bool,
    /// 동결할 때 이미지 복사본과 함께 정제한 HTML 복사본을 만들고, 숨은 대상에서 살아 있던 화면과 견줘 검증해 저장한다(`hybrid`). 동결 자체는 기다리지 않고 뒤에서 한다
    /// (이미지 복사본의 동결·버리기가 한 번도 늦어지지 않는다). 메모리가 모자라면 건너뛴다. 끄면 이미지 복사본만 만든다. 설정 화면에 없는 값이다.
    pub hybrid_copy: bool,
    /// 검증을 통과한 복사본의 동결 화면을 이미지 복사본 대신 HTML 복사본으로 읽기 전용으로 연다(스크립트 없음·엄격한 CSP). 스크롤·글 선택·복사는 그대로 되고,
    /// 링크가 아닌 눌릴 것(단추·입력 칸·스크립트가 맡은 요소)을 누르거나 복사본이 받아 줄 수 없는 키를 치면 되살린 뒤 같은 곳을 이어 준다(`cover`).
    /// 기본은 켬이다. 끄면 동결 화면은 언제나 이미지 복사본이다. 설정 화면에 없는 값이다.
    pub hybrid_copy_display: bool,
    /// 다음에 열릴 가능성이 큰 동결 탭(창마다 활성 탭의 양옆 탭, 최근에 본 탭 둘)의 복사본 렌더러는 버리지 않고 살려 둔다. 버린 탭을 다시 보면 새 렌더러가 첫 화면을 그릴 때까지
    /// 흰 화면이 비치지만, 렌더러가 살아 있으면 비치지 않는다(탭마다 약 30MB). 이 수가 합계 한도이고 0이면 끈다. 메모리 예산을 넘으면 이 탭들도 버린다. 설정 화면에 없는 값이다.
    pub keep_next_copies: usize,
    /// 복사본을 이 시간(ms) 넘게 보고 있으면 같은 탭의 진짜 주소를 숨은 대상(탭도 창도 소리도 없다)에서 미리 불러 연결·캐시·렌더러를 데운다. 되살리면 그 위에서 바로 이어 간다.
    /// 0이면 끈다. 주소가 http(s)가 아니거나 양식 전송(POST)의 결과이거나 재우지 않을 사이트이거나 메모리가 모자라면 하지 않는다. 설정 화면에 없는 값이다.
    /// 기본은 끔(0)이다. 데우기는 사용자가 복사본을 보기만 해도 사용자의 쿠키로 진짜 페이지를 통째로 불러온다(문서, 페이지가 부르는 API, 광고·통계 요청).
    /// 크롬은 보내지 않는 요청이고, Referer 없이 창 없는 대상에서 입력 없이 불리며 소리를 막는 스크립트가 페이지 세계의 함수를 바꿔 둔다. 되살리면 같은 문서를 한 번 더 받는다.
    /// 네이버 쇼핑은 쿠키(기기) 단위로 요청 행태를 보고 막는데, 같은 때 크롬은 되고 탭리플의 사용자 탭에서만 상품 API가 429로 막혔다(이런 요청이 원인 후보다). 쿠키 없이 연결만 데우는 길은
    /// 효과가 없다(창 없는 빈 문서의 `rel=preconnect`는 다른 네트워크 분할(`<null anonymous>`)에 연결을 만들어 탭의 이동이 쓰지 못한다. 넷 로그로 확인).
    pub prewarm_after_ms: u64,
    /// 미리 불러 둔 숨은 대상을 이 시간(ms) 안에 되살리지 않으면 닫는다.
    pub prewarm_max_ms: u64,
    /// 버려진 탭이 앞으로 나오면 크로미움이 스스로 불러오기를 기다리지 않고 곧바로 다시 불러오게 한다(`discard::wake_discarded`). 끄면 0.1초 기다린 뒤에 한다(옛 동작). 설정 화면에 없는 값이다.
    pub wake_at_once: bool,
    /// 개발용: HTML 복사본에 쓸 글꼴·포스터 중 개발자 도구의 자원 캐시에 없는 것을 브라우저의 HTTP 캐시를 먼저 쓰는 가져오기(`Network.loadNetworkResource`)로 얻는다.
    /// 기본은 끔이다: 동결 때 네트워크로 새로 받지 않는다. 끄면 웹 글꼴을 쓰는 페이지는 글꼴이 없어 검증을 통과하지 못하고 이미지 복사본으로 남는다(캐시는 글꼴을 내주지 않는다).
    pub hybrid_fetch_resources: bool,
    /// 페이지가 불러올 때 이미 지나간 웹 글꼴을 HTML 복사본의 재료로 메모리에 쥐어 두는 상한(MiB, `hybrid::store::FontStore`). 새 요청은 하지 않고,
    /// 디스크에 쓰지 않으며, 시크릿 창의 응답은 담지 않는다. 0이거나 `hybrid_copy`를 끄면 쥐지 않는다. 설정 화면에 없는 값이다.
    pub hybrid_font_store_mb: u64,
    /// 제품 껍데기가 탭마다 심는 추가 문서 스크립트(격리 세계 `js::WORLD`, 새 문서마다 처음부터 돌고 붙을 때 열려 있던 문서에도 한 번 돈다).
    /// 스크립트가 스스로 주소를 보고 할 일이 없으면 바로 끝나야 한다(모든 탭에 심긴다). 앱은 크롬 설정 화면에 탭리플 항목을 더하는 스크립트를 넣는다.
    /// 컨트롤러는 시작할 때 이 값을 가져가 따로 쥔다(`Controller::settings()`의 값에는 비어 있다). 파일로 저장하지 않는다.
    #[serde(skip)]
    pub page_scripts: Vec<String>,
    /// `page_scripts`가 컨트롤러를 부르는 바인딩 이름(`Runtime.addBinding`). 탭 최상위 문서의 격리 세계(`js::WORLD`)에만 놓이므로 페이지의 스크립트는 부르지 못한다.
    /// 부른 내용은 CDP 이벤트(`Runtime.bindingCalled`)로 오고, 받는 쪽(앱)이 세션·문맥으로 누가 불렀는지 확인한다. 파일로 저장하지 않는다.
    #[serde(skip)]
    pub page_bindings: Vec<String>,
    /// 디스크에 쓰는 사용자 데이터의 암호화 금고(`vault`). 기본값은 이 프로세스 동안만 쓰는 무작위 키라 다음 실행에서는 열리지 않는다.
    /// 제품은 키체인 키(`keychain::MacKeychain`)로 연 금고를 넣는다. 파일로 저장하지 않는다.
    #[serde(skip)]
    pub vault: crate::vault::Vault,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("tabripple-data"),
            auto: true,
            live_recent: 3,
            recent_hold_ms: 600_000,
            // 실제 사이트 탭 하나의 렌더러 메모리(헤드리스 크롬, `site_footprints` 시험): 네이버 240~259, 나무위키 ~500, 애플 133~143,
            // 위키백과 ~117, 깃허브 149~167, HN ~58, 유튜브 236~244MB. 가운데값 ~150MB라 500MB면 흔한 탭 3개쯤이 활성 탭 말고도 살아 있다(3~5개를 오가는 사용).
            budget_mb: 500,
            budget_settle_ms: 5_000,
            budget_low_pct: 85,
            grace_ms: 10_000,
            no_refreeze_ms: 300_000,
            dwell_revive_ms: 0,
            revive_cover: true,
            detect_live_apps: true,
            deep_freeze_ms: 300_000,
            freeze_after_ms: 600_000,
            never_freeze: vec!["mail.google.com".to_string()],
            never_freeze_edits: BTreeMap::new(),
            never_freeze_clock: 0,
            autosave_apps: ["document", "spreadsheets", "presentation", "drawings"].iter().map(|k| format!("docs.google.com/{k}/d/")).collect(),
            editor_apps: ["document", "spreadsheets", "presentation", "drawings"]
                .iter()
                .map(|k| format!("docs.google.com/{k}/d/"))
                .chain(
                    [
                        "www.figma.com/design/", "www.figma.com/file/", "www.figma.com/board/", "www.figma.com/slides/", "www.notion.so/", "airtable.com/app",
                        "www.canva.com/design/", "miro.com/app/board/", "excel.cloud.microsoft/", "word.cloud.microsoft/", "powerpoint.cloud.microsoft/",
                        "onedrive.live.com/edit",
                    ]
                    .map(String::from),
                )
                .collect(),
            auto_archive: false,
            max_tabs: 30,
            tile_scale: 2.0,
            max_page_h: 20_000,
            tile_h: 2_000,
            tick_ms: 1_000,
            restore_session: false,
            strong_memory_saving: false,
            discard_frozen: true,
            hybrid_copy: true,
            hybrid_copy_display: true,
            keep_next_copies: 4,
            // 끔: 복사본을 보기만 해도 사용자의 쿠키로 사이트에 요청을 보내지 않는다(필드 설명)
            prewarm_after_ms: 0,
            prewarm_max_ms: 60_000,
            wake_at_once: true,
            hybrid_fetch_resources: false,
            hybrid_font_store_mb: crate::hybrid::store::DEFAULT_CAP_MB,
            page_scripts: Vec::new(),
            page_bindings: Vec::new(),
            vault: crate::vault::Vault::default(),
        }
    }
}

/// 사용자가 설정 화면(`tabripple://settings/`)에서 바꾸는 값. 나머지 `Settings` 값은 제품 기본값이다.
/// `<data_dir>/prefs.json`에 금고(`vault`)로 암호화해 둔다: 인증 암호라 앱 밖에서 고친 파일은 열리지 않고(무시하고 기본값을 쓴다),
/// 재우지 않을 사이트 목록은 자주 가는 사이트라서 다른 사용자 데이터처럼 암호화한다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPrefs {
    /// 재우지(동결하지) 않을 도메인(하위 도메인 포함).
    pub never_freeze: Vec<String>,
    /// Durable edit-time clock for each locally changed list entry.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub never_freeze_edits: BTreeMap<String, u64>,
    /// Durable high-water mark for the never-freeze hybrid clock.
    pub never_freeze_clock: u64,
    /// 살아 있는 탭의 메모리 예산(MB). 0이면 예산을 쓰지 않는다(보는 탭과 직전 탭만 살린다).
    pub budget_mb: u64,
    /// 앱이 오래 뒤에 있을 때 보이던 탭도 재운다(`Settings::deep_freeze_ms`를 기본값으로 켠다/끈다).
    pub deep_sleep: bool,
    /// 쓰지 않은 지 이 시간(분)이 지난 탭을 메모리 예산과 상관없이 동결한다(`Settings::freeze_after_ms`). 0이면 끈다(예산으로만).
    /// 기본은 10분이고, 이 값이 없는 옛 파일도 10분으로 읽는다.
    pub freeze_after_min: u64,
    /// 오래 쓰지 않은 탭을 자동으로 보관함에 옮긴다. 기본은 끔이다: 이 값이 없는 옛 파일(자동 보관이 30개 상한으로 늘 켜져 있던 판이 저장한 것)도 끔으로 읽는다.
    pub auto_archive: bool,
    /// 자동 보관을 켰을 때 시작하는 열린 탭 수.
    pub max_tabs: usize,
    /// 강한 메모리 절약 모드(`Settings::strong_memory_saving`). 기본은 끔이고, 이 값이 없는 옛 파일도 끔으로 읽는다.
    pub strong_memory_saving: bool,
    /// 계속 갱신되는 사이트(라이브 앱)를 알아내 동결하지 않는다(`Settings::detect_live_apps`). 기본은 켬이고, 이 값이 없는 옛 파일도 켬으로 읽는다.
    /// 끄면 알아 둔 사이트 목록은 지우지 않고 남겨 두되 동결을 막지 않고, 새로 알아내지도 않는다. 다시 켜면 그 목록이 그대로 쓰인다.
    pub detect_live_apps: bool,
}

/// 강한 메모리 절약 모드의 표지 파일(데이터 폴더 안, 암호화하지 않는다). 렌더러 상한 같은 스위치는 앱이 크로미움을 켜기 전에 정해야 하는데
/// 그때는 아직 키체인 금고를 열지 못하므로, 설정을 저장할 때 이 표지를 함께 두고 지워 앞으로의 시작이 읽는다.
/// 밖에서 이 파일을 만들거나 지워도 바뀌는 것은 메모리 쓰는 방식뿐이다.
pub const STRONG_MEMORY_MARKER: &str = "strong-memory-saving";

/// 데이터 폴더 `dir`에 강한 메모리 절약 표지가 있는가.
pub fn strong_memory_marked(dir: &std::path::Path) -> bool {
    dir.join(STRONG_MEMORY_MARKER).is_file()
}

/// 표지를 두거나(`on`) 지운다.
pub fn mark_strong_memory(dir: &std::path::Path, on: bool) -> std::io::Result<()> {
    let path = dir.join(STRONG_MEMORY_MARKER);
    if on {
        std::fs::create_dir_all(dir)?;
        std::fs::write(path, b"1\n")
    } else {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// 설정 화면에서 고를 수 있는 자동 보관 시작 탭 수의 하한(이보다 작게 저장된 값은 이 값으로 올려 적용한다).
pub const MIN_ARCHIVE_TABS: usize = 5;

/// "재우지 않을 사이트" 목록의 최대 개수(설정 화면과 "이 사이트 재우지 않기"가 같은 한도를 쓴다).
pub const MAX_NEVER_FREEZE: usize = 200;

/// 설정 파일 이름과 암호 이름(`vault`의 AAD).
pub const PREFS_FILE: &str = "prefs.json";
const PREFS_LABEL: &str = "prefs";

impl Default for UserPrefs {
    fn default() -> Self {
        UserPrefs::of(&Settings::default())
    }
}

impl UserPrefs {
    /// 지금 설정의 값.
    pub fn of(s: &Settings) -> UserPrefs {
        UserPrefs {
            never_freeze: s.never_freeze.clone(),
            never_freeze_edits: s.never_freeze_edits.clone(),
            never_freeze_clock: s.never_freeze_clock,
            budget_mb: s.budget_mb,
            deep_sleep: s.deep_freeze_ms > 0,
            freeze_after_min: s.freeze_after_ms / 60_000,
            auto_archive: s.auto_archive,
            max_tabs: s.max_tabs,
            strong_memory_saving: s.strong_memory_saving,
            detect_live_apps: s.detect_live_apps,
        }
    }

    /// 설정에 반영한다. 깊이 재우기는 끄면 0이고, 켜면 기본 시간이다(이미 켜져 있으면 지금 시간을 그대로 둔다).
    pub fn apply(&self, s: &mut Settings) {
        s.never_freeze = self.never_freeze.clone();
        s.never_freeze_edits = self.never_freeze_edits.clone();
        s.never_freeze_clock = self.never_freeze_clock;
        s.budget_mb = self.budget_mb;
        s.freeze_after_ms = self.freeze_after_min.saturating_mul(60_000);
        s.auto_archive = self.auto_archive;
        s.max_tabs = self.max_tabs.max(MIN_ARCHIVE_TABS);
        s.strong_memory_saving = self.strong_memory_saving;
        s.detect_live_apps = self.detect_live_apps;
        if !self.deep_sleep {
            s.deep_freeze_ms = 0;
        } else if s.deep_freeze_ms == 0 {
            s.deep_freeze_ms = Settings::default().deep_freeze_ms;
        }
    }

    pub(crate) fn stamp_never_freeze_edits(&mut self, before: &Self, wall_ms: u64) {
        self.never_freeze_edits.clone_from(&before.never_freeze_edits);
        let mut clock = before.never_freeze_clock;
        for domain in before.never_freeze.iter().chain(&self.never_freeze) {
            if before.never_freeze.contains(domain) != self.never_freeze.contains(domain) {
                let stamp = self.never_freeze_edits.entry(domain.clone()).or_default();
                clock = wall_ms.max(clock.max(*stamp).saturating_add(1));
                *stamp = clock;
            }
        }
        self.never_freeze_clock = clock;
    }

    /// 저장된 값(`self`) 위에, 키가 없는 동안 바꾼 것(`base`에서 `edited`가 된 것)을 다시 얹는다: 바뀐 필드만 `edited`의 값을 따르고 나머지는 저장된 값을 쓴다.
    /// 재우지 않을 사이트 목록은 통째로 바꾸지 않고 그동안 더한 항목과 뺀 항목만 저장된 목록에 반영한다(저장된 목록의 다른 항목을 잃지 않는다).
    pub fn rebased(&self, base: &UserPrefs, edited: &UserPrefs) -> UserPrefs {
        let mut out = self.clone();
        for d in edited.never_freeze.iter().filter(|d| !base.never_freeze.contains(d)) {
            if !out.never_freeze.contains(d) {
                out.never_freeze.push(d.clone());
            }
        }
        out.never_freeze.retain(|d| !(base.never_freeze.contains(d) && !edited.never_freeze.contains(d)));
        out.never_freeze.truncate(MAX_NEVER_FREEZE);
        out.never_freeze_clock = out.never_freeze_clock.max(edited.never_freeze_clock);
        for (domain, at) in &edited.never_freeze_edits {
            if base.never_freeze_edits.get(domain) != Some(at) {
                out.never_freeze_clock = out.never_freeze_clock.max(*at).saturating_add(1);
                out.never_freeze_edits.insert(domain.clone(), out.never_freeze_clock);
            }
        }
        if edited.budget_mb != base.budget_mb {
            out.budget_mb = edited.budget_mb;
        }
        if edited.deep_sleep != base.deep_sleep {
            out.deep_sleep = edited.deep_sleep;
        }
        if edited.freeze_after_min != base.freeze_after_min {
            out.freeze_after_min = edited.freeze_after_min;
        }
        if edited.auto_archive != base.auto_archive {
            out.auto_archive = edited.auto_archive;
        }
        if edited.max_tabs != base.max_tabs {
            out.max_tabs = edited.max_tabs;
        }
        if edited.strong_memory_saving != base.strong_memory_saving {
            out.strong_memory_saving = edited.strong_memory_saving;
        }
        if edited.detect_live_apps != base.detect_live_apps {
            out.detect_live_apps = edited.detect_live_apps;
        }
        out
    }

    /// 저장된 값. 파일이 없거나 열리지 않거나(바뀌었다, 다른 키로 썼다, 평문이다) 읽을 수 없으면 None.
    pub fn load(vault: &crate::vault::Vault, dir: &std::path::Path) -> Option<UserPrefs> {
        match vault.read(&dir.join(PREFS_FILE), PREFS_LABEL) {
            crate::vault::Loaded::Opened(b) => serde_json::from_slice(&b).ok(),
            _ => None,
        }
    }

    /// 암호화해 저장한다. 키가 없는 실행이면 쓰지 않고 false(이번 실행 동안만 적용된다).
    /// 저장에 성공하면 강한 메모리 절약 표지도 같은 값으로 맞춘다(`STRONG_MEMORY_MARKER`).
    /// 파일 둘을 쓰는 일이라 반쯤만 적용된 채 남지 않게 한다: 표지를 쓰지 못하면 설정 파일을 쓰기 전의 내용(없었으면 없는 것)으로 되돌리고 오류를 돌려준다.
    /// 호출한 쪽은 오류를 받으면 메모리의 변경도 되돌리므로(`Controller::update_prefs`), 다음 실행에도 이전 설정이 그대로 남는다.
    pub fn save(&self, vault: &crate::vault::Vault, dir: &std::path::Path) -> std::io::Result<bool> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        let path = dir.join(PREFS_FILE);
        // 되돌릴 수 있게 지금 파일을 그대로 쥔다(읽지 못하면 되돌리지 않는다: 모르는 것을 지우거나 덮지 않는다)
        let prior = match std::fs::read(&path) {
            Ok(b) => Some(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
        };
        let prior_marker = strong_memory_marked(dir);
        let saved = vault.write(&path, PREFS_LABEL, &bytes)?;
        if saved {
            if let Err(e) = mark_strong_memory(dir, self.strong_memory_saving) {
                let restored = match prior {
                    Some(Some(old)) => crate::vault::write_private(&path, &old),
                    Some(None) => std::fs::remove_file(&path),
                    None => Ok(()),
                };
                let _ = mark_strong_memory(dir, prior_marker);
                if let Err(r) = restored {
                    crate::trace::log(format!("prefs: the marker write failed ({e}) and the previous prefs file could not be put back: {r}"));
                }
                return Err(e);
            }
        }
        Ok(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::Vault;

    #[test]
    fn edits_made_before_unlock_advance_past_the_restored_clock() {
        let base = UserPrefs::default();
        let mut edited = base.clone();
        edited.never_freeze = vec!["new.example.org".into()];
        edited.stamp_never_freeze_edits(&base, 1000);
        let saved = UserPrefs {
            never_freeze: vec!["mail.google.com".into(), "saved.example.org".into()],
            never_freeze_edits: BTreeMap::from([("saved.example.org".into(), 2001)]),
            never_freeze_clock: 2001,
            ..base.clone()
        };
        let rebased = saved.rebased(&base, &edited);
        assert_eq!(rebased.never_freeze, ["saved.example.org", "new.example.org"]);
        assert!(rebased.never_freeze_edits["mail.google.com"] > 2001);
        assert!(rebased.never_freeze_edits["new.example.org"] > 2001);
        assert_eq!(rebased.never_freeze_edits["saved.example.org"], 2001);
        assert_eq!(rebased.never_freeze_clock, *rebased.never_freeze_edits.values().max().unwrap());
    }

    #[test]
    fn local_site_edit_advances_past_the_received_clock_after_reloading() {
        let dir = crate::vault::tests::temp_dir("site-clock");
        let vault = Vault::with_key(&[3; 32]);
        let observed = UserPrefs { never_freeze_clock: 2001, ..UserPrefs::default() };
        assert!(observed.save(&vault, &dir).unwrap());
        let before = UserPrefs::load(&vault, &dir).unwrap();
        let mut after = before.clone();
        after.never_freeze.push("mail.example.org".into());
        after.stamp_never_freeze_edits(&before, 1000);
        assert!(after.never_freeze_edits["mail.example.org"] > 2001);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prefs_round_trip_through_the_vault_and_apply_to_settings() {
        let dir = crate::vault::tests::temp_dir("prefs");
        let vault = Vault::with_key(&[3; 32]);
        assert_eq!(UserPrefs::load(&vault, &dir), None);
        let p = UserPrefs {
            never_freeze: vec!["a.com".into(), "b.org".into()],
            never_freeze_edits: BTreeMap::new(),
            never_freeze_clock: 0,
            budget_mb: 800,
            deep_sleep: false,
            freeze_after_min: 3,
            auto_archive: true,
            max_tabs: 50,
            strong_memory_saving: true,
            detect_live_apps: false,
        };
        assert!(p.save(&vault, &dir).unwrap());
        assert_eq!(UserPrefs::load(&vault, &dir), Some(p.clone()));
        let mut s = Settings::default();
        p.apply(&mut s);
        assert_eq!((s.budget_mb, s.deep_freeze_ms, s.freeze_after_ms), (800, 0, 180_000));
        assert_eq!((s.auto_archive, s.max_tabs, s.detect_live_apps), (true, 50, false));
        assert_eq!(s.never_freeze, vec!["a.com", "b.org"]);
        assert_eq!(UserPrefs::of(&s), p);
        // 깊이 재우기를 다시 켜면 기본 시간
        UserPrefs { deep_sleep: true, ..p }.apply(&mut s);
        assert_eq!(s.deep_freeze_ms, 300_000);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 설정 파일을 쓴 뒤 표지를 쓰지 못하면 설정 파일을 쓰기 전 내용으로 되돌리고 오류를 돌려준다: 메모리는 되돌려졌는데 디스크만 바뀌어 다음 실행에 되살아나는 일이 없다.
    /// 처음 쓰는 길(이전 파일이 없다)은 파일을 남기지 않는다.
    #[test]
    fn a_failed_marker_write_puts_the_previous_prefs_file_back() {
        let dir = crate::vault::tests::temp_dir("prefs-atomic");
        let vault = Vault::with_key(&[3; 32]);
        let old = UserPrefs { never_freeze: vec!["old.com".into()], strong_memory_saving: false, ..UserPrefs::default() };
        // 첫 저장이 실패하면 파일이 남지 않는다
        std::fs::create_dir(dir.join(STRONG_MEMORY_MARKER)).unwrap();
        let new = UserPrefs { never_freeze: vec!["new.com".into()], strong_memory_saving: true, ..UserPrefs::default() };
        assert!(new.save(&vault, &dir).is_err());
        assert_eq!(UserPrefs::load(&vault, &dir), None, "no half-applied file is left");
        // 표지를 쓸 수 있을 때 저장해 둔 뒤, 표지를 못 쓰게 되면 그 내용으로 돌아간다
        std::fs::remove_dir(dir.join(STRONG_MEMORY_MARKER)).unwrap();
        assert!(old.save(&vault, &dir).unwrap());
        std::fs::create_dir(dir.join(STRONG_MEMORY_MARKER)).unwrap();
        assert!(new.save(&vault, &dir).is_err());
        assert_eq!(UserPrefs::load(&vault, &dir), Some(old.clone()), "the previous file is back, so a restart sees the previous settings");
        std::fs::remove_dir(dir.join(STRONG_MEMORY_MARKER)).unwrap();
        // 성공하면 둘 다 바뀐다
        assert!(new.save(&vault, &dir).unwrap());
        assert_eq!(UserPrefs::load(&vault, &dir), Some(new));
        assert!(strong_memory_marked(&dir));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 쓰지 않은 탭의 시간 기준 동결은 기본이 10분이다. 이 필드가 없는 옛 설정 파일도 10분으로 읽고, 0(끔)·사용자가 고른 값은 그대로 이어진다.
    #[test]
    fn freeze_after_defaults_to_ten_minutes_including_prefs_saved_by_older_versions() {
        assert_eq!(Settings::default().freeze_after_ms, 600_000);
        assert_eq!(UserPrefs::default().freeze_after_min, 10);
        let dir = crate::vault::tests::temp_dir("prefs-freeze-after");
        let vault = Vault::with_key(&[3; 32]);
        vault.write(&dir.join(PREFS_FILE), PREFS_LABEL, br#"{"never_freeze":["a.com"],"budget_mb":800,"deep_sleep":true}"#).unwrap();
        let old = UserPrefs::load(&vault, &dir).expect("an old prefs file still opens");
        assert_eq!(old.freeze_after_min, 10);
        let mut s = Settings::default();
        old.apply(&mut s);
        assert_eq!(s.freeze_after_ms, 600_000);
        // 끔(0)과 고른 값은 저장해 다시 읽어도 그대로다
        for min in [0, 1, 30] {
            UserPrefs { freeze_after_min: min, ..old.clone() }.save(&vault, &dir).unwrap();
            let again = UserPrefs::load(&vault, &dir).unwrap();
            assert_eq!(again.freeze_after_min, min);
            again.apply(&mut s);
            assert_eq!(s.freeze_after_ms, min * 60_000);
            assert_eq!(UserPrefs::of(&s).freeze_after_min, min);
        }
        // 설정 파일(`Settings`)에 이 필드가 없어도 10분이다
        let s: Settings = serde_json::from_str(r#"{ "budget_mb": 500 }"#).unwrap();
        assert_eq!(s.freeze_after_ms, 600_000);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 자동 보관은 기본이 꺼져 있다. 자동 보관이 30개 상한으로 늘 켜져 있던 판이 저장한 설정 파일(이 필드가 없다)도 끔으로 읽는다:
    /// 기존 사용자는 따로 켜지 않는 한 탭이 보관함으로 옮겨지지 않는다. 사용자가 켜서 저장한 값은 그대로 이어진다.
    #[test]
    fn auto_archive_is_off_by_default_and_for_prefs_saved_by_older_versions() {
        assert!(!Settings::default().auto_archive && !UserPrefs::default().auto_archive);
        let dir = crate::vault::tests::temp_dir("prefs-archive");
        let vault = Vault::with_key(&[3; 32]);
        // 옛 판이 저장한 파일: 보관 필드가 없다
        let old = br#"{"never_freeze":["a.com"],"budget_mb":800,"deep_sleep":true}"#;
        vault.write(&dir.join(PREFS_FILE), PREFS_LABEL, old).unwrap();
        let loaded = UserPrefs::load(&vault, &dir).expect("an old prefs file still opens");
        assert!(!loaded.auto_archive && loaded.max_tabs == 30, "{loaded:?}");
        let mut s = Settings::default();
        loaded.apply(&mut s);
        assert!(!s.auto_archive, "existing users stay off");
        // 켜서 저장하면 다음 실행에도 켜져 있다
        UserPrefs { auto_archive: true, max_tabs: 20, ..loaded }.save(&vault, &dir).unwrap();
        let again = UserPrefs::load(&vault, &dir).unwrap();
        let mut s2 = Settings::default();
        again.apply(&mut s2);
        assert_eq!((s2.auto_archive, s2.max_tabs), (true, 20));
        // 터무니없이 작은 값(0 등)은 하한으로 올려 적용한다
        UserPrefs { max_tabs: 0, ..again }.apply(&mut s2);
        assert_eq!(s2.max_tabs, MIN_ARCHIVE_TABS);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 강한 메모리 절약은 기본이 꺼져 있고(옛 설정 파일도 끔으로 읽는다), 저장하면 표지 파일이 따라와 다음 시작이 키체인 없이 읽는다.
    /// 켠 것을 끄면 표지가 지워진다. 키가 없어 디스크에 못 쓴 저장은 표지도 바꾸지 않는다.
    #[test]
    fn strong_memory_saving_is_off_by_default_and_its_marker_follows_saves() {
        assert!(!Settings::default().strong_memory_saving && !UserPrefs::default().strong_memory_saving);
        let dir = crate::vault::tests::temp_dir("prefs-strong");
        let vault = Vault::with_key(&[3; 32]);
        // 옛 판이 저장한 파일에는 이 필드가 없다
        vault.write(&dir.join(PREFS_FILE), PREFS_LABEL, br#"{"never_freeze":[],"budget_mb":500,"deep_sleep":true}"#).unwrap();
        let old = UserPrefs::load(&vault, &dir).expect("an old prefs file still opens");
        assert!(!old.strong_memory_saving);
        assert!(!strong_memory_marked(&dir), "no marker until it is turned on");
        // 켜서 저장: 설정에 반영되고, 다시 읽어도 켜져 있고, 표지가 생긴다
        let on = UserPrefs { strong_memory_saving: true, ..old };
        assert!(on.save(&vault, &dir).unwrap());
        assert!(strong_memory_marked(&dir));
        let mut s = Settings::default();
        UserPrefs::load(&vault, &dir).unwrap().apply(&mut s);
        assert!(s.strong_memory_saving && UserPrefs::of(&s).strong_memory_saving);
        // 끄면 표지도 사라진다
        UserPrefs { strong_memory_saving: false, ..on.clone() }.save(&vault, &dir).unwrap();
        assert!(!strong_memory_marked(&dir));
        // 금고가 없어 디스크에 쓰지 못한 저장은 표지를 건드리지 않는다
        let memory_only = Vault::memory_only();
        assert!(!on.save(&memory_only, &dir).unwrap());
        assert!(!strong_memory_marked(&dir));
        // 이미 없는 표지를 지우려 해도 오류가 아니다
        mark_strong_memory(&dir, false).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 계속 갱신되는 사이트의 자동 감지는 기본이 켜져 있고, 이 필드가 없는 옛 설정 파일도 켬으로 읽는다. 끄고 저장하면 다음 실행에도 꺼져 있고,
    /// 키 없이 바꾼 값을 저장된 값 위에 다시 얹을 때(`rebased`) 이 필드도 따라간다.
    #[test]
    fn live_app_detection_is_on_by_default_and_follows_saves() {
        assert!(Settings::default().detect_live_apps && UserPrefs::default().detect_live_apps);
        let dir = crate::vault::tests::temp_dir("prefs-live");
        let vault = Vault::with_key(&[3; 32]);
        vault.write(&dir.join(PREFS_FILE), PREFS_LABEL, br#"{"never_freeze":[],"budget_mb":500,"deep_sleep":true}"#).unwrap();
        let old = UserPrefs::load(&vault, &dir).expect("an old prefs file still opens");
        assert!(old.detect_live_apps, "older files keep detection on");
        let off = UserPrefs { detect_live_apps: false, ..old.clone() };
        assert!(off.save(&vault, &dir).unwrap());
        let mut s = Settings::default();
        UserPrefs::load(&vault, &dir).unwrap().apply(&mut s);
        assert!(!s.detect_live_apps && !UserPrefs::of(&s).detect_live_apps);
        // 저장된 값(켬) 위에 키 없이 끈 변경을 얹으면 끈 값이, 이 필드를 건드리지 않은 변경이면 저장된 값이 남는다
        assert!(!old.rebased(&old, &off).detect_live_apps);
        assert!(!off.rebased(&old, &UserPrefs { budget_mb: 800, ..old.clone() }).detect_live_apps);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 앱이 넣는 추가 문서 스크립트는 설정 파일에 실리지 않는다(앱이 매번 넣는다).
    #[test]
    fn page_scripts_are_not_serialized() {
        let s = Settings { page_scripts: vec!["(()=>{})()".into()], page_bindings: vec!["__trX".into()], ..Settings::default() };
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("page_scripts").is_none() && v.get("page_bindings").is_none());
        let back: Settings = serde_json::from_value(v).unwrap();
        assert!(back.page_scripts.is_empty() && back.page_bindings.is_empty());
    }

    #[test]
    fn prefs_files_changed_outside_the_app_are_ignored() {
        let dir = crate::vault::tests::temp_dir("prefs-tamper");
        let vault = Vault::with_key(&[3; 32]);
        let file = dir.join(PREFS_FILE);
        // 평문(앱 밖에서 쓴 파일)은 받아들이지 않는다
        std::fs::write(&file, r#"{"budget_mb":0,"never_freeze":[]}"#).unwrap();
        assert_eq!(UserPrefs::load(&vault, &dir), None);
        // 앱이 쓴 파일의 한 바이트를 바꾸면 열리지 않는다
        UserPrefs::default().save(&vault, &dir).unwrap();
        let mut bytes = std::fs::read(&file).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(UserPrefs::load(&vault, &dir), None);
        // 다른 키로 쓴 파일도 마찬가지
        UserPrefs::default().save(&Vault::with_key(&[4; 32]), &dir).unwrap();
        assert_eq!(UserPrefs::load(&vault, &dir), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_memory_only_vault_keeps_prefs_for_the_session_only() {
        let dir = crate::vault::tests::temp_dir("prefs-mem");
        let vault = Vault::memory_only();
        assert!(!UserPrefs::default().save(&vault, &dir).unwrap());
        assert!(!dir.join(PREFS_FILE).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn defaults_are_the_product_policy() {
        let s = Settings::default();
        assert_eq!((s.live_recent, s.grace_ms, s.max_tabs), (3, 10_000, 30));
        assert_eq!((s.budget_mb, s.budget_settle_ms, s.budget_low_pct), (500, 5_000, 85));
        assert_eq!((s.no_refreeze_ms, s.dwell_revive_ms, s.deep_freeze_ms), (300_000, 0, 300_000), "just looking at a copy must not revive it");
        assert!(s.revive_cover);
        assert_eq!(s.never_freeze, vec!["mail.google.com".to_string()]);
        assert!(s.auto && s.detect_live_apps);
        // 검증을 통과한 HTML 복사본이 동결 화면이 된다. 동결할 때 네트워크로 새로 받지는 않는다
        assert!(s.hybrid_copy && s.hybrid_copy_display && !s.hybrid_fetch_resources, "freezing never fetches from the network by default");
        // 복사본을 보기만 해서는 사이트에 요청을 보내지 않는다(데우기 끔)
        assert_eq!((s.keep_next_copies, s.prewarm_after_ms, s.prewarm_max_ms, s.wake_at_once), (4, 0, 60_000, true), "just looking at a copy must not send requests to the site");
        let old: Settings = serde_json::from_str(r#"{ "budget_mb": 500 }"#).unwrap();
        assert!(old.hybrid_copy && old.hybrid_copy_display && !old.hybrid_fetch_resources, "settings files written before these switches existed take the defaults");
        assert_eq!((old.keep_next_copies, old.prewarm_after_ms), (4, 0));
        // 지나간 글꼴을 쥐어 두는 메모리는 상한이 있다(옛 파일도 기본 상한)
        assert_eq!((s.hybrid_font_store_mb, old.hybrid_font_store_mb), (32, 32));
    }

    #[test]
    fn missing_fields_take_defaults_when_read() {
        // 설정 화면이 저장한 옛 파일(새 필드가 없음)도 읽혀야 한다
        let s: Settings = serde_json::from_str(r#"{ "budget_mb": 500, "live_recent": 2 }"#).unwrap();
        assert_eq!((s.budget_mb, s.live_recent, s.dwell_revive_ms), (500, 2, 0));
    }
}
