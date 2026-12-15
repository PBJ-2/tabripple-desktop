//! 복사본을 보는 동안 진짜 주소를 데운다(`Prewarm`): 복사본을 `Settings::prewarm_after_ms` 넘게 보고 있으면 같은 주소를 숨은 대상(탭도 창도 소리도 없다)에서 미리 불러
//! 연결·HTTP 캐시·사이트 렌더러를 데운다. 되살림은 탭을 그 자리에서 진짜 주소로 옮기고(덮개는 그대로), 새 문서가 그려지면 숨은 대상을 닫는다.
//! 복사본을 떠나거나(탭 전환·닫기·창이 가려짐), 제한 시간(`prewarm_max_ms`)이 지나거나, 메모리가 모자라거나, 앱이 끝나면 닫는다.
//!    - 탭 몫이 아니다: 숨은 대상은 종류가 `other`라 탭 표에 오르지 않고, 얼리거나 버리거나 세지 않는다. 숨은 대상의 목록은 검증기(`hybrid::Verifier`)의 것과 따로 쥔다
//!      (검증이 끝날 때마다 "열린 숨은 대상을 모두 닫기"를 하므로 섞이면 데워 둔 것이 닫힌다).
//!    - 하지 않는 때: 원래 주소가 http(s)가 아니다 · 양식 전송(POST)의 결과다 · 재우지 않을 사이트·라이브 앱·문서 편집기다 · 시크릿·에이전트 문맥의 탭이다 · 에이전트가 쓰는 탭이다 · 메모리 예산을 넘었다.
//!    - 소리가 나지 않는다: 빈 화면으로 만들어 붙은 뒤 문서가 만들어질 때 미디어 재생·오디오·권한 요청을 막는 스크립트를 심고 나서 주소로 이동한다(못 심으면 데우지 않는다).
//!      숨은 대상은 불러오기가 2초 뒤에 시작하므로(실측) 데우기는 복사본을 보기 시작한 지 2.5초쯤 지나야 효과가 난다.
//!    - 한 복사본을 데우는 것은 `REPEAT_MS`에 한 번이다: 탭을 오가며 볼 때마다 사이트에 요청을 보내지 않는다.
//!    - 제품 기본은 끔이다(`Settings::prewarm_after_ms` = 0): 데우기는 사용자의 쿠키로 크롬이 보내지 않는 페이지 불러오기(문서·API·광고·통계)를 하고, 되살리면 같은 문서를 한 번 더 받는다.
//!      쿠키 없는 연결 데우기는 네트워크 분할이 달라 탭이 쓰지 못한다(설정 필드 설명). 시험과 개발용으로 켤 수 있게 남겨 둔다.
use crate::controller::Inner;
use crate::frozen_url;
use crate::hybrid::TargetCounts;
use crate::util::now_ms;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// 한꺼번에 데워 둘 탭의 수(창마다 보이는 탭이 하나씩이므로 창이 여럿일 때만 둘 이상이다).
const MAX_WARM: usize = 2;
/// 숨은 대상을 만들고 붙는 데 기다리는 최대 시간.
const SETUP_DEADLINE: Duration = Duration::from_secs(8);
/// 같은 복사본을 다시 데우기까지.
const REPEAT_MS: u64 = 60_000;
/// 빈 화면으로 만든 숨은 대상이 가진 표지. 만들기 답이 늦어 추적하지 못한 대상을 주소로 알아보는 데 쓴다.
/// (`about:blank`로 만들면 렌더러가 올라오지 않아 첫 명령이 영영 답하지 않았다(실측). 문서가 있는 `data:` 주소는 렌더러가 올라온다)
const BLANK_MARK: &str = "data:text/html,tabripple-prewarm";
/// 기억해 둘 데우기 시각의 수.
const WARMED_KEPT: usize = 256;
/// 숨은 대상의 문서가 만들어질 때 심는 스크립트: 소리가 나지 않게(미디어 재생을 막고 음소거, 소리를 내는 `AudioContext`는 멈춘다)와 권한 창이 뜨지 않게
/// (카메라·마이크·화면 공유·알림·위치 요청은 거절한다) 한다. `Emulation.setAutoplayPolicy`는 이 크로미움에 없다(실측: 명령을 찾을 수 없다고 답한다).
/// 크로미움의 자동 재생 정책(사용자 활성화가 있어야 소리 재생)도 숨은 대상에는 활성화가 없어 그대로 막는다.
const QUIET_SCRIPT: &str = r#"(() => {
  try {
    const mute = (m) => { try { m.muted = true; m.volume = 0; m.pause(); } catch (e) {} };
    HTMLMediaElement.prototype.play = function () { mute(this); return Promise.reject(new DOMException('blocked', 'NotAllowedError')); };
    for (const t of ['loadstart', 'play', 'playing']) addEventListener(t, (e) => { if (e.target instanceof HTMLMediaElement) mute(e.target); }, true);
    new MutationObserver((ms) => { for (const m of ms) for (const n of m.addedNodes) if (n.nodeType === 1 && n.matches('audio,video')) { n.removeAttribute('autoplay'); mute(n); } }).observe(document, { childList: true, subtree: true });
    for (const k of ['AudioContext', 'webkitAudioContext']) {
      const C = window[k];
      if (C) window[k] = class extends C { constructor(...a) { super(...a); try { this.suspend(); } catch (e) {} } resume() { return Promise.resolve(); } };
    }
    const no = () => Promise.reject(new DOMException('blocked', 'NotAllowedError'));
    if (navigator.mediaDevices) { navigator.mediaDevices.getUserMedia = no; navigator.mediaDevices.getDisplayMedia = no; }
    if (window.Notification) Notification.requestPermission = () => Promise.resolve('denied');
    if (navigator.geolocation) { navigator.geolocation.getCurrentPosition = (_, err) => { try { err && err({ code: 1, message: 'blocked' }); } catch (e) {} }; navigator.geolocation.watchPosition = () => 0; }
  } catch (e) {}
})()"#;

