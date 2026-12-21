//! 복사본(또는 되살리는 동안 그 위를 덮은 덮개)에서 누른 링크를, 크롬이 진짜 페이지에서 그 링크를 눌렀을 때와 같은 모습으로 사이트에 보낸다.
//!
//! 왜: 복사본은 탭리플의 문서(`tabripple://frozen…`, 시험에서는 `http://tabripple.invalid/f/…`)라서 그 위의 링크가 브라우저에서 바로 이동하면
//! 사이트는 다른 사이트(`Sec-Fetch-Site: cross-site`)에서 Referer 없이(복사본은 `no-referrer`다), 연 쪽(`window.opener`) 없이 온 요청을 받는다.
//! 크롬에서 진짜 페이지의 같은 링크를 누르면 같은 사이트(`same-origin`·`same-site`)에서 그 페이지의 Referer 정책대로 Referer를 실어 오고,
//! `target=_blank rel=opener` 링크는 연 쪽을 가진다. 쇼핑·광고 이동 주소나 부정 이용 방지는 이 차이로 탭리플을 다르게 다룬다.
//! CDP `Page.navigate`에 Referer를 실어 보내도 브라우저가 시작한 이동이라 `Sec-Fetch-Site: none`이 되고(실측), `Target.createTarget`은 연 쪽을 줄 수 없다.
//!
//! 어떻게: 링크 눌림은 복사본에서 이동하지 않고(복사본 기록 `cover::copy_rec_script`가 막고 알린다) 탭을 되살린 뒤, 되살린 문서에서 같은 주소의 링크
//! (동결 때 적은 `target`·`rel`·`referrerpolicy`가 일치하는 것)를 사용자 활성화와 함께 누른다. 복사본에서 누른 링크는 누른 자리로 가린다: 복사본은 동결 때의 배치라
//! 그 자리를 품은 기록이 누른 링크다(같은 주소가 여럿이어도, `recorded_attrs`). 되살린 문서에서 같은 주소·속성의 링크가 여럿이면 어느 것이든 같은 곳으로 같은 모습으로
//! 가므로 동결 때 자리에 가장 가까운 것을 누른다(`find_link_js`). 링크 눌림은 말없이 버리지 않는다.
//! 그 문서가 이동을 시작하므로 Referer·Sec-Fetch-Site·Sec-Fetch-User·연 쪽, 링크의 `rel`·`referrerpolicy`·`target`과 문서의 Referer 정책은
//! 크로미움이 스스로 정한다. 수정 키(Cmd·Ctrl·Shift)와 가운데 단추도 그대로 실어 새 탭·새 창도 크롬과 같다. 링크는 주소와 그 속성으로만 찾고
//! 그 링크가 무엇을 하는지(이름)는 따지지 않는다. Alt(Option) 눌림(크롬은 내려받는다)은 가로채지 않는다: 스크립트가 보낸 눌림으로는 내려받지 않는다.
//!
//! 누른 것을 확인하지 못했으면 다시 누르지 않는다(처리기가 이미 돌았을 수 있다).
//! - 되살린 문서에 그 링크가 나타나면(파서가 그 링크까지 읽었다) 곧바로 누른다. 본문이 늦게 오는 페이지에서는 그만큼 늦게 간다: 사용자가 진짜 페이지에서
//!   누를 수 있는 때와 같고, 문서를 읽는 중에 다른 이동을 시작하면 그 문서의 읽기가 멈춰 링크가 내려받기·204일 때 페이지가 반쯤 읽힌 채 남는다.
//! - 끝내 그 링크가 없으면(또는 같은 주소의 링크가 속성이 달라 그 링크가 아니면, 찾은 뒤 누르기 전에 사라졌으면): 동결 때 `target`·`rel`·`referrerpolicy`를
//!   적어 둔 평범한 링크는 문서와 자원을 다 읽고 늦게 그리는 것(`LATE_RENDER`)까지 기다린 뒤 같은 링크를 그 문서에서 만들어 누른다(페이지의 링크가 먼저다:
//!   그것을 누르면 페이지의 눌림 처리기도 본다). 스크립트가 맡은 링크는 다 읽은 뒤 `SCRIPTED_WAIT`까지 그 링크를 기다리고(SPA 머리는 load 뒤에 메뉴를 그린다),
//!   그래도 없으면 그 주소로 만들어 누른다. 같은 문서 안의 조각 주소와 iframe 안의 링크는 만들어 누르지 않는다(아무 일도 없거나 탭을 옮긴다).
//!   그사이 사용자가 되살린 페이지를 직접 쓰면 그만둔다. 만든 링크는 문서에 붙이지 않는다: 페이지의 눌림 처리기는 거기에 없던 링크의 눌림을 보지 않는다.
//!   `rel`·`referrerpolicy`를 모르면 `rel=noreferrer`로 만든다(크롬이 보내지 않았을 Referer는 보내지 않는다).
//! - 양식 전송(POST) 결과의 복사본에서 다른 문서로 가는 평범한 http(s) 링크(속성을 다 적었고 스크립트·`download`·프레임·이름 붙은 `target`이 없다: `Press::direct_from_post_result`)는
//!   되살리지 않고 곧바로 그 주소로 간다(`link_elsewhere`, 같은 탭이면 결과 주소를 Referer로). 그 밖의 링크는 되살려서 누르고, 복사본에서도 못 누르면(`Copied::Cannot`)
//!   http(s) 링크는 버리지 않고 같은 길로 간다(`link_undeliverable`). 링크로 보낸 이동이 들어서기 전에는 오래 보기 되살림이 시작하지 않는다(`link_nav_pending`):
//!   되살림은 결과 주소를 GET으로 불러 보는 것이라 POST만 받는 사이트에서는 오류 화면이 비치고, 잘 열려도 링크가 있던 그 문서가 아니다.
//! - 되살리지 못했으면(눌러야만 여는 양식 전송 결과, 원래 주소가 204·다운로드로 답했다, 시간 안에 오지 않았다, 양식 결과의 GET이 오류여서 복사본으로
//!   돌아왔다) 예전처럼 복사본에서 그 링크로 간다.
//! - 되살리는 사이 탭이 다른 문서에 있으면(원래 주소가 로그인·정식 주소로 리다이렉트했다, 오류 화면, 다른 이동) 그 문서에서 누르지 않는다(그 문서의 Referer를
//!   실어 보내게 된다). 예전에 복사본에서 가던 것처럼 Referer와 연 쪽 없이 그 주소로 간다(`link_elsewhere`).
//! - 누르기는 그 문서 안에서 지금 문서가 링크가 있던 문서인지 다시 보고 누른다: 마지막으로 살핀 뒤에 다른 문서가 커밋됐으면 누르지 않고 다시 살핀다.
//! - 한 탭에서 되살리는 동안 여러 링크를 누르면 모두 줄 세워 누른 차례대로 한 번씩 누른다.
//! - 링크를 누른 뒤 사용자가 그 탭에서 스스로 이동하면(주소창·뒤로/앞으로·새로고침, 되살린 페이지에서 다른 것을 직접 누름) 그 탭에 여는 눌림은 버린다:
//!   사용자가 고른 페이지를 옛 링크로 덮어쓰지 않는다. 새 탭·새 창으로 여는 눌림은 사용자의 페이지를 바꾸지 않으므로 그대로 연다(크롬이었다면 누른 때 이미
//!   열렸다). 되살림의 이동과 그 리다이렉트(서버의 3xx, 페이지 스크립트·`<meta refresh>`의 이동), 우리가 누른 링크의 이동은 사용자의 이동이 아니다(`link_nav_started`).
//! - 메일·전화 링크(`mailto:`·`tel:`)와 HTML 복사본의 내려받기 링크(`download`), 문서 안 조각 링크(`#…`)는 예전처럼 복사본이 맡는다.
//!
//! 보이는 것: 되살리는 동안 덮개(`cover`, 복사본의 화면)가 되살린 페이지를 가리고 사용자의 입력을 막는다. 링크는 그 덮개 아래에서 누르고, 같은 탭으로 가면
//! 덮개는 목적지 문서가 들어설 때 옛 문서와 함께 사라진다: 사용자는 복사본 다음에 곧바로 목적지를 본다(다시 불러온 원래 페이지가 비치지 않는다. 사이트는 원래 문서를
//! 크롬에서 그 페이지를 열어 둔 것처럼 한 번 받는다). 새 탭·새 창으로 열었거나 이 탭이 옮겨 가지 않으면 되살린 페이지가 자리 잡을 때 덮개를 걷는다(`go_link`).
use crate::cdp::Event;
use crate::controller::Inner;
use crate::store::LinkRect;
use crate::{controls, frozen_url, page};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::Receiver;

/// 되살린 문서가 커밋되기를 기다리는 최대 시간. 넘기면 예전처럼 복사본에서 간다.
const COMMIT_WAIT: Duration = Duration::from_secs(15);
/// 문서를 다 읽은 뒤에도 평범한 링크가 없으면 스크립트가 늦게 그리는 것을 이만큼 더 기다린다(그 뒤에는 적은 속성으로 만들어 누른다).
const LATE_RENDER: Duration = Duration::from_millis(1500);
/// 스크립트가 맡은 링크(`data-action`, `role=menuitem` …)는 문서를 다 읽은 뒤 이만큼 기다린다: SPA는 load 뒤에 데이터를 받아 메뉴를 그리는데,
/// 보통 1~3초 안이다. 그래도 없으면 그 주소로 만들어 누른다(눌림을 버리지 않는다). 더 길면 사용자는 눌렀는데 아무 일도 없다고 느낀다.
const SCRIPTED_WAIT: Duration = Duration::from_secs(6);
/// 끝나지 않는 자원(오래 여는 연결 …) 때문에 `complete`에 닿지 않는 페이지: `interactive`에 이만큼 머물면 다 읽은 것으로 본다.
const STUCK_INTERACTIVE: Duration = Duration::from_secs(8);
/// 다 합쳐 이만큼 지나도 누르지 못했으면(양식 결과의 GET을 지켜보는 것이 끝나지 않는다 …) 더 기다리지 않고 예전처럼 간다.
const GIVE_UP: Duration = Duration::from_secs(35);
const POLL: Duration = Duration::from_millis(60);
/// 페이지가 요청한 이동(`Page.frameRequestedNavigation`)을 그 이동의 시작(`Page.frameStartedNavigating`)과 짝지어 보는 시간. 보통 수 밀리초 안에 온다.
const NAV_MATCH: Duration = Duration::from_secs(3);
/// 우리가 보낸 이동(눌러 준 링크·예전 방식의 이동)을 그 이동의 시작과 짝지어 보는 시간.
const OURS_TTL: Duration = Duration::from_secs(10);
/// 같은 탭으로 여는 링크를 누른 뒤 그 이동이 시작되기를 기다리는 시간. 시작되지 않으면(페이지가 막았다, 같은 문서 안의 일) 덮개를 놓는다.
const PRESS_NAV_START: Duration = Duration::from_millis(1500);
/// 새 탭·새 창으로 여는 링크를 누른 뒤 페이지의 처리기가 이 탭에서 이동을 시작하기를 기다리는 시간(대개 누른 그 처리기 안에서 곧바로 시작한다).
const NEW_TAB_NAV_START: Duration = Duration::from_millis(500);
/// 동결 때 적는 `target`·`rel`·`referrerpolicy` 값의 최대 글자 수(`layers`). 되살린 문서의 링크도 이만큼만 견준다.
const ATTR_MAX: usize = 100;

/// 복사본에서 누른 링크 하나.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LinkClick {
    /// 링크 주소(절대 주소).
    pub href: String,
    /// 누른 링크의 가운데(문서 좌표, CSS px).
    pub x: f64,
    pub y: f64,
    /// 수정 키(1 Shift, 2 Ctrl, 4 Alt, 8 Meta)와 단추(0 왼쪽, 1 가운데).
    pub m: u32,
    pub b: u32,
}

/// 되살린 페이지에서 누르려고 줄 선 링크 눌림 하나(`State::link_go`).
#[derive(Debug, Clone)]
pub(crate) struct Pending {
    /// 그 링크가 있던 문서(복사본의 원래 주소). 모르면 빈 글(예전처럼 복사본에서 간다).
    orig: String,
    /// 그 복사본(양식 전송 결과의 GET이 실패해 복사본으로 돌아오는지 본다).
    copy: Option<String>,
    press: Press,
    /// 줄 설 때 그 탭에서 사용자가 스스로 한 이동의 수(`Queue::user_navs`). 그 뒤에 늘었으면 사용자가 이 눌림 뒤에 이동한 것이다.
    navs: u64,
    /// 덮개를 이미 붙든 채 넘어왔다(`copy_link_held`): 누를 때 다시 붙들지 않고, 마칠 때 놓는다.
    held: bool,
}

