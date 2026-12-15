//! 양식 전송(POST)의 결과 문서를 살아 있는 채로 복사본으로 떠 둔다(탭은 그대로 둔다).
//!
//! 왜: POST 결과는 얼릴 때 새 기록 항목으로 이동해야 하고 앞으로 가기 항목이 있으면 아예 얼리지 않는다(`Skip::PostResult`). 또 마지막으로 보던 탭은 앱을 끝낼 때 살아 있다.
//! 그런 탭은 복사본이 없어서 앱을 다시 켜면 그림 없는 안내 글만 보이는 자리표시 화면이 됐다. 복사본을 미리 떠 두면 세션이 그 복사본을 쓰고(`session::saved_tab`),
//! 다시 켰을 때 그림이 보이며 그 뒤에서 주소를 GET으로 불러온다(`revive`, 양식 내용은 보내지 않는다).
//!
//! 숨은 탭은 전체 페이지 타일로, 보이는 탭은 지금 뷰포트 그림 하나로 뜬다(전체 타일 찍기는 보기 크기를 잠깐 바꿔 보이는 화면이 깜박인다). 보이는 탭이 숨겨지면 전체로 다시 뜬다.
use super::*;
use crate::controller::PostCopy;

/// 문서가 자리 잡은 뒤 이만큼 지나야 뜬다(불러오는 중이거나 막 이동한 문서를 뜨지 않는다).
const SETTLE_MS: u64 = 2_500;
/// 보이는 탭의 가벼운 복사본을 스크롤이 바뀐 뒤 다시 뜨는 최소 간격.
const LIGHT_REFRESH_MS: u64 = 8_000;

impl Inner {
    /// 주기마다 한 탭만: POST 결과를 보여 주는 살아 있는 탭 가운데 복사본이 없거나 낡은 것을 새로 뜬다. 문서를 떠난 탭의 옛 복사본은 지운다.
    pub(crate) async fn post_copy_tick(&self) {
        if !self.settings().auto || self.session.is_closed() {
            return;
        }
        // A permanently oversized receipt must not consume every tick (including quit).
        // Visit each tab at most once, rechecking eligibility after earlier awaits.
        let ids: Vec<_> = self.st.lock().unwrap().tabs.list().into_iter().map(|t| t.id.clone()).collect();
        for id in ids {
            if self.session.is_closed() { break; }
            let (session, loader, full) = {
                let mut st = self.st.lock().unwrap();
                let Some(t) = st.tabs.get(&id) else { continue };
                let live_post = !st.frozen.contains_key(&id) && crate::util::is_http(&t.url) && crate::doc::is_post_now(&st, &id);
                if !live_post {
                    let old = st.post_copies.remove(&id);
                    drop(st);
                    if let Some(p) = old { self.store.delete(&p.copy); }
                    continue;
                }
                let now = now_ms();
                let have = st.post_copies.get(&id);
                let (Some(session), Some(loader)) = (st.session_of_tab.get(&t.id), st.cur_loader.get(&t.id)) else { continue };
                if !t.attached || t.loading || st.private.contains(&t.id) || st.freezing.contains(&t.id) || st.dialogs.contains(session) {
                    continue;
                }
                if now.saturating_sub(st.nav_at.get(&t.id).copied().unwrap_or(0)) < SETTLE_MS {
                    continue;
                }
                let full = !t.visible;
                let due = match have {
                    None => true,
                    Some(p) if p.loader != *loader => true,
                    // 가벼운 복사본이 있는데 탭이 숨겨졌다: 전체로
                    Some(p) if p.light && full => true,
                    // 보이는 탭: 스크롤이 바뀐 지 오래됐으면 다시
                    Some(p) if p.light && !full => now.saturating_sub(p.taken) >= LIGHT_REFRESH_MS && st.probes.get(&t.id).is_some_and(|k| (k.1, k.2) != (p.x, p.y)),
                    _ => false,
                };
                if !due { continue; }
                (session.clone(), loader.clone(), full)
            };
            match self.snapshot_post(&id, &session, &loader, full).await {
                Ok(Some(p)) => {
                    crate::trace::log(format!("post copy {id}: saved a {} copy of the form result", if full { "full" } else { "viewport" }));
                    let replaced = self.st.lock().unwrap().post_copies.insert(id, p);
                    if let Some(old) = replaced { self.store.delete(&old.copy); }
                    break;
                }
                Ok(None) => {}
                Err(e) => crate::trace::log(format!("post copy {id}: not saved: {e}")),
            }
        }
    }