/// 데우는 중이거나 데워 둔 탭 하나.
struct Warm {
    target: String,
    started: Instant,
}

#[derive(Default)]
struct PwState {
    /// 탭 → 데워 둔 숨은 대상.
    by_tab: HashMap<String, Warm>,
    /// 만드는 중인 탭.
    starting: HashSet<String>,
    /// 만들어졌고 아직 닫히지 않은 숨은 대상과 만든 때(닫기가 성공해야 빠진다. 닫지 못한 것은 다음 주기와 종료 때 다시 닫는다).
    open: Vec<(String, Instant)>,
    /// 만들려고 한 주소와 표지(만들기 답이 시간 초과 뒤에 와서 추적하지 못한 대상을 목록에서 찾아 닫는 데 쓴다).
    issued: VecDeque<String>,
    /// 탭마다 보이게 된 횟수의 번호(떠나면 올려 예약된 데우기를 거둔다).
    views: HashMap<String, u64>,
    /// 복사본별로 마지막에 데운 시각(ms).
    warmed: HashMap<String, u64>,
    created: u64,
    closed: u64,
}

#[derive(Default)]
pub(crate) struct Prewarm {
    st: Mutex<PwState>,
    shutdown: AtomicBool,
}

impl Prewarm {
    pub(crate) fn targets(&self) -> TargetCounts {
        let st = self.st.lock().unwrap();
        TargetCounts { created: st.created, closed: st.closed, open: st.created.saturating_sub(st.closed) }
    }

    fn track(&self, tid: &str) {
        let mut st = self.st.lock().unwrap();
        if st.open.iter().any(|(t, _)| t == tid) {
            return;
        }
        st.open.push((tid.to_string(), Instant::now()));
        st.created += 1;
    }

    fn untrack(&self, tid: &str) {
        let mut st = self.st.lock().unwrap();
        if let Some(i) = st.open.iter().position(|(t, _)| t == tid) {
            st.open.remove(i);
            st.closed += 1;
        }
    }

    fn issue(&self, what: &str) {
        let mut st = self.st.lock().unwrap();
        st.issued.push_back(what.to_string());
        while st.issued.len() > 64 {
            st.issued.pop_front();
        }
    }
}

/// 숨은 대상 하나를 닫는다. 성공해야(이미 없다는 답 포함) 목록에서 뺀다. 두 번 해 보고도 안 되면 목록에 둔다(다음 주기·종료 때 다시 닫는다).
async fn close_target(cdp: &crate::cdp::Cdp, p: &Prewarm, tid: &str) -> bool {
    for _ in 0..2 {
        let r = tokio::time::timeout(Duration::from_secs(3), cdp.browser("Target.closeTarget", json!({ "targetId": tid }))).await;
        let gone = match &r {
            Ok(Ok(reply)) => reply.get("success") != Some(&json!(false)),
            Ok(Err(e)) => e.to_string().contains("No target with given id"),
            Err(_) => false,
        };
        if gone {
            p.untrack(tid);
            return true;
        }
    }
    crate::trace::log("prewarm: closing the hidden target did not succeed; it stays tracked");
    false
}

