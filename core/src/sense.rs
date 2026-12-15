//! 페이지 밖(CDP)에서 읽는 소리·캡처 상태. 페이지 세계에는 아무것도 심지 않는다: 페이지 스크립트가 알아챌 흔적도, 속일 손잡이도 없다.
//!
//! - Web Audio: `WebAudio.enable`이 지금 살아 있는 컨텍스트를 모두 상태와 함께 다시 알려 준다(`contextCreated`). 켜고 곧바로 끈다.
//!   컨텍스트를 언제 만들었든(도구보다 먼저여도) 보이고, 상태는 렌더러가 알려 주는 값이라 페이지가 `state` 게터를 바꿔도 소용없다.
//!   같은 프로세스 iframe의 컨텍스트도 함께 알려 준다(실측).
//! - `<audio>`·`<video>`: `Media.enable`이 지금 있는 플레이어를 요소의 백엔드 노드 id와 함께 다시 알려 준다(문서에 붙지 않은 `new Audio()`도).
//!   그 요소를 격리 세계로 꺼내 격리 세계의 게터로 재생 상태를 읽는다(페이지가 프로토타입을 바꿔도 격리 세계의 것은 그대로다).
//!   살아 있는 스트림을 쥔 요소도 쓰는 중이다(`IN_USE`): 문서에 붙이지 않은 `<video>`로 스트림을 재생하는 캔버스 녹화·WebRTC도 플레이어로 알려 준다(헤드리스 크롬 155 실측).
//!   이 도메인은 세션의 최상위 프레임 플레이어만 알려 준다(실측): 같은 프로세스 iframe은 문서에 붙은 요소만 `js::GUARD`가 본다.
//! - 카메라·마이크·화면 공유: 살아 있는 스트림을 CDP가 알려 주는 길이 없다(Media·WebAudio·Target·Performance 모두 확인). 그래서 그 프레임
//!   페이지 세계의 `MediaStream`·`MediaStreamTrack` 객체를 힙에서 찾아(`Runtime.queryObjects`) 프로토콜로 꺼낸 진짜(네이티브) 게터로
//!   `active`·`readyState`를 읽는다. 페이지 세계에서 도는 평가는 모두 `throwOnSideEffect`라 페이지가 게터·전역에 덫을 놓아도
//!   덫은 부작용 전에 막혀 아무것도 기록하지 못한다. 덫이 있거나 게터가 바뀌어 있으면 판단을 못 해 막는 쪽(얼리지 않음)으로 본다.
//!   힙을 훑으며 가비지 수집이 돌아 비싸므로 다른 가드가 모두 통과하고, 캡처 권한이나 사용자 활성이 있는 보안 문맥 프레임에서만 한다.
//! - 같은 프로세스 iframe 안의 붙지 않은 `new Audio()`도 같은 방식으로 힙에서 찾는다. 그 프레임의 문서가 소리 나는 미디어를 자동 재생할 수 있을 때만 한다.
//!
//! 힙 훑기(`Runtime.queryObjects`)는 한 번에 힙 전체를 훑고 가비지 수집을 돌리며, 객체의 실행 문맥으로 걸러 프레임마다(문맥마다) 따로 해야 한다.
//! 비용이 힙 크기에 비례하므로 후보 프레임이 많은 큰 페이지에서는 [`Heap`]이 정한 시간 안에서만 훑고, 못 다 훑으면 알 수 없는 것으로 보아 막는 쪽이다.
use crate::cdp::Cdp;
use crate::error::{Error, Result, other};
use crate::page;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::TryRecvError;

const GROUP: &str = "tabripple-sense";

/// 켜고 끄기가 겹치면 두 번째 `enable`은 다시 알려 주지 않는다: 한 번에 하나씩.
static TOGGLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `domain`을 켜서 켜는 순간 다시 알려 주는 `event`들을 모으고 곧바로 끈다. 렌더러는 다시 알리는 이벤트를 `enable` 응답보다 먼저 보낸다(실측).
async fn replay(cdp: &Cdp, session: &str, domain: &str, event: &str) -> Result<Vec<Value>> {
    let _one = TOGGLE.lock().await;
    let mut rx = cdp.subscribe();
    let on = cdp.page(session, &format!("{domain}.enable"), json!({})).await;
    let _ = cdp.page(session, &format!("{domain}.disable"), json!({})).await;
    on?;
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(ev) => {
                if ev.session.as_deref() == Some(session) && ev.method == event {
                    out.push(ev.params);
                }
            }
            Err(TryRecvError::Empty | TryRecvError::Closed) => return Ok(out),
            Err(TryRecvError::Lagged(_)) => return Err(other("missed replayed events")),
        }
    }
}