/// 복사본이 링크 눌림을 보낼 수 없는 까닭(`Press::copy_arg`).
#[derive(Debug, PartialEq)]
enum Refusal {
    /// 눌렀던 복사본이 아니다(그 사이 다른 복사본으로 바뀌었다, 복사본이 아닌 주소): 낡은 눌림이라 다른 복사본에서 이어 가지 않고 버린다.
    Stale,
    /// 이 복사본이 보낼 수 없는 링크다(오류 안내 복사본에 감긴 스크립트 링크 …): 눌림은 버리지 않는다(`Copied::Cannot`).
    Wrapped,
}

/// 복사본에서 링크를 누른 결과(`Inner::link_from_copy`).
enum Copied {
    /// 눌렀다(결과를 모르면 다시 누르지 않는다).
    Done,
    /// 누르기 전에 다른 문서로 바뀐 것이 분명하다: 다시 살핀다.
    Moved,
    /// 이 복사본에서는 누를 수 없다.
    Cannot,
}

/// 한 탭에서 되살린 페이지에서 누르려고 줄 선 링크 눌림들과, 줄이 있는 동안 그 탭에서 일어난 이동(`State::link_go`). 맨 앞의 눌림은 누르는 중인 것이다.
#[derive(Debug, Default)]
pub(crate) struct Queue {
    items: VecDeque<Pending>,
    /// 줄이 선 뒤로 사용자가 스스로 한 이동(주소창·뒤로/앞으로·새로고침, 되살린 페이지에서 직접 누른 것)의 수와 마지막 것이 무엇이었는지(진단 로그).
    user_navs: u64,
    user_nav: &'static str,
    /// 페이지(렌더러)가 요청한 이동의 주소(조각을 뺀 것)와 때. 크로미움은 렌더러가 시작한 이동(스크립트·`<meta refresh>`·링크 누름·양식)에만
    /// `Page.frameRequestedNavigation`을 보내고, 주소창·뒤로/앞으로·새로고침처럼 브라우저가 시작한 이동에는 보내지 않는다(실측).
    requested: Vec<(String, Instant)>,
    /// 우리가 이 탭에서 보내는 이동(눌러 주는 링크의 주소, 조각을 뺀 것)과 때.
    ours: Vec<(String, Instant)>,
}

/// 되살린 문서에서 `near` 링크를 고를 때 동결 때 자리에서 이만큼(CSS px) 안의 것만 본다(`controls`의 배지 규칙과 같은 문턱).
const NEAR_PX: f64 = 24.0;

/// 눌러도 다른 문서로 가지 않는 링크인가: 같은 화면 안의 조각·빈 주소(`controls::same_page`) 또는 `javascript:`.
fn is_local(href: &str, doc: &str) -> bool {
    href.trim_start().to_ascii_lowercase().starts_with("javascript:") || controls::same_page(href, doc)
}

/// `href`가 `doc`과 같은 문서 안의 조각 주소인가(만들어 눌러도 페이지의 처리기 없이는 아무 일도 하지 않는다).
/// 해시 길(`#/orders/B`)은 다른 화면이라 조각 주소가 아니다(`controls::same_page`).
fn same_doc_fragment(href: &str, doc: &str) -> bool {
    url::Url::parse(href).is_ok_and(|u| u.fragment().is_some()) && controls::same_page(href, doc)
}

/// 이동을 견주는 열쇠: 조각을 뺀 주소. 조각만 다른 이동은 문서를 바꾸지 않는다.
fn nav_key(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) => {
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => url.split('#').next().unwrap_or(url).to_string(),
    }
}

/// `target` 값을 견주는 꼴(되살린 문서의 함수 `ntg`와 같은 규칙): 빈 값과 `_self`는 같은 것(빈 글)이고, `_blank`·`_parent`·`_top`은 크로미움처럼
/// ASCII 대소문자를 가리지 않는다. 이름 붙은 창은 그대로 둔다(대소문자를 가린다). 동결 때처럼 앞의 `ATTR_MAX` 글자만 본다.
fn norm_target(t: &str) -> String {
    let t: String = t.chars().take(ATTR_MAX).collect();
    match t.to_ascii_lowercase().as_str() {
        "" | "_self" => String::new(),
        k @ ("_blank" | "_parent" | "_top") => k.to_string(),
        _ => t,
    }
}

/// 되살린 문서에서 링크를 찾고 누르는 함수들에 주는 값.
#[derive(Debug, Clone, Serialize, PartialEq)]
struct Press {
    href: String,
    x: f64,
    y: f64,
    m: u32,
    b: u32,
    /// 동결 때 이 링크를 적어 두었다: 새 탭으로 여는 링크인지(`tg`) 안다. 속성을 적기 전의 옛 복사본도 안다.
    tgk: bool,
    /// 그 `target` 값까지 안다(`tg`가 `norm_target`한 값이다). 모르면(`target`을 적기 전의 복사본) 새 탭으로 여는지만 견준다.
    tgx: bool,
    /// 그 `rel`·`referrerpolicy`까지 안다(`Recorded`).
    known: bool,
    /// `_blank`이면 새 탭으로 여는 링크. `tgx`면 그 링크의 `target`(빈 글은 `_self`).
    tg: String,
    rel: String,
    rp: String,
    /// 동결 때 평범한 링크였다(스크립트가 맡은 표지가 없었다).
    plain: bool,
    /// Rectangle count of a single recorded anchor. Never relax live-page matching.
    #[serde(skip)]
    fragments: usize,
    /// iframe 안의 링크: 되살린 페이지에서 찾지 못하면 만들어 누르지 않는다(최상위 문서에서 만든 링크는 탭을 옮긴다).
    frame: bool,
    /// 그 프레임 문서의 주소(`LinkRect::fu`). 되살린 페이지에 그 주소의 프레임 문서가 하나뿐이면 프레임을 자리가 아니라 이것으로 가린다.
    fu: String,
    /// 다른 문서로 가지 않는 링크(같은 문서 안의 조각 `#`, 빈 주소, `javascript:`): 같은 주소의 링크가 줄마다 다른 일을 한다("더 보기" 메뉴).
    /// 되살린 페이지에서 동결 때 자리에서 `NEAR_PX` 안의 링크만 고른다(줄이 다시 정렬됐으면 가장 가까운 것이 다른 줄의 것이다).
    near: bool,
    /// 이 화면에서만 누른다(출처·경로·질의가 같고 조각이 `/`가 든 해시 길이면 그것도 같다: `controls::same_page`와 같은 규칙).
    /// 다른 화면이면 누르지 않고 `moved`를 돌려준다.
    doc: String,
}

impl Press {
    fn new(c: &LinkClick, rec: Option<Recorded>, doc: &str) -> Press {
        let tgk = rec.is_some();
        let r = rec.unwrap_or_default();
        Press { href: c.href.clone(), x: c.x, y: c.y, m: c.m, b: c.b, tgk, tgx: r.tgx, known: r.rel.is_some(), tg: r.tg, rel: r.rel.unwrap_or_default(), rp: r.rp, plain: r.plain, fragments: r.fragments, frame: r.frame, fu: r.fu, near: is_local(&c.href, doc), doc: doc.into() }
    }

    /// 복사본 `doc`에서 그 링크를 누를 때: 복사본의 앵커는 Referer를 보내지 않게 고쳐 둔 것이라 동결 때 적은 속성으로 고르지 않는다.
    /// 앵커가 없으면 Referer를 보내지 않는 링크(새 탭 링크였으면 새 탭으로)를 만들어 누른다.
    fn on_copy(&self, doc: &str) -> Press {
        Press { tgk: false, tgx: false, known: false, doc: doc.into(), ..self.clone() }
    }

    fn copy_arg(&self, base: &str, copy: Option<&str>, at: &str) -> Result<Value, Refusal> {
        let page = frozen_url::parse(base, at).ok_or(Refusal::Stale)?;
        if Some(page.id.as_str()) != copy || !page.rest.is_empty() || page.lazy { return Err(Refusal::Stale); }
        let mut arg = serde_json::to_value(self.on_copy(at)).map_err(|_| Refusal::Stale)?;
        // A failed GET always returns to the image renderer, never the site's HTML.
        if page.post && page.note && self.fragments > 1 {
            if !self.known || !self.tgx || !self.plain { return Err(Refusal::Wrapped); }
            arg["wrapped"] = json!(self.fragments);
            if self.tg != "_blank" { arg["tg"] = json!(""); }
        }
        Ok(arg)
    }

    /// 양식 전송(POST) 결과의 복사본(원래 주소 `orig`)에서 되살리지 않고 곧바로 그 주소로 가도 되는 링크인가.
    /// 눌러 이동만 하는 것이 확실한 링크만이다: 동결 때 속성을 다 적었고(`known`·`tgx`) 스크립트가 맡은 표지·`download`가 없고(`plain`),
    /// 프레임 안의 링크가 아니고, `target`이 이 탭이나 새 탭이다(이름 붙은 프레임·창으로 가는 링크는 그 이름의 창을 되살린 페이지에서만 안다).
    /// 그리고 다른 문서로 간다(조각만 다른 `#/b` 해시 길은 같은 문서라 GET으로 불러 봐야 결과 문서가 아니다). 그 밖의 링크는 예전 길(되살려서 누른다)로 간다.
    /// 문서의 `<base target>`은 적어 두지 않아 모른다.
    fn direct_from_post_result(&self, orig: &str) -> bool {
        self.known && self.plain && self.leaves_for_address(orig)
    }

    /// 주소로 곧바로 가도 같은 곳에 닿는 링크인가(`direct_from_post_result`에서 `known`·`plain`을 뺀 나머지): http(s) 주소, 속성 기록(`tgx`),
    /// 프레임 밖, 이 탭이나 새 탭으로 가는 `target`, `orig`와 다른 문서. 스크립트가 맡았어도 못 누르는 링크의 마지막 길(`link_undeliverable`)이 이것으로 거른다.
    fn leaves_for_address(&self, orig: &str) -> bool {
        crate::util::is_http(&self.href)
            && self.tgx
            && !self.frame
            && matches!(self.tg.as_str(), "" | "_blank" | "_parent" | "_top")
            && nav_key(&self.href) != nav_key(orig)
    }

    /// 그 링크를 눌렀을 때 크로미움이 Referer를 줄이는 정책(CDP `Page.ReferrerPolicy`): `rel=noreferrer`면 보내지 않고, 링크의 `referrerpolicy`, 없으면 기본값.
    /// 문서의 정책(`<meta name=referrer>`·응답 머리)은 동결 때 적지 않아 기본값으로 본다.
    fn referrer_policy(&self) -> &'static str {
        if self.rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("noreferrer")) {
            return "noReferrer";
        }
        match self.rp.trim().to_ascii_lowercase().as_str() {
            "no-referrer" => "noReferrer",
            "no-referrer-when-downgrade" => "noReferrerWhenDowngrade",
            "origin" => "origin",
            "origin-when-cross-origin" => "originWhenCrossOrigin",
            "same-origin" => "sameOrigin",
            "strict-origin" => "strictOrigin",
            "unsafe-url" => "unsafeUrl",
            _ => "strictOriginWhenCrossOrigin",
        }
    }

    /// 이 탭이 아닌 새 탭·새 창으로 여는 눌림인가(`open_how`): 사용자가 그 탭에서 스스로 이동한 뒤에도 사용자의 페이지를 바꾸지 않는다.
    fn opens_elsewhere(&self) -> bool {
        open_how(self.m, self.b, &self.tg).0
    }
}

/// 누른 링크가 동결 때 어떤 링크였는지.
#[derive(Debug, Clone, Default, PartialEq)]
struct Recorded {
    /// `_blank`이면 새 탭으로 여는 링크. `tgx`면 그 링크의 `target`(`norm_target`).
    tg: String,
    /// `target` 값을 적어 두었다. 옛 복사본은 새 탭으로 여는지만 안다.
    tgx: bool,
    /// 그 `rel`. 속성을 적기 전의 옛 복사본이면 None(그때는 `rel`·`referrerpolicy`를 모른다).
    rel: Option<String>,
    rp: String,
    plain: bool,
    fragments: usize,
    /// 같은 출처의 iframe 안 링크였다(`LinkRect::frame`).
    frame: bool,
    fu: String,
}

