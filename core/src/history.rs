//! 뒤로/앞으로 가기 기록. 크로미움에는 탭의 탐색 기록을 통째로 넣는 명령이 없다. 그래서 저장은 `Page.getNavigationHistory`로 읽은 주소·제목을 세션에 적고
//! (탭마다 다시 읽을 때만: 이동·제목 변화가 있었던 탭), 복원은 항목마다 네트워크를 거치지 않는 자리표시 화면(`frozen_url::build_lazy`)을 차례로 불러 항목을 쌓아 올린다.
//! 현재 항목은 평소 복원처럼 진짜 페이지(활성 탭)나 복사본·자리표시 화면이다. 뒤로 가기로 자리표시 화면에 닿고 그 탭이 보이는 탭이면 바로 진짜 페이지로 되살린다
//! (`Inner::on_loaded`): 사용자가 보게 되는 것은 항목의 제목이 붙은 뒤로 가기 목록과, 가 보면 열리는 진짜 페이지다.
//! 한계: 페이지의 `history.state`·폼 상태·스크롤은 현재 항목만 복원한다(뒤쪽 항목은 처음부터 불러온다). 양식 전송(POST)으로 도착한 항목은 누르면 여는 자리표시 화면이다.
use crate::controller::{Inner, Restore};
use crate::frozen_url;
use crate::session::history_of;
use crate::store::Fidelity;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 한 주기에 기록을 다시 읽는 탭 수(나머지는 다음 주기).
const REFRESH_PER_TICK: usize = 8;

/// `make_in_place`의 스크립트(격리 세계, 사용자 활성화와 함께). `entries`: [주소, 제목 또는 null(이 문서의 제목)],
/// `back`: 다 만든 뒤 돌아올 항목 수(앞으로 가기 항목 수, 없으면 0). 돌아올 때 스크롤을 건드리지 않게 하고, 돌아온 뒤 이 문서의 제목을 되돌린다
/// (앞으로 가기 항목마다 그 항목의 제목을 적었으므로 문서의 제목은 마지막 항목의 것이 되어 있다). 문서의 `<title>`을 읽은 뒤에 돌린다.
const MAKE_IN_PLACE: &str = r#"async (entries, back) => {
  if (document.readyState === 'loading') await new Promise((r) => document.addEventListener('DOMContentLoaded', r, { once: true }));
  const title = document.title;
  let made = 0, returned = false;
  try {
    if (back > 0) history.scrollRestoration = 'manual';
    for (let k = 0; k < entries.length; k++) {
      const [url, t] = entries[k];
      if (k === 0) history.replaceState(history.state, '', url); else history.pushState(null, '', url);
      document.title = t === null ? title : t;
      made = k + 1;
    }
    if (back > 0 && made === entries.length) {
      const home = new URL(entries[entries.length - 1 - back][0], location.href).href;
      await new Promise((r) => {
        const done = () => { removeEventListener('popstate', done); clearTimeout(timer); r(); };
        const timer = setTimeout(done, 3000);
        addEventListener('popstate', done);
        history.go(-back);
      });
      returned = location.href === home;
      if (returned) document.title = title;
    }
  } catch (e) {
    return { made, returned, err: String(e) };
  }
  return { made, returned };
}"#;

/// `load_in_place_entry`가 보는 것: 지금 주소와 이 문서를 처음 불러온 주소(같은 문서 안의 이동으로는 바뀌지 않는다).
const IN_PLACE_DOC: &str = "(() => ({ href: location.href, doc: (performance.getEntriesByType('navigation')[0] || {}).name || '' }))()";

/// `load_in_place_entry`가 항목의 문서를 부르는 스크립트: 탭이 아직 그 항목(`href`)에 서 있을 때만 그 항목을 `to`로 바꾼다(기록 항목이 교체된다).
const LOAD_IN_PLACE: &str = "((href, to) => { if (location.href !== href) return false; location.replace(to); return true; })";

/// 복사본의 확대 단계 호스트에 열린 자리표시 화면인가. 자리표시 화면은 늘 기본 호스트에 만들므로(`session::restore_sequence`),
/// 이런 주소는 복원이 복사본 문서 안에서 만든 기록 항목뿐이다(`Inner::make_in_place`: 항목은 그 문서와 같은 호스트에 만들어야 한다).
pub(crate) fn misplaced(base: &str, url: &str) -> bool {
    frozen_url::parse(base, url).is_some_and(|p| p.lazy && p.zoom.is_some())
}

/// 기록 항목의 문서를 부를 주소: 자리표시 화면은 기본 호스트로 옮긴다(복원이 처음부터 그 항목을 불러왔을 때와 같은 주소·배율), 복사본은 그대로.
pub(crate) fn entry_home(base: &str, url: &str) -> String {
    if frozen_url::parse(base, url).is_some_and(|p| p.lazy) { frozen_url::at_zoom(base, url, None) } else { url.to_string() }
}

/// 커밋 소식 없이 남은 뒤로/앞으로 가기 표지를 잊는 시간(`Inner::traversal_pending`).
const TRAVERSAL_TTL: Duration = Duration::from_secs(3);

/// `load_in_place_entry`의 한 번 보기 결과.
enum InPlace {
    /// 할 일이 없거나 했다.
    Done,
    /// 뒤로/앞으로 가기가 아직 끝나지 않았다: 잠시 뒤 다시 본다.
    Pending,
}

