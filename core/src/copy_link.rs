//! 복사본(또는 되살리는 동안 그 위를 덮은 덮개)에서 누른 링크를, 크롬이 진짜 페이지에서 그 링크를 눌렀을 때와 같은 모습으로 사이트에 보낸다.
//!
//! 왜: 복사본은 탭리플의 문서(`tabripple://frozen…`, 시험에서는 `http://tabripple.invalid/f/…`)라서 그 위의 링크가 브라우저에서 바로 이동하면
//! 사이트는 다른 사이트(`Sec-Fetch-Site: cross-site`)에서 Referer 없이(복사본은 `no-referrer`다), 연 쪽(`window.opener`) 없이 온 요청을 받는다.
//! 크롬에서 진짜 페이지의 같은 링크를 누르면 같은 사이트(`same-origin`·`same-site`)에서 그 페이지의 Referer 정책대로 Referer를 실어 오고,
//! `target=_blank rel=opener` 링크는 연 쪽을 가진다. 쇼핑·광고 이동 주소나 부정 이용 방지는 이 차이로 탭리플을 다르게 다룬다.
//! CDP `Page.navigate`에 Referer를 실어 보내도 브라우저가 시작한 이동이라 `Sec-Fetch-Site: none`이 되고(실측), `Target.createTarget`은 연 쪽을 줄 수 없다.
//!
//! 어떻게: 링크 눌림은 복사본에서 이동하지 않고(복사본 기록 `cover::copy_rec_script`가 막고 알린다) 탭을 되살린 뒤, 되살린 문서에서 같은 주소의 링크
//! (동결 때 적은 `target`·`rel`·`referrerpolicy`가 일치하는 링크가 하나뿐일 때만)를 사용자 활성화와 함께 누른다.
//! 그 문서가 이동을 시작하므로 Referer·Sec-Fetch-Site·Sec-Fetch-User·연 쪽, 링크의 `rel`·`referrerpolicy`·`target`과 문서의 Referer 정책은
//! 크로미움이 스스로 정한다. 수정 키(Cmd·Ctrl·Shift)와 가운데 단추도 그대로 실어 새 탭·새 창도 크롬과 같다. 링크는 주소와 그 속성으로만 찾고
//! 그 링크가 무엇을 하는지(이름)는 따지지 않는다. Alt(Option) 눌림(크롬은 내려받는다)은 가로채지 않는다: 스크립트가 보낸 눌림으로는 내려받지 않는다.
//!
//! Ambiguous rows wake only. A lost acknowledgement is not permission to retry the handler.
//! - 되살린 문서에 그 링크가 나타나면(파서가 그 링크까지 읽었다) 곧바로 누른다. 본문이 늦게 오는 페이지에서는 그만큼 늦게 간다: 사용자가 진짜 페이지에서
//!   누를 수 있는 때와 같고, 문서를 읽는 중에 다른 이동을 시작하면 그 문서의 읽기가 멈춰 링크가 내려받기·204일 때 페이지가 반쯤 읽힌 채 남는다.
//! - 끝내 그 링크가 없으면(또는 같은 주소의 링크가 속성이 달라 그 링크가 아니면, 찾은 뒤 누르기 전에 사라졌으면): 동결 때 `target`·`rel`·`referrerpolicy`를
//!   적어 둔 평범한 링크는 문서를 다 읽은 뒤(`interactive`), 그 밖의 링크(스크립트가 맡은 링크, 속성을 적기 전의 옛 복사본)는 자원까지 다 읽은 뒤
//!   같은 링크를 그 문서에서 만들어 누른다. 만든 링크는 문서에 붙이지 않는다: 페이지의 눌림 처리기는 거기에 없던 링크의 눌림을 보지 않는다.
//!   `rel`·`referrerpolicy`를 모르면 `rel=noreferrer`로 만든다(크롬이 보내지 않았을 Referer는 보내지 않는다).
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
/// 문서를 다 읽은 뒤에도 링크가 없으면 스크립트가 늦게 그리는 것을 이만큼 더 기다린다.
const LATE_RENDER: Duration = Duration::from_millis(600);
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
    /// 이 화면에서만 누른다(출처·경로·질의가 같고 조각이 `/`가 든 해시 길이면 그것도 같다: `controls::same_page`와 같은 규칙).
    /// 다른 화면이면 누르지 않고 `moved`를 돌려준다.
    doc: String,
}

