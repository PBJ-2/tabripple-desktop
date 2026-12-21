//! 사용자의 주의를 따라가는 동작: 오래 보는 동결 탭 되살리기, 사용자가 되살린 탭 기억(다시 동결하지 않는 시간),
//! 앱이 맨 앞에서 물러남·돌아옴(오래 떠나 있으면 보이는 탭도 동결, 돌아오면 곧바로 되살림), 라이브 앱 신호, 탭별 메모리 재기.
use crate::controller::{Inner, State};
use crate::error::Result;
use crate::frozen_url;
use crate::liveapp::{Reason, TITLE_NOISE_COUNT, TITLE_NOISE_WINDOW_MS, TitleChange, count_like, title_signal};
use crate::settings::Settings;
use crate::util::{is_http, now_ms};
use crate::{js, page};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 알림 권한을 다시 확인하기까지(같은 문서라도 사용자가 그사이 허용했을 수 있다).
const NOTIFY_RECHECK_MS: u64 = 10 * 60 * 1000;
/// 탭별 메모리를 로그에 남기는 간격.
const MEM_LOG_MS: u64 = 30_000;

/// 앱이 뒤에 있는 동안 보이는 탭 하나의 화면 비교 기록.
#[derive(Debug, Clone, PartialEq)]
pub struct Still {
    pub url: String,
    pub hash: u64,
    /// 마지막으로 화면이 바뀐 시각(처음 찍은 시각에서 시작).
    pub stable_since: u64,
    pub samples: u32,
    /// 마지막으로 찍은 시각.
    pub last: u64,
}

/// 보이는 탭의 화면을 다시 찍는 간격: 앱을 떠난 시간의 1/10, 0.25~15초.
pub fn still_interval(s: &Settings) -> u64 {
    (s.deep_freeze_ms / 10).clamp(250, 15_000)
}

/// 새로 찍은 화면을 지난 기록에 더한다. 주소가 바뀌면 처음부터 센다.
pub fn observe(prev: Option<&Still>, url: &str, hash: u64, now: u64) -> Still {
    match prev {
        Some(p) if p.url == url => Still {
            url: url.to_string(), hash, stable_since: if p.hash == hash { p.stable_since } else { now }, samples: p.samples + 1, last: now,
        },
        _ => Still { url: url.to_string(), hash, stable_since: now, samples: 1, last: now },
    }
}

/// 화면 비교 기록이 "지금도 그대로"를 말해 주는 시간: 찍는 간격 둘에 찍기를 기다리는 시간(5초)을 더한 만큼. 그보다 오래된 마지막 표본은
/// 그 뒤 화면이 바뀌었는지 모른다(찍기가 잇달아 실패하거나 차례를 얻지 못했다).
fn still_fresh_ms(s: &Settings) -> u64 {
    2 * still_interval(s) + 5_000
}

