//! 되살림: 동결 화면의 원래 주소를 불러오고(기록 항목 교체) 저장한 스크롤 위치로 돌려 놓는다.
//! 동결 화면의 스크롤 위치 관리도 여기 있다(저장 위치로 가기, 사용자가 옮겼는지 판단).
use crate::controller::{Home, Inner, NavWatch, Restore};
use crate::error::{Result, other};
use crate::frozen_url;
use crate::js;
use crate::page;
use crate::session::{PaneReadings, apply_readings};
use crate::store::{Fidelity, Pane};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 스크롤 위치가 이만큼 안이면 같은 위치로 본다.
pub(crate) const POS_TOLERANCE: i64 = 2;
/// 되살린 페이지에서 위치를 지켜 주는 시간: 로드가 끝난 뒤 이 시간 동안 목표에 머물면 끝낸다.
const RESTORE_HOLD: Duration = Duration::from_millis(1500);
const RESTORE_MAX: Duration = Duration::from_secs(10);
/// 문서가 아직 불러와지는 중이거나(느린 연결·무거운 페이지) 다 불러온 직후라 저장 위치에 아직 못 닿았으면 `RESTORE_MAX`를 넘어서도 계속 시도하는 한도(되살림을 시작한 때부터).
/// 예전에는 로드가 10초를 넘기면 페이지가 길어질 때를 기다리지 않고 포기해, 뒤늦게 도착한 본문이 맨 위에 남았다.
const RESTORE_LOADING_MAX: Duration = Duration::from_secs(45);

/// 두 주소가 같은 사이트인가: 스킴과 맨 앞의 "www."를 빼고 호스트가 같다(시작 때 복원이 맡긴 자리를 리다이렉트로 닿은 문서에 맞출지 본다).
fn same_site(a: &str, b: &str) -> bool {
    let host = |u: &str| url::Url::parse(u).ok().map(|u| u.host_str().unwrap_or("").to_ascii_lowercase()).map(|h| h.strip_prefix("www.").map(String::from).unwrap_or(h));
    host(a).is_some_and(|h| Some(h) == host(b))
}
/// 문서를 다 불러온 뒤에도 (아직 자리에 닿지 못했으면) 이만큼은 더 기다린다.
const RESTORE_AFTER_LOAD: Duration = Duration::from_secs(6);
/// 안쪽 칸 위의 휠로 되살렸는데 그 칸이 아직 없으면 문서를 다 불러온 뒤 이만큼 기다린다(로드 뒤에 그려지는 메뉴).
const PANE_WAIT: Duration = Duration::from_millis(1500);
/// 맞출 안쪽 칸(`inner`·`panes`)이 있으면 문서를 다 불러온 뒤 이만큼은 계속 지킨다: 로드 뒤에 그려지는 칸을 기다리고, 이미 맞춘 칸을 SPA가 새 요소로 갈아 끼우면 다시 맞춘다.
/// 아직 없는 칸은 덮개를 붙들지 않는다(덮개는 바깥 위치와 나타난 칸이 자리 잡으면 걷힌다). 사용자가 만지면 언제든 그만둔다.
const PANE_LATE: Duration = Duration::from_secs(5);

/// 동결 화면 문서마다 맨 먼저 거는 새 문서 스크립트(격리 세계): 이 기록 항목의 스크롤 복원을 브라우저에서 거두고, 항목에 적어 둔 자리(`trAt`)로 문서를 스스로 옮긴다.
/// 왜: 다시 불러오면(버린 탭을 다시 불러오기, 이미지 복사본이 HTML 복사본으로 바뀌는 다시 불러오기, 뒤로/앞으로 가기) 크로미움이 옛 문서에서 적어 둔 자리로
/// 스스로 돌려 놓는데, 그 자리는 옛 문서의 스크롤 앵커(요소와 그 요소에서의 거리)로 셈하고 사이트의 `scroll-behavior: smooth`를 따라 굴러간다.
/// 그래서 저장 위치로 맞춘 뒤(`go_home`)에 몇 px~십여 px 어긋난 자리에서 끝났다(실측: MDN 600 → 602·609·611·618, 시험 문서 1000 → 1008·1016).
/// 크로미움의 복원을 거두면 그 대신 처음 그림이 맨 위에서 나간다(로드가 끝나야 `go_home`이 온다): 그래서 파서가 문서를 만드는 동안 항목의 자리로 옮긴다
/// (`js::SWAP_IN`처럼. 닿으면, 문서를 다 불러오면, 사용자가 먼저 스크롤·입력하면 그만둔다).
/// 항목의 자리는 컨트롤러가 복사본을 놓을 때(`COPY_HOME`)와 사용자가 옮겨 읽다 스크롤이 멈출 때 적는다(떠날 때(`pagehide`) 적은 `history.state`는 항목에 남지 않았다(실측)).
/// 사용자 스크롤만 적는 것은 문서가 다 만들어지기 전의 잘린 자리를 적지 않으려는 것이다(`TRACKER`의 `__trUserScroll`).
pub(crate) fn copy_scroll_script(base: &str) -> String {
    format!(
        r#"(() => {{
  try {{
    if (window !== top || !{bases}.some((b) => location.href.startsWith(b))) return;
    globalThis.__trCopyDoc = document;
    history.scrollRestoration = 'manual';
    const at = history.state && history.state.trAt;
    if (Array.isArray(at) && at.length === 2 && at.every(Number.isFinite)) {{
      const inputs = ['wheel', 'keydown', 'mousedown', 'touchstart'];
      let done = false;
      const stop = () => {{
        if (done) return;
        done = true;
        mo.disconnect();
        removeEventListener('load', stop);
        for (const t of inputs) removeEventListener(t, onInput, {{ capture: true }});
      }};
      const onInput = (e) => {{ if (e.isTrusted) stop(); }};
      // 문서가 그 자리까지 자라기 전에는 옮기지 않는다: 잘린 중간 자리가 한 번 그려진다(크로미움의 복원도 잘리지 않을 때까지 기다린다).
      // 갈 수 있는 끝은 스크롤 막대를 뺀 폭·높이(`client*`)로 잰다: 늘 보이는 막대(마우스를 쓰는 맥)가 있으면 `inner*`가 막대만큼 커서 끝이 늘 모자라 보였다
      const place = () => {{
        const se = document.scrollingElement;
        if (done || !document.body || !se || se.scrollHeight - se.clientHeight < at[1] || se.scrollWidth - se.clientWidth < at[0]) return;
        scrollTo({{ left: at[0], top: at[1], behavior: 'instant' }});
        if (Math.abs(scrollX - at[0]) <= 2 && Math.abs(scrollY - at[1]) <= 2) stop();
      }};
      const mo = new MutationObserver(place);
      mo.observe(document, {{ childList: true, subtree: true }});
      // 문서가 자라는 것은 요소가 붙을 때만이 아니다(스타일시트·글꼴·그림이 들어올 때): 그리기 직전마다도 본다
      const frame = () => {{ place(); if (!done) requestAnimationFrame(frame); }};
      requestAnimationFrame(frame);
      addEventListener('load', stop);
      for (const t of inputs) addEventListener(t, onInput, {{ capture: true, passive: true }});
      place();
    }}
    addEventListener('scrollend', () => {{
      // 컨트롤러가 놓은 자리(`COPY_HOME`)에서 멈춘 것은 사용자가 고른 자리가 아니다(창이 커서 잘린 자리를 읽던 자리로 적지 않는다)
      if (globalThis.__trHomeMove === true) {{ globalThis.__trHomeMove = false; return; }}
      if (globalThis.__trUserScroll !== true) return;
      try {{ history.replaceState(Object.assign({{}}, history.state, {{ trAt: [Math.round(scrollX), Math.round(scrollY)], trUser: true }}), ''); }} catch (e) {{}}
    }});
  }} catch (e) {{}}
}})()"#,
        bases = serde_json::to_string(&frozen_url::all_bases(base)).unwrap_or_default(),
    )
}

