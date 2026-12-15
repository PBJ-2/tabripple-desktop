//! 동결: 전체 페이지 타일 + 링크·글자 레이어를 저장하고, 탭의 페이지를 동결 화면으로 바꾼다(기록 항목 교체).
use crate::controller::{FrozenRt, Inner, LiveShot, State};
use crate::doc::DocKind;
use crate::error::{Error, Result, other};
use crate::frozen_url;
use crate::js;
use crate::page::{self, Guard};
use crate::policy::{self, Skip};
use crate::sense::Live;
use crate::store::{Fidelity, Meta, Overlay, Tile};
use crate::util::{new_id, now_ms};
use base64::Engine;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

mod post;
mod pins;
pub(crate) mod quiet;

const SHOT_TIMEOUT: Duration = Duration::from_secs(20);
/// 사이트 아이콘을 받는 데 쓰는 최대 시간(후보 둘을 합쳐서).
const ICON_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_PAGE_W: f64 = 3000.0;
// POST results cannot fill gaps by reloading. Allow a longer, still bounded tile run.
const POST_MAX_H: u32 = 40_000;

fn capture_size(lm: &Value, max_h: u32, post: bool) -> Option<(f64, u32, u32)> {
    let dim = |path| lm.pointer(path).and_then(Value::as_f64).or_else(|| (!post).then_some(1.0));
    let w = dim("/cssContentSize/width")?.ceil();
    let h = dim("/cssContentSize/height")?.ceil() as u32;
    if w < 1.0 || h == 0 || (post && (w > MAX_PAGE_W || h > max_h)) {
        return None;
    }
    Some((w.min(MAX_PAGE_W), h, h.min(max_h)))
}

fn same_view(a: &page::Metrics, b: &page::Metrics) -> bool {
    a.href == b.href && (a.x, a.y, a.vw, a.vh, a.dpr) == (b.x, b.y, b.vw, b.vh, b.dpr)
}
/// 자리·문서가 그대로인 마지막 화면도 이만큼 지나면 다시 찍는다(페이지 안의 내용만 바뀐 것을 따라잡으려고). 자리·문서가 바뀌면 곧바로 다시 찍는다.
/// 앱이 맨 앞이면 사용자가 페이지를 다루는 중이라 내용이 자주 바뀐다: 그림이 늦으면 복사본에 옛 배치가 지금의 클릭 자리 위에 보인다.
const SHOT_REFRESH_MS: u64 = 20_000;
/// 앱이 뒤에 있는 동안의 `SHOT_REFRESH_MS`. 사용자가 다루지 않는 페이지라 덜 찍는다.
const SHOT_REFRESH_INACTIVE_MS: u64 = 60_000;
/// 앱의 창 추적이 창이 화면에 보이는지 답하기를 기다리는 시간(`Inner::window_on_screen`). 넘으면 보이는 것으로 본다.
const ON_SCREEN_WAIT: Duration = Duration::from_secs(2);
/// 새 복사본 문서에 거는 스크립트(`js::SWAP_IN`)가 유효한 시간(ms): 이 뒤에 만들어진 문서에서는 아무것도 하지 않는다(거두지 못했을 때를 위한 것이다).
const SWAP_TTL_MS: u64 = 15_000;

/// 교체한 뒤 새 복사본 문서를 보이는 방법(`Inner::replace_with_swap`, `js::SWAP_IN`).
pub(crate) struct Swap {
    /// 저장 위치(CSS px).
    pub x: i64,
    pub y: i64,
    /// 사용자가 지금 이 탭을 볼 수 있으면 교체 직전의 뷰포트 그림(JPEG)과 그 CSS 크기(가로, 세로): 복사본의 그림이 오기 전부터 이 그림을 보인다.
    pub img: Option<(Vec<u8>, f64, f64)>,
}

/// 동결이 페이지에 묻는 짧은 호출의 한도. 탭 하나가 멈춰 있어도(떠 있는 대화 상자, 바쁜 스크립트) 동결과 그 뒤의 주기 작업이 오래 묶이지 않게 한다.
/// 화면 찍기(`SHOT_TIMEOUT`)와 DOM 스냅샷은 큰 페이지에서 오래 걸릴 수 있어 따로 둔다.
const EVAL_TIMEOUT: Duration = Duration::from_secs(4);

async fn quick<T>(what: &str, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(EVAL_TIMEOUT, f).await.map_err(|_| Error::Timeout(what.to_string()))?
}

/// 뷰포트 위·아래 가장자리에 걸친 것: 가장자리마다 다섯 곳에서, 고정·붙는 요소를 빼고 맨 위에 있는 요소의 [태그, 문서 기준 위치, 높이, 글].
/// 복사본에서 뷰포트 그림(오버레이)과 그 위아래 타일이 맞닿는 곳이다: 이것이 바뀌었으면 두 그림이 그 자리에서 어긋난다(뷰포트 안에서 상자가 커져 그 아래가 밀린 것 등).
const EDGES: &str = r#"() => {
  const pinned = (e) => { for (; e && e !== document.documentElement; e = e.parentElement) { const p = getComputedStyle(e).position; if (p === 'fixed' || p === 'sticky') return true; } return false; };
  const out = [];
  for (const y of [1, innerHeight - 2]) for (let i = 1; i <= 5; i++) {
    const e = document.elementsFromPoint(innerWidth * i / 6, y).find((e) => !pinned(e));
    const r = e && e.getBoundingClientRect();
    // 같은 높이의 줄이 밀려 다른 줄이 그 자리에 온 것도 알도록 그 요소의 글(바로 아래 글 마디만)과 그림 주소를 함께 적는다
    const own = e ? [...e.childNodes].filter((n) => n.nodeType === 3).map((n) => n.nodeValue).join('').trim().slice(0, 40) + (e.currentSrc || '').slice(-60) : '';
    out.push(e ? [e.tagName, Math.round(r.top + scrollY), Math.round(r.height), own] : null);
  }
  return out;
}"#;

/// 두 가장자리 배치(`EDGES`)가 같은가. 어느 하나를 읽지 못했으면 견주지 않는다(같다고 본다).
fn same_edges(a: &Value, b: &Value) -> bool {
    !(a.is_array() && b.is_array()) || a == b
}

/// 동결 한 판의 앞뒤에 견주는 배치: 문서 높이와, 판을 시작할 때 뷰포트 위·아래 가장자리(가장자리마다 다섯 곳)에 있던 요소들의 문서 기준 배치 위치와 아래 끝.
/// `pick`이면 지금 가장자리의 요소를 새로 고르고, 아니면 앞서 고른 그 요소들을 다시 잰다. 위치는 변형(`transform`)을 빼고 배치로만 잰다(`offsetTop`):
/// 제자리에서 움직이는 것(넘어가는 슬라이드, 흐르는 소식 줄, 동영상)과 글·그림만 바뀌는 것은 배치가 그대로라 다르게 치지 않고, 늦게 뜬 띠가 내용을 밀면 다르다.
/// 그사이 상자가 없어진 요소(감춘 슬라이드)는 견주지 않는다(`null`).
/// 찍는 것은 문서 위쪽 `cap` CSS px까지라(`Settings::max_page_h`) 높이와 아래 끝은 거기까지만 재고, 거기서 시작하는 요소는 견주지 않는다:
/// 그 아래에서 계속 자라는 페이지(줄이 붙는 빌드 기록, 대화)는 찍는 부분이 그대로인데도 판마다 달라 끝내 얼리지 못했다.
const LAYOUT: &str = r#"(pick, cap) => {
  const pinned = (e) => { for (; e && e !== document.documentElement; e = e.parentElement) { const p = getComputedStyle(e).position; if (p === 'fixed' || p === 'sticky') return true; } return false; };
  if (pick) {
    const at = [];
    for (const y of [1, innerHeight - 2]) for (let i = 1; i <= 5; i++) {
      let e = document.elementsFromPoint(innerWidth * i / 6, y).find((e) => !pinned(e));
      while (e && !(e instanceof HTMLElement)) e = e.parentElement;
      at.push(e ? new WeakRef(e) : null);
    }
    globalThis.__trLayoutAt = at;
  }
  const top = (e) => { let y = 0; for (let n = e; n; n = n.offsetParent) y += n.offsetTop; return y; };
  const at = (globalThis.__trLayoutAt || []).map((r) => {
    const e = r && r.deref();
    if (!(e && e.isConnected && e.getClientRects().length)) return null;
    const y = top(e);
    return y >= cap ? null : [y, Math.min(y + e.offsetHeight, cap)];
  });
  return [Math.min(document.documentElement.scrollHeight, cap), at];
}"#;

/// 두 배치(`LAYOUT`)가 같은가: 찍는 높이까지의 문서 높이가 같고, 두 번 다 상자가 있던 요소는 자리와 아래 끝이 같다. 어느 하나를 읽지 못했으면 견주지 않는다(같다고 본다).
fn same_layout(a: &Value, b: &Value) -> bool {
    let (Some(a), Some(b)) = (a.as_array(), b.as_array()) else { return true };
    let at = |v: &[Value]| v.get(1).and_then(Value::as_array).cloned().unwrap_or_default();
    a.first() == b.first() && at(a).iter().zip(at(b).iter()).all(|(x, y)| x.is_null() || y.is_null() || x == y)
}

/// 이 탭의 카메라·마이크·화면 공유가 꺼져 있다는 것을 페이지 안의 확인(힙 훑기)과 따로 아는가: 엔진이 모든 탭의 캡처 요청을 알려 주고
/// (`State::capture_signal`) 이 탭은 요청한 적도, 캡처 중이라고 알려진 적도 없다. 그때만 캡처를 확인하지 못한 채로 한도 시간이 지나 얼릴 수 있다.
pub(crate) fn capture_known_off(st: &State, id: &str) -> bool {
    st.capture_signal && !st.capture_requests.contains_key(id) && st.tabs.get(id).is_some_and(|t| !t.capturing)
}

/// 카메라·마이크·화면 공유를 요청한 뒤 이만큼(ms)은 엔진이 캡처 중이라고 알리기 전이라도 캡처 중으로 본다(`Inner::capturing`).
/// 요청과 캡처 시작 알림(`Controller::set_capturing`) 사이에는 권한 확인과 장치 열기가 있다: 그 사이에 교체하면 막 시작된 녹음이 끊긴다.
pub(crate) const MEDIA_ASK_HOLD_MS: u64 = 15_000;

/// 한 탭의 카메라·마이크·화면 공유 요청(`State::capture_requests`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MediaAsks {
    /// 지금까지 요청한 횟수. 동결은 시작할 때의 횟수와 교체 직전의 횟수를 견준다(`Inner::media_asked_since`): 시각은 같은 ms 안의 요청을 놓칠 수 있다.
    pub n: u64,
    /// 마지막으로 요청한 시각(ms).
    pub last: u64,
}

/// 이 탭이 카메라·마이크·화면 공유를 요청했다(엔진의 요청 알림이나 캡처 시작 알림).
pub(crate) fn note_media_ask(st: &mut State, id: &str, now: u64) {
    let a = st.capture_requests.entry(id.to_string()).or_default();
    a.n += 1;
    a.last = now;
}

/// 동결 하나가 무엇을 해도 되는가(`Inner::do_freeze`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Job {
    /// 보이는 탭도 얼린다: 앱이 오래 뒤에 있는 동안 화면이 그대로인 것을 확인한 보던 탭(`budget::Plan::visible_ok`). 그때 "사용자가 이 탭으로 왔다"는
    /// 판단은 탭이 보이는지 대신 앱이 맨 앞으로 왔는지로 한다.
    pub deep: bool,
    /// 자동 동결(예산·쓰지 않은 시간·앱을 오래 떠남)이면 고를 때 본 탭의 마지막 활성 시각(`budget::Plan::picked`). 사용자가 직접 재우면 None.
    /// 자동 동결은 그 뒤 사용자가 탭에 다녀갔으면 그만두고(`Inner::revisited`), 편집기(`policy::editor_skip`)는 건드리지 않으며,
    /// 되살릴 때 돌려 놓을 상태를 읽지 못하면 얼리지 않는다(다음 주기에 다시 해 본다).
    pub picked: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FreezeOutcome {
    Frozen {
        copy: String,
        bytes: u64,
        tiles: usize,
        links: usize,
        texts: usize,
        overlay: bool,
        ms: u64,
        /// 탭이 동결 화면으로 바뀌어 원래 문서가 사라진 것을 확인했다.
        replaced: bool,
        /// 복사본 없이 제목과 주소만 보이는 자리표시 화면으로 동결했다. no-store·모르는 문서도 보통 문서처럼 복사본을 만들므로
        /// 지금은 늘 거짓이다(자리표시 화면은 복사본 없이 되살린 세션 복원에서만 생긴다).
        placeholder: bool,
    },
    Skipped(Skip),
    Failed(String),
}