impl Press {
    fn new(c: &LinkClick, rec: Option<Recorded>, doc: &str) -> Press {
        let tgk = rec.is_some();
        let r = rec.unwrap_or_default();
        Press { href: c.href.clone(), x: c.x, y: c.y, m: c.m, b: c.b, tgk, tgx: r.tgx, known: r.rel.is_some(), tg: r.tg, rel: r.rel.unwrap_or_default(), rp: r.rp, plain: r.plain, fragments: r.fragments, doc: doc.into() }
    }

    /// 복사본 `doc`에서 그 링크를 누를 때: 복사본의 앵커는 Referer를 보내지 않게 고쳐 둔 것이라 동결 때 적은 속성으로 고르지 않는다.
    /// 앵커가 없으면 Referer를 보내지 않는 링크(새 탭 링크였으면 새 탭으로)를 만들어 누른다.
    fn on_copy(&self, doc: &str) -> Press {
        Press { tgk: false, tgx: false, known: false, doc: doc.into(), ..self.clone() }
    }

    fn copy_arg(&self, base: &str, copy: Option<&str>, at: &str) -> Option<Value> {
        let page = frozen_url::parse(base, at)?;
        if Some(page.id.as_str()) != copy || !page.rest.is_empty() || page.lazy { return None; }
        let mut arg = serde_json::to_value(self.on_copy(at)).ok()?;
        // A failed GET always returns to the image renderer, never the site's HTML.
        if page.post && page.note && self.fragments > 1 {
            if !self.known || !self.tgx || !self.plain { return None; }
            arg["wrapped"] = json!(self.fragments);
            if self.tg != "_blank" { arg["tg"] = json!(""); }
        }
        Some(arg)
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
}

/// A pane can move one row onto another's exact coordinates. Geometry cannot identify a repeated URL.
fn recorded_attrs(links: &[LinkRect], href: &str, _x: f64, _y: f64) -> Option<Recorded> {
    let norm = |s: &str| url::Url::parse(s).map(|u| u.to_string()).unwrap_or_else(|_| s.to_string());
    let want = norm(href);
    let mut matches = links.iter().filter(|l| norm(&l.href) == want);
    let l = matches.next()?;
    // layers::extract_planes emits one complete record per DOM anchor. Later
    // fragments keep its target but not the policy pair. Two complete records
    // (even identical), repeated legacy rows or orphan fragments are ambiguous.
    if l.target.is_some() && l.rel.is_none() && l.rp.is_none() { return None; }
    let mut plain = l.plain;
    let mut fragments = 1;
    for part in matches {
        if l.rel.is_none() || l.rp.is_none() || l.target.is_none() || part.target != l.target || part.new_tab != l.new_tab || part.rel.is_some() || part.rp.is_some() {
            return None;
        }
        plain &= part.plain;
        fragments += 1;
    }
    let (tg, tgx) = match &l.target {
        Some(t) => (norm_target(t), true),
        None => (if l.new_tab { "_blank".into() } else { String::new() }, false),
    };
    Some(Recorded { tg, tgx, rel: l.rel.clone(), rp: l.rp.clone().unwrap_or_default(), plain, fragments })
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

// Count actual elements across the same roots in the HTML copy, probe and dispatch.
macro_rules! anchor_tree_js {
    () => {
        r#"
  function* anchors() {
    const roots = [document];
    for (const root of roots) for (const node of root.querySelectorAll('*')) {
      if (node.shadowRoot) roots.push(node.shadowRoot);
      if ((node.localName === 'a' || node.localName === 'area') && node.hasAttribute('href')) yield node;
    }
  }"#
    };
}
pub(crate) const ANCHOR_TREE_JS: &str = anchor_tree_js!();

/// The probe and the dispatch must independently reject duplicate matching anchors.
/// 동결 때 적은 속성(`target`, `rel`의 noreferrer·noopener·opener, `referrerpolicy`)이 다른 링크는 같은 주소여도 그 링크가 아니다
/// (같은 주소의 바닥글 링크, 다른 이름의 창을 여는 링크 …): 누르면 크롬이 보내지 않았을 Referer·연 쪽을 보내거나 다른 곳에 연다.
/// 그런 링크만 있으면 찾지 못한 것이다(적은 속성으로 만들어 누른다). `target`은 `norm_target`과 같은 꼴로 견준다(빈 값과 `_self`는 같다).
/// `target` 값을 적기 전의 옛 복사본은 새 탭(`_blank`)으로 여는지만 견준다.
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
  let el = null, ambiguous = false, unlike = 0, fragments = 0;
  for (const a of anchors()) {
    if (a.href !== want) continue;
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
    if (el) { ambiguous = true; break; }
    el = a;
  }
  if (o.wrapped && fragments !== o.wrapped) ambiguous = true;"#
    };
}