/// 소리·캡처가 있는가에 대한 답. 확실한 것(`Yes`)은 언제까지나 얼리지 않는 이유이고, 알 수 없는 것(`Unknown`)은 한도 시간(`tuning::UNCERTAIN_MS`)까지만 그렇다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Live {
    No,
    Yes,
    /// 확인이 실패했거나 한도 안에 끝나지 않아 소리·캡처가 있는지 모른다.
    Unknown,
}

impl Live {
    /// 더 확실한 쪽(`Yes` > `Unknown` > `No`).
    pub fn max(self, other: Live) -> Live {
        match (self, other) {
            (Live::Yes, _) | (_, Live::Yes) => Live::Yes,
            (Live::Unknown, _) | (_, Live::Unknown) => Live::Unknown,
            _ => Live::No,
        }
    }
}

/// 실행 중(`running`)인 실시간 `AudioContext`가 있는가(OfflineAudioContext는 소리가 나지 않는다). 같은 프로세스 iframe의 것도 포함된다.
/// 실행 중이라는 것이 소리가 난다는 뜻은 아니다(아무것도 연결하지 않은 컨텍스트도 `running`이다). 그래도 `sounding`은 알 길이 없으므로 소리가 나는 것으로 본다.
/// 멈추거나 닫은 컨텍스트는 `running`이 아니라서 막지 않는다.
pub async fn audio_running(cdp: &Cdp, session: &str) -> Result<bool> {
    let ctxs = replay(cdp, session, "WebAudio", "WebAudio.contextCreated").await?;
    Ok(ctxs.iter().any(|c| {
        c.pointer("/context/contextType").and_then(Value::as_str) == Some("realtime") && c.pointer("/context/contextState").and_then(Value::as_str) == Some("running")
    }))
}

/// 격리 세계에서 요소에 부르는 함수: 쓰는 중인가. 소리가 나게 재생 중이거나(`js::GUARD`의 `audible`과 같은 규칙), 살아 있는 스트림을 쥐고 있다
/// (`GUARD`의 `liveSrc`: 캔버스·영상 녹화의 `captureStream`, WebRTC로 받은 스트림 등). 스트림은 멈춰 있어도 트랙이 살아 있으면 쓰는 중이다.
/// 장치(카메라·마이크·화면) 스트림이 아닌 녹화는 엔진이 알려 주지 않고, 미리 보기 `<video>`를 문서에 붙이지 않는 페이지도 많다(합성용 캔버스에 그리는 영상).
const IN_USE: &str = "function(){const m=this;const s=m.srcObject;if(s&&typeof s.getTracks==='function'&&s.getTracks().some((t)=>t.readyState==='live'))return true;\
return !m.paused&&!m.ended&&!m.muted&&m.volume>0&&m.readyState>2&&(m.tagName==='AUDIO'||m.webkitAudioDecodedByteCount>0)}";

/// 세션 최상위 프레임의 `<audio>`·`<video>`(문서에 붙지 않은 것 포함) 중 소리가 나게 재생 중이거나 살아 있는 스트림을 쥔 것이 있는가(`IN_USE`).
/// `ctx`: 그 프레임의 격리 세계(요소를 거기로 꺼내 읽는다).
pub async fn media_playing(cdp: &Cdp, session: &str, ctx: &Value) -> Result<bool> {
    let players = replay(cdp, session, "Media", "Media.playerCreated").await?;
    let mut nodes: Vec<i64> = players.iter().filter_map(|p| p.pointer("/player/domNodeId").and_then(Value::as_i64)).collect();
    nodes.sort_unstable();
    nodes.dedup();
    let mut playing = false;
    for n in nodes {
        // 그 사이 사라진 요소는 건너뛴다
        let Ok(r) = cdp.page(session, "DOM.resolveNode", json!({ "backendNodeId": n, "executionContextId": ctx, "objectGroup": GROUP })).await else { continue };
        let Some(object) = r.pointer("/object/objectId").cloned() else { continue };
        let v = cdp.page(session, "Runtime.callFunctionOn", json!({ "objectId": object, "functionDeclaration": IN_USE, "returnByValue": true })).await;
        if v.ok().and_then(|v| v.pointer("/result/value").and_then(Value::as_bool)) == Some(true) {
            playing = true;
            break;
        }
    }
    let _ = cdp.page(session, "Runtime.releaseObjectGroup", json!({ "objectGroup": GROUP })).await;
    Ok(playing)
}

