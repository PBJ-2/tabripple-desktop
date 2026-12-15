//! 시험용 가짜 브라우저. 진짜 크로미움 없이 CDP 요청에 답하고 대상 이벤트를 흘려 보내, 컨트롤러·에이전트의 비동기 흐름(버리기, 되살림, 창 소속 같은 것)을
//! 정해진 순서로 재현한다. 요청은 모두 기록하고(`calls`), 시험이 요청별 답(`set_hook`)을 바꾸거나 미룰 수 있다(`Reply::Pending` 뒤 `complete`).
//! 이 모듈은 시험에서만 쓴다(`testkit` 기능이나 `cfg(test)`일 때만 컴파일된다).
use crate::transport::{Incoming, Link, callback_link};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// 시험이 요청에 주는 답.
pub enum Reply {
    Ok(Value),
    Err(String),
    /// 브라우저에 그 메서드(도메인)가 없다: 오류 코드 -32601.
    MethodNotFound,
    /// 답을 미룬다. 시험이 나중에 `FakeBrowser::complete`로 준다.
    Pending,
}

/// 받은 CDP 요청 하나.
#[derive(Clone, Debug)]
pub struct Req {
    pub id: u64,
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

type Hook = Arc<dyn Fn(&Req) -> Option<Reply> + Send + Sync>;

/// 번들 확장 서비스 워커의 대상 id와 주소.
pub const EXT_WORKER: &str = "EXTWORKER";

#[derive(Default)]
struct Fb {
    /// 페이지 대상(`Target.TargetInfo` 모양).
    pages: Vec<Value>,
    /// 세션 → 붙은 대상.
    sessions: HashMap<String, String>,
    next_session: u64,
    log: Vec<Req>,
    windows: HashMap<String, i64>,
    metrics: HashMap<String, Value>,
    ext_up: bool,
}

struct Shared {
    out: OnceLock<Incoming>,
    st: Mutex<Fb>,
    hook: Mutex<Option<Hook>>,
}

#[derive(Clone)]
pub struct FakeBrowser(Arc<Shared>);

fn info(id: &str, url: &str, title: &str) -> Value {
    json!({ "targetId": id, "type": "page", "title": title, "url": url, "attached": false, "canAccessOpener": false, "browserContextId": "DEFAULT" })
}

impl FakeBrowser {
    /// 가짜 브라우저와, 컨트롤러가 붙을 전송로. 확장 서비스 워커는 올라와 있다.
    pub fn new() -> (FakeBrowser, Link) {
        let shared = Arc::new(Shared { out: OnceLock::new(), st: Mutex::new(Fb { ext_up: true, ..Fb::default() }), hook: Mutex::new(None) });
        let me = shared.clone();
        let (link, incoming) = callback_link(move |msg| {
            FakeBrowser(me.clone()).handle(&msg);
            Ok(())
        });
        let _ = shared.out.set(incoming);
        (FakeBrowser(shared), link)
    }

    /// 요청마다 먼저 불리는 시험용 답. `None`이면 기본 답을 쓴다.
    pub fn set_hook(&self, f: impl Fn(&Req) -> Option<Reply> + Send + Sync + 'static) {
        *self.0.hook.lock().unwrap() = Some(Arc::new(f));
    }

    /// 확장 서비스 워커를 올리거나 내린다(내리면 `Target.getTargets`에 나오지 않는다).
    pub fn set_extension(&self, up: bool) {
        self.0.st.lock().unwrap().ext_up = up;
    }

    /// 페이지 대상을 표에만 올린다(이벤트는 보내지 않는다: 컨트롤러가 시작할 때 `Target.getTargets`로 읽는다).
    pub fn add_page(&self, id: &str, url: &str, title: &str) {
        self.0.st.lock().unwrap().pages.push(info(id, url, title));
    }

    /// 새 페이지 대상이 생겼다는 이벤트를 보낸다.
    pub fn created(&self, id: &str, url: &str, title: &str) {
        let i = info(id, url, title);
        self.0.st.lock().unwrap().pages.push(i.clone());
        self.emit(None, "Target.targetCreated", json!({ "targetInfo": i }));
    }

    /// 탭 `opener`가 연 새 페이지 대상(팝업)이 생겼다는 이벤트를 보낸다.
    pub fn opened_by(&self, id: &str, url: &str, title: &str, opener: &str) {
        let mut i = info(id, url, title);
        i["openerId"] = json!(opener);
        self.0.st.lock().unwrap().pages.push(i.clone());
        self.emit(None, "Target.targetCreated", json!({ "targetInfo": i }));
    }

