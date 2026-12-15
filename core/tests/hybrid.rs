//! HTML 복사본(`hybrid`) 통합 시험: 헤드리스 Chrome for Testing을 CDP로 다룬다(창을 띄우지 않는다).
//! 실제 사이트처럼 보이는 페이지(게시판·문서·글꼴·`adoptedStyleSheets`·열린 그림자 루트·안쪽 스크롤)가 정제되고 숨은 대상에서 검증돼 저장되는지,
//! 캔버스가 주인공인 페이지는 이유와 함께 이미지 복사본으로 남는지, 동결은 검증을 기다리지 않는지, 바깥으로 나가는 요청이 없는지, 숨은 대상이 모두 닫히는지를 본다.
//! 실행: `cargo test --test hybrid [-- <이름 일부>]` (결과 표를 출력한다).
mod support;

use serde_json::{Value, json};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{Chrome, Fixtures, temp_dir};
use tabripple_core::cdp::Cdp;
use tabripple_core::hybrid::Outcome;
use tabripple_core::page_server::{FETCH_BASE, FetchServer};
use tabripple_core::transport::connect_ws;
use tabripple_core::{Controller, FreezeOutcome, Settings};

type Res = Result<String, String>;

fn ensure(cond: bool, msg: impl Into<String>) -> Result<(), String> {
    if cond { Ok(()) } else { Err(msg.into()) }
}

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

async fn wait_for<F, Fut>(ms: u64, mut f: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if f().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

// ---- 사이트: fixtures/hybrid의 페이지 + 시험이 만든 그림 ----

fn rng(seed: &mut u64) -> u8 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed >> 24) as u8
}

/// 약한 잡음이 낀 그라데이션 PNG(실제 사진처럼 압축이 안 되는 크기).
fn png(w: u32, h: u32, hue: u32, seed: u64) -> Vec<u8> {
    let mut s = seed | 1;
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        let t = (x + y) as f32 / (w + h) as f32;
        let n = (rng(&mut s) % 16) as i32 - 8;
        let v = |c: f32| ((c * 255.0) as i32 + n).clamp(0, 255) as u8;
        let hh = ((hue as f32 + t * 60.0).rem_euclid(360.0)) / 60.0;
        let c = 0.5f32;
        let x2 = c * (1.0 - (hh % 2.0 - 1.0).abs());
        let (r, g, b) = match hh as u32 { 0 => (c, x2, 0.0), 1 => (x2, c, 0.0), 2 => (0.0, c, x2), 3 => (0.0, x2, c), 4 => (x2, 0.0, c), _ => (c, 0.0, x2) };
        let m = 0.25 + t * 0.3;
        image::Rgb([v(r + m), v(g + m), v(b + m)])
    });
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
    out
}

/// 두 장면짜리 APNG(한 번만 돈다): 어두운 첫 장면을 `first_ms` 동안 보인 뒤 밝은 그라데이션 둘째 장면에 머문다(10분).
/// 동결 전에 둘째 장면으로 넘어가 있으므로, 복사본이 그림을 처음부터 다시 돌리면 첫 장면이 보여 동결 때의 화면과 다르다.
fn apng(w: u32, h: u32, first_ms: u16) -> Vec<u8> {
    apng_frames(w, h, first_ms, true)
}

/// `dark_first`가 거짓이면 두 장면이 모두 밝은 그라데이션이다: 움직이는 그림이지만 처음부터 다시 돌아도 같게 보인다(원본으로 남아도 검증을 통과한다).
fn apng_frames(w: u32, h: u32, first_ms: u16, dark_first: bool) -> Vec<u8> {
    let crc = |bytes: &[u8]| {
        let mut c = 0xFFFF_FFFFu32;
        for b in bytes {
            c ^= u32::from(*b);
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    };
    let chunk = |out: &mut Vec<u8>, ty: &[u8], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = ty.to_vec();
        body.extend(data);
        out.extend(&body);
        out.extend(crc(&body).to_be_bytes());
    };
    // 장면 하나를 보통 PNG로 만들어 그 압축된 그림 데이터(IDAT들)만 꺼낸다
    let idat = |img: image::RgbImage| {
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let (mut i, mut data) = (8, Vec::new());
        while i + 8 <= png.len() {
            let len = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
            if &png[i + 4..i + 8] == b"IDAT" {
                data.extend(&png[i + 8..i + 8 + len]);
            }
            i += 12 + len;
        }
        data
    };
    let bright_img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([200 + (x % 50) as u8, 180 + (y % 60) as u8, 90]));
    let dark = idat(if dark_first { image::RgbImage::from_pixel(w, h, image::Rgb([16, 24, 40])) } else { bright_img.clone() });
    let bright = idat(bright_img);
    let fctl = |seq: u32, delay_num: u16, delay_den: u16| {
        let mut d = Vec::new();
        for v in [seq, w, h, 0, 0] {
            d.extend(v.to_be_bytes());
        }
        d.extend(delay_num.to_be_bytes());
        d.extend(delay_den.to_be_bytes());
        d.extend([0u8, 0u8]);
        d
    };
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8u8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 1]);
    chunk(&mut out, b"fcTL", &fctl(0, first_ms, 1000));
    chunk(&mut out, b"IDAT", &dark);
    chunk(&mut out, b"fcTL", &fctl(1, 600, 1));
    let mut fdat = 2u32.to_be_bytes().to_vec();
    fdat.extend(&bright);
    chunk(&mut out, b"fdAT", &fdat);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (p, q) = (e.path(), to.join(e.file_name()));
        if p.is_dir() {
            copy_tree(&p, &q);
        } else {
            std::fs::copy(&p, &q).unwrap();
        }
    }
}

