//! 뷰포트 밖까지 찍는 동안(`captureBeyondViewport`) 페이지가 받는 `resize`를 붙잡아 두고, 페이지가 1px 폭으로 배치되지 않게 한다.
//!
//! 크로미움은 그런 찍기마다 보기 크기를 잠깐 1×1로 바꿨다가 찍을 크기로 바꾸고, 찍은 뒤 되돌린다(`content/browser/devtools/protocol/page_handler.cc`의 스크롤바 우회: `tmp_params.view_size = gfx::Size(1, 1)`).
//! 페이지는 찍기마다 `resize`와 `visualViewport`의 `resize`를 받고, 때로는 그 처리기에서 `innerWidth`·`innerHeight`를 1로 읽는다(실측: 크롬 155, 100vh를 스크립트로 맞추는 페이지가
//! 첫 화면 높이를 1px로 줄였다). 받은 처리기가 슬라이드를 처음으로 돌리거나 메뉴를 닫으면 그 뒤에 찍은 타일과 HTML 복사본 재료에 그 모습이 담긴다.
//!
//! 그 처리기가 배치를 읽으면 문서 전체가 1px 폭으로 다시 배치된다: 긴 위키백과 글은 찍기 한 번마다 16초가 걸려 동결이 `timeout: metrics`로,
//! 또는 그 사이 가림막이 풀려 `viewport capture expired or became visible`로 끝났다.
//!
//! 그래서 찍는 동안 ① 문서 뿌리(`html`)의 최소 크기를 지금 크기로 묶어 1px 폭 배치를 막고(늘 보이는 스크롤 막대의 자리도 묶는다: `GUTTER`)
//! ② 브라우저가 보내는 두 `resize`를 페이지의 처리기보다 먼저 받아 넘기지 않는다.
//! ③ 스크롤 앵커링을 끈다: 미디어 쿼리는 1×1 보기를 그대로 보아 반응형 페이지가 잠깐 좁은 화면 배치가 되고(격자가 한 줄로 쌓이고 머리가 낮아진다),
//!   앵커링이 기준 요소가 움직인 만큼 스크롤을 옮기면 크로미움은 찍은 뒤에도 그 자리를 남긴다(실측: books.toscrape에서 30px 아래로 밀려 그 자리로 얼렸다).
//! 같은 대상의 처리기는 붙인 차례로 불리므로(잡기 단계라도 대상 자신에서는 그렇다) 페이지보다 먼저 붙어야 한다: 새 문서마다 격리 세계에 미리 붙여 두고(`HOOK`) 찍는 동안만 켠다.
//! 다만 주소를 받아 새로 연 탭의 첫 문서는 스크립트를 심기 전에 읽혀(실측: 자동 붙이기가 멈춰 세워도 그렇다) 그 문서가 먼저 붙인 처리기는 이벤트를 받는다.
//! 페이지가 스스로 보내는 `resize`(`dispatchEvent(new Event('resize'))`: 대시보드가 차트를 다시 재게 할 때 쓴다)는 붙잡지 않는다(`isTrusted`).
//! 끝날 때 브라우저의 `resize`를 붙잡은 적이 있고 크기가 처음과 다르면(그사이 진짜로 바뀌었다) 한 번 알려 준다.
//! `matchMedia`의 `change`는 페이지가 만든 객체마다 따로 오므로 붙잡을 수 없다(그때 `matches`는 바뀌지 않은 값이다).
//!
//! 문서 안의 상태는 기한이 있는 임대다: 컨트롤러가 보낸 절대 시각(`Date.now()` 기준)까지만 켜져 있고, 컨트롤러가 살아 있는 동안 짧게(`RENEW_EVERY`) 늘린다.
//! 처리기는 이벤트마다 시계로 기한을 보므로, 타이머가 멈춰 있었어도(뒤로·앞으로 캐시에 들어갔던 문서) 기한이 지난 임대는 아무것도 붙잡지 않는다.
//! 뿌리 크기 시트는 놓기, 기한 타이머, `pagehide`·`pageshow` 가운데 먼저 오는 것이 뗀다.
//! 그래서 컨트롤러의 놓기가 그 문서에 닿지 못해도(명령이 한도에 걸린 뒤 늦게 돌았다, 사용자가 와서 링크를 따라갔다가 뒤로 왔다) 문서는 곧 제자리로 돌아온다.
//! 걸기·늘리기는 같은 명령이고(같은 열쇠면 몇 번 보내도 같다) 보낼 때 정한 기한을 실어 보내므로, 컨트롤러가 기다리다 그만둔 뒤 늦게 도는 것은 이미 지난 기한이라 아무것도 하지 않는다.
//! 기한이 지나 풀린 임대는 컨트롤러가 살아 있는 동안 다음 늘리기가 다시 건다: 렌더러가 2초 넘게 바빴으면(큰 대시보드의 DOM 스냅샷) 그사이 늘리기가 모두 늦게 돌아 임대가 지난다.
//! 놓기와 문서를 떠나는 것(`pagehide`·`pageshow`)은 그 열쇠를 끝낸다: 뒤에 오는 걸기는 다시 걸지 않는다.
//! 뷰포트 밖까지 찍기는 찍기 직전에 임대를 살아 있게 하고(`Leases::keep`), 걸지 못하면 찍지 않는다.
//!
//! 탭이 다시 보이게 돼도 문서는 스스로 풀지 않는다: 그때 찍기가 한창이면 그 찍기가 보내는 `resize`가 막 돌아온 사용자 앞에서 페이지의 처리기에 간다
//! (슬라이드가 처음으로, 차트가 확대를 처음으로 돌아간다. 실측: 크롬 156). 컨트롤러는 다음 찍기 앞에서 사용자가 온 것을 보고 그만두고, 놓기는 보낸 찍기 명령이 끝난 뒤에(크로미움이 보기 크기를
//! 되돌린 뒤에) 보낸다. 그때까지 늘리기도 이어 간다. 컨트롤러가 사라지면 기한(늘리기 없이 `LEASE_MS`)이 푼다.
use crate::{cdp::Cdp, error::{Error, Result, other}, page, util::now_ms};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 한 번 걸거나 늘릴 때 주는 임대 기간(ms). 컨트롤러가 사라져도 문서는 이만큼 뒤에 제자리로 돌아온다.
const LEASE_MS: u64 = 2_000;
/// 임대를 늘리는 간격.
const RENEW_EVERY: Duration = Duration::from_millis(500);
/// 찍기 직전의 걸기(`Link::hold`)가 걸렸다는 답을 받은 뒤에도 그 기한까지 이만큼(ms)은 남아야 찍기를 보낸다: 찍기를 보내고 다음 늘리기가 닿기까지의 몫.
const SEND_MARGIN_MS: u64 = 500;
/// 찍기 직전에 임대를 살아 있게 하지 못해 그 찍기를 보내지 않았다(`Leases::keep`, `lost`).
const LOST: &str = "the capture could not hold the page's resize events";