/// 소리: 소리 나게 재생 중이거나 살아 있는 스트림을 쥔 미디어 요소(`IN_USE`)와 실행 중인(`running`) 실시간 Web Audio는 쓰는 중으로 본다(`Yes`). 멈추거나(`suspend`) 닫은 컨텍스트는 막지 않는다.
/// 실행 중인 컨텍스트가 실제로 소리를 내는지는 CDP로 알 길이 없다(연결도, 출력의 크기도 알려 주지 않는다: 실측). 크롬의 탭 소리 표시(`Tab::audible`)를 앱이 알려 주지도 않는다
/// (CEF의 `CefAudioHandler`는 소리 알갱이를 복사해 오는 길이라 탭마다 켤 수 없다). 그래서 소리 나는 음악 사이트·게임·통화가 조용해진 줄 알고 끊기는 것보다
/// 조용히 실행 중인 컨텍스트가 탭을 붙들어 두는 쪽으로 틀린다: 사용자가 소리를 잃는 것이 메모리를 조금 더 쓰는 것보다 나쁘다.
/// 확인 자체가 실패하면(이벤트를 놓침 등) 알 수 없는 것(`Unknown`)이고, 알 수 없는 것만 한도 시간까지 얼리지 않는다.
pub async fn sounding(cdp: &Cdp, session: &str, ctx: &Value) -> Live {
    let media = media_playing(cdp, session, ctx).await;
    if media.as_ref().is_ok_and(|m| *m) {
        return Live::Yes;
    }
    let audio = audio_running(cdp, session).await;
    if audio.as_ref().is_ok_and(|a| *a) {
        return Live::Yes;
    }
    match (media, audio) {
        (Ok(false), Ok(false)) => Live::No,
        _ => Live::Unknown,
    }
}

/// 격리 세계에서 프레임마다 한 번: 힙을 훑어 볼 만한 프레임인가.
/// - `capture`: 카메라·마이크·화면을 잡을 수 있었는가. 보안 문맥이 아니면 못 하고, `getUserMedia`는 권한이, `getDisplayMedia`는 사용자 활성이 있어야 한다.
/// - `play`: 이 문서가 소리 나는 미디어를 사용자 동작 없이 재생할 수 있는가. 사용자 활성·미디어 참여도(MEI)·권한 정책·자동 재생 설정을 렌더러가 합쳐 정하는데
///   (크롬에는 이를 알려 주는 API가 없다: `getAutoplayPolicy`는 없다, 155 실측) 소리 나는 `new Audio().play()`를 해 보면 막혔을 때 곧바로 `NotAllowedError`로 거절된다.
///   이 요소는 소스가 없어 소리를 낼 수 없고, 격리 세계에서 만들어 페이지 세계에서는 보이지 않으며, 바로 멈춘다. 거절이 아니면(보류) 재생할 수 있는 문서다.
///   바로 전에 사용자가 건드렸으면(`isActive`) 재생이 그 활성을 쓰므로 해 보지 않고 할 수 있다고 본다. 시도가 실패하면 알 수 없으니 할 수 있다고 본다.
///   최상위 프레임의 미디어는 `Media` 도메인이 보므로 최상위 프레임에서는 해 보지 않는다(`probe`가 거짓).
const FRAME_HINT: &str = r#"async (probe) => {
  let play = true;
  try {
    if (probe && (!navigator.userActivation || !navigator.userActivation.isActive)) {
      const a = new Audio();
      a.play().catch((e) => { if (e && e.name === 'NotAllowedError') play = false; });
      await null;
      a.pause();
    }
  } catch (e) {}
  let capture = false;
  if (isSecureContext && navigator.mediaDevices) {
    const ua = navigator.userActivation;
    if (!ua || ua.hasBeenActive) capture = true;
    else for (const name of ['camera', 'microphone']) {
      try { if ((await navigator.permissions.query({ name })).state === 'granted') { capture = true; break; } } catch (e) {}
    }
  }
  return { capture, play };
}"#;

#[derive(Debug, Clone, Copy)]
struct Hint {
    capture: bool,
    play: bool,
}