/// 동결 화면을 (x, y)로 옮긴다(`js::SCROLL_TO`처럼 애니메이션 없이). `own`이 거짓이면(컨트롤러가 맡은 읽던 자리가 없다) 이 기록 항목에 적어 둔 자리(`copy_scroll_script`)가 있으면 그리로 간다.
/// 간 목표를 항목에 적는다: 이 항목을 다시 불러오면 문서가 처음 그림부터 그 자리에 선다. 돌려준다: 닿은 자리 `x`·`y`, 간 목표 `tx`·`ty`, 항목의 자리로 갔는지 `entry`.
/// 항목은 복사본 문서일 때만 읽고 쓴다(`copy_scroll_script`가 표시한 문서): 동결 탭의 주소로 열다 실패한 오류 화면에서 `replaceState`를 부르면
/// 항목의 주소가 오류 화면 주소(`chrome-error://chromewebdata/`)로 바뀌어 다시 불러와도 복사본으로 돌아오지 못했다(실측).
/// 사용자가 옮겨 읽다 멈춘 자리(`trUser`)는 컨트롤러가 맡은 자리보다 새것이라 `own`이어도 그리로 간다: 컨트롤러의 자리는 앞선 다시 불러오기 때 읽은 것일 수 있다.
pub(crate) const COPY_HOME: &str = "((x,y,own)=>{const mine=globalThis.__trCopyDoc===document;const s=mine?history.state:null;const a=own&&!(s&&s.trUser)?null:s&&s.trAt;\
const entry=Array.isArray(a)&&a.length===2&&a.every(Number.isFinite);if(entry){x=a[0];y=a[1]}const bx=scrollX,by=scrollY;scrollTo({left:x,top:y,behavior:'instant'});\
if(scrollX!==bx||scrollY!==by)globalThis.__trHomeMove=true;\
if(mine&&!(s&&Array.isArray(s.trAt)&&s.trAt[0]===x&&s.trAt[1]===y))history.replaceState(Object.assign({},s,{trAt:[x,y]}),'');\
return {x:Math.round(scrollX),y:Math.round(scrollY),tx:x,ty:y,entry}})";

// Only address panes known to the captured document. Image copies have markers, not scrolling elements.
const COPY_PANES: &str = r#"((rows, put) => {
  if (!document.querySelector('base[href]') || document.readyState === 'loading') return null;
  const out = [];
  for (const [sel, x, y] of rows) {
    try {
      const parts = sel.split(' /shadow/ ');
      let root = document, el;
      for (const part of parts) {
        const found = root.querySelectorAll(part);
        if (found.length !== 1) { el = null; break; }
        el = found[0]; root = el.shadowRoot;
      }
      if (!el || el === document.scrollingElement || (el.scrollHeight <= el.clientHeight && el.scrollWidth <= el.clientWidth)) continue;
      if (put) el.scrollTo({left: x, top: y, behavior: 'instant'});
      // A larger pane can force the saved offset back to its new end. That is
      // not a new reading. Keep the last requested offset until the user moves away.
      const read = (at, want, max) => Math.abs(want) > max && Math.abs(at - Math.sign(want) * max) <= 1 ? want : Math.round(at);
      out.push([sel, read(el.scrollLeft, x, el.scrollWidth - el.clientWidth), read(el.scrollTop, y, el.scrollHeight - el.clientHeight)]);
    } catch (_) {}
  }
  return out;
})"#;

// A light POST receipt has only an overlay. The live GET can aim at a newer
// reading, but on failure only a captured tile can support that position.
fn receipt_return_position(tiles: &[crate::store::Tile], captured: (i64, i64), requested: (i64, i64)) -> (i64, i64) {
    if tiles.iter().any(|t| t.ok && (i64::from(t.y)..i64::from(t.y) + i64::from(t.h)).contains(&requested.1)) { requested } else { captured }
}

impl Inner {
    async fn read_copy_panes(&self, id: &str, session: &str, copy: &str, fid: &Fidelity) -> PaneReadings {
        let mut rows: PaneReadings = fid.panes.iter().map(|p| (p.sel.clone(), p.x, p.y)).collect();
        if let Some(p) = &fid.inner && !rows.iter().any(|r| r.0 == p.sel) {
            rows.push((p.sel.clone(), p.x, p.y));
        }
        if rows.is_empty() {
            return rows;
        }
        let key = (id.to_owned(), copy.to_owned());
        let mut requested = rows.clone();
        if let Some(saved) = self.session.pane_readings.lock().unwrap().get(&key) {
            for row in &mut requested {
                if let Some(last) = saved.iter().find(|r| r.0 == row.0) { *row = last.clone(); }
            }
        }
        let args = [json!(requested), json!(false)];
        let call = page::call_top(&self.cdp, session, id, COPY_PANES, &args);
        let read = tokio::time::timeout(Duration::from_secs(1), call).await.ok().and_then(Result::ok)
            .and_then(|value| serde_json::from_value::<PaneReadings>(value).ok());
        let st = self.st.lock().unwrap();
        let mut cache = self.session.pane_readings.lock().unwrap();
        if let Some(read) = read && st.frozen.get(id).is_some_and(|f| f.copy == copy && f.home.is_some()) {
            let mut changed = cache.remove(&key).unwrap_or_default();
            for row in read {
                changed.retain(|r| r.0 != row.0);
                if rows.iter().any(|r| r.0 == row.0 && r != &row) {
                    changed.push(row);
                }
            }
            if !changed.is_empty() { cache.insert(key.clone(), changed); }
        }
        cache.get(&key).cloned().unwrap_or_default()
    }