    /// 미리 그리는 페이지(`subtype: prerender`) 대상이 생겼다는 이벤트를 보낸다.
    pub fn prerender(&self, id: &str, url: &str) {
        let mut i = info(id, url, "");
        i["subtype"] = json!("prerender");
        self.0.st.lock().unwrap().pages.push(i.clone());
        self.emit(None, "Target.targetCreated", json!({ "targetInfo": i }));
    }

    /// 미리 그린 페이지가 탭이 됐다(활성화): `subtype`이 없어진 대상 정보를 보낸다. 옛 탭이 사라지는 이벤트는 시험이 따로 보낸다(`destroyed`).
    pub fn activate(&self, id: &str, title: &str) {
        let i = {
            let mut st = self.0.st.lock().unwrap();
            let Some(p) = st.pages.iter_mut().find(|p| p["targetId"] == id) else { return };
            if let Some(o) = p.as_object_mut() {
                o.remove("subtype");
            }
            p["title"] = json!(title);
            p.clone()
        };
        self.emit(None, "Target.targetInfoChanged", json!({ "targetInfo": i }));
    }

    /// 대상이 사라졌다는 이벤트를 보낸다.
    pub fn destroyed(&self, id: &str) {
        self.0.st.lock().unwrap().pages.retain(|p| p["targetId"] != id);
        self.emit(None, "Target.targetDestroyed", json!({ "targetId": id }));
    }

    /// 대상 정보가 바뀌었다는 이벤트를 보낸다.
    pub fn changed(&self, id: &str, url: &str, title: &str) {
        {
            let mut st = self.0.st.lock().unwrap();
            if let Some(p) = st.pages.iter_mut().find(|p| p["targetId"] == id) {
                p["url"] = json!(url);
                p["title"] = json!(title);
            }
        }
        self.emit(None, "Target.targetInfoChanged", json!({ "targetInfo": info(id, url, title) }));
    }

    pub fn emit(&self, session: Option<&str>, method: &str, params: Value) {
        let mut m = json!({ "method": method, "params": params });
        if let Some(s) = session {
            m["sessionId"] = json!(s);
        }
        if let Some(out) = self.0.out.get() {
            out.push(m.to_string());
        }
    }

    /// 미룬 요청(`Reply::Pending`)에 답한다.
    pub fn complete(&self, id: u64, reply: Reply) {
        self.respond(id, reply);
    }

    /// 이 대상이 있는 창 번호(기본 1).
    pub fn set_window(&self, target: &str, window: i64) {
        self.0.st.lock().unwrap().windows.insert(target.to_string(), window);
    }

    /// 이 대상의 `js::METRICS` 답.
    pub fn set_metrics(&self, target: &str, v: Value) {
        self.0.st.lock().unwrap().metrics.insert(target.to_string(), v);
    }

    /// 이 페이지 대상의 지금 주소.
    pub fn page_url(&self, id: &str) -> Option<String> {
        self.0.st.lock().unwrap().pages.iter().find(|p| p["targetId"] == id).and_then(|p| p["url"].as_str().map(String::from))
    }

    /// 지금까지 받은 요청 중 이 이름의 것.
    pub fn calls(&self, method: &str) -> Vec<Req> {
        self.0.st.lock().unwrap().log.iter().filter(|r| r.method == method).cloned().collect()
    }

    /// 이 세션이 지금 붙어 있는 대상. 떼었으면 None.
    pub fn target_of(&self, session: &str) -> Option<String> {
        self.0.st.lock().unwrap().sessions.get(session).cloned()
    }

    /// 확장 서비스 워커에 붙어 있는 세션들.
    pub fn extension_sessions(&self) -> Vec<String> {
        self.0.st.lock().unwrap().sessions.iter().filter(|(_, t)| t.as_str() == EXT_WORKER).map(|(s, _)| s.clone()).collect()
    }

    fn respond(&self, id: u64, reply: Reply) {
        let m = match reply {
            Reply::Ok(v) => json!({ "id": id, "result": v }),
            Reply::Err(e) => json!({ "id": id, "error": { "code": -32000, "message": e } }),
            Reply::MethodNotFound => json!({ "id": id, "error": { "code": -32601, "message": "'method' wasn't found" } }),
            Reply::Pending => return,
        };
        if let Some(out) = self.0.out.get() {
            out.push(m.to_string());
        }
    }

