//! `tabripple://frozen/`·`tabripple://archive/` 스킴 핸들러. 내용은 `reply`가 만들고, 여기서는 CEF 응답으로 옮기기만 한다.

use crate::reply;
use crate::scheme_reg::SCHEME;
use cef::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tabripple_core::site::Response as Reply;

/// 이 스킴에서 처리하는 호스트.
const HOSTS: [&str; 4] = ["frozen", "archive", "settings", "devices"];

/// 요청 본문(설정 화면의 양식 전송)의 최대 크기. 설정 화면은 이보다 큰 본문을 받지 않는다(`settings_page`가 413).
const MAX_BODY: usize = 70_000;

/// 요청 본문의 바이트 조각들을 이어 붙인다(파일 조각은 읽지 않는다).
fn post_body(request: &mut Request) -> Vec<u8> {
    let Some(data) = request.post_data() else { return Vec::new() };
    let mut elements: Vec<Option<PostDataElement>> = (0..data.element_count()).map(|_| None).collect();
    data.elements(Some(&mut elements));
    let mut body = Vec::new();
    for element in elements.into_iter().flatten() {
        let n = element.bytes_count();
        if element.get_type().get_raw() != PostdataelementType::BYTES.get_raw() || n == 0 || body.len() + n > MAX_BODY {
            continue;
        }
        let mut buf = vec![0u8; n];
        let got = element.bytes(n, buf.as_mut_ptr());
        body.extend_from_slice(&buf[..got.min(n)]);
    }
    body
}

/// 처리기를 거는 호스트들: 고정 호스트와, 확대한 사이트의 복사본이 열리는 확대 단계별 호스트(`frozen-z110` …, `copy_zoom.rs`: 그 호스트들도 동결 화면이다).
fn all_hosts() -> Vec<String> {
    HOSTS.iter().map(|h| h.to_string()).chain(crate::copy_zoom::zoom_hosts()).collect()
}

/// 전역 문맥(사용자 프로필)에 처리기를 건다.
pub fn register_factories() {
    for host in all_hosts() {
        let mut factory = SchemeFactory::new();
        register_scheme_handler_factory(Some(&CefString::from(SCHEME)), Some(&CefString::from(host.as_str())), Some(&mut factory));
    }
}

/// 요청 문맥 하나(작업공간이 쓰는 사용자의 크롬 프로필, `profiles::ProfileContextHandler`)에 같은 처리기를 건다. CEF의 스킴 처리기는 프로필(브라우저 문맥)마다 따로라서
/// 전역 문맥에 건 것은 다른 프로필의 탭에 닿지 않는다: 걸지 않으면 작업공간 복원이 연 자리표시·복사본 화면(`tabripple://frozen/…`)이 뜨지 않는다.
/// 메모리에만 있는 등록이라 프로필 파일은 바뀌지 않는다.
pub fn register_factories_on(context: &RequestContext) {
    for host in all_hosts() {
        let mut factory = SchemeFactory::new();
        if context.register_scheme_handler_factory(Some(&CefString::from(SCHEME)), Some(&CefString::from(host.as_str())), Some(&mut factory)) != 1 {
            tabripple_core::trace::log("scheme: a handler factory could not be registered on a browser profile");
        }
    }
}

/// `Content-Type` 값을 (MIME, charset)으로 나눈다.
fn split_content_type(value: &str) -> (&str, Option<&str>) {
    let mut parts = value.split(';').map(str::trim);
    let mime = parts.next().unwrap_or("");
    let charset = parts.find_map(|p| p.strip_prefix("charset="));
    (mime, charset)
}

fn header<'a>(reply: &'a Reply, name: &str) -> Option<&'a str> {
    reply.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