    /// 동결 화면에서 저장 위치로 스크롤하고 실제로 닿은 자리를 기준(home)으로 삼는다.
    pub(crate) async fn go_home(&self, id: &str) {
        let Some((copy, session)) = self.frozen_ctx(id) else { return };
        let Some(meta) = self.store.meta(&copy) else { return };
        // 렌더러를 버렸다 다시 불러온 탭은 처음 얼린 자리가 아니라 사용자가 읽던 자리로 간다(`discard`)
        let resume = self.st.lock().unwrap().frozen.get(id).and_then(|f| f.resume);
        let (x0, y0) = resume.unwrap_or((meta.scroll_x, meta.scroll_y));
        for _ in 0..10 {
            let Ok(v) = page::call_top(&self.cdp, &session, id, COPY_HOME, &[json!(x0), json!(y0), json!(resume.is_some())]).await else { return };
            let (x, y) = (v["x"].as_i64().unwrap_or(0), v["y"].as_i64().unwrap_or(0));
            let (to_x, to_y) = (v["tx"].as_i64().unwrap_or(x0), v["ty"].as_i64().unwrap_or(y0));
            // 레이아웃이 끝나기 전에는 위치가 잘릴 수 있어 몇 번 다시 해 본다
            if (x - to_x).abs() <= POS_TOLERANCE && (y - to_y).abs() <= POS_TOLERANCE || self.page_is_done(&session, id).await {
                // HTML 복사본이면 안쪽 스크롤 상자도 동결 때의 자리로(이미지 복사본에는 그런 상자가 없다)
                let _ = page::call_top(&self.cdp, &session, id, js::COPY_INNER_SCROLL, &[]).await;
                let readings = self.session.pane_readings.lock().unwrap().get(&(id.to_owned(), copy.clone())).cloned();
                if let Some(rows) = readings {
                    let _ = page::call_top(&self.cdp, &session, id, COPY_PANES, &[json!(rows), json!(true)]).await;
                }
                if let Ok(m) = page::metrics(&self.cdp, &session, id).await {
                    if let Some(f) = self.st.lock().unwrap().frozen.get_mut(id) {
                        f.home = Some(Home { x: m.x, y: m.y, vw: m.vw, vh: m.vh });
                        // 항목에 적힌 읽던 자리(사용자가 옮겨 읽다 떠났다가 뒤로/앞으로 가기로 돌아왔다)로 갔다: 버린 탭처럼 이 자리가 이 화면의 읽던 자리다
                        // (세션이 저장하고, 되살리면 이 자리에서 이어 가고, 창 크기가 바뀌어도 이리로 간다)
                        if v["entry"] == json!(true) && (to_x, to_y) != (meta.scroll_x, meta.scroll_y) {
                            f.resume = Some((to_x, to_y));
                        }
                    }
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// 세션 복원이 동결 화면(`page`: 복사본이나 자리표시 id)으로 연 탭 `id`가 돌아갈 위치를 맡긴다. 그 화면의 동결 상태가 이미 생겼으면 바로 적고,
    /// 아니면 생길 때(`on_target_info`) 가져가게 둔다(`State::reading_at`).
    pub(crate) fn leave_reading_at(&self, id: &str, page: &str, at: (i64, i64)) {
        let mut st = self.st.lock().unwrap();
        match st.frozen.get_mut(id) {
            Some(f) if f.copy == page => {
                if f.resume.is_none() {
                    f.resume = Some(at);
                }
            }
            _ => {
                st.reading_at.insert((id.to_string(), page.to_string()), at);
            }
        }
    }

    /// 보이는 동결 탭에서 사용자가 복사본을 저장 위치에서 옮겨 읽는 자리를 적어 둔다(`FrozenRt::seen`, 저장 위치로 돌아왔으면 지운다).
    /// 세션은 이 자리를 저장한다(`saved_tab`): 복사본을 읽다 앱을 끝내면 다음 실행이 동결 때의 자리가 아니라 읽던 자리로 연다.
    /// 주기마다(1초) 보이는 탭만 본다: 사용자가 옮길 수 있는 것은 보이는 탭이고, 다른 탭으로 가면 마지막에 본 자리가 남는다. 앱을 끝낼 때도 한 번 본다(`refresh_for_quit`).
    pub(crate) async fn reading_tick(&self) {
        let ids: Vec<(String, String, String, Home)> = {
            let st = self.st.lock().unwrap();
            self.session.pane_readings.lock().unwrap().retain(|(id, _), _| st.tabs.get(id).is_some());
            st.tabs
                .list()
                .into_iter()
                .filter(|t| t.visible && t.attached)
                .filter_map(|t| {
                    let f = st.frozen.get(&t.id).filter(|f| !f.lazy)?;
                    Some((t.id.clone(), st.session_of_tab.get(&t.id)?.clone(), f.copy.clone(), f.home?))
                })
                .collect()
        };
        for (id, session, copy, home) in ids {
            let Ok(Ok(m)) = tokio::time::timeout(Duration::from_secs(1), page::metrics(&self.cdp, &session, &id)).await else { continue };
            // 창 크기가 바뀌어 위치가 잘린 것은 옮긴 것이 아니다(`do_revive`와 같은 기준). 그때는 앞서 본 자리를 그대로 둔다
            if m.vw != home.vw || m.vh != home.vh || frozen_url::parse(self.base(), &m.href).is_none_or(|p| p.id != copy) {
                continue;
            }
            if let Some(meta) = self.store.meta(&copy) {
                self.read_copy_panes(&id, &session, &copy, &meta.fid).await;
            }
            let moved = (m.x - home.x).abs() > POS_TOLERANCE || (m.y - home.y).abs() > POS_TOLERANCE;
            let mut st = self.st.lock().unwrap();
            if let Some(f) = st.frozen.get_mut(&id).filter(|f| f.copy == copy) {
                f.seen = moved.then_some((m.x, m.y));
            }
        }
    }

    async fn page_is_done(&self, session: &str, id: &str) -> bool {
        page::metrics(&self.cdp, session, id).await.map(|m| m.ready == "complete").unwrap_or(true)
    }

    fn frozen_ctx(&self, id: &str) -> Option<(String, String)> {
        let st = self.st.lock().unwrap();
        Some((st.frozen.get(id)?.copy.clone(), st.session_of_tab.get(id)?.clone()))
    }

    /// 동결 탭이 활성이 됐다: 저장 위치를 맞춘다. 복사본은 보기만 해서는 되살리지 않는다(창 너비가 달라졌어도 그대로 두고, 누르거나 복사본이 받아 줄 수 없는 입력을 할 때 되살린다).
    /// (보이는 크기가 달라져 위치가 잘렸을 수 있으므로, 처음이거나 뷰포트가 바뀌었을 때만 저장 위치로 다시 간다. 그렇지 않으면 사용자가 옮긴 위치를 둔다.)
    pub(crate) async fn activate_frozen(self: &Arc<Self>, id: &str) {
        let Some((_, session)) = self.frozen_ctx(id) else { return };
        // 자리표시 탭(세션 복원, no-store 문서)은 보여 줄 그림이 없다: 탭을 열어 본 순간 진짜 페이지로 되살린다.
        // 복사본이 없는 양식 전송(POST) 결과의 자리표시 탭은 열어 보는 것만으로는 GET으로 다시 열지 않는다(화면을 눌러야 한다).
        let lazy = self.st.lock().unwrap().frozen.get(id).is_some_and(|f| f.lazy);
        if lazy {
            if !self.post_held(id) {
                let _ = self.user_revive(id).await;
            }
            return;
        }
        let Ok(m) = page::metrics(&self.cdp, &session, id).await else { return };
        let home = self.st.lock().unwrap().frozen.get(id).and_then(|f| f.home);
        if home.is_none_or(|h| h.vw != m.vw || h.vh != m.vh) {
            self.go_home(id).await;
        }
    }

    /// 사용자가 눌러야만 되살리는 양식 전송(POST) 결과 화면인가(열어 보기·오래 보기·앱으로 돌아옴·스크롤로는 다시 열지 않는다):
    /// 복사본이 없어 제목과 주소만 보이는 자리표시 화면, 그리고 주소를 GET으로 불러 봤더니 오류 응답이어서 복사본으로 돌아온 화면.
    /// 복사본이 있는 POST 결과는 보면 곧바로 주소를 GET으로 불러온다(양식 내용은 다시 보내지 않는다).
    pub(crate) fn post_held(&self, id: &str) -> bool {
        let st = self.st.lock().unwrap();
        match st.frozen.get(id) {
            Some(f) if !f.lazy => st.post_failed.contains(&f.copy),
            _ => st.tabs.get(id).and_then(|t| frozen_url::parse(self.base(), &t.url)).is_some_and(|p| p.post),
        }
    }

    /// 양식 전송(POST) 결과의 복사본을 되살린 뒤 주소를 GET으로 불러온 결과를 지켜본다. 오류 응답이면(또는 닿지 못했으면) 복사본으로 돌아가 안내를 보이고
    /// 더는 저절로 되살리지 않는다. 잘 열렸으면 복사본은 쓸모가 없다. 양식 내용은 어느 쪽에서도 보내지 않는다.
    async fn post_get_watch(self: &Arc<Self>, id: &str, copy: &str, back: String, serial: String, pos: (i64, i64)) {
        self.post_get_watch_loop(id, copy, back, &serial, pos).await;
        // 내 표지만 거둔다(그 사이 다음 되살림이 갈아 끼웠으면 그대로 둔다)
        let mut st = self.st.lock().unwrap();
        if st.nav_watch.get(id).is_some_and(|w| w.serial == serial) {
            st.nav_watch.remove(id);
        }
    }

    /// 이 되살림의 문서만 지켜본다: 되살림의 GET 요청이 가진 로더 id(`doc::note_network`가 `nav_watch`에 적는다)의 문서만 보고,
    /// 사용자가 다른 곳으로 가서 다른 문서 요청이 시작되면(그 문서가 오류 응답이어도) 더 지켜보지 않는다. 탭의 지금 문서가 무엇이든 보는 것이 아니다.
    async fn post_get_watch_loop(self: &Arc<Self>, id: &str, copy: &str, back: String, serial: &str, pos: (i64, i64)) {
        let t0 = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if t0.elapsed() > Duration::from_secs(30) {
                return;
            }
            let (url, status, mine) = {
                let st = self.st.lock().unwrap();
                let Some(t) = st.tabs.get(id) else { return };
                let Some(w) = st.nav_watch.get(id).filter(|w| w.serial == serial) else { return };
                if w.other {
                    crate::trace::log(format!("post copy {id}: another navigation started: no longer watching the form result"));
                    return;
                }
                // 되살림의 요청을 아직 못 봤다
                let Some(loader) = w.loader.as_deref() else { continue };
                let cur = st.cur_loader.get(id).map(String::as_str);
                // 아직 복사본이다
                if cur.is_none() || cur == w.from_loader.as_deref() {
                    continue;
                }
                let status = st.docs.get(id).and_then(|d| d.iter().find(|(x, _)| x == loader)).and_then(|(_, d)| d.status);
                // 되살림의 문서가 떴다. 오류 화면은 요청이 실패한 이동의 것이다(다른 이동이 시작됐다면 위에서 그만뒀다)
                let mine = cur == Some(loader) || t.url.starts_with("chrome-error:");
                (t.url.clone(), status, mine)
            };
            if frozen_url::is_frozen(self.base(), &url) {
                continue;
            }
            if !mine {
                // 되살림과 다른 문서가 탭에 떴다(요청 없이 가는 이동 …)
                return;
            }
            let failed = url.starts_with("chrome-error:") || status.is_some_and(|s| s >= 400);
            if !failed && status.is_none() {
                continue;
            }
            if !failed {
                let mut st = self.st.lock().unwrap();
                st.post_failed.remove(copy);
                drop(st);
                self.release_spent_copy(copy);
                return;
            }
            // 가기 직전에 한 번 더: 그 사이 사용자가 다른 곳으로 갔으면 가로채지 않는다
            if self.st.lock().unwrap().nav_watch.get(id).is_none_or(|w| w.serial != serial || w.other) {
                return;
            }
            crate::trace::log(format!("post copy {id}: the GET of the form result failed (status {status:?}): back to the copy"));
            self.st.lock().unwrap().post_failed.insert(copy.to_string());
            let Ok(session) = self.session_of(id) else { return };
            // 덮개가 올라가 있으면 그대로 두고 복사본으로 간다(같은 그림이라 바뀌는 것이 보이지 않는다)
            let (script, cover) = self.take_cover(id);
            self.drop_cover_script(&session, script).await;
            if self.st.lock().unwrap().nav_watch.get(id).is_none_or(|w| w.serial != serial || w.other) {
                return;
            }
            self.leave_reading_at(id, copy, pos);
            let moved = if url.starts_with("chrome-error:") {
                // 오류 화면은 우리 스크립트를 돌릴 수 없다: 앱이 시작하는 이동으로 복사본 주소를 연다
                crate::app_nav::expect(&back);
                self.cdp.page(&session, "Page.navigate", json!({ "url": back })).await.is_ok()
            } else {
                frozen_url::expect_navigation(self.base(), &back);
                // 지금 문서가 그 오류 문서일 때만 옮긴다(그 사이 탭이 다른 곳으로 갔으면 `navigated`가 와서 건드리지 않는다)
                page::call_top(&self.cdp, &session, id, js::REVIVE_AT, &[json!(back), json!(url)]).await.is_ok_and(|v| v == "ok")
            };
            // 복사본으로 가지 못했으면 덮개가 이 문서에 남아 입력을 가로챈다
            if !moved && cover.is_some() {
                let _ = page::eval_top(&self.cdp, &session, id, crate::cover::COVER_ABORT).await;
            }
            return;
        }
    }

    /// 동결 탭을 원래 주소로 되살린다.
    pub(crate) async fn revive(self: &Arc<Self>, id: &str) -> Result<()> {
        // 복원이 기록을 쌓아 올리는 중이다: 지나가는 자리표시 화면(그 탭이 보이는 탭이어도)을 되살리면 기록 항목이 진짜 주소로 바뀌고 현재 항목의 자리도 어긋난다.
        // 쌓기가 끝나면 그 탭이 마지막에 선 화면을 보고 되살릴지 정한다(`build_history`)
        if self.st.lock().unwrap().history_rebuilding.contains(id) {
            return Ok(());
        }
        if !self.st.lock().unwrap().reviving.insert(id.to_string()) {
            return Ok(());
        }
        let r = self.do_revive(id).await;
        self.st.lock().unwrap().reviving.remove(id);
        r
    }

    async fn do_revive(self: &Arc<Self>, id: &str) -> Result<()> {
        // 이 탭을 버리는 중이면: 아직 명령을 보내지 않았으면 그만두게 하고, 이미 보냈으면 크로미움이 탭의 화면을 바꿔 끼우기를 기다려 새 대상에서 이어 간다(`settle_discard`)
        let id = self.settle_discard(id).await;
        let id = id.as_str();
        // 크로미움이 버린 탭이면 복사본 화면이 다시 불러와져 세션이 붙기를 기다린다(`discard`)
        if !self.ensure_live(id, true).await {
            return Err(other(format!("the discarded tab {id} did not come back")));
        }
        let session = self.session_of(id)?;
        let (copy, home, url, lazy_orig, mem, resume) = {
            let st = self.st.lock().unwrap();
            let url = st.tabs.get(id).map(|t| t.url.clone()).unwrap_or_default();
            let f = st.frozen.get(id);
            (f.map(|f| f.copy.clone()), f.and_then(|f| f.home), url, f.and_then(|f| f.orig.clone()), f.and_then(|f| f.mem.clone()), f.and_then(|f| f.resume))
        };
        let meta = copy.as_ref().and_then(|c| self.store.meta(c));
        // 양식 전송(POST)의 결과: 양식 내용은 다시 보내지 않고 주소만 GET으로 불러온다(`location.replace`는 GET이다). 오류 응답이면 복사본으로 돌아온다(`post_get_watch`)
        // (돌아오는 복사본 주소도 그 복사본이 그려진 확대 단계의 호스트다)
        let post_copy = meta.as_ref().filter(|m| m.post).map(|m| (m.id.clone(), frozen_url::build_post_note(&frozen_url::zoom_base(self.base(), m.zoom), &m.id, &m.url, &m.title)));
        let (orig, pos, mut fid) = match &meta {
            Some(m) => {
                // 사용자가 옮기지 않았으면 저장 위치, 옮겼으면 지금 위치. 뷰포트가 바뀌어 위치가 잘린 경우는 옮긴 것으로 보지 않는다.
                let cur = page::metrics(&self.cdp, &session, id).await?;
                let moved = home.is_some_and(|h| {
                    h.vw == cur.vw && h.vh == cur.vh && ((cur.x - h.x).abs() > POS_TOLERANCE || (cur.y - h.y).abs() > POS_TOLERANCE)
                });
                // (렌더러를 버렸다 불러온 탭은 사용자가 읽던 자리가 "옮기지 않은" 자리다)
                (m.url.clone(), if moved { (cur.x, cur.y) } else { resume.unwrap_or((m.scroll_x, m.scroll_y)) }, m.fid.clone())
            }
            // 복사본이 없다: 주소에 실린 원래 주소로. 복사본 없이 동결한 탭(no-store)이면 메모리에 둔 위치와 상태로, 세션 복원의 자리표시면 지난 실행에 저장한 위치로
            // (`FrozenRt::resume`: 예전에는 활성 탭이 아니던 탭을 되살리면 늘 맨 위였다), 그것도 없으면 위치를 모른다.
            None => {
                let orig = lazy_orig.or_else(|| frozen_url::parse(self.base(), &url).and_then(|p| p.orig)).ok_or_else(|| other("no original url"))?;
                match mem {
                    Some(s) => (orig, (s.x, s.y), s.fid),
                    None => (orig, resume.unwrap_or((0, 0)), Fidelity::default()),
                }
            }
        };
        // 복사본이 보여 주는 화면을 찍어 새 문서를 덮을 준비를 한다(`cover`): 복사본이 진짜 페이지로 바뀌는 것이 보이지 않게 하고 그 사이의 입력을 이어 준다.
        // 덮개가 있으면 되살린 페이지가 서야 할 곳은 사용자가 지금 보는 자리다(덮개가 그 화면이다)
        let covered = if meta.is_some() { self.prepare_cover(id, &session, &orig).await } else { None };
        let pos = covered.unwrap_or(pos);
        if let Some(m) = &meta {
            let rows = self.read_copy_panes(id, &session, &m.id, &fid).await;
            apply_readings(&mut fid, &rows);
        }
        // 덮개를 준비하는 사이(화면 찍기에 0.2초쯤 걸린다) 사용자가 복사본의 링크를 눌러 떠났거나 탭이 다른 복사본으로 바뀌었다면 되살리지 않는다:
        // 이어서 되살리면 사용자가 간 곳을 원래 주소로 덮어쓴다
        if copy.is_some() && self.st.lock().unwrap().frozen.get(id).map(|f| &f.copy) != copy.as_ref() {
            crate::trace::log(format!("revive {id}: the copy was left while the cover was being prepared: not reviving"));
            if covered.is_some() {
                self.abort_cover(id).await;
            }
            return Ok(());
        }
        if covered.is_some() && post_copy.is_some() {
            if let Some(c) = self.st.lock().unwrap().cover.get_mut(id) {
                c.post = true;
            }
        }
        // 앞서 되살리다 만 복원이 남겼을 수 있는 상태 스크립트는 먼저 지운다(남으면 나중에 같은 주소로 올 때 옛 상태를 덮는다)
        let stale = self.st.lock().unwrap().restore.remove(id).and_then(|r| r.script);
        self.drop_state_script(&session, stale).await;
        // history.state는 되살린 문서의 첫 스크립트보다 먼저 돌려 놓아야 한다(SPA 라우터가 시작할 때 읽는다): 새 문서 스크립트로 심는다.
        // 격리 세계에서 돌린다: 기록 항목의 상태는 세계가 같이 쓰므로 페이지가 같은 값을 읽고, 페이지 세계에는 아무것도 돌지 않는다.
        let script = match &fid.state {
            Some(state) => {
                let source = js::restore_state_script(&orig, state);
                let r = self.cdp.page(&session, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": source, "worldName": js::WORLD })).await;
                r.ok().and_then(|v| v.get("identifier").and_then(|i| i.as_str()).map(String::from))
            }
            None => None,
        };
        // 복사본의 안쪽 칸 위에서 굴린 휠로 되살리는 중이면 덮개가 없어도 맞출 것이 있다(그 휠은 이동이 커밋될 때 `cover::cover_navigated`가 넘겨준다)
        let wheeled = self.st.lock().unwrap().cover.get(id).is_some_and(|c| c.pane_wheel.is_some());
        if pos != (0, 0) || !fid.is_empty() || covered.is_some() || wheeled {
            self.st.lock().unwrap().restore.insert(id.to_string(), Restore { x: pos.0, y: pos.1, fid, script, wheel: None, user_found: false, page: None });
        }
        crate::trace::log(format!("revive {id}: {orig} at {pos:?}"));
        // 동결 화면에 사용자 활성화를 주고 부른다: 사이트가 다른 이동에서도 새 문서가 그려질 때까지 복사본이 그대로 보인다(`page::call_top_from_frozen`).
        // 기록 항목 교체(`location.replace`)는 그대로다.
        // (POST 결과의 복사본은 GET이 잘 열렸다고 확인된 뒤에야 지운다: 오류 응답이면 이 복사본으로 돌아온다)
        if post_copy.is_none() {
            self.st.lock().unwrap().reviving_to.insert(id.to_string());
        }
        // 양식 전송 결과의 되살림은 이 이동의 문서만 지켜본다: 이동을 보내기 전에 표지를 만든다(문서 요청이 오면 `doc::note_network`가 채운다)
        let watch_serial = post_copy.as_ref().map(|_| {
            let serial = crate::util::new_id();
            let mut st = self.st.lock().unwrap();
            let from_loader = st.cur_loader.get(id).cloned();
            st.nav_watch.insert(id.to_string(), NavWatch { serial: serial.clone(), orig: orig.clone(), from_loader, loader: None, other: false });
            serial
        });
        // 스크립트는 지금 문서가 동결 화면일 때만 옮기고, 그 사이 탭이 진짜 페이지로 갔으면 `navigated`를 돌려준다: 그 페이지는 건드리지 않고 되살림을 거둔다
        let sent = page::call_top_from_frozen(&self.cdp, &session, id, self.base(), js::REVIVE, &[json!(orig), json!(frozen_url::all_bases(self.base()))]).await;
        let left_before = sent.as_ref().is_ok_and(|v| v == "navigated");
        if sent.is_err() || left_before {
            if left_before {
                crate::trace::log(format!("revive {id}: the tab had left the frozen page before the revive script ran: left alone"));
            }
            self.st.lock().unwrap().reviving_to.remove(id);
            if watch_serial.is_some() {
                self.st.lock().unwrap().nav_watch.remove(id);
            }
            let r = self.st.lock().unwrap().restore.remove(id);
            if let Some(r) = r {
                self.drop_state_script(&session, r.script).await;
            }
            if covered.is_some() {
                self.abort_cover(id).await;
            }
            return sent.map(|_| ());
        }
        if let (Some((copy_id, back)), Some(serial), Some(m)) = (post_copy, watch_serial, meta.as_ref()) {
            let back_at = receipt_return_position(&m.tiles, (m.scroll_x, m.scroll_y), pos);
            let (me, id) = (self.clone(), id.to_string());
            tokio::spawn(async move { me.post_get_watch(&id, &copy_id, back, serial, back_at).await });
        }
        // 동결 상태와 복사본은 여기서 지우지 않는다: 이동이 실제로 일어나 탭이 동결 화면을 떠났을 때(`on_target_info`의 "떠남") 지운다.
        // 원래 주소가 다운로드·204 응답이면 탭은 동결 화면에 그대로 남는데, 그때도 복사본과 세션 항목이 살아 있어 다시 누를 수 있다.
        // (탭을 복제해 한 복사본을 여러 탭이 보고 있으면 다른 탭이 쓰는 동안은 남기는 규칙도 그 길이 지킨다.)
        Ok(())
    }

    /// 맡긴 위치 맞추기(`restore`)를 이 탭에서 시작할 차례면 돌고 있다고 적고 참을 돌려준다(잠금을 쥔 채 부른다). 시작하는 길(탭이 붙었다, 문서가 커밋됐다,
    /// 복원이 이미 붙은 탭에 맡겼다)이 여럿이라 확인과 표시를 한 잠금 안에서 한다: 두 길이 함께 시작해 같은 문서를 두 번 맞추지 않게.
    /// 맞출 문서가 커밋된 뒤에만 시작한다: 주 프레임의 지금 문서가 탭을 만든 직후의 빈 문서(`about:blank`)나 동결 화면이면 아직 아니다.
    /// 예전에는 탭이 붙자마자 시작해, 진짜 페이지가 늦게 커밋되면(느린 연결) 빈 문서에서 시간을 다 쓰거나 진짜 페이지의 커밋을 다른 문서로 간 것으로 보고 그만두어
    /// 맡긴 자리를 버렸다(진짜 페이지는 맨 위로 열렸다). 그 커밋이 오면 `on_main_navigated`가 다시 부른다.
    /// 시작 때 세션 복원이 맡긴 자리(`Restore::page`)는 첫 진짜 문서가 쓴다: 그 문서가 자리를 저장한 페이지의 사이트(리다이렉트로 같은 사이트의 다른 주소에
    /// 닿은 것 포함)가 아니면 맞추지 않고 버린다. 예전에는 기한도 주인도 없이 남아, 첫 커밋 전에 멈춘 탭에서 1분 뒤 연 다른 글이 그 자리로 뛰었다
    pub(crate) fn claim_restore(&self, st: &mut crate::controller::State, id: &str) -> bool {
        let Some(cur) = st.cur_url.get(id).filter(|u| !u.is_empty() && !u.starts_with("about:blank") && !frozen_url::is_frozen(self.base(), u)) else {
            return false;
        };
        let Some(r) = st.restore.get(id) else { return false };
        if st.restoring.contains(id) {
            return false;
        }
        if r.page.as_deref().is_some_and(|page| !same_site(page, cur)) {
            crate::trace::log(format!("restore {id}: the first page to commit ({cur}) is not the saved page's site: the saved position is dropped"));
            st.restore.remove(id);
            return false;
        }
        st.restoring.insert(id.to_string());
        true
    }

    /// 세션 복원이 맡긴 자리를 이미 붙은 탭에서 바로 시작한다: 탭을 만든 답보다 그 탭이 붙고(`finish_attach`) 첫 문서가 커밋되는(`on_main_navigated`) 것이
    /// 먼저 오면 두 길 모두 맡긴 것이 없어 지나갔다. 아직 붙지 않았으면 붙을 때 `finish_attach`가 시작한다. 탭이 아직 빈 문서이거나 우리 문서(기록을 쌓는
    /// 자리표시 화면)면 진짜 페이지가 커밋될 때 `on_main_navigated`가 시작한다(`claim_restore`).
    /// 붙은 탭의 지금 문서를 모르면(`Page.enable` 전에 커밋한 빠른 페이지가 이 등록보다 먼저 붙었다: 붙을 때는 맡긴 것이 없어 프레임 트리를 읽지 않았다)
    /// 붙을 때처럼 프레임 트리로 알아 둔 뒤 시작한다. 예전에는 다음 커밋까지 아무것도 시작하지 않아 그 페이지가 맨 위에 남았다
    pub(crate) fn start_restore_if_attached(self: &Arc<Self>, id: &str) {
        let (go, learn) = {
            let mut st = self.st.lock().unwrap();
            let ready = st.tabs.get(id).is_some_and(|t| t.attached) && !st.frozen.contains_key(id);
            let go = ready && self.claim_restore(&mut st, id);
            (go, ready && !go && !st.cur_url.contains_key(id))
        };
        if go || learn {
            let (me, id) = (self.clone(), id.to_string());
            tokio::spawn(async move {
                if learn {
                    let Ok(sess) = me.session_of(&id) else { return };
                    me.learn_cur_doc(&id, &sess).await;
                    // 그 사이 커밋이 와서 이미 시작했을 수 있다: 시작할 차례는 같은 잠금 안에서 한 번만 얻는다
                    let go = {
                        let mut st = me.st.lock().unwrap();
                        !st.frozen.contains_key(&id) && me.claim_restore(&mut st, &id)
                    };
                    if !go {
                        return;
                    }
                }
                me.restore_scroll(&id).await;
            });
        }
    }

    /// 되살린 페이지가 로드되는 동안 저장 위치로 맞춘다(사이트가 나중에 밀어내는 경우를 위해 로드 뒤에도 잠시 지킨다).
    /// 창 스크롤과 함께 안쪽 스크롤 요소의 위치와 멈춘 동영상의 재생 위치도 맞춘다(요소가 늦게 그려지는 SPA를 위해 나타날 때까지 다시 해 본다).
    /// 부르는 쪽이 먼저 `claim_restore`로 시작할 차례를 얻는다.
    pub(crate) async fn restore_scroll(self: &Arc<Self>, id: &str) {
        let (mut target, session, inner, mut videos, mut panes, mut wheel) = {
            let mut st = self.st.lock().unwrap();
            let r = st.restore.get(id).map(|r| ((r.x, r.y), r.fid.inner.clone(), r.fid.videos.clone(), r.fid.panes.clone(), r.wheel.clone()));
            let (Some(r), Some(s)) = (r, st.session_of_tab.get(id).cloned()) else {
                st.restoring.remove(id);
                return;
            };
            // 이미지 복사본의 안쪽 칸 위의 휠로 되살렸으면 그 칸은 휠 쪽이 맡는다. 덮개가 있으면 덮개가 떠 있는 동안 여기서 동결 때의 자리로 지키고(덮개는 그 화면이다),
            // 덮개를 걷은 뒤에는 `cover::finish_cover`가 그 휠을 더한 자리로 맞춘다(`None`). 덮개 없이 되살렸으면 여기서 동결 때의 자리 + 휠로 맞춘다(`Some(휠)`).
            // 다른 복원(`inner`·`panes`)은 그 칸을 건드리지 않는다
            let wheel: Option<(Pane, Option<(f64, f64)>)> = match r.4 {
                Some((p, dx, dy)) => Some((p, Some((dx, dy)))),
                None => st.cover.get(id).and_then(|c| c.pane_wheel.and_then(|(i, ..)| c.panes.get(i)).cloned()).map(|p| (p, None)),
            };
            let mine = |sel: &str| wheel.as_ref().is_some_and(|w| w.0.sel == sel);
            let inner = r.1.filter(|i| !mine(&i.sel));
            // 스크롤돼 있던 안쪽 칸들의 위치(`inner`로 이미 맞추는 요소는 빼고): 선택자·같은 칸인지 볼 표지와 위치
            let inner_sel = inner.as_ref().map(|i| i.sel.clone());
            // `inner`가 표지가 있는 칸이기도 하면 그 표지로 찾게 넘긴다(구조 경로가 다른 요소를 가리키면 그 요소를 굴리지 않는다: `js::RESTORE_FIDELITY`)
            let inner: Option<Value> = inner.map(|i| match r.3.iter().find(|p| p.sel == i.sel && !p.fp.is_empty()) {
                Some(p) => p.find_json(i.x, i.y),
                None => json!(i),
            });
            let panes: Vec<Value> =
                r.3.iter().filter(|p| (p.x != 0 || p.y != 0) && Some(&p.sel) != inner_sel.as_ref() && !mine(&p.sel)).map(|p| p.find_json(p.x, p.y)).collect();
            (r.0, s, inner, r.2, panes, wheel)
        };
        let start = Instant::now();
        let mut stable_since: Option<Instant> = None;
        // 문서를 다 불러온 것을 처음 본 때
        let mut complete_at: Option<Instant> = None;
        // 맞추기 시작한 문서: 다른 문서로 이동하면(링크를 눌렀다, 페이지가 스스로 옮겼다) 그만둔다
        let mut loader0 = self.st.lock().unwrap().cur_loader.get(id).cloned();
        // 다른 문서가 들어서 그만두었다(덮개는 옛 문서와 함께 사라졌다: 걷을 것이 없다)
        let mut left_doc = false;
        // 앞 회차에서 맞출 것이 다 자리에 있었는가(없으면 기본 시간이 지나도 로드를 기다린다)
        let mut at_target = false;
        // 앞 회차에서 표지가 달라진 칸을 대신 맞췄는가: 진짜 칸(표지가 맞는 칸)이 나중에 나타날 수 있어 문서를 다 불러온 뒤 `RESTORE_AFTER_LOAD`까지는 계속 찾는다
        let mut loose_pending = false;
        // 이미 한 번 맞춘 칸: 문서를 다 불러온 뒤 `PANE_LATE`까지 다시 맞춰 본다(갈아 끼운 칸은 맨 위로 돌아가 있다). 덮개와 자리 잡기에는 셈하지 않는다
        let mut watch: Vec<Value> = Vec::new();
        loop {
            let el = start.elapsed();
            // 맞출 안쪽 칸이 남아 있고(아직 없는 칸 포함) 문서를 다 불러온 지 `PANE_LATE`가 안 됐다: 로드 뒤에 그려지거나 갈아 끼워지는 칸을 기다린다.
            // 예전에는 아직 없는 칸을 기다리지 않고 맞춘 칸은 목록에서 빼, 로드 2초 뒤에 그려지는 칸이나 갈아 끼운 칸이 맨 위에 남았다
            let late = (inner.is_some() || !panes.is_empty() || !watch.is_empty()) && complete_at.is_some_and(|t| t.elapsed() < PANE_LATE);
            let waiting = el < RESTORE_LOADING_MAX && ((!at_target || loose_pending) && complete_at.is_none_or(|t| t.elapsed() < RESTORE_AFTER_LOAD) || late);
            if el >= RESTORE_MAX && !waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            let Ok(m) = page::metrics(&self.cdp, &session, id).await else { break };
            if frozen_url::is_frozen(self.base(), &m.href) {
                continue;
            }
            // 덮개 위에서 사용자가 스크롤했으면 맞출 자리가 바뀐다(`finish_cover`가 적는다). 사용자가 찾기(Cmd+F)를 열었거나 찾기 결과가 페이지를 옮겼으면
            // 손을 뗀다(`Controller::note_find`): 찾기는 신뢰된 입력 이벤트를 보내지 않아 `user_scrolled`로는 알 수 없고, 계속 맞추면 찾은 글자를 화면 밖으로 밀어낸다
            let mut found = false;
            if let Some(r) = self.st.lock().unwrap().restore.get(id) {
                target = (r.x, r.y);
                found = r.user_found;
            }
            // 사용자가 스크롤하거나(휠·터치·키·스크롤바) 만졌다, 또는 다른 문서로 이동했다: 사용자와 다투지 않고 손을 뗀다
            // (문서를 아직 모르던 때는 처음 알게 된 문서가 맞출 문서다)
            let loader = self.st.lock().unwrap().cur_loader.get(id).cloned();
            let navigated = loader0.is_some() && loader != loader0;
            if loader0.is_none() {
                loader0 = loader;
            }
            if m.user_scrolled || navigated || found {
                crate::trace::log(format!("restore {id}: stopped, the user took over{}", if found { " (find in page)" } else { "" }));
                left_doc = navigated;
                break;
            }
            let mut ok = true;
            if (m.x - target.0).abs() > POS_TOLERANCE || (m.y - target.1).abs() > POS_TOLERANCE {
                let _ = page::call_top(&self.cdp, &session, id, js::SCROLL_TO, &[json!(target.0), json!(target.1)]).await;
                ok = false;
            }
            if inner.is_some() || !videos.is_empty() || !panes.is_empty() || !watch.is_empty() {
                // 표지가 달라진 칸을 대신 쓰는 것은 문서를 다 불러오고 조금 지난 뒤에야 허용한다(`js::RESTORE_FIDELITY`의 `loose`): 같은 자리에 먼저 뜬 다른 요소를 진짜 칸으로 오해하지 않게
                let settled = complete_at.is_some_and(|t| t.elapsed() >= PANE_WAIT);
                // 아직 맞추지 못한 칸 뒤에 이미 맞춘 칸을 붙여 함께 맞춘다(맞춘 칸의 결과는 보지 않는다: 자리에 있으면 건드리지 않고, 갈아 끼워졌으면 다시 맞춘다)
                let all: Vec<&Value> = panes.iter().chain(watch.iter()).collect();
                let r = page::call_top(&self.cdp, &session, id, js::RESTORE_FIDELITY, &[json!(inner), json!(videos), json!(all), json!(settled)]).await.unwrap_or_default();
                // 사용자가 같은 출처 iframe 안의 칸을 굴렸다(그 문서의 입력은 `m.user_scrolled`에 오지 않는다), 또는 위에서 읽은 뒤에 이 문서를 만졌다:
                // 페이지 쪽은 아무 칸도 맞추지 않고 돌아왔다. 손을 뗀다
                if r.get("user") == Some(&json!(true)) {
                    crate::trace::log(format!("restore {id}: stopped, the user took over (inside a frame or just now)"));
                    break;
                }
                loose_pending = false;
                // (`other`: 그 칸이라고 할 요소가 없다. 기다리지 않는다. `loose`: 표지가 달라진 칸을 대신 맞췄다. 맞춘 것으로 치되 진짜 칸이 나타나는지 계속 찾는다. `later`: 대신 쓸 칸이 있으나 아직 이르다)
                if inner.is_some() {
                    match r.get("inner").and_then(|v| v.as_str()) {
                        Some("ok" | "other") => {}
                        Some("loose") => loose_pending = true,
                        _ => ok = false,
                    }
                }
                // 맞춘 칸은 다시 맞춰 볼 목록(`watch`)으로 옮긴다. 내용이 모자란 칸(`short`: 메뉴가 늦게 채워진다)은 자리 잡을 때까지 기다리고, 아직 없는 칸은 덮개를 붙들지 않고
                // 다시 해 보기만 한다(열려 있던 펼침 메뉴처럼 되살린 페이지에 없는 칸이 덮개를 붙들지 않게. 로드 뒤 `PANE_LATE`까지는 나타나기를 기다린다)
                let ps: Vec<String> = r.get("panes").and_then(|v| v.as_array()).map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
                if ps.len() == all.len() {
                    let ps = &ps[..panes.len()];
                    if ps.iter().any(|s| s == "short" || s == "later") {
                        ok = false;
                    }
                    // 대신 맞춘 칸(`loose`)은 목록에 남긴다: 맞춘 것이 진짜 칸이 아닐 수 있어, 표지가 맞는 칸이 나타나면 그 칸을 맞춘다
                    if ps.iter().any(|s| s == "loose") {
                        loose_pending = true;
                    }
                    let mut i = 0;
                    let mut done = Vec::new();
                    panes.retain(|p| {
                        let keep = ps[i] != "ok";
                        i += 1;
                        if !keep {
                            done.push(p.clone());
                        }
                        keep
                    });
                    watch.extend(done);
                }
                // 맞춘 동영상(그리고 다른 미디어로 바뀌었거나 사용자가 이미 재생한 것)은 더 건드리지 않는다
                let st: Vec<String> = r.get("videos").and_then(|v| v.as_array()).map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect()).unwrap_or_default();
                if st.len() == videos.len() {
                    let mut i = 0;
                    videos.retain(|_| {
                        let keep = !matches!(st[i].as_str(), "ok" | "other" | "playing");
                        i += 1;
                        keep
                    });
                }
                if !videos.is_empty() {
                    ok = false;
                }
            }
            if m.ready == "complete" && complete_at.is_none() {
                complete_at = Some(Instant::now());
            }
            // 휠을 받은 칸. 덮개가 있으면 떠 있는 동안 동결 때의 자리로 지킨다(사이트가 불러오며 옮겨도 다시 맞춘다). 덮개가 없으면 동결 때의 자리 + 휠로 맞추고,
            // 문서를 다 불러올 때까지 그 자리를 지킨 뒤 손을 뗀다.
            // 내용이 모자라거나 아직 없으면(문서를 다 불러온 뒤에 그려지는 칸) 문서를 다 불러온 뒤 `PANE_WAIT`까지 기다린다(덮개는 `CAP`이 지나면 어차피 걷힌다).
            // 덮개가 있으면 휠이 간 자리(동결 때의 자리 + 지금까지의 휠)까지 내용이 와야 자리 잡은 것이다: 덮개를 걷을 때 한 번 맞추는 그 자리가 잘리지 않게(`need`)
            if let Some((p, d)) = &wheel {
                let covered = self.cover_is_up(id);
                if covered || d.is_some() {
                    // (범위 밖이면 페이지 쪽이 칸의 실제 범위로 맞춘다: 끝에서 시작하는 칸은 음수다. `js::PANE_PUT`)
                    let (x, y) = d.map_or((p.x, p.y), |(dx, dy)| ((p.x as f64 + dx).round() as i64, (p.y as f64 + dy).round() as i64));
                    let need = match d {
                        Some(_) => None,
                        None => self.st.lock().unwrap().cover.get(id).and_then(|c| c.pane_wheel).map(|(_, dx, dy)| [(p.x as f64 + dx).round() as i64, (p.y as f64 + dy).round() as i64]),
                    };
                    let s = page::call_top(&self.cdp, &session, id, js::PANE_PUT, &[p.find_json(x, y), json!(need)]).await.unwrap_or_default();
                    let s = s.as_str().unwrap_or("missing");
                    // 덮개 없이 맞췄으면 문서를 다 불러올 때까지는 손을 떼지 않는다: 사이트가 불러오기를 마치며(`load` 처리기) 칸을 옮길 수 있다.
                    // 다 불러온 것을 이 맞추기 앞에서 보았으면 `load` 처리기는 이미 돌았다. 그 사이 사용자가 페이지를 만지면 위에서 그만둔다
                    if s == "ok" && d.is_some() && m.ready == "complete" {
                        crate::trace::log(format!("restore {id}: the wheel over an inner pane of the copy (no cover): the pane at ({x},{y})"));
                        wheel = None;
                    } else if s != "ok" && complete_at.is_some_and(|t| t.elapsed() >= PANE_WAIT) {
                        crate::trace::log(format!("restore {id}: the inner pane the wheel was over did not settle ({s}): leaving it"));
                        wheel = None;
                    } else if s != "ok" && s != "other" {
                        // (`other`: 그 칸이라고 할 요소가 없다. 기다려도 소용없으니 덮개를 붙들지 않는다: 다시 해 보기만 하고, 덮개는 여느 때처럼 걷힌다)
                        ok = false;
                    }
                } else if !self.st.lock().unwrap().cover.contains_key(id) {
                    // 덮개를 걷었다(그 휠은 `finish_cover`가 더했다) 또는 덮개를 버렸다: 이 칸은 더 맡지 않는다
                    wheel = None;
                }
            }
            at_target = ok;
            if !ok {
                stable_since = None;
            } else if stable_since.is_none() {
                stable_since = Some(Instant::now());
            }
            // 덮개가 올라가 있으면: 문서가 다 불러와지고 자리가 잠깐 그대로이면(또는 끝내 안 자리 잡는 페이지면 일정 시간 뒤, 탭이 숨겨졌으면 곧바로) 걷는다.
            // 덮개를 걷은 뒤에도 아래 유지 시간 동안 위치는 계속 지킨다
            if let Some(up) = self.cover_up_for(id) {
                let settled = m.ready == "complete" && stable_since.is_some_and(|t| t.elapsed() >= crate::cover::STABLE);
                if settled || up >= crate::cover::CAP || !m.visible {
                    self.finish_cover(id, &session).await;
                }
            }
            let late = (inner.is_some() || !panes.is_empty() || !watch.is_empty()) && complete_at.is_some_and(|t| t.elapsed() < PANE_LATE);
            if m.ready == "complete" && stable_since.is_some_and(|t| t.elapsed() >= RESTORE_HOLD) && !(loose_pending && complete_at.is_none_or(|t| t.elapsed() < RESTORE_AFTER_LOAD)) && !late {
                break;
            }
        }
        // 어떤 길로 끝나든 덮개가 남아 있지 않게 한다. 덮개 아래에서 링크를 누르는 중이면(`Cover::hold`) 그 일이 마칠 때 걷는다(`release_cover`):
        // 위치 맞추기가 끝났다는 것을 같은 잠금 안에서 덮개에 적어(`settled`) 그쪽이 걷게 한다.
        // 다른 문서가 들어서 그만두었으면 걷지 않는다: 덮개는 옛 문서와 함께 사라졌고 그 칸은 `cover_navigated`가 거둔다
        let lift = {
            let mut st = self.st.lock().unwrap();
            match st.cover.get_mut(id) {
                Some(_) if left_doc => false,
                Some(c) if c.phase == crate::cover::Phase::Up => {
                    c.settled = true;
                    c.hold == 0
                }
                _ => false,
            }
        };
        if lift {
            self.finish_cover(id, &session).await;
        }
        let script = {
            let mut st = self.st.lock().unwrap();
            st.restoring.remove(id);
            st.restore.remove(id).and_then(|r| r.script)
        };
        self.drop_state_script(&session, script).await;
    }

    /// 되살린 문서의 로드가 끝났다: 상태 스크립트는 그 문서가 만들어질 때 이미 돌았으니 지운다(남겨 두면 같은 주소로 새로 불러올 때 다시 덮는다).
    pub(crate) async fn state_script_done(&self, id: &str) {
        let (script, session) = {
            let mut st = self.st.lock().unwrap();
            if st.tabs.get(id).is_none_or(|t| frozen_url::is_frozen(self.base(), &t.url)) {
                return;
            }
            (st.restore.get_mut(id).and_then(|r| r.script.take()), st.session_of_tab.get(id).cloned())
        };
        if let Some(session) = session {
            self.drop_state_script(&session, script).await;
        }
    }

    /// `history.state`를 돌려 놓는 새 문서 스크립트를 지운다(되살린 문서에서 한 번 돌면 할 일이 끝났다).
    async fn drop_state_script(&self, session: &str, script: Option<String>) {
        if let Some(identifier) = script {
            let _ = self.cdp.page(session, "Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": identifier })).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::receipt_return_position;
    use crate::store::Tile;

    #[test]
    fn failed_get_returns_only_to_captured_receipt_pixels() {
        let at = (20, 900);
        let want = (0, 3200);
        let mut tile = Tile { y: 0, h: 4000, ok: false };
        assert_eq!(receipt_return_position(std::slice::from_ref(&tile), at, want), at);
        tile.ok = true;
        assert_eq!(receipt_return_position(&[tile], at, want), want);
    }
}