    fn handle(&self, msg: &str) {
        let Ok(v) = serde_json::from_str::<Value>(msg) else { return };
        let req = Req {
            id: v["id"].as_u64().unwrap_or(0),
            session: v.get("sessionId").and_then(Value::as_str).map(String::from),
            method: v["method"].as_str().unwrap_or("").to_string(),
            params: v.get("params").cloned().unwrap_or(Value::Null),
        };
        self.0.st.lock().unwrap().log.push(req.clone());
        let hook = self.0.hook.lock().unwrap().clone();
        let reply = hook.and_then(|h| h(&req)).unwrap_or_else(|| self.default_reply(&req));
        self.respond(req.id, reply);
    }

    fn default_reply(&self, r: &Req) -> Reply {
        let mut st = self.0.st.lock().unwrap();
        let p = &r.params;
        match r.method.as_str() {
            "Target.getTargets" => {
                let kind = p.pointer("/filter/0/type").and_then(Value::as_str);
                let list: Vec<Value> = match kind {
                    Some("service_worker") if st.ext_up => {
                        vec![json!({ "targetId": EXT_WORKER, "type": "service_worker", "title": "", "url": format!("chrome-extension://{}/worker.js", crate::discard::EXTENSION_ID), "attached": false })]
                    }
                    Some("service_worker") | Some("tab") => Vec::new(),
                    _ => st.pages.clone(),
                };
                Reply::Ok(json!({ "targetInfos": list }))
            }
            "Target.getBrowserContexts" => Reply::Ok(json!({ "defaultBrowserContextId": "DEFAULT", "browserContextIds": [] })),
            // 브라우저 수준 자동 붙이기는 지원하지 않는 것으로 한다: 컨트롤러가 발견한 탭에 직접 붙는다
            "Target.setAutoAttach" if r.session.is_none() => Reply::Err("not supported".into()),
            "Target.attachToTarget" => {
                st.next_session += 1;
                let sess = format!("S{}", st.next_session);
                let target = p["targetId"].as_str().unwrap_or("").to_string();
                st.sessions.insert(sess.clone(), target);
                Reply::Ok(json!({ "sessionId": sess }))
            }
            "Target.detachFromTarget" => {
                if let Some(s) = p["sessionId"].as_str() {
                    st.sessions.remove(s);
                }
                Reply::Ok(json!({}))
            }
            "Browser.getWindowForTarget" => {
                let t = p["targetId"].as_str().unwrap_or("");
                Reply::Ok(json!({ "windowId": st.windows.get(t).copied().unwrap_or(1) }))
            }
            "Page.createIsolatedWorld" => Reply::Ok(json!({ "executionContextId": 7 })),
            "Page.addScriptToEvaluateOnNewDocument" => Reply::Ok(json!({ "identifier": "1" })),
            "Runtime.evaluate" => {
                let expr = p["expression"].as_str().unwrap_or("");
                let target = r.session.as_ref().and_then(|s| st.sessions.get(s)).cloned().unwrap_or_default();
                let value = if expr == crate::js::METRICS {
                    st.metrics.get(&target).cloned().unwrap_or_else(|| {
                        let url = st.pages.iter().find(|x| x["targetId"] == target.as_str()).and_then(|x| x["url"].as_str()).unwrap_or("").to_string();
                        json!({ "href": url, "x": 0, "y": 0, "vw": 1000, "vh": 800, "dpr": 1, "vis": "hidden", "ready": "complete", "us": false })
                    })
                } else if expr == "window.name" {
                    json!("")
                } else if expr.contains("__trQuietGone") {
                    // 찍는 동안의 조용한 상태(`freeze::quiet`): 걸렸다고 답한다
                    json!(true)
                } else if expr.starts_with(&format!("({})(", crate::js::SCROLL_TO)) {
                    // `SCROLL_TO`를 (x,y)로 불렀다: 그 자리에 닿았다고 답한다
                    let args = expr.rsplit_once(")(").map(|(_, a)| a.trim_end_matches(')')).unwrap_or("0,0");
                    let mut it = args.split(',').map(|n| n.trim().parse::<i64>().unwrap_or(0));
                    json!({ "x": it.next().unwrap_or(0), "y": it.next().unwrap_or(0) })
                } else {
                    Value::Null
                };
                Reply::Ok(json!({ "result": { "type": "object", "value": value } }))
            }
            _ => Reply::Ok(json!({})),
        }
    }
}