/// 이 오류는 뷰포트 밖까지 찍기를 임대 없이 보내지 않으려고 그만둔 것인가(`Leases::keep`). 그런 판은 이번에는 얼리지 않는다.
pub(crate) fn lost(e: &Error) -> bool {
    matches!(e, Error::Other(m) if m == LOST)
}

/// 탭마다 지금 걸려 있는 임대(`Inner::quiet_leases`).
#[derive(Default)]
pub(crate) struct Leases(Arc<Mutex<HashMap<String, Arc<Link>>>>);

impl Leases {
    /// 이 탭에 임대가 걸려 있으면 지금부터 `LEASE_MS` 동안 살아 있게 한다(기한이 지나 풀렸으면 다시 건다). 걸려 있지 않으면 할 일이 없다.
    /// 살리지 못했으면(문서가 떠났다, 렌더러가 한도 넘게 바쁘다) `lost`인 오류: 그 찍기는 보내지 않는다.
    pub(crate) async fn keep(&self, id: &str) -> Result<()> {
        let link = self.0.lock().unwrap().get(id).cloned();
        match link {
            Some(l) if !l.hold().await => Err(other(LOST)),
            _ => Ok(()),
        }
    }
}

/// 한 임대가 걸린 문서와 열쇠.
pub(crate) struct Link {
    cdp: Cdp,
    session: String,
    /// 건 문서의 격리 세계(실행 문맥 id). 늘리기·놓기는 이 문서에만 간다: 탭이 다른 문서로 갔으면 그 문맥이 없어 아무 데서도 돌지 않는다.
    ctx: Option<Value>,
    key: String,
    /// 걸기 스크립트(`arm_script`).
    script: String,
}