/// 우리가 만든 숨은 대상 가운데 추적하지 못한 것을 목록에서 찾아 닫는다. 우리 것은 셋이 모두 맞아야 한다: 탭이 아니다(`page`·`tab`이 아니다),
/// 추적하지 않는다, 주소가 우리가 만들려던 것(`issued`)이거나 빈 화면 표지다. 같은 주소를 연 사용자의 탭(`page`)은 건드리지 않는다.
async fn sweep_orphans(cdp: &crate::cdp::Cdp, p: &Prewarm) {
    let Ok(Ok(r)) = tokio::time::timeout(Duration::from_secs(3), cdp.browser("Target.getTargets", json!({}))).await else { return };
    let (tracked, issued) = {
        let st = p.st.lock().unwrap();
        (st.open.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>(), st.issued.iter().cloned().collect::<Vec<_>>())
    };
    for info in r["targetInfos"].as_array().into_iter().flatten() {
        let (Some(tid), Some(url)) = (info["targetId"].as_str(), info["url"].as_str()) else { continue };
        if info["type"].as_str() != Some("other") || tracked.iter().any(|t| t == tid) {
            continue;
        }
        if !(url.starts_with(BLANK_MARK) || issued.iter().any(|u| u == url)) {
            continue;
        }
        crate::trace::log("prewarm: closing a hidden target nobody tracked");
        p.track(tid);
        close_target(cdp, p, tid).await;
    }
}

impl Inner {
    /// 메모리가 모자란가: 예산을 넘겼다. 미리 불러오기는 렌더러를 더 쥐므로 이럴 때는 하지 않는다.
    fn warm_pressure(&self) -> bool {
        self.st.lock().unwrap().last_plan.over
    }