/// 시험 사이트 폴더: 페이지·CSS·글꼴(fixtures/hybrid)과 생성한 그림.
fn site_dir() -> PathBuf {
    let dir = temp_dir("hybrid-site");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    copy_tree(&root.join("hybrid"), &dir);
    // 단순 페이지의 글꼴은 CSS 안에 data: 주소로 박는다
    let font = std::fs::read(dir.join("Familjen-Latin.woff2")).unwrap();
    let css = std::fs::read_to_string(dir.join("css/simple.css")).unwrap().replace("__FONT_DATA__", &format!("data:font/woff2;base64,{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, font)));
    std::fs::write(dir.join("css/simple.css"), css).unwrap();
    // 글꼴 파일이 HTTP 캐시에 남지 않는(`no-store`) 게시판: 글꼴을 얻을 길이 없는 페이지
    let board = std::fs::read_to_string(dir.join("board.html")).unwrap();
    let css = std::fs::read_to_string(dir.join("css/board.css")).unwrap().replace("Familjen-Latin.woff2", "Familjen-Latin.woff2?nostore");
    std::fs::write(dir.join("css/board-nostore.css"), css).unwrap();
    std::fs::write(dir.join("board-nostore.html"), board.replace("Familjen-Latin.woff2", "Familjen-Latin.woff2?nostore").replace("css/board.css", "css/board-nostore.css")).unwrap();
    // 다른 fixtures의 `plain.html`(링크 대상)
    let _ = std::fs::copy(root.join("plain.html"), dir.join("plain.html"));
    let _ = std::fs::copy(root.join("admin.html"), dir.join("admin.html"));
    for file in ["long-fixed.html", "pin-cases.html"] { std::fs::copy(root.join(file), dir.join(file)).unwrap(); }
    let img = dir.join("img");
    std::fs::create_dir_all(&img).unwrap();
    for i in 0..24u32 {
        std::fs::write(img.join(format!("t{i}.png")), png(160, 120, i * 29, 1000 + u64::from(i))).unwrap();
        if i < 4 {
            std::fs::write(img.join(format!("t{i}@2x.png")), png(320, 240, i * 29, 2000 + u64::from(i))).unwrap();
        }
    }
    std::fs::write(img.join("hero.png"), png(1280, 300, 210, 77)).unwrap();
    std::fs::write(img.join("poster.png"), png(640, 360, 330, 78)).unwrap();
    // 움직이는 그림(`animated.html`): 첫 장면이 4초. 시험이 그보다 오래 기다린 뒤 동결한다
    std::fs::write(img.join("anim.png"), apng(320, 160, 4000)).unwrap();
    std::fs::write(img.join("anim-b.png"), apng(640, 320, 4000)).unwrap();
    // 장면이 모두 같은 움직이는 그림: 오리지 않아야 하는 자리(`animated.html`의 잘린·뒤집힌·덮인 그림)와 스티커(`stickers.html`)
    std::fs::write(img.join("anim-same.png"), apng_frames(200, 100, 500, false)).unwrap();
    std::fs::write(img.join("sticker.png"), apng_frames(20, 20, 500, false)).unwrap();
    dir
}

// ---- 환경 ----

struct Env {
    chrome: Chrome,
    ctl: Controller,
    cdp: Cdp,
    fx: Arc<Fixtures>,
    data: PathBuf,
    zoom_profile: Option<PathBuf>,
    sessions: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

impl Env {
    async fn new(fx: &Arc<Fixtures>, tweak: impl FnOnce(&mut Settings)) -> Env {
        Env::zoomed(fx, &[], &[], tweak).await
    }

    /// `zoom`: (호스트, 브라우저 쪽 확대 수준). Cmd +/-와 같다(배율은 1.2의 거듭제곱: 2.0이면 1.44배). 앱에서처럼 확대는 호스트별이다:
    /// 시험 사이트는 `127.0.0.1`, 복사본(과 복사본을 검증하는 숨은 대상)은 `FETCH_BASE`의 호스트다. `flags`: 크롬에 더 줄 인자(`--force-device-scale-factor=2` 등).
    async fn zoomed(fx: &Arc<Fixtures>, zoom: &[(&str, f64)], flags: &[&str], tweak: impl FnOnce(&mut Settings)) -> Env {
        Env::zoomed_with_default(fx, None, zoom, flags, tweak).await
    }

    /// `zoomed`에 크롬 기본 배율(설정 > 모양 > 페이지 확대/축소, 프로필 설정 `partition.default_zoom_level`의 확대 수준)을 더한다.
    /// 항목이 없는 호스트(사이트와 복사본 호스트 모두)는 그 배율로 그려진다.
    async fn zoomed_with_default(fx: &Arc<Fixtures>, default: Option<f64>, zoom: &[(&str, f64)], flags: &[&str], tweak: impl FnOnce(&mut Settings)) -> Env {
        let mut zoom_profile = None;
        let mut extra: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
        if !zoom.is_empty() || default.is_some() {
            let prof = temp_dir("zoomprofile");
            std::fs::create_dir_all(prof.join("Default")).unwrap();
            let hosts: serde_json::Map<String, Value> = zoom.iter().map(|(h, l)| (h.to_string(), json!(l))).collect();
            let mut prefs = json!({ "partition": { "per_host_zoom_levels": { "x": hosts } } });
            if let Some(d) = default {
                prefs["partition"]["default_zoom_level"] = json!({ "x": d });
            }
            std::fs::write(prof.join("Default/Preferences"), prefs.to_string()).unwrap();
            extra.push(format!("--user-data-dir={}", prof.display()));
            zoom_profile = Some(prof);
        }
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let chrome = Chrome::launch(&extra);
        let link = connect_ws(&chrome.ws_url).await.expect("ws");
        let data = temp_dir("data");
        let mut s = Settings { data_dir: data.clone(), auto: false, grace_ms: 0, tick_ms: 300, dwell_revive_ms: 0, ..Settings::default() };
        tweak(&mut s);
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let cdp = ctl.cdp().clone();
        Env { chrome, ctl, cdp, fx: fx.clone(), data, zoom_profile, sessions: Default::default() }
    }

    async fn session(&self, id: &str) -> String {
        if let Some(s) = self.sessions.lock().unwrap().get(id) {
            return s.clone();
        }
        let r = self.cdp.browser("Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await.unwrap();
        let s = r["sessionId"].as_str().unwrap().to_string();
        self.sessions.lock().unwrap().insert(id.to_string(), s.clone());
        s
    }

    async fn eval(&self, id: &str, expr: &str) -> Value {
        let s = self.session(id).await;
        let r = self.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true, "awaitPromise": true })).await.unwrap();
        r.pointer("/result/value").cloned().unwrap_or(Value::Null)
    }

    /// 기다리는 동안(`wait_for`) 읽는 `eval`: 탭이 문서를 바꾸는 사이(새로 열거나 이동하는 중)에는 실행 문맥이 잠시 없어 평가가 실패한다
    /// ("Cannot find default execution context"). 그 실패는 아직 아닌 것(`Null`)으로 보아 다음 번에 다시 읽는다. 다른 실패는 `eval`처럼 멈춘다.
    async fn poll_eval(&self, id: &str, expr: &str) -> Value {
        const BETWEEN_DOCUMENTS: [&str; 4] = ["Cannot find default execution context", "Execution context was destroyed", "Cannot find context with specified id", "Inspected target navigated or closed"];
        let s = self.session(id).await;
        match self.cdp.page(&s, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true, "awaitPromise": true })).await {
            Ok(r) => r.pointer("/result/value").cloned().unwrap_or(Value::Null),
            Err(e) if BETWEEN_DOCUMENTS.iter().any(|m| e.to_string().contains(m)) => Value::Null,
            Err(e) => panic!("evaluate {expr}: {e}"),
        }
    }

    fn tab_ready(&self, id: &str) -> bool {
        self.ctl.list_tabs().iter().any(|t| t.id == id && t.attached)
    }

    async fn open(&self, path: &str) -> String {
        let id = self.ctl.open(&self.fx.url(path), false).await.unwrap();
        let ok = wait_for(20000, || async { self.tab_ready(&id) && self.poll_eval(&id, "document.readyState").await == json!("complete") }).await;
        assert!(ok, "tab {id} not ready");
        // 글꼴·지연 그림·스크립트가 만든 화면이 자리 잡을 때까지
        sleep(700).await;
        id
    }

    /// 열어 두고 `scroll`로 스크롤한 뒤(안쪽 상자는 페이지가 알아서) 다른 탭을 앞으로 보내 이 탭을 뒤로 보낸 다음 동결한다.
    async fn freeze(&self, path: &str, scroll: i64) -> (String, FreezeOutcome) {
        let id = self.open(path).await;
        if scroll != 0 {
            self.eval(&id, &format!("scrollTo({{top:{scroll},left:0,behavior:'instant'}})")).await;
            sleep(500).await;
        }
        self.open("plain.html").await;
        let out = self.ctl.freeze_now(&id).await;
        (id, out)
    }

    async fn wait_outcome(&self, copy: &str, ms: u64) -> Result<Outcome, String> {
        let ok = wait_for(ms, || async { self.ctl.hybrid_outcomes().iter().any(|o| o.copy == copy) }).await;
        ensure(ok, format!("no verdict for the copy within {ms} ms (idle={}, targets={:?})", self.ctl.hybrid_idle(), self.ctl.hybrid_targets()))?;
        Ok(self.ctl.hybrid_outcomes().into_iter().find(|o| o.copy == copy).unwrap())
    }

    fn frozen_url(&self, copy: &str, path: &str) -> String {
        tabripple_core::frozen_url::build(FETCH_BASE, copy, &self.fx.url(path))
    }

    async fn page_targets(&self) -> Vec<Value> {
        let r = self.cdp.browser("Target.getTargets", json!({})).await.unwrap();
        r["targetInfos"].as_array().cloned().unwrap_or_default()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.ctl.stop();
        let _ = std::fs::remove_dir_all(&self.data);
        if let Some(p) = &self.zoom_profile {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

fn copy_of(out: &FreezeOutcome) -> Result<(String, u64), String> {
    match out {
        FreezeOutcome::Frozen { copy, ms, replaced: true, .. } => Ok((copy.clone(), *ms)),
        other => Err(format!("not frozen: {other:?}")),
    }
}

fn row(name: &str, o: &Outcome, e: &Env) -> String {
    let m = e.ctl.hybrid_manifest(&o.copy);
    let full = m.as_ref().and_then(|m| m.metrics.as_ref()).and_then(|m| m.full.as_ref()).map(|f| format!("{:.4}", f.ssim)).unwrap_or_else(|| "-".into());
    let mae = m.as_ref().and_then(|m| m.metrics.as_ref()).map(|m| format!("{:.2}", m.mae_view)).unwrap_or_else(|| "-".into());
    format!(
        "{name}: {} capture {} ms, sanitize {} ms, verify {} ms, verdict after freeze {} ms, ssim view {} full {full}, mae {mae}{}",
        if o.accepted { "ACCEPTED" } else { "FALLBACK" },
        o.timings.capture_ms,
        o.timings.sanitize_ms,
        o.timings.verify_ms,
        o.total_ms,
        o.ssim_view.map(|s| format!("{s:.4}")).unwrap_or_else(|| "-".into()),
        o.reason.as_deref().map(|r| format!(" [{r}]")).unwrap_or_default()
    )
}

// ---------------------------------------------------------------------------------------------

/// 쉬운 페이지는 정제본이 살아 있던 화면과 같게 그려져 통과하고, 판정·수치·파일이 저장된다.
/// 기본 설정(동결 때 네트워크로 받지 않는다)에서는 CSS 안에 글꼴이 든 단순 페이지가 통과한다.
async fn accepts_simple_pages(fx: &Arc<Fixtures>) -> Res {
    pages_pass(fx, |_| {}, &[("simple@0", "simple.html", 0), ("simple@400", "simple.html", 400)]).await
}

/// 게시판(웹 글꼴 파일, `adoptedStyleSheets`, 열린 그림자 루트 24개, 안쪽 스크롤, 지연 로딩·`srcset` 그림, 캔버스, SVG)과 스크립트가 지은 문서는,
/// 글꼴 파일을 얻을 수 있으면(개발 설정 `hybrid_fetch_resources`) 통과한다.
async fn accepts_board_and_doc_pages_when_the_font_files_are_available(fx: &Arc<Fixtures>) -> Res {
    pages_pass(fx, |s| s.hybrid_fetch_resources = true, &[("board@0", "board.html", 0), ("board@900", "board.html", 900), ("docs@600", "docs.html", 600)]).await
}

/// 기본 설정(동결 때 네트워크로 받지 않는다)에서 웹 글꼴 파일은 개발자 도구 캐시가 내주지 않으므로(실측) 같은 출처의 파일은 브라우저의 HTTP 캐시에서만 꺼낸다: 그렇게 얻은 글꼴로 게시판·문서가 통과한다.
/// HTTP 캐시에 남지 않는(`no-store`) 글꼴은 얻을 길이 없으므로 그 페이지는 검증에서 이미지 복사본으로 남는다(동결은 그대로 되고 이유가 기록된다).
async fn web_font_pages_use_the_http_cache_only_and_fall_back_without_the_font_files(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut rows = Vec::new();
    for (name, path) in [("board", "board.html"), ("docs", "docs.html")] {
        let (_, out) = e.freeze(path, 0).await;
        let (copy, _) = copy_of(&out)?;
        let o = e.wait_outcome(&copy, 30_000).await?;
        ensure(o.accepted, row(name, &o, &e))?;
        rows.push(row(name, &o, &e));
    }
    let tid = e.open("board-nostore.html").await;
    e.open("plain.html").await;
    let out = e.ctl.freeze_now(&tid).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(!o.accepted && o.reason.is_some(), row("board-nostore", &o, &e))?;
    let missing = e.ctl.hybrid_manifest(&copy).filter(|m| m.doc.is_none()).map(|m| m.counts.missing_resources).unwrap_or(0);
    ensure(missing >= 1, "the missing font should be counted")?;
    rows.push(row("board-nostore", &o, &e));

    // 앱은 페이지를 불러올 때 지나간 글꼴 응답을 메모리에 쥐어 둔다(`fonttee` → `store::FontStore`, 헤드리스 시험에는 그 거르개가 없어 같은 일을 손으로 한다).
    // 캐시가 내주지 못하는 글꼴(다른 출처·한 번만 읽히는 캐시 항목)도 그것으로 담기고, 다른 사이트로 쥔 글꼴은 쓰이지 않는다
    let tid = e.open("board-nostore.html").await;
    let top = e.eval(&tid, "location.href").await.as_str().unwrap_or("").to_string();
    let fonts: Vec<String> = serde_json::from_value(e.eval(&tid, "performance.getEntriesByType('resource').map(r=>r.name).filter(n=>n.includes('.woff2'))").await).map_err(err)?;
    ensure(!fonts.is_empty(), "the page loaded its font")?;
    let bytes = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hybrid/Familjen-Latin.woff2")).map_err(err)?;
    let store = tabripple_core::hybrid::store::FontStore::global();
    for f in &fonts {
        ensure(store.put("https://another-site.test/", f, "font/woff2", bytes.clone()), "kept for another site")?;
    }
    e.open("plain.html").await;
    let out = e.ctl.freeze_now(&tid).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(!o.accepted, format!("another site's fonts must not be used: {}", row("board-nostore other", &o, &e)))?;
    for f in &fonts {
        ensure(store.put(&top, f, "font/woff2", bytes.clone()), "kept for this page's origin")?;
    }
    let tid = e.open("board-nostore.html").await;
    e.open("plain.html").await;
    let out = e.ctl.freeze_now(&tid).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("board-nostore kept", &o, &e))?;
    let kept = e.ctl.hybrid_manifest(&copy).ok_or("no manifest")?;
    // 그림 읽기는 시도 상한·마감에 따라 한둘 빠질 수 있어 글꼴이 빠진 첫 복사본보다 적게 빠졌는지만 본다
    ensure(kept.counts.missing_resources < missing, format!("the kept font reached the copy: {:?} vs {missing} missing before", kept.counts))?;
    rows.push(row("board-nostore kept", &o, &e));
    store.clear();
    Ok(rows.join(" | "))
}

async fn pages_pass(fx: &Arc<Fixtures>, tweak: impl FnOnce(&mut Settings), pages: &[(&str, &str, i64)]) -> Res {
    let e = Env::new(fx, tweak).await;
    let mut rows = Vec::new();
    for &(name, path, scroll) in pages {
        let (_, out) = e.freeze(path, scroll).await;
        let (copy, _) = copy_of(&out)?;
        let o = e.wait_outcome(&copy, 30_000).await?;
        ensure(o.accepted, format!("{}", row(name, &o, &e)))?;
        let m = e.ctl.hybrid_manifest(&copy).ok_or("no manifest")?;
        let met = m.metrics.as_ref().ok_or("no metrics")?;
        ensure(met.ssim_view >= 0.99 && met.mae_view <= 3.0, format!("{name} view metrics {met:?}"))?;
        ensure(m.env.scroll_y >= scroll - 2 && m.doc.is_some() && m.version == 1 && m.timings.verify_ms > 0, format!("{name} manifest {m:?}"))?;
        let st = e.ctl.hybrid_state(&copy).ok_or("no index state")?;
        ensure(st.accepted && st.reason.is_none(), format!("{name} index state {st:?}"))?;
        // 파일이 서비스된다(복사본이 가진 자원만)
        let site = e.ctl.site();
        let doc = site.respond(&format!("{FETCH_BASE}{copy}/h/index"));
        ensure(doc.status == 200 && doc.header("Content-Security-Policy").is_some_and(|c| c.contains("script-src 'none'")), format!("{name}: doc route {}", doc.status))?;
        rows.push(row(name, &o, &e));
        if name == "board@0" {
            ensure(m.counts.shadow_roots >= 24, format!("shadow roots {}", m.counts.shadow_roots))?;
            ensure(m.scrolls.iter().any(|s| s.1 >= 100), format!("the inner scroller offset was not carried: {:?}", m.scrolls))?;
            let html = String::from_utf8_lossy(&doc.body).to_string();
            ensure(html.matches("shadowrootmode").count() >= 24 && !html.contains("<script") && !html.contains("src=\"http") && !html.contains("url(http"), "board copy html shape")?;
        }
    }
    Ok(rows.join(" | "))
}

/// 캔버스가 화면을 채우는 페이지(그림판, 시트처럼 격자를 캔버스에 그린 페이지)도 캔버스의 화소를 담을 수 있으면(읽은 그림) HTML 복사본이 된다.
/// 담지 못하는 캔버스(화소 예산을 넘어 읽지 않았고, 변형이 걸려 기준 화면에서 오려 둘 수도 없다)가 화면을 채우면 이유와 함께 이미지 복사본으로 남는다(HTML 파일은 저장하지 않는다).
async fn canvas_pages_keep_their_pixels_and_unpatchable_ones_fall_back(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut rows = Vec::new();
    for (name, path) in [("canvas-heavy", "canvas-heavy.html"), ("sheets-like", "sheets-like.html")] {
        let (_, out) = e.freeze(path, 0).await;
        let (copy, _) = copy_of(&out)?;
        let o = e.wait_outcome(&copy, 30_000).await?;
        ensure(o.accepted && e.ctl.hybrid_manifest(&copy).is_some_and(|m| m.counts.canvases == 1), row(name, &o, &e))?;
        rows.push(row(name, &o, &e));
    }
    let (_, out) = e.freeze("canvas-rotated.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(!o.accepted && o.reason.as_deref().is_some_and(|r| r.starts_with("canvas_heavy")), row("canvas-rotated", &o, &e))?;
    ensure(e.ctl.hybrid_manifest(&copy).is_some_and(|m| !m.accepted && m.doc.is_none() && m.resources.is_empty()), "a fallback keeps a verdict only")?;
    // 이미지 복사본은 그대로 서비스된다
    let page = e.ctl.site().respond(&e.frozen_url(&copy, "canvas-rotated.html"));
    ensure(page.status == 200 && String::from_utf8_lossy(&page.body).contains(&format!("{copy}/t0")), "the frozen page must still be the image copy")?;
    ensure(e.ctl.site().respond(&format!("{FETCH_BASE}{copy}/h/index")).status == 404, "no html route for a fallback")?;
    rows.push(row("canvas-rotated", &o, &e));
    Ok(rows.join(" | "))
}

/// 프레임이 화면을 채우는 페이지와 읽으면 비는 WebGL 캔버스: 안쪽은 담지 못하지만 기준 화면에서 오린 조각(손실 없는 WebP)이 그 자리에 들어가 검증을 통과한다.
/// 복사본에는 프레임·스크립트가 없고 그림만 있으며, 그리는 동안 바깥으로 나가는 요청이 없다. 변형이 걸려 오릴 수 없는 프레임이 화면을 채우면 예전처럼 `frame_heavy`로 이미지 복사본에 남는다.
async fn frames_and_webgl_canvases_become_raster_patches(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let probe = e.open("frames.html").await;
    let webgl = e.eval(&probe, "window.__gl").await == json!(true);
    let (_, out) = e.freeze("frames.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("frames", &o, &e))?;
    let m = e.ctl.hybrid_manifest(&copy).ok_or("no manifest")?;
    let want = if webgl { 3 } else { 2 };
    ensure(m.counts.patched == want, format!("patched {} (want {want}, webgl {webgl})", m.counts.patched))?;
    let site = e.ctl.site();
    let doc = site.respond(&format!("{FETCH_BASE}{copy}/h/index"));
    let html = String::from_utf8_lossy(&doc.body).to_string();
    ensure(!html.contains("<iframe") && !html.contains("srcdoc") && !html.contains("<script") && html.matches("background:url(r").count() == want, "copy shape")?;
    let webps = m.resources.iter().filter(|r| r.mime == "image/webp").count();
    ensure(webps == want, format!("{webps} webp resources"))?;
    // 저장된 복사본을 열어 그려도 바깥으로 나가는 요청이 없다
    let tab = e.ctl.open(&e.frozen_url(&copy, "frames.html"), false).await.map_err(err)?;
    let ready = "document.readyState === 'complete' && !!document.querySelector('base[href]')";
    ensure(wait_for(10_000, || async { e.tab_ready(&tab) && e.poll_eval(&tab, ready).await == true }).await, "accepted frame copy did not load before reload")?;
    let s = e.session(&tab).await;
    let mut ev = e.cdp.subscribe();
    e.cdp.page(&s, "Network.enable", json!({})).await.map_err(err)?;
    e.cdp.page(&s, "Page.reload", json!({})).await.map_err(err)?;
    wait_for(10_000, || async { e.poll_eval(&tab, "document.readyState").await == json!("complete") }).await;
    sleep(500).await;
    let mut external = 0;
    while let Ok(x) = ev.try_recv() {
        if x.session.as_deref() == Some(s.as_str()) && x.method == "Network.requestWillBeSent" {
            let u = x.params.pointer("/request/url").and_then(Value::as_str).unwrap_or("");
            if !(u.starts_with(FETCH_BASE) || u.starts_with("data:") || u.starts_with("about:")) {
                external += 1;
            }
        }
    }
    ensure(external == 0, format!("{external} external requests"))?;
    let mut rows = vec![format!("{} (webgl {webgl}, {want} patches)", row("frames", &o, &e))];
    let (_, out) = e.freeze("frames-tilted.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(!o.accepted && o.reason.as_deref().is_some_and(|r| r.starts_with("frame_heavy")), row("frames-tilted", &o, &e))?;
    rows.push(row("frames-tilted", &o, &e));
    Ok(rows.join(" | "))
}

/// 조각 후보 위에 그려지는 고정 요소를 가린다(`data-tr-pt`의 마지막 칸): 누르기를 받지 않는(pointer-events: none) 막대도 위에 그려지면 잡고,
/// 화면을 덮는 투명한 감싸개·투명도 0인 덮개(조상의 투명도 0 포함)·뒤에 깔린 배경(z-index 음수)은 위에 그려지는 것으로 보지 않는다.
async fn fixed_overlays_without_pointer_events_are_seen_over_patches(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let id = e.open("overlays.html").await;
    let r = e.eval(&id, &format!("({})({})", tabripple_core::js::HYBRID_CAPTURE, capture_opts())).await;
    let doc: Value = serde_json::from_str(r.as_str().ok_or("no result")?).map_err(err)?;
    ensure(doc["ok"] == json!(true), format!("capture failed: {}", doc["why"]))?;
    let html = doc["html"].as_str().unwrap_or("");
    let over = |cid: &str| -> Result<String, String> {
        let at = html.find(&format!("id=\"{cid}\"")).ok_or(format!("no #{cid}"))?;
        let tag = &html[html[..at].rfind('<').unwrap_or(0)..at + html[at..].find('>').unwrap_or(0)];
        let pt = tag.split("data-tr-pt=\"").nth(1).and_then(|s| s.split('"').next()).ok_or(format!("#{cid} has no patch box: {tag}"))?;
        Ok(pt.rsplit('|').next().unwrap_or("").to_string())
    };
    let got: Vec<(String, String)> = ["a", "b", "c", "d", "e"].iter().map(|c| Ok((c.to_string(), over(c)?))).collect::<Result<_, String>>()?;
    let want = [("a", "1"), ("b", "0"), ("c", "0"), ("d", "0"), ("e", "0")];
    ensure(got.iter().zip(want).all(|((c, v), (wc, wv))| c == wc && v == wv), format!("overlaid flags {got:?}, want {want:?}"))?;
    Ok(format!("overlaid {got:?}"))
}

/// 움직이는 그림(APNG)은 복사본에서 첫 장면부터 다시 돌아 동결 때 보이던 장면과 달랐다(GitHub README의 데모 WebP가 아래쪽에서 달라 전체 페이지 비교에 떨어졌다).
/// 기준 화면이 담은 움직이는 그림은 그 자리를 오린 조각으로 바뀌어 동결 때의 장면 그대로 보이고 검증을 통과한다(뷰포트 안 하나, 접힌 아래 하나).
/// 움직이지 않는 그림은 표지가 달려도 예전 그대로 담기고, 조각으로 바뀐 그림의 원본 바이트는 복사본에 실리지 않는다.
/// 조각은 그림 상자 전체가 그대로 보였을 때만 만든다: 스크롤 칸에 반쯤 잘린 그림, 뒤집힌(`scaleX(-1)`) 그림, 다른 것이 위를 덮은 그림은 원본으로 남는다
/// (칸 안에 통째로 든 그림, 누르기를 받지 않는 그림은 조각이 된다). 조각이 된 그림은 페이지의 크기 규칙을 그대로 지녀, 복사본에서 폭을 좁히면 원래 비율로 줄어든다.
async fn animated_images_keep_the_frame_seen_at_freeze(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let id = e.open("animated.html").await;
    // 첫 장면(4초)이 끝나 두 그림 모두 둘째 장면에 머물 때까지. 접힌 아래 그림이 그려진 적이 없어도 장면은 시간에 맞춰 따라잡는다
    sleep(4800).await;
    e.open("plain.html").await;
    let out = e.ctl.freeze_now(&id).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("animated", &o, &e))?;
    let m = e.ctl.hybrid_manifest(&copy).ok_or("no manifest")?;
    let doc = e.ctl.site().respond(&format!("{FETCH_BASE}{copy}/h/index"));
    let html = String::from_utf8_lossy(&doc.body).to_string();
    let tag = |cid: &str| -> Result<String, String> {
        let at = html.find(&format!("id=\"{cid}\"")).ok_or(format!("no #{cid}"))?;
        Ok(html[html[..at].rfind('<').unwrap_or(0)..at + html[at..].find('>').unwrap_or(0)].to_string())
    };
    let site = e.ctl.site();
    let body = |rid: &str| site.respond(&format!("{FETCH_BASE}{copy}/h/{rid}")).body;
    for (cid, w, h) in [("top", 320, 160), ("below", 640, 320), ("inbox", 200, 100), ("nohit", 200, 100)] {
        let t = tag(cid)?;
        ensure(t.starts_with("<img") && t.contains("background:url(") && t.contains("100% 100%") && !t.contains("width:") && !t.contains("max-width:none"), format!("#{cid} is not a still patch that keeps the page's sizing: {t}"))?;
        // 자리 그림은 원본의 고유 크기를 가진 빈 SVG다
        let rid = t.split("src=\"").nth(1).and_then(|s| s.split('"').next()).ok_or(format!("#{cid} has no src: {t}"))?;
        let svg = String::from_utf8_lossy(&body(rid)).to_string();
        ensure(svg.starts_with("<svg") && svg.contains(&format!("width=\"{w}\" height=\"{h}\"")), format!("#{cid}'s holder {rid}: {svg}"))?;
    }
    for cid in ["still", "clipped", "mirrored", "covered"] {
        let t = tag(cid)?;
        ensure(!t.contains("background:url("), format!("#{cid} must stay as it is: {t}"))?;
    }
    ensure(m.counts.patched == 4, format!("four animated images should become patches: {:?}", m.counts))?;
    // 조각이 된 원본 APNG(anim.png, anim-b.png)는 담지 않는다
    let originals = [apng(320, 160, 4000), apng(640, 320, 4000)];
    for f in &m.resources {
        let r = site.respond(&format!("{FETCH_BASE}{copy}/h/{}", f.id));
        ensure(r.status == 200 && !originals.contains(&r.body), format!("the animated original {} was stored (status {})", f.id, r.status))?;
    }
    // 복사본을 열어 폭을 좁히면 `max-width:100%; height:auto`인 그림은 살아 있던 그림처럼 원래 비율(2:1)로 줄고, 조각은 상자를 따라 준다
    let shown = e.ctl.open(&e.frozen_url(&copy, "animated.html"), false).await.map_err(err)?;
    let opened = wait_for(15_000, || async { e.poll_eval(&shown, "document.readyState").await == json!("complete") && e.poll_eval(&shown, "!!document.querySelector('base[href]')").await == json!(true) }).await;
    ensure(opened, "the html copy did not open")?;
    let got = e.eval(&shown, "(() => { document.querySelector('main').style.maxWidth = '400px'; const i = document.getElementById('below'); const r = i.getBoundingClientRect(); return [r.width, r.height, getComputedStyle(i).backgroundSize]; })()").await;
    let (w, h) = (got[0].as_f64().unwrap_or(0.0), got[1].as_f64().unwrap_or(0.0));
    ensure(w > 100.0 && w <= 390.5 && (h / w - 0.5).abs() < 0.02 && got[2] == json!("100% 100%"), format!("the narrowed copy's #below is {got}"))?;
    Ok(format!("{} patched {}, narrowed #below {w}x{h}", row("animated", &o, &e), m.counts.patched))
}

/// 작은 움직이는 그림(스티커)이 조각 한도보다 많아도 뒤의 프레임(지도)은 조각을 얻는다: 프레임·비디오·캔버스의 조각을 먼저 만들고, 남은 한도를 그림이 쓴다.
/// 한도 밖의 스티커는 원본으로 남는다(장면이 모두 같은 그림이라 검증은 통과한다).
async fn many_animated_images_never_crowd_a_frame_out(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (_, out) = e.freeze("stickers.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("stickers", &o, &e))?;
    let m = e.ctl.hybrid_manifest(&copy).ok_or("no manifest")?;
    let doc = e.ctl.site().respond(&format!("{FETCH_BASE}{copy}/h/index"));
    let html = String::from_utf8_lossy(&doc.body).to_string();
    let at = html.find("id=\"map\"").ok_or("no #map")?;
    let map = &html[html[..at].rfind('<').unwrap_or(0)..at + html[at..].find('>').unwrap_or(0)];
    ensure(map.starts_with("<tr-box") && map.contains("background:url("), format!("the map lost its patch: {map}"))?;
    let stills = html.matches("<img").count();
    ensure(m.counts.patched == tabripple_core::hybrid::patch::MAX_PATCHES, format!("the map and {} stickers should be patches: {:?} ({stills} images)", tabripple_core::hybrid::patch::MAX_PATCHES - 1, m.counts))?;
    Ok(format!("{} patched {}", row("stickers", &o, &e), m.counts.patched))
}

/// 재료 모으기 스크립트에 주는 인자(`capture.rs`와 같은 값).
fn capture_opts() -> Value {
    use tabripple_core::hybrid::{MAX_ANIM_SCAN_MS, MAX_ANIMATED, MAX_ATTR_ELEMENTS, MAX_ATTR_MS, MAX_CANVAS_BYTES, MAX_CANVAS_PIXELS, MAX_CSSOM_CHECK, MAX_CSS_RULES, MAX_HTML_BYTES, MAX_NODES, MAX_SCRIPT_MS};
    json!({ "maxNodes": MAX_NODES, "maxCanvasBytes": MAX_CANVAS_BYTES, "maxCanvasPixels": MAX_CANVAS_PIXELS, "maxCssRules": MAX_CSS_RULES, "maxHtmlBytes": MAX_HTML_BYTES, "maxMs": MAX_SCRIPT_MS, "maxCssomCheck": MAX_CSSOM_CHECK, "maxAnimated": MAX_ANIMATED, "maxAnimScanMs": MAX_ANIM_SCAN_MS, "maxAttrMs": MAX_ATTR_MS, "maxAttrEls": MAX_ATTR_ELEMENTS, "arNonce": "n0nce" })
}

/// CSS-in-JS(`insertRule`로만 넣은 규칙)와 멈춰 있거나 끝나 값을 쥔 애니메이션이 있는 페이지: 재료 모으기가 살아 있는 규칙과 애니메이션의 지금 값을 함께 읽고(페이지의 규칙은 그대로 둔다),
/// 복사본은 그 규칙과 값으로 그려져 검증을 통과한다. 예전에는 글이 빈 `<style>`이 빈 채로 담겨 카드의 배경·테두리가 사라졌고, 복사본에서 애니메이션이 처음부터 다시 돌았다.
async fn css_in_js_rules_and_animation_values_reach_the_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let id = e.open("cssinjs.html").await;
    let rules_before = e.eval(&id, "[...document.styleSheets].map(s=>s.cssRules.length).join(',')").await;
    let r = e.eval(&id, &format!("({})({})", tabripple_core::js::HYBRID_CAPTURE, capture_opts())).await;
    let doc: Value = serde_json::from_str(r.as_str().ok_or("no result")?).map_err(err)?;
    ensure(doc["ok"] == json!(true), format!("capture failed: {}", doc["why"]))?;
    let css: Vec<&str> = doc["css"].as_array().ok_or("no css")?.iter().filter_map(Value::as_str).collect();
    ensure(css.len() == 2 && css.iter().any(|c| c.contains(".card") && c.contains("border")) && css.iter().any(|c| c.contains(".label-strong") && c.contains(".label {")), format!("live rules {css:?}"))?;
    // CSS 애니메이션은 값을 박지 않고 그 순간부터 이어 돌게 시작 시각만 옮긴다: 멈춘 채 5초 지점에 있는 것은 -5초, 0.15초에 끝나 값을 쥔 것은 -0.15초에서 시작한 것이 된다
    let anim: Vec<&str> = doc["anim"].as_array().ok_or("no anim")?.iter().filter_map(Value::as_str).collect();
    ensure(anim.iter().any(|a| *a == "animation-delay:-5000ms !important;") && anim.iter().any(|a| *a == "animation-delay:-150ms !important;"), format!("animation start times {anim:?}"))?;
    ensure(!anim.iter().any(|a| a.contains("transform:")), format!("no CSS animation value is pinned: {anim:?}"))?;
    // 값을 쥐지 않고 끝난 것(그려진 `.pop`)은 아주 오래전에 시작한 것으로, 스크립트 애니메이션은 지금 값으로
    ensure(anim.iter().filter(|a| **a == "animation-delay:-1000000s !important;").count() == 1 && anim.iter().filter(|a| **a == "opacity:0.4 !important;").count() == 1, format!("finished and script animations {anim:?}"))?;
    ensure(doc["animCut"] == json!(false), "the scan for finished animations was cut")?;
    let html = doc["html"].as_str().unwrap_or("");
    ensure(html.matches("data-tr-css=").count() == 2 && html.matches("data-tr-an=").count() == 4 && !html.contains("class=\"hiddenpop\" data-tr-an"), format!("marks in the serialization: {}", html.matches("data-tr-an=").count()))?;
    // 가상 요소의 애니메이션 표지(`data-tr-pa`)와 attr()가 값을 그리는 요소(`data-tr-ar`): 규칙이 고르지 않거나 그려지지 않는 요소에는 달리지 않는다
    ensure(html.matches("data-tr-pa=\"b:").count() == 1 && anim.iter().filter(|a| **a == "animation-delay:-5000ms !important;").count() == 2, format!("pseudo animation start times {anim:?}"))?;
    // `content: none`으로 덮인 탭에는 달리지 않고, 페이지가 미리 단 같은 이름의 표지는 복사본 글에 담기지 않아 표지는 우리 것(nonce로 시작) 하나뿐이다
    ensure(
        html.matches("data-tr-ar=").count() == 1 && html.contains("data-content=\"Pull requests\" data-tr-ar=\"n0nce data-content\""),
        format!("attr() marks only the drawn tab: {:?}", html.match_indices("data-tr-ar=").map(|(i, _)| &html[i.saturating_sub(60)..(i + 40).min(html.len())]).collect::<Vec<_>>()),
    )?;
    // 페이지는 그대로다: 표지는 살아 있는 문서에 달리지 않고(페이지가 스스로 단 것도 그대로), 규칙은 하나도 잃지 않았다
    ensure(e.eval(&id, "document.querySelectorAll('[data-tr-css],[data-tr-an],[data-tr-pa],[data-tr-c]').length").await == json!(0), "marks left behind")?;
    ensure(e.eval(&id, "[...document.querySelectorAll('[data-tr-ar]')].map(x=>x.getAttribute('data-tr-ar')).join('|')").await == json!("data-content"), "the page's own attribute is restored")?;
    ensure(e.eval(&id, "[...document.styleSheets].map(s=>s.cssRules.length).join(',')").await == rules_before, "the page lost CSSOM rules")?;
    let (_, out) = e.freeze("cssinjs.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("cssinjs", &o, &e))?;
    // 복사본 문서에는 그려지는 탭의 값만 남는다(덮인 것·그려지지 않는 것·페이지가 표지를 단 것의 값은 없다)
    let doc = String::from_utf8_lossy(&e.ctl.site().respond(&format!("{FETCH_BASE}{copy}/h/index")).body).to_string();
    ensure(doc.contains("data-content=\"Pull requests\"") && !doc.contains("SECRET") && !doc.contains("data-tr-ar"), format!("copy document keeps only the drawn value: {}", doc.len()))?;
    Ok(row("cssinjs", &o, &e))
}

/// 재료 모으기는 살아 있는 문서를 읽기만 한다: 페이지의 MutationObserver(문서와 그림자 루트)가 받는 바뀜이 하나도 없고, 속성·요소는 그대로다.
/// 예전에는 표지·입력 값·adoptedStyleSheets의 `<style>`을 살아 있는 요소에 달았다 떼고, 페이지가 단 `data-tr-*`도 직렬화하는 동안 뗐다 되돌려
/// 컴포넌트가 그 바뀜을 받아 다시 그리거나 무너질 수 있었다. 이제 그것들은 직렬화한 글에만 들어가고, 페이지가 단 `data-tr-*`는 그 글에서 빠진다.
async fn the_capture_reads_the_live_page_without_changing_it(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let id = e.open("readonly.html").await;
    let snapshot = "(() => { const h = document.getElementById('host'); const all = [...document.querySelectorAll('*'), ...h.shadowRoot.querySelectorAll('*')]; \
        return all.map(x => x.tagName + '[' + [...x.attributes].map(a => a.name + '=' + a.value).join(',') + ']').join(';') + '|' + document.adoptedStyleSheets.length + '|' + h.shadowRoot.adoptedStyleSheets.length \
        + '|' + document.getElementById('size').value + '|' + document.getElementById('typed').value + '|' + document.getElementById('cb').checked; })()";
    // (예전 방식은 고른 항목의 `selected` 속성을 뗐다 되돌려, 스크립트가 고른 항목(`select.value`)이 처음 항목으로 돌아갔다)
    ensure(e.eval(&id, "document.getElementById('size').value").await == json!("m"), "fixture: the script picks the second option")?;
    let before = e.eval(&id, snapshot).await;
    let watch = "(() => { window.__muts = 0; const o = { subtree: true, attributes: true, childList: true, characterData: true }; \
        window.__mo = new MutationObserver((r) => { window.__muts += r.length; }); window.__mo.observe(document, o); window.__mo.observe(document.getElementById('host').shadowRoot, o); return 1; })()";
    ensure(e.eval(&id, watch).await == json!(1), "observer not installed")?;
    let r = e.eval(&id, &format!("({})({})", tabripple_core::js::HYBRID_CAPTURE, capture_opts())).await;
    let doc: Value = serde_json::from_str(r.as_str().ok_or("no result")?).map_err(err)?;
    ensure(doc["ok"] == json!(true), format!("capture failed: {}", doc["why"]))?;
    let muts = e.eval(&id, "window.__muts + window.__mo.takeRecords().length").await;
    ensure(muts == json!(0), format!("the capture changed the live page: {muts} mutation records"))?;
    ensure(e.eval(&id, snapshot).await == before, "the live page's elements or attributes differ after the capture")?;
    let html = doc["html"].as_str().unwrap_or("");
    let tag = |needle: &str| -> Result<String, String> {
        let at = html.find(needle).ok_or(format!("no {needle}"))?;
        Ok(html[html[..at].rfind('<').unwrap_or(0)..at + html[at..].find('>').unwrap_or(0) + 1].to_string())
    };
    // 페이지가 단 표지(대소문자가 달라도)는 글에 없다. 문서 요소의 표지도(맨 끝 스크립트는 그 표지를 다는 글이라 빼고 본다)
    let lower = html[..html.find("</main>").ok_or("no </main>")?].to_ascii_lowercase();
    let leaked: Vec<&str> = ["forged", "data-tr-c=\"3\"", "data-tr-c=\"7\"", "data-tr-pt=\"0|0|9|9", "data-tr-sc=\"1,1\""].into_iter().filter(|s| lower.contains(s)).collect();
    ensure(leaked.is_empty(), format!("page-set data-tr-* reached the serialization: {leaked:?}"))?;
    // 입력 칸의 지금 값은 글에만 옮긴다
    ensure(tag("id=\"typed\"")?.contains("value=\"typed-now\""), format!("typed value: {}", tag("id=\"typed\"")?))?;
    ensure(!tag("id=\"cb\"")?.contains("checked"), format!("unchecked box: {}", tag("id=\"cb\"")?))?;
    ensure(tag("value=\"m\"")?.contains("selected") && !tag("value=\"s\"")?.contains("selected"), "selected option")?;
    // adoptedStyleSheets는 `<head>` 끝과 그림자 루트 끝의 `<style>`로, 그림자 루트는 선언형 템플릿으로
    let head_end = html.find("</head>").ok_or("no </head>")?;
    ensure(html[..head_end].rfind("<style>").is_some_and(|s| html[s..head_end].contains(".row")), "document adopted sheet")?;
    let shadow = html.split("<template shadowrootmode=\"open\">").nth(1).and_then(|s| s.split("</template>").next()).ok_or("no shadow template")?;
    ensure(shadow.contains("<b class=\"in\">Shadow text</b>") && shadow.contains("<style>") && shadow.contains(".in"), format!("shadow root: {shadow}"))?;
    // 글자·속성의 이스케이프와 날 글, 이름공간 속성은 브라우저 직렬화와 같다
    ensure(html.contains("Escapes: a &lt; b &amp; c&nbsp;d") && html.contains("if (1 < 2 && \"</p>\")") && html.contains("xlink:href=\"#g\""), "escaping")?;
    ensure(html.contains("<template id=\"tpl\"><img alt=\"\"></template>"), format!("template content: {}", tag("id=\"tpl\"")?))?;
    let (_, out) = e.freeze("readonly.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("readonly", &o, &e))?;
    Ok(row("readonly", &o, &e))
}

/// 끝없이 도는 띠(돌아가는 광고·시계, 화면의 7% 남짓)는 복사본이 어느 순간을 담든 기준 화면과 맞지 않는다. 두 기준 화면 사이에 바뀐 그 자리만 비교에서 빼고 나머지는 같은 문턱으로 본다.
async fn a_region_that_keeps_changing_is_left_out_of_the_comparison(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (_, out) = e.freeze("ticker.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("ticker", &o, &e))?;
    let met = e.ctl.hybrid_manifest(&copy).and_then(|m| m.metrics).ok_or("no metrics")?;
    ensure(met.excluded_view > 0.0 && met.excluded_view <= tabripple_core::hybrid::compare::MAX_DYNAMIC, format!("excluded {} {}", met.excluded_view, row("ticker", &o, &e)))?;
    Ok(format!("{} excluded {:.3}", row("ticker", &o, &e), met.excluded_view))
}

/// 요소는 몇 개 안 되지만 `data:` 그림과 큰 글이 문서를 부풀린 페이지도 재료 모으기 스크립트가 직렬화를 시작하지 않고 접으며(`html_budget`), 바로 뒤의 평가가 막히지 않고, 임시 표지가 남지 않는다.
async fn huge_inline_data_does_not_stall_the_renderer(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let id = e.open("plain.html").await;
    // 요소 열두 개 안팎: 8MiB짜리 `data:` 그림 다섯(40MiB)과 8MiB 글 하나
    e.eval(&id, "(()=>{const big='A'.repeat(8*1024*1024);for(let i=0;i<5;i++){const m=document.createElement('img');m.src='data:image/png;base64,'+big+i;document.body.appendChild(m);}const p=document.createElement('p');p.textContent=big;document.body.appendChild(p);return document.getElementsByTagName('*').length;})()").await;
    // 페이지가 만든 요소의 그림 해독·배치가 끝나 시험이 그 시간을 스크립트 탓으로 재지 않게 한다
    sleep(800).await;
    e.eval(&id, "1").await;
    let t = Instant::now();
    let r = e.eval(&id, &format!("({})({})", tabripple_core::js::HYBRID_CAPTURE, capture_opts())).await;
    let script_ms = t.elapsed().as_millis();
    let doc: Value = serde_json::from_str(r.as_str().ok_or("no result")?).map_err(err)?;
    ensure(doc["ok"] == json!(false) && doc["why"] == json!("html_budget"), format!("the script should give up before serializing: {}", doc.to_string().chars().take(200).collect::<String>()))?;
    ensure(script_ms < 400, format!("the capture script held the renderer {script_ms} ms"))?;
    let t = Instant::now();
    ensure(e.eval(&id, "1+1").await == json!(2), "evaluate after the capture script")?;
    let next_ms = t.elapsed().as_millis();
    ensure(next_ms < 300, format!("the next evaluate waited {next_ms} ms"))?;
    ensure(e.eval(&id, "document.querySelectorAll('[data-tr-src],[data-tr-box],[data-tr-cv]').length").await == json!(0), "marks left behind")?;
    // 같은 페이지가 한도 안으로 줄면 평소처럼 직렬화된다
    e.eval(&id, "(()=>{document.querySelectorAll('img').forEach(i=>i.remove());document.querySelector('p:last-of-type').textContent='small';})()").await;
    let r = e.eval(&id, &format!("({})({})", tabripple_core::js::HYBRID_CAPTURE, capture_opts())).await;
    let doc: Value = serde_json::from_str(r.as_str().ok_or("no result")?).map_err(err)?;
    ensure(doc["ok"] == json!(true), format!("a small page is serialized: {}", doc["why"]))?;
    Ok(format!("script gave up in {script_ms} ms, next evaluate {next_ms} ms"))
}

/// 큰 캔버스 여러 개가 있어도 재료 모으기 스크립트는 화소 예산을 넘는 캔버스를 읽지 않으며(렌더러를 오래 붙잡지 않는다), 바로 뒤의 평가가 막히지 않는다.
/// 읽지 않은 캔버스는 기준 화면에서 오린 조각이 대신해 HTML 복사본이 된다(예전에는 캔버스 하나라도 예산을 넘으면 이미지 복사본에 남았다).
async fn many_large_canvases_do_not_stall_the_renderer(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let id = e.open("canvas-many.html").await;
    let opts = capture_opts();
    let t = Instant::now();
    let r = e.eval(&id, &format!("({})({opts})", tabripple_core::js::HYBRID_CAPTURE)).await;
    let script_ms = t.elapsed().as_millis();
    let doc: Value = serde_json::from_str(r.as_str().ok_or("no result")?).map_err(err)?;
    ensure(doc["ok"] == json!(true) && doc["stat"]["big"] == json!(6) && !doc["html"].as_str().unwrap_or("").contains("data-tr-cv"), format!("no canvas over the budget is encoded: {}", doc["stat"]))?;
    ensure(doc["cands"].as_array().is_some_and(|c| c.len() == 6), format!("every unread canvas is a patch candidate: {}", doc["cands"]))?;
    ensure(script_ms < 400, format!("the capture script held the renderer {script_ms} ms"))?;
    let t = Instant::now();
    ensure(e.eval(&id, "1+1").await == json!(2), "evaluate after the capture script")?;
    let next_ms = t.elapsed().as_millis();
    ensure(next_ms < 300, format!("the next evaluate waited {next_ms} ms"))?;
    // 임시 표지가 남지 않았다
    ensure(e.eval(&id, "document.querySelectorAll('[data-tr-box],[data-tr-cv],[data-tr-pt]').length").await == json!(0), "marks left behind")?;
    // 동결 전체: 읽지 않은 캔버스 여섯은 기준 화면의 조각으로 담겨 HTML 복사본이 된다
    let (_, out) = e.freeze("canvas-many.html", 0).await;
    let (copy, ms) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted && e.ctl.hybrid_manifest(&copy).is_some_and(|m| m.counts.patched == 6), row("canvas-many", &o, &e))?;
    Ok(format!("script took {script_ms} ms, next evaluate {next_ms} ms, freeze {ms} ms, {}", row("canvas-many", &o, &e)))
}

/// 같은 주소를 여러 번 불러 자원 시간 기록이 여러 개여도 MHTML 크기 어림은 주소마다 한 번만 센다(예전에는 40번 불러온 1MB 그림이 40MB로 어림돼 `mhtml_too_large`가 났다).
async fn the_size_estimate_counts_each_url_once(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let id = e.open("plain.html").await;
    let script = format!(
        "(()=>{{const E=(n,b,t)=>({{name:n,initiatorType:t,decodedBodySize:b,encodedBodySize:0,transferSize:0}});\
         performance.getEntriesByType=()=>[...Array(40).fill(E('http://x.test/a.png',1000000,'img')),E('http://x.test/b.css',500,'css'),E('http://x.test/a.png',900000,'img'),E('http://x.test/s.js',9999999,'script')];\
         return ({})();}})()",
        tabripple_core::js::HYBRID_SIZE_ESTIMATE
    );
    let v = e.eval(&id, &script).await;
    ensure(v == json!(1_000_500), format!("expected 1000500 (a.png once at its largest, b.css once, script skipped), got {v}"))?;
    Ok(format!("estimate {v}"))
}

/// 동결은 검증을 기다리지 않는다: 동결이 돌아온 시점에는 판정이 없고(검증은 숨은 대상의 이동 하나가 2초쯤 걸린다), 켜고 끈 동결 시간이 비슷하다.
async fn image_freeze_does_not_wait_for_the_verification(fx: &Arc<Fixtures>) -> Res {
    let off = Env::new(fx, |s| s.hybrid_copy = false).await;
    let mut off_ms = Vec::new();
    for _ in 0..3 {
        let (_, out) = off.freeze("board.html", 0).await;
        off_ms.push(copy_of(&out)?.1);
    }
    ensure(off.ctl.hybrid_outcomes().is_empty() && off.ctl.hybrid_targets().created == 0, "hybrid_copy=false must do no hybrid work")?;
    drop(off);
    let on = Env::new(fx, |_| {}).await;
    let mut on_ms = Vec::new();
    for _ in 0..3 {
        let (_, out) = on.freeze("board.html", 0).await;
        let (copy, ms) = copy_of(&out)?;
        on_ms.push(ms);
        // 동결이 돌아온 때 판정은 아직이다(복사본의 HTML 판이 색인에 없다)
        ensure(on.ctl.hybrid_state(&copy).is_none(), "the verdict was already there when the freeze returned: verification is not asynchronous")?;
        on.wait_outcome(&copy, 30_000).await?;
    }
    off_ms.sort_unstable();
    on_ms.sort_unstable();
    let (m_off, m_on) = (off_ms[1], on_ms[1]);
    ensure(m_on <= m_off + 1500, format!("freeze with hybrid on ({m_on} ms) is much slower than off ({m_off} ms)"))?;
    Ok(format!("freeze ms off {off_ms:?} on {on_ms:?} (median {m_off} -> {m_on}, capture cost {})", m_on as i64 - m_off as i64))
}

/// 검증하는 동안 살아 있던 사이트로 요청이 한 건도 가지 않고, 저장된 복사본을 열어 그릴 때도 바깥으로 나가는 요청이 없다.
async fn no_external_requests_while_the_copy_renders(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| {
        s.hybrid_copy_display = true;
        s.hybrid_fetch_resources = true;
        // 복사본을 보는 동안 실제 주소를 미리 불러 두는 기능(prewarm)은 일부러 살아 있는 사이트로 요청을 보내므로 이 시험에서는 끈다.
        s.prewarm_after_ms = 0;
    })
    .await;
    let (_, out) = e.freeze("board.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let before = support::total_hits();
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("board", &o, &e))?;
    let during = support::total_hits() - before;
    ensure(during == 0, format!("{during} requests reached the live site during verification"))?;
    // 저장된 복사본을 동결 화면 주소로 열어 그린다(읽기 전용, 동결 화면이 HTML 복사본이 된다)
    let tab = e.ctl.open(&e.frozen_url(&copy, "board.html"), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&tab, "document.readyState").await == json!("complete") && e.poll_eval(&tab, "document.querySelectorAll('user-card').length").await == json!(24) }).await, "the html copy did not render")?;
    sleep(800).await;
    let after = support::total_hits() - before;
    let urls = e.eval(&tab, "JSON.stringify(performance.getEntriesByType('resource').map(r => r.name))").await;
    let urls: Vec<String> = serde_json::from_str(urls.as_str().unwrap_or("[]")).unwrap_or_default();
    let prefix = format!("{FETCH_BASE}{copy}/h/");
    let outside: Vec<&String> = urls.iter().filter(|u| !u.starts_with(&prefix) && !u.starts_with("data:")).collect();
    let scripts = e.eval(&tab, "document.scripts.length").await.as_i64().unwrap_or(-1);
    let title = e.eval(&tab, "document.title").await;
    ensure(after == 0 && outside.is_empty(), format!("requests left the copy: live hits {after}, outside {outside:?}"))?;
    ensure(scripts == 0 && title == json!("Board - Releases"), format!("scripts {scripts}, title {title}"))?;
    ensure(!urls.is_empty(), "the copy should have loaded local resources (css, images, font)")?;
    let fonts = e.eval(&tab, "document.fonts.size").await.as_i64().unwrap_or(0);
    Ok(format!("{} local resources, 0 external requests, {fonts} font faces, no scripts", urls.len()))
}

/// 숨은 대상은 창도 탭도 만들지 않고, 판정이 나면 모두 닫혀 있다.
async fn the_hidden_target_creates_no_tab_and_is_cleaned_up(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (_, out) = e.freeze("simple.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let tabs_before: Vec<String> = e.ctl.list_tabs().into_iter().map(|t| t.id).collect();
    let pages_before = e.page_targets().await.iter().filter(|t| t["type"] == "page").count();
    let mut seen_hidden = false;
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end && !e.ctl.hybrid_outcomes().iter().any(|o| o.copy == copy) {
        let targets = e.page_targets().await;
        let pages = targets.iter().filter(|t| t["type"] == "page").count();
        ensure(pages == pages_before, format!("a page target appeared during verification: {pages} vs {pages_before}"))?;
        let tabs: Vec<String> = e.ctl.list_tabs().into_iter().map(|t| t.id).collect();
        ensure(tabs == tabs_before, format!("the tab list changed during verification: {tabs:?} vs {tabs_before:?}"))?;
        seen_hidden |= targets.iter().any(|t| t["url"].as_str().is_some_and(|u| u.contains("/v/")));
        sleep(60).await;
    }
    let o = e.wait_outcome(&copy, 5_000).await?;
    ensure(o.accepted, row("simple", &o, &e))?;
    let t = e.ctl.hybrid_targets();
    let left = e.page_targets().await.iter().filter(|t| t["url"].as_str().is_some_and(|u| u.contains("/v/"))).count();
    ensure(t.created == 1 && t.closed == 1 && t.open == 0 && left == 0, format!("hidden targets not cleaned: {t:?}, still listed {left}"))?;
    Ok(format!("verification target seen while running: {seen_hidden}; created {} closed {} still open {}; page targets unchanged ({pages_before})", t.created, t.closed, t.open))
}

/// 저장된 HTML 복사본은 목록에 있는 경로로만 나가고, 보안 머리글이 모두 붙고, 다른 경로·다른 토큰은 404다.
async fn the_copy_is_served_only_by_manifest_routes_with_a_strict_csp(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (_, out) = e.freeze("simple.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("simple", &o, &e))?;
    let m = e.ctl.hybrid_manifest(&copy).ok_or("no manifest")?;
    let site = e.ctl.site();
    let at = |p: &str| site.respond(&format!("{FETCH_BASE}{copy}/{p}"));
    let doc = at("h/index");
    let csp = doc.header("Content-Security-Policy").unwrap_or_default().to_string();
    let prefix = format!("{FETCH_BASE}{copy}/h/");
    for want in [
        "default-src 'none'", &format!("img-src {prefix}"), &format!("font-src {prefix}"), &format!("style-src {prefix}"), "script-src 'none'", "connect-src 'none'", "frame-src 'none'", "object-src 'none'",
        "form-action 'none'", "base-uri 'none'", "frame-ancestors 'none'",
    ] {
        ensure(csp.contains(want), format!("the CSP lacks {want:?}: {csp}"))?;
    }
    ensure(doc.header("Cache-Control") == Some("no-store") && doc.header("X-Content-Type-Options") == Some("nosniff") && doc.header("Referrer-Policy") == Some("no-referrer"), "document headers")?;
    ensure(doc.header("Content-Type") == Some("text/html; charset=utf-8"), "document type")?;
    // 목록의 모든 자원은 목록의 종류로 나가고, 목록에 없는 id·다른 모양은 404다
    let mut served = 0;
    for r in &m.resources {
        let resp = at(&format!("h/{}", r.id));
        ensure(resp.status == 200 && resp.header("Content-Type") == Some(r.mime.as_str()) && resp.body.len() as u64 == r.len, format!("resource {} -> {}", r.id, resp.status))?;
        ensure(resp.header("Content-Security-Policy").is_some_and(|c| c.contains("sandbox")) && resp.header("X-Content-Type-Options") == Some("nosniff"), format!("resource {} headers", r.id))?;
        served += 1;
    }
    for bad in ["h/r9999", "h/../index", "h/doc", "h/h_doc", "h/manifest", "h/h_manifest", "h/r0/x", "h/%2e%2e/t0", "h/icon", "h/t0"] {
        ensure(at(bad).status == 404 || bad == "h/index", format!("{bad} must not be served: {}", at(bad).status))?;
    }
    // 다른 복사본의 경로로는 이 복사본의 자원이 나가지 않는다
    ensure(site.respond(&format!("{FETCH_BASE}{}/h/index", "0".repeat(32))).status == 404, "an unknown copy")?;
    // 검증 경로: 토큰이 없거나 틀리면 404, 정제본의 문서는 한 번만
    ensure(at("v/not-a-token/index").status == 404 && at("v/index").status == 404 && at("v/a/b/c").status == 404, "verification routes need a live token")?;
    // 이미지 복사본의 길은 그대로
    ensure(at("t0").status == 200 && at("ov").status != 500, "image copy routes still work")?;
    Ok(format!("{served} manifest resources served with sandbox CSP; doc CSP strict; unknown/escape routes 404"))
}

/// 저장된 HTML 파일이 깨지거나 없으면 동결 화면은 이미지 복사본이다(원래 주소로 가지 않는다).
async fn corrupt_or_missing_html_falls_back_to_the_image_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy_display = true).await;
    let (_, out) = e.freeze("simple.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    ensure(o.accepted, row("simple", &o, &e))?;
    let site = e.ctl.site();
    let url = e.frozen_url(&copy, "simple.html");
    let shown = site.respond(&url);
    let body = String::from_utf8_lossy(&shown.body).to_string();
    ensure(shown.status == 200 && body.contains("<base href=") && body.contains("shadowrootmode") == false && !body.contains(&format!("{copy}/t0")), "with the dev switch on, the frozen page is the html copy")?;
    ensure(shown.header("Content-Security-Policy").is_some_and(|c| c.contains(&format!("base-uri {FETCH_BASE}{copy}/h/")) && c.contains("script-src 'none'")), "display CSP")?;
    let dir = e.data.join("copies").join(&copy);
    // 1) 자원 하나가 바뀐다: 그 자원만 없다. 문서는 그대로 나온다
    let any_res = std::fs::read_dir(&dir).unwrap().flatten().map(|f| f.file_name().to_string_lossy().to_string()).find(|n| n.starts_with("h_r") || n.starts_with("h_f")).ok_or("no resource file")?;
    let mut b = std::fs::read(dir.join(&any_res)).unwrap();
    let last = b.len() - 1;
    b[last] ^= 1;
    std::fs::write(dir.join(&any_res), b).unwrap();
    let rid = any_res.trim_start_matches("h_");
    ensure(site.respond(&format!("{FETCH_BASE}{copy}/h/{rid}")).status == 404, "a corrupt resource must not be served")?;
    // 2) 문서가 바뀐다: 동결 화면은 이미지 복사본, HTML 경로는 404
    let mut d = std::fs::read(dir.join("h_doc")).unwrap();
    let last = d.len() - 1;
    d[last] ^= 1;
    std::fs::write(dir.join("h_doc"), d).unwrap();
    let after = site.respond(&url);
    let abody = String::from_utf8_lossy(&after.body).to_string();
    ensure(after.status == 200 && abody.contains(&format!("{copy}/t0")) && !abody.contains("<base href="), format!("a corrupt html copy must show the image copy (status {})", after.status))?;
    ensure(site.respond(&format!("{FETCH_BASE}{copy}/h/index")).status == 404, "a corrupt document route")?;
    // 3) 문서 파일이 없다
    std::fs::remove_file(dir.join("h_doc")).unwrap();
    let missing = site.respond(&url);
    ensure(missing.status == 200 && String::from_utf8_lossy(&missing.body).contains(&format!("{copy}/t0")), "a missing html file must show the image copy")?;
    ensure(missing.headers.iter().all(|(k, _)| !k.eq_ignore_ascii_case("Location")), "never redirect to the original address")?;
    // 이미지 복사본을 실제로 열어도 그려진다
    let tab = e.ctl.open(&url, false).await.map_err(err)?;
    ensure(wait_for(10_000, || async { e.poll_eval(&tab, "location.href").await.as_str().is_some_and(|u| tabripple_core::frozen_url::is_frozen(FETCH_BASE, u)) && e.poll_eval(&tab, "document.readyState").await == json!("complete") }).await, "image copy page did not load")?;
    let imgs = e.eval(&tab, "document.images.length").await.as_i64().unwrap_or(0);
    ensure(imgs > 0, "the image copy has tiles")?;
    Ok(format!("corrupt resource 404, corrupt/missing document -> image copy ({imgs} images)"))
}

/// 비밀 칸의 값(비밀번호·숨김·카드·일회용 코드·파일·textarea)은 저장된 HTML 복사본 어디에도 없다(통과했든 이미지 복사본으로 남았든).
async fn secrets_never_reach_the_stored_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (_, out) = e.freeze("secrets.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 30_000).await?;
    let site = e.ctl.site();
    let mut all = String::new();
    if let Some(m) = e.ctl.hybrid_manifest(&copy).filter(|m| m.accepted) {
        all.push_str(&String::from_utf8_lossy(&site.respond(&format!("{FETCH_BASE}{copy}/h/index")).body));
        for r in &m.resources {
            all.push_str(&String::from_utf8_lossy(&site.respond(&format!("{FETCH_BASE}{copy}/h/{}", r.id)).body));
        }
    }
    ensure(!all.contains("SECRET"), "a secret value reached the html copy")?;
    // 디스크에도 평문으로는 없다(금고가 모두 암호화한다)
    let mut stack = vec![e.data.clone()];
    while let Some(d) = stack.pop() {
        for f in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = f.path();
            if p.is_dir() {
                stack.push(p);
            } else if std::fs::read(&p).is_ok_and(|b| b.windows(6).any(|w| w == b"SECRET" || w == b"visibl")) {
                return Err(format!("plaintext on disk: {}", p.display()));
            }
        }
    }
    Ok(format!("{} ({} chars of html checked, nothing on disk in plaintext)", row("secrets", &o, &e), all.len()))
}

/// 설정으로 끄면 HTML 복사본 일을 전혀 하지 않는다(숨은 대상도 만들지 않는다). 복사본은 이미지뿐이다.
async fn the_setting_turns_the_hybrid_copy_off(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let (_, out) = e.freeze("simple.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    sleep(3500).await;
    ensure(e.ctl.hybrid_outcomes().is_empty() && e.ctl.hybrid_state(&copy).is_none() && e.ctl.hybrid_targets().created == 0, "hybrid work happened with the setting off")?;
    ensure(e.ctl.site().respond(&format!("{FETCH_BASE}{copy}/h/index")).status == 404, "no html route")?;
    Ok("no outcome, no state, no hidden target".into())
}

/// 검증을 기다리는 사이 복사본이 지워지면(되살림·탭 닫기) 아무 파일도 남기지 않고, 숨은 대상도 남지 않는다.
async fn a_copy_deleted_during_verification_leaves_nothing(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (id, out) = e.freeze("simple.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    // 탭을 닫아 복사본이 최근 복사본이 아니라 지워지게 한다(되살림은 복사본을 지운다)
    e.ctl.revive(&id).await.map_err(err)?;
    ensure(wait_for(10_000, || async { !e.data.join("copies").join(&copy).exists() }).await, "the revived copy was not deleted")?;
    ensure(wait_for(30_000, || async { e.ctl.hybrid_idle() }).await, "the verifier never went idle")?;
    sleep(300).await;
    ensure(!e.data.join("copies").join(&copy).exists(), "files of a deleted copy came back")?;
    ensure(!e.ctl.hybrid_outcomes().iter().any(|o| o.copy == copy), "a verdict was recorded for a deleted copy")?;
    ensure(e.ctl.hybrid_targets().open == 0, "hidden target left open")?;
    Ok("no files, no verdict, no open target".into())
}

/// 컨트롤러가 멈추면(앱 종료) 검증 중이던 숨은 대상이 닫힌다.
async fn stopping_the_controller_closes_the_hidden_target(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let (_, out) = e.freeze("board.html", 0).await;
    let (copy, _) = copy_of(&out)?;
    // 검증이 대상을 만들 때까지
    ensure(wait_for(20_000, || async { e.ctl.hybrid_targets().created > 0 }).await, "verification never started")?;
    let watcher = connect_ws(&e.chrome.ws_url).await.map_err(err)?;
    let w = Cdp::start(watcher);
    e.ctl.stop();
    let listed = |w: Cdp| async move {
        let r = w.browser("Target.getTargets", json!({})).await.unwrap();
        r["targetInfos"].as_array().map(|a| a.iter().filter(|t| t["url"].as_str().is_some_and(|u| u.contains("/v/"))).count()).unwrap_or(99)
    };
    let gone = wait_for(8000, || async { listed(w.clone()).await == 0 }).await;
    ensure(gone, "the hidden verification target is still open after stop()")?;
    ensure(e.ctl.hybrid_outcomes().iter().all(|o| o.copy != copy) || e.ctl.hybrid_targets().open == 0, "target accounting")?;
    Ok("the hidden target was closed by stop()".into())
}

async fn interrupted_tile_capture_releases_live_chrome(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| { s.hybrid_copy = false; s.tile_h = 64; }).await;
    for refocus in [false, true] {
        let id = e.open("long-fixed.html").await;
        e.eval(&id, "scrollTo(0,3500)").await;
        e.open("plain.html").await;
        let mut freeze = Box::pin(e.ctl.freeze_now(&id));
        let observed = wait_for(8_000, || async { e.eval(&id, "getComputedStyle(document.querySelector('header')).visibility === 'hidden'").await == true });
        tokio::select! {
            out = &mut freeze => return Err(format!("freeze ended before interruption: {out:?}")),
            hidden = observed => ensure(hidden, "capture never hid the header")?,
        }
        if refocus {
            e.cdp.browser("Target.activateTarget", json!({"targetId": id})).await.map_err(err)?;
            let out = freeze.await;
            ensure(copy_of(&out).is_err(), format!("capture committed after focus: {out:?}"))?;
        } else { drop(freeze); }
        let clean = "scrollY===3500 && document.getAnimations().length===0 && ![...document.querySelectorAll('*')].some(el=>el.getAttributeNames().some(k=>k.startsWith('data-tr-pin-'))) && document.elementFromPoint(30,23)?.closest('a')?.hash==='#top'";
        ensure(wait_for(3_000, || async { e.poll_eval(&id, clean).await == true }).await, format!("live page not restored after refocus={refocus}"))?;
    }
    Ok("cancellation and refocus restored the header link, scroll offset, animations and markers".into())
}

async fn pin_geometry_preserves_displayed_targets(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "pin-cases.html";
    let (_, out) = e.freeze(path, 2200).await;
    let (copy, _) = copy_of(&out)?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('#p img') && document.readyState==='complete'").await == true }).await, "image copy did not open")?;
    e.eval(&shown, "scrollTo(0,0)").await;
    let targets = e.eval(&shown, "[document.elementFromPoint(130,128)?.closest('a')?.hash,document.elementFromPoint(innerWidth-55,innerHeight-97)?.closest('a')?.hash,[...document.querySelectorAll('.pin')].every(p=>p.offsetWidth*p.offsetHeight<=innerWidth*innerHeight/2)]").await;
    ensure(targets == json!(["#under","#chat",true]), format!("widget shell hides the document or chat button: {targets}"))?;
    ensure(e.eval(&shown, "!!document.querySelector('#p > a.l[href$=\"#overlap\"]') && !document.querySelector('.pin a[href$=\"#overlap\"]')").await == true, "overlapping sticky link moved with a composite pin")?;
    ensure(e.eval(&shown, "[...document.querySelectorAll('#p > a.l')].some(a=>a.hash==='#unmaskable')").await == true, "unmaskable control vanished instead of remaining in the tiled document")?;
    ensure(e.eval(&shown, "!!document.querySelector('a[href$=\"#hidden\"]') && document.elementFromPoint(100,170)?.matches('.pin')").await == true, "blank header allowed a hit on the link behind it")?;
    ensure(e.eval(&shown,"[...document.querySelectorAll('#p > a.l')].some(a=>a.hash==='#fixed-overlap') && !document.elementFromPoint(685,32)?.closest('.pin')").await == true, "fixed half of an overlap still carried sticky pixels to the top")?;
    let dropdown = e.eval(&shown, "document.elementFromPoint(350,110)?.closest('a')?.hash").await;
    ensure(dropdown == "#menu", format!("open dropdown was clipped below its header: {dropdown}"))?;
    Ok("page, floating widget and expanded menu have independent hit targets".into())
}

async fn long_image_copy_keeps_fixed_sticky_and_body_pixels(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "long-fixed.html";
    let (_, out) = e.freeze(path, 3500).await;
    let (copy, _) = copy_of(&out)?;
    let site = e.ctl.site();
    let html = site.respond(&e.frozen_url(&copy, path));
    let (_, tiles) = tiles_of(&String::from_utf8_lossy(&html.body));
    let palette = [[241u8,52,38], [33,171,100], [33,67,171], [244,195,73], [112,207,225], [189,121,205]];
    let color = |p: [u8;3]| palette.iter().position(|rgb| (0..3).all(|i| p[i].abs_diff(rgb[i]) <= 12));
    let mut bands = Vec::new();
    for (n, y, h) in tiles {
        let raw = site.respond(&format!("{FETCH_BASE}{copy}/t{n}"));
        let img = image::load_from_memory(&raw.body).map_err(err)?.to_rgb8();
        let mut last = None;
        for row in 0..img.height() {
            let c = color(img.get_pixel(img.width()/2, row).0);
            if c != last { bands.push(((y + f64::from(row) * h / f64::from(img.height())).round() as i64, c)); last = c; }
        }
    }
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('#p > img') && document.readyState === 'complete'").await == true }).await, "no displayed image copy")?;
    let session = e.session(&shown).await;
    e.cdp.page(&session, "Input.dispatchMouseEvent", json!({"type":"mouseMoved","x":32,"y":23})).await.map_err(err)?;
    ensure(wait_for(5_000, || async { e.poll_eval(&shown, "!!document.querySelector('.pin a.r') && !document.querySelector('#p a.r[href]')").await == true }).await, "image backgrounds expose the internal revive URL on hover")?;
    ensure(e.eval(&shown,"[...document.querySelectorAll('.pin')].every(p=>{const imgs=p.querySelectorAll('img');return imgs.length===1 && Math.abs(imgs[0].naturalHeight-p.offsetHeight)<=1 && Math.abs(imgs[0].naturalWidth-p.offsetWidth)<=1})").await == true, "surviving pin does not have its own box-sized image")?;
    let mut observations = Vec::new();
    for (y, nav_y) in [(0, 180), (3500, 70), (100_000, 70)] {
        e.eval(&shown, &format!("scrollTo(0,{y})")).await;
        sleep(150).await;
        let scroll = e.eval(&shown, "scrollY").await;
        let p = e.cdp.page(&session,"Page.captureScreenshot",json!({"format":"png"})).await.map_err(err)?;
        let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, p["data"].as_str().ok_or("missing screenshot")?).map_err(err)?;
        let img = image::load_from_memory(&png).map_err(err)?.to_rgb8();
        let px = [22, nav_y, img.height()/2, img.height()-25].map(|r| color(img.get_pixel(img.width()/2, r).0));
        let upper = y == 0;
        let expected = if upper { [128u8,96,223] } else { [196u8,56,119] };
        let sample = img.get_pixel(img.width()-60, 20).0;
        let hit = e.eval(&shown, "document.elementFromPoint(document.documentElement.clientWidth-60,20)?.closest('a')?.hash").await;
        let stack = e.eval(&shown, "document.elementsFromPoint(document.documentElement.clientWidth-60,20).slice(0,12).map(el=>[el.className,el.hash,el.closest('.pin')?.dataset.x])").await;
        ensure((0..3).all(|i| sample[i].abs_diff(expected[i]) <= 12) && hit == if upper { "#upper" } else { "#lower" }, format!("negative sticky at {scroll}: pixel {sample:?}, link {hit}, stack {stack}"))?;
        observations.push((scroll, px));
    }
    ensure(observations.iter().enumerate().all(|(i, (_, px))| *px == [Some(0),Some(1),Some(3+i),Some(2)]), format!("displayed (header,nav,body,footer): {observations:?}; captured tile color boundaries: {bands:?}"))?;
    Ok(format!("displayed header, sticky nav, content and footer at {observations:?}"))
}

/// 두 PNG에서 어느 채널이든 40 넘게 다른 화소의 비율. 크기가 다르면 1.
fn png_diff(a: &[u8], b: &[u8]) -> f64 {
    let (Ok(a), Ok(b)) = (image::load_from_memory(a), image::load_from_memory(b)) else { return 1.0 };
    let (a, b) = (a.to_rgb8(), b.to_rgb8());
    if a.dimensions() != b.dimensions() {
        return 1.0;
    }
    let off = a.pixels().zip(b.pixels()).filter(|(p, q)| (0..3).any(|i| p.0[i].abs_diff(q.0[i]) > 40)).count();
    off as f64 / f64::from(a.width() * a.height())
}

/// 뷰포트 밖까지 찍는 동안 크로미움은 보기 크기를 잠깐 1×1로 바꿨다 되돌린다. 창 크기로 배치하는 페이지(`responsive.html`: 스크립트로 맞춘 첫 화면 높이,
/// 가상 목록, `resize`마다 처음으로 돌아가는 슬라이드)는 동결하는 내내 `resize`·`visualViewport`·스크롤·크기·교차 관찰 콜백을 하나도 받지 않고,
/// 복사본은 동결 직전의 화면과 같다. `matchMedia`의 `change`는 붙잡을 수 없어(`freeze::quiet`) 세기만 하고, 그때 `matches`가 바뀌지 않았는지 본다.
async fn capture_is_invisible_to_a_page_that_lays_out_from_the_window_size(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let path = "responsive.html";
    // 탭 안에서 이동해 온 문서(링크를 누른 것처럼): 새 탭의 첫 문서는 앱의 스크립트보다 먼저 읽힌다(`freeze::quiet`)
    let id = e.open("plain.html").await;
    e.eval(&id, &format!("location.href = '{path}'")).await;
    ensure(wait_for(15_000, || async { e.poll_eval(&id, "location.pathname.endsWith('responsive.html') && document.readyState === 'complete'").await == true }).await, "the tab did not move to the page")?;
    sleep(500).await;
    e.eval(&id, "scrollTo({top:600,behavior:'instant'})").await;
    sleep(400).await;
    e.open("plain.html").await;
    sleep(300).await;
    let (_, before) = offset_png(&e, &id, 600).await?;
    e.eval(&id, "window.__reset()").await;
    // 교체 직전까지의 기록을 읽는다(교체하면 문서가 사라진다)
    e.ctl.inject_freeze_delay(800);
    let session = e.session(&id).await;
    let seen = Arc::new(std::sync::Mutex::new(Value::Null));
    let poll = {
        let (cdp, seen) = (e.cdp.clone(), seen.clone());
        tokio::spawn(async move {
            loop {
                if let Ok(r) = cdp.page(&session, "Runtime.evaluate", json!({ "expression": "location.pathname.endsWith('responsive.html') ? JSON.stringify(window.__ev) : null", "returnByValue": true })).await {
                    if let Some(v) = r.pointer("/result/value").and_then(Value::as_str).and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                        *seen.lock().unwrap() = v;
                    }
                }
                sleep(25).await;
            }
        })
    };
    let out = e.ctl.freeze_now(&id).await;
    poll.abort();
    e.ctl.inject_freeze_delay(0);
    let (copy, _) = copy_of(&out)?;
    let ev = seen.lock().unwrap().clone();
    let observed: Vec<String> = ev.as_object().into_iter().flatten().filter(|(k, _)| !matches!(k.as_str(), "mq")).map(|(k, v)| format!("{k}={v}")).collect();
    ensure(ev.is_object() && observed.is_empty(), format!("the page observed the capture: {ev}"))?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "document.readyState === 'complete' && !!document.querySelector('base[href], #p > img')").await == true }).await, "no displayed copy")?;
    sleep(500).await;
    let (at, after) = offset_png(&e, &shown, 600).await?;
    let d = png_diff(&before, &after);
    ensure(at == 600 && d < 0.005, format!("the copy at {at} differs from the screen at freeze by {:.2}% ({})", d * 100.0, row(path, &o, &e)))?;
    Ok(format!("no page callbacks during the freeze ({ev}); copy differs by {:.2}%; {}", d * 100.0, row(path, &o, &e)))
}