/// 탭의 브라우저 쪽 확대 배율(Cmd +/-): `Page.getLayoutMetrics`의 `cssVisualViewport.zoom`(CSS 픽셀 → 화면 단위). 읽지 못하거나 이상한 값이면 1.
/// `devicePixelRatio`는 화면 배율에 이 배율이 곱해진 값이라 둘을 가를 수 없다.
pub fn page_zoom(lm: &Value) -> f64 {
    lm.pointer("/cssVisualViewport/zoom").and_then(Value::as_f64).filter(|z| z.is_finite() && (0.2..=6.0).contains(z)).unwrap_or(1.0)
}

/// 복사본을 열 확대 단계(`frozen_url::zoom_step`, `Meta::zoom`): 탭의 확대 배율을 **읽었을 때만**. 읽지 못하면 None이라 기본 호스트(크롬 기본 배율)에 연다:
/// `page_zoom`처럼 1로 치면 100% 호스트에 열려, 기본 배율을 110%로 둔 사용자의 복사본이 100%로 그려진다.
pub(crate) fn copy_zoom_step(lm: &Value) -> Option<u32> {
    lm.pointer("/cssVisualViewport/zoom").and_then(Value::as_f64).and_then(frozen_url::zoom_step)
}

/// 문서의 한 구간(CSS 픽셀)을 찍는 `Page.captureScreenshot` 인자.
/// `clip`의 좌표와 크기는 CSS 픽셀이 아니라 확대 배율이 곱해진 화면 단위로 읽힌다(실측: 배율 1.44에서 CSS 3000px 자리를 달라고 했더니 CSS 2083px 자리가 1.44배 크게 찍혔다).
/// 배율을 곱하지 않으면 확대한 탭의 타일이 살아 있던 화면과 다른 크기·자리로 찍혀, 오버레이 아래로 어긋난 두 번째 표가 보인다.
/// `scale`: 이미지 픽셀/CSS 픽셀 = `min(타일 배율, 화면 배율) / 화면 배율`(`clip.scale`은 확대와 따로 곱해진다).
pub(crate) fn tile_params(zoom: f64, page_w: f64, y: u32, h: u32, scale: f64) -> Value {
    json!({ "format": "webp", "quality": 85, "captureBeyondViewport": true,
        "clip": { "x": 0, "y": f64::from(y) * zoom, "width": page_w * zoom, "height": f64::from(h) * zoom, "scale": scale } })
}

fn b64(v: &Value) -> Result<Vec<u8>> {
    let s = v.get("data").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| other("no image data"))?;
    base64::engine::general_purpose::STANDARD.decode(s).map_err(|e| other(e.to_string()))
}

/// JPEG 가로·세로(SOF 표지에서 읽는다).
pub fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = b[i + 1];
        if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
    }
    None
}

/// 교체 명령을 실제로 보낸 동안만 탭을 `State::freeze_replacing`에 올려 두는 표지. 보내지 않고 끝나거나(양보, 문맥 실패) 값이 돌아오면 내려간다.
/// 이 사이에 뜬 이탈 확인 창만 동결이 일으킨 것이다: 자리를 기다리거나 캡처하는 사이 사용자가 탭을 닫아 뜬 창은 사용자의 것이다.
/// 바깥 동결 제한 시간(`freeze_claimed_within`)이 교체 도중에 끊기면(`!finished`) 억제한 확인 창이 고립되지 않도록 뒤에서 "머물기"로 닫아 준다.
struct ReplaceGuard<'a> {
    inner: &'a Inner,
    id: String,
    session: String,
    active: AtomicBool,
    finished: AtomicBool,
}

impl<'a> ReplaceGuard<'a> {
    fn new(inner: &'a Inner, id: &str, session: &str) -> Self {
        Self { inner, id: id.to_string(), session: session.to_string(), active: AtomicBool::new(false), finished: AtomicBool::new(false) }
    }

    /// 교체 명령을 보내기 직전에 부른다(`page::eval_top_unless`의 `on_send`).
    fn activate(&self) {
        if !self.active.swap(true, Ordering::SeqCst) {
            self.inner.st.lock().unwrap().freeze_replacing.insert(self.id.clone());
        }
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    /// 교체가 취소 없이 정상 경로로 끝났다: `Drop`에서 중복 정리하지 않게 표시하고 표지를 내린다.
    fn finish(&self) {
        self.finished.store(true, Ordering::SeqCst);
        if self.active.swap(false, Ordering::SeqCst) {
            self.inner.st.lock().unwrap().freeze_replacing.remove(&self.id);
        }
    }
}

impl Drop for ReplaceGuard<'_> {
    fn drop(&mut self) {
        if self.active.swap(false, Ordering::SeqCst) {
            let dismiss = !self.finished.load(Ordering::SeqCst) && !self.inner.quitting();
            {
                let mut st = self.inner.st.lock().unwrap();
                st.freeze_replacing.remove(&self.id);
                if dismiss {
                    st.unload_dialogs.remove(&self.session);
                }
            }
            // 바깥 제한 시간이 끊겼을 때 `Page.javascriptDialogOpening`이 아직 코어에 도착하기 전이라도 크로미움에는 이미 대화 상자가 걸려 있을 수 있다.
            // 대화 상자가 없었으면 크로미움의 "No dialog is showing" 오류는 조용히 무시된다.
            if dismiss {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let (cdp, session) = (self.inner.cdp.clone(), self.session.clone());
                    rt.spawn(async move {
                        let _ = cdp.page(&session, "Page.handleJavaScriptDialog", json!({ "accept": false })).await;
                    });
                }
            }
        }
    }
}

impl Inner {
    /// 앱이 끝나는 중인가: 끝내기를 시작했다고 알려 왔거나(`Controller::quit_pending`, Cmd+Q를 받은 순간) 세션을 닫았다(`begin_quit`, 그 2초쯤 뒤).
    /// 그러면 동결은 교체 명령을 보내지 않고 이탈 확인 창에 대신 답하지 않는다(그 창은 끝내기가 사용자에게 보이고 센다).
    pub(crate) fn quitting(&self) -> bool {
        self.quit_pending.load(std::sync::atomic::Ordering::SeqCst) || self.session.is_closed()
    }

    /// 에이전트가 이 탭을 쓰는 중인가(`Controller::mark_busy`, 지금 쉬는 시간으로 센다).
    pub(crate) fn is_busy(&self, id: &str) -> bool {
        self.st.lock().unwrap().busy_at(id, now_ms())
    }

    /// 에이전트가 이 탭을 쓰겠다고 알린 횟수(`mark_busy`를 부를 때마다 늘어난다).
    fn lease_gen(&self, id: &str) -> u64 {
        self.st.lock().unwrap().lease_gen.get(id).copied().unwrap_or(0)
    }

    /// 동결이 비켜야 할 만큼 에이전트가 이 탭을 쓰는 중인가. 보통은 쉬는 시간 안에 썼으면 비킨다(`is_busy`).
    /// 에이전트의 상한을 맞추려는 동결(`Controller::freeze_auto`)은 붙든 탭, 호출이 진행 중인 탭, 상한이 고른 뒤 에이전트가 다시 쓴 탭에만 비킨다.
    /// 그 사이 사용자가 조종권을 쥐어 아무도 보지 않는 탭이 아니게 됐으면 보통의 기준으로 돌아간다.
    pub(crate) fn agent_using(&self, id: &str) -> bool {
        let unattended = self.unattended(id);
        let st = self.st.lock().unwrap();
        let now = now_ms();
        match st.cap_freezes.get(id) {
            Some(picked) if unattended => st.held_at(id, now) || st.lease_gen.get(id).copied().unwrap_or(0) != *picked,
            _ => st.busy_at(id, now),
        }
    }

    /// 동결을 그만둬야 하는가: 에이전트가 쓰는 중이거나, 동결을 시작한 뒤 쓰겠다고 알렸다.
    pub(crate) fn must_yield(&self, id: &str, gen0: u64) -> bool {
        self.agent_using(id) || self.lease_gen(id) != gen0
    }

    /// 이 탭의 모든 프레임(다른 프로세스의 iframe 포함)에서 입력·미디어·이탈 확인 처리기를 확인한다.
    /// 이탈 확인 처리기(beforeunload)는 사용자가 이 탭의 문서에 글을 쳤을 때만 탭을 지킨다(`Guard::typed`, 크롬 메모리 절약의 `kUserEdits`처럼):
    /// 처리기를 늘 걸어 두는 사이트(GitHub, Play Console, 글을 쓸 때만 묻는 웹메일, 분석 도구)를 눌러 보기만 한 탭은 얼린다. 글을 치지 않았는데도 묻는 문서는
    /// 교체 때 뜬 확인 창을 "머물기"로 닫아 지킨다(`replace_with`). 입력 중인 칸은 처리기와 상관없이 지킨다(`Skip::FormInput`).
    /// `capture`: 살아 있는 카메라·마이크·화면 공유 스트림도 찾는다(힙을 훑어 비싸므로 동결마다 처음 한 번만).
    async fn guard_skip(&self, id: &str, capture: bool) -> Result<Option<Skip>> {
        if self.dialog_open(id) {
            return Ok(Some(Skip::Dialog));
        }
        // 끊으면 일이 사라지는 업로드·받는 중인 스트림(네트워크 이벤트로 아는 것이라 값싸게 먼저 본다)
        if self.transfers_busy(id) {
            return Ok(Some(Skip::Transfer));
        }
        if self.popup_pair(id) {
            return Ok(Some(Skip::Popup));
        }
        let session = self.session_of(id)?;
        // 힙을 훑는 확인(캡처·iframe 미디어)은 다른 길로 답을 모를 때만 한다(`heap_scan`). 크롬이 이 탭에서 소리가 난다고 하면 그것으로 재생 중이다
        let scan = if capture {
            let (scan, audible) = self.heap_scan(id).await;
            if audible == Some(true) {
                return Ok(Some(Skip::Media));
            }
            Some(scan)
        } else {
            None
        };
        let (opts, autosave) = self.guard_opts_of(id);
        // 같은 주소에서 한 AJAX 저장이 입력 중인 칸을 저장한 것으로 확인되면 가드가 그 칸을 풀어 준다(`js::GUARD`의 `saves`)
        let saves = self.tab_saves(id);
        let mut g: Guard = quick("guard", page::scan_session_with(&self.cdp, &session, scan.as_ref(), &opts, &saves)).await?;
        // 도구가 늦게 붙은 iframe(`State::child_hooks_late`)은 보수적으로 본다(`late`): 도구가 붙기 전에 사용자가 친 글을 알 수 없다
        let kids: Vec<(String, bool)> = {
            let st = self.st.lock().unwrap();
            st.child_sessions.iter().filter(|(_, t)| t.as_str() == id).map(|(c, _)| (c.clone(), st.child_hooks_late.contains(c))).collect()
        };
        // 사용자가 건드린 다른 프로세스 iframe(그 세션에 처리기가 있으면 그 iframe이 떠나기를 물을 수 있다)
        let mut touched_kids = Vec::new();
        for (k, late) in kids {
            let kid_opts = if late { js::guard_opts_late(&opts) } else { opts.clone() };
            match quick("guard", page::scan_session_with(&self.cdp, &k, scan.as_ref(), &kid_opts, &saves)).await {
                Ok(c) => {
                    g.dirty |= c.dirty;
                    g.media |= c.media;
                    g.paused |= c.paused;
                    g.uncertain |= c.uncertain;
                    g.typed |= c.typed;
                    if c.active {
                        touched_kids.push(k);
                    }
                }
                // 제때 답하지 못한 iframe(무거운 영상 플레이어 등): 그 안에서 재생 중인지 모른다. 사라진 iframe(프로토콜 오류)은 볼 것이 없다
                Err(Error::Timeout(_)) => g.uncertain = true,
                Err(_) => {}
            }
        }
        let uncertain = self.uncertain_verdict(id, capture, &g);
        let skip = if g.media {
            Some(Skip::Media)
        } else if g.app {
            Some(Skip::AppWindow)
        } else if g.dirty {
            Some(Skip::FormInput)
        } else if g.typed && self.leave_listener(&session, g.active && !autosave, &touched_kids).await {
            Some(Skip::BeforeUnload)
        } else if g.paused {
            Some(Skip::PausedMedia)
        } else if uncertain {
            Some(Skip::Uncertain)
        } else {
            None
        };
        if skip.is_some() || !capture {
            return Ok(skip);
        }
        // 첫 확인에서만: 숨겨진 채 스크립트를 한창 돌리는 페이지(내보내기 파일 만들기 등)는 잠시 둔다
        if quick("busy", async { Ok(page::script_busy(&self.cdp, &session).await) }).await? {
            return Ok(Some(Skip::Working));
        }
        Ok(None)
    }