/// 프레임마다 `FRAME_HINT`. `None`은 이 세션 소속이 아닌 프레임(다른 프로세스의 프레임은 자기 세션에서 따로 본다).
/// 물음 자체가 실패하면 알 수 없으니 둘 다 할 수 있다고 본다.
async fn hints(cdp: &Cdp, session: &str, frames: &[String]) -> Vec<Option<Hint>> {
    let mut out = Vec::with_capacity(frames.len());
    for (i, frame) in frames.iter().enumerate() {
        let expr = format!("({FRAME_HINT})({})", i > 0);
        out.push(match page::eval_in(cdp, session, frame, &expr).await {
            Ok(v) => Some(Hint { capture: v.get("capture").and_then(Value::as_bool) != Some(false), play: v.get("play").and_then(Value::as_bool) != Some(false) }),
            Err(Error::Protocol { .. }) => None,
            Err(_) => Some(Hint { capture: true, play: true }),
        });
    }
    out
}

/// 힙 훑기에 쓸 수 있는 시간. 동결 가드의 제한 시간(4초) 안에 끝나야 하고, 가드는 이 밖에도 프레임 평가와 소리 확인을 한다.
/// 넘기면 어차피 가드가 실패해 다음 주기에 같은 훑기를 되풀이하므로, 넘을 것 같으면 시작하지 않고 막는 쪽으로 끝낸다.
const HEAP_BUDGET: Duration = Duration::from_millis(3000);

/// 한 번의 확인(`hidden_live`)이 힙을 훑는 데 쓴 시간. 힙을 훑는 한 번은 프레임 수와 상관없이 힙 크기에 비례해 걸린다.
/// 훑는 세션이 그리는 사이트(`host`)와 훑기 기록(`scans`: 훑으면 안 되는 사이트)도 쥐고, 훑을 때마다 보내기 직전에 다시 본다(`query_objects`).
struct Heap {
    start: Instant,
    /// 지금까지 한 번 훑는 데 가장 오래 걸린 시간.
    slowest: Duration,
    host: Option<String>,
    scans: HeapScans,
}

impl Heap {
    fn new(host: Option<String>, scans: HeapScans) -> Heap {
        Heap { start: Instant::now(), slowest: Duration::ZERO, host, scans }
    }

    /// 이 세션의 사이트를 훑으면 안 되는가(훑기가 그 사이트의 렌더러를 죽인 적이 있다).
    fn refused(&self) -> bool {
        self.host.as_deref().is_some_and(|h| self.scans.is_unsafe(h))
    }

    /// 한 번 더 훑어도 한도 안에 끝날 것 같은가(지금까지 가장 오래 걸린 만큼 더 걸린다고 본다). 첫 번째는 늘 해 본다.
    fn allows(&self) -> bool {
        self.start.elapsed() + self.slowest <= HEAP_BUDGET
    }

    /// `proto`를 프로토타입으로 가진, 프로토타입과 같은 문맥의 객체들. 실패하거나 한도 때문에 못 하면 `None`(알 수 없음).
    async fn query_objects(&mut self, cdp: &Cdp, session: &str, proto: &Value) -> Option<Value> {
        if !self.allows() {
            return None;
        }
        let t = Instant::now();
        let q = query_objects(cdp, session, self.host.as_deref(), &self.scans, json!({ "prototypeObjectId": proto, "objectGroup": GROUP })).await.ok();
        self.slowest = self.slowest.max(t.elapsed());
        q
    }
}

/// 힙 훑기(`Runtime.queryObjects`)의 기록. 컨트롤러가 하나를 쥐고(`State::heap_scans`) 훑는 쪽은 복제해 함께 쓴다.
/// - 훑기가 렌더러를 죽인 사이트(호스트): 앱이 도는 동안 잊지 않고, 훑기마다 명령을 보내기 직전에 본다(`query_objects`). 동결 하나가 여러 프레임을 차례로 훑는 사이
///   다른 탭의 훑기가 같은 사이트를 죽였으면 남은 훑기도 하지 않는다.
/// - 보낸 훑기: 요청마다 적고(번호 → `InFlight`) 성공한 답을 받으면 그 요청만 지운다. 남아 있는 것은 아직 답이 없거나 실패한 훑기다.
///   한 세션에 훑기가 겹칠 수 있다(라이브 앱 확인과 동결 확인): 세션으로 적으면 먼저 끝난 쪽이 다른 쪽의 기록까지 지워, 다른 쪽이 렌더러를 죽여도 알지 못했다.
///
/// 크롬 156의 V8은 어떤 페이지(네이버 지도)에서 이 훑기 중에 렌더러를 죽인다(`HeapProfiler::QueryObjects` → `UnreachableObjectsFilter::MarkReachableObjects`에서
/// 매핑되지 않은 주소를 읽어 SIGBUS, 크롬의 "앗, 이런!" 오류 코드 10). 렌더러가 죽었다는 알림(`Target.targetCrashed`)이 왔을 때 그 세션의 훑기가 남아 있으면
/// 훑기가 죽인 것으로 보고(`killed`) 훑기를 보낼 때 적어 둔 사이트를 다시 훑지 않는다. 다른 프로세스 iframe은 자기 세션과 자기 사이트로 적힌다.
#[derive(Debug, Clone, Default)]
pub struct HeapScans(std::sync::Arc<std::sync::Mutex<ScanLog>>);