/// 뷰포트 밖까지 찍는 동안 보기 크기가 1×1이어도 문서는 지금 폭 그대로 배치된다(`freeze::quiet`): 앱보다 먼저 `resize` 처리기를 붙인 새 탭의 첫 문서가
/// 그 처리기에서 배치를 읽어도 1px 폭 글을 보지 않는다. 예전에는 긴 위키백과 글이 찍기마다 1px 폭으로 다시 배치돼 16초씩 걸렸고 동결이 `timeout: metrics`로 끝났다.
async fn long_pages_are_not_laid_out_one_pixel_wide_while_captured(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "long-text.html";
    let id = e.open(path).await;
    e.eval(&id, "scrollTo({top:3000,behavior:'instant'})").await;
    sleep(300).await;
    e.open("plain.html").await;
    e.eval(&id, "window.__widths.length = 0").await;
    e.ctl.inject_freeze_delay(800);
    let session = e.session(&id).await;
    let seen = Arc::new(std::sync::Mutex::new(Value::Null));
    let poll = {
        let (cdp, seen) = (e.cdp.clone(), seen.clone());
        tokio::spawn(async move {
            loop {
                if let Ok(r) = cdp.page(&session, "Runtime.evaluate", json!({ "expression": "location.pathname.endsWith('long-text.html') ? window.__widths : null", "returnByValue": true })).await {
                    if let Some(v) = r.pointer("/result/value").filter(|v| v.is_array()) {
                        *seen.lock().unwrap() = v.clone();
                    }
                }
                sleep(25).await;
            }
        })
    };
    let t0 = std::time::Instant::now();
    let out = e.ctl.freeze_now(&id).await;
    let took = t0.elapsed().as_millis();
    poll.abort();
    e.ctl.inject_freeze_delay(0);
    copy_of(&out)?;
    let widths = seen.lock().unwrap().clone();
    let narrow = widths.as_array().into_iter().flatten().any(|w| w[1].as_f64().unwrap_or(0.0) < 900.0);
    ensure(!narrow, format!("the article was laid out narrower than the window while captured: {widths} (freeze {took} ms)"))?;
    Ok(format!("widths seen by the page's resize handler: {widths}; freeze {took} ms"))
}

