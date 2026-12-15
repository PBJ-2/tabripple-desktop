//! 검증기: 동결 뒤 뒤에서, 전역으로 한 번에 하나씩 HTML 복사본을 정제하고 숨은 대상에서 열어 살아 있던 화면과 견준다.
//!
//! - 숨은 대상(`Target.createTarget {hidden:true}`)은 창도 탭도 포커스도 없다(종류 `other`라 `events`가 탭으로 올리지 않는다). 이동 하나가 2초쯤 걸리므로 **동결은 한 번도 기다리지 않고**,
//!   일감은 대기열(`MAX_QUEUE`)에서 하나씩 처리한다. 대상은 빈 화면으로 열고, 붙어서 시간을 세운 뒤(`Animation.setPlaybackRate` 0) 정제본으로 이동한다.
//! - 정제본은 디스크에 쓰기 전에 메모리에서 추측할 수 없는 토큰 주소(`<복사본>/v/<토큰>/…`)로 내준다. 숨은 대상의 요청은 앱의 요청 검사를 지나지 않으므로(탭이 없다)
//!   응답의 CSP·정제기·스크립트 실행 끄기가 방어의 전부다. 정제본의 문서는 토큰당 한 번만 내준다.
//! - 통과하면 저장(`package::publish`), 아니면 이유와 수치만 기록하고 이미지 복사본이 그대로 쓰인다. 모든 길에서 숨은 대상을 닫는다(성공·실패·시간 초과·종료).
//! - 로그에는 이유와 시간만 남긴다. 주소·값·HTML은 남기지 않는다.
use super::capture::{Capture, Prepared};
use super::compare::{self, Unfit};
use super::mhtml::{self, Part};
use super::package;
use super::patch;
use super::sanitize::{self, Limits, Source};
use super::{Counts, Env, Fallback, FullMetrics, MAX_QUEUE, Metrics, Timings, VERIFY_DEADLINE};
use crate::controller::Inner;
use crate::js;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// 끝난 일감의 요약(진단과 시험이 본다. 주소·값은 없다).
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub copy: String,
    pub accepted: bool,
    pub reason: Option<String>,
    pub timings: Timings,
    pub ssim_view: Option<f64>,
    /// 대기열에 들어와 판정이 저장되기까지(ms).
    pub total_ms: u64,
}

struct Job {
    copy: String,
    prepared: Prepared,
    queued: Instant,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    active: bool,
    /// 만들어졌고 아직 닫히지 않은 숨은 대상들(닫기가 성공해야 목록에서 빠진다. 다음 일감·종료 때 다시 닫으려 한다).
    open: Vec<String>,
    log: VecDeque<Outcome>,
    /// 우리가 낸 검증 토큰(최근 `ISSUED_KEEP`개). 주소에 이 토큰이 든 대상만 우리 것으로 본다.
    issued: VecDeque<String>,
    created: u64,
    closed: u64,
}

/// 숨은 대상의 수명을 시험이 볼 수 있게 센다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TargetCounts {
    pub created: u64,
    pub closed: u64,
    /// 지금 열려 있는 숨은 대상.
    pub open: u64,
}

#[derive(Default)]
pub(crate) struct Verifier {
    st: Mutex<State>,
    wake: Notify,
    shutdown: AtomicBool,
}

/// 기록으로 남길 최근 판정의 수.
const LOG_KEEP: usize = 64;
/// 기억해 둘 우리가 낸 검증 토큰의 수.
const ISSUED_KEEP: usize = 512;

impl Verifier {
    /// 대기열에 자리가 있는가(캡처를 시작하기 전에 묻는다: 일감 하나가 PNG 둘과 MHTML을 메모리에 쥔다).
    pub(crate) fn has_room(&self) -> bool {
        let st = self.st.lock().unwrap();
        !self.shutdown.load(Ordering::SeqCst) && st.queue.len() + usize::from(st.active) < MAX_QUEUE
    }

    pub(crate) fn enqueue(&self, copy: String, prepared: Prepared) {
        if self.shutdown.load(Ordering::SeqCst) {
            return;
        }
        self.st.lock().unwrap().queue.push_back(Job { copy, prepared, queued: Instant::now() });
        self.wake.notify_one();
    }

    pub(crate) fn outcomes(&self) -> Vec<Outcome> {
        self.st.lock().unwrap().log.iter().cloned().collect()
    }

    /// 대기열이 비었고 하는 일도 없다.
    pub(crate) fn idle(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.queue.is_empty() && !st.active
    }

    pub(crate) fn targets(&self) -> TargetCounts {
        let st = self.st.lock().unwrap();
        TargetCounts { created: st.created, closed: st.closed, open: st.created.saturating_sub(st.closed) }
    }

    /// 검증 토큰을 냈다고 적는다(만들기 답이 늦어 추적하지 못한 대상을 주소의 토큰으로 알아보는 데 쓴다).
    pub(crate) fn issue(&self, token: &str) {
        let mut st = self.st.lock().unwrap();
        st.issued.push_back(token.to_string());
        while st.issued.len() > ISSUED_KEEP {
            st.issued.pop_front();
        }
    }

    fn issued(&self, token: &str) -> bool {
        self.st.lock().unwrap().issued.iter().any(|t| t == token)
    }

    /// 브라우저가 숨은 대상을 만들었다고 알렸다: 닫을 때까지 추적한다.
    fn track(&self, tid: &str) {
        let mut st = self.st.lock().unwrap();
        // 이미 추적 중이면 다시 세지 않는다(뒤늦게 온 답의 대상을 그 사이 쓸어 담기가 먼저 알아봤을 수 있다)
        if st.open.iter().any(|t| t == tid) {
            return;
        }
        st.open.push(tid.to_string());
        st.created += 1;
    }

    /// 닫기가 성공했다(이미 없다는 답도 닫힌 것이다).
    fn untrack(&self, tid: &str) {
        let mut st = self.st.lock().unwrap();
        if let Some(i) = st.open.iter().position(|t| t == tid) {
            st.open.remove(i);
            st.closed += 1;
        }
    }

    fn tracked(&self) -> Vec<String> {
        self.st.lock().unwrap().open.clone()
    }

    fn record(&self, o: Outcome) {
        let mut st = self.st.lock().unwrap();
        st.log.push_back(o);
        while st.log.len() > LOG_KEEP {
            st.log.pop_front();
        }
    }
}

/// 숨은 대상 하나를 닫는다. 성공해야(이미 없다는 답 포함) 추적 목록에서 뺀다. 한 번 더 시도하고도 안 되면 목록에 둔다(다음 일감이나 종료 때 다시 닫는다).
async fn close_target(cdp: &crate::cdp::Cdp, v: &Verifier, tid: &str) -> bool {
    for _ in 0..2 {
        let r = tokio::time::timeout(Duration::from_secs(3), cdp.browser("Target.closeTarget", json!({ "targetId": tid }))).await;
        let gone = match &r {
            Ok(Ok(reply)) => reply.get("success") != Some(&json!(false)),
            Ok(Err(e)) => e.to_string().contains("No target with given id"),
            Err(_) => false,
        };
        if gone {
            v.untrack(tid);
            return true;
        }
    }
    crate::trace::log("hybrid: closing the hidden target did not succeed; it stays tracked");
    false
}

