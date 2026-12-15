//! 에이전트가 쓰는 작은 CDP 도우미: 호출 래퍼, 프레임 트리, 함수 호출, 메인 월드 평가.
use crate::error::{Kind, Res, RpcError};
use serde_json::{Value, json};
use tabripple_core::cdp::Cdp;

pub async fn call(cdp: &Cdp, session: &str, method: &str, params: Value) -> Res<Value> {
    cdp.page(session, method, params).await.map_err(RpcError::from)
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrameInfo {
    pub id: String,
    pub url: String,
    pub loader: String,
}

/// 세션의 프레임 트리(첫 항목이 그 세션의 루트 프레임). 다른 프로세스의 iframe은 들어 있지 않다.
pub async fn frame_tree(cdp: &Cdp, session: &str) -> Res<Vec<FrameInfo>> {
    fn walk(node: &Value, out: &mut Vec<FrameInfo>) {
        if let Some(f) = node.get("frame") {
            out.push(FrameInfo {
                id: f.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                url: f.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
                loader: f.get("loaderId").and_then(Value::as_str).unwrap_or("").to_string(),
            });
        }
        for k in node.get("childFrames").and_then(Value::as_array).into_iter().flatten() {
            walk(k, out);
        }
    }
    let r = call(cdp, session, "Page.getFrameTree", json!({})).await?;
    let mut out = Vec::new();
    if let Some(t) = r.get("frameTree") {
        walk(t, &mut out);
    }
    Ok(out)
}

/// 프레임 하나와 그 부모(없으면 최상위). 다른 프로세스 iframe의 뿌리 프레임은 부모가 다른 세션에 있어, 부모 번호는 프레임이 알려 준 `parentId`다.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameNode {
    pub id: String,
    pub parent: Option<String>,
    pub url: String,
    /// 브라우저가 알려 준 프레임 문서의 보안 출처(`Page.Frame.securityOrigin`). 알려 주지 않았거나 읽지 못했으면 빈 글이고, 불투명하다고 알려 준 값은 `null`·`://` 등이다.
    /// 주소가 아니라 이 값이 문서가 어느 사이트로 데이터를 보낼 수 있는지를 정한다(`blob:`·`data:`·`about:blank` 주소는 만든 쪽의 출처를 이어받거나 불투명하다).
    pub origin: String,
    /// 이 프레임을 품은 iframe 요소의 `sandbox` 속성 값(속성이 없거나 요소를 못 읽었으면 None). `allow-same-origin`이 없는 샌드박스는 출처를 불투명하게 만든다.
    pub sandbox: Option<String>,
    /// 프레임 문서의 로더 id(`Page.Frame.loaderId`): 스냅샷의 참조 번호가 같은 문서를 가리키는지 볼 때 쓴다.
    pub loader: String,
}

/// 유출 잠금이 한 프레임에 대해 보는 것.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameSite {
    /// 이 문서가 데이터를 보낼 수 있는 http(s) 사이트의 주소들(출처, 그리고 http(s)면 문서 주소).
    Web(Vec<String>),
    /// 출처가 불투명하거나 알 수 없다(`data:` 문서, 샌드박스 프레임 등): 어느 사이트인지 말할 수 없다.
    Opaque(String),
    /// 만든 쪽의 출처를 이어받는 빈 문서이고 출처를 따로 알려 주지 않았다: 부모(와 그 위)의 검사로 갈음한다.
    Inherits,
}

/// `sandbox` 속성이 문서의 출처를 불투명하게 만드는가: 속성이 있고(빈 값도 모든 제한을 뜻한다) `allow-same-origin` 토큰이 없을 때.
pub fn sandbox_makes_opaque(sandbox: Option<&str>) -> bool {
    sandbox.is_some_and(|v| !v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("allow-same-origin")))
}