/// 숨긴 `path`를 동결하기 시작하고, 뷰포트 밖까지 찍는 동안의 조용한 상태(`freeze::quiet`: 문서 뿌리의 최소 크기)가 걸릴 때까지 기다린다.
async fn freeze_until_quiet(e: &Env, path: &str) -> Result<(String, tokio::task::JoinHandle<FreezeOutcome>), String> {
    let id = e.open(path).await;
    e.open("plain.html").await;
    let freezing = {
        let (ctl, id) = (e.ctl.clone(), id.clone());
        tokio::spawn(async move { ctl.freeze_now(&id).await })
    };
    let armed = wait_for(15_000, || async { e.poll_eval(&id, "getComputedStyle(document.documentElement).minWidth !== '0px'").await == true }).await;
    ensure(armed, "the capture never locked the root size")?;
    Ok((id, freezing))
}

/// 찍는 사이 사용자가 링크를 따라가 동결을 그만두고 나중에 뒤로 가기로 돌아와도(뒤로·앞으로 캐시에서 되살아난 문서), 그 문서는 찍을 때의 조용한 상태에 남아 있지 않다:
/// 문서 뿌리의 최소 크기가 풀려 있다. 예전에는 컨트롤러의 놓기가 그때의 새 문서로 가서, 캐시에 든 문서의 정리 타이머가 멈춘 채로 되살아났다.
async fn an_abandoned_capture_leaves_no_quiet_state_in_a_cached_document(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let (id, freezing) = freeze_until_quiet(&e, "long-text.html").await?;
    let t0 = Instant::now();
    e.eval(&id, "addEventListener('pageshow', (ev) => { window.__restored = ev.persisted; }); location.href = 'plain.html?next'").await;
    ensure(wait_for(15_000, || async { e.poll_eval(&id, "location.search === '?next' && document.readyState === 'complete'").await == true }).await, "the link was not followed")?;
    e.eval(&id, "history.back()").await;
    ensure(wait_for(15_000, || async { e.poll_eval(&id, "location.pathname.endsWith('long-text.html') && window.__restored !== undefined").await == true }).await, "the article did not come back")?;
    let back = t0.elapsed().as_millis();
    let got = e.eval(&id, "[window.__restored, getComputedStyle(document.documentElement).minWidth, getComputedStyle(document.documentElement).minHeight]").await;
    let out = freezing.await.map_err(err)?;
    ensure(got[0] == true, format!("not restored from the back/forward cache: {got}"))?;
    ensure(got[1] == "0px" && got[2] == "0px", format!("the restored document still has the capture's root size lock {back} ms after it was left: {got}"))?;
    Ok(format!("restored from the cache {back} ms after it was left, root min size {}, {}; {out:?}", got[1], got[2]))
}