/// 복사본에서 누른 링크가 동결 때 적은 링크 가운데 어느 것인지: 복사본은 동결 때의 배치를 그대로 보이고 기록도 그 배치에서 적었으므로
/// 누른 자리(`x`·`y`, 문서 좌표)를 품은 기록(없으면 가장 가까운 것)이 누른 링크다. 같은 주소가 여럿이어도 모호하지 않다.
/// 기록은 앵커 하나마다 속성을 다 적은 첫 사각형과 그 뒤의 이어진 사각형(`target`만 적는다)이다: 이어진 사각형은 그 앞의 같은 주소·`target`의 첫 사각형에 딸린다.
/// 속성을 적기 전의 옛 기록(`target`도 없다)은 사각형마다 따로다.
fn recorded_attrs(links: &[LinkRect], href: &str, x: f64, y: f64) -> Option<Recorded> {
    let norm = |s: &str| url::Url::parse(s).map(|u| u.to_string()).unwrap_or_else(|_| s.to_string());
    let want = norm(href);
    // 앵커마다 (첫 사각형, 사각형들)
    let mut nodes: Vec<(&LinkRect, Vec<&LinkRect>)> = Vec::new();
    for l in links.iter().filter(|l| norm(&l.href) == want) {
        let cont = l.target.is_some() && l.rel.is_none() && l.rp.is_none();
        match nodes.last_mut() {
            Some((head, parts)) if cont && head.rel.is_some() && head.target == l.target => parts.push(l),
            _ => nodes.push((l, vec![l])),
        }
    }
    let gap = |l: &LinkRect| (l.x - x).max(x - (l.x + l.w)).max(0.0).hypot((l.y - y).max(y - (l.y + l.h)).max(0.0));
    let (head, parts) = nodes.iter().min_by(|a, b| {
        let d = |n: &(&LinkRect, Vec<&LinkRect>)| n.1.iter().map(|l| gap(l)).fold(f64::INFINITY, f64::min);
        d(a).total_cmp(&d(b))
    })?;
    let (tg, tgx) = match &head.target {
        Some(t) => (norm_target(t), true),
        None => (if head.new_tab { "_blank".into() } else { String::new() }, false),
    };
    // 이어진 사각형만 남은 것(첫 사각형이 잘렸다)은 `rel`·`referrerpolicy`를 모른다
    Some(Recorded { tg, tgx, rel: head.rel.clone(), rp: head.rp.clone().unwrap_or_default(), plain: parts.iter().all(|l| l.plain), fragments: parts.len(), frame: head.frame, fu: head.fu.clone() })
}

/// 덮개 위에서 누른 링크 `c`가 이 탭이 아닌 새 탭·새 창으로 여는 눌림인가(동결 때 적은 `links`의 `target`과 수정 키·단추로 가린다: `Press::opens_elsewhere`와 같다).
pub(crate) fn opens_elsewhere(links: &[LinkRect], c: &LinkClick) -> bool {
    let tg = recorded_attrs(links, &c.href, c.x, c.y).map(|r| r.tg).unwrap_or_default();
    open_how(c.m, c.b, &tg).0
}

/// 예전 방식(`link_elsewhere`)으로 갈 때 어디에 여는가: (새 탭인가, 뒤에 여는가, 새 창인가). 크롬의 링크 눌림과 같다:
/// 가운데 단추·Cmd(Ctrl)는 뒤의 새 탭(Shift를 더하면 앞의 새 탭), Shift만이면 새 창, `target=_blank`는 앞의 새 탭, 그 밖에는 이 탭.
fn open_how(m: u32, b: u32, tg: &str) -> (bool, bool, bool) {
    let shift = m & 1 != 0;
    if b == 1 || m & (2 | 8) != 0 {
        (true, !shift, false)
    } else if shift {
        (true, false, true)
    } else {
        (tg == "_blank", false, false)
    }
}

// 되살린 문서의 링크(`a[href]`·`area[href]`)를 모두: 열린 그림자 루트와 같은 출처의 iframe 문서 안까지. 찾기와 누르기가 같은 것을 센다.
// `gap(a, x, y)`: 그 링크의 사각형(줄마다, 맵 영역은 그 그림 위의 영역)에서 최상위 문서 좌표 (x, y)까지의 거리(그려지지 않았으면 Infinity)
macro_rules! anchor_tree_js {
    () => {
        r#"
  function* anchors() {
    const roots = [document];
    for (let i = 0; i < roots.length; i++) for (const node of roots[i].querySelectorAll('*')) {
      if (node.shadowRoot) roots.push(node.shadowRoot);
      if (node.localName === 'iframe' || node.localName === 'frame') { let d = null; try { d = node.contentDocument; } catch (e) {} if (d && d.documentElement) roots.push(d); }
      if ((node.localName === 'a' || node.localName === 'area') && node.hasAttribute('href')) yield node;
    }
  }
  const frameOff = (n) => {
    let x = 0, y = 0;
    for (let w = n.ownerDocument.defaultView; w && w !== window; ) {
      let f = null;
      try { f = w.frameElement; } catch (e) {}
      if (!f) break;
      const r = f.getBoundingClientRect();
      x += r.left + f.clientLeft; y += r.top + f.clientTop;
      w = f.ownerDocument.defaultView;
    }
    return [x, y];
  };
  const rectsOf = (a) => {
    if (a.localName !== 'area') return [...a.getClientRects()].filter((r) => r.width > 0 && r.height > 0);
    const map = a.closest('map');
    const name = map && (map.getAttribute('name') || map.id);
    if (!name) return [];
    const c = (a.getAttribute('coords') || '').split(/[\s,]+/).filter(Boolean).map(Number);
    const shape = (a.getAttribute('shape') || 'rect').toLowerCase();
    const out = [];
    for (const img of a.ownerDocument.querySelectorAll('img[usemap]')) {
      if (img.getAttribute('usemap') !== '#' + name) continue;
      const r = img.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) continue;
      let b;
      if (shape === 'circle' || shape === 'circ') b = [c[0] - c[2], c[1] - c[2], c[0] + c[2], c[1] + c[2]];
      else if (shape === 'poly' || shape === 'polygon') { const xs = c.filter((_, i) => i % 2 === 0), ys = c.filter((_, i) => i % 2 === 1); b = [Math.min(...xs), Math.min(...ys), Math.max(...xs), Math.max(...ys)]; }
      else if (shape === 'default') b = [0, 0, r.width, r.height];
      else b = [c[0], c[1], c[2], c[3]];
      if (b.some((v) => !isFinite(v)) || b[2] <= b[0] || b[3] <= b[1]) continue;
      out.push(new DOMRect(r.left + b[0], r.top + b[1], b[2] - b[0], b[3] - b[1]));
    }
    return out;
  };
  const NEAR = 24;
  const gap = (a, x, y) => {
    const [ox, oy] = frameOff(a);
    const px = x - scrollX - ox, py = y - scrollY - oy;
    let d = Infinity;
    for (const r of rectsOf(a)) d = Math.min(d, Math.hypot(Math.max(r.left - px, px - r.right, 0), Math.max(r.top - py, py - r.bottom, 0)));
    return d;
  };"#
    };
}

/// 되살린 문서에서 누른 링크와 같은 것을 고른다. 같은 주소이고 동결 때 적은 속성(`target`, `rel`의 noreferrer·noopener·opener, `referrerpolicy`)이 같은 링크는
/// 같은 곳으로 같은 모습으로 가므로 어느 것을 눌러도 같다: 그중 동결 때 자리(`o.x`·`o.y`, 스크롤은 되살릴 때 되돌린다)에 가장 가까운 것을 누른다.
/// 그려지지 않은 링크(접힌 모바일 메뉴 …)는 그려진 것이 없을 때만 고른다. 속성이 다른 링크는 같은 주소여도 그 링크가 아니다(`unlike`):
/// 크롬이 보내지 않았을 Referer·연 쪽을 보내거나 다른 곳에 연다. 속성을 모르는 옛 기록이면 후보끼리 속성이 같을 때만 가장 가까운 것을, 다르면 그 자리를 품은 것이
/// 하나일 때만 그것을 누르고 아니면 모호하다(`ambiguous`). `target`은 `norm_target`과 같은 꼴로 견준다(빈 값과 `_self`는 같다).
macro_rules! find_link_js {
    () => {
        r#"
  let want = o.href;
  try { want = new URL(o.href).href; } catch (e) {}
  const toks = (v) => [...new Set((v || '').toLowerCase().split(/\s+/).filter((t) => t === 'noreferrer' || t === 'noopener' || t === 'opener'))].sort().join(' ');
  const ntg = (v) => {
    v = [...(v || '')].slice(0, 100).join('');
    const k = v.replace(/[A-Z]/g, (c) => c.toLowerCase());
    return k === '' || k === '_self' ? '' : k === '_blank' || k === '_parent' || k === '_top' ? k : v;
  };
  const agrees = (a) => (!o.tgk || (o.tgx ? ntg(a.getAttribute('target')) === o.tg : (ntg(a.getAttribute('target')) === '_blank') === (o.tg === '_blank')))
    && (!o.known || (toks(a.getAttribute('rel')) === toks(o.rel) && (a.getAttribute('referrerpolicy') || '').trim().toLowerCase() === (o.rp || '').trim().toLowerCase()));
  const attrKey = (a) => ntg(a.getAttribute('target')) + '|' + toks(a.getAttribute('rel')) + '|' + (a.getAttribute('referrerpolicy') || '').trim().toLowerCase();
  const shown = (a) => (a.localName === 'area' || typeof a.checkVisibility !== 'function' || a.checkVisibility({ opacityProperty: true, visibilityProperty: true })) && rectsOf(a).length > 0;
  // 프레임 안에서 눌렀던 링크는 그 프레임의 문서 안 링크만 본다: 같은 주소의 바깥 문서 링크를 누르면 프레임이 아니라 탭이 옮겨 간다.
  // 그 프레임은 동결 때 누른 자리(`o.x`·`o.y`)를 품은 프레임이다
  // 그 프레임 문서의 주소(`o.fu`)를 가진 프레임 문서가 하나뿐이면 그 프레임이다(프레임 위에 줄이 끼어 자리가 밀려도): 여럿이거나 없으면 자리로 가린다
  let sameUrl = 0;
  if (o.fu) {
    const roots = [document];
    for (let i = 0; i < roots.length; i++) for (const node of roots[i].querySelectorAll('*')) {
      if (node.shadowRoot) roots.push(node.shadowRoot);
      if (node.localName === 'iframe' || node.localName === 'frame') { let d = null; try { d = node.contentDocument; } catch (e) {} if (d && d.documentElement) { roots.push(d); if (d.URL === o.fu) sameUrl++; } }
    }
  }
  const inRecordedFrame = (a) => {
    if (a.ownerDocument === document) return false;
    if (sameUrl === 1) return a.ownerDocument.URL === o.fu;
    const [ox, oy] = frameOff(a), w = a.ownerDocument.defaultView;
    const px = o.x - scrollX - ox, py = o.y - scrollY - oy;
    return !!w && px >= -2 && py >= -2 && px <= w.innerWidth + 2 && py <= w.innerHeight + 2;
  };
  let el = null, ambiguous = false, unlike = 0, fragments = 0;
  const seen = [], unseen = [];
  for (const a of anchors()) {
    if (a.href !== want) continue;
    if (o.frame && !inRecordedFrame(a)) continue;
    // A held image draws one .l per rectangle. Verify every fragment, then
    // leave el null to dispatch once on a detached no-referrer anchor.
    if (o.wrapped) {
      const blank = o.tg === '_blank';
      if (!a.matches('#p a.l') || ntg(a.getAttribute('target')) !== (blank ? '_blank' : '') ||
          a.getAttribute('rel') !== (blank ? 'noopener noreferrer' : 'noreferrer')) { ambiguous = true; break; }
      fragments++;
      continue;
    }
    if (!agrees(a)) { unlike++; continue; }
    (shown(a) ? seen : unseen).push(a);
  }
  let pool = seen.length ? seen : unseen;
  let far = false;
  const d = new Map();
  if (!o.wrapped && pool.length) {
    for (const a of pool) d.set(a, gap(a, o.x, o.y));
    pool.sort((p, q) => d.get(p) - d.get(q));
    if (o.near) { pool = pool.filter((a) => d.get(a) <= NEAR); far = pool.length === 0; }
  }
  if (!o.wrapped && pool.length) {
    if ((o.known && o.tgx) || pool.every((a) => attrKey(a) === attrKey(pool[0]))) el = pool[0];
    else { const at = pool.filter((a) => d.get(a) <= 2); if (at.length === 1) el = at[0]; else ambiguous = true; }
  }
  if (o.wrapped && fragments !== o.wrapped) ambiguous = true;"#
    };
}

