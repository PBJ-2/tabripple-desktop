//! CDP 이벤트 처리: 탭 발견·붙이기·전환 감지·동결 화면 사건·주기 작업.
use crate::cdp::Event;
use crate::controller::{FrozenRt, Inner, State};
use crate::error::Result;
use crate::frozen_url;
use crate::js;
use crate::site::SiteEvent;
use crate::tabs::TabTable;
use crate::util::now_ms;
use serde_json::{Value, json};
use futures_util::future::BoxFuture;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;

fn s<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    v.pointer(path).and_then(Value::as_str)
}

/// 닫힌 대상 id를 기억하는 시간(ms). 대상 맞추기가 목록을 읽고 올리기까지의 사이(수 초 안)를 덮는다.
const GONE_MEMORY_MS: u64 = 60_000;
/// 앱이 맨 앞이 아닐 때 살림·화면 주기 작업의 간격(ms). 사용자가 탭을 다루지 않는 동안 CDP 왕복을 줄인다. 동결 계획은 늦추지 않는다.
const INACTIVE_TICK_MS: u64 = 5_000;
/// 멈춘 채 붙은 대상(새 탭·팝업·다른 프로세스의 iframe)에 도구를 심는 일을 기다리는 한도. 넘기면 먼저 출발시키고 심는 일은 이어서 마친다(`adopt`, `on_child_attached`).
/// 출발시키지 않은 대상은 명령에 답하지 않을 수 있어(CDP 한 번에 30초까지 기다린다) 페이지가 그동안 멈춰 선다.
pub(crate) const RESUME_BOUND: Duration = Duration::from_millis(1200);

/// 크로미움의 대상 목록에서 탭 표에 없고(`known`이 아니고) 방금 닫히지도 않은(`gone`이 아닌) 페이지.
/// 미리 그리는 페이지(`prerender`)는 탭이 아니므로 고르지 않는다.
pub(crate) fn pick_missed(infos: &[Value], known: impl Fn(&str) -> bool, gone: impl Fn(&str) -> bool) -> Vec<Value> {
    infos.iter().filter(|i| crate::prerender::is_tab_target(i)).filter(|i| s(i, "/targetId").is_some_and(|id| !known(id) && !gone(id))).cloned().collect()
}

/// 붙이기 오류가 "그런 대상이 없다"인가(그 사이 페이지가 닫혔다).
pub(crate) fn is_no_such_target(why: &str) -> bool {
    let w = why.to_ascii_lowercase();
    w.contains("no target with given id") || w.contains("no such target")
}

/// 복사본 `copy`를 보여 주는 탭 중 동결 화면의 눌림·스크롤을 일으킨 탭. 탭을 복제하면 한 복사본을 여러 탭이 보는데,
/// 눌렀다면 그 탭은 사용자가 보고 있는 탭이다: 보이는 탭 중 가장 최근에 쓴 것, 보이는 탭이 없으면 가장 최근에 쓴 탭.
pub(crate) fn pick_holder(tabs: &TabTable, frozen: &HashMap<String, FrozenRt>, copy: &str) -> Option<String> {
    let holders: Vec<&String> = tabs.mru().iter().filter(|id| frozen.get(*id).is_some_and(|f| f.copy == copy)).collect();
    holders.iter().find(|id| tabs.get(id).is_some_and(|t| t.visible)).or(holders.first()).map(|id| (*id).clone())
}

/// 사본 화면의 "이 탭 재우지 않기" 단추를 누른 탭. 요청한 탭(`from`)을 알면 그 탭이 지금 그 복사본을 보여 주고 있을 때만 그 탭이다(다른 복사본으로 옮겨 갔으면 None).
/// 요청한 탭을 모르면 그 복사본을 보는 탭이 하나뿐일 때만 그 탭이고, 여럿이면 어느 쪽인지 알 수 없어 None이다.
pub(crate) fn pick_keep_holder(tabs: &TabTable, frozen: &HashMap<String, FrozenRt>, copy: &str, from: Option<&str>) -> Option<String> {
    let shows = |id: &str| tabs.get(id).is_some() && frozen.get(id).is_some_and(|f| f.copy == copy);
    match from {
        Some(t) => shows(t).then(|| t.to_string()),
        None => {
            let mut holders = tabs.mru().into_iter().filter(|id| shows(id));
            let first = holders.next()?;
            holders.next().is_none().then(|| first.clone())
        }
    }
}

impl Inner {
    /// 대상 발견을 켜고 이미 열린 탭을 모두 붙잡는다. 열려 있지 않은 탭의 옛 복사본은 지운다.
    pub(crate) async fn bootstrap(self: &Arc<Self>) -> Result<()> {
        // 시크릿 탭을 가리려면 탭을 발견하기 전에 기본 프로필의 문맥 id를 알아야 한다
        self.learn_contexts().await;
        self.cdp.browser("Target.setDiscoverTargets", json!({ "discover": true })).await?;
        // 새 탭은 첫 스크립트가 돌기 전에 멈춰 선 채 붙게 한다: 격리 세계의 도구(`TRACKER` 등)가 문서의 인라인 스크립트보다 먼저 심겨야 한다
        // (먼저 건 캡처 단계 리스너라야 페이지가 이벤트 전파를 멈춰도 받는다).
        // 이미 열린 탭도 이 이벤트로 붙는다. 실패하면(옛 크로미움) 탭을 발견한 뒤 직접 붙이는 길로 돌아간다.
        if !self.auto_attach.load(Ordering::SeqCst) {
            let filter = json!([{ "type": "page" }, { "exclude": true }]);
            let params = json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": filter });
            let on = self.cdp.browser("Target.setAutoAttach", params).await.is_ok();
            self.auto_attach.store(on, Ordering::SeqCst);
        }
        let r = self.cdp.browser("Target.getTargets", json!({})).await?;
        let infos = r.get("targetInfos").and_then(Value::as_array).cloned().unwrap_or_default();
        for i in &infos {
            self.on_target_info(i);
        }
        // 열려 있지 않은 탭의 옛 복사본은 지운다(열린 탭이 쓰는 것과 저장된 세션이 쓰는 것은 남긴다)
        self.gc_copies();
        Ok(())
    }

    /// 크로미움이 아는 페이지 대상과 탭 표를 맞춘다: 표에 없는 페이지 대상은 모두 올린다(올리면 붙이기까지 이어진다).
    /// 대상 발견 이벤트가 유실됐거나 앱이 켜지는 동안 크로미움이 스스로 만든 창·탭(예전에는 크로미움의 자체 세션 복원)이 있어도 컨트롤러가 모르는 탭이 남지 않게 한다.
    /// 모르는 탭은 동결도 세션 저장도 에이전트 목록도 지나쳐 버린다. 이미 아는 탭은 건드리지 않는다. 올린 개수.
    /// `first`: 주기 작업이 이번에 이미 읽은 대상 목록(`all_targets`). 없으면 읽는다.
    pub(crate) async fn reconcile_targets(self: &Arc<Self>, first: Option<&[Value]>) -> usize {
        let missed = |infos: &[Value]| -> Vec<Value> {
            let mut st = self.st.lock().unwrap();
            let now = now_ms();
            st.recently_gone.retain(|_, at| now.saturating_sub(*at) < GONE_MEMORY_MS);
            pick_missed(infos, |id| st.tabs.contains(id), |id| st.recently_gone.contains_key(id))
        };
        let list = || async { self.cdp.browser("Target.getTargets", json!({})).await.ok().and_then(|r| r.get("targetInfos").and_then(Value::as_array).cloned()) };
        let first = match first {
            Some(f) => missed(f),
            None => match list().await {
                Some(f) => missed(&f),
                None => return 0,
            },
        };
        if first.is_empty() {
            return 0;
        }
        // 방금 닫힌 탭의 닫힘 이벤트가 목록보다 늦게 처리됐을 수 있다: 잠시 뒤에도 같은 대상이 그대로 있고 여전히 표에 없을 때만 올린다
        tokio::time::sleep(Duration::from_millis(400)).await;
        let Some(second) = list().await else { return 0 };
        let still: Vec<Value> = missed(&second).into_iter().filter(|i| first.iter().any(|f| s(f, "/targetId") == s(i, "/targetId"))).collect();
        for i in &still {
            let id = s(i, "/targetId").unwrap_or("");
            // 두 번째 목록을 읽은 뒤 올리기 전에 그 페이지가 닫히고 닫힘 이벤트가 먼저 처리됐을 수 있다: 닫힌 대상은 올리지 않는다
            if self.st.lock().unwrap().recently_gone.contains_key(id) {
                continue;
            }
            crate::trace::log(format!("targets: adopting a page the controller had not seen ({id})"));
            self.st.lock().unwrap().reconciled.insert(id.to_string());
            self.on_target_info(i);
        }
        still.len()
    }

    /// 크로미움의 대상 목록 전부(페이지·탭 대상 등). 읽지 못하면 None.
    async fn all_targets(&self) -> Option<Vec<Value>> {
        let r = tokio::time::timeout(Duration::from_secs(3), self.cdp.browser("Target.getTargets", json!({ "filter": [{}] }))).await.ok()?.ok()?;
        r.get("targetInfos").and_then(Value::as_array).cloned()
    }