/// 되살린 문서가 어디까지 왔는가: 지금 주소, 읽기 상태, 그 링크가 있는가, 같은 주소지만 속성이 다른 링크 수.
const LINK_PROBE: &str = concat!(
    "((o) => { if (document.readyState === 'loading') return { at: location.href, ready: 'loading' };",
    anchor_tree_js!(), find_link_js!(),
    "\n  return { at: location.href, ready: document.readyState, found: !!el, ambiguous, unlike };\n})"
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
    r#"
  const route = (u) => (u.hash.includes('/') ? u.hash : '');
  const samePage = (x, y) => {
    try { const a = new URL(x), b = new URL(y); return a.origin === b.origin && a.pathname === b.pathname && a.search === b.search && route(a) === route(b); } catch (e) { return false; }
  };
  if (o.doc && !samePage(location.href, o.doc)) return 'moved';"#,
    anchor_tree_js!(), find_link_js!(),
    r#"
  if (ambiguous || document.readyState === 'loading' || (!el && !o.plain)) return 'unconfirmed';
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

impl Inner {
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
        if let Some(q) = self.st.lock().unwrap().link_go.get_mut(tab) {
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
        if !press.tgk || orig.is_empty() {
            if on_copy && !self.post_held(tab) {
                let _ = self.user_revive(tab).await;
            }
            return None;
        }
        if on_copy {
            // 눌러야만 여는 양식 전송 결과(GET으로 불러 봤더니 오류였다): 링크 하나를 누르려고 다시 불러오지 않는다
            if self.post_held(tab) {
                let at = page::metrics(&self.cdp, &session, tab).await.ok()?.href;
                self.link_from_copy(tab, &session, &press, copy.as_deref(), &at).await;
                return None;
            }
            crate::trace::log(format!("link {tab}: {what} on the copy: reviving to press it on the live page"));
            if let Err(e) = self.user_revive(tab).await {
                crate::trace::log(format!("link {tab}: the revive failed ({e}): trying fallback"));
                return self.link_fallback(tab, &session, &press, copy.as_deref()).await;
            }
        }
        let t0 = Instant::now();
        // 되살린 문서(링크가 있던 문서)를 처음 본 때, 그 문서를 다 읽은 것을 처음 본 때
        let mut live_since: Option<Instant> = None;
        let mut complete_at: Option<Instant> = None;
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
                if live_since.is_some() { return None; }
                crate::trace::log(format!("link {tab}: {what}: the live page could not be used in time: trying fallback"));
                return self.link_fallback(tab, &session, &press, copy.as_deref()).await;
            }
            let at = match page::metrics(&self.cdp, &session, tab).await {
                Ok(m) => m.href,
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
                if self.link_from_copy(tab, &session, &press, copy.as_deref(), &at).await {
                    return None;
                }
                tokio::time::sleep(POLL).await;
                continue;
            }
            // 양식 결과의 GET이 오류 화면으로 끝났다: 곧 복사본으로 돌아온다(`post_get_watch`)
            if at.starts_with("chrome-error:") && post_pending {
                tokio::time::sleep(POLL).await;
                continue;
            }
            // 링크가 있던 화면인가: 해시 길(`#/orders/A`)이 다르면 다른 화면이다(`controls::same_page`). 사용자의 이동은 위에서 걸렀다:
            // 여기서 다른 화면이면 되살림이 다른 곳에 닿은 것이다(리다이렉트, 오류 화면, 페이지가 고른 다른 해시 길)
            if !controls::same_page(&orig, &at) {
                crate::trace::log(format!(
                    "link {tab}: {what}: the tab is at another document instead of the page the link was on (a redirect, an error page or another navigation): trying fallback"
                ));
                return self.link_elsewhere(tab, &session, &press).await;
            }
            // 양식 결과의 GET이 잘 열렸는지 아직 모른다(오류 응답이면 복사본으로 돌아간다): 그 문서에서 누르지 않는다
            if post_pending {
                tokio::time::sleep(POLL).await;
                continue;
            }
            let t1 = *live_since.get_or_insert_with(Instant::now);
            let arg = serde_json::to_value(&press).unwrap_or(Value::Null);
            // 되살린 문서에 그 링크가 나타나기를(또는 문서를 다 읽기를) 기다린다
            // A parsed anchor can still acquire a duplicate before interactive.
            // Probe until GIVE_UP; never attempt dispatch merely because time passed.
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
                // 동결 때 속성을 적어 둔 평범한 링크는 문서를 다 읽으면(`interactive`: Referer 정책 `<meta name=referrer>`까지 읽었다) 그 링크를 더 기다리지 않고
                // 만들어 누른다: 같은 문서에서 같은 속성의 링크를 누른 것이라 크롬이 보내는 요청과 같다(스크립트가 늦게 그리는 링크를 기다리지 않는다).
                // 문서를 읽는 중에는 만들어 누르지 않는다: 문서가 시작한 이동은 그 문서의 읽기를 멈추므로, 그 링크가 내려받기·204여서 새 문서가 오지 않으면
                // 되살린 페이지가 반쯤 읽힌 채 남는다(사용자는 아직 그려지지 않은 링크를 누를 수 없다. 그 페이지의 링크가 나타나면 그것을 누른다).
                // 스크립트가 맡은 링크나 속성을 모르는 링크는 문서와 그 자원을 다 읽을 때까지 그 페이지의 링크를 기다린다(페이지의 처리기가 그 눌림을 받아야 한다)
                let found = p.get("found").and_then(Value::as_bool) == Some(true);
                let ready = p.get("ready").and_then(Value::as_str).unwrap_or("loading");
                if p["ambiguous"] == true {
                    return None;
                }
                let go = ((found || (press.known && press.plain)) && ready != "loading") || (ready == "complete" && complete_at.get_or_insert_with(Instant::now).elapsed() >= LATE_RENDER);
                if !go {
                    tokio::time::sleep(POLL).await;
                    continue;
                }
                if !found && p.get("unlike").and_then(Value::as_u64).is_some_and(|n| n > 0) {
                    crate::trace::log(format!("link {tab}: the live page has the address only on links unlike the one pressed: making it with the recorded attributes"));
                }
            }
            self.link_ours(tab, &press.href);
            // 그 눌림으로 이 탭에서 이동이 시작되는지 본다(`go_link`): 새 탭으로 여는 링크여도 페이지의 처리기가 이 탭을 옮길 수 있다. 누르기 전부터 받는다
            let rx = Some(self.cdp.subscribe());
            let r = page::call_top_as_user(&self.cdp, &session, tab, LINK_CLICK, &[arg]).await;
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
                _ => return None,
            }
        }
    }

    /// 예전처럼 복사본 `at`에서 그 링크로 간다: 복사본의 그 앵커(없으면 Referer를 보내지 않는 같은 링크)를 사용자 활성화와 함께 누른다.
    /// False only for an explicit pre-dispatch document change. An unknown result is terminal.
    async fn link_from_copy(&self, tab: &str, session: &str, press: &Press, copy: Option<&str>, at: &str) -> bool {
        let Some(p) = press.copy_arg(self.base(), copy, at) else { return true };
        self.link_ours(tab, &press.href);
        let reply = page::call_top_as_user(&self.cdp, session, tab, LINK_CLICK, &[p]).await;
        match reply.as_ref().ok().and_then(Value::as_str) {
            Some("moved") => false,
            Some(v @ ("live" | "made" | "live-prevented")) => {
                crate::trace::log(format!("link {tab}: dispatched on the copy: {v}"));
                true
            }
            _ => {
                crate::trace::log(format!("link {tab}: copy click unconfirmed; not retrying"));
                true
            }
        }
    }

    /// 되살린 페이지에서 누를 수 없다: 탭이 복사본이면 예전처럼 복사본에서, 아니면(또는 그것도 안 되면) `link_elsewhere`로 간다.
    /// 이 탭을 옮기는 이동을 보냈으면 보내기 전부터 받은 이벤트(`link_elsewhere`).
    async fn link_fallback(&self, tab: &str, session: &str, press: &Press, copy: Option<&str>) -> Option<Receiver<Event>> {
        let at = page::metrics(&self.cdp, session, tab).await.map(|m| m.href).unwrap_or_default();
        if frozen_url::is_frozen(self.base(), &at) && self.link_from_copy(tab, session, press, copy, &at).await {
            return None;
        }
        self.link_elsewhere(tab, session, press).await
    }

    /// 탭에 복사본도 그 링크가 있던 문서도 없다(원래 주소가 다른 곳으로 리다이렉트했다, 오류 화면 …): 예전에 복사본에서 가던 것처럼 Referer와 연 쪽 없이
    /// 그 주소로 간다. 새 탭으로 여는 눌림은 새 탭(Shift만이면 새 창)으로, 그 밖에는 이 탭에서(`open_how`).
    /// 지금 문서에서 링크를 만들어 누르지 않는다: 링크가 없던 문서의 출처·Referer로 가게 된다.
    /// 이 탭에서 이동을 보냈으면 보내기 전부터 받은 이벤트(그 이동이 들어서는지 본다: `go_link`).
    async fn link_elsewhere(&self, tab: &str, session: &str, press: &Press) -> Option<Receiver<Event>> {
        let (new_tab, background, new_window) = open_how(press.m, press.b, &press.tg);
        let mut rx = None;
        let r = if new_tab {
            self.cdp.browser("Target.createTarget", json!({ "url": press.href, "background": background, "newWindow": new_window })).await.map(|_| ())
        } else {
            self.link_ours(tab, &press.href);
            rx = Some(self.cdp.subscribe());
            self.cdp.page(session, "Page.navigate", json!({ "url": press.href, "transitionType": "link" })).await.map(|_| ())
        };
        let place = if new_window { "a new window" } else if new_tab { if background { "a background tab" } else { "a new tab" } } else { "this tab" };
        crate::trace::log(format!(
            "link {tab}: followed the old way in {place}: {}",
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
        LinkRect { x, y: 10.0, w: 20.0, h: 10.0, href: href.into(), new_tab, plain: true, rel: rel.map(String::from), rp: rp.map(String::from), target }
    }

    #[test]
    fn even_an_exact_coordinate_cannot_prove_which_duplicate_row_was_clicked() {
        let links = [
            link("https://a.com/x", 0.0, false, Some("noreferrer"), Some("")),
            link("https://a.com/x", 500.0, true, Some("opener"), Some("unsafe-url")),
            link("https://a.com/y", 495.0, false, Some(""), Some("")),
        ];
        let rec = |tg: &str, rel: &str, rp: &str| Some(Recorded { tg: tg.into(), tgx: true, rel: Some(rel.into()), rp: rp.into(), plain: true, fragments: 1 });
        assert_eq!(recorded_attrs(&links, "https://a.com/x", 510.0, 15.0), None);
        assert_eq!(recorded_attrs(&links, "https://a.com/x", 10.0, 15.0), None);
        assert_eq!(recorded_attrs(&links, "https://a.com/y", 505.0, 15.0), rec("", "", ""));
        // 주소는 같은 꼴로 견준다(호스트의 대소문자, 빈 경로)
        assert_eq!(recorded_attrs(&[link("https://a.com/", 0.0, false, Some(""), None)], "https://A.com", 0.0, 0.0), rec("", "", ""));
        // 스크립트가 맡은 링크였다는 표시도 함께 온다(그 링크는 되살린 페이지의 링크가 나타나기를 기다린다)
        let mut js = link("https://a.com/m", 0.0, false, Some(""), Some(""));
        js.plain = false;
        assert_eq!(recorded_attrs(&[js], "https://a.com/m", 0.0, 0.0).map(|r| r.plain), Some(false));
    }

    #[test]
    fn wrapped_anchor_survives_storage_but_a_second_node_at_the_same_point_does_not() {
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
        assert!(press.copy_arg(base, Some("c2"), &held).is_none());
        let mut scripted = wrapped.clone();
        scripted[1].plain = false;
        assert!(Press::new(&click, recorded_attrs(&scripted, href, click.x, click.y), orig).copy_arg(base, Some("c1"), &held).is_none());
        assert!(recorded_attrs(&wrapped[1..], href, 10.0, 25.0).is_none());
        assert!(recorded_attrs(&rows(true), href, 10.0, 25.0).is_none());
    }

    #[test]
    fn links_of_old_copies_keep_their_new_tab_but_not_rel() {
        // 속성을 적기 전의 복사본: 새 탭 링크였는지는 안다(만들어 누를 때 새 탭으로 연다). rel·referrerpolicy는 모른다(Referer를 보내지 않는다)
        let old = recorded_attrs(&[link("https://a.com/x", 0.0, true, None, None)], "https://a.com/x", 0.0, 0.0);
        assert_eq!(old, Some(Recorded { tg: "_blank".into(), tgx: false, rel: None, rp: String::new(), plain: true, fragments: 1 }));
        let c = LinkClick { href: "https://a.com/x".into(), x: 0.0, y: 0.0, m: 0, b: 0 };
        let p = Press::new(&c, old, "https://a.com/");
        assert!(p.tgk && !p.tgx && !p.known && p.tg == "_blank", "{p:?}");
        // 적은 링크가 아니면 아무것도 모른다
        assert_eq!(recorded_attrs(&[link("https://a.com/x", 0.0, false, Some(""), None)], "https://a.com/z", 0.0, 0.0), None);
        let p = Press::new(&c, None, "https://a.com/");
        assert!(!p.tgk && !p.tgx && !p.known && p.tg.is_empty(), "{p:?}");
        // 복사본에서 누를 때는 적은 속성으로 고르지 않고 그 복사본에서만 누른다
        let p = Press::new(&c, Some(Recorded { tg: "_blank".into(), tgx: true, rel: Some("opener".into()), rp: String::new(), plain: true, fragments: 1 }), "https://a.com/");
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
        let rec = |tg: &str| Some(Recorded { tg: tg.into(), tgx: true, rel: Some(String::new()), rp: String::new(), plain: true, fragments: 1 });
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