impl Link {
    /// 보내는 지금부터 `LEASE_MS`까지의 기한으로 건다(늘린다). 페이지의 답: 걸려 있다(true), 기한이 지난 뒤에 돌았거나 그 열쇠가 끝났다(false).
    async fn arm_at(&self, ctx: &Value, sent: u64) -> Result<Value> {
        page::call_in(&self.cdp, &self.session, ctx, &self.script, &[json!(self.key), json!(sent + LEASE_MS)]).await
    }

    /// 지금부터 `LEASE_MS` 동안 살아 있게 한다. 보낸 것이 기한 뒤에 돌았으면(렌더러가 그동안 바빴다) 한 번 더 보낸다.
    /// 걸렸어도 답이 그 기한에 바짝 붙어(`SEND_MARGIN_MS` 안) 왔으면 한 번 더 보낸다: 렌더러가 기한 직전에 돌렸으면 찍기는 기한이 지난 뒤에 나간다.
    async fn hold(&self) -> bool {
        let Some(ctx) = &self.ctx else { return false };
        for _ in 0..2 {
            let sent = now_ms();
            match super::quick("quiet", self.arm_at(ctx, sent)).await {
                Ok(Value::Bool(true)) if now_ms() + SEND_MARGIN_MS < sent + LEASE_MS => return true,
                Ok(Value::Bool(true)) => continue,
                Ok(Value::Bool(false)) if now_ms() >= sent + LEASE_MS => continue,
                _ => return false,
            }
        }
        false
    }
}

/// 새 문서마다 격리 세계(`js::WORLD`)에 페이지 스크립트보다 먼저 심는다: 임대(`__trQuiet`)가 기한 안이면 브라우저가 보낸 `resize`를 넘기지 않는다.
pub(crate) const HOOK: &str = r#"(() => {
  if (globalThis.__trQuietOn) return;
  globalThis.__trQuietOn = true;
  const stop = (e) => {
    const q = globalThis.__trQuiet;
    // The page's own resize (dashboards dispatch one to make charts remeasure) is not ours to hold back.
    if (!q || !e.isTrusted) return;
    // Checked by the clock: a lease whose timer never ran (the document sat in the back/forward cache) holds nothing back.
    if (Date.now() >= q.until) { q.end(false); return; }
    q.held = true;
    e.stopImmediatePropagation();
  };
  addEventListener('resize', stop, true);
  if (globalThis.visualViewport) visualViewport.addEventListener('resize', stop, true);
})()"#;

const ARM: &str = r#"((key, until) => {
 HOOK;
 // Sent with its deadline fixed at send time: an arm that runs after the controller stopped waiting arms nothing,
 // and neither does one for a key that was released or whose document was left.
 if (Date.now() >= until || globalThis.__trQuietGone === key) return false;
 const old = globalThis.__trQuiet;
 // Renewal: the same key arms again while the controller lives, so a lease that lapsed while the renderer was busy comes back.
 if (old && old.key === key) { old.until = Math.max(old.until, until); return true; }
 if (old) old.end(false);
 const vv = visualViewport, w0 = [innerWidth, innerHeight], v0 = vv && [vv.width, vv.height, vv.scale];
 // The root keeps its present size while the view is 1x1, so whatever lays the page out then does not lay it out one pixel wide.
 // It keeps the gutter of a classic scrollbar too: the scrollbar goes while the view covers the whole page, and without its gutter
 // the content would widen by its width.
 // Scroll anchoring is off meanwhile: media queries still see the 1x1 view, so a responsive page lays out its narrow form for a moment
 // (a grid stacks, a header gets lower), anchoring moves the scroll by how far the anchor moved, and the browser keeps that offset after the shot.
 let sheet = null;
 try {
   const cs = getComputedStyle(document.documentElement);
   sheet = new CSSStyleSheet();
   sheet.replaceSync(`html{min-width:${cs.width}!important;min-height:${cs.height}!important;overflow-anchor:none!important;${GUTTER}}`);
   document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
 } catch (_) { sheet = null; }
 // The HTML copy's capture (same world) leaves `sheet` out: it is ours, not the page's.
 const q = { key, until, held: false, sheet, timer: 0 };
 const left = (e) => { if (e.type === 'pagehide' || e.persisted) { globalThis.__trQuietGone = key; q.end(false); } };
 // Becoming visible ends nothing here: a shot still in flight sends its resize afterwards (with the view 1x1 for a moment), and with nothing
 // holding it the page would handle it in front of the user who just came back. The controller sees the user came back before its next shot
 // and releases once the shot in flight has returned.
 q.end = (deliver) => {
   if (globalThis.__trQuiet !== q) return;
   delete globalThis.__trQuiet; clearTimeout(q.timer);
   removeEventListener('pagehide', left, true); removeEventListener('pageshow', left, true);
   if (sheet) try { document.adoptedStyleSheets = document.adoptedStyleSheets.filter((s) => s !== sheet); } catch (_) {}
   // One resize for the browser's that were held back, if the size really changed meanwhile.
   if (!deliver || !q.held) return;
   if (innerWidth !== w0[0] || innerHeight !== w0[1]) dispatchEvent(new Event('resize'));
   if (vv && (vv.width !== v0[0] || vv.height !== v0[1] || vv.scale !== v0[2])) vv.dispatchEvent(new Event('resize'));
 };
 const tick = () => { if (Date.now() >= q.until) q.end(true); else q.timer = setTimeout(tick, q.until - Date.now() + 5); };
 q.timer = setTimeout(tick, until - Date.now() + 5);
 addEventListener('pagehide', left, true); addEventListener('pageshow', left, true);
 globalThis.__trQuiet = q;
 return true;
})"#;