/// 빈 화면으로 만든 숨은 대상(붙어서 설정을 건 뒤 정제본으로 이동한다)이 이동 전에 가진 표지. 만들기 답이 늦게 와 추적하지 못한 대상을 주소로 알아보는 데 쓴다.
const BLANK_MARK: &str = "about:blank#tabripple-verify";

/// 브라우저의 모든 대상 중 우리가 만든 숨은 검증 대상을 추적하지 않는 것만 닫는다. 우리 것인지는 세 가지가 모두 맞아야 한다:
/// ① 탭이 아니다(CDP 종류가 `page`·`tab`이 아니다. 숨은 대상은 `other`로 보고되고 사용자의 탭은 `page`다), ② 추적하지 않는다,
/// ③ 주소의 토큰이 우리가 낸 것(`token_of`가 검증 경로 `<복사본>/v/<토큰>/…`에서 꺼낸 토큰이 `Verifier::issue`로 적혀 있다)이거나 이동 전 빈 화면의 표지(`BLANK_MARK`)가 있다.
/// 만들기 답이 `CALL_TIMEOUT`(30초) 뒤에야 오면 대상 번호를 영영 모르는 채 남기 때문에, 다음 일감과 종료 때 목록으로 찾아 닫는다. 같은 주소를 연 사용자의 탭은 건드리지 않는다.
async fn sweep_orphans(cdp: &crate::cdp::Cdp, v: &Verifier, token_of: impl Fn(&str) -> Option<String>) {
    let Ok(Ok(r)) = tokio::time::timeout(Duration::from_secs(3), cdp.browser("Target.getTargets", json!({}))).await else { return };
    let tracked = v.tracked();
    for info in r["targetInfos"].as_array().into_iter().flatten() {
        let (Some(tid), Some(url)) = (info["targetId"].as_str(), info["url"].as_str()) else { continue };
        if matches!(info["type"].as_str(), Some("page" | "tab")) || tracked.iter().any(|t| t == tid) {
            continue;
        }
        if !(url.starts_with(BLANK_MARK) || token_of(url).is_some_and(|t| v.issued(&t))) {
            continue;
        }
        crate::trace::log("hybrid: closing a hidden verification target nobody tracked");
        v.track(tid);
        close_target(cdp, v, tid).await;
    }
}

/// 살아 있던 화면의 기준: 뷰포트와 (페이지가 길면) 전체 페이지 화면(PNG)과 그것이 찍힌 색 공간. 검증이 끝나거나 잘릴 때까지 막는 스레드의 비교와 함께 쥐므로 `Arc`로 나눠 쥔다(복사하지 않는다).
struct Reference {
    view: Arc<Vec<u8>>,
    full: Option<(Arc<Vec<u8>>, u32)>,
    /// 같은 화면을 조금 뒤에 다시 찍은 것(있으면 두 화면 사이에 바뀐 곳을 비교에서 뺀다, `compare::compare_masked`).
    view2: Option<Arc<Vec<u8>>>,
    full2: Option<Arc<Vec<u8>>>,
    /// 안쪽 상자의 늘 보이는 스크롤 막대 자리(뷰포트 사진·전체 페이지 사진의 CSS px): 이 띠만 견주지 않는다(`compare::Strips`).
    view_strips: Arc<compare::Strips>,
    full_strips: Arc<compare::Strips>,
    /// 그 상자들이 이 대상에서도 막대 자리를 남기게 하는 상자마다의 규칙 글(`js::HYBRID_SCROLLBAR_STRIPS`의 `room`).
    strip_room: Vec<String>,
    /// 그 규칙이 묶는 상자들(`js::HYBRID_SCROLLER_CHECK`의 인자).
    strip_boxes: Value,
    live: compare::Space,
    /// 살아 있던 문서의 보이는 글 줄 해시(`js::HYBRID_CAPTURE`의 `lines`).
    lines: Vec<String>,
}

/// 만든 쪽이 기다리기를 그만뒀음을 알린다(미래가 잘리거나 끝날 때 켜진다).
struct Abandon(Arc<AtomicBool>);

