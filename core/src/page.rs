//! 탭 세션 위의 CDP 도우미: 격리 세계에서 평가, 프레임 순회, 입력·미디어 상태 집계.
use crate::cdp::Cdp;
use crate::error::{Error, Result, other};
use crate::js;
use serde_json::{Value, json};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Guard {
    pub dirty: bool,
    pub media: bool,
    /// 중간까지 보고 멈춘 미디어가 있고 되살릴 때 위치를 되돌릴 수 없다(멈춘 지 얼마 안 됐다).
    pub paused: bool,
    /// 소리·캡처 상태를 확인하지 못했다(확인이 실패했거나 한도 안에 못 끝냈다). 확실히 나는 소리·캡처는 `media`다.
    pub uncertain: bool,
    /// 앱·PWA 창(독립 창)의 탭이다.
    pub app: bool,
    /// 사용자가 이 세션의 어느 프레임을 건드렸다(끈적한 사용자 활성): 크롬은 이때만 이탈 확인 창을 띄운다. 읽지 못한 프레임은 건드린 것으로 본다.
    pub active: bool,
    /// 사용자가 이 세션의 어느 프레임 문서에 글을 쳤다(`js::TRACKER`의 `__trTyped`): 이탈 확인 처리기가 탭을 지키는 것은 이때뿐이다(`Inner::guard_skip`).
    pub typed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Metrics {
    pub href: String,
    pub x: i64,
    pub y: i64,
    pub vw: i64,
    pub vh: i64,
    pub dpr: f64,
    pub visible: bool,
    pub ready: String,
    /// 사용자가 이 문서를 스크롤하거나 만졌다(`js::METRICS`의 `us`).
    pub user_scrolled: bool,
    /// 그중 컨트롤러가 되풀이한 눌림이 아닌, 사용자가 직접 한 입력이 있었다(`js::METRICS`의 `ua`).
    pub user_acted: bool,
}

/// 프레임 `frame`의 격리 세계를 만들어 실행 문맥 id를 돌려준다.
pub(crate) async fn world_of(cdp: &Cdp, session: &str, frame: &str) -> Result<Value> {
    let w = cdp.page(session, "Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": js::WORLD })).await?;
    w.get("executionContextId").cloned().ok_or_else(|| other("no execution context"))
}

/// 최상위 프레임의 격리 세계(실행 문맥 id). 최상위 프레임 id는 보통 대상 id와 같고, 다르면 프레임 트리의 첫 프레임을 쓴다.
pub async fn top_world(cdp: &Cdp, session: &str, target_id: &str) -> Result<Value> {
    match world_of(cdp, session, target_id).await {
        Err(Error::Protocol { .. }) => {
            let top = frame_ids(cdp, session).await?.into_iter().next().ok_or_else(|| other("no frame"))?;
            world_of(cdp, session, &top).await
        }
        r => r,
    }
}

/// 실행 문맥 `ctx`에서 식을 평가해 값을 돌려받는다. 값이 Promise면 풀릴 때까지 기다린다.
async fn run_in(cdp: &Cdp, session: &str, ctx: &Value, expr: &str) -> Result<Value> {
    run_in_as(cdp, session, ctx, expr, false).await
}