#[derive(Debug, Default)]
struct ScanLog {
    unsafe_hosts: std::collections::HashSet<String>,
    in_flight: std::collections::HashMap<u64, InFlight>,
    seq: u64,
}

/// 보낸 힙 훑기 하나: 보낸 세션, 그 세션이 그리는 사이트(모르면 None), 보낸 시각.
#[derive(Debug)]
struct InFlight {
    session: String,
    host: Option<String>,
    at: Instant,
}

/// 훑기가 렌더러를 죽였다고 볼 수 있는 시간: 죽었다는 알림은 보통 곧바로 오지만, 답(실패)이 먼저 올 수도 있다.
const HEAP_CRASH_WINDOW: Duration = Duration::from_secs(10);

impl HeapScans {
    /// 훑기가 이 사이트의 렌더러를 죽인 적이 있다.
    pub fn is_unsafe(&self, host: &str) -> bool {
        self.0.lock().unwrap().unsafe_hosts.contains(host)
    }

    pub fn mark_unsafe(&self, host: &str) {
        self.0.lock().unwrap().unsafe_hosts.insert(host.to_string());
    }

    /// 세션 `session`의 렌더러가 방금 죽었다: 그 세션에 끝나지 않은(답이 없거나 실패한) 훑기가 `HEAP_CRASH_WINDOW` 안에 있었으면 그 훑기들이 적어 둔 사이트를
    /// 돌려준다(사이트를 모르는 훑기뿐이면 빈 목록). 없었으면 None. 물으면 그 세션의 기록을 지운다.
    pub(crate) fn killed(&self, session: &str) -> Option<Vec<String>> {
        let mut log = self.0.lock().unwrap();
        log.in_flight.retain(|_, f| f.at.elapsed() < HEAP_CRASH_WINDOW * 6);
        let mut killed = false;
        let mut hosts: Vec<String> = Vec::new();
        log.in_flight.retain(|_, f| {
            if f.session != session {
                return true;
            }
            if f.at.elapsed() < HEAP_CRASH_WINDOW {
                killed = true;
                if let Some(h) = f.host.as_ref().filter(|h| !hosts.contains(h)) {
                    hosts.push(h.clone());
                }
            }
            false
        });
        killed.then_some(hosts)
    }
}

/// `Runtime.queryObjects`를 보낸다(다른 모듈도 힙을 훑을 때는 이것을 쓴다). `host`는 세션 `session`이 그리는 사이트다.
/// 그 사이트를 훑으면 안 되면(`HeapScans::is_unsafe`) 보내지 않고 오류를 돌려준다. 보낸 사이 렌더러가 죽으면 `HeapScans::killed`가 알아본다.
pub(crate) async fn query_objects(cdp: &Cdp, session: &str, host: Option<&str>, scans: &HeapScans, params: Value) -> Result<Value> {
    let key = {
        let mut log = scans.0.lock().unwrap();
        if host.is_some_and(|h| log.unsafe_hosts.contains(h)) {
            return Err(other("not scanning the heap of a site whose renderer a heap scan crashed"));
        }
        // 답을 기다리다 버려진 훑기(제한 시간에 끊긴 확인)의 오래된 기록
        log.in_flight.retain(|_, f| f.at.elapsed() < HEAP_CRASH_WINDOW * 6);
        log.seq += 1;
        let key = log.seq;
        log.in_flight.insert(key, InFlight { session: session.to_string(), host: host.map(String::from), at: Instant::now() });
        key
    };
    let r = cdp.page(session, "Runtime.queryObjects", params).await;
    if r.is_ok() {
        scans.0.lock().unwrap().in_flight.remove(&key);
    }
    r
}