/// 되살린 문서가 어디까지 왔는가: 지금 주소, 읽기 상태, 그 링크가 있는가, 같은 주소지만 속성이 다른 링크 수.
const LINK_PROBE: &str = concat!(
    "((o) => { if (document.readyState === 'loading') return { at: location.href, ready: 'loading' };",
    anchor_tree_js!(), find_link_js!(),
    "\n  return { at: location.href, ready: document.readyState, found: !!el, ambiguous, unlike, far };\n})"
);

/// 그 링크를 누른다(사용자 활성화와 함께 부른다: `page::call_top_as_user`). 지금 화면이 `o.doc`이 아니면 누르지 않고 `moved`를 돌려준다
/// (마지막으로 살핀 뒤에 리다이렉트·다른 이동이 커밋됐거나 해시 길이 바뀌었다(`#/orders/A` → `#/orders/B`): 그 화면에서 누르면 그 화면의 Referer로 가거나
/// 다른 화면의 링크를 누른다). 화면은 `controls::same_page`와 같은 규칙으로 견준다: `/`가 든 조각은 화면의 일부이고 평범한 조각(`#top`)은 보지 않는다.
/// 크롬이 사용자의 눌림에 보내는 차례대로 `mousedown`·`mouseup`·`click`을 그 링크에 보낸다. 수정 키가 실린 `click`은 크롬과 같이 새 탭·새 창으로 연다.
/// 가운데 단추는 크롬처럼 `mousedown`·`mouseup`·`auxclick`만 그 링크에 보내고(페이지의 `click` 처리기는 불리지 않는다), 페이지가 `auxclick`을 막지 않았으면
/// 그 링크와 같은 링크(주소·`target`·`rel`·`referrerpolicy`·`ping`)를 문서에 붙이지 않고 만들어 가운데 단추 `click`으로 연다: 크로미움은 스크립트가 보낸
/// `auxclick`으로는 링크를 열지 않는다. 문서에 붙이지 않은 링크의 눌림은 그 링크에만 가므로 페이지의 처리기는 보지 않고, 이동은 그 문서에서 시작한다
/// (Referer·연 쪽은 그 문서에서 누른 것과 같다).
/// 링크가 없으면(속성이 같은 링크가 없다, 찾은 뒤 사라졌다) 동결 때 적은 속성으로 같은 링크를 문서에 붙이지 않고 만들어 누른다.
/// 돌려주는 값: `live`(그 문서의 링크를 눌렀다), `live-prevented`(가운데 단추: 페이지가 `auxclick`을 막아 열지 않았다), `made`(만들어 눌렀다), `moved`.
const LINK_CLICK: &str = concat!(
    "((o) => {",
    deep_js!(),
    r#"
  const route = (u) => (u.hash.includes('/') ? u.hash : '');
  const samePage = (x, y) => {
    try { const a = new URL(x), b = new URL(y); return a.origin === b.origin && a.pathname === b.pathname && a.search === b.search && route(a) === route(b); } catch (e) { return false; }
  };
  if (o.doc && !samePage(location.href, o.doc)) return 'moved';"#,
    anchor_tree_js!(), find_link_js!(),
    r#"
  if (ambiguous || document.readyState === 'loading' || (!el && ((!o.plain && !o.force) || o.frame)) || far) return 'unconfirmed';
  const r = el ? el.getBoundingClientRect() : null;
  const init = (buttons) => ({ bubbles: true, cancelable: true, composed: true, view: window, detail: 1, button: o.b, buttons,
    clientX: r ? r.left + r.width / 2 : 0, clientY: r ? r.top + r.height / 2 : 0,
    shiftKey: !!(o.m & 1), ctrlKey: !!(o.m & 2), altKey: !!(o.m & 4), metaKey: !!(o.m & 8) });
  const loose = (src) => {
    const a = document.createElement('a');
    if (src) {
      a.href = src.href;
      for (const n of ['target', 'rel', 'referrerpolicy', 'ping']) { const v = src.getAttribute(n); if (v !== null) a.setAttribute(n, v); }
    } else {
      a.href = want;
      if (o.tg) a.target = o.tg;
      a.rel = o.known ? o.rel : 'noreferrer';
      if (o.known && o.rp) a.setAttribute('referrerpolicy', o.rp);
    }
    return a;
  };
  if (!el) {
    loose(null).dispatchEvent(new MouseEvent('click', init(0)));
    return 'made';
  }
  // 뒤의 새 탭으로 여는 눌림(가운데 단추, Cmd·Ctrl): 크로미움은 스크립트가 보낸 눌림으로는 새 탭을 뒤에 열지 않는다(앞으로 연다).
  // 그 링크가 화면에서 그 자리의 맨 위에 보이면 그 자리를 알려 컨트롤러가 진짜 눌림을 보낸다(`trusted_press`): 크롬의 눌림과 같다
  if (o.trusted && el.ownerDocument === document) {
    const q = [...el.getClientRects()].find((q) => q.width > 0 && q.height > 0);
    if (q) {
      const x = q.left + Math.min(q.width / 2, 40), y = q.top + q.height / 2;
      const s = globalThis.__trCover, on = !!(s && s.see && s.see(true));
      let t = null;
      try { if (x >= 1 && y >= 1 && x < innerWidth - 1 && y < innerHeight - 1) t = deepAt(x, y); } finally { if (on) s.see(false); }
      if (t && holds(el, t)) {
        globalThis.__trAux = null;
        if (o.b === 1) addEventListener('auxclick', (e) => { if (e.isTrusted) globalThis.__trAux = e.defaultPrevented; }, { once: true });
        globalThis.__trPressEl = el;
        return { at: [x, y] };
      }
    }
  }
  el.dispatchEvent(new MouseEvent('mousedown', init(o.b === 1 ? 4 : 1)));
  el.dispatchEvent(new MouseEvent('mouseup', init(0)));
  if (o.b === 1) {
    if (!el.dispatchEvent(new MouseEvent('auxclick', init(0)))) return 'live-prevented';
    loose(el).dispatchEvent(new MouseEvent('click', init(0)));
    return 'live';
  }
  el.dispatchEvent(new MouseEvent('click', init(0)));
  return 'live';
})"#
);

/// 덮개가 진짜 마우스 눌림을 막지 않고 눌림 판정에서 비켜서게 하거나(`on`) 되돌린다(`cover::cover_script`의 `st.pass`·`st.see`). 덮개가 없으면 할 일이 없다.
pub(crate) const POINTER_PASS: &str = "((on) => { const s = globalThis.__trCover; if (s && s.live) { s.pass = !!on; if (s.see) s.see(!!on); } return true; })";

/// 진짜 마우스를 그 자리(`x`, `y`)로 옮긴 뒤에도 눌릴 요소(`__trPressEl`: 누르려고 맨 위에 보이는 것을 확인한 링크·iframe)가 그 자리의 맨 위인가.
/// 마우스를 올리면 열리는 메뉴·겹침 판이 그 자리를 덮어 눌림이 다른 요소로 가는 것을 막는다. 덮개는 이미 비켜서 있다(`POINTER_PASS`): 여기서 다시 켜고 끄지 않는다.
pub(crate) const PRESS_STILL: &str = concat!(
    "((x, y) => {",
    deep_js!(),
    r#"
  const el = globalThis.__trPressEl;
  globalThis.__trPressEl = null;
  if (!el || !el.isConnected) return false;
  const t = deepAt(x, y);
  return !!t && holds(el, t);
})"#
);

impl Inner {
    /// 진짜 마우스를 `(x, y)`로 옮긴 뒤 눌러도 되는지(`PRESS_STILL`). 아니면 까닭을 적는다.
    pub(crate) async fn press_still(&self, tab: &str, session: &str, x: f64, y: f64, what: &str) -> bool {
        let r = page::call_top(&self.cdp, session, tab, PRESS_STILL, &[json!(x), json!(y)]).await;
        let still = r.ok().and_then(|v| v.as_bool()) == Some(true);
        if !still {
            crate::trace::log(format!("{tab}: {what} not pressed: after the mouse moved there another element was on top of the spot"));
        }
        still
    }

    /// 복사본(또는 그 위의 덮개)에서 링크를 눌렀다: 탭을 되살려 되살린 문서에서 그 링크를 누른다(모듈 설명). 바로 돌아온다.
    /// 그 탭에서 앞서 누른 링크를 아직 누르는 중이면 그 뒤에 줄 선다(누른 차례대로 한 번씩 누른다).
    pub(crate) fn copy_link(self: &Arc<Self>, tab: &str, click: LinkClick) {
        self.queue_link(tab, click, false);
    }

    /// `copy_link`와 같되 덮개를 이미 붙든 채(`Cover::hold`를 하나 올려 두고) 넘긴다: 덮개 아래에서 앞의 눌림을 다시 누르는 동안 덮개 위에서 누른 링크(`cover::finish_cover`).
    /// 누르는 쪽은 다시 붙들지 않고 마칠 때 놓는다(`go_link`).
    pub(crate) fn copy_link_held(self: &Arc<Self>, tab: &str, click: LinkClick) {
        self.queue_link(tab, click, true);
    }

    fn queue_link(self: &Arc<Self>, tab: &str, click: LinkClick, held: bool) {
        // 원래 주소와 복사본: 덮개 칸이 있으면 그것(되살린 뒤 덮개 위의 눌림이면 탭의 동결 상태도 복사본도 이미 없다: 링크 속성은 덮개 칸에 둔 것을 본다),
        // 없으면 탭의 동결 상태
        let (orig, copy, links) = {
            let st = self.st.lock().unwrap();
            match st.cover.get(tab) {
                Some(c) => (Some(c.orig.clone()), Some(c.copy.clone()), Some(c.links.clone()).filter(|l| !l.is_empty())),
                None => (None, st.frozen.get(tab).filter(|f| !f.lazy).map(|f| f.copy.clone()), None),
            }
        };
        let orig = orig.filter(|o| !o.is_empty()).or_else(|| copy.as_ref().and_then(|c| self.store.meta(c)).map(|m| m.url)).unwrap_or_default();
        let links = links.or_else(|| copy.as_ref().and_then(|c| self.store.layers(c)).map(|l| l.links));
        let rec = links.and_then(|l| recorded_attrs(&l, &click.href, click.x, click.y));
        let press = Press::new(&click, rec, &orig);
        let (start, waiting) = {
            let mut st = self.st.lock().unwrap();
            let start = !st.link_go.contains_key(tab);
            let q = st.link_go.entry(tab.to_string()).or_default();
            let navs = q.user_navs;
            q.items.push_back(Pending { orig, copy, press, navs, held });
            (start, q.items.len() - 1)
        };
        if !start {
            crate::trace::log(format!("link {tab}: queued behind an earlier link click ({waiting} waiting)"));
            return;
        }
        let (me, tab) = (self.clone(), tab.to_string());
        tokio::spawn(async move {
            loop {
                // 맨 앞의 눌림을 누르는 동안 줄에 둔다: 그 눌림이 되살리는 주소로 가는 이동을 사용자의 이동과 가른다(`link_nav_started`)
                let next = {
                    let mut st = me.st.lock().unwrap();
                    // 탭이 닫혔다(`events`가 항목을 지웠다)
                    let Some(q) = st.link_go.get_mut(&tab) else { break };
                    match q.items.front() {
                        Some(p) => p.clone(),
                        None => {
                            st.link_go.remove(&tab);
                            break;
                        }
                    }
                };
                me.go_link(&tab, next).await;
                if let Some(q) = me.st.lock().unwrap().link_go.get_mut(&tab) {
                    q.items.pop_front();
                }
            }
        });
    }

    /// 그 탭이 아직 있다(닫히면 `events`가 줄을 지운다).
    fn link_alive(&self, tab: &str) -> bool {
        self.st.lock().unwrap().link_go.contains_key(tab)
    }