wrap_scheme_handler_factory! {
    struct SchemeFactory;

    impl SchemeHandlerFactory {
        fn create(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _scheme_name: Option<&CefString>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            let request = request?;
            let url = CefString::from(&request.url()).to_string();
            // 탭이 없는 요청(서비스 워커, 확장의 배경 작업 등)은 우리 화면을 쓸 일이 없다: 내용을 만들지 않고 404로 답한다.
            // 탭에서 온 요청은 앞서 `guard`가 시작한 출처로 걸렀다.
            // 예외: HTML 복사본을 검증하는 숨은 대상은 탭이 아니라 이 길로 온다. 토큰이 붙은 검증 주소(`<복사본>/v/<토큰>/<이름>`)만 내주고, 토큰이 맞는지는 응답을 만들 때 본다.
            let verification = browser.is_none() && crate::engine::controller().is_some_and(|c| c.site().is_verification_url(&url));
            let reply = if browser.is_some() || verification {
                let method = CefString::from(&request.method()).to_string();
                let body = if method.eq_ignore_ascii_case("POST") { post_body(request) } else { Vec::new() };
                // 요청을 보낸 탭: 사본 화면의 단추가 어느 탭의 것인지 가리는 데 쓴다(같은 복사본을 여러 창이 보여 줄 수 있다).
                // 이 핸들러는 CEF의 IO 스레드에서 불리므로 UI 스레드가 쥔 핸들러 잠금을 기다리지 않는다: 같은 값을 따로 둔 짧은 잠금의 표(`footprint`)에서 읽는다
                // (핸들러 잠금이 바빠도 탭 id를 잃지 않는다). 탭 id를 아직 모르면 컨트롤러가 요청이 온 때 보는 탭이 하나뿐일 때만 적용한다.
                // 검증 대상은 탭이 아니라 탭 id가 없다
                let tab = browser.and_then(|b| crate::footprint::target_of(b.identifier()));
                reply::respond_from(&url, &method, &body, tab.as_deref())
            } else {
                reply::not_found()
            };
            Some(ReplyHandler::new(Arc::new(reply), Arc::new(AtomicUsize::new(0))))
        }
    }
}

wrap_resource_handler! {
    struct ReplyHandler {
        reply: Arc<Reply>,
        offset: Arc<AtomicUsize>,
    }

    impl ResourceHandler {
        fn open(&self, _request: Option<&mut Request>, handle_request: Option<&mut i32>, _callback: Option<&mut Callback>) -> i32 {
            // 응답은 이미 만들어져 있어 바로 처리한다.
            if let Some(handle_request) = handle_request {
                *handle_request = 1;
            }
            1
        }

        fn response_headers(&self, response: Option<&mut Response>, response_length: Option<&mut i64>, redirect_url: Option<&mut CefString>) {
            let reply = &self.reply;
            if let Some(response) = response {
                response.set_status(i32::from(reply.status));
                let (mime, charset) = split_content_type(header(reply, "Content-Type").unwrap_or("text/plain"));
                response.set_mime_type(Some(&CefString::from(mime)));
                if let Some(charset) = charset {
                    response.set_charset(Some(&CefString::from(charset)));
                }
                for (name, value) in reply.headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("Content-Type") && !k.eq_ignore_ascii_case("Location")) {
                    response.set_header_by_name(Some(&CefString::from(name.as_str())), Some(&CefString::from(value.as_str())), 1);
                }
            }
            if let (Some(redirect_url), Some(location)) = (redirect_url, header(reply, "Location")) {
                *redirect_url = CefString::from(location);
            }
            if let Some(length) = response_length {
                *length = reply.body.len() as i64;
            }
        }

        fn read(&self, data_out: *mut u8, bytes_to_read: i32, bytes_read: Option<&mut i32>, _callback: Option<&mut ResourceReadCallback>) -> i32 {
            let Some(bytes_read) = bytes_read else { return 0 };
            let body = &self.reply.body;
            let start = self.offset.load(Ordering::Relaxed).min(body.len());
            let count = (body.len() - start).min(bytes_to_read.max(0) as usize);
            if count == 0 {
                *bytes_read = 0;
                return 0;
            }
            // SAFETY: CEF가 `bytes_to_read` 바이트 이상의 버퍼를 `data_out`에 준다.
            unsafe { std::ptr::copy_nonoverlapping(body[start..].as_ptr(), data_out, count) };
            self.offset.store(start + count, Ordering::Relaxed);
            *bytes_read = count as i32;
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_splits_into_mime_and_charset() {
        assert_eq!(split_content_type("text/html; charset=utf-8"), ("text/html", Some("utf-8")));
        assert_eq!(split_content_type("image/webp"), ("image/webp", None));
        assert_eq!(split_content_type(""), ("", None));
    }
}