/// 프레임 하나의 실제 출처를 정한다. 판단은 위에서부터 첫 번째로 맞는 것을 따른다.
/// 1) 품은 iframe이 `allow-same-origin` 없는 샌드박스면 불투명. 2) 브라우저가 보안 출처를 알려 줬으면 그것만 본다: http(s) 출처면 그 사이트, 아니면(`null`·`://`·`file://` 등) 불투명이고 주소로 되돌아가지 않는다.
/// 3) 출처를 알려 주지 않았거나 읽지 못했을 때만 주소로 가린다: http(s)는 그 주소, `blob:`은 안쪽 출처, 빈 문서(`about:`·`javascript:`)는 이어받음, 그 밖(`data:`·`file:`·오류 화면 등)은 불투명.
pub fn frame_site(n: &FrameNode) -> FrameSite {
    fn web(s: &str) -> Option<url::Url> {
        let u = url::Url::parse(s).ok()?;
        (matches!(u.scheme(), "http" | "https") && u.host_str().is_some()).then_some(u)
    }
    if sandbox_makes_opaque(n.sandbox.as_deref()) {
        return FrameSite::Opaque("a sandboxed frame (its iframe has a sandbox attribute without allow-same-origin) of an opaque origin".into());
    }
    let reported = n.origin.trim();
    if !reported.is_empty() {
        return match web(reported) {
            Some(o) => {
                let mut out = vec![o.origin().ascii_serialization()];
                if let Some(u) = web(&n.url) {
                    out.push(u.to_string());
                }
                FrameSite::Web(out)
            }
            // 알려 준 출처가 불투명하거나 웹 출처가 아니다: 주소가 허용 사이트나 그 사이트의 blob:이어도 문서의 출처는 그 사이트가 아니다
            None => FrameSite::Opaque(format!("a document of an opaque or non-web origin (the browser reports {reported:?})")),
        };
    }
    // 출처를 알려 주지 않았다: 주소로 가린다
    if let Some(u) = web(&n.url) {
        return FrameSite::Web(vec![u.to_string()]);
    }
    // 주소가 blob:이면 `blob:<출처>/<uuid>`의 출처가 만든 쪽이다
    if let Some(inner) = n.url.strip_prefix("blob:") {
        return match web(inner) {
            Some(u) => FrameSite::Web(vec![u.origin().ascii_serialization()]),
            None => FrameSite::Opaque("a blob: document of an opaque origin".into()),
        };
    }
    let scheme = n.url.split(':').next().unwrap_or("").to_ascii_lowercase();
    if matches!(scheme.as_str(), "about" | "javascript") {
        // 출처를 알려 주지 않은 빈 문서는 만든 쪽의 출처를 이어받은 것으로 본다(알려 준 출처가 불투명하면 위에서 이미 걸러졌다)
        return FrameSite::Inherits;
    }
    FrameSite::Opaque(format!("a {scheme}: document, whose origin is opaque"))
}

/// 세션의 프레임 트리를 부모 관계와 함께 읽는다(그 세션 프로세스 안의 프레임만).
pub async fn frame_nodes(cdp: &Cdp, session: &str) -> Res<Vec<FrameNode>> {
    fn walk(node: &Value, parent: Option<&str>, out: &mut Vec<FrameNode>) {
        let Some(f) = node.get("frame") else { return };
        let id = f.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        // 트리 안의 자식은 트리의 부모를, 뿌리는 프레임이 알려 준 `parentId`를 쓴다
        let parent = parent.map(String::from).or_else(|| f.get("parentId").and_then(Value::as_str).map(String::from));
        out.push(FrameNode {
            id: id.clone(),
            parent,
            url: f.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
            origin: f.get("securityOrigin").and_then(Value::as_str).unwrap_or("").to_string(),
            sandbox: None,
            loader: f.get("loaderId").and_then(Value::as_str).unwrap_or("").to_string(),
        });
        for k in node.get("childFrames").and_then(Value::as_array).into_iter().flatten() {
            walk(k, Some(&id), out);
        }
    }
    let r = call(cdp, session, "Page.getFrameTree", json!({})).await?;
    let mut out = Vec::new();
    if let Some(t) = r.get("frameTree") {
        walk(t, None, &mut out);
    }
    Ok(out)
}