    pub(crate) fn spawn_events(self: Arc<Self>, mut rx: broadcast::Receiver<Event>) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => self.on_event(ev),
                    // 이벤트를 놓쳤다: 대상 목록을 다시 읽어 맞춘다. 놓친 열림 알림의 무시 표지도 함께 비운다
                    Err(RecvError::Lagged(_)) => {
                        self.st.lock().unwrap().ignore_next_unload_open.clear();
                        let _ = self.bootstrap().await;
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        })
    }

    pub(crate) fn spawn_site_events(self: Arc<Self>, mut rx: UnboundedReceiver<SiteEvent>) -> JoinHandle<()> {
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                // 잘린 구간의 지연 로딩 이미지(`gap`)는 사용자가 스크롤하지 않아도 복사본이 열리자마자 요청할 수 있다(저장 위치가 잘린 곳 가까이일 때):
                // 보기만 해서는 되살리지 않으므로 여기서는 보지 않는다. 사용자가 스크롤해서 잘린 곳 가까이 가면 복사본의 입력 기록이 알린다(`cover::copy_rec_script`의 `edge`).
                let (SiteEvent::Revive { id } | SiteEvent::Keep { id, .. }) = &ev else { continue };
                let keep = matches!(ev, SiteEvent::Keep { .. });
                let tab = if let SiteEvent::Keep { tab: from, .. } = &ev {
                    // "재우지 않기"는 단추를 누른 바로 그 탭에만 적용한다(그 복사본을 다른 창의 탭도 보여 줄 수 있다).
                    // 누른 탭은 요청이 온 때 정해진다(`FrozenSite::set_sole_holder`): 모르면 여기서 지금 보는 탭을 다시 세어 고르지 않고 아무 탭도 바꾸지 않는다
                    let from = from.as_deref().map(|t| self.follow_rekey(t));
                    let st = self.st.lock().unwrap();
                    let found = from.as_deref().and_then(|t| pick_keep_holder(&st.tabs, &st.frozen, id, Some(t)));
                    if found.is_none() {
                        crate::trace::log(format!("keep: the copy button was pressed but no single tab could be told (requested by {from:?}); nothing changed"));
                    }
                    found
                } else {
                    // 탭 복제로 한 복사본을 여러 탭이 보고 있을 수 있다: 누른 것은 지금 보이는(활성) 탭이다
                    let st = self.st.lock().unwrap();
                    pick_holder(&st.tabs, &st.frozen, id)
                };
                if let Some(tab) = tab {
                    let me = self.clone();
                    tokio::spawn(async move {
                        // "재우지 않기"는 켜면서 되살린다(켜고 나서 되살려야 되살린 직후에 다시 얼지 않는다)
                        if keep {
                            me.set_tab_keep(&tab, true).await;
                        } else {
                            let _ = me.user_revive(&tab).await;
                        }
                    });
                }
            }
        })
    }

    /// 주기 작업. 서로 기다리지 않도록 셋으로 나눈다: 오래 걸리는 동결(멈춘 페이지·대화상자)이나 보이는 탭 찍기가
    /// 세션 저장·핀/창 갱신·다음 동결 계획을 막지 않는다.
    /// - 살림: 핀·탭 줄 자리·창 소속을 맞추고 세션을 저장한다.
    /// - 화면: 보이는 탭의 마지막 화면(오버레이)과, 앱이 뒤에 있을 때 화면이 그대로인지 비교.
    /// - 동결: 메모리를 재 계획하고 동결을 따로 띄운다(`sweep_tick`).
    ///
    /// 살림·화면은 앱이 맨 앞이 아니면 `INACTIVE_TICK_MS`마다만 돈다(`slow`). 깨어나기는 주기마다 하므로 앱이 맨 앞으로 오면 다음 주기부터 곧바로 평소대로 돈다.
    /// 동결은 늦추지 않는다: 메모리 예산과 앱을 오래 떠났을 때의 동결(`inactive_since`)이 제때 돌아야 한다.
    pub(crate) fn spawn_ticks(self: Arc<Self>) -> Vec<JoinHandle<()>> {
        let tick = |me: Arc<Self>, slow: bool, f: fn(Arc<Self>) -> futures_util::future::BoxFuture<'static, ()>| {
            tokio::spawn(async move {
                // 단조 시계로 잰다: 벽시계가 뒤로 가면(시간 맞추기) 앱이 뒤에 있는 동안 이 작업이 오래 멈출 수 있다
                let mut last: Option<std::time::Instant> = None;
                loop {
                    let ms = me.settings().tick_ms.max(50);
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    if slow && !me.app_active() && last.is_some_and(|t| t.elapsed() < Duration::from_millis(INACTIVE_TICK_MS)) {
                        continue;
                    }
                    last = Some(std::time::Instant::now());
                    f(me.clone()).await;
                }
            })
        };
        vec![
            tick(self.clone(), true, |me| {
                Box::pin(async move {
                    let st = me.settings();
                    // 대상 목록(페이지·탭 대상 모두)은 주기마다 한 번 읽어 대상 맞추기·핀·제목이 함께 쓴다
                    let all = me.all_targets().await;
                    // 컨트롤러가 모르는 페이지가 남지 않게 크로미움의 대상 목록과 맞춘다
                    let adopted = tokio::time::timeout(Duration::from_secs(3), me.reconcile_targets(all.as_deref())).await.unwrap_or(0);
                    // 올린 페이지가 있으면 대상 맞추기가 잠시 쉬었다: 핀·제목은 새로 읽은 목록으로 맞춘다
                    let all = if adopted > 0 { me.all_targets().await } else { all };
                    // 탭 줄 자리는 세션을 저장할 때도 쓴다
                    if st.auto || st.restore_session {
                        if let Some(all) = &all {
                            me.apply_pins(all);
                        }
                        let _ = tokio::time::timeout(Duration::from_secs(3), me.refresh_windows()).await;
                    }
                    if st.auto || st.restore_session || st.detect_live_apps {
                        if let Some(all) = &all {
                            let _ = tokio::time::timeout(Duration::from_secs(3), me.apply_titles(all)).await;
                        }
                    }
                    // 문맥을 아직 모르는 탭은 알아낼 때까지 다시 알아본다
                    let _ = tokio::time::timeout(Duration::from_secs(3), me.retry_contexts()).await;
                    // 붙지 못한 탭은 다시 붙여 본다(붙지 않은 탭은 동결 대상에서 조용히 빠진다)
                    me.retry_attach();
                    // 세션에 적을 것: 뒤로/앞으로 가기 기록, 창 위치·크기, 핀·탭 그룹(확장 다리)
                    // 종료가 시작된 뒤에는 읽지 않는다: 마지막 저장이 끝났고, 닫히는 창에서 확장을 부르면 앱이 끝나는 것을 막는다
                    if (st.restore_session || st.auto_archive) && !me.session.is_closed() {
                        let _ = tokio::time::timeout(Duration::from_secs(3), me.refresh_history()).await;
                    }
                    if st.restore_session && !me.session.is_closed() {
                        let _ = tokio::time::timeout(Duration::from_secs(3), me.refresh_bounds()).await;
                        let _ = tokio::time::timeout(Duration::from_secs(3), me.refresh_bridge()).await;
                    } else if st.auto && !me.session.is_closed() {
                        // 탭 소리 상태의 기록(동결 가드가 iframe 미디어를 훑을지 가린다, `bridge::AudibleLog`): 위 읽기가 돌면 그것이 함께 적는다
                        let _ = tokio::time::timeout(Duration::from_secs(3), me.poll_audible()).await;
                    }
                    // 키는 받았는데 메모리에만 있는 복사본을 디스크로 옮기지 못했다면(디스크가 가득 찼다 등) 주기마다 다시 옮겨 본다
                    if !me.store.persistent() {
                        let _ = me.retry_copy_migration().await;
                    }
                    // 보이는 동결 탭에서 사용자가 복사본을 옮겨 읽는 자리(세션에 적는다)
                    if st.restore_session && !me.session.is_closed() {
                        let _ = tokio::time::timeout(Duration::from_secs(2), me.reading_tick()).await;
                    }
                    me.save_session_batched();
                    me.trim_recent_tick();
                })
            }),
            tick(self.clone(), true, |me| {
                Box::pin(async move {
                    if me.settings().auto {
                        me.overlay_tick().await;
                        me.post_copy_tick().await;
                        me.still_tick().await;
                    }
                })
            }),
            tick(self, false, |me| {
                Box::pin(async move {
                    if me.settings().auto {
                        me.sweep_tick().await;
                    }
                })
            }),
        ]
    }

    fn on_event(self: &Arc<Self>, ev: Event) {
        // 동결 화면을 CDP로 내주는 구현(Fetch 가로채기)에게 Fetch 이벤트를 넘긴다
        if ev.method.starts_with("Fetch.") {
            let me = self.clone();
            let ev = ev.clone();
            tokio::spawn(async move { me.server.handle(&me.cdp, &ev).await });
        }
        match ev.method.as_str() {
            "Target.targetCreated" | "Target.targetInfoChanged" if ev.session.is_none() => {
                if let Some(info) = ev.params.get("targetInfo") {
                    self.on_target_info(info);
                }
            }
            "Target.targetDestroyed" => {
                if let Some(id) = s(&ev.params, "/targetId") {
                    // 크로미움이 버린 탭의 옛 화면이 사라진 것이다: 탭은 새 대상으로 이어진다(`discard`).
                    // 미리 그리던 페이지가 사라졌거나, 미리 그린 페이지가 이 탭을 이어받는다(`prerender`)
                    if !self.defer_gone(id) && !self.prerender_gone(id) {
                        self.on_target_gone(id);
                    }
                }
            }
            "Target.attachedToTarget" => self.on_child_attached(&ev),
            // 탭이나 그 iframe을 그리던 렌더러가 죽었다(크롬 오류 화면). 탭은 건드리지 않고, 그때 우리가 힙을 훑고 있었으면 그 사이트는 다시 훑지 않는다
            // 다른 프로세스 iframe의 것은 그 탭 세션으로 올 수도 있다
            "Target.targetCrashed" => {
                if let Some(id) = s(&ev.params, "/targetId") {
                    self.on_target_crashed(id, s(&ev.params, "/status").unwrap_or(""), ev.params.get("errorCode").and_then(Value::as_i64).unwrap_or(0));
                }
            }
            // 받는 중인 파일: 앱이 `Browser.setDownloadBehavior`로 알림을 켠다. 탭을 버리면 그 탭의 내려받기가 끊기므로 `discard`가 본다
            "Browser.downloadWillBegin" | "Browser.downloadProgress" if ev.session.is_none() => {
                if let Some(guid) = s(&ev.params, "/guid") {
                    let mut st = self.st.lock().unwrap();
                    if ev.method == "Browser.downloadWillBegin" || s(&ev.params, "/state") == Some("inProgress") {
                        let frame = s(&ev.params, "/frameId").map(String::from);
                        st.downloads.entry(guid.to_string()).or_insert(frame);
                    } else {
                        st.downloads.remove(guid);
                    }
                }
            }
            // 주 프레임 문서의 메서드(POST)와 Cache-Control(no-store)
            "Network.requestWillBeSent" | "Network.responseReceived" => {
                if ev.method == "Network.requestWillBeSent" {
                    self.note_link_nav_request(ev.session.as_deref(), &ev.params);
                }
                self.note_network(ev.session.as_deref(), &ev.method, &ev.params);
                self.note_transfer(ev.session.as_deref(), &ev.method, &ev.params);
                self.note_write(ev.session.as_deref(), &ev.method, &ev.params);
            }
            // 진행 중인 `fetch`·XHR 전송(큰 업로드·받는 중인 스트림이 있으면 얼리지 않는다)
            // 실시간 연결이 받은 메시지(알림을 허용한 탭이 숨겨진 채 일하는지 가른다, `focus::notify_active`)
            "Network.webSocketFrameReceived" | "Network.eventSourceMessageReceived" => self.note_realtime_message(ev.session.as_deref()),
            // 열려 있는 WebSocket(라이브 앱 확인이 페이지 힙을 훑지 않고 본다, `Inner::realtime_open`)
            "Network.webSocketCreated" | "Network.webSocketClosed" => self.note_transfer(ev.session.as_deref(), &ev.method, &ev.params),
            "Network.requestWillBeSentExtraInfo" | "Network.dataReceived" | "Network.loadingFinished" | "Network.loadingFailed" => {
                self.note_transfer(ev.session.as_deref(), &ev.method, &ev.params);
                if ev.method == "Network.loadingFailed" {
                    self.note_write(ev.session.as_deref(), &ev.method, &ev.params);
                }
            }
            "Page.javascriptDialogOpening" => {
                let mut leave: Option<String> = None;
                {
                    let mut st = self.st.lock().unwrap();
                    if let Some(sess) = ev.session.as_deref().filter(|x| st.tab_of_session.contains_key(*x)) {
                        // 대화 상자가 떠 있는 동안 페이지는 멈춰 있다: 동결하지 않는다
                        st.dialogs.insert(sess.to_string());
                        if s(&ev.params, "/type") == Some("beforeunload") {
                            // 앱이 끝나는 중에 에이전트 탭(세션에 넣지 않는 탭)이 이탈 확인 창을 띄우면 "떠나기"로 답한다: 그 창은 화면 밖 작업공간 창에 떠서
                            // 답할 사람이 없고, 답이 없으면 그 창이 닫히지 않아 앱이 끝나지 않는다. 사용자 탭의 확인 창은 건드리지 않는다(사용자가 답하고 취소할 수 있다).
                            // 기록을 지우고 닫는 중인 탭(`quiet_close`)도 같다: 닫으려고 새 탭 페이지로 보내는 이동이 띄운 창이다.
                            // 사용자가 조종권을 쥔 작업공간의 탭은 사용자 탭처럼 둔다(`session::asks_user`): 그 창은 사용자 앞에 있고 앱이 확인 창을 사용자에게 보인다
                            let agent_tab = st.tab_of_session.get(sess).and_then(|id| st.tabs.get(id)).is_some_and(|t| !crate::session::asks_user(&st, t));
                            if st.ignore_next_unload_open.remove(sess) {
                                // 앱이 기본 창을 막고 쥐고 있던 확인에 "머물기"로 이미 직접 답했다(`forget_suppressed_unload`): 이 열림은 뒤따르는 닫힘(`result: false`)이
                                // 종료 취소로 읽히지 않게 종료 확인 목록에 넣지 않고, 자동으로 떠나지도 않는다
                            } else if (agent_tab && self.session.is_closed()) || st.quiet_closing.contains(sess) {
                                leave = Some(sess.to_string());
                            } else {
                                st.unload_dialogs.insert(sess.to_string());
                            }
                        }
                    }
                }
                if let Some(sess) = leave {
                    crate::trace::log("an agent tab being closed asked to confirm leaving the page; leaving");
                    let me = self.clone();
                    tokio::spawn(async move {
                        let _ = me.cdp.page(&sess, "Page.handleJavaScriptDialog", json!({ "accept": true })).await;
                    });
                }
            }
            // 종료(Cmd+Q) 중에 이탈 확인 창이 취소로 닫혔다: 종료가 취소된 것이다
            "Page.javascriptDialogClosed" => {
                if let Some(x) = ev.session.as_deref() {
                    let was_open = {
                        let mut st = self.st.lock().unwrap();
                        st.dialogs.remove(x);
                        // 열림 알림이 유실됐더라도 닫힘이 왔으면 무시 표지가 다음 진짜 창에 남지 않게 지운다
                        st.ignore_next_unload_open.remove(x);
                        st.unload_dialogs.remove(x)
                    };
                    if was_open && ev.params.get("result").and_then(Value::as_bool) == Some(false) {
                        self.cancel_shutdown();
                    }
                }
            }
            "Target.detachedFromTarget" => {
                if let Some(sess) = s(&ev.params, "/sessionId") {
                    let mut st = self.st.lock().unwrap();
                    if st.bridge_sess.as_deref() == Some(sess) {
                        st.bridge_sess = None;
                    }
                    st.bridge_owned.remove(sess);
                    // 끝난 전용 워커·떨어진 iframe이 연 실시간 연결: 닫힘 알림 없이 떨어질 수 있다(소속을 지우기 전에)
                    crate::transfers::forget_session(&mut st, sess);
                    let tab = st.child_sessions.remove(sess);
                    // 이 iframe 문서의 no-store 표시와 늦게 붙은 도구 표시도 함께 지운다
                    if let (Some(tab), Some(frame)) = (tab, st.child_frames.remove(sess)) {
                        st.frame_no_store.remove(&(tab, frame));
                    }
                    st.child_hooks_late.remove(sess);
                    st.worker_sessions.remove(sess);
                }
            }
            "Runtime.bindingCalled" if s(&ev.params, "/name") == Some(js::VIS_BINDING) => {
                let tab = ev.session.as_deref().and_then(|x| self.st.lock().unwrap().tab_of_session.get(x).cloned());
                if let Some(tab) = tab {
                    let me = self.clone();
                    let visible = s(&ev.params, "/payload") == Some("visible");
                    tokio::spawn(async move {
                        if visible {
                            me.on_visible(&tab).await
                        } else {
                            me.st.lock().unwrap().tabs.hide(&tab, now_ms());
                            // 복사본을 떠났다(탭 전환·창이 가려짐): 데워 둔 진짜 주소의 숨은 대상을 닫는다
                            me.prewarm_release(&tab, "left the copy");
                        }
                    });
                }
            }
            // 복사본/되살림 덮개 위에서 한 입력(눌림·키·스크롤)
            "Runtime.bindingCalled" if s(&ev.params, "/name") == Some(crate::cover::BINDING) => {
                let tab = ev.session.as_deref().and_then(|x| self.st.lock().unwrap().tab_of_session.get(x).cloned());
                if let (Some(tab), Some(payload)) = (tab, s(&ev.params, "/payload")) {
                    self.cover_input(&tab, payload);
                }
            }
            "Page.frameStartedLoading" | "Page.frameStoppedLoading" => {
                let tab = ev.session.as_deref().and_then(|x| self.st.lock().unwrap().tab_of_session.get(x).cloned());
                if let (Some(tab), Some(frame)) = (tab, s(&ev.params, "/frameId")) {
                    if frame == tab {
                        let loading = ev.method.ends_with("StartedLoading");
                        if let Some(t) = self.st.lock().unwrap().tabs.get_mut(&tab) {
                            t.loading = loading;
                        }
                        // 되살림 이동이 커밋 없이 끝났을 수 있다(204): 그 되살림이 모은 것을 버려 다음 입력이 다시 되살리게 한다
                        if !loading {
                            self.revive_went_nowhere(&tab);
                            // 뒤로/앞으로 가기가 커밋 없이 끝났을 수 있다(멈춤 단추·204): 그 이동을 기다리던 문서 안 항목 검사를 다시 한다(`history::load_in_place_entry`)
                            self.traversal_stopped(&tab);
                        }
                    }
                }
            }
            // 주 프레임 이동의 요청(렌더러가 시작한 것만 온다)과 시작(모든 이동): 복사본에서 누른 링크를 기다리는 탭에서 사용자가 스스로 이동했는지 가린다(`copy_link`)
            "Page.frameRequestedNavigation" | "Page.frameStartedNavigating" => {
                let tab = ev.session.as_deref().and_then(|x| self.st.lock().unwrap().tab_of_session.get(x).cloned());
                if let (Some(tab), Some(frame), Some(url)) = (tab, s(&ev.params, "/frameId"), s(&ev.params, "/url")) {
                    if frame == tab {
                        if ev.method == "Page.frameStartedNavigating" {
                            self.link_nav_started(&tab, url, s(&ev.params, "/navigationType").unwrap_or(""));
                        } else if s(&ev.params, "/disposition") == Some("currentTab") {
                            self.link_nav_requested(&tab, url);
                        }
                        // 커밋된 웹 페이지가 스스로 `about:blank`로 가는 이동은 흔적을 남긴다(`navlog`)
                        if let Some(session) = ev.session.as_deref() {
                            self.note_blank_nav(&tab, session, &ev.method, &ev.params);
                        }
                        // 뒤로/앞으로 가기가 시작됐다: 커밋되기 전에는 문서 안에서 만든 항목의 문서를 불러오지 않는다(`load_in_place_entry`)
                        if ev.method == "Page.frameStartedNavigating" && s(&ev.params, "/navigationType").is_some_and(|k| k.starts_with("history")) {
                            self.st.lock().unwrap().history_traversal.insert(tab.clone(), std::time::Instant::now());
                        }
                    }
                }
            }
            // 같은 문서 안의 이동(`pushState`·`#`)과 뒤로/앞으로 가기도 기록의 현재 자리를 바꾼다
            "Page.navigatedWithinDocument" => {
                let tab = ev.session.as_deref().and_then(|x| self.st.lock().unwrap().tab_of_session.get(x).cloned());
                if let Some(tab) = tab {
                    self.mark_history(&tab);
                    // 동결 화면 안에서 다른 항목으로 갔다(뒤로/앞으로 가기, 복사본 안의 #): 복원이 문서 안에서 만든 항목이면 문서가 바뀌지 않았으니 그 항목의 문서를 불러온다.
                    // 어느 탭이든 본다(복제한 탭은 그 항목들을 그대로 받는다). 그 항목인지는 주소와 지금 문서로 가린다(`load_in_place_entry`)
                    if s(&ev.params, "/frameId") == Some(tab.as_str()) {
                        self.st.lock().unwrap().history_traversal.remove(&tab);
                        if s(&ev.params, "/url").is_some_and(|u| frozen_url::is_frozen(self.base(), u)) {
                            let me = self.clone();
                            tokio::spawn(async move { me.load_in_place_entry(&tab).await });
                        }
                    }
                }
            }
            // 사라진 프레임(iframe이 지워졌다)의 no-store 표시를 지운다. 다른 프로세스로 옮겨 가는 것(`swap`)은 새 세션이 이어받으니 지우지 않는다
            "Page.frameDetached" if s(&ev.params, "/reason") == Some("remove") => {
                if let (Some(sess), Some(frame)) = (ev.session.as_deref(), s(&ev.params, "/frameId")) {
                    let mut st = self.st.lock().unwrap();
                    if let Some(tab) = st.tab_of_session.get(sess).cloned() {
                        st.frame_no_store.remove(&(tab, frame.to_string()));
                    }
                }
            }
            "Page.frameNavigated" => {
                let tab = ev.session.as_deref().and_then(|x| self.st.lock().unwrap().tab_of_session.get(x).cloned());
                if let Some(t) = &tab {
                    self.mark_history(t);
                    // 이 프레임이 새 문서로 갔다: 앞 문서가 보낸 쓰기 요청은 지금 문서의 칸과 무관하다
                    if let Some(frame) = s(&ev.params, "/frame/id") {
                        let mut st = self.st.lock().unwrap();
                        if let Some(w) = st.writes.get_mut(t) {
                            w.forget_frame(frame);
                        }
                        // srcdoc·about:blank 같은 비-HTTP 문서로 이동한 하위 프레임은 Network.responseReceived가 오지 않으므로 옛 프레임의 no-store 표시를 지운다
                        if ev.params.pointer("/frame/parentId").is_some()
                            && s(&ev.params, "/frame/url").is_none_or(|u| !crate::util::is_http(u))
                        {
                            st.frame_no_store.remove(&(t.clone(), frame.to_string()));
                        }
                    }
                }
                if let (Some(tab), None) = (tab, ev.params.pointer("/frame/parentId")) {
                    // 도구를 늦게 심은 탭: 도구가 깔린 뒤에 확정된 새 문서로 가면 풀린다(도구가 처음부터 돈다)
                    {
                        let mut st = self.st.lock().unwrap();
                        let loader = s(&ev.params, "/frame/loaderId").unwrap_or("");
                        if st.hooks_late.get(&tab).is_some_and(|l| l.as_deref().is_some_and(|l| l != loader)) {
                            st.hooks_late.remove(&tab);
                        }
                        // 세션 저장이 POST 결과 문서를 알아보도록 지금 문서를 적어 둔다
                        st.cur_loader.insert(tab.clone(), loader.to_string());
                        st.cur_url.insert(tab.clone(), s(&ev.params, "/frame/url").unwrap_or("").to_string());
                        // 새 문서로 가면 이전 문서의 요청은 모두 취소됐다
                        st.transfers.remove(&tab);
                        // 렌더러가 죽었던 탭을 새로고침했거나 다른 곳으로 갔다: 새 렌더러가 새 문서를 그린다(`on_target_crashed`)
                        let was_crashed = st.tabs.get_mut(&tab).is_some_and(|t| std::mem::replace(&mut t.crashed, false));
                        if was_crashed && st.skip.get(&tab) == Some(&crate::policy::Skip::Crashed) {
                            st.skip.remove(&tab);
                        }
                    }
                    // 문서 안에서 만든 기록 항목에 닿았을 수 있다: 그 항목들을 만든 문서가 뒤로-앞으로 캐시에서 돌아왔거나(그 문서는 다른 항목의 것일 수 있다),
                    // 그 문서가 없어 항목의 주소를 새로 불러왔다(자리표시 화면이 복사본의 확대 단계 호스트에 열린다). `load_in_place_entry`가 가린다
                    self.st.lock().unwrap().history_traversal.remove(&tab);
                    let url = s(&ev.params, "/frame/url").unwrap_or("");
                    if (s(&ev.params, "/type") == Some("BackForwardCacheRestore") && frozen_url::is_frozen(self.base(), url)) || crate::history::misplaced(self.base(), url) {
                        let (me, tab) = (self.clone(), tab.clone());
                        tokio::spawn(async move { me.load_in_place_entry(&tab).await });
                    }
                    let me = self.clone();
                    let url = s(&ev.params, "/frame/url").unwrap_or("").to_string();
                    tokio::spawn(async move { me.on_main_navigated(&tab, &url).await });
                }
            }
            "Page.loadEventFired" => {
                let tab = ev.session.as_deref().and_then(|x| self.st.lock().unwrap().tab_of_session.get(x).cloned());
                if let Some(tab) = tab {
                    let me = self.clone();
                    tokio::spawn(async move { me.on_loaded(&tab).await });
                }
            }
            _ => {}
        }
    }

    /// 렌더러가 죽었다(`Target.targetCrashed`). `id`는 탭이거나 다른 프로세스 iframe의 대상이다.
    /// - 탭의 페이지가 죽었으면 그 탭은 크롬 오류 화면이다: 얼리지 않고(`Skip::Crashed`) 사용자가 새로고침할 때까지 둔다(주 프레임의 `Page.frameNavigated`가 푼다).
    ///   죽은 페이지에 동결을 되풀이하면 확인이 모두 실패해 "동결 실패"로만 보였다.
    /// - 죽은 렌더러의 세션이 연 실시간 연결(`transfers`)은 닫힘 알림 없이 끊겼으니 지운다: 남기면 그 탭이 연결을 쥔 라이브 앱으로 보인다.
    /// - 죽은 렌더러의 세션에 우리 힙 훑기가 끝나지 않고 남아 있었으면(`sense::HeapScans::killed`) 훑기가 죽인 것으로 보고 그 훑기가 훑던 사이트를 다시 훑지 않는다.
    ///   다른 프로세스 iframe이 죽었으면 탭의 사이트가 아니라 그 iframe의 사이트다(훑기를 보낼 때 그 세션의 최상위 프레임 주소로 적어 둔다).
    pub(crate) fn on_target_crashed(&self, id: &str, status: &str, code: i64) {
        let mut st = self.st.lock().unwrap();
        let (tab, session) = if st.tabs.get(id).is_some() {
            (id.to_string(), st.session_of_tab.get(id).cloned())
        } else {
            match st.child_frames.iter().find(|(_, f)| f.as_str() == id).map(|(sess, _)| sess.clone()) {
                Some(sess) => match st.child_sessions.get(&sess).cloned() {
                    Some(t) => (t, Some(sess)),
                    None => return,
                },
                None => return,
            }
        };
        let tab_host = st.tabs.get(&tab).and_then(|t| crate::liveapp::host_of(&t.url));
        let mut killed = session.as_deref().and_then(|s| st.heap_scans.killed(s));
        // 사이트를 모르고 보낸 훑기(프레임 트리에 주소가 없었다)가 탭 페이지를 죽였으면 탭의 사이트다. 다른 프로세스 iframe의 사이트는 여기서 알 길이 없다
        if let Some(hosts) = killed.as_mut().filter(|h| h.is_empty() && tab == id) {
            hosts.extend(tab_host.clone());
        }
        for h in killed.iter().flatten() {
            st.heap_scans.mark_unsafe(h);
        }
        // 죽은 렌더러의 세션이 연 실시간 연결은 닫혔다(닫힘 알림이 오지 않는다)
        if let Some(s) = session.as_deref() {
            crate::transfers::forget_session(&mut st, s);
        }
        if tab == id {
            if let Some(t) = st.tabs.get_mut(&tab) {
                t.crashed = true;
            }
            st.skip.insert(tab.clone(), crate::policy::Skip::Crashed);
        }
        drop(st);
        let what = if tab == id { "page" } else { "frame" };
        let host = tab_host.unwrap_or_default();
        let note = match &killed {
            Some(hosts) => format!("; it died during our heap scan, not scanning {} again", if hosts.is_empty() { "(unknown site)".to_string() } else { hosts.join(", ") }),
            None => String::new(),
        };
        crate::trace::log(format!("renderer of {what} {id} (tab {tab}, {host}) crashed: {status} code {code}{note}"));
    }

    /// 탭을 표에 올리고(새 탭이면 붙이고) 동결 주소 여부를 갱신한다.
    /// 공유 워커에는 붙지 않는다: 직접 붙인 세션은 워커가 끝나도 남고, 크로미움은 붙어 있는 공유 워커가 다시 시작되면 디버거를 기다리게 멈춰 세운다
    /// (`shared_worker_devtools_manager.cc`의 `pause_on_start = IsAttached()`). 그러면 그 사이트를 다시 열었을 때 공유 워커가 영영 시작하지 못했다.
    /// 공유 워커가 하는 일은 그 워커가 메시지로 깨운 탭이 하는 일(바뀐 제목, 탭의 요청)로만 센다.
    pub(crate) fn on_target_info(self: &Arc<Self>, info: &Value) {
        if s(info, "/type") != Some("page") {
            return;
        }
        // 미리 그리는 페이지는 탭이 아니다. 그것이 탭이 되면(활성화) 옛 탭을 이어받는다(`prerender`)
        if self.note_prerender(info) {
            return;
        }
        let (Some(id), url) = (s(info, "/targetId"), s(info, "/url").unwrap_or("")) else { return };
        // 동결 화면의 탭 줄 제목에 붙은 표지는 여기서 벗긴다: 탭 표 아래의 모든 읽는 곳(세션·보관함·목록·검색)은 원래 제목만 본다
        let title = crate::frozen_mark::tab_title(self.base(), url, s(info, "/title").unwrap_or(""));
        let (is_new, took_over, left, live_signal, verify, guessed, left_devtools) = {
            let mut st = self.st.lock().unwrap();
            // 크로미움이 버린 탭의 새 화면이면 옛 탭의 상태를 옮겨 온다. 그러면 새 탭이 아니라 같은 탭이다
            let took_over = self.take_over(&mut st, id, url);
            // 숨겨진 채 제목이 바뀌었는지(라이브 앱)는 갱신 전의 값과 견준다
            let live_signal = crate::focus::watch_target(&mut st, self.base(), id, url, title, now_ms());
            // 주소나 제목이 바뀌면 뒤로/앞으로 가기 기록을 다시 읽는다(`history`)
            let changed = st.tabs.get(id).is_none_or(|t| t.url != url || t.title != title);
            // 개발자 도구 화면으로 처음 보였던 대상이 일반 주소로 이동했다: 붙이지 않고 둔 탭이므로 5초 뒤 재시도(`retry_attach`)를 기다리지 않고 바로 붙인다
            let was_devtools = st.tabs.get(id).is_some_and(|t| crate::tabs::is_devtools_url(&t.url));
            let is_new = st.tabs.upsert(id, url, title, s(info, "/openerId"), now_ms());
            if changed {
                st.history_dirty.insert(id.to_string());
            }
            // `window.open`으로 열린 팝업 중 연 탭에 접근할 수 있는 것(로그인·결제 창): 연 탭이 얼면 안 된다(`Skip::Popup`)
            match (s(info, "/openerId"), info.get("canAccessOpener").and_then(Value::as_bool)) {
                (Some(opener), Some(true)) => {
                    st.popups.insert(id.to_string(), opener.to_string());
                }
                _ => {
                    st.popups.remove(id);
                }
            }
            // 개발자 도구 화면이 나타나거나 이동했다: 그 도구가 보는 탭을 표시한다(앱이 알려 준 탭, 아니면 앞에 있던 탭으로 짐작)
            let guessed = st.tabs.mark_devtools().guessed;
            // 브라우저 문맥(일반·시크릿·에이전트 격리·모름): 문맥은 탭이 사는 동안 바뀌지 않지만, 처음에 알아내지 못한 것은 계속 다시 알아본다(`retry_contexts`)
            let mut verify = false;
            if is_new {
                st.tab_ctx.insert(id.to_string(), s(info, "/browserContextId").map(String::from));
                verify = Inner::set_ctx_kind(&mut st, id) == crate::doc::CtxKind::Incognito;
            }
            // 복사본이 있는 동결 화면, 또는 복사본 없이 제목·주소만 보여 주는 자리표시 화면
            // (양식 전송(POST) 결과의 복사본 주소(`p=1`)는 복사본이 없어져도 자리표시 화면이다: 사이트가 원래 주소로 보내지 않는다)
            let entry = frozen_url::parse(self.base(), url).and_then(|p| {
                let has_copy = self.store.meta(&p.id).is_some();
                (has_copy || ((p.lazy || p.post) && p.orig.is_some())).then(|| (p.id, !has_copy, p.orig))
            });
            let mut left = None;
            match entry {
                Some((copy, lazy, orig)) => {
                    if st.frozen.get(id).is_none_or(|f| f.copy != copy) {
                        // 닫은 탭 다시 열기·뒤로/앞으로 가기로 최근 복사본이 다시 보인다: 이제 이 탭이 쥔 복사본이다
                        if !lazy {
                            self.store.adopt(&copy);
                        }
                        // 보관 항목을 다시 열려고 복사본을 붙들어 둔 것(`Controller::archive_take`)은 이 탭이 쥐었으니 놓는다
                        crate::controller::release_handoff(&mut st, &copy);
                        // 세션 복원이 이 화면에 맡긴 위치(지난 실행의 읽던 자리): 복사본은 그 자리로 가고, 자리표시는 되살린 페이지를 그 자리로 맞춘다
                        let resume = st.reading_at.remove(&(id.to_string(), copy.clone()));
                        left = st.frozen.insert(id.to_string(), FrozenRt { copy, home: None, lazy, orig, mem: None, resume, seen: None }).map(|f| f.copy);
                    }
                }
                None => left = st.frozen.remove(id).map(|f| f.copy),
            }
            if left.is_some() { st.interrupted_history.remove(id); }
            if changed && !self.session.is_closed()
                && st.tabs.get(id).is_some_and(|tab| crate::session::persists(&st, tab)) {
                self.sync_edits.notify_one();
            }
            (is_new, took_over, left, live_signal, verify, guessed, was_devtools && !crate::tabs::is_devtools_url(url))
        };
        if !guessed.is_empty() {
            self.check_devtools_guess(guessed);
        }
        if verify {
            // 처음 보는 문맥: 에이전트가 방금 만든 격리 문맥일 수 있으니 문맥 목록을 새로 읽어 다시 가른다
            let me = self.clone();
            tokio::spawn(async move { me.verify_new_context().await });
        }
        // 버려진 탭의 대상 정보가 바뀌었다: 사용자가 다시 봐서 화면을 불러왔을 수 있다(방금 버려진 새 화면이면 아니다)
        if !took_over && self.st.lock().unwrap().discarded.contains(id) {
            let me = self.clone();
            tokio::spawn(async move { me.wake_discarded().await });
        }
        if let Some(url) = live_signal {
            self.mark_live_app(id, &url, crate::liveapp::Reason::TitleWhileHidden);
        }
        // 팝업이 열렸는데 연 탭이 이미 얼어 있다(얼리는 것과 팝업이 열리는 것이 겹쳤다): 팝업의 메시지가 닿도록 연 탭을 바로 되살린다
        if is_new {
            let opener = {
                let st = self.st.lock().unwrap();
                st.popups.get(id).filter(|o| st.frozen.contains_key(*o)).cloned()
            };
            if let Some(opener) = opener {
                let me = self.clone();
                tokio::spawn(async move {
                    let _ = me.user_revive(&opener).await;
                });
            }
        }
        // 복원이 못 열어 세션에 이어 적던 탭이 늦게 동결 화면이 됐거나 사용자가 이동했다: 이제 그 탭이 세션의 주인이다
        if self.settle_carried(id) {
            self.request_save();
        }
        // 동결 화면을 떠났다(링크·주소 입력으로 이동): 아무 탭도 안 쓰면 복사본을 지운다.
        // 이동 중에 오는 옛 주소의 이벤트로 잘못 떠난 것으로 보일 수 있어, 잠시 뒤에도 떠난 상태일 때만 지운다.
        if let Some(copy) = left {
            let me = self.clone();
            let tab = id.to_string();
            // 되살리느라 떠난 것이면 기록 항목이 원래 주소로 바뀌었으므로 복사본을 남기지 않는다. 링크·주소 입력으로 떠났으면 뒤로 가기가 쓸 수 있게 남긴다.
            let spent = self.st.lock().unwrap().reviving_to.remove(id);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(400)).await;
                if !me.st.lock().unwrap().frozen.get(&tab).is_some_and(|f| f.copy == copy) {
                    if spent { me.release_spent_copy(&copy) } else { me.release_copy(&copy) }
                }
            });
        }
        if is_new {
            // 창 번호는 붙기를 기다리지 않고 바로 읽는다(창은 브라우저가 아는 것이라 붙기 전에도 묻는다). 붙는 데 몇 초 걸리는 탭이 그동안
            // 창 번호 없음(0)으로 남으면 세션 저장이 그 탭을 혼자만의 창으로 적는다(방금 연 탭이 있는 채 끝내면 창이 갈라져 저장됐다)
            let (me, tab) = (self.clone(), id.to_string());
            tokio::spawn(async move { me.update_window(&tab).await });
            self.start_attach(id);
        } else if left_devtools {
            let (me, tab) = (self.clone(), id.to_string());
            tokio::spawn(async move {
                let _ = me.attach(&tab).await;
            });
        }
    }

    /// 새로 발견한 탭에 붙인다. 자동 붙이기가 켜져 있으면 그 이벤트(`adopt`)가 붙이므로 잠시 기다리고, 오지 않을 때만 직접 붙인다.
    fn start_attach(self: &Arc<Self>, id: &str) {
        let me = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            if me.auto_attach.load(Ordering::SeqCst) {
                let end = std::time::Instant::now() + Duration::from_secs(3);
                while std::time::Instant::now() < end {
                    if me.st.lock().unwrap().attaching.contains(&id) || me.st.lock().unwrap().tabs.get(&id).is_none() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            let _ = me.attach(&id).await;
        });
    }

    pub(crate) fn on_target_gone(self: &Arc<Self>, id: &str) {
        let mut st = self.st.lock().unwrap();
        Self::forget_discard(&mut st, id);
        st.recently_gone.insert(id.to_string(), now_ms());
        st.reconciled.remove(id);
        let gone = st.tabs.remove(id);
        if gone.is_some() {
            crate::discard::remember_closed(&mut st, id);
        }
        // 세션에 남지 않는 탭(시크릿 창·에이전트 작업공간)인가: 표시를 지우기 전에 가려 둔다. 그런 탭의 복사본은 최근 복사본으로 남기지 않는다
        let excluded = st.private.contains(id) || st.no_session.contains(id) || gone.as_ref().is_some_and(|t| crate::session::kept_out(&st, t));
        st.tabs.mark_devtools();
        st.transfers.remove(id);
        st.uncertain.remove(id);
        st.capture_requests.remove(id);
        st.worker_sessions.retain(|_, tab| tab != id);
        st.own_fetch.remove(id);
        st.unload_prompted.remove(id);
        st.live_tabs.remove(id);
        st.post_copies.remove(id);
        st.reviving_to.remove(id);
        st.popups.remove(id);
        st.popups.retain(|_, opener| opener != id);
        st.writes.remove(id);
        if let Some(sess) = st.session_of_tab.remove(id) {
            st.tab_of_session.remove(&sess);
        }
        st.child_sessions.retain(|_, t| t != id);
        let State { child_sessions, child_frames, busy, .. } = &mut *st;
        child_frames.retain(|sess, _| child_sessions.contains_key(sess));
        busy.remove(id);
        st.prune_child_marks();
        st.lease_gen.remove(id);
        st.flying.remove(id);
        st.no_session.remove(id);
        st.user_taken.remove(id);
        st.user_held.remove(id);
        st.hooks_late.remove(id);
        let seen = st.frozen.remove(id).map(|f| f.copy);
        st.shots.remove(id);
        st.probes.remove(id);
        st.restore.remove(id);
        st.reading_at.retain(|(t, _), _| t != id);
        st.cover.remove(id);
        st.link_go.remove(id);
        st.link_sent.remove(id);
        st.nav_watch.remove(id);
        st.skip.remove(id);
        st.retry_after.remove(id);
        st.attaching.remove(id);
        st.attach_retry.remove(id);
        st.docs.remove(id);
        st.cur_loader.remove(id);
        st.cur_url.remove(id);
        st.canvas_docs.remove(id);
        st.private.remove(id);
        st.ctx_kind.remove(id);
        st.tab_ctx.remove(id);
        st.history.remove(id);
        st.interrupted_history.remove(id);
        st.history_dirty.remove(id);
        st.history_built.remove(id);
        st.in_place_check.remove(id);
        st.history_traversal.remove(id);
        st.tab_group.remove(id);
        crate::focus::forget_tab(&mut st, id);
        self.capture_locks.forget(id);
        let State { unload_dialogs, ignore_next_unload_open, page_enabled, dialogs, tab_of_session, .. } = &mut *st;
        unload_dialogs.retain(|sess| tab_of_session.contains_key(sess));
        ignore_next_unload_open.retain(|sess| tab_of_session.contains_key(sess));
        page_enabled.retain(|sess| tab_of_session.contains_key(sess));
        dialogs.retain(|sess| tab_of_session.contains_key(sess));
        drop(st);
        self.navlog.forget(id);
        // 이 탭을 위해 데워 둔 숨은 대상이 있으면 닫는다
        self.prewarm_forget(id);
        // 사용자가 탭을 닫았다(복원 중에 앱이 닫는 시작 탭, 끝내는 중에 닫히는 탭, 시크릿·에이전트 탭은 아니다): 크롬의 닫은 탭 목록에 이번 실행의 항목이 생겼다.
        // 건드리지 않은 새 탭 페이지는 크로미움이 목록에 넣지 않으므로 세지 않는다(`session::recorded_on_close`)
        if gone.as_ref().is_some_and(crate::session::recorded_on_close) && !excluded && self.session_ready.load(std::sync::atomic::Ordering::SeqCst) && !self.session.is_closed() {
            self.closed_this_run.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        // 복원이 못 열어 세션에 이어 적던 탭을 사용자가 닫았다: 다음 실행에 되살아나지 않게 빼고, 지켜 주던 복사본도 놓는다
        self.settle_carried(id);
        if gone.is_some() && !excluded && !self.session.is_closed() {
            self.sync_edits.notify_one();
        }
        // 탭을 닫으면 그 탭의 복사본도 지운다. 같은 복사본을 보는 다른 탭(탭 복제)이 있으면 그 탭이 닫힐 때까지 남긴다.
        // 앱이 끝나는 중에 닫히는 탭의 복사본은 다음 실행의 세션이 쓴다(`release_copy`가 가린다).
        for copy in seen.into_iter().chain(self.store.by_target(id)) {
            if excluded {
                self.drop_excluded_copy(&copy);
            } else {
                self.release_copy(&copy);
            }
        }
        // 닫힌 탭이 다음 실행에 되살아나지 않도록 곧바로 저장한다(마지막 창이면 주기 저장 전에 앱이 끝날 수 있다). 종료 중이면 저장이 막혀 있다.
        self.request_save();
    }

    /// 탭에 직접 세션을 붙이고 페이지 쪽 도구를 심는다(이미 붙인 탭은 건너뛴다). 자동 붙이기가 없을 때와 안 왔을 때의 길이다.
    /// 개발자 도구 화면(`devtools://`)에는 붙지 않는다: 표에만 올라 도구가 보는 탭을 지키는 데 쓰인다(`TabTable::mark_devtools`). 얼릴 수도 세션에 남길 수도 없는 화면인데
    /// 붙이면 입력 추적 도구(`js::TRACKER`)가 누를 때마다 shadow root까지 문서 전체를 훑는다. 개발자 도구는 노드가 수만 개라(헤드리스 실측 약 6만 7천 개)
    /// 개발자 도구 안의 누름 한 번에 15ms 남짓씩 두 번 멈췄다(도구 없이는 1ms 안팎).
    pub(crate) async fn attach(self: &Arc<Self>, id: &str) -> Result<()> {
        if self.st.lock().unwrap().tabs.get(id).is_some_and(|t| crate::tabs::is_devtools_url(&t.url)) {
            return Ok(());
        }
        if !self.st.lock().unwrap().attaching.insert(id.to_string()) {
            return Ok(());
        }
        let done = async {
            let r = self.cdp.browser("Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await?;
            let Some(sess) = s(&r, "/sessionId").map(String::from) else { return Err(crate::error::other("attach returned no session")) };
            self.prepare(id, &sess).await.await?;
            self.finish_attach(id, &sess).await?;
            // 앞서 붙이다 실패해 도구가 확인되지 않은 채 출발한 탭(`adopt`)이 다시 붙었다: 이제 도구가 있다
            if matches!(self.st.lock().unwrap().hooks_late.get(id), Some(None)) {
                self.note_hooks_installed(id, &sess).await;
            }
            Ok(Some(sess))
        }
        .await;
        match done {
            Ok(_) => {
                self.st.lock().unwrap().reconciled.remove(id);
                Ok(())
            }
            Err(e) => {
                // 대상 맞추기가 올린 페이지가 그 사이 닫혔다(닫힘 이벤트는 이미 지나갔다): 남겨 두면 닫힌 탭이 표와 세션에 남아 다음 실행에 다시 열린다
                if is_no_such_target(&e.to_string()) && self.st.lock().unwrap().reconciled.contains(id) {
                    crate::trace::log(format!("targets: the adopted page {id} no longer exists, dropping it"));
                    self.on_target_gone(id);
                    return Err(e);
                }
                self.attach_failed(id, &e.to_string());
                Err(e)
            }
        }
    }

    /// 세션을 붙이지 못했다(도구를 심는 호출이 실패하거나 시간이 지났다): 붙는 중 표시를 풀고 쉬었다가 다시 붙여 보게 적는다.
    /// 풀지 않으면 `attach`가 "이미 붙는 중"이라며 영영 다시 붙이지 않고, 붙지 않은 탭은 동결 대상에서 조용히 빠진 채(`policy::Skip::NoSession`) 메모리를 쥐고 있었다.
    pub(crate) fn attach_failed(&self, id: &str, why: &str) {
        let (sess, tries) = {
            let mut st = self.st.lock().unwrap();
            // 이미 붙었다면(붙인 뒤의 뒷일이 실패했다) 붙은 탭의 표시는 그대로 둔다
            if st.tabs.get(id).is_none_or(|t| t.attached) {
                st.attach_retry.remove(id);
                return;
            }
            st.attaching.remove(id);
            // 실패한 세션의 대응은 지운다: 다시 붙이면 새 세션이 이 탭의 세션이 된다
            let sess = st.session_of_tab.remove(id);
            if let Some(s) = &sess {
                st.tab_of_session.remove(s);
            }
            let base = st.tuning.attach_retry_ms;
            let slot = st.attach_retry.entry(id.to_string()).or_insert((0, 0));
            slot.0 += 1;
            slot.1 = now_ms() + base.saturating_mul(1 << (slot.0 - 1).min(5)).min(60_000);
            (sess, slot.0)
        };
        crate::trace::log(format!("attach {id} failed ({tries}): {why}"));
        // 쓸 수 없게 된 세션은 놓는다(되도록)
        if let Some(sess) = sess {
            let cdp = self.cdp.clone();
            tokio::spawn(async move {
                let _ = cdp.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
            });
        }
    }

    /// 주기마다: 붙지 못한 탭을 다시 붙여 본다. 붙이기가 한 번 실패하거나 어디선가 끊겨 붙지 않은 채 남은 탭을 찾아내(5초 넘게 붙는 중도 아니다) 같은 길로 다시 붙인다.
    /// 버려진 탭(`discard`)은 사용자가 다시 볼 때 따로 붙는다.
    pub(crate) fn retry_attach(self: &Arc<Self>) {
        const TRIES: u32 = 8;
        let now = now_ms();
        let due: Vec<String> = {
            let mut st = self.st.lock().unwrap();
            // 개발자 도구 화면은 일부러 붙이지 않는다(`attach`)
            let lost: Vec<String> = st.tabs.list().into_iter()
                .filter(|t| !t.attached && !st.attaching.contains(&t.id) && !st.discarded.contains(&t.id) && !crate::tabs::is_devtools_url(&t.url)).map(|t| t.id).collect();
            for id in &lost {
                st.attach_retry.entry(id.clone()).or_insert((0, now + 5_000));
            }
            // 이미 붙었거나 닫힌 탭의 표시는 지운다
            let State { attach_retry, tabs, discarded, attaching, .. } = &mut *st;
            attach_retry.retain(|id, _| tabs.get(id).is_some_and(|t| !t.attached) && !discarded.contains(id));
            attach_retry.iter().filter(|(id, (n, at))| *at <= now && *n < TRIES && !attaching.contains(*id)).map(|(id, _)| id.clone()).collect()
        };
        for id in due {
            let me = self.clone();
            tokio::spawn(async move {
                crate::trace::log(format!("attach {id}: trying again"));
                // 한 번 시도할 때마다 다음 시각을 미뤄 두어(성공하면 지워진다) 같은 탭에 시도가 겹치지 않게 한다
                let _ = me.attach(&id).await;
            });
        }
    }

    /// 자동 붙이기로 온 탭 세션: 도구를 심은 뒤에야 멈춰 선 페이지를 출발시킨다(실패해도 반드시 출발시킨다).
    async fn adopt(self: &Arc<Self>, info: Value, sess: String, waiting: bool) {
        let resume = || async { if waiting { let _ = self.cdp.page(&sess, "Runtime.runIfWaitingForDebugger", json!({})).await; } };
        let Some(id) = s(&info, "/targetId").map(String::from) else { return resume().await };
        // 개발자 도구 화면은 표에만 올리고 도구를 심지 않는다(`attach`의 설명). 출발만 시킨다. 세션은 떼지 않는다: 같은 연결의 다른 쓰는 곳이 직접 붙인 세션도
        // 이 이벤트로 오는데 구별할 수 없고, 아무 도메인도 켜지 않은 세션은 이벤트를 보내지 않는다
        if crate::tabs::is_devtools_url(s(&info, "/url").unwrap_or("")) {
            self.on_target_info(&info);
            return resume().await;
        }
        // 미리 그리는 페이지는 탭이 아니다: 적어 두고(`prerender`), 멈춘 채 두지 않게 출발시킨 뒤 뗀다. 탭이 되면 그때 붙인다
        if crate::prerender::is_hidden_page(&info) {
            self.on_target_info(&info);
            resume().await;
            let _ = self.cdp.browser("Target.detachFromTarget", json!({ "sessionId": sess })).await;
            return;
        }
        if !self.st.lock().unwrap().attaching.insert(id.clone()) {
            return resume().await;
        }
        // 탭 표에 먼저 올린다(발견 이벤트보다 늦게 와도 `attached`·창 번호를 적을 자리가 있어야 한다)
        self.on_target_info(&info);
        // 크로미움이 버린 탭의 새 화면이다: 렌더러가 없어 붙인 세션은 아무 명령에도 답하지 못하고, 멈춰 선 채 붙었다면 탭을 다시 불러오는 일도 막는다.
        // 놓아 주고, 사용자가 탭을 다시 보면 그때 붙인다(`discard`)
        if self.release_discarded(&id, &sess).await {
            return;
        }
        // 도구를 심는 명령을 다 보내고 답을 기다리지 않고 곧바로 출발시킨다: 세션이 받은 차례대로 처리하므로 스크립트는 문서의 첫 스크립트보다 먼저 자리를 잡는다.
        // 다른 프로세스에서 새로 뜨는 `target=_blank` 팝업은 출발시키기 전에는 `Page.enable`에도 답하지 않는다(실측): 답을 기다렸다 출발시키면 `RESUME_BOUND`를 꼬박 멈춰 섰다.
        // 보내는 일 자체가 늦으면(시험의 `inject_prepare_delay`) 한도에서 먼저 출발시키고 심는 일은 이어서 마친다(스크립트는 `runImmediately`로 이미 열린 문서에도 돈다).
        let mut sending = Box::pin(self.prepare(&id, &sess));
        // 도구가 확인되기 전에 출발한 탭은 그 사이의 입력(사용자가 건드리기 전의 값)을 놓쳤을 수 있다: 출발시키기 전에 표시하고,
        // 도구를 다 심으면 그 시점의 문서를 적어 둔다. 그 문서를 떠나는 이동(새 문서는 처음부터 도구가 돈다)에서 풀린다.
        let ready = match tokio::time::timeout(RESUME_BOUND, &mut sending).await {
            Ok(replies) => {
                resume().await;
                let r = replies.await;
                // 심는 명령이 실패했다: 도구 없이 출발했을 수 있다
                if waiting && r.is_err() {
                    self.st.lock().unwrap().hooks_late.insert(id.clone(), None);
                }
                r
            }
            Err(_) => {
                if waiting {
                    self.st.lock().unwrap().hooks_late.insert(id.clone(), None);
                }
                resume().await;
                let r = sending.await.await;
                if waiting && r.is_ok() {
                    self.note_hooks_installed(&id, &sess).await;
                }
                r
            }
        };
        match ready {
            Ok(()) => {
                if let Err(e) = self.finish_attach(&id, &sess).await {
                    self.attach_failed(&id, &e.to_string());
                }
            }
            // 도구를 심지 못했다: 이 세션은 쓸 수 없다. 놓고 다시 붙여 본다(`retry_attach`)
            Err(e) => self.attach_failed(&id, &e.to_string()),
        }
    }

    /// 늦게 심은 도구가 다 깔렸다: 그 시점의 주 문서를 적어 둔다(이 문서는 도구가 늦게 돌았다).
    /// 도구가 붙을 때까지 사용자가 이 문서를 만진 적이 없으면(`js::FROM_START`) 도구가 붙기 전에 친 글이 있을 수 없으므로 표시를 바로 푼다: 문서 시작부터 지켜본 것과 같다.
    /// 만졌다면 표시를 남기고, 그 문서는 보수적으로 확인한다(`js::GUARD`의 `late`: 보이는 글 칸에 글이 있으면 입력 중). 문서를 떠나는 이동에서 풀린다.
    async fn note_hooks_installed(&self, id: &str, sess: &str) {
        let tree = self.cdp.page(sess, "Page.getFrameTree", json!({})).await.ok();
        let loader = tree.as_ref().and_then(|t| s(t, "/frameTree/frame/loaderId")).unwrap_or("").to_string();
        let from_start = crate::page::eval_top(&self.cdp, sess, id, js::FROM_START).await.ok().and_then(|v| v.as_str().map(|x| x == "from-start")).unwrap_or(false);
        let mut st = self.st.lock().unwrap();
        if from_start {
            st.hooks_late.remove(id);
        } else if let Some(slot) = st.hooks_late.get_mut(id) {
            *slot = Some(loader);
        }
    }

    /// 늦게 심은 iframe 도구가 다 깔렸다: 도구가 붙을 때까지 사용자가 이 iframe 문서를 만진 적이 없으면(`js::FROM_START`) 도구가 붙기 전에 친 글이 있을 수 없으므로 표시를 푼다.
    /// 만졌거나 도구가 이 문서에 없으면 표시를 남긴다: 그 iframe은 세션이 떨어질 때까지 보수적으로 확인한다(`freeze`의 `late`).
    async fn note_child_hooks_installed(&self, child: &str) {
        let Some(frame) = self.st.lock().unwrap().child_frames.get(child).cloned() else { return };
        let from_start = crate::page::eval_top(&self.cdp, child, &frame, js::FROM_START).await.ok().and_then(|v| v.as_str().map(|x| x == "from-start")).unwrap_or(false);
        if from_start {
            self.st.lock().unwrap().child_hooks_late.remove(child);
        }
    }

    /// 세션을 등록하고 이벤트 구독·스크립트를 심는다. 페이지 문서가 시작되기 전에 끝나야 하는 일만 한다.
    /// 명령을 다 보내면 끝나고(`send_setup`), 돌려준 일이 그 답을 기다린다: 멈춰 선 페이지는 그 사이에 출발시킨다(`adopt`).
    async fn prepare<'a>(&'a self, id: &str, sess: &'a str) -> BoxFuture<'a, Result<()>> {
        {
            let mut st = self.st.lock().unwrap();
            st.tab_of_session.insert(sess.to_string(), id.to_string());
            st.session_of_tab.insert(id.to_string(), sess.to_string());
        }
        let delay = self.prepare_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let setup = self.send_setup(sess, true);
        let served = self.server.attach(&self.cdp, sess);
        Box::pin(async move {
            setup.await?;
            served.await
        })
    }

    /// 커밋을 보지 못한 탭의 지금 주 프레임 문서를 프레임 트리로 알아 둔다(`State::cur_url`). 그 사이 커밋이 왔으면 그쪽이 더 새롭다: 비어 있을 때만 적는다.
    pub(crate) async fn learn_cur_doc(&self, id: &str, sess: &str) {
        if let Ok(tree) = self.cdp.page(sess, "Page.getFrameTree", json!({})).await {
            if let (Some(url), Some(loader)) = (s(&tree, "/frameTree/frame/url"), s(&tree, "/frameTree/frame/loaderId")) {
                let mut st = self.st.lock().unwrap();
                if !st.cur_url.contains_key(id) {
                    st.cur_url.insert(id.to_string(), url.to_string());
                    st.cur_loader.insert(id.to_string(), loader.to_string());
                }
            }
        }
    }

    /// 출발한 페이지에 대해: 창 번호, 붙음 표시, 되살린 탭의 스크롤, 지금 보이는지.
    async fn finish_attach(self: &Arc<Self>, id: &str, sess: &str) -> Result<()> {
        if let Ok(w) = self.cdp.browser("Browser.getWindowForTarget", json!({ "targetId": id })).await {
            if let (Some(wid), Some(t)) = (w.get("windowId").and_then(Value::as_i64), self.st.lock().unwrap().tabs.get_mut(id)) {
                t.window_id = wid;
            }
        }
        if let Some(t) = self.st.lock().unwrap().tabs.get_mut(id) {
            t.attached = true;
        }
        // 세션 복원으로 연 탭: 첫 이동이 붙기 전에 끝났을 수 있으니 붙인 뒤에도 저장 위치를 맞춘다. 그 커밋은 보지 못했으므로 지금 문서를 프레임 트리로 알아 둔다
        // (그 사이 커밋이 왔으면 그쪽이 더 새롭다: 비어 있을 때만 적는다). 아직 빈 문서면 진짜 페이지가 커밋될 때 시작한다(`claim_restore`)
        let unknown = {
            let st = self.st.lock().unwrap();
            st.restore.contains_key(id) && !st.cur_url.contains_key(id)
        };
        if unknown {
            self.learn_cur_doc(id, sess).await;
        }
        let start_restore = {
            let mut st = self.st.lock().unwrap();
            !st.frozen.contains_key(id) && self.claim_restore(&mut st, id)
        };
        if start_restore {
            let me = self.clone();
            let id = id.to_string();
            tokio::spawn(async move { me.restore_scroll(&id).await });
        }
        self.install_vis(id, sess).await;
        // 지금 보이는 탭인가
        if let Ok(m) = crate::page::metrics(&self.cdp, sess, id).await {
            if m.visible {
                self.on_visible(id).await;
            }
        }
        Ok(())
    }

    /// 보이기 바인딩을 탭 최상위 문서의 격리 세계에 놓는다. `Runtime`을 켜지 않으므로(켜면 페이지가 알아챌 수 있다) 바인딩은 새로 생긴 문맥에
    /// 저절로 놓이지 않는다(실측): 세계를 먼저 만들고(이미 있으면 그것) 그 이름의 문맥에 놓는다. 문서가 바뀔 때마다 부른다.
    async fn install_vis(&self, id: &str, sess: &str) {
        let _ = crate::page::top_world(&self.cdp, sess, id).await;
        let _ = self.cdp.page(sess, "Runtime.addBinding", json!({ "name": js::VIS_BINDING, "executionContextName": js::WORLD })).await;
        // 복사본/덮개 위의 입력을 받는 바인딩(`cover`)
        let _ = self.cdp.page(sess, "Runtime.addBinding", json!({ "name": crate::cover::BINDING, "executionContextName": js::WORLD })).await;
        // 앱의 바인딩(`Settings::page_bindings`, 크롬 설정 화면의 탭리플 칸 등)
        for name in &self.page_bindings {
            let _ = self.cdp.page(sess, "Runtime.addBinding", json!({ "name": name, "executionContextName": js::WORLD })).await;
        }
    }

    /// 세션 하나(탭 또는 iframe)에 이벤트 구독과 페이지 쪽 스크립트를 심는다. `top`이면 탭 전체용 구독도 켠다.
    /// 스크립트는 모두 격리 세계에 심는다: 페이지 세계에는 전역도, 바꾼 프로토타입도 남기지 않는다(`js` 머리말).
    async fn setup_session(&self, sess: &str, top: bool) -> Result<()> {
        self.send_setup(sess, top).await
    }

    /// `setup_session`의 명령을 모두 지금(부르는 즉시) 차례대로 보내고, 답을 기다리는 일만 돌려준다. 세션은 받은 차례대로 처리하므로 이 뒤에 보낸 출발 명령
    /// (`Runtime.runIfWaitingForDebugger`)보다 스크립트가 먼저 자리를 잡는다. 답을 하나씩 기다리며 보내면 열두 번 남짓 왕복(약 50ms)하는 동안 페이지가 멈춰 서고,
    /// 다른 프로세스에서 새로 뜨는 페이지(`target=_blank` 링크, `noopener` 팝업)는 출발하기 전에는 `Page.enable`에 답하지 않아 `RESUME_BOUND`(1.2초)를 꼬박 멈춰 섰다.
    fn send_setup<'a>(&'a self, sess: &'a str, top: bool) -> impl Future<Output = Result<()>> + Send + 'a {
        // 답이 실패하면: 붙이기를 실패로 본다(`Must`), 로그만 남긴다(`Log`), 무시한다(`Quiet`). `Page.enable`이 끝나면 적어 둔다(`Enable`)
        enum On {
            Enable,
            Must,
            Log(&'static str),
            Quiet,
        }
        let c = &self.cdp;
        let mut sent = Vec::new();
        let mut send = |on: On, method: &str, params: Value| sent.push((on, c.page_now(sess, method, params)));
        let binding = |name: &str| json!({ "name": name, "executionContextName": js::WORLD });
        let script = |source: &str| json!({ "source": source, "worldName": js::WORLD, "runImmediately": true });
        let network = || json!({ "maxTotalBufferSize": 0, "maxResourceBufferSize": 0, "maxPostDataSize": crate::writes::MAX_BODY });
        if top {
            send(On::Enable, "Page.enable", json!({}));
            // 지금 있는 격리 세계에 놓는다. 새 문서의 세계에는 이동마다 다시 놓는다(`install_vis`)
            send(On::Must, "Runtime.addBinding", binding(js::VIS_BINDING));
            send(On::Must, "Runtime.addBinding", binding(crate::cover::BINDING));
            for name in &self.page_bindings {
                send(On::Log("page binding not installed"), "Runtime.addBinding", binding(name));
            }
            // 동결 화면(복사본)에서 한 눌림·키·스크롤을 컨트롤러에 알리는 스크립트(`cover`): 복사본 문서가 아니면 바로 끝난다
            send(On::Must, "Page.addScriptToEvaluateOnNewDocument", script(&crate::cover::copy_rec_script(self.base())));
            // 동결 화면의 스크롤 자리는 컨트롤러만 맞춘다: 브라우저의 기록 스크롤 복원을 거둔다(`revive::copy_scroll_script`). 복사본 문서가 아니면 바로 끝난다
            send(On::Must, "Page.addScriptToEvaluateOnNewDocument", script(&crate::revive::copy_scroll_script(self.base())));
            // 주 프레임 문서의 메서드·Cache-Control을 보려고 켠다(`doc`). 응답 본문은 쌓지 않는다(버퍼 0). 요청 본문은 작은 것만 이벤트에 실려 오고
            // 같은 출처로 간 `fetch`·XHR 쓰기의 것만 메모리에 잠시 쥔다(`writes`: AJAX 저장이 입력 중인 칸을 저장했는지 가리는 데만 쓴다).
            send(On::Must, "Network.enable", network());
            send(On::Must, "Page.addScriptToEvaluateOnNewDocument", script(js::VIS_HOOK));
            // 뷰포트 밖까지 찍는 동안 페이지에 `resize`가 가지 않게 하는 처리기(`freeze::quiet`): 페이지의 처리기보다 먼저 붙어야 해서 문서마다 미리 심는다
            send(On::Must, "Page.addScriptToEvaluateOnNewDocument", script(crate::freeze::quiet::HOOK));
            // 앱의 추가 문서 스크립트(`Settings::page_scripts`, 크롬 설정 화면의 탭리플 항목 등). 스스로 주소를 보고 할 일이 없으면 바로 끝난다.
            // 심지 못해도 탭을 붙이는 일은 이어 간다: 이 스크립트가 없어도 동결·입력 확인은 그대로 돈다
            for source in &self.page_scripts {
                send(On::Log("page script not installed"), "Page.addScriptToEvaluateOnNewDocument", script(source));
            }
        } else {
            // 다른 프로세스의 iframe이 하는 업로드도 본다(`transfers`). 실패해도 입력·미디어 확인에는 지장이 없다
            send(On::Quiet, "Network.enable", network());
        }
        send(On::Must, "Page.addScriptToEvaluateOnNewDocument", script(js::TRACKER));
        // 다른 프로세스의 iframe도 자기 세션으로 붙게 한다(입력·미디어 확인용)
        // 멈춘 채 붙으므로 도구를 심은 뒤 출발시킨다(`on_child_attached`)
        send(On::Must, "Target.setAutoAttach", json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }));
        async move {
            // 이미 다 보냈다: 차례대로 기다려도 걸리는 시간은 가장 늦은 답만큼이다
            for (on, reply) in sent {
                match (on, reply.await) {
                    (On::Enable, Ok(_)) => {
                        self.st.lock().unwrap().page_enabled.insert(sess.to_string());
                    }
                    (On::Enable | On::Must, Err(e)) => return Err(e),
                    (On::Log(what), Err(e)) => crate::trace::log(format!("{what}: {e}")),
                    _ => {}
                }
            }
            Ok(())
        }
    }

    fn on_child_attached(self: &Arc<Self>, ev: &Event) {
        // 브라우저 수준 자동 붙이기로 온 탭(세션 없는 이벤트)
        if ev.session.is_none() {
            // 확장 서비스 워커 같은 페이지가 아닌 대상(확장 다리, `bridge`)에 우리가 붙은 것은 탭이 아니다
            if s(&ev.params, "/targetInfo/type") != Some("page") {
                return;
            }
            let waiting = ev.params.get("waitingForDebugger").and_then(Value::as_bool) == Some(true);
            if let (Some(sess), Some(info)) = (s(&ev.params, "/sessionId"), ev.params.get("targetInfo")) {
                let (me, sess, info) = (self.clone(), sess.to_string(), info.clone());
                tokio::spawn(async move { me.adopt(info, sess, waiting).await });
            }
            return;
        }
        let (Some(parent), Some(child), Some(kind)) = (ev.session.as_deref(), s(&ev.params, "/sessionId"), s(&ev.params, "/targetInfo/type")) else {
            return;
        };
        let tab = {
            let st = self.st.lock().unwrap();
            st.tab_of_session.get(parent).or_else(|| st.child_sessions.get(parent)).cloned()
        };
        let child = child.to_string();
        let me = self.clone();
        // 탭 세션 아래로 붙은 미리 그리는 페이지: 어느 탭이 그리게 했는지 안다(활성화되면 그 탭을 이어받는다, `prerender`). 아래 길이 출발시키고 뗀다
        if let (Some(t), Some(info)) = (tab.as_deref(), ev.params.get("targetInfo")) {
            if crate::prerender::is_hidden_page(info) {
                self.note_prerender_owner(info, t);
            }
        }
        match (tab, kind) {
            (Some(tab), "iframe") => {
                {
                    let mut st = self.st.lock().unwrap();
                    st.prune_child_marks();
                    st.child_sessions.insert(child.clone(), tab);
                    if let Some(frame) = s(&ev.params, "/targetInfo/targetId") {
                        st.child_frames.insert(child.clone(), frame.to_string());
                    }
                }
                tokio::spawn(async move {
                    // 도구를 심은 뒤에 출발시킨다. 다른 프로세스의 iframe(앱스토어 커넥트 안의 idmsa.apple.com 로그인 창 같은 것)은 멈춘 채로는 명령에 늦게 답하거나
                    // 답하지 않을 수 있다: 심는 일이 `RESUME_BOUND`를 넘기면 먼저 출발시키고 심는 일은 이어서 마친다(`adopt`와 같다, 스크립트는 `runImmediately`로
                    // 이미 열린 문서에도 돈다). 출발은 어느 길로든 한 번만 보낸다.
                    let mut setup = Box::pin(me.setup_session(&child, false));
                    let first = tokio::time::timeout(RESUME_BOUND, &mut setup).await;
                    let stalled = first.is_err();
                    // 도구를 확인하지 못한 채 출발하면(넘겼거나 실패했다) 그 사이 iframe이 받은 입력을 도구가 못 봤을 수 있다: 출발시키기 전에 표시한다(`State::child_hooks_late`)
                    if stalled || matches!(first, Ok(Err(_))) {
                        let mut st = me.st.lock().unwrap();
                        if st.child_sessions.contains_key(&child) {
                            st.child_hooks_late.insert(child.clone());
                        }
                    }
                    let _ = me.cdp.page(&child, "Runtime.runIfWaitingForDebugger", json!({})).await;
                    if stalled && setup.await.is_ok() {
                        me.note_child_hooks_installed(&child).await;
                    }
                });
            }
            // 탭(또는 그 iframe)의 전용 워커: 붙여 둔 채 네트워크 일을 본다. 워커가 새 소식을 묻거나 WebSocket 메시지를 받는 사이트(알림을 띄우는 웹메일·메신저)는
            // 그 일이 탭 세션에는 보이지 않는다(`transfers`). 멈춘 채 붙었으니 먼저 출발시키고(구독을 켜다 막혀도 워커가 멈춘 채 남지 않게), 그다음 구독을 켠다
            (Some(tab), "worker") => {
                self.st.lock().unwrap().worker_sessions.insert(child.clone(), tab);
                tokio::spawn(async move {
                    let _ = me.cdp.page(&child, "Runtime.runIfWaitingForDebugger", json!({})).await;
                    let _ = me.cdp.page(&child, "Network.enable", json!({ "maxTotalBufferSize": 0, "maxResourceBufferSize": 0, "maxPostDataSize": 0 })).await;
                });
            }
            // 그 밖의 워커 등은 필요 없다. 그래도 멈춘 채 붙었으니 먼저 출발시켜야 한다: 떼기만 하면 워커가 멈춘 채 남아 영영 시작하지 못한다
            // (실측: 전용 워커가 메시지를 하나도 못 보냈다). 평평한 세션의 자식은 부모 세션 소속이라 브라우저 세션의 떼기는
            // "No session with given id"로 실패한다: 붙인 부모 세션으로 뗀다. 부모 탭을 모르는 iframe도 같은 길이다(멈춘 채 두지 않는다).
            _ => {
                let parent = parent.to_string();
                tokio::spawn(async move {
                    let _ = me.cdp.page(&child, "Runtime.runIfWaitingForDebugger", json!({})).await;
                    let _ = me.cdp.page(&parent, "Target.detachFromTarget", json!({ "sessionId": child })).await;
                });
            }
        }
    }

    /// 탭이 활성(보임)이 됐다.
    pub(crate) async fn on_visible(self: &Arc<Self>, id: &str) {
        crate::trace::log(format!("visible {id}"));
        // 탭을 다른 창으로 끌어 옮겼을 수 있다: 활성 표시는 창마다 하나이므로 창 소속부터 맞춘다
        self.update_window(id).await;
        let frozen = {
            let mut st = self.st.lock().unwrap();
            st.tabs.activate(id, now_ms());
            // 세션이 붙은 보이는 탭은 화면이 불러와졌다(버려졌던 탭이면 크로미움이 다시 불러왔다). 세션이 없으면 아직 렌더러가 없는 것이다:
            // 프로그램이 탭을 앞으로 가져온(`Controller::activate`) 직후가 그렇고, 표시를 지우면 되살림(`ensure_live`)이 이 탭을 놓친다.
            // 표시는 세션이 붙은 뒤(`attach_woken`, 붙는 중에 부르는 이 길)에 지운다
            if st.session_of_tab.contains_key(id) {
                st.discarded.remove(id);
                st.discard_since.remove(id);
            }
            // 이 탭이 앞으로 나왔으니 다음에 열릴 가능성이 큰 탭이 달라졌다
            self.refresh_keep_next(&mut st);
            st.frozen.contains_key(id)
        };
        if frozen {
            self.ensure_copy_recorder(id).await;
            self.activate_frozen(id).await;
            self.schedule_dwell(id);
            self.schedule_prewarm(id);
        }
    }

    /// 주 프레임이 이동했다: 되살린 탭이면 스크롤 복원을 시작하고, 동결 화면이면 저장 위치를 맞춘다.
    async fn on_main_navigated(self: &Arc<Self>, id: &str, url: &str) {
        if let Ok(sess) = self.session_of(id) {
            self.install_vis(id, &sess).await;
        }
        if !frozen_url::is_frozen(self.base(), url) {
            self.cover_navigated(id, url);
        }
        let start_restore = self.claim_restore(&mut self.st.lock().unwrap(), id);
        if start_restore {
            self.restore_scroll(id).await;
        }
    }

    async fn on_loaded(self: &Arc<Self>, id: &str) {
        if self.st.lock().unwrap().frozen.contains_key(id) {
            self.go_home(id).await;
            // 복원한 뒤로/앞으로 가기 기록의 자리표시 화면에 사용자가 보는 탭이 닿았다(뒤로 가기): 눌러 줄 사람을 기다리지 않고 진짜 페이지로 되살린다.
            // 양식 전송(POST)의 결과 항목은 되살리지 않고 누르기를 기다린다.
            let reached = {
                let st = self.st.lock().unwrap();
                // 복사본의 확대 단계 호스트에 열린 자리표시 화면은 곧 제 호스트로 옮긴다(`load_in_place_entry`): 그 뒤에 되살린다
                st.frozen.get(id).is_some_and(|f| f.lazy)
                    && st.tabs.get(id).is_some_and(|t| t.visible && t.attached && !crate::history::misplaced(self.base(), &t.url))
                    && st.history_built.contains(id)
            };
            if reached && !self.post_held(id) {
                let _ = self.user_revive(id).await;
            }
        }
        self.state_script_done(id).await;
        // 되살린 문서(또는 링크로 간 문서)의 불러오기가 끝났다: 데워 둔 숨은 대상은 할 일을 마쳤다. 덮개가 있으면 덮개를 걷은 뒤(`finish_cover`)에 닫는다
        if !self.st.lock().unwrap().frozen.contains_key(id) && !self.cover_is_up(id) {
            self.prewarm_release(id, "the new document is loaded");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(copy: &str) -> FrozenRt {
        FrozenRt { copy: copy.into(), home: None, lazy: false, orig: None, mem: None, resume: None, seen: None }
    }

    #[test]
    fn the_clicked_duplicate_is_the_visible_one() {
        let mut tabs = TabTable::default();
        for id in ["a", "b", "c"] {
            tabs.upsert(id, "tabripple://frozen/x", id, None, 1);
        }
        let frozen: HashMap<String, FrozenRt> = [("a", "x"), ("b", "x"), ("c", "y")].iter().map(|(t, c)| (t.to_string(), rt(c))).collect();
        tabs.activate("b", 10);
        assert_eq!(pick_holder(&tabs, &frozen, "x").as_deref(), Some("b"));
        // 보이는 탭이 복사본을 안 쓰면 가장 최근에 쓴 탭
        tabs.activate("c", 20);
        assert_eq!(pick_holder(&tabs, &frozen, "x").as_deref(), Some("b"));
        assert_eq!(pick_holder(&tabs, &frozen, "y").as_deref(), Some("c"));
        assert_eq!(pick_holder(&tabs, &frozen, "none"), None);
    }

    /// 복사본의 "이 탭 재우지 않기" 단추는 누른 바로 그 탭에만 적용된다: 같은 복사본을 두 창이 보여 줘도 요청한 탭이 아닌 쪽은 건드리지 않는다.
    /// 요청한 탭을 모르면 보는 탭이 하나뿐일 때만 그 탭이고, 여럿이면 고르지 않는다.
    #[test]
    fn the_keep_button_picks_exactly_the_requesting_tab() {
        let mut tabs = TabTable::default();
        for id in ["a", "b", "c"] {
            tabs.upsert(id, "tabripple://frozen/x", id, None, 1);
        }
        let frozen: HashMap<String, FrozenRt> = [("a", "x"), ("b", "x"), ("c", "y")].iter().map(|(t, c)| (t.to_string(), rt(c))).collect();
        tabs.activate("b", 10);
        // 가장 최근에 쓴 탭이 b여도 요청한 탭이 a면 a다
        assert_eq!(pick_keep_holder(&tabs, &frozen, "x", Some("a")).as_deref(), Some("a"));
        assert_eq!(pick_keep_holder(&tabs, &frozen, "x", Some("b")).as_deref(), Some("b"));
        // 요청한 탭이 그 복사본을 보고 있지 않거나 없는 탭이면 아무 탭도 아니다
        assert_eq!(pick_keep_holder(&tabs, &frozen, "x", Some("c")), None);
        assert_eq!(pick_keep_holder(&tabs, &frozen, "x", Some("gone")), None);
        // 요청한 탭을 모르면: 하나뿐일 때만
        assert_eq!(pick_keep_holder(&tabs, &frozen, "y", None).as_deref(), Some("c"));
        assert_eq!(pick_keep_holder(&tabs, &frozen, "x", None), None, "two tabs show it: ambiguous");
    }

    /// 대상 맞추기는 표에 없는 페이지만 올리되, 방금 닫힌 대상(닫힘 이벤트가 두 번째 목록 뒤에 먼저 처리됐다)은 올리지 않는다.
    #[test]
    fn reconciliation_never_adopts_a_page_that_just_closed() {
        let infos = vec![
            json!({ "targetId": "known", "type": "page" }),
            json!({ "targetId": "closed", "type": "page" }),
            json!({ "targetId": "new", "type": "page" }),
            json!({ "targetId": "worker", "type": "service_worker" }),
        ];
        let picked = pick_missed(&infos, |id| id == "known", |id| id == "closed");
        assert_eq!(picked.iter().filter_map(|i| s(i, "/targetId")).collect::<Vec<_>>(), vec!["new"]);
    }

    #[test]
    fn a_missing_target_error_is_recognised() {
        assert!(is_no_such_target("protocol error -32602: No target with given id found"));
        assert!(is_no_such_target("No such target"));
        assert!(!is_no_such_target("timed out"));
    }
}