    /// 사용자가 글을 친 탭에서 떠나면 이탈 확인 창이 뜰 수 있는가: 사용자가 건드린 세션(맨 위 문서는 `top`일 때, 다른 프로세스 iframe은 `kids`)의 창에 beforeunload 처리기가 있다.
    /// 문서를 앱이 스스로 저장하는 편집기(`Settings::autosave_apps`)는 처리기가 늘 있어도 저장이 남았을 때만 창이 뜬다: 그 문서(맨 위)의 처리기는 보지 않고(부른 쪽이 `top`을 끈다),
    /// 저장 표시와 입력 중인 칸은 `GUARD`가, 그래도 묻는 창은 교체 때의 대비책이 본다(`replace_with`). 처리기를 확인하지 못하면 없다고 본다(그 대비책이 막는다).
    async fn leave_listener(&self, session: &str, top: bool, kids: &[String]) -> bool {
        let sessions = top.then_some(session).into_iter().chain(kids.iter().map(String::as_str));
        for s in sessions {
            if quick("unload", async { Ok(page::has_unload_listener(&self.cdp, s).await) }).await.unwrap_or(false) {
                return true;
            }
        }
        false
    }

    /// 이 탭의 동결 확인(`GUARD`)에 넘길 인자와, 문서를 앱이 스스로 저장하는 편집기인지(`Settings::autosave_apps`).
    /// 도구가 늦게 붙었지만 그 전에 사용자가 문서를 만졌다면(`hooks_late`에 문서가 적혀 있다) 보수적으로 본다(`late`).
    fn guard_opts_of(&self, id: &str) -> (String, bool) {
        let apps = self.settings().autosave_apps;
        let st = self.st.lock().unwrap();
        let autosave = st.tabs.get(id).is_some_and(|t| policy::autosave_app(&t.url, &apps));
        let late = matches!(st.hooks_late.get(id), Some(Some(_)));
        // 바닥이었다가 풀린 탭은 위치를 되돌릴 수 없는 멈춘 미디어를 시간 제한 없이 지킨다(바닥은 풀리기 전에는 영영 살아 있었다)
        let hold = if st.last_plan.released.contains(id) { crate::tuning::FLOOR_PAUSED_HOLD_MS } else { st.tuning.paused_hold_ms };
        (js::guard_opts_for(hold, autosave, late), autosave)
    }

    /// 가드 한 번(`capture`: 캡처까지 확인했는가)의 결과로 "확인하지 못해서" 막아야 하는가. 소리·캡처를 확인하지 못했으면 한도 시간까지만 막는다.
    /// 세던 시간은 캡처까지 깨끗하게 확인됐을 때만 지운다. 캡처를 보지 않는 확인(캡처하는 사이의 확인 `changed_since`)이 깨끗한 것은 캡처를 확인한 것이 아니다:
    /// 그때 지우면 교체 직전 확인(`replace_with`)이 다시 알 수 없음을 보고 한도를 처음부터 세어, 한도가 지날 때마다 캡처하고 복사본을 지우기를 끝없이 되풀이했다
    /// (구글 시트 탭이 140분 넘게 얼지 않았다). 입력 중이거나 소리가 나는 세션은 힙을 훑지 않으므로(`page::scan_session_with`) 그때도 지우지 않는다.
    pub(crate) fn uncertain_verdict(&self, id: &str, capture: bool, g: &Guard) -> bool {
        let blocks = g.uncertain && self.uncertain_blocks(id);
        if capture && !g.uncertain && !g.media && !g.dirty {
            self.st.lock().unwrap().uncertain.remove(id);
        }
        blocks
    }

    /// 소리·캡처 상태를 확인하지 못한 것이 이 탭을 막는가. 처음 확인하지 못한 시각을 적어 두고, 한도 시간(`Tuning::uncertain_ms`)이 지나면 더는 막지 않는다.
    /// 다만 한도는 캡처가 꺼져 있다는 것을 따로 알 때만 지난다(`capture_known_off`): 힙 훑기가 한도 시간 안에 끝나지 않는 큰 페이지가
    /// `<audio>` 없이 마이크·카메라·화면 트랙만 쥐고 녹음하고 있으면, 한도가 지났다고 얼려 녹음이 끊겼다.
    pub(crate) fn uncertain_blocks(&self, id: &str) -> bool {
        let mut st = self.st.lock().unwrap();
        let limit = st.tuning.uncertain_ms;
        let since = *st.uncertain.entry(id.to_string()).or_insert_with(now_ms);
        !capture_known_off(&st, id) || now_ms().saturating_sub(since) < limit
    }

    /// 이 탭의 모든 세션(다른 프로세스의 iframe 포함)에 살아 있는 카메라·마이크·화면 공유 스트림이나 iframe 안의 붙지 않은 재생 중 미디어가 있는가.
    /// 처음 가드(`guard_skip(.., true)`) 뒤에 시작된 것을 교체 직전에 잡으려고 한 번 더 본다(`replace_with`).
    /// 힙을 훑는 비싼 검사라 다른 가드에는 넣지 않는다. 캡처할 수 없는 프레임과 소리 나게 재생할 수 없는 iframe은
    /// `sense`가 곧바로 거르고, 남은 프레임도 훑는 시간이 한도(`HEAP_BUDGET`)를 넘을 것 같으면 알 수 없는 것으로 보아 막는다(제한 시간 안에 끝나게).
    async fn capture_live(&self, id: &str, session: &str) -> Result<Live> {
        let (scan, audible) = self.heap_scan(id).await;
        if audible == Some(true) {
            return Ok(Live::Yes);
        }
        let mut seen = quick("capture", async { Ok(crate::sense::hidden_live(&self.cdp, session, &scan).await) }).await?;
        if seen == Live::Yes {
            return Ok(seen);
        }
        let kids: Vec<String> =
            self.st.lock().unwrap().child_sessions.iter().filter(|(_, t)| t.as_str() == id).map(|(c, _)| c.clone()).collect();
        for k in kids {
            if let Ok(l) = quick("capture", async { Ok(crate::sense::hidden_live(&self.cdp, &k, &scan).await) }).await {
                seen = seen.max(l);
                if seen == Live::Yes {
                    break;
                }
            }
        }
        Ok(seen)
    }

    /// 이 탭의 숨은 소리·캡처 확인에서 힙을 훑을 것(`sense::Scan`)과, 크롬이 알려 준 이 탭의 소리 상태(모르면 None).
    /// 힙 훑기(`Runtime.queryObjects`)는 크롬 156에서 어떤 페이지의 렌더러를 죽이므로(네이버 지도, `sense::HEAP_SCANS`) 다른 길로 답을 알면 하지 않는다:
    /// - 캡처: 엔진이 모든 탭의 캡처 요청을 알려 주고 이 탭은 요청한 적이 없다(`capture_known_off`): 카메라·마이크·화면 공유 스트림이 있을 수 없다.
    /// - iframe 미디어: 크롬이 이 탭에서 지금 소리가 나지 않는다고 하고(`chrome_audible`), 최근(`tuning::AUDIBLE_QUIET_MS` 안에) 소리를 낸 증거도 없다
    ///   (`bridge::AudibleLog`). 소리를 내던 탭은 재생 중인 플레이어가 조용한 구간을 지나는 중일 수 있어 훑는다. 증거가 없으면(앱을 켠 직후나 읽기가 끊긴 사이처럼
    ///   기록이 없어도) 크롬의 말대로 소리가 나지 않는 탭이다: 끊겨도 잃을 소리가 없고, 훑기는 렌더러를 죽일 수 있다.
    ///   크롬에게 묻지 못했으면(확장이 없거나 답하지 않음) 예전처럼 훑는다.
    /// - 훑기가 렌더러를 죽인 적이 있는 사이트(`State::heap_scans`)는 훑지 않고 알 수 없는 것으로 본다. 사이트는 세션마다(다른 프로세스 iframe은 그 iframe의 것)
    ///   훑을 때 보고, 목록은 훑기마다 보내기 직전에 다시 본다(`sense::query_objects`): 여기서 한 번 읽어 두지 않는다.
    pub(crate) async fn heap_scan(&self, id: &str) -> (crate::sense::Scan, Option<bool>) {
        let audible = self.chrome_audible(id).await;
        let st = self.st.lock().unwrap();
        let iframe_media = audible != Some(false) || st.audible_log.sounded_within(id, now_ms(), crate::tuning::AUDIBLE_QUIET_MS);
        let scan = crate::sense::Scan { capture: !capture_known_off(&st, id), iframe_media, heap: st.heap_scans.clone() };
        (scan, audible)
    }

    /// 이 탭이 지금 라이브 앱인가: 라이브 앱 표시를 지금의 흔적으로 다시 맞춘 뒤 본다(`refresh_live_flags`). 표시는 주기마다만 맞춰지므로, 동결을 시작할 때는
    /// 지켜보는 시간(`Tuning::notify_activity_ms`)이 지나 라이브가 아니던 알림 탭이 캡처하는 사이 새 소식을 받았으면(`State::hidden_activity`) 표시가 아직 꺼져 있다.
    fn live_app_now(&self, id: &str) -> bool {
        self.refresh_live_flags();
        self.st.lock().unwrap().tabs.get(id).is_some_and(|t| t.live_app)
    }

    /// 엔진이 이 탭을 캡처 중이라고 알렸거나(`Tab::capturing`), 방금(`MEDIA_ASK_HOLD_MS` 안에) 캡처를 요청했다.
    fn capturing(&self, id: &str) -> bool {
        let st = self.st.lock().unwrap();
        let asked = st.capture_requests.get(id).is_some_and(|a| now_ms().saturating_sub(a.last) < MEDIA_ASK_HOLD_MS);
        asked || st.tabs.get(id).is_some_and(|t| t.capturing)
    }

    /// 이 탭이 지금까지 카메라·마이크·화면 공유를 요청한 횟수(`MediaAsks::n`).
    pub(crate) fn media_asks(&self, id: &str) -> u64 {
        self.st.lock().unwrap().capture_requests.get(id).map_or(0, |a| a.n)
    }

    /// 요청 횟수가 `n0`이던 때(동결을 시작할 때) 뒤로 이 탭이 캡처를 요청했는가.
    fn media_asked_since(&self, id: &str, n0: u64) -> bool {
        self.media_asks(id) != n0
    }

    /// 이 탭(또는 그 iframe)에 자바스크립트 대화 상자(alert·confirm·이탈 확인 등)가 떠 있는가. 떠 있으면 페이지가 멈춰 있어 평가가 답하지 않는다.
    pub(crate) fn dialog_open(&self, id: &str) -> bool {
        let st = self.st.lock().unwrap();
        st.dialogs.iter().any(|s| st.tab_of_session.get(s).or_else(|| st.child_sessions.get(s)).is_some_and(|t| t == id))
    }

    /// 교체하려 하자 떠나기를 물었던 이 탭의 문서가 아직 그대로이고 사용자가 그 뒤 그 문서를 만지지 않았는가(`State::unload_prompted`): 그러면 다시 캡처하지 않는다.
    /// 다른 문서로 갔거나(로더 id) 사용자가 그 문서를 누르거나 키를 쳤으면(`js::INPUTS`) 잊고 다시 해 본다. 탭에 돌아왔다 가기만 한 것은 세지 않는다:
    /// 크로미움의 이탈 확인 창은 뜨면서 그 탭을 앞으로 가져오므로(헤드리스 크롬에서도 확인), 탭이 보였는지로 가리면 사용자가 그 탭을 떠날 때마다
    /// 다시 캡처하고 창이 떠 탭이 다시 앞으로 왔다. 어느 쪽이든 읽지 못하면 다시 해 본다.
    pub(crate) async fn asked_to_stay(&self, id: &str, session: &str) -> bool {
        let Some((loader, inputs)) = self.st.lock().unwrap().unload_prompted.get(id).cloned() else { return false };
        let same = quick("loader", self.loader_of(session)).await.is_ok_and(|l| l == loader) && self.page_inputs(id, session).await == Some(inputs);
        if !same {
            self.st.lock().unwrap().unload_prompted.remove(id);
        }
        same
    }

    /// 교체가 띄운 이탈 확인 창 때문에 머문 문서를 적어 둔다(`asked_to_stay`). 사용자가 그 문서를 만진 횟수를 읽지 못하면 적지 않는다(다음에 다시 해 본다).
    pub(crate) async fn note_asked_to_stay(&self, id: &str, session: &str, loader: &str) {
        let Some(inputs) = self.page_inputs(id, session).await else { return };
        self.st.lock().unwrap().unload_prompted.insert(id.to_string(), (loader.to_string(), inputs));
    }