/// 찍는 동안에도 페이지가 스스로 보내는 `resize`(차트를 다시 재게 하는 대시보드)는 페이지의 처리기에 간다: 붙잡는 것은 브라우저가 보내는 것뿐이다.
async fn the_capture_holds_back_only_the_browsers_resize_events(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let (id, freezing) = freeze_until_quiet(&e, "long-text.html").await?;
    let got = e.eval(&id, "(() => { let n = 0; const f = () => n++; addEventListener('resize', f); dispatchEvent(new Event('resize')); removeEventListener('resize', f); return [n, getComputedStyle(document.documentElement).minWidth !== '0px']; })()").await;
    let out = freezing.await.map_err(err)?;
    ensure(got[1] == true, format!("the capture was over before the page dispatched its resize: {got}"))?;
    ensure(got[0] == 1, format!("the page's own resize did not reach its handler while captured: {got}"))?;
    Ok(format!("the page's own resize reached its handler while captured ({got}); {out:?}"))
}

/// 탭 안에서 `path`로 이동한다(링크를 누른 것처럼): 새 탭의 첫 문서는 앱의 스크립트보다 먼저 읽혀 페이지의 `resize` 처리기가 앞선다(`freeze::quiet`).
async fn move_in_tab(e: &Env, id: &str, path: &str) -> Result<(), String> {
    e.eval(id, &format!("location.href = '{path}'")).await;
    let file = path.split('?').next().unwrap_or(path).to_string();
    let arrived = wait_for(15_000, || async { e.poll_eval(id, &format!("location.pathname.endsWith('{file}') && document.readyState === 'complete'")).await == true }).await;
    ensure(arrived, format!("the tab did not move to {path}"))
}

/// 동결하는 동안 25ms마다 `expr`(페이지 쪽 기록)을 읽어 마지막 값을 남긴다. 교체하면 문서가 사라지므로 그 전의 값이 남는다.
fn keep_reading(e: &Env, session: String, expr: &str) -> (Arc<std::sync::Mutex<Value>>, tokio::task::JoinHandle<()>) {
    let seen = Arc::new(std::sync::Mutex::new(Value::Null));
    let (cdp, out, expr) = (e.cdp.clone(), seen.clone(), expr.to_string());
    let task = tokio::spawn(async move {
        loop {
            if let Ok(r) = cdp.page(&session, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true })).await {
                if let Some(v) = r.pointer("/result/value").and_then(Value::as_str).and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                    *out.lock().unwrap() = v;
                }
            }
            sleep(25).await;
        }
    });
    (seen, task)
}

/// 찍기를 시작한 바로 뒤 페이지가 2초 넘게 바빠도(큰 대시보드를 다시 그린다) 뷰포트 밖까지 찍기 전에 조용한 상태(`freeze::quiet`)를 다시 건다:
/// 페이지는 브라우저가 보낸 `resize`를 하나도 받지 않고, 동결은 붙잡은 채로 끝나거나 이번에는 얼리지 않는다.
/// 예전에는 그사이 늘리기가 모두 늦게 돌아 임대가 지났고 지난 임대는 다시 걸리지 않아, 다음 타일이 바꾼 보기 크기가 페이지의 처리기에 갔다.
async fn a_page_busy_past_the_capture_lease_still_gets_no_capture_resize(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "quiet-busy.html";
    let id = e.open("plain.html").await;
    move_in_tab(&e, &id, path).await?;
    sleep(300).await;
    e.open("plain.html").await;
    e.eval(&id, "window.__busy(3000)").await;
    e.ctl.inject_freeze_delay(800);
    let (seen, poll) = keep_reading(&e, e.session(&id).await, &format!("location.pathname.endsWith('{path}') ? JSON.stringify([window.__trusted, window.__busyAt]) : null"));
    let out = e.ctl.freeze_now(&id).await;
    poll.abort();
    e.ctl.inject_freeze_delay(0);
    let got = seen.lock().unwrap().clone();
    let busy = got[1].as_array().map(|b| b[1].as_i64().unwrap_or(0) - b[0].as_i64().unwrap_or(0)).unwrap_or(0);
    ensure(busy >= 2500, format!("the page was not busy past the lease while captured: {got}; {out:?}"))?;
    ensure(got[0] == json!([]), format!("the page got the browser's resize events while captured: {got}; {out:?}"))?;
    let outcome = format!("{out:?}");
    ensure(copy_of(&out).is_ok() || outcome == "Skipped(Working)", format!("unexpected outcome: {outcome}"))?;
    Ok(format!("busy {busy} ms right after the capture started; trusted resizes {}; {outcome}", got[0]))
}

/// 뷰포트 밖까지 찍는 중에 사용자가 탭으로 돌아와도 페이지는 그 찍기의 `resize`를 받지 않는다: 문서는 컨트롤러가 놓을 때까지 붙잡고(`freeze::quiet`),
/// 컨트롤러는 다음 찍기 앞에서 사용자가 온 것을 보고 그만둔 뒤, 보낸 찍기가 끝나 크로미움이 보기 크기를 되돌린 다음에 놓는다.
/// 예전에는 탭이 보이게 되는 순간 문서가 스스로 풀어, 한창이던 찍기의 `resize`가 막 돌아온 사용자 앞에서 페이지의 처리기에 갔다(슬라이드가 처음으로, 차트가 확대를 처음으로).
async fn a_tab_shown_mid_shot_gets_no_capture_resize(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| { s.hybrid_copy = false; s.tile_h = 64; }).await;
    let path = "quiet-shown.html";
    let id = e.open("plain.html").await;
    move_in_tab(&e, &id, path).await?;
    sleep(300).await;
    e.open("plain.html").await;
    let session = e.session(&id).await;
    let mut ev = e.cdp.subscribe();
    e.cdp.page(&session, "Runtime.enable", json!({})).await.map_err(err)?;
    e.cdp.page(&session, "Runtime.addBinding", json!({ "name": "__inflight" })).await.map_err(err)?;
    e.eval(&id, "window.__hold(500)").await;
    let (seen, poll) = keep_reading(&e, session.clone(), &format!("location.pathname.endsWith('{path}') ? JSON.stringify([window.__resizes, window.__shownAt, window.__blocked]) : null"));
    let mut freeze = Box::pin(e.ctl.freeze_now(&id));
    let inflight = async {
        loop {
            match ev.recv().await {
                Ok(m) if m.method == "Runtime.bindingCalled" && m.session.as_deref() == Some(session.as_str()) => return true,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return false,
            }
        }
    };
    tokio::select! {
        out = &mut freeze => {
            poll.abort();
            return Err(format!("the freeze ended before its second beyond-viewport shot: {out:?}"));
        }
        ok = inflight => ensure(ok, "the event stream closed")?,
    }
    // 페이지가 그 찍기 한가운데에서 바쁜 동안 탭을 앞으로 보낸다
    let show = {
        let (cdp, id) = (e.cdp.clone(), id.clone());
        tokio::spawn(async move { cdp.browser("Target.activateTarget", json!({ "targetId": id })).await })
    };
    let out = freeze.await;
    show.await.map_err(err)?.map_err(err)?;
    // 놓은 뒤 페이지가 받을 것(되돌린 보기 크기의 resize)까지
    sleep(1500).await;
    poll.abort();
    let got = seen.lock().unwrap().clone();
    ensure(got[2] == true && got[1].is_array(), format!("the tab was not shown while a shot was in flight: {got}; {out:?}"))?;
    ensure(got[0] == json!([]), format!("the page handled the capture's resize after the user came back: {got}; {out:?}"))?;
    Ok(format!("shown mid-shot at {}; resizes the page handled {}; {out:?}", got[1], got[0]))
}

/// 찍는 높이(`max_page_h`)보다 긴 페이지가 그 아래에서 계속 자라도(돌고 있는 빌드의 기록, 대화) 찍는 부분이 그대로면 얼린다.
/// 예전에는 문서 전체 높이를 견주어 판마다 달랐고, 두 판 모두 바뀌었다며 끝내 얼리지 않았다(`Skipped(Working)`).
async fn a_page_growing_below_the_captured_height_still_freezes(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| { s.hybrid_copy = false; s.max_page_h = 3000; }).await;
    let id = e.open("growing-tail.html").await;
    e.open("plain.html").await;
    let h0 = e.eval(&id, "document.documentElement.scrollHeight").await;
    sleep(300).await;
    let h1 = e.eval(&id, "document.documentElement.scrollHeight").await;
    ensure(h1.as_i64() > h0.as_i64() && h0.as_i64() > Some(3000), format!("the hidden page did not keep growing below the captured height: {h0} -> {h1}"))?;
    let out = e.ctl.freeze_now(&id).await;
    copy_of(&out)?;
    Ok(format!("grew {h0} -> {h1} px while hidden; {out:?}"))
}

/// 찍는 사이 늦게 뜬 띠가 내용을 밀면 그 판을 처음부터 다시 찍는다: 그림 복사본의 글 자리(선택·찾기에 쓰는 글 레이어)는 타일과 같은 때의 것이라 띠만큼 내려가 있다.
/// 예전에는 타일만 다시 찍어 글 레이어가 띠가 뜨기 전 자리에 남았다(그림 위의 글 선택과 링크 자리가 띠의 높이만큼 어긋났다).
async fn a_page_that_moves_while_captured_is_captured_again_from_one_moment(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "long-text.html";
    let (id, freezing) = freeze_until_quiet(&e, path).await?;
    sleep(800).await;
    let moved = e.eval(&id, "(() => { const p = document.querySelectorAll('p')[5], y = () => Math.round(p.getBoundingClientRect().top + scrollY); const y0 = y(); const b = document.createElement('div'); b.style.cssText = 'height:150px;background:#d00'; document.body.prepend(b); return [y0, y()]; })()").await;
    let out = freezing.await.map_err(err)?;
    let (copy, _) = copy_of(&out)?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('#p > img') && document.readyState === 'complete'").await == true }).await, "no displayed image copy")?;
    let at = e.eval(&shown, "(() => { const s = [...document.querySelectorAll('span')].find((s) => s.textContent.startsWith('5 ')); return s ? Math.round(parseFloat(s.style.top)) : null; })()").await;
    ensure(at.as_i64().is_some_and(|t| (t - moved[1].as_i64().unwrap_or(-1)).abs() <= 2), format!("the copy's text for paragraph 5 sits at {at}, the page (banner in the tiles) had it at {} (before the banner {})", moved[1], moved[0]))?;
    Ok(format!("paragraph 5 moved {} -> {} while captured; the copy's text sits at {at}", moved[0], moved[1]))
}

/// 찍는 동안 문서 뿌리에 잠깐 붙인 최소 크기(`freeze::quiet`)는 HTML 복사본에 들지 않는다: 들면 복사본은 동결 때의 창 크기보다 좁혀도 다시 배치되지 않고 가로로 넘친다.
async fn the_capture_size_lock_stays_out_of_the_html_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let path = "docs.html";
    let (_, out) = e.freeze(path, 0).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, format!("not accepted: {}", row(path, &o, &e)))?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "document.readyState === 'complete' && !!document.querySelector('.codebox')").await == true }).await, "no displayed HTML copy")?;
    let got = e.eval(&shown, "[getComputedStyle(document.documentElement).minWidth, getComputedStyle(document.documentElement).minHeight]").await;
    ensure(got == json!(["0px", "0px"]), format!("the copy's root keeps a minimum size: {got}"))?;
    Ok(format!("root min size {got}"))
}

/// 사용자가 보던 화면(마지막 활성 화면)을 찍은 뒤 뒤에서 뷰포트 안의 상자가 커져 그 아래가 밀렸으면, 그 그림을 복사본의 뷰포트 그림으로 쓰지 않는다:
/// 그 뒤에 찍은 타일과 뷰포트 가장자리에서 어긋난다(예전: 네이버 뉴스의 넘어가는 소식 상자 아래가 20px 남짓 밀린 채 겹쳐 보였다). 복사본은 동결 때의 페이지와 같다.
async fn a_stale_viewport_shot_does_not_tear_the_image_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "edge-shift.html";
    let id = e.open(path).await;
    offset_png(&e, &id, 600).await?;
    e.ctl.refresh_overlay(&id).await.map_err(err)?;
    e.open("plain.html").await;
    sleep(600).await;
    ensure(e.eval(&id, "document.getElementById('card').offsetHeight").await == json!(100), "the card did not grow in the background")?;
    let (_, live) = offset_png(&e, &id, 900).await?;
    offset_png(&e, &id, 600).await?;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('#p > img') && document.readyState === 'complete' && [...document.images].every((i) => i.complete)").await == true }).await, "no displayed image copy")?;
    sleep(300).await;
    let (at, after) = offset_png(&e, &shown, 900).await?;
    let d = png_diff(&live, &after);
    ensure(at == 900 && d < 0.005, format!("the copy at {at} differs from the page at freeze by {:.2}%", d * 100.0))?;
    Ok(format!("copy at {at} differs by {:.2}%", d * 100.0))
}

/// 표 머리 칸(`th { position: sticky }`)은 표 안에서 붙어 있다: 칸이 든 줄(`tr`)이 아니라 표가 끝날 때까지. 그림 복사본은 동결 때 붙어 있던 머리 칸을
/// 동결 자리에서 그대로 보이고(화면이 동결 직전과 같다), 표 안으로 더 내려도 머리 칸이 붙은 자리(44px)에 남는다. 예전에는 머리 칸이 타일에서 가려진 채
/// 그 줄의 높이만큼만 붙을 수 있어 머리 칸이 사라졌다.
async fn sticky_table_headers_stay_on_an_image_copy(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let path = "sticky-table.html";
    let id = e.open(path).await;
    let (_, before) = offset_png(&e, &id, 1400).await?;
    e.open("plain.html").await;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('#p > img') && document.readyState === 'complete' && [...document.images].every((i) => i.complete)").await == true }).await, "no displayed image copy")?;
    sleep(300).await;
    let (at, after) = offset_png(&e, &shown, 1400).await?;
    let d = png_diff(&before, &after);
    ensure(at == 1400 && d < 0.005, format!("the copy at {at} differs from the screen at freeze by {:.2}%", d * 100.0))?;
    let (at2, lower) = offset_png(&e, &shown, 2000).await?;
    let img = image::load_from_memory(&lower).map_err(err)?.to_rgb8();
    let p = img.get_pixel(60, 60).0;
    ensure(p[0] > 230 && p[1] > 200 && p[2] < 110, format!("the header cell left its stuck place at {at2}: pixel {p:?}"))?;
    Ok(format!("copy at freeze differs by {:.2}%; header cell still stuck at {at2}", d * 100.0))
}

/// Compare the displayed document, including below the verifier's capped full-page reference.
async fn long_html_copy_keeps_fixed_sticky_and_body_content(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let path = "long-fixed.html";
    let id = e.open(path).await;
    let probe = "[scrollY, document.elementFromPoint(30, 23)?.closest('a')?.hash, document.querySelector('nav').getBoundingClientRect().top, document.elementFromPoint(300, innerHeight / 2)?.id, document.elementFromPoint(30, innerHeight - 25)?.closest('a')?.hash]";
    let offsets = [0, 3500, 100_000];
    let mut live = Vec::new();
    for y in offsets {
        live.push(e.eval(&id, &format!("scrollTo(0,{y}); {probe}")).await);
    }
    ensure(live[2][0].as_i64().unwrap_or(0) > 4000 && live[2][3] == "last" && live[2][1] == "#top" && live[2][4] == "#bottom", format!("bad live reference: {live:?}"))?;
    e.eval(&id, "scrollTo(0,3500)").await;
    e.open("plain.html").await;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, row(path, &o, &e))?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('base[href]') && document.readyState === 'complete'").await == true }).await, "no displayed HTML copy")?;
    // A real wheel precedes the measurements: the site's own .g is not a missing image tile.
    let session = e.session(&shown).await;
    e.cdp.page(&session, "Input.dispatchMouseEvent", json!({"type":"mouseWheel", "x":300,"y":300,"deltaX":0,"deltaY":120})).await.map_err(err)?;
    sleep(500).await;
    for (i, y) in offsets.into_iter().enumerate() {
        let got = e.eval(&shown, &format!("scrollTo(0,{y}); {probe}")).await;
        ensure(got == live[i] && e.eval(&shown, "!!document.querySelector('base[href]')").await == true, format!("offset {y}: live {}, displayed {got}", live[i]))?;
    }
    Ok(format!("live and HTML agree at {live:?}"))
}

/// Measure the actual viewport rather than the complete-page clip used by the verifier.
async fn offset_png(e: &Env, id: &str, y: i64) -> Result<(i64, Vec<u8>), String> {
    let mut at = -1;
    for _ in 0..4 {
        e.eval(id, &format!("scrollTo({{top:{y},behavior:'instant'}})")).await;
        sleep(350).await;
        at = e.eval(id, "Math.round(scrollY)").await.as_i64().ok_or("no scroll offset")?;
        if (at - y).abs() <= 1 { break; }
    }
    let session = e.session(id).await;
    let shot = e.cdp.page(&session, "Page.captureScreenshot", json!({"format":"png"})).await.map_err(err)?;
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, shot["data"].as_str().ok_or("no viewport screenshot")?).map_err(err)?;
    Ok((at, png))
}