/// `run_in`과 같되 `user_gesture`면 사용자가 한 것으로 쳐서 그 프레임에 사용자 활성화를 남긴다(CDP `userGesture`).
async fn run_in_as(cdp: &Cdp, session: &str, ctx: &Value, expr: &str, user_gesture: bool) -> Result<Value> {
    let r = cdp
        .page(session, "Runtime.evaluate", json!({ "expression": expr, "contextId": ctx, "returnByValue": true, "awaitPromise": true, "userGesture": user_gesture }))
        .await?;
    if let Some(ex) = r.get("exceptionDetails") {
        let text = ex.pointer("/exception/description").or_else(|| ex.get("text")).and_then(Value::as_str).unwrap_or("");
        return Err(other(format!("eval failed: {text}")));
    }
    Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

/// 프레임 `frame`의 격리 세계에서 식을 평가해 값을 돌려받는다.
pub async fn eval_in(cdp: &Cdp, session: &str, frame: &str, expr: &str) -> Result<Value> {
    let ctx = world_of(cdp, session, frame).await?;
    run_in(cdp, session, &ctx, expr).await
}

/// 최상위 프레임에서 함수식 `f`를 사용자 활성화와 함께 부른다. 동결 화면(우리 문서)에서 웹 주소로 되살릴 때만 쓴다.
/// 크로미움은 사이트가 다른 이동에서 앞 문서에 사용자 활성화가 있어야 새 문서가 그려질 때까지 앞 화면을 붙들어 둔다
/// (`content/browser/renderer_host/navigator.cc`의 `HasStickyUserActivation`). 없으면 응답 머리만 오고 본문이 늦는 동안 화면이 하얗게 보인다.
/// 활성화는 앞 문서(동결 화면)에만 남고 사이트가 다른 새 문서로는 넘어가지 않으며, 웹 문서가 이 경로에 영향을 줄 수 없다.
/// 그래서 지금 문서가 동결 화면일 때만 활성화를 주고, 아니면 그냥 부른다.
pub async fn call_top_from_frozen(cdp: &Cdp, session: &str, target_id: &str, frozen_base: &str, f: &str, args: &[Value]) -> Result<Value> {
    let list: Vec<String> = args.iter().map(Value::to_string).collect();
    let expr = format!("({f})({})", list.join(","));
    let ctx = top_world(cdp, session, target_id).await?;
    let on_frozen = match run_in(cdp, session, &ctx, js::METRICS).await {
        Ok(v) => v.get("href").and_then(Value::as_str).is_some_and(|h| crate::frozen_url::is_frozen(frozen_base, h)),
        Err(_) => false,
    };
    run_in_as(cdp, session, &ctx, &expr, on_frozen).await
}

/// 최상위 프레임에서 함수식 `f`를 사용자 활성화와 함께 부른다(CDP `userGesture`). 사용자가 복사본에서 누른 링크를 되살린 페이지에서 대신 누를 때만 쓴다(`copy_link`):
/// 크롬은 사용자 활성화가 있는 이동에만 `Sec-Fetch-User: ?1`을 붙이고, 새 탭으로 여는 링크(target=_blank·Cmd)는 활성화가 없으면 팝업 차단에 걸린다.
pub async fn call_top_as_user(cdp: &Cdp, session: &str, target_id: &str, f: &str, args: &[Value]) -> Result<Value> {
    let list: Vec<String> = args.iter().map(Value::to_string).collect();
    let ctx = top_world(cdp, session, target_id).await?;
    run_in_as(cdp, session, &ctx, &format!("({f})({})", list.join(",")), true).await
}

/// `eval_top`과 같되, 평가 명령을 보내기 직전(문맥을 만든 뒤, 사이에 `await` 없이)에 `give_up()`을 불러 참이면 보내지 않고 `None`을 돌려준다.
/// 보내기로 했으면 보내기 직전(사이에 `await` 없이)에 `on_send()`를 한 번 부른다.
pub async fn eval_top_unless(cdp: &Cdp, session: &str, target_id: &str, expr: &str, give_up: impl Fn() -> bool, on_send: impl FnOnce()) -> Result<Option<Value>> {
    let ctx = top_world(cdp, session, target_id).await?;
    if give_up() {
        return Ok(None);
    }
    on_send();
    run_in(cdp, session, &ctx, expr).await.map(Some)
}

/// 최상위 프레임에서 평가한다. 최상위 프레임 id는 보통 대상 id와 같고, 다르면 프레임 트리의 첫 프레임을 쓴다.
pub async fn eval_top(cdp: &Cdp, session: &str, target_id: &str, expr: &str) -> Result<Value> {
    match eval_in(cdp, session, target_id, expr).await {
        Err(Error::Protocol { .. }) => {
            let top = frame_ids(cdp, session).await?.into_iter().next().ok_or_else(|| other("no frame"))?;
            eval_in(cdp, session, &top, expr).await
        }
        r => r,
    }
}

/// 실행 문맥 `ctx`(앞서 `top_world`로 얻은 그 문서의 격리 세계)에서 함수식 `f`를 부른다. 탭이 다른 문서로 갔으면 그 문맥이 없어 실패한다: 지금 문서에서는 돌지 않는다.
pub(crate) async fn call_in(cdp: &Cdp, session: &str, ctx: &Value, f: &str, args: &[Value]) -> Result<Value> {
    let list: Vec<String> = args.iter().map(Value::to_string).collect();
    run_in(cdp, session, ctx, &format!("({f})({})", list.join(","))).await
}

/// 함수식 `f`를 인자와 함께 부른다.
pub async fn call_top(cdp: &Cdp, session: &str, target_id: &str, f: &str, args: &[Value]) -> Result<Value> {
    let list: Vec<String> = args.iter().map(Value::to_string).collect();
    eval_top(cdp, session, target_id, &format!("({f})({})", list.join(","))).await
}

pub async fn metrics(cdp: &Cdp, session: &str, target_id: &str) -> Result<Metrics> {
    let v = eval_top(cdp, session, target_id, js::METRICS).await?;
    let n = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
    Ok(Metrics {
        href: v.get("href").and_then(Value::as_str).unwrap_or("").to_string(),
        x: n("x"),
        y: n("y"),
        vw: n("vw"),
        vh: n("vh"),
        dpr: v.get("dpr").and_then(Value::as_f64).unwrap_or(1.0),
        visible: v.get("vis").and_then(Value::as_str) == Some("visible"),
        ready: v.get("ready").and_then(Value::as_str).unwrap_or("").to_string(),
        user_scrolled: v.get("us").and_then(Value::as_bool) == Some(true),
        user_acted: v.get("ua").and_then(Value::as_bool) == Some(true),
    })
}

/// 이 세션의 프레임 트리에 있는 모든 프레임 id.
pub async fn frame_ids(cdp: &Cdp, session: &str) -> Result<Vec<String>> {
    Ok(frames_and_top_url(cdp, session).await?.0)
}

/// `frame_ids`와 같되 이 세션 최상위 프레임의 주소도 돌려준다(그 세션이 그리는 사이트, `sense::hidden_live`).
pub(crate) async fn frames_and_top_url(cdp: &Cdp, session: &str) -> Result<(Vec<String>, Option<String>)> {
    fn walk(node: &Value, out: &mut Vec<String>) {
        if let Some(id) = node.pointer("/frame/id").and_then(Value::as_str) {
            out.push(id.to_string());
        }
        if let Some(kids) = node.get("childFrames").and_then(Value::as_array) {
            for k in kids {
                walk(k, out);
            }
        }
    }
    let t = cdp.page(session, "Page.getFrameTree", json!({})).await?;
    let tree = t.get("frameTree").ok_or_else(|| other("no frame tree"))?;
    let mut out = Vec::new();
    walk(tree, &mut out);
    Ok((out, tree.pointer("/frame/url").and_then(Value::as_str).map(String::from)))
}

/// 이 세션 주 프레임의 창(`window`, 페이지 세계)에 beforeunload 처리기(`addEventListener`든 `onbeforeunload`든)가 있는가. 언제 어떻게 등록됐든 CDP가 알려 준다
/// (페이지 쪽 도구로 등록을 엿보는 방식은 도구보다 먼저 돈 인라인 스크립트를 놓친다: 실측). 처리기는 세계마다 따로라 격리 세계가 아니라 기본(페이지) 문맥에서 창을 얻는다.
/// 같은 프로세스 iframe 안의 처리기는 보지 않는다. 알 수 없으면 없다고 본다(교체 때의 대비책이 막는다). 동결은 사용자가 글을 친 탭에서만 묻는다(`Inner::guard_skip`).
pub(crate) async fn has_unload_listener(cdp: &Cdp, session: &str) -> bool {
    const GROUP: &str = "tabripple-guard";
    let w = cdp.page(session, "Runtime.evaluate", json!({ "expression": "window", "objectGroup": GROUP })).await;
    let found = match w.ok().and_then(|w| w.pointer("/result/objectId").cloned()) {
        Some(object) => cdp
            .page(session, "DOMDebugger.getEventListeners", json!({ "objectId": object }))
            .await
            .ok()
            .and_then(|r| r.get("listeners").and_then(Value::as_array).map(|l| l.iter().any(|x| x.get("type").and_then(Value::as_str) == Some("beforeunload"))))
            .unwrap_or(false),
        None => false,
    };
    let _ = cdp.page(session, "Runtime.releaseObjectGroup", json!({ "objectGroup": GROUP })).await;
    found
}

/// 이 세션의 탭을 닫으려 하면 이탈 확인 창이 뜰 것 같은가: 크롬은 사용자가 건드린 문서(`navigator.userActivation.hasBeenActive`)에
/// beforeunload 처리기가 있을 때만 창을 띄운다. 처리기가 묻지 않을 수도 있어 넉넉히 가려낸다(끝내기는 뜨지 않는 탭을 잠시 기다린 뒤 넘어간다). 알 수 없으면 없다고 본다.
pub async fn will_prompt_on_close(cdp: &Cdp, session: &str) -> bool {
    let touched = cdp
        .page(session, "Runtime.evaluate", json!({ "expression": "navigator.userActivation ? navigator.userActivation.hasBeenActive : true", "returnByValue": true }))
        .await
        .ok()
        .and_then(|r| r.pointer("/result/value").and_then(Value::as_bool))
        .unwrap_or(false);
    touched && has_unload_listener(cdp, session).await
}

/// 숨겨진 탭의 페이지가 지금 스크립트를 한창 돌리고 있는가(내보내기 파일 만들기·변환처럼 오래 도는 작업): 0.25초 사이 스크립트 실행이 3할 넘게 차지하면 그렇다.
/// 숨겨진 페이지는 타이머가 느려지므로 일하지 않는 페이지는 거의 0이다. 측정이 안 되면 아니라고 본다(다른 가드가 있다).
/// `Performance` 도메인은 페이지에서 보이지 않는다.
pub async fn script_busy(cdp: &Cdp, session: &str) -> bool {
    async fn sample(cdp: &Cdp, session: &str) -> Option<(f64, f64)> {
        let r = cdp.page(session, "Performance.getMetrics", json!({})).await.ok()?;
        let m = r.get("metrics")?.as_array()?;
        let get = |name: &str| m.iter().find(|x| x.get("name").and_then(Value::as_str) == Some(name)).and_then(|x| x.get("value").and_then(Value::as_f64));
        Some((get("Timestamp")?, get("ScriptDuration")?))
    }
    if cdp.page(session, "Performance.enable", json!({})).await.is_err() {
        return false;
    }
    let a = sample(cdp, session).await;
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let b = sample(cdp, session).await;
    let _ = cdp.page(session, "Performance.disable", json!({})).await;
    match (a, b) {
        (Some((t0, s0)), Some((t1, s1))) => t1 > t0 && (s1 - s0) / (t1 - t0) >= 0.3,
        _ => false,
    }
}

/// 한 세션(탭 또는 다른 프로세스의 iframe)의 모든 프레임에서 입력·미디어 상태와 사용자가 건드렸는지·글을 쳤는지를 모은다.
/// 다른 프로세스에 있는 프레임은 이 세션으로 평가되지 않으므로 건너뛴다(그 프레임은 자기 세션이 따로 있다).
/// 입력과 문서에 붙은 미디어 요소는 프레임마다 격리 세계에서, Web Audio·붙지 않은 미디어 요소는 페이지 밖에서(`sense`) 본다.
/// `capture`면 다른 가드가 모두 통과했을 때 살아 있는 카메라·마이크·화면 공유 스트림과 iframe 안의 붙지 않은 미디어 요소도 찾는다(힙을 훑어 비싸다).
pub async fn scan_session(cdp: &Cdp, session: &str, capture: bool) -> Result<Guard> {
    let scan = capture.then(crate::sense::Scan::all);
    scan_session_with(cdp, session, scan.as_ref(), &js::guard_opts(crate::tuning::PAUSED_HOLD_MS), &[]).await
}

/// `scan_session`에 `GUARD` 인자(`opts`, `js::guard_opts`가 만든다)와 이 탭이 보낸 쓰기 요청들(`saves`, `writes`)을 직접 넘긴다. 컨트롤러는 한도(`tuning`)를 넘긴다.
/// 쓰기 요청은 프레임마다 그 프레임의 것만 간다. `scan`이 있으면 `capture`처럼 힙을 훑되 그것이 정한 것만 훑는다(`sense::Scan`).
pub async fn scan_session_with(cdp: &Cdp, session: &str, scan: Option<&crate::sense::Scan>, opts: &str, saves: &[Value]) -> Result<Guard> {
    use crate::sense::Live;
    let mut g = Guard::default();
    let mut scanned = 0;
    let frames = frame_ids(cdp, session).await?;
    for f in &frames {
        let expr = js::guard_expr(opts, saves, f);
        match eval_in(cdp, session, f, &expr).await {
            Ok(v) => {
                scanned += 1;
                g.dirty |= v.get("dirty").and_then(Value::as_bool).unwrap_or(false);
                g.media |= v.get("media").and_then(Value::as_bool).unwrap_or(false);
                g.paused |= v.get("paused").and_then(Value::as_bool).unwrap_or(false);
                g.app |= v.get("app").and_then(Value::as_bool).unwrap_or(false);
                // 크롬은 사용자가 건드린 문서에서만 이탈 확인 창을 띄운다(자식 프레임을 건드려도 조상 프레임이 활성이 된다)
                g.active |= v.get("active").and_then(Value::as_bool).unwrap_or(true);
                g.typed |= v.get("typed").and_then(Value::as_bool).unwrap_or(false);
            }
            Err(Error::Protocol { .. }) => {} // 이 세션 소속이 아닌 프레임
            Err(e) => return Err(e),
        }
    }
    if scanned == 0 {
        return Err(other("no frame could be scanned"));
    }
    if !g.media {
        let ctx = world_of(cdp, session, &frames[0]).await?;
        match crate::sense::sounding(cdp, session, &ctx).await {
            Live::Yes => g.media = true,
            Live::Unknown => g.uncertain = true,
            Live::No => {}
        }
    }
    if let Some(scan) = scan.filter(|_| !g.media && !g.dirty) {
        match crate::sense::hidden_live(cdp, session, scan).await {
            Live::Yes => g.media = true,
            Live::Unknown => g.uncertain = true,
            Live::No => {}
        }
    }
    Ok(g)
}