/// 숨은 소리·캡처 확인(`hidden_live`)에서 힙을 훑을 것. 훑기는 비싸고(가비지 수집) 위험하므로(위 `HEAP_SCANS`) 다른 길로 답을 아는 것은 훑지 않는다.
#[derive(Debug, Clone)]
pub struct Scan {
    /// 카메라·마이크·화면 공유 스트림을 찾는다. 엔진이 모든 탭의 캡처 요청을 알려 주고 이 탭은 요청한 적이 없으면 스트림이 있을 수 없어 훑지 않는다.
    pub capture: bool,
    /// 같은 프로세스 iframe의 붙지 않은 재생 중 미디어를 찾는다. 크롬이 탭에서 소리가 안 난다고 하고 최근 소리를 낸 증거도 없으면 훑지 않는다(`Inner::heap_scan`).
    pub iframe_media: bool,
    /// 컨트롤러의 훑기 기록. 훑을 세션의 사이트를 훑기가 죽인 적이 있으면 훑지 않고, 훑을 것이 있었으면 알 수 없는 것(`Unknown`)으로 답한다.
    pub heap: HeapScans,
}

impl Scan {
    /// 모두 훑는다(엔진 신호가 없을 때).
    pub fn all() -> Scan {
        Scan { capture: true, iframe_media: true, heap: HeapScans::default() }
    }
}

/// 살아 있는 캡처의 표지: (인터페이스, 속성, 살아 있을 때의 값). 페이지가 스트림만 쥐고 있으면 트랙 객체는 가비지 수집돼 없을 수 있고(실측),
/// 트랙만 쥐고 있으면 스트림 객체가 없을 수 있어 둘 다 본다.
fn live_signs() -> [(&'static str, &'static str, Value); 2] {
    [("MediaStream", "active", json!(true)), ("MediaStreamTrack", "readyState", json!("live"))]
}

/// 페이지 세계에서(부작용 없이) 객체 배열에 부르는 함수: 받은 진짜 게터 `g`로 읽은 값이 `want`인 것이 있는가.
/// 게터를 프로토타입에서 다시 찾지 않으므로 객체에 덮어쓴 속성에도 속지 않는다.
const ANY: &str = "function(g,want){for(let i=0;i<this.length;i++){if(g.call(this[i])===want)return true}return false}";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Seen {
    No,
    Yes,
    /// 덫·바뀐 게터·실패: 알 수 없다.
    Unknown,
}

/// 응답이 예외인가. 부작용 검사에 걸렸으면(페이지가 덫을 놓았다) `Some(true)`, 다른 예외(그런 전역이 없음 등)면 `Some(false)`.
fn thrown(r: &Value) -> Option<bool> {
    let ex = r.get("exceptionDetails")?;
    let text = ex.pointer("/exception/description").or_else(|| ex.get("text")).and_then(Value::as_str).unwrap_or("");
    Some(text.contains("side-effect"))
}

/// 세션의 최상위가 아닌 프레임 `frame`의 문서를 페이지 세계 객체로 꺼낸다(그 위에서 부르는 함수는 그 문서의 전역에서 돈다).
async fn frame_doc(cdp: &Cdp, session: &str, frame: &str) -> Option<Value> {
    let owner = cdp.page(session, "DOM.getFrameOwner", json!({ "frameId": frame })).await.ok()?;
    let d = cdp.page(session, "DOM.describeNode", json!({ "backendNodeId": owner.get("backendNodeId")? })).await.ok()?;
    let doc = d.pointer("/node/contentDocument/backendNodeId")?.clone();
    let o = cdp.page(session, "DOM.resolveNode", json!({ "backendNodeId": doc, "objectGroup": GROUP })).await.ok()?;
    o.pointer("/object/objectId").cloned()
}

/// 프레임의 페이지 세계에서 부작용 없이 식을 평가한다. `doc`이 없으면 세션의 기본 문맥(최상위 프레임).
async fn in_main(cdp: &Cdp, session: &str, doc: Option<&Value>, expr: &str) -> Result<Value> {
    match doc {
        None => cdp.page(session, "Runtime.evaluate", json!({ "expression": expr, "throwOnSideEffect": true, "objectGroup": GROUP })).await,
        Some(d) => {
            let f = format!("function(){{return {expr}}}");
            cdp.page(session, "Runtime.callFunctionOn", json!({ "objectId": d, "functionDeclaration": f, "throwOnSideEffect": true, "objectGroup": GROUP })).await
        }
    }
}