    /// 줄 설 때(`navs`) 뒤로 사용자가 그 탭에서 스스로 이동했으면 그 이동이 무엇이었는지.
    fn user_moved(&self, tab: &str, navs: u64) -> Option<&'static str> {
        self.st.lock().unwrap().link_go.get(tab).filter(|q| q.user_navs > navs).map(|q| q.user_nav)
    }

    /// 우리가 곧 이 탭을 `href`로 보낸다(그 링크를 누른다, 예전 방식으로 간다): 그 이동은 사용자의 이동이 아니다.
    fn link_ours(&self, tab: &str, href: &str) {
        let mut st = self.st.lock().unwrap();
        st.link_sent.insert(tab.to_string(), Instant::now());
        if let Some(q) = st.link_go.get_mut(tab) {
            let now = Instant::now();
            q.ours.retain(|(_, t)| now.duration_since(*t) < OURS_TTL);
            q.ours.push((nav_key(href), now));
        }
    }

    /// 줄 선 눌림이 있는 탭의 주 프레임에서 페이지(렌더러)가 이 탭에 여는 이동을 요청했다(`Page.frameRequestedNavigation`, `currentTab`).
    pub(crate) fn link_nav_requested(&self, tab: &str, url: &str) {
        if let Some(q) = self.st.lock().unwrap().link_go.get_mut(tab) {
            let now = Instant::now();
            q.requested.retain(|(_, t)| now.duration_since(*t) < NAV_MATCH);
            q.requested.push((nav_key(url), now));
        }
    }

    /// 줄 선 눌림이 있는 탭의 주 프레임에서 이동이 시작됐다(`Page.frameStartedNavigating`, 브라우저가 모든 이동에 보낸다).
    /// 사용자의 이동이 아닌 것: 페이지가 요청한 이동(되살림의 `location.replace`, 그 문서의 스크립트·`<meta refresh>` 리다이렉트, 우리가 누른 링크),
    /// 우리가 보낸 이동(`link_ours`), 줄 선 눌림이 되살리는 주소로 가는 새 이동(요청 알림보다 먼저 줄이 선 되살림), 컨트롤러가 복사본으로 되돌리는 이동.
    /// 서버의 리다이렉트는 같은 이동이라 새로 시작되지 않는다. 그 밖에 브라우저가 시작한 이동(주소창·북마크, 뒤로/앞으로, 새로고침)은 사용자의 이동이다.
    pub(crate) fn link_nav_started(&self, tab: &str, url: &str, kind: &str) {
        let user = match kind {
            "differentDocument" => "a navigation from the browser (address bar, bookmark …)",
            "reload" | "reloadBypassingCache" => "a reload",
            "historyDifferentDocument" | "historySameDocument" => "back/forward",
            // 같은 문서 안의 이동(조각), 세션 복원
            _ => return,
        };
        let mut st = self.st.lock().unwrap();
        // 양식 전송 결과의 GET이 실패해 컨트롤러가 복사본으로 되돌린다(`revive::post_get_watch`), 컨트롤러가 동결 화면으로 바꾼다
        let back_to_copy = frozen_url::navigation_expected(self.base(), url) || frozen_url::parse(self.base(), url).is_some_and(|p| st.post_failed.contains(&p.id));
        let Some(q) = st.link_go.get_mut(tab) else { return };
        let now = Instant::now();
        q.requested.retain(|(_, t)| now.duration_since(*t) < NAV_MATCH);
        q.ours.retain(|(_, t)| now.duration_since(*t) < OURS_TTL);
        let key = nav_key(url);
        if let Some(i) = q.requested.iter().position(|(u, _)| *u == key) {
            q.requested.remove(i);
            return;
        }
        let reviving = kind == "differentDocument" && q.items.iter().any(|p| !p.orig.is_empty() && nav_key(&p.orig) == key);
        if back_to_copy || reviving || q.ours.iter().any(|(u, _)| *u == key) {
            return;
        }
        q.user_navs += 1;
        q.user_nav = user;
        crate::trace::log(format!("link {tab}: the user navigated the tab ({user})"));
    }

    /// 덮개 아래에서 다시 누른 눌림(사용자가 복사본·덮개 위에서 누른 단추)이 이 탭을 다음 문서로 옮겼다: 사용자가 되살린 페이지에서 직접 누른 이동과 같다.
    /// 다시 누르기는 페이지 안의 스크립트로 하므로(`cover::REPLAY_PRESS`) 문서 요청으로는 사용자의 이동으로 가려지지 않는다(`note_link_nav_request`): 여기서 센다.
    pub(crate) fn note_replayed_nav(&self, tab: &str) {
        if let Some(q) = self.st.lock().unwrap().link_go.get_mut(tab) {
            q.user_navs += 1;
            q.user_nav = "a click replayed under the cover";
            crate::trace::log(format!("link {tab}: the user navigated the tab (a click replayed under the cover)"));
        }
    }

    /// 줄 선 눌림이 있는 탭의 주 프레임 문서 요청(`Network.requestWillBeSent`, 리다이렉트가 아닌 것): 사용자 활성화가 있는데 스크립트가 시작하지 않은
    /// 이동은 사용자가 되살린 페이지에서 직접 누른 것이다(링크·제출 단추, 덮개 위에서 누른 것을 되살린 페이지에 다시 누른 것). 되살림과 우리가 누르는 링크는
    /// 스크립트에서 시작하고(`initiator.type` = `script`), 페이지의 리다이렉트는 사용자 활성화가 없다(실측).
    pub(crate) fn note_link_nav_request(&self, session: Option<&str>, p: &Value) {
        let by_hand = p.get("type").and_then(Value::as_str) == Some("Document")
            && p.get("hasUserGesture").and_then(Value::as_bool) == Some(true)
            && p.pointer("/initiator/type").and_then(Value::as_str) != Some("script")
            && p.get("redirectResponse").is_none_or(Value::is_null);
        if !by_hand {
            return;
        }
        let (Some(frame), Some(url)) = (p.get("frameId").and_then(Value::as_str), p.pointer("/request/url").and_then(Value::as_str)) else { return };
        let mut st = self.st.lock().unwrap();
        // 주 프레임만(주 프레임 id는 탭 대상 id와 같다)
        let Some(tab) = session.and_then(|s| st.tab_of_session.get(s)).filter(|t| t.as_str() == frame).cloned() else { return };
        let Some(q) = st.link_go.get_mut(&tab) else { return };
        let now = Instant::now();
        q.ours.retain(|(_, t)| now.duration_since(*t) < OURS_TTL);
        let key = nav_key(url);
        if q.ours.iter().any(|(u, _)| *u == key) {
            return;
        }
        q.user_navs += 1;
        q.user_nav = "a click on the live page";
        crate::trace::log(format!("link {tab}: the user navigated the tab (a click on the live page)"));
    }

    /// 줄의 맨 앞 눌림 하나를 누른다. 되살리는 덮개(복사본의 화면)는 그동안 걷지 않고(`hold_cover`: 사용자의 입력은 덮개가 계속 막는다),
    /// 누른 것이 이 탭을 다른 문서로 옮기면 그 문서가 들어설 때까지 둔다: 사용자는 복사본의 화면 다음에 곧바로 그 문서를 본다(다시 불러온 원래 페이지가 비치지 않는다).
    /// 이 탭을 옮기지 않는 눌림(새 탭·새 창, 페이지 안의 일, 내려받기·204)이면 덮개를 놓아 되살린 페이지가 자리 잡을 때 걷히게 한다.
    /// 새 탭·새 창으로 여는 링크도 페이지의 처리기가 이 탭을 옮길 수 있다(`target=_blank` 링크의 `onclick`이 `location`을 바꾼다): 어느 링크든 이 탭에서 이동이
    /// 시작되는지 본다(새 탭으로 여는 것은 더 짧게 `NEW_TAB_NAV_START`). 다음 문서가 들어서면 덮개는 옛 문서와 함께 사라졌다: 그 칸을 거둔다(`cover_left`).
    /// 거두지 않으면 덮개를 놓을 때 덮개 위의 스크롤을 다음 문서에 더할 수 있다.
    /// 다음 문서가 감시 시간(`cover::WATCHDOG`) 안에 들어서지 않으면 덮개를 걷어 되살린 페이지를 보인다(덮개가 스스로도 사라진다).
    async fn go_link(self: &Arc<Self>, tab: &str, p: Pending) {
        let start = if p.press.opens_elsewhere() { NEW_TAB_NAV_START } else { PRESS_NAV_START };
        let held = p.held || self.hold_cover(tab, &p.orig);
        let moving = self.press_link(tab, p).await;
        if !held {
            return;
        }
        match moving {
            Some(mut rx) => {
                let (me, tab) = (self.clone(), tab.to_string());
                tokio::spawn(async move {
                    let Ok(session) = me.session_of(&tab) else {
                        me.release_cover(&tab).await;
                        return;
                    };
                    if me.went_to_next_document(&tab, &session, &mut rx, start, crate::cover::WATCHDOG).await {
                        me.cover_left(&tab, "a link pressed under the cover took the tab to the next page");
                    }
                    me.release_cover(&tab).await;
                });
            }
            None => self.release_cover(tab).await,
        }
    }

    /// 누른다(모듈 설명). 이 탭을 다른 문서로 옮길 수 있는 것을 보냈으면(같은 탭으로 여는 링크를 눌렀다, 예전 방식으로 이 탭을 옮겼다) 보내기 전부터 받은 이벤트.
    async fn press_link(self: &Arc<Self>, tab: &str, p: Pending) -> Option<Receiver<Event>> {
        let Pending { orig, copy, press, navs, .. } = p;
        let what = format!("{} link (modifiers {}, button {})", if press.known { "a recorded" } else if press.tgk { "a partly recorded" } else { "an unrecorded" }, press.m, press.b);
        // 이 눌림 뒤에 사용자가 그 탭에서 스스로 이동했다: 이 탭에 여는 눌림은 버리고(사용자가 고른 페이지를 덮어쓰지 않는다), 새 탭·새 창으로 여는 눌림은 연다
        let dropped = |how: &str| crate::trace::log(format!("link {tab}: {what}: the user navigated the tab ({how}) after the click: the same-tab click is dropped"));
        let user_moved = self.user_moved(tab, navs);
        if let Some(how) = user_moved {
            if !press.opens_elsewhere() {
                dropped(how);
                return None;
            }
            crate::trace::log(format!("link {tab}: {what}: the user navigated the tab ({how}) after the click: the new-tab click still opens"));
        }
        let Ok(session) = self.session_of(tab) else {
            crate::trace::log(format!("link {tab}: {what}: the tab has no session: the click is dropped"));
            return None;
        };
        let on_copy = user_moved.is_none() && self.st.lock().unwrap().frozen.get(tab).is_some_and(|f| Some(&f.copy) == copy.as_ref());
        // 동결 때 적지 않은 링크(HTML 복사본의 기록 밖 링크)도 누른다: 주소로 찾고, 속성은 되살린 페이지의 후보끼리 견준다(`find_link_js`)
        if orig.is_empty() {
            crate::trace::log(format!("link {tab}: {what}: no original address for the copy: {}", if on_copy { "reviving only, the click is not pressed" } else { "the click is dropped" }));
            if on_copy && !self.post_held(tab) {
                let _ = self.user_revive(tab).await;
            }
            return None;
        }
        // 양식 전송(POST) 결과의 복사본에 있는 다른 문서로 가는 평범한 링크: 그 주소를 GET으로 되살려 보지 않고 곧바로 링크 주소로 간다(`link_elsewhere`, Referer는 결과 주소).
        // 결과 주소는 POST만 받는 곳이 많아(GET이면 405 …) 되살림은 오류 화면을 비추고, 잘 열려도 GET으로 받은 다른 문서다: 크롬은 진짜 결과 문서에서 링크를 따라간다.
        // 되살림이 이미 가는 중이면(오래 봐서 시작했다) 곧바로 가지 않는다: 그 되살림의 `location.replace`가 이 이동을 덮을 수 있어 예전 길이 그 결과를 지켜본다.
        let post_copy = on_copy && copy.as_ref().and_then(|c| self.store.meta(c)).is_some_and(|m| m.post);
        let from_post = post_copy.then_some(orig.as_str());
        let direct = post_copy && press.direct_from_post_result(&orig);
        let under_way = direct && self.revive_under_way(tab);
        if direct && !under_way {
            crate::trace::log(format!("link {tab}: {what} on a form result's copy: following it directly without loading the form result by GET"));
            return self.link_elsewhere(tab, &session, &press, from_post).await;
        }
        if on_copy {
            // 눌러야만 여는 양식 전송 결과(GET으로 불러 봤더니 오류였다): 링크 하나를 누르려고 다시 불러오지 않는다
            if self.post_held(tab) {
                let at = page::metrics(&self.cdp, &session, tab).await.ok()?.href;
                return match self.link_from_copy(tab, &session, &press, copy.as_deref(), &at).await {
                    Copied::Cannot => self.link_undeliverable(tab, &session, &press, from_post).await,
                    Copied::Done | Copied::Moved => None,
                };
            }
            if under_way {
                // 이미 가는 되살림(결과 주소의 GET)을 다시 보내지 않는다: 아래 반복이 그 결과를 지켜본다
                crate::trace::log(format!("link {tab}: {what} on a form result's copy: a revive is already under way: waiting for it"));
            } else {
                crate::trace::log(format!("link {tab}: {what} on the copy: reviving to press it on the live page"));
                if let Err(e) = self.user_revive(tab).await {
                    crate::trace::log(format!("link {tab}: the revive failed ({e}): trying fallback"));
                    return self.link_fallback(tab, &session, &press, copy.as_deref(), from_post).await;
                }
            }
        }
        let t0 = Instant::now();
        // 되살린 문서(링크가 있던 문서)를 처음 본 때, 그 문서를 다 읽은 것을 처음 본 때
        let mut live_since: Option<Instant> = None;
        let mut complete_at: Option<Instant> = None;
        // 링크가 있던 문서가 아닌 곳을 이미 한 번 봤다
        let mut elsewhere_seen = false;
        loop {
            if !self.link_alive(tab) {
                crate::trace::log(format!("link {tab}: the tab closed before the link was pressed"));
                return None;
            }
            // 되살리는 동안 사용자가 스스로 이동했다(주소창·뒤로/앞으로·새로고침 …): 그 페이지(되살린 페이지를 다시 불러온 것이어도)를 옛 링크로 덮어쓰지 않는다
            if let Some(how) = self.user_moved(tab, navs).filter(|_| !press.opens_elsewhere()) {
                dropped(how);
                return None;
            }
            if t0.elapsed() > GIVE_UP {
                if live_since.is_some() {
                    crate::trace::log(format!("link {tab}: {what}: the link never appeared on the live page in time: not pressed"));
                    return None;
                }
                crate::trace::log(format!("link {tab}: {what}: the live page could not be used in time: trying fallback"));
                return self.link_fallback(tab, &session, &press, copy.as_deref(), from_post).await;
            }
            let (at, acted) = match page::metrics(&self.cdp, &session, tab).await {
                Ok(m) => (m.href, m.user_acted),
                Err(_) => {
                    tokio::time::sleep(POLL).await;
                    continue;
                }
            };
            // 되살리는 중인가(양식 전송 결과의 되살림은 `reviving_to` 대신 주소를 GET으로 불러오는 것을 지켜보는 표지 `nav_watch`가 있다).
            // 양식 결과의 GET이 어떻게 됐는지 아직 모른다(`nav_watch`), 또는 실패해 복사본으로 돌아가는 중이다(`post_failed`)
            let (reviving, post_pending) = {
                let st = self.st.lock().unwrap();
                let watching = st.nav_watch.contains_key(tab);
                (st.reviving.contains(tab) || st.reviving_to.contains(tab) || watching, watching || copy.as_ref().is_some_and(|c| st.post_failed.contains(c)))
            };
            if frozen_url::is_frozen(self.base(), &at) {
                // 아직(또는 다시) 복사본이다. 되살리는 중이면 기다리고, 되살림이 끝났거나(원래 주소가 204·다운로드로 답했다, 양식 결과의 GET이 실패해 돌아왔다)
                // 보내지 않았거나 오래 걸리면 예전처럼 복사본에서 간다
                if reviving && t0.elapsed() <= COMMIT_WAIT {
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                let why = if reviving {
                    "too slow"
                } else if post_pending {
                    "the GET of the form result failed"
                } else if live_since.is_some() {
                    "the tab went back to the copy"
                } else {
                    "the revive went nowhere"
                };
                crate::trace::log(format!("link {tab}: the live page did not come ({why}): following from the copy"));
                // (복사본에서 가는 이동은 되살릴 문서가 아니라 덮개가 서지 않는다)
                match self.link_from_copy(tab, &session, &press, copy.as_deref(), &at).await {
                    Copied::Done => return None,
                    Copied::Cannot => return self.link_undeliverable(tab, &session, &press, from_post).await,
                    Copied::Moved => {}
                }
                tokio::time::sleep(POLL).await;
                continue;
            }
            // 양식 결과의 GET이 오류 화면으로 끝났다: 곧 복사본으로 돌아온다(`post_get_watch`)
            if at.starts_with("chrome-error:") && post_pending {
                tokio::time::sleep(POLL).await;
                continue;
            }
            // 링크가 있던 화면인가: 해시 길(`#/orders/A`)이 다르면 다른 화면이다(`controls::same_page`). 사용자의 이동은 위에서 거른다:
            // 여기서 다른 화면이면 되살림이 다른 곳에 닿은 것이다(리다이렉트, 오류 화면, 페이지가 고른 다른 해시 길).
            // 다만 이 주소는 그 이동의 시작 알림보다 먼저 볼 수 있다(알림은 이벤트 작업이 따로 센다: `link_nav_started`): 처음 보면 한 차례 쉬고 위에서 다시 거른다
            if !controls::same_page(&orig, &at) {
                if !elsewhere_seen {
                    elsewhere_seen = true;
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                crate::trace::log(format!(
                    "link {tab}: {what}: the tab is at another document instead of the page the link was on (a redirect, an error page or another navigation): trying fallback"
                ));
                return self.link_elsewhere(tab, &session, &press, None).await;
            }
            // 양식 결과의 GET이 잘 열렸는지 아직 모른다(오류 응답이면 복사본으로 돌아간다): 그 문서에서 누르지 않는다
            if post_pending {
                tokio::time::sleep(POLL).await;
                continue;
            }
            // 늦게 그려지는 링크를 기다리는 동안 사용자가 되살린 페이지를 직접 썼다: 그 위에 옛 눌림을 보태지 않는다(새 탭으로 여는 눌림은 연다)
            if acted && !press.opens_elsewhere() {
                crate::trace::log(format!("link {tab}: {what}: the user used the live page before the link appeared: the same-tab click is dropped"));
                return None;
            }
            let t1 = *live_since.get_or_insert_with(Instant::now);
            let mut arg = serde_json::to_value(&press).unwrap_or(Value::Null);
            // 되살린 문서에 그 링크가 나타나기를 기다린다. 페이지의 링크를 누르는 것이 먼저다(페이지의 눌림 처리기도 그 눌림을 본다):
            // 평범한 링크는 문서와 자원을 다 읽고 늦게 그리는 것(`LATE_RENDER`)까지 기다린 뒤에야 동결 때 적은 속성으로 만들어 누른다.
            // 스크립트가 맡은 링크는 다 읽은 뒤 `SCRIPTED_WAIT`까지 기다리고, 그래도 없으면 그 주소로 만들어 누른다(눌림을 버리지 않는다).
            // 다만 같은 문서 안의 조각 주소는 페이지의 처리기 없이는 아무 일도 하지 않으니 만들어 누르지 않는다.
            // 문서를 읽는 중에는 누르지 않는다: 문서가 시작한 이동은 그 문서의 읽기를 멈추므로, 그 링크가 내려받기·204여서 새 문서가 오지 않으면
            // 되살린 페이지가 반쯤 읽힌 채 남는다.
            {
                let p = match page::call_top(&self.cdp, &session, tab, LINK_PROBE, &[arg.clone()]).await {
                    Ok(p) => p,
                    Err(_) => {
                        tokio::time::sleep(POLL).await;
                        continue;
                    }
                };
                // 그 사이 다른 문서가 커밋됐다: 다음 차례에 어디인지 본다
                let pat = p.get("at").and_then(Value::as_str).unwrap_or("");
                if !pat.is_empty() && !controls::same_page(&orig, pat) {
                    continue;
                }
                let found = p.get("found").and_then(Value::as_bool) == Some(true);
                let ready = p.get("ready").and_then(Value::as_str).unwrap_or("loading");
                // 다 읽었다: `complete`, 또는 끝나지 않는 자원이 있어 `interactive`에 오래 머문다
                if ready == "complete" || (ready == "interactive" && t1.elapsed() >= STUCK_INTERACTIVE) {
                    complete_at.get_or_insert_with(Instant::now);
                }
                let settled = complete_at.map(|t| t.elapsed());
                // 같은 주소지만 속성이 서로 다른 링크들이 있고 자리로도 가를 수 없다: 어느 것을 눌렀는지 모른다. 페이지가 아직 그리는 중이면 풀릴 수 있어 더 본다
                if p["ambiguous"] == true {
                    if settled.is_some_and(|t| t >= LATE_RENDER) {
                        crate::trace::log(format!("link {tab}: {what}: the live page shows links to that address with different attributes and the spot does not tell them apart: not pressed"));
                        return None;
                    }
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                // 다른 문서로 가지 않는 링크가 동결 때 자리 가까이에 없다(줄이 다시 정렬됐거나 아직 그리는 중이다): 다른 줄의 것을 누르지 않는다.
                // 아직 자리를 잡는 중(불러오는 표시가 자리를 밀고 있다)일 수 있어 스크립트가 맡은 링크와 같이 `SCRIPTED_WAIT`까지 본다
                if p["far"] == true {
                    if settled.is_some_and(|t| t >= SCRIPTED_WAIT) {
                        crate::trace::log(format!("link {tab}: {what}: the link does not leave the page and none of its twins on the live page is near where it was: not pressed"));
                        return None;
                    }
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                let made = !found && settled.is_some_and(|t| t >= if press.plain { LATE_RENDER } else { SCRIPTED_WAIT });
                if made && press.frame {
                    crate::trace::log(format!("link {tab}: {what}: the link in a frame is not on the live page: not pressed (a link made in the top document would move the tab, not the frame)"));
                    return None;
                }
                if !(found && ready != "loading") && !made {
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                if made && !press.plain {
                    if same_doc_fragment(&press.href, &orig) {
                        crate::trace::log(format!("link {tab}: {what}: the scripted link never appeared on the live page and its address is a spot in the same page: not pressed"));
                        return None;
                    }
                    crate::trace::log(format!("link {tab}: {what}: the scripted link never appeared on the live page: opening its address"));
                    arg["force"] = json!(true);
                }
                if !found && p.get("unlike").and_then(Value::as_u64).is_some_and(|n| n > 0) {
                    crate::trace::log(format!("link {tab}: the live page has the address only on links unlike the one pressed: making it with the recorded attributes"));
                }
            }
            self.link_ours(tab, &press.href);
            // 그 눌림으로 이 탭에서 이동이 시작되는지 본다(`go_link`): 새 탭으로 여는 링크여도 페이지의 처리기가 이 탭을 옮길 수 있다. 누르기 전부터 받는다
            let rx = Some(self.cdp.subscribe());
            arg["trusted"] = json!(open_how(press.m, press.b, &press.tg).1);
            let r = page::call_top_as_user(&self.cdp, &session, tab, LINK_CLICK, &[arg]).await;
            let r = match r {
                Ok(v) if v.get("at").is_some() => Ok(json!(self.trusted_press(tab, &session, &v["at"], &press).await)),
                r => r,
            };
            match r.as_ref().ok().and_then(Value::as_str) {
                Some("moved") => {
                    crate::trace::log(format!("link {tab}: another document came just before the press: looking again"));
                    continue;
                }
                Some(v @ ("live" | "made" | "live-prevented")) => {
                    crate::trace::log(format!("link {tab}: {what} pressed on the live page {} ms after the commit: {v}", t1.elapsed().as_millis()));
                    return rx;
                }
                // Navigation can destroy the context after the handler ran. Never dispatch twice.
                other => {
                    crate::trace::log(format!("link {tab}: {what}: the press on the live page was not confirmed ({}): not retried", other.unwrap_or("no reply")));
                    return None;
                }
            }
        }
    }

    /// 뒤의 새 탭으로 여는 링크 눌림(가운데 단추, Cmd·Ctrl)을 되살린 페이지의 그 자리(`at`, 뷰포트 좌표: `LINK_CLICK`이 그 링크가 맨 위에 보이는 것을 확인했다)에
    /// 진짜 마우스 눌림으로 보낸다. 크롬이 사용자의 눌림에 하는 그대로다: 새 탭은 뒤에 열리고(스크립트가 보낸 눌림은 앞에 연다), Referer·연 쪽·`auxclick`도 같다.
    /// 그동안 덮개는 진짜 눌림을 막지 않고 눌림 판정에서 비켜선다(`POINTER_PASS`). 돌려주는 값은 `LINK_CLICK`과 같다(`live`, 페이지가 `auxclick`을 막았으면 `live-prevented`).
    async fn trusted_press(&self, tab: &str, session: &str, at: &Value, press: &Press) -> &'static str {
        let (Some(x), Some(y)) = (at[0].as_f64(), at[1].as_f64()) else { return "unconfirmed" };
        // 수정 키: 복사본의 비트(Shift 1, Ctrl 2, Alt 4, Meta 8) → CDP(Alt 1, Ctrl 2, Meta 4, Shift 8)
        let m = press.m;
        let mods = (m & 4 != 0) as u32 | ((m & 2 != 0) as u32) << 1 | ((m & 8 != 0) as u32) << 2 | ((m & 1 != 0) as u32) << 3;
        let (button, buttons) = if press.b == 1 { ("middle", 4) } else { ("left", 1) };
        let _ = page::call_top(&self.cdp, session, tab, POINTER_PASS, &[json!(true)]).await;
        let mut ok = true;
        for (t, b, n) in [("mouseMoved", "none", 0), ("mousePressed", button, buttons), ("mouseReleased", button, 0)] {
            let p = json!({ "type": t, "x": x, "y": y, "button": b, "buttons": n, "clickCount": if t == "mouseMoved" { 0 } else { 1 }, "modifiers": mods });
            ok &= self.cdp.page(session, "Input.dispatchMouseEvent", p).await.is_ok();
            // 마우스를 올리면 메뉴·겹침 판이 열려 그 자리를 덮을 수 있다: 그러면 눌리기 전에 그만둔다(다른 방법으로 누르지 않는다)
            if t == "mouseMoved" && !self.press_still(tab, session, x, y, "the link").await {
                ok = false;
                break;
            }
        }
        let _ = page::call_top(&self.cdp, session, tab, POINTER_PASS, &[json!(false)]).await;
        if !ok {
            return "unconfirmed";
        }
        let prevented = page::eval_top(&self.cdp, session, tab, "globalThis.__trAux === true").await.ok().and_then(|v| v.as_bool()) == Some(true);
        if prevented { "live-prevented" } else { "live" }
    }

    /// 예전처럼 복사본 `at`에서 그 링크로 간다: 복사본의 그 앵커(없으면 Referer를 보내지 않는 같은 링크)를 사용자 활성화와 함께 누른다.
    /// `Moved`는 누르기 전에 다른 문서로 바뀐 것이 분명할 때만이다. 결과를 모르면 끝난 것이다(다시 누르지 않는다).
    /// `Cannot`: 이 복사본에서는 누를 수 없다(`copy_arg`): 눌림을 버리지 말고 부르는 쪽이 `link_undeliverable`로 간다.
    async fn link_from_copy(&self, tab: &str, session: &str, press: &Press, copy: Option<&str>, at: &str) -> Copied {
        let p = match press.copy_arg(self.base(), copy, at) {
            Ok(p) => p,
            Err(Refusal::Wrapped) => return Copied::Cannot,
            Err(Refusal::Stale) => {
                crate::trace::log(format!("link {tab}: the click is from a copy that is no longer shown: dropped"));
                return Copied::Done;
            }
        };
        self.link_ours(tab, &press.href);
        let reply = page::call_top_as_user(&self.cdp, session, tab, LINK_CLICK, &[p]).await;
        match reply.as_ref().ok().and_then(Value::as_str) {
            Some("moved") => Copied::Moved,
            Some(v @ ("live" | "made" | "live-prevented")) => {
                crate::trace::log(format!("link {tab}: dispatched on the copy: {v}"));
                Copied::Done
            }
            _ => {
                crate::trace::log(format!("link {tab}: copy click unconfirmed; not retrying"));
                Copied::Done
            }
        }
    }

    /// 복사본에서 누를 수 없는 링크(`Copied::Cannot`: 이미지 복사본에 감긴 스크립트 링크 …): 다른 문서로 가는 http(s) 링크(`leaves_for_address`)는 버리지 않고
    /// `link_elsewhere`로 간다(`from`: 그 링크가 있던 양식 전송 결과의 주소). 그 밖의 링크(`javascript:` · iframe · 이름 붙은 target · 같은 문서의 해시 길)는 누를 수 없어 버린다.
    async fn link_undeliverable(&self, tab: &str, session: &str, press: &Press, from: Option<&str>) -> Option<Receiver<Event>> {
        if !from.is_some_and(|orig| press.leaves_for_address(orig)) {
            crate::trace::log(format!("link {tab}: the click cannot be dispatched on this copy and does not simply leave for its address: dropped"));
            return None;
        }
        crate::trace::log(format!("link {tab}: the click cannot be dispatched on this copy: following its address instead"));
        self.link_elsewhere(tab, session, press, from).await
    }

    /// 이 탭을 되살리는 일이 이미 가는 중인가(되살림을 보냈다, 결과 주소의 GET을 지켜보는 중이다).
    fn revive_under_way(&self, tab: &str) -> bool {
        let st = self.st.lock().unwrap();
        st.reviving.contains(tab) || st.reviving_to.contains(tab) || st.nav_watch.contains_key(tab)
    }

    /// 우리가 보낸 링크 이동이 아직 이 탭에 들어서지 않았을 수 있는가(눌림이 줄에 있거나 이동을 보낸 지 얼마 되지 않았다):
    /// 이때 저절로(사용자의 눌림이 아니라) 되살리면 그 되살림이 링크 이동을 덮어쓴다(`focus::schedule_dwell`).
    pub(crate) fn link_nav_pending(&self, tab: &str) -> bool {
        let st = self.st.lock().unwrap();
        st.link_go.contains_key(tab) || st.link_sent.get(tab).is_some_and(|t| t.elapsed() < OURS_TTL)
    }

    /// 되살린 페이지에서 누를 수 없다: 탭이 복사본이면 예전처럼 복사본에서, 아니면(또는 그것도 안 되면) `link_elsewhere`로 간다.
    /// 이 탭을 옮기는 이동을 보냈으면 보내기 전부터 받은 이벤트(`link_elsewhere`).
    async fn link_fallback(&self, tab: &str, session: &str, press: &Press, copy: Option<&str>, from: Option<&str>) -> Option<Receiver<Event>> {
        let at = page::metrics(&self.cdp, session, tab).await.map(|m| m.href).unwrap_or_default();
        if frozen_url::is_frozen(self.base(), &at) {
            match self.link_from_copy(tab, session, press, copy, &at).await {
                Copied::Done => return None,
                Copied::Cannot => return self.link_undeliverable(tab, session, press, from).await,
                Copied::Moved => {}
            }
        }
        self.link_elsewhere(tab, session, press, None).await
    }

    /// 탭에 복사본도 그 링크가 있던 문서도 없다(원래 주소가 다른 곳으로 리다이렉트했다, 오류 화면 …): 예전에 복사본에서 가던 것처럼 Referer와 연 쪽 없이
    /// 그 주소로 간다. 새 탭으로 여는 눌림은 새 탭(Shift만이면 새 창)으로, 그 밖에는 이 탭에서(`open_how`).
    /// 지금 문서에서 링크를 만들어 누르지 않는다: 링크가 없던 문서의 출처·Referer로 가게 된다.
    /// `from`(그 링크가 있던 문서, 양식 전송 결과)이 있으면 이 탭에서 가는 이동에 그 문서를 Referer로 싣고 링크의 `rel`·`referrerpolicy`대로 크로미움이 줄이게 한다
    /// (크롬이 그 문서에서 링크를 눌렀을 때의 Referer다. 브라우저가 시작한 이동이라 `Sec-Fetch-Site`는 `none`이고 SameSite 쿠키는 같은 사이트처럼 실린다).
    /// `Target.createTarget`은 Referer를 실을 수 없어 새 탭은 Referer 없이 연다.
    /// 이 탭에서 이동을 보냈으면 보내기 전부터 받은 이벤트(그 이동이 들어서는지 본다: `go_link`).
    async fn link_elsewhere(&self, tab: &str, session: &str, press: &Press, from: Option<&str>) -> Option<Receiver<Event>> {
        let (new_tab, background, new_window) = open_how(press.m, press.b, &press.tg);
        let mut rx = None;
        let r = if new_tab {
            self.cdp.browser("Target.createTarget", json!({ "url": press.href, "background": background, "newWindow": new_window })).await.map(|_| ())
        } else {
            self.link_ours(tab, &press.href);
            rx = Some(self.cdp.subscribe());
            let mut p = json!({ "url": press.href, "transitionType": "link" });
            if let Some(from) = from {
                p["referrer"] = json!(from);
                p["referrerPolicy"] = json!(press.referrer_policy());
            }
            self.cdp.page(session, "Page.navigate", p).await.map(|_| ())
        };
        let place = if new_window { "a new window" } else if new_tab { if background { "a background tab" } else { "a new tab" } } else { "this tab" };
        crate::trace::log(format!(
            "link {tab}: followed {} in {place}: {}",
            if from.is_some() { "directly" } else { "the old way" },
            match &r {
                Ok(()) => "sent".to_string(),
                Err(e) => format!("failed ({e})"),
            }
        ));
        rx.filter(|_| r.is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 동결 때 적은 링크. `rel`을 적은 복사본은 `target`도 적었다(`_blank`이거나 없음), 옛 복사본(`rel` 없음)은 둘 다 없다.
    fn link(href: &str, x: f64, new_tab: bool, rel: Option<&str>, rp: Option<&str>) -> LinkRect {
        let target = rel.map(|_| if new_tab { "_blank".to_string() } else { String::new() });
        LinkRect { x, y: 10.0, w: 20.0, h: 10.0, href: href.into(), new_tab, plain: true, rel: rel.map(String::from), rp: rp.map(String::from), target, frame: false, fu: String::new(), title: String::new() }
    }

    #[test]
    fn links_that_stay_on_the_page_are_picked_only_near_their_recorded_spot() {
        let doc = "https://a.com/list";
        for (href, local) in [("https://a.com/list#", true), ("https://a.com/list", true), ("javascript:void(0)", true), ("https://a.com/list?page=2", false), ("https://a.com/other", false), ("https://a.com/list#/orders/B", false)] {
            assert_eq!(is_local(href, doc), local, "{href}");
        }
        let click = LinkClick { href: "https://a.com/list#".into(), x: 10.0, y: 20.0, m: 0, b: 0 };
        assert_eq!(json!(Press::new(&click, None, doc))["near"], true);
        assert_eq!(json!(Press::new(&LinkClick { href: "https://a.com/x".into(), ..click }, None, doc))["near"], false);
    }

    #[test]
    fn only_plain_links_to_another_document_skip_the_revive_on_a_form_result() {
        let orig = "https://a.com/receipt";
        let rec = Recorded { tg: String::new(), tgx: true, rel: Some(String::new()), rp: String::new(), plain: true, fragments: 1, frame: false, fu: String::new() };
        let ok = |href: &str, r: Option<Recorded>| Press::new(&LinkClick { href: href.into(), x: 1.0, y: 1.0, m: 0, b: 0 }, r, orig).direct_from_post_result(orig);
        assert!(ok("https://a.com/menu", Some(rec.clone())));
        assert!(ok("https://a.com/menu", Some(Recorded { tg: "_blank".into(), ..rec.clone() })));
        // 속성을 다 적지 않은 옛 복사본, 스크립트가 맡은 링크(`onclick`·`download` …), 프레임 안의 링크
        assert!(!ok("https://a.com/menu", None));
        assert!(!ok("https://a.com/menu", Some(Recorded { rel: None, ..rec.clone() })));
        assert!(!ok("https://a.com/menu", Some(Recorded { tgx: false, ..rec.clone() })));
        assert!(!ok("https://a.com/menu", Some(Recorded { plain: false, ..rec.clone() })));
        assert!(!ok("https://a.com/menu", Some(Recorded { frame: true, ..rec.clone() })));
        // 이름 붙은 프레임·창으로 가는 링크
        assert!(!ok("https://a.com/menu", Some(Recorded { tg: "main".into(), ..rec.clone() })));
        // 같은 문서의 다른 해시 길이나 조각, 웹 주소가 아닌 것
        assert!(!ok("https://a.com/receipt#/b", Some(rec.clone())));
        assert!(!ok("https://a.com/receipt#top", Some(rec.clone())));
        assert!(!ok("javascript:void(0)", Some(rec.clone())));
        assert!(!ok("mailto:a@b.c", Some(rec)));
    }

    #[test]
    fn the_spot_clicked_on_the_copy_picks_which_duplicate_row_was_clicked() {
        let links = [
            link("https://a.com/x", 0.0, false, Some("noreferrer"), Some("")),
            link("https://a.com/x", 500.0, true, Some("opener"), Some("unsafe-url")),
            link("https://a.com/y", 495.0, false, Some(""), Some("")),
        ];
        let rec = |tg: &str, rel: &str, rp: &str| Some(Recorded { tg: tg.into(), tgx: true, rel: Some(rel.into()), rp: rp.into(), plain: true, fragments: 1, frame: false, fu: String::new() });
        assert_eq!(recorded_attrs(&links, "https://a.com/x", 510.0, 15.0), rec("_blank", "opener", "unsafe-url"));
        assert_eq!(recorded_attrs(&links, "https://a.com/x", 10.0, 15.0), rec("", "noreferrer", ""));
        // 품은 것이 없으면 가장 가까운 것
        assert_eq!(recorded_attrs(&links, "https://a.com/x", 300.0, 15.0), rec("_blank", "opener", "unsafe-url"));
        assert_eq!(recorded_attrs(&links, "https://a.com/y", 505.0, 15.0), rec("", "", ""));
        // 주소는 같은 꼴로 견준다(호스트의 대소문자, 빈 경로)
        assert_eq!(recorded_attrs(&[link("https://a.com/", 0.0, false, Some(""), None)], "https://A.com", 0.0, 0.0), rec("", "", ""));
        // 스크립트가 맡은 링크였다는 표시도 함께 온다(그 링크는 되살린 페이지의 링크가 나타나기를 기다린다)
        let mut js = link("https://a.com/m", 0.0, false, Some(""), Some(""));
        js.plain = false;
        assert_eq!(recorded_attrs(&[js], "https://a.com/m", 0.0, 0.0).map(|r| r.plain), Some(false));
    }

    #[test]
    fn wrapped_anchor_survives_storage_and_keeps_its_fragments() {
        use crate::layers::{Snapshot, extract};
        let href = "https://a.com/x";
        let rows = |second: bool| {
            let snap: Snapshot = serde_json::from_value(json!({
                "strings": ["", "A", "href", href, "#text", "inline", "one two", "target", "_blank"],
                "documents": [{
                    "nodes": { "parentIndex": [-1, 0, 1, 0, 3], "nodeName": [0, 1, 4, 1, 4],
                        "attributes": [[], [2, 3, 7, 8], [], [2, 3, 7, 8], []] },
                    "layout": { "nodeIndex": [1, 2, 3, 4], "styles": [[5], [5], [5], [5]], "text": [-1, 6, -1, 6] },
                    "textBoxes": { "layoutIndex": [1, 1, if second { 3 } else { 1 }], "start": [0, 4, 0], "length": [3, 3, 3],
                        "bounds": [[0, 0, 40, 15], [0, 20, 40, 15], [0, 0, 40, 15]] }
                }]
            })).unwrap();
            let links = extract(&snap, 100.0, "https://a.com/", 1.0).layers.links;
            serde_json::from_value::<Vec<LinkRect>>(json!(links)).unwrap()
        };
        let wrapped = rows(false);
        assert_eq!(wrapped.len(), 2);
        let base = "http://tabripple.invalid/f/";
        let orig = "https://a.com/";
        let held = frozen_url::build_post_note(base, "c1", orig, "receipt");
        let click = LinkClick { href: href.into(), x: 10.0, y: 25.0, m: 8, b: 0 };
        let press = Press::new(&click, recorded_attrs(&wrapped, href, click.x, click.y), orig);
        let arg = press.copy_arg(base, Some("c1"), &held).unwrap();
        assert_eq!((&arg["wrapped"], &arg["tg"], &arg["m"]), (&json!(2), &json!("_blank"), &json!(8)));
        assert_eq!(arg["known"], false, "copy navigation must not reuse the site's referrer policy");
        assert!(json!(press).get("wrapped").is_none());
        assert!(press.copy_arg(base, Some("c1"), &frozen_url::build(base, "c1", orig)).unwrap().get("wrapped").is_none());
        // 다른 복사본이 된 뒤의 낡은 눌림은 `Stale`(버린다), 이 복사본이 못 보내는 링크만 `Wrapped`(링크 주소로 간다)
        assert_eq!(press.copy_arg(base, Some("c2"), &held), Err(Refusal::Stale));
        assert_eq!(press.copy_arg(base, None, &held), Err(Refusal::Stale));
        assert_eq!(press.copy_arg(base, Some("c1"), "https://a.com/"), Err(Refusal::Stale));
        let mut scripted = wrapped.clone();
        scripted[1].plain = false;
        let scripted = Press::new(&click, recorded_attrs(&scripted, href, click.x, click.y), orig);
        assert_eq!(scripted.copy_arg(base, Some("c1"), &held), Err(Refusal::Wrapped));
        assert_eq!(scripted.copy_arg(base, Some("c2"), &held), Err(Refusal::Stale), "a stale click stays stale even for a link this copy cannot press");
        // 첫 사각형이 없는 이어진 사각형은 `rel`·`referrerpolicy`를 모른다. 같은 자리의 두 앵커는 각자의 기록이다
        assert_eq!(recorded_attrs(&wrapped[1..], href, 10.0, 25.0).map(|r| (r.rel, r.fragments)), Some((None, 1)));
        assert_eq!(recorded_attrs(&rows(true), href, 10.0, 25.0).map(|r| r.fragments), Some(2));
    }

    #[test]
    fn links_of_old_copies_keep_their_new_tab_but_not_rel() {
        // 속성을 적기 전의 복사본: 새 탭 링크였는지는 안다(만들어 누를 때 새 탭으로 연다). rel·referrerpolicy는 모른다(Referer를 보내지 않는다)
        let old = recorded_attrs(&[link("https://a.com/x", 0.0, true, None, None)], "https://a.com/x", 0.0, 0.0);
        assert_eq!(old, Some(Recorded { tg: "_blank".into(), tgx: false, rel: None, rp: String::new(), plain: true, fragments: 1, frame: false, fu: String::new() }));
        let c = LinkClick { href: "https://a.com/x".into(), x: 0.0, y: 0.0, m: 0, b: 0 };
        let p = Press::new(&c, old, "https://a.com/");
        assert!(p.tgk && !p.tgx && !p.known && p.tg == "_blank", "{p:?}");
        // 적은 링크가 아니면 아무것도 모른다
        assert_eq!(recorded_attrs(&[link("https://a.com/x", 0.0, false, Some(""), None)], "https://a.com/z", 0.0, 0.0), None);
        let p = Press::new(&c, None, "https://a.com/");
        assert!(!p.tgk && !p.tgx && !p.known && p.tg.is_empty(), "{p:?}");
        // 복사본에서 누를 때는 적은 속성으로 고르지 않고 그 복사본에서만 누른다
        let p = Press::new(&c, Some(Recorded { tg: "_blank".into(), tgx: true, rel: Some("opener".into()), rp: String::new(), plain: true, fragments: 1, frame: false, fu: String::new() }), "https://a.com/");
        let q = p.on_copy("http://tabripple.invalid/f/1");
        assert!(!q.tgk && !q.tgx && !q.known && q.tg == "_blank" && q.doc == "http://tabripple.invalid/f/1", "{q:?}");
    }

    #[test]
    fn targets_are_compared_exactly_after_normalizing() {
        // 빈 값과 `_self`는 같고, 예약어는 ASCII 대소문자를 가리지 않으며, 이름 붙은 창은 그대로(대소문자를 가린다)
        assert_eq!(norm_target(""), "");
        assert_eq!(norm_target("_self"), "");
        assert_eq!(norm_target("_SELF"), "");
        assert_eq!(norm_target("_Blank"), "_blank");
        assert_eq!(norm_target("_TOP"), "_top");
        assert_eq!(norm_target("Win1"), "Win1");
        assert_ne!(norm_target("win1"), norm_target("Win1"));
        assert_ne!(norm_target("_blank"), norm_target("win1"));
        // 동결 때처럼 앞의 100글자만 본다
        assert_eq!(norm_target(&"가".repeat(150)).chars().count(), ATTR_MAX);
        // 이름 붙은 창을 여는 링크는 그 이름을 적는다(새 탭 링크가 아니어도)
        let mut named = link("https://a.com/x", 0.0, false, Some(""), None);
        named.target = Some("win1".into());
        let r = recorded_attrs(&[named], "https://a.com/x", 0.0, 0.0).unwrap();
        assert!(r.tgx && r.tg == "win1", "{r:?}");
        let mut own = link("https://a.com/x", 0.0, false, Some(""), None);
        own.target = Some("_self".into());
        let r = recorded_attrs(&[own], "https://a.com/x", 0.0, 0.0).unwrap();
        assert!(r.tgx && r.tg.is_empty(), "{r:?}");
    }

    #[test]
    fn only_clicks_that_open_another_tab_survive_a_user_navigation() {
        let c = |m, b| LinkClick { href: "https://a.com/x".into(), x: 0.0, y: 0.0, m, b };
        let rec = |tg: &str| Some(Recorded { tg: tg.into(), tgx: true, rel: Some(String::new()), rp: String::new(), plain: true, fragments: 1, frame: false, fu: String::new() });
        assert!(!Press::new(&c(0, 0), rec(""), "https://a.com/").opens_elsewhere());
        assert!(Press::new(&c(0, 0), rec("_blank"), "https://a.com/").opens_elsewhere());
        assert!(Press::new(&c(8, 0), rec(""), "https://a.com/").opens_elsewhere());
        assert!(Press::new(&c(0, 1), rec(""), "https://a.com/").opens_elsewhere());
        assert!(Press::new(&c(1, 0), rec(""), "https://a.com/").opens_elsewhere());
        // 이름 붙은 창은 이 탭일 수도 있다: 사용자의 페이지를 덮어쓰지 않도록 이 탭에 여는 것으로 본다
        assert!(!Press::new(&c(0, 0), rec("win1"), "https://a.com/").opens_elsewhere());
        // 덮개 위에서 누른 링크(동결 때 적은 링크 사각형으로 가린다): 같은 규칙
        let links = [link("https://a.com/x", 0.0, true, Some(""), None), link("https://a.com/y", 0.0, false, Some(""), None)];
        assert!(opens_elsewhere(&links, &c(0, 0)));
        let y = LinkClick { href: "https://a.com/y".into(), x: 10.0, y: 15.0, m: 0, b: 0 };
        assert!(!opens_elsewhere(&links, &y));
        assert!(opens_elsewhere(&links, &LinkClick { m: 8, ..y.clone() }));
        assert!(!opens_elsewhere(&[], &c(0, 0)), "an unrecorded plain click opens in this tab");
    }

    #[test]
    fn the_last_resort_follows_only_links_that_simply_leave_for_their_address() {
        let orig = "https://a.com/receipt";
        let rec = |tg: &str, plain: bool, frame: bool| Some(Recorded { tg: tg.into(), tgx: true, rel: Some(String::new()), rp: String::new(), plain, fragments: 2, frame, fu: String::new() });
        let press = |href: &str, r: Option<Recorded>| Press::new(&LinkClick { href: href.into(), x: 0.0, y: 0.0, m: 0, b: 0 }, r, orig);
        let go = "https://a.com/menu";
        for tg in ["", "_blank", "_parent", "_top"] {
            assert!(press(go, rec(tg, false, false)).leaves_for_address(orig), "{tg}");
        }
        assert!(!press(go, rec("", false, false)).direct_from_post_result(orig), "a scripted link is only the last resort");
        assert!(press(go, rec("", true, false)).direct_from_post_result(orig));
        // iframe 안, 이름 붙은 target, 같은 문서(조각만 다른 해시 길), http(s)가 아닌 주소, 속성을 모르는 옛 복사본은 곧바로 가지 않는다
        assert!(!press(go, rec("", false, true)).leaves_for_address(orig));
        assert!(!press(go, rec("win1", false, false)).leaves_for_address(orig));
        assert!(!press("https://a.com/receipt#/b", rec("", false, false)).leaves_for_address(orig));
        assert!(!press("javascript:void(0)", rec("", false, false)).leaves_for_address(orig));
        assert!(!press(go, None).leaves_for_address(orig));
    }

    #[test]
    fn navigations_are_matched_without_their_fragment() {
        assert_eq!(nav_key("https://a.com/x?y=1#/orders/A"), "https://a.com/x?y=1");
        assert_eq!(nav_key("https://A.com"), "https://a.com/");
        assert_eq!(nav_key("not a url#x"), "not a url");
    }

    #[test]
    fn the_old_way_opens_where_chrome_would() {
        // (새 탭, 뒤, 새 창)
        assert_eq!(open_how(0, 0, ""), (false, false, false));
        assert_eq!(open_how(0, 0, "_blank"), (true, false, false));
        assert_eq!(open_how(8, 0, ""), (true, true, false));
        assert_eq!(open_how(2, 0, "_blank"), (true, true, false));
        assert_eq!(open_how(0, 1, ""), (true, true, false));
        assert_eq!(open_how(8 | 1, 0, ""), (true, false, false));
        assert_eq!(open_how(1, 0, ""), (true, false, true));
    }

    #[test]
    fn the_page_functions_are_wellformed_function_expressions() {
        for f in [LINK_PROBE, LINK_CLICK] {
            assert!(f.starts_with("((o") && f.ends_with("})"), "{f}");
            assert_eq!(f.matches('{').count(), f.matches('}').count(), "{f}");
        }
    }
}