    /// 사용자가 이 탭의 문서(맨 위)를 누르거나 키를 친 횟수(`js::INPUTS`). 도구가 없거나 읽지 못하면 None.
    async fn page_inputs(&self, id: &str, session: &str) -> Option<u64> {
        quick("inputs", page::eval_top(&self.cdp, session, id, js::INPUTS)).await.ok()?.as_u64()
    }

    /// 동결이 띄운 이탈 확인 창(검사를 빠져나간 처리기)을 "머물기"로 닫는다. 종료 취소로 오해하지 않도록 먼저 종료 확인 목록에서 뺀다.
    async fn dismiss_own_dialog(&self, session: &str) -> bool {
        let open = {
            let mut st = self.st.lock().unwrap();
            st.unload_dialogs.remove(session);
            st.dialogs.contains(session)
        };
        if open {
            let _ = self.cdp.page(session, "Page.handleJavaScriptDialog", json!({ "accept": false })).await;
        }
        open
    }

    pub(crate) async fn freeze_now(&self, id: &str) -> FreezeOutcome {
        self.freeze_with(id, false).await
    }

    /// `deep`: 앱이 오래 뒤에 있어 보이는 탭도 동결한다. 그때 "사용자가 이 탭으로 왔다"는 판단은 탭이 보이는지 대신 앱이 맨 앞으로 왔는지로 한다.
    pub(crate) async fn freeze_with(&self, id: &str, deep: bool) -> FreezeOutcome {
        // 같은 탭은 한 번에 하나, 탭끼리는 `FREEZE_SLOTS`개까지 함께(한 탭이 오래 걸려도 다른 탭의 동결이 멈추지 않는다)
        let _tab = self.claim_freeze(id).await;
        self.freeze_claimed(id, deep).await
    }

    /// 이미 이 탭을 맡은(`claim_freeze`) 동결.
    pub(crate) async fn freeze_claimed(&self, id: &str, deep: bool) -> FreezeOutcome {
        self.freeze_claimed_within(id, Job { deep, picked: None }, None).await
    }

    /// `freeze_claimed`에 `limit`(있으면)의 제한 시간을 건다. 제한 시간은 동결 자리를 얻은 **뒤부터** 센다: 다른 탭의 동결이 자리를 오래 쥐고 있어서
    /// 기다린 시간이 이 탭의 동결에 준 시간을 깎아 먹으면 멀쩡한 동결이 시작도 못 하고 포기된다.
    pub(crate) async fn freeze_claimed_within(&self, id: &str, job: Job, limit: Option<Duration>) -> FreezeOutcome {
        // 고를 때의 마지막 활성 시각을 적어 둔다: 자리를 기다리는 사이와 교체 직전까지 사용자가 다녀갔는지 본다(`revisited`). 동결 표가 사라질 때 지운다
        if let Some(at) = job.picked {
            self.st.lock().unwrap().picked.insert(id.to_string(), at);
        }
        let timing = job.picked.filter(|_| !self.st.lock().unwrap().cap_freezes.contains_key(id)).map(|_| self.freeze_timing(job.deep));
        let Ok(_slot) = self.freeze_slots.acquire().await else { return FreezeOutcome::Failed("controller stopped".into()) };
        if timing.is_some_and(|t| t != self.freeze_timing(job.deep)) {
            return FreezeOutcome::Skipped(Skip::Working);
        }
        // 이미지 복사본 동결의 마감(자리를 얻은 뒤부터 센다): HTML 복사본 재료 모으기가 이 마감을 넘기거나 저장·교체에 쓸 시간을 먹지 않게 안쪽에 알려 준다
        let end = limit.map(|l| Instant::now() + l);
        let run = self.do_freeze(id, job, end, timing);
        let done = match limit {
            Some(l) => match tokio::time::timeout(l, run).await {
                Ok(r) => r,
                Err(_) => return FreezeOutcome::Failed(format!("gave up after {} s", l.as_secs())),
            },
            None => run.await,
        };
        match done {
            Ok(o) => o,
            Err(e) => FreezeOutcome::Failed(e.to_string()),
        }
    }

    /// 사이트 아이콘 바이트를 받는다: 문서가 알린 아이콘, 없거나 못 받으면 `/favicon.ico`. 쓸 수 있는 그림(`frozen_icon::sniff`)일 때만 돌려준다.
    /// 브라우저가 직접 받아 오므로 페이지의 CSP·CORS에 막히지 않고, 쿠키는 보내지 않는다. 오래 걸리면 포기한다(동결은 그대로 한다).
    async fn fetch_icon(&self, session: &str, frame: &str, page_url: &str, hint: Option<&str>) -> Option<Vec<u8>> {
        let mut urls: Vec<String> = hint.filter(|h| crate::util::is_http(h)).map(String::from).into_iter().collect();
        if let Some(f) = url::Url::parse(page_url).ok().filter(|u| matches!(u.scheme(), "http" | "https")).and_then(|u| u.join("/favicon.ico").ok()) {
            if !urls.iter().any(|u| *u == f.as_str()) {
                urls.push(f.to_string());
            }
        }
        let work = async {
            for u in urls.iter().take(2) {
                if let Ok(Some(b)) = self.load_resource(session, frame, u).await {
                    if crate::frozen_icon::sniff(&b).is_some() {
                        return Some(b);
                    }
                }
            }
            None
        };
        tokio::time::timeout(ICON_TIMEOUT, work).await.ok().flatten()
    }

    /// `Network.loadNetworkResource`로 주소의 본문을 받는다(성공 응답만, `MAX_ICON_BYTES`를 넘으면 버린다).
    async fn load_resource(&self, session: &str, frame: &str, url: &str) -> Result<Option<Vec<u8>>> {
        let r = self
            .cdp
            .page(session, "Network.loadNetworkResource", json!({ "frameId": frame, "url": url, "options": { "disableCache": false, "includeCredentials": false } }))
            .await?;
        let res = &r["resource"];
        let status_ok = res["httpStatusCode"].as_u64().is_none_or(|c| (200..300).contains(&c));
        let (true, true, Some(handle)) = (res["success"].as_bool() == Some(true), status_ok, res["stream"].as_str()) else { return Ok(None) };
        let mut out: Vec<u8> = Vec::new();
        let mut complete = false;
        while out.len() <= crate::frozen_icon::MAX_ICON_BYTES {
            let c = self.cdp.page(session, "IO.read", json!({ "handle": handle, "size": 16384 })).await;
            let Ok(c) = c else { break };
            let data = c["data"].as_str().unwrap_or("");
            if c["base64Encoded"].as_bool() == Some(true) {
                let Ok(b) = base64::engine::general_purpose::STANDARD.decode(data) else { break };
                out.extend_from_slice(&b);
            } else {
                out.extend_from_slice(data.as_bytes());
            }
            if c["eof"].as_bool() == Some(true) {
                complete = true;
                break;
            }
        }
        let _ = self.cdp.page(session, "IO.close", json!({ "handle": handle })).await;
        Ok((complete && out.len() <= crate::frozen_icon::MAX_ICON_BYTES).then_some(out))
    }

    async fn shot(&self, id: &str, session: &str, params: Value) -> Result<Vec<u8>> {
        let r = self.capture_screenshot(id, session, params, SHOT_TIMEOUT).await?;
        b64(&r)
    }