    /// 탭을 바꾸지 않고 지금 문서의 복사본을 저장한다. 찍는 사이 문서가 바뀌었거나 사용자가 왔으면 버리고 None.
    async fn snapshot_post(&self, id: &str, session: &str, loader: &str, full: bool) -> Result<Option<PostCopy>> {
        let Some(_claim) = self.try_claim_freeze(id) else { return Ok(None) };
        let s = self.settings();
        let tab = self.st.lock().unwrap().tabs.get(id).cloned().ok_or_else(|| other("no such tab"))?;
        let m = quick("metrics", page::metrics(&self.cdp, session, id)).await?;
        if m.visible == full || self.is_busy(id) {
            return Ok(None);
        }
        let lm = quick("layout", self.cdp.page(session, "Page.getLayoutMetrics", json!({}))).await?;
        // The height budget limits tile runs, not the scroll coordinates of a single JPEG.
        // Keep the real extent even when the visible receipt is scrolled past the tile limit.
        let max_h = if full { s.max_page_h.max(POST_MAX_H) } else { u32::MAX };
        let Some((page_w, full_h, page_h)) = capture_size(&lm, max_h, true) else { return Ok(None) };
        let fid = self.capture_fidelity(session, id).await.unwrap_or_default();
        let before = if full { self.layout(session, id, true, max_h).await } else { Value::Null };
        let scale = s.tile_scale.min(m.dpr) / m.dpr;
        let zoom = super::page_zoom(&lm);
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut tiles: Vec<Tile> = Vec::new();
        // 살아 있는 채로 두는 탭이다: 뷰포트 밖까지 찍는 동안 페이지가 `resize`를 받지 않게 한다(`quiet`)
        let quiet = if full { Some(super::quiet::Quiet::arm(&self.cdp, &self.quiet_leases, &self.capture_locks, session, id).await) } else { None };
        let (mut ex, mut mask) = match self.capture_planes(id, session, &m, &fid.panes, page_h, full && i64::from(full_h) > m.vh, false, zoom, scale, &mut files).await? {
            Ok(capture) => capture,
            Err(_) => return Ok(None),
        };
        if full {
            let mut y = 0;
            while y < page_h {
                let h = s.tile_h.min(page_h - y);
                let params = super::tile_params(zoom, page_w, y, h, scale);
                // 찍는 사이 사용자가 이 탭으로 왔다: 더 찍으면 보기 크기가 바뀌는 것이 사용자에게 보인다. 어차피 버리므로(아래 `after.visible`) 여기서 그만둔다
                if self.came_into_view(id, false) {
                    return Ok(None);
                }
                match self.shot(id, session, params).await {
                    Ok(bytes) => {
                        files.push((format!("t{}", tiles.len()), bytes));
                        tiles.push(Tile { y, h, ok: true });
                    }
                    // 페이지가 받는 resize를 붙잡지 못해 찍지 않았다: 이번에는 만들지 않는다
                    Err(e) if super::quiet::lost(&e) => return Ok(None),
                    Err(e) => return Err(e),
                }
                y += h;
            }
            if !same_layout(&before, &self.layout(session, id, false, max_h).await) {
                return Ok(None);
            }
        } else {
            // 보이는 탭: 뷰포트 그림만(나머지는 회색 빈 구간이고, 그쪽으로 스크롤하면 진짜 페이지로 되살아난다)
            tiles.push(Tile { y: 0, h: page_h, ok: false });
        }
        if let Some(q) = quiet {
            q.release().await;
        }
        let Some(view) = self.view_shot(id, session, &m).await? else { return Ok(None) };
        let overlay = jpeg_size(&view).map(|(w, h)| (view, w, h));
        if !full && overlay.is_none() {
            return Ok(None);
        }
        if let Some(guard) = &mut mask { guard.restore().await?; }
        let ctl = self.capture_controls(session, id, page_h).await;
        crate::controls::mark_links(&mut ex.layers.links, &ctl);
        ex.layers.controls = ctl;
        if let Some(icon) = self.fetch_icon(session, id, &m.href, ex.favicon.as_deref()).await {
            files.push((crate::store::ICON_FILE.to_string(), icon));
        }
        if let Some((j, _, _)) = &overlay {
            files.push(("ov".into(), j.clone()));
        }
        // 찍는 사이 문서가 바뀌었거나 탭이 보이는 상태가 달라졌으면 버린다
        let after = quick("metrics", page::metrics(&self.cdp, session, id)).await?;
        if !same_view(&after, &m) || after.visible != m.visible || quick("loader", self.loader_of(session)).await? != loader {
            return Ok(None);
        }
        if !self.panes_unchanged(session, id, &fid).await {
            return Ok(None);
        }
        let copy = new_id();
        let text_json = serde_json::to_vec(&ex.text)?.len() + serde_json::to_vec(&ex.layers)?.len();
        let bytes = files.iter().map(|(_, b)| b.len() as u64).sum::<u64>() + text_json as u64;
        let meta = Meta {
            id: copy.clone(), target_id: id.to_string(), url: m.href.clone(), title: tab.title.clone(), favicon: ex.favicon.clone().unwrap_or_default(), ts: now_ms(),
            scroll_x: m.x, scroll_y: m.y, vw: m.vw, vh: m.vh, dpr: m.dpr, page_w: page_w as u32, page_h, full_h, tiles,
            overlay: overlay.as_ref().map(|(_, w, h)| Overlay { w: *w, h: *h }), bytes, fid, no_store: true, post: true, retired: None, hybrid: None, zoom: super::copy_zoom_step(&lm),
        };
        self.store.save(meta, &ex.layers, &ex.text, &files)?;
        Ok(Some(PostCopy { copy, loader: loader.to_string(), light: !full, taken: now_ms(), x: m.x, y: m.y }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::Controller;
    use crate::fakebrowser::{FakeBrowser, Reply};
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;
    use std::sync::{Arc, atomic::Ordering};

    #[tokio::test]
    async fn quit_skips_oversize_receipts_and_saves_the_next_eligible_one() {
        let (fb, link) = FakeBrowser::new();
        let ids = ["A", "B", "C", "D", "P", "V"];
        let url = "https://receipt.example/";
        for id in ids {
            fb.add_page(id, url, id);
            let (y, vis) = if id == "V" { (45000, "visible") } else { (0, "hidden") };
            fb.set_metrics(id, json!({ "href": url, "x": 0, "y": y, "vw": 1000, "vh": 800, "dpr": 1, "vis": vis, "ready": "complete" }));
        }
        let data = crate::vault::tests::temp_dir("post-queue");
        let settings = Settings { data_dir: data.clone(), auto: false, tick_ms: 600_000, restore_session: true, ..Settings::default() };
        let ctl = Controller::start(link, settings, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while ids.iter().any(|id| ctl.session_of(id).is_err()) { tokio::task::yield_now().await; }
        }).await.unwrap();
        let eligible = ctl.session_of("P").unwrap();
        fb.set_hook(move |r| match r.method.as_str() {
            "Page.getLayoutMetrics" => {
                let height = if r.session.as_ref() == Some(&eligible) { 800 } else { 500_000 };
                Some(Reply::Ok(json!({ "cssContentSize": { "width": 1000, "height": height } })))
            }
            "Page.getFrameTree" => Some(Reply::Ok(json!({ "frameTree": { "frame": { "id": "P", "loaderId": "post", "url": url } } }))),
            "Page.captureScreenshot" => {
                let jpeg = [0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 3, 32, 3, 232, 1, 1, 17, 0];
                Some(Reply::Ok(json!({ "data": base64::engine::general_purpose::STANDARD.encode(jpeg) })))
            }
            _ => None,
        });
        {
            let mut st = ctl.0.st.lock().unwrap();
            for id in ids {
                st.tabs.get_mut(id).unwrap().visible = id == "V";
                st.cur_loader.insert(id.into(), "post".into());
                st.docs.insert(id.into(), vec![("post".into(), crate::doc::DocInfo { post: true, no_store: Some(true), status: Some(200) })]);
                st.nav_at.insert(id.into(), 0);
            }
        }
        let mut settings = ctl.settings();
        settings.auto = true;
        ctl.set_settings(settings);
        ctl.0.session_ready.store(true, Ordering::SeqCst);
        ctl.refresh_for_quit(3000).await;
        let copy = {
            let st = ctl.0.st.lock().unwrap();
            assert_eq!(st.post_copies.len(), 2);
            assert!(!st.post_copies["P"].light && st.post_copies["V"].light);
            st.post_copies["V"].copy.clone()
        };
        let meta = ctl.0.store.meta(&copy).unwrap();
        assert!(meta.post && meta.overlay.is_some() && !meta.tiles.iter().any(|t| t.ok));
        assert_eq!((meta.full_h, meta.scroll_y), (500_000, 45_000));
        assert_eq!(crate::frozen_page::plan(&meta).overlay, Some((45_000, 45_800)));
        let visible = ctl.session_of("V").unwrap();
        let shots = fb.calls("Page.captureScreenshot");
        let shots: Vec<_> = shots.iter().filter(|r| r.session.as_ref() == Some(&visible)).collect();
        assert_eq!(shots.len(), 1);
        assert!(shots[0].params.get("clip").is_none() && shots[0].params["format"] == "jpeg");
        assert!(fb.calls("Page.navigate").is_empty() && fb.calls("Page.reload").is_empty());
        ctl.stop();
        std::fs::remove_dir_all(data).unwrap();
    }
}