/// 앱이 떠난 동안 `deep_freeze_ms`에 걸쳐 찍은 화면이 그대로인 보이는 탭. 마지막 표본 뒤의 시간은 화면을 찍지 않아 세지 않는다.
/// 마지막 표본은 이번에 앱을 떠난 뒤(`inactive_since`)에 찍은 새것(`still_fresh_ms` 안)이어야 한다.
pub(crate) fn still_tabs(map: &HashMap<String, Still>, now: u64, s: &Settings, inactive_since: Option<u64>) -> HashSet<String> {
    let Some(away) = inactive_since else { return HashSet::new() };
    map.iter()
        .filter(|(_, v)| {
            v.samples >= 2 && v.last.saturating_sub(v.stable_since) >= s.deep_freeze_ms && v.last >= away && now.saturating_sub(v.last) <= still_fresh_ms(s)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// 탭 대상 정보가 바뀐 한 번의 판정(`watch_target_verdict`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Watch {
    /// 신호가 아니다.
    No,
    /// 라이브 앱 신호다(그 주소).
    Live(String),
    /// 숨겨진 채 글자만 한 번 바뀌었다: 그것만으로는 신호가 아니지만, 이 탭에 열려 있는 실시간 연결(WebSocket·EventSource)이 있으면 신호다.
    /// 연결은 페이지에서 읽어야 하므로 부른 쪽이 비동기로 확인한다(`Inner::realtime_open`).
    Maybe(String),
}

/// 알림 허용 확인(`Inner::notifications_granted`)의 답.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotifyCheck {
    /// 알림이 허용돼 있고 웹 푸시 구독이 없다: 라이브 앱으로 남겼다.
    Live,
    /// 허용돼 있지 않거나, 웹 푸시로 알림을 받는 사이트다(이미 확인했거나 확인할 수 없는 탭 포함).
    Clear,
    /// 제때 알 수 없었다(읽기가 느리거나 실패했다).
    Unknown,
}

/// 실시간 연결 확인을 기다리는 탭 하나(`State::unprobed`).
#[derive(Debug, Clone, PartialEq)]
pub struct Unprobed {
    /// 제목이 바뀐 때의 주소.
    pub url: String,
    /// 제목이 바뀌어 확인을 기다리기 시작한 시각.
    pub since: u64,
    /// 확인을 시작한 횟수(주기의 제한 시간에 끊긴 것도 센다).
    pub tries: u32,
    /// 마지막으로 확인을 시작한 시각(한 번도 안 했으면 0).
    pub last: u64,
}

/// 한 탭의 확인을 이만큼 시작해도 끝내지 못하면(렌더러가 답하지 않는다) 신호 없음으로 보고 그만둔다.
const PROBE_MAX_TRIES: u32 = 5;
/// 확인을 기다린 지 이만큼 지나도 끝나지 않았으면 신호 없음으로 보고 그만둔다.
const PROBE_MAX_AGE_MS: u64 = 60_000;

/// 이번 주기에 실시간 연결을 확인할 탭을 차례대로 고른다. 그만둘 때가 된 탭(시도 횟수나 기다린 시간이 넘었다)은 표에서 지운다.
/// 확인을 가장 오래전에 시작한(한 번도 안 한 탭이 먼저) 탭부터 돌려준다. 확인을 시작할 때마다 `begin_probe`로 적는다:
/// 답이 없어 주기의 제한 시간에 끊긴 탭이 매번 맨 앞에서 시간을 다 쓰고 뒤의 탭(메신저)을 확인하지 못하게 하지 않는다.
pub(crate) fn next_probes(st: &mut State, now: u64) -> Vec<(String, String)> {
    st.unprobed.retain(|_, p| p.tries < PROBE_MAX_TRIES && now.saturating_sub(p.since) < PROBE_MAX_AGE_MS);
    let mut order: Vec<(&String, &Unprobed)> = st.unprobed.iter().collect();
    order.sort_by(|a, b| (a.1.last, a.1.since, a.0).cmp(&(b.1.last, b.1.since, b.0)));
    order.into_iter().map(|(id, p)| (id.clone(), p.url.clone())).collect()
}

/// 이 탭의 확인을 시작했다: 횟수와 시각을 적는다(끊겨도 한 번으로 센다).
pub(crate) fn begin_probe(st: &mut State, id: &str, now: u64) {
    if let Some(p) = st.unprobed.get_mut(id) {
        p.tries += 1;
        p.last = now;
    }
}

/// 알림 허용 확인이 잇달아 `Unknown`이어도 이 횟수까지만 얼리지 않고 5초 뒤 다시 묻는다(약 30초). 읽기가 계속 막히는 탭이 영영 동결되지 않는 일을 막는다.
pub(crate) const NOTIFY_UNKNOWN_CAP: u32 = 6;

/// 알림 허용 확인의 답을 적고, 이번에는 얼리지 않고 다시 물어야 하면 참을 돌려준다. `check`가 `None`이면 제한 시간 안에 답이 오지 않은 것이다.
/// 모르는 답은 `NOTIFY_UNKNOWN_CAP`번까지만 미룬다: 그 뒤에는 거짓을 돌려 호출한 쪽이 보통의 동결 경로(실패하면 점점 길게 쉬는 재시도)로 가게 한다
/// (그래도 그 사이트를 라이브 앱으로 알아 두거나 확인한 것으로 적어 두지는 않는다). 확정된 답이 오면 횟수를 지운다.
pub(crate) fn hold_for_unknown_notify(st: &mut State, id: &str, check: Option<NotifyCheck>) -> bool {
    match check {
        Some(NotifyCheck::Unknown) | None => {
            let n = st.notif_unknown.entry(id.to_string()).or_default();
            *n += 1;
            *n <= NOTIFY_UNKNOWN_CAP
        }
        Some(NotifyCheck::Live | NotifyCheck::Clear) => {
            st.notif_unknown.remove(id);
            false
        }
    }
}

/// 탭 대상 정보가 바뀌었다(제목·주소): 주소가 바뀐 시각을 적고, 숨겨진 채 제목이 바뀐 라이브 앱 신호면 그 주소를 돌려준다.
/// 탭 표를 갱신하기 전에(이전 값이 남아 있을 때) 부른다. 실시간 연결로 가려야 하는 한 번의 변화(`Watch::Maybe`)는 신호로 치지 않는다.
pub(crate) fn watch_target(st: &mut State, base: &str, id: &str, url: &str, title: &str, now: u64) -> Option<String> {
    match watch_target_verdict(st, base, id, url, title, now) {
        Watch::Live(u) => Some(u),
        Watch::No | Watch::Maybe(_) => None,
    }
}

/// `watch_target`과 같되, 연결을 확인해야 가를 수 있는 한 번의 변화는 `Maybe`로 돌려준다.
/// 신호인 경우: 안 읽은 수가 바뀐 제목(한 번이면), 새 메시지·알림을 알리는 글로 바뀐 제목(`message_like`, 한 번이면),
/// 응답이 오래 안 오는 조회 요청(롱 폴링)이 열려 있는 탭의 변화(한 번이면), 그 밖의 글자 변화는 10분 안에 세 번 되풀이될 때.
pub(crate) fn watch_target_verdict(st: &mut State, base: &str, id: &str, url: &str, title: &str, now: u64) -> Watch {
    let Some(t) = st.tabs.get(id) else {
        st.nav_at.insert(id.to_string(), now);
        return Watch::No;
    };
    let nav_at = st.nav_at.get(id).copied().unwrap_or(0);
    // 시크릿 탭의 사이트는 라이브 앱 목록(`live_apps.json`, 디스크)에 남기지 않는다
    let changed = !st.private.contains(id)
        && !frozen_url::is_frozen(base, url)
        && !frozen_url::is_frozen(base, &t.url)
        && title_signal(
            &TitleChange {
                old_url: &t.url, new_url: url, old_title: &t.title, new_title: title, visible: t.visible, loading: t.loading,
                last_active: t.last_active, nav_at,
            },
            now,
        );
    let count = changed && count_like(&t.title, title);
    if t.url != url {
        st.nav_at.insert(id.to_string(), now);
    }
    // 새 소식을 알리는 글로 바뀐 제목, 소식을 기다리는 롱 폴링 연결이 열려 있는 탭의 변화는 알림 권한이 없는 메신저에서도 한 번이면 신호다
    let news = changed && !count && crate::liveapp::message_like(&t.title, title);
    let limits = st.tuning.transfer;
    let polling = changed && !count && st.transfers.get(id).is_some_and(|x| x.long_polling(now, &limits));
    // 안 읽은 수가 바뀐 제목은 한 번만 봐도 신호다. 그 밖의 글자가 바뀐 제목은 되풀이될 때만 센다(불러오기가 끝나 제목을 정하는 SPA를 라이브 앱으로 오해하지 않게)
    let signal = count || news || polling || (changed && {
        let log = st.title_noise.entry(id.to_string()).or_default();
        log.retain(|at| now.saturating_sub(*at) < TITLE_NOISE_WINDOW_MS);
        log.push(now);
        log.len() >= TITLE_NOISE_COUNT
    });
    // 신호로 치지 않는 한 번의 변화라도 숨겨진 채 일한 흔적이다(알림을 허용한 탭을 살려 둘지 가른다, `notify_active`)
    if changed {
        note_hidden_activity(st, id, now);
    }
    if signal {
        Watch::Live(url.to_string())
    } else if changed {
        Watch::Maybe(url.to_string())
    } else {
        Watch::No
    }
}

/// 숨겨진 탭이 일한 흔적을 봤다(새 소식을 묻는 요청·받는 스트림, WebSocket·EventSource 메시지, 바뀐 제목): 시각을 적는다(`State::hidden_activity`).
/// 숨긴 직후(`liveapp::HIDDEN_FOR_MS` 안)의 것은 사용자가 보던 동안 시작한 일의 끝일 수 있어 세지 않는다. 보이는 탭의 것도 세지 않는다.
pub(crate) fn note_hidden_activity(st: &mut State, id: &str, now: u64) {
    if st.tabs.get(id).is_some_and(|t| !t.visible && now.saturating_sub(t.last_active) >= crate::liveapp::HIDDEN_FOR_MS) {
        st.hidden_activity.insert(id.to_string(), now);
    }
}

/// 알림을 허용했고 웹 푸시 구독이 없는 이 탭을 지금 라이브 앱으로 둘까(`Tuning::notify_activity_ms` 안에 숨겨진 채 일했다).
/// 알림을 허용했다는 것만으로는 살려 두지 않는다: 알림만 허용해 두고 아무 일도 하지 않는 탭(제미나이 같은 사이트)이 영영 얼지 않았다.
/// 새 소식을 묻는 웹메일·푸시 없는 메신저는 숨겨진 채 묻거나 받으므로 살아 있다. 지켜보기 시작한 뒤(숨긴 때, 문서를 불러온 때, 처음 알림 허용을 확인한 때 중 늦은 때)
/// 그 시간이 지나기 전에는 흔적이 없어도 살려 둔다: 몇 분마다 묻는 웹메일을 첫 물음 전에 얼리지 않게. 보이는 탭은 늘 살려 둔다(얼리지도 않는다).
pub(crate) fn notify_active(st: &State, id: &str, now: u64) -> bool {
    let Some(t) = st.tabs.get(id) else { return false };
    if t.visible {
        return true;
    }
    let window = st.tuning.notify_activity_ms;
    let watched = t.last_active.max(st.nav_at.get(id).copied().unwrap_or(0)).max(st.live_tabs.get(id).map_or(0, |(_, since)| *since));
    now.saturating_sub(watched) < window
        || st.hidden_activity.get(id).is_some_and(|at| now.saturating_sub(*at) < window)
        || st.transfers.get(id).is_some_and(|x| x.long_polling(now, &st.tuning.transfer))
}

/// 닫힌 탭의 기록을 지운다.
pub(crate) fn forget_tab(st: &mut State, id: &str) {
    st.revived_at.remove(id);
    st.dwell_gen.remove(id);
    st.nav_at.remove(id);
    st.title_noise.remove(id);
    st.unprobed.remove(id);
    st.live_reason.remove(id);
    st.still.remove(id);
    st.mem.remove(id);
    st.notif_checked.remove(id);
    st.notif_unknown.remove(id);
    st.hidden_activity.remove(id);
    st.fails.remove(id);
    st.window_check.remove(id);
    st.audible_log.forget(id);
}

fn hash_of(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

impl Inner {
    pub(crate) fn app_active(&self) -> bool {
        self.inactive_since.load(Ordering::SeqCst) == 0
    }

    pub(crate) fn inactive_since(&self) -> Option<u64> {
        Some(self.inactive_since.load(Ordering::SeqCst)).filter(|t| *t != 0)
    }

    pub(crate) fn set_app_active(self: &Arc<Self>, active: bool) {
        let prev = self.inactive_since.load(Ordering::SeqCst);
        if active {
            if prev == 0 {
                return;
            }
            self.inactive_since.store(0, Ordering::SeqCst);
            self.st.lock().unwrap().still.clear();
            // 돌아와서 복사본이 보이는 탭은 되살리지 않는다: 보기만 해서는 불러오지 않고, 누르거나 복사본이 받아 줄 수 없는 입력을 할 때 되살린다(`cover_input`)
            crate::trace::log(format!("app active again after {}s", now_ms().saturating_sub(prev) / 1000));
        } else {
            if prev != 0 {
                return;
            }
            self.inactive_since.store(now_ms().max(1), Ordering::SeqCst);
            self.st.lock().unwrap().still.clear();
            crate::trace::log("app inactive");
        }
    }

    /// 사용자가 되살린다(눌림·글자 키·복사본 끝을 넘는 스크롤·새로고침·자리표시 탭 열기): `no_refreeze_ms` 동안 다시 동결하지 않는다.
    pub(crate) async fn user_revive(self: &Arc<Self>, id: &str) -> Result<()> {
        self.st.lock().unwrap().revived_at.insert(id.to_string(), now_ms());
        self.revive(id).await
    }

    /// 동결 탭이 보이게 됐다: `dwell_revive_ms` 뒤에도 그 탭을 계속 보고 있으면 뒤에서 되살린다(그동안 복사본이 그대로 보인다).
    /// 탭을 넘겨 보다 그사이 떠나면(다시 와도 새로 센다) 되살리지 않는다. 에이전트가 쓰는 탭은 건드리지 않는다.
    pub(crate) fn schedule_dwell(self: &Arc<Self>, id: &str) {
        let ms = self.settings().dwell_revive_ms;
        // POST 결과였던 자리표시 탭은 오래 봐도 GET으로 다시 열지 않는다(화면을 눌러야 한다)
        if ms == 0 || self.post_held(id) {
            return;
        }
        let generation = {
            let mut st = self.st.lock().unwrap();
            // 에이전트 작업공간의 탭(`session::kept_out`)은 에이전트가 쓰는 동안 보이는 탭이 될 뿐 사용자가 오래 보고 있는 복사본이 아니다
            if !st.frozen.contains_key(id) || st.tabs.get(id).is_some_and(|t| crate::session::kept_out(&st, t)) {
                return;
            }
            let g = st.dwell_gen.entry(id.to_string()).or_default();
            *g += 1;
            *g
        };
        let me = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            let due = {
                let st = me.st.lock().unwrap();
                st.dwell_gen.get(&id) == Some(&generation)
                    && st.tabs.get(&id).is_some_and(|t| t.visible && !crate::session::kept_out(&st, t))
                    && st.frozen.contains_key(&id)
                    && !st.reviving.contains(&id)
            };
            // 이 탭을 링크로 보내는 중이면(복사본에서 누른 링크) 저절로 되살리지 않는다: 그 되살림이 링크 이동을 덮어쓴다
            if due && me.app_active() && !me.is_busy(&id) && !me.link_nav_pending(&id) {
                crate::trace::log(format!("dwell revive {id} after {ms} ms"));
                let _ = me.user_revive(&id).await;
            }
        });
    }

    /// 탭 제목을 맞춘다. 크로미움은 제목만 바뀔 때 `Target.targetInfoChanged`를 보내지 않으므로(헤드리스 크롬에서 확인) 주기마다 읽는다.
    /// 주소가 탭 표와 같은 대상만 고친다(이동 중의 엇갈린 값으로 주소를 되돌리지 않는다). 숨겨진 채 바뀐 제목은 라이브 앱 신호다.
    pub(crate) async fn refresh_titles(&self) {
        let Ok(r) = self.cdp.browser("Target.getTargets", json!({ "filter": [{ "type": "page" }] })).await else { return };
        self.apply_titles(r.get("targetInfos").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()).await;
    }

    /// `refresh_titles`의 맞추기: 이미 읽은 대상 목록(`infos`, 페이지가 아닌 대상은 건너뛴다)으로 한다.
    pub(crate) async fn apply_titles(&self, infos: &[Value]) {
        let infos: Vec<&Value> = infos.iter().filter(|i| i["type"].as_str() == Some("page")).collect();
        let now = now_ms();
        let mut signals = Vec::new();
        {
            let mut st = self.st.lock().unwrap();
            for i in &infos {
                let (Some(id), Some(url), Some(title)) = (i["targetId"].as_str(), i["url"].as_str(), i["title"].as_str()) else { continue };
                // 동결 화면의 표지를 벗긴 원래 제목(`frozen_mark`)
                let title = crate::frozen_mark::tab_title(self.base(), url, title);
                if st.tabs.get(id).is_none_or(|t| t.url != url || t.title == title) {
                    continue;
                }
                match watch_target_verdict(&mut st, self.base(), id, url, title, now) {
                    Watch::Live(u) => {
                        st.unprobed.remove(id);
                        signals.push((id.to_string(), u));
                    }
                    // 연결 확인이 끝날 때까지 표에 올려 둔다(아래)
                    Watch::Maybe(u) => {
                        // 이미 기다리는 탭이 또 바뀌었으면 처음 기다리기 시작한 시각·횟수를 이어 간다(되풀이해 바뀌는 탭이 영영 새로 시작하지 않게)
                        let (since, tries, last) = st.unprobed.get(id).map(|p| (p.since, p.tries, p.last)).unwrap_or((now, 0, 0));
                        st.unprobed.insert(id.to_string(), Unprobed { url: u, since, tries, last });
                    }
                    Watch::No => {}
                }
                if let Some(t) = st.tabs.get_mut(id) {
                    t.title = title.to_string();
                }
            }
        }
        for (id, u) in signals {
            self.mark_live_app(&id, &u, Reason::TitleWhileHidden);
        }
        // 글자만 한 번 바뀐 숨겨진 탭: 열려 있는 실시간 연결이 있으면 새 소식을 기다리는 메신저다(알림 권한이 없어도). 없으면 신호가 아니다(되풀이될 때만 센다).
        // 제목은 위에서 이미 적었으므로, 이 주기의 제한 시간이 확인 도중에 끝나도 확인하지 못한 탭이 `unprobed`에 남아 다음 주기에 다시 확인된다.
        let pending: Vec<(String, String)> = {
            let mut st = self.st.lock().unwrap();
            // 그 사이 닫혔거나 다른 주소로 갔거나 보이게 된 탭은 더 확인하지 않는다
            let stale: Vec<String> = st.unprobed.iter().filter(|(id, p)| !st.tabs.get(id.as_str()).is_some_and(|t| t.url == p.url && !t.visible)).map(|(id, _)| id.clone()).collect();
            for id in stale {
                st.unprobed.remove(&id);
            }
            // 가장 오래전에 확인한 탭부터, 답이 없는 탭은 몇 번 끊기면 그만둔다(`next_probes`)
            next_probes(&mut st, now_ms())
        };
        for (id, u) in pending {
            begin_probe(&mut self.st.lock().unwrap(), &id, now_ms());
            let open = self.realtime_open(&id).await;
            self.st.lock().unwrap().unprobed.remove(&id);
            if open {
                crate::trace::log(format!("title changed once in hidden tab {id} with an open realtime connection: live"));
                self.mark_live_app(&id, &u, Reason::TitleWhileHidden);
            }
        }
    }

    /// 이 탭에 열려 있는(연결 중이거나 연결된) `WebSocket`·`EventSource`가 있는가. 숨겨진 채 글자만 한 번 바뀐 탭에만 부른다.
    /// 먼저 네트워크 알림으로 센 연결을 본다(`transfers`: 탭과 그 iframe·전용 워커가 연 것, 연 뒤 닫혔다는 알림이 없는 것). 페이지 힙을 훑지 않으니 값싸고
    /// 훑기가 렌더러를 죽인 사이트(`State::heap_scans`)에서도 답한다: 예전에는 그런 사이트에서 확인 없이 없다고 해, 숨은 메신저가 라이브 앱 보호를 잃었다.
    /// 세어 둔 연결이 없으면 도구가 붙기 전에 열린 연결일 수 있어 예전처럼 페이지 세계의 힙에서 객체를 찾아 읽는다(비싸다). 부작용 검사(`throwOnSideEffect`)를 켜
    /// 페이지가 놓은 덫은 아무것도 하지 못하고, 덫이 있거나 읽지 못하거나 훑으면 안 되는 사이트면 없다고 본다(그때는 되풀이될 때만 세는 규칙이 남는다).
    pub(crate) async fn realtime_open(&self, id: &str) -> bool {
        const GROUP: &str = "tabripple-realtime";
        let slow = self.st.lock().unwrap().tuning.realtime_probe_delay_ms;
        if slow > 0 {
            tokio::time::sleep(Duration::from_millis(slow)).await;
        }
        // 연결 중(0)과 연결됨(1). 닫는 중(2)·닫힘(3)은 아니다(`EventSource`도 같은 값)
        const OPEN: &str = "function(){for(let i=0;i<this.length;i++){let s;try{s=this[i].readyState}catch(e){return false}if(s===0||s===1)return true}return false}";
        let Ok(session) = self.session_of(id) else { return false };
        // 힙 훑기가 렌더러를 죽인 사이트는 훑지 않는다(`State::heap_scans`). 훑기마다 보내기 직전에 다시 본다(`sense::query_objects`)
        let (host, scans) = {
            let st = self.st.lock().unwrap();
            if st.transfers.get(id).is_some_and(|t| t.realtime_open()) {
                return true;
            }
            (st.tabs.get(id).and_then(|t| crate::liveapp::host_of(&t.url)), st.heap_scans.clone())
        };
        if host.as_deref().is_some_and(|h| scans.is_unsafe(h)) {
            return false;
        }
        let mut found = false;
        for iface in ["WebSocket", "EventSource"] {
            let proto = self.cdp.page(&session, "Runtime.evaluate", json!({ "expression": format!("{iface}.prototype"), "throwOnSideEffect": true, "objectGroup": GROUP })).await;
            let Some(proto) = proto.ok().and_then(|r| r.pointer("/result/objectId").cloned()) else { continue };
            let params = json!({ "prototypeObjectId": proto, "objectGroup": GROUP });
            let Ok(q) = crate::sense::query_objects(&self.cdp, &session, host.as_deref(), &scans, params).await else { continue };
            let Some(arr) = q.pointer("/objects/objectId").cloned() else { continue };
            let call = json!({ "objectId": arr, "functionDeclaration": OPEN, "returnByValue": true, "throwOnSideEffect": true });
            let open = self.cdp.page(&session, "Runtime.callFunctionOn", call).await.ok().and_then(|r| r.pointer("/result/value").and_then(Value::as_bool)) == Some(true);
            if open {
                found = true;
                break;
            }
        }
        let _ = self.cdp.page(&session, "Runtime.releaseObjectGroup", json!({ "objectGroup": GROUP })).await;
        found
    }

    /// 탭별 메모리를 잰다(재는 곳이 없으면 None).
    pub(crate) fn sample_memory(&self) -> Option<HashMap<String, u64>> {
        let src = self.footprint.read().unwrap().clone()?;
        let mem = crate::footprint::attribute(&src.sample());
        let now = now_ms();
        let mut st = self.st.lock().unwrap();
        st.mem = mem.clone();
        if now.saturating_sub(st.mem_logged) >= MEM_LOG_MS && !mem.is_empty() {
            st.mem_logged = now;
            let base = self.base();
            let mut rows: Vec<(u64, String)> = st
                .tabs
                .list()
                .iter()
                .filter_map(|t| {
                    let b = mem.get(&t.id)?;
                    let frozen = frozen_url::is_frozen(base, &t.url);
                    let host = if frozen { "frozen".to_string() } else { crate::liveapp::host_of(&t.url).unwrap_or_else(|| t.url.chars().take(24).collect()) };
                    Some((*b, format!("{host}={}MB{}", b / crate::footprint::MB, if t.visible { "(active)" } else { "" })))
                })
                .collect();
            rows.sort_by(|a, b| b.0.cmp(&a.0));
            crate::trace::log(format!("memory: {}", rows.into_iter().map(|r| r.1).collect::<Vec<_>>().join(" ")));
        }
        Some(mem)
    }

    /// 탭마다 라이브 앱 표시를 맞춘다. 예외는 사이트 전체가 아니라 라이브 신호를 보인 **그 탭**에만 건다(`live_tabs`).
    /// 알아 둔 사이트(호스트 목록)의 탭이라도 자기가 신호를 보이지 않았으면 일반 탭이다. 다만 앱을 다시 켠 직후처럼 방금 연 탭이 신호를 보이기 전에 얼지 않도록,
    /// 알아 둔 사이트의 탭은 숨겨진 지 `Tuning::live_probation_ms`가 안 됐으면 라이브로 본다(말미).
    pub(crate) fn refresh_live_flags(&self) {
        let detect = self.settings().detect_live_apps;
        let now = now_ms();
        let tabs: Vec<(String, String, u64)> = self.st.lock().unwrap().tabs.list().into_iter().map(|t| (t.id, t.url, t.last_active)).collect();
        let known: Vec<bool> = {
            let apps = self.live_apps.lock().unwrap();
            tabs.iter().map(|(_, url, _)| apps.contains_url(url)).collect()
        };
        let mut st = self.st.lock().unwrap();
        let probation = st.tuning.live_probation_ms;
        for ((id, url, last_active), known) in tabs.into_iter().zip(known) {
            // 이 탭의 표지는 표지를 단 때의 호스트일 때만 유효하다(다른 사이트로 이동하면 사라진다)
            let same_host = st.live_tabs.get(&id).map(|(host, _)| crate::liveapp::host_of(&url).as_deref() == Some(host.as_str()));
            let marked = match same_host {
                // 알림 허용만으로 단 표지는 숨겨진 채 일하는 동안만 라이브로 본다(`notify_active`)
                Some(true) => st.live_reason.get(&id) != Some(&Reason::Notifications) || notify_active(&st, &id, now),
                Some(false) => {
                    st.live_tabs.remove(&id);
                    false
                }
                None => false,
            };
            let on_probation = known && now.saturating_sub(last_active) < probation;
            if let Some(t) = st.tabs.get_mut(&id) {
                t.live_app = detect && (marked || on_probation);
            }
        }
    }

    /// 라이브 앱 신호를 봤다: 호스트를 알아 둔 목록에 남기고, 신호를 보인 이 탭(`id`)을 동결 대상에서 뺀다. 같은 사이트의 다른 탭은 그대로다.
    pub(crate) fn mark_live_app(&self, id: &str, url: &str, reason: Reason) {
        if !self.settings().detect_live_apps {
            return;
        }
        let Some(host) = crate::liveapp::host_of(url) else { return };
        let fresh = self.live_apps.lock().unwrap().note(url, reason, now_ms());
        if fresh {
            crate::trace::log(format!("live app: {host} ({reason:?})"));
        }
        {
            let mut st = self.st.lock().unwrap();
            st.live_tabs.entry(id.to_string()).and_modify(|e| *e = (host.clone(), e.1)).or_insert((host, now_ms()));
            // 제목 신호로 단 표지를 알림 허용 표지로 낮추지 않는다(알림 허용 표지는 일하는 동안만 라이브다)
            if !(reason == Reason::Notifications && st.live_reason.get(id) == Some(&Reason::TitleWhileHidden)) {
                st.live_reason.insert(id.to_string(), reason);
            }
        }
        self.refresh_live_flags();
    }

    /// 동결하려는 탭의 사이트에 알림이 허용돼 있으면 라이브 앱으로 남기고 `Live`. 문서마다 한 번(10분 뒤 다시) 묻는다.
    /// 허용 읽기나 웹 푸시 구독 조회가 제한 시간 안에 끝나지 않았거나 읽지 못했으면 `Unknown`이다: 호출한 쪽이 이번에는 얼리지 않고 잠시 뒤 다시 묻는다
    /// (알아 둔 사이트로 남기지도, 확인한 것으로 적어 두지도 않는다).
    pub(crate) async fn notifications_granted(&self, id: &str) -> NotifyCheck {
        // 시크릿 탭의 사이트는 라이브 앱 목록(디스크)에 남기지 않는다. 시크릿 탭은 어차피 동결하지 않는다.
        if !self.settings().detect_live_apps || self.is_private(id) {
            return NotifyCheck::Clear;
        }
        let now = now_ms();
        let (url, sess) = {
            let st = self.st.lock().unwrap();
            let Some(t) = st.tabs.get(id) else { return NotifyCheck::Clear };
            let Some(sess) = st.session_of_tab.get(id).cloned() else { return NotifyCheck::Clear };
            if st.notif_checked.get(id).is_some_and(|(u, at)| *u == t.url && now.saturating_sub(*at) < NOTIFY_RECHECK_MS) {
                return NotifyCheck::Clear;
            }
            (t.url.clone(), sess)
        };
        // 확인한 것을 적어 두는 일(`notif_checked`)은 답이 확정됐을 때만 한다: 호출한 쪽의 제한 시간(`Tuning::notify_deadline_ms`)에 끊기거나 읽지 못한 답을
        // 적어 두면 10분 동안 다시 묻지 않아, 알림을 허용한 메신저가 구독 조회가 느렸다는 이유로 얼어 버린다.
        let (delay, push_delay, read_delay) = {
            let st = self.st.lock().unwrap();
            (st.tuning.notify_delay_ms, st.tuning.push_delay_ms, st.tuning.notify_read_delay_ms)
        };
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let read = tokio::time::timeout(Duration::from_secs(3), async {
            if read_delay > 0 {
                tokio::time::sleep(Duration::from_millis(read_delay)).await;
            }
            page::eval_top(&self.cdp, &sess, id, js::NOTIFY_GRANTED).await
        })
        .await;
        let granted = match read {
            Ok(Ok(Value::Bool(g))) => g,
            // 읽지 못했거나 오래 걸렸다(페이지가 바쁘다): 허용 여부를 모른다. 허용한 메신저일 수 있으니 얼리지 않고, 적어 두지 않고 다시 묻게 한다
            _ => return NotifyCheck::Unknown,
        };
        if !granted {
            self.st.lock().unwrap().notif_checked.insert(id.to_string(), (url, now));
            return NotifyCheck::Clear;
        }
        // 웹 푸시를 구독해 둔 사이트는 알림을 탭 없이 브라우저가 띄운다: 허용만으로 탭을 살려 둘 까닭이 없다(구글 플레이 콘솔 같은 사이트가 늘 살아 있었다).
        // 구독이 있다고 확인된 때만 그렇다. 구독이 없다고 확인되면 예전처럼 살려 두고, 읽지 못하거나 오래 걸리면 아직 모르는 것이니
        // 알아 둔 사이트로 남기지 않고 이번에만 살려 둔 채 다시 묻는다(느린 조회 하나로 사이트가 영영 라이브 앱이 되지 않게).
        let push = tokio::time::timeout(Duration::from_secs(3), async {
            if push_delay > 0 {
                tokio::time::sleep(Duration::from_millis(push_delay)).await;
            }
            page::eval_top(&self.cdp, &sess, id, js::PUSH_SUBSCRIBED).await
        })
        .await;
        match push {
            Ok(Ok(Value::Bool(true))) => {
                crate::trace::log(format!("notifications granted but a push subscription exists: {id} is not kept live for it"));
                self.st.lock().unwrap().notif_checked.insert(id.to_string(), (url, now));
                NotifyCheck::Clear
            }
            // 구독이 없다: 페이지가 살아 있어야 알림을 띄울 수 있다. 다만 숨겨진 채 일하는 동안만 살려 둔다(`notify_active`).
            // 처음 확인하면 표지를 달고 지켜보기 시작한다(그 시각부터 지켜보는 시간을 센다). 표지는 남겨 두고, 일한 흔적이 없는 동안만 라이브 앱 표시가 꺼진다
            // (`refresh_live_flags`): 다시 일하기 시작하면 곧바로 다시 켜지고, 지켜보는 시간을 처음부터 다시 주지는 않는다.
            // 허용 여부는 적어 두지 않는다(`notif_checked`): 일하는지는 동결하려 할 때마다 다시 본다(메모리에 있는 값만 본다).
            Ok(Ok(Value::Bool(false))) => {
                let (watching, active) = {
                    let st = self.st.lock().unwrap();
                    (st.live_tabs.contains_key(id), notify_active(&st, id, now_ms()))
                };
                if watching && !active {
                    crate::trace::log(format!("notifications granted without a push subscription, but {id} did nothing while hidden: not kept live"));
                    return NotifyCheck::Clear;
                }
                self.mark_live_app(id, &url, Reason::Notifications);
                NotifyCheck::Live
            }
            _ => NotifyCheck::Unknown,
        }
    }

    /// 앱이 뒤에 있는 동안: 보이는 탭의 화면을 가끔 작게 찍어 비교한다(바뀌지 않은 탭만 동결하려고). 앱이 맨 앞이면 아무것도 하지 않는다.
    pub(crate) async fn still_tick(&self) {
        let s = self.settings();
        if s.deep_freeze_ms == 0 || self.app_active() {
            return;
        }
        let now = now_ms();
        let every = still_interval(&s);
        let due: Vec<(String, String, String)> = {
            let mut st = self.st.lock().unwrap();
            // 동결하지 않는 탭은 찍지 않으므로 지난 기록이 낡는다: 지운다. 소리 재생 같은 제외가 풀리면 처음부터 다시 세야,
            // 그사이 바뀐 화면이 옛 "그대로" 기록으로 곧바로 동결되지 않는다
            let exempt: Vec<String> =
                st.tabs.list().into_iter().filter(|t| st.still.contains_key(&t.id) && self.never_frozen(&st, t, &s.never_freeze)).map(|t| t.id).collect();
            for id in &exempt {
                st.still.remove(id);
            }
            st.tabs
                .list()
                .into_iter()
                // 시크릿 탭·고정 탭·재우지 않기 대상은 동결하지 않으므로 찍지 않는다(마지막 화면도 찍지 않는 것과 같다)
                .filter(|t| t.visible && t.attached && !t.loading && is_http(&t.url) && !st.frozen.contains_key(&t.id) && !st.private.contains(&t.id))
                .filter(|t| !self.never_frozen(&st, t, &s.never_freeze))
                .filter(|t| st.still.get(&t.id).is_none_or(|v| now.saturating_sub(v.last) >= every))
                .filter_map(|t| st.session_of_tab.get(&t.id).map(|sess| (t.id.clone(), t.url.clone(), sess.clone())))
                .collect()
        };
        for (id, url, sess) in due {
            // 같은 탭을 다른 찍기(동결의 타일 등)가 찍는 중이면 이번 주기는 건너뛴다: 겹치면 보기가 망가진다(`capture` 모듈 머리말)
            let Some(turn) = self.capture_locks.try_lock(&id) else { continue };
            // 5초 안에 답이 없으면 이번 주기는 넘기지만, 차례는 크로미움이 그 찍기를 끝낼 때까지 쥐어 둔다(`capture::screenshot_holding`)
            let params = json!({ "format": "jpeg", "quality": 30, "optimizeForSpeed": true });
            let Ok(r) = crate::capture::screenshot_holding(&self.cdp, turn, &sess, params, Duration::from_secs(5)).await else { continue };
            let Some(data) = r.get("data").and_then(Value::as_str) else { continue };
            let hash = hash_of(data);
            let mut st = self.st.lock().unwrap();
            let next = observe(st.still.get(&id), &url, hash, now_ms());
            st.still.insert(id, next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::FrozenRt;

    #[test]
    fn a_visible_tab_is_still_only_after_unchanged_samples_for_the_whole_wait() {
        let s = Settings { deep_freeze_ms: 10_000, ..Settings::default() };
        assert_eq!(still_interval(&s), 1_000);
        assert_eq!(still_interval(&Settings { deep_freeze_ms: 300_000, ..Settings::default() }), 15_000);
        let away = Some(0);
        let a = observe(None, "https://a/", 1, 0);
        let mut m = HashMap::from([("t".to_string(), a.clone())]);
        assert!(still_tabs(&m, 20_000, &s, away).is_empty(), "one sample is not enough");
        let b = observe(Some(&a), "https://a/", 1, 5_000);
        m.insert("t".into(), b.clone());
        assert!(still_tabs(&m, 9_000, &s, away).is_empty());
        assert!(still_tabs(&m, 10_000, &s, away).is_empty(), "time after the last sample is unobserved");
        m.insert("t".into(), observe(Some(&b), "https://a/", 1, 10_000));
        assert!(still_tabs(&m, 10_000, &s, away).contains("t"));
        // 화면이 바뀌면 그때부터 다시 센다
        let c = observe(m.get("t"), "https://a/", 2, 12_000);
        m.insert("t".into(), observe(Some(&c), "https://a/", 2, 21_000));
        assert!(still_tabs(&m, 22_000, &s, away).is_empty(), "the unchanged samples cover only nine seconds");
        m.insert("t".into(), observe(m.get("t"), "https://a/", 2, 22_000));
        assert!(still_tabs(&m, 22_000, &s, away).contains("t"));
        // 주소가 바뀌면 처음부터
        let d = observe(Some(&c), "https://b/", 2, 30_000);
        assert_eq!((d.samples, d.stable_since), (1, 30_000));
    }

    /// 안 읽은 수가 바뀐 제목은 한 번만 봐도 라이브 앱 신호지만, 글자가 바뀐 제목(불러오기가 끝나 제목을 정하는 SPA)은 되풀이될 때만 센다.
    #[test]
    fn only_count_like_or_repeated_title_changes_are_live_signals() {
        let base = "tabripple://frozen/";
        let url = "https://console.example/orders";
        let mut st = State::default();
        st.tabs.upsert("t", url, "Orders", None, 0);
        // 한 번 글자가 바뀌었다: 신호가 아니다(예전에는 신호였다)
        assert_eq!(watch_target(&mut st, base, "t", url, "Orders - Console", 100_000), None);
        st.tabs.upsert("t", url, "Orders - Console", None, 0);
        // 안 읽은 수는 한 번이어도 신호다
        assert_eq!(watch_target(&mut st, base, "t", url, "(1) Orders - Console", 110_000).as_deref(), Some(url));
        st.tabs.upsert("t", url, "(1) Orders - Console", None, 0);
        // 글자가 바뀌는 변화가 되풀이되면(10분 안에 세 번) 신호다
        let mut st = State::default();
        st.tabs.upsert("n", url, "Console", None, 0);
        let titles = ["Console - Reports", "Console", "Console - Reports"];
        let mut prev = "Console";
        for (k, t) in titles.iter().enumerate() {
            let hit = watch_target(&mut st, base, "n", url, t, 100_000 + k as u64 * 5_000);
            st.tabs.upsert("n", url, t, None, 0);
            assert_eq!(hit.is_some(), k == 2, "change {k}: {prev:?} -> {t:?}");
            prev = t;
        }
        // 10분이 지나 흩어진 변화는 쌓이지 않는다
        let mut st = State::default();
        st.tabs.upsert("s", url, "A", None, 0);
        for (k, t) in ["B", "C", "D", "E"].iter().enumerate() {
            let at = 100_000 + k as u64 * 11 * 60_000;
            assert_eq!(watch_target(&mut st, base, "s", url, t, at), None, "scattered change {k}");
            st.tabs.upsert("s", url, t, None, 0);
        }
    }

    /// 알림 권한이 없는 메신저가 제목을 새 메시지 글로 한 번 바꾼 것은 신호다. 불러오기가 끝나 제목을 정하는 SPA의 한 번(플레이 콘솔)은 신호가 아니고,
    /// 실시간 연결로 가릴 수 있는 변화(`Watch::Maybe`)로 남는다. 응답이 오래 안 오는 조회 요청(롱 폴링)이 열려 있으면 한 번이어도 신호다.
    #[test]
    fn a_single_message_like_change_or_one_with_a_long_poll_open_is_a_signal() {
        let base = "tabripple://frozen/";
        let url = "https://chat.example/room";
        let mut st = State::default();
        st.tabs.upsert("m", url, "Chat", None, 0);
        assert_eq!(watch_target(&mut st, base, "m", url, "New message from Alice", 100_000).as_deref(), Some(url));
        // 이전 제목에 이미 "message"가 있어도 "new message"가 새로 붙었으면 신호다. 뉴스 페이지의 "New ..."는 아니다
        st.tabs.upsert("n", url, "Messages", None, 0);
        assert_eq!(watch_target(&mut st, base, "n", url, "New message – Messages", 100_000).as_deref(), Some(url));
        st.tabs.upsert("w", url, "Tech", None, 0);
        assert_eq!(watch_target(&mut st, base, "w", url, "New iPhone review", 100_000), None);
        // 같은 한 번이어도 새 소식을 알리는 글이 아니면 신호가 아니다(되풀이될 때만 센다). 연결을 확인해야 하므로 `Maybe`다
        st.tabs.upsert("o", url, "Orders", None, 0);
        assert_eq!(watch_target_verdict(&mut st, base, "o", url, "Orders - Play Console", 100_000), Watch::Maybe(url.to_string()));
        assert_eq!(watch_target(&mut st, base, "o", url, "Orders - Play Console", 100_000), None);
        // 바뀌지 않았으면 판정할 것이 없다
        assert_eq!(watch_target_verdict(&mut st, base, "o", url, "Orders", 100_000), Watch::No);
        // 롱 폴링이 열려 있다
        st.tabs.upsert("p", url, "Orders", None, 0);
        st.transfers.entry("p".into()).or_default().will_be_sent("r", "Fetch", "GET", false, 0);
        assert_eq!(watch_target(&mut st, base, "p", url, "Orders - Play Console", 100_000).as_deref(), Some(url));
        // 시작한 지 얼마 안 된 요청은 롱 폴링이 아니다
        st.tabs.upsert("q", url, "Orders", None, 0);
        st.transfers.entry("q".into()).or_default().will_be_sent("r", "Fetch", "GET", false, 99_000);
        assert_eq!(watch_target(&mut st, base, "q", url, "Orders - Play Console", 100_000), None);
    }

    fn waiting(url: &str, since: u64) -> Unprobed {
        Unprobed { url: url.to_string(), since, tries: 0, last: 0 }
    }

    /// 답이 없어 주기마다 끊기는 탭이 뒤의 탭 확인을 막지 않는다: 끊긴 탭은 뒤로 가고, 몇 번 끊기거나 오래되면 신호 없음으로 그만둔다.
    #[test]
    fn a_stalled_probe_does_not_starve_the_next_tab_and_is_dropped_after_a_few_tries() {
        let mut st = State::default();
        // 멈춘 탭이 표에서 먼저 나온다(이름 순서)
        st.unprobed.insert("a-stalled".into(), waiting("https://a/", 1_000));
        st.unprobed.insert("b-messenger".into(), waiting("https://b/", 1_500));
        let mut now = 2_000;
        // 첫 주기: 멈춘 탭이 제한 시간을 다 써서 뒤의 탭에는 닿지 못한다
        let first = next_probes(&mut st, now);
        assert_eq!(first[0].0, "a-stalled");
        begin_probe(&mut st, "a-stalled", now);
        // 다음 주기: 아직 시도하지 않은 탭이 먼저다
        now += 4_000;
        let second = next_probes(&mut st, now);
        assert_eq!(second.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["b-messenger", "a-stalled"]);
        begin_probe(&mut st, "b-messenger", now);
        st.unprobed.remove("b-messenger");
        // 멈춘 탭은 시도 횟수를 채우면 표에서 빠진다
        for _ in 1..PROBE_MAX_TRIES {
            now += 4_000;
            assert_eq!(next_probes(&mut st, now).len(), 1);
            begin_probe(&mut st, "a-stalled", now);
        }
        assert!(next_probes(&mut st, now + 4_000).is_empty());
        assert!(st.unprobed.is_empty());
        // 오래 기다린 탭도 그만둔다
        st.unprobed.insert("c".into(), waiting("https://c/", 0));
        assert!(next_probes(&mut st, PROBE_MAX_AGE_MS).is_empty());
        // 시도하지 않은 채 끊긴 탭은 횟수를 쓰지 않는다
        st.unprobed.insert("d".into(), waiting("https://d/", 10));
        for _ in 0..10 {
            assert_eq!(next_probes(&mut st, 20).len(), 1);
        }
    }

    /// 알림 허용 확인이 계속 `Unknown`이면 `NOTIFY_UNKNOWN_CAP`번까지만 미루고 그 뒤에는 보통의 동결 경로로 보낸다. 확정된 답이 오면 횟수를 지운다.
    #[test]
    fn unknown_notification_checks_are_held_only_up_to_the_cap() {
        let mut st = State::default();
        for k in 0..NOTIFY_UNKNOWN_CAP {
            let check = if k % 2 == 0 { Some(NotifyCheck::Unknown) } else { None };
            assert!(hold_for_unknown_notify(&mut st, "a", check), "unknown #{k} is held");
        }
        assert!(!hold_for_unknown_notify(&mut st, "a", Some(NotifyCheck::Unknown)), "past the cap the normal freeze path runs");
        assert!(!hold_for_unknown_notify(&mut st, "a", None));
        // 다른 탭은 따로 센다
        assert!(hold_for_unknown_notify(&mut st, "b", Some(NotifyCheck::Unknown)));
        // 확정된 답이 오면 처음부터 다시 센다
        assert!(!hold_for_unknown_notify(&mut st, "a", Some(NotifyCheck::Clear)));
        assert!(hold_for_unknown_notify(&mut st, "a", Some(NotifyCheck::Unknown)));
        assert!(!hold_for_unknown_notify(&mut st, "a", Some(NotifyCheck::Live)));
        assert!(!st.notif_unknown.contains_key("a"));
        forget_tab(&mut st, "b");
        assert!(!st.notif_unknown.contains_key("b"));
    }

    #[test]
    fn title_changes_are_watched_against_the_previous_values() {
        let base = "tabripple://frozen/";
        let mut st = State::default();
        // 새 탭: 주소가 정해진 시각만 적는다
        assert_eq!(watch_target(&mut st, base, "t", "https://chat/", "Chat", 0), None);
        st.tabs.upsert("t", "https://chat/", "Chat", None, 0);
        // 숨겨진 지 오래, 불러온 지 오래: 제목이 바뀌면 신호
        assert_eq!(watch_target(&mut st, base, "t", "https://chat/", "(2) Chat", 100_000).as_deref(), Some("https://chat/"));
        // 주소가 바뀐 이동은 신호가 아니고, 그 시각부터 다시 기다린다
        assert_eq!(watch_target(&mut st, base, "t", "https://chat/b", "B", 200_000), None);
        st.tabs.upsert("t", "https://chat/b", "B", None, 0);
        assert_eq!(watch_target(&mut st, base, "t", "https://chat/b", "(1) B", 210_000), None);
        assert!(watch_target(&mut st, base, "t", "https://chat/b", "(2) B", 240_000).is_some());
        // 동결 화면의 제목은 세지 않는다
        st.tabs.upsert("f", "tabripple://frozen/x", "x", None, 0);
        assert_eq!(watch_target(&mut st, base, "f", "tabripple://frozen/x", "y", 900_000), None);
        // 시크릿 탭의 제목 변화도 세지 않는다(라이브 앱 목록은 디스크에 남는다)
        st.tabs.upsert("p", "https://chat/", "Chat", None, 0);
        st.private.insert("p".into());
        assert_eq!(watch_target(&mut st, base, "p", "https://chat/", "(3) Chat", 900_000), None);
        forget_tab(&mut st, "t");
        assert!(!st.nav_at.contains_key("t"));
        let _ = FrozenRt { copy: String::new(), home: None, lazy: false, orig: None, mem: None, resume: None, seen: None };
    }

    /// 알림을 허용했고 웹 푸시 구독이 없는 탭은 숨겨진 채 일하는 동안만 라이브다: 지켜보는 시간(`notify_activity_ms`)이 지나도록 흔적이 없으면 아니다.
    /// 흔적은 숨긴 지 5초가 지난 뒤의 조회 요청·실시간 메시지·바뀐 제목, 지금 열려 있는 롱 폴링이다. 보이는 탭과 지켜보는 동안은 늘 라이브다.
    #[test]
    fn a_notifying_tab_is_live_only_while_it_works_hidden() {
        const W: u64 = 600_000;
        let mut st = State::default();
        st.tuning.notify_activity_ms = W;
        st.tabs.upsert("g", "https://gemini.test/app", "Gemini", None, 0);
        st.tabs.get_mut("g").unwrap().last_active = 1_000;
        st.nav_at.insert("g".into(), 500);
        // 보이는 탭은 언제나 라이브(얼리지도 않는다)
        st.tabs.get_mut("g").unwrap().visible = true;
        assert!(notify_active(&st, "g", 10 * W));
        st.tabs.get_mut("g").unwrap().visible = false;
        // 숨긴 뒤 지켜보는 동안은 흔적이 없어도 라이브, 그 뒤에는 아니다
        assert!(notify_active(&st, "g", 1_000 + W - 1));
        assert!(!notify_active(&st, "g", 1_000 + W));
        // 처음 알림 허용을 확인한 때(표지를 단 때)부터도 지켜본다: 다시 켠 뒤 복원된 탭이 첫 물음 전에 얼지 않게
        st.live_tabs.insert("g".into(), ("gemini.test".into(), 2 * W));
        assert!(notify_active(&st, "g", 3 * W - 1) && !notify_active(&st, "g", 3 * W));
        // 숨긴 직후의 요청은 흔적이 아니다(보던 동안 시작한 일의 끝)
        note_hidden_activity(&mut st, "g", 1_000 + crate::liveapp::HIDDEN_FOR_MS - 1);
        assert!(!st.hidden_activity.contains_key("g"));
        // 그 뒤의 흔적은 지켜보는 시간 동안 탭을 살려 둔다
        note_hidden_activity(&mut st, "g", 4 * W);
        assert!(notify_active(&st, "g", 5 * W - 1) && !notify_active(&st, "g", 5 * W));
        // 보이는 탭이 한 일은 숨겨진 채 일한 흔적이 아니다
        st.tabs.get_mut("g").unwrap().visible = true;
        note_hidden_activity(&mut st, "g", 6 * W);
        assert_eq!(st.hidden_activity.get("g"), Some(&(4 * W)));
        st.tabs.get_mut("g").unwrap().visible = false;
        // 지금 열려 있는 롱 폴링(새 소식을 기다리며 쥔 연결)도 일하는 중이다
        let now = 7 * W;
        let mut x = crate::transfers::Transfers::default();
        x.will_be_sent("poll", "XHR", "GET", false, now - st.tuning.transfer.long_poll_ms - 1);
        st.transfers.insert("g".into(), x);
        assert!(notify_active(&st, "g", now));
        st.transfers.remove("g");
        assert!(!notify_active(&st, "g", now));
        // 닫힌 탭의 흔적은 지운다
        forget_tab(&mut st, "g");
        assert!(!st.hidden_activity.contains_key("g"));
    }

    /// 새 소식을 묻는 요청만 흔적으로 센다: 스크립트의 조회(`fetch`·XHR)와 EventSource. 본문을 올리는 기록 전송(분석 비콘)과 문서·그림 불러오기는 아니다.
    #[test]
    fn only_reads_by_script_count_as_hidden_work() {
        use crate::transfers::reads_news;
        assert!(reads_news("Fetch", "GET", false) && reads_news("XHR", "GET", false) && reads_news("EventSource", "GET", false));
        assert!(reads_news("XHR", "POST", false), "a POST without a body is not an upload");
        assert!(!reads_news("Fetch", "POST", true) && !reads_news("XHR", "PUT", true), "uploads and beacons are not news");
        assert!(!reads_news("Image", "GET", false) && !reads_news("Document", "GET", false) && !reads_news("Ping", "POST", true));
    }
}