/// 복사본의 보이는 글에 든 표지(`OK-…`: 살아 있는 페이지에 보이는 글, `LEAK-…`: 살아 있는 페이지가 숨긴 글).
const MARKERS: &str = "[...new Set(document.body.innerText.match(/(OK|LEAK)-[a-z-]+/g) || [])].sort().join(' ')";
const FIDELITY_OK: [&str; 15] = [
    "OK-adopted", "OK-aria", "OK-cssom-mod", "OK-custom-attr", "OK-defined", "OK-font-css", "OK-hash-link", "OK-inline", "OK-insertrule", "OK-js-link", "OK-link-ins",
    "OK-slotted", "OK-sprite", "OK-state-attr", "OK-undefined-hidden",
];

/// 표지 목록(`MARKERS`)에 `OK-…`가 모두 있고 `LEAK-…`가 하나도 없는가. 이미지 복사본의 글 레이어에는 `innerText`가 보지 않는 그림자 루트 안의 글(`OK-shadow`)도 있다.
fn markers_match(got: &Value) -> bool {
    let got: Vec<&str> = got.as_str().unwrap_or("").split(' ').collect();
    FIDELITY_OK.iter().all(|m| got.contains(m)) && !got.iter().any(|m| m.starts_with("LEAK-"))
}

/// 두 복사본 모두 살아 있는 페이지가 보이는 글만 보인다(`fidelity.html`: 그림자 루트, 사이트가 지어 쓴 속성, `:defined`, CSS 객체 모델로 넣거나 고친 규칙(`<style>`·링크 시트·
/// adoptedStyleSheets), 인라인 스타일, `javascript:` 링크, 바깥 SVG 아이콘 모음, 같은 출처 웹 글꼴). 내용은 기준 화면 아래(4000px 밖)에 있어 그림 비교는 보지 못한다.
/// HTML 복사본: 통과하고, `OK-…`가 모두 있고 `LEAK-…`가 없다. `javascript:` 링크는 살아 있는 페이지와 같은 링크 색이고 아이콘 모음의 아이콘이 그려진다.
/// 이미지 복사본(고정 머리글이 조각(pin)으로 갈린다): 글 레이어에 `OK-…`가 모두 있고 `LEAK-…`가 없으며, 복사본 자신의 CSS 글이 글자로 그려지지 않는다.
async fn copies_show_only_what_the_live_page_shows(fx: &Arc<Fixtures>) -> Res {
    let path = "fidelity.html";
    let e = Env::new(fx, |_| {}).await;
    let id = e.open(path).await;
    let live = e.eval(&id, MARKERS).await;
    ensure(markers_match(&live), format!("fixture: live markers {live}"))?;
    let live_link = e.eval(&id, "getComputedStyle(document.getElementById('jsl')).color").await;
    e.open("plain.html").await;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, row(path, &o, &e))?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('base[href]') && document.readyState === 'complete'").await == true }).await, "no displayed HTML copy")?;
    sleep(300).await;
    let got = e.eval(&shown, MARKERS).await;
    ensure(markers_match(&got), format!("HTML copy markers: {got}"))?;
    let link = e.eval(&shown, "[getComputedStyle(document.getElementById('jsl')).color, document.getElementById('jsl').getAttribute('href')].join(' ')").await;
    ensure(link == json!(format!("{} #", live_link.as_str().unwrap_or(""))), format!("javascript: link in the HTML copy: {link}, live colour {live_link}"))?;
    let sprite = e.eval(&shown, "document.querySelector('#spr use').getBBox().width").await;
    ensure(sprite.as_f64().unwrap_or(0.0) > 0.0, format!("the sprite icon is not drawn in the HTML copy: {sprite}"))?;
    let html_row = row(path, &o, &e);
    drop(e);

    let e = Env::new(fx, |s| s.hybrid_copy = false).await;
    let (_, out) = e.freeze(path, 0).await;
    let (copy, _) = copy_of(&out)?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('#p > img') && document.readyState === 'complete'").await == true }).await, "no displayed image copy")?;
    ensure(e.eval(&shown, "document.querySelectorAll('.pin').length").await.as_u64().unwrap_or(0) > 0, "fixture: the fixed header is not a pin")?;
    let got = e.eval(&shown, MARKERS).await;
    ensure(markers_match(&got), format!("image copy markers: {got}"))?;
    let css = e.eval(&shown, "document.body.innerText.includes('{')").await;
    ensure(css == json!(false), "the image copy draws CSS text")?;
    Ok(format!("{html_row}; image copy text layer matches"))
}

/// 복사본이 살아 있는 페이지와 다르게 보일 수밖에 없으면 HTML 복사본을 만들지 않는다(이미지 복사본으로 남는다). 모두 기준 화면 아래라 그림 비교는 보지 못하는 것이다:
/// 닫힌 그림자 루트(안을 읽지 못하고 숨은 바깥 자식이 보인다), 스크립트로 불러온 웹 글꼴(`FontFace`: 복사본에 출처가 없다), 사용자 정의 상태(`:state()`)로 숨긴 글,
/// 기준 화면 밖의 프레임과 `blob:` 그림(빈 상자가 된다).
async fn html_copies_fall_back_when_they_cannot_look_like_the_live_page(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut rows = Vec::new();
    for (case, want) in [("closed", "closed_shadow"), ("closedself", "closed_shadow"), ("closednone", "closed_shadow"), ("jsfont", "font_missing"), ("jsfontcontents", "font_missing"), ("state", "hidden_text_shown"), ("frame", "blank_box"), ("blob", "blank_box")] {
        let path = format!("fidelity-cases.html?case={case}");
        let (_, out) = e.freeze(&path, 0).await;
        let (copy, _) = copy_of(&out)?;
        let o = e.wait_outcome(&copy, 40_000).await?;
        let reason = o.reason.clone().unwrap_or_default();
        ensure(!o.accepted && reason.starts_with(want), format!("{case}: want {want}, got {}", row(case, &o, &e)))?;
        rows.push(format!("{case}: {reason}"));
    }
    Ok(rows.join(", "))
}

/// 복사본과 살아 있는 페이지의 차이가 사용자에게 보이지 않으면 HTML 복사본을 그대로 쓴다: 불투명도 0인 상자 안의 닫힌 그림자 루트(`closed_shadow`),
/// 숨기거나 문서 밖으로 밀어낸 글만 쓰는 스크립트 글꼴(`font_missing`), 아무것도 그리지 않은 빈 프레임(`blank_box`). 예전에는 셋 다 이미지 복사본으로 남았다.
async fn html_copies_are_kept_when_the_difference_cannot_be_seen(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let mut rows = Vec::new();
    for case in ["closedhidden", "fonthidden", "frameblank"] {
        let path = format!("fidelity-cases.html?case={case}");
        let (_, out) = e.freeze(&path, 0).await;
        let (copy, _) = copy_of(&out)?;
        let o = e.wait_outcome(&copy, 40_000).await?;
        ensure(o.accepted, format!("{case}: {}", row(case, &o, &e)))?;
        rows.push(format!("{case}: accepted"));
    }
    Ok(rows.join(", "))
}

/// 기준 화면 밖의 프레임이 바탕과 같은 한 가지 색으로만 보였으면(프레임 요소의 바탕은 회색이지만 그 안의 문서가 흰색으로 칠한다) 복사본의 빈 상자도 그 자리를 같게 보인다.
/// 예전에는 빈 상자가 프레임 요소의 회색 바탕을 그대로 가져, 받아들인 복사본에 살아 있는 페이지에 없던 회색 상자가 보였다.
async fn an_empty_frame_box_looks_like_the_live_frame(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let path = "fidelity-cases.html?case=framefill";
    let id = e.open(path).await;
    let y = e.eval(&id, "Math.round(document.querySelector('iframe').getBoundingClientRect().top + scrollY - 100)").await.as_i64().ok_or("no frame")?;
    let (y, live) = offset_png(&e, &id, y).await?;
    offset_png(&e, &id, 0).await?;
    e.open("plain.html").await;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, format!("not accepted: {}", row(path, &o, &e)))?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "document.readyState === 'complete' && !!document.querySelector('tr-box')").await == true }).await, "no displayed HTML copy")?;
    let (at, got) = offset_png(&e, &shown, y).await?;
    let d = png_diff(&live, &got);
    ensure(at == y && d < 0.005, format!("the copy at {at} differs from the live page around the frame by {:.2}%", d * 100.0))?;
    Ok(format!("copy around the frame differs by {:.2}%; {}", d * 100.0, row(path, &o, &e)))
}

/// 페이지가 스타일시트의 규칙 하나를 스크립트로 고쳤으면 복사본은 그 고침을 따르면서(숨긴 글이 보이지 않는다) 고치지 않은 규칙은 쓴 그대로 둔다:
/// `var()`로 쓴 약식 속성을 일부 덮어쓴 규칙(`margin: var(--m); margin-top: 0`)을 브라우저가 다시 쓰면 나머지 여백이 빈 값이 된다. 예전에는 고친 시트를 통째로 다시 쓴 글로 바꿔 여백을 잃었다.
async fn an_edited_stylesheet_keeps_its_other_rules_as_written(fx: &Arc<Fixtures>) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let path = "sheet-edit.html";
    let id = e.open(path).await;
    let probe = "[getComputedStyle(document.getElementById('v')).marginLeft, document.body.innerText.includes('LEAK')]";
    let live = e.eval(&id, probe).await;
    e.open("plain.html").await;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, format!("not accepted: {}", row(path, &o, &e)))?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "document.readyState === 'complete' && !!document.getElementById('v')").await == true }).await, "no displayed HTML copy")?;
    let got = e.eval(&shown, probe).await;
    ensure(live == json!(["40px", false]) && got == live, format!("live {live}, copy {got}"))?;
    Ok(format!("copy {got}; {}", row(path, &o, &e)))
}

/// 페이지가 스타일시트의 `@import` 바로 뒤에 규칙을 넣었으면 복사본도 그 규칙을 가져온 시트 뒤에 둔다: 같은 선택자의 가져온 기본값을 차례로 이긴다.
/// 예전에는 넣은 규칙이 `@import`보다 앞에 쓰여, 그 자리에 풀어 넣은 가져온 시트의 기본값이 이겨 기준 화면 밖의 글이 다른 색으로 받아들여졌다.
async fn a_rule_inserted_after_an_import_keeps_its_place_in_the_copy(fx: &Arc<Fixtures>) -> Res {
    copy_keeps_the_live_colour(fx, "import-edit.html", "rgb(0, 128, 0)").await
}

/// 같은 시트를 인쇄용과 화면용으로 두 번 가져오는 스타일시트에서 스크립트가 인쇄용 `@import`만 지우면, 복사본에도 화면용이 남는다.
/// 예전에는 `@import`를 주소로만 짝지어 남은 화면용 규칙이 원본 글의 첫 `@import`(인쇄용)와 짝이 되어, 복사본에서 화면의 기본값이 빠졌다.
async fn an_import_kept_for_one_medium_stays_for_that_medium_in_the_copy(fx: &Arc<Fixtures>) -> Res {
    copy_keeps_the_live_colour(fx, "import-media.html", "rgb(0, 0, 255)").await
}

/// 기준 화면 아래 글(`#v`)의 색이 살아 있는 페이지에서 `want`이고, 받아들인 HTML 복사본에서도 같은가.
async fn copy_keeps_the_live_colour(fx: &Arc<Fixtures>, path: &str, want: &str) -> Res {
    let e = Env::new(fx, |_| {}).await;
    let id = e.open(path).await;
    let probe = "getComputedStyle(document.getElementById('v')).color";
    let live = e.eval(&id, probe).await;
    e.open("plain.html").await;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, format!("not accepted: {}", row(path, &o, &e)))?;
    let shown = e.ctl.open(&e.frozen_url(&copy, path), false).await.map_err(err)?;
    ensure(wait_for(15_000, || async { e.poll_eval(&shown, "document.readyState === 'complete' && !!document.getElementById('v')").await == true }).await, "no displayed HTML copy")?;
    let got = e.eval(&shown, probe).await;
    ensure(live == json!(want) && got == live, format!("live {live}, copy {got}"))?;
    Ok(format!("copy {got}; {}", row(path, &o, &e)))
}

/// 보이는 글(`innerText`)의 낱말들.
const WORDS: &str = "document.body.innerText.split(/\\s+/).filter(Boolean)";

/// (복사본에만 있는 낱말 수, 살아 있는 페이지에만 있는 낱말 수). 같은 낱말이 여러 번이면 그 수까지 견준다.
fn word_diff(live: &Value, copy: &Value) -> (usize, usize) {
    let mut left: std::collections::HashMap<&str, i64> = std::collections::HashMap::new();
    for w in live.as_array().into_iter().flatten().filter_map(Value::as_str) {
        *left.entry(w).or_default() += 1;
    }
    let mut extra = 0;
    for w in copy.as_array().into_iter().flatten().filter_map(Value::as_str) {
        match left.get_mut(w) {
            Some(n) if *n > 0 => *n -= 1,
            _ => extra += 1,
        }
    }
    (extra, left.values().map(|n| (*n).max(0) as usize).sum())
}