/// 늘 보이는 스크롤 막대(마우스를 쓰는 맥의 기본)가 지금 문서의 자리를 차지하면 그 자리를 묶는 선언(`scrollbar-gutter: stable`), 아니면 빈 글.
/// 뷰포트 밖까지 찍는 동안에는 보기가 페이지 전체를 덮어 막대가 사라진다. 자리를 묶지 않으면 찍을 때마다 내용이 막대 폭(15px)만큼 넓게 다시 배치되어
/// 페이지의 크기 관찰 콜백이 불리고, 타일과 HTML 복사본의 기준 화면이 사용자가 보던 폭과 다르게 찍혔다.
/// HTML 복사본의 기준 화면을 찍을 때 숨기는 막대(`hybrid::capture`)도 묶인 자리는 남긴다. 복사본을 검증하는 숨은 대상도 같은 선언으로 같은 폭에 배치한다(`hybrid::verify`).
/// 페이지가 스스로 정한 `scrollbar-gutter`는 그대로 둔다.
pub(crate) const GUTTER: &str = "(innerWidth - document.documentElement.clientWidth > 0 && getComputedStyle(document.documentElement).scrollbarGutter === 'auto' ? 'scrollbar-gutter:stable!important;' : '')";

/// 걸기 스크립트(`ARM`에 `HOOK`과 `GUTTER`를 넣은 것).
fn arm_script() -> String {
    ARM.replacen("HOOK;", &format!("{HOOK};"), 1).replacen("${GUTTER}", &format!("${{{GUTTER}}}"), 1)
}

const RELEASE: &str = "k => { globalThis.__trQuietGone = k; const q = globalThis.__trQuiet; if (q && q.key === k) q.end(true); return true; }";

pub(crate) struct Quiet(Option<Held>);