/// 요소 설명(`DOM.describeNode`)에서 `sandbox` 속성 값을 꺼낸다(속성이 없으면 None).
fn sandbox_attr(described: &Value) -> Option<String> {
    let attrs = described.pointer("/node/attributes").and_then(Value::as_array)?;
    attrs.chunks(2).find(|p| p.first().and_then(Value::as_str).is_some_and(|k| k.eq_ignore_ascii_case("sandbox"))).map(|p| p.get(1).and_then(Value::as_str).unwrap_or("").to_string())
}

/// `session`에서 읽은 `nodes`의 `sandbox`를 채운다: 각 프레임을 품은 iframe 요소를 찾아 그 속성을 읽는다.
/// 같은 프로세스 안의 프레임은 같은 세션에서, 세션의 뿌리 프레임(다른 프로세스 iframe)은 그것을 담은 다른 세션(`all`)에서 요소를 찾는다.
/// 요소를 못 찾으면 None으로 둔다(이 신호는 보안 출처에 더하는 두 번째 신호이고, 못 읽었다고 허용으로 바뀌지 않는다: 첫째 신호가 그대로 판정한다).
pub async fn mark_sandboxed(cdp: &Cdp, all: &[String], session: &str, nodes: &mut [FrameNode]) {
    for (i, n) in nodes.iter_mut().enumerate() {
        // 최상위 문서에는 품은 요소가 없다
        if n.parent.is_none() {
            continue;
        }
        for cand in all.iter().filter(|c| i != 0 || c.as_str() != session) {
            let Ok(r) = call(cdp, cand, "DOM.getFrameOwner", json!({ "frameId": n.id })).await else { continue };
            let Some(bk) = r.get("backendNodeId").and_then(Value::as_i64) else { continue };
            if let Ok(d) = call(cdp, cand, "DOM.describeNode", json!({ "backendNodeId": bk })).await {
                n.sandbox = sandbox_attr(&d);
            }
            break;
        }
    }
}

/// `frame`부터 최상위까지 거슬러 올라가며 만나는 프레임들의 실제 출처(자기 자신이 먼저, `frame_site`). 프레임이나 그 조상 하나라도 `nodes`에 없으면 None:
/// 어느 문서가 받는지 알 수 없으니 부른 쪽이 막아야 한다. 고리가 있어도 끝난다.
pub fn chain_to_root(nodes: &[FrameNode], frame: &str) -> Option<Vec<FrameSite>> {
    let mut urls = Vec::new();
    let mut cur = frame.to_string();
    for _ in 0..64 {
        let n = nodes.iter().find(|n| n.id == cur)?;
        urls.push(frame_site(n));
        match &n.parent {
            Some(p) => cur = p.clone(),
            None => return Some(urls),
        }
    }
    None
}

pub async fn root_loader(cdp: &Cdp, session: &str) -> Option<String> {
    frame_tree(cdp, session).await.ok()?.into_iter().next().map(|f| f.loader)
}

tokio::task_local! {
    /// 지금 도는 페이지 명령의 런타임 객체 묶음(`with_objects`).
    static OBJECTS: ObjectScope;
}