/// 실제 공개 사이트(해커 뉴스 첫 화면·위키백과 문서·MDN 문서)의 판정과 이유를 사이트마다 `TR_REAL_RUNS`번(기본 3) 잰다. `TR_REAL_SITES=1`일 때만 돈다(인터넷이 필요하다).
/// 창 없는 Chrome이라 스크롤바 자리 같은 화면 환경은 앱(CEF)과 다를 수 있다: 거절 이유가 정제기·재료의 문제인지 보는 용도이고 합격 여부는 검사하지 않는다.
async fn real_sites_verdicts(fx: &Arc<Fixtures>) -> Res {
    if std::env::var("TR_REAL_SITES").is_err() {
        return Ok("skipped (set TR_REAL_SITES=1)".into());
    }
    let runs: usize = std::env::var("TR_REAL_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    // `TR_REAL_URLS`: 쉼표로 나눈 주소들을 기본 사이트 대신 잰다(사용자가 본 사이트의 판정 이유를 재현하는 용도)
    let extra = std::env::var("TR_REAL_URLS").unwrap_or_default();
    let mut sites: Vec<(String, String)> = extra.split(',').filter(|u| !u.trim().is_empty()).enumerate().map(|(i, u)| (format!("url{i}"), u.trim().to_string())).collect();
    if sites.is_empty() {
        sites = [("hn", "https://news.ycombinator.com/"), ("wiki", "https://en.wikipedia.org/wiki/Rust_%28programming_language%29"), ("mdn", "https://developer.mozilla.org/en-US/docs/Web/CSS")]
            .iter()
            .map(|(n, u)| (n.to_string(), u.to_string()))
            .collect();
    }
    let only = std::env::var("TR_REAL_ONLY").unwrap_or_default();
    let mut rows = Vec::new();
    for (name, url) in &sites {
        let (name, url) = (name.as_str(), url.as_str());
        if !only.is_empty() && only != name {
            continue;
        }
        for i in 0..runs {
            let fetch = std::env::var("TR_REAL_FETCH").is_ok();
            let e = Env::new(fx, |s| s.hybrid_fetch_resources = fetch).await;
            let id = e.ctl.open(url, false).await.map_err(err)?;
            wait_for(30_000, || async { e.tab_ready(&id) && e.poll_eval(&id, "document.readyState").await == json!("complete") }).await;
            sleep(2500).await;
            // `TR_REAL_EVAL`: 살아 있는 탭에서 식을 하나 풀어 결과를 적는다(어긋난 곳의 배치를 재는 용도)
            if let Ok(js) = std::env::var("TR_REAL_EVAL") {
                rows.push(format!("{name}#{i} eval: {}", e.eval(&id, &js).await));
            }
            let mut refs = Vec::new();
            if std::env::var_os("TR_REAL_OFFSETS").is_some() {
                let end = e.eval(&id, "document.scrollingElement.scrollHeight-innerHeight").await.as_i64().ok_or("no live height")?.max(0);
                for y in [0, end / 2, end] { refs.push(offset_png(&e, &id, y).await?); }
                e.eval(&id, &format!("scrollTo({{top:{},behavior:'instant'}})", end / 2)).await;
                sleep(350).await;
            }
            // 동결 직전 살아 있는 페이지의 보이는 글(낱말): 복사본의 보이는 글과 견준다
            let live_words = e.eval(&id, WORDS).await;
            e.open("plain.html").await;
            let out = e.ctl.freeze_now(&id).await;
            let Ok((copy, _)) = copy_of(&out) else {
                rows.push(format!("{name}#{i}: {out:?}"));
                continue;
            };
            match e.wait_outcome(&copy, 60_000).await {
                Ok(o) => {
                    rows.push(format!("{} {:?}", row(&format!("{name}#{i}"), &o, &e), e.ctl.hybrid_manifest(&copy).map(|m| m.counts)));
                    if !refs.is_empty() {
                        use tabripple_core::hybrid::compare::{compare, Space};
                        for html in [false, true].into_iter().filter(|h| !h || o.accepted) {
                            e.ctl.site().set_display(html);
                            let u = tabripple_core::frozen_url::build(FETCH_BASE, &copy, url);
                            let shown = e.ctl.open(&u, false).await.map_err(err)?;
                            let selector = if html { "base[href]" } else { "#p > img" };
                            let ready = format!("document.readyState === 'complete' && !!document.querySelector('{selector}')");
                            ensure(wait_for(15_000, || async { e.poll_eval(&shown, &ready).await == true }).await, "copy did not load")?;
                            let (extra, missing) = word_diff(&live_words, &e.eval(&shown, WORDS).await);
                            let css = e.eval(&shown, "document.body.innerText.includes('#p{')").await == json!(true);
                            rows.push(format!("{name}#{i} {} text: {extra} extra words, {missing} missing words{}", if html { "HTML" } else { "image" }, if css { ", draws its own CSS" } else { "" }));
                            let mut obs = Vec::new();
                            for (y, reference) in &refs {
                                let (got_y, png) = offset_png(&e, &shown, *y).await?;
                                if let Some(dir) = std::env::var_os("TR_HYBRID_DUMP") {
                                    let dir = PathBuf::from(dir);
                                    let kind = if html { "html" } else { "image" };
                                    std::fs::write(dir.join(format!("{name}-{i}-{y}-live.png")), reference).map_err(err)?;
                                    std::fs::write(dir.join(format!("{name}-{i}-{y}-{kind}.png")), &png).map_err(err)?;
                                    if !html {
                                        let boxes = e.eval(&shown, "[...document.querySelectorAll('.pin')].map(p=>{ const r=p.getBoundingClientRect();return [r.x,r.y,r.width,r.height,p.querySelector('img').naturalWidth]; })").await;
                                        rows.push(format!("{name} y={got_y} pin boxes {boxes}"));
                                    }
                                }
                                if (got_y - *y).abs() > 1 {
                                    obs.push(format!("{y}->{got_y}:unreachable"));
                                    continue;
                                }
                                let sim = compare(reference, &png, Space::Srgb, Space::Srgb, &false.into()).map_err(|v| format!("{v:?}"))?;
                                obs.push(format!("{y}->{got_y}:{:.4}", sim.ssim));
                            }
                            rows.push(format!("{name}#{i} {} requested->actual:SSIM {}", if html { "HTML" } else { "image" }, obs.join(", ")));
                        }
                        if std::env::var_os("TR_REAL_WHEEL_BOTTOM").is_some() {
                            let (end, _) = refs.last().unwrap();
                            e.ctl.site().set_display(false);
                            e.ctl.activate(&id).await.map_err(err)?;
                            let sess = e.session(&id).await;
                            e.cdp.page(&sess, "Page.reload", json!({})).await.map_err(err)?;
                            ensure(wait_for(15_000, || async { e.poll_eval(&id, "document.readyState==='complete' && !!document.querySelector('#p[data-cap]')").await == true }).await, "no capped image in original tab")?;
                            let before = e.eval(&id, &format!("scrollTo({{top:{},behavior:'instant'}});scrollY", end-100)).await;
                            ensure(before == json!(end-100), format!("could not reach pre-wheel offset: {before}"))?;
                            e.cdp.page(&sess,"Input.dispatchMouseEvent",json!({"type":"mouseWheel","x":600,"y":400,"deltaX":0,"deltaY":160})).await.map_err(err)?;
                            let check = format!("location.href==={} && document.readyState==='complete' && Math.abs(scrollY-{})<=2 && document.scrollingElement.scrollHeight-innerHeight-scrollY<=2", json!(url), end);
                            ensure(wait_for(25_000, || async { e.poll_eval(&id,&check).await == true }).await, format!("trusted wheel did not revive at live bottom {end}"))?;
                            rows.push(format!("{name} wheel from {before} revived live bottom {}",e.eval(&id,"scrollY").await));
                        }
                    }
                },
                Err(m) => rows.push(format!("{name}#{i}: {m}")),
            }
        }
    }
    Ok(rows.join(" | "))
}

/// 동결 화면 문서에서 타일 배치를 읽는다: (문서 너비, [(타일 번호, 위 y, 높이)]) (CSS px).
fn tiles_of(html: &str) -> (f64, Vec<(usize, f64, f64)>) {
    let px = |s: &str, key: &str| s.split(key).nth(1).and_then(|r| r.split("px").next()).and_then(|v| v.trim().parse::<f64>().ok());
    let page_w = px(html, "id=\"p\" style=\"width:").unwrap_or(0.0);
    let mut tiles = Vec::new();
    for chunk in html.split("<img ").skip(1) {
        let Some(src) = chunk.split("src=\"").nth(1).and_then(|r| r.split('"').next()) else { continue };
        let Some(n) = src.rsplit('/').next().and_then(|n| n.strip_prefix('t')).and_then(|n| n.parse::<usize>().ok()) else { continue };
        let style = chunk.split("style=\"").nth(1).unwrap_or("");
        if let (Some(y), Some(h)) = (px(style, "top:"), px(style, "height:")) {
            tiles.push((n, y, h));
        }
    }
    (page_w, tiles)
}

/// 이미지 복사본의 타일은 살아 있던 화면과 같은 배율·같은 자리다: 문서 여러 곳의 붉은 표지(`admin.html`의 `.mk`)가 타일 이미지의 같은 자리에 같은 크기로 있다.
/// 브라우저 쪽 확대(Cmd +/-)를 켠 탭도 같다(예전에는 `clip`이 확대 배율이 곱해진 화면 단위로 읽혀, 확대한 탭의 타일이 다른 크기·자리로 찍혔다).
/// 관리자 화면처럼 고정 사이드바·고정 상단 줄·가로로 넓은 표가 있는 문서에서 고정 요소가 타일마다 되풀이되지도 않는다.
async fn image_tiles_match_the_layout_the_user_saw_at_any_browser_zoom(fx: &Arc<Fixtures>) -> Res {
    let mut rows = Vec::new();
    let retina: &[&str] = &["--force-device-scale-factor=2"];
    for (name, level, flags) in [("zoom 1.0", None, &[][..]), ("zoom 1.44", Some(2.0), &[][..]), ("zoom 0.83", Some(-1.0), &[][..]), ("2x zoom 1.2", Some(1.0), retina)] {
        let zoom: Vec<(&str, f64)> = level.map(|l| ("127.0.0.1", l)).into_iter().collect();
        let e = Env::zoomed(fx, &zoom, flags, |s| s.hybrid_copy = false).await;
        let id = e.open("admin.html").await;
        let marks = e.eval(&id, "JSON.stringify([...document.querySelectorAll('.mk')].map(m => { const r = m.getBoundingClientRect(); return [r.left + scrollX, r.top + scrollY, r.width, r.height]; }))").await;
        let marks: Vec<[f64; 4]> = serde_json::from_str(marks.as_str().ok_or("no markers")?).map_err(err)?;
        ensure(marks.len() == 4, format!("{name}: markers {marks:?}"))?;
        let dpr = e.eval(&id, "devicePixelRatio").await.as_f64().unwrap_or(0.0);
        let word = e.eval(&id, "(() => { const r = document.createRange(); r.selectNodeContents(document.getElementById('tools').firstChild); const b = r.getBoundingClientRect(); return [b.left + scrollX, b.top + scrollY]; })()").await;
        let word = (word[0].as_f64().unwrap_or(-1.0), word[1].as_f64().unwrap_or(-1.0));
        e.open("plain.html").await;
        let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
        let site = e.ctl.site();
        let html = String::from_utf8_lossy(&site.respond(&e.frozen_url(&copy, "admin.html")).body).to_string();
        let (page_w, tiles) = tiles_of(&html);
        ensure(page_w >= 1900.0 && tiles.len() >= 7, format!("{name}: page_w {page_w}, tiles {tiles:?}"))?;
        // 글자 레이어(복사본 위에서 고르고 찾는 글자)도 살아 있던 자리에 있다: 스냅샷의 상자는 화면 단위라 확대가 곱해진 devicePixelRatio로 나눠야 한다(1보다 작아도)
        let span = html.split("<span class=\"t\" style=\"").find(|c| c.contains(">toolbar</span>")).ok_or(format!("{name}: no text layer for the toolbar"))?;
        let px = |key: &str| span.split(key).nth(1).and_then(|r| r.split("px").next()).and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(-99.0);
        let (wl, wt) = (px("left:"), px("top:"));
        ensure((wl - word.0).abs() <= 2.0 && (wt - word.1).abs() <= 2.0, format!("{name}: the text layer puts the toolbar at ({wl},{wt}), the page had it at ({:.1},{:.1}) (dpr {dpr})", word.0, word.1))?;
        // 한 타일에 고정 사이드바(왼쪽 270px, 어두운 남색)가 보이는지: 문서 맨 위 타일에만 있어야 한다
        let probe = e.open("plain.html").await;
        let sample = |bytes: Vec<u8>, pts: Vec<(f64, f64)>| {
            let (e, probe) = (&e, probe.clone());
            async move {
                let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
                let js = format!(
                    "(async () => {{ const img = new Image(); img.src = 'data:image/webp;base64,{b64}'; await img.decode(); const c = document.createElement('canvas'); c.width = img.width; c.height = img.height; \
                     const g = c.getContext('2d'); g.drawImage(img, 0, 0); const pts = {}; return {{ w: img.width, h: img.height, px: pts.map(([x, y]) => Array.from(g.getImageData(Math.max(0, Math.min(img.width - 1, Math.round(x))), Math.max(0, Math.min(img.height - 1, Math.round(y))), 1, 1).data)) }}; }})()",
                    serde_json::to_string(&pts).unwrap()
                );
                e.eval(&probe, &js).await
            }
        };
        let red = |p: &Value| p[0].as_u64().unwrap_or(0) > 200 && p[1].as_u64().unwrap_or(255) < 70 && p[2].as_u64().unwrap_or(255) < 70;
        let navy = |p: &Value| p[0].as_u64().unwrap_or(255) < 60 && p[2].as_u64().unwrap_or(0) > 40 && p[2].as_u64().unwrap_or(0) < 90;
        let mut seen = Vec::new();
        for m in &marks {
            let (cx, cy) = (m[0] + m[2] / 2.0, m[1] + m[3] / 2.0);
            let (n, ty, th) = *tiles.iter().find(|(_, y, h)| cy >= *y && cy < *y + *h).ok_or(format!("{name}: no tile holds y {cy}"))?;
            let body = site.respond(&format!("{FETCH_BASE}{copy}/t{n}")).body;
            // 이미지 픽셀/CSS 픽셀은 이 타일의 가로·세로가 같아야 한다(왜곡 없음), 표지 가운데는 붉고 가장자리 바깥은 붉지 않다
            let probe_pts = vec![(0.0, 0.0)];
            let dims = sample(body.clone(), probe_pts).await;
            let (iw, ih) = (dims["w"].as_f64().unwrap_or(0.0), dims["h"].as_f64().unwrap_or(0.0));
            let (sx, sy) = (iw / page_w, ih / th);
            ensure(iw > 0.0 && (sx - sy).abs() / sx < 0.01, format!("{name}: tile t{n} is {iw}x{ih} px for {page_w}x{th} css px (x {sx:.4}, y {sy:.4})"))?;
            let at = |dx: f64, dy: f64| ((cx + dx) * sx, (cy - ty + dy) * sy);
            let pts = vec![at(0.0, 0.0), at(0.0, -m[3] / 2.0 - 15.0), at(-m[2] / 2.0 - 15.0, 0.0), at(m[2] / 2.0 + 15.0, 0.0), at(0.0, m[3] / 2.0 + 15.0)];
            let got = sample(body, pts).await;
            let px = got["px"].as_array().cloned().unwrap_or_default();
            ensure(px.len() == 5 && red(&px[0]) && px[1..].iter().all(|p| !red(p)), format!("{name}: the marker at css ({cx:.0},{cy:.0}) is not where the tile t{n} shows it (zoom dpr {dpr}, {sx:.3} px/css): {px:?}"))?;
            seen.push(format!("t{n}"));
        }
        // 고정 사이드바(왼쪽 270px, 남색)는 문서 맨 위 타일의 왼쪽 위에만 있고, 다른 타일의 같은 자리에는 없다
        for &(n, ty, th) in &tiles {
            let body = site.respond(&format!("{FETCH_BASE}{copy}/t{n}")).body;
            let dims = sample(body.clone(), vec![(0.0, 0.0)]).await;
            let (sx, sy) = (dims["w"].as_f64().unwrap_or(1.0) / page_w, dims["h"].as_f64().unwrap_or(1.0) / th);
            let got = sample(body, vec![(255.0 * sx, 40.0 * sy), (255.0 * sx, (th - 40.0) * sy)]).await;
            let px = got["px"].as_array().cloned().unwrap_or_default();
            let (top, bottom) = (navy(&px[0]), navy(&px[1]));
            ensure(!top && !bottom, format!("{name}: the sidebar was baked into tile t{n} (y {ty}): {px:?}"))?;
        }
        let shown = e.ctl.open(&e.frozen_url(&copy, "admin.html"), false).await.map_err(err)?;
        ensure(wait_for(15_000, || async { e.poll_eval(&shown, "!!document.querySelector('.pin img') && document.readyState === 'complete'").await == true }).await, "no displayed sidebar copy")?;
        for y in [0, 1500] {
            let (actual, png) = offset_png(&e, &shown, y).await?;
            let viewport = e.eval(&shown, "innerWidth").await.as_f64().ok_or("no viewport width")?;
            let img = image::load_from_memory(&png).map_err(err)?.to_rgb8();
            let scale = f64::from(img.width()) / viewport;
            let px = img.get_pixel((255.0 * scale).round() as u32, (40.0 * scale).round() as u32).0;
            ensure(actual == y && navy(&json!(px)), format!("{name}: displayed sidebar at {actual}, pixel {px:?}"))?;
        }
        rows.push(format!("{name} (dpr {dpr:.2}): {} tiles, markers in {}", tiles.len(), seen.join("/")));
    }
    Ok(rows.join(" | "))
}

/// 관리자 화면 모양(고정 사이드바·안쪽 스크롤 메뉴·넓은 표·세 화면이 넘는 높이, 창 너비 근처의 반응형 경계)의 페이지는 HTML 복사본으로 통과한다.
/// 안쪽 스크롤 칸(사이드바 메뉴)은 HTML 복사본 안에서 스스로 스크롤되므로 이 모양의 페이지는 이미지 복사본이 아니라 HTML 복사본이어야 자연스럽다.
/// 브라우저 쪽 확대(Cmd +/-)를 켠 탭도 복사본 주소가 같은 배율이면 통과한다(예전에는 전체 페이지 기준 화면의 `clip`이 화면 단위로 읽혀 늘 거절되었다).
/// 복사본 주소의 배율이 살아 있던 탭과 다르면(앱의 보통 경우: 확대는 사이트별) HTML 복사본은 다른 CSS 너비로 다시 배치되어 보이므로 `zoom_mismatch`로 이미지 복사본에 남는다.
async fn an_admin_shaped_page_is_accepted_as_an_html_copy(fx: &Arc<Fixtures>) -> Res {
    let copy_host = FETCH_BASE.split("//").nth(1).and_then(|r| r.split('/').next()).unwrap();
    let mut rows = Vec::new();
    let cases: [(&str, Vec<(&str, f64)>, &[i64], bool); 4] = [
        ("1.0", vec![], &[0, 1500], true),
        ("1.44 both", vec![("127.0.0.1", 2.0), (copy_host, 2.0)], &[1500], true),
        ("0.83 both", vec![("127.0.0.1", -1.0), (copy_host, -1.0)], &[1500], true),
        ("1.44 live only", vec![("127.0.0.1", 2.0)], &[1500], false),
    ];
    for (zname, zoom, scrolls, accept) in cases {
        let e = Env::zoomed(fx, &zoom, &[], |_| {}).await;
        for &scroll in scrolls {
            let name = format!("admin@{scroll} zoom {zname}");
            let (_, out) = e.freeze("admin.html", scroll).await;
            let (copy, _) = copy_of(&out)?;
            let o = e.wait_outcome(&copy, 40_000).await?;
            if accept {
                ensure(o.accepted, row(&name, &o, &e))?;
                let doc = e.ctl.site().respond(&format!("{FETCH_BASE}{copy}/h/index"));
                ensure(doc.status == 200 && !String::from_utf8_lossy(&doc.body).contains("<script"), format!("{name}: html route {}", doc.status))?;
                let full = e.ctl.hybrid_manifest(&copy).and_then(|m| m.metrics).and_then(|m| m.full);
                ensure(full.is_some(), format!("{name}: no full-page comparison"))?;
            } else {
                ensure(!o.accepted && o.reason.as_deref().is_some_and(|r| r.starts_with("zoom_mismatch")), row(&name, &o, &e))?;
            }
            rows.push(row(&name, &o, &e));
        }
    }
    Ok(rows.join(" | "))
}

/// 탭이 그리는 모습: [innerWidth, innerHeight, devicePixelRatio, scrollX, scrollY, location.host]. 확대는 devicePixelRatio에 곱해진다(헤드리스 화면 배율은 1).
const PROBE: &str = "[innerWidth, innerHeight, devicePixelRatio, Math.round(scrollX), Math.round(scrollY), location.host]";

/// 같은 모습인가: CSS 뷰포트·devicePixelRatio가 같고 스크롤은 2px 안이다.
fn same_view(a: &Value, b: &Value) -> bool {
    let f = |v: &Value, i: usize| v[i].as_f64().unwrap_or(f64::NAN);
    (0..2).all(|i| f(a, i) == f(b, i)) && (f(a, 2) - f(b, 2)).abs() < 0.001 && (3..5).all(|i| (f(a, i) - f(b, i)).abs() <= 2.0)
}

/// 확대 단계 호스트의 이름(`http://tabripple-z110.invalid/f/`의 `tabripple-z110.invalid`).
fn host_of_base(base: &str) -> String {
    base.split("//").nth(1).and_then(|r| r.split('/').next()).unwrap_or_default().to_string()
}

/// 110%·125%로 보던 페이지의 복사본은 그 확대 단계의 호스트(`frozen_url::zoom_base`)에 열려(앱은 그 호스트의 배율을 이름의 배율로 맞춘다: `app/src/copy_zoom.rs`,
/// 시험에서는 프로필에 미리 적는다) 살아 있던 탭과 같은 innerWidth·innerHeight·devicePixelRatio·스크롤로 그려진다. HTML 복사본은 그 배율로 검증돼 통과하고(`zoom_mismatch`가 아니다),
/// 그렇게 연 HTML 복사본도 같은 모습이다. 되살리면 사이트의 배율(110%·125%)로 같은 뷰포트·자리에 돌아오고, 사이트의 배율도 기본 호스트의 배율(100%)도 바뀌지 않는다.
async fn copies_of_zoomed_pages_render_at_the_live_zoom_on_their_zoom_host(fx: &Arc<Fixtures>) -> Res {
    use tabripple_core::frozen_url;
    let mut rows = Vec::new();
    for step in [110u32, 125] {
        let level = frozen_url::zoom_level(step).ok_or("no level")?;
        let zbase = frozen_url::zoom_base(FETCH_BASE, Some(step));
        let zhost = host_of_base(&zbase);
        let e = Env::zoomed(fx, &[("127.0.0.1", level), (&zhost, level)], &[], |_| {}).await;
        let id = e.open("admin.html").await;
        e.eval(&id, "scrollTo({top:1500,left:0,behavior:'instant'})").await;
        sleep(500).await;
        let live = e.eval(&id, PROBE).await;
        let factor = frozen_url::zoom_factor(step).unwrap();
        ensure((live[2].as_f64().unwrap_or(0.0) - factor).abs() < 0.01, format!("{step}%: the site is not zoomed as set: {live}"))?;
        e.open("plain.html").await;
        let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
        // 얼린 탭은 그 단계의 호스트에 있고, 숨은 채로도 살아 있던 CSS 뷰포트·devicePixelRatio 그대로다(저장 위치로 굴리는 일은 탭이 보일 때 한다)
        let href = e.eval(&id, "location.href").await;
        ensure(href.as_str().is_some_and(|h| h.starts_with(&format!("{zbase}{copy}?u="))), format!("{step}%: the copy is not on its zoom host: {href}"))?;
        let frozen_view = e.eval(&id, PROBE).await;
        ensure((0..3).all(|i| frozen_view[i] == live[i]), format!("{step}%: the frozen tab {frozen_view} vs live {live}"))?;
        // HTML 복사본은 그 배율로 검증돼 통과한다
        let o = e.wait_outcome(&copy, 40_000).await?;
        ensure(o.accepted, row(&format!("admin@1500 zoom {step}%"), &o, &e))?;
        // 열어 보는 복사본(HTML 복사본)은 살아 있던 모습이다
        let shown = e.ctl.open(&frozen_url::build(&zbase, &copy, &e.fx.url("admin.html")), false).await.map_err(err)?;
        let html_ok = wait_for(15_000, || async {
            e.poll_eval(&shown, "document.readyState").await == json!("complete") && e.poll_eval(&shown, "!!document.querySelector('base[href]')").await == json!(true)
        })
        .await;
        ensure(html_ok, format!("{step}%: the html copy did not open"))?;
        // 탭을 열면 컨트롤러가 저장 위치로 굴린다(`go_home`)
        let at_home = wait_for(8000, || async { same_view(&e.poll_eval(&shown, PROBE).await, &live) }).await;
        let html_view = e.eval(&shown, PROBE).await;
        ensure(at_home, format!("{step}%: the html copy shows {html_view}, the live page was {live}"))?;
        let base_href = e.eval(&shown, "document.querySelector('base[href]').href").await;
        ensure(base_href.as_str().is_some_and(|b| b.starts_with(&zbase)), format!("{step}%: the html copy loads its files from {base_href}"))?;
        // 되살리면 사이트의 배율로 같은 뷰포트·자리에 돌아온다
        e.ctl.revive(&id).await.map_err(err)?;
        let back = wait_for(15_000, || async {
            let v = e.poll_eval(&id, PROBE).await;
            v[5] == live[5] && same_view(&v, &live)
        })
        .await;
        let revived = e.eval(&id, PROBE).await;
        ensure(back, format!("{step}%: after revive the page shows {revived}, it was {live}"))?;
        // 사이트의 배율은 그대로, 기본 호스트는 100%다(되살린 뒤 새로 연 사이트 페이지, 100% 복사본)
        let again = e.open("plain.html").await;
        let site = e.eval(&again, "devicePixelRatio").await;
        ensure((site.as_f64().unwrap_or(0.0) - factor).abs() < 0.01, format!("{step}%: the site's zoom changed to {site}"))?;
        let plain_copy = e.ctl.open(&frozen_url::build(FETCH_BASE, &copy, &e.fx.url("admin.html")), false).await.map_err(err)?;
        ensure(wait_for(10_000, || async { e.poll_eval(&plain_copy, "document.readyState").await == json!("complete") }).await, "the plain-host copy did not open")?;
        let plain_dpr = e.eval(&plain_copy, "devicePixelRatio").await;
        ensure((plain_dpr.as_f64().unwrap_or(0.0) - 1.0).abs() < 0.001, format!("{step}%: the default frozen host is at {plain_dpr}"))?;
        rows.push(format!("{step}%: live {live}, frozen tab {frozen_view}, html copy {html_view}, revived {revived}; {}", row("verdict", &o, &e)));
    }
    Ok(rows.join(" | "))
}

/// 확대해서 보던 페이지의 이미지 복사본(HTML 복사본을 끈 설정)도 그 확대 단계의 호스트에서 살아 있던 배율로 그려진다: 페이지 상자가 살아 있던 CSS 너비 그대로이고
/// (확대가 두 번 곱해지지 않는다) 화면 배율·뷰포트·스크롤이 같으며, 타일 그림의 픽셀은 그 화면 배율에 맞다.
async fn image_copies_of_zoomed_pages_render_at_the_live_scale(fx: &Arc<Fixtures>) -> Res {
    use tabripple_core::frozen_url;
    let mut rows = Vec::new();
    for step in [110u32, 125] {
        let level = frozen_url::zoom_level(step).ok_or("no level")?;
        let zbase = frozen_url::zoom_base(FETCH_BASE, Some(step));
        let e = Env::zoomed(fx, &[("127.0.0.1", level), (&host_of_base(&zbase), level)], &[], |s| s.hybrid_copy = false).await;
        let id = e.open("admin.html").await;
        e.eval(&id, "scrollTo({top:900,left:0,behavior:'instant'})").await;
        sleep(500).await;
        let live = e.eval(&id, PROBE).await;
        let page_w = e.eval(&id, "document.documentElement.scrollWidth").await;
        e.open("plain.html").await;
        let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
        let shown = e.ctl.open(&frozen_url::build(&zbase, &copy, &e.fx.url("admin.html")), false).await.map_err(err)?;
        ensure(wait_for(10_000, || async { e.poll_eval(&shown, "document.readyState").await == json!("complete") && e.poll_eval(&shown, "document.images.length > 0").await == json!(true) }).await, "the image copy did not open")?;
        let at_home = wait_for(8000, || async { same_view(&e.poll_eval(&shown, PROBE).await, &live) }).await;
        let view = e.eval(&shown, PROBE).await;
        ensure(at_home, format!("{step}%: the image copy shows {view}, the live page was {live}"))?;
        let boxw = e.eval(&shown, "document.getElementById('p').getBoundingClientRect().width").await;
        // (확대된 배치는 길이를 화면 단위 1/64px로 맞추므로 CSS px로 되읽으면 1px 남짓 어긋난다: 배율이 두 번 곱해졌다면 수백 px가 다르다)
        ensure((boxw.as_f64().unwrap_or(0.0) - page_w.as_f64().unwrap_or(-9.0)).abs() <= 2.0, format!("{step}%: the copy's page box is {boxw} css px wide, the page was {page_w}"))?;
        // 첫 타일 그림의 픽셀 너비 / 화면에 놓인 CSS 너비 = 타일 배율(살아 있던 devicePixelRatio를 넘지 않는다)
        let ratio = e.eval(&shown, "(() => { const i = document.images[0]; return i.naturalWidth / i.getBoundingClientRect().width; })()").await;
        ensure(ratio.as_f64().is_some_and(|r| r > 0.9 && r <= live[2].as_f64().unwrap_or(0.0) + 0.01), format!("{step}%: tile pixels per css px {ratio}, live dpr {}", live[2]))?;
        rows.push(format!("{step}%: live {live}, image copy {view}, page box {boxw}px, tile px/css {ratio}"));
    }
    Ok(rows.join(" | "))
}

/// 앱이 아직 확대 단계 호스트의 배율을 맞추지 못한 때(그 단계의 처음 복사본이 막 열린 때)에도 안전하다: 검증기가 연 대상의 배율이 살아 있던 탭과 다르면
/// `zoom_mismatch`로 이미지 복사본에 남기고, 복사본은 그 호스트에서 그대로 보인다. 100%로 보던 페이지는 100% 단계의 호스트(`frozen-z100`)에서 HTML 복사본으로 통과한다.
async fn a_zoom_host_not_yet_set_falls_back_and_100_percent_has_its_own_host(fx: &Arc<Fixtures>) -> Res {
    use tabripple_core::frozen_url;
    let level = frozen_url::zoom_level(110).ok_or("no level")?;
    let zbase = frozen_url::zoom_base(FETCH_BASE, Some(110));
    let e = Env::zoomed(fx, &[("127.0.0.1", level)], &[], |_| {}).await;
    let (id, out) = e.freeze("admin.html", 1500).await;
    let (copy, _) = copy_of(&out)?;
    let href = e.eval(&id, "location.href").await;
    ensure(href.as_str().is_some_and(|h| h.starts_with(&zbase)), format!("the copy is not on its zoom host: {href}"))?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(!o.accepted && o.reason.as_deref().is_some_and(|r| r.starts_with("zoom_mismatch")), row("110% unset host", &o, &e))?;
    let page = e.ctl.site().respond(&frozen_url::build(&zbase, &copy, &e.fx.url("admin.html")));
    let body = String::from_utf8_lossy(&page.body).to_string();
    ensure(page.status == 200 && body.contains(&format!("{zbase}{copy}/t0")), "the image copy is served on the zoom host with its own tile paths")?;
    drop(e);
    // 100%: 100% 단계의 호스트, HTML 복사본으로 통과
    let e = Env::new(fx, |_| {}).await;
    let (id, out) = e.freeze("admin.html", 1500).await;
    let (copy, _) = copy_of(&out)?;
    let href = e.eval(&id, "location.href").await;
    let z100 = frozen_url::zoom_base(FETCH_BASE, Some(100));
    ensure(href.as_str().is_some_and(|h| h.starts_with(&format!("{z100}{copy}?u="))), format!("a 100% copy is not on the 100% host: {href}"))?;
    let o2 = e.wait_outcome(&copy, 40_000).await?;
    ensure(o2.accepted, row("100%", &o2, &e))?;
    Ok(format!("{} | {}", row("110% unset host", &o, &e), row("100%", &o2, &e)))
}

/// 크롬 기본 배율을 110%로 둔 사용자(설정 > 모양 > 페이지 확대/축소): 항목이 없는 사이트는 110%로 보이고, 그 복사본은 110% 단계의 호스트에 열린다.
/// 앱이 그 호스트에 거는 수준은 기본 배율과 같아 크롬이 항목을 지우므로(`copy_zoom.rs`), 시험도 항목 없이 기본 배율만 둔다.
/// 얼린 탭·HTML 복사본(통과)이 살아 있던 innerWidth·innerHeight·devicePixelRatio·스크롤이고, 되살리면 110%로 같은 자리에 돌아온다.
/// 단계를 모르는 예전 복사본이 열리는 기본 호스트는 기본 배율(110%)을 따른다.
async fn copies_under_a_110_percent_browser_default_render_at_110_percent(fx: &Arc<Fixtures>) -> Res {
    use tabripple_core::frozen_url;
    let l110 = frozen_url::zoom_level(110).ok_or("no level")?;
    let zbase = frozen_url::zoom_base(FETCH_BASE, Some(110));
    let e = Env::zoomed_with_default(fx, Some(l110), &[], &[], |_| {}).await;
    let id = e.open("admin.html").await;
    e.eval(&id, "scrollTo({top:1500,left:0,behavior:'instant'})").await;
    sleep(500).await;
    let live = e.eval(&id, PROBE).await;
    ensure((live[2].as_f64().unwrap_or(0.0) - 1.1).abs() < 0.01, format!("the site is not at the 110% default: {live}"))?;
    e.open("plain.html").await;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let expected = format!("{zbase}{copy}?u=");
    ensure(wait_for(10_000, || async { e.poll_eval(&id, "document.readyState === 'complete' && location.href").await.as_str().is_some_and(|href| href.starts_with(&expected)) }).await, format!("the frozen tab did not load the expected 110% copy: {expected}"))?;
    let frozen_view = e.eval(&id, PROBE).await;
    ensure((0..3).all(|i| frozen_view[i] == live[i]), format!("the frozen tab {frozen_view} vs live {live}"))?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, row("admin@1500 default 110%", &o, &e))?;
    let shown = e.ctl.open(&frozen_url::build(&zbase, &copy, &e.fx.url("admin.html")), false).await.map_err(err)?;
    let html_ok = wait_for(15_000, || async {
        e.poll_eval(&shown, "document.readyState").await == json!("complete") && e.poll_eval(&shown, "!!document.querySelector('base[href]')").await == json!(true)
    })
    .await;
    ensure(html_ok, "the html copy did not open")?;
    let at_home = wait_for(8000, || async { same_view(&e.poll_eval(&shown, PROBE).await, &live) }).await;
    let html_view = e.eval(&shown, PROBE).await;
    ensure(at_home, format!("the html copy shows {html_view}, the live page was {live}"))?;
    // 단계를 모르는 예전 복사본의 호스트(기본 호스트)는 크롬 기본 배율이다
    let legacy = e.ctl.open(&frozen_url::build(FETCH_BASE, &copy, &e.fx.url("admin.html")), false).await.map_err(err)?;
    ensure(wait_for(10_000, || async { e.poll_eval(&legacy, "document.readyState").await == json!("complete") }).await, "the default-host copy did not open")?;
    let legacy_dpr = e.eval(&legacy, "devicePixelRatio").await;
    ensure((legacy_dpr.as_f64().unwrap_or(0.0) - 1.1).abs() < 0.001, format!("the default frozen host is at {legacy_dpr}, not the 110% default"))?;
    e.ctl.revive(&id).await.map_err(err)?;
    let back = wait_for(15_000, || async {
        let v = e.poll_eval(&id, PROBE).await;
        v[5] == live[5] && same_view(&v, &live)
    })
    .await;
    let revived = e.eval(&id, PROBE).await;
    ensure(back, format!("after revive the page shows {revived}, it was {live}"))?;
    Ok(format!("live {live}, frozen tab {frozen_view}, html copy {html_view}, default host dpr {legacy_dpr}, revived {revived}; {}", row("verdict", &o, &e)))
}