impl Drop for Abandon {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// 짧은 이름(로그): 복사본 id 앞 6자.
fn short(copy: &str) -> &str {
    &copy[..copy.len().min(6)]
}

impl Inner {
    /// 검증기 작업 하나를 띄운다(컨트롤러의 작업 목록에 들어가 `stop`에서 멈춘다).
    pub(crate) fn spawn_hybrid(self: Arc<Self>) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let job = {
                    let mut st = self.hybrid.st.lock().unwrap();
                    let j = st.queue.pop_front();
                    st.active = j.is_some();
                    j
                };
                match job {
                    Some(j) => {
                        self.hybrid_process(j).await;
                        self.hybrid.st.lock().unwrap().active = false;
                    }
                    None => self.hybrid.wake.notified().await,
                }
            }
        })
    }

    /// 앱이 끝나거나 컨트롤러가 멈춘다: 일감을 버리고 열려 있는 숨은 대상을 닫는다.
    pub(crate) fn hybrid_shutdown(&self) {
        self.hybrid.shutdown.store(true, Ordering::SeqCst);
        self.hybrid.st.lock().unwrap().queue.clear();
        let open = self.hybrid.tracked();
        let (cdp, v, site) = (self.cdp.clone(), self.hybrid.clone(), self.site.clone());
        self.rt.spawn(async move {
            for t in open {
                close_target(&cdp, &v, &t).await;
            }
            // 만들기 답이 너무 늦어 추적하지 못한 것도 목록에서 찾아 닫는다
            sweep_orphans(&cdp, &v, |u| site.verification_token(u)).await;
        });
    }

    /// 메모리가 모자란가(예산을 넘겼다): 숨은 대상은 렌더러 하나를 더 띄우므로 이럴 때는 하지 않는다.
    pub(crate) fn hybrid_pressure(&self) -> bool {
        self.st.lock().unwrap().last_plan.over
    }

    async fn hybrid_process(&self, job: Job) {
        let Job { copy, prepared, queued } = job;
        if self.store.meta(&copy).is_none() {
            return;
        }
        // 지난번에 닫지 못한 숨은 대상이 있으면 먼저 다시 닫아 본다
        self.close_all_hidden_targets().await;
        let done =|this: &Inner, built: package::Built, ssim: Option<f64>, copy: &str| {
            let m = built.manifest.clone();
            let kept = package::publish(&this.store, copy, built).unwrap_or(false);
            if kept {
                let o = Outcome { copy: copy.to_string(), accepted: m.accepted, reason: m.reason.clone(), timings: m.timings.clone(), ssim_view: ssim, total_ms: queued.elapsed().as_millis() as u64 };
                crate::trace::log(format!(
                    "hybrid: copy={} verdict={} reason={} capture={}ms sanitize={}ms verify={}ms total={}ms ssim={}",
                    short(copy),
                    if o.accepted { "accepted" } else { "fallback" },
                    o.reason.as_deref().map(|r| log_reason(r)).unwrap_or_else(|| "-".into()),
                    o.timings.capture_ms,
                    o.timings.sanitize_ms,
                    o.timings.verify_ms,
                    o.total_ms,
                    ssim.map(|s| format!("{s:.4}")).unwrap_or_else(|| "-".into())
                ));
                this.hybrid.record(o);
            }
        };
        let cap = match prepared {
            Prepared::Rejected { env, reason, capture_ms } => {
                let b = package::rejected(env, &reason, None, Timings { capture_ms, ..Default::default() }, Counts::default());
                return done(self, b, None, &copy);
            }
            Prepared::Ready(c) => *c,
        };
        let settings = self.settings();
        if !settings.hybrid_copy {
            return;
        }
        let Capture { env, html, live_css, anim, anim_cut, ar_nonce, base, mhtml, extra, ref_view, ref_full, ref_view2, ref_full2, strips, strip_scroll, strip_room, strip_boxes, capture_ms, live_p3, lines, defined, fonts, fills, .. } = cap;
        // 뷰포트 사진의 띠는 잰 때의 스크롤 위치만큼 옮긴다(전체 페이지 사진은 문서 맨 위에서 찍었다)
        let view_strips = compare::Strips { css_w: strips.css_w, rects: strips.rects.iter().map(|r| [r[0] - strip_scroll.0, r[1] - strip_scroll.1, r[2], r[3]]).collect() };
        let reference = Reference {
            view: Arc::new(ref_view),
            full: ref_full.map(|(b, h)| (Arc::new(b), h)),
            view2: ref_view2.map(Arc::new),
            full2: ref_full2.map(Arc::new),
            view_strips: Arc::new(view_strips),
            full_strips: Arc::new(strips),
            strip_room,
            strip_boxes,
            live: compare::Space::from_p3(live_p3),
            lines,
        };
        dump("live.html", html.as_bytes());
        let timings = |sanitize_ms: u64, verify_ms: u64| Timings { capture_ms, sanitize_ms, verify_ms };
        if self.hybrid_pressure() {
            return done(self, package::rejected(env, &Fallback::new("memory_pressure"), None, timings(0, 0), Counts::default()), None, &copy);
        }

        // 정제(CPU 일이라 비동기 작업을 막지 않게 따로 돌린다). 안쪽을 담지 못하는 요소는 기준 화면에서 오린 조각으로 둔다(`patch`)
        let t = Instant::now();
        let (ref_view, ref_full, patch_env) = (reference.view.clone(), reference.full.clone(), env.clone());
        let sanitized = tokio::task::spawn_blocking(move || -> Result<sanitize::Sanitized, Fallback> {
            let from_mhtml: Vec<Part> = mhtml::parse(&mhtml).map_err(|_| Fallback::new("mhtml_invalid"))?;
            drop(mhtml);
            // 같은 주소가 겹치면 앞의 것이 쓰인다: 원본 글로 다시 받은 스타일시트가 MHTML의 다시 쓴 글보다 먼저다
            let mut parts: Vec<Part> = extra;
            parts.extend(from_mhtml);
            let base = url::Url::parse(&base).map_err(|_| Fallback::new("bad_base"))?;
            let src = Source { live_css: &live_css, anim: &anim, anim_cut, ar_nonce: &ar_nonce, defined: &defined, fonts: &fonts, fills: &fills, ..Source::new(&html, base, &parts) };
            let mut raster = patch::Raster::new(&patch_env, &ref_view, ref_full.as_ref().map(|(b, h)| (b.as_slice(), *h)), live_p3);
            sanitize::sanitize_with(&src, &Limits::default(), Some(&mut raster)).map_err(|f| Fallback::new(f.reason()))
        })
        .await;
        let sanitize_ms = t.elapsed().as_millis() as u64;
        let sanitized = match sanitized {
            Ok(Ok(s)) => s,
            Ok(Err(f)) => return done(self, package::rejected(env, &f, None, timings(sanitize_ms, 0), Counts::default()), None, &copy),
            Err(_) => return done(self, package::rejected(env, &Fallback::new("sanitize_failed"), None, timings(sanitize_ms, 0), Counts::default()), None, &copy),
        };
        let counts = package::counts_of(&sanitized);
        // 그려진 글이 쓰던 웹 글꼴을 복사본이 갖지 못했다: 그 글은 다른 글꼴로 그려진다(아이콘 글꼴이면 이름 글자가 보인다). 기준 화면 밖이면 검증이 보지 못한다
        if let Some(f) = sanitized.stats.fonts_missing.first() {
            let f = Fallback::with("font_missing", format!("{} of {}", sanitized.stats.fonts_missing.len(), f.chars().take(40).collect::<String>()));
            return done(self, package::rejected(env, &f, None, timings(sanitize_ms, 0), counts), None, &copy);
        }

        // 검증: 정제본을 토큰 주소로 내주고 숨은 대상에서 연다
        let (doc, files, scrolls) = sanitized.into_parts();
        dump("copy.html", &doc);
        let token = self.site.open_verification(&copy, doc, files);
        self.hybrid.issue(&token);
        let t = Instant::now();
        let verdict = match tokio::time::timeout(VERIFY_DEADLINE, self.verify_in_hidden_target(&copy, &token, &env, &reference)).await {
            Ok(r) => r,
            Err(_) => Err((Fallback::with("timeout", format!("{} s", VERIFY_DEADLINE.as_secs())), None)),
        };
        // 성공·실패·시간 초과 어느 쪽이든 열어 둔 숨은 대상을 닫는다(시간 초과는 위 미래가 잘려 나가므로 여기서 닫아야 한다)
        self.close_tracked_targets().await;
        let verify_ms = t.elapsed().as_millis() as u64;
        // 정제본은 토큰과 함께 메모리에서 거두어 저장에 쓴다
        let taken = self.site.take_verification(&token);
        drop(reference);
        let built = match (verdict, taken) {
            (Ok(metrics), Some((doc, files))) => {
                let ssim = metrics.ssim_view;
                let b = package::accepted_parts(doc, files, scrolls, counts, env, metrics, timings(sanitize_ms, verify_ms));
                return done(self, b, Some(ssim), &copy);
            }
            (Ok(_), None) => package::rejected(env, &Fallback::new("verification_lost"), None, timings(sanitize_ms, verify_ms), counts),
            (Err((f, m)), _) => {
                let ssim = m.as_ref().map(|m| m.ssim_view);
                let b = package::rejected(env, &f, m, timings(sanitize_ms, verify_ms), counts);
                return done(self, b, ssim, &copy);
            }
        };
        done(self, built, None, &copy);
    }

    /// 숨은 대상을 만들어 정제본을 열고 같은 자리에서 화면을 찍어 견준다. 대상은 만들어지는 대로 추적 목록에 오르므로, 이 함수가 어디서 끝나든(시간 초과로 잘려도)
    /// 부른 쪽이 `close_tracked_targets`로 닫는다. 실패하면 이유와 (있으면) 그때까지의 수치.
    async fn verify_in_hidden_target(&self, copy: &str, token: &str, env: &Env, reference: &Reference) -> Result<Metrics, (Fallback, Option<Metrics>)> {
        // 복사본이 보일 확대 단계의 호스트에서 연다(`Meta::zoom`): 그 호스트의 배율로 그려져야 보일 모습과 견준다. 배율이 살아 있던 탭과 같은지는 열고 나서 잰다
        let zoom = self.store.meta(copy).and_then(|m| m.zoom);
        let prefix = self.site.verification_prefix(copy, token, zoom);
        let url = format!("{prefix}index");
        // 빈 화면으로 열고 붙어서 시간을 세운 뒤(`run_in_target`) 정제본으로 이동한다: 처음부터 정제본으로 열면 붙기 전에 문서가 불러와져 애니메이션이 흐르고
        // (`Animation.setPlaybackRate` 0이 늦게 걸린다) 동결 때보다 나중 순간을 찍는다. 시험(Fetch 서버)과 제품(스킴 핸들러)이 같은 차례로 연다
        let Some(tid) = self.create_hidden_target(BLANK_MARK, VERIFY_DEADLINE).await else { return Err((Fallback::new("target_failed"), None)) };
        self.run_in_target(&tid, &url, &prefix, env, reference).await
    }

    /// 숨은 대상을 만든다. 요청은 따로 띄운 작업이 보내므로, 기다리다 마감(`wait`)이 지나거나 이 미래가 잘려도 **뒤늦게 도착한 답의 대상을 그 작업이 닫는다**
    /// (만든 쪽이 기다리기를 그만뒀는지는 `Abandon`이 알린다). 답이 오면 대상은 곧바로 추적 목록에 오른다.
    pub(crate) async fn create_hidden_target(&self, url: &str, wait: Duration) -> Option<String> {
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        let abandoned = Arc::new(AtomicBool::new(false));
        let _guard = Abandon(abandoned.clone());
        let (cdp, v, url) = (self.cdp.clone(), self.hybrid.clone(), url.to_string());
        self.rt.spawn(async move {
            let made = cdp.browser("Target.createTarget", json!({ "url": url, "hidden": true })).await;
            let Some(tid) = made.ok().and_then(|r| r.get("targetId").and_then(Value::as_str).map(String::from)) else { return };
            v.track(&tid);
            if abandoned.load(Ordering::SeqCst) || v.shutdown.load(Ordering::SeqCst) {
                close_target(&cdp, &v, &tid).await;
                return;
            }
            // 받는 쪽이 이 사이에 그만뒀어도 대상은 추적 중이라 그쪽의 정리(`close_tracked_targets`)가 닫는다
            let _ = tx.send(tid);
        });
        tokio::time::timeout(wait, rx).await.ok()?.ok()
    }

    /// 추적 중인 숨은 대상을 모두 닫는다(없으면 아무것도 하지 않는다). 닫기가 실패한 것은 목록에 남아 다음 일감이나 종료 때 다시 닫는다.
    async fn close_tracked_targets(&self) {
        for tid in self.hybrid.tracked() {
            close_target(&self.cdp, &self.hybrid, &tid).await;
        }
    }

    /// 추적 중인 것에 더해, 추적하지 못한 채 남은 우리의 숨은 대상(만들기 답이 시간 초과 뒤에 왔다)도 브라우저의 대상 목록에서 찾아 닫는다.
    async fn close_all_hidden_targets(&self) {
        self.close_tracked_targets().await;
        sweep_orphans(&self.cdp, &self.hybrid, |u| self.site.verification_token(u)).await;
    }

    async fn run_in_target(
        &self, tid: &str, url: &str, prefix: &str, env: &Env, reference: &Reference,
    ) -> Result<Metrics, (Fallback, Option<Metrics>)> {
        let fail = |f: Fallback| (f, None);
        // 마감에 걸려 이 미래가 잘리면 막는 스레드의 비교도 곧 접는다
        let stop = Arc::new(AtomicBool::new(false));
        let _abandon = Abandon(stop.clone());
        let mut events = self.cdp.subscribe();
        let attached = self.cdp.browser("Target.attachToTarget", json!({ "targetId": tid, "flatten": true })).await;
        let Some(sess) = attached.ok().and_then(|v| v.get("sessionId").and_then(Value::as_str).map(String::from)) else { return Err(fail(Fallback::new("target_failed"))) };
        let c = &self.cdp;
        for (m, p) in [
            ("Page.enable", json!({})),
            ("Network.enable", json!({})),
            // 정제본에는 스크립트가 없지만(그리고 CSP가 막지만) 한 겹 더: 이 대상에서는 페이지 스크립트가 돌지 않는다
            ("Emulation.setScriptExecutionDisabled", json!({ "value": true })),
            ("Emulation.setDeviceMetricsOverride", json!({ "width": env.vw, "height": env.vh, "deviceScaleFactor": env.dpr, "mobile": false })),
            ("Emulation.setEmulatedMedia", json!({ "features": [{ "name": "prefers-color-scheme", "value": if env.dark { "dark" } else { "light" } }] })),
            // 복사본은 동결 때 돌던 애니메이션을 그 순간부터 이어 돌린다(`js::HYBRID_CAPTURE`의 시작 시각 표지). 이 대상에서는 시간을 세워 그 순간 그대로를 찍는다:
            // 불러오는 동안 흐른 시간만큼 앞서 간 화면이 기준 화면과 어긋나지 않게(예전에는 모든 애니메이션을 끄고 지금 값을 박아 같은 순간을 그렸다)
            ("Animation.enable", json!({})),
            ("Animation.setPlaybackRate", json!({ "playbackRate": 0 })),
        ] {
            if c.page(&sess, m, p).await.is_err() {
                return Err(fail(Fallback::with("target_failed", m)));
            }
        }
        // 응답을 가로채는 구현(시험)은 붙은 뒤에 켜야 첫 요청을 놓치지 않는다. 이동은 위의 설정(시간 세우기 …)이 모두 걸린 뒤에 시작한다
        if (self.server.attach_before_navigate() && self.server.attach(c, &sess).await.is_err()) || c.page(&sess, "Page.navigate", json!({ "url": url })).await.is_err() {
            return Err(fail(Fallback::new("target_failed")));
        }
        let eval = |expr: String| {
            let sess = sess.clone();
            async move {
                let r = c.page(&sess, "Runtime.evaluate", json!({ "expression": expr, "returnByValue": true, "awaitPromise": true })).await.ok()?;
                if r.get("exceptionDetails").is_some() {
                    return None;
                }
                r.pointer("/result/value").cloned()
            }
        };
        // 다 불러올 때까지(이 함수 전체가 `VERIFY_DEADLINE`에 묶여 있다)
        loop {
            let at = format!("document.readyState==='complete'&&location.href.startsWith({})", js::js_str(prefix));
            if eval(at).await == Some(json!(true)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // 브라우저 쪽 확대(Cmd +/-)는 사이트(호스트)별이다. 이 대상은 사용자에게 보일 복사본과 같은 주소라 복사본이 보일 배율로 그려진다.
        // 살아 있던 탭과 배율이 다르면 복사본은 다른 CSS 너비로 다시 배치되어 보이므로 통과시키지 않는다(이미지 복사본은 그림이라 배치가 바뀌지 않는다).
        let Some(zh) = c.page(&sess, "Page.getLayoutMetrics", json!({})).await.ok().map(|lm| crate::freeze::page_zoom(&lm)) else {
            return Err(fail(Fallback::with("target_failed", "layout metrics")));
        };
        if (zh - env.page_zoom).abs() > 0.01 {
            return Err(fail(Fallback::with("zoom_mismatch", format!("live {:.2} copy {:.2}", env.page_zoom, zh))));
        }
        if (zh - 1.0).abs() > 0.001 {
            // 확대된 대상에서는 `setDeviceMetricsOverride`의 크기가 화면 단위이고 화면 배율에 확대 배율이 다시 곱해진다: 살아 있던 탭과 같은 CSS 뷰포트·devicePixelRatio로 맞춘다.
            // 크기는 살아 있던 화면 사진의 픽셀 크기(화면 배율로 나눈 것)로 정한다: `innerWidth`·`innerHeight`는 정수로 반올림된 CSS px라 배율을 곱해 되돌리면
            // 1px 어긋날 수 있다(125%에서 창 657px → innerHeight 526 → 657.5px → 658px로 그려져 `size_mismatch`). 사진 크기를 못 읽으면 예전처럼 CSS 뷰포트로 셈한다
            let screen = env.dpr / zh;
            let (w, h) = png_size(&reference.view).map(|(w, h)| (f64::from(w) / screen, f64::from(h) / screen)).unwrap_or((env.vw as f64 * zh, env.vh as f64 * zh));
            let p = json!({ "width": w.round(), "height": h.round(), "deviceScaleFactor": screen, "mobile": false });
            if c.page(&sess, "Emulation.setDeviceMetricsOverride", p).await.is_err() {
                return Err(fail(Fallback::with("target_failed", "zoom")));
            }
        }
        // 늘 보이는 스크롤바(마우스를 쓰는 맥)가 자리를 차지하던 살아 있는 탭은 스크롤바를 숨겨도 그 자리가 남았다(동결의 임대가 묶었다: `freeze::quiet::GUTTER`).
        // 숨기기 전에 이 대상도 같은 자리를 묶어 복사본이 살아 있던 페이지(와 사용자 창의 복사본)와 같은 폭으로 배치되게 한다
        // 안쪽 상자는 뒤에서 막대 자리를 따로 맞춘다(아래). 그 전에 상자들이 저절로 살아 있던 크기로 배치되는지 본다: 맞출 때 묶는 크기는 복사본 상자가 사용자 창에서
        // 다른 크기로 배치되는 차이를 가린다. 뷰포트 밖까지 찍기 전이라 이 대상의 안쪽 막대도 아직 자리를 차지한다
        let boxes = reference.strip_boxes.as_array().filter(|b| !b.is_empty());
        if boxes.is_some() {
            let check = eval(format!("({})({})", js::HYBRID_SCROLLER_CHECK, reference.strip_boxes)).await;
            match check.as_ref().and_then(Value::as_i64) {
                Some(-1) => {}
                Some(i) => return Err(fail(Fallback::with("size_mismatch", format!("scroller {i}")))),
                None => return Err(fail(Fallback::with("target_failed", "scroller check"))),
            }
        }
        let gutter = format!("(() => {{ const s = new CSSStyleSheet(); s.replaceSync(`html{{${{{}}}}}`); document.adoptedStyleSheets = [...document.adoptedStyleSheets, s]; return true; }})()", crate::freeze::quiet::GUTTER);
        // 살아 있던 화면의 기준 사진에는 스크롤바가 찍히지 않았다: 이 대상만 스크롤바가 그려져 화면 오른쪽 끝이 다르게 보이지 않게 한다(내용이 아니다)
        if eval(gutter).await.is_none() || c.page(&sess, "Emulation.setScrollbarsHidden", json!({ "hidden": true })).await.is_err() {
            return Err(fail(Fallback::with("target_failed", "Emulation.setScrollbarsHidden")));
        }
        // 스크롤바를 숨기는 설정은 그림을 한 장 찍어야 배치에 반영된다(그 전에는 스크롤바 자리 15px가 남은 배치다). 자리가 사라질 때까지 짧게 기다린다
        for _ in 0..4 {
            let _ = c.page(&sess, "Page.captureScreenshot", super::capture::frame_nudge()).await;
            if eval(super::capture::GUTTER_JS.to_string()).await.and_then(|v| v.as_f64()).is_none_or(|g| g <= 0.0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        // 안쪽 상자의 늘 보이는 막대 자리도 살아 있던 탭처럼 남긴다: 창이 없는 이 대상은 뷰포트 밖까지 찍으면 안쪽 막대가 겹치는 막대로 바뀌어(실측, 바뀌는 때가 늦기도 하고
        // `::-webkit-scrollbar`도 듣지 않는다) 상자가 막대 폭만큼 넓거나 낮게 배치됐다. 바뀔 때까지 짧게 기다린 뒤, 바뀐 상자에만 살아 있던 상자 크기와 막대만큼 더한 안쪽 여백을
        // 붙여 같은 내용 영역을 만든다(아직 막대가 자리를 차지하는 상자에 붙이면 막대 폭을 두 번 뺀다). 막대 띠는 견주지 않는다(`compare::Strips`)
        if let Some(boxes) = boxes {
            let bars_js = format!("({})({})", js::HYBRID_SCROLLER_BARS, reference.strip_boxes);
            let mut bars = Value::Null;
            for _ in 0..4 {
                bars = eval(bars_js.clone()).await.unwrap_or(Value::Null);
                let overlay = |b: &Value| b.as_array().is_some_and(|a| a.iter().all(|t| t.as_f64() == Some(0.0)));
                if bars.as_array().is_some_and(|a| a.iter().all(overlay)) {
                    break;
                }
                let _ = c.page(&sess, "Page.captureScreenshot", super::capture::frame_nudge()).await;
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            let mut room = String::new();
            for (i, b) in boxes.iter().enumerate() {
                let thick = |k: usize| bars.get(i).and_then(|t| t.get(k)).and_then(Value::as_f64);
                let (Some(v), Some(h)) = (thick(0), thick(1)) else { return Err(fail(Fallback::with("size_mismatch", format!("scroller {i}")))) };
                let live = (b.get(3).and_then(Value::as_bool) == Some(true), b.get(4).and_then(Value::as_bool) == Some(true));
                if v == 0.0 && h == 0.0 {
                    room += reference.strip_room.get(i).map_or("", String::as_str);
                } else if (v > 0.0, h > 0.0) != live {
                    return Err(fail(Fallback::with("size_mismatch", format!("scroller {i}"))));
                }
            }
            let adopt = format!("(() => {{ const s = new CSSStyleSheet(); s.replaceSync({}); document.adoptedStyleSheets = [...document.adoptedStyleSheets, s]; return true; }})()", js::js_str(&room));
            if !room.is_empty() && eval(adopt).await.is_none() {
                return Err(fail(Fallback::with("target_failed", "scroller room")));
            }
        }
        let settled = eval(js::HYBRID_SETTLE.to_string()).await;
        let broken = settled.as_ref().and_then(|v| v["broken"].as_u64()).unwrap_or(0);
        let Some(at) = eval(format!("({})({},{})", js::HYBRID_APPLY_SCROLL, env.scroll_x, env.scroll_y)).await else { return Err(fail(Fallback::new("target_failed"))) };
        let (gx, gy) = (at["x"].as_i64().unwrap_or(-1), at["y"].as_i64().unwrap_or(-1));
        if (gy - env.scroll_y).abs() > 2 || (gx - env.scroll_x).abs() > 2 {
            return Err(fail(Fallback::with("scroll_mismatch", format!("want {},{} got {gx},{gy}", env.scroll_x, env.scroll_y))));
        }
        // 살아 있던 페이지가 숨긴 글이 복사본에 보이면 통과시키지 않는다: 그림 비교는 기준 화면(뷰포트, 문서 위쪽 일부)만 보므로 그 아래에서 펼쳐진 메뉴·숨은 칸은 놓친다.
        // 글 전체의 줄 해시를 견준다(살아 있던 글에 없던 줄이 하나라도 있으면). 복사본에 빠진 줄은 여기서 보지 않는다(그림 비교와 정제의 몫이다)
        let shown = eval(js::HYBRID_TEXT_LINES.to_string()).await;
        let Some(shown) = shown.as_ref().and_then(Value::as_array) else { return Err(fail(Fallback::with("target_failed", "text lines"))) };
        let extra = extra_lines(&reference.lines, shown.iter().filter_map(Value::as_str));
        if extra > 0 {
            return Err(fail(Fallback::with("hidden_text_shown", format!("{extra} lines"))));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;

        let shot = |params: Value| {
            let sess = sess.clone();
            async move { c.page(&sess, "Page.captureScreenshot", params).await.ok().and_then(|v| v.get("data").and_then(Value::as_str).and_then(|d| base64_decode(d))) }
        };
        let mut metrics = Metrics { ssim_view: 0.0, mae_view: 0.0, worst_patch_view: 0.0, bad_patches_view: 0.0, full: None, excluded_view: 0.0 };
        let Some(view) = shot(json!({ "format": "png" })).await else { return Err(fail(Fallback::new("screenshot_failed"))) };
        dump("live-view.png", &reference.view);
        dump("copy-view.png", &view);
        // 숨은 대상이 어느 색 공간으로 찍는지(시스템 기본 디스플레이를 따른다. 창이 있는 탭은 그 창이 있는 디스플레이를 따라 다를 수 있다)
        let copy_space = compare::Space::from_p3(eval("matchMedia('(color-gamut: p3)').matches".to_string()).await == Some(json!(true)));
        crate::trace::log(format!("hybrid: verify colour spaces live={:?} copy={:?}", reference.live, copy_space));
        let (live, live2, live_space, strips, cancel) = (reference.view.clone(), reference.view2.clone(), reference.live, reference.view_strips.clone(), stop.clone());
        let cmp = tokio::task::spawn_blocking(move || compare::compare_masked(&live, live2.as_deref().map(Vec::as_slice), &view, live_space, copy_space, &strips, &cancel))
            .await
            .map_err(|_| fail(Fallback::new("compare_failed")))?;
        let cmp = match cmp {
            Ok(c) => c,
            Err(Unfit::Size { live, copy }) => return Err(fail(Fallback::with("size_mismatch", format!("view {}x{} vs {}x{}", live.0, live.1, copy.0, copy.1)))),
            Err(Unfit::Gamut { clipped, of }) => return Err(fail(Fallback::with("gamut_clipped", format!("view {clipped} of {of} px")))),
            Err(Unfit::Decode | Unfit::Cancelled) => return Err(fail(Fallback::new("compare_failed"))),
        };
        metrics.ssim_view = cmp.ssim;
        metrics.mae_view = cmp.mae;
        metrics.worst_patch_view = cmp.worst_patch;
        metrics.bad_patches_view = cmp.bad_patches;
        metrics.excluded_view = cmp.excluded;
        if cmp.dynamic > 0.0 {
            crate::trace::log(format!("hybrid: verify view changed between reference shots {:.3} excluded {:.3} unmatched {:.3}", cmp.dynamic, cmp.excluded, cmp.masked_bad));
        }
        if let Err(why) = compare::passes(&cmp) {
            return Err((Fallback::with(why, format!("view ssim {:.3} mae {:.2} patch {:.2}{}", cmp.ssim, cmp.mae, cmp.worst_patch, broken_note(broken))), Some(metrics)));
        }
        if let Some((full_png, h)) = &reference.full {
            // `clip`은 확대 배율이 곱해진 화면 단위다(`freeze::tile_params`)
            let params = json!({ "format": "png", "captureBeyondViewport": true, "clip": { "x": 0, "y": 0, "width": env.vw as f64 * zh, "height": f64::from(*h) * zh, "scale": 1 } });
            let Some(full) = shot(params).await else { return Err((Fallback::new("screenshot_failed"), Some(metrics))) };
            dump("live-full.png", full_png);
            dump("copy-full.png", &full);
            let (live, live2, live_space, strips, cancel) = (full_png.clone(), reference.full2.clone(), reference.live, reference.full_strips.clone(), stop.clone());
            let cmp = tokio::task::spawn_blocking(move || compare::compare_masked(&live, live2.as_deref().map(Vec::as_slice), &full, live_space, copy_space, &strips, &cancel))
                .await
                .map_err(|_| (Fallback::new("compare_failed"), Some(metrics.clone())))?;
            let cmp = match cmp {
                Ok(c) => c,
                Err(Unfit::Size { live, copy }) => return Err((Fallback::with("size_mismatch", format!("full {}x{} vs {}x{}", live.0, live.1, copy.0, copy.1)), Some(metrics))),
                Err(Unfit::Gamut { clipped, of }) => return Err((Fallback::with("gamut_clipped", format!("full {clipped} of {of} px")), Some(metrics))),
                Err(Unfit::Decode | Unfit::Cancelled) => return Err((Fallback::new("compare_failed"), Some(metrics))),
            };
            metrics.full = Some(FullMetrics { ssim: cmp.ssim, mae: cmp.mae, worst_patch: cmp.worst_patch, bad_patches: cmp.bad_patches, h: *h, excluded: cmp.excluded });
            if let Err(why) = compare::passes(&cmp) {
                return Err((Fallback::with(why, format!("full ssim {:.3} mae {:.2} patch {:.2}", cmp.ssim, cmp.mae, cmp.worst_patch)), Some(metrics)));
            }
        }
        // 정제본을 그리는 동안 복사본 경로 밖으로 나간 요청이 하나라도 있으면 통과시키지 않는다
        while let Ok(ev) = events.try_recv() {
            if ev.session.as_deref() != Some(sess.as_str()) || ev.method != "Network.requestWillBeSent" {
                continue;
            }
            let u = ev.params.pointer("/request/url").and_then(Value::as_str).unwrap_or("");
            if !(u.starts_with(prefix) || u.starts_with("data:") || u.starts_with("blob:") || u.starts_with("about:")) {
                return Err((Fallback::new("external_request"), Some(metrics)));
            }
        }
        Ok(metrics)
    }
}

/// 로그에 남길 이유: 코드만. 수치로만 이뤄진 이유(화면 비교 문턱 `view ssim 0.947 mae 2.52 patch 0.52`, 스크롤이 어긋난 자리, 화면 크기, 마감·크기 한도)만 그 수치를 붙인다
/// (페이지에서 온 글자가 섞이지 않는 값이다. 코드가 만든 글이 아닌 보충은 영숫자와 `" .(),-"`만 남아 있을 때만 붙는다).
/// 복사본의 글 줄(해시) 가운데 살아 있던 글에 없던 줄의 수. 같은 줄이 여러 번이면 그 수까지 견준다.
fn extra_lines<'a>(live: &[String], copy: impl Iterator<Item = &'a str>) -> usize {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for l in live {
        *left.entry(l.as_str()).or_default() += 1;
    }
    copy.filter(|l| match left.get_mut(l) {
        Some(n) if *n > 0 => {
            *n -= 1;
            false
        }
        _ => true,
    })
    .count()
}

fn log_reason(reason: &str) -> String {
    let (code, detail) = reason.split_once(':').map_or((reason, ""), |(c, d)| (c, d.trim()));
    let numeric = matches!(code, "hidden_text_shown" | "ssim" | "mae" | "missing_block" | "patches" | "scroll_mismatch" | "zoom_mismatch" | "size_mismatch" | "gamut_clipped" | "capture_deadline" | "mhtml_too_large" | "document_too_large" | "fullpage_reference_failed");
    if numeric && !detail.is_empty() && detail.chars().all(|c| c.is_ascii_alphanumeric() || " .(),-".contains(c)) {
        format!("{code}({})", detail.replace(' ', "_"))
    } else {
        code.to_string()
    }
}

/// 개발용: `TR_HYBRID_DUMP`(폴더)가 있으면 검증에 쓴 그림과 정제본을 그 폴더에 쓴다(어긋난 곳을 눈으로 보는 용도). 디버그 빌드에서만 있다:
/// 제품 빌드는 환경 변수와 상관없이 사용자 페이지의 사진·글을 디스크에 남기지 않는다.
#[cfg(debug_assertions)]
fn dump(name: &str, bytes: &[u8]) {
    if let Some(dir) = std::env::var_os("TR_HYBRID_DUMP") {
        let _ = dump_to(std::path::Path::new(&dir), name, bytes);
    }
}

/// 쓰는 것은 정제하기 전의 페이지 글과 화면 그대로라 이 컴퓨터의 다른 사용자가 읽지 못하게 한다: 새로 만드는 폴더는 0700, 파일은 0600(이미 있던 파일도 쓰기 전에 0600으로 바꾼다).
/// 이미 있던 폴더의 권한은 건드리지 않는다(사용자가 고른 폴더일 수 있다).
#[cfg(any(debug_assertions, all(test, unix)))]
fn dump_to(dir: &std::path::Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut db = std::fs::DirBuilder::new();
    db.recursive(true);
    let mut oo = std::fs::OpenOptions::new();
    oo.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        db.mode(0o700);
        oo.mode(0o600);
    }
    db.create(dir)?;
    let mut f = oo.open(dir.join(name))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(bytes)
}

#[cfg(not(debug_assertions))]
fn dump(_: &str, _: &[u8]) {}

fn broken_note(n: u64) -> String {
    if n > 0 { format!(" ({n} broken images)") } else { String::new() }
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, s).ok()
}

/// PNG의 (너비, 높이) 픽셀: 서명 뒤 첫 덩어리(IHDR)에서 읽는다. PNG가 아니면 None.
fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || &b[..8] != b"\x89PNG\r\n\x1a\n" || &b[12..16] != b"IHDR" {
        return None;
    }
    let n = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    Some((n(16), n(20))).filter(|(w, h)| *w > 0 && *h > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reference_size_is_read_from_the_png_header() {
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(1280, 657)).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        assert_eq!(png_size(&png), Some((1280, 657)));
        assert_eq!(png_size(b"not a png at all, not a png at all"), None);
        assert_eq!(png_size(&png[..20]), None);
    }

    /// 개발용 덤프는 정제하기 전의 글과 화면이라 만드는 폴더는 0700, 파일은 0600이다(이미 있던 느슨한 파일도 쓰기 전에 좁힌다).
    #[cfg(unix)]
    #[test]
    fn debug_dumps_are_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("trcore-dump-{}-{}", std::process::id(), crate::util::new_id()));
        let dir = base.join("nested");
        dump_to(&dir, "live.html", b"<p>secret</p>").unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&base), mode(&dir), mode(&dir.join("live.html"))), (0o700, 0o700, 0o600));
        std::fs::set_permissions(dir.join("live.html"), std::fs::Permissions::from_mode(0o644)).unwrap();
        dump_to(&dir, "live.html", b"<p>again</p>").unwrap();
        assert_eq!((mode(&dir.join("live.html")), std::fs::read(dir.join("live.html")).unwrap()), (0o600, b"<p>again</p>".to_vec()));
        std::fs::remove_dir_all(&base).unwrap();
    }
    use crate::controller::Controller;
    use crate::fakebrowser::{FakeBrowser, Reply};
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;
    use std::sync::atomic::AtomicUsize;

    async fn start() -> (FakeBrowser, Controller) {
        let (fb, link) = FakeBrowser::new();
        let data = std::env::temp_dir().join(format!("trcore-verify-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = Settings { data_dir: data, auto: false, grace_ms: 0, tick_ms: 50, dwell_revive_ms: 0, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        (fb, ctl)
    }

    async fn until(f: impl Fn() -> bool, secs: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        f()
    }

    /// 만들기 답이 마감 뒤에 도착해도 그 숨은 대상은 도착하는 순간 닫힌다(예전에는 아무도 모르는 채 남았다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_target_whose_creation_reply_lands_after_the_deadline_is_closed_on_arrival() {
        let (fb, ctl) = start().await;
        let create_id = Arc::new(Mutex::new(None::<u64>));
        let c = create_id.clone();
        fb.set_hook(move |r| {
            if r.method == "Target.createTarget" {
                *c.lock().unwrap() = Some(r.id);
                return Some(Reply::Pending);
            }
            None
        });
        let made = ctl.0.create_hidden_target("about:blank", Duration::from_millis(200)).await;
        assert!(made.is_none(), "the deadline passed before the reply");
        assert_eq!(ctl.hybrid_targets(), TargetCounts { created: 0, closed: 0, open: 0 });
        let id = create_id.lock().unwrap().expect("the request was sent");
        fb.complete(id, Reply::Ok(json!({ "targetId": "HID1" })));
        let f = fb.clone();
        assert!(until(move || f.calls("Target.closeTarget").iter().any(|r| r.params["targetId"] == "HID1"), 5).await, "the late target was never closed");
        let c2 = ctl.clone();
        assert!(until(move || c2.hybrid_targets() == TargetCounts { created: 1, closed: 1, open: 0 }, 5).await, "{:?}", ctl.hybrid_targets());
        ctl.stop();
    }

    /// 만들기 답이 시간 초과(30초) 뒤에야 오거나 끝내 오지 않아 대상 번호를 모르는 채 남은 숨은 대상은, 다음 일감과 종료 때 대상 목록에서 검증 경로 주소로 알아보고 닫는다.
    /// 사용자의 탭과 그 밖의 대상(동결 화면 포함)은 건드리지 않는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_untracked_hidden_target_is_found_in_the_target_list_and_closed_by_the_next_job_and_at_shutdown() {
        use crate::page_server::FETCH_BASE;
        let (fb, ctl) = start().await;
        let listed = Arc::new(Mutex::new(vec![("LEAK1".to_string(), format!("{FETCH_BASE}c1/v/tok123/index"))]));
        ctl.0.hybrid.issue("tok123");
        ctl.0.hybrid.issue("tok456");
        let l = listed.clone();
        fb.set_hook(move |r| match r.method.as_str() {
            "Target.createTarget" => Some(Reply::Pending),
            "Target.getTargets" => {
                let mut infos: Vec<Value> = l.lock().unwrap().iter().map(|(id, url)| json!({ "targetId": id, "url": url, "type": "other" })).collect();
                infos.push(json!({ "targetId": "USER1", "url": "https://a.test/v/x/", "type": "page" }));
                // 같은 검증 주소(우리가 낸 토큰)를 연 사용자의 탭: 종류가 `page`라 닫지 않는다
                infos.push(json!({ "targetId": "USER2", "url": format!("{FETCH_BASE}c1/v/tok123/index"), "type": "page" }));
                infos.push(json!({ "targetId": "USER3", "url": BLANK_MARK, "type": "page" }));
                // 탭 종류가 아니어도 우리가 내지 않은 토큰이면 우리 것이 아니다
                infos.push(json!({ "targetId": "OTHER1", "url": format!("{FETCH_BASE}c1/v/not-ours/index"), "type": "other" }));
                infos.push(json!({ "targetId": "FROZEN1", "url": format!("{FETCH_BASE}c1/?u=https%3A%2F%2Fa.test%2F"), "type": "page" }));
                Some(Reply::Ok(json!({ "targetInfos": infos })))
            }
            "Target.closeTarget" => {
                let id = r.params["targetId"].as_str().unwrap_or("").to_string();
                l.lock().unwrap().retain(|(t, _)| *t != id);
                Some(Reply::Ok(json!({ "success": true })))
            }
            _ => None,
        });
        // 만들기 답이 오지 않는다: 아무것도 추적하지 못했다
        assert!(ctl.0.create_hidden_target("about:blank", Duration::from_millis(100)).await.is_none());
        assert_eq!(ctl.hybrid_targets(), TargetCounts { created: 0, closed: 0, open: 0 });
        // 다음 일감이 시작할 때(`close_all_hidden_targets`) 목록에서 찾아 닫는다
        ctl.0.close_all_hidden_targets().await;
        let closed: Vec<String> = fb.calls("Target.closeTarget").iter().map(|r| r.params["targetId"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(closed, vec!["LEAK1".to_string()], "only our verification target, not the user's tab or the frozen page");
        assert_eq!(ctl.hybrid_targets(), TargetCounts { created: 1, closed: 1, open: 0 });
        assert!(listed.lock().unwrap().is_empty());
        // 종료 때도 같다
        listed.lock().unwrap().push(("LEAK2".to_string(), format!("{FETCH_BASE}c2/v/tok456/index")));
        ctl.0.hybrid_shutdown();
        let f = fb.clone();
        assert!(until(move || f.calls("Target.closeTarget").iter().any(|r| r.params["targetId"] == "LEAK2"), 5).await, "the shutdown sweep never closed it");
        assert!(fb.calls("Target.closeTarget").iter().all(|r| !["USER1", "USER2", "USER3", "OTHER1", "FROZEN1"].contains(&r.params["targetId"].as_str().unwrap_or(""))), "{:?}", fb.calls("Target.closeTarget").iter().map(|r| r.params["targetId"].clone()).collect::<Vec<_>>());
        ctl.stop();
    }

    /// 닫기가 실패하면 (한 번 더 해 보고) 닫힌 것으로 세지 않고 추적하며, 다음에 닫기가 되면 그때 센다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_target_counts_as_closed_only_when_closing_succeeds_and_failures_stay_tracked() {
        let (fb, ctl) = start().await;
        let close_ok = Arc::new(AtomicBool::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let (ok, n) = (close_ok.clone(), attempts.clone());
        fb.set_hook(move |r| match r.method.as_str() {
            "Target.createTarget" => Some(Reply::Ok(json!({ "targetId": "HID2" }))),
            "Target.closeTarget" => {
                n.fetch_add(1, Ordering::SeqCst);
                Some(if ok.load(Ordering::SeqCst) { Reply::Ok(json!({ "success": true })) } else { Reply::Err("renderer is busy".into()) })
            }
            _ => None,
        });
        let tid = ctl.0.create_hidden_target("about:blank", Duration::from_secs(3)).await;
        assert_eq!(tid.as_deref(), Some("HID2"));
        assert_eq!(ctl.hybrid_targets(), TargetCounts { created: 1, closed: 0, open: 1 });
        ctl.0.close_tracked_targets().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "one retry");
        assert_eq!(ctl.hybrid_targets(), TargetCounts { created: 1, closed: 0, open: 1 }, "a failed close is not counted and the target stays tracked");
        close_ok.store(true, Ordering::SeqCst);
        ctl.0.close_tracked_targets().await;
        assert_eq!(ctl.hybrid_targets(), TargetCounts { created: 1, closed: 1, open: 0 });
        // 이미 없는 대상을 닫으라는 오류는 닫힌 것이다
        fb.set_hook(|r| match r.method.as_str() {
            "Target.createTarget" => Some(Reply::Ok(json!({ "targetId": "HID3" }))),
            "Target.closeTarget" => Some(Reply::Err("No target with given id found".into())),
            _ => None,
        });
        ctl.0.create_hidden_target("about:blank", Duration::from_secs(3)).await.unwrap();
        ctl.0.close_tracked_targets().await;
        assert_eq!(ctl.hybrid_targets(), TargetCounts { created: 2, closed: 2, open: 0 });
        ctl.stop();
    }

    /// 닫지 못한 대상은 종료(`stop`) 때 다시 닫는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_target_that_could_not_be_closed_is_closed_again_at_shutdown() {
        let (fb, ctl) = start().await;
        let close_ok = Arc::new(AtomicBool::new(false));
        let ok = close_ok.clone();
        fb.set_hook(move |r| match r.method.as_str() {
            "Target.createTarget" => Some(Reply::Ok(json!({ "targetId": "HID4" }))),
            "Target.closeTarget" => Some(if ok.load(Ordering::SeqCst) { Reply::Ok(json!({})) } else { Reply::Err("busy".into()) }),
            _ => None,
        });
        ctl.0.create_hidden_target("about:blank", Duration::from_secs(3)).await.unwrap();
        ctl.0.close_tracked_targets().await;
        assert_eq!(ctl.hybrid_targets().open, 1);
        close_ok.store(true, Ordering::SeqCst);
        ctl.0.hybrid_shutdown();
        let c = ctl.clone();
        assert!(until(move || c.hybrid_targets() == TargetCounts { created: 1, closed: 1, open: 0 }, 5).await, "{:?}", ctl.hybrid_targets());
        ctl.stop();
    }
}