/// 이 프레임의 페이지 세계에 `iface` 객체 중 `attr`이 `want`인 것이 있는가.
async fn any_live(cdp: &Cdp, session: &str, heap: &mut Heap, doc: Option<&Value>, iface: &str, attr: &str, want: &Value) -> Seen {
    let Ok(r) = in_main(cdp, session, doc, &format!("{iface}.prototype")).await else { return Seen::Unknown };
    match thrown(&r) {
        Some(true) => return Seen::Unknown,
        Some(false) => return Seen::No,
        None => {}
    }
    let Some(proto) = r.pointer("/result/objectId").cloned() else { return Seen::No };
    // 진짜 게터: 프로토콜로 꺼내므로 페이지 코드가 돌지 않는다. 페이지가 바꿔 놓았으면 진짜 값을 읽을 길이 없다
    let Ok(p) = cdp.page(session, "Runtime.getProperties", json!({ "objectId": proto, "ownProperties": true, "objectGroup": GROUP })).await else { return Seen::Unknown };
    let getter = p.get("result").and_then(Value::as_array).and_then(|a| a.iter().find(|x| x.get("name").and_then(Value::as_str) == Some(attr))).and_then(|x| x.get("get"));
    let native = format!("function get {attr}() {{ [native code] }}");
    let Some(getter) = getter.filter(|g| g.get("description").and_then(Value::as_str) == Some(native.as_str())).and_then(|g| g.get("objectId")).cloned() else {
        return Seen::Unknown;
    };
    let Some(q) = heap.query_objects(cdp, session, &proto).await else { return Seen::Unknown };
    let Some(arr) = q.pointer("/objects/objectId").cloned() else { return Seen::Unknown };
    let args = json!([{ "objectId": getter }, { "value": want }]);
    let call = json!({ "objectId": arr, "functionDeclaration": ANY, "arguments": args, "returnByValue": true, "throwOnSideEffect": true });
    match cdp.page(session, "Runtime.callFunctionOn", call).await {
        Ok(r) if thrown(&r).is_none() => match r.pointer("/result/value").and_then(Value::as_bool) {
            Some(true) => Seen::Yes,
            Some(false) => Seen::No,
            None => Seen::Unknown,
        },
        _ => Seen::Unknown,
    }
}

/// 한 프레임에서 확인할 미디어 요소의 최대 개수.
const MAX_ELEMENTS: usize = 64;

/// 세션의 최상위가 아닌 프레임(같은 프로세스 iframe)에 문서에 붙지 않은 `new Audio()`를 포함해 소리가 나게 재생 중이거나 살아 있는 스트림을 쥔 요소(`IN_USE`)가 있는가.
/// `Media` 도메인은 최상위 프레임의 플레이어만 알려 주므로(실측), 이 프레임들은 페이지 세계 힙에서 `HTMLMediaElement` 객체를 찾아
/// 백엔드 노드 id로 격리 세계에 꺼내 읽는다(`media_playing`과 같은 게터).
/// 힙을 훑어 비싸므로, 그 문서가 소리 나게 자동 재생할 수 있는 프레임(`Hint::play`)만 훑고 훑는 시간은 `heap`이 정한 한도 안에서만 쓴다.
/// 덫이 있어 프로토타입을 못 읽거나 한도 안에 다 못 훑는 등 알 수 없으면 `Unknown`이다(한도 시간까지만 얼리지 않는다). 소리 나게 재생 중인 요소를 찾으면 `Yes`다.
async fn iframe_media(cdp: &Cdp, session: &str, frames: &[String], hints: &[Option<Hint>], heap: &mut Heap) -> Live {
    let mut found = Live::No;
    'frames: for (frame, hint) in frames.iter().zip(hints).skip(1) {
        // 이 세션 소속이 아닌(다른 프로세스) 프레임은 자기 세션에서 따로 보고, 소리 나게 자동 재생할 수 없는 문서는 소리를 낼 수 없다
        if !hint.is_some_and(|h| h.play) {
            continue;
        }
        let Some(doc) = frame_doc(cdp, session, frame).await else { continue };
        let Ok(ctx) = page::world_of(cdp, session, frame).await else { continue };
        let Ok(r) = in_main(cdp, session, Some(&doc), "HTMLMediaElement.prototype").await else {
            found = Live::Unknown;
            break;
        };
        match thrown(&r) {
            Some(true) => {
                found = Live::Unknown;
                break;
            }
            Some(false) => continue,
            None => {}
        }
        let Some(proto) = r.pointer("/result/objectId").cloned() else { continue };
        let Some(q) = heap.query_objects(cdp, session, &proto).await else {
            found = Live::Unknown;
            break;
        };
        let Some(arr) = q.pointer("/objects/objectId").cloned() else { continue };
        let Ok(p) = cdp.page(session, "Runtime.getProperties", json!({ "objectId": arr, "ownProperties": true, "objectGroup": GROUP })).await else {
            found = Live::Unknown;
            break;
        };
        let elements = p.get("result").and_then(Value::as_array).into_iter().flatten().filter(|x| x.get("name").and_then(Value::as_str).is_some_and(|n| n.parse::<u32>().is_ok()));
        for el in elements.filter_map(|x| x.pointer("/value/objectId").cloned()).take(MAX_ELEMENTS) {
            let Some(node) = cdp.page(session, "DOM.describeNode", json!({ "objectId": el })).await.ok().and_then(|d| d.pointer("/node/backendNodeId").cloned()) else { continue };
            let Ok(r) = cdp.page(session, "DOM.resolveNode", json!({ "backendNodeId": node, "executionContextId": ctx, "objectGroup": GROUP })).await else { continue };
            let Some(object) = r.pointer("/object/objectId").cloned() else { continue };
            let v = cdp.page(session, "Runtime.callFunctionOn", json!({ "objectId": object, "functionDeclaration": IN_USE, "returnByValue": true })).await;
            if v.ok().and_then(|v| v.pointer("/result/value").and_then(Value::as_bool)) == Some(true) {
                found = Live::Yes;
                break 'frames;
            }
        }
    }
    found
}