impl Inner {
    /// 이 탭의 기록을 다시 읽어야 한다고 적어 둔다(이동하거나 제목이 바뀌었다).
    pub(crate) fn mark_history(&self, id: &str) {
        self.st.lock().unwrap().history_dirty.insert(id.to_string());
    }

    /// 세션에 적을 (주소, 양식 전송 결과 표지)로: 동결 화면·자리표시 화면은 원래 주소로, 되살릴 수 없는 주소(새 탭·오류 화면)는 None.
    /// 표지는 주소에 실린 POST 표지(`p=1`)나 그 복사본에 적어 둔 표지다: 되살린 POST 항목은 자리표시 화면이라 크롬의 이동 종류로는 POST인 줄 알 수 없다.
    fn entry_url(&self, url: &str) -> Option<(String, bool)> {
        let base = self.base();
        if frozen_url::is_frozen(base, url) {
            let p = frozen_url::parse(base, url)?;
            let copy = self.store.meta(&p.id);
            let post = p.post || copy.as_ref().is_some_and(|m| m.post);
            let orig = p.orig.or_else(|| copy.map(|m| m.url))?;
            return crate::session::restorable(&orig).then_some((orig, post));
        }
        crate::session::restorable(url).then(|| (url.to_string(), false))
    }

    /// 바뀐 탭의 기록을 다시 읽는다(주기 작업: 한 주기에 `REFRESH_PER_TICK`개까지).
    pub(crate) async fn refresh_history(&self) {
        self.refresh_history_up_to(REFRESH_PER_TICK).await;
    }

    /// 바뀐 탭의 기록을 `limit`개까지 다시 읽는다. 탭들은 함께 읽는다.
    pub(crate) async fn refresh_history_up_to(&self, limit: usize) {
        let todo: Vec<(String, String)> = {
            let mut st = self.st.lock().unwrap();
            let dirty: Vec<String> = st.history_dirty.iter().cloned().collect();
            let mut out = Vec::new();
            for id in dirty {
                if out.len() >= limit {
                    break;
                }
                // 붙지 않은 탭은 붙을 때까지 둔다. 시크릿 탭은 읽지 않는다(작업공간 탭은 시크릿 문맥이어도 읽는다: 에이전트가 저장한다)
                let Some(attached) = st.tabs.get(&id).map(|t| t.attached) else {
                    st.history_dirty.remove(&id);
                    continue;
                };
                if attached && (!st.private.contains(&id) || st.no_session.contains(&id)) {
                    if let Some(s) = st.session_of_tab.get(&id).cloned() {
                        st.history_dirty.remove(&id);
                        out.push((id, s));
                    }
                }
            }
            out
        };
        futures_util::future::join_all(todo.into_iter().map(|(id, sess)| async move {
            let Ok(got) = self.read_history(&sess).await else {
                self.mark_history(&id);
                return;
            };
            let mut st = self.st.lock().unwrap();
            match got {
                Some(v) => {
                    st.history.insert(id, v);
                }
                None => {
                    st.history.remove(&id);
                }
            }
        }))
        .await;
    }

    /// 크로미움 기록을 세션·보관함에서 쓰는 주소·제목·POST 표지로 읽는다.
    pub(crate) async fn read_history(&self, session: &str) -> crate::error::Result<Option<(Vec<crate::session::SavedNav>, usize)>> {
        let mut h = self.cdp.page(session, "Page.getNavigationHistory", json!({})).await?;
        let base = self.base();
        if let Some(entries) = h.get_mut("entries").and_then(Value::as_array_mut) {
            for e in entries {
                let url = e.get("url").and_then(Value::as_str).unwrap_or("");
                let title = e.get("title").and_then(Value::as_str).unwrap_or("");
                // 자리표시 화면은 크롬의 임시 제목이 아니라 주소에 실린 제목을 쓴다.
                let lazy = frozen_url::parse(base, url).filter(|p| p.lazy).map(|p| p.title.unwrap_or_default());
                e["title"] = json!(lazy.unwrap_or_else(|| crate::frozen_mark::tab_title(base, url, title).to_string()));
            }
        }
        Ok(history_of(&h, |url| self.entry_url(url)))
    }

    pub(crate) async fn history_session(&self, tab: &str) -> crate::error::Result<String> {
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end && !self.st.lock().unwrap().tabs.get(tab).is_some_and(|t| t.attached) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.session_of(tab)
    }

    /// 빈 탭을 첫 문서로 보낸 뒤 기록을 쌓는다. 첫 자리표시 화면이 먼저 되살아나지 않게 이동 전에 막는다.
    pub(crate) async fn navigate_and_build_history(self: &Arc<Self>, tab: &str, session: &str, urls: &[String], current: usize) -> crate::error::Result<usize> {
        self.st.lock().unwrap().history_rebuilding.insert(tab.to_string());
        let first = self.first_url(urls, current);
        crate::app_nav::expect(first);
        if let Err(err) = self.cdp.page(session, "Page.navigate", json!({ "url": first })).await {
            crate::app_nav::forget(first);
            self.st.lock().unwrap().history_rebuilding.remove(tab);
            return Err(err);
        }
        Ok(self.build_history(tab, urls, current, None, None).await)
    }