    /// 데울 수 있는 탭이면 원래 주소. 아니면 이유(로그)와 None.
    fn prewarm_target_url(&self, id: &str) -> Result<String, &'static str> {
        let s = self.settings();
        let st = self.st.lock().unwrap();
        let t = st.tabs.get(id).ok_or("gone")?;
        let f = st.frozen.get(id).ok_or("not a copy")?;
        if !t.visible || !frozen_url::is_frozen(self.base(), &t.url) || f.lazy {
            return Err("not showing a copy");
        }
        // 에이전트 작업공간의 탭과 그 탭이 연 탭(`session::kept_out`)은 에이전트가 쓰는 동안 보이는 탭이 되지만 사용자가 보는 복사본이 아니다
        if st.private.contains(id) || crate::session::kept_out(&st, t) {
            return Err("private or agent context");
        }
        if st.reviving.contains(id) || st.reviving_to.contains(id) || st.restoring.contains(id) {
            return Err("reviving");
        }
        if st.busy_at(id, now_ms()) {
            return Err("agent is using it");
        }
        if st.last_plan.over {
            return Err("memory pressure");
        }
        let meta = self.store.meta(&f.copy).ok_or("no copy")?;
        if meta.post || st.post_failed.contains(&f.copy) {
            return Err("form result");
        }
        let url = meta.url;
        if !crate::util::is_http(&url) {
            return Err("not http(s)");
        }
        if crate::util::host_in_list(&url, &s.never_freeze) || crate::policy::autosave_app(&url, &s.autosave_apps) {
            return Err("excluded site");
        }
        if self.live_apps.lock().unwrap().contains_url(&url) {
            return Err("live app");
        }
        Ok(url)
    }

    /// 동결 탭이 보이게 됐다: `prewarm_after_ms` 뒤에도 그 복사본을 보고 있으면 진짜 주소를 숨은 대상에서 미리 불러 둔다.
    pub(crate) fn schedule_prewarm(self: &Arc<Self>, id: &str) {
        let ms = self.settings().prewarm_after_ms;
        if ms == 0 || self.prewarm.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let generation = {
            let mut p = self.prewarm.st.lock().unwrap();
            let g = p.views.entry(id.to_string()).or_default();
            *g += 1;
            *g
        };
        let (me, id) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            if me.prewarm.st.lock().unwrap().views.get(&id) == Some(&generation) {
                me.prewarm_start(&id).await;
            }
        });
    }

    async fn prewarm_start(self: &Arc<Self>, id: &str) {
        let url = match self.prewarm_target_url(id) {
            Ok(u) => u,
            Err(why) => {
                crate::trace::log(format!("prewarm {id}: skipped ({why})"));
                return;
            }
        };
        let copy = self.st.lock().unwrap().frozen.get(id).map(|f| f.copy.clone()).unwrap_or_default();
        {
            let mut p = self.prewarm.st.lock().unwrap();
            let now = now_ms();
            if p.by_tab.contains_key(id) || p.starting.contains(id) || p.by_tab.len() + p.starting.len() >= MAX_WARM {
                return;
            }
            if p.warmed.get(&copy).is_some_and(|t| now.saturating_sub(*t) < REPEAT_MS) {
                return;
            }
            if p.warmed.len() >= WARMED_KEPT {
                p.warmed.clear();
            }
            p.warmed.insert(copy.clone(), now);
            p.starting.insert(id.to_string());
        }
        let made = self.create_prewarm_target(&url).await;
        self.prewarm.st.lock().unwrap().starting.remove(id);
        let Some(tid) = made else {
            crate::trace::log(format!("prewarm {id}: could not start"));
            return;
        };
        // 만드는 사이 사용자가 떠났거나 되살림이 시작됐다면 곧바로 닫는다
        let wanted = self.prewarm_target_url(id).is_ok() && !self.prewarm.shutdown.load(Ordering::SeqCst);
        if !wanted {
            crate::trace::log(format!("prewarm {id}: no longer wanted when it was ready; closing"));
            close_target(&self.cdp, &self.prewarm, &tid).await;
            return;
        }
        self.prewarm.st.lock().unwrap().by_tab.insert(id.to_string(), Warm { target: tid, started: Instant::now() });
        crate::trace::log(format!("prewarm {id}: started"));
        // 제한 시간이 지나면 닫는다(주기 작업이 꺼져 있어도)
        let (me, id, max) = (self.clone(), id.to_string(), self.settings().prewarm_max_ms);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(max)).await;
            me.prewarm_release(&id, "timeout");
        });
    }

    /// 빈 화면으로 숨은 대상을 만들고 붙어 조용하게 하는 스크립트(`QUIET_SCRIPT`)를 심은 뒤 주소로 이동한다. 대상은 만들어지는 대로 추적 목록에 오르므로
    /// 어디서 끝나든(마감이 지나도) 닫는 쪽이 목록으로 닫는다. 스크립트를 심지 못하면 이동하지 않고 닫는다(소리를 낼 수 있는 페이지를 숨은 채 두지 않는다).
    async fn create_prewarm_target(self: &Arc<Self>, url: &str) -> Option<String> {
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        let abandoned = Arc::new(AtomicBool::new(false));
        struct Abandon(Arc<AtomicBool>);
        impl Drop for Abandon {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _guard = Abandon(abandoned.clone());
        let (cdp, p, url) = (self.cdp.clone(), self.prewarm.clone(), url.to_string());
        p.issue(BLANK_MARK);
        p.issue(&url);
        self.rt.spawn(async move {
            let made = cdp.browser("Target.createTarget", json!({ "url": BLANK_MARK, "hidden": true })).await;
            if let Err(e) = &made {
                crate::trace::log(format!("prewarm: creating the hidden target failed: {}", e.to_string().chars().take(160).collect::<String>()));
            }
            let Some(tid) = made.ok().and_then(|r| r.get("targetId").and_then(Value::as_str).map(String::from)) else { return };
            p.track(&tid);
            if abandoned.load(Ordering::SeqCst) || p.shutdown.load(Ordering::SeqCst) {
                close_target(&cdp, &p, &tid).await;
                return;
            }
            // 붙어서 소리·권한 요청을 막는 스크립트를 심고 이동한다. 붙은 세션은 숨은 대상이 닫힐 때 함께 사라진다(떼면 심은 스크립트도 사라진다).
            // 숨은 대상의 첫 명령은 렌더러가 올라오는 2초쯤 뒤에 답한다(실측: 주소를 바로 줘도 불러오기가 2초 뒤에 시작한다)
            let failed = |what: &str, e: &dyn std::fmt::Display| crate::trace::log(format!("prewarm: {what} failed: {}", e.to_string().chars().take(160).collect::<String>()));
            let ready = async {
                let t0 = Instant::now();
                let a = cdp.browser("Target.attachToTarget", json!({ "targetId": tid, "flatten": true })).await.map_err(|e| failed("attaching", &e)).ok()?;
                let sess = a.get("sessionId")?.as_str()?.to_string();
                crate::trace::log(format!("prewarm: attached after {} ms", t0.elapsed().as_millis()));
                cdp.page(&sess, "Page.enable", json!({})).await.map_err(|e| failed("enabling the page domain", &e)).ok()?;
                crate::trace::log(format!("prewarm: the page domain answered after {} ms", t0.elapsed().as_millis()));
                cdp.page(&sess, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": QUIET_SCRIPT })).await.map_err(|e| failed("planting the quiet script", &e)).ok()?;
                let nav = cdp.page(&sess, "Page.navigate", json!({ "url": url })).await.map_err(|e| failed("navigating", &e)).ok()?;
                if nav.get("errorText").is_some() {
                    crate::trace::log("prewarm: the address could not be reached");
                    return None;
                }
                Some(())
            }
            .await;
            if ready.is_none() || abandoned.load(Ordering::SeqCst) || p.shutdown.load(Ordering::SeqCst) {
                close_target(&cdp, &p, &tid).await;
                return;
            }
            let _ = tx.send(tid);
        });
        tokio::time::timeout(SETUP_DEADLINE, rx).await.ok()?.ok()
    }

    /// 이 탭의 데워 둔 숨은 대상을 닫는다(예약된 데우기도 거둔다). 복사본을 떠났다, 새 문서가 그려졌다, 시간이 지났다 같은 때 부른다.
    pub(crate) fn prewarm_release(self: &Arc<Self>, id: &str, why: &'static str) {
        let warm = {
            let mut p = self.prewarm.st.lock().unwrap();
            if let Some(g) = p.views.get_mut(id) {
                *g += 1;
            }
            p.by_tab.remove(id)
        };
        if let Some(w) = warm {
            crate::trace::log(format!("prewarm {id}: closing ({why}) after {} ms", w.started.elapsed().as_millis()));
            let (cdp, p) = (self.cdp.clone(), self.prewarm.clone());
            self.rt.spawn(async move {
                close_target(&cdp, &p, &w.target).await;
            });
        }
    }

    /// 탭이 닫혔다: 이 탭의 데우기와 번호를 지운다.
    pub(crate) fn prewarm_forget(self: &Arc<Self>, id: &str) {
        self.prewarm_release(id, "tab closed");
        self.prewarm.st.lock().unwrap().views.remove(id);
    }

    /// 주기 작업: 복사본을 떠났거나 복사본이 아니게 됐거나 메모리가 모자란 탭의 숨은 대상을 닫고, 닫기가 남은 것과 이미 사라진 것(렌더러가 죽어 닫혔다)을 정리한다.
    pub(crate) async fn prewarm_tick(self: &Arc<Self>) {
        let off = self.settings().prewarm_after_ms == 0;
        let over = self.warm_pressure();
        let drop_these: Vec<(String, &'static str)> = {
            let st = self.st.lock().unwrap();
            let p = self.prewarm.st.lock().unwrap();
            p.by_tab
                .keys()
                .filter_map(|id| {
                    let why = match st.tabs.get(id) {
                        None => Some("tab closed"),
                        _ if off => Some("switched off"),
                        _ if over => Some("memory pressure"),
                        Some(t) if !t.visible => Some("left the copy"),
                        // 되살림으로(또는 링크로) 복사본을 떠났고 새 문서의 불러오기가 끝났다: 그려졌다
                        Some(t) if !frozen_url::is_frozen(self.base(), &t.url) && !t.loading => Some("the new document is loaded"),
                        _ => None,
                    };
                    why.map(|w| (id.clone(), w))
                })
                .collect()
        };
        for (id, why) in drop_these {
            self.prewarm_release(&id, why);
        }
        // 닫기가 실패해 남은 것과 사라진 것
        let (open, live) = {
            let p = self.prewarm.st.lock().unwrap();
            // 만드는 중인 대상은 아직 표에 없다(숨은 대상은 2초쯤 뒤에야 답한다): 만든 지 오래(`SETUP_DEADLINE`의 두 배)된 것만 닫을 대상으로 본다
            let open: Vec<(String, bool)> = p.open.iter().map(|(t, at)| (t.clone(), at.elapsed() > SETUP_DEADLINE * 2)).collect();
            (open, p.by_tab.values().map(|w| w.target.clone()).collect::<HashSet<String>>())
        };
        if open.is_empty() {
            return;
        }
        let Ok(Ok(r)) = tokio::time::timeout(Duration::from_secs(3), self.cdp.browser("Target.getTargets", json!({}))).await else { return };
        let present: HashSet<String> = r["targetInfos"].as_array().into_iter().flatten().filter_map(|i| i["targetId"].as_str().map(String::from)).collect();
        for (tid, old) in open {
            if !present.contains(&tid) {
                self.prewarm.untrack(&tid);
            } else if old && !live.contains(&tid) {
                // 데워 둔 탭 표에 없는데 오래 열려 있다(닫기가 실패했거나, 만들 때 이미 떠났다): 다시 닫는다
                close_target(&self.cdp, &self.prewarm, &tid).await;
            }
        }
    }

    /// 앱이 끝나거나 컨트롤러가 멈춘다: 열려 있는 숨은 대상을 모두 닫는다(숨은 대상이 남으면 앱이 끝나는 것을 가로막을 수 있다).
    pub(crate) fn prewarm_shutdown(&self) {
        self.prewarm.shutdown.store(true, Ordering::SeqCst);
        let open = {
            let mut p = self.prewarm.st.lock().unwrap();
            p.by_tab.clear();
            p.open.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>()
        };
        let (cdp, p) = (self.cdp.clone(), self.prewarm.clone());
        self.rt.spawn(async move {
            for t in open {
                close_target(&cdp, &p, &t).await;
            }
            sweep_orphans(&cdp, &p).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::controller::Controller;
    use crate::fakebrowser::{FakeBrowser, Reply};
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;
    use crate::store::{Layers, Meta, PageText, Tile};

    struct Rig {
        fb: FakeBrowser,
        ctl: Controller,
    }

    async fn until(f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        f()
    }

    /// 복사본 `c1`(주소 `orig`)을 보여 주는 탭 `T1`을 가진 가짜 브라우저. 숨은 대상을 만들면 `PW<n>`이 생긴다.
    async fn rig(orig: &str, post: bool, tune: impl FnOnce(&mut Settings)) -> Rig {
        let (fb, link) = FakeBrowser::new();
        let data = std::env::temp_dir().join(format!("trcore-warm-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let mut s = Settings { data_dir: data, auto: false, grace_ms: 0, tick_ms: 600_000, dwell_revive_ms: 0, keep_next_copies: 0, prewarm_after_ms: 30, ..Settings::default() };
        tune(&mut s);
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let made = Arc::new(Mutex::new(0u32));
        fb.set_hook(move |r| match r.method.as_str() {
            "Target.createTarget" if r.params["hidden"] == true => {
                let mut n = made.lock().unwrap();
                *n += 1;
                Some(Reply::Ok(json!({ "targetId": format!("PW{n}") })))
            }
            "Target.closeTarget" => Some(Reply::Ok(json!({ "success": true }))),
            _ => None,
        });
        let meta = Meta {
            id: "c1".into(), target_id: "T".into(), url: orig.into(), title: "t".into(), favicon: String::new(), ts: 0, scroll_x: 0, scroll_y: 0, vw: 1000, vh: 800, dpr: 1.0,
            page_w: 1000, page_h: 500, full_h: 500, tiles: vec![Tile { y: 0, h: 500, ok: true }], overlay: None, bytes: 3, fid: Default::default(), no_store: false, post, retired: None, hybrid: None, zoom: None,
        };
        ctl.0.store.save(meta, &Layers::default(), &PageText::default(), &[("t0".into(), vec![9, 9, 9])]).unwrap();
        fb.created("T1", &crate::frozen_url::build(FETCH_BASE, "c1", orig), "t");
        assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "T1" && t.attached)).await, "the copy tab attached");
        Rig { fb, ctl }
    }

    impl Rig {
        fn show(&self) {
            let mut st = self.ctl.0.st.lock().unwrap();
            st.tabs.activate("T1", crate::util::now_ms());
        }
        fn created(&self) -> Vec<crate::fakebrowser::Req> {
            self.fb.calls("Target.createTarget").into_iter().filter(|r| r.params["hidden"] == true).collect()
        }
    }

    /// 복사본을 보면 진짜 주소가 숨은 대상에서 불러와지고(소리 막는 스크립트를 먼저 심는다), 복사본을 떠나면 닫힌다. 숨은 대상은 탭 표에 오르지 않는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn viewing_a_copy_warms_the_real_address_in_a_hidden_target_and_leaving_closes_it() {
        let r = rig("https://site.test/a?b=1", false, |_| {}).await;
        r.show();
        r.ctl.0.schedule_prewarm("T1");
        assert!(until(|| r.ctl.prewarm_targets().open == 1 && !r.fb.calls("Page.navigate").is_empty()).await, "the hidden target was set up: {:?}", r.ctl.prewarm_targets());
        let c = r.created();
        assert_eq!((c.len(), c[0].params["url"].as_str()), (1, Some(BLANK_MARK)), "created blank and hidden, not at the real address");
        let log: Vec<String> = r.fb.calls("Page.addScriptToEvaluateOnNewDocument").iter().filter_map(|q| q.params["source"].as_str().map(String::from)).collect();
        assert!(log.iter().any(|s| s.contains("HTMLMediaElement.prototype.play")), "the quiet script is planted before navigating");
        assert_eq!(r.fb.calls("Page.navigate").last().unwrap().params["url"], "https://site.test/a?b=1");
        assert!(r.ctl.list_tabs().iter().all(|t| t.id == "T1"), "a prewarm target is never a tab");
        // 복사본을 떠난다: 숨은 대상이 닫힌다
        r.ctl.0.st.lock().unwrap().tabs.hide("T1", crate::util::now_ms());
        r.ctl.0.prewarm_tick().await;
        // This fake doesn't list PW1 in getTargets. The sweep can untrack it before
        // the async close reaches the browser, so wait for both observations.
        assert!(until(|| r.ctl.prewarm_targets().open == 0 && r.fb.calls("Target.closeTarget").iter().any(|q| q.params["targetId"] == "PW1")).await,
            "closed after leaving: {:?}", r.ctl.prewarm_targets());
        assert_eq!(r.ctl.prewarm_targets(), TargetCounts { created: 1, closed: 1, open: 0 });
    }

    /// 데우지 않는 때: 양식 전송 결과, http(s)가 아닌 주소, 재우지 않을 사이트, 설정을 끈 때. 그리고 같은 복사본을 곧바로 다시 데우지 않는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nothing_is_warmed_for_form_results_other_schemes_excluded_sites_or_when_switched_off() {
        for (name, orig, post, off, never) in [
            ("a form result", "https://site.test/pay", true, false, ""),
            ("not http", "ftp://site.test/file", false, false, ""),
            ("an excluded site", "https://bank.test/x", false, false, "bank.test"),
            ("switched off", "https://site.test/off", false, true, ""),
        ] {
            let r = rig(orig, post, |s| {
                if off {
                    s.prewarm_after_ms = 0;
                }
                if !never.is_empty() {
                    s.never_freeze.push(never.into());
                }
            })
            .await;
            r.show();
            r.ctl.0.schedule_prewarm("T1");
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(r.created().is_empty() && r.ctl.prewarm_targets().created == 0, "{name}: no hidden target");
        }
        // 같은 복사본: 60초 안에 다시 데우지 않는다
        let r = rig("https://site.test/again", false, |_| {}).await;
        r.show();
        r.ctl.0.schedule_prewarm("T1");
        // 숨은 대상은 만들자마자 `open`으로 세지만 준비를 마쳐야 탭의 몫(`by_tab`)이 된다: 그 전에 닫으라고 하면 닫을 것이 없다
        assert!(until(|| r.ctl.prewarm_targets().open == 1 && r.ctl.0.prewarm.st.lock().unwrap().by_tab.contains_key("T1")).await);
        r.ctl.0.prewarm_release("T1", "test");
        assert!(until(|| r.ctl.prewarm_targets().open == 0).await);
        r.ctl.0.schedule_prewarm("T1");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(r.created().len(), 1, "the same copy is not warmed again within a minute");
    }

    /// 에이전트 작업공간의 탭과 그 탭이 연 탭(`session::kept_out`)은 에이전트가 쓰느라 보이는 탭이 돼도 데우지 않고 오래 보기 되살림도 걸지 않는다.
    /// 작업공간 탭이 연 탭은 에이전트가 제 탭으로 올리기 전(`no_session`에 아직 없다)에도 빠진다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agent_workspace_tabs_are_not_warmed_or_dwell_revived() {
        for opened_by_workspace in [false, true] {
            let r = rig("https://site.test/agent", false, |s| s.dwell_revive_ms = 60_000).await;
            {
                let mut st = r.ctl.0.st.lock().unwrap();
                if opened_by_workspace {
                    st.tabs.upsert("W", "https://site.test/ws", "ws", None, 1);
                    st.no_session.insert("W".into());
                    st.tabs.get_mut("T1").unwrap().opener = Some("W".into());
                } else {
                    st.no_session.insert("T1".into());
                }
            }
            r.show();
            r.ctl.0.schedule_prewarm("T1");
            r.ctl.0.schedule_dwell("T1");
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(r.created().is_empty() && r.ctl.prewarm_targets().created == 0, "opened by a workspace tab {opened_by_workspace}: no hidden target");
            assert!(!r.ctl.0.st.lock().unwrap().dwell_gen.contains_key("T1"), "opened by a workspace tab {opened_by_workspace}: no dwell revive scheduled");
        }
        // 같은 탭이 사용자의 탭이면 데우고 오래 보기 되살림도 건다(위의 결과가 다른 까닭으로 빠진 것이 아니다)
        let r = rig("https://site.test/agent", false, |s| s.dwell_revive_ms = 60_000).await;
        r.show();
        r.ctl.0.schedule_prewarm("T1");
        r.ctl.0.schedule_dwell("T1");
        assert!(until(|| r.ctl.prewarm_targets().open == 1).await, "the user's tab is warmed: {:?}", r.ctl.prewarm_targets());
        assert!(r.ctl.0.st.lock().unwrap().dwell_gen.contains_key("T1"), "the user's tab gets a dwell revive");
    }

    /// 만드는 중에 복사본을 떠나면(숨은 대상은 2초쯤 뒤에야 답한다) 다 만들어진 뒤 곧바로 닫는다. 앱이 끝나면 열린 숨은 대상을 모두 닫는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn leaving_during_setup_and_shutdown_both_close_the_hidden_target() {
        let r = rig("https://site.test/slow", false, |_| {}).await;
        // 붙은 뒤 첫 명령(Page.enable)의 답을 미룬다
        r.fb.set_hook({
            let fb = r.fb.clone();
            move |q| match q.method.as_str() {
                "Target.createTarget" if q.params["hidden"] == true => Some(Reply::Ok(json!({ "targetId": "PW1" }))),
                // 브라우저의 대상 목록에는 숨은 대상이 `other`로 나온다(실측)
                "Target.getTargets" if q.params.get("filter").is_none() => Some(Reply::Ok(json!({ "targetInfos": [
                    { "targetId": "T1", "type": "page", "title": "t", "url": fb.page_url("T1").unwrap_or_default(), "attached": true },
                    { "targetId": "PW1", "type": "other", "title": "", "url": BLANK_MARK, "attached": true },
                ] }))),
                "Target.closeTarget" => Some(Reply::Ok(json!({ "success": true }))),
                "Page.enable" if fb.target_of(q.session.as_deref().unwrap_or("")).as_deref() == Some("PW1") => Some(Reply::Pending),
                _ => None,
            }
        });
        r.show();
        r.ctl.0.schedule_prewarm("T1");
        assert!(until(|| r.ctl.prewarm_targets().created == 1).await, "the hidden target exists while it is still being set up");
        // 떠난다: 표에는 아직 없고(만드는 중), 주기 작업은 만드는 중인 대상을 닫지 않는다
        r.ctl.0.st.lock().unwrap().tabs.hide("T1", crate::util::now_ms());
        r.ctl.0.prewarm_tick().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(r.fb.calls("Target.closeTarget").is_empty(), "the periodic job leaves a target that is still being created alone");
        // 앱이 끝난다
        r.ctl.stop();
        assert!(until(|| r.ctl.prewarm_targets().open == 0).await, "shutdown closed it: {:?}", r.ctl.prewarm_targets());
        assert!(r.fb.calls("Target.closeTarget").iter().any(|q| q.params["targetId"] == "PW1"));
    }
}