/// 페이지 밖에서 단서가 없는 살아 있는 소리·캡처: 카메라·마이크·화면 공유 스트림, iframe 안의 붙지 않은 미디어 요소.
/// 둘 다 힙을 훑어 비싸므로 다른 가드가 모두 통과했을 때와 교체 직전에만 부르고, 훑는 시간은 한 번의 호출에서 `HEAP_BUDGET`까지만 쓴다.
/// 찾았으면 `Yes`, 알 수 없으면(한도 안에 다 못 훑음 포함) `Unknown`이다.
/// `scan`이 훑지 말라는 것은 훑지 않는다(다른 길로 없다고 안다). 이 세션이 그리는 사이트(최상위 프레임의 호스트)를 훑으면 안 되면(`Scan::heap`)
/// 훑어야 할 프레임이 있을 때 `Unknown`이다. 목록은 훑기마다 보내기 직전에도 다시 본다(그 사이 다른 탭의 훑기가 그 사이트를 죽였을 수 있다).
pub async fn hidden_live(cdp: &Cdp, session: &str, scan: &Scan) -> Live {
    if !scan.capture && !scan.iframe_media {
        return Live::No;
    }
    let Ok((frames, top_url)) = page::frames_and_top_url(cdp, session).await else { return Live::No };
    let hints = hints(cdp, session, &frames).await;
    let mut heap = Heap::new(top_url.as_deref().and_then(crate::liveapp::host_of), scan.heap.clone());
    if heap.refused() {
        // 훑었을 프레임이 있으면 알 수 없다(그 프레임은 `capturing`·`iframe_media`가 훑는 조건과 같다)
        let would = hints.iter().enumerate().any(|(i, h)| h.is_some_and(|h| (scan.capture && h.capture) || (scan.iframe_media && i > 0 && h.play)));
        return if would { Live::Unknown } else { Live::No };
    }
    let mut found = if scan.capture { capturing(cdp, session, &frames, &hints, &mut heap).await } else { Live::No };
    if found != Live::Yes && scan.iframe_media {
        found = found.max(iframe_media(cdp, session, &frames, &hints, &mut heap).await);
    }
    let _ = cdp.page(session, "Runtime.releaseObjectGroup", json!({ "objectGroup": GROUP })).await;
    found
}

/// 이 세션의 프레임 중 살아 있는 카메라·마이크·화면 공유 스트림을 쥔 것이 있는가. 확실하면 `Yes`, 알 수 없으면 `Unknown`이다.
/// 다른 프로세스의 프레임은 자기 세션에서 따로 본다.
async fn capturing(cdp: &Cdp, session: &str, frames: &[String], hints: &[Option<Hint>], heap: &mut Heap) -> Live {
    let mut found = Live::No;
    'frames: for (i, (frame, hint)) in frames.iter().zip(hints).enumerate() {
        // 이 세션 소속이 아닌 프레임이거나 잡을 수 없는 프레임
        if !hint.is_some_and(|h| h.capture) {
            continue;
        }
        let doc = if i == 0 {
            None
        } else {
            match frame_doc(cdp, session, frame).await {
                Some(d) => Some(d),
                None => continue,
            }
        };
        for (iface, attr, want) in live_signs() {
            match any_live(cdp, session, heap, doc.as_ref(), iface, attr, &want).await {
                Seen::Yes => {
                    found = Live::Yes;
                    break 'frames;
                }
                Seen::Unknown => found = Live::Unknown,
                Seen::No => {}
            }
        }
    }
    found
}