    /// 첫 문서(`first_url`: 현재 항목이 우리 문서면 그 문서, 아니면 `urls[0]`)로 이미 열린 탭에 기록 항목을 쌓고, 현재 항목이 마지막이 아니면 그 항목으로 돌아온다.
    /// 우리 문서 안에서는 항목을 불러오지 않고 만들고(`make_in_place`), 진짜 페이지인 현재 항목과 그 뒤는 차례로 불러온다.
    /// 쌓은 항목 수를 돌려준다(탭이 붙지 못했거나 이동이 막히면 거기까지).
    /// 쌓는 동안(`State::history_rebuilding`) 이 탭의 자리표시 화면은 되살리지 않는다. 끝난 뒤에는 탭이 서 있는 화면이 자리표시 화면이고 사용자가 보고 있으면 그때 되살린다.
    /// `scroll`은 현재 항목이 마지막이 아닐 때 돌아온 현재 항목에서 맞출 스크롤과 안쪽 칸이다(마지막이면 탭을 만들 때 이미 맡겨 둔다: `session::live_target`).
    pub(crate) async fn build_history(self: &Arc<Self>, tab: &str, urls: &[String], current: usize, scroll: Option<(i64, i64, Fidelity)>,
                                     original: Option<&crate::session::SavedTab>) -> usize {
        self.st.lock().unwrap().history_rebuilding.insert(tab.to_string());
        let (entries, positioned) = self.build_history_steps(tab, urls, current, scroll).await;
        let built = if positioned { entries } else { 0 };
        let hold = self.rebuild_hold_ms.load(std::sync::atomic::Ordering::SeqCst);
        if hold > 0 {
            tokio::time::sleep(Duration::from_millis(hold)).await;
        }
        // 탭이 마지막에 선 항목(`build_history_steps`가 돌아온 자리)
        // A failed CDP verification is not evidence of failure to land. Only the saved
        // target's own frozen id can trigger activation, never a preceding placeholder.
        let stands_on = urls.get(current).cloned().unwrap_or_default();
        let on_placeholder = frozen_url::is_frozen(self.base(), &stands_on);
        // 문서 안에서 만든 항목은 이 문서의 호스트로 옮긴 주소라 같은 항목인지는 주소가 아니라 동결 id로 본다
        let stands_id = frozen_url::parse(self.base(), &stands_on).map(|p| p.id);
        let there = |url: &str| frozen_url::parse(self.base(), url).map(|p| p.id) == stands_id;
        // 선 항목이 자리표시 화면이면 탭 표가 그 주소를 알 때까지 기다린 뒤에 푼다: 아직 앞 항목의 주소로 남아 있을 때 푸는 순간 거기서 되살리면 현재 항목을 잘못 바꾼다
        if on_placeholder {
            let end = Instant::now() + Duration::from_secs(2);
            while Instant::now() < end && self.st.lock().unwrap().tabs.get(tab).is_some_and(|t| !there(&t.url)) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let revive_now = {
            let mut st = self.st.lock().unwrap();
            st.history_rebuilding.remove(tab);
            // Keep the intended session slot only if construction stopped before reaching it
            // and this target still shows the generated predecessor. A failed final check
            // alone (or a later Back) does not justify replacing the user's selection.
            if let Some(saved) = original.filter(|_| current > 0 && entries <= current)
                && let Some(page) = frozen_url::parse(self.base(), &urls[entries.saturating_sub(1)])
                && page.lazy && st.frozen.get(tab).is_some_and(|f| f.lazy && f.copy == page.id)
                && st.tabs.get(tab).is_some_and(|t| crate::session::persists(&st, t)) {
                // On retry urls is the suffix starting at the last successful page.
                let index = saved.index - current + entries.saturating_sub(1);
                st.interrupted_history.insert(tab.to_owned(), (page.id, index, saved.clone()));
            }
            on_placeholder && st.tabs.get(tab).is_some_and(|t| there(&t.url) && t.visible && t.attached) && st.frozen.get(tab).is_some_and(|f| f.lazy)
        };
        // 쌓는 동안에는 문서 안에서 만든 항목의 문서를 불러오지 않았다(`load_in_place_once`): 그동안 사용자가 뒤로/앞으로 가 다른 항목에 섰을 수 있으니
        // 다 쌓은 뒤 지금 선 항목을 한 번 본다(제 문서를 보이고 있으면 아무것도 하지 않는다)
        if entries > 1 {
            let (me, tab) = (self.clone(), tab.to_string());
            tokio::spawn(async move { me.load_in_place_entry(&tab).await });
        }
        // 쌓는 동안 보였다가 되살리지 못한 자리표시 화면: 사용자가 보고 있다. 평소 탭을 열어 본 것과 같게 한다(POST 결과는 눌러야 한다)
        if revive_now {
            self.activate_frozen(tab).await;
        }
        built
    }

    /// 기록을 쌓을 탭을 처음 열 주소: 현재 항목이 우리 문서(복사본·자리표시 화면)면 그 문서(모든 항목을 그 안에서 만든다), 아니면 첫 항목(`build_history_steps`).
    pub(crate) fn first_url<'a>(&self, urls: &'a [String], current: usize) -> &'a str {
        let at = if urls.get(current).is_some_and(|u| frozen_url::is_frozen(self.base(), u)) { current } else { 0 };
        &urls[at]
    }

    async fn build_history_steps(&self, tab: &str, urls: &[String], current: usize, scroll: Option<(i64, i64, Fidelity)>) -> (usize, bool) {
        let Ok(session) = self.history_session(tab).await else { return (0, false) };
        // 첫 문서가 열릴 때까지 기다린다. 빈 탭에서 이동해 온 탭이면 그 앞에 빈 페이지 항목이 하나 있으므로, 첫 문서의 기록 자리를 기준(`base`)으로 센다
        let Some(base) = self.history_reaches(&session, 0).await else { return (0, false) };
        // 우리 문서(복사본·자리표시 화면)에서는 항목을 문서를 불러오지 않고 만든다(`make_in_place`): 탭은 처음부터 마지막 제목·아이콘이고 탭 줄이 깜빡이지 않는다.
        // 현재 항목이 우리 문서면 탭은 그 문서로 열려 있고 모든 항목을 그 안에서 만든다. 진짜 페이지면 탭은 첫 항목(자리표시 화면)으로 열려 있고
        // 현재 항목 앞까지를 그 안에서 만든 뒤 현재 항목부터는 예전처럼 차례로 불러온다(진짜 페이지의 문서 안에서는 우리 주소의 항목을 만들 수 없다)
        let ours = frozen_url::is_frozen(self.base(), &urls[current]);
        let (first, upto) = if ours { (current, urls.len()) } else { (0, current) };
        let mut base = base;
        let mut built: usize = 1;
        let mut made_none = true;
        if upto > 1 {
            match self.make_in_place(tab, &session, urls, first, upto, current).await {
                Ok(made) if made > 0 => {
                    built = made;
                    made_none = false;
                }
                Ok(_) => crate::trace::log(format!("history {tab}: no entry made in place; loading them one by one")),
                Err(why) => crate::trace::log(format!("history {tab}: entries not made in place ({why}); loading them one by one")),
            }
        }
        // 현재 항목의 문서 안에서 하나도 만들지 못했다(스크립트를 돌리지 못했다): 첫 항목부터 그 문서 뒤에 차례로 불러 쌓는다.
        // 맨 앞에 현재 항목이 하나 더 남지만 기록은 잃지 않는다(예전의 쌓는 길)
        if ours && first > 0 && made_none {
            base += 1;
            built = 0;
        }
        // 만든 데까지 탭이 서 있다. 나머지(진짜 페이지인 현재 항목과 그 뒤)는 차례로 불러 쌓는다
        for (k, url) in urls.iter().enumerate().skip(built) {
            crate::app_nav::expect(url);
            if self.cdp.page(&session, "Page.navigate", json!({ "url": url })).await.is_err() {
                crate::app_nav::forget(url);
                break;
            }
            // 진짜 페이지(현재 항목)는 다 불러오기를 기다리지 않는다: 항목이 생기면 된다
            if self.history_reaches(&session, base + k).await.is_none() {
                break;
            }
            built += 1;
        }
        // 현재 항목으로 돌아온다(앞으로 가기 항목은 남는다). 다 쌓지 못했으면 쌓은 데까지에서 현재 항목 자리를 넘지 않는 마지막 항목에 선다
        let target = current.min(built.saturating_sub(1));
        let mut positioned = target + 1 >= built;
        if !positioned {
            if let Ok(h) = self.cdp.page(&session, "Page.getNavigationHistory", json!({})).await {
                let id = h.pointer(&format!("/entries/{}/id", base + target)).and_then(Value::as_i64);
                // 문서 안에서 만든 항목은 스크립트가 이미 돌아와 있다(`make_in_place`)
                positioned = id.is_some() && h.get("currentIndex").and_then(Value::as_u64) == Some((base + target) as u64);
                if let (Some(id), false) = (id, positioned) {
                    // 돌아온 현재 항목이 진짜 페이지면 다시 불러오므로, 불러오기 전에 스크롤을 맡겨 둔다
                    if let (Some((x, y, fid)), true) = (scroll, target == current) {
                        self.st.lock().unwrap().restore.insert(tab.to_string(), Restore { x, y, fid, page: Some(urls[current].clone()), ..Default::default() });
                    }
                    // 돌아온 항목이 자리표시 화면이면 이 탭이 보이는 탭일 때 곧 되살아난다(`Inner::on_loaded`)
                    if self.cdp.page(&session, "Page.navigateToHistoryEntry", json!({ "entryId": id })).await.is_ok() {
                        // 현재 자리가 정말 그 항목이 될 때까지 기다린다(쌓기가 끝났다고 알리기 전에 자리를 맞춘다)
                        positioned = self.history_stands_at(&session, base + target).await;
                    }
                }
            }
        }
        // 쌓는 동안에는 자리표시 화면이 저절로 되살아나면 안 된다: 다 쌓은 뒤부터 뒤로 가기가 되살린다
        if built > 1 {
            self.st.lock().unwrap().history_built.insert(tab.to_string());
        }
        // A failed return still leaves in-place entries that need document reconciliation.
        (built, positioned)
    }

    /// 탭이 서 있는 우리 문서(`urls[first]`: 복사본이나 자리표시 화면) 안에서 `urls[..upto]`의 기록 항목을 문서를 불러오지 않고 만든다.
    /// 첫 항목은 지금 항목의 주소를 바꾸고(`replaceState`) 나머지는 하나씩 더하며(`pushState`), 항목마다 그 문서를 불러왔을 때와 같은 제목을 적는다
    /// (자리표시 화면은 `frozen_page::lazy_title`, 이 문서의 항목은 이 문서의 제목): 크롬의 뒤로/앞으로 가기 메뉴에 항목마다 제 제목이 보인다.
    /// 앞으로 가기 항목이 있으면 같은 스크립트 안에서 이 문서의 항목으로 돌아온 뒤 문서의 제목을 되돌린다.
    /// 한 번의 스크립트 안에서 끝나므로 탭 줄의 아이콘이 바뀌지 않고(같은 문서 안의 이동에는 불러오기 표시를 띄우지 않고 아이콘도 그대로 둔다),
    /// 제목은 앞으로 가기 항목을 만들고 돌아오는 몇 ms 동안만 그 항목의 것이다(크롬은 탭 줄의 제목을 모아서 고친다).
    /// 예전에는 항목마다 자리표시 화면을 불러와, 탭마다 제목·아이콘·불러오기 표시가 항목 수만큼 바뀌었다.
    /// - 주소는 이 문서와 같은 호스트(확대 단계의 호스트일 수 있다)로 옮긴다: 다른 호스트의 주소로는 항목을 만들 수 없다. 자리표시 화면은 어느 호스트에서나 같고,
    ///   그 항목에 가면 기본 호스트의 주소로 바꿔 불러온다(`load_in_place_entry`: 복사본의 배율로 보이지 않게).
    /// - 사용자 활성화와 함께 돌린다(CDP `userGesture`): 크롬은 사용자 활성화 없이 만든 항목을 뒤로 가기 단추가 건너뛰게 한다(기록 조작 방지).
    /// - 앞으로 가기 항목이 있으면 돌아올 때 스크롤을 건드리지 않게 한다(`scrollRestoration`).
    /// - 이렇게 만든 항목은 이 문서의 것이라 그리로 가면 문서가 바뀌지 않는다. 그 항목의 문서를 불러오는 일은 `load_in_place_entry`가 한다
    ///   (그 항목인지는 주소와 지금 문서로 가리므로 탭 id에 매이지 않는다: 복제한 탭도 같다).
    /// 만든 항목 수를 돌려준다. 스크립트가 중간에 실패하면 거기까지 만든 수다.
    async fn make_in_place(&self, tab: &str, session: &str, urls: &[String], first: usize, upto: usize, current: usize) -> Result<usize, String> {
        let base = self.base().to_string();
        let zoom = frozen_url::parse(&base, &urls[first]).ok_or("the first document is not a frozen page")?.zoom;
        let entries: Vec<Value> = urls[..upto]
            .iter()
            .enumerate()
            .map(|(k, u)| {
                let url = frozen_url::at_zoom(&base, u, zoom);
                let title = if k == first { None } else { crate::frozen_page::lazy_title(&base, u) };
                json!([url, title])
            })
            .collect();
        // 이 문서의 항목이 현재 항목이면 그 뒤의 앞으로 가기 항목 수만큼 돌아온다
        let back = if first == current && current + 1 < upto { upto - 1 - current } else { 0 };
        let r = crate::page::call_top_as_user(&self.cdp, session, tab, MAKE_IN_PLACE, &[json!(entries), json!(back)])
            .await
            .map_err(|e| e.to_string())?;
        let made = r.get("made").and_then(Value::as_u64).unwrap_or(0) as usize;
        if let Some(err) = r.get("err").and_then(Value::as_str) {
            crate::trace::log(format!("history {tab}: made {made} of {upto} entries in place, then {err}"));
        }
        if back > 0 && made == upto && r.get("returned").and_then(Value::as_bool) != Some(true) {
            crate::trace::log(format!("history {tab}: did not get back to the current entry in place; going back by entry id"));
        }
        Ok(made)
    }

    /// 탭이 동결 화면 주소의 기록 항목에 닿았다(같은 문서 안의 뒤로/앞으로 가기, 뒤로-앞으로 캐시에서 돌아온 문서, 복사본의 확대 단계 호스트에 열린 자리표시 화면):
    /// 그 항목이 제 문서를 보이고 있지 않으면 그 항목의 문서를 불러온다. 복원이 문서 안에서 만든 항목(`make_in_place`)은 그 항목들을 만든 문서의 것이라
    /// 그리로 가도 문서가 바뀌지 않는다(주소는 그 항목, 화면은 다른 항목).
    /// - 제 문서인지는 지금 문서를 처음 불러온 주소의 동결 id로 본다(같은 문서 안의 이동으로는 바뀌지 않는다). 탭 id에 매이지 않으므로 복제한 탭에서도,
    ///   현재 항목이던 복사본의 항목에 같은 문서 안에서 돌아온 경우에도 같다.
    /// - 그 항목의 주소로 바꿔 부른다(`location.replace`: 그 항목이 교체되고 앞뒤 항목은 그대로다). 자리표시 화면은 기본 호스트의 주소로 부른다(`entry_home`):
    ///   복원이 처음부터 그 항목을 불러왔을 때와 같은 주소·배율이다.
    /// - 탭이 그 항목에 서 있고 뒤로/앞으로 가기가 진행 중이지 않을 때만 부른다. 브라우저의 새로고침처럼 부르면 이어서 누른 뒤로 가기가 버려진다.
    ///   진행 중이면 잠시 뒤 다시 보고, 그 이동이 커밋되면 그 항목을 다시 본다.
    /// 불러오면 평소처럼 보이는 탭은 진짜 페이지로 되살아난다(`Inner::on_loaded`). 쌓는 중이면 아무것도 하지 않는다. 한 탭에서는 한 번에 하나만 돈다.
    pub(crate) async fn load_in_place_entry(self: &Arc<Self>, tab: &str) {
        {
            let mut st = self.st.lock().unwrap();
            if let Some(again) = st.in_place_check.get_mut(tab) {
                *again = true;
                return;
            }
            st.in_place_check.insert(tab.to_string(), false);
        }
        // 진행 중인 뒤로/앞으로 가기는 커밋되거나, 커밋 없이 멈추거나(`Page.frameStoppedLoading`이 표지를 지운다), 표지가 낡을 때까지 기다린다.
        // 기다림을 표지의 유효 시간보다 길게 잡아 커밋 없이 끝난 이동 뒤에도 지금 항목을 한 번은 본다(상한은 계속 이동하는 탭에서 끝나지 않는 것을 막는다)
        let mut waits = 0;
        loop {
            let pending = matches!(self.load_in_place_once(tab).await, InPlace::Pending);
            if pending && waits < 100 {
                waits += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            let mut st = self.st.lock().unwrap();
            match st.in_place_check.get_mut(tab) {
                Some(again) if *again => *again = false,
                _ => {
                    st.in_place_check.remove(tab);
                    return;
                }
            }
        }
    }

    /// 뒤로/앞으로 가기가 시작돼 아직 커밋되지 않았다(커밋되지 않고 끝난 이동은 멈출 때 지우고, 그 소식이 없어도 `TRAVERSAL_TTL` 뒤에 잊는다).
    fn traversal_pending(&self, tab: &str) -> bool {
        self.st.lock().unwrap().history_traversal.get(tab).is_some_and(|at| at.elapsed() < TRAVERSAL_TTL)
    }

    /// 탭의 주 프레임이 불러오기를 멈췄다(`Page.frameStoppedLoading`). 뒤로/앞으로 가기가 커밋 없이 끝났으면(멈춤 단추, 204, 내려받기) 그 표지를 지우고
    /// 지금 선 항목을 다시 본다: 그 이동을 기다리던 검사가 그만둔 뒤라도 항목이 다른 항목의 문서에 남지 않는다.
    pub(crate) fn traversal_stopped(self: &Arc<Self>, tab: &str) {
        if self.st.lock().unwrap().history_traversal.remove(tab).is_none() {
            return;
        }
        let (me, tab) = (self.clone(), tab.to_string());
        tokio::spawn(async move { me.load_in_place_entry(&tab).await });
    }

    async fn load_in_place_once(&self, tab: &str) -> InPlace {
        if self.st.lock().unwrap().history_rebuilding.contains(tab) {
            return InPlace::Done;
        }
        if self.traversal_pending(tab) {
            return InPlace::Pending;
        }
        let Ok(session) = self.session_of(tab) else { return InPlace::Done };
        let committed = |h: &Value| {
            let cur = h.get("currentIndex").and_then(Value::as_u64).unwrap_or(0);
            let entry = h.pointer(&format!("/entries/{cur}"));
            (cur, entry.and_then(|e| e.get("id")).and_then(Value::as_i64), entry.and_then(|e| e.get("url")).and_then(Value::as_str).unwrap_or("").to_string())
        };
        // A cross-process Back can commit before the new page answers history requests.
        // Retry from the start, not from a saved entry: the user may have gone Back again.
        let read_history = || async {
            self.cdp.page(&session, "Page.getNavigationHistory", json!({})).await.map_err(|err| match err {
                crate::error::Error::Protocol { code: -32000, message } if message == "Not attached to an active page" => InPlace::Pending,
                _ => InPlace::Done,
            })
        };
        let h = match read_history().await { Ok(h) => h, Err(state) => return state };
        let (cur, entry, url) = committed(&h);
        let Some(p) = frozen_url::parse(self.base(), &url) else { return InPlace::Done };
        let Ok(r) = crate::page::eval_top(&self.cdp, &session, tab, IN_PLACE_DOC).await else { return InPlace::Done };
        let href = r.get("href").and_then(Value::as_str).unwrap_or("").to_string();
        // 문서가 아직(또는 벌써) 다른 항목에 있다: 그 항목의 커밋이 다시 부른다
        if frozen_url::parse(self.base(), &href).map(|q| q.id) != Some(p.id.clone()) {
            return InPlace::Done;
        }
        let doc = r.get("doc").and_then(Value::as_str).unwrap_or("");
        let doc_id = frozen_url::parse(self.base(), doc).map(|q| q.id);
        // 다른 항목의 문서다(문서를 처음 불러온 주소를 모르면 그렇게 보지 않는다)
        let foreign = doc_id.is_some() && doc_id != Some(p.id.clone());
        let misplaced = misplaced(self.base(), &href);
        if !foreign && !misplaced {
            return InPlace::Done;
        }
        let to = entry_home(self.base(), &href);
        // 부르기 직전에 한 번 더: 탭이 그 사이 다른 항목으로 갔거나 가는 중이면 부르지 않는다(그 이동이 커밋되면 다시 본다)
        if self.traversal_pending(tab) {
            return InPlace::Pending;
        }
        let h = match read_history().await { Ok(h) => h, Err(state) => return state };
        let (cur2, entry2, _) = committed(&h);
        if (cur2, entry2) != (cur, entry) || self.traversal_pending(tab) {
            return InPlace::Done;
        }
        crate::trace::log(format!("history {tab}: entry {cur} shows {}; loading its own page", if foreign { "another entry's document" } else { "a placeholder on a copy's zoom host" }));
        // 이 이동은 동결 화면 안에서 시작되므로, 앱의 `tabripple://` 요청 검사가 알아보도록 기다리는 이동으로 적어 둔다.
        // 복사본의 확대 단계 호스트에서 기본 호스트로 옮기는 이동은 우리 화면끼리의 이동이라 검사가 막으므로 한 번 쓰는 옮기기로도 적는다(`frozen_url::admit_move`)
        frozen_url::expect_navigation(self.base(), &to);
        frozen_url::expect_move(self.base(), &href, &to);
        let _ = crate::page::call_top(&self.cdp, &session, tab, LOAD_IN_PLACE, &[json!(href), json!(to)]).await;
        InPlace::Done
    }

    /// 기록의 `index`번째 항목이 생기고 그 항목이 현재 항목이 될 때까지 기다린다(주소는 이동 중에 바뀔 수 있어 길이와 현재 자리만 본다).
    /// 현재 항목의 자리를 돌려준다. `index`가 0이면 현재 항목이 빈 페이지·오류 화면이 아닐 때(첫 항목: 빈 탭에서 이동해 온 탭은 그 앞에 빈 페이지 항목이 있을 수 있다),
    /// 아니면 현재 자리가 `index`가 될 때(새로 쌓은 항목: 진짜 페이지는 주소가 바뀔 수 있어 자리만 본다). 8초 안에 안 되면 None.
    async fn history_reaches(&self, session: &str, index: usize) -> Option<usize> {
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            if let Ok(h) = self.cdp.page(session, "Page.getNavigationHistory", json!({})).await {
                let cur = h.get("currentIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
                let at = h.pointer(&format!("/entries/{cur}/url")).and_then(Value::as_str);
                let ok = if index == 0 { at.is_some_and(|u| !u.is_empty() && u != "about:blank" && !u.starts_with("chrome-error:")) } else { cur == index };
                if ok {
                    return Some(cur);
                }
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        None
    }

    /// 기록의 현재 자리가 `index`가 될 때까지 기다린다(최대 8초). 되었으면 true.
    async fn history_stands_at(&self, session: &str, index: usize) -> bool {
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            if let Ok(h) = self.cdp.page(session, "Page.getNavigationHistory", json!({})).await {
                if h.get("currentIndex").and_then(Value::as_u64) == Some(index as u64) {
                    return true;
                }
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        false
    }

    /// 이미 열려 있는 (빈) 탭을 저장된 탭의 모습으로 되살린다: 첫 항목으로 이동하고 나머지 기록을 쌓는다. 쌓은 항목 수(0이면 이동하지 못했다).
    /// 에이전트 작업공간 탭의 복원이 쓴다(복사본이 디스크에 있으면 그 복사본, 없으면 자리표시 화면으로 연다. 진짜 페이지는 그 탭을 쓸 때 되살아난다).
    pub(crate) async fn restore_tab(self: &Arc<Self>, tab: &str, saved: &crate::session::SavedTab) -> usize {
        let meta = saved.copy.as_deref().and_then(|c| self.store.meta(c));
        let on_disk = meta.is_some();
        // 복사본으로 열면 그 복사본이 그려진 확대 단계의 호스트로(`frozen_url::zoom_base`)
        let current = crate::frozen_url::at_zoom(self.base(), &crate::session::lazy_url(self.base(), saved, on_disk), meta.and_then(|m| m.zoom));
        let (urls, cur) = crate::session::restore_sequence(self.base(), saved, &current);
        let Ok(session) = self.history_session(tab).await else { return 0 };
        // 저장된 탭에 "이 탭 재우지 않기"가 켜져 있었으면 이동하기 전에 다시 켠다(열린 탭 id가 달라 이어 주어야 하고, 켜 둔 탭은 `open_url`이 진짜 페이지로 연다)
        if saved.keep {
            let mut st = self.st.lock().unwrap();
            if let Some(t) = st.tabs.get_mut(tab) {
                t.keep = true;
                st.skip.insert(tab.to_string(), crate::policy::Skip::KeepTab);
            }
        }
        let built = self.navigate_and_build_history(tab, &session, &urls, cur).await.unwrap_or(0);
        if built > 0 && built <= cur {
            // Only the prefix opened. Keep the original in this workspace slot while the
            // exact generated predecessor is still showing. Leaving it clears the marker.
            let mut st = self.st.lock().unwrap();
            if let Some(page) = frozen_url::parse(self.base(), &urls[built - 1])
                && page.lazy && st.no_session.contains(tab)
                && st.frozen.get(tab).is_some_and(|f| f.lazy && f.copy == page.id) {
                st.interrupted_history.insert(tab.to_owned(), (page.id, built - 1, saved.clone()));
            } else {
                // No confirmed slot: let the workspace carry the unopened tab instead.
                return 0;
            }
        }
        built
    }
}

#[cfg(test)]
mod tests {
    use crate::session::{HISTORY_CAP, history_of};
    use serde_json::json;

    fn hist(urls: &[&str], current: usize) -> serde_json::Value {
        json!({ "currentIndex": current, "entries": urls.iter().enumerate().map(|(i, u)| json!({ "id": i + 10, "url": u, "title": format!("t{i}"), "transitionType": "link" })).collect::<Vec<_>>() })
    }

    fn ok(u: &str) -> Option<(String, bool)> {
        crate::session::restorable(u).then(|| (u.to_string(), false))
    }

    /// 되살린 기록의 POST 항목은 자리표시 화면(`p=1` 표지)이라 크롬은 그 항목을 `form_submit`이 아닌 평범한 이동으로 알려 준다.
    /// 표지를 읽어 POST로 이어 가야, 되살린 뒤 한 번 더 저장해도 다음 실행에서 그 항목이 GET으로 저절로 열리지 않는다.
    #[test]
    fn a_post_entry_restored_as_a_placeholder_keeps_its_protection_when_saved_again() {
        const B: &str = "tabripple://frozen/";
        let paid = "https://shop.example/pay";
        let urls = [
            "https://shop.example/".to_string(),
            crate::frozen_url::build_lazy_post(B, "p1", paid, "결제 완료"),
            crate::frozen_url::build_post(B, "c1", "https://shop.example/receipt", "영수증"),
            crate::frozen_url::build_lazy(B, "l1", "https://shop.example/home", "홈"),
        ];
        let refs: Vec<&str> = urls.iter().map(String::as_str).collect();
        let h = hist(&refs, 3);
        // 크롬은 되살린 자리표시 항목을 모두 평범한 이동(link)으로 알려 준다
        assert!(h["entries"].as_array().unwrap().iter().all(|e| e["transitionType"] == "link"));
        let resolve = |u: &str| {
            let p = crate::frozen_url::parse(B, u)?;
            Some((p.orig?, p.post))
        };
        let (nav, idx) = history_of(&h, |u| if crate::frozen_url::is_frozen(B, u) { resolve(u) } else { ok(u) }).unwrap();
        assert_eq!(idx, 3);
        assert_eq!(nav.iter().map(|n| (n.url.as_str(), n.post)).collect::<Vec<_>>(), [
            ("https://shop.example/", false),
            (paid, true),
            ("https://shop.example/receipt", true),
            ("https://shop.example/home", false),
        ]);
    }

    /// 복사본의 확대 단계 호스트에 있는 자리표시 화면 주소는 복원이 문서 안에서 만든 항목뿐이다(어느 탭에서든 주소만으로 안다).
    /// 그 항목의 문서는 기본 호스트의 같은 주소로 부른다. 복사본 주소와 기본 호스트의 자리표시 화면은 그대로 둔다.
    #[test]
    fn a_placeholder_on_a_copy_zoom_host_is_loaded_on_the_default_host() {
        use crate::frozen_url::{build, build_lazy_post, zoom_base};
        const B: &str = "tabripple://frozen/";
        let z = zoom_base(B, Some(500));
        let held = build_lazy_post(B, "p1", "https://shop.example/pay", "결제 완료");
        let held_z = build_lazy_post(&z, "p1", "https://shop.example/pay", "결제 완료");
        let copy_z = build(&z, "c1", "https://shop.example/");
        assert!(super::misplaced(B, &held_z));
        assert!(!super::misplaced(B, &held) && !super::misplaced(B, &copy_z) && !super::misplaced(B, "https://shop.example/"));
        assert_eq!(super::entry_home(B, &held_z), held);
        assert_eq!(super::entry_home(B, &held), held);
        assert_eq!(super::entry_home(B, &copy_z), copy_z, "a copy stays on the zoom host it was drawn at");
    }

    #[test]
    fn history_keeps_titles_order_and_the_current_position() {
        let h = hist(&["about:blank", "https://a.com/", "https://b.com/", "https://c.com/"], 2);
        let (nav, idx) = history_of(&h, ok).unwrap();
        assert_eq!(nav.iter().map(|n| n.url.as_str()).collect::<Vec<_>>(), ["https://a.com/", "https://b.com/", "https://c.com/"], "the start tab's blank page is not an entry");
        assert_eq!(idx, 1, "b is current, c is a forward entry");
        assert_eq!(nav[1].title, "t2");
    }

    #[test]
    fn a_current_entry_that_cannot_be_restored_gives_no_history() {
        let h = hist(&["https://a.com/", "chrome-error://chromewebdata/"], 1);
        assert!(history_of(&h, ok).is_none());
    }

    #[test]
    fn app_pages_are_kept_only_as_the_current_entry() {
        let h = hist(&["https://a.com/", "chrome://settings/", "https://b.com/"], 2);
        let (nav, idx) = history_of(&h, ok).unwrap();
        assert_eq!(nav.iter().map(|n| n.url.as_str()).collect::<Vec<_>>(), ["https://a.com/", "https://b.com/"]);
        assert_eq!(idx, 1);
        let h = hist(&["https://a.com/", "chrome://settings/"], 1);
        let (nav, idx) = history_of(&h, ok).unwrap();
        assert_eq!((nav.len(), idx), (2, 1), "a settings tab keeps its history");
    }

    #[test]
    fn form_results_are_marked() {
        let mut h = hist(&["https://a.com/", "https://a.com/pay"], 1);
        h["entries"][1]["transitionType"] = json!("form_submit");
        let (nav, _) = history_of(&h, ok).unwrap();
        assert!(!nav[0].post && nav[1].post);
    }

    #[test]
    fn long_history_is_cut_in_front_of_the_current_entry() {
        let urls: Vec<String> = (0..120).map(|i| format!("https://a.com/{i}")).collect();
        let refs: Vec<&str> = urls.iter().map(String::as_str).collect();
        let (nav, idx) = history_of(&hist(&refs, 100), ok).unwrap();
        assert_eq!(nav.len(), HISTORY_CAP);
        assert_eq!(nav[idx].url, "https://a.com/100", "the current entry stays current");
        assert_eq!(nav.last().unwrap().url, "https://a.com/114", "35 before and 14 after");
        // 현재가 앞쪽이면 앞에서부터
        let (nav, idx) = history_of(&hist(&refs, 3), ok).unwrap();
        assert_eq!((nav.len(), idx, nav[0].url.as_str()), (HISTORY_CAP, 3, "https://a.com/0"));
        // 현재가 끝이면 끝에서 상한까지
        let (nav, idx) = history_of(&hist(&refs, 119), ok).unwrap();
        assert_eq!((nav.len(), nav[idx].url.as_str()), (HISTORY_CAP, "https://a.com/119"));
    }
}