    /// 이 탭에 `Page.captureScreenshot`를 보낸다. 같은 탭의 다른 찍기가 끝나기를 기다렸다가 보낸다(`capture` 모듈 머리말: 겹치면 보기가 망가진다).
    /// 한도 시간(`limit`)은 차례를 기다리는 시간까지 포함한다: 같은 탭의 다른 찍기가 한도에 걸려 버려진 채 차례를 쥐고 있어도(그 명령이 끝날 때까지 놓지 않는다)
    /// 부른 쪽은 `limit` 안에 `Error::Timeout`으로 돌아온다.
    /// 한도에 걸려 돌아와도 차례는 보낸 명령이 실제로 끝날 때까지 쥐고 있다(`capture::screenshot_holding`: 크로미움이 아직 찍는 중에 다른 찍기가 겹치지 않게).
    pub(crate) async fn capture_screenshot(&self, id: &str, session: &str, params: Value, limit: Duration) -> Result<Value> {
        let deadline = Instant::now() + limit;
        let turn = tokio::time::timeout_at(deadline.into(), self.capture_locks.lock(id)).await.map_err(|_| Error::Timeout("capture turn".into()))?;
        // 뷰포트 밖까지 찍는 동안 페이지가 받는 resize를 붙잡는 임대(`quiet`)가 이 탭에 걸려 있으면 찍기 직전에 살아 있게 한다:
        // 렌더러가 2초 넘게 바빠 그사이 임대가 지났으면 다시 건다. 걸지 못하면 보내지 않는다(보내면 보기 크기가 바뀌는 것이 페이지에 그대로 간다)
        if params.get("captureBeyondViewport") == Some(&Value::Bool(true)) {
            self.quiet_leases.keep(id).await?;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Error::Timeout("capture turn".into()));
        }
        crate::capture::screenshot_holding(&self.cdp, turn, session, params, left).await
    }

    /// 덤으로 찍는 화면: 차례를 `deadline`까지만 기다리고, 차례를 얻었을 때 남은 시간이 `need`(이만한 찍기에 드는 시간)보다 많을 때만 보낸다(남은 시간이 한도).
    /// 보내지 않았으면 `Error::Timeout`. 보낸 뒤 한도에 걸리면 `capture_screenshot`처럼 차례는 명령이 끝날 때까지 쥐어 두고 부른 쪽은 바로 돌아온다.
    pub(crate) async fn capture_screenshot_by(&self, id: &str, session: &str, params: Value, deadline: Instant, need: Duration) -> Result<Value> {
        let turn = tokio::time::timeout_at(deadline.into(), self.capture_locks.lock(id)).await.map_err(|_| Error::Timeout("capture turn".into()))?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left <= need {
            return Err(Error::Timeout("Page.captureScreenshot (not sent: too little time left)".into()));
        }
        crate::capture::screenshot_holding(&self.cdp, turn, session, params, left).await
    }

    /// `end`: 이 동결의 제한 시간이 끝나는 때(제한이 없으면 None).
    async fn do_freeze(&self, id: &str, job: Job, end: Option<Instant>, timing: Option<(bool, u64)>) -> Result<FreezeOutcome> {
        let t0 = Instant::now();
        // 아무도 보지 않는 에이전트 탭은 보이는 탭이어도 얼린다(`unattended`): 사용자가 볼 수 있게 됐는지는 `user_may_see`로 본다
        let deep = job.deep || self.unattended(id);
        let auto = job.picked.is_some();
        let s = self.settings();
        let base = self.base().to_string();
        let tab = self.st.lock().unwrap().tabs.get(id).cloned().ok_or_else(|| other("no such tab"))?;
        if let Some(sk) = policy::why_not(&tab, &s, &base, deep) {
            return Ok(FreezeOutcome::Skipped(sk));
        }
        // 차례를 기다리는 사이 사용자가 이 탭에 다녀갔다: 고를 때의 쉰 시간·바닥 판단이 더는 맞지 않는다. 다음 주기가 지금 상태로 다시 고른다
        if self.revisited(id) {
            return Ok(FreezeOutcome::Skipped(Skip::BecameActive));
        }
        // 차례를 기다리는 사이 에이전트가 이 탭을 다시 쓰기 시작했거나(일하는 탭) 양식 전송(POST) 결과를 띄웠다: 고를 때의 판단(`agent_may_freeze`)이 낡았다
        if auto && self.unattended(id) && self.agent_holds(id) {
            return Ok(FreezeOutcome::Skipped(Skip::Busy));
        }
        // 자동 동결은 편집기를 건드리지 않는다(계획을 세운 뒤 편집기 주소로 옮겼거나, 앱을 떠난 동안 보던 탭이다)
        if auto && let Some(sk) = policy::editor_skip(&tab, &s, now_ms(), self.canvas_doc(id)) {
            return Ok(FreezeOutcome::Skipped(sk));
        }
        // 시크릿 창의 탭은 디스크에 아무것도 남기지 않는다
        if self.is_private(id) {
            return Ok(FreezeOutcome::Skipped(Skip::Private));
        }
        let session = self.session_of(id)?;
        // 목록에 없는 편집기: 화면 대부분이 `<canvas>`인 문서는 보던 자리·선택을 앱이 쥔다. 알아낸 것은 이 문서 동안 기억해 계획과 예산 합에서도 뺀다
        if auto && !self.canvas_doc(id) && quick("canvas", page::eval_top(&self.cdp, &session, id, js::CANVAS_APP)).await.ok() == Some(Value::Bool(true)) {
            self.note_canvas_doc(id);
            if let Some(sk) = policy::editor_skip(&tab, &s, now_ms(), true) {
                return Ok(FreezeOutcome::Skipped(sk));
            }
        }
        // 도구가 확인되기 전에 출발한 탭(팝업): 그 사이의 입력을 입력 추적기가 놓쳤을 수 있다(소리는 페이지 밖에서 보므로 놓치지 않는다).
        // 가드보다 먼저 본다: 어차피 얼리지 않을 탭에 비싼 캡처 확인을 하지 않는다.
        // 도구가 끝내 확인되지 않은 탭만 막는다. 도구가 확인된 뒤에는(`Some(문서)`) 사용자가 도구가 붙기 전에 문서를 만졌던 문서만 남고,
        // 그 문서는 아래 가드가 보수적으로 본다(`js::GUARD`의 `late`). 도구가 붙을 때까지 만지지 않은 문서는 표시가 이미 풀렸다(`note_hooks_installed`).
        if matches!(self.st.lock().unwrap().hooks_late.get(id), Some(None)) {
            return Ok(FreezeOutcome::Skipped(Skip::HooksLate));
        }
        // 지난번 교체 때 떠나기를 물은 문서는 사용자가 그 문서를 다시 만지거나 다른 문서로 갈 때까지 다시 캡처하지 않는다(물을 때마다 캡처하고 지우지 않게)
        if self.asked_to_stay(id, &session).await {
            return Ok(FreezeOutcome::Skipped(Skip::BeforeUnload));
        }
        // 이 시각 이후 카메라·마이크·화면 공유를 요청하면 교체하지 않는다(`replace_with`): 힙 훑기는 프레임을 하나씩 보므로, 이미 본 프레임에서 시작된 스트림을 놓친다
        let asks0 = self.media_asks(id);
        if let Some(sk) = self.guard_skip(id, true).await? {
            return Ok(FreezeOutcome::Skipped(sk));
        }
        // 대기열에서 순서를 기다리는 사이 에이전트가 이 탭을 잡았을 수 있다: 캡처를 시작하기 직전에 다시 본다
        if self.agent_using(id) {
            return Ok(FreezeOutcome::Skipped(Skip::Busy));
        }
        // 이 시각 이후 에이전트가 탭을 쓰겠다고 알리면(`mark_busy`) 동결을 그만둔다
        let gen0 = self.lease_gen(id);

        // 지금 상태
        let m = quick("metrics", page::metrics(&self.cdp, &session, id)).await?;
        let came_back = if deep { self.user_may_see(id) } else { m.visible };
        if came_back {
            return Ok(FreezeOutcome::Skipped(Skip::BecameActive));
        }
        // 사용자가 지금 이 탭을 볼 수 있다: 앱이 뒤에 있는 동안(deep) 보이는 탭이고, 그 창이 화면에 보인다(다른 앱 옆이나 다른 모니터).
        // 앱은 가려진 창의 탭도 보이는 것으로 두므로(`disable-backgrounding-occluded-windows`) 크로미움의 보이기 상태만으로는 가릴 수 없어 앱의 창 추적에 묻는다(`window_on_screen`).
        // 그런 탭은 뷰포트 밖까지 찍지 않는다(`tile_params`의 `captureBeyondViewport`, HTML 복사본 재료의 기준 화면): 찍는 동안 보기 크기가 바뀌어
        // 사용자가 보던 화면이 페이지 맨 위와 다른 구간으로 여러 번 깜박였다(실측: 타일마다 한 번). 지금 보이는 화면 그림(오버레이) 하나로 뜨고,
        // 나머지는 회색 빈 구간이라 그쪽으로 스크롤하면 진짜 페이지로 되살아난다(`freeze::post`의 보이는 탭과 같다).
        // 창이 가려졌거나 내려 두었거나 다른 데스크톱에 있으면 찍는 것이 보이지 않으므로 숨은 탭처럼 페이지 전체를 찍는다(HTML 복사본 재료도 모은다)
        let shown = deep && m.visible && self.window_on_screen(id).await;
        // 문서 종류: no-store·모르는 문서도 다른 문서와 똑같이 복사본을 만든다(디스크의 복사본은 모두 암호화돼 있다).
        // 종류는 복사본에 적어 둔다(`Meta::no_store`): 에이전트가 사용자 탭을 보여도 되는지 가를 때 쓴다.
        // 양식 전송(POST)의 결과 문서도 복사본을 만든다. 되살릴 때 저절로 다시 전송하지 않도록 기록 항목을 바꾸지 않고 새 항목으로 이동하고(`replace_with`의 `assign`),
        // 되살릴 때는 이 항목으로 돌아가 크롬의 "양식 다시 제출 확인"에 맡긴다(`revive`).
        let (kind, loader) = quick("doc kind", self.doc_kind(id, &session)).await?;
        let post = kind == DocKind::Post;
        // POST 결과는 새 항목으로 이동해 얼리는데(`location.assign`) 그 이동은 이 문서 뒤의 앞으로 가기 항목을 잘라 낸다. 뒤에 항목이 있거나 알 수 없으면 얼리지 않는다
        // (보통 문서는 항목을 바꾸는 `location.replace`라서 앞으로 가기 항목이 그대로다).
        if post && self.has_forward_entries(&session).await != Some(false) {
            return Ok(FreezeOutcome::Skipped(Skip::PostResult));
        }
        // 사용자가 지금 보고 있는(`shown`) POST 결과는 얼리지 않는다. 그런 탭의 복사본은 지금 화면 그림 하나라 나머지가 회색 빈 구간인데,
        // 빈 구간으로 스크롤해 되살리는 길이 POST 결과에는 없다: 되살릴 때 주소를 GET으로 열고, 사이트가 GET을 거절하면 복사본으로 돌아온다(`revive`).
        // 그 복사본에서는 스크롤해도 되살아나지 않아 화면 밖의 내용을 영영 읽을 수 없다. 페이지 전체를 찍으면 보던 화면이 깜박이므로
        // 살아 있는 페이지를 그대로 둔다. 창이 가려지거나 앱이 맨 앞에 없는 동안 숨은 탭이 되면 보통처럼 페이지 전체를 찍어 얼린다.
        // 이유는 "사용자가 보고 있다"이므로 잠깐의 이유(`BecameActive`)로 돌려준다: `PostResult`는 실패 대기 시간이 쌓여, 창을 가린 뒤에도 몇 분 동안 얼리지 않았다
        if post && shown {
            return Ok(FreezeOutcome::Skipped(Skip::BecameActive));
        }
        // 되살릴 때 돌려 놓을 상태(history.state, 안쪽 스크롤, 멈춘 동영상). 읽지 못하면 자동 동결은 그만둔다: 빈 상태로 얼리면
        // 되살렸을 때 안쪽 스크롤이 맨 위로 돌아간다. 실패로 남겨 점점 길게 쉬었다가 다시 해 본다. 사용자가 직접 재우면 빈 상태로라도 얼린다
        let fid = match self.capture_fidelity(&session, id).await {
            Some(f) => f,
            None if auto => return Ok(FreezeOutcome::Failed("could not read the state to restore on revive".into())),
            None => Fidelity::default(),
        };
        // 이미지 픽셀/CSS 픽셀 = min(tile_scale, 화면 배율): 레티나는 선명하게, 배율 1 화면은 쓸데없이 키우지 않는다
        let scale = s.tile_scale.min(m.dpr) / m.dpr;

        // 전체 페이지 타일. 뷰포트 밖까지 찍는 동안 페이지가 `resize`를 받지 않게 한다(`quiet`): 보이는 탭은 뷰포트만 찍는다
        let quiet = if shown { None } else { Some(quiet::Quiet::arm(&self.cdp, &self.quiet_leases, &self.capture_locks, &session, id).await) };
        // 한 판의 찍기(페이지 크기, 글·링크 자리, 붙박이 조각, 타일)는 한순간의 페이지여야 한다. 판의 앞뒤로 배치(`LAYOUT`)를 견주어 그사이 바뀌었으면
        // (늦게 뜬 알림 띠가 내용을 밀었다) 처음부터 한 번 다시 찍는다. 타일만 다시 찍으면 글·링크 자리와 페이지 높이가 앞 판의 것이라 누르는 자리와 글 선택이
        // 그림과 어긋나고 아래가 잘린다. 다시 찍은 판에서도 바뀌면 이번에는 얼리지 않는다(잠깐의 이유: 다음 주기에 다시 한다).
        let max_h = if post { s.max_page_h.max(POST_MAX_H) } else { s.max_page_h };
        let mut retried = false;
        let (lm, page_w, full_h, page_h, zoom, mut files, tiles, mut ex, mut mask) = loop {
            let before = if shown { Value::Null } else { self.layout(&session, id, true, max_h).await };
            let lm = quick("layout", self.cdp.page(&session, "Page.getLayoutMetrics", json!({}))).await?;
            let Some((page_w, full_h, page_h)) = capture_size(&lm, max_h, post) else {
                return Ok(FreezeOutcome::Skipped(if post { Skip::PostResult } else { Skip::Working }));
            };
            let zoom = page_zoom(&lm);
            let mut files: Vec<(String, Vec<u8>)> = Vec::new();
            let mut tiles: Vec<Tile> = Vec::new();
            let (ex, mut mask) = match self.capture_planes(id, &session, &m, &fid.panes, page_h, !shown && i64::from(full_h) > m.vh, deep, zoom, scale, &mut files).await? {
                Ok(capture) => capture,
                Err(skip) => return Ok(FreezeOutcome::Skipped(skip)),
            };
            if shown {
                tiles.push(Tile { y: 0, h: page_h, ok: false });
                break (lm, page_w, full_h, page_h, zoom, files, tiles, ex, mask);
            }
            let mut y = 0;
            while y < page_h {
                let h = s.tile_h.min(page_h - y);
                let params = tile_params(zoom, page_w, y, h, scale);
                if self.must_yield(id, gen0) {
                    return Ok(FreezeOutcome::Skipped(Skip::Busy));
                }
                // 찍는 사이 사용자가 이 탭으로 왔다: 더 찍으면 보기 크기가 바뀌는 것이 사용자에게 보인다. 어차피 교체하지 않으므로(`changed_since`) 여기서 그만둔다
                if self.came_into_view(id, deep) {
                    return Ok(FreezeOutcome::Skipped(Skip::BecameActive));
                }
                match self.shot(id, &session, params).await {
                    Ok(bytes) => {
                        files.push((format!("t{}", tiles.len()), bytes));
                        tiles.push(Tile { y, h, ok: true });
                    }
                    // 페이지가 받는 resize를 붙잡지 못해 찍지 않았다(렌더러가 한도 넘게 바쁘다): 이번에는 얼리지 않는다
                    Err(e) if quiet::lost(&e) => return Ok(FreezeOutcome::Skipped(Skip::Working)),
                    Err(_) if post => return Ok(FreezeOutcome::Skipped(Skip::PostResult)),
                    Err(_) => tiles.push(Tile { y, h, ok: false }),
                }
                y += h;
            }
            if same_layout(&before, &self.layout(&session, id, false, max_h).await) {
                break (lm, page_w, full_h, page_h, zoom, files, tiles, ex, mask);
            }
            if let Some(guard) = &mut mask { guard.restore().await?; }
            if retried {
                return Ok(FreezeOutcome::Skipped(Skip::Working));
            }
            retried = true;
        };
        let zoom_step = copy_zoom_step(&lm);
        let separated = !ex.layers.pins.is_empty();
        if !shown && !tiles.iter().any(|t| t.ok) {
            return Err(other("no tile captured"));
        }
        // 마지막 활성 화면(아래 `live`)과 견줄 뷰포트 가장자리: 찍은 판과 같은 때의 것이다
        let edges = if shown { Value::Null } else { self.edges(&session, id).await };

        // The document-space viewport must not reintroduce chrome removed from the tiles.
        let clean_view = if separated {
            let Some(j) = self.view_shot(id, &session, &m).await? else { return Ok(FreezeOutcome::Skipped(Skip::Scrolled)); };
            let (w,h) = jpeg_size(&j).ok_or_else(|| other("invalid masked viewport"))?;
            Some((j,w,h))
        } else { None };
        if let Some(guard) = &mut mask { guard.restore().await?; }
        // 눌러 볼 수 있는 것들(단추·입력칸·링크): 복사본 위의 눌림이 어느 것이었는지 가리고 되살린 페이지에서 같은 것을 찾으려고 적어 둔다.
        // 스크립트가 맡은 링크는 복사본에서 앵커로 두지 않는다(눌림을 되살린 페이지의 같은 링크에 넘긴다). 읽지 못하면 비워 둔다(동결은 그대로 한다)
        let ctl = self.capture_controls(&session, id, page_h).await;
        crate::controls::mark_links(&mut ex.layers.links, &ctl);
        ex.layers.controls = ctl;
        // 동결 화면의 탭 아이콘으로 쓸 사이트 아이콘 바이트: 복사본과 함께 저장소에 암호화돼 남는다. 못 받으면 지구본을 쓴다.
        if let Some(icon) = self.fetch_icon(&session, id, &m.href, ex.favicon.as_deref()).await {
            files.push((crate::store::ICON_FILE.to_string(), icon));
        }

        // 마지막 활성 화면(오버레이): 같은 문서(로더 id)이고 주소·스크롤·너비가 지금과 같을 때만. 없으면 지금 화면을 찍는다.
        // 같은 주소로 새로 불러온 문서에 옛 그림을 쓰면 옛 내용이 지금 문서의 링크 자리 위에 덮인다.
        // 보이는 탭은 언제나 지금 화면을 찍는다: 복사본으로 바뀌는 순간 사용자가 보던 화면과 같아야 바뀌는 것이 보이지 않는다
        let live = clean_view.or_else(|| {
            let st = self.st.lock().unwrap();
            st.shots
                .get(id)
                .filter(|_| !shown && fid.inner.is_none() && fid.panes.is_empty())
                .filter(|l| l.loader == loader && l.url == m.href && l.x == m.x && l.y == m.y && l.vw == m.vw)
                // 그 뒤 뷰포트 가장자리의 배치가 바뀌었으면 그 그림은 지금 찍은 타일과 가장자리에서 어긋난다: 지금 화면을 찍는다
                .filter(|l| same_edges(&l.edges, &edges))
                .map(|l| (l.jpeg.clone(), l.w, l.h))
        });
        let overlay = match live {
            Some((j, w, h)) => Some((j, w, h)),
            // 보이는 탭의 이 그림은 저장 위치(`m`)에 놓이고 그 위에 먼저 적어 둔 링크·입력칸 자리가 얹힌다. 그사이(아이콘을 기다리는 동안 등) 페이지가
            // 스크롤됐으면 그림과 누를 자리가 어긋난 복사본이 된다: 이번에는 얼리지 않고 다음 주기에 다시 한다(페이지 전체를 찍는 길로 돌아가지 않는다: 깜박인다)
            None => match self.view_shot(id, &session, &m).await? {
                Some(j) => jpeg_size(&j).map(|(w, h)| (j, w, h)),
                None => return Ok(FreezeOutcome::Skipped(Skip::Scrolled)),
            },
        };
        match &overlay {
            Some((j, _, _)) => files.push(("ov".into(), j.clone())),
            // 보이는 탭의 복사본은 이 그림 하나다
            None if shown => return Err(other("no viewport captured")),
            None => {}
        }

        // HTML 복사본의 재료(`hybrid`): 이미지 복사본을 다 찍은 뒤, 탭이 아직 살아 있는 동안 모은다. 검증은 동결이 끝난 뒤 뒤에서 한다.
        // 못 만들거나 건너뛰어도 동결은 그대로 하고, 대기열이 차 있거나 메모리가 모자라면 시작하지 않는다.
        // 이 모으기는 하나의 마감(`CAPTURE_DEADLINE`) 아래에서 돌고, 이미지 복사본 동결의 제한 시간이 있으면 저장·교체에 쓸 시간(`FREEZE_RESERVE`)을 남기고 그 안에서만 돈다.
        // 시간이 모자라면 시작하지 않고 판정만 남긴다(이미지 복사본의 동결은 늦어지지도 실패하지도 않는다).
        // 보이는 탭(`shown`)은 재료를 모으지 않는다: 재료의 기준 화면도 뷰포트 밖까지 찍어 보기 크기를 바꾼다. 판정만 남긴다
        let hybrid = if s.hybrid_copy && shown {
            let env = crate::hybrid::Env { vw: m.vw, vh: m.vh, dpr: m.dpr, zoom: 1.0, page_zoom: zoom, dark: false, scroll_x: m.x, scroll_y: m.y };
            Some(crate::hybrid::capture_skipped(env, "capture_on_screen"))
        } else if s.hybrid_copy && self.hybrid.has_room() && !self.hybrid_pressure() {
            let room = end.map(|e| e.saturating_duration_since(Instant::now()).saturating_sub(crate::hybrid::FREEZE_RESERVE));
            let closed = ex.closed_shadow || self.closed_hosts_have_children(&session, &ex.closed_hosts).await;
            match room {
                Some(r) if r < Duration::from_millis(300) => {
                    let env = crate::hybrid::Env { vw: m.vw, vh: m.vh, dpr: m.dpr, zoom: 1.0, page_zoom: zoom, dark: false, scroll_x: m.x, scroll_y: m.y };
                    Some(crate::hybrid::capture_skipped(env, "capture_no_time"))
                }
                // 닫힌 그림자 루트 안에 그려진 것이 있거나 그런 루트의 주인에게 바깥 자식이 있으면 HTML 복사본은 그 내용을 잃고 숨은 바깥 자식을 보인다
                // (`layers::Extracted::closed_shadow`, `closed_hosts`)
                _ if closed => {
                    let env = crate::hybrid::Env { vw: m.vw, vh: m.vh, dpr: m.dpr, zoom: 1.0, page_zoom: zoom, dark: false, scroll_x: m.x, scroll_y: m.y };
                    Some(crate::hybrid::capture_skipped(env, "closed_shadow"))
                }
                _ => self.hybrid_capture(id, &session, &m, full_h, gen0, deep, s.hybrid_fetch_resources, room.unwrap_or(crate::hybrid::CAPTURE_DEADLINE)).await,
            }
        } else {
            None
        };
        if let Some(q) = quiet {
            q.release().await;
        }

        // 캡처하는 사이 바뀐 것이 없는지 전체 조건을 다시 본다(같은 주소로 새로 불러와 no-store 문서가 됐을 수도 있다: 로더 id로 본다)
        if let Some(sk) = self.changed_since(id, &session, &m, &loader, gen0, deep).await? {
            return Ok(FreezeOutcome::Skipped(sk));
        }

        if !self.panes_unchanged(&session, id, &fid).await {
            return Ok(FreezeOutcome::Skipped(Skip::Scrolled));
        }
        let copy = new_id();
        let text_json = serde_json::to_vec(&ex.text)?.len() + serde_json::to_vec(&ex.layers)?.len();
        let bytes = files.iter().map(|(_, b)| b.len() as u64).sum::<u64>() + text_json as u64;
        let meta = Meta {
            id: copy.clone(), target_id: id.to_string(), url: m.href.clone(), title: tab.title.clone(),
            favicon: ex.favicon.clone().unwrap_or_default(), ts: now_ms(), scroll_x: m.x, scroll_y: m.y, vw: m.vw, vh: m.vh,
            dpr: m.dpr, page_w: page_w as u32, page_h, full_h, tiles: tiles.clone(),
            overlay: overlay.as_ref().map(|(_, w, h)| Overlay { w: *w, h: *h }), bytes, fid, no_store: kind != DocKind::Plain, post, retired: None, hybrid: None,
            zoom: zoom_step,
        };
        let (nlinks, ntexts) = (ex.layers.links.len(), ex.layers.texts.len());
        let n_tiles = tiles.len();
        let has_overlay = meta.overlay.is_some();
        self.store.save(meta, &ex.layers, &ex.text, &files)?;

        // 저장하는 사이에 또 바뀌었을 수 있다
        if let Some(sk) = self.changed_since(id, &session, &m, &loader, gen0, deep).await? {
            self.store.delete(&copy);
            return Ok(FreezeOutcome::Skipped(sk));
        }
        let delay = self.freeze_delay_ms.load(std::sync::atomic::Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }

        // 확대해서 보던 페이지(110% …)의 복사본은 그 확대 단계의 호스트에 연다(`frozen_url::zoom_base`): 그 호스트의 배율이 살아 있던 탭과 같아
        // 복사본이 같은 CSS 뷰포트·devicePixelRatio로 그려지고, 사이트의 배율도 다른 단계의 복사본도 건드리지 않는다. 100%도 한 단계다(`frozen-z100`):
        // 크롬 기본 배율을 바꿔 둔 사용자도 100%로 보던 페이지는 100%로 그려진다
        let target = frozen_url::build(&frozen_url::zoom_base(&base, zoom_step), &copy, &m.href);
        // 보이는 탭이면 복사본 문서의 첫 그림부터 교체 직전의 화면을 보인다(오버레이와 같은 그림, `frozen_page::plan`과 같은 크기)
        let img = overlay.filter(|_| shown).map(|(j, w, h)| (j, m.vw as f64, (f64::from(h) * m.vw as f64 / f64::from(w.max(1))).round()));
        let swap = Swap { x: m.x, y: m.y, img };
        if let Err(e) = self.replace_checked(id, &session, &m.href, &target, gen0, asks0, deep, post, Some(swap), timing).await {
            self.store.delete(&copy);
            if matches!(e, Ok(FreezeOutcome::Skipped(Skip::BeforeUnload))) {
                self.note_asked_to_stay(id, &session, &loader).await;
            }
            return e;
        }
        {
            let mut st = self.st.lock().unwrap();
            st.frozen.insert(id.to_string(), FrozenRt { copy: copy.clone(), home: None, lazy: false, orig: None, mem: None, resume: None, seen: None });
            st.shots.remove(id);
            st.probes.remove(id);
            st.skip.remove(id);
        }
        let ms = t0.elapsed().as_millis() as u64;
        // 동결이 끝났다: 재료를 검증기 대기열에 넘긴다(기다리지 않는다)
        if let Some(p) = hybrid {
            self.hybrid.enqueue(copy.clone(), p);
        }
        Ok(FreezeOutcome::Frozen {
            copy, bytes, tiles: n_tiles, links: nlinks, texts: ntexts, overlay: has_overlay,
            ms, replaced: true, placeholder: false,
        })
    }

    /// 지금 기록 항목 뒤에 앞으로 갈 항목이 있는가(`Page.getNavigationHistory`). 알 수 없으면 None.
    async fn has_forward_entries(&self, session: &str) -> Option<bool> {
        let h = quick("history", self.cdp.page(session, "Page.getNavigationHistory", json!({}))).await.ok()?;
        let i = h.get("currentIndex")?.as_u64()? as usize;
        Some(h.get("entries")?.as_array()?.len() > i + 1)
    }

    /// 눌러 볼 수 있는 것들을 읽는다(`controls::CAPTURE_CONTROLS`). 읽지 못하면 비워 둔다.
    async fn capture_controls(&self, session: &str, id: &str, max_h: u32) -> Vec<crate::controls::Control> {
        match quick("controls", page::call_top(&self.cdp, session, id, crate::controls::CAPTURE_CONTROLS, &[json!(max_h)])).await {
            Ok(v) => serde_json::from_value(v).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// 되살릴 때 돌려 놓을 페이지 상태를 읽는다. 읽지 못하면(답이 없거나 늦거나 모양이 다르다) None.
    async fn capture_fidelity(&self, session: &str, id: &str) -> Option<Fidelity> {
        serde_json::from_value(quick("fidelity", page::eval_top(&self.cdp, session, id, js::CAPTURE_FIDELITY)).await.ok()?).ok()
    }

    // A fixed sidebar may scroll without changing any outer metric or the document layout.
    async fn panes_unchanged(&self, session: &str, id: &str, captured: &Fidelity) -> bool {
        if captured.inner.is_none() && captured.panes.is_empty() {
            return true;
        }
        let Some(now) = self.capture_fidelity(session, id).await else { return false };
        now.inner == captured.inner && captured.panes.iter().all(|p| {
            now.panes.iter().any(|q| p.sel == q.sel && (p.x, p.y, p.rect) == (q.x, q.y, q.rect))
        })
    }

    /// 고를 때 본 마지막 활성 시각(`Job::picked`)과 지금이 다르다: 자동 동결이 차례를 기다리는 사이 사용자가 이 탭에 왔다 갔다(`Tabs::activate`·`hide`가 바꾼다).
    pub(crate) fn revisited(&self, id: &str) -> bool {
        let st = self.st.lock().unwrap();
        st.picked.get(id).is_some_and(|at| st.tabs.get(id).is_none_or(|t| t.last_active != *at))
    }

    /// 이 탭의 지금 문서가 화면 대부분이 `<canvas>`인 편집기로 드러났는가(`note_canvas_doc`).
    pub(crate) fn canvas_doc(&self, id: &str) -> bool {
        let st = self.st.lock().unwrap();
        st.canvas_docs.get(id).is_some_and(|l| st.cur_loader.get(id) == Some(l))
    }

    /// 이 탭의 지금 문서를 화면 대부분이 `<canvas>`인 편집기로 적어 둔다(문서가 바뀌면 다시 본다).
    fn note_canvas_doc(&self, id: &str) {
        let mut st = self.st.lock().unwrap();
        if let Some(l) = st.cur_loader.get(id).cloned() {
            crate::trace::log(format!("freeze {id}: the page is a canvas editor; not frozen automatically"));
            st.canvas_docs.insert(id.to_string(), l);
        }
    }

    /// 교체 직전 조건(숨김·같은 주소·입력 없음)을 페이지 안에서 확인하며 한 번에 `to`로 바꾸고(기록 항목이 교체된다), 탭이 동결 화면이 될 때까지 기다린다.
    /// 에이전트가 탭을 잡았는지는 교체 명령을 보내기 직전에 마지막으로 본다(그 사이에 `await`가 없다).
    /// `deep`이면 보이는 탭을 바꾸므로 페이지 안의 "숨겨졌는가" 확인을 빼고, 대신 앱이 맨 앞으로 왔으면 보내지 않는다.
    /// 바꾸지 않았으면 호출자가 그대로 돌려줄 결과(`Err`)를 준다.
    /// `assign`이면 기록 항목을 바꾸지 않고 새 항목으로 이동한다(양식 전송(POST)의 결과 문서).
    /// `asks0`: 동결을 시작할 때 이 탭의 캡처 요청 횟수(`media_asks`). 그 뒤 요청했으면 교체하지 않는다.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn replace_with(
        &self, id: &str, session: &str, href: &str, to: &str, gen0: u64, asks0: u64, deep: bool, assign: bool,
    ) -> std::result::Result<(), Result<FreezeOutcome>> {
        self.replace_with_swap(id, session, href, to, gen0, asks0, deep, assign, None).await
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn replace_with_swap(
        &self, id: &str, session: &str, href: &str, to: &str, gen0: u64, asks0: u64, deep: bool, assign: bool, swap: Option<Swap>,
    ) -> std::result::Result<(), Result<FreezeOutcome>> {
        self.replace_checked(id, session, href, to, gen0, asks0, deep, assign, swap, None).await
    }

    // A changed timer invalidates the pending plan, not the next budget or agent-cap decision.
    fn freeze_timing(&self, deep: bool) -> (bool, u64) {
        let s = self.settings();
        (deep, if deep { s.deep_freeze_ms } else { s.freeze_after_ms })
    }

    fn plan_skip(&self, id: &str, timing: Option<(bool, u64)>) -> Option<Skip> {
        if self.st.lock().unwrap().tabs.get(id).is_some_and(|t| t.pinned) {
            return Some(Skip::Pinned);
        }
        timing.filter(|t| *t != self.freeze_timing(t.0)).map(|_| Skip::Working)
    }

    #[allow(clippy::too_many_arguments)]
    async fn replace_checked(
        &self, id: &str, session: &str, href: &str, to: &str, gen0: u64, asks0: u64, deep: bool, assign: bool, swap: Option<Swap>, timing: Option<(bool, u64)>,
    ) -> std::result::Result<(), Result<FreezeOutcome>> {
        // 이 이동은 웹 문서 안에서 시작되므로, 앱의 `tabripple://` 요청 검사가 알아보도록 기다리는 이동으로 적어 둔다(`frozen_url::expect_navigation`).
        // 모든 동결(보통·예산·앱을 떠난 동안의 deep·no-store 자리표시)이 이 함수를 거친다
        frozen_url::expect_navigation(self.base(), to);
        // 동결을 시작한 뒤(캡처·저장·대기 중)에 getUserMedia가 풀려 쓰이기 시작한 스트림은 페이지 안의 마지막 확인(`<audio>`·`<video>`만 본다)이 놓친다: 교체 직전에 한 번 더 본다
        match self.capture_live(id, session).await {
            // 캡처까지 깨끗하게 확인됐다: 확인하지 못한 채 세던 시간을 지운다(`guard_skip`과 같다)
            Ok(Live::No) => {
                self.st.lock().unwrap().uncertain.remove(id);
            }
            Ok(Live::Yes) => return Err(Ok(FreezeOutcome::Skipped(Skip::Media))),
            // 확인하지 못했다: 처음 확인하지 못한 때부터 한도 시간까지만 얼리지 않는다(`guard_skip`과 같은 시간을 센다: 앞선 확인이 한도를 넘겨 통과시켰으면 여기서도 통과한다)
            Ok(Live::Unknown) => {
                if self.uncertain_blocks(id) {
                    return Err(Ok(FreezeOutcome::Skipped(Skip::Uncertain)));
                }
            }
            Err(e) => return Err(Err(e)),
        }
        // 교체를 보내기 직전에도 업로드·받는 중인 스트림이 시작되지 않았는지 본다(값싼 확인이다)
        if self.transfers_busy(id) {
            return Err(Ok(FreezeOutcome::Skipped(Skip::Transfer)));
        }
        if self.popup_pair(id) {
            return Err(Ok(FreezeOutcome::Skipped(Skip::Popup)));
        }
        // 교체를 보내기 직전의 마지막 확인: "재우지 않기"를 켠 탭은 여기서도 둔다
        if let Some(sk) = self.kept_skip(id) {
            return Err(Ok(FreezeOutcome::Skipped(sk)));
        }
        // 동결을 시작한 뒤 카메라·마이크·화면 공유를 요청했다(`Controller::note_capture_request`): 저장된 허용이 있으면 스트림이 곧바로 시작되는데,
        // 위의 마지막 확인은 프레임을 하나씩 보므로 이미 본 프레임에서 그 뒤에 시작된 스트림을 놓친다. 얼리지 않는다
        if self.media_asked_since(id, asks0) {
            return Err(Ok(FreezeOutcome::Skipped(Skip::Media)));
        }
        // 동결을 시작한 뒤 엔진이 캡처 중이라고 알렸거나 방금 캡처를 요청했다(`Controller::set_capturing`): 힙 훑기가 무엇을 봤든 얼리지 않는다
        if self.capturing(id) {
            return Err(Ok(FreezeOutcome::Skipped(Skip::Capturing)));
        }
        // 캡처하는 사이 숨겨진 채 다시 일하기 시작했다(알림을 허용한 탭이 새 소식을 묻거나 받았다, 라이브 신호를 보였다): 라이브 앱이면 얼리지 않는다
        if self.live_app_now(id) {
            return Err(Ok(FreezeOutcome::Skipped(Skip::LiveApp)));
        }
        let (opts, _) = self.guard_opts_of(id);
        let script = if deep { js::replace_script_even_if_visible(href, to, &opts, assign) } else { js::replace_script(href, to, &opts, assign) };
        let armed = match &swap {
            Some(sw) => self.arm_swap(session, to, sw).await,
            None => None,
        };
        let script = match swap {
            Some(sw) => format!("(Math.round(scrollX)!=={} || Math.round(scrollY)!=={} ? 'scrolled' : {script})", sw.x, sw.y),
            None => script,
        };
        let r = self.send_replace(id, session, &script, gen0, asks0, deep, timing).await;
        // 새 문서 스크립트는 이 교체의 문서에서만 돈다(주소와 시한을 본다): 교체가 끝났거나 보내지 않았으면 거둔다.
        // 거두기는 기다리지 않는다(되든 말든 결과에 넣지 않는다): 이 답을 동결의 제한 시간 안에서 기다리면 답이 늦을 때 이미 교체를 마친 동결이
        // 시간 초과로 보고되고 HTML 복사본 재료도 버려졌다. 거두지 못해도 스크립트는 주소와 시한(`SWAP_TTL_MS`)을 보고 다른 문서에서는 아무것도 하지 않는다
        if let Some(ident) = armed {
            let (cdp, session) = (self.cdp.clone(), session.to_string());
            tokio::spawn(async move {
                let _ = cdp.page(&session, "Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": ident })).await;
            });
        }
        r
    }

    /// 새 복사본 문서에 걸 스크립트(`js::SWAP_IN`)를 건다. 걸지 못하면 None(예전처럼 그려진다).
    async fn arm_swap(&self, session: &str, to: &str, sw: &Swap) -> Option<String> {
        let page = to.split('?').next().unwrap_or(to);
        let img = sw.img.as_ref().map(|(j, w, h)| (j.as_slice(), *w, *h));
        let src = js::swap_in_script(page, sw.x, sw.y, now_ms() + SWAP_TTL_MS, img);
        let r = quick("swap script", self.cdp.page(session, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": src, "worldName": js::WORLD }))).await;
        r.ok()?.get("identifier").and_then(Value::as_str).map(str::to_string)
    }

    /// 교체 명령을 보내고 탭이 동결 화면이 될 때까지 기다린다(`replace_with_swap`).
    #[allow(clippy::too_many_arguments)]
    async fn send_replace(
        &self, id: &str, session: &str, script: &str, gen0: u64, asks0: u64, deep: bool, timing: Option<(bool, u64)>,
    ) -> std::result::Result<(), Result<FreezeOutcome>> {
        // 위의 확인과 교체 명령 사이에는 실행 문맥을 기다리는 `await`가 있다: 그 사이 사용자가 "재우지 않기"(탭·사이트)를 켰을 수 있어, 명령을 보내기 직전(`give_up`)에 한 번 더 본다.
        // 앱이 끝나기 시작했으면 보내지 않는다(그 뒤의 확인 창은 모두 끝내기의 것이다).
        // 업로드·받는 중인 스트림도 여기서 다시 본다: 앞선 확인(`replace_with_swap`) 뒤에 새 문서 스크립트를 거는 답(`arm_swap`)과 실행 문맥을 기다리는 사이 시작될 수 있고,
        // 교체하면 그 전송이 끊긴다
        // 자동 동결을 고른 뒤 사용자가 다녀간 탭(`revisited`)도 여기서 마지막으로 본다: 페이지 안의 확인은 지금 숨겨져 있는지만 본다
        let give_up = || {
            self.must_yield(id, gen0)
                || (deep && self.user_may_see(id))
                || self.revisited(id)
                || self.plan_skip(id, timing).is_some()
                || self.kept_skip(id).is_some()
                || self.media_asked_since(id, asks0)
                || self.capturing(id)
                || self.live_app_now(id)
                || self.transfers_busy(id)
                || self.quitting()
                // 이미 떠 있는 대화 상자는 사용자의 것이다: 그 위에 교체를 보내지 않고 닫지도 않는다
                || self.dialog_open(id)
        };
        let replacing = ReplaceGuard::new(self, id, session);
        let eval = page::eval_top_unless(&self.cdp, session, id, script, give_up, || replacing.activate());
        let code = match tokio::time::timeout(EVAL_TIMEOUT, eval).await {
            Ok(Ok(Some(v))) => v.as_str().unwrap_or("replace-failed").to_string(),
            // 보내지 않았다: 재우지 않기를 켠 것이면 그 이유로, 아니면 에이전트가 잡았거나 앱이 맨 앞으로 온 것이다
            Ok(Ok(None)) => {
                replacing.finish();
                let sk = self
                    .kept_skip(id)
                    .or_else(|| self.plan_skip(id, timing))
                    .or_else(|| self.revisited(id).then_some(Skip::BecameActive))
                    .or_else(|| self.media_asked_since(id, asks0).then_some(Skip::Media))
                    .or_else(|| self.capturing(id).then_some(Skip::Capturing))
                    .or_else(|| self.live_app_now(id).then_some(Skip::LiveApp))
                    .or_else(|| self.transfers_busy(id).then_some(Skip::Transfer))
                    .or_else(|| self.dialog_open(id).then_some(Skip::Dialog))
                    .unwrap_or(Skip::Busy);
                return Err(Ok(FreezeOutcome::Skipped(sk)));
            }
            Ok(Err(e)) => {
                replacing.finish();
                return Err(Err(e));
            }
            // 답이 없다: 검사를 빠져나간 이탈 확인 처리기가 창을 띄워 페이지가 멈췄을 수 있다. 그 창이면 "머물기"로 닫아 탭을 그대로 둔다.
            // 앱이 끝나는 중이면 닫지 않는다: 그 창은 끝내기가 사용자에게 보이고 센다.
            // 교체 명령을 보낸 적이 없으면(문맥을 만드는 사이 멈췄다) 그 창은 동결이 일으킨 것이 아니므로 닫지 않는다
            Err(_) => {
                let dismissed = replacing.is_active() && !self.quitting() && self.dismiss_own_dialog(session).await;
                replacing.finish();
                if dismissed {
                    crate::trace::log(format!("freeze {id}: the replace raised a leave-site prompt; stayed"));
                    return Err(Ok(FreezeOutcome::Skipped(Skip::BeforeUnload)));
                }
                return Err(Err(Error::Timeout("replace".into())));
            }
        };
        if code != "ok" {
            replacing.finish();
            let sk = match code.as_str() {
                "became-active" => Skip::BecameActive,
                "scrolled" => Skip::Scrolled,
                "media" => Skip::Media,
                "form-input" => Skip::FormInput,
                "paused-media" => Skip::PausedMedia,
                "app-window" => Skip::AppWindow,
                _ => Skip::Navigated,
            };
            return Err(Ok(FreezeOutcome::Skipped(sk)));
        }
        // 탭이 동결 화면이 됐는지(원래 문서가 사라졌는지) 본다
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            let info = match self.cdp.browser("Target.getTargetInfo", json!({ "targetId": id })).await {
                Ok(i) => i,
                Err(e) => {
                    replacing.finish();
                    return Err(Err(e));
                }
            };
            if info.pointer("/targetInfo/url").and_then(Value::as_str).is_some_and(|u| frozen_url::is_frozen(self.base(), u)) {
                replacing.finish();
                return Ok(());
            }
            // 평가가 "ok"로 돌아온 뒤에 이탈 확인이 떴다: 이동이 막혔으니 동결이 일으킨 창을 닫고 표지가 내려가기 전에 정리한다
            if !self.quitting() && self.dialog_open(id) && self.dismiss_own_dialog(session).await {
                replacing.finish();
                crate::trace::log(format!("freeze {id}: the replace raised a leave-site prompt after it returned; stayed"));
                return Err(Ok(FreezeOutcome::Skipped(Skip::BeforeUnload)));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        replacing.finish();
        Err(Err(other("navigation to the frozen page did not happen")))
    }

    /// 이 탭의 창이 지금 화면에 보이는가(앱의 창 추적, `tabs::OnScreenSource`). 모르면(창 추적이 없다, 답이 없거나 늦다) 보이는 것으로 본다:
    /// 보이는 창에서 페이지 전체를 찍으면 깜박이고, 가려진 창을 보이는 것으로 보면 복사본이 화면 그림 하나로 줄 뿐이다.
    async fn window_on_screen(&self, id: &str) -> bool {
        let Some(src) = self.on_screen.read().unwrap().clone() else { return true };
        !matches!(tokio::time::timeout(ON_SCREEN_WAIT, src.on_screen(id)).await, Ok(Some(false)))
    }

    /// 화면에 보이는 탭(`shown`)의 복사본 그림(지금 화면)을 찍는다. 찍기 바로 앞뒤에 스크롤 위치를 읽어 둘 다 `m`(링크·입력칸 자리를 적기 시작한 때의 자리,
    /// 복사본의 저장 위치)과 같을 때만 돌려주고, 다르면 None: 그 그림은 저장 위치에 놓여 적어 둔 자리와 함께 쓰이므로, 다른 자리를 찍은 그림이면 보이는 것과 누르는 것이 어긋난다.
    async fn view_shot(&self, id: &str, session: &str, m: &page::Metrics) -> Result<Option<Vec<u8>>> {
        let at = |n: &page::Metrics| same_view(m, n);
        if !at(&quick("metrics", page::metrics(&self.cdp, session, id)).await?) {
            return Ok(None);
        }
        let j = self.shot(id, session, json!({ "format": "jpeg", "quality": 90 })).await?;
        if !at(&quick("metrics", page::metrics(&self.cdp, session, id)).await?) {
            return Ok(None);
        }
        Ok(Some(j))
    }

    /// 사용자가 이 탭을 보게 됐는가(`changed_since`의 첫 확인과 같다). `deep`이면 앱이 맨 앞으로 왔는지로 본다. 자동 동결을 고른 뒤 다녀간 것도 센다(`revisited`).
    pub(crate) fn came_into_view(&self, id: &str, deep: bool) -> bool {
        self.st.lock().unwrap().tabs.get(id).is_none_or(|t| t.visible && !deep) || (deep && self.user_may_see(id)) || self.revisited(id)
    }

    /// 캡처 중에 사용자가 이 탭으로 왔거나, 다른 곳으로 이동했거나(같은 주소로 새로 불러온 것 포함), 입력을 시작했는지.
    /// `deep`이면 보이는 탭을 동결하는 중이므로, 사용자가 돌아왔는지는 앱이 맨 앞으로 왔는지로 본다.
    async fn changed_since(&self, id: &str, session: &str, captured: &page::Metrics, loader: &str, gen0: u64, deep: bool) -> Result<Option<Skip>> {
        if self.came_into_view(id, deep) {
            return Ok(Some(Skip::BecameActive));
        }
        // 캡처하는 사이에 사용자가 "재우지 않기"를 켰거나 사이트를 목록에 더했다
        if let Some(sk) = self.kept_skip(id) {
            return Ok(Some(sk));
        }
        // 캡처하는 사이 에이전트가 탭을 잡았으면 그만둔다(교체 직전에도 이 검사를 한 번 더 거친다)
        if self.must_yield(id, gen0) {
            return Ok(Some(Skip::Busy));
        }
        let m = quick("metrics", page::metrics(&self.cdp, session, id)).await?;
        if m.visible && !deep {
            return Ok(Some(Skip::BecameActive));
        }
        if m.href != captured.href || quick("loader", self.loader_of(session)).await? != loader {
            return Ok(Some(Skip::Navigated));
        }
        if !same_view(&m, captured) {
            return Ok(Some(Skip::Scrolled));
        }
        self.guard_skip(id, false).await
    }

    /// 활성 탭의 마지막 화면을 지금 찍어 둔다(메모리에만 둔다. 시크릿 탭은 찍지 않는다).
    pub(crate) async fn capture_overlay(&self, id: &str) -> Result<()> {
        if self.is_private(id) {
            return Ok(());
        }
        let session = self.session_of(id)?;
        // 문서는 찍기 전에 읽는다: 찍는 사이 새로 불러왔으면 그림이 새 문서의 것이어도 옛 문서로 적혀 쓰이지 않을 뿐이다
        let loader = self.loader_of(&session).await?;
        let m1 = page::metrics(&self.cdp, &session, id).await?;
        let jpeg = self.shot(id, &session, json!({ "format": "jpeg", "quality": 90 })).await?;
        let edges = self.edges(&session, id).await;
        let m2 = page::metrics(&self.cdp, &session, id).await?;
        // 찍는 사이 이동·스크롤됐으면 버린다
        if m1.href != m2.href || m1.x != m2.x || m1.y != m2.y {
            return Ok(());
        }
        let (w, h) = jpeg_size(&jpeg).ok_or_else(|| other("bad jpeg"))?;
        self.st.lock().unwrap().shots.insert(id.to_string(), LiveShot { url: m1.href, x: m1.x, y: m1.y, vw: m1.vw, w, h, jpeg, taken: now_ms(), loader, edges });
        Ok(())
    }

    /// 뷰포트 가장자리에 걸친 것의 배치(`EDGES`). 읽지 못하면 `Null`(견주지 않는다).
    async fn edges(&self, session: &str, id: &str) -> Value {
        quick("edges", page::call_top(&self.cdp, session, id, EDGES, &[])).await.unwrap_or(Value::Null)
    }

    /// 닫힌 그림자 루트의 주인(`layers::Extracted::closed_hosts`) 가운데 바깥 자식(요소나 빈칸이 아닌 글)이 있는 것이 있는가. 복사본에는 루트가 없어 그 자식이
    /// 보통 자식처럼 그려지지만 살아 있는 페이지에서는 슬롯에 들지 않았거나 루트의 규칙이 주인을 숨겼을 수 있다. 읽지 못하거나 너무 많으면 있다고 본다.
    async fn closed_hosts_have_children(&self, session: &str, hosts: &[i64]) -> bool {
        if hosts.len() > 16 {
            return true;
        }
        for &h in hosts {
            let Ok(d) = quick("closed host", self.cdp.page(session, "DOM.describeNode", json!({ "backendNodeId": h, "depth": 1 }))).await else { return true };
            let kids = d.pointer("/node/children").and_then(Value::as_array).cloned().unwrap_or_default();
            let light = |k: &Value| match k.get("nodeType").and_then(Value::as_i64) {
                Some(1) => true,
                Some(3) => k.get("nodeValue").and_then(Value::as_str).is_some_and(|v| !v.trim().is_empty()),
                _ => false,
            };
            if kids.iter().any(light) {
                return true;
            }
        }
        false
    }

    /// 동결 한 판의 앞뒤에 견주는 배치(`LAYOUT`). `pick`이면 잴 요소를 새로 고른다. `cap`: 찍는 높이의 상한(CSS px). 읽지 못하면 `Null`(견주지 않는다).
    async fn layout(&self, session: &str, id: &str, pick: bool, cap: u32) -> Value {
        quick("layout", page::call_top(&self.cdp, session, id, LAYOUT, &[json!(pick), json!(cap)])).await.unwrap_or(Value::Null)
    }

    /// 고정 탭·개발자 도구·재우지 않기 대상처럼 동결하지 않는 탭인가(표 `st`를 쥔 채 부른다). 이런 탭의 화면은 동결에 쓰이지 않으므로 찍지 않는다.
    pub(crate) fn never_frozen(&self, st: &State, t: &crate::tabs::Tab, never: &[String]) -> bool {
        t.pinned || t.devtools || self.exempt_skip(st, t, never).is_some()
    }

    /// 주기마다: 보이는 탭의 스크롤 자리를 읽어 두고(세션 저장이 쓴다), 화면이 멈춰 있으면(지난 주기와 같으면) 마지막 화면을 새로 찍는다.
    /// 그림은 자리·문서가 바뀌었을 때, 같으면 `SHOT_REFRESH_MS`(앱이 뒤에 있으면 `SHOT_REFRESH_INACTIVE_MS`)가 지났을 때만 다시 찍는다. 동결하지 않는 탭은 찍지 않는다.
    pub(crate) async fn overlay_tick(&self) {
        let never = self.settings().never_freeze;
        let refresh = if self.app_active() { SHOT_REFRESH_MS } else { SHOT_REFRESH_INACTIVE_MS };
        let visible: Vec<(String, String, bool)> = {
            let st = self.st.lock().unwrap();
            st.tabs
                .list()
                .into_iter()
                .filter(|t| t.visible && t.attached && !t.loading && crate::util::is_http(&t.url) && !st.private.contains(&t.id))
                .filter_map(|t| st.session_of_tab.get(&t.id).map(|s| (t.id.clone(), s.clone(), self.never_frozen(&st, &t, &never))))
                .collect()
        };
        for (id, session, never_frozen) in visible {
            let Ok(m) = page::metrics(&self.cdp, &session, &id).await else { continue };
            let key = (m.href.clone(), m.x, m.y, m.vw);
            let (settled, fresh) = {
                let mut st = self.st.lock().unwrap();
                let settled = st.probes.get(&id) == Some(&key);
                st.probes.insert(id.clone(), key);
                // 그사이 같은 주소로 새로 불러왔으면(문서가 바뀌었으면) 낡은 그림이다
                let fresh = st.shots.get(&id).is_some_and(|l| {
                    (l.url.as_str(), l.x, l.y, l.vw) == (m.href.as_str(), m.x, m.y, m.vw)
                        && st.cur_loader.get(&id).is_none_or(|c| *c == l.loader)
                        && now_ms().saturating_sub(l.taken) < refresh
                });
                (settled, fresh)
            };
            if settled && !fresh && !never_frozen {
                let _ = self.capture_overlay(&id).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_clips_are_in_zoomed_screen_units_and_unchanged_without_zoom() {
        let lm = json!({ "cssVisualViewport": { "zoom": 1.25, "scale": 1 }, "cssContentSize": { "width": 1970, "height": 15088 } });
        assert!((page_zoom(&lm) - 1.25).abs() < 1e-9);
        for bad in [json!({}), json!({ "cssVisualViewport": { "zoom": 0 } }), json!({ "cssVisualViewport": { "zoom": 99 } }), json!({ "cssVisualViewport": { "zoom": "x" } })] {
            assert_eq!(page_zoom(&bad), 1.0, "{bad}");
        }
        let one = tile_params(1.0, 1970.0, 4000, 2000, 1.0);
        assert_eq!((one["clip"]["y"].as_f64(), one["clip"]["width"].as_f64(), one["clip"]["height"].as_f64()), (Some(4000.0), Some(1970.0), Some(2000.0)));
        let z = tile_params(1.25, 1970.0, 4000, 2000, 0.8);
        assert_eq!((z["clip"]["y"].as_f64(), z["clip"]["width"].as_f64(), z["clip"]["height"].as_f64(), z["clip"]["scale"].as_f64()), (Some(5000.0), Some(2462.5), Some(2500.0), Some(0.8)));
        assert_eq!(z["captureBeyondViewport"], json!(true));
    }

    #[test]
    fn reads_jpeg_dimensions() {
        // SOI, APP0(길이 4), SOF0(높이 0x0320=800, 너비 0x0500=1280)
        let b = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x03, 0x20, 0x05, 0x00, 0x01, 0x01, 0x11, 0x00];
        assert_eq!(jpeg_size(&b), Some((1280, 800)));
        assert_eq!(jpeg_size(&[1, 2, 3]), None);
    }
}