/// 한 페이지 명령이 만든 런타임 객체(요소 핸들)를 한 묶음(`objectGroup`)에 넣어 명령이 끝날 때 한 번에 놓는다. 묶음 없이 만든 객체는
/// 그 문서가 사라질 때까지 페이지에 남아(요소가 지워져도 핸들이 붙잡는다), 오래 쓰는 탭에서 명령마다 쌓였다.
#[derive(Clone)]
struct ObjectScope {
    group: std::sync::Arc<str>,
    /// 이 묶음에 객체를 만든 세션(탭 세션, 다른 프로세스 iframe 세션).
    sessions: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

/// 명령을 묶음 하나 안에서 돌리고, 끝나면(성공·오류·취소 모두) 그 묶음의 객체를 놓는다. 취소로 중간에 버려져도 놓도록 놓는 일은 따로 띄운다.
pub async fn with_objects<T>(cdp: &Cdp, run: impl std::future::Future<Output = T>) -> T {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    struct Release(Cdp, ObjectScope);
    impl Drop for Release {
        fn drop(&mut self) {
            let sessions: Vec<String> = self.1.sessions.lock().unwrap().drain().collect();
            let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
            if sessions.is_empty() {
                return;
            }
            let (cdp, group) = (self.0.clone(), self.1.group.to_string());
            rt.spawn(async move {
                for s in sessions {
                    let _ = cdp.page(&s, "Runtime.releaseObjectGroup", json!({ "objectGroup": group })).await;
                }
            });
        }
    }
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let scope = ObjectScope { group: format!("tabripple-op-{n}").into(), sessions: Default::default() };
    let _release = Release(cdp.clone(), scope.clone());
    OBJECTS.scope(scope, run).await
}

/// 지금 명령의 묶음 이름을 돌려주고 세션 `session`을 그 묶음에 적는다. 명령 밖(묶음 없음)이면 None.
fn group_for(session: &str) -> Option<String> {
    OBJECTS.try_with(|s| {
        s.sessions.lock().unwrap().insert(session.to_string());
        s.group.to_string()
    }).ok()
}

/// 런타임 객체를 만드는 CDP 요청의 인자에 지금 명령의 묶음을 넣는다(`DOM.resolveNode`, 객체를 돌려받는 `Runtime.evaluate`).
pub fn grouped(session: &str, mut params: Value) -> Value {
    if let Some(g) = group_for(session) {
        params["objectGroup"] = json!(g);
    }
    params
}

/// 노드(백엔드 id)를 런타임 객체로 만든다(지금 명령의 묶음에 넣는다).
pub async fn object_of(cdp: &Cdp, session: &str, backend: i64) -> Res<String> {
    let r = call(cdp, session, "DOM.resolveNode", grouped(session, json!({ "backendNodeId": backend }))).await?;
    r.pointer("/object/objectId").and_then(Value::as_str).map(String::from).ok_or_else(|| RpcError::stale("the element is gone from the page; take a new snapshot"))
}

fn exception_text(r: &Value) -> Option<String> {
    let ex = r.get("exceptionDetails")?;
    let t = ex.pointer("/exception/description").or_else(|| ex.pointer("/exception/value")).or_else(|| ex.get("text")).and_then(Value::as_str).unwrap_or("script error");
    Some(t.lines().next().unwrap_or(t).trim_start_matches("Error: ").to_string())
}

/// 객체에 함수를 불러 값을 돌려받는다. 던져진 예외는 `Failed`다.
pub async fn call_fn(cdp: &Cdp, session: &str, object_id: &str, function: &str, args: &[Value]) -> Res<Value> {
    let args: Vec<Value> = args.iter().map(|a| json!({ "value": a })).collect();
    let r = call(
        cdp,
        session,
        "Runtime.callFunctionOn",
        json!({ "objectId": object_id, "functionDeclaration": function, "arguments": args, "returnByValue": true, "awaitPromise": true, "silent": true }),
    )
    .await?;
    if let Some(t) = exception_text(&r) {
        // 페이지 스크립트가 던진 글에는 넘긴 인자(입력한 값)가 들어갈 수 있다: 기록에는 남기지 않는다
        return Err(RpcError::new(Kind::Failed, t).with_log("the page script threw an error"));
    }
    Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

/// 객체 한 개를 인자로 더 넘겨 부른다(요소 둘의 관계를 보는 용도).
pub async fn call_fn_with_object(cdp: &Cdp, session: &str, object_id: &str, function: &str, other: &str) -> Res<Value> {
    let r = call(
        cdp,
        session,
        "Runtime.callFunctionOn",
        json!({ "objectId": object_id, "functionDeclaration": function, "arguments": [{ "objectId": other }], "returnByValue": true, "silent": true }),
    )
    .await?;
    if let Some(t) = exception_text(&r) {
        return Err(RpcError::new(Kind::Failed, t).with_log("the page script threw an error"));
    }
    Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

/// 세션의 메인 월드에서 식을 평가해 값을 돌려받는다(읽기 전용 확인용: 글자 찾기·상태 읽기).
pub async fn eval_main(cdp: &Cdp, session: &str, expression: &str) -> Res<Value> {
    let r = call(cdp, session, "Runtime.evaluate", json!({ "expression": expression, "returnByValue": true, "silent": true })).await?;
    if let Some(t) = exception_text(&r) {
        return Err(RpcError::new(Kind::Failed, t).with_log("the page script threw an error"));
    }
    Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

/// 네 꼭짓점 사각형의 넓이(슈레이스 공식).
pub fn quad_area(q: &[f64]) -> f64 {
    if q.len() < 8 {
        return 0.0;
    }
    let mut a = 0.0;
    for i in 0..4 {
        let (x1, y1, x2, y2) = (q[i * 2], q[i * 2 + 1], q[((i + 1) % 4) * 2], q[((i + 1) % 4) * 2 + 1]);
        a += x1 * y2 - x2 * y1;
    }
    (a / 2.0).abs()
}

pub fn quad_center(q: &[f64]) -> (f64, f64) {
    ((q[0] + q[2] + q[4] + q[6]) / 4.0, (q[1] + q[3] + q[5] + q[7]) / 4.0)
}

pub fn quad_origin(q: &[f64]) -> (f64, f64) {
    (q.iter().step_by(2).cloned().fold(f64::MAX, f64::min), q.iter().skip(1).step_by(2).cloned().fold(f64::MAX, f64::min))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parent: Option<&str>, url: &str) -> FrameNode {
        // 브라우저가 http(s) 문서에는 그 주소의 출처를 알려 주는 것처럼
        let origin = url::Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
        FrameNode { id: id.into(), parent: parent.map(String::from), url: url.into(), origin, sandbox: None, loader: String::new() }
    }

    fn sandboxed(mut n: FrameNode, attr: &str) -> FrameNode {
        n.sandbox = Some(attr.into());
        n
    }

    fn with_origin(mut n: FrameNode, origin: &str) -> FrameNode {
        n.origin = origin.into();
        n
    }

    fn web(urls: &[&str]) -> FrameSite {
        FrameSite::Web(urls.iter().map(|s| s.to_string()).collect())
    }

    /// 프레임에서 최상위까지의 출처가 모두 나오고, 하나라도 모르는 프레임이 끼면 None이다(고리도 끝난다).
    #[test]
    fn the_chain_runs_from_a_frame_up_to_the_top_or_is_unknown() {
        let nodes = [node("top", None, "http://a.test/"), node("mid", Some("top"), "http://b.test/m"), node("leaf", Some("mid"), "http://c.test/l"), node("orphan", Some("gone"), "http://d.test/")];
        assert_eq!(
            chain_to_root(&nodes, "leaf").unwrap(),
            vec![web(&["http://c.test", "http://c.test/l"]), web(&["http://b.test", "http://b.test/m"]), web(&["http://a.test", "http://a.test/"])]
        );
        assert_eq!(chain_to_root(&nodes, "top").unwrap(), vec![web(&["http://a.test", "http://a.test/"])]);
        assert!(chain_to_root(&nodes, "nope").is_none(), "an unknown frame");
        assert!(chain_to_root(&nodes, "orphan").is_none(), "an unknown ancestor");
        let ring = [node("x", Some("y"), ""), node("y", Some("x"), "")];
        assert!(chain_to_root(&ring, "x").is_none());
    }

    /// 주소가 http(s)가 아닌 프레임도 실제 출처로 가려진다: `blob:`은 안쪽 출처를 쓰고(허용하지 않은 사이트가 스스로 만든 blob 문서로 옮겨 가 검사를 피할 수 없다),
    /// 브라우저가 알려 준 출처가 있으면 그것이 기준이며, 이어받는지 알 수 없는 문서(`data:`, 샌드박스)는 불투명이다.
    #[test]
    fn a_frame_is_judged_by_its_real_origin_not_its_address_scheme() {
        // blob: 문서: 브라우저가 알려 준 출처
        let blob = with_origin(node("f", None, "blob:https://unapproved.example/7c1f-uuid"), "https://unapproved.example");
        assert_eq!(frame_site(&blob), web(&["https://unapproved.example"]));
        // 출처를 알려 주지 않아도 blob:의 안쪽 출처를 쓴다
        let blob_no_origin = with_origin(node("f", None, "blob:https://unapproved.example/7c1f-uuid"), "");
        assert_eq!(frame_site(&blob_no_origin), web(&["https://unapproved.example"]));
        // 안쪽이 http(s)가 아닌 blob:은 알 수 없다
        assert!(matches!(frame_site(&node("f", None, "blob:null/abc")), FrameSite::Opaque(_)));
        // data: 문서와 샌드박스 프레임은 불투명
        assert!(matches!(frame_site(&with_origin(node("f", None, "data:text/html,<input type=file>"), "null")), FrameSite::Opaque(_)));
        assert!(matches!(frame_site(&node("f", None, "data:text/html,x")), FrameSite::Opaque(_)));
        assert!(matches!(frame_site(&with_origin(node("f", None, "about:blank"), "null")), FrameSite::Opaque(_)), "a sandboxed blank document");
        assert!(matches!(frame_site(&node("f", None, "file:///etc/hosts")), FrameSite::Opaque(_)));
        // 빈 문서가 이어받은 출처는 브라우저가 알려 준다
        let blank = with_origin(node("f", Some("top"), "about:blank"), "https://creator.example");
        assert_eq!(frame_site(&blank), web(&["https://creator.example"]));
        let srcdoc = with_origin(node("f", Some("top"), "about:srcdoc"), "https://creator.example");
        assert_eq!(frame_site(&srcdoc), web(&["https://creator.example"]));
        // 출처를 알려 주지 않은 빈 문서는 부모의 검사로 갈음한다
        assert_eq!(frame_site(&node("f", Some("top"), "about:blank")), FrameSite::Inherits);
        assert_eq!(frame_site(&node("f", Some("top"), "javascript:void(0)")), FrameSite::Inherits);
        // 사슬 전체: 허용 사이트 > 허용하지 않은 사이트의 blob 문서
        let nodes = [node("top", None, "http://ok.test/"), with_origin(node("leaf", Some("top"), "blob:https://unapproved.example/u"), "https://unapproved.example")];
        let chain = chain_to_root(&nodes, "leaf").unwrap();
        assert_eq!(chain[0], web(&["https://unapproved.example"]));
    }

    /// 브라우저가 알려 준 보안 출처가 불투명하거나 웹 출처가 아니면, 주소가 허용 사이트(또는 그 사이트의 blob:)여도 불투명이다. 주소로 되돌아가지 않는다.
    #[test]
    fn a_reported_opaque_origin_is_never_overridden_by_the_address() {
        let blob = "blob:https://approved.example/7c1f-uuid";
        let page = "https://approved.example/inner.html";
        for reported in ["://", "null", "file://", "chrome-extension://abcdef", "data:", "  null "] {
            for url in [blob, page, "about:blank"] {
                let n = with_origin(node("f", Some("top"), url), reported);
                assert!(matches!(frame_site(&n), FrameSite::Opaque(_)), "origin {reported:?} with address {url}: {:?}", frame_site(&n));
            }
        }
        // 알려 준 출처가 http(s)면 그 사이트다(주소가 blob:이어도)
        let n = with_origin(node("f", Some("top"), blob), "https://approved.example");
        assert_eq!(frame_site(&n), web(&["https://approved.example"]));
        let n = with_origin(node("f", Some("top"), page), "https://approved.example");
        assert_eq!(frame_site(&n), web(&["https://approved.example", page]));
        // 출처를 알려 주지 않으면(빈 글) 주소로 가린다: blob:은 안쪽 출처, 빈 문서는 이어받음, http(s)는 그 주소
        assert_eq!(frame_site(&with_origin(node("f", Some("top"), blob), "")), web(&["https://approved.example"]));
        assert_eq!(frame_site(&with_origin(node("f", Some("top"), "about:blank"), "")), FrameSite::Inherits);
        assert_eq!(frame_site(&with_origin(node("f", Some("top"), page), "")), web(&[page]));
        assert!(matches!(frame_site(&with_origin(node("f", Some("top"), "blob:null/abc"), "")), FrameSite::Opaque(_)));
        // 사슬에서도: 허용 사이트의 페이지 안에서 불투명하다고 알려 준 blob: 프레임은 허용으로 바뀌지 않는다
        let nodes = [node("top", None, "https://approved.example/"), with_origin(node("leaf", Some("top"), blob), "null")];
        let chain = chain_to_root(&nodes, "leaf").unwrap();
        assert!(matches!(chain[0], FrameSite::Opaque(_)));
    }

    /// 품은 iframe에 `allow-same-origin` 없는 `sandbox`가 있으면, 보안 출처를 읽지 못했거나 http(s)로 읽혀도 불투명이다. `allow-same-origin`이 있으면 영향이 없다.
    #[test]
    fn a_sandboxed_iframe_without_same_origin_is_opaque() {
        let blob = "blob:https://approved.example/7c1f-uuid";
        for attr in ["", "allow-scripts", "allow-scripts allow-forms", "ALLOW-SCRIPTS\tallow-popups"] {
            for (url, origin) in [(blob, ""), (blob, "https://approved.example"), ("https://approved.example/i.html", ""), ("about:blank", "")] {
                let n = sandboxed(with_origin(node("f", Some("top"), url), origin), attr);
                assert!(matches!(frame_site(&n), FrameSite::Opaque(_)), "sandbox {attr:?}, {url}, origin {origin:?}");
            }
        }
        let same = sandboxed(with_origin(node("f", Some("top"), blob), "https://approved.example"), "allow-scripts ALLOW-SAME-ORIGIN");
        assert_eq!(frame_site(&same), web(&["https://approved.example"]));
        assert!(sandbox_makes_opaque(Some("")) && sandbox_makes_opaque(Some("allow-scripts")));
        assert!(!sandbox_makes_opaque(None) && !sandbox_makes_opaque(Some("allow-same-origin allow-scripts")));
        // 샌드박스 프레임이 사슬 중간에 끼면 그 아래 프레임은 자기 출처로 판단되고, 샌드박스 프레임 자신은 불투명
        let nodes = [node("top", None, "https://approved.example/"), sandboxed(node("mid", Some("top"), "https://approved.example/m"), "allow-scripts"), node("leaf", Some("mid"), "https://approved.example/l")];
        let chain = chain_to_root(&nodes, "leaf").unwrap();
        assert!(matches!(chain[0], FrameSite::Web(_)) && matches!(chain[1], FrameSite::Opaque(_)) && matches!(chain[2], FrameSite::Web(_)));
    }

    /// `DOM.describeNode`가 돌려주는 속성 목록(이름, 값이 번갈아 나온다)에서 `sandbox`를 찾는다.
    #[test]
    fn the_sandbox_attribute_is_read_from_a_node_description() {
        let d = json!({ "node": { "attributes": ["id", "x", "SANDBOX", "allow-scripts", "src", "a"] } });
        assert_eq!(sandbox_attr(&d).as_deref(), Some("allow-scripts"));
        let empty = json!({ "node": { "attributes": ["sandbox", ""] } });
        assert_eq!(sandbox_attr(&empty).as_deref(), Some(""));
        assert_eq!(sandbox_attr(&json!({ "node": { "attributes": ["id", "x"] } })), None);
        assert_eq!(sandbox_attr(&json!({ "node": {} })), None);
    }

    #[test]
    fn quad_math() {
        let q = [10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0];
        assert_eq!(quad_area(&q), 4000.0);
        assert_eq!(quad_center(&q), (60.0, 40.0));
        assert_eq!(quad_origin(&q), (10.0, 20.0));
        assert_eq!(quad_area(&[0.0; 8]), 0.0);
        assert_eq!(quad_area(&[1.0, 2.0]), 0.0);
    }
}