/// 크롬 기본 배율이 110%이고 사이트 하나만 100%로 골라 둔 사용자: 그 사이트의 복사본은 100% 단계의 호스트(`frozen-z100`)에 열리고, 앱이 그 호스트에 거는 수준
/// (`frozen_url::EXACT_100_LEVEL`: CEF의 `SetZoomLevel(0.0)`은 기본 배율 110%로 되돌리므로 0이 아닌 아주 작은 값)으로 정확히 100%로 그려진다.
/// HTML 복사본이 통과하고, 얼린 탭·HTML 복사본이 살아 있던 모습이며, 되살리면 100%로 같은 자리에 돌아온다. 같은 사이트의 배율·기본 배율은 그대로다.
async fn a_100_percent_site_under_a_110_percent_default_gets_a_100_percent_copy(fx: &Arc<Fixtures>) -> Res {
    use tabripple_core::frozen_url;
    let l110 = frozen_url::zoom_level(110).ok_or("no level")?;
    let z100 = frozen_url::zoom_base(FETCH_BASE, Some(100));
    let z100_host = host_of_base(&z100);
    let seeded = [("127.0.0.1", 0.0), (z100_host.as_str(), frozen_url::host_level(100).ok_or("no level")?)];
    let e = Env::zoomed_with_default(fx, Some(l110), &seeded, &[], |_| {}).await;
    let id = e.open("admin.html").await;
    e.eval(&id, "scrollTo({top:1500,left:0,behavior:'instant'})").await;
    sleep(500).await;
    let live = e.eval(&id, PROBE).await;
    ensure((live[2].as_f64().unwrap_or(0.0) - 1.0).abs() < 0.001, format!("the site is not at its own 100%: {live}"))?;
    e.open("plain.html?other").await;
    let (copy, _) = copy_of(&e.ctl.freeze_now(&id).await)?;
    let href = e.eval(&id, "location.href").await;
    ensure(href.as_str().is_some_and(|h| h.starts_with(&format!("{z100}{copy}?u="))), format!("the copy is not on the 100% host: {href}"))?;
    let frozen_view = e.eval(&id, PROBE).await;
    ensure((0..3).all(|i| frozen_view[i] == live[i]), format!("the frozen tab {frozen_view} vs live {live}"))?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, row("admin@1500 100% site, default 110%", &o, &e))?;
    let shown = e.ctl.open(&frozen_url::build(&z100, &copy, &e.fx.url("admin.html")), false).await.map_err(err)?;
    let html_ok = wait_for(15_000, || async {
        e.poll_eval(&shown, "document.readyState").await == json!("complete") && e.poll_eval(&shown, "!!document.querySelector('base[href]')").await == json!(true)
    })
    .await;
    ensure(html_ok, "the html copy did not open")?;
    let at_home = wait_for(8000, || async { same_view(&e.poll_eval(&shown, PROBE).await, &live) }).await;
    let html_view = e.eval(&shown, PROBE).await;
    ensure(at_home, format!("the html copy shows {html_view}, the live page was {live}"))?;
    e.ctl.revive(&id).await.map_err(err)?;
    let back = wait_for(15_000, || async {
        let v = e.poll_eval(&id, PROBE).await;
        v[5] == live[5] && same_view(&v, &live)
    })
    .await;
    let revived = e.eval(&id, PROBE).await;
    ensure(back, format!("after revive the page shows {revived}, it was {live}"))?;
    // 다른 사이트(복사본 호스트가 아닌 새 호스트)는 기본 배율 110% 그대로다
    let other = e.ctl.open(&e.fx.url("plain.html").replace("127.0.0.1", "localhost"), false).await.map_err(err)?;
    ensure(wait_for(10_000, || async { e.poll_eval(&other, "document.readyState").await == json!("complete") }).await, "the other site did not open")?;
    let other_dpr = e.eval(&other, "devicePixelRatio").await;
    ensure((other_dpr.as_f64().unwrap_or(0.0) - 1.1).abs() < 0.001, format!("another site is at {other_dpr}, not the 110% default"))?;
    Ok(format!("live {live}, frozen tab {frozen_view}, html copy {html_view}, revived {revived}, other site dpr {other_dpr}; {}", row("verdict", &o, &e)))
}

/// 다시 불러오거나 뒤로 가기로 연 동결 화면이 다 불러와지고, 늦게 끝나는 스크롤(크로미움의 기록 스크롤 복원)까지 지난 뒤의 (스크롤 위치, HTML 복사본인가).
async fn settled_copy(e: &Env, id: &str) -> (i64, bool) {
    sleep(500).await;
    wait_for(15_000, || async { e.poll_eval(id, "document.readyState").await == json!("complete") }).await;
    sleep(2000).await;
    let v = e.eval(id, "[Math.round(scrollY), !!document.querySelector('base[href]')]").await;
    (v[0].as_i64().unwrap_or(-1), v[1] == json!(true))
}

/// 동결 화면을 다시 불러와도 저장 위치에서 끝나고 머문다: 이미지 복사본이 HTML 복사본으로 바뀌는 다시 불러오기(버린 탭을 다시 불러올 때 판정이 와 있으면 이렇다)와
/// HTML 복사본을 새 렌더러처럼 캐시 없이 다시 불러오기. 사용자가 옮겨 읽던 복사본에 뒤로 가기로 돌아오면(뒤로-앞으로 캐시 없이) 그 자리다.
/// 시험 문서는 `scroll-behavior: smooth`이고 크기를 적지 않은 그림 아래를 읽는 자리다: 크로미움의 기록 스크롤 복원이 셈한 자리가 어긋나고(1008·1016)
/// 저장 위치로 맞춘 뒤(`go_home`)에 굴러가 끝났다.
async fn a_reloaded_copy_stays_at_its_scroll_position(fx: &Arc<Fixtures>) -> Res {
    let e = Env::zoomed(fx, &[], &["--disable-features=BackForwardCache"], |_| {}).await;
    let (id, out) = e.freeze("copy-reload.html", 1000).await;
    let (copy, _) = copy_of(&out)?;
    let o = e.wait_outcome(&copy, 40_000).await?;
    ensure(o.accepted, row("copy-reload@1000", &o, &e))?;
    e.ctl.activate(&id).await.map_err(err)?;
    let image_at = wait_for(8000, || async { e.poll_eval(&id, "Math.round(scrollY)").await == json!(1000) }).await;
    ensure(image_at, format!("the image copy opened at {} instead of 1000", e.eval(&id, "scrollY").await))?;
    let s = e.session(&id).await;
    e.cdp.page(&s, "Page.reload", json!({})).await.map_err(err)?;
    let (swapped, html) = settled_copy(&e, &id).await;
    ensure(html && swapped == 1000, format!("reloading the image copy gave the {} copy at {swapped} instead of 1000", if html { "html" } else { "image" }))?;
    e.cdp.page(&s, "Page.reload", json!({ "ignoreCache": true })).await.map_err(err)?;
    let (cold, html) = settled_copy(&e, &id).await;
    ensure(html && cold == 1000, format!("reloading the html copy without the cache gave {cold} instead of 1000 (html {html})"))?;
    // 사용자가 복사본을 휠로 옮겨 읽다가 다른 페이지로 가고 뒤로 온다
    for _ in 0..2 {
        e.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": 400, "y": 400, "deltaX": 0, "deltaY": -300 })).await.map_err(err)?;
        sleep(200).await;
    }
    sleep(1500).await;
    let read = e.eval(&id, "Math.round(scrollY)").await.as_i64().unwrap_or(-1);
    ensure((0..900).contains(&read), format!("the wheel did not move the copy: {read}"))?;
    e.cdp.page(&s, "Page.navigate", json!({ "url": e.fx.url("plain.html?next") })).await.map_err(err)?;
    let left = wait_for(15_000, || async { e.poll_eval(&id, "location.pathname === '/plain.html' && document.readyState === 'complete'").await == json!(true) }).await;
    ensure(left, "the tab did not go to the next page")?;
    e.eval(&id, "history.back()").await;
    let (back, html) = settled_copy(&e, &id).await;
    ensure(html && back == read, format!("back on the copy gave {back} instead of the reading position {read} (html {html})"))?;
    // 돌아온 자리에서 더 옮겨 읽고 다시 불러오면 새 자리다(돌아올 때 맡은 자리로 되돌아가지 않는다)
    e.cdp.page(&s, "Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": 400, "y": 400, "deltaX": 0, "deltaY": 240 })).await.map_err(err)?;
    sleep(1500).await;
    let later = e.eval(&id, "Math.round(scrollY)").await.as_i64().unwrap_or(-1);
    ensure(later > read, format!("the wheel did not move the copy on: {later}"))?;
    e.cdp.page(&s, "Page.reload", json!({})).await.map_err(err)?;
    let (again, html) = settled_copy(&e, &id).await;
    ensure(html && again == later, format!("reloading after reading on gave {again} instead of {later} (html {html})"))?;
    Ok(format!("image copy reloaded as the html copy at {swapped}, cache-less html reload at {cold}, back to the reading position {back}, reload after reading on at {again}"))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let site = site_dir();
    let fx = Arc::new(Fixtures::start(&site));
    let filter = std::env::args().nth(1).filter(|a| !a.starts_with("--")).unwrap_or_default();
    macro_rules! case {
        ($f:ident) => {
            (stringify!($f), |fx: &Arc<Fixtures>| -> std::pin::Pin<Box<dyn Future<Output = Res> + '_>> { Box::pin($f(fx)) })
        };
    }
    #[allow(clippy::type_complexity)]
    let cases: Vec<(&str, fn(&Arc<Fixtures>) -> std::pin::Pin<Box<dyn Future<Output = Res> + '_>>)> = vec![
        case!(accepts_simple_pages),
        case!(accepts_board_and_doc_pages_when_the_font_files_are_available),
        case!(web_font_pages_use_the_http_cache_only_and_fall_back_without_the_font_files),
        case!(canvas_pages_keep_their_pixels_and_unpatchable_ones_fall_back),
        case!(frames_and_webgl_canvases_become_raster_patches),
        case!(fixed_overlays_without_pointer_events_are_seen_over_patches),
        case!(animated_images_keep_the_frame_seen_at_freeze),
        case!(many_animated_images_never_crowd_a_frame_out),
        case!(css_in_js_rules_and_animation_values_reach_the_copy),
        case!(the_capture_reads_the_live_page_without_changing_it),
        case!(a_region_that_keeps_changing_is_left_out_of_the_comparison),
        case!(many_large_canvases_do_not_stall_the_renderer),
        case!(huge_inline_data_does_not_stall_the_renderer),
        case!(the_size_estimate_counts_each_url_once),
        case!(image_freeze_does_not_wait_for_the_verification),
        case!(no_external_requests_while_the_copy_renders),
        case!(the_hidden_target_creates_no_tab_and_is_cleaned_up),
        case!(the_copy_is_served_only_by_manifest_routes_with_a_strict_csp),
        case!(corrupt_or_missing_html_falls_back_to_the_image_copy),
        case!(secrets_never_reach_the_stored_copy),
        case!(the_setting_turns_the_hybrid_copy_off),
        case!(a_copy_deleted_during_verification_leaves_nothing),
        case!(stopping_the_controller_closes_the_hidden_target),
        case!(interrupted_tile_capture_releases_live_chrome),
        case!(pin_geometry_preserves_displayed_targets),
        case!(long_image_copy_keeps_fixed_sticky_and_body_pixels),
        case!(long_html_copy_keeps_fixed_sticky_and_body_content),
        case!(capture_is_invisible_to_a_page_that_lays_out_from_the_window_size),
        case!(sticky_table_headers_stay_on_an_image_copy),
        case!(long_pages_are_not_laid_out_one_pixel_wide_while_captured),
        case!(the_capture_size_lock_stays_out_of_the_html_copy),
        case!(an_abandoned_capture_leaves_no_quiet_state_in_a_cached_document),
        case!(the_capture_holds_back_only_the_browsers_resize_events),
        case!(a_page_busy_past_the_capture_lease_still_gets_no_capture_resize),
        case!(a_tab_shown_mid_shot_gets_no_capture_resize),
        case!(a_page_growing_below_the_captured_height_still_freezes),
        case!(a_stale_viewport_shot_does_not_tear_the_image_copy),
        case!(a_page_that_moves_while_captured_is_captured_again_from_one_moment),
        case!(copies_show_only_what_the_live_page_shows),
        case!(html_copies_fall_back_when_they_cannot_look_like_the_live_page),
        case!(html_copies_are_kept_when_the_difference_cannot_be_seen),
        case!(an_empty_frame_box_looks_like_the_live_frame),
        case!(an_edited_stylesheet_keeps_its_other_rules_as_written),
        case!(a_rule_inserted_after_an_import_keeps_its_place_in_the_copy),
        case!(an_import_kept_for_one_medium_stays_for_that_medium_in_the_copy),
        case!(real_sites_verdicts),
        case!(image_tiles_match_the_layout_the_user_saw_at_any_browser_zoom),
        case!(an_admin_shaped_page_is_accepted_as_an_html_copy),
        case!(copies_of_zoomed_pages_render_at_the_live_zoom_on_their_zoom_host),
        case!(image_copies_of_zoomed_pages_render_at_the_live_scale),
        case!(a_zoom_host_not_yet_set_falls_back_and_100_percent_has_its_own_host),
        case!(copies_under_a_110_percent_browser_default_render_at_110_percent),
        case!(a_100_percent_site_under_a_110_percent_default_gets_a_100_percent_copy),
        case!(a_reloaded_copy_stays_at_its_scroll_position),
    ];
    let mut failed = 0;
    println!("| test | result | detail |\n|---|---|---|");
    for (name, f) in cases {
        if !filter.is_empty() && !name.contains(&filter) {
            continue;
        }
        let t0 = Instant::now();
        let r = match tokio::time::timeout(Duration::from_secs(200), f(&fx)).await {
            Ok(r) => r,
            Err(_) => Err("timeout (200 s)".into()),
        };
        let secs = t0.elapsed().as_secs();
        match r {
            Ok(d) => println!("| {name} | PASS ({secs}s) | {d} |"),
            Err(d) => {
                failed += 1;
                println!("| {name} | FAIL ({secs}s) | {d} |");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&site);
    std::process::exit(if failed == 0 { 0 } else { 1 });
}
