//! 동결 화면을 어떻게 내줄지: 제품은 CEF 스킴 핸들러, 테스트는 CDP `Fetch` 가로채기.
//! 둘 다 응답 내용은 `FrozenSite::respond`가 만든다.
use crate::cdp::{Cdp, Event};
use crate::error::Result;
use crate::site::FrozenSite;
use base64::Engine;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::Arc;

pub trait PageServer: Send + Sync {
    /// 동결 주소의 접두사(`/`로 끝난다).
    fn base(&self) -> &str;
    /// 탭 세션에 붙을 때 한 번. CDP로 가로채는 구현만 일한다. 명령은 부르는 즉시 보내고 돌려준 일은 답만 기다린다:
    /// 멈춰 선 채 붙은 페이지는 그 답을 기다리지 않고 출발한다(`events::prepare`).
    fn attach<'a>(&'a self, cdp: &'a Cdp, session: &'a str) -> BoxFuture<'a, Result<()>>;
    /// `Fetch.*` 이벤트가 지나간다. 자기 몫만 처리한다.
    fn handle<'a>(&'a self, cdp: &'a Cdp, ev: &'a Event) -> BoxFuture<'a, ()>;
    /// 탭에 세션을 붙인 뒤에야 동결 주소를 열 수 있는가(CDP로 가로채는 구현만 그렇다). 그렇다면 탭을 만들 때는 빈 주소로 열고 붙은 뒤 이동한다.
    fn attach_before_navigate(&self) -> bool {
        false
    }
}

/// 제품용: 스킴 핸들러(`tabripple://frozen/`)가 `FrozenSite::respond`를 직접 부르므로 CDP 쪽 일은 없다.
pub struct SchemeServer {
    base: String,
}

impl SchemeServer {
    pub fn new(base: &str) -> SchemeServer {
        SchemeServer { base: base.to_string() }
    }
}

impl PageServer for SchemeServer {
    fn base(&self) -> &str {
        &self.base
    }
    fn attach<'a>(&'a self, _: &'a Cdp, _: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn handle<'a>(&'a self, _: &'a Cdp, _: &'a Event) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// 테스트용: 예약 주소(`http://tabripple.invalid/f/…`)로 가는 요청을 `Fetch`로 가로채 직접 응답한다.
pub struct FetchServer {
    site: Arc<FrozenSite>,
}

pub const FETCH_BASE: &str = "http://tabripple.invalid/f/";

impl FetchServer {
    pub fn new(site: Arc<FrozenSite>) -> FetchServer {
        FetchServer { site }
    }
}

impl PageServer for FetchServer {
    fn base(&self) -> &str {
        self.site.base()
    }

    fn attach_before_navigate(&self) -> bool {
        true
    }

    fn attach<'a>(&'a self, cdp: &'a Cdp, session: &'a str) -> BoxFuture<'a, Result<()>> {
        // 기본 호스트와 확대 단계마다의 호스트(`frozen_url::zoom_base`)
        let patterns: Vec<Value> = crate::frozen_url::all_bases(self.site.base()).iter().map(|b| json!({ "urlPattern": format!("{b}*") })).collect();
        let reply = cdp.page_now(session, "Fetch.enable", json!({ "patterns": patterns }));
        Box::pin(async move {
            reply.await?;
            Ok(())
        })
    }

    fn handle<'a>(&'a self, cdp: &'a Cdp, ev: &'a Event) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if ev.method != "Fetch.requestPaused" {
                return;
            }
            let (Some(session), Some(rid), Some(url)) = (
                ev.session.as_deref(),
                ev.params.get("requestId").and_then(Value::as_str),
                ev.params.pointer("/request/url").and_then(Value::as_str),
            ) else {
                return;
            };
            let r = self.site.respond(url);
            let headers: Vec<Value> = r.headers.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect();
            let mut p = json!({ "requestId": rid, "responseCode": r.status, "responseHeaders": headers });
            if !r.body.is_empty() {
                p["body"] = json!(base64::engine::general_purpose::STANDARD.encode(&r.body));
            }
            let _ = cdp.page(session, "Fetch.fulfillRequest", p).await;
        })
    }
}