/// 걸어 둔 임대 하나(`Quiet`). 놓을 때 통째로 따로 도는 작업에 넘긴다(`Held::release`).
struct Held {
    link: Arc<Link>,
    /// 이 임대를 적어 둔 표(`Inner::quiet_leases`)와 탭.
    leases: Arc<Mutex<HashMap<String, Arc<Link>>>>,
    id: String,
    renew: Option<tokio::task::JoinHandle<()>>,
    /// 이 탭의 찍기 차례(`capture::CaptureLocks::turn`): 놓기는 보낸 찍기 명령이 끝난 뒤에 보낸다.
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl Held {
    /// 놓는다. 이 탭에 보낸 찍기 명령이 있으면 그것이 실제로 끝날 때까지(크로미움이 보기 크기를 되돌린 뒤) 늘리기를 이어 가며 기다린다:
    /// 그 전에 놓으면 그 찍기가 보내는 `resize`가 페이지에 간다. 끝난 뒤에는 늘리기를 멈추고 놓기를 보낸다.
    async fn release(mut self) {
        {
            let mut m = self.leases.lock().unwrap();
            if m.get(&self.id).is_some_and(|l| Arc::ptr_eq(l, &self.link)) {
                m.remove(&self.id);
            }
        }
        let _turn = self.turn.clone().lock_owned().await;
        if let Some(r) = self.renew.take() {
            r.abort();
        }
        if let Some(ctx) = &self.link.ctx {
            let _ = super::quick("quiet", page::call_in(&self.link.cdp, &self.link.session, ctx, RELEASE, &[json!(self.link.key)])).await;
        }
    }
}

impl Quiet {
    /// 붙잡기 시작한다. 걸지 못했으면(문맥이 없다, 렌더러가 바쁘다) 뷰포트 밖까지 찍기 직전에 다시 걸어 보고(`Leases::keep`), 그래도 안 되면 찍지 않는다.
    /// 앱이 붙기 전에 열린 문서라 `HOOK`이 없으면 지금 붙인다(그 문서의 처리기보다는 늦다).
    pub(crate) async fn arm(cdp: &Cdp, leases: &Leases, locks: &crate::capture::CaptureLocks, session: &str, id: &str) -> Quiet {
        let key = format!("q{}", crate::util::new_id());
        let ctx = super::quick("quiet", page::top_world(cdp, session, id)).await.ok();
        let script = arm_script();
        let link = Arc::new(Link { cdp: cdp.clone(), session: session.into(), ctx: ctx.clone(), key, script });
        leases.0.lock().unwrap().insert(id.to_string(), link.clone());
        let mut held = Held { link: link.clone(), leases: leases.0.clone(), id: id.to_string(), renew: None, turn: locks.turn(id) };
        let Some(ctx) = ctx else { return Quiet(Some(held)) };
        // 한도에 걸려도 그만이다: 늦게 돌면 기한이 지나 아무것도 하지 않고, 아래 늘리기와 찍기 직전의 걸기(`Leases::keep`)가 다시 건다
        let _ = super::quick("quiet", link.arm_at(&ctx, now_ms())).await;
        held.renew = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(RENEW_EVERY).await;
                let sent = now_ms();
                match link.arm_at(&ctx, sent).await {
                    Ok(Value::Bool(true)) => {}
                    // 기한이 지난 뒤에 돌았다(렌더러가 그동안 바빴다): 다음 늘리기가 다시 건다
                    Ok(Value::Bool(false)) if now_ms() >= sent + LEASE_MS => {}
                    // 그 문서를 떠났거나 사라졌다
                    _ => break,
                }
            }
        }));
        Quiet(Some(held))
    }

    /// 놓는다(`Held::release`). 놓기는 따로 도는 작업이 하므로 기다리는 사이 이 future가 버려져도 끝까지 간다. 그만두는 길에서 버려져도 같다(`Drop`).
    pub(crate) async fn release(mut self) {
        if let Some(h) = self.0.take() {
            let _ = tokio::spawn(h.release()).await;
        }
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            tokio::spawn(h.release());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::Controller;
    use crate::fakebrowser::{FakeBrowser, Reply};
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;

    /// 찍기 직전의 걸기가 걸렸다고 답해도 그 답이 기한에 바짝 붙어 왔으면(렌더러가 기한 직전에 돌렸다) 한 번 더 건 뒤에야 찍는다.
    /// 예전에는 그 답을 그대로 받아, 찍기가 기한이 지난 임대 아래에서 나갔다(그 찍기의 `resize`가 페이지에 간다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_arm_answered_at_its_deadline_is_renewed_before_the_shot() {
        let (fb, link) = FakeBrowser::new();
        let data = std::env::temp_dir().join(format!("trcore-quiet-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = Settings { data_dir: data, auto: false, tick_ms: 600_000, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let arms = |fb: &FakeBrowser| fb.calls("Runtime.evaluate").into_iter().filter(|r| r.params["expression"].as_str().unwrap_or("").contains("__trQuietGone")).collect::<Vec<_>>();
        // 첫 걸기는 답을 미뤘다가 기한 직전에 "걸렸다"고 답한다. 다음 걸기는 곧바로 답한다(기본 답)
        let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
        fb.set_hook(move |r| (r.method == "Runtime.evaluate" && r.params["expression"].as_str().unwrap_or("").contains("__trQuietGone") && first.swap(false, std::sync::atomic::Ordering::SeqCst)).then_some(Reply::Pending));
        let script = arm_script();
        let l = Link { cdp: ctl.0.cdp.clone(), session: "S9".into(), ctx: Some(json!(7)), key: "q1".into(), script };
        let held = tokio::spawn(async move { l.hold().await });
        while arms(&fb).is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(LEASE_MS - SEND_MARGIN_MS / 2)).await;
        fb.complete(arms(&fb)[0].id, Reply::Ok(json!({ "result": { "type": "boolean", "value": true } })));
        assert!(held.await.unwrap(), "held after renewing");
        assert_eq!(arms(&fb).len(), 2, "the late answer was renewed once more before the shot");
        ctl.stop();
    }
}
